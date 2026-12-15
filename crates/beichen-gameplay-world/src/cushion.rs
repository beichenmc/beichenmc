//! `Cushion` (`world/entity/decoration/Cushion`, a `BlockAttachedEntity`):
//! the 26.3 dye-coloured block-attached seat, entity half. Ports the 100-tick
//! survival/fluid/fire check (`BlockAttachedEntity.tick`,
//! `Cushion.tickAtCheckInterval`, `destroyIfInFire`),
//! the break paths (`Cushion.hurtServer`, `BlockAttachedEntity.hurtServer`
//! `kill`, `dropItem`), lightning (`thunderHit`
//! ), the push break (`BlockAttachedEntity.push`), sitting
//! (`interact`, `removePassenger`) and the pick result
//! (`getPickResult`) and the placement half, `CushionItem.useOn`
//! (`CushionItem`).

use crate::host::WorldOps as _;
use beichen_player::entity::store::{EntData, PhysicsWorld};
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::{gamerules, LevelAccess as _};
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::{AabbExt as _, Face};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::metadata::{ParticleData, ParticleOptions};
use mc_protocol::BlockHitResult;

use crate::hanging::{cells_of, creative_player, mob_griefing_denies, named_item_stack};
use beichen_state::entity_util::{dye_name, InteractionResult};
use crate::passengers;
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;

/// `Cushion.LIGHTNING_DROP_INVULNERABLE_TICKS` (`Cushion`).
const LIGHTNING_DROP_INVULNERABLE_TICKS: i32 = 20;
/// `BlockAttachedEntity.CHECK_INTERVAL` (`BlockAttachedEntity`).
const CHECK_INTERVAL: i32 = 100;
/// `AABB.nextDeflated()` shrink (`AABB`: `deflate(1.0E-7)`).
const DEFLATE: f64 = 1.0E-7;

/// `EntityTypes.CUSHION.sized(1.0F, 0.25F)` (`EntityTypes`).
const WIDTH: f64 = 1.0;
const HEIGHT: f64 = 0.25;

/// The fields the cushion's paths read, copied so the entity can be
/// mutated afterwards.
struct Cushion {
    level: LevelId,
    /// `Entity.position()` — the feet point (the box's bottom centre).
    feet: Vec3,
    color: u8,
    custom_name: Option<mc_protocol::Text>,
}

/// `Entity.makeBoundingBox()` at `feet` (`EntityDimensions`):
/// the box `Cushion.recalculateBoundingBox` (`Cushion`) sets.
fn box_at_feet(feet: Vec3) -> Aabb {
    let half = WIDTH / 2.0;
    Aabb::new(feet.x - half, feet.y, feet.z - half, feet.x + half, feet.y + HEIGHT, feet.z + half)
}

/// `AABB.deflate(amount)` on all six faces.
fn deflated(b: &Aabb, amount: f64) -> Aabb {
    Aabb::new(
        b.min_x + amount,
        b.min_y + amount,
        b.min_z + amount,
        b.max_x - amount,
        b.max_y - amount,
        b.max_z - amount,
    )
}

/// `BlockPos.containing(position())` — the cell the feet point sits in.
fn cell_of(feet: Vec3) -> BlockPos {
    BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32)
}

fn cushion_of(server: &beichen_state::ServerState, eid: i32) -> Option<Cushion> {
    let e = server.entity_of(eid)?;
    match &e.data {
        EntData::Cushion { color, .. } => Some(Cushion {
            level: e.level,
            feet: e.feet_pos(),
            color: *color,
            custom_name: e.custom_name.as_deref().cloned(),
        }),
        _ => None,
    }
}

/// A cushion that is still in the world (`!Entity.isRemoved()`).
fn is_live(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.entity_of(eid).is_some_and(|e| !e.removed && matches!(e.data, EntData::Cushion { .. }))
}

fn is_lightning(server: &beichen_state::ServerState, eid: i32) -> bool {
    matches!(server.entity_of(eid).map(|e| &e.data), Some(EntData::Lightning { .. }))
}

