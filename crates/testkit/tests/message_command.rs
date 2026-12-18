//! `/msg`/`/tell`/`/w` and `/me` on the live server (vanilla `MsgCommand`/`EmoteCommands`, 26.2):
//! the `ClientboundDisguisedChatPacket` whispers (chat-type ids 2 incoming / 3 outgoing / 6 emote)
//! with the sender and target display names, the `MessageArgument` selector resolution at op 2 and
//! its 256-character cap, and the aliases' redirect onto `msg`. Every command runs through the
//! real dispatcher (`TestServer::cmd` console or `Server::run_command` player-sourced).

use std::sync::Arc;

use beichen_net::offline_uuid;
use beichen_player::PermSnapshot;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_ui::ChatTypeBound;

const A: &str = "MsgA";
const B: &str = "MsgB";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    let mut b = FakeClient::connect(&mut srv, B);
    b.sync(&mut srv, 3);
    a.sync(&mut srv, 3);
    (srv, a, b)
}

/// The latest whisper/emote the client received, if any.
fn last_disguised(c: &FakeClient) -> Option<up::DisguisedChat> {
    c.last::<up::DisguisedChat>()
}

/// A LuckPerms snapshot for a player in PL-Hide's `bypass` group — the deployed `default` group
/// blocks `/me` (`plugins/plhide/config.yml`), so a default-group player cannot even execute it.
fn bypass() -> Arc<PermSnapshot> {
    Arc::new(PermSnapshot::new(Vec::new(), "bypass".to_string(), None, None, 0))
}

fn grant(srv: &mut TestServer, name: &str, perms: Arc<PermSnapshot>) {
    srv.server.set_player_perms(offline_uuid(name), Some(Arc::unwrap_or_clone(perms)));
    srv.tick();
}

#[test]
fn console_whisper_delivers_incoming_and_reports_outgoing() {
    let (mut srv, mut a, b) = boot();
    // The console source gets its `commands.message.display.outgoing` line per target.
    assert_eq!(srv.cmd("msg MsgA hi"), "You whisper to MsgA: hi");
    a.until(&mut srv, "msg incoming", 60, |c| last_disguised(c).is_some());
    let got = last_disguised(&a).expect("journaled");
    assert_eq!(got.message.to_plain(), "hi");
    assert_eq!(got.chat_type.holder, ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_INCOMING));
    assert_eq!(got.chat_type.name.to_plain(), "testkit");
    assert_eq!(got.chat_type.target_name, None);
    assert!(last_disguised(&b).is_none(), "only the named target is addressed");
}

#[test]
fn tell_and_w_alias_the_msg_tree() {
    let (mut srv, a, mut b) = boot();
    assert_eq!(srv.cmd("tell MsgB yo"), "You whisper to MsgB: yo");
    b.until(&mut srv, "tell alias", 60, |c| last_disguised(c).map(|m| m.message.to_plain()) == Some("yo".into()));
    assert_eq!(srv.cmd("w MsgB yo2"), "You whisper to MsgB: yo2");
    b.until(&mut srv, "w alias", 60, |c| {
        last_disguised(c).map(|m| m.message.to_plain()) == Some("yo2".into())
    });
    assert!(last_disguised(&a).is_none(), "the console whispers are addressed to MsgB");
}

#[test]
fn player_whisper_carries_the_outgoing_copy_with_the_target_name() {
    let (mut srv, mut a, mut b) = boot();
    let eid = a.eid;
    assert_eq!(srv.server.run_command(Some(eid), A, "msg MsgB secret", 0), "");
    a.until(&mut srv, "msg outgoing", 60, |c| last_disguised(c).is_some());
    let out = last_disguised(&a).expect("journaled");
    assert_eq!(out.message.to_plain(), "secret");
    assert_eq!(out.chat_type.holder, ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_OUTGOING));
    assert_eq!(out.chat_type.name.to_plain(), A);
    assert_eq!(out.chat_type.target_name.as_ref().map(|t| t.to_plain()), Some(B.to_string()));

    b.until(&mut srv, "msg incoming", 60, |c| last_disguised(c).is_some());
    let incoming = last_disguised(&b).expect("journaled");
    assert_eq!(incoming.chat_type.holder, ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_INCOMING));
    assert_eq!(incoming.chat_type.name.to_plain(), A);
    assert_eq!(incoming.chat_type.target_name, None);
}

