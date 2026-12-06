//! `Mob.doHurtTarget` (`Mob`) only calls `ItemStack.hurtEnemy`, which runs the item hook and never
//! damages the stack: the `hurtAndBreak` of `postHurtEnemy` belongs to the player attack path (`Player`).
//! A mob's melee weapon therefore keeps its durability, and so does the copy it drops on death.

use beichen_player::entity::living::SLOT_MAINHAND;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::health;
use beichen_server::gameplay::mobs::do_hurt_target;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "MobWeaponBot";

fn sword_damage(srv: &TestServer, zombie: i32) -> i32 {
    match srv.server.entity_of(zombie).map(|e| &e.data) {
        Some(EntData::Mob(m)) => beichen_menu::damage(&m.living.equipment[SLOT_MAINHAND]),
        _ => panic!("the zombie is gone"),
    }
}

#[test]
fn a_zombies_iron_sword_does_not_wear_when_it_hits_a_player() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    let player = srv.eid(N);
    // A drop chance above 1 keeps the dropped copy undamaged (`Mob.dropFromEquipment`'s preserve branch).
    let zombie = srv.summon(
        "minecraft:zombie",
        2.0,
        201.0,
        0.5,
        "{NoAI:1b,PersistenceRequired:1b,equipment:{mainhand:{id:\"minecraft:iron_sword\",count:1}},drop_chances:{mainhand:2.0f}}",
    );
    for hit in 0..5 {
        // Past the victim's 10-tick invulnerability so every swing lands.
        srv.tick_n(12);
        health::heal_player(&mut srv.server, player, 20.0);
        assert!(do_hurt_target(&mut srv.server, zombie, player), "hit {hit} lands on the survival player");
    }
    assert_eq!(sword_damage(&srv, zombie), 0, "Mob.doHurtTarget never damages the stack (hurtEnemy only)");

    srv.cmd("kill @e[type=minecraft:zombie]");
    srv.tick_n(2);
    let sword = mc_data::item::Item::from_name("minecraft:iron_sword").expect("iron_sword");
    let dropped: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item == sword => Some(beichen_menu::damage(stack)),
            _ => None,
        })
        .collect();
    assert_eq!(dropped, vec![0], "the death drop keeps full durability");
}

/// `LivingEntity.doHurtEquipment` and `Mob.aiStep`'s sun-burn wear both call `hurtAndBreak`, which skips a stack that
/// is not `isDamageableItem` (`ItemStack`): an unbreakable helmet on a mob takes no wear, and the plain
/// helmet on a second zombie wears by the full amount.
#[test]
fn an_unbreakable_mob_helmet_takes_no_wear() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    let plain = srv.summon(
        "minecraft:zombie",
        2.0,
        201.0,
        0.5,
        "{NoAI:1b,PersistenceRequired:1b,equipment:{head:{id:\"minecraft:iron_helmet\",count:1}}}",
    );
    let unbreakable = srv.summon(
        "minecraft:zombie",
        4.0,
        201.0,
        0.5,
        "{NoAI:1b,PersistenceRequired:1b,equipment:{head:{id:\"minecraft:iron_helmet\",count:1,components:{unbreakable:{}}}}}",
    );
    let helmet_damage = |srv: &TestServer, eid: i32| match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => {
            let stack = &m.living.equipment[beichen_player::entity::living::SLOT_HEAD];
            assert_eq!(stack.item.name(), "minecraft:iron_helmet", "the helmet is still worn");
            beichen_menu::damage(stack)
        }
        _ => panic!("the zombie is gone"),
    };
    for eid in [plain, unbreakable] {
        beichen_server::gameplay::mobs::hurt_mob_equipment(&mut srv.server, eid, beichen_player::entity::living::SLOT_HEAD, 5);
    }
    assert_eq!(helmet_damage(&srv, plain), 5, "control: the plain helmet takes the 5 points");
    assert_eq!(helmet_damage(&srv, unbreakable), 0, "the unbreakable helmet takes none");
}