fn game_event(server: &mut beichen_state::ServerState, level: LevelId, event: GameEvent, pos: Vec3, source: Option<i32>) {
    server.level_ctx(level).game_event(event, pos, GameEventCtx::of_source(source));
}

/// `Entity.setRemoved` for a cushion: the entity is flagged removed first
/// (so `removePassenger` plays no `CUSHION_GET_UP`, `Cushion`), then
/// its riders are ejected.
fn remove(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
    passengers::eject_passengers(server, eid);
}

/// `BlockAttachedEntity.kill(level, attributedTo)` (`BlockAttachedEntity`):
/// remove with `KILLED`, then `ENTITY_DIE` from `attributedTo`, or from the cushion.
fn kill(server: &mut beichen_state::ServerState, eid: i32, attributed_to: Option<i32>) {
    let Some(c) = cushion_of(server, eid) else { return };
    remove(server, eid);
    game_event(server, c.level, GameEvent::ENTITY_DIE, c.feet, Some(attributed_to.unwrap_or(eid)));
}

/// `Cushion.dropItem(level, causedBy)` (`Cushion`): the break sound
/// and the wool particles play unconditionally; under `entity_drops` the
/// coloured cushion item (with the custom name) spawns unless the causer is a
/// creative player. A lightning-bolt cause makes the drop invulnerable for 20
/// ticks.
fn drop_item(server: &mut beichen_state::ServerState, eid: i32, caused_by: Option<i32>) {
    let Some(c) = cushion_of(server, eid) else { return };
    crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.cushion.break", c.feet, SoundSource::Neutral, 1.0, 1.0);
    show_breaking_particles(server, &c);
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::ENTITY_DROPS) {
        return;
    }
    if creative_player(server, caused_by) {
        return;
    }
    let stack = named_item_stack(&cushion_item_name(c.color), c.custom_name.as_ref());
    // `Cushion.dropItem` → `spawnAtLocation(level, getCushionItemStackWithData())` (`Cushion`):
    // the feet, the constructor's velocity, default pickup delay.
    let dropped = crate::entities::spawn_item_ctor(server, c.level, c.feet, 10, stack);
    if let Some(item) = dropped {
        if caused_by.is_some_and(|id| is_lightning(server, id)) {
            if let Some(e) = server.entity_of_mut(item) {
                e.invulnerable_time = LIGHTNING_DROP_INVULNERABLE_TICKS;
            }
        }
    }
}

/// `Cushion.getCushionItemStackWithData`'s item name: `Items.CUSHION.pick(color)`
/// (`Items`, the 16 `<color>_cushion` items).
fn cushion_item_name(color: u8) -> String {
    format!("minecraft:{}_cushion", dye_name(color))
}

/// `Cushion.showBreakingParticles` (`Cushion`): ten wool
/// particles at `getY(2/3)`, spread `width/4`, `height/4`, speed 0.05.
fn show_breaking_particles(server: &beichen_state::ServerState, c: &Cushion) {
    let wool = mc_data::block::Block::from_name(&format!("minecraft:{}_wool", dye_name(c.color)))
        .expect("every DyeColor has a wool block (Blocks WOOL)");
    let particle = ParticleOptions::named(
        "minecraft:block",
        ParticleData::BlockState(wool.default_state().0 as i32),
    );
    let pos = Vec3::new(c.feet.x, c.feet.y + HEIGHT * 0.6666666666666666, c.feet.z);
    crate::entities::send_particles_at(
        server,
        c.level,
        pos,
        particle,
        10,
        Vec3::new(WIDTH / 4.0, HEIGHT / 4.0, WIDTH / 4.0),
        0.05,
        false,
        None,
    );
}

