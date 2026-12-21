//! Villager per-tick extras: job-site acquisition/restock **and** the
//! server-side half of the deferred brain slice (schedule, HOME/MEETING
//! POIs, sleeping, panics, breeding, gossip).
//!
//! Vanilla anchors:
//! - `AcquirePoi` (`AcquirePoi`)
//!   as wired by `VillagerGoalPackages.getCorePackage`
//!   (`VillagerGoalPackages`): an adult villager without a
//!   `JOB_SITE` memory scans `SCAN_RANGE` for the job site its profession
//!   accepts and claims the ticket. The scan is throttled: the first call
//!   arms `nextScheduledStart`, then one scan runs every `20 + r(20)` game
//!   ticks (`AcquirePoi`). The same throttle pattern claims the
//!   `HOME` bed (filtered by `validateBedPoi`) and the
//!   `MEETING_POINT` bell.
//! - `VillagerProfession` (`VillagerProfession`): the
//!   unemployed accept any `#acquirable_job_site`, every employed profession
//!   only the POI type named after it (`register(name, jobSite, …)` derives
//!   `heldJobSite`/`acquirableJobSite` from one POI type).
//! - `AssignProfessionFromJobSite` (`AssignProfessionFromJobSite`):
//!   an unemployed villager adopts the claimed POI's type as its profession
//!   and re-rolls its trades.
//! - `WorkAtPoi` (`WorkAtPoi`): the villager works — and only
//!   there restocks — while standing within 1.73 of its claimed job site.
//! - `Villager.shouldRestock` / `restock` (`Villager`):
//!   `allowedToRestock` (first restock of the day, then fewer than two and
//!   2400 ticks apart, with the half-day rollover) and `needsToRestock`
//!   (some offer's `uses > 0`, `MerchantOffer`); `restock`
//!   updates demand, resets every offer's uses and stamps the game time.
//! - The schedule (`villager_schedule.json`, `Brain`
//!   `updateActivityFromSchedule`), `SleepInBed`/`WakeUp`
//!   (`SleepInBed`, `WakeUp`), the panic trigger's golem
//!   call (`VillagerPanicTrigger`), `VillagerMakeLove`
//!   (`VillagerMakeLove`), `Villager.spawnGolemIfNeeded`
//!   (`Villager`) and the gossip lifecycle
//!   (`Villager`, `GossipContainer`) — the movement half
//!   of every behavior lives in the brain (`villager_brain.rs`); the state
//!   writes that need `&mut Server` land here.
//!
//! Cost: one entity read per villager per tick for the two snapshots; every
//! POI scan is throttled (`20 + r(20)` ticks) and bounded by
//! [`POI_SENSOR_RANGE`]; the sleep/panic/breed checks are memory + block
//! reads on a handful of positions; the gossip decay runs once per 24000
//! ticks. No per-tick allocation outside the throttled branches.

use mc_ai::brain::{Activity, Brain, LookTarget, MemoryModuleType, MemorySlot, MemoryValue, WalkTarget};
use mc_ai::world::DisplayOffer;
use mc_protocol::item::ItemStack;
use rustc_hash::FxHashMap;
use mc_data::math::{Aabb, BlockPos, Vec3};

use beichen_player::entity::living::{MobData, MobVariant, SLOT_MAINHAND};
use beichen_player::Player;
use beichen_player::entity::store::EntData;
use beichen_gameplay_world::sleep::set_bed_occupied;
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use crate::host::MobOps as _;
use beichen_player::entity::gossip::{GossipContainer, GossipType};
use beichen_world::list_container::ListBackedContainer;
use beichen_state::misc_state::SoundSource;

/// `AcquirePoi.SCAN_RANGE` — the job-site search radius.
const POI_SENSOR_RANGE: i32 = 48;
/// `Villager`'s restock cooldown (`2400` game ticks).
const RESTOCK_COOLDOWN: i64 = 2400;
/// `Villager.shouldRestock`'s half-day rollover (`+12000` ticks).
const HALF_DAY: i64 = 12000;
/// `WorkAtPoi.CHECK_COOLDOWN` (`WorkAtPoi`) — the work step's
/// attempt throttle.
const WORK_CHECK_COOLDOWN: i64 = 300;
/// `WorkAtPoi`'s `DISTANCE` — how close the villager must stand to work.
const WORK_DISTANCE: f64 = 1.73;

/// The per-tick villager state read in one entity lookup.
struct Snapshot {
    /// Physics center (`BlockPos` source for the POI sweep).
    center: Vec3,
    /// `Entity.position()` — the wire/feet position `WorkAtPoi` measures.
    feet: Vec3,
    /// `VillagerData.profession == NONE` (`VillagerProfession`).
    unemployed: bool,
    /// The `JOB_SITE` brain memory.
    job_site: Option<(i32, i32, i32)>,
    /// `AcquirePoi`'s `nextScheduledStart`.
    rescan_at: i64,
    /// `Villager.lastRestockGameTime` / `numberOfRestocksToday`.
    last_restock: i64,
    restocks: i32,
    /// `Villager.lastRestockCheckDay` (`Villager`).
    last_restock_check_day: i64,
    /// `WorkAtPoi.lastCheck` (`WorkAtPoi`).
    last_work_check: i64,
    /// `Villager.getVillagerXp()` (`Villager`), read by
    /// `PoiCompetitorScan` and `ResetProfession`.
    xp: i32,
    /// `MemoryModuleType.POTENTIAL_JOB_SITE` — a POI the villager took a
    /// ticket on in `AcquirePoi` but has not accepted yet
    /// (`AcquirePoi`, `AssignProfessionFromJobSite`).
    potential_job_site: Option<(i32, i32, i32)>,
}

fn snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<Snapshot> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let beichen_player::entity::living::MobVariant::Villager {
        profession,
        job_site,
        next_job_site_scan,
        last_restock,
        restocks_today,
        last_restock_check_day,
        last_work_check,
        xp,
        potential_job_site,
        ..
    } = &mob.variant
    else {
        return None;
    };
    Some(Snapshot {
        center: e.pos,
        feet: e.feet_pos(),
        unemployed: short(profession) == "none",
        job_site: *job_site,
        rescan_at: *next_job_site_scan,
        last_restock: *last_restock,
        restocks: *restocks_today,
        last_restock_check_day: *last_restock_check_day,
        last_work_check: *last_work_check,
        xp: *xp,
        potential_job_site: *potential_job_site,
    })
}

/// Wake nearby unemployed adults after workstation placement; discard notifications
/// even when the opt-in behaviour is disabled. Empty queues do not query entities.
pub fn drain_job_site_notifications(server: &mut beichen_state::ServerState) {
    let enabled = server
        .core().knobs
        .beichen
        .villagers
        .rescan_when_workstation_placed;
    for li in 0..server.worlds().levels.len() {
        if !enabled {
            server.worlds_mut().levels[li].poi.job_site_added.clear();
            continue;
        }
        if server.worlds().levels[li].poi.job_site_added.is_empty() {
            continue;
        }
        let level = server.worlds().levels[li].id;
        let now = server.worlds().levels[li].world_ticks.game_time();
        let mut added = std::mem::take(&mut server.worlds_mut().levels[li].poi.job_site_added);
        let range = f64::from(POI_SENSOR_RANGE);
        for pos in added.drain(..) {
            let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            let lo = Vec3::new(center.x - range, center.y - range, center.z - range);
            let hi = Vec3::new(center.x + range, center.y + range, center.z + range);
            for eid in store_mobs_in_box_ordered(server, level, lo, hi) {
                let Some(e) = server.entity_of(eid) else {
                    continue;
                };
                let EntData::Mob(mob) = &e.data else { continue };
                let MobVariant::Villager { profession, .. } = &mob.variant else {
                    continue;
                };
                if mob.age < 0 || short(profession) != "none" {
                    continue;
                }
                let feet = e.feet_pos();
                let dx = feet.x - center.x;
                let dy = feet.y - center.y;
                let dz = feet.z - center.z;
                if dx * dx + dy * dy + dz * dz <= range * range {
                    write_rescan_at(server, eid, now);
                }
            }
        }
        server.worlds_mut().levels[li].poi.job_site_added = added;
    }
}

/// The per-tick villager extra (`tick_mob`'s `post_travel` hook) — the
/// job-site/restock slice plus the deferred brain slice below.
pub fn post_travel(server: &mut beichen_state::ServerState, eid: i32) {
    unhappy_step(server, eid);
    raid_splash_step(server, eid);
    // The CORE package's POI behaviours, in their priority order
    // (`VillagerGoalPackages`): `AcquirePoi` (6) writes
    // POTENTIAL_JOB_SITE, `AssignProfessionFromJobSite` (10) moves it into
    // JOB_SITE, and `WorkAtPoi`/restock read JOB_SITE.
    acquire_potential_job_site(server, eid);
    // `PoiCompetitorScan` (CORE moment 2) and `YieldJobSite` (CORE moment 8)
    // resolve who keeps a contested claim before the profession assignment.
    poi_competitor_scan(server, eid);
    yield_job_site(server, eid);
    assign_profession_from_job_site(server, eid);
    work_at_poi_and_restock(server, eid);
    villager_tick(server, eid);
    // Run `ResetProfession` after `villager_tick` (`validate_pois`) so a lost
    // job site drops the profession on the same tick instead of lagging by 1.
    reset_profession(server, eid);
}

/// `Villager.customServerAiStep`'s raid cue (`Villager`):
/// `if (!this.isNoAi() && this.random.nextInt(100) == 0)` then the raid at the
/// villager's block position decides; an active, unfinished raid broadcasts
/// entity event 42 (`addParticlesAroundSelf(ParticleTypes.SPLASH)`,
/// `Villager`).
///
/// The roll is drawn on the villager's own stream once per active tick —
/// vanilla short-circuits on `isNoAi()` before drawing, so a no-AI villager
/// consumes nothing here.
fn raid_splash_step(server: &mut beichen_state::ServerState, eid: i32) {
    let (level, no_ai) = match server.entity_of(eid) {
        Some(e) => {
            let no_ai = matches!(&e.data, EntData::Mob(m) if m.no_ai);
            (e.level, no_ai)
        }
        None => return,
    };
    if no_ai {
        return;
    }
    let roll = crate::entities::with_entity_random(server, eid, |_, rng| rng.next_int(100));
    if roll != 0 {
        return;
    }
    let Some(pos) = server.entity_of(eid).map(|e| e.feet_pos()) else { return };
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let Some(raid_id) = crate::raids::get_raid_at(server, level, block) else { return };
    let celebration = crate::raids::get(server, level, raid_id)
        .map(|r| r.is_active() && !r.is_over())
        .unwrap_or(false);
    if celebration {
        crate::entities::broadcast_entity_event(
            server,
            eid,
            mc_data::entity_event::VILLAGER_SWEAT,
        );
    }
}

/// `Villager.setUnhappy` (`Villager`) — the 40-tick unhappy
/// counter (`DATA_UNHAPPY_COUNTER`) and, off the client, `makeSound(VILLAGER_NO)`.
pub fn set_unhappy(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        // `setUnhappyCounter` → `entityData.set(DATA_UNHAPPY_COUNTER, 40)`
        // (`AbstractVillager`): the counter is STORED synched data,
        // and only a differing value is dirty (`SynchedEntityData`).
        let before = e.meta_value_at(VILLAGER_UNHAPPY);
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager { unhappy, .. } =
                &mut mob.variant
            {
                *unhappy = 40;
            }
        }
        e.push_meta_if_changed(VILLAGER_UNHAPPY, before);
    }
    // `makeSound(SoundEvents.VILLAGER_NO)` (`Villager`): the volume is
    // `getSoundVolume()` = 1.0 and the pitch is `getVoicePitch()`.
    let pitch = crate::mobs::voice_pitch(server, eid);
    crate::mobs::interact::play_mob_sound(server, eid, "minecraft:entity.villager.no", 1.0, pitch);
}

/// `Villager.DATA_UNHAPPY_COUNTER` (`AbstractVillager` define,
///  accessors, default 0): wire index 18 after `AgeableMob`'s
/// `DATA_BABY_ID`(16)/`AGE_LOCKED`(17).
const VILLAGER_UNHAPPY: u8 = 18;
/// `Villager.DATA_VILLAGER_TYPE`-carrying `DATA_VILLAGER_DATA`, index 19.
const VILLAGER_DATA: u8 = 19;
/// `Villager.DATA_VILLAGER_DATA_FINALIZED`, index 20.
const VILLAGER_DATA_FINALIZED: u8 = 20;

/// `Villager.tick`'s unhappy decrement (`Villager`): the counter
/// ticks down one a tick and every decrement is an `entityData.set` that marks
/// the slot dirty, so the client sees the head-shake end when it reaches 0.
fn unhappy_step(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        let before = e.meta_value_at(VILLAGER_UNHAPPY);
        let ticked = if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager { unhappy, .. } =
                &mut mob.variant
            {
                if *unhappy > 0 {
                    *unhappy -= 1;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if ticked {
            e.push_meta_if_changed(VILLAGER_UNHAPPY, before);
        }
    }
}

/// The store mobs of `level` whose activation cell meets the `lo..hi` box, in store order: the order a walk over the
/// whole level's entity store visits them (the first-match and tie rules of the villager scans depend on it).
fn store_mobs_in_box_ordered(server: &mut beichen_state::ServerState, level: LevelId, lo: Vec3, hi: Vec3) -> Vec<i32> {
    let mut eids = Vec::new();
    crate::mobs::visit_store_mobs_in_box(server, level, lo, hi, |t| eids.push(t));
    let store = &server.level(level).entities;
    eids.sort_unstable_by_key(|&t| store.position_of(t));
    eids
}

/// One claimant in a `PoiCompetitorScan` reduction: the villager's entity id and its `VillagerXp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Claimant {
    eid: i32,
    xp: i32,
}

/// `PoiCompetitorScan.selectWinner` (`PoiCompetitorScan`): the first claimant
/// keeps the site only with a strictly higher `VillagerXp`; otherwise the second one wins, so a tie goes to the later claimant.
/// Returns `(winner, loser)`; the caller erases the loser's `JOB_SITE`.
fn select_winner(first: Claimant, second: Claimant) -> (Claimant, Claimant) {
    if first.xp > second.xp {
        (first, second)
    } else {
        (second, first)
    }
}

/// `PoiCompetitorScan.create` (`PoiCompetitorScan`): `reduce(body,
/// selectWinner)` over the rivals in `NEAREST_LIVING_ENTITIES` order, starting from the scanning villager. Returns the winner
/// and every loser in the order the reduction produces them. Each comparison erases its loser's `JOB_SITE`, so a claimant
/// that an intermediate winner beats loses its claim too, not only the scanning villager.
fn competition(scanner: Claimant, rivals: &[Claimant]) -> (Claimant, Vec<Claimant>) {
    let mut winner = scanner;
    let mut losers = Vec::with_capacity(rivals.len());
    for &rival in rivals {
        let (kept, lost) = select_winner(winner, rival);
        winner = kept;
        losers.push(lost);
    }
    (winner, losers)
}

/// `PoiCompetitorScan` (`PoiCompetitorScan`) — CORE moment 2
/// (`VillagerGoalPackages`).
///
/// Every villager holding a `JOB_SITE` looks at the villagers in its `NEAREST_LIVING_ENTITIES` memory that claim the SAME
/// `GlobalPos` (`competesForSameJobsite`, `PoiCompetitorScan`) with a profession whose `heldJobSite` matches the POI
/// (`hasMatchingProfession`). The reduction in [`competition`] keeps the one with the higher `VillagerXp`, and every
/// loser's `JOB_SITE` memory is erased.
///
/// The port's `NEAREST_LIVING_ENTITIES` sensor is the live entity list; the scan therefore uses the level's villagers within
/// the sensor radius.
fn poi_competitor_scan(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some(snap) = snapshot(server, eid) else { return };
    let Some(site) = snap.job_site else { return };
    // O(1) fast path: when <= 1 live villager in this level claims `site`, no
    // rival can exist (skips POI lookup, 48-block spatial query, and sort).
    crate::mobs::ensure_mob_snapshot(server, level);
    if !server.mob_ai().contested_job_sites.contains(&site) {
        return;
    }
    // `level.getPoiManager().getType(pos.pos())` — no POI type,
    // no scan.
    let Some(poi_name) = server
        .level_mut(level)
        .poi
        .get_type(BlockPos::new(site.0, site.1, site.2))
        .map(|t| t.name)
    else {
        return;
    };
    // The port's `NEAREST_LIVING_ENTITIES` stand-in: every villager in the sensor radius (`NEAREST_LIVING_ENTITIES`
    // is filled by `NearestVisibleLivingEntitiesSensor`, radius 8–16 in vanilla). The store mob index yields the
    // cell-coarse candidates over the sensor box (`Level.getEntitiesOfClass`'s AABB walk, as the pufferfish scan does);
    // the sphere test below is exact, so the box only prunes.
    let center = snap.center;
    let radius = POI_SENSOR_RANGE as f64;
    let mut rivals: Vec<Claimant> = Vec::new();
    let lo = Vec3::new(center.x - radius, center.y - radius, center.z - radius);
    let hi = Vec3::new(center.x + radius, center.y + radius, center.z + radius);
    let candidates = store_mobs_in_box_ordered(server, level, lo, hi);
    for other_eid in candidates {
        if other_eid == eid {
            continue;
        }
        let Some(other) = server.entity_of(other_eid) else { continue };
        let EntData::Mob(mob) = &other.data else { continue };
        let beichen_player::entity::living::MobVariant::Villager {
            job_site,
            profession,
            xp,
            ..
        } = &mob.variant
        else {
            continue;
        };
        // `pos.equals(jobSite.get())` (`PoiCompetitorScan`).
        if *job_site != Some(site) {
            continue;
        }
        // `hasMatchingProfession(poiType, profession)` (`PoiCompetitorScan`).
        if short(profession) != short(poi_name) {
            continue;
        }
        let d = other.pos;
        let dx = d.x - center.x;
        let dy = d.y - center.y;
        let dz = d.z - center.z;
        if dx * dx + dy * dy + dz * dz > radius * radius {
            continue;
        }
        if mob.living.dead {
            continue;
        }
        rivals.push(Claimant { eid: other.eid, xp: *xp });
    }
    if rivals.is_empty() {
        return;
    }
    let (_, losers) = competition(Claimant { eid, xp: snap.xp }, &rivals);
    let site_pos = BlockPos::new(site.0, site.1, site.2);
    for loser in losers {
        // `loser.getBrain().eraseMemory(MemoryModuleType.JOB_SITE)` (`PoiCompetitorScan`):
        // the losing claim's POI ticket must go back to the manager too, or
        // the site stays taken with no holder.
        with_villager_mut(server, loser.eid, |v| *v.job_site = None);
        with_brain_mut(server, loser.eid, |brain| brain.erase(MemoryModuleType::JobSite));
        server.level_mut(level).poi.release(site_pos);
    }
}

/// `YieldJobSite` (`YieldJobSite`) — CORE moment 8
/// (`VillagerGoalPackages`).
///
/// An adult unemployed villager holding a `POTENTIAL_JOB_SITE` hands the claim to the first nearby villager, in
/// `NEAREST_LIVING_ENTITIES` order, that `nearbyWantsJobsite` accepts. The yielder's walk/look targets and potential memory
/// are erased once a receiver is found. The receiver gets its walk/look targets and the `POTENTIAL_JOB_SITE` memory only
/// when it holds no `JOB_SITE` of its own. The path probe runs through the receiver's own `PathNavigation` over the server's
/// `MobWorld` view (the same call the copper golem and sniffer brains use).
fn yield_job_site(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some(snap) = snapshot(server, eid) else { return };
    // `i.group(i.present(POTENTIAL_JOB_SITE), i.absent(JOB_SITE), ...)`
    //  and the baby gate.
    let Some(site) = snap.potential_job_site else { return };
    if snap.job_site.is_some() {
        return;
    }
    let Some(e) = server.entity_of(eid) else { return };
    let EntData::Mob(mob) = &e.data else { return };
    if mob.age < 0 {
        return;
    }
    let EntData::Mob(mob) = &e.data else { return };
    let beichen_player::entity::living::MobVariant::Villager { profession, .. } = &mob.variant
    else {
        return;
    };
    // `if (!body.getVillagerData().profession().is(NONE)) return false;`
    // .
    if short(profession) != "none" {
        return;
    }
    // `level.getPoiManager().getType(poiPos)`; an empty type is
    // handled (returns true without handing anything over).
    let Some(poi_name) = server
        .level_mut(level)
        .poi
        .get_type(BlockPos::new(site.0, site.1, site.2))
        .map(|t| t.name)
    else {
        return;
    };
    // `findFirst` over the nearest living entities (`YieldJobSite`): the sensor box (`POI_SENSOR_RANGE` on x and
    // z) collects the candidates, which are then ordered nearest first by `distanceToSqr`, as `NearestLivingEntitySensor`
    // sorts the vanilla list (`NearestLivingEntitySensor`); ties keep store order. Candidates that pass every test
    // without a path probe are kept with their `JOB_SITE`; the probe runs over them in that order, because vanilla's `filter`
    // evaluates `canReachPos` per candidate and stops at the first one accepted.
    let center = snap.center;
    let lo = Vec3::new(center.x - POI_SENSOR_RANGE as f64, center.y, center.z - POI_SENSOR_RANGE as f64);
    let hi = Vec3::new(center.x + POI_SENSOR_RANGE as f64, center.y, center.z + POI_SENSOR_RANGE as f64);
    let mut candidates: Vec<(f64, i32, Option<(i32, i32, i32)>)> = Vec::new();
    for other_eid in store_mobs_in_box_ordered(server, level, lo, hi) {
        if other_eid == eid {
            continue;
        }
        let Some(other) = server.entity_of(other_eid) else { continue };
        let EntData::Mob(mob) = &other.data else { continue };
        let beichen_player::entity::living::MobVariant::Villager {
            profession: rival_profession,
            job_site: rival_job_site,
            potential_job_site: rival_potential,
            ..
        } = &mob.variant
        else {
            continue;
        };
        if mob.living.dead {
            continue;
        }
        // `nearbyHasPotentialJobSite` (`YieldJobSite`).
        if rival_potential.is_some() {
            continue;
        }
        // `nearbyProfession.value().heldJobSite().test(type)`.
        if short(rival_profession) != short(poi_name) {
            continue;
        }
        let d = other.pos;
        if (d.x - center.x).abs() > POI_SENSOR_RANGE as f64 || (d.z - center.z).abs() > POI_SENSOR_RANGE as f64 {
            continue;
        }
        let f = other.feet_pos();
        let (dx, dy, dz) = (f.x - snap.feet.x, f.y - snap.feet.y, f.z - snap.feet.z);
        candidates.push((dx * dx + dy * dy + dz * dz, other.eid, *rival_job_site));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let block = BlockPos::new(site.0, site.1, site.2);
    // `nearbyWantsJobsite` (`YieldJobSite`) per candidate, in order: a `JOB_SITE` already at this POI is accepted
    // with no claim to hand over; an empty `JOB_SITE` needs `canReachPos`.
    let mut chosen: Option<(i32, bool)> = None;
    for (_, other_eid, rival_job_site) in candidates {
        match rival_job_site {
            Some(job_site) => {
                if job_site == site {
                    chosen = Some((other_eid, false));
                    break;
                }
            }
            None => {
                // `YieldJobSite.canReachPos` → `createPath(BlockPos, validRange)`: the
                // single-target overload surface-finds (`GroundPathNavigation`).
                if villager_can_reach(server, other_eid, block, 1, true) {
                    chosen = Some((other_eid, true));
                    break;
                }
            }
        }
    }
    let Some((receiver, takes_claim)) = chosen else { return };
    // `walkTarget.erase(); lookTarget.erase(); potentialJob.erase();`, erased for any accepted receiver.
    with_villager_mut(server, eid, |v| *v.potential_job_site = None);
    with_brain_mut(server, eid, |brain| {
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::LookTarget);
        brain.erase(MemoryModuleType::PotentialJobSite);
    });
    // `if (nearbyVillager.getBrain().getMemory(JOB_SITE).isEmpty())`: only then `setWalkAndLookTargetMemories(
    // nearbyVillager, poiPos, speed, 1)` and the `POTENTIAL_JOB_SITE` memory.
    if !takes_claim {
        return;
    }
    // The claim moves as a `GlobalPos`: the receiver (same level —
    // candidates come from this level's store box) stamps its own
    // level's dimension key with the transferred claim.
    let potential_dimension = level_dimension_name(server, server.entity_level(receiver));
    with_villager_mut(server, receiver, |v| {
        *v.potential_job_site = Some(site);
        *v.potential_job_site_dimension = potential_dimension;
    });
    with_brain_mut(server, receiver, |brain| {
        brain.set(MemoryModuleType::PotentialJobSite, MemoryValue::BlockPos(block));
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::block(block)));
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget::block(block),
                speed_modifier: 0.5,
                close_enough_dist: 1,
            }),
        );
    });
}

