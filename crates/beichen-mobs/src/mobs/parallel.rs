//! Unified `EffectBatch`-Backed Single-Barrier Parallel Entity & Mob Engine
//! (Stage 3 Pass 3B / Step 3.3).
//!
//! Eliminates the three bottlenecks of the prior prototype:
//! 1. **Morton/Z-order 64×64 spatial tile compaction** (run identically in
//!    `entities::tick` before both serial and parallel paths so both preserve
//!    100% bit-exact determinism while workers get `CachedWorld4x4` L1/L2 hits).
//! 2. **Persistent per-worker [`MobWorkerScratchPool`] + persistent [`BatchOutput`]s**
//!    (zero per-batch `Box::<PathMob>::default()` or `Vec` allocations, with
//!    1,200-tick high-water-mark shrink matching `SCRATCH_SHRINK_INTERVAL_TICKS`).
//! 3. **Unified `EffectBatch`-backed single-barrier Pass 1 + fused Pass 2** across
//!    sunburn, fire, lava, magma, cactus, sweet berry bush, wither rose, suffocation,
//!    void, cobwebs, honey, bubble columns, powder snow, `stepOn`, active status
//!    effects, equipment diffs, ageables, ambient sounds, despawns, EAR inactive
//!    ticks, brains & villagers & all mob families, AND non-mob entities (items,
//!    XP orbs, arrows, falling blocks, markers/interactions/displays) — keeping
//!    only genuine multi-entity/interactive cases in `serial_residual` (<2%).
//!
//! Zero `unsafe`: disjoint mutable entity slices are produced via safe
//! `slice::split_at_mut` zipped with disjoint persistent `BatchOutput` slots.

use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::{LazyLock, OnceLock};

#[inline]
fn invisibility_effect_id() -> u16 {
    static ID: LazyLock<u16> = LazyLock::new(|| health::effect_id("minecraft:invisibility"));
    *ID
}

#[inline]
fn jump_boost_effect_id() -> u16 {
    static ID: LazyLock<u16> = LazyLock::new(|| health::effect_id("minecraft:jump_boost"));
    *ID
}

#[inline]
fn dolphins_grace_effect_id() -> u16 {
    static ID: LazyLock<u16> = LazyLock::new(|| health::effect_id("minecraft:dolphins_grace"));
    *ID
}
use std::sync::atomic::{AtomicUsize, Ordering};

use mc_ai::brain::{Activity, MemoryModuleType, MemoryValue};
use mc_ai::{AiAction, Difficulty as AiDifficulty, EntityRef, GoalCtx, MobWorld, PathMob, RandomSource};
use mc_data::block::BlockState;
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
use mc_physics::{BlockGetter, BorderBox, Kinematics, StepKind};
use mc_protocol::item::ItemStack;
use mc_rules::damage;
use mc_rules::effects::{self, EffectTickCtx, TickAction, TickOutcome};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};

use beichen_combat::health;
use beichen_gameplay_world::entity_core::{
    BASE_TICKS_REQUIRED_TO_FREEZE, above_bubble_column_y, entity_can_freeze,
    entity_sound_source_of, inside_bubble_column_y, item_no_physics_push_with,
    orb_follow_eye_height,
};
use beichen_player::Player;
use beichen_player::entity::living::{
    MobData, MobVariant, SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND,
    SLOT_OFFHAND, SLOT_SADDLE,
};
use beichen_player::entity::store::{
    EntData, EntityKind, ItemGrid, NonPlayerEntity, PlayerGrid, RemovalCause,
};
use beichen_state::effects::{EffectBatch, PostEntityHook, StatusEffectOp};
use beichen_state::features::Feature;
use beichen_state::level::{Level, LevelId};
use beichen_state::tier2::SCRATCH_SHRINK_INTERVAL_TICKS;
use beichen_world::game_event::{self, GameEvent, StepFlags};
use beichen_world::gamerules;
use beichen_world::state::{CachedWorld4x4, World};

use crate::host::MobOps as _;
use crate::mobs::core::ai_actions::{
    apply_ai_actions, resolve_entity_ref, village_view_for_golem,
};
use crate::mobs::core::base::{
    MobEffectStep, attach_effect_attributes, detach_effect_attributes, detach_effect_attributes_at,
    mob_ai_step, mob_inactive_step, push_effect_meta, set_age, tick_effects,
    tick_one_mob_effect_into,
};
use crate::mobs::core::damage_death::{mob_is_baby_vanilla, voice_pitch_of};
use crate::mobs::core::despawn::{despawn_distances_of_mob, is_persistent};
use crate::mobs::core::ear::ear_check_if_active;
use crate::mobs::core::query_index::MobQueryIndex;
use crate::mobs::core::summon::door_walker_view;
use crate::mobs::core::sunburn::monsters_burn;
use crate::mobs::core::tick::{DEATH_DURATION, post_travel, pre_tick};
use crate::mobs::core::travel::travel;
use crate::mobs::core::world_view::{
    LiveEntitySync, MobAiScratch, MobRng, difficulty_of, eye_block_pos, lava_fluid_height,
    magic_value_of, mob_is_baby, player_entity_ref, sample_mob_fluids, sample_mob_fluids_full,
    sky_darken_world,
    villager_gift_table,
};
use crate::mobs::*;

/// Minimum entity count in a level before the Tier 2 parallel engine engages.
pub const PARALLEL_ENTITY_THRESHOLD: usize = 64;

/// Initial baseline floor for HWM shrink so tiny buffers don't thrash.
const HWM_VEC_FLOOR: usize = 32;
const HWM_BUMP_FLOOR: usize = 4096;

/// Per-level execution breakdown reported by [`tick_level_entities_parallel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tier2EntityStats {
    /// Total ticking, non-removed entities visited this level tick.
    pub total: usize,
    /// Entities fully simulated (AI + fused travel/kinematics) inside Pass 1
    /// with a single barrier.
    pub parallel_fused: usize,
    /// Entities whose Pass 1 ran in parallel (emitted actions, overlapped a
    /// push candidate, emitted pre-AI environmental damage, or needed a custom
    /// travel hook) and finished their travel/resume pass during Join.
    pub parallel_deferred_travel: usize,
    /// Genuine multi-entity/interactive entities handed to serial `tick_entity`
    /// (passenger chains, Ender Dragon, active trading menus, conversions, etc.).
    pub serial_residual: usize,
}

impl Tier2EntityStats {
    #[inline]
    pub fn add_assign(&mut self, other: Self) {
        self.total += other.total;
        self.parallel_fused += other.parallel_fused;
        self.parallel_deferred_travel += other.parallel_deferred_travel;
        self.serial_residual += other.serial_residual;
    }

    /// Fraction of visited entities that fell back to `serial_residual` (`0.0..=1.0`).
    #[inline]
    pub fn serial_residual_ratio(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.serial_residual as f64 / self.total as f64
        }
    }

    /// Count of entities handled by the parallel engine (fused + deferred).
    #[inline]
    pub fn parallel_handled(&self) -> usize {
        self.parallel_fused + self.parallel_deferred_travel
    }
}

// Lightweight global mirror of the most recent parallel entity pass for tests
// and `BEICHEN_TIER2_TRACE=1`.
static LAST_TOTAL: AtomicUsize = AtomicUsize::new(0);
static LAST_FUSED: AtomicUsize = AtomicUsize::new(0);
static LAST_DEFERRED: AtomicUsize = AtomicUsize::new(0);
static LAST_RESIDUAL: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "fleet-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct BatchSlowest {
    pub batch_idx: usize,
    pub entities: usize,
    pub wall_ns: u64,
    pub cpu_ns: u64,
}

#[cfg(feature = "fleet-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct EntitySlowest {
    pub eid: i32,
    pub type_id: u16,
    pub wall_ns: u64,
    pub cpu_ns: u64,
}

/// Per-tick entity-phase breakdown for opt-in `fleet-profile` stall attribution.
#[cfg(feature = "fleet-profile")]
#[derive(Clone, Copy, Debug, Default)]
pub struct EntityTickProfile {
    pub pre_parallel_wall_ns: u64,
    pub pre_parallel_cpu_ns: u64,
    pub stage0_wall_ns: u64,
    pub stage0_cpu_ns: u64,
    pub pass1_wall_ns: u64,
    pub pass1_cpu_ns: u64,
    pub join_flush_wall_ns: u64,
    pub join_flush_cpu_ns: u64,
    pub join_deferred_wall_ns: u64,
    pub join_deferred_cpu_ns: u64,
    pub join_residual_wall_ns: u64,
    pub join_residual_cpu_ns: u64,
    pub dead_sweep_wall_ns: u64,
    pub dead_sweep_cpu_ns: u64,
    pub num_batches: usize,
    pub stats: Tier2EntityStats,
    pub slowest_batch: BatchSlowest,
    pub slowest_entity: EntitySlowest,
    pub fork_join: beichen_world::fork_join::LastDispatchStats,
}

#[cfg(feature = "fleet-profile")]
static LAST_ENTITY_PROFILE: Mutex<EntityTickProfile> = Mutex::new(EntityTickProfile {
    pre_parallel_wall_ns: 0,
    pre_parallel_cpu_ns: 0,
    stage0_wall_ns: 0,
    stage0_cpu_ns: 0,
    pass1_wall_ns: 0,
    pass1_cpu_ns: 0,
    join_flush_wall_ns: 0,
    join_flush_cpu_ns: 0,
    join_deferred_wall_ns: 0,
    join_deferred_cpu_ns: 0,
    join_residual_wall_ns: 0,
    join_residual_cpu_ns: 0,
    dead_sweep_wall_ns: 0,
    dead_sweep_cpu_ns: 0,
    num_batches: 0,
    stats: Tier2EntityStats {
        total: 0,
        parallel_fused: 0,
        parallel_deferred_travel: 0,
        serial_residual: 0,
    },
    slowest_batch: BatchSlowest {
        batch_idx: 0,
        entities: 0,
        wall_ns: 0,
        cpu_ns: 0,
    },
    slowest_entity: EntitySlowest {
        eid: 0,
        type_id: 0,
        wall_ns: 0,
        cpu_ns: 0,
    },
    fork_join: beichen_world::fork_join::LastDispatchStats {
        num_threads: 0,
        total_items: 0,
        dispatch_wall_ns: 0,
        join_wait_wall_ns: 0,
        join_wait_cpu_ns: 0,
        notified_sleepers: false,
        workers: [beichen_world::fork_join::WorkerDispatchStats {
            wake_delay_ns: 0,
            exec_wall_ns: 0,
            exec_cpu_ns: 0,
            items_claimed: 0,
        }; beichen_world::fork_join::MAX_PROFILED_WORKERS],
    },
});

#[cfg(feature = "fleet-profile")]
pub fn reset_last_entity_profile() {
    *LAST_ENTITY_PROFILE.lock() = EntityTickProfile::default();
}

#[cfg(feature = "fleet-profile")]
pub fn last_entity_profile() -> EntityTickProfile {
    *LAST_ENTITY_PROFILE.lock()
}

#[cfg(feature = "fleet-profile")]
pub(crate) fn record_entity_outer_profile(
    pre_wall: u64,
    pre_cpu: u64,
    dead_wall: u64,
    dead_cpu: u64,
) {
    let mut g = LAST_ENTITY_PROFILE.lock();
    g.pre_parallel_wall_ns += pre_wall;
    g.pre_parallel_cpu_ns += pre_cpu;
    g.dead_sweep_wall_ns += dead_wall;
    g.dead_sweep_cpu_ns += dead_cpu;
}

/// Read the [`Tier2EntityStats`] recorded by the most recent parallel entity pass
/// globally across any server instance.
pub fn last_tier2_entity_stats() -> Tier2EntityStats {
    Tier2EntityStats {
        total: LAST_TOTAL.load(Ordering::Relaxed),
        parallel_fused: LAST_FUSED.load(Ordering::Relaxed),
        parallel_deferred_travel: LAST_DEFERRED.load(Ordering::Relaxed),
        serial_residual: LAST_RESIDUAL.load(Ordering::Relaxed),
    }
}

/// Read the [`Tier2EntityStats`] recorded by the most recent parallel entity pass
/// on a specific [`MobHost`] instance (safe for concurrent tests in one binary).
pub fn last_tier2_entity_stats_of(server: &beichen_state::ServerState) -> Tier2EntityStats {
    server.mob_ai().last_tier2_stats
}

fn record_global_stats(stats: Tier2EntityStats) {
    LAST_TOTAL.store(stats.total, Ordering::Relaxed);
    LAST_FUSED.store(stats.parallel_fused, Ordering::Relaxed);
    LAST_DEFERRED.store(stats.parallel_deferred_travel, Ordering::Relaxed);
    LAST_RESIDUAL.store(stats.serial_residual, Ordering::Relaxed);
}

#[inline]
fn tier2_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("BEICHEN_TIER2_TRACE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Persistent per-worker `MobWorkerScratchPool` + `BatchOutput` (zero per-batch
// allocations, 1,200-tick HWM shrink)
// ---------------------------------------------------------------------------

/// Reusable per-worker execution scratch owned by [`MobWorkerScratchPool`].
///
/// Checked out once per worker batch via [`MobWorkerScratchPool::checkout`]
/// (never per entity) so `Box<PathMob>`, temporary action buffer, and bump
/// arena stay warm across ticks with zero per-batch heap churn.
pub struct MobWorkerScratch {
    pub path_mob: Box<PathMob>,
    pub tmp_actions: Vec<AiAction>,
    pub bump: bumpalo::Bump,
    actions_hwm: usize,
    bump_hwm: usize,
}

impl Default for MobWorkerScratch {
    fn default() -> Self {
        Self {
            path_mob: Box::default(),
            tmp_actions: Vec::new(),
            bump: bumpalo::Bump::new(),
            actions_hwm: 0,
            bump_hwm: 0,
        }
    }
}

impl MobWorkerScratch {
    #[inline]
    pub fn reset_for_checkout(&mut self) {
        self.tmp_actions.clear();
        self.bump.reset();
    }

    #[inline]
    pub fn record_hwm(&mut self) {
        self.actions_hwm = self.actions_hwm.max(self.tmp_actions.len());
        self.bump_hwm = self.bump_hwm.max(self.bump.allocated_bytes());
    }

    /// Shrink oversized scratch buffers when `capacity > 4 * hwm`, then reset
    /// the window high-water marks.
    pub fn maybe_shrink_hwm(&mut self) -> bool {
        let mut shrunk = false;
        let act_floor = self.actions_hwm.max(HWM_VEC_FLOOR);
        if self.tmp_actions.capacity() > act_floor.saturating_mul(4) {
            self.tmp_actions.clear();
            self.tmp_actions.shrink_to(act_floor.saturating_mul(2));
            shrunk = true;
        }
        let bump_floor = self.bump_hwm.max(HWM_BUMP_FLOOR);
        if self.bump.allocated_bytes() > bump_floor.saturating_mul(4) {
            self.bump = bumpalo::Bump::new();
            shrunk = true;
        }
        self.actions_hwm = 0;
        self.bump_hwm = 0;
        shrunk
    }
}

/// Persistent pool of [`MobWorkerScratch`] instances sized to `tier2.threads()`.
pub struct MobWorkerScratchPool {
    slots: Mutex<Vec<Box<MobWorkerScratch>>>,
}

impl MobWorkerScratchPool {
    pub fn new(threads: usize) -> Self {
        let mut v = Vec::with_capacity(threads);
        for _ in 0..threads {
            v.push(Box::new(MobWorkerScratch::default()));
        }
        Self { slots: Mutex::new(v) }
    }

    /// Ensure at least `threads` persistent scratch slabs are pre-allocated.
    pub fn ensure_capacity(&self, threads: usize) {
        let mut g = self.slots.lock();
        while g.len() < threads {
            g.push(Box::new(MobWorkerScratch::default()));
        }
    }

    /// Current number of idle slabs in the pool (for tests/diagnostics).
    pub fn idle_count(&self) -> usize {
        self.slots.lock().len()
    }

    /// Check out one reusable [`MobWorkerScratch`] for the duration of a worker
    /// batch (1 uncontended lock acquire per batch, zero per-entity locking).
    #[inline]
    pub fn checkout(&self) -> MobScratchGuard<'_> {
        let mut inner = self
            .slots
            .lock()
            .pop()
            .unwrap_or_else(|| Box::new(MobWorkerScratch::default()));
        inner.reset_for_checkout();
        MobScratchGuard {
            pool: self,
            inner: Some(inner),
        }
    }

    /// Run coarse 1,200-tick high-water-mark shrink across every pooled slab.
    pub fn maybe_shrink_all(&self, tick_count: u64) -> bool {
        if tick_count == 0 || tick_count % SCRATCH_SHRINK_INTERVAL_TICKS != 0 {
            return false;
        }
        let mut g = self.slots.lock();
        let mut any = false;
        for slab in g.iter_mut() {
            any |= slab.maybe_shrink_hwm();
        }
        any
    }
}

/// RAII checkout guard returning a [`MobWorkerScratch`] to its pool on drop.
pub struct MobScratchGuard<'a> {
    pool: &'a MobWorkerScratchPool,
    inner: Option<Box<MobWorkerScratch>>,
}

impl Deref for MobScratchGuard<'_> {
    type Target = MobWorkerScratch;
    #[inline]
    fn deref(&self) -> &Self::Target {
        self.inner.as_deref().expect("MobScratchGuard live")
    }
}

impl DerefMut for MobScratchGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.inner.as_deref_mut().expect("MobScratchGuard live")
    }
}

impl Drop for MobScratchGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        if let Some(mut slab) = self.inner.take() {
            slab.record_hwm();
            self.pool.slots.lock().push(slab);
        }
    }
}

/// Where a deferred entity resumes during deterministic Join.
#[derive(Clone, Copy, Debug)]
pub enum DeferredResumeStage {
    /// Pass 1 finished `living_base_tick` + `mob_ai_step`; Join runs actions
    /// (if any), `push_entities` (if `needs_push`), custom/standard `travel`,
    /// and `post_travel`.
    PostAi {
        action_start: u32,
        action_len: u32,
        needs_push: bool,
        has_spear_charge: bool,
        is_vindicator: bool,
        no_ai: bool,
    },
    /// Pass 1 detected pre-AI environmental damage (`on_fire`, `lava`, `in_fire`,
    /// `cactus`, `hot_floor`, `sweet_berry_bush`, `freeze`, `in_wall`) and
    /// emitted `DamageIntent` into `EffectBatch`. After `flush_entity_effects`,
    /// Join completes the post-base-tick tail (`hurt_time--`, `tick_effects`,
    /// `tickDeath`, `mob_ai_step`, `push`, `travel`, `post_travel`).
    AfterBaseTickDamage,
    /// Pass 1 finished `hurt_time--` and emitted a status-effect `DamageIntent`
    /// (`Poison`/`Wither`). After `flush_entity_effects`, Join completes effect
    /// metadata sync, `tickDeath`, `mob_ai_step`, `push`, `travel`, `post_travel`.
    AfterEffectDamage {
        effect_id: u16,
        expired: bool,
        downgraded_old_amp: Option<i32>,
    },
    /// Pass 1 detected equipment change; Join reconciles equipment attributes
    /// and completes the remainder of `living_base_tick` onward.
    AfterEquipmentChange,
    /// Inactive villager with `tick_inactive_villagers` enabled needs its brain
    /// tick in Join after Pass 1 already bumped `no_action_time` & `age`.
    InactiveVillagerTail,
    /// Inactive mob whose 1-in-3 selector pass emitted `AiAction`s.
    InactiveActionsOnly { action_start: u32, action_len: u32 },
    /// Arrow hit a block or passed near an entity/minecart along its flight
    /// segment; Join resolves the impact via `tick_arrow`.
    ArrowImpact {
        pre_pos: Vec3,
        pre_vel: Vec3,
        block_hit: Option<mc_physics::BlockHit>,
        stuck_in_ground: bool,
    },
}

/// One entity deferred from fused Pass 1+2 to deterministic Join.
#[derive(Clone, Copy, Debug)]
pub struct DeferredTravelItem {
    pub slot: usize,
    pub eid: i32,
    pub stage: DeferredResumeStage,
}

/// Returns true iff `a` and `b` lie in different 64×64 (`>> 6`) spatial compaction tiles.
#[inline]
fn spatial_tile_changed(a: Vec3, b: Vec3) -> bool {
    ((a.x.floor() as i32) >> 6) != ((b.x.floor() as i32) >> 6)
        || ((a.z.floor() as i32) >> 6) != ((b.z.floor() as i32) >> 6)
}

/// Persistent per-batch output buffers (one per tile-aligned batch, reused
/// across ticks in strict ascending `slot` order so Join requires zero sorting
/// and zero allocations).
#[derive(Default)]
pub struct BatchOutput {
    pub effects: EffectBatch,
    pub actions: Vec<AiAction>,
    pub deferred_travel: Vec<DeferredTravelItem>,
    pub serial_residual: Vec<(usize, i32)>,
    /// `(slot, eid, tile_changed)` — `tile_changed` is true iff the entity crossed a 64×64 spatial compaction tile.
    pub moved_slots: Vec<(usize, i32, bool)>,
    pub stats: Tier2EntityStats,
    #[cfg(feature = "fleet-profile")]
    pub batch_wall_ns: u64,
    #[cfg(feature = "fleet-profile")]
    pub batch_cpu_ns: u64,
    #[cfg(feature = "fleet-profile")]
    pub batch_entities: usize,
    #[cfg(feature = "fleet-profile")]
    pub slowest_entity: EntitySlowest,
    actions_hwm: usize,
    deferred_hwm: usize,
    residual_hwm: usize,
    moved_hwm: usize,
}

impl BatchOutput {
    #[inline]
    pub fn clear_for_tick(&mut self) {
        self.effects.clear();
        self.actions.clear();
        self.deferred_travel.clear();
        self.serial_residual.clear();
        self.moved_slots.clear();
        self.stats = Tier2EntityStats::default();
        #[cfg(feature = "fleet-profile")]
        {
            self.batch_wall_ns = 0;
            self.batch_cpu_ns = 0;
            self.batch_entities = 0;
            self.slowest_entity = EntitySlowest::default();
        }
    }

    #[inline]
    pub fn record_hwm(&mut self) {
        self.actions_hwm = self.actions_hwm.max(self.actions.len());
        self.deferred_hwm = self.deferred_hwm.max(self.deferred_travel.len());
        self.residual_hwm = self.residual_hwm.max(self.serial_residual.len());
        self.moved_hwm = self.moved_hwm.max(self.moved_slots.len());
    }

    pub fn maybe_shrink_hwm(&mut self) -> bool {
        fn shrink_vec<T>(v: &mut Vec<T>, hwm: &mut usize) -> bool {
            let floor = (*hwm).max(HWM_VEC_FLOOR);
            *hwm = 0;
            if v.capacity() > floor.saturating_mul(4) {
                v.clear();
                v.shrink_to(floor.saturating_mul(2));
                true
            } else {
                false
            }
        }
        let mut shrunk = self.effects.shrink_if_oversized(HWM_VEC_FLOOR * 4);
        shrunk |= shrink_vec(&mut self.actions, &mut self.actions_hwm);
        shrunk |= shrink_vec(&mut self.deferred_travel, &mut self.deferred_hwm);
        shrunk |= shrink_vec(&mut self.serial_residual, &mut self.residual_hwm);
        shrunk |= shrink_vec(&mut self.moved_slots, &mut self.moved_hwm);
        shrunk
    }
}

// Compile-time Send/Sync verification for parallel engine containers.
const _: () = {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    let _ = assert_send::<MobWorkerScratch>;
    let _ = assert_sync::<MobWorkerScratchPool>;
    let _ = assert_send::<BatchOutput>;
    let _ = assert_sync::<BatchOutput>;
};

// ---------------------------------------------------------------------------
// Stage 0 immutable snapshots (built once per level tick, reused across ticks)
// ---------------------------------------------------------------------------

/// Pre-computed village view for an `IronGolem` or night `Fox`.
#[derive(Default)]
pub(crate) struct GolemVillageView {
    pub sections: HashMap<(i32, i32, i32), i32>,
    pub occupied_pois: HashMap<(i32, i32, i32), Vec<BlockPos>>,
    pub villager_reputation: HashMap<(i32, i32), i32>,
    pub golem_wanters: HashSet<i32>,
}

/// Per-slot Stage 0 pre-classification flags so Pass 1 skips duplicate
/// `is_ticking` / `is_entity_ticking` / `is_serial_residual_mob` checks.
const SLOT_TICKING: u8 = 1 << 0;
const SLOT_SERIAL_RESIDUAL_MOB: u8 = 1 << 1;

/// Reusable Stage 0 immutable per-level snapshot container owned by [`MobAiScratch`].
pub(crate) struct LevelParallelSnapshots {
    pub level_id: LevelId,
    pub tick_count: u64,
    pub game_time: i64,
    pub day_time: i64,
    pub day_timeline: bool,
    pub monsters_burn_now: bool,
    pub rain: bool,
    pub world_raining: bool,
    pub sea_level: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub fast_lava: bool,
    pub difficulty: AiDifficulty,
    pub difficulty_id: i32,
    pub difficulty_damage: damage::Difficulty,
    pub overworld_clock_time: i64,
    pub moon_brightness: f32,
    pub mob_griefing: bool,
    pub pvp: bool,
    pub universal_anger: bool,
    pub sky_darken: i32,
    pub piglins_zombify: bool,
    pub ear_enabled: bool,
    pub tick_inactive_villagers: bool,
    pub item_despawn_rate: i32,
    pub arrow_despawn_rate: i32,
    pub max_arrow_despawn_invuln: i32,
    pub despawn_ranges: beichen_paper::DespawnRanges,
    /// Active Paper `delay-chunk-unloads-by` quit-grace tickets `(center, entity_ticking_radius)`
    /// snapshotted once per level per tick (empty when no player recently quit).
    pub unload_delay_tickets: Vec<(mc_data::math::ChunkPos, i32)>,
    pub feature_mobs: bool,
    pub feature_mob_ai: bool,
    pub adult_villager_schedule: Option<Activity>,
    pub baby_villager_schedule: Option<Activity>,
    pub world_border: Option<BorderBox>,
    pub trading_players: FxHashMap<i32, i32>,
    pub raid_snapshots: FxHashMap<i32, crate::raids::RaidSnapshot>,
    pub villager_home_sections: FxHashMap<i32, (i32, i32, i32)>,
    pub golem_views: FxHashMap<i32, GolemVillageView>,
    pub door_walkers: HashMap<i32, (Option<BlockPos>, BlockPos)>,
    pub warden_anger: FxHashMap<i32, mc_ai::world::WardenAngerView>,
    pub fox_views: FxHashMap<i32, mc_ai::world::FoxView>,
    pub pre_tick_ran: FxHashSet<i32>,
    /// Stage 0 per-slot classification flags (`SLOT_TICKING | SLOT_SERIAL_RESIDUAL_MOB`).
    pub slot_flags: Vec<u8>,
    /// Wire IDs of enchantments in `server.core().enchantments` that carry a
    /// `"minecraft:tick"` effect (typically only `soul_speed` or empty).
    pub tick_enchant_ids: Vec<i32>,
    pub empty_sections: HashMap<(i32, i32, i32), i32>,
    pub empty_pois: HashMap<(i32, i32, i32), Vec<BlockPos>>,
    pub empty_reputation: HashMap<(i32, i32), i32>,
    pub empty_wanters: HashSet<i32>,
    pub empty_walkers: HashMap<i32, (Option<BlockPos>, BlockPos)>,
}

impl Default for LevelParallelSnapshots {
    fn default() -> Self {
        Self {
            level_id: LevelId(0),
            tick_count: 0,
            game_time: 0,
            day_time: 0,
            day_timeline: false,
            monsters_burn_now: false,
            rain: false,
            world_raining: false,
            sea_level: 63,
            min_y: -64,
            max_y: 320,
            fast_lava: false,
            difficulty: AiDifficulty::Normal,
            difficulty_id: 2,
            difficulty_damage: damage::Difficulty::Normal,
            overworld_clock_time: 0,
            moon_brightness: 0.0,
            mob_griefing: true,
            pvp: true,
            universal_anger: false,
            sky_darken: 0,
            piglins_zombify: true,
            ear_enabled: false,
            tick_inactive_villagers: true,
            item_despawn_rate: 6000,
            arrow_despawn_rate: 1200,
            max_arrow_despawn_invuln: -1,
            despawn_ranges: beichen_paper::DespawnRanges::default(),
            unload_delay_tickets: Vec::new(),
            feature_mobs: true,
            feature_mob_ai: true,
            adult_villager_schedule: None,
            baby_villager_schedule: None,
            world_border: None,
            trading_players: FxHashMap::default(),
            raid_snapshots: FxHashMap::default(),
            villager_home_sections: FxHashMap::default(),
            golem_views: FxHashMap::default(),
            door_walkers: HashMap::new(),
            warden_anger: FxHashMap::default(),
            fox_views: FxHashMap::default(),
            pre_tick_ran: FxHashSet::default(),
            slot_flags: Vec::new(),
            tick_enchant_ids: Vec::new(),
            empty_sections: HashMap::new(),
            empty_pois: HashMap::new(),
            empty_reputation: HashMap::new(),
            empty_wanters: HashSet::new(),
            empty_walkers: HashMap::new(),
        }
    }
}

impl LevelParallelSnapshots {
    fn clear_maps(&mut self) {
        self.trading_players.clear();
        self.raid_snapshots.clear();
        self.villager_home_sections.clear();
        self.golem_views.clear();
        self.door_walkers.clear();
        self.warden_anger.clear();
        self.fox_views.clear();
        self.pre_tick_ran.clear();
        self.slot_flags.clear();
    }
}

// ---------------------------------------------------------------------------
// `CachedWorld4x4`-backed `MobWorld` + `ProjectileCachedWorld4x4`
// ---------------------------------------------------------------------------

struct ProjectileCachedWorld4x4<'a, 'w> {
    cached: &'a CachedWorld4x4<'w>,
    border: Option<BorderBox>,
}

impl BlockGetter for ProjectileCachedWorld4x4<'_, '_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.cached.block_state(pos)
    }

    #[inline]
    fn moving_piston_shapes(&self, pos: BlockPos) -> Option<Vec<Aabb>> {
        self.cached.moving_piston_shapes(pos)
    }

    #[inline]
    fn world_border(&self) -> Option<BorderBox> {
        self.border
    }

    #[inline]
    fn collision_border(&self) -> Option<BorderBox> {
        self.border
    }
}

struct ParallelMobWorld<'a, 'w> {
    level_id: LevelId,
    cached: &'a CachedWorld4x4<'w>,
    players: &'a FxHashMap<i32, Player>,
    player_uuid_index: &'a FxHashMap<uuid::Uuid, i32>,
    mobs: &'a [EntityRef],
    vehicles: &'a [EntityRef],
    llama_caravan: &'a FxHashMap<i32, mc_ai::world::LlamaCaravanView>,
    ally: &'a ally::AllyTable,
    mob_eid: i32,
    mob_type: u16,
    query: &'a MobQueryIndex,
    difficulty: AiDifficulty,
    scoreboard: &'a beichen_state::scoreboard::Scoreboard,
    pvp: bool,
    game_time: i64,
    mob_griefing: bool,
    universal_anger: bool,
    sky_darken: i32,
    rng: mc_ai::SimpleRng,
    raids: Option<&'a crate::raids::RaidsState>,
    home_pois: &'a [BlockPos],
    village_sections: &'a HashMap<(i32, i32, i32), i32>,
    occupied_pois: &'a HashMap<(i32, i32, i32), Vec<BlockPos>>,
    villager_reputation: &'a HashMap<(i32, i32), i32>,
    golem_wanters: &'a HashSet<i32>,
    door_walkers: &'a HashMap<i32, (Option<BlockPos>, BlockPos)>,
    scheduled_activity: Option<Activity>,
    trading_player: Option<i32>,
    display_offers: Vec<mc_ai::world::DisplayOffer>,
    dimension: &'a mc_protocol::Identifier,
    raining: bool,
    knobs: &'a beichen_paper::Knobs,
    server_lagging: bool,
}

