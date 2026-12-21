//! `HangingEntityItem.useOn` — placement for `ItemFrame` /
//! `GlowItemFrame` / `Painting`
//! (`HangingEntityItem`, `ItemFrameItem`,
//! `Painting.create` `Painting`) — plus the item frame's
//! own interact / attack / survival ticks
//! (`ItemFrame`, `HangingEntity`,
//! `BlockAttachedEntity`).
//!
//! One module for all three because vanilla's `useOn` is one function
//! switched on `this.type`; the placement, support and coexist rules
//! are `HangingEntity`'s and are shared verbatim.

use crate::host::WorldOps as _;
use beichen_player::entity::hanging::{box_of, box_of_info, center_of, HangingInfo};
use beichen_player::entity::store::EntData;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::gamerules;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack};

use beichen_state::level::LevelId;
use beichen_state::entity_util::InteractionResult;
use beichen_state::misc_state::SoundSource;

/// `EntityType.ITEM_FRAME` / `GLOW_ITEM_FRAME` / `PAINTING` all use the
/// base `Entity` box half-width for their *interaction* range; the real
/// box comes from `createBoundingBox` (see [`box_of`]).
pub const FRAME_KINDS: [&str; 3] =
    ["minecraft:item_frame", "minecraft:glow_item_frame", "minecraft:painting"];

/// `HangingEntityItem.useOn` (`HangingEntityItem`):
/// `blockPos = clickedPos.relative(clickedFace)`; `mayPlace` (paintings:
/// horizontal faces only, `HangingEntityItem`; frames: the
/// build-height + `mayUseItemAt` check, `ItemFrameItem`);
/// then the type switch —
/// painting (via `Painting.create`, which also filters the
/// `placeable` tag and the fitting variants), `ItemFrame` or
/// `GlowItemFrame`; then `survives()` gates placement and the
/// stack shrinks by one.
///
/// Returns the vanilla `useOn` result (`HangingEntityItem`): SUCCESS, CONSUME (painting
/// empty, `survives` false) and FAIL (`mayPlace` false) all consume the click; PASS keeps the
/// caller dispatching the stack to the block's own `useOn`.
pub fn hanging_use_on(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let glow = stack.item.name() == "minecraft:glow_item_frame";
    let painting = stack.item.name() == "minecraft:painting";
    if !glow && !painting && stack.item.name() != "minecraft:item_frame" {
        return InteractionResult::Pass; // not a hanging-entity item
    }
    let level = server.player_level(player_id);
    let face = hit.direction;
    let block_pos = relative(hit.pos, face, 1);
    // `HangingEntityItem.mayPlace` (`HangingEntityItem`): a
    // painting may only go on a horizontal face
    // (`!direction.getAxis().isVertical()`); `ItemFrameItem.mayPlace`
    // (`ItemFrameItem`) overrides with the build-height check
    // (frames may hang on floors/ceilings). `mayUseItemAt` is the
    // build-protection gate — always true here.
    let may = if painting {
        beichen_world::blocks::dir::is_horizontal(face)
    } else {
        may_place(server, level, block_pos)
    };
    if !may {
        return InteractionResult::Fail; // `HangingEntityItem` (`mayPlace` false)
    }
    // `EntityType.createDefaultStackConfig(...).accept(entity)` — the
    // implicit components (a `painting_variant` on the stack pins the
    // variant; the frames have none).
    let data = if painting {
        match painting_create(server, level, block_pos, face, stack) {
            Some(data) => data,
            // `Painting.create` empty → `InteractionResult.CONSUME`
            // (`HangingEntityItem`): the click is swallowed,
            // the stack is not touched.
            None => return InteractionResult::Consume, // `HangingEntityItem`
        }
    } else {
        EntData::ItemFrame {
            glow,
            block_pos,
            facing: face,
            item: None,
            rotation: 0,
            invisible: false,
            fixed: false,
            drop_chance: 1.0,
        }
    };
    // `if (entity.survives())` — the support/pop-box/coexist checks;
    // otherwise CONSUME with no entity
    // (`HangingEntityItem`).
    if !survives(server, level, &data, None) {
        return InteractionResult::Consume; // `HangingEntityItem`
    }
    // `HangingEntity.recalculateBoundingBox` → `setPosRaw(center)`:
    // the store position is the plaque's box centre
    // (`HangingEntity`).
    let center = center_of(&box_of(&data));
    placement_sound(server, level, &data, center);
    let (y_rot, x_rot) = rotation_of(face);
    crate::entities::spawn_entity(
        server,
        level,
        data,
        center,
        Vec3::default(),
        y_rot,
        x_rot,
        Some(player_id),
    );
    // Consume 1 item in Survival/Adventure only; Creative mode keeps infinite
    // stacks (`ItemStack.consume(1, player)` / `ServerPlayerGameMode.useItemOn`).
    crate::items::consume_one(server, player_id, hand);
    InteractionResult::Success // `HangingEntityItem`
}