#[test]
fn message_selectors_resolve_only_for_op_2_and_the_line_is_capped() {
    let (mut srv, a, mut b) = boot();
    let eid = a.eid;
    // Below op 2 (`Permissions.COMMANDS_ENTITY_SELECTORS`) the selector is literal text.
    assert_eq!(srv.server.run_command(Some(eid), A, "msg MsgB hi @a", 0), "");
    b.until(&mut srv, "literal selector", 60, |c| {
        last_disguised(c).map(|m| m.message.to_plain()) == Some("hi @a".into())
    });

    // At op 2 the span resolves to the matched display names joined by ", ".
    assert_eq!(srv.server.run_command(Some(eid), A, "msg MsgB hi @a", 2), "");
    b.until(&mut srv, "resolved selector", 60, |c| {
        last_disguised(c)
            .map(|m| {
                let s = m.message.to_plain();
                s.starts_with("hi ") && s.contains(A) && s.contains(B) && s.contains(", ")
            })
            .unwrap_or(false)
    });

    // `MessageArgument.TOO_LONG` — 257 characters is over the cap.
    let long = "x".repeat(257);
    assert_eq!(srv.cmd(&format!("msg MsgB {long}")), "Chat message was too long (257 > maximum 256 characters)");
}

#[test]
fn me_broadcasts_the_emote_chat_type() {
    let (mut srv, mut a, mut b) = boot();
    grant(&mut srv, A, bypass());
    let eid = a.eid;
    // Player-sourced: both clients get the EMOTE_COMMAND line; vanilla replies nothing.
    assert_eq!(srv.server.run_command(Some(eid), A, "me dances", 0), "");
    for c in [&mut a, &mut b] {
        c.until(&mut srv, "me emote", 60, |c| last_disguised(c).is_some());
        let got = last_disguised(c).expect("journaled");
        assert_eq!(got.message.to_plain(), "dances");
        assert_eq!(got.chat_type.holder, ChatTypeBound::Reference(up::ChatBoundField::EMOTE_COMMAND));
        assert_eq!(got.chat_type.name.to_plain(), A);
    }

    // Console-sourced: the source name decorates the emote and the command output stays empty.
    assert_eq!(srv.cmd("me waves"), "");
    a.until(&mut srv, "console emote", 60, |c| {
        last_disguised(c).map(|m| m.message.to_plain()) == Some("waves".into())
    });
    assert_eq!(last_disguised(&a).expect("journaled").chat_type.name.to_plain(), "testkit");
}

/// SuperVanish hides a vanished player from `/msg` for every viewer that cannot see it (its Essentials hook answers
/// "Player not found", gated by `essentials.vanish.interact`). The host's visibility for that is the viewer's
/// `hidden_tab_entries` set (as for `/list`): a hidden target is not addressable by name, UUID or selector, and the refusal is the same
/// `argument.entity.notfound.player` an offline name gets, so it is no existence oracle. A viewer that can see the target
/// (and the console) still whispers.
#[test]
fn a_whisper_cannot_address_a_player_hidden_from_the_sender() {
    let (mut srv, a, b) = boot();
    let (a_eid, b_eid) = (a.eid, b.eid);
    let b_uuid = offline_uuid(B).to_string();
    srv.player_mut(A).hidden_tab_entries.insert(b_eid);
    let offline = srv.server.run_command(Some(a_eid), A, "msg MsgNobody hi", 0);
    assert_eq!(offline, "No player was found");
    assert_eq!(srv.server.run_command(Some(a_eid), A, "msg MsgB hi", 0), offline, "hidden name = offline name");
    assert_eq!(srv.server.run_command(Some(a_eid), A, "msg msgb hi", 0), offline, "case-insensitive name too");
    assert_eq!(srv.server.run_command(Some(a_eid), A, &format!("msg {b_uuid} hi"), 0), offline, "UUID form too");
    assert_eq!(srv.server.run_command(Some(a_eid), A, "msg @a[name=MsgB] hi", 2), offline, "selector form too");
    // The console sees everyone.
    assert_eq!(srv.cmd("msg MsgB hi"), "You whisper to MsgB: hi");
    // Reappearing restores the whisper.
    srv.player_mut(A).hidden_tab_entries.remove(&b_eid);
    assert_eq!(srv.server.run_command(Some(a_eid), A, "msg MsgB hi", 0), "");
}