/// `YieldJobSite.canReachPos` (`YieldJobSite`):
/// `navigation.createPath(poiPos, validRange)` then `path.canReach()`.
///
/// `PoiType.validRange()` is the POI type's ticket search range; every
/// village job site uses 1 (`PoiTypes.register(... , validRange)`).
///
/// `surface_find` mirrors which vanilla `createPath` overload the caller uses. The single-target
/// `GroundPathNavigation.createPath(BlockPos, int)` (`GroundPathNavigation`) — used by
/// `YieldJobSite.canReachPos` and `VillagerMakeLove.canReach` (`VillagerMakeLove`) —
/// surface-finds a solid target, so it is `true` there. `AcquirePoi.findPathToPois`
/// (`AcquirePoi`) uses the multi-target `PathNavigation.createPath(Set<BlockPos>, int)`
/// (`PathNavigation), which keeps the exact block, so its probe passes
/// `false`; without that, a job site sealed in stone surface-finds to the stone's top and is
/// wrongly accepted.
fn villager_can_reach(
    server: &mut beichen_state::ServerState,
    eid: i32,
    dest: BlockPos,
    reach_range: i32,
    surface_find: bool,
) -> bool {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some((world, e)) = server.entity_and_world_mut(eid) else {
        return false;
    };
    let live = match &e.data {
        EntData::Mob(mob) => {
            let mut body = mob.ai.state.as_ref().clone();
            let (w, h) = mob.dims();
            body.pos = e.feet_pos();
            body.bb_width = w;
            body.bb_height = h;
            body.on_ground = e.on_ground;
            body.y_rot = e.y_rot;
            body.x_rot = e.x_rot;
            body.y_body_rot = e.y_rot;
            body.eid = e.eid;
            body.tick_count = e.tick_count();
            body
        }
        _ => return false,
    };
    let beichen_player::entity::store::NonPlayerEntity { data, .. } = e;
    let EntData::Mob(mob) = data else { return false };
    let view = crate::mobs::copper_golem::BlockView {
        world,
        game_time,
        rng: mc_ai::SimpleRng::new(game_time as u64),
    };
    let MobData { ai, .. } = &mut **mob;
    // `GroundPathNavigation.canUpdatePath` (`GroundPathNavigation`)
    // gates the probe on the mob standing in a walkable medium; a mob mid-fall
    // (a fresh summon above the floor) has no path at all. That is vanilla's
    // own answer — `canReachPos` then returns false and the claim is not
    // yielded — so the gate is kept, with the settled body the caller's state
    // provides.
    if !live.on_ground && !live.in_liquid && !live.is_passenger {
        return false;
    }
    let path = if surface_find {
        ai.navigation.create_path(&view, &live, dest, reach_range)
    } else {
        ai.navigation.create_path_no_surface(&view, &live, dest, reach_range)
    };
    let Some(path) = path else {
        return false;
    };
    // `path != null && path.canReach()` (`YieldJobSite`).
    path.can_reach()
}

/// `ResetProfession` (`ResetProfession`) — CORE moment 10
/// (`VillagerGoalPackages`).
///
/// `i.group(i.absent(JOB_SITE))`: a villager with a real profession (not
/// `NONE`, not `NITWIT`), zero XP and level `<= 1` loses the profession
/// (`withProfession(NONE)`) and its brain is rebuilt.
fn reset_profession(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(snap) = snapshot(server, eid) else { return };
    if snap.job_site.is_some() {
        return;
    }
    let (profession, level_now, xp, _) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager {
            profession,
            level,
            xp,
            ..
        } = &mob.variant
        else {
            return;
        };
        (profession.clone(), *level, *xp, ())
    };
    let short_profession = short(&profession);
    // `!profession.is(NONE) && !profession.is(NITWIT)`.
    if short_profession == "none" || short_profession == "nitwit" {
        return;
    }
    // `body.getVillagerXp() == 0 && bodyData.level() <= 1`.
    if xp != 0 || level_now > 1 {
        return;
    }
    // `body.setVillagerData(body.getVillagerData().withProfession(NONE))`
    // (`ResetProfession`) keeps the level; only the profession and
    // the lazy offers change (`Villager.setVillagerData`, `Villager`).
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager {
                profession,
                offers,
                offers_init,
                ..
            } = &mut mob.variant
            {
                *profession = "minecraft:none".to_string();
                *offers_init = false;
                offers.0.clear();
            }
        }
    }
    push_villager_data(server, eid);
    // `body.refreshBrain(level)`.
    refresh_brain(server, eid);
}

/// `Villager.setVillagerData` (`Villager`): `DATA_VILLAGER_DATA` (index 19) follows the
/// variant's type, profession and level. The client draws the villager's clothes and level from it, so the
/// server pushes it whenever any of the three changes.
///
/// Unconditional on purpose: the caller has already written the field, so
/// there is no pre-write value left to compare against, and
/// `push_meta_if_changed` would compare the write with itself. A slot pushed
/// twice is idle (the second `set_entity_data` carries the value the client
/// already has); a slot never pushed is a villager in the wrong clothes.
pub fn push_villager_data(server: &mut beichen_state::ServerState, eid: i32) {
    let value = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { kind, profession, level, .. } => {
                beichen_player::entity::living::villager_data_value(kind, profession, *level)
            }
            _ => return,
        },
        _ => return,
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(VILLAGER_DATA, value));
    }
}

/// `Villager.setVillagerDataFinalized` (`Villager`, defined at
/// ): pushes `DATA_VILLAGER_DATA_FINALIZED` (20) after the flag flips.
/// Both birth paths set it *after* `addFreshEntity` (vanilla finalizes before,
/// `Villager`), so the pairing packet carried the `false` default
/// and nothing else would ever correct it.
///
/// A zombie villager's slot 21 is not pushed: the port's
/// `MobVariant::ZombieVillager` carries no finalized flag (its save always
/// writes `true`), so the cached `false` is all there is to send — see the
/// audit's follow-up for the conversion path.
pub fn push_villager_data_finalized(server: &mut beichen_state::ServerState, eid: i32) {
    let value = match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(mob)) => match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { finalized, .. } => Some(*finalized),
            _ => None,
        },
        _ => None,
    };
    let Some(value) = value else { return };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            VILLAGER_DATA_FINALIZED,
            mc_protocol::metadata::EntityDataValue::Boolean(value),
        ));
    }
}

/// `AcquirePoi`(JOB_SITE) (`VillagerGoalPackages`,
/// `AcquirePoi`): an adult without a job site scans for the POI
/// its profession accepts and takes a ticket on it, storing the result in
/// `POTENTIAL_JOB_SITE` — NOT in `JOB_SITE`, which
/// [`assign_profession_from_job_site`] owns.
///
/// `VillagerProfession` (`VillagerProfession`): the unemployed
/// take any `#acquirable_job_site`, an employed profession only the POI type
/// it holds. The scan is throttled by `nextScheduledStart`
/// (`AcquirePoi`) — it can touch not-yet-loaded POI sections, so it
/// must not run every tick. The first pass only arms that throttle
/// : `if (nextScheduledStart == 0) { nextScheduledStart =
/// getGameTime() + random.nextInt(20); return false; }`, which is the port's
/// `next_job_site_scan == 0` case.
fn acquire_potential_job_site(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some(snap) = snapshot(server, eid) else { return };
    // `i.group(i.absent(memoryToAcquire))` (`AcquirePoi`) and the
    // adult gate; a villager that already holds a job site, or
    // whose POTENTIAL_JOB_SITE is still set, does not scan again.
    if snap.job_site.is_some() || snap.potential_job_site.is_some() {
        return;
    }
    let pos = BlockPos::new(
        snap.center.x.floor() as i32,
        snap.center.y.floor() as i32,
        snap.center.z.floor() as i32,
    );
    let game_time = server.level(level).world_ticks.game_time();
    // `if (nextScheduledStart == 0) { nextScheduledStart = timestamp +
    // random.nextInt(20); return false; }` — the arm-only pass.
    if snap.rescan_at == 0 {
        let jitter = server.core().knobs.beichen.villagers.job_site_scan_jitter_ticks;
        let delay = if jitter == 0 {
            0
        } else {
            server.game_rng().next_int(jitter)
        };
        let next = game_time + i64::from(delay);
        write_rescan_at(server, eid, next);
        return;
    }
    // `if (level.getGameTime() < nextScheduledStart) return false;`
    // .
    if game_time < snap.rescan_at {
        return;
    }
    // `nextScheduledStart = timestamp + 20 + random.nextInt(20)`.
    let paper_acquire = server
        .level_knobs(level)
        .paper_world
        .tick_rates
        .behavior_rate("villager", "acquirepoi");
    let interval = paper_acquire.unwrap_or(server.core().knobs.beichen.villagers.job_site_scan_interval_ticks);
    let jitter = server.core().knobs.beichen.villagers.job_site_scan_jitter_ticks;
    let delay = if jitter == 0 {
        0
    } else {
        server.game_rng().next_int(jitter)
    };
    let next = game_time + i64::from(interval) + i64::from(delay);
    write_rescan_at(server, eid, next);
    let profession = match server.entity_of(eid) {
        Some(e) => match &e.data {
            EntData::Mob(mob) => match &mob.variant {
                beichen_player::entity::living::MobVariant::Villager { profession, .. } => {
                    profession.clone()
                }
                _ => return,
            },
            _ => return,
        },
        None => return,
    };
    // `findAllClosestFirstWithType(poiType, cacheTest, body.blockPosition(), 48, HAS_SPACE)
    // .limit(5).filter(validPoi)` (`AcquirePoi`): the five closest free POIs of the
    // accepted type, nearest first. The batch cache / `JitteredLinearRetry` is not
    // ported: the port's throttle above already spaces the scans.
    let unemployed = snap.unemployed;
    let want = profession.as_str();
    let candidates = server.level_mut(level).poi.find_all_closest_first_with_type(
        move |t| {
            if unemployed {
                beichen_world::poi::is_acquirable_job_site(t.name)
            } else {
                t.name == want
            }
        },
        |_| true,
        pos,
        POI_SENSOR_RANGE,
        beichen_world::poi::Occupancy::HasSpace,
    );
    // `findPathToPois(body, poiPositions)` is one `PathNavigation.createPath(
    // Set<BlockPos>, maxRange)` over the whole candidate set, and the claim goes to
    // `path.getTarget()` only when `path.canReach()`. The port's `PathNavigation` has
    // no multi-target `createPath`, so the candidates are probed one at a time, nearest first, and
    // the first reachable one is claimed. Each probe is its own A* over one target, so it accepts
    // a candidate exactly when a node within `validRange` of it is popped; a candidate none of the
    // probes accept is not claimed, exactly like vanilla's `path == null || !path.canReach()`.
    // Residue: vanilla claims `path.getTarget()` from one search over the whole set, so with two
    // reachable candidates it may walk to the farther one; the port takes the nearest.
    //
    // The probe passes `surface_find = false`: `AcquirePoi` uses the multi-target overload
    // (`PathNavigation`), which keeps the exact block, so a job site sealed in stone
    // is unreachable here (the single-target `GroundPathNavigation.createPath(BlockPos, int)`
    // surface-finds and would accept the stone's top).
    let mut claimed = None;
    for (candidate, ty) in candidates.into_iter().take(5) {
        if !villager_can_reach(server, eid, candidate, ty.valid_range, false) {
            continue;
        }
        // `poiManager.take(poiType, (t, poiPos) -> poiPos.equals(targetPos), targetPos, 1)`
        // .
        let taken = server.level_mut(level).poi.take(
            |t| t.name == ty.name,
            |_, p| p == candidate,
            candidate,
            1,
        );
        if taken.is_some() {
            claimed = Some(candidate);
            break;
        }
    }
    let Some(claim) = claimed else { return };
    // `toAcquire.set(GlobalPos.of(...))` then
    // `GoToPotentialJobSite` (`VillagerGoalPackages`) walks the
    // villager there: `SetWalkTargetFromBlockMemory` over the memory.
    set_potential_job_site(server, eid, (claim.x, claim.y, claim.z));
}

/// Write `AcquirePoi`'s local `nextScheduledStart`, the port's
/// `next_job_site_scan` field.
fn write_rescan_at(server: &mut beichen_state::ServerState, eid: i32, next: i64) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager {
                next_job_site_scan,
                ..
            } = &mut mob.variant
            {
                *next_job_site_scan = next;
            }
        }
    }
}

/// `toAcquire.set(GlobalPos.of(level.dimension(), targetPos))`
/// (`AcquirePoi`) plus the walk target `GoToPotentialJobSite` posts
/// from it (`GoToPotentialJobSite`, `SetWalkTargetFromBlockMemory`).
fn set_potential_job_site(server: &mut beichen_state::ServerState, eid: i32, site: (i32, i32, i32)) {
    // `GlobalPos.of(level.dimension(), targetPos)` (`AcquirePoi`): the
    // persisted mirror carries the claiming level's key, not just the
    // block position the walk target uses.
    let potential_dimension = level_dimension_name(server, server.entity_level(eid));
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager {
                potential_job_site,
                potential_job_site_dimension,
                ..
            } = &mut mob.variant
            {
                *potential_job_site = Some(site);
                *potential_job_site_dimension = potential_dimension;
            }
        }
    }
    let block = BlockPos::new(site.0, site.1, site.2);
    with_brain_mut(server, eid, |brain| {
        // `toAcquire.set(GlobalPos.of(...))` (`AcquirePoi`): the brain's
        // `POTENTIAL_JOB_SITE` memory is what `GoToPotentialJobSite`
        // (CORE moment 7) walks to; the variant field above is the
        // persisted mirror. The first walk target is still posted here
        // so the walk starts on the claim tick.
        brain.set(MemoryModuleType::PotentialJobSite, MemoryValue::BlockPos(block));
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget::block(block),
                // `GoToPotentialJobSite`'s `speedModifier` (`VillagerGoalPackages`).
                speed_modifier: 0.5,
                close_enough_dist: 1,
            }),
        );
    });
}

/// `AssignProfessionFromJobSite` (`AssignProfessionFromJobSite`,
/// 26.3): move `POTENTIAL_JOB_SITE` into `JOB_SITE` once the villager is
/// within the configured claim distance (2.0 blocks by default). 26.3 DELETED the
/// `assignProfessionWhenSpawned` escape hatch (`Villager`'s flag, its
/// NBT key and the `&& !body.assignProfessionWhenSpawned()` half of the gate,
/// all gone from `AssignProfessionFromJobSite`), so a village-born
/// villager now walks to its job site exactly like a summoned one.
fn assign_profession_from_job_site(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some(snap) = snapshot(server, eid) else { return };
    let Some(site) = snap.potential_job_site else { return };
    // `if (!pos.pos().closerToCenterThan(body.position(), 2.0)) return false;`
    // (`AssignProfessionFromJobSite`, 26.3 — no escape hatch any
    // more). `closerToCenterThan` measures the block's centre
    // (`BlockPos.closerToCenterThan`).
    let dx = snap.feet.x - (site.0 as f64 + 0.5);
    let dy = snap.feet.y - (site.1 as f64 + 0.5);
    let dz = snap.feet.z - (site.2 as f64 + 0.5);
    let distance = server.core().knobs.beichen.villagers.profession_claim_distance;
    let close = dx * dx + dy * dy + dz * dz < distance * distance;
    if !close {
        return;
    }
    let target = BlockPos::new(site.0, site.1, site.2);
    // `potentialJobSite.erase(); jobSite.set(pos);
    // level.broadcastEntityEvent(body, (byte)14)`. The `GlobalPos`
    // moves whole: `JOB_SITE` inherits the potential claim's
    // dimension verbatim (read here, on the claim tick only).
    if poi_memory_level(server, eid, PoiMemoryDim::PotentialJobSite) != Some(level) {
        return;
    }
    with_villager_mut(server, eid, |v| {
        *v.potential_job_site = None;
        *v.job_site = Some(site);
        std::mem::swap(v.job_site_dimension, v.potential_job_site_dimension);
    });
    server.mob_ai_mut().contested_job_sites.insert(site);
    with_brain_mut(server, eid, |brain| {
        // `potentialJobSite.erase(); jobSite.set(pos)` (`AssignProfessionFromJobSite`).
        brain.erase(MemoryModuleType::PotentialJobSite);
        brain.set(
            MemoryModuleType::JobSite,
            MemoryValue::BlockPos(target),
        );
    });
    crate::entities::broadcast_entity_event(
        server,
        eid,
        mc_data::entity_event::VILLAGER_HAPPY,
    );
    // `if (!body.getVillagerData().profession().is(NONE)) return true;`
    //  — an employed villager keeps its profession.
    if !snap.unemployed {
        return;
    }
    // `Optional.ofNullable(server.getLevel(...)).flatMap(getPoiManager()
    // .getType(pos)).flatMap(poiType -> VILLAGER_PROFESSION.listElements()
    // .filter(p -> p.value().heldJobSite().test(poiType)).findFirst())`
    // : the POI type's name IS the profession id for every village
    // job site (`VillagerProfession`'s `heldJobSite` tables), which is what
    // the port's `short(poi_type)` conversion below spells.
    let poi_type = server
        .level_mut(level)
        .poi
        .get_type(target)
        .map(|t| t.name)
        .unwrap_or("minecraft:none");
    // `body.setVillagerData(body.getVillagerData().withProfession(profession))`
    // : the level and the `VillagerDataFinalized` flag survive
    // (`VillagerData.withProfession`, `VillagerData`), and the next
    // `getOffers()` re-rolls `getTrades(level)` at the CURRENT level
    // (`Villager`).
    let prof_level = server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(mob) => match &mob.variant {
                beichen_player::entity::living::MobVariant::Villager { level, .. } => Some(*level),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or(1);
    // The profession lands FIRST, exactly as `setVillagerData` does before
    // any offer regeneration: `Villager.setVillagerData` (`Villager`)
    // writes `DATA_VILLAGER_DATA` and nulls `offers` on a profession change,
    // and the later `getOffers()` → `updateTrades` draw therefore sees the NEW
    // profession. That ordering is what the acquire seam reads back
    // (`event.getEntity().getProfession()`), so a profession-changed villager
    // reports its new job to `VillagerAcquireTradeEvent`.
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager { profession, .. } =
                &mut mob.variant
            {
                *profession = poi_type.to_string();
            }
        }
    }
    let set = format!("minecraft:{}/level_{prof_level}", short(poi_type));
    let offers = crate::merchant::draw_trade_sets(server, eid, &[set]);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager {
                offers: live,
                offers_init,
                ..
            } = &mut mob.variant
            {
                *live = offers;
                *offers_init = true;
            }
        }
    }
    push_villager_data(server, eid);
    // `body.refreshBrain(level)`: the WORK package's
    // `HarvestFarmland`/`UseBonemeal` weights depend on the profession at
    // brain-build time (`VillagerGoalPackages`), and
    // `Villager.refreshBrain` (`Villager`) stops every activity,
    // rebuilds the brain from the packed memories and re-registers the goals.
    refresh_brain(server, eid);
}

/// `WorkAtPoi` + `restock` (`VillagerGoalPackages`,
/// `Villager`): reads the `JOB_SITE` memory that
/// [`assign_profession_from_job_site`] filled.
fn work_at_poi_and_restock(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let Some(snap) = snapshot(server, eid) else { return };
    let job_site = snap.job_site;
    let game_time = server.level(level).world_ticks.game_time();

    // `WorkAtPoi` is a WORK-activity behaviour (`VillagerGoalPackages`,
    // `Villager`): outside WORK its start check never runs, so
    // `lastCheck` is not stamped and no roll is drawn.
    if active_activity(server, eid) != Some(Activity::Work) {
        return;
    }

    // `WorkAtPoi.checkExtraStartConditions` (`WorkAtPoi`): the
    // work step — and with it every restock attempt — is throttled to one
    // try per 300 game ticks (`lastCheck`) behind a
    // `level.getRandom().nextInt(2)` 50% roll, then needs the
    // claimed job site within 1.73 (
    // `BlockPos.closerToCenterThan`). `lastCheck` is stamped before the
    // proximity test, so a failed proximity still re-arms the
    // throttle. (The `RunOne` weighted scheduling that picks `WorkAtPoi`
    // out of the work package is brain machinery this module does not
    // model — documented deviation.)
    if game_time - snap.last_work_check < WORK_CHECK_COOLDOWN {
        return;
    }
    if server.game_rng().next_int(2) != 0 {
        return;
    }
    write_restock_state(server, eid, snap.last_restock, snap.restocks, snap.last_restock_check_day, game_time);
    let Some(site) = job_site else { return };
    let dx = snap.feet.x - (site.0 as f64 + 0.5);
    let dy = snap.feet.y - (site.1 as f64 + 0.5);
    let dz = snap.feet.z - (site.2 as f64 + 0.5);
    if dx * dx + dy * dy + dz * dz >= WORK_DISTANCE * WORK_DISTANCE {
        return;
    }

    // `WorkAtPoi.start` (`WorkAtPoi`) → `body.shouldRestock
    // (level)` → `body.restock()`.
    //
    // `Villager.shouldRestock` (`Villager`): the half-day
    // rollover OR a new overworld day (`Timelines.OVERWORLD_DAY` period
    // count, 24000-tick periods — `Timelines`) runs
    // `resetNumberOfRestocks`; `allowedToRestock`
    //  and `needsToRestock` gate the restock.
    let mut last_restock = snap.last_restock;
    let mut restocks = snap.restocks;
    let mut check_day = snap.last_restock_check_day;
    let mut is_new_day = game_time > last_restock + HALF_DAY;
    let current_day = server
        .level(level)
        .world
        .level_dat
        .time_of_day
        .div_euclid(24000);
    is_new_day |= check_day > 0 && current_day > check_day;
    check_day = current_day;
    if is_new_day {
        last_restock = game_time;
        // `resetNumberOfRestocks` → `catchUpDemand` (`Villager`):
        // `missedUpdates = 2 - numberOfRestocksToday` missed restocks are
        // caught up — `resetUses` when any were missed, then `updateDemand`
        // once per miss — and the trading player gets the fresh list.
        let missed = 2 - restocks;
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let beichen_player::entity::living::MobVariant::Villager { offers, .. } =
                    &mut mob.variant
                {
                    if missed > 0 {
                        for offer in offers.0.iter_mut() {
                            offer.uses = 0;
                        }
                    }
                    for _ in 0..missed {
                        for offer in offers.0.iter_mut() {
                            offer.update_demand();
                        }
                    }
                }
            }
        }
        // `catchUpDemand`'s tail (`Villager`, 26.3): a trading
        // player's prices are recomputed (from zero, `updateSpecialPrices`),
        // which also sends the fresh list to that player.
        crate::merchant::reprice_for_trading_player(server, eid);
        restocks = 0;
    }
    // `needsToRestock` (`Villager`) is evaluated AFTER the
    // catch-up: a `catchUpDemand` reset leaves the offers fresh, so this
    // step stops with no `restock()` call.
    let needs = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { offers, .. } => {
                offers.0.iter().any(|o| o.uses > 0)
            }
            _ => false,
        }
    };
    let allowed = allowed_to_restock(restocks, last_restock, game_time);
    if allowed && needs {
        // `restock()` (`Villager`, 26.3): `updateDemand` +
        // `resetUses` on every offer (`MerchantOffer`),
        // then the timestamp and the daily counter.
        if let Some(e) = server.entity_of_mut(eid) {
            if let EntData::Mob(mob) = &mut e.data {
                if let beichen_player::entity::living::MobVariant::Villager { offers, .. } =
                    &mut mob.variant
                {
                    for offer in offers.0.iter_mut() {
                        offer.update_demand();
                        offer.uses = 0;
                    }
                }
            }
        }
        // `restock`'s `updateSpecialPrices(getTradingPlayer())`
        // (`Villager`, 26.3) runs before the fresh list goes out
        // (it sends the list itself).
        crate::merchant::reprice_for_trading_player(server, eid);
        last_restock = game_time;
        restocks += 1;
    }
    write_restock_state(server, eid, last_restock, restocks, check_day, game_time);
    // `WorkAtComposter` (`WorkAtComposter`): the farmer's
    // `WorkAtPoi` subclass overrides `useWorkstation`, which vanilla calls on
    // the same work tick as the restock. Its two halves run here.
    work_at_composter(server, eid, level, site);
}

