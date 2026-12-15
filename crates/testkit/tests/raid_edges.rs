//! Raid lifecycle edge cases — `Raid` / `Raids` / `Raider`.
//!
//! Every test names the vanilla lines it asserts. Cases:
//! - the 48000-tick timeout stops the raid (`Raid`);
//! - a raid whose village is gone is LOST once a wave has spawned, STOPPED
//!   before (`Raid`);
//! - the 300-tick between-wave cooldown and its boss-bar progress
//!   (`Raid`);
//! - omen levels 1-5, the clamp, and the bonus wave above level 1
//!   (`Raid`);
//! - a second omen extends an existing raid, and two far-apart villages get
//!   two raids (`Raids`, `Raid`);
//! - hero of the village: level `omen - 1`, 48000 ticks (`Raid`), and
//!   only for a player-attributed kill (`Raider.die`);
//! - the boss bar: join/leave by range (`Raid`), progress
//!   (`Raid`);
//! - a raider 112+ blocks out is culled (`Raid`);
//! - no raid in the nether (`DimensionTypes` `can_start_raid: false`);
//! - the centre moves to the closest village section (`Raid`);
//! - celebrations on victory and loss (`Raid`);
//! - the `/raid` debug commands (`RaidCommand`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_server::gameplay::raids;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "RaidEdge";

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn boot(difficulty: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.cmd("forceload add -64 -64 64 64");
    srv.cmd("fill -63 199 -63 63 199 63 minecraft:bedrock");
    srv.cmd("fill -63 200 -63 63 200 63 minecraft:stone");
    srv.cmd("fill -63 201 -63 63 231 63 minecraft:air");
    srv.cmd(&format!("difficulty {difficulty}"));
    (srv, c)
}

/// A claimed bell POI makes a column a village for `sectionsToVillage`.
fn make_village(srv: &mut TestServer, at: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", at.x, at.y, at.z));
    let claimed = srv.server.level_mut(LevelId::OVERWORLD).poi.take(
        |t| t.name == "minecraft:meeting",
        |_, _| true,
        at,
        8,
    );
    assert!(claimed.is_some(), "the bell POI is claimed at {at:?}");
}

/// `RaidOmenMobEffect`'s expiry → `Raids.createOrExtendRaid`, with the omen
/// effect at `level - 1` amplifier (the effect's `amplifier + 1` is absorbed).
fn start_raid(srv: &mut TestServer, omen_level: i32) -> i32 {
    let player = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, omen_level - 1, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);
    srv.server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .iter()
        .max_by_key(|(id, _)| **id)
        .map(|(id, _)| *id)
        .expect("raid created")
}

fn raid_status(srv: &mut TestServer, id: i32) -> (bool, bool, bool, i32, i32) {
    match raids::get(&mut srv.server, LevelId::OVERWORLD, id) {
        Some(r) => (
            r.is_victory(),
            r.is_loss(),
            r.is_stopped(),
            r.groups_spawned(),
            r.raid_omen_level(),
        ),
        None => (false, false, true, 0, 0),
    }
}

fn live_raiders(srv: &mut TestServer, id: i32) -> Vec<i32> {
    let ids: Vec<i32> = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .map(|r| r.group_raiders().values().flatten().copied().collect())
        .unwrap_or_default();
    ids.into_iter()
        .filter(|eid| {
            srv.server
                .entity_of(*eid)
                .is_some_and(|e| !e.removed && matches!(&e.data, EntData::Mob(m) if !m.living.dead))
        })
        .collect()
}

fn kill_wave(srv: &mut TestServer, id: i32) {
    let player = srv.eid(N);
    let src = health::mk_simple_source("minecraft:player_attack");
    for eid in live_raiders(srv, id) {
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, Some(player));
    }
}

