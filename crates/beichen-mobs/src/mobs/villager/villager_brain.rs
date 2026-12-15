//! The villager brain — `Villager.BRAIN_PROVIDER` (`Villager`)
//! and the `VillagerGoalPackages` activity packages
//! (`VillagerGoalPackages`).
//!
//! Registered from `register_goals` (`mobs/mod.rs`); the brain ticks inside
//! `MobAi::server_ai_step` like every other brain mob. Activities:
//!
//! * `CORE` (`VillagerGoalPackages`): the look sink, the panic
//!   trigger (`VillagerPanicTrigger`), `ReactToBell`
//!   (`ReactToBell`) and the move sink.
//! * `REST`: `SetWalkTargetFromBlockMemory(HOME, …)` plus a
//!   brownian fallback while no home is claimed. `SleepInBed` and the HOME
//!   POI validation need `&mut Server` (bed block writes, the POI manager)
//!   and run in the per-tick extra (`villagers.rs`), the same split the
//!   job-site slice uses.
//! * `WORK` (adults): the job-site walk-back, the `StrollAroundPoi`
//!   and `StrollToPoi` RunOne, the look sinks and `GiveGiftToHero`.
//! * `MEET`: walk to the `MEETING_POINT` + the bell-stroll/
//!   socialize gate.
//! * `IDLE`: interact/stroll/look runs, the `VillagerMakeLove`
//!   walk (the birth itself is the server-side extra).
//! * `PLAY` for babies: stroll/tag/look.
//! * `PANIC`: `VillagerCalmDown` + the two
//!   `SetWalkTargetAwayFrom.entity` flee behaviors + the runaway stroll.
//! * `PRE_RAID`: `RingBell` + the meeting-point walk and
//!   `ResetRaidStatus`.
//! * `RAID`: the `MoveToSkySeeingSpot`/stroll gate while the
//!   raid is in victory, `CelebrateVillagersSurvivedRaid` (sound +
//!   fireworks), the raid-active hiding-place search and `ResetRaidStatus`.
//! * `HIDE`: `SetHiddenState(15, 3)` +
//!   `LocateHidingPlace(32, 1.25×, 2)` — the bell reaction.
//! * `CORE` also carries `SetRaidStatus` (`SetRaidStatus`), the
//!   1/20 scan that flips the default activity to `PRE_RAID`/`RAID`.
//! * `WORK`/`MEET`/`IDLE` carry `GiveGiftToHero(100)`
//!   (`GiveGiftToHero`).
//!
//! Characterised deviations (documented, not silent):
//! * `CelebrateVillagersSurvivedRaid.canStillUse` re-reads the nearby raid
//!   each tick (the port's `RaidView` is a value snapshot, not a live
//!   `Raid` reference); the predicate is the same `raid != null &&
//!   !raid.isStopped()`.
//! * `Swim(0.8)` is not registered: the port has no `Swim` behavior.
//! * `AcquirePoi`/`ValidateNearbyPoi`/`AssignProfessionFromJobSite`/
//!   `YieldJobSite`/`PoiCompetitorScan`/`ResetProfession` need the
//!   `PoiManager` (`&mut Server`) and run in `villagers.rs`
//!   (`acquire_potential_job_site`, `validate_pois`,
//!   `assign_profession_from_job_site`, `yield_job_site`,
//!   `poi_competitor_scan`, `reset_profession`).
//! * `InteractWithDoor` (Core, `VillagerGoalPackages`) is registered
//!   (`mc_ai::brain::interact_with_door`); the `DOORS_TO_CLOSE` memory it fills
//!   is closed again by `SleepInBed` (`villagers.rs`).
//! * `JumpOnBed` (Idle/Play) is omitted: bed jumping needs the
//!   jump-control path the port does not model for villagers.
//! * `WORK`: `WorkAtPoi` runs in `villagers.rs` outside the RunOne, so its
//!   weight-7 competition with the strolls is not modelled. Not ported:
//!   `StrollToPoiList(SECONDARY_JOB_SITE)` (no secondary-POI sensor).
//!   The farmer's `HarvestFarmland` and `WorkAtComposter` both run from the
//!   same WORK step in `villagers.rs` (`work_at_composter`).
//! * `UseBonemeal` (`UseBonemeal`, WORK weight 7, farmer only) IS ported:
//!   the 10-tick start gate with the 160-tick session lockout, the 3×3×3 crop
//!   pick (a `CropBlock` below max age, reservoir-sampled by
//!   `nextInt(++count) == 0`), the 80-tick work cycle, the 1.0-block reach,
//!   `BoneMealItem.growCrop` + level event 1505 and the 40-tick re-arm. The
//!   bone-meal stock is the villager's inventory (`UseBonemeal`): the
//!   start gate counts it, and the server takes one per grow through
//!   [`AiAction::GrowCropWithBonemeal`].

use mc_ai::action::AiAction;
use mc_ai::brain::{
    do_nothing, look_at_target_sink, move_to_target_sink,
    random_stroll_within, set_entity_look_target, set_walk_target_away_from_entity,
    set_walk_target_from_block_memory, set_walk_target_from_look_target, stroll_to_poi, walk_to,
    Activity, Behavior, BehaviorControl, Brain, BrainEnv, LookTarget, MemoryModuleType,
    MemoryStatus, MemoryValue, OneShot, RunOne, TriggerIf, WalkTarget,
};
use mc_data::item::Item;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use mc_ai::brain::Sensor;
use mc_ai::brain_sensing::{
    GolemSensor, HurtBySensor, NearestLivingEntitySensor, PlayerSensor, VillagerBabiesSensor,
    VillagerHostilesSensor,
};
use mc_ai::random::RandomSource;
use mc_ai::world::{EntityRef, MobWorld, PathMob};
use mc_data::math::{BlockPos, Vec3};
use mc_worldgen::mob_spawns::MobCategory;

use beichen_player::entity::living::{MobData, MobVariant};

// ---- constants (`VillagerGoalPackages`) -------------------------

/// `STROLL_SPEED_MODIFIER` (`VillagerGoalPackages`).
pub const STROLL_SPEED_MODIFIER: f32 = 0.4;
/// `INTERACT_WALKUP_DIST`.
const INTERACT_WALKUP_DIST: i32 = 2;
/// `INTERACT_SPEED_MODIFIER`.
const INTERACT_SPEED_MODIFIER: f32 = 0.5;

// ---- entity filters --------------------------------------------------------

fn is_villager(e: &EntityRef) -> bool {
    e.type_name == "minecraft:villager"
}

fn is_cat(e: &EntityRef) -> bool {
    e.type_name == "minecraft:cat"
}

fn is_player(e: &EntityRef) -> bool {
    e.is_player
}

// ---- brain construction ----------------------------------------------------

/// `Villager.BRAIN_PROVIDER` (`Villager`) — sensors and
/// activities. Babies take `PLAY` instead of the adults' `WORK` package; the
/// `WorkAtPoi` step itself is the server-side slice in `villagers.rs`.
pub fn make_brain(mob: &mut MobData) {
    let mut brain = Brain::new();
    brain.register_memory(MemoryModuleType::HeardBellTime);
    // `MemoryModuleType.SECONDARY_JOB_SITE` (`SecondaryPoiSensor`).
    brain.register_memory(MemoryModuleType::SecondaryJobSite);
    // `SensorType.NEAREST_LIVING_ENTITIES` / `NEAREST_PLAYERS` / `HURT_BY` /
    // `VILLAGER_HOSTILES` / `VILLAGER_BABIES` / `SECONDARY_POIS` /
    // `GOLEM_DETECTED` (`Villager`). `NEAREST_BED` needs the bed
    // POI scan the port keeps server-side.
    brain.add_sensor(Box::new(NearestLivingEntitySensor));
    brain.add_sensor(Box::new(PlayerSensor));
    brain.add_sensor(Box::new(HurtBySensor));
    brain.add_sensor(Box::new(VillagerHostilesSensor));
    brain.add_sensor(Box::new(VillagerBabiesSensor));
    brain.add_sensor(Box::new(GolemSensor));
    // `SensorType.SECONDARY_POIS` (`Villager`).
    brain.add_sensor(Box::new(SecondaryPoiSensor));
    add_core_activity(&mut brain);
    if mob.age < 0 {
        add_play_activity(&mut brain);
    } else {
        // `VillagerGoalPackages.addWorkActivities(brain, profession)`
        // : the weights of `HarvestFarmland`/`UseBonemeal` depend on
        // the profession at brain-build time (`refreshBrain` rebuilds it when
        // the profession changes, `Villager`).
        let farmer = matches!(&mob.variant, MobVariant::Villager { profession, .. }
            if profession == "minecraft:farmer");
        add_work_activity(&mut brain, farmer);
    }
    add_meet_activity(&mut brain);
    add_rest_activity(&mut brain);
    add_idle_activity(&mut brain);
    add_panic_activity(&mut brain);
    add_pre_raid_activity(&mut brain);
    add_raid_activity(&mut brain);
    add_hide_activity(&mut brain);
    mob.ai.brain = Some(brain);
}

