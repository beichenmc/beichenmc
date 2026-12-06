//! The baby branch of the fish feed (`Dolphin.mobInteract`, `Dolphin`):
//! - a baby that `canAgeUp` (`AgeableMob`: `isBaby && !isAgeLocked`) eats the fish
//!   (`itemStack.consume(1, player)`) and `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`
//!   (`Dolphin`); `getSpeedUpSecondsWhenFeeding(t)` is `t / 20 * 0.1F` truncated
//!   (`AgeableMob`), and `ageUp` adds `seconds * 20` ticks toward 0 and deposits the
//!   delta into `forcedAge` (`AgeableMob`);
//! - an age-locked baby cannot age up, so it takes the `else` branch and `setGotFish(true)`
//!   (`Dolphin`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use std::collections::HashSet;

const N: &str = "DolphinFeedT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("time set 6000");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Summon a dolphin with the given NBT (`Age`, `AgeLocked`) and return its eid.
fn summon_dolphin(srv: &mut TestServer, nbt: &str) -> i32 {
    let before: HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    srv.cmd(&format!("summon minecraft:dolphin 3.5 201.0 0.5 {nbt}"));
    srv.tick_n(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:dolphin")
        .map(|e| e.eid)
        .expect("dolphin after summon")
}

/// `(age, forced_age, got_fish)` of a dolphin.
fn state(srv: &TestServer, eid: i32) -> (i32, i32, bool) {
    match &srv.server.entity_of(eid).expect("entity").data {
        EntData::Mob(m) => {
            let got_fish = matches!(m.variant, MobVariant::Dolphin { got_fish: true, .. });
            (m.age, m.forced_age, got_fish)
        }
        _ => panic!("not a mob"),
    }
}

/// A baby eats the cod: the fish is consumed, and `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`
/// moves the age toward adulthood by `seconds * 20` ticks (`Dolphin`,
/// `AgeableMob`), the delta lands in `forcedAge`, and `gotFish` stays clear (the
/// `canAgeUp` branch never sets it). The baby ages on its own while the test sets up (`Age:-24000`
/// is `-23998` at the feed), so the speed-up is `(int)(1199 * 0.1F) = 119` s, 2380 ticks, and the
/// live age also moves by the few ticks the interact barrier runs.
#[test]
fn a_baby_dolphin_eats_the_fish_and_ages_up() {
    let (mut srv, mut c) = boot();
    let d = summon_dolphin(&mut srv, "{Age:-24000}");
    srv.give(N, "cod", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "cod");
    // Zero air keeps `DolphinSwimToTreasureGoal` from clearing a flag on the interact tick.
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(d).expect("dolphin").data {
        m.living.air_supply = 0;
    }
    let before = state(&srv, d).0;
    assert!(before < -23_900, "a baby still far from adult: {before}");
    c.interact_entity(&mut srv, d, 0);
    let (age, forced, got_fish) = state(&srv, d);
    assert_eq!(forced, 2380, "forcedAge takes ageUp(119 s): 119 * 20 ticks");
    let jump = age - before;
    assert!(
        (2380..=2420).contains(&jump),
        "the live age jumps by the speed-up plus a few barrier ticks: {jump}"
    );
    assert!(!got_fish, "the canAgeUp branch leaves gotFish clear");
    assert!(
        srv.player(N).inventory.main_hand().0.is_none(),
        "the single cod is consumed from the hand"
    );
}

/// An age-locked baby cannot age up (`canAgeUp` is false), so the fish is only an `else` feed:
/// `setGotFish(true)` and the fish is consumed; its age does not move.
#[test]
fn an_age_locked_baby_dolphin_takes_the_fish_as_a_fish() {
    let (mut srv, mut c) = boot();
    let d = summon_dolphin(&mut srv, "{Age:-24000,AgeLocked:1b,NoAI:1b}");
    srv.give(N, "cod", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "cod");
    c.interact_entity(&mut srv, d, 0);
    let (age, forced, got_fish) = state(&srv, d);
    assert_eq!(age, -24000, "an age-locked baby does not age");
    assert_eq!(forced, 0, "no forced-age delta");
    assert!(got_fish, "the else branch sets gotFish");
}
