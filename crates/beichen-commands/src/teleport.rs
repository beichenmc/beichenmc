//! Entity selector resolution, coordinate/rotation parsing, and `/tp` / `/teleport` helpers.

use crate::ast::*;
use crate::components::{entity_display_name, entity_eye_height};
use crate::coords::{local_position, parse_local, parse_world_coord};
use crate::parser::format_double;
use crate::{CommandCtx, lang_msg, player_cmds, response, selectors};

// ---------------------------------------------------------------------------
// Teleport helpers — ported from `TeleportCommand`
// (`vanilla-reference`).
// ---------------------------------------------------------------------------

/// Resolve one entity argument token to a single entity id.
/// `EntityArgument` single semantics (`EntityArgument`):
/// a selector resolves exactly one match, a name resolves one player.
pub(crate) fn resolve_entity(ctx: &mut CommandCtx, arg: &str) -> Result<i32, String> {
    if selectors::EntitySelector::is_selector(arg) {
        let sel = selectors::EntitySelector::parse(arg).map_err(|e| e.to_string())?;
        let mut m = sel.resolve(ctx)?;
        // `EntityArgument.findSingleEntity` (`EntityArgument`): none → `NO_ENTITIES_FOUND`.
        if m.is_empty() {
            return Err(lang_msg("argument.entity.notfound.entity", &[]));
        }
        if m.len() != 1 {
            return Err(lang_msg("argument.entity.toomany", &[]));
        }
        Ok(m.remove(0).id)
    } else {
        // `EntitySelectorParser.parseNameOrUUID`: the bare argument
        // is tried as a UUID FIRST, then as a player name, and a UUID target
        // `includesEntities` — so it can name any loaded entity, not just a
        // player. `EntityArgument.findSingleEntity`'s `NO_ENTITIES_FOUND` is the
        // error when nothing carries that UUID.
        if let Some(uuid) = parse_uuid(arg) {
            return ctx
                .server
                .find_entity_by_uuid(uuid)
                .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]));
        }
        ctx.server.find_player(arg).ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))
    }
}

/// `UUID.fromString(name)` in `parseNameOrUUID` (`EntitySelectorParser
/// ): the strict 8-4-4-4-12 hyphenated form, and a parse failure is
/// NOT an error — it falls through to the player-name branch.
pub(crate) fn parse_uuid(arg: &str) -> Option<uuid::Uuid> {
    // `UUID.fromString` also accepts a shorter trailing group (`1-2-3-4-5`),
    // but every UUID Minecraft writes is the canonical 36-character form. Only
    // accept that: a 36-char all-hex-and-hyphens string cannot be a valid
    // player name either (names are [A-Za-z0-9_]{1,16}), so the two branches
    // stay disjoint.
    if arg.len() != 36 {
        return None;
    }
    uuid::Uuid::parse_str(arg).ok()
}

/// `EntityArgument.getEntities`/`getEntity` for one raw argument: the selector's matches (nearest
/// first) or a bare player name. Shared by `/tag` and `/loot`.
pub(crate) fn resolve_entity_list(ctx: &mut CommandCtx, arg: &str) -> Result<Vec<i32>, String> {
    resolve_entities(ctx, arg)
}

/// Resolve a multi entity argument to its match list, nearest
/// first (`EntityArgument` collection semantics).
pub(crate) fn resolve_entities(ctx: &mut CommandCtx, arg: &str) -> Result<Vec<i32>, String> {
    resolve_entities_at(ctx, arg, ctx.arg_index(arg))
}

