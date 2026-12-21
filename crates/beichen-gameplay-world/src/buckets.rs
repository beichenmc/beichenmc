//! OWNER: bucket use (`BucketItem.use` / `BucketPickup`) — raycast to a
//! block or fluid source, then `world::fluid::{waterlog_container, fill_source,
//! pickup_fluid}`; and the mob buckets' release (`MobBucketItem`).
//!
//! Vanilla anchors (26.2, `vanilla-reference`):
//! - `use`: `getPlayerPOVHitResult` (`Item`) with
//!   `getFluidContext`: `SOURCE_ONLY` for an empty bucket, `NONE`
//!   for a full one. A miss or a non-block hit is PASS; a block hit that fails
//!   `mayInteract && mayUseItemAt` is FAIL. Neither changes state.
//! - Full bucket: `emptyContents` on `placePos`: the clicked
//!   cell for a water bucket on a `LiquidBlockContainer`, else the cell on the
//!   clicked face.
//! - Empty bucket: `BucketPickup.pickupBlock` on the clicked cell.
//! - Reach = `block_interaction_range` (`Player.blockInteractionRange`).
//! - Only the `ServerboundUseItemPacket` acts on a bucket: the
//!   `ServerboundUseItemOnPacket` the client sends first PASSes for it
//!   (`Item.useOn`, Item) and `handle_use_item_on` leaves it alone.
//!
//! Mob buckets (`MobBucketItem`, B5 S03): `getFluidContext` is always
//! `NONE`; `emptyContents` is the water path for a water content
//!  or nothing for the empty-content sulfur cube bucket; the
//! `playEmptySound` override plays the mob's `emptySound` at NEUTRAL
//! `checkExtraContent` releases the mob at `placePos` with
//! the stack's `BUCKET_ENTITY_DATA` (`spawn`).

use crate::host::WorldOps as _;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_worldgen::mth;

use beichen_player::entity::living::MobData;
use beichen_player::entity::store::EntData;
use crate::entities;
use beichen_state::level::LevelId;
use beichen_world::fluid::{self, FluidKind};
use beichen_world::LevelAccess as _;
use beichen_player::conn::ConnExt;
use beichen_state::entity_util::InteractionResult;
use beichen_state::misc_state::SoundSource;

/// Held-use bucket items (`minecraft:bucket` + the filled variants).
/// Milk is a consumable, not a bucket (handled by `items.rs`).
pub fn is_bucket_item(name: &str) -> bool {
    matches!(
        name,
        "minecraft:bucket"
            | "minecraft:water_bucket"
            | "minecraft:lava_bucket"
            | "minecraft:powder_snow_bucket"
            | "minecraft:cod_bucket"
            | "minecraft:salmon_bucket"
            | "minecraft:pufferfish_bucket"
            | "minecraft:tropical_fish_bucket"
            | "minecraft:axolotl_bucket"
            | "minecraft:tadpole_bucket"
            | "minecraft:sulfur_cube_bucket"
    )
}

/// Filled bucket item → the fluid it carries (`BucketItem.content`).
fn bucket_fluid(name: &str) -> Option<FluidKind> {
    Some(match name {
        "minecraft:water_bucket" => FluidKind::WATER,
        "minecraft:lava_bucket" => FluidKind::LAVA,
        _ => return None,
    })
}

/// `MobBucketItem` → the bucketable entity it releases
/// (`Items`: `PUFFERFISH_BUCKET` … `TADPOLE_BUCKET`,
/// `SULFUR_CUBE_BUCKET`). The sulfur cube bucket has empty fluid content
/// (`MobBucketItem.emptyContents`, `MobBucketItem`).
fn mob_bucket_entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "minecraft:cod_bucket" => "minecraft:cod",
        "minecraft:salmon_bucket" => "minecraft:salmon",
        "minecraft:pufferfish_bucket" => "minecraft:pufferfish",
        "minecraft:tropical_fish_bucket" => "minecraft:tropical_fish",
        "minecraft:axolotl_bucket" => "minecraft:axolotl",
        "minecraft:tadpole_bucket" => "minecraft:tadpole",
        "minecraft:sulfur_cube_bucket" => "minecraft:sulfur_cube",
        _ => return None,
    })
}

