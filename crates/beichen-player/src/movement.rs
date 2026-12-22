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

/// Unscaled box for `pose` at feet `pos` (`EntityDimensions.makeBoundingBox`).
#[inline]
pub fn player_box(pose_id: i32, pos: Vec3) -> Aabb {
    player_box_scaled(pose_id, pos, 1.0)
}

/// Box for `pose` at feet `pos` scaled by `minecraft:scale` (`EntityDimensions.scale`).
pub fn player_box_scaled(pose_id: i32, pos: Vec3, scale: f64) -> Aabb {
    let (w, h) = match pose_id {
        pose::FALL_FLYING | pose::SWIMMING | pose::SPIN_ATTACK => (LOW_WIDTH, LOW_HEIGHT),
        pose::CROUCHING => (CROUCH_WIDTH, CROUCH_HEIGHT),
        pose::SLEEPING => (SLEEPING_WIDTH, SLEEPING_HEIGHT),
        _ => (PLAYER_WIDTH, PLAYER_HEIGHT),
    };
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(crate::MIN_SCALE, crate::MAX_SCALE)
    } else {
        1.0
    };
    let hw = (w * s) / 2.0;
    Aabb::new(pos.x - hw, pos.y, pos.z - hw, pos.x + hw, pos.y + h * s, pos.z + hw)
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

/// Declared key state from a real `ServerboundPlayerInput` packet (the
/// `Input` record's seven flags). Written ONLY by that packet (and, for
/// Bedrock, mirrored from the per-tick `PlayerAuthInput` live flags):
/// sprint commands (`START_SPRINTING`/`STOP_SPRINTING`) must never
/// overwrite it — the command moves the actual sprinting state
/// (`setSprinting`), the declared sprint bit is the sprint KEY.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerDeclaredInput {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub shift: bool,
    pub sprint: bool,
}

/// One accepted client movement packet snapshot, buffered on the player
/// until the client-tick boundary (`ClientTickEnd`) for modern Java
/// clients (>= 1.21.2, protocol 768+, which send `ClientTickEnd` every
/// tick). `tick`/`ts_us` are captured at packet time so a deferred
/// evaluation keeps the server-tick field and packet cadence of the
/// packet that carried the move (knockback consumption windows key off
/// the tick). Rotation/status-only packets carry `has_pos == false` and
/// must never advance movement prediction; `has_rot == false` packets
/// must never feed a fresh rotation sample.
#[derive(Clone, Debug)]
pub struct AcPendingMove {
    pub prev_pos: Vec3,
    pub pos: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub has_pos: bool,
    pub has_rot: bool,
    /// Actual sprinting state (shared `SPRINTING` flag) at packet time.
    pub sprinting: bool,
    /// Authoritative sneak input at packet time (the same flag the
    /// sneak edge-backoff sim reads).
    pub sneaking: bool,
    /// Trial pose the server validated this move with.
    pub pose_id: i32,
    /// Level the move was captured on; a level switch makes it stale.
    pub level: beichen_world::LevelId,
    /// Server tick at packet time (`ClientMove.tick`).
    pub tick: u64,
    /// Anticheat monotonic timestamp at packet time.
    pub ts_us: u64,
    /// Declared movement keys captured at packet time (updated if a late
    /// `ServerboundPlayerInput` arrives before `ClientTickEnd`).
    pub declared_input: Option<PlayerDeclaredInput>,
    /// Item-use slowdown snapshot `(using_item, speed_multiplier, can_sprint)`
    /// captured at packet time so a stale flush never mixes tick N with N+1.
    pub use_item: (bool, f32, bool),
    /// Solid entity colliders the server physics validated this move
    /// against (boats/shulkers), captured during the accepted move so
    /// the deferred evaluation never re-queries entity colliders.
    pub extra_boxes: Vec<Aabb>,
}

/// Whether a positional move from a modern (tick-ending) client may be
/// deferred to its `ClientTickEnd`. Deferred evaluation syncs the
/// anticheat feed to client-tick boundaries (one feed per tick, with
/// the tick's `PlayerInput` transitions already applied). When the
/// engine may set back this player (per-check mitigation gating),
/// positional moves evaluate immediately: a deferred setback would
/// land after movement plugin effects for the same packet.
pub const fn ac_should_defer_positional(modern_client_tick: bool, may_setback: bool) -> bool {
    modern_client_tick && !may_setback
}

