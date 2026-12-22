//! `Player.updatePlayerPose` / `Player.getDesiredPose` /
//! `Player.canPlayerFitWithinBlocksAndEntitiesWhen`
//! (`Player`) and `Entity.updateSwimming`
//! (`Entity`).
//!
//! Two playtest bugs live here:
//!
//! * **No swim pose.** The port decided the pose inline from the shift key
//!   alone (`play.rs`, the `player_input` handler), so `SWIMMING` was never
//!   entered: the player stayed in the 1.8-tall standing box while sprinting
//!   underwater, took standing-box collisions, and never sent the client the
//!   pose that makes it render the swim animation.
//! * **The crawl "invisible wall".** With the pose never becoming `SWIMMING`
//!   (and the fit check absent), a player crawling under a trapdoor kept the
//!   standing box on the server, so `handleMovePlayer`'s
//!   `isEntityCollidingWithAnythingNew` saw the 1.8 box intersect the
//!   trapdoor and rejected the move — the client showed the crawl animation
//!   (it decides its own pose locally) while the server pushed the player
//!   back out.
//!
//! Both are fixed by porting vanilla's own two steps in their own order:
//! `updateSwimming` sets the `DATA_SHARED_FLAGS` swim bit, then
//! `updatePlayerPose` picks the pose from that bit and the fit test.

use beichen_player::Player;
use mc_data::math::{Aabb, Vec3};

/// `LivingEntity.getFluidHeight(FluidTags.WATER)` > 0 at the player's feet —
/// the port's `is_in_water` probe.
pub fn feet_in_water(world: &beichen_world::World, pos: Vec3) -> bool {
    feet_in_water_scaled(world, pos, 1.0)
}

/// Scale-adjusted [`feet_in_water`] probe using the player's `minecraft:scale`.
pub fn feet_in_water_scaled(world: &beichen_world::World, pos: Vec3, scale: f64) -> bool {
    let getter = beichen_world::state::CachedWorld4x4::new(world);
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(beichen_player::MIN_SCALE, beichen_player::MAX_SCALE)
    } else {
        1.0
    };
    let hw = 0.3 * s;
    let aabb = Aabb::new(pos.x - hw, pos.y, pos.z - hw, pos.x + hw, pos.y + 0.4 * s, pos.z + hw);
    mc_physics::is_in_water(aabb, &getter)
}

/// `Entity.isUnderWater()` — `getEyeY()` inside a water fluid.
fn is_under_water(world: &beichen_world::World, pos: Vec3, pose: i32, scale: f64) -> bool {
    let eye = Vec3::new(
        pos.x,
        pos.y + beichen_player::pose_eye_height_scaled(pose, scale),
        pos.z,
    );
    let getter = beichen_world::state::CachedWorld4x4::new(world);
    let aabb = Aabb::new(eye.x - 0.05, eye.y, eye.z - 0.05, eye.x + 0.05, eye.y + 0.05, eye.z + 0.05);
    mc_physics::is_in_water(aabb, &getter)
}

/// `Entity.updateSwimming` (`Entity`):
///
/// ```java
/// if (this.isSwimming()) {
///    this.setSwimming(this.isSprinting() && this.isInWater() && !this.isPassenger());
/// } else {
///    this.setSwimming(this.isSprinting() && this.isUnderWater() && !this.isPassenger()
///        && this.level().getFluidState(this.blockPosition).is(FluidTags.WATER));
/// }
/// ```
///
/// The asymmetry is vanilla's: entering needs the EYES underwater, staying
/// only needs the FEET wet, so the state does not flicker at the surface.
/// `setSwimming` writes `DATA_SHARED_FLAGS` bit 4.
pub fn update_swimming(
    world: &beichen_world::World,
    p: &mut Player,
    in_water: bool,
) -> bool {
    let was = p.shared_flag_bits & beichen_player::shared_flags::SWIMMING != 0;
    let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
    let sprinting = p.is_sprinting();
    let passenger = p.vehicle.is_some();
    let now = if spectator {
        false
    } else if was {
        sprinting && in_water && !passenger
    } else {
        sprinting && !passenger && in_water && is_under_water(world, p.pos, p.pose, p.scale())
    };
    if now {
        p.shared_flag_bits |= beichen_player::shared_flags::SWIMMING;
    } else {
        p.shared_flag_bits &= !beichen_player::shared_flags::SWIMMING;
    }
    if now != was {
        p.meta_dirty = true;
    }
    now
}

