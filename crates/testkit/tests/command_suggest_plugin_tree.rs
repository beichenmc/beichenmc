//! A plugin-shaped command tree completes exactly like a native brigadier tree.
//!
//! `plugins/mod.rs` registers a manifest command as a literal root plus a greedy `args` fallback
//! (`register_plugin_command`) and then hangs the manifest's literal subcommands off the same root
//! (`register_sub_tree`). The greedy sibling accepts any token, so a walk that follows the first
//! argument child it meets never reaches the literal subcommand and `/uhc spec ` suggested nothing
//! (`plugins/itests/tests/plugin_uhc_spec_tree.rs`, playtest 11-14 row 14). Brigadier accepts an exact
//! literal match before it tries argument children (`CommandDispatcher.parseNodes`), so the literals win
//! here too.
//!
//! The same shape is built by hand: no guest is needed, only the node layout.

use beichen_server::command::{ArgumentKind, NodeKind};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::{play_clientbound_ui as up, play_serverbound as sb};
use mc_protocol::{Decode, Encode, VarInt};

/// The suggestions the server answers for `command` (text without the leading `/`), sorted.
fn suggestions(srv: &TestServer, command: &str) -> Vec<String> {
    let mut out: Vec<String> = beichen_server::command::suggest::suggest(&srv.server, command, 1)
        .map(|s| s.suggestions.into_iter().map(|e| e.text).collect())
        .unwrap_or_default();
    out.sort();
    out.dedup();
    out
}

#[test]
fn greedy_fallback_sibling_does_not_swallow_manifest_literals() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    {
        let d = srv.server.commands_mut();
        let root = d.literal("uhc");
        d.mark_executable(root);
        // The fallback the plugin host adds first: `uhc <args…>`.
        let args = d.child(root, NodeKind::Argument { name: "args".into(), arg: ArgumentKind::Greedy }, 0);
        d.mark_executable(args);
        // The manifest's literals, hung off the same root (`UhcCommand`).
        let spec = d.child(root, NodeKind::Literal("spec".into()), 0);
        let players = |name: &str| NodeKind::Argument {
            name: name.into(),
            arg: ArgumentKind::Entity { single: false, players_only: true },
        };
        for word in ["add", "remove"] {
            let leaf = d.child(spec, NodeKind::Literal(word.into()), 0);
            d.child(leaf, players("players"), 0);
        }
        d.child(spec, NodeKind::Literal("list".into()), 0);
    }

    let mut a = FakeClient::connect(&mut srv, "SpecAlpha");
    a.sync(&mut srv, 8);
    let mut b = FakeClient::connect(&mut srv, "SpecBeta");
    b.sync(&mut srv, 8);

    assert_eq!(suggestions(&srv, "uhc spec "), ["add", "list", "remove"]);
    let add = suggestions(&srv, "uhc spec add ");
    assert!(
        add.contains(&"SpecAlpha".to_string()) && add.contains(&"SpecBeta".to_string()),
        "the players argument completes online players: {add:?}"
    );
    // The greedy fallback still completes the root's literals.
    assert_eq!(suggestions(&srv, "uhc "), ["spec"]);
}

struct RawBody(Vec<u8>);

impl Encode for RawBody {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

/// BMC-03's live wire input, with no guest plugin installed: a non-ASCII
/// whitespace character after `/` used to make `suggest_to_guests` index the
/// label's byte length into the middle of that character (`bridge.rs:708-710`).
#[test]
fn netcrash_unicode_whitespace_suggestion_does_not_panic_the_tick() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let mut c = FakeClient::connect(&mut srv, "SuggestUnicode");
    c.sync(&mut srv, 4);
    let mut body = Vec::new();
    VarInt(77).encode(&mut body);
    mc_protocol::write_utf8(&mut body, "/\u{00a0}a", 32500);
    c.send(sb::CommandSuggestion::ID, &RawBody(body));
    c.barrier(&mut srv);
    let replies: Vec<_> = c
        .packets()
        .into_iter()
        .filter(|(wire, _)| *wire == up::CommandSuggestions::ID)
        .map(|(_, body)| {
            let mut raw = &body[..];
            (
                VarInt::decode(&mut raw).unwrap().0,
                VarInt::decode(&mut raw).unwrap().0,
                VarInt::decode(&mut raw).unwrap().0,
                VarInt::decode(&mut raw).unwrap().0,
            )
        })
        .filter(|(id, _, _, _)| *id == 77)
        .collect();
    assert_eq!(replies, [(77, 0, 0, 0)], "leading whitespace gets one empty suggestion reply");
    assert!(c.joined && c.kicked.is_none(), "the player must stay connected");
    assert!(srv.server.players.players.contains_key(&c.eid), "the tick thread must keep the player");
}
