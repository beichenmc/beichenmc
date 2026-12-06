//! Raiders and doors: a vindicator opens a closed wooden door inside an active
//! raid and breaks it on HARD, and does neither outside a raid.
//!
//! Vanilla anchors: `Vindicator.registerGoals` priorities 2/3 are
//! `VindicatorBreakDoorGoal` + `AbstractIllager.RaiderOpenDoorGoal`
//! (`Vindicator`); both gate on `Raider.hasActiveRaid()`
//! (`Vindicator`, `AbstractIllager`);
//! `Vindicator.customServerAiStep` sets
//! `navigation.setCanOpenDoors(level.isRaided(blockPosition()))`
//! and `ServerLevel.isRaided` is `getRaidAt(pos) != null`
//! (`ServerLevel`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_server::gameplay::raids;
use beichen_testkit::{coord, FakeClient, TestServer};
use beichen_world::LevelId;
use mc_data::math::BlockPos;
use mc_rules::effects::{MobEffect, MobEffectInstance};

const N: &str = "Doors";

/// A bell on the platform's stone is a claimed `minecraft:meeting` POI, i.e.
/// a village for `ServerLevel.isVillage` (`ServerLevel`).
fn make_village(srv: &mut TestServer, at: BlockPos) {
    srv.cmd(&format!("setblock {} {} {} minecraft:bell", at.x, at.y, at.z));
    let claimed = srv
        .server
        .level_mut(LevelId::OVERWORLD)
        .poi
        .take(|t| t.name == "minecraft:meeting", |_, _| true, at, 8);
    assert!(claimed.is_some(), "the bell POI is claimed");
}

/// One closed oak door at `(x, 201..202, z)`, the two halves a `/setblock`
/// pair would leave.
fn place_door(srv: &mut TestServer, x: i32, z: i32) {
    srv.cmd(&format!(
        "setblock {x} 201 {z} minecraft:oak_door[half=lower,facing=east,hinge=left,open=false,powered=false]"
    ));
    srv.cmd(&format!(
        "setblock {x} 202 {z} minecraft:oak_door[half=upper,facing=east,hinge=left,open=false,powered=false]"
    ));
}

fn door_open(srv: &mut TestServer, x: i32, z: i32) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(BlockPos::new(x, 201, z))
        .property("open")
        == Some("true")
}

fn door_present(srv: &mut TestServer, x: i32, z: i32) -> bool {
    srv.server
        .overworld()
        .world
        .block_state(BlockPos::new(x, 201, z))
        .block()
        .name()
        == "minecraft:oak_door"
}

/// `/summon` a vindicator on the platform and return its entity id.
fn summon_vindicator(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    // The plain form is deliberate: `Vindicator.finalizeSpawn` sets
    // `setCanOpenDoors(true)` (`Vindicator`), the flag the door
    // tests assert on.
    let before: Vec<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    let out = srv.cmd(&format!("summon minecraft:vindicator {x} 201 {z}"));
    assert!(out.contains("Summoned"), "summon failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:vindicator")
        .map(|e| e.eid)
        .expect("the vindicator is in the store")
}

fn can_open_doors(srv: &TestServer, eid: i32) -> bool {
    let e = srv.server.entity_of(eid).expect("vindicator");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob.ai.navigation.can_open_doors
}

/// Boot the platform, build a walled corridor with a closed door one block
/// east of the spawning cell, and connect the viewer.
///
/// The corridor runs along +x with stone walls at z = ±1 and the door at
/// x = 3, so a mob at x = 2 can only reach the village beyond it through the
/// door — the collision `DoorInteractGoal.canUse` needs
/// (`DoorInteractGoal`) and the only path.
fn boot(difficulty: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("difficulty normal");
    // `-14..14` in x with solid walls either side of the z = 0 lane.
    srv.cmd("fill -15 201 -1 15 203 -1 minecraft:stone");
    srv.cmd("fill -15 201 1 15 203 1 minecraft:stone");
    srv.cmd("fill -15 201 0 2 203 0 minecraft:air");
    srv.cmd("fill 4 201 0 15 203 0 minecraft:air");
    place_door(&mut srv, 3, 0);
    srv.cmd(&format!("difficulty {difficulty}"));
    srv.tick_n(4);
    (srv, c)
}