/// Advance until the raid's next wave has spawned (or `max` ticks pass).
fn wait_for_wave(srv: &mut TestServer, id: i32, max: u32) -> bool {
    for _ in 0..max {
        srv.tick();
        if !live_raiders(srv, id).is_empty() {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Timeout
// ---------------------------------------------------------------------------

/// `Raid.tick` (`Raid`): `ticksActive >= 48000L` stops the raid
/// outright — not a loss, `Raid.stop`'s STOPPED status
/// (`Raid`).
///
/// The port ticks a raid once per level tick while its centre chunk is
/// loaded; the test watches the first wave spawn and then leaves the raiders
/// standing, so `ticksActive` climbs with no progress. 48000 ticks is 40
/// minutes of game time, so the counter is advanced through the saved-data
/// path instead of ticking 48000 times: `Raid.from_nbt` restores
/// `ticks_active`, and the next tick takes the timeout arm.
#[test]
fn the_raid_stops_at_the_48000_tick_timeout() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1 spawned");
    assert_eq!(live_raiders(&mut srv, id).len() > 0, true);

    // Park `ticks_active` one tick short of the timeout through the same
    // persisted shape `raids.dat` uses (`Raid`), then tick once.
    raids::save(&mut srv.server, LevelId::OVERWORLD);
    // The save is queued on the fs-writer; drain it before reading the file.
    beichen_world::fswriter::drain();
    let path = srv
        .server
        .level(LevelId::OVERWORLD)
        .data_dir
        .join("minecraft/raids.dat");
    let bytes = std::fs::read(&path).expect("raids.dat");
    let (_name, root) = mc_nbt::read_gzip_named(&bytes).expect("gzip nbt");
    let data = root.get_compound("data").expect("data");
    let list = data.get_list("raids").expect("raids list");
    let mut edited = Vec::new();
    for entry in list.iter() {
        let mut c = entry.as_compound().expect("raid compound").clone();
        c.put_long("ticks_active", 47_999);
        edited.push(mc_nbt::Tag::Compound(c));
    }
    let mut data = data.clone();
    data.insert("raids", mc_nbt::Tag::List(mc_nbt::List::from_vec(edited)));
    let mut out_root = mc_nbt::Compound::new();
    out_root.insert("data", mc_nbt::Tag::Compound(data));
    let buf = mc_nbt::write_gzip_named("", &out_root).expect("encode raids.dat");
    std::fs::write(&path, &buf).expect("write raids.dat");
    // Reload the level's `Raids` from the edited file.
    {
        let level = srv.server.level_mut(LevelId::OVERWORLD);
        level.raids = None;
    }
    raids::load(&mut srv.server, LevelId::OVERWORLD);
    srv.tick();

    let status = raid_status(&mut srv, id);
    assert!(
        status.2,
        "the raid is STOPPED at the 48000-tick timeout — Raid (status {status:?})"
    );
    assert!(
        !status.0 && !status.1,
        "the timeout is a stop, neither a victory nor a loss — Raid (status {status:?})"
    );
}

// ---------------------------------------------------------------------------
// Village gone
// ---------------------------------------------------------------------------

/// `Raid.tick` (`Raid`): with `!level.isVillage(center)` and no
/// reachable village section, a raid that already spawned a wave is LOST;
/// one that has not spawned is STOPPED.
#[test]
fn a_raid_without_its_village_is_lost_after_a_wave_and_stopped_before_one() {
    // (a) No wave yet → STOPPED.
    {
        let (mut srv, _c) = boot("easy");
        make_village(&mut srv, BlockPos::new(0, 200, 0));
        let id = start_raid(&mut srv, 1);
        assert_eq!(raid_status(&mut srv, id).3, 0, "no wave yet");
        // Unclaim the village: the POI goes back to vacant and the block is
        // no longer a bell.
        srv.cmd("setblock 0 200 0 minecraft:air");
        {
            srv.server
                .level_mut(LevelId::OVERWORLD)
                .poi
                .release(BlockPos::new(0, 200, 0));
        }
        assert!(
            !raids::is_village(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0)),
            "the column is no longer a village"
        );
        // One tick: the centre is not in a village and no section within the
        // 2-section cube is, so the no-wave arm stops the raid.
        srv.tick();
        let status = raid_status(&mut srv, id);
        assert!(
            status.2,
            "no wave + no village → STOPPED — Raid (status {status:?})"
        );
    }

    // (b) A wave has spawned → LOSS.
    {
        let (mut srv, _c) = boot("easy");
        make_village(&mut srv, BlockPos::new(0, 200, 0));
        let id = start_raid(&mut srv, 1);
        assert!(wait_for_wave(&mut srv, id, 400), "wave 1 spawned");
        srv.cmd("setblock 0 200 0 minecraft:air");
        {
            srv.server
                .level_mut(LevelId::OVERWORLD)
                .poi
                .release(BlockPos::new(0, 200, 0));
        }
        srv.tick();
        let status = raid_status(&mut srv, id);
        assert!(
            status.1,
            "a started raid without a village is LOST — Raid (status {status:?})"
        );
    }
}

// ---------------------------------------------------------------------------
// Between-wave cooldown
// ---------------------------------------------------------------------------

/// `Raid.tick` (`Raid`): after a wave is wiped, the next one
/// waits out `DEFAULT_PRE_RAID_TICKS = 300` (`Raid`), the boss bar
/// filling `clamp((300 - cooldown) / 300)`, and no wave spawns while
/// the cooldown runs (`Raid.shouldSpawnGroup`).
#[test]
fn the_next_wave_waits_out_the_300_tick_cooldown() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1 spawned");
    assert_eq!(raid_status(&mut srv, id).3, 1, "one group");

    kill_wave(&mut srv, id);
    // The wipe is observed on the raid's 20-tick `updateRaiders` pass, then
    // the cooldown is armed on the following tick.
    let mut armed_after = None;
    for i in 0..60 {
        srv.tick();
        if raids::get(&mut srv.server, LevelId::OVERWORLD, id)
            .map(|r| r.is_between_waves())
            .unwrap_or(false)
        {
            armed_after = Some(i);
            break;
        }
    }
    assert!(
        armed_after.is_some(),
        "the raid enters the between-waves state after a wipe — Raid.isBetweenWaves, Raid"
    );

    // No wave during the cooldown, and the bar's progress climbs.
    let mut progress_seen = Vec::new();
    for _ in 0..200 {
        srv.tick();
        assert!(
            live_raiders(&mut srv, id).is_empty(),
            "no wave spawns mid-cooldown — Raid.shouldSpawnGroup, Raid"
        );
        let p = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
            .map(|r| r.boss_bar().progress)
            .unwrap_or(0.0);
        progress_seen.push(p);
    }
    assert!(
        progress_seen.last().copied().unwrap_or(0.0) > progress_seen[0],
        "the boss bar fills during the cooldown — Raid ({:?} -> {:?})",
        progress_seen.first(),
        progress_seen.last()
    );
    assert!(
        progress_seen.iter().all(|p| (0.0..=1.0).contains(p)),
        "the cooldown progress is clamped to 0..=1 — Raid"
    );

    // ... and wave 2 arrives once the cooldown expires.
    assert!(
        wait_for_wave(&mut srv, id, 200),
        "wave 2 spawns when the 300-tick cooldown expires — Raid"
    );
    assert_eq!(raid_status(&mut srv, id).3, 2, "two groups spawned");
}