/// [`resolve_entities`] with the argument's index in the line — a selector syntax error is a
/// Brigadier parse error whose context cursor sits where the argument's own parser reported it
/// (`EntitySelectorParser`'s `rollbackAndThrow` for `type=` lands on the value's start).
fn resolve_entities_at(ctx: &mut CommandCtx, arg: &str, at: usize) -> Result<Vec<i32>, String> {
    if selectors::EntitySelector::is_selector(arg) {
        let sel = selectors::EntitySelector::parse_for_command(arg).map_err(|(e, cursor)| {
            syntax_error(&ctx.line, ctx.arg_start(at) + cursor.unwrap_or(arg.len()), e)
        })?;
        let m = sel.resolve(ctx)?;
        Ok(m.into_iter().map(|e| e.id).collect())
    } else if let Some(uuid) = parse_uuid(arg) {
        // `parseNameOrUUID` sets `includesEntities` for the UUID form, so a
        // multi-entity argument resolves it to that one entity whatever its
        // type.
        ctx.server
            .find_entity_by_uuid(uuid)
            .map(|eid| vec![eid])
            .ok_or_else(|| lang_msg("argument.entity.notfound.entity", &[]))
    } else {
        ctx.server.find_player(arg).map(|p| vec![p]).ok_or_else(|| lang_msg("argument.entity.notfound.player", &[]))
    }
}

/// `EntityArgument.getEntities` (EntityArgument) for an `entities()` argument: the
/// matches, or `NO_ENTITIES_FOUND` (`argument.entity.notfound.entity`) when there are none —
/// a bare name that is not online included, which [`resolve_entities`] reports as a player.
pub(crate) fn entities_arg(ctx: &mut CommandCtx, arg: &str) -> Result<Vec<i32>, String> {
    let ids = if selectors::EntitySelector::is_selector(arg) || parse_uuid(arg).is_some() {
        resolve_entities(ctx, arg)?
    } else {
        ctx.server.find_player(arg).into_iter().collect()
    };
    if ids.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    Ok(ids)
}

/// The base a `Vec3Argument` token resolves against: local `^` coordinates start at the source's anchor point
/// (`LocalCoordinates.getPosition`, `LocalCoordinates`), world and relative ones at its position.
pub(crate) fn coord_base(ctx: &CommandCtx, base: (f64, f64, f64), first: &str) -> (f64, f64, f64) {
    if first.starts_with('^') { ctx.anchor_position() } else { base }
}

/// The three `<location:Vec3>` tokens of a `teleport` form, resolved against the source by the
/// shared [`resolve_vec3`] (`TeleportCommand.register` builds them with `Vec3Argument.vec3()`,
/// `TeleportCommand`).
pub(crate) fn teleport_coords(ctx: &CommandCtx, toks: &[String]) -> Result<(f64, f64, f64), String> {
    let toks: Vec<&str> = toks.iter().map(String::as_str).collect();
    let base = toks.first().map_or_else(|| ctx.source_position(), |t| coord_base(ctx, ctx.source_position(), t));
    resolve_vec3(&toks, base, ctx.source_rotation(), true)
}

/// `Vec3Argument.getVec3`'s three tokens read against a base position and rotation
/// (`Coordinates.getPosition`, `WorldCoordinates` / `LocalCoordinates`): a
/// `^` first token is the local frame (`LocalCoordinates.parse`, resolved against the base
/// rotation), anything else is three `WorldCoordinate`s — x and z take the center correction when
/// `center`, y never does. Every `Vec3Argument` in the tree is read through here (`/summon`,
/// `/teleport`, `/execute positioned|facing`, `/particle`, `/playsound`, `/damage … at`,
/// `/loot spawn`, `/rotate … facing`).
pub(crate) fn resolve_vec3(
    toks: &[&str],
    base: (f64, f64, f64),
    rotation: (f32, f32),
    center: bool,
) -> Result<(f64, f64, f64), String> {
    if toks.len() < 3 {
        return Err(lang_msg("argument.pos3d.incomplete", &[]));
    }
    if toks[0].starts_with('^') {
        let l = parse_local(toks)?;
        return Ok(local_position(rotation.1, rotation.0, base, l));
    }
    let x = parse_world_coord(toks[0], center)?.resolve(base.0)?;
    let y = parse_world_coord(toks[1], false)?.resolve(base.1)?;
    let z = parse_world_coord(toks[2], center)?.resolve(base.2)?;
    Ok((x, y, z))
}

