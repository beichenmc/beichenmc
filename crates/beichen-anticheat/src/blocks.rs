//! Block placement (MH-063: Scaffold / Ghost-Place / FastPlace) and block break
//! (MH-096: Nuker / FastBreak / Reach Break / Wall Break) verification.
//!
//! Zero heap allocations on the hot path; uses `mc_physics::clip_blocks` directly against the
//! authoritative world [`BlockGetter`].

#![forbid(unsafe_code)]

use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::clip::clip_blocks_dyn;
use mc_physics::{BlockGetter, FluidMode, ShapeMode};

use crate::combat::view_vector;
use crate::config::BlockConfig;
use crate::{CheckKind, Finding, Findings, v_len, v_sub};

const PLACE_HISTORY_CAP: usize = 16;
const BREAK_HISTORY_CAP: usize = 32;
const DIG_EYE_HISTORY_CAP: usize = 4;
const DIG_EYE_MAX_AGE_TICKS: u64 = 4;

/// Inbound block-placement attempt.
#[derive(Clone, Copy, Debug)]
pub struct BlockPlaceInput {
    pub eye: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub clicked_pos: BlockPos,
    pub placed_pos: BlockPos,
    /// Vanilla `Direction` id: 0=Down, 1=Up, 2=North(-Z), 3=South(+Z), 4=West(-X), 5=East(+X).
    pub face: u8,
    pub creative: bool,
    pub tick: u64,
    /// Optional server-authoritative `minecraft:block_interaction_range` attribute override.
    pub max_reach: Option<f64>,
}

/// Inbound block-break attempt (instamine START or STOP_DESTROY_BLOCK).
#[derive(Clone, Copy, Debug)]
pub struct BlockBreakInput {
    pub eye: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub pos: BlockPos,
    pub creative: bool,
    /// True if vanilla `destroy_progress >= 1.0` (instamine / creative / 0-hardness block).
    pub instant_break: bool,
    /// Vanilla expected dig ticks (`1.0 / destroy_progress`).
    pub expected_ticks: f32,
    /// Server ticks elapsed since `START_DESTROY_BLOCK`.
    pub elapsed_ticks: u64,
    pub tick: u64,
    /// Optional server-authoritative `minecraft:block_interaction_range` attribute override.
    pub max_reach: Option<f64>,
}

/// Per-player block placement & break rate/geometry state.
#[derive(Clone, Debug)]
pub struct BlockVerifier {
    place_times_us: [u64; PLACE_HISTORY_CAP],
    place_head: usize,
    place_len: usize,
    last_place_tick: u64,
    same_tick_places: u32,

    break_times_us: [u64; BREAK_HISTORY_CAP],
    break_head: usize,
    break_len: usize,
    last_break_tick: u64,
    same_tick_breaks: u32,

    /// Active survival dig state from `START_DESTROY_BLOCK` through `tick_destroy` / `STOP`.
    /// Prevents flipping `on_ground` or `eye_in_water` on the STOP tick from inflating
    /// `expected_ticks` 5x and false-cancelling legitimate breaks, and tracks recent eye
    /// samples so strafing around a corner on STOP does not false-flag wall occlusion.
    active_dig_pos: Option<BlockPos>,
    active_dig_start_tick: i32,
    active_dig_min_expected_ticks: f32,
    active_dig_instant: bool,
    active_dig_accum_progress: f32,
    active_dig_last_tick: u64,
    active_dig_eyes: [(u64, Vec3); DIG_EYE_HISTORY_CAP],
    active_dig_eye_head: usize,
    active_dig_eye_len: usize,
}

impl Default for BlockVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockVerifier {
    pub const fn new() -> Self {
        Self {
            place_times_us: [0; PLACE_HISTORY_CAP],
            place_head: 0,
            place_len: 0,
            last_place_tick: u64::MAX,
            same_tick_places: 0,
            break_times_us: [0; BREAK_HISTORY_CAP],
            break_head: 0,
            break_len: 0,
            last_break_tick: u64::MAX,
            same_tick_breaks: 0,
            active_dig_pos: None,
            active_dig_start_tick: 0,
            active_dig_min_expected_ticks: f32::INFINITY,
            active_dig_instant: false,
            active_dig_accum_progress: 0.0,
            active_dig_last_tick: u64::MAX,
            active_dig_eyes: [(0, Vec3::ZERO); DIG_EYE_HISTORY_CAP],
            active_dig_eye_head: 0,
            active_dig_eye_len: 0,
        }
    }

    /// Record the start of a survival block dig (`START_DESTROY_BLOCK`).
    pub fn on_dig_start(
        &mut self,
        pos: BlockPos,
        start_tick: i32,
        per_tick: f32,
        server_tick: u64,
        eye: Vec3,
    ) {
        let expected = if per_tick > 0.0 { 1.0 / per_tick } else { 1000.0 };
        self.active_dig_pos = Some(pos);
        self.active_dig_start_tick = start_tick;
        self.active_dig_min_expected_ticks = expected;
        self.active_dig_instant = per_tick >= 1.0;
        self.active_dig_accum_progress = per_tick.max(0.0);
        self.active_dig_last_tick = server_tick;
        self.active_dig_eyes[0] = (server_tick, eye);
        self.active_dig_eye_head = 1 % DIG_EYE_HISTORY_CAP;
        self.active_dig_eye_len = 1;
    }