/// `ItemFrameItem.mayPlace` (`ItemFrameItem`):
/// `level.isInsideBuildHeight(blockPos) && player.mayUseItemAt(...)`
/// (the latter is a build-protection check — always true here).
fn may_place(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let spec = &server.worlds().levels[level.0 as usize].spec;
    pos.y >= spec.min_y && pos.y < spec.max_y
}

/// `Painting.create` (`Painting`): every
/// `minecraft:painting_variant/placeable` variant that survives at
/// `pos`/`direction`, then only the largest-area ones, then a random
/// pick. An empty list is `Optional.empty()`.
fn painting_create(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
    face: u8,
    stack: &ItemStack,
) -> Option<EntData> {
    // The stack's `minecraft:painting_variant` component pins the
    // variant (`applyImplicitComponents`); the command/item path does
    // not model that component yet, so the roll below always runs.
    let _ = stack;
    let candidates: Vec<i32> = (0..beichen_player::entity::painting_variants::PAINTING_VARIANTS.len() as i32)
        .filter(|v| beichen_player::entity::painting_variants::placeable(*v))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let fits: Vec<i32> = candidates
        .into_iter()
        .filter(|variant| {
            let data = EntData::Painting { block_pos: pos, facing: face, variant: *variant };
            survives(server, level, &data, None)
        })
        .collect();
    if fits.is_empty() {
        return None;
    }
    // `largestPaintingAreaSize` then `Util.getRandomSafe`.
    let largest = fits
        .iter()
        .map(|v| beichen_player::entity::painting_variants::area(*v))
        .max()
        .unwrap_or(0);
    let largest_fits: Vec<i32> = fits
        .into_iter()
        .filter(|v| beichen_player::entity::painting_variants::area(*v) == largest)
        .collect();
    let pick = largest_fits[server.game_rng().next_int(largest_fits.len() as i32) as usize];
    Some(EntData::Painting { block_pos: pos, facing: face, variant: pick })
}

/// `BlockPos.relative(direction, n)`.
fn relative(pos: BlockPos, face: u8, n: i32) -> BlockPos {
    let (dx, dy, dz) = beichen_world::blocks::dir::step(face);
    BlockPos::new(pos.x + dx * n, pos.y + dy * n, pos.z + dz * n)
}

/// `ItemFrame.setDirection` (`ItemFrame`; `HangingEntity`'s
/// is the horizontal-only variant): a horizontal face sets
/// `yRot = get2DDataValue * 90`, a vertical one
/// `xRot = -90 * axisDirection.step`.
pub fn rotation_of(face: u8) -> (f32, f32) {
    match beichen_world::blocks::dir::is_horizontal(face) {
        true => {
            let y = match face {
                beichen_world::blocks::dir::NORTH => 180.0,
                beichen_world::blocks::dir::SOUTH => 0.0,
                beichen_world::blocks::dir::WEST => 90.0,
                _ => 270.0,
            };
            (y, 0.0)
        }
        false => {
            // DOWN → +90, UP → -90 (`-90 * axisDirection.getStep()`,
            // step = -1 for DOWN).
            let x = if face == beichen_world::blocks::dir::DOWN { 90.0 } else { -90.0 };
            (0.0, x)
        }
    }
}

/// `HangingEntity.survives` (`HangingEntity`) +
/// `ItemFrame.survives` (`ItemFrame`):
/// 1. `!hasLevelCollision(getPopBox())` — no block shape intersects
///    the plaque's own box;
/// 2. every cell of the support box (the box moved half a step
///    *into* the wall, deflated) is solid or a diode;
/// 3. `canCoexist` — no other hanging entity in the pop box that is
///    the same type or faces the same way.
///
/// `fixed` frames return `true` unconditionally
/// (`ItemFrame`). `exclude` skips one eid so the
/// 100-tick self-check does not match the entity itself.
pub fn survives(
    server: &beichen_state::ServerState,
    level: LevelId,
    data: &EntData,
    exclude: Option<i32>,
) -> bool {
    match HangingInfo::of(data) {
        Some(info) => survives_info(server, level, &info, exclude),
        None => false,
    }
}