/// `VillagerGoalPackages.getCorePackage`, the brain-side subset.
fn add_core_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Core,
        vec![
            // `Pair.of(0, InteractWithDoor.create())` (`VillagerGoalPackages`).
            (0, Box::new(mc_ai::brain::interact_with_door())),
            // `Pair.of(0, new LookAtTargetSink(45, 90))`.
            (0, Box::new(look_at_target_sink(45, 90))),
            // `Pair.of(0, new VillagerPanicTrigger())`.
            (0, villager_panic_trigger()),
            // `Pair.of(0, ReactToBell.create())`.
            (0, react_to_bell()),
            // `Pair.of(0, SetRaidStatus.create())`.
            (0, set_raid_status()),
            // `Pair.of(1, new MoveToTargetSink())`.
            (1, move_to_target_sink(150, 250)),
            // `Pair.of(3, new LookAndFollowTradingPlayerSink(speedModifier))`.
            (3, Box::new(look_and_follow_trading_player(0.5))),
            // `Pair.of(7, new GoToPotentialJobSite(speedModifier))`
            // (`VillagerGoalPackages`): the recurring walk back to the
            // claimed-but-not-yet-assigned job site. Without it the claim
            // walk is a single walk target that any competing behaviour
            // (an IDLE stroll, a REST walk home) can overwrite, stranding
            // the claim until the villager happens within claim distance
            // again.
            (7, Box::new(go_to_potential_job_site())),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `GoToPotentialJobSite` (`GoToPotentialJobSite`) — CORE moment 7
/// (`VillagerGoalPackages`): `SetWalkTargetFromBlockMemory` over
/// `POTENTIAL_JOB_SITE` (close 2, too-far 100, unreachable 1200, after
/// which the claim is released through `AiAction::ReleasePoi`).
fn go_to_potential_job_site() -> OneShot {
    set_walk_target_from_block_memory(MemoryModuleType::PotentialJobSite, 0.5, 2, 100, 1200)
}

/// `UseBonemeal` (`UseBonemeal`), the farmer's WORK behaviour.
///
/// The bone meal is the villager's inventory stock (`body.getInventory()`, which
/// `villagers.rs` ports as `VillagerInventory`): the start gate reads its count
/// through `PathMob::villager_bone_meal` and `tick` re-checks the live stock
/// before growing (`UseBonemeal`), the server takes one per grow
/// (`BoneMealItem.growCrop`'s shrink). The crop grow needs the server's block
/// writes and RNG, so it is deferred as [`AiAction::GrowCropWithBonemeal`] and the
/// behavior re-picks its target on the next tick after a successful grow.
fn use_bonemeal() -> Behavior {
    /// `UseBonemeal.BONEMEALING_DURATION`.
    const BONEMEALING_DURATION: i32 = 80;
    let state = Arc::new(Mutex::new(State::default()));
    let mut b = Behavior::new(
        "UseBonemeal",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
        ],
    );
    // `checkExtraStartConditions`: every 10th tick, at most one
    // session per 160 ticks, with bone meal in the inventory and a target crop.
    // No profession gate: the WORK `RunOne` carries `UseBonemeal` for every
    // profession, only its weight differs (`VillagerGoalPackages`).
    let s = Arc::clone(&state);
    b.extra_start = Box::new(move |_brain, mob, world, rng| {
        // `body.tickCount % 10 == 0`.
        if mob.tick_count % 10 != 0 {
            return false;
        }
        let mut st = lock_bm(&s);
        if !(st.last_bonemealing_session == 0
            || st.last_bonemealing_session + 160 <= mob.tick_count as i64)
        {
            return false;
        }
        // `body.getInventory().countItem(Items.BONE_MEAL) <= 0` (`UseBonemeal`).
        if mob.villager_bone_meal <= 0 {
            return false;
        }
        st.crop_pos = pick_next_target(mob, world, rng);
        st.crop_pos.is_some()
    });
    // `canStillUse`.
    let s = Arc::clone(&state);
    b.can_still_use = Box::new(move |_brain, _mob, _env, _| {
        let st = lock_bm(&s);
        st.time_worked_so_far < BONEMEALING_DURATION && st.crop_pos.is_some()
    });
    // `start`: aim at the crop, hold bone meal, reset the cycle.
    let s = Arc::clone(&state);
    b.on_start = Box::new(move |brain, mob, env, timestamp| {
        set_current_crop_as_target(brain, mob, &s);
        env.actions.push(AiAction::SetMainHand(mc_ai::action::HeldItem::Item(
            mc_data::item::Item::from_name("minecraft:bone_meal")
                .unwrap_or(mc_data::item::Item::AIR),
        )));
        let mut st = lock_bm(&s);
        st.next_work_cycle_time = timestamp;
        st.time_worked_so_far = 0;
    });
    // `tick`: in reach and off the 40-tick re-arm, grow the crop.
    let s = Arc::clone(&state);
    b.on_tick = Box::new(move |brain, mob, env, timestamp| {
        let Some(pos) = lock_bm(&s).crop_pos else { return };
        let close = mob.distance_to_sqr_xyz(
            pos.x as f64 + 0.5,
            pos.y as f64 + 0.5,
            pos.z as f64 + 0.5,
        ) < 1.0;
        if timestamp < lock_bm(&s).next_work_cycle_time || !close {
            return;
        }
        if mob.villager_bone_meal > 0 {
            env.actions.push(AiAction::GrowCropWithBonemeal { pos });
            // `this.cropPos = this.pickNextTarget(...)`, `setCurrentCropAsTarget`
            // and `nextWorkCycleTime = timestamp + 40` after a successful grow
            // (`UseBonemeal`). The deferred action reports success
            // only on the next tick, so the port re-picks here unconditionally.
            // Vanilla re-targets only here and in `start`, never every tick.
            let next = pick_next_target(mob, env.world, env.rng);
            lock_bm(&s).crop_pos = next;
            lock_bm(&s).next_work_cycle_time = timestamp + 40;
            set_current_crop_as_target(brain, mob, &s);
        }
        lock_bm(&s).time_worked_so_far += 1;
    });
    // `stop`: `setItemSlot(MAINHAND, EMPTY)` and the session stamp. The
    // stock stays in the villager's inventory, so nothing is lost on stop.
    let s = Arc::clone(&state);
    b.on_stop = Box::new(move |_, mob, env, _| {
        env.actions.push(AiAction::SetMainHand(mc_ai::action::HeldItem::Empty));
        lock_bm(&s).last_bonemealing_session = mob.tick_count as i64;
    });
    b
}


/// `HarvestFarmland` (`HarvestFarmland`) — the farmer's WORK
/// behaviour.
///
/// `checkExtraStartConditions` needs `MOB_GRIEFING`, the FARMER
/// profession and a valid cell in the 3×3×3 box; the cell is
/// a max-age `CropBlock` or air over farmland. `tick`
/// reaps a ripe crop, replants the plot from the villager's
/// `#minecraft:villager_plantable_seeds` stock and moves on from a still-growing
/// crop. Every world write and the inventory edits need the server's level, so
/// they are deferred as [`AiAction::HarvestCrop`] / [`AiAction::ReplantCrop`];
/// the behaviour keeps vanilla's stale-`blockState` cadence by re-reading the
/// live block once per tick (the deferred action runs after this tick).
fn harvest_farmland() -> Behavior {
    /// `HarvestFarmland.HARVEST_DURATION`.
    const HARVEST_DURATION: i32 = 200;
    /// `HarvestFarmland.SPEED_MODIFIER`.
    const SPEED_MODIFIER: f32 = 0.5;
    let state = Arc::new(Mutex::new(HarvestState::default()));
    let mut b = Behavior::new(
        "HarvestFarmland",
        vec![
            (MemoryModuleType::LookTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::SecondaryJobSite, MemoryStatus::ValuePresent),
        ],
    );
    // `checkExtraStartConditions`: the profession gate, then the
    // 3×3×3 cell scan and the random pick from the valid list.
    let s = Arc::clone(&state);
    b.extra_start = Box::new(move |_brain, mob, world, rng| {
        if !world.mob_griefing() {
            return false;
        }
        if !is_farmer(mob) {
            return false;
        }
        // `mutPos.set(body.getX() + x, body.getY() + y, body.getZ() + z)`
        //  — `floor(getX()) + x` equals `floor(getX() + x)` for the
        // integer offsets, so the block position is enough.
        let base = mob.block_position();
        let mut st = lock_bm(&s);
        st.valid.clear();
        for x in -1..=1 {
            for y in -1..=1 {
                for z in -1..=1 {
                    let pos = BlockPos::new(base.x + x, base.y + y, base.z + z);
                    if valid_farmland_pos(world, pos) {
                        st.valid.push(pos);
                    }
                }
            }
        }
        // `this.getValidFarmland(level)`.
        st.above = if st.valid.is_empty() {
            None
        } else {
            Some(st.valid[rng.next_int(st.valid.len() as i32) as usize])
        };
        st.above.is_some()
    });
    // `HarvestFarmland.canStillUse` (`HarvestFarmland`).
    let s = Arc::clone(&state);
    b.can_still_use = Box::new(move |_, _, _, _| lock_bm(&s).time_worked_so_far < HARVEST_DURATION);
    // `HarvestFarmland.start` (`HarvestFarmland`).
    let s = Arc::clone(&state);
    b.on_start = Box::new(move |brain, _, _, timestamp| {
        let st = lock_bm(&s);
        if let (true, Some(pos)) = (timestamp > st.next_ok_start, st.above) {
            let target = LookTarget::block(pos);
            drop(st);
            brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(target.clone()));
            brain.set(MemoryModuleType::WalkTarget, walk_to(target, SPEED_MODIFIER, 1));
        }
    });
    // `tick`.
    let s = Arc::clone(&state);
    b.on_tick = Box::new(move |brain, mob, env, timestamp| {
        let pos = lock_bm(&s).above;
        // `if (aboveFarmlandPos == null || closerToCenterThan(body.position(), 1.0))`
        //  — the `timeWorkedSoFar` bump only runs on that arm.
        let close = pos.is_some_and(|pos| {
            mob.distance_to_sqr_xyz(
                pos.x as f64 + 0.5,
                pos.y as f64 + 0.5,
                pos.z as f64 + 0.5,
            ) < 1.0
        });
        if !(pos.is_none() || close) {
            // Not in reach of the picked cell. Vanilla posts the walk in
            // `start` (and on the growing-switch below); here a session
            // restarts the tick after `stop` sets the 40-tick rearm, so
            // `on_start`'s rearm gate skips the posting on every session
            // after the first and the picked cell never gets a walk
            // target again. Post it here whenever no walk target for
            // `pos` is currently set (the sink erases it on stop and a
            // lower-priority stroll may have overwritten it), mirroring
            // the growing-switch posting below.
            if let Some(pos) = pos {
                let posted = matches!(
                    brain.get(MemoryModuleType::WalkTarget),
                    Some(MemoryValue::WalkTarget(wt)) if wt.target.block_pos == pos
                );
                if !posted {
                    let target = LookTarget::block(pos);
                    brain.set(MemoryModuleType::WalkTarget, walk_to(target.clone(), SPEED_MODIFIER, 1));
                    brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(target));
                }
            }
            return;
        }
        if let Some(pos) = pos {
            // Vanilla `tick` has no `nextOkStartTime` gate (only `start`'s
            // walk posting does): a farmer already standing in the
            // picked cell reaps/replants even inside the rearm window.
            let state = env.world.block_state(pos);
            if is_ripe_crop(state) {
                // `level.destroyBlock(aboveFarmlandPos, true, body)`
                //  — the drops scatter from the block.
                env.actions.push(AiAction::HarvestCrop { pos });
            }
            if state.is_air()
                && is_farmland_below(env.world, pos)
                && mob.villager_has_farm_seeds
            {
                // `blockState.isAir() && blockBelow instanceof FarmlandBlock
                // && body.hasFarmSeeds()`.
                env.actions.push(AiAction::ReplantCrop { pos });
            }
            if is_growing_crop(state) {
                // `block instanceof CropBlock
                // && !cropBlock.isMaxAge(blockState)`.
                let mut st = lock_bm(&s);
                st.valid.retain(|p| *p != pos);
                st.above = if st.valid.is_empty() {
                    None
                } else {
                    Some(st.valid[env.rng.next_int(st.valid.len() as i32) as usize])
                };
                if let Some(next) = st.above {
                    st.next_ok_start = timestamp + 20;
                    let target = LookTarget::block(next);
                    drop(st);
                    brain.set(
                        MemoryModuleType::WalkTarget,
                        walk_to(target.clone(), SPEED_MODIFIER, 1),
                    );
                    brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(target));
                }
            }
        }
        lock_bm(&s).time_worked_so_far += 1;
    });
    // `HarvestFarmland.stop` (`HarvestFarmland`).
    let s = Arc::clone(&state);
    b.on_stop = Box::new(move |brain, _, _, timestamp| {
        brain.erase(MemoryModuleType::LookTarget);
        brain.erase(MemoryModuleType::WalkTarget);
        let mut st = lock_bm(&s);
        st.time_worked_so_far = 0;
        st.next_ok_start = timestamp + 40;
    });
    b
}

/// `HarvestFarmland`'s mutable fields (`HarvestFarmland`).
#[derive(Default)]
struct HarvestState {
    /// `aboveFarmlandPos`.
    above: Option<BlockPos>,
    /// `nextOkStartTime` — the field default `0` (no offset; `timestamp > 0`
    /// already holds on the first tick).
    next_ok_start: i64,
    /// `timeWorkedSoFar`.
    time_worked_so_far: i32,
    /// `validFarmlandAroundVillager`.
    valid: Vec<BlockPos>,
}

/// `block instanceof CropBlock cropBlock && cropBlock.isMaxAge(blockState)`
/// (`HarvestFarmland`).
fn is_ripe_crop(state: mc_data::block::BlockState) -> bool {
    match beichen_world::blocks::misc::crop(state.block().name()) {
        Some(spec) => {
            state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0) >= spec.max_age
        }
        None => false,
    }
}

/// The negated half of the same test.
fn is_growing_crop(state: mc_data::block::BlockState) -> bool {
    beichen_world::blocks::misc::crop(state.block().name()).is_some() && !is_ripe_crop(state)
}

/// `blockBelow instanceof FarmlandBlock`.
fn is_farmland_below(world: &dyn MobWorld, pos: BlockPos) -> bool {
    world.block_state(BlockPos::new(pos.x, pos.y - 1, pos.z)).block().name() == "minecraft:farmland"
}