/// `Villager.allowedToRestock` (`Villager`): no restock yet today, or a
/// second one once more than 2400 ticks have passed since the last restock.
fn allowed_to_restock(restocks_today: i32, last_restock_game_time: i64, game_time: i64) -> bool {
    restocks_today == 0 || (restocks_today < 2 && game_time > last_restock_game_time + RESTOCK_COOLDOWN)
}

/// `WorkAtComposter` (`WorkAtComposter`) — the farmer's
/// `WorkAtPoi` subclass (`VillagerGoalPackages` puts it at WORK
/// weight 7 for `minecraft:farmer`).
///
/// `useWorkstation` reads the block at the `JOB_SITE` and, when it is a
/// composter, runs `makeBread` and `compostItems`.
fn work_at_composter(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    site: (i32, i32, i32),
) {
    // The farmer gate: `VillagerProfession.FARMER`'s job site is the
    // composter, so a non-farmer never reaches this branch — and the block
    // check below would fail for every other profession anyway.
    let profession = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { profession, .. } => {
                profession.clone()
            }
            _ => return,
        }
    };
    if short(&profession) != "farmer" {
        return;
    }
    let pos = BlockPos::new(site.0, site.1, site.2);
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:composter" {
        return;
    }
    // `makeBread` runs before `compostItems`.
    make_bread(server, eid, level);
    compost_items(server, eid, level, pos);
}

/// `WorkAtComposter.makeBread`: with at most 36 bread in the
/// inventory, up to three loaves are crafted from three wheat each; whatever
/// does not fit is dropped at the villager.
fn make_bread(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId) {
    let (bread, wheat) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager { inventory, .. } = &mob.variant
        else {
            return;
        };
        use beichen_world::list_container::ListBackedContainer as _;
        (
            inventory.count_item(
                mc_data::item::Item::from_name("minecraft:bread").unwrap_or(mc_data::item::Item::AIR),
            ),
            inventory.count_item(
                mc_data::item::Item::from_name("minecraft:wheat").unwrap_or(mc_data::item::Item::AIR),
            ),
        )
    };
    // `if (inventory.countItem(Items.BREAD) <= 36)`.
    if bread > 36 {
        return;
    }
    // `howMuchBreadToMake = min(3, wheat / 3)`.
    let loaves = (wheat / 3).min(3);
    if loaves == 0 {
        return;
    }
    let leftover = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager { inventory, .. } = &mut mob.variant
        else {
            return;
        };
        use beichen_world::list_container::ListBackedContainer as _;
        // `inventory.removeItemType(Items.WHEAT, loaves * 3)` then
        // `inventory.addItem(new ItemStack(Items.BREAD, loaves))`.
        remove_item_type(inventory, "minecraft:wheat", loaves * 3);
        let loaf = mc_data::item::Item::from_name("minecraft:bread").unwrap_or(mc_data::item::Item::AIR);
        let mut stack = beichen_world::items_nbt::empty_stack();
        stack.item = loaf;
        stack.count = loaves;
        inventory.add_item(&stack).count
    };
    // `if (!breadICantCarry.isEmpty()) body.spawnAtLocation(level, ...)`
    //  — the leftover bread drops at the villager.
    if leftover > 0 {
        if let Some(feet) = server.entity_of(eid).map(|e| e.feet_pos()) {
            let mut stack = beichen_world::items_nbt::empty_stack();
            stack.item = mc_data::item::Item::from_name("minecraft:bread")
                .unwrap_or(mc_data::item::Item::AIR);
            stack.count = leftover;
            crate::entities::spawn_item_at_location_ctx(
                &mut server.level_ctx(level),
                feet,
                stack,
            );
        }
    }
}

/// `WorkAtComposter.compostItems`: when the composter is full
/// (level 8) its produce is extracted first; then up to 20 compostable items
/// (`WHEAT_SEEDS`/`BEETROOT_SEEDS`) are inserted from the inventory, stopping
/// once the composter reaches level 7. The level event 1500 carries whether
/// the state changed.
fn compost_items(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) {
    const COMPOSTABLE: [&str; 2] = ["minecraft:wheat_seeds", "minecraft:beetroot_seeds"];
    let state = server.level(level).world.block_state(pos);
    let mut current = state;
    // `if (blockState.getValue(LEVEL) == 8) blockState =
    // ComposterBlock.extractProduce(body, blockState, level, pos)`
    // : a full composter yields one bone meal to the villager and
    // drops to level 7.
    if composter_level(current) == 8 {
        let gave = {
            let Some(e) = server.entity_of_mut(eid) else { return };
            let EntData::Mob(mob) = &mut e.data else { return };
            let beichen_player::entity::living::MobVariant::Villager { inventory, .. } =
                &mut mob.variant
            else {
                return;
            };
            let mut stack = beichen_world::items_nbt::empty_stack();
            stack.item = mc_data::item::Item::from_name("minecraft:bone_meal")
                .unwrap_or(mc_data::item::Item::AIR);
            stack.count = 1;
            inventory.add_item(&stack).count == 0
        };
        let _ = gave;
        current = composter_set_level(current, 0);
        server.level_mut(level).world.set_block(pos, current);
    }
    // `int totalItemsToUse = 20; int minStackSize = 10;`: walk the
    // inventory from the last slot, tracking how many of each compostable item
    // have been seen, and insert `min(min(totalSeen - 10, left), stackSize)`.
    let mut total_left = 20i32;
    let mut seen = [0i32; 2];
    let slots: Vec<(usize, String, i32)> = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager { inventory, .. } = &mob.variant
        else {
            return;
        };
        inventory
            .items()
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.is_empty())
            .map(|(i, s)| (i, s.item.name().to_string(), s.count))
            .collect()
    };
    let start_state = current;
    for (_, name, count) in slots.iter().rev() {
        if total_left <= 0 || composter_level(current) >= 7 {
            break;
        }
        let Some(index) = COMPOSTABLE.iter().position(|n| n == name) else {
            continue;
        };
        let Some(layers) = beichen_world::blocks::misc::compostable_layers(name) else {
            continue;
        };
        let total_seen = seen[index] + *count as i32;
        seen[index] = total_seen;
        let to_use = (total_seen - 10).min(total_left).min(*count as i32);
        if to_use <= 0 {
            continue;
        }
        total_left -= to_use;
        let mut used = 0i32;
        let mut filled = false;
        for _ in 0..to_use {
            used += 1;
            // `ComposterBlock.insertItem` (`ComposterBlock`):
            // `next(state)`, consume one, and a filled composter (level 7)
            // aborts the loop.
            current = beichen_world::blocks::misc::composter_add_item(
                &mut server.level_ctx(level),
                pos,
                current,
                &layers,
                Some(eid),
            );
            if composter_level(current) == 7 {
                filled = true;
                break;
            }
        }
        if used > 0 {
            if let Some(e) = server.entity_of_mut(eid) {
                if let EntData::Mob(mob) = &mut e.data {
                    if let beichen_player::entity::living::MobVariant::Villager { inventory, .. } =
                        &mut mob.variant
                    {
                        remove_item_type(inventory, name, used);
                    }
                }
            }
        }
        if filled {
            server.level_mut(level).world.set_block(pos, current);
            server.broadcast_level_event_at(
                level,
                1500,
                pos,
                i32::from(current != start_state),
            );
            return;
        }
    }
    server.level_mut(level).world.set_block(pos, current);
    // `level.levelEvent(1500, pos, newState != blockState ? 1 : 0)`
    // .
    server.broadcast_level_event_at(level, 1500, pos, i32::from(current != start_state));
}

/// `SimpleContainer.removeItemType(item, count)` (`SimpleContainer`):
/// walk the slots and take up to `count` of `item`.
fn remove_item_type(
    inventory: &mut beichen_player::entity::living::VillagerInventory,
    item_name: &str,
    mut count: i32,
) {
    let want = mc_data::item::Item::from_name(item_name);
    for slot in inventory.items.iter_mut() {
        if count <= 0 {
            break;
        }
        if slot.item != *want.as_ref().unwrap_or(&slot.item) {
            continue;
        }
        let take = slot.count.min(count);
        slot.count -= take;
        count -= take;
        if slot.count == 0 {
            *slot = beichen_world::items_nbt::empty_stack();
        }
    }
}

/// A composter state with `level` rewritten, keeping the other properties
/// (`ComposterBlock.setValue`; the table has only `level`).
fn composter_set_level(
    state: mc_data::block::BlockState,
    level: i32,
) -> mc_data::block::BlockState {
    let mut props: Vec<(String, String)> = state
        .properties()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    props.retain(|(k, _)| k != "level");
    props.push(("level".to_string(), level.to_string()));
    let refs: Vec<(&str, &str)> = props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    mc_data::block::state_from_name_and_props("minecraft:composter", &refs).unwrap_or(state)
}

/// `ComposterBlock.LEVEL` read through the world's block table — the same
/// helper the player's click path uses (`misc.rs:3614`).
fn composter_level(state: mc_data::block::BlockState) -> i32 {
    beichen_world::blocks::misc::composter_level(state) as i32
}

/// Persist the restock bookkeeping (`lastRestockGameTime`,

/// Persist the restock bookkeeping (`lastRestockGameTime`,
/// `numberOfRestocksToday`, `lastRestockCheckDay`, `WorkAtPoi.lastCheck`).
#[allow(clippy::too_many_arguments)]
fn write_restock_state(
    server: &mut beichen_state::ServerState,
    eid: i32,
    last_restock: i64,
    restocks: i32,
    check_day: i64,
    last_work_check: i64,
) {
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let beichen_player::entity::living::MobVariant::Villager {
                last_restock: lr,
                restocks_today,
                last_restock_check_day,
                last_work_check: lwc,
                ..
            } = &mut mob.variant
            {
                *lr = last_restock;
                *restocks_today = restocks;
                *last_restock_check_day = check_day;
                *lwc = last_work_check;
            }
        }
    }
}

fn short(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

// ---------------------------------------------------------------------------
// Deferred brain slice: schedule, HOME/MEETING POIs, sleeping, panics,
// breeding, gossip
// ---------------------------------------------------------------------------

/// `SleepInBed`'s `LAST_WOKEN` guard (`SleepInBed`).
const WAKE_COOLDOWN: i64 = 100;
/// `SleepInBed.checkExtraStartConditions` (`SleepInBed`).
const SLEEP_ENTER_DIST: f64 = 2.0;
/// `SleepInBed.stop`'s `nextOkStartTime = timestamp + 40L` (`SleepInBed`).
const SLEEP_NEXT_OK_DELAY: i64 = 40;
/// `SleepInBed.canStillUse` (`SleepInBed`).
const SLEEP_STILL_DIST: f64 = 1.14;
const SLEEP_STILL_Y: f64 = 0.4;
/// `Villager.canBreed`'s food threshold (`Villager`).
const BREED_FOOD: i32 = 12;
/// `VillagerMakeLove`'s birth window (`VillagerMakeLove`, `275 + r(50)`)
/// and the partner distance gate (`distanceToSqr > 5.0`).
const BREED_WINDOW: (i32, i32) = (275, 50);
const BREED_DIST_SQR: f64 = 5.0;
/// `VillagerMakeLove.takeVacantBed` (`VillagerMakeLove`).
const BREED_BED_RANGE: i32 = 48;
/// `Villager.gossip` / `maybeDecayGossip` (`Villager`).
const GOSSIP_TRANSFER_COOLDOWN: i64 = 1200;
const GOSSIP_DECAY_INTERVAL: i64 = 24000;
/// The villager's `NEAREST_LIVING_ENTITIES` sensor refreshes its list every `Sensor.DEFAULT_SCAN_RATE` = 20 ticks, from a
/// random first phase (`Sensor`); `VillagerMakeLove` and `TradeWithVillager` then filter that list live on
/// every tick (distance, `canBreed`, the partner's `BREED_TARGET`). The port has no sensor memory for villagers, so
/// [`partner_candidates`] keeps the same list per villager in the mob scratch, with the same cadence and phase.
const DEFAULT_PARTNER_LIST_INTERVAL: i64 = 20;

thread_local! {
    /// The refresh interval of the calling thread's partner lists, [`DEFAULT_PARTNER_LIST_INTERVAL`] unless a bench or
    /// test moved it with [`set_partner_list_interval`]. Per thread so a test that moves it cannot disturb another test
    /// running beside it; the server tick runs on one thread and never sets it.
    static PARTNER_LIST_INTERVAL: std::cell::Cell<i64> = const { std::cell::Cell::new(DEFAULT_PARTNER_LIST_INTERVAL) };
}

/// Bench/test knob: sets the partner-list refresh interval in ticks for the calling thread (clamped to at least 1; 1
/// refreshes every tick). The server never calls it; the production value is [`DEFAULT_PARTNER_LIST_INTERVAL`].
#[doc(hidden)]
pub fn set_partner_list_interval(ticks: i64) {
    PARTNER_LIST_INTERVAL.set(ticks.clamp(1, i64::from(i32::MAX)));
}

/// Test accessor: a villager's cached partner list as `(next refresh tick, entity ids)`, `None` before its first search.
#[doc(hidden)]
pub fn cached_partner_list(server: &beichen_state::ServerState, eid: i32) -> Option<(i64, Vec<i32>)> {
    server.mob_ai().villager_partners.get(&eid).map(|l| (l.refresh_at, l.ids.clone()))
}

/// `Villager.golemSpawnConditionsMet` (`Villager`).
const GOLEM_SLEEP_WINDOW: i64 = 24000;
/// `GolemSensor.MEMORY_TIME_TO_LIVE` (`GolemSensor`).
const GOLEM_MEMORY_TTL: i64 = 599;

/// `Villager.BRAIN_PROVIDER` — the brain itself lives in
/// [`super::villager_brain`].
pub fn make_brain(mob: &mut beichen_player::entity::living::MobData) {
    // `Villager`'s constructor (`Villager`) permits floating and
    // requires 48-block paths independently of the 16-block FOLLOW_RANGE.
    // `setRequiredPathLength` also recomputes the pathfinder's node budget.
    mob.ai.navigation.can_float = true;
    mob.ai.navigation.required_path_length = POI_SENSOR_RANGE as f32;
    mob.ai.navigation.max_visited_nodes =
        (mob.ai.navigation.max_path_length(&mob.ai.state) * 16.0).floor() as i32;
    crate::mobs::villager_brain::make_brain(mob);
}

/// `Villager.refreshBrain` (`Villager`): `oldBrain.stopAll(level,
/// this)`, then `BRAIN_PROVIDER.makeBrain(this, oldBrain.pack())`, then
/// `registerBrainGoals` for the new profession.
///
/// The port's brains live on `MobData`, so the rebuild keeps the packed
/// memories: every slot value and its TTL is carried over into the fresh brain,
/// and the running behaviours are dropped with the old brain. Dropping a
/// behaviour is not `stopAll` for the move sink: `MoveToTargetSink.doStop`
/// owns erasing `PATH`/`WALK_TARGET` and stopping navigation, so that slice
/// is done explicitly below before packing. Otherwise the fresh sink sees
/// the packed `PATH`, refuses to start (`PATH` must be absent), and leaves
/// the packed `WALK_TARGET` present forever — starving every
/// `WALK_TARGET: VALUE_ABSENT` behaviour (e.g. `HarvestFarmland`) in the
/// rebuilt brain. The sensors' `time_to_tick` counters start over, exactly
/// like a fresh `Brain` does.
pub fn refresh_brain(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    // The dropped sink's `doStop` slice (see above): its live command state
    // does not pack into the fresh brain.
    if let Some(brain) = mob.ai.brain.as_mut() {
        brain.erase(MemoryModuleType::Path);
        brain.erase(MemoryModuleType::WalkTarget);
    }
    mob.ai.navigation.stop();
    // `oldBrain.pack()` — the memory slots that survive the rebuild.
    let packed: Vec<(MemoryModuleType, MemorySlot)> = mob
        .ai
        .brain
        .as_ref()
        .map(Brain::pack_memories)
        .unwrap_or_default();
    make_brain(mob);
    if let Some(brain) = mob.ai.brain.as_mut() {
        for (ty, slot) in packed {
            brain.restore_memory(ty, slot);
        }
    }
}

/// The villager fields the brain slice reads, in one entity lookup.
struct BrainSnapshot {
    /// The physics centre (`Entity.position()` in the port's store).
    center: Vec3,
    /// `Entity.position()`'s vanilla equivalent — the feet. The sleep
    /// distance checks are feet-vs-block-centre in vanilla.
    feet: Vec3,
    baby: bool,
    home: Option<(i32, i32, i32)>,
    // `home_dimension` (a resource-key `String`) is deliberately not
    // copied into this per-tick snapshot: `sleep_step` reads it from
    // the variant only when a bedding-down check actually runs, so
    // the snapshot stays allocation-free.
    meeting_point: Option<(i32, i32, i32)>,
    sleeping: bool,
    last_slept: i64,
    last_woken: i64,
    golem_until: i64,
    /// The brain's `GOLEM_DETECTED_RECENTLY` memory (`GolemSensor`),
    /// which the variant mirror above does not track: a villager that
    /// can see a (still living) golem must not agree to spawn another.
    golem_memory: bool,
    age: i32,
    food_level: i32,
    next_home_scan: i64,
    next_meeting_scan: i64,
    last_gossip_decay: i64,
    last_gossip_time: i64,
    /// The `BREED_TARGET` brain memory.
    breed_target: Option<i32>,
    breed_birth_at: i64,
    /// The claimed job site (`JOB_SITE`) — the variant mirror.
    job_site: Option<(i32, i32, i32)>,
    /// `POTENTIAL_JOB_SITE` — the claim `AcquirePoi` took, before
    /// `AssignProfessionFromJobSite` accepts it.
    potential_job_site: Option<(i32, i32, i32)>,
}

fn brain_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<BrainSnapshot> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let beichen_player::entity::living::MobVariant::Villager {
        home,
        meeting_point,
        sleeping,
        last_slept,
        last_woken,
        golem_detected_until,
        next_home_scan,
        next_meeting_scan,
        last_gossip_decay,
        last_gossip_time,
        breed_birth_at,
        job_site,
        potential_job_site,
        food_level,
        inventory,
        ..
    } = &mob.variant
    else {
        return None;
    };
    Some(BrainSnapshot {
        center: e.pos,
        feet: e.feet_pos(),
        baby: mob.age < 0,
        home: *home,
        meeting_point: *meeting_point,
        sleeping: *sleeping,
        last_slept: *last_slept,
        last_woken: *last_woken,
        golem_until: *golem_detected_until,
        golem_memory: mob
            .ai
            .brain
            .as_ref()
            .map(|b| b.has_memory(MemoryModuleType::GolemDetectedRecently))
            .unwrap_or(false),
        age: mob.age,
        food_level: breed_food(*food_level, inventory),
        next_home_scan: *next_home_scan,
        next_meeting_scan: *next_meeting_scan,
        last_gossip_decay: *last_gossip_decay,
        last_gossip_time: *last_gossip_time,
        breed_target: mob
            .ai
            .brain
            .as_ref()
            .and_then(|b| b.get_entity(MemoryModuleType::BreedTarget)),
        breed_birth_at: *breed_birth_at,
        job_site: *job_site,
        potential_job_site: *potential_job_site,
    })
}

/// Mutable view of the villager fields the brain slice writes — one
/// destructuring site instead of a dozen.
struct VillagerMut<'a> {
    home: &'a mut Option<(i32, i32, i32)>,
    home_dimension: &'a mut String,
    meeting_point: &'a mut Option<(i32, i32, i32)>,
    meeting_point_dimension: &'a mut String,
    next_home_scan: &'a mut i64,
    next_meeting_scan: &'a mut i64,
    gossips: &'a mut GossipContainer,
    last_gossip_decay: &'a mut i64,
    last_gossip_time: &'a mut i64,
    sleeping: &'a mut bool,
    last_slept: &'a mut i64,
    last_woken: &'a mut i64,
    golem_detected_until: &'a mut i64,
    food_level: &'a mut i32,
    inventory: &'a mut beichen_player::entity::living::VillagerInventory,
    breed_birth_at: &'a mut i64,
    job_site: &'a mut Option<(i32, i32, i32)>,
    job_site_dimension: &'a mut String,
    potential_job_site: &'a mut Option<(i32, i32, i32)>,
    potential_job_site_dimension: &'a mut String,
    kind: &'a mut String,
    finalized: &'a mut bool,
}

fn with_villager_mut<R>(
    server: &mut beichen_state::ServerState,
    eid: i32,
    f: impl FnOnce(VillagerMut<'_>) -> R,
) -> Option<R> {
    let e = server.entity_of_mut(eid)?;
    let EntData::Mob(mob) = &mut e.data else { return None };
    let beichen_player::entity::living::MobVariant::Villager {
        home,
        home_dimension,
        meeting_point,
        meeting_point_dimension,
        next_home_scan,
        next_meeting_scan,
        gossips,
        last_gossip_decay,
        last_gossip_time,
        sleeping,
        last_slept,
        last_woken,
        golem_detected_until,
        food_level,
        inventory,
        breed_birth_at,
        job_site,
        job_site_dimension,
        potential_job_site,
        potential_job_site_dimension,
        kind,
        finalized,
        ..
    } = &mut mob.variant
    else {
        return None;
    };
    Some(f(VillagerMut {
        home,
        home_dimension,
        meeting_point,
        meeting_point_dimension,
        next_home_scan,
        next_meeting_scan,
        gossips,
        last_gossip_decay,
        last_gossip_time,
        sleeping,
        last_slept,
        last_woken,
        golem_detected_until,
        food_level,
        inventory,
        breed_birth_at,
        job_site,
        job_site_dimension,
        potential_job_site,
        potential_job_site_dimension,
        kind,
        finalized,
    }))
}

/// The persisted `GlobalPos.dimension` for a claim taken in `level`
/// (`GlobalPos.of(level.dimension(), pos)`, `AcquirePoi`): the level's
/// own resource key, via the server's level table — never a numeric
/// level id, so the value stays correct for custom dimensions and
/// any profile level order. Cloned only on the (rare) claim/transfer
/// paths that stamp it, never per tick.
fn level_dimension_name(server: &beichen_state::ServerState, level: LevelId) -> String {
    server.level(level).dimension_name.clone()
}

/// Which persisted POI mirror's dimension to resolve.
#[derive(Clone, Copy)]
enum PoiMemoryDim {
    Home,
    MeetingPoint,
    JobSite,
    PotentialJobSite,
}

/// The level a POI memory's `GlobalPos` lives in (`poiLevel` in
/// `ValidateNearbyPoi`): the level whose `dimension_name` equals the
/// memory's persisted dimension, via the server's level table.
/// `None` when that dimension is not loaded — callers then leave the
/// memory (and its ticket) untouched instead of validating or
/// releasing against the villager's own level at the same coords.
fn poi_memory_level(
    server: &beichen_state::ServerState,
    eid: i32,
    dim: PoiMemoryDim,
) -> Option<LevelId> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let MobVariant::Villager {
        home_dimension,
        meeting_point_dimension,
        job_site_dimension,
        potential_job_site_dimension,
        ..
    } = &mob.variant
    else {
        return None;
    };
    let key = match dim {
        PoiMemoryDim::Home => home_dimension.as_str(),
        PoiMemoryDim::MeetingPoint => meeting_point_dimension.as_str(),
        PoiMemoryDim::JobSite => job_site_dimension.as_str(),
        PoiMemoryDim::PotentialJobSite => potential_job_site_dimension.as_str(),
    };
    server.level_by_dimension(key)
}

fn with_brain_mut<R>(server: &mut beichen_state::ServerState, eid: i32, f: impl FnOnce(&mut Brain) -> R) -> Option<R> {
    let e = server.entity_of_mut(eid)?;
    let EntData::Mob(mob) = &mut e.data else { return None };
    Some(f(mob.ai.brain.as_mut()?))
}

