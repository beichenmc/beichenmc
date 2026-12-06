//! `/version`, `/warden_spawn_tracker`, `/swing`, `/spectate` — vanilla `VersionCommand`,
//! `WardenSpawnTrackerCommand`, `SwingCommand`, `SpectateCommand`.

use mc_protocol::text::Text;
use mc_rules::spear::AttackAnimation;

use crate::{int_at, int_min_at, lang_msg, player_cmds, swing_animation_at, time_at_min, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`WardenSpawnTrackerCommand`, `SwingCommand`).
const OP_GAMEMASTER: u8 = 2;
/// `Commands.LEVEL_ADMINS` (SetPlayerIdleTimeoutCommand).
const OP_ADMIN: u8 = 3;
/// `Commands.LEVEL_ALL` — `/version` checks permissions on a dedicated server
/// (`VersionCommand.register(…, checkPermissions)`), so it needs level 2 there.
const OP_VERSION: u8 = 2;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register the three commands (`VersionCommand.register`, `WardenSpawnTrackerCommand.register`,
/// `SwingCommand.register`). The tracker tree is `WardenSpawnTrackerCommand`.
pub fn register(d: &mut Dispatcher) {
    // version
    let version = d.literal("version");
    d.require(version, OP_VERSION);
    d.on(version, OP_VERSION, |ctx| version_cmd(ctx));

    // warden_spawn_tracker clear | set <warning_level>
    let tracker = d.literal("warden_spawn_tracker");
    d.require(tracker, OP_GAMEMASTER);
    let clear = d.child(tracker, literal("clear"), OP_GAMEMASTER);
    d.on(clear, OP_GAMEMASTER, |ctx| tracker_clear(ctx));
    let set = d.child(tracker, literal("set"), OP_GAMEMASTER);
    let level = d.child(
        set,
        arg("warning_level", ArgumentKind::IntegerRange { min: Some(0), max: Some(4) }),
        OP_GAMEMASTER,
    );
    d.on(level, OP_GAMEMASTER, |ctx| tracker_set(ctx));

    // spectate [<target> [<player>]]
    let spectate = d.literal("spectate");
    d.require(spectate, OP_GAMEMASTER);
    d.on(spectate, OP_GAMEMASTER, |ctx| spectate_cmd(ctx, None, None));
    let target = d.child(spectate, arg("target", ArgumentKind::Entity { single: true, players_only: false }), OP_GAMEMASTER);
    d.on(target, OP_GAMEMASTER, |ctx| {
        let t = ctx.parsed.args[0].clone();
        spectate_cmd(ctx, Some(t), None)
    });
    let player = d.child(target, arg("player", ArgumentKind::Entity { single: true, players_only: true }), OP_GAMEMASTER);
    d.on(player, OP_GAMEMASTER, |ctx| {
        let t = ctx.parsed.args[0].clone();
        let p = ctx.parsed.args[1].clone();
        spectate_cmd(ctx, Some(t), Some(p))
    });

    // `SetPlayerIdleTimeoutCommand.register` (SetPlayerIdleTimeoutCommand).
    let idle = d.literal("setidletimeout");
    d.require(idle, OP_ADMIN);
    let minutes = d.child(
        idle,
        arg("minutes", ArgumentKind::IntegerRange { min: Some(0), max: None }),
        OP_ADMIN,
    );
    d.on(minutes, OP_ADMIN, idle_timeout_cmd);

    // swing [<targets>] [mainhand|offhand [<animation> [<duration>]]]: `SwingCommand.register` (SwingCommand), `SwingCommand.handSwing` (SwingCommand).
    let swing = d.literal("swing");
    d.require(swing, OP_GAMEMASTER);
    d.on(swing, OP_GAMEMASTER, |ctx| swing_cmd(ctx, None, Hand::Main, AttackAnimation::DEFAULT));
    let targets = d.child(
        swing,
        arg("targets", ArgumentKind::Entity { single: false, players_only: false }),
        OP_GAMEMASTER,
    );
    d.on(targets, OP_GAMEMASTER, |ctx| {
        let raw = ctx.parsed.args[0].clone();
        swing_cmd(ctx, Some(raw), Hand::Main, AttackAnimation::DEFAULT)
    });
    for (name, hand) in [("mainhand", Hand::Main), ("offhand", Hand::Off)] {
        let node = d.child(targets, literal(name), OP_GAMEMASTER);
        d.on(node, OP_GAMEMASTER, move |ctx| {
            let raw = ctx.parsed.args[0].clone();
            swing_cmd(ctx, Some(raw), hand, AttackAnimation::DEFAULT)
        });
        // `Commands.argument("animation", SwingAnimationArgument.swingAnimationType())`:
        // `args[1]`, the default duration is `SwingAnimation.DEFAULT` (6 ticks).
        let anim = d.child(node, arg("animation", ArgumentKind::SwingAnimation), OP_GAMEMASTER);
        d.on(anim, OP_GAMEMASTER, move |ctx| {
            let raw = ctx.parsed.args[0].clone();
            let kind = swing_animation_at(ctx, 1)?;
            let animation = AttackAnimation { kind, duration: AttackAnimation::DEFAULT.duration };
            swing_cmd(ctx, Some(raw), hand, animation)
        });
        // `Commands.argument("duration", TimeArgument.time(1))`: `args[2]`, minimum 1 tick.
        let dur = d.child(anim, arg("duration", ArgumentKind::Time { min: 1 }), OP_GAMEMASTER);
        d.on(dur, OP_GAMEMASTER, move |ctx| {
            let raw = ctx.parsed.args[0].clone();
            let kind = swing_animation_at(ctx, 1)?;
            let duration = time_at_min(ctx, 2, 1)?;
            swing_cmd(ctx, Some(raw), hand, AttackAnimation { kind, duration })
        });
    }

    for alias in ["ver", "bukkit:ver", "bukkit:version"] {
        let n = d.literal(alias);
        d.require(n, OP_VERSION);
        // Bukkit's aliases of `version`: a bare alias runs the same handler
        // (the redirect alone leaves the node non-executable, so `ver` on its
        // own was "Incomplete command").
        d.on(n, OP_VERSION, version_cmd);
        d.nodes[n].redirect = Some(version);
    }
}

/// `VersionCommand.execute` (VersionCommand): the header, then
/// `dumpVersion` (lines 31-39) with the release metadata of the pinned release (`mc_data::meta`, generated from `.vanilla/version.json` by `crates/data/build.rs`).
fn version_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let lines = [
        Text::translatable("commands.version.header"),
        Text::translatable_with("commands.version.id", vec![Text::literal(mc_data::GAME_VERSION)]),
        Text::translatable_with("commands.version.name", vec![Text::literal(mc_data::WORLD_VERSION_NAME)]),
        Text::translatable_with("commands.version.data", vec![Text::literal(mc_data::DATA_VERSION.to_string())]),
        Text::translatable_with("commands.version.series", vec![Text::literal(mc_data::WORLD_VERSION_SERIES)]),
        Text::translatable_with(
            "commands.version.protocol",
            vec![
                Text::literal(mc_data::PROTOCOL_VERSION.to_string()),
                Text::literal(format!("0x{:x}", mc_data::PROTOCOL_VERSION)),
            ],
        ),
        Text::translatable_with(
            "commands.version.build_time",
            vec![Text::literal(mc_data::WORLD_VERSION_BUILD_TIME)],
        ),
        Text::translatable_with("commands.version.pack.resource", vec![Text::literal(mc_data::PACK_VERSION_RESOURCE)]),
        Text::translatable_with("commands.version.pack.data", vec![Text::literal(mc_data::PACK_VERSION_DATA)]),
        Text::translatable(if mc_data::WORLD_VERSION_STABLE {
            "commands.version.stable.yes"
        } else {
            "commands.version.stable.no"
        }),
    ];
    for line in lines {
        player_cmds::send_feedback(ctx, line);
    }
    Ok(())
}

