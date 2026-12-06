//! `AbstractNautilus.mobInteract` (`AbstractNautilus`): a tamed nautilus whose player holds an item that is not
//! food is still mounted; the ride check is not skipped by a held item (the port returned at the item branch).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "NautInter";

#[test]
fn a_tamed_saddled_nautilus_takes_its_rider_with_a_non_food_item_in_hand() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:nautilus 4.5 201.0 0.5 {Tags:[\"t\"],NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}");
    c.sync(&mut srv, 2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:nautilus" && !e.removed)
        .map(|e| e.eid)
        .expect("a nautilus");
    let uuid = srv.player(N).identity.uuid;
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("nautilus").data {
        if let MobVariant::Nautilus { tame, owner, .. } = &mut m.variant {
            *tame = true;
            *owner = Some(uuid);
        }
    }
    srv.give(N, "stick", 1);
    c.sync(&mut srv, 2);
    c.hold(&mut srv, "stick");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(
        srv.player(N).vehicle,
        Some(eid),
        "a non-food item does not stop the ride (AbstractNautilus)"
    );
}
