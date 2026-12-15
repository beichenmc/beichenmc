//! `/kill`, `/effect give|clear`, `/gamerule`, `/xp add`, `/damage`,
//! `/kick`, `/op`, `/deop`, `/tp <player> <x> <y> <z>` — player/damage-side
//! commands (slice E1). Split out of `command/mod.rs` so health/death/effects
//! ownership stays in one place; registered from `Dispatcher::register_builtins`
//! next to `world_cmds`/`entity_cmds`.
//!
//! Vanilla anchors (26.1.2): `KillCommand` (kills via `generic_kill`),
//! `EffectCommands` (`effect give <targets> <effect> [seconds] [amplifier]
//! [hideParticles]` / `effect clear [<targets> [<effect>]]`),
//! `GameRuleCommand` (`gamerule [<rule> [<value>]]`),
//! `ExperienceCommand` (`xp add <targets> <amount> [levels|points]`),
//! `DamageCommand` (`damage <target> <amount> [<damageType>] [at <pos>]
//! [by <entity>] [from <cause>]`), `KickCommand`, `OpCommand`,
//! `DeOpCommands`, vanilla `/tp` (`TeleportCommand` position variant;
//! entity variants already exist).

use crate::selectors;
use crate::{
    float_in, lang_msg, resource_at, time_at, time_at_min, ArgumentKind, CommandCtx, Dispatcher,
    NodeKind,
};
use beichen_player::conn::ConnExt;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;
use crate::response::{ElementType, ResponseTracker};
use beichen_player::entity::store::{EntityKind, EntData};
use crate::host::CommandHost;
use mc_rules::effects::{EffectMap, MobEffectInstance};

/// Resolve `minecraft:<name>` or bare `name` for damage types / mob effects.
pub(crate) fn namespaced(tok: &str) -> String {
    if tok.contains(':') {
        tok.to_string()
    } else {
        format!("minecraft:{tok}")
    }
}

/// `Difficulty.getDisplayName` (world/Difficulty): `options.difficulty.<key>`.
fn difficulty_display(name: &str) -> String {
    lang_msg(&format!("options.difficulty.{name}"), &[])
}

/// `Difficulty.getId` (world/Difficulty): peaceful 0, easy 1, normal 2, hard 3.
fn difficulty_id(name: &str) -> i32 {
    match name {
        "peaceful" => 0,
        "easy" => 1,
        "hard" => 3,
        _ => 2,
    }
}

/// `DifficultyCommand.setDifficulty` (DifficultyCommand): a difficulty that is already the
/// server's is `commands.difficulty.failure`; otherwise the server takes it and
/// `commands.difficulty.success` is sent to the admins. The command returns 0, so the
/// result is success 0 with value 0.
fn set_difficulty(ctx: &mut CommandCtx, name: &str) -> Result<(), String> {
    let hardcore = ctx.server.core().config.hardcore || ctx.server.overworld().world.level_dat.hardcore;
    if hardcore {
        return Err(lang_msg("commands.difficulty.failure", &[&difficulty_display("hard")]));
    }
    if ctx.server.core().config.difficulty == name {
        return Err(lang_msg("commands.difficulty.failure", &[&difficulty_display(name)]));
    }
    ctx.server.core_mut().config.difficulty = name.to_string();
    let pkt = mc_protocol::packets::play_clientbound_world::ChangeDifficulty {
        difficulty: mc_protocol::packets::play_clientbound_world::Difficulty(
            ctx.server.core().config.difficulty_id(),
        ),
        locked: false,
    };
    for p in ctx.server.players().players.values() {
        p.conn.send(mc_protocol::packets::play_clientbound_world::ChangeDifficulty::ID, &pkt);
    }
    send_success(ctx, Text::literal(lang_msg("commands.difficulty.success", &[&difficulty_display(name)])));
    ctx.result = Some((true, 0));
    Ok(())
}

/// `KillCommand.kill` (KillCommand): every victim is killed and tracked, then one
/// `RESPONSE_KILL` reply (`KillCommand`, `commands.kill.success.single/multiple`) through
/// `sendFeedback(source, true, …)`. NON_ZERO: a lone victim is named by its display name, several
/// are counted. The command's return value is the tracked total.
fn kill_victims(ctx: &mut CommandCtx, victims: &[i32]) {
    let mut tracker: ResponseTracker<Text> = ResponseTracker::new();
    for &id in victims {
        // Named before the kill: a removed entity has no display name afterwards, while vanilla
        // still holds the object for `getDisplayName()` (`KillCommand`).
        let name = crate::entity_display_name(ctx.server, id);
        kill_one(ctx.server, id);
        tracker.track(name, 1);
    }
    ctx.result = Some((true, tracker.total_value()));
    let message = tracker.dispatch(
        ElementType::NonZero,
        |name, _| Text::translatable_with("commands.kill.success.single", vec![name.clone()]),
        |count, _| Text::translatable_with("commands.kill.success.multiple", vec![Text::literal(count.to_string())]),
    );
    send_success(ctx, message);
}

/// `Entity.kill()` for one victim. A player dies; a `LivingEntity` takes `hurtServer(genericKill(), MAX)`
/// (`LivingEntity.kill`); an ender dragon and an end crystal run their own kill
/// (`EnderDragon`, `EndCrystal`); any other entity spills its contents and is
/// removed as `KILLED`.
fn kill_one(server: &mut dyn CommandHost, id: i32) {
    if server.players().players.contains_key(&id) {
        server.kill_player(id);
    } else if matches!(server.entity_of(id).map(|e| &e.data), Some(EntData::Mob(_))) {
        let src = server.mk_simple_source("minecraft:generic_kill");
        server.hurt_mob(id, &src, 1000.0, None);
    } else if matches!(server.entity_of(id).map(|e| e.kind), Some(beichen_player::entity::store::EntityKind::EnderDragon)) {
        server.kill_dragon(id);
    } else if matches!(server.entity_of(id).map(|e| e.kind), Some(beichen_player::entity::store::EntityKind::EndCrystal)) {
        server.on_crystal_destroyed(id, None);
        server.mark_entity_removed(id, beichen_player::entity::store::RemovalCause::Death);
    } else {
        server.drop_entity_contents(id);
        server.mark_entity_removed(id, beichen_player::entity::store::RemovalCause::Death);
    }
}

