//! `Dispatcher` struct, `CommandCtx`, core command dispatch, and builtin registration.

use std::collections::HashMap;

use crate::ast::*;
use crate::components::{entity_eye_height, gamemode_set, give_impl};
use crate::host::CommandHost;
use crate::parser::{gamemode_at, players_targets};
use crate::teleport::{
    look_at_entity, look_at_pos, resolve_entity, rotation_at, teleport_coords,
    teleport_pos_feedback, teleport_targets, teleport_to_entity,
    teleport_victim, tp_selector_at,
};
use crate::{
    access_cmds, admin_cmds, advancement_cmds, anticheat_cmds, attribute_cmds, bossbar_cmds, bug_cmds,
    clear_cmds, clone_cmds, compute_cmds, data_cmds, datapack_cmds, dialog_cmds, enchant_cmds,
    entity_cmds, entity_motion_cmds, experience_cmds, fetchprofile_cmds, fillbiome_cmds,
    functions, help_cmd, item_cmds, lang_msg, locate_cmds, loot_cmds, message_cmds, misc_cmds,
    particle_cmds, place_cmds, player_cmds, plugin_cmds, posteffect_cmds, pregen_cmds, profiler_cmds,
    raid_cmds, random_cmds, recipe_cmds, scoreboard_cmds, seed_cmds, selectors, sound_cmds,
    spawn_cmds, spread_cmds, stopwatch_cmds, tag_cmds, team_cmds, tellraw_cmds, tick_cmds,
    title_cmds, transfer_cmds, waypoint_cmds, world_cmds, worldborder_cmds,
};

#[derive(Default)]
pub struct Dispatcher {
    pub(crate) nodes: Vec<Node>,
    /// Root's children are command-name literals.
    pub(crate) roots: Vec<usize>,
    /// Runtime handlers keyed by node index.
    pub(crate) handlers: HashMap<usize, Box<dyn Fn(&mut CommandCtx) -> Result<(), String> + Send>>,
    /// The `execute` literal node — `/execute … run <command>`
    /// chains are detected by their node path and intercepted by
    /// [`Dispatcher::dispatch_execute`] (a handler cannot re-enter
    /// the dispatcher: `Server::run_command` holds it out of
    /// `server.commands` while handlers run).
    pub(crate) execute_root: Option<usize>,
    /// The `run` literal of `/return` (`ReturnCommand`): a command
    /// reached through it sets the frame's return value (`functions::run_parsed`).
    pub(crate) return_run: Option<usize>,
    /// Nodes gated by a permission node (`Dispatcher::permission`), in registration order.
    pub(crate) permission_nodes: Vec<usize>,
    /// The registry ids the parser reads (`ParseRegistries`), replaced by `set_parse_registries` on each reload.
    pub(crate) parse_registries: std::sync::RwLock<std::sync::Arc<ParseRegistries>>,
    /// Cached parses of plain `.mcfunction` lines (`Dispatcher::cached_parse_line`), cleared on reload.
    pub(crate) fn_line_cache: std::sync::RwLock<rustc_hash::FxHashMap<String, Parsed>>,
    /// Cached `execute if items`/`if slots` slot specs (`Dispatcher::cached_slot_spec`), cleared on reload.
    pub(crate) slot_spec_cache: std::sync::RwLock<rustc_hash::FxHashMap<String, std::sync::Arc<crate::item_slots::SlotSpec>>>,
    /// Cached `execute if items` predicates (`Dispatcher::cached_item_predicate`), cleared on reload.
    pub(crate) item_pred_cache: std::sync::RwLock<rustc_hash::FxHashMap<String, std::sync::Arc<crate::item_predicate::ItemPredicate>>>,
}

/// Per-dispatch context handed to handlers.
pub struct CommandCtx<'a> {
    pub server: &'a mut dyn CommandHost,
    /// `None` for RCON/console.
    pub player: Option<i32>,
    pub source_name: &'a str,
    pub op_level: u8,
    pub parsed: Parsed,
    /// Lines queued for the source (rcon replies, in-game system chat).
    pub output: Vec<String>,
    /// The live command tree. `Server::run_command` moves the dispatcher out
    /// of `Server` for the duration of the dispatch (two-phase borrow), so a
    /// handler cannot reach it through `server.commands`; handlers that need
    /// the tree itself (`/help`'s smart usage, and `/function`'s body)
    /// read it here.
    pub dispatcher: Option<&'a Dispatcher>,
    /// The `CommandResultCallback` pair a handler reports (`None` = EMPTY).
    pub result: Option<(bool, i32)>,
    /// The `/return` value this command set (`ReturnCommand`).
    pub ret: Option<(bool, i32)>,
    /// The command ran code that reported no result to its callback (a `function` whose bodies all fell off
    /// their end, FunctionCommand): `execute store` then writes nothing, not the output count.
    pub reports_nothing: bool,
    /// `CommandSourceStack.withSuppressedOutput`: feedback is dropped.
    pub silent: bool,
    /// The command line as typed (no leading `/`) — `CommandSyntaxException.getInput()`,
    /// which Brigadier's `<--[HERE]` context suffix is computed from.
    pub line: String,
}

