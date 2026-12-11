//! Brushable host — `BrushItem` (`BrushItem`, 26.2)
//! over the suspicious-block entity in `beichen_world::brushable`
//! (`BrushableBlockEntity`).
//!
//! - `useOn` (`BrushItem`): a block hit starts the 200-tick use; the
//!   click is `CONSUME` whether or not the ray hit a block.
//! - `onUseTick`, once per use tick with the ticks left before the
//!   decrement (`LivingEntity.updateUsingItem`, `LivingEntity`):
//!   a miss ends the use (`releaseUsingItem`); on the beat `timeElapsed % 10 == 5`
//!   the brush sound plays for everyone but the brusher, and the entity brushes.
//!   A completed brush spends one durability point.
//! - completion (`BrushableBlockEntity.brushingCompleted`): the buried
//!   item drops, `levelEvent 3008`, the block becomes its `turnsInto`.
//!
//! Omitted: the dust particles (`spawnDustParticles`) are client-only,
//! because `ServerLevel` inherits the empty `Level.addParticle`
//! (`Level`). The entity pass of `ProjectileUtil.getHitResultOnViewVector` is
//! ported (`block_hit`): a pickable entity on the view ray nearer than the block turns the hit
//! into an ENTITY and the brush PASSes. `CriteriaTriggers.GENERATE_LOOT` fires for a `ServerPlayer`
//! brusher on the first unpack (`BrushableBlockEntity`, `advancements::generate_loot`).
//! `BrushableBlockEntity.brushCompletedSound` has no caller in 26.2.
//!
//! Loot seed: a non-zero `LootTableSeed` rolls on `RandomSource.create(seed)`
//! (`LootContext`) through [`VanillaRng`], so the draw sequence is
//! vanilla's. A zero seed rolls on the server's game stream; vanilla takes the
//! table's `random_sequence` there (`LootContext`), which the port
//! does not model.

use crate::host::WorldOps as _;

use beichen_world::blocks::dir;
use mc_data::math::Aabb;
use mc_physics::AabbExt;
use beichen_world::brushable::{self, BrushOutcome, Brushable, TICK_DELAY};
use beichen_world::LevelAccess as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_combat::health;
use crate::{entities, items};
use beichen_state::misc_state::SoundSource;
use beichen_state::level::LevelId;

/// `BrushItem.getUseDuration` (`BrushItem`).
pub const USE_DURATION: i32 = 200;

/// `SoundSource.BLOCKS` (`SoundSource`, the chiseled-bookshelf source too).
const SOUND_SOURCE_BLOCKS: SoundSource = SoundSource::Blocks;

pub fn is_brush(name: &str) -> bool {
    name == "minecraft:brush"
}

/// `ProjectileUtil.getHitResultOnViewVector(player, CAN_BE_PICKED, reach)` (`ProjectileUtil`,
/// `getHitResult`): the view ray is clipped against blocks (`COLLIDER`, fluids off), then the
/// pickable entities along the clipped segment are tested with the source box expanded towards the
/// ray and inflated by 1. An entity on the segment is the hit, so the brush PASSes (`None`). Otherwise
/// returns the hit cell and the face's 3D data value (the `Direction` `getDirection` gives).
fn block_hit(server: &mut beichen_state::ServerState, eid: i32) -> Option<(BlockPos, u8)> {
    let level = server.player_level(eid);
    let (pos, y_rot, x_rot, reach, eye_h) = {
        let p = server.players_mut().players.get_mut(&eid)?;
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.attributes.value("block_interaction_range"),
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let eye = Vec3::new(pos.x, pos.y + eye_h, pos.z);
    let (dx, dy, dz) = crate::buckets::view_vector(x_rot, y_rot);
    let delta = Vec3::new(dx * reach, dy * reach, dz * reach);
    let to = Vec3::new(eye.x + delta.x, eye.y + delta.y, eye.z + delta.z);
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
    let hit = mc_physics::clip_blocks(eye, to, &getter, mc_physics::ShapeMode::Collider, mc_physics::FluidMode::None);
    let segment_end = hit.as_ref().map_or(to, |h| h.location);
    // `getEntityHitResult` over `source.getBoundingBox().expandTowards(delta).inflate(1.0)`, margin 0.
    let source_box = Aabb::new(pos.x - 0.3, pos.y, pos.z - 0.3, pos.x + 0.3, pos.y + 1.8, pos.z + 0.3)
        .expanded_towards_vec(delta)
        .inflated_uniform(1.0);
    let candidates: Vec<(u64, Aabb)> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && beichen_combat::spectator::is_pickable(server, e.eid))
        .map(|e| (e.eid as u64, crate::vehicle::entity_aabb_of(e.kind, e.pos)))
        .filter(|(_, bb)| bb.intersects(&source_box))
        .collect();
    if mc_physics::entity_hit(eye, segment_end, candidates, 0.0).is_some() {
        return None;
    }
    hit.map(|h| (h.pos, h.face.ordinal()))
}