/// Register all E1 commands (called once from `register_builtins`).
pub fn register(d: &mut Dispatcher) {
    // /kill [targets:EntityArgument.entities()] — vanilla `KillCommand.register`
    // (`KillCommand`): `kill` with no target kills the source
    // (`getEntityOrException`, `KillCommand`; console/RCON sources error with
    // "A player is required to run this command here"), and `kill <targets>` kills every match
    // (`EntityArgument.entities()`, so an empty match is `NO_ENTITIES_FOUND`, `KillCommand`).
    let kill = d.literal("kill");
    d.on(kill, 2, |ctx| {
        let target = match ctx.player {
            Some(id) => id,
            None => return Err("A player is required to run this command here".into()),
        };
        kill_victims(ctx, &[target]);
        Ok(())
    });
    let kill_t = d.child(
        kill,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
        2,
    );
    d.on(kill_t, 2, |ctx| {
        let tok = ctx.parsed.args[0].clone();
        let victims: Vec<i32> = if selectors::EntitySelector::is_selector(&tok) {
            // `EntitySelector` resolves the match; no match is `NO_ENTITIES_FOUND`.
            let targets = crate::resolve_entities(ctx, &tok)?;
            if targets.is_empty() {
                return Err(lang_msg("argument.entity.notfound.entity", &[]));
            }
            targets
        } else {
            // A bare argument goes through the shared entity-argument resolver, so it accepts the UUID
            // form (`EntitySelectorParser.parseNameOrUUID`) and names ANY entity, not just a
            // player; none at all is `NO_ENTITIES_FOUND`.
            crate::entities_arg(ctx, &tok)?
        };
        kill_victims(ctx, &victims);
        Ok(())
    });

    // /effect give <targets:EntityArgument.entities()> <effect:ResourceOrTag(mob_effect)>
    //   [<seconds:IntegerRange 1..=1000000> [<amplifier:IntegerRange 0..=255> [<hideParticles:Bool>]]]
    // — vanilla `EffectCommands.give` (`EffectCommands`).
    // 26.4's `effect` argument is `minecraft:resource_or_tag` with the
    // `minecraft:mob_effect` registry (`vEffect`): one effect id, or a
    // `#tag` naming a whole set, so the client completes
    // `effect give Bot1 minecraft:` (and `#`) itself; the ranges make the
    // tree reject out-of-range values like vanilla does.
    let effect = d.literal("effect");
    d.require(effect, 2); // EffectCommands
    let eff_give = d.child(effect, NodeKind::Literal("give".into()), 2);
    let eff_give_p = d.child(
        eff_give,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
        2,
    );
    let eff_give_e = d.child(
        eff_give_p,
        NodeKind::Argument {
            name: "effect".into(),
            arg: ArgumentKind::ResourceOrTag { registry: "minecraft:mob_effect" },
        },
        2,
    );
    d.on(eff_give_e, 2, |ctx| effect_give(ctx, &ctx.parsed.args.clone()));
    // `EffectCommands`: `infinite` in the seconds position
    // (`MobEffectInstance.INFINITE_DURATION`), then the same
    // amplifier/hideParticles tail. The literal is not in `parsed.args`,
    // so the handler splices the marker in.
    let eff_give_inf = d.child(eff_give_e, NodeKind::Literal("infinite".into()), 2);
    let infinite = |ctx: &mut CommandCtx| {
        let mut args = ctx.parsed.args.clone();
        args.insert(2, "infinite".into());
        effect_give(ctx, &args)
    };
    d.on(eff_give_inf, 2, infinite);
    let eff_give_inf_a = d.child(
        eff_give_inf,
        NodeKind::Argument { name: "amplifier".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: Some(255) } },
        2,
    );
    d.on(eff_give_inf_a, 2, infinite);
    let eff_give_inf_h = d.child(
        eff_give_inf_a,
        NodeKind::Argument { name: "hideParticles".into(), arg: ArgumentKind::Bool },
        2,
    );
    d.on(eff_give_inf_h, 2, infinite);
    let eff_give_s = d.child(
        eff_give_e,
        NodeKind::Argument { name: "seconds".into(), arg: ArgumentKind::IntegerRange { min: Some(1), max: Some(1000000) } },
        2,
    );
    d.on(eff_give_s, 2, |ctx| effect_give(ctx, &ctx.parsed.args.clone()));
    let eff_give_a = d.child(
        eff_give_s,
        NodeKind::Argument { name: "amplifier".into(), arg: ArgumentKind::IntegerRange { min: Some(0), max: Some(255) } },
        2,
    );
    d.on(eff_give_a, 2, |ctx| effect_give(ctx, &ctx.parsed.args.clone()));
    let eff_give_h = d.child(
        eff_give_a,
        NodeKind::Argument { name: "hideParticles".into(), arg: ArgumentKind::Bool },
        2,
    );
    d.on(eff_give_h, 2, |ctx| effect_give(ctx, &ctx.parsed.args.clone()));

    // /effect clear [<targets> [<effect>]] — vanilla `EffectCommands.clear`
    // (`EffectCommands`). No targets = clear self.
    let eff_clear = d.child(effect, NodeKind::Literal("clear".into()), 2);
    d.on(eff_clear, 2, |ctx| {
        let target = match ctx.player {
            Some(id) => id,
            None => return Err(lang_msg("permissions.requires.player", &[])),
        };
        clear_all_effects(ctx, &[target])
    });
    let eff_clear_p = d.child(
        eff_clear,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: false } },
        2,
    );
    d.on(eff_clear_p, 2, |ctx| {
        let raw = ctx.parsed.args[0].clone();
        let targets = effect_targets(ctx, &raw)?;
        clear_all_effects(ctx, &targets)
    });
    let eff_clear_e = d.child(
        eff_clear_p,
        NodeKind::Argument {
            name: "effect".into(),
            arg: ArgumentKind::ResourceOrTag { registry: "minecraft:mob_effect" },
        },
        2,
    );
    d.on(eff_clear_e, 2, |ctx| {
        let args = ctx.parsed.args.clone();
        // `EffectCommands.clear` (`EffectCommands`): the targets resolve first
        // (`EntityArgument.getEntities`), then the effect set
        // (`EffectCommands.getMobEffect`, a `ResourceOrTag` — its unknown id/tag
        // is the parse error the tree already raised). An empty set is
        // `commands.effect.no_effects`, thrown before anything is removed.
        let targets = effect_targets(ctx, &args[0])?;
        let effects = effect_set_at(ctx, 1)?;
        if effects.is_empty() {
            return Err(lang_msg("commands.effect.no_effects", &[]));
        }
        clear_specific_effect(ctx, &targets, &effects)
    });

    // /gamerule <rule> [<value>] — `GameRuleCommand.register` (`GameRuleCommand`) and `buildRuleArguments`
    // (`GameRuleCommand`): one literal per rule, under its name and under `minecraft:<name>` (the report's two
    // spellings), each with the bare query and a `value` of the rule's type: a bool, or an integer in the rule's bounds.
    let gr = d.literal("gamerule");
    d.require(gr, 2); // GameRuleCommand
    // `GameRules.registerInteger("max_minecart_speed", …, 8, 1, 1000,
    // FeatureFlagSet.of(FeatureFlags.MINECART_IMPROVEMENTS))` (`GameRules`): the rule exists only
    // when that experiment is enabled, and this port's active feature set is `DEFAULT_FLAGS =
    // VANILLA_SET` — the sole enabled feature announced is `minecraft:vanilla`
    // (`UpdateEnabledFeatures`). Vanilla's `GameRuleCommand.buildRuleArguments` therefore builds
    // no literal for it on a default world, in either spelling; do the same HERE, at registration,
    // so it is absent from the wire tree, parsing and suggestions alike — never filtered downstream
    // (`beichen_world::gamerules::VANILLA_RULES` still lists it: the storage registry is wider than
    // the live rule set, and `load_file`/`to_nbt` already gate its persistence on the live map).
    // The gated names live in one place (`beichen_world::gamerules::EXPERIMENT_GATED_RULES`),
    // which the command-report projection in `command_tree_parity` consults as well. If
    // experiment enabling is ever wired through, this skip is the one site that must become
    // feature-driven.
    for &(rule, ty) in beichen_world::gamerules::VANILLA_RULES {
        if beichen_world::gamerules::is_experiment_gated(rule) {
            continue;
        }
        let (min, max) = rule_int_bounds(rule);
        for name in [rule.to_string(), format!("minecraft:{rule}")] {
            let node = d.child(gr, NodeKind::Literal(name), 2);
            d.on(node, 2, move |ctx| gamerule_query(ctx, rule));
            let arg = match ty {
                beichen_world::gamerules::RuleType::Bool => ArgumentKind::Bool,
                beichen_world::gamerules::RuleType::Int => ArgumentKind::IntegerRange { min, max },
            };
            let value = d.child(node, NodeKind::Argument { name: "value".into(), arg }, 2);
            d.on(value, 2, move |ctx| {
                let v = ctx.parsed.args[0].clone();
                gamerule_set(ctx, rule, &v)
            });
        }
    }

    // /damage <target> <amount> [<damageType>] — `DamageCommand` subset
    // (position/causing/direct routing omitted — direct generic source).
    let dmg = d.literal("damage");
    d.require(dmg, 2); // DamageCommand
    let dmg_t = d.child(
        dmg,
        NodeKind::Argument { name: "target".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        2,
    );
    let dmg_a = d.child(
        dmg_t,
        NodeKind::Argument { name: "amount".into(), arg: ArgumentKind::FloatMin { min: 0.0 } },
        2,
    );
    d.on(dmg_a, 2, |ctx| damage_cmd(ctx, &ctx.parsed.args.clone(), None, DamageRoute::Plain));
    let dmg_ty = d.child(
        dmg_a,
        NodeKind::Argument { name: "damageType".into(), arg: ArgumentKind::Resource { registry: "minecraft:damage_type" } },
        2,
    );
    d.on(dmg_ty, 2, |ctx| {
        // `ResourceArgument.resource(Registries.DAMAGE_TYPE)` (`DamageCommand`): an unknown type is a parse error.
        crate::resource_at(ctx, 2, "minecraft:damage_type", |id| mc_rules::damage::damage_type(id).is_some())?;
        let args = ctx.parsed.args.clone();
        let ty = args.get(2).cloned();
        damage_cmd(ctx, &args, ty.as_deref(), DamageRoute::Plain)
    });
    // `at <location>` (DamageCommand): `DamageSource(type, location)`.
    let dmg_at = d.child(dmg_ty, NodeKind::Literal("at".into()), 2);
    let dmg_at_loc = d.child(dmg_at, NodeKind::Argument { name: "location".into(), arg: ArgumentKind::Vec3 }, 2);
    d.on(dmg_at_loc, 2, |ctx| damage_routed(ctx, DamageForm::At));
    // `by <entity> [from <cause>]` (DamageCommand): `DamageSource(type, entity[, cause])`.
    let dmg_by = d.child(dmg_ty, NodeKind::Literal("by".into()), 2);
    let dmg_by_e = d.child(
        dmg_by,
        NodeKind::Argument { name: "entity".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        2,
    );
    d.on(dmg_by_e, 2, |ctx| damage_routed(ctx, DamageForm::By));
    let dmg_from = d.child(dmg_by_e, NodeKind::Literal("from".into()), 2);
    let dmg_from_c = d.child(
        dmg_from,
        NodeKind::Argument { name: "cause".into(), arg: ArgumentKind::Entity { single: true, players_only: false } },
        2,
    );
    d.on(dmg_from_c, 2, |ctx| damage_routed(ctx, DamageForm::From));

    // /kick <player> [<reason>] — `KickCommand`.
    let kick = d.literal("kick");
    d.require(kick, 3); // KickCommand (LEVEL_ADMINS)
    let kick_p = d.child(
        kick,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        2,
    );
    d.on(kick_p, 3, |ctx| kick_cmd(ctx, &ctx.parsed.args.clone(), None));
    let kick_r = d.child(
        kick_p,
        NodeKind::Argument { name: "reason".into(), arg: ArgumentKind::Message },
        3,
    );
    d.on(kick_r, 3, |ctx| {
        let args = ctx.parsed.args.clone();
        let reason = args.get(1).cloned();
        kick_cmd(ctx, &args, reason.as_deref())
    });

    // /op <target> — `OpCommand` (`Commands.LEVEL_ADMINS` = 3).
    let op = d.literal("op");
    d.require(op, 3);
    let op_p = d.child(
        op,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::GameProfile },
        3,
    );
    // `OpCommand` suggests the online players (`GameProfileArgument.listSuggestions`).
    d.ask_server(op_p);
    d.on(op_p, 3, |ctx| op_cmd(ctx));

    // /deop <target> — `DeOpCommands` (`Commands.LEVEL_ADMINS` = 3).
    let deop = d.literal("deop");
    d.require(deop, 3);
    let deop_p = d.child(
        deop,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::GameProfile },
        3,
    );
    d.ask_server(deop_p);
    d.on(deop_p, 3, |ctx| deop_cmd(ctx));

    // /difficulty <peaceful|easy|normal|hard> — vanilla
    // `DifficultyCommand.register` (`DifficultyCommand`): four literal children; the root
    // itself is executable, requires gamemasters (`DifficultyCommand`), and queries the
    // current difficulty (`DifficultyCommand`).
    let difficulty = d.literal("difficulty");
    d.on(difficulty, 2, |ctx| {
        // `DifficultyCommand`: `commands.difficulty.query` as feedback (not broadcast),
        // returning the difficulty's id.
        let current = ctx.server.core().config.difficulty.clone();
        let line = lang_msg("commands.difficulty.query", &[&difficulty_display(&current)]);
        send_feedback(ctx, Text::literal(line));
        ctx.result = Some((true, difficulty_id(&current)));
        Ok(())
    });
    for name in ["peaceful", "easy", "normal", "hard"] {
        let child = d.child(difficulty, NodeKind::Literal(name.to_string()), 2);
        d.on(child, 2, move |ctx| set_difficulty(ctx, name));
    }

    register_weather(d);

    register_time(d);
}