    /// Record a server tick sample while a survival block dig is active.
    pub fn on_dig_tick(
        &mut self,
        pos: BlockPos,
        start_tick: i32,
        per_tick: f32,
        server_tick: u64,
        eye: Vec3,
    ) {
        if self.active_dig_pos != Some(pos) || self.active_dig_start_tick != start_tick {
            self.on_dig_start(pos, start_tick, per_tick, server_tick, eye);
            return;
        }
        let expected = if per_tick > 0.0 { 1.0 / per_tick } else { 1000.0 };
        if expected < self.active_dig_min_expected_ticks {
            self.active_dig_min_expected_ticks = expected;
        }
        if per_tick >= 1.0 {
            self.active_dig_instant = true;
        }
        if self.active_dig_last_tick == u64::MAX || server_tick > self.active_dig_last_tick {
            self.active_dig_accum_progress += per_tick.max(0.0);
            self.active_dig_last_tick = server_tick;
            self.active_dig_eyes[self.active_dig_eye_head] = (server_tick, eye);
            self.active_dig_eye_head = (self.active_dig_eye_head + 1) % DIG_EYE_HISTORY_CAP;
            if self.active_dig_eye_len < DIG_EYE_HISTORY_CAP {
                self.active_dig_eye_len += 1;
            }
        } else if self.active_dig_eye_len > 0 {
            let prev = (self.active_dig_eye_head + DIG_EYE_HISTORY_CAP - 1) % DIG_EYE_HISTORY_CAP;
            self.active_dig_eyes[prev] = (server_tick, eye);
        }
    }

    /// Clear active dig tracking (on abort, break, or cancel).
    pub fn on_dig_abort(&mut self) {
        self.active_dig_pos = None;
        self.active_dig_min_expected_ticks = f32::INFINITY;
        self.active_dig_instant = false;
        self.active_dig_accum_progress = 0.0;
        self.active_dig_last_tick = u64::MAX;
        self.active_dig_eye_head = 0;
        self.active_dig_eye_len = 0;
    }

    /// Returns `(min_expected_ticks, accumulated_progress_including_current_tick)` for the
    /// active dig on `(pos, start_tick)`. Returns `(f32::INFINITY, 0.0)` when no dig matches.
    pub fn active_dig_snapshot(
        &self,
        pos: BlockPos,
        start_tick: i32,
        current_per_tick: f32,
        server_tick: u64,
    ) -> (f32, f32) {
        if self.active_dig_pos != Some(pos) || self.active_dig_start_tick != start_tick {
            return (f32::INFINITY, 0.0);
        }
        let extra = if self.active_dig_last_tick == u64::MAX || server_tick > self.active_dig_last_tick {
            current_per_tick.max(0.0)
        } else {
            0.0
        };
        (
            self.active_dig_min_expected_ticks,
            self.active_dig_accum_progress + extra,
        )
    }

    /// Minimum `expected_ticks` and instant-break flag observed across the active dig on `pos`.
    #[inline]
    fn effective_dig_timing(&self, pos: BlockPos, current_expected: f32, current_instant: bool) -> (f32, bool) {
        if self.active_dig_pos == Some(pos) {
            (
                current_expected.min(self.active_dig_min_expected_ticks),
                current_instant || self.active_dig_instant,
            )
        } else {
            (current_expected, current_instant)
        }
    }

    /// Validate a block placement against reach, look angle, wall LOS, and rate (`MH-063`).
    #[inline(always)]
    pub fn verify_place<G: BlockGetter>(
        &mut self,
        world: &G,
        input: &BlockPlaceInput,
        ts_us: u64,
        cfg: &BlockConfig,
    ) -> Findings {
        self.verify_place_dyn(world, input, ts_us, cfg)
    }

