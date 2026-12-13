//! Vanilla chat/command spam throttlers — the 26.2 split of
//! `ServerGamePacketListenerImpl.detectRateSpam` into per-connection
//! `chatSpamThrottler`/`commandSpamThrottler` (`ServerGamePacketListenerImpl
//!  Java`), each a
//! `TickThrottler(20, 20 * thresholdSeconds)` (`TickThrottler`):
//! +20 per delivered chat / dispatched command, -1 per tick, disconnect with
//! `disconnect.spam` at the budget (`count >= threshold`) unless the sender
//! is an operator. Thresholds are set explicitly (1 s = 20 = one message) so
//! every assertion is per-tick-decay-agnostic.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "SpamT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    (srv, c)
}

fn connected(srv: &TestServer) -> bool {
    srv.server.players.players.values().any(|p| p.identity.name == N)
}

/// Chat budget (`chat-spam-threshold-seconds` = 1 → 20 = one message): the
/// first delivered chat reaches it and disconnects the sender.
#[test]
fn chat_spam_disconnects_at_budget() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.chat_spam_threshold_seconds = 1;
    c.chat_send(&mut srv, "hello there");
    c.sync(&mut srv, 5);
    assert!(!connected(&srv), "first chat reaches a 1-second budget");
}

/// Command budget (`command-spam-threshold-seconds` = 1): the first
/// dispatched chat command disconnects the sender (`detectCommandRateSpam`).
#[test]
fn command_spam_disconnects_at_budget() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.command_spam_threshold_seconds = 1;
    c.send(sb::ChatCommand::ID, &sb::ChatCommand { command: "help".into() });
    c.sync(&mut srv, 5);
    assert!(!connected(&srv), "first command reaches a 1-second budget");
}

#[test]
fn unicode_command_is_charged_only_when_not_exempt() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.command_spam_threshold_seconds = 1;
    let spigot = &mut srv.server.core.knobs.spigot;
    spigot.enable_spam_exclusions = true;
    spigot.spam_exclusions = vec!["/0123456789abcd".into(), "/help".into()];
    c.send(sb::ChatCommand::ID, &sb::ChatCommand { command: "help 12345678é".into() });
    c.sync(&mut srv, 5);
    assert!(connected(&srv), "later exclusion still matches");
    c.send(sb::ChatCommand::ID, &sb::ChatCommand { command: "other 1234567é".into() });
    c.sync(&mut srv, 5);
    assert!(!connected(&srv), "a nonmatch still consumes the command budget");
}

/// Chat and command budgets are separate in 26.2: three commands leave the
/// chat budget untouched, so the next chat still trips the 1-second chat
/// budget (26.1.2's single shared throttler would count the commands in).
#[test]
fn chat_and_command_budgets_are_separate() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.chat_spam_threshold_seconds = 1;
    for _ in 0..3 {
        c.send(sb::ChatCommand::ID, &sb::ChatCommand { command: "help".into() });
        c.sync(&mut srv, 3);
    }
    c.sync(&mut srv, 5);
    assert!(connected(&srv), "3 commands fit the default 10-second command budget");
    c.chat_send(&mut srv, "hello there");
    c.sync(&mut srv, 5);
    assert!(
        !connected(&srv),
        "the chat budget was not consumed by the commands"
    );
}

/// `isOp` exempts the sender (`ServerGamePacketListenerImpl`).
#[test]
fn op_is_exempt() {
    let (mut srv, mut c) = boot();
    srv.server.core.config.chat_spam_threshold_seconds = 1;
    srv.server.core.config.command_spam_threshold_seconds = 1;
    srv.player_mut(N).op_level = 4;
    for _ in 0..5 {
        c.chat_send(&mut srv, "spam spam spam");
    }
    for _ in 0..5 {
        c.send(sb::ChatCommand::ID, &sb::ChatCommand { command: "help".into() });
        c.sync(&mut srv, 3);
    }
    c.sync(&mut srv, 5);
    assert!(connected(&srv), "operators never disconnect on spam");
}
