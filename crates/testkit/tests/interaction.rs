//! `Interaction` (`Interaction`): the plugin-facing hitbox — its
//! `width`/`height`/`response` metadata, the `attack` / `interaction`
//! records and the NBT round trip.
//!
//! Vanilla anchors: `defineSynchedData`,
//! `skipAttackInteraction`, `interact`,
//! `readAdditionalSaveData`/`addAdditionalSaveData` and the
//! `PlayerAction` record.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;

const N: &str = "InteractBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn summon(srv: &mut TestServer, what: &str, x: f64, y: f64, z: f64) -> i32 {
    let (x, y, z) = (coord(x), coord(y), coord(z));
    let out = srv.cmd(&format!("summon {what} {x} {y} {z}"));
    assert!(out.contains("Summoned"), "summon {what} failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == format!("minecraft:{what}"))
        .map(|e| e.eid)
        .last()
        .unwrap_or_else(|| panic!("{what} missing after summon"))
}

fn state(srv: &TestServer, eid: i32) -> (f32, f32, bool, Option<i64>, Option<i64>) {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Interaction { width, height, response, attack, interaction }) => (
            *width,
            *height,
            *response,
            attack.map(|(_, t)| t),
            interaction.map(|(_, t)| t),
        ),
        _ => panic!("not an interaction"),
    }
}

/// NBT (`width`/`height`/`response`) is honoured, and the metadata carries
/// indices 8/9/10 exactly as vanilla defines them.
#[test]
fn interaction_metadata_and_nbt_round_trip() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(
        "summon minecraft:interaction 2.5 202 2.5 {width:2.0f,height:3.5f,response:1b}",
    );
    assert!(out.contains("Summoned"), "summon failed: {out}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Interaction { .. }))
        .map(|e| e.eid)
        .expect("interaction spawned");
    let e = srv.server.entity_of(eid).expect("interaction");
    let (width, height, response, _, _) = state(&srv, eid);
    assert!((width - 2.0).abs() < 1e-6 && (height - 3.5).abs() < 1e-6, "NBT size");
    assert!(response, "NBT response flag");
    let meta = e.full_meta();
    let at = |index: u8| {
        meta.iter()
            .find(|i| i.index == index)
            .map(|i| i.value.clone())
    };
    assert!(matches!(at(8), Some(EntityDataValue::Float(w)) if (w - width).abs() < 1e-6));
    assert!(matches!(at(9), Some(EntityDataValue::Float(h)) if (h - height).abs() < 1e-6));
    assert!(matches!(at(10), Some(EntityDataValue::Boolean(b)) if b == response));

    // The save/load round trip keeps the ids and the record slots.
    let tag = beichen_player::entity::nbt::entity_to_nbt(e);
    let reloaded = beichen_player::entity::nbt::entity_from_nbt(&tag);
    match reloaded {
        beichen_player::entity::nbt::EntityLoad::Live(l) => match &l.data {
            EntData::Interaction { width: w, height: h, response: r, attack, interaction } => {
                assert!((w - width).abs() < 1e-6, "{w} vs {width}");
                assert!((h - height).abs() < 1e-6);
                assert_eq!(*r, response);
                // A fresh interaction has no records.
                assert!(attack.is_none() && interaction.is_none());
            }
            _ => panic!("reloaded as another variant"),
        },
        _ => panic!("not live"),
    }
}

/// A right-click records `interaction = (uuid, gameTime)` and CONSUMEs;
/// an attack records `attack` and deals no damage (`hurtServer` false).
#[test]
fn interaction_records_interact_and_attack() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 3);
    let eid = summon(&mut srv, "interaction", 2.5, 201.0, 0.5);
    srv.tick_n(3);
    let (_, _, _, attack0, interact0) = state(&srv, eid);
    assert!(attack0.is_none() && interact0.is_none(), "fresh records");

    // Right-click (`Player.interactOn` → `Interaction.interact`).
    c.interact_entity(&mut srv, eid, 0);
    srv.tick_n(2);
    let (_, _, _, _, interact1) = state(&srv, eid);
    let interact1 = interact1.expect("the interact is recorded");
    let game_time = srv
        .server
        .level(srv.server.overworld().id)
        .world_ticks
        .game_time();
    assert!(
        (game_time - interact1).abs() <= 12,
        "the record is stamped with the level game time: {interact1} vs {game_time}"
    );
    let player_eid = srv.eid(N);
    assert_eq!(
        beichen_server::gameplay::interaction::last_interactor(&srv.server, eid),
        Some(player_eid),
        "`getTarget()` resolves the recording player"
    );

    // Attack: recorded, no damage.
    c.attack(&mut srv, eid);
    srv.tick_n(2);
    let (_, _, _, attack1, _) = state(&srv, eid);
    assert!(attack1.is_some(), "the attack is recorded");
    assert!(
        srv.server.entity_of(eid).is_some(),
        "the interaction takes no damage (`hurtServer` false)"
    );
    assert_eq!(
        beichen_server::gameplay::interaction::last_attacker(&srv.server, eid),
        Some(player_eid),
        "`getLastAttacker()` resolves the attacking player"
    );
}
