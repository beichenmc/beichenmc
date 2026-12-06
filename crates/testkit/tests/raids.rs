//! Raids — the per-level `raids.dat`, the omen trigger and wave spawning.
//!
//! Vanilla anchors: `Raids.createOrExtendRaid` (`Raids`),
//! `BadOmenMobEffect`/`RaidOmenMobEffect`, `Raid.tick` (`Raid`)
//! and `Raid.spawnGroup` (`Raid`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_server::gameplay::raids;
use beichen_testkit::{coord, FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::BlockPos;
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "Raid";

/// `setup_platform` puts stone at y=200; a bell on it is a claimed
/// `minecraft:meeting` POI, i.e. a village for `sectionsToVillage`.
fn make_village(srv: &mut TestServer, at: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", at.x, at.y, at.z));
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(
            |t| t.name == "minecraft:meeting",
            |_, _| true,
            at,
            8,
        );
    assert!(claimed.is_some(), "the bell POI is claimed");
    assert!(
        raids::is_village(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(at.x, at.y + 1, at.z)),
        "the claimed bell makes the column a village"
    );
}

#[test]
fn raid_omen_in_a_village_creates_a_raid() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    // `bad_omen` (killing a captain's ominous bottle / the effect command):
    // the village tick converts it to `raid_omen` and stores the position
    // (`BadOmenMobEffect`).
    let eid = srv.eid(N);
    let bad = MobEffect::from_name("minecraft:bad_omen").expect("bad_omen registered");
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(bad, 100, 0, false, true, true),
    );
    srv.tick();
    let (has_raid_omen, position) = {
        let p = srv.player(N);
        (
            p.effects.values().any(|i| i.effect_data().name == "minecraft:raid_omen"),
            p.raid_omen_position,
        )
    };
    assert!(has_raid_omen, "bad omen converts into raid omen");
    assert_eq!(position, Some(BlockPos::new(0, 201, 0)), "the omen position is stored");
    assert!(
        !srv.player(N).effects.values().any(|i| i.effect_data().name == "minecraft:bad_omen"),
        "bad omen is consumed"
    );

    // `RaidOmenMobEffect` fires on the omen's last tick; shorten it instead
    // of ticking 600.
    {
        let p = srv.player_mut(N);
        let inst = p
            .effects
            .values_mut()
            .find(|i| i.effect_data().name == "minecraft:raid_omen")
            .expect("raid omen active");
        inst.duration = 1;
    }
    srv.tick();
    let (raid_id, center, omen) = {
        let state = srv
            .server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .expect("raids loaded");
        let (id, raid) = state.raids.iter().next().expect("a raid was created");
        (*id, raid.center(), raid.raid_omen_level())
    };
    assert_eq!(center, BlockPos::new(0, 200, 0), "the occupied village POI averages into the center");
    assert_eq!(omen, 1, "amplifier 0 absorbs as level 1");
    assert!(
        srv.player(N).effects.values().all(|i| i.effect_data().name != "minecraft:raid_omen"),
        "the omen effect is consumed"
    );
    assert_eq!(srv.player(N).raid_omen_position, None);
    // The player stands inside 96 blocks of the center, so the boss bar
    // subscribed them on the raid-tick update.
    let bar_players = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
        .expect("raid")
        .boss_bar()
        .players
        .clone();
    assert_eq!(bar_players, vec![srv.eid(N)], "the raid boss bar has the player");
}