/// Start a raid centred on the village bell, with the dais far enough that the
/// vindicator under test is inside `isRaided`'s 96 blocks but is not itself a
/// spawned raider.
fn start_raid(srv: &mut TestServer, center: BlockPos) -> i32 {
    make_village(srv, center);
    let eid = srv.eid(N);
    let omen = MobEffect::from_name("minecraft:raid_omen").expect("raid_omen");
    health::apply_effect(
        &mut srv.server,
        eid,
        MobEffectInstance::with_details(omen, 600, 0, false, true, true),
    );
    srv.player_mut(N).raid_omen_position = Some(BlockPos::new(center.x, center.y + 1, center.z));
    raids::raid_omen_expired(&mut srv.server, eid);
    health::remove_effect(&mut srv.server, eid, omen.id);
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
    raid_id
}

/// `Vindicator.customServerAiStep` drives `setCanOpenDoors` from
/// `ServerLevel.isRaided(blockPosition())` (`Vindicator`): false
/// with no raid, true once an active raid's centre is within 96 blocks, and
/// false again once the raid is over.
///
/// The goal side of the behaviour (the door write, the 240-tick break) is
/// tested where it is cheapest — `mc-ai`'s
/// `raider_open_door_goal_needs_an_active_raid` and
/// `vindicator_break_door_goal_breaks_on_normal_and_hard_inside_a_raid` —
/// because the live chase depends on which target the selector happens to
/// pick.
#[test]
fn the_door_flag_follows_is_raided() {
    let (mut srv, _c) = boot("normal");
    let vindicator = summon_vindicator(&mut srv, 1.5, 0.5);
    srv.tick_n(4);
    assert!(
        !raids::is_raided(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(1, 201, 0)),
        "no raid yet"
    );
    assert!(
        !can_open_doors(&srv, vindicator),
        "no raid: setCanOpenDoors(false) (Vindicator)"
    );

    let raid_id = start_raid(&mut srv, BlockPos::new(-12, 200, 0));
    assert!(
        raids::is_raided(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(1, 201, 0)),
        "the vindicator stands inside the active raid (96-block radius, Raids)"
    );
    srv.tick_n(2);
    assert!(
        can_open_doors(&srv, vindicator),
        "in a raid: setCanOpenDoors(true)"
    );

    // `ServerLevel.isRaided` uses the same `Raids.getNearbyRaid(pos, 9216)`
    // window as `getRaidAt`, so a point 100 blocks out is outside it.
    assert!(
        !raids::is_raided(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(120, 201, 0)),
        "100 blocks from the centre is outside the 96-block radius"
    );
    // `Raid.stop` clears `active`, and `getNearbyRaid` only answers with an
    // active raid, so the flag follows the raid's end.
    {
        let mut raid = srv
            .server
            .level_mut(LevelId::OVERWORLD)
            .raids
            .as_mut()
            .expect("raids")
            .raids
            .remove(&raid_id)
            .expect("raid");
        raid.stop(&srv.server);
        srv.server
            .level_mut(LevelId::OVERWORLD)
            .raids
            .as_mut()
            .expect("raids")
            .raids
            .insert(raid_id, raid);
    }
    srv.tick_n(2);
    assert!(
        !can_open_doors(&srv, vindicator),
        "the raid is stopped, so isRaided is false again"
    );
}

/// Outside a raid neither goal runs: the door stays closed and intact even
/// with a target behind it.
#[test]
fn a_vindicator_outside_a_raid_leaves_the_door_shut() {
    let (mut srv, _c) = boot("hard");
    let vindicator = summon_vindicator(&mut srv, 1.5, 0.5);
    srv.cmd("summon minecraft:villager 6.5 201 0.5");
    for _ in 0..300 {
        srv.tick();
    }
    assert!(
        !can_open_doors(&srv, vindicator),
        "no raid: setCanOpenDoors(false) (Vindicator)"
    );
    assert!(!door_open(&mut srv, 3, 0), "the door is never opened");
    assert!(door_present(&mut srv, 3, 0), "nor broken (hasActiveRaid gate)");
}

