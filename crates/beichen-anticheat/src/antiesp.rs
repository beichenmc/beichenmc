//! Native Line-of-Sight & Acoustic Anti-ESP + Selective Metadata Redaction.
//!
//! Built directly on `mc_physics::clip_blocks` and `&impl BlockGetter` (zero shadow chunk copies):
//! - **Multi-point LOS:** Casts rays from the viewer's eye to the target's head, waist, feet, and
//!   left/right shoulders so peeking around a 1-block pillar or standing behind see-through blocks
//!   (glass, fences, water, leaves) never causes late pop-in.
//! - **Acoustic & combat reveal:** Tracks recent impulses (sprint footsteps, block break/place,
//!   bow draw/shoot, melee swing, explosion) + per-pair reveal grace ticks (hysteresis) so
//!   corner edges never flicker.
//! - **Selective metadata redaction (`EquipmentRedactor`):** Even when an enemy is visible, strips
//!   armor enchant glint, durability/trims, offhand item (totem/gapple), and exact health /
//!   absorption for non-teammate/non-spectator viewers.

use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_physics::BlockGetter;
use mc_physics::clip::{FluidMode, ShapeMode, clip_blocks_dyn};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::config::AntiEspConfig;
use crate::{PlayerId, v_sub};

/// Adapter over `&dyn BlockGetter` that masks out transparent/non-occluding blocks (glass,
/// fences, water, leaves, slabs, stairs, iron bars) as `AIR` so `mc_physics::clip_blocks_dyn`
/// tests true visual occlusion without copying any chunks.
struct OpaqueLosGetter<'a>(&'a dyn BlockGetter);

impl BlockGetter for OpaqueLosGetter<'_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        let st = self.0.block_state(pos);
        let p = st.physics();
        if p.solid_render && p.can_occlude {
            st
        } else {
            BlockState::AIR
        }
    }
}

/// Relationship between viewer and target for exemptions and metadata redaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewerRelation {
    Enemy,
    Teammate,
    Spectator,
}

/// Viewer descriptor for a visibility query.
#[derive(Clone, Copy, Debug)]
pub struct ViewerInfo {
    pub id: PlayerId,
    pub eye: Vec3,
    pub relation: ViewerRelation,
}

/// Target descriptor for a visibility query.
#[derive(Clone, Copy, Debug)]
pub struct TargetInfo {
    pub id: PlayerId,
    pub aabb: Aabb,
}

/// Result of an Anti-ESP visibility query for `(viewer, target)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisibilityDecision {
    /// Target is occluded and silent: withhold entity coordinates / spawn / teleport packets.
    Hidden,
    /// Target is visible (via LOS, proximity, acoustic impulse, grace hysteresis, or exemption).
    Visible {
        redact_equipment: bool,
        redact_health: bool,
    },
}

/// Kind of acoustic or combat impulse emitted by a target player.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImpulseKind {
    FootstepSprint,
    BlockBreakPlace,
    BowAction,
    MeleeSwing,
    Explosion,
}