/// [`resolve_vec3`] for the three tokens at `at` of the parsed line, against the source
/// position and rotation (`CommandSourceStack.getPosition`/`getRotation`).
pub(crate) fn vec3_at(ctx: &CommandCtx, at: usize, center: bool) -> Result<(f64, f64, f64), String> {
    let toks: [&str; 3] = [&ctx.parsed.args[at], &ctx.parsed.args[at + 1], &ctx.parsed.args[at + 2]];
    resolve_vec3(&toks, coord_base(ctx, ctx.source_position(), toks[0]), ctx.source_rotation(), center)
}

/// A `RotationArgument` read (`RotationArgument`): the yaw and pitch the command names, with each
/// `~` already resolved against the source's rotation, and which axes were written relative.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RotArg {
    y: f32,
    x: f32,
    y_relative: bool,
    x_relative: bool,
}

impl RotArg {
    /// A rotation with no relative axis: `Relative.rotation(false, false)`, the empty set.
    fn absolute(y: f32, x: f32) -> Self {
        RotArg { y, x, y_relative: false, x_relative: false }
    }
}

/// `RotationArgument.getRotation` (RotationArgument): `<yRot> <xRot>`, each one `WorldCoordinate`
/// with no centre correction (`WorldCoordinates.getRotation`, WorldCoordinates). A `~` token is
/// relative to the source's yaw or pitch; an absolute token is the value itself.
pub(crate) fn rotation_at(ctx: &CommandCtx, at: usize) -> Result<RotArg, String> {
    let (src_y, src_x) = ctx.source_rotation();
    let y = parse_world_coord(&ctx.parsed.args[at], false)?;
    let x = parse_world_coord(&ctx.parsed.args[at + 1], false)?;
    Ok(RotArg {
        y: y.resolve(f64::from(src_y))? as f32,
        x: x.resolve(f64::from(src_x))? as f32,
        y_relative: y.is_relative(),
        x_relative: x.is_relative(),
    })
}

/// `Mth.wrapDegrees(float)` (Mth): the angle folded into [-180, 180).
pub(crate) fn wrap_degrees(angle: f32) -> f32 {
    let mut n = angle % 360.0;
    if n >= 180.0 {
        n -= 360.0;
    }
    if n < -180.0 {
        n += 360.0;
    }
    n
}

/// The rotation a teleport leaves its victim with, as the server computes it. `TeleportCommand.performTeleport`
/// (TeleportCommand) wraps the requested yaw and pitch, passes a relative axis as `requested -
/// current`, and `PositionMoveRotation.calculateAbsolute` (PositionMoveRotation) adds the current
/// value back on that axis and clamps the pitch to ±90. So an absolute yaw of 350 lands on -10, and a relative
/// yaw can end outside [-180, 180).
pub(crate) fn teleport_rotation(current: (f32, f32), rot: RotArg) -> (f32, f32) {
    let y_in = if rot.y_relative { rot.y - current.0 } else { rot.y };
    let x_in = if rot.x_relative { rot.x - current.1 } else { rot.x };
    let y_abs = (if rot.y_relative { current.0 } else { 0.0 }) + wrap_degrees(y_in);
    let x_abs = ((if rot.x_relative { current.1 } else { 0.0 }) + wrap_degrees(x_in)).clamp(-90.0, 90.0);
    (y_abs, x_abs)
}

/// The victims of a `teleport <targets>` form. `EntityArgument.getEntities` throws `NO_ENTITIES_FOUND` for a
/// selector that matches nothing (`EntityArgument`), before the command runs: the reply is that
/// error, never a zero-count `RESPONSE_TELEPORT_*`.
pub(crate) fn teleport_targets(ctx: &mut CommandCtx, arg: &str) -> Result<Vec<i32>, String> {
    tp_selector_at(ctx, 0)?;
    let targets = resolve_entities(ctx, arg)?;
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    Ok(targets)
}

