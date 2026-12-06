//! The private guest-build dir `precheck` and `gate` share.
//!
//! Tests load guests as DATA: `stage_plugin`/`plugin_wasm` read whatever
//! `wasm32-wasip2/{debug,release}/<name>.wasm` sits in the resolved dir and
//! never rebuild it. The default resolution is `plugins/target`, which
//! shared worktrees may link to the main checkout — so a precheck or
//! gate used to run against whichever worktree last built there (tooling
//! precheck 2026-11-18: `plugin_data_files` failed on a stale `probe.wasm`).
//!
//! The fix is one private Cargo target per checkout, `<root>/target/guests`,
//! and one pin that makes every consumer — the gate's own `plugins` step, the
//! `cargo test` children it spawns, the in-process `xtask serve` reads and
//! precheck's selected tests — see exactly this tree's guests:
//! `BEICHEN_PLUGIN_WASM_DIR` redirects resolution (the harness and
//! `plugin-host` fixtures append `wasm32-wasip2` themselves), and
//! `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the "guest absent" skip into a
//! failure so a missing build is loud instead of silently skipped.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Res;

/// `<root>/target/guests`: this checkout's private plugins-workspace target.
/// `plugins/target` may be a link into another checkout (linked worktrees),
/// so nothing the gate or precheck drives may build or load through it.
pub fn dir(root: &Path) -> PathBuf {
    root.join("target").join("guests")
}

/// Point every guest lookup in this process — testkit `stage_plugin`,
/// `plugin-host`'s `plugin_wasm`, `xtask serve` — at `dir(root)` and make a
/// missing guest a failure (`BEICHEN_REQUIRE_PLUGIN_WASM`) instead of a skip
/// or a load of another worktree's artifact. Child processes (the `cargo
/// test` steps) inherit both. Call once, before test servers or threads run.
pub fn pin(root: &Path) {
    // SAFETY: run at gate/precheck setup, before any test server, slot serve
    // or step thread exists; the values only redirect guest discovery inside
    // this process tree.
    unsafe {
        env::set_var("BEICHEN_PLUGIN_WASM_DIR", dir(root));
        env::set_var("BEICHEN_REQUIRE_PLUGIN_WASM", "1");
    }
}

/// The cargo that builds the guests (`BEICHEN_PLUGIN_TOOLCHAIN_BIN`, else the
/// `cargo` on PATH — the build host's rustup toolchain, whose rustc can load the
/// wasm32-wasip2 std), plus the env its builds need: `CARGO_TARGET_DIR`
/// redirects the whole plugins-workspace target into `dir(root)` — that beats
/// `plugins/.cargo/config.toml`'s `target-dir` and keeps host-side artifacts
/// out of the shared `plugins/target` too — and `RUSTC` pins the toolchain's
/// rustc for the build scripts and proc macros that compile for the host.
pub fn toolchain(root: &Path) -> (String, Vec<(String, String)>) {
    toolchain_for(
        root,
        env::var("BEICHEN_PLUGIN_TOOLCHAIN_BIN").ok().as_deref(),
    )
}

/// [`toolchain`] with the toolchain-bin override as an argument, so a unit
/// test covers the mapping without mutating the process env.
fn toolchain_for(root: &Path, toolchain_bin: Option<&str>) -> (String, Vec<(String, String)>) {
    let mut envs = vec![(
        "CARGO_TARGET_DIR".to_string(),
        dir(root).display().to_string(),
    )];
    let program = match toolchain_bin {
        Some(bin) => {
            envs.push((
                "RUSTC".to_string(),
                Path::new(bin).join("rustc").display().to_string(),
            ));
            Path::new(bin).join("cargo").display().to_string()
        }
        None => "cargo".to_string(),
    };
    (program, envs)
}

/// Debug builds of every guest the test sources in `files` load, into the
/// private dir. One `cargo build` for all of them; returns the guest names.
/// An empty set is a no-op. Debug suffices: `plugin-host`'s `plugin_wasm` and
/// testkit's `stage_plugin` both load the newer of the debug and release
/// builds, so this build wins over a release guest a gate or serve left in the
/// dir earlier. Serve steps that need release guests are the gate's `plugins`
/// step's job, not this one's.
pub fn ensure_built(root: &Path, files: &[PathBuf]) -> Res<Vec<String>> {
    let names = needed_in(root, files);
    if names.is_empty() {
        return Ok(names);
    }
    let (program, envs) = toolchain(root);
    let mut args: Vec<String> = vec!["build".into(), "--target".into(), "wasm32-wasip2".into()];
    for name in &names {
        args.extend(["-p".into(), name.clone()]);
    }
    let out = Command::new(&program)
        .args(&args)
        .current_dir(root.join("crates/plugin-fixtures"))
        .envs(envs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .map_err(|e| format!("spawn {program}: {e}"))?;
    if !out.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let tail: Vec<&str> = text.lines().rev().take(12).collect();
        return Err(format!(
            "guest build {} exited {}:\n{}",
            names.join("/"),
            out.status,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ));
    }
    Ok(names)
}