impl ImpulseKind {
    #[inline]
    pub fn radius(self, cfg: &AntiEspConfig) -> f64 {
        match self {
            ImpulseKind::FootstepSprint => cfg.sound_radius_sprint,
            ImpulseKind::BlockBreakPlace => cfg.sound_radius_block,
            ImpulseKind::BowAction => cfg.sound_radius_bow,
            ImpulseKind::MeleeSwing => cfg.sound_radius_melee,
            ImpulseKind::Explosion => cfg.sound_radius_explosion,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ActiveImpulse {
    pos: Vec3,
    tick: u64,
    radius: f64,
}

/// Lightweight equipment snapshot used by [`EquipmentRedactor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArmorSlotMetadata {
    pub item_id: u16,
    pub enchanted: bool,
    pub damage: u16,
    pub has_trim: bool,
}

/// Player equipment & health metadata packet view before wire encoding.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VisibleMetadata {
    pub armor: [Option<ArmorSlotMetadata>; 4],
    pub offhand_item: Option<u16>,
    pub health: f32,
    pub absorption: f32,
}

/// Applies [`VisibilityDecision`] metadata redaction rules cleanly without mutating server state.
#[derive(Clone, Copy, Debug, Default)]
pub struct EquipmentRedactor;

impl EquipmentRedactor {
    /// Redact armor glint/durability/trims, offhand item, and health/absorption according to
    /// `decision`. Returns `None` if `decision` is [`VisibilityDecision::Hidden`].
    pub fn redact(meta: &VisibleMetadata, decision: VisibilityDecision) -> Option<VisibleMetadata> {
        match decision {
            VisibilityDecision::Hidden => None,
            VisibilityDecision::Visible {
                redact_equipment,
                redact_health,
            } => {
                let mut out = *meta;
                if redact_equipment {
                    for slot in out.armor.iter_mut().flatten() {
                        slot.enchanted = false;
                        slot.damage = 0;
                        slot.has_trim = false;
                    }
                    out.offhand_item = None;
                }
                if redact_health {
                    out.health = 20.0;
                    out.absorption = 0.0;
                }
                Some(out)
            }
        }
    }
}

/// Stateful Anti-ESP tracker holding active acoustic impulses and per-`(viewer, target)`
/// visibility grace-tick hysteresis.
#[derive(Clone, Debug, Default)]
pub struct AntiEspTracker {
    impulses: FxHashMap<PlayerId, ActiveImpulse>,
    visible_until: FxHashMap<(PlayerId, PlayerId), u64>,
    last_prune_tick: u64,
}

impl AntiEspTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Prune expired `(viewer, target)` grace-window entries so long sessions with
    /// many roaming pairs do not retain stale `visible_until` entries indefinitely.
    pub fn prune_expired(&mut self, tick: u64) {
        self.last_prune_tick = tick;
        self.visible_until.retain(|_, &mut until| tick <= until);
    }

    /// Record an acoustic or combat event for `target` at `pos` on `tick`.
    pub fn record_impulse(
        &mut self,
        target: PlayerId,
        pos: Vec3,
        kind: ImpulseKind,
        tick: u64,
        cfg: &AntiEspConfig,
    ) {
        let radius = kind.radius(cfg);
        self.impulses
            .entry(target)
            .and_modify(|cur| {
                // Keep whichever impulse lasts longer / reaches farther.
                let cur_active = tick.saturating_sub(cur.tick) <= cfg.impulse_ttl_ticks;
                if !cur_active || radius >= cur.radius || tick > cur.tick {
                    *cur = ActiveImpulse { pos, tick, radius };
                }
            })
            .or_insert(ActiveImpulse { pos, tick, radius });
    }

    /// Remove all tracked impulses and hysteresis entries involving `id` (call on disconnect).
    pub fn remove_player(&mut self, id: PlayerId) {
        self.impulses.remove(&id);
        self.visible_until.retain(|&(v, t), _| v != id && t != id);
    }

    /// Evaluate whether `viewer` can see `target` in `world` on `tick`, and what metadata to redact.
    #[inline(always)]
    pub fn evaluate<G: BlockGetter>(
        &mut self,
        viewer: ViewerInfo,
        target: TargetInfo,
        world: &G,
        tick: u64,
        cfg: &AntiEspConfig,
    ) -> VisibilityDecision {
        self.evaluate_dyn(viewer, target, world, tick, cfg)
    }