/// A `/tp` selector that does not parse is Brigadier's `command.unknown.argument` at the argument's end: `tp`
/// redirects to `teleport`, whose entity children all fail (oracle: `tp @s @e[type=minecraft:nope]<--[HERE]`).
pub(crate) fn tp_selector_at(ctx: &CommandCtx, at: usize) -> Result<(), String> {
    let arg = &ctx.parsed.args[at];
    if selectors::EntitySelector::is_selector(arg) && selectors::EntitySelector::parse(arg).is_err() {
        return Err(parse_error(ctx, ctx.arg_end(at), "command.unknown.argument", &[]));
    }
    Ok(())
}

/// `execute if predicate`'s registry miss (`argument.resource_or_id.no_such_element`): a parse error at the
/// predicate's end, at the first argument with that text (`ExecuteCommand`).
pub(crate) fn predicate_no_such(ctx: &CommandCtx, raw: &str, full: &str) -> String {
    let at = ctx.parsed.args.iter().position(|a| a.as_str() == raw).unwrap_or(0);
    parse_error(ctx, ctx.arg_end(at), "argument.resource_or_id.no_such_element", &[full, "minecraft:predicate"])
}

/// `TeleportCommand.teleportToEntity` (TeleportCommand): every victim goes to the
/// destination entity's level, position and rotation, then one `RESPONSE_TELEPORT_TO_ENTITY` reply.
pub(crate) fn teleport_to_entity(ctx: &mut CommandCtx, victims: &[i32], dest: i32) -> Result<(), String> {
    for &victim in victims {
        // The destination is read per victim (`destination.getX()` etc. inside the loop).
        let (pos, y_rot, x_rot, lvl) = entity_transform(ctx, dest)?;
        teleport_victim(ctx, victim, lvl, pos.0, pos.1, pos.2, Some(RotArg::absolute(y_rot, x_rot)))?;
    }
    teleport_entity_feedback(ctx, victims, dest);
    Ok(())
}

/// `RESPONSE_TELEPORT_TO_ENTITY` (TeleportCommand), `sendFeedback(source, true, ...)` over the
/// tracked victims (`TeleportCommand`). No `onZero`, so an empty set reads `multiple 0`.
fn teleport_entity_feedback(ctx: &mut CommandCtx, tracked: &[i32], dest: i32) {
    ctx.result = Some((true, tracked.len() as i32));
    let mut response = response::ResponseTracker::new();
    for &eid in tracked {
        response.track(eid, 1);
    }
    let server = &*ctx.server;
    let dest_name = entity_display_name(server, dest);
    let message = response.dispatch(
        response::ElementType::NonZero,
        |&eid, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.teleport.success.entity.single",
                vec![entity_display_name(server, eid), dest_name.clone()],
            )
        },
        |count, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.teleport.success.entity.multiple",
                vec![mc_protocol::text::Text::literal(count.to_string()), dest_name.clone()],
            )
        },
    );
    player_cmds::send_success(ctx, message);
}

/// `RESPONSE_TELEPORT_TO_POS` (TeleportCommand), `sendFeedback(source, true, ...)` over the
/// tracked victims (`teleportToPos`, `TeleportCommand`). `pos` is the source-resolved destination.
pub(crate) fn teleport_pos_feedback(ctx: &mut CommandCtx, tracked: &[i32], pos: (f64, f64, f64)) {
    ctx.result = Some((true, tracked.len() as i32));
    let mut response = response::ResponseTracker::new();
    for &eid in tracked {
        response.track(eid, 1);
    }
    let (x, y, z) = (format_double(pos.0), format_double(pos.1), format_double(pos.2));
    let server = &*ctx.server;
    let message = response.dispatch(
        response::ElementType::NonZero,
        |&eid, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.teleport.success.location.single",
                vec![
                    entity_display_name(server, eid),
                    mc_protocol::text::Text::literal(x.clone()),
                    mc_protocol::text::Text::literal(y.clone()),
                    mc_protocol::text::Text::literal(z.clone()),
                ],
            )
        },
        |count, _| {
            mc_protocol::text::Text::translatable_with(
                "commands.teleport.success.location.multiple",
                vec![
                    mc_protocol::text::Text::literal(count.to_string()),
                    mc_protocol::text::Text::literal(x.clone()),
                    mc_protocol::text::Text::literal(y.clone()),
                    mc_protocol::text::Text::literal(z.clone()),
                ],
            )
        },
    );
    player_cmds::send_success(ctx, message);
}