/// Presence check for one brain memory (the villager's brain is `None` for
/// non-brain mobs, so every caller gets `false` there).
fn brain_has(server: &beichen_state::ServerState, eid: i32, mem: MemoryModuleType) -> bool {
    server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => m.ai.brain.as_ref().map(|b| b.has_memory(mem)),
            _ => None,
        })
        .unwrap_or(false)
}

fn active_activity(server: &beichen_state::ServerState, eid: i32) -> Option<Activity> {
    server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => m
            .ai
            .brain
            .as_ref()
            .and_then(|b| b.get_active_non_core_activity()),
        _ => None,
    })
}

/// `ActivationRange.VILLAGER_PANIC_IMMUNITIES` check (`HIDE`, `PRE_RAID`,
/// `RAID`, `PANIC`) for EAR's `villagers-active-for-panic` immunity. The
/// raid activities are raised by the brain's `SetRaidStatus`
/// (`villager_brain.rs`) off the level's raids state.
pub fn in_panic_activity(mob: &MobData) -> bool {
    mob.ai.brain.as_ref().is_some_and(|b| {
        b.is_active(Activity::Hide)
            || b.is_active(Activity::PreRaid)
            || b.is_active(Activity::Raid)
            || b.is_active(Activity::Panic)
    })
}

/// `ActivationRange.checkEntityImmunities`'s `Villager` arm — the
/// `villagers-work-immunity-*` gate reads `Brain.isActive(Activity.WORK)`.
pub fn is_working(mob: &MobData) -> bool {
    mob.ai
        .brain
        .as_ref()
        .is_some_and(|b| b.is_active(Activity::Work))
}

/// `Brain.updateActivityFromSchedule`'s timeline lookup: `minecraft:villager_schedule` on the
/// overworld clock (`villager_schedule.json`), the adult or the baby track by age.
/// `Villager.getSchedule` (`Villager`) → `Schedule.getActivityAt` for the world's
/// current time of day. `None` for non-villagers.
pub fn scheduled_activity(server: &beichen_state::ServerState, eid: i32) -> Option<Activity> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if !matches!(mob.variant, MobVariant::Villager { .. }) {
        return None;
    }
    let day_time = server.level(e.level).world.level_dat.time_of_day.rem_euclid(24000);
    activity_at(day_time, mob.age < 0)
}

const SCHEDULE_TIMELINE: &str = "minecraft:villager_schedule";
const SCHEDULE_ADULT: &str = "gameplay/villager_activity";
const SCHEDULE_BABY: &str = "gameplay/baby_villager_activity";

/// The activity the schedule holds at `day_time` for an adult or a baby.
fn activity_at(day_time: i64, baby: bool) -> Option<Activity> {
    let track = if baby { SCHEDULE_BABY } else { SCHEDULE_ADULT };
    activity_named(beichen_world::environment::timeline_str(SCHEDULE_TIMELINE, track, day_time)?)
}

/// The activity a schedule keyframe names (`Activity`'s registered ids). The five the
/// villager schedule uses.
fn activity_named(name: &str) -> Option<Activity> {
    Some(match name {
        "minecraft:idle" => Activity::Idle,
        "minecraft:work" => Activity::Work,
        "minecraft:meet" => Activity::Meet,
        "minecraft:play" => Activity::Play,
        "minecraft:rest" => Activity::Rest,
        _ => return None,
    })
}

/// Checks every villager schedule keyframe names an activity the port models. The server runs it
/// at startup, so a schedule the port cannot run stops the start with a message.
pub fn validate_schedule() -> Result<(), String> {
    for track in [SCHEDULE_ADULT, SCHEDULE_BABY] {
        let names = beichen_world::environment::str_keyframes(SCHEDULE_TIMELINE, track)
            .ok_or_else(|| format!("{SCHEDULE_TIMELINE} {track} is not a string track"))?;
        for name in names {
            if activity_named(name).is_none() {
                return Err(format!("{SCHEDULE_TIMELINE} {track}: activity {name} is not modelled"));
            }
        }
    }
    Ok(())
}

/// `VillagerGoalPackages.validateBedPoi` (`VillagerGoalPackages`): a block in
/// `#minecraft:villagers_can_sleep_on_bed` whose `occupied` property is not
/// set. 26.3 replaced the per-block bed check with the tag
/// (`data/minecraft/tags/block/villagers_can_sleep_on_bed.json`, every bed).
fn bed_claimable(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let state = server.level(level).world.block_state(pos);
    state.is_in_tag("minecraft:villagers_can_sleep_on_bed")
        && beichen_world::blocks::prop(state, "occupied") != Some("true")
}

/// The per-tick brain-slice extra; [`post_travel`] runs it after the
/// job-site/restock slice.
fn villager_tick(server: &mut beichen_state::ServerState, eid: i32) {
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let day_time = server
        .level(level)
        .world
        .level_dat
        .time_of_day
        .rem_euclid(24000);
    let Some(snap) = brain_snapshot(server, eid) else { return };

    // `Activity.WORK`'s requirement (`Villager`,
    // `ImmutableSet.of(Pair.of(MemoryModuleType.JOB_SITE,
    // VALUE_PRESENT))`): the claimed job site must live in the brain's
    // `JOB_SITE` memory — the variant field is the port's persisted mirror.
    if let Some((x, y, z)) = snap.job_site {
        if !brain_has(server, eid, MemoryModuleType::JobSite) {
            with_brain_mut(server, eid, |brain| {
                brain.set(
                    MemoryModuleType::JobSite,
                    MemoryValue::BlockPos(BlockPos::new(x, y, z)),
                )
            });
        }
    }
    // `UpdateActivityFromSchedule` runs only from the packages that list it
    // (WORK/REST/MEET/IDLE/PLAY, `VillagerGoalPackages`). PANIC, HIDE,
    // PRE_RAID and RAID have no updater of their own: HIDE hands back from
    // `SetHiddenState` (`SetHiddenState`) and the raid activities
    // from `ResetRaidStatus` (`ResetRaidStatus`), which call
    // `updateActivityFromSchedule` themselves.
    let current = active_activity(server, eid);
    let schedule_driven = matches!(
        current,
        None | Some(Activity::Idle)
            | Some(Activity::Work)
            | Some(Activity::Meet)
            | Some(Activity::Rest)
            | Some(Activity::Play)
    );
    if schedule_driven {
        // `Brain`: the timeline value on the overworld
        // clock, re-evaluated at most every 20 game ticks.
        if let Some(scheduled) = activity_at(day_time, snap.baby) {
            with_brain_mut(server, eid, |brain| {
                brain.update_activity_from_schedule(game_time, scheduled)
            });
        }
    }

    acquire_home(server, eid, level, game_time, &snap);
    acquire_meeting_point(server, eid, level, game_time, &snap);
    validate_pois(server, eid, level, &snap);
    sleep_step(server, eid, level, game_time, &snap);
    panic_golem_step(server, eid, level, game_time, &snap);
    breed_step(server, eid, level, game_time, &snap);
    gossip_step(server, eid, level, game_time, &snap);
}

/// `Villager.inactiveTick` — the port's `customServerAiStep(level, inactive)`
/// slice for an inactive villager (`0005-Entity-Activation-Range-2.0.patch`'s
/// `Villager` hunk). With `tick_inactive_villagers` the brain and the
/// rest of the village pass run exactly as on the active path; otherwise only
/// the gossip decay runs (`maybeDecayGossip`) and the brain is left asleep —
/// the I/O half (`acquire_potential_job_site` / `assign_profession_from_job_site` / `work_at_poi_and_restock` / `villager_tick`) is the same code
/// the active tick runs, with the brain-tick flag flipped.
pub fn inactive_tick(server: &mut beichen_state::ServerState, eid: i32, tick_brain: bool) {
    if tick_brain {
        post_travel(server, eid);
        return;
    }
    gossip_step_only(server, eid);
}

/// The `maybeDecayGossip` half of `Villager.inactiveTick` without the village
/// pass: the port folds the decay into `villager_tick`'s tail, so this calls
/// that one step with the brain switched off.
fn gossip_step_only(server: &mut beichen_state::ServerState, eid: i32) {
    unhappy_step(server, eid);
    let level = server.entity_level(eid);
    let game_time = server.level(level).world_ticks.game_time();
    let Some(snap) = brain_snapshot(server, eid) else { return };
    gossip_step(server, eid, level, game_time, &snap);
}

/// `AcquirePoi(HOME)` (`VillagerGoalPackages`) — same two-phase scan
/// as the job-site claim: candidates by distance, then the
/// `validateBedPoi` filter, then the ticket.
fn acquire_home(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    if snap.home.is_some() || game_time < snap.next_home_scan {
        return;
    }
    // `AcquirePoi` reschedules `20 + r(20)` game ticks apart (overridable by
    // Paper `tick-rates.sensor.villager.nearestbedsensor` or `behavior.villager.acquirepoi`).
    let base_interval = {
        let tr = &server.level_knobs(level).paper_world.tick_rates;
        tr.sensor_rate("villager", "nearestbedsensor")
            .or_else(|| tr.behavior_rate("villager", "acquirepoi"))
            .unwrap_or(20)
    };
    let next = game_time + i64::from(base_interval) + i64::from(server.game_rng().next_int(20));
    with_villager_mut(server, eid, |v| *v.next_home_scan = next);
    let center = BlockPos::new(
        snap.center.x.floor() as i32,
        snap.center.y.floor() as i32,
        snap.center.z.floor() as i32,
    );
    let candidates = server.level_mut(level).poi.find_all_closest_first_with_type(
        |t| t.name == "minecraft:home",
        |_| true,
        center,
        POI_SENSOR_RANGE,
        beichen_world::poi::Occupancy::HasSpace,
    );
    let chosen = candidates
        .into_iter()
        .map(|(pos, _)| pos)
        .find(|pos| bed_claimable(server, level, *pos));
    let Some(chosen) = chosen else { return };
    let claimed = server.level_mut(level).poi.take(
        |t| t.name == "minecraft:home",
        |_, pos| pos == chosen,
        BlockPos::new(center.x, center.y, center.z),
        POI_SENSOR_RANGE,
    );
    if claimed.is_none() {
        return;
    }
    // The `HOME` memory carries the claimed bed (`AcquirePoi` stores the
    // `GlobalPos`); the movement half lives in the brain's Rest package.
    // The dimension is the claiming level's own key (the scan ran in
    // `level`, the villager's level), stamped verbatim for the save.
    let home_dimension = level_dimension_name(server, level);
    with_villager_mut(server, eid, |v| {
        *v.home = Some((chosen.x, chosen.y, chosen.z));
        *v.home_dimension = home_dimension;
    });
    with_brain_mut(server, eid, |brain| {
        brain.set(MemoryModuleType::Home, MemoryValue::BlockPos(chosen));
    });
}

/// `AcquirePoi(MEETING_POINT)` (`VillagerGoalPackages`).
fn acquire_meeting_point(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    if snap.meeting_point.is_some() || game_time < snap.next_meeting_scan {
        return;
    }
    let next = game_time + 20 + i64::from(server.game_rng().next_int(20));
    with_villager_mut(server, eid, |v| *v.next_meeting_scan = next);
    let center = BlockPos::new(
        snap.center.x.floor() as i32,
        snap.center.y.floor() as i32,
        snap.center.z.floor() as i32,
    );
    let chosen = server.level_mut(level).poi.find_closest_with_type(
        |t| t.name == "minecraft:meeting",
        center,
        POI_SENSOR_RANGE,
        beichen_world::poi::Occupancy::HasSpace,
    );
    let Some((chosen, _)) = chosen else { return };
    let claimed = server.level_mut(level).poi.take(
        |t| t.name == "minecraft:meeting",
        |_, pos| pos == chosen,
        center,
        POI_SENSOR_RANGE,
    );
    if claimed.is_none() {
        return;
    }
    // `AcquirePoi(MEETING_POINT)` stores `GlobalPos.of(level.dimension(),
    // bellPos)`: stamp the claiming level's key with the claim, exactly
    // like `HOME` above, so the saved Brain memory round-trips it.
    let meeting_dimension = level_dimension_name(server, level);
    with_villager_mut(server, eid, |v| {
        *v.meeting_point = Some((chosen.x, chosen.y, chosen.z));
        *v.meeting_point_dimension = meeting_dimension;
    });
    with_brain_mut(server, eid, |brain| {
        brain.set(MemoryModuleType::MeetingPoint, MemoryValue::BlockPos(chosen));
    });
}

/// `ValidateNearbyPoi.bedIsOccupiedByVillager` (`ValidateNearbyPoi`): a sleeping
/// villager whose bounding box meets the bed's block (`getEntitiesOfClass(Villager, new AABB(poiPos), isSleeping)`).
fn bed_occupied_by_villager(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let (bx, by, bz) = (pos.x as f64, pos.y as f64, pos.z as f64);
    let lo = Vec3::new(bx, by, bz);
    let hi = Vec3::new(bx + 1.0, by + 1.0, bz + 1.0);
    for eid in store_mobs_in_box_ordered(server, level, lo, hi) {
        let Some(e) = server.entity_of(eid) else { continue };
        let EntData::Mob(mob) = &e.data else { continue };
        let MobVariant::Villager { sleeping, .. } = &mob.variant else { continue };
        if !*sleeping {
            continue;
        }
        let (w, h) = mob.dims();
        let (w, h) = (w as f64, h as f64);
        let p = e.pos;
        if p.x - w / 2.0 < bx + 1.0 && p.x + w / 2.0 > bx && p.y < by + 1.0 && p.y + h > by && p.z - w / 2.0 < bz + 1.0 && p.z + w / 2.0 > bz {
            return true;
        }
    }
    false
}

/// `ValidateNearbyPoi` (`ValidateNearbyPoi`) for HOME and MEETING_POINT:
/// a memory whose POI no longer exists (or whose block changed) is released
/// and erased.
fn validate_pois(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    snap: &BrainSnapshot,
) {
    if let Some(rate) = server
        .level_knobs(level)
        .paper_world
        .tick_rates
        .behavior_rate("villager", "validatenearbypoi")
    {
        if rate > 1 {
            let gt = server.level(level).world_ticks.game_time();
            if (gt + i64::from(eid)).rem_euclid(i64::from(rate)) != 0 {
                return;
            }
        }
    }
    // ValidateNearbyPoi only sees claims within 16 blocks in this dimension.
    // The same coordinates in another dimension are not nearby.
    let nearby = |&(x, y, z): &(i32, i32, i32)| {
        let (dx, dy, dz) = (x as f64 + 0.5 - snap.feet.x, y as f64 + 0.5 - snap.feet.y, z as f64 + 0.5 - snap.feet.z);
        dx * dx + dy * dy + dz * dz < 16.0 * 16.0
    };
    if let Some((x, y, z)) = snap.home.filter(nearby) {
        let pos = BlockPos::new(x, y, z);
        if let Some(poi_level) = poi_memory_level(server, eid, PoiMemoryDim::Home).filter(|&id| id == level) {
                let is_home = server.level_mut(poi_level).poi.get_type(pos).map(|t| t.name == "minecraft:home").unwrap_or(false);
                // `bedIsOccupied` (`ValidateNearbyPoi`): a bed another villager sleeps in.
                let bed_taken = {
                    let state = server.level(poi_level).world.block_state(pos);
                    state.is_in_tag("minecraft:villagers_can_sleep_on_bed") && beichen_world::blocks::prop(state, "occupied") == Some("true")
                } && !snap.sleeping;
                if !is_home {
                    // `!poiLevel.getPoiManager().exists(pos, poiType)` (`ValidateNearbyPoi`): the memory goes, no release.
                    with_villager_mut(server, eid, |v| *v.home = None);
                    with_brain_mut(server, eid, |brain| brain.erase(MemoryModuleType::Home));
                } else if bed_taken {
                    // `memory.erase()`, then the POI is released unless a sleeping villager still holds the bed
                    // (`ValidateNearbyPoi`).
                    with_villager_mut(server, eid, |v| *v.home = None);
                    with_brain_mut(server, eid, |brain| brain.erase(MemoryModuleType::Home));
                    if !bed_occupied_by_villager(server, poi_level, pos) {
                        server.level_mut(poi_level).poi.release(pos);
                    }
                }
        }
    }
    if let Some((x, y, z)) = snap.meeting_point.filter(nearby) {
        let pos = BlockPos::new(x, y, z);
        if let Some(poi_level) = poi_memory_level(server, eid, PoiMemoryDim::MeetingPoint).filter(|&id| id == level) {
            let ok = server
                .level(poi_level)
                .world
                .block_state(pos)
                .block()
                .name()
                == "minecraft:bell"
                && server
                    .level_mut(poi_level)
                    .poi
                    .get_type(pos)
                    .map(|t| t.name == "minecraft:meeting")
                    .unwrap_or(false);
            if !ok {
                server.level_mut(poi_level).poi.release(pos);
                with_villager_mut(server, eid, |v| *v.meeting_point = None);
                with_brain_mut(server, eid, |brain| {
                    brain.erase(MemoryModuleType::MeetingPoint)
                });
            }
        }
    }
    // `ValidateNearbyPoi.create(profession.heldJobSite(), JOB_SITE)`
    // (`VillagerGoalPackages`) — the third memory the vanilla CORE
    // package validates. A broken lectern (or any job block that stops being
    // its POI) frees the villager: the memory is erased and the ticket is
    // returned, which is what lets `AcquirePoi`/`ResetProfession` run again.
    if let Some((x, y, z)) = snap.job_site.filter(nearby) {
        let pos = BlockPos::new(x, y, z);
        if let Some(poi_level) = poi_memory_level(server, eid, PoiMemoryDim::JobSite).filter(|&id| id == level) {
            let poi = server.level_mut(poi_level).poi.get_type(pos);
            let Some(e) = server.entity_of(eid) else { return };
            let EntData::Mob(mob) = &e.data else { return };
            let beichen_player::entity::living::MobVariant::Villager { profession, .. } = &mob.variant else { return };
            let valid = poi.is_some_and(|t| t.name == profession.as_str());
            if !valid {
                server.level_mut(poi_level).poi.release(pos);
                with_villager_mut(server, eid, |v| *v.job_site = None);
                with_brain_mut(server, eid, |brain| brain.erase(MemoryModuleType::JobSite));
            }
        }
    }
    // `ValidateNearbyPoi.create(profession.acquirableJobSite(), POTENTIAL_JOB_SITE)`
    // (`VillagerGoalPackages`) — the potential claim is validated the
    // same way: a POI the manager no longer knows is dropped, and with it the
    // walk target `GoToPotentialJobSite` posted.
    if let Some((x, y, z)) = snap.potential_job_site.filter(nearby) {
        let pos = BlockPos::new(x, y, z);
        if let Some(poi_level) = poi_memory_level(server, eid, PoiMemoryDim::PotentialJobSite).filter(|&id| id == level) {
            let valid = server
                .level_mut(poi_level)
                .poi
                .get_type(pos)
                .map(|t| beichen_world::poi::is_acquirable_job_site(t.name))
                .unwrap_or(false);
            if !valid {
                with_villager_mut(server, eid, |v| *v.potential_job_site = None);
                with_brain_mut(server, eid, |brain| {
                    brain.erase(MemoryModuleType::WalkTarget);
                    brain.erase(MemoryModuleType::PotentialJobSite);
                });
            }
        }
    }
}

/// `SleepInBed` + `WakeUp` (`SleepInBed`, `WakeUp`).
fn sleep_step(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    let resting = active_activity(server, eid) == Some(Activity::Rest);
    if snap.sleeping {
        // `SleepInBed.canStillUse` (`SleepInBed`): REST still
        // active, the body above the bed and close enough to its centre.
        let still = resting
            && snap.home.is_some_and(|(x, y, z)| {
                let dx = snap.feet.x - (x as f64 + 0.5);
                let dy = snap.feet.y - (y as f64 + 0.5);
                let dz = snap.feet.z - (z as f64 + 0.5);
                snap.feet.y > y as f64 + SLEEP_STILL_Y
                    && dx * dx + dy * dy + dz * dz < SLEEP_STILL_DIST * SLEEP_STILL_DIST
            });
        if !still {
            // `SleepInBed.stop` (`SleepInBed`) → `WakeUp`
            // (`WakeUp`): the shared wake, `wake_villager`.
            wake_villager(server, eid, level, snap.home.map(|(x, y, z)| BlockPos::new(x, y, z)), game_time);
        } else {
            // The sleeping body keeps still (the port has no bed-holding
            // pose physics; zeroing the velocity is the same observable).
            if let Some(e) = server.entity_of_mut(eid) {
                e.vel = Vec3::ZERO;
            }
        }
        return;
    }
    if !resting {
        return;
    }
    let Some((x, y, z)) = snap.home else { return };
    let pos = BlockPos::new(x, y, z);
    // `SleepInBed.checkExtraStartConditions` (`SleepInBed`).
    // `body.isPassenger()` (`SleepInBed`): a rider never beds down.
    if server.entity_of(eid).is_some_and(|e| e.vehicle.is_some()) {
        return;
    }
    // `level.dimension() != target.dimension()` (`SleepInBed`): the HOME bed must be
    // in this dimension. Both sides are resource keys — the memory's is
    // read from the variant here (not the per-tick snapshot) and the
    // level's is its cached `dimension_name`.
    let home_in_level = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        match &mob.variant {
            beichen_player::entity::living::MobVariant::Villager { home_dimension, .. } => {
                home_dimension == &server.level(level).dimension_name
            }
            _ => return,
        }
    };
    if !home_in_level {
        return;
    }
    if snap.last_woken != 0 {
        let since = game_time - snap.last_woken;
        if since > 0 && since < WAKE_COOLDOWN {
            return;
        }
    }
    // `SleepInBed.start` runs only when `timestamp > nextOkStartTime` (`SleepInBed`);
    // `stop` sets it to the wake time + 40. The wake time is `LAST_WOKEN` (`WakeUp`).
    if snap.last_woken != 0 && game_time <= snap.last_woken + SLEEP_NEXT_OK_DELAY {
        return;
    }
    let feet = snap.feet;
    let dx = feet.x - (x as f64 + 0.5);
    let dy = feet.y - (y as f64 + 0.5);
    let dz = feet.z - (z as f64 + 0.5);
    if dx * dx + dy * dy + dz * dz >= SLEEP_ENTER_DIST * SLEEP_ENTER_DIST {
        return;
    }
    // `SleepInBed.isValidBedFor` (`SleepInBed`, 26.3): the block is
    // in `#minecraft:villagers_can_sleep_on_bed` (every bed) and unoccupied.
    let state = server.level(level).world.block_state(pos);
    if !state.is_in_tag("minecraft:villagers_can_sleep_on_bed")
        || beichen_world::blocks::prop(state, "occupied") == Some("true")
    {
        return;
    }
    // `SleepInBed.start` (`SleepInBed`): `startSleeping(HOME)`
    // (`LivingEntity` — pose, `setPosToBed` at
    // `y + 0.6875`, zero velocity) then `LAST_SLEPT = timestamp` and the
    // walk-target memories are erased.
    // `SleepInBed.start` closes the doors the villager walked through first
    // (`SleepInBed`).
    close_remembered_doors(server, eid, level, snap.feet);
    set_bed_occupied(server, level, pos, true);
    snap_to_bed(server, eid, level, pos);
    with_villager_mut(server, eid, |v| {
        *v.sleeping = true;
        *v.last_slept = game_time;
    });
    push_sleeping_meta(server, eid, Some(pos));
    with_brain_mut(server, eid, |brain| {
        brain.erase(MemoryModuleType::WalkTarget);
        brain.erase(MemoryModuleType::CantReachWalkTargetSince);
    });
}

/// Push `DATA_POSE` (`SLEEPING` / `STANDING`) and `DATA_SLEEPING_POS_ID`
/// (`LivingEntity.startSleeping` / `stopSleeping`) so tracking clients stay in sync
/// whenever a villager beds down or wakes up.
fn push_sleeping_meta(
    server: &mut beichen_state::ServerState,
    eid: i32,
    bed: Option<BlockPos>,
) {
    use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
    let pose = if bed.is_some() {
        beichen_player::pose::SLEEPING
    } else {
        beichen_player::pose::STANDING
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(EntityDataItem::new(6, EntityDataValue::Pose(pose)));
        e.push_meta(EntityDataItem::new(
            beichen_player::meta::SLEEPING_POS,
            EntityDataValue::OptionalBlockPos(bed),
        ));
    }
}

