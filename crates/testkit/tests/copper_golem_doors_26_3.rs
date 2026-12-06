//! Copper golem `InteractWithDoor` (`CopperGolemAi`, `InteractWithDoor`): on its
//! walking path the door on the next node opens and is remembered; once the golem is past it, the
//! door closes.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::{Node, Path};
use mc_data::math::BlockPos;

const N: &str = "GolemDoorT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn golem_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:copper_golem")
        .map(|e| e.eid)
        .expect("copper golem")
}

fn door_open(srv: &TestServer, pos: BlockPos) -> bool {
    beichen_world::blocks::prop(srv.server.overworld().world.block_state(pos), "open") == Some("true")
}

/// Puts the golem on a walking path `(1,201,0) → (2,201,0) → …` with `advanced` nodes passed.
fn set_path(srv: &mut TestServer, eid: i32, len: i32, advanced: usize) {
    let nodes: Vec<Node> = (1..=len).map(|x| Node::new(x, 201, 0)).collect();
    let mut p = Path::new(nodes, BlockPos::new(len, 201, 0), false);
    for _ in 0..advanced {
        p.advance();
    }
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(eid).map(|e| &mut e.data) {
        m.ai.navigation.path = Some(p);
    }
}

fn move_golem(srv: &mut TestServer, eid: i32, x: f64) {
    if let Some(e) = srv.server.overworld_mut().entities.get_mut(eid) {
        e.pos.x = x;
    }
}

#[test]
fn the_golem_opens_the_door_on_its_path_and_closes_it_once_past() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // An oak door in the path at (2,201,0)/(2,202,0), shut.
    for (half, y) in [("lower", 201), ("upper", 202)] {
        let out = srv.cmd(&format!(
            "setblock 2 {y} 0 minecraft:oak_door[facing=east,half={half},hinge=left,open=false,powered=false]"
        ));
        assert!(!out.contains("Failed"), "door setblock: {out}");
    }
    let door = BlockPos::new(2, 201, 0);
    srv.cmd("summon minecraft:copper_golem 1.5 201.0 0.5 {}");
    let golem = golem_eid(&srv);
    // The golem stands before the door; the path's next node is the door cell.
    move_golem(&mut srv, golem, 1.5);
    set_path(&mut srv, golem, 5, 1);
    srv.tick();
    assert!(door_open(&srv, door), "the door on the next node opens (InteractWithDoor)");
    let remembered = match &srv.server.entity_of(golem).map(|e| &e.data) {
        Some(EntData::Mob(m)) => match &m.variant {
            MobVariant::CopperGolem { doors_to_close, .. } => doors_to_close.len(),
            _ => 0,
        },
        _ => 0,
    };
    assert_eq!(remembered, 1, "the opened door is remembered in DOORS_TO_CLOSE");

    // Past the door, three blocks on: the door closes and is forgotten.
    move_golem(&mut srv, golem, 4.5);
    set_path(&mut srv, golem, 6, 3);
    srv.tick();
    assert!(!door_open(&srv, door), "the passed door closes (closeDoorsThatIHaveOpenedOrPassedThrough)");
}