/// `Cushion.hurtServer` (`Cushion`) → `BlockAttachedEntity.hurtServer`
/// (`BlockAttachedEntity`). `attacker` is `source.getEntity()`:
/// `None` for fire, lava and an unattributed explosion. Returns `true` when
/// the hit was taken.
pub fn hurt(server: &mut beichen_state::ServerState, eid: i32, attacker: Option<i32>, bypasses_invulnerability: bool) -> bool {
    let Some(_) = cushion_of(server, eid) else { return false };
    // `Cushion.isBreakingDeniedFor`: a player who may not build
    // breaks nothing (`PlayerAbilities.mayBuild`).
    if let Some(player) = attacker.filter(|id| server.players().players.contains_key(id)) {
        if !crate::blocks::may_build(server, player) {
            return false;
        }
    }
    // `isBreakingDeniedAtPosFor`: `Level.mayInteract` is always true
    // (`Level`), so it never denies.
    // `BlockAttachedEntity.hurtServer` → `isInvulnerableToBase` (`Entity`):
    // removed, or invulnerable to anything but a creative player's hit.
    let Some(e) = server.entity_of(eid) else { return false };
    if e.removed {
        return false;
    }
    if e.is_invulnerable() && !bypasses_invulnerability && !attacker.is_some_and(|id| creative_player(server, Some(id))) {
        return false;
    }
    // `if (!mobGriefing && source.getEntity() instanceof Mob) return false`.
    if mob_griefing_denies(server, attacker) {
        return false;
    }
    kill(server, eid, attacker);
    // `markHurt()` only flags the velocity sync of the dead entity.
    drop_item(server, eid, attacker);
    true
}

/// `Cushion.thunderHit` (`Cushion`): a live cushion struck by the
/// bolt is killed (attributed to the bolt) and dropped with the bolt as cause.
pub fn thunder_hit(server: &mut beichen_state::ServerState, eid: i32, bolt: i32) {
    if !is_live(server, eid) {
        return;
    }
    kill(server, eid, Some(bolt));
    drop_item(server, eid, Some(bolt));
}

/// `BlockAttachedEntity.push` (`BlockAttachedEntity`): a live
/// cushion that takes a non-zero impulse is killed and dropped with no cause.
pub fn push(server: &mut beichen_state::ServerState, eid: i32, impulse: Vec3) {
    if !is_live(server, eid) {
        return;
    }
    if impulse.x * impulse.x + impulse.y * impulse.y + impulse.z * impulse.z <= 0.0 {
        return;
    }
    kill(server, eid, None);
    drop_item(server, eid, None);
}

/// `Cushion.interact` (`Cushion`): a sneaking player or an
/// occupied cushion PASSes; a player that may mount sits (`startRiding`, the
/// `CUSHION_SIT` sound, SUCCESS_SERVER); anyone else CONSUMEs.
pub fn interact(server: &mut beichen_state::ServerState, player_id: i32, eid: i32) -> InteractionResult {
    let Some(c) = cushion_of(server, eid) else { return InteractionResult::Pass };
    let sneaking = server.players().players.get(&player_id).is_some_and(|p| p.input_shift);
    let occupied = server.entity_of(eid).is_some_and(|e| !e.passengers.is_empty());
    if sneaking || occupied {
        return InteractionResult::Pass;
    }
    if passengers::mount(server, player_id, eid) {
        crate::entities::broadcast_sound(server, server.entity_level(eid), "minecraft:entity.cushion.sit", c.feet, SoundSource::Neutral, 1.0, 1.0);
        return InteractionResult::SuccessServer;
    }
    InteractionResult::Consume
}

/// `Cushion.removePassenger` (`Cushion`): a rider leaving a live
/// cushion plays `CUSHION_GET_UP`.
pub fn passenger_removed(server: &mut beichen_state::ServerState, vehicle: i32) {
    if !is_live(server, vehicle) {
        return;
    }
    if let Some(c) = cushion_of(server, vehicle) {
        crate::entities::broadcast_sound(server, server.entity_level(vehicle), "minecraft:entity.cushion.get_up", c.feet, SoundSource::Neutral, 1.0, 1.0);
    }
}

/// `Cushion.getPickResult` (`Cushion`): `Items.CUSHION.pick(color)`.
pub fn pick_item(server: &beichen_state::ServerState, eid: i32) -> Option<mc_data::item::Item> {
    let c = cushion_of(server, eid)?;
    mc_data::item::Item::from_name(&cushion_item_name(c.color))
}