    /// Non-generic core of [`Self::verify_place`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn verify_place_dyn(
        &mut self,
        world: &dyn BlockGetter,
        input: &BlockPlaceInput,
        ts_us: u64,
        cfg: &BlockConfig,
    ) -> Findings {
        let mut out = Findings::new();
        if !input.eye.x.is_finite()
            || !input.eye.y.is_finite()
            || !input.eye.z.is_finite()
            || !input.y_rot.is_finite()
            || !input.x_rot.is_finite()
        {
            out.push(Finding {
                check: CheckKind::Scaffold,
                severity: 10.0,
                expected: 0.0,
                actual: 1.0,
                note: "non-finite eye position or rotation on block placement",
            });
            return out;
        }

        // 0. AirPlace check: a non-creative client cannot raycast onto an air cell.
        if !input.creative && world.block_state(input.clicked_pos).is_air() {
            out.push(Finding {
                check: CheckKind::Scaffold,
                severity: 4.0,
                expected: 1.0,
                actual: 0.0,
                note: "block placed against air (airplace)",
            });
        }

        // 1. Placement reach (distance from eye to closest point on clicked block).
        let clicked_box = block_aabb(input.clicked_pos);
        let default_reach = if input.creative {
            cfg.creative_place_reach
        } else {
            cfg.max_place_reach
        };
        let max_reach = match input.max_reach {
            Some(r) if r.is_finite() && r > 0.0 => {
                let slack = (default_reach - if input.creative { 5.0 } else { 4.5 }).max(0.0);
                r + slack
            }
            _ => default_reach,
        };
        let reach_dist = clicked_box.distance_to_sqr(input.eye).sqrt();
        if reach_dist > max_reach {
            out.push(Finding {
                check: CheckKind::Scaffold,
                severity: ((reach_dist - max_reach) / 0.4).clamp(1.5, 10.0),
                expected: max_reach,
                actual: reach_dist,
                note: "block placement exceeds interaction reach",
            });
        }

        // 2. Look-angle validation (catches scaffolding while looking straight up / away).
        let look = view_vector(input.x_rot, input.y_rot);
        let face_pts = face_sample_points(input.clicked_pos, input.face);
        let placed_center = block_center(input.placed_pos);
        let clicked_center = block_center(input.clicked_pos);
        let center_dist = v_len(v_sub(clicked_center, input.eye));
        if center_dist > 1.05 {
            let mut best_dot = -1.0_f64;
            for pt in face_pts.iter().chain([&clicked_center, &placed_center]) {
                let d = v_sub(*pt, input.eye);
                let len = v_len(d);
                if len > 1e-4 {
                    let dot = (d.x * look.x + d.y * look.y + d.z * look.z) / len;
                    if dot > best_dot {
                        best_dot = dot;
                    }
                }
            }
            if best_dot < cfg.min_place_look_dot {
                out.push(Finding {
                    check: CheckKind::Scaffold,
                    severity: ((cfg.min_place_look_dot - best_dot) * 4.0).clamp(2.0, 10.0),
                    expected: cfg.min_place_look_dot,
                    actual: best_dot,
                    note: "block placed while looking away from target face (scaffold)",
                });
            }
        }

        // 3. Line-of-sight wall occlusion (ghost-place through solid walls).
        if !input.creative && center_dist > 1.15 {
            let mut any_clear = false;
            for pt in face_pts {
                let target_dist = v_len(v_sub(pt, input.eye));
                if target_dist <= 0.2 {
                    any_clear = true;
                    break;
                }
                match clip_blocks_dyn(input.eye, pt, world, ShapeMode::Collider, FluidMode::None) {
                    None => {
                        any_clear = true;
                        break;
                    }
                    Some(hit) => {
                        if hit.pos == input.clicked_pos || hit.pos == input.placed_pos {
                            any_clear = true;
                            break;
                        }
                        let hit_dist = v_len(v_sub(hit.location, input.eye));
                        if hit_dist + cfg.wall_tolerance >= target_dist {
                            any_clear = true;
                            break;
                        }
                    }
                }
            }
            if !any_clear {
                out.push(Finding {
                    check: CheckKind::Scaffold,
                    severity: 3.0,
                    expected: 0.0,
                    actual: 1.0,
                    note: "block placed through solid wall (ghost-place)",
                });
            }
        }

        // 4. Placement rate (same-tick burst & 1-second rolling window).
        if input.tick == self.last_place_tick {
            self.same_tick_places = self.same_tick_places.saturating_add(1);
        } else {
            self.last_place_tick = input.tick;
            self.same_tick_places = 1;
        }
        self.place_times_us[self.place_head] = ts_us;
        self.place_head = (self.place_head + 1) % PLACE_HISTORY_CAP;
        if self.place_len < PLACE_HISTORY_CAP {
            self.place_len += 1;
        }

        if !input.creative {
            let cutoff = ts_us.saturating_sub(1_000_000);
            let recent = self.place_times_us[..self.place_len]
                .iter()
                .filter(|&&t| t >= cutoff)
                .count() as u32;
            let extreme_tick_burst = self.same_tick_places > cfg.max_places_per_tick.saturating_mul(3);
            if extreme_tick_burst
                || (self.same_tick_places > cfg.max_places_per_tick && recent > cfg.max_places_per_sec)
            {
                out.push(Finding {
                    check: CheckKind::Scaffold,
                    severity: (self.same_tick_places as f64 / cfg.max_places_per_tick as f64)
                        .clamp(2.0, 10.0),
                    expected: cfg.max_places_per_tick as f64,
                    actual: self.same_tick_places as f64,
                    note: "too many blocks placed in a single tick",
                });
            } else if recent > cfg.max_places_per_sec {
                out.push(Finding {
                    check: CheckKind::Scaffold,
                    severity: (recent as f64 / cfg.max_places_per_sec as f64).clamp(1.5, 10.0),
                    expected: cfg.max_places_per_sec as f64,
                    actual: recent as f64,
                    note: "block placement rate exceeds vanilla limit",
                });
            }
        }

        out
    }

    /// Validate a block break (or premature STOP_DESTROY_BLOCK) against Nuker, FastBreak,
    /// survival reach, and solid-wall occlusion (`MH-096`).
    #[inline(always)]
    pub fn verify_break<G: BlockGetter>(
        &mut self,
        world: &G,
        input: &BlockBreakInput,
        ts_us: u64,
        cfg: &BlockConfig,
    ) -> Findings {
        self.verify_break_dyn(world, input, ts_us, cfg)
    }

    /// Non-generic core of [`Self::verify_break`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn verify_break_dyn(
        &mut self,
        world: &dyn BlockGetter,
        input: &BlockBreakInput,
        ts_us: u64,
        cfg: &BlockConfig,
    ) -> Findings {
        let mut out = Findings::new();
        if input.creative {
            return out;
        }
        if !input.eye.x.is_finite() || !input.eye.y.is_finite() || !input.eye.z.is_finite() {
            out.push(Finding {
                check: CheckKind::Nuker,
                severity: 10.0,
                expected: 0.0,
                actual: 1.0,
                note: "non-finite eye position on block break",
            });
            return out;
        }

        // 1. Same-tick nuker burst + 1-second non-instant break rate.
        if input.tick == self.last_break_tick {
            self.same_tick_breaks = self.same_tick_breaks.saturating_add(1);
        } else {
            self.last_break_tick = input.tick;
            self.same_tick_breaks = 1;
        }
        if self.same_tick_breaks > cfg.max_breaks_per_tick {
            out.push(Finding {
                check: CheckKind::Nuker,
                severity: (self.same_tick_breaks as f64 / cfg.max_breaks_per_tick as f64)
                    .clamp(3.0, 10.0),
                expected: cfg.max_breaks_per_tick as f64,
                actual: self.same_tick_breaks as f64,
                note: "multiple blocks broken in a single tick (nuker)",
            });
        }

        let (eff_expected_ticks, eff_instant) =
            self.effective_dig_timing(input.pos, input.expected_ticks, input.instant_break);
        if !eff_instant {
            self.break_times_us[self.break_head] = ts_us;
            self.break_head = (self.break_head + 1) % BREAK_HISTORY_CAP;
            if self.break_len < BREAK_HISTORY_CAP {
                self.break_len += 1;
            }
            let cutoff = ts_us.saturating_sub(1_000_000);
            let recent = self.break_times_us[..self.break_len]
                .iter()
                .filter(|&&t| t >= cutoff)
                .count() as u32;
            if recent > cfg.max_non_instant_breaks_per_sec {
                out.push(Finding {
                    check: CheckKind::Nuker,
                    severity: (recent as f64 / cfg.max_non_instant_breaks_per_sec as f64)
                        .clamp(2.0, 10.0),
                    expected: cfg.max_non_instant_breaks_per_sec as f64,
                    actual: recent as f64,
                    note: "non-instant block break rate exceeds vanilla limit",
                });
            }

            // 2. FastBreak: STOP_DESTROY_BLOCK sent far before vanilla break time.
            let exp = f64::from(eff_expected_ticks);
            let min_allowed = exp * cfg.fast_break_ratio;
            if exp >= cfg.fast_break_min_ticks && (input.elapsed_ticks as f64 + 1.0) < min_allowed {
                out.push(Finding {
                    check: CheckKind::FastBreak,
                    severity: (min_allowed / (input.elapsed_ticks as f64 + 1.0)).clamp(2.0, 10.0),
                    expected: min_allowed,
                    actual: input.elapsed_ticks as f64 + 1.0,
                    note: "block break completed far faster than vanilla dig time (fastbreak)",
                });
            }
        }

        // 3. Survival break reach.
        let target_box = block_aabb(input.pos);
        let max_break_reach = match input.max_reach {
            Some(r) if r.is_finite() && r > 0.0 => {
                let slack = (cfg.max_break_reach - 4.5).max(0.0);
                r + slack
            }
            _ => cfg.max_break_reach,
        };
        let reach_dist = target_box.distance_to_sqr(input.eye).sqrt();
        if reach_dist > max_break_reach {
            out.push(Finding {
                check: CheckKind::Nuker,
                severity: ((reach_dist - max_break_reach) / 0.35).clamp(1.5, 10.0),
                expected: max_break_reach,
                actual: reach_dist,
                note: "block break exceeds survival interaction reach",
            });
        }

        // 4. Through-wall occlusion (center, 6 face centers, and 8 inset corners occluded by
        // solid blocks). Also checks recent dig eye samples (within 4 ticks) so strafing around
        // a corner on the STOP tick does not false-cancel a legitimate break.
        let mut any_clear = has_block_los(input.eye, input.pos, world, cfg.wall_tolerance);
        if !any_clear && self.active_dig_pos == Some(input.pos) {
            for &(sample_tick, sample_eye) in &self.active_dig_eyes[..self.active_dig_eye_len] {
                if input.tick.saturating_sub(sample_tick) <= DIG_EYE_MAX_AGE_TICKS
                    && has_block_los(sample_eye, input.pos, world, cfg.wall_tolerance)
                {
                    any_clear = true;
                    break;
                }
            }
        }
        if !any_clear {
            out.push(Finding {
                check: CheckKind::Nuker,
                severity: 2.5,
                expected: 0.0,
                actual: 1.0,
                note: "block broken through solid wall occlusion",
            });
        }

        out
    }
}

