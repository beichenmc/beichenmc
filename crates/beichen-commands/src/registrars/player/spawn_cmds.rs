//! `/setworldspawn` and `/spawnpoint` — vanilla `SetWorldSpawnCommand` and
//! `SetSpawnCommand`. `/setworldspawn` stores the overworld spawn (`pos` + yaw/pitch) in
//! `level.dat` and broadcasts the default-spawn packet (`MinecraftServer.setRespawnData`);
//! `/spawnpoint` stores a forced respawn config per target with no chat message.

use mc_data::math::BlockPos;
use mc_protocol::text::Text;
use crate::response::{ElementType, ResponseTracker};

use crate::{entity_display_name, java_float, lang_msg, parse_world_coord, players_targets, world_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::RespawnConfig;

/// `Commands.LEVEL_GAMEMASTERS` (SetWorldSpawnCommand, SetSpawnCommand).
const OP: u8 = 2;

/// `RotationArgument.getRotation` (RotationArgument, WorldCoordinates): the `<yRot> <xRot>`
/// tokens at `at`, each `~` relative to the matching source rotation. Returns `(yaw, pitch)`.
fn rotation_at(ctx: &CommandCtx, at: usize) -> Result<(f32, f32), String> {
    let (y_rot, x_rot) = ctx.source_rotation();
    let yaw = parse_world_coord(&ctx.parsed.args[at], false)?.resolve(y_rot as f64)?;
    let pitch = parse_world_coord(&ctx.parsed.args[at + 1], false)?.resolve(x_rot as f64)?;
    Ok((yaw as f32, pitch as f32))
}

/// `LevelData.RespawnData.of` (LevelData): yaw wrapped with `Mth.wrapDegrees`, pitch clamped to [-90, 90].
fn respawn_angles(yaw: f32, pitch: f32) -> (f32, f32) {
    (crate::wrap_deg_f(yaw as f64), pitch.clamp(-90.0, 90.0))
}

/// `BlockPos.containing(source.getPosition())` — the executor's feet, floored.
fn source_block_pos(ctx: &CommandCtx) -> BlockPos {
    let (x, y, z) = ctx.source_position();
    BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32)
}

/// `BlockPosArgument.getSpawnablePos` (BlockPosArgument): the block position at `at`, which must
/// satisfy `Level.isInSpawnableBounds` (`argument.pos.outofbounds`).
fn spawnable_pos_at(ctx: &CommandCtx, at: usize) -> Result<BlockPos, String> {
    let pos = world_cmds::parse_block_pos(ctx, &ctx.parsed.args[at..at + 3])?;
    if !crate::is_in_spawnable_bounds(pos.x as f64, pos.y as f64, pos.z as f64) {
        return Err(lang_msg("argument.pos.outofbounds", &[]));
    }
    Ok(pos)
}

/// `SetWorldSpawnCommand.setSpawn` (SetWorldSpawnCommand).
fn set_world_spawn(ctx: &mut CommandCtx, pos: BlockPos, rotation: (f32, f32)) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let (yaw, pitch) = respawn_angles(rotation.0, rotation.1);
    ctx.server.set_world_spawn(pos, yaw, pitch);
    let dimension = ctx.server.level(ctx.source_level()).dimension.to_string();
    let message = Text::translatable_with(
        "commands.setworldspawn.success",
        vec![
            Text::literal(pos.x.to_string()),
            Text::literal(pos.y.to_string()),
            Text::literal(pos.z.to_string()),
            Text::literal(java_float(yaw)),
            Text::literal(java_float(pitch)),
            Text::literal(dimension),
        ],
    );
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