/// [`survives`] over the attachment scalars.
pub fn survives_info(
    server: &beichen_state::ServerState,
    level: LevelId,
    info: &HangingInfo,
    exclude: Option<i32>,
) -> bool {
    if info.fixed {
        return true;
    }
    let pop = box_of_info(info);
    // 1. `hasLevelCollision(popBox)`.
    if has_level_collision(server, level, &pop) {
        return false;
    }
    // 2. `calculateSupportBox()` = pop box moved `direction.step() * -0.5`,
    //    then `.deflate(1.0E-7)`.
    let (dx, dy, dz) = beichen_world::blocks::dir::step(info.facing);
    let moved = pop.moved(dx as f64 * -0.5, dy as f64 * -0.5, dz as f64 * -0.5);
    let support = Aabb::new(
        moved.min_x + 1.0e-7,
        moved.min_y + 1.0e-7,
        moved.min_z + 1.0e-7,
        moved.max_x - 1.0e-7,
        moved.max_y - 1.0e-7,
        moved.max_z - 1.0e-7,
    );
    for cell in cells_of(&support) {
        let state = server.level(level).world.block_state(cell);
        let name = state.block().name();
        if !state.physics().solid && !is_diode(name) {
            return false;
        }
    }
    // 3. `canCoexist(false)`.
    for other in server.level(level).entities.iter() {
        if Some(other.eid) == exclude || other.removed {
            continue;
        }
        if !matches!(other.data, EntData::ItemFrame { .. } | EntData::Painting { .. }) {
            continue;
        }
        // `HangingEntity.canCoexist`: `allowIntersectingSameType` is
        // false, so the same *entity type* never overlaps
        // (`ITEM_FRAME`/`GLOW_ITEM_FRAME`/`PAINTING` are three types),
        // and any hanging entity sharing this one's facing is rejected
        // too.
        let same_type = match &other.data {
            EntData::Painting { .. } => info.painting,
            EntData::ItemFrame { glow, .. } => !info.painting && *glow == info.glow,
            _ => false,
        };
        let same_dir = facing_of(&other.data) == info.facing;
        if (same_type || same_dir) && box_of(&other.data).intersects(&pop) {
            return false;
        }
    }
    true
}

/// The entity's `HangingEntity.getDirection()` data value.
pub fn facing_of(data: &EntData) -> u8 {
    match data {
        EntData::ItemFrame { facing, .. } => *facing,
        EntData::Painting { facing, .. } => *facing,
        _ => beichen_world::blocks::dir::SOUTH,
    }
}

/// `Level.noBlockCollision(entity, box)` — true when any block's
/// *collision shape* overlaps `box` (`AABB.intersects` is strict, so a
/// shape merely touching the box face does not count — this is why a
/// plaque can sit flush against the wall behind it).
fn has_level_collision(server: &beichen_state::ServerState, level: LevelId, box_: &Aabb) -> bool {
    let world = &server.level(level).world;
    for cell in cells_of(box_) {
        let state = world.block_state(cell);
        for shape in state.collision_shape() {
            let s = shape.moved(cell.x as f64, cell.y as f64, cell.z as f64);
            if s.intersects(box_) {
                return true;
            }
        }
    }
    false
}

/// Every block cell a box overlapped (`BlockPos.betweenClosed(floor(min),
/// floor(max))`).
pub fn cells_of(b: &Aabb) -> Vec<BlockPos> {
    let min = (
        b.min_x.floor() as i32,
        b.min_y.floor() as i32,
        b.min_z.floor() as i32,
    );
    let max = (
        b.max_x.floor() as i32,
        b.max_y.floor() as i32,
        b.max_z.floor() as i32,
    );
    let mut out = Vec::with_capacity(4);
    for x in min.0..=max.0 {
        for y in min.1..=max.1 {
            for z in min.2..=max.2 {
                out.push(BlockPos::new(x, y, z));
            }
        }
    }
    out
}

/// `DiodeBlock.isDiode` — repeater/comparator are valid non-solid
/// supports (`HangingEntity`).
fn is_diode(name: &str) -> bool {
    matches!(name, "minecraft:repeater" | "minecraft:comparator")
}

/// `HangingEntity.playPlacementSound` per type
/// (`ItemFrame`, `Painting`).
fn placement_sound(server: &beichen_state::ServerState, level: LevelId, data: &EntData, pos: Vec3) {
    let key = match data {
        EntData::ItemFrame { glow: true, .. } => "minecraft:entity.glow_item_frame.place",
        EntData::ItemFrame { .. } => "minecraft:entity.item_frame.place",
        _ => "minecraft:entity.painting.place",
    };
    crate::entities::broadcast_sound(server, level, key, pos, SoundSource::Neutral, 1.0, 1.0);
}

