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

        let delta = v_sub(input.pos, input.prev_pos);
        let new_box = Aabb::new(
            input.pos.x - input.half_extents.x,
            input.pos.y,
            input.pos.z - input.half_extents.z,
            input.pos.x + input.half_extents.x,
            input.pos.y + input.half_extents.y * 2.0,
            input.pos.z + input.half_extents.z,
        );
        let ectx = EntityCtx::moving(input.pos.y, false);
        let (_, down_flags) = collide_dyn(
            new_box,
            Vec3::new(0.0, -cfg.ground_probe, 0.0),
            0.0,
            false,
            world,
            &[],
            Some(ectx),
        );
        let real_on_ground = down_flags.on_ground;
        let in_fluid = is_in_water_dyn(new_box, world) || is_in_lava_dyn(new_box, world);

        // 1. BoatFly: unsupported mid-air hovering or ascending.
        if !real_on_ground && !(input.vehicle_floats && in_fluid) {
            if delta.y > 0.08 {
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

#[cfg(test)]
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
    /// Smooth failure buffer (reduces 1-tick micro-jitter false positives).
    buffer: f64,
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
    /// Whether the player's AABB intersected a stuck-in block (e.g. cobweb) last tick (`MH-079`).
    was_in_stuck_block: bool,
    /// Alternate vanilla-legal vertical velocity from ending the prior tick inside a climbable
    /// block where holding/releasing Space (`jumping`) only affects next-tick `vel.y`.
    alt_climb_vel_y: Option<f64>,
    /// Most recent realized/expected horizontal KB ratio (for behavioral micro-velocity telemetry).
    last_kb_ratio: Option<f32>,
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
            buffer: 0.0,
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
            was_in_stuck_block: false,
            alt_climb_vel_y: None,
            last_kb_ratio: None,
        }
    }

    /// Take and clear the latest realized-vs-expected horizontal knockback ratio (if any).
    pub fn take_last_kb_ratio(&mut self) -> Option<f32> {
        self.last_kb_ratio.take()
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
            .position(|tp| v_len(v_sub(pos, *tp)) < 1.0e-3)
        {
            for _ in 0..=idx {
                self.pending_teleports.pop_front();
            }
        }
        self.reset(pos, on_ground);
    }

    /// Note an active attached firework rocket boost on an Elytra-gliding player.
    pub fn record_firework_boost(&mut self, grace_ticks: u8) {
        self.firework_grace_ticks = self.firework_grace_ticks.max(grace_ticks);
    }

    /// Record a server-sent `ClientboundSetEntityMotionPacket` (replaces client velocity).
    pub fn push_velocity(&mut self, vel: Vec3, tick: u64) {
        self.push_velocity_tx(vel, tick, None);
    }

    /// Transaction-pinned variant of [`Self::push_velocity`].
    pub fn push_velocity_tx(&mut self, vel: Vec3, tick: u64, tx_id: Option<i32>) {
        if let Some(last) = self.pending_velocities.back_mut()
            && !last.consumed
            && !last.additive
            && last.sent_tick == tick
        {
            // Client executes only the latest replacement velocity from a same-tick burst.
            last.vec = vel;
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
        });
    }

    /// Record a server-sent `ClientboundExplodePacket` knockback delta (adds to client velocity, `MH-053`/`MH-037`).
    pub fn push_explosion_velocity(&mut self, vel: Vec3, tick: u64) {
        self.push_explosion_velocity_tx(vel, tick, None);
    }

    /// Transaction-pinned variant of [`Self::push_explosion_velocity`].
    pub fn push_explosion_velocity_tx(&mut self, vel: Vec3, tick: u64, tx_id: Option<i32>) {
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
        self.buffer = 0.0;
        self.pending_velocities.clear();
        self.ticks_since_reset = 0;
        self.alt_climb_vel_y = None;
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
        // `MH-078`: track Elytra fall-flying 1-tick deploy transition grace.
        if ctx.fall_flying != self.was_fall_flying {
            self.was_fall_flying = ctx.fall_flying;
            self.elytra_grace_ticks = 1;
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

        // 1. Teleport acknowledgement match.
        if let Some(idx) = self
            .pending_teleports
            .iter()
            .position(|tp| v_len(v_sub(client.pos, *tp)) < 1.0e-3)
        {
            for _ in 0..=idx {
                self.pending_teleports.pop_front();
            }
            self.reset(client.pos, client.on_ground);
            return out;
        }

        // `MH-058`: Spectator / dead players noclip and fly freely; resync position & skip all checks.
        if ctx.spectator {
            self.reset(client.pos, client.on_ground);
            return out;
        }

        let half = ctx.half_extents;
        let old_box = player_aabb(self.pos, half);
        let new_box = player_aabb(client.pos, half);
        let actual_delta = v_sub(client.pos, self.pos);
        let ectx = EntityCtx {
            entity_bottom: self.pos.y,
            descending: client.sneaking,
            can_walk_on_powder_snow: false,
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
                self.buffer = (self.buffer - cfg.buffer_decay).max(0.0);
                self.last_input = (0, 0, false, false, false);
                self.vel = Vec3::new(0.0, -0.0784, 0.0);
                self.alt_climb_vel_y = None;
                self.advance_state(client, Vec3::ZERO, true, false, false);
                return out;
            }
        }

        // 2. Phase / Clip check: did the client enter or pass through solid blocks?
        if self.ticks_since_reset > 0 && !ctx.may_fly {
            let (clipped, _) = collide_dyn(
                old_box,
                actual_delta,
                ctx.step_height,
                self.on_ground,
                world,
                &ctx.extra_boxes,
                Some(ectx),
            );
            let clip_diff = v_len(v_sub(actual_delta, clipped));
            if clip_diff > cfg.phase_tolerance
                && collides_with_anything_new_dyn(old_box, new_box, world, &ctx.extra_boxes, Some(ectx))
            {
                out.push(Finding {
                    check: CheckKind::Phase,
                    severity: (clip_diff / cfg.phase_tolerance).min(10.0),
                    expected: v_len(clipped),
                    actual: v_len(actual_delta),
                    note: "moved through or inside solid block collider",
                });
            }
        }

        let in_water = is_in_water_dyn(old_box, world);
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
            let new_in_fluid = is_in_water_dyn(new_box, world) || is_in_lava_dyn(new_box, world);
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
                out.push(Finding {
                    check: CheckKind::Fly,
                    severity: (actual_delta.y.abs() / max_v).min(10.0),
                    expected: max_v,
                    actual: actual_delta.y.abs(),
                    note: "creative/spectator vertical fly overspeed",
                });
            }
            self.alt_climb_vel_y = None;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
            return out;
        }

        // 6. Elytra / fall-flying verification via `mc_physics::glide` (`MH-078`).
        if ctx.fall_flying {
            let eff_grav = if ctx.slow_falling && self.vel.y <= 0.0 {
                SLOW_FALL_GRAVITY
            } else {
                BASE_GRAVITY
            };
            let look = look_vector(client.x_rot, client.y_rot);
            // During the initial deploy tick, adopt the client's velocity if it is a normal
            // glide/fall (not an instant upward exploit) so the first glide tick never freezes `self.vel`.
            if self.elytra_grace_ticks > 0 && actual_delta.y <= 0.15 && v_len(actual_delta) <= 2.5 {
                self.vel = actual_delta;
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
                ctx.step_height,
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
            self.alt_climb_vel_y = None;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
            return out;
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
        let mut exact_hit = false;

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
        let stuck_boundary =
            stuck_now.is_some() != self.was_in_stuck_block || stuck_new.is_some() != stuck_now.is_some();
        let stuck_candidates: [Option<Vec3>; 2] = [stuck_now, None];
        let stuck_count = if stuck_boundary && stuck_now.is_some() { 2 } else { 1 };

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
                for &stuck_opt in &stuck_candidates[..stuck_count] {
                    let sim = simulate_best_input(
                        world,
                        old_box,
                        self.pos,
                        base_vel,
                        self.on_ground,
                        in_water,
                        in_lava,
                        on_climbable,
                        new_on_climbable,
                        is_scaffolding,
                        stuck_opt,
                        actual_delta,
                        client,
                        ctx,
                        self.last_input,
                        effective_using_item,
                        ectx,
                        h_tol,
                        v_tol,
                    );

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
                        exact_hit = true;
                        break 'outer;
                    }
                }
            }
        }
        self.was_in_stuck_block = stuck_now.is_some() || stuck_new.is_some();

        let best = best.expect("input grid always evaluates at least zero input");

        // Mark consumed knockback if the winning prediction used it.
        // A non-additive `SetEntityMotion` replaces any earlier queued velocity, so supersede
        // older pending entries when a later replacement velocity is applied.
        if let Some(idx) = best.kb_slot {
            let exp_h = h_len(self.pending_velocities[idx].vec);
            if exp_h >= 0.08 {
                let ratio = (h_len(actual_delta) / exp_h).clamp(0.0, 1.5) as f32;
                self.last_kb_ratio = Some(ratio);
            }
            self.pending_velocities[idx].consumed = true;
            if !self.pending_velocities[idx].additive {
                for j in 0..idx {
                    self.pending_velocities[j].consumed = true;
                }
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
                    && stuck_now.is_none()
                    && !any_climbable
                {
                    // Check if a solid block obstructed the knockback direction.
                    let (kb_clipped, _) = collide_dyn(
                        old_box,
                        pv.vec,
                        ctx.step_height,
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
        let up_excess = actual_delta.y - lev_cap;
        // `MH-077`: right after a server teleport while falling, the client may retain pre-TP
        // downward velocity (`actual_delta.y < best.applied.y`). Falling faster right after a TP
        // is never a Fly/glide cheat — adopt the falling velocity cleanly instead of cascading.
        let post_tp_fall = self.ticks_since_reset <= 3
            && !real_on_ground
            && actual_delta.y < -0.05
            && (best.applied.y - actual_delta.y) > v_tol;
        let down_excess = if post_tp_fall || (ctx.levitation_level > 0 && self.effect_grace_ticks > 0) {
            0.0
        } else {
            best.applied.y - actual_delta.y
        };
        let mut flagged_this_tick = false;

        // Airborne flat hover check (catches slow/zero-dy Fly that hides inside step-to-step tol).
        if !real_on_ground && !in_fluid && !any_climbable && ctx.levitation_level == 0
            && self.ticks_since_reset > 1
            && actual_delta.y >= -0.02
            && best.applied.y < -0.06
        {
            self.air_hover_streak += 1;
        } else {
            self.air_hover_streak = 0;
        }

        if best.err_h > h_tol || up_excess > v_tol || down_excess > v_tol * 2.0 {
            let excess_ratio = (best.err_h / h_tol)
                .max(up_excess.max(0.0) / v_tol)
                .max(down_excess.max(0.0) / (v_tol * 2.0));
            self.buffer += excess_ratio.min(4.0);

            if self.buffer >= cfg.buffer_threshold {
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
                } else if effective_using_item && best.err_h > h_tol && up_excess <= v_tol {
                    // Check if unslowed input explains the move -> NoSlow.
                    let unslowed = simulate_best_input(
                        world,
                        old_box,
                        self.pos,
                        self.vel,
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
                        self.last_input,
                        false,
                        ectx,
                        h_tol,
                        v_tol,
                    );
                    if unslowed.err_h <= h_tol {
                        out.push(Finding {
                            check: CheckKind::NoSlow,
                            severity: (best.err_h / h_tol).min(10.0),
                            expected: h_len(best.applied),
                            actual: h_len(actual_delta),
                            note: "moved at full speed while using an item",
                        });
                    } else {
                        out.push(Finding {
                            check: CheckKind::Speed,
                            severity: (best.err_h / h_tol).min(10.0),
                            expected: h_len(best.applied),
                            actual: h_len(actual_delta),
                            note: "horizontal speed exceeds vanilla input-grid prediction",
                        });
                    }
                } else if up_excess > v_tol {
                    // Distinguish Step vs Spider vs Fly.
                    if self.on_ground && actual_delta.y > f64::from(ctx.step_height) + cfg.step_slack
                        && best.applied.y <= f64::from(ctx.step_height) + 1.0e-4
                        && h_len(actual_delta) > 0.01
                    {
                        out.push(Finding {
                            check: CheckKind::Step,
                            severity: (up_excess / v_tol).min(10.0),
                            expected: best.applied.y,
                            actual: actual_delta.y,
                            note: "vertical step exceeded max_up_step without jump",
                        });
                    } else if is_horizontally_adjacent_solid(old_box, world)
                        && !any_climbable
                        && !self.on_ground
                        && !in_fluid
                        && !new_in_fluid
                        && !self.was_in_fluid
                        && !fluid_under
                    {
                        out.push(Finding {
                            check: CheckKind::Spider,
                            severity: (up_excess / v_tol).min(10.0),
                            expected: best.applied.y,
                            actual: actual_delta.y,
                            note: "climbed vertical solid wall without climbable block",
                        });
                    } else {
                        out.push(Finding {
                            check: CheckKind::Fly,
                            severity: (up_excess / v_tol).min(10.0),
                            expected: best.applied.y,
                            actual: actual_delta.y,
                            note: "upward movement unsupported by jump, fluid, or knockback",
                        });
                    }
                } else if best.err_h > h_tol {
                    if self.effect_grace_ticks == 0 {
                        out.push(Finding {
                            check: CheckKind::Speed,
                            severity: (best.err_h / h_tol).min(10.0),
                            expected: h_len(best.applied),
                            actual: h_len(actual_delta),
                            note: "horizontal movement exceeds vanilla input-grid prediction",
                        });
                    } else {
                        self.buffer = (self.buffer - 1.0).max(0.0);
                    }
                } else {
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
            out.push(Finding {
                check: CheckKind::Fly,
                severity: (self.air_hover_streak as f64 / cfg.hover_ticks_flag as f64).min(10.0),
                expected: best.applied.y,
                actual: actual_delta.y,
                note: "sustained mid-air hover without gravity",
            });
            flagged_this_tick = true;
        } else {
            self.buffer = (self.buffer - cfg.buffer_decay).max(0.0);
        }

        // Update state for the next tick.
        // When Protocol 775 `declared_input` is supplied, advance `last_input` to the declared
        // key state (not `best.input`) so 1-tick transition grace can never be chained across ticks.
        self.last_input = match ctx.declared_input {
            Some(di) => {
                let (dfwd, dstrf) = di.axes();
                let dsneak = di.shift || client.sneaking;
                let dsprint =
                    (di.sprint || client.sprinting) && !dsneak && !effective_using_item && dfwd > 0;
                (dfwd, dstrf, dsprint, di.jump, dsneak)
            }
            None => best.input,
        };
        let mut carried_vel = best.next_vel;
        if post_tp_fall {
            // `MH-077`: synchronize vertical fall speed right after a mid-fall teleport so the
            // remaining fall ticks match vanilla gravity instead of flagging Fly (glide).
            let eff_g = if ctx.slow_falling { SLOW_FALL_GRAVITY } else { BASE_GRAVITY };
            carried_vel.y = (actual_delta.y - eff_g) * 0.98_f64;
        } else if ctx.levitation_level > 0 && up_excess <= v_tol && actual_delta.y > 0.0 {
            let lev_target = 0.05 * f64::from(ctx.levitation_level);
            carried_vel.y = (actual_delta.y + (lev_target - actual_delta.y) * 0.2) * 0.98_f64;
        }
        self.alt_climb_vel_y = best.alt_climb_vel_y;
        if exact_hit || !flagged_this_tick {
            self.vel = carried_vel;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
        } else {
            // Do not let a cheated displacement poison the predicted velocity.
            self.vel = carried_vel;
            self.advance_state(client, actual_delta, sim_on_ground, in_fluid, any_climbable);
        }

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
    last_input: (i8, i8, bool, bool, bool),
    using_item: bool,
    ectx: EntityCtx,
    h_tol: f64,
    v_tol: f64,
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
    let mut eval_cand = |cand: (i8, i8, bool, bool, bool)| -> bool {
        let (fwd, strf, sprint, jump, sneak) = cand;
        let (applied, next_vel, alt_climb_vel_y) = step_player_tick_precomputed(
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
            fwd,
            strf,
            sprint,
            jump,
            sneak,
            using_item,
            ctx,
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
            });
        }
        err_h <= fast_h && err_v <= fast_v
    };

    let zero_cand = (0, 0, false, false, false);
    let any_climbable = on_climbable || new_on_climbable;

    // Stage 0 (Protocol 775 O(1) exact-input path): when `ServerboundPlayerInput` is supplied,
    // verify directly against the client's declared key state + 1-tick edge transitions, and
    // skip the legacy 72-combo search so omni-sprint / fake-input cheats cannot hide behind
    // unpressed key combinations.
    if let Some(di) = ctx.declared_input {
        let (dfwd, dstrf) = di.axes();
        let dsneak = di.shift || client.sneaking;
        let dsprint = (di.sprint || client.sprinting)
            && !dsneak
            && !using_item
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
        if (dfwd > 0 || !was_on_ground) && !dsneak && !using_item {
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
        }
        let toggle_sneak = (dfwd, dstrf, false, djump, !dsneak);
        if eval_cand(toggle_sneak) {
            return best.unwrap();
        }
        if zero_cand != declared && zero_cand != last_input && eval_cand(zero_cand) {
            return best.unwrap();
        }
        // Allow 1-tick WASD key-edge transitions when `MovePlayerPos` arrives
        // ahead of `ServerboundPlayerInput` during PvP strafing, while keeping
        // sprint/sneak locked to the declared/client flags so fake-input sprint
        // and omni-sprint cheats still fail prediction.
        let allow_sprint = di.sprint || client.sprinting;
        for f in [-1i8, 0, 1] {
            for s in [-1i8, 0, 1] {
                if (f, s) == (dfwd, dstrf) || (f, s) == (0, 0) {
                    continue;
                }
                let sp = allow_sprint && !dsneak && !using_item && (f > 0 || !was_on_ground);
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
    let inf_sprint = client.sprinting && !client.sneaking && !using_item && inf_fwd > 0;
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
    let sprint_opts: &[bool] = if using_item {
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
    let (applied, next_vel, _) = step_player_tick_precomputed(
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
        forward,
        strafe,
        sprint,
        jump,
        sneak,
        using_item,
        ctx,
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
    forward: i8,
    strafe: i8,
    sprint: bool,
    jump: bool,
    sneak: bool,
    using_item: bool,
    ctx: &PlayerContext,
    ectx: EntityCtx,
    pre_block_fric: f32,
    pre_jump_factor: f64,
) -> (Vec3, Vec3, Option<f64>) {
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
        f_in *= 0.2;
        s_in *= 0.2;
    }
    let input = Vec3::new(s_in, 0.0, f_in);

    // 3. Jump impulse (only on ground, or upward swim in fluid).
    if jump {
        if in_water || in_lava {
            vel.y += 0.04;
        } else if was_on_ground {
            vel.y = JUMP_Y * pre_jump_factor + f64::from(ctx.jump_boost_level) * 0.1;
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

    // 5. Effective gravity (Slow Falling, Levitation).
    let eff_gravity = if ctx.slow_falling && vel.y <= 0.0 {
        SLOW_FALL_GRAVITY
    } else {
        BASE_GRAVITY
    };

    if in_water {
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
            ctx.step_height,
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
        if flags.horizontal {
            let probe = Vec3::new(next_vel.x, next_vel.y + 0.6000000238418579 - applied.y, next_vel.z);
            let (free_mv, _) = collide_dyn(old_box.moved(applied.x, applied.y, applied.z), probe, 0.0, false, world, &[], None);
            if (free_mv.x - probe.x).abs() < 1e-7 && (free_mv.y - probe.y).abs() < 1e-7 && (free_mv.z - probe.z).abs() < 1e-7 {
                next_vel.y = 0.300_000_011_920_928_96;
            }
        }
        return (applied, next_vel, None);
    }

    if in_lava {
        vel = add_input_vector(vel, input, 0.02, y_rot);
        let (applied, flags) = collide_dyn(
            old_box,
            vel,
            ctx.step_height,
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
        if flags.horizontal {
            let probe = Vec3::new(next_vel.x, next_vel.y + 0.6000000238418579 - applied.y, next_vel.z);
            let (free_mv, _) = collide_dyn(old_box.moved(applied.x, applied.y, applied.z), probe, 0.0, false, world, &[], None);
            if (free_mv.x - probe.x).abs() < 1e-7 && (free_mv.y - probe.y).abs() < 1e-7 && (free_mv.z - probe.z).abs() < 1e-7 {
                next_vel.y = 0.300_000_011_920_928_96;
            }
        }
        return (applied, next_vel, None);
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

    (applied, next_vel, alt_climb_vel_y)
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
    if st.is_in_tag("minecraft:climbable") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v_add;
    use mc_data::block::state_from_name_and_props;

    struct FlatWorld {
        floor: BlockState,
        extra: Vec<(BlockPos, BlockState)>,
    }

    impl FlatWorld {
        fn stone() -> Self {
            Self {
                floor: state_from_name_and_props("minecraft:stone", &[]).unwrap(),
                extra: Vec::new(),
            }
        }
        fn with(mut self, x: i32, y: i32, z: i32, name: &str) -> Self {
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
        for t in 1..=5 {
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
}