/// `Entity.calculateViewVector(xRot, yRot)` (`Entity`): float
/// math on the vanilla `Mth` sin/cos table (`mc_worldgen::mth`), the direction
/// `getPlayerPOVHitResult` scales by the reach (`Item`).
pub fn view_vector(x_rot: f32, y_rot: f32) -> (f64, f64, f64) {
    let real_x = x_rot * 0.017453292_f32;
    let real_y = -y_rot * 0.017453292_f32;
    let y_cos = mth::cos(real_y as f64);
    let y_sin = mth::sin(real_y as f64);
    let x_cos = mth::cos(real_x as f64);
    let x_sin = mth::sin(real_x as f64);
    ((y_sin * x_cos) as f64, (-x_sin) as f64, (y_cos * x_cos) as f64)
}

/// `BucketItem.use` (BucketItem): `getPlayerPOVHitResult`, then
/// fill or pickup. Returns the vanilla `InteractionResult`; `items.rs` swings for it.
pub fn use_bucket(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: ItemStack) -> InteractionResult {
    use beichen_state::replay::actions::{self, BlockActionKind::Bucket};
    let name = stack.item.name();
    let (pos, y_rot, x_rot, reach, gamemode, eye_h) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return InteractionResult::Pass };
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.attributes.value("block_interaction_range"),
            p.gamemode,
            // `Player.getEyePosition()` — pose-aware (`Entity.getEyeHeight(pose)`,
            // `Avatar.POSE_DIMENSIONS`): a sneaking player's ray starts at
            // 1.27, not 1.62, and hits faces the standing ray misses.
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let eye = Vec3::new(pos.x, pos.y + eye_h, pos.z);
    let (dx, dy, dz) = view_vector(x_rot, y_rot);
    let to = Vec3::new(eye.x + dx * reach, eye.y + dy * reach, eye.z + dz * reach);
    // `getFluidContext` (BucketItem; MobBucketItem is
    // always NONE): a full bucket, mob buckets included, ignores fluids.
    let mob = mob_bucket_entity(name);
    let fluid_mode = if bucket_fluid(name).is_some() || mob.is_some() {
        mc_physics::FluidMode::None
    } else {
        mc_physics::FluidMode::SourceOnly
    };
    let blk_level = server.player_level(eid);
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(blk_level).world };
    let Some(hit) = mc_physics::clip_blocks(eye, to, &getter, mc_physics::ShapeMode::Outline, fluid_mode)
    else {
        return InteractionResult::Pass; // MISS (BucketItem).
    };

    // `BucketItem.use` (BucketItem): `level.mayInteract(player, pos) &&
    // player.mayUseItemAt(directionOffsetPos, direction, itemStack)`, else FAIL. `mayInteract` is
    // always true (Level). `mayUseItemAt` (Player) is `mayBuild`, or the
    // bucket's `can_place_on` matching the block the click hit (`directionOffsetPos` steps back to
    // `hit.pos`), so an adventure bucket works only where its predicate allows.
    if !crate::adventure::may_use_item_at(server, eid, &stack, hit.pos) {
        return InteractionResult::Fail; // mayUseItemAt false (BucketItem).
    }
    // `BucketItem.use` (BucketItem): a fill needs `level.mayInteract(player, pos)`, false for a block outside
    // the world border (`ServerLevel`). An empty bucket's pickup has no such gate.
    if (bucket_fluid(name).is_some() || mob.is_some()) && !server.level(blk_level).border.is_within(hit.pos) {
        return InteractionResult::Fail;
    }
    let creative = gamemode == beichen_player::GAMEMODE_CREATIVE;
    let sneaking = server.players().players.get(&eid).map(|p| p.input_shift).unwrap_or(false);
    let clicked = (hit.pos, hit.face);

    // `SolidBucketItem` is a `BlockItem`, not a `BucketItem`
    // (`Items`): its block-click placement runs through
    // `BlockItem.useOn` (`SolidBucketItem.useOn`, `SolidBucketItem`),
    // and `Item.use` (this entry) default-PASSes (`Item`).
    if name == "minecraft:powder_snow_bucket" {
        return InteractionResult::Pass; // Item.use default (Item).
    }

    if let Some(entity) = mob {
        // `MobBucketItem.emptyContents` → `BucketItem.emptyContents` for the
        // water content (`MobBucketItem`), then `checkExtraContent`
        // releases the mob at `placePos` (`MobBucketItem`).
        // `sulfur_cube_bucket` has `Fluids.EMPTY` (`Items`): it
        // places NO water and only plays its sound + spawns the sulfur cube.
        let clicked_state = server.level(blk_level).world.block_state(hit.pos);
        if entity == "minecraft:sulfur_cube" {
            let place_pos = step_dir(hit.pos, hit.face);
            if !server.level(blk_level).border.is_within(place_pos) {
                return InteractionResult::Fail;
            }
            entities::broadcast_sound_except(
                server,
                blk_level,
                eid,
                beichen_state::entity_util::water_bucket_empty_sound(name),
                center(place_pos),
                SoundSource::Neutral,
                1.0,
                1.0,
            );
            spawn_from_bucket(server, blk_level, entity, place_pos, &stack);
            server.level_ctx(blk_level).game_event_at(
                beichen_world::game_event::GameEvent::ENTITY_PLACE,
                place_pos,
                beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
            );
            actions::block(server, eid, place_pos, 0, Bucket {
                hand, sound: beichen_state::entity_util::water_bucket_empty_sound(name),
            });
            replace_bucket(server, eid, hand, "minecraft:bucket", creative);
            return InteractionResult::Success;
        }
        let place_pos = if fluid::is_liquid_block_container(clicked_state) {
            hit.pos
        } else {
            step_dir(hit.pos, hit.face)
        };
        let Some(target) = fill_target(server, blk_level, FluidKind::WATER, place_pos, Some(clicked), sneaking)
        else {
            return InteractionResult::Fail; // `emptyContents` false → FAIL, bucket kept.
        };
        if !server.level(blk_level).border.is_within(target) {
            return InteractionResult::Fail;
        }
        let sound = EmptySound {
            key: beichen_state::entity_util::water_bucket_empty_sound(name),
            // `MobBucketItem.playEmptySound` (`MobBucketItem`).
            source: SoundSource::Neutral,
            user: Some(eid),
            level: blk_level,
        };
        if !empty_contents(server, eid, hand, blk_level, FluidKind::WATER, target, creative, sound) {
            return InteractionResult::Fail;
        }
        spawn_from_bucket(server, blk_level, entity, place_pos, &stack);
        return InteractionResult::Success; // BucketItem.
    }

    if let Some(fluid) = bucket_fluid(name) {
        // `placePos` (BucketItem): the clicked cell itself for a water
        // bucket on a `LiquidBlockContainer`, else the cell on the clicked face.
        let clicked_state = server.level(blk_level).world.block_state(hit.pos);
        let place_pos = if fluid.is_water() && fluid::is_liquid_block_container(clicked_state) {
            hit.pos
        } else {
            step_dir(hit.pos, hit.face)
        };
        // `emptyContents` returns false when no cell takes the fluid: FAIL, bucket kept.
        let Some(target) = fill_target(server, blk_level, fluid, place_pos, Some(clicked), sneaking) else {
            return InteractionResult::Fail;
        };
        if !server.level(blk_level).border.is_within(target) {
            return InteractionResult::Fail;
        }
        let sound = EmptySound::fluid(fluid, Some(eid), blk_level);
        if empty_contents(server, eid, hand, blk_level, fluid, target, creative, sound) {
            // `BucketItem.use` → `PLACED_BLOCK.trigger(serverPlayer, placePos, itemStack)`
            // (`BucketItem`), with `placePos`, not the cell `emptyContents` recursed to.
            crate::advancements::used_on_block(
                server,
                eid,
                mc_advancements::TriggerKind::PlacedBlock,
                place_pos,
                &stack,
            );
            return InteractionResult::Success; // BucketItem.
        }
        return InteractionResult::Fail; // BucketItem.
    }

    // Empty bucket → `BucketPickup.pickupBlock` on the clicked cell.
    let picked = fluid::pickup_fluid(&mut server.level_ctx(blk_level), hit.pos);
    if let Some(kind) = picked {
        let item = match kind {
            FluidKind::WATER => "minecraft:water_bucket",
            FluidKind::LAVA => "minecraft:lava_bucket",
            _ => "minecraft:bucket",
        };
        // `BucketItem.use`'s pickup arm:
        // `bucketPickupBlock.getPickupSound().ifPresent(s -> player.playSound(s,
        // 1.0F, 1.0F))`. The sound is the FLUID's (`LiquidBlock.getPickupSound`
        // → `LavaFluid.getPickupSound` = `BUCKET_FILL_LAVA`;
        // `WaterFluid` = `BUCKET_FILL`), and `Player.playSound`
        // (`Player`) is `level().playSound(this, …)` — `except =
        // this` — at `getSoundSource()` = PLAYERS (7). We sent the water sound
        // for lava too, and broadcast it to the actor with source 5 (HOSTILE).
        let fill = match kind {
            FluidKind::LAVA => "minecraft:item.bucket.fill_lava",
            _ => "minecraft:item.bucket.fill",
        };
        entities::broadcast_sound_except(server, blk_level, eid, fill, center(hit.pos), SoundSource::Players, 1.0, 1.0);
        actions::block(server, eid, hit.pos, 0, Bucket { hand, sound: fill });
        // `level.gameEvent(player, GameEvent.FLUID_PICKUP, pos)`
        // (`BucketItem`) — after the fill sound and before the
        // bucket swap.
        server.level_ctx(blk_level).game_event_at(
            beichen_world::game_event::GameEvent::FLUID_PICKUP,
            hit.pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        crate::cauldron::create_filled_result(server, eid, hand, ItemStack {
            item: mc_data::item::Item::from_name(item).expect("bucket pickup item"),
            count: 1,
            patch: Default::default(),
        });
        crate::inventory::broadcast_full(server, eid);
        filled_bucket_taken(server, eid, item);
        return InteractionResult::Success; // BucketItem.
    } else if let Some(was) = pickup_powder_snow(server, blk_level, hit.pos) {
        actions::block(server, eid, hit.pos, was.0, Bucket { hand, sound: "minecraft:item.bucket.fill_powder_snow" });
        // `PowderSnowBlock.getPickupSound` is
        // `BUCKET_FILL_POWDER_SNOW`, played through the same
        // `player.playSound(s, 1.0F, 1.0F)` (`BucketItem`): source
        // PLAYERS, `except = the player`.
        entities::broadcast_sound_except(
            server,
            blk_level,
            eid,
            "minecraft:item.bucket.fill_powder_snow",
            center(hit.pos),
            SoundSource::Players,
            1.0,
            1.0,
        );
        // `PowderSnowBlock.pickupBlock` (`PowderSnowBlock`) goes
        // through `BucketItem.use`'s shared `BucketPickup` arm, so the same
        // `level.gameEvent(player, FLUID_PICKUP, pos)` follows
        // (`BucketItem`).
        server.level_ctx(blk_level).game_event_at(
            beichen_world::game_event::GameEvent::FLUID_PICKUP,
            hit.pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        crate::cauldron::create_filled_result(server, eid, hand, ItemStack {
            item: mc_data::item::Item::from_name("minecraft:powder_snow_bucket").expect("powder snow bucket"),
            count: 1,
            patch: Default::default(),
        });
        crate::inventory::broadcast_full(server, eid);
        filled_bucket_taken(server, eid, "minecraft:powder_snow_bucket");
        return InteractionResult::Success; // BucketItem.
    }
    InteractionResult::Fail // BucketPickup yields no content: FAIL (BucketItem).
}

/// Solid bucket pickup for players and dispensers. Only the player plays a fill sound.
pub(super) fn pickup_powder_snow(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: BlockPos,
) -> Option<mc_data::block::BlockState> {
    use beichen_world::update::flags;
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:powder_snow" {
        return None;
    }
    server.set_block(level, pos, mc_data::block::BlockState::AIR, flags::UPDATE_ALL | flags::UPDATE_IMMEDIATE);
    server.broadcast_level_event_at(level, 2001, pos, state.0 as i32);
    Some(state)
}