#[test]
fn first_wave_spawns_with_a_leader_and_the_boss_bar() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 6);
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    let eid = srv.eid(N);
    let raid_id = {
        // `createOrExtendRaid` needs the absorbed omen in the effect map.
        let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
        health::apply_effect(
            &mut srv.server,
            eid,
            MobEffectInstance::with_details(omen, 600, 0, false, true, true),
        );
        srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
        raids::raid_omen_expired(&mut srv.server, eid);
        srv.server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .expect("raids")
            .raids
            .keys()
            .copied()
            .next()
            .expect("raid created")
    };

    // The 300-tick between-wave cooldown runs down, then `shouldSpawnGroup`
    // fires (`Raid`).
    srv.tick_n(340);
    let (groups_spawned, raiders, total_health, progress) = {
        let state = srv.server.level(LevelId::OVERWORLD).raids.as_ref().unwrap();
        let raid = &state.raids[&raid_id];
        (
            raid.groups_spawned(),
            raid.group_raiders().clone(),
            raid.total_health(),
            raid.boss_bar().progress,
        )
    };
    assert!(groups_spawned >= 1, "the first wave spawned (got {groups_spawned})");
    let wave1 = raiders.get(&1).expect("wave 1 exists");
    assert!(!wave1.is_empty(), "wave 1 has raiders");
    assert!(total_health > 0.0, "the boss-bar denominator is the wave's health");
    assert!((0.0..=1.0).contains(&progress), "progress in range (got {progress})");

    // Wave 1 groups (`Raid.RaiderType`): pillagers `PILLAGER[1] == 4` plus
    // the difficulty bonus roll (easy/normal 0..=1, hard 0..=2), and
    // vindicators `VINDICATOR[1] == 0` plus the same bonus. Evoker/witch/
    // ravager rows are 0 at wave 1.
    let difficulty = srv.server.core.config.difficulty.clone();
    let max_bonus = if difficulty == "hard" { 2 } else { 1 };
    let mut pillagers = 0;
    let mut vindicators = 0;
    for rid in wave1 {
        let e = srv.server.entity_of(*rid).expect("raider alive");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        match mob.type_name() {
            "minecraft:pillager" => pillagers += 1,
            "minecraft:vindicator" => vindicators += 1,
            other => panic!("unexpected wave-1 type {other}"),
        }
        let raider = raids::raider(mob).expect("raider bookkeeping");
        assert_eq!(raider.wave, 1);
        assert_eq!(raider.raid_id, Some(raid_id));
        assert!(raider.can_join_raid);
    }
    assert!(
        (4..=4 + max_bonus).contains(&pillagers),
        "wave 1 pillagers = 4 + 0..={max_bonus} at {difficulty} (got {pillagers})"
    );
    assert!(
        (0..=max_bonus).contains(&vindicators),
        "wave 1 vindicators = 0 + 0..={max_bonus} at {difficulty} (got {vindicators})"
    );
    // Exactly one leader, wearing the ominous banner (`Raid.setLeader`).
    let leader = {
        let raid = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id).expect("raid");
        raid.leader_of(1).expect("wave 1 has a leader")
    };
    let le = srv.server.entity_of(leader).expect("leader alive");
    let EntData::Mob(lm) = &le.data else { panic!("not a mob") };
    assert_eq!(
        lm.living.equipment[beichen_player::entity::living::SLOT_HEAD]
            .item
            .name(),
        "minecraft:white_banner"
    );
    assert!(raids::is_captain(lm), "a raid leader with the banner is a captain");

    // The raid persisted into the level's saved data and saves to disk.
    raids::save(&mut srv.server, LevelId::OVERWORLD);
    // `raids::save` queues the write on the fs-writer; drain it before reading the file.
    beichen_world::fswriter::drain();
    let path = srv
        .server
        .level(LevelId::OVERWORLD)
        .data_dir
        .join("minecraft/raids.dat");
    assert!(path.exists(), "raids.dat written");
    let loaded = std::fs::read(&path).expect("read raids.dat");
    let (_n, root) = mc_nbt::read_gzip_named(&loaded).expect("gzip nbt");
    let data = root.get_compound("data").expect("data");
    let list = data.get_list("raids").expect("raids list");
    assert_eq!(list.len(), 1);
}

// ---------------------------------------------------------------------------
// The whole small raid: omen level 1 on EASY
// ---------------------------------------------------------------------------

/// Every raider id in the raid's wave map that is still a live mob.
fn live_raiders(srv: &mut TestServer, raid_id: i32) -> Vec<i32> {
    let ids: Vec<i32> = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
        .map(|r| r.group_raiders().values().flatten().copied().collect())
        .unwrap_or_default();
    ids.into_iter()
        .filter(|eid| {
            srv.server.entity_of(*eid).is_some_and(|e| {
                !e.removed && matches!(&e.data, EntData::Mob(m) if !m.living.dead)
            })
        })
        .collect()
}

/// `raid.isVictory()`, `isOver()`, the spawned group count and the live
/// raiders, read out of the per-level `Raids` in one borrow.
fn raid_state(srv: &mut TestServer, raid_id: i32) -> (bool, bool, i32, i32) {
    let Some(raid) = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id) else {
        return (false, true, 0, 0);
    };
    (
        raid.is_victory(),
        raid.is_over(),
        raid.groups_spawned(),
        raid.total_raiders_alive(),
    )
}

/// `/summon <kind> <x> <y> <z>` and the new entity id (the store diff, so the
/// arena's other mobs cannot confuse it).
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // The plain form is deliberate: `Raider.finalizeSpawn` sets
    // `can_join_raid` (`Raider`), which the raid assertions read.
    srv.summon(kind, x, y, z, "")
}