/// `BlockAttachedEntity.tick` (`BlockAttachedEntity`) for a cushion:
/// every 101st call runs `tickAtCheckInterval`, then a failed `survives()`
/// discards the cushion (no kill, so no `ENTITY_DIE`) and drops it with no cause.
pub fn tick_cushion(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, interval)) = server.entity_of(eid).map(|e| (e.level, e.check_interval)) else {
        return;
    };
    // `ticksSinceLastCheck++ >= 100`.
    if interval != CHECK_INTERVAL {
        if let Some(e) = server.entity_of_mut(eid) {
            e.check_interval = interval + 1;
        }
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.check_interval = 0;
    }
    tick_at_check_interval(server, eid);
    if !is_live(server, eid) {
        return;
    }
    let Some(c) = cushion_of(server, eid) else { return };
    if would_survive_at(server, level, &box_at_feet(c.feet)) {
        return;
    }
    // `discard()` (`BlockAttachedEntity`), then `dropItem(level, null)`.
    remove(server, eid);
    drop_item(server, eid, None);
}

/// `Cushion.tickAtCheckInterval` (`Cushion`): the fluid at the cushion's feet cell runs
/// `fluidState.entityInside` when the box touches it, then `applyAndClear`. Lava runs
/// `LavaFluid.entityInside` (`LAVA_IGNITE` → `lavaIgnite`, then `lavaHurt`, `LavaFluid`).
/// Water runs `WaterFluid.entityInside` = `EXTINGUISH` (`WaterFluid`), which is
/// `Entity.clearFire`: `lavaIgnite` sets 300 ticks of fire on the cushion, so water puts it out. Then
/// `destroyIfInFire`.
fn tick_at_check_interval(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(c) = cushion_of(server, eid) else { return };
    let cell = cell_of(c.feet);
    let (touches_lava, touches_water) = {
        let world = &server.level(c.level).world;
        let getter = PhysicsWorld { world };
        let state = world.block_state(cell);
        let touching = mc_physics::traverse::collided_with_fluid(&getter, cell, c.feet, c.feet, box_at_feet(c.feet));
        (
            state.block().name() == "minecraft:lava" && touching,
            beichen_world::fluid::FluidKind::of(state).is_some_and(|k| k.is_water()) && touching,
        )
    };
    if touches_lava {
        // `Entity.lavaIgnite` (`Entity`): 15 seconds of fire.
        if let Some(e) = server.entity_of_mut(eid) {
            if e.remaining_fire_ticks < 300 {
                e.remaining_fire_ticks = 300;
            }
        }
        // `Entity.lavaHurt` (`Entity`): 4 lava damage, no attacker.
        hurt(server, eid, None, false);
    }
    if touches_water {
        // `InsideBlockEffectType.EXTINGUISH` (`InsideBlockEffectType`) = `Entity.clearFire`.
        if let Some(e) = server.entity_of_mut(eid) {
            e.remaining_fire_ticks = 0;
        }
    }
    destroy_if_in_fire(server, eid);
}

/// `Cushion.destroyIfInFire` (`Cushion`): the first fire cell in
/// the deflated box hurts the cushion with `inFire` (no attacker).
pub fn destroy_if_in_fire(server: &mut beichen_state::ServerState, eid: i32) {
    if !is_live(server, eid) {
        return;
    }
    let Some(c) = cushion_of(server, eid) else { return };
    let inner = deflated(&box_at_feet(c.feet), DEFLATE);
    let on_fire = {
        let world = &server.level(c.level).world;
        cells_of(&inner).into_iter().any(|cell| world.block_state(cell).is_in_tag("minecraft:fire"))
    };
    if on_fire {
        hurt(server, eid, None, false);
    }
}

/// `Cushion.survives` → `wouldSurviveAt(level, getBoundingBox())`
/// (`Cushion`).
fn would_survive_at(server: &beichen_state::ServerState, level: LevelId, b: &Aabb) -> bool {
    has_anchor_below(server, level, b) && !is_covered_by_suffocating_blocks(server, level, b)
}