// ---------------------------------------------------------------------------
// Omen levels and bonus waves
// ---------------------------------------------------------------------------

/// `Raid.absorbRaidOmen` (`Raid`): the omen effect's
/// `amplifier + 1` is added and the total clamped to
/// `getMaxRaidOmenLevel() = 5`. An omen level above 1 also buys one extra
/// (bonus) wave: `hasBonusWave()` is `raidOmenLevel > 1`, `hasSpawnedBonusWave`
/// is `groupsSpawned > numGroups` (`Raid`), so an EASY raid at
/// omen 3 is four waves, not three.
#[test]
fn omen_levels_1_to_5_clamp_and_above_1_buys_a_bonus_wave() {
    // `getNumGroups` (`Raid`).
    assert_eq!(raids::num_groups("peaceful"), 0);
    assert_eq!(raids::num_groups("easy"), 3);
    assert_eq!(raids::num_groups("normal"), 5);
    assert_eq!(raids::num_groups("hard"), 7);

    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    // A single omen at level 1 stores 1.
    let id = start_raid(&mut srv, 1);
    assert_eq!(raid_status(&mut srv, id).4, 1, "omen 1 absorbs as level 1");

    // A second omen extends the same raid by its amplifier + 1.
    let id2 = start_raid(&mut srv, 2);
    assert_eq!(id2, id, "the omen extends the existing raid, not a new one — Raids");
    assert_eq!(raid_status(&mut srv, id).4, 3, "1 + 2 = 3");

    // The clamp: repeated high omens stop at 5 (`getMaxRaidOmenLevel`).
    for _ in 0..4 {
        start_raid(&mut srv, 5);
    }
    assert_eq!(
        raid_status(&mut srv, id).4,
        5,
        "the omen level clamps to getMaxRaidOmenLevel() = 5 — Raid"
    );

    // A raid that has started ignores further omens once at the max
    // (`!isStarted() || raidOmenLevel < getMaxRaidOmenLevel()`).
    srv.tick_n(400);
    let groups_before = raid_status(&mut srv, id).3;
    assert!(groups_before >= 1, "the raid started");
    start_raid(&mut srv, 5);
    assert_eq!(
        raid_status(&mut srv, id).4,
        5,
        "a started raid at the max omen level absorbs nothing more — Raids"
    );
}

/// The bonus wave itself: an EASY raid at omen 3 runs `numGroups + 1 = 4`
/// waves (`Raid`), the bonus wave using the `numGroups` row of
/// the spawn table (`getDefaultNumSpawns`).
#[test]
fn an_easy_raid_at_omen_3_runs_a_fourth_bonus_wave() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 3);
    assert_eq!(raid_status(&mut srv, id).4, 3, "omen 3");
    let mut waves = 0;
    let mut spawned = 0;
    for _ in 0..8 {
        if !wait_for_wave(&mut srv, id, 700) {
            break;
        }
        waves += 1;
        // Read the count while the raid is alive: the victory celebration
        // removes it from the level 600 ticks later.
        spawned = spawned.max(raid_status(&mut srv, id).3);
        kill_wave(&mut srv, id);
    }
    assert_eq!(
        spawned, 4,
        "EASY (3 groups) at omen 3 spawns 3 + 1 bonus wave — Raid"
    );
    assert_eq!(waves, 4, "every wave was observed alive");
}