fn raider_of(srv: &TestServer, eid: i32) -> Option<beichen_player::entity::living::RaiderState> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    raids::raider(mob).cloned()
}

fn distance_to(srv: &TestServer, eid: i32, at: BlockPos) -> f64 {
    let pos = srv.server.entity_of(eid).expect("entity").pos;
    let dx = pos.x - (at.x as f64 + 0.5);
    let dy = pos.y - at.y as f64;
    let dz = pos.z - (at.z as f64 + 0.5);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn kill(srv: &mut TestServer, eid: i32, player: i32) {
    let src = health::mk_simple_source("minecraft:player_attack");
    assert!(
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 1000.0, Some(player)),
        "raider {eid} takes the killing blow"
    );
    clear_omens(srv, player);
}

/// The project rule `gameplay::raids::on_raider_died` keeps from pre-1.21
/// vanilla: a captain killed by a player applies Bad Omen. The viewer stands
/// in the village for the whole test, so the village tick would turn that
/// into a second raid omen and extend this level-1 raid with a bonus wave;
/// the helper clears it between kills (the assertion below covers the rule
/// itself).
fn clear_omens(srv: &mut TestServer, player: i32) {
    for name in ["minecraft:bad_omen", "minecraft:raid_omen"] {
        if let Some(eff) = MobEffect::from_name(name) {
            health::remove_effect(&mut srv.server, player, eff.id);
        }
    }
}

fn has_effect(srv: &TestServer, player: i32, name: &str) -> bool {
    srv.server
        .players.players
        .get(&player)
        .map(|p| p.effects.values().any(|e| e.effect_data().name == name))
        .unwrap_or(false)
}

