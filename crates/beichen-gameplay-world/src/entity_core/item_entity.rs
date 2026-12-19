#![allow(unused_imports, dead_code)]
use bytes::Bytes;
use beichen_world::LevelAccess as _;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::AabbExt;
use mc_protocol::Encode;
use mc_protocol::item::{DataComponent, ItemStack, Slot, SoundEvent};
use mc_protocol::metadata::{EntityDataItem, EntityDataValue, ParticleData, ParticleOptions};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_rules::consumables;
use mc_rules::damage::{self, DamageSource};
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion;
use mc_rules::projectile::{BREEZE_WIND_CHARGE_RADIUS, WIND_CHARGE_RADIUS};

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::{EntData, EntityKind, NonPlayerEntity, PhysicsWorld, ProjectileWorld, ThrowableKind};
use beichen_player::entity::{EntityTracker, TrackedEntity};
use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;
use beichen_combat::CombatOps as _;
use crate::host::WorldOps as _;
use crate::level_ctx::LevelCtx;
use super::*;

// ---------------------------------------------------------------------------
// Item-entity public spawn API (assignment contract)
// ---------------------------------------------------------------------------

/// `Block.popResource(level, pos, stack)` (`Block`) for a dropped stack.
///
/// `pos` is the block CENTRE `(x+0.5, y+0.5, z+0.5)`. Vanilla draws the scatter on each axis (`Mth.nextDouble(random,
/// -0.25, 0.25)`, see [`pop_resource_scatter`]) and places the item's FEET at `y + scatter.y - halfHeight`; the
/// item's centre is then `feet + halfHeight`, which is the block centre plus the scatter. The velocity comes from the
/// item's own random ([`popped_item_rolls`]). Pickup delay 10 (`setDefaultPickUpDelay`).
pub fn spawn_item_entity(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    stack: ItemStack,
) -> Option<i32> {
    // The scatter is drawn before the stack is checked (`popResource` calls it first).
    let scatter = pop_resource_scatter(&mut server.level_mut(level).world_ticks.random);
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    // `spawn_item_entity_core` takes FEET (`pos.y + half_y` is the centre), so pass the feet here.
    let feet = Vec3::new(pos.x + scatter.x, pos.y + scatter.y - half_y, pos.z + scatter.z);
    spawn_item_entity_core(server, level, feet, stack, 10, ItemCtor::Popped)
}

/// [`spawn_item_entity`] without the `popResource` scatter: an exact
/// `new ItemEntity(level, x, y, z, stack)` + caller-provided velocity
/// (`FishingHook.retrieve`'s loot throw, and any future
/// exact-position drop). `pos` is the drop's FEET position; the entity
/// center is `pos + half.y`. Pickup delay 10, matching `popResource`.
pub fn spawn_item_entity_exact(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    vel: Vec3,
    stack: ItemStack,
) -> Option<i32> {
    spawn_item_entity_exact_with_delay(server, level, pos, vel, stack, 10)
}

/// [`spawn_item_entity_exact`] with an explicit `pickupDelay`. The brush drop is
/// a bare `new ItemEntity(...)` + `addFreshEntity` (`BrushableBlockEntity:
/// 141-143`), so it keeps the constructor's 0 (`ItemEntity`). This is the 8-arg
/// constructor `ItemEntity(level, x, y, z, stack, xd, yd, zd)`: it draws bob and yaw only.
pub fn spawn_item_entity_exact_with_delay(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    vel: Vec3,
    stack: ItemStack,
    pickup_delay: i32,
) -> Option<i32> {
    spawn_item_entity_core(
        server,
        level,
        pos,
        stack,
        pickup_delay,
        ItemCtor::Explicit(vel),
    )
}

/// The 5-arg `ItemEntity` constructor followed by `setDeltaMovement(vel)`: the constructor's velocity
/// pair is drawn and then overwritten (`BehaviorUtils.throwItem`, `FishingHook`, `Containers.dropItemStack`).
pub fn spawn_item_entity_overwritten(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    vel: Vec3,
    stack: ItemStack,
    pickup_delay: i32,
) -> Option<i32> {
    spawn_item_entity_core(
        server,
        level,
        pos,
        stack,
        pickup_delay,
        ItemCtor::Overwritten(vel),
    )
}

/// Which `ItemEntity` constructor a spawn mirrors, which fixes the random rolls it makes and the
/// velocity it leaves behind.
#[derive(Clone, Copy, Debug)]
pub(super) enum ItemCtor {
    /// `ItemEntity(level, x, y, z, stack)`: bob, yaw, then the velocity pair, which is kept.
    Popped,
    /// `ItemEntity(level, x, y, z, stack, xd, yd, zd)`: bob and yaw; the given velocity.
    Explicit(Vec3),
    /// The 5-arg constructor, then `setDeltaMovement(v)`: the velocity pair is drawn and discarded.
    Overwritten(Vec3),
}

/// `LivingEntity.createItemStackToDrop` with `randomly` (`LivingEntity`): `pow` then `dir` from the
/// thrower's own `Entity.random`; the throw is `(-sin(dir) * pow, 0.2, cos(dir) * pow)`.
pub(super) fn random_drop_velocity(rng: &mut mc_random::GameRng) -> Vec3 {
    let pow = rng.next_f32() * 0.5;
    let dir = rng.next_f32() * 6.2831855;
    let (sin, cos) = (mc_rules::mth::sin(f64::from(dir)), mc_rules::mth::cos(f64::from(dir)));
    Vec3::new(f64::from(-sin * pow), 0.200_000_002_980_232_24, f64::from(cos * pow))
}

