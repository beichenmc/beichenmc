//! Brain, memories, sensors, behaviors, activities.
//! Vanilla `Activity}`.
//!
//! This is the runtime vanilla uses for brain-driven mobs (piglin family,
//! hoglin/zoglin, villager, axolotl, frog, …). A [`Brain`] owns the mob's
//! memory map, its sensors and the per-activity behavior tables; the server
//! ticks it from `customServerAiStep` (`Mob.serverAiStep`'s per-type extra,
//! `Mob`) exactly like vanilla (`Piglin.customServerAiStep` calls
//! `brain.tick(level, this)` before `super.customServerAiStep`).
//!
//! Behaviors and sensors receive a [`BrainEnv`] — the world view, the
//! navigation/move/look controls and the deferred [`AiAction`] queue — so
//! they can act on the level the same way vanilla behaviors do
//! (`Behavior.tryStart(ServerLevel, E, long)`).

use indexmap::IndexMap;
use mc_data::math::{BlockPos, Vec3};

use crate::action::AiAction;
use crate::control::Controls;
use crate::navigation::PathNavigation;
use crate::pathfinder::Path;
use crate::random::RandomSource;
use crate::targeting::TargetingConditions;
use crate::world::{EntityRef, MobWorld, PathMob};

/// `Activity` — `Activity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Activity {
    Core,
    Idle,
    Work,
    Play,
    Rest,
    Meet,
    Panic,
    Raid,
    PreRaid,
    Hide,
    Fight,
    Celebrate,
    AdmireItem,
    Avoid,
    Ride,
    PlayDead,
    LongJump,
    Ram,
    Tongue,
    Swim,
    LaySpawn,
    Sniff,
    Investigate,
    Roar,
    Emerge,
    Dig,
}

/// `MemoryStatus` — `MemoryStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryStatus {
    ValuePresent,
    ValueAbsent,
    Registered,
}

/// Memory types used by vanilla brains (Piglin/Hoglin/Villager/Axolotl/Frog/Camel/Goat/Allay/Breeze).
/// `MemoryModuleType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MemoryModuleType {
    Dummy,
    Home,
    JobSite,
    PotentialJobSite,
    MeetingPoint,
    SecondaryJobSite,
    NearestLivingEntities,
    NearestVisibleLivingEntities,
    VisibleVillagerBabies,
    NearestPlayers,
    NearestVisiblePlayer,
    NearestVisibleAttackablePlayer,
    NearestVisibleAttackablePlayers,
    WalkTarget,
    LookTarget,
    AttackTarget,
    AttackCoolingDown,
    InteractionTarget,
    BreedTarget,
    RideTarget,
    Path,
    DoorsToClose,
    NearestBed,
    HurtBy,
    HurtByEntity,
    AvoidTarget,
    NearestHostile,
    NearestAttackable,
    HidingPlace,
    HeardBellTime,
    CantReachWalkTargetSince,
    GolemDetectedRecently,
    DangerDetectedRecently,
    LastSlept,
    LastWoken,
    LastWorkedAtPoi,
    NearestVisibleAdult,
    NearestVisibleWantedItem,
    NearestVisibleNemesis,
    PlayDeadTicks,
    TemptingPlayer,
    TemptationCooldownTicks,
    GazeCooldownTicks,
    IsTempted,
    LongJumpCooldownTicks,
    LongJumpMidJump,
    HasHuntingCooldown,
    RamCooldownTicks,
    RamTarget,
    IsInWater,
    IsPregnant,
    IsPanicking,
    AngryAt,
    UniversalAnger,
    AdmiringItem,
    AdmiringDisabled,
    HuntedRecently,
    CelebrateLocation,
    Dancing,
    Pacified,
    LikedPlayer,
    ItemPickupCooldownTicks,
    BreezeJumpCooldown,
    BreezeShoot,
    BreezeJumpTarget,
    NearestVisibleHuntableHoglin,
    NearestRepellent,
    // --- piglin/hoglin block (`MemoryModuleType`) -------------
    NearestVisibleZombified,
    NearestTargetablePlayerNotWearingGold,
    NearestPlayerHoldingWantedItem,
    NearestVisibleBabyHoglin,
    NearestVisibleAdultPiglins,
    NearbyAdultPiglins,
    VisibleAdultPiglinCount,
    VisibleAdultHoglinCount,
    NearestVisibleAdultPiglin,
    NearestVisibleAdultHoglins,
    TimeTryingToReachAdmireItem,
    DisableWalkToAdmireItem,
    AteRecently,
    // --- warden block (`MemoryModuleType`, warden/behavior/warden) ----
    /// `VIBRATION_COOLDOWN` — the warden's 40-tick vibration receive
    /// cooldown (`Warden`).
    VibrationCooldown,
    /// `DIG_COOLDOWN` — the 1200-tick dig cooldown (`WardenAi`).
    DigCooldown,
    /// `IS_EMERGING` — the `Activity.EMERGE` gate (`WardenAi`).
    IsEmerging,
    /// `ROAR_TARGET` — the `Activity.ROAR` gate (`WardenAi`).
    RoarTarget,
    /// `ROAR_SOUND_COOLDOWN`/`ROAR_SOUND_DELAY` (`Roar`).
    RoarSoundCooldown,
    RoarSoundDelay,
    /// `SNIFF_COOLDOWN` (`TryToSniff`).
    SniffCooldown,
    /// `IS_SNIFFING` — the `Activity.SNIFF` gate (`WardenAi`).
    IsSniffing,
    /// `RECENT_PROJECTILE` (`Warden`, 100-tick expiry).
    RecentProjectile,
    /// `TOUCH_COOLDOWN` (`Warden`, 20-tick expiry).
    TouchCooldown,
    /// `SONIC_BOOM_COOLDOWN` (`SonicBoom`).
    SonicBoomCooldown,
    /// `SONIC_BOOM_SOUND_COOLDOWN`/`SONIC_BOOM_SOUND_DELAY`
    /// (`SonicBoom`).
    SonicBoomSoundCooldown,
    SonicBoomSoundDelay,
    /// `DISTURBANCE_LOCATION` — the `Activity.INVESTIGATE` gate
    /// (`WardenAi`).
    DisturbanceLocation,
    // --- piglin spear block (`MemoryModuleType`) ----------------
    /// `SPEAR_STATUS` — `SpearAttack.SpearStatus` as an `Int`
    /// ([`SPEAR_STATUS_APPROACH`] / [`SPEAR_STATUS_CHARGING`] /
    /// [`SPEAR_STATUS_RETREAT`]); the port's [`MemoryValue`] is untyped.
    SpearStatus,
    /// `SPEAR_ENGAGE_TIME` — the kinetic charge countdown
    /// (`SpearAttack`).
    SpearEngageTime,
    /// `SPEAR_CHARGE_POSITION` — the reposition point after a charge
    /// (`SpearAttack`).
    SpearChargePosition,
    /// `SPEAR_FLEEING_TIME` (`SpearRetreat`).
    SpearFleeingTime,
    /// `SPEAR_FLEEING_POSITION` (`SpearRetreat`).
    SpearFleeingPosition,
}

/// `SpearAttack.SpearStatus.APPROACH` (`SpearAttack`).
pub const SPEAR_STATUS_APPROACH: i32 = 0;
/// `SpearAttack.SpearStatus.CHARGING` (`SpearAttack`).
pub const SPEAR_STATUS_CHARGING: i32 = 1;
/// `SpearAttack.SpearStatus.RETREAT` (`SpearAttack`).
pub const SPEAR_STATUS_RETREAT: i32 = 2;

/// `GlobalPos` (`GlobalPos`): a block in a dimension. The dimension
/// is the level's key (`MobWorld::dimension_key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalPos {
    pub dimension: u8,
    pub pos: BlockPos,
}

/// Untyped memory payload.
#[derive(Clone, Debug)]
pub enum MemoryValue {
    Unit,
    Bool(bool),
    Int(i32),
    Long(i64),
    BlockPos(BlockPos),
    /// `MemoryModuleType.SECONDARY_JOB_SITE` (`List<GlobalPos>`,
    /// `SecondaryPoiSensor`).
    BlockPosList(Vec<BlockPos>),
    /// `Set<GlobalPos>` memories (`MemoryModuleType.DOORS_TO_CLOSE`, `InteractWithDoor`).
    GlobalPosSet(Vec<GlobalPos>),
    Vec3(Vec3),
    Entity(i32),
    EntityList(Vec<i32>),
    WalkTarget(WalkTarget),
    LookTarget(LookTarget),
    Path(Path),
    NearestVisible(NearestVisibleLivingEntities),
}

/// `WalkTarget` — `WalkTarget`.
#[derive(Clone, Debug)]
pub struct WalkTarget {
    pub target: LookTarget,
    pub speed_modifier: f32,
    pub close_enough_dist: i32,
}

/// Position / entity look target (`PositionTracker` / `BlockPosTracker` / `EntityTracker`).
#[derive(Clone, Debug)]
pub struct LookTarget {
    pub pos: Vec3,
    pub block_pos: BlockPos,
    pub entity_id: Option<i32>,
}

impl LookTarget {
    pub fn block(pos: BlockPos) -> Self {
        Self {
            pos: Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
            block_pos: pos,
            entity_id: None,
        }
    }

    /// `PositionTracker` — a raw position look target (`MoveToSkySeeingSpot`
    /// sets `WalkTarget(Vec3.atBottomCenterOf(pos), speed, 0)`,
    /// `MoveToSkySeeingSpot`).
    pub fn position(pos: Vec3) -> Self {
        Self {
            pos,
            block_pos: BlockPos::new(
                crate::mth::floor_f64(pos.x),
                crate::mth::floor_f64(pos.y),
                crate::mth::floor_f64(pos.z),
            ),
            entity_id: None,
        }
    }
    pub fn entity(e: &EntityRef) -> Self {
        Self {
            pos: Vec3::new(e.pos.x, e.eye_y, e.pos.z),
            block_pos: e.block_pos(),
            entity_id: Some(e.id),
        }
    }
    /// `EntityTracker(entity, false)` — walks to the entity's feet position.
    pub fn entity_walk(e: &EntityRef) -> Self {
        Self {
            pos: e.pos,
            block_pos: e.block_pos(),
            entity_id: Some(e.id),
        }
    }
}

/// `NearestVisibleLivingEntities` — `NearestVisibleLivingEntities`.
///
/// The port keeps the scan-time sorted id list (the line-of-sight/targetable
/// filter already ran in the sensor). `find_closest` re-resolves the ids in
/// that order (`nearbyEntities` is sorted by distance).
#[derive(Clone, Debug, Default)]
pub struct NearestVisibleLivingEntities {
    pub ids: Vec<i32>,
}

impl NearestVisibleLivingEntities {
    pub fn contains(&self, id: i32) -> bool {
        self.ids.contains(&id)
    }

    pub fn find_closest(
        &self,
        world: &dyn MobWorld,
        mut filter: impl FnMut(&EntityRef) -> bool,
    ) -> Option<EntityRef> {
        for &id in &self.ids {
            if let Some(e) = world.entity_ref(id) {
                if filter(&e) {
                    return Some(e);
                }
            }
        }
        None
    }
}

/// `MemorySlot` — `MemorySlot`.
#[derive(Clone, Debug)]
pub struct MemorySlot {
    pub value: Option<MemoryValue>,
    pub ttl: i64,
}

impl MemorySlot {
    const NEVER: i64 = i64::MAX;
    pub fn empty() -> Self {
        Self {
            value: None,
            ttl: Self::NEVER,
        }
    }
    pub fn has_value(&self) -> bool {
        self.value.is_some()
    }
    pub fn can_expire(&self) -> bool {
        self.ttl != Self::NEVER
    }
    /// `MemorySlot.tick` — `MemorySlot`.
    pub fn tick(&mut self) {
        if self.has_value() && self.can_expire() {
            if self.ttl <= 0 {
                self.clear();
            } else {
                self.ttl -= 1;
            }
        }
    }
    pub fn set(&mut self, v: MemoryValue) {
        self.value = Some(v);
        self.ttl = Self::NEVER;
    }
    pub fn set_with_expiry(&mut self, v: MemoryValue, ttl: i64) {
        self.value = Some(v);
        self.ttl = ttl;
    }
    pub fn clear(&mut self) {
        self.value = None;
        self.ttl = Self::NEVER;
    }
}

/// `Behavior.Status` — `Behavior`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BehaviorStatus {
    Stopped,
    Running,
}

/// `Level` + controls + deferred-action surface handed to sensors and
/// behaviors — the port's stand-in for the `(ServerLevel, E body)` pair every
/// vanilla behavior receives. The level RNG (`level.getRandom()`) travels
/// here too: vanilla behavior code reads it from the level.
pub struct BrainEnv<'a> {
    pub world: &'a dyn MobWorld,
    pub nav: &'a mut PathNavigation,
    pub controls: &'a mut Controls,
    pub actions: &'a mut Vec<AiAction>,
    pub rng: &'a mut dyn RandomSource,
}

impl BrainEnv<'_> {
    pub fn entity(&self, id: i32) -> Option<EntityRef> {
        self.world.entity_ref(id)
    }
}

/// `BehaviorControl` — `BehaviorControl`.
/// `Behavior<?>` — a single control in an activity list. `Send` so the whole
/// `Server` stays movable into the tick thread.
pub trait BehaviorControl: Send + Sync {
    fn status(&self) -> BehaviorStatus;
    fn required_memories(&self) -> Vec<MemoryModuleType>;
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool;
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64);
    fn do_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64);
    fn debug_string(&self) -> &'static str;
}