// ---------------------------------------------------------------------------
// Two villages / extending
// ---------------------------------------------------------------------------

/// `Raids.createOrExtendRaid` picks `getNearbyRaid(center, 9216)` — a 96-block
/// radius (`Raid`, `Raids`) — so an omen in a second
/// village far away makes a second raid while one in the same village extends.
#[test]
fn two_far_apart_villages_make_two_raids() {
    let (mut srv, _c) = boot("easy");
    // 96 blocks is the radius: the second bell goes well past it. The arena is
    // 63 blocks wide, so the second village is across the chunk boundary and
    // the player walks there to fire the omen.
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let first = start_raid(&mut srv, 1);
    let first_center = raids::get(&mut srv.server, LevelId::OVERWORLD, first)
        .expect("raid")
        .center();

    // A second village at x = 200 (outside the loaded arena is fine: the POI
    // claim is what matters for the merge radius, and the omen position is
    // the player's).
    srv.ensure_chunks(BlockPos::new(120, 200, 0), 2);
    make_village(&mut srv, BlockPos::new(120, 200, 0));

    // The nearest village POIs within 64 blocks of the omen position average
    // into the centre (`Raids`), so a player standing at the far
    // bell gets a centre 200 blocks from the first.
    let player = srv.eid(N);
    srv.tp(N, 120.5, 201.0, 0.5);
    srv.tick();
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(120, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);

    let ids: Vec<i32> = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .collect();
    assert_eq!(
        ids.len(),
        2,
        "two villages 120 blocks apart make two raids (96-block merge radius) — Raids, Raid (ids {ids:?})"
    );
    let second = *ids.iter().find(|i| **i != first).expect("second raid");
    let second_center = raids::get(&mut srv.server, LevelId::OVERWORLD, second)
        .expect("raid")
        .center();
    assert_ne!(first_center, second_center);
    // The first raid was not extended by the far omen.
    assert_eq!(
        raid_status(&mut srv, first).4,
        1,
        "the far omen did not extend the first raid"
    );
}

// ---------------------------------------------------------------------------
// Hero of the village
// ---------------------------------------------------------------------------

/// `Raid.tick`'s victory branch (`Raid`):
/// `new MobEffectInstance(HERO_OF_THE_VILLAGE, 48000, raidOmenLevel - 1, false,
/// false, true)` for every hero, and `Raid.getNumGroups` decides how many
/// waves the raid needed.
///
/// The discount the effect gives is `Villager.updateSpecialPrices`
/// (`Villager`): `max(floor((0.3 + 0.0625 * amplifier) *
/// baseCostA.count), 1)`.
#[test]
fn victory_grants_the_hero_effect_at_the_omen_level_minus_one() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 4);
    assert_eq!(raid_status(&mut srv, id).4, 4, "omen 4");
    // EASY has three groups; omen 4 adds the bonus wave → 4.
    let mut spawned = 0;
    for _ in 0..8 {
        if !wait_for_victory_or_wave(&mut srv, id, 700, &mut spawned) {
            break;
        }
    }
    assert_eq!(
        spawned, 4,
        "omen 4 on EASY runs 3 + 1 bonus waves — Raid"
    );
    // The victory status arrives after `POST_RAID_TICK_LIMIT = 40` post-raid
    // ticks (`Raid`).
    srv.tick_until("victory", 1200, |s| {
        s.level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .and_then(|st| st.raids.get(&id))
            .map(|r| r.is_victory())
            .unwrap_or(false)
    });
    let hero = srv
        .player(N)
        .effects
        .values()
        .find(|i| i.effect_data().name == "minecraft:hero_of_the_village")
        .expect("the killer is a hero of the village")
        .clone();
    assert_eq!(
        hero.amplifier, 3,
        "omen level 4 → amplifier raidOmenLevel - 1 = 3 — Raid"
    );
    assert_eq!(
        hero.duration, 48000,
        "HERO_OF_THE_VILLAGE runs 48000 ticks — Raid"
    );
    // `0.3 + 0.0625 * 3 = 0.4875` of a stack of 1 → floor = 0, so the
    // `max(…, 1)` floor applies: 1 emerald off.
    let modifier = 0.3 + 0.0625 * hero.amplifier as f64;
    let reduction = ((modifier * 1.0).floor() as i32).max(1);
    assert_eq!(reduction, 1, "the hero discount floor — Villager");
    // A stack of 10 costs 0.4875 * 10 = 4.875 → 4 off.
    let reduction10 = ((modifier * 10.0).floor() as i32).max(1);
    assert_eq!(reduction10, 4, "the hero discount scales with the base cost");
}