/// Read a (player or mob) entity's transform:
/// (`Entity.position()` — the feet —, y_rot, x_rot, level). The store keeps a non-player's physics centre, so its
/// feet are `feet_pos()` (`TeleportCommand.teleportToEntity` moves the victims to the destination's feet).
pub(crate) fn entity_transform(ctx: &mut CommandCtx, eid: i32) -> Result<((f64, f64, f64), f32, f32, beichen_state::level::LevelId), String> {
    if let Some(p) = ctx.server.players().players.get(&eid) {
        let lvl = ctx.server.player_level(eid);
        Ok(((p.pos.x, p.pos.y, p.pos.z), p.y_rot, p.x_rot, lvl))
    } else if let Some(e) = ctx.server.entity_of(eid) {
        let feet = e.feet_pos();
        Ok(((feet.x, feet.y, feet.z), e.y_rot, e.x_rot, ctx.server.entity_level(eid)))
    } else {
        Err("entity not found".to_string())
    }
}

/// `TeleportCommand.performTeleport` (TeleportCommand) for one victim. The destination was resolved
/// against the SOURCE (`Coordinates.getPosition(source)`, TeleportCommand) and is sent absolute.
/// The rotation is [`teleport_rotation`] against the victim's current rotation, which is what vanilla's
/// `calculateAbsolute` computes; the position's relative add-back (`x - victim.getX()` then `+ victim.getX()`)
/// is not repeated, so an absolute position may differ from vanilla's by one ulp.
pub(crate) fn teleport_victim(
    ctx: &mut CommandCtx,
    victim: i32,
    lvl: beichen_state::level::LevelId,
    x: f64,
    y: f64,
    z: f64,
    rot: Option<RotArg>,
) -> Result<(), String> {
    // `Level.isInSpawnableBounds(BlockPos.containing(x, y, z))`
    // (TeleportCommand).
    if !is_in_spawnable_bounds(x, y, z) {
        return Err(lang_msg("commands.teleport.invalidPosition", &[]));
    }
    if ctx.server.players().players.contains_key(&victim) {
        let current = ctx.server.players().players.get(&victim).map(|p| (p.y_rot, p.x_rot)).unwrap_or((0.0, 0.0));
        // `TeleportCommand.getRelatives` rotation half (TeleportCommand): with no rotation
        // argument the set is `Relative.ROTATION` and the rotation passed is 0, 0 (a delta: yaw and pitch
        // stay client-side, so the teleport must not fight the client's own rotation), X_ROT|Y_ROT = 24.
        // An explicit rotation is sent absolute, flags 0.
        let (y_rot, x_rot, relatives) = match rot {
            Some(r) => {
                let (y_rot, x_rot) = teleport_rotation(current, r);
                (y_rot, x_rot, 0)
            }
            None => (
                0.0,
                0.0,
                mc_protocol::packets::play_clientbound_world::Relatives::Y_ROT
                    | mc_protocol::packets::play_clientbound_world::Relatives::X_ROT,
            ),
        };
        ctx.server.teleport_player_with(victim, lvl, mc_data::math::Vec3 { x, y, z }, y_rot, x_rot, relatives);
    } else {
        let current = entity_transform(ctx, victim).map(|(_, y_rot, x_rot, _)| (y_rot, x_rot))?;
        teleport_mob(ctx, victim, lvl, x, y, z, rot.map(|r| teleport_rotation(current, r)))?;
    }
    Ok(())
}

/// `Level.isInSpawnableBounds` on `BlockPos.containing(x, y, z)`:
/// y in [-20,000,000, 20,000,000) and x/z in [-30,000,000,
/// 30,000,000) (Level).
pub(crate) fn is_in_spawnable_bounds(x: f64, y: f64, z: f64) -> bool {
    let (bx, by, bz) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    !(by < -20_000_000 || by >= 20_000_000)
        && bx >= -30_000_000
        && bz >= -30_000_000
        && bx < 30_000_000
        && bz < 30_000_000
}

