//! `LivingEntity.createItemStackToDrop` (`LivingEntity`) through
//! `drop_item_from_player`:
//! - the aimed velocity follows the thrower's facing: `yaw` 0
//!   throws along +z, `yaw` 90 along -x, and looking down (`pitch` 90) throws the
//!   item downward;
//! - the thrower is recorded only for `thrownFromHand`.
//!
//! The jitter comes from the thrower's RNG stream, so each velocity component is
//! bounded by the vanilla formula's terms rather than pinned to one value. This
//! is a geometric and flag regression guard, not an oracle comparison.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities::{drop_item_from_player, Prediction};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::item::Item;
use mc_protocol::item::ItemStack;

const N: &str = "ThrowBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn stone() -> ItemStack {
    ItemStack {
        item: Item::from_name("minecraft:stone").unwrap(),
        count: 1,
        patch: Default::default(),
    }
}

/// Throws one stone from the player at `yaw`/`pitch` and returns the item's eid.
fn throw(srv: &mut TestServer, thrown_from_hand: bool, yaw: f32, pitch: f32) -> i32 {
    let pid = srv.eid(N);
    if let Some(p) = srv.server.players.players.get_mut(&pid) {
        p.y_rot = yaw;
        p.x_rot = pitch;
    }
    drop_item_from_player(&mut srv.server, pid, stone(), false, thrown_from_hand, Prediction::Predicted)
        .expect("drop spawns an item")
}

#[test]
fn aimed_throw_follows_the_thrower_yaw() {
    let (mut srv, _c) = boot();
    // Yaw 0 faces +z: `z = cos(yaw)*cos(pitch)*0.3 + jitter`, `x = -sin(yaw)*...`.
    let eid = throw(&mut srv, false, 0.0, 0.0);
    let v = srv.server.entity_of(eid).unwrap().vel;
    assert!(v.z > 0.27 && v.z < 0.33, "forward z ~0.3, got {}", v.z);
    assert!(v.x.abs() <= 0.021, "sideways x ~0, got {}", v.x);
    assert!((0.0..=0.2).contains(&v.y), "level throw y in [0, 0.2], got {}", v.y);
    // Yaw 90 faces -x.
    let eid = throw(&mut srv, false, 90.0, 0.0);
    let v = srv.server.entity_of(eid).unwrap().vel;
    assert!(v.x < -0.27 && v.x > -0.33, "facing -x, got {}", v.x);
    assert!(v.z.abs() <= 0.021, "sideways z ~0, got {}", v.z);
}

#[test]
fn looking_down_throws_the_item_down() {
    let (mut srv, _c) = boot();
    // `y = -sin(pitch)*0.3 + 0.1 + jitter`, with `sin(90) = 1` gives [-0.3, -0.1].
    let eid = throw(&mut srv, false, 0.0, 90.0);
    let v = srv.server.entity_of(eid).unwrap().vel;
    assert!((-0.3 - 1e-6..=-0.1 + 1e-6).contains(&v.y), "pitch 90 y in [-0.3, -0.1], got {}", v.y);
}

#[test]
fn only_a_thrown_from_hand_drop_records_the_thrower() {
    let (mut srv, _c) = boot();
    let pid = srv.eid(N);
    let uuid = srv.server.players.players.get(&pid).unwrap().identity.uuid;
    let not_from_hand = throw(&mut srv, false, 0.0, 0.0);
    let from_hand = throw(&mut srv, true, 0.0, 0.0);
    let thrower_of = |eid: i32| match &srv.server.entity_of(eid).unwrap().data {
        EntData::Item { thrower, .. } => *thrower,
        _ => panic!("drop {eid} is not an item entity"),
    };
    assert_eq!(thrower_of(not_from_hand), None, "a non-hand drop has no thrower");
    assert_eq!(thrower_of(from_hand), Some(uuid), "a hand throw records the player");
}