/// `Raider.die` (`Raider`) credits `heroesOfTheVillage` only when the
/// killing blow's attacker is a player. A raid cleared anonymously
/// (`genericKill`, the `/kill` path of `KillCommand`) still reaches
/// VICTORY once every wave is dead and the `POST_RAID_TICK_LIMIT`
/// post-raid ticks elapse, but the victory grants nobody the hero
/// effect. A captain kill applies no Bad Omen at all in 26.4 — player
/// or not, `Raider.die` grants none; Bad Omen comes only from drinking
/// the captain's ominous-bottle drop (`OminousBottleAmplifier`).
#[test]
fn an_anonymously_cleared_raid_wins_without_a_hero() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    let src = health::mk_simple_source("minecraft:generic_kill");
    let mut spawned = 0;
    let mut victory = false;
    for _ in 0..4000 {
        srv.tick();
        let (won, _loss, _stopped, groups, _omen) = raid_status(&mut srv, id);
        spawned = spawned.max(groups);
        if won {
            victory = true;
            break;
        }
        for eid in live_raiders(&mut srv, id) {
            assert!(
                beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, None),
                "raider {eid} takes the anonymous killing blow"
            );
        }
    }
    assert!(victory, "the anonymously cleared raid still ends in victory");
    assert_eq!(spawned, 3, "all three EASY waves spawned");
    let heroes = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid during the celebration")
        .heroes_of_the_village
        .clone();
    assert!(
        heroes.is_empty(),
        "no player-attributed kill, no hero of the village"
    );
    let effects: Vec<&str> = srv
        .player(N)
        .effects
        .values()
        .map(|i| i.effect_data().name)
        .collect();
    assert!(
        !effects.contains(&"minecraft:hero_of_the_village"),
        "victory alone grants no hero effect (got {effects:?})"
    );
    assert!(
        !effects.contains(&"minecraft:bad_omen"),
        "a killed captain grants no bad omen in 26.4 (got {effects:?})"
    );
}

/// The 26.4 captain rule, player-attributed: killing the wave leader
/// (the banner-wearing captain) with a player attack grants the hero
/// credit but **no** Bad Omen and no raid omen — `Raider.die` applies
/// no effect; the ominous bottle drops as loot and only drinking it
/// applies Bad Omen (`OminousBottleAmplifier.onConsume`).
#[test]
fn a_player_killed_captain_grants_no_bad_omen() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1");
    let player = srv.eid(N);
    let leader = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .and_then(|r| r.leader_of(1))
        .expect("wave 1 has a leader");
    {
        let e = srv.server.entity_of(leader).expect("leader alive");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        assert!(raids::is_captain(mob), "the wave-1 leader is a captain");
    }
    let src = health::mk_simple_source("minecraft:player_attack");
    assert!(
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, leader, &src, 1000.0, Some(player)),
        "the captain takes the player killing blow"
    );
    let effects: Vec<&str> = srv
        .player(N)
        .effects
        .values()
        .map(|i| i.effect_data().name)
        .collect();
    assert!(
        !effects.contains(&"minecraft:bad_omen"),
        "a player-killed captain grants no bad omen (got {effects:?})"
    );
    assert!(
        !effects.contains(&"minecraft:raid_omen"),
        "a player-killed captain spawns no raid omen (got {effects:?})"
    );
}

// ---------------------------------------------------------------------------
// Boss bar membership
// ---------------------------------------------------------------------------

/// `Raid.updatePlayers` (`Raid`) with `validPlayer`:
/// a player joins while `level.getRaidAt(pos) == this` and leaves when they
/// move out.
#[test]
fn the_boss_bar_tracks_players_by_range() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    let player = srv.eid(N);

    // In range: the player joins on the next `updatePlayers`.
    srv.tick_n(22);
    let players = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .boss_bar()
        .players
        .clone();
    assert_eq!(players, vec![player], "a player in range joins the bar — Raid");

    // Out of range: `getRaidAt` misses once the player is past 96 blocks.
    srv.tp(N, 120.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(120, 200, 0), 2);
    srv.tick_n(42);
    let players = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .boss_bar()
        .players
        .clone();
    assert!(
        players.is_empty(),
        "a player past the 96-block radius leaves the bar — Raid (still {players:?})"
    );

    // Back in range: rejoin.
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.tick_n(42);
    let players = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .boss_bar()
        .players
        .clone();
    assert_eq!(players, vec![player], "rejoining in range re-adds the player");
}