/// Teleport a non-player entity (mob) — updates the entity
/// transform and marks the tracker for a forced position sync
/// (`TrackedEntity.teleport_delay = 401` forces
/// `EntityPositionSync`, the same pattern as
/// `gameplay/health.rs` damage teleports).
pub(crate) fn teleport_mob(ctx: &mut CommandCtx, eid: i32, lvl: beichen_state::level::LevelId, x: f64, y: f64, z: f64, rot: Option<(f32, f32)>) -> Result<(), String> {
    // A destination outside the world bounds is clamped like the player teleport (`/spreadplayers` with a centre beyond `f32`
    // range places mobs at infinity: vanilla stores it, and `Entity.load` clamps it to ±3.0000512E7 on the next load,
    // `Entity`, so it is clamped here once instead of saving infinity); a NaN one is refused.
    let current = ctx.server.entity_of(eid).map_or((0.0, 0.0), |e| (e.y_rot, e.x_rot));
    // `Entity.setYRot` / `setXRot` discard a non-finite rotation and clamp the pitch (`Entity`).
    let Some((at, rot)) = ctx.server.mob_teleport_target(current, mc_data::math::Vec3 { x, y, z }, rot) else {
        return Err(lang_msg("commands.teleport.invalidPosition", &[]));
    };
    let (x, y, z) = (at.x, at.y, at.z);
    // `AbstractVillager.teleport` → `stopTrading` (`AbstractVillager`): a trader teleported in the same level ends its trade.
    ctx.server.merchant_stop_trading(eid);
    // `Entity.teleport` (`Entity`): `if (!transition.asPassenger()) this.stopRiding()` — a
    // `/tp`'d passenger leaves its vehicle before the destination is written.
    ctx.server.passengers_detach(eid);
    // Same-level teleport: update the store entry, then send the 26.3 teleport transition
    // (`Entity.sendTeleportTransitionToPlayers`, `Entity`) and force a position
    // sync. Cross-level mobs move the store entry with the entity (the store is per-level;
    // `entity_of` resolves through `entity_level`).
    // `TeleportCommand.getRelatives` (`TeleportCommand`): an explicit rotation is
    // absolute; without one the rotation is relative (`Relative.ROTATION`).
    let relatives = match rot {
        Some(_) => 0,
        None => mc_protocol::packets::play_clientbound_world::Relatives::Y_ROT | mc_protocol::packets::play_clientbound_world::Relatives::X_ROT,
    };
    let now = ctx.server.entity_level(eid);
    if now == lvl {
        let e = ctx.server.entity_of_mut(eid).ok_or("entity not found".to_string())?;
        // The store keeps the physics centre; the command gives the feet (`Entity.position()`).
        let half_y = e.pos.y - e.feet_pos().y;
        e.pos = mc_data::math::Vec3 { x, y: y + half_y, z };
        if let Some((y_rot, x_rot)) = rot {
            e.y_rot = y_rot;
            e.x_rot = x_rot;
            if let beichen_player::entity::store::EntData::Mob(mob) = &mut e.data {
                mob.ai.state.y_head_rot = y_rot;
            }
        }
        ctx.server.send_teleport_transition_to_players(
            eid,
            mc_data::math::Vec3 { x, y, z },
            rot.unwrap_or((0.0, 0.0)),
            relatives,
        );
    } else {
        // `Entity.teleport(TeleportTransition)` → `teleportCrossDimension` (`Entity`):
        // the entity is removed from its level and re-created in the other one under a fresh eid, with
        // its UUID kept (`Entity.restoreFrom`). The portal path queues the same move
        // (`CrossLevelOp::MoveEntity`, flushed after GAME_HOOK), so `/tp` uses that queue too. The
        // transition is `Vec3.ZERO` motion with `stopRiding` (`TeleportCommand` → `teleportTo`,
        // `Entity`); `move_entity_across` converts the feet position to the store's centre.
        let (old_pos, old_yaw, old_pitch) = ctx
            .server
            .entity_of(eid)
            .map(|e| (e.feet_pos(), e.y_rot, e.x_rot))
            .unwrap_or_default();
        let (yaw, pitch) = rot.unwrap_or((old_yaw, old_pitch));
        // `List<Entity> oldPassengers = this.getPassengers(); this.ejectPassengers();`
        // (`Entity`), then each rider takes `calculatePassengerTransition`
        // (`Entity`): it keeps its offset from the vehicle and, with the absolute
        // rotation an explicit `/tp ... <rot>` carries, its yaw/pitch difference to the vehicle. The
        // `CROSS_LEVEL` drain moves them and re-seats the survivors on the new entity
        // (`startRiding(newEntity, true, false)`, `Entity`).
        let rider_ids: Vec<i32> = ctx.server.entity_of(eid).map(|e| e.passengers.clone()).unwrap_or_default();
        let mut riders = Vec::with_capacity(rider_ids.len());
        for rider in rider_ids {
            ctx.server.passengers_detach(rider);
            let (rpos, ry, rx) = if let Some(p) = ctx.server.players().players.get(&rider) {
                (p.pos, p.y_rot, p.x_rot)
            } else if let Some(e) = ctx.server.entity_of(rider) {
                (e.feet_pos(), e.y_rot, e.x_rot)
            } else {
                continue;
            };
            riders.push(beichen_state::level::CrossLevelRider {
                eid: rider,
                pos: mc_data::math::Vec3 { x: x + (rpos.x - old_pos.x), y: y + (rpos.y - old_pos.y), z: z + (rpos.z - old_pos.z) },
                yaw: if rot.is_some() { yaw + (ry - old_yaw) } else { ry },
                pitch: if rot.is_some() { pitch + (rx - old_pitch) } else { rx },
            });
        }
        ctx.server.effects_mut().cross_level.push(beichen_state::level::CrossLevelOp::MoveEntity {
            eid,
            from: now,
            to: lvl,
            pos: mc_data::math::Vec3 { x, y, z },
            vel: mc_data::math::Vec3::default(),
            rot: Some((yaw, pitch)),
            stop_riding: true,
            riders,
            ticket: None,
            place_ticket: false,
        });
    }
    finish_mob_teleport(ctx, eid)
}