    /// Non-generic core of [`Self::evaluate`], compiled once inside `libbeichen_anticheat.rlib`.
    #[inline(never)]
    pub fn evaluate_dyn(
        &mut self,
        viewer: ViewerInfo,
        target: TargetInfo,
        world: &dyn BlockGetter,
        tick: u64,
        cfg: &AntiEspConfig,
    ) -> VisibilityDecision {
        // Teammates and spectators are always exempt from hiding & redaction.
        if matches!(viewer.relation, ViewerRelation::Teammate | ViewerRelation::Spectator) {
            return VisibilityDecision::Visible {
                redact_equipment: false,
                redact_health: false,
            };
        }

        let visible_result = VisibilityDecision::Visible {
            redact_equipment: cfg.redact_enemy_equipment,
            redact_health: cfg.redact_enemy_health,
        };

        if !cfg.enabled {
            return VisibilityDecision::Visible {
                redact_equipment: false,
                redact_health: false,
            };
        }

        // Periodically prune expired visibility grace entries to cap map size.
        if !self.visible_until.is_empty()
            && (tick.abs_diff(self.last_prune_tick) >= 100 || self.visible_until.len() > 256)
        {
            self.prune_expired(tick);
            self.impulses
                .retain(|_, imp| tick.saturating_sub(imp.tick) <= cfg.impulse_ttl_ticks);
        }

        if !viewer.eye.x.is_finite() || !viewer.eye.y.is_finite() || !viewer.eye.z.is_finite() {
            return VisibilityDecision::Hidden;
        }

        let center = aabb_center(target.aabb);
        let d = v_sub(center, viewer.eye);
        let dist_sq = d.x * d.x + d.y * d.y + d.z * d.z;

        if !dist_sq.is_finite() || dist_sq > cfg.max_visibility_range * cfg.max_visibility_range {
            return VisibilityDecision::Hidden;
        }

        if dist_sq <= cfg.always_visible_radius * cfg.always_visible_radius {
            self.visible_until
                .insert((viewer.id, target.id), tick + cfg.reveal_grace_ticks);
            return visible_result;
        }

        // 1. Acoustic / combat impulse check.
        if let Some(imp) = self.impulses.get(&target.id)
            && tick.saturating_sub(imp.tick) <= cfg.impulse_ttl_ticks
        {
            let id = v_sub(imp.pos, viewer.eye);
            let idist_sq = id.x * id.x + id.y * id.y + id.z * id.z;
            if idist_sq <= imp.radius * imp.radius {
                self.visible_until
                    .insert((viewer.id, target.id), tick + cfg.reveal_grace_ticks);
                return visible_result;
            }
        }

        // 2. Fresh hysteresis fast-path: when a pair was recently confirmed visible
        //    and more than half its grace window remains, skip redundant 5-ray
        //    `clip_blocks` calls (cuts fight-time raycasts by >75% with zero added
        //    pop-in latency because hidden pairs always raycast immediately).
        let existing_until = self.visible_until.get(&(viewer.id, target.id)).copied();
        if let Some(until) = existing_until
            && until > tick.saturating_add(cfg.reveal_grace_ticks / 2)
        {
            return visible_result;
        }

        // 3. Multi-point LOS check via `mc_physics::clip_blocks_dyn` over `OpaqueLosGetter`.
        if has_multipoint_los_dyn(viewer.eye, target.aabb, world, cfg.shoulder_offset_factor) {
            self.visible_until
                .insert((viewer.id, target.id), tick + cfg.reveal_grace_ticks);
            return visible_result;
        }

        // 4. Remaining hysteresis grace window (prevents corner-peek flickering).
        if let Some(until) = existing_until
            && tick <= until
        {
            return visible_result;
        }

        VisibilityDecision::Hidden
    }
}

/// Multi-point line-of-sight test from `eye` to 5 points on `target`:
/// head, waist, feet, left shoulder, and right shoulder.
#[inline(always)]
pub fn has_multipoint_los<G: BlockGetter>(
    eye: Vec3,
    target: Aabb,
    world: &G,
    shoulder_factor: f64,
) -> bool {
    has_multipoint_los_dyn(eye, target, world, shoulder_factor)
}