/// `WardenSpawnTrackerCommand.resetTracker` (WardenSpawnTrackerCommand) for the executing player
/// (`getPlayerOrException`, CommandSourceStack): the tracker is reset and the player tracked, so
/// the reply is `RESPONSE_RESET`'s single line (`commands.warden_spawn_tracker.clear.success.single`) and the
/// command returns the tracked total, 1.
fn tracker_clear(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?;
    if let Some(p) = ctx.server.players_mut().players.get_mut(&eid) {
        p.warden_spawn_tracker.reset();
    }
    let name = crate::entity_display_name(ctx.server, eid);
    player_cmds::send_success(
        ctx,
        Text::translatable_with("commands.warden_spawn_tracker.clear.success.single", vec![name]),
    );
    ctx.result = Some((true, 1));
    Ok(())
}

/// `SetPlayerIdleTimeoutCommand.setIdleTimeout` (SetPlayerIdleTimeoutCommand):
/// the server-wide idle timeout in minutes; 0 disables it.
fn idle_timeout_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    // `IntegerArgumentType.integer(0)` (SetPlayerIdleTimeoutCommand).
    let minutes = int_min_at(ctx, 0, 0)?;
    ctx.server.core_mut().player_idle_timeout = minutes;
    if minutes > 0 {
        player_cmds::send_success(
            ctx,
            Text::translatable_with("commands.setidletimeout.success", vec![Text::literal(minutes.to_string())]),
        );
    } else {
        player_cmds::send_success(ctx, Text::translatable("commands.setidletimeout.success.disabled"));
    }
    Ok(())
}

