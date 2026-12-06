//! A piglin holding a spear: `PiglinAi.initFightActivity` (`PiglinAi`)
//! runs `SpearApproach` → `SpearAttack` → `SpearRetreat`, so an aggressive
//! piglin arms the kinetic weapon, closes on the player and stabs it
//! (`KineticWeapon.damageEntities`, mob `actionFactor` 0.2).
//!
//! The overworld zombification counter (`AbstractPiglin`, 300 ticks)
//! bounds the test window: the whole fight has to happen well inside it.

use beichen_player::entity::living::SLOT_MAINHAND;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::ItemStack;

const P: &str = "PiglinSpearT";

/// The freshly summoned mob of `kind` (see `mobs_piglin.rs`'s `summon_nbt`).
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{IsBabyb}` skips `finalizeSpawn` (`SummonCommand`): no
    // baby roll, and the piglin is aggressive toward an unarmored player.
    srv.summon(kind, x, y, z, "{IsBaby:0b}")
}

fn use_state(srv: &TestServer, eid: i32) -> (bool, i32) {
    let e = srv.server.entity_of(eid).expect("piglin");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    (mob.ai.state.is_using_item, mob.ai.state.use_item_ticks)
}

fn give_spear(srv: &mut TestServer, eid: i32) {
    let spear = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:iron_spear").expect("iron spear"),
        count: 1,
        patch: Default::default(),
    };
    let e = srv.server.entity_of_mut(eid).expect("piglin");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    mob.living.equipment[SLOT_MAINHAND] = spear;
}

#[test]
fn piglin_with_a_spear_charges_the_player() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Midnight: the 300-tick overworld zombification still runs, but the
    // fight is short; night keeps the player-vs-mob visibility unchanged.
    srv.cmd("time set 18000");
    let _p = FakeClient::connect(&mut srv, P);
    srv.tp(P, 0.5, 201.0, 0.5);
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    // 6.5 blocks out: inside `SpearApproach`'s 10.0 approach radius, so the
    // first evaluation already hands over to `SpearAttack` (CHARGING).
    let piglin = summon(&mut srv, "piglin", 7.0, 201.0, 0.5);
    give_spear(&mut srv, piglin);

    let h0 = srv.health(P);
    let mut armed = false;
    let mut hit_while_charging = false;
    for _ in 0..280 {
        srv.tick();
        let (using, _ticks) = use_state(&srv, piglin);
        if using {
            armed = true;
        }
        if srv.health(P) < h0 {
            // The kinetic pass is the only damage source while the use is
            // armed (`MeleeAttack` refuses a held KINETIC_WEAPON for a piglin,
            // `Piglin`).
            hit_while_charging = using;
            break;
        }
    }
    assert!(
        armed,
        "the spear behaviors arm the kinetic weapon (SpearAttack.start → startUsingItem(MAIN_HAND))"
    );
    assert!(
        hit_while_charging,
        "the charging piglin stabs the player (KineticWeapon.damageEntities, actionFactor 0.2)"
    );
}

#[test]
fn piglin_without_a_spear_never_arms_one() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("time set 18000");
    let _p = FakeClient::connect(&mut srv, P);
    srv.tp(P, 0.5, 201.0, 0.5);
    srv.player_mut(P).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);

    // No spear: `ableToAttack` is false in all three behaviors, so the melee
    // `MeleeAttack` lands instead and no use-item state appears.
    let piglin = summon(&mut srv, "piglin", 7.0, 201.0, 0.5);
    let h0 = srv.health(P);
    let mut ever_using = false;
    for _ in 0..280 {
        srv.tick();
        if use_state(&srv, piglin).0 {
            ever_using = true;
        }
        if srv.health(P) < h0 {
            break;
        }
    }
    assert!(!ever_using, "a piglin with no kinetic weapon never starts an item use");
}