/// Non-generic core of [`has_multipoint_los`], compiled once inside `libbeichen_anticheat.rlib`.
#[inline(never)]
pub fn has_multipoint_los_dyn(
    eye: Vec3,
    target: Aabb,
    world: &dyn BlockGetter,
    shoulder_factor: f64,
) -> bool {
    let los_world = OpaqueLosGetter(world);
    let cx = (target.min_x + target.max_x) * 0.5;
    let cz = (target.min_z + target.max_z) * 0.5;
    let half_w = ((target.max_x - target.min_x).max(target.max_z - target.min_z)) * 0.5;
    let shoulder_off = half_w * shoulder_factor.clamp(0.0, 1.0);

    // Perpendicular unit vector in XZ plane for left/right shoulder peek offsets.
    let dx = cx - eye.x;
    let dz = cz - eye.z;
    let hlen = (dx * dx + dz * dz).sqrt();
    let (px, pz) = if hlen > 1.0e-6 {
        (-dz / hlen * shoulder_off, dx / hlen * shoulder_off)
    } else {
        (shoulder_off, 0.0)
    };

    let head_y = (target.max_y - 0.12).max(target.min_y);
    let waist_y = (target.min_y + target.max_y) * 0.5;
    let feet_y = (target.min_y + 0.08).min(target.max_y);
    let shoulder_y = (target.max_y - 0.35).max(waist_y);

    let pts = [
        Vec3::new(cx, head_y, cz),
        Vec3::new(cx, waist_y, cz),
        Vec3::new(cx + px, shoulder_y, cz + pz),
        Vec3::new(cx - px, shoulder_y, cz - pz),
        Vec3::new(cx, feet_y, cz),
    ];

    for pt in pts {
        if clip_blocks_dyn(eye, pt, &los_world, ShapeMode::Collider, FluidMode::None).is_none() {
            return true;
        }
    }
    false
}

