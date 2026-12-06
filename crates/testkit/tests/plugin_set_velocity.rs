//! Plugin `Player.setVelocity` (Paper `CraftPlayer.setVelocity`, `CraftPlayer`) reaches the
//! player and its viewers as a `ClientboundSetEntityMotionPacket`. Paper's call is `setDeltaMovement` plus
//! `hurtMarked = true`, which is vanilla `markHurt` → `syncVelocity` (`Entity`). The tracker
//! pass's velocity tail then sends the motion to the tracking players and to the player itself
//! (`ServerEntity`). A plugin's velocity that only set the server delta would send nothing.

use beichen_server::plugins::api::Api;
use beichen_server::plugins::ctx::PluginState;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use uuid::Uuid;

const ME: &str = "PvMe";
const WATCH: &str = "PvWatch";

/// Motions for `eid` that `client` received at or after its index `from` in the full packet list.
fn motions_since(client: &FakeClient, eid: i32, from: usize) -> Vec<(f64, f64, f64)> {
    client
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .skip(from)
        .filter(|p| p.id == eid)
        .map(|p| (p.movement.x, p.movement.y, p.movement.z))
        .collect()
}

/// Sets `want` on the player through `set` and checks the player and a viewer get the motion packet.
fn assert_velocity_reaches_player_and_viewers(set: impl FnOnce(&mut Api<'_>, i32, Uuid, Vec3)) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut me = FakeClient::connect(&mut srv, ME);
    let mut watch = FakeClient::connect(&mut srv, WATCH);
    srv.tp(ME, 0.5, 201.0, 0.5);
    srv.tp(WATCH, 2.5, 201.0, 0.5);
    me.sync(&mut srv, 6);
    watch.sync(&mut srv, 6);
    let eid = srv.eid(ME);
    let uuid = srv.player(ME).identity.uuid;
    let want = Vec3 { x: 0.25, y: 0.5, z: -0.75 };
    let from_me = me.all::<wp::SetEntityMotion>().len();
    let from_watch = watch.all::<wp::SetEntityMotion>().len();

    let store = srv.server.core.config.world_dir.join("testkit");
    let seed = srv.server.core.config.rng_seed;
    let mut plugin = PluginState::load(store, seed);
    {
        let mut api = Api::new(&mut srv.server, &mut plugin, "testkit");
        set(&mut api, eid, uuid, want);
    }
    // One tick: the velocity tail leaves on that tick's pass (`ServerEntity`), with the delta after the
    // tick's own physics, so the packet carries the set velocity shrunk by gravity and friction, not the exact input.
    me.sync(&mut srv, 1);
    watch.sync(&mut srv, 1);
    // Same sign pattern as the set velocity, and a y no larger than it (gravity only lowers it).
    let carries = |m: &(f64, f64, f64)| m.0 > 0.0 && m.1 > 0.0 && m.2 < 0.0 && m.1 <= want.y + 1e-6;
    let got_me = motions_since(&me, eid, from_me);
    let got_watch = motions_since(&watch, eid, from_watch);
    assert!(
        got_me.iter().any(carries),
        "the player got no SetEntityMotion carrying the plugin velocity {want:?}; got {got_me:?}"
    );
    assert!(
        got_watch.iter().any(carries),
        "the viewer got no SetEntityMotion carrying the plugin velocity {want:?}; got {got_watch:?}"
    );
}

#[test]
fn plugin_set_velocity_sends_the_motion_to_the_player_and_its_viewers() {
    assert_velocity_reaches_player_and_viewers(|api, _eid, uuid, want| api.set_velocity(uuid, want));
}

/// The generic `entity.set-velocity` on a player's entity id is the same `Player.setVelocity`: it must send the
/// motion to the player and its viewers too, not only set the server delta.
#[test]
fn plugin_generic_entity_set_velocity_on_a_player_sends_the_motion() {
    assert_velocity_reaches_player_and_viewers(|api, eid, _uuid, want| {
        assert!(api.set_entity_velocity(eid, want), "the player's entity id is known");
    });
}