/// One whole raid at the smallest size vanilla allows: omen level 1 on EASY
/// (three waves, no bonus wave — `Raid.hasBonusWave` needs omen > 1).
///
/// Covers `Raids.createOrExtendRaid`, the wave spawn cadence
/// (`Raid.tick`/`shouldSpawnGroup`, `Raid`), `Raider.aiStep`'s
/// can-join attach and `PathfindToRaidGoal` walking into the village, the
/// victory branch (`Raid`), the `hero_of_the_village` grant and
/// the 600-tick celebration that ends in `Raid.stop` and the map removal.
#[test]
fn a_whole_small_raid_on_easy_ends_in_victory_and_the_hero_effect() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    // A 7x7-chunk arena: the wave search needs 3x3 chunks per candidate
    // (`Raid.findRandomSpawnPos`, `Raid`), and the path-in
    // raider starts two sections out (40 blocks) so it is not "in the
    // village" for `PathfindToRaidGoal`.
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    srv.cmd("forceload add -48 -48 48 48");
    srv.cmd("fill -47 199 -47 47 199 47 minecraft:bedrock");
    srv.cmd("fill -47 200 -47 47 200 47 minecraft:stone");
    srv.cmd("fill -47 201 -47 47 215 47 minecraft:air");
    // EASY: `Raid.getNumGroups(1)` = 3 (`Raid`).
    srv.cmd("difficulty easy");
    // Creative: pillagers inside the village would otherwise shoot the
    // viewer for the ~1500 ticks the raid runs. `Raider.die` grants the hero
    // to any player killer, creative included (`Raider`).
    srv.cmd(&format!("gamemode creative {N}"));
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    let player = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    // `RaidOmenMobEffect.applyEffectTick` removes the effect on its last
    // tick (`RaidOmenMobEffect`); the test fires the expiry
    // directly, so drop it too — a surviving omen would absorb again at its
    // own 600-tick expiry and turn the raid into omen level 2 (bonus wave).
    health::remove_effect(&mut srv.server, player, omen.id);
    let raid_id = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .next()
        .expect("raid created");
    {
        let raid = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id).expect("raid");
        assert_eq!(raid.raid_omen_level(), 1, "omen level 1");
        assert_eq!(raid.num_groups(), 3, "EASY has three waves");
        assert_eq!(raid.center(), BlockPos::new(0, 200, 0));
    }

    // Wave 1 waits out the constructor's 300-tick cooldown
    // (`Raid` sets `raidCooldownTicks = 300`), then
    // `shouldSpawnGroup` fires (`Raid`).
    let mut wave1 = Vec::new();
    for _ in 0..380 {
        srv.tick();
        wave1 = live_raiders(&mut srv, raid_id);
        if !wave1.is_empty() {
            break;
        }
    }
    assert!(!wave1.is_empty(), "wave 1 spawned");
    assert_eq!(raid_state(&mut srv, raid_id).2, 1, "one group spawned");

    // `Raider.aiStep`'s can-join block (`Raider`) attaches a
    // joinable raider standing in an active raid's range every 20 ticks, and
    // `PathfindToRaidGoal` (`PathfindToRaidGoal`) then walks it
    // toward `raid.getCenter()` while it is outside the village.
    let outsider = summon(&mut srv, "pillager", 40.5, 201.0, 0.5);
    assert_eq!(raider_of(&srv, outsider).expect("raider state").raid_id, None);
    let mut joined = false;
    for _ in 0..60 {
        srv.tick();
        if raider_of(&srv, outsider).and_then(|r| r.raid_id) == Some(raid_id) {
            joined = true;
            break;
        }
    }
    assert!(joined, "the outsider auto-joined the raid (`Raider.aiStep`)");
    // `DefaultRandomPos.getPosTowards(mob, 15, 4, center, PI/2)` picks a
    // random spot within ±90° of the direction to the centre, so a single
    // fixed window can drift sideways: bound the walk by ticks and require a
    // net gain, not a per-window one. 6 blocks is the safe bound: the goal
    // stops at the village edge (two sections out, x = 32), so the walk can
    // never exceed ~8 blocks of progress.
    let center = BlockPos::new(0, 200, 0);
    let before = distance_to(&srv, outsider, center);
    let mut after = before;
    for _ in 0..400 {
        srv.tick();
        after = distance_to(&srv, outsider, center);
        if after < before - 6.0 {
            break;
        }
    }
    assert!(after < before - 6.0, "the outsider walked toward the village ({before:.1} -> {after:.1})");
    assert!(
        raids::is_village(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(0, 201, 0)),
        "the village POI is still claimed"
    );

    // The captain rule, verified once before the loop: `on_raider_died`
    // applies Bad Omen to the player killer (the milestone's pre-1.21 rule on
    // top of 26.2's ominous-bottle drop).
    let leader = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
        .and_then(|r| r.leader_of(1))
        .expect("wave 1 has a leader");
    let captain = {
        let e = srv.server.entity_of(leader).expect("leader alive");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        raids::is_captain(mob)
    };
    assert!(captain, "the wave-1 leader wears the ominous banner");
    let src = health::mk_simple_source("minecraft:player_attack");
    assert!(
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, leader, &src, 1000.0, Some(player)),
        "the captain takes the killing blow"
    );
    assert!(has_effect(&srv, player, "minecraft:bad_omen"), "the captain grants bad omen");
    clear_omens(&mut srv, player);

    // Kill every wave as it arrives; the wave 2/3 groups spawn after their
    // 300-tick cooldown (`Raid.DEFAULT_PRE_RAID_TICKS`).
    let mut killed = 0;
    let mut groups = 1;
    for _ in 0..4000 {
        let (victory, _over, spawned, alive) = raid_state(&mut srv, raid_id);
        if victory {
            break;
        }
        groups = groups.max(spawned);
        if alive == 0 {
            srv.tick();
            continue;
        }
        for eid in live_raiders(&mut srv, raid_id) {
            kill(&mut srv, eid, player);
            killed += 1;
        }
    }
    let (victory, over, spawned, _alive) = raid_state(&mut srv, raid_id);
    assert!(victory && over, "the raid ended in victory (spawned {spawned})");
    assert_eq!(spawned, 3, "all three EASY waves spawned");
    assert!(killed >= 4, "the helper killed the wave raiders (got {killed})");

    // `Raid.tick`'s victory branch (`Raid`): every hero gets
    // HERO_OF_THE_VILLAGE for 48000 ticks at `raidOmenLevel - 1`.
    let hero = srv
        .player(N)
        .effects
        .values()
        .find(|i| i.effect_data().name == "minecraft:hero_of_the_village")
        .expect("the player is a hero of the village")
        .clone();
    assert_eq!(hero.amplifier, 0, "omen level 1 grants amplifier 0");
    assert!(hero.duration > 47000, "48000-tick hero effect (got {})", hero.duration);
    assert_eq!(groups, 3);

    // The victory celebration runs 600 ticks of boss-bar text, then
    // `Raid.stop` drops the raid from the level's `Raids` (`Raid`).
    let bar = raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id)
        .expect("raid during the celebration")
        .boss_bar()
        .players
        .clone();
    assert_eq!(bar, vec![player], "the viewer is still on the victory bar");
    srv.tick_until("raid removal", 900, |s| {
        s.level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .map(|st| !st.raids.contains_key(&raid_id))
            .unwrap_or(true)
    });
    assert!(
        raids::get(&mut srv.server, LevelId::OVERWORLD, raid_id).is_none(),
        "the raid is gone from the level after the celebration"
    );
    assert!(
        !srv.player(N).dead,
        "the viewer survived the raid"
    );
}