/// Returns true when `eye` has unobstructed line-of-sight to `pos` (testing center, 6 face
/// centers first, then 8 inset corners only if all 7 face/center rays were occluded).
fn has_block_los(eye: Vec3, pos: BlockPos, world: &dyn BlockGetter, wall_tolerance: f64) -> bool {
    let center = block_center(pos);
    if v_len(v_sub(center, eye)) <= 1.25 {
        return true;
    }
    let (bx, by, bz) = (pos.x as f64, pos.y as f64, pos.z as f64);
    let primary = [
        center,
        Vec3::new(bx + 0.5, by + 0.02, bz + 0.5),
        Vec3::new(bx + 0.5, by + 0.98, bz + 0.5),
        Vec3::new(bx + 0.5, by + 0.5, bz + 0.02),
        Vec3::new(bx + 0.5, by + 0.5, bz + 0.98),
        Vec3::new(bx + 0.02, by + 0.5, bz + 0.5),
        Vec3::new(bx + 0.98, by + 0.5, bz + 0.5),
    ];
    let ray_clear = |pt: Vec3| -> bool {
        let target_dist = v_len(v_sub(pt, eye));
        match clip_blocks_dyn(eye, pt, world, ShapeMode::Collider, FluidMode::None) {
            None => true,
            Some(hit) => {
                if hit.pos == pos {
                    true
                } else {
                    let hit_dist = v_len(v_sub(hit.location, eye));
                    hit_dist + wall_tolerance >= target_dist
                }
            }
        }
    };
    if primary.into_iter().any(ray_clear) {
        return true;
    }
    let corners = [
        Vec3::new(bx + 0.04, by + 0.04, bz + 0.04),
        Vec3::new(bx + 0.96, by + 0.04, bz + 0.04),
        Vec3::new(bx + 0.04, by + 0.96, bz + 0.04),
        Vec3::new(bx + 0.96, by + 0.96, bz + 0.04),
        Vec3::new(bx + 0.04, by + 0.04, bz + 0.96),
        Vec3::new(bx + 0.96, by + 0.04, bz + 0.96),
        Vec3::new(bx + 0.04, by + 0.96, bz + 0.96),
        Vec3::new(bx + 0.96, by + 0.96, bz + 0.96),
    ];
    corners.into_iter().any(ray_clear)
}