// ---------------------------------------------------------------------------
// ItemFrame interaction (`ItemFrame.interact`)
// ---------------------------------------------------------------------------

/// The outcome of a frame interaction, mapped to the vanilla
/// `InteractionResult` (the caller decides whether to keep
/// dispatching).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameInteract {
    /// `InteractionResult.PASS` — the caller keeps dispatching.
    Pass,
    /// `InteractionResult.SUCCESS` — consumed.
    Success,
}

/// `ItemFrame.interact` (`ItemFrame`): a fixed frame
/// PASSes; an empty frame takes one item from the hand; a filled one
/// rotates by 45°.
pub fn frame_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
) -> FrameInteract {
    let (glow, fixed, item) = {
        let Some(e) = server.entity_of(entity_id) else { return FrameInteract::Pass };
        match &e.data {
            EntData::ItemFrame { glow, fixed, item, .. } => (*glow, *fixed, item.clone()),
            _ => return FrameInteract::Pass,
        }
    };
    if fixed {
        return FrameInteract::Pass;
    }
    let held = {
        let Some(p) = server.players().players.get(&player_id) else { return FrameInteract::Pass };
        p.inventory
            .slots
            .get(crate::items::hand_slot(p, hand))
            .and_then(|s| s.0.clone())
    };
    if item.is_none() {
        let Some(stack) = held.filter(|s| !s.is_empty()) else { return FrameInteract::Pass };
        // `setItem(itemStack)` — count clamped to 1 inside, and sync `DATA_ITEM`
        // (index 9) to tracking clients via `push_meta_if_changed`.
        let placed_at = if let Some(e) = server.entity_of_mut(entity_id) {
            let pos = e.pos;
            let before = e.meta_value_at(9);
            if let EntData::ItemFrame { item, .. } = &mut e.data {
                *item = Some(ItemStack { item: stack.item, count: 1, patch: stack.patch.clone() });
            }
            e.push_meta_if_changed(9, before);
            Some(pos)
        } else {
            None
        };
        if let Some(pos) = placed_at {
            add_item_sound(server, server.entity_level(entity_id), glow, pos);
        }
        output_signal_changed(server, entity_id);
        // `itemStack.consume(1, player)` — creative-aware.
        crate::items::consume_one(server, player_id, hand);
        FrameInteract::Success
    } else {
        rotate(server, entity_id, glow);
        FrameInteract::Success
    }
}

/// `ItemFrame.updateNeighbourForOutputSignal` call sites (`ItemFrame`,
/// ): the frame's cell is an analog source, so the comparators that read it update.
fn output_signal_changed(server: &mut beichen_state::ServerState, entity_id: i32) {
    let Some(e) = server.entity_of(entity_id) else { return };
    let EntData::ItemFrame { block_pos, .. } = &e.data else { return };
    let (cell, level) = (*block_pos, e.level);
    beichen_world::behavior::update_neighbour_for_output_signal(
        &mut server.level_ctx(level),
        cell,
        mc_data::block::BlockState::AIR.block(),
    );
}

/// `ItemFrame.setRotation(rotation + 1)` + the rotate
/// sound.
fn rotate(server: &mut beichen_state::ServerState, entity_id: i32, glow: bool) {
    let pos = {
        let Some(e) = server.entity_of_mut(entity_id) else { return };
        let pos = e.pos;
        let before = e.meta_value_at(10);
        if let EntData::ItemFrame { rotation, .. } = &mut e.data {
            *rotation = (*rotation + 1) % 8;
        }
        e.push_meta_if_changed(10, before);
        pos
    };
    output_signal_changed(server, entity_id);
    let key = if glow {
        "minecraft:entity.glow_item_frame.rotate_item"
    } else {
        "minecraft:entity.item_frame.rotate_item"
    };
    crate::entities::broadcast_sound(server, server.entity_level(entity_id), key, pos, SoundSource::Neutral, 1.0, 1.0);
}

/// `ItemFrame.setItem`'s add-item sound.
fn add_item_sound(server: &beichen_state::ServerState, level: LevelId, glow: bool, pos: Vec3) {
    let key = if glow {
        "minecraft:entity.glow_item_frame.add_item"
    } else {
        "minecraft:entity.item_frame.add_item"
    };
    crate::entities::broadcast_sound(server, level, key, pos, SoundSource::Neutral, 1.0, 1.0);
}

// ---------------------------------------------------------------------------
// Damage (`ItemFrame.hurtServer`)
// ---------------------------------------------------------------------------