/// `SleepInBed.start`'s door pass (`SleepInBed`): `InteractWithDoor.
/// closeDoorsThatIHaveOpenedOrPassedThrough(level, body, null, null, doors, nearestEntities)`
/// over the `DOORS_TO_CLOSE` memory, which is kept with the doors that were not closed.
fn close_remembered_doors(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, feet: Vec3) {
    let Some((mut doors, nearest, type_id)) = with_brain_mut(server, eid, |brain| {
        let Some(MemoryValue::GlobalPosSet(doors)) = brain.get(MemoryModuleType::DoorsToClose) else {
            return None;
        };
        let nearest = match brain.get(MemoryModuleType::NearestLivingEntities) {
            Some(MemoryValue::EntityList(ids)) => Some(ids.clone()),
            _ => None,
        };
        Some((doors.clone(), nearest))
    })
    .flatten()
    .and_then(|(doors, nearest)| {
        let type_id = crate::mobs::entity_type_id(server.entity_of(eid)?);
        Some((doors, nearest, type_id))
    }) else {
        return;
    };
    let mut actions = Vec::new();
    {
        let world = crate::mobs::ServerDoorWorld { server, level };
        mc_ai::brain::close_doors_that_i_have_opened_or_passed_through(
            &world,
            &mc_ai::brain::DoorBody { feet, type_id },
            level.0,
            None,
            None,
            &mut doors,
            nearest.as_deref(),
            &mut actions,
        );
    }
    crate::mobs::apply_door_actions(server, level, eid, actions);
    with_brain_mut(server, eid, |brain| {
        brain.set(MemoryModuleType::DoorsToClose, MemoryValue::GlobalPosSet(doors));
    });
}

/// `LivingEntity.setPosToBed` (`LivingEntity`) — the sleeping body
/// is snapped onto the bed's centre at `y + sleepHeight + 0.125` (feet). The
/// height is `AbstractBedBlock.getSleepHeight` via `sleep::sleep_height`.
fn snap_to_bed(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, bed: BlockPos) {
    let Some(sleep_h) = beichen_gameplay_world::sleep::sleep_height(server, level, bed) else {
        return;
    };
    let Some((h, removed)) = server.entity_of(eid).map(|e| {
        let h = match &e.data {
            EntData::Mob(mob) => mob.dims().1 as f64,
            _ => 1.95,
        };
        (h, e.removed)
    }) else {
        return;
    };
    if removed {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.pos = Vec3::new(
            bed.x as f64 + 0.5,
            bed.y as f64 + sleep_h + 0.125 + h / 2.0,
            bed.z as f64 + 0.5,
        );
        e.vel = Vec3::ZERO;
    }
}

/// `LivingEntity.stopSleeping` (`LivingEntity`): the body goes to
/// `BedBlock.findStandUpPosition` (`BedBlock`) for its own dismount
/// box, or to `above.y + 0.1` when no free spot exists. It then turns to face
/// the bed. Vanilla sets the position without a collision check on the fallback,
/// so a bed with no headroom can leave the body's top above the ceiling; the
/// same happens here.
fn stand_up(server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, bed: BlockPos) {
    let Some((w, h, yaw)) = server.entity_of(eid).map(|e| match &e.data {
        EntData::Mob(mob) => {
            let (w, h) = mob.dims();
            (w as f64, h as f64, e.y_rot)
        }
        _ => (0.6, 1.95, e.y_rot),
    }) else {
        return;
    };
    let facing = beichen_world::blocks::prop(server.level(level).world.block_state(bed), "facing")
        .and_then(beichen_world::blocks::dir::from_name)
        .unwrap_or(beichen_world::blocks::dir::NORTH);
    let dismount = beichen_combat::health::DismountType { width: w, height: h, player: false };
    let feet = beichen_combat::health::bed_stand_up_position(server, level, bed, facing, yaw, dismount)
        .unwrap_or_else(|| Vec3::new(bed.x as f64 + 0.5, bed.y as f64 + 1.1, bed.z as f64 + 0.5));
    let yaw = beichen_combat::health::look_at_yaw(feet, bed);
    if let Some(e) = server.entity_of_mut(eid) {
        // The port stores the body's centre; its feet are `pos.y - h / 2`.
        e.pos = Vec3::new(feet.x, feet.y + h / 2.0, feet.z);
        e.y_rot = yaw;
        e.x_rot = 0.0;
        e.vel = Vec3::ZERO;
    }
}

/// `WakeUp` → `LivingEntity.stopSleeping` (`WakeUp`,
/// `LivingEntity`) and `Villager.stopSleeping` (`Villager`):
/// the bed, when there is one, is unoccupied and the body stands up at its
/// dismount spot; `LAST_WOKEN` is stamped. The brain's wake and
/// `BedBlock.kickVillagerOutOfBed` both end here.
pub fn wake_villager(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    bed: Option<BlockPos>,
    game_time: i64,
) {
    if let Some(pos) = bed {
        set_bed_occupied(server, level, pos, false);
        stand_up(server, eid, level, pos);
    }
    let was_sleeping = with_villager_mut(server, eid, |v| {
        let prev = *v.sleeping;
        *v.sleeping = false;
        *v.last_woken = game_time;
        prev
    })
    .unwrap_or(false);
    if was_sleeping {
        let is_dead = server.entity_of(eid).is_some_and(|e| {
            matches!(&e.data, EntData::Mob(m) if m.living.dead)
        });
        if is_dead {
            if let Some(e) = server.entity_of_mut(eid) {
                e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                    beichen_player::meta::SLEEPING_POS,
                    mc_protocol::metadata::EntityDataValue::OptionalBlockPos(None),
                ));
            }
        } else {
            push_sleeping_meta(server, eid, None);
        }
    }
}

/// `BedBlock.kickVillagerOutOfBed` (`BedBlock`): the first sleeping
/// villager whose box meets the bed's cell (`new AABB(pos)`, `AABB.intersects`)
/// is woken. False when no villager sleeps in this bed.
pub fn kick_villager_out_of_bed(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, bed: BlockPos) -> bool {
    let cell = Aabb {
        min_x: bed.x as f64,
        min_y: bed.y as f64,
        min_z: bed.z as f64,
        max_x: bed.x as f64 + 1.0,
        max_y: bed.y as f64 + 1.0,
        max_z: bed.z as f64 + 1.0,
    };
    let nearby = server
        .level_mut(level)
        .entities
        .nearby_entity_eids_in_order(Aabb {
            min_x: cell.min_x - 1.0,
            min_y: cell.min_y - 1.0,
            min_z: cell.min_z - 1.0,
            max_x: cell.max_x + 1.0,
            max_y: cell.max_y + 1.0,
            max_z: cell.max_z + 1.0,
        });
    let entities = &server.level(level).entities;
    let sleeper = nearby.into_iter().find_map(|id| {
        let e = entities.get(id)?;
        if e.removed {
            return None;
        }
        let EntData::Mob(mob) = &e.data else { return None };
        let beichen_player::entity::living::MobVariant::Villager { sleeping: true, .. } = &mob.variant else {
            return None;
        };
        let (w, h) = mob.dims();
        let (w, h) = (w as f64, h as f64);
        // The port stores the body's centre (see `stand_up`).
        let body = Aabb {
            min_x: e.pos.x - w / 2.0,
            min_y: e.pos.y - h / 2.0,
            min_z: e.pos.z - w / 2.0,
            max_x: e.pos.x + w / 2.0,
            max_y: e.pos.y + h / 2.0,
            max_z: e.pos.z + w / 2.0,
        };
        body.intersects(&cell).then_some(e.eid)
    });
    let Some(eid) = sleeper else { return false };
    let game_time = server.level(level).world_ticks.game_time();
    wake_villager(server, eid, level, Some(bed), game_time);
    true
}

/// `VillagerPanicTrigger.tick` (`VillagerPanicTrigger`) and
/// `Villager.spawnGolemIfNeeded` (`Villager`).
fn panic_golem_step(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    if active_activity(server, eid) != Some(Activity::Panic) || game_time.rem_euclid(100) != 0 {
        return;
    }
    spawn_golem_if_needed(server, level, game_time, 3, snap);
}

/// `Villager.spawnGolemIfNeeded(level, timestamp, villagersNeededToAgree)`.
fn spawn_golem_if_needed(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    game_time: i64,
    needed: i32,
    snap: &BrainSnapshot,
) {
    if !wants_to_spawn_golem(snap.last_slept, snap.golem_until, snap.golem_memory, game_time) {
        return;
    }
    // `AABB villagerSearchBox = this.getBoundingBox().inflate(10, 10, 10)`.
    let lo = Vec3::new(snap.center.x - 10.5, snap.center.y - 10.5, snap.center.z - 10.5);
    let hi = Vec3::new(snap.center.x + 10.5, snap.center.y + 10.5, snap.center.z + 10.5);
    let candidates = store_mobs_in_box_ordered(server, level, lo, hi);
    let mut wanters: Vec<i32> = Vec::new();
    let entities = &server.level(level).entities;
    for other_eid in candidates {
        let Some(e) = entities.get(other_eid) else { continue };
        let EntData::Mob(mob) = &e.data else { continue };
        if mob.type_name() != "minecraft:villager" {
            continue;
        }
        let beichen_player::entity::living::MobVariant::Villager {
            last_slept,
            golem_detected_until,
            ..
        } = &mob.variant
        else {
            continue;
        };
        let dx = (e.pos.x - snap.center.x).abs();
        let dy = (e.pos.y - snap.center.y).abs();
        let dz = (e.pos.z - snap.center.z).abs();
        if dx > 10.0 || dy > 10.0 || dz > 10.0 {
            continue;
        }
        let golem_memory = mob
            .ai
            .brain
            .as_ref()
            .map(|b| b.has_memory(MemoryModuleType::GolemDetectedRecently))
            .unwrap_or(false);
        if wants_to_spawn_golem(*last_slept, *golem_detected_until, golem_memory, game_time) {
            wanters.push(e.eid);
            if wanters.len() as i32 >= 5 {
                break;
            }
        }
    }
    if (wanters.len() as i32) < needed {
        return;
    }
    // `SpawnUtil.trySpawnMob(IRON_GOLEM, MOB_SUMMONED, level,
    // this.blockPosition(), 10, 8, 6, LEGACY_IRON_GOLEM, false)`.
    let start = BlockPos::new(
        snap.center.x.floor() as i32,
        snap.center.y.floor() as i32,
        snap.center.z.floor() as i32,
    );
    let Some(pos) = try_spawn_iron_golem(server, level, start) else {
        return;
    };
    if spawn_summoned(server, level, pos).is_none() {
        return;
    }
    // `nearbyVillagers.forEach(GolemSensor::golemDetected)`.
    for id in wanters {
        with_villager_mut(server, id, |v| {
            *v.golem_detected_until = game_time + GOLEM_MEMORY_TTL
        });
        with_brain_mut(server, id, |brain| {
            brain.set_with_expiry(
                MemoryModuleType::GolemDetectedRecently,
                MemoryValue::Bool(true),
                GOLEM_MEMORY_TTL,
            );
        });
    }
}

/// One villager's cached sensor list: the villagers around it at the last refresh, in store order, and the tick of the
/// next refresh.
pub struct PartnerList {
    refresh_at: i64,
    ids: Vec<i32>,
}

/// Radius of the cached list. The searches read villagers within 8 blocks (`InteractWith.of(VILLAGER, 8, …)`,
/// `VillagerGoalPackages`; `TradeWithVillager`'s meet range) and re-test that distance live every tick; a
/// villager walks under 5 blocks in a 20-tick refresh period, so a list of 16 never misses one that enters the 8.
const PARTNER_LIST_RADIUS: f64 = 16.0;

/// The villager's `NEAREST_LIVING_ENTITIES` / `NEAREST_VISIBLE_LIVING_ENTITIES` stand-in (see
/// [`DEFAULT_PARTNER_LIST_INTERVAL`]): the cached list, refreshed from the store's fine same-tick spatial index when its
/// time has come. The first refresh comes after a random `0..interval` ticks drawn from the villager's own stream
/// (`Sensor`). A refresh is `NearestLivingEntitySensor.doTick` (`NearestLivingEntitySensor`): the
/// living entities around the body except itself, sorted by `distanceToSqr` (store order breaks ties), then filtered by
/// `Sensor.isEntityTargetable` (`Sensor`, `TargetingConditions.forNonCombat()` with its range set to the body's
/// follow range by `updateTargetingConditionRanges`, `Sensor`): within `max(range * target.getVisibilityPercent
/// (targeter), 2.0)` blocks (`TargetingConditions`; an invisible, unarmoured villager is seen from about 2
/// blocks), and in line of sight — one eye-to-eye clip per candidate per refresh. The list is handed out by value; give
/// it back with [`store_partner_list`].
fn partner_candidates(server: &mut beichen_state::ServerState, level: LevelId, eid: i32, center: Vec3, game_time: i64) -> PartnerList {
    let interval = PARTNER_LIST_INTERVAL.get();
    let mut list = match server.mob_ai_mut().villager_partners.remove(&eid) {
        Some(list) => list,
        None => {
            let phase = server.entity_random(eid).map_or(0, |rng| rng.next_int(interval as i32));
            PartnerList { refresh_at: game_time + i64::from(phase), ids: Vec::new() }
        }
    };
    if game_time >= list.refresh_at {
        list.refresh_at = game_time + interval;
        list.ids.clear();
        let (feet, follow_range, my_type) = server.entity_of(eid).map_or((center, 32.0, 0), |e| {
            let state = match &e.data {
                EntData::Mob(m) => Some((m.ai.state.follow_range, crate::mobs::store_mob_entity_ref(e, m).type_id)),
                _ => None,
            };
            (e.feet_pos(), state.map_or(32.0, |s| s.0), state.map_or(0, |s| s.1))
        });
        let r = PARTNER_LIST_RADIUS;
        let area = Aabb::new(center.x - r, center.y - r, center.z - r, center.x + r, center.y + r, center.z + r);
        let entities = &mut server.level_mut(level).entities;
        entities.nearby_entity_eids(area, &mut list.ids);
        // `(distanceToSqr, store position, id)`: nearest first, store order on a tie.
        let mut ranked: Vec<(f64, usize, i32)> = list
            .ids
            .iter()
            .filter(|&&t| t != eid)
            .filter_map(|&t| {
                let e = entities.get(t)?;
                let EntData::Mob(mob) = &e.data else { return None };
                let (dx, dy, dz) = (e.pos.x - center.x, e.pos.y - center.y, e.pos.z - center.z);
                let villager = matches!(&e.data, EntData::Mob(m) if matches!(m.variant, MobVariant::Villager { .. }));
                if e.removed || !villager || dx * dx + dy * dy + dz * dz > r * r {
                    return None;
                }
                let f = e.feet_pos();
                let d = (f.x - feet.x).powi(2) + (f.y - feet.y).powi(2) + (f.z - feet.z).powi(2);
                // `TargetingConditions.test`: `visibilityDistance = max(range * visibilityPercent, 2.0)`.
                let seen_from = (follow_range * crate::mobs::store_mob_entity_ref(e, mob).visibility_percent_for(my_type)).max(2.0);
                if d > seen_from * seen_from {
                    return None;
                }
                Some((d, entities.position_of(t)?, t))
            })
            .collect();
        ranked.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        list.ids.clear();
        list.ids.extend(ranked.into_iter().map(|(_, _, t)| t));
        let srv = &*server;
        list.ids.retain(|&t| crate::mobs::alert::has_line_of_sight(srv, eid, t));
    }
    list
}

/// Puts a villager's list back after a search, and prunes the lists of removed villagers once the table has doubled.
fn store_partner_list(server: &mut beichen_state::ServerState, eid: i32, list: PartnerList) {
    server.mob_ai_mut().villager_partners.insert(eid, list);
    if server.mob_ai().villager_partners.len() >= server.mob_ai().villager_partners_prune_at {
        let mut lists = std::mem::take(&mut server.mob_ai_mut().villager_partners);
        let srv = &*server;
        lists.retain(|&k, _| srv.entity_of(k).is_some_and(|e| !e.removed));
        server.mob_ai_mut().villager_partners_prune_at = (lists.len() * 2).max(64);
        server.mob_ai_mut().villager_partners = lists;
    }
}

/// `Villager.golemSpawnConditionsMet` (`Villager`): the `LAST_SLEPT`
/// memory is present and younger than 24000 ticks. The port keeps that memory as `last_slept`, where 0 is absent.
fn golem_spawn_conditions_met(last_slept: i64, game_time: i64) -> bool {
    last_slept != 0 && game_time - last_slept < GOLEM_SLEEP_WINDOW
}

/// `Villager.wantsToSpawnGolem` (`Villager`): the sleep conditions
/// hold and the villager does not remember a golem detected recently
/// (`GOLEM_DETECTED_RECENTLY` absent). The brain memory is the gate
/// vanilla reads; `golem_until` is the port's persisted mirror of the
/// same expiry, stamped when this villager agreed to a spawn, and a
/// live golem in sight keeps refreshing the brain memory through
/// `GolemSensor` even after that mirror lapses.
fn wants_to_spawn_golem(last_slept: i64, golem_until: i64, golem_memory: bool, game_time: i64) -> bool {
    golem_spawn_conditions_met(last_slept, game_time) && golem_until <= game_time && !golem_memory
}

/// `SpawnUtil.trySpawnMob` with the `LEGACY_IRON_GOLEM` strategy
/// (`SpawnUtil`) — `spawnAttempts = 10`, `spawnRangeXZ = 8`,
/// `spawnRangeY = 6`, `checkCollisions = false`; returns the feet position of
/// the chosen spot.
fn try_spawn_iron_golem(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    start: BlockPos,
) -> Option<BlockPos> {
    const ATTEMPTS: i32 = 10;
    const RANGE_XZ: i32 = 8;
    const RANGE_Y: i32 = 6;
    for _ in 0..ATTEMPTS {
        // `SpawnUtil.trySpawnMob`'s cell rolls are `level.getRandom()`
        // (`SpawnUtil`) — the shared game stream is the level
        // stand-in.
        let dx = server.game_rng().next_int(2 * RANGE_XZ + 1) - RANGE_XZ;
        let dz = server.game_rng().next_int(2 * RANGE_XZ + 1) - RANGE_XZ;
        let mut search = BlockPos::new(start.x + dx, start.y + RANGE_Y, start.z + dz);
        if !move_to_possible_spawn_position(server, level, RANGE_Y, &mut search) {
            continue;
        }
        return Some(search);
    }
    None
}

/// `SpawnUtil.moveToPossibleSpawnPosition` (`SpawnUtil`) with the
/// `LEGACY_IRON_GOLEM` strategy: walk down from `start.y + rangeY`,
/// testing each (support, cell above) pair; the first pair the
/// strategy accepts wins and the feet cell is the cell above the
/// support.
fn move_to_possible_spawn_position(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    range_y: i32,
    search: &mut BlockPos,
) -> bool {
    // `aboveState` starts at the state of the top of the search column and
    // each iteration reuses the previous block's state (`SpawnUtil`).
    let mut above_state = server.level(level).world.block_state(*search);
    for _ in 0..=2 * range_y {
        search.y -= 1;
        let current = server.level(level).world.block_state(*search);
        if legacy_iron_golem_can_spawn_on(server, level, *search, &current, &above_state) {
            search.y += 1;
            return true;
        }
        above_state = current;
    }
    false
}

/// `SpawnUtil.Strategy.LEGACY_IRON_GOLEM` (`SpawnUtil`): the support
/// block must have a solid top surface (FULL face sturdy up, direction
/// ordinal 1) and must not be one of the legacy exclusions, and the
/// cell above it (the feet cell) must be air or liquid. The feet cell
/// and the two cells above it must not be a full block or rails, and
/// the two cells above must not be water.
fn legacy_iron_golem_can_spawn_on(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    support_pos: BlockPos,
    support: &mc_data::block::BlockState,
    above: &mc_data::block::BlockState,
) -> bool {
    let name = support.block().name();
    let banned = matches!(
        name,
        "minecraft:cobweb"
            | "minecraft:cactus"
            | "minecraft:glass_pane"
            | "minecraft:conduit"
            | "minecraft:ice"
            | "minecraft:tnt"
            | "minecraft:glowstone"
            | "minecraft:beacon"
            | "minecraft:sea_lantern"
            | "minecraft:frosted_ice"
            | "minecraft:tinted_glass"
            | "minecraft:glass"
    ) || name.ends_with("_stained_glass")
        || name.ends_with("_stained_glass_pane")
        || name.ends_with("_leaves");
    if banned {
        return false;
    }
    if !support.is_face_sturdy(1) && name != "minecraft:powder_snow" {
        return false;
    }
    if !(above.is_air() || above.physics().liquid) {
        return false;
    }
    for dy in 1..=2 {
        let pos = BlockPos::new(support_pos.x, support_pos.y + 1 + dy, support_pos.z);
        let state = server.level(level).world.block_state(pos);
        if is_full_collision_block(&state) {
            return false;
        }
        let cell_name = state.block().name();
        if cell_name == "minecraft:rail" || cell_name.ends_with("_rail") {
            return false;
        }
        if cell_name == "minecraft:water" || cell_name == "minecraft:bubble_column" {
            return false;
        }
    }
    true
}

/// Whether the state's collision shape is exactly the unit cube.
fn is_full_collision_block(state: &mc_data::block::BlockState) -> bool {
    let shape = state.collision_shape();
    shape.len() == 1 && shape[0] == Aabb::UNIT
}

/// `EntityType.create(level, MOB_SUMMONED)` + `addFreshEntityWithPassengers`
/// for the golem (`SpawnUtil`).
fn spawn_summoned(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
) -> Option<i32> {
    crate::mobs::spawn_summoned_mob(
        server,
        level,
        "minecraft:iron_golem",
        pos.x as f64 + 0.5,
        pos.y as f64,
        pos.z as f64 + 0.5,
    )
}

/// `SpawnEggItem.spawnOffspringFromSpawnEgg` on a villager (`SpawnEggItem`): `Villager.getBreedOffspring(level,
/// self)` (`Villager`) with the partner being the villager itself, so the mother and the father are its own type.
/// The child is finalized with the rolled type and no profession, and has no bed (the breed path's `breed`,
/// is not run). The caller makes the baby (age) and runs the egg's consume.
pub fn egg_offspring(server: &mut beichen_state::ServerState, parent: i32, level: beichen_state::level::LevelId, pos: Vec3) -> Option<i32> {
    // `this.random.nextDouble()` (`Villager`), then the biome at `blockPosition()`.
    let roll = server.entity_random(parent).map(|r| r.next_f64()).unwrap_or(0.0);
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let biome_type = villager_type_for_biome(crate::spawning::biome_name_at(server, level, block));
    let kind = villager_kind(server, parent).unwrap_or_default();
    let child_type = breed_villager_type(roll, biome_type, &kind, &kind).to_string();
    let child = crate::mobs::interact::spawn_offspring(server, level, "minecraft:villager", pos, "breeding")?;
    with_villager_mut(server, child, |v| {
        *v.kind = child_type;
        *v.finalized = true;
    });
    // `Villager.getBreedOffspring` (`Villager`) finalizes the child
    //  before `addFreshEntity` (`VillagerMakeLove`), so
    // vanilla's pairing packet already carries the rolled type and the flag.
    // The port adds the child first, so both slots it wrote are pushed the way
    // `entityData.set` does (`SynchedEntityData`); without the
    // `DATA_VILLAGER_DATA` push the client keeps the plains/no-profession
    // default and draws the wrong clothes.
    push_villager_data(server, child);
    push_villager_data_finalized(server, child);
    Some(child)
}

