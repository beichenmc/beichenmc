//! Hoglin/zoglin knockback on a mob target (port of `HoglinBase.throwTarget`,
//! `HoglinBase`).
//!
//! `target.push(...)` sets `needsSync`, and `HoglinBase` then sets
//! `target.syncVelocity = true` (`HoglinBase`). For a mob target that
//! is the mob `hurt_marked` flag, which the next mob tick turns into a motion
//! packet.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "HogT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} (tag {tag:?}) missing"))
}

/// `HoglinBase.throwTarget` (`HoglinBase`) runs for an adult
/// zoglin's blocked hit (`Zoglin.blockedByItem`, `Zoglin`). The
/// cow takes the knockback, so its mob `hurt_marked` flag must be set.
#[test]
fn adult_zoglin_throw_syncs_mob_velocity() {
    let (mut srv, _c) = boot();
    let z = srv.cmd(r#"summon minecraft:zoglin 6.5 201.0 0.5 {Tags:["z"],NoAI:1b}"#);
    assert!(z.contains("Summoned"), "zoglin summon: {z}");
    let zoglin = find(&srv, "minecraft:zoglin", "z");
    let cow_out = srv.cmd(r#"summon minecraft:cow 3.5 201.0 0.5 {Tags:["c"],NoAI:1b}"#);
    assert!(cow_out.contains("Summoned"), "cow summon: {cow_out}");
    let cow = find(&srv, "minecraft:cow", "c");

    beichen_server::gameplay::mobs::hoglin::blocked_by_item_throw(&mut srv.server, zoglin, cow);

    let flagged = match srv.server.entity_of(cow).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.ai.state.hurt_marked,
        _ => false,
    };
    assert!(flagged, "the thrown mob target's hurt_marked flag is not set");
}