/// `Cushion.hasAnchorBelow` (`Cushion`): an outline shape of a
/// block in the thin strip under the box (`getShape`, the anchor search
/// expanded 1/8 down) that reaches into the anchor strip.
fn has_anchor_below(server: &beichen_state::ServerState, level: LevelId, b: &Aabb) -> bool {
    let world = &server.level(level).world;
    let anchor = Aabb::new(
        b.min_x,
        b.min_y - 0.015625,
        b.min_z,
        b.max_x.next_down(),
        b.min_y,
        b.max_z.next_down(),
    );
    let search = Aabb::new(anchor.min_x, anchor.min_y - 0.125, anchor.min_z, anchor.max_x, anchor.max_y, anchor.max_z);
    cells_of(&search).into_iter().any(|cell| {
        let parts = world.block_state(cell).outline_shape();
        let Some(bounds) = union_bounds(parts) else { return false };
        bounds.moved(cell.x as f64, cell.y as f64, cell.z as f64).intersects(&anchor)
    })
}

/// `VoxelShape.bounds()` — the union box of a shape's parts; `None` when empty.
fn union_bounds(parts: &[Aabb]) -> Option<Aabb> {
    let first = parts.first()?;
    let mut acc = *first;
    for p in &parts[1..] {
        acc.min_x = acc.min_x.min(p.min_x);
        acc.min_y = acc.min_y.min(p.min_y);
        acc.min_z = acc.min_z.min(p.min_z);
        acc.max_x = acc.max_x.max(p.max_x);
        acc.max_y = acc.max_y.max(p.max_y);
        acc.max_z = acc.max_z.max(p.max_z);
    }
    Some(acc)
}

/// `Cushion.isCoveredBySuffocatingBlocks` (`Cushion`): every cell of the deflated box is a
/// block that suffocates at its position (`is_suffocating_at`).
fn is_covered_by_suffocating_blocks(server: &beichen_state::ServerState, level: LevelId, b: &Aabb) -> bool {
    cells_of(&deflated(b, DEFLATE)).into_iter().all(|cell| is_suffocating_at(server, level, cell))
}

/// `BlockState.isSuffocating(level, pos)` (`BlockBehaviour`). Two suffocation predicates read the
/// level or the position: a shulker box suffocates unless its block entity is open (`NOT_CLOSED_SHULKER`,
/// `Blocks`, `ShulkerBoxBlockEntity.isClosed`), and a piston suffocates unless it is
/// extended (`NOT_EXTENDED_PISTON`, `Blocks`). Every other block answers from its static flag.
fn is_suffocating_at(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let world = &server.level(level).world;
    let state = world.block_state(pos);
    let name = state.block().name();
    if beichen_world::shulker::is_shulker_box(name) {
        return world
            .shulker_box(pos)
            .is_none_or(|s| s.animation_status == beichen_world::shulker::AnimationStatus::Closed);
    }
    if matches!(name, "minecraft:piston" | "minecraft:sticky_piston") {
        return state.property("extended") != Some("true");
    }
    state.physics().is_suffocating
}

// ---------------------------------------------------------------------------
// CushionItem (`CushionItem`)
// ---------------------------------------------------------------------------

/// `Direction.UP` 3D data value (`Direction`: down 0, up 1).
const UP: u8 = 1;

/// The dye colour of a `minecraft:<colour>_cushion` item (`Items.CUSHION`,
/// `Items`); `None` for any other item.
pub fn cushion_item_color(name: &str) -> Option<u8> {
    let short = name.strip_prefix("minecraft:")?.strip_suffix("_cushion")?;
    (0..16u8).find(|id| dye_name(*id) == short)
}

