//! Villager panic + the village golem (`VillagerPanicTrigger`,
//! `Villager.spawnGolemIfNeeded` `Villager`, `GolemSensor`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Vill";

fn villagers(srv: &TestServer) -> Vec<(i32, bool, i64, f64, f64)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| {
            let EntData::Mob(mob) = &e.data else { return None };
            if mob.type_name() != "minecraft:villager" {
                return None;
            }
            let MobVariant::Villager { sleeping, last_slept, .. } = &mob.variant else {
                return None;
            };
            Some((e.eid, *sleeping, *last_slept, e.pos.x, e.pos.z))
        })
        .collect()
}

fn first_villager(srv: &TestServer) -> i32 {
    villagers(srv).first().map(|v| v.0).expect("villager live")
}

fn activity(srv: &TestServer, eid: i32) -> Option<mc_ai::brain::Activity> {
    let e = srv.server.entity_of(eid).expect("villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob.ai.brain.as_ref().and_then(|b| b.get_active_non_core_activity())
}

fn zombie_summon(srv: &mut TestServer, x: i32, z: i32) {
    let out = srv.cmd(&format!("summon minecraft:zombie {x} 201 {z} {{}}"));
    assert!(out.contains("Summoned"), "zombie summon failed: {out}");
}

fn villager_summon(srv: &mut TestServer, x: i32, z: i32) {
    let out = srv.cmd(&format!(
        "summon minecraft:villager {x} 201 {z} {{VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
    ));
    assert!(out.contains("Summoned"), "villager summon failed: {out}");
}

fn bed(srv: &mut TestServer, x: i32) {
    srv.cmd(&format!("setblock {x} 201 0 minecraft:red_bed[part=head,facing=south]"));
    srv.cmd(&format!("setblock {x} 201 -1 minecraft:red_bed[part=foot,facing=south]"));
}

/// A dry 9x9 island in water: `x` in `0..=8`, `z` in `-1..=7`, on the platform.
///
/// Walkers never path through water, and both flee and stroll targets reject it:
/// `LandRandomPos.getPosAway` and `LandRandomPos.getPos` end in `movePosUpOutOfSolid`
/// (`LandRandomPos`), which fails on `GoalUtils.isWater`
/// (`GoalUtils`). The villagers therefore stay on the island, and its
/// 9-block width keeps all three inside the golem check's 10-block box
/// (`Villager`). Stone walls did not hold them: fleeing villagers
/// crossed two- and three-high walls and a roof in testing.
fn island(srv: &mut TestServer) {
    srv.cmd("fill -15 201 -15 15 201 15 minecraft:water");
    srv.cmd("fill 0 201 -1 8 201 7 minecraft:air");
}

/// A `NoAI` zombie. `Mob` clears `isEffectiveAi` for `NoAI`, so it
/// never chases or hits (`LivingEntity`). `VillagerHostilesSensor`
/// still reads it as a hostile, since it checks type and distance only
/// (`VillagerHostilesSensor`). From `(4, 4)` every island cell is within
/// the sensor's 8-block radius.
fn frozen_zombie_summon(srv: &mut TestServer, x: i32, z: i32) {
    let out = srv.cmd(&format!("summon minecraft:zombie {x} 201 {z} {{NoAI:1b}}"));
    assert!(out.contains("Summoned"), "zombie summon failed: {out}");
}

#[test]
fn villager_panics_and_flees_a_zombie() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    villager_summon(&mut srv, 0, 6);
    srv.tick_n(5);
    let eid = first_villager(&srv);
    let before = srv.server.entity_of(eid).map(|e| (e.pos.x, e.pos.z)).unwrap();
    assert_ne!(
        activity(&srv, eid),
        Some(mc_ai::brain::Activity::Panic),
        "no panic without danger"
    );

    // A zombie within the `VillagerHostilesSensor` radius (8).
    zombie_summon(&mut srv, 2, 6);
    // The sensor scans every 20 ticks; the panic trigger runs in CORE.
    srv.tick_n(40);
    assert_eq!(
        activity(&srv, eid),
        Some(mc_ai::brain::Activity::Panic),
        "a zombie in range must activate the PANIC activity"
    );
    srv.tick_n(60);
    let after = srv.server.entity_of(eid).map(|e| (e.pos.x, e.pos.z)).unwrap();
    let moved = (after.0 - before.0).abs() + (after.1 - before.1).abs();
    assert!(moved > 1.0, "the villager must flee (moved {moved:.2})");
}

#[test]
fn three_panicking_villagers_spawn_an_iron_golem() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    island(&mut srv);
    // Three beds and three villagers: everyone claims a bed and sleeps at
    // night, which is `wantsToSpawnGolem`'s `LAST_SLEPT` requirement
    // (`Villager`).
    for x in [2, 4, 6] {
        bed(&mut srv, x);
    }
    for x in [2, 4, 6] {
        villager_summon(&mut srv, x, 3);
    }
    srv.cmd("time set 13000");
    srv.tick_n(300);
    let sleeping = villagers(&srv).iter().filter(|v| v.1).count();
    assert_eq!(sleeping, 3, "all three villagers sleep first");
    assert!(villagers(&srv).iter().all(|v| v.2 > 0), "LAST_SLEPT stamped");

    // Morning: three panicking villagers agree on a golem (needed = 3,
    // `VillagerPanicTrigger`), and the check runs on the
    // `timestamp % 100 == 0` cadence in the panicking villager's tick
    // (`VillagerPanicTrigger`).
    srv.cmd("time set 6000");
    srv.tick_n(40);
    // Start the window on that cadence: a 100-tick window holds exactly one check,
    // at its last tick. Otherwise the phase inherited from the join and setup
    // decides whether a panic is still active at a check.
    srv.tick_until("game time on the 100-tick cadence", 100, |s| {
        s.overworld().world_ticks.game_time().rem_euclid(100) == 0
    });
    // The zombie is summoned at the window start, so every villager has sensed it
    // (scan rate 20) well before the check at the window end. The island keeps all
    // three inside the check's box, and the frozen zombie cannot hurt them.
    frozen_zombie_summon(&mut srv, 4, 4);
    srv.tick_n(100);
    let golems = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:iron_golem"))
        .count();
    assert_eq!(
        golems,
        1,
        "the village must spawn exactly one iron golem (villagers: {:?})",
        villagers(&srv)
    );
}