/// Vanilla `Behavior` with entry-condition map and duration window.
pub struct Behavior {
    pub entry: Vec<(MemoryModuleType, MemoryStatus)>,
    pub status: BehaviorStatus,
    pub end_timestamp: i64,
    pub min_duration: i32,
    pub max_duration: i32,
    pub name: &'static str,
    pub extra_start: Box<dyn Fn(&Brain, &PathMob, &dyn MobWorld, &mut dyn RandomSource) -> bool + Send + Sync>,
    pub on_start: Box<dyn Fn(&mut Brain, &mut PathMob, &mut BrainEnv<'_>, i64) + Send + Sync>,
    pub on_tick: Box<dyn Fn(&mut Brain, &mut PathMob, &mut BrainEnv<'_>, i64) + Send + Sync>,
    pub on_stop: Box<dyn Fn(&mut Brain, &mut PathMob, &mut BrainEnv<'_>, i64) + Send + Sync>,
    pub can_still_use: Box<dyn Fn(&Brain, &mut PathMob, &mut BrainEnv<'_>, i64) -> bool + Send + Sync>,
}

impl Behavior {
    pub fn new(name: &'static str, entry: Vec<(MemoryModuleType, MemoryStatus)>) -> Self {
        Self {
            entry,
            status: BehaviorStatus::Stopped,
            end_timestamp: 0,
            min_duration: 60,
            max_duration: 60,
            name,
            extra_start: Box::new(|_, _, _, _| true),
            on_start: Box::new(|_, _, _, _| {}),
            on_tick: Box::new(|_, _, _, _| {}),
            on_stop: Box::new(|_, _, _, _| {}),
            can_still_use: Box::new(|_, _, _, _| false),
        }
    }

    fn has_required(&self, brain: &Brain) -> bool {
        self.entry.iter().all(|(t, s)| brain.check_memory(*t, *s))
    }
}

impl BehaviorControl for Behavior {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        self.entry.iter().map(|(t, _)| *t).collect()
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        let world = env.world;
        if self.has_required(brain) && (self.extra_start)(brain, mob, world, env.rng) {
            self.status = BehaviorStatus::Running;
            let span = (self.max_duration + 1 - self.min_duration).max(1);
            let duration = self.min_duration + env.rng.next_int(span);
            self.end_timestamp = timestamp + duration as i64;
            (self.on_start)(brain, mob, env, timestamp);
            true
        } else {
            false
        }
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        if timestamp <= self.end_timestamp && (self.can_still_use)(brain, mob, env, timestamp) {
            (self.on_tick)(brain, mob, env, timestamp);
        } else {
            self.do_stop(brain, mob, env, timestamp);
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        (self.on_stop)(brain, mob, env, timestamp);
    }
    fn debug_string(&self) -> &'static str {
        self.name
    }
}

/// `OneShot` — `OneShot`. Runs trigger once then stops.
pub struct OneShot {
    pub status: BehaviorStatus,
    pub name: &'static str,
    pub entry: Vec<(MemoryModuleType, MemoryStatus)>,
    pub trigger: Box<dyn Fn(&mut Brain, &mut PathMob, &mut BrainEnv<'_>, i64) -> bool + Send + Sync>,
}

impl OneShot {
    pub fn new(
        name: &'static str,
        entry: Vec<(MemoryModuleType, MemoryStatus)>,
        trigger: impl Fn(&mut Brain, &mut PathMob, &mut BrainEnv<'_>, i64) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            name,
            entry,
            trigger: Box::new(trigger),
        }
    }

    fn has_required(&self, brain: &Brain) -> bool {
        self.entry.iter().all(|(t, s)| brain.check_memory(*t, *s))
    }
}

impl BehaviorControl for OneShot {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        self.entry.iter().map(|(t, _)| *t).collect()
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !self.has_required(brain) {
            return false;
        }
        if (self.trigger)(brain, mob, env, timestamp) {
            self.status = BehaviorStatus::Running;
            true
        } else {
            false
        }
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.do_stop(brain, mob, env, timestamp);
    }
    fn do_stop(&mut self, _brain: &mut Brain, _mob: &mut PathMob, _env: &mut BrainEnv<'_>, _timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
    }
    fn debug_string(&self) -> &'static str {
        self.name
    }
}

/// `Sensor` — `Sensor`.
/// `Sensor<?>` — `Send` for the same reason as `BehaviorControl`.
pub trait Sensor: Send + Sync {
    fn scan_rate(&self) -> i64 {
        20
    }

    /// Lowercase Paper `tick-rates.sensor.<mob>.<sensor>` key, if configurable.
    fn paper_sensor_name(&self) -> Option<&'static str> {
        None
    }

    fn tick(
        &mut self,
        brain: &mut Brain,
        mob: &PathMob,
        world: &dyn MobWorld,
        time_to_tick: &mut i64,
        rng: &mut dyn RandomSource,
    ) {
        *time_to_tick -= 1;
        if *time_to_tick <= 0 {
            let rate = self
                .paper_sensor_name()
                .and_then(|name| {
                    let mob_type = mc_data::entity::EntityType(mob.type_id).name();
                    world.paper_sensor_rate(mob_type, name)
                })
                .unwrap_or_else(|| self.scan_rate());
            *time_to_tick = rate.max(1);
            self.do_tick(brain, mob, world, rng);
        }
    }

    fn do_tick(&mut self, brain: &mut Brain, mob: &PathMob, world: &dyn MobWorld, rng: &mut dyn RandomSource);
    fn requires(&self) -> &[MemoryModuleType];
}

pub struct DummySensor;

impl Sensor for DummySensor {
    fn do_tick(&mut self, _brain: &mut Brain, _mob: &PathMob, _world: &dyn MobWorld, _rng: &mut dyn RandomSource) {}
    fn requires(&self) -> &[MemoryModuleType] {
        &[]
    }
}

/// One flattened behavior slot in priority + activity-insertion + registration order.
struct FlatBehavior {
    priority: i32,
    activity_bit: u32,
    activity_rank: u32,
    seq: u32,
    control: Box<dyn BehaviorControl>,
}

/// `Brain` — `Brain`.
pub struct Brain {
    pub memories: IndexMap<MemoryModuleType, MemorySlot>,
    /// Bit `ty as u8` is set when `ty` is registered in `memories`.
    registered_mask: u128,
    /// Bit `ty as u8` is set when `memories[ty].value.is_some()`.
    present_mask: u128,
    /// Bit `idx` is set when `memories.get_index(idx)` has a finite TTL (`< 64` fast path).
    expiring_slot_mask: u64,
    /// Fallback flag if a brain ever registers >= 64 memories and an index >= 64 has a TTL.
    expiring_overflow: bool,
    pub sensors: Vec<(Box<dyn Sensor>, i64)>,
    /// Flattened behavior table ordered identically to `TreeMap<priority, LinkedHashMap<Activity, Vec<Behavior>>>`.
    flat_behaviors: Vec<FlatBehavior>,
    /// Insertion rank per `(priority, activity)` for exact `LinkedHashMap` ordering.
    behavior_activity_ranks: Vec<(i32, Activity, u32)>,
    next_behavior_seq: u32,
    /// Bitmask of currently running behaviors in `flat_behaviors[..128]`.
    running_mask: u128,
    /// True if any behavior at index >= 128 is running.
    running_overflow: bool,
    pub activity_requirements: IndexMap<Activity, Vec<(MemoryModuleType, MemoryStatus)>>,
    pub erase_when_stopped: IndexMap<Activity, Vec<MemoryModuleType>>,
    pub core_activities: Vec<Activity>,
    pub active_activities: Vec<Activity>,
    /// Bitmask mirror of `active_activities` (`1u32 << (activity as u8)`) for
    /// zero-allocation O(1) checks during `Brain::tick`.
    active_mask: u32,
    pub default_activity: Activity,
    /// `Brain.lastScheduleUpdate` (`Brain`) — `-9999` so the first
    /// `update_activity_from_schedule` always evaluates.
    pub last_schedule_update: i64,
}

impl Brain {
    pub fn new() -> Self {
        const {
            assert!(
                (MemoryModuleType::SpearFleeingPosition as usize) < 128,
                "MemoryModuleType count must fit in u128 bitmask"
            );
        }
        let mut b = Self {
            memories: IndexMap::new(),
            registered_mask: 0,
            present_mask: 0,
            expiring_slot_mask: 0,
            expiring_overflow: false,
            sensors: Vec::new(),
            flat_behaviors: Vec::new(),
            behavior_activity_ranks: Vec::new(),
            next_behavior_seq: 0,
            running_mask: 0,
            running_overflow: false,
            activity_requirements: IndexMap::new(),
            erase_when_stopped: IndexMap::new(),
            core_activities: vec![Activity::Core],
            active_activities: Vec::new(),
            active_mask: 0,
            default_activity: Activity::Idle,
            last_schedule_update: -9999,
        };
        b.use_default_activity();
        b
    }

    #[inline]
    fn mem_bit(ty: MemoryModuleType) -> u128 {
        1u128 << (ty as u8)
    }

    #[inline]
    fn set_expiring_slot(&mut self, slot_idx: usize, expiring: bool) {
        if slot_idx < 64 {
            let bit = 1u64 << slot_idx;
            if expiring {
                self.expiring_slot_mask |= bit;
            } else {
                self.expiring_slot_mask &= !bit;
            }
        } else if expiring {
            self.expiring_overflow = true;
        }
    }

    pub fn register_memory(&mut self, ty: MemoryModuleType) {
        let bit = Self::mem_bit(ty);
        if (self.registered_mask & bit) != 0 {
            return;
        }
        self.memories.entry(ty).or_insert_with(MemorySlot::empty);
        self.registered_mask |= bit;
    }