impl ParallelMobWorld<'_, '_> {
    #[inline]
    fn live_player(&self, eid: i32) -> Option<EntityRef> {
        self.players
            .get(&eid)
            .filter(|p| p.level == self.level_id && !p.dead)
            .map(player_entity_ref)
    }

    #[inline]
    fn ally_patch(&self, e: &mut EntityRef) {
        e.is_allied = self
            .ally
            .allied(self.mob_eid, self.mob_type, e.id, e.type_id);
    }
}

impl BlockGetter for ParallelMobWorld<'_, '_> {
    #[inline]
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.cached.block_state(pos)
    }
}

impl MobWorld for ParallelMobWorld<'_, '_> {
    #[inline]
    fn min_y(&self) -> i32 {
        self.cached.world().range.min_y
    }
    #[inline]
    fn max_y(&self) -> i32 {
        self.cached.world().range.max_y()
    }
    #[inline]
    fn game_time(&self) -> i64 {
        self.game_time
    }
    #[inline]
    fn paper_sensor_rate(&self, mob_type: &str, sensor: &str) -> Option<i64> {
        let short = mob_type.strip_prefix("minecraft:").unwrap_or(mob_type);
        self.knobs
            .paper_world
            .tick_rates
            .sensor_rate(short, sensor)
            .map(i64::from)
    }
    #[inline]
    fn update_pathfinding_on_block_update(&self) -> bool {
        self.knobs.paper_world.update_pathfinding_on_block_update
    }
    #[inline]
    fn zombies_target_turtle_eggs(&self) -> bool {
        self.knobs.paper_world.zombies_target_turtle_eggs
    }
    #[inline]
    fn dolphin_disable_treasure_searching(&self) -> bool {
        self.knobs.purpur.dolphin_disable_treasure_searching
    }
    #[inline]
    fn zombie_aggressive_towards_villager(&self) -> bool {
        !self.server_lagging || self.knobs.purpur.zombie_aggressive_towards_villager_when_lagging
    }
    #[inline]
    fn home_pois(&self) -> &[BlockPos] {
        self.home_pois
    }
    #[inline]
    fn dimension_key(&self) -> u8 {
        self.level_id.0
    }
    #[inline]
    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        self.door_walkers.get(&id).copied()
    }
    #[inline]
    fn scheduled_activity(&self) -> Option<Activity> {
        self.scheduled_activity
    }
    #[inline]
    fn trading_player(&self) -> Option<i32> {
        self.trading_player
    }
    #[inline]
    fn display_offers(&self) -> &[mc_ai::world::DisplayOffer] {
        &self.display_offers
    }

    fn player_has_hero_of_the_village(&self, player: i32) -> bool {
        self.players
            .get(&player)
            .map(|p| {
                p.effects
                    .values()
                    .any(|i| i.effect_data().name == "minecraft:hero_of_the_village")
            })
            .unwrap_or(false)
    }

    fn hive_view(&self, pos: BlockPos) -> Option<mc_ai::world::HiveView> {
        self.cached.world().beehive(pos).map(|h| mc_ai::world::HiveView {
            full: h.is_full(),
            near_fire: beichen_world::beehive::is_fire_nearby_with(
                |p| self.cached.block_state(p),
                pos,
            ),
        })
    }

    #[inline]
    fn is_raining(&self) -> bool {
        self.raining
    }

    fn bees_stay_in_hive(&self, pos: BlockPos) -> bool {
        let dimension = self.dimension.to_string();
        let biome = self
            .cached
            .world()
            .biome_at(pos)
            .and_then(mc_world::biome_name)
            .unwrap_or("minecraft:plains");
        beichen_world::environment::bees_stay_in_hive(
            &dimension,
            biome,
            self.cached.world().level_dat.time_of_day.rem_euclid(24000),
            self.raining,
        )
    }

    fn owner_view(&self, owner: u128) -> Option<mc_ai::world::OwnerView> {
        let eid = *self.player_uuid_index.get(&uuid::Uuid::from_u128(owner))?;
        self.players
            .get(&eid)
            .filter(|p| p.level == self.level_id)
            .map(|p| mc_ai::world::OwnerView {
                sleeping: p.sleeping_pos.is_some(),
                sleep_timer: p.sleep_timer,
                block: BlockPos::new(
                    p.pos.x.floor() as i32,
                    p.pos.y.floor() as i32,
                    p.pos.z.floor() as i32,
                ),
                feet: p.pos,
                spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
                flying: p.is_flying,
                last_hurt_by_mob: p.last_hurt_by_mob,
                last_hurt_mob: p.last_hurt_mob,
                damage_retaliable: p
                    .last_damage
                    .is_some_and(|(stamp, no_wolf)| !no_wolf && self.game_time - stamp <= 100),
                in_water: sample_mob_fluids(self.cached, p.pos, 0.6).0,
                in_powder_snow: p.is_in_powder_snow,
                bb: (0.6, 1.8),
            })
    }

    fn owner_eid(&self, owner: u128) -> Option<i32> {
        let eid = *self.player_uuid_index.get(&uuid::Uuid::from_u128(owner))?;
        self.players
            .get(&eid)
            .filter(|p| p.level == self.level_id)
            .map(|p| p.eid)
    }

    fn owner_can_harm(&self, owner: u128, target: &EntityRef) -> bool {
        if !target.is_player {
            return true;
        }
        let Some(&owner_eid) = self.player_uuid_index.get(&uuid::Uuid::from_u128(owner)) else {
            return true;
        };
        let Some(owner) = self
            .players
            .get(&owner_eid)
            .filter(|p| p.level == self.level_id)
        else {
            return true;
        };
        let Some(target) = self.players.get(&target.id) else {
            return true;
        };
        self.pvp
            && self
                .scoreboard
                .can_harm(&owner.identity.name, &target.identity.name)
    }

    fn chest_open(&self, pos: BlockPos) -> bool {
        self.players.values().any(|p| {
            p.level == self.level_id
                && p.open_menu.as_ref().is_some_and(|m| match &m.kind {
                    beichen_menu::MenuKind::Chest { pos: a, pos2, .. } => {
                        *a == pos || *pos2 == Some(pos)
                    }
                    _ => false,
                })
        })
    }

    fn cat_waking_up_gift_chance(&self, _pos: BlockPos) -> f32 {
        beichen_world::environment::cat_waking_up_gift_chance(
            self.cached.world().level_dat.time_of_day.rem_euclid(24000),
        )
    }

    fn nearby_raid(&self, pos: BlockPos) -> Option<mc_ai::world::RaidView> {
        let state = self.raids?;
        let mut best: Option<&crate::raids::Raid> = None;
        let mut best_d = crate::raids::VALID_RAID_RADIUS_SQR;
        for raid in state.raids.values() {
            if !raid.is_active() {
                continue;
            }
            let center = raid.center();
            let dx = (center.x - pos.x) as f64;
            let dy = (center.y - pos.y) as f64;
            let dz = (center.z - pos.z) as f64;
            let d = dx * dx + dy * dy + dz * dz;
            if d < best_d {
                best_d = d;
                best = Some(raid);
            }
        }
        best.map(|raid| mc_ai::world::RaidView {
            active: raid.is_active(),
            first_wave_spawned: raid.has_first_wave_spawned(),
            between_waves: raid.is_between_waves(),
            stopped: raid.is_stopped(),
            victory: raid.is_victory(),
            loss: raid.is_loss(),
        })
    }

    fn sections_to_village(&self, section: mc_ai::world::SectionPos) -> i32 {
        self.village_sections
            .get(&(section.x, section.y, section.z))
            .copied()
            .unwrap_or(7)
    }

    fn pois_in_range(&self, center: BlockPos, _radius: i32) -> Vec<BlockPos> {
        self.occupied_pois
            .get(&(center.x, center.y, center.z))
            .cloned()
            .unwrap_or_default()
    }

    fn villager_wants_golem(&self, villager: i32) -> bool {
        self.golem_wanters.contains(&villager)
    }

    fn player_villager_reputation(&self, villager: i32, player: i32) -> i32 {
        self.villager_reputation
            .get(&(villager, player))
            .copied()
            .unwrap_or(0)
    }

    fn nearby_entities(&self, origin: Vec3, range: f64) -> Vec<EntityRef> {
        let r = range.abs();
        let r2 = range * range;
        let mut out = Vec::new();
        self.query.collect(
            (origin.x - r, origin.z - r),
            (origin.x + r, origin.z + r),
            self.mobs,
            |eid| self.live_player(eid),
            |e| e.distance_to_sqr(origin) <= r2,
            &mut out,
        );
        for e in out.iter_mut() {
            self.ally_patch(e);
        }
        out
    }

    fn for_each_player(&self, origin: Vec3, range: f64, visit: &mut dyn FnMut(&EntityRef)) {
        if range.is_finite() {
            let r2 = range * range;
            self.query.visit_players(
                (origin.x - range, origin.z - range),
                (origin.x + range, origin.z + range),
                |eid, px, pz| {
                    let dx = origin.x - px;
                    let dz = origin.z - pz;
                    if dx * dx + dz * dz > r2 {
                        return;
                    }
                    let Some(player) = self.players.get(&eid) else { return };
                    if player.level != self.level_id || player.dead {
                        return;
                    }
                    let dy = origin.y - player.pos.y;
                    if dx * dx + dy * dy + dz * dz <= r2 {
                        let mut r = player_entity_ref(player);
                        self.ally_patch(&mut r);
                        visit(&r);
                    }
                },
            );
            return;
        }
        for player in self.players.values() {
            if player.level == self.level_id && !player.dead {
                let mut r = player_entity_ref(player);
                self.ally_patch(&mut r);
                visit(&r);
            }
        }
    }

    fn entities_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
        let m = mc_ai::world::ENTITY_SEARCH_MARGIN;
        let mut out = Vec::new();
        self.query.collect(
            (center.x - dx - m, center.z - dz - m),
            (center.x + dx + m, center.z + dz + m),
            self.mobs,
            |eid| self.live_player(eid),
            |e| mc_ai::world::entity_box_meets(e, center, dx, dy, dz),
            &mut out,
        );
        for e in out.iter_mut() {
            self.ally_patch(e);
        }
        out
    }

    fn vehicles_in_box(&self, center: Vec3, dx: f64, dy: f64, dz: f64) -> Vec<EntityRef> {
        self.vehicles
            .iter()
            .filter(|e| mc_ai::world::entity_box_meets(e, center, dx, dy, dz))
            .copied()
            .collect()
    }

    fn entity_ref(&self, id: i32) -> Option<EntityRef> {
        if let Some(p) = self.players.get(&id)
            && p.level == self.level_id
        {
            let mut r = player_entity_ref(p);
            self.ally_patch(&mut r);
            return Some(r);
        }
        let mut r = self.query.mob_index(id).and_then(|i| self.mobs.get(i)).copied()?;
        self.ally_patch(&mut r);
        Some(r)
    }

    fn player_left_level(&self, id: i32) -> bool {
        !self.players.get(&id).is_some_and(|p| p.level == self.level_id)
    }

    fn mob_removed(&self, id: i32) -> bool {
        self.query.mob_index(id).is_none()
    }

    fn llama_caravan(&self, id: i32) -> Option<mc_ai::world::LlamaCaravanView> {
        self.llama_caravan.get(&id).copied()
    }

    fn nearest_map_structure(&self, tag: &str, from: BlockPos, radius: i32) -> Option<BlockPos> {
        let generator = self.cached.world().generator.as_ref()?;
        beichen_gameplay_world::maps::locate::find_nearest_map_structure(
            generator,
            &|_: ChunkPos, _: &str| false,
            from,
            tag,
            radius,
            false,
        )
        .map(|located| located.pos)
    }

    fn controlling_player_of(&self, vehicle: i32) -> Option<i32> {
        self.players
            .iter()
            .find(|(_, p)| p.level == self.level_id && p.vehicle == Some(vehicle))
            .map(|(id, _)| *id)
    }

    fn is_being_stared_by(&self, player: i32, feet: Vec3, gaze_y: f64) -> bool {
        let Some(p) = self
            .players
            .get(&player)
            .filter(|p| p.level == self.level_id)
        else {
            return false;
        };
        enderman::stares(self.cached, feet, gaze_y, p)
    }

    fn player_follow_view(&self, id: i32) -> Option<mc_ai::world::PlayerFollowView> {
        let p = self.players.get(&id).filter(|p| p.level == self.level_id)?;
        let s = p.last_known_speed;
        Some(mc_ai::world::PlayerFollowView {
            pos: p.pos,
            is_passenger: p.vehicle.is_some(),
            moved_horizontally: (s.x * s.x + s.z * s.z).sqrt() > 9.999999747378752e-6,
            y_rot: p.y_rot,
        })
    }

    fn player_is_swimming(&self, id: i32) -> bool {
        self.players.get(&id).is_some_and(|p| {
            p.level == self.level_id
                && p.shared_flag_bits & beichen_player::shared_flags::SWIMMING != 0
        })
    }

    fn has_line_of_sight(&self, from: Vec3, to: Vec3) -> bool {
        mc_physics::clip_blocks(
            from,
            to,
            self.cached,
            mc_physics::ShapeMode::Collider,
            mc_physics::FluidMode::None,
        )
        .is_none()
    }

    fn can_reach_block_outline(&self, from: Vec3, to: Vec3, target: BlockPos) -> bool {
        match mc_physics::clip_blocks(
            from,
            to,
            self.cached,
            mc_physics::ShapeMode::Outline,
            mc_physics::FluidMode::None,
        ) {
            None => true,
            Some(hit) => hit.pos == target,
        }
    }

    #[inline]
    fn can_see_sky(&self, pos: BlockPos) -> bool {
        cached_can_see_sky(self.cached, pos)
    }

    #[inline]
    fn motion_blocking_height(&self, x: i32, z: i32) -> i32 {
        match self.cached.chunk(ChunkPos::new(x >> 4, z >> 4)) {
            Some(lc) => {
                lc.chunk
                    .motion_blocking_first_available((x & 15) as usize, (z & 15) as usize)
                    - 1
            }
            None => self.min_y(),
        }
    }

    #[inline]
    fn walk_target_value(&self, pos: BlockPos) -> f32 {
        0.5 - cached_light_magic_value(self.cached, pos, self.sky_darken) as f32
    }

    #[inline]
    fn difficulty(&self) -> AiDifficulty {
        self.difficulty
    }
    #[inline]
    fn mob_griefing(&self) -> bool {
        self.mob_griefing
    }
    #[inline]
    fn universal_anger(&self) -> bool {
        self.universal_anger
    }
    #[inline]
    fn random(&mut self) -> &mut dyn RandomSource {
        &mut self.rng
    }
}

// ---------------------------------------------------------------------------
// `CachedWorld4x4` pure query helpers
// ---------------------------------------------------------------------------

#[inline]
fn cached_can_see_sky(cached: &CachedWorld4x4<'_>, pos: BlockPos) -> bool {
    match cached.chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4)) {
        Some(lc) => {
            let hm = mc_world::heightmap::HeightmapKind::MotionBlocking as usize;
            lc.chunk.heightmaps[hm].first_available((pos.x & 15) as usize, (pos.z & 15) as usize)
                <= pos.y
        }
        None => false,
    }
}

#[inline]
fn cached_light_magic_value(cached: &CachedWorld4x4<'_>, pos: BlockPos, sky_darken: i32) -> f64 {
    let (sky, block) = crate::spawning::cached_light_pair_fast(cached.world(), cached, pos);
    let raw = block.max(sky - sky_darken);
    magic_value_of(raw, cached.world().ambient_light) as f64
}