// ---------------------------------------------------------------------------
// Villager raid reactions (`SetRaidStatus`/`ResetRaidStatus`, the RAID
// package's `LocateHidingPlace`)
// ---------------------------------------------------------------------------

fn villager_activity(srv: &TestServer, eid: i32) -> Option<mc_ai::brain::Activity> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    mob.ai
        .brain
        .as_ref()
        .and_then(|b| b.get_active_non_core_activity())
}

fn villager_memory(
    srv: &TestServer,
    eid: i32,
    mem: mc_ai::brain::MemoryModuleType,
) -> Option<mc_ai::brain::MemoryValue> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    mob.ai.brain.as_ref().and_then(|b| b.get(mem)).cloned()
}

fn villager_home(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        beichen_player::entity::living::MobVariant::Villager { home, .. } => *home,
        _ => None,
    }
}

fn villager_meeting_point(srv: &TestServer, eid: i32) -> Option<(i32, i32, i32)> {
    let e = srv.server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    match &mob.variant {
        beichen_player::entity::living::MobVariant::Villager { meeting_point, .. } => *meeting_point,
        _ => None,
    }
}

/// Local `tick_until` over the `&TestServer` helpers above.
fn wait(srv: &mut TestServer, label: &str, max_ticks: u32, pred: impl Fn(&TestServer) -> bool) {
    for _ in 0..max_ticks {
        if pred(srv) {
            return;
        }
        srv.tick();
    }
    assert!(pred(srv), "timed out waiting for {label} ({max_ticks} ticks)");
}

fn summon_villager(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    srv.cmd(&format!(
        "summon minecraft:villager {x} 201 {z} {{VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
    ));
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:villager")
        .map(|e| e.eid)
        .expect("the summoned villager is in the store")
}