    /// Snapshot all memory slots for brain rebuild (`Villager.refreshBrain`).
    pub fn pack_memories(&self) -> Vec<(MemoryModuleType, MemorySlot)> {
        self.memories.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    /// Restore one packed memory slot while keeping bitmasks synchronized.
    pub fn restore_memory(&mut self, ty: MemoryModuleType, slot: MemorySlot) {
        let bit = Self::mem_bit(ty);
        let has_val = slot.has_value();
        let can_exp = has_val && slot.can_expire();
        let (slot_idx, _) = self.memories.insert_full(ty, slot);
        self.registered_mask |= bit;
        if has_val {
            self.present_mask |= bit;
        } else {
            self.present_mask &= !bit;
        }
        self.set_expiring_slot(slot_idx, can_exp);
    }

    /// `Brain.addSensor` (`Brain`): registers the sensor and every
    /// memory it declares.
    pub fn add_sensor(&mut self, sensor: Box<dyn Sensor>) {
        for m in sensor.requires() {
            self.register_memory(*m);
        }
        self.sensors.push((sensor, 0));
    }

    #[inline]
    pub fn check_memory(&self, ty: MemoryModuleType, status: MemoryStatus) -> bool {
        let bit = Self::mem_bit(ty);
        if (self.registered_mask & bit) == 0 {
            return false;
        }
        match status {
            MemoryStatus::Registered => true,
            MemoryStatus::ValuePresent => (self.present_mask & bit) != 0,
            MemoryStatus::ValueAbsent => (self.present_mask & bit) == 0,
        }
    }

    #[inline]
    pub fn has_memory(&self, ty: MemoryModuleType) -> bool {
        let bit = Self::mem_bit(ty);
        (self.registered_mask & bit) != 0 && (self.present_mask & bit) != 0
    }

    #[inline]
    pub fn get(&self, ty: MemoryModuleType) -> Option<&MemoryValue> {
        if (self.present_mask & Self::mem_bit(ty)) == 0 {
            return None;
        }
        self.memories.get(&ty).and_then(|s| s.value.as_ref())
    }

    pub fn get_entity(&self, ty: MemoryModuleType) -> Option<i32> {
        match self.get(ty) {
            Some(MemoryValue::Entity(id)) => Some(*id),
            _ => None,
        }
    }

    pub fn set(&mut self, ty: MemoryModuleType, v: MemoryValue) {
        let bit = Self::mem_bit(ty);
        let slot_idx = if let Some((idx, _, slot)) = self.memories.get_full_mut(&ty) {
            slot.set(v);
            idx
        } else {
            let mut slot = MemorySlot::empty();
            slot.set(v);
            self.memories.insert_full(ty, slot).0
        };
        self.registered_mask |= bit;
        self.present_mask |= bit;
        self.set_expiring_slot(slot_idx, false);
    }

    /// `MemoryAccessor.setOrErase` — `set` when `Some`, `erase` when `None`.
    pub fn set_or_erase(&mut self, ty: MemoryModuleType, v: Option<MemoryValue>) {
        match v {
            Some(v) => self.set(ty, v),
            None => self.erase(ty),
        }
    }

    pub fn set_with_expiry(&mut self, ty: MemoryModuleType, v: MemoryValue, ttl: i64) {
        let bit = Self::mem_bit(ty);
        let can_exp = ttl != MemorySlot::NEVER;
        let slot_idx = if let Some((idx, _, slot)) = self.memories.get_full_mut(&ty) {
            slot.set_with_expiry(v, ttl);
            idx
        } else {
            let mut slot = MemorySlot::empty();
            slot.set_with_expiry(v, ttl);
            self.memories.insert_full(ty, slot).0
        };
        self.registered_mask |= bit;
        self.present_mask |= bit;
        self.set_expiring_slot(slot_idx, can_exp);
    }

    pub fn erase(&mut self, ty: MemoryModuleType) {
        let bit = Self::mem_bit(ty);
        if (self.present_mask & bit) == 0 {
            return;
        }
        if let Some((idx, _, s)) = self.memories.get_full_mut(&ty) {
            s.clear();
            self.present_mask &= !bit;
            self.set_expiring_slot(idx, false);
        }
    }

    pub fn is_memory_value(&self, ty: MemoryModuleType, id: i32) -> bool {
        matches!(self.get(ty), Some(MemoryValue::Entity(v)) if *v == id)
    }

    /// `Brain.setDefaultActivity` — `Brain`: the fallback
    /// activity `use_default_activity` selects. Vanilla only assigns the
    /// field; the callers (`SetRaidStatus`, `ResetRaidStatus`) immediately
    /// follow with an explicit activate/update.
    pub fn set_default_activity(&mut self, activity: Activity) {
        self.default_activity = activity;
    }

    pub fn use_default_activity(&mut self) {
        self.set_active_activity(self.default_activity);
    }

    /// `Brain.getActiveNonCoreActivity` — `Brain`.
    pub fn get_active_non_core_activity(&self) -> Option<Activity> {
        self.active_activities
            .iter()
            .find(|a| !self.core_activities.contains(a))
            .copied()
    }

    /// `Brain.activityRequirementsAreMet` — `Brain`.
    fn activity_requirements_are_met(&self, activity: Activity) -> bool {
        let Some(reqs) = self.activity_requirements.get(&activity) else {
            return false;
        };
        reqs.iter().all(|(t, s)| self.check_memory(*t, *s))
    }

    /// `Brain.setActiveActivityToFirstValid` — `Brain`.
    pub fn set_active_activity_to_first_valid(&mut self, activities: &[Activity]) {
        for &activity in activities {
            if self.activity_requirements_are_met(activity) {
                self.set_active_activity(activity);
                return;
            }
        }
    }

    /// `Brain.setActiveActivityIfPossible` — `Brain`.
    pub fn set_active_activity_if_possible(&mut self, activity: Activity) {
        if self.activity_requirements_are_met(activity) {
            self.set_active_activity(activity);
        } else {
            self.use_default_activity();
        }
    }

    /// `Brain.updateActivityFromSchedule` (`Brain`) — the
    /// 20-tick throttle, then the timeline value `scheduled` (the caller
    /// reads it from the villager schedule; the port has no
    /// `EnvironmentAttributeSystem`).
    pub fn update_activity_from_schedule(&mut self, game_time: i64, scheduled: Activity) {
        if game_time - self.last_schedule_update > 20 {
            self.last_schedule_update = game_time;
            if !self.active_activities.contains(&scheduled) {
                self.set_active_activity_if_possible(scheduled);
            }
        }
    }

    /// `Brain.setActiveActivity` — `Brain`.
    pub fn set_active_activity(&mut self, activity: Activity) {
        if self.is_active(activity) {
            return;
        }
        // `eraseMemoriesForOtherActivitesThan`.
        for old in self.active_activities.clone() {
            if old == activity {
                continue;
            }
            if let Some(memories) = self.erase_when_stopped.get(&old).cloned() {
                for m in memories {
                    self.erase(m);
                }
            }
        }
        self.active_activities.clear();
        self.active_mask = 0;
        for &c in &self.core_activities {
            self.active_activities.push(c);
            self.active_mask |= 1u32 << (c as u8);
        }
        if (self.active_mask & (1u32 << (activity as u8))) == 0 {
            self.active_activities.push(activity);
            self.active_mask |= 1u32 << (activity as u8);
        }
    }

    #[inline]
    pub fn is_active(&self, a: Activity) -> bool {
        (self.active_mask & (1u32 << (a as u8))) != 0
    }

    pub fn add_activity(
        &mut self,
        activity: Activity,
        pairs: Vec<(i32, Box<dyn BehaviorControl>)>,
        conditions: Vec<(MemoryModuleType, MemoryStatus)>,
        erase: Vec<MemoryModuleType>,
    ) {
        self.activity_requirements.insert(activity, conditions);
        if !erase.is_empty() {
            self.erase_when_stopped.insert(activity, erase);
        }
        let activity_bit = 1u32 << (activity as u8);
        let had_any = !pairs.is_empty();
        for (prio, b) in pairs {
            for m in b.required_memories() {
                self.register_memory(m);
            }
            let activity_rank = match self
                .behavior_activity_ranks
                .iter()
                .find(|&&(p, a, _)| p == prio && a == activity)
            {
                Some(&(_, _, r)) => r,
                None => {
                    let r = self
                        .behavior_activity_ranks
                        .iter()
                        .filter(|&&(p, _, _)| p == prio)
                        .count() as u32;
                    self.behavior_activity_ranks.push((prio, activity, r));
                    r
                }
            };
            let seq = self.next_behavior_seq;
            self.next_behavior_seq += 1;
            self.flat_behaviors.push(FlatBehavior {
                priority: prio,
                activity_bit,
                activity_rank,
                seq,
                control: b,
            });
        }
        if had_any {
            self.flat_behaviors
                .sort_by_key(|fb| (fb.priority, fb.activity_rank, fb.seq));
            self.rebuild_running_mask();
        }
    }

    fn rebuild_running_mask(&mut self) {
        self.running_mask = 0;
        self.running_overflow = false;
        for (idx, fb) in self.flat_behaviors.iter().enumerate() {
            if fb.control.status() == BehaviorStatus::Running {
                if idx < 128 {
                    self.running_mask |= 1u128 << idx;
                } else {
                    self.running_overflow = true;
                }
            }
        }
    }

    /// `ActivityData.create(activity, firstPriority, behaviors)`
    /// (`ActivityData`): each behavior gets the next priority.
    pub fn add_activity_data(
        &mut self,
        activity: Activity,
        first_priority: i32,
        behaviors: Vec<Box<dyn BehaviorControl>>,
        conditions: Vec<(MemoryModuleType, MemoryStatus)>,
        erase: Vec<MemoryModuleType>,
    ) {
        let pairs = behaviors
            .into_iter()
            .enumerate()
            .map(|(i, b)| (first_priority + i as i32, b))
            .collect();
        self.add_activity(activity, pairs, conditions, erase);
    }

    /// `Brain.tick` — `Brain`.
    pub fn tick(&mut self, mob: &mut PathMob, env: &mut BrainEnv<'_>) {
        let time = env.world.game_time();
        self.tick_expiring_memories();
        // sensors — take Vec once instead of O(S^2) remove(i)/insert(i) shifts.
        let mut sensors = std::mem::take(&mut self.sensors);
        let world = env.world;
        for (sensor, t) in &mut sensors {
            sensor.tick(self, mob, world, t, env.rng);
        }
        self.sensors = sensors;
        self.start_each_non_running(mob, env, time);
        self.tick_each_running(mob, env, time);
    }

    #[inline]
    fn tick_expiring_memories(&mut self) {
        let mut mask = self.expiring_slot_mask;
        if mask != 0 {
            while mask != 0 {
                let idx = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                if let Some((&ty, slot)) = self.memories.get_index_mut(idx) {
                    slot.tick();
                    if !slot.has_value() {
                        self.present_mask &= !Self::mem_bit(ty);
                        self.expiring_slot_mask &= !(1u64 << idx);
                    }
                } else {
                    self.expiring_slot_mask &= !(1u64 << idx);
                }
            }
        }
        if self.expiring_overflow {
            let mut any_over = false;
            for idx in 64..self.memories.len() {
                if let Some((&ty, slot)) = self.memories.get_index_mut(idx) {
                    if slot.has_value() && slot.can_expire() {
                        slot.tick();
                        if !slot.has_value() {
                            self.present_mask &= !Self::mem_bit(ty);
                        } else {
                            any_over = true;
                        }
                    }
                }
            }
            self.expiring_overflow = any_over;
        }
    }

    fn start_each_non_running(&mut self, mob: &mut PathMob, env: &mut BrainEnv<'_>, time: i64) {
        let mut behaviors = std::mem::take(&mut self.flat_behaviors);
        let active_mask = self.active_mask;
        let mut running_mask = self.running_mask;
        let mut running_overflow = self.running_overflow;
        for (idx, fb) in behaviors.iter_mut().enumerate() {
            if (active_mask & fb.activity_bit) == 0 {
                continue;
            }
            let is_running = if idx < 128 {
                (running_mask & (1u128 << idx)) != 0
            } else {
                fb.control.status() == BehaviorStatus::Running
            };
            if !is_running && fb.control.status() == BehaviorStatus::Stopped {
                fb.control.try_start(self, mob, env, time);
                if fb.control.status() == BehaviorStatus::Running {
                    if idx < 128 {
                        running_mask |= 1u128 << idx;
                    } else {
                        running_overflow = true;
                    }
                }
            }
        }
        self.flat_behaviors = behaviors;
        self.running_mask = running_mask;
        self.running_overflow = running_overflow;
    }

    fn tick_each_running(&mut self, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        let mut mask = self.running_mask;
        if mask == 0 && !self.running_overflow {
            return;
        }
        let mut behaviors = std::mem::take(&mut self.flat_behaviors);
        let mut next_mask = self.running_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(fb) = behaviors.get_mut(idx) {
                if fb.control.status() == BehaviorStatus::Running {
                    fb.control.tick_or_stop(self, mob, env, timestamp);
                }
                if fb.control.status() != BehaviorStatus::Running {
                    next_mask &= !(1u128 << idx);
                }
            } else {
                next_mask &= !(1u128 << idx);
            }
        }
        let mut next_overflow = false;
        if self.running_overflow {
            for fb in behaviors.iter_mut().skip(128) {
                if fb.control.status() == BehaviorStatus::Running {
                    fb.control.tick_or_stop(self, mob, env, timestamp);
                    if fb.control.status() == BehaviorStatus::Running {
                        next_overflow = true;
                    }
                }
            }
        }
        self.flat_behaviors = behaviors;
        self.running_mask = next_mask;
        self.running_overflow = next_overflow;
    }
}

impl Default for Brain {
    fn default() -> Self {
        Self::new()
    }
}

// ---- shared targeting helpers ---------------------------------------------

/// `Sensor.isEntityTargetable` — `Sensor`.
pub fn is_entity_targetable(world: &dyn MobWorld, brain: &Brain, mob: &PathMob, target: &EntityRef) -> bool {
    let is_current = brain.is_memory_value(MemoryModuleType::AttackTarget, target.id);
    let mut cond = if is_current {
        TargetingConditions::for_non_combat().ignore_invisibility_testing()
    } else {
        TargetingConditions::for_non_combat()
    };
    cond.range = mob.follow_range;
    let target_eye = Vec3::new(target.pos.x, target.eye_y, target.pos.z);
    let los = !cond.check_line_of_sight || world.has_line_of_sight(mob_pos(mob), target_eye);
    cond.test(Some(&mob.self_ref()), target, world.difficulty() == crate::world::Difficulty::Peaceful, los)
}

/// `Sensor.isEntityAttackable` — `Sensor`.
pub fn is_entity_attackable(world: &dyn MobWorld, brain: &Brain, mob: &PathMob, target: &EntityRef) -> bool {
    let is_current = brain.is_memory_value(MemoryModuleType::AttackTarget, target.id);
    let mut cond = if is_current {
        TargetingConditions::for_combat().ignore_invisibility_testing()
    } else {
        TargetingConditions::for_combat()
    };
    cond.range = mob.follow_range;
    let target_eye = Vec3::new(target.pos.x, target.eye_y, target.pos.z);
    let los = !cond.check_line_of_sight || world.has_line_of_sight(mob_pos(mob), target_eye);
    cond.test(Some(&mob.self_ref()), target, world.difficulty() == crate::world::Difficulty::Peaceful, los)
}

/// `Sensor.isEntityAttackableIgnoringLineOfSight` — `Sensor`.
pub fn is_entity_attackable_ignoring_los(
    world: &dyn MobWorld,
    brain: &Brain,
    mob: &PathMob,
    target: &EntityRef,
) -> bool {
    let is_current = brain.is_memory_value(MemoryModuleType::AttackTarget, target.id);
    let mut cond = if is_current {
        TargetingConditions::for_combat().ignore_invisibility_testing().ignore_line_of_sight()
    } else {
        TargetingConditions::for_combat().ignore_line_of_sight()
    };
    cond.range = mob.follow_range;
    cond.test(Some(&mob.self_ref()), target, world.difficulty() == crate::world::Difficulty::Peaceful, true)
}

/// `LivingEntity.canAttack` (`LivingEntity`): a player target is
/// rejected on peaceful, otherwise `canBeSeenAsEnemy`.
pub fn can_attack(world: &dyn MobWorld, target: &EntityRef) -> bool {
    if target.is_player && world.difficulty() == crate::world::Difficulty::Peaceful {
        return false;
    }
    target.can_be_seen_as_enemy && target.is_alive
}

/// `BehaviorUtils.isWithinAttackRange` — `BehaviorUtils`.
pub fn is_within_attack_range(mob: &PathMob, target: &EntityRef, projectile_margin: i32) -> bool {
    if is_crossbow_weapon(mob) {
        let max_allowed = 8 - projectile_margin;
        // `body.closerThan(target, maxAllowedDistance)` is strict (`Vec3.closerThan`, `distanceToSqr < d²`).
        return mob.distance_to_sqr_ref(target) < (max_allowed * max_allowed) as f64;
    }
    mob.is_within_melee_attack_range(target)
}

/// `Piglin.canUseNonMeleeWeapon` (`Piglin:...`): crossbow (or kinetic
/// weapon — unported).
pub fn is_crossbow_weapon(mob: &PathMob) -> bool {
    mob.main_hand == mc_data::item::Item::from_name("minecraft:crossbow").unwrap_or(mc_data::item::Item(0))
}

/// `Piglin.canUseNonMeleeWeapon`'s owner check (`Piglin`). The
/// `Mob` base returns `false` (`Mob`) and `PiglinBrute extends
/// AbstractPiglin`, not `Piglin` (`PiglinBrute`), so the spear is a
/// non-melee weapon for a plain piglin alone.
pub fn is_piglin(mob: &PathMob) -> bool {
    mob.type_id == piglin_type_id()
}

/// `minecraft:piglin`'s entity-type protocol id, resolved once.
fn piglin_type_id() -> u16 {
    static ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:piglin")
            .unwrap_or(-1) as u16
    })
}