/// The `ItemEntity` constructor's velocity pair (`ItemEntity`): `nextDouble * 0.2 - 0.1`, `0.2`,
/// `nextDouble * 0.2 - 0.1`.
pub(super) fn draw_ctor_velocity(rng: &mut mc_random::GameRng) -> Vec3 {
    let vx = rng.next_f64() * 0.2 - 0.1;
    let vz = rng.next_f64() * 0.2 - 0.1;
    Vec3::new(vx, 0.2, vz)
}

/// Fire `EventKind::ItemSpawn` on `stack` if a listener is registered.
/// Returns `false` if the stack is empty or cancelled by the listener.
pub(super) fn fire_item_spawn(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    stack: &mut ItemStack,
) -> bool {
    if stack.count <= 0 {
        return false;
    }
    // `ItemSpawnEvent` — the UHC nerfs split oversized stacks here
    // (`CobwebsNerf`/`WindChargesNerf` `onItemDrop`); the mode drops the
    // overflow itself through the host. `take_game_slot` prevents re-entrancy
    // if the listener spawns overflow items through `HostOps`.
    if server.listens(beichen_state::hooks::EventKind::ItemSpawn) {
        let mut g = server.take_game_slot();
        if let Some(mode) = g.as_mut() {
            mode.on_item_spawn(server.as_host_ops_mut(), level, pos, stack);
        }
        let _ = server.swap_game_slot(g);
    }
    stack.count > 0
}

/// The one `Server` item spawn: the `ItemSpawnEvent` (once), then the entity. `ctor` picks the
/// constructor form ([`ItemCtor`]).
pub(super) fn spawn_item_entity_core(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    pos: Vec3,
    stack: ItemStack,
    pickup_delay: i32,
    ctor: ItemCtor,
) -> Option<i32> {
    let mut stack = stack;
    if !fire_item_spawn(server, level, pos, &mut stack) {
        return None;
    }
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    // `ItemEntity`'s field initialiser `bobOffs` (`ItemEntity`) draws first, then the
    // constructor's `setYRot(nextFloat * 360)`, then the 5-arg constructor's velocity pair
    // . The item's own `Entity.random` stream; the spawned item continues it (`spawn_entity_built`).
    Some(spawn_entity_built(
        server,
        level,
        None,
        Vec3::new(pos.x, pos.y + half_y, pos.z),
        |rng| {
            let _bob_offs = rng.next_f32();
            let item_yaw = rng.next_f32() * 360.0;
            let vel = match ctor {
                ItemCtor::Popped => draw_ctor_velocity(rng),
                ItemCtor::Overwritten(v) => {
                    let _ = draw_ctor_velocity(rng);
                    v
                }
                ItemCtor::Explicit(v) => v,
            };
            (
                EntData::Item {
                    stack,
                    pickup_delay,
                    age: 0,
                    thrower: None,
                    target: None,
                    health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
                },
                vel,
                item_yaw,
                0.0,
            )
        },
    ))
}

/// `Block.popResource` scatter (`Block`): `x`, `y`, `z` are
/// `Mth.nextDouble(level.random, -0.25, 0.25)`, drawn from `Level.random` in that order.
pub fn pop_resource_scatter(level_rng: &mut mc_random::LegacyRandomSource) -> Vec3 {
    let mut axis = || level_rng.next_double() * 0.5 - 0.25;
    let x = axis();
    let y = axis();
    let z = axis();
    Vec3::new(x, y, z)
}

/// The item's own rolls for a popped `ItemEntity(level, x, y, z, stack)`
/// (`ItemEntity`): `bobOffs` (field initialiser, drawn first), the constructor's
/// `setYRot(nextFloat * 360)`, then `setDeltaMovement(nextDouble*0.2-0.1, 0.2,
/// nextDouble*0.2-0.1)`. All on the item's random.
pub fn popped_item_rolls(item_rng: &mut mc_random::GameRng) -> (f32, Vec3) {
    let _bob_offs = item_rng.next_f32();
    let yaw = item_rng.next_f32() * 360.0;
    let vx = item_rng.next_f64() * 0.2 - 0.1;
    let vz = item_rng.next_f64() * 0.2 - 0.1;
    (yaw, Vec3::new(vx, 0.2, vz))
}

/// Vanilla `Prediction` (`util/Prediction`): `Predicted` = the client
/// predicts the drop, so the swing reaches the other trackers only;
/// `ServerOnly` = the swinging player also gets the swing packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prediction {
    Predicted,
    ServerOnly,
}