/// `BucketItem.emptyContents` cell choice (BucketItem). `clicked`
/// is `Some` for a block hit (`hitResult != null`): then sneaking refuses an
/// in-place fill (`!shiftKeyDown || hitResult == null`), and a refused cell
/// recurses once to the face-adjacent cell with no hit (BucketItem).
pub fn fill_target(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    fluid: FluidKind,
    pos: BlockPos,
    clicked: Option<(BlockPos, mc_physics::Face)>,
    sneaking: bool,
) -> Option<BlockPos> {
    let state = server.level(level).world.block_state(pos);
    // `BlockState.canBeReplaced(content)` (BucketItem): the default
    // is `replaceable || !isSolid`, with the End portal/gateway false overrides.
    let may_replace = fluid::block_can_be_replaced_by(state, fluid);
    // `placeLiquid` = mayReplace || `LiquidBlockContainer.canPlaceLiquid`
    // (BucketItem); `SimpleWaterloggedBlock.canPlaceLiquid` is
    // `type == WATER`, independent of the waterlogged state.
    let place_liquid = may_replace || fluid::can_place_liquid(state, fluid);
    let shift_gate_open = !sneaking || clicked.is_none();
    if state.is_air() || (place_liquid && shift_gate_open) {
        return Some(pos);
    }
    let (hit_pos, face) = clicked?;
    fill_target(server, level, fluid, step_dir(hit_pos, face), None, sneaking)
}

