//! Lag-compensated combat verifier, rotation GCD (AimAssist), and AutoClicker statistics.
//!
//! - [`EntityHistory`]: fixed-size 40-tick (2 s) inline ring buffer per tracked entity (`~2.2 KiB`).
//! - [`CombatVerifier::verify_attack`]: rewinds the target to the RTT-confirmed client view window
//!   and checks Reach, Hitbox expansion, Wall-hit (`mc_physics::clip_blocks`), and Backtrack.
//! - [`CombatVerifier::record_rotation`]: Euclidean GCD sensitivity consistency check on `(dyaw, dpitch)`.
//! - [`CombatVerifier::record_click`]: CPS, variance, and kurtosis statistical AutoClicker check.

use mc_data::math::{Aabb, Vec3};
use mc_physics::aabb::AabbExt;
use mc_physics::clip::{FluidMode, ShapeMode, clip_blocks_dyn};
use mc_physics::BlockGetter;
use mc_rules::mth::{cos, sin};

use crate::config::CombatConfig;
use crate::{CheckKind, Finding, Findings, v_len, v_sub};

/// 2 seconds at 20 TPS.
pub const HISTORY_TICKS: usize = 40;

#[derive(Clone, Copy, Debug)]
pub struct HistoryEntry {
    pub tick: u64,
    pub aabb: Aabb,
}

/// Compact 32-byte ring slot storing AABB coordinates as `f32` offsets relative
/// to [`EntityHistory::origin`] (shrinks 40-tick history from ~2,256 B to ~1,320 B
/// while retaining sub-millimeter precision even at world-border coordinates).
#[derive(Clone, Copy, Debug)]
struct CompactHistoryEntry {
    tick: u64,
    min_dx: f32,
    min_dy: f32,
    min_dz: f32,
    max_dx: f32,
    max_dy: f32,
    max_dz: f32,
}

impl CompactHistoryEntry {
    const ZERO: Self = Self {
        tick: 0,
        min_dx: 0.0,
        min_dy: 0.0,
        min_dz: 0.0,
        max_dx: 0.0,
        max_dy: 0.0,
        max_dz: 0.0,
    };

    #[inline]
    fn from_aabb(tick: u64, aabb: Aabb, origin: [f64; 3]) -> Self {
        Self {
            tick,
            min_dx: (aabb.min_x - origin[0]) as f32,
            min_dy: (aabb.min_y - origin[1]) as f32,
            min_dz: (aabb.min_z - origin[2]) as f32,
            max_dx: (aabb.max_x - origin[0]) as f32,
            max_dy: (aabb.max_y - origin[1]) as f32,
            max_dz: (aabb.max_z - origin[2]) as f32,
        }
    }

    #[inline]
    fn to_entry(self, origin: [f64; 3]) -> HistoryEntry {
        HistoryEntry {
            tick: self.tick,
            aabb: Aabb {
                min_x: origin[0] + self.min_dx as f64,
                min_y: origin[1] + self.min_dy as f64,
                min_z: origin[2] + self.min_dz as f64,
                max_x: origin[0] + self.max_dx as f64,
                max_y: origin[1] + self.max_dy as f64,
                max_z: origin[2] + self.max_dz as f64,
            },
        }
    }
}

/// Rebase threshold (blocks) keeping `f32` relative offsets under `~3e-5` block ULP.
const HISTORY_REBASE_DIST: f64 = 512.0;

/// Fixed-size stack-friendly 40-tick ring buffer of an entity's authoritative AABBs.
#[derive(Clone, Debug)]
pub struct EntityHistory {
    origin: [f64; 3],
    entries: [CompactHistoryEntry; HISTORY_TICKS],
    head: usize,
    len: usize,
}

impl Default for EntityHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityHistory {
    pub const fn new() -> Self {
        Self {
            origin: [0.0; 3],
            entries: [CompactHistoryEntry::ZERO; HISTORY_TICKS],
            head: 0,
            len: 0,
        }
    }

    fn rebase(&mut self, new_origin: [f64; 3]) {
        let sx = (self.origin[0] - new_origin[0]) as f32;
        let sy = (self.origin[1] - new_origin[1]) as f32;
        let sz = (self.origin[2] - new_origin[2]) as f32;
        let start = if self.len < HISTORY_TICKS { 0 } else { self.head };
        for i in 0..self.len {
            let e = &mut self.entries[(start + i) % HISTORY_TICKS];
            e.min_dx += sx;
            e.min_dy += sy;
            e.min_dz += sz;
            e.max_dx += sx;
            e.max_dy += sy;
            e.max_dz += sz;
        }
        self.origin = new_origin;
    }

    /// Record the entity's AABB at `tick`.
    pub fn push(&mut self, tick: u64, aabb: Aabb) {
        if self.len == 0 {
            self.origin = [aabb.min_x, aabb.min_y, aabb.min_z];
        } else if (aabb.min_x - self.origin[0]).abs() > HISTORY_REBASE_DIST
            || (aabb.min_y - self.origin[1]).abs() > HISTORY_REBASE_DIST
            || (aabb.min_z - self.origin[2]).abs() > HISTORY_REBASE_DIST
        {
            self.rebase([aabb.min_x, aabb.min_y, aabb.min_z]);
        }
        self.entries[self.head] = CompactHistoryEntry::from_aabb(tick, aabb, self.origin);
        self.head = (self.head + 1) % HISTORY_TICKS;
        if self.len < HISTORY_TICKS {
            self.len += 1;
        }
    }

    /// Tick of the most recent recorded pose, or `None` if empty.
    pub fn latest_tick(&self) -> Option<u64> {
        if self.len == 0 {
            return None;
        }
        let idx = (self.head + HISTORY_TICKS - 1) % HISTORY_TICKS;
        Some(self.entries[idx].tick)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn latest(&self) -> Option<HistoryEntry> {
        if self.len == 0 {
            None
        } else {
            let idx = (self.head + HISTORY_TICKS - 1) % HISTORY_TICKS;
            Some(self.entries[idx].to_entry(self.origin))
        }
    }

    /// Iterate all recorded entries (oldest to newest).
    pub fn iter(&self) -> impl Iterator<Item = HistoryEntry> + '_ {
        let start = if self.len < HISTORY_TICKS { 0 } else { self.head };
        let origin = self.origin;
        (0..self.len).map(move |i| self.entries[(start + i) % HISTORY_TICKS].to_entry(origin))
    }

    /// Iterate entries inside `[min_tick ..= max_tick]`.
    pub fn in_window(&self, min_tick: u64, max_tick: u64) -> impl Iterator<Item = HistoryEntry> + '_ {
        self.iter().filter(move |e| e.tick >= min_tick && e.tick <= max_tick)
    }
}