/// `Player.drop` — throw `stack` from `player`'s eye position
/// (`LivingEntity.createItemStackToDrop`, `LivingEntity`).
/// `throw_randomly` = death-loot scatter (`randomly` branch)
/// vs the aimed facing throw. `thrown_from_hand` is vanilla's
/// `thrownFromHand` and sets the thrower only when true.
/// Player drops always set pickup delay 40. `prediction` selects
/// the swing audience (`LivingEntity.drop`, `LivingEntity`).
/// Vanilla: `Player` `drop` + `ItemEntity`.
pub fn drop_item_from_player(
    server: &mut beichen_state::ServerState,
    player: i32,
    stack: ItemStack,
    throw_randomly: bool,
    thrown_from_hand: bool,
    prediction: Prediction,
) -> Option<i32> {
    if stack.count <= 0 {
        return None;
    }
    // `LivingEntity.drop` swings before creating the item (`LivingEntity`).
    beichen_combat::combat::swing_animate(
        server,
        player,
        beichen_combat::combat::MAIN_HAND,
        mc_rules::spear::AttackAnimation::DEFAULT,
        prediction != Prediction::Predicted,
    );
    // The thrower's own level (`Player.level`) owns the drop.
    let level = server.player_level(player);
    let (pos, eye, y_rot, x_rot, uuid) = {
        let p = server.players().players.get(&player)?;
        (p.pos, beichen_player::pose_eye_height(p.pose), p.y_rot, p.x_rot, p.identity.uuid)
    };
    // Throw origin: eye height minus 0.3 (`Player.drop` → `getEyeY() - 0.3`). The eye follows the pose
    // (`Entity.getEyeHeight`: 1.62 standing, 1.27 crouching, 0.4 swimming/gliding).
    let eye_y = pos.y + eye;
    let origin = Vec3::new(pos.x, eye_y - 0.3, pos.z);
    let vel = if throw_randomly {
        // `createItemStackToDrop(stack, true, _)` draws the throw from the thrower's own `Entity.random`
        // (`LivingEntity`).
        let random = &mut server.players_mut().players.get_mut(&player)?.random;
        random_drop_velocity(random)
    } else {
        // The aimed branch draws from the thrower's own `Entity.random`
        // (`LivingEntity`), not the hash used above.
        let random = &mut server.players_mut().players.get_mut(&player)?.random;
        aimed_drop_velocity(random, x_rot, y_rot)
    };
    let mut stack = stack;
    if !fire_item_spawn(server, level, origin, &mut stack) {
        return None;
    }
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    // `ItemEntity` ctor yaw (`ItemEntity`) — the item's own
    // `Entity.random` stream (`spawn_entity_built`).
    Some(spawn_entity_built(
        server,
        level,
        Some(player),
        Vec3::new(origin.x, origin.y + half_y, origin.z),
        |rng| {
            // `ItemEntity(level, x, y, z, stack)`: bob, yaw, then the constructor velocity pair that the
            // `ItemEntity` 5-arg constructor draws and `createItemStackToDrop` overwrites.
            let _bob_offs = rng.next_f32();
            let item_yaw = rng.next_f32() * 360.0;
            let _ = draw_ctor_velocity(rng);
            (
                EntData::Item {
                    stack,
                    pickup_delay: 40,
                    age: 0,
                    // `createItemStackToDrop` sets the thrower only for `thrownFromHand` (`LivingEntity`).
                    thrower: thrown_from_hand.then_some(uuid),
                    // `Player.drop` never calls `setTarget` (vanilla: null target).
                    target: None,
                    health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
                },
                vel,
                item_yaw,
                0.0,
            )
        },
    ))
}

/// `LivingEntity.createItemStackToDrop`, aimed branch
/// (`LivingEntity`): the throw velocity from the thrower's
/// facing plus a small random jitter. Java draws, in order: `dir`,
/// `pow2`, then the two `y` floats (left operand first).
/// The float steps stay `f32`; `Math.sin`/`Math.cos` take the widened `dir`
/// and their products widen to `f64`, as Java's float/double promotion does.
pub(super) fn aimed_drop_velocity(random: &mut mc_random::GameRng, x_rot: f32, y_rot: f32) -> Vec3 {
    let sin_x = mc_worldgen::mth::sin((x_rot * 0.017453292f32) as f64);
    let cos_x = mc_worldgen::mth::cos((x_rot * 0.017453292f32) as f64);
    let sin_y = mc_worldgen::mth::sin((y_rot * 0.017453292f32) as f64);
    let cos_y = mc_worldgen::mth::cos((y_rot * 0.017453292f32) as f64);
    let dir = random.next_f32() * 6.2831855f32;
    let pow2 = 0.02f32 * random.next_f32();
    let y = -sin_x * 0.3f32 + 0.1f32 + (random.next_f32() - random.next_f32()) * 0.1f32;
    let x = (-sin_y * cos_x * 0.3f32) as f64 + libm::cos(dir as f64) * pow2 as f64;
    let z = (cos_y * cos_x * 0.3f32) as f64 + libm::sin(dir as f64) * pow2 as f64;
    Vec3::new(x, y as f64, z)
}

