//! `/raid` — vanilla `RaidCommand`. Needs `LEVEL_ADMINS` (3).
//!
//! The messages are English literals in vanilla (`Component.literal`), so they
//! are literals here too. `/raid start|stop|check|setomen|glow` act on the
//! player's position, as in vanilla.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::text::Text;

use crate::{int_min_at, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use crate::host::MAX_RAID_OMEN_LEVEL;
use beichen_state::misc_state::SoundSource;

const OP: u8 = 3;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/raid` (RaidCommand.register, RaidCommand).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("raid");
    d.require(root, OP);

    let start = d.child(root, literal("start"), OP);
    let start_lvl = d.child(start, arg("omenlvl", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
    d.on(start_lvl, OP, start_cmd);

    let stop = d.child(root, literal("stop"), OP);
    d.on(stop, OP, stop_cmd);

    let check = d.child(root, literal("check"), OP);
    d.on(check, OP, check_cmd);

    let sound = d.child(root, literal("sound"), OP);
    let sound_t = d.child(sound, arg("type", ArgumentKind::Greedy), OP);
    d.on(sound_t, OP, sound_cmd);

    let spawn = d.child(root, literal("spawnleader"), OP);
    d.on(spawn, OP, spawn_leader_cmd);

    let setomen = d.child(root, literal("setomen"), OP);
    let setomen_lvl = d.child(setomen, arg("level", ArgumentKind::IntegerRange { min: Some(0), max: None }), OP);
    d.on(setomen_lvl, OP, setomen_cmd);

    let glow = d.child(root, literal("glow"), OP);
    d.on(glow, OP, glow_cmd);
}

/// `source.getPlayerOrException()`.
fn player_of(ctx: &CommandCtx) -> Result<i32, String> {
    ctx.player.ok_or_else(|| crate::lang_msg("permissions.requires.player", &[]))
}

/// `player.blockPosition()`: the block the player stands in.
fn block_pos_of(ctx: &CommandCtx, eid: i32) -> BlockPos {
    let v = ctx.server.players().players.get(&eid).map(|p| p.pos).unwrap_or(Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    BlockPos::new(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32)
}

/// Java's `Float.toString` for the values `/raid check` prints: a whole number
/// keeps its `.0`.
fn java_float(v: f32) -> String {
    if v.is_finite() && v.fract() == 0.0 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

/// `RaidCommand.start` (RaidCommand): a raid at the player's position.
fn start_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = player_of(ctx)?;
    let omen = int_min_at(ctx, 0, 0)?;
    let level = ctx.server.player_level(eid);
    let pos = block_pos_of(ctx, eid);
    if ctx.server.raid_get_at(level, pos).is_some() {
        return Err("Raid already started close by".into());
    }
    let Some(id) = ctx.server.raid_create_or_extend(eid, pos) else {
        return Err("Failed to create a raid in your local village".into());
    };
    ctx.server.raid_set_omen_level(level, id, omen);
    player_cmds::send_feedback(ctx, Text::literal("Created a raid in your local village"));
    Ok(())
}

/// `RaidCommand.stop` (RaidCommand): stop the raid covering the player's position.
fn stop_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = player_of(ctx)?;
    let level = ctx.server.player_level(eid);
    let pos = block_pos_of(ctx, eid);
    let Some(id) = ctx.server.raid_get_at(level, pos) else {
        return Err("No raid here".into());
    };
    ctx.server.raid_stop(level, id);
    player_cmds::send_feedback(ctx, Text::literal("Stopped raid"));
    Ok(())
}

/// `RaidCommand.check` (RaidCommand): the two status lines for the raid at the player's position.
fn check_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = player_of(ctx)?;
    let level = ctx.server.player_level(eid);
    let pos = block_pos_of(ctx, eid);
    let report = ctx.server.raid_get_at(level, pos)
        .and_then(|id| ctx.server.raid_report(level, id))
        .ok_or_else(|| "Found no started raids".to_string())?;
    player_cmds::send_feedback(ctx, Text::literal("Found a started raid!"));
    player_cmds::send_feedback(
        ctx,
        Text::literal(format!(
            "Num groups spawned: {} Raid omen level: {} Num mobs: {} Raid health: {} / {}",
            report.groups_spawned,
            report.omen_level,
            report.raiders_alive,
            java_float(report.health_alive),
            java_float(report.total_health),
        )),
    );
    Ok(())
}

/// `RaidCommand.playSound` (RaidCommand): `local` plays the raid horn five blocks east of the
/// source (`RAID_HORN`, NEUTRAL, volume 2, pitch 1).
fn sound_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    if ctx.parsed.args[0] == "local" {
        let (x, y, z) = ctx.source_position();
        let pos = Vec3 { x: x + 5.0, y, z };
        ctx.server.broadcast_sound(ctx.source_level(), "minecraft:event.raid.horn", pos, SoundSource::Neutral, 2.0, 1.0);
    }
    Ok(())
}

/// `RaidCommand.spawnLeader` (RaidCommand): the success line is sent before the spawn, as in vanilla.
fn spawn_leader_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    player_cmds::send_feedback(ctx, Text::literal("Spawned a raid captain"));
    let (x, y, z) = ctx.source_position();
    let level = ctx.source_level();
    ctx.server.raid_spawn_leader(level, Vec3 { x, y, z })
        .map(|_| ())
        .ok_or_else(|| "Pillager failed to spawn".to_string())
}

/// `RaidCommand.setRaidOmenLevel` (RaidCommand).
fn setomen_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = player_of(ctx)?;
    let omen = int_min_at(ctx, 0, 0)?;
    let level = ctx.server.player_level(eid);
    let pos = block_pos_of(ctx, eid);
    let Some(id) = ctx.server.raid_get_at(level, pos) else {
        return Err("No raid found here".into());
    };
    if omen > MAX_RAID_OMEN_LEVEL {
        return Err(format!("Sorry, the max raid omen level you can set is {MAX_RAID_OMEN_LEVEL}"));
    }
    let before = ctx.server.raid_omen_level(level, id).unwrap_or(0);
    ctx.server.raid_set_omen_level(level, id, omen);
    player_cmds::send_feedback(
        ctx,
        Text::literal(format!("Changed village's raid omen level from {before} to {omen}")),
    );
    Ok(())
}

/// `RaidCommand.glow` (RaidCommand): 1000 ticks of glowing at amplifier 1 for every raider.
fn glow_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let eid = player_of(ctx)?;
    let level = ctx.server.player_level(eid);
    let pos = block_pos_of(ctx, eid);
    let Some(id) = ctx.server.raid_get_at(level, pos) else {
        return Ok(());
    };
    let Some(glow) = mc_rules::effects::MobEffect::from_name("minecraft:glowing") else {
        return Ok(());
    };
    for raider in ctx.server.raid_raider_eids(level, id) {
        let inst = mc_rules::effects::MobEffectInstance::with_details(&glow, 1000, 1, false, true, true);
        ctx.server.apply_effect_mob(raider, inst);
    }
    Ok(())
}