#[inline]
fn cached_is_raining_at(
    cached: &CachedWorld4x4<'_>,
    raining: bool,
    pos: BlockPos,
    sea_level: i32,
) -> bool {
    if !raining || !cached_can_see_sky(cached, pos) {
        return false;
    }
    let Some(biome) = cached
        .chunk(ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .and_then(|lc| crate::spawning::chunk_biome_at(&lc.chunk, pos))
    else {
        return false;
    };
    let Some(climate) = mc_worldgen::biome_source::biome_climates().get(biome as usize) else {
        return false;
    };
    climate.has_precipitation
        && !mc_worldgen::feature::climate::cold_enough_to_snow(
            biome, pos.x, pos.y, pos.z, sea_level,
        )
}

#[inline]
fn cached_mob_in_rain(
    cached: &CachedWorld4x4<'_>,
    e: &NonPlayerEntity,
    world_raining: bool,
    sea_level: i32,
) -> bool {
    if !world_raining {
        return false;
    }
    let h = match &e.data {
        EntData::Mob(mob) => mob.dims().1 as f64,
        _ => 0.0,
    };
    let feet_y = e.pos.y - h / 2.0;
    let feet = BlockPos::new(
        e.pos.x.floor() as i32,
        feet_y.floor() as i32,
        e.pos.z.floor() as i32,
    );
    let top = BlockPos::new(feet.x, (feet_y + h).floor() as i32, feet.z);
    cached_is_raining_at(cached, world_raining, feet, sea_level)
        || cached_is_raining_at(cached, world_raining, top, sea_level)
}

/// O(1) section-level dry check: returns `true` when every block in the inclusive
/// range `[x0..=x1] × [y0..=y1] × [z0..=z1]` lies inside 1–2 vertically adjacent
/// sections of the same chunk and all of those sections have `fluid_count == 0`.
/// Skips 12+ `CachedWorld4x4::block_state` / `dyn BlockGetter` virtual calls on ~85%
/// of land mobs.
#[inline]
fn section_range_has_no_fluid(
    cached: &CachedWorld4x4<'_>,
    x0: i32,
    x1: i32,
    y0: i32,
    y1: i32,
    z0: i32,
    z1: i32,
) -> bool {
    let cx = x0 >> 4;
    let cz = z0 >> 4;
    if (x1 >> 4) != cx || (z1 >> 4) != cz {
        return false;
    }
    let sy0 = y0 >> 4;
    let sy1 = y1 >> 4;
    if sy1 - sy0 > 1 {
        return false;
    }
    let Some(lc) = cached.chunk(ChunkPos::new(cx, cz)) else {
        return true;
    };
    let s0_dry = lc
        .chunk
        .section_index(y0)
        .and_then(|i| lc.chunk.sections[i].as_deref())
        .is_none_or(|s| s.fluid_count == 0);
    if !s0_dry {
        return false;
    }
    if sy1 == sy0 {
        return true;
    }
    lc.chunk
        .section_index(y1)
        .and_then(|i| lc.chunk.sections[i].as_deref())
        .is_none_or(|s| s.fluid_count == 0)
}

#[inline]
fn cached_is_in_wall(cached: &CachedWorld4x4<'_>, eye: Vec3, width: f64) -> bool {
    let half = width * 0.4;
    let (min_x, max_x) = (eye.x - half, eye.x + half);
    let (min_z, max_z) = (eye.z - half, eye.z + half);
    let (min_y, max_y) = (eye.y - 0.5e-6, eye.y + 0.5e-6);
    let box_ = Aabb::new(min_x, min_y, min_z, max_x, max_y, max_z);
    for bx in (min_x.floor() as i32)..=(max_x.floor() as i32) {
        for by in (min_y.floor() as i32)..=(max_y.floor() as i32) {
            for bz in (min_z.floor() as i32)..=(max_z.floor() as i32) {
                let state = cached.block_state(BlockPos::new(bx, by, bz));
                if state.is_air() || !state.physics().is_suffocating {
                    continue;
                }
                for s in state.collision_shape() {
                    let shifted = Aabb::new(
                        s.min_x + bx as f64,
                        s.min_y + by as f64,
                        s.min_z + bz as f64,
                        s.max_x + bx as f64,
                        s.max_y + by as f64,
                        s.max_z + bz as f64,
                    );
                    if box_.intersects(&shifted) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[inline]
fn entity_aabb_of(kind: EntityKind, pos: Vec3) -> Aabb {
    let (w, h) = kind.dims();
    Aabb::new(
        pos.x - w as f64 / 2.0,
        pos.y - h as f64 / 2.0,
        pos.z - w as f64 / 2.0,
        pos.x + w as f64 / 2.0,
        pos.y + h as f64 / 2.0,
        pos.z + w as f64 / 2.0,
    )
}

const ETF_FIRE_IMMUNE: u8 = 1 << 0;
const ETF_CAN_FREEZE: u8 = 1 << 1;
const ETF_ALLOWED_IN_PEACEFUL: u8 = 1 << 2;
const ETF_INVERTED_HEAL_HARM: u8 = 1 << 3;

/// Per-protocol-id static entity flags derived once from `vanilla-data`,
/// replacing repeated `type_name()` -> `EntityType::from_name` / `tags::contains`
/// string hash lookups on every mob tick.
static ENTITY_TYPE_FLAGS: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
    mc_data::registry::registry_table("minecraft:entity_type")
        .into_iter()
        .flat_map(|reg| reg.entries_by_id.iter().enumerate())
        .map(|(pid, name)| {
            let mut flags = 0u8;
            if let Some(t) = mc_data::entity::EntityType::from_name(name) {
                let rec = t.record();
                if rec.fire_immune {
                    flags |= ETF_FIRE_IMMUNE;
                }
                if rec.allowed_in_peaceful {
                    flags |= ETF_ALLOWED_IN_PEACEFUL;
                }
                if effects::is_inverted_heal_and_harm(t) {
                    flags |= ETF_INVERTED_HEAL_HARM;
                }
            } else {
                flags |= ETF_ALLOWED_IN_PEACEFUL;
            }
            if !mc_data::tags::contains("minecraft:entity_type", "immune_to_freezing", pid as u16) {
                flags |= ETF_CAN_FREEZE;
            }
            flags
        })
        .collect()
});

#[inline(always)]
fn entity_type_flags(type_id: u16) -> u8 {
    ENTITY_TYPE_FLAGS
        .get(type_id as usize)
        .copied()
        .unwrap_or(ETF_ALLOWED_IN_PEACEFUL | ETF_CAN_FREEZE)
}

#[inline]
fn entity_fire_immune_local(e: &NonPlayerEntity) -> bool {
    match &e.data {
        EntData::Tnt { .. } | EntData::AreaCloud { .. } => true,
        EntData::Item { stack, .. } => {
            !health::mk_simple_source("minecraft:in_fire").item_can_be_hurt_by(stack.item)
        }
        EntData::Mob(mob) => (entity_type_flags(mob.type_id()) & ETF_FIRE_IMMUNE) != 0,
        _ => false,
    }
}

#[inline(always)]
fn entity_can_freeze_fast(e: &NonPlayerEntity) -> bool {
    let type_ok = match e.kind {
        EntityKind::Mob(type_id) => (entity_type_flags(type_id) & ETF_CAN_FREEZE) != 0,
        other => entity_can_freeze(other.type_name()),
    };
    if !type_ok {
        return false;
    }
    match &e.data {
        EntData::Mob(m) => !beichen_state::entity_util::has_freeze_immune_wearable(&m.living.equipment),
        _ => true,
    }
}

#[inline(always)]
fn mob_pushed_by_fluid_variant(variant: &MobVariant) -> bool {
    !matches!(
        variant,
        MobVariant::Squid { .. }
            | MobVariant::GlowSquid { .. }
            | MobVariant::Dolphin { .. }
            | MobVariant::Cod { .. }
            | MobVariant::Salmon { .. }
            | MobVariant::TropicalFish { .. }
            | MobVariant::Pufferfish { .. }
            | MobVariant::Tadpole { .. }
            | MobVariant::Guardian { .. }
            | MobVariant::ElderGuardian { .. }
            | MobVariant::Turtle { .. }
            | MobVariant::Frog { .. }
            | MobVariant::Axolotl { .. }
            | MobVariant::Nautilus { .. }
            | MobVariant::ZombieNautilus { .. }
    )
}

#[inline(always)]
fn is_loot_picker_variant(variant: &MobVariant) -> bool {
    matches!(
        variant,
        MobVariant::Piglin { .. }
            | MobVariant::PiglinBrute { .. }
            | MobVariant::SulfurCube { .. }
            | MobVariant::Villager { .. }
            | MobVariant::Dolphin { .. }
            | MobVariant::Fox { .. }
            | MobVariant::Zombie { .. }
            | MobVariant::Husk { .. }
            | MobVariant::Drowned { .. }
            | MobVariant::ZombieVillager { .. }
            | MobVariant::ZombifiedPiglin { .. }
            | MobVariant::Skeleton
            | MobVariant::Stray
            | MobVariant::Bogged { .. }
            | MobVariant::WitherSkeleton
    )
}

#[inline(always)]
fn burns_in_daylight_variant(variant: &MobVariant) -> bool {
    matches!(
        variant,
        MobVariant::Zombie { .. }
            | MobVariant::ZombieVillager { .. }
            | MobVariant::Drowned { .. }
            | MobVariant::Skeleton
            | MobVariant::Stray
            | MobVariant::Bogged { .. }
            | MobVariant::WitherSkeleton
    )
}

#[inline]
fn mob_has_ticking_enchantment(mob: &MobData, tick_enchant_ids: &[i32]) -> bool {
    if tick_enchant_ids.is_empty() {
        return false;
    }
    const EQ_SLOTS: [usize; 8] = [
        SLOT_MAINHAND,
        SLOT_OFFHAND,
        SLOT_FEET,
        SLOT_LEGS,
        SLOT_CHEST,
        SLOT_HEAD,
        SLOT_BODY,
        SLOT_SADDLE,
    ];
    for idx in EQ_SLOTS {
        let s = &mob.living.equipment[idx];
        if s.is_empty() || s.patch.added().is_empty() {
            continue;
        }
        if let Some(mc_protocol::item::DataComponent::Enchantments(list)) =
            s.patch.get(mc_data::components::ENCHANTMENTS)
        {
            if list.iter().any(|&(eid, _)| tick_enchant_ids.contains(&eid)) {
                return true;
            }
        }
    }
    false
}

#[inline(always)]
fn is_custom_travel_variant(variant: &MobVariant) -> bool {
    matches!(
        variant,
        MobVariant::HappyGhast { .. }
            | MobVariant::Shulker { .. }
            | MobVariant::Guardian { .. }
            | MobVariant::ElderGuardian { .. }
    )
}

#[inline(always)]
fn needs_server_post_travel_variant(variant: &MobVariant) -> bool {
    matches!(
        variant,
        MobVariant::Slime { .. }
            | MobVariant::MagmaCube { .. }
            | MobVariant::SulfurCube { .. }
            | MobVariant::Enderman { .. }
            | MobVariant::Strider { .. }
            | MobVariant::Squid { .. }
            | MobVariant::GlowSquid { .. }
            | MobVariant::Pufferfish { .. }
            | MobVariant::Fox { .. }
            | MobVariant::Vex { .. }
            | MobVariant::ElderGuardian { .. }
            | MobVariant::Shulker { .. }
            | MobVariant::SnowGolem { .. }
            | MobVariant::Villager { .. }
            | MobVariant::Warden { .. }
            | MobVariant::ZombieVillager { .. }
            | MobVariant::WanderingTrader { .. }
    )
}

/// True iff this mob has a `pre_tick` hook that requires `&mut MobHost`
/// (as opposed to no `pre_tick` or a pure-local `pre_tick`).
#[inline]
fn needs_stage0_pre_tick(e: &NonPlayerEntity, mob: &MobData, universal_anger: bool) -> bool {
    match mob.variant {
        MobVariant::Creeper { swell, fuse, ignited, .. } => swell != 0 || fuse != 0 || ignited,
        // Continue through the first dry tick so the tracker can cancel.
        MobVariant::Skeleton => e.is_in_powder_snow || mob.converting || mob.affliction_time >= 0,
        // `TraderLlama`'s despawn countdown (`horse::trader_llama_despawn_tick`)
        // discards through `remove_entity`, which the pure-local parallel
        // `pre_tick` cannot do — it must run on the server-mutating Stage 0
        // path (`core::tick::pre_tick` → `horse::pre_tick`, as on the serial
        // path). Gated on the two countdowns that function actually
        // advances: an untamed `despawn_delay > 0` (a tamed llama or a
        // natural/summoned `despawn_delay == 0` never counts down, exactly
        // as vanilla) or a live `stand_counter`. A leashed llama never
        // reaches this predicate — `is_serial_residual_mob` claims it
        // first and the serial `pre_tick` holds its countdown while any
        // resolved leash holder (trader, player, or knot) is attached.
        MobVariant::TraderLlama { tame, despawn_delay, stand_counter, .. } => {
            (!tame && despawn_delay > 0) || stand_counter > 0
        }
        MobVariant::Wolf { .. }
        | MobVariant::ZombifiedPiglin { .. }
        | MobVariant::Enderman { .. }
        | MobVariant::IronGolem { .. }
        | MobVariant::PolarBear { .. } => {
            universal_anger || neutral::persistent_target(mob).is_some()
        }
        MobVariant::Pufferfish { .. }
        | MobVariant::Endermite { .. }
        | MobVariant::Vex { .. }
        | MobVariant::Witch { .. }
        | MobVariant::Blaze { .. }
        | MobVariant::Strider { .. }
        | MobVariant::Guardian { .. }
        | MobVariant::ElderGuardian { .. }
        | MobVariant::SulfurCube { .. }
        | MobVariant::Nautilus { .. }
        | MobVariant::ZombieNautilus { .. }
        | MobVariant::Dolphin { .. }
        | MobVariant::Camel { .. }
        | MobVariant::CamelHusk { .. }
        | MobVariant::Wither { .. }
        | MobVariant::Panda { .. }
        | MobVariant::Ravager { .. }
        | MobVariant::Warden { .. }
        | MobVariant::Breeze { .. }
        | MobVariant::Bee { .. }
        | MobVariant::Allay { .. }
        | MobVariant::Goat { .. }
        | MobVariant::Frog { .. }
        | MobVariant::Axolotl { .. }
        | MobVariant::Armadillo { .. }
        | MobVariant::Sniffer { .. }
        | MobVariant::Tadpole { .. }
        | MobVariant::Creaking { .. }
        | MobVariant::CopperGolem { .. }
        | MobVariant::HappyGhast { .. } => true,
        _ => false,
    }
}

/// True iff this entity is a genuine multi-entity/interactive serial residual
/// (<1–2% in normal workloads).
fn is_serial_residual_mob(
    e: &NonPlayerEntity,
    mob: &MobData,
    snapshots: &LevelParallelSnapshots,
    item_grid: &ItemGrid,
) -> bool {
    if e.vehicle.is_some()
        || !e.passengers.is_empty()
        || mob.converting
        || mob.living.fall_flying
        || mob.leash.is_some()
        || e.portal_process.is_some()
        || (!snapshots.trading_players.is_empty() && snapshots.trading_players.contains_key(&e.eid))
        || mob_has_ticking_enchantment(mob, &snapshots.tick_enchant_ids)
    {
        return true;
    }
    // Parrots draw from `level.world_ticks.random` in `parrot_ai_step_preamble`.
    // Skeleton horses with an active trap check player proximity & summon lightning.
    if matches!(
        mob.variant,
        MobVariant::Parrot { .. } | MobVariant::SkeletonHorse { trap: true, .. }
    ) {
        return true;
    }
    // Loot pickers with an actual item entity in their cell range run `mob_pickup_pass`.
    if snapshots.mob_griefing && is_loot_picker_variant(&mob.variant) {
        let can_pick = if matches!(mob.variant, MobVariant::SulfurCube { .. }) {
            !crate::mobs::sulfur_cube::has_body_item(mob)
        } else {
            mob.can_pick_up_loot
        };
        if can_pick {
            let (w, _) = mob.dims();
            let hw = w as f64 * 0.5 + 1.25;
            if item_grid.has_any_in_cell_range(
                (e.pos.x - hw, e.pos.z - hw),
                (e.pos.x + hw, e.pos.z + hw),
            ) {
                return true;
            }
        }
    }
    false
}

/// Compute villager scheduled activity for a given `(day_time % 24000, is_baby)`
/// once in Stage 0 without per-villager timeline lookups.
fn villager_schedule_at(day_time: i64, baby: bool) -> Option<Activity> {
    let track = if baby {
        "gameplay/baby_villager_activity"
    } else {
        "gameplay/villager_activity"
    };
    let name = beichen_world::environment::timeline_str(
        "minecraft:villager_schedule",
        track,
        day_time.rem_euclid(24000),
    )?;
    Some(match name {
        "minecraft:idle" => Activity::Idle,
        "minecraft:work" => Activity::Work,
        "minecraft:meet" => Activity::Meet,
        "minecraft:play" => Activity::Play,
        "minecraft:rest" => Activity::Rest,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Entry Point: `tick_level_entities_parallel`
// ---------------------------------------------------------------------------

/// Execute one level's entity simulation using the unified `EffectBatch`-backed
/// Tier 2 parallel engine.
pub fn tick_level_entities_parallel(
    server: &mut beichen_state::ServerState,
    li: usize,
    lid: LevelId,
) {
    let Some(pool) = server.tier2().pool_arc() else {
        return;
    };
    let num_threads = server.tier2().threads().max(1);
    let tick_count = server.core().tick_count;

    // -----------------------------------------------------------------------
    // Stage 0: Build immutable per-level snapshots once on the tick thread
    // -----------------------------------------------------------------------
    #[cfg(feature = "fleet-profile")]
    let (stage0_t0, stage0_c0) = (
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );
    let mut snapshots = std::mem::take(&mut server.mob_ai_mut().parallel_snapshots);
    snapshots.clear_maps();
    {
        let core = server.core();
        let lvl = &server.worlds().levels[li];
        let lk = server.level_knobs(lid);
        let day_time = lvl.world.level_dat.time_of_day;
        let day_timeline = lvl.spec.day_timeline;
        snapshots.level_id = lid;
        snapshots.tick_count = tick_count;
        snapshots.game_time = lvl.world_ticks.game_time();
        snapshots.day_time = day_time;
        snapshots.day_timeline = day_timeline;
        snapshots.monsters_burn_now = day_timeline && monsters_burn(day_time);
        snapshots.rain = core.weather_rain;
        snapshots.world_raining = lvl.world.weather.raining;
        snapshots.sea_level = lvl.spec.sea_level;
        snapshots.min_y = lvl.spec.min_y;
        snapshots.max_y = lvl.spec.max_y;
        snapshots.fast_lava = lvl.spec.fast_lava;
        snapshots.difficulty = difficulty_of(&core.config);
        snapshots.difficulty_id = core.config.difficulty_id() as i32;
        snapshots.difficulty_damage = health::difficulty_damage(server);
        snapshots.overworld_clock_time = crate::spawning::overworld_clock_time(server);
        snapshots.moon_brightness = crate::spawning::moon_brightness(server, lid);
        snapshots.mob_griefing =
            gamerules::get_bool(&core.gamerules, gamerules::rules::MOB_GRIEFING);
        snapshots.pvp = gamerules::get_bool(&core.gamerules, gamerules::rules::PVP);
        snapshots.universal_anger =
            gamerules::get_bool(&core.gamerules, gamerules::rules::UNIVERSAL_ANGER);
        snapshots.sky_darken = sky_darken_world(&lvl.world);
        snapshots.piglins_zombify = piglin::piglins_zombify(server, lid);
        snapshots.ear_enabled = lk.base != beichen_paper::KnobBase::Vanilla;
        snapshots.tick_inactive_villagers = lk.spigot.entity_activation_range.tick_inactive_villagers;
        snapshots.item_despawn_rate = lk.spigot.item_despawn_rate;
        snapshots.arrow_despawn_rate = lk.spigot.arrow_despawn_rate;
        snapshots.max_arrow_despawn_invuln = if lk.base != beichen_paper::KnobBase::Vanilla {
            lk.paper_world.max_arrow_despawn_invulnerability
        } else {
            -1
        };
        snapshots.despawn_ranges = lk.paper_world.despawn_ranges;
        snapshots.unload_delay_tickets.clear();
        if !lvl.world.unload_delay_tickets().is_empty() {
            for (cp, base_level) in lvl.world.unload_delay_tickets().entries() {
                let r = beichen_world::tickets::ENTITY_TICKING_LEVEL - base_level;
                if r >= 0 {
                    snapshots.unload_delay_tickets.push((cp, r));
                }
            }
        }
        snapshots.feature_mobs = core.features.contains(Feature::Mobs);
        snapshots.feature_mob_ai = core.features.contains(Feature::MobAi);
        snapshots.adult_villager_schedule = villager_schedule_at(day_time, false);
        snapshots.baby_villager_schedule = villager_schedule_at(day_time, true);
        snapshots.world_border = Some(lvl.border.bounds());
        snapshots.tick_enchant_ids.clear();
        let ench_reg = &core.enchantments;
        let mut id = 0i32;
        while let Some(name) = ench_reg.name_of(id) {
            if ench_reg
                .get(name)
                .is_some_and(|d| d.effects.get("minecraft:tick").is_some())
            {
                snapshots.tick_enchant_ids.push(id);
            }
            id += 1;
        }
    }

    // Active merchant trading menus (player -> merchant eid).
    for (&pid, p) in &server.players().players {
        if let Some(m) = &p.open_menu
            && let beichen_menu::MenuKind::Merchant { entity_id } = m.kind
        {
            snapshots.trading_players.insert(entity_id, pid);
        }
    }

    // Single lightweight Stage 0 scan to detect sparse entity features needing
    // pre-pass snapshots (villagers, raiders, golems, wardens, foxes, door
    // walkers, EAR wake-up budget probes, and special `pre_tick` mobs).
    let mut ear_budget_eids: Vec<i32> = Vec::new();
    let mut stage0_pre_tick_eids: Vec<i32> = Vec::new();
    let mut raider_eids: Vec<i32> = Vec::new();
    let mut villager_eids: Vec<i32> = Vec::new();
    let mut golem_or_night_fox_eids: Vec<i32> = Vec::new();
    let mut warden_eids: Vec<i32> = Vec::new();
    let mut fox_eids: Vec<i32> = Vec::new();
    let mut any_doors_to_close = false;

    {
        let now = tick_count as i64;
        let night = snapshots.sky_darken >= 4;
        let lvl = &server.worlds().levels[li];
        let has_raids = lvl.raids.as_ref().is_some_and(|r| !r.raids.is_empty());
        let entries = lvl.entities.entries();
        let item_grid = lvl.entities.item_grid();
        let mut slot_flags = std::mem::take(&mut snapshots.slot_flags);
        slot_flags.clear();
        slot_flags.resize(entries.len(), 0);
        if entries.len() >= 512 && pool.num_threads() > 1 {
            #[derive(Default)]
            struct Stage0Slice {
                ear_budget: Vec<i32>,
                pre_tick: Vec<i32>,
                raiders: Vec<i32>,
                villagers: Vec<i32>,
                golem_or_night_fox: Vec<i32>,
                wardens: Vec<i32>,
                foxes: Vec<i32>,
                any_doors: bool,
            }
            let snap_ref = &snapshots;
            let world = &lvl.world;
            let num_slices = pool.num_threads().min(entries.len().div_ceil(256)).max(1);
            let slice_len = entries.len().div_ceil(num_slices);
            let flag_chunks: Vec<&mut [u8]> = slot_flags.chunks_mut(slice_len).collect();
            let flag_slots: Vec<std::sync::Mutex<Option<&mut [u8]>>> =
                flag_chunks.into_iter().map(|c| std::sync::Mutex::new(Some(c))).collect();
            let slices: Vec<Stage0Slice> = pool.map_indexed(flag_slots.len(), |si| {
                let start = si * slice_len;
                let end = (start + slice_len).min(entries.len());
                let slice = &entries[start..end];
                let mut guard = flag_slots[si].lock().unwrap_or_else(|e| e.into_inner());
                let flags: &mut [u8] = guard.as_deref_mut().expect("stage0 flag slice");
                let cached = CachedWorld4x4::new(world);
                // 16-slot direct-mapped cache matching 4×4-chunk (64×64) Morton macro-tiles.
                let mut et_cache = [(ChunkPos::new(i32::MIN, i32::MIN), false); 16];
                let mut out = Stage0Slice::default();
                for (local_idx, e) in slice.iter().enumerate() {
                    if e.removed {
                        continue;
                    }
                    let ecp = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
                    let slot_idx = ((ecp.x & 3) | ((ecp.z & 3) << 2)) as usize;
                    let ticking = if et_cache[slot_idx].0 == ecp {
                        et_cache[slot_idx].1
                    } else {
                        let ok = world.is_entity_ticking(ecp)
                            && cached.chunk(ecp).is_some_and(|lc| lc.is_ticking());
                        et_cache[slot_idx] = (ecp, ok);
                        ok
                    };
                    if !ticking {
                        continue;
                    }
                    flags[local_idx] = SLOT_TICKING;
                    if !snap_ref.feature_mobs {
                        continue;
                    }
                    let EntData::Mob(mob) = &e.data else {
                        continue;
                    };
                    if is_serial_residual_mob(e, mob, snap_ref, item_grid) {
                        flags[local_idx] = SLOT_TICKING | SLOT_SERIAL_RESIDUAL_MOB;
                        continue;
                    }
                    if snap_ref.ear_enabled
                        && mob.ear_checked_tick != now
                        && !mob.default_activation_state
                        && e.tick_count() + 1 >= 200
                        && !mob.living.dead
                        && mob.living.health > 0.0
                        && e.portal_cooldown <= 0
                        && mob.activated_tick < now
                        && (now - mob.activated_tick - 1) % 20 == 0
                    {
                        out.ear_budget.push(e.eid);
                    }
                    if needs_stage0_pre_tick(e, mob, snap_ref.universal_anger) {
                        out.pre_tick.push(e.eid);
                    }
                    if let Some(r) = crate::raids::raider(mob)
                        && (has_raids || r.raid_id.is_some())
                    {
                        out.raiders.push(e.eid);
                    }
                    match &mob.variant {
                        MobVariant::Villager { .. } => out.villagers.push(e.eid),
                        MobVariant::IronGolem { .. } => out.golem_or_night_fox.push(e.eid),
                        MobVariant::Warden { .. } => out.wardens.push(e.eid),
                        MobVariant::Fox { .. } => {
                            out.foxes.push(e.eid);
                            if night {
                                out.golem_or_night_fox.push(e.eid);
                            }
                        }
                        _ => {}
                    }
                    if !out.any_doors
                        && matches!(
                            mob.ai.brain.as_ref().and_then(|b| b.get(MemoryModuleType::DoorsToClose)),
                            Some(MemoryValue::GlobalPosSet(doors)) if !doors.is_empty()
                        )
                    {
                        out.any_doors = true;
                    }
                }
                out
            });
            for s in slices {
                ear_budget_eids.extend(s.ear_budget);
                stage0_pre_tick_eids.extend(s.pre_tick);
                raider_eids.extend(s.raiders);
                villager_eids.extend(s.villagers);
                golem_or_night_fox_eids.extend(s.golem_or_night_fox);
                warden_eids.extend(s.wardens);
                fox_eids.extend(s.foxes);
                any_doors_to_close |= s.any_doors;
            }
        } else {
            let cached = CachedWorld4x4::new(&lvl.world);
            let mut last_ecp: Option<(ChunkPos, bool)> = None;
            for (slot_idx, e) in entries.iter().enumerate() {
                if e.removed {
                    continue;
                }
                let ecp = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
                let ticking = match last_ecp {
                    Some((cp, ok)) if cp == ecp => ok,
                    _ => {
                        let ok = lvl.world.is_entity_ticking(ecp)
                            && cached.chunk(ecp).is_some_and(|lc| lc.is_ticking());
                        last_ecp = Some((ecp, ok));
                        ok
                    }
                };
                if !ticking {
                    continue;
                }
                slot_flags[slot_idx] = SLOT_TICKING;
                if !snapshots.feature_mobs {
                    continue;
                }
                let EntData::Mob(mob) = &e.data else {
                    continue;
                };
                if is_serial_residual_mob(e, mob, &snapshots, item_grid) {
                    slot_flags[slot_idx] = SLOT_TICKING | SLOT_SERIAL_RESIDUAL_MOB;
                    continue;
                }
                if snapshots.ear_enabled
                    && mob.ear_checked_tick != now
                    && !mob.default_activation_state
                    && e.tick_count() + 1 >= 200
                    && !mob.living.dead
                    && mob.living.health > 0.0
                    && e.portal_cooldown <= 0
                    && mob.activated_tick < now
                    && (now - mob.activated_tick - 1) % 20 == 0
                {
                    ear_budget_eids.push(e.eid);
                }
                if needs_stage0_pre_tick(e, mob, snapshots.universal_anger) {
                    stage0_pre_tick_eids.push(e.eid);
                }
                if let Some(r) = crate::raids::raider(mob)
                    && (has_raids || r.raid_id.is_some())
                {
                    raider_eids.push(e.eid);
                }
                match &mob.variant {
                    MobVariant::Villager { .. } => villager_eids.push(e.eid),
                    MobVariant::IronGolem { .. } => golem_or_night_fox_eids.push(e.eid),
                    MobVariant::Warden { .. } => warden_eids.push(e.eid),
                    MobVariant::Fox { .. } => {
                        fox_eids.push(e.eid);
                        if night {
                            golem_or_night_fox_eids.push(e.eid);
                        }
                    }
                    _ => {}
                }
                if !any_doors_to_close
                    && matches!(
                        mob.ai.brain.as_ref().and_then(|b| b.get(MemoryModuleType::DoorsToClose)),
                        Some(MemoryValue::GlobalPosSet(doors)) if !doors.is_empty()
                    )
                {
                    any_doors_to_close = true;
                }
            }
        }
        snapshots.slot_flags = slot_flags;
    }

    // Run EAR 1-in-20 wake-up budget probes sequentially so per-level wakeup
    // token counters decrement in exact ascending store order. `ear_budget_eids`
    // is gated on `e.tick_count() + 1 >= 200`, so evaluate with the post-bump
    // tick count to match serial `tick_mob` on the exact grace-exit tick too.
    for eid in ear_budget_eids {
        if server.entity_of(eid).is_some_and(|e| e.tick_count() + 1 >= 200) {
            let _ = ear_check_if_active_pre_bump(server, eid, lid);
        }
    }

    // Run Stage 0 `pre_tick` ONLY for active mobs with server-mutating `pre_tick`
    // hooks so they STILL run `living_base_tick` + `mob_ai_step` (`Brain::tick`)
    // + `travel` 100% in parallel in Pass 1.
    for eid in stage0_pre_tick_eids {
        if server.entity_of(eid).is_none_or(|e| e.removed) {
            continue;
        }
        if let Some(e) = server.entity_of_mut(eid)
            && e.invulnerable_time > 0
        {
            e.invulnerable_time -= 1;
        }
        crate::mobs::core::despawn::check_despawn(server, eid);
        if server.entity_of(eid).is_none_or(|e| e.removed) {
            continue;
        }
        if let Some(e) = server.entity_of_mut(eid) {
            e.bump_tick();
        }
        let active = if snapshots.ear_enabled {
            ear_check_if_active(server, eid, lid)
        } else {
            true
        };
        if !active {
            mob_inactive_step(server, eid, lid);
            // Mark done so Pass 1 skips this already-finished inactive mob.
            snapshots.pre_tick_ran.insert(eid);
            continue;
        }
        if server.entity_of(eid).is_some_and(|e| e.tick_count() % 5 == 0) {
            crate::mobs::core::summon::update_control_flags(server, eid);
        }
        pre_tick(server, eid);
        // `pre_tick` can discard the entity itself (the trader llama's
        // despawn delay reaching 0) — never leave a stale eid behind in
        // `pre_tick_ran` for Pass 1 to match against a later occupant.
        if server.entity_of(eid).is_some_and(|e| !e.removed) {
            snapshots.pre_tick_ran.insert(eid);
        }
    }

    // Populate sparse Stage 0 immutable snapshots (0 work when empty!).
    for eid in raider_eids {
        if server.entity_of(eid).is_some_and(|e| !e.removed) {
            crate::raids::raider_ai_step(server, eid);
            if server.entity_of(eid).is_some_and(|e| !e.removed) {
                let snap = crate::raids::snapshot(server, eid);
                snapshots.raid_snapshots.insert(eid, snap);
            }
        }
    }
    for eid in villager_eids {
        if let Some(sec) = villagers::ensure_home_section(server, eid) {
            snapshots.villager_home_sections.insert(eid, sec);
        }
    }
    for eid in golem_or_night_fox_eids {
        let (sections, occupied_pois, villager_reputation, golem_wanters) =
            village_view_for_golem(server, eid);
        snapshots.golem_views.insert(
            eid,
            GolemVillageView {
                sections,
                occupied_pois,
                villager_reputation,
                golem_wanters,
            },
        );
    }
    if any_doors_to_close {
        // Compute the level's door-walker map ONCE for all brain mobs!
        if let Some(first_eid) = server
            .worlds()
            .levels[li]
            .entities
            .entries()
            .iter()
            .find(|e| {
                matches!(
                    &e.data,
                    EntData::Mob(m) if matches!(
                        m.ai.brain.as_ref().and_then(|b| b.get(MemoryModuleType::DoorsToClose)),
                        Some(MemoryValue::GlobalPosSet(doors)) if !doors.is_empty()
                    )
                )
            })
            .map(|e| e.eid)
        {
            snapshots.door_walkers = door_walker_view(server, first_eid);
        }
    }
    for eid in warden_eids {
        if let Some(view) = warden::anger_view(server, eid) {
            snapshots.warden_anger.insert(eid, view);
        }
    }
    for eid in fox_eids {
        if let Some(view) = fox::view(server, eid) {
            snapshots.fox_views.insert(eid, view);
        }
    }

    // -----------------------------------------------------------------------
    // Pass 1 (+ Fused Pass 2): Parallel execution over tile-aligned disjoint
    // slices with persistent `MobWorkerScratchPool` + persistent `BatchOutput`s
    // -----------------------------------------------------------------------
    #[cfg(feature = "fleet-profile")]
    let (stage0_wall_ns, stage0_cpu_ns, pass1_t0, pass1_c0) = (
        stage0_t0.elapsed().as_nanos() as u64,
        beichen_world::fork_join::thread_cpu_ns().saturating_sub(stage0_c0),
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );
    let mut batches = std::mem::take(&mut server.mob_ai_mut().parallel_batches);
    let mut outputs = std::mem::take(&mut server.mob_ai_mut().parallel_outputs);
    server.worlds().levels[li]
        .entities
        .spatial_tile_batches(num_threads, &mut batches);
    let num_batches = batches.len();
    if outputs.len() < num_batches {
        outputs.resize_with(num_batches, BatchOutput::default);
    }
    for out in &mut outputs[..num_batches] {
        out.clear_for_tick();
    }

    {
        let (core, worlds, players_dom, _) = server.state_split_mut();
        let mob_ai = worlds
            .mob_ai
            .get_mut::<MobAiScratch>()
            .expect("MobAiScratch");
        mob_ai.parallel_scratch.ensure_capacity(num_threads);

        let scratch_pool = &mob_ai.parallel_scratch;
        let mob_snapshot = &mob_ai.snapshot[..];
        let vehicles = &mob_ai.vehicles[..];
        let llama_caravan = &mob_ai.llama_caravan;
        let ally = &mob_ai.ally;
        let query = &mob_ai.query;
        let players = &players_dom.players;
        let player_uuid_index = &players_dom.player_uuid_index;
        let scoreboard = &players_dom.scoreboard;

        let Level {
            world,
            entities,
            raids,
            home_pois,
            dimension,
            ..
        } = &mut worlds.levels[li];
        let orb_count = entities.orb_eids().len();
        let (entries, player_grid, item_grid) = entities.entries_and_grid_mut();

        // Build disjoint `&mut [NonPlayerEntity]` slices via safe `split_at_mut`
        // (zero `unsafe`).
        let mut slices: Vec<(usize, &mut [NonPlayerEntity])> = Vec::with_capacity(num_batches);
        let mut rest: &mut [NonPlayerEntity] = entries;
        let mut cursor = 0usize;
        for &(start, end) in &batches {
            debug_assert_eq!(start, cursor);
            let (head, tail) = rest.split_at_mut(end - start);
            slices.push((start, head));
            rest = tail;
            cursor = end;
        }

        let shared = ParallelSharedCtx {
            world: &*world,
            players,
            player_uuid_index,
            scoreboard,
            player_grid,
            item_grid,
            orb_count,
            mob_snapshot,
            vehicles,
            llama_caravan,
            ally,
            query,
            raids: raids.as_ref(),
            home_pois: &*home_pois,
            dimension: &*dimension,
            snapshots: &snapshots,
            scratch_pool,
            knobs: beichen_state::level::knobs_of_level(&core.level_knobs, &core.knobs, snapshots.level_id),
            server_lagging: core.stats.tps < 19.0,
        };

        let mut jobs: Vec<(usize, &mut [NonPlayerEntity], &mut BatchOutput)> = slices
            .into_iter()
            .zip(outputs[..num_batches].iter_mut())
            .map(|((base_slot, slice), out)| (base_slot, slice, out))
            .collect();
        pool.for_each_chunk_mut_with_init(
            &mut jobs,
            1,
            |_wid| shared.scratch_pool.checkout(),
            |ws, _ci, slot| {
                let (base_slot, slice, out) = &mut slot[0];
                #[cfg(feature = "fleet-profile")]
                let (b_t0, b_c0) = (
                    std::time::Instant::now(),
                    beichen_world::fork_join::thread_cpu_ns(),
                );
                let cached = CachedWorld4x4::new(shared.world);
                for (local_i, e) in slice.iter_mut().enumerate() {
                    let slot_idx = *base_slot + local_i;
                    #[cfg(feature = "fleet-profile")]
                    let (e_t0, e_c0, e_eid, e_tid) = (
                        std::time::Instant::now(),
                        beichen_world::fork_join::thread_cpu_ns(),
                        e.eid,
                        match &e.data {
                            EntData::Mob(m) => m.type_id(),
                            _ => u16::MAX,
                        },
                    );
                    process_entity_parallel(slot_idx, e, &cached, &shared, ws, out);
                    #[cfg(feature = "fleet-profile")]
                    {
                        let ew = e_t0.elapsed().as_nanos() as u64;
                        if ew > out.slowest_entity.wall_ns {
                            out.slowest_entity = EntitySlowest {
                                eid: e_eid,
                                type_id: e_tid,
                                wall_ns: ew,
                                cpu_ns: beichen_world::fork_join::thread_cpu_ns()
                                    .saturating_sub(e_c0),
                            };
                        }
                    }
                }
                #[cfg(feature = "fleet-profile")]
                {
                    out.batch_wall_ns = b_t0.elapsed().as_nanos() as u64;
                    out.batch_cpu_ns =
                        beichen_world::fork_join::thread_cpu_ns().saturating_sub(b_c0);
                    out.batch_entities = slice.len();
                }
                out.record_hwm();
            },
        );
    }

    #[cfg(feature = "fleet-profile")]
    let (pass1_wall_ns, pass1_cpu_ns, fj_stats) = (
        pass1_t0.elapsed().as_nanos() as u64,
        beichen_world::fork_join::thread_cpu_ns().saturating_sub(pass1_c0),
        pool.last_dispatch_stats(),
    );

    // -----------------------------------------------------------------------
    // Deterministic Join (strict ascending `slot` order, zero sorting)
    // -----------------------------------------------------------------------
    let mut total_stats = Tier2EntityStats::default();
    {
        let (_, worlds, _, effects_q) = server.state_split_mut();
        let lvl_entities = &mut worlds.levels[li].entities;
        for out in &mut outputs[..num_batches] {
            total_stats.add_assign(out.stats);
            for &(slot, eid, tile_changed) in &out.moved_slots {
                lvl_entities.mark_nearby_moved_checked(slot, eid, tile_changed);
            }
            effects_q.merge_from(&mut out.effects);
        }
    }

    // Record metrics + optional `BEICHEN_TIER2_TRACE=1` report.
    record_global_stats(total_stats);
    server.mob_ai_mut().last_tier2_stats = total_stats;
    if tier2_trace_enabled() {
        tracing::info!(
            level = lid.0,
            tick = tick_count,
            total = total_stats.total,
            parallel_fused = total_stats.parallel_fused,
            parallel_deferred = total_stats.parallel_deferred_travel,
            serial_residual = total_stats.serial_residual,
            residual_pct = format_args!("{:.2}%", total_stats.serial_residual_ratio() * 100.0),
            "tier2 entity pass"
        );
    }

    // Flush merged Pass 1 effects (damage, heals, sounds, particles, status
    // effects, equipment syncs, landings, step sounds, post-travel hooks,
    // removals, tracker dirty marks) in deterministic ascending `slot` order.
    #[cfg(feature = "fleet-profile")]
    let (jf_t0, jf_c0) = (
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );
    server.flush_entity_effects();
    #[cfg(feature = "fleet-profile")]
    let (join_flush_wall_ns, join_flush_cpu_ns, jd_t0, jd_c0) = (
        jf_t0.elapsed().as_nanos() as u64,
        beichen_world::fork_join::thread_cpu_ns().saturating_sub(jf_c0),
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );

    // Process deferred entities (~5%) in strict ascending `slot` order.
    for out in &outputs[..num_batches] {
        for item in &out.deferred_travel {
            if server.entity_of(item.eid).is_none_or(|e| e.removed) {
                continue;
            }
            resume_deferred_entity(server, lid, item, &out.actions);
        }
    }
    #[cfg(feature = "fleet-profile")]
    let (join_deferred_wall_ns, join_deferred_cpu_ns, jr_t0, jr_c0) = (
        jd_t0.elapsed().as_nanos() as u64,
        beichen_world::fork_join::thread_cpu_ns().saturating_sub(jd_c0),
        std::time::Instant::now(),
        beichen_world::fork_join::thread_cpu_ns(),
    );

    // Process genuine serial residuals (<1–2%) in strict ascending `slot` order.
    for out in &outputs[..num_batches] {
        for &(_slot, eid) in &out.serial_residual {
            if server.entity_of(eid).is_none_or(|e| e.removed) {
                continue;
            }
            crate::entities::tick_entity(server, eid, lid);
        }
    }
    #[cfg(feature = "fleet-profile")]
    {
        let join_residual_wall_ns = jr_t0.elapsed().as_nanos() as u64;
        let join_residual_cpu_ns =
            beichen_world::fork_join::thread_cpu_ns().saturating_sub(jr_c0);
        let mut slowest_batch = BatchSlowest::default();
        let mut slowest_entity = EntitySlowest::default();
        for (bi, out) in outputs[..num_batches].iter().enumerate() {
            if out.batch_wall_ns > slowest_batch.wall_ns {
                slowest_batch = BatchSlowest {
                    batch_idx: bi,
                    entities: out.batch_entities,
                    wall_ns: out.batch_wall_ns,
                    cpu_ns: out.batch_cpu_ns,
                };
            }
            if out.slowest_entity.wall_ns > slowest_entity.wall_ns {
                slowest_entity = out.slowest_entity;
            }
        }
        let mut g = LAST_ENTITY_PROFILE.lock();
        g.stage0_wall_ns += stage0_wall_ns;
        g.stage0_cpu_ns += stage0_cpu_ns;
        g.pass1_wall_ns += pass1_wall_ns;
        g.pass1_cpu_ns += pass1_cpu_ns;
        g.join_flush_wall_ns += join_flush_wall_ns;
        g.join_flush_cpu_ns += join_flush_cpu_ns;
        g.join_deferred_wall_ns += join_deferred_wall_ns;
        g.join_deferred_cpu_ns += join_deferred_cpu_ns;
        g.join_residual_wall_ns += join_residual_wall_ns;
        g.join_residual_cpu_ns += join_residual_cpu_ns;
        g.num_batches += num_batches;
        g.stats.add_assign(total_stats);
        if slowest_batch.wall_ns > g.slowest_batch.wall_ns {
            g.slowest_batch = slowest_batch;
        }
        if slowest_entity.wall_ns > g.slowest_entity.wall_ns {
            g.slowest_entity = slowest_entity;
        }
        if fj_stats.dispatch_wall_ns >= g.fork_join.dispatch_wall_ns {
            g.fork_join = fj_stats;
        }
    }

    // Periodic 1,200-tick HWM shrink of persistent scratch & batch outputs.
    if tick_count > 0 && tick_count % SCRATCH_SHRINK_INTERVAL_TICKS == 0 {
        server
            .mob_ai()
            .parallel_scratch
            .maybe_shrink_all(tick_count);
        for out in &mut outputs {
            out.maybe_shrink_hwm();
        }
    }

    // Return persistent buffers to `MobAiScratch` (zero heap deallocation).
    let mob_ai = server.mob_ai_mut();
    mob_ai.parallel_snapshots = snapshots;
    mob_ai.parallel_batches = batches;
    mob_ai.parallel_outputs = outputs;
}

struct ParallelSharedCtx<'a> {
    world: &'a World,
    players: &'a FxHashMap<i32, Player>,
    player_uuid_index: &'a FxHashMap<uuid::Uuid, i32>,
    scoreboard: &'a beichen_state::scoreboard::Scoreboard,
    player_grid: &'a PlayerGrid,
    item_grid: &'a ItemGrid,
    orb_count: usize,
    mob_snapshot: &'a [EntityRef],
    vehicles: &'a [EntityRef],
    llama_caravan: &'a FxHashMap<i32, mc_ai::world::LlamaCaravanView>,
    ally: &'a ally::AllyTable,
    query: &'a MobQueryIndex,
    raids: Option<&'a crate::raids::RaidsState>,
    home_pois: &'a HashMap<(i32, i32, i32), (Vec<BlockPos>, u64)>,
    dimension: &'a mc_protocol::Identifier,
    snapshots: &'a LevelParallelSnapshots,
    scratch_pool: &'a MobWorkerScratchPool,
    knobs: &'a beichen_paper::Knobs,
    server_lagging: bool,
}

// ---------------------------------------------------------------------------
// Unified per-entity parallel dispatcher
// ---------------------------------------------------------------------------

fn process_entity_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    ws: &mut MobWorkerScratch,
    out: &mut BatchOutput,
) {
    if e.removed {
        return;
    }
    let pre_flags = shared.snapshots.slot_flags.get(slot).copied();
    match pre_flags {
        Some(fl) => {
            if fl & SLOT_TICKING == 0 {
                return;
            }
        }
        None => {
            let ecp = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
            if !shared.world.is_ticking(ecp) || !shared.world.is_entity_ticking(ecp) {
                return;
            }
        }
    }
    out.stats.total += 1;

    // Active passenger chains always stay in serial residual (multi-entity coupling).
    if e.vehicle.is_some() || !e.passengers.is_empty() {
        std::hint::cold_path();
        out.serial_residual.push((slot, e.eid));
        out.stats.serial_residual += 1;
        return;
    }

    match &e.data {
        EntData::Mob(mob) => {
            if !shared.snapshots.feature_mobs {
                out.stats.parallel_fused += 1;
                return;
            }
            let pre_ran = !shared.snapshots.pre_tick_ran.is_empty()
                && shared.snapshots.pre_tick_ran.contains(&e.eid);
            let is_residual = match pre_flags {
                Some(fl) if fl & SLOT_SERIAL_RESIDUAL_MOB != 0 => true,
                Some(_) if !pre_ran => false,
                _ => is_serial_residual_mob(e, mob, shared.snapshots, shared.item_grid),
            };
            if is_residual {
                std::hint::cold_path();
                out.serial_residual.push((slot, e.eid));
                out.stats.serial_residual += 1;
                return;
            }
            // If Stage 0 already ran an EAR-inactive `mob_inactive_step`, skip.
            if pre_ran {
                let now = shared.snapshots.tick_count as i64;
                if shared.snapshots.ear_enabled
                    && mob.ear_checked_tick == now
                    && !mob.ear_checked_active
                {
                    out.stats.parallel_fused += 1;
                    return;
                }
            }
            tick_mob_parallel(slot, e, cached, shared, ws, out);
        }
        EntData::Item { .. } => {
            if e.portal_process.is_some() {
                out.serial_residual.push((slot, e.eid));
                out.stats.serial_residual += 1;
                return;
            }
            tick_item_parallel(slot, e, cached, shared, out);
        }
        EntData::Orb { .. } => {
            if e.portal_process.is_some() {
                out.serial_residual.push((slot, e.eid));
                out.stats.serial_residual += 1;
                return;
            }
            tick_orb_parallel(slot, e, cached, shared, out);
        }
        EntData::Arrow { .. } => {
            if e.portal_process.is_some() {
                out.serial_residual.push((slot, e.eid));
                out.stats.serial_residual += 1;
                return;
            }
            tick_arrow_parallel(slot, e, cached, shared, out);
        }
        EntData::FallingBlock { .. } => {
            if e.portal_process.is_some() {
                out.serial_residual.push((slot, e.eid));
                out.stats.serial_residual += 1;
                return;
            }
            tick_falling_block_parallel(slot, e, cached, shared, out);
        }
        // Empty-tick entities (`Marker`, `Interaction`, `Display`): instant parallel no-op.
        EntData::Marker | EntData::Interaction { .. } | EntData::Display { .. } => {
            if e.invulnerable_time > 0 {
                e.invulnerable_time -= 1;
            }
            out.stats.parallel_fused += 1;
        }
        _ => {
            out.serial_residual.push((slot, e.eid));
            out.stats.serial_residual += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Parallel Mob Engine (Pass 1 + Fused Pass 2)
// ---------------------------------------------------------------------------

fn tick_mob_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    ws: &mut MobWorkerScratch,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let level_id = snap.level_id;
    let eid = e.eid;
    let pre_ran = !snap.pre_tick_ran.is_empty() && snap.pre_tick_ran.contains(&eid);

    if !pre_ran {
        if e.invulnerable_time > 0 {
            e.invulnerable_time -= 1;
        }
        // 1. `checkDespawn`
        if evaluate_despawn_parallel(e, snap, shared.player_grid, &mut out.effects) {
            out.stats.parallel_fused += 1;
            return;
        }
        // 2. `Entity.tickCount++`
        e.bump_tick();
        // 3. EAR active check (1-in-20 budget probes already resolved in Stage 0)
        if snap.ear_enabled && !ear_active_parallel(e, snap) {
            tick_mob_inactive_parallel(slot, e, cached, shared, ws, out);
            return;
        }
        // 4. `updateControlFlags` every 5 ticks (unmounted + no passengers => all true)
        if e.tick_count() % 5 == 0
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.ai.goals.set_flag(mc_ai::Flag::Move, true);
            mob.ai.goals.set_flag(mc_ai::Flag::Jump, true);
            mob.ai.goals.set_flag(mc_ai::Flag::Look, true);
            if matches!(mob.variant, MobVariant::Ravager { .. }) {
                mob.ai.goals.set_flag(mc_ai::Flag::Target, true);
            }
        }
        // 5. Pure-local `pre_tick` (equine `standCounter` countdown).
        // `TraderLlama` is deliberately absent: `needs_stage0_pre_tick`
        // routes every llama with a live stand/despawn countdown through
        // Stage 0 `horse::pre_tick` (which owns both countdowns and the
        // discard), so a pure-local repeat here would double-count.
        let mut cleared_stand_flags: Option<i8> = None;
        if let EntData::Mob(mob) = &mut e.data {
            match &mut mob.variant {
                MobVariant::Horse { stand_counter, standing, tame, bred, eating, mouth_open, .. }
                | MobVariant::Donkey { stand_counter, standing, tame, bred, eating, mouth_open, .. }
                | MobVariant::Mule { stand_counter, standing, tame, bred, eating, mouth_open, .. }
                | MobVariant::SkeletonHorse { stand_counter, standing, tame, bred, eating, mouth_open, .. }
                | MobVariant::ZombieHorse { stand_counter, standing, tame, bred, eating, mouth_open, .. }
                | MobVariant::Llama { stand_counter, standing, tame, bred, eating, mouth_open, .. } => {
                    if *stand_counter > 0 {
                        *stand_counter -= 1;
                        if *stand_counter <= 0 {
                            *standing = false;
                            cleared_stand_flags = Some(crate::mobs::horse_flags(
                                *tame, *bred, *eating, false, *mouth_open,
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(byte) = cleared_stand_flags {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                18,
                mc_protocol::metadata::EntityDataValue::Byte(byte),
            ));
        }
    }

    // 6. `living_base_tick` (parallel over `CachedWorld4x4` + `EffectBatch`)
    // 6a. Fused `is_in_water` + `fluid_push::apply_mob` in a single AABB pass,
    // remembering `pre_in_water` for `entity_base_tick_parallel`.
    let pre_in_water = {
        let (dims, pushed) = match &e.data {
            EntData::Mob(m) => (m.dims(), mob_pushed_by_fluid_variant(&m.variant)),
            _ => return,
        };
        let (w, h) = dims;
        let feet = e.pos.y - h as f64 / 2.0;
        let hw = w as f64 / 2.0;
        let aabb = Aabb::new(
            e.pos.x - hw,
            feet,
            e.pos.z - hw,
            e.pos.x + hw,
            feet + h as f64,
            e.pos.z + hw,
        );
        let shrunk = mc_physics::AabbExt::deflated(aabb, 0.001, 0.001, 0.001);
        let fx0 = shrunk.min_x.floor() as i32;
        let fx1 = shrunk.max_x.ceil() as i32 - 1;
        let fy0 = shrunk.min_y.floor() as i32;
        let fy1 = shrunk.max_y.ceil() as i32 - 1;
        let fz0 = shrunk.min_z.floor() as i32;
        let fz1 = shrunk.max_z.ceil() as i32 - 1;
        if section_range_has_no_fluid(cached, fx0, fx1, fy0, fy1, fz0, fz1) {
            false
        } else {
            let (new_vel, in_water) = mc_physics::fluid::entity_fluid_push_and_water(
                e.vel,
                aabb,
                cached,
                pushed,
                snap.fast_lava,
            );
            if in_water {
                e.fall_distance = 0.0;
            }
            if pushed {
                e.vel = new_vel;
            }
            in_water
        }
    };

    // 6b. `computeSpeed()` (`last_known_speed` / `last_known_position`)
    {
        let prev = e.last_known_position.unwrap_or(e.pos);
        e.last_known_speed = Vec3::new(e.pos.x - prev.x, e.pos.y - prev.y, e.pos.z - prev.z);
        e.last_known_position = Some(e.pos);
    }

    // 6c. `tick_stuck_counts` (pure local)
    {
        let mut arrow_meta = None;
        let mut stinger_meta = None;
        if let EntData::Mob(mob) = &mut e.data {
            let s = &mut mob.living.stuck;
            if s.arrows > 0 || s.stingers > 0 {
                let (ba, bs) = (s.arrows, s.stingers);
                s.tick_arrows();
                s.tick_stingers();
                if s.arrows != ba {
                    arrow_meta = Some(s.arrows);
                }
                if s.stingers != bs {
                    stinger_meta = Some(s.stingers);
                }
            }
        }
        if let Some(v) = arrow_meta {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                mc_data::entity_data::LivingEntity::DATA_ARROW_COUNT_ID,
                mc_protocol::metadata::EntityDataValue::Int(v),
            ));
        }
        if let Some(v) = stinger_meta {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                mc_data::entity_data::LivingEntity::DATA_STINGER_COUNT_ID,
                mc_protocol::metadata::EntityDataValue::Int(v),
            ));
        }
    }

    // 6d. Equipment diff check (8 stack compares; 99.99% unchanged -> 0 work)
    {
        let changed = match &e.data {
            EntData::Mob(mob) => !mob.living.equipment.eq_pair(&mob.living.last_equipment),
            _ => false,
        };
        if changed {
            out.effects
                .push_post_hook(PostEntityHook::MobEquipmentReconcile { eid });
            out.deferred_travel.push(DeferredTravelItem {
                slot,
                eid,
                stage: DeferredResumeStage::AfterEquipmentChange,
            });
            out.stats.parallel_deferred_travel += 1;
            return;
        }
    }

    // 6e. `ambient::tick_ambient` (pure local RNG + `EffectBatch::push_sound`)
    tick_ambient_parallel(e, cached, shared, &mut out.effects);

    // 6f. `entity_base_tick` (void, fire, lava, cactus, cobweb, powder snow,
    // sweet berry bush, wither rose, honey, bubble column, pressure plate,
    // tripwire, magma floor, freezing) over `CachedWorld4x4`.
    let base_outcome = entity_base_tick_parallel_inner(
        e,
        Vec3::ZERO,
        e.on_ground,
        Some(pre_in_water),
        cached,
        snap,
        &mut out.effects,
    );
    if base_outcome.removed {
        out.stats.parallel_fused += 1;
        return;
    }

    // 6g. `stepOn` block callback check under feet (O(1) precomputed `step_on_kind`)
    let mut pre_ai_damage_fired = base_outcome.damage_emitted;
    if e.on_ground {
        let on_pos = beichen_world::blocks::step_on::on_pos_legacy(e.pos);
        let state = cached.block_state(on_pos);
        let step_kind = state.physics().step_on_kind;
        if step_kind != 0 {
            out.effects.push_post_hook(PostEntityHook::MobBlockStepOn {
                level: level_id,
                eid,
                on_pos,
                state,
                pos: e.pos,
                delta: e.vel,
            });
            if step_kind == 1 {
                pre_ai_damage_fired = true;
            }
        }
    }

    // 6h. Suffocation (`is_in_wall` over `CachedWorld4x4`): the eye box lies
    // strictly inside the AABB just scanned by `entity_base_tick_parallel_inner`,
    // so skip when zero overlapping cells had `is_suffocating`.
    if base_outcome.any_suffocating
        && let EntData::Mob(mob) = &e.data
    {
        let (w, h) = mob.dims();
        let eye = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0 + h as f64 * 0.85, e.pos.z);
        if cached_is_in_wall(cached, eye, f64::from(w)) {
            out.effects
                .push_damage(level_id, eid, "minecraft:in_wall", None, 1.0, None);
            pre_ai_damage_fired = true;
        }
    }

    // If environmental damage fired during `entity_base_tick` / suffocation,
    // yield to Join AFTER `flush_entity_effects()` runs `hurt_mob` so `hurt_time`,
    // `last_damage_panics`, death, and RNG sequence stay 100% bit-exact with serial.
    if pre_ai_damage_fired {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::AfterBaseTickDamage,
        });
        out.stats.parallel_deferred_travel += 1;
        return;
    }

    // 6i. Living timers (`swing_state`, `hurt_time`, `damage_cooldown_time`,
    // `last_hurt_by_player`, `last_damage_panics`, `last_hurt_mob`, `last_hurt_by_mob`)
    let (dying, protector_teardown) = tick_living_timers_parallel(e, shared);

    // 6j. `tick_effects` (active status effects in parallel!)
    if let Some(eff_resume) = tick_mob_effects_parallel(e, snap, &mut out.effects) {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: eff_resume,
        });
        out.stats.parallel_deferred_travel += 1;
        return;
    }

    // 6k. `tickDeath`
    if dying {
        let mut death_complete = false;
        if let EntData::Mob(mob) = &mut e.data {
            let next_death = mob.living.death_time + 1;
            let duration = if protector_teardown { 46 } else { DEATH_DURATION };
            if next_death >= duration {
                death_complete = true;
            } else {
                mob.living.death_time = next_death;
            }
        }
        if death_complete {
            out.effects.push_post_hook(PostEntityHook::MobDeathComplete {
                level: level_id,
                eid,
                protector_teardown,
            });
            out.stats.parallel_fused += 1;
            return;
        }
    }

    // 7. `mob_ai_step` (`ageable_tick` + `sun_burn` + `server_ai_step`/`Brain::tick`
    // + `custom_server_ai_step`) in parallel!
    // 7a. `ageable_tick` (pure local + particle/boundary intents into `EffectBatch`)
    ageable_tick_parallel(e, level_id, &mut out.effects);

    if !snap.feature_mob_ai {
        let tc = e.tick_count();
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_action_time += 1;
            let (w, h) = mob.dims();
            mob.ai.state.pos = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
            mob.ai.state.bb_width = w;
            mob.ai.state.bb_height = h;
            mob.ai.state.on_ground = e.on_ground;
            mob.ai.state.y_rot = e.y_rot;
            mob.ai.state.x_rot = e.x_rot;
            mob.ai.state.eid = eid;
            mob.ai.state.tick_count = tc;
            mob.ai.state.nav_kind = mob.ai.navigation.kind;
            mob.living.fall_fly_ticks = 0;
        }
        finish_or_defer_travel(slot, e, cached, shared, 0, 0, false, false, false, out);
        return;
    }

    // 7b. `isImmobile()` (`isDeadOrDying()`) and `NoAI` gate:
    // - A dying mob zeroes AI steering and skips `sun_burn` + `server_ai_step`,
    //   while still running `travel` (unless `NoAI`) so knockback/gravity resolve.
    // - A `NoAI` mob refreshes fluid state and skips AI & `travel`.
    let is_no_ai = matches!(&e.data, EntData::Mob(m) if m.no_ai);
    if dying {
        let (feet, w, h) = match &e.data {
            EntData::Mob(m) => {
                let (w, h) = m.dims();
                (Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z), w, h)
            }
            _ => return,
        };
        let (in_water, fluid_height, in_lava) = {
            let hw = w as f64 * 0.5;
            let fx0 = (feet.x - hw).floor() as i32;
            let fx1 = (feet.x + hw - 1.0e-7).floor() as i32;
            let fz0 = (feet.z - hw).floor() as i32;
            let fz1 = (feet.z + hw - 1.0e-7).floor() as i32;
            let fy0 = feet.y.floor() as i32;
            if section_range_has_no_fluid(cached, fx0, fx1, fy0, fy0 + 1, fz0, fz1) {
                (false, 0.0, false)
            } else {
                let (in_w, fh, in_l, _) = sample_mob_fluids_full(cached, feet, w, h);
                (in_w, fh, in_l)
            }
        };
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.zza = 0.0;
            mob.ai.state.xxa = 0.0;
            mob.ai.state.jumping = false;
            mob.ai.state.target = None;
            mob.ai.state.in_water = in_water;
            mob.ai.state.in_lava = in_lava;
            mob.ai.state.in_liquid = in_water || in_lava;
            mob.ai.state.fluid_height = fluid_height;
            mob.living.fall_fly_ticks = 0;
        }
        finish_or_defer_travel(slot, e, cached, shared, 0, 0, false, false, is_no_ai, out);
        return;
    }

    // 7c. `sun_burn` (100% parallel over `CachedWorld4x4` — 0 serial fallback at dawn!)
    sun_burn_parallel(e, cached, snap, &mut out.effects);

    if is_no_ai {
        let (feet, w, h) = match &e.data {
            EntData::Mob(m) => {
                let (w, h) = m.dims();
                (Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z), w, h)
            }
            _ => return,
        };
        let (in_water, fluid_height, in_lava) = {
            let hw = w as f64 * 0.5;
            let fx0 = (feet.x - hw).floor() as i32;
            let fx1 = (feet.x + hw - 1.0e-7).floor() as i32;
            let fz0 = (feet.z - hw).floor() as i32;
            let fz1 = (feet.z + hw - 1.0e-7).floor() as i32;
            let fy0 = feet.y.floor() as i32;
            if section_range_has_no_fluid(cached, fx0, fx1, fy0, fy0 + 1, fz0, fz1) {
                (false, 0.0, false)
            } else {
                let (in_w, fh, in_l, _) = sample_mob_fluids_full(cached, feet, w, h);
                (in_w, fh, in_l)
            }
        };
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.state.in_water = in_water;
            mob.ai.state.in_lava = in_lava;
            mob.ai.state.in_liquid = in_water || in_lava;
            mob.ai.state.fluid_height = fluid_height;
            mob.living.fall_fly_ticks = 0;
        }
        finish_or_defer_travel(slot, e, cached, shared, 0, 0, false, false, true, out);
        return;
    }

    // 7d. Full `MobAi::server_ai_step` + `Brain::tick` + `custom_server_ai_step`
    let (action_start, action_len, has_spear_charge, is_vindicator) =
        run_mob_ai_step_parallel(e, cached, shared, ws, out);

    if let EntData::Mob(mob) = &mut e.data {
        mob.living.fall_fly_ticks = 0;
    }

    // 8. Fused Pass 2 (`travel` + `post_travel`) when `actions_len == 0 && !needs_push`
    // (~95% of mobs execute single-barrier on the same worker while L1-hot!)
    finish_or_defer_travel(
        slot,
        e,
        cached,
        shared,
        action_start,
        action_len,
        has_spear_charge,
        is_vindicator,
        false,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
fn finish_or_defer_travel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    action_start: u32,
    action_len: u32,
    has_spear_charge: bool,
    is_vindicator: bool,
    no_ai: bool,
    out: &mut BatchOutput,
) {
    let eid = e.eid;
    let (custom_travel, needs_post_or_water, my_box) = match &e.data {
        EntData::Mob(mob) => {
            let (w, h) = mob.dims();
            let feet = e.feet_pos();
            (
                !no_ai && is_custom_travel_variant(&mob.variant),
                needs_server_post_travel_variant(&mob.variant)
                    || is_water_sensitive_variant(&mob.variant),
                Aabb::new(
                    feet.x - w as f64 / 2.0,
                    feet.y,
                    feet.z - w as f64 / 2.0,
                    feet.x + w as f64 / 2.0,
                    feet.y + h as f64,
                    feet.z + w as f64 / 2.0,
                ),
            )
        }
        _ => return,
    };
    let is_dying = matches!(&e.data, EntData::Mob(m) if m.living.is_dead_or_dying());
    let needs_push = e.collidable
        && !is_dying
        && shared
            .query
            .has_overlapping_push_candidate(eid, my_box, shared.mob_snapshot, shared.players);

    if action_len == 0 && !needs_push && !custom_travel && !has_spear_charge && !is_vindicator {
        if !no_ai {
            travel_and_post_parallel(slot, e, cached, shared.snapshots, shared.player_grid, out);
        } else if needs_post_or_water {
            out.effects
                .push_post_hook(PostEntityHook::MobPostTravel { eid });
        }
        out.stats.parallel_fused += 1;
    } else {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::PostAi {
                action_start,
                action_len,
                needs_push,
                has_spear_charge,
                is_vindicator,
                no_ai,
            },
        });
        out.stats.parallel_deferred_travel += 1;
    }
}