/// `VillagerMakeLove` (`VillagerMakeLove`) — pairing, the love
/// window, the vacant-bed requirement and the birth. The walk half is the
/// brain's `VillagerMakeLove` behavior.
fn breed_step(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    // `isBreedingPossible`: a live villager partner + both
    // `canBreed`.
    if let Some(target) = snap.breed_target {
        let partner = partner_snapshot(server, target);
        let Some((partner_pos, partner_ok)) = partner else {
            with_brain_mut(server, eid, |b| b.erase(MemoryModuleType::BreedTarget));
            return;
        };
        let ok = can_breed(snap.age, snap.food_level, snap.sleeping) && partner_ok;
        if !ok {
            with_brain_mut(server, eid, |b| b.erase(MemoryModuleType::BreedTarget));
            with_villager_mut(server, eid, |v| *v.breed_birth_at = 0);
            return;
        }
        let dx = snap.center.x - partner_pos.x;
        let dy = snap.center.y - partner_pos.y;
        let dz = snap.center.z - partner_pos.z;
        if dx * dx + dy * dy + dz * dz > BREED_DIST_SQR {
            return;
        }
        // `tick`: the gaze/walk pair + the birth once the window
        // elapsed (a 1-in-35 heart event before then).
        if game_time < snap.breed_birth_at {
            // `VillagerMakeLove.tick` — `body.getRandom().nextInt(35)
            // == 0`, the starting villager's own `Entity.random` stream.
            let hearts = server
                .entity_random(eid)
                .map(|rng| rng.next_int(35) == 0)
                .unwrap_or(false);
            if hearts {
                crate::entities::broadcast_entity_event(server, target, mc_data::entity_event::LOVE_HEARTS);
                crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::LOVE_HEARTS);
            }
            return;
        }
        give_birth(server, eid, target, level, game_time, snap);
        return;
    }
    // Pairing (`InteractWith.of(VILLAGER, 8, canBreed, canBreed,
    // BREED_TARGET, …)`, `VillagerGoalPackages`): only while
    // idle, with food and no bed occupancy.
    if active_activity(server, eid) != Some(Activity::Idle) {
        return;
    }
    if !can_breed(snap.age, snap.food_level, snap.sleeping) {
        return;
    }
    let list = partner_candidates(server, level, eid, snap.center, game_time);
    let mut chosen: Option<i32> = None;
    // The cached list is already in store order, so the first villager that passes the live filters is the match a
    // whole-store walk found.
    for &cand in &list.ids {
        if cand == eid {
            continue;
        }
        let Some(e) = server.entity_of(cand) else { continue };
        if e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else { continue };
        if mob.type_name() != "minecraft:villager" {
            continue;
        }
        if mob
            .ai
            .brain
            .as_ref()
            .map(|b| b.has_memory(MemoryModuleType::BreedTarget))
            .unwrap_or(false)
        {
            continue;
        }
        let beichen_player::entity::living::MobVariant::Villager {
            food_level,
            inventory,
            sleeping,
            ..
        } = &mob.variant
        else {
            continue;
        };
        let dx = e.pos.x - snap.center.x;
        let dy = e.pos.y - snap.center.y;
        let dz = e.pos.z - snap.center.z;
        if dx * dx + dy * dy + dz * dz > 64.0 {
            continue;
        }
        if !can_breed(mob.age, breed_food(*food_level, inventory), *sleeping) {
            continue;
        }
        chosen = Some(e.eid);
        break;
    }
    store_partner_list(server, eid, list);
    let Some(target) = chosen else { return };
    // `VillagerMakeLove.start`: both sides get `BREED_TARGET`,
    // the heart event fires and the window is `275 + r(50)` —
    // `body.getRandom().nextInt(50)`, the starting villager's own
    // `Entity.random` stream.
    let duration = BREED_WINDOW.0
        + server
            .entity_random(eid)
            .map(|rng| rng.next_int(BREED_WINDOW.1))
            .unwrap_or(0);
    with_brain_mut(server, eid, |b| {
        b.set(MemoryModuleType::BreedTarget, MemoryValue::Entity(target))
    });
    with_brain_mut(server, target, |b| {
        b.set(MemoryModuleType::BreedTarget, MemoryValue::Entity(eid))
    });
    with_villager_mut(server, eid, |v| *v.breed_birth_at = game_time + duration as i64);
    with_villager_mut(server, target, |v| *v.breed_birth_at = game_time + duration as i64);
    crate::entities::broadcast_entity_event(server, target, mc_data::entity_event::IN_LOVE_HEARTS);
    crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::IN_LOVE_HEARTS);
}

/// `Villager.canBreed` (`Villager`): the food sum
/// ([`breed_food`]) reaches `BREEDING_FOOD_THRESHOLD`, the villager is not
/// sleeping and it is an adult.
fn can_breed(age: i32, food_level: i32, sleeping: bool) -> bool {
    food_level >= BREED_FOOD && !sleeping && age == 0
}

/// `Villager.canBreed`'s food sum (`Villager`): `foodLevel +
/// countFoodPointsInInventory()`.
fn breed_food(food_level: i32, inventory: &beichen_player::entity::living::VillagerInventory) -> i32 {
    food_level + count_food_points(inventory)
}

fn item_named(name: &str) -> mc_data::item::Item {
    mc_data::item::Item::from_name(name).unwrap_or(mc_data::item::Item::AIR)
}

/// `ItemStack.get(DataComponents.VILLAGER_FOOD)` (`Villager`;
/// `countFoodPointsInInventory`): 26.3 replaced
/// `Villager.FOOD_POINTS` (a hard-coded `{bread 4, potato 1, carrot 1,
/// beetroot 1}` map) with the `minecraft:villager_food` data component, so
/// the nutrition rides on the item — a datapack can add a villager food
/// without touching the villager.
fn villager_food_points(stack: &mc_protocol::item::ItemStack) -> Option<i32> {
    // `item_components` is the cached parse of the item's default components —
    // `consumables_parse` reads the same base plus patch overrides, and no
    // patch override touches `villager_food`, so the values are identical.
    // This runs per inventory slot per villager per tick (`brain_snapshot`),
    // so it must not allocate.
    mc_rules::consumables::item_components(stack.item).villager_food
}

/// `Villager.countFoodPointsInInventory` (`Villager`, 26.3):
/// `sum(item.count() * food.nutrition())` over every inventory slot.
fn count_food_points(inventory: &beichen_player::entity::living::VillagerInventory) -> i32 {
    let mut points = 0;
    for slot in 0..inventory.container_size() as usize {
        let stack = inventory.get_item(slot);
        if let Some(nutrition) = villager_food_points(stack) {
            points += stack.count * nutrition;
        }
    }
    points
}

/// `Villager.hasExcessFood` (`Villager`): at least 24 food points
/// in the inventory.
fn has_excess_food(inventory: &beichen_player::entity::living::VillagerInventory) -> bool {
    count_food_points(inventory) >= 24
}

/// `Villager.eatUntilFull` (`Villager`) then `digestFood(12)`
/// (`Villager`). Vanilla `foodLevel -= amount` is not clamped.
fn eat_and_digest_food(
    food_level: &mut i32,
    inventory: &mut beichen_player::entity::living::VillagerInventory,
) {
    if *food_level < BREED_FOOD && count_food_points(inventory) != 0 {
        // `Villager.eatUntilFull` (`Villager`, 26.3) consumes
        // `toRemove` items per slot and removes them in one call once the
        // villager is no longer hungry — the per-item removal is the same
        // stream of `foodLevel += nutrition` steps.
        'slots: for slot in 0..inventory.container_size() as usize {
            let stack = inventory.get_item(slot).clone();
            let Some(points) = villager_food_points(&stack) else {
                continue;
            };
            let mut to_remove = 0;
            for _ in 0..stack.count {
                *food_level += points;
                to_remove += 1;
                if *food_level >= BREED_FOOD {
                    inventory.remove_item(slot, to_remove);
                    break 'slots;
                }
            }
            inventory.remove_item(slot, to_remove);
        }
    }
    *food_level -= 12;
}

/// `Villager.wantsToPickUp` (`Villager`):
/// a `#villager_picks_up` item, an item carrying the `minecraft:villager_food`
/// component, or one of the profession's `requestedItems` (`requested_items`,
/// the farmer's set, `VillagerProfession`), that `canAddItem`
/// fits (`Villager`).
pub fn wants_to_pick_up(mob: &MobData, stack: &ItemStack) -> bool {
    let MobVariant::Villager { profession, inventory, .. } = &mob.variant else {
        return false;
    };
    // `profession().value().requestedItems().contains(item)` (`Villager`).
    let requested = requested_items(profession).iter().any(|name| item_named(name) == stack.item);
    // `itemStack.is(ItemTags.VILLAGER_PICKS_UP) || itemStack.has(
    // DataComponents.VILLAGER_FOOD) || profession().requestedItems()
    // .contains(item)` (`Villager`, 26.3): the component test
    // reads the item entity's own stack, so a `villager_food` applied by
    // patch (`/summon item … {Item:{components:{…}}}`) counts too.
    let is_villager_food = mc_rules::consumables::item_components(stack.item).villager_food.is_some();
    (mc_data::tags::item_contains("villager_picks_up", stack.item.0) || is_villager_food || requested)
        && inventory.can_add_item(stack)
}

/// `InventoryCarrier.pickUpItem` (`InventoryCarrier`) for a villager:
/// `canAddItem` guards the `addItem`; the taker is announced with
/// `mob.take(itemEntity, count - remainder)` (`LivingEntity.take`,
/// `LivingEntity` — the `take_item_entity` packet to the item's
/// trackers); an empty remainder discards the item entity, otherwise the
/// entity keeps the leftover count.
pub fn pick_up_item(server: &mut beichen_state::ServerState, eid: i32, item_eid: i32) {
    let Some(stack) = server.entity_of(item_eid).and_then(|e| match &e.data {
        EntData::Item { stack, .. } => Some(stack.clone()),
        _ => None,
    }) else {
        return;
    };
    if stack.count <= 0 {
        return;
    }
    // `SimpleContainer.canAddItem` (`SimpleContainer`) — the same
    // `hasSpace` gate `InventoryCarrier.pickUpItem` runs before
    // `onItemPickup`/`addItem` (`InventoryCarrier`).
    let can_add = with_villager_mut(server, eid, |v| v.inventory.can_add_item(&stack))
        .unwrap_or(false);
    if !can_add {
        return;
    }
    if !beichen_gameplay_world::entity_events::pickup_allowed(server, eid, item_eid) {
        return;
    }
    // `Mob.onItemPickup` (`Mob`) runs before the shrink.
    let thrower = beichen_gameplay_world::advancements::item_thrower(server, item_eid);
    beichen_gameplay_world::advancements::item_picked_up(server, eid, &stack, thrower);
    let remainder = with_villager_mut(server, eid, |v| v.inventory.add_item(&stack).count)
        .unwrap_or(stack.count);
    // `mob.take(itemEntity, count - remainder.getCount())`
    // (`InventoryCarrier`) → `LivingEntity.take`
    // (`LivingEntity`) — `take_item_entity` to the item's
    // trackers; the pickup sound is the client's
    // (`ClientPacketListener.handleTakeItemEntity`).
    let taken = stack.count - remainder;
    if taken > 0 {
        crate::entities::send_take_item_entity_to_trackers(server, item_eid, eid, taken);
    }
    if remainder <= 0 {
        crate::entities::remove_entity_with_cause(server, item_eid, beichen_player::entity::store::RemovalCause::Pickup);
    } else if let Some(e) = server.entity_of_mut(item_eid) {
        if let EntData::Item { stack, .. } = &mut e.data {
            stack.count = remainder;
        }
        // The stack count is entity metadata slot 8 (`ItemEntity.ITEM` —
        // `ItemEntity`); the tracker needs the shrunken stack.
        let stack = match &e.data {
            EntData::Item { stack, .. } => stack.clone(),
            _ => return,
        };
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            8,
            mc_protocol::metadata::EntityDataValue::ItemStack(
                mc_protocol::item::Slot(Some(stack)),
            ),
        ));
        e.meta_rev += 1;
    }
}

/// `UseBonemeal`'s stock (`UseBonemeal`): the inventory count of bone meal.
pub fn bone_meal_stock(mob: &MobData) -> i32 {
    match &mob.variant {
        MobVariant::Villager { inventory, .. } => inventory.count_item(item_named("minecraft:bone_meal")),
        _ => 0,
    }
}

/// `VillagerData.profession().is(FARMER)` (`VillagerProfession`) —
/// `HarvestFarmland`'s start gate (`HarvestFarmland`).
pub fn is_farmer(mob: &MobData) -> bool {
    matches!(&mob.variant, MobVariant::Villager { profession, .. } if profession == "minecraft:farmer")
}

/// `Villager.hasFarmSeeds()` (`Villager`):
/// `getInventory().hasAnyMatching(item -> item.is(ItemTags.VILLAGER_PLANTABLE_SEEDS))`.
pub fn has_farm_seeds(mob: &MobData) -> bool {
    use beichen_world::list_container::ListBackedContainer as _;
    match &mob.variant {
        MobVariant::Villager { inventory, .. } => inventory.items().iter().any(|stack| {
            mc_data::tags::item_contains("villager_plantable_seeds", stack.item.0)
        }),
        _ => false,
    }
}

/// `VillagerProfession.secondaryPoi()`: the `SecondaryPoiSensor` block set
/// (`VillagerProfession`). Only the farmer registers one
/// (`ImmutableSet.of(Blocks.FARMLAND)`); every other profession passes
/// `ImmutableSet.of()` through the short `register` overload
/// (`VillagerProfession`).
pub fn secondary_poi_blocks(mob: &MobData) -> &'static [&'static str] {
    match &mob.variant {
        MobVariant::Villager { profession, .. } if profession == "minecraft:farmer" => {
            &["minecraft:farmland"]
        }
        _ => &[],
    }
}

/// `BoneMealItem.growCrop`'s `itemStack.shrink(1)` (`BoneMealItem`): one
/// bone meal leaves the villager's inventory per grow on a valid crop.
pub fn consume_bone_meal(server: &mut beichen_state::ServerState, eid: i32) {
    let bone_meal = item_named("minecraft:bone_meal");
    with_villager_mut(server, eid, |v| {
        if let Some(slot) =
            (0..v.inventory.container_size() as usize).find(|&slot| v.inventory.get_item(slot).item == bone_meal)
        {
            v.inventory.remove_item(slot, 1);
        }
    });
}

/// `HarvestFarmland.tick`'s reap arm (`HarvestFarmland`):
/// `level.destroyBlock(aboveFarmlandPos, true, body)` — the block breaks with
/// its loot and experience, the villager as the breaker.
pub fn harvest_crop(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    let level = server.entity_level(eid);
    server.destroy_block(level, pos, true, Some(eid));
}

/// `HarvestFarmland.tick`'s replant arm (`HarvestFarmland`).
///
/// The first `#minecraft:villager_plantable_seeds` stack in the villager's
/// inventory places `Block.byItem(item).defaultBlockState()` at `pos`
/// (`setBlockAndUpdate`), fires `GameEvent.BLOCK_PLACE` with the villager and
/// the new state as its context, plays `SoundEvents.CROP_PLANTED` on
/// `SoundSource.BLOCKS` at 1.0/1.0, shrinks the stack by one and empties the
/// slot when it ran out.
pub fn replant_crop(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) {
    use beichen_world::list_container::ListBackedContainer as _;
    let level = server.entity_level(eid);
    // The stack pick reads the inventory; the write happens afterwards (the
    // block write needs `&mut Server`).
    let Some((slot, item)) = with_villager_mut(server, eid, |v| {
        (0..v.inventory.container_size() as usize)
            .find(|&slot| {
                let stack = v.inventory.get_item(slot);
                !stack.is_empty()
                    && mc_data::tags::item_contains("villager_plantable_seeds", stack.item.0)
            })
            .map(|slot| (slot, v.inventory.get_item(slot).item))
    })
    .flatten() else {
        return;
    };
    // `BlockItem.getBlock()` → `Block.byItem` (`Block`): an item
    // without a block form never plants.
    let Some(block) = mc_data::block::Block::by_item(item) else { return };
    let state = block.default_state();
    let flags = beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE;
    // `setBlockAndUpdate` returns false on a no-op (`Level.setBlock`).
    if server.set_block(level, pos, state, flags).is_none() {
        return;
    }
    // `level.gameEvent(GameEvent.BLOCK_PLACE, pos, Context.of(body, place))`
    // .
    beichen_world::access::LevelAccess::game_event_at(
        &mut server.level_ctx(level),
        beichen_world::game_event::GameEvent::BLOCK_PLACE,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(state)),
    );
    // `level.playSound(null, x, y, z, SoundEvents.CROP_PLANTED,
    // SoundSource.BLOCKS, 1.0F, 1.0F)`.
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:item.crop.plant",
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    // `itemStack.shrink(1)`; the slot empties when it ran out.
    with_villager_mut(server, eid, |v| {
        v.inventory.remove_item(slot, 1);
    });
}

/// `TradeWithVillager.tick`'s hand-out (`TradeWithVillager`), minus
/// the `body.gossip(level, target, timestamp)` call, which `gossip_step` runs
/// for the same pair.
///
/// The villager trades only within 5.0 squared distance. It gives half
/// a stack of food points when `hasExcessFood()` and either it is a farmer or
/// the partner `wantsMoreFood()`, half its wheat when it is a farmer
/// holding more than half a stack, and half of any item the partner's
/// profession requests but its own does not.
pub fn trade_items(server: &mut beichen_state::ServerState, eid: i32, target: i32) {
    if server.entity_of(target).is_none() {
        return;
    }
    let (self_pos, target_pos) = {
        let (Some(a), Some(b)) = (server.entity_of(eid), server.entity_of(target)) else {
            return;
        };
        (a.pos, b.pos)
    };
    let dx = self_pos.x - target_pos.x;
    let dy = self_pos.y - target_pos.y;
    let dz = self_pos.z - target_pos.z;
    if dx * dx + dy * dy + dz * dz > 5.0 {
        return;
    }
    // Everything below reads both inventories; the throw needs `&mut Server`.
    let mine = partner_profession(server, eid).unwrap_or_default();
    let target_food = partner_food_stock(server, target);
    let target_prof = partner_profession(server, target);
    let Some((is_farmer, excess_food, target_wants_food, wheat_half, trades)) =
        with_villager_mut(server, eid, |v| {
            let is_farmer = mine == "minecraft:farmer";
            let excess_food = has_excess_food(v.inventory);
            let target_wants_food = target_food.map(|points| points < 12).unwrap_or(false);
            let wheat = item_named("minecraft:wheat");
            let wheat_half = v.inventory.count_item(wheat) > (wheat.max_stack_size() as i32) / 2;
            let trades = willing_to_trade(mine.clone(), target_prof.clone());
            (is_farmer, excess_food, target_wants_food, wheat_half, trades)
        })
    else {
        return;
    };
    if excess_food && (is_farmer || target_wants_food) {
        // `throwHalfStack(body, itemStack -> itemStack.has(
        // DataComponents.VILLAGER_FOOD), target)` (`TradeWithVillager`,
        // 26.3): the component test replaced `FOOD_POINTS.keySet()`.
        throw_half_stack(server, eid, target, &|stack| villager_food_points(stack).is_some());
    }
    if is_farmer && wheat_half {
        // `throwHalfStack(body, itemStack -> itemStack.is(Items.WHEAT), target)`
        // (`TradeWithVillager`, 26.3).
        let wheat = item_named("minecraft:wheat");
        throw_half_stack(server, eid, target, &|stack| stack.item == wheat);
    }
    if !trades.is_empty() {
        // `!this.trades.isEmpty() && body.getInventory().hasAnyOf(this.trades)`
        // . `trades` was fixed in `start`; the profession pair
        // cannot change mid-behaviour, so it is re-derived here.
        let has_any = with_villager_mut(server, eid, |v| {
            trades.iter().any(|item| v.inventory.count_item(*item) > 0)
        })
        .unwrap_or(false);
        if has_any {
            // `throwHalfStack(body, itemStack -> this.trades.contains(
            // itemStack.getItem()), target)` (`TradeWithVillager`).
            let trades = trades.clone();
            throw_half_stack(server, eid, target, &|stack| trades.contains(&stack.item));
        }
    }
}

/// `Villager.countFoodPointsInInventory()` (`Villager`).
fn partner_food_stock(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let MobVariant::Villager { inventory, .. } = &mob.variant else { return None };
    Some(count_food_points(inventory))
}

/// The partner's `VillagerData.profession` (`TradeWithVillager`).
fn partner_profession(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        MobVariant::Villager { profession, .. } => Some(profession.clone()),
        _ => None,
    }
}

/// `tradeWithVillager.figureOutWhatIAmWillingToTrade`: the partner's
/// `requestedItems` minus the villager's own. Only the farmer registers a
/// non-empty set (`VillagerProfession`), so the traders' items are
/// exactly wheat/wheat_seeds/beetroot_seeds/bone_meal for a non-farmer facing a
/// farmer.
fn willing_to_trade(mine: String, theirs: Option<String>) -> Vec<mc_data::item::Item> {
    let their = requested_items(theirs.as_deref().unwrap_or(""))
        .iter()
        .map(|name| item_named(name))
        .collect::<Vec<_>>();
    their
        .into_iter()
        .filter(|item| !requested_items(&mine).iter().any(|name| item_named(name) == *item))
        .collect()
}

/// `VillagerProfession.requestedItems` (`VillagerProfession`): only
/// the farmer registers one (`WHEAT`, `WHEAT_SEEDS`, `BEETROOT_SEEDS`,
/// `BONE_MEAL`); every other profession passes `ImmutableSet.of()`.
fn requested_items(profession: &str) -> &'static [&'static str] {
    match profession {
        "minecraft:farmer" => &[
            "minecraft:wheat",
            "minecraft:wheat_seeds",
            "minecraft:beetroot_seeds",
            "minecraft:bone_meal",
        ],
        _ => &[],
    }
}

/// `TradeWithVillager.throwHalfStack`'s count rule (`TradeWithVillager`,
/// 26.3): a stack above half its max size gives up `count / 2`; otherwise a
/// stack above 24 gives up `count - 24`; any other stack keeps everything
/// (`None`, the walk moves to the next slot).
fn half_stack_take(have: i32, max: i32) -> Option<i32> {
    if have > max / 2 {
        Some(have / 2)
    } else if have > 24 {
        Some(have - 24)
    } else {
        None
    }
}

/// `TradeWithVillager.throwHalfStack` (`TradeWithVillager`,
/// 26.3): 26.3 replaced the `Set<Item>` filter with an `ItemStack` predicate
/// so a caller can match on components (`villager_food`, a tag test) rather
/// than item identity. The first matching stack that [`half_stack_take`]
/// accepts gives up that many items in one `BehaviorUtils.throwItem`.
fn throw_half_stack(
    server: &mut beichen_state::ServerState,
    eid: i32,
    target: i32,
    keep: &dyn Fn(&ItemStack) -> bool,
) {
    let offered = with_villager_mut(server, eid, |v| {
        let mut to_throw = None;
        for slot in 0..v.inventory.container_size() as usize {
            let stack = v.inventory.get_item(slot);
            if stack.is_empty() || !keep(stack) {
                continue;
            }
            let item = stack.item;
            let Some(count) = half_stack_take(stack.count as i32, item.max_stack_size() as i32) else {
                continue;
            };
            to_throw = Some((slot, ItemStack {
                item,
                count,
                patch: Default::default(),
            }));
            break;
        }
        to_throw
    })
    .flatten();
    let Some((slot, stack)) = offered else { return };
    if !beichen_gameplay_world::entity_events::allowed(server,
        beichen_gameplay_world::entity_events::EntityAction::Drop { entity: eid, stack: &stack })
    {
        return;
    }
    with_villager_mut(server, eid, |v| { v.inventory.remove_item(slot, stack.count); });
    // `BehaviorUtils.throwItem(villager, toThrow, target.position())` (`TradeWithVillager`):
    // the hand at `getEyeY() - 0.3` above the villager's FEET, the velocity `normalize(target.position()
    // - feet) * 0.3`, and `setDefaultPickUpDelay()` (10).
    let (Some(from), Some(target_pos)) = (
        server.entity_of(eid).map(|e| e.feet_pos()),
        server.entity_of(target).map(|e| e.feet_pos()),
    ) else {
        return;
    };
    let eye = server
        .entity_of(eid)
        .map(|e| match &e.data {
            EntData::Mob(m) => m.eye_height() as f64,
            _ => 1.62,
        })
        .unwrap_or(1.62);
    let hand = Vec3::new(from.x, from.y + eye - 0.3, from.z);
    let dir = Vec3::new(
        target_pos.x - from.x,
        target_pos.y - from.y,
        target_pos.z - from.z,
    );
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    let vel = if len < 1.0e-5 {
        Vec3::new(0.0, 0.0, 0.0)
    } else {
        Vec3::new(
            dir.x / len * 0.3,
            dir.y / len * 0.3,
            dir.z / len * 0.3,
        )
    };
    let level = server.entity_level(eid);
    let _ = crate::entities::spawn_item_entity_overwritten(server, level, hand, vel, stack, 10);
}

