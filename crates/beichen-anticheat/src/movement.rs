//! Zero-copy `mc-physics` movement verifier.
//!
//! Instead of cloning chunks into a shadow world, [`MovementVerifier::verify_tick`] borrows the
//! server's immutable `&impl mc_physics::BlockGetter` and runs a Grim-style discrete input-grid
//! simulation directly with `mc_physics::{collide, fluid, glide, kinematics, restitution}`.
//!
//! Because `BlockGetter` is shared immutably, a server can validate N players in parallel on a
//! worker pool and commit the resulting [`crate::Findings`] on the tick thread.

use std::collections::VecDeque;


/// Inbound `ServerboundMoveVehicle` packet data (`MH-062`).
#[derive(Clone, Copy, Debug)]
pub struct VehicleMoveInput {
    pub prev_pos: Vec3,
    pub pos: Vec3,
    pub half_extents: Vec3,
    pub on_ground: bool,
    pub vehicle_floats: bool,
    pub is_boat: bool,
    pub can_fly: bool,
    pub tick: u64,
}

impl MovementVerifier {
    /// Validate one `ServerboundMoveVehicle` packet against BoatFly / BoatSpeed (`MH-062`).
    #[inline(always)]
    pub fn verify_vehicle<G: BlockGetter>(
        &mut self,
        world: &G,
        input: &VehicleMoveInput,
        cfg: &MovementConfig,
    ) -> Findings {
        self.verify_vehicle_dyn(world, input, cfg)
    }

    /// Non-generic core of [`Self::verify_vehicle`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn verify_vehicle_dyn(
        &mut self,
        world: &dyn BlockGetter,
        input: &VehicleMoveInput,
        cfg: &MovementConfig,
    ) -> Findings {
        let mut out = Findings::new();
        if input.can_fly {
            self.boat_hover_streak = 0;
            self.boat_speed_streak = 0;
            return out;
        }
        if !input.pos.x.is_finite() || !input.pos.y.is_finite() || !input.pos.z.is_finite() {
            out.push(Finding {
                check: CheckKind::BoatFly,
                severity: 10.0,
                expected: 0.0,
                actual: 1.0,
                note: "non-finite vehicle position",
            });
            return out;
        }

        let is_bedrock = cfg.is_bedrock();
        if is_bedrock {
            if !self.was_in_vehicle && self.ticks_since_reset > 0 {
                self.transition_abstention_ticks = self
                    .transition_abstention_ticks
                    .max(cfg.bedrock.transition_abstention_ticks);
            }
            self.was_in_vehicle = true;
            if self.transition_abstention_ticks > 0 {
                self.transition_abstention_ticks -= 1;
                self.boat_hover_streak = 0;
                self.boat_speed_streak = 0;
                self.pos = input.pos;
                self.on_ground = input.on_ground;
                return out;
            }
        }

        let delta = v_sub(input.pos, input.prev_pos);
        // Bedrock boats measure 1.400 x 0.455 (half-extents 0.700, 0.2275, 0.700) vs Java 1.375 x 0.5625.
        let eff_half = if is_bedrock && input.is_boat {
            Vec3::new(
                input.half_extents.x.max(cfg.bedrock.boat_half_xz),
                cfg.bedrock.boat_half_y,
                input.half_extents.z.max(cfg.bedrock.boat_half_xz),
            )
        } else {
            input.half_extents
        };
        let new_box = Aabb::new(
            input.pos.x - eff_half.x,
            input.pos.y,
            input.pos.z - eff_half.z,
            input.pos.x + eff_half.x,
            input.pos.y + eff_half.y * 2.0,
            input.pos.z + eff_half.z,
        );
        let ectx = EntityCtx::moving(input.pos.y, false);
        let ground_probe = if is_bedrock {
            cfg.ground_probe.max(0.15)
        } else {
            cfg.ground_probe
        };
        let (_, down_flags) = collide_dyn(
            new_box,
            Vec3::new(0.0, -ground_probe, 0.0),
            0.0,
            false,
            world,
            &[],
            Some(ectx),
        );
        let real_on_ground = down_flags.on_ground;
        let fluid_box = if is_bedrock && input.vehicle_floats {
            Aabb::new(
                new_box.min_x,
                new_box.min_y - cfg.bedrock.boat_water_probe,
                new_box.min_z,
                new_box.max_x,
                new_box.max_y,
                new_box.max_z,
            )
        } else {
            new_box
        };
        // Boats float on water only (they sink in lava); non-boat floating mounts (striders)
        // legally walk/float on lava as well as water.
        let float_supported = if !input.vehicle_floats {
            false
        } else if input.is_boat {
            is_in_water_dyn(fluid_box, world)
        } else {
            is_in_water_dyn(fluid_box, world) || is_in_lava_dyn(fluid_box, world)
        };

        // 1. BoatFly: unsupported mid-air hovering or ascending.
        let ascend_thresh = if is_bedrock { 0.12 } else { 0.08 };
        if !real_on_ground && !float_supported {
            if delta.y > ascend_thresh {
                self.boat_hover_streak = self.boat_hover_streak.saturating_add(2);
            } else if delta.y >= -0.005 {
                self.boat_hover_streak = self.boat_hover_streak.saturating_add(1);
            } else {
                self.boat_hover_streak = 0;
            }
            if self.boat_hover_streak >= cfg.boat_hover_ticks {
                out.push(Finding {
                    check: CheckKind::BoatFly,
                    severity: (self.boat_hover_streak as f64 / cfg.boat_hover_ticks as f64)
                        .clamp(1.5, 10.0),
                    expected: -0.04,
                    actual: delta.y,
                    note: "vehicle hovering or ascending without ground/fluid support (boat_fly)",
                });
            }
        } else {
            self.boat_hover_streak = 0;
        }

        // 2. BoatSpeed: horizontal overspeed (respecting ice / packed_ice / blue_ice boats).
        let h_dist = h_len(delta);
        let on_ice = is_ice_below(world, input.pos);
        let max_h = if input.is_boat {
            if on_ice {
                cfg.boat_max_speed_ice
            } else {
                cfg.boat_max_speed_land_water
            }
        } else {
            cfg.mount_max_speed
        };
        if h_dist > max_h {
            self.boat_speed_streak = self.boat_speed_streak.saturating_add(1);
            if self.boat_speed_streak >= cfg.boat_speed_streak || h_dist > max_h * 2.0 {
                out.push(Finding {
                    check: CheckKind::BoatFly,
                    severity: (h_dist / max_h).clamp(1.5, 10.0),
                    expected: max_h,
                    actual: h_dist,
                    note: "vehicle horizontal speed exceeds vanilla limit (boat_speed)",
                });
            }
        } else {
            self.boat_speed_streak = 0;
        }

        self.pos = input.pos;
        self.on_ground = real_on_ground;
        out
    }
}

fn is_ice_below(world: &dyn BlockGetter, feet: Vec3) -> bool {
    let bx = feet.x.floor() as i32;
    let by = (feet.y - 0.15).floor() as i32;
    let bz = feet.z.floor() as i32;
    for dx in -1..=1 {
        for dz in -1..=1 {
            let name = world.block_state(BlockPos::new(bx + dx, by, bz + dz)).block().name();
            if matches!(
                name,
                "minecraft:ice"
                    | "minecraft:packed_ice"
                    | "minecraft:blue_ice"
                    | "minecraft:frosted_ice"
            ) {
                return true;
            }
        }
    }
    false
}

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::collide::{EntityCtx, collide_dyn, collides_with_anything_new_dyn};
use mc_physics::fluid::{
    FluidKind, block_bounce_restitution_dyn, block_jump_factor_dyn, block_speed_factor_dyn,
    fluid_height_dyn, honey_slide, is_in_lava_dyn, is_in_water_dyn, on_pos, stuck_modifiers,
};
use mc_physics::glide::update_fall_flying_movement;
use mc_physics::kinematics::{compute_modified_friction, friction_influenced_speed};
use mc_physics::restitution::{
    BounceInput, MoveCollisions, block_bounciness, restitute_movement_after_collisions,
};
use mc_physics::BlockGetter;
use mc_rules::mth::{cos, sin};

use crate::config::MovementConfig;
use crate::{CheckKind, Finding, Findings, h_len, v_len, v_sub};

const PLAYER_HALF_XZ: f64 = 0.3;
const PLAYER_HALF_Y: f64 = 0.9;
const BASE_GRAVITY: f64 = 0.08;
const SLOW_FALL_GRAVITY: f64 = 0.01;
const SPRINT_MULTIPLIER: f64 = 1.3;
const JUMP_Y: f64 = 0.42;
/// Max extra downward velocity (blocks/tick) the one-shot ballistic fall correction may
/// adopt after a prediction mismatch (see `verify_tick_dyn`). Downward-only: no upward,
/// horizontal, or impulse-derived velocity is ever adopted on mismatch.
const RECOVERY_MAX_FALL_V_SHIFT: f64 = 0.35;

/// One inbound client movement packet.
#[derive(Clone, Copy, Debug)]
pub struct ClientMove {
    /// Feet position `(x, y, z)` reported by the client.
    pub pos: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub sprinting: bool,
    pub sneaking: bool,
    /// Server tick index this packet is evaluated on.
    pub tick: u64,
}

/// Protocol 775 (`ServerboundPlayerInput`) declared movement inputs for O(1) single-step verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeclaredInput {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub shift: bool,
    pub sprint: bool,
}

impl DeclaredInput {
    #[inline]
    pub const fn axes(self) -> (i8, i8) {
        let fwd = (self.forward as i8) - (self.backward as i8);
        let strf = (self.left as i8) - (self.right as i8);
        (fwd, strf)
    }

    #[inline]
    pub const fn bitmask(self) -> u8 {
        (self.forward as u8)
            | ((self.backward as u8) << 1)
            | ((self.left as u8) << 2)
            | ((self.right as u8) << 3)
            | ((self.jump as u8) << 4)
            | ((self.shift as u8) << 5)
            | ((self.sprint as u8) << 6)
    }
}

/// Authoritative server-side movement context for the current tick.
#[derive(Clone, Debug)]
pub struct PlayerContext {
    /// Base `generic.movement_speed` attribute (vanilla default `0.1`).
    pub base_speed: f32,
    /// Speed potion level (`0` = none, `1` = Speed I, `2` = Speed II, ...).
    pub speed_level: u8,
    /// Slowness potion level (`0` = none).
    pub slowness_level: u8,
    /// Jump Boost level (`0` = none).
    pub jump_boost_level: u8,
    /// Levitation level (`0` = none).
    pub levitation_level: u8,
    pub slow_falling: bool,
    pub dolphins_grace: bool,
    pub weaving: bool,
    /// Depth Strider enchantment level (`0..=3`).
    pub depth_strider: u8,
    /// Swift Sneak enchantment level (`0..=3`).
    pub swift_sneak: u8,
    /// Client is actively using an item (eating, drinking, blocking, pulling bow).
    pub using_item: bool,
    /// `minecraft:use_effects.speed_multiplier` for the active item (vanilla default `0.2`).
    pub use_item_speed_multiplier: f32,
    /// `minecraft:use_effects.can_sprint` for the active item (vanilla default `false`).
    pub use_item_can_sprint: bool,
    pub may_fly: bool,
    pub flying: bool,
    /// True when the player is in Spectator mode or dead (noclip + free flight, `MH-058`).
    pub spectator: bool,
    /// Creative/spectator fly speed attribute (vanilla default `0.05`).
    pub fly_speed: f32,
    pub fall_flying: bool,
    /// Remaining ticks of firework boost while gliding.
    pub firework_boost_ticks: u32,
    pub in_vehicle: bool,
    /// True for boats/rafts/striders that legally float on water.
    pub vehicle_floats: bool,
    /// Entity-entity cramming/pushing happened nearby this tick.
    pub entity_push: bool,
    /// `Entity.maxUpStep()` (vanilla player `0.6`).
    pub step_height: f32,
    /// Half extents `(half_x, half_y, half_z)`; default `(0.3, 0.9, 0.3)`.
    pub half_extents: Vec3,
    /// Player's current RTT in ticks (used to widen the knockback consumption window).
    pub rtt_ticks: u32,
    /// Extra solid entity boxes (boats, shulkers) passed straight to `mc_physics::collide`.
    pub extra_boxes: Vec<Aabb>,
    /// Optional Protocol 775 `ServerboundPlayerInput` declared by the client.
    /// When `Some`, movement verification runs an O(1) exact-input check (+ local 1-tick edge
    /// transitions) instead of the legacy 72-combo grid search.
    pub declared_input: Option<DeclaredInput>,
    /// Remaining ticks of an active Riptide trident spin-attack (`0` = inactive).
    pub riptide_ticks: u32,
    /// Authoritative dimension identifier (transitions trigger Bedrock scoped abstention).
    pub dimension_id: i32,
    /// `minecraft:gravity` attribute (vanilla default `0.08`).
    pub gravity: f64,
    /// `minecraft:jump_strength` attribute (vanilla default `0.42`).
    pub jump_strength: f64,
    /// True when the player is actively swimming (`SWIMMING` pose/flag) in water.
    pub swimming: bool,
    /// True when the player can walk on top of powder snow (e.g. wearing leather boots).
    pub can_walk_on_powder_snow: bool,
}

impl PlayerContext {
    /// Effective per-tick gravity respecting custom `minecraft:gravity` attribute and Slow Falling.
    #[inline]
    pub fn effective_gravity(&self, falling: bool) -> f64 {
        let base = if self.gravity.is_finite() && self.gravity >= 0.0 {
            self.gravity
        } else {
            BASE_GRAVITY
        };
        if self.slow_falling && falling {
            base.min(SLOW_FALL_GRAVITY)
        } else {
            base
        }
    }

    /// Base vertical jump velocity respecting custom `minecraft:jump_strength` attribute.
    #[inline]
    pub fn effective_jump_strength(&self) -> f64 {
        if self.jump_strength.is_finite() && self.jump_strength >= 0.0 {
            self.jump_strength
        } else {
            JUMP_Y
        }
    }
    /// Effective `minecraft:use_effects.speed_multiplier` while using an item (vanilla default `0.2`).
    #[inline]
    pub fn effective_use_item_speed_multiplier(&self) -> f64 {
        if self.use_item_speed_multiplier.is_finite() {
            f64::from(self.use_item_speed_multiplier.clamp(0.0, 1.0))
        } else {
            0.2
        }
    }
}