/// `BrushItem.useOn` (`BrushItem`): `startUsingItem` when the ray hits a
/// block and the player is not already using an item, then `CONSUME`.
pub fn use_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8) -> bool {
    let using = server.players().players.get(&eid).is_some_and(|p| p.use_item_stack.is_some());
    if !using && block_hit(server, eid).is_some() {
        health::start_using_item(server, eid, hand);
    }
    true
}

/// `BrushItem.onUseTick` (`BrushItem`), once per use tick with the
/// ticks left before this tick's decrement.
pub fn use_tick(server: &mut beichen_state::ServerState, eid: i32, ticks_remaining: i32) {
    // `ticksRemaining >= 0 && livingEntity instanceof Player`, else
    // `releaseUsingItem`.
    if ticks_remaining < 0 {
        health::stop_using_item(server, eid);
        return;
    }
    let Some((pos, face)) = block_hit(server, eid) else {
        // `hitResult.getType() != BLOCK` → `releaseUsingItem`.
        health::stop_using_item(server, eid);
        return;
    };
    // `timeElapsed % 10 == 5`.
    let elapsed = USE_DURATION - ticks_remaining + 1;
    if elapsed % 10 != 5 {
        return;
    }
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    // `level.playSound(player, pos, brushSound, BLOCKS)`: everyone but the
    // brusher, volume 1, pitch 1.
    entities::broadcast_sound_except(server, level, eid, brush_sound(state.block().name()), block_center(pos), SOUND_SOURCE_BLOCKS, 1.0, 1.0);
    // `level instanceof ServerLevel && getBlockEntity(pos) instanceof BrushableBlockEntity`.
    if server.level(level).world.brushable(pos).is_none() {
        return;
    }
    brush_entity(server, eid, level, pos, face, state);
}