/// `stack.has(DataComponents.KINETIC_WEAPON)` — the spear component
/// (`KineticWeapon`); `Piglin.canUseNonMeleeWeapon`
/// (`Piglin`) treats it as a non-melee weapon.
pub fn is_kinetic_weapon(mob: &PathMob) -> bool {
    mc_rules::spear::SpearComponents::for_item(mob.main_hand).is_kinetic()
}

/// `BehaviorUtils.entityIsVisible` — `BehaviorUtils`.
pub fn entity_is_visible(brain: &Brain, id: i32) -> bool {
    match brain.get(MemoryModuleType::NearestVisibleLivingEntities) {
        Some(MemoryValue::NearestVisible(nv)) => nv.contains(id),
        _ => false,
    }
}

/// `BehaviorUtils.getNearestTarget` — `BehaviorUtils`.
pub fn nearest_target(world: &dyn MobWorld, mob: &PathMob, a: Option<i32>, b: i32) -> i32 {
    let Some(a) = a else { return b };
    if a == b {
        return b;
    }
    match (world.entity_ref(a), world.entity_ref(b)) {
        (Some(ea), Some(eb)) => {
            if mob.distance_to_sqr_ref(&ea) < mob.distance_to_sqr_ref(&eb) {
                a
            } else {
                b
            }
        }
        (Some(_), None) => a,
        _ => b,
    }
}

/// `BehaviorUtils.isOtherTargetMuchFurtherAwayThanCurrentAttackTarget`
/// — `BehaviorUtils`.
pub fn is_other_target_much_further(world: &dyn MobWorld, brain: &Brain, mob: &PathMob, other: i32, how_much: f64) -> bool {
    let Some(current) = brain.get_entity(MemoryModuleType::AttackTarget) else {
        return false;
    };
    let Some(ec) = world.entity_ref(current) else { return false };
    let Some(eo) = world.entity_ref(other) else { return false };
    let d_current = mob.distance_to_sqr_ref(&ec);
    let d_other = mob.distance_to_sqr_ref(&eo);
    d_other > d_current + how_much * how_much
}

fn mob_pos(mob: &PathMob) -> Vec3 {
    Vec3::new(mob.pos.x, mob.eye_y(), mob.pos.z)
}

/// `WalkTarget.target.currentPosition()` for a look target.
pub fn look_target_position(t: &LookTarget, world: &dyn MobWorld) -> (f64, f64, f64) {
    if let Some(id) = t.entity_id {
        if let Some(e) = world.entity_ref(id) {
            return (e.pos.x, e.eye_y, e.pos.z);
        }
    }
    (t.pos.x, t.pos.y, t.pos.z)
}

/// `WalkTarget.target.currentBlockPosition()`.
pub fn look_target_block_pos(t: &LookTarget, world: &dyn MobWorld) -> BlockPos {
    if let Some(id) = t.entity_id {
        if let Some(e) = world.entity_ref(id) {
            return e.block_pos();
        }
    }
    t.block_pos
}

/// Uniform int sample (`UniformInt.sample` minus the value-provider buffer).
pub fn uniform_int(rng: &mut dyn RandomSource, min: i32, max: i32) -> i32 {
    assert!(max >= min);
    min + rng.next_int(max + 1 - min)
}

// ---- shared core behaviors -------------------------------------------------

/// `LookAtTargetSink` — `LookAtTargetSink`.
pub fn look_at_target_sink(min: i32, max: i32) -> Behavior {
    let mut b = Behavior::new(
        "LookAtTargetSink",
        vec![(MemoryModuleType::LookTarget, MemoryStatus::ValuePresent)],
    );
    b.min_duration = min;
    b.max_duration = max;
    b.can_still_use = Box::new(|brain, _mob, env, _| match brain.get(MemoryModuleType::LookTarget) {
        Some(MemoryValue::LookTarget(t)) => match t.entity_id {
            Some(id) => env.entity(id).is_some_and(|e| e.is_alive),
            None => true,
        },
        _ => false,
    });
    b.on_stop = Box::new(|brain, _, _, _| brain.erase(MemoryModuleType::LookTarget));
    b.on_tick = Box::new(|brain, mob, env, _| {
        if let Some(MemoryValue::LookTarget(t)) = brain.get(MemoryModuleType::LookTarget).cloned() {
            let (x, y, z) = look_target_position(&t, env.world);
            env.controls.look_control.set_look_at(x, y, z, mob.head_rot_speed, mob.max_head_x_rot);
        }
    });
    b
}

/// `MoveToTargetSink` — `MoveToTargetSink`.
pub fn move_to_target_sink(min: i32, max: i32) -> Box<dyn BehaviorControl> {
    Box::new(MoveToTargetSink::new(min, max))
}

/// `DoNothing` — `DoNothing`.
pub fn do_nothing(min: i32, max: i32) -> Behavior {
    let mut b = Behavior::new("DoNothing", vec![]);
    b.min_duration = min;
    b.max_duration = max;
    b.can_still_use = Box::new(|_, _, _, _| true);
    b
}

/// `CountDownCooldownTicks` — `CountDownCooldownTicks`.
pub fn count_down_cooldown_ticks(mem: MemoryModuleType) -> Behavior {
    let mut b = Behavior::new("CountDownCooldownTicks", vec![(mem, MemoryStatus::ValuePresent)]);
    b.min_duration = i32::MAX / 4;
    b.max_duration = i32::MAX / 4;
    b.can_still_use = Box::new(move |brain, _, _, _| match brain.get(mem) {
        Some(MemoryValue::Int(v)) => *v > 0,
        _ => false,
    });
    b.on_tick = Box::new(move |brain, _, _, _| {
        if let Some(MemoryValue::Int(v)) = brain.get(mem).cloned() {
            if v - 1 > 0 {
                brain.set(mem, MemoryValue::Int(v - 1));
            } else {
                brain.erase(mem);
            }
        }
    });
    b.on_stop = Box::new(move |brain, _, _, _| brain.erase(mem));
    b
}

/// `SetWalkTargetFromLookTarget.create` (`SetWalkTargetFromLookTarget`, 26.3): runs only
/// while `WALK_TARGET` is absent (`i.absent(WALK_TARGET)`) and `LOOK_TARGET` is present; it
/// then sets the walk target to the look target with `closeEnoughDistance`. Without the absent
/// check it re-set the walk target every tick, overwriting the job-site walk-back of WORK.
pub fn set_walk_target_from_look_target(speed: f32, close: i32) -> OneShot {
    OneShot::new(
        "SetWalkTargetFromLookTarget",

        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::LookTarget, MemoryStatus::ValuePresent),
        ],
        move |brain, _, _, _| {
            let Some(MemoryValue::LookTarget(look)) = brain.get(MemoryModuleType::LookTarget).cloned() else {
                return false;
            };
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: look,
                    speed_modifier: speed,
                    close_enough_dist: close,
                }),
            );
            true
        },
    )
}

/// `StartAttacking.create(finder)` — `StartAttacking`.
pub type TargetFinder = fn(&Brain, &PathMob, &dyn MobWorld) -> Option<i32>;

pub fn start_attacking(finder: TargetFinder) -> OneShot {
    OneShot::new(
        "StartAttacking",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::CantReachWalkTargetSince, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let Some(id) = finder(brain, mob, env.world) else {
                return false;
            };
            let Some(target) = env.entity(id) else { return false };
            if !can_attack(env.world, &target) {
                return false;
            }
            brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(id));
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
            true
        },
    )
}

/// `StartAttacking.create(predicate, finder)` — `StartAttacking`.
pub fn start_attacking_if(
    pred: fn(&PathMob, &dyn MobWorld) -> bool,
    finder: TargetFinder,
) -> OneShot {
    OneShot::new(
        "StartAttacking",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::CantReachWalkTargetSince, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            if !pred(mob, env.world) {
                return false;
            }
            let Some(id) = finder(brain, mob, env.world) else {
                return false;
            };
            let Some(target) = env.entity(id) else { return false };
            if !can_attack(env.world, &target) {
                return false;
            }
            brain.set(MemoryModuleType::AttackTarget, MemoryValue::Entity(id));
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
            true
        },
    )
}

/// `StopAttackingIfTargetInvalid` — `StopAttackingIfTargetInvalid`.
/// `filter` is the port of the `stopAttackingWhen` predicate (vanilla checks
/// `body.canAttack(target)`, the 200-tick cant-reach timeout, the target's
/// aliveness/level and the predicate).
pub type InvalidTargetFilter = fn(&Brain, &PathMob, &dyn MobWorld, &EntityRef) -> bool;

pub fn never_invalid(_: &Brain, _: &PathMob, _: &dyn MobWorld, _: &EntityRef) -> bool {
    false
}

/// `StopAttackingIfTargetInvalid.TargetErasedCallback` — runs just before the
/// attack target is erased (`StopAttackingIfTargetInvalid`).
pub type TargetErasedCallback = fn(&mut Brain, &PathMob, &mut BrainEnv<'_>, &EntityRef);

fn no_target_erased(_: &mut Brain, _: &PathMob, _: &mut BrainEnv<'_>, _: &EntityRef) {}

/// `StopAttackingIfTargetInvalid.create(stopAttackingWhen)` — the tired check
/// on, no erase callback.
pub fn stop_attacking_if_target_invalid(filter: InvalidTargetFilter) -> OneShot {
    stop_attacking_if_target_invalid_with(filter, no_target_erased, true)
}

/// `StopAttackingIfTargetInvalid.create(stopAttackingWhen, onTargetErased,
/// canGrowTiredOfTryingToReachTarget)` (`StopAttackingIfTargetInvalid`).
/// With `can_grow_tired_of_trying_to_reach_target` false the 200-tick
/// `CANT_REACH_WALK_TARGET_SINCE` timeout never drops the target (the warden's
/// `WardenAi`).
pub fn stop_attacking_if_target_invalid_with(
    filter: InvalidTargetFilter,
    on_target_erased: TargetErasedCallback,
    can_grow_tired_of_trying_to_reach_target: bool,
) -> OneShot {
    OneShot::new(
        "StopAttackingIfTargetInvalid",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::CantReachWalkTargetSince, MemoryStatus::Registered),
        ],
        move |brain, mob, env, timestamp| {
            let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
                return false;
            };
            let Some(target) = env.entity(id) else {
                brain.erase(MemoryModuleType::AttackTarget);
                return true;
            };
            let tired = can_grow_tired_of_trying_to_reach_target
                && match brain.get(MemoryModuleType::CantReachWalkTargetSince) {
                    Some(MemoryValue::Long(since)) => timestamp - *since > 200,
                    _ => false,
                };
            if can_attack(env.world, &target) && !tired && !filter(brain, mob, env.world, &target) {
                return true;
            }
            on_target_erased(brain, mob, env, &target);
            brain.erase(MemoryModuleType::AttackTarget);
            true
        },
    )
}

/// `MeleeAttack` — `MeleeAttack`.
pub fn melee_attack(cooldown: i32) -> OneShot {
    OneShot::new(
        "MeleeAttack",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::AttackCoolingDown, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
                return false;
            };
            // `MeleeAttack.isHoldingUsableNonMeleeWeapon` (`MeleeAttack`)
            // — `Mob.isHolding(this::canUseNonMeleeWeapon)`; `Piglin`'s override
            // accepts a crossbow or a `KINETIC_WEAPON` (`Piglin`).
            // `Mob`'s default is `false`, so the kinetic arm is piglin-only: a
            // zombie holding a spear still melees.
            if is_crossbow_weapon(mob) || (is_piglin(mob) && is_kinetic_weapon(mob)) {
                return false;
            }
            let Some(target) = env.entity(id) else { return false };
            if !mob.is_within_melee_attack_range(&target) || !entity_is_visible(brain, id) {
                return false;
            }
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&target)));
            env.actions.push(AiAction::Swing);
            env.actions.push(AiAction::MeleeAttack { target: id });
            brain.set_with_expiry(
                MemoryModuleType::AttackCoolingDown,
                MemoryValue::Bool(true),
                cooldown as i64,
            );
            true
        },
    )
}

/// `SetEntityLookTarget.create(predicate, maxDist)` — `SetEntityLookTarget`.
pub type EntityFilter = fn(&EntityRef) -> bool;

pub fn always_true(_: &EntityRef) -> bool {
    true
}

pub fn set_entity_look_target(filter: EntityFilter, max_dist: f32) -> OneShot {
    set_entity_look_target_if(move |_, _, e| filter(e), max_dist)
}

/// `SetEntityLookTarget.create(predicate, maxDist)` for a predicate that reads
/// the brain and the body (vanilla's predicate closes over `body`,
/// `WardenAi`: "is the attack target").
pub fn set_entity_look_target_if(
    filter: impl Fn(&Brain, &PathMob, &EntityRef) -> bool + Send + Sync + 'static,
    max_dist: f32,
) -> OneShot {
    OneShot::new(
        "SetEntityLookTarget",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(MemoryValue::NearestVisible(nv)) =
                brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
            else {
                return false;
            };
            let found = nv.find_closest(env.world, |e| {
                filter(&*brain, &*mob, e) && mob.distance_to_sqr_ref(e) <= (max_dist * max_dist) as f64
            });
            let Some(e) = found else { return false };
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
            true
        },
    )
}