impl Default for PlayerContext {
    fn default() -> Self {
        Self {
            base_speed: 0.1,
            speed_level: 0,
            slowness_level: 0,
            jump_boost_level: 0,
            levitation_level: 0,
            slow_falling: false,
            dolphins_grace: false,
            weaving: false,
            depth_strider: 0,
            swift_sneak: 0,
            using_item: false,
            use_item_speed_multiplier: 0.2,
            use_item_can_sprint: false,
            may_fly: false,
            flying: false,
            spectator: false,
            fly_speed: 0.05,
            fall_flying: false,
            firework_boost_ticks: 0,
            in_vehicle: false,
            vehicle_floats: false,
            entity_push: false,
            step_height: 0.6,
            half_extents: Vec3::new(PLAYER_HALF_XZ, PLAYER_HALF_Y, PLAYER_HALF_XZ),
            rtt_ticks: 2,
            extra_boxes: Vec::new(),
            declared_input: None,
            riptide_ticks: 0,
            dimension_id: 0,
            gravity: BASE_GRAVITY,
            jump_strength: JUMP_Y,
            swimming: false,
            can_walk_on_powder_snow: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingVelocity {
    vec: Vec3,
    sent_tick: u64,
    consumed: bool,
    /// True for `ClientboundExplodePacket` (additive to current velocity), false for `SetEntityMotion` (replacement).
    additive: bool,
    /// Optional monotonic `ClientboundPing` transaction ID pinning this velocity.
    tx_id: Option<i32>,
    /// Server tick on which `ServerboundPlay::Pong(tx_id)` confirmed receipt of this velocity.
    ack_tick: Option<u64>,
    /// True if the player occupied a stuck-in block (e.g. cobweb) when pushed or while pending.
    in_stuck: bool,
}

/// Compact diagnostic snapshot captured only when emitting a `Spider` or `Fly` finding.
/// Zero allocation and zero extra world lookups on non-flagging ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovementDiag {
    pub pos: Vec3,
    pub vel_y: f64,
    pub block_below: &'static str,
    pub support: bool,
    pub self_g: bool,
    pub cli_g: bool,
    pub declared_input: Option<DeclaredInput>,
    pub pending_combined_edge: Option<(i8, i8, bool, bool, bool)>,
    pub extra_boxes: usize,
}

/// Per-player movement verification state.
#[derive(Clone, Debug)]
pub struct MovementVerifier {
    /// Last accepted feet position.
    pub pos: Vec3,
    /// Predicted post-tick velocity carried into the next tick.
    pub vel: Vec3,
    /// Authoritative ground flag from last tick.
    pub on_ground: bool,
    /// Accumulated fall distance for powder-snow collision context.
    pub fall_distance: f64,
    /// Whether the player was in a fluid last tick (for fluid-exit allowances).
    was_in_fluid: bool,
    /// Last winning input `(forward, strafe, sprint, jump, sneak)`.
    last_input: (i8, i8, bool, bool, bool),
    /// Consecutive ticks claiming `on_ground = true` with no physical support.
    ground_spoof_streak: u32,
    /// Consecutive ticks hovering flat directly on fluid without sinking.
    fluid_hover_streak: u32,
    /// Consecutive ticks hovering unsupported in a vehicle.
    boat_hover_streak: u32,
    /// Consecutive ticks exceeding vehicle horizontal speed (`MH-062`).
    boat_speed_streak: u32,
    /// Consecutive ticks hovering flat in mid-air.
    air_hover_streak: u32,
    /// Smooth horizontal failure buffer (reduces 1-tick micro-jitter false positives).
    /// Separate from `buffer_v` so a vertical-only edge cannot poison horizontal evidence
    /// (and vice versa); each decays independently by `cfg.buffer_decay` per clean tick.
    buffer_h: f64,
    /// Smooth vertical failure buffer (see `buffer_h`).
    buffer_v: f64,
    /// `best.applied` displacement of the most recent grid-verified tick, if any.
    /// `None` on fast-path returns and after `reset`.
    last_prediction: Option<Vec3>,
    /// Server velocity (additive vector or replacement) actually consumed by the winning
    /// prediction on the most recent tick; only set on an accepted (in-tolerance) match.
    matched_impulse: Option<Vec3>,
    /// `(horizontal, vertical)` collision flags of the winning prediction on the most
    /// recent grid-verified tick; `(false, false)` when unavailable / fast path.
    prediction_collision: (bool, bool),
    /// Whether the one-shot ballistic fall correction has been used in the current
    /// continuous mismatch episode. Latched on use; cleared only by a clean tick, a
    /// verified exact-support landing, or `reset` — never re-armed mid-episode.
    fall_recovery_used: bool,
    /// Combined jump+sprint+axes edge input already granted once and not yet observed in
    /// `declared_input` (packet-ordering catch-up). Blocks re-granting the same combined
    /// edge every tick so it stays a one-shot transition allowance, not an always-on input.
    pending_combined_edge: Option<(i8, i8, bool, bool, bool)>,
    /// Snapshot of `ctx.declared_input` when `pending_combined_edge` was granted,
    /// so a subsequent changed/mismatched `PlayerInput` clears the spent edge
    /// instead of deadlocking until the player repeats the exact 4-tuple.
    pending_combined_edge_decl: Option<DeclaredInput>,
    /// Queue of server-sent teleports awaiting client ack.
    pending_teleports: VecDeque<Vec3>,
    /// Queue of server-sent knockback/explosion velocities awaiting client execution.
    pending_velocities: VecDeque<PendingVelocity>,
    /// Number of ticks processed since spawn/last teleport.
    ticks_since_reset: u64,
    /// Previous tick's Speed/Slowness/Levitation amplifier levels (`MH-080`, `MH-055`).
    last_speed_level: u8,
    last_slowness_level: u8,
    last_levitation_level: u8,
    effect_grace_ticks: u8,
    /// Elytra glide transition tracking (`MH-078`).
    was_fall_flying: bool,
    elytra_grace_ticks: u8,
    /// Server-tracked firework boost grace (covers RTT while rocket boosts player).
    firework_grace_ticks: u8,
    /// Item-use transition tracking (prevents RTT NoSlow/Speed FPs when starting/releasing items).
    was_using_item: bool,
    use_item_grace_ticks: u8,
    /// Consecutive ticks moving at unslowed speed while `effective_using_item` is true.
    /// Requiring >= 3 consecutive ticks prevents 1-2 tick `MovePlayerPos`/`RELEASE_USE_ITEM`
    /// ordering races from flagging NoSlow while still catching real cheats within 150ms.
    noslow_streak: u8,
    /// Whether the player's AABB intersected a stuck-in block (e.g. cobweb) last tick (`MH-079`).
    was_in_stuck_block: bool,
    /// Consecutive unsupported upward ticks while horizontally adjacent to a solid wall.
    spider_ticks: u32,
    /// Alternate vanilla-legal vertical velocity from ending the prior tick inside a climbable
    /// block (holding/releasing Space) or hitting a water/lava ledge auto-hop probe.
    alt_climb_vel_y: Option<f64>,
    /// Diagnostic snapshot captured only when `Spider` or `Fly` is emitted on the latest tick.
    last_diag: Option<MovementDiag>,
    /// Most recent realized/expected horizontal KB ratio (for behavioral micro-velocity telemetry).
    last_kb_ratio: Option<f32>,
    // ---- Bedrock-only physics envelope state (zero cost on Native/TranslatedJava) ----
    /// Cumulative unpredicted vertical drift absorbed by BDS `0.5`-block rewind slack.
    bedrock_drift_y: f64,
    /// Previous tick's effective half-extents for pose/hitbox transition detection.
    last_half_extents: Vec3,
    was_sneaking: bool,
    pose_grace_ticks: u8,
    pose_max_eye_shift: f64,
    pose_air_up_budget_used: f64,
    /// Bubble column upward/downward entry/exit grace counters.
    bubble_up_grace_ticks: u8,
    bubble_down_grace_ticks: u8,
    was_on_soul_sand: bool,
    last_firework_boost_ticks: u32,
    /// Server-linked Wind Charge / explosion impulse grace and velocity envelope.
    impulse_grace_ticks: u8,
    impulse_envelope_y: f64,
    impulse_envelope_h: f64,
    /// Riptide trident spin-attack 20-tick movement grace.
    riptide_grace_ticks: u8,
    last_riptide_ticks: u32,
    /// Scoped transition abstention window (dimension, mount/dismount, gamemode, KB/TP).
    transition_abstention_ticks: u8,
    was_in_vehicle: bool,
    was_may_fly: bool,
    was_flying: bool,
    was_spectator: bool,
    last_dimension_id: i32,
}

impl MovementVerifier {
    pub fn new(spawn_pos: Vec3, on_ground: bool) -> Self {
        Self {
            pos: spawn_pos,
            vel: Vec3::ZERO,
            on_ground,
            fall_distance: 0.0,
            was_in_fluid: false,
            last_input: (0, 0, false, false, false),
            ground_spoof_streak: 0,
            fluid_hover_streak: 0,
            boat_hover_streak: 0,
            boat_speed_streak: 0,
            air_hover_streak: 0,
            buffer_h: 0.0,
            buffer_v: 0.0,
            last_prediction: None,
            matched_impulse: None,
            prediction_collision: (false, false),
            fall_recovery_used: false,
            pending_combined_edge: None,
            pending_combined_edge_decl: None,
            pending_teleports: VecDeque::with_capacity(8),
            pending_velocities: VecDeque::with_capacity(8),
            ticks_since_reset: 0,
            last_speed_level: 0,
            last_slowness_level: 0,
            last_levitation_level: 0,
            effect_grace_ticks: 0,
            was_fall_flying: false,
            elytra_grace_ticks: 0,
            firework_grace_ticks: 0,
            was_using_item: false,
            use_item_grace_ticks: 0,
            noslow_streak: 0,
            was_in_stuck_block: false,
            spider_ticks: 0,
            alt_climb_vel_y: None,
            last_diag: None,
            last_kb_ratio: None,
            bedrock_drift_y: 0.0,
            last_half_extents: Vec3::new(PLAYER_HALF_XZ, PLAYER_HALF_Y, PLAYER_HALF_XZ),
            was_sneaking: false,
            pose_grace_ticks: 0,
            pose_max_eye_shift: 0.40,
            pose_air_up_budget_used: 0.0,
            bubble_up_grace_ticks: 0,
            bubble_down_grace_ticks: 0,
            was_on_soul_sand: false,
            last_firework_boost_ticks: 0,
            impulse_grace_ticks: 0,
            impulse_envelope_y: 0.0,
            impulse_envelope_h: 0.0,
            riptide_grace_ticks: 0,
            last_riptide_ticks: 0,
            transition_abstention_ticks: 0,
            was_in_vehicle: false,
            was_may_fly: false,
            was_flying: false,
            was_spectator: false,
            last_dimension_id: 0,
        }
    }

    /// Take and clear the latest realized-vs-expected horizontal knockback ratio (if any).
    pub fn take_last_kb_ratio(&mut self) -> Option<f32> {
        self.last_kb_ratio.take()
    }

    /// Winning prediction displacement (`best.applied`) of the most recent grid-verified
    /// `verify_tick_dyn` call; `None` when that call took a fast path (teleport ack,
    /// spectator, vehicle/fly/elytra early return, stationary fast path, ...) or after `reset`.
    pub fn last_prediction(&self) -> Option<Vec3> {
        self.last_prediction
    }

    /// Server velocity (additive vector or replacement) consumed by the winning prediction
    /// on the most recent tick; `None` unless that tick was an accepted in-tolerance match
    /// that used a pending server impulse. Cleared at the start of every `verify_tick_dyn`
    /// call and on `reset`.
    pub(crate) fn matched_impulse(&self) -> Option<Vec3> {
        self.matched_impulse
    }

    /// `(horizontal, vertical)` collision flags of the winning prediction on the most
    /// recent grid-verified tick; `(false, false)` on fast paths / when unavailable.
    pub(crate) fn prediction_collision(&self) -> (bool, bool) {
        self.prediction_collision
    }

    /// Compact diagnostic snapshot captured if the most recent `verify_tick_dyn` emitted
    /// `Spider` or `Fly` (preserved across setback `reset()` until the next `verify_tick_dyn`).
    pub fn last_diag(&self) -> Option<MovementDiag> {
        self.last_diag
    }

    fn record_move_diag(
        &mut self,
        world: &dyn BlockGetter,
        pos: Vec3,
        support: bool,
        cli_g: bool,
        declared_input: Option<DeclaredInput>,
        extra_boxes: usize,
    ) {
        let block_below = world
            .block_state(BlockPos::new(
                pos.x.floor() as i32,
                (pos.y - 0.1).floor() as i32,
                pos.z.floor() as i32,
            ))
            .block()
            .name();
        self.last_diag = Some(MovementDiag {
            pos,
            vel_y: self.vel.y,
            block_below,
            support,
            self_g: self.on_ground,
            cli_g,
            declared_input,
            pending_combined_edge: self.pending_combined_edge,
            extra_boxes,
        });
    }

    /// Confirm a monotonic `ClientboundPing` transaction upon receiving `ServerboundPlay::Pong(tx_id)`.
    /// Any pending velocity pinned at `id <= tx_id` (wrapping) now has a tight `ack_tick + 3` deadline.
    pub fn ack_transaction(&mut self, tx_id: i32, tick: u64) {
        for pv in &mut self.pending_velocities {
            if let Some(id) = pv.tx_id
                && tx_id.wrapping_sub(id) >= 0
                && pv.ack_tick.is_none()
            {
                pv.ack_tick = Some(tick);
            }
        }
    }

    /// Record a server-sent `ClientboundPlayerPositionPacket`. The matching client move snaps state
    /// and skips simulation for that tick.
    pub fn push_teleport(&mut self, pos: Vec3) {
        if self.pending_teleports.len() >= 16 {
            self.pending_teleports.pop_front();
        }
        self.pending_teleports.push_back(pos);
    }

    /// Confirm a server teleport upon receiving `ServerboundAcceptTeleportation`.
    /// Pops up to the matching queued teleport (if any) and resets verifier state to `pos`.
    pub fn ack_teleport(&mut self, pos: Vec3, on_ground: bool) {
        if let Some(idx) = self
            .pending_teleports
            .iter()
            .position(|tp| v_len(v_sub(pos, *tp)) < 0.5)
        {
            for _ in 0..=idx {
                self.pending_teleports.pop_front();
            }
        }
        self.reset(pos, on_ground);
        // Honored exclusively in Bedrock mode for scoped post-teleport abstention.
        self.transition_abstention_ticks = self.transition_abstention_ticks.max(5);
    }

    /// Note an active attached firework rocket boost on an Elytra-gliding player.
    pub fn record_firework_boost(&mut self, grace_ticks: u8) {
        self.firework_grace_ticks = self.firework_grace_ticks.max(grace_ticks);
    }

    /// Note a canceled / rolled-back Elytra firework rocket (Bedrock 6-tick rollback grace).
    pub fn record_firework_cancel(&mut self, grace_ticks: u8) {
        self.firework_grace_ticks = self.firework_grace_ticks.max(grace_ticks);
        self.elytra_grace_ticks = self.elytra_grace_ticks.max(grace_ticks);
    }

    /// Record a server Wind Charge impulse (links additive impulse tracking to Bedrock's
    /// Wind Charge vertical/horizontal impulse envelope).
    pub fn record_wind_charge_impulse(&mut self, vel: Vec3, tick: u64) {
        self.push_explosion_velocity_tx(vel, tick, None);
    }

    /// Record a Riptide trident spin-attack launch (20-tick Bedrock movement grace).
    pub fn record_riptide_launch(&mut self) {
        self.riptide_grace_ticks = self.riptide_grace_ticks.max(20);
    }

    /// Arm a scoped transition abstention window (honored only in Bedrock mode).
    pub fn arm_transition_abstention(&mut self, ticks: u8) {
        self.transition_abstention_ticks = self.transition_abstention_ticks.max(ticks);
    }

    /// Notify verifier of a dimension change, resetting anchor and arming Bedrock abstention.
    pub fn notify_dimension_change(&mut self, spawn_pos: Vec3, on_ground: bool) {
        self.reset(spawn_pos, on_ground);
        self.transition_abstention_ticks = self.transition_abstention_ticks.max(5);
    }

    /// Notify verifier of a gamemode change (arms 5-tick Bedrock transition abstention).
    pub fn notify_gamemode_change(&mut self) {
        self.transition_abstention_ticks = self.transition_abstention_ticks.max(5);
    }

    /// Notify verifier of a mount/dismount event (arms 5-tick Bedrock transition abstention).
    pub fn notify_mount_change(&mut self) {
        self.transition_abstention_ticks = self.transition_abstention_ticks.max(5);
    }

    /// Record a server-sent `ClientboundSetEntityMotionPacket` (replaces client velocity).
    pub fn push_velocity(&mut self, vel: Vec3, tick: u64) {
        self.push_velocity_tx(vel, tick, None);
    }

    /// Transaction-pinned variant of [`Self::push_velocity`].
    pub fn push_velocity_tx(&mut self, vel: Vec3, tick: u64, tx_id: Option<i32>) {
        // Honored exclusively in Bedrock mode for scoped post-knockback abstention.
        if v_len(vel) >= 0.05 {
            self.transition_abstention_ticks = self.transition_abstention_ticks.max(5);
        }
        if let Some(last) = self.pending_velocities.back_mut()
            && !last.consumed
            && !last.additive
            && last.sent_tick == tick
        {
            // Client executes only the latest replacement velocity from a same-tick burst.
            last.vec = vel;
            last.in_stuck |= self.was_in_stuck_block;
            if tx_id.is_some() {
                last.tx_id = tx_id;
            }
            return;
        }
        if self.pending_velocities.len() >= 16 {
            self.pending_velocities.pop_front();
        }
        self.pending_velocities.push_back(PendingVelocity {
            vec: vel,
            sent_tick: tick,
            consumed: false,
            additive: false,
            tx_id,
            ack_tick: None,
            in_stuck: self.was_in_stuck_block,
        });
    }

    /// Record a server-sent `ClientboundExplodePacket` knockback delta (adds to client velocity, `MH-053`/`MH-037`).
    pub fn push_explosion_velocity(&mut self, vel: Vec3, tick: u64) {
        self.push_explosion_velocity_tx(vel, tick, None);
    }

    /// Transaction-pinned variant of [`Self::push_explosion_velocity`].
    pub fn push_explosion_velocity_tx(&mut self, vel: Vec3, tick: u64, tx_id: Option<i32>) {
        // Link server Wind Charge / explosion impulse to Bedrock's vertical/horizontal envelope.
        self.impulse_grace_ticks = self.impulse_grace_ticks.max(10);
        self.impulse_envelope_y = self
            .impulse_envelope_y
            .max((vel.y.abs() * 1.4 + 0.55).max(1.5));
        self.impulse_envelope_h = self
            .impulse_envelope_h
            .max((h_len(vel) * 1.4 + 0.5).max(1.8));
        if self.pending_velocities.len() >= 16 {
            self.pending_velocities.pop_front();
        }
        self.pending_velocities.push_back(PendingVelocity {
            vec: vel,
            sent_tick: tick,
            consumed: false,
            additive: true,
            tx_id,
            ack_tick: None,
            in_stuck: self.was_in_stuck_block,
        });
    }

    /// Immediately reset position/velocity (e.g. after a setback or respawn).
    pub fn reset(&mut self, pos: Vec3, on_ground: bool) {
        self.pos = pos;
        self.vel = Vec3::ZERO;
        self.on_ground = on_ground;
        self.fall_distance = 0.0;
        self.ground_spoof_streak = 0;
        self.fluid_hover_streak = 0;
        self.boat_hover_streak = 0;
        self.boat_speed_streak = 0;
        self.air_hover_streak = 0;
        self.noslow_streak = 0;
        self.buffer_h = 0.0;
        self.buffer_v = 0.0;
        self.last_prediction = None;
        self.matched_impulse = None;
        self.prediction_collision = (false, false);
        self.fall_recovery_used = false;
        self.pending_combined_edge = None;
        self.pending_combined_edge_decl = None;
        self.pending_velocities.clear();
        self.ticks_since_reset = 0;
        self.spider_ticks = 0;
        self.alt_climb_vel_y = None;
        self.bedrock_drift_y = 0.0;
        self.pose_air_up_budget_used = 0.0;
        self.bubble_up_grace_ticks = 0;
        self.bubble_down_grace_ticks = 0;
        self.impulse_grace_ticks = 0;
        self.impulse_envelope_y = 0.0;
        self.impulse_envelope_h = 0.0;
        self.riptide_grace_ticks = 0;
    }

    /// Verify one client movement packet against `world`.
    #[inline(always)]
    pub fn verify_tick<G: BlockGetter>(
        &mut self,
        world: &G,
        client: &ClientMove,
        ctx: &PlayerContext,
        cfg: &MovementConfig,
    ) -> Findings {
        self.verify_tick_dyn(world, client, ctx, cfg)
    }

    /// Non-generic core of [`Self::verify_tick`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn verify_tick_dyn(
        &mut self,
        world: &dyn BlockGetter,
        client: &ClientMove,
        ctx: &PlayerContext,
        cfg: &MovementConfig,
    ) -> Findings {
        let mut out = Findings::new();
        let is_bedrock = cfg.is_bedrock();
        // Per-tick diagnostics reset: fast-path returns below leave these cleared.
        self.last_prediction = None;
        self.matched_impulse = None;
        self.prediction_collision = (false, false);
        self.last_diag = None;
        // Snapshot before any consumption this tick: the fall correction below is
        // only eligible when no server impulse was queued at tick start.
        let kb_queued_at_start = !self.pending_velocities.is_empty();

        // 0. Guard non-finite position or rotation before any state update so `self.vel` can never poison to NaN.
        // `MH-080` / `MH-055`: grant a short RTT transition window whenever Speed/Slowness/Levitation
        // potion levels change so applying/clearing effects mid-move never false-flags before the
        // client receives the effect update.
        if ctx.speed_level != self.last_speed_level
            || ctx.slowness_level != self.last_slowness_level
            || ctx.levitation_level != self.last_levitation_level
        {
            self.last_speed_level = ctx.speed_level;
            self.last_slowness_level = ctx.slowness_level;
            self.last_levitation_level = ctx.levitation_level;
            self.effect_grace_ticks = self.effect_grace_ticks.max(ctx.rtt_ticks.saturating_add(4).clamp(4, 10) as u8);
        } else if self.effect_grace_ticks > 0 {
            self.effect_grace_ticks -= 1;
        }
        // `MH-078`: track Elytra fall-flying deploy / jump-cancel transition grace.
        // Bedrock gets 6-tick jump-cancel / canceled-firework rollback grace; Java keeps 1 tick.
        let elytra_toggled = ctx.fall_flying != self.was_fall_flying;
        if elytra_toggled {
            self.was_fall_flying = ctx.fall_flying;
            self.elytra_grace_ticks = if is_bedrock {
                self.elytra_grace_ticks.max(cfg.bedrock.elytra_transition_grace_ticks)
            } else {
                1
            };
        } else if self.elytra_grace_ticks > 0 {
            self.elytra_grace_ticks -= 1;
        }
        // Track item-use start/stop RTT transition grace so starting/releasing shields,
        // food, or bows mid-sprint does not false-flag NoSlow/Speed.
        if ctx.using_item != self.was_using_item {
            self.was_using_item = ctx.using_item;
            if self.ticks_since_reset > 0 {
                self.use_item_grace_ticks = self
                    .use_item_grace_ticks
                    .max(ctx.rtt_ticks.saturating_add(1).clamp(2, 6) as u8);
            }
        } else if self.use_item_grace_ticks > 0 {
            self.use_item_grace_ticks -= 1;
        }
        if self.firework_grace_ticks > 0 {
            self.firework_grace_ticks -= 1;
        }
        if !client.pos.x.is_finite()
            || !client.pos.y.is_finite()
            || !client.pos.z.is_finite()
            || !client.y_rot.is_finite()
            || !client.x_rot.is_finite()
        {
            out.push(Finding {
                check: CheckKind::Speed,
                severity: 10.0,
                expected: 0.0,
                actual: 1.0,
                note: "non-finite client position or rotation",
            });
            return out;
        }

        // 1. Teleport acknowledgement match (Bedrock uses BDS 0.5-block rewind threshold for f32 eye conversion).
        let tp_eps = if is_bedrock {
            cfg.bedrock.bds_pos_epsilon
        } else {
            1.0e-3
        };
        if let Some(idx) = self
            .pending_teleports
            .iter()
            .position(|tp| v_len(v_sub(client.pos, *tp)) < tp_eps)
        {
            for _ in 0..=idx {
                self.pending_teleports.pop_front();
            }
            self.reset(client.pos, client.on_ground);
            if is_bedrock {
                self.transition_abstention_ticks = cfg.bedrock.transition_abstention_ticks;
            }
            return out;
        }

        // `MH-058`: Spectator / dead players noclip and fly freely; resync position & skip all checks.
        if ctx.spectator {
            if is_bedrock {
                self.was_spectator = true;
            }
            self.reset(client.pos, client.on_ground);
            return out;
        }

        let mut half = ctx.half_extents;
        let eff_step_height = if is_bedrock && (ctx.step_height - 0.6).abs() < 1.0e-4 {
            cfg.bedrock.step_height
        } else {
            ctx.step_height
        };
        if is_bedrock {
            if client.sneaking && half.y > 0.75 {
                half.y = 0.75;
            }
            if ctx.fall_flying && half.y > 0.3 {
                half.y = 0.3;
            }
        }
        let old_box = player_aabb(self.pos, half);
        let new_box = player_aabb(client.pos, half);
        let actual_delta = v_sub(client.pos, self.pos);
        let ectx = EntityCtx {
            entity_bottom: self.pos.y,
            descending: client.sneaking,
            can_walk_on_powder_snow: ctx.can_walk_on_powder_snow,
            fall_distance: self.fall_distance,
            can_stand_on_lava: false,
        };

        // Sanity guard on absurd teleport-scale moves (e.g. > 100 blocks in a tick without TP).
        if !actual_delta.x.is_finite()
            || !actual_delta.y.is_finite()
            || !actual_delta.z.is_finite()
            || v_len(actual_delta) > 64.0
        {
            out.push(Finding {
                check: CheckKind::Speed,
                severity: 10.0,
                expected: 1.0,
                actual: v_len(actual_delta),
                note: "extreme single-tick displacement without teleport",
            });
            // Advance state to the finite client position so Alert/Shadow mode does not freeze
            // `self.pos` at stale pre-teleport coordinates and spam every subsequent tick.
            // In Mitigate mode, `AnticheatEngine::on_move` rolls back to `last_valid_pos` on setback.
            if client.pos.x.is_finite() && client.pos.y.is_finite() && client.pos.z.is_finite() {
                self.reset(client.pos, client.on_ground);
            }
            return out;
        }

        // Bedrock-only transition, pose, firework-cancel, riptide, and scoped abstention updates.
        let mut in_water_pre: Option<bool> = None;
        if is_bedrock {
            // Detect canceled firework rollback (boost dropped abruptly from >1 to 0).
            if self.last_firework_boost_ticks > 1 && ctx.firework_boost_ticks == 0 {
                self.firework_grace_ticks = self
                    .firework_grace_ticks
                    .max(cfg.bedrock.elytra_transition_grace_ticks);
                self.elytra_grace_ticks = self
                    .elytra_grace_ticks
                    .max(cfg.bedrock.elytra_transition_grace_ticks);
            }
            self.last_firework_boost_ticks = ctx.firework_boost_ticks;

            // Detect Riptide trident spin-attack launch (20-tick movement grace).
            if ctx.riptide_ticks > 0 && self.last_riptide_ticks == 0 {
                self.riptide_grace_ticks = self
                    .riptide_grace_ticks
                    .max(cfg.bedrock.riptide_grace_ticks);
            }
            self.last_riptide_ticks = ctx.riptide_ticks;

            if self.ticks_since_reset == 0 {
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
                self.was_in_vehicle = ctx.in_vehicle;
                self.was_may_fly = ctx.may_fly;
                self.was_flying = ctx.flying;
                self.last_dimension_id = ctx.dimension_id;
                if self.was_spectator {
                    self.was_spectator = false;
                    self.transition_abstention_ticks = self
                        .transition_abstention_ticks
                        .max(cfg.bedrock.transition_abstention_ticks);
                }
            } else {
                // Scoped transition abstention: dimension change, mount/dismount, or gamemode/flight change.
                if ctx.in_vehicle != self.was_in_vehicle
                    || ctx.may_fly != self.was_may_fly
                    || ctx.flying != self.was_flying
                    || self.was_spectator
                    || ctx.dimension_id != self.last_dimension_id
                {
                    self.transition_abstention_ticks = self
                        .transition_abstention_ticks
                        .max(cfg.bedrock.transition_abstention_ticks);
                }
                self.was_in_vehicle = ctx.in_vehicle;
                self.was_may_fly = ctx.may_fly;
                self.was_flying = ctx.flying;
                self.was_spectator = false;
                self.last_dimension_id = ctx.dimension_id;

                let iw = is_in_water_dyn(old_box, world);
                in_water_pre = Some(iw);
                let half_changed = (half.y - self.last_half_extents.y).abs() > 0.01;
                let sneak_changed = client.sneaking != self.was_sneaking;
                let swim_edge = iw != self.was_in_fluid;
                if half_changed || sneak_changed || swim_edge || elytra_toggled {
                    self.pose_grace_ticks = self
                        .pose_grace_ticks
                        .max(cfg.bedrock.pose_transition_grace_ticks);
                    let involves_low_pose =
                        half.y <= 0.35 || self.last_half_extents.y <= 0.35 || swim_edge || elytra_toggled;
                    self.pose_max_eye_shift = if involves_low_pose { 1.45 } else { 0.40 };
                } else if self.pose_grace_ticks > 0 {
                    self.pose_grace_ticks -= 1;
                }
            }

            if self.transition_abstention_ticks > 0 {
                self.transition_abstention_ticks -= 1;
                let iw = in_water_pre.unwrap_or_else(|| is_in_water_dyn(old_box, world));
                let il = is_in_lava_dyn(old_box, world);
                let (_, down_flags) = collide_dyn(
                    new_box,
                    Vec3::new(0.0, -cfg.ground_probe, 0.0),
                    0.0,
                    false,
                    world,
                    &ctx.extra_boxes,
                    Some(EntityCtx { entity_bottom: client.pos.y, ..ectx }),
                );
                self.ground_spoof_streak = 0;
                self.fluid_hover_streak = 0;
                self.air_hover_streak = 0;
                self.boat_hover_streak = 0;
                self.buffer_h = 0.0;
                self.buffer_v = 0.0;
                self.fall_recovery_used = false;
                self.bedrock_drift_y = 0.0;
                let clamp_len = v_len(actual_delta);
                self.vel = if clamp_len > 4.0 {
                    let s = 4.0 / clamp_len;
                    Vec3::new(actual_delta.x * s, actual_delta.y * s, actual_delta.z * s)
                } else {
                    actual_delta
                };
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
                self.spider_ticks = 0;
                self.alt_climb_vel_y = None;
                self.advance_state(client, actual_delta, down_flags.on_ground, iw || il, false);
                return out;
            }
        }

        // 1b. `MH-002` stationary ultra-fast-path: when a grounded player did not move at all
        // and has no pending knockback/flight/vehicle state, verify ground support with a single
        // probe and skip fluid/climbable/stuck scans + the 72-input simulation grid entirely.
        if actual_delta.x == 0.0
            && actual_delta.y == 0.0
            && actual_delta.z == 0.0
            && self.on_ground
            && client.on_ground
            && self.pending_velocities.is_empty()
            && !ctx.in_vehicle
            && !ctx.flying
            && !ctx.fall_flying
            && !ctx.spectator
            && self.vel.x.abs() < 0.003
            && self.vel.z.abs() < 0.003
            && self.ticks_since_reset > 1
        {
            let (_, down_flags) = collide_dyn(
                old_box,
                Vec3::new(0.0, -cfg.ground_probe, 0.0),
                0.0,
                false,
                world,
                &ctx.extra_boxes,
                Some(EntityCtx { entity_bottom: client.pos.y, ..ectx }),
            );
            if down_flags.on_ground {
                self.ground_spoof_streak = 0;
                self.fluid_hover_streak = 0;
                self.air_hover_streak = 0;
                self.boat_hover_streak = 0;
                self.noslow_streak = 0;
                self.buffer_h = (self.buffer_h - cfg.buffer_decay).max(0.0);
                self.buffer_v = (self.buffer_v - cfg.buffer_decay).max(0.0);
                self.fall_recovery_used = false;
                self.last_input = (0, 0, false, false, false);
                self.vel = Vec3::new(0.0, -0.0784, 0.0);
                self.spider_ticks = 0;
                self.alt_climb_vel_y = None;
                self.advance_state(client, Vec3::ZERO, true, false, false);
                return out;
            }
        }

        // 2. Phase / Clip check: did the client enter or pass through solid blocks?
        if self.ticks_since_reset > 0 && !ctx.may_fly && !ctx.in_vehicle {
            let (phase_old, phase_new) = if is_bedrock && (self.pose_grace_ticks > 0 || self.riptide_grace_ticks > 0) {
                let mut ph = Vec3::new(
                    half.x.min(self.last_half_extents.x),
                    half.y.min(self.last_half_extents.y),
                    half.z.min(self.last_half_extents.z),
                );
                if self.riptide_grace_ticks > 0
                    || in_water_pre.unwrap_or(false)
                    || self.was_in_fluid
                {
                    ph.y = ph.y.min(0.3);
                }
                (player_aabb(self.pos, ph), player_aabb(client.pos, ph))
            } else {
                (old_box, new_box)
            };
            let (clipped, _) = collide_dyn(
                phase_old,
                actual_delta,
                eff_step_height,
                self.on_ground,
                world,
                &ctx.extra_boxes,
                Some(ectx),
            );
            let clip_diff = v_len(v_sub(actual_delta, clipped));
            if clip_diff > cfg.phase_tolerance
                && collides_with_anything_new_dyn(phase_old, phase_new, world, &ctx.extra_boxes, Some(ectx))
            {
                // Bedrock bamboo / pointed_dripstone XZ sub-block offset differs from Java
                // (the server's own shapes are now per-column offset-correct via
                // mc-physics, so Java clients need no exemption); mask only those
                // blocks, only for Bedrock clients, and re-verify so real solid
                // walls still trigger Phase.
                let mut real_phase = true;
                let mut final_clip_diff = clip_diff;
                let mut final_clipped_len = v_len(clipped);
                if is_bedrock {
                    let swept = Aabb::new(
                        phase_old.min_x.min(phase_new.min_x),
                        phase_old.min_y.min(phase_new.min_y),
                        phase_old.min_z.min(phase_new.min_z),
                        phase_old.max_x.max(phase_new.max_x),
                        phase_old.max_y.max(phase_new.max_y),
                        phase_old.max_z.max(phase_new.max_z),
                    );
                    if aabb_touches_offset_block(swept, world) {
                        let masked = OffsetBlockMaskWorld(world);
                        let (m_clipped, _) = collide_dyn(
                            phase_old,
                            actual_delta,
                            eff_step_height,
                            self.on_ground,
                            &masked,
                            &ctx.extra_boxes,
                            Some(ectx),
                        );
                        let m_diff = v_len(v_sub(actual_delta, m_clipped));
                        if m_diff <= cfg.phase_tolerance
                            || !collides_with_anything_new_dyn(
                                phase_old,
                                phase_new,
                                &masked,
                                &ctx.extra_boxes,
                                Some(ectx),
                            )
                        {
                            real_phase = false;
                        } else {
                            final_clip_diff = m_diff;
                            final_clipped_len = v_len(m_clipped);
                        }
                    }
                }
                if real_phase {
                    out.push(Finding {
                        check: CheckKind::Phase,
                        severity: (final_clip_diff / cfg.phase_tolerance).min(10.0),
                        expected: final_clipped_len,
                        actual: v_len(actual_delta),
                        note: "moved through or inside solid block collider",
                    });
                }
            }
        }

        let in_water = in_water_pre.unwrap_or_else(|| is_in_water_dyn(old_box, world));
        let in_lava = is_in_lava_dyn(old_box, world);
        let in_fluid = in_water || in_lava;
        let (on_climbable, is_scaffolding) = climbable_info_at_pos(self.pos, world);
        let (new_on_climbable, _) = climbable_info_at_pos(client.pos, world);
        let any_climbable = on_climbable || new_on_climbable;

        // Compute real physical ground support at the new position.
        // Keep the generous `cfg.ground_probe` for NoFall, while distinguishing exact floor
        // contact for next-tick `self.on_ground` so rising over a +1 block ledge (y = block + 0.0013)
        // or falling slightly above the ground does not falsely apply ground friction mid-air.
        let (down_move, down_flags) = collide_dyn(
            new_box,
            Vec3::new(0.0, -cfg.ground_probe, 0.0),
            0.0,
            false,
            world,
            &ctx.extra_boxes,
            Some(EntityCtx { entity_bottom: client.pos.y, ..ectx }),
        );
        let real_on_ground = down_flags.on_ground;
        let touching_ground = real_on_ground && down_move.y.abs() <= 1.0e-5;
        let sim_on_ground = if client.on_ground {
            real_on_ground
        } else {
            touching_ground && actual_delta.y <= 0.0
        };

        // 3. NoFall (ground-spoof) check.
        if client.on_ground && !real_on_ground && !in_fluid && !any_climbable && !ctx.flying && !ctx.in_vehicle {
            self.ground_spoof_streak += 1;
            if self.ground_spoof_streak >= cfg.ground_spoof_ticks {
                out.push(Finding {
                    check: CheckKind::NoFall,
                    severity: (self.ground_spoof_streak as f64 / cfg.ground_spoof_ticks as f64).min(10.0),
                    expected: 0.0,
                    actual: 1.0,
                    note: "client claims on_ground with no block/entity support",
                });
            }
        } else {
            self.ground_spoof_streak = 0;
        }

        // 4. Vehicle / BoatFly check.
        if ctx.in_vehicle {
            let fluid_probe_box = if is_bedrock && ctx.vehicle_floats {
                Aabb::new(
                    new_box.min_x,
                    new_box.min_y - cfg.bedrock.boat_water_probe,
                    new_box.min_z,
                    new_box.max_x,
                    new_box.max_y,
                    new_box.max_z,
                )
            } else {
                new_box
            };
            let new_in_fluid =
                is_in_water_dyn(fluid_probe_box, world) || is_in_lava_dyn(fluid_probe_box, world);
            if !real_on_ground && !(ctx.vehicle_floats && new_in_fluid) && actual_delta.y >= -0.005 {
                self.boat_hover_streak += 1;
                if self.boat_hover_streak >= cfg.boat_hover_ticks {
                    out.push(Finding {
                        check: CheckKind::BoatFly,
                        severity: (self.boat_hover_streak as f64 / cfg.boat_hover_ticks as f64).min(10.0),
                        expected: -0.04,
                        actual: actual_delta.y,
                        note: "vehicle hovering/ascending without ground or fluid support",
                    });
                }
            } else {
                self.boat_hover_streak = 0;
            }
            if is_bedrock {
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
            }
            self.spider_ticks = 0;
            self.alt_climb_vel_y = None;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
            return out;
        } else {
            self.boat_hover_streak = 0;
        }

        // 5. Creative / Spectator flight bounds check.
        if ctx.may_fly && ctx.flying {
            let max_h = f64::from(ctx.fly_speed) * cfg.fly_speed_factor * cfg.fly_slack + cfg.tolerance_h;
            let max_v = f64::from(ctx.fly_speed) * 7.5 * cfg.fly_slack + cfg.tolerance_v;
            let ah = h_len(actual_delta);
            if ah > max_h {
                out.push(Finding {
                    check: CheckKind::Speed,
                    severity: (ah / max_h).min(10.0),
                    expected: max_h,
                    actual: ah,
                    note: "creative/spectator horizontal fly overspeed",
                });
            }
            if actual_delta.y.abs() > max_v {
                self.record_move_diag(world, client.pos, real_on_ground, client.on_ground, ctx.declared_input, ctx.extra_boxes.len());
                out.push(Finding {
                    check: CheckKind::Fly,
                    severity: (actual_delta.y.abs() / max_v).min(10.0),
                    expected: max_v,
                    actual: actual_delta.y.abs(),
                    note: "creative/spectator vertical fly overspeed",
                });
            }
            if is_bedrock {
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
            }
            self.spider_ticks = 0;
            self.alt_climb_vel_y = None;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
            return out;
        }

        // 6. Elytra / fall-flying verification via `mc_physics::glide` (`MH-078`).
        if ctx.fall_flying {
            let eff_grav = ctx.effective_gravity(self.vel.y <= 0.0);
            let look = look_vector(client.x_rot, client.y_rot);
            // During the initial deploy tick (Java) or 6-tick deploy / canceled-firework rollback grace
            // (Bedrock), adopt the client's velocity if it stays within legal glide/rocket bounds.
            let elytra_in_grace = if is_bedrock {
                (self.elytra_grace_ticks > 0 || self.firework_grace_ticks > 0)
                    && actual_delta.y <= 1.65
                    && v_len(actual_delta) <= 3.0
            } else {
                self.elytra_grace_ticks > 0 && actual_delta.y <= 0.15 && v_len(actual_delta) <= 2.5
            };
            if elytra_in_grace {
                self.vel = actual_delta;
                if is_bedrock {
                    self.last_half_extents = half;
                    self.was_sneaking = client.sneaking;
                    self.bedrock_drift_y = 0.0;
                }
                self.spider_ticks = 0;
                self.alt_climb_vel_y = None;
                self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
                return out;
            }
            let mut pred_vel = update_fall_flying_movement(self.vel, look, client.x_rot, eff_grav);
            if ctx.firework_boost_ticks > 0 || self.firework_grace_ticks > 0 {
                pred_vel = Vec3::new(
                    pred_vel.x + look.x * 0.1 + (look.x * 1.5 - pred_vel.x) * 0.5,
                    pred_vel.y + look.y * 0.1 + (look.y * 1.5 - pred_vel.y) * 0.5,
                    pred_vel.z + look.z * 0.1 + (look.z * 1.5 - pred_vel.z) * 0.5,
                );
            }
            let (pred_move, _) = collide_dyn(
                old_box,
                pred_vel,
                eff_step_height,
                false,
                world,
                &ctx.extra_boxes,
                Some(ectx),
            );
            let dh = h_len(v_sub(actual_delta, pred_move));
            let dv = actual_delta.y - pred_move.y;
            let tol = cfg.tolerance_h + 0.08;
            if self.ticks_since_reset > 1
                && (!dh.is_finite() || !dv.is_finite() || dh > tol || dv > cfg.tolerance_v + 0.08)
            {
                out.push(Finding {
                    check: CheckKind::Elytra,
                    severity: (dh.max(dv) / tol).min(10.0),
                    expected: v_len(pred_move),
                    actual: v_len(actual_delta),
                    note: "elytra glide deviated from vanilla fall-flying kinematics",
                });
                // Always advance `self.vel` toward the predicted (clamped) glide state so one
                // transient mismatch never freezes `self.vel` and cascades into sev-10 forever.
                self.vel = pred_move;
            } else {
                self.vel = pred_move;
            }
            if is_bedrock {
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
            }
            self.spider_ticks = 0;
            self.alt_climb_vel_y = None;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
            return out;
        }

        // 6b. Bedrock-only Riptide 20-tick spin-attack & Elytra jump-cancel inertia grace.
        // Phase check (step 2) already executed above so walls remain strictly enforced.
        if is_bedrock {
            if self.riptide_grace_ticks > 0 {
                self.riptide_grace_ticks -= 1;
                if v_len(actual_delta) <= cfg.bedrock.riptide_max_speed {
                    let eff_g = ctx.effective_gravity(actual_delta.y <= 0.0);
                    self.vel = Vec3::new(
                        actual_delta.x * 0.91,
                        if real_on_ground { 0.0 } else { (actual_delta.y - eff_g) * 0.98 },
                        actual_delta.z * 0.91,
                    );
                    self.air_hover_streak = 0;
                    self.fluid_hover_streak = 0;
                    self.bedrock_drift_y = 0.0;
                    self.buffer_h = (self.buffer_h - cfg.buffer_decay).max(0.0);
                    self.buffer_v = (self.buffer_v - cfg.buffer_decay).max(0.0);
                    self.fall_recovery_used = false;
                    self.last_half_extents = half;
                    self.was_sneaking = client.sneaking;
                    self.spider_ticks = 0;
                    self.alt_climb_vel_y = None;
                    self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
                    return out;
                }
            }
            if self.elytra_grace_ticks > 0
                && v_len(actual_delta) <= 2.6
                && actual_delta.y <= self.vel.y.max(0.35) + 0.35
                && actual_delta.y <= 1.2
            {
                let eff_g = ctx.effective_gravity(actual_delta.y <= 0.0);
                self.vel = Vec3::new(
                    actual_delta.x * 0.91,
                    if real_on_ground { 0.0 } else { (actual_delta.y - eff_g) * 0.98 },
                    actual_delta.z * 0.91,
                );
                self.air_hover_streak = 0;
                self.bedrock_drift_y = 0.0;
                self.buffer_h = (self.buffer_h - cfg.buffer_decay).max(0.0);
                self.buffer_v = (self.buffer_v - cfg.buffer_decay).max(0.0);
                self.fall_recovery_used = false;
                self.last_half_extents = half;
                self.was_sneaking = client.sneaking;
                self.spider_ticks = 0;
                self.alt_climb_vel_y = None;
                self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
                return out;
            }
        }

        // 7. Jesus / WaterWalk check: walking flat on top of fluid without sinking into it.
        let new_in_water = is_in_water_dyn(new_box, world);
        let new_in_lava = is_in_lava_dyn(new_box, world);
        let new_in_fluid = new_in_water || new_in_lava;
        let fluid_under = touches_fluid_surface(new_box, world);
        if !real_on_ground && !in_fluid && !new_in_fluid && fluid_under && !any_climbable && actual_delta.y.abs() < 0.025 {
            self.fluid_hover_streak += 1;
        } else {
            self.fluid_hover_streak = 0;
        }

        // 8. Discrete Grim input-grid simulation.
        let extra_h = if ctx.entity_push { cfg.entity_push_allowance } else { 0.0 };
        // Flowing water buckets / currents push entities horizontally (~0.014-0.056 b/t)
        // which `step_player_tick_precomputed` does not model.
        let fluid_flow_h = if in_water || new_in_water || self.was_in_fluid { 0.06 } else { 0.0 };
        let h_tol = cfg.tolerance_h + extra_h + fluid_flow_h;
        let v_tol = cfg.tolerance_v;
        let effective_using_item = ctx.using_item && self.use_item_grace_ticks == 0;
        if !effective_using_item {
            self.noslow_streak = 0;
        }

        // Gather velocity candidates: [None = no KB applied this tick, Some(idx) = consume KB #idx].
        let mut kb_slots = [None::<usize>; 4];
        let mut kb_len = 1usize; // index 0 is always None
        for (i, pv) in self.pending_velocities.iter().enumerate() {
            if !pv.consumed && kb_len < kb_slots.len() {
                kb_slots[kb_len] = Some(i);
                kb_len += 1;
            }
        }

        let mut best: Option<SimResult> = None;
        // Best prediction that used no pending impulse slot. If the overall winner's
        // impulse match is rejected, carried velocity comes from here instead of being
        // contaminated by a server velocity the client demonstrably did not apply.
        let mut best_no_impulse: Option<SimResult> = None;

        // `MH-079`: scan the entire player AABB for stuck-in blocks (cobweb/berry/powder snow)
        // like vanilla `Entity.checkInsideBlocks`. On entry/exit boundary ticks, vanilla sets
        // `stuckSpeedMultiplier` at the END of `Entity.move` (applied on the next tick), so
        // evaluate both `stuck_now` and `None` when entering/leaving a stuck block.
        let stuck_now = aabb_stuck_modifiers(old_box, world, ctx.weaving);
        let stuck_new = if actual_delta.x == 0.0 && actual_delta.y == 0.0 && actual_delta.z == 0.0 {
            stuck_now
        } else {
            aabb_stuck_modifiers(new_box, world, ctx.weaving)
        };
        if stuck_now.is_some() || stuck_new.is_some() {
            for pv in &mut self.pending_velocities {
                pv.in_stuck = true;
            }
        }
        let stuck_boundary =
            stuck_now.is_some() != self.was_in_stuck_block || stuck_new.is_some() != stuck_now.is_some();
        let stuck_candidates: [Option<Vec3>; 2] = [stuck_now, None];
        let stuck_count = if stuck_boundary && stuck_now.is_some() { 2 } else { 1 };

        // Grounded takeoff edge: the verifier's carried `on_ground` can lag the client's
        // physical support by one tick at a ledge or after a small landing step whose
        // `MovePlayerStatusOnly(on_ground = true)` fell below the client's position-reminder
        // threshold (sqrt(2e-4) ≈ 0.01414b on 1.20-1.21.1). When `old_box` has physical
        // solid support within 0.016b below it and the client rose this tick, also simulate
        // as-grounded so a vanilla jump from that surface is a legal candidate. Mid-air
        // double jumps (> 0.016b above solid support) fail the probe.
        let grounded_opts: [bool; 2] = if !self.on_ground
            && self.vel.y <= 0.05
            && actual_delta.y > 0.05
            && !in_water
            && !in_lava
            && !on_climbable
            && !new_on_climbable
        {
            let (_probe_mv, probe_flags) = collide_dyn(
                old_box,
                Vec3::new(0.0, -0.016, 0.0),
                0.0,
                false,
                world,
                &ctx.extra_boxes,
                Some(EntityCtx { entity_bottom: self.pos.y, ..ectx }),
            );
            if probe_flags.on_ground {
                [false, true]
            } else {
                [false, false]
            }
        } else {
            [false, false]
        };
        let grounded_count = if grounded_opts[1] { 2 } else { 1 };

        'outer: for &kb_slot in &kb_slots[..kb_len] {
            let (vel_cands, vel_count) = match kb_slot {
                None => {
                    if let Some(alt_y) = self.alt_climb_vel_y {
                        (
                            [self.vel, Vec3::new(self.vel.x, alt_y, self.vel.z)],
                            2usize,
                        )
                    } else {
                        ([self.vel, self.vel], 1usize)
                    }
                }
                Some(i) => {
                    let pv = self.pending_velocities[i];
                    if pv.additive {
                        let v0 = Vec3::new(
                            self.vel.x + pv.vec.x,
                            self.vel.y + pv.vec.y,
                            self.vel.z + pv.vec.z,
                        );
                        if let Some(alt_y) = self.alt_climb_vel_y {
                            let v1 = Vec3::new(
                                self.vel.x + pv.vec.x,
                                alt_y + pv.vec.y,
                                self.vel.z + pv.vec.z,
                            );
                            ([v0, v1], 2usize)
                        } else {
                            ([v0, v0], 1usize)
                        }
                    } else {
                        ([pv.vec, pv.vec], 1usize)
                    }
                }
            };

            for &base_vel in &vel_cands[..vel_count] {
                for &grounded_override in &grounded_opts[..grounded_count] {
                    let sim_grounded = self.on_ground || grounded_override;
                    for &stuck_opt in &stuck_candidates[..stuck_count] {
                        let sim = simulate_best_input(
                            world,
                            old_box,
                            self.pos,
                            base_vel,
                            sim_grounded,
                            in_water,
                            in_lava,
                            on_climbable,
                            new_on_climbable,
                            is_scaffolding,
                            stuck_opt,
                            actual_delta,
                            client,
                            ctx,
                            eff_step_height,
                            self.last_input,
                            effective_using_item,
                            ectx,
                            h_tol,
                            v_tol,
                            self.pending_combined_edge.is_some(),
                        );

                        if kb_slot.is_none() {
                            let better_no = match &best_no_impulse {
                                None => true,
                                Some(prev) => sim.score < prev.score,
                            };
                            if better_no {
                                best_no_impulse = Some(sim);
                            }
                        }
                        let better = match &best {
                            None => true,
                            Some(prev) => sim.score < prev.score,
                        };
                        if better {
                            best = Some(SimResult { kb_slot, ..sim });
                        }
                        let fast_h = (h_tol * 0.35).max(5.0e-4);
                        let fast_v = (v_tol * 0.35).max(5.0e-4);
                        if sim.err_h <= fast_h && sim.err_v <= fast_v {
                            break 'outer;
                        }
                    }
                }
            }
        }
        self.was_in_stuck_block = stuck_now.is_some() || stuck_new.is_some();

        let best = best.expect("input grid always evaluates at least zero input");
        self.last_prediction = Some(best.applied);
        self.prediction_collision = (best.coll_h, best.coll_v);
        // Combined-edge catch-up: once `declared_input` is observed carrying the granted
        // combination's axes/sprint/jump bits, the one-shot allowance is spent and cleared.
        // Until then, *any* combined-edge candidate is blocked in the grid above, so
        // alternating axes cannot re-grant a fresh one-shot every tick.
        if let Some(di) = ctx.declared_input
            && let Some(p) = self.pending_combined_edge
        {
            let (dga, dgs) = di.axes();
            let caught_up = (dga, dgs) == (p.0, p.1)
                && (di.sprint || client.sprinting) == p.2
                && di.jump == p.3;
            // Clear on catch-up OR once a fresh/changed `declared_input` packet
            // arrives (e.g. player released Space before the next `PlayerInput`),
            // while keeping unchanged stale input spent against alternating-axes abuse.
            let changed_input = self.pending_combined_edge_decl != Some(di);
            if caught_up || changed_input {
                self.pending_combined_edge = None;
                self.pending_combined_edge_decl = None;
            }
        }

        // Consume a pending server velocity only on an accepted (in-tolerance) match.
        // A bad match that merely picks the impulse slot as closest must not consume it:
        // the impulse stays queued for a later correct application or the AntiKB deadline
        // below. On Bedrock, vertical grace envelopes (wind-charge impulse, bubbles, pose)
        // count as accepted vertical matches; horizontal error is tier-exempt there.
        let up0 = actual_delta.y - best.applied.y;
        let down0 = best.applied.y - actual_delta.y;
        let bedrock_v_grace = is_bedrock
            && (self.impulse_grace_ticks > 0
                || self.bubble_up_grace_ticks > 0
                || self.bubble_down_grace_ticks > 0
                || self.pose_grace_ticks > 0
                || self.riptide_grace_ticks > 0);
        let consumption_good = (is_bedrock || best.err_h <= h_tol)
            && ((up0 <= v_tol && down0 <= v_tol * 2.0) || bedrock_v_grace);
        // Winner used an impulse slot but the match was rejected: carried velocity must
        // come from `best_no_impulse`, never from the unapplied impulse simulation.
        let impulse_match_failed = best.kb_slot.is_some() && !consumption_good;
        if consumption_good {
            // Snapshot by value via `get`: never index the deque by a slot captured
            // earlier in the tick (expiration pops would shift indices).
            if let Some(idx) = best.kb_slot
                && let Some(pv) = self.pending_velocities.get(idx).copied()
            {
                let exp_h = h_len(pv.vec);
                if exp_h >= 0.08 {
                    let ratio = (h_len(actual_delta) / exp_h).clamp(0.0, 1.5) as f32;
                    self.last_kb_ratio = Some(ratio);
                }
                self.matched_impulse = Some(pv.vec);
                if let Some(slot) = self.pending_velocities.get_mut(idx) {
                    slot.consumed = true;
                }
                if !pv.additive {
                    for slot in self.pending_velocities.iter_mut().take(idx) {
                        slot.consumed = true;
                    }
                }
            }
            if best.via_combined_edge {
                self.pending_combined_edge = Some(best.input);
                self.pending_combined_edge_decl = ctx.declared_input;
            }
        }

        // 9. AntiKB / Velocity expiration check.
        // Transaction-pinned velocities (`ack_tick = Some(t)`) enforce a tight `t + 3` window;
        // unpinned velocities keep the RTT-padded fallback window.
        while let Some(front) = self.pending_velocities.front() {
            if front.consumed {
                self.pending_velocities.pop_front();
                continue;
            }
            let deadline = match front.ack_tick {
                Some(acked) => acked + 3,
                None => front.sent_tick + u64::from(cfg.knockback_window_ticks + ctx.rtt_ticks),
            };
            if client.tick >= deadline {
                let pv = self.pending_velocities.pop_front().unwrap();
                if v_len(pv.vec) >= cfg.min_tracked_velocity
                    && !in_fluid
                    && !new_in_fluid
                {
                    self.last_kb_ratio = Some(0.0);
                }
                if v_len(pv.vec) >= cfg.min_tracked_velocity
                    && !in_fluid
                    && !new_in_fluid
                    && !pv.in_stuck
                    && stuck_now.is_none()
                    && stuck_new.is_none()
                    && !self.was_in_stuck_block
                    && !any_climbable
                {
                    // Check if a solid block obstructed the knockback direction.
                    let (kb_clipped, _) = collide_dyn(
                        old_box,
                        pv.vec,
                        eff_step_height,
                        self.on_ground,
                        world,
                        &ctx.extra_boxes,
                        Some(ectx),
                    );
                    if v_len(kb_clipped) >= cfg.min_tracked_velocity {
                        out.push(Finding {
                            check: CheckKind::AntiKb,
                            severity: (v_len(kb_clipped) / cfg.min_tracked_velocity).min(10.0),
                            expected: v_len(kb_clipped),
                            actual: v_len(actual_delta),
                            note: "pending knockback/velocity not applied within RTT window",
                        });
                    }
                }
            } else {
                break;
            }
        }

        // Check if the best grid match is within tolerance.
        // `MH-055`: while Levitation is active, allow vertical rise up to vanilla steady-state
        // `0.05 * level` (plus transition grace) so Levitation I/II+ never false-flags Fly.
        let lev_cap = if ctx.levitation_level > 0 {
            best.applied.y.max(0.05 * f64::from(ctx.levitation_level))
        } else {
            best.applied.y
        };
        let mut pred_y_max = lev_cap;
        let mut pred_y_min = best.applied.y;
        let mut bedrock_sync_vel_y = false;
        let mut java_bubble_sync_vel_y = false;
        let mut bedrock_honey_cling = false;
        let mut on_soul_sand = false;

        if !is_bedrock && (in_water || new_in_water || self.was_in_fluid) {
            // Flowing water / waterfalls push players downward (up to ~0.084 b/t); never upward.
            if in_water || new_in_water {
                pred_y_min -= 0.09;
            }
            let (in_bubble_up, in_bubble_down) = bubble_column_flags(old_box, new_box, world);
            if in_bubble_up {
                pred_y_max = pred_y_max.max(0.85);
                java_bubble_sync_vel_y = true;
            }
            if in_bubble_down {
                pred_y_min = pred_y_min.min(-0.65);
                java_bubble_sync_vel_y = true;
            }
        }

        if is_bedrock {
            // Reset airborne pose eye-height budget once grounded or in fluid.
            if real_on_ground || in_fluid || new_in_fluid {
                self.pose_air_up_budget_used = 0.0;
            }

            // 1. Bubble columns (upward ~0.8 b/t + 3-tick grace; downward ~0.6 b/t + 3-tick grace).
            let (in_bubble_up, in_bubble_down) =
                bubble_column_flags(old_box, new_box, world);
            if in_bubble_up {
                self.bubble_up_grace_ticks = cfg.bedrock.bubble_grace_ticks;
            } else if self.bubble_up_grace_ticks > 0 {
                self.bubble_up_grace_ticks -= 1;
            }
            if in_bubble_down {
                self.bubble_down_grace_ticks = cfg.bedrock.bubble_grace_ticks;
            } else if self.bubble_down_grace_ticks > 0 {
                self.bubble_down_grace_ticks -= 1;
            }
            if in_bubble_up || self.bubble_up_grace_ticks > 0 {
                pred_y_max = pred_y_max.max(cfg.bedrock.bubble_up_max_speed);
                bedrock_sync_vel_y = true;
            }
            if in_bubble_down || self.bubble_down_grace_ticks > 0 {
                pred_y_min = pred_y_min.min(-cfg.bedrock.bubble_down_max_speed);
                bedrock_sync_vel_y = true;
            }

            // 2. Soul sand jump delta tolerance (0.875 height transition).
            on_soul_sand = is_on_soul_sand(self.pos, world) || is_on_soul_sand(client.pos, world);
            if on_soul_sand || self.was_on_soul_sand {
                pred_y_max += cfg.bedrock.soul_sand_jump_tolerance;
                pred_y_min -= cfg.bedrock.soul_sand_jump_tolerance;
            }

            // 3. Honey block side-cling slow-fall tolerance (only while descending/clinging, never upward Spider/Fly).
            if !real_on_ground
                && actual_delta.y <= 0.02
                && actual_delta.y >= cfg.bedrock.honey_cling_min_y
                && (is_adjacent_to_honey(old_box, world) || is_adjacent_to_honey(new_box, world))
            {
                bedrock_honey_cling = true;
                pred_y_max = pred_y_max.max(0.02);
                pred_y_min = pred_y_min.min(cfg.bedrock.honey_cling_min_y);
                bedrock_sync_vel_y = true;
            }

            // 4. Wind Charge / server explosion vertical+horizontal impulse envelope.
            if self.impulse_grace_ticks > 0 {
                self.impulse_grace_ticks -= 1;
                if h_len(actual_delta) <= self.impulse_envelope_h {
                    pred_y_max = pred_y_max.max(self.impulse_envelope_y);
                    pred_y_min = pred_y_min.min(-self.impulse_envelope_y);
                    bedrock_sync_vel_y = true;
                }
                if self.impulse_grace_ticks == 0 {
                    self.impulse_envelope_y = 0.0;
                    self.impulse_envelope_h = 0.0;
                }
            }

            // 5. Bedrock 0.5625 step-up onto solid ground (slab / stair / bed) never trips Fly.
            let step_cap = f64::from(cfg.bedrock.step_height) + cfg.step_slack;
            if real_on_ground && actual_delta.y > 0.0 && actual_delta.y <= step_cap {
                pred_y_max = pred_y_max.max(step_cap);
            }

            // 6. 3-tick pose eye-height transition grace (bounded airborne upward budget prevents sneak-spam Fly).
            if self.pose_grace_ticks > 0 && actual_delta.y.abs() <= self.pose_max_eye_shift {
                let up_needed = actual_delta.y.max(0.0);
                if real_on_ground
                    || in_fluid
                    || new_in_fluid
                    || (self.pose_air_up_budget_used + up_needed <= self.pose_max_eye_shift)
                {
                    if !real_on_ground && !in_fluid && !new_in_fluid {
                        self.pose_air_up_budget_used += up_needed;
                    }
                    pred_y_max = pred_y_max.max(actual_delta.y);
                    pred_y_min = pred_y_min.min(actual_delta.y);
                    bedrock_sync_vel_y = true;
                }
            }
        }

        let up_excess = actual_delta.y - pred_y_max;
        // `MH-077`: right after a server teleport while falling, the client may retain pre-TP
        // downward velocity (`actual_delta.y < best.applied.y`). Falling faster right after a TP
        // is never a Fly/glide cheat — adopt the falling velocity cleanly instead of cascading.
        let post_tp_fall = self.ticks_since_reset <= 3
            && !real_on_ground
            && actual_delta.y < -0.05
            && (pred_y_min - actual_delta.y) > v_tol;
        let down_excess = if post_tp_fall || (ctx.levitation_level > 0 && self.effect_grace_ticks > 0) {
            0.0
        } else {
            pred_y_min - actual_delta.y
        };
        let mut flagged_this_tick = false;
        let mut noslow_carried_vel: Option<Vec3> = None;
        let mut noslow_matched = false;

        // Airborne flat hover check (catches slow/zero-dy Fly that hides inside step-to-step tol).
        if !real_on_ground && !in_fluid && !any_climbable && ctx.levitation_level == 0
            && !bedrock_sync_vel_y
            && self.ticks_since_reset > 1
            && actual_delta.y >= -0.02
            && best.applied.y < -0.06
        {
            self.air_hover_streak += 1;
        } else {
            self.air_hover_streak = 0;
        }

        // On Bedrock, horizontal speed kinematics are exempted and transient vertical/position
        // rewind drift up to `bds_pos_epsilon` (0.5 blocks) is absorbed without poisoning the
        // vertical buffer.
        let h_bad = !is_bedrock && best.err_h > h_tol;
        let v_bad_tick = up_excess > v_tol || down_excess > v_tol * 2.0;
        let trigger_check = if is_bedrock {
            let vert_err = if up_excess > v_tol {
                up_excess
            } else if down_excess > v_tol * 2.0 {
                down_excess
            } else {
                0.0
            };
            if vert_err > 0.0 {
                self.bedrock_drift_y += vert_err;
                self.bedrock_drift_y > cfg.bedrock.bds_pos_epsilon
            } else {
                if real_on_ground {
                    self.bedrock_drift_y = 0.0;
                } else {
                    self.bedrock_drift_y = (self.bedrock_drift_y - 0.10).max(0.0);
                }
                false
            }
        } else {
            h_bad || v_bad_tick
        };
        let v_bad = if is_bedrock { trigger_check } else { v_bad_tick };

        // Separate horizontal/vertical buffers: each axis accumulates only its own excess
        // and decays by at most `cfg.buffer_decay` on a tick clean for that axis. Accumulation
        // is capped at threshold + 4 so a long cheat burst cannot poison many clean ticks.
        let buf_cap = cfg.buffer_threshold + 4.0;
        if h_bad {
            self.buffer_h = (self.buffer_h + (best.err_h / h_tol).min(4.0)).min(buf_cap);
        } else {
            self.noslow_streak = 0;
            self.buffer_h = (self.buffer_h - cfg.buffer_decay).max(0.0);
        }
        if v_bad {
            // Impossible single-tick vertical launch on Bedrock (> 1.5 blocks above predicted
            // with no Wind Charge / Riptide / Bubble / Elytra grace) fills the buffer immediately.
            let v_add = if is_bedrock && up_excess > 1.5 {
                cfg.buffer_threshold
            } else {
                (up_excess.max(0.0) / v_tol)
                    .max(down_excess.max(0.0) / (v_tol * 2.0))
                    .min(4.0)
            };
            self.buffer_v = (self.buffer_v + v_add).min(buf_cap);
        } else {
            self.buffer_v = (self.buffer_v - cfg.buffer_decay).max(0.0);
        }
        let flagged_h = h_bad && self.buffer_h >= cfg.buffer_threshold;
        let flagged_v = v_bad && self.buffer_v >= cfg.buffer_threshold;

        // Evaluate unslowed item-use candidate whenever `effective_using_item` has a horizontal
        // mismatch (even on tick 1 before `flagged_h` crosses `buffer_threshold`), so a 1-2 tick
        // `MovePlayerPos`/`ReleaseUseItem` packet race carries the unslowed velocity instead of
        // poisoning `self.vel` and cascading into Speed on tick 2+.
        if h_bad && !is_bedrock && effective_using_item && up_excess <= v_tol {
            let unslowed_vel = match best.kb_slot.and_then(|idx| self.pending_velocities.get(idx)) {
                Some(pv) if pv.additive => Vec3::new(
                    self.vel.x + pv.vec.x,
                    self.vel.y + pv.vec.y,
                    self.vel.z + pv.vec.z,
                ),
                Some(pv) => pv.vec,
                None => self.vel,
            };
            let unslowed = simulate_best_input(
                world,
                old_box,
                self.pos,
                unslowed_vel,
                self.on_ground,
                in_water,
                in_lava,
                on_climbable,
                new_on_climbable,
                is_scaffolding,
                stuck_now,
                actual_delta,
                client,
                ctx,
                eff_step_height,
                self.last_input,
                false,
                ectx,
                h_tol,
                v_tol,
                false,
            );
            if unslowed.err_h <= h_tol {
                noslow_matched = true;
                noslow_carried_vel = Some(unslowed.next_vel);
                self.noslow_streak = self.noslow_streak.saturating_add(1);
            } else {
                self.noslow_streak = 0;
            }
        }

        let spider_candidate = actual_delta.y > 0.0
            && up_excess > v_tol
            && !any_climbable
            && !self.on_ground
            && !real_on_ground
            && !in_fluid
            && !new_in_fluid
            && !self.was_in_fluid
            && !fluid_under
            && is_horizontally_adjacent_solid(old_box, world);
        if spider_candidate {
            self.spider_ticks = self.spider_ticks.saturating_add(1);
        } else {
            self.spider_ticks = 0;
        }

        if flagged_h || flagged_v {
            let excess_ratio = if is_bedrock {
                (up_excess.max(0.0) / v_tol).max(down_excess.max(0.0) / (v_tol * 2.0))
            } else {
                (best.err_h / h_tol)
                    .max(up_excess.max(0.0) / v_tol)
                    .max(down_excess.max(0.0) / (v_tol * 2.0))
            };
            {
                flagged_this_tick = true;

                // Disambiguate which movement check fired.
                if self.fluid_hover_streak >= cfg.hover_ticks_flag
                    || (fluid_under && !in_fluid && !new_in_fluid && !real_on_ground && best.err_h > h_tol && actual_delta.y.abs() < 0.05)
                {
                    out.push(Finding {
                        check: CheckKind::Jesus,
                        severity: excess_ratio.min(10.0),
                        expected: h_len(best.applied),
                        actual: h_len(actual_delta),
                        note: "fluid surface walk or unsupported fluid hover",
                    });
                } else if flagged_h && !is_bedrock && effective_using_item && best.err_h > h_tol && up_excess <= v_tol {
                    if noslow_matched {
                        if self.noslow_streak >= 3 {
                            out.push(Finding {
                                check: CheckKind::NoSlow,
                                severity: (best.err_h / h_tol).min(10.0),
                                expected: h_len(best.applied),
                                actual: h_len(actual_delta),
                                note: "moved at full speed while using an item",
                            });
                        } else {
                            flagged_this_tick = false;
                        }
                    } else {
                        out.push(Finding {
                            check: CheckKind::Speed,
                            severity: (best.err_h / h_tol).min(10.0),
                            expected: h_len(best.applied),
                            actual: h_len(actual_delta),
                            note: "horizontal speed exceeds vanilla input-grid prediction",
                        });
                    }
                } else if flagged_v && up_excess > v_tol {
                    // Distinguish Step vs Spider vs Fly.
                    if self.on_ground && actual_delta.y > f64::from(eff_step_height) + cfg.step_slack
                        && best.applied.y <= f64::from(eff_step_height) + 1.0e-4
                        && h_len(actual_delta) > 0.01
                    {
                        out.push(Finding {
                            check: CheckKind::Step,
                            severity: (up_excess / v_tol).min(10.0),
                            expected: best.applied.y,
                            actual: actual_delta.y,
                            note: "vertical step exceeded max_up_step without jump",
                        });
                    } else if spider_candidate {
                        if self.spider_ticks >= 3 {
                            self.record_move_diag(
                                world,
                                client.pos,
                                real_on_ground,
                                client.on_ground,
                                ctx.declared_input,
                                ctx.extra_boxes.len(),
                            );
                            out.push(Finding {
                                check: CheckKind::Spider,
                                severity: (up_excess / v_tol).min(10.0),
                                expected: best.applied.y,
                                actual: actual_delta.y,
                                note: "climbed vertical solid wall without climbable block",
                            });
                        } else {
                            // Suppress 1-2 tick wall-adjacent upward spikes (e.g. lagged 0.4200
                            // jump takeoff) instead of misclassifying them as Spider or Fly.
                            flagged_this_tick = false;
                        }
                    } else {
                        self.record_move_diag(
                            world,
                            client.pos,
                            real_on_ground,
                            client.on_ground,
                            ctx.declared_input,
                            ctx.extra_boxes.len(),
                        );
                        out.push(Finding {
                            check: CheckKind::Fly,
                            severity: (up_excess / v_tol).min(10.0),
                            expected: best.applied.y,
                            actual: actual_delta.y,
                            note: "upward movement unsupported by jump, fluid, or knockback",
                        });
                    }
                } else if flagged_h && !is_bedrock && best.err_h > h_tol {
                    if self.effect_grace_ticks == 0 {
                        out.push(Finding {
                            check: CheckKind::Speed,
                            severity: (best.err_h / h_tol).min(10.0),
                            expected: h_len(best.applied),
                            actual: h_len(actual_delta),
                            note: "horizontal movement exceeds vanilla input-grid prediction",
                        });
                    } else {
                        self.buffer_h = (self.buffer_h - 1.0).max(0.0);
                    }
                } else {
                    self.record_move_diag(
                        world,
                        client.pos,
                        real_on_ground,
                        client.on_ground,
                        ctx.declared_input,
                        ctx.extra_boxes.len(),
                    );
                    out.push(Finding {
                        check: CheckKind::Fly,
                        severity: (down_excess / v_tol).min(10.0),
                        expected: best.applied.y,
                        actual: actual_delta.y,
                        note: "abnormal downward velocity / glide",
                    });
                }
            }
        } else if self.fluid_hover_streak >= cfg.hover_ticks_flag {
            out.push(Finding {
                check: CheckKind::Jesus,
                severity: (self.fluid_hover_streak as f64 / cfg.hover_ticks_flag as f64).min(10.0),
                expected: -0.02,
                actual: actual_delta.y,
                note: "sustained flat hover on fluid surface",
            });
            flagged_this_tick = true;
        } else if self.air_hover_streak >= cfg.hover_ticks_flag {
            self.record_move_diag(
                world,
                client.pos,
                real_on_ground,
                client.on_ground,
                ctx.declared_input,
                ctx.extra_boxes.len(),
            );
            out.push(Finding {
                check: CheckKind::Fly,
                severity: (self.air_hover_streak as f64 / cfg.hover_ticks_flag as f64).min(10.0),
                expected: best.applied.y,
                actual: actual_delta.y,
                note: "sustained mid-air hover without gravity",
            });
            flagged_this_tick = true;
        }
        // Per-axis buffer decay for clean axes already ran above (bounded by cfg.buffer_decay).

        // One-shot ballistic fall correction after a prediction mismatch — the only
        // velocity ever adopted on mismatch, and only in this narrow shape:
        // the client fell *faster downward* than predicted (never upward, never a
        // horizontal acceleration, never an impulse-derived velocity), no server
        // impulse was queued at tick start, the winning prediction collided with
        // nothing, and neither position is in fluid/climbable/stuck/levitation.
        // The correction is the vanilla gravity step of the observed delta,
        // `(actual_y - g) * 0.98`, bounded to RECOVERY_MAX_FALL_V_SHIFT faster than
        // predicted and to the terminal bound, validated by a pure-vertical collision
        // probe, and latched by `fall_recovery_used` to at most once per continuous
        // mismatch episode (cleared only on a clean tick or exact-support landing).
        // Triggered findings above are preserved; this only stops a one-tick fall
        // modelling edge from cascading through the rest of the arc.
        let mut fall_correction_vel_y: Option<f64> = None;
        if trigger_check {
            let down_mismatch = best.applied.y - actual_delta.y;
            let eligible = !is_bedrock
                && !kb_queued_at_start
                && best.kb_slot.is_none()
                && !impulse_match_failed
                && actual_delta.y < 0.0
                && best.applied.y < 0.0
                && down_mismatch > v_tol
                && down_mismatch <= RECOVERY_MAX_FALL_V_SHIFT
                && !best.coll_h
                && !best.coll_v
                && !real_on_ground
                && !in_fluid
                && !new_in_fluid
                && !any_climbable
                && stuck_now.is_none()
                && best.stuck.is_none()
                && ctx.levitation_level == 0
                && !self.fall_recovery_used;
            if eligible {
                // Latch first: one attempt per continuous mismatch episode, win or lose.
                self.fall_recovery_used = true;
                let (vm, vf) = collide_dyn(
                    old_box,
                    Vec3::new(0.0, actual_delta.y, 0.0),
                    0.0,
                    false,
                    world,
                    &ctx.extra_boxes,
                    Some(EntityCtx { entity_bottom: self.pos.y, ..ectx }),
                );
                if !vf.vertical && !vf.on_ground && (vm.y - actual_delta.y).abs() <= 1.0e-7 {
                    let eff_g = ctx.effective_gravity(actual_delta.y <= 0.0);
                    let cand_y = (actual_delta.y - eff_g) * 0.98_f64;
                    let fall_term = ctx.effective_gravity(false) * 49.0
                        + ctx.effective_jump_strength()
                        + f64::from(ctx.jump_boost_level) * 0.1
                        + 0.5;
                    if cand_y >= -fall_term && cand_y < best.next_vel.y {
                        fall_correction_vel_y = Some(cand_y);
                    }
                }
            }
        } else {
            self.fall_recovery_used = false;
        }

        // Update state for the next tick.
        // When Protocol 775 `declared_input` is supplied, advance `last_input` to the declared
        // key state (not `best.input`) so 1-tick transition grace can never be chained across ticks.
        self.last_input = match ctx.declared_input {
            Some(di) => {
                let (dfwd, dstrf) = di.axes();
                let dsneak = di.shift || client.sneaking;
                let dsprint = (di.sprint || client.sprinting)
                    && !dsneak
                    && !(effective_using_item && !ctx.use_item_can_sprint)
                    && dfwd > 0;
                (dfwd, dstrf, dsprint, di.jump, dsneak)
            }
            None => {
                if impulse_match_failed {
                    best_no_impulse.as_ref().map_or(best.input, |n| n.input)
                } else {
                    best.input
                }
            }
        };
        // A rejected impulse match must not contaminate carried velocity with the
        // unapplied server velocity: fall back to the best no-impulse prediction.
        let mut carried_vel = if let Some(nv) = noslow_carried_vel {
            nv
        } else if impulse_match_failed {
            best_no_impulse.as_ref().map_or(best.next_vel, |n| n.next_vel)
        } else {
            best.next_vel
        };
        let carried_alt = if impulse_match_failed {
            best_no_impulse.as_ref().map_or(best.alt_climb_vel_y, |n| n.alt_climb_vel_y)
        } else {
            best.alt_climb_vel_y
        };
        if post_tp_fall {
            // `MH-077`: synchronize vertical fall speed right after a mid-fall teleport so the
            // remaining fall ticks match vanilla gravity instead of flagging Fly (glide).
            let eff_g = ctx.effective_gravity(actual_delta.y <= 0.0);
            carried_vel.y = (actual_delta.y - eff_g) * 0.98_f64;
        } else if ctx.levitation_level > 0 && up_excess <= v_tol && actual_delta.y > 0.0 {
            let lev_target = 0.05 * f64::from(ctx.levitation_level);
            carried_vel.y = (actual_delta.y + (lev_target - actual_delta.y) * 0.2) * 0.98_f64;
        } else if java_bubble_sync_vel_y && !flagged_this_tick {
            carried_vel.y = actual_delta.y.clamp(-0.65, 0.85);
        } else if is_bedrock && bedrock_sync_vel_y && !flagged_this_tick {
            let eff_g = ctx.effective_gravity(actual_delta.y <= 0.0);
            carried_vel.y = if real_on_ground {
                0.0
            } else if in_fluid || new_in_fluid || bedrock_honey_cling {
                actual_delta.y
            } else {
                (actual_delta.y - eff_g) * 0.98_f64
            };
        }
        if is_bedrock {
            self.last_half_extents = half;
            self.was_sneaking = client.sneaking;
            self.was_on_soul_sand = on_soul_sand;
        }
        self.alt_climb_vel_y = carried_alt;
        if let Some(cy) = fall_correction_vel_y {
            carried_vel.y = cy;
        }
        // Verified exact-support landing resyncs vertical state and re-arms the
        // one-shot fall correction for the next episode.
        if touching_ground && real_on_ground {
            self.fall_recovery_used = false;
        }
        self.vel = carried_vel;
        self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);