/// `HarvestFarmland.validPos`: a max-age crop, or air over
/// farmland.
fn valid_farmland_pos(world: &dyn MobWorld, pos: BlockPos) -> bool {
    let state = world.block_state(pos);
    if is_ripe_crop(state) {
        return true;
    }
    state.is_air() && is_farmland_below(world, pos)
}

/// `Villager.getVillagerData().profession().is(FARMER)` for the brain's mob —
/// the profession rides `MobVariant::Villager` on the brain owner, mirrored
/// into `PathMob::villager_is_farmer` by `sync_mob_body`.
fn is_farmer(mob: &PathMob) -> bool {
    mob.villager_is_farmer
}

// ---- SecondaryPoiSensor ----------------------------------------------------

/// `SecondaryPoiSensor` (`SecondaryPoiSensor`): scan rate 40
/// the 9×5×9 box around the villager collects every block of the
/// profession's `secondaryPoi` set (only the farmer has one —
/// `Blocks.FARMLAND`, `VillagerProfession`) into `SECONDARY_JOB_SITE`
/// erasing the memory when the list is empty.
pub struct SecondaryPoiSensor;

impl Sensor for SecondaryPoiSensor {
    fn scan_rate(&self) -> i64 {
        // `super(40)`.
        40
    }

    fn paper_sensor_name(&self) -> Option<&'static str> {
        Some("secondarypoisensor")
    }

    fn do_tick(
        &mut self,
        brain: &mut Brain,
        mob: &PathMob,
        world: &dyn MobWorld,
        _rng: &mut dyn RandomSource,
    ) {
        let center = mob.block_position();
        let mut job_sites = Vec::new();
        if !mob.villager_secondary_blocks.is_empty() {
            for x in -4..=4 {
                for y in -2..=2 {
                    for z in -4..=4 {
                        let test = BlockPos::new(center.x + x, center.y + y, center.z + z);
                        let name = world.block_state(test).block().name();
                        if mob.villager_secondary_blocks.contains(&name) {
                            job_sites.push(test);
                        }
                    }
                }
            }
        }
        if job_sites.is_empty() {
            brain.erase(MemoryModuleType::SecondaryJobSite);
        } else {
            brain.set(
                MemoryModuleType::SecondaryJobSite,
                MemoryValue::BlockPosList(job_sites),
            );
        }
    }

    fn requires(&self) -> &[MemoryModuleType] {
        &[MemoryModuleType::SecondaryJobSite]
    }
}

fn lock_bm<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `UseBonemeal.pickNextTarget`: the 3×3×3 cube, reservoir-sampled
/// over the cells whose block is a non-max-age `CropBlock`.
fn pick_next_target(mob: &PathMob, world: &dyn mc_ai::world::MobWorld, rng: &mut dyn RandomSource) -> Option<BlockPos> {
    let base = mob.block_position();
    let mut result = None;
    let mut count = 0;
    for x in -1..=1 {
        for y in -1..=1 {
            for z in -1..=1 {
                let pos = BlockPos::new(base.x + x, base.y + y, base.z + z);
                if !valid_bonemeal_pos(world, pos) {
                    continue;
                }
                count += 1;
                if rng.next_int(count) == 0 {
                    result = Some(pos);
                }
            }
        }
    }
    result
}

/// `UseBonemeal.validPos`: `block instanceof CropBlock &&
/// !isMaxAge` — the port keys on the crop table and the `age` property.
fn valid_bonemeal_pos(world: &dyn mc_ai::world::MobWorld, pos: BlockPos) -> bool {
    let state = world.block_state(pos);
    let Some(spec) = beichen_world::blocks::misc::crop(state.block().name()) else {
        return false;
    };
    let age = state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    age < spec.max_age
}

/// `UseBonemeal.setCurrentCropAsTarget`: the LOOK_TARGET and the
/// 1-close `WALK_TARGET` at speed 0.5.
fn set_current_crop_as_target(brain: &mut Brain, _mob: &PathMob, state: &Arc<Mutex<State>>) {
    if let Some(pos) = state.lock().unwrap_or_else(PoisonError::into_inner).crop_pos {
        let target = LookTarget::block(pos);
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(target.clone()));
        brain.set(MemoryModuleType::WalkTarget, walk_to(target, 0.5, 1));
    }
}

/// `UseBonemeal`'s mutable fields (`UseBonemeal`).
#[derive(Default)]
struct State {
    next_work_cycle_time: i64,
    last_bonemealing_session: i64,
    time_worked_so_far: i32,
    crop_pos: Option<BlockPos>,
}

/// `VillagerGoalPackages.getWorkPackage` for adults, gated on the
/// `JOB_SITE` memory (`Villager`). The job-site walk-back is
/// `SetWalkTargetFromBlockMemory(JOB_SITE, 0.5, 9, 100, 1200)`: a
/// villager that strolled off during IDLE walks back to its lectern before
/// WORK's own work step can run. `WorkAtPoi` (weight 7) is the
/// server-side extra in `villagers.rs`.
fn add_work_activity(brain: &mut Brain, farmer: bool) {
    // `profession.is(FARMER) ? 2 : 5` for `HarvestFarmland` and
    // `? 4 : 7` for `UseBonemeal`. The weights are fixed at brain-build
    // time; a villager that adopts the farmer profession later keeps the
    // non-farmer weights until `refreshBrain` rebuilds the brain — the
    // behaviours' own gates read the live state, exactly like vanilla
    // (`AssignProfessionFromJobSite` calls `refreshBrain`).
    let (harvest_weight, bonemeal_weight) = if farmer { (2, 4) } else { (5, 7) };
    brain.add_activity(
        Activity::Work,
        vec![
            // `getMinimalLookBehavior()`.
            (5, minimal_look_behavior()),
            // `RunOne`:
            // `StrollAroundPoi(JOB_SITE, 0.4, 4)` w2 and
            // `StrollToPoi(JOB_SITE, 0.4, 1, 10)` w5. `StrollToPoiList
            // (SECONDARY_JOB_SITE, …)` w5 is still unported.
            (
                5,
                Box::new(RunOne::new(vec![
                    (stroll_around_poi(MemoryModuleType::JobSite, 0.4, 4), 2),
                    (Box::new(stroll_to_poi(MemoryModuleType::JobSite, 0.4, 1, 10)), 5),
                ])) as Box<dyn BehaviorControl>,
            ),
            // `SetLookAndInteract(PLAYER, 4)`.
            (10, Box::new(mc_ai::brain::set_look_and_interact("minecraft:player", 4))),
            // `HarvestFarmland` w2/w5 (`VillagerGoalPackages`) and
            // `UseBonemeal` w4/w7 — the weights are the only
            // profession difference; `HarvestFarmland` carries the only
            // profession gate (`HarvestFarmland`).
            (harvest_weight, Box::new(harvest_farmland())),
            (bonemeal_weight, Box::new(use_bonemeal())),
            // `Pair.of(10, new ShowTradesToPlayer(400, 1600))`.
            (10, Box::new(show_trades_to_player(400, 1600))),
            // `SetWalkTargetFromBlockMemory(JOB_SITE, speed, 9, 100, 1200)`.
            (
                2,
                Box::new(set_walk_target_from_block_memory(
                    MemoryModuleType::JobSite,
                    0.5,
                    9,
                    100,
                    1200,
                )),
            ),
            // `Pair.of(3, new GiveGiftToHero(100))`.
            (3, give_gift_to_hero(100)),
        ],
        vec![(MemoryModuleType::JobSite, MemoryStatus::ValuePresent)],
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getRestPackage` (`VillagerGoalPackages`).
fn add_rest_activity(brain: &mut Brain) {
    // `RunOne` is gated on `HOME: VALUE_ABSENT`: a villager with
    // a claimed bed walks there and stays — only the homeless fall back to
    // the brownian stroll.
    let absent_home = TriggerIf::new(
        |brain, _, _| !brain.has_memory(MemoryModuleType::Home),
        Box::new(RunOne::new(vec![
            // `InsideBrownianWalk` / `VillageBoundRandomStroll` —
            // the port's bounded stroll (`VillageBoundRandomStroll.create(speed)`
            // is `getPos(…, 10, 7)`).
            (Box::new(random_stroll_within(0.5, 10, 7)), 4),
            (Box::new(do_nothing(20, 40)), 2),
        ])),
    );
    brain.add_activity(
        Activity::Rest,
        vec![
            // `SetWalkTargetFromBlockMemory(HOME, speed, 1, 150, 1200)`
            // .
            (
                2,
                Box::new(set_walk_target_from_block_memory(
                    MemoryModuleType::Home,
                    0.5,
                    1,
                    150,
                    1200,
                )),
            ),
            // `RunOne` while HOME is absent — the
            // `SetClosestHomeAsWalkTarget`/`GoToClosestVillage` search
            // variants need POI reads and stay server-side.
            (5, Box::new(absent_home) as Box<dyn BehaviorControl>),
            (5, minimal_look_behavior()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getMeetPackage`.
fn add_meet_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Meet,
        vec![
            // `TriggerGate.triggerOneShuffled({StrollAroundPoi(MEETING_POINT,
            // 0.4, 40), SocializeAtBell})`.
            (
                2,
                Box::new(RunOne::new(vec![
                    (stroll_around_poi(MemoryModuleType::MeetingPoint, STROLL_SPEED_MODIFIER, 40), 2),
                    (socialize_at_bell(), 2),
                ])) as Box<dyn BehaviorControl>,
            ),
            // `SetWalkTargetFromBlockMemory(MEETING_POINT, speed, 6, 100,
            // 200)`. The earlier `go_to_target_location` stood in for
            // it, but that behaviour has no `WALK_TARGET`-absent gate
            // (`GoToTargetLocation` has `i.absent(WALK_TARGET)`, the
            // port's `go_to_target_location` registers it instead) and it
            // overwrote the walk target `TradeWithVillager` had just built for
            // the partner, which is exactly what kept the pair together in
            // `villager_trade_goals`. The vanilla behaviour runs only while no
            // walk target exists, so the trade lock owns it.
            (2, Box::new(set_walk_target_from_block_memory(MemoryModuleType::MeetingPoint, 0.5, 6, 100, 200))),
            // `Pair.of(3, new GiveGiftToHero(100))`.
            (3, give_gift_to_hero(100)),
            // `SetLookAndInteract(PLAYER, 4)`.
            (10, Box::new(mc_ai::brain::set_look_and_interact("minecraft:player", 4))),
            // `Pair.of(3, GateBehavior(TradeWithVillager))`.
            (3, Box::new(trade_with_villager())),
            // `Pair.of(10, new ShowTradesToPlayer(400, 1600))`.
            (10, Box::new(show_trades_to_player(400, 1600))),
            (5, full_look_behavior()),
        ],
        // `ActivityData.create(Activity.MEET, …,
        // ImmutableSet.of(Pair.of(MemoryModuleType.MEETING_POINT,
        // VALUE_PRESENT)))` (`Villager`).
        vec![(MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent)],
        vec![MemoryModuleType::MeetingPoint],
    );
}