/// `Player.drop`/`dropAllDeathLoot` — spawn an `ItemEntity` thrown from a
/// player. Kept for `health.rs` death drops (same semantics as
/// `drop_item_from_player` but with an explicit `pickup_delay`).
/// A non-player `thrower_eid` (a mob's death loot) has no throw: it takes
/// [`spawn_at_location`].
/// (ItemEntity + Player drop calls.)
pub fn drop_item(
    server: &mut beichen_state::ServerState,
    thrower_eid: i32,
    stack: ItemStack,
    throw_randomly: bool,
    pickup_delay: i32,
) -> Option<i32> {
    if stack.count <= 0 {
        return None;
    }
    // The thrower's own level owns the drop.
    let level = server.player_level(thrower_eid);
    let (pos, eye, y_rot, x_rot, uuid) = match server.players().players.get(&thrower_eid) {
        Some(p) => (p.pos, beichen_player::pose_eye_height(p.pose), p.y_rot, p.x_rot, p.identity.uuid),
        None => return spawn_at_location(server, thrower_eid, stack),
    };
    let eye_y = pos.y + eye;
    let origin = Vec3::new(pos.x, eye_y - 0.3, pos.z);
    // `LivingEntity.createItemStackToDrop` (`LivingEntity`):
    // the non-random throw's direction, `pow2` and y jitter are
    // `this.random` of the throwing entity — its own `Entity.random` stream.
    let vel = if throw_randomly {
        // `createItemStackToDrop(stack, true, _)` draws the throw from the thrower's own `Entity.random`
        // (`LivingEntity`).
        server.entity_random(thrower_eid).map(random_drop_velocity)?
    } else {
        // `LivingEntity`: the aimed throw, the same draws and float steps as `aimed_drop_velocity`.
        server.entity_random(thrower_eid).map(|rng| aimed_drop_velocity(rng, x_rot, y_rot))?
    };
    let mut stack = stack;
    if !fire_item_spawn(server, level, origin, &mut stack) {
        return None;
    }
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    // `ItemEntity` ctor `setYRot(this.random.nextFloat() * 360.0F)`
    // (`ItemEntity`) — the item's own `Entity.random` stream
    // (`spawn_entity_built`).
    Some(spawn_entity_built(
        server,
        level,
        Some(thrower_eid),
        Vec3::new(origin.x, origin.y + half_y, origin.z),
        |rng| {
            let _bob_offs = rng.next_f32();
            let item_yaw = rng.next_f32() * 360.0;
            let _ = draw_ctor_velocity(rng);
            (
                EntData::Item {
                    stack,
                    pickup_delay,
                    age: 0,
                    thrower: Some(uuid),
                    target: None,
                    health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
                },
                vel,
                item_yaw,
                0.0,
            )
        },
    ))
}

/// `new ItemEntity(level, x, y, z, stack)` at an explicit FEET position, no scatter: the
/// constructor's own velocity roll (`ItemEntity`, see [`popped_item_rolls`]) and
/// `pickup_delay` (0 for a bare constructor; 10 after `setDefaultPickUpDelay`).
pub fn spawn_item_ctor(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    feet: Vec3,
    pickup_delay: i32,
    stack: ItemStack,
) -> Option<i32> {
    spawn_item_entity_core(server, level, feet, stack, pickup_delay, ItemCtor::Popped)
}

/// `Entity.spawnAtLocation(level, stack, offset)` (`Entity`) for an entity whose
/// FEET are at `feet`: an `ItemEntity` at `feet + (0, offset_y, 0)`, the constructor's velocity,
/// and the default pickup delay (10, `ItemEntity`). No scatter.
pub fn spawn_at_location_offset(
    server: &mut beichen_state::ServerState,
    source: i32,
    level: LevelId,
    feet: Vec3,
    offset_y: f64,
    stack: ItemStack,
) -> Option<i32> {
    if stack.is_empty() {
        return None;
    }
    if !crate::entity_events::allowed(server,
        crate::entity_events::EntityAction::Drop { entity: source, stack: &stack })
    {
        return None;
    }
    spawn_item_ctor(
        server,
        level,
        Vec3::new(feet.x, feet.y + offset_y, feet.z),
        10,
        stack,
    )
}

/// `Entity.spawnAtLocation(level, stack)` (`Entity`) for a non-player entity: at
/// its FEET in its OWN level, no scatter, pickup delay 10. Mob death loot
/// (`Mob.dropCustomDeathLoot`, the loot table, the creeper head) lands here.
pub fn spawn_at_location(server: &mut beichen_state::ServerState, eid: i32, stack: ItemStack) -> Option<i32> {
    let (level, feet) = server.entity_of(eid).map(|e| (e.level, e.feet_pos()))?;
    spawn_at_location_offset(server, eid, level, feet, 0.0, stack)
}

/// `Containers.dropContents(level, x, y, z, container)` for one stack (`Containers`,
/// `dropItemStack`): the spot is a random point in the block at `feet`'s block, drawn from the
/// level random (`floor(x) + nextDouble * (1 - size) + size / 2`, `size` the item width 0.25);
/// the stack splits into `nextInt(21) + 10` pieces, each an `ItemEntity` with the level-random
/// triangle velocity (`RandomSource.triangle`), and pickup delay 0 (a bare constructor). `feet`
/// is the container entity's feet (`dropContents(level, entity, …)` passes `getX/Y/Z`).
pub fn drop_container_stack(server: &mut beichen_state::ServerState, level: LevelId, feet: Vec3, stack: ItemStack) {
    const ITEM_WIDTH: f64 = 0.25;
    const CENTER_RANGE: f64 = 1.0 - ITEM_WIDTH;
    const HALF: f64 = ITEM_WIDTH / 2.0;
    const SPREAD: f64 = 0.11485000171139836;
    if stack.is_empty() {
        return;
    }
    let (xo, yo, zo) = {
        let r = &mut server.level_mut(level).world_ticks.random;
        (
            feet.x.floor() + r.next_double() * CENTER_RANGE + HALF,
            feet.y.floor() + r.next_double() * CENTER_RANGE,
            feet.z.floor() + r.next_double() * CENTER_RANGE + HALF,
        )
    };
    let mut rest = stack;
    while !rest.is_empty() {
        let (n, vel) = {
            let r = &mut server.level_mut(level).world_ticks.random;
            let n = r.next_int_bound(21) + 10;
            let mut tri =
                |mean: f64, spread: f64| mean + spread * (r.next_double() - r.next_double());
            let vx = tri(0.0, SPREAD);
            let vy = tri(0.2, SPREAD);
            let vz = tri(0.0, SPREAD);
            (n, Vec3::new(vx, vy, vz))
        };
        let mut part = rest.clone();
        part.count = n.min(rest.count);
        rest.count -= part.count;
        spawn_item_entity_core(
            server,
            level,
            Vec3::new(xo, yo, zo),
            part,
            0,
            ItemCtor::Overwritten(vel),
        );
    }
}