/// Force the tracker to emit an exact position sync for `eid`
/// on the next `entity_sync_tick` (the respawn reset pattern
/// at health.rs:1670-1686).
pub(crate) fn finish_mob_teleport(ctx: &mut CommandCtx, eid: i32) -> Result<(), String> {
    // Snapshot the entity transform first (the tracker
    // borrow and the entity-store borrow cannot overlap).
    let pos = ctx
        .server
        .entity_of(eid)
        .map(|e| mc_data::math::Vec3 { x: e.pos.x, y: e.pos.y, z: e.pos.z })
        .unwrap_or_default();
    if let Some(tr) = ctx.server.players_mut().tracker.tracked.get_mut(&eid) {
        tr.codec.set_base(pos);
        tr.last_sent_y_rot = 0;
        tr.last_sent_x_rot = 0;
        tr.last_sent_y_head_rot = 0;
        tr.last_sent_movement = mc_data::math::Vec3::default();
        tr.teleport_delay = 401;
        tr.needs_sync = true;
    }
    Ok(())
}

/// `Entity.lookAt` (Entity) — rotate `victim`
/// to face `target` entity's anchor point (`LookAt.LookAtEntity`).
pub(crate) fn look_at_entity(ctx: &mut CommandCtx, victim: i32, target: i32, anchor: &str) -> Result<(), String> {
    let (tpos, _y_rot, _x_rot) = entity_anchor_point(ctx, target, anchor)?;
    look_at(ctx, victim, tpos.0, tpos.1, tpos.2)
}