/// `RandomStroll.stroll(speedModifier)` — `RandomStroll`.
pub fn random_stroll(speed: f32) -> OneShot {
    OneShot::new(
        "RandomStroll",
        vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
        move |brain, mob, env, _| {
            let pos = crate::util::LandRandomPos::get_pos(mob, env.world, env.rng, 10, 7);
            brain.set_or_erase(
                MemoryModuleType::WalkTarget,
                pos.map(|p| {
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget {
                            pos: p,
                            block_pos: BlockPos::new(
                                crate::mth::floor_f64(p.x),
                                crate::mth::floor_f64(p.y),
                                crate::mth::floor_f64(p.z),
                            ),
                            entity_id: None,
                        },
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    })
                }),
            );
            true
        },
    )
}

/// `RandomStroll.stroll(speedModifier, maxHorizontalDistance,
/// maxVerticalDistance)` — `RandomStroll`.
pub fn random_stroll_within(speed: f32, max_horizontal: i32, max_vertical: i32) -> OneShot {
    OneShot::new(
        "RandomStroll",
        vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
        move |brain, mob, env, _| {
            let pos = crate::util::LandRandomPos::get_pos(mob, env.world, env.rng, max_horizontal, max_vertical);
            brain.set_or_erase(
                MemoryModuleType::WalkTarget,
                pos.map(|p| {
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget {
                            pos: p,
                            block_pos: BlockPos::new(
                                crate::mth::floor_f64(p.x),
                                crate::mth::floor_f64(p.y),
                                crate::mth::floor_f64(p.z),
                            ),
                            entity_id: None,
                        },
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    })
                }),
            );
            true
        },
    )
}

/// `EraseMemoryIf` — `EraseMemoryIf`.
pub type BrainBodyPred = fn(&Brain, &PathMob, &dyn MobWorld) -> bool;

pub fn erase_memory_if(pred: BrainBodyPred, ty: MemoryModuleType) -> OneShot {
    OneShot::new("EraseMemoryIf", vec![(ty, MemoryStatus::ValuePresent)], move |brain, mob, env, _| {
        if pred(brain, mob, env.world) {
            brain.erase(ty);
            true
        } else {
            false
        }
    })
}

/// `CopyMemoryWithExpiry` — `CopyMemoryWithExpiry`.
pub fn copy_memory_with_expiry_if(
    pred: BrainBodyPred,
    src: MemoryModuleType,
    dst: MemoryModuleType,
    ttl_min: i32,
    ttl_max: i32,
) -> OneShot {
    OneShot::new(
        "CopyMemoryWithExpiry",
        vec![
            (src, MemoryStatus::ValuePresent),
            (dst, MemoryStatus::ValueAbsent),
        ],
        move |brain, mob, env, _| {
            if !pred(brain, mob, env.world) {
                return false;
            }
            let Some(v) = brain.get(src).cloned() else {
                return false;
            };
            let ttl = uniform_int(env.rng, ttl_min, ttl_max) as i64;
            brain.set_with_expiry(dst, v, ttl);
            true
        },
    )
}

/// `BecomePassiveIfMemoryPresent` — `BecomePassiveIfMemoryPresent`.
pub fn become_passive_if_memory_present(pacifying: MemoryModuleType, duration: i32) -> OneShot {
    OneShot::new(
        "BecomePassiveIfMemoryPresent",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::Registered),
            (MemoryModuleType::Pacified, MemoryStatus::ValueAbsent),
            (pacifying, MemoryStatus::ValuePresent),
        ],
        move |brain, _, _, _| {
            brain.set_with_expiry(MemoryModuleType::Pacified, MemoryValue::Bool(true), duration as i64);
            brain.erase(MemoryModuleType::AttackTarget);
            true
        },
    )
}

/// `SetWalkTargetFromAttackTargetIfTargetOutOfReach` —.
pub fn set_walk_target_from_attack_target(speed: f32) -> OneShot {
    OneShot::new(
        "SetWalkTargetFromAttackTargetIfTargetOutOfReach",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
                return false;
            };
            let Some(target) = env.entity(id) else { return false };
            if entity_is_visible(brain, id) && is_within_attack_range(mob, &target, 1) {
                brain.erase(MemoryModuleType::WalkTarget);
            } else {
                brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&target)));
                brain.set(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget::entity_walk(&target),
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    }),
                );
            }
            true
        },
    )
}

/// `SetWalkTargetAwayFrom.entity(memory, speed, distance, interrupt)` —
/// `SetWalkTargetAwayFrom`.
pub fn set_walk_target_away_from_entity(
    mem: MemoryModuleType,
    speed: f32,
    desired_distance: i32,
    interrupt_current_walk: bool,
) -> OneShot {
    OneShot::new(
        "SetWalkTargetAwayFrom",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let current = match brain.get(MemoryModuleType::WalkTarget) {
                Some(MemoryValue::WalkTarget(w)) => Some(w.clone()),
                _ => None,
            };
            if current.is_some() && !interrupt_current_walk {
                return false;
            }
            let Some(id) = brain.get_entity(mem) else { return false };
            let Some(avoid) = env.entity(id) else { return false };
            walk_away_from(brain, mob, env, avoid.pos, speed, desired_distance, current.as_ref())
        },
    )
}

/// `SetWalkTargetAwayFrom.pos` — `SetWalkTargetAwayFrom`.
pub fn set_walk_target_away_from_pos(
    mem: MemoryModuleType,
    speed: f32,
    desired_distance: i32,
    interrupt_current_walk: bool,
) -> OneShot {
    OneShot::new(
        "SetWalkTargetAwayFrom",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let current = match brain.get(MemoryModuleType::WalkTarget) {
                Some(MemoryValue::WalkTarget(w)) => Some(w.clone()),
                _ => None,
            };
            if current.is_some() && !interrupt_current_walk {
                return false;
            }
            let Some(MemoryValue::BlockPos(p)) = brain.get(mem).cloned() else {
                return false;
            };
            let avoid = Vec3::new(p.x as f64 + 0.5, p.y as f64, p.z as f64 + 0.5);
            walk_away_from(brain, mob, env, avoid, speed, desired_distance, current.as_ref())
        },
    )
}

fn walk_away_from(
    brain: &mut Brain,
    mob: &mut PathMob,
    env: &mut BrainEnv<'_>,
    avoid: Vec3,
    speed: f32,
    desired_distance: i32,
    current: Option<&WalkTarget>,
) -> bool {
    let body_pos = Vec3::new(mob.pos.x, mob.pos.y, mob.pos.z);
    let dx = body_pos.x - avoid.x;
    let dy = body_pos.y - avoid.y;
    let dz = body_pos.z - avoid.z;
    if (dx * dx + dy * dy + dz * dz).sqrt() >= desired_distance as f64 {
        return false;
    }
    if let Some(w) = current {
        if w.speed_modifier == speed {
            let cd = Vec3::new(w.target.pos.x - body_pos.x, w.target.pos.y - body_pos.y, w.target.pos.z - body_pos.z);
            let ad = Vec3::new(avoid.x - body_pos.x, avoid.y - body_pos.y, avoid.z - body_pos.z);
            if cd.x * ad.x + cd.y * ad.y + cd.z * ad.z < 0.0 {
                return false;
            }
        }
    }
    let mut rng_ok = false;
    for _ in 0..10 {
        if let Some(dest) = crate::util::LandRandomPos::get_pos_away(mob, env.world, env.rng, 16, 7, avoid) {
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget {
                        pos: dest,
                        block_pos: BlockPos::new(
                            crate::mth::floor_f64(dest.x),
                            crate::mth::floor_f64(dest.y),
                            crate::mth::floor_f64(dest.z),
                        ),
                        entity_id: None,
                    },
                    speed_modifier: speed,
                    close_enough_dist: 0,
                }),
            );
            rng_ok = true;
            break;
        }
    }
    let _ = rng_ok;
    true
}

/// `GoToTargetLocation` — `GoToTargetLocation`.
pub fn go_to_target_location(loc: MemoryModuleType, close: i32, speed: f32) -> OneShot {
    OneShot::new(
        "GoToTargetLocation",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (loc, MemoryStatus::ValuePresent),
        ],
        move |brain, _, _, _| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(loc).cloned() else {
                return false;
            };
            if let Some(MemoryValue::WalkTarget(WalkTarget { target, .. })) =
                brain.get(MemoryModuleType::WalkTarget)
            {
                if target.entity_id.is_none() && target.block_pos == p {
                    return false;
                }
            }
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::block(p),
                    speed_modifier: speed,
                    close_enough_dist: close,
                }),
            );
            true
        },
    )
}

/// `SetWalkTargetFromBlockMemory.create(memoryType, speedModifier,
/// closeEnoughDist, tooFarDistance, tooLongUnreachableDuration)`
/// (`SetWalkTargetFromBlockMemory`). While `WALK_TARGET` is absent a
/// body farther than `too_far` (Manhattan) from the memory's block walks to a
/// random spot towards it (`DefaultRandomPos.getPosTowards(body, 15, 7, …, π/2)`,
/// ); a body within reach but farther than `close` walks to the block
/// itself. Giving up — 1000 failed spots, or a
/// `CANT_REACH_WALK_TARGET_SINCE` older than `unreachable` ticks — releases the
/// claim (`releasePoi`, applied server-side through
/// `AiAction::ReleasePoi`), erases the memory and restarts the unreachable clock
/// .
pub fn set_walk_target_from_block_memory(
    mem: MemoryModuleType,
    speed: f32,
    close: i32,
    too_far: i32,
    unreachable: i64,
) -> OneShot {
    OneShot::new(
        "SetWalkTargetFromBlockMemory",
        vec![
            (MemoryModuleType::CantReachWalkTargetSince, MemoryStatus::Registered),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, timestamp| {
            let Some(MemoryValue::BlockPos(target)) = brain.get(mem).cloned() else {
                return false;
            };
            let since = match brain.get(MemoryModuleType::CantReachWalkTargetSince) {
                Some(MemoryValue::Long(t)) => Some(*t),
                _ => None,
            };
            // `targetPos.dimension() == level.dimension()` always holds:
            // a port mob never leaves the level its memory was made in.
            if since.is_some_and(|t| timestamp - t > unreachable) {
                release_walk_claim(brain, env, mem, target, timestamp);
                return true;
            }
            let me = mob.block_position();
            if manhattan(target, me) > too_far {
                let towards = Vec3::new(target.x as f64 + 0.5, target.y as f64, target.z as f64 + 0.5);
                // `do { towards = getPosTowards(...) } while (towards == null ||
                // too far)`, giving up on the 1000th attempt.
                let mut tries = 0;
                let spot = loop {
                    let candidate = crate::util::DefaultRandomPos::get_pos_towards(
                        mob,
                        env.world,
                        env.rng,
                        15,
                        7,
                        towards,
                        std::f64::consts::FRAC_PI_2,
                    );
                    tries += 1;
                    if tries == 1000 {
                        break None;
                    }
                    if let Some(p) = candidate {
                        if manhattan(block_at(p), me) <= too_far {
                            break Some(p);
                        }
                    }
                };
                match spot {
                    Some(p) => brain.set(MemoryModuleType::WalkTarget, walk_to(LookTarget::position(p), speed, close)),
                    None => release_walk_claim(brain, env, mem, target, timestamp),
                }
            } else if manhattan(target, me) > close {
                brain.set(MemoryModuleType::WalkTarget, walk_to(LookTarget::block(target), speed, close));
            }
            true
        },
    )
}

/// `StrollToPoi.create(memoryType, speedModifier, closeEnoughDist,
/// maxDistanceFromPoi)` (`StrollToPoi`): while the body stands closer
/// than `max_distance` to the memory's block (`closerToCenterThan(body.position(),
/// …)`), walk to it, at most once per 80 game ticks.
pub fn stroll_to_poi(mem: MemoryModuleType, speed: f32, close: i32, max_distance: i32) -> OneShot {
    let next_ok_start = std::sync::atomic::AtomicI64::new(0);
    OneShot::new(
        "StrollToPoi",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, _env, timestamp| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(mem).cloned() else {
                return false;
            };
            if !block_center_closer_than(p, mob.pos, max_distance as f64) {
                return false;
            }
            if timestamp <= next_ok_start.load(std::sync::atomic::Ordering::Relaxed) {
                return true;
            }
            brain.set(MemoryModuleType::WalkTarget, walk_to(LookTarget::block(p), speed, close));
            next_ok_start.store(timestamp + 80, std::sync::atomic::Ordering::Relaxed);
            true
        },
    )
}

/// `body.releasePoi(memoryType); memory.erase(); cantReachSince.set(timestamp)`
/// (`SetWalkTargetFromBlockMemory`).
fn release_walk_claim(
    brain: &mut Brain,
    env: &mut BrainEnv<'_>,
    mem: MemoryModuleType,
    target: BlockPos,
    timestamp: i64,
) {
    env.actions.push(AiAction::ReleasePoi { memory: mem, pos: target });
    brain.erase(mem);
    brain.set(MemoryModuleType::CantReachWalkTargetSince, MemoryValue::Long(timestamp));
}

/// `WalkTarget(target, speedModifier, closeEnoughDist)` as a memory value.
pub fn walk_to(target: LookTarget, speed: f32, close: i32) -> MemoryValue {
    MemoryValue::WalkTarget(WalkTarget {
        target,
        speed_modifier: speed,
        close_enough_dist: close,
    })
}