/// Whether a buffered move can no longer be evaluated: a connection
/// teleport is awaiting its ack (the authoritative position was reset
/// under the claim), or the player switched levels since capture.
pub fn ac_pending_is_stale(
    pending: &AcPendingMove,
    level: beichen_world::LevelId,
    awaiting_teleport: bool,
) -> bool {
    awaiting_teleport || pending.level != level
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(level: beichen_world::LevelId) -> AcPendingMove {
        AcPendingMove {
            prev_pos: Vec3::new(0.0, 64.0, 0.0),
            pos: Vec3::new(0.2, 64.0, 0.0),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            has_pos: true,
            has_rot: true,
            sprinting: false,
            sneaking: false,
            pose_id: pose::STANDING,
            level,
            tick: 7,
            ts_us: 1_000,
            declared_input: None,
            use_item: (false, 0.2, false),
            extra_boxes: Vec::new(),
        }
    }

    #[test]
    fn deferral_is_modern_clients_only_and_never_when_setback_may_fire() {
        assert!(ac_should_defer_positional(true, false));
        assert!(
            !ac_should_defer_positional(true, true),
            "may-setback evaluates positional moves immediately"
        );
        assert!(
            !ac_should_defer_positional(false, false),
            "legacy/Bedrock clients never defer"
        );
        assert!(!ac_should_defer_positional(false, true));
    }

    #[test]
    fn pending_move_goes_stale_on_teleport_ack_or_level_switch() {
        let overworld = beichen_world::LevelId::OVERWORLD;
        let other = beichen_world::LevelId(1);
        let mv = pending(overworld);
        assert!(!ac_pending_is_stale(&mv, overworld, false));
        assert!(ac_pending_is_stale(&mv, overworld, true), "awaiting a teleport ack");
        assert!(ac_pending_is_stale(&mv, other, false), "level switched since capture");
    }

    #[test]
    fn player_box_scaled_matches_vanilla_dimensions_and_clamps_bounds() {
        let pos = Vec3::new(10.0, 64.0, -5.0);
        // Lil Bro (0.9): 0.54 x 1.62, half-width 0.27 (0.03 clearance vs unscaled 0.30).
        let b09 = player_box_scaled(pose::STANDING, pos, 0.9);
        assert!((b09.min_x - 9.73).abs() < 1e-9);
        assert!((b09.max_x - 10.27).abs() < 1e-9);
        assert!((b09.max_y - 65.62).abs() < 1e-9);
        // Default (1.0) matches player_box exactly.
        let b10 = player_box_scaled(pose::STANDING, pos, 1.0);
        let b_plain = player_box(pose::STANDING, pos);
        assert_eq!(b10, b_plain);
        // Big Bro (1.1): 0.66 x 1.98, half-width 0.33.
        let b11 = player_box_scaled(pose::STANDING, pos, 1.1);
        assert!((b11.max_x - 10.33).abs() < 1e-9);
        assert!((b11.max_y - 65.98).abs() < 1e-9);
        // Large scale (1.5): 0.90 x 2.70.
        let b15 = player_box_scaled(pose::STANDING, pos, 1.5);
        assert!((b15.max_x - 10.45).abs() < 1e-9);
        assert!((b15.max_y - 66.70).abs() < 1e-9);
        // Invalid/non-positive falls back to 1.0; out-of-range clamps to [MIN_SCALE, MAX_SCALE].
        assert_eq!(player_box_scaled(pose::STANDING, pos, f64::NAN), b_plain);
        assert_eq!(player_box_scaled(pose::STANDING, pos, 0.0), b_plain);
        let b_max = player_box_scaled(pose::STANDING, pos, 100.0);
        assert!((b_max.max_y - (64.0 + PLAYER_HEIGHT * crate::MAX_SCALE)).abs() < 1e-9);
        let b_min = player_box_scaled(pose::STANDING, pos, 0.001);
        assert!((b_min.max_y - (64.0 + PLAYER_HEIGHT * crate::MIN_SCALE)).abs() < 1e-9);
        // Scaled eye height matches pose_eye_height * scale.
        assert!((crate::pose_eye_height_scaled(pose::STANDING, 0.9) - 1.458).abs() < 1e-9);
        assert!((crate::pose_eye_height_scaled(pose::CROUCHING, 1.1) - 1.397).abs() < 1e-9);
    }

}