/// `SetRaidStatus` (`SetRaidStatus`): a raid under way but with
/// no live wave raises `PRE_RAID`, a live wave raises `RAID`; the RAID
/// package's `LocateHidingPlace(24, 0.7, 1)` then picks the villager's bed.
#[test]
fn villagers_hide_when_a_raid_starts() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.cmd("forceload add -48 -48 80 80");
    // The village bell at the origin, claimed by the villager beside it, and
    // a second villager sixty blocks out with its bed: outside the bell's
    // 48-block `AcquirePoi` scan (so it never walks to the meeting point)
    // and outside the first wave's ~8-block spawn ring (so it does not
    // panic).
    srv.cmd("setblock 0 201 0 minecraft:bell");
    srv.cmd("fill 55 199 -5 70 199 10 minecraft:bedrock");
    srv.cmd("fill 55 200 -5 70 200 10 minecraft:stone");
    srv.cmd("fill 55 201 -5 70 210 10 minecraft:air");
    let bed = BlockPos::new(64, 201, 8);
    srv.cmd("setblock 64 201 8 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 64 201 7 minecraft:red_bed[part=foot,facing=south]");
    let near = summon_villager(&mut srv, 2.5, 0.5);
    let far = summon_villager(&mut srv, 60.5, 0.5);
    srv.cmd("time set 1000");
    srv.tick_n(5);
    // Both claim their POIs (`AcquirePoi`, throttled to 20 + r(20) ticks).
    wait(&mut srv, "the bell and bed claims", 300, |s| {
        villager_meeting_point(s, near) == Some((0, 201, 0))
            && villager_home(s, far) == Some((bed.x, bed.y, bed.z))
    });
    assert!(
        !matches!(
            villager_activity(&srv, far),
            Some(mc_ai::brain::Activity::PreRaid | mc_ai::brain::Activity::Raid)
        ),
        "no raid before the omen"
    );

    // `RaidOmenMobEffect.applyEffectTick`: the omen position is the player's
    // block position; the occupied bell makes it a village
    // (`Raids.createOrExtendRaid`, `Raids`).
    let player = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);
    let raid_id = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .next()
        .expect("raid created");

    // `SetRaidStatus`: `!hasFirstWaveSpawned()` → PRE_RAID.
    wait(&mut srv, "PRE_RAID", 200, |s| {
        villager_activity(s, far) == Some(mc_ai::brain::Activity::PreRaid)
    });

    // The constructor's 300-tick wave-1 cooldown (`Raid`).
    let mut spawned = 0;
    for _ in 0..400 {
        spawned = srv
            .server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .expect("raids")
            .raids[&raid_id]
            .groups_spawned();
        if spawned >= 1 {
            break;
        }
        srv.tick();
    }
    assert!(spawned >= 1, "wave 1 spawned");

    // A live wave (`hasFirstWaveSpawned() && !isBetweenWaves()`) → RAID.
    wait(&mut srv, "RAID", 200, |s| {
        villager_activity(s, far) == Some(mc_ai::brain::Activity::Raid)
    });
    // The RAID package's hiding-place search picks the claimed bed.
    wait(&mut srv, "the hiding place", 300, |s| {
        matches!(
            villager_memory(s, far, mc_ai::brain::MemoryModuleType::HidingPlace),
            Some(mc_ai::brain::MemoryValue::BlockPos(p)) if p == bed
        )
    });
    // The walk shares the villager's own stream with the C10 splash roll
    // (`Villager.customServerAiStep` draws `this.random`), so the exact tick it
    // starts on is not fixed. The villager may also already be beside the bed
    // by the time the hiding place is assigned (the stroll can carry it there
    // inside the 20-block raid package), which makes any "it moved N blocks
    // from where I first looked" assertion racy: measured starts across runs
    // were 7.6 blocks but also 2.5, and the old `end < start - 1.0` margin is
    // unreachable from 2.5 without walking past the bed and back.
    //
    // Assert the condition vanilla actually produces instead: the villager ends
    // up AT the hiding place. `until` polls that state each tick, so a slow path
    // under parallel load is waited for rather than mistaken for a failure.
    wait(&mut srv, "the walk to the hiding place", 900, |s| {
        s.server.entity_of(far).is_some_and(|e| {
            let dx = e.pos.x - (bed.x as f64 + 0.5);
            let dy = e.pos.y - bed.y as f64;
            let dz = e.pos.z - (bed.z as f64 + 0.5);
            (dx * dx + dy * dy + dz * dz).sqrt() < 2.0
        })
    });
}

/// `Raider.registerGoals` (`Raider`) is inherited by every raider
/// type: the wave `spawnGroup` can place witches and ravagers, and both must
/// auto-join (`Raider.aiStep`) and path to the raid (`PathfindToRaidGoal`).
#[test]
fn raid_witches_and_ravagers_join_and_walk_to_the_raid() {
    let (mut srv, mut c, raid_id) = raid_in_arena();

    let center = BlockPos::new(0, 200, 0);
    let witch = summon(&mut srv, "witch", 40.5, 201.0, 0.5);
    // Measured at the summon, before any tick: the walk assertion below is
    // relative to where each raider started, not to where it stands once the
    // other raider has been waited on.
    let witch_start = distance_to(&srv, witch, center);
    let ravager = summon(&mut srv, "ravager", -40.5, 201.0, 0.5);
    let ravager_start = distance_to(&srv, ravager, center);
    // `Raider.finalizeSpawn` (`Raider`) is
    // `setCanJoinRaid(!is(WITCH) || spawnReason != NATURAL)`: a summoned
    // witch joins, a natural one does not. The port's `finalize_spawn` has
    // no spawn-reason parameter (documented in `illager::finalize_spawn`),
    // so `/summon`ed witches keep the natural default; set the flag the
    // COMMAND spawn would. The ravager's finalize already sets it.
    {
        let e = srv.server.entity_of_mut(witch).expect("witch");
        let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
        raids::raider_mut(mob).expect("witch raider state").can_join_raid = true;
    }
    for (eid, kind) in [(witch, "witch"), (ravager, "ravager")] {
        assert_eq!(
            raider_of(&srv, eid).and_then(|r| r.raid_id),
            None,
            "the {kind} starts outside the raid"
        );
    }
    let mut joined = (false, false);
    for _ in 0..80 {
        srv.tick();
        joined = (
            raider_of(&srv, witch).and_then(|r| r.raid_id) == Some(raid_id),
            raider_of(&srv, ravager).and_then(|r| r.raid_id) == Some(raid_id),
        );
        if joined.0 && joined.1 {
            break;
        }
    }
    assert!(joined.0, "the witch auto-joined the raid (`Raider.aiStep`)");
    assert!(joined.1, "the ravager auto-joined the raid (`Raider.aiStep`)");

    // Both raiders are waited on together, each against its own summon
    // distance. The old loop waited on the witch first and measured the
    // ravager only afterwards. A random-walking witch can take 300+ ticks, and
    // in that time the ravager reached the village's section
    // (`Raid.isVillage` = `isCloseToVillage(pos, 1)`, `ServerLevel`),
    // where `PathfindToRaidGoal` stops applying, so its 6-block walk was
    // measured from a point it had already passed. Each raider need only be
    // six blocks closer than it was summoned, at some tick of the window.
    let starts = [(witch, "witch", witch_start), (ravager, "ravager", ravager_start)];
    let reached = std::cell::RefCell::new([false; 2]);
    c.until_server(&mut srv, "both raiders walk toward the village", 800, |s| {
        let mut reached = reached.borrow_mut();
        for (i, &(eid, _, start)) in starts.iter().enumerate() {
            let closer = s.entity_of(eid).is_some_and(|e| {
                let dx = e.pos.x - (center.x as f64 + 0.5);
                let dy = e.pos.y - center.y as f64;
                let dz = e.pos.z - (center.z as f64 + 0.5);
                (dx * dx + dy * dy + dz * dz).sqrt() < start - 6.0
            });
            reached[i] |= closer;
        }
        reached.iter().all(|&r| r)
    });
    for (i, &(_, kind, start)) in starts.iter().enumerate() {
        assert!(
            reached.borrow()[i],
            "the {kind} walked six blocks toward the village from its summon distance {start:.2}"
        );
    }
}