#[inline]
fn block_aabb(pos: BlockPos) -> Aabb {
    Aabb::new(
        pos.x as f64,
        pos.y as f64,
        pos.z as f64,
        pos.x as f64 + 1.0,
        pos.y as f64 + 1.0,
        pos.z as f64 + 1.0,
    )
}

#[inline]
fn block_center(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// Center + 4 inset corners of the clicked block face (for forgiving corner-peek LOS & angle checks).
fn face_sample_points(pos: BlockPos, face: u8) -> [Vec3; 5] {
    let x = pos.x as f64;
    let y = pos.y as f64;
    let z = pos.z as f64;
    match face {
        0 => [
            Vec3::new(x + 0.5, y, z + 0.5),
            Vec3::new(x + 0.1, y, z + 0.1),
            Vec3::new(x + 0.9, y, z + 0.1),
            Vec3::new(x + 0.1, y, z + 0.9),
            Vec3::new(x + 0.9, y, z + 0.9),
        ],
        1 => [
            Vec3::new(x + 0.5, y + 1.0, z + 0.5),
            Vec3::new(x + 0.1, y + 1.0, z + 0.1),
            Vec3::new(x + 0.9, y + 1.0, z + 0.1),
            Vec3::new(x + 0.1, y + 1.0, z + 0.9),
            Vec3::new(x + 0.9, y + 1.0, z + 0.9),
        ],
        2 => [
            Vec3::new(x + 0.5, y + 0.5, z),
            Vec3::new(x + 0.1, y + 0.1, z),
            Vec3::new(x + 0.9, y + 0.1, z),
            Vec3::new(x + 0.1, y + 0.9, z),
            Vec3::new(x + 0.9, y + 0.9, z),
        ],
        3 => [
            Vec3::new(x + 0.5, y + 0.5, z + 1.0),
            Vec3::new(x + 0.1, y + 0.1, z + 1.0),
            Vec3::new(x + 0.9, y + 0.1, z + 1.0),
            Vec3::new(x + 0.1, y + 0.9, z + 1.0),
            Vec3::new(x + 0.9, y + 0.9, z + 1.0),
        ],
        4 => [
            Vec3::new(x, y + 0.5, z + 0.5),
            Vec3::new(x, y + 0.1, z + 0.1),
            Vec3::new(x, y + 0.9, z + 0.1),
            Vec3::new(x, y + 0.1, z + 0.9),
            Vec3::new(x, y + 0.9, z + 0.9),
        ],
        _ => [
            Vec3::new(x + 1.0, y + 0.5, z + 0.5),
            Vec3::new(x + 1.0, y + 0.1, z + 0.1),
            Vec3::new(x + 1.0, y + 0.9, z + 0.1),
            Vec3::new(x + 1.0, y + 0.1, z + 0.9),
            Vec3::new(x + 1.0, y + 0.9, z + 0.9),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::{BlockState, state_from_name_and_props};

    struct WallWorld {
        wall_z: i32,
    }
    impl BlockGetter for WallWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            if pos.y <= 63 || (pos.z == self.wall_z && pos.y >= 64 && pos.y <= 68 && pos.x.abs() <= 4)
            {
                state_from_name_and_props("minecraft:stone", &[]).unwrap()
            } else {
                BlockState::AIR
            }
        }
    }

    #[test]
    fn scaffold_flags_looking_up_wall_place_reach_and_rate() {
        let cfg = BlockConfig::default();
        let world = WallWorld { wall_z: 2 };

        // 1. Looking straight up (-90 pitch) while placing under feet -> Scaffold.
        let mut bv = BlockVerifier::new();
        let inp = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: -90.0,
            clicked_pos: BlockPos::new(0, 63, 0),
            placed_pos: BlockPos::new(0, 64, 0),
            face: 1,
            creative: false,
            tick: 1,
            max_reach: None,
        };
        assert!(bv.verify_place(&world, &inp, 100_000, &cfg).contains(CheckKind::Scaffold));

        // 2. Ghost-place through solid wall at z=2 -> Scaffold.
        let mut bv = BlockVerifier::new();
        let inp = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            clicked_pos: BlockPos::new(0, 65, 3),
            placed_pos: BlockPos::new(0, 65, 4),
            face: 3,
            creative: false,
            tick: 2,
            max_reach: None,
        };
        assert!(bv.verify_place(&world, &inp, 200_000, &cfg).contains(CheckKind::Scaffold));

        // 3. Legit forward placement looking straight at block -> clean.
        let mut bv = BlockVerifier::new();
        let inp = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 10.0,
            clicked_pos: BlockPos::new(0, 65, 2),
            placed_pos: BlockPos::new(0, 65, 1),
            face: 2,
            creative: false,
            tick: 3,
            max_reach: None,
        };
        assert!(bv.verify_place(&world, &inp, 300_000, &cfg).is_empty());

        // 4. Rate burst: >12 placements in 1s -> Scaffold.
        let mut bv = BlockVerifier::new();
        let mut flagged = false;
        for i in 0..14u64 {
            let mut p = inp;
            p.tick = 10 + i;
            if bv
                .verify_place(&world, &p, 1_000_000 + i * 50_000, &cfg)
                .contains(CheckKind::Scaffold)
            {
                flagged = true;
            }
        }
        assert!(flagged, "14 placements/s should flag Scaffold");
    }

    #[test]
    fn nuker_and_fastbreak_flag_exploits_while_allowing_legit_mining() {
        let cfg = BlockConfig::default();
        let world = WallWorld { wall_z: 2 };

        // 1. Legit stone break taking 10 ticks -> clean.
        let mut bv = BlockVerifier::new();
        let legit = BlockBreakInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            pos: BlockPos::new(0, 65, 2),
            creative: false,
            instant_break: false,
            expected_ticks: 10.0,
            elapsed_ticks: 9,
            tick: 20,
            max_reach: None,
        };
        assert!(bv.verify_break(&world, &legit, 1_000_000, &cfg).is_empty());

        // 2. FastBreak (instant START+STOP on obsidian expecting 200 ticks) -> FastBreak.
        let fast = BlockBreakInput {
            expected_ticks: 200.0,
            elapsed_ticks: 0,
            tick: 25,
            ..legit
        };
        assert!(bv.verify_break(&world, &fast, 1_250_000, &cfg).contains(CheckKind::FastBreak));

        // 3. Nuker: 4 blocks broken in same tick -> Nuker.
        let mut bv = BlockVerifier::new();
        let mut nuker_hit = false;
        for i in 0..4 {
            let b = BlockBreakInput {
                pos: BlockPos::new(i, 65, 2),
                instant_break: true,
                expected_ticks: 1.0,
                elapsed_ticks: 0,
                tick: 30,
                ..legit
            };
            if bv.verify_break(&world, &b, 1_500_000, &cfg).contains(CheckKind::Nuker) {
                nuker_hit = true;
            }
        }
        assert!(nuker_hit, "4 breaks in 1 tick should flag Nuker");

        // 4. Through-wall break (z=4 behind z=2 wall) -> Nuker.
        let mut bv = BlockVerifier::new();
        let wall = BlockBreakInput {
            pos: BlockPos::new(0, 65, 4),
            tick: 40,
            ..legit
        };
        assert!(bv.verify_break(&world, &wall, 2_000_000, &cfg).contains(CheckKind::Nuker));

        // 5. Survival reach break (5.4 blocks away) -> Nuker.
        let mut bv = BlockVerifier::new();
        let far = BlockBreakInput {
            eye: Vec3::new(0.5, 65.62, -5.0),
            pos: BlockPos::new(0, 65, 2),
            tick: 50,
            ..legit
        };
        assert!(bv.verify_break(&world, &far, 2_500_000, &cfg).contains(CheckKind::Nuker));
    }

    #[test]
    fn verify_place_flags_survival_airplace_and_allows_creative() {
        let world = WallWorld { wall_z: 2 };
        let cfg = BlockConfig::default();

        // Legitimate placement clicking against the solid wall at (0,65,2) passes.
        let mut bv = BlockVerifier::new();
        let legit = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 10.0,
            clicked_pos: BlockPos::new(0, 65, 2),
            placed_pos: BlockPos::new(0, 65, 1),
            face: 2,
            creative: false,
            tick: 1,
            max_reach: None,
        };
        assert!(!bv.verify_place(&world, &legit, 50_000, &cfg).contains(CheckKind::Scaffold));

        // Clicking an air block at (0,65,1) in Survival is flagged as AirPlace.
        let mut bv = BlockVerifier::new();
        let air_place = BlockPlaceInput {
            clicked_pos: BlockPos::new(0, 65, 1),
            placed_pos: BlockPos::new(0, 66, 1),
            face: 1,
            ..legit
        };
        assert!(
            bv.verify_place(&world, &air_place, 100_000, &cfg).contains(CheckKind::Scaffold),
            "survival placement against air must flag Scaffold/AirPlace"
        );

        // Creative mode is exempt from AirPlace.
        let mut bv = BlockVerifier::new();
        let creative_air = BlockPlaceInput { creative: true, ..air_place };
        assert!(
            !bv.verify_place(&world, &creative_air, 150_000, &cfg).contains(CheckKind::Scaffold),
            "creative placement is exempt"
        );
    }

    #[test]
    fn custom_block_interaction_range_zero_fp_and_reach_cheat_detected() {
        let world = WallWorld { wall_z: 2 };
        let cfg = BlockConfig::default();

        // 1. Legit place & break at 7.0 blocks with `block_interaction_range = 8.0` -> clean.
        let mut bv = BlockVerifier::new();
        let place_legit = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, -5.0),
            y_rot: 0.0,
            x_rot: 0.0,
            clicked_pos: BlockPos::new(0, 65, 2),
            placed_pos: BlockPos::new(0, 65, 1),
            face: 2,
            creative: false,
            tick: 1,
            max_reach: Some(8.0),
        };
        assert!(
            bv.verify_place(&world, &place_legit, 100_000, &cfg).is_empty(),
            "legit 7.0b place under block_interaction_range=8.0 must not flag"
        );

        let break_legit = BlockBreakInput {
            eye: Vec3::new(0.5, 65.62, -5.0),
            y_rot: 0.0,
            x_rot: 0.0,
            pos: BlockPos::new(0, 65, 2),
            creative: false,
            instant_break: false,
            expected_ticks: 10.0,
            elapsed_ticks: 10,
            tick: 2,
            max_reach: Some(8.0),
        };
        assert!(
            bv.verify_break(&world, &break_legit, 200_000, &cfg).is_empty(),
            "legit 7.0b break under block_interaction_range=8.0 must not flag"
        );

        // 2. Cheat trace: placing/breaking at 9.5 blocks under `block_interaction_range = 8.0` still flags.
        let place_far = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, -7.5),
            tick: 3,
            ..place_legit
        };
        assert!(
            bv.verify_place(&world, &place_far, 300_000, &cfg).contains(CheckKind::Scaffold),
            "9.5b place under block_interaction_range=8.0 must flag Scaffold"
        );

        let break_far = BlockBreakInput {
            eye: Vec3::new(0.5, 65.62, -7.5),
            tick: 4,
            ..break_legit
        };
        assert!(
            bv.verify_break(&world, &break_far, 400_000, &cfg).contains(CheckKind::Nuker),
            "9.5b break under block_interaction_range=8.0 must flag Nuker"
        );
    }

    #[test]
    fn scaffold_tcp_stall_burst_zero_fp_and_extreme_burst_detected() {
        let cfg = BlockConfig::default();
        let world = WallWorld { wall_z: 2 };
        let base = BlockPlaceInput {
            eye: Vec3::new(0.5, 65.62, 0.5),
            y_rot: 0.0,
            x_rot: 10.0,
            clicked_pos: BlockPos::new(0, 65, 2),
            placed_pos: BlockPos::new(0, 65, 1),
            face: 2,
            creative: false,
            tick: 10,
            max_reach: None,
        };

        // 1. Legit side: 5 placements flushed in 1 server tick after a brief TCP stall
        // (while 1-second rolling count is 5 <= max_places_per_sec) must not flag Scaffold.
        let mut bv = BlockVerifier::new();
        for i in 0..5u64 {
            let f = bv.verify_place(&world, &base, 1_000_000 + i * 1_000, &cfg);
            assert!(
                f.is_empty(),
                "5-block TCP stall flush within 1s budget flagged on #{i}: {f:?}"
            );
        }

        // 2. Cheat side: extreme 7-block single-tick burst (> 3 * max_places_per_tick)
        // must still reliably flag Scaffold.
        let mut bv_cheat = BlockVerifier::new();
        let mut caught = false;
        for i in 0..7u64 {
            if bv_cheat
                .verify_place(&world, &base, 2_000_000 + i * 1_000, &cfg)
                .contains(CheckKind::Scaffold)
            {
                caught = true;
            }
        }
        assert!(caught, "7-block single-tick burst must flag Scaffold");
    }

    #[test]
    fn c9_fastbreak_allows_on_ground_flip_on_stop_while_catching_airborne_fastbreak() {
        let cfg = BlockConfig::default();
        let world = WallWorld { wall_z: 2 };
        let pos = BlockPos::new(0, 65, 2);
        let eye = Vec3::new(0.5, 65.62, 0.5);

        // 1. Player mines stone grounded (expected ~5.625 ticks -> per_tick ~0.1778)
        // for ticks 10..=14, then jumps on STOP tick 15 (airborne expected_ticks = 28.125).
        let mut bv = BlockVerifier::new();
        bv.on_dig_start(pos, 10, 1.0 / 5.625, 10, eye);
        for t in 11..=14u64 {
            bv.on_dig_tick(pos, 10, 1.0 / 5.625, t, eye);
        }
        let stop_airborne = BlockBreakInput {
            eye,
            y_rot: 0.0,
            x_rot: 0.0,
            pos,
            creative: false,
            instant_break: false,
            expected_ticks: 28.125, // 5x inflated on STOP tick due to !on_ground
            elapsed_ticks: 5,
            tick: 15,
            max_reach: None,
        };
        let findings = bv.verify_break(&world, &stop_airborne, 1_000_000, &cfg);
        assert!(
            !findings.contains(CheckKind::FastBreak),
            "jumping on STOP tick after grounded dig must NOT false-flag FastBreak: {findings:?}"
        );

        // 2. Genuine airborne FastBreak: airborne from START through STOP at elapsed=5.
        let mut bv_cheat = BlockVerifier::new();
        bv_cheat.on_dig_start(pos, 20, 1.0 / 28.125, 20, eye);
        for t in 21..=24u64 {
            bv_cheat.on_dig_tick(pos, 20, 1.0 / 28.125, t, eye);
        }
        let stop_cheat = BlockBreakInput {
            tick: 25,
            ..stop_airborne
        };
        let cheat_findings = bv_cheat.verify_break(&world, &stop_cheat, 1_500_000, &cfg);
        assert!(
            cheat_findings.contains(CheckKind::FastBreak),
            "airborne FastBreak throughout the entire dig must still flag"
        );
    }

    #[test]
    fn c9_through_wall_allows_corner_peek_and_recent_strafe_while_blocking_solid_wall() {
        struct PillarWorld;
        impl BlockGetter for PillarWorld {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
                // Pillar at (0, 64..=66, 2) + target block at (0, 65, 3).
                if pos.y <= 63
                    || (pos.x == 0 && pos.z == 2 && (64..=66).contains(&pos.y))
                    || pos == BlockPos::new(0, 65, 3)
                {
                    stone
                } else {
                    BlockState::AIR
                }
            }
        }

        let cfg = BlockConfig::default();
        let world = PillarWorld;
        let target = BlockPos::new(0, 65, 3);

        // 1. Corner-peek: eye at x=1.08, z=1.55 can see the +X corner of (0,65,3) past the
        // pillar at (0,65,2), even though the block center (0.5,65.5,3.5) is behind the pillar.
        let mut bv = BlockVerifier::new();
        let peek = BlockBreakInput {
            eye: Vec3::new(1.08, 65.62, 1.55),
            y_rot: 0.0,
            x_rot: 0.0,
            pos: target,
            creative: false,
            instant_break: false,
            expected_ticks: 6.0,
            elapsed_ticks: 6,
            tick: 20,
            max_reach: None,
        };
        assert!(
            !bv.verify_break(&world, &peek, 1_000_000, &cfg).contains(CheckKind::Nuker),
            "peeking a visible block corner around a pillar must not flag wall occlusion"
        );

        // 2. Strafe around corner on STOP tick: clear LOS on ticks 30..=34, stepped behind
        // pillar on tick 35 (STOP).
        let mut bv_strafe = BlockVerifier::new();
        let clear_eye = Vec3::new(1.8, 65.62, 1.5);
        bv_strafe.on_dig_start(target, 30, 0.2, 30, clear_eye);
        for t in 31..=34u64 {
            bv_strafe.on_dig_tick(target, 30, 0.2, t, clear_eye);
        }
        let occluded_stop = BlockBreakInput {
            eye: Vec3::new(0.5, 65.62, 0.5), // directly behind pillar at (0,65,2)
            tick: 35,
            ..peek
        };
        assert!(
            !bv_strafe
                .verify_break(&world, &occluded_stop, 1_500_000, &cfg)
                .contains(CheckKind::Nuker),
            "strafing behind a corner on STOP tick after clear LOS must not flag wall occlusion"
        );

        // 3. Solid wall break with NO LOS during the dig still flags Nuker.
        let wall_world = WallWorld { wall_z: 2 };
        let mut bv_wall = BlockVerifier::new();
        let behind_wall_eye = Vec3::new(0.5, 65.62, 0.5);
        let behind_wall_target = BlockPos::new(0, 65, 4);
        bv_wall.on_dig_start(behind_wall_target, 40, 0.2, 40, behind_wall_eye);
        let wall_stop = BlockBreakInput {
            eye: behind_wall_eye,
            pos: behind_wall_target,
            tick: 45,
            ..peek
        };
        assert!(
            bv_wall
                .verify_break(&wall_world, &wall_stop, 2_000_000, &cfg)
                .contains(CheckKind::Nuker),
            "true through-wall break with no LOS must still flag Nuker"
        );
    }
}
