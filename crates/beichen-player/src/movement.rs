//! Server-side move validation — `ServerGamePacketListenerImpl.handleMovePlayer`
//! (`ServerGamePacketListenerImpl`,
//! 26.1.2), pure decision half.
//!
//! The handler runs the move twice: once physically (our authoritative
//! position) and once logically (what the client claims). Vanilla's exact
//! order per accepted move packet:
//!
//! 1. `containsInvalidValues` → kick (play.rs, before this module).
//! 2. `updateAwaitingTeleport` gate (play.rs, before this module).
//! 3. `moved too quickly` — `(target - firstGood)² - deltaMovement² >
//!    metersPerTick * deltaPackets` → teleport back to current pos.
//! 4. `player.move(MoverType.PLAYER, target - lastGood)` against the server
//!    world (`Entity.move`, Entity: `maybeBackOffFromEdge` for
//!    sneaking + `collide` with `maxUpStep` = `STEP_HEIGHT` 0.6).
//! 5. `moved wrongly` — post-move residual `> 0.0625` with vanilla's y-noise
//!    band (`|y| < 0.5 → 0`), skipped for creative/spectator
//!    (and knockback/elytra grace — our `hurtMarked` covers knockback,
//!    pose covers elytra/spin).
//! 6. Accept iff `noPhysics || sleeping || (!fail || noCollision(oldBox)) &&
//!    !isEntityCollidingWithAnythingNew(...)`; else teleport
//!    back to the pre-move position.
//!
//! Tick-thread cost is one `collide` sweep + up to two box probes per move
//! packet — a handful of chunk lookups against loaded chunks, no allocation.

use mc_data::math::{Aabb, Vec3};

use crate::{GAMEMODE_CREATIVE, GAMEMODE_SPECTATOR, Player, pose};

/// Standing player box: `Avatar.STANDING_DIMENSIONS` 0.6 x 1.8
/// (`Avatar`) via `makeBoundingBox` (`EntityDimensions`).
pub const PLAYER_WIDTH: f64 = 0.6;
pub const PLAYER_HEIGHT: f64 = 1.8;
/// `LivingEntity.SLEEPING_DIMENSIONS` 0.2 x 0.2 (`LivingEntity`).
pub const SLEEPING_WIDTH: f64 = 0.2;
pub const SLEEPING_HEIGHT: f64 = 0.2;
/// Elytra / swimming / spin-attack pose box 0.6 x 0.6 (`Avatar`).
pub const LOW_WIDTH: f64 = 0.6;
pub const LOW_HEIGHT: f64 = 0.6;
/// Crouch box 0.6 x 1.5 (`Avatar`; eye 1.27).
pub const CROUCH_WIDTH: f64 = 0.6;
pub const CROUCH_HEIGHT: f64 = 1.5;
/// Vanilla player `STEP_HEIGHT` default (`Attributes`).
pub const STEP_HEIGHT: f32 = 0.6;
/// `moved wrongly` residual threshold, squared.
pub const MOVED_WRONGLY_SQ: f64 = 0.0625;
/// Y-noise band: `if (yDist > -0.5 || yDist < 0.5) yDist = 0.0`.
pub const Y_NOISE_BAND: f64 = 0.5;
/// `Shapes`/`AABB` deflation epsilon on the anything-new probe
/// (`ServerGamePacketListenerImpl`).
pub const SHAPE_EPS: f64 = 9.999999747378752E-6;
/// Non-elytra `moved too quickly` budget, metres per tick.
pub const METERS_PER_TICK: f64 = 100.0;
/// Elytra budget.
pub const ELYTRA_METERS_PER_TICK: f64 = 300.0;

/// `Mth.wrapDegrees(float)` (`Mth`).
pub fn wrap_degrees(angle: f32) -> f32 {
    let mut a = angle % 360.0;
    if a >= 180.0 {
        a -= 360.0;
    }
    if a < -180.0 {
        a += 360.0;
    }
    a
}