/// The paved 7x7-chunk arena the raid tests share. `forceload` keeps its chunks
/// entity-ticking whatever the player's distance, so a raider in it ticks (and
/// can despawn) with the player far away.
fn paved_arena(srv: &mut TestServer) {
    srv.cmd("forceload add -48 -48 48 48");
    srv.cmd("fill -47 199 -47 47 199 47 minecraft:bedrock");
    srv.cmd("fill -47 200 -47 47 200 47 minecraft:stone");
    srv.cmd("fill -47 201 -47 47 215 47 minecraft:air");
    srv.cmd("difficulty easy");
    srv.cmd(&format!("gamemode creative {N}"));
}

/// Move the only player 136 blocks west of the arena's raiders (at x 25): beyond
/// the 128-block `MobCategory` despawn distance, the `Mob.checkDespawn` hard
/// line (`Mob`).
fn move_player_far(srv: &mut TestServer) {
    srv.ensure_chunks(BlockPos::new(-110, 200, 0), 1);
    srv.tp(N, -110.5, 201.0, 0.5);
}

/// The raid of the walk test: the arena, a village at the origin, the raid omen
/// expired at (0,201,0) so a raid starts there, and wave 1 spawned. Returns the
/// server, the client and the raid id.
fn raid_in_arena() -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    // The 7x7-chunk paved arena: the summoned raiders stand at y 201 forty
    // blocks out, over generated void otherwise.
    paved_arena(&mut srv);
    make_village(&mut srv, BlockPos::new(0, 200, 0));

    let player = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        player,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, player);
    health::remove_effect(&mut srv.server, player, omen.id);
    let raid_id = srv
        .server
        .level(LevelId::OVERWORLD)
        .raids
        .as_ref()
        .expect("raids")
        .raids
        .keys()
        .copied()
        .next()
        .expect("raid created");

    // The 300-tick wave-1 cooldown, so the raid is active.
    let mut spawned = 0;
    for _ in 0..400 {
        spawned = srv
            .server
            .level(LevelId::OVERWORLD)
            .raids
            .as_ref()
            .expect("raids")
            .raids[&raid_id]
            .groups_spawned();
        if spawned >= 1 {
            break;
        }
        srv.tick();
    }
    assert!(spawned >= 1, "wave 1 spawned");
    (srv, c, raid_id)
}