        out
    }

    fn advance_state(
        &mut self,
        client: &ClientMove,
        actual_delta: Vec3,
        sim_on_ground: bool,
        in_fluid: bool,
        on_climbable: bool,
    ) {
        self.pos = client.pos;
        self.on_ground = sim_on_ground || client.on_ground && in_fluid;
        if sim_on_ground || in_fluid || on_climbable {
            self.fall_distance = 0.0;
        } else if actual_delta.y < 0.0 {
            self.fall_distance += -actual_delta.y;
        }
        self.was_in_fluid = in_fluid;
        self.ticks_since_reset += 1;
    }
}

#[derive(Clone, Copy, Debug)]
struct SimResult {
    applied: Vec3,
    next_vel: Vec3,
    alt_climb_vel_y: Option<f64>,
    err_h: f64,
    err_v: f64,
    score: f64,
    input: (i8, i8, bool, bool, bool),
    kb_slot: Option<usize>,
    /// Stuck-in-block modifier used by this simulation (fall correction eligibility).
    stuck: Option<Vec3>,
    /// True only for the one-shot combined jump+sprint+axes transition candidate.
    via_combined_edge: bool,
    /// `(horizontal, vertical)` collision flags of this simulation's move.
    coll_h: bool,
    coll_v: bool,
}