/// `BlockPos.distManhattan` (`Vec3i`).
fn manhattan(a: BlockPos, b: BlockPos) -> i32 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs()
}

/// The block a position falls in (`BlockPos.containing`).
fn block_at(p: Vec3) -> BlockPos {
    BlockPos::new(crate::mth::floor_f64(p.x), crate::mth::floor_f64(p.y), crate::mth::floor_f64(p.z))
}

/// `Vec3i.closerToCenterThan(Position, distance)` (`Vec3i`): the
/// block centre to `body`, strictly closer than `distance`.
fn block_center_closer_than(pos: BlockPos, body: Vec3, distance: f64) -> bool {
    let dx = pos.x as f64 + 0.5 - body.x;
    let dy = pos.y as f64 + 0.5 - body.y;
    let dz = pos.z as f64 + 0.5 - body.z;
    dx * dx + dy * dy + dz * dz < distance * distance
}

/// `GoToWantedItem` — `GoToWantedItem`.
pub fn go_to_wanted_item(pred: BrainBodyPred, speed: f32, interrupt_ongoing_walk: bool, max_dist: i32) -> OneShot {
    OneShot::new(
        "GoToWantedItem",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (
                MemoryModuleType::WalkTarget,
                if interrupt_ongoing_walk {
                    MemoryStatus::Registered
                } else {
                    MemoryStatus::ValueAbsent
                },
            ),
            (MemoryModuleType::NearestVisibleWantedItem, MemoryStatus::ValuePresent),
            (MemoryModuleType::ItemPickupCooldownTicks, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            if brain.has_memory(MemoryModuleType::ItemPickupCooldownTicks) {
                return false;
            }
            if !pred(brain, mob, env.world) {
                return false;
            }
            let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleWantedItem) else {
                return false;
            };
            let Some(item) = env.entity(id) else { return false };
            if mob.distance_to_sqr_ref(&item) > (max_dist * max_dist) as f64 {
                return false;
            }
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&item)));
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&item),
                    speed_modifier: speed,
                    close_enough_dist: 0,
                }),
            );
            true
        },
    )
}

/// `BabyFollowAdult` — `BabyFollowAdult`.
pub fn baby_follow_adult(range_min: i32, range_max: i32, speed: f32) -> OneShot {
    OneShot::new(
        "BabyFollowAdult",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestVisibleAdult, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::NearestVisibleAdult) else {
                return false;
            };
            let Some(adult) = env.entity(id) else {
                brain.erase(MemoryModuleType::NearestVisibleAdult);
                return false;
            };
            if mob.distance_to_sqr_ref(&adult) < 25.0 {
                return false;
            }
            let close = uniform_int(env.rng, range_min, range_max) - 1;
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&adult)));
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&adult),
                    speed_modifier: speed,
                    close_enough_dist: close,
                }),
            );
            true
        },
    )
}

/// `BackUpIfTooClose` — `BackUpIfTooClose`.
pub fn back_up_if_too_close(too_close_distance: i32, strafe_speed: f32) -> OneShot {
    OneShot::new(
        "BackUpIfTooClose",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
                return false;
            };
            let Some(target) = env.entity(id) else { return false };
            if mob.distance_to_sqr_ref(&target) < (too_close_distance * too_close_distance) as f64
                && entity_is_visible(brain, id)
            {
                brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&target)));
                env.controls.move_control.strafe(-strafe_speed, 0.0);
                // Keep body yaw aligned with head yaw while backing up so the
                // mob strafes away from the target and body rotation does not
                // fight the head look direction.
                mob.y_rot = crate::mth::rotate_if_necessary(mob.y_rot, mob.y_head_rot, 0.0);
                true
            } else {
                false
            }
        },
    )
}

/// `StopBeingAngryIfTargetDead` — `StopBeingAngryIfTargetDead`.
pub fn stop_being_angry_if_target_dead() -> OneShot {
    OneShot::new(
        "StopBeingAngryIfTargetDead",
        vec![(MemoryModuleType::AngryAt, MemoryStatus::ValuePresent)],
        |brain, _, env, _| {
            if let Some(id) = brain.get_entity(MemoryModuleType::AngryAt) {
                match env.entity(id) {
                    Some(e) if e.is_alive => {}
                    _ => brain.erase(MemoryModuleType::AngryAt),
                }
            }
            true
        },
    )
}

/// `SetLookAndInteract` — `SetLookAndInteract`.
pub fn set_look_and_interact(kind: &'static str, interaction_range: i32) -> OneShot {
    OneShot::new(
        "SetLookAndInteract",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::InteractionTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            let Some(MemoryValue::NearestVisible(nv)) =
                brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
            else {
                return false;
            };
            let range_sqr = (interaction_range * interaction_range) as f64;
            let found = nv.find_closest(env.world, |e| {
                e.type_name == kind && mob.distance_to_sqr_ref(e) <= range_sqr
            });
            let Some(e) = found else { return false };
            brain.set_with_expiry(MemoryModuleType::InteractionTarget, MemoryValue::Entity(e.id), 60);
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
            true
        },
    )
}

/// `InteractWith.of(type, dist, INTERACTION_TARGET, speed, closeEnough)` —
/// `InteractWith`: walk to + look at the interaction target.
pub fn interact_with(kind: &'static str, dist: i32, speed: f32, close: i32) -> OneShot {
    OneShot::new(
        "InteractWith",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::InteractionTarget, MemoryStatus::Registered),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, _| {
            if let Some(id) = brain.get_entity(MemoryModuleType::InteractionTarget) {
                match env.entity(id) {
                    Some(e) if e.type_name == kind && mob.distance_to_sqr_ref(&e) <= ((dist * dist) as f64) => {
                        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
                        brain.set(
                            MemoryModuleType::WalkTarget,
                            MemoryValue::WalkTarget(WalkTarget {
                                target: LookTarget::entity_walk(&e),
                                speed_modifier: speed,
                                close_enough_dist: close,
                            }),
                        );
                        return true;
                    }
                    Some(e) if e.type_name != kind => {
                        return false;
                    }
                    _ => {
                        brain.erase(MemoryModuleType::InteractionTarget);
                        return false;
                    }
                }
            }
            let Some(MemoryValue::NearestVisible(nv)) =
                brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
            else {
                return false;
            };
            let found = nv.find_closest(env.world, |e| {
                e.type_name == kind && mob.distance_to_sqr_ref(e) <= ((dist * dist) as f64)
            });
            let Some(e) = found else { return false };
            brain.set(MemoryModuleType::InteractionTarget, MemoryValue::Entity(e.id));
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&e),
                    speed_modifier: speed,
                    close_enough_dist: close,
                }),
            );
            true
        },
    )
}

/// `StartCelebratingIfTargetDead` — `StartCelebratingIfTargetDead`.
pub fn start_celebrating_if_target_dead(
    celebrate_duration: i32,
    dance: fn(&PathMob, &EntityRef, &dyn MobWorld) -> bool,
) -> OneShot {
    OneShot::new(
        "StartCelebratingIfTargetDead",
        vec![
            (MemoryModuleType::AttackTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::AngryAt, MemoryStatus::Registered),
            (MemoryModuleType::CelebrateLocation, MemoryStatus::ValueAbsent),
            (MemoryModuleType::Dancing, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::AttackTarget) else {
                return false;
            };
            let dead = match env.entity(id) {
                Some(e) => !e.is_alive,
                None => true,
            };
            if !dead {
                return false;
            }
            let target = env.entity(id);
            if let Some(t) = &target {
                if dance(mob, t, env.world) {
                    brain.set_with_expiry(
                        MemoryModuleType::Dancing,
                        MemoryValue::Bool(true),
                        celebrate_duration as i64,
                    );
                }
                brain.set_with_expiry(
                    MemoryModuleType::CelebrateLocation,
                    MemoryValue::BlockPos(t.block_pos()),
                    celebrate_duration as i64,
                );
            }
            // `forgive_dead_players` defaults true in the port.
            brain.erase(MemoryModuleType::AttackTarget);
            brain.erase(MemoryModuleType::AngryAt);
            true
        },
    )
}

/// `SetEntityLookTargetSometimes` — `SetEntityLookTargetSometimes`.
/// Stateful ticker (`Ticker.tickDownAndCheck`).
pub struct SetEntityLookTargetSometimes {
    status: BehaviorStatus,
    ticks_until_next_start: i32,
    interval_min: i32,
    interval_max: i32,
    max_dist: f32,
}

impl SetEntityLookTargetSometimes {
    pub fn new(max_dist: f32, interval_min: i32, interval_max: i32) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            ticks_until_next_start: 0,
            interval_min,
            interval_max,
            max_dist,
        }
    }

    /// `Ticker.tickDownAndCheck` — `SetEntityLookTargetSometimes`.
    fn tick_down_and_check(&mut self, rng: &mut dyn RandomSource) -> bool {
        if self.ticks_until_next_start == 0 {
            self.ticks_until_next_start = uniform_int(rng, self.interval_min, self.interval_max) - 1;
            false
        } else {
            self.ticks_until_next_start -= 1;
            self.ticks_until_next_start == 0
        }
    }
}

impl BehaviorControl for SetEntityLookTargetSometimes {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![
            MemoryModuleType::LookTarget,
            MemoryModuleType::NearestVisibleLivingEntities,
        ]
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) -> bool {
        if brain.has_memory(MemoryModuleType::LookTarget) {
            return false;
        }
        let Some(e) = find_look_target(brain, mob, env.world, self.max_dist) else {
            return false;
        };
        if !self.tick_down_and_check(env.rng) {
            return false;
        }
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&e)));
        self.status = BehaviorStatus::Running;
        true
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.do_stop(brain, mob, env, timestamp);
    }
    fn do_stop(&mut self, _brain: &mut Brain, _mob: &mut PathMob, _env: &mut BrainEnv<'_>, _timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
    }
    fn debug_string(&self) -> &'static str {
        "SetEntityLookTargetSometimes"
    }
}

fn find_look_target(brain: &Brain, mob: &PathMob, world: &dyn MobWorld, max_dist: f32) -> Option<EntityRef> {
    let Some(MemoryValue::NearestVisible(nv)) =
        brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
    else {
        return None;
    };
    let max_sqr = (max_dist * max_dist) as f64;
    nv.find_closest(world, |e| mob.distance_to_sqr_ref(e) <= max_sqr)
}

/// `RunOne` — `RunOne` over `GateBehavior` RUN_ONE/SHUFFLED.
/// `entry` is the `GateBehavior.entryCondition` (`GateBehavior`);
/// empty for an ungated `RunOne`.
pub struct RunOne {
    status: BehaviorStatus,
    entry: Vec<(MemoryModuleType, MemoryStatus)>,
    pub children: Vec<(Box<dyn BehaviorControl>, i32)>,
}

impl RunOne {
    pub fn new(children: Vec<(Box<dyn BehaviorControl>, i32)>) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            entry: Vec::new(),
            children,
        }
    }

    /// `new RunOne(entryCondition, weightedBehaviors)` (`RunOne`).
    pub fn gated(
        entry: Vec<(MemoryModuleType, MemoryStatus)>,
        children: Vec<(Box<dyn BehaviorControl>, i32)>,
    ) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            entry,
            children,
        }
    }
}

impl BehaviorControl for RunOne {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        let mut out: Vec<MemoryModuleType> = self.entry.iter().map(|(t, _)| *t).collect();
        for (c, _) in &self.children {
            for m in c.required_memories() {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        out
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        // `GateBehavior.tryStart` (`GateBehavior`): the entry
        // condition gates the group before the shuffle.
        if !self.entry.iter().all(|(t, s)| brain.check_memory(*t, *s)) {
            return false;
        }
        // `ShufflingList.shuffle` — a weighted shuffle: repeatedly draw an
        // index proportional to the remaining weights.
        let mut order: Vec<usize> = Vec::with_capacity(self.children.len());
        let mut weights: Vec<i32> = self.children.iter().map(|(_, w)| (*w).max(1)).collect();
        while order.len() < self.children.len() {
            let total: i32 = weights.iter().sum();
            let mut roll = env.rng.next_int(total.max(1));
            let mut pick = 0;
            for (i, w) in weights.iter().enumerate() {
                if *w <= 0 {
                    continue;
                }
                if roll < *w {
                    pick = i;
                    break;
                }
                roll -= *w;
            }
            weights[pick] = 0;
            order.push(pick);
        }
        for &i in &order {
            let (child, _) = &mut self.children[i];
            if child.status() == BehaviorStatus::Stopped && child.try_start(brain, mob, env, timestamp) {
                self.status = BehaviorStatus::Running;
                return true;
            }
        }
        false
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        for (child, _) in &mut self.children {
            if child.status() == BehaviorStatus::Running {
                child.tick_or_stop(brain, mob, env, timestamp);
            }
        }
        if !self.children.iter().any(|(c, _)| c.status() == BehaviorStatus::Running) {
            self.status = BehaviorStatus::Stopped;
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        for (child, _) in &mut self.children {
            if child.status() == BehaviorStatus::Running {
                child.do_stop(brain, mob, env, timestamp);
            }
        }
    }
    fn debug_string(&self) -> &'static str {
        "RunOne"
    }
}

/// `GateBehavior.OrderPolicy` (`GateBehavior`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateOrder {
    /// `ORDERED`: children are tried in declaration order.
    Ordered,
    /// `SHUFFLED`: a weighted shuffle per start (`ShufflingList.shuffle`).
    Shuffled,
}