/// The `playEmptySound` of an emptied bucket: `BucketItem.playEmptySound`
/// (BucketItem) at `SoundSource.BLOCKS` for a fluid, or a mob
/// bucket's `emptySound` at `SoundSource.NEUTRAL` (`MobBucketItem.playEmptySound`,
/// ).
#[derive(Clone, Copy)]
pub struct EmptySound {
    pub key: &'static str,
    /// `SoundSource` of the call site (`Blocks` for a fluid, `Neutral` for a
    /// mob bucket, `MobBucketItem`).
    pub source: SoundSource,
    /// The emptying entity (`BucketItem.playEmptySound`'s `user`,
    /// `BucketItem`) and the level the event posts in.
    pub user: Option<i32>,
    pub level: LevelId,
}

impl EmptySound {
    pub fn fluid(fluid: FluidKind, user: Option<i32>, level: LevelId) -> Self {
        let key = if fluid.is_lava() { "minecraft:item.bucket.empty_lava" } else { "minecraft:item.bucket.empty" };
        Self { key, source: SoundSource::Blocks, user, level }
    }
}

/// The effect of `emptyContents` once the cell is chosen (BucketItem:
/// 123-150). A water source evaporates where water evaporates. A
/// water bucket on a waterlogging container is spent there whether or not the
/// container took the water (the `placeLiquid` result is ignored, so an
/// already-waterlogged slab just swallows the bucket). Otherwise the source
/// replaces the cell, or the bucket is kept when `setBlock` refuses.
/// Returns whether the bucket was emptied (the `emptyContents` boolean).
fn empty_contents(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    level: beichen_state::level::LevelId,
    fluid: FluidKind,
    target: BlockPos,
    creative: bool,
    sound: EmptySound,
) -> bool {
    if !empty_fluid_world(server, level, Some(eid), fluid, target, sound) {
        return false;
    }
    let key = if fluid.is_water() && server.level(level).spec.water_evaporates {
        "minecraft:block.fire.extinguish"
    } else {
        sound.key
    };
    beichen_state::replay::actions::block(
        server, eid, target, 0, beichen_state::replay::actions::BlockActionKind::Bucket { hand, sound: key },
    );
    replace_bucket(server, eid, hand, "minecraft:bucket", creative);
    true
}