/// Analytically infer the most likely `(forward, strafe)` key combination from the observed
/// horizontal acceleration vector `(actual_delta - base_vel)` and client `y_rot` (`MH-002`).
#[inline]
fn infer_input_axes(actual_delta: Vec3, base_vel: Vec3, y_rot: f32) -> (i8, i8) {
    let ax = actual_delta.x - base_vel.x;
    let az = actual_delta.z - base_vel.z;
    let rad = f64::from(y_rot) * (core::f64::consts::PI / 180.0);
    let s = f64::from(sin(rad));
    let c = f64::from(cos(rad));
    // Vanilla forward unit vector is `(-sin(yaw), cos(yaw))`; left-strafe is `(cos(yaw), sin(yaw))`.
    let fwd_proj = -ax * s + az * c;
    let strf_proj = ax * c + az * s;
    let thresh = 0.004;
    let fwd = if fwd_proj > thresh {
        1
    } else if fwd_proj < -thresh {
        -1
    } else {
        0
    };
    let strf = if strf_proj > thresh {
        1
    } else if strf_proj < -thresh {
        -1
    } else {
        0
    };
    (fwd, strf)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn simulate_best_input(
    world: &dyn BlockGetter,
    old_box: Aabb,
    old_pos: Vec3,
    base_vel: Vec3,
    was_on_ground: bool,
    in_water: bool,
    in_lava: bool,
    on_climbable: bool,
    new_on_climbable: bool,
    is_scaffolding: bool,
    stuck: Option<Vec3>,
    actual_delta: Vec3,
    client: &ClientMove,
    ctx: &PlayerContext,
    step_height: f32,
    last_input: (i8, i8, bool, bool, bool),
    using_item: bool,
    ectx: EntityCtx,
    h_tol: f64,
    v_tol: f64,
    combined_edge_blocked: bool,
) -> SimResult {
    // Pre-compute invariant ground properties ONCE instead of up to 72x inside `step_player_tick`.
    let pre_block_fric = if was_on_ground {
        compute_modified_friction(
            world.block_state(on_pos(old_pos, 0.500_001)).physics().friction,
            1.0,
        )
    } else {
        1.0
    };
    let pre_jump_factor = if was_on_ground && !in_water && !in_lava {
        f64::from(block_jump_factor_dyn(old_pos, world))
    } else {
        1.0
    };
    let fast_h = (h_tol * 0.35).max(5.0e-4);
    let fast_v = (v_tol * 0.35).max(5.0e-4);

    let mut best: Option<SimResult> = None;
    // Set only around combined-edge candidate evaluations so the winning `SimResult`
    // can be marked `via_combined_edge` (one-shot grant bookkeeping lives in the verifier).
    let eval_via_combined_edge = core::cell::Cell::new(false);
    let mut eval_cand = |cand: (i8, i8, bool, bool, bool)| -> bool {
        let (fwd, strf, sprint, jump, sneak) = cand;
        let (applied, next_vel, alt_climb_vel_y, (coll_h, coll_v)) = step_player_tick_precomputed(
            world,
            old_box,
            old_pos,
            base_vel,
            was_on_ground,
            in_water,
            in_lava,
            on_climbable,
            is_scaffolding,
            stuck,
            client.y_rot,
            client.x_rot,
            fwd,
            strf,
            sprint,
            jump,
            sneak,
            using_item,
            ctx,
            step_height,
            ectx,
            pre_block_fric,
            pre_jump_factor,
        );
        let dx = actual_delta.x - applied.x;
        let dz = actual_delta.z - applied.z;
        let err_h = (dx * dx + dz * dz).sqrt();
        let err_v = (actual_delta.y - applied.y).abs();
        let score = (err_h / h_tol.max(1e-6)) + (err_v / v_tol.max(1e-6));

        let is_better = match &best {
            None => true,
            Some(prev) => score < prev.score,
        };
        if is_better {
            best = Some(SimResult {
                applied,
                next_vel,
                alt_climb_vel_y,
                err_h,
                err_v,
                score,
                input: cand,
                kb_slot: None,
                stuck,
                via_combined_edge: eval_via_combined_edge.get(),
                coll_h,
                coll_v,
            });
        }
        err_h <= fast_h && err_v <= fast_v
    };

    let zero_cand = (0, 0, false, false, false);
    let any_climbable = on_climbable || new_on_climbable;
    let block_sprint_for_use = using_item && !ctx.use_item_can_sprint;

    // Stage 0 (Protocol 775 O(1) exact-input path): when `ServerboundPlayerInput` is supplied,
    // verify directly against the client's declared key state + 1-tick edge transitions, and
    // skip the legacy 72-combo search so omni-sprint / fake-input cheats cannot hide behind
    // unpressed key combinations.
    if let Some(di) = ctx.declared_input {
        let (dfwd, dstrf) = di.axes();
        let dsneak = di.shift || client.sneaking;
        let dsprint = (di.sprint || client.sprinting)
            && !dsneak
            && !block_sprint_for_use
            && (dfwd > 0 || !was_on_ground);
        let can_jump = was_on_ground || in_water || in_lava || any_climbable || stuck.is_some();
        let djump = di.jump && can_jump;
        let declared = (dfwd, dstrf, dsprint, djump, dsneak);
        if eval_cand(declared) {
            return best.unwrap();
        }
        // 1-tick packet-ordering transitions around `ClientTickEnd`:
        if last_input != declared && eval_cand(last_input) {
            return best.unwrap();
        }
        if (dfwd > 0 || !was_on_ground) && !dsneak && !block_sprint_for_use {
            let toggle_sprint = (dfwd, dstrf, !dsprint, djump, dsneak);
            if eval_cand(toggle_sprint) {
                return best.unwrap();
            }
        }
        if can_jump {
            let toggle_jump = (dfwd, dstrf, dsprint, !djump, dsneak);
            if eval_cand(toggle_jump) {
                return best.unwrap();
            }
            if !combined_edge_blocked
                && actual_delta.y > 0.05
                && (dfwd > 0 || !was_on_ground)
                && !dsneak
                && !block_sprint_for_use
            {
                eval_via_combined_edge.set(true);
                let toggle_sprint_jump = (dfwd, dstrf, !dsprint, !djump, dsneak);
                let hit = eval_cand(toggle_sprint_jump);
                eval_via_combined_edge.set(false);
                if hit {
                    return best.unwrap();
                }
            }
        }
        let toggle_sneak = (dfwd, dstrf, false, djump, !dsneak);
        if eval_cand(toggle_sneak) {
            return best.unwrap();
        }
        // Simultaneous jump+sprint+axes onset (e.g. sprint-jump from idle whose
        // `PlayerInput` arrives after this tick's move packet): the single-bit toggles
        // and the WASD loop below (sprint/jump locked to declared) cannot express this.
        // Offer at most three combined candidates built from the inferred axes, and only
        // when at least two components (axes / sprint / jump) differ from the declared
        // tuple. While a previously granted combined edge is still awaiting
        // `declared_input` catch-up, *all* combined candidates are blocked (not just
        // the identical tuple), so alternating axes cannot re-grant one every tick.
        if !combined_edge_blocked {
            let (ef, es) = infer_input_axes(actual_delta, base_vel, client.y_rot);
            let edge_cands = [
                (ef, es, true, true, dsneak),
                (ef, es, dsprint, true, dsneak),
                (ef, es, true, djump, dsneak),
            ];
            eval_via_combined_edge.set(true);
            for cand in edge_cands {
                if cand == declared || cand == last_input {
                    continue;
                }
                let mut diffs = 0u32;
                if (cand.0, cand.1) != (dfwd, dstrf) {
                    diffs += 1;
                }
                if cand.2 != dsprint {
                    diffs += 1;
                }
                if cand.3 != djump {
                    diffs += 1;
                }
                if diffs < 2 {
                    continue;
                }
                if cand.3 && !can_jump {
                    continue;
                }
                if cand.2 && (cand.4 || block_sprint_for_use) {
                    continue;
                }
                if cand.2 && cand.0 <= 0 && was_on_ground {
                    continue;
                }
                if eval_cand(cand) {
                    return best.unwrap();
                }
            }
            eval_via_combined_edge.set(false);
        }
        if zero_cand != declared && zero_cand != last_input && eval_cand(zero_cand) {
            return best.unwrap();
        }
        // Allow 1-tick WASD key-edge transitions when `MovePlayerPos` arrives
        // ahead of `ServerboundPlayerInput` during PvP strafing, while keeping
        // sprint/jump/sneak locked to the declared/client flags (simultaneous
        // jump+sprint+axes onsets are handled by the one-shot combined edge above)
        // so fake-input sprint, omni-sprint, and mid-air Fly cheats still fail prediction.
        let allow_sprint = di.sprint || client.sprinting;
        for f in [-1i8, 0, 1] {
            for s in [-1i8, 0, 1] {
                if (f, s) == (dfwd, dstrf) || (f, s) == (0, 0) {
                    continue;
                }
                let sp = allow_sprint && !dsneak && !block_sprint_for_use && (f > 0 || !was_on_ground);
                if eval_cand((f, s, sp, djump, dsneak)) {
                    return best.unwrap();
                }
            }
        }
        return best.unwrap();
    }

    // Stage 1 (`MH-002` fast-path for legacy callers without `declared_input`): evaluate
    // repeat-input, analytical heading-projected input, and idle input first.
    let jump_hint = (was_on_ground || in_water || in_lava || any_climbable || stuck.is_some())
        && actual_delta.y > 0.05;
    let (inf_fwd, inf_strf) = infer_input_axes(actual_delta, base_vel, client.y_rot);
    let inf_sprint = client.sprinting && !client.sneaking && !block_sprint_for_use && inf_fwd > 0;
    let inferred = (inf_fwd, inf_strf, inf_sprint, jump_hint, client.sneaking);

    if eval_cand(last_input) {
        return best.unwrap();
    }
    if inferred != last_input && eval_cand(inferred) {
        return best.unwrap();
    }
    if zero_cand != last_input && zero_cand != inferred && eval_cand(zero_cand) {
        return best.unwrap();
    }

    // Stage 2: full discrete Grim fallback grid (knockback, wall slides, transitions, or cheats).
    let sprint_opts: &[bool] = if block_sprint_for_use {
        &[false, true]
    } else if client.sprinting {
        &[true, false]
    } else {
        &[false, true]
    };
    let sneak_opts: &[bool] = if client.sneaking { &[true, false] } else { &[false, true] };
    let jump_opts: &[bool] = if was_on_ground || in_water || in_lava || any_climbable || stuck.is_some() {
        if actual_delta.y > 0.01 { &[true, false] } else { &[false, true] }
    } else {
        &[false]
    };

    for &jump in jump_opts {
        for &sprint in sprint_opts {
            for &sneak in sneak_opts {
                for fwd in [-1i8, 0, 1] {
                    for strf in [-1i8, 0, 1] {
                        if sprint && fwd <= 0 && was_on_ground {
                            continue;
                        }
                        if sprint && sneak {
                            continue;
                        }
                        let cand = (fwd, strf, sprint, jump, sneak);
                        if cand == last_input || cand == inferred || cand == zero_cand {
                            continue;
                        }
                        if eval_cand(cand) {
                            return best.unwrap();
                        }
                    }
                }
            }
        }
    }

    best.unwrap()
}

/// Simulate one vanilla player tick from `(old_pos, base_vel)` for a single input combination.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
fn step_player_tick(
    world: &dyn BlockGetter,
    old_box: Aabb,
    old_pos: Vec3,
    vel: Vec3,
    was_on_ground: bool,
    in_water: bool,
    in_lava: bool,
    on_climbable: bool,
    is_scaffolding: bool,
    stuck: Option<Vec3>,
    y_rot: f32,
    forward: i8,
    strafe: i8,
    sprint: bool,
    jump: bool,
    sneak: bool,
    using_item: bool,
    ctx: &PlayerContext,
    ectx: EntityCtx,
) -> (Vec3, Vec3) {
    let pre_block_fric = if was_on_ground {
        compute_modified_friction(
            world.block_state(on_pos(old_pos, 0.500_001)).physics().friction,
            1.0,
        )
    } else {
        1.0
    };
    let pre_jump_factor = if was_on_ground && !in_water && !in_lava {
        f64::from(block_jump_factor_dyn(old_pos, world))
    } else {
        1.0
    };
    let (applied, next_vel, _, _) = step_player_tick_precomputed(
        world,
        old_box,
        old_pos,
        vel,
        was_on_ground,
        in_water,
        in_lava,
        on_climbable,
        is_scaffolding,
        stuck,
        y_rot,
        0.0,
        forward,
        strafe,
        sprint,
        jump,
        sneak,
        using_item,
        ctx,
        ctx.step_height,
        ectx,
        pre_block_fric,
        pre_jump_factor,
    );
    (applied, next_vel)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn step_player_tick_precomputed(
    world: &dyn BlockGetter,
    old_box: Aabb,
    old_pos: Vec3,
    mut vel: Vec3,
    was_on_ground: bool,
    in_water: bool,
    in_lava: bool,
    on_climbable: bool,
    is_scaffolding: bool,
    stuck: Option<Vec3>,
    y_rot: f32,
    x_rot: f32,
    forward: i8,
    strafe: i8,
    sprint: bool,
    jump: bool,
    sneak: bool,
    using_item: bool,
    ctx: &PlayerContext,
    step_height: f32,
    ectx: EntityCtx,
    pre_block_fric: f32,
    pre_jump_factor: f64,
) -> (Vec3, Vec3, Option<f64>, (bool, bool)) {
    // 1. LivingEntity.aiStep small-velocity clamp.
    if vel.x.abs() < 0.003 { vel.x = 0.0; }
    if vel.y.abs() < 0.003 { vel.y = 0.0; }
    if vel.z.abs() < 0.003 { vel.z = 0.0; }

    // 2. Input scaling (sneak + item use).
    let mut f_in = f64::from(forward);
    let mut s_in = f64::from(strafe);
    if sneak {
        let sneak_factor = (0.3 + f64::from(ctx.swift_sneak) * 0.15).clamp(0.3, 1.0);
        f_in *= sneak_factor;
        s_in *= sneak_factor;
    }
    if using_item {
        let mult = ctx.effective_use_item_speed_multiplier();
        f_in *= mult;
        s_in *= mult;
    }
    let input = Vec3::new(s_in, 0.0, f_in);

    // 3. Jump impulse (only on ground, or upward swim in fluid).
    if jump {
        if in_water || in_lava {
            vel.y += 0.04;
        } else if was_on_ground {
            vel.y = ctx.effective_jump_strength() * pre_jump_factor
                + f64::from(ctx.jump_boost_level) * 0.1;
            if sprint {
                let rad = y_rot * 0.017_453_292_f32;
                vel.x -= f64::from(sin(f64::from(rad))) * 0.2;
                vel.z += f64::from(cos(f64::from(rad))) * 0.2;
            }
        }
    }

    // 4. Effective speed attribute with Sprint, Speed, Slowness.
    let mut attr_speed = f64::from(ctx.base_speed);
    if ctx.speed_level > 0 {
        attr_speed *= 1.0 + 0.2 * f64::from(ctx.speed_level);
    }
    if ctx.slowness_level > 0 {
        attr_speed *= (1.0 - 0.15 * f64::from(ctx.slowness_level)).max(0.0);
    }
    if sprint {
        attr_speed *= SPRINT_MULTIPLIER;
    }

    // 5. Effective gravity (custom `minecraft:gravity` attribute + Slow Falling).
    let eff_gravity = ctx.effective_gravity(vel.y <= 0.0);

    if in_water {
        // Vanilla `Player.travel` swimming pitch acceleration: while actively swimming in water,
        // `vel.y` accelerates toward `look.y` (`0.085` diving down, `0.06` swimming up).
        if ctx.swimming {
            let look_y = -f64::from(sin(f64::from(x_rot * 0.017_453_292_f32)));
            let boost = if look_y < -0.2 { 0.085 } else { 0.06 };
            let above_box = Aabb::new(
                old_pos.x - 0.1,
                old_pos.y + 0.85,
                old_pos.z - 0.1,
                old_pos.x + 0.1,
                old_pos.y + 0.95,
                old_pos.z + 0.1,
            );
            if look_y <= 0.0 || jump || is_in_water_dyn(above_box, world) {
                vel.y += (look_y - vel.y) * boost;
            }
        }
        let mut ww = f32::from(ctx.depth_strider) / 3.0;
        if !was_on_ground {
            ww *= 0.5;
        }
        let mut slow = if sprint { 0.9f32 } else { 0.8f32 };
        let mut move_speed = 0.02f32;
        if ww > 0.0 {
            slow += (0.546_000_06 - slow) * ww;
            move_speed += (attr_speed as f32 - move_speed) * ww;
        }
        if ctx.dolphins_grace {
            slow = 0.96;
        }
        vel = add_input_vector(vel, input, move_speed, y_rot);
        let (applied, flags) = collide_dyn(
            old_box,
            vel,
            step_height,
            was_on_ground,
            world,
            &ctx.extra_boxes,
            Some(ectx),
        );
        let new_pos = Vec3::new(old_pos.x + applied.x, old_pos.y + applied.y, old_pos.z + applied.z);
        let (on_climbable_new, _) = climbable_info_at_pos(new_pos, world);
        let mut mv = applied;
        if flags.horizontal && on_climbable_new {
            mv.y = 0.2;
        }
        mv = Vec3::new(mv.x * f64::from(slow), mv.y * 0.800_000_011_920_929, mv.z * f64::from(slow));
        let mut next_vel = if !sprint {
            fluid_falling_adjusted(mv, eff_gravity, vel.y <= 0.0)
        } else {
            mv
        };
        let mut alt_vel_y: Option<f64> = None;
        if flags.horizontal {
            let probe = Vec3::new(next_vel.x, next_vel.y + 0.6000000238418579 - applied.y, next_vel.z);
            let moved_box = old_box.moved(applied.x, applied.y, applied.z);
            let (free_mv, _) = collide_dyn(
                moved_box,
                probe,
                0.0,
                false,
                world,
                &ctx.extra_boxes,
                Some(EntityCtx {
                    entity_bottom: new_pos.y,
                    ..ectx
                }),
            );
            let dest_box = moved_box.moved(probe.x, probe.y, probe.z);
            if (free_mv.x - probe.x).abs() < 1e-7
                && (free_mv.y - probe.y).abs() < 1e-7
                && (free_mv.z - probe.z).abs() < 1e-7
                && !is_in_water_dyn(dest_box, world)
                && !is_in_lava_dyn(dest_box, world)
            {
                let non_hop_y = next_vel.y;
                next_vel.y = 0.300_000_011_920_928_96;
                if (non_hop_y - next_vel.y).abs() > 1.0e-6 {
                    alt_vel_y = Some(non_hop_y);
                }
            }
        }
        return (applied, next_vel, alt_vel_y, (flags.horizontal, flags.vertical));
    }

    if in_lava {
        vel = add_input_vector(vel, input, 0.02, y_rot);
        let (applied, flags) = collide_dyn(
            old_box,
            vel,
            step_height,
            was_on_ground,
            world,
            &ctx.extra_boxes,
            Some(ectx),
        );
        let shallow = fluid_height_dyn(old_box, world, FluidKind::Lava) <= 0.4;
        let mut next_vel = if shallow {
            let mv = Vec3::new(applied.x * 0.5, applied.y * 0.800_000_011_920_929, applied.z * 0.5);
            fluid_falling_adjusted(mv, eff_gravity, vel.y <= 0.0)
        } else {
            Vec3::new(applied.x * 0.5, applied.y * 0.5, applied.z * 0.5)
        };
        if eff_gravity != 0.0 {
            next_vel.y -= eff_gravity / 4.0;
        }
        let mut alt_vel_y: Option<f64> = None;
        if flags.horizontal {
            let probe = Vec3::new(next_vel.x, next_vel.y + 0.6000000238418579 - applied.y, next_vel.z);
            let moved_box = old_box.moved(applied.x, applied.y, applied.z);
            let (free_mv, _) = collide_dyn(
                moved_box,
                probe,
                0.0,
                false,
                world,
                &ctx.extra_boxes,
                Some(EntityCtx {
                    entity_bottom: old_pos.y + applied.y,
                    ..ectx
                }),
            );
            let dest_box = moved_box.moved(probe.x, probe.y, probe.z);
            if (free_mv.x - probe.x).abs() < 1e-7
                && (free_mv.y - probe.y).abs() < 1e-7
                && (free_mv.z - probe.z).abs() < 1e-7
                && !is_in_water_dyn(dest_box, world)
                && !is_in_lava_dyn(dest_box, world)
            {
                let non_hop_y = next_vel.y;
                next_vel.y = 0.300_000_011_920_928_96;
                if (non_hop_y - next_vel.y).abs() > 1.0e-6 {
                    alt_vel_y = Some(non_hop_y);
                }
            }
        }
        return (applied, next_vel, alt_vel_y, (flags.horizontal, flags.vertical));
    }

    // 6. Standard air / ground travel (`LivingEntity.travelInAir`).
    let block_fric = pre_block_fric;
    let air_drag = 0.91_f32;
    let total_friction = if was_on_ground { block_fric * air_drag } else { air_drag };
    // Vanilla `LivingEntity.getFrictionInfluencedSpeed` + `Player.getFlyingSpeed`
    // (`Player`): grounded uses attribute speed scaled by block friction;
    // airborne players use `0.025999999F` while sprinting else `0.02F` (NOT the
    // ridden-mob `speed * 0.1` branch, which gave ~0.013 and caused `MH-030`/`MH-051`).
    let move_speed = if was_on_ground {
        friction_influenced_speed(true, block_fric, attr_speed as f32, false)
    } else if sprint {
        0.025_999_999_f32
    } else {
        0.02_f32
    };
    vel = add_input_vector(vel, input, move_speed, y_rot);

    // Climbable pre-move clamp (`LivingEntity.handleOnClimbable`, runs BEFORE `Entity.move`).
    // Clamps horizontal velocity to ±0.15 and downward speed to -0.15 (0.0 when sneaking on
    // non-scaffolding). Never overwrites upward velocity (ground jump stays +0.42).
    if on_climbable {
        vel.x = vel.x.clamp(-0.15, 0.15);
        vel.z = vel.z.clamp(-0.15, 0.15);
        if vel.y < -0.15 {
            vel.y = -0.15;
        }
        if sneak && !is_scaffolding && vel.y < 0.0 {
            vel.y = 0.0;
        }
    }

    // Stuck-in-block modifiers (cobweb, berry bush, powder snow) applied inside `Entity.move` (`MH-079`).
    if let Some(m) = stuck {
        vel = Vec3::new(vel.x * m.x, vel.y * m.y, vel.z * m.z);
    }

    // Collision sweep (`mc_physics::collide_dyn`).
    let (applied, flags) = collide_dyn(
        old_box,
        vel,
        ctx.step_height,
        was_on_ground,
        world,
        &ctx.extra_boxes,
        Some(ectx),
    );

    let new_pos = Vec3::new(old_pos.x + applied.x, old_pos.y + applied.y, old_pos.z + applied.z);
    let new_box = old_box.moved(applied.x, applied.y, applied.z);
    let (on_climbable_new, _) = climbable_info_at_pos(new_pos, world);
    // `MH-081`: honor vanilla `mainSupportingBlockPos` across AABB boundaries (e.g. stepping
    // onto/off soul sand or honey blocks) so boundary ticks do not falsely multiply by 0.4.
    let sf = supporting_speed_factor(old_pos, new_pos, new_box, world);

    // Slime / bed bounce restitution + vanilla `Entity.move` collision axis zeroing.
    // `MH-052` / `MH-054`: stepping up a 0.5-block slab/stair (`applied.y > vel.y`, `flags.on_ground`)
    // or bumping head on a low ceiling (`applied.y < vel.y`) zeroes `post_vel.y` instead of
    // copying `applied.y` (which falsely launched `next_vel.y` to +0.4116 on every stair step).
    let bounce_rest = block_bounciness(
        block_bounce_restitution_dyn(new_pos, world) as f32,
        true,
    );
    let coll = MoveCollisions::from_move(vel, applied);
    let mut post_vel = if stuck.is_some() {
        // `Entity.move`: after moving through a stuck block (cobweb), `setDeltaMovement(Vec3.ZERO)`
        // runs before `LivingEntity.travelInAir` applies gravity (`MH-079`).
        Vec3::ZERO
    } else if coll.should_restitute(vel) && bounce_rest > 0.0 && !sneak {
        let b_inp = BounceInput {
            suppressing_bounce: sneak,
            entity_bounciness: 0.0,
            gravity: eff_gravity,
            air_drag: 0.98,
            effect_block_restitution: bounce_rest,
            is_living: true,
            effect_block_suppresses: false,
        };
        let (restituted, _) = restitute_movement_after_collisions(&b_inp, vel, vel, coll);
        restituted
    } else {
        let mut pv = vel;
        if (applied.x - vel.x).abs() > 1.0e-7 {
            pv.x = 0.0;
        }
        if (applied.y - vel.y).abs() > 1.0e-7 || flags.on_ground {
            pv.y = 0.0;
        }
        if (applied.z - vel.z).abs() > 1.0e-7 {
            pv.z = 0.0;
        }
        pv
    };

    // Honey-block wall slide (`MH-081`): only fires when actively falling downward against a
    // honey wall (`post_vel.y < -0.08 && !flags.on_ground && flags.horizontal`), never when
    // jumping or sprinting over the top of honey blocks.
    if post_vel.y < -0.08 && !flags.on_ground && flags.horizontal {
        let wall_block = world.block_state(BlockPos::new(
            new_pos.x.floor() as i32,
            new_pos.y.floor() as i32,
            new_pos.z.floor() as i32,
        ));
        if let Some(honey_v) = honey_slide(post_vel, wall_block, flags.on_ground) {
            post_vel = honey_v;
        }
    }

    // Apply block speed factor (`Entity.move` tail).
    post_vel.x *= sf;
    post_vel.z *= sf;

    // Post-move climbable climb-up (`LivingEntity.handleRelativeFrictionAndCalculateMovement`):
    // evaluated at `new_pos` after `Entity.move` and BEFORE `travelInAir` subtracts gravity
    // and multiplies by 0.98 (yielding steady-state climb velocity `(0.2 - 0.08) * 0.98 = 0.1176`).
    let base_post_vel_y = post_vel.y;
    if (flags.horizontal || jump) && on_climbable_new {
        post_vel.y = 0.2;
    }

    // Apply gravity / levitation and drag (`LivingEntity.travelInAir`).
    let calc_next_y = |py: f64| -> f64 {
        let mv_y = if ctx.levitation_level > 0 {
            py + (0.05 * f64::from(ctx.levitation_level) - py) * 0.2
        } else {
            py - eff_gravity
        };
        mv_y * 0.98_f64
    };

    let next_vel = Vec3::new(
        post_vel.x * f64::from(total_friction),
        calc_next_y(post_vel.y),
        post_vel.z * f64::from(total_friction),
    );

    // Because client `jumping` (holding Space) is unobservable when airborne or suppressed by
    // `noJumpDelay`, ending a tick inside a climbable block leaves a second vanilla-legal
    // next-tick `vel.y` unless a ground jump (`jump && was_on_ground`) already proved `jumping`.
    let alt_climb_vel_y = if on_climbable_new && !(jump && was_on_ground) {
        let other_y = if flags.horizontal || jump {
            calc_next_y(base_post_vel_y)
        } else {
            calc_next_y(0.2)
        };
        if (other_y - next_vel.y).abs() > 1.0e-6 {
            Some(other_y)
        } else {
            None
        }
    } else {
        None
    };

    (applied, next_vel, alt_climb_vel_y, (flags.horizontal, flags.vertical))
}

#[inline]
fn add_input_vector(mut vel: Vec3, input: Vec3, speed: f32, y_rot: f32) -> Vec3 {
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr < 1.0e-7 {
        return vel;
    }
    let scaled = if len_sqr > 1.0 {
        let len = len_sqr.sqrt();
        Vec3::new(input.x / len, input.y / len, input.z / len)
    } else {
        input
    };
    let s = f64::from(speed);
    let (sx, sy, sz) = (scaled.x * s, scaled.y * s, scaled.z * s);
    let rad = y_rot * 0.017_453_292_f32;
    let sin_r = f64::from(sin(f64::from(rad)));
    let cos_r = f64::from(cos(f64::from(rad)));
    vel.x += sx * cos_r - sz * sin_r;
    vel.y += sy;
    vel.z += sz * cos_r + sx * sin_r;
    vel
}

#[inline]
fn fluid_falling_adjusted(v: Vec3, base_gravity: f64, is_falling: bool) -> Vec3 {
    if base_gravity == 0.0 {
        return v;
    }
    let g16 = base_gravity / 16.0;
    let yd = if is_falling && (v.y - 0.005).abs() >= 0.003 && (v.y - g16).abs() < 0.003 {
        -0.003
    } else {
        v.y - g16
    };
    Vec3::new(v.x, yd, v.z)
}

#[inline]
pub fn player_aabb(feet: Vec3, half: Vec3) -> Aabb {
    Aabb::new(
        feet.x - half.x,
        feet.y,
        feet.z - half.z,
        feet.x + half.x,
        feet.y + half.y * 2.0,
        feet.z + half.z,
    )
}

#[inline]
fn look_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let f = x_rot * 0.017_453_292_f32;
    let g = -y_rot * 0.017_453_292_f32;
    let h = f64::from(cos(f64::from(g)));
    let i = f64::from(sin(f64::from(g)));
    let j = f64::from(cos(f64::from(f)));
    let k = f64::from(sin(f64::from(f)));
    Vec3::new(i * j, -k, h * j)
}

/// Scan the player's horizontal AABB footprint (deflated by 1e-4) across feet..=head for
/// stuck-in blocks (`cobweb`, `sweet_berry_bush`, `powder_snow`) matching vanilla
/// `Entity.checkInsideBlocks` (`MH-079`).
fn aabb_stuck_modifiers(aabb: Aabb, world: &dyn BlockGetter, weaving: bool) -> Option<Vec3> {
    let eps = 1.0e-4;
    let min_x = (aabb.min_x + eps).floor() as i32;
    let max_x = (aabb.max_x - eps).floor() as i32;
    let min_y = (aabb.min_y + eps).floor() as i32;
    let max_y = (aabb.max_y - eps).floor() as i32;
    let min_z = (aabb.min_z + eps).floor() as i32;
    let max_z = (aabb.max_z - eps).floor() as i32;
    let mut result: Option<Vec3> = None;
    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let st = world.block_state(BlockPos::new(x, y, z));
                if let Some(m) = stuck_modifiers(st, weaving, true) {
                    result = Some(match result {
                        None => m,
                        Some(prev) => Vec3::new(prev.x.min(m.x), prev.y.min(m.y), prev.z.min(m.z)),
                    });
                }
            }
        }
    }
    result
}