/// `GateBehavior.RunningPolicy` (`GateBehavior`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateRunning {
    /// `RUN_ONE`: the first stopped child that starts runs.
    RunOne,
    /// `TRY_ALL`: every stopped child is tried, in order.
    TryAll,
}

/// `GateBehavior` — `GateBehavior`: a weighted group behind an entry
/// condition (`tryStart`). The group is `RUNNING` as soon as the entry
/// gate passes; it stops once none of its children is still running
/// (`tickOrStop`), and `doStop` erases the exit memories.
pub struct GateBehavior {
    status: BehaviorStatus,
    entry: Vec<(MemoryModuleType, MemoryStatus)>,
    exit_erased: Vec<MemoryModuleType>,
    order: GateOrder,
    running: GateRunning,
    pub children: Vec<(Box<dyn BehaviorControl>, i32)>,
}

impl GateBehavior {
    pub fn new(
        entry: Vec<(MemoryModuleType, MemoryStatus)>,
        exit_erased: Vec<MemoryModuleType>,
        order: GateOrder,
        running: GateRunning,
        children: Vec<(Box<dyn BehaviorControl>, i32)>,
    ) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            entry,
            exit_erased,
            order,
            running,
            children,
        }
    }
}

impl BehaviorControl for GateBehavior {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        let mut out: Vec<MemoryModuleType> = self.entry.iter().map(|(t, _)| *t).collect();
        for (c, _) in &self.children {
            for m in c.required_memories() {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        out
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !self.entry.iter().all(|(t, s)| brain.check_memory(*t, *s)) {
            return false;
        }
        self.status = BehaviorStatus::Running;
        let mut order: Vec<usize> = (0..self.children.len()).collect();
        if self.order == GateOrder::Shuffled {
            // `ShufflingList.shuffle`: a weighted draw without replacement.
            let mut weights: Vec<i32> = self.children.iter().map(|(_, w)| (*w).max(1)).collect();
            order.clear();
            while order.len() < self.children.len() {
                let total: i32 = weights.iter().sum();
                let mut roll = env.rng.next_int(total.max(1));
                let mut pick = 0;
                for (i, w) in weights.iter().enumerate() {
                    if *w <= 0 {
                        continue;
                    }
                    if roll < *w {
                        pick = i;
                        break;
                    }
                    roll -= *w;
                }
                weights[pick] = 0;
                order.push(pick);
            }
        }
        match self.running {
            GateRunning::RunOne => {
                for &i in &order {
                    let (child, _) = &mut self.children[i];
                    if child.status() == BehaviorStatus::Stopped && child.try_start(brain, mob, env, timestamp) {
                        break;
                    }
                }
            }
            GateRunning::TryAll => {
                for &i in &order {
                    let (child, _) = &mut self.children[i];
                    if child.status() == BehaviorStatus::Stopped {
                        child.try_start(brain, mob, env, timestamp);
                    }
                }
            }
        }
        true
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        for (child, _) in &mut self.children {
            if child.status() == BehaviorStatus::Running {
                child.tick_or_stop(brain, mob, env, timestamp);
            }
        }
        if !self.children.iter().any(|(c, _)| c.status() == BehaviorStatus::Running) {
            self.do_stop(brain, mob, env, timestamp);
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        for (child, _) in &mut self.children {
            if child.status() == BehaviorStatus::Running {
                child.do_stop(brain, mob, env, timestamp);
            }
        }
        for m in &self.exit_erased {
            brain.erase(*m);
        }
    }
    fn debug_string(&self) -> &'static str {
        "GateBehavior"
    }
}

/// `BehaviorBuilder.triggerIf(predicate, behavior)` — gates a behavior.
pub struct TriggerIf {
    status: BehaviorStatus,
    pred: fn(&Brain, &PathMob, &dyn MobWorld) -> bool,
    inner: Box<dyn BehaviorControl>,
}

impl TriggerIf {
    pub fn new(pred: fn(&Brain, &PathMob, &dyn MobWorld) -> bool, inner: Box<dyn BehaviorControl>) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            pred,
            inner,
        }
    }
}

impl BehaviorControl for TriggerIf {
    fn status(&self) -> BehaviorStatus {
        if self.status == BehaviorStatus::Running && self.inner.status() != BehaviorStatus::Running {
            return BehaviorStatus::Stopped;
        }
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        self.inner.required_memories()
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !(self.pred)(brain, mob, env.world) {
            return false;
        }
        if self.inner.try_start(brain, mob, env, timestamp) {
            self.status = BehaviorStatus::Running;
            true
        } else {
            false
        }
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.inner.tick_or_stop(brain, mob, env, timestamp);
        if self.inner.status() != BehaviorStatus::Running {
            self.status = BehaviorStatus::Stopped;
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        self.inner.do_stop(brain, mob, env, timestamp);
    }
    fn debug_string(&self) -> &'static str {
        "TriggerIf"
    }
}

/// `InteractWithDoor.create()` — `InteractWithDoor`.
pub fn interact_with_door() -> InteractWithDoor {
    InteractWithDoor::new()
}

/// `InteractWithDoor` (`InteractWithDoor`): while the mob walks a path, the door
/// on the node it is leaving or entering is opened and remembered in `DOORS_TO_CLOSE`, and the
/// remembered doors close once the mob has passed through (or left them behind).
pub struct InteractWithDoor {
    status: BehaviorStatus,
    state: InteractWithDoorState,
}

impl InteractWithDoor {
    pub fn new() -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            state: InteractWithDoorState::default(),
        }
    }
}

impl Default for InteractWithDoor {
    fn default() -> Self {
        Self::new()
    }
}

/// What `InteractWithDoor` keeps between ticks (`lastCheckedNode`, `remainingCooldown`,
/// `InteractWithDoor`). A mob without a brain (copper golem) keeps one of these too.
///
/// Vanilla keys `lastCheckedNode` by the `Node` object; the path nodes are values here, so the
/// key is the node's index in the path plus its block position (identical for one path).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InteractWithDoorState {
    pub last_checked_node: Option<(usize, BlockPos)>,
    pub remaining_cooldown: i32,
}

/// `DoorBlock` instance check (`s.getBlock() instanceof DoorBlock`): every door block's id ends
/// in `_door`; trapdoors and gates do not.
pub fn is_door_block(state: mc_data::block::BlockState) -> bool {
    state.block().name().ends_with("_door")
}

/// `DoorBlock.isOpen` — the `open` property.
fn door_is_open(state: mc_data::block::BlockState) -> bool {
    state.property("open") == Some("true")
}

/// `#minecraft:mob_interactable_doors` with the `DoorBlock` check (`InteractWithDoor`).
fn is_mob_interactable_door(state: mc_data::block::BlockState) -> bool {
    state.is_in_tag("minecraft:mob_interactable_doors") && is_door_block(state)
}

/// `InteractWithDoor.isMobComingThroughDoor` (`InteractWithDoor`): the other mob's
/// path is active and runs through the door.
fn mob_coming_through_door<W: DoorWorld + ?Sized>(world: &W, id: i32, door: BlockPos) -> bool {
    let Some((moving_from, moving_to)) = world.door_walker_path(id) else {
        return false;
    };
    match moving_from {
        None => false,
        Some(from) => door == from || door == moving_to,
    }
}

/// `InteractWithDoor.areOtherMobsComingThroughDoor` (`InteractWithDoor`): a mob of
/// the body's type within 2 blocks of the door, on a path through it.
fn other_mobs_coming_through_door<W: DoorWorld + ?Sized>(
    world: &W,
    body_type: u16,
    door: BlockPos,
    nearest: Option<&[i32]>,
) -> bool {
    let Some(ids) = nearest else {
        return false;
    };
    ids.iter().any(|&id| {
        world.door_entity(id).is_some_and(|(type_id, pos)| {
            type_id == body_type
                && closer_to_center_than(door, pos, 2.0)
                && mob_coming_through_door(world, id, door)
        })
    })
}

/// `BlockPos.closerToCenterThan(Position, d)`: the block centre within `d` of `pos`.
pub(crate) fn closer_to_center_than(block: BlockPos, pos: Vec3, d: f64) -> bool {
    let dx = block.x as f64 + 0.5 - pos.x;
    let dy = block.y as f64 + 0.5 - pos.y;
    let dz = block.z as f64 + 0.5 - pos.z;
    dx * dx + dy * dy + dz * dz < d * d
}

/// The world a door closing reads: blocks, the level's dimension key, the entities the
/// `NEAREST_LIVING_ENTITIES` memory names, and their active paths. `MobWorld` implements it
/// (the brain's view); a server caller that has no `MobWorld` implements it directly.
pub trait DoorWorld: mc_physics::BlockGetter {
    /// `Level.dimension()` as the `GlobalPos` key.
    fn door_dimension(&self) -> u8;
    /// `(EntityType id, position)` of a live entity (`Entity.getType()`, `Entity.position()`).
    fn door_entity(&self, id: i32) -> Option<(u16, Vec3)>;
    /// `(previous node, next node)` of a mob's active path that is not done (`InteractWithDoor`).
    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)>;
}

impl<W: MobWorld + ?Sized> DoorWorld for W {
    fn door_dimension(&self) -> u8 {
        MobWorld::dimension_key(self)
    }
    fn door_entity(&self, id: i32) -> Option<(u16, Vec3)> {
        self.entity_ref(id).map(|e| (e.type_id, e.pos))
    }
    fn door_walker_path(&self, id: i32) -> Option<(Option<BlockPos>, BlockPos)> {
        MobWorld::door_walker_path(self, id)
    }
}

/// The body that closes doors: its feet position and entity type (`InteractWithDoor`).
pub struct DoorBody {
    pub feet: Vec3,
    pub type_id: u16,
}

/// `InteractWithDoor.closeDoorsThatIHaveOpenedOrPassedThrough` (`InteractWithDoor`).
/// Every remembered door the body has neither just entered nor is about to enter is considered:
/// it is forgotten, and closed (an `AiAction::SetDoorOpen { open: false }`) when it is still an
/// open mob-interactable door within 3 blocks, and no other mob is coming through it. `from` and
/// `to` are the path's previous and next nodes (`None` for `SleepInBed`).
pub fn close_doors_that_i_have_opened_or_passed_through<W: DoorWorld + ?Sized>(
    world: &W,
    body: &DoorBody,
    dimension: u8,
    from: Option<BlockPos>,
    to: Option<BlockPos>,
    doors: &mut Vec<GlobalPos>,
    nearest: Option<&[i32]>,
    actions: &mut Vec<AiAction>,
) {
    doors.retain(|door| {
        let pos = door.pos;
        if from == Some(pos) || to == Some(pos) {
            return true;
        }
        // `isDoorTooFarAway`: another dimension, or 3 blocks or more from the body.
        if door.dimension != dimension || !closer_to_center_than(pos, body.feet, 3.0) {
            return false;
        }
        let state = world.block_state(pos);
        if !is_mob_interactable_door(state) || !door_is_open(state) {
            return false;
        }
        if !other_mobs_coming_through_door(world, body.type_id, pos, nearest) {
            actions.push(AiAction::SetDoorOpen { pos, open: false });
        }
        false
    });
}

/// One tick of `InteractWithDoor`'s trigger over `path` (`InteractWithDoor`). `doors`
/// is the `DOORS_TO_CLOSE` memory (`None` when absent). Returns whether the behaviour ran.
pub fn interact_with_door_tick<W: DoorWorld + ?Sized>(
    state: &mut InteractWithDoorState,
    world: &W,
    body: &DoorBody,
    path: &Path,
    doors: &mut Option<Vec<GlobalPos>>,
    nearest: Option<&[i32]>,
    actions: &mut Vec<AiAction>,
) -> bool {
    // `!path.notStarted() && !path.isDone()`.
    if path.next_node_index() == 0 || path.is_done() {
        return false;
    }
    let next_index = path.next_node_index();
    let next_pos = path.node_pos(next_index);
    if state.last_checked_node == Some((next_index, next_pos)) {
        state.remaining_cooldown = 20;
    } else {
        state.remaining_cooldown -= 1;
        if state.remaining_cooldown > 0 {
            return false;
        }
    }
    state.last_checked_node = Some((next_index, next_pos));
    let from_pos = path.node_pos(next_index - 1);
    let dimension = world.door_dimension();
    // `rememberDoorToClose`: the set is created on first use.
    let remember = |doors: &mut Option<Vec<GlobalPos>>, pos: BlockPos| {
        let door = GlobalPos { dimension, pos };
        match doors {
            Some(set) => {
                if !set.contains(&door) {
                    set.push(door);
                }
            }
            None => *doors = Some(vec![door]),
        }
    };
    let from_state = world.block_state(from_pos);
    if is_mob_interactable_door(from_state) {
        if !door_is_open(from_state) {
            actions.push(AiAction::SetDoorOpen { pos: from_pos, open: true });
        }
        remember(doors, from_pos);
    }
    let to_state = world.block_state(next_pos);
    if is_mob_interactable_door(to_state) && !door_is_open(to_state) {
        actions.push(AiAction::SetDoorOpen { pos: next_pos, open: true });
        remember(doors, next_pos);
    }
    if let Some(set) = doors.as_mut() {
        close_doors_that_i_have_opened_or_passed_through(
            world,
            body,
            dimension,
            Some(from_pos),
            Some(next_pos),
            set,
            nearest,
            actions,
        );
    }
    true
}

