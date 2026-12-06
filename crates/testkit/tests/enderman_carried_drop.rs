//! `Enderman.dropCustomDeathLoot` (`Enderman`): a killed enderman drops the block it carries,
//! rolled with a fake diamond axe enchanted by `minecraft:enderman_loot_drop` (silk touch 1). Grass under
//! silk touch drops itself, not dirt.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;

const N: &str = "EndCarry";

fn item_drop_names(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(drop_eid, _)| srv.server.entity_of(*drop_eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn carried_grass_drops_grass_with_silk_touch_when_the_enderman_dies() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // No natural endermen while the test runs: the damage selector below must hit ours.
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 8);

    let eid = srv.summon_plain("minecraft:enderman", 5.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let grass = Block::from_name("minecraft:grass_block").expect("grass block").default_state();
    let e = srv.server.entity_of_mut(eid).expect("enderman");
    match &mut e.data {
        EntData::Mob(m) => match &mut m.variant {
            MobVariant::Enderman { carried, .. } => *carried = Some(grass),
            _ => panic!("not an enderman"),
        },
        _ => panic!("not a mob"),
    }

    srv.cmd("damage @e[type=minecraft:enderman,limit=1] 1000");
    srv.tick_n(2);

    let alive = srv
        .server
        .entity_of(eid)
        .is_some_and(|e| matches!(&e.data, EntData::Mob(m) if !m.living.dead));
    assert!(!alive, "the enderman is dead");
    let drops = item_drop_names(&srv);
    assert_eq!(
        drops.iter().filter(|n| *n == "minecraft:grass_block").count(),
        1,
        "the carried grass drops itself under silk touch, got {drops:?}"
    );
    assert!(!drops.iter().any(|n| n == "minecraft:dirt"), "no dirt without the fake axe's silk touch");
}