/// `CushionItem.useOn` (`CushionItem`). FAIL for a side face, an
/// unplaceable box or an occupied one. Otherwise the cushion spawns at the
/// click's Y in the placed cell, yawed to the player's cardinal direction,
/// destroys itself in fire, plays `CUSHION_PLACE`, posts `ENTITY_PLACE` and
/// consumes one.
pub fn cushion_use_on(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hand: u8,
    hit: BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let Some(color) = cushion_item_color(stack.item.name()) else {
        return InteractionResult::Pass;
    };
    let hit = recalculate_context_for_special_collision_shapes(server, player_id, hit);
    let level = server.player_level(player_id);
    // `clickedFace != Direction.UP` → FAIL (`CushionItem`).
    if hit.direction != UP {
        return InteractionResult::Fail;
    }
    // `BlockPlaceContext(UseOnContext)` (`BlockPlaceContext`): the clicked cell when `canBeReplaced`
    // holds for the cushion item in that context, else the cell beside the clicked face. `secondary_use` is
    // `isSecondaryUseActive()`, the sneak flag. The cell is `place::resolve_place_pos`'s.
    let sneak = server.players().players.get(&player_id).map(|p| p.input_shift).unwrap_or(false);
    let (block_pos, _) = beichen_world::blocks::place::resolve_place_pos(
        &mut server.level_ctx(level),
        hit.pos,
        hit.direction,
        stack.item,
        hit.cursor.y,
        sneak,
    );
    // `Vec3.atCenterOfWithY(blockPos, clickLocation.y)` (`CushionItem`).
    // `clickLocation.y` is absolute: the block's Y plus the block-relative cursor (`items.rs:2295`).
    let click_y = hit.pos.y as f64 + hit.cursor.y;
    let entity_pos = Vec3::new(block_pos.x as f64 + 0.5, click_y, block_pos.z as f64 + 0.5);
    let spawn_box = box_at_feet(entity_pos);
    // `Cushion.canBePlacedAt` (`CushionItem`).
    if !can_be_placed_at(server, level, &spawn_box) {
        return InteractionResult::Fail;
    }
    // `serverLevel.getEntitiesOfClass(Cushion.class, spawnAABB)`.
    let occupied = server.level(level).entities.iter().any(|e| {
        !e.removed && matches!(e.data, EntData::Cushion { .. }) && box_at_feet(e.feet_pos()).intersects(&spawn_box)
    });
    if occupied {
        return InteractionResult::Fail;
    }
    // `EntityType.createDefaultStackConfig` applies the stack's CUSTOM_NAME;
    // the colour is the item's own `CUSHION_COLOR` component, i.e. the item name.
    let custom_name = match stack.patch.get(mc_data::components::CUSTOM_NAME) {
        Some(DataComponent::Component(name)) => Some((**name).clone()),
        _ => None,
    };
    // `UseOnContext.getRotation()` = `player.getYRot()`, snapped by `Direction.fromYRot`.
    let y_rot = server.players().players.get(&player_id).map(|p| p.y_rot).unwrap_or(0.0);
    // `EntityTypes.CUSHION.create(...)` + `snapTo(entityPos, yaw, 0)`: the
    // stored `block_pos` is `containing(entityPos)` (`Entity.reapplyPosition` → `setPos`).
    let center = Vec3::new(entity_pos.x, entity_pos.y + HEIGHT / 2.0, entity_pos.z);
    let data = EntData::Cushion { block_pos: cell_of(entity_pos), color };
    let eid = crate::entities::spawn_entity(
        server,
        level,
        data,
        center,
        Vec3::default(),
        snapped_yaw(y_rot),
        0.0,
        None,
    );
    if let Some(e) = server.entity_of_mut(eid) {
        e.custom_name = custom_name.map(Box::new);
    }
    // `addFreshEntity`, then `destroyIfInFire`.
    destroy_if_in_fire(server, eid);
    // `level.playSound(null, …, CUSHION_PLACE, SoundSource.BLOCKS, 0.75F, 0.8F)`.
    crate::entities::broadcast_sound(server, level, "minecraft:entity.cushion.place", entity_pos, SoundSource::Blocks, 0.75, 0.8);
    // `cushion.gameEvent(GameEvent.ENTITY_PLACE, player)`.
    game_event(server, level, GameEvent::ENTITY_PLACE, entity_pos, Some(player_id));
    // `itemStack.consume(1, player)`, creative-aware.
    crate::items::consume_one(server, player_id, hand);
    InteractionResult::Success
}

