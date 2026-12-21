//! `/advancement grant|revoke` on the live server (vanilla `AdvancementCommands`, 26.2): the
//! `only|from|until|through|everything` expansion, the criterion form, the replies and the errors.
//! Each command runs through `TestServer::cmd`, the real dispatcher.

use beichen_server::gameplay::advancements::{self, tree};
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const N: &str = "AdvCmd";
const ROOT: &str = "minecraft:story/root";
const MINE: &str = "minecraft:story/mine_stone";
const UPGRADE: &str = "minecraft:story/upgrade_tools";
const SMELT: &str = "minecraft:story/smelt_iron";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    (srv, c)
}

fn done(srv: &TestServer, eid: i32, id: &str) -> bool {
    let t = tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, idx))
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

#[test]
fn only_grants_and_revokes_one_advancement() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);

    let out = srv.cmd(&format!("advancement grant {N} only {ROOT}"));
    assert!(out.starts_with("Granted the advancement"), "reply: {out}");
    assert!(done(&srv, eid, ROOT));
    assert!(!done(&srv, eid, MINE), "only: no neighbours");

    let again = srv.cmd(&format!("advancement grant {N} only {ROOT}"));
    assert!(again.contains("already have it"), "reply: {again}");

    let out = srv.cmd(&format!("advancement revoke {N} only {ROOT}"));
    assert!(out.starts_with("Revoked the advancement"), "reply: {out}");
    assert!(!done(&srv, eid, ROOT));

    let gone = srv.cmd(&format!("advancement revoke {N} only {ROOT}"));
    assert!(gone.contains("don't have it"), "reply: {gone}");
}

#[test]
fn from_until_and_through_expand_along_the_tree() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);

    // `from`: the target and its descendants, no ancestors (AdvancementCommands).
    srv.cmd(&format!("advancement grant {N} from {UPGRADE}"));
    assert!(done(&srv, eid, UPGRADE) && done(&srv, eid, SMELT), "from takes the descendants");
    assert!(!done(&srv, eid, MINE) && !done(&srv, eid, ROOT), "from takes no ancestors");
    srv.cmd(&format!("advancement revoke {N} everything"));

    // `until`: the ancestors and the target, no descendants (AdvancementCommands).
    let out = srv.cmd(&format!("advancement grant {N} until {UPGRADE}"));
    assert_eq!(out, format!("Granted 3 advancements to {N}"), "root, mine_stone and upgrade_tools");
    assert!(done(&srv, eid, ROOT) && done(&srv, eid, MINE) && done(&srv, eid, UPGRADE));
    assert!(!done(&srv, eid, SMELT), "until takes no descendants");
    srv.cmd(&format!("advancement revoke {N} everything"));

    // `through`: ancestors, the target and its descendants (AdvancementCommands).
    srv.cmd(&format!("advancement grant {N} through {UPGRADE}"));
    assert!(done(&srv, eid, ROOT) && done(&srv, eid, MINE) && done(&srv, eid, UPGRADE));
    assert!(done(&srv, eid, SMELT), "through takes the descendants");
}

#[test]
fn everything_grants_and_revokes_the_whole_tree() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let total = tree().len();
    let t = tree();
    // `AdvancementCommands.perform`: the many-advancements reply counts every requested
    // advancement, including the ones already done (the first tick completes the crafting-table recipe).
    let out = srv.cmd(&format!("advancement grant {N} everything"));
    assert_eq!(out, format!("Granted {total} advancements to {N}"));
    assert!((0..total).all(|i| advancements::state_of(&srv.server, eid).is_some_and(|s| s.is_done(&t, i))));
    // `grant everything` flushes silently: the packet carries `showAdvancements = false`
    // (AdvancementCommands, Action.perform).
    c.until(&mut srv, "silent grant update", 200, |c| {
        c.all::<up::UpdateAdvancements>().iter().any(|u| !u.show_advancements)
    });

    let out = srv.cmd(&format!("advancement revoke {N} everything"));
    assert_eq!(out, format!("Revoked {total} advancements from {N}"));
    assert!((0..total).all(|i| advancements::state_of(&srv.server, eid).is_some_and(|s| !s.is_done(&t, i))));
}

#[test]
fn criterion_form_grants_and_revokes_one_criterion() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);

    let out = srv.cmd(&format!("advancement grant {N} only {ROOT} crafting_table"));
    assert!(out.starts_with("Granted criterion 'crafting_table' of advancement"), "reply: {out}");
    assert!(criterion_done(&srv, eid, ROOT, "crafting_table"));
    assert!(done(&srv, eid, ROOT), "the root has one criterion");

    let out = srv.cmd(&format!("advancement revoke {N} only {ROOT} crafting_table"));
    assert!(out.starts_with("Revoked criterion 'crafting_table' of advancement"), "reply: {out}");
    assert!(!criterion_done(&srv, eid, ROOT, "crafting_table"));
    assert!(!done(&srv, eid, ROOT));
}

#[test]
fn unknown_criterion_and_advancement_are_command_errors() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(&format!("advancement grant {N} only {ROOT} nope"));
    assert!(out.contains("does not contain the criterion 'nope'"), "reply: {out}");
    let out = srv.cmd(&format!("advancement grant {N} only story/nope"));
    // 26.4 `ResourceArgument`: `argument.resource.not_found` over (element, registry).
    assert_eq!(out, "Can't find element 'minecraft:story/nope' of type 'minecraft:advancement'...story/nope<--[HERE]");
}

#[test]
fn several_targets_name_the_player_that_changed() {
    // `AdvancementCommands.perform` and `performCriterion`: the success is NON_ZERO over
    // the players that changed, so one changed player out of several is named (`one.to.one`). The failure
    // is ANY-element over the targets, so several are counted.
    let (mut srv, _c) = boot();
    let mut second = FakeClient::connect(&mut srv, "Second");
    srv.tp("Second", 1.5, 201.0, 0.5);
    second.sync(&mut srv, 3);

    // N already holds the root, so only Second changes.
    srv.cmd(&format!("advancement grant {N} only {ROOT}"));
    let out = srv.cmd(&format!("advancement grant @a only {ROOT}"));
    assert!(out.starts_with("Granted the advancement ") && out.ends_with(" to Second"), "reply: {out}");

    // Same for a criterion: N gets it first, then `@a` changes only Second.
    srv.cmd(&format!("advancement revoke @a only {ROOT}"));
    srv.cmd(&format!("advancement grant {N} only {ROOT} crafting_table"));
    let out = srv.cmd(&format!("advancement grant @a only {ROOT} crafting_table"));
    assert!(
        out.starts_with("Granted criterion 'crafting_table' of advancement ") && out.ends_with(" to Second"),
        "reply: {out}"
    );

    // Both hold it now: nothing changes, and the failure counts the two targets.
    let out = srv.cmd(&format!("advancement grant @a only {ROOT} crafting_table"));
    assert!(out.ends_with("to 2 players as they already have it"), "reply: {out}");
}