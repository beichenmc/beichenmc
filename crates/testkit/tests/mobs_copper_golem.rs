//! Copper golem weathering (port of `CopperGolem`).
//!
//! - `CopperGolem.updateWeathering` (`CopperGolem`): the
//!   `next_weather_age` timer (`-1` = unarmed, rolls 504000..=552000) advances
//!   the weather state one step when the game time passes it and re-rolls for
//!   the next step (pinned to 0 at full oxidation).
//! - `CopperGolem.mobInteract`: honeycomb waxes (`-2`), an axe
//!   unwaxes (`-1`) and steps one oxidation level back.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CopperT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn golem(srv: &TestServer) -> (i32, u8, i64) {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:copper_golem" && !e.removed)
        .map(|e| match &e.data {
            EntData::Mob(m) => match m.variant {
                MobVariant::CopperGolem { weather_state, next_weathering_tick, .. } => {
                    (e.eid, weather_state, next_weathering_tick)
                }
                _ => panic!("wrong variant"),
            },
            _ => panic!("not a mob"),
        })
        .expect("copper golem")
}

/// A due timer advances the oxidation and re-rolls the next window.
#[test]
fn copper_golem_oxidizes_when_the_timer_is_due() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        r#"summon minecraft:copper_golem 6.5 201.0 0.5 {Tags:["t"],next_weather_age:1,weather_state:"unaffected"}"#,
    );
    assert!(out.contains("Summoned"), "copper golem summon: {out}");
    c.sync(&mut srv, 2);
    let (_, state, next) = golem(&srv);
    assert_eq!(state, 1, "the due timer advanced the oxidation to EXPOSED");
    assert!(
        (504000..=552000 + 552000).contains(&next),
        "the next weathering window was re-rolled (next: {next})"
    );
    // A waxed golem (`-2`) never advances.
    let eid = golem(&srv).0;
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Mob(mob) = &mut e.data {
            if let MobVariant::CopperGolem { next_weathering_tick, .. } = &mut mob.variant {
                *next_weathering_tick = -2;
            }
        }
    }
    let before = golem(&srv).1;
    for _ in 0..40 {
        srv.tick();
    }
    assert_eq!(golem(&srv).1, before, "a waxed golem does not oxidize");
}

/// Honeycomb waxes the golem; an axe unwaxes and steps the oxidation back.
#[test]
fn honeycomb_axes_interactions() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        r#"summon minecraft:copper_golem 2.5 201.0 0.5 {Tags:["t"],next_weather_age:-1,weather_state:"exposed"}"#,
    );
    assert!(out.contains("Summoned"), "copper golem summon: {out}");
    let eid = golem(&srv).0;
    c.sync(&mut srv, 2);

    srv.give(N, "honeycomb", 1);
    c.hold(&mut srv, "honeycomb");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    let (_, _, next) = golem(&srv);
    assert_eq!(next, -2, "honeycomb waxed the golem");
    assert_eq!(srv.count_item(N, "honeycomb"), 0, "the honeycomb was used");

    srv.give(N, "iron_axe", 1);
    c.hold(&mut srv, "iron_axe");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    // A waxed golem is only unwaxed (`CopperGolem`).
    let (_, state, next) = golem(&srv);
    assert_eq!(state, 1, "unwaxing alone does not step the oxidation back");
    assert!(
        next == -1 || (504000..=552000).contains(&next),
        "the golem is no longer waxed (next: {next})"
    );
    // The second scrape steps the oxidation back.
    c.interact_entity(&mut srv, eid, 0);
    let (_, state, next) = golem(&srv);
    assert_eq!(state, 0, "the second scrape stepped the oxidation back");
    assert!(
        next == -1 || (504000..=552000).contains(&next),
        "the weathering window is live again (next: {next})"
    );
    // The axe is not consumed (it takes durability in vanilla).
    assert_eq!(srv.count_item(N, "iron_axe"), 1, "the axe survives the scrape");
}