/// `CushionItem.recalculateContextForSpecialCollisionShapes` (`CushionItem`):
/// on a `cushion_uses_collision_shape` block the click is re-clipped against that
/// block's collision shape, along the ray from the player's eye through the click
/// point (extended 0.001 past it). The face and location come from that hit.
fn recalculate_context_for_special_collision_shapes(
    server: &beichen_state::ServerState,
    player_id: i32,
    hit: BlockHitResult,
) -> BlockHitResult {
    let Some((feet, eye_h)) = server
        .players().players
        .get(&player_id)
        .map(|p| (p.pos, beichen_player::pose_eye_height(p.pose)))
    else {
        return hit;
    };
    let level = server.player_level(player_id);
    let state = server.level(level).world.block_state(hit.pos);
    if !state.is_in_tag("minecraft:cushion_uses_collision_shape") {
        return hit;
    }
    let from = Vec3::new(feet.x, feet.y + eye_h, feet.z);
    // `BlockHitResult.getLocation()` is absolute; `cursor` is the block-relative fraction.
    let click = Vec3::new(
        hit.pos.x as f64 + hit.cursor.x,
        hit.pos.y as f64 + hit.cursor.y,
        hit.pos.z as f64 + hit.cursor.z,
    );
    let (rx, ry, rz) = (click.x - from.x, click.y - from.y, click.z - from.z);
    let len = (rx * rx + ry * ry + rz * rz).sqrt();
    let to = if len > 0.0 {
        Vec3::new(click.x + rx / len * 0.001, click.y + ry / len * 0.001, click.z + rz / len * 0.001)
    } else {
        click
    };
    match clip_collision_shape(state.collision_shape(), from, to, hit.pos) {
        Some(clip) => BlockHitResult {
            pos: hit.pos,
            direction: clip.direction,
            cursor: Vec3::new(
                clip.location.x - hit.pos.x as f64,
                clip.location.y - hit.pos.y as f64,
                clip.location.z - hit.pos.z as f64,
            ),
            inside: clip.inside,
            world_border_hit: false,
        },
        None => hit,
    }
}

/// The part of a `BlockHitResult` a collision re-clip supplies.
struct ShapeClip {
    location: Vec3,
    direction: u8,
    inside: bool,
}

/// `VoxelShape.clip(from, to, pos)` over a block's collision boxes
/// (`VoxelShape`): `None` for an empty shape or a segment shorter than
/// `1e-7` (squared); a start point inside a box probes `from + diff * 0.001` and
/// hits facing `approximate_nearest(diff).opposite()`; otherwise the nearest
/// `AABB.clip` face. Mirrors `physics::clip::shape_clip`, which is private there.
fn clip_collision_shape(parts: &[Aabb], from: Vec3, to: Vec3, pos: BlockPos) -> Option<ShapeClip> {
    if parts.is_empty() {
        return None;
    }
    let diff = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
    if diff.x * diff.x + diff.y * diff.y + diff.z * diff.z < 1e-7 {
        return None;
    }
    let probe = Vec3::new(from.x + diff.x * 0.001, from.y + diff.y * 0.001, from.z + diff.z * 0.001);
    let (lx, ly, lz) = (probe.x - pos.x as f64, probe.y - pos.y as f64, probe.z - pos.z as f64);
    let start_inside = parts.iter().any(|p| {
        lx >= p.min_x && lx < p.max_x && ly >= p.min_y && ly < p.max_y && lz >= p.min_z && lz < p.max_z
    });
    if start_inside {
        let face = Face::approximate_nearest(diff).opposite();
        return Some(ShapeClip { location: probe, direction: face.ordinal(), inside: true });
    }
    let mut best: Option<(f64, ShapeClip)> = None;
    for part in parts {
        let world = part.moved(pos.x as f64, pos.y as f64, pos.z as f64);
        if let Some((loc, face)) = world.clip(from, to) {
            let d = dist_sqr(from, loc);
            if best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, ShapeClip { location: loc, direction: face.ordinal(), inside: false }));
            }
        }
    }
    best.map(|(_, clip)| clip)
}

fn dist_sqr(a: Vec3, b: Vec3) -> f64 {
    let (dx, dy, dz) = (a.x - b.x, a.y - b.y, a.z - b.z);
    dx * dx + dy * dy + dz * dz
}