/// `BucketItem.emptyContents` (`BucketItem`), world half: the evaporation, the liquid container
/// and the `setBlock` paths, with their sound and event. `user` is the emptying player (`None` for a
/// dispenser, `DispenseItemBehavior`, which passes `null` as the user). Returns false when the
/// target refuses the fluid, which keeps the bucket. The caller swaps the bucket.
pub fn empty_fluid_world(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    user: Option<i32>,
    fluid: FluidKind,
    target: BlockPos,
    sound: EmptySound,
) -> bool {
    let water_evaporates = {
        let lvl = server.level(level);
        lvl.fluid_regions
            .rules_at(target)
            .map_or(lvl.spec.water_evaporates, |r| r.evaporate_water)
    };
    if fluid.is_water() && water_evaporates {
        // `SoundEvents.FIRE_EXTINGUISH` 0.5 volume, pitch
        // `2.6 + (r - r) * 0.8` (`BucketItem`), then the eight
        // `LARGE_SMOKE` particles 26.3 sends from the server
        // (`BucketItem`).
        let pitch = {
            let mut rng = server.game_rng();
            2.6 + (rng.next_f64() - rng.next_f64()) * 0.8
        };
        // `level.playSound(user, pos, FIRE_EXTINGUISH, SoundSource.BLOCKS,
        // 0.5F, pitch)` (`BucketItem`) — `user` is the excluded
        // listener, so the actor's own client plays it locally.
        match user {
            Some(eid) => entities::broadcast_sound_except(
                server,
                level,
                eid,
                "minecraft:block.fire.extinguish",
                center(target),
                SoundSource::Hostile,
                0.5,
                pitch as f32,
            ),
            None => entities::broadcast_sound(server, level, "minecraft:block.fire.extinguish", center(target), SoundSource::Hostile, 0.5, pitch as f32),
        }
        // `serverLevel.sendParticles(ParticleTypes.LARGE_SMOKE, x, y, z, 8,
        // 1.0, 1.0, 1.0, 0.0, RandomizationType.ALTERNATIVE)`
        // (`BucketItem`): new in 26.3 — 26.2 called
        // `level.addParticle` in a client-side loop instead, so a server never
        // sent the burst. The origin is the block corner (`pos.getX()` as a
        // double), the count 8 over a 1×1×1 box and the ALTERNATIVE
        // randomization type.
        {
            use mc_protocol::Encode;
            use mc_protocol::packets::play_clientbound_world as wp;
            let mut body = Vec::with_capacity(64);
            wp::LevelParticles {
                randomization: wp::PARTICLE_RANDOMIZATION_ALTERNATIVE,
                ..wp::LevelParticles::uniform(
                    mc_protocol::metadata::ParticleOptions::named(
                        "minecraft:large_smoke",
                        mc_protocol::metadata::ParticleData::None,
                    ),
                    target.x as f64,
                    target.y as f64,
                    target.z as f64,
                    (1.0, 1.0, 1.0),
                    0.0,
                    8,
                )
            }
            .encode(&mut body);
            let bytes = bytes::Bytes::from(body);
            for p in server.players().players.values() {
                if p.level != level || user.is_some_and(|actor| p.hides_entity(actor)) {
                    continue;
                }
                let (dx, dy, dz) = (p.pos.x - target.x as f64, p.pos.y - target.y as f64, p.pos.z - target.z as f64);
                if dx * dx + dy * dy + dz * dz <= 32.0 * 32.0 {
                    p.conn.send_shared(wp::LevelParticles::ID, bytes.clone());
                }
            }
        }
        return true;
    }
    let target_state = server.level(level).world.block_state(target);
    if fluid.is_water() && fluid::is_liquid_block_container(target_state) {
        if fluid::can_place_liquid(target_state, fluid) {
            fluid::waterlog_container(&mut server.level_ctx(level), target);
        }
        play_empty_sound(server, sound, target);
        return true;
    }
    if !fluid::fill_source(&mut server.level_ctx(level), target, fluid) {
        return false; // `setBlock` refused: the bucket is kept (BucketItem).
    }
    play_empty_sound(server, sound, target);
    true
}

