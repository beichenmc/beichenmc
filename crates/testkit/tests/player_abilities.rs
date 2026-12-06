//! Flight claims (`ServerGamePacketListenerImpl.handlePlayerAbilities`): the claim sets
//! `flying = isFlying && mayfly` and nothing else. Vanilla does not disconnect on the claim; it kicks
//! `multiplayer.disconnect.flying` only from `tickPlayer`, after `getMaximumFlyingTicks` ticks
//! above ground. So a survival claim is refused without a kick, and a creative claim is kept.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "FlightClaimBot";

fn boot(gamemode: i32) -> (TestServer, FakeClient, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    let eid = srv.eid(N);
    srv.server.players.players.get_mut(&eid).expect("player").gamemode = gamemode;
    (srv, c, eid)
}

#[test]
fn survival_flight_claim_is_refused_without_a_kick() {
    let (mut srv, mut c, eid) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.send(sb::PlayerAbilities::ID, &sb::PlayerAbilities { is_flying: true });
    c.sync(&mut srv, 5);
    assert!(!c.saw::<wp::Disconnect>(), "a survival flight claim is not a kick (handlePlayerAbilities has none)");
    let p = srv.server.players.players.get(&eid).expect("player");
    assert!(!p.is_flying, "mayfly is false in survival, so the claim does not set flying");
}

#[test]
fn creative_flight_claim_is_kept_without_a_kick() {
    let (mut srv, mut c, eid) = boot(beichen_player::GAMEMODE_CREATIVE);
    c.send(sb::PlayerAbilities::ID, &sb::PlayerAbilities { is_flying: true });
    c.sync(&mut srv, 5);
    assert!(!c.saw::<wp::Disconnect>(), "a creative flight claim is allowed");
    let p = srv.server.players.players.get(&eid).expect("player");
    assert!(p.is_flying, "mayfly is true in creative, so flying follows the claim");
}