#[inline(always)]
fn is_water_sensitive_variant(variant: &MobVariant) -> bool {
    matches!(
        variant,
        MobVariant::Enderman { .. }
            | MobVariant::Blaze { .. }
            | MobVariant::Strider { .. }
            | MobVariant::SnowGolem { .. }
    )
}

// ---------------------------------------------------------------------------
// Parallel Mob Sub-steps
// ---------------------------------------------------------------------------

fn evaluate_despawn_parallel(
    e: &mut NonPlayerEntity,
    snap: &LevelParallelSnapshots,
    player_grid: &PlayerGrid,
    effects: &mut EffectBatch,
) -> bool {
    let (is_wither, persist, remove_far, no_action, peaceful_purge, soft_dist, hard_dist, nearest) = {
        let EntData::Mob(mob) = &e.data else {
            return false;
        };
        let is_wither = matches!(mob.variant, MobVariant::Wither { .. });
        let peaceful_purge = snap.difficulty_damage == damage::Difficulty::Peaceful
            && (entity_type_flags(mob.type_id()) & ETF_ALLOWED_IN_PEACEFUL) == 0;
        let (_w, h) = mob.dims();
        let feet_y = e.pos.y - h as f64 / 2.0;
        let nearest = player_grid.nearest_dist_sqr(e.pos.x, feet_y, e.pos.z);
        let (soft_dist, hard_dist) = despawn_distances_of_mob(mob, &snap.despawn_ranges);
        (
            is_wither,
            is_persistent(e, mob),
            mob.remove_when_far_away(
                e.tick_count(),
                nearest.unwrap_or(f64::MAX),
                e.custom_name.is_some(),
            ),
            mob.no_action_time,
            peaceful_purge,
            soft_dist,
            hard_dist,
            nearest,
        )
    };
    if peaceful_purge {
        e.removed = true;
        effects.push_removal(snap.level_id, e.eid, RemovalCause::Despawn);
        return true;
    }
    if is_wither {
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_action_time = 0;
        }
        return false;
    }
    let Some(d2) = nearest else {
        if !snap.unload_delay_tickets.is_empty()
            && !persist
            && remove_far
            && e.custom_name.is_none()
        {
            let cx = e.pos.x.floor() as i32 >> 4;
            let cz = e.pos.z.floor() as i32 >> 4;
            let covered = snap
                .unload_delay_tickets
                .iter()
                .any(|&(c, r)| (cx - c.x).abs().max((cz - c.z).abs()) <= r);
            if covered {
                e.removed = true;
                effects.push_removal(snap.level_id, e.eid, RemovalCause::Despawn);
                return true;
            }
        }
        return false;
    };
    let despawn_sqr = hard_dist * hard_dist;
    let no_despawn_sqr = soft_dist * soft_dist;
    if !persist && d2 > despawn_sqr && remove_far {
        e.removed = true;
        effects.push_removal(snap.level_id, e.eid, RemovalCause::Despawn);
        return true;
    }
    let rolled = !persist && no_action > 600 && e.random.next_int(800) == 0;
    if rolled && d2 > no_despawn_sqr && remove_far {
        e.removed = true;
        effects.push_removal(snap.level_id, e.eid, RemovalCause::Despawn);
        return true;
    } else if d2 < no_despawn_sqr
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.no_action_time = 0;
    }
    false
}

#[inline]
fn ear_active_parallel(e: &mut NonPlayerEntity, snap: &LevelParallelSnapshots) -> bool {
    let now = snap.tick_count as i64;
    let tc = e.tick_count();
    let portal_cd = e.portal_cooldown;
    let EntData::Mob(mob) = &mut e.data else {
        return true;
    };
    if mob.ear_checked_tick == now {
        return mob.ear_checked_active;
    }
    let active = mob.default_activation_state
        || tc < 200
        || mob.living.dead
        || mob.living.health <= 0.0
        || portal_cd > 0
        || mob.activated_tick >= now;
    mob.ear_checked_tick = now;
    mob.ear_checked_active = active;
    if !active {
        mob.is_temporarily_active = false;
    }
    active
}

fn tick_mob_inactive_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    ws: &mut MobWorkerScratch,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let eid = e.eid;
    let (ageable, villager, no_ai, goals_tick, targets_tick) = {
        let EntData::Mob(mob) = &mut e.data else {
            return;
        };
        mob.no_action_time += 1;
        let ageable = mob.is_ageable();
        let villager = matches!(mob.variant, MobVariant::Villager { .. });
        let no_ai = mob.no_ai;
        // `AgeableMob.inactiveTick`
        let mut became_adult = false;
        let mut baby_meta = None;
        if ageable && !mob.living.dead && mob.living.health > 0.0 {
            let age = mob.age;
            let new_age = if mob.can_age_up() {
                age + 1
            } else if age > 0 {
                age - 1
            } else {
                age
            };
            if new_age != age {
                let baby_flag = set_age(mob, new_age);
                became_adult = baby_flag == Some(false);
                baby_meta = baby_flag;
            }
        }
        if let Some(baby) = baby_meta {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(baby),
            ));
        }
        if became_adult {
            out.effects
                .push_post_hook(PostEntityHook::MobAgeBoundary { eid });
        }
        if no_ai {
            out.stats.parallel_fused += 1;
            return;
        }
        let EntData::Mob(mob) = &mut e.data else {
            return;
        };
        if crate::raids::raider(mob).is_some() {
            mob.no_action_time += 2;
        }
        let g = mob.ai.goals.inactive_tick();
        let t = mob.ai.targets.inactive_tick();
        (ageable, villager, no_ai, g, t)
    };
    let _ = (ageable, no_ai);

    if villager && snap.tick_inactive_villagers {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::InactiveVillagerTail,
        });
        out.stats.parallel_deferred_travel += 1;
        return;
    }

    if !goals_tick && !targets_tick {
        out.stats.parallel_fused += 1;
        return;
    }

    // Run inactive 1-in-3 selector pass in parallel!
    let (action_start, action_len) =
        run_inactive_selector_parallel(e, cached, shared, ws, out, goals_tick, targets_tick);
    if action_len > 0 {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::InactiveActionsOnly {
                action_start,
                action_len,
            },
        });
        out.stats.parallel_deferred_travel += 1;
    } else {
        out.stats.parallel_fused += 1;
    }
}

fn tick_ambient_parallel(
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    effects: &mut EffectBatch,
) {
    let snap = shared.snapshots;
    let interval = match &e.data {
        EntData::Mob(mob) => {
            if mob.living.dead || mob.living.health <= 0.0 {
                return;
            }
            ambient::ambient_sound_interval(&mob.variant, !e.passengers.is_empty())
        }
        _ => return,
    };
    let roll = e.random.next_int(1000);
    let fired = {
        let EntData::Mob(mob) = &mut e.data else {
            return;
        };
        let current = mob.ambient_sound_time;
        mob.ambient_sound_time += 1;
        if roll < current {
            mob.ambient_sound_time = -interval;
            true
        } else {
            false
        }
    };
    if !fired {
        return;
    }

    // `play_ambient_sound` skip gates
    let (skip, is_fox, volume) = match &e.data {
        EntData::Mob(m) => {
            let skip = match &m.variant {
                MobVariant::Breeze { .. } => true,
                MobVariant::Shulker { peek, .. } => *peek == 0,
                MobVariant::Axolotl { playing_dead, .. } => *playing_dead,
                MobVariant::Piglin { .. } | MobVariant::PiglinBrute { .. } => !m
                    .ai
                    .brain
                    .as_ref()
                    .is_some_and(|b| b.is_active(Activity::Idle)),
                _ => false,
            };
            (
                skip,
                matches!(m.variant, MobVariant::Fox { .. }),
                crate::mobs::sound_volume::sound_volume(&m.variant),
            )
        }
        _ => return,
    };
    if skip {
        return;
    }
    let Some(first) = resolve_ambient_sound_parallel(e, cached, shared) else {
        return;
    };
    let _ = cached;
    if is_fox {
        if first == "minecraft:entity.fox.screech" {
            let pitch = voice_pitch_of(e);
            if !e.silent {
                effects.push_sound(
                    snap.level_id,
                    e.feet_pos(),
                    first,
                    entity_sound_source_of(e),
                    2.0,
                    pitch,
                    None,
                );
            }
        } else if let Some(second) = resolve_ambient_sound_parallel(e, cached, shared) {
            let pitch = voice_pitch_of(e);
            if !e.silent {
                effects.push_sound(
                    snap.level_id,
                    e.feet_pos(),
                    second,
                    entity_sound_source_of(e),
                    volume,
                    pitch,
                    None,
                );
            }
        }
        return;
    }
    let pitch = voice_pitch_of(e);
    if !e.silent {
        effects.push_sound(
            snap.level_id,
            e.feet_pos(),
            first,
            entity_sound_source_of(e),
            volume,
            pitch,
            None,
        );
    }
}

fn resolve_ambient_sound_parallel(
    e: &mut NonPlayerEntity,
    _cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
) -> Option<&'static str> {
    let snap = shared.snapshots;
    let bright = snap.sky_darken < 4;
    let (is_awake_fox, resting_bat, feet, half, height) = match &e.data {
        EntData::Mob(m) => {
            let (w, h) = m.dims();
            (
                matches!(m.variant, MobVariant::Fox { sleeping: false, .. }),
                matches!(m.variant, MobVariant::Bat { resting: true }),
                e.feet_pos(),
                w as f64 / 2.0,
                h as f64,
            )
        }
        _ => return None,
    };
    if resting_bat && e.random.next_int(4) != 0 {
        return None;
    }
    let mut fox_screech = false;
    if is_awake_fox && !bright && e.random.next_f32() < 0.1 {
        let (lo, hi) = (
            (feet.x - half - 16.0, feet.y - 16.0, feet.z - half - 16.0),
            (feet.x + half + 16.0, feet.y + height + 16.0, feet.z + half + 16.0),
        );
        let nearby = shared.players.values().any(|p| {
            p.level == snap.level_id
                && p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && p.pos.x >= lo.0
                && p.pos.x <= hi.0
                && p.pos.y >= lo.1
                && p.pos.y <= hi.1
                && p.pos.z >= lo.2
                && p.pos.z <= hi.2
        });
        fox_screech = !nearby;
    }
    // State-gated cat/wolf RNG rolls
    {
        let EntData::Mob(mob) = &e.data else {
            return None;
        };
        match &mob.variant {
            MobVariant::Cat { tame, .. } => {
                if !*tame {
                    return Some(crate::mobs::sounds::cat_ambient(mob, false, false, false));
                } else if mob.in_love > 0 {
                    return Some(crate::mobs::sounds::cat_ambient(mob, true, true, false));
                } else {
                    let purreow = e.random.next_int(4) == 0;
                    let EntData::Mob(mob) = &e.data else { return None };
                    return Some(crate::mobs::sounds::cat_ambient(mob, true, false, purreow));
                }
            }
            MobVariant::Wolf { anger_end_time, .. } => {
                let angry = *anger_end_time > 0 && *anger_end_time > snap.game_time;
                if angry {
                    return Some(crate::mobs::sounds::wolf_ambient(mob, true, false));
                } else {
                    let special = e.random.next_int(3) == 0;
                    let EntData::Mob(mob) = &e.data else { return None };
                    return Some(crate::mobs::sounds::wolf_ambient(mob, false, special));
                }
            }
            _ => {}
        }
    }
    let EntData::Mob(mob) = &e.data else {
        return None;
    };
    let baby = mob_is_baby_vanilla(mob);
    let in_water = mob.ai.state.in_water;
    match &mob.variant {
        MobVariant::Villager { sleeping, .. } => {
            if *sleeping {
                return None;
            }
            let trading = snap.trading_players.contains_key(&e.eid);
            Some(if trading {
                "minecraft:entity.villager.trade"
            } else {
                "minecraft:entity.villager.ambient"
            })
        }
        MobVariant::Goat { screaming, .. } => Some(if *screaming {
            "minecraft:entity.goat.screaming.ambient"
        } else {
            "minecraft:entity.goat.ambient"
        }),
        MobVariant::ZombifiedPiglin { anger_end_time, .. } => {
            let angry = *anger_end_time > 0 && *anger_end_time - snap.game_time > 0;
            Some(if angry {
                "minecraft:entity.zombified_piglin.angry"
            } else {
                "minecraft:entity.zombified_piglin.ambient"
            })
        }
        MobVariant::Zoglin { .. } => {
            let angry = mob
                .ai
                .brain
                .as_ref()
                .is_some_and(|b| b.has_memory(MemoryModuleType::AttackTarget));
            Some(if angry {
                "minecraft:entity.zoglin.angry"
            } else {
                "minecraft:entity.zoglin.ambient"
            })
        }
        MobVariant::Panda { main_gene, hidden_gene, .. } => {
            const RECESSIVE: [bool; 7] = [false, false, false, false, true, true, false];
            let idx = (*main_gene as usize).min(6);
            let var = if RECESSIVE[idx] {
                if main_gene == hidden_gene { *main_gene } else { 0 }
            } else {
                *main_gene
            };
            Some(match var {
                6 => "minecraft:entity.panda.aggressive_ambient",
                2 => "minecraft:entity.panda.worried_ambient",
                _ => "minecraft:entity.panda.ambient",
            })
        }
        MobVariant::Turtle { .. } => {
            if !in_water && e.on_ground && !baby {
                Some("minecraft:entity.turtle.ambient_land")
            } else {
                None
            }
        }
        MobVariant::HappyGhast { .. } => Some(if baby {
            "minecraft:entity.ghastling.ambient"
        } else {
            "minecraft:entity.happy_ghast.ambient"
        }),
        MobVariant::Fox { sleeping, .. } => Some(if *sleeping {
            "minecraft:entity.fox.sleep"
        } else if fox_screech {
            "minecraft:entity.fox.screech"
        } else {
            "minecraft:entity.fox.ambient"
        }),
        MobVariant::Horse { .. } => Some(if baby {
            "minecraft:entity.baby_horse.ambient"
        } else {
            "minecraft:entity.horse.ambient"
        }),
        MobVariant::Donkey { .. } => Some("minecraft:entity.donkey.ambient"),
        MobVariant::Mule { .. } => Some("minecraft:entity.mule.ambient"),
        MobVariant::SkeletonHorse { .. } => Some(if in_water {
            "minecraft:entity.skeleton_horse.ambient_water"
        } else {
            "minecraft:entity.skeleton_horse.ambient"
        }),
        MobVariant::ZombieHorse { .. } => Some("minecraft:entity.zombie_horse.ambient"),
        MobVariant::PolarBear { .. } => Some(if baby {
            "minecraft:entity.polar_bear.ambient_baby"
        } else {
            "minecraft:entity.polar_bear.ambient"
        }),
        MobVariant::Dolphin { .. } => Some(if in_water {
            "minecraft:entity.dolphin.ambient_water"
        } else {
            "minecraft:entity.dolphin.ambient"
        }),
        MobVariant::Axolotl { .. } => Some(if in_water {
            "minecraft:entity.axolotl.idle_water"
        } else {
            "minecraft:entity.axolotl.idle_air"
        }),
        MobVariant::Drowned { .. } => Some(if in_water {
            "minecraft:entity.drowned.ambient_water"
        } else {
            "minecraft:entity.drowned.ambient"
        }),
        MobVariant::Guardian { .. } => Some(if in_water {
            "minecraft:entity.guardian.ambient"
        } else {
            "minecraft:entity.guardian.ambient_land"
        }),
        MobVariant::ElderGuardian { .. } => Some(if in_water {
            "minecraft:entity.elder_guardian.ambient"
        } else {
            "minecraft:entity.elder_guardian.ambient_land"
        }),
        MobVariant::Nautilus { .. } => Some(match (baby, in_water) {
            (true, true) => "minecraft:entity.baby_nautilus.ambient",
            (true, false) => "minecraft:entity.baby_nautilus.ambient_land",
            (false, true) => "minecraft:entity.nautilus.ambient",
            (false, false) => "minecraft:entity.nautilus.ambient_land",
        }),
        MobVariant::ZombieNautilus { .. } => Some(if in_water {
            "minecraft:entity.zombie_nautilus.ambient"
        } else {
            "minecraft:entity.zombie_nautilus.ambient_land"
        }),
        MobVariant::Armadillo { state, .. } => {
            if crate::mobs::armadillo::is_scared(*state) {
                None
            } else {
                Some("minecraft:entity.armadillo.ambient")
            }
        }
        MobVariant::Creaking { is_active, .. } => {
            if *is_active {
                None
            } else {
                Some("minecraft:entity.creaking.ambient")
            }
        }
        MobVariant::Allay { .. } => Some(if mob.living.equipment[SLOT_MAINHAND].is_empty() {
            "minecraft:entity.allay.ambient_without_item"
        } else {
            "minecraft:entity.allay.ambient_with_item"
        }),
        _ => ambient::ambient_sound(&mob.variant),
    }
}