/// `BrushableBlockEntity.brush` and, on the tenth brush, the
/// `brushingCompleted` it runs, then the brush's durability
/// (`BrushItem`).
fn brush_entity(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, pos: BlockPos, face: u8, state: BlockState) {
    let Some(mut be) = server.level(level).world.brushable(pos).cloned() else { return };
    let game_time = server.level(level).world_ticks.game_time();
    let ctx = match roll_context(server, level, eid, pos) {
        Some(ctx) => ctx,
        None => return,
    };
    let pending_table = be.loot_table().map(str::to_owned);
    let outcome = be.brush(game_time, face, &mut |table: &str, seed: i64| {
        roll_with_hook(server, level, eid, table, seed, &ctx)
    });
    // `BrushableBlockEntity.unpackLootTable`: the first stroke past the cooldown
    // unpacks the pending table, and a `ServerPlayer` brusher gets `GENERATE_LOOT` with it
    // . Fired after the roll (the trigger has no observable side effects) but only when
    // the unpack actually ran.
    if let Some(table) = pending_table {
        if be.loot_table().is_none() {
            crate::advancements::generate_loot(server, eid, &table);
        }
    }
    match outcome {
        BrushOutcome::Cooling => write_back(server, level, pos, be),
        BrushOutcome::Brushed { dusted } => {
            write_back(server, level, pos, be);
            // `scheduleTick(pos, this, 2)` before the stage write.
            server.level_ctx(level).schedule_block_tick(pos, state.block(), TICK_DELAY, 0);
            if let Some(stage) = dusted {
                server.set_block(level, pos, brushable::with_dusted(state, stage), beichen_world::update::flags::UPDATE_ALL);
            }
        }
        BrushOutcome::Completed => {
            // `dropContent`: the hit direction is read before the drop
            // the item splits off `nextInt(21) + 10` and the rest
            // is discarded.
            let hit_dir = be.hit_direction().unwrap_or(dir::UP);
            // `this.item.split(level.getRandom().nextInt(21) + 10)` (`BrushableBlockEntity`).
            let drop = if be.loot_table().is_none() {
                be.take_drop(
                    &mut |_, _| beichen_world::items_nbt::empty_stack(),
                    &mut || server.level_mut(level).world_ticks.random.next_int_bound(21) + 10,
                )
            } else {
                let split = server.level_mut(level).world_ticks.random.next_int_bound(21) + 10;
                be.take_drop(
                    &mut |table: &str, seed: i64| {
                        roll_with_hook(server, level, eid, table, seed, &ctx)
                    },
                    &mut || split,
                )
            };
            write_back(server, level, pos, be);
            if let Some(stack) = drop {
                spawn_drop(server, level, pos, hit_dir, stack);
            }
            // `levelEvent(3008, pos, Block.getId(blockState))`.
            server.broadcast_level_event_at(level, 3008, pos, i32::from(state.0));
            // `level.setBlock(worldPosition, turnsInto.defaultBlockState(), 3)`.
            // The entity is removed by the block-name transition (`sync_be_lists`).
            let turns = mc_data::block::Block::from_name(turns_into(state.block().name()))
                .map(|b| b.default_state())
                .unwrap_or(BlockState::AIR);
            server.set_block(level, pos, turns, beichen_world::update::flags::UPDATE_ALL);
            // `itemStack.hurtAndBreak(1, player, equippedHand)`.
            let hand = server.players().players.get(&eid).map(|p| p.use_item_hand).unwrap_or(0);
            items::hurt_hand(server, eid, hand, 1);
        }
    }
}

/// `BrushableBlockEntity.dropContent`'s `ItemEntity`: one stack at the
/// centre of the cell in front of the hit face, zero velocity, pickup delay 0 (the
/// bare constructor, `ItemEntity`).
fn spawn_drop(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, hit_dir: u8, stack: ItemStack) {
    let (dx, dy, dz) = dir::step(hit_dir);
    let drop_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    // `BrushableBlockEntity`: `xo = dropPos.x + 0.5 * centerRange + halfSize` (centerRange 0.75,
    // halfSize 0.125, so `x + 0.5`), `yo = dropPos.y + 0.5 + ITEM.getHeight() / 2` (0.25 / 2 = 0.125, so
    // `y + 0.625`), then a 5-arg `ItemEntity` with `setDeltaMovement(ZERO)` and pickup delay 0.
    let feet = Vec3::new(drop_pos.x as f64 + 0.5, drop_pos.y as f64 + 0.625, drop_pos.z as f64 + 0.5);
    entities::spawn_item_entity_overwritten(server, level, feet, Vec3::default(), stack, 0);
}

/// What the archaeology roll reads from the breaker (`LootParams`:
/// `TOOL` = the brush, `THIS_ENTITY` = the player, `ORIGIN` = the block centre,
/// `LUCK` = `user.getLuck()`).
struct RollContext {
    brush: ItemStack,
    player_pos: [f64; 3],
    luck: f32,
    origin: [f64; 3],
    tables: std::sync::Arc<mc_loot::LootTables>,
    enchantments: std::sync::Arc<mc_rules::enchant::Enchantments>,
    modifiers: beichen_state::item_modifier_library::ItemModifierLibrary,
    predicates: beichen_state::predicate_library::PredicateLibrary,
    raining: bool,
    thundering: bool,
    day_time: i64,
}

