//! World-border packets and border damage are per LEVEL
//! (`PlayerList.addWorldborderListener`, `PlayerList`):
//! `broadcastAll(packet, to.dimension())`.
//!
//! Two halves:
//! * a `/worldborder` change reaches only the players of the level the border
//!   belongs to — the port broadcast every `ClientboundSetBorder*Packet`
//!   server-wide (`broadcast_raw`);
//! * the border's damage scan has no size threshold in vanilla
//!   (`LivingEntity.baseTick`'s `!isWithinBounds(boundingBox)` branch,
//!   `LivingEntity`); the port skipped it above 10000 blocks, so
//!   a big border never hurt anyone.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const A: &str = "BorderA";

fn boot_one() -> (TestServer, FakeClient) {
    // Exactly `advancements_wired.rs`'s boot order: platform, connect,
    // sync(3), tick the server until `has_client_loaded`.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    srv.wait_client_loaded(A);
    // A fresh survival body on full health: the staged playerdata can leave
    // the bot dead at 0 health (a previous test's save), and `hurtServer`
    // no-ops for a dead player.
    {
        let p = srv.player_mut(A);
        p.gamemode = beichen_player::GAMEMODE_SURVIVAL;
        p.health = 20.0;
        p.dead = false;
        p.waiting_for_respawn = false;
    }
    srv.tp(A, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    a.clear_journal();
    (srv, a)
}

fn boot() -> (TestServer, FakeClient) {
    boot_one()
}

/// A `/worldborder center` in the overworld reaches an overworld player and
/// not one standing in another dimension.
#[test]
fn a_worldborder_change_reaches_only_its_own_level() {
    let (mut srv, mut a) = boot();
    // The second viewer stands in the nether: `/execute in` moves the player
    // through the real dimension-change path, so their `Player.level` is the
    // nether's when the command below runs.
    let mut b = FakeClient::connect(&mut srv, "BorderB");
    srv.tp("BorderB", 0.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    srv.cmd("execute in minecraft:the_nether run tp BorderB 0.5 70.0 0.5");
    b.sync(&mut srv, 20);
    a.sync(&mut srv, 4);

    // The border packets are not client-decoded by the harness, so the
    // journal's decoded-packet ids are the observable: `SetBorderCenter` is
    // one id, and the counts of the two clients are independent journals.
    let (a_before, b_before) = (a.count(up::SetBorderCenter::ID), b.count(up::SetBorderCenter::ID));
    let out = srv.cmd("worldborder center 100 100");
    assert!(!out.contains("rror"), "worldborder center failed: {out}");
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    assert_eq!(
        a.count(up::SetBorderCenter::ID),
        a_before + 1,
        "the overworld viewer receives exactly one centre change"
    );
    assert_eq!(
        b.count(up::SetBorderCenter::ID),
        b_before,
        "the nether viewer receives none (`broadcastAll(packet, dimension)`)"
    );
}

/// A border wider than 10000 blocks still damages a player standing outside
/// it: vanilla has no size threshold (`LivingEntity`). The old
/// `size > 10000.0` guard skipped the whole scan, so a 20000-wide wall hurt
/// nobody.
///
/// The border is written straight into the level state rather than through
/// `/worldborder`: the command also re-clamps players into the new bounds,
/// which kills the fixture bot before the damage tick can be observed.
#[test]
fn a_player_outside_a_large_border_takes_border_damage() {
    let (mut srv, mut a) = boot_one();
    {
        let border = &mut srv.server.overworld_mut().border;
        // Centre 12000 blocks east, 20000 wide: the player at x = 0.5 is
        // 2000 blocks outside the west wall.
        border.set_center(12000.0, 0.5);
        border.set_size(20000.0);
    }
    assert!(
        srv.server.overworld().border.size > 10_000.0,
        "the fixture border is above the old skip threshold"
    );
    assert!(
        srv.server.overworld().border.distance_to(0.5, 0.5) < 0.0,
        "the fixture player stands outside the wall"
    );
    assert!(srv.player(A).has_client_loaded(), "the bot reached the play phase");
    assert!(!srv.player(A).dead, "the fixture bot is alive");

    let h0 = srv.health(A);
    assert_eq!(h0, 20.0, "the fixture starts at full health");
    assert!(
        srv.server.core.features.contains(beichen_server::features::Feature::WorldBorder),
        "the vanilla profile enables `world_border`"
    );
    // The border tick is a registered system, so ticking the server is enough.
    a.sync(&mut srv, 40);
    assert!(
        srv.health(A) < h0,
        "the player outside a >10000-block border takes border damage ({h0} -> {})",
        srv.health(A)
    );
}