/// Vanilla `mainSupportingBlockPos`-aware speed factor (`MH-081`): when straddling a block
/// boundary (e.g. stepping onto/off soul sand or honey blocks), `mainSupportingBlockPos` can
/// still point to the adjacent `1.0` block, whereas once all 4 AABB corners sit on soul sand /
/// honey, `0.4` is strictly enforced.
fn supporting_speed_factor(
    old_pos: Vec3,
    new_pos: Vec3,
    new_box: Aabb,
    world: &dyn BlockGetter,
) -> f64 {
    let center = f64::from(block_speed_factor_dyn(new_pos, world));
    if center >= 1.0 {
        return center;
    }
    let old_sf = f64::from(block_speed_factor_dyn(old_pos, world));
    if old_sf > center {
        return old_sf;
    }
    let eps = 1.0e-3;
    let corners = [
        Vec3::new(new_box.min_x + eps, new_pos.y, new_box.min_z + eps),
        Vec3::new(new_box.max_x - eps, new_pos.y, new_box.min_z + eps),
        Vec3::new(new_box.min_x + eps, new_pos.y, new_box.max_z - eps),
        Vec3::new(new_box.max_x - eps, new_pos.y, new_box.max_z - eps),
    ];
    let mut best = center;
    for c in corners {
        let cf = f64::from(block_speed_factor_dyn(c, world));
        if cf > best {
            best = cf;
        }
    }
    best
}

/// Vanilla `LivingEntity.onClimbable()` check at `blockPosition()` (`floor(pos)`).
/// Checks `#minecraft:climbable` (ladders, vines, weeping/twisting/cave vines, scaffolding)
/// and open trapdoors positioned directly above a same-facing `minecraft:ladder`.
fn climbable_info_at_pos(pos: Vec3, world: &dyn BlockGetter) -> (bool, bool) {
    let bp = BlockPos::new(
        pos.x.floor() as i32,
        pos.y.floor() as i32,
        pos.z.floor() as i32,
    );
    let st = world.block_state(bp);
    if st.is_climbable() {
        return (true, st.block().name() == "minecraft:scaffolding");
    }
    if st.block().name().ends_with("trapdoor") && st.property("open") == Some("true") {
        let below = world.block_state(BlockPos::new(bp.x, bp.y - 1, bp.z));
        if below.block().name() == "minecraft:ladder"
            && below.property("facing") == st.property("facing")
        {
            return (true, false);
        }
    }
    (false, false)
}

fn touches_fluid_surface(aabb: Aabb, world: &dyn BlockGetter) -> bool {
    let probe = Aabb::new(
        aabb.min_x,
        aabb.min_y - 0.16,
        aabb.min_z,
        aabb.max_x,
        aabb.max_y,
        aabb.max_z,
    );
    is_in_water_dyn(probe, world) || is_in_lava_dyn(probe, world)
}

fn is_horizontally_adjacent_solid(aabb: Aabb, world: &dyn BlockGetter) -> bool {
    let expanded = Aabb::new(
        aabb.min_x - 0.08,
        aabb.min_y + 0.05,
        aabb.min_z - 0.08,
        aabb.max_x + 0.08,
        aabb.max_y - 0.05,
        aabb.max_z + 0.08,
    );
    let min_x = expanded.min_x.floor() as i32;
    let max_x = expanded.max_x.floor() as i32;
    let min_y = expanded.min_y.floor() as i32;
    let max_y = expanded.max_y.floor() as i32;
    let min_z = expanded.min_z.floor() as i32;
    let max_z = expanded.max_z.floor() as i32;
    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let st = world.block_state(BlockPos::new(x, y, z));
                if st.physics().blocks_motion {
                    return true;
                }
            }
        }
    }
    false
}

/// Zero-allocation world view that masks bamboo and pointed dripstone to air while preserving all
/// other colliders. Used ONLY on Bedrock when a Phase check overlaps a block whose XZ sub-block
/// hash offset differs between Bedrock and Java.
struct OffsetBlockMaskWorld<'a>(&'a dyn BlockGetter);

impl BlockGetter for OffsetBlockMaskWorld<'_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        let st = self.0.block_state(pos);
        if is_bedrock_xz_offset_block(st) {
            BlockState::AIR
        } else {
            st
        }
    }

    #[inline]
    fn fluid_height_at(&self, pos: BlockPos) -> f64 {
        self.0.fluid_height_at(pos)
    }

    #[inline]
    fn world_border(&self) -> Option<mc_physics::BorderBox> {
        self.0.world_border()
    }

    #[inline]
    fn collision_border(&self) -> Option<mc_physics::BorderBox> {
        self.0.collision_border()
    }

    #[inline]
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<Aabb>> {
        self.0.moving_piston_shapes(pos)
    }
}

#[inline]
fn is_bedrock_xz_offset_block(st: BlockState) -> bool {
    matches!(
        st.block().name(),
        "minecraft:bamboo"
            | "minecraft:bamboo_sapling"
            | "minecraft:pointed_dripstone"
            | "minecraft:sulfur_spike"
    )
}

fn aabb_touches_offset_block(aabb: Aabb, world: &dyn BlockGetter) -> bool {
    let min_x = aabb.min_x.floor() as i32;
    let max_x = aabb.max_x.floor() as i32;
    let min_y = aabb.min_y.floor() as i32;
    let max_y = aabb.max_y.floor() as i32;
    let min_z = aabb.min_z.floor() as i32;
    let max_z = aabb.max_z.floor() as i32;
    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                if is_bedrock_xz_offset_block(world.block_state(BlockPos::new(x, y, z))) {
                    return true;
                }
            }
        }
    }
    false
}

/// Detect whether `old_box` or `new_box` intersects an upward (`drag=false`) or downward
/// (`drag=true`) `minecraft:bubble_column` (Bedrock-only scan).
fn bubble_column_flags(old_box: Aabb, new_box: Aabb, world: &dyn BlockGetter) -> (bool, bool) {
    let min_x = old_box.min_x.min(new_box.min_x).floor() as i32;
    let max_x = old_box.max_x.max(new_box.max_x).floor() as i32;
    let min_y = (old_box.min_y.min(new_box.min_y) - 0.1).floor() as i32;
    let max_y = old_box.max_y.max(new_box.max_y).floor() as i32;
    let min_z = old_box.min_z.min(new_box.min_z).floor() as i32;
    let max_z = old_box.max_z.max(new_box.max_z).floor() as i32;
    let mut up = false;
    let mut down = false;
    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                let st = world.block_state(BlockPos::new(x, y, z));
                if st.block().name() == "minecraft:bubble_column" {
                    if st.property("drag") == Some("true") {
                        down = true;
                    } else {
                        up = true;
                    }
                    if up && down {
                        return (true, true);
                    }
                }
            }
        }
    }
    (up, down)
}

#[inline]
fn is_on_soul_sand(feet: Vec3, world: &dyn BlockGetter) -> bool {
    let here = BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    );
    if world.block_state(here).block().name() == "minecraft:soul_sand" {
        return true;
    }
    world
        .block_state(on_pos(feet, 0.500_001))
        .block()
        .name()
        == "minecraft:soul_sand"
}