/// `/weather <clear|rain|thunder> [duration]` — `WeatherCommand.register`
/// (`WeatherCommand`): each type has a bare execute (the default
/// duration distribution) and a `TimeArgument.time(1)` duration child.
///
/// `setWeatherParameters(clearTime, weatherTime, raining, thundering)`
///  with `rainTime`/`thunderTime` from the duration (or the
/// distribution `getDuration` samples), plus the `advance_weather` rule gate
/// (`ServerLevel`) — with the rule off, no rain tick runs and the
/// flags never clear, which is vanilla's behaviour too.
fn register_weather(d: &mut Dispatcher) {
    let weather = d.literal("weather");
    d.require(weather, 2); // WeatherCommand
    for (kind, verb, key) in [
        ("clear", WeatherSet::Clear, "commands.weather.set.clear"),
        ("rain", WeatherSet::Rain, "commands.weather.set.rain"),
        ("thunder", WeatherSet::Thunder, "commands.weather.set.thunder"),
    ] {
        let node = d.child(weather, NodeKind::Literal(kind.into()), 2);
        d.on(node, 2, move |ctx| {
            // `-1` = "sample the default distribution" (`getDuration`).
            apply_weather(ctx, verb, -1)?;
            ctx.output.push(lang_msg(key, &[]));
            ctx.result = Some((true, -1));
            Ok(())
        });
        // `Commands.argument("duration", TimeArgument.time(1))`
        // (`WeatherCommand`) — minimum 1 tick.
        let dur = d.child(
            node,
            NodeKind::Argument { name: "duration".into(), arg: ArgumentKind::Time { min: 1 } },
            2,
        );
        d.on(dur, 2, move |ctx| {
            // `TimeArgument.time(1)` — a duration below 1 tick is
            // `argument.time.tick_count_too_low`.
            let ticks = time_at_min(ctx, 0, 1)?;
            apply_weather(ctx, verb, ticks)?;
            ctx.output.push(lang_msg(key, &[]));
            ctx.result = Some((true, ticks));
            Ok(())
        });
    }
}

/// `/time` — `TimeCommand.register` (`TimeCommand`) on the 26.2
/// clock tree.
///
/// 26.2 replaced the old `set <value|day|night|noon|midnight>` /
/// `query <daytime|gametime|day>` shape (and the `doDaylightCycle` rule) with
/// world clocks: `/time <set|add|query|pause|resume|rate> …` acting on the
/// dimension's default clock, and `/time of <clock> …` for an explicit one.
/// `daytime`/`day` no longer exist anywhere in the tree, and the rule is
/// `minecraft:advance_time` (`GameRuleRegistryFix` renames the old
/// `doDaylightCycle` on load).
///
/// Output keys (`commands.time.*`, `en_us.json`):
/// - `set`   → `commands.time.set.absolute`  "Set %s to %s tick(s)"
/// - `add`   → the same key (vanilla's `addTime` sends `set.absolute`)
/// - `query time` → `commands.time.query.absolute` "Clock %s is at %s tick(s)"
/// - `query gametime` → `commands.time.query.gametime` "The game time is %s tick(s)"
/// - `pause`/`resume`/`rate` → `commands.time.pause|resume|rate`
fn register_time(d: &mut Dispatcher) {
    let time = d.literal("time");
    d.require(time, 2); // TimeCommand
    let query = add_clock_nodes(d, time, false);
    // `/time query gametime` (`TimeCommand.queryGameTime`, `TimeCommand`; `GameTime`, not a clock) exists on the default-clock tree only.
    let query_gt = d.child(query, NodeKind::Literal("gametime".into()), 2);
    d.on(query_gt, 2, |ctx| {
        let n = ctx.server.overworld().world_ticks.game_time();
        // `sendSuccess(..., false)` + `return wrapTime(gameTime)` (`TimeCommand`).
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.time.query.gametime",
                vec![Text::literal(n.to_string())],
            ),
        );
        ctx.result = Some((true, wrap_time(n)));
        Ok(())
    });
    // `/time of <clock> …` — the same clock nodes against an explicit clock
    // (`ResourceArgument.resource(WORLD_CLOCK)`). The port keeps one clock, the
    // overworld's, so an explicit clock reads and writes that one.
    let of = d.child(time, NodeKind::Literal("of".into()), 2);
    let of_clock = d.child(
        of,
        NodeKind::Argument { name: "clock".into(), arg: ArgumentKind::Resource { registry: "minecraft:world_clock" } },
        2,
    );
    add_clock_nodes(d, of_clock, true);
}

/// The default clock's registered name — `getDefaultClock` resolves
/// `DimensionType.defaultClock()`; the overworld's is
/// `minecraft:overworld` (`data/minecraft/world_clock/overworld.json`).
const CLOCK: &str = "minecraft:overworld";

/// The clock a `/time` node acts on and the index of the node's first own argument: the source's default clock
/// (`TimeCommand.getDefaultClock`, `TimeCommand`), or the `clock` argument of `/time of <clock>`
/// (`ResourceArgument.getClock`, an unknown id is the parse error).
fn clock_of(ctx: &CommandCtx, explicit: bool) -> Result<(String, usize), String> {
    if explicit {
        Ok((resource_at(ctx, 0, "minecraft:world_clock", is_world_clock)?, 1))
    } else {
        Ok((CLOCK.to_string(), 0))
    }
}

