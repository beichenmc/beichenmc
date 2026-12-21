//! `/ride` (RideCommand) and `/rotate` (RotateCommand), 26.2.
//!
//! `ride` uses the passenger model of `gameplay::passengers` (`startRiding` / `stopRiding`).
//! `rotate` is `Entity.forceSetRotation`: a relative (`~`) component adds to the entity's current
//! rotation, an absolute one replaces it; `facing` aims the entity with `Entity.lookAt`.

use mc_protocol::text::Text;

use crate::host::CommandHost;

use crate::teleport::{look_at_entity, look_at_pos};
use crate::{
    entity_display_name, lang_msg, parse_world_coord, player_cmds, resolve_entity,
    vec3_at, ArgumentKind, Coord, CommandCtx, Dispatcher, NodeKind,
};

/// `Commands.LEVEL_GAMEMASTERS` (RideCommand, RotateCommand).
const OP: u8 = 2;

/// Register `/ride` and `/rotate` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let entity = || ArgumentKind::Entity { single: true, players_only: false };

    let ride = d.literal("ride");
    d.require(ride, OP);
    let ride_target = d.child(ride, NodeKind::Argument { name: "target".into(), arg: entity() }, OP);
    let mount = d.child(ride_target, NodeKind::Literal("mount".into()), OP);
    let vehicle = d.child(mount, NodeKind::Argument { name: "vehicle".into(), arg: entity() }, OP);
    d.on(vehicle, OP, ride_mount);
    let dismount = d.child(ride_target, NodeKind::Literal("dismount".into()), OP);
    d.on(dismount, OP, ride_dismount);

    let rotate = d.literal("rotate");
    d.require(rotate, OP);
    let rotate_target = d.child(rotate, NodeKind::Argument { name: "target".into(), arg: entity() }, OP);
    // `<rotation>` consumes two tokens: args[1] yRot, args[2] xRot (RotationArgument).
    let rotation = d.child(rotate_target, NodeKind::Argument { name: "rotation".into(), arg: ArgumentKind::Rotation }, OP);
    d.on(rotation, OP, rotate_rotation);
    let facing = d.child(rotate_target, NodeKind::Literal("facing".into()), OP);
    let facing_entity = d.child(facing, NodeKind::Literal("entity".into()), OP);
    let facing_target = d.child(facing_entity, NodeKind::Argument { name: "facingEntity".into(), arg: entity() }, OP);
    d.on(facing_target, OP, |ctx| rotate_facing_entity(ctx, "feet"));
    let facing_anchor =
        d.child(facing_target, NodeKind::Argument { name: "facingAnchor".into(), arg: ArgumentKind::EntityAnchor }, OP);
    d.on(facing_anchor, OP, |ctx| {
        let anchor = ctx.parsed.args[2].clone();
        rotate_facing_entity(ctx, &anchor)
    });
    let facing_location =
        d.child(facing, NodeKind::Argument { name: "facingLocation".into(), arg: ArgumentKind::Vec3 }, OP);
    d.on(facing_location, OP, rotate_facing_location);
}

/// `EntityArgument` target name (`Entity.getDisplayName()`).
fn name_of(server: &dyn CommandHost, eid: i32) -> String {
    entity_display_name(server, eid).to_plain()
}

/// `Entity.getVehicle()`-level passenger list: a player's or entity's direct passengers.
fn passengers_of(server: &dyn CommandHost, eid: i32) -> Vec<i32> {
    if let Some(p) = server.players().players.get(&eid) {
        return p.passengers.clone();
    }
    server.entity_of(eid).map(|e| e.passengers.clone()).unwrap_or_default()
}

/// `Entity.getSelfAndPassengers()` as a list.
fn self_and_passengers(server: &dyn CommandHost, eid: i32) -> Vec<i32> {
    let mut out = vec![eid];
    let mut next = 0;
    while next < out.len() {
        let cur = out[next];
        next += 1;
        out.extend(passengers_of(server, cur));
    }
    out
}

/// `Entity.level()`.
fn level_of(server: &dyn CommandHost, eid: i32) -> Option<beichen_state::level::LevelId> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(p.level);
    }
    server.entity_of(eid).map(|e| e.level)
}

/// `RideCommand.mount` (RideCommand): refusals in vanilla's order, then `startRiding`.
fn ride_mount(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw_target = ctx.parsed.args[0].clone();
    let raw_vehicle = ctx.parsed.args[1].clone();
    let target = resolve_entity(ctx, &raw_target)?;
    let vehicle = resolve_entity(ctx, &raw_vehicle)?;
    let target_name = name_of(ctx.server, target);
    let vehicle_name = name_of(ctx.server, vehicle);
    if let Some(current) = ctx.server.passengers_vehicle_of(target) {
        return Err(lang_msg("commands.ride.already_riding", &[&target_name, &name_of(ctx.server, current)]));
    }
    // `vehicle.is(EntityTypes.PLAYER)`.
    if ctx.server.players().players.contains_key(&vehicle) {
        return Err(lang_msg("commands.ride.mount.failure.cant_ride_players", &[]));
    }
    if self_and_passengers(ctx.server, target).contains(&vehicle) {
        return Err(lang_msg("commands.ride.mount.failure.loop", &[]));
    }
    if level_of(ctx.server, target) != level_of(ctx.server, vehicle) {
        return Err(lang_msg("commands.ride.mount.failure.wrong_dimension", &[]));
    }
    if !ctx.server.passengers_mount_forced(target, vehicle) {
        return Err(lang_msg("commands.ride.mount.failure.generic", &[&target_name, &vehicle_name]));
    }
    let line = lang_msg("commands.ride.mount.success", &[&target_name, &vehicle_name]);
    player_cmds::send_success(ctx, Text::literal(line));
    // `return 1` (`RideCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

/// `RideCommand.dismount` (RideCommand): a target with no vehicle is `commands.ride.not_riding`; otherwise
/// the target stops riding and `commands.ride.dismount.success` goes out with `sendSuccess(…, true)`. Returns 1.
fn ride_dismount(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw_target = ctx.parsed.args[0].clone();
    let target = resolve_entity(ctx, &raw_target)?;
    let target_name = name_of(ctx.server, target);
    let Some(vehicle) = ctx.server.passengers_vehicle_of(target) else {
        return Err(lang_msg("commands.ride.not_riding", &[&target_name]));
    };
    let vehicle_name = name_of(ctx.server, vehicle);
    ctx.server.passengers_dismount(target);
    let line = lang_msg("commands.ride.dismount.success", &[&target_name, &vehicle_name]);
    player_cmds::send_success(ctx, Text::literal(line));
    ctx.result = Some((true, 1));
    Ok(())
}

/// `Entity.getXRot()`/`getYRot()` for a player or entity.
fn rotation_of(server: &dyn CommandHost, eid: i32) -> Option<(f32, f32)> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some((p.y_rot, p.x_rot));
    }
    server.entity_of(eid).map(|e| (e.y_rot, e.x_rot))
}

