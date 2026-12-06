//! `/posteffect add|clear|list|remove` (PostEffectCommand, 26.3) over the
//! per-player list (ServerPlayer), flushed on tick when dirty
//! (ServerPlayer).

use beichen_testkit::{FakeClient, TestServer};

const A: &str = "PostFxA";

fn effects(srv: &TestServer) -> Vec<String> {
    srv.player(A).post_effects.iter().map(|id| id.to_string()).collect()
}

#[test]
fn posteffect_add_list_remove_clear() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    // `list` on an empty list → `commands.posteffect.list.empty`.
    let out = srv.cmd(&format!("posteffect list {A}"));
    assert!(out.contains("does not have any post effects"), "out: {out}");

    // `add` → `commands.posteffect.add.success.single` (`addPostEffect`).
    let out = srv.cmd(&format!("posteffect add {A} minecraft:night_vision"));
    assert!(out.contains("Added post effect minecraft:night_vision to PostFxA"), "out: {out}");
    assert_eq!(effects(&srv), vec!["minecraft:night_vision"]);

    // The dirty flag is set by the mutator and cleared by the tick flush.
    assert!(srv.player(A).post_effects_dirty);
    c.sync(&mut srv, 8);
    assert!(!srv.player(A).post_effects_dirty, "tick should send and clear the dirty flag");

    // Adding the same effect again → `commands.posteffect.add.failed`.
    let out = srv.cmd(&format!("posteffect add {A} minecraft:night_vision"));
    assert!(out.contains("Player already has the specified post effect"), "out: {out}");

    // Second effect, then `list` names both in list order (list.success).
    srv.cmd(&format!("posteffect add {A} minecraft:invert"));
    assert_eq!(effects(&srv), vec!["minecraft:night_vision", "minecraft:invert"]);
    let out = srv.cmd(&format!("posteffect list {A}"));
    assert!(
        out.contains("Player PostFxA has 2 post effects: minecraft:night_vision, minecraft:invert"),
        "out: {out}"
    );

    // `remove` → `commands.posteffect.remove.success.single`; again → failed.
    let out = srv.cmd(&format!("posteffect remove {A} minecraft:night_vision"));
    assert!(out.contains("Removed post effect minecraft:night_vision from PostFxA"), "out: {out}");
    assert_eq!(effects(&srv), vec!["minecraft:invert"]);
    let out = srv.cmd(&format!("posteffect remove {A} minecraft:night_vision"));
    assert!(out.contains("Player does not have the specified post effect"), "out: {out}");

    // `clear` → `commands.posteffect.clear.success.single`; again → failed.
    let out = srv.cmd(&format!("posteffect clear {A}"));
    assert!(out.contains("Removed all post effects from PostFxA"), "out: {out}");
    assert!(effects(&srv).is_empty());
    let out = srv.cmd(&format!("posteffect clear {A}"));
    assert!(out.contains("Player does not have any post effects to remove"), "out: {out}");
}