/// `Player.getDesiredPose` (`Player`).
fn desired_pose(p: &Player, swimming: bool) -> i32 {
    use beichen_player::pose;
    if p.sleeping_pos.is_some() {
        pose::SLEEPING
    } else if swimming {
        pose::SWIMMING
    } else if p.pose == pose::FALL_FLYING {
        // `isFallLying()` is the flag-driven state; the port keeps it on the
        // pose because the elytra work modelled it there.
        pose::FALL_FLYING
    } else if p.pose == pose::SPIN_ATTACK {
        pose::SPIN_ATTACK
    } else if p.input_shift && !p.is_flying {
        pose::CROUCHING
    } else {
        pose::STANDING
    }
}

/// `Player.canPlayerFitWithinBlocksAndEntitiesWhen(newPose)`
/// (`Player`): `level.noCollision(this, getDimensions(newPose)
/// .makeBoundingBox(position()).deflate(1.0E-7))` — the block shapes only
/// (vanilla's `noCollision(Entity, AABB)` ignores other entities for this
/// call).
fn can_fit_cached(
    getter: &beichen_world::state::CachedWorld4x4<'_>,
    pos: Vec3,
    pose: i32,
    scale: f64,
) -> bool {
    use mc_physics::AabbExt as _;
    let box_ = beichen_player::movement::player_box_scaled(pose, pos, scale)
        .deflated(1.0e-7, 1.0e-7, 1.0e-7);
    !mc_physics::box_collides(box_, getter, &[], None)
}

/// Resolve the pose identically to vanilla `Player.updatePlayerPose`, testing the
/// desired box FIRST whenever `SWIMMING` (0.6×0.6) is a geometric subset of
/// `desired` so unobstructed ticks run 1 block-collision scan instead of 2.
fn resolve_pose_checked(
    world: &beichen_world::World,
    pos: Vec3,
    current_pose: i32,
    desired: i32,
    spectator: bool,
    passenger: bool,
    scale: f64,
) -> i32 {
    use beichen_player::pose;
    let getter = beichen_world::state::CachedWorld4x4::new(world);
    if spectator || passenger || desired == pose::SLEEPING {
        if !can_fit_cached(&getter, pos, pose::SWIMMING, scale) {
            return current_pose;
        }
        return if spectator || passenger || can_fit_cached(&getter, pos, desired, scale) {
            desired
        } else if can_fit_cached(&getter, pos, pose::CROUCHING, scale) {
            pose::CROUCHING
        } else {
            pose::SWIMMING
        };
    }
    // For STANDING (0.6×1.8), CROUCHING (0.6×1.5), and SWIMMING/FALL_FLYING/SPIN_ATTACK (0.6×0.6),
    // the SWIMMING box is a subset of `desired`. If `desired` fits, SWIMMING is guaranteed to fit.
    if can_fit_cached(&getter, pos, desired, scale) {
        return desired;
    }
    if matches!(desired, pose::SWIMMING | pose::FALL_FLYING | pose::SPIN_ATTACK) {
        // Identical 0.6×0.6 box as SWIMMING -> SWIMMING does not fit either.
        return current_pose;
    }
    if !can_fit_cached(&getter, pos, pose::SWIMMING, scale) {
        return current_pose;
    }
    if desired != pose::CROUCHING && can_fit_cached(&getter, pos, pose::CROUCHING, scale) {
        pose::CROUCHING
    } else {
        pose::SWIMMING
    }
}