/// `Cushion.canBePlacedAt` (`Cushion`): the box would survive and
/// its resting slice is not buried.
fn can_be_placed_at(server: &beichen_state::ServerState, level: LevelId, b: &Aabb) -> bool {
    would_survive_at(server, level, b) && !is_anchor_buried(server, level, b)
}

/// `Cushion.isAnchorBuried` (`Cushion`): the 1/64 resting slice at the
/// box's bottom (deflated) lies wholly inside block collision shapes.
fn is_anchor_buried(server: &beichen_state::ServerState, level: LevelId, b: &Aabb) -> bool {
    let world = &server.level(level).world;
    let slice = deflated(&Aabb::new(b.min_x, b.min_y, b.min_z, b.max_x, b.min_y + 0.015625, b.max_z), DEFLATE);
    let mut colliders = Vec::new();
    for cell in cells_of(&slice) {
        for part in world.block_state(cell).collision_shape() {
            colliders.push(part.moved(cell.x as f64, cell.y as f64, cell.z as f64));
        }
    }
    covered_by_union(&slice, &colliders)
}

/// Whether `boxes` cover all of `slab`, i.e. `Shapes.join(ONLY_FIRST)` empties the
/// slab (`Cushion`). The box edges inside the slab cut it into cells;
/// a cell is covered iff its centre lies strictly inside some box.
fn covered_by_union(slab: &Aabb, boxes: &[Aabb]) -> bool {
    let xs = cut_points(slab.min_x, slab.max_x, boxes.iter().flat_map(|b| [b.min_x, b.max_x]));
    let ys = cut_points(slab.min_y, slab.max_y, boxes.iter().flat_map(|b| [b.min_y, b.max_y]));
    let zs = cut_points(slab.min_z, slab.max_z, boxes.iter().flat_map(|b| [b.min_z, b.max_z]));
    for x in xs.windows(2) {
        for y in ys.windows(2) {
            for z in zs.windows(2) {
                let (cx, cy, cz) = ((x[0] + x[1]) / 2.0, (y[0] + y[1]) / 2.0, (z[0] + z[1]) / 2.0);
                let covered = boxes.iter().any(|b| {
                    cx > b.min_x && cx < b.max_x && cy > b.min_y && cy < b.max_y && cz > b.min_z && cz < b.max_z
                });
                if !covered {
                    return false;
                }
            }
        }
    }
    true
}

/// `[lo, hi]` plus every edge strictly inside it, sorted and deduplicated.
fn cut_points(lo: f64, hi: f64, edges: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut v: Vec<f64> = [lo, hi].into_iter().chain(edges.filter(|e| *e > lo && *e < hi)).collect();
    v.sort_by(f64::total_cmp);
    v.dedup();
    v
}

/// `Direction.fromYRot(yRot).toYRot()` (`Direction`): the
/// nearest cardinal yaw, `floor(yRot / 90 + 0.5) & 3` quarter turns.
fn snapped_yaw(y_rot: f32) -> f32 {
    (((y_rot as f64) / 90.0 + 0.5).floor() as i64 & 3) as f32 * 90.0
}

#[cfg(test)]
mod tests {
    use super::{cushion_item_color, cushion_item_name};

    /// All sixteen `Items.CUSHION` colours resolve through the same
    /// name-based dispatch `items.rs` routes on, in `DyeColor` id order,
    /// and name round-trips back to the same item.
    #[test]
    fn every_cushion_colour_item_resolves_and_round_trips() {
        let names = [
            "white", "orange", "magenta", "light_blue", "yellow", "lime", "pink", "gray",
            "light_gray", "cyan", "purple", "blue", "brown", "green", "red", "black",
        ];
        for (id, short) in names.iter().enumerate() {
            let item = format!("minecraft:{short}_cushion");
            assert_eq!(cushion_item_color(&item), Some(id as u8), "{item}");
            assert_eq!(cushion_item_name(id as u8), item);
        }
        assert_eq!(cushion_item_color("minecraft:white_wool"), None);
        assert_eq!(cushion_item_color("minecraft:cushion"), None);
        assert_eq!(cushion_item_color("white_cushion"), None);
        assert_eq!(cushion_item_color("minecraft:crimson_cushion"), None);
    }
}