/// `TimeCommand.addClockNodes` (TimeCommand) under `parent`: `set <time>|<timemarker>`,
/// `add <time>`, `pause`, `resume`, `rate <rate>`, `query time|<timeline> [repetition]`.
/// Returns the `query` literal.
fn add_clock_nodes(d: &mut Dispatcher, parent: usize, explicit: bool) -> usize {
    // `/time set <time>` (`TimeArgument.time()`, minimum 0) and
    // `/time set <timemarker>` (`IdentifierArgument.id()`).
    let set = d.child(parent, NodeKind::Literal("set".into()), 2);
    let set_time = d.child(
        set,
        NodeKind::Argument { name: "time".into(), arg: ArgumentKind::Time { min: 0 } },
        2,
    );
    d.on(set_time, 2, move |ctx| {
        let (clock, at) = clock_of(ctx, explicit)?;
        let ticks = time_at(ctx, at)?;
        let n = set_clock_total_ticks(ctx, &clock, ticks)?;
        // `sendSuccess(..., true)` + `return totalTicks` (`TimeCommand`).
        send_success(ctx, clock_line("commands.time.set.absolute", &clock, &n.to_string()));
        ctx.result = Some((true, wrap_time(i64::from(n))));
        Ok(())
    });
    let set_marker = d.child(
        set,
        NodeKind::Argument { name: "timemarker".into(), arg: ArgumentKind::ResourceLocation },
        2,
    );
    // `TimeCommand.suggestTimeMarkers` (`TimeCommand`).
    d.ask_server(set_marker);
    d.suggests(set_marker, crate::suggest::Values::TimeMarkers);
    d.on(set_marker, 2, move |ctx| {
        // `IdentifierArgument.id()`, then `setTimeToTimeMarker` (TimeCommand).
        // `moveToTimeMarker` yields NO_TIME_MARKER_FOUND, which takes the marker identifier
        // as a string (`TimeCommand`); NOT_MOVED when the clock already sits on
        // the marker (`ERROR_ALREADY_AT_TIME_MARKER`); otherwise MOVED.
        let (clock, at) = clock_of(ctx, explicit)?;
        let id = namespaced(&ctx.parsed.args[at]);
        // The day timeline's markers belong to the overworld clock (Timelines): the end clock has none.
        let tick = if clock == END_CLOCK { None } else { time_marker_ticks(&id) };
        let Some(tick) = tick else {
            return Err(lang_msg("commands.time.no_time_marker_found", &[&id, &clock]));
        };
        let total = clock_total(ctx, &clock);
        // `ClockTimeMarker.occursAt` (ClockTimeMarker): `ticks == total % period`.
        if total % 24_000 == tick {
            return Err(lang_msg("commands.time.set.already_at_time_marker", &[&clock, &id]));
        }
        write_clock(ctx, &clock, marker_target(total, tick));
        // `sendSuccess(..., true)` then `return wrapTime(getInstance(clock).totalTicks())`
        // (`TimeCommand`).
        send_success(ctx, clock_line("commands.time.set.time_marker", &clock, &id));
        ctx.result = Some((true, wrap_time(clock_total(ctx, &clock))));
        Ok(())
    });

    // `/time add <time>` (`TimeArgument.time(-2147483648)` — negatives allowed).
    let add = d.child(parent, NodeKind::Literal("add".into()), 2);
    let add_time = d.child(
        add,
        NodeKind::Argument { name: "time".into(), arg: ArgumentKind::Time { min: i32::MIN } },
        2,
    );
    d.on(add_time, 2, move |ctx| {
        let (clock, at) = clock_of(ctx, explicit)?;
        let delta = time_at_min(ctx, at, i32::MIN)?;
        // `TimeCommand.addTime` has NO already-at-time guard: the oracle answers `time add 0` with
        // a broadcast of the unchanged clock (`[{"id":0,"totalTicks":5000,…}]`).
        let n = add_clock_ticks(ctx, &clock, delta as i64);
        // `sendSuccess(..., true)` + `return wrapTime(totalTicks)` (`TimeCommand`).
        send_success(ctx, clock_line("commands.time.set.absolute", &clock, &n.to_string()));
        ctx.result = Some((true, wrap_time(n)));
        Ok(())
    });

    // `/time pause` / `/time resume` / `/time rate <1e-5..1000>`: `ServerClockManager.setPaused` and
    // `setRate` (ServerClockManager) change the one clock's run state and broadcast that clock.
    let pause = d.child(parent, NodeKind::Literal("pause".into()), 2);
    d.on(pause, 2, move |ctx| {
        let (clock, _) = clock_of(ctx, explicit)?;
        // `setPaused` (TimeCommand): the clock already paused is an error, before any change.
        if clock_run(ctx, &clock).paused {
            return Err(lang_msg("commands.time.pause.already_paused", &[&clock]));
        }
        clock_run(ctx, &clock).paused = true;
        broadcast_clock(ctx, &clock);
        // `sendSuccess(..., true)` and `return 1` (`TimeCommand`).
        send_success(ctx, Text::translatable_with("commands.time.pause", vec![Text::literal(clock.clone())]));
        ctx.result = Some((true, 1));
        Ok(())
    });
    let resume = d.child(parent, NodeKind::Literal("resume".into()), 2);
    d.on(resume, 2, move |ctx| {
        let (clock, _) = clock_of(ctx, explicit)?;
        // `setPaused` (TimeCommand): resuming a running clock is an error, before any change.
        if !clock_run(ctx, &clock).paused {
            return Err(lang_msg("commands.time.pause.already_running", &[&clock]));
        }
        clock_run(ctx, &clock).paused = false;
        broadcast_clock(ctx, &clock);
        // `sendSuccess(..., true)` and `return 1` (`TimeCommand`).
        send_success(ctx, Text::translatable_with("commands.time.resume", vec![Text::literal(clock.clone())]));
        ctx.result = Some((true, 1));
        Ok(())
    });
    let rate = d.child(parent, NodeKind::Literal("rate".into()), 2);
    let rate_v = d.child(
        rate,
        NodeKind::Argument {
            name: "rate".into(),
            arg: ArgumentKind::FloatBounded { min: 1.0e-5, max: 1000.0 },
        },
        2,
    );
    d.on(rate_v, 2, move |ctx| {
        let (clock, at) = clock_of(ctx, explicit)?;
        // `FloatArgumentType.floatArg(1.0E-5F, 1000.0F)` (TimeCommand).
        let v = float_in(ctx, at, 1.0e-5, 1000.0)?;
        // `setRate` (TimeCommand): a clock already at that rate is `ERROR_ALREADY_SAME_RATE`.
        if clock_run(ctx, &clock).rate == v {
            return Err(lang_msg("commands.time.rate.already_same", &[&clock, &f32_str(v)]));
        }
        clock_run(ctx, &clock).rate = v;
        broadcast_clock(ctx, &clock);
        // `sendSuccess(..., true)` and `return 1` (`TimeCommand`).
        send_success(
            ctx,
            Text::translatable_with(
                "commands.time.rate",
                vec![Text::literal(clock.clone()), Text::literal(f32_str(v))],
            ),
        );
        ctx.result = Some((true, 1));
        Ok(())
    });

    // `/time query time` (the clock's total ticks), `/time query <timeline>` and
    // `/time query <timeline> repetition`.
    let query = d.child(parent, NodeKind::Literal("query".into()), 2);
    let query_time = d.child(query, NodeKind::Literal("time".into()), 2);
    d.on(query_time, 2, move |ctx| {
        let (clock, _) = clock_of(ctx, explicit)?;
        let n = clock_total(ctx, &clock);
        // `sendSuccess(..., false)` + `return wrapTime(totalTicks)` (`TimeCommand`).
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.time.query.absolute",
                vec![Text::literal(clock.clone()), Text::literal(n.to_string())],
            ),
        );
        ctx.result = Some((true, wrap_time(n)));
        Ok(())
    });
    let query_tl = d.child(
        query,
        NodeKind::Argument { name: "timeline".into(), arg: ArgumentKind::Resource { registry: "minecraft:timeline" } },
        2,
    );
    // `TimeCommand.suggestTimelines` (`TimeCommand`).
    d.ask_server(query_tl);
    d.on(query_tl, 2, move |ctx| {
        let (clock, at) = clock_of(ctx, explicit)?;
        // `ResourceArgument.resource(TIMELINE)`: the resolved id prints namespaced, and an
        // unknown one is the parse error `argument.resource.not_found`.
        let tl = timeline_at(ctx, at)?;
        check_timeline_clock(&clock, tl)?;
        let n = timeline_ticks(ctx, tl, &clock);
        // `sendSuccess(..., false)` + `return wrapTime(currentTicks)` (`TimeCommand`).
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.time.query.timeline",
                vec![Text::literal(tl), Text::literal(n.to_string())],
            ),
        );
        ctx.result = Some((true, wrap_time(n)));
        Ok(())
    });
    let query_tl_rep =
        d.child(query_tl, NodeKind::Literal("repetition".into()), 2);
    d.on(query_tl_rep, 2, move |ctx| {
        let (clock, at) = clock_of(ctx, explicit)?;
        let tl = timeline_at(ctx, at)?;
        check_timeline_clock(&clock, tl)?;
        let reps = timeline_repetitions(ctx, tl, &clock);
        // `sendSuccess(..., false)` + `return wrapTime(repetitions)` (`TimeCommand`).
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.time.query.timeline.repetitions",
                vec![Text::literal(tl), Text::literal(reps.to_string())],
            ),
        );
        ctx.result = Some((true, wrap_time(reps)));
        Ok(())
    });
    query
}

/// `TimeCommand.wrapTime` (`TimeCommand`): `Math.toIntExact(ticks % 2147483647L)`. A
/// negative total takes Java's remainder sign, and the modulo keeps every value in `i32`.
fn wrap_time(ticks: i64) -> i32 {
    (ticks % 2_147_483_647) as i32
}

/// `commands.time.*` with the clock (and value) as literal arguments — the shape
/// `sendSuccess` prints for both the console and the admin broadcast.
fn clock_line(key: &str, clock: &str, value: &str) -> Text {
    Text::translatable_with(key, vec![Text::literal(clock.to_string()), Text::literal(value.to_string())])
}

/// The named clock's total ticks: `ServerClockManager.getInstance(clock).totalTicks()`, which `TimeCommand.queryTime`
/// (`TimeCommand`) prints.
fn clock_total(ctx: &CommandCtx, clock: &str) -> i64 {
    let ld = &ctx.server.overworld().world.level_dat;
    if clock == END_CLOCK { ld.end_clock_ticks } else { ld.time_of_day }
}

/// The named clock's total ticks, writable.
fn clock_total_mut<'a>(ctx: &'a mut CommandCtx, clock: &str) -> &'a mut i64 {
    let ld = &mut ctx.server.overworld_mut().world.level_dat;
    if clock == END_CLOCK { &mut ld.end_clock_ticks } else { &mut ld.time_of_day }
}

/// `ServerClockManager.setTotalTicks` (ServerClockManager): the total is written and the partial
/// tick zeroed, then the one-clock broadcast (`modifyClock`). `TimeCommand.setTotalTicks`
/// (`TimeCommand`) refuses a value the clock already holds, before any change.
fn set_clock_total_ticks(ctx: &mut CommandCtx, clock: &str, ticks: i32) -> Result<i32, String> {
    if clock_total(ctx, clock) == ticks as i64 {
        return Err(lang_msg("commands.time.set.already_at_time", &[clock, &ticks.to_string()]));
    }
    write_clock(ctx, clock, ticks as i64);
    Ok(ticks)
}

/// `ServerClockManager.addTicks` (ServerClockManager): `max(total + ticks, 0)`, the partial tick
/// untouched, then the one-clock broadcast. `TimeCommand.addTime` (`TimeCommand`) has no already-at guard.
fn add_clock_ticks(ctx: &mut CommandCtx, clock: &str, delta: i64) -> i64 {
    let total = (clock_total(ctx, clock) + delta).max(0);
    *clock_total_mut(ctx, clock) = total;
    broadcast_clock(ctx, clock);
    total
}

