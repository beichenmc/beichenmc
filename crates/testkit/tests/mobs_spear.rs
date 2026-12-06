//! A zombie holding a spear charges: `SpearUseGoal` (`SpearUseGoal`)
//! starts the use inside its reach of the target, the mob use-item tick runs
//! `KineticWeapon.damageEntities` (`ItemStack`) with the 0.2 mob
//! factor, and the player is stabbed.
//!
//! The port's summon NBT does not carry `HandItems`, so the spear is written into
//! the zombie's main hand directly (as `advancements_triggers.rs` does for totems).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::ItemStack;

const P: &str = "SpearZombieP";

/// `(is_using_item, use_item_ticks)` of a mob's persisted AI body.
fn zombie_use_state(srv: &TestServer, eid: i32) -> (bool, i32) {
    let e = srv.server.entity_of(eid).expect("zombie");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    (mob.ai.state.is_using_item, mob.ai.state.use_item_ticks)
}

#[test]
fn zombie_with_a_spear_charges_and_hits_a_player() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Midnight, so the zombie does not burn in daylight during the fight.
    srv.cmd("time set 18000");
    let _p = FakeClient::connect(&mut srv, P);
    srv.tp(P, 0.5, 201.0, 0.5);
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    // `TestServer::summon` returns the eid the command created (the store
    // diff). "The first live zombie" would be an eid lottery: the staged
    // world spawns its own monster population (cave zombies at y ~ 24), so the
    // spear could land on a mob that never meets the player and the charge
    // would never start (a load-dependent flake under heavy CI load).
    // `{}` skips `finalizeSpawn`: a baby zombie or a chicken jockey moves and
    // hits differently from the adult this charge test measures.
    let zid = srv.summon("minecraft:zombie", 9.0, 201.0, 0.5, "{}");
    srv.tick_n(2);
    {
        let spear = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:iron_spear").expect("iron spear"),
            count: 1,
            patch: Default::default(),
        };
        let e = srv.server.entity_of_mut(zid).expect("zombie");
        let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
        mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND] = spear;
    }

    let h0 = srv.health(P);
    let mut used = false;
    let mut hit_while_charging = false;
    for _ in 0..400 {
        srv.tick();
        let using = zombie_use_state(&srv, zid).0;
        used |= using;
        if srv.health(P) < h0 {
            // The stab has to land while the kinetic use is armed: the spear
            // goal holds Move+Look, so `ZombieAttackGoal` cannot melee at the
            // same time and the only other damage source would be the charge.
            hit_while_charging = using;
            break;
        }
    }
    assert!(used, "the spear goal starts the charge (SpearUseGoal.tick → startUsingItem)");
    assert!(srv.health(P) < h0, "the charge stabs the player (KineticWeapon.damageEntities, actionFactor 0.2)");
    assert!(hit_while_charging, "the damage lands during the armed kinetic charge, not a melee");
    let e = srv.server.entity_of(zid).expect("zombie");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let spear = &mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND];
    assert_eq!(
        beichen_menu::damage(spear),
        0,
        "LivingEntity.stabAttack has no postHurtEnemy, so a mob's plain spear never wears"
    );
}