/// The pose `updatePlayerPose` would pick at `pos`, as a PURE read: it writes
/// neither the SWIMMING shared flag nor `meta_dirty`.
///
/// The move handler needs the pose's BOX at the target before it validates
/// (`ServerGamePacketListenerImpl` uses the entity's current
/// bounding box), but the swim FLAG is the TICK's to publish — vanilla sets it
/// in `Entity.baseTick` → `updateSwimming` (`Entity`) and
/// flushes it through `ServerEntity.sendChanges`. Calling the writing update from
/// the packet path is what made our first swim flush carry `flags=24`
/// (SPRINT|SWIM) where the oracle sends `flags=8` alone, then `flags=24` with
/// the pose one flush later.
pub fn pose_at(
    world: &beichen_world::World,
    p: &Player,
    pos: Vec3,
    spectator: bool,
) -> i32 {
    // A plugin-held pose (`player.set-forced-pose`) is the pose wherever the player goes.
    if let Some(forced) = p.forced_pose {
        return forced;
    }
    // What `updateSwimming` would decide at `pos` (`Entity`),
    // computed and thrown away instead of stored.
    let scale = p.scale();
    let swimming = if p.shared_flag_bits & beichen_player::shared_flags::SWIMMING != 0 {
        p.is_sprinting() && p.vehicle.is_none() && feet_in_water_scaled(world, pos, scale)
    } else {
        p.is_sprinting()
            && p.vehicle.is_none()
            && feet_in_water_scaled(world, pos, scale)
            && is_under_water(world, pos, p.pose, scale)
    };
    let desired = desired_pose(p, swimming);
    resolve_pose_checked(world, pos, p.pose, desired, spectator, p.vehicle.is_some(), scale)
}

/// `Player.updatePlayerPose` (`Player`):
///
/// ```java
/// if (this.canPlayerFitWithinBlocksAndEntitiesWhen(Pose.SWIMMING)) {
///    Pose desired = this.getDesiredPose();
///    Pose actual = this.isSpectator() || this.isPassenger()
///        || this.canPlayerFitWithinBlocksAndEntitiesWhen(desired)
///        ? desired
///        : this.canPlayerFitWithinBlocksAndEntitiesWhen(Pose.CROUCHING) ? Pose.CROUCHING : Pose.SWIMMING;
///    this.setPose(actual);
/// }
/// ```
///
/// The outer gate is the key half of the crawl fix: the pose is only ever
/// CHANGED while the SWIMMING box (the smallest) fits, and the inner
/// fallback chain then picks the largest pose that fits. A player under a
/// trapdoor gets `CROUCHING` (0.6 x 1.5), which is what makes the server
/// accept the move the client already animated.
pub fn update_player_pose(
    world: &beichen_world::World,
    p: &mut Player,
    swimming: bool,
    spectator: bool,
) {
    use beichen_player::pose;
    // A plugin-held pose (`player.set-forced-pose`) wins over the whole update.
    if let Some(forced) = p.forced_pose {
        if p.pose != forced {
            p.pose = forced;
            p.meta_dirty = true;
        }
        return;
    }
    if p.dead {
        if p.pose != pose::DYING {
            p.pose = pose::DYING;
            p.meta_dirty = true;
        }
        return;
    }
    let desired = desired_pose(p, swimming);
    let actual = resolve_pose_checked(
        world,
        p.pos,
        p.pose,
        desired,
        spectator,
        p.vehicle.is_some(),
        p.scale(),
    );
    if p.pose != actual {
        p.pose = actual;
        p.meta_dirty = true;
    }
}

/// `Entity.baseTick` → `updateSwimming` then `Player.tick` → `updatePlayerPose`
/// for one player, at its own authoritative position. This is the per-TICK
/// entry point (`Server::player_tick`), which is where vanilla runs both steps
/// (`Entity`, `Player`).
pub fn tick_player_pose(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos, scale)) = server
        .players()
        .players
        .get(&eid)
        .map(|p| (p.level, p.pos, p.scale()))
    else {
        return;
    };
    let in_water = feet_in_water_scaled(&server.level(level).world, pos, scale);
    refresh_player_pose(server, eid, in_water);
}

/// Run both steps for one player against its own level, at whatever position
/// the caller has set — the move handler poses the player at the TARGET before
/// validating the move (see `play::move_player`), so it passes its own
/// `in_water` sample. The per-tick path is [`tick_player_pose`].
pub fn refresh_player_pose(server: &mut beichen_state::ServerState, eid: i32, in_water: bool) {
    let (_, worlds, players, _) = server.state_split_mut();
    let Some(p) = players.players.get_mut(&eid) else { return };
    let world = &worlds.levels[p.level.0 as usize].world;
    let spectator = p.gamemode == beichen_player::GAMEMODE_SPECTATOR;
    let swimming = update_swimming(world, p, in_water);
    update_player_pose(world, p, swimming, spectator);
}