/// `Entity.lookAt` for a world position (`LookAt.LookAtPosition`).
pub(crate) fn look_at_pos(ctx: &mut CommandCtx, victim: i32, x: f64, y: f64, z: f64) -> Result<(), String> {
    look_at(ctx, victim, x, y, z)
}

/// `Entity.lookAt(anchor, position)` (Entity):
/// `from = anchor.apply(this)`; xd = px - from.x, yd = py - from.y, zd = pz - from.z;
/// sd = sqrt(xd² + zd²);
/// xRot = wrapDegrees(-(atan2(yd, sd) * 57.2957763671875));
/// yRot = wrapDegrees(atan2(zd, xd) * 57.2957763671875 - 90).
///
/// The look-from point is the **source stack's** anchor applied to the victim
/// (`EntityAnchorArgument.Anchor.apply`: `FEET` is `position()`), not the victim's
/// eyes — `CommandSourceStack.getAnchor()` defaults to `FEET` (CommandSourceStack),
/// and only `/execute anchored eyes` changes it.
fn look_at(ctx: &mut CommandCtx, victim: i32, tx: f64, ty: f64, tz: f64) -> Result<(), String> {
    let (vpos, eye) = victim_eye(ctx, victim)?;
    // `Vec3 from = anchor.apply(this)` — the source's anchor, default feet.
    let anchor = ctx
        .parsed
        .exec
        .as_ref()
        .and_then(|e| e.anchor.as_deref())
        .unwrap_or("feet");
    let from_y = if anchor.eq_ignore_ascii_case("eyes") { eye } else { vpos.1 };
    let xd = tx - vpos.0;
    let yd = ty - from_y;
    let zd = tz - vpos.2;
    let sd = (xd * xd + zd * zd).sqrt();
    let x_rot = wrap_deg_f(-(mc_rules::mth::atan2(yd, sd) * 57.2957763671875));
    let y_rot = wrap_deg_f(mc_rules::mth::atan2(zd, xd) * 57.2957763671875 - 90.0);
    if let Some(p) = ctx.server.players_mut().players.get_mut(&victim) {
        p.x_rot = x_rot;
        p.y_rot = y_rot;
    } else if let Some(e) = ctx.server.entity_of_mut(victim) {
        e.x_rot = x_rot;
        e.y_rot = y_rot;
        // `this.setYHeadRot(this.getYRot())` (Entity): only living entities carry a
        // head rotation; the AI state is where the port keeps `yHeadRot`.
        if let beichen_player::entity::store::EntData::Mob(m) = &mut e.data {
            m.ai.state.y_head_rot = y_rot;
        }
    }
    Ok(())
}

/// The victim's **feet** position (`Entity.position()`) and eye point (`Entity.lookAt`'s `anchor.apply(this)`
/// reads `position()` plus `getEyeHeight()` for `EYES`, `EntityAnchorArgument`).
fn victim_eye(ctx: &mut CommandCtx, victim: i32) -> Result<((f64, f64, f64), f64), String> {
    let (pos, _, _, _) = entity_transform(ctx, victim)?;
    let eye = entity_eye_height(ctx.server, victim).unwrap_or(0.0);
    Ok((pos, pos.1 + eye))
}

/// The target entity's anchor point — feet or eyes
/// (`EntityAnchorArgument.Anchor`, `EntityAnchorArgument`).
pub(crate) fn entity_anchor_point(ctx: &mut CommandCtx, eid: i32, anchor: &str) -> Result<((f64, f64, f64), f32, f32), String> {
    let (pos, y_rot, x_rot, _) = entity_transform(ctx, eid)?;
    let y = if anchor.eq_ignore_ascii_case("eyes") {
        pos.1 + entity_eye_height(ctx.server, eid).unwrap_or(0.0)
    } else {
        pos.1
    };
    Ok(((pos.0, y, pos.2), y_rot, x_rot))
}

/// `Mth.wrapDegrees` for the lookAt port (`Mth`).
pub(crate) fn wrap_deg_f(d: f64) -> f32 {
    wrap_degrees(d as f32)
}
