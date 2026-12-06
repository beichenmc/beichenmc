//! `/transfer <hostname> [port] [players]` (`TransferCommand`): the `ClientboundTransferPacket` to
//! each target, the tracked reply, the admin gate on the root (`TransferCommand`).
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

#[test]
fn transfer_sends_the_packet_to_each_target_and_replies_by_count() {
    let mut srv = TestServer::new().expect("boot");
    let mut a = FakeClient::connect(&mut srv, "XferA");
    let mut b = FakeClient::connect(&mut srv, "XferB");

    // One named player (`commands.transfer.success.single`): host and port go on the wire.
    let one = srv.cmd("transfer example.org 25570 XferA");
    assert!(one.contains("Transferring XferA to example.org:25570"), "{one}");
    a.until(&mut srv, "XferA gets the packet", 200, |c| c.last::<up::Transfer>().is_some());
    let t = a.last::<up::Transfer>().expect("XferA gets ClientboundTransferPacket");
    assert_eq!(t.host, "example.org");
    assert_eq!(t.port, 25570);

    // Several players (`commands.transfer.success.multiple`), every one of them gets the packet.
    let many = srv.cmd("transfer example.org 25570 @a");
    assert!(many.contains("Transferring 2 players to example.org:25570"), "{many}");
    b.until(&mut srv, "XferB gets the packet", 200, |c| c.last::<up::Transfer>().is_some());
}

#[test]
fn transfer_without_players_needs_a_player_source() {
    // The form without `players` takes the source itself (`getPlayerOrException`): the console has none.
    let mut srv = TestServer::new().expect("boot");
    let out = srv.cmd("transfer example.org");
    assert!(!out.contains("Transferring"), "the console is not a player: {out}");
}

#[test]
fn non_admin_is_refused_the_transfer_root() {
    let mut srv = TestServer::new().expect("boot");
    let mut n = FakeClient::connect(&mut srv, "XferNon");
    n.command(&mut srv, "transfer example.org 25570 XferNon");
    n.until(&mut srv, "the refusal reply", 200, |c| {
        c.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error"))
    });
    assert!(
        n.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error")),
        "a non-admin must not see /transfer: {:?}",
        n.chat
    );
    assert!(n.last::<up::Transfer>().is_none(), "a refused transfer sends nothing");
}