/// `VillagerGoalPackages.getIdlePackage`.
fn add_idle_activity(brain: &mut Brain) {
    let run_one = RunOne::new(vec![
        // `InteractWith.of(VILLAGER, 8, INTERACTION_TARGET, speed, 2)`
        // .
        (Box::new(mc_ai::brain::interact_with("minecraft:villager", 8, INTERACT_SPEED_MODIFIER, 2)), 2),
        // `InteractWith.of(CAT, 8, …)`.
        (Box::new(mc_ai::brain::interact_with("minecraft:cat", 8, INTERACT_SPEED_MODIFIER, 2)), 1),
        // `VillageBoundRandomStroll.create(speed)`.
        (Box::new(random_stroll_within(INTERACT_SPEED_MODIFIER, 10, 7)), 1),
        // `SetWalkTargetFromLookTarget.create(speed, 2)`.
        (Box::new(set_walk_target_from_look_target(INTERACT_SPEED_MODIFIER, 2)), 1),
        // `new DoNothing(30, 60)`.
        (Box::new(do_nothing(30, 60)), 1),
    ]);
    brain.add_activity(
        Activity::Idle,
        vec![
            (2, Box::new(run_one) as Box<dyn BehaviorControl>),
            // `Pair.of(3, new GiveGiftToHero(100))`.
            (3, give_gift_to_hero(100)),
            // `GateBehavior(… VillagerMakeLove)` — the walk to
            // the partner; the breeding state machine is the server-side
            // extra.
            (3, villager_make_love(INTERACT_SPEED_MODIFIER, INTERACT_WALKUP_DIST)),
            // `SetLookAndInteract(PLAYER, 4)`.
            (3, Box::new(mc_ai::brain::set_look_and_interact("minecraft:player", 4))),
            // `Pair.of(3, new ShowTradesToPlayer(400, 1600))` and the
            // INTERACTION_TARGET-gated `TradeWithVillager`.
            (3, Box::new(show_trades_to_player(400, 1600))),
            (3, Box::new(trade_with_villager())),
            (5, full_look_behavior()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// The gated `RunOne` of `getPlayPackage` (`VillagerGoalPackages`), split out so a
/// test can drive it directly: `ImmutableMap.of(VISIBLE_VILLAGER_BABIES, VALUE_ABSENT)` is the
/// group's entry condition.
fn play_run_one() -> RunOne {
    RunOne::gated(
        vec![(MemoryModuleType::VisibleVillagerBabies, MemoryStatus::ValueAbsent)],
        vec![
            (Box::new(mc_ai::brain::interact_with("minecraft:villager", 8, INTERACT_SPEED_MODIFIER, 2)), 2),
            (Box::new(mc_ai::brain::interact_with("minecraft:cat", 8, INTERACT_SPEED_MODIFIER, 2)), 1),
            // `VillageBoundRandomStroll.create(speedModifier)` — `getPos(…, 10, 7)`.
            (Box::new(random_stroll_within(INTERACT_SPEED_MODIFIER, 10, 7)), 1),
            (Box::new(set_walk_target_from_look_target(INTERACT_SPEED_MODIFIER, 2)), 1),
            (Box::new(do_nothing(20, 40)), 2),
        ],
    )
}

/// `VillagerGoalPackages.getPlayPackage` (`VillagerGoalPackages`), babies only.
fn add_play_activity(brain: &mut Brain) {
    // `new RunOne(ImmutableMap.of(MemoryModuleType.VISIBLE_VILLAGER_BABIES,
    // MemoryStatus.VALUE_ABSENT), …)` (`VillagerGoalPackages`):
    // with another baby in sight the group cannot start at all.
    let run_one = play_run_one();
    brain.add_activity(
        Activity::Play,
        vec![
            // `Pair.of(0, new MoveToTargetSink(80, 120))`.
            (0, move_to_target_sink(80, 120)),
            (5, full_look_behavior()),
            // `Pair.of(5, PlayTagWithOtherKids.create())`.
            (5, play_tag_with_other_kids()),
            // `RunOne` while `VISIBLE_VILLAGER_BABIES` is absent
            // .
            (5, Box::new(run_one) as Box<dyn BehaviorControl>),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getPanicPackage` (`VillagerGoalPackages`).
fn add_panic_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Panic,
        vec![
            // `Pair.of(0, VillagerCalmDown.create())`.
            (0, villager_calm_down()),
            // `SetWalkTargetAwayFrom.entity(NEAREST_HOSTILE, runaway, 6,
            // false)` — `runawaySpeed = speed * 1.5`.
            (
                1,
                Box::new(set_walk_target_away_from_entity(MemoryModuleType::NearestHostile, 0.75, 6, false)),
            ),
            // Same for `HURT_BY_ENTITY`.
            (
                1,
                Box::new(set_walk_target_away_from_entity(MemoryModuleType::HurtByEntity, 0.75, 6, false)),
            ),
            // `VillageBoundRandomStroll.create(runawaySpeed, 2, 2)`
            // .
            (3, Box::new(random_stroll_within(0.75, 2, 2))),
            (5, minimal_look_behavior()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getPreRaidPackage` (`VillagerGoalPackages`).
fn add_pre_raid_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::PreRaid,
        vec![
            // `Pair.of(0, RingBell.create())`.
            (0, ring_bell()),
            // `TriggerGate.triggerOneShuffled([SetWalkTargetFromBlockMemory(
            // MEETING_POINT, speed * 1.5, 2, 150, 200) w6,
            // VillageBoundRandomStroll(speed * 1.5) w2])`.
            (
                0,
                Box::new(RunOne::new(vec![
                    (
                        Box::new(set_walk_target_from_block_memory(
                            MemoryModuleType::MeetingPoint,
                            0.75,
                            2,
                            150,
                            200,
                        )),
                        6,
                    ),
                    (Box::new(random_stroll_within(0.75, 10, 7)), 2),
                ])) as Box<dyn BehaviorControl>,
            ),
            // `getMinimalLookBehavior()`.
            (5, minimal_look_behavior()),
            // `Pair.of(99, ResetRaidStatus.create())`.
            (99, reset_raid_status()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getRaidPackage`.
fn add_raid_activity(brain: &mut Brain) {
    brain.add_activity(
        Activity::Raid,
        vec![
            // `BehaviorBuilder.sequence(triggerIf(raidExistsAndNotVictory),
            // TriggerGate.triggerOneShuffled([MoveToSkySeeingSpot(speed) w5,
            // VillageBoundRandomStroll(speed * 1.1) w2]))`.
            (
                0,
                Box::new(TriggerIf::new(
                    raid_exists_and_not_victory,
                    Box::new(RunOne::new(vec![
                        (move_to_sky_seeing_spot(0.5), 5),
                        (Box::new(random_stroll_within(0.55, 10, 7)), 2),
                    ])),
                )) as Box<dyn BehaviorControl>,
            ),
            // `Pair.of(0, new CelebrateVillagersSurvivedRaid(600, 600))`
            // .
            (0, celebrate_villagers_survived_raid(600, 600)),
            // `BehaviorBuilder.sequence(triggerIf(raidExistsAndActive),
            // LocateHidingPlace.create(24, speed * 1.4, 1))`.
            (2, locate_hiding_place_if_raid_active()),
            // `getMinimalLookBehavior()`.
            (5, minimal_look_behavior()),
            // `Pair.of(99, ResetRaidStatus.create())`.
            (99, reset_raid_status()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

/// `VillagerGoalPackages.getHidePackage` (`VillagerGoalPackages`).
fn add_hide_activity(brain: &mut Brain) {
    // `int closeEnoughDist = 2;`.
    const CLOSE_ENOUGH_DIST: i32 = 2;
    brain.add_activity(
        Activity::Hide,
        vec![
            // `Pair.of(0, SetHiddenState.create(15, 3))`.
            (0, set_hidden_state(15, 3)),
            // `Pair.of(1, LocateHidingPlace.create(32, speed * 1.25,
            // closeEnoughDist))`.
            (1, locate_hiding_place(32, 0.5 * 1.25, CLOSE_ENOUGH_DIST)),
            // `getMinimalLookBehavior()`.
            (5, minimal_look_behavior()),
        ],
        Vec::new(),
        Vec::new(),
    );
}

// ---- look behaviors --------------------------------------------------------

/// `SetEntityLookTarget.create(MobCategory, maxDist)` (`SetEntityLookTarget`):
/// the predicate `category.equals(mob.getType().getCategory())`, read from the entity type's record as `despawn_distance_of` does.
fn in_category(e: &EntityRef, category: MobCategory) -> bool {
    mc_data::entity::EntityType::from_name(e.type_name).and_then(|t| MobCategory::from_name(t.record().category)) == Some(category)
}

/// `VillagerGoalPackages.getFullLookBehavior` (`VillagerGoalPackages`): the
/// same `RunOne` order and weights as vanilla. `CAT` 8, `VILLAGER` 2 and `PLAYER` 2, then one each for the creature, water
/// creature, axolotl, underground water creature, water ambient and monster categories, then `DoNothing(30, 60)` 2.
fn full_look_behavior() -> Box<dyn BehaviorControl> {
    Box::new(RunOne::new(vec![
        (Box::new(set_entity_look_target(is_cat, 8.0)), 8),
        (Box::new(set_entity_look_target(is_villager, 8.0)), 2),
        (Box::new(set_entity_look_target(is_player, 8.0)), 2),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::Creature), 8.0)), 1),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::WaterCreature), 8.0)), 1),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::Axolotls), 8.0)), 1),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::UndergroundWaterCreature), 8.0)), 1),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::WaterAmbient), 8.0)), 1),
        (Box::new(set_entity_look_target(|e: &EntityRef| in_category(e, MobCategory::Monster), 8.0)), 1),
        (Box::new(do_nothing(30, 60)), 2),
    ]))
}

/// `VillagerGoalPackages.getMinimalLookBehavior` (`VillagerGoalPackages`).
fn minimal_look_behavior() -> Box<dyn BehaviorControl> {
    Box::new(RunOne::new(vec![
        (Box::new(set_entity_look_target(is_villager, 8.0)), 2),
        (Box::new(set_entity_look_target(is_player, 8.0)), 2),
        (Box::new(do_nothing(30, 60)), 8),
    ]))
}

// ---- trading goals (`VillagerGoalPackages`: CORE, IDLE, MEET, WORK) --------

/// Duration of the sinks that never time out (`LookAndFollowTradingPlayerSink`'s
/// `timedOut` is always false).
const NEVER_TIMES_OUT: i32 = 1 << 30;

/// `LookAndFollowTradingPlayerSink` (`LookAndFollowTradingPlayerSink`),
/// CORE priority 3. A player trading with this villager within 4 blocks
/// (`distanceToSqr <= 16`) pulls it to walk to the player (speed `speed`, close
/// 2) and look at it. The `hurtMarked` gate is not modelled: the brain
/// body carries no hurt flag.
fn look_and_follow_trading_player(speed: f32) -> Behavior {
    let mut b = Behavior::new(
        "LookAndFollowTradingPlayerSink",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
        ],
    );
    b.min_duration = NEVER_TIMES_OUT;
    b.max_duration = NEVER_TIMES_OUT;
    b.extra_start = Box::new(|_, mob, world, _| trading_player_in_reach(world, mob).is_some());
    b.can_still_use = Box::new(|_, mob, env, _| trading_player_in_reach(env.world, mob).is_some());
    b.on_start = Box::new(move |brain, _, env, _| follow_trading_player(brain, env.world, speed));
    b.on_tick = Box::new(move |brain, _, env, _| follow_trading_player(brain, env.world, speed));
    b.on_stop = Box::new(|brain, _, _, _| {
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::LookTarget);
    });
    b
}

/// The trading player when it is within the sink's reach
/// (`LookAndFollowTradingPlayerSink`, 26.3): alive, the villager is out of
/// water, and `!body.wasHurtRecently()`, i.e. `hurtTime > 0`
/// (`LivingEntity`). `hurtServer` sets `hurtTime` to 10
/// (`LivingEntity`), so a villager taking a hit walks away from the
/// trade for that window. 26.2 read `hurtMarked`, which 26.3 no longer has.
fn trading_player_in_reach(world: &dyn MobWorld, mob: &PathMob) -> Option<EntityRef> {
    if mob.hurt_time > 0 {
        return None;
    }
    let player = world.entity_ref(world.trading_player()?)?;
    (player.is_alive && !mob.in_water && mob.distance_to_sqr_ref(&player) <= 16.0).then_some(player)
}