/// `WardenSpawnTrackerCommand.setWarningLevel` (WardenSpawnTrackerCommand), reached by the
/// `set <warning_level>` branch of `register`; its `integer(0, 4)` bound is the register tree's.
fn tracker_set(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?;
    // `IntegerArgumentType.integer(0, 4)`: the bound on the `set` branch of the register tree.
    let level = int_at(ctx, 0, 0, 4)?;
    if let Some(p) = ctx.server.players_mut().players.get_mut(&eid) {
        p.warden_spawn_tracker.set_warning_level(level);
    }
    let name = crate::entity_display_name(ctx.server, eid);
    player_cmds::send_success(
        ctx,
        Text::translatable_with("commands.warden_spawn_tracker.set.success.single", vec![name]),
    );
    // `return tracker.sendFeedback(...)` (`WardenSpawnTrackerCommand`): the tracked total.
    ctx.result = Some((true, 1));
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hand {
    Main,
    Off,
}

/// `SwingCommand.swing` (SwingCommand): each living target runs
/// `LivingEntity.swing(hand, animation, true)`, and every living target is tracked whether or not
/// the swing starts (`tracker.track(livingEntity)` is unconditional). Without `targets` the
/// executing entity swings (`getEntityOrException`). `hand` is the `InteractionHand` ordinal
/// (`LivingEntity`).
fn swing_cmd(ctx: &mut CommandCtx, raw: Option<String>, hand: Hand, anim: AttackAnimation) -> Result<(), String> {
    let targets: Vec<i32> = match raw {
        None => vec![ctx.player.ok_or_else(|| lang_msg("permissions.requires.entity", &[]))?],
        Some(raw) => crate::resolve_entity_list(ctx, &raw)?,
    };
    let hand_ordinal: u8 = match hand {
        Hand::Main => 0,
        Hand::Off => 1,
    };
    let mut living: Vec<i32> = Vec::new();
    for eid in targets {
        let is_living = ctx.server.players().players.contains_key(&eid)
            || matches!(
                ctx.server.entity_of(eid).map(|e| &e.data),
                Some(beichen_player::entity::store::EntData::Mob(_))
            );
        if !is_living {
            continue;
        }
        if ctx.server.players().players.contains_key(&eid) {
            // Players keep the `SwingState.startIfAble` gate (`LivingEntity`).
            ctx.server.swing_animate(eid, hand_ordinal, anim, true);
        } else {
            ctx.server.broadcast_swing(eid, hand_ordinal, anim, true);
        }
        living.push(eid);
    }
    match living.len() {
        0 => Err(lang_msg("commands.swing.failed.notliving", &[])),
        1 => {
            let name = crate::entity_display_name(ctx.server, living[0]);
            player_cmds::send_success(ctx, Text::translatable_with("commands.swing.success.single", vec![name]));
            // `return tracker.sendFeedback(...)` (`SwingCommand`): the tracked total.
            ctx.result = Some((true, 1));
            Ok(())
        }
        n => {
            player_cmds::send_success(
                ctx,
                Text::translatable_with("commands.swing.success.multiple", vec![Text::literal(n.to_string())]),
            );
            // `return tracker.sendFeedback(...)` (`SwingCommand`): the tracked total.
            ctx.result = Some((true, n as i32));
            Ok(())
        }
    }
}

/// `SpectateCommand.spectate` (SpectateCommand): the player (the
/// executor unless named) must be a spectator; the camera goes to `target`
/// or back to the player (`ClientboundSetCameraPacket`).
fn spectate_cmd(ctx: &mut CommandCtx, target: Option<String>, player: Option<String>) -> Result<(), String> {
    let player_id = match player {
        Some(raw) => crate::resolve_entity(ctx, &raw)?,
        None => ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))?,
    };
    let target_id = match target {
        Some(raw) => Some(crate::resolve_entity(ctx, &raw)?),
        None => None,
    };
    // `player == target` (`ERROR_SELF`).
    if target_id == Some(player_id) {
        return Err(lang_msg("commands.spectate.self", &[]));
    }
    let spectator = ctx
        .server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR);
    if !spectator {
        let name = crate::entity_display_name(ctx.server, player_id);
        return Err(lang_msg("commands.spectate.not_spectator", &[&name.to_plain()]));
    }
    // `target.getType().clientTrackingRange() == 0` (`ERROR_CANNOT_SPECTATE`).
    if let Some(t) = target_id {
        let type_name = if ctx.server.players().players.contains_key(&t) {
            "minecraft:player".to_string()
        } else {
            ctx.server.entity_of(t).map(|e| e.kind.type_name().to_string()).unwrap_or_default()
        };
        let range = mc_data::entity::EntityType::from_name(&type_name)
            .map(|ty| ty.record().client_tracking_range)
            .unwrap_or(0);
        if range == 0 {
            let name = crate::entity_display_name(ctx.server, t);
            return Err(lang_msg("commands.spectate.cannot_spectate", &[&name.to_plain()]));
        }
    }
    // `ServerPlayer.setCamera(target)` (`ServerPlayer`): the
    // camera state, the teleport to the target, the chunk move and the
    // `SetCamera` packet all live in the spectator module.
    ctx.server.set_camera(player_id, target_id);
    let msg = match target_id {
        Some(t) => {
            let name = crate::entity_display_name(ctx.server, t);
            Text::translatable_with("commands.spectate.success.started", vec![name])
        }
        None => Text::translatable("commands.spectate.success.stopped"),
    };
    player_cmds::send_feedback(ctx, msg);
    Ok(())
}