/// `ItemFrame.hurtServer` (`ItemFrame`):
/// - a fixed frame only takes damage through `canHurtWhenFixed`, otherwise
///   it is immune;
/// - an explosion or an empty frame runs `BlockAttachedEntity.hurtServer`
///   (`BlockAttachedEntity`): `kill(level, source)` then
///   `dropItem(level, source)`;
/// - anything else with a framed item drops only the item
///   (`dropItem(level, source, false)`, `ItemFrame`), keeps the
///   plaque, and plays the remove-item sound.
///
/// Returns `true` when the entity survived.
pub fn frame_hurt(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    entity_id: i32,
    attacker: Option<i32>,
    is_explosion: bool,
) -> bool {
    // `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`) kills and drops only
    // `if (!this.isRemoved())`, and a discarded frame is gone from `level.getEntityOrPart` the
    // moment `discard`/`kill` runs (`Entity.setRemoved` `Entity` →
    // `EntityLookup.remove`), so a second hit in the same tick finds no target. Our
    // Phase-1 packet pump runs every queued `Attack` before the Phase-6 dead sweep, so the frame
    // is still in the store with `removed` set: refuse here (vanilla's `hurtServer` returns true)
    // or `drop_item` re-spawns the frame item on every packet of a burst.
    if server.entity_of(entity_id).is_none_or(|e| e.removed) {
        return true;
    }
    let Some(info) = frame_info(server, entity_id) else { return false };
    if info.fixed {
        return true;
    }
    if is_explosion || info.item.is_none() {
        // `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`)
        // refuses a mob source while `mobGriefing` is off, before the kill.
        if mob_griefing_denies(server, attacker) {
            return true;
        }
        kill_frame(server, level, entity_id, attacker);
        drop_item(server, level, entity_id, attacker);
        return false;
    }
    drop_frame_contents(server, level, entity_id, attacker, false);
    game_event(server, level, GameEvent::BLOCK_CHANGE, info.pos, attacker);
    let key = if info.glow {
        "minecraft:entity.glow_item_frame.remove_item"
    } else {
        "minecraft:entity.item_frame.remove_item"
    };
    crate::entities::broadcast_sound(server, level, key, info.pos, SoundSource::Neutral, 1.0, 1.0);
    true
}

/// `ItemFrame.push` (`ItemFrame`) → `BlockAttachedEntity.push`
/// (`BlockAttachedEntity`): a non-fixed frame that takes a
/// non-zero impulse is killed and drops its contents (`kill(level)`, then
/// `dropItem(level, null)`). A fixed frame ignores the push.
pub fn push_frame(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, impulse: Vec3) {
    let Some(info) = frame_info(server, entity_id) else { return };
    if info.fixed || server.entity_of(entity_id).is_some_and(|e| e.removed) {
        return;
    }
    if impulse.x * impulse.x + impulse.y * impulse.y + impulse.z * impulse.z <= 0.0 {
        return;
    }
    kill_frame(server, level, entity_id, None);
    drop_item(server, level, entity_id, None);
}

/// `BlockAttachedEntity.move` (`BlockAttachedEntity`) for a non-zero move, as a
/// piston sweep makes it (`moveEntityByPiston`, `PistonMovingBlockEntity`): the
/// entity is killed and dropped (`dropItem(level, null)`). A fixed `ItemFrame` ignores the move
/// (`ItemFrame`). A leash knot is killed without a drop (`LeashFenceKnotEntity`
/// `dropItem` only plays a sound).
pub fn move_breaks(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32) {
    let kind = match server.entity_of(entity_id) {
        Some(e) if !e.removed => match e.data {
            EntData::ItemFrame { .. } => 1,
            EntData::Painting { .. } => 2,
            EntData::LeashKnot { .. } => 3,
            _ => 0,
        },
        _ => 0,
    };
    match kind {
        1 => {
            // `ItemFrame.move` skips a fixed frame; otherwise `kill` then `dropItem(level, null)`.
            if frame_info(server, entity_id).is_some_and(|info| info.fixed) {
                return;
            }
            kill_frame(server, level, entity_id, None);
            drop_item(server, level, entity_id, None);
        }
        2 => break_painting(server, level, entity_id, None),
        3 => crate::entities::remove_entity(server, entity_id),
        _ => {}
    }
}