/// Write the named clock's total, zero its partial tick, and broadcast that one clock
/// (`ServerClockManager.setTotalTicks` + `modifyClock`, ServerClockManager).
fn write_clock(ctx: &mut CommandCtx, clock: &str, total: i64) {
    *clock_total_mut(ctx, clock) = total;
    clock_run(ctx, clock).partial_tick = 0.0;
    broadcast_clock(ctx, clock);
}

/// The end clock's registered name (`WorldClocks.THE_END`, WorldClocks).
const END_CLOCK: &str = "minecraft:the_end";


/// The advance state of the named clock (`ServerClockManager.getInstance(clock)`): `minecraft:the_end`'s,
/// else the overworld's (the day clock `/time` acts on by default).
fn clock_run<'a>(ctx: &'a mut CommandCtx, clock: &str) -> &'a mut beichen_world::saved_data::ClockRun {
    let ld = &mut ctx.server.overworld_mut().world.level_dat;
    if clock == "minecraft:the_end" {
        &mut ld.end_run
    } else {
        &mut ld.overworld_run
    }
}

/// `ServerClockManager.modifyClock` (`ServerClockManager`): broadcast the ONE clock whose
/// run state just changed.
fn broadcast_clock(ctx: &mut CommandCtx, clock: &str) {
    let clocks = ctx.server.clock_update(clock);
    ctx.server.broadcast_set_time(clocks);
}

/// A `minecraft:timeline` registry name, namespaced, if it exists. The four
/// 26.2 entries are `day`, `early_game`, `moon` and `villager_schedule`
/// (`data/minecraft/timeline/*.json`).
fn timeline_id(tok: &str) -> Option<&'static str> {
    const TIMELINES: [&str; 4] = [
        "minecraft:day",
        "minecraft:early_game",
        "minecraft:moon",
        "minecraft:villager_schedule",
    ];
    let full = namespaced(tok);
    TIMELINES.into_iter().find(|t| *t == full)
}

/// A timeline's `period_ticks` (`Timelines.bootstrap`, Timelines): `day` and
/// `villager_schedule` repeat every day, `moon` every `24000 * MoonPhase.COUNT` (8 phases),
/// `early_game` never.
fn timeline_period(tl: &str) -> Option<i64> {
    match tl {
        "minecraft:moon" => Some(24_000 * 8),
        "minecraft:early_game" => None,
        _ => Some(24_000),
    }
}

/// `Timeline.getCurrentTicks` (Timeline): the named clock's total ticks within the timeline's period.
/// `TimeCommand.queryTimelineTicks` (`TimeCommand`) prints it.
fn timeline_ticks(ctx: &CommandCtx, tl: &'static str, clock: &str) -> i64 {
    let n = clock_total(ctx, clock);
    timeline_period(tl).map_or(n, |p| n % p)
}

/// `Timeline.getPeriodCount` (Timeline): how many full periods the named clock has run.
/// `TimeCommand.queryTimelineRepetitions` (`TimeCommand`) prints it.
fn timeline_repetitions(ctx: &CommandCtx, tl: &'static str, clock: &str) -> i64 {
    let n = clock_total(ctx, clock);
    timeline_period(tl).map_or(0, |p| n / p)
}

/// `Registries.WORLD_CLOCK` membership: 26.2 ships `minecraft:overworld` and
/// `minecraft:the_end` (`data/minecraft/world_clock/`).
fn is_world_clock(tok: &str) -> bool {
    let full = namespaced(tok);
    full == "minecraft:overworld" || full == "minecraft:the_end"
}

/// The `timeline` argument (`ResourceArgument.resource(Registries.TIMELINE)`) of
/// `/time query <timeline>`: the registered id, or the parse error.
fn timeline_at(ctx: &CommandCtx, at: usize) -> Result<&'static str, String> {
    let id = resource_at(ctx, at, "minecraft:timeline", |id| timeline_id(id).is_some())?;
    timeline_id(&id).ok_or_else(|| lang_msg("argument.resource.not_found", &[&id, "minecraft:timeline"]))
}

/// The world clock a timeline runs on (`Timelines.bootstrap`, Timelines): every timeline binds the
/// overworld clock (`overworldClock`, Timelines), the clock [`check_timeline_clock`] accepts.
pub(crate) fn timeline_clock(_timeline: &str) -> &'static str {
    CLOCK
}

/// The source's default clock (`TimeCommand.getDefaultClock`, TimeCommand): the overworld clock.
pub(crate) fn default_clock() -> &'static str {
    CLOCK
}

/// `TimeCommand.queryTimelineTicks` and `queryTimelineRepetitions` (`TimeCommand`): a timeline
/// reads only its own clock. Every timeline runs on the overworld clock (`Timelines`), so an explicit
/// end clock refuses each one with `commands.time.wrong_timeline_for_clock` (timeline first, then clock).
fn check_timeline_clock(clock: &str, tl: &str) -> Result<(), String> {
    if clock == CLOCK {
        Ok(())
    } else {
        Err(lang_msg("commands.time.wrong_timeline_for_clock", &[tl, clock]))
    }
}

/// The overworld clock's time markers (`Timelines`, the `day` timeline, period
/// 24000): the tick within the period each one sits at.
fn time_marker_ticks(id: &str) -> Option<i64> {
    match id {
        "minecraft:wake_up_from_sleep" => Some(0),
        "minecraft:day" => Some(1000),
        "minecraft:noon" => Some(6000),
        "minecraft:night" => Some(13000),
        "minecraft:midnight" | "minecraft:roll_village_siege" => Some(18000),
        _ => None,
    }
}

/// The markers `/time set <timemarker>` suggests: `commandTimeMarkersForClock` filtered by
/// `showInCommands` (`ServerClockManager`). The `day` timeline registers six markers, and
/// only the four with `showInCommands = true` (`Timelines`, the `addTimeMarker(id, ticks, true)`
/// overload at `Timeline`) reach the command list.
pub(crate) const COMMAND_TIME_MARKERS: [&str; 4] =
    ["minecraft:day", "minecraft:noon", "minecraft:night", "minecraft:midnight"];

/// `ClockTimeMarker.resolveTimeToMoveTo` for a periodic marker (`ClockTimeMarker`):
/// forward to the marker's next occurrence, a full period when the clock already sits on it.
fn marker_target(total: i64, at: i64) -> i64 {
    const PERIOD: i64 = 24_000;
    let duration = at - total % PERIOD;
    total + if duration > 0 { duration } else { PERIOD + duration }
}

/// `Float.toString`-shaped formatting for the rate argument and its bound
/// errors (`argument.float.bounds`).
fn f32_str(v: f32) -> String {
    if v.fract() == 0.0 && v.abs() < 1e7 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

/// `WeatherCommand`'s three verbs (`setClear` `WeatherCommand`, `setRain`, `setThunder`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum WeatherSet {
    Clear,
    Rain,
    Thunder,
}

/// `MinecraftServer.setWeatherParameters(clearTime, rainTime, raining, thundering)` (`MinecraftServer`) — note
/// that vanilla writes `thunderTime = rainTime`, not a separate value. `duration < 0` samples the command's default
/// distribution (`WeatherCommand.getDuration`, `WeatherCommand`).
fn apply_weather(ctx: &mut CommandCtx, kind: WeatherSet, duration: i32) -> Result<(), String> {
    use beichen_world::weather::{RAIN_DELAY, RAIN_DURATION, THUNDER_DURATION};
    let (clear_time, rain_time, raining, thundering) = match kind {
        WeatherSet::Clear => (sample_weather(ctx, duration, RAIN_DELAY), 0, false, false),
        WeatherSet::Rain => (0, sample_weather(ctx, duration, RAIN_DURATION), true, false),
        WeatherSet::Thunder => (0, sample_weather(ctx, duration, THUNDER_DURATION), true, true),
    };
    let lvl = ctx.server.overworld_mut();
    let w = &mut lvl.world.weather;
    w.clear_weather_time = clear_time;
    w.rain_time = rain_time;
    w.thunder_time = rain_time;
    w.raining = raining;
    w.thundering = thundering;
    Ok(())
}

/// `WeatherCommand.getDuration` (`WeatherCommand`): `input == -1` samples the default
/// distribution — one `Mth.randomBetweenInclusive` on `Level.getRandom()`.
fn sample_weather(ctx: &mut CommandCtx, input: i32, range: (i32, i32)) -> i32 {
    if input != -1 {
        return input;
    }
    let lvl = ctx.server.overworld_mut();
    let rng = &mut lvl.world_ticks.random;
    let (min, max) = range;
    min + rng.next_int_bound(max - min + 1)
}

/// Living entity's active effects (`LivingEntity.activeEffects`): a player's
/// or a mob's effect map. `None` for a non-living entity, which
/// `EffectCommands` skips (`EffectCommands`, `instanceof LivingEntity`).
fn living_effects(server: &dyn CommandHost, eid: i32) -> Option<&EffectMap> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(&p.effects);
    }
    match &server.entity_of(eid)?.data {
        EntData::Mob(mob) => Some(&mob.living.effects),
        _ => None,
    }
}

/// `LivingEntity.removeEffect(effect)` for a player or a mob.
fn remove_living_effect(server: &mut dyn CommandHost, eid: i32, effect_id: u16) -> bool {
    if server.players().players.contains_key(&eid) {
        server.remove_player_effect(eid, effect_id)
    } else {
        server.remove_mob_effect(eid, effect_id)
    }
}