/// `LookAndFollowTradingPlayerSink.followPlayer` (`LookAndFollowTradingPlayerSink`): the walk target is the
/// player's feet (`EntityTracker(player, false)`), the look target its eyes.
fn follow_trading_player(brain: &mut Brain, world: &dyn MobWorld, speed: f32) {
    let Some(player) = world.trading_player().and_then(|id| world.entity_ref(id)) else {
        return;
    };
    brain.set(MemoryModuleType::WalkTarget, walk_to(LookTarget::entity_walk(&player), speed, 2));
    brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&player)));
}

/// `ShowTradesToPlayer(minDuration, maxDuration)` (`ShowTradesToPlayer`).
/// While the interaction target is a player holding an item that one of this
/// villager's in-stock offers costs, the villager looks at the player and holds
/// that offer's result in its main hand (drop chance 0), cycling through the
/// matching offers every 40 ticks. Stopping ends the interaction and empties the
/// hand.
fn show_trades_to_player(min_duration: i32, max_duration: i32) -> Behavior {
    let state = Arc::new(Mutex::new(ShowTrades::default()));
    let mut b = Behavior::new(
        "ShowTradesToPlayer",
        vec![(MemoryModuleType::InteractionTarget, MemoryStatus::ValuePresent)],
    );
    b.min_duration = min_duration;
    b.max_duration = max_duration;
    // `ShowTradesToPlayer.checkExtraStartConditions` (`ShowTradesToPlayer`).
    b.extra_start = Box::new(|brain, mob, world, _| interaction_player_in_reach(brain, mob, world).is_some());
    // `ShowTradesToPlayer.canStillUse` (`ShowTradesToPlayer`).
    let s = Arc::clone(&state);
    b.can_still_use = Box::new(move |brain, mob, env, _| {
        interaction_player_in_reach(brain, mob, env.world).is_some() && lock(&s).look_time > 0
    });
    // `ShowTradesToPlayer.start` (`ShowTradesToPlayer`).
    let s = Arc::clone(&state);
    b.on_start = Box::new(move |brain, _, env, _| {
        look_at_interaction_target(brain, env);
        let mut st = lock(&s);
        st.cycle = 0;
        st.index = 0;
        st.look_time = 40;
        // The trade view was built before this tick's brain step set the target,
        // so the first display waits for the next tick's view.
        st.fresh = true;
    });
    let s = Arc::clone(&state);
    b.on_tick = Box::new(move |brain, _, env, _| {
        let target = look_at_interaction_target(brain, env);
        let mut st = lock(&s);
        if let Some(target) = target {
            if std::mem::take(&mut st.fresh) {
                // The start tick's view predates the target: no display yet.
            } else {
                show_tick(&mut st, &target, env.world, env.actions);
            }
        }
        st.look_time -= 1;
    });
    // `ShowTradesToPlayer.stop` (`ShowTradesToPlayer`).
    let s = Arc::clone(&state);
    b.on_stop = Box::new(move |brain, _, env, _| {
        brain.erase(MemoryModuleType::InteractionTarget);
        env.actions.push(AiAction::ClearShownTrade);
        let mut st = lock(&s);
        st.player_item = None;
        st.display.clear();
    });
    b
}

/// `ShowTradesToPlayer`'s fields (`ShowTradesToPlayer`).
#[derive(Default)]
struct ShowTrades {
    /// `playerItemStack`, compared by item (`ItemStack.isSameItem`); `None` until
    /// the first look.
    player_item: Option<Item>,
    /// `displayItems`, as indices into `MobWorld::display_offers`.
    display: Vec<usize>,
    /// `cycleCounter` and `displayIndex`.
    cycle: i32,
    index: usize,
    /// `lookTime`.
    look_time: i32,
    /// Set by `on_start`: the next tick builds the display from a fresh view.
    fresh: bool,
}

fn lock(state: &Mutex<ShowTrades>) -> MutexGuard<'_, ShowTrades> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The display half of `ShowTradesToPlayer.tick`.
fn show_tick(st: &mut ShowTrades, target: &EntityRef, world: &dyn MobWorld, actions: &mut Vec<AiAction>) {
    // `findItemsToDisplay`: a changed held item rebuilds the matching offers.
    let held = target.main_hand;
    let mut changed = false;
    if st.player_item != Some(held) {
        st.player_item = Some(held);
        changed = true;
        st.display.clear();
    }
    if changed && held != Item::AIR {
        st.display.extend(
            world
                .display_offers()
                .iter()
                .enumerate()
                .filter(|(_, o)| o.in_stock && (o.cost_a == held || o.cost_b == Some(held)))
                .map(|(i, _)| i),
        );
        if !st.display.is_empty() {
            st.look_time = 900;
            actions.push(AiAction::ShowTradeOffer { index: st.display[0] });
        }
    }
    if st.display.is_empty() {
        // `clearHeldItem`.
        actions.push(AiAction::ClearShownTrade);
        st.look_time = st.look_time.min(40);
    } else if st.display.len() >= 2 {
        // `displayCyclingItems`.
        st.cycle += 1;
        if st.cycle >= 40 {
            st.index += 1;
            st.cycle = 0;
            if st.index > st.display.len() - 1 {
                st.index = 0;
            }
            actions.push(AiAction::ShowTradeOffer { index: st.display[st.index] });
        }
    }
}

/// `ShowTradesToPlayer.checkExtraStartConditions` (`ShowTradesToPlayer`): the
/// body is alive and not a baby, and the `INTERACTION_TARGET` is a living player within √17 blocks.
fn interaction_player_in_reach(brain: &Brain, mob: &PathMob, world: &dyn MobWorld) -> Option<EntityRef> {
    if !mob.is_alive || mob.is_baby {
        return None;
    }
    let target = world.entity_ref(brain.get_entity(MemoryModuleType::InteractionTarget)?)?;
    (target.is_player && target.is_alive && mob.distance_to_sqr_ref(&target) <= 17.0).then_some(target)
}

/// `ShowTradesToPlayer.lookAtTarget` (`ShowTradesToPlayer`): `LOOK_TARGET = EntityTracker(target, true)`.
fn look_at_interaction_target(brain: &mut Brain, env: &BrainEnv<'_>) -> Option<EntityRef> {
    let target = env.entity(brain.get_entity(MemoryModuleType::InteractionTarget)?)?;
    brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&target)));
    Some(target)
}

/// `TradeWithVillager` (`TradeWithVillager`), behind the
/// INTERACTION_TARGET gate of IDLE and MEET at priority 3
/// (`VillagerGoalPackages`). With a villager as the
/// interaction target, both villagers lock their gaze and walk to each other
/// (`lockGazeAndWalkToEachOther(…, 0.5, 2)`), and the lock is refreshed while the
/// target is within √5. The gossip and the item throws
///  are not here: gossip stays the proximity step in `villagers.rs`
/// (O9), and the throws need a villager inventory (O6).
fn trade_with_villager() -> Behavior {
    let mut b = Behavior::new(
        "TradeWithVillager",
        vec![
            (MemoryModuleType::InteractionTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
        ],
    );
    b.extra_start = Box::new(|brain, _, world, _| villager_interaction_target(brain, world).is_some());
    b.can_still_use = Box::new(|brain, _, env, _| villager_interaction_target(brain, env.world).is_some());
    b.on_start = Box::new(|brain, _, env, _| lock_gaze_and_walk_to_target(brain, env));
    b.on_tick = Box::new(|brain, mob, env, _| {
        if let Some(target) = villager_interaction_target(brain, env.world) {
            if mob.distance_to_sqr_ref(&target) <= 5.0 {
                lock_gaze_and_walk_to_target(brain, env);
                // `body.gossip(level, target, timestamp)` runs in the server
                // extra (`villagers.rs`); the item hand-out below it
                //  needs both inventories, so it is deferred.
                env.actions.push(AiAction::VillagerTradeItems { target: target.id });
            }
        }
    });
    b.on_stop = Box::new(|brain, _, _, _| brain.erase(MemoryModuleType::InteractionTarget));
    b
}

/// The interaction target when it is a live villager (`BehaviorUtils.targetIsValid`).
fn villager_interaction_target(brain: &Brain, world: &dyn MobWorld) -> Option<EntityRef> {
    let target = world.entity_ref(brain.get_entity(MemoryModuleType::InteractionTarget)?)?;
    (is_villager(&target) && target.is_alive).then_some(target)
}

/// `BehaviorUtils.lockGazeAndWalkToEachOther` (`BehaviorUtils`): the
/// actor's own memories are set here, the partner's through
/// `AiAction::LockGazeAndWalk`.
fn lock_gaze_and_walk_to_target(brain: &mut Brain, env: &mut BrainEnv<'_>) {
    let Some(target) = villager_interaction_target(brain, env.world) else {
        return;
    };
    brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&target)));
    brain.set(MemoryModuleType::WalkTarget, walk_to(LookTarget::entity(&target), 0.5, 2));
    env.actions.push(AiAction::LockGazeAndWalk { other: target.id, speed: 0.5, close: 2 });
}

// ---- custom behaviors ------------------------------------------------------

/// `VillagerPanicTrigger` (`VillagerPanicTrigger`). `start`
/// activates `PANIC` (erasing the walk/look/breed/interaction memories on the
/// transition); the every-100-ticks `spawnGolemIfNeeded(level, timestamp, 3)`
/// half runs in the server-side extra.
fn villager_panic_trigger() -> Box<dyn BehaviorControl> {
    let mut b = Behavior::new("VillagerPanicTrigger", Vec::new());
    b.can_still_use = Box::new(|brain, _, _, _| is_hurt(brain) || has_hostile(brain));
    b.extra_start = Box::new(|brain, _, _, _| is_hurt(brain) || has_hostile(brain));
    b.on_start = Box::new(|brain, _, _, _| {
        if !brain.is_active(Activity::Panic) {
            brain.erase(MemoryModuleType::Path);
            brain.erase(MemoryModuleType::WalkTarget);
            brain.erase(MemoryModuleType::LookTarget);
            brain.erase(MemoryModuleType::BreedTarget);
            brain.erase(MemoryModuleType::InteractionTarget);
        }
        brain.set_active_activity_if_possible(Activity::Panic);
    });
    Box::new(b)
}

/// `VillagerPanicTrigger.isHurt`.
fn is_hurt(brain: &Brain) -> bool {
    brain.has_memory(MemoryModuleType::HurtBy)
}

/// `VillagerPanicTrigger.hasHostile`.
fn has_hostile(brain: &Brain) -> bool {
    brain.has_memory(MemoryModuleType::NearestHostile)
}

/// `ReactToBell` (`ReactToBell`) — with `HEARD_BELL_TIME` present,
/// a villager with no nearby raid activates `Activity.HIDE`
/// (`ReactToBell`). The raid check is `ServerLevel.getRaidAt`
/// (`Raids.getNearbyRaid(pos, 9216)`), so a villager inside an active raid
/// keeps its raid activity instead of hiding from the bell.
fn react_to_bell() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "ReactToBell",
        vec![(MemoryModuleType::HeardBellTime, MemoryStatus::ValuePresent)],
        |brain, mob, env, _| {
            if env.world.nearby_raid(mob.block_position()).is_none() {
                brain.set_active_activity_if_possible(Activity::Hide);
            }
            true
        },
    ))
}