/// One scattered inventory stack's spawn point and constructor helper (re-exported from `beichen-state`).
pub use beichen_state::entity_util::{InventoryDrop, inventory_drop};

/// `Inventory.dropAll` per stack (`Inventory`): `addFreshEntity` of the stack at `drop`. Pickup delay 40
/// (`LivingEntity`); no thrower, since `thrownFromHand` is false.
pub fn drop_inventory_stack(server: &mut beichen_state::ServerState, level: LevelId, drop: InventoryDrop, mut stack: ItemStack) -> i32 {
    let InventoryDrop { origin, vel } = drop;
    if !fire_item_spawn(server, level, origin, &mut stack) {
        return 0;
    }
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
    spawn_entity_built(
        server,
        level,
        None,
        Vec3::new(origin.x, origin.y + half_y, origin.z),
        |rng| {
            let _bob_offs = rng.next_f32();
            let item_yaw = rng.next_f32() * 360.0;
            let _ = draw_ctor_velocity(rng);
            (
                EntData::Item {
                    stack,
                    pickup_delay: 40,
                    age: 0,
                    thrower: None,
                    target: None,
                    health: beichen_player::entity::store::ITEM_DEFAULT_HEALTH,
                },
                vel,
                item_yaw,
                0.0,
            )
        },
    )
}

/// `ItemEntity(Level, x, y, z, stack)` draws `setYRot(random.nextFloat() * 360F)`
/// (ItemEntity) for every item entity from its own `Entity.random`
/// stream — the callers draw it via [`spawn_entity_built`] /
/// [`entity_random_stream`], so every drop gets its own reproducible yaw.


// ---------------------------------------------------------------------------
// ItemEntity (ItemEntity)
// ---------------------------------------------------------------------------

/// `ItemEntity.tick` after the physics step (`ItemEntity`), in vanilla's order: the pickup countdown
/// the merge gate, the age step, the lifetime discard, then the
/// player pickup (`playerTouch`), driven from the item side.
pub(super) fn tick_item(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, pre_pos: Vec3) {
    let (count, pickup_delay, age, post_pos) = {
        let Some(e) = server.entity_of(eid) else {
            return;
        };
        match &e.data {
            EntData::Item {
                stack,
                pickup_delay,
                age,
                ..
            } => (stack.count, *pickup_delay, *age, e.pos),
            _ => return,
        }
    };
    // `if (this.getItem().isEmpty()) discard()` (`ItemEntity`): a bare discard, no `onDestroyed`.
    if count <= 0 {
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Despawn);
        return;
    }
    let lifespan = server.level_knobs(level).spigot.item_despawn_rate;
    set_item_timers(server, eid, Some(mc_rules::item_entity::count_down_pickup(pickup_delay)), None);

    // `moved` (`ItemEntity`): the block cell changed during this tick's move (`xo/yo/zo` were taken
    // before it). `bump_tick` already ran, so the stored count is this tick's `tickCount` (`Entity.commonTick`).
    let moved = pre_pos.x.floor() != post_pos.x.floor()
        || pre_pos.y.floor() != post_pos.y.floor()
        || pre_pos.z.floor() != post_pos.z.floor();
    let tick_count = server.entity_of(eid).map(|e| e.tick_count()).unwrap_or(0);
    let mergable = merge_state(server, eid).is_some_and(|(_, s)| mc_rules::item_entity::is_mergable(&s, lifespan));
    if mergable && mc_rules::item_entity::merge_due(tick_count, moved) {
        try_merge_items(server, eid, level, lifespan);
        if server.entity_of(eid).map(|e| e.removed).unwrap_or(true) {
            return;
        }
    }

    // `if (this.age != -32768) this.age++`: a merge may have taken the younger age.
    let age = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Item { age, .. } => Some(*age),
            _ => None,
        })
        .unwrap_or(age);
    let age = mc_rules::item_entity::age_step(age);
    set_item_timers(server, eid, None, Some(age));
    // `Entity.updateFluidInteraction` again after the move and the friction (`ItemEntity`): the water and lava
    // currents under the post-move box push the velocity a second time this tick. The baseTick push ran before the move
    // (`apply_store` in `physics` above). Vanilla's order here: merge, age, this push, then the despawn.
    crate::fluid_push::apply_store(server, eid);
    // `if (!clientSide && age >= 6000) discard()`.
    if mc_rules::item_entity::despawns(age, lifespan) {
        mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Despawn);
        return;
    }

    // `Player.aiStep` (`Player`) queries the
    // inflated player box in its own level. Scan from the item side, in that same level.
    // The delay is read after the merge, which may have raised it (`ItemEntity`).
    try_item_player_pickup(server, eid, level);
}