struct BaseTickOutcome {
    removed: bool,
    damage_emitted: bool,
    any_suffocating: bool,
}

fn push_extinguish_sound_parallel(
    e: &mut NonPlayerEntity,
    level_id: LevelId,
    effects: &mut EffectBatch,
) {
    let pitch = 1.6 + (e.random.next_f32() - e.random.next_f32()) * 0.4;
    let feet = e.feet_pos();
    let source = entity_sound_source_of(e);
    effects.push_sound(
        level_id,
        feet,
        "minecraft:entity.generic.extinguish_fire",
        source,
        0.7,
        pitch,
        None,
    );
}

#[inline]
fn sync_on_fire_flag_parallel(e: &mut NonPlayerEntity) {
    let fire = e.remaining_fire_ticks > 0;
    if fire == e.fire_bit_sent {
        return;
    }
    if let EntData::Mob(mob) = &e.data {
        let inv = mob
            .living
            .effects
            .contains_key(&health::effect_id("minecraft:invisibility"));
        let glo = mob
            .living
            .effects
            .contains_key(&health::effect_id("minecraft:glowing"));
        let gliding = mob.living.fall_flying;
        let flags = (if fire { beichen_player::shared_flags::ON_FIRE } else { 0 })
            | if inv { beichen_player::shared_flags::INVISIBLE } else { 0 }
            | if glo { beichen_player::shared_flags::GLOWING } else { 0 }
            | if gliding { beichen_player::shared_flags::FALL_FLYING } else { 0 };
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            0,
            mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
        ));
        e.fire_bit_sent = fire;
    } else {
        if let Some(value) = e.meta_value_at(0) {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(0, value));
        }
        e.fire_bit_sent = fire;
    }
}

/// Parallel equivalent of `entity_core::entity_base_tick` over `&CachedWorld4x4`
/// + `&mut EffectBatch`. Covers void, fire, lava, cactus, cobwebs, honey,
/// bubble columns, powder snow, sweet berry bush, wither rose, pressure plates,
/// tripwire, buttons, detector rails, hoppers, dripleaf, cauldrons, magma floor,
/// and freezing.
const BTB_NONE: u8 = 0;
const BTB_LAVA: u8 = 1;
const BTB_FIRE: u8 = 2;
const BTB_CACTUS: u8 = 3;
const BTB_CAULDRON: u8 = 4;
const BTB_BIG_DRIPLEAF: u8 = 5;
const BTB_BUBBLE_COLUMN: u8 = 6;
const BTB_HONEY_BLOCK: u8 = 7;
const BTB_POWDER_SNOW: u8 = 8;
const BTB_SWEET_BERRY_BUSH: u8 = 9;
const BTB_COBWEB: u8 = 10;
const BTB_WITHER_ROSE: u8 = 11;
const BTB_TRIPWIRE: u8 = 12;
const BTB_DETECTOR_RAIL: u8 = 13;
const BTB_HOPPER: u8 = 14;
const BTB_PITCHER_CROP: u8 = 15;
const BTB_PRESSURE_PLATE: u8 = 16;
const BTB_BUTTON: u8 = 17;
const BTB_MAGMA_BLOCK: u8 = 18;
const BTB_FARMLAND: u8 = 19;

/// L1-resident per-`BlockState` classification table (~27 KB) eliminating
/// 17-arm string matching + pressure-plate/button prefix scans inside every
/// entity's 3D AABB `entity_base_tick_parallel` scan.
static BASE_TICK_BLOCK_KIND: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
    (0..BlockState::count())
        .map(|id| {
            let state = BlockState(id as u16);
            if state.is_air() {
                return BTB_NONE;
            }
            match state.block().name() {
                "minecraft:lava" => BTB_LAVA,
                "minecraft:fire" | "minecraft:soul_fire" => BTB_FIRE,
                "minecraft:cactus" => BTB_CACTUS,
                "minecraft:water_cauldron" | "minecraft:powder_snow_cauldron" => BTB_CAULDRON,
                "minecraft:big_dripleaf" => BTB_BIG_DRIPLEAF,
                "minecraft:bubble_column" => BTB_BUBBLE_COLUMN,
                "minecraft:honey_block" => BTB_HONEY_BLOCK,
                "minecraft:powder_snow" => BTB_POWDER_SNOW,
                "minecraft:sweet_berry_bush" => BTB_SWEET_BERRY_BUSH,
                "minecraft:cobweb" => BTB_COBWEB,
                "minecraft:wither_rose" => BTB_WITHER_ROSE,
                "minecraft:tripwire" => BTB_TRIPWIRE,
                "minecraft:detector_rail" => BTB_DETECTOR_RAIL,
                "minecraft:hopper" => BTB_HOPPER,
                "minecraft:pitcher_crop" => BTB_PITCHER_CROP,
                "minecraft:magma_block" => BTB_MAGMA_BLOCK,
                "minecraft:farmland" => BTB_FARMLAND,
                n if beichen_world::blocks::misc::is_pressure_plate_name(n) => BTB_PRESSURE_PLATE,
                n if beichen_world::blocks::misc::button_arrow_activated(n) => BTB_BUTTON,
                _ => BTB_NONE,
            }
        })
        .collect()
});

#[inline]
fn base_tick_block_kind(state: BlockState) -> u8 {
    BASE_TICK_BLOCK_KIND[state.0 as usize]
}

fn entity_base_tick_parallel(
    e: &mut NonPlayerEntity,
    applied: Vec3,
    on_ground: bool,
    cached: &CachedWorld4x4<'_>,
    snap: &LevelParallelSnapshots,
    effects: &mut EffectBatch,
) -> BaseTickOutcome {
    entity_base_tick_parallel_inner(e, applied, on_ground, None, cached, snap, effects)
}

fn entity_base_tick_parallel_inner(
    e: &mut NonPlayerEntity,
    applied: Vec3,
    on_ground: bool,
    pre_in_water: Option<bool>,
    cached: &CachedWorld4x4<'_>,
    snap: &LevelParallelSnapshots,
    effects: &mut EffectBatch,
) -> BaseTickOutcome {
    let level_id = snap.level_id;
    let eid = e.eid;
    // 1. `checkBelowWorld`
    if e.feet_pos().y < snap.min_y as f64 - 64.0 {
        e.removed = true;
        effects.push_removal(level_id, eid, RemovalCause::OutOfWorld);
        return BaseTickOutcome {
            removed: true,
            damage_emitted: false,
            any_suffocating: false,
        };
    }

    let kind = e.kind;
    let pos = e.pos;
    let first_tick = e.first_tick;
    let is_mob = matches!(e.data, EntData::Mob(_));
    let is_living = matches!(
        kind,
        EntityKind::Mob(_) | EntityKind::ArmorStand | EntityKind::Mannequin | EntityKind::EnderDragon
    );
    let aabb = entity_aabb_of(kind, pos);

    // Non-mob fall distance accumulation
    if !is_mob && !matches!(e.data, EntData::FallingBlock { .. }) {
        let water_now = mc_physics::is_in_water(aabb, cached);
        e.fall_distance = if water_now {
            0.0
        } else {
            mc_rules::fall::accumulate_fall_distance(e.fall_distance, applied.y, false)
        };
        if on_ground {
            let landed_fall = e.fall_distance;
            e.fall_distance = 0.0;
            if landed_fall > 0.0 {
                let feet = e.feet_pos();
                let on_pos = BlockPos::new(
                    feet.x.floor() as i32,
                    (feet.y - 0.2).floor() as i32,
                    feet.z.floor() as i32,
                );
                if base_tick_block_kind(cached.block_state(on_pos)) == BTB_FARMLAND {
                    effects.push_post_hook(PostEntityHook::FarmlandTrample {
                        level: level_id,
                        pos: on_pos,
                        fall_distance: landed_fall,
                        eid,
                    });
                }
            }
        }
    } else if on_ground && !is_mob {
        e.fall_distance = 0.0;
    }
    e.first_tick = false;
    // `Entity.baseTick` clears `isInPowderSnow` ahead of the inside-block
    // scan; the powder section below sets it again for this tick. The
    // freezing section must not clear it: `travel_and_post_parallel` and
    // the serial `post_travel` trackers read this tick's value later.
    e.is_in_powder_snow = false;

    let moved_far = applied.x * applied.x + applied.y * applied.y + applied.z * applied.z
        > 0.9999900000002526 * 0.9999900000002526;
    let deflated = Aabb::new(
        aabb.min_x + 1.0e-5,
        aabb.min_y + 1.0e-5,
        aabb.min_z + 1.0e-5,
        aabb.max_x - 1.0e-5,
        aabb.max_y - 1.0e-5,
        aabb.max_z - 1.0e-5,
    );

    let mut in_lava = false;
    let mut in_fire = false;
    let mut in_cactus = false;
    let mut has_cauldron = false;
    let mut first_powder: Option<(BlockPos, BlockState)> = None;
    let mut powder_destroy_list: [Option<BlockPos>; 8] = [None; 8];
    let mut powder_destroy_len = 0usize;
    let mut first_berry: Option<BlockState> = None;
    let mut first_web: Option<BlockState> = None;
    let mut has_wither_rose = false;

    let ignores_triggers = beichen_state::level::ignores_block_triggers(&e.data);
    let x0 = aabb.min_x.floor() as i32;
    let x1 = (aabb.max_x - 1.0e-7).floor() as i32;
    let y0 = aabb.min_y.floor() as i32;
    let y1 = (aabb.max_y - 1.0e-7).floor() as i32;
    let z0 = aabb.min_z.floor() as i32;
    let z1 = (aabb.max_z - 1.0e-7).floor() as i32;

    let mut any_suffocating = false;
    let btb_lut = &*BASE_TICK_BLOCK_KIND;
    // Fast single-section scan (~75% of mobs): resolves `&Section` ONCE and
    // skips empty air sections in O(1), avoiding 12 repeated chunk/section lookups.
    let single_sec = (x0 >> 4) == (x1 >> 4) && (z0 >> 4) == (z1 >> 4) && (y0 >> 4) == (y1 >> 4);
    let direct_sec: Option<Option<&mc_world::section::Section>> = if single_sec {
        Some(
            cached
                .chunk(ChunkPos::new(x0 >> 4, z0 >> 4))
                .and_then(|lc| lc.chunk.section_index(y0).and_then(|si| lc.chunk.sections[si].as_deref())),
        )
    } else {
        None
    };
    let skip_empty_sec = matches!(direct_sec, Some(None))
        || matches!(direct_sec, Some(Some(s)) if s.non_empty_block_count == 0);
    if !skip_empty_sec {
        let fast_sec = direct_sec.flatten();
        for x in x0..=x1 {
            for y in y0..=y1 {
                for z in z0..=z1 {
                    let bp = BlockPos::new(x, y, z);
                    let state = match fast_sec {
                        Some(sec) => sec.get_block((x & 15) as usize, (y & 15) as usize, (z & 15) as usize),
                        None => cached.block_state(bp),
                    };
                    if !state.is_air() && !any_suffocating && state.physics().is_suffocating {
                        any_suffocating = true;
                    }
                    let bkind = btb_lut[state.0 as usize];
                    if bkind == BTB_NONE || bkind == BTB_MAGMA_BLOCK || bkind == BTB_FARMLAND {
                        continue;
                    }
                    match bkind {
                    BTB_LAVA => in_lava = true,
                    BTB_FIRE => in_fire = true,
                    BTB_CACTUS => in_cactus = true,
                    BTB_CAULDRON => {
                        has_cauldron = true;
                    }
                    BTB_BIG_DRIPLEAF => {
                        effects.push_post_hook(PostEntityHook::BigDripleafTilt {
                            level: level_id,
                            pos: bp,
                            feet_y: e.feet_pos().y,
                            on_ground: e.on_ground,
                        });
                    }
                    BTB_BUBBLE_COLUMN => {
                        let cell = Aabb::new(
                            x as f64,
                            y as f64,
                            z as f64,
                            x as f64 + 1.0,
                            y as f64 + 1.0,
                            z as f64 + 1.0,
                        );
                        if moved_far || deflated.intersects(&cell) {
                            let above_state = cached.block_state(BlockPos::new(x, y + 1, z));
                            let nothing_above = above_state.collision_shape().is_empty()
                                && !above_state.physics().has_fluid;
                            let drag_down = state.property("drag") == Some("true");
                            if nothing_above {
                                e.vel.y = above_bubble_column_y(e.vel.y, drag_down);
                                effects.push_post_hook(PostEntityHook::BubbleColumnParticles {
                                    level: level_id,
                                    pos: bp,
                                });
                            } else {
                                e.vel.y = inside_bubble_column_y(e.vel.y, drag_down);
                                e.fall_distance = 0.0;
                            }
                        }
                    }
                    BTB_HONEY_BLOCK => {
                        let bb_w = aabb.max_x - aabb.min_x;
                        if beichen_world::blocks::misc::honey_is_sliding_down(
                            bp,
                            e.feet_pos().y,
                            e.pos.x,
                            e.pos.z,
                            e.on_ground,
                            e.vel.y,
                            bb_w,
                        ) {
                            e.vel = beichen_world::blocks::misc::honey_slide_velocity(e.vel);
                            e.fall_distance = 0.0;
                            if is_mob {
                                effects.push_post_hook(PostEntityHook::HoneySlideSound {
                                    level: level_id,
                                    pos: e.pos,
                                });
                            }
                        }
                    }
                    BTB_POWDER_SNOW => {
                        if first_powder.is_none() {
                            first_powder = Some((bp, state));
                        }
                        if powder_destroy_len < powder_destroy_list.len() {
                            powder_destroy_list[powder_destroy_len] = Some(bp);
                            powder_destroy_len += 1;
                        }
                    }
                    BTB_SWEET_BERRY_BUSH => {
                        if first_berry.is_none() {
                            first_berry = Some(state);
                        }
                    }
                    BTB_COBWEB => {
                        if first_web.is_none() {
                            first_web = Some(state);
                        }
                    }
                    BTB_WITHER_ROSE => has_wither_rose = true,
                    BTB_TRIPWIRE if !ignores_triggers => {
                        effects.push_post_hook(PostEntityHook::TripwireTrigger {
                            level: level_id,
                            pos: bp,
                        });
                    }
                    BTB_DETECTOR_RAIL => {
                        effects.push_post_hook(PostEntityHook::DetectorRailTrigger {
                            level: level_id,
                            pos: bp,
                        });
                    }
                    BTB_HOPPER => {
                        effects.push_post_hook(PostEntityHook::HopperEntityInside {
                            level: level_id,
                            eid,
                            pos: bp,
                        });
                    }
                    BTB_PITCHER_CROP => {
                        if matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Ravager { .. }))
                            && snap.mob_griefing
                        {
                            effects.push_block_destroy(level_id, bp, true, Some(eid));
                        }
                    }
                    BTB_PRESSURE_PLATE => {
                        effects.push_post_hook(PostEntityHook::PressurePlateTrigger {
                            level: level_id,
                            eid,
                            pos: bp,
                        });
                    }
                    BTB_BUTTON => {
                        effects.push_post_hook(PostEntityHook::ButtonTrigger {
                            level: level_id,
                            pos: bp,
                        });
                    }
                    _ => {}
                    }
                }
            }
        }
    }

    let mut damage_emitted = false;
    let push_env_dmg = |effects: &mut EffectBatch, src: &'static str, amt: f32| {
        if is_mob {
            effects.push_damage(level_id, eid, src, None, amt, None);
        } else {
            effects.push_post_hook(PostEntityHook::EnvDamage {
                level: level_id,
                eid,
                source_type: src,
                amount: amt,
            });
        }
    };

    // Powder snow effect
    if let Some((_bp0, state0)) = first_powder {
        let feet = e.feet_pos();
        let feet_cell = BlockPos::new(
            feet.x.floor() as i32,
            feet.y.floor() as i32,
            feet.z.floor() as i32,
        );
        let in_block_powder =
            cached.block_state(feet_cell).block().name() == "minecraft:powder_snow";
        if let Some(mult) = mc_physics::stuck_modifiers(state0, false, !is_living || in_block_powder) {
            e.fall_distance = 0.0;
            e.stuck_speed_multiplier = mult;
        }
        if e.remaining_fire_ticks > 0 && snap.mob_griefing {
            for bp in powder_destroy_list[..powder_destroy_len].iter().flatten() {
                effects.push_block_destroy(level_id, *bp, false, None);
            }
        }
        let can_freeze = entity_can_freeze_fast(e);
        e.is_in_powder_snow = true;
        if can_freeze {
            e.ticks_frozen = (e.ticks_frozen + 1).min(BASE_TICKS_REQUIRED_TO_FREEZE);
        }
        e.remaining_fire_ticks = 0;
    }

    // Sweet berry bush effect
    if let Some(state0) = first_berry {
        let immune_berry = matches!(
            &e.data,
            EntData::Mob(m) if matches!(m.variant, MobVariant::Fox { .. } | MobVariant::Bee { .. })
        );
        if is_living && !immune_berry {
            if let Some(mult) = mc_physics::stuck_modifiers(state0, false, true) {
                e.fall_distance = 0.0;
                e.stuck_speed_multiplier = mult;
            }
            let age = state0
                .property("age")
                .and_then(|a| a.parse::<u32>().ok())
                .unwrap_or(0);
            let vel = e.vel;
            if age != 0
                && (vel.x.abs() >= 0.003000000026077032 || vel.z.abs() >= 0.003000000026077032)
                && vel.x * vel.x + vel.z * vel.z > 0.0
            {
                push_env_dmg(effects, "minecraft:sweet_berry_bush", 1.0);
                damage_emitted = true;
            }
        }
    }

    // Cobweb effect
    if let Some(state0) = first_web {
        // `Spider.makeStuckInBlock`: spiders and cave spiders are immune to cobwebs.
        let spider_immune = matches!(
            &e.data,
            EntData::Mob(m)
                if matches!(m.variant, MobVariant::Spider { .. } | MobVariant::CaveSpider { .. })
        );
        if !spider_immune {
            let weaving = matches!(
                &e.data,
                EntData::Mob(m) if m.living.effects.contains_key(&health::effect_id("minecraft:weaving"))
            );
            if let Some(mult) = mc_physics::stuck_modifiers(state0, weaving, true) {
                e.fall_distance = 0.0;
                e.stuck_speed_multiplier = mult;
            }
        }
    }

    // Wither rose effect
    if has_wither_rose
        && snap.difficulty_damage != damage::Difficulty::Peaceful
        && is_living
        && !matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Wither { .. }))
    {
        if let Some(eff) = mc_rules::effects::MobEffect::from_name("minecraft:wither") {
            effects.push_status_effect(
                level_id,
                eid,
                StatusEffectOp::Add {
                    effect_id: eff.id,
                    duration: 40,
                    amplifier: 0,
                    ambient: false,
                    show_particles: true,
                    show_icon: true,
                },
            );
        }
    }

    let in_lava_while_fire_ticks = !first_tick && in_lava;
    let fire_immune = entity_fire_immune_local(e);

    // Remaining fire ticks
    let remaining = e.remaining_fire_ticks;
    if remaining > 0 {
        if fire_immune {
            e.remaining_fire_ticks = 0;
        } else if cached_mob_in_rain(cached, e, snap.world_raining, snap.sea_level) {
            e.remaining_fire_ticks = 0;
            push_extinguish_sound_parallel(e, level_id, effects);
        } else {
            if remaining % 20 == 0 && !in_lava_while_fire_ticks {
                push_env_dmg(effects, "minecraft:on_fire", 1.0);
                damage_emitted = true;
            }
            e.remaining_fire_ticks = remaining - 1;
        }
    }
    let was_on_fire = e.remaining_fire_ticks > 0;

    // Lava contact: when `!in_lava && applied == Vec3::ZERO`, `aabb` contains
    // zero lava cells and the entity did not sweep from another position, so
    // `lava_contact_moving` over the deflated sub-box is provably false.
    let lava_contact = if kind == EntityKind::Item {
        let seg = e.item_last_move.as_deref().copied();
        mc_physics::fluid::item_lava_contact(cached, aabb, pos, seg)
    } else if !in_lava && applied.x == 0.0 && applied.y == 0.0 && applied.z == 0.0 {
        false
    } else {
        mc_physics::fluid::lava_contact_moving(
            cached,
            aabb,
            Vec3::new(pos.x - applied.x, pos.y - applied.y, pos.z - applied.z),
            pos,
        )
    };
    if lava_contact && !fire_immune {
        if e.remaining_fire_ticks < 300 {
            e.remaining_fire_ticks = 300;
        }
        push_env_dmg(effects, "minecraft:lava", 4.0);
        damage_emitted = true;
    }
    if in_fire && !fire_immune {
        if e.remaining_fire_ticks < 160 {
            e.remaining_fire_ticks = 160;
        }
        push_env_dmg(effects, "minecraft:in_fire", 1.0);
        damage_emitted = true;
    }

    // Water / cauldron extinguish
    let burning = e.remaining_fire_ticks > 0;
    if burning && has_cauldron {
        effects.push_post_hook(PostEntityHook::LayeredCauldronDouse {
            level: level_id,
            eid,
        });
    }
    if burning && pre_in_water.unwrap_or_else(|| mc_physics::is_in_water(aabb, cached)) {
        e.remaining_fire_ticks = e.remaining_fire_ticks.min(0);
    }
    if was_on_fire && e.remaining_fire_ticks <= 0 {
        push_extinguish_sound_parallel(e, level_id, effects);
    }
    sync_on_fire_flag_parallel(e);

    if in_cactus {
        push_env_dmg(effects, "minecraft:cactus", 1.0);
        damage_emitted = true;
    }

    // Magma block hot floor
    if on_ground && matches!(kind, EntityKind::Mob(_) | EntityKind::EnderDragon) && !fire_immune {
        let feet = e.feet_pos();
        let on_pos = BlockPos::new(
            e.pos.x.floor() as i32,
            (feet.y - 0.2).floor() as i32,
            e.pos.z.floor() as i32,
        );
        if base_tick_block_kind(cached.block_state(on_pos)) == BTB_MAGMA_BLOCK {
            push_env_dmg(effects, "minecraft:hot_floor", 1.0);
            damage_emitted = true;
        }
    }

    let freezing = match &e.data {
        EntData::Mob(m) => m.living.effects.get(&mc_rules::effects::FREEZING),
        _ => None,
    };
    if is_living && (e.is_in_powder_snow || e.ticks_frozen > 0 || freezing.is_some()) {
        let (ticks, hurt) = beichen_state::entity_util::mob_freezing_step(
            e.ticks_frozen, e.is_in_powder_snow, entity_can_freeze_fast(e), e.tick_count(), freezing,
        );
        let changed = e.ticks_frozen != ticks;
        e.ticks_frozen = ticks;
        if changed {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                7,
                mc_protocol::metadata::EntityDataValue::Int(ticks),
            ));
        }
        if hurt {
            push_env_dmg(effects, "minecraft:freeze", 1.0);
            damage_emitted = true;
        }
    }

    BaseTickOutcome {
        removed: false,
        damage_emitted,
        any_suffocating,
    }
}

fn tick_living_timers_parallel(
    e: &mut NonPlayerEntity,
    shared: &ParallelSharedCtx<'_>,
) -> (bool, bool) {
    let game_time_now = shared.snapshots.game_time;
    let EntData::Mob(mob) = &mut e.data else {
        return (false, false);
    };
    mob.living.swing_state.tick();
    if mob.living.hurt_time > 0 {
        mob.living.hurt_time -= 1;
    }
    if mob.living.damage_cooldown_time > 0 {
        mob.living.damage_cooldown_time -= 1;
    }
    let clear = match mob.living.last_hurt_by_player.as_mut() {
        Some((_, t)) if *t > 0 => {
            *t -= 1;
            false
        }
        Some(_) => true,
        None => false,
    };
    if clear {
        mob.living.last_hurt_by_player = None;
    }
    if mob.ai.state.last_damage_panics && game_time_now - mob.ai.state.last_damage_stamp > 40 {
        mob.ai.state.last_damage_panics = false;
    }

    // `lastHurtMob` expiry against immutable players + snapshot
    if let Some(target) = mob.ai.state.last_hurt_mob.map(|r| r.id) {
        let alive = match shared.players.get(&target) {
            Some(p) => !p.dead,
            None => shared
                .query
                .mob_index(target)
                .and_then(|i| shared.mob_snapshot.get(i))
                .is_some_and(|m| m.is_alive),
        };
        if !alive {
            mob.ai.state.last_hurt_mob = None;
        }
    }

    // `lastHurtByMob` expiry
    if mob.living.last_hurt_by_mob_uuid.is_some() {
        let ticks = mob.living.last_hurt_by_mob_ticks + 1;
        let held_ref = mob.ai.state.last_hurt_by_mob;
        let forget = held_ref.is_some_and(|r| {
            let alive = match shared.players.get(&r.id) {
                Some(p) => !p.dead,
                None => shared
                    .query
                    .mob_index(r.id)
                    .and_then(|i| shared.mob_snapshot.get(i))
                    .is_some_and(|m| m.is_alive),
            };
            !alive || ticks > 100
        });
        if forget {
            mob.living.last_hurt_by_mob_uuid = None;
            mob.living.last_hurt_by_mob_ticks = 0;
            mob.ai.state.last_hurt_by_mob = None;
        } else {
            mob.living.last_hurt_by_mob_ticks = ticks;
        }
    }

    let dying = mob.living.is_dead_or_dying();
    let protector_teardown = dying
        && matches!(
            mob.variant,
            MobVariant::Creaking {
                home_pos: Some(_),
                is_tearing_down: true,
                ..
            }
        );
    (dying, protector_teardown)
}

/// Tick all active status effects on `e` in parallel.
///
/// Heals (`Regeneration`), expirations, attribute detach/refresh, and effect
/// particle metadata sync execute 100% locally. Only on the exact tick a
/// damaging effect (`Poison`/`Wither`) fires does it emit `DamageIntent` into
/// `EffectBatch` and return `Some(AfterEffectDamage)` for bit-exact Join flush.
fn tick_mob_effects_parallel(
    e: &mut NonPlayerEntity,
    snap: &LevelParallelSnapshots,
    effects: &mut EffectBatch,
) -> Option<DeferredResumeStage> {
    let (ids, inverted) = {
        let EntData::Mob(mob) = &e.data else {
            return None;
        };
        if mob.living.effects.is_empty() {
            return None;
        }
        let inverted = (entity_type_flags(mob.type_id()) & ETF_INVERTED_HEAL_HARM) != 0;
        let ids: Vec<u16> = mob.living.effects.keys().copied().collect();
        (ids, inverted)
    };

    let tick_count = snap.tick_count as i32;
    let level_id = snap.level_id;
    let eid = e.eid;

    for id in ids {
        let (outcome, old_amp) = {
            let EntData::Mob(mob) = &mut e.data else {
                return None;
            };
            let Some(mut inst) = mob.living.effects.get(&id).cloned() else {
                continue;
            };
            let ctx = EffectTickCtx {
                entity_tick_count: tick_count,
                health: mob.living.health,
                max_health: mob.living.max_health(),
                absorption: mob.living.absorption,
                inverted_heal_and_harm: inverted,
                is_player: false,
                has_raid_omen_position: false,
                is_spectator: false,
            };
            let old_amp = inst.amplifier;
            let (outcome, _) = inst.tick_server(&ctx);
            if let Some(cur) = mob.living.effects.get_mut(&id) {
                *cur = inst;
            }
            (outcome, old_amp)
        };

        let mut damage_fired = false;
        let apply_action = |e: &mut NonPlayerEntity,
                            action: TickAction,
                            effects: &mut EffectBatch,
                            damage_fired: &mut bool| {
            match action {
                TickAction::Heal(n) => {
                    let healed_to = {
                        let EntData::Mob(mob) = &mut e.data else { return };
                        if mob.living.is_dead_or_dying() {
                            return;
                        }
                        let new = (mob.living.health + n).min(mob.living.max_health());
                        if new == mob.living.health {
                            return;
                        }
                        mob.living.health = new;
                        new
                    };
                    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                        9,
                        mc_protocol::metadata::EntityDataValue::Float(healed_to),
                    ));
                }
                TickAction::Damage { source, amount } => {
                    let name = match source {
                        effects::DamageType::Magic => "minecraft:magic",
                        effects::DamageType::Wither => "minecraft:wither",
                        _ => "minecraft:magic",
                    };
                    effects.push_damage(level_id, eid, name, None, amount, None);
                    *damage_fired = true;
                }
                TickAction::Exhaust(_) | TickAction::Eat { .. } => {}
            }
        };

        let (expired, downgraded) = match outcome {
            TickOutcome::Applied(act) => {
                apply_action(e, act, effects, &mut damage_fired);
                (false, None)
            }
            TickOutcome::AppliedAndExpire(act) => {
                apply_action(e, act, effects, &mut damage_fired);
                (true, None)
            }
            TickOutcome::Downgraded(act) => {
                if let Some(act) = act {
                    apply_action(e, act, effects, &mut damage_fired);
                }
                (false, Some(old_amp))
            }
            TickOutcome::Expire => (true, None),
            TickOutcome::Alive => (false, None),
        };

        if damage_fired {
            return Some(DeferredResumeStage::AfterEffectDamage {
                effect_id: id,
                expired,
                downgraded_old_amp: downgraded,
            });
        }

        if expired {
            if let EntData::Mob(mob) = &mut e.data
                && let Some(inst) = mob.living.effects.remove(&id)
            {
                detach_effect_attributes(mob, &inst);
            }
        } else if let Some(old_amp) = downgraded
            && let EntData::Mob(mob) = &mut e.data
        {
            if let Some(new_amp) = mob.living.effects.get(&id).map(|inst| inst.amplifier) {
                detach_effect_attributes_at(mob, id, old_amp);
                attach_effect_attributes(mob, id, new_amp);
                mob.attr_idx =
                    beichen_player::entity::living::AttrIdx::from_map(&mob.living.attributes);
            }
        }
    }

    push_effect_meta_parallel(e);
    None
}