/// `SetSpawnCommand.setSpawn` (SetSpawnCommand): a forced respawn config per target
/// (`setRespawnPosition(RespawnConfig(RespawnData.of(...), true), false)`), then the success line.
fn set_spawn(ctx: &mut CommandCtx, targets: Vec<i32>, pos: BlockPos, rotation: (f32, f32)) -> Result<(), String> {
    let (yaw, pitch) = respawn_angles(rotation.0, rotation.1);
    let dimension = ctx.server.level(ctx.source_level()).dimension.to_string();
    let mut tracker = ResponseTracker::new();
    for &eid in &targets {
        ctx.server.set_respawn_position(
            eid,
            RespawnConfig { pos, dimension: dimension.clone(), angle: yaw, pitch, forced: true },
            false,
        );
        tracker.track(eid, 1);
    }
    // `throwIfZero` (CommandResponseTracker); the player argument never yields zero targets.
    if tracker.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    // `RESPONSE_SET` (SetSpawnCommand): the `.new` keys in the lang file are `renamed` to
    // `commands.spawnpoint.success.{single,multiple}` by `deprecated.json` (Language).
    let base = [
        Text::literal(pos.x.to_string()),
        Text::literal(pos.y.to_string()),
        Text::literal(pos.z.to_string()),
        Text::literal(java_float(yaw)),
        Text::literal(java_float(pitch)),
        Text::literal(dimension),
    ];
    let message = tracker.dispatch(
        ElementType::NonZero,
        |&eid, _| {
            let mut args = base.to_vec();
            args.push(entity_display_name(ctx.server, eid));
            Text::translatable_with("commands.spawnpoint.success.single", args)
        },
        |count, _| {
            let mut args = base.to_vec();
            args.push(Text::literal(count.to_string()));
            Text::translatable_with("commands.spawnpoint.success.multiple", args)
        },
    );
    // `return tracker.sendFeedback(...)` (SetSpawnCommand): one track per target.
    ctx.result = Some((true, targets.len() as i32));
    crate::player_cmds::send_success(ctx, message);
    Ok(())
}

/// The executing player for the target-less `/spawnpoint` (`getPlayerOrException`, the
/// `permissions.requires.player` error from a console source).
fn self_player(ctx: &CommandCtx) -> Result<i32, String> {
    ctx.player.ok_or_else(|| lang_msg("permissions.requires.player", &[]))
}

/// Register `/setworldspawn` (SetWorldSpawnCommand) and `/spawnpoint` (SetSpawnCommand).
pub fn register(d: &mut Dispatcher) {
    // setworldspawn [pos] [rotation] — `pos` at 0..3, `rotation` at 3..5.
    let root = d.literal("setworldspawn");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        let pos = source_block_pos(ctx);
        set_world_spawn(ctx, pos, (0.0, 0.0))
    });
    let pos = d.child(root, NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos }, OP);
    d.on(pos, OP, |ctx| {
        let at = spawnable_pos_at(ctx, 0)?;
        set_world_spawn(ctx, at, (0.0, 0.0))
    });
    let rotation = d.child(pos, NodeKind::Argument { name: "rotation".into(), arg: ArgumentKind::Rotation }, OP);
    d.on(rotation, OP, |ctx| {
        let at = spawnable_pos_at(ctx, 0)?;
        let angles = rotation_at(ctx, 3)?;
        set_world_spawn(ctx, at, angles)
    });

    // spawnpoint [targets] [pos] [rotation] — `targets` at 0, `pos` at 1..4, `rotation` at 4..6.
    let root = d.literal("spawnpoint");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        let me = self_player(ctx)?;
        let pos = source_block_pos(ctx);
        set_spawn(ctx, vec![me], pos, (0.0, 0.0))
    });
    let targets = d.child(
        root,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        OP,
    );
    d.on(targets, OP, |ctx| {
        let raw = ctx.parsed.args[0].clone();
        let players = players_targets(ctx, &raw)?;
        let pos = source_block_pos(ctx);
        set_spawn(ctx, players, pos, (0.0, 0.0))
    });
    let pos = d.child(targets, NodeKind::Argument { name: "pos".into(), arg: ArgumentKind::BlockPos }, OP);
    d.on(pos, OP, |ctx| {
        let raw = ctx.parsed.args[0].clone();
        let players = players_targets(ctx, &raw)?;
        let at = spawnable_pos_at(ctx, 1)?;
        set_spawn(ctx, players, at, (0.0, 0.0))
    });
    let rotation = d.child(pos, NodeKind::Argument { name: "rotation".into(), arg: ArgumentKind::Rotation }, OP);
    d.on(rotation, OP, |ctx| {
        let raw = ctx.parsed.args[0].clone();
        let players = players_targets(ctx, &raw)?;
        let at = spawnable_pos_at(ctx, 1)?;
        let angles = rotation_at(ctx, 4)?;
        set_spawn(ctx, players, at, angles)
    });
}