/// `BucketItem.playEmptySound` / `MobBucketItem.playEmptySound`
/// (BucketItem, MobBucketItem): the sound and then
/// `level.gameEvent(user, GameEvent.FLUID_PLACE, pos)`.
fn play_empty_sound(server: &mut beichen_state::ServerState, sound: EmptySound, pos: BlockPos) {
    // `Level.playSound(user, pos, soundEvent, BLOCKS, 1.0F, 1.0F)` — `user` is
    // the `except` argument, so the emptying player does NOT get the packet
    // (their own client plays it locally). Broadcasting to everyone put an
    // extra `item.bucket.empty_lava` on the actor's wire, which is the extra
    // sound packet_diff `bucket` reported next to the missing burn.
    match sound.user {
        Some(user) => entities::broadcast_sound_except(server, sound.level, user, sound.key, center(pos), sound.source, 1.0, 1.0),
        None => entities::broadcast_sound(server, sound.level, sound.key, center(pos), sound.source, 1.0, 1.0),
    }
    // `BucketItem` — `user` is the emptying living entity (a player
    // for the item path, `None` for a dispenser).
    let user = sound.user;
    let level = sound.level;
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::FLUID_PLACE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(user),
    );
}

/// `MobBucketItem.spawn` (MobBucketItem): `EntityType.create` at
/// the block with `createDefaultStackConfig` (the stack's `CUSTOM_NAME`,
/// `EntityType`), then `Bucketable.loadFromBucketTag(BUCKET_ENTITY_DATA)`
/// and `setFromBucket(true)`, then `addFreshEntityWithPassengers`. The
/// `create(..., tryMoveDown = true, ...)` `getYOffset` (`EntityType`)
/// drops the feet onto the floor inside the cell (spawnPos.y on a flat floor)
/// at the cell centre; the port spawns there directly and physics settles the
/// rest. `mob.playAmbientSound()` (`MobBucketItem`) runs after the
/// bucket tag and implicit components are applied, through the shared override-aware entry point.
pub fn spawn_from_bucket(server: &mut beichen_state::ServerState, level: LevelId, entity: &'static str, pos: BlockPos, stack: &ItemStack) {
    let Some(mut mob) = MobData::new(entity) else { return };
    server.register_mob_goals(&mut mob);
    match &mut mob.variant {
        beichen_player::entity::living::MobVariant::Cod { from_bucket, .. }
        | beichen_player::entity::living::MobVariant::Salmon { from_bucket, .. }
        | beichen_player::entity::living::MobVariant::TropicalFish { from_bucket, .. }
        | beichen_player::entity::living::MobVariant::Pufferfish { from_bucket, .. }
        | beichen_player::entity::living::MobVariant::Axolotl { from_bucket, .. }
        | beichen_player::entity::living::MobVariant::SulfurCube { from_bucket, .. } => {
            *from_bucket = true;
        }
        _ => {}
    }
    let (_, h) = mob.dims();
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + h as f64 / 2.0, pos.z as f64 + 0.5);
    let eid = entities::spawn_entity(
        server,
        level,
        EntData::Mob(Box::new(mob)),
        center,
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    // `EntityType.create` (`EntityType`) runs
    // `mob.finalizeSpawn(...)` before the post-spawn config (the bucket tag
    // load below) — `SulfurCube.setSpawnSize` (`SulfurCube`)
    // derives the size from `isBaby()` here (the tag's `age` arrives later,
    // as in vanilla).
    server.finalize_mob_spawn_at(level, eid, pos, "bucket");
    if let Some(DataComponent::Component(name)) = stack.patch.get(mc_data::components::CUSTOM_NAME)
        && let Some(e) = server.entity_of_mut(eid)
    {
        e.custom_name = Some(Box::new((**name).clone()));
    }
    // `Axolotl/Salmon/TropicalFish/SulfurCube.applyImplicitComponents` +
    // `Bucketable.loadFromBucketTag`: delegated to host (`WorldHost::load_mob_from_bucket`).
    server.load_mob_from_bucket(eid, stack);
    server.play_mob_ambient_sound(eid);
}