/// `EffectCommands.clear` without an effect and the self form
/// (`EffectCommands`, `clearEffects`): one
/// `LivingEntity.removeAllEffects()` per living target, tracked by whether
/// anything was removed. Zero counting targets is `commands.effect.clear.everything.failed`.
fn clear_all_effects(ctx: &mut CommandCtx, targets: &[i32]) -> Result<(), String> {
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    let mut response = ResponseTracker::new();
    for &t in targets {
        let Some(active) = living_effects(ctx.server, t) else { continue };
        let mut removed_any = false;
        for id in active.keys().copied().collect::<Vec<u16>>() {
            removed_any |= remove_living_effect(ctx.server, t, id);
        }
        response.track(t, removed_any as i32);
    }
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.effect.clear.everything.failed", &[]));
    }
    let server: &dyn CommandHost = &*ctx.server;
    let message = response.dispatch(
        ElementType::NonZero,
        |e, _| {
            Text::translatable_with(
                "commands.effect.clear.everything.success.single",
                vec![crate::entity_display_name(server, *e)],
            )
        },
        |n, _| {
            Text::translatable_with(
                "commands.effect.clear.everything.success.multiple",
                vec![Text::literal(n.to_string())],
            )
        },
    );
    // `return tracker.sendFeedback(...)` (EffectCommands): tracked removals.
    ctx.result = Some((true, response.total_value()));
    send_success(ctx, message);
    Ok(())
}