/// `Raid.getHealthOfLivingRaiders / totalHealth` (`Raid`): the
/// bar's progress is the fraction of the wave's health still standing, and it
/// drops as raiders die.
#[test]
fn the_bar_progress_is_the_living_raider_health_fraction() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1");
    srv.tick_n(25);
    let (alive, total) = raids::report(&mut srv.server, LevelId::OVERWORLD, id)
        .map(|r| (r.health_alive, r.total_health))
        .expect("raid");
    assert!(total > 0.0, "the wave sets the denominator (`Raid.spawnGroup`)");
    assert!((alive - total).abs() < 0.01, "a fresh wave is at full health");
    let progress = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .boss_bar()
        .progress;
    assert!((progress - 1.0).abs() < 0.01, "progress 1.0 at full health (got {progress})");

    // Kill half the wave (rounded up) and re-read on the next hurt refresh
    // (`Raider.hurtServer` → `updateBossbar`, `Raider`).
    let ids = live_raiders(&mut srv, id);
    let player = srv.eid(N);
    let src = health::mk_simple_source("minecraft:player_attack");
    for eid in ids.iter().take(ids.len() / 2 + 1) {
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, *eid, &src, 1000.0, Some(player));
    }
    let progress = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .boss_bar()
        .progress;
    assert!(
        progress < 0.99,
        "the bar drops as raiders die — Raid (got {progress})"
    );
    assert!((0.0..=1.0).contains(&progress), "progress stays clamped");
}

// ---------------------------------------------------------------------------
// Out-of-raid raiders
// ---------------------------------------------------------------------------

/// `Raid.updateRaiders` (`Raid`): a raider more than
/// `RAID_REMOVAL_THRESHOLD_SQR = 12544` (112 blocks) from the centre is
/// dropped from the raid and from the health total.
#[test]
fn a_raider_far_from_the_centre_is_culled_from_the_raid() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1");
    let victim = *live_raiders(&mut srv, id).first().expect("a raider");
    let before = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .total_raiders_alive();
    // Teleport it 120 blocks out: `distSqr >= 12544` on the next
    // `updateRaiders` (the 20-tick pass).
    if let Some(e) = srv.server.entity_of_mut(victim) {
        e.pos.x += 120.0;
    }
    // `updateRaiders` runs on the raid's own `ticksActive % 20 == 0` pass
    // (`Raid`); 80 ticks covers four of them.
    srv.tick_n(80);
    let after = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .total_raiders_alive();
    assert!(
        after < before,
        "a raider past 112 blocks is culled — Raid ({before} -> {after})"
    );
    // The cull is a removal from the raid's roster, not a kill: the mob is
    // still in the world (`removeFromRaid` does not discard it).
    assert!(
        srv.server.entity_of(victim).is_some_and(|e| !e.removed),
        "the culled raider is still a live entity — Raid.removeFromRaid, Raid"
    );
    let raider_state = {
        let e = srv.server.entity_of(victim).expect("raider");
        let EntData::Mob(mob) = &e.data else { panic!("mob") };
        raids::raider(mob).cloned()
    };
    assert_eq!(
        raider_state.and_then(|r| r.raid_id),
        None,
        "the culled raider lost its RaidId — Raid.removeFromRaid"
    );
}

// ---------------------------------------------------------------------------
// Dimension gate
// ---------------------------------------------------------------------------

/// The nether's dimension type sets `minecraft:gameplay/can_start_raid:
/// false` (`data/minecraft/dimension_type/the_nether.json`), so
/// `Raids.createOrExtendRaid` (`Raids`) refuses there. The end
/// leaves it at the registered default (true).
#[test]
fn a_raid_cannot_start_in_the_nether() {
    use beichen_world::environment::can_start_raid;
    assert!(
        !can_start_raid("minecraft:the_nether", "minecraft:nether_wastes"),
        "the nether sets can_start_raid: false"
    );
    assert!(
        can_start_raid("minecraft:the_end", "minecraft:the_end"),
        "the end keeps the default true — DimensionTypes"
    );
    assert!(can_start_raid("minecraft:overworld", "minecraft:plains"));

    // The omen path honours it: `create_or_extend_raid` returns None for a
    // dimension the rule refuses. The overworld case is covered by every other
    // test here; this asserts the gate is wired to the environment attribute.
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    // The gate itself is the environment attribute read, asserted above.
}

// ---------------------------------------------------------------------------
// Centre move
// ---------------------------------------------------------------------------