/// Inbound attack packet data.
#[derive(Clone, Copy, Debug)]
pub struct AttackCheckInput {
    pub attacker_eye: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub tick: u64,
    pub creative: bool,
    /// Authoritative RTT in microseconds (e.g. `min(pong_rtt_us, tcp_rtt_us)` so PingSpoof
    /// cannot artificially widen the backtrack window!).
    pub rtt_us: u64,
    /// Optional server-authoritative reach override (e.g. `minecraft:entity_interaction_range`
    /// attribute or MC 26.4 piercing weapon `AttackRange`). `None` uses `cfg.survival_reach` /
    /// `cfg.creative_reach`.
    pub max_reach: Option<f64>,
}

/// Summary geometry metrics captured from one lag-compensated melee attack verification.
#[derive(Clone, Copy, Debug)]
pub struct AttackMetrics {
    pub min_dist: f64,
    pub aim_offset_deg: f32,
    pub ray_hit: bool,
    pub unoccluded: bool,
    pub allowed_reach: f64,
}

impl Default for AttackMetrics {
    fn default() -> Self {
        Self {
            min_dist: f64::INFINITY,
            aim_offset_deg: 180.0,
            ray_hit: false,
            unoccluded: false,
            allowed_reach: 3.05,
        }
    }
}

/// Per-attacker combat, aim, and click-timing state.
#[derive(Clone, Debug)]
pub struct CombatVerifier {
    last_y_rot: Option<f32>,
    last_x_rot: Option<f32>,
    /// Recent `dpitch` magnitudes (degrees) for Euclidean GCD estimation.
    pitch_deltas: [f64; 48],
    pitch_head: usize,
    pitch_len: usize,
    rot_bad_streak: u32,
    /// Last click timestamp in microseconds.
    last_click_us: Option<u64>,
    /// Ring buffer of inter-click intervals in milliseconds.
    click_intervals_ms: [f64; 64],
    click_head: usize,
    click_len: usize,
    /// `MH-046` KillAura multi-target & snap-switch tracking.
    last_attack_tick: Option<u64>,
    last_attack_target: Option<i32>,
    last_attack_y_rot: f32,
    last_attack_x_rot: f32,
    same_tick_targets: [i32; 4],
    same_tick_target_count: usize,
    snap_switch_streak: u32,
    last_snap_tick: u64,
}

impl Default for CombatVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CombatVerifier {
    pub const fn new() -> Self {
        Self {
            last_y_rot: None,
            last_x_rot: None,
            pitch_deltas: [0.0; 48],
            pitch_head: 0,
            pitch_len: 0,
            rot_bad_streak: 0,
            last_click_us: None,
            click_intervals_ms: [0.0; 64],
            click_head: 0,
            click_len: 0,
            last_attack_tick: None,
            last_attack_target: None,
            last_attack_y_rot: 0.0,
            last_attack_x_rot: 0.0,
            same_tick_targets: [0; 4],
            same_tick_target_count: 0,
            snap_switch_streak: 0,
            last_snap_tick: 0,
        }
    }

    /// Reset rotation GCD tracking (e.g. on server teleport/respawn) so snapped angles
    /// never pollute pitch-delta samples.
    pub fn reset_rotation(&mut self) {
        self.last_y_rot = None;
        self.last_x_rot = None;
        self.rot_bad_streak = 0;
    }

    /// Update stored rotation without running GCD scoring (used outside combat windows
    /// so entering combat starts with a fresh previous angle).
    pub fn observe_rotation(&mut self, y_rot: f32, x_rot: f32) {
        if y_rot.is_finite() && x_rot.is_finite() {
            self.last_y_rot = Some(y_rot);
            self.last_x_rot = Some(x_rot);
        }
        self.rot_bad_streak = 0;
    }

    /// Whether this player has attacked an entity within the last `window_ticks`.
    pub fn recently_attacked(&self, tick: u64, window_ticks: u64) -> bool {
        self.last_attack_tick
            .is_some_and(|last| tick.saturating_sub(last) <= window_ticks)
    }

    /// Verify an attack against `history` using `mc_physics::clip_blocks` for wall occlusion.
    #[inline(always)]
    pub fn verify_attack<G: BlockGetter>(
        &mut self,
        target: crate::EntityId,
        world: &G,
        attack: &AttackCheckInput,
        history: &EntityHistory,
        cfg: &CombatConfig,
    ) -> Findings {
        self.verify_attack_with_metrics_dyn(target, world, attack, history, cfg).0
    }

    /// Verify an attack against `history` and also return raw lag-compensated raycast metrics
    /// for behavioral telemetry (`beichenmc:anticheat@0.1.0`) and silent reach clamping.
    #[inline(always)]
    pub fn verify_attack_with_metrics<G: BlockGetter>(
        &mut self,
        target: crate::EntityId,
        world: &G,
        attack: &AttackCheckInput,
        history: &EntityHistory,
        cfg: &CombatConfig,
    ) -> (Findings, AttackMetrics) {
        self.verify_attack_with_metrics_dyn(target, world, attack, history, cfg)
    }

