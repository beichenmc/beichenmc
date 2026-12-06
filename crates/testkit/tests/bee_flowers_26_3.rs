//! Bee flower goals (`Bee` BeePollinateGoal, BeeGoToKnownFlowerGoal,
//!  BeeGrowCropGoal, ValidateFlowerGoal):
//!
//! - a bee with no nectar pollinates a flower in reach; after more than 400 successful ticks it
//!   gains nectar when the goal stops (`Bee`);
//! - with no flower in reach it rolls a 20..60 tick cooldown before searching again;
//! - a saved flower that stops attracting bees is dropped (`ValidateFlowerGoal.start`);
//! - a bee with nectar and a valid hive grows the crop below it (`BeeGrowCropGoal`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.tick_n(2);
    srv
}

fn bee_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:bee")
        .map(|e| e.eid)
        .expect("bee")
}

/// `(has_nectar, flower_pos, flower_cooldown)` of the bee.
fn bee_state(srv: &TestServer, eid: i32) -> (bool, Option<BlockPos>, i32) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("bee");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    let MobVariant::Bee { has_nectar, flower_pos, flower_cooldown, .. } = &m.variant else { panic!("not a bee") };
    (*has_nectar, *flower_pos, *flower_cooldown)
}

fn set_flower(srv: &mut TestServer, eid: i32, pos: Option<BlockPos>) {
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Bee { flower_pos, .. } = &mut m.variant {
            *flower_pos = pos;
        }
    }
}

fn set_cooldown(srv: &mut TestServer, eid: i32, ticks: i32) {
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(eid).map(|e| &mut e.data) {
        if let MobVariant::Bee { flower_cooldown, .. } = &mut m.variant {
            *flower_cooldown = ticks;
        }
    }
}

/// A poppy within reach: the bee pollinates it and gains nectar once it has been there long enough.
#[test]
fn a_bee_pollinates_a_flower_in_reach_and_gains_nectar() {
    let mut srv = boot();
    let out = srv.cmd("setblock 3 201 0 minecraft:poppy");
    assert!(!out.contains("Failed"), "poppy setblock: {out}");
    srv.cmd("summon minecraft:bee 1.5 202.0 0.5 {Tags:[\"b\"]}");
    let bee = bee_eid(&srv);
    let flower = BlockPos::new(3, 201, 0);
    let mut seen_flower = false;
    for _ in 0..200 {
        srv.tick();
        seen_flower |= bee_state(&srv, bee).1 == Some(flower);
    }
    assert!(seen_flower, "the bee saves the poppy as its flower (BeePollinateGoal.canBeeUse)");
    assert!(!bee_state(&srv, bee).0, "no nectar before 400 successful pollinating ticks");
    for _ in 0..1000 {
        srv.tick();
        if bee_state(&srv, bee).0 {
            break;
        }
    }
    assert!(bee_state(&srv, bee).0, "after a long visit the bee has nectar (BeePollinateGoal.stop)");
}

/// No flower anywhere near: the bee rolls its flower-search cooldown and saves no flower.
#[test]
fn a_bee_with_no_flower_in_reach_rolls_a_search_cooldown() {
    let mut srv = boot();
    srv.cmd("summon minecraft:bee 1.5 202.0 0.5 {Tags:[\"b\"]}");
    let bee = bee_eid(&srv);
    let mut cooled = false;
    for _ in 0..30 {
        srv.tick();
        let (_, flower, cooldown) = bee_state(&srv, bee);
        assert_eq!(flower, None, "no flower is saved without one in reach");
        cooled |= (20..=60).contains(&cooldown);
    }
    assert!(cooled, "remainingCooldownBeforeLocatingNewFlower is rolled in 20..=60");
}

/// A saved flower that is no longer a flower (a stone block) is dropped within the validation cadence.
#[test]
fn a_saved_flower_that_stopped_attracting_bees_is_dropped() {
    let mut srv = boot();
    srv.cmd("setblock 6 201 0 minecraft:stone");
    srv.cmd("summon minecraft:bee 1.5 202.0 0.5 {Tags:[\"b\"],NoAI:0b}");
    let bee = bee_eid(&srv);
    set_flower(&mut srv, bee, Some(BlockPos::new(6, 201, 0)));
    srv.tick_n(45);
    assert_eq!(bee_state(&srv, bee).1, None, "ValidateFlowerGoal drops a stone 'flower'");
}

/// A bee with nectar and a valid hive grows the wheat below it (`BeeGrowCropGoal`).
#[test]
fn a_bee_with_nectar_grows_the_crop_below_it() {
    let mut srv = boot();
    let out = srv.cmd("setblock 1 200 0 minecraft:wheat[age=0]");
    assert!(!out.contains("Failed"), "wheat setblock: {out}");
    let out = srv.cmd("setblock 3 201 3 minecraft:beehive");
    assert!(!out.contains("Failed"), "hive setblock: {out}");
    srv.cmd("summon minecraft:bee 1.5 202.0 0.5 {Tags:[\"b\"],HasNectar:1b,hive_pos:[I;3,201,3]}");
    let bee = bee_eid(&srv);
    assert!(bee_state(&srv, bee).0, "the bee starts with nectar");
    let wheat = BlockPos::new(1, 200, 0);
    let mut grown = false;
    for _ in 0..600 {
        srv.tick();
        if beichen_world::blocks::prop(srv.server.overworld().world.block_state(wheat), "age") != Some("0") {
            grown = true;
            break;
        }
    }
    assert!(grown, "the bee grows the wheat under it while it has nectar and a valid hive");
}

/// `Bee.tick` runs `remainingCooldownBeforeLocatingNewFlower` down by one a tick (`Bee`). The pollinate goal
/// searches when the cooldown expires (`BeePollinateGoal.canBeeUse`), and with no flower in reach it rolls a new 20..60
/// cooldown on that same tick. So a cooldown of five counts down to one, then a new roll appears; without the countdown it
/// stays at five and never expires.
#[test]
fn a_flower_search_cooldown_runs_down_then_rerolls() {
    let mut srv = boot();
    srv.cmd("summon minecraft:bee 1.5 202.0 0.5 {Tags:[\"b\"]}");
    let bee = bee_eid(&srv);
    set_cooldown(&mut srv, bee, 5);
    let mut saw_one = false;
    let mut rerolled = false;
    for _ in 0..10 {
        srv.tick();
        let cooldown = bee_state(&srv, bee).2;
        saw_one |= cooldown == 1;
        rerolled |= saw_one && (20..=60).contains(&cooldown);
    }
    assert!(saw_one, "the flower search cooldown counts down to one (Bee)");
    assert!(rerolled, "at zero the pollinate goal rolls a new 20..60 cooldown (BeePollinateGoal.canBeeUse)");
}