/// `ItemEntity.playerTouch` player pickup check (`ItemEntity`).
pub fn try_item_player_pickup(server: &mut beichen_state::ServerState, eid: i32, level: LevelId) {
    let pickup_delay = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Item { pickup_delay, .. }) => *pickup_delay,
        _ => return,
    };
    if pickup_delay == 0 {
        let item_aabb = {
            let e = match server.entity_of(eid) {
                Some(e) => e,
                None => return,
            };
            entity_aabb(e.kind, e.pos)
        };
        let target = match &server.entity_of(eid).unwrap().data {
            EntData::Item { target, .. } => *target,
            _ => None,
        };
        // The query box must cover a riding player's vehicle box, which reaches
        // past the player's own position by the widest rideable half-width
        // (happy ghast 4.0 wide -> 2.0) plus the 1.0 pickup inflate and the
        // opposite-seat offset (reach up to 4.475); 5.5 has slack for it.
        const PLAYER_TOUCH_QUERY_PAD: f64 = 5.5;
        let picked_by = crate::host::find_nearby_player_position(
            server,
            level,
            (
                item_aabb.min_x - PLAYER_TOUCH_QUERY_PAD,
                item_aabb.min_z - PLAYER_TOUCH_QUERY_PAD,
            ),
            (
                item_aabb.max_x + PLAYER_TOUCH_QUERY_PAD,
                item_aabb.max_z + PLAYER_TOUCH_QUERY_PAD,
            ),
            |pid, _, _, server| {
                let p = server.players().players.get(&pid)?;
                if p.level != level
                    || p.gamemode == beichen_player::GAMEMODE_SPECTATOR
                    || !p.has_client_loaded()
                    || p.dead
                {
                    return None;
                }
                // `ItemEntity.playerTouch` (`ItemEntity`): pickup iff
                // `pickupDelay == 0 && (target == null || target == player)`.
                (player_touch_box(server, p).intersects(&item_aabb)
                    && target.is_none_or(|id| id == p.identity.uuid))
                    .then_some(pid)
            },
        );
        if let Some(pid) = picked_by {
            item_pickup(server, eid, pid);
        }
    }
}

/// The merge view of a live item entity (`ItemEntity`): its stack and the timers the merge rules read.
pub(super) fn merge_state(server: &beichen_state::ServerState, id: i32) -> Option<(ItemStack, mc_rules::item_entity::Stack)> {
    let e = server.entity_of(id)?;
    if e.removed {
        return None;
    }
    match &e.data {
        EntData::Item {
            stack,
            pickup_delay,
            age,
            ..
        } => Some((
            stack.clone(),
            mc_rules::item_entity::Stack {
                count: stack.count,
                max_stack: beichen_menu::max_stack_size(stack),
                pickup_delay: *pickup_delay,
                age: *age,
                alive: true,
            },
        )),
        _ => None,
    }
}

/// Whether two item entities share a `target` (`Objects.equals(this.target, other.target)`, `ItemEntity`).
pub(super) fn same_item_target(server: &beichen_state::ServerState, a: i32, b: i32) -> bool {
    let target = |id: i32| match server.entity_of(id).map(|e| &e.data) {
        Some(EntData::Item { target, .. }) => *target,
        _ => None,
    };
    target(a) == target(b)
}

/// Writes the `ItemEntity` timers the tick and the merge change. Neither is synced, so no metadata is pushed.
pub(super) fn set_item_timers(server: &mut beichen_state::ServerState, eid: i32, pickup: Option<i32>, age: Option<i32>) {
    let Some(e) = server.entity_of_mut(eid) else {
        return;
    };
    if let EntData::Item {
        pickup_delay,
        age: a,
        ..
    } = &mut e.data
    {
        if let Some(p) = pickup {
            *pickup_delay = p;
        }
        if let Some(x) = age {
            *a = x;
        }
    }
}

/// Writes a merge result back: the stack count (the stack is re-synced when it changed) and the timers.
pub(super) fn store_merged(server: &mut beichen_state::ServerState, id: i32, before: &ItemStack, state: mc_rules::item_entity::Stack) {
    let Some(e) = server.entity_of_mut(id) else {
        return;
    };
    let mut stack = before.clone();
    stack.count = state.count;
    if let EntData::Item {
        stack: s,
        pickup_delay,
        age,
        ..
    } = &mut e.data
    {
        *s = stack.clone();
        *pickup_delay = state.pickup_delay;
        *age = state.age;
    }
    if stack.count != before.count {
        e.push_meta(EntityDataItem::new(
            8,
            EntityDataValue::ItemStack(Slot(Some(stack))),
        ));
        e.meta_rev += 1;
    }
}

/// Borrowed `ItemEntity` merge view without cloning `ItemStack`.
#[inline]
fn merge_view(server: &beichen_state::ServerState, id: i32) -> Option<(&ItemStack, mc_rules::item_entity::Stack)> {
    let e = server.entity_of(id)?;
    if e.removed {
        return None;
    }
    match &e.data {
        EntData::Item {
            stack,
            pickup_delay,
            age,
            ..
        } => Some((
            stack,
            mc_rules::item_entity::Stack {
                count: stack.count,
                max_stack: beichen_menu::max_stack_size(stack),
                pickup_delay: *pickup_delay,
                age: *age,
                alive: true,
            },
        )),
        _ => None,
    }
}

/// Writes a merge result back in-place: only mutates/syncs when count or timers changed.
fn store_merged_in_place(server: &mut beichen_state::ServerState, id: i32, state: mc_rules::item_entity::Stack) {
    let Some(e) = server.entity_of_mut(id) else {
        return;
    };
    let mut changed_stack: Option<ItemStack> = None;
    if let EntData::Item {
        stack: s,
        pickup_delay,
        age,
        ..
    } = &mut e.data
    {
        if s.count != state.count {
            s.count = state.count;
            changed_stack = Some(s.clone());
        }
        *pickup_delay = state.pickup_delay;
        *age = state.age;
    }
    if let Some(stack) = changed_stack {
        e.push_meta(EntityDataItem::new(
            8,
            EntityDataValue::ItemStack(Slot(Some(stack))),
        ));
        e.meta_rev += 1;
    }
}

/// `ItemEntity.mergeWithNeighbours` (`ItemEntity`): every other item whose box intersects this box
/// inflated by `(0.5, 0.0, 0.5)` is offered to `tryToMerge` in turn, and the loop stops once this item is
/// removed. A pair merges when the counts fit (`areMergable`); the merge rules are in
/// `mc_rules::item_entity`.
pub fn try_merge_items(server: &mut beichen_state::ServerState, eid: i32, level: LevelId, lifespan: i32) {
    let Some(pos) = server.entity_of(eid).map(|e| e.pos) else {
        return;
    };
    // Spigot `item-merge-radius` (`SpigotWorldConfig`): `0` keeps vanilla's `inflate(0.5, 0.0, 0.5)`
    // (`ItemEntity`); a radius `r` inflates `(r, r - 0.5, r)` (Paper's `ItemEntity.mergeWithNeighbours`), so
    // Paper's default 0.5 equals vanilla and the Meetups profile's 3.5 reaches 2.5 blocks further.
    let merge_r = server.level_knobs(level).spigot.item_merge_radius;
    let item_box = entity_aabb(EntityKind::Item, pos);
    let scan = if merge_r > 0.0 {
        inflate(&item_box, merge_r, merge_r - 0.5, merge_r)
    } else {
        inflate(&item_box, 0.5, 0.0, 0.5)
    };
    // The items whose block column overlaps the scan, in store order: the order the full scan produced, which decides
    // which stack survives when one item absorbs several. `nearby_item_eids` is a superset, so the box test and
    // `entity.isMergable()` (`ItemEntity`) first cut it to the items this merge can take; only those are sorted.
    let mut ids: Vec<i32> = Vec::new();
    server.level_mut(level).entities.nearby_item_eids(scan, &mut ids);
    let srv = &*server;
    ids.retain(|&other| {
        other != eid
            && merge_view(srv, other).is_some_and(|(_, other_view)| {
                let other_pos = srv.entity_of(other).map(|e| e.pos).unwrap_or_default();
                scan.intersects(&entity_aabb(EntityKind::Item, other_pos))
                    && mc_rules::item_entity::is_mergable(&other_view, lifespan)
            })
    });
    if ids.is_empty() {
        return;
    }
    let store = &server.level(level).entities;
    ids.sort_unstable_by_key(|&id| store.position_of(id));
    for other in ids {
        // `tryToMerge` (`ItemEntity`) on fresh state: an earlier pair may have changed this item.
        let (mut this_view, mut other_view, before_this, before_other) = {
            let Some((this_stack, tv)) = merge_view(server, eid) else {
                return;
            };
            let Some((other_stack, ov)) = merge_view(server, other) else {
                continue;
            };
            let same_target = same_item_target(server, eid, other);
            let same_item = beichen_menu::same_item_same_components(this_stack, other_stack);
            let mut tv2 = tv;
            let mut ov2 = ov;
            mc_rules::item_entity::try_merge(&mut tv2, &mut ov2, same_target, same_item);
            (tv2, ov2, tv, ov)
        };
        if this_view.count == before_this.count
            && this_view.pickup_delay == before_this.pickup_delay
            && this_view.age == before_this.age
            && other_view.count == before_other.count
            && other_view.pickup_delay == before_other.pickup_delay
            && other_view.age == before_other.age
        {
            continue;
        }
        store_merged_in_place(server, eid, this_view);
        store_merged_in_place(server, other, other_view);
        let _ = (&mut this_view, &mut other_view);
        // `fromStack.isEmpty()` → `fromItem.discard()` (`ItemEntity`).
        if other_view.count <= 0 {
            mark_removed(server, other, beichen_player::entity::store::RemovalCause::Merge);
        }
        if this_view.count <= 0 {
            mark_removed(server, eid, beichen_player::entity::store::RemovalCause::Merge);
            return;
        }
    }
}

/// `Player.getBoundingBox` — player AABB at feet `pos` (0.6 × 1.8).
pub(super) fn player_aabb(pos: Vec3) -> Aabb {
    Aabb::new(
        pos.x - 0.3,
        pos.y,
        pos.z - 0.3,
        pos.x + 0.3,
        pos.y + 1.8,
        pos.z + 0.3,
    )
}

/// `Player` touch box for cosmetic pickups (`ItemEntity.playerTouch`,
/// `AbstractArrow.playerTouch`, `ExperienceOrb`): the player's pose box inflated
/// `(1.0, 0.5, 1.0)`, or, while riding a live vehicle, the union of the player
/// pose box and the vehicle box inflated `(1.0, 0.0, 1.0)` (`Player` passenger
/// pickup box, matching `xp_orb::orb_pickup_scan`).
pub fn player_touch_box(server: &beichen_state::ServerState, p: &beichen_player::Player) -> Aabb {
    let scale = p.attributes.value_of_now(&mc_rules::attributes::SCALE);
    let (w, h) = match p.pose {
        beichen_player::pose::SLEEPING | beichen_player::pose::DYING => (0.2, 0.2),
        beichen_player::pose::CROUCHING => (0.6 * scale, 1.5 * scale),
        beichen_player::pose::SWIMMING
        | beichen_player::pose::SPIN_ATTACK
        | beichen_player::pose::FALL_FLYING => (0.6 * scale, 0.6 * scale),
        _ => (0.6 * scale, 1.8 * scale),
    };
    let mut box_ = Aabb::new(
        p.pos.x - w / 2.0,
        p.pos.y,
        p.pos.z - w / 2.0,
        p.pos.x + w / 2.0,
        p.pos.y + h,
        p.pos.z + w / 2.0,
    );
    let mut inflate_y = 0.5;
    if let Some(vid) = p.vehicle
        && let Some(v) = server.entity_of(vid).filter(|v| !v.removed)
    {
        let vehicle_box = crate::vehicle::entity_aabb_of(v.kind, v.pos);
        box_ = Aabb::new(
            box_.min_x.min(vehicle_box.min_x),
            box_.min_y.min(vehicle_box.min_y),
            box_.min_z.min(vehicle_box.min_z),
            box_.max_x.max(vehicle_box.max_x),
            box_.max_y.max(vehicle_box.max_y),
            box_.max_z.max(vehicle_box.max_z),
        );
        inflate_y = 0.0;
    }
    inflate(&box_, 1.0, inflate_y, 1.0)
}