/// `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`) for a
/// painting. `Entity.isInvulnerableToBase` (`Entity`) refuses
/// first: a removed painting, or an invulnerable one unless the causer is a
/// creative player. A mob source with `mobGriefing` off is refused next
/// . A hit that lands kills the painting, attributed to `attacker`,
/// and drops it (`dropItem(level, source.getEntity())`). Returns vanilla's
/// `hurtServer` result: `true` once the hit lands. Projectiles and blasts both
/// come through here (`hurt_projectile_victim`, `explosion::hurt_nonplayers`).
pub fn painting_hurt(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, attacker: Option<i32>) -> bool {
    if !is_live_painting(server, entity_id) || mob_griefing_denies(server, attacker) {
        return false;
    }
    let invulnerable = server.entity_of(entity_id).is_some_and(|e| e.is_invulnerable());
    if invulnerable && !creative_player(server, attacker) {
        return false;
    }
    break_painting(server, level, entity_id, attacker);
    true
}

/// `BlockAttachedEntity.push` (`BlockAttachedEntity`) for a
/// painting: a live painting that takes a non-zero impulse is killed and drops
/// with no cause (`kill(level)`, then `dropItem(level, null)`).
pub fn push_painting(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, impulse: Vec3) {
    if !is_live_painting(server, entity_id) {
        return;
    }
    if impulse.x * impulse.x + impulse.y * impulse.y + impulse.z * impulse.z <= 0.0 {
        return;
    }
    break_painting(server, level, entity_id, None);
}

/// A painting that is still in the world.
fn is_live_painting(server: &beichen_state::ServerState, entity_id: i32) -> bool {
    server
        .entity_of(entity_id)
        .is_some_and(|e| !e.removed && matches!(e.data, EntData::Painting { .. }))
}

/// `BlockAttachedEntity.kill(level, attributedTo)` (`BlockAttachedEntity`)
/// for a painting: remove, post `ENTITY_DIE` from `attributedTo` or the painting,
/// then `Painting.dropItem` (`Painting`).
fn break_painting(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, attributed_to: Option<i32>) {
    let Some(e) = server.entity_of_mut(entity_id) else { return };
    e.removed = true;
    let pos = center_of(&box_of(&e.data));
    let facing = facing_of(&e.data);
    let custom_name = e.custom_name.clone();
    game_event(
        server,
        level,
        GameEvent::ENTITY_DIE,
        pos,
        Some(attributed_to.unwrap_or(entity_id)),
    );
    painting_drop(server, level, pos, facing, attributed_to, custom_name.as_deref());
}

/// `Painting.dropItem` (`Painting`): under `entity_drops` the break
/// sound plays, then the painting item spawns with the custom name, unless
/// `causedBy` is a creative player (`hasInfiniteMaterials`).
fn painting_drop(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    facing: u8,
    caused_by: Option<i32>,
    custom_name: Option<&mc_protocol::Text>,
) {
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::ENTITY_DROPS) {
        return;
    }
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:entity.painting.break",
        pos,
        SoundSource::Neutral,
        1.0,
        1.0,
    );
    if !creative_player(server, caused_by) {
        spawn_at_location(server, level, pos, facing, named_item_stack("minecraft:painting", custom_name));
    }
}

/// `Painting.dropItem` (`Painting`) and `VehicleEntity.hurtServer`
/// (`VehicleEntity`): a creative causer gets no item back.
pub fn creative_player(server: &beichen_state::ServerState, id: Option<i32>) -> bool {
    id.and_then(|id| server.players().players.get(&id))
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
}

/// `BlockAttachedEntity.hurtServer` (`BlockAttachedEntity`) and
/// `VehicleEntity.ignoreExplosion` (`VehicleEntity`): with
/// `mobGriefing` off, a mob source cannot break a frame or blow up a boat or
/// minecart. `source` is `getEntity()` / `getIndirectSourceEntity()`.
pub fn mob_griefing_denies(server: &beichen_state::ServerState, source: Option<i32>) -> bool {
    let Some(id) = source else { return false };
    let is_mob = matches!(server.entity_of(id).map(|e| &e.data), Some(EntData::Mob(_)));
    is_mob && !gamerules::get_bool(&server.core().gamerules, gamerules::rules::MOB_GRIEFING)
}

/// The item frame fields the kill and drop paths read, cloned so the entity
/// can be mutated afterwards.
struct FrameInfo {
    glow: bool,
    fixed: bool,
    pos: Vec3,
    block_pos: BlockPos,
    custom_name: Option<mc_protocol::Text>,
    item: Option<ItemStack>,
    drop_chance: f32,
    /// `HangingEntity.getDirection()` 3D data value, for the 0.15 drop offset.
    facing: u8,
}