    /// Non-generic core of [`Self::verify_attack_with_metrics`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn verify_attack_with_metrics_dyn(
        &mut self,
        target: crate::EntityId,
        world: &dyn BlockGetter,
        attack: &AttackCheckInput,
        history: &EntityHistory,
        cfg: &CombatConfig,
    ) -> (Findings, AttackMetrics) {
        self.verify_attack_with_eyes_dyn(target, world, attack, None, history, cfg)
    }

    /// Variant of [`Self::verify_attack_with_metrics_dyn`] accepting an alternate eye origin
    /// (used on 1-tick crouch/stand pose transitions so neither pose eye height false-flags).
    #[inline(never)]
    pub fn verify_attack_with_eyes_dyn(
        &mut self,
        target: crate::EntityId,
        world: &dyn BlockGetter,
        attack: &AttackCheckInput,
        alt_eye: Option<Vec3>,
        history: &EntityHistory,
        cfg: &CombatConfig,
    ) -> (Findings, AttackMetrics) {
        let mut out = Findings::new();
        let mut metrics = AttackMetrics::default();
        if !attack.attacker_eye.x.is_finite()
            || !attack.attacker_eye.y.is_finite()
            || !attack.attacker_eye.z.is_finite()
            || !attack.y_rot.is_finite()
            || !attack.x_rot.is_finite()
        {
            out.push(Finding {
                check: CheckKind::Hitbox,
                severity: 10.0,
                expected: 0.0,
                actual: 1.0,
                note: "non-finite attacker eye position or rotation",
            });
            return (out, metrics);
        }
        if history.is_empty() {
            return (out, metrics);
        }

        let rtt_ticks = u64::from(((attack.rtt_us + 25_000) / 50_000) as u32);
        let center_tick = attack
            .tick
            .saturating_sub(u64::from(cfg.interp_ticks) + rtt_ticks);
        let slack = u64::from(cfg.ping_slack_ticks);
        let min_tick = center_tick.saturating_sub(slack);
        let max_tick = attack.tick.min(center_tick.saturating_add(slack + 1));

        let base_reach = match attack.max_reach {
            Some(r) if r.is_finite() && r > 0.0 => r,
            _ => {
                if attack.creative {
                    cfg.creative_reach
                } else {
                    cfg.survival_reach
                }
            }
        };
        let allowed_reach = base_reach + cfg.reach_slack;
        metrics.allowed_reach = allowed_reach;

        let look = view_vector(attack.x_rot, attack.y_rot);
        let ray_len = (allowed_reach + 2.0).max(8.0);

        let eval_eye = |eye: Vec3| -> (f64, f32, bool, bool, bool, f64) {
            let ray_end = Vec3::new(
                eye.x + look.x * ray_len,
                eye.y + look.y * ray_len,
                eye.z + look.z * ray_len,
            );

            let mut window_count = 0usize;
            let mut min_dist = f64::INFINITY;
            let mut min_aim_deg = 180.0_f32;
            let mut any_ray_hit = false;
            let mut any_unoccluded_hit = false;
            let mut any_in_reach = false;
            let mut best_wall_occ = 0.0_f64;

            let eval_entry = |entry: HistoryEntry| -> (f64, f32, bool, bool, f64) {
                let expanded = entry.aabb.inflated_uniform(cfg.hitbox_expand);
                let box_dist = expanded.distance_to_sqr(eye).sqrt();
                let to_center = v_sub(expanded.center(), eye);
                let to_len = v_len(to_center);
                let (aim_dot, aim_deg) = if to_len > 1.0e-5 {
                    let dot = ((to_center.x * look.x + to_center.y * look.y + to_center.z * look.z)
                        / to_len)
                        .clamp(-1.0, 1.0);
                    (dot, dot.acos().to_degrees() as f32)
                } else {
                    (1.0, 0.0)
                };
                if expanded.contains_point(eye) {
                    return (0.0, 0.0, true, true, 0.0);
                }
                let hit_pt = expanded.clip(eye, ray_end).map(|(p, _)| p);
                let ray_hit = hit_pt.is_some()
                    || (cfg.is_touch_input && aim_dot >= cfg.touch_hit_angle_min_dot);
                let dist = hit_pt.map_or(box_dist, |p| v_len(v_sub(p, eye)));
                let target_pt = hit_pt.unwrap_or_else(|| expanded.center());

                let block_hit = clip_blocks_dyn(
                    eye,
                    target_pt,
                    world,
                    ShapeMode::Collider,
                    FluidMode::None,
                );
                let mut occluded_by = 0.0;
                let unoccluded = match block_hit {
                    None => true,
                    Some(bh) => {
                        let bdist = v_len(v_sub(bh.location, eye));
                        if bdist + cfg.wall_tolerance < dist {
                            occluded_by = dist - bdist;
                            false
                        } else {
                            true
                        }
                    }
                };
                (dist, aim_deg, ray_hit, unoccluded, occluded_by)
            };

            let mut prev_in_window: Option<HistoryEntry> = None;
            for entry in history.in_window(min_tick, max_tick) {
                window_count += 1;
                let (dist, aim_deg, ray_hit, unoccluded, occ) = eval_entry(entry);
                if dist < min_dist {
                    min_dist = dist;
                }
                if aim_deg < min_aim_deg {
                    min_aim_deg = aim_deg;
                }
                if dist <= allowed_reach {
                    any_in_reach = true;
                }
                if ray_hit {
                    any_ray_hit = true;
                    if unoccluded && dist <= allowed_reach {
                        any_unoccluded_hit = true;
                    }
                }
                if !unoccluded {
                    best_wall_occ = best_wall_occ.max(occ);
                }
                // Account for vanilla 3-tick client entity interpolation between consecutive
                // recorded server ticks (only for smooth motion, never across teleports).
                if let Some(prev) = prev_in_window
                    && entry.tick.saturating_sub(prev.tick) <= 2
                {
                    let step = v_len(v_sub(entry.aabb.center(), prev.aabb.center()));
                    if step > 1.0e-3 && step <= 3.0 {
                        let swept = Aabb::new(
                            prev.aabb.min_x.min(entry.aabb.min_x),
                            prev.aabb.min_y.min(entry.aabb.min_y),
                            prev.aabb.min_z.min(entry.aabb.min_z),
                            prev.aabb.max_x.max(entry.aabb.max_x),
                            prev.aabb.max_y.max(entry.aabb.max_y),
                            prev.aabb.max_z.max(entry.aabb.max_z),
                        );
                        let (sdist, saim, sray, sunocc, socc) = eval_entry(HistoryEntry {
                            tick: entry.tick,
                            aabb: swept,
                        });
                        if sdist < min_dist {
                            min_dist = sdist;
                        }
                        if saim < min_aim_deg {
                            min_aim_deg = saim;
                        }
                        if sdist <= allowed_reach {
                            any_in_reach = true;
                        }
                        if sray {
                            any_ray_hit = true;
                            if sunocc && sdist <= allowed_reach {
                                any_unoccluded_hit = true;
                            }
                        }
                        if !sunocc {
                            best_wall_occ = best_wall_occ.max(socc);
                        }
                    }
                }
                prev_in_window = Some(entry);
            }

            // If the history doesn't overlap the rewind window (e.g., entity just spawned), fall back to latest.
            if window_count == 0
                && let Some(latest) = history.latest()
            {
                let (dist, aim_deg, ray_hit, unoccluded, occ) = eval_entry(latest);
                min_dist = dist;
                min_aim_deg = aim_deg;
                any_in_reach = dist <= allowed_reach;
                any_ray_hit = ray_hit;
                any_unoccluded_hit = ray_hit && unoccluded && dist <= allowed_reach;
                best_wall_occ = occ;
            }
            (min_dist, min_aim_deg, any_ray_hit, any_unoccluded_hit, any_in_reach, best_wall_occ)
        };

        let mut chosen_eye = attack.attacker_eye;
        let (mut min_dist, mut min_aim_deg, mut any_ray_hit, mut any_unoccluded_hit, mut any_in_reach, mut best_wall_occ) =
            eval_eye(attack.attacker_eye);
        if !any_unoccluded_hit
            && let Some(alt) = alt_eye
            && alt.x.is_finite()
            && alt.y.is_finite()
            && alt.z.is_finite()
        {
            let alt_res = eval_eye(alt);
            if alt_res.3 {
                (min_dist, min_aim_deg, any_ray_hit, any_unoccluded_hit, any_in_reach, best_wall_occ) = alt_res;
                chosen_eye = alt;
            }
        }
        metrics.min_dist = min_dist;
        metrics.aim_offset_deg = min_aim_deg;
        metrics.ray_hit = any_ray_hit;
        metrics.unoccluded = any_unoccluded_hit;

        // 1. Reach check.
        if min_dist.is_finite() && min_dist > allowed_reach {
            out.push(Finding {
                check: CheckKind::Reach,
                severity: ((min_dist - allowed_reach) / 0.25).clamp(1.0, 10.0),
                expected: allowed_reach,
                actual: min_dist,
                note: "attack distance exceeds lag-compensated interaction reach",
            });
        }

        // 2. Backtrack check: if RTT-window failed reach or ray, check if an older tick (> window)
        // matches cleanly while the RTT window missed.
        let mut backtrack_flagged = false;
        if !any_unoccluded_hit {
            let ray_end = Vec3::new(
                chosen_eye.x + look.x * ray_len,
                chosen_eye.y + look.y * ray_len,
                chosen_eye.z + look.z * ray_len,
            );
            let mut matched_stale = false;
            for entry in history.iter() {
                if entry.tick < min_tick {
                    let expanded = entry.aabb.inflated_uniform(cfg.hitbox_expand);
                    if expanded.contains_point(chosen_eye) {
                        matched_stale = true;
                        break;
                    }
                    let box_dist = expanded.distance_to_sqr(chosen_eye).sqrt();
                    let to_center = v_sub(expanded.center(), chosen_eye);
                    let to_len = v_len(to_center);
                    let aim_dot = if to_len > 1.0e-5 {
                        ((to_center.x * look.x + to_center.y * look.y + to_center.z * look.z)
                            / to_len)
                            .clamp(-1.0, 1.0)
                    } else {
                        1.0
                    };
                    let hit_pt = expanded.clip(chosen_eye, ray_end).map(|(p, _)| p);
                    let ray_hit = hit_pt.is_some()
                        || (cfg.is_touch_input && aim_dot >= cfg.touch_hit_angle_min_dot);
                    let dist = hit_pt.map_or(box_dist, |p| v_len(v_sub(p, chosen_eye)));
                    let target_pt = hit_pt.unwrap_or_else(|| expanded.center());
                    let unoccluded = match clip_blocks_dyn(
                        chosen_eye,
                        target_pt,
                        world,
                        ShapeMode::Collider,
                        FluidMode::None,
                    ) {
                        None => true,
                        Some(bh) => v_len(v_sub(bh.location, chosen_eye)) + cfg.wall_tolerance >= dist,
                    };
                    if ray_hit && unoccluded && dist <= allowed_reach {
                        matched_stale = true;
                        break;
                    }
                }
            }
            if matched_stale {
                backtrack_flagged = true;
                out.push(Finding {
                    check: CheckKind::Backtrack,
                    severity: 2.0,
                    expected: min_tick as f64,
                    actual: attack.tick as f64,
                    note: "hit only aligns with stale entity position outside RTT window",
                });
            }
        }

        // 3. Hitbox expansion check (within reach, but ray misses the inflated hitbox across the window).
        // Skip when Backtrack already explained the miss via a stale tick alignment.
        if any_in_reach && !any_ray_hit && !backtrack_flagged {
            out.push(Finding {
                check: CheckKind::Hitbox,
                severity: 2.5,
                expected: cfg.hitbox_expand,
                actual: min_dist,
                note: "attack ray misses lag-compensated entity hitbox",
            });
        }

        // 4. Wall-hit check (ray hits solid block before reaching target across all window frames).
        if any_ray_hit && !any_unoccluded_hit && best_wall_occ > cfg.wall_tolerance {
            out.push(Finding {
                check: CheckKind::WallHit,
                severity: (best_wall_occ / cfg.wall_tolerance).clamp(1.0, 10.0),
                expected: 0.0,
                actual: best_wall_occ,
                note: "solid block occlusion along combat ray",
            });
        }

        // 5. KillAura multi-target & instant 90-180 deg target-switch snap check (`MH-046`).
        let tid = target.0;
        if self.last_attack_tick == Some(attack.tick) {
            let seen = self.same_tick_targets[..self.same_tick_target_count.min(4)].contains(&tid);
            if !seen {
                if self.same_tick_target_count < self.same_tick_targets.len() {
                    self.same_tick_targets[self.same_tick_target_count] = tid;
                }
                self.same_tick_target_count += 1;
                if self.same_tick_target_count >= 2 {
                    out.push(Finding {
                        check: CheckKind::KillAura,
                        severity: (self.same_tick_target_count as f64 * 2.5).clamp(3.0, 10.0),
                        expected: 1.0,
                        actual: self.same_tick_target_count as f64,
                        note: "attacked multiple distinct targets in one tick (killaura)",
                    });
                }
            }
        } else {
            self.same_tick_targets[0] = tid;
            self.same_tick_target_count = 1;
        }

        if let (Some(prev_t), Some(prev_tick)) = (self.last_attack_target, self.last_attack_tick) {
            if prev_t != tid {
                let dt_ticks = attack.tick.saturating_sub(prev_tick);
                let dyaw = f64::from(wrap_180_f32(attack.y_rot - self.last_attack_y_rot)).abs();
                let dpitch = f64::from(attack.x_rot - self.last_attack_x_rot).abs();
                let ang = (dyaw * dyaw + dpitch * dpitch).sqrt();
                if dt_ticks <= 2 && ang >= cfg.killaura_snap_deg {
                    if attack.tick.saturating_sub(self.last_snap_tick) > 40 {
                        self.snap_switch_streak = 0;
                    }
                    self.snap_switch_streak = self.snap_switch_streak.saturating_add(1);
                    self.last_snap_tick = attack.tick;
                    if (dt_ticks <= 1 && ang >= 135.0)
                        || self.snap_switch_streak >= cfg.killaura_snap_streak
                    {
                        out.push(Finding {
                            check: CheckKind::KillAura,
                            severity: (ang / 45.0).clamp(2.5, 10.0),
                            expected: cfg.killaura_snap_deg,
                            actual: ang,
                            note: "instant large-angle target-switch snap (killaura)",
                        });
                    }
                } else if attack.tick.saturating_sub(self.last_snap_tick) > 40 {
                    self.snap_switch_streak = 0;
                }
            } else if attack.tick.saturating_sub(self.last_snap_tick) > 40 {
                self.snap_switch_streak = 0;
            }
        }
        self.last_attack_tick = Some(attack.tick);
        self.last_attack_target = Some(tid);
        self.last_attack_y_rot = attack.y_rot;
        self.last_attack_x_rot = attack.x_rot;

        (out, metrics)
    }

    /// Feed a client rotation `(y_rot, x_rot)` and check mouse-sensitivity GCD consistency.
    ///
    /// Vanilla clients quantize pitch deltas to integer multiples of `(0.6*sens + 0.2)^3 * 1.2`.
    /// Smooth AimAssist interpolation breaks that GCD and drops the estimated step below
    /// `cfg.rotation_min_step`.
    pub fn record_rotation(&mut self, y_rot: f32, x_rot: f32, cfg: &CombatConfig) -> Option<Finding> {
        if !y_rot.is_finite() || !x_rot.is_finite() {
            return Some(Finding {
                check: CheckKind::AimAssist,
                severity: 10.0,
                expected: 0.0,
                actual: 0.0,
                note: "non-finite client rotation",
            });
        }
        let (Some(py), Some(px)) = (self.last_y_rot, self.last_x_rot) else {
            self.last_y_rot = Some(y_rot);
            self.last_x_rot = Some(x_rot);
            return None;
        };
        let dyaw = wrap_180(y_rot - py).abs() as f64;
        let dpitch = (x_rot - px).abs() as f64;
        self.last_y_rot = Some(y_rot);
        self.last_x_rot = Some(x_rot);

        // Ignore idle frames and huge >25 deg flicks (snap / respawn).
        if dpitch < 1.0e-5 || dpitch > 25.0 || dyaw > 45.0 {
            return None;
        }
        // Pitch clamp near +-90 breaks normal quantization.
        if x_rot.abs() > 89.5 {
            return None;
        }

        self.pitch_deltas[self.pitch_head] = dpitch;
        self.pitch_head = (self.pitch_head + 1) % self.pitch_deltas.len();
        if self.pitch_len < self.pitch_deltas.len() {
            self.pitch_len += 1;
        }

        if self.pitch_len < cfg.rotation_min_samples {
            return None;
        }

        let n = self.pitch_len;
        let mut gcds = [0.0_f64; 47];
        let mut gcount = 0usize;
        for i in 1..n {
            let a = self.pitch_deltas[(self.pitch_head + self.pitch_deltas.len() - i) % self.pitch_deltas.len()];
            let b = self.pitch_deltas[(self.pitch_head + self.pitch_deltas.len() - i - 1) % self.pitch_deltas.len()];
            let g = float_gcd(a, b, cfg.rotation_eps, 12);
            gcds[gcount] = g;
            gcount += 1;
        }

        // Median GCD across recent pairs is resilient to occasional single-frame f32 rounding.
        gcds[..gcount].sort_by(|a, b| a.total_cmp(b));
        let median_gcd = gcds[gcount / 2];

        if median_gcd < cfg.rotation_min_step {
            self.rot_bad_streak += 1;
            if self.rot_bad_streak >= 8 {
                return Some(Finding {
                    check: CheckKind::AimAssist,
                    severity: (cfg.rotation_min_step / median_gcd.max(1e-6)).clamp(1.0, 10.0),
                    expected: cfg.rotation_min_step,
                    actual: median_gcd,
                    note: "rotation pitch deltas violate vanilla mouse sensitivity GCD",
                });
            }
        } else {
            self.rot_bad_streak = self.rot_bad_streak.saturating_sub(1);
        }
        None
    }

    /// Feed a left-click timestamp in microseconds and run AutoClicker CPS / variance / kurtosis checks.
    pub fn record_click(&mut self, ts_us: u64, cfg: &CombatConfig) -> Option<Finding> {
        let Some(prev) = self.last_click_us else {
            self.last_click_us = Some(ts_us);
            return None;
        };
        self.last_click_us = Some(ts_us);
        let dt_us = ts_us.saturating_sub(prev);
        // Ignore idle pauses (> 600 ms) or duplicate-tick 0 ms packets.
        if !(1_000..=600_000).contains(&dt_us) {
            return None;
        }
        let dt_ms = dt_us as f64 / 1_000.0;

        let cap = cfg.click_window.min(self.click_intervals_ms.len()).max(8);
        self.click_intervals_ms[self.click_head] = dt_ms;
        self.click_head = (self.click_head + 1) % cap;
        if self.click_len < cap {
            self.click_len += 1;
        }

        if self.click_len < cap {
            return None;
        }

        let n = self.click_len as f64;
        let mean = self.click_intervals_ms[..self.click_len].iter().sum::<f64>() / n;
        if mean <= 0.0 {
            return None;
        }
        let cps = 1_000.0 / mean;
        let var = self.click_intervals_ms[..self.click_len]
            .iter()
            .map(|&x| (x - mean) * (x - mean))
            .sum::<f64>()
            / n;
        let std_ms = var.sqrt();

        if cps > cfg.max_cps {
            return Some(Finding {
                check: CheckKind::AutoClicker,
                severity: (cps / cfg.max_cps).clamp(1.0, 10.0),
                expected: cfg.max_cps,
                actual: cps,
                note: "click rate exceeds maximum CPS threshold",
            });
        }

        if cps >= 8.0 && std_ms < cfg.min_click_std_ms {
            return Some(Finding {
                check: CheckKind::AutoClicker,
                severity: (cfg.min_click_std_ms / std_ms.max(0.1)).clamp(1.0, 10.0),
                expected: cfg.min_click_std_ms,
                actual: std_ms,
                note: "click intervals exhibit robotic zero-variance cadence",
            });
        }

        // Kurtosis: E[(X - mu)^4] / sigma^4.
        // Uniform random jitter has kurtosis ~ 1.8; human clicking is leptokurtic (>= 2.5 - 5.0).
        if var > 1e-6 && cps >= 10.0 && std_ms < cfg.uniform_click_std_ms {
            let m4 = self.click_intervals_ms[..self.click_len]
                .iter()
                .map(|&x| {
                    let d = x - mean;
                    d * d * d * d
                })
                .sum::<f64>()
                / n;
            let kurtosis = m4 / (var * var);
            if kurtosis < cfg.click_kurtosis_max {
                return Some(Finding {
                    check: CheckKind::AutoClicker,
                    severity: (cfg.click_kurtosis_max / kurtosis.max(0.5)).clamp(1.0, 10.0),
                    expected: cfg.click_kurtosis_max,
                    actual: kurtosis,
                    note: "uniform low-kurtosis click randomization profile",
                });
            }
        }

        None
    }
}