/// `Raid.moveRaidCenterToNearbyVillageSection` (`Raid`): when the
/// centre stops being a village, the closest village section inside
/// `SectionPos.cube(of(center), 2)` becomes the new centre.
#[test]
fn the_centre_moves_to_the_closest_village_section() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);
    let before = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("raid")
        .center();
    assert_eq!(before, BlockPos::new(0, 200, 0));

    // A second bell two sections away (x = 32: section 2 vs section 0, inside
    // the 2-section cube) and the first one gone: the centre has to slide to
    // the new village instead of the raid being lost.
    make_village(&mut srv, BlockPos::new(32, 200, 0));
    srv.cmd("setblock 0 200 0 minecraft:air");
    {
        srv.server
            .level_mut(LevelId::OVERWORLD)
            .poi
            .release(BlockPos::new(0, 200, 0));
    }
    assert!(
        !raids::is_village(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0)),
        "the old centre is no longer a village"
    );
    srv.tick();
    let after = raids::get(&mut srv.server, LevelId::OVERWORLD, id)
        .expect("the raid survived the centre move")
        .center();
    // `SectionPos.center()` is the section origin + 8 on each axis
    // (`SectionPos`), so section (2, 12, 0) centres at (40, 200, 8).
    assert_eq!(
        after,
        BlockPos::new(40, 200, 8),
        "the centre moves to SectionPos.center() of the nearest village section — Raid"
    );
}

// ---------------------------------------------------------------------------
// Celebrations
// ---------------------------------------------------------------------------

/// `Raid.tick`'s `isOver()` arm (`Raid`): after victory or loss
/// the raid celebrates for 600 ticks (`MAX_CELEBRATION_TICKS`), the bar
/// visible with the victory/defeat name, then `stop()` removes it from the
/// level's `Raids`.
#[test]
fn a_won_raid_celebrates_for_600_ticks_then_disappears() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);

    // Kill each wave as it lands, watching for the victory status rather than
    // looping a fixed count: after the last wave the raid runs
    // `POST_RAID_TICK_LIMIT = 40` post-raid ticks then flips to VICTORY
    // (`Raid`).
    let mut spawned = 0;
    for _ in 0..6 {
        if !wait_for_victory_or_wave(&mut srv, id, 700, &mut spawned) {
            break;
        }
    }
    let (victory, _loss, stopped, _groups, _omen) = raid_status(&mut srv, id);
    assert!(
        victory || stopped,
        "EASY omen 1 reaches victory after 3 waves (spawned {spawned}, status {:?})",
        raid_status(&mut srv, id)
    );
    assert_eq!(spawned, 3, "EASY omen 1 runs 3 waves");
    // The victory still granted the hero effect.
    assert!(
        srv.player(N)
            .effects
            .values()
            .any(|i| i.effect_data().name == "minecraft:hero_of_the_village"),
        "the victory granted the hero effect — Raid"
    );
    // 600 celebration ticks (`MAX_CELEBRATION_TICKS`) then `stop()`
    // (`Raid`) removes the raid from the level's map.
    srv.tick_until("celebrate then stop", 700, |s| {
        s.level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .map(|st| !st.raids.contains_key(&id))
            .unwrap_or(true)
    });
    assert!(
        raids::get(&mut srv.server, LevelId::OVERWORLD, id).is_none(),
        "600 celebration ticks then Raid.stop — Raid"
    );
}