/// `SetRaidStatus.create()` (`SetRaidStatus`): a 1/20 scan that
/// flips the villager's default activity to `RAID` while a raid's wave is in
/// progress (`hasFirstWaveSpawned() && !isBetweenWaves()`) and `PRE_RAID`
/// for a raid that has not started its first wave (or is between waves).
fn set_raid_status() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "SetRaidStatus",
        Vec::new(),
        |brain, mob, env, _| {
            // `level.getRandom().nextInt(20) != 0` → false
            // (`SetRaidStatus`).
            if env.rng.next_int(20) != 0 {
                return false;
            }
            if let Some(raid) = env.world.nearby_raid(mob.block_position()) {
                if raid.first_wave_spawned && !raid.between_waves {
                    brain.set_default_activity(Activity::Raid);
                    brain.set_active_activity_if_possible(Activity::Raid);
                } else {
                    brain.set_default_activity(Activity::PreRaid);
                    brain.set_active_activity_if_possible(Activity::PreRaid);
                }
            }
            true
        },
    ))
}

/// `ResetRaidStatus.create()` (`ResetRaidStatus`): a 1/20 scan
/// that returns the villager to its schedule when no live raid is nearby
/// (`nearbyRaid == null || isStopped() || isLoss()`).
fn reset_raid_status() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "ResetRaidStatus",
        Vec::new(),
        |brain, mob, env, _| {
            if env.rng.next_int(20) != 0 {
                return false;
            }
            let reset = match env.world.nearby_raid(mob.block_position()) {
                None => true,
                Some(raid) => raid.stopped || raid.loss,
            };
            if reset {
                brain.set_default_activity(Activity::Idle);
                // `updateActivityFromSchedule(level.environmentAttributes(),
                // level.getGameTime(), body.position())`
                // (`ResetRaidStatus`).
                let scheduled = env.world.scheduled_activity().unwrap_or(Activity::Idle);
                brain.update_activity_from_schedule(env.world.game_time(), scheduled);
            }
            true
        },
    ))
}

/// `RingBell.create()` (`RingBell`): the 5% roll
/// (`nextFloat() <= 0.95F` → false) then, within 3 blocks of the claimed
/// MEETING_POINT and on a bell block, `attemptToRing`.
fn ring_bell() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "RingBell",
        vec![(MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent)],
        |brain, mob, env, _| {
            // `level.getRandom().nextFloat() <= 0.95F` → false
            // (`RingBell`).
            if env.rng.next_float() <= 0.95 {
                return false;
            }
            let Some(MemoryValue::BlockPos(pos)) =
                brain.get(MemoryModuleType::MeetingPoint).cloned()
            else {
                return false;
            };
            // `pos.closerThan(body.blockPosition(), 3.0)`
            // (`RingBell`).
            if block_pos_closer_than(pos, mob.block_position(), 3.0)
                && env.world.block_state(pos).block().name() == "minecraft:bell"
            {
                env.actions.push(AiAction::RingBell { pos });
            }
            true
        },
    ))
}

/// `SetHiddenState.create(seconds, closeEnoughDist)`
/// (`SetHiddenState`). A `OneShot` whose `ticksHidden` counter
/// survives the per-tick restart (`BehaviorBuilder.create` returns a
/// `OneShot` in vanilla too, `BehaviorBuilder`); the villager
/// stays hidden for `seconds * 20` ticks at the hiding place, or hands back
/// to the schedule when 300 ticks pass without arrival.
fn set_hidden_state(seconds: i32, close_enough_dist: i32) -> Box<dyn BehaviorControl> {
    let stay_hidden_ticks = seconds * 20;
    let ticks_hidden = std::sync::atomic::AtomicI32::new(0);
    Box::new(OneShot::new(
        "SetHiddenState",
        vec![
            (MemoryModuleType::HidingPlace, MemoryStatus::ValuePresent),
            (MemoryModuleType::HeardBellTime, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, timestamp| {
            let Some(MemoryValue::Long(time_triggered)) =
                brain.get(MemoryModuleType::HeardBellTime).cloned()
            else {
                return false;
            };
            let timed_out = time_triggered + 300 <= timestamp;
            let cur_hidden = ticks_hidden.load(std::sync::atomic::Ordering::Relaxed);
            if cur_hidden <= stay_hidden_ticks && !timed_out {
                if let Some(MemoryValue::BlockPos(hide_pos)) =
                    brain.get(MemoryModuleType::HidingPlace).cloned()
                {
                    // `hidePos.closerThan(body.blockPosition(),
                    // closeEnoughDist)` (`SetHiddenState`).
                    if block_pos_closer_than(
                        hide_pos,
                        mob.block_position(),
                        f64::from(close_enough_dist),
                    ) {
                        ticks_hidden.store(cur_hidden + 1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                true
            } else {
                // `heardBellTime.erase(); hidingPlace.erase();
                // updateActivityFromSchedule(...); ticksHidden.setValue(0)`
                // (`SetHiddenState`).
                brain.erase(MemoryModuleType::HeardBellTime);
                brain.erase(MemoryModuleType::HidingPlace);
                let scheduled = env.world.scheduled_activity().unwrap_or(Activity::Idle);
                brain.update_activity_from_schedule(env.world.game_time(), scheduled);
                ticks_hidden.store(0, std::sync::atomic::Ordering::Relaxed);
                true
            }
        },
    ))
}

/// `LocateHidingPlace.create(radius, speedModifier, closeEnoughDist)`
/// (`LocateHidingPlace`): a HOME POI within
/// `closeEnoughDist + 1` blocks, else a random HOME within `radius`, else
/// the claimed HOME memory; a hiding place that is not close enough gets a
/// walk target.
fn locate_hiding_place(radius: i32, speed: f32, close_enough_dist: i32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "LocateHidingPlace",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent),
            (MemoryModuleType::Home, MemoryStatus::Registered),
            (MemoryModuleType::HidingPlace, MemoryStatus::Registered),
            (MemoryModuleType::Path, MemoryStatus::Registered),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::BreedTarget, MemoryStatus::Registered),
            (MemoryModuleType::InteractionTarget, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let origin = mob.block_position();
            let close = f64::from(close_enough_dist);
            // `poiManager.find(HOME, p -> true, blockPosition(),
            // closeEnoughDist + 1, ANY)` then
            // `.filter(p -> p.closerToCenterThan(position, close))`
            // (`LocateHidingPlace`).
            let chosen = env
                .world
                .home_pois()
                .iter()
                .copied()
                .find(|p| block_pos_closer_than(*p, origin, close + 1.0))
                .filter(|p| poi_closer_to_center_than(*p, mob.pos, close))
                // `.or(() -> poiManager.getRandom(HOME, p -> true, ANY,
                // blockPosition(), radius, getRandom()))`.
                .or_else(|| {
                    let mut candidates: Vec<BlockPos> = env
                        .world
                        .home_pois()
                        .iter()
                        .copied()
                        .filter(|p| block_pos_closer_than(*p, origin, f64::from(radius)))
                        .collect();
                    // `Util.toShuffledList` — the same Fisher-Yates draw
                    // the raider's village walk uses.
                    for i in (1..candidates.len()).rev() {
                        let j = env.rng.next_int((i + 1) as i32) as usize;
                        candidates.swap(i, j);
                    }
                    candidates.into_iter().next()
                })
                // `.or(() -> getMemory(HOME).map(GlobalPos::pos))`
                // .
                .or_else(|| match brain.get(MemoryModuleType::Home) {
                    Some(MemoryValue::BlockPos(p)) => Some(*p),
                    _ => None,
                });
            if let Some(pos) = chosen {
                // `path.erase(); lookTarget.erase(); breedTarget.erase();
                // interactionTarget.erase()`.
                brain.erase(MemoryModuleType::Path);
                brain.erase(MemoryModuleType::LookTarget);
                brain.erase(MemoryModuleType::BreedTarget);
                brain.erase(MemoryModuleType::InteractionTarget);
                brain.set(MemoryModuleType::HidingPlace, MemoryValue::BlockPos(pos));
                // `if (!pos.closerToCenterThan(position,
                // closeEnoughDist)) walkTarget.set(new WalkTarget(pos,
                // speed, closeEnoughDist))`.
                if !poi_closer_to_center_than(pos, mob.pos, close) {
                    brain.set(
                        MemoryModuleType::WalkTarget,
                        MemoryValue::WalkTarget(WalkTarget {
                            target: LookTarget::block(pos),
                            speed_modifier: speed,
                            close_enough_dist: close_enough_dist,
                        }),
                    );
                }
            }
            true
        },
    ))
}

/// `BehaviorBuilder.sequence(triggerIf(raidExistsAndActive),
/// LocateHidingPlace.create(24, speed * 1.4, 1))`
/// (`VillagerGoalPackages`).
fn locate_hiding_place_if_raid_active() -> Box<dyn BehaviorControl> {
    Box::new(TriggerIf::new(
        raid_exists_and_active,
        locate_hiding_place(24, 0.5 * 1.4, 1),
    ))
}

/// `VillagerGoalPackages.raidExistsAndActive` (`VillagerGoalPackages`).
fn raid_exists_and_active(_brain: &Brain, mob: &PathMob, world: &dyn MobWorld) -> bool {
    world
        .nearby_raid(mob.block_position())
        .is_some_and(|raid| raid.active && !raid.victory && !raid.loss)
}

/// `VillagerGoalPackages.raidExistsAndNotVictory` (`VillagerGoalPackages`) —
/// vanilla predicate body is `raid != null && raid.isVictory()` despite the
/// name; ported as written.
fn raid_exists_and_not_victory(_brain: &Brain, mob: &PathMob, world: &dyn MobWorld) -> bool {
    world
        .nearby_raid(mob.block_position())
        .is_some_and(|raid| raid.victory)
}

/// `MoveToSkySeeingSpot.create(speedModifier)`
/// (`MoveToSkySeeingSpot`): when the villager cannot see the sky,
/// pick one of ten random nearby spots with nothing above it and walk there.
fn move_to_sky_seeing_spot(speed: f32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "MoveToSkySeeingSpot",
        vec![(MemoryModuleType::WalkTarget, MemoryStatus::ValueAbsent)],
        move |brain, mob, env, _| {
            // `if (level.canSeeSky(body.blockPosition())) return false;`
            // .
            if env.world.can_see_sky(mob.block_position()) {
                return false;
            }
            if let Some(pos) = outdoor_position(mob, env.world, env.rng) {
                // `walkTarget.set(new WalkTarget(pos, speedModifier, 0))`
                // .
                brain.set(
                    MemoryModuleType::WalkTarget,
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget::position(pos),
                        speed_modifier: speed,
                        close_enough_dist: 0,
                    }),
                );
            }
            true
        },
    ))
}

/// `MoveToSkySeeingSpot.getOutdoorPosition` — ten draws of
/// `nextInt(20) - 10` x/z and `nextInt(6) - 3` y around the body.
fn outdoor_position(
    mob: &PathMob,
    world: &dyn MobWorld,
    rng: &mut dyn RandomSource,
) -> Option<Vec3> {
    let pos = mob.block_position();
    for _ in 0..10 {
        let target = BlockPos::new(
            pos.x + rng.next_int(20) - 10,
            pos.y + rng.next_int(6) - 3,
            pos.z + rng.next_int(20) - 10,
        );
        if has_no_blocks_above(world, mob, target) {
            // `Vec3.atBottomCenterOf(randomPos)`.
            return Some(Vec3::new(
                target.x as f64 + 0.5,
                target.y as f64,
                target.z as f64 + 0.5,
            ));
        }
    }
    None
}

/// `MoveToSkySeeingSpot.hasNoBlocksAbove`:
/// `level.canSeeSky(target) && getHeightmapPos(MOTION_BLOCKING,
/// target).getY() <= body.getY()`.
fn has_no_blocks_above(world: &dyn MobWorld, mob: &PathMob, target: BlockPos) -> bool {
    world.can_see_sky(target)
        && f64::from(world.motion_blocking_height(target.x, target.z)) <= mob.pos.y
}