fn is_adjacent_to_honey(aabb: Aabb, world: &dyn BlockGetter) -> bool {
    let expanded = Aabb::new(
        aabb.min_x - 0.12,
        aabb.min_y,
        aabb.min_z - 0.12,
        aabb.max_x + 0.12,
        aabb.max_y,
        aabb.max_z + 0.12,
    );
    let min_x = expanded.min_x.floor() as i32;
    let max_x = expanded.max_x.floor() as i32;
    let min_y = expanded.min_y.floor() as i32;
    let max_y = expanded.max_y.floor() as i32;
    let min_z = expanded.min_z.floor() as i32;
    let max_z = expanded.max_z.floor() as i32;
    for y in min_y..=max_y {
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                if world.block_state(BlockPos::new(x, y, z)).block().name()
                    == "minecraft:honey_block"
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v_add;
    use mc_data::block::state_from_name_and_props;

    pub(super) struct FlatWorld {
        floor: BlockState,
        extra: Vec<(BlockPos, BlockState)>,
    }

    impl FlatWorld {
        pub(super) fn stone() -> Self {
            Self {
                floor: state_from_name_and_props("minecraft:stone", &[]).unwrap(),
                extra: Vec::new(),
            }
        }
        pub(super) fn with(mut self, x: i32, y: i32, z: i32, name: &str) -> Self {
            let st = state_from_name_and_props(name, &[]).unwrap();
            self.extra.push((BlockPos::new(x, y, z), st));
            self
        }
    }

    impl BlockGetter for FlatWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if let Some((_, s)) = self.extra.iter().find(|(p, _)| *p == pos) {
                return *s;
            }
            if pos.y <= 63 {
                self.floor
            } else {
                BlockState::AIR
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn simulate_legit_walk(
        world: &FlatWorld,
        verifier: &mut MovementVerifier,
        ctx: &PlayerContext,
        cfg: &MovementConfig,
        ticks: u64,
        forward: i8,
        sprint: bool,
        jump_every: Option<u64>,
        y_rot: f32,
    ) -> Vec<Finding> {
        let mut findings = Vec::new();
        let mut pos = verifier.pos;
        let mut vel = verifier.vel;
        let mut on_ground = verifier.on_ground;

        for t in 1..=ticks {
            let jump = jump_every.is_some_and(|n| on_ground && t % n == 1);
            let ectx = EntityCtx::moving(pos.y, false);
            let old_box = player_aabb(pos, ctx.half_extents);
            let in_w = is_in_water_dyn(old_box, world);
            let in_l = is_in_lava_dyn(old_box, world);
            let (applied, next_vel) = step_player_tick(
                world,
                old_box,
                pos,
                vel,
                on_ground,
                in_w,
                in_l,
                false,
                false,
                aabb_stuck_modifiers(old_box, world, ctx.weaving),
                y_rot,
                forward,
                0,
                sprint,
                jump,
                false,
                ctx.using_item,
                ctx,
                ectx,
            );
            pos = v_add(pos, applied);
            let new_box = player_aabb(pos, ctx.half_extents);
            let (_, df) = collide_dyn(new_box, Vec3::new(0.0, -0.05, 0.0), 0.0, false, world, &[], Some(ectx));
            on_ground = df.on_ground;
            vel = next_vel;

            let cm = ClientMove {
                pos,
                y_rot,
                x_rot: 0.0,
                on_ground,
                sprinting: sprint,
                sneaking: false,
                tick: t,
            };
            let f = verifier.verify_tick(world, &cm, ctx, cfg);
            findings.extend(f.iter().copied());
        }
        findings
    }

    #[test]
    fn legit_walk_sprint_jump_and_stairs_zero_false_positives() {
        let world = FlatWorld::stone()
            .with(0, 64, 5, "minecraft:stone_slab")
            .with(0, 64, 6, "minecraft:stone");
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);

        let f1 = simulate_legit_walk(&world, &mut v, &ctx, &cfg, 20, 1, false, None, 0.0);
        assert!(f1.is_empty(), "legit walk flagged: {f1:?}");

        let f2 = simulate_legit_walk(&world, &mut v, &ctx, &cfg, 30, 1, true, Some(12), 0.0);
        assert!(f2.is_empty(), "legit sprint-jump flagged: {f2:?}");
    }

    #[test]
    fn legit_water_swimming_zero_false_positives() {
        let mut world = FlatWorld::stone();
        for z in 0..8 {
            for x in -1..=1 {
                world = world.with(x, 64, z, "minecraft:water");
                world = world.with(x, 65, z, "minecraft:water");
            }
        }
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.5, 0.5), false);
        let f = simulate_legit_walk(&world, &mut v, &ctx, &cfg, 30, 1, true, Some(3), 0.0);
        assert!(f.is_empty(), "legit swim flagged: {f:?}");
    }

    #[test]
    fn legit_lava_sinking_and_swimming_zero_fp_and_lava_jesus_detected() {
        let mut world = FlatWorld::stone();
        for z in 0..8 {
            for x in -1..=1 {
                for y in 64..=67 {
                    world = world.with(x, y, z, "minecraft:lava");
                }
            }
        }
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Legit deep-lava passive sinking using independent vanilla lava kinematics:
        //    each tick: apply vel -> vel = vel * 0.5; vel.y -= 0.08 / 4.0 (-0.02).
        let mut v = MovementVerifier::new(Vec3::new(0.5, 66.5, 0.5), false);
        let mut pos = v.pos;
        let mut vel = Vec3::ZERO;
        for t in 1..=20u64 {
            if vel.x.abs() < 0.003 { vel.x = 0.0; }
            if vel.y.abs() < 0.003 { vel.y = 0.0; }
            if vel.z.abs() < 0.003 { vel.z = 0.0; }
            let old_box = player_aabb(pos, ctx.half_extents);
            let ectx = EntityCtx::moving(pos.y, false);
            let (applied, _) = collide_dyn(old_box, vel, ctx.step_height, false, &world, &[], Some(ectx));
            pos = v_add(pos, applied);
            let shallow = fluid_height_dyn(old_box, &world, FluidKind::Lava) <= 0.4;
            let mut next_vel = if shallow {
                let mv = Vec3::new(applied.x * 0.5, applied.y * 0.800_000_011_920_929, applied.z * 0.5);
                fluid_falling_adjusted(mv, BASE_GRAVITY, vel.y <= 0.0)
            } else {
                Vec3::new(applied.x * 0.5, applied.y * 0.5, applied.z * 0.5)
            };
            next_vel.y -= BASE_GRAVITY / 4.0;
            vel = next_vel;

            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "legit deep lava sinking flagged on tick {t}: {f:?}");
        }

        // 2. Legit lava upward swimming (holding jump = +0.04/tick) + forward input.
        let mut v2 = MovementVerifier::new(Vec3::new(0.5, 65.0, 0.5), false);
        let mut pos2 = v2.pos;
        let mut vel2 = Vec3::ZERO;
        for t in 1..=20u64 {
            if vel2.x.abs() < 0.003 { vel2.x = 0.0; }
            if vel2.y.abs() < 0.003 { vel2.y = 0.0; }
            if vel2.z.abs() < 0.003 { vel2.z = 0.0; }
            vel2.y += 0.04;
            vel2 = add_input_vector(vel2, Vec3::new(0.0, 0.0, 1.0), 0.02, 0.0);
            let old_box = player_aabb(pos2, ctx.half_extents);
            let ectx = EntityCtx::moving(pos2.y, false);
            let (applied, _) = collide_dyn(old_box, vel2, ctx.step_height, false, &world, &[], Some(ectx));
            pos2 = v_add(pos2, applied);
            let shallow = fluid_height_dyn(old_box, &world, FluidKind::Lava) <= 0.4;
            let mut next_vel = if shallow {
                let mv = Vec3::new(applied.x * 0.5, applied.y * 0.800_000_011_920_929, applied.z * 0.5);
                fluid_falling_adjusted(mv, BASE_GRAVITY, vel2.y <= 0.0)
            } else {
                Vec3::new(applied.x * 0.5, applied.y * 0.5, applied.z * 0.5)
            };
            next_vel.y -= BASE_GRAVITY / 4.0;
            vel2 = next_vel;

            let cm = ClientMove {
                pos: pos2,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v2.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "legit lava swimming flagged on tick {t}: {f:?}");
        }

        // 3. Cheat trace: walking flat across the top of lava (Jesus on lava).
        let mut v_cheat = MovementVerifier::new(Vec3::new(0.5, 68.0, 0.5), false);
        let mut caught_jesus = false;
        for t in 1..=12u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 68.0, 0.5 + t as f64 * 0.22),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v_cheat.verify_tick(&world, &cm, &ctx, &cfg);
            if f.contains(CheckKind::Jesus) || f.contains(CheckKind::Fly) {
                caught_jesus = true;
            }
        }
        assert!(caught_jesus, "lava Jesus walk was not detected");

        // 4. Cheat trace: hovering flat inside deep lava without sinking or swimming up.
        let mut v_hover = MovementVerifier::new(Vec3::new(0.5, 66.5, 0.5), false);
        let mut caught_hover = false;
        for t in 1..=14u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 66.5, 0.5 + t as f64 * 0.03),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v_hover.verify_tick(&world, &cm, &ctx, &cfg);
            if f.contains(CheckKind::Jesus) || f.contains(CheckKind::Fly) {
                caught_hover = true;
            }
        }
        assert!(caught_hover, "deep lava flat hover was not detected");
    }

    #[test]
    fn custom_gravity_and_jump_strength_attributes_zero_fp_and_fly_cheat_detected() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();

        // 1. Legit low-gravity (0.02) + boosted jump_strength (0.65) jump arc.
        let low_g_ctx = PlayerContext {
            gravity: 0.02,
            jump_strength: 0.65,
            ..Default::default()
        };
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = v.pos;
        let mut vy = 0.65_f64;
        for t in 1..=25u64 {
            let next_y = (pos.y + vy).max(64.0);
            let on_ground = next_y <= 64.0 + 1.0e-7;
            pos.y = next_y;
            vy = if on_ground { 0.0 } else { (vy - 0.02) * 0.98 };
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &low_g_ctx, &cfg);
            assert!(f.is_empty(), "legit low-gravity/custom-jump arc flagged on tick {t}: {f:?}");
        }

        // 2. Legit zero-gravity attribute with Slow Falling (effective_gravity must stay 0.0).
        let zero_g_ctx = PlayerContext {
            gravity: 0.0,
            slow_falling: true,
            ..Default::default()
        };
        assert_eq!(zero_g_ctx.effective_gravity(true), 0.0);
        let mut v_zero = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        for t in 1..=12u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v_zero.verify_tick(&world, &cm, &zero_g_ctx, &cfg);
            assert!(f.is_empty(), "legit zero-gravity hover flagged on tick {t}: {f:?}");
        }

        // 3. Cheat trace: ascending mid-air under low-gravity (0.02) still flags Fly.
        let mut v_cheat = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let mut caught_fly = false;
        for t in 1..=8u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_cheat.verify_tick(&world, &cm, &low_g_ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "mid-air fly under custom low gravity was not detected");
    }

    #[test]
    fn legit_knockback_zero_false_positives() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let kb = Vec3::new(0.35, 0.4, 0.0);
        v.push_velocity(kb, 1);

        // Client receives KB on tick 3.
        let mut pos = v.pos;
        for t in 1..=2 {
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            assert!(v.verify_tick(&world, &cm, &ctx, &cfg).is_empty());
        }
        let ectx = EntityCtx::moving(pos.y, false);
        let (applied, next_vel) = step_player_tick(&world, player_aabb(pos, ctx.half_extents), pos, kb, true, false, false, false, false, None, 0.0, 0, 0, false, false, false, false, &ctx, ectx);
        pos = v_add(pos, applied);
        let cm3 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 3 };
        assert!(v.verify_tick(&world, &cm3, &ctx, &cfg).is_empty());

        let (applied4, _) = step_player_tick(&world, player_aabb(pos, ctx.half_extents), pos, next_vel, false, false, false, false, false, None, 0.0, 0, 0, false, false, false, false, &ctx, ectx);
        pos = v_add(pos, applied4);
        let cm4 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 4 };
        assert!(v.verify_tick(&world, &cm4, &ctx, &cfg).is_empty());
    }

    #[test]
    fn detects_fly_speed_step_noslow_nofall_jesus_antikb_phase() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Fly
        let mut v = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let mut caught_fly = false;
        for t in 1..=6 {
            let cm = ClientMove { pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "Fly not detected");

        // 2. Speed
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut caught_speed = false;
        for t in 1..=5 {
            let cm = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5 + t as f64 * 0.75), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: true, sneaking: false, tick: t };
            if v.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::Speed) {
                caught_speed = true;
            }
        }
        assert!(caught_speed, "Speed not detected");

        // 3. Step (1.5 block instant step)
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut caught_step = false;
        for t in 1..=3 {
            let cm = ClientMove { pos: Vec3::new(0.5, 65.5, 0.5 + t as f64 * 0.2), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            if f.contains(CheckKind::Step) || f.contains(CheckKind::Fly) {
                caught_step = true;
            }
        }
        assert!(caught_step, "Step not detected");

        // 4. NoSlow
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let slow_ctx = PlayerContext { using_item: true, ..Default::default() };
        let mut caught_noslow = false;
        let mut pos = v.pos;
        let mut vel = Vec3::ZERO;
        for t in 1..=8 {
            let ectx = EntityCtx::moving(pos.y, false);
            let (applied, next_vel) = step_player_tick(&world, player_aabb(pos, ctx.half_extents), pos, vel, true, false, false, false, false, None, 0.0, 1, 0, false, false, false, false, &ctx, ectx);
            pos = v_add(pos, applied);
            vel = next_vel;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            if v.verify_tick(&world, &cm, &slow_ctx, &cfg).contains(CheckKind::NoSlow) {
                caught_noslow = true;
            }
        }
        assert!(caught_noslow, "NoSlow not detected");

        // 5. NoFall (spoof on_ground=true while falling in air)
        let mut v = MovementVerifier::new(Vec3::new(0.5, 80.0, 0.5), false);
        let mut caught_nofall = false;
        for t in 1..=6 {
            let cm = ClientMove { pos: Vec3::new(0.5, 80.0 - t as f64 * 0.3, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            if v.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::NoFall) {
                caught_nofall = true;
            }
        }
        assert!(caught_nofall, "NoFall not detected");

        // 6. Jesus (walking flat across water surface)
        let mut water_world = FlatWorld::stone();
        for z in 0..10 {
            for x in -1..=1 {
                water_world = water_world.with(x, 64, z, "minecraft:water");
            }
        }
        let mut v = MovementVerifier::new(Vec3::new(0.5, 65.0, 0.5), false);
        let mut caught_jesus = false;
        for t in 1..=10 {
            let cm = ClientMove { pos: Vec3::new(0.5, 65.0, 0.5 + t as f64 * 0.25), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v.verify_tick(&water_world, &cm, &ctx, &cfg).contains(CheckKind::Jesus) {
                caught_jesus = true;
            }
        }
        assert!(caught_jesus, "Jesus not detected");

        // 7. AntiKB (standing completely still when knockback sent)
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v.push_velocity(Vec3::new(0.4, 0.4, 0.0), 1);
        let mut caught_antikb = false;
        for t in 1..=35 {
            let cm = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            if v.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::AntiKb) {
                caught_antikb = true;
            }
        }
        assert!(caught_antikb, "AntiKB not detected");

        // 8. Phase (clipping through a solid stone wall)
        let wall_world = FlatWorld::stone().with(0, 64, 1, "minecraft:stone").with(0, 65, 1, "minecraft:stone");
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        // First clean tick
        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        v.verify_tick(&wall_world, &cm1, &ctx, &cfg);
        let cm2 = ClientMove { pos: Vec3::new(0.5, 64.0, 1.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 2 };
        assert!(v.verify_tick(&wall_world, &cm2, &ctx, &cfg).contains(CheckKind::Phase), "Phase not detected");
    }

    #[test]
    fn detects_elytra_spider_boatfly_and_allows_potions_ice_slime_tp() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();

        // 1. Legit Speed II + Jump Boost II + Slow Falling zero false positives
        let potion_ctx = PlayerContext {
            speed_level: 2,
            jump_boost_level: 2,
            slow_falling: true,
            ..Default::default()
        };
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let f_pot = simulate_legit_walk(&world, &mut v, &potion_ctx, &cfg, 25, 1, true, Some(10), 0.0);
        assert!(f_pot.is_empty(), "legit potion movement flagged: {f_pot:?}");

        // 2. Legit Blue Ice sprinting
        let mut ice_world = FlatWorld::stone();
        for z in 0..16 {
            ice_world = ice_world.with(0, 63, z, "minecraft:blue_ice");
        }
        let mut v_ice = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let f_ice = simulate_legit_walk(&ice_world, &mut v_ice, &PlayerContext::default(), &cfg, 20, 1, true, None, 0.0);
        assert!(f_ice.is_empty(), "legit blue ice sprint flagged: {f_ice:?}");

        // 3. Teleport reset zeroes velocity and does not false flag
        let mut v_tp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_tp.push_teleport(Vec3::new(100.5, 72.0, -50.5));
        let tp_cm = ClientMove { pos: Vec3::new(100.5, 72.0, -50.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_tp.verify_tick(&world, &tp_cm, &PlayerContext::default(), &cfg).is_empty());

        // 4. Elytra cheat (ascending rapidly horizontally with no firework boost)
        let elytra_ctx = PlayerContext { fall_flying: true, ..Default::default() };
        let mut v_el = MovementVerifier::new(Vec3::new(0.5, 80.0, 0.5), false);
        let mut caught_elytra = false;
        for t in 1..=5 {
            let cm = ClientMove { pos: Vec3::new(0.5, 80.0 + t as f64 * 0.5, 0.5 + t as f64 * 2.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v_el.verify_tick(&world, &cm, &elytra_ctx, &cfg).contains(CheckKind::Elytra) {
                caught_elytra = true;
            }
        }
        assert!(caught_elytra, "Elytra exploit not detected");

        // 5. Spider (climbing up solid stone wall with no ladder)
        let wall = FlatWorld::stone()
            .with(0, 64, 1, "minecraft:stone")
            .with(0, 65, 1, "minecraft:stone")
            .with(0, 66, 1, "minecraft:stone");
        let mut v_sp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.65), false);
        let mut caught_spider = false;
        for t in 1..=8 {
            let cm = ClientMove { pos: Vec3::new(0.5, 64.0 + t as f64 * 0.25, 0.65), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v_sp.verify_tick(&wall, &cm, &PlayerContext::default(), &cfg).contains(CheckKind::Spider) {
                caught_spider = true;
            }
        }
        assert!(caught_spider, "Spider climb exploit not detected");

        // 6. BoatFly
        let boat_ctx = PlayerContext { in_vehicle: true, vehicle_floats: true, ..Default::default() };
        let mut v_bf = MovementVerifier::new(Vec3::new(0.5, 80.0, 0.5), false);
        let mut caught_boatfly = false;
        for t in 1..=8 {
            let cm = ClientMove { pos: Vec3::new(0.5, 80.0 + t as f64 * 0.2, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v_bf.verify_tick(&world, &cm, &boat_ctx, &cfg).contains(CheckKind::BoatFly) {
                caught_boatfly = true;
            }
        }
        assert!(caught_boatfly, "BoatFly not detected");
    }

    #[test]
    fn regression_nan_elytra_post_tp_pending_kb_and_scaffolding_climbables() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Non-finite Elytra / movement packet does not poison `self.vel` to NaN.
        let mut v_nan = MovementVerifier::new(Vec3::new(0.5, 80.0, 0.5), false);
        let elytra_ctx = PlayerContext { fall_flying: true, ..Default::default() };
        let nan_cm = ClientMove {
            pos: Vec3::new(0.5, 80.0, 0.5),
            y_rot: f32::NAN,
            x_rot: 0.0,
            on_ground: false,
            sprinting: false,
            sneaking: false,
            tick: 1,
        };
        assert!(!v_nan.verify_tick(&world, &nan_cm, &elytra_ctx, &cfg).is_empty());
        assert!(v_nan.vel.x.is_finite() && v_nan.vel.y.is_finite() && v_nan.vel.z.is_finite());

        // 2. Teleport clears stale pending knockbacks so post-TP ticks do not false-flag AntiKB.
        let mut v_tp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_tp.push_velocity(Vec3::new(0.4, 0.4, 0.0), 1);
        v_tp.push_teleport(Vec3::new(50.5, 64.0, 50.5));
        let tp_cm = ClientMove {
            pos: Vec3::new(50.5, 64.0, 50.5),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            sprinting: false,
            sneaking: false,
            tick: 2,
        };
        assert!(v_tp.verify_tick(&world, &tp_cm, &ctx, &cfg).is_empty());
        for t in 3..=35 {
            let idle = ClientMove {
                pos: Vec3::new(50.5, 64.0, 50.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            assert!(
                !v_tp.verify_tick(&world, &idle, &ctx, &cfg).contains(CheckKind::AntiKb),
                "stale pre-teleport KB caused AntiKb false positive at tick {t}"
            );
        }

        // 3. Scaffolding sneak-descent (-0.15/tick) and ladder-edge AABB overlap produce zero FPs.
        let mut scaff_world = FlatWorld::stone();
        for y in 64..=70 {
            scaff_world = scaff_world.with(0, y, 0, "minecraft:scaffolding");
        }
        let mut v_scaff = MovementVerifier::new(Vec3::new(0.5, 68.0, 0.5), false);
        let mut y = 68.0;
        let mut vel_y = 0.0_f64;
        for t in 1..=8 {
            // Vanilla scaffolding sneak descent: clamped to -0.15, minus gravity * 0.98
            let applied_y = (vel_y.max(-0.15)) * 1.0;
            y += applied_y;
            vel_y = (applied_y - BASE_GRAVITY) * 0.98;
            let cm = ClientMove {
                pos: Vec3::new(0.5, y, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: true,
                tick: t,
            };
            let f = v_scaff.verify_tick(&scaff_world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "legit scaffolding sneak descent flagged at tick {t}: {f:?}");
        }

        // Vanilla `LivingEntity.onClimbable()` checks `blockPosition()` (feet block), NOT
        // head-height or adjacent AABB-edge blocks, so hanging/adjacent vines do not trigger
        // climbable clamping when sprinting past them.
        let ladder_world = FlatWorld::stone()
            .with(1, 65, 0, "minecraft:ladder")
            .with(0, 65, 0, "minecraft:vine")
            .with(0, 64, 0, "minecraft:vine");
        let (on_c_head_only, _) = climbable_info_at_pos(Vec3::new(1.5, 64.0, 0.5), &ladder_world);
        assert!(!on_c_head_only, "head-only climbable must not count as onClimbable");
        let (on_c_side_only, _) = climbable_info_at_pos(Vec3::new(0.85, 64.0, 0.5), &ladder_world);
        assert!(on_c_side_only, "feet inside (0, 64, 0) vine must count as onClimbable");
        let (on_c_outside, _) = climbable_info_at_pos(Vec3::new(1.15, 64.0, 0.5), &ladder_world);
        assert!(!on_c_outside, "adjacent AABB edge must not count as onClimbable");
    }

    /// Independent vanilla-physics client simulator (exact `LivingEntity` tick order) used to
    /// verify zero false positives across jungle sprinting, vines, and +1 block ledges.
    #[allow(clippy::too_many_arguments)]
    fn vanilla_client_step(
        world: &dyn BlockGetter,
        pos: Vec3,
        mut vel: Vec3,
        on_ground: bool,
        y_rot: f32,
        forward: i8,
        strafe: i8,
        sprint: bool,
        jump: bool,
        sneak: bool,
    ) -> (Vec3, Vec3, bool) {
        if vel.x.abs() < 0.003 { vel.x = 0.0; }
        if vel.y.abs() < 0.003 { vel.y = 0.0; }
        if vel.z.abs() < 0.003 { vel.z = 0.0; }

        let mut f_in = f64::from(forward) * 0.98;
        let mut s_in = f64::from(strafe) * 0.98;
        if sneak {
            f_in *= 0.3;
            s_in *= 0.3;
        }
        let input = Vec3::new(s_in, 0.0, f_in);

        if jump && on_ground {
            vel.y = JUMP_Y * f64::from(block_jump_factor_dyn(pos, world));
            if sprint {
                let rad = y_rot * 0.017_453_292_f32;
                vel.x -= f64::from(sin(f64::from(rad))) * 0.2;
                vel.z += f64::from(cos(f64::from(rad))) * 0.2;
            }
        }

        let attr_speed = if sprint { 0.1 * SPRINT_MULTIPLIER } else { 0.1 };
        let block_fric = if on_ground {
            compute_modified_friction(world.block_state(on_pos(pos, 0.500_001)).physics().friction, 1.0)
        } else {
            1.0
        };
        let total_friction = if on_ground { block_fric * 0.91_f32 } else { 0.91_f32 };
        let move_speed = if on_ground {
            friction_influenced_speed(true, block_fric, attr_speed as f32, false)
        } else if sprint {
            0.025_999_999_f32
        } else {
            0.02_f32
        };
        vel = add_input_vector(vel, input, move_speed, y_rot);

        let (on_c_old, is_scaff) = climbable_info_at_pos(pos, world);
        if on_c_old {
            vel.x = vel.x.clamp(-0.15, 0.15);
            vel.z = vel.z.clamp(-0.15, 0.15);
            if vel.y < -0.15 { vel.y = -0.15; }
            if sneak && !is_scaff && vel.y < 0.0 { vel.y = 0.0; }
        }

        let half = Vec3::new(PLAYER_HALF_XZ, PLAYER_HALF_Y, PLAYER_HALF_XZ);
        let old_box = player_aabb(pos, half);
        let ectx = EntityCtx::moving(pos.y, sneak);
        let (applied, flags) = collide_dyn(old_box, vel, 0.6, on_ground, world, &[], Some(ectx));
        let new_pos = v_add(pos, applied);

        let mut post_vel = vel;
        if (applied.x - vel.x).abs() > 1.0e-7 { post_vel.x = 0.0; }
        if (applied.y - vel.y).abs() > 1.0e-7 || flags.on_ground { post_vel.y = 0.0; }
        if (applied.z - vel.z).abs() > 1.0e-7 { post_vel.z = 0.0; }

        let (on_c_new, _) = climbable_info_at_pos(new_pos, world);
        if (flags.horizontal || jump) && on_c_new {
            post_vel.y = 0.2;
        }
        let next_vel = Vec3::new(
            post_vel.x * f64::from(total_friction),
            (post_vel.y - BASE_GRAVITY) * 0.98_f64,
            post_vel.z * f64::from(total_friction),
        );
        (new_pos, next_vel, flags.on_ground)
    }

    #[test]
    fn regression_jungle_sprinting_vines_climbing_and_one_block_ledges() {
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Sprinting and sprint-jumping under hanging vines (head height y=65) and beside
        // side vines (x=1, y=64..=66) produces ZERO Speed/Fly false positives.
        let mut canopy = FlatWorld::stone();
        for z in 1..=12 {
            canopy = canopy
                .with(0, 65, z, "minecraft:vine")
                .with(1, 64, z, "minecraft:vine")
                .with(1, 65, z, "minecraft:vine");
        }
        let mut v = MovementVerifier::new(Vec3::new(0.75, 64.0, 0.5), true);
        let mut pos = v.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=35 {
            let jump = on_ground && t % 10 == 3;
            let (np, nv, ng) = vanilla_client_step(&canopy, pos, vel, on_ground, 0.0, 1, 0, true, jump, false);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: true, sneaking: false, tick: t };
            let f = v.verify_tick(&canopy, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "sprinting past/under hanging jungle vines flagged at tick {t}: {f:?}");
        }

        // 2. Sprinting into vines on a jungle tree trunk, climbing 35 ticks (~4 blocks) at vanilla
        // 0.1176 b/t, and cresting off the top of the vine produces ZERO Fly/Speed FPs.
        let mut tree = FlatWorld::stone();
        for y in 64..=69 {
            tree = tree
                .with(0, y, 3, "minecraft:jungle_log")
                .with(0, y, 2, "minecraft:vine");
        }
        let mut v_tree = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = v_tree.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=70 {
            let (np, nv, ng) = vanilla_client_step(&tree, pos, vel, on_ground, 0.0, 1, 0, true, false, false);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: true, sneaking: false, tick: t };
            let f = v_tree.verify_tick(&tree, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "climbing jungle tree vine flagged at tick {t} (y={:.3}): {f:?}", pos.y);
        }
        assert!(pos.y > 69.5, "test player should have climbed over the 6-block vine trunk, reached y={:.3}", pos.y);

        // 3. Free-hanging vine (no trunk behind): jump from ground inside vine, climb by holding
        // Space, release Space to fall, then hold Shift to cling motionless -> ZERO FPs.
        let mut hanging = FlatWorld::stone();
        for y in 64..=72 {
            hanging = hanging.with(0, y, 0, "minecraft:vine");
        }
        let mut v_hang = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = v_hang.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=45 {
            let jump = t <= 20;
            let sneak = t >= 30;
            let (np, nv, ng) = vanilla_client_step(&hanging, pos, vel, on_ground, 0.0, 0, 0, false, jump, sneak);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: false, sneaking: sneak, tick: t };
            let f = v_hang.verify_tick(&hanging, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "free-hanging vine climb/release/cling flagged at tick {t} (y={:.3}): {f:?}", pos.y);
        }

        // 4. Sprint-jumping onto a +1 block ledge (where tick 3 rises through y = 65.001336
        // with `on_ground = false`) must NOT falsely apply ground friction and flag Speed.
        let mut hill = FlatWorld::stone();
        for z in 2..=12 {
            hill = hill.with(0, 64, z, "minecraft:grass_block");
        }
        let mut v_hill = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = v_hill.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=25 {
            let jump = on_ground && (t == 3 || t == 14);
            let (np, nv, ng) = vanilla_client_step(&hill, pos, vel, on_ground, 0.0, 1, 0, true, jump, false);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: true, sneaking: false, tick: t };
            let f = v_hill.verify_tick(&hill, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "sprint-jump onto +1 block ledge flagged at tick {t} (y={:.4}): {f:?}", pos.y);
        }
        assert!(pos.y >= 65.0, "test player should have climbed onto the +1 block ledge, y={:.3}", pos.y);

        // 5. Jumping off a ledge across a gap into a mid-air hanging vine while holding Space,
        // catching the vine mid-fall, climbing up, and stepping out the top onto a branch.
        let mut gap = FlatWorld::stone();
        for z in 0..=1 {
            gap = gap.with(0, 64, z, "minecraft:jungle_log");
        }
        for y in 64..=69 {
            gap = gap.with(0, y, 4, "minecraft:vine");
        }
        gap = gap.with(0, 69, 5, "minecraft:jungle_leaves");
        let mut v_gap = MovementVerifier::new(Vec3::new(0.5, 65.0, 0.5), true);
        let mut pos = v_gap.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=50 {
            let jump = (on_ground && t == 4) || pos.z >= 3.8;
            let fwd = if pos.y >= 69.8 {
                1
            } else if pos.z < 4.2 {
                1
            } else if pos.z > 4.6 {
                -1
            } else {
                0
            };
            let sprint = fwd > 0 && t <= 10;
            let (np, nv, ng) = vanilla_client_step(&gap, pos, vel, on_ground, 0.0, fwd, 0, sprint, jump, false);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: sprint, sneaking: false, tick: t };
            let f = v_gap.verify_tick(&gap, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "mid-air jump catch into hanging vine flagged at tick {t} (pos={pos:?}): {f:?}");
        }
        assert!(pos.y > 68.0, "test player should have caught hanging vine and climbed, y={:.3}", pos.y);

        // 6. Real MC client 0.98 input scaling while sprint-jumping diagonally and air-strafing
        // around jungle trees with hanging vines -> ZERO FPs.
        let mut v_diag = MovementVerifier::new(Vec3::new(0.75, 64.0, 0.5), true);
        let mut pos = v_diag.pos;
        let mut vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut on_ground = true;
        for t in 1..=30 {
            let jump = on_ground && t % 9 == 2;
            // Air-strafe with fwd=0, strf=1 while still sprinting mid-air on ticks 5..=7.
            let (fwd, strf) = if !on_ground && (5..=7).contains(&(t % 9)) { (0, 1) } else { (1, 1) };
            let y_rot = (t as f32) * 3.0;
            let (np, nv, ng) = vanilla_client_step(&canopy, pos, vel, on_ground, y_rot, fwd, strf, true, jump, false);
            pos = np;
            vel = nv;
            on_ground = ng;
            let cm = ClientMove { pos, y_rot, x_rot: 0.0, on_ground, sprinting: true, sneaking: false, tick: t };
            let f = v_diag.verify_tick(&canopy, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "diagonal sprint-jump & air-strafe flagged at tick {t}: {f:?}");
        }

        // 7. Security regression: FastClimb exploit (+0.25 b/t up a real vine) MUST still flag Fly.
        let mut v_fc = MovementVerifier::new(Vec3::new(0.5, 65.0, 0.5), false);
        let mut caught_fastclimb = false;
        for t in 1..=8 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 65.0 + t as f64 * 0.25, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_fc.verify_tick(&hanging, &cm, &ctx, &cfg).contains(CheckKind::Fly) {
                caught_fastclimb = true;
            }
        }
        assert!(caught_fastclimb, "FastClimb exploit (0.25 b/t on vine) must be detected as Fly");
    }

    #[test]
    fn regression_accept_teleport_immediate_move_and_fp_fixes() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. MC 26.3 ServerboundAcceptTeleportation: after ack_teleport(1024.5, 64.0, 7.5),
        // client's next MovePlayerPos is already > 0.001 blocks away (walking immediately).
        let mut v_tp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let dest = Vec3::new(1024.5, 64.0, 7.5);
        v_tp.push_teleport(dest);
        v_tp.ack_teleport(dest, true);
        let ectx = EntityCtx::moving(dest.y, false);
        let (applied, _next_vel) = step_player_tick(
            &world,
            player_aabb(dest, ctx.half_extents),
            dest,
            Vec3::ZERO,
            true,
            false,
            false,
            false,
            false,
            None,
            0.0,
            1,
            0,
            true,
            false,
            false,
            false,
            &ctx,
            ectx,
        );
        let moved = v_add(dest, applied);
        assert!(v_len(v_sub(moved, dest)) > 1.0e-3);
        let cm = ClientMove {
            pos: moved,
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: true,
            sprinting: true,
            sneaking: false,
            tick: 1,
        };
        let f = v_tp.verify_tick(&world, &cm, &ctx, &cfg);
        assert!(f.is_empty(), "post-ack_teleport immediate walk false-flagged: {f:?}");

        // 2. Superseding replacement velocities: v1 followed by v2 where client only applies v2
        // must NOT trigger AntiKB for v1.
        let mut v_kb = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_kb.push_velocity(Vec3::new(-0.4, 0.4, 0.0), 1);
        let kb2 = Vec3::new(0.4, 0.4, 0.0);
        v_kb.push_velocity(kb2, 2);
        let mut pos = v_kb.pos;
        let (a2, nv2) = step_player_tick(
            &world,
            player_aabb(pos, ctx.half_extents),
            pos,
            kb2,
            true,
            false,
            false,
            false,
            false,
            None,
            0.0,
            0,
            0,
            false,
            false,
            false,
            false,
            &ctx,
            EntityCtx::moving(pos.y, false),
        );
        pos = v_add(pos, a2);
        let cm_kb = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 3 };
        assert!(v_kb.verify_tick(&world, &cm_kb, &ctx, &cfg).is_empty());
        let mut vel = nv2;
        for t in 4..=35 {
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos, ctx.half_extents),
                pos,
                vel,
                pos.y <= 64.001,
                false,
                false,
                false,
                false,
                None,
                0.0,
                0,
                0,
                false,
                false,
                false,
                false,
                &ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm_t = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: pos.y <= 64.001, sprinting: false, sneaking: false, tick: t };
            let ft = v_kb.verify_tick(&world, &cm_t, &ctx, &cfg);
            assert!(!ft.contains(CheckKind::AntiKb), "superseded velocity caused AntiKb FP at tick {t}: {ft:?}");
        }

        // 3. Item-use RTT transition grace: toggling using_item=true mid-sprint tolerates RTT
        // ticks of pre-slowdown packets, then still catches sustained NoSlow afterward.
        let mut v_ns = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let _ = simulate_legit_walk(&world, &mut v_ns, &ctx, &cfg, 5, 1, true, None, 0.0);
        let use_ctx = PlayerContext { using_item: true, rtt_ticks: 2, ..Default::default() };
        let mut pos = v_ns.pos;
        let mut vel = v_ns.vel;
        let mut caught_late_noslow = false;
        for t in 6..=16 {
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos, ctx.half_extents),
                pos,
                vel,
                true,
                false,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                false,
                false,
                false,
                false,
                &ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm_t = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            let ft = v_ns.verify_tick(&world, &cm_t, &use_ctx, &cfg);
            if t <= 7 {
                assert!(ft.is_empty(), "item-use RTT transition tick {t} false-flagged: {ft:?}");
            }
            if ft.contains(CheckKind::NoSlow) {
                caught_late_noslow = true;
            }
        }
        assert!(caught_late_noslow, "sustained NoSlow after RTT grace must still be detected");
    }

    #[test]
    fn declared_input_simultaneous_wasd_sprint_jump_edge_zero_fp_and_air_jump_fly_detected() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();

        // 1. Legit side: standing/strafing player presses W + Space (sprint-jump) on a tick where
        //    `MovePlayerPos` arrives 1 tick ahead of `ServerboundPlayerInput`, then completes the
        //    full jump arc -> 0 Fly/Speed/Spider false positives.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        let mut vel = Vec3::ZERO;
        let mut on_ground = true;
        for t in 1..=16u64 {
            let jump_tick = t == 2;
            let sprinting = t >= 2;
            let (fwd, strf) = if t == 1 { (0, 0) } else { (1, 0) };
            // On tick 2 (jump takeoff), `declared_input` lags by 1 tick (still all-false/idle)
            // while `client.sprinting` is already true from START_SPRINTING.
            let di = if t <= 2 {
                DeclaredInput::default()
            } else {
                DeclaredInput {
                    forward: true,
                    sprint: true,
                    ..Default::default()
                }
            };
            let ctx = PlayerContext {
                declared_input: Some(di),
                ..Default::default()
            };
            let (applied, next_vel) = step_player_tick(
                &world,
                player_aabb(pos, ctx.half_extents),
                pos,
                vel,
                on_ground,
                false,
                false,
                false,
                false,
                None,
                0.0,
                fwd,
                strf,
                sprinting,
                jump_tick,
                false,
                false,
                &ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, applied);
            vel = next_vel;
            on_ground = pos.y <= 64.0001;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground,
                sprinting,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit simultaneous W+Space sprint-jump edge lagged PlayerInput flagged at tick {t}: {f:?}"
            );
        }

        // 2. Cheat side: mid-air jump (Fly) with `declared_input: Some(...)` must still flag Fly.
        let mut v_cheat = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let ctx_cheat = PlayerContext {
            declared_input: Some(DeclaredInput {
                forward: true,
                jump: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut caught_fly = false;
        for t in 1..=6u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.42, 0.5 + t as f64 * 0.2),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_cheat.verify_tick(&world, &cm, &ctx_cheat, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "mid-air jump with declared_input must still flag Fly");
    }

    #[test]
    fn noslow_release_packet_race_zero_fp_and_sustained_noslow_detected() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();

        // 1. Legit side: player eats/blocks for 8 ticks at 0.2x speed, then releases right-click
        //    with `MovePlayerPos` arriving 2 ticks ahead of `RELEASE_USE_ITEM`, then walks normally
        //    -> 0 NoSlow/Speed false positives.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        let mut vel = Vec3::ZERO;
        let use_ctx = PlayerContext { using_item: true, rtt_ticks: 1, ..Default::default() };
        let normal_ctx = PlayerContext { using_item: false, rtt_ticks: 1, ..Default::default() };
        for t in 1..=16u64 {
            // Client actually slows for ticks 1..=8, then releases item at tick 9.
            let client_using = t <= 8;
            // Server still sees `using_item = true` through tick 10 (2-tick release packet race).
            let server_ctx = if t <= 10 { &use_ctx } else { &normal_ctx };
            let (applied, next_vel) = step_player_tick(
                &world,
                player_aabb(pos, server_ctx.half_extents),
                pos,
                vel,
                true,
                false,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                false,
                false,
                false,
                client_using,
                server_ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, applied);
            vel = next_vel;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, server_ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit 2-tick MovePlayerPos/RELEASE_USE_ITEM race flagged at tick {t}: {f:?}"
            );
        }

        // 2. Cheat side: sustained unslowed walking while `using_item == true` must flag NoSlow.
        let mut v_cheat = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut cpos = Vec3::new(0.5, 64.0, 0.5);
        let mut cvel = Vec3::ZERO;
        let mut caught_noslow = false;
        for t in 1..=12u64 {
            let (applied, next_vel) = step_player_tick(
                &world,
                player_aabb(cpos, use_ctx.half_extents),
                cpos,
                cvel,
                true,
                false,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                false,
                false,
                false,
                false,
                &use_ctx,
                EntityCtx::moving(cpos.y, false),
            );
            cpos = v_add(cpos, applied);
            cvel = next_vel;
            let cm = ClientMove {
                pos: cpos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_cheat.verify_tick(&world, &cm, &use_ctx, &cfg).contains(CheckKind::NoSlow) {
                caught_noslow = true;
            }
        }
        assert!(caught_noslow, "sustained unslowed walking while using_item must flag NoSlow");
    }

    #[test]
    fn swimming_pitch_and_water_flow_zero_fp_and_underwater_fly_detected() {
        let mut pool = FlatWorld::stone();
        for y in 64..=74 {
            for z in -1..=14 {
                for x in -1..=1 {
                    pool = pool.with(x, y, z, "minecraft:water");
                }
            }
        }
        let cfg = MovementConfig::default();
        let swim_ctx = PlayerContext {
            swimming: true,
            half_extents: Vec3::new(0.3, 0.3, 0.3),
            ..Default::default()
        };

        // 1. Legit side: actively swimming player dives down (x_rot = +65) then swims up
        //    (x_rot = -65) underwater -> 0 Fly/Speed false positives.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let mut pos = Vec3::new(0.5, 70.0, 0.5);
        let mut vel = Vec3::ZERO;
        for t in 1..=24u64 {
            let x_rot = if t <= 12 { 65.0_f32 } else { -65.0_f32 };
            let (applied, next_vel, _, _) = step_player_tick_precomputed(
                &pool,
                player_aabb(pos, swim_ctx.half_extents),
                pos,
                vel,
                false,
                true,
                false,
                false,
                false,
                None,
                0.0,
                x_rot,
                1,
                0,
                true,
                false,
                false,
                false,
                &swim_ctx,
                swim_ctx.step_height,
                EntityCtx::moving(pos.y, false),
                1.0,
                1.0,
            );
            pos = v_add(pos, applied);
            vel = next_vel;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot,
                on_ground: false,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&pool, &cm, &swim_ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit underwater swimming pitch dive/ascent flagged at tick {t} (x_rot={x_rot}): {f:?}"
            );
        }

        // 2. Cheat side: underwater Fly ascending at +0.55 b/t (far above vanilla swim look_y
        //    ceiling of ~0.24 b/t and with no bubble column) -> reliably flags Fly.
        let mut v_cheat = MovementVerifier::new(Vec3::new(0.5, 65.0, 0.5), false);
        let mut caught_fly = false;
        for t in 1..=8u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 65.0 + t as f64 * 0.55, 0.5),
                y_rot: 0.0,
                x_rot: -80.0,
                on_ground: false,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            if v_cheat.verify_tick(&pool, &cm, &swim_ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "underwater Fly (+0.55 b/t) without bubble column must flag Fly");
    }

    #[test]
    fn combined_jump_sprint_axes_edge_one_shot_then_declared_idle_repeat_flags() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let step_ctx = PlayerContext::default();
        let idle_decl = PlayerContext {
            declared_input: Some(DeclaredInput::default()),
            ..Default::default()
        };

        // Legit: sprint-jump onset from idle; the move packet is evaluated against the
        // stale all-false declared input (PlayerInput arriving after the move).
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let (a1, nv1) = step_player_tick(
            &world, player_aabb(v.pos, step_ctx.half_extents), v.pos, Vec3::ZERO, true,
            false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
            &step_ctx, EntityCtx::moving(v.pos.y, false),
        );
        let pos1 = v_add(v.pos, a1);
        let cm1 = ClientMove { pos: pos1, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        let f1 = v.verify_tick(&world, &cm1, &idle_decl, &cfg);
        assert!(f1.is_empty(), "legit combined jump+sprint+axes edge flagged: {f1:?}");
        let lp = v.last_prediction().expect("grid tick must expose last_prediction");
        assert!(v_len(v_sub(lp, a1)) < 1.0e-6, "last_prediction {lp:?} != applied {a1:?}");

        // Declared input catches up next tick and the airborne arc stays clean.
        let catch_decl = PlayerContext {
            declared_input: Some(DeclaredInput { forward: true, sprint: true, jump: true, ..Default::default() }),
            ..Default::default()
        };
        let mut pos = pos1;
        let mut vel = nv1;
        for t in 2..=4u64 {
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, step_ctx.half_extents), pos, vel, false,
                false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
                &step_ctx, EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: t };
            let f = v.verify_tick(&world, &cm, &catch_decl, &cfg);
            assert!(f.is_empty(), "post-catchup airborne tick {t} flagged: {f:?}");
        }

        // Malicious repeat: identical combined onset is granted once, but with declared
        // input never catching up (always idle) the same edge must not stay always-on:
        // subsequent sprint-jump cycles flag Fly.
        let mut v_bad = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let cm1 = ClientMove { pos: pos1, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_bad.verify_tick(&world, &cm1, &idle_decl, &cfg).is_empty(), "first one-shot edge should be granted");
        let findings = simulate_legit_walk(&world, &mut v_bad, &idle_decl, &cfg, 40, 1, true, Some(12), 0.0);
        assert!(
            findings.iter().any(|f| matches!(f.check, CheckKind::Fly | CheckKind::Speed)),
            "repeated declared-idle sprint-jumps must flag Fly/Speed: {findings:?}"
        );
    }

    #[test]
    fn grounded_takeoff_edge_jump_clean_but_midair_double_jump_flags() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // Verifier carried on_ground=false (one-tick lag) while the player stands exactly
        // on the block top and jumps: the exact-contact takeoff edge must verify clean.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), false);
        let (a1, nv1) = step_player_tick(
            &world, player_aabb(v.pos, ctx.half_extents), v.pos, Vec3::ZERO, true,
            false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
            &ctx, EntityCtx::moving(v.pos.y, false),
        );
        let mut pos = v_add(v.pos, a1);
        let mut vel = nv1;
        let cm1 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: 1 };
        let f1 = v.verify_tick(&world, &cm1, &ctx, &cfg);
        assert!(f1.is_empty(), "grounded takeoff edge jump flagged: {f1:?}");
        assert!(v.last_prediction().is_some());
        for t in 2..=5u64 {
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, ctx.half_extents), pos, vel, false,
                false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
                &ctx, EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: t };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "takeoff-edge arc tick {t} flagged: {f:?}");
        }

        // Malicious countercase: mid-air double jump (no exact support at the old box,
        // so no takeoff edge) rising 0.42/tick flags Fly and never Speed (separate buffers).
        let mut v_bad = MovementVerifier::new(Vec3::new(0.5, 66.0, 0.5), false);
        let mut caught_fly = false;
        let mut caught_speed = false;
        for t in 1..=6u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 66.0 + t as f64 * 0.42, 0.5),
                y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t,
            };
            let f = v_bad.verify_tick(&world, &cm, &ctx, &cfg);
            caught_fly |= f.contains(CheckKind::Fly);
            caught_speed |= f.contains(CheckKind::Speed);
        }
        assert!(caught_fly, "mid-air double jump must flag Fly");
        assert!(!caught_speed, "vertical-only cheat must not flag Speed (separate buffers)");
    }

    #[test]
    fn fall_velocity_recovery_recovers_arc_and_landing_without_cascade() {
        let world = FlatWorld::stone();
        // Raised threshold so the single mismatch tick itself is not a finding; without
        // recovery the following ticks would accumulate past any threshold and flag Fly.
        let cfg = MovementConfig { buffer_threshold: 5.0, ..Default::default() };
        let ctx = PlayerContext::default();
        let mut v = MovementVerifier::new(Vec3::new(0.5, 67.0, 0.5), false);
        v.ticks_since_reset = 10; // Ordinary fall, outside post-teleport synchronization.
        v.vel = Vec3::new(0.0, -0.50, 0.0);
        // Client actually falls at -0.55 (one missed gravity tick in the predecessor).
        let mut pos = v.pos;
        let mut true_vel = Vec3::new(0.0, -0.55, 0.0);
        let mut on_ground = false;
        let mut landed = false;
        for t in 1..=25u64 {
            let ectx = EntityCtx::moving(pos.y, false);
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, ctx.half_extents), pos, true_vel, on_ground,
                false, false, false, false, None, 0.0, 0, 0, false, false, false, false,
                &ctx, ectx,
            );
            pos = v_add(pos, a);
            true_vel = nv;
            let (_, df) = collide_dyn(player_aabb(pos, ctx.half_extents), Vec3::new(0.0, -0.05, 0.0), 0.0, false, &world, &[], Some(ectx));
            on_ground = df.on_ground;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: false, sneaking: false, tick: t };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "recovered fall/landing tick {t} flagged: {f:?}");
            if on_ground && t > 2 {
                landed = true;
                break;
            }
        }
        assert!(landed, "fall arc must land within the loop");
        assert!(!v.fall_recovery_used, "exact-support landing must re-arm the fall correction latch");
    }

    #[test]
    fn fall_correction_once_per_episode_and_unbounded_fall_never_adopted() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // First mismatch tick: bounded faster-down adoption (finding still emitted).
        let mut v = MovementVerifier::new(Vec3::new(0.5, 67.0, 0.5), false);
        v.ticks_since_reset = 10; // Ordinary fall, outside post-teleport synchronization.
        v.vel = Vec3::new(0.0, -0.50, 0.0);
        let (a1, nv1) = step_player_tick(
            &world, player_aabb(v.pos, ctx.half_extents), v.pos, Vec3::new(0.0, -0.55, 0.0), false,
            false, false, false, false, None, 0.0, 0, 0, false, false, false, false,
            &ctx, EntityCtx::moving(v.pos.y, false),
        );
        let pos1 = v_add(v.pos, a1);
        let cm1 = ClientMove { pos: pos1, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        let _ = v.verify_tick(&world, &cm1, &ctx, &cfg);
        assert!((v.vel.y - nv1.y).abs() < 1.0e-6, "bounded fall correction must adopt gravity-stepped vel: {} vs {}", v.vel.y, nv1.y);
        assert!(v.fall_recovery_used);

        // Second consecutive mismatch tick (another extra -0.06): latch must block re-adoption.
        let true2 = Vec3::new(0.0, nv1.y - 0.06, 0.0);
        let (a2, nv2) = step_player_tick(
            &world, player_aabb(pos1, ctx.half_extents), pos1, true2, false,
            false, false, false, false, None, 0.0, 0, 0, false, false, false, false,
            &ctx, EntityCtx::moving(pos1.y, false),
        );
        let pos2 = v_add(pos1, a2);
        let cm2 = ClientMove { pos: pos2, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 2 };
        let _ = v.verify_tick(&world, &cm2, &ctx, &cfg);
        let expected_pred = (nv1.y - BASE_GRAVITY) * 0.98;
        assert!((v.vel.y - expected_pred).abs() < 1.0e-6, "second mismatch must carry predicted vel, got {}", v.vel.y);
        assert!((v.vel.y - nv2.y).abs() > 0.03, "second mismatch must not adopt the extra fall speed");

        // Unbounded downward cheat: never adopted, still flags Fly (downward branch).
        let mut v_bad = MovementVerifier::new(Vec3::new(0.5, 80.0, 0.5), false);
        v_bad.ticks_since_reset = 10;
        let cm_bad = ClientMove { pos: Vec3::new(0.5, 79.1, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        let f_bad = v_bad.verify_tick(&world, &cm_bad, &ctx, &cfg);
        assert!(f_bad.contains(CheckKind::Fly), "unbounded fall must flag Fly: {f_bad:?}");
        assert!(v_bad.vel.y > -0.5, "unbounded fall velocity must never be adopted: {}", v_bad.vel.y);
        assert!(!v_bad.fall_recovery_used, "out-of-bound mismatch must not consume or set the latch");
    }

    #[test]
    fn impulse_consumption_only_on_good_match_pad_explosion_and_diagnostics() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();
        let kb = Vec3::new(0.4, 0.4, 0.0);

        // Good match: replacement knockback applied exactly -> consumed, diagnostics set.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v.push_velocity(kb, 1);
        let (a_kb, _) = step_player_tick(
            &world, player_aabb(v.pos, ctx.half_extents), v.pos, kb, true,
            false, false, false, false, None, 0.0, 0, 0, false, false, false, false,
            &ctx, EntityCtx::moving(v.pos.y, false),
        );
        let cm = ClientMove { pos: v_add(v.pos, a_kb), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v.verify_tick(&world, &cm, &ctx, &cfg).is_empty());
        assert_eq!(v.matched_impulse(), Some(kb));
        assert_eq!(v.prediction_collision(), (false, false));

        // Bad match: knockback slot is closest but an extra +0.3 vertical cheat rides on
        // top -> the velocity must NOT be consumed and AntiKB must still fire at deadline.
        let mut v_bad = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_bad.push_velocity(kb, 1);
        let bad_pos = v_add(v_add(v_bad.pos, a_kb), Vec3::new(0.0, 0.3, 0.0));
        let cm_bad = ClientMove { pos: bad_pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        let _ = v_bad.verify_tick(&world, &cm_bad, &ctx, &cfg);
        assert_eq!(v_bad.matched_impulse(), None, "bad match must not report a matched impulse");
        assert!(!v_bad.pending_velocities[0].consumed, "bad match must not consume the pending velocity");
        // Carried velocity must come from the best no-impulse prediction (grounded
        // accel from rest, next x well under the KB slot's ~0.218), not the failed KB sim.
        assert!(v_bad.vel.x < 0.18, "failed impulse match contaminated carried vel: {:?}", v_bad.vel);
        let mut caught_antikb = false;
        for t in 2..=30u64 {
            let cm = ClientMove { pos: bad_pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            if v_bad.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::AntiKb) {
                caught_antikb = true;
            }
        }
        assert!(caught_antikb, "unconsumed knockback after a bad match must still AntiKB at deadline");

        // Pad launch (server replacement velocity, near-vertical) applied cleanly.
        let mut v_pad = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let pad = Vec3::new(0.0, 1.05, 0.0);
        v_pad.push_velocity(pad, 1);
        let (a_pad, nv_pad) = step_player_tick(
            &world, player_aabb(v_pad.pos, ctx.half_extents), v_pad.pos, pad, true,
            false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
            &ctx, EntityCtx::moving(v_pad.pos.y, false),
        );
        let cm_pad = ClientMove { pos: v_add(v_pad.pos, a_pad), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: 1 };
        assert!(v_pad.verify_tick(&world, &cm_pad, &ctx, &cfg).is_empty(), "pad launch flagged");
        assert_eq!(v_pad.matched_impulse(), Some(pad));
        let mut ppos = cm_pad.pos;
        let mut pvel = nv_pad;
        for t in 2..=3u64 {
            let (a, nv) = step_player_tick(
                &world, player_aabb(ppos, ctx.half_extents), ppos, pvel, false,
                false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
                &ctx, EntityCtx::moving(ppos.y, false),
            );
            ppos = v_add(ppos, a);
            pvel = nv;
            let cm = ClientMove { pos: ppos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: t };
            assert!(v_pad.verify_tick(&world, &cm, &ctx, &cfg).is_empty(), "pad arc tick {t} flagged");
        }

        // Explosion (additive impulse) applied cleanly.
        let mut v_ex = MovementVerifier::new(Vec3::new(0.5, 66.0, 0.5), false);
        let ex = Vec3::new(0.25, 0.55, 0.1);
        v_ex.push_explosion_velocity(ex, 1);
        let (a_ex, _) = step_player_tick(
            &world, player_aabb(v_ex.pos, ctx.half_extents), v_ex.pos, ex, false,
            false, false, false, false, None, 0.0, 0, 0, false, false, false, false,
            &ctx, EntityCtx::moving(v_ex.pos.y, false),
        );
        let cm_ex = ClientMove { pos: v_add(v_ex.pos, a_ex), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_ex.verify_tick(&world, &cm_ex, &ctx, &cfg).is_empty(), "explosion impulse flagged");
        assert_eq!(v_ex.matched_impulse(), Some(ex));
    }

    #[test]
    fn combined_edge_alternating_axes_cannot_regrant() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let step_ctx = PlayerContext::default();
        let idle_decl = PlayerContext {
            declared_input: Some(DeclaredInput::default()),
            ..Default::default()
        };

        // Grant the first combined sprint-jump edge (forward axes) with stale declared input.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let (a1, nv1) = step_player_tick(
            &world, player_aabb(v.pos, step_ctx.half_extents), v.pos, Vec3::ZERO, true,
            false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
            &step_ctx, EntityCtx::moving(v.pos.y, false),
        );
        let mut pos = v_add(v.pos, a1);
        let mut vel = nv1;
        let cm1 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v.verify_tick(&world, &cm1, &idle_decl, &cfg).is_empty(), "first combined edge granted");
        assert!(v.pending_combined_edge.is_some());

        // Fly the arc with declared input still idle (never catches up) until landing.
        let mut tick = 1u64;
        while pos.y > 64.001 && tick < 30 {
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, step_ctx.half_extents), pos, vel, false,
                false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
                &step_ctx, EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            tick += 1;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: pos.y <= 64.001, sprinting: false, sneaking: false, tick };
            let _ = v.verify_tick(&world, &cm, &idle_decl, &cfg);
        }
        assert!(pos.y <= 64.001, "arc must land, y={}", pos.y);
        assert!(v.pending_combined_edge.is_some(), "declared never caught up, edge must stay spent");

        // Alternating-axes abuse: a diagonal sprint-jump onset while the first edge is
        // still uncaught must not be re-granted via a different tuple.
        let (a_diag, _) = step_player_tick(
            &world, player_aabb(pos, step_ctx.half_extents), pos, vel, true,
            false, false, false, false, None, 0.0, 1, 1, true, true, false, false,
            &step_ctx, EntityCtx::moving(pos.y, false),
        );
        let cm_diag = ClientMove { pos: v_add(pos, a_diag), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: tick + 1 };
        let f_diag = v.verify_tick(&world, &cm_diag, &idle_decl, &cfg);
        assert!(
            f_diag.contains(CheckKind::Fly) || f_diag.contains(CheckKind::Speed),
            "alternating-axes combined edge must not re-grant: {f_diag:?}"
        );
    }

    #[test]
    fn diagnostics_fast_path_none_reset_clears_and_speed_only_flags_speed() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // Stationary fast path: prediction diagnostics are None.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        for t in 1..=3u64 {
            let cm = ClientMove { pos: v.pos, y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            assert!(v.verify_tick(&world, &cm, &ctx, &cfg).is_empty());
        }
        assert_eq!(v.last_prediction(), None, "fast path must leave last_prediction None");
        assert_eq!(v.matched_impulse(), None);
        assert_eq!(v.prediction_collision(), (false, false));

        // Grid tick exposes a prediction; reset clears it (and the separated buffers).
        let (a, _) = step_player_tick(
            &world, player_aabb(v.pos, ctx.half_extents), v.pos, v.vel, true,
            false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
            &ctx, EntityCtx::moving(v.pos.y, false),
        );
        let cm = ClientMove { pos: v_add(v.pos, a), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: true, sneaking: false, tick: 4 };
        assert!(v.verify_tick(&world, &cm, &ctx, &cfg).is_empty());
        assert!(v.last_prediction().is_some());
        v.reset(v.pos, true);
        assert_eq!(v.last_prediction(), None);
        assert_eq!(v.matched_impulse(), None);
        assert_eq!(v.prediction_collision(), (false, false));
        assert_eq!((v.buffer_h, v.buffer_v), (0.0, 0.0));

        // Horizontal-only cheat flags Speed, never Fly (separate buffers).
        let mut v_sp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut caught_speed = false;
        let mut caught_fly = false;
        for t in 1..=3u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5 + t as f64 * 0.5, 64.0, 0.5),
                y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: true, sneaking: false, tick: t,
            };
            let f = v_sp.verify_tick(&world, &cm, &ctx, &cfg);
            caught_speed |= f.contains(CheckKind::Speed);
            caught_fly |= f.contains(CheckKind::Fly);
        }
        assert!(caught_speed, "horizontal overspeed must flag Speed");
        assert!(!caught_fly, "horizontal-only cheat must not flag Fly (separate buffers)");
    }

    #[test]
    fn use_effects_custom_speed_multiplier_and_can_sprint_zero_fp_and_noslow_speed_detected() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();

        // 1. Legit side: item with `minecraft:use_effects { speed_multiplier: 0.6, can_sprint: true }`
        // walking & sprinting while using must produce zero Speed/NoSlow findings.
        let custom_use_ctx = PlayerContext {
            using_item: true,
            use_item_speed_multiplier: 0.6,
            use_item_can_sprint: true,
            ..Default::default()
        };
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos = v.pos;
        let mut vel = Vec3::ZERO;
        for t in 1..=20u64 {
            let sprint = t > 10;
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos, custom_use_ctx.half_extents),
                pos,
                vel,
                true,
                false,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                sprint,
                false,
                false,
                true,
                &custom_use_ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: sprint,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &custom_use_ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit custom use_effects (0.6x, can_sprint={sprint}) flagged on tick {t}: {f:?}"
            );
        }

        // 2. Cheat side A (NoSlow): moving at full 1.0x speed while item has 0.6x speed_multiplier
        // must flag NoSlow (not be ignored).
        let mut v_noslow = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut pos_c = v_noslow.pos;
        let mut vel_c = Vec3::ZERO;
        let mut caught_noslow = false;
        let normal_ctx = PlayerContext::default();
        for t in 1..=14u64 {
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos_c, normal_ctx.half_extents),
                pos_c,
                vel_c,
                true,
                false,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                false,
                false,
                false,
                false,
                &normal_ctx,
                EntityCtx::moving(pos_c.y, false),
            );
            pos_c = v_add(pos_c, a);
            vel_c = nv;
            let cm = ClientMove {
                pos: pos_c,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_noslow
                .verify_tick(&world, &cm, &custom_use_ctx, &cfg)
                .contains(CheckKind::NoSlow)
            {
                caught_noslow = true;
            }
        }
        assert!(caught_noslow, "full 1.0x walk under 0.6x use_effects must flag NoSlow");

        // 3. Cheat side B (Speed while using item): 0.5 b/t horizontal burst must flag Speed.
        let mut v_sp = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let mut caught_speed = false;
        for t in 1..=6u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 64.0, 0.5 + t as f64 * 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            if v_sp
                .verify_tick(&world, &cm, &custom_use_ctx, &cfg)
                .contains(CheckKind::Speed)
            {
                caught_speed = true;
            }
        }
        assert!(caught_speed, "0.5 b/t speed hack while using item must flag Speed");
    }

    #[test]
    fn underwater_submerged_wall_no_false_autohop_and_underwater_fly_detected() {
        // Water tank from y=60..=70 with a solid stone wall at z=2 (y=60..=66).
        // Swimming against the wall at y=62 has water above (y+0.6 = 62.6 is water),
        // so vanilla must NOT trigger the +0.30 water-ledge auto-hop.
        struct SubmergedWallWorld;
        impl BlockGetter for SubmergedWallWorld {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos.y <= 59 || (pos.z >= 2 && pos.y <= 66) {
                    mc_data::block::state_from_name_and_props("minecraft:stone", &[]).unwrap()
                } else if pos.y <= 70 {
                    mc_data::block::state_from_name_and_props("minecraft:water", &[]).unwrap()
                } else {
                    BlockState::AIR
                }
            }
        }

        let world = SubmergedWallWorld;
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Legit side: swimming horizontally into the submerged wall (z=1.7) without
        // triggering +0.30 auto-hop must produce zero Fly findings.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 62.0, 1.6), false);
        let mut pos = v.pos;
        let mut vel = Vec3::ZERO;
        for t in 1..=12u64 {
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos, ctx.half_extents),
                pos,
                vel,
                false,
                true,
                false,
                false,
                false,
                None,
                0.0,
                1,
                0,
                false,
                false,
                false,
                false,
                &ctx,
                EntityCtx::moving(pos.y, false),
            );
            assert!(
                nv.y < 0.1,
                "submerged wall must not trigger +0.30 water-ledge auto-hop on tick {t}: nv={nv:?}"
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit swimming against submerged wall flagged on tick {t}: {f:?}"
            );
        }

        // 2. Cheat side: ascending at +0.30 b/t underwater against the submerged wall must flag Fly.
        let mut v_fly = MovementVerifier::new(Vec3::new(0.5, 62.0, 1.7), false);
        let mut caught_fly = false;
        for t in 1..=6u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 62.0 + t as f64 * 0.30, 1.7),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_fly.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "illegal +0.30 b/t underwater wall climb must flag Fly");
    }

    #[test]
    fn near_ground_status_only_landing_takeoff_zero_fp_and_midair_jump_fly_detected() {
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // 1. Legit side: player landed with a 0.010b step dropped by MovePlayerStatusOnly
        // (verifier still at y=64.010, on_ground=false, vel.y=-0.0784), then jumps from
        // y=64.000 -> 64.420 and flies the vanilla arc -> zero Fly findings.
        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.010, 0.5), false);
        v.vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        let mut vel = Vec3::ZERO;
        for t in 1..=8u64 {
            let (a, nv) = step_player_tick(
                &world,
                player_aabb(pos, ctx.half_extents),
                pos,
                vel,
                t == 1,
                false,
                false,
                false,
                false,
                None,
                0.0,
                0,
                0,
                false,
                t == 1,
                false,
                false,
                &ctx,
                EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            let cm = ClientMove {
                pos,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v.verify_tick(&world, &cm, &ctx, &cfg);
            assert!(
                f.is_empty(),
                "legit jump after 0.010b MovePlayerStatusOnly landing flagged on tick {t}: {f:?}"
            );
        }

        // 2. Cheat side: mid-air double jump at y=64.25 (0.25b above ground, > 0.016b probe)
        // must still flag Fly.
        let mut v_air = MovementVerifier::new(Vec3::new(0.5, 64.25, 0.5), false);
        v_air.vel = Vec3::new(0.0, -0.0784, 0.0);
        let mut pos_a = Vec3::new(0.5, 64.25, 0.5);
        let mut vel_a = Vec3::new(0.0, 0.42, 0.0);
        let mut caught_fly = false;
        for t in 1..=5u64 {
            pos_a.y += vel_a.y;
            vel_a.y = (vel_a.y - 0.08) * 0.98;
            let cm = ClientMove {
                pos: pos_a,
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_air.verify_tick(&world, &cm, &ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "mid-air jump 0.25b above ground must still flag Fly");
    }
}

#[cfg(test)]
mod vehicle_tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    struct FlatOrIceWorld {
        ice: bool,
    }
    impl BlockGetter for FlatOrIceWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if pos.y <= 63 {
                let name = if self.ice { "minecraft:blue_ice" } else { "minecraft:stone" };
                state_from_name_and_props(name, &[]).unwrap()
            } else {
                BlockState::AIR
            }
        }
    }

    #[test]
    fn boat_fly_and_boat_speed_detected_while_ice_boats_allowed() {
        let cfg = MovementConfig::default();
        let land = FlatOrIceWorld { ice: false };
        let ice = FlatOrIceWorld { ice: true };

        // 1. Ascending boat over land -> BoatFly within 3 ticks.
        let mut mv = MovementVerifier::new(Vec3::new(0.0, 64.0, 0.0), true);
        let mut fly_flagged = false;
        for t in 1..=5u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new(0.0, 64.0 + (t - 1) as f64 * 0.5, 0.0),
                pos: Vec3::new(0.0, 64.0 + t as f64 * 0.5, 0.0),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            if mv.verify_vehicle(&land, &inp, &cfg).contains(CheckKind::BoatFly) {
                fly_flagged = true;
            }
        }
        assert!(fly_flagged, "ascending boat over land must flag BoatFly");

        // 2. Boat speed dash (0.90 blocks/tick on land = 54 blocks in 3 s) -> BoatFly/BoatSpeed.
        let mut mv = MovementVerifier::new(Vec3::new(0.0, 64.0, 0.0), true);
        let mut speed_flagged = false;
        for t in 1..=5u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new((t - 1) as f64 * 0.90, 64.0, 0.0),
                pos: Vec3::new(t as f64 * 0.90, 64.0, 0.0),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875),
                on_ground: true,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            if mv.verify_vehicle(&land, &inp, &cfg).contains(CheckKind::BoatFly) {
                speed_flagged = true;
            }
        }
        assert!(speed_flagged, "boat dashing 0.90 b/t on land must flag BoatSpeed");

        // 3. Legit blue-ice boat moving 2.5 b/t -> clean!
        let mut mv = MovementVerifier::new(Vec3::new(0.0, 64.0, 0.0), true);
        for t in 1..=5u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new((t - 1) as f64 * 2.5, 64.0, 0.0),
                pos: Vec3::new(t as f64 * 2.5, 64.0, 0.0),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875),
                on_ground: true,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            assert!(
                mv.verify_vehicle(&ice, &inp, &cfg).is_empty(),
                "legit blue-ice boat must not false-flag"
            );
        }
    }

    #[test]
    fn boat_on_water_and_strider_on_lava_allowed_while_boat_on_lava_flags() {
        struct FluidSea {
            fluid: &'static str,
        }
        impl BlockGetter for FluidSea {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos.y <= 60 {
                    state_from_name_and_props("minecraft:stone", &[]).unwrap()
                } else if pos.y <= 64 {
                    state_from_name_and_props(self.fluid, &[]).unwrap()
                } else {
                    BlockState::AIR
                }
            }
        }

        let cfg = MovementConfig::default();
        let water_sea = FluidSea { fluid: "minecraft:water" };
        let lava_sea = FluidSea { fluid: "minecraft:lava" };

        // 1. Legit boat floating on water -> zero false positives.
        let mut mv_water = MovementVerifier::new(Vec3::new(0.0, 64.5, 0.0), false);
        for t in 1..=10u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new((t - 1) as f64 * 0.4, 64.5, 0.0),
                pos: Vec3::new(t as f64 * 0.4, 64.5, 0.0),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            let f = mv_water.verify_vehicle(&water_sea, &inp, &cfg);
            assert!(f.is_empty(), "legit boat on water flagged on tick {t}: {f:?}");
        }

        // 2. Legit strider riding across lava -> zero false positives.
        let mut mv_strider = MovementVerifier::new(Vec3::new(0.0, 64.5, 0.0), false);
        for t in 1..=10u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new((t - 1) as f64 * 0.3, 64.5, 0.0),
                pos: Vec3::new(t as f64 * 0.3, 64.5, 0.0),
                half_extents: Vec3::new(0.45, 0.85, 0.45),
                on_ground: false,
                vehicle_floats: true,
                is_boat: false,
                can_fly: false,
                tick: t,
            };
            let f = mv_strider.verify_vehicle(&lava_sea, &inp, &cfg);
            assert!(f.is_empty(), "legit strider on lava flagged on tick {t}: {f:?}");
        }

        // 3. Cheat trace: boat hovering flat over lava -> flags BoatFly.
        let mut mv_boat_lava = MovementVerifier::new(Vec3::new(0.0, 64.5, 0.0), false);
        let mut flagged = false;
        for t in 1..=10u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new((t - 1) as f64 * 0.4, 64.5, 0.0),
                pos: Vec3::new(t as f64 * 0.4, 64.5, 0.0),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            if mv_boat_lava.verify_vehicle(&lava_sea, &inp, &cfg).contains(CheckKind::BoatFly) {
                flagged = true;
            }
        }
        assert!(flagged, "boat hovering on lava must flag BoatFly");
    }
}