fn frame_info(server: &beichen_state::ServerState, entity_id: i32) -> Option<FrameInfo> {
    let e = server.entity_of(entity_id)?;
    match &e.data {
        EntData::ItemFrame { glow, fixed, block_pos, item, drop_chance, facing, .. } => Some(FrameInfo {
            glow: *glow,
            fixed: *fixed,
            pos: e.pos,
            block_pos: *block_pos,
            custom_name: e.custom_name.as_deref().cloned(),
            item: item.clone(),
            drop_chance: *drop_chance,
            facing: *facing,
        }),
        _ => None,
    }
}

/// `Entity.gameEvent(event, cause)`: posted at the entity's position.
fn game_event(server: &mut beichen_state::ServerState, level: LevelId, event: GameEvent, pos: Vec3, source: Option<i32>) {
    server.level_ctx(level).game_event(event, pos, GameEventCtx::of_source(source));
}

/// `ItemFrame.removeFramedMap` (`ItemFrame`): the filled map the
/// stack carries (`getFramedMapId`, `MAP_ID`) forgets this frame.
fn remove_framed_map(server: &mut beichen_state::ServerState, stack: Option<&ItemStack>, block_pos: BlockPos, entity_id: i32) {
    let Some(stack) = stack else { return };
    let Some(DataComponent::MapId(map_id)) = stack.patch.get(mc_data::components::MAP_ID) else { return };
    if let Some(data) = crate::maps::data_mut(server, *map_id) {
        data.removed_from_frame(block_pos, entity_id);
    }
}

/// `BlockAttachedEntity.kill(level, attributedTo)` (`BlockAttachedEntity`)
/// for a frame: `onKilled` forgets the framed map (`ItemFrame`),
/// the entity is removed, and `ENTITY_DIE` posts from `attributedTo`, or from
/// the frame itself.
fn kill_frame(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, attributed_to: Option<i32>) {
    let Some(info) = frame_info(server, entity_id) else { return };
    remove_framed_map(server, info.item.as_ref(), info.block_pos, entity_id);
    if let Some(e) = server.entity_of_mut(entity_id) {
        e.removed = true;
    }
    game_event(
        server,
        level,
        GameEvent::ENTITY_DIE,
        info.pos,
        Some(attributed_to.unwrap_or(entity_id)),
    );
}

/// `ItemFrame.dropItem(level, causedBy)` (`ItemFrame`): the break
/// sound, the frame and framed-item drops, then `BLOCK_CHANGE` from `causedBy`.
fn drop_item(server: &mut beichen_state::ServerState, level: LevelId, entity_id: i32, caused_by: Option<i32>) {
    let Some(info) = frame_info(server, entity_id) else { return };
    let key = if info.glow {
        "minecraft:entity.glow_item_frame.break"
    } else {
        "minecraft:entity.item_frame.break"
    };
    crate::entities::broadcast_sound(server, level, key, info.pos, SoundSource::Neutral, 1.0, 1.0);
    drop_frame_contents(server, level, entity_id, caused_by, true);
    game_event(server, level, GameEvent::BLOCK_CHANGE, info.pos, caused_by);
}

/// `ItemFrame.dropItem(level, causedBy, withFrame)` (`ItemFrame`).
/// The framed item leaves the frame first (`setItem(EMPTY)`). A fixed frame
/// drops nothing. `ENTITY_DROPS` off forgets the map only when there is no
/// cause. A creative causer forgets the map and gets no drops. Otherwise the
/// frame item (`withFrame`) spawns, and the framed item spawns under
/// `dropChance`, after the map forgets the frame.
fn drop_frame_contents(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    entity_id: i32,
    caused_by: Option<i32>,
    with_frame: bool,
) {
    let Some(info) = frame_info(server, entity_id) else { return };
    if info.fixed {
        return;
    }
    if let Some(e) = server.entity_of_mut(entity_id) {
        let before = e.meta_value_at(9);
        if let EntData::ItemFrame { item, .. } = &mut e.data {
            *item = None;
        }
        e.push_meta_if_changed(9, before);
    }
    // `ItemFrame.dropItem`'s `setItem(ItemStack.EMPTY)` (`ItemFrame`) updates neighbours.
    output_signal_changed(server, entity_id);
    if !gamerules::get_bool(&server.core().gamerules, gamerules::rules::ENTITY_DROPS) {
        if caused_by.is_none() {
            remove_framed_map(server, info.item.as_ref(), info.block_pos, entity_id);
        }
        return;
    }
    if caused_by
        .and_then(|id| server.players().players.get(&id))
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
    {
        remove_framed_map(server, info.item.as_ref(), info.block_pos, entity_id);
        return;
    }
    if with_frame {
        spawn_at_location(
            server,
            level,
            info.pos,
            info.facing,
            frame_item_stack(info.glow, info.custom_name.as_ref()),
        );
    }
    if let Some(stack) = info.item {
        remove_framed_map(server, Some(&stack), info.block_pos, entity_id);
        if server.game_rng().next_f32() < info.drop_chance {
            spawn_at_location(server, level, info.pos, info.facing, stack);
        }
    }
}