fn roll_context(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    pos: BlockPos,
) -> Option<RollContext> {
    let (brush, player_pos, luck) = {
        let p = server.players_mut().players.get_mut(&eid)?;
        let hand = p.use_item_hand;
        let brush = p.use_item_stack.clone().or_else(|| {
            p.inventory.slots.get(items::hand_slot(p, hand)).and_then(|s| s.0.clone())
        })?;
        (brush, [p.pos.x, p.pos.y, p.pos.z], p.attributes.value("luck") as f32)
    };
    let centre = block_center(pos);
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    Some(RollContext {
        brush,
        player_pos,
        luck,
        origin: [centre.x, centre.y, centre.z],
        tables,
        enchantments,
        modifiers,
        predicates,
        raining,
        thundering,
        day_time,
    })
}

/// `LootRng` over the port's `RandomSource`: `nextFloat()` and `nextInt(bound)`
/// (`RandomSource`), the two draws the archaeology evaluation makes.
pub struct VanillaRng<'a>(pub &'a mut mc_random::RandomSource);

impl mc_loot::LootRng for VanillaRng<'_> {
    fn next_f32(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 { 0 } else { self.0.next_int_bound(bound) }
    }
    fn next_bool(&mut self) -> bool {
        self.0.next_boolean()
    }
}

/// `unpackLootTable` (`BrushableBlockEntity`): the archaeology table
/// rolled with the `ARCHAEOLOGY` context, passed through `EventKind::Loot`
/// (`on_loot_with_host`), keeping the first stack.
fn roll_with_hook(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    eid: i32,
    table: &str,
    seed: i64,
    ctx: &RollContext,
) -> ItemStack {
    let empty = beichen_world::items_nbt::empty_stack();
    let Some(loot) = ctx.tables.get(table) else { return empty };
    let player = mc_loot::EntityInfo {
        type_name: Some("minecraft:player"),
        pos: Some(ctx.player_pos),
        ..Default::default()
    };
    let lc = mc_loot::LootContext {
        tool: Some(&ctx.brush),
        this_entity: Some(&player),
        origin: Some(ctx.origin),
        luck: ctx.luck,
        item_modifiers: Some(&ctx.modifiers),
        predicates: Some(&ctx.predicates),
        raining: Some(ctx.raining),
        thundering: Some(ctx.thundering),
        day_time: Some(ctx.day_time),
        ..Default::default()
    };
    let mut drops = if seed != 0 {
        let mut rng = mc_random::RandomSource::create(seed);
        mc_loot::eval_table_with_tables_and_enchantments(
            loot,
            &lc,
            Some(&ctx.tables),
            &ctx.enchantments,
            &mut VanillaRng(&mut rng),
        )
    } else {
        let sequence = ctx.tables.named_random_sequence(table);
        let mut stream = server.take_loot_stream(level, sequence.as_deref());
        let drops = mc_loot::eval_table_with_tables_and_enchantments(
            loot,
            &lc,
            Some(&ctx.tables),
            &ctx.enchantments,
            &mut stream.rng(),
        );
        server.put_loot_stream(level, stream);
        drops
    };
    crate::chest_loot::dispatch_loot_hook(server, table, Some(eid), Some(&ctx.brush), &mut drops);
    drops.into_iter().next().unwrap_or(empty)
}

/// `BrushableBlock.getBrushSound` for the two suspicious blocks (`Blocks`,
/// ), `BRUSH_GENERIC` otherwise (`BrushItem`).
fn brush_sound(name: &str) -> &'static str {
    match name {
        "minecraft:suspicious_sand" => "minecraft:item.brush.brushing.sand",
        "minecraft:suspicious_gravel" => "minecraft:item.brush.brushing.gravel",
        _ => "minecraft:item.brush.brushing.generic",
    }
}

/// `BrushableBlock.turnsInto` (`Blocks`).
fn turns_into(name: &str) -> &'static str {
    match name {
        "minecraft:suspicious_gravel" => "minecraft:gravel",
        _ => "minecraft:sand",
    }
}

fn block_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// Put the entity state back into the level's list (the block entity's
/// `setChanged`, `BrushableBlockEntity`).
fn write_back(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, be: Brushable) {
    if let Some(slot) = server.level_mut(level).world.brushable_mut(pos) {
        *slot = be;
    }
}