/// `EffectCommands.clear <targets> <effect>` (`EffectCommands`,
/// `clearEffect`): `LivingEntity.removeEffect(effect)` for every effect in
/// the set per living target (`EffectCommands.removeEffects`); a non-living
/// target is tracked at zero, like every other target.
fn clear_specific_effect(
    ctx: &mut CommandCtx,
    targets: &[i32],
    effects: &[&'static mc_rules::effects::MobEffect],
) -> Result<(), String> {
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    let mut response = ResponseTracker::new();
    for &t in targets {
        let mut removed = 0;
        if living_effects(ctx.server, t).is_some() {
            for &def in effects {
                removed += remove_living_effect(ctx.server, t, def.id) as i32;
            }
        }
        response.track(t, removed);
    }
    let server: &dyn CommandHost = &*ctx.server;
    if response.count(ElementType::NonZero) == 0 {
        return Err(response.dispatch(
            ElementType::Any,
            |e, _| Text::translatable_with("commands.effect.clear.specific.failed.single",
                vec![crate::entity_display_name(server, *e)]),
            |n, _| Text::translatable_with("commands.effect.clear.specific.failed.multiple",
                vec![Text::literal(n.to_string())]),
        ).to_plain());
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |e, total| Text::translatable_with("commands.effect.clear.specific.success.single",
            vec![Text::literal(total.to_string()), crate::entity_display_name(server, *e)]),
        |n, total| Text::translatable_with("commands.effect.clear.specific.success.multiple",
            vec![Text::literal(total.to_string()), Text::literal(n.to_string())]),
    );
    // `return tracker.sendFeedback(...)` (EffectCommands): tracked removals.
    ctx.result = Some((true, response.total_value()));
    send_success(ctx, message);
    Ok(())
}

/// `EffectCommands.computeDurationInTicks` (EffectCommands): an explicit `seconds` is ticks
/// for an instantaneous effect and `seconds * 20` otherwise, and `-1` (infinite) stays `-1`; with no
/// seconds an instantaneous effect lasts 1 tick and any other 600 ticks.
fn compute_duration_in_ticks(seconds: Option<i32>, instant: bool) -> i32 {
    match seconds {
        Some(s) if instant => s,
        Some(-1) => -1,
        Some(s) => s * 20,
        None if instant => 1,
        None => 600,
    }
}

/// `/effect give` body — args: [target, effect, seconds?, amplifier?,
/// hideParticles?]. `EffectCommands.giveEffect` (`EffectCommands`):
/// every effect in the set is applied to each living target
/// (`EffectCommands.addEffects`), and the per-target count of
/// `LivingEntity.addEffect` successes is tracked (a non-living target
/// tracks zero). A new effect is stored; an active one changes only
/// through `MobEffectInstance.update` (`LivingEntity`), so re-giving a
/// weaker or identical effect counts as zero for that effect. An empty
/// set is `commands.effect.no_effects`; zero counting targets is
/// `commands.effect.give.failed` naming the requested set size.
fn effect_give(ctx: &mut CommandCtx, args: &[String]) -> Result<(), String> {
    // `EffectCommands.giveEffect` takes `EntityArgument.entities()` and applies
    // to every resolved `LivingEntity` (`EffectCommands`), so a
    // selector or a mob name works like a player name. The targets resolve
    // before the effect set (`EffectCommands`); an unknown id/tag was
    // already the parse error.
    let targets = effect_targets(ctx, &args[0])?;
    if targets.is_empty() {
        // `EntityArgument.getEntities` → `NO_ENTITIES_FOUND` (`EntityArgument`).
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    let effects = effect_set_at(ctx, 1)?;
    if effects.is_empty() {
        return Err(lang_msg("commands.effect.no_effects", &[]));
    }
    // `EffectCommands.giveEffect` (EffectCommands): `infinite` is seconds -1; the duration is
    // `computeDurationInTicks` (EffectCommands, [`compute_duration_in_ticks`]) per effect.
    let seconds = match args.get(2).map(String::as_str) {
        Some("infinite") => Some(-1),
        Some(s) => Some(s.parse::<i32>().map_err(|_| "bad seconds".to_string())?),
        None => None,
    };
    let amplifier: i32 = args.get(3).map(|s| s.parse().map_err(|_| "bad amplifier".to_string())).transpose()?.unwrap_or(0);
    // `hideParticles`: `particles = !hide` (EffectCommands). The instance is the 5-argument
    // constructor (`ambient = false`, `visible = particles`, and `showIcon = visible`, MobEffectInstance).
    let hide: bool = args.get(4).map(|s| s.eq_ignore_ascii_case("true")).unwrap_or(false);
    let mut response = ResponseTracker::new();
    for &t in &targets {
        let mut applied = 0;
        for &def in &effects {
            let duration = compute_duration_in_ticks(seconds, def.is_instantaneous());
            let inst = MobEffectInstance::with_details(def, duration, amplifier.clamp(0, 255), false, !hide, !hide);
            let Some(active) = living_effects(ctx.server, t) else { break };
            let next = match active.get(&inst.effect) {
                None => Some(inst),
                Some(current) => {
                    let mut updated = current.clone();
                    let changed = updated.update(&inst);
                    changed.then_some(updated)
                }
            };
            if let Some(next) = next {
                // `livingEntity.addEffect(...)` returns `changed` (`LivingEntity`), and the command
                // reports that boolean (`EffectCommands`): a refused effect counts as a failure.
                if ctx.server.apply_effect_to(t, next) {
                    applied += 1;
                }
            }
        }
        response.track(t, applied);
    }
    let server: &dyn CommandHost = &*ctx.server;
    if response.count(ElementType::NonZero) == 0 {
        // Failure reports the number of requested effects (the set size);
        // success counts actual applications.
        let requested = effects.len().to_string();
        return Err(response.dispatch(
            ElementType::Any,
            |e, _| Text::translatable_with("commands.effect.give.failed.single",
                vec![Text::literal(requested.clone()), crate::entity_display_name(server, *e)]),
            |n, _| Text::translatable_with("commands.effect.give.failed.multiple",
                vec![Text::literal(requested.clone()), Text::literal(n.to_string())]),
        ).to_plain());
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |e, total| Text::translatable_with("commands.effect.give.success.single",
            vec![Text::literal(total.to_string()), crate::entity_display_name(server, *e)]),
        |n, total| Text::translatable_with("commands.effect.give.success.multiple",
            vec![Text::literal(total.to_string()), Text::literal(n.to_string())]),
    );
    // `return tracker.sendFeedback(...)` (EffectCommands): tracked successes.
    ctx.result = Some((true, response.total_value()));
    send_success(ctx, message);
    Ok(())
}

/// The entities an `/effect` target argument resolves to (`EntityArgument.getEntities`,
/// `EffectCommands`): a selector, a UUID (`EntitySelectorParser.parseNameOrUUID`,
/// any entity type) or an online player's name.
fn effect_targets(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<i32>, String> {
    crate::entities_arg(ctx, raw)
}

/// The `effect` argument's set (`EffectCommands.getMobEffect`,
/// `ResourceOrTagArgument.getResourceOrTag` over `Registries.MOB_EFFECT`):
/// one effect for a plain id, or every member of a `#tag` in tag order
/// (`ResourceOrTagArgument.Result.unwrap` — the single holder, or the
/// tag's `HolderSet.Named`). An unknown element is
/// `argument.resource.not_found` and an unknown tag
/// `argument.resource_tag.not_found`, both at the identifier's end — the
/// parse errors the tree raises first; the handler repeats them so a set
/// is never resolved loosely. Tag members with no loaded effect are
/// dropped (a holder set only binds registered holders), so a known but
/// empty tag resolves to the empty set the caller rejects with
/// `commands.effect.no_effects`.
fn effect_set_at(ctx: &CommandCtx, at: usize) -> Result<Vec<&'static mc_rules::effects::MobEffect>, String> {
    if let Some(tag) = ctx.parsed.args[at].strip_prefix('#') {
        let tag_id = namespaced(tag);
        let members = mc_data::tags::get("minecraft:mob_effect", &tag_id).ok_or_else(|| {
            crate::parse_error(
                ctx,
                ctx.arg_start(at) + 1 + tag.len(),
                "argument.resource_tag.not_found",
                &[&tag_id, "minecraft:mob_effect"],
            )
        })?;
        return Ok(members
            .iter()
            .filter_map(|&id| mc_data::registry::entry_name("minecraft:mob_effect", id))
            .filter_map(mc_rules::effects::MobEffect::from_name)
            .collect());
    }
    let id = resource_at(ctx, at, "minecraft:mob_effect", |id| {
        mc_rules::effects::MobEffect::from_name(id).is_some()
    })?;
    let def = mc_rules::effects::MobEffect::from_name(&id).expect("validated mob effect");
    Ok(vec![def])
}

/// `/xp add` body — args: [target, amount, unit?]. `levels` adds whole
/// levels (+ progress reset handling via `give_xp_levels`); default `points`
/// adds raw xp (`give_xp`). Negative amounts are rejected like vanilla.
/// The forms of `/damage` (`DamageCommand`): the bare type, `at <location>`, `by <entity>` and
/// `by <entity> from <cause>`.
#[derive(Clone, Copy)]
enum DamageRoute {
    Plain,
    At((f64, f64, f64)),
    By(i32),
    From { direct: i32, cause: i32 },
}

/// The `at`/`by`/`from` literal the route came through; its captures follow the damage type.
#[derive(Clone, Copy)]
enum DamageForm {
    At,
    By,
    From,
}

/// `DamageSource` for a route (`DamageCommand`). The direct and causing entities are the
/// `entity_query` views; `from` makes the causing entity the cause, and `is_direct` is false then.
fn damage_source(
    ctx: &CommandCtx,
    name: &str,
    route: DamageRoute,
) -> Result<mc_rules::damage::DamageSource<'static>, String> {
    let mut src = ctx.server.mk_simple_source_leaked(name)
        .ok_or_else(|| format!("unknown damage type '{name}'"))?;
    let server: &dyn crate::host::CommandHost = &*ctx.server;
    match route {
        DamageRoute::Plain => {}
        DamageRoute::At(pos) => src.source_position = Some(pos),
        DamageRoute::By(direct) => {
            src.direct = server.entity_query(direct);
            src.causing = server.entity_query(direct);
            src.direct_eid = Some(direct);
            src.causing_is_player = server.players().players.contains_key(&direct);
        }
        DamageRoute::From { direct, cause } => {
            src.direct = server.entity_query(direct);
            src.causing = server.entity_query(cause);
            src.direct_eid = Some(direct);
            src.causing_is_player = server.players().players.contains_key(&cause);
            src.is_direct = Some(false);
        }
    }
    Ok(src)
}

/// The `at`/`by`/`from` handler: the captures after the damage type are the location (three tokens,
/// `Vec3Argument.vec3()`, centered) or the entities (`EntityArgument.entity()`, single).
fn damage_routed(ctx: &mut CommandCtx, form: DamageForm) -> Result<(), String> {
    let args = ctx.parsed.args.clone();
    let ty = args.get(2).cloned();
    let route = match form {
        DamageForm::At => DamageRoute::At(crate::vec3_at(ctx, 3, true)?),
        DamageForm::By => DamageRoute::By(crate::compute_cmds::one_entity(ctx, &args[3])?),
        DamageForm::From => DamageRoute::From {
            direct: crate::compute_cmds::one_entity(ctx, &args[3])?,
            cause: crate::compute_cmds::one_entity(ctx, &args[4])?,
        },
    };
    damage_cmd(ctx, &args, ty.as_deref(), route)
}

/// `/damage` body — args: [target, amount, damageType?]. Routes through the full `hurt_player` /
/// `hurt_mob` pipeline (armor/enchants/gamerules apply), so `/damage` matches in-game damage.
/// `DamageCommand.damage` (`DamageCommand`): exactly one target
/// (`EntityArgument.entity()`), `commands.damage.success` with the `Float.toString` amount and
/// the target's display name, or `commands.damage.invulnerable` when `hurtServer` refuses. The
/// command result is 1 on success, 0 on the error.
fn damage_cmd(ctx: &mut CommandCtx, args: &[String], ty: Option<&str>, route: DamageRoute) -> Result<(), String> {
    let amount: f32 = crate::float_at(ctx, 1, 0.0)?;
    let name = namespaced(ty.unwrap_or("minecraft:generic"));
    let src = damage_source(ctx, &name, route)?;
    // The source's causing entity (`DamageCommand`: `by` names it, `from` overrides it)
    // is the attacker `hurtServer` credits, so a kill names it in the death message
    // (`DamageSource.getLocalizedDeathMessage`) and records the kill.
    let attacker = match route {
        DamageRoute::By(direct) => Some(direct),
        DamageRoute::From { cause, .. } => Some(cause),
        DamageRoute::Plain | DamageRoute::At(_) => None,
    };
    // `EntityArgument.entity()` (`DamageCommand`): exactly one entity. `one_entity`
    // (`EntitySelectorParser.parseNameOrUUID`) reads a selector as a single match
    // (`argument.entity.toomany` / `argument.entity.notfound.entity`) and a bare token as
    // UUID-then-player-name.
    let target = crate::compute_cmds::one_entity(ctx, &args[0])?;
    // `DamageCommand.damage` (`DamageCommand`) calls
    // `Entity.hurtServer`, so a non-player target runs its own hurt path: an
    // armor stand breaks by `ArmorStand.hurtServer` (`ArmorStand`)
    // and an end crystal explodes by `EndCrystal.hurtServer`
    // (`EndCrystal`); every other store entity is a mob
    // (`LivingEntity.hurtServer`, `mobs::hurt_mob`). Before this, both were
    // sent to `hurt_mob`, which refuses a non-mob and answered
    // `commands.damage.invulnerable`.
    let kind = ctx.server.entity_of(target).map(|e| e.kind);
    let landed = if ctx.server.players().players.contains_key(&target) {
        ctx.server.hurt_player_with_attacker(target, src, amount, None, attacker)
    } else {
        match kind {
            Some(EntityKind::ArmorStand) => {
                ctx.server.hurt_armor_stand(target, &src, attacker)
            }
            Some(EntityKind::EndCrystal) => {
                ctx.server.hurt_crystal(
                    target,
                    &src,
                    amount,
                    attacker,
                )
            }
            Some(EntityKind::EnderDragon) => {
                ctx.server.hurt_dragon(
                    target,
                    None,
                    &src,
                    amount,
                    attacker,
                )
            }
            _ => ctx.server.hurt_mob(target, &src, amount, attacker),
        }
    };
    if !landed {
        return Err(lang_msg("commands.damage.invulnerable", &[]));
    }
    let display = crate::entity_display_name(ctx.server, target).to_plain();
    ctx.result = Some((true, 1));
    ctx.output.push(lang_msg(
        "commands.damage.success",
        &[&crate::java_float(amount), &display],
    ));
    Ok(())
}

/// `GameRuleCommand.queryRule` (`GameRuleCommand`): `commands.gamerule.query` with the rule and its
/// value, `sendSuccess(..., false)`, returning `gameRule.getCommandResult(value)`.
fn gamerule_query(ctx: &mut CommandCtx, rule: &str) -> Result<(), String> {
    let v = beichen_world::gamerules::display(&ctx.server.core().gamerules, rule);
    let value = beichen_world::gamerules::get_int(&ctx.server.core().gamerules, rule) as i32;
    send_feedback(
        ctx,
        Text::translatable_with(
            "commands.gamerule.query",
            vec![Text::literal(beichen_world::gamerules::unnamespace(rule).to_string()), Text::literal(v)],
        ),
    );
    ctx.result = Some((true, value));
    Ok(())
}

/// `GameRuleCommand.setRule` (`GameRuleCommand`): a value equal to the current one is
/// `ERROR_GAME_RULE_NOT_SET` (`commands.gamerule.not_set`, the current value named), thrown BEFORE the write,
/// so no `onGameRuleChanged` and, for `advance_time`, no clock sync. The oracle answers "Game rule advance_time
/// is already set to false" and sends no `update_time` (packet_diff `daycycle`, cycle-off).
fn gamerule_set(ctx: &mut CommandCtx, rule: &str, value: &str) -> Result<(), String> {
    let name = beichen_world::gamerules::unnamespace(rule);
    if beichen_world::gamerules::matches(&ctx.server.core().gamerules, rule, value) {
        let current = beichen_world::gamerules::display(&ctx.server.core().gamerules, rule);
        return Err(lang_msg("commands.gamerule.not_set", &[name, &current]));
    }
    match beichen_world::gamerules::parse_set(&mut ctx.server.core_mut().gamerules, rule, value) {
        Some(set) => {
            // `MinecraftServer.onGameRuleChanged` (`MinecraftServer`): the full clock sync,
            // the same frame `set_gamerule_advance_time` sends for `/time pause|resume`.
            if name == beichen_world::gamerules::rules::ADVANCE_TIME {
                let clocks = ctx.server.clock_updates_full();
                ctx.server.broadcast_set_time(clocks);
            }
            // `MinecraftServer.onGameRuleChanged(LIMITED_CRAFTING | IMMEDIATE_RESPAWN)`
            // (`MinecraftServer`): one `ClientboundGameEventPacket` with the rule's event type
            // (`IMMEDIATE_RESPAWN` = `new Type(11)`, `LIMITED_CRAFTING` = `new Type(12)`,
            // `ClientboundGameEventPacket`) and param `value ? 1.0F : 0.0F`, sent to EVERY player
            // (`getPlayerList().getPlayers().forEach(…)`). Both rules are Bool rules in the registry, so a
            // namespaced spelling still resolves through `unnamespace`.
            // `limited_crafting` has no `rules::` constant yet, so it is spelled out here.
            let event = if name == beichen_world::gamerules::rules::IMMEDIATE_RESPAWN {
                Some(11u8)
            } else if name == "limited_crafting" {
                Some(12u8)
            } else {
                None
            };
            if let Some(event) = event {
                ctx.server.broadcast_game_event(event, if set != 0 { 1.0 } else { 0.0 });
            }
            // `MinecraftServer.onGameRuleChanged(LOCATOR_BAR)` (`MinecraftServer`): re-connect
            // or break every locator-bar connection in every level.
            if name == "locator_bar" {
                let on = set != 0;
                let lids: Vec<beichen_state::level::LevelId> = ctx.server.worlds().levels.iter().map(|l| l.id).collect();
                for lid in lids {
                    if on {
                        ctx.server.waypoints_refresh_level(lid);
                    } else {
                        ctx.server.waypoints_break_connections(lid);
                    }
                }
            }
            // `GameRules.REDUCED_DEBUG_INFO`: send EntityEvent 22 (reduced) / 23 (full) per player.
            if name == "reduced_debug_info" {
                use mc_protocol::packets::play_clientbound_world as wp;
                let event_id = if set != 0 {
                    mc_data::entity_event::REDUCED_DEBUG_INFO
                } else {
                    mc_data::entity_event::FULL_DEBUG_INFO
                };
                for (&eid, p) in &ctx.server.players().players {
                    p.conn.send(
                        wp::EntityEvent::ID,
                        &wp::EntityEvent {
                            entity_id: eid,
                            event_id,
                        },
                    );
                }
            }
            // `commands.gamerule.set` echoes the value as the rule serializes it: a bool is `true`/`false`.
            let shown = match beichen_world::gamerules::rule_type(rule) {
                Some(beichen_world::gamerules::RuleType::Bool) => (if set != 0 { "true" } else { "false" }).to_string(),
                _ => set.to_string(),
            };
            // `sendSuccess(..., true)` and `return gameRule.getCommandResult(value)` (`GameRuleCommand`):
            // the bool rule answers `b ? 1 : 0` (`GameRules`), an int rule its own value.
            send_success(
                ctx,
                Text::translatable_with(
                    "commands.gamerule.set",
                    vec![Text::literal(name.to_string()), Text::literal(shown)],
                ),
            );
            ctx.result = Some((true, set as i32));
            Ok(())
        }
        None => Err(format!("Invalid value '{value}' for gamerule {rule}")),
    }
}

/// The bounds of an integer rule's `value` argument, as the 26.3 report carries them
/// (`IntegerArgumentType.integer(min, max)` in `GameRules`); `None` on a side the rule leaves open.
fn rule_int_bounds(rule: &str) -> (Option<i32>, Option<i32>) {
    match rule {
        "fire_spread_radius_around_player" => (Some(-1), None),
        "max_block_modifications" => (Some(1), None),
        "max_snow_accumulation_height" => (Some(0), Some(8)),
        "max_command_forks" | "max_command_sequence_length" | "max_entity_cramming" | "players_nether_portal_creative_delay"
        | "players_nether_portal_default_delay" | "players_sleeping_percentage" | "random_tick_speed" | "respawn_radius" => {
            (Some(0), None)
        }
        _ => (None, None),
    }
}

/// `/kick` body — disconnects the player with an optional reason.
fn kick_cmd(ctx: &mut CommandCtx, args: &[String], reason: Option<&str>) -> Result<(), String> {
    use beichen_player::conn::ConnExt;
    // `KickCommand.kickPlayers` (KickCommand): every target is disconnected and named.
    let targets = crate::players_targets(ctx, &args[0])?;
    let reason = reason.unwrap_or("Kicked by an operator").to_string();
    for target in targets {
        // `commands.kick.success` names the target by its display name (KickCommand).
        let name = crate::entity_display_name(ctx.server, target).to_plain();
        let Some(p) = ctx.server.players().players.get(&target) else { continue };
        let (conn, conn_id) = (p.conn.clone(), p.conn_id);
        conn.disconnect(&reason);
        ctx.server.remove_player(conn_id, target);
        ctx.output.push(format!("Kicked {name}: {reason}"));
    }
    Ok(())
}

/// `GameProfileArgument.ERROR_UNKNOWN_PLAYER` (`GameProfileArgument`).
fn unknown_player() -> String {
    crate::lang_msg("argument.player.unknown", &[])
}

/// `/op <target>` — `OpCommand.opPlayers` (`OpCommand`).
fn op_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    // `GameProfileArgument` resolves an offline name through the user cache
    // (`GameProfileArgument`), so `/op` works on a cached player
    // that is not online. The permission-level push below needs a live player.
    let target = ctx.server.find_player(&name);
    let (uuid, pname) = match target {
        Some(eid) => {
            let p = ctx.server.players().players.get(&eid).ok_or_else(unknown_player)?;
            (p.identity.uuid, p.identity.name.clone())
        }
        None => {
            let (uuid, name) = ctx
                .server
                .core().usercache
                .get_by_name(&name)
                .ok_or_else(unknown_player)?;
            (uuid, name)
        }
    };
    let level = ctx.server.core().config.op_permission_level;
    // Already-op (in-memory list) → `commands.op.failed` (`OpCommand`).
    if ctx.server.core().ops.level_of(&uuid, &pname) > 0 || !ctx.server.core_mut().ops.op(uuid, &pname, level) {
        return Err(crate::lang_msg("commands.op.failed", &[]));
    }
    ctx.server
        .core().ops
        .queue_save(&ctx.server.core().config.ops_file.clone())
        .map_err(|e| e.to_string())?;
    ctx.server.services().shared_net.publish_ops(&ctx.server.core().config.ops_file, &ctx.server.core().ops);
    if let Some(target) = target {
        if let Some(p) = ctx.server.players_mut().players.get_mut(&target) {
            p.op_level = level;
        }
        ctx.server.send_permission_level(target);
    }
    send_success(
        ctx,
        Text::translatable_with("commands.op.success", vec![Text::literal(pname)]),
    );
    Ok(())
}

