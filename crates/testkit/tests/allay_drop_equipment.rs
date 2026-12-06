//! `Allay.dropEquipment` (`Allay`): the held stack is `spawnAtLocation`'d and the slot
//! emptied, unless it carries `PREVENT_EQUIPMENT_DROP`. `LivingEntity.dropAllDeathLoot` calls
//! `dropEquipment` outside `shouldDropLoot` (`LivingEntity`), so the drop ignores
//! MOB_DROPS and the baby flag. The port used to roll the generic equipment chance instead (about
//! 8.5% for the held slot), so most held items were kept.

use beichen_player::entity::living::SLOT_MAINHAND;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health::mk_simple_source;
use beichen_server::gameplay::mobs::hurt_mob;
use beichen_testkit::TestServer;
use mc_protocol::item::ItemStack;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn allay(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:allay")
        .map(|e| e.eid)
        .expect("an allay")
}

fn held_diamond(srv: &mut TestServer, eid: i32) {
    let item = beichen_data_item("minecraft:diamond");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(m) = &mut e.data {
            m.living.equipment[SLOT_MAINHAND] = ItemStack { item, count: 1, patch: Default::default() };
        }
    }
}

fn beichen_data_item(name: &str) -> mc_data::item::Item {
    mc_data::item::Item::from_name(name).expect(name)
}

#[test]
fn an_allays_held_item_drops_at_its_feet_even_with_mob_drops_off() {
    let mut srv = boot();
    srv.cmd("gamerule mob_drops false");
    srv.cmd("summon minecraft:allay 0.5 201 2.5 {NoAI:1b}");
    srv.tick_n(2);
    let eid = allay(&srv);
    held_diamond(&mut srv, eid);

    // A kill with no player (no `PLAYER_KILLED` roll, `dropCustomDeathLoot`'s chance branch is
    // off), so the only diamond can come from `Allay.dropEquipment`.
    hurt_mob(&mut srv.server, eid, &mk_simple_source("minecraft:generic"), 1000.0, None);

    let held = match &srv.server.entity_of(eid).expect("allay").data {
        EntData::Mob(m) => m.living.equipment[SLOT_MAINHAND].is_empty(),
        _ => panic!("the allay is a mob"),
    };
    assert!(held, "Allay.dropEquipment empties the held slot");

    let diamonds: Vec<(f64, f64, i32)> = srv
        .item_entities()
        .into_iter()
        .filter_map(|(eid, _)| match &srv.server.entity_of(eid)?.data {
            EntData::Item { stack, pickup_delay, .. } if stack.item.name() == "minecraft:diamond" => {
                let p = srv.server.entity_of(eid)?.pos;
                Some((p.x, p.z, *pickup_delay))
            }
            _ => None,
        })
        .collect();
    assert_eq!(diamonds.len(), 1, "the held diamond drops once: {diamonds:?}");
    let (x, z, pickup) = diamonds[0];
    assert!((x - 0.5).abs() < 1e-6 && (z - 2.5).abs() < 1e-6, "the diamond drops at the allay's feet, exactly: {x}, {z}");
    assert_eq!(pickup, 10, "spawnAtLocation sets the default pickup delay (ItemEntity)");
}