#[inline]
pub(crate) fn view_vector(x_rot: f32, y_rot: f32) -> Vec3 {
    let f = x_rot * 0.017_453_292_f32;
    let g = -y_rot * 0.017_453_292_f32;
    let h = f64::from(cos(f64::from(g)));
    let i = f64::from(sin(f64::from(g)));
    let j = f64::from(cos(f64::from(f)));
    let k = f64::from(sin(f64::from(f)));
    Vec3::new(i * j, -k, h * j)
}

#[inline]
fn wrap_180(mut deg: f32) -> f32 {
    deg %= 360.0;
    if deg >= 180.0 { deg -= 360.0; }
    if deg < -180.0 { deg += 360.0; }
    deg
}

#[inline]
fn float_gcd(mut a: f64, mut b: f64, eps: f64, max_iters: usize) -> f64 {
    if a < b {
        core::mem::swap(&mut a, &mut b);
    }
    for _ in 0..max_iters {
        if b <= eps {
            return a;
        }
        a %= b;
        if a < b {
            core::mem::swap(&mut a, &mut b);
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::{BlockState, state_from_name_and_props};
    use mc_data::math::BlockPos;

    struct WallWorld(Option<(BlockPos, BlockState)>);
    impl BlockGetter for WallWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            match self.0 {
                Some((p, s)) if p == pos => s,
                _ => BlockState::AIR,
            }
        }
    }

    fn player_box(x: f64, y: f64, z: f64) -> Aabb {
        Aabb::new(x - 0.3, y, z - 0.3, x + 0.3, y + 1.8, z + 0.3)
    }

    #[test]
    fn legit_combat_with_lag_compensation_zero_false_positives() {
        let cfg = CombatConfig::default();
        let world = WallWorld(None);
        let mut verifier = CombatVerifier::new();
        let mut hist = EntityHistory::new();
        // Target runs away along +Z at 0.25 blocks/tick; attacker has 150ms RTT (3 ticks) + 3 interp = 6 ticks lag.
        for t in 1..=30u64 {
            hist.push(t, player_box(0.5, 64.0, 2.0 + t as f64 * 0.25));
        }
        // At tick 30, target is at z=9.5, but attacker with 150ms RTT sees tick 24 (z=8.0), distance 2.5b from z=5.5!
        let attack = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.62, 5.5),
            y_rot: 0.0, // looking +Z
            x_rot: 0.0,
            tick: 30,
            creative: false,
            rtt_us: 150_000,
            max_reach: None,
        };
        let f = verifier.verify_attack(crate::EntityId(1), &world, &attack, &hist, &cfg);
        assert!(f.is_empty(), "lag-compensated legit hit flagged: {f:?}");
    }

    #[test]
    fn detects_reach_3_6_wallhit_hitbox_and_backtrack() {
        let cfg = CombatConfig::default();
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let empty = WallWorld(None);
        let mut verifier = CombatVerifier::new();

        // 1. Reach 3.6b
        let mut hist = EntityHistory::new();
        hist.push(10, player_box(0.5, 64.0, 4.5)); // edge at z = 4.2, +0.1 expand = 4.1; eye at z = 0.5 -> dist = 3.6
        let atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 15,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let f = verifier.verify_attack(crate::EntityId(1), &empty, &atk, &hist, &cfg);
        assert!(f.contains(CheckKind::Reach), "3.6b Reach not detected: {f:?}");

        // 2. Wall-hit
        let wall = WallWorld(Some((BlockPos::new(0, 65, 2), stone)));
        let mut hist_wall = EntityHistory::new();
        hist_wall.push(10, player_box(0.5, 64.0, 3.3));
        let atk_wall = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.5, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let fw = verifier.verify_attack(crate::EntityId(1), &wall, &atk_wall, &hist_wall, &cfg);
        assert!(fw.contains(CheckKind::WallHit), "Wall-hit not detected: {fw:?}");

        // 3. Hitbox expansion (aiming 45 deg off-target at 2b)
        let mut hist_hb = EntityHistory::new();
        hist_hb.push(10, player_box(0.5, 64.0, 2.5));
        let atk_hb = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: 45.0,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let fhb = verifier.verify_attack(crate::EntityId(1), &empty, &atk_hb, &hist_hb, &cfg);
        assert!(fhb.contains(CheckKind::Hitbox), "Hitbox expansion not detected: {fhb:?}");

        // 4. Backtrack (hitting tick 2 position when RTT window is ticks 24..=28 and target moved far away)
        let mut hist_bt = EntityHistory::new();
        for t in 1..=30u64 {
            let z = if t <= 5 { 2.5 } else { 8.5 };
            hist_bt.push(t, player_box(0.5, 64.0, z));
        }
        let atk_bt = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 30,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let fbt = verifier.verify_attack(crate::EntityId(1), &empty, &atk_bt, &hist_bt, &cfg);
        assert!(fbt.contains(CheckKind::Backtrack), "Backtrack not detected: {fbt:?}");
    }

    #[test]
    fn rotation_gcd_distinguishes_legit_from_aimassist() {
        let cfg = CombatConfig::default();
        // Legit sensitivity 100% -> f = 0.6*0.5 + 0.2 = 0.5 -> step = 0.5^3 * 1.2 = 0.15 deg
        let step = 0.15_f32;
        let mut legit = CombatVerifier::new();
        let mut x = 0.0_f32;
        let mut y = 0.0_f32;
        for i in 1..=40 {
            y += step * ((i % 5) as f32 + 1.0);
            x = (x + step * (((i * 3) % 4) as f32 + 1.0)).clamp(-80.0, 80.0);
            if x.abs() > 75.0 { x = -10.0; }
            assert!(legit.record_rotation(y, x, &cfg).is_none(), "legit GCD flagged at {i}");
        }

        // Smooth AimAssist: irrational / continuous fractional deltas (no common mouse step)
        let mut cheat = CombatVerifier::new();
        let mut flagged = false;
        let mut cy = 0.0_f32;
        let mut cx = 0.0_f32;
        for i in 1..=40 {
            cy += 0.73129 + (i as f32 * 0.0137);
            cx += 0.11371 + ((i as f32 * 0.17).sin() * 0.031);
            if let Some(f) = cheat.record_rotation(cy, cx, &cfg) {
                assert_eq!(f.check, CheckKind::AimAssist);
                flagged = true;
            }
        }
        assert!(flagged, "AimAssist smooth rotation not detected");
    }

    #[test]
    fn autoclicker_distinguishes_human_from_robotic_and_uniform_bot() {
        let cfg = CombatConfig::default();
        // Human clicking: ~10 CPS (100ms mean) with skewed tail (kurtosis > 3, std ~18ms)
        let mut human = CombatVerifier::new();
        let mut ts = 1_000_000_u64;
        let pattern_ms = [92, 96, 88, 105, 91, 95, 145, 93, 97, 89, 102, 160, 94, 90, 98, 110, 92, 95, 175, 87];
        for i in 0..45 {
            ts += pattern_ms[i % pattern_ms.len()] * 1_000;
            assert!(human.record_click(ts, &cfg).is_none(), "human clicking flagged");
        }

        // Robotic 15 CPS (constant 66.6ms)
        let mut bot = CombatVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_robotic = false;
        for _ in 0..45 {
            ts += 66_666;
            if let Some(f) = bot.record_click(ts, &cfg) {
                assert_eq!(f.check, CheckKind::AutoClicker);
                caught_robotic = true;
            }
        }
        assert!(caught_robotic, "robotic autoclicker not detected");

        // Uniformly randomized 14 CPS (60..84ms flat uniform -> kurtosis ~1.8, std ~7.5ms)
        let mut ubot = CombatVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_uniform = false;
        for i in 0..45 {
            let ms = 60 + ((i * 7) % 25) as u64;
            ts += ms * 1_000;
            if let Some(f) = ubot.record_click(ts, &cfg) {
                assert_eq!(f.check, CheckKind::AutoClicker);
                caught_uniform = true;
            }
        }
        assert!(caught_uniform, "uniform-jitter autoclicker not detected");
    }

    #[test]
    fn non_finite_attack_and_rotation_rejected_without_poisoning() {
        let cfg = CombatConfig::default();
        let empty = WallWorld(None);
        let mut verifier = CombatVerifier::new();
        let mut hist = EntityHistory::new();
        hist.push(10, player_box(0.5, 64.0, 2.5));

        let nan_atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: f32::NAN,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let f = verifier.verify_attack(crate::EntityId(1), &empty, &nan_atk, &hist, &cfg);
        assert!(f.contains(CheckKind::Hitbox), "NaN attack rotation bypassed check");

        assert!(verifier.record_rotation(f32::NAN, 10.0, &cfg).is_some());
        assert!(verifier.record_rotation(0.0, f32::INFINITY, &cfg).is_some());
        // Legit rotations afterward still work cleanly without NaN poisoning.
        assert!(verifier.record_rotation(1.5, 1.5, &cfg).is_none());
    }

    #[test]
    fn swept_interp_prevents_strafe_hitbox_fp_and_no_backtrack_double_flag() {
        let cfg = CombatConfig::default();
        let empty = WallWorld(None);
        let mut verifier = CombatVerifier::new();

        // 1. Target strafes rapidly from x=-0.8 (tick 25) to x=+0.8 (tick 26); client hits midpoint x=0.0.
        let mut hist = EntityHistory::new();
        hist.push(25, player_box(-0.8, 64.0, 2.5));
        hist.push(26, player_box(0.8, 64.0, 2.5));
        let atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.0, 65.5, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 30,
            creative: false,
            rtt_us: 100_000,
            max_reach: None,
        };
        let f = verifier.verify_attack(crate::EntityId(1), &empty, &atk, &hist, &cfg);
        assert!(f.is_empty(), "midpoint interpolated strafe hit false-flagged: {f:?}");

        // 2. Backtrack hit must NOT also emit a duplicate Hitbox finding.
        let mut hist_bt = EntityHistory::new();
        for t in 1..=30u64 {
            let x = if t <= 5 { 0.0 } else { 2.0 };
            hist_bt.push(t, player_box(x, 64.0, 2.5));
        }
        let fbt = verifier.verify_attack(crate::EntityId(2), &empty, &atk, &hist_bt, &cfg);
        assert!(fbt.contains(CheckKind::Backtrack), "expected Backtrack: {fbt:?}");
        assert!(!fbt.contains(CheckKind::Hitbox), "Backtrack should not double-flag Hitbox: {fbt:?}");
    }

    #[test]
    fn bedrock_touch_input_relaxes_hit_angle_to_0_85_while_non_touch_stays_strict() {
        let empty = WallWorld(None);
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let wall = WallWorld(Some((BlockPos::new(0, 65, 2), stone)));

        // Target center at (0.5, 64.9, 2.5); attacker eye at (0.5, 64.9, 0.5) -> +Z axis.
        // Yaw = acos(0.87) = 29.54 deg -> dot = 0.87 (misses expanded hitbox ray, inside 0.85 touch cone).
        let mut hist = EntityHistory::new();
        hist.push(10, player_box(0.5, 64.0, 2.5));
        let yaw_dot_087 = 0.87_f64.acos().to_degrees() as f32;
        let atk_087 = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 64.9, 0.5),
            y_rot: yaw_dot_087,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };

        // 1. Bedrock Touch input (`is_touch_input = true`) allows dot = 0.87.
        let mut touch_cfg = CombatConfig::default();
        touch_cfg.reach_slack = 0.35;
        touch_cfg.hitbox_expand = 0.20;
        touch_cfg.is_touch_input = true;
        let mut v_touch = CombatVerifier::new();
        let ft = v_touch.verify_attack(crate::EntityId(1), &empty, &atk_087, &hist, &touch_cfg);
        assert!(ft.is_empty(), "Bedrock touch hit at dot=0.87 must be allowed: {ft:?}");

        // 2. Non-touch (Bedrock Mouse/KB or Java) flags the exact same dot = 0.87 hit as Hitbox.
        let mut mouse_cfg = touch_cfg.clone();
        mouse_cfg.is_touch_input = false;
        let mut v_mouse = CombatVerifier::new();
        let fm = v_mouse.verify_attack(crate::EntityId(1), &empty, &atk_087, &hist, &mouse_cfg);
        assert!(
            fm.contains(CheckKind::Hitbox),
            "Non-touch hit at dot=0.87 must still flag Hitbox: {fm:?}"
        );

        // 3. Even for Touch input, severe off-angle hit (dot = 0.70 < 0.85) still flags Hitbox.
        let atk_070 = AttackCheckInput {
            y_rot: 0.70_f64.acos().to_degrees() as f32,
            ..atk_087
        };
        let f_wide = v_touch.verify_attack(crate::EntityId(1), &empty, &atk_070, &hist, &touch_cfg);
        assert!(
            f_wide.contains(CheckKind::Hitbox),
            "Bedrock touch hit at dot=0.70 (<0.85) must still flag Hitbox: {f_wide:?}"
        );

        // 4. Touch input hitting through a solid wall at dot = 0.87 still flags WallHit.
        let mut hist_wall = EntityHistory::new();
        hist_wall.push(10, player_box(0.5, 64.0, 3.3));
        let atk_wall = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.5, 0.5),
            y_rot: yaw_dot_087,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: None,
        };
        let fw = v_touch.verify_attack(crate::EntityId(1), &wall, &atk_wall, &hist_wall, &touch_cfg);
        assert!(
            fw.contains(CheckKind::WallHit),
            "Bedrock touch attack through solid wall must still flag WallHit: {fw:?}"
        );
    }

    #[test]
    fn custom_entity_interaction_range_and_spear_reach_zero_fp_and_cheat_detected() {
        let cfg = CombatConfig::default();
        let empty = WallWorld(None);
        let mut verifier = CombatVerifier::new();

        // 1. Legit MC 26.4 spear hit at 4.3 blocks (within 4.5 spear AttackRange).
        let mut hist_spear = EntityHistory::new();
        hist_spear.push(10, player_box(0.5, 64.0, 5.2)); // edge at z=4.9, +0.1 expand = 4.8; eye at z=0.5 -> dist = 4.3
        let spear_atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 14,
            creative: false,
            rtt_us: 50_000,
            max_reach: Some(4.5),
        };
        let f_spear = verifier.verify_attack(crate::EntityId(1), &empty, &spear_atk, &hist_spear, &cfg);
        assert!(f_spear.is_empty(), "legit 4.3b spear hit flagged: {f_spear:?}");

        // 2. Legit custom attribute entity_interaction_range = 10.0 at 9.2 blocks (tests ray_len > 8.0!).
        let mut hist_long = EntityHistory::new();
        hist_long.push(20, player_box(0.5, 64.0, 10.1)); // edge 9.8, +0.1 = 9.7; eye 0.5 -> dist = 9.2
        let long_atk = AttackCheckInput {
            attacker_eye: Vec3::new(0.5, 65.0, 0.5),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 24,
            creative: false,
            rtt_us: 50_000,
            max_reach: Some(10.0),
        };
        let f_long = verifier.verify_attack(crate::EntityId(2), &empty, &long_atk, &hist_long, &cfg);
        assert!(f_long.is_empty(), "legit 9.2b custom interaction range hit flagged: {f_long:?}");

        // 3. Cheat trace: hitting at 5.4 blocks with a 4.5 spear still flags Reach.
        let mut hist_far = EntityHistory::new();
        hist_far.push(30, player_box(0.5, 64.0, 6.3)); // edge 6.0, +0.1 = 5.9; eye 0.5 -> dist = 5.4
        let far_spear = AttackCheckInput {
            tick: 34,
            ..spear_atk
        };
        let f_far = verifier.verify_attack(crate::EntityId(3), &empty, &far_spear, &hist_far, &cfg);
        assert!(f_far.contains(CheckKind::Reach), "5.4b hit with 4.5b spear must flag Reach: {f_far:?}");
    }
}