/// `Player.touch` → `ItemEntity.playerTouch` → `onTakeItem` —
/// add to inventory, `take_item_entity` + pickup sound, discard remainder.
pub(super) fn item_pickup(server: &mut beichen_state::ServerState, item_eid: i32, player_eid: i32) {
    let (mut stack, mut count, thrower) = {
        let Some(e) = server.entity_of(item_eid) else {
            return;
        };
        match &e.data {
            EntData::Item { stack, thrower, .. } => (stack.clone(), stack.count, *thrower),
            _ => return,
        }
    };
    if stack.count <= 0 {
        return;
    }
    // `EntityPickupItemEvent` (`ItemEntity`) — fired before
    // `player.take`, so a cancel leaves the item on the ground. `stack` is
    // `event.getItem().getItemStack()` (mutable: the elytra/wind-charge
    // nerfs rewrite it), and the rewrite is written back to the item entity.
    if server.listens(beichen_state::hooks::EventKind::PickupItem) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_pickup_item(server.as_host_ops_mut(), player_eid, item_eid, &mut stack))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return;
        }
        if let Some(e) = server.entity_of_mut(item_eid)
            && let EntData::Item { stack: cur, .. } = &mut e.data
            && *cur != stack
        {
            *cur = stack.clone();
            e.push_meta(EntityDataItem::new(
                8,
                EntityDataValue::ItemStack(Slot(Some(stack.clone()))),
            ));
            e.meta_rev += 1;
        }
        // The rewrite changes what is taken (`item.setItemStack`).
        count = stack.count;
    }
    // `ItemEntity.playerTouch`: `i = itemstack.getCount()` before add —
    // the take packet reports what was actually taken. In Creative
    // (`hasInfiniteMaterials`), excess items that do not fit in a full
    // inventory are voided rather than left on the ground.
    let leftover = {
        let Some(p) = server.players_mut().players.get_mut(&player_eid) else {
            return;
        };
        let rem = p.inventory.add(stack.clone());
        if p.gamemode == beichen_player::GAMEMODE_CREATIVE {
            None
        } else {
            rem
        }
    };
    let taken = count - leftover.as_ref().map(|l| l.count).unwrap_or(0);
    if taken <= 0 {
        return;
    }
    crate::inventory::broadcast_current_menu(server, player_eid);
    // `take_item_entity` (`LivingEntity.take`, `LivingEntity`):
    // `player.take(this, orgCount)` sends only the take packet — the pickup
    // sound is the CLIENT's (`ClientPacketListener.handleTakeItemEntity` plays
    // `ITEM_PICKUP` locally, which is why `ItemEntity.getSoundSource()` is
    // `AMBIENT`, `ItemEntity`). Vanilla has no server-side sound
    // here (`ItemEntity.playerTouch`, `ItemEntity`), and the
    // oracle sends no `sound` packet on a pickup (packet_diff `soundsrc`).
    beichen_state::replay::FidelityState::pickup(server, player_eid, item_eid, stack.item.0, taken);
    send_take_item_entity_to_trackers(server, item_eid, player_eid, taken);
    // `ItemEntity.playerTouch`: `player.awardStat(ITEM_PICKED_UP)` then
    // `player.onItemPickup(this)` — `THROWN_ITEM_PICKED_UP_BY_PLAYER` for a thrower,
    // `THROWN_ITEM_PICKED_UP_BY_ENTITY` on the thrower with this player as the picker.
    let picked_stack = leftover.clone().unwrap_or_else(|| stack.clone());
    // `ItemEntity.playerTouch` → `awardStat(Stats.ITEM_PICKED_UP.get(item), orgCount)`
    // (`ItemEntity`): `orgCount` is the count the stack had before
    // `player.getInventory().add` — the amount actually taken, not the
    // leftover.
    crate::statistics::award_item_picked_up(
        server,
        player_eid,
        &picked_stack.item.name().to_string(),
        taken,
    );
    crate::advancements::item_picked_up(server, player_eid, &picked_stack, thrower);
    match leftover {
        None => {
            mark_removed(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
        }
        Some(l) => {
            let e = match server.entity_of_mut(item_eid) {
                Some(e) => e,
                None => return,
            };
            if let EntData::Item { stack, .. } = &mut e.data {
                *stack = l.clone();
            }
            e.push_meta(EntityDataItem::new(
                8,
                EntityDataValue::ItemStack(Slot(Some(l))),
            ));
            e.meta_rev += 1;
        }
    }
}