/// `getFrameItemStack` (`ItemFrame`) plus the custom name of
/// `getFrameItemStackWithData` (`ItemFrame`).
fn frame_item_stack(glow: bool, custom_name: Option<&mc_protocol::Text>) -> ItemStack {
    named_item_stack(
        if glow { "minecraft:glow_item_frame" } else { "minecraft:item_frame" },
        custom_name,
    )
}

/// A stack of `item_name` whose `CUSTOM_NAME` comes from `getCustomName()`, so
/// a nameless entity drops without the component.
pub fn named_item_stack(item_name: &str, custom_name: Option<&mc_protocol::Text>) -> ItemStack {
    let mut stack = ItemStack {
        item: mc_data::item::Item::from_name(item_name).unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    };
    if let Some(name) = custom_name {
        stack.patch.set(mc_data::components::CUSTOM_NAME,
            mc_protocol::item::DataComponent::Component(Box::new(name.clone())),
        );
    }
    stack
}

/// `HangingEntity.spawnAtLocation(level, itemStack, yOffs)` (`HangingEntity`)
/// with `yOffs` 0: the drop spawns 0.15 out from the wall along the facing
/// (`x + stepX * 0.15F`, `z + stepZ * 0.15F`) and gets the default pickup delay
/// (`ItemEntity.setDefaultPickUpDelay`, the 10 of `spawn_item_entity_exact`).
fn spawn_at_location(server: &mut beichen_state::ServerState, level: LevelId, pos: Vec3, facing: u8, stack: ItemStack) {
    let (step_x, _, step_z) = beichen_world::blocks::dir::step(facing);
    // `getStepX() * 0.15F` is a float product, widened into the double position.
    let at = Vec3::new(
        pos.x + (step_x as f32 * 0.15_f32) as f64,
        pos.y,
        pos.z + (step_z as f32 * 0.15_f32) as f64,
    );
    // `HangingEntity.spawnAtLocation` (`HangingEntity`): `new ItemEntity(...)` (the
    // constructor's own velocity roll) + `setDefaultPickUpDelay()`.
    crate::entities::spawn_item_ctor(server, level, at, 10, stack);
}

// ---------------------------------------------------------------------------
// Survival tick (`BlockAttachedEntity.tick`)
// ---------------------------------------------------------------------------

/// `BlockAttachedEntity.tick`: every 100 ticks a live
/// entity whose `survives()` went false is discarded and drops.
/// Returns `true` when the entity was removed.
pub fn tick_hanging(server: &mut beichen_state::ServerState, entity_id: i32) -> bool {
    // `Entity.baseTick`'s counter (`Entity`) — `BlockAttachedEntity
    // .tick` runs `super.tick()` first (`BlockAttachedEntity`).
    if let Some(e) = server.entity_of_mut(entity_id) {
        e.bump_tick();
    }
    let (level, interval, info, painting) = {
        let Some(e) = server.entity_of(entity_id) else { return false };
        let Some(info) = HangingInfo::of(&e.data) else { return false };
        (e.level, e.check_interval, info, !matches!(e.data, EntData::ItemFrame { .. }))
    };
    // `if (this.checkInterval++ == 100) { this.checkInterval = 0; … }`
    let next = interval + 1;
    if interval != 100 {
        if let Some(e) = server.entity_of_mut(entity_id) {
            e.check_interval = next;
        }
        return false;
    }
    if let Some(e) = server.entity_of_mut(entity_id) {
        e.check_interval = 0;
    }
    if survives_info(server, level, &info, Some(entity_id)) {
        return false;
    }
    // `discard()` (`BlockAttachedEntity`): no `kill`, so no `ENTITY_DIE`
    // and no `onKilled` framed-map removal.
    if let Some(e) = server.entity_of_mut(entity_id) {
        e.removed = true;
    }
    if !painting {
        // `dropItem(level, null)` (`BlockAttachedEntity`, `ItemFrame`).
        drop_item(server, level, entity_id, None);
        return true;
    }
    // `Painting.dropItem(level, null)` (`BlockAttachedEntity`): only the
    // painting item, carrying the custom name.
    let custom_name = server.entity_of(entity_id).and_then(|e| e.custom_name.clone());
    painting_drop(server, level, center_of(&box_of_info(&info)), info.facing, None, custom_name.as_deref());
    true
}