impl CommandCtx<'_> {
    /// Brigadier's reader cursor before argument `at` (the line end when unknown): where
    /// number and boolean errors reset it to.
    pub fn arg_start(&self, at: usize) -> usize {
        self.parsed.spans.get(at).map_or(self.line.len(), |s| s.0)
    }

    /// Brigadier's reader cursor after argument `at` (the line end when unknown): where a
    /// registry lookup (`ResourceArgument`) or `GameModeArgument` raises its error.
    pub fn arg_end(&self, at: usize) -> usize {
        self.parsed.spans.get(at).map_or(self.line.len(), |s| s.1)
    }

    /// The tree this dispatch parsed against (`/help`); the placeholder in
    /// `server.commands` is never it.
    pub fn tree(&self) -> Option<&Dispatcher> {
        self.dispatcher
    }

    /// The index of `arg` in `parsed.args`: the last span holding it (callers read the token
    /// from `parsed.args`, so on a duplicate the LAST occurrence is the one being resolved).
    pub fn arg_index(&self, arg: &str) -> usize {
        self.parsed.args.iter().rposition(|a| a == arg).unwrap_or(0)
    }

    /// `CommandSourceStack.getLevel()` — the level this dispatch's
    /// coordinates resolve in. `/execute in` sets it explicitly; otherwise
    /// it is the executor's own level (console/RCON = the overworld, like
    /// `MinecraftServer.createCommandSourceStack`).
    pub fn source_level(&self) -> beichen_state::level::LevelId {
        // `/execute in` (via the accumulated `ExecSource`)
        // overrides the executor's level, then the legacy
        // `source_level` field, then the executor's own.
        self.parsed
            .exec
            .as_ref()
            .and_then(|e| e.level)
            .or(self.parsed.source_level)
            .unwrap_or_else(|| self.server.player_level(self.player.unwrap_or(-1)))
    }

    /// `CommandSourceStack.getPosition()` — executor feet, with the
    /// `/execute in` level-change scale already applied to x/z.
    ///
    /// A console/RCON source sits at the **world spawn**, not the origin:
    /// `RconConsoleSource.createCommandSourceStack` builds its stack from
    /// `Vec3.atLowerCornerOf(level.getRespawnData().pos())`
    /// (`RconConsoleSource`), and the server console uses the same
    /// position. This matters for `distance=` in a selector — the gate's
    /// `damage @e[type=…,distance=..8]` would otherwise measure from (0,0,0).
    pub fn source_position(&self) -> (f64, f64, f64) {
        // `/execute positioned`/`at` (via `ExecSource`)
        // overrides the executor's feet; otherwise the
        // executor's own feet, or the world spawn for console/RCON.
        // `align` and `in` (`withLevel`'s teleportation scale) replace the stored position when their modifier
        // runs (`ExecuteCommand`, `CommandSourceStack`), so a later
        // `at`/`positioned` is not re-scaled or re-floored; no modifier flag is applied on read.
        match self.parsed.exec.as_ref().and_then(|e| e.position) {
            Some(p) => p,
            None => match self.player.and_then(|id| self.server.players().players.get(&id)) {
                Some(p) => (p.pos.x, p.pos.y, p.pos.z),
                None => {
                    let spawn = self.server.overworld().world.level_dat.spawn;
                    (spawn.x as f64, spawn.y as f64, spawn.z as f64)
                }
            },
        }
    }

    /// `EntityAnchor.apply(source)` (`EntityAnchorArgument`): the source position, raised by the
    /// executing entity's own eye height (`Entity.getEyeHeight`) under `anchored eyes`; a source with no entity
    /// has no eye height and stays put. Local `^` coordinates start here (`LocalCoordinates.getPosition`,
    /// `LocalCoordinates`) and `facing` looks from here.
    pub fn anchor_position(&self) -> (f64, f64, f64) {
        let (x, y, z) = self.source_position();
        let eyes = self.parsed.exec.as_ref().and_then(|e| e.anchor.as_deref()) == Some("eyes");
        match self.source_entity().filter(|_| eyes).and_then(|eid| entity_eye_height(self.server, eid)) {
            Some(h) => (x, y + h, z),
            None => (x, y, z),
        }
    }

    /// `CommandSourceStack.getRotation()` — the source's
    /// `(yRot, xRot)`, with `/execute at`/`rotated`/
    /// `facing` overrides applied (`ExecuteCommand`).
    pub fn source_rotation(&self) -> (f32, f32) {
        if let Some(r) = self.parsed.exec.as_ref().and_then(|e| e.rotation) {
            return r;
        }
        match self.player.and_then(|id| self.server.players().players.get(&id)) {
            Some(p) => (p.y_rot, p.x_rot),
            None => (0.0, 0.0),
        }
    }

    /// `CommandSourceStack.getEntity()` — the source's acting
    /// entity (`/execute as`/`on`), else the executing player
    /// (`ExecuteCommand`).
    pub fn source_entity(&self) -> Option<i32> {
        if let Some(e) = self.parsed.exec.as_ref().and_then(|e| e.entity) {
            return Some(e);
        }
        self.player
    }

    /// The source a selector resolves against: `CommandSourceStack`'s level, position, entity and selector permission.
    pub fn selector_source(&self) -> selectors::SelectorSource {
        selectors::SelectorSource {
            level: self.source_level(),
            pos: self.source_position(),
            entity: self.source_entity(),
            selectors: self.may_use_selectors(),
        }
    }

    /// The permission snapshot of the player this source is (`None` for console and RCON).
    pub fn perms(&self) -> Option<&beichen_player::PermSnapshot> {
        self.player.and_then(|eid| self.server.players().players.get(&eid)).and_then(|p| p.perms.as_deref())
    }

    /// `Permissions.COMMANDS_ENTITY_SELECTORS` for this source (`EntitySelectorParser.allowSelectors`, `EntityArgument`):
    /// gamemasters and up, or a player whose permissions hold `minecraft.command.selector` (Paper's `hasPermission`).
    pub fn may_use_selectors(&self) -> bool {
        self.op_level >= 2 || self.perms().is_some_and(|p| p.has("minecraft.command.selector") == Some(true))
    }

    /// Whether the source player has `eid` hidden from its tab list (`hide-tab-entry`, set by the vanish plugin for every
    /// viewer that cannot see a vanished player): the same subjects `/list` and tab completion leave out. The console and
    /// the player itself see everyone, so a command that would name or reveal a vanished player answers for it as it does
    /// for a name that is not online.
    pub fn source_hides(&self, eid: i32) -> bool {
        self.player
            .and_then(|id| self.server.players().players.get(&id))
            .is_some_and(|v| v.eid != eid && v.hidden_tab_entries.contains(&eid))
    }
}

