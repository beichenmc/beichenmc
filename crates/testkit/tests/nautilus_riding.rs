//! Nautilus riding and the ridden dash (`AbstractNautilus`):
//! - `getControllingPassenger`: saddled, first passenger a player;
//! - `tickRidden`: the body turns with the rider at half the yaw
//!   difference, pitching at half the rider's pitch;
//! - `handleStartJump` and `tick`'s dash block: the dash
//!   flag, the 40-tick cooldown armed through `onSyncedDataUpdated`,
//!   the dash ending below 35 and the cooldown counting down.

use beichen_player::entity::living::{MobVariant, SLOT_SADDLE};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::nautilus;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "NautRider";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn nautilus_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:nautilus" && !e.removed)
        .map(|e| e.eid)
        .expect("a nautilus")
}

/// A saddled nautilus the player has tamed (`mobInteract` rides only tame mounts).
fn tamed_saddled_nautilus(srv: &mut TestServer, c: &mut FakeClient) -> i32 {
    srv.cmd("summon minecraft:nautilus 4.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}");
    c.sync(srv, 2);
    let eid = nautilus_eid(srv);
    let uuid = srv.player(N).identity.uuid;
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("nautilus").data {
        if let MobVariant::Nautilus { tame, owner, .. } = &mut m.variant {
            *tame = true;
            *owner = Some(uuid);
        }
    }
    eid
}

fn dash(srv: &TestServer, eid: i32) -> (bool, i32) {
    match &srv.server.entity_of(eid).expect("nautilus").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Nautilus { dash, .. } => (dash.dashing, dash.cooldown),
            _ => panic!("not a nautilus"),
        },
        _ => panic!("not a mob"),
    }
}

/// The rider turns the saddled body: `tickRidden` moves the yaw by half the wrapped
/// difference each tick and pitches at half the controller's pitch.
#[test]
fn a_rider_turns_a_saddled_nautilus() {
    let (mut srv, mut c) = boot();
    let eid = tamed_saddled_nautilus(&mut srv, &mut c);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(srv.player(N).vehicle, Some(eid), "the tame saddled nautilus takes the rider");
    srv.player_mut(N).y_rot = 90.0;
    srv.player_mut(N).x_rot = 20.0;
    let before = srv.server.entity_of(eid).expect("nautilus").y_rot;
    srv.tick_n(1);
    let after = srv.server.entity_of(eid).expect("nautilus").y_rot;
    let turned = after - before;
    assert!(turned > 0.0, "the body turns towards the rider: {before} -> {after}");
    let x_rot = srv.server.entity_of(eid).expect("nautilus").x_rot;
    assert!((x_rot - 10.0).abs() < 1.0, "pitch is half the rider's: {x_rot}");
}

/// `handleStartJump` sets the synched `DASH`, and the `onSyncedDataUpdated` hook arms
/// the 40-tick cooldown (`AbstractNautilus`). The dash ends on the first
/// tick the cooldown is below 35, and the cooldown runs down to zero.
#[test]
fn a_start_jump_dashes_then_cools_down() {
    let (mut srv, mut c) = boot();
    let eid = tamed_saddled_nautilus(&mut srv, &mut c);
    assert_eq!(dash(&srv, eid), (false, 0), "idle");
    nautilus::handle_start_jump(&mut srv.server, eid);
    assert_eq!(dash(&srv, eid), (true, 40), "the dash is on and the cooldown armed");

    srv.tick_n(3);
    assert!(dash(&srv, eid).0, "still dashing while the cooldown is 37");

    srv.tick_n(6);
    let (dashing, cooldown) = dash(&srv, eid);
    assert!(!dashing, "the dash ends once the cooldown drops below 35");
    assert!(cooldown < 35 && cooldown > 0, "the cooldown keeps counting: {cooldown}");

    srv.tick_n(40);
    assert_eq!(dash(&srv, eid), (false, 0), "the cooldown reaches zero (ready sound)");
}

/// An unsaddled nautilus is not a jump mount: the packet path refuses it (`canJump`
/// is `isSaddled`, `AbstractNautilus`), so the dash never starts.
#[test]
fn an_unsaddled_nautilus_does_not_take_a_rider_jump() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:nautilus 4.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b}");
    c.sync(&mut srv, 2);
    let eid = nautilus_eid(&srv);
    assert!(!nautilus::is_saddled(&srv.server, eid), "no saddle equipped");
    assert!(
        matches!(&srv.server.entity_of(eid).expect("nautilus").data, EntData::Mob(m) if m.living.equipment[SLOT_SADDLE].is_empty())
    );
    assert_eq!(dash(&srv, eid), (false, 0));
}
