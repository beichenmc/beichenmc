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
fn plugin_load_completion_only_exposes_loadable_stems_to_admins() {
    let dir = beichen_testkit::stage_empty_world().unwrap();
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot");
    srv.server.core.config.plugins_dir = Some(dir.path().to_path_buf());
    for name in ["example.wasm", "example.cwasm", "ex.txt", "ex bad.wasm", ".hidden.wasm"] {
        std::fs::write(dir.path().join(name), []).unwrap();
    }
    assert_eq!(suggestions(&srv, "plugin load "), ["example"]);
    assert!(suggestions(&srv, "plugin reload ").is_empty());
    assert!(suggestions(&srv, "plugin unload ").is_empty());
    let reply = beichen_server::command::suggest::suggest_as(&srv.server, "plugin load ", 1, 3).unwrap();
    assert!(reply.suggestions.is_empty());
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

fn send_tab_complete(
    srv: &mut TestServer,
    c: &mut FakeClient,
    tx_id: i32,
    input: &str,
) -> Vec<String> {
    let mut body = Vec::new();
    VarInt(tx_id).encode(&mut body);
    mc_protocol::write_utf8(&mut body, input, 32500);
    c.send(sb::CommandSuggestion::ID, &RawBody(body));
    c.barrier(srv);
    for (wire, pkt_body) in c.packets() {
        if wire != up::CommandSuggestions::ID {
            continue;
        }
        let mut raw = &pkt_body[..];
        let id = VarInt::decode(&mut raw).unwrap().0;
        if id != tx_id {
            continue;
        }
        let _start = VarInt::decode(&mut raw).unwrap().0;
        let _length = VarInt::decode(&mut raw).unwrap().0;
        let count = VarInt::decode(&mut raw).unwrap().0 as usize;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let text = mc_protocol::read_utf8(&mut raw, 32767).unwrap();
            let has_tooltip = raw[0] != 0;
            raw = &raw[1..];
            if has_tooltip {
                // Skip remaining tooltip bytes (none expected from our spy/literals).
                break;
            }
            out.push(text);
        }
        return out;
    }
    panic!("no CommandSuggestions reply for tx_id={tx_id}");
}

/// An unauthorized viewer typing uppercase ASCII (`/CMD `) or uppercase
/// accented Unicode (`/MECÁNICAS `) must still be stopped by `[command-permissions]`
/// before reaching guest `on-tab-complete`.
#[test]
fn uppercase_and_unicode_command_cannot_bypass_permission_into_tab_complete() {
    use beichen_server::command::PluginCommandPermission;
    use beichen_server::hooks::{EventMask, GameHooks, HostOps};
    use beichen_server::permissions::{PermissionCache, PermissionInheritance};
    use std::sync::{Arc, Mutex};

    struct SpySuggest {
        seen: Arc<Mutex<Vec<String>>>,
    }
    impl GameHooks for SpySuggest {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY
        }
        fn suggest_command(
            &mut self,
            _host: &mut dyn HostOps,
            _player: Option<i32>,
            command: &str,
        ) -> Option<Vec<String>> {
            self.seen.lock().unwrap().push(command.to_string());
            Some(vec!["secret-sub".to_string()])
        }
    }

    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    let seen = Arc::new(Mutex::new(Vec::new()));
    srv.server
        .services
        .game
        .set(Box::new(SpySuggest { seen: Arc::clone(&seen) }));
    {
        let d = srv.server.commands_mut();
        for name in ["mecánicas", "cmd"] {
            let root = d.literal(name);
            d.mark_executable(root);
            assert!(d.set_plugin_permission(
                &[name.to_string()],
                PluginCommandPermission {
                    nodes: vec![("test.admin".into(), None)],
                    parent: None,
                    op: 2,
                    inheritance: PermissionInheritance::default(),
                },
                PermissionCache::default(),
            ));
        }
    }

    let mut c = FakeClient::connect(&mut srv, "UnauthViewer");
    c.sync(&mut srv, 4);

    for (tx_id, input) in [
        (101, "/MECÁNICAS "),
        (102, "/CMD "),
        (103, "/mecánicas "),
        (104, "/cmd "),
    ] {
        let got = send_tab_complete(&mut srv, &mut c, tx_id, input);
        assert!(
            got.is_empty(),
            "unauthorized player must get no suggestions for {input:?}, got {got:?}"
        );
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "on-tab-complete must never be reached by unauthorized uppercase input: {:?}",
        *seen.lock().unwrap()
    );

    // An authorized viewer (op level 2) still reaches `on-tab-complete`.
    srv.server.players.players.get_mut(&c.eid).unwrap().op_level = 2;
    // A guest returning an argument even for an empty argument vector must
    // not turn a bare command name into that argument.
    let bare = send_tab_complete(&mut srv, &mut c, 100, "/cmd");
    assert!(!bare.iter().any(|s| s == "secret-sub"));
    assert!(seen.lock().unwrap().is_empty());
    let got_uni = send_tab_complete(&mut srv, &mut c, 105, "/MECÁNICAS ");
    let got_asc = send_tab_complete(&mut srv, &mut c, 106, "/CMD ");
    assert_eq!(got_uni, vec!["secret-sub"]);
    assert_eq!(got_asc, vec!["secret-sub"]);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// Typing uppercase accented prefixes (`/MECÁ`, `/Éx`) must suggest lowercase