impl Dispatcher {
    /// Dispatch a parsed command.
    pub fn dispatch(&self, ctx: &mut CommandCtx) -> Result<(), String> {
        // `/execute in <dimension> run <rest>` — vanilla's `in` node is a
        // redirect back to `execute` with a source swapped via
        // `CommandSourceStack.withLevel` (`ExecuteCommand`).
        // Re-parse + re-dispatch the tail here instead of in a handler: the
        // dispatcher is swapped for a placeholder inside `run_command`, so a
        // handler has no tree to re-enter.
        // `/execute … run <command>` — the path from the
        // `execute` literal to the terminal node passes
        // through `execute` and the `run` redirect; replay
        // the modifier chain (`ExecuteCommand`).
        if let Some(exec) = self.execute_root {
            if ctx.parsed.path.iter().any(|(i, _)| *i == exec)
                && self.nodes[ctx.parsed.node].executable
            {
                return self.dispatch_execute(ctx);
            }
        }
        let node = &self.nodes[ctx.parsed.node];
        if !node.executable {
            return Err(UNKNOWN_COMMAND.into());
        }
        if !self.may_run(ctx, ctx.parsed.node) {
            // Vanilla `Commands.finishParsing` (`Commands`): a
            // node the source cannot use is `dispatcherUnknownCommand` →
            // `command.unknown.command` (`BrigadierExceptions`).
            return Err(UNKNOWN_COMMAND.into());
        }
        match self.handlers.get(&ctx.parsed.node) {
            Some(h) => h(ctx).map_err(wrap_error),
            None => Err(wrap_error("Command has no handler".into())),
        }
    }

