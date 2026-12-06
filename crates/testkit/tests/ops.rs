//! `/op` + `/deop` + join permission EntityEvent.
//!
//! Vanilla: `OpCommand` / `DeOpCommands` (`Commands.LEVEL_ADMINS` = 3),
//! `PlayerList.sendPlayerPermissionLevel` (`PlayerList`) maps
//! levels 0..4 → EntityEvent 24..28, then `Commands.fillUsableCommands`.

use beichen_net::config::OpsFile;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui::{CommandNodeStub, Commands};
use mc_protocol::packets::play_clientbound_world as wp;

fn tree_has_literal(tree: &Commands, name: &str) -> bool {
    tree.entries.iter().any(|n| {
        matches!(&n.stub, CommandNodeStub::Literal { name: n } if n == name)
    })
}

fn last_perm_event(c: &FakeClient) -> Option<u8> {
    c.all::<wp::EntityEvent>()
        .into_iter()
        .rev()
        .find(|e| e.entity_id == c.eid && (24..=28).contains(&e.event_id))
        .map(|e| e.event_id)
}

fn grant_op(srv: &mut TestServer, name: &str, level: u8) {
    let uuid = beichen_net::offline_uuid(name);
    assert!(srv.server.core.ops.op(uuid, name, level), "grant {name}");
    let path = srv.server.core.config.ops_file.clone();
    srv.server.core.ops.queue_save(&path).expect("queue ops.toml");
    beichen_world::fswriter::drain();
}

fn disk_level(srv: &TestServer, name: &str) -> u8 {
    let ops = OpsFile::load(&srv.server.core.config.ops_file);
    ops.level_of(&beichen_net::offline_uuid(name), name)
}

#[test]
fn op_deop_permission_tree_and_join_event() {
    let mut srv = TestServer::new().expect("boot test server");
    srv.setup_platform();
    grant_op(&mut srv, "OpA", 4);

    let mut a = FakeClient::connect(&mut srv, "OpA");
    assert!(a.joined, "A did not reach play: {:?}", a.kicked);
    let mut b = FakeClient::connect(&mut srv, "OpB");
    assert!(b.joined, "B did not reach play: {:?}", b.kicked);

    // Fresh non-op join: EntityEvent 24 (`ALL`, PlayerList).
    assert_eq!(last_perm_event(&b), Some(24), "B join perm event: {:?}", b.all::<wp::EntityEvent>());
    let b_join_tree = b.last::<Commands>().expect("B join command tree");
    assert!(!tree_has_literal(&b_join_tree, "gamemode"), "non-op tree has gamemode");

    a.command(&mut srv, "op OpB");
    b.until_server(&mut srv, "B opped", 3000, |s| {
        s.players.players.values().any(|p| p.identity.name == "OpB" && p.op_level >= 4)
    });
    b.sync(&mut srv, 5);
    assert_eq!(
        last_perm_event(&b),
        Some(28),
        "op B EntityEvent 28: events={:?} a.chat={:?} b.chat={:?}",
        b.all::<wp::EntityEvent>(),
        a.chat,
        b.chat
    );
    let b_op_tree = b.last::<Commands>().expect("B op command tree");
    assert!(
        tree_has_literal(&b_op_tree, "gamemode"),
        "opped tree missing gamemode ({} nodes)",
        b_op_tree.entries.len()
    );
    assert_eq!(disk_level(&srv, "OpB"), 4, "ops.toml missing OpB");
    assert_eq!(srv.player("OpB").op_level, 4);

    a.command(&mut srv, "deop OpB");
    b.until_server(&mut srv, "B deopped", 3000, |s| {
        s.players.players.values().any(|p| p.identity.name == "OpB" && p.op_level == 0)
    });
    b.sync(&mut srv, 5);
    assert_eq!(last_perm_event(&b), Some(24), "deop B EntityEvent 24: {:?}", b.all::<wp::EntityEvent>());
    let b_deop_tree = b.last::<Commands>().expect("B deop command tree");
    assert!(!tree_has_literal(&b_deop_tree, "gamemode"), "deopped tree still has gamemode");
    assert_eq!(disk_level(&srv, "OpB"), 0, "ops.toml still lists OpB");
    assert_eq!(srv.player("OpB").op_level, 0);

    b.command(&mut srv, "op OpA");
    b.sync(&mut srv, 2);
    let unknown = b.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error"));
    assert!(unknown, "B /op A should be the unknown-command reply: {:?}", b.chat);

    let c = FakeClient::connect(&mut srv, "OpC");
    assert!(c.joined, "C did not reach play: {:?}", c.kicked);
    assert_eq!(last_perm_event(&c), Some(24), "fresh non-op join EntityEvent 24: {:?}", c.all::<wp::EntityEvent>());
}

#[test]
fn op_and_whitelist_accept_an_offline_cached_name() {
    // `GameProfileArgument`'s plain-name branch resolves through the user cache
    // (`GameProfileArgument`), so `/op` and `/whitelist add` work on
    // a player that has played before but is not online now; the op lands in
    // ops.toml with the cached UUID.
    let mut srv = TestServer::new().expect("boot test server");
    srv.setup_platform();
    grant_op(&mut srv, "OpAdmin", 4);
    let mut admin = FakeClient::connect(&mut srv, "OpAdmin");
    assert!(admin.joined, "admin did not reach play: {:?}", admin.kicked);
    // A previous visit by "OldTimer" fills usercache.json.
    let _old = FakeClient::connect(&mut srv, "OldTimer");
    admin.command(&mut srv, "op OldTimer");
    assert_eq!(disk_level(&srv, "OldTimer"), 4, "the offline name was opped");
    admin.command(&mut srv, "whitelist add OldTimer");
    // `WhitelistCommand.showList` reports the UserWhiteList contents.
    let list = srv.cmd("whitelist list");
    assert!(list.contains("OldTimer"), "the offline name is listed: {list}");
}

/// Server-native admin extras refuse a non-op. `/debugpoi` and `/tps` (with `phases`) sit at op 2 at the node, so
/// the non-op gets the unknown-command reply (`Commands.finishParsing`, `Commands`). The InvSee family
/// (`/invgive` and the rest) moved to the `invsee` guest (split slice 4); its permission gate is covered by
/// `plugins/itests/tests/plugin_invsee.rs`.
#[test]
fn non_op_is_refused_the_server_native_admin_extras() {
    let mut srv = TestServer::new().expect("boot test server");
    srv.setup_platform();
    let mut n = FakeClient::connect(&mut srv, "NonOpX");
    for line in ["debugpoi", "tps", "tps phases"] {
        n.command(&mut srv, line);
    }
    n.sync(&mut srv, 2);
    let unknown = n.chat.iter().filter(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error")).count();
    assert_eq!(unknown, 3, "debugpoi, tps and tps phases must be the unknown-command reply: {:?}", n.chat);
}
