//! `/dialog show|clear` (`DialogCommand`): the datapack `dialog` registry, the inline `{…}` form
//! (`ResourceOrIdArgument.createGrammar`, `ResourceOrIdArgument`), the open and the clear packets, the
//! replies, and the gamemaster gate on the root (`DialogCommand`).
use std::fs;
use std::path::Path;

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"dialog test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, body).expect("file");
    }
}

#[test]
fn dialog_show_and_clear_reach_each_target_and_reply_by_count() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    // `data/<ns>/dialog/*.json` is the `minecraft:dialog` registry (`RegistryDataLoader`).
    write_pack(&world, "dialogs", &[("data/test/dialog/hi.json", r#"{"type":"minecraft:notice","title":"Hi"}"#)]);
    srv.cmd("reload");
    let mut a = FakeClient::connect(&mut srv, "DlgA");
    let mut b = FakeClient::connect(&mut srv, "DlgB");
    let shown = srv.cmd("dialog show @a test:hi");
    assert!(shown.contains("Displayed dialog to 2 players"), "{shown}");
    // The packets cross the network task, so wait for them rather than count ticks.
    a.until(&mut srv, "DlgA gets the dialog", 200, |c| matches!(c.last::<up::ShowDialog>(), Some(up::ShowDialog::Inline(_))));
    b.until(&mut srv, "DlgB gets the dialog", 200, |c| matches!(c.last::<up::ShowDialog>(), Some(up::ShowDialog::Inline(_))));

    // A single player is named: `commands.dialog.show.single` (`DialogCommand`).
    let one = srv.cmd("dialog show DlgA test:hi");
    assert!(one.contains("Displayed dialog to DlgA"), "{one}");

    let cleared = srv.cmd("dialog clear @a");
    assert!(cleared.contains("Cleared dialog for 2 players"), "{cleared}");
    a.until(&mut srv, "DlgA gets the clear", 200, |c| c.last::<up::ClearDialog>().is_some());

    // An id outside the registry (`argument.resource_or_id.no_such_element`).
    let missing = srv.cmd("dialog show @a test:nope");
    assert!(missing.contains("Can't find element 'test:nope' in registry 'minecraft:dialog'"), "{missing}");
}

#[test]
fn an_inline_dialog_is_sent_as_written_and_checked_for_type_and_title() {
    let mut srv = TestServer::new().expect("boot");
    let mut a = FakeClient::connect(&mut srv, "InlA");
    // A `{…}` value may hold spaces: the argument spans tokens up to its closing brace.
    let shown = srv.cmd(r#"dialog show InlA {type:"minecraft:notice", title:"Inline"}"#);
    assert!(shown.contains("Displayed dialog to InlA"), "{shown}");
    a.until(&mut srv, "InlA gets the inline dialog", 200, |c| matches!(c.last::<up::ShowDialog>(), Some(up::ShowDialog::Inline(_))));

    // The `type` is one of `DialogTypes` (`DialogTypes`); `minecraft:` may be left off.
    let bad_type = srv.cmd(r#"dialog show InlA {type:"minecraft:nope", title:"x"}"#);
    assert!(bad_type.contains("Unknown registry key in ResourceKey[minecraft:root / minecraft:dialog_type]: minecraft:nope"), "{bad_type}");
    // Every dialog requires a `title` (`CommonDialogData`, `fieldOf("title")`).
    let no_title = srv.cmd(r#"dialog show InlA {type:"notice"}"#);
    assert!(no_title.contains("Failed to parse structure: No key title in MapLike["), "{no_title}");
}

#[test]
fn non_gamemaster_is_refused_the_dialog_root() {
    let mut srv = TestServer::new().expect("boot");
    let mut n = FakeClient::connect(&mut srv, "DlgNon");
    n.command(&mut srv, "dialog clear @a");
    n.until(&mut srv, "the refusal reply", 200, |c| {
        c.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error"))
    });
    assert!(
        n.chat.iter().any(|(_, m)| m.starts_with("Unknown or incomplete command. See below for error")),
        "a non-op must not see /dialog: {:?}",
        n.chat
    );
}