#[inline]
fn wrap_180_f32(mut deg: f32) -> f32 {
    deg %= 360.0;
    if deg >= 180.0 {
        deg -= 360.0;
    }
    if deg < -180.0 {
        deg += 360.0;
    }
    deg
}

#[cfg(test)]
mod killaura_tests {
    use super::*;
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;

    struct EmptyWorld;
    impl BlockGetter for EmptyWorld {
        fn block_state(&self, _pos: BlockPos) -> BlockState {
            BlockState::AIR
        }
    }

    #[test]
    fn killaura_flags_multi_target_same_tick_and_instant_180_snap() {
        let cfg = CombatConfig::default();
        let mut hist_a = EntityHistory::new();
        let mut hist_b = EntityHistory::new();
        for t in 1..=20 {
            hist_a.push(t, Aabb::new(-0.3, 64.0, 2.0, 0.3, 65.8, 2.6));
            hist_b.push(t, Aabb::new(-0.3, 64.0, -2.6, 0.3, 65.8, -2.0));
        }

        // 1. Multi-target same tick -> KillAura.
        let mut v = CombatVerifier::new();
        let atk_a = AttackCheckInput {
            attacker_eye: Vec3::new(0.0, 65.62, 0.0),
            y_rot: 0.0,
            x_rot: 0.0,
            tick: 20,
            creative: false,
            rtt_us: 20_000,
            max_reach: None,
        };
        assert!(v.verify_attack(crate::EntityId(1), &EmptyWorld, &atk_a, &hist_a, &cfg).is_empty());
        let atk_b = AttackCheckInput { y_rot: 180.0, ..atk_a };
        assert!(
            v.verify_attack(crate::EntityId(2), &EmptyWorld, &atk_b, &hist_b, &cfg)
                .contains(CheckKind::KillAura)
        );

        // 2. Instant 180° target-switch 1 tick later -> KillAura.
        let mut v2 = CombatVerifier::new();
        assert!(v2.verify_attack(crate::EntityId(1), &EmptyWorld, &atk_a, &hist_a, &cfg).is_empty());
        let atk_b_next = AttackCheckInput { y_rot: 180.0, tick: 21, ..atk_a };
        assert!(
            v2.verify_attack(crate::EntityId(2), &EmptyWorld, &atk_b_next, &hist_b, &cfg)
                .contains(CheckKind::KillAura)
        );
    }