#[cfg(test)]
mod bedrock_tests {
    use super::*;
    use crate::config::ClientVersionProfile;
    use mc_data::block::state_from_name_and_props;

    struct CustomWorld {
        floor: BlockState,
        extra: Vec<(BlockPos, BlockState)>,
    }

    impl CustomWorld {
        fn stone() -> Self {
            Self {
                floor: state_from_name_and_props("minecraft:stone", &[]).unwrap(),
                extra: Vec::new(),
            }
        }
        fn with(mut self, x: i32, y: i32, z: i32, name: &str, props: &[(&str, &str)]) -> Self {
            let st = state_from_name_and_props(name, props).unwrap();
            self.extra.push((BlockPos::new(x, y, z), st));
            self
        }
    }

    impl BlockGetter for CustomWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if let Some((_, s)) = self.extra.iter().find(|(p, _)| *p == pos) {
                return *s;
            }
            if pos.y <= 63 {
                self.floor
            } else {
                BlockState::AIR
            }
        }
    }

    fn bedrock_move_cfg() -> MovementConfig {
        ClientVersionProfile::from_client(777, 777, true)
            .effective_movement_config(&MovementConfig::default())
    }

    #[test]
    fn bedrock_legit_soak_step_poses_bubbles_honey_bamboo_elytra_wind_riptide_boats_transitions() {
        let cfg = bedrock_move_cfg();

        // 1. Step 0.5625 (bed = 9/16 = 0.5625 tall) & 0.5 slab climb -> 0 FPs.
        let step_world = CustomWorld::stone()
            .with(0, 64, 2, "minecraft:stone_slab", &[("type", "bottom")])
            .with(0, 64, 3, "minecraft:red_bed", &[]);
        let mut v_step = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let ctx = PlayerContext::default();
        let step_path = [
            (0.5, 64.0, 1.0, true),
            (0.5, 64.0, 1.5, true),
            (0.5, 64.5, 2.2, true),
            (0.5, 64.5625, 3.2, true),
            (0.5, 64.5625, 3.6, true),
        ];
        for (i, &(x, y, z, g)) in step_path.iter().enumerate() {
            let cm = ClientMove {
                pos: Vec3::new(x, y, z),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: g,
                sprinting: false,
                sneaking: false,
                tick: (i + 1) as u64,
            };
            let f = v_step.verify_tick(&step_world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock 0.5625 step flagged at step {i}: {f:?}");
        }

        // 2. Crouch under 1.5-block gap (top stone slab at y=65 occupies [65.5, 66.0]) + 3-tick pose grace -> 0 Phase/Fly.
        let gap_world = CustomWorld::stone()
            .with(0, 65, 1, "minecraft:stone_slab", &[("type", "top")])
            .with(0, 65, 2, "minecraft:stone_slab", &[("type", "top")]);
        let mut v_pose = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        // Tick 1 standing, then tick 2 crouches (even if server ctx.half_extents lags by 1 tick!).
        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.6), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_pose.verify_tick(&gap_world, &cm1, &ctx, &cfg).is_empty());
        let crouch_ctx = PlayerContext { half_extents: crate::config::BedrockPose::Sneaking.half_extents(), ..Default::default() };
        for t in 2..=8u64 {
            let cur_ctx = if t == 2 { &ctx } else { &crouch_ctx };
            // Simulate a 1-tick eye-height conversion jitter (+0.35 on tick 2) settling cleanly.
            let y = if t == 2 { 64.0 } else { 64.0 };
            let cm = ClientMove {
                pos: Vec3::new(0.5, y, 0.6 + (t - 1) as f64 * 0.25),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: true,
                tick: t,
            };
            let f = v_pose.verify_tick(&gap_world, &cm, cur_ctx, &cfg);
            assert!(f.is_empty(), "Bedrock crouch under 1.5-block gap flagged at tick {t}: {f:?}");
        }

        // 3. Upward bubble column (+0.80 b/t + 3-tick exit launch deceleration) & downward bubble column (-0.60 b/t).
        let mut up_bubble = CustomWorld::stone();
        for y in 64..=71 {
            up_bubble = up_bubble.with(0, y, 0, "minecraft:bubble_column", &[("drag", "false")]);
        }
        let mut v_bub_up = MovementVerifier::new(Vec3::new(0.5, 64.2, 0.5), false);
        let mut y = 64.2;
        for t in 1..=10u64 {
            y += 0.80;
            let cm = ClientMove { pos: Vec3::new(0.5, y, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_bub_up.verify_tick(&up_bubble, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock upward bubble column flagged at tick {t} (y={y:.2}): {f:?}");
        }
        // Exit top of column into air and decelerate naturally under gravity for 6 ticks.
        let mut vy = (0.80 - BASE_GRAVITY) * 0.98;
        for t in 11..=16u64 {
            y += vy;
            let cm = ClientMove { pos: Vec3::new(0.5, y, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_bub_up.verify_tick(&up_bubble, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock bubble-column air exit flagged at tick {t} (vy={vy:.3}): {f:?}");
            vy = (vy - BASE_GRAVITY) * 0.98;
        }

        let mut down_bubble = CustomWorld::stone();
        for y in 64..=74 {
            down_bubble = down_bubble.with(0, y, 0, "minecraft:bubble_column", &[("drag", "true")]);
        }
        let mut v_bub_dn = MovementVerifier::new(Vec3::new(0.5, 74.0, 0.5), false);
        let mut yd = 74.0;
        for t in 1..=12u64 {
            yd -= 0.60;
            let cm = ClientMove { pos: Vec3::new(0.5, yd, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_bub_dn.verify_tick(&down_bubble, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock downward bubble column flagged at tick {t}: {f:?}");
        }

        // 4. Soul sand jump delta tolerance.
        let soul_world = CustomWorld::stone()
            .with(0, 63, 0, "minecraft:soul_sand", &[])
            .with(0, 63, 1, "minecraft:stone", &[]);
        let mut v_soul = MovementVerifier::new(Vec3::new(0.5, 63.875, 0.5), true);
        let cm_s1 = ClientMove { pos: Vec3::new(0.5, 63.875, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_soul.verify_tick(&soul_world, &cm_s1, &ctx, &cfg).is_empty());
        // Jump from soul sand (0.875) with Bedrock delta (+0.52).
        let cm_s2 = ClientMove { pos: Vec3::new(0.5, 64.395, 0.8), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 2 };
        let f_soul = v_soul.verify_tick(&soul_world, &cm_s2, &ctx, &cfg);
        assert!(f_soul.is_empty(), "Bedrock soul sand jump delta flagged: {f_soul:?}");

        // 5. Honey block side-cling slow-fall (-0.05 b/t for 25 ticks) -> 0 FPs.
        let mut honey_world = CustomWorld::stone();
        for y in 64..=74 {
            honey_world = honey_world.with(1, y, 0, "minecraft:honey_block", &[]);
        }
        let mut v_honey = MovementVerifier::new(Vec3::new(0.76, 73.0, 0.5), false);
        for t in 1..=25u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.76, 73.0 - t as f64 * 0.05, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v_honey.verify_tick(&honey_world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock honey side-cling slow-fall flagged at tick {t}: {f:?}");
        }

        // 6. Bamboo, pointed dripstone & sulfur spike XZ sub-block offset exemption
        // in Phase check (Bedrock only) -> 0 FPs.
        let offset_world = CustomWorld::stone()
            .with(0, 64, 1, "minecraft:bamboo", &[])
            .with(0, 65, 1, "minecraft:bamboo", &[])
            .with(0, 64, 2, "minecraft:sulfur_spike", &[])
            .with(0, 65, 2, "minecraft:sulfur_spike", &[])
            .with(0, 64, 3, "minecraft:pointed_dripstone", &[])
            .with(0, 65, 3, "minecraft:pointed_dripstone", &[]);
        let mut v_off = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        for t in 1..=14u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 64.0, 0.5 + t as f64 * 0.25),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: true,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            let f = v_off.verify_tick(&offset_world, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock bamboo/dripstone offset false-flagged at tick {t}: {f:?}");
        }

        // 7. Elytra jump-cancel & canceled-firework rollback (6-tick grace) -> 0 FPs.
        let stone = CustomWorld::stone();
        let glide_ctx = PlayerContext { fall_flying: true, half_extents: crate::config::BedrockPose::Gliding.half_extents(), ..Default::default() };
        let mut v_el = MovementVerifier::new(Vec3::new(0.5, 90.0, 0.5), false);
        let ex = 0.5;
        let mut ey = 90.0;
        let mut ez = 0.5;
        for t in 1..=3u64 {
            ez += 1.2;
            ey -= 0.05;
            let cm = ClientMove { pos: Vec3::new(ex, ey, ez), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            assert!(v_el.verify_tick(&stone, &cm, &glide_ctx, &cfg).is_empty());
        }
        // Jump-cancel Elytra on tick 4: carries residual glide momentum for 6 ticks, then falls smoothly.
        v_el.record_firework_cancel(6);
        let mut g_vy = 0.20;
        let mut g_vz = 1.15;
        for t in 4..=9u64 {
            ez += g_vz;
            ey += g_vy;
            let cm = ClientMove { pos: Vec3::new(ex, ey, ez), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_el.verify_tick(&stone, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock Elytra jump-cancel grace flagged at tick {t}: {f:?}");
            g_vz *= 0.91;
            g_vy = (g_vy - BASE_GRAVITY) * 0.98;
        }

        // 8. Wind Charge impulse envelope linked to server explosion velocity -> 0 FPs.
        let mut v_wc = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_wc.record_wind_charge_impulse(Vec3::new(0.0, 0.95, 0.8), 1);
        let mut wy = 64.0;
        let mut wz = 0.5;
        let mut wvy = 1.25; // self-boost wind charge jump
        let mut wvz = 0.95;
        for t in 1..=10u64 {
            wy += wvy;
            wz += wvz;
            let cm = ClientMove { pos: Vec3::new(0.5, wy, wz), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_wc.verify_tick(&stone, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock Wind Charge impulse flagged at tick {t}: {f:?}");
            wvy = (wvy - BASE_GRAVITY) * 0.98;
            wvz *= 0.91;
        }

        // 9. Riptide trident spin-attack 20-tick burst -> 0 FPs.
        let mut v_rip = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), false);
        v_rip.record_riptide_launch();
        let mut ry = 64.0;
        let mut rz = 0.5;
        let mut rvy = 1.1;
        let mut rvz = 2.0;
        for t in 1..=20u64 {
            ry += rvy;
            rz += rvz;
            let cm = ClientMove { pos: Vec3::new(0.5, ry, rz), y_rot: 0.0, x_rot: -25.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_rip.verify_tick(&stone, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock Riptide 20-tick burst flagged at tick {t}: {f:?}");
            rvy = (rvy - BASE_GRAVITY) * 0.98;
            rvz *= 0.95;
        }

        // 10. Bedrock Boat 1.400 x 0.455 (half-extents 0.700, 0.2275, 0.700):
        // Water surface buoyancy (+0.15 above water top) & dock shoreline overhang at x = 1.695
        // (supported by Bedrock's 0.700 half-width where Java's 0.6875 would miss!).
        let mut boat_world = CustomWorld { floor: BlockState::AIR, extra: Vec::new() };
        for z in 0..10 {
            boat_world = boat_world
                .with(0, 63, z, "minecraft:water", &[])
                .with(1, 63, z, "minecraft:water", &[])
                .with(0, 64, z, "minecraft:stone", &[]); // dock at x in [0, 1], y in [64, 65]
        }
        let mut v_boat = MovementVerifier::new(Vec3::new(1.695, 65.0, 0.5), true);
        for t in 1..=12u64 {
            // Boat edge touches dock x=1.0 because 1.695 - 0.700 = 0.995 < 1.0!
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new(1.695, 65.0, 0.5 + (t - 1) as f64 * 0.6),
                pos: Vec3::new(1.695, 65.0, 0.5 + t as f64 * 0.6),
                half_extents: Vec3::new(0.6875, 0.28125, 0.6875), // Java default passed by server
                on_ground: true,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            let f = v_boat.verify_vehicle(&boat_world, &inp, &cfg);
            assert!(f.is_empty(), "Bedrock 1.400x0.455 boat shoreline support flagged at tick {t}: {f:?}");
        }
        // Boat floating on water slightly higher (+0.15 buoyancy) at 0.85 b/t -> 0 FPs.
        let mut v_water_boat = MovementVerifier::new(Vec3::new(0.5, 64.15, 0.5), false);
        let mut ocean = CustomWorld { floor: BlockState::AIR, extra: Vec::new() };
        for z in 0..16 {
            ocean = ocean.with(0, 63, z, "minecraft:water", &[]);
        }
        for t in 1..=12u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new(0.5, 64.15, 0.5 + (t - 1) as f64 * 0.85),
                pos: Vec3::new(0.5, 64.15, 0.5 + t as f64 * 0.85),
                half_extents: Vec3::new(0.700, 0.2275, 0.700),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            let f = v_water_boat.verify_vehicle(&ocean, &inp, &cfg);
            assert!(f.is_empty(), "Bedrock floating boat flagged at tick {t}: {f:?}");
        }

        // 11. Scoped 5-tick transition abstention on dimension change, gamemode change, and mount/dismount.
        let mut v_tr = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_tr.notify_dimension_change(Vec3::new(10.5, 70.0, 10.5), false);
        for t in 1..=5u64 {
            // Brief desync while loading new dimension does not flag during 5-tick abstention.
            let cm = ClientMove { pos: Vec3::new(10.5, 70.0 + t as f64 * 0.3, 10.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_tr.verify_tick(&stone, &cm, &ctx, &cfg);
            assert!(f.is_empty(), "Bedrock dimension-change abstention flagged at tick {t}: {f:?}");
        }

        // 12. BDS 0.5-block rewind slack absorbs a single-tick 0.35-block vertical correction cleanly.
        let mut v_bds = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let cm_b1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_bds.verify_tick(&stone, &cm_b1, &ctx, &cfg).is_empty());
        let cm_b2 = ClientMove { pos: Vec3::new(0.5, 64.35, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 2 };
        assert!(v_bds.verify_tick(&stone, &cm_b2, &ctx, &cfg).is_empty(), "single-tick 0.35b BDS rewind slack must not flag");
        let cm_b3 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 3 };
        assert!(v_bds.verify_tick(&stone, &cm_b3, &ctx, &cfg).is_empty());

        // 13. Swimming pose transition (standing 1.62/1.8 -> swimming 0.40/0.6 under 1-block gap) -> 0 Phase/Fly.
        let swim_world = CustomWorld::stone()
            .with(0, 64, 0, "minecraft:water", &[])
            .with(0, 64, 1, "minecraft:water", &[])
            .with(0, 65, 1, "minecraft:stone", &[])
            .with(0, 64, 2, "minecraft:water", &[])
            .with(0, 65, 2, "minecraft:stone", &[]);
        let mut v_swim = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), false);
        let swim_ctx = PlayerContext { half_extents: crate::config::BedrockPose::Swimming.half_extents(), ..Default::default() };
        let cm_sw1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v_swim.verify_tick(&swim_world, &cm_sw1, &ctx, &cfg).is_empty());
        for t in 2..=6u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 64.0, 0.5 + (t - 1) as f64 * 0.35),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: true,
                sneaking: false,
                tick: t,
            };
            let f = v_swim.verify_tick(&swim_world, &cm, &swim_ctx, &cfg);
            assert!(f.is_empty(), "Bedrock swim-under-1-block-gap transition flagged at tick {t}: {f:?}");
        }
    }

    #[test]
    fn bedrock_cheats_fly_phase_impossible_vertical_elytra_and_boatfly_reliably_flagged() {
        let cfg = bedrock_move_cfg();
        let stone = CustomWorld::stone();
        let ctx = PlayerContext::default();

        // 1. Sustained Bedrock Fly (+0.4 b/t upward in mid-air) -> reliably flagged.
        let mut v_fly = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let mut caught_fly = false;
        for t in 1..=8u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 70.0 + t as f64 * 0.4, 0.5),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_fly.verify_tick(&stone, &cm, &ctx, &cfg).contains(CheckKind::Fly) {
                caught_fly = true;
            }
        }
        assert!(caught_fly, "Bedrock sustained Fly (+0.4 b/t) must be detected");

        // 2. Impossible vertical speed (+2.2 b/t in open air with no impulse/riptide) -> flagged.
        let mut v_vert = MovementVerifier::new(Vec3::new(0.5, 70.0, 0.5), false);
        let cm_vert = ClientMove {
            pos: Vec3::new(0.5, 72.2, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            on_ground: false,
            sprinting: false,
            sneaking: false,
            tick: 1,
        };
        assert!(
            v_vert.verify_tick(&stone, &cm_vert, &ctx, &cfg).contains(CheckKind::Fly),
            "Bedrock impossible vertical speed (+2.2 b/t) must flag Fly"
        );

        // 3. Phase through solid stone wall (even with bamboo adjacent!) -> reliably flagged.
        let wall = CustomWorld::stone()
            .with(0, 64, 1, "minecraft:stone", &[])
            .with(0, 65, 1, "minecraft:stone", &[])
            .with(0, 64, 0, "minecraft:bamboo", &[]);
        let mut v_ph = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        v_ph.verify_tick(&wall, &cm1, &ctx, &cfg);
        let cm2 = ClientMove { pos: Vec3::new(0.5, 64.0, 1.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 2 };
        assert!(
            v_ph.verify_tick(&wall, &cm2, &ctx, &cfg).contains(CheckKind::Phase),
            "Bedrock Phase through solid stone wall next to bamboo must still flag Phase"
        );

        // 4. Bedrock BoatFly (ascending boat in mid-air) -> reliably flagged.
        let mut v_bf = MovementVerifier::new(Vec3::new(0.5, 75.0, 0.5), false);
        let mut caught_boatfly = false;
        for t in 1..=6u64 {
            let inp = VehicleMoveInput {
                prev_pos: Vec3::new(0.5, 75.0 + (t - 1) as f64 * 0.4, 0.5),
                pos: Vec3::new(0.5, 75.0 + t as f64 * 0.4, 0.5),
                half_extents: Vec3::new(0.700, 0.2275, 0.700),
                on_ground: false,
                vehicle_floats: true,
                is_boat: true,
                can_fly: false,
                tick: t,
            };
            if v_bf.verify_vehicle(&stone, &inp, &cfg).contains(CheckKind::BoatFly) {
                caught_boatfly = true;
            }
        }
        assert!(caught_boatfly, "Bedrock mid-air BoatFly must be detected");

        // 5. Sustained Bedrock Elytra exploit (past 6-tick deploy grace) -> reliably flagged.
        let elytra_ctx = PlayerContext { fall_flying: true, ..Default::default() };
        let mut v_el = MovementVerifier::new(Vec3::new(0.5, 90.0, 0.5), false);
        let mut caught_elytra = false;
        for t in 1..=12u64 {
            let cm = ClientMove {
                pos: Vec3::new(0.5, 90.0 + t as f64 * 0.5, 0.5 + t as f64 * 2.4),
                y_rot: 0.0,
                x_rot: 0.0,
                on_ground: false,
                sprinting: false,
                sneaking: false,
                tick: t,
            };
            if v_el.verify_tick(&stone, &cm, &elytra_ctx, &cfg).contains(CheckKind::Elytra) {
                caught_elytra = true;
            }
        }
        assert!(caught_elytra, "Bedrock sustained Elytra fly exploit must be detected");
    }

    #[test]
    fn spider_requires_consecutive_wall_ticks_and_ignores_single_jump() {
        let wall = super::tests::FlatWorld::stone()
            .with(0, 64, 1, "minecraft:stone")
            .with(0, 65, 1, "minecraft:stone")
            .with(0, 66, 1, "minecraft:stone")
            .with(0, 67, 1, "minecraft:stone");
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        // Single unsupported 0.4200 wall-adjacent jump must not emit Spider or Fly,
        // and a subsequent non-upward tick resets the streak.
        let mut v_jump = MovementVerifier::new(Vec3::new(0.5, 64.5, 0.65), false);
        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.92, 0.65), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        let f1 = v_jump.verify_tick(&wall, &cm1, &ctx, &cfg);
        assert!(!f1.contains(CheckKind::Spider) && !f1.contains(CheckKind::Fly), "single wall jump flagged: {f1:?}");
        assert_eq!(v_jump.spider_ticks, 1);
        let cm2 = ClientMove { pos: Vec3::new(0.5, 64.92, 0.65), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 2 };
        let _ = v_jump.verify_tick(&wall, &cm2, &ctx, &cfg);
        assert_eq!(v_jump.spider_ticks, 0);

        // Consecutive unsupported wall-adjacent climb ticks emit Spider starting on tick 3
        // and populate compact diagnostics on emission only.
        let mut v_sp = MovementVerifier::new(Vec3::new(0.5, 64.5, 0.65), false);
        for t in 1..=2u64 {
            let cm = ClientMove { pos: Vec3::new(0.5, 64.5 + t as f64 * 0.25, 0.65), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: t };
            let f = v_sp.verify_tick(&wall, &cm, &ctx, &cfg);
            assert!(!f.contains(CheckKind::Spider), "Spider fired too early on tick {t}: {f:?}");
            assert!(v_sp.last_diag().is_none());
        }
        let cm3 = ClientMove { pos: Vec3::new(0.5, 65.25, 0.65), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 3 };
        let f3 = v_sp.verify_tick(&wall, &cm3, &ctx, &cfg);
        assert!(f3.contains(CheckKind::Spider), "sustained wall climb must emit Spider on tick 3: {f3:?}");
        let diag = v_sp.last_diag().expect("Spider must capture diagnostic snapshot");
        assert_eq!(diag.block_below, "minecraft:air");
        assert!(!diag.self_g && !diag.cli_g);
        assert_eq!(diag.extra_boxes, 0);
    }

    #[test]
    fn water_autohop_carries_non_hop_velocity_and_respects_extra_boxes() {
        struct WaterLedgeWorld;
        impl BlockGetter for WaterLedgeWorld {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                if pos.y <= 62 || (pos.z >= 2 && pos.y <= 63) {
                    state_from_name_and_props("minecraft:stone", &[]).unwrap()
                } else if pos.z < 2 && pos.y == 63 {
                    state_from_name_and_props("minecraft:water", &[]).unwrap()
                } else {
                    BlockState::AIR
                }
            }
        }

        let world = WaterLedgeWorld;
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();
        let start = Vec3::new(0.5, 63.45, 1.69);
        let start_box = player_aabb(start, ctx.half_extents);

        // Auto-hop against clear water ledge emits +0.3000 primary and negative alternate velocity.
        let (_, nv_hop, alt_hop, flags) = step_player_tick_precomputed(
            &world, start_box, start, Vec3::ZERO, false, true, false, false, false, None,
            0.0, 0.0, 1, 0, false, false, false, false, &ctx, ctx.step_height,
            EntityCtx::moving(start.y, false), 1.0, 1.0,
        );
        assert!(flags.0, "expected horizontal collision against ledge");
        assert!((nv_hop.y - 0.3).abs() < 1e-3, "expected auto-hop velocity, got {nv_hop:?}");
        assert!(alt_hop.is_some_and(|y| y < 0.0), "expected negative non-hop alt vel, got {alt_hop:?}");

        // Blocking entity box above the ledge cancels auto-hop via extra_boxes propagation.
        let blocked_ctx = PlayerContext {
            extra_boxes: vec![Aabb::new(0.0, 64.0, 2.0, 1.0, 65.0, 3.0)],
            ..Default::default()
        };
        let (_, nv_blocked, alt_blocked, _) = step_player_tick_precomputed(
            &world, start_box, start, Vec3::ZERO, false, true, false, false, false, None,
            0.0, 0.0, 1, 0, false, false, false, false, &blocked_ctx, blocked_ctx.step_height,
            EntityCtx::moving(start.y, false), 1.0, 1.0,
        );
        assert!(nv_blocked.y < 0.0 && alt_blocked.is_none(), "extra_boxes must block auto-hop: nv={nv_blocked:?} alt={alt_blocked:?}");

        // Verifier accepts non-hop downward drift (-0.0233) after an auto-hop prediction without flagging Fly.
        let mut v = MovementVerifier::new(start, false);
        let cm1 = ClientMove { pos: Vec3::new(0.5, 63.45, 1.70), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(!v.verify_tick(&world, &cm1, &ctx, &cfg).contains(CheckKind::Fly));
        let cm2 = ClientMove { pos: Vec3::new(0.5, 63.45 - 0.0233, 1.70), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 2 };
        let f2 = v.verify_tick(&world, &cm2, &ctx, &cfg);
        assert!(!f2.contains(CheckKind::Fly), "non-hop drift -0.0233 flagged Fly: {f2:?}");
        let cm3 = ClientMove { pos: Vec3::new(0.5, 63.45 - 0.0466, 1.70), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 3 };
        let f3 = v.verify_tick(&world, &cm3, &ctx, &cfg);
        assert!(!f3.contains(CheckKind::Fly), "follow-up drift flagged Fly: {f3:?}");
    }

    #[test]
    fn phase_check_skipped_while_in_vehicle() {
        let wall = super::tests::FlatWorld::stone()
            .with(0, 64, 1, "minecraft:stone")
            .with(0, 65, 1, "minecraft:stone");
        let cfg = MovementConfig::default();
        let veh_ctx = PlayerContext { in_vehicle: true, vehicle_floats: true, ..Default::default() };
        let foot_ctx = PlayerContext::default();

        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        let cm2 = ClientMove { pos: Vec3::new(0.5, 64.0, 1.5), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 2 };

        let mut v_veh = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_veh.verify_tick(&wall, &cm1, &veh_ctx, &cfg);
        assert!(!v_veh.verify_tick(&wall, &cm2, &veh_ctx, &cfg).contains(CheckKind::Phase));

        let mut v_foot = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        v_foot.verify_tick(&wall, &cm1, &foot_ctx, &cfg);
        assert!(v_foot.verify_tick(&wall, &cm2, &foot_ctx, &cfg).contains(CheckKind::Phase));
    }

    #[test]
    fn antikb_suppressed_when_cobweb_recorded_on_push() {
        let web_world = super::tests::FlatWorld::stone().with(0, 64, 0, "minecraft:cobweb");
        let dry_world = super::tests::FlatWorld::stone();
        let cfg = MovementConfig::default();
        let ctx = PlayerContext::default();

        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        // Move slightly inside cobweb so the verifier skips the stationary fast path and records was_in_stuck_block = true.
        let cm1 = ClientMove { pos: Vec3::new(0.5, 64.0, 0.52), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: 1 };
        let _ = v.verify_tick(&web_world, &cm1, &ctx, &cfg);
        v.push_velocity(Vec3::new(0.0, 0.3, 0.8), 1);

        // Leave cobweb before expiration; AntiKb must stay suppressed because push happened in cobweb.
        for t in 2..=30u64 {
            let cm = ClientMove { pos: Vec3::new(0.5, 64.0, 0.52), y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: false, sneaking: false, tick: t };
            let f = v.verify_tick(&dry_world, &cm, &ctx, &cfg);
            assert!(!f.contains(CheckKind::AntiKb), "cobweb KB falsely flagged AntiKb on tick {t}: {f:?}");
        }
    }

    #[test]
    fn combined_edge_early_space_release_clears_and_allows_subsequent_jump() {
        use super::tests::FlatWorld;
        use crate::v_add;
        let world = FlatWorld::stone();
        let cfg = MovementConfig::default();
        let step_ctx = PlayerContext::default();
        let idle_decl = PlayerContext {
            declared_input: Some(DeclaredInput::default()),
            ..Default::default()
        };
        let released_space_decl = PlayerContext {
            declared_input: Some(DeclaredInput {
                forward: true,
                sprint: true,
                jump: false,
                ..Default::default()
            }),
            ..Default::default()
        };

        let mut v = MovementVerifier::new(Vec3::new(0.5, 64.0, 0.5), true);
        let (a1, nv1) = step_player_tick(
            &world, player_aabb(v.pos, step_ctx.half_extents), v.pos, Vec3::ZERO, true,
            false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
            &step_ctx, EntityCtx::moving(v.pos.y, false),
        );
        let mut pos = v_add(v.pos, a1);
        let mut vel = nv1;
        let cm1 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: 1 };
        assert!(v.verify_tick(&world, &cm1, &idle_decl, &cfg).is_empty());
        assert!(v.pending_combined_edge.is_some());

        // Player releases Space before the next `PlayerInput` arrives: the changed
        // (mismatched) `declared_input` must clear `pending_combined_edge`.
        let (a2, nv2) = step_player_tick(
            &world, player_aabb(pos, step_ctx.half_extents), pos, vel, false,
            false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
            &step_ctx, EntityCtx::moving(pos.y, false),
        );
        pos = v_add(pos, a2);
        vel = nv2;
        let cm2 = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: true, sneaking: false, tick: 2 };
        let f2 = v.verify_tick(&world, &cm2, &released_space_decl, &cfg);
        assert!(f2.is_empty(), "early space release flagged: {f2:?}");
        assert!(v.pending_combined_edge.is_none(), "changed declared_input must clear pending_combined_edge");

        // Land and perform another sprint-jump onset with stale `idle_decl`: must succeed.
        let mut tick = 2u64;
        while pos.y > 64.001 && tick < 30 {
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, step_ctx.half_extents), pos, vel, false,
                false, false, false, false, None, 0.0, 1, 0, true, false, false, false,
                &step_ctx, EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            tick += 1;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: pos.y <= 64.001, sprinting: true, sneaking: false, tick };
            let _ = v.verify_tick(&world, &cm, &released_space_decl, &cfg);
        }
        assert!(pos.y <= 64.001, "arc must land, y={}", pos.y);
        let (a_next, _) = step_player_tick(
            &world, player_aabb(pos, step_ctx.half_extents), pos, vel, true,
            false, false, false, false, None, 0.0, 1, 0, true, true, false, false,
            &step_ctx, EntityCtx::moving(pos.y, false),
        );
        let cm_next = ClientMove { pos: v_add(pos, a_next), y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick: tick + 1 };
        let f_next = v.verify_tick(&world, &cm_next, &idle_decl, &cfg);
        assert!(
            !f_next.contains(CheckKind::Fly) && !f_next.contains(CheckKind::Spider) && !f_next.contains(CheckKind::Speed),
            "subsequent sprint-jump after early space release must not FP: {f_next:?}"
        );
    }

    #[test]
    fn vanilla_walk_stop_walk_and_consecutive_jumps_zero_fp_at_alert_vl_5() {
        use super::tests::FlatWorld;
        use crate::v_add;
        let world = FlatWorld::stone();
        let cfg = crate::config::AnticheatConfig::default();
        assert_eq!(cfg.settings(CheckKind::Fly).alert_vl, 5.0);
        let mut engine = crate::engine::AnticheatEngine::new(cfg);
        let pid = crate::PlayerId(42);
        let mut pos = Vec3::new(0.5, 64.0, 0.5);
        let mut vel = Vec3::ZERO;
        let mut on_ground = true;
        let mut tick = 0u64;
        let step_ctx = PlayerContext::default();
        let tcp = crate::timing::TcpTelemetry::default();
        engine.add_player(pid, pos, on_ground);

        let mut push_step = |forward: bool, sprint: bool, jump: bool| -> (Vec<_>, bool) {
            let di = DeclaredInput { forward, sprint, jump, ..Default::default() };
            let fwd = i8::from(forward);
            let (a, nv) = step_player_tick(
                &world, player_aabb(pos, step_ctx.half_extents), pos, vel, on_ground,
                false, false, false, false, None, 0.0, fwd, 0, sprint, jump, false, false,
                &step_ctx, EntityCtx::moving(pos.y, false),
            );
            pos = v_add(pos, a);
            vel = nv;
            on_ground = pos.y <= 64.0001;
            tick += 1;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground, sprinting: sprint, sneaking: false, tick };
            let ctx = PlayerContext { declared_input: Some(di), ..Default::default() };
            (engine.on_move(pid, &world, &cm, &ctx, tick * 50_000, Some(tcp)), on_ground)
        };

        // Walk 10t -> stop 5t -> walk 10t -> 3 consecutive sprint-jumps.
        let mut alerts = Vec::new();
        for _ in 0..10 {
            alerts.extend(push_step(true, false, false).0);
        }
        for _ in 0..5 {
            alerts.extend(push_step(false, false, false).0);
        }
        for _ in 0..10 {
            alerts.extend(push_step(true, true, false).0);
        }
        for _ in 0..3 {
            let (evs, mut grounded) = push_step(true, true, true);
            alerts.extend(evs);
            let mut guard = 0;
            while !grounded && guard < 40 {
                let (evs, g) = push_step(true, true, false);
                alerts.extend(evs);
                grounded = g;
                guard += 1;
            }
        }
        alerts.retain(|ev| !matches!(ev.action, crate::engine::Action::LogOnly));
        assert!(alerts.is_empty(), "vanilla walk-stop-walk + jumps produced alerts: {alerts:?}");

        // Genuine mid-air Fly cheat must still fire Alert at alert_vl=5.0.
        let mut fly_caught = false;
        let mut seen_fly = Vec::new();
        for i in 1..=40 {
            pos = Vec3::new(pos.x, pos.y + 0.42, pos.z);
            tick += 1;
            let cm = ClientMove { pos, y_rot: 0.0, x_rot: 0.0, on_ground: false, sprinting: false, sneaking: false, tick };
            let ctx = PlayerContext { declared_input: Some(DeclaredInput::default()), ..Default::default() };
            let evs = engine.on_move(pid, &world, &cm, &ctx, tick * 50_000 + i, Some(tcp));
            if evs.iter().any(|e| e.check == CheckKind::Fly && !matches!(e.action, crate::engine::Action::LogOnly)) {
                fly_caught = true;
                break;
            }
            seen_fly.extend(evs);
        }
        assert!(fly_caught, "genuine Fly cheat must still alert at alert_vl=5.0; seen={seen_fly:?}");

        // Genuine horizontal Speed cheat must still fire Alert at alert_vl=5.0.
        let sp_pid = crate::PlayerId(43);
        let mut sp_pos = Vec3::new(0.5, 64.0, 0.5);
        engine.add_player(sp_pid, sp_pos, true);
        let mut speed_caught = false;
        for i in 1..=40 {
            sp_pos = Vec3::new(sp_pos.x, sp_pos.y, sp_pos.z + 0.9);
            let cm = ClientMove { pos: sp_pos, y_rot: 0.0, x_rot: 0.0, on_ground: true, sprinting: true, sneaking: false, tick: i };
            let ctx = PlayerContext {
                declared_input: Some(DeclaredInput { forward: true, sprint: true, ..Default::default() }),
                ..Default::default()
            };
            let evs = engine.on_move(sp_pid, &world, &cm, &ctx, i * 50_000, Some(tcp));
            if evs.iter().any(|e| e.check == CheckKind::Speed && !matches!(e.action, crate::engine::Action::LogOnly)) {
                speed_caught = true;
                break;
            }
        }
        assert!(speed_caught, "genuine Speed cheat must still alert at alert_vl=5.0");
    }
}