/// The guest names the test sources in `files` load: `plugin_wasm("<n>")`
/// directly, or any `with_profile*("<p>")` whose `profiles/<p>.toml` — in the
/// repo root or the testkit fixture dir — lists `plugins = […]`.
/// `with_profile_no_plugins` stages nothing and asks for no guest.
///
/// A profile booted through a variable names it only as a string literal —
/// `paper_fixes`' `for profile in [("vanilla", …), ("meetups", …)] { boot(profile) }`.
/// Widen to literals only in a file with a `with_profile*` call whose first
/// argument is not a plain literal: that file has a variable boot, and its
/// literals that exactly name an existing `profiles/<n>.toml` are the possible
/// profile names. The gate keeps a plugin/command/tag word such as `"uhc"`
/// from staging the UHC guest graph for a test that never boots UHC. Literals
/// passed straight to `with_profile*` remain the call scan's job, so
/// `_no_plugins` stages nothing.
pub fn needed_in(root: &Path, files: &[PathBuf]) -> Vec<String> {
    let profile_dirs = [
        root.join("profiles"),
        root.join("crates/testkit/tests/fixtures/profiles"),
    ];
    let mut names = BTreeSet::new();
    let mut profiles = BTreeSet::new();
    for file in files {
        let Ok(text) = fs::read_to_string(file) else {
            continue;
        };
        for (kind, name) in referenced_names(&text) {
            match kind {
                Kind::Wasm => {
                    names.insert(name);
                }
                Kind::Profile => {
                    profiles.insert(name);
                }
            }
        }
        if variable_profile_boot(&text) {
            for (at, literal) in string_literals(&text) {
                // A literal passed straight to `with_profile*` is already covered
                // above, where `_no_plugins` correctly asks for no guest; scanning
                // it again here would stage guests that test deliberately avoids.
                if in_with_profile_arg(&text, at) {
                    continue;
                }
                if profile_toml(&profile_dirs, &literal).is_some() {
                    profiles.insert(literal);
                }
            }
        }
    }
    for profile in profiles {
        if let Some(toml) = profile_toml(&profile_dirs, &profile) {
            names.extend(crate::serve::profile_plugins(&toml));
        }
    }
    names.into_iter().collect()
}

/// `<dirs>/<profile>.toml`, first dir that has it — the same resolution
/// [`needed_in`] applies to `with_profile*` names.
fn profile_toml(dirs: &[PathBuf], profile: &str) -> Option<PathBuf> {
    dirs.iter()
        .map(|d| d.join(format!("{profile}.toml")))
        .find(|p| p.is_file())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `plugin_wasm("n")`: a fixture loaded by name.
    Wasm,
    /// `with_profile*("p")`: a booted profile, whose toml may stage guests.
    Profile,
}

/// `true` when a real `with_profile*` call's first argument is not a plain
/// string literal — the shape of a helper that boots `with_profile(profile)`
/// for a profile name supplied by its caller. Calls with a literal first
/// argument need no widening, `_no_plugins` stages nothing even through a
/// variable, and a longer identifier ending in `with_profile` is not this call.
fn variable_profile_boot(text: &str) -> bool {
    let mut rest = text;
    while let Some(at) = rest.find("with_profile") {
        if rest[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c == '_' || c.is_alphanumeric())
        {
            rest = &rest[at + "with_profile".len()..];
            continue;
        }
        let after = &rest[at + "with_profile".len()..];
        rest = after;
        let ident = after.len().saturating_sub(
            after
                .trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric())
                .len(),
        );
        if &after[..ident] == "_no_plugins" {
            continue;
        }
        let tail = after[ident..].trim_start();
        let Some(open) = tail.strip_prefix('(') else {
            continue;
        };
        if !open.trim_start().starts_with('"') {
            return true;
        }
    }
    false
}