    #[test]
    fn compact_entity_history_preserves_world_border_precision_and_rebases() {
        assert_eq!(std::mem::size_of::<CompactHistoryEntry>(), 32);
        let mut h = EntityHistory::new();
        let far_a = Aabb::new(29_999_900.125, 64.0, -29_999_800.375, 29_999_900.725, 65.8, -29_999_799.775);
        h.push(10, far_a);
        let got_a = h.latest().unwrap();
        assert_eq!(got_a.tick, 10);
        assert!((got_a.aabb.min_x - far_a.min_x).abs() < 1e-5);
        assert!((got_a.aabb.max_x - far_a.max_x).abs() < 1e-5);
        assert!((got_a.aabb.min_z - far_a.min_z).abs() < 1e-5);

        // Move > 512 blocks to force origin rebase and verify both entries remain accurate.
        let far_b = Aabb::new(29_999_000.5, 70.0, -29_999_000.5, 29_999_001.1, 71.8, -29_998_999.9);
        h.push(11, far_b);
        let all: Vec<_> = h.iter().collect();
        assert_eq!(all.len(), 2);
        assert!((all[0].aabb.min_x - far_a.min_x).abs() < 1e-3);
        assert!((all[1].aabb.min_x - far_b.min_x).abs() < 1e-5);
        assert!((all[1].aabb.max_y - far_b.max_y).abs() < 1e-5);
    }
}
