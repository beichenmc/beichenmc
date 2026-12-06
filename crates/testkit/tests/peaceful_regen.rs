//! Player-age cadence, in-process: peaceful natural regeneration
//! (`ServerPlayer.tickRegeneration`, `ServerPlayer`) and the
//! infinite regeneration effect (`MobEffectInstance.tickServer`,
//! `MobEffectInstance`, keyed on the entity's own `tickCount`).
//!
//! Each step reads the player's `tickCount` before the server tick, which is the
//! value vanilla's doTick sees, and then checks the observed effect against it.
//! Any run of consecutive ages holds the same number of multiples of N, so the
//! counts below do not depend on where the player's age starts.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PeaceRegen";

#[test]
fn peaceful_regen_heals_and_feeds_on_the_players_own_age() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Damage on normal difficulty first. Food 5 / saturation 5 keeps the 60-tick
    // window below the food-18 slow-regen branch and the food-20 saturated branch
    // of `FoodData.tick`, so only the peaceful block moves health.
    srv.cmd(&format!("damage {N} 10 minecraft:generic"));
    c.sync(&mut srv, 4);
    srv.set_food(N, 5, 5.0);
    srv.cmd("difficulty peaceful");
    srv.cmd("gamerule natural_health_regeneration true");
    assert_eq!(srv.health(N), 10.0, "setup damage landed");

    for _ in 0..60 {
        let age = srv.player(N).tick_count;
        let hp0 = srv.health(N);
        let food0 = srv.food(N);
        let sat0 = srv.player(N).food_data.saturation_level;
        c.sync(&mut srv, 1);
        let hp1 = srv.health(N);
        let food1 = srv.food(N);
        let sat1 = srv.player(N).food_data.saturation_level;

        // ServerPlayer — heal 1.0 and saturation +1 at tickCount % 20 == 0.
        if age % 20 == 0 {
            assert_eq!(hp1, hp0 + 1.0, "heal at age {age}");
            assert_eq!(sat1, sat0 + 1.0, "saturation +1 at age {age}");
        } else {
            assert_eq!(hp1, hp0, "no heal at age {age}");
            assert_eq!(sat1, sat0, "no saturation at age {age}");
        }
        // ServerPlayer — food +1 at tickCount % 10 == 0 while food < 20.
        if age % 10 == 0 {
            assert_eq!(food1, food0 + 1, "food +1 at age {age}");
        } else {
            assert_eq!(food1, food0, "no food at age {age}");
        }
    }
    // 60 consecutive ages hold three multiples of 20 and six of 10.
    assert_eq!(srv.health(N), 13.0);
    assert_eq!(srv.food(N), 11);
}

#[test]
fn infinite_regeneration_cadence_follows_the_players_age() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Move the server clock off the player's age, so a global-tick cadence
    // would not line up with the player's first tick.
    srv.tick_n(7);
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `setup_platform` turns natural regeneration off, so only the effect heals.
    srv.cmd(&format!("damage {N} 10 minecraft:generic"));
    c.sync(&mut srv, 4);
    srv.cmd(&format!("effect give {N} regeneration infinite 0 true"));

    let mut heal_ages = Vec::new();
    for _ in 0..150 {
        let age = srv.player(N).tick_count;
        let hp0 = srv.health(N);
        c.sync(&mut srv, 1);
        let hp1 = srv.health(N);
        let healed = hp1 > hp0;
        // MobEffectInstance + RegenerationMobEffect interval 50 >> 0.
        assert_eq!(healed, age % 50 == 0, "age {age}: hp {hp0} -> {hp1}");
        if healed {
            assert_eq!(hp1, hp0 + 1.0, "regen heals 1.0 at age {age}");
            heal_ages.push(age);
        }
    }
    // 150 consecutive ages hold three multiples of 50.
    assert_eq!(heal_ages.len(), 3);
    assert_eq!(srv.health(N), 13.0);
}