/// `Raider.removeWhenFarAway` (`Raider`) and
/// `requiresCustomPersistence` (`Raider`): a raid witch with a
/// current raid is not despawned by distance, although no player is within
/// 128 blocks of it. The witch is in the raid (`getCurrentRaid`), so the raid
/// keeps it through the window.
#[test]
fn a_raid_witch_far_from_every_player_is_not_despawned() {
    let (mut srv, mut c, raid_id) = raid_in_arena();
    let witch = summon(&mut srv, "witch", 25.5, 201.0, 0.5);
    {
        let e = srv.server.entity_of_mut(witch).expect("witch");
        let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
        raids::raider_mut(mob).expect("witch raider state").can_join_raid = true;
    }
    srv.tick_until("the witch joins the raid", 400, |s| {
        s.entity_of(witch)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => raids::raider(m).and_then(|r| r.raid_id),
                _ => None,
            })
            == Some(raid_id)
    });
    move_player_far(&mut srv);
    srv.tick_n(200);
    c.sync(&mut srv, 2);
    let e = srv
        .server
        .entity_of(witch)
        .expect("the raid witch is still in the store");
    assert!(!e.removed, "a raid witch far from every player is not despawned");
    let in_raid = match &e.data {
        EntData::Mob(m) => raids::raider(m).and_then(|r| r.raid_id),
        _ => None,
    };
    assert_eq!(in_raid, Some(raid_id), "and it is still in the raid");
}

/// The same witch with no raid: `removeWhenFarAway` falls back to
/// `PatrollingMonster`'s rule (`!patrolling`, `PatrollingMonster`),
/// so beyond 128 blocks it is discarded by `Mob.checkDespawn`
/// (`Mob`).
#[test]
fn a_witch_far_from_every_player_despawns_outside_a_raid() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    paved_arena(&mut srv);
    let witch = summon(&mut srv, "witch", 25.5, 201.0, 0.5);
    move_player_far(&mut srv);
    srv.tick_until("the raidless witch far from every player despawns", 200, |s| {
        s.entity_of(witch).is_none_or(|e| e.removed)
    });
}

/// `Villager.customServerAiStep`'s raid cue (`Villager`): a
/// villager standing inside an active, unfinished raid's radius broadcasts
/// entity event 42 (`addParticlesAroundSelf(ParticleTypes.SPLASH)`,
/// `Villager`) on a 1-in-100 roll of its own stream.
#[test]
fn a_villager_in_a_village_splashes_when_a_raid_is_active() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    // A villager right next to the player, inside the raid's 96-block
    // `VALID_RAID_RADIUS_SQR` (`Raid`).
    let villager = summon(&mut srv, "villager", 2.0, 201.0, 0.0);
    c.sync(&mut srv, 2);

    // Without a raid the roll may still draw 0, but nothing is broadcast.
    let events = c.entity_events.len();
    srv.tick_n(400);
    c.sync(&mut srv, 4);
    assert!(
        !c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == villager && id == 42),
        "no raid, no splash: {:?}",
        &c.entity_events[events..]
    );

    // Absorb a raid omen at the village bell (the `BadOmen` → `RaidOmen`
    // path the other tests in this file drive).
    let eid = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, eid);
    assert!(
        srv.server.level(LevelId::OVERWORLD).raids.as_ref().is_some_and(|s| s.raids.len() == 1),
        "the raid exists"
    );

    // `Raid.tick` sets `active` from the center chunk; the splash roll then
    // fires within a few hundred villager ticks.
    let events = c.entity_events.len();
    let mut splashed = false;
    for _ in 0..1200 {
        // The packets only decode when the fake client steps, so each tick is
        // a tick + a client pass.
        c.sync(&mut srv, 1);
        if c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == villager && id == 42)
        {
            splashed = true;
            break;
        }
    }
    assert!(
        splashed,
        "the villager broadcasts entity event 42 while the raid is active"
    );
}

/// The splash roll is drawn only while the villager has AI: `isNoAi()` short-
/// circuits before `random.nextInt(100)` (`Villager`), so a no-AI
/// villager never splashes even inside an active raid.
#[test]
fn a_no_ai_villager_never_splashes() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 3);
    make_village(&mut srv, BlockPos::new(0, 200, 0));
    let villager = summon(
        &mut srv,
        "villager",
        2.0,
        201.0,
        0.0,
    );
    // `{NoAI:1b}` on a summoned villager.
    {
        let e = srv.server.entity_of_mut(villager).expect("villager");
        if let EntData::Mob(mob) = &mut e.data {
            mob.no_ai = true;
        }
    }
    let eid = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(0, 201, 0));
    raids::raid_omen_expired(&mut srv.server, eid);
    let events = c.entity_events.len();
    for _ in 0..1200 {
        c.sync(&mut srv, 1);
    }
    assert!(
        !c.entity_events[events..]
            .iter()
            .any(|&(e, id)| e == villager && id == 42),
        "a no-AI villager draws no splash roll"
    );
}
