//! P1 (webfreeze): cobweb placement + stale-anchor move validation.
//!
//! Root cause (ServerGamePacketListenerImpl parity): both
//! move-validation anchors (`first_good`/`last_good`) must re-snap to the
//! authoritative position at the start of every tick (`resetPosition`,
//! ) and every teleport must clamp to world bounds. A stale
//! `last_good` (e.g. after a teleport/RCON move the per-tick path never
//! re-snapped) makes the next legit move claim a huge/NaN delta, which the
//! old code fed straight into `mc_physics::collide` — whose block scan
//! costs the swept volume — and into `sneak_backoff`'s 0.05-step probe
//! loop: one tick burns seconds/volume and the client times out.

use beichen_testkit::{FakeClient, TestServer};
use beichen_server::level::LevelId;
use mc_data::math::{BlockPos, Vec3};

#[test]
fn place_cobweb_roundtrip() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WebA");
    srv.tp("WebA", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.give("WebA", "cobweb", 8);
    c.sync(&mut srv, 5);
    assert_eq!(c.inv_count("cobweb"), 8, "give didn't land");
    c.hold(&mut srv, "cobweb");

    // Place on top of the stone floor at (2,200,0) → (2,201,0).
    let base = BlockPos::new(2, 200, 0);
    c.place(&mut srv, base, 1);
    c.sync(&mut srv, 5);
    let dst = BlockPos::new(2, 201, 0);
    assert_eq!(srv.block_name(dst), "minecraft:cobweb", "server view");
    assert_eq!(
        c.block_at(dst),
        Some("minecraft:cobweb"),
        "client block mirror"
    );
    assert_eq!(srv.count_item("WebA", "cobweb"), 7);
}

#[test]
fn teleport_clamps_to_world_bounds() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WebB");
    srv.tp("WebB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Extreme server-side teleport coords must clamp (vanilla
    // clampHorizontal/clampVertical), never poison the move-validation
    // anchors with out-of-world values. (`/tp` itself refuses them with
    // `commands.teleport.invalidPosition`, TeleportCommand.)
    let eid = srv.eid("WebB");
    srv.server.teleport_player(eid, LevelId::OVERWORLD, Vec3::new(1.0e9, 0.0, -1.0e9), 0.0, 0.0);
    c.sync(&mut srv, 8);
    let p = srv.player("WebB").pos;
    assert_eq!(p.x, 3.0e7, "x unclamped: {p:?}");
    assert_eq!(p.z, -3.0e7, "z unclamped: {p:?}");
    assert!(p.x.is_finite() && p.y.is_finite() && p.z.is_finite());
    let q = srv.player("WebB");
    assert_eq!(q.first_good, q.pos, "first_good must re-snap on teleport");
    assert_eq!(q.last_good, q.pos, "last_good must re-snap on teleport");
}

#[test]
fn stale_anchor_sneak_move_does_not_wedge() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "WebC");
    srv.tp("WebC", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // Simulate the pre-fix wedge input: `last_good` gone stale across a
    // teleport (1e6 m away) while `first_good` is current, then a sneaking
    // move. Pre-fix this fed a 1e6-wide swept box into `collide` (scan cost
    // = volume) plus a 20M-iteration `sneak_backoff` probe loop — the tick
    // never finished. Post-fix the sim delta clamps to the per-tick budget
    // and the move is rejected back to the pre-move position, fast.
    {
        let p = srv.player_mut("WebC");
        let cur = p.pos;
        p.first_good = cur;
        p.last_good = Vec3::new(cur.x + 1.0e6, cur.y, cur.z);
    }
    c.input(&mut srv, false, true); // sneaking → sneak_backoff path
    let start = srv.player("WebC").pos;
    // Small honest steps; each sync must return promptly (the old code hung
    // here — the test harness would hit its 15 s guard and fail).
    for i in 0..10 {
        let t = 0.5 + i as f64 * 0.05;
        c.move_to(&mut srv, t, 201.0, 0.5, true);
    }
    let p = srv.player("WebC");
    assert!(
        p.pos.x.is_finite() && p.pos.y.is_finite() && p.pos.z.is_finite(),
        "non-finite pos after stale-anchor moves: {:?}",
        p.pos
    );
    assert!(
        (p.pos.x - start.x).abs() < 101.0 && (p.pos.z - start.z).abs() < 101.0,
        "player flung by stale anchor: {:?} vs {start:?}",
        p.pos
    );
    // Server still responsive: anchors re-snapped by the per-tick reset.
    let q = srv.player("WebC");
    assert_eq!(q.last_good, q.pos, "last_good must re-snap every tick");
}