fn push_effect_meta_parallel(e: &mut NonPlayerEntity) {
    let next = {
        let EntData::Mob(mob) = &e.data else { return };
        (
            mob.living
                .effects
                .values()
                .filter(|i| i.visible)
                .map(beichen_player::entity::living::effect_particle_color)
                .collect::<Vec<i32>>(),
            effects::all_effects_ambient(mob.living.effects.values()),
            mob.living
                .effects
                .contains_key(&health::effect_id("minecraft:invisibility")),
            mob.living
                .effects
                .contains_key(&health::effect_id("minecraft:glowing")),
        )
    };
    let changed = {
        let EntData::Mob(mob) = &mut e.data else { return };
        let unchanged = match &mob.living.effect_meta_shadow {
            Some(sent) => *sent == next,
            None => next == (Vec::new(), false, false, false),
        };
        if !unchanged {
            mob.living.effect_meta_shadow = Some(next.clone());
        }
        !unchanged
    };
    if !changed {
        return;
    }
    // Index 0 shared flags first, then particles (10) & ambience (11).
    let (colours, ambient, want_inv, want_glo) = next;
    let gliding = matches!(&e.data, EntData::Mob(m) if m.living.fall_flying);
    let fire = e.remaining_fire_ticks > 0;
    let flags = (if fire { beichen_player::shared_flags::ON_FIRE } else { 0 })
        | if want_inv { beichen_player::shared_flags::INVISIBLE } else { 0 }
        | if want_glo { beichen_player::shared_flags::GLOWING } else { 0 }
        | if gliding { beichen_player::shared_flags::FALL_FLYING } else { 0 };
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        0,
        mc_protocol::metadata::EntityDataValue::Byte(flags as i8),
    ));
    e.fire_bit_sent = fire;
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        10,
        mc_protocol::metadata::EntityDataValue::Particles(
            colours
                .into_iter()
                .map(|colour| {
                    mc_protocol::metadata::ParticleOptions::named(
                        "minecraft:entity_effect",
                        mc_protocol::metadata::ParticleData::Color(colour),
                    )
                })
                .collect(),
        ),
    ));
    e.push_meta(mc_protocol::metadata::EntityDataItem::new(
        11,
        mc_protocol::metadata::EntityDataValue::Boolean(ambient),
    ));
}

fn ageable_tick_parallel(
    e: &mut NonPlayerEntity,
    level_id: LevelId,
    effects: &mut EffectBatch,
) {
    let eid = e.eid;
    let (emit, became_adult, dims) = {
        let EntData::Mob(mob) = &mut e.data else { return };
        if mob.living.dead || mob.living.health <= 0.0 || !mob.is_ageable() {
            return;
        }
        if mob.age != 0 {
            mob.in_love = 0;
        }
        if mob.in_love > 0 {
            mob.in_love -= 1;
        }
        let mut emit: Option<(&'static str, f64, bool)> = None;
        if mob.forced_age_timer > 0 {
            if mob.forced_age_timer % 4 == 0 {
                emit = Some(("minecraft:happy_villager", 0.0, true));
            }
            mob.forced_age_timer -= 1;
        }
        if mob.age_lock_particle_timer > 0 {
            if mob.age_lock_particle_timer % 2 == 0 {
                emit = Some(if mob.age_locked {
                    ("minecraft:pause_mob_growth", 0.2, false)
                } else {
                    ("minecraft:reset_mob_growth", 0.0, false)
                });
            }
            mob.age_lock_particle_timer -= 1;
        }
        let age = mob.age;
        let new_age = if mob.can_age_up() {
            age + 1
        } else if age > 0 {
            age - 1
        } else {
            age
        };
        let mut became_adult = false;
        let mut baby_meta = None;
        if new_age != age {
            let baby_flag = set_age(mob, new_age);
            became_adult = baby_flag == Some(false);
            baby_meta = baby_flag;
        }
        let dims = mob.dims();
        if let Some(baby) = baby_meta {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(baby),
            ));
        }
        (emit, became_adult, dims)
    };
    if became_adult {
        effects.push_post_hook(PostEntityHook::MobAgeBoundary { eid });
    }
    if let Some((particle, offset, forced_age)) = emit {
        let (w, h) = (dims.0 as f64, dims.1 as f64);
        let (feet_x, feet_y, feet_z) = (e.pos.x, e.pos.y - h / 2.0, e.pos.z);
        let dx = (2.0 * e.random.next_f64() - 1.0) * w;
        let y = if forced_age {
            feet_y + h * e.random.next_f64() + 0.5
        } else {
            feet_y + h * ((2.0 * e.random.next_f64() - 1.0) * 0.2) + h + offset
        };
        let dz = (2.0 * e.random.next_f64() - 1.0) * w;
        effects.push_particle(
            level_id,
            particle,
            Vec3::new(feet_x + dx, y, feet_z + dz),
            Vec3::ZERO,
            0.0,
            1,
            None,
        );
    }
}

/// 100% parallel `Mob.burnUndead` over `CachedWorld4x4` (eliminates the dawn
/// sunburn serial fallback cliff completely!).
fn sun_burn_parallel(
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    snap: &LevelParallelSnapshots,
    effects: &mut EffectBatch,
) {
    if !snap.monsters_burn_now {
        return;
    }
    let h = match &e.data {
        EntData::Mob(mob) => {
            if !burns_in_daylight_variant(&mob.variant)
                || mob.living.dead
                || mob.living.health <= 0.0
            {
                return;
            }
            mob.dims().1 as f64
        }
        _ => return,
    };
    let feet = Vec3::new(e.pos.x, e.pos.y - h / 2.0, e.pos.z);
    let eye = Vec3::new(feet.x, feet.y + h * 0.85, feet.z);
    let eye_pos = BlockPos::new(
        eye.x.floor() as i32,
        eye.y.floor() as i32,
        eye.z.floor() as i32,
    );
    let br = cached_light_magic_value(cached, eye_pos, snap.sky_darken);
    if br <= 0.5 {
        return;
    }
    if e.random.next_f32() * 30.0 >= ((br - 0.4) * 2.0) as f32 {
        return;
    }
    let in_water = mc_ai::world::is_water_state(cached.block_state(BlockPos::new(
        feet.x.floor() as i32,
        feet.y.floor() as i32,
        feet.z.floor() as i32,
    )));
    let sees_sky = cached_can_see_sky(cached, eye_pos);
    if in_water || (snap.rain && sees_sky) || !sees_sky {
        return;
    }
    let head_damageable = match &e.data {
        EntData::Mob(mob) => {
            let head = &mob.living.equipment[SLOT_HEAD];
            if head.is_empty() {
                None
            } else {
                Some(beichen_menu::is_damageable(head))
            }
        }
        _ => return,
    };
    match head_damageable {
        None => {
            e.remaining_fire_ticks = e.remaining_fire_ticks.max(160);
        }
        Some(true) => {
            let dmg = e.random.next_int(2);
            effects.push_post_hook(PostEntityHook::MobHeadSunDamage { eid: e.eid, dmg });
        }
        Some(false) => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn sync_mob_body_cached(
    state: &mut PathMob,
    cached: &CachedWorld4x4<'_>,
    e: &LiveEntitySync,
    mob: &mut MobData,
    feet: Vec3,
    w: f32,
    h: f32,
    snap: &LevelParallelSnapshots,
    difficulty_effective: f32,
    raid: crate::raids::RaidSnapshot,
) {
    state.xo = state.pos.x;
    state.zo = state.pos.z;
    state.pos = feet;
    (state.slime_size, state.slime_is_magma) = match &mob.variant {
        MobVariant::Slime { size, .. } => (*size, false),
        MobVariant::MagmaCube { size, .. } => (*size, true),
        _ => (1, false),
    };
    state.bb_width = w;
    state.bb_height = h;
    state.on_ground = e.on_ground;
    state.y_rot = e.y_rot;
    state.x_rot = e.x_rot;
    state.eid = e.eid;
    state.tick_count = e.tick_count;
    state.type_id = mob.type_id();
    state.nav_kind = mob.ai.navigation.kind;
    state.is_baby = mob_is_baby(mob);
    state.age = mob.age;
    if let MobVariant::Pufferfish {
        inflate_counter,
        deflate_timer,
        ..
    } = mob.variant
    {
        state.pufferfish_inflate_counter = inflate_counter;
        state.pufferfish_deflate_timer = deflate_timer;
    }
    state.cube_pickup_ready = match &mob.variant {
        MobVariant::SulfurCube { pickup_timer, .. } => *pickup_timer <= 0,
        _ => true,
    };
    state.is_in_love = mob.in_love > 0;
    state.no_action_time = mob.no_action_time;
    state.squid_movement_vector = match mob.variant {
        MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => {
            motion.movement_vector
        }
        _ => Vec3::ZERO,
    };
    state.is_on_fire = e.remaining_fire_ticks > 0;
    state.delta_movement = e.vel;
    state.main_hand = mob.living.equipment[SLOT_MAINHAND].item;
    state.off_hand = mob.living.equipment[SLOT_OFFHAND].item;
    state.head_item = mob.living.equipment[SLOT_HEAD].item;
    state.can_pick_up_loot = mob.can_pick_up_loot;
    state.movement_speed = mob.attr_idx.movement_speed(&mob.living.attributes);
    state.follow_range = mob.attr_idx.follow_range(&mob.living.attributes);
    state.flying_speed = mob.attr_idx.flying_speed(&mob.living.attributes);
    state.max_up_step = mob.attr_idx.step_height(&mob.living.attributes) as f32;
    state.no_gravity = e.no_gravity;
    state.horizontal_collision = mob.horizontal_collision;
    state.line_of_sight_blocked = matches!(
        mob.variant,
        MobVariant::Ravager { stunned_tick, roar_tick, .. } if stunned_tick > 0 || roar_tick > 0
    );
    state.swinging = false;
    state.difficulty_effective = difficulty_effective;
    state.max_fall_distance =
        crate::mobs::core::world_view::max_fall_distance(mob, state.target.is_some(), snap.difficulty);
    state.has_raid = raid.has_raid;
    state.raid_active = raid.active;
    state.raid_over = raid.over;
    state.raid_loss = raid.loss;
    state.raid_center = raid.center;
    state.raid_in_village = raid.in_village;
    state.raid_has_live_leader = raid.has_live_leader;
    state.celebrating = crate::raids::raider(mob)
        .map(|r| r.celebrating)
        .unwrap_or(false);
    state.villager_gift_table = villager_gift_table(mob);
    state.villager_bone_meal = villagers::bone_meal_stock(mob);
    state.villager_is_farmer = villagers::is_farmer(mob);
    state.villager_has_farm_seeds = villagers::has_farm_seeds(mob);
    state.villager_secondary_blocks = villagers::secondary_poi_blocks(mob);
    let (in_water, fluid_height, in_lava, on_climbable) = {
        let hw = w as f64 * 0.5;
        let fx0 = (feet.x - hw).floor() as i32;
        let fx1 = (feet.x + hw - 1.0e-7).floor() as i32;
        let fz0 = (feet.z - hw).floor() as i32;
        let fz1 = (feet.z + hw - 1.0e-7).floor() as i32;
        let fy0 = feet.y.floor() as i32;
        if section_range_has_no_fluid(cached, fx0, fx1, fy0, fy0 + 1, fz0, fz1) {
            let climb = match spider::on_climbable(mob) {
                Some(climbing) => climbing,
                None => {
                    let cx = feet.x.floor() as i32;
                    let cz = feet.z.floor() as i32;
                    cached
                        .chunk(ChunkPos::new(cx >> 4, cz >> 4))
                        .and_then(|lc| {
                            lc.chunk
                                .section_index(fy0)
                                .and_then(|si| lc.chunk.sections[si].as_deref())
                        })
                        .is_some_and(|sec| {
                            sec.non_empty_block_count != 0
                                && sec
                                    .get_block(
                                        (cx & 15) as usize,
                                        (fy0 & 15) as usize,
                                        (cz & 15) as usize,
                                    )
                                    .is_climbable()
                        })
                }
            };
            (false, 0.0, false, climb)
        } else {
            let (in_w, fh, in_l, feet_state) = sample_mob_fluids_full(cached, feet, w, h);
            let climb = match spider::on_climbable(mob) {
                Some(climbing) => climbing,
                None => feet_state.is_climbable(),
            };
            (in_w, fh, in_l, climb)
        }
    };
    state.on_climbable = on_climbable;
    // `state.light_level_magic` is only read by spiders (`spider.rs`) and
    // endermen (`enderman.rs`); skip the chunk/light-nibble lookup for all
    // other mobs.
    state.light_level_magic = if matches!(
        mob.variant,
        MobVariant::Spider { .. }
            | MobVariant::CaveSpider { .. }
            | MobVariant::Enderman { .. }
    ) {
        cached_light_magic_value(cached, eye_block_pos(state.pos, state.eye_y()), snap.sky_darken)
            as f32
    } else {
        0.0
    };
    state.has_invisibility = !mob.living.effects.is_empty()
        && mob.living.effects.contains_key(&invisibility_effect_id());
    state.wander_target = match &mob.variant {
        MobVariant::WanderingTrader { wander_target, .. } => *wander_target,
        _ => None,
    };
    match &mob.variant {
        MobVariant::Evoker {
            spell_casting_tick_count,
            current_spell,
            raider,
        }
        | MobVariant::Illusioner {
            spell_casting_tick_count,
            current_spell,
            raider,
        } => {
            state.spell_casting_tick_count = *spell_casting_tick_count;
            state.current_spell = *current_spell;
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Vindicator { johnny, raider } => {
            state.johnny = *johnny;
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Pillager { raider, .. } => {
            state.patrolling = raider.patrolling;
            state.patrol_leader = raider.patrol_leader;
            state.patrol_target = raider.patrol_target;
        }
        MobVariant::Vex {
            charging,
            bound_origin,
            owner,
            ..
        } => {
            state.vex_charging = *charging;
            state.vex_bound_origin = *bound_origin;
            state.owner_id = *owner;
        }
        _ => {}
    }
    state.in_water = in_water;
    state.in_liquid = in_water || in_lava;
    state.in_lava = in_lava;
    state.fluid_height = fluid_height;
    state.fluid_jump_threshold = if (h as f64 * 0.85) < 0.4 { 0.0 } else { 0.4 };
    state.in_water_or_rain = in_water
        || (snap.rain
            && cached_can_see_sky(
                cached,
                BlockPos::new(
                    feet.x.floor() as i32,
                    feet.y.floor() as i32,
                    feet.z.floor() as i32,
                ),
            ));
    state.is_bright_outside = snap.sky_darken < 4;
    state.is_alive = !mob.living.is_dead_or_dying();
    state.hurt_time = mob.living.hurt_time;
    state.air_supply = mob.living.air_supply;
}

fn run_mob_ai_step_parallel(
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    ws: &mut MobWorkerScratch,
    out: &mut BatchOutput,
) -> (u32, u32, bool, bool) {
    let snap = shared.snapshots;
    let eid = e.eid;
    let live = LiveEntitySync {
        eid,
        tick_count: e.tick_count(),
        on_ground: e.on_ground,
        y_rot: e.y_rot,
        x_rot: e.x_rot,
        remaining_fire_ticks: e.remaining_fire_ticks,
        vel: e.vel,
        no_gravity: e.no_gravity,
        is_passenger: e.vehicle.is_some(),
    };
    // `difficulty_effective` is only read by Evoker/Illusioner spell goals.
    let difficulty_effective = if matches!(
        &e.data,
        EntData::Mob(m) if matches!(
            m.variant,
            MobVariant::Evoker { .. } | MobVariant::Illusioner { .. }
        )
    ) {
        let cp = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
        let (local_time, moon_b) = match cached.chunk(cp) {
            Some(lc) => (lc.chunk.inhabited_time, snap.moon_brightness),
            None => (0, 0.0),
        };
        crate::spawning::DifficultyInstance::new(
            snap.difficulty_id,
            snap.overworld_clock_time,
            local_time,
            moon_b,
        )
        .effective()
    } else {
        0.0
    };

    let raid_snap = if snap.raid_snapshots.is_empty() {
        Default::default()
    } else {
        snap.raid_snapshots.get(&eid).copied().unwrap_or_default()
    };
    let villager_home_section = if snap.villager_home_sections.is_empty() {
        None
    } else {
        snap.villager_home_sections.get(&eid).copied()
    };
    let home_pois: &[BlockPos] = villager_home_section
        .or(raid_snap.home_section)
        .and_then(|key| shared.home_pois.get(&key))
        .map(|(list, _)| list.as_slice())
        .unwrap_or(&[]);
    let (village_sections, occupied_pois, villager_reputation, golem_wanters) =
        if snap.golem_views.is_empty() {
            (
                &snap.empty_sections,
                &snap.empty_pois,
                &snap.empty_reputation,
                &snap.empty_wanters,
            )
        } else {
            match snap.golem_views.get(&eid) {
                Some(gv) => (
                    &gv.sections,
                    &gv.occupied_pois,
                    &gv.villager_reputation,
                    &gv.golem_wanters,
                ),
                None => (
                    &snap.empty_sections,
                    &snap.empty_pois,
                    &snap.empty_reputation,
                    &snap.empty_wanters,
                ),
            }
        };

    let mut ai_rng = MobRng(&mut e.random);
    let EntData::Mob(mob) = &mut e.data else {
        return (0, 0, false, false);
    };
    mob.ai.state.warden_anger = if snap.warden_anger.is_empty() {
        None
    } else {
        snap.warden_anger.get(&eid).copied()
    };
    mob.ai.state.fox = if snap.fox_views.is_empty() {
        None
    } else {
        snap.fox_views.get(&eid).copied()
    };

    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);

    // Swap `Box<PathMob>` pointers (8 B) instead of dereferencing and copying ~1.5 KiB by value!
    std::mem::swap(&mut ws.path_mob, &mut mob.ai.state);
    let state = &mut *ws.path_mob;
    sync_mob_body_cached(
        state,
        cached,
        &live,
        mob,
        feet,
        w,
        h,
        snap,
        difficulty_effective,
        raid_snap,
    );
    bee::fill_species(state, mob, snap.game_time);
    pets::fill_tamable(state, mob, live.is_passenger);
    cat::fill_species(state, mob);
    misc::fill_panda(state, mob);
    state.dolphin_got_fish = matches!(&mob.variant, MobVariant::Dolphin { got_fish: true, .. });
    state.persistent_anger_target = neutral::persistent_target(mob);
    state.persistent_anger_all =
        neutral::anger_at_all_players(mob, snap.game_time, snap.universal_anger);
    state.is_leashed = mob.leash.as_ref().is_some_and(|l| l.holder.is_some());
    state.leashed_to_knot = matches!(
        mob.leash.as_ref().and_then(|l| l.holder.as_ref()),
        Some(beichen_player::entity::leash::LeashHolder::Knot(_))
    );
    state.passenger_ids.clear();
    state.passenger_ids.extend_from_slice(&e.passengers);
    state.stays_still = happy_ghast::is_on_still_timeout(mob);
    state.has_body_armour = !mob.living.equipment[SLOT_BODY].is_empty();
    state.player_created =
        matches!(mob.variant, MobVariant::IronGolem { player_created: true, .. });
    if crate::raids::raider(mob).is_some() {
        state.no_action_time += 2;
    }

    let scheduled = if matches!(mob.variant, MobVariant::Villager { .. }) {
        if mob.age < 0 {
            snap.baby_villager_schedule
        } else {
            snap.adult_villager_schedule
        }
    } else {
        None
    };
    let has_doors = matches!(
        mob.ai.brain.as_ref().and_then(|b| b.get(MemoryModuleType::DoorsToClose)),
        Some(MemoryValue::GlobalPosSet(doors)) if !doors.is_empty()
    );
    let door_walkers = if has_doors {
        &snap.door_walkers
    } else {
        &snap.empty_walkers
    };
    let (trading_player, display_offers) = villagers::trade_view(mob, eid, shared.players);

    let view = ParallelMobWorld {
        level_id: snap.level_id,
        cached,
        players: shared.players,
        player_uuid_index: shared.player_uuid_index,
        mobs: shared.mob_snapshot,
        vehicles: shared.vehicles,
        llama_caravan: shared.llama_caravan,
        ally: shared.ally,
        mob_eid: eid,
        mob_type: mob.type_id(),
        query: shared.query,
        difficulty: snap.difficulty,
        scoreboard: shared.scoreboard,
        pvp: snap.pvp,
        game_time: snap.game_time,
        mob_griefing: snap.mob_griefing,
        universal_anger: snap.universal_anger,
        sky_darken: snap.sky_darken,
        rng: mc_ai::SimpleRng::new(snap.tick_count ^ ((eid as u64) << 32)),
        raids: shared.raids,
        home_pois,
        village_sections,
        occupied_pois,
        villager_reputation,
        golem_wanters,
        door_walkers,
        scheduled_activity: scheduled,
        trading_player,
        display_offers,
        dimension: shared.dimension,
        raining: snap.rain,
        knobs: shared.knobs,
        server_lagging: shared.server_lagging,
    };

    ws.tmp_actions.clear();
    mob.ai
        .server_ai_step(state, &view, &mut ai_rng, &mut ws.tmp_actions);

    if let Some(brain) = &mob.ai.brain {
        state.target = brain
            .get_entity(MemoryModuleType::AttackTarget)
            .and_then(|id| view.entity_ref(id));
    }

    if state.is_using_item {
        state.use_item_ticks += 1;
        let duration = health::use_duration_ticks(&ItemStack {
            item: state.use_item,
            count: 1,
            patch: Default::default(),
        });
        if duration > 0 && state.use_item_ticks >= duration {
            state.is_using_item = false;
            state.use_item_ticks = 0;
            ws.tmp_actions
                .push(AiAction::FinishUsingItem(state.use_item_hand));
        }
    }

    e.y_rot = state.y_rot;
    e.x_rot = state.x_rot;
    if state.delta_movement != Vec3::ZERO {
        e.vel = state.delta_movement;
        state.delta_movement = Vec3::ZERO;
    }
    mob.no_action_time = state.no_action_time;

    let (spell_ticks, patrolling, patrol_leader, patrol_target, johnny_flag, vex_bound) = (
        state.spell_casting_tick_count,
        state.patrolling,
        state.patrol_leader,
        state.patrol_target,
        state.johnny,
        state.vex_bound_origin,
    );
    let squid_vector = state.squid_movement_vector;
    let (pufferfish_inflate, pufferfish_deflate) = (
        state.pufferfish_inflate_counter,
        state.pufferfish_deflate_timer,
    );
    match &mut mob.variant {
        MobVariant::Evoker {
            spell_casting_tick_count,
            raider,
            ..
        }
        | MobVariant::Illusioner {
            spell_casting_tick_count,
            raider,
            ..
        } => {
            *spell_casting_tick_count = spell_ticks;
            raider.patrolling = patrolling;
            raider.patrol_leader = patrol_leader;
            raider.patrol_target = patrol_target;
        }
        MobVariant::Vindicator { johnny, raider } => {
            *johnny = johnny_flag;
            raider.patrolling = patrolling;
            raider.patrol_leader = patrol_leader;
            raider.patrol_target = patrol_target;
        }
        MobVariant::Pillager { raider, .. } => {
            raider.patrolling = patrolling;
            raider.patrol_leader = patrol_leader;
            raider.patrol_target = patrol_target;
        }
        MobVariant::Vex { bound_origin, .. } => {
            *bound_origin = vex_bound;
        }
        MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => {
            motion.movement_vector = squid_vector;
        }
        MobVariant::Pufferfish {
            inflate_counter,
            deflate_timer,
            ..
        } => {
            *inflate_counter = pufferfish_inflate;
            *deflate_timer = pufferfish_deflate;
        }
        _ => {}
    }

    let no_gravity_now = state.no_gravity;
    std::mem::swap(&mut ws.path_mob, &mut mob.ai.state);
    e.no_gravity = no_gravity_now;

    let is_vindicator = matches!(mob.variant, MobVariant::Vindicator { .. });
    let mut bat_meta_resting: Option<bool> = None;
    let mut bat_takeoff_pos: Option<BlockPos> = None;
    match mob.variant {
        MobVariant::ZombifiedPiglin { .. } => zombie::custom_server_ai_step(
            mob,
            &mut ws.tmp_actions,
            snap.game_time,
            &mut ai_rng,
        ),
        MobVariant::Cow { .. }
        | MobVariant::Mooshroom { .. }
        | MobVariant::Pig { .. }
        | MobVariant::Sheep { .. }
        | MobVariant::Chicken { .. }
        | MobVariant::Rabbit { .. } => farm::custom_server_ai_step(
            mob,
            &mut ws.tmp_actions,
            snap.game_time,
            &mut ai_rng,
            difficulty_effective,
        ),
        MobVariant::Wolf { .. }
        | MobVariant::Cat { .. }
        | MobVariant::Ocelot { .. }
        | MobVariant::Fox { .. }
        | MobVariant::Parrot { .. } => pets::custom_server_ai_step(mob, &mut ws.tmp_actions, &mut ai_rng),
        MobVariant::Bat { .. } => {
            let (_, h) = mob.dims();
            let feet_now = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);
            let player_near_4 = shared
                .player_grid
                .nearest_dist_sqr(feet_now.x, feet_now.y, feet_now.z)
                .is_some_and(|d2| d2 <= 16.0);
            let outcome = misc::bat_custom_server_ai_step(
                mob,
                feet_now,
                &mut e.vel,
                &mut e.y_rot,
                e.on_ground,
                |p| cached.block_state(p),
                cached.world().range.min_y,
                cached.world().range.max_y(),
                player_near_4,
                &mut ai_rng,
            );
            bat_meta_resting = outcome.meta_resting;
            if outcome.takeoff_event {
                bat_takeoff_pos = Some(BlockPos::new(
                    feet_now.x.floor() as i32,
                    feet_now.y.floor() as i32,
                    feet_now.z.floor() as i32,
                ));
            }
        }
        MobVariant::Axolotl { .. }
        | MobVariant::Armadillo { .. }
        | MobVariant::Turtle { .. }
        | MobVariant::PolarBear { .. }
        | MobVariant::Panda { .. } => misc::custom_server_ai_step(mob, &mut ws.tmp_actions, &mut ai_rng),
        MobVariant::Squid { .. }
        | MobVariant::GlowSquid { .. }
        | MobVariant::Dolphin { .. }
        | MobVariant::Cod { .. }
        | MobVariant::Salmon { .. }
        | MobVariant::TropicalFish { .. }
        | MobVariant::Pufferfish { .. } => {
            water::custom_server_ai_step(mob, &mut ws.tmp_actions, &mut ai_rng)
        }
        MobVariant::Blaze { .. } => nether::custom_server_ai_step(mob, &mut e.vel, &mut ai_rng),
        MobVariant::Piglin { .. } | MobVariant::PiglinBrute { .. } => piglin::custom_server_ai_step(
            mob,
            &mut ws.tmp_actions,
            snap.piglins_zombify,
            snap.game_time,
            &mut ai_rng,
        ),
        MobVariant::Hoglin { .. } | MobVariant::Zoglin { .. } => hoglin::custom_server_ai_step(
            mob,
            &mut ws.tmp_actions,
            snap.piglins_zombify,
            snap.game_time,
            &mut ai_rng,
        ),
        MobVariant::Evoker { .. } | MobVariant::Illusioner { .. } => illager::custom_server_ai_step(mob),
        MobVariant::IronGolem { .. } => golem::custom_server_ai_step(mob),
        MobVariant::SulfurCube { .. } => sulfur_cube::custom_server_ai_step(mob),
        _ => {}
    }

    let has_spear = mob.ai.state.is_using_item;
    if let Some(resting) = bat_meta_resting {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Byte(i8::from(resting)),
        ));
    }
    if let Some(bp) = bat_takeoff_pos {
        if !e.silent {
            out.effects.push_level_event(snap.level_id, 1025, bp, 0, None);
        }
    }
    let action_start = out.actions.len() as u32;
    let action_len = ws.tmp_actions.len() as u32;
    if action_len > 0 {
        out.actions.append(&mut ws.tmp_actions);
    }
    (action_start, action_len, has_spear, is_vindicator)
}

fn run_inactive_selector_parallel(
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    ws: &mut MobWorkerScratch,
    out: &mut BatchOutput,
    run_goals: bool,
    run_targets: bool,
) -> (u32, u32) {
    let snap = shared.snapshots;
    let eid = e.eid;
    let live = LiveEntitySync {
        eid,
        tick_count: e.tick_count(),
        on_ground: e.on_ground,
        y_rot: e.y_rot,
        x_rot: e.x_rot,
        remaining_fire_ticks: e.remaining_fire_ticks,
        vel: e.vel,
        no_gravity: e.no_gravity,
        is_passenger: e.vehicle.is_some(),
    };
    let raid_snap = if snap.raid_snapshots.is_empty() {
        Default::default()
    } else {
        snap.raid_snapshots.get(&eid).copied().unwrap_or_default()
    };
    let villager_home_section = if snap.villager_home_sections.is_empty() {
        None
    } else {
        snap.villager_home_sections.get(&eid).copied()
    };
    let home_pois: &[BlockPos] = villager_home_section
        .or(raid_snap.home_section)
        .and_then(|key| shared.home_pois.get(&key))
        .map(|(list, _)| list.as_slice())
        .unwrap_or(&[]);

    let mut ai_rng = MobRng(&mut e.random);
    let EntData::Mob(mob) = &mut e.data else {
        return (0, 0);
    };
    let (w, h) = mob.dims();
    let feet = Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z);

    // Swap `Box<PathMob>` pointers (8 B) instead of copying ~1.5 KiB by value!
    std::mem::swap(&mut ws.path_mob, &mut mob.ai.state);
    let state = &mut *ws.path_mob;
    sync_mob_body_cached(state, cached, &live, mob, feet, w, h, snap, 0.0, raid_snap);
    bee::fill_species(state, mob, snap.game_time);
    pets::fill_tamable(state, mob, live.is_passenger);
    cat::fill_species(state, mob);
    misc::fill_panda(state, mob);
    state.dolphin_got_fish = matches!(&mob.variant, MobVariant::Dolphin { got_fish: true, .. });
    state.persistent_anger_target = neutral::persistent_target(mob);
    state.persistent_anger_all =
        neutral::anger_at_all_players(mob, snap.game_time, snap.universal_anger);
    state.is_leashed = mob.leash.as_ref().is_some_and(|l| l.holder.is_some());
    state.leashed_to_knot = matches!(
        mob.leash.as_ref().and_then(|l| l.holder.as_ref()),
        Some(beichen_player::entity::leash::LeashHolder::Knot(_))
    );
    state.passenger_ids.clear();
    state.passenger_ids.extend_from_slice(&e.passengers);
    state.stays_still = happy_ghast::is_on_still_timeout(mob);
    state.has_body_armour = !mob.living.equipment[SLOT_BODY].is_empty();
    state.player_created =
        matches!(mob.variant, MobVariant::IronGolem { player_created: true, .. });

    let scheduled = if matches!(mob.variant, MobVariant::Villager { .. }) {
        if mob.age < 0 {
            snap.baby_villager_schedule
        } else {
            snap.adult_villager_schedule
        }
    } else {
        None
    };
    let (trading_player, display_offers) = villagers::trade_view(mob, eid, shared.players);
    let view = ParallelMobWorld {
        level_id: snap.level_id,
        cached,
        players: shared.players,
        player_uuid_index: shared.player_uuid_index,
        mobs: shared.mob_snapshot,
        vehicles: shared.vehicles,
        llama_caravan: shared.llama_caravan,
        ally: shared.ally,
        mob_eid: eid,
        mob_type: mob.type_id(),
        query: shared.query,
        difficulty: snap.difficulty,
        scoreboard: shared.scoreboard,
        pvp: snap.pvp,
        game_time: snap.game_time,
        mob_griefing: snap.mob_griefing,
        universal_anger: snap.universal_anger,
        sky_darken: snap.sky_darken,
        rng: mc_ai::SimpleRng::new(snap.tick_count ^ ((eid as u64) << 32)),
        raids: shared.raids,
        home_pois,
        village_sections: &snap.empty_sections,
        occupied_pois: &snap.empty_pois,
        villager_reputation: &snap.empty_reputation,
        golem_wanters: &snap.empty_wanters,
        door_walkers: &snap.empty_walkers,
        scheduled_activity: scheduled,
        trading_player,
        display_offers,
        dimension: shared.dimension,
        raining: snap.rain,
        knobs: shared.knobs,
        server_lagging: shared.server_lagging,
    };

    ws.tmp_actions.clear();
    {
        let mut ctx = GoalCtx {
            mob: state,
            world: &view,
            nav: &mut mob.ai.navigation,
            controls: &mut mob.ai.controls,
            actions: &mut ws.tmp_actions,
            random: &mut ai_rng,
            sensing: None,
        };
        if run_goals {
            mob.ai.goals.tick(&mut ctx);
        }
        if run_targets {
            mob.ai.targets.tick(&mut ctx);
        }
    }
    if let Some(brain) = &mob.ai.brain {
        state.target = brain
            .get_entity(MemoryModuleType::AttackTarget)
            .and_then(|id| view.entity_ref(id));
    }
    e.y_rot = state.y_rot;
    e.x_rot = state.x_rot;
    if state.delta_movement != Vec3::ZERO {
        e.vel = state.delta_movement;
        state.delta_movement = Vec3::ZERO;
    }
    mob.no_action_time = state.no_action_time;
    std::mem::swap(&mut ws.path_mob, &mut mob.ai.state);

    let action_start = out.actions.len() as u32;
    let action_len = ws.tmp_actions.len() as u32;
    if action_len > 0 {
        out.actions.append(&mut ws.tmp_actions);
    }
    (action_start, action_len)
}