/// A partner's `(pos, canBreed)` when it is a live villager mob.
fn partner_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<(Vec3, bool)> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    if mob.type_name() != "minecraft:villager" || mob.living.dead {
        return None;
    }
    let beichen_player::entity::living::MobVariant::Villager {
        food_level,
        inventory,
        sleeping,
        ..
    } = &mob.variant
    else {
        return None;
    };
    Some((e.pos, can_breed(mob.age, breed_food(*food_level, inventory), *sleeping)))
}

/// The villager's `VillagerData.type()`, read for the mother and father side
/// of `Villager.getBreedOffspring` (`Villager`).
fn villager_kind(server: &beichen_state::ServerState, eid: i32) -> Option<String> {
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        MobVariant::Villager { kind, .. } => Some(kind.clone()),
        _ => None,
    }
}

/// `VillagerType.byBiome` (`VillagerType`): the villager
/// type a biome selects. A biome outside the map gives `DEFAULT_TYPE`, plains
/// (`VillagerData`).
pub fn villager_type_for_biome(biome: &str) -> &'static str {
    match biome {
        "minecraft:badlands"
        | "minecraft:desert"
        | "minecraft:eroded_badlands"
        | "minecraft:wooded_badlands" => "minecraft:desert",
        "minecraft:bamboo_jungle" | "minecraft:jungle" | "minecraft:sparse_jungle" => "minecraft:jungle",
        "minecraft:savanna_plateau" | "minecraft:savanna" | "minecraft:windswept_savanna" => "minecraft:savanna",
        "minecraft:deep_frozen_ocean"
        | "minecraft:frozen_ocean"
        | "minecraft:frozen_river"
        | "minecraft:ice_spikes"
        | "minecraft:snowy_beach"
        | "minecraft:snowy_taiga"
        | "minecraft:snowy_plains"
        | "minecraft:grove"
        | "minecraft:snowy_slopes"
        | "minecraft:frozen_peaks"
        | "minecraft:jagged_peaks" => "minecraft:snow",
        "minecraft:swamp" | "minecraft:mangrove_swamp" => "minecraft:swamp",
        "minecraft:old_growth_spruce_taiga"
        | "minecraft:old_growth_pine_taiga"
        | "minecraft:windswept_gravelly_hills"
        | "minecraft:windswept_hills"
        | "minecraft:taiga"
        | "minecraft:windswept_forest" => "minecraft:taiga",
        _ => "minecraft:plains",
    }
}

/// `Villager.getBreedOffspring`'s type pick (`Villager`): a roll
/// below 0.5 takes the biome's type, below 0.75 the mother's, else the father's.
pub fn breed_villager_type<'a>(roll: f64, biome_type: &'a str, mother: &'a str, father: &'a str) -> &'a str {
    if roll < 0.5 {
        biome_type
    } else if roll < 0.75 {
        mother
    } else {
        father
    }
}

/// `VillagerMakeLove.tryToGiveBirth` (`VillagerMakeLove`) +
/// `breed` + `giveBedToChild`.
fn give_birth(
    server: &mut beichen_state::ServerState,
    eid: i32,
    target: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    // `eatAndDigestFood` (`Villager`) for both parents: eat food from
    // the inventory until full, then digest 12.
    let _ = game_time;
    with_villager_mut(server, eid, |v| eat_and_digest_food(v.food_level, v.inventory));
    with_villager_mut(server, target, |v| eat_and_digest_food(v.food_level, v.inventory));
    // `takeVacantBed`: `poiManager.take(HOME, (poiType, poiPos) -> canReach(body, poiPos,
    // poiType), body.blockPosition(), 48)`; `canReach` builds a navigation path to the bed
    // with the POI type's `validRange()` and requires `path.canReach()`, so an unreachable bed is
    // skipped and the next free one is tried.
    let mut bed = None;
    let center = BlockPos::new(
        snap.center.x.floor() as i32,
        snap.center.y.floor() as i32,
        snap.center.z.floor() as i32,
    );
    let candidates = server.level_mut(level).poi.get_in_range(
        |t| t.name == "minecraft:home",
        center,
        BREED_BED_RANGE,
        beichen_world::poi::Occupancy::HasSpace,
    );
    for (candidate, ty) in candidates {
        if !villager_can_reach(server, eid, candidate, ty.valid_range, true) {
            continue;
        }
        let taken = server.level_mut(level).poi.take(
            |t| t.name == "minecraft:home",
            |_, p| p == candidate,
            center,
            BREED_BED_RANGE,
        );
        if taken.is_some() {
            bed = Some(candidate);
            break;
        }
    }
    let Some(bed) = bed else {
        // `level.broadcastEntityEvent(…, 13)` — the angry-villager refuse.
        crate::entities::broadcast_entity_event(server, target, mc_data::entity_event::VILLAGER_ANGRY);
        crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::VILLAGER_ANGRY);
        return;
    };
    // `Villager.getBreedOffspring` (`Villager`): one roll of the
    // body's own `Entity.random` picks the child's type from the biome
    // at the body's feet, the body's type or the partner's type.
    let roll = server.entity_random(eid).map(|r| r.next_f64()).unwrap_or(0.0);
    let feet = BlockPos::new(
        snap.feet.x.floor() as i32,
        snap.feet.y.floor() as i32,
        snap.feet.z.floor() as i32,
    );
    let biome_type = villager_type_for_biome(crate::spawning::biome_name_at(server, level, feet));
    let mother = villager_kind(server, eid).unwrap_or_default();
    let father = villager_kind(server, target).unwrap_or_default();
    let child_type = breed_villager_type(roll, biome_type, &mother, &father).to_string();
    // `breed` (`VillagerMakeLove`): the child at the source's feet
    // (`child.snapTo(source.getX(), source.getY(), source.getZ(), 0, 0)`), both
    // parents to age 6000 (the love cooldown) and the heart event. `getBreedOffspring`
    // (`Villager`) is `new Villager(EntityTypes.VILLAGER, level)` and `breed`
    // adds it with `addFreshEntityWithPassengers` — `finalizeSpawn` never runs,
    // so the child gets none of `Mob.finalizeSpawn`'s rolls (`Mob`).
    let pos = snap.feet;
    let child = crate::mobs::interact::spawn_offspring(server, level, "minecraft:villager", pos, "breeding");
    let Some(child) = child else {
        server.level_mut(level).poi.release(bed);
        return;
    };
    // `Villager.getBreedOffspring` (`Villager`): the child is
    // finalized with the rolled type; the profession stays NONE. Vanilla sets the
    // data before `addFreshEntity`, so the spawn packet already carries it; the port added the
    // child first, so `DATA_VILLAGER_DATA` (19) is pushed here (`Villager.setVillagerData`,
    // `Villager`).
    with_villager_mut(server, child, |v| {
        *v.kind = child_type;
        *v.finalized = true;
    });
    push_villager_data(server, child);
    // `Villager` also sets `DATA_VILLAGER_DATA_FINALIZED`, for
    // the same reason as the data slot above: the port's child exists already.
    push_villager_data_finalized(server, child);
    // `breed` (`VillagerMakeLove`): `child.setAge(-24000)` after the child exists.
    // Vanilla sets it before `addFreshEntity`, so the spawn packet already carries the baby
    // flag; the port adds the child first, so the `DATA_BABY_ID` write
    // `AgeableMob.setAge(…, true)` makes (`AgeableMob`) is queued here.
    if let Some(e) = server.entity_of_mut(child) {
        let crossed = match &mut e.data {
            EntData::Mob(mob) => crate::mobs::set_age(mob, -24000),
            _ => None,
        };
        if crossed.is_some() {
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                16,
                mc_protocol::metadata::EntityDataValue::Boolean(true),
            ));
        }
    }
    let home_dimension = level_dimension_name(server, server.entity_level(child));
    with_villager_mut(server, child, |v| {
        *v.home = Some((bed.x, bed.y, bed.z));
        *v.home_dimension = home_dimension;
    });
    with_brain_mut(server, child, |b| {
        b.set(MemoryModuleType::Home, MemoryValue::BlockPos(bed))
    });
    for parent in [eid, target] {
        if let Some(e) = server.entity_of_mut(parent) {
            let EntData::Mob(mob) = &mut e.data else { continue };
            mob.age = 6000;
        }
        with_brain_mut(server, parent, |b| b.erase(MemoryModuleType::BreedTarget));
        with_villager_mut(server, parent, |v| *v.breed_birth_at = 0);
    }
    // `breed` (`VillagerMakeLove`): `level.broadcastEntityEvent(child, (byte)12)` — the
    // heart event goes to the child only; the parents got theirs from `start` and the
    // 1/35 `tick` roll.
    crate::entities::broadcast_entity_event(server, child, mc_data::entity_event::LOVE_HEARTS);
}

/// `Villager.maybeDecayGossip` (`Villager`) + the `gossip`
/// transfer.
///
/// Deviation: vanilla's transfer caller is `TradeWithVillager` (two villagers
/// trading in the meet activity). The port runs the same 1200-tick-guarded
/// transfer whenever two idle villagers stand within 8 blocks, which keeps
/// the observable reputation spread without the trade GUI.
fn gossip_step(
    server: &mut beichen_state::ServerState,
    eid: i32,
    level: beichen_state::level::LevelId,
    game_time: i64,
    snap: &BrainSnapshot,
) {
    if snap.last_gossip_decay == 0 {
        with_villager_mut(server, eid, |v| *v.last_gossip_decay = game_time);
    } else if game_time >= snap.last_gossip_decay + GOSSIP_DECAY_INTERVAL {
        with_villager_mut(server, eid, |v| {
            v.gossips.decay();
            *v.last_gossip_decay = game_time;
        });
    }
    // `TradeWithVillager` runs in the MEET and IDLE packages
    // (`VillagerGoalPackages`); the transfer is that
    // behaviour's `Villager.gossip` call.
    if !matches!(active_activity(server, eid), Some(Activity::Idle | Activity::Meet)) {
        return;
    }
    // `Villager.gossip`'s gate (`Villager`): both villagers must
    // be past the transfer cooldown, or the clock moved back.
    let ready = |last: i64| game_time < last || game_time >= last + GOSSIP_TRANSFER_COOLDOWN;
    if !ready(snap.last_gossip_time) {
        return;
    }
    let list = partner_candidates(server, level, eid, snap.center, game_time);
    let mut partner: Option<i32> = None;
    // Same cached sensor list and live filters as the pairing search.
    for &cand in &list.ids {
        if cand == eid {
            continue;
        }
        let Some(e) = server.entity_of(cand) else { continue };
        if e.removed {
            continue;
        }
        let EntData::Mob(mob) = &e.data else { continue };
        if mob.type_name() != "minecraft:villager" {
            continue;
        }
        let dx = e.pos.x - snap.center.x;
        let dy = e.pos.y - snap.center.y;
        let dz = e.pos.z - snap.center.z;
        if dx * dx + dy * dy + dz * dz > 64.0 {
            continue;
        }
        partner = Some(e.eid);
        break;
    }
    store_partner_list(server, eid, list);
    let Some(partner) = partner else { return };
    let partner_ready = server.entity_of(partner).is_some_and(|e| {
        matches!(&e.data, EntData::Mob(m) if matches!(
            &m.variant,
            beichen_player::entity::living::MobVariant::Villager { last_gossip_time, .. }
                if ready(*last_gossip_time)
        ))
    });
    if !partner_ready {
        return;
    }
    // `transferFrom(source, random, 10)`, `spawnGolemIfNeeded(…, 5)` and the
    // trading-player reprice (`Villager.gossip`, `Villager`, 26.3).
    let source = match server.entity_of(partner).map(|e| match &e.data {
        EntData::Mob(m) => match &m.variant {
            beichen_player::entity::living::MobVariant::Villager { gossips, .. } => {
                Some(gossips.copy())
            }
            _ => None,
        },
        _ => None,
    }) {
        Some(Some(g)) => g,
        _ => return,
    };
    // `Villager.gossip`'s `this.gossips.transferFrom(target.gossips,`
    // `this.random, 10)` (`Villager`, 26.3) — the villager's own
    // `Entity.random` stream (split borrow: `e.random` beside `e.data`).
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let beichen_player::entity::living::MobVariant::Villager { gossips, last_gossip_time, .. } =
        &mut mob.variant
    else {
        return;
    };
    let mut rng = crate::mobs::MobRng(&mut e.random);
    let new_gossip = gossips.transfer_from(&source, &mut rng, 10);
    *last_gossip_time = game_time;
    with_villager_mut(server, partner, |v| *v.last_gossip_time = game_time);
    // `this.spawnGolemIfNeeded(level, timestamp, 5)` (`Villager`, 26.3).
    spawn_golem_if_needed(server, level, game_time, 5, snap);
    // `if (tradingPlayer != null && newGossip > 0) updateSpecialPrices(…)`
    // (`Villager`, 26.3).
    if new_gossip > 0 {
        crate::merchant::reprice_for_trading_player(server, eid);
    }
}

/// `Villager.setLastHurtByMob` (`Villager`, 26.3) →
/// `ServerLevel.onReputationEvent(VILLAGER_HURT, hurtBy, this)` (`Villager`,
/// `ServerLevel`, 26.3): the hurt villager
/// records `MINOR_NEGATIVE` 25 against the attacker, then the angry-villager
/// entity event (13) is broadcast for a player attacker. Non-player
/// attackers are ignored: the gossip key is the attacker's UUID, which the
/// port only resolves for players.
pub fn on_hurt(server: &mut beichen_state::ServerState, eid: i32, attacker: i32) {
    let Some(uuid) = server.players().players.get(&attacker).map(|p| p.identity.uuid) else {
        return;
    };
    with_villager_mut(server, eid, |v| {
        v.gossips.add(uuid, GossipType::MinorNegative, 25);
    });
    crate::merchant::reprice_for_reputation_source(server, eid, uuid);
    if server.entity_of(eid).map(|e| !e.removed).unwrap_or(false) {
        crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::VILLAGER_ANGRY);
    }
}

/// `BellBlock.useWithoutItem` + `BellBlockEntity.updateEntities`
/// (`BellBlockEntity`, `BellBlock` ring path): the bell
/// sound (`SoundEvents.BELL_BLOCK`, `SoundSource.BLOCKS`) plus
/// `HEARD_BELL_TIME = gameTime` for every living entity within 32 blocks of
/// the bell's centre. The brain's `ReactToBell` behavior consumes the
/// memory (`villager_brain.rs`). The raider glow is not part of the ring:
/// it is armed here as a scheduled bell tick and lands
/// `beichen_world::blocks::bell::RESONATION_DELAY_TICKS` later (see
/// [`bell_scheduled_tick`]); the pending-tick guard keeps repeated rings
/// from stacking resonations.
pub fn ring_bell(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let bell_state = server.level(level).world.block_state(pos);
    if bell_state.block().name() == "minecraft:bell" {
        let dir = match bell_state.property("facing") {
            Some("south") => beichen_world::blocks::dir::SOUTH,
            Some("west") => beichen_world::blocks::dir::WEST,
            Some("east") => beichen_world::blocks::dir::EAST,
            _ => beichen_world::blocks::dir::NORTH,
        };
        server
            .level_mut(level)
            .world
            .queue_block_event(pos, 1, dir, bell_state.block());
    }
    crate::entities::broadcast_sound(server, level, "minecraft:block.bell.use", center, SoundSource::Blocks, 2.0, 1.0);
    note_heard_bell(server, level, pos);
    // `BellBlockEntity.onHit` arms the resonation; it ends
    // `RESONATION_DELAY_TICKS` later on the scheduled bell tick.
    if bell_state.block().name() == "minecraft:bell" {
        let block = bell_state.block();
        // A manual ring wrote the heard memory just above, so its only
        // delayed half is the resonation end: arm the single +45 tick
        // stamped `STAGE_RESONATING`, so the host firing glows instead
        // of cascading a heard-bell write. When a tick is already
        // pending (a redstone ring's +1, or a resonation in flight) its
        // stage and deadline stand.
        let mut armed = false;
        {
            let mut ctx = server.level_ctx(level);
            if !beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, block) {
                beichen_world::access::LevelAccess::schedule_block_tick(
                    &mut ctx,
                    pos,
                    block,
                    beichen_world::blocks::bell::RESONATION_DELAY_TICKS,
                    0,
                );
                armed = true;
            }
        }
        if armed {
            beichen_world::blocks::bell::set_bell_stage_in(
                &mut server.level_mut(level).world,
                pos,
                block,
                beichen_world::blocks::bell::STAGE_RESONATING,
            );
        }
    }
}

/// `HEARD_BELL_TIME = gameTime` for every villager within 32 blocks of the
/// bell's centre (`BellBlockEntity`'s entity update on its first tick
/// after the hit; [`ring_bell`] writes it at the ring itself).
fn note_heard_bell(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let game_time = server.level(level).world_ticks.game_time();
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    // `AABB(blockPos).inflate(48)` broad phase, `closerToCenterThan(…, 32.0)`
    // for the memory write (`BellBlockEntity`).
    let listeners: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| {
            let EntData::Mob(mob) = &e.data else { return false };
            if mob.type_name() != "minecraft:villager" {
                return false;
            }
            let dx = e.pos.x - center.x;
            let dy = e.pos.y - center.y;
            let dz = e.pos.z - center.z;
            dx * dx + dy * dy + dz * dz < 32.0 * 32.0
        })
        .map(|e| e.eid)
        .collect();
    for id in listeners {
        with_brain_mut(server, id, |brain| {
            brain.set(MemoryModuleType::HeardBellTime, MemoryValue::Long(game_time));
        });
    }
}

/// The host half of a due scheduled bell tick (`BellBlockEntity`'s tick in
/// vanilla — the port has no ticking bell block entity). The stage stamped
/// on the bell's block entity says which half is due — scheduled ticks
/// deduplicate on `(pos, block)`, so the two halves cannot both be
/// pending: a redstone ring arms only the one-tick-out heard-bell write
/// (`STAGE_HEARD_PENDING`), whose firing writes the memory and cascades
/// the resonation end the remaining ticks, keeping its single deadline;
/// a manual ring arms the resonation end directly (`STAGE_RESONATING`).
/// Anything else (a tick saved before stages existed) is a resonation
/// end. A bell broken or replaced meanwhile has no block entity left to
/// resonate. The resonation end does not glow inline: this firing runs
/// in the scheduled-tick phase, before `ENTITIES`, so it stamps
/// `STAGE_GLOW_PENDING` and queues a `BellGlow` post-entity hook; the
/// end-of-entities drain ([`drain_pending_bell_glows`]) applies the
/// true 60-tick glow after every entity ticked, as vanilla's
/// block-entity tick does.
pub fn bell_scheduled_tick(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:bell" {
        return;
    }
    let block = state.block();
    if beichen_world::blocks::bell::bell_stage_in(&server.level(level).world, pos)
        == beichen_world::blocks::bell::STAGE_HEARD_PENDING
    {
        beichen_world::blocks::bell::set_bell_stage_in(
            &mut server.level_mut(level).world,
            pos,
            block,
            beichen_world::blocks::bell::STAGE_RESONATING,
        );
        note_heard_bell(server, level, pos);
        let mut ctx = server.level_ctx(level);
        if !beichen_world::access::ShapeContext::has_scheduled_block_tick(&ctx, pos, block) {
            beichen_world::access::LevelAccess::schedule_block_tick(
                &mut ctx,
                pos,
                block,
                beichen_world::blocks::bell::RESONATION_DELAY_TICKS
                    - beichen_world::blocks::bell::HEARD_BELL_DELAY_TICKS,
                0,
            );
        }
    } else {
        // Resonation end: queue the glow post-entity instead of applying
        // it here — `ENTITIES` runs after this scheduled phase, so an
        // inline application would be decremented on the very tick it
        // lands (59 observable boundaries for a 60-tick effect, and a
        // duration of 59 at the first boundary read). Stamping
        // `STAGE_GLOW_PENDING` lets the drain tell a live bell from one
        // broken or re-rung meanwhile.
        beichen_world::blocks::bell::set_bell_stage_in(
            &mut server.level_mut(level).world,
            pos,
            block,
            beichen_world::blocks::bell::STAGE_GLOW_PENDING,
        );
        server.effects_mut().push_post_hook(
            beichen_state::effects::PostEntityHook::BellGlow { level, pos },
        );
    }
}

/// Drain the resonation-end glows queued by [`bell_scheduled_tick`]s of
/// this tick. Runs at the end of `entities::tick`, after every entity
/// (fused, deferred and serial-residual alike) has ticked, so each
/// raider receives the full 60-tick `GLOW_DURATION` starting next tick
/// — the boundaries vanilla shows (applied tick reads 60, gone after
/// the 60th following entity tick). A bell broken or re-rung since its
/// resonation fired no longer carries `STAGE_GLOW_PENDING` and its
/// queued hook is dropped. Ordinary ticks only pay the empty check.
pub fn drain_pending_bell_glows(server: &mut beichen_state::ServerState) {
    if server.effects().post_hooks.is_empty() {
        return;
    }
    let mut pending: Vec<(LevelId, BlockPos)> = Vec::new();
    server.effects_mut().post_hooks.retain(|hook| {
        match *hook {
            beichen_state::effects::PostEntityHook::BellGlow { level, pos } => {
                pending.push((level, pos));
                false
            }
            _ => true,
        }
    });
    for (level, pos) in pending {
        let state = server.level(level).world.block_state(pos);
        if state.block().name() != "minecraft:bell" {
            continue;
        }
        let block = state.block();
        if beichen_world::blocks::bell::bell_stage_in(&server.level(level).world, pos)
            != beichen_world::blocks::bell::STAGE_GLOW_PENDING
        {
            continue;
        }
        beichen_world::blocks::bell::set_bell_stage_in(
            &mut server.level_mut(level).world,
            pos,
            block,
            beichen_world::blocks::bell::STAGE_IDLE,
        );
        glow_raiders_near_bell(server, level, pos);
    }
}

/// `BellBlockEntity`'s server resonation end: `makeRaidersGlow`
/// (`BellBlockEntity`) glows every raider inside 48 blocks for
/// 60 ticks (`GLOW_DURATION`). Queued by [`bell_scheduled_tick`] when the
/// resonation tick fires — 5 ticks of shaking, then 40 ticks of
/// resonating after the ring, so the glow never lands at the ring itself.
/// Applied by [`drain_pending_bell_glows`] after the entity tick, so
/// the instance keeps its real 60-tick duration into the next tick
/// (no same-tick decrement, no inflated duration).
pub fn glow_raiders_near_bell(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    // `areRaidersNearby`: raiders within 32 blocks gate the
    // resonation at all.
    let raiders_nearby = server.level(level).entities.iter().any(|e| {
        matches!(&e.data, EntData::Mob(mob) if mc_ai::goals::is_raider_type(mob.type_name()))
            && !e.removed
            && within_blocks(center, e.pos, 32.0)
    });
    if !raiders_nearby {
        return;
    }
    let Some(glowing) = mc_rules::effects::MobEffect::from_name("minecraft:glowing") else {
        return;
    };
    // `isRaiderWithinRange` — 48 blocks about the bell, which is
    // also the `HIGHLIGHT_RAIDERS_RADIUS`.
    let ids: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && matches!(&e.data, EntData::Mob(mob) if mc_ai::goals::is_raider_type(mob.type_name()))
                && within_blocks(center, e.pos, 48.0)
        })
        .map(|e| e.eid)
        .collect();
    for id in ids {
        // `new MobEffectInstance(MobEffects.GLOWING, 60)`.
        let inst = mc_rules::effects::MobEffectInstance::with_details(&glowing, 60, 0, false, true, true);
        crate::mobs::apply_effect_mob(server, id, inst);
    }
}

/// `BlockPos.closerToCenterThan(entity.position(), distance)`: the entity's
/// centre (`pos`, the feet-centre the store keeps) within `distance` of the
/// block centre.
fn within_blocks(center: Vec3, entity_pos: Vec3, distance: f64) -> bool {
    let dx = entity_pos.x - center.x;
    let dy = entity_pos.y - center.y;
    let dz = entity_pos.z - center.z;
    dx * dx + dy * dy + dz * dz < distance * distance
}