/// `/deop <target>` — `DeOpCommands.deopPlayers` (`DeOpCommands`).
fn deop_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    // Same offline resolution as `/op` (`GameProfileArgument`).
    let target = ctx.server.find_player(&name);
    let (uuid, pname) = match target {
        Some(eid) => {
            let p = ctx.server.players().players.get(&eid).ok_or_else(unknown_player)?;
            (p.identity.uuid, p.identity.name.clone())
        }
        None => {
            let (uuid, name) = ctx
                .server
                .core().usercache
                .get_by_name(&name)
                .ok_or_else(unknown_player)?;
            (uuid, name)
        }
    };
    if !ctx.server.core_mut().ops.deop(&uuid, &pname) {
        return Err(crate::lang_msg("commands.deop.failed", &[]));
    }
    ctx.server
        .core().ops
        .queue_save(&ctx.server.core().config.ops_file.clone())
        .map_err(|e| e.to_string())?;
    ctx.server.services().shared_net.publish_ops(&ctx.server.core().config.ops_file, &ctx.server.core().ops);
    if let Some(target) = target {
        if let Some(p) = ctx.server.players_mut().players.get_mut(&target) {
            p.op_level = 0;
        }
        ctx.server.send_permission_level(target);
    }
    send_success(
        ctx,
        Text::translatable_with("commands.deop.success", vec![Text::literal(pname)]),
    );
    // `DeOpCommands.deopPlayers` sweeps the whitelist afterwards
    // (`DeOpCommands`): the removed op may no longer be listed.
    crate::access_cmds::kick_unlisted_players(ctx);
    Ok(())
}

/// `CommandSourceStack.sendSuccess(..., true)` + `broadcastToAdmins`
/// (`CommandSourceStack`). Admin copies go to every *other*
/// online player with `op_level >= 3` (assignment; vanilla uses `isOp`).
pub(crate) fn send_success(ctx: &mut CommandCtx, message: Text) {
    if ctx.silent {
        return;
    }
    send_feedback(ctx, message.clone());
    broadcast_to_admins(ctx, message);
}

/// `CommandSourceStack.sendSuccess(..., false)`: the source's own line, without the admin copy.
pub(crate) fn send_feedback(ctx: &mut CommandCtx, message: Text) {
    if ctx.silent {
        return;
    }
    if let Some(eid) = ctx.player {
        send_system(ctx.server, eid, message);
    } else {
        // Console/RCON reply: the rendered English line (`Component.getString()`).
        ctx.output.push(message.to_plain());
    }
}

/// `CommandSourceStack.broadcastToAdmins` (`CommandSourceStack`).
fn broadcast_to_admins(ctx: &mut CommandCtx, message: Text) {
    // `CommandSourceStack.broadcastToAdmins` names `getDisplayName()`.
    let admin = Text::translatable_with(
        "chat.type.admin",
        vec![crate::message_cmds::sender_display(ctx), message],
    )
    .named("gray")
    .italic();
    let source = ctx.player;
    let targets: Vec<i32> = ctx
        .server
        .players().players
        .values()
        .filter(|p| Some(p.eid) != source && p.op_level >= 3)
        .map(|p| p.eid)
        .collect();
    for eid in targets {
        send_system(ctx.server, eid, admin.clone());
    }
}

pub(crate) fn send_system(server: &dyn crate::host::CommandHost, eid: i32, content: Text) {
    if let Some(p) = server.players().players.get(&eid) {
        crate::record_feedback(&content);
        p.conn.send(up::SystemChat::ID, &up::SystemChat { content, overlay: false });
    }
}