/// Fused single-barrier parallel `travel` + `post_travel` over `CachedWorld4x4`.
/// Emits all world/sound/landing/post-travel side-effects into `out.effects`.
fn travel_and_post_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    snap: &LevelParallelSnapshots,
    player_grid: &PlayerGrid,
    out: &mut BatchOutput,
) {
    let level_id = snap.level_id;
    let eid = e.eid;
    let old_pos = e.pos;
    let old_chunk = ChunkPos::new(old_pos.x.floor() as i32 >> 4, old_pos.z.floor() as i32 >> 4);

    // Parallel custom-travel fast paths (`EE4`): Squid/GlowSquid, Phantom, Ghast/Wither, Vex,
    // and Slime/MagmaCube/SulfurCube move control before standard cube travel.
    enum ParallelCustomTravel {
        None,
        Cube,
        Squid,
        Phantom,
        FlyingGhast,
        Vex,
    }
    let custom = match &e.data {
        EntData::Mob(mob) => match mob.variant {
            MobVariant::Slime { .. }
            | MobVariant::MagmaCube { .. }
            | MobVariant::SulfurCube { .. } => ParallelCustomTravel::Cube,
            MobVariant::Squid { .. } | MobVariant::GlowSquid { .. } => ParallelCustomTravel::Squid,
            MobVariant::Phantom { .. } => ParallelCustomTravel::Phantom,
            MobVariant::Ghast { .. } | MobVariant::Wither { .. } => {
                ParallelCustomTravel::FlyingGhast
            }
            MobVariant::Vex { .. } => ParallelCustomTravel::Vex,
            _ => ParallelCustomTravel::None,
        },
        _ => return,
    };
    match custom {
        ParallelCustomTravel::None => {}
        ParallelCustomTravel::Cube => {
            if let Some((name, pos, volume, pitch, source)) = cubemob::move_control_step_entity(e) {
                out.effects
                    .push_sound(level_id, pos, name, source, volume, pitch, None);
            }
        }
        ParallelCustomTravel::Squid => {
            let (half, step_height) = match &e.data {
                EntData::Mob(mob) => {
                    let (w, h) = mob.dims();
                    (
                        Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
                        mob.attr_idx.step_height(&mob.living.attributes) as f32,
                    )
                }
                _ => return,
            };
            let mut kin = Kinematics {
                pos: e.pos,
                vel: e.vel,
                step_height,
                on_ground: e.on_ground,
                half,
                in_ground: false,
                tick_count: e.tick_count(),
                gravity_override: None,
                acceleration_power: 0.0,
                water_inertia_override: None,
                no_physics: false,
                kind: StepKind::Living,
            };
            let r = mc_physics::step_self_move(&mut kin, cached);
            e.pos = kin.pos;
            e.vel = kin.vel;
            e.on_ground = r.on_ground;
            if let EntData::Mob(mob) = &mut e.data {
                mob.horizontal_collision = r.flags.horizontal;
            }
            out.effects
                .push_post_hook(PostEntityHook::MobPostTravel { eid });
            if e.pos != old_pos {
                out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
            }
            let new_chunk =
                ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
            if new_chunk != old_chunk {
                out.effects
                    .push_tracker_dirty(level_id, eid, true, false, false);
            }
            return;
        }
        ParallelCustomTravel::Phantom => {
            let (pos, on_ground, tick_count) = (e.pos, e.on_ground, e.tick_count());
            let (mut kin, drag) = match &mut e.data {
                EntData::Mob(mob) => {
                    let mob_pos = mob.ai.state.pos;
                    let collision = mob.ai.state.horizontal_collision;
                    phantom::move_control_step(&mut mob.ai.state, mob_pos, collision);
                    e.y_rot = mob.ai.state.y_rot;
                    e.x_rot = mob.ai.state.x_rot;
                    if mob.ai.state.delta_movement != Vec3::ZERO {
                        e.vel = mob.ai.state.delta_movement;
                        mob.ai.state.delta_movement = Vec3::ZERO;
                    }
                    let (w, h) = mob.dims();
                    let kin = Kinematics {
                        pos,
                        vel: e.vel,
                        step_height: mob.attr_idx.step_height(&mob.living.attributes) as f32,
                        on_ground,
                        half: Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
                        in_ground: false,
                        tick_count,
                        gravity_override: Some(0.0),
                        acceleration_power: 0.0,
                        water_inertia_override: None,
                        no_physics: false,
                        kind: StepKind::Living,
                    };
                    let drag = if mob.ai.state.in_water {
                        0.800000011920929
                    } else if mob.ai.state.in_lava {
                        0.5
                    } else {
                        0.9100000262260437
                    };
                    (kin, drag)
                }
                _ => return,
            };
            let r = mc_physics::step_flying(&mut kin, cached, drag);
            e.pos = kin.pos;
            e.vel = kin.vel;
            e.on_ground = r.on_ground;
            if e.pos != old_pos {
                out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
            }
            let new_chunk =
                ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
            if new_chunk != old_chunk {
                out.effects
                    .push_tracker_dirty(level_id, eid, true, false, false);
            }
            return;
        }
        ParallelCustomTravel::FlyingGhast => {
            let (pos, on_ground, tick_count, y_rot) = (e.pos, e.on_ground, e.tick_count(), e.y_rot);
            let (vel, drag, half, step_height) = match &e.data {
                EntData::Mob(mob) => {
                    let (xxa, yya, zza) = (mob.ai.state.xxa, mob.ai.state.yya, mob.ai.state.zza);
                    let input = Vec3::new(xxa as f64, yya as f64, zza as f64);
                    let mut vel = e.vel;
                    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
                    if len_sqr >= 1.0e-7 {
                        let scaled = if len_sqr > 1.0 {
                            let len = len_sqr.sqrt();
                            Vec3::new(input.x / len, input.y / len, input.z / len)
                        } else {
                            input
                        };
                        let (sx, sy, sz) = (scaled.x * 0.02, scaled.y * 0.02, scaled.z * 0.02);
                        let sin = f64::from(mc_rules::mth::sin(f64::from(y_rot * 0.017_453_292_f32)));
                        let cos = f64::from(mc_rules::mth::cos(f64::from(y_rot * 0.017_453_292_f32)));
                        vel.x += sx * cos - sz * sin;
                        vel.y += sy;
                        vel.z += sz * cos + sx * sin;
                    }
                    let drag = if mob.ai.state.in_water {
                        0.800000011920929
                    } else if mob.ai.state.in_lava {
                        0.5
                    } else {
                        0.9100000262260437
                    };
                    let (w, h) = mob.dims();
                    (
                        vel,
                        drag,
                        Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
                        mob.attr_idx.step_height(&mob.living.attributes) as f32,
                    )
                }
                _ => return,
            };
            let mut kin = Kinematics {
                pos,
                vel,
                step_height,
                on_ground,
                half,
                in_ground: false,
                tick_count,
                gravity_override: Some(0.0),
                acceleration_power: 0.0,
                water_inertia_override: None,
                no_physics: false,
                kind: StepKind::Living,
            };
            let r = mc_physics::step_flying(&mut kin, cached, drag);
            e.pos = kin.pos;
            e.vel = kin.vel;
            e.on_ground = r.on_ground;
            if e.pos != old_pos {
                out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
            }
            let new_chunk =
                ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
            if new_chunk != old_chunk {
                out.effects
                    .push_tracker_dirty(level_id, eid, true, false, false);
            }
            return;
        }
        ParallelCustomTravel::Vex => {
            illager::travel_vex_entity(e);
            out.effects
                .push_post_hook(PostEntityHook::MobPostTravel { eid });
            if e.pos != old_pos {
                out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
            }
            let new_chunk =
                ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
            if new_chunk != old_chunk {
                out.effects
                    .push_tracker_dirty(level_id, eid, true, false, false);
            }
            return;
        }
    }

    let (gravity, step_height, half, omnidirectional, is_allay) = match &mut e.data {
        EntData::Mob(mob) => {
            let (w, h) = mob.dims();
            (
                if mob.ai.state.no_gravity || (matches!(mob.variant, MobVariant::Bat { .. }) && !mob.no_ai) {
                    0.0
                } else {
                    mob.attr_idx.gravity(&mob.living.attributes)
                },
                mob.attr_idx.step_height(&mob.living.attributes) as f32,
                Vec3::new(w as f64 / 2.0, h as f64 / 2.0, w as f64 / 2.0),
                matches!(
                    mob.variant,
                    MobVariant::Bee { .. } | MobVariant::Parrot { .. } | MobVariant::SulfurCube { .. }
                ),
                matches!(mob.variant, MobVariant::Allay { .. }),
            )
        }
        _ => return,
    };

    // Jump block
    let (jumping, xxa, yya, zza, speed, in_water, in_lava, fluid_height, threshold, no_jump_delay) = {
        let EntData::Mob(mob) = &e.data else { return };
        let s = &mob.ai.state;
        (
            s.jumping,
            s.xxa,
            s.yya,
            s.zza,
            s.speed,
            s.in_water,
            s.in_lava,
            s.fluid_height,
            s.fluid_jump_threshold,
            mob.no_jump_delay,
        )
    };
    if no_jump_delay > 0
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.no_jump_delay -= 1;
    }
    if jumping {
        let in_water_and_has_fluid_height = in_water && fluid_height > 0.0;
        let (jump_power, cube_kind, cube_size) = {
            let EntData::Mob(mob) = &e.data else { return };
            let mut p = mob.attr_idx.jump_strength(&mob.living.attributes) as f32;
            if !mob.living.effects.is_empty()
                && let Some(inst) = mob.living.effects.get(&jump_boost_effect_id())
            {
                p += 0.1 * (inst.amplifier as f32 + 1.0);
            }
            let cube_kind = match mob.variant {
                MobVariant::Slime { .. } => Some(cubemob::CubeKind::Slime),
                MobVariant::MagmaCube { .. } => Some(cubemob::CubeKind::MagmaCube),
                MobVariant::SulfurCube { .. } => Some(cubemob::CubeKind::SulfurCube),
                _ => None,
            };
            let cube_size = mob.ai.state.slime_size;
            if let Some(kind) = cube_kind {
                p += kind.jump_power_bonus(cube_size);
            }
            (p, cube_kind, cube_size)
        };
        let mut jumped = false;
        let mut liquid_push = 0.0f64;
        let mut lava_vy = None;
        if !in_water_and_has_fluid_height || (e.on_ground && !(fluid_height > threshold)) {
            let lava_height = if in_lava && !in_water && e.on_ground {
                let feet_now = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
                lava_fluid_height(cached, feet_now, (half.x * 2.0) as f32)
            } else {
                0.0
            };
            if !in_lava || (e.on_ground && !(lava_height > threshold)) {
                if (e.on_ground || (in_water_and_has_fluid_height && fluid_height <= threshold))
                    && no_jump_delay == 0
                {
                    if cube_kind.is_some() {
                        e.vel.y = f64::from(jump_power);
                    } else if jump_power > 1.0e-5 {
                        e.vel.y = e.vel.y.max(f64::from(jump_power));
                    }
                    jumped = true;
                }
            } else {
                match cube_kind.and_then(|kind| kind.lava_jump_vy(cube_size)) {
                    Some(vy) => lava_vy = Some(vy),
                    None => liquid_push = 0.03999999910593033,
                }
            }
        } else {
            liquid_push = 0.03999999910593033;
        }
        if jumped
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.no_jump_delay = 10;
        }
        match lava_vy {
            Some(vy) => e.vel.y = vy,
            None => e.vel.y += liquid_push,
        }
    } else if let EntData::Mob(mob) = &mut e.data {
        mob.no_jump_delay = 0;
    }

    let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
    let block_friction = if e.on_ground {
        mc_physics::compute_modified_friction(
            cached
                .block_state(mc_physics::fluid::on_pos(feet, 0.500_001))
                .physics()
                .friction,
            1.0,
        )
    } else {
        1.0
    };
    let lava_standable = matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Strider { .. }));
    let fluid_travel = in_water || (in_lava && !lava_standable);
    let water_travel = fluid_travel && in_water;
    let lava_travel = fluid_travel && !in_water;
    let is_falling_w = e.vel.y <= 0.0;
    let old_y = e.pos.y;
    let (ww, slow_w) = if water_travel {
        match &e.data {
            EntData::Mob(m) => (
                m.attr_idx.water_movement_efficiency(&m.living.attributes) as f32,
                if !m.living.effects.is_empty()
                    && m.living.effects.contains_key(&dolphins_grace_effect_id())
                {
                    0.96f32
                } else {
                    0.8f32
                },
            ),
            _ => (0.0f32, 0.8f32),
        }
    } else {
        (0.0f32, 0.8f32)
    };
    let speed_in = if fluid_travel {
        0.0
    } else if is_allay && !e.on_ground {
        speed as f64
    } else {
        mc_physics::friction_influenced_speed(e.on_ground, block_friction, speed, false) as f64
    };
    let input = Vec3::new(xxa as f64, yya as f64, zza as f64);
    let len_sqr = input.x * input.x + input.y * input.y + input.z * input.z;
    if len_sqr >= 1.0e-7 {
        let scaled = if len_sqr > 1.0 {
            let len = len_sqr.sqrt();
            Vec3::new(input.x / len, input.y / len, input.z / len)
        } else {
            input
        };
        let (sx, sy, sz) = (scaled.x * speed_in, scaled.y * speed_in, scaled.z * speed_in);
        let rad = e.y_rot * 0.017_453_292_f32;
        let sin = f64::from(mc_rules::mth::sin(f64::from(rad)));
        let cos = f64::from(mc_rules::mth::cos(f64::from(rad)));
        e.vel.x += sx * cos - sz * sin;
        e.vel.y += sy;
        e.vel.z += sz * cos + sx * sin;
    }

    let on_climbable = match &e.data {
        EntData::Mob(m) => m.ai.state.on_climbable,
        _ => false,
    };
    if on_climbable && !fluid_travel {
        e.vel.x = e.vel.x.clamp(-0.15000000596046448, 0.15000000596046448);
        e.vel.z = e.vel.z.clamp(-0.15000000596046448, 0.15000000596046448);
        e.vel.y = e.vel.y.max(-0.15000000596046448);
        e.fall_distance = 0.0;
    }

    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height,
        on_ground: e.on_ground,
        half,
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: Some(gravity),
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Living,
    };
    let (friction_modifier, air_drag_modifier) = match &e.data {
        EntData::Mob(m) => (
            m.attr_idx.friction_modifier(&m.living.attributes) as f32,
            m.attr_idx.air_drag_modifier(&m.living.attributes) as f32,
        ),
        _ => (1.0, 1.0),
    };
    let mut bounced_flag = false;
    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        kin.vel = Vec3::new(kin.vel.x * m.x, kin.vel.y * m.y, kin.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }
    let pre_vel = kin.vel;
    let r = if water_travel {
        mc_physics::step_travel_in_water(
            &mut kin,
            cached,
            input,
            speed,
            e.y_rot,
            ww,
            e.on_ground,
            slow_w,
            on_climbable,
            gravity,
            is_falling_w,
            old_y,
        )
    } else if lava_travel {
        let shallow = lava_fluid_height(cached, feet, (half.x * 2.0) as f32) <= threshold;
        mc_physics::step_travel_in_lava(
            &mut kin,
            cached,
            input,
            e.y_rot,
            shallow,
            gravity,
            is_falling_w,
            old_y,
        )
    } else {
        mc_physics::step_living_full(
            &mut kin,
            cached,
            lava_standable,
            friction_modifier,
            air_drag_modifier,
            omnidirectional,
        )
    };

    // Bounce restitution
    {
        let coll = mc_physics::MoveCollisions::from_move(pre_vel, r.applied);
        if !fluid_travel && coll.should_restitute(pre_vel) {
            let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
            let effect_pos = mc_physics::fluid::on_pos(feet, 0.2);
            let effect_state = cached.block_state(effect_pos);
            let air_drag = mc_physics::compute_modified_friction(0.91, air_drag_modifier);
            let block_friction = if e.on_ground {
                mc_physics::compute_modified_friction(
                    cached
                        .block_state(mc_physics::fluid::on_pos(feet, 0.500_001))
                        .physics()
                        .friction,
                    friction_modifier,
                )
            } else {
                1.0
            };
            let friction = block_friction * air_drag;
            let vertical_friction = if omnidirectional {
                air_drag
            } else {
                mc_physics::compute_modified_friction(0.98, air_drag_modifier)
            };
            let inp = mc_physics::BounceInput {
                suppressing_bounce: false,
                entity_bounciness: match &e.data {
                    EntData::Mob(m) => m.living.attributes.value_now("minecraft:bounciness"),
                    _ => 0.0,
                },
                gravity,
                air_drag: vertical_friction as f64,
                effect_block_restitution: effect_state.physics().bounce_restitution as f64,
                is_living: true,
                effect_block_suppresses: effect_state.is_in_tag("minecraft:suppresses_bounce"),
            };
            let (after, bounced) =
                mc_physics::restitute_movement_after_collisions(&inp, pre_vel, pre_vel, coll);
            kin.vel = mc_physics::travel_tail_delta(after, gravity, friction, vertical_friction);
            if bounced {
                bounced_flag = true;
            }
        }
    }

    // Water fall-damage-resetting sweep
    let applied = r.applied;
    let applied_len_sq = applied.x * applied.x + applied.y * applied.y + applied.z * applied.z;
    if e.fall_distance != 0.0 && applied_len_sq >= 1.0 {
        let feet = Vec3::new(e.pos.x, e.pos.y - half.y, e.pos.z);
        let len = applied_len_sq.sqrt();
        let check = len.min(8.0);
        let to = Vec3::new(
            feet.x + applied.x / len * check,
            feet.y + applied.y / len * check,
            feet.z + applied.z / len * check,
        );
        if mc_physics::clip_blocks(
            feet,
            to,
            cached,
            mc_physics::ShapeMode::FallDamageResetting,
            mc_physics::FluidMode::Water,
        )
        .is_some()
        {
            e.fall_distance = 0.0;
        }
    }

    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    if (r.flags.horizontal || jumping) && on_climbable {
        e.vel.y = (0.2 - gravity) * 0.98;
    }
    if let EntData::Mob(mob) = &mut e.data {
        mob.horizontal_collision = r.flags.horizontal;
    }
    e.fall_distance = mc_rules::fall::accumulate_fall_distance(e.fall_distance, r.applied.y, in_water);
    let mut landing: Option<(f64, BlockState, BlockPos)> = None;
    if r.on_ground {
        let fell = e.fall_distance;
        e.fall_distance = 0.0;
        if fell > 0.0 {
            let feet_y = e.pos.y - half.y;
            let below = BlockPos::new(
                e.pos.x.floor() as i32,
                (feet_y - 0.20000000298023224).floor() as i32,
                e.pos.z.floor() as i32,
            );
            landing = Some((fell, cached.block_state(below), below));
        }
    }
    let fall = e.fall_distance;
    if let EntData::Mob(mob) = &mut e.data {
        mob.living.fall_distance = fall;
    }

    let emit_feet = e.feet_pos();
    let emit_effect_pos = mc_physics::fluid::on_pos(emit_feet, 0.2);
    let emit_effect = if r.applied.x == 0.0 && r.applied.y == 0.0 && r.applied.z == 0.0 && !in_water {
        BlockState::AIR
    } else {
        cached.block_state(emit_effect_pos)
    };
    let (emit_sounds, emit_flapping) = match &e.data {
        EntData::Mob(m) => (
            !matches!(
                m.variant,
                MobVariant::Squid { .. }
                    | MobVariant::GlowSquid { .. }
                    | MobVariant::Bat { .. }
                    | MobVariant::Breeze { .. }
                    | MobVariant::Endermite { .. }
                    | MobVariant::Silverfish
                    | MobVariant::Guardian { .. }
                    | MobVariant::ElderGuardian { .. }
            ),
            !r.on_ground
                && matches!(
                    m.variant,
                    MobVariant::Bat { .. }
                        | MobVariant::Allay { .. }
                        | MobVariant::Bee { .. }
                        | MobVariant::Parrot { .. }
                        | MobVariant::Phantom { .. }
                        | MobVariant::Vex { .. }
                ),
        ),
        _ => (false, false),
    };

    if bounced_flag {
        out.effects
            .push_tracker_dirty(level_id, eid, false, true, false);
        out.effects
            .push_game_event(level_id, GameEvent::BOUNCE, emit_feet, Some(eid), None);
    }

    let deferred = game_event::step_movement_deferred(
        &mut e.step,
        r.applied,
        emit_effect,
        StepFlags {
            emits_sounds: emit_sounds,
            on_ground: r.on_ground,
            crouching: false,
            swimming: false,
            in_water,
            flapping: emit_flapping,
        },
    );
    if deferred.splash {
        out.effects
            .push_game_event(level_id, GameEvent::SPLASH, emit_feet, Some(eid), None);
    }
    if deferred.flap {
        out.effects
            .push_game_event(level_id, GameEvent::FLAP, emit_feet, Some(eid), None);
    }
    if deferred.step {
        out.effects.push_game_event(
            level_id,
            GameEvent::STEP,
            emit_feet,
            Some(eid),
            Some(emit_effect),
        );
    }
    if deferred.swim {
        out.effects
            .push_game_event(level_id, GameEvent::SWIM, emit_feet, Some(eid), None);
    }
    if deferred.sounds.walk || deferred.sounds.swim || deferred.sounds.splash {
        out.effects.push_post_hook(PostEntityHook::MobStepSounds {
            eid,
            effect_pos: emit_effect_pos,
            effect: emit_effect,
            walk: deferred.sounds.walk,
            swim: deferred.sounds.swim,
            splash: deferred.sounds.splash,
        });
    }
    if let Some((fell, land_on, below)) = landing {
        out.effects.push_post_hook(PostEntityHook::MobLanding {
            level: level_id,
            eid,
            fall_distance: fell,
            land_on,
            below,
        });
    }

    // Parallel-safe `post_travel`
    let mut need_server_post = false;
    let mut spider_meta_climbing: Option<bool> = None;
    let new_pos = e.pos;
    let tc = e.tick_count();
    if let EntData::Mob(mob) = &mut e.data {
        if is_water_sensitive_variant(&mob.variant) {
            let (w, h) = mob.dims();
            let f = Vec3::new(new_pos.x, new_pos.y - h as f64 / 2.0, new_pos.z);
            let hw = w as f64 * 0.5;
            let fx0 = (f.x - hw).floor() as i32;
            let fx1 = (f.x + hw - 1.0e-7).floor() as i32;
            let fz0 = (f.z - hw).floor() as i32;
            let fz1 = (f.z + hw - 1.0e-7).floor() as i32;
            let fy0 = f.y.floor() as i32;
            let in_w = if section_range_has_no_fluid(cached, fx0, fx1, fy0, fy0 + 1, fz0, fz1) {
                false
            } else {
                sample_mob_fluids(cached, f, w).0
            };
            let wet = in_w
                || (snap.rain
                    && cached_can_see_sky(
                        cached,
                        BlockPos::new(f.x.floor() as i32, f.y.floor() as i32, f.z.floor() as i32),
                    ));
            if wet {
                out.effects
                    .push_damage(level_id, eid, "minecraft:drown", None, 1.0, None);
            }
        }
        match &mut mob.variant {
            MobVariant::Spider { climbing: c } | MobVariant::CaveSpider { climbing: c } => {
                let climbing = mob.horizontal_collision;
                if *c != climbing {
                    *c = climbing;
                    spider_meta_climbing = Some(climbing);
                }
            }
            // The serial hook advances both independent trackers. Include the
            // first dry tick so it can clear partial freezing progress, too.
            MobVariant::Zombie { .. } | MobVariant::Husk { .. }
                if e.is_in_powder_snow || mob.frostbite_converting || mob.frostbite_affliction_time > 0 =>
            {
                need_server_post = true;
            }
            MobVariant::Zombie { .. } | MobVariant::Husk { .. } | MobVariant::Frostbite { .. } => {
                let (w, h) = mob.dims();
                let f = Vec3::new(new_pos.x, new_pos.y - h as f64 / 2.0, new_pos.z);
                let eye = Vec3::new(f.x, f.y + mob.eye_height() as f64, f.z);
                let ex = eye.x.floor() as i32;
                let ez = eye.z.floor() as i32;
                let ey0 = (eye.y.ceil() as i32 - 1).min(eye.y.floor() as i32);
                let ey1 = eye.y.floor() as i32;
                let eye_in_water = if section_range_has_no_fluid(cached, ex, ex, ey0, ey1, ez, ez) {
                    false
                } else {
                    let aabb = Aabb::new(
                        f.x - w as f64 / 2.0,
                        f.y,
                        f.z - w as f64 / 2.0,
                        f.x + w as f64 / 2.0,
                        f.y + h as f64,
                        f.z + w as f64 / 2.0,
                    );
                    mc_physics::eye_in_fluid(
                        aabb,
                        eye,
                        cached,
                        Some(mc_physics::FluidKind::Water),
                    )
                };
                if eye_in_water || mob.converting {
                    need_server_post = true;
                } else {
                    mob.frostbite_affliction_time = -1;
                    mob.affliction_time = -1;
                    mob.converting = false;
                    mob.conversion_time = -1;
                    if let MobVariant::Zombie { conversion, .. } = &mut mob.variant {
                        *conversion = -1;
                    }
                }
            }
            MobVariant::Squid { motion, .. } | MobVariant::GlowSquid { motion, .. } => {
                // Fast parallel Squid/GlowSquid post_travel on the ~97% of ticks where
                // `tentacle_speed >= 0` and `tentacle_movement` does not wrap past 2*PI
                // (so no entity event 19 broadcast is needed).
                if motion.tentacle_speed >= 0.0
                    && f64::from(motion.tentacle_movement + motion.tentacle_speed) <= 6.283185307179586
                {
                    let in_water_sq = mob.ai.state.in_water;
                    let levitation = if mob.living.effects.is_empty() {
                        None
                    } else {
                        mob.living
                            .effects
                            .get(&beichen_combat::health::effect_id("minecraft:levitation"))
                            .map(|inst| inst.amplifier)
                    };
                    motion.x_body_rot_o = motion.x_body_rot;
                    motion.z_body_rot_o = motion.z_body_rot;
                    motion.y_body_rot_o = e.y_rot;
                    motion.old_tentacle_movement = motion.tentacle_movement;
                    motion.old_tentacle_angle = motion.tentacle_angle;
                    motion.tentacle_movement += motion.tentacle_speed;
                    if in_water_sq {
                        if motion.tentacle_movement < 3.1415927_f32 {
                            let scale = motion.tentacle_movement / 3.1415927_f32;
                            motion.tentacle_angle =
                                mc_worldgen::mth::sin(f64::from(scale * scale * 3.1415927_f32))
                                    * 3.1415927_f32
                                    * 0.25_f32;
                            if scale > 0.75_f32 {
                                e.vel = motion.movement_vector;
                                motion.rotate_speed = 1.0_f32;
                            } else {
                                motion.rotate_speed *= 0.8_f32;
                            }
                        } else {
                            motion.tentacle_angle = 0.0_f32;
                            e.vel = Vec3::new(e.vel.x * 0.9, e.vel.y * 0.9, e.vel.z * 0.9);
                            motion.rotate_speed *= 0.99_f32;
                        }
                        let horizontal = (e.vel.x * e.vel.x + e.vel.z * e.vel.z).sqrt();
                        let yaw_target =
                            -(mc_ai::mth::atan2(e.vel.x, e.vel.z) as f32) * 57.295776_f32;
                        e.y_rot = e.y_rot + (yaw_target - e.y_rot) * 0.1_f32;
                        motion.z_body_rot += 3.1415927_f32 * motion.rotate_speed * 1.5_f32;
                        let pitch_target =
                            -(mc_ai::mth::atan2(horizontal, e.vel.y) as f32) * 57.295776_f32;
                        motion.x_body_rot += (pitch_target - motion.x_body_rot) * 0.1_f32;
                    } else {
                        motion.tentacle_angle =
                            mc_worldgen::mth::sin(f64::from(motion.tentacle_movement)).abs()
                                * 3.1415927_f32
                                * 0.25_f32;
                        let yd = match levitation {
                            Some(amplifier) => 0.05 * f64::from(amplifier + 1),
                            None => {
                                let gravity = if e.no_gravity { 0.0 } else { 0.08 };
                                e.vel.y - gravity
                            }
                        };
                        e.vel = Vec3::new(0.0, yd * f64::from(0.98_f32), 0.0);
                        motion.x_body_rot += (-90.0_f32 - motion.x_body_rot) * 0.02_f32;
                    }
                    crate::mobs::water::tick_glow(e);
                } else {
                    need_server_post = true;
                }
            }
            MobVariant::Enderman { .. } => {
                // Only run serial `enderman::post_tick` when one of its 3 branches can fire:
                // (1) pending neutral anger UUID (`resolve_angry_at`),
                // (2) bright-day teleport (`is_bright_outside` && target_change >= 600), or
                // (3) even-tick stare/teleport goal with an existing target or a player within 64 blocks.
                let look_ticks = !(tc.wrapping_add(eid) % 2 != 0 && tc > 1)
                    && mob.ai.state.target_acquired_tick != tc;
                let has_angry_or_target =
                    neutral::persistent_target(mob).is_some() || mob.ai.state.target.is_some();
                let bright_day =
                    mob.ai.state.is_bright_outside && tc - mob.ai.state.target_change_tick >= 600;
                if has_angry_or_target || bright_day {
                    need_server_post = true;
                } else if look_ticks {
                    let near_player = player_grid
                        .nearest_dist_sqr(new_pos.x, new_pos.y, new_pos.z)
                        .is_some_and(|d2| d2 <= 65.0 * 65.0);
                    if near_player {
                        need_server_post = true;
                    }
                }
            }
            v if needs_server_post_travel_variant(v) => {
                need_server_post = true;
            }
            _ => {}
        }
    }
    if let Some(climbing) = spider_meta_climbing {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Byte(if climbing { 1 } else { 0 }),
        ));
    }
    if need_server_post {
        out.effects
            .push_post_hook(PostEntityHook::MobPostTravel { eid });
    }

    if new_pos != old_pos {
        out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, new_pos)));
    }
    let new_chunk = ChunkPos::new(new_pos.x.floor() as i32 >> 4, new_pos.z.floor() as i32 >> 4);
    if new_chunk != old_chunk {
        out.effects
            .push_tracker_dirty(level_id, eid, true, false, false);
    }
}