    pub(crate) fn register_builtins(&mut self) {
        // Registered against the canonical handlers in `builtins.rs`-style
        // closures below; they call into `server` state directly.
        let tps = self.literal("tps");
        // Server-native stats readout: op 2 default, also unlocked by `bukkit.command.tps`.
        self.permission(tps, "bukkit.command.tps");
        self.on(tps, 2, |ctx| {
            let s = ctx.server.core().stats.tps_string();
            ctx.output.push(s);
            // The arena block-journal restore queue: originals still waiting for the paced per-tick batch. Zero once a consumed
            // cell has drained; `tools/bots/meetups_e2e.js` reads it here over RCON. A readout on an existing command, not a
            // literal of its own, so the command tree is unchanged.
            let pending = ctx.server.overworld().world.journal_restore_queue.len();
            ctx.output.push(format!("journal restore pending {pending}"));
            Ok(())
        });
        // /tps phases — per-phase timing table (always compiled).
        let tps_phases = self.child(tps, NodeKind::Literal("phases".into()), 2);
        self.on(tps_phases, 2, |ctx| {
            let s = beichen_state::profile::phases_report_on(
                &ctx.server.services().tick_profile,
                ctx.server.core().tick_count,
            );
            ctx.output.push(s);
            Ok(())
        });
        // `ListPlayersCommand` (`list`, `list uuids`): `commands.list.players` over the visible players,
        // each as its name, or `name (uuid)` (`commands.list.nameAndId`), joined by ", ".
        fn list_players(ctx: &mut CommandCtx, with_uuids: bool) -> Result<(), String> {
            // A viewer that hid a subject's tab entry (`hide-tab-entry`) does not list it; the console sees all.
            let viewer = ctx.player.and_then(|id| ctx.server.players().players.get(&id));
            let entries: Vec<String> = ctx
                .server
                .players()
                .players
                .values()
                .filter(|p| viewer.is_none_or(|v| v.eid == p.eid || !v.hidden_tab_entries.contains(&p.eid)))
                .map(|p| {
                    if with_uuids {
                        format!("{} ({})", p.identity.name, p.identity.uuid)
                    } else {
                        p.identity.name.clone()
                    }
                })
                .collect();
            ctx.output.push(format!(
                "There are {} of a max of {} players online: {}",
                entries.len(),
                ctx.server.core().config.max_players,
                entries.join(", ")
            ));
            ctx.result = Some((true, ctx.server.players().players.len() as i32));
            Ok(())
        }
        let list = self.literal("list");
        self.on(list, 0, |ctx| list_players(ctx, false));
        let list_uuids = self.child(list, NodeKind::Literal("uuids".into()), 0);
        self.on(list_uuids, 0, |ctx| list_players(ctx, true));

        // /debugpoi — PoiManager dump (vanilla has `/debug` only; the POI
        // store is persisted in `poi/` region files). Server-native admin debug: op 2 at the node.
        let poi = self.literal("debugpoi");
        self.on(poi, 2, |ctx| {
            let l = ctx.server.level(ctx.source_level());
            let mut lines = Vec::new();
            for (pos, ty, free) in l.poi.dump() {
                lines.push(format!("{pos:?} {ty} free={free}"));
            }
            ctx.output.push(format!("poi entries: {}", lines.join(" | ")));
            Ok(())
        });

        // /execute — the full vanilla `ExecuteCommand` tree
        // (`ExecuteCommand`). Every modifier node
        // (`as`/`at`/`in`/`positioned`/`rotated`/`facing`/
        // `anchored`/`align`/`on`/`summon`) redirects back to
        // `execute` with a `CommandSourceStack` modification;
        // `run` redirects to the ROOT dispatcher (any command).
        // The tree below is registered for the wire packet and
        // tab-completion; `Dispatcher::dispatch` intercepts the
        // terminal `run` node and replays the modifier chain
        // recorded in `Parsed::path` (`ExecuteCommand`).
        let exec = self.literal("execute");
        self.require(exec, 2);
        self.register_execute(exec);

        // /gamemode <gamemode:GameModeArgument> [target:EntityArgument.players()]
        // (`GameModeCommand` — the `mode` argument is
        // `minecraft:gamemode` (registry id 42) so the client
        // completes `c<TAB>` → `creative` itself, and `target` is
        // a players-only multi-entity argument).
        let gm = self.literal("gamemode");
        self.require(gm, 2); // GameModeCommand (PERMISSION_CHECK = gamemaster)
        let gm_mode = self.child(gm, NodeKind::Argument { name: "gamemode".into(), arg: ArgumentKind::Gamemode }, 2);
        self.on(gm_mode, 2, |ctx| {
            // `GameModeCommand.setMode` on `getPlayerOrException()` (GameModeCommand):
            // with no target the source itself, which a console cannot be.
            let mode = gamemode_at(ctx, 0)?;
            let me = ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?;
            gamemode_set(ctx, &[me], mode);
            Ok(())
        });
        let gm_target = self.child(gm_mode, NodeKind::Argument { name: "target".into(), arg: ArgumentKind::Entity { single: false, players_only: true } }, 2);
        self.on(gm_target, 2, |ctx| {
            let mode = gamemode_at(ctx, 0)?;
            // `EntityArgument.players()` (GameModeCommand): the matched players, in order.
            let raw = ctx.parsed.args[1].clone();
            let targets = players_targets(ctx, &raw)?;
            gamemode_set(ctx, &targets, mode);
            Ok(())
        });

        // /teleport — the full vanilla tree
        // (`TeleportCommand.register`, TeleportCommand):
        //   teleport <location:Vec3>                 (self)
        //   teleport <destination:Entity>            (self)
        //   teleport <targets:Entity> <location:Vec3> [<rotation:Rotation>]
        //   teleport <targets:Entity> <location:Vec3> facing entity <facingEntity> [facingAnchor]
        //   teleport <targets:Entity> <location:Vec3> facing <facingLocation:Vec3>
        //   teleport <targets:Entity> <destination:Entity>
        // and `tp` as a redirect onto `teleport`
        // (`TeleportCommand`). The wire
        // packet emits the redirect edge so clients (26.2
        // via ViaVersion included) see the vanilla shape.
        let teleport = self.literal("teleport");
        self.require(teleport, 2); // TeleportCommand
        // teleport <location>
        let tp_location = self.child(teleport, NodeKind::Argument { name: "location".into(), arg: ArgumentKind::Vec3 }, 2);
        self.on(tp_location, 2, |ctx| {
            let id = ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?;
            let toks = ctx.parsed.args[..3].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let lvl = ctx.source_level();
            // `TeleportCommand.teleportTo` for the source (`TeleportCommand`): the same
            // `performTeleport` as every victim, with `rotation == null`, so the relative set
            // is `Relative.ROTATION` (`getRelatives`).
            teleport_victim(ctx, id, lvl, coords.0, coords.1, coords.2, None)?;
            teleport_pos_feedback(ctx, &[id], coords);
            Ok(())
        });
        // teleport <destination>
        let tp_dest = self.child(teleport, NodeKind::Argument { name: "destination".into(), arg: ArgumentKind::Entity { single: true, players_only: false } }, 2);
        self.on(tp_dest, 2, |ctx| {
            let id = ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?;
            let a0 = ctx.parsed.args[0].clone();
            tp_selector_at(ctx, 0)?;
            let dest = resolve_entity(ctx, &a0)?;
            teleport_to_entity(ctx, &[id], dest)?;
            Ok(())
        });
        // teleport <targets> …
        let tp_targets = self.child(teleport, NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } }, 2);
        // teleport <targets> <location>
        let tp_t_location = self.child(tp_targets, NodeKind::Argument { name: "location".into(), arg: ArgumentKind::Vec3 }, 2);
        self.on(tp_t_location, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let toks = ctx.parsed.args[1..4].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let lvl = ctx.source_level();
            for &t in &targets {
                teleport_victim(ctx, t, lvl, coords.0, coords.1, coords.2, None)?;
            }
            teleport_pos_feedback(ctx, &targets, coords);
            Ok(())
        });
        // teleport <targets> <location> <rotation>
        let tp_t_rot = self.child(tp_t_location, NodeKind::Argument { name: "rotation".into(), arg: ArgumentKind::Rotation }, 2);
        self.on(tp_t_rot, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let toks = ctx.parsed.args[1..4].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let rot = rotation_at(ctx, 4)?;
            let lvl = ctx.source_level();
            for &t in &targets {
                teleport_victim(ctx, t, lvl, coords.0, coords.1, coords.2, Some(rot))?;
            }
            teleport_pos_feedback(ctx, &targets, coords);
            Ok(())
        });
        // teleport <targets> <location> facing entity <facingEntity> [facingAnchor]
        let tp_facing = self.child(tp_t_location, NodeKind::Literal("facing".into()), 2);
        let tp_f_entity = self.child(tp_facing, NodeKind::Literal("entity".into()), 2);
        let tp_f_e = self.child(tp_f_entity, NodeKind::Argument { name: "facingEntity".into(), arg: ArgumentKind::Entity { single: true, players_only: false } }, 2);
        self.on(tp_f_e, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let toks = ctx.parsed.args[1..4].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let a4 = ctx.parsed.args[4].clone();
            tp_selector_at(ctx, 4)?;
            let fe = resolve_entity(ctx, &a4)?;
            let lvl = ctx.source_level();
            for &t in &targets {
                teleport_victim(ctx, t, lvl, coords.0, coords.1, coords.2, None)?;
                look_at_entity(ctx, t, fe, "feet")?;
            }
            teleport_pos_feedback(ctx, &targets, coords);
            Ok(())
        });
        let tp_f_anchor = self.child(tp_f_e, NodeKind::Argument { name: "facingAnchor".into(), arg: ArgumentKind::EntityAnchor }, 2);
        self.on(tp_f_anchor, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let toks = ctx.parsed.args[1..4].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let a4 = ctx.parsed.args[4].clone();
            tp_selector_at(ctx, 4)?;
            let fe = resolve_entity(ctx, &a4)?;
            let anchor = ctx.parsed.args[5].clone();
            let lvl = ctx.source_level();
            for &t in &targets {
                teleport_victim(ctx, t, lvl, coords.0, coords.1, coords.2, None)?;
                look_at_entity(ctx, t, fe, &anchor)?;
            }
            teleport_pos_feedback(ctx, &targets, coords);
            Ok(())
        });
        // teleport <targets> <location> facing <facingLocation>
        let tp_f_loc = self.child(tp_facing, NodeKind::Argument { name: "facingLocation".into(), arg: ArgumentKind::Vec3 }, 2);
        self.on(tp_f_loc, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let toks = ctx.parsed.args[1..4].to_vec();
            let coords = teleport_coords(ctx, &toks)?;
            let ftoks = ctx.parsed.args[4..7].to_vec();
            let fl = teleport_coords(ctx, &ftoks)?;
            let lvl = ctx.source_level();
            for &t in &targets {
                teleport_victim(ctx, t, lvl, coords.0, coords.1, coords.2, None)?;
                look_at_pos(ctx, t, fl.0, fl.1, fl.2)?;
            }
            teleport_pos_feedback(ctx, &targets, coords);
            Ok(())
        });
        // teleport <targets> <destination>
        let tp_t_dest = self.child(tp_targets, NodeKind::Argument { name: "destination".into(), arg: ArgumentKind::Entity { single: true, players_only: false } }, 2);
        self.on(tp_t_dest, 2, |ctx| {
            let a0 = ctx.parsed.args[0].clone();
            let targets = teleport_targets(ctx, &a0)?;
            let a1 = ctx.parsed.args[1].clone();
            tp_selector_at(ctx, 1)?;
            let dest = resolve_entity(ctx, &a1)?;
            teleport_to_entity(ctx, &targets, dest)?;
            Ok(())
        });
        // tp — redirect onto teleport (TeleportCommand).
        // Vanilla's `tp` literal carries NO children — parsing a
        // `tp …` line follows `Node.redirect` (see `parse_exact`),
        // and the wire packet emits the redirect edge so clients
        // (26.2 via ViaVersion included) see the vanilla shape.
        let tp = self.literal("tp");
        self.nodes[tp].redirect = Some(teleport);
        self.nodes[tp].executable = false;
        // `Commands.literal("tp").requires(hasPermission(LEVEL_GAMEMASTERS))` (TeleportCommand).
        self.nodes[tp].op = 2;

        // /say <message>
        let say = self.literal("say");
        self.require(say, 2); // SayCommand
        let say_msg = self.child(say, NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Message }, 2);
        self.on(say_msg, 2, |ctx| {
            let msg = ctx.parsed.args[0].clone();
            // `ChatType.bind(SAY_COMMAND, source)` names `source.getDisplayName()`; `execute as <entity>` is
            // `withEntity` with `NamesProvider.FOR_ENTITY` (`CommandSourceStack`), so the
            // entity's display name replaces the dispatching source's.
            let name = message_cmds::sender_display(ctx).to_plain();
            let line = format!("[{name}] {msg}");
            tracing::info!("{line}");
            ctx.server.broadcast_chat(&line);
            if ctx.player.is_some() {
                record_feedback(&mc_protocol::text::Text::literal(line));
            } else if ctx.source_name != "Server" {
                // Console stdin (`source_name == "Server"`) logs every non-empty command
                // reply via `tracing::info!` (`console.rs`), so pushing `line` there too
                // would print `[Server] <msg>` twice. RCON and test harnesses keep it.
                ctx.output.push(line);
            }
            ctx.result = Some((true, 1));
            Ok(())
        });

        // /teammsg <message> and /tm — vanilla `TeamMsgCommand.register`
        // (`TeamMsgCommand`): any source may run it; players on a
        // scoreboard team send to their team (`chat::team_message`).
        let teammsg = self.literal("teammsg");
        let teammsg_msg = self.child(teammsg, NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Message }, 0);
        self.on(teammsg_msg, 0, |ctx| {
            let msg = ctx.parsed.args[0].clone();
            let Some(eid) = ctx.player else {
                return Err("Only players can use this command".to_string());
            };
            ctx.server.team_message(eid, &msg).map(|_| ())
        });
        let tm = self.literal("tm");
        self.nodes[tm].redirect = Some(teammsg);
        self.nodes[tm].executable = false;

        // /give <targets:EntityArgument.players()> <item:ItemStack> [count:IntegerRange 1..]
        // — vanilla `GiveCommand.register` (`GiveCommand`):
        // players-only targets, an `item_stack()` argument (the
        // `minecraft:item[component=…]` syntax `give_impl` parses),
        // and a count that must be >= 1.
        let give = self.literal("give");
        self.require(give, 2); // GiveCommand
        let give_p = self.child(give, NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } }, 2);
        let give_i = self.child(give_p, NodeKind::Argument { name: "item".into(), arg: ArgumentKind::Item }, 2);
        self.on(give_i, 2, |ctx| give_impl(ctx, 1));
        let give_c = self.child(give_i, NodeKind::Argument { name: "count".into(), arg: ArgumentKind::IntegerRange { min: Some(1), max: None } }, 2);
        self.on(give_c, 2, |ctx| {
            let n = ctx.parsed.args[2].parse::<i32>().map_err(|_| "bad count")?;
            give_impl(ctx, n)
        });

        // /stop
        let stop = self.literal("stop");
        self.on(stop, 4, |ctx| {
            use mc_protocol::text::Text;
            player_cmds::send_feedback(
                ctx,
                Text::literal("[Server] ")
                    .named("gold")
                    .then(Text::literal("Stopping server").named("yellow")),
            );
            ctx.server.request_stop();
            Ok(())
        });

        // /hotrestart — deliberately takes NO binary argument. The standby
        // binary is chosen only by the supervisor's trusted configuration
        // (`--supervise --upgrade-binary` / `supervisor upgrade` on PID 1
        // stdin); an in-game caller must never select an executable for
        // PID 1 to spawn. `/hotrestart <path>` simply fails to parse.
        let hotrestart = self.literal("hotrestart");
        self.on(hotrestart, 4, |ctx| {
            use mc_protocol::text::Text;
            let caller = ctx.source_name;
            match ctx.server.request_hot_restart(caller) {
                Ok(msg) => {
                    player_cmds::send_feedback(
                        ctx,
                        Text::literal("[HotRestart] ")
                            .named("gold")
                            .then(Text::literal(msg).named("green")),
                    );
                    Ok(())
                }
                Err(err) => Err(err),
            }
        });
        // World-mutation commands (/setblock, /fill) — world_cmds.rs (W1).
        world_cmds::register(self);
        // /item replace — item_cmds.rs (ItemCommands).
        item_cmds::register(self);
        // /compute — compute_cmds.rs (ComputeCommand, LootContextSources).
        compute_cmds::register(self);
        // /dialog show|clear — dialog_cmds.rs (DialogCommand).
        dialog_cmds::register(self);
        // /transfer — transfer_cmds.rs (TransferCommand).
        transfer_cmds::register(self);
        // /fetchprofile — fetchprofile_cmds.rs (FetchProfileCommand).
        fetchprofile_cmds::register(self);
        // /enchant — enchant_cmds.rs (EnchantCommand).
        enchant_cmds::register(self);
        // /attribute — attribute_cmds.rs (AttributeCommand).
        attribute_cmds::register(self);
        // /locate — locate_cmds.rs (LocateCommand).
        locate_cmds::register(self);
        // /save-all, /save-on, /save-off, /defaultgamemode — admin_cmds.rs (SaveAllCommand,
        // DefaultGameModeCommands).
        admin_cmds::register(self);
        // /ride, /rotate — entity_motion_cmds.rs (RideCommand, RotateCommand).
        entity_motion_cmds::register(self);
        // /random — random_cmds.rs (RandomCommand).
        random_cmds::register(self);
        // Debug entity spawns (/summon) — entity_cmds.rs (E2).
        entity_cmds::register(self);
        // Player/damage commands (/kill, /effect, /gamerule, /xp, /damage,
        // /kick, /op, /deop, /tp <player> <pos>) — player_cmds.rs (E1).
        player_cmds::register(self);
        clear_cmds::register(self);
        // `AdvancementCommands.register` (AdvancementCommands).
        advancement_cmds::register(self);
        // `RecipeCommand.register` (RecipeCommand).
        recipe_cmds::register(self);
        // `PostEffectCommand.register` (PostEffectCommand).
        posteffect_cmds::register(self);
        // `ScoreboardCommand.register` + `TriggerCommand.register` (ScoreboardCommand, TriggerCommand).
        scoreboard_cmds::register(self);
        // `TeamCommand.register` (TeamCommand).
        team_cmds::register(self);
        // `TagCommand.register` (TagCommand).
        tag_cmds::register(self);
        // `LootCommand.register` (LootCommand).
        loot_cmds::register(self);
        // `VersionCommand`, `WardenSpawnTrackerCommand`, `SwingCommand` (misc_cmds.rs).
        misc_cmds::register(self);
        // `ExperienceCommand.register` (ExperienceCommand), `xp` alias included.
        experience_cmds::register(self);
        // `PlaceCommand.register` (PlaceCommand): feature only so far.
        place_cmds::register(self);
        // Ban, whitelist and pardon trees (BanPlayerCommands, WhitelistCommand, ...).
        access_cmds::register(self);
        // `RaidCommand.register` (RaidCommand).
        raid_cmds::register(self);
        tick_cmds::register(self);
        help_cmd::register(self);
        // `CloneCommands.register` (CloneCommands).
        clone_cmds::register(self);
        // `FillBiomeCommand.register` (FillBiomeCommand).
        fillbiome_cmds::register(self);
        // `WorldBorderCommand.register` (WorldBorderCommand).
        worldborder_cmds::register(self);
        // `/pregen` — built-in pregeneration (pregen_cmds.rs).
        pregen_cmds::register(self);
        // `TellRawCommand.register` (TellRawCommand).
        tellraw_cmds::register(self);
        // `TitleCommand.register` (TitleCommand).
        title_cmds::register(self);
        // `MsgCommand.register` + `EmoteCommands.register` (MsgCommand, EmoteCommands).
        message_cmds::register(self);
        // `ParticleCommand.register` (ParticleCommand).
        particle_cmds::register(self);
        // `PlaySoundCommand.register` + `StopSoundCommand.register` (PlaySoundCommand, StopSoundCommand).
        sound_cmds::register(self);
        // `SetWorldSpawnCommand.register` + `SetSpawnCommand.register` (SetWorldSpawnCommand, SetSpawnCommand).
        spawn_cmds::register(self);
        // `SpreadPlayersCommand.register` (SpreadPlayersCommand).
        spread_cmds::register(self);
        // `SeedCommand.register` (SeedCommand; checkPermissions on a dedicated server, Commands).
        seed_cmds::register(self);
        // `DataCommands.register` (DataCommands) — `/data
        // get|merge|modify|remove` over entity/block/storage.
        data_cmds::register(self);
        // `BossBarCommands.register` (BossBarCommands) — the
        // custom bars `execute store … bossbar` writes.
        bossbar_cmds::register(self);
        functions::register(self);
        stopwatch_cmds::register(self);
        waypoint_cmds::register(self);
        datapack_cmds::register(self);
        // `/profiler` — the built-in sampling profiler (crate::profiler).
        profiler_cmds::register(self);
        // `/anticheat` — native anticheat status/log/mode control (`crate::anticheat_bridge`).
        anticheat_cmds::register(self);
        // `/plugin` — runtime WASM plugin list/load/reload/unload control.
        plugin_cmds::register(self);
        // Opt-in beta bug intake (`/bug`, `/bugreports`); registers only when
        // BEICHEN_BUG_REPORTS=1|true|yes is set in the server environment.
        bug_cmds::register(self);
    }
}