/// Store a rotation on the entity (the state `look_at` writes, which the trackers read), through `Entity.setYRot` /
/// `setXRot` (`Entity`): a non-finite value (a rotation argument that overflowed `f32`) is discarded.
fn set_rotation(server: &mut dyn CommandHost, eid: i32, y_rot: f32, x_rot: f32) {
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        beichen_player::rotation::set_y_rot(&mut p.y_rot, y_rot);
        beichen_player::rotation::set_x_rot(&mut p.x_rot, x_rot);
    } else if let Some(e) = server.entity_of_mut(eid) {
        beichen_player::rotation::set_y_rot(&mut e.y_rot, y_rot);
        beichen_player::rotation::set_x_rot(&mut e.x_rot, x_rot);
    }
}

/// `WorldCoordinate.get(base)` for one rotation component (`WorldCoordinate`): a relative
/// coordinate is the source's rotation plus the offset, in double, then narrowed to float.
fn rotation_component(raw: &str, coord: &Coord, source: f32) -> Result<f32, String> {
    match *coord {
        Coord::Relative(offset) => Ok((source as f64 + offset) as f32),
        Coord::Absolute(value) => Ok(value as f32),
        Coord::Local(_) => Err(lang_msg("parsing.float.invalid", &[raw])),
    }
}

/// `RotateCommand.rotate(source, entity, Coordinates)` (RotateCommand) with
/// `Entity.forceSetRotation`: a relative component is computed as `rot - entity.yRot` and added
/// back to the current rotation (`PositionMoveRotation.calculateAbsolute`), in float arithmetic.
fn rotate_rotation(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let raw_target = ctx.parsed.args[0].clone();
    let raw_y = ctx.parsed.args[1].clone();
    let raw_x = ctx.parsed.args[2].clone();
    let victim = resolve_entity(ctx, &raw_target)?;
    let y = parse_world_coord(&raw_y, false)?;
    let x = parse_world_coord(&raw_x, false)?;
    let (source_y, source_x) = ctx.source_rotation();
    let rot_y = rotation_component(&raw_y, &y, source_y)?;
    let rot_x = rotation_component(&raw_x, &x, source_x)?;
    let (cur_y, cur_x) = rotation_of(ctx.server, victim).ok_or_else(|| lang_msg("commands.attribute.failed.entity", &[&raw_target]))?;
    let y_relative = matches!(y, Coord::Relative(_));
    let x_relative = matches!(x, Coord::Relative(_));
    let relative_or_absolute_y = if y_relative { rot_y - cur_y } else { rot_y };
    let relative_or_absolute_x = if x_relative { rot_x - cur_x } else { rot_x };
    let new_y = if y_relative { cur_y + relative_or_absolute_y } else { relative_or_absolute_y };
    let new_x = if x_relative { cur_x + relative_or_absolute_x } else { relative_or_absolute_x };
    set_rotation(ctx.server, victim, new_y, new_x);
    let line = lang_msg("commands.rotate.success", &[&name_of(ctx.server, victim)]);
    player_cmds::send_success(ctx, Text::literal(line));
    Ok(())
}

/// `LookAt.LookAtEntity` (`rotate … facing entity <target> [anchor]`, RotateCommand).
fn rotate_facing_entity(ctx: &mut CommandCtx, anchor: &str) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let raw_target = ctx.parsed.args[0].clone();
    let raw_facing = ctx.parsed.args[1].clone();
    let victim = resolve_entity(ctx, &raw_target)?;
    let facing = resolve_entity(ctx, &raw_facing)?;
    look_at_entity(ctx, victim, facing, anchor)?;
    let line = lang_msg("commands.rotate.success", &[&name_of(ctx.server, victim)]);
    player_cmds::send_success(ctx, Text::literal(line));
    Ok(())
}

/// `LookAt.LookAtPosition` (`rotate … facing <location>`, RotateCommand).
fn rotate_facing_location(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let raw_target = ctx.parsed.args[0].clone();
    let victim = resolve_entity(ctx, &raw_target)?;
    let (x, y, z) = vec3_at(ctx, 1, true)?;
    look_at_pos(ctx, victim, x, y, z)?;
    let line = lang_msg("commands.rotate.success", &[&name_of(ctx.server, victim)]);
    player_cmds::send_success(ctx, Text::literal(line));
    Ok(())
}