/// The HOME-POI cache key for this mob's section — `LocateHidingPlace`'s
/// `poiManager.getInRange(HOME, radius)` anchored at the villager's block
/// position. Fills the same per-section cache the raider village walk uses
/// (`gameplay::raids::ensure_home_pois`); `None` for non-villagers.
pub fn ensure_home_section(server: &mut beichen_state::ServerState, eid: i32) -> Option<(i32, i32, i32)> {
    let (level, pos) = {
        let e = server.entity_of(eid)?;
        let EntData::Mob(mob) = &e.data else { return None };
        if !matches!(mob.variant, MobVariant::Villager { .. }) {
            return None;
        }
        (e.level, e.pos)
    };
    let section = (
        pos.x.floor() as i32 >> 4,
        pos.y.floor() as i32 >> 4,
        pos.z.floor() as i32 >> 4,
    );
    Some(crate::raids::ensure_home_pois(server, level, section))
}

/// `CelebrateVillagersSurvivedRaid.tick`'s firework arm →
/// `Projectile.spawnProjectile(new FireworkRocketEntity(level, body,
/// body.getX(), body.getEyeY(), body.getZ(), firework), level, firework)`
/// (`Projectile`). The stack is the `getFirework(color,
/// flightDuration)` rocket: one BURST explosion in the dye's firework color.
pub fn spawn_celebrate_firework(server: &mut beichen_state::ServerState, eid: i32, color: u8, flight: u8) {
    // `DyeColor.getFireworkColor()` in `values()` order
    // (`DyeColor`): WHITE, ORANGE, MAGENTA, LIGHT_BLUE, YELLOW,
    // LIME, PINK, GRAY, LIGHT_GRAY, CYAN, PURPLE, BLUE, BROWN, GREEN, RED,
    // BLACK.
    const FIREWORK_COLORS: [i32; 16] = [
        15790320, 15435844, 12801229, 6719955, 14602026, 4312372, 14188952, 4408131, 11250603,
        2651799, 8073150, 2437522, 5320730, 3887386, 11743532, 1973019,
    ];
    let Some(e) = server.entity_of(eid) else { return };
    let level = e.level;
    let (x, z) = (e.pos.x, e.pos.z);
    // `body.getEyeY()` → `Entity.setPos(x, eyeY, z)`; the store's `pos` is
    // the body centre, so add half the rocket's height.
    let eye_y = match &e.data {
        EntData::Mob(mob) => {
            e.feet_pos().y + f64::from(mc_data::entity::EntityType(mob.type_id()).record().eye_height)
        }
        _ => e.feet_pos().y + 1.62,
    };
    let half_y = mc_physics::Kinematics::default_half_extents("minecraft:firework_rocket").y;
    let mut stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:firework_rocket")
            .unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch: Default::default(),
    };
    stack.patch.set(mc_data::components::FIREWORKS,
        mc_protocol::item::DataComponent::Fireworks(mc_protocol::item::Fireworks {
            flight_duration: i32::from(flight),
            explosions: vec![mc_protocol::item::FireworkExplosion {
                // `FireworkExplosion.Shape.BURST` (`FireworkExplosion`).
                shape: 4,
                colors: vec![FIREWORK_COLORS[usize::from(color) & 15]],
                fade_colors: Vec::new(),
                has_trail: false,
                has_twinkle: false,
            }],
        }),
    );
    crate::entities::spawn_firework(
        server,
        level,
        Vec3::new(x, eye_y + half_y, z),
        Some(eid),
        None,
        &stack,
    );
}

/// `Villager.die` (`Villager`): logs the vanilla villager death line
/// (`"Villager ... died, message: '...'"`), notifies nearby villager witnesses
/// (`tellWitnessesThatIWasMurdered`, `MAJOR_NEGATIVE` 25 within 16 blocks), and
/// releases all claimed POIs (`releaseAllPois`).
pub fn on_death(server: &mut beichen_state::ServerState, eid: i32, killer: Option<i32>) {
    let level = server.entity_level(eid);
    let (center, feet_y, display_name, death_msg, level_name) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        if mob.type_name() != "minecraft:villager" {
            return;
        }
        let (_, h) = mob.dims();
        let feet_y = e.pos.y - h as f64 / 2.0;
        let victim = beichen_combat::combat_tracker_support::entity_name_of(server, eid);
        let kill_credit = killer
            .and_then(|k| beichen_combat::combat_tracker_support::entity_name_of(server, k));
        let default_tracker = mc_rules::combat_tracker::CombatTracker::default();
        let tracker = mob.combat.as_ref().unwrap_or(&default_tracker);
        let (display_name, death_msg) = match victim {
            Some(victim) => (
                victim.name.to_plain(),
                tracker.death_message(&victim, kill_credit.as_ref()).to_plain(),
            ),
            None => ("Villager".to_string(), "Villager died".to_string()),
        };
        let level_name = server
            .level(level)
            .world
            .dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("world")
            .to_string();
        (e.pos, feet_y, display_name, death_msg, level_name)
    };
    tracing::info!(
        "Villager Villager['{display_name}'/{eid}, l='ServerLevel[{level_name}]', x={:.2}, y={:.2}, z={:.2}] died, message: '{death_msg}'",
        center.x,
        feet_y,
        center.z,
    );
    if let Some(uuid) = killer.and_then(|k| server.players().players.get(&k).map(|p| p.identity.uuid)) {
        let witnesses: Vec<i32> = server
            .level(level)
            .entities
            .iter()
            .filter_map(|e| {
                if e.eid == eid {
                    return None;
                }
                let EntData::Mob(mob) = &e.data else { return None };
                if mob.type_name() != "minecraft:villager" {
                    return None;
                }
                let dx = e.pos.x - center.x;
                let dy = e.pos.y - center.y;
                let dz = e.pos.z - center.z;
                if dx * dx + dy * dy + dz * dz > 16.0 * 16.0 {
                    return None;
                }
                Some(e.eid)
            })
            .collect();
        for witness in witnesses {
            with_villager_mut(server, witness, |v| {
                v.gossips
                    .add(uuid, GossipType::MajorNegative, 25);
            });
            crate::merchant::reprice_for_reputation_source(server, witness, uuid);
        }
    }
    release_all_pois(server, eid);
}

/// `releaseAllPois` (`Villager`) → `releasePoi` for
/// HOME, JOB_SITE, POTENTIAL_JOB_SITE and MEETING_POINT: a claimed POI is
/// released only while its block still has a POI type the memory accepts
/// (`POI_MEMORIES`, `Villager`).
pub(crate) fn release_all_pois(server: &mut beichen_state::ServerState, eid: i32) {
    // Each ticket is returned to its own memory dimension's POI
    // manager (`Villager.releasePoi` resolves the `GlobalPos` level);
    // a memory whose dimension is not loaded releases nothing.
    let (home, meeting, job_site, potential_job_site, profession) = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager {
            home,
            meeting_point,
            job_site,
            potential_job_site,
            profession,
            ..
        } = &mob.variant
        else {
            return;
        };
        (*home, *meeting_point, *job_site, *potential_job_site, profession.clone())
    };
    if let Some((x, y, z)) = home {
        if let Some(l) = poi_memory_level(server, eid, PoiMemoryDim::Home) {
            release_poi_if(&mut server.level_mut(l).poi, BlockPos::new(x, y, z), |t| t == "minecraft:home");
        }
    }
    if let Some((x, y, z)) = job_site {
        // `heldJobSite` is the POI type named after the profession
        // (`VillagerProfession`); the unemployed hold no real POI.
        if let Some(l) = poi_memory_level(server, eid, PoiMemoryDim::JobSite) {
            release_poi_if(&mut server.level_mut(l).poi, BlockPos::new(x, y, z), |t| t == profession.as_str());
        }
    }
    if let Some((x, y, z)) = potential_job_site {
        // `POI_MEMORIES`' POTENTIAL_JOB_SITE entry takes any job site
        // (`Villager`), so the ticket the villager took in
        // `AcquirePoi` goes back to the POI manager here.
        if let Some(l) = poi_memory_level(server, eid, PoiMemoryDim::PotentialJobSite) {
            release_poi_if(&mut server.level_mut(l).poi, BlockPos::new(x, y, z), |t| {
                beichen_world::poi::is_acquirable_job_site(t)
            });
        }
    }
    if let Some((x, y, z)) = meeting {
        if let Some(l) = poi_memory_level(server, eid, PoiMemoryDim::MeetingPoint) {
            release_poi_if(&mut server.level_mut(l).poi, BlockPos::new(x, y, z), |t| t == "minecraft:meeting");
        }
    }
}

/// `Villager.releasePoi(memoryType)` (`Villager`) for the walk
/// behavior that gave up on its target (`SetWalkTargetFromBlockMemory`,
/// `AiAction::ReleasePoi`): the claim at `pos` is released while its block
/// still has the POI type `POI_MEMORIES` accepts for `memory`. The persisted
/// mirror of that memory is cleared too: the behavior has erased the brain
/// memory, and `villager_tick` would otherwise restore it from the mirror.
pub fn release_brain_poi(server: &mut beichen_state::ServerState, eid: i32, memory: MemoryModuleType, pos: BlockPos) {
    let want = (pos.x, pos.y, pos.z);
    // The ticket returns to the memory dimension's POI manager; the
    // mirror is cleared regardless, and an unloaded dimension simply
    // has no loaded manager to release into.
    let dim = match memory {
        MemoryModuleType::Home => Some(PoiMemoryDim::Home),
        MemoryModuleType::JobSite => Some(PoiMemoryDim::JobSite),
        MemoryModuleType::MeetingPoint => Some(PoiMemoryDim::MeetingPoint),
        MemoryModuleType::PotentialJobSite => Some(PoiMemoryDim::PotentialJobSite),
        _ => None,
    };
    let poi_level = dim.and_then(|d| poi_memory_level(server, eid, d));
    // `Villager.releasePoi(POTENTIAL_JOB_SITE)`: the claim `AcquirePoi`
    // took is returned while the block still carries any job-site POI
    // (`POI_MEMORIES`), and the persisted mirror is cleared with it —
    // a timed-out `GoToPotentialJobSite` must free the villager to scan
    // again instead of pinning the stale claim.
    if memory == MemoryModuleType::PotentialJobSite {
        let held = with_villager_mut(server, eid, |v| {
            let held = *v.potential_job_site == Some(want);
            if held {
                *v.potential_job_site = None;
            }
            held
        })
        .unwrap_or(false);
        if held {
            if let Some(l) = poi_level {
                release_poi_if(&mut server.level_mut(l).poi, pos, |t| {
                    beichen_world::poi::is_acquirable_job_site(t)
                });
            }
        }
        return;
    }
    let accepted = {
        let Some(e) = server.entity_of_mut(eid) else { return };
        let EntData::Mob(mob) = &mut e.data else { return };
        let beichen_player::entity::living::MobVariant::Villager {
            home,
            meeting_point,
            job_site,
            profession,
            ..
        } = &mut mob.variant
        else {
            return;
        };
        let (slot, accepted) = match memory {
            MemoryModuleType::Home => (home, "minecraft:home".to_string()),
            MemoryModuleType::JobSite => (job_site, profession.clone()),
            MemoryModuleType::MeetingPoint => (meeting_point, "minecraft:meeting".to_string()),
            _ => return,
        };
        if *slot == Some(want) {
            *slot = None;
        }
        accepted
    };
    if let Some(l) = poi_level {
        release_poi_if(&mut server.level_mut(l).poi, pos, |t| t == accepted.as_str());
    }
}

/// `Villager.thunderHit` (`Villager`): off PEACEFUL the villager
/// becomes a witch in place (`convertTo(WITCH, ConversionParams.single(this,
/// false, false))`). The conversion callback finalizes the witch as a
/// conversion, makes it persistent and releases the villager's POIs
/// . Returns `false` when no conversion happens; the caller then
/// hurts the struck body as `super.thunderHit` does.
pub fn thunder_hit(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    if crate::spawning::difficulty_is_peaceful(server) || MobData::new("minecraft:witch").is_none() {
        return false;
    }
    // A trading player's merchant screen belongs to the villager body that is
    // about to be replaced: close it first, as the zombie conversion does.
    crate::merchant::stop_trading(server, eid);
    // The release reads only the villager's memories and profession, which the
    // conversion below replaces, so it runs before the swap.
    release_all_pois(server, eid);
    crate::mobs::convert_mob(server, eid, "minecraft:witch", false, false, 0);
    let Some(e) = server.entity_of(eid) else { return false };
    let EntData::Mob(mob) = &e.data else { return false };
    if mob.type_name() != "minecraft:witch" {
        return false;
    }
    let (level, pos) = (e.level, e.pos);
    let block = BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
    let difficulty = crate::spawning::difficulty_instance(server, level, block);
    crate::spawning::finalize_spawn(server, eid, &difficulty, None);
    if let Some(e) = server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            mob.persistence_required = true;
        }
    }
    true
}

/// The trade context of one villager for the brain's view
/// (`MobWorld::trading_player`, `MobWorld::display_offers`): the trading player
/// (`Merchant.getTradingPlayer`) and the offers `ShowTradesToPlayer` reads,
/// built only while a player is the interaction target.
pub fn trade_view(
    mob: &MobData,
    eid: i32,
    players: &FxHashMap<i32, Player>,
) -> (Option<i32>, Vec<DisplayOffer>) {
    // `Merchant.getTradingPlayer` exists on every `AbstractVillager`, so the
    // wandering trader reads its trading player too — `TradeWithPlayerGoal`
    // (`WanderingTrader`) and `LookAtTradingPlayerGoal` are
    // goal-mob behaviours with no brain behind them, so `display_offers`
    // stays empty for a trader (no `ShowTradesToPlayer`).
    let offers = match &mob.variant {
        MobVariant::Villager { offers, .. } => Some(offers),
        MobVariant::WanderingTrader { .. } => None,
        _ => return (None, Vec::new()),
    };
    let trading = crate::merchant::trading_player_of(players, eid);
    let Some(offers) = offers else {
        return (trading, Vec::new());
    };
    let with_player = mob
        .ai
        .brain
        .as_ref()
        .and_then(|b| b.get_entity(MemoryModuleType::InteractionTarget))
        .is_some_and(|id| players.contains_key(&id));
    let display = if with_player {
        offers
            .0
            .iter()
            .map(|o| DisplayOffer {
                cost_a: o.base_cost_a.item,
                cost_b: o.cost_b.as_ref().map(|c| c.item),
                in_stock: !o.is_out_of_stock(),
            })
            .collect()
    } else {
        Vec::new()
    };
    (trading, display)
}

/// `ShowTradesToPlayer.displayAsHeldItem` (`ShowTradesToPlayer`):
/// the main hand shows the result of the offer at `index`, with drop chance 0.
pub fn show_trade_offer(server: &mut beichen_state::ServerState, eid: i32, index: usize) {
    let result = {
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::Mob(mob) = &e.data else { return };
        let MobVariant::Villager { offers, .. } = &mob.variant else { return };
        let Some(offer) = offers.0.get(index) else { return };
        offer.result.clone()
    };
    set_main_hand(server, eid, result, 0.0);
}

/// `ShowTradesToPlayer.clearHeldItem` (`ShowTradesToPlayer`): the
/// main hand is emptied and its drop chance returns to 0.085.
pub fn clear_shown_trade(server: &mut beichen_state::ServerState, eid: i32) {
    set_main_hand(server, eid, beichen_player::entity::living::empty_stack(), 0.085);
}

/// Write the main-hand slot and its drop chance. The equipment packet goes out
/// when the slot holds something now or held something before.
fn set_main_hand(server: &mut beichen_state::ServerState, eid: i32, stack: ItemStack, drop_chance: f32) {
    let shown = !stack.is_empty();
    let Some(e) = server.entity_of_mut(eid) else { return };
    let EntData::Mob(mob) = &mut e.data else { return };
    let was_shown = !mob.living.equipment[SLOT_MAINHAND].is_empty();
    mob.living.equipment[SLOT_MAINHAND] = stack;
    mob.living.drop_chances[SLOT_MAINHAND] = drop_chance;
    if shown || was_shown {
        crate::mobs::broadcast_mob_equipment(server, eid);
    }
}

/// The partner half of `BehaviorUtils.lockGazeAndWalkToEachOther`
/// (`BehaviorUtils`): `other` looks at this mob and walks to
/// it. Both memories are the eye-level entity tracker `EntityTracker(entity,
/// true)` that `setWalkAndLookTargetMemories` builds.
pub fn lock_gaze_and_walk(server: &mut beichen_state::ServerState, eid: i32, other: i32, speed: f32, close: i32) {
    let Some(me) = crate::mobs::resolve_entity_ref(server, eid) else { return };
    with_brain_mut(server, other, |brain| {
        brain.set(MemoryModuleType::LookTarget, MemoryValue::LookTarget(LookTarget::entity(&me)));
        brain.set(
            MemoryModuleType::WalkTarget,
            MemoryValue::WalkTarget(WalkTarget {
                target: LookTarget::entity(&me),
                speed_modifier: speed,
                close_enough_dist: close,
            }),
        );
    });
}

/// `Villager.releasePoi` (`Villager`): release `pos` only while the
/// block there has a POI type the memory accepts.
fn release_poi_if(poi: &mut beichen_world::poi::PoiManager, pos: BlockPos, accepts: impl Fn(&str) -> bool) {
    if poi.get_type(pos).is_some_and(|t| accepts(t.name)) {
        poi.release(pos);
    }
}

#[cfg(test)]
mod schedule_tests {
    use super::*;

    /// The schedule the port held before the environment layer, pinned from
    /// `villager_schedule.json`: a step at each keyframe, and before the first keyframe the last
    /// one holds (the wrap segment).
    fn pinned(day_time: i64, baby: bool) -> Activity {
        let table: [(i64, Activity); 5] = if baby {
            [(10, Activity::Idle), (3000, Activity::Play), (6000, Activity::Idle), (10000, Activity::Play), (12000, Activity::Rest)]
        } else {
            [(10, Activity::Idle), (2000, Activity::Work), (9000, Activity::Meet), (11000, Activity::Idle), (12000, Activity::Rest)]
        };
        let mut value = table[4].1;
        for (ticks, activity) in table {
            if day_time >= ticks {
                value = activity;
            } else {
                break;
            }
        }
        value
    }

    /// The timeline reproduces the pinned schedule at every tick of the day, for both tracks.
    #[test]
    fn the_villager_schedule_matches_the_pinned_tracks_at_every_tick() {
        for day_time in 0..24000 {
            for baby in [false, true] {
                assert_eq!(activity_at(day_time, baby), Some(pinned(day_time, baby)), "day {day_time} baby {baby}");
            }
        }
    }

    #[test]
    fn every_schedule_name_is_a_modelled_activity() {
        validate_schedule().unwrap();
    }
}

#[cfg(test)]
mod eat_tests {
    use super::*;
    use beichen_player::entity::living::VillagerInventory;

    fn stock(name: &str, count: i32) -> ItemStack {
        ItemStack { item: item_named(name), count, patch: Default::default() }
    }

    fn inventory(stacks: &[ItemStack]) -> VillagerInventory {
        let mut inventory = VillagerInventory::default();
        for stack in stacks {
            inventory.add_item(stack);
        }
        inventory
    }

    #[test]
    fn a_hungry_villager_eats_bread_until_full_then_digests() {
        let mut food = 0i32;
        let mut inv = inventory(&[stock("minecraft:bread", 3)]);
        eat_and_digest_food(&mut food, &mut inv);
        assert_eq!(food, 0, "three bread (12 food) fill it, then digestFood(12)");
        assert_eq!(inv.count_item(item_named("minecraft:bread")), 0);
    }

    #[test]
    fn eating_stops_at_full_and_leaves_the_rest() {
        let mut food = 11i32;
        let mut inv = inventory(&[stock("minecraft:bread", 2)]);
        eat_and_digest_food(&mut food, &mut inv);
        assert_eq!(food, 3, "one bread takes 11 to 15, digestFood(12) leaves 3");
        assert_eq!(inv.count_item(item_named("minecraft:bread")), 1);
    }

    #[test]
    fn food_points_count_only_food_items() {
        let inv = inventory(&[
            stock("minecraft:bread", 2),
            stock("minecraft:potato", 3),
            stock("minecraft:wheat", 9),
        ]);
        assert_eq!(count_food_points(&inv), 2 * 4 + 3);
        assert_eq!(breed_food(5, &inv), 16);
    }
}

#[cfg(test)]
mod restock_and_golem_gate_tests {
    use super::*;

    #[test]
    fn the_first_restock_of_a_day_is_always_allowed() {
        // `Villager.allowedToRestock` (`Villager`): no restock yet today.
        assert!(allowed_to_restock(0, 1_000_000, 0));
    }

    #[test]
    fn a_second_restock_waits_out_the_2400_tick_cooldown() {
        // `numberOfRestocksToday < 2 && gameTime > lastRestock + 2400` (`Villager`).
        assert!(!allowed_to_restock(1, 1000, 3400));
        assert!(allowed_to_restock(1, 1000, 3401));
        assert!(!allowed_to_restock(2, 1000, 1_000_000));
    }

    #[test]
    fn golem_conditions_need_a_sleep_within_24000_ticks() {
        // `golemSpawnConditionsMet` (`Villager`): `LAST_SLEPT` present and younger than 24000 ticks.
        assert!(golem_spawn_conditions_met(100, 23_199));
        assert!(!golem_spawn_conditions_met(100, 24_100));
        // 0 stands for an absent `LAST_SLEPT` memory.
        assert!(!golem_spawn_conditions_met(0, 5));
    }

    #[test]
    fn a_recently_detected_golem_blocks_the_wish_to_spawn_one() {
        // `wantsToSpawnGolem` (`Villager`): the mirror expiry and the
        // brain memory (`GOLEM_DETECTED_RECENTLY`) each block on their own.
        assert!(wants_to_spawn_golem(100, 0, false, 200));
        assert!(!wants_to_spawn_golem(100, 500, false, 200));
        assert!(!wants_to_spawn_golem(100, 0, true, 200));
    }
}

#[cfg(test)]
mod competition_tests {
    use super::*;

    fn claimant(eid: i32, xp: i32) -> Claimant {
        Claimant { eid, xp }
    }

    #[test]
    fn the_highest_xp_claimant_wins_and_every_other_one_loses() {
        // `reduce(body, selectWinner)` (`PoiCompetitorScan`): the scanner (xp 1) loses to 5, which loses to 9. Both
        // losers are erased, not only the scanner.
        let (winner, losers) = competition(claimant(1, 1), &[claimant(2, 5), claimant(3, 9)]);
        assert_eq!(winner, claimant(3, 9));
        assert_eq!(losers, vec![claimant(1, 1), claimant(2, 5)]);
    }

    #[test]
    fn a_tie_goes_to_the_later_claimant() {
        // `first.getVillagerXp() > second.getVillagerXp()` picks first, else second (`PoiCompetitorScan`).
        let (winner, losers) = competition(claimant(1, 4), &[claimant(2, 4)]);
        assert_eq!(winner, claimant(2, 4));
        assert_eq!(losers, vec![claimant(1, 4)]);
    }

    #[test]
    fn the_scanner_keeps_the_site_against_lower_xp_rivals() {
        let (winner, losers) = competition(claimant(1, 9), &[claimant(2, 2), claimant(3, 5)]);
        assert_eq!(winner, claimant(1, 9));
        assert_eq!(losers, vec![claimant(2, 2), claimant(3, 5)]);
    }
}

#[cfg(test)]
mod half_stack_tests {
    use super::half_stack_take;

    /// `TradeWithVillager.throwHalfStack` (`TradeWithVillager`): a
    /// full 64 wheat gives up 32; 40 bread (max 64) gives up 20 (`40 > 32`);
    /// 33 gives up 16; 32 is not above half (`32 > 32` false), so the
    /// `count - 24` arm gives up 8; 24 keeps all; a 16-stack (max 16) gives up
    /// 8 by the half arm.
    #[test]
    fn half_stack_take_follows_the_two_arms_of_throw_half_stack() {
        assert_eq!(half_stack_take(64, 64), Some(32));
        assert_eq!(half_stack_take(40, 64), Some(20));
        assert_eq!(half_stack_take(33, 64), Some(16));
        assert_eq!(half_stack_take(32, 64), Some(8));
        assert_eq!(half_stack_take(25, 64), Some(1));
        assert_eq!(half_stack_take(24, 64), None);
        assert_eq!(half_stack_take(16, 16), Some(8));
        assert_eq!(half_stack_take(9, 16), Some(4));
        assert_eq!(half_stack_take(8, 16), None);
    }
}