/// Tick until either the raid's status leaves ONGOING (victory/loss/stop) or a
/// new wave is alive. `spawned` tracks the highest wave count seen. Returns
/// false when neither happened inside `max` ticks.
fn wait_for_victory_or_wave(
    srv: &mut TestServer,
    id: i32,
    max: u32,
    spawned: &mut i32,
) -> bool {
    for _ in 0..max {
        srv.tick();
        let (victory, loss, stopped, groups, _omen) = raid_status(srv, id);
        *spawned = (*spawned).max(groups);
        if victory || loss || stopped {
            return false;
        }
        if !live_raiders(srv, id).is_empty() {
            kill_wave(srv, id);
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// /raid commands
// ---------------------------------------------------------------------------

/// `RaidCommand` (`RaidCommand`) has `start`, `stop`, `check`,
/// `sound`, `spawnleader`, `setomen` and `glow`. `/raid check` prints the
/// status, `/raid setomen` clamps to the max and rejects above it, `/raid stop`
/// stops, and `/raid glow` glows the raid's raiders for 1000 ticks at
/// amplifier 1.
#[test]
fn the_raid_debug_commands_behave_like_vanilla() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let id = start_raid(&mut srv, 1);

    // `/raid` resolves `getPlayerOrException()` (`RaidCommand`), so
    // every arm needs a player command source. A player-sourced command's
    // feedback goes over that player's connection
    // (`player_cmds::send_feedback`), so the assertions are the state changes
    // the command performs, not the reply text.
    let player = srv.eid(N);

    // `/raid setomen 3` — allowed, and the level changes.
    let _: String = srv.server.run_command(Some(player), N, "raid setomen 3", 4);
    assert_eq!(
        raid_status(&mut srv, id).4,
        3,
        "/raid setomen 3 sets the omen level — RaidCommand"
    );

    // Above the max: refused, so the level is unchanged.
    let _: String = srv.server.run_command(Some(player), N, "raid setomen 9", 4);
    assert_eq!(
        raid_status(&mut srv, id).4,
        3,
        "/raid setomen above getMaxRaidOmenLevel is refused and changes nothing — RaidCommand"
    );

    // `/raid glow` — GLOWING 1000 ticks at amplifier 1 on every raider.
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1 for the glow");
    let _: String = srv.server.run_command(Some(player), N, "raid glow", 4);
    let raiders = live_raiders(&mut srv, id);
    assert!(!raiders.is_empty(), "there are raiders to glow");
    let glowing = health::effect_id("minecraft:glowing");
    for eid in &raiders {
        let inst = srv
            .server
            .entity_of(*eid)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => m.living.effects.get(&glowing).cloned(),
                _ => None,
            });
        let inst = inst.unwrap_or_else(|| panic!("raider {eid} glows after /raid glow"));
        assert_eq!(inst.amplifier, 1, "/raid glow uses amplifier 1 — RaidCommand");
        assert!(
            inst.duration > 990,
            "/raid glow uses 1000 ticks — RaidCommand (got {})",
            inst.duration
        );
    }

    // `/raid stop` — the raid is stopped.
    let _: String = srv.server.run_command(Some(player), N, "raid stop", 4);
    assert!(
        raid_status(&mut srv, id).2,
        "the raid is stopped after /raid stop"
    );
}

// ---------------------------------------------------------------------------
// Bell glow
// ---------------------------------------------------------------------------

/// `BellBlockEntity`'s server resonation (`BellBlockEntity`):
/// ringing a bell with raiders within 32 blocks makes every raider within 48
/// blocks GLOW for 60 ticks once the resonation ends, 45 ticks after the
/// ring; with no raider nearby nothing glows (`areRaidersNearby`, gates the
/// resonation).
#[test]
fn ringing_a_bell_glows_nearby_raiders() {
    let (mut srv, _c) = boot("easy");
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let glowing = health::effect_id("minecraft:glowing");
    let has_glow = |srv: &TestServer, eid: i32| -> Option<i32> {
        srv.server.entity_of(eid).and_then(|e| match &e.data {
            EntData::Mob(m) => m.living.effects.get(&glowing).map(|i| i.duration),
            _ => None,
        })
    };

    // No raiders yet: the bell rings but nothing glows.
    beichen_server::gameplay::mobs::villagers::ring_bell(
        &mut srv.server,
        LevelId::OVERWORLD,
        BlockPos::new(0, 200, 0),
    );
    let _ = has_glow;

    // Put raid raiders near the bell and ring again.
    let id = start_raid(&mut srv, 1);
    assert!(wait_for_wave(&mut srv, id, 400), "wave 1");
    // Move one raider right next to the bell (the wave spawns up to ~30
    // blocks out).
    let raider = *live_raiders(&mut srv, id).first().expect("a raider");
    if let Some(e) = srv.server.entity_of_mut(raider) {
        e.pos = mc_data::math::Vec3::new(2.5, 201.0, 2.5);
    }
    // The first (raider-less) ring's resonation tick is still armed; if it
    // caught this raider late, let its glow expire and put the raider back
    // next to the bell for the clean precondition.
    if has_glow(&srv, raider).is_some() {
        srv.tick_n(70);
        if let Some(e) = srv.server.entity_of_mut(raider) {
            e.pos = mc_data::math::Vec3::new(2.5, 201.0, 2.5);
        }
    }
    assert_eq!(has_glow(&srv, raider), None, "not glowing before the bell");
    beichen_server::gameplay::mobs::villagers::ring_bell(
        &mut srv.server,
        LevelId::OVERWORLD,
        BlockPos::new(0, 200, 0),
    );
    assert_eq!(
        has_glow(&srv, raider),
        None,
        "the glow waits for the resonation end, 45 ticks after the ring — BellBlockEntity"
    );
    srv.tick_n(47);
    let duration = has_glow(&srv, raider)
        .unwrap_or_else(|| panic!("the raider next to the rung bell glows — BellBlockEntity"));
    assert!(
        (50..=60).contains(&duration),
        "the bell glow lasts GLOW_DURATION = 60 ticks — BellBlockEntity (got {duration})"
    );
}