#[inline]
fn aabb_center(b: Aabb) -> Vec3 {
    Vec3::new(
        (b.min_x + b.max_x) * 0.5,
        (b.min_y + b.max_y) * 0.5,
        (b.min_z + b.max_z) * 0.5,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    struct GridWorld {
        blocks: Vec<(BlockPos, BlockState)>,
    }

    impl GridWorld {
        fn new() -> Self {
            Self { blocks: Vec::new() }
        }
        fn set(&mut self, x: i32, y: i32, z: i32, name: &str) {
            let st = state_from_name_and_props(name, &[]).unwrap();
            self.blocks.push((BlockPos::new(x, y, z), st));
        }
    }

    impl BlockGetter for GridWorld {
        fn block_state(&self, pos: BlockPos) -> BlockState {
            self.blocks
                .iter()
                .rev()
                .find(|(p, _)| *p == pos)
                .map(|(_, s)| *s)
                .unwrap_or(BlockState::AIR)
        }
    }

    fn player_box(x: f64, y: f64, z: f64) -> Aabb {
        Aabb::new(x - 0.3, y, z - 0.3, x + 0.3, y + 1.8, z + 0.3)
    }

    #[test]
    fn solid_wall_hides_and_transparent_blocks_reveal() {
        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();

        // 3x3 stone wall at z = 5 separating viewer (z=0.5) and target (z=10.5)
        let mut stone_wall = GridWorld::new();
        for x in -2..=2 {
            for y in 63..=67 {
                stone_wall.set(x, y, 5, "minecraft:stone");
            }
        }
        let viewer = ViewerInfo {
            id: PlayerId(1),
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: ViewerRelation::Enemy,
        };
        let target = TargetInfo {
            id: PlayerId(2),
            aabb: player_box(0.5, 64.0, 10.5),
        };
        assert_eq!(
            tracker.evaluate(viewer, target, &stone_wall, 100, &cfg),
            VisibilityDecision::Hidden
        );

        // Glass / fence / water / leaves wall -> Visible!
        for transparent in [
            "minecraft:glass",
            "minecraft:oak_fence",
            "minecraft:water",
            "minecraft:oak_leaves",
        ] {
            let mut glass_wall = GridWorld::new();
            for x in -2..=2 {
                for y in 63..=67 {
                    glass_wall.set(x, y, 5, transparent);
                }
            }
            let mut t2 = AntiEspTracker::new();
            assert_eq!(
                t2.evaluate(viewer, target, &glass_wall, 100, &cfg),
                VisibilityDecision::Visible {
                    redact_equipment: true,
                    redact_health: true,
                },
                "transparent block {transparent} blocked LOS"
            );
        }
    }

    #[test]
    fn multipoint_corner_peek_prevents_pop_in() {
        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();
        // 1-block pillar at (0, 64..=66, 5) covers x in [0.0, 1.0].
        // Target stands at x = 0.72 (center is behind pillar at 0.72, but right shoulder at 0.72 + 0.276 = 0.996?
        // Put target at x = 0.85 so center is behind pillar x<=1.0 while shoulder sticks out past x=1.0!).
        let mut pillar = GridWorld::new();
        for y in 63..=67 {
            pillar.set(0, y, 5, "minecraft:stone");
        }
        let viewer = ViewerInfo {
            id: PlayerId(1),
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: ViewerRelation::Enemy,
        };
        let peeking_target = TargetInfo {
            id: PlayerId(2),
            aabb: player_box(1.02, 64.0, 6.5),
        };
        let dec = tracker.evaluate(viewer, peeking_target, &pillar, 100, &cfg);
        assert!(matches!(dec, VisibilityDecision::Visible { .. }), "corner-peeking shoulder should be visible");
    }

    #[test]
    fn acoustic_reveal_and_grace_hysteresis_prevent_flicker() {
        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();
        let mut wall = GridWorld::new();
        for x in -2..=2 {
            for y in 63..=67 {
                wall.set(x, y, 5, "minecraft:stone");
            }
        }
        let viewer = ViewerInfo {
            id: PlayerId(1),
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: ViewerRelation::Enemy,
        };
        let target = TargetInfo {
            id: PlayerId(2),
            aabb: player_box(0.5, 64.0, 10.5),
        };

        // Initially hidden behind wall
        assert_eq!(tracker.evaluate(viewer, target, &wall, 10, &cfg), VisibilityDecision::Hidden);

        // Target mines a block at distance 10 blocks (< 24b BlockBreakPlace radius) -> revealed!
        tracker.record_impulse(target.id, Vec3::new(0.5, 65.0, 10.5), ImpulseKind::BlockBreakPlace, 11, &cfg);
        assert!(matches!(
            tracker.evaluate(viewer, target, &wall, 12, &cfg),
            VisibilityDecision::Visible { .. }
        ));

        // Even after impulse TTL (30 ticks -> tick 42), grace window from last visible tick (12 + 20 = 32)
        // keeps it flicker-free during grace, then hides once both TTL and grace expire!
        assert!(matches!(
            tracker.evaluate(viewer, target, &wall, 30, &cfg),
            VisibilityDecision::Visible { .. }
        ));
        assert_eq!(tracker.evaluate(viewer, target, &wall, 65, &cfg), VisibilityDecision::Hidden);
    }

    #[test]
    fn teammate_spectator_exemption_and_metadata_redaction() {
        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();
        let mut wall = GridWorld::new();
        for x in -2..=2 {
            for y in 63..=67 {
                wall.set(x, y, 5, "minecraft:stone");
            }
        }
        let target = TargetInfo {
            id: PlayerId(2),
            aabb: player_box(0.5, 64.0, 10.5),
        };

        // Teammate & Spectator bypass wall hiding AND receive unredacted metadata.
        for rel in [ViewerRelation::Teammate, ViewerRelation::Spectator] {
            let viewer = ViewerInfo { id: PlayerId(1), eye: Vec3::new(0.5, 65.62, 0.5), relation: rel };
            assert_eq!(
                tracker.evaluate(viewer, target, &wall, 100, &cfg),
                VisibilityDecision::Visible { redact_equipment: false, redact_health: false }
            );
        }

        // Visible enemy gets armor glint/durability/trims, offhand, and health/absorption redacted.
        let meta = VisibleMetadata {
            armor: [
                Some(ArmorSlotMetadata { item_id: 310, enchanted: true, damage: 45, has_trim: true }),
                None,
                None,
                None,
            ],
            offhand_item: Some(449), // totem
            health: 7.5,
            absorption: 4.0,
        };
        let redacted = EquipmentRedactor::redact(
            &meta,
            VisibilityDecision::Visible { redact_equipment: true, redact_health: true },
        )
        .unwrap();
        assert_eq!(redacted.offhand_item, None);
        assert_eq!(redacted.health, 20.0);
        assert_eq!(redacted.absorption, 0.0);
        let helm = redacted.armor[0].unwrap();
        assert_eq!(helm.item_id, 310);
        assert!(!helm.enchanted);
        assert_eq!(helm.damage, 0);
        assert!(!helm.has_trim);

        // Hidden decision returns None.
        assert!(EquipmentRedactor::redact(&meta, VisibilityDecision::Hidden).is_none());
    }

    #[test]
    fn fresh_grace_window_skips_redundant_los_raycasts() {
        use std::cell::Cell;

        struct CountingWorld {
            reads: Cell<usize>,
        }
        impl BlockGetter for CountingWorld {
            fn block_state(&self, _pos: BlockPos) -> BlockState {
                self.reads.set(self.reads.get() + 1);
                BlockState::AIR
            }
        }

        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();
        let world = CountingWorld { reads: Cell::new(0) };
        let viewer = ViewerInfo {
            id: PlayerId(1),
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: ViewerRelation::Enemy,
        };
        let target = TargetInfo {
            id: PlayerId(2),
            aabb: player_box(0.5, 64.0, 20.5),
        };

        // First evaluation casts rays and seeds visible_until = 100 + reveal_grace_ticks.
        assert!(matches!(
            tracker.evaluate(viewer, target, &world, 100, &cfg),
            VisibilityDecision::Visible { .. }
        ));
        let first_reads = world.reads.get();
        assert!(first_reads > 0, "initial visibility check must raycast");

        // Next tick within the fresh half of the grace window performs zero world reads.
        world.reads.set(0);
        assert!(matches!(
            tracker.evaluate(viewer, target, &world, 102, &cfg),
            VisibilityDecision::Visible { .. }
        ));
        assert_eq!(world.reads.get(), 0, "fresh grace window must skip redundant raycasts");
    }

    #[test]
    fn expired_visibility_entries_are_pruned_periodically() {
        struct EmptyWorld;
        impl BlockGetter for EmptyWorld {
            fn block_state(&self, _pos: BlockPos) -> BlockState {
                BlockState::AIR
            }
        }
        let cfg = AntiEspConfig::default();
        let mut tracker = AntiEspTracker::new();
        let viewer = ViewerInfo {
            id: PlayerId(1),
            eye: Vec3::new(0.5, 65.62, 0.5),
            relation: ViewerRelation::Enemy,
        };
        // Seed stale entries expiring at tick 10..20.
        for t in 2u64..12 {
            tracker.visible_until.insert((PlayerId(1), PlayerId(t)), 20);
        }
        assert_eq!(tracker.visible_until.len(), 10);
        // Evaluate far in the future (tick 250 >= last_prune_tick + 100) with target beyond range.
        let far_target = TargetInfo {
            id: PlayerId(99),
            aabb: player_box(0.5, 64.0, 500.0),
        };
        assert_eq!(
            tracker.evaluate(viewer, far_target, &EmptyWorld, 250, &cfg),
            VisibilityDecision::Hidden
        );
        assert!(
            tracker.visible_until.is_empty(),
            "expired visible_until entries must be pruned periodically"
        );
    }
}