/// `BlockPos.relative(face)` — `Face` ordinal → step.
fn step_dir(pos: BlockPos, face: mc_physics::Face) -> BlockPos {
    use mc_physics::Face as F;
    match face {
        F::Down => BlockPos::new(pos.x, pos.y - 1, pos.z),
        F::Up => BlockPos::new(pos.x, pos.y + 1, pos.z),
        F::North => BlockPos::new(pos.x, pos.y, pos.z - 1),
        F::South => BlockPos::new(pos.x, pos.y, pos.z + 1),
        F::West => BlockPos::new(pos.x - 1, pos.y, pos.z),
        F::East => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

fn center(p: BlockPos) -> Vec3 {
    Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5)
}

/// `ItemUtils.createFilledResult` → `getEmptySuccessItem` (BucketItem:
/// 99-101): survival swaps the used stack for an empty bucket or the filled
/// result; creative keeps the stack.
pub fn replace_bucket(server: &mut beichen_state::ServerState, eid: i32, hand: u8, item_name: &str, creative: bool) {
    if !creative {
        replace_with(server, eid, hand, item_name);
    }
}

/// Swap the used slot to `item_name` (survival `ItemStack` transform —
/// `BucketItem` replaces rather than decrements) and push it the way vanilla
/// pushes a use-item transform.
///
/// `ServerPlayerGameMode.useItem` (`ServerPlayerGameMode`) does
/// `player.setItemInHand(hand, resultStack)` and then, because a bucket use is
/// never a "using" item, `player.inventoryMenu.sendAllDataToRemote()`: the swap
/// reaches the client as ONE `ClientboundContainerSetContentPacket` and the
/// remotes are forced to it, so the next tick's `broadcastChanges` finds nothing
/// to send. Marking the slot dirty instead shipped a `set_slot` on the next
/// inventory diff and no content packet — the packet_diff `bucket` step read
/// `set_slot` extra against the oracle's `window_items`.
pub fn replace_with(server: &mut beichen_state::ServerState, eid: i32, hand: u8, item_name: &str) {
    let Some(item) = mc_data::item::Item::from_name(item_name) else { return };
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
    p.inventory.slots[flat] = mc_protocol::item::Slot(Some(ItemStack {
        item,
        count: 1,
        patch: Default::default(),
    }));
    p.inventory.dirty.insert(flat);
    p.equipment_dirty = true;
    // `ServerPlayerGameMode.useItem` sends a full reconciliation after a
    // transformed instant use (`ServerPlayerGameMode`).
    crate::inventory::broadcast_full(server, eid);
}

/// `BucketItem.use` pickup → `FILLED_BUCKET.trigger(player, taken)` (`BucketItem`), with
/// `taken` the filled bucket the player now holds (`createFilledResult`).
fn filled_bucket_taken(server: &mut beichen_state::ServerState, eid: i32, item: &str) {
    if let Some(id) = mc_data::item::Item::from_name(item) {
        let taken = ItemStack { item: id, count: 1, patch: Default::default() };
        crate::advancements::filled_bucket(server, eid, &taken);
    }
}