// ---------------------------------------------------------------------------
// Parallel Non-Mob Entities (Items, XP Orbs, Arrows, Falling Blocks)
// ---------------------------------------------------------------------------

fn tick_item_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let level_id = snap.level_id;
    let eid = e.eid;
    if e.invulnerable_time > 0 {
        e.invulnerable_time -= 1;
    }
    let old_pos = e.pos;
    let old_chunk = ChunkPos::new(old_pos.x.floor() as i32 >> 4, old_pos.z.floor() as i32 >> 4);

    // 1. Pre-move fluid push
    let aabb = entity_aabb_of(e.kind, e.pos);
    e.vel = mc_physics::fluid::entity_current_push(e.vel, aabb, cached, snap.fast_lava);

    // 2. Stuck speed multiplier + item kinematics over `CachedWorld4x4`
    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        e.vel = Vec3::new(e.vel.x * m.x, e.vel.y * m.y, e.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }
    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height: 0.0,
        on_ground: e.on_ground,
        half: Kinematics::default_half_extents("minecraft:item"),
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: if e.no_gravity { Some(0.0) } else { None },
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Item,
    };
    let item_push = item_no_physics_push_with(&kin, cached, &mut e.random);
    let item_lane = e.tick_count() + 1 + eid;
    let item_pre_pos = kin.pos;
    let mut item_requested = None;
    let r = if let Some(push) = item_push {
        mc_physics::step_item_push_out(&mut kin, cached, push, item_lane)
    } else {
        mc_physics::step_item_lane_recording(&mut kin, cached, item_lane, &mut item_requested)
    };
    if !r.rest_skip {
        e.record_item_move((item_pre_pos, kin.pos, item_requested));
    }
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    e.bump_tick();

    // 3. `entity_base_tick`
    let base = entity_base_tick_parallel(e, r.applied, r.on_ground, cached, snap, &mut out.effects);
    if base.removed {
        out.stats.parallel_fused += 1;
        return;
    }

    // 4. `tick_item` timers + post-move fluid push + despawn + conditional merge/pickup
    let lifespan = snap.item_despawn_rate;
    let (count, pickup_delay, age, max_stack) = match &e.data {
        EntData::Item {
            stack,
            pickup_delay,
            age,
            ..
        } => (
            stack.count,
            *pickup_delay,
            *age,
            beichen_menu::max_stack_size(stack),
        ),
        _ => return,
    };
    if count <= 0 {
        e.removed = true;
        out.effects
            .push_removal(level_id, eid, RemovalCause::Despawn);
        out.stats.parallel_fused += 1;
        return;
    }
    let next_pickup = mc_rules::item_entity::count_down_pickup(pickup_delay);
    if let EntData::Item { pickup_delay: pd, .. } = &mut e.data {
        *pd = next_pickup;
    }

    let moved_cell = old_pos.x.floor() != e.pos.x.floor()
        || old_pos.y.floor() != e.pos.y.floor()
        || old_pos.z.floor() != e.pos.z.floor();
    let merge_stack = mc_rules::item_entity::Stack {
        count,
        max_stack,
        pickup_delay: next_pickup,
        age,
        alive: true,
    };
    let merge_scan_r = shared.knobs.spigot.item_merge_radius.max(0.5) + 0.5;
    if mc_rules::item_entity::is_mergable(&merge_stack, lifespan)
        && mc_rules::item_entity::merge_due(e.tick_count(), moved_cell)
        && shared.item_grid.has_other_in_cell_range(
            (e.pos.x - merge_scan_r, e.pos.z - merge_scan_r),
            (e.pos.x + merge_scan_r, e.pos.z + merge_scan_r),
            eid,
        )
    {
        out.effects.push_post_hook(PostEntityHook::ItemMergeCheck {
            level: level_id,
            eid,
            lifespan,
        });
    }

    let next_age = mc_rules::item_entity::age_step(age);
    if let EntData::Item { age: a, .. } = &mut e.data {
        *a = next_age;
    }
    // Second `updateFluidInteraction` after move & friction (`ItemEntity`)
    let post_aabb = entity_aabb_of(e.kind, e.pos);
    e.vel = mc_physics::fluid::entity_current_push(e.vel, post_aabb, cached, snap.fast_lava);

    if mc_rules::item_entity::despawns(next_age, lifespan) {
        e.removed = true;
        out.effects
            .push_removal(level_id, eid, RemovalCause::Despawn);
        out.stats.parallel_fused += 1;
        return;
    }

    // Only schedule player pickup hook when a player is within 3 blocks
    if next_pickup == 0
        && shared
            .player_grid
            .nearest_dist_sqr(e.pos.x, e.pos.y, e.pos.z)
            .is_some_and(|d2| d2 <= 16.0)
    {
        out.effects
            .push_post_hook(PostEntityHook::ItemPlayerPickup {
                level: level_id,
                eid,
            });
    }

    if e.pos != old_pos {
        out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
    }
    let new_chunk = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
    if new_chunk != old_chunk {
        out.effects
            .push_tracker_dirty(level_id, eid, true, false, false);
    }
    out.stats.parallel_fused += 1;
}

fn tick_orb_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let level_id = snap.level_id;
    let eid = e.eid;
    if e.invulnerable_time > 0 {
        e.invulnerable_time -= 1;
    }
    let old_pos = e.pos;
    let old_chunk = ChunkPos::new(old_pos.x.floor() as i32 >> 4, old_pos.z.floor() as i32 >> 4);

    // Pre-move fluid push
    let aabb = entity_aabb_of(e.kind, e.pos);
    e.vel = mc_physics::fluid::entity_current_push(e.vel, aabb, cached, snap.fast_lava);

    // 20-tick orb merge scan queued via EffectBatch when due (skip when <= 1 orb in level)
    if shared.orb_count > 1 && (e.tick_count() + 1) % 20 == 1 {
        out.effects
            .push_post_hook(PostEntityHook::OrbMergeScan {
                level: level_id,
                eid,
            });
    }

    // `follow_nearby_orb_player` against immutable `shared.players` (O(1) spatial skip)
    let orb_attraction = {
        let feet = e.feet_pos();
        let cur_follow = match e.data {
            EntData::Orb { following_player, .. } => following_player,
            _ => None,
        };
        let spectator = beichen_player::GAMEMODE_SPECTATOR;
        let current = cur_follow.and_then(|id| shared.players.get(&id)).filter(|p| {
            let d = (p.pos.x - feet.x).powi(2)
                + (p.pos.y - feet.y).powi(2)
                + (p.pos.z - feet.z).powi(2);
            p.level == level_id && p.gamemode != spectator && !(d > 64.0)
        });
        let (following, target) = if let Some(p) = current {
            (cur_follow, Some((p.pos, orb_follow_eye_height(p))))
        } else if shared
            .player_grid
            .nearest_dist_sqr(feet.x, feet.y, feet.z)
            .is_none_or(|d2| d2 >= 64.0)
        {
            (None, None)
        } else {
            let mut best_dist = 64.0;
            let mut best: Option<(i32, bool)> = None;
            for (&pid, p) in shared.players {
                if p.level != level_id || p.gamemode == spectator {
                    continue;
                }
                let d = (p.pos.x - feet.x).powi(2)
                    + (p.pos.y - feet.y).powi(2)
                    + (p.pos.z - feet.z).powi(2);
                if d < best_dist {
                    best_dist = d;
                    best = Some((pid, p.dead || p.health <= 0.0));
                }
            }
            match best {
                Some((pid, false)) => {
                    let p = &shared.players[&pid];
                    (Some(pid), Some((p.pos, orb_follow_eye_height(p))))
                }
                _ => (None, None),
            }
        };
        if let EntData::Orb { following_player, .. } = &mut e.data {
            *following_player = following;
        }
        target.map(|(pos, eye_h)| {
            Vec3::new(pos.x - e.pos.x, pos.y + f64::from(eye_h) / 2.0 - e.pos.y, pos.z - e.pos.z)
        })
    };

    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        e.vel = Vec3::new(e.vel.x * m.x, e.vel.y * m.y, e.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }
    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height: 0.0,
        on_ground: e.on_ground,
        half: Kinematics::default_half_extents("minecraft:experience_orb"),
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: if e.no_gravity { Some(0.0) } else { None },
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::ExperienceOrb,
    };
    let r = mc_physics::kinematics::step_orb(&mut kin, cached, orb_attraction);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    e.bump_tick();

    let base = entity_base_tick_parallel(e, r.applied, r.on_ground, cached, snap, &mut out.effects);
    if base.removed {
        out.stats.parallel_fused += 1;
        return;
    }

    if let EntData::Orb { age, .. } = &mut e.data {
        *age += 1;
        if *age >= 6000 {
            e.removed = true;
            out.effects
                .push_removal(level_id, eid, RemovalCause::Despawn);
            out.stats.parallel_fused += 1;
            return;
        }
    }

    if e.pos != old_pos {
        out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
    }
    let new_chunk = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
    if new_chunk != old_chunk {
        out.effects
            .push_tracker_dirty(level_id, eid, true, false, false);
    }
    out.stats.parallel_fused += 1;
}

fn tick_arrow_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let level_id = snap.level_id;
    let eid = e.eid;
    if e.invulnerable_time > 0 {
        e.invulnerable_time -= 1;
    }
    let old_pos = e.pos;
    let old_chunk = ChunkPos::new(old_pos.x.floor() as i32 >> 4, old_pos.z.floor() as i32 >> 4);
    let pre_pos = e.pos;
    let pre_vel = e.vel;

    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        e.vel = Vec3::new(e.vel.x * m.x, e.vel.y * m.y, e.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }

    let already_stuck = matches!(e.data, EntData::Arrow { in_ground: true, .. });
    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height: 0.0,
        on_ground: e.on_ground,
        half: Kinematics::default_half_extents("minecraft:arrow"),
        in_ground: already_stuck,
        tick_count: e.tick_count(),
        gravity_override: if e.no_gravity { Some(0.0) } else { None },
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Arrow,
    };
    let proj_world = ProjectileCachedWorld4x4 {
        cached,
        border: snap.world_border,
    };
    let r = mc_physics::step_raycast(&mut kin, &proj_world);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    e.bump_tick();

    let base = entity_base_tick_parallel(e, r.applied, r.on_ground, cached, snap, &mut out.effects);
    if base.removed {
        out.stats.parallel_fused += 1;
        return;
    }

    // Block hit -> defer exact impact handling to Join (`ArrowImpact`).
    if r.block_hit.is_some() {
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::ArrowImpact {
                pre_pos,
                pre_vel,
                block_hit: r.block_hit,
                stuck_in_ground: r.stuck_in_ground,
            },
        });
        out.stats.parallel_deferred_travel += 1;
        return;
    }

    // Already-stuck arrow continuation (99% of arrows in world)
    if already_stuck || r.stuck_in_ground {
        let feet_y = e.pos.y - 0.25;
        let probe = Aabb::new(
            e.pos.x - 0.25 - 0.06,
            feet_y - 0.06,
            e.pos.z - 0.25 - 0.06,
            e.pos.x + 0.25 + 0.06,
            feet_y + 0.5 + 0.06,
            e.pos.z + 0.25 + 0.06,
        );
        let should_fall = !mc_physics::collide::box_collides(probe, cached, &[], None);
        if should_fall {
            e.vel = Vec3::default();
            if let EntData::Arrow {
                in_ground,
                in_ground_time,
                life,
                ..
            } = &mut e.data
            {
                *in_ground = false;
                *in_ground_time = 0;
                *life = 0;
            }
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                10,
                mc_protocol::metadata::EntityDataValue::Boolean(false),
            ));
            e.meta_rev += 1;
            out.effects
                .push_tracker_dirty(level_id, eid, false, false, true);
        } else {
            e.vel = Vec3::default();
            let discard = match &mut e.data {
                EntData::Arrow {
                    in_ground,
                    in_ground_time,
                    life,
                    ..
                } => {
                    *in_ground = true;
                    *in_ground_time += 1;
                    *life += 1;
                    *life >= snap.arrow_despawn_rate
                }
                _ => false,
            };
            if discard {
                e.removed = true;
                out.effects
                    .push_removal(level_id, eid, RemovalCause::Despawn);
                out.stats.parallel_fused += 1;
                return;
            }
        }
        if shared
            .player_grid
            .nearest_dist_sqr(e.pos.x, e.pos.y, e.pos.z)
            .is_some_and(|d2| d2 <= 16.0)
        {
            out.effects
                .push_post_hook(PostEntityHook::ArrowPickup {
                    level: level_id,
                    eid,
                });
        }
        out.stats.parallel_fused += 1;
        return;
    }

    // In-flight arrow: check Paper despawn invulnerability, update rotation &
    // fluid push, and check broad-phase for any entity along the flight segment.
    let seg_min_x = pre_pos.x.min(e.pos.x) - 1.5;
    let seg_max_x = pre_pos.x.max(e.pos.x) + 1.5;
    let seg_min_y = pre_pos.y.min(e.pos.y) - 1.5;
    let seg_max_y = pre_pos.y.max(e.pos.y) + 1.5;
    let seg_min_z = pre_pos.z.min(e.pos.z) - 1.5;
    let seg_max_z = pre_pos.z.max(e.pos.z) + 1.5;
    let seg_box = Aabb::new(seg_min_x, seg_min_y, seg_min_z, seg_max_x, seg_max_y, seg_max_z);
    if shared
        .query
        .has_overlapping_push_candidate(eid, seg_box, shared.mob_snapshot, shared.players)
    {
        // Potential entity hit along flight path -> defer exact hit test to Join.
        out.deferred_travel.push(DeferredTravelItem {
            slot,
            eid,
            stage: DeferredResumeStage::ArrowImpact {
                pre_pos,
                pre_vel,
                block_hit: None,
                stuck_in_ground: false,
            },
        });
        out.stats.parallel_deferred_travel += 1;
        return;
    }

    // Clean open-air flight!
    if !e.left_owner && e.owner.is_none() {
        e.left_owner = true;
    }
    if snap.max_arrow_despawn_invuln >= 0 && e.tick_count() > snap.max_arrow_despawn_invuln {
        let discard = match &mut e.data {
            EntData::Arrow { life, .. } => {
                *life += 1;
                *life >= snap.arrow_despawn_rate
            }
            _ => false,
        };
        if discard {
            e.removed = true;
            out.effects
                .push_removal(level_id, eid, RemovalCause::Despawn);
            out.stats.parallel_fused += 1;
            return;
        }
    }
    (e.x_rot, e.y_rot) = mc_rules::projectile::facing(e.x_rot, e.y_rot, pre_vel);
    let post_aabb = entity_aabb_of(e.kind, e.pos);
    e.vel = mc_physics::fluid::entity_current_push(e.vel, post_aabb, cached, snap.fast_lava);

    if e.pos != old_pos {
        out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
    }
    let new_chunk = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
    if new_chunk != old_chunk {
        out.effects
            .push_tracker_dirty(level_id, eid, true, false, false);
    }
    out.stats.parallel_fused += 1;
}

fn tick_falling_block_parallel(
    slot: usize,
    e: &mut NonPlayerEntity,
    cached: &CachedWorld4x4<'_>,
    shared: &ParallelSharedCtx<'_>,
    out: &mut BatchOutput,
) {
    let snap = shared.snapshots;
    let level_id = snap.level_id;
    let eid = e.eid;
    if e.invulnerable_time > 0 {
        e.invulnerable_time -= 1;
    }
    let old_pos = e.pos;
    let old_chunk = ChunkPos::new(old_pos.x.floor() as i32 >> 4, old_pos.z.floor() as i32 >> 4);

    let aabb = entity_aabb_of(e.kind, e.pos);
    e.vel = mc_physics::fluid::entity_current_push(e.vel, aabb, cached, snap.fast_lava);

    if e.stuck_speed_multiplier.x * e.stuck_speed_multiplier.x
        + e.stuck_speed_multiplier.y * e.stuck_speed_multiplier.y
        + e.stuck_speed_multiplier.z * e.stuck_speed_multiplier.z
        > 1.0e-7
    {
        let m = e.stuck_speed_multiplier;
        e.vel = Vec3::new(e.vel.x * m.x, e.vel.y * m.y, e.vel.z * m.z);
        e.stuck_speed_multiplier = Vec3::default();
    }
    let mut kin = Kinematics {
        pos: e.pos,
        vel: e.vel,
        step_height: 0.0,
        on_ground: e.on_ground,
        half: Kinematics::default_half_extents("minecraft:falling_block"),
        in_ground: false,
        tick_count: e.tick_count(),
        gravity_override: if e.no_gravity { Some(0.0) } else { None },
        acceleration_power: 0.0,
        water_inertia_override: None,
        no_physics: false,
        kind: StepKind::Tnt,
    };
    let r = mc_physics::step_move(&mut kin, cached);
    e.pos = kin.pos;
    e.vel = kin.vel;
    e.on_ground = r.on_ground;
    e.bump_tick();

    let base = entity_base_tick_parallel(e, r.applied, r.on_ground, cached, snap, &mut out.effects);
    if base.removed {
        out.stats.parallel_fused += 1;
        return;
    }

    let (state_id, drop_item) = match &mut e.data {
        EntData::FallingBlock {
            state,
            drop_item,
            fall_distance,
            ..
        } => {
            // Bank this tick's actual movement, not the post-step velocity
            // (drag-scaled each tick, restituted to zero on landing, which
            // would drop the clipped final descent) — the same accumulation
            // `tick_falling_block` uses on the sequential path.
            *fall_distance =
                mc_rules::fall::accumulate_fall_distance(*fall_distance, r.applied.y, false);
            (*state, *drop_item)
        }
        _ => return,
    };
    if BlockState(state_id).is_air() {
        e.removed = true;
        out.stats.parallel_fused += 1;
        return;
    }
    if r.on_ground {
        out.effects
            .push_post_hook(PostEntityHook::FallingBlockLand {
                level: level_id,
                eid,
            });
    } else {
        let time = e.tick_count();
        let outside = e.pos.y < snap.min_y as f64 || e.pos.y > snap.max_y as f64;
        if (time > 100 && outside) || time > 600 {
            if drop_item {
                out.effects
                    .push_post_hook(PostEntityHook::FallingBlockLand {
                        level: level_id,
                        eid,
                    });
            } else {
                e.removed = true;
            }
        }
    }

    if e.pos != old_pos {
        out.moved_slots.push((slot, eid, spatial_tile_changed(old_pos, e.pos)));
    }
    let new_chunk = ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4);
    if new_chunk != old_chunk {
        out.effects
            .push_tracker_dirty(level_id, eid, true, false, false);
    }
    out.stats.parallel_fused += 1;
}

// ---------------------------------------------------------------------------
// Deterministic Join resume helpers
// ---------------------------------------------------------------------------

fn resume_deferred_entity(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    item: &DeferredTravelItem,
    batch_actions: &[AiAction],
) {
    let eid = item.eid;
    match item.stage {
        DeferredResumeStage::PostAi {
            action_start,
            action_len,
            needs_push,
            has_spear_charge,
            is_vindicator,
            no_ai,
        } => {
            if is_vindicator {
                illager::can_open_doors_step(server, eid);
            }
            if has_spear_charge {
                beichen_combat::spear::mob_charge_tick(server, eid);
            }
            if action_len > 0 {
                let s = action_start as usize;
                let end = s + action_len as usize;
                if end <= batch_actions.len() {
                    apply_ai_actions(server, eid, &batch_actions[s..end]);
                }
            }
            if server.entity_of(eid).is_none_or(|e| e.removed) {
                return;
            }
            if needs_push {
                pushing::push_entities(server, level_id, eid, true);
                if server.entity_of(eid).is_none_or(|e| e.removed) {
                    return;
                }
            }
            if !no_ai {
                travel(server, eid);
                if server.entity_of(eid).is_none_or(|e| e.removed) {
                    return;
                }
            }
            post_travel(server, eid);
            crate::entities::mark_chunk_crossing(server, eid);
        }
        DeferredResumeStage::AfterBaseTickDamage => {
            // Environmental damage was already flushed via `flush_entity_effects()`.
            // Run the remaining tail of `living_base_tick` (timers, effects,
            // tickDeath) + `mob_ai_step` + `push_entities` + `travel` + `post_travel`.
            resume_after_base_tick_damage(server, level_id, eid);
        }
        DeferredResumeStage::AfterEffectDamage {
            effect_id,
            expired,
            downgraded_old_amp,
        } => {
            if expired {
                if let Some(e) = server.entity_of_mut(eid)
                    && let EntData::Mob(mob) = &mut e.data
                    && let Some(inst) = mob.living.effects.remove(&effect_id)
                {
                    detach_effect_attributes(mob, &inst);
                }
            } else if let Some(old_amp) = downgraded_old_amp {
                crate::mobs::core::base::refresh_mob_effect_attributes(
                    server, eid, effect_id, old_amp,
                );
            }
            // If this mob holds additional status effects with `id > effect_id`
            // (BTreeMap ascending key order), finish ticking them in exact serial order.
            let remaining = server.entity_of(eid).and_then(|e| match &e.data {
                EntData::Mob(mob) if !e.removed => {
                    let rem: Vec<u16> = mob
                        .living
                        .effects
                        .keys()
                        .copied()
                        .filter(|&k| k > effect_id)
                        .collect();
                    if rem.is_empty() {
                        None
                    } else {
                        let inv = (entity_type_flags(mob.type_id()) & ETF_INVERTED_HEAL_HARM) != 0;
                        Some((rem, inv))
                    }
                }
                _ => None,
            });
            if let Some((rem_ids, inverted)) = remaining {
                let tc = server.core().tick_count as i32;
                let li = level_id.0 as usize;
                for rem_id in rem_ids {
                    let step = {
                        let (_, worlds, _, effects_q) = server.state_split_mut();
                        let Some(e) = worlds.levels[li].entities.get_mut(eid) else {
                            return;
                        };
                        tick_one_mob_effect_into(e, level_id, tc, inverted, rem_id, effects_q)
                    };
                    let Some(step) = step else { continue };
                    server.flush_damage_and_heals();
                    match step {
                        MobEffectStep::Expire => {
                            if let Some(e) = server.entity_of_mut(eid)
                                && let EntData::Mob(mob) = &mut e.data
                                && let Some(inst) = mob.living.effects.remove(&rem_id)
                            {
                                detach_effect_attributes(mob, &inst);
                            }
                        }
                        MobEffectStep::Downgraded { old_amp } => {
                            crate::mobs::core::base::refresh_mob_effect_attributes(
                                server, eid, rem_id, old_amp,
                            );
                        }
                        MobEffectStep::Alive => {}
                    }
                }
            }
            push_effect_meta(server, eid);
            resume_after_effects(server, level_id, eid);
        }
        DeferredResumeStage::AfterEquipmentChange => {
            // `MobEquipmentReconcile` already ran in `flush_entity_effects()`.
            crate::mobs::core::base::living_base_tick(server, eid);
            if server.entity_of(eid).is_none_or(|e| e.removed) {
                return;
            }
            finish_mob_from_ai_step(server, level_id, eid);
        }
        DeferredResumeStage::InactiveVillagerTail => {
            villagers::inactive_tick(server, eid, true);
            crate::mobs::core::base::mob_inactive_goal_step(server, eid);
        }
        DeferredResumeStage::InactiveActionsOnly {
            action_start,
            action_len,
        } => {
            let s = action_start as usize;
            let end = s + action_len as usize;
            if end <= batch_actions.len() {
                apply_ai_actions(server, eid, &batch_actions[s..end]);
            }
        }
        DeferredResumeStage::ArrowImpact {
            pre_pos,
            pre_vel,
            block_hit,
            stuck_in_ground,
        } => {
            let on_ground = server.entity_of(eid).is_some_and(|e| e.on_ground);
            let res = mc_physics::StepResult {
                rest_skip: false,
                applied: Vec3::ZERO,
                flags: Default::default(),
                on_ground,
                block_hit,
                stuck_in_ground,
            };
            beichen_gameplay_world::entity_core::tick_arrow(
                server, eid, level_id, &res, false, pre_pos, pre_vel,
            );
            crate::entities::mark_chunk_crossing(server, eid);
        }
    }
}

fn resume_after_base_tick_damage(
    server: &mut beichen_state::ServerState,
    level_id: LevelId,
    eid: i32,
) {
    let game_time_now = server.level(level_id).world_ticks.game_time();
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.swing_state.tick();
        if mob.living.hurt_time > 0 {
            mob.living.hurt_time -= 1;
        }
        if mob.living.damage_cooldown_time > 0 {
            mob.living.damage_cooldown_time -= 1;
        }
        let clear = match mob.living.last_hurt_by_player.as_mut() {
            Some((_, t)) if *t > 0 => {
                *t -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };
        if clear {
            mob.living.last_hurt_by_player = None;
        }
        if mob.ai.state.last_damage_panics && game_time_now - mob.ai.state.last_damage_stamp > 40 {
            mob.ai.state.last_damage_panics = false;
        }
    }
    let hurt_mob_target = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.ai.state.last_hurt_mob.map(|r| r.id),
        _ => None,
    });
    if let Some(target) = hurt_mob_target {
        let alive = match server.players().players.get(&target) {
            Some(p) => !p.dead,
            None => server.entity_of(target).is_some_and(|a| {
                !a.removed && !matches!(&a.data, EntData::Mob(m) if m.living.is_dead_or_dying())
            }),
        };
        if !alive
            && let Some(EntData::Mob(m)) = server.entity_of_mut(eid).map(|e| &mut e.data)
        {
            m.ai.state.last_hurt_mob = None;
        }
    }
    let held = server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m.living.last_hurt_by_mob_uuid.map(|uuid| {
            (uuid, m.ai.state.last_hurt_by_mob, m.living.last_hurt_by_mob_ticks)
        }),
        _ => None,
    });
    if let Some((uuid, held_ref, ticks)) = held {
        let ticks = ticks + 1;
        let resolved = match held_ref {
            Some(r) => Some(r),
            None if ticks % 10 == 0 => server
                .find_entity_by_uuid(uuid)
                .and_then(|a| resolve_entity_ref(server, a)),
            None => None,
        };
        let forget = resolved.is_some_and(|r| {
            let alive = match server.players().players.get(&r.id) {
                Some(p) => !p.dead,
                None => server.entity_of(r.id).is_some_and(|a| {
                    !a.removed && !matches!(&a.data, EntData::Mob(m) if m.living.is_dead_or_dying())
                }),
            };
            !alive || ticks > 100
        });
        let now = server.core().tick_count as i32;
        if let Some(EntData::Mob(m)) = server.entity_of_mut(eid).map(|e| &mut e.data) {
            if forget {
                m.living.last_hurt_by_mob_uuid = None;
                m.living.last_hurt_by_mob_ticks = 0;
                m.ai.state.last_hurt_by_mob = None;
            } else {
                m.living.last_hurt_by_mob_ticks = ticks;
                if held_ref.is_none()
                    && let Some(r) = resolved
                {
                    m.ai.state.last_hurt_by_mob = Some(r);
                    m.ai.state.last_hurt_by_mob_timestamp = now - ticks;
                }
            }
        }
    }
    tick_effects(server, eid);
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    resume_after_effects(server, level_id, eid);
}

fn resume_after_effects(server: &mut beichen_state::ServerState, level_id: LevelId, eid: i32) {
    let (dying, death_time, protector_teardown) = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => {
            let dying = mob.living.is_dead_or_dying();
            let pt = dying
                && matches!(
                    mob.variant,
                    MobVariant::Creaking {
                        home_pos: Some(_),
                        is_tearing_down: true,
                        ..
                    }
                );
            (dying, mob.living.death_time, pt)
        }
        _ => return,
    };
    if dying {
        let next = death_time + 1;
        let duration = if protector_teardown { 46 } else { DEATH_DURATION };
        if next >= duration {
            crate::mobs::core::base::complete_mob_death(server, eid, protector_teardown);
            return;
        }
        if let Some(e) = server.entity_of_mut(eid)
            && let EntData::Mob(mob) = &mut e.data
        {
            mob.living.death_time = next;
        }
    }
    finish_mob_from_ai_step(server, level_id, eid);
}

fn finish_mob_from_ai_step(server: &mut beichen_state::ServerState, level_id: LevelId, eid: i32) {
    mob_ai_step(server, eid);
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.living.fall_fly_ticks = 0;
    }
    let no_ai = server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if m.no_ai));
    pushing::push_entities(server, level_id, eid, true);
    if server.entity_of(eid).is_none_or(|e| e.removed) {
        return;
    }
    if !no_ai {
        travel(server, eid);
        if server.entity_of(eid).is_none_or(|e| e.removed) {
            return;
        }
    }
    post_travel(server, eid);
    crate::entities::mark_chunk_crossing(server, eid);
}

// ---------------------------------------------------------------------------
// Unit Tests: persistent `MobWorkerScratchPool` reuse & 1,200-tick HWM shrink
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mob_worker_scratch_pool_reuses_path_mob_and_capacity_across_checkouts() {
        let pool = MobWorkerScratchPool::new(2);
        assert_eq!(pool.idle_count(), 2);

        let (ptr_a, cap_a) = {
            let mut ws = pool.checkout();
            assert_eq!(pool.idle_count(), 1);
            let ptr = &*ws.path_mob as *const PathMob as usize;
            for _ in 0..64 {
                ws.tmp_actions.push(AiAction::ClearTarget);
            }
            let _ = ws.bump.alloc_slice_fill_copy(1024, 1u8);
            (ptr, ws.tmp_actions.capacity())
        };
        assert_eq!(pool.idle_count(), 2);

        // Next checkout pops the exact same persistent `Box<PathMob>` slab
        // with cleared `tmp_actions` and retained heap capacity.
        let ws = pool.checkout();
        let ptr_b = &*ws.path_mob as *const PathMob as usize;
        assert_eq!(ptr_a, ptr_b, "Box<PathMob> must be reused without reallocation");
        assert!(ws.tmp_actions.is_empty());
        assert!(ws.tmp_actions.capacity() >= cap_a);
    }

    #[test]
    fn mob_worker_scratch_pool_and_batch_output_shrink_every_1200_ticks() {
        let pool = MobWorkerScratchPool::new(1);
        {
            let mut ws = pool.checkout();
            ws.tmp_actions.reserve(4096);
            ws.tmp_actions.push(AiAction::ClearTarget);
            let _ = ws.bump.alloc_slice_fill_copy(32_768, 9u8);
        }

        // Non-multiple tick does NOT shrink.
        assert!(!pool.maybe_shrink_all(0));
        assert!(!pool.maybe_shrink_all(1199));

        // Tick 1,200 shrinks oversized capacity (> 4 * hwm).
        assert!(pool.maybe_shrink_all(SCRATCH_SHRINK_INTERVAL_TICKS));
        {
            let ws = pool.checkout();
            assert!(
                ws.tmp_actions.capacity() < 4096,
                "tmp_actions should shrink, cap={}",
                ws.tmp_actions.capacity()
            );
        }

        // BatchOutput HWM shrink
        let mut bo = BatchOutput::default();
        bo.actions.reserve(4096);
        bo.actions.push(AiAction::ClearTarget);
        bo.moved_slots.reserve(4096);
        bo.moved_slots.push((0, 1, true));
        bo.record_hwm();
        assert!(bo.maybe_shrink_hwm());
        assert!(bo.actions.capacity() < 4096);
        assert!(bo.moved_slots.capacity() < 4096);
    }

    #[test]
    fn tier2_entity_stats_calculates_residual_ratio() {
        let s = Tier2EntityStats {
            total: 200,
            parallel_fused: 190,
            parallel_deferred_travel: 8,
            serial_residual: 2,
        };
        assert_eq!(s.parallel_handled(), 198);
        assert!((s.serial_residual_ratio() - 0.01).abs() < 1e-9);
    }
}
