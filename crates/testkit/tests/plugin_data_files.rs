//! R93 — plugin data files through the WIT `storage` interface, against the
//! REAL server (not the host fake): `append-file`, `write-file`, `read-file`,
//! `rename-file` and `remove-file`, driven through the `probe` guest.
//!
//! Each assertion is on observable server state after the guest call — the
//! reply line and the file on disk under the plugin's data directory — so a
//! bridge that parses the arguments and then drops them fails here.

use beichen_testkit::TestServer;

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds
/// it; `xtask precheck` (and a bare `cargo test`) do not — so this test skips
/// rather than fails there. `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the skip
/// into a failure for a run that must not silently pass.
fn probe_wasm() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile (it stages `plugins/probe` the way `xtask serve`
/// stages a guest) and load the guest. `None` when the guest is not built.
fn boot() -> Option<TestServer> {
    let wasm = match probe_wasm() {
        Some(p) => p,
        None => {
            assert!(
                std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
                "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
                 (cd plugins && cargo build --release -p probe)"
            );
            eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
            return None;
        }
    };
    let _ = wasm;
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    // Load the staged guest: `TestServer` boots the server, the binary path
    // runs `plugins::install` itself.
    beichen_server::plugins::install(&mut srv.server);
    Some(srv)
}

/// The staged guest's data directory (`<plugins_dir>/probe/`).
fn data_dir(srv: &TestServer) -> std::path::PathBuf {
    srv.server
        .core.config
        .plugins_dir
        .as_ref()
        .expect("the probe profile stages the guest")
        .join("probe")
}

/// `append-file` twice then `read-file` returns both parts in order, and the
/// bytes are on disk under the plugin's data directory; `write-file` replaces
/// the content and creates missing parent directories.
#[test]
fn append_then_read_round_trips_and_write_replaces() {
    let Some(mut srv) = boot() else { return };
    let dir = data_dir(&srv);
    let out = srv.cmd("probe file append notes.txt hello");
    assert!(out.contains("append=ok"), "the append was accepted: {out}");
    let out = srv.cmd("probe file append notes.txt world");
    assert!(
        out.contains("append=ok"),
        "the second append was accepted: {out}"
    );
    let out = srv.cmd("probe file read notes.txt");
    assert!(
        out.contains("read=helloworld"),
        "both parts in order: {out}"
    );
    let on_disk = std::fs::read_to_string(dir.join("notes.txt"))
        .expect("the file exists under the plugin data directory");
    assert_eq!(on_disk, "helloworld", "the host wrote the same bytes");
    let out = srv.cmd("probe file write notes.txt bye");
    assert!(out.contains("write=ok"), "the write was accepted: {out}");
    let out = srv.cmd("probe file read notes.txt");
    assert!(
        out.contains("read=bye"),
        "write replaced the content: {out}"
    );
    // `storage.write-file` queues the write on the fs writer: the bytes are on disk once it has drained.
    beichen_world::fswriter::drain();
    let on_disk = std::fs::read_to_string(dir.join("notes.txt"))
        .expect("the file still exists under the plugin data directory");
    assert_eq!(on_disk, "bye");

    // `write-file` creates missing parent directories.
    let out = srv.cmd("probe file write sub/dir/nested.txt deep");
    assert!(
        out.contains("write=ok"),
        "the nested write was accepted: {out}"
    );
    let out = srv.cmd("probe file read sub/dir/nested.txt");
    assert!(
        out.contains("read=deep"),
        "the nested file round-trips: {out}"
    );
    beichen_world::fswriter::drain();
    let on_disk =
        std::fs::read_to_string(dir.join("sub/dir/nested.txt")).expect("the nested file exists");
    assert_eq!(on_disk, "deep");
}

/// `rename-file` moves a file and replaces an existing target.
#[test]
fn rename_moves_and_replaces_an_existing_target() {
    let Some(mut srv) = boot() else { return };
    let dir = data_dir(&srv);
    let out = srv.cmd("probe file write a.txt one");
    assert!(out.contains("write=ok"), "{out}");
    let out = srv.cmd("probe file write b.txt two");
    assert!(out.contains("write=ok"), "{out}");
    let out = srv.cmd("probe file rename a.txt b.txt");
    assert!(out.contains("rename=ok"), "the rename was accepted: {out}");
    let out = srv.cmd("probe file read b.txt");
    assert!(
        out.contains("read=one"),
        "the target holds the moved content: {out}"
    );
    let out = srv.cmd("probe file read a.txt");
    assert!(
        out.contains("read=none"),
        "the source no longer resolves: {out}"
    );
    // `storage.rename-file` queues the move on the fs writer: the disk matches once it has drained.
    beichen_world::fswriter::drain();
    let on_disk = std::fs::read_to_string(dir.join("b.txt")).expect("the target exists");
    assert_eq!(on_disk, "one");
    assert!(!dir.join("a.txt").exists(), "the source is gone from the disk too");
}

/// `remove-file` deletes the file and answers false the second time.
#[test]
fn remove_deletes_and_answers_false_the_second_time() {
    let Some(mut srv) = boot() else { return };
    let dir = data_dir(&srv);
    let out = srv.cmd("probe file write gone.txt x");
    assert!(out.contains("write=ok"), "{out}");
    let out = srv.cmd("probe file remove gone.txt");
    assert!(
        out.contains("remove=true"),
        "the first remove found it: {out}"
    );
    beichen_world::fswriter::drain();
    assert!(!dir.join("gone.txt").exists(), "the file is deleted");
    let out = srv.cmd("probe file remove gone.txt");
    assert!(
        out.contains("remove=false"),
        "the second remove found nothing: {out}"
    );
}

/// `../x`, `/abs`, `a\b` and the empty name are refused by every function and
/// create nothing outside the plugin's data directory.
#[test]
fn escaping_and_empty_names_are_refused_and_create_nothing_outside() {
    let Some(mut srv) = boot() else { return };
    let dir = data_dir(&srv);
    let outside = dir.parent().expect("the data dir has a parent");

    // Every function refuses every escaping name. `../escape.txt` would land
    // in `<plugins_dir>/escape.txt`, one level above the plugin's data
    // directory; `/abs.txt` is absolute; `a\b.txt` carries a backslash.
    for name in ["../escape.txt", "/abs.txt", "a\\b.txt"] {
        let out = srv.cmd(&format!("probe file append {name} x"));
        assert!(
            out.contains("append=err:"),
            "append refused {name:?}: {out}"
        );
        let out = srv.cmd(&format!("probe file write {name} x"));
        assert!(out.contains("write=err:"), "write refused {name:?}: {out}");
        let out = srv.cmd(&format!("probe file read {name}"));
        assert!(out.contains("read=none"), "read refused {name:?}: {out}");
        let out = srv.cmd(&format!("probe file rename {name} y.txt"));
        assert!(
            out.contains("rename=err:"),
            "rename refused {name:?} as the source: {out}"
        );
        let out = srv.cmd(&format!("probe file rename y.txt {name}"));
        assert!(
            out.contains("rename=err:"),
            "rename refused {name:?} as the target: {out}"
        );
        let out = srv.cmd(&format!("probe file remove {name}"));
        assert!(
            out.contains("remove=false"),
            "remove refused {name:?}: {out}"
        );
    }

    // The empty name (a missing argument).
    let out = srv.cmd("probe file append");
    assert!(
        out.contains("append=err:"),
        "append refused the empty name: {out}"
    );
    let out = srv.cmd("probe file write");
    assert!(
        out.contains("write=err:"),
        "write refused the empty name: {out}"
    );
    let out = srv.cmd("probe file read");
    assert!(
        out.contains("read=none"),
        "read refused the empty name: {out}"
    );
    let out = srv.cmd("probe file rename");
    assert!(
        out.contains("rename=err:"),
        "rename refused the empty name: {out}"
    );
    let out = srv.cmd("probe file remove");
    assert!(
        out.contains("remove=false"),
        "remove refused the empty name: {out}"
    );

    // Nothing was created outside the data directory, and no sanitized
    // `abs.txt` / `b.txt` appeared inside it either.
    assert!(
        !outside.join("escape.txt").exists(),
        "nothing escaped the data directory"
    );
    assert!(
        !dir.join("abs.txt").exists(),
        "an absolute name was not rewritten as a relative one"
    );

    assert!(
        !dir.join("a\\b.txt").exists(),
        "a backslashed name was not written"
    );
    assert!(
        !dir.join("b.txt").exists(),
        "a backslashed name was not rewritten"
    );
}
