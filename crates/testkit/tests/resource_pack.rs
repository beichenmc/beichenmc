//! Server resource pack: the configuration-phase push (`ServerResourcePackConfigurationTask`,
//! `ServerConfigurationPacketListenerImpl.handleResourcePackResponse`) and the play-phase decline
//! check (`ServerCommonPacketListenerImpl.handleResourcePackResponse`, `ServerCommonPacketListenerImpl`).
//! Vanilla kicks a client only for DECLINED while the server pack is required; FAILED_DOWNLOAD and
//! the other failure statuses are not a kick.

use beichen_net::config::ResourcePackConfig;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::configuration::resource_pack_action::{
    ACCEPTED, DECLINED, DOWNLOADED, SUCCESSFULLY_LOADED,
};
use mc_protocol::packets::play_serverbound as sb;

const URL: &str = "https://packs.example.test/beichen.zip";
const SHA1: &str = "0123456789abcdef0123456789abcdef01234567";
const PACK_ID: &str = "6a0b1c2d-3e4f-4a5b-8c6d-7e8f90a1b2c3";
/// `ClientboundDisconnectPacket` text of the required-pack decline
/// (`multiplayer.requiredTexturePrompt.disconnect`, `ServerCommonPacketListenerImpl`).
const REQUIRED_KICK: &str = "multiplayer.requiredTexturePrompt.disconnect";

fn pack(required: bool) -> ResourcePackConfig {
    ResourcePackConfig {
        url: URL.into(),
        sha1: SHA1.into(),
        id: PACK_ID.into(),
        required,
        ..Default::default()
    }
}

#[test]
fn accepted_pack_is_pushed_with_its_server_properties_and_the_player_joins() {
    let mut srv = TestServer::with_profile_resource_pack("vanilla", pack(false)).expect("boot");
    let c = FakeClient::connect_with_resource_pack(
        &mut srv,
        "PackAccepts",
        &[ACCEPTED, DOWNLOADED, SUCCESSFULLY_LOADED],
    );
    assert!(c.joined, "a pack the client loads lets the configuration finish");
    assert!(c.kicked.is_none(), "no kick: {:?}", c.kicked);
    let push = c.resource_pack.as_ref().expect("the server pushed its pack");
    assert_eq!(push.url, URL);
    assert_eq!(push.hash, SHA1);
    assert_eq!(push.id.to_string(), PACK_ID);
    assert!(!push.required);
}

#[test]
fn declining_a_required_pack_disconnects_before_join() {
    let mut srv = TestServer::with_profile_resource_pack("vanilla", pack(true)).expect("boot");
    let c = FakeClient::connect_with_resource_pack(&mut srv, "PackDeclines", &[DECLINED]);
    assert!(!c.joined, "a declined required pack never reaches play");
    assert_eq!(c.kicked.as_deref(), Some(REQUIRED_KICK));
}

#[test]
fn declining_an_optional_pack_still_joins() {
    let mut srv = TestServer::with_profile_resource_pack("vanilla", pack(false)).expect("boot");
    let c = FakeClient::connect_with_resource_pack(&mut srv, "PackOptional", &[DECLINED]);
    assert!(c.joined, "an optional pack may be declined");
    assert!(c.kicked.is_none(), "no kick: {:?}", c.kicked);
}

#[test]
fn no_configured_pack_means_no_push_and_a_plain_join() {
    let mut srv = TestServer::new().expect("boot");
    let c = FakeClient::connect(&mut srv, "NoPack");
    assert!(c.joined);
    assert!(c.resource_pack.is_none(), "no push without a configured pack");
}

#[test]
fn play_phase_decline_kicks_when_the_server_pack_is_required() {
    let mut srv = TestServer::with_profile_resource_pack("vanilla", pack(true)).expect("boot");
    let mut c = FakeClient::connect_with_resource_pack(
        &mut srv,
        "PackLater",
        &[ACCEPTED, SUCCESSFULLY_LOADED],
    );
    assert!(c.joined);
    let id = c.resource_pack.as_ref().expect("pushed pack").id;
    c.send(sb::ResourcePack::ID, &sb::ResourcePack { id, action: DECLINED });
    c.until(&mut srv, "play_decline_kick", 600, |c| c.kicked.is_some());
    assert_eq!(c.kicked.as_deref(), Some(REQUIRED_KICK));
}

#[test]
fn play_phase_decline_is_ignored_when_the_pack_is_optional() {
    let mut srv = TestServer::with_profile_resource_pack("vanilla", pack(false)).expect("boot");
    let mut c = FakeClient::connect_with_resource_pack(
        &mut srv,
        "PackOptLater",
        &[ACCEPTED, SUCCESSFULLY_LOADED],
    );
    assert!(c.joined);
    let id = c.resource_pack.as_ref().expect("pushed pack").id;
    c.send(sb::ResourcePack::ID, &sb::ResourcePack { id, action: DECLINED });
    for _ in 0..40 {
        c.pump(&mut srv);
    }
    assert!(c.kicked.is_none(), "an optional pack declined in play kicks nobody: {:?}", c.kicked);
}