impl BehaviorControl for InteractWithDoor {
    fn status(&self) -> BehaviorStatus {
        self.status
    }

    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![
            MemoryModuleType::Path,
            MemoryModuleType::DoorsToClose,
            MemoryModuleType::NearestLivingEntities,
        ]
    }

    /// `InteractWithDoor.create`'s trigger.
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        _timestamp: i64,
    ) -> bool {
        if !brain.check_memory(MemoryModuleType::Path, MemoryStatus::ValuePresent)
            || !brain.check_memory(MemoryModuleType::DoorsToClose, MemoryStatus::Registered)
            || !brain.check_memory(MemoryModuleType::NearestLivingEntities, MemoryStatus::Registered)
        {
            return false;
        }
        let Some(MemoryValue::Path(path)) = brain.get(MemoryModuleType::Path).cloned() else {
            return false;
        };
        // `i.tryGet(doorsMemory)`: the memory's set, if any.
        let mut doors: Option<Vec<GlobalPos>> = match brain.get(MemoryModuleType::DoorsToClose) {
            Some(MemoryValue::GlobalPosSet(set)) => Some(set.clone()),
            _ => None,
        };
        let nearest: Option<Vec<i32>> = match brain.get(MemoryModuleType::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => Some(ids.clone()),
            _ => None,
        };
        let body = DoorBody { feet: mob.pos, type_id: mob.type_id };
        let ran = interact_with_door_tick(
            &mut self.state,
            env.world,
            &body,
            &path,
            &mut doors,
            nearest.as_deref(),
            env.actions,
        );
        if let Some(set) = doors {
            brain.set(MemoryModuleType::DoorsToClose, MemoryValue::GlobalPosSet(set));
        }
        if ran {
            self.status = BehaviorStatus::Running;
        }
        ran
    }

    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        self.do_stop(brain, mob, env, timestamp);
    }

    fn do_stop(&mut self, _brain: &mut Brain, _mob: &mut PathMob, _env: &mut BrainEnv<'_>, _timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
    }

    fn debug_string(&self) -> &'static str {
        "InteractWithDoor"
    }
}

/// `AnimalMakeLove` — `AnimalMakeLove`.
pub struct AnimalMakeLove {
    status: BehaviorStatus,
    partner_kind: &'static str,
    speed_modifier: f32,
    close_enough_distance: i32,
    spawn_child_at_time: i64,
    end_timestamp: i64,
}

impl AnimalMakeLove {
    pub fn new(partner_kind: &'static str, speed_modifier: f32, close_enough_distance: i32) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            partner_kind,
            speed_modifier,
            close_enough_distance,
            spawn_child_at_time: 0,
            end_timestamp: 0,
        }
    }

    fn find_partner(&self, brain: &Brain, mob: &PathMob, world: &dyn MobWorld) -> Option<EntityRef> {
        let Some(MemoryValue::NearestVisible(nv)) =
            brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
        else {
            return None;
        };
        nv.find_closest(world, |e| {
            e.type_name == self.partner_kind && e.is_alive && !e.is_panicking && !e.is_baby
                && mob.distance_to_sqr_ref(e) <= (mob.follow_range * mob.follow_range)
        })
    }
}

impl BehaviorControl for AnimalMakeLove {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![
            MemoryModuleType::NearestVisibleLivingEntities,
            MemoryModuleType::BreedTarget,
            MemoryModuleType::WalkTarget,
            MemoryModuleType::LookTarget,
            MemoryModuleType::IsPanicking,
        ]
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !brain.check_memory(MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent)
            || brain.check_memory(MemoryModuleType::BreedTarget, MemoryStatus::ValuePresent)
            || brain.check_memory(MemoryModuleType::IsPanicking, MemoryStatus::ValuePresent)
        {
            return false;
        }
        if !mob.is_in_love {
            return false;
        }
        let Some(partner) = self.find_partner(brain, mob, env.world) else {
            return false;
        };
        brain.set(MemoryModuleType::BreedTarget, MemoryValue::Entity(partner.id));
        // `BehaviorUtils.lockGazeAndWalkToEachOther` — both partners run the
        // behavior and find each other through their own sensor scan, so the
        // reciprocal memory lands on the partner's own next try_start tick.
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&partner)));
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget::entity_walk(&partner),
                speed_modifier: self.speed_modifier,
                close_enough_dist: self.close_enough_distance,
            }),
        );
        let duration = 60 + env.rng.next_int(50);
        self.spawn_child_at_time = timestamp + duration as i64;
        self.end_timestamp = timestamp + 110;
        self.status = BehaviorStatus::Running;
        true
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        let Some(id) = brain.get_entity(MemoryModuleType::BreedTarget) else {
            self.do_stop(brain, mob, env, timestamp);
            return;
        };
        let Some(partner) = env.entity(id) else {
            self.do_stop(brain, mob, env, timestamp);
            return;
        };
        if !partner.is_alive || !entity_is_visible(brain, id) || mob.is_panicking || partner.is_panicking
            || timestamp > self.end_timestamp
        {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&partner)));
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget::entity_walk(&partner),
                speed_modifier: self.speed_modifier,
                close_enough_dist: self.close_enough_distance,
            }),
        );
        if mob.distance_to_sqr_ref(&partner) < 9.0 && timestamp >= self.spawn_child_at_time {
            env.actions.push(AiAction::Breed { partner: id });
            brain.erase(MemoryModuleType::BreedTarget);
            self.do_stop(brain, mob, env, timestamp);
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, _mob: &mut PathMob, _env: &mut BrainEnv<'_>, _timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        brain.erase(MemoryModuleType::BreedTarget);
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::LookTarget);
        self.spawn_child_at_time = 0;
    }
    fn debug_string(&self) -> &'static str {
        "AnimalMakeLove"
    }
}

/// `MoveToTargetSink` — `MoveToTargetSink` (stateful: path + cooldown).
pub struct MoveToTargetSink {
    status: BehaviorStatus,
    end_timestamp: i64,
    min_duration: i32,
    max_duration: i32,
    remaining_cooldown: i32,
    path: Option<Path>,
    last_target_pos: Option<BlockPos>,
    speed_modifier: f32,
}

impl MoveToTargetSink {
    pub fn new(min: i32, max: i32) -> Self {
        Self {
            status: BehaviorStatus::Stopped,
            end_timestamp: 0,
            min_duration: min,
            max_duration: max,
            remaining_cooldown: 0,
            path: None,
            last_target_pos: None,
            speed_modifier: 0.0,
        }
    }

    fn reached_target(mob: &PathMob, wt: &WalkTarget, world: &dyn MobWorld) -> bool {
        // `MoveToTargetSink.reachedTarget`: the target's block centre
        // within `closeEnoughDist` of the body
        // (`closerToCenterThan(body.position(), closeEnoughDist)`), NOT
        // Manhattan block distance. At close 1 the two disagree for a
        // body standing in the neighbouring cell (Manhattan 1, centre
        // distance > 1): the Manhattan test erased the walk target
        // there, stranding `HarvestFarmland` (whose own reach gate is
        // the centre test) in the adjacent cell forever.
        let bp = look_target_block_pos(&wt.target, world);
        block_center_closer_than(bp, mob.pos, wt.close_enough_dist as f64)
    }

    fn is_spectator_target(wt: &WalkTarget, world: &dyn MobWorld) -> bool {
        match wt.target.entity_id {
            Some(id) => world.entity_ref(id).map(|e| e.is_spectator).unwrap_or(false),
            None => false,
        }
    }

    fn try_compute_path(
        &mut self,
        brain: &mut Brain,
        mob: &PathMob,
        env: &mut BrainEnv<'_>,
        wt: &WalkTarget,
        timestamp: i64,
    ) -> bool {
        let target_pos = look_target_block_pos(&wt.target, env.world);
        self.path = env.nav.create_path(env.world, mob, target_pos, 0);
        self.speed_modifier = wt.speed_modifier;
        if Self::reached_target(mob, wt, env.world) {
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
        } else {
            let can_reach = self.path.as_ref().map(|p| p.can_reach()).unwrap_or(false);
            if can_reach {
                brain.erase(MemoryModuleType::CantReachWalkTargetSince);
            } else if !brain.has_memory(MemoryModuleType::CantReachWalkTargetSince) {
                brain.set(MemoryModuleType::CantReachWalkTargetSince, MemoryValue::Long(timestamp));
            }
            if self.path.is_some() {
                return true;
            }
            let towards = Vec3::new(target_pos.x as f64 + 0.5, target_pos.y as f64, target_pos.z as f64 + 0.5);
            if let Some(partial) = crate::util::DefaultRandomPos::get_pos_towards(
                mob,
                env.world,
                env.rng,
                10,
                7,
                towards,
                std::f64::consts::FRAC_PI_2,
            ) {
                self.path = env.nav.create_path_xyz(env.world, mob, partial.x, partial.y, partial.z, 0);
                return self.path.is_some();
            }
        }
        false
    }
}

impl BehaviorControl for MoveToTargetSink {
    fn status(&self) -> BehaviorStatus {
        self.status
    }
    fn required_memories(&self) -> Vec<MemoryModuleType> {
        vec![
            MemoryModuleType::CantReachWalkTargetSince,
            MemoryModuleType::Path,
            MemoryModuleType::WalkTarget,
        ]
    }
    fn try_start(
        &mut self,
        brain: &mut Brain,
        mob: &mut PathMob,
        env: &mut BrainEnv<'_>,
        timestamp: i64,
    ) -> bool {
        if !brain.check_memory(MemoryModuleType::WalkTarget, MemoryStatus::ValuePresent)
            || brain.check_memory(MemoryModuleType::Path, MemoryStatus::ValuePresent)
        {
            return false;
        }
        if self.remaining_cooldown > 0 {
            self.remaining_cooldown -= 1;
            return false;
        }
        let Some(MemoryValue::WalkTarget(wt)) = brain.get(MemoryModuleType::WalkTarget).cloned() else {
            return false;
        };
        let reached = Self::reached_target(mob, &wt, env.world);
        if !reached && self.try_compute_path(brain, mob, env, &wt, timestamp) {
            self.last_target_pos = Some(look_target_block_pos(&wt.target, env.world));
            let span = (self.max_duration + 1 - self.min_duration).max(1);
            self.end_timestamp = timestamp + (self.min_duration + env.rng.next_int(span)) as i64;
            self.status = BehaviorStatus::Running;
            // `start`: PATH memory + navigation.moveTo(path, speed).
            let path = self.path.clone();
            brain.set_or_erase(MemoryModuleType::Path, path.clone().map(MemoryValue::Path));
            let speed = wt.speed_modifier as f64;
            env.nav.move_to(env.world, mob, path, speed);
            return true;
        }
        brain.erase(MemoryModuleType::WalkTarget);
        if reached {
            brain.erase(MemoryModuleType::CantReachWalkTargetSince);
        }
        false
    }
    fn tick_or_stop(&mut self, brain: &mut Brain, mob: &mut PathMob, env: &mut BrainEnv<'_>, timestamp: i64) {
        if timestamp > self.end_timestamp {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        let can_still = if self.path.is_some() && self.last_target_pos.is_some() {
            match brain.get(MemoryModuleType::WalkTarget).cloned() {
                Some(MemoryValue::WalkTarget(wt)) => {
                    let spectator = Self::is_spectator_target(&wt, env.world);
                    !env.nav.is_done() && !Self::reached_target(mob, &wt, env.world) && !spectator
                }
                _ => false,
            }
        } else {
            false
        };
        if !can_still {
            self.do_stop(brain, mob, env, timestamp);
            return;
        }
        // `tick`: recompute when the target moved >2 blocks from the last node.
        let new_path = env.nav.path.clone();
        if !same_path(&self.path, &new_path) {
            self.path = new_path;
            let p = self.path.clone();
            brain.set_or_erase(MemoryModuleType::Path, p.map(MemoryValue::Path));
        }
        if self.path.is_some() && self.last_target_pos.is_some() {
            if let Some(MemoryValue::WalkTarget(wt)) = brain.get(MemoryModuleType::WalkTarget).cloned() {
                let bp = look_target_block_pos(&wt.target, env.world);
                let last = self.last_target_pos.unwrap();
                // `BlockPos.distSqr` (`Vec3i`) is a `double`: squaring the `i32` deltas wrapped for a target
                // that moved 46341+ blocks on one axis, and the repath was skipped.
                let (dx, dy, dz) = (f64::from(bp.x) - f64::from(last.x), f64::from(bp.y) - f64::from(last.y), f64::from(bp.z) - f64::from(last.z));
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 > 4.0 {
                    let saved = self.path.take();
                    if self.try_compute_path(brain, mob, env, &wt, timestamp) {
                        self.last_target_pos = Some(bp);
                        let path = self.path.clone();
                        brain.set_or_erase(MemoryModuleType::Path, path.clone().map(MemoryValue::Path));
                        let speed = wt.speed_modifier as f64;
                        env.nav.move_to(env.world, mob, path, speed);
                    } else {
                        self.path = saved;
                    }
                }
            }
        }
    }
    fn do_stop(&mut self, brain: &mut Brain, _mob: &mut PathMob, env: &mut BrainEnv<'_>, _timestamp: i64) {
        self.status = BehaviorStatus::Stopped;
        let stuck = env.nav.is_stuck;
        if brain.has_memory(MemoryModuleType::WalkTarget) && stuck {
            self.remaining_cooldown = env.rng.next_int(40);
        }
        env.nav.stop();
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::Path);
        self.path = None;
    }
    fn debug_string(&self) -> &'static str {
        "MoveToTargetSink"
    }
}

fn same_path(a: &Option<Path>, b: &Option<Path>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
        (Some(a), Some(b)) => std::ptr::eq(a, b) || a.same_as(Some(b)),
    }
}
