//! `Fox.FoxEatBerriesGoal` (`Fox`): a fox walks to a ripe sweet berry bush (age 2 or more) or a cave
//! vine with glow berries, waits 40 ticks, and picks it (`onReachedTarget`, mob griefing on).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "BerryBot";
const BUSH: (i32, i32, i32) = (6, 200, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // Creative: never alertable, so the fox is not frightened off (`FoxAlertableEntitiesSelector`).
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

fn block_at(srv: &TestServer, x: i32, y: i32, z: i32) -> (String, String) {
    let st = srv.server.overworld().world.block_state(mc_data::math::BlockPos::new(x, y, z));
    (st.block().name().to_string(), st.property("age").unwrap_or("").to_string())
}

/// The fox's main-hand item name, or `None` when the hand is empty.
fn fox_hand(srv: &TestServer) -> Option<String> {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:fox")
        .expect("a fox");
    let EntData::Mob(m) = &e.data else { panic!("the fox is a mob") };
    let stack = &m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
    (!stack.is_empty()).then(|| stack.item.name().to_string())
}

/// Sweet berries lying on the ground (item entities).
fn ground_berries(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:sweet_berries" => Some(stack.count),
            _ => None,
        })
        .sum()
}

#[test]
fn a_fox_walks_to_a_ripe_bush_and_picks_it() {
    let (mut srv, _c) = boot();
    srv.cmd(&format!("setblock {} {} {} minecraft:sweet_berry_bush[age=3]", BUSH.0, BUSH.1, BUSH.2));
    srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    // `FoxEatBerriesGoal.tick`: the 40-tick wait at the bush, then `pickSweetBerries` (age 3 gives one extra berry).
    let mut picked = false;
    for _ in 0..2000 {
        srv.tick();
        if block_at(&srv, BUSH.0, BUSH.1, BUSH.2).1 == "1" {
            picked = true;
            break;
        }
    }
    assert!(picked, "the fox picks the ripe bush within 2000 ticks");
    let (name, age) = block_at(&srv, BUSH.0, BUSH.1, BUSH.2);
    assert_eq!((name.as_str(), age.as_str()), ("minecraft:sweet_berry_bush", "1"), "the bush resets to age 1");
    // `count = 1 + nextInt(2) + 1` at age 3 (`Fox`): 2 or 3 berries. The empty hand takes one, the rest
    // drop at the bush.
    let in_hand = fox_hand(&srv).as_deref() == Some("minecraft:sweet_berries");
    let total = i32::from(in_hand) + ground_berries(&srv);
    assert!((2..=3).contains(&total), "2 or 3 berries at age 3 (in hand {in_hand}, total {total})");
}

#[test]
fn a_fox_picks_glow_berries_from_a_cave_vine() {
    let (mut srv, _c) = boot();
    // A vine hangs from a sturdy block above it: `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`). Without
    // it the placed vine is removed on its next tick (`GrowingPlantBlock.tick`, GrowingPlantBlock), and `setblock`
    // runs the shape update that schedules that tick.
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", BUSH.0, BUSH.1 + 2, BUSH.2));
    srv.cmd(&format!("setblock {} {} {} minecraft:cave_vines[berries=true]", BUSH.0, BUSH.1 + 1, BUSH.2));
    srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    // `CaveVines.use` (`CaveVines`): the glow berries come off the vine.
    let mut picked = false;
    for _ in 0..2000 {
        srv.tick();
        if srv
            .server
            .overworld()
            .world
            .block_state(mc_data::math::BlockPos::new(BUSH.0, BUSH.1 + 1, BUSH.2))
            .property("berries")
            == Some("false")
        {
            picked = true;
            break;
        }
    }
    assert!(picked, "the fox picks the glow berries within 2000 ticks");
}