/// `with_profile*("p"` → `Profile(p)` and `plugin_wasm("n"` → `Wasm(n)` in a
/// test source. The scan stops at the first `(`: `plugin_wasm_dir(…)` and
/// `with_profile_no_plugins(…)` are not calls that load a guest (the former
/// names a directory, the latter stages nothing on purpose).
fn referenced_names(text: &str) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    for (prefix, kind) in [("with_profile", Kind::Profile), ("plugin_wasm", Kind::Wasm)] {
        let mut rest = text;
        while let Some(at) = rest.find(prefix) {
            let after = &rest[at + prefix.len()..];
            rest = after;
            let ident = after.len().saturating_sub(
                after
                    .trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric())
                    .len(),
            );
            if kind == Kind::Profile && &after[..ident] == "_no_plugins" {
                continue;
            }
            let tail = after[ident..].trim_start();
            let Some(open) = tail.strip_prefix('(') else {
                continue;
            };
            let Some(q) = open.trim_start().strip_prefix('"') else {
                continue;
            };
            let end = q.find('"').unwrap_or(0);
            if end > 0 {
                out.push((kind, q[..end].to_string()));
            }
        }
    }
    out
}

/// Every string literal in a Rust source, as `(start, body)` where `start` is
/// the byte offset of the literal's first byte. Comments, char literals and
/// lifetimes are skipped, so a profile named only in prose does not count;
/// escapes are kept verbatim, so a literal only matches a profile when it
/// spells the name directly. `b"…"`/`c"…"` contribute their body and raw
/// strings (`r"…"`, `r#"…"#`, `br"…"`) contribute the body between the quotes,
/// so `r#"[…]"#` is not mistaken for an inner string.
fn string_literals(text: &str) -> Vec<(usize, String)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 1usize;
                i += 2;
                while i < b.len() && depth > 0 {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => i = after_char(b, i),
            b'"' => {
                let (body, next) = plain_string(b, i + 1);
                out.push((i, body));
                i = next;
            }
            // `b"…"`/`c"…"`: the letter is the literal's prefix, not its body.
            b'b' | b'c' if b.get(i + 1) == Some(&b'"') => {
                let (body, next) = plain_string(b, i + 2);
                out.push((i, body));
                i = next;
            }
            b'r' if !ident_before(b, i) => match raw_string(b, i) {
                Some((body, next)) => {
                    out.push((i, body));
                    i = next;
                }
                None => i += 1,
            },
            // `br"…"`/`cr"…"`: the raw syntax starts at the `r`.
            b'b' | b'c' if b.get(i + 1) == Some(&b'r') && !ident_before(b, i) => {
                match raw_string(b, i + 1) {
                    Some((body, next)) => {
                        out.push((i, body));
                        i = next;
                    }
                    None => i += 1,
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// `true` when the literal starting at `at` is the first argument of a
/// `with_profile*` call (`with_profile("p")`, `with_profile_no_plugins("p")`,
/// …). Those literals are `referenced_names`' job, which knows `_no_plugins`
/// stages nothing; the literal scan only covers profiles reached through a
/// variable (`boot("p")`, `for p in ["p"]`).
fn in_with_profile_arg(text: &str, at: usize) -> bool {
    let Some(before) = text[..at].trim_end().strip_suffix('(') else {
        return false;
    };
    let before = before.trim_end();
    let ident = before.trim_end_matches(|c: char| c == '_' || c.is_ascii_alphanumeric());
    before[ident.len()..].starts_with("with_profile")
}

/// `ident_before(b, i)`: byte `i` continues an identifier rather than starting
/// a literal prefix (`format!` contains `r`, but not a raw string).
fn ident_before(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
}

/// A plain string body starting at `start` (just past the opening quote).
/// An escaped byte pair is skipped whole, so `\"` does not close it; returns
/// the body verbatim and the index just past the closing quote.
fn plain_string(b: &[u8], start: usize) -> (String, usize) {
    let mut i = start;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return (String::from_utf8_lossy(&b[start..i]).into_owned(), i + 1),
            _ => i += 1,
        }
    }
    (String::from_utf8_lossy(&b[start..]).into_owned(), b.len())
}

/// A raw string whose `r` sits at `r`: `r"…"` or `r#"…"#` (any hash count);
/// returns the body and the index just past the closing hashes. `None` when
/// the `r` starts no raw string.
fn raw_string(b: &[u8], r: usize) -> Option<(String, usize)> {
    let mut open = r + 1;
    while b.get(open) == Some(&b'#') {
        open += 1;
    }
    if b.get(open) != Some(&b'"') {
        return None;
    }
    let hashes = open - r - 1;
    let start = open + 1;
    let mut i = start;
    while i < b.len() {
        if b[i] == b'"' && (1..=hashes).all(|k| b.get(i + k) == Some(&b'#')) {
            return Some((
                String::from_utf8_lossy(&b[start..i]).into_owned(),
                i + 1 + hashes,
            ));
        }
        i += 1;
    }
    Some((String::from_utf8_lossy(&b[start..]).into_owned(), b.len()))
}

/// Index after the char literal or lifetime at `i`, so a `'"'` char does not
/// open a string and `'static` does not swallow code. `'\n'`, `'\''` and
/// `'\u{…}'` have one escape; `'a'` is three bytes.
fn after_char(b: &[u8], i: usize) -> usize {
    if b.get(i + 1) == Some(&b'\\') {
        let mut j = i + 3;
        while j < b.len() && j <= i + 12 {
            if b[j] == b'\'' {
                return j + 1;
            }
            j += 1;
        }
    } else if b.get(i + 1).is_some() && b.get(i + 2) == Some(&b'\'') {
        return i + 3;
    }
    i + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway checkout root: `profiles/<name>.toml` plus whatever the
    /// test writes into it.
    struct Tree(PathBuf);

    impl Tree {
        fn new() -> Self {
            let dir = env::temp_dir().join(format!(
                "beichen-guests-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let t = Tree(dir);
            fs::create_dir_all(t.0.join("profiles")).unwrap();
            t
        }

        fn profile(&self, name: &str, plugins: &str) {
            fs::write(
                self.0.join("profiles").join(format!("{name}.toml")),
                plugins,
            )
            .unwrap();
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, text).unwrap();
            p
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn toolchain_builds_into_the_private_dir() {
        // No override: plain `cargo`, only CARGO_TARGET_DIR.
        let (prog, envs) = toolchain_for(Path::new("/wt/x"), None);
        assert_eq!(prog, "cargo");
        assert_eq!(
            envs,
            vec![(
                "CARGO_TARGET_DIR".to_string(),
                "/wt/x/target/guests".to_string()
            )]
        );
        // Explicit bin (the remote gate's BEICHEN_PLUGIN_TOOLCHAIN_BIN):
        // that toolchain's cargo AND rustc, so host-side build scripts and
        // proc macros compile under the same toolchain.
        let (prog, envs) = toolchain_for(Path::new("/wt/x"), Some("/tool/bin"));
        assert_eq!(prog, "/tool/bin/cargo");
        assert!(envs.contains(&(
            "CARGO_TARGET_DIR".to_string(),
            "/wt/x/target/guests".to_string()
        )));
        assert!(envs.contains(&("RUSTC".to_string(), "/tool/bin/rustc".to_string())));
    }

    #[test]
    fn profiles_map_to_their_plugin_lists() {
        let t = Tree::new();
        t.profile("probe", "plugins = [\"probe\"]\n");
        t.profile("uhc", "plugins = [\n  \"uhc\",\n]\n");
        t.profile("vanilla", "plugins = []\n");
        let file = t.file(
            "t.rs",
            "TestServer::with_profile(\"probe\")?;\n\
             TestServer::with_profile(\"uhc\")?;\n\
             TestServer::with_profile(\"vanilla\")?;\n",
        );
        assert_eq!(needed_in(&t.0, &[file]), vec!["probe", "uhc"]);
    }

    #[test]
    fn direct_wasm_and_variants_count_but_no_plugins_and_dirs_do_not() {
        let t = Tree::new();
        t.profile("meetups", "plugins = [\"meetups\"]\n");
        let file = t.file(
            "t.rs",
            "plugin_wasm(\"handlers\");\n\
             plugin_wasm_dir(&root);\n\
             TestServer::with_profile_over_world_copy(\"meetups\", uhcmundo12());\n\
             TestServer::with_profile_seed(\"meetups\", 7);\n\
             TestServer::with_profile_no_plugins(\"meetups\");\n",
        );
        // `plugin_wasm_dir(&root)` names a dir; `_no_plugins` stages nothing.
        // `meetups` is still required by the staging variants.
        assert_eq!(needed_in(&t.0, &[file]), vec!["handlers", "meetups"]);
    }

    #[test]
    fn fixture_profiles_resolve_outside_the_repo_profile_dir() {
        let t = Tree::new();
        let fixtures = t.0.join("crates/testkit/tests/fixtures/profiles");
        fs::create_dir_all(&fixtures).unwrap();
        fs::write(fixtures.join("test-staged.toml"), "plugins = [\"probe\"]\n").unwrap();
        let file = t.file(
            "t.rs",
            "TestServer::with_profile_dir(\"test-staged\", fixtures_dir());\n",
        );
        assert_eq!(needed_in(&t.0, &[file]), vec!["probe"]);
    }

    /// A profile booted through a variable — the file's `boot` helper calls
    /// `TestServer::with_profile(profile)`, and a loop supplies
    /// `for profile in ["meetups", "uhc"] { boot(profile); }` — names the
    /// profile only as a string literal. The
    /// scan must still find it: `crates/testkit/tests/paper_fixes.rs` boots
    /// `meetups` this way, and precheck used to build no meetups guests for
    /// it. A literal that matches no `profiles/<name>.toml` stays ignored, and
    /// a comment naming a profile is not a string literal at all.
    #[test]
    fn profile_literals_in_boot_loops_count() {
        let t = Tree::new();
        t.profile("meetups", "plugins = [\"meetups\", \"vanish\"]\n");
        t.profile("uhc", "plugins = [\"uhc\"]\n");
        let file = t.file(
            "t.rs",
            "fn boot(profile: &str) {\n\
                 let _ = TestServer::with_profile(profile);\n\
             }\n\
             for profile in [\"meetups\", \"uhc\"] {\n\
                 let mut srv = boot(profile);\n\
             }\n\
             let unrelated = \"not-a-profile\";\n\
             // A comment naming \"meetups\" is not a string.\n",
        );
        assert_eq!(needed_in(&t.0, &[file]), vec!["meetups", "uhc", "vanish"]);
    }

    #[test]
    fn string_literals_skip_comments_chars_and_raw_delimiters() {
        let text = r##"
// "meetups"
/* outer /* nested "uhc" */ still a comment */
let a = "probe";
let q = '"';
let c = '\'';
let r = r#"["x"]"#;
"##;
        let bodies: Vec<String> = string_literals(text).into_iter().map(|(_, b)| b).collect();
        assert_eq!(bodies, vec!["probe", "[\"x\"]"]);
    }

    #[test]
    fn variable_boot_detection_requires_a_real_nonliteral_call() {
        assert!(variable_profile_boot("TestServer::with_profile(profile)"));
        assert!(variable_profile_boot(
            "TestServer::with_profile_dir(profile, fixtures)"
        ));
        assert!(!variable_profile_boot("TestServer::with_profile(\"uhc\")"));
        assert!(!variable_profile_boot(
            "TestServer::with_profile_no_plugins(profile)"
        ));
        assert!(!variable_profile_boot(
            "fn setup_with_profile(profile: &str) {}"
        ));
        assert!(!variable_profile_boot("some_with_profile(profile)"));
    }

    #[test]
    fn profile_word_without_a_boot_stages_nothing() {
        let t = Tree::new();
        t.profile("uhc", "plugins = [\"uhc\"]\n");
        let file = t.file("t.rs", "d.literal(\"uhc\");\n");
        assert!(needed_in(&t.0, &[file]).is_empty());
    }

    #[test]
    fn lexer_covers_prefixes_escapes_raw_hashes_and_lifetimes() {
        let text = r####"
let plain = "probe";
let escaped = "a\"b";
let byte = b"byte";
let cstr = c"cstr";
let raw0 = r"raw0";
let raw2 = r##"a"#b"##;
let raw_byte = br#"byte-raw"#;
fn borrowed<'a>(x: &'a str) -> &'static str { x }
let q = '"';
let backslash = '\\';
let unicode = '\u{1f600}';
"####;
        let bodies: Vec<String> = string_literals(text).into_iter().map(|(_, b)| b).collect();
        assert_eq!(
            bodies,
            vec![
                "probe", "a\\\"b", "byte", "cstr", "raw0", "a\"#b", "byte-raw"
            ]
        );
    }

    #[test]
    fn in_with_profile_arg_requires_the_exact_call_name() {
        assert!(in_with_profile_arg("with_profile(\"p\")", 13));
        assert!(in_with_profile_arg("with_profile_no_plugins(\"p\")", 24));
        assert!(!in_with_profile_arg("some_with_profile(\"p\")", 18));
        assert!(!in_with_profile_arg("boot(\"p\")", 5));
    }

    /// `with_profile_no_plugins` deliberately stages nothing: its literal is
    /// not a boot and must not contribute guests through the literal scan.
    #[test]
    fn no_plugins_literal_stages_nothing() {
        let t = Tree::new();
        t.profile("uhc", "plugins = [\"uhc\"]\n");
        let file = t.file("t.rs", "TestServer::with_profile_no_plugins(\"uhc\");\n");
        assert!(needed_in(&t.0, &[file]).is_empty());
    }

    #[test]
    fn missing_files_and_unknown_profiles_need_no_guest() {
        let t = Tree::new();
        let file = t.file("t.rs", "TestServer::with_profile(\"not-a-profile\");\n");
        assert!(needed_in(&t.0, &[file, t.0.join("gone.rs")]).is_empty());
    }
}