/// Box for `pose` at feet `pos` (`EntityDimensions.makeBoundingBox`).
pub fn player_box(pose_id: i32, pos: Vec3) -> Aabb {
    let (w, h) = match pose_id {
        pose::FALL_FLYING | pose::SWIMMING | pose::SPIN_ATTACK => (LOW_WIDTH, LOW_HEIGHT),
        pose::CROUCHING => (CROUCH_WIDTH, CROUCH_HEIGHT),
        pose::SLEEPING => (SLEEPING_WIDTH, SLEEPING_HEIGHT),
        _ => (PLAYER_WIDTH, PLAYER_HEIGHT),
    };
    let hw = w / 2.0;
    Aabb::new(pos.x - hw, pos.y, pos.z - hw, pos.x + hw, pos.y + h, pos.z + hw)
}

/// Step height for the simulated move: vanilla `LivingEntity.maxUpStep`
/// (`LivingEntity`) = the `step_height` attribute (default
/// 0.6); passengers of players get `max(step, 1.0)` — no vehicles yet.
pub fn step_height_for(p: &Player) -> f32 {
    p.attributes
        .get("step_height")
        .map(|i| i.value_now() as f32)
        .unwrap_or(STEP_HEIGHT)
}

/// Exemptions from the `moved wrongly` fail flag: creative + spectator
/// . (Survival flight uses levitation/mayfly/fall-flying
/// checks, not this flag.)
pub fn moved_wrongly_exempt(gamemode: i32) -> bool {
    gamemode == GAMEMODE_CREATIVE || gamemode == GAMEMODE_SPECTATOR
}

/// Whether the physical move may be skipped entirely: `noPhysics`
/// (spectator — `Player.tick` sets `noPhysics = isSpectator()`,
/// `Player`) or sleeping.
pub fn skip_physics(gamemode: i32, pose_id: i32) -> bool {
    gamemode == GAMEMODE_SPECTATOR || pose_id == pose::SLEEPING
}

/// Outcome of [`validate_move`]: the post-`move()` residual and fail flag.
pub struct MoveCheck {
    /// `(target - simulated_pos)` after the y-noise band.
    pub residual: Vec3,
    /// Squared length of [`MoveCheck::residual`].
    pub residual_sq: f64,
    /// `moved wrongly` fail bit.
    pub fail: bool,
}

/// The `moved wrongly` computation: residual of the claim
/// against the simulated position with the y-noise band applied, plus the
/// fail bit (residual² > 0.0625, ungated — exemptions applied by the caller
/// via [`moved_wrongly_exempt`] plus its impulse-grace state).
pub fn validate_move(target: Vec3, simulated: Vec3) -> MoveCheck {
    let mut dy = target.y - simulated.y;
    // Vanilla's band is tautological (`y > -0.5 || y < 0.5` holds for every
    // finite double), so the y residual is ALWAYS zeroed — `moved wrongly`
    // effectively checks horizontal drift only. Vertical cheating is caught
    // by `isEntityCollidingWithAnythingNew`, not by this flag.
    if dy > -Y_NOISE_BAND || dy < Y_NOISE_BAND {
        dy = 0.0;
    }
    let residual = Vec3::new(target.x - simulated.x, dy, target.z - simulated.z);
    let residual_sq = residual.x * residual.x + residual.y * residual.y + residual.z * residual.z;
    MoveCheck {
        residual,
        residual_sq,
        fail: residual_sq > MOVED_WRONGLY_SQ,
    }
}

/// Accept gate (`ServerGamePacketListenerImpl`):
/// `noPhysics || sleeping || (!fail || !level.noCollision(oldBox)) && !isEntityCollidingWithAnythingNew(...)`.
/// `old_collides` is `!noCollision(oldBox)`: the pre-move box touches blocks, entities or the border.
#[allow(clippy::too_many_arguments)]
pub fn accept_move(
    fail: bool,
    old_collides: bool,
    anything_new: bool,
    no_physics: bool,
    sleeping: bool,
) -> bool {
    if no_physics || sleeping {
        return true;
    }
    (!fail || old_collides) && !anything_new
}