/// `CelebrateVillagersSurvivedRaid` (`CelebrateVillagersSurvivedRaid`):
/// the victory celebration — a 1/100 celebrate sound, a 1/200 firework
/// (when the sky is visible) and, on stop, the schedule hand-back.
fn celebrate_villagers_survived_raid(min_duration: i32, max_duration: i32) -> Box<dyn BehaviorControl> {
    let mut b = Behavior::new("CelebrateVillagersSurvivedRaid", Vec::new());
    b.min_duration = min_duration;
    b.max_duration = max_duration;
    // `checkExtraStartConditions`.
    b.extra_start = Box::new(|_, mob, world, _| {
        let pos = mob.block_position();
        world
            .nearby_raid(pos)
            .is_some_and(|raid| raid.victory && has_no_blocks_above(world, mob, pos))
    });
    // `canStillUse`: `currentRaid != null && !isStopped()`.
    b.can_still_use = Box::new(|_, mob, env, _| {
        env.world
            .nearby_raid(mob.block_position())
            .is_some_and(|raid| !raid.stopped)
    });
    // `tick`.
    b.on_tick = Box::new(|_, mob, env, _| {
        let celebrate = env.rng.next_int(100) == 0;
        let firework = env.rng.next_int(200) == 0;
        if celebrate {
            // `body.playCelebrateSound()` (`AbstractVillager`).
            env.actions.push(AiAction::MobSoundVoice {
                name: "minecraft:entity.villager.celebrate",
            });
        }
        if firework && has_no_blocks_above(env.world, mob, mob.block_position()) {
            // `Util.getRandom(DyeColor.values(), random)` then
            // `random.nextInt(3)`.
            let color = env.rng.next_int(16) as u8;
            let flight = env.rng.next_int(3) as u8;
            env.actions.push(AiAction::SpawnFirework { color, flight });
        }
    });
    // `stop`.
    b.on_stop = Box::new(|brain, _, env, _| {
        let scheduled = env.world.scheduled_activity().unwrap_or(Activity::Idle);
        brain.update_activity_from_schedule(env.world.game_time(), scheduled);
    });
    Box::new(b)
}

/// `GiveGiftToHero` (`GiveGiftToHero`) — the 600..6600-tick
/// gift behavior. The hero check is `NEAREST_VISIBLE_PLAYER` with
/// `hasEffect(HERO_OF_THE_VILLAGE)`; within 5 blocks and 20
/// ticks into the run the villager throws its profession's gift table
/// (`AiAction::GiveGift`), otherwise it walks to the player at 0.5 speed.
fn give_gift_to_hero(timeout: i32) -> Box<dyn BehaviorControl> {
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
    use std::sync::Arc;
    // `GiveGiftToHero`'s mutable fields: `timeUntilNextGift`
    // (starts at 600), `giftGivenDuringThisRun` and `timeSinceStart`. The
    // five `Behavior` callbacks are `Fn`, so the state lives behind
    // `Arc<Atomic…>` (one tick thread; `Relaxed` is enough).
    let time_until_next_gift = Arc::new(AtomicI32::new(600));
    let gift_given = Arc::new(AtomicBool::new(false));
    let time_since_start = Arc::new(AtomicI64::new(0));
    let mut b = Behavior::new(
        "GiveGiftToHero",
        vec![
            // `GiveGiftToHero`'s constructor (`GiveGiftToHero`): entry conditions.
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::InteractionTarget, MemoryStatus::Registered),
            (MemoryModuleType::NearestVisiblePlayer, MemoryStatus::ValuePresent),
        ],
    );
    b.min_duration = timeout;
    b.max_duration = timeout;
    // `GiveGiftToHero.checkExtraStartConditions` (`GiveGiftToHero`): the cooldown ticks down on
    // every failed check, so the first gift lands 600 ticks after the
    // behavior's first evaluation.
    let cooldown = time_until_next_gift.clone();
    b.extra_start = Box::new(move |brain, _, world, _| {
        if nearest_hero(brain, world).is_none() {
            return false;
        }
        let left = cooldown.load(Ordering::Relaxed);
        if left > 0 {
            cooldown.store(left - 1, Ordering::Relaxed);
            return false;
        }
        true
    });
    // `GiveGiftToHero.start` (`GiveGiftToHero`).
    let started_gift = gift_given.clone();
    let started_at = time_since_start.clone();
    b.on_start = Box::new(move |brain, _, env, timestamp| {
        started_gift.store(false, Ordering::Relaxed);
        started_at.store(timestamp, Ordering::Relaxed);
        if let Some(hero) = nearest_hero(brain, env.world) {
            brain.set(MemoryModuleType::InteractionTarget, MemoryValue::Entity(hero.id));
            brain.set(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(LookTarget::entity(&hero)),
            );
        }
    });
    // `GiveGiftToHero.canStillUse` (`GiveGiftToHero`): hero visible and no gift thrown yet.
    let running = gift_given.clone();
    b.can_still_use = Box::new(move |brain, _, env, _| {
        nearest_hero(brain, env.world).is_some() && !running.load(Ordering::Relaxed)
    });
    // `GiveGiftToHero.tick` (`GiveGiftToHero`).
    let ticking_gift = gift_given.clone();
    let ticking_start = time_since_start.clone();
    b.on_tick = Box::new(move |brain, mob, env, timestamp| {
        let Some(hero) = nearest_hero(brain, env.world) else { return };
        // `BehaviorUtils.lookAtEntity(villager, player)`.
        brain.set(
            MemoryModuleType::LookTarget,
            MemoryValue::LookTarget(LookTarget::entity(&hero)),
        );
        let since_start = ticking_start.load(Ordering::Relaxed);
        // `isWithinThrowingDistance` — `villagerPos.closerThan(playerPos,
        // 5.0)` (`GiveGiftToHero`).
        if block_pos_closer_than(mob.block_position(), hero.block_pos(), 5.0) {
            if timestamp - since_start > 20 {
                // `GiveGiftToHero.throwGift` (`GiveGiftToHero`): the table was resolved from the
                // villager data by the server (`villager_gift_table`).
                env.actions.push(AiAction::GiveGift {
                    player: hero.id,
                    table: mob.villager_gift_table,
                });
                ticking_gift.store(true, Ordering::Relaxed);
            }
        } else {
            // `BehaviorUtils.setWalkAndLookTargetMemories(villager, player,
            // 0.5F, 5)` (`GiveGiftToHero`).
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&hero),
                    speed_modifier: 0.5,
                    close_enough_dist: 5,
                }),
            );
        }
    });
    // `GiveGiftToHero.stop` (`GiveGiftToHero`): the next gift is 600 +
    // r(6001) ticks away.
    let stopped_cooldown = time_until_next_gift;
    b.on_stop = Box::new(move |brain, _, env, _| {
        stopped_cooldown.store(600 + env.rng.next_int(6001), Ordering::Relaxed);
        brain.erase(MemoryModuleType::InteractionTarget);
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::LookTarget);
    });
    Box::new(b)
}

/// `GiveGiftToHero.getNearestTargetableHero` (`GiveGiftToHero`): the
/// `NEAREST_VISIBLE_PLAYER` memory filtered by the hero effect.
fn nearest_hero(brain: &Brain, world: &dyn MobWorld) -> Option<EntityRef> {
    let id = brain.get_entity(MemoryModuleType::NearestVisiblePlayer)?;
    if !world.player_has_hero_of_the_village(id) {
        return None;
    }
    world.entity_ref(id)
}

/// `Vec3i.closerThan(Vec3i, distance)` — `distSqr(pos) < distance²` with
/// `distSqr` measuring corner to corner (`Vec3i`).
fn block_pos_closer_than(a: BlockPos, b: BlockPos, distance: f64) -> bool {
    let dx = (a.x - b.x) as f64;
    let dy = (a.y - b.y) as f64;
    let dz = (a.z - b.z) as f64;
    dx * dx + dy * dy + dz * dz < distance * distance
}

/// `Vec3i.closerToCenterThan(Position, distance)` — the block centre to the
/// body position (`Vec3i`).
fn poi_closer_to_center_than(pos: BlockPos, body: Vec3, distance: f64) -> bool {
    let dx = pos.x as f64 + 0.5 - body.x;
    let dy = pos.y as f64 + 0.5 - body.y;
    let dz = pos.z as f64 + 0.5 - body.z;
    dx * dx + dy * dy + dz * dz < distance * distance
}

/// `VillagerCalmDown` (`VillagerCalmDown`) —
/// `SAFE_DISTANCE_FROM_DANGER = 36` (squared).
fn villager_calm_down() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "VillagerCalmDown",
        vec![
            (MemoryModuleType::HurtBy, MemoryStatus::Registered),
            (MemoryModuleType::HurtByEntity, MemoryStatus::Registered),
            (MemoryModuleType::NearestHostile, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let hurt_by = brain.has_memory(MemoryModuleType::HurtBy);
            let hostile = brain.has_memory(MemoryModuleType::NearestHostile);
            let hurt_entity_near = brain
                .get_entity(MemoryModuleType::HurtByEntity)
                .and_then(|id| env.entity(id))
                .map(|e| mob.distance_to_sqr_ref(&e) <= 36.0)
                .unwrap_or(false);
            if !hurt_by && !hostile && !hurt_entity_near {
                brain.erase(MemoryModuleType::HurtBy);
                brain.erase(MemoryModuleType::HurtByEntity);
                // `body.getBrain().updateActivityFromSchedule(level.environmentAttributes(),
                // level.getGameTime(), body.position())` (`VillagerCalmDown`): the
                // throttled schedule update (20 ticks, `Brain`), not a forced
                // default. A forced Idle every tick overrode Work and stopped WorkAtPoi.
                let scheduled = env.world.scheduled_activity().unwrap_or(Activity::Idle);
                brain.update_activity_from_schedule(env.world.game_time(), scheduled);
            }
            true
        },
    ))
}

/// `StrollAroundPoi.create(memoryType, speed, maxDistanceFromPoi)`
/// (`StrollAroundPoi`) — one stroll every 180 ticks while inside
/// the POI radius.
fn stroll_around_poi(
    mem: MemoryModuleType,
    speed: f32,
    max_distance_from_poi: i32,
) -> Box<dyn BehaviorControl> {
    let next_ok_start = std::sync::atomic::AtomicI64::new(0);
    Box::new(OneShot::new(
        "StrollAroundPoi",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (mem, MemoryStatus::ValuePresent),
        ],
        move |brain, mob, env, timestamp| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(mem).cloned() else {
                return false;
            };
            let center = Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5);
            let dx = mob.pos.x - center.x;
            let dy = mob.pos.y - center.y;
            let dz = mob.pos.z - center.z;
            if (dx * dx + dy * dy + dz * dz).sqrt() > max_distance_from_poi as f64 {
                return false;
            }
            if timestamp <= next_ok_start.load(std::sync::atomic::Ordering::Relaxed) {
                return true;
            }
            let land = mc_ai::util::LandRandomPos::get_pos(mob, env.world, env.rng, 8, 6);
            brain.set_or_erase(
                MemoryModuleType::WalkTarget,
                land.map(|p| {
                    MemoryValue::WalkTarget(WalkTarget {
                        target: LookTarget::block(BlockPos::new(
                            mc_ai::mth::floor_f64(p.x),
                            mc_ai::mth::floor_f64(p.y),
                            mc_ai::mth::floor_f64(p.z),
                        )),
                        speed_modifier: speed,
                        close_enough_dist: 1,
                    })
                }),
            );
            next_ok_start.store(timestamp + 180, std::sync::atomic::Ordering::Relaxed);
            true
        },
    ))
}