/// Unicode commands (`mecánicas`, `éxito`) in both the command tree and the
/// plugin root fallback.
#[test]
fn unicode_case_insensitive_prefix_suggests_accented_commands() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    {
        let d = srv.server.commands_mut();
        for name in ["mecánicas", "éxito"] {
            let root = d.literal(name);
            d.mark_executable(root);
        }
    }
    srv.server.services.plugin_commands.push("mecánicas".into());
    srv.server.services.plugin_commands.push("éxito".into());

    assert!(
        suggestions(&srv, "MECÁ").contains(&"mecánicas".to_string()),
        "tree suggest must match /MECÁ -> mecánicas"
    );
    assert!(
        suggestions(&srv, "Éx").contains(&"éxito".to_string()),
        "tree suggest must match /Éx -> éxito"
    );

    let mut c = FakeClient::connect(&mut srv, "UnicodeTabber");
    c.sync(&mut srv, 4);
    let got_meca = send_tab_complete(&mut srv, &mut c, 201, "/MECÁ");
    let got_ex = send_tab_complete(&mut srv, &mut c, 202, "/Éx");
    assert!(
        got_meca.contains(&"mecánicas".to_string()),
        "wire /MECÁ must suggest mecánicas, got {got_meca:?}"
    );
    assert!(
        got_ex.contains(&"éxito".to_string()),
        "wire /Éx must suggest éxito, got {got_ex:?}"
    );
}

#[test]
fn typed_plugin_arguments_request_completions_without_replacing_player_lookup() {
    use beichen_server::hooks::{HostOps, PluginArgKind, PluginCommandSpec, PluginManifestArg, PluginManifestSub};
    use up::CommandNodeStub;

    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    let arg = |name: &str, kind| PluginManifestArg { name: name.into(), kind, executable: false };
    let tree = vec![
        arg("target", PluginArgKind::Player),
        arg("operation", PluginArgKind::Word),
        arg("amount", PluginArgKind::IntegerRange { min: Some(0), max: Some(1000) }),
    ];
    HostOps::register_plugin_command(&mut srv.server, &PluginCommandSpec {
        name: "adjust".into(),
        op: 0,
        replaces_builtin: false,
        subs: vec![PluginManifestSub { path: vec!["group".into()], executable: false, args: tree.clone() }],
        tree,
        literals: Vec::new(),
    });

    let mut c = FakeClient::connect(&mut srv, "TypedTab");
    c.sync(&mut srv, 4);
    let cmds = c.all::<up::Commands>().into_iter().last().expect("join command tree");
    let child = |parent: i32, key: &str| {
        cmds.entries[parent as usize].children.iter().copied().find(|&idx| {
            matches!(&cmds.entries[idx as usize].stub,
                CommandNodeStub::Literal { name } | CommandNodeStub::Argument { name, .. } if name == key)
        }).unwrap_or_else(|| panic!("missing {key}"))
    };
    let provider = |idx: i32| match &cmds.entries[idx as usize].stub {
        CommandNodeStub::Argument { suggestion, .. } => suggestion.as_ref().map(ToString::to_string),
        _ => panic!("expected argument"),
    };
    let root = child(cmds.root_index, "adjust");
    for parent in [root, child(root, "group")] {
        let target = child(parent, "target");
        let operation = child(target, "operation");
        let amount = child(operation, "amount");
        assert_eq!(provider(target), None, "preserve native entity suggestions");
        assert_eq!(provider(operation).as_deref(), Some("minecraft:ask_server"), "word choices");
        assert_eq!(provider(amount).as_deref(), Some("minecraft:ask_server"), "numeric presets");
    }
}

#[test]
fn flat_plugin_command_advertises_ask_server_on_args_node() {
    use beichen_server::hooks::{HostOps, PluginCommandSpec};

    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    HostOps::register_plugin_command(
        &mut srv.server,
        &PluginCommandSpec {
            name: "duel".to_string(),
            op: 0,
            replaces_builtin: false,
            tree: Vec::new(),
            literals: Vec::new(),
            subs: Vec::new(),
        },
    );

    let mut c = FakeClient::connect(&mut srv, "AskServerTab");
    c.sync(&mut srv, 4);

    let cmds = c
        .all::<up::Commands>()
        .into_iter()
        .last()
        .expect("Commands packet sent on join");
    let root = &cmds.entries[cmds.root_index as usize];
    let duel_idx = root
        .children
        .iter()
        .copied()
        .find(|&idx| {
            matches!(&cmds.entries[idx as usize].stub, up::CommandNodeStub::Literal { name } if name == "duel")
        })
        .expect("duel literal node");
    let args_node = cmds.entries[duel_idx as usize]
        .children
        .iter()
        .map(|&idx| &cmds.entries[idx as usize])
        .find(|n| matches!(&n.stub, up::CommandNodeStub::Argument { name, .. } if name == "args"))
        .expect("duel args node");
    let suggestion = match &args_node.stub {
        up::CommandNodeStub::Argument { suggestion, .. } => suggestion.as_ref().map(|s| s.to_string()),
        _ => None,
    };
    assert_eq!(
        suggestion.as_deref(),
        Some("minecraft:ask_server"),
        "flat plugin command args node must advertise minecraft:ask_server so clients query on-tab-complete"
    );
}