/// `ServerGamePacketListenerImpl.tryHandleChat`: a chat line or chat command with a character
/// `StringUtil.isAllowedChatCharacter` refuses (`§`, below 32, 127; `StringUtil`) disconnects the
/// sender with `multiplayer.disconnect.illegal_characters`. The port used to deliver the raw line, so `hy§0pixel`
/// reached chat as `hypixel` past the word filter.
#[test]
fn a_chat_line_or_command_with_an_illegal_character_disconnects_the_sender() {
    let (mut srv, mut a, mut b) = boot();
    a.chat_send(&mut srv, "hy\u{a7}0pixel");
    a.until(&mut srv, "illegal chat kick", 200, |c| c.kicked.is_some());
    assert!(a.kicked.as_deref().is_some_and(|k| k.contains("llegal")), "{:?}", a.kicked);
    assert!(srv.server.find_player(A).is_none(), "the sender is gone");

    b.command(&mut srv, "me hello\u{7f}");
    b.until(&mut srv, "illegal command kick", 200, |c| c.kicked.is_some());
    assert!(srv.server.find_player(B).is_none());
}

#[test]
fn a_clean_chat_line_keeps_the_sender_connected() {
    let (mut srv, mut a, _b) = boot();
    a.chat_send(&mut srv, "hello \u{e9} world &c");
    a.sync(&mut srv, 5);
    assert!(a.kicked.is_none());
    assert!(srv.server.find_player(A).is_some());
}

/// N5 regression: incoming player whispers (`/msg`, `/tell`, `/w`, `/r`) carry
/// a `SuggestCommand("/msg <sender> ")` click event and hover tooltip on both
/// the sender name and message body so clicking anywhere on the whisper opens
/// a reply.
#[test]
fn incoming_whisper_carries_suggest_command_reply_click_event() {
    use mc_protocol::text::{ClickEvent, HoverEvent};

    let (mut srv, mut a, mut b) = boot();
    let a_eid = a.eid;
    let b_eid = b.eid;

    // 1. `/msg` from player A to player B.
    assert_eq!(srv.server.run_command(Some(a_eid), A, "msg MsgB hey there", 0), "");
    b.until(&mut srv, "msg incoming", 60, |c| last_disguised(c).is_some());
    let incoming = last_disguised(&b).expect("incoming whisper");
    let expected_click = Some(ClickEvent::SuggestCommand(format!("/msg {A} ")));
    assert_eq!(
        incoming.message.style.click_event, expected_click,
        "incoming whisper message must suggest `/msg {A} `"
    );
    assert_eq!(
        incoming.chat_type.name.style.click_event, expected_click,
        "incoming whisper sender name must suggest `/msg {A} `"
    );
    assert!(
        matches!(incoming.message.style.hover_event, Some(HoverEvent::ShowText(_))),
        "incoming whisper message must carry a hover tooltip"
    );

    // 2. `/r` reply from player B back to player A.
    a.clear_journal();
    assert_eq!(srv.server.run_command(Some(b_eid), B, "r got it", 0), "");
    a.until(&mut srv, "reply incoming", 60, |c| last_disguised(c).is_some());
    let reply = last_disguised(&a).expect("incoming reply");
    let expected_reply_click = Some(ClickEvent::SuggestCommand(format!("/msg {B} ")));
    assert_eq!(
        reply.message.style.click_event, expected_reply_click,
        "incoming `/r` message must suggest `/msg {B} `"
    );
    assert_eq!(
        reply.chat_type.name.style.click_event, expected_reply_click,
        "incoming `/r` sender name must suggest `/msg {B} `"
    );

    // 3. Console whisper must NOT attach `/msg testkit `.
    b.clear_journal();
    assert_eq!(srv.cmd("msg MsgB from console"), "You whisper to MsgB: from console");
    b.until(&mut srv, "console incoming", 60, |c| last_disguised(c).is_some());
    let from_console = last_disguised(&b).expect("console whisper");
    assert_eq!(
        from_console.message.style.click_event, None,
        "console whisper must not attach a player reply click event"
    );
}