/// `SocializeAtBell.create()` (`SocializeAtBell`) — a 1/100 roll
/// while within 4.0 of the meeting point picks a visible villager within 32
/// to walk/look at (`SPEED_MODIFIER = 0.3`).
fn socialize_at_bell() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "SocializeAtBell",
        vec![
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
            (MemoryModuleType::LookTarget, MemoryStatus::Registered),
            (MemoryModuleType::MeetingPoint, MemoryStatus::ValuePresent),
            (MemoryModuleType::NearestVisibleLivingEntities, MemoryStatus::ValuePresent),
            (MemoryModuleType::InteractionTarget, MemoryStatus::ValueAbsent),
        ],
        move |brain, mob, env, _| {
            let Some(MemoryValue::BlockPos(p)) = brain.get(MemoryModuleType::MeetingPoint).cloned()
            else {
                return false;
            };
            if env.rng.next_int(100) != 0 {
                return false;
            }
            let center = Vec3::new(p.x as f64 + 0.5, p.y as f64 + 0.5, p.z as f64 + 0.5);
            let dx = mob.pos.x - center.x;
            let dy = mob.pos.y - center.y;
            let dz = mob.pos.z - center.z;
            if (dx * dx + dy * dy + dz * dz).sqrt() > 4.0 {
                return false;
            }
            let Some(MemoryValue::NearestVisible(nv)) =
                brain.get(MemoryModuleType::NearestVisibleLivingEntities).cloned()
            else {
                return false;
            };
            let Some(target) =
                nv.find_closest(env.world, |e| is_villager(e) && mob.distance_to_sqr_ref(e) <= 32.0)
            else {
                return false;
            };
            brain.set(MemoryModuleType::InteractionTarget, MemoryValue::Entity(target.id));
            brain.set(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(LookTarget::entity(&target)),
            );
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&target),
                    speed_modifier: 0.3,
                    close_enough_dist: 1,
                }),
            );
            true
        },
    ))
}

/// `PlayTagWithOtherKids.create()` (`PlayTagWithOtherKids`) — a baby
/// chases the nearest other visible baby villager; on reaching it (≤ 1.5) the
/// chase ends (the vanilla tag swap). The full tag bookkeeping (the
/// `chased`/`avoid` sets) is not modelled.
fn play_tag_with_other_kids() -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "PlayTagWithOtherKids",
        vec![
            (MemoryModuleType::VisibleVillagerBabies, MemoryStatus::ValuePresent),
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let Some(MemoryValue::EntityList(babies)) =
                brain.get(MemoryModuleType::VisibleVillagerBabies).cloned()
            else {
                return false;
            };
            if let Some(MemoryValue::WalkTarget(WalkTarget { target, .. })) =
                brain.get(MemoryModuleType::WalkTarget)
            {
                if let Some(id) = target.entity_id {
                    if let Some(e) = env.entity(id) {
                        if mob.distance_to_sqr_ref(&e) <= 2.25 {
                            brain.erase(MemoryModuleType::WalkTarget);
                            return false;
                        }
                        return true;
                    }
                }
            }
            let target = babies
                .iter()
                .filter_map(|&id| env.entity(id))
                .filter(|e| is_villager(e) && mob.distance_to_sqr_ref(e) <= 64.0)
                .min_by(|a, b| {
                    mob.distance_to_sqr_ref(a)
                        .partial_cmp(&mob.distance_to_sqr_ref(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            let Some(e) = target else { return false };
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&e),
                    speed_modifier: INTERACT_SPEED_MODIFIER,
                    close_enough_dist: 1,
                }),
            );
            true
        },
    ))
}

/// The walk half of `VillagerMakeLove` (`VillagerMakeLove`):
/// walk to the `BREED_TARGET` partner. The server-side extra runs the
/// `canBreed` checks and the birth.
fn villager_make_love(speed: f32, close: i32) -> Box<dyn BehaviorControl> {
    Box::new(OneShot::new(
        "VillagerMakeLove",
        vec![
            (MemoryModuleType::BreedTarget, MemoryStatus::ValuePresent),
            (MemoryModuleType::WalkTarget, MemoryStatus::Registered),
        ],
        move |brain, mob, env, _| {
            let Some(id) = brain.get_entity(MemoryModuleType::BreedTarget) else {
                return false;
            };
            let Some(partner) = env.entity(id) else {
                brain.erase(MemoryModuleType::BreedTarget);
                return false;
            };
            if let Some(MemoryValue::WalkTarget(WalkTarget { target, .. })) =
                brain.get(MemoryModuleType::WalkTarget)
            {
                if target.entity_id == Some(id) {
                    return true;
                }
            }
            let _ = mob;
            brain.set(
                MemoryModuleType::LookTarget,
                MemoryValue::LookTarget(LookTarget::entity(&partner)),
            );
            brain.set(
                MemoryModuleType::WalkTarget,
                MemoryValue::WalkTarget(WalkTarget {
                    target: LookTarget::entity_walk(&partner),
                    speed_modifier: speed,
                    close_enough_dist: close,
                }),
            );
            true
        },
    ))
}

#[cfg(test)]
mod play_gate_tests {
    use super::*;
    use mc_ai::control::Controls;
    use mc_ai::navigation::PathNavigation;
    use mc_ai::random::SimpleRng;
    use mc_ai::world::GridWorld;

    fn run(brain: &mut Brain, world: &GridWorld, ts: i64) -> bool {
        let mut behavior = play_run_one();
        let mut mob = PathMob::default();
        let mut nav = PathNavigation::ground(16.0);
        let mut controls = Controls::default();
        let mut actions = Vec::new();
        let mut rng = SimpleRng::new(1);
        let mut env = BrainEnv {
            world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            rng: &mut rng,
        };
        behavior.try_start(brain, &mut mob, &mut env, ts)
    }

    fn world() -> GridWorld {
        let mut w = GridWorld::new();
        w.stone_floor(-4, -4, 4, 4, 0);
        w
    }

    fn play_brain() -> Brain {
        let mut brain = Brain::new();
        brain.register_memory(MemoryModuleType::VisibleVillagerBabies);
        brain.register_memory(MemoryModuleType::WalkTarget);
        brain.register_memory(MemoryModuleType::LookTarget);
        brain.register_memory(MemoryModuleType::InteractionTarget);
        brain.register_memory(MemoryModuleType::NearestVisibleLivingEntities);
        brain
    }

    /// `new RunOne(ImmutableMap.of(MemoryModuleType.VISIBLE_VILLAGER_BABIES,
    /// MemoryStatus.VALUE_ABSENT), …)` (`VillagerGoalPackages`): another baby in
    /// sight gates the whole group off; an absent list lets it start.
    #[test]
    fn a_visible_baby_blocks_the_play_interactions() {
        let mut gated = play_brain();
        gated.set(
            MemoryModuleType::VisibleVillagerBabies,
            MemoryValue::EntityList(vec![9]),
        );
        assert!(
            !run(&mut gated, &world(), 100),
            "a visible baby gates the group off"
        );

        let mut free = play_brain();
        // `VillagerBabiesSensor` never stores an empty list (`Brain`): no baby in
        // sight means the memory is absent.
        assert!(free.check_memory(MemoryModuleType::VisibleVillagerBabies, MemoryStatus::ValueAbsent));
        assert!(
            run(&mut free, &world(), 100),
            "an absent baby list lets the group run"
        );
    }
}

#[cfg(test)]
mod block_memory_walk_tests {
    use super::*;
    use mc_ai::control::Controls;
    use mc_ai::navigation::PathNavigation;
    use mc_ai::random::SimpleRng;
    use mc_ai::world::GridWorld;

    fn drive(
        behavior: &mut dyn BehaviorControl,
        brain: &mut Brain,
        world: &GridWorld,
        mob: &mut PathMob,
        ts: i64,
    ) -> Vec<AiAction> {
        let mut nav = PathNavigation::ground(16.0);
        let mut controls = Controls::default();
        let mut actions = Vec::new();
        let mut rng = SimpleRng::new(1);
        let mut env = BrainEnv {
            world,
            nav: &mut nav,
            controls: &mut controls,
            actions: &mut actions,
            rng: &mut rng,
        };
        behavior.try_start(brain, mob, &mut env, ts);
        actions
    }

    /// `SetWalkTargetFromBlockMemory(MEETING_POINT, speed, 6, 100, 200)`
    /// (`VillagerGoalPackages`): the walk target is the bell block with `closeEnoughDist`
    /// 6 (`SetWalkTargetFromBlockMemory`), not a bare `GoToTargetLocation`.
    #[test]
    fn the_meet_package_walks_to_the_bell_block_with_distance_six() {
        let mut world = GridWorld::new();
        world.stone_floor(-4, -4, 12, 4, 0);
        let mut brain = Brain::new();
        brain.register_memory(MemoryModuleType::MeetingPoint);
        brain.register_memory(MemoryModuleType::WalkTarget);
        brain.register_memory(MemoryModuleType::CantReachWalkTargetSince);
        let bell = BlockPos::new(10, 1, 0);
        brain.set(MemoryModuleType::MeetingPoint, MemoryValue::BlockPos(bell));
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(0.5, 1.0, 0.5);
        mob.on_ground = true;
        let mut behavior =
            set_walk_target_from_block_memory(MemoryModuleType::MeetingPoint, 0.5, 6, 100, 200);
        let _ = drive(&mut behavior, &mut brain, &world, &mut mob, 100);
        match brain.get(MemoryModuleType::WalkTarget) {
            Some(MemoryValue::WalkTarget(t)) => {
                assert_eq!(t.close_enough_dist, 6, "`closeEnoughDist` 6");
                assert_eq!(t.target.block_pos, bell, "the target is the bell block");
                assert_eq!(t.speed_modifier, 0.5, "`speedModifier` 0.5");
            }
            other => panic!("no walk target set ({other:?})"),
        }
    }

    /// `GoToPotentialJobSite` (CORE moment 7, `VillagerGoalPackages`):
    /// while a `POTENTIAL_JOB_SITE` claim is held, the walk target is
    /// (re)posted at the claimed block with close 2 every time a
    /// competing behaviour has erased it — the claim walk must not
    /// depend on the one target `AcquirePoi` posted when claiming.
    #[test]
    fn go_to_potential_job_site_reposts_the_claim_walk_after_an_erase() {
        let mut world = GridWorld::new();
        world.stone_floor(-4, -4, 12, 4, 0);
        let mut brain = Brain::new();
        brain.register_memory(MemoryModuleType::PotentialJobSite);
        brain.register_memory(MemoryModuleType::WalkTarget);
        brain.register_memory(MemoryModuleType::CantReachWalkTargetSince);
        let site = BlockPos::new(10, 1, 0);
        brain.set(MemoryModuleType::PotentialJobSite, MemoryValue::BlockPos(site));
        let mut mob = PathMob::default();
        mob.pos = Vec3::new(0.5, 1.0, 0.5);
        mob.on_ground = true;
        let mut behavior = go_to_potential_job_site();
        let _ = drive(&mut behavior, &mut brain, &world, &mut mob, 100);
        match brain.get(MemoryModuleType::WalkTarget) {
            Some(MemoryValue::WalkTarget(t)) => {
                assert_eq!(t.close_enough_dist, 2, "`closeEnoughDist` 2");
                assert_eq!(t.target.block_pos, site, "the target is the claimed site");
                assert_eq!(t.speed_modifier, 0.5, "`speedModifier` 0.5");
            }
            other => panic!("no walk target set ({other:?})"),
        }
        // A competing behaviour erases the target; the next CORE tick
        // must post it again while the claim stands.
        brain.erase(MemoryModuleType::WalkTarget);
        let _ = drive(&mut behavior, &mut brain, &world, &mut mob, 101);
        match brain.get(MemoryModuleType::WalkTarget) {
            Some(MemoryValue::WalkTarget(t)) => {
                assert_eq!(t.target.block_pos, site, "the claim walk is re-posted");
            }
            other => panic!("claim walk not re-posted ({other:?})"),
        }
    }
}
