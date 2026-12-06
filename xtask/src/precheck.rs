//! `precheck` — the cross-cutting checks a worker runs before reporting a branch done.
//!
//! Workers test their own files; the gate found the rest 35 minutes later (2026-10-16: an
//! unparsable `coverage/blocks.toml`, stale mob guard tables, a vanilla ledger entry left
//! CHANGED). These checks are the invariants every branch can break, in a few minutes:
//!
//! 1. `cargo check --workspace --all-targets`, `cargo check -p beichen-server --no-default-features`,
//!    and (on Unix) `cargo check --manifest-path fuzz/Cargo.toml` with no warning or error in the
//!    repo's crates;
//! 2. the registry/data invariant tests (coverage matrix, mob metadata guards, every ported mob,
//!    loot tables, worldgen feature/surface decoding);
//! 3. `ledger check --drain` reports no vanilla `CHANGED` outside the active drain batch —
//!    the same verdict the wave's ledger gate makes (Paper-side rows are a separate stream);
//! 4. the branch's own blast radius, from `git merge-base HEAD origin/main` (falling back to
//!    the local `main`, and skipped with a note when neither ref exists) and
//!    `git diff --name-only` over it — the working tree against the base, so uncommitted edits and
//!    new files count too. The gate twice found a test the worker could have run
//!    (2026-10-21: wave70 changed `profiles/meetups.toml` after its last `cargo test -p
//!    beichen-paper --lib`, which pins that profile; wave72 changed the mob pickup band and never
//!    ran `crates/testkit/tests/villager_inventory.rs`), so precheck now selects:
//!    a. `cargo test -p <crate> --lib` for every workspace crate whose files changed — `--bins` for a
//!       crate without a `src/lib.rs` (`xtask`, whose gate/precheck unit tests live in its bin
//!       target), because `--lib` there is a cargo error and the crate would select nothing.
//!       `profiles/*.toml` maps to the crates that read that file (`include_str!` or a path
//!       literal, found by grep), because the profile's own tests live there, not under
//!       `profiles/`;
//!    b. every testkit test the branch changed: a top-level file (its own binary) or a module
//!       `crates/testkit/tests/<binary>/<module>.rs` (`--test <binary> <module>::`), mapped by
//!       `testkit_layout` from `crates/testkit/tests/domains.tsv`;
//!    c. the testkit tests that mention a symbol from the changed hunks: the identifiers written in
//!       the changed code lines and the item each hunk opens in, grepped as whole words in
//!       `crates/testkit/tests/`. A test is about the change when it names such an identifier
//!       itself (`mob_pickup_pass`) or carries one of their words in its header comment or a `fn`
//!       name (the word `pickup` in "Villager inventory pickup"); a word only found deep in its
//!       body is a coincidence. Words shared by more than `KEYWORD_DF_CAP` tests are plumbing, and
//!       at most `SELECT_CAP` files run. Each choice prints with the keywords that made it.
//!
//! Every check runs and reports `precheck: <name> PASS|FAIL`; the exit code is 1 when any failed.
//!
//! Guest wasm is loaded by tests as data, never rebuilt by `cargo test`, and `plugins/target` is
//! shared across worktrees — so precheck pins `BEICHEN_PLUGIN_WASM_DIR` to this checkout's private
//! `target/guests` (see `xtask::guests`), builds the guests the step-4 tests read from THIS tree
//! (`precheck: guests <names>` / FAIL), and sets `BEICHEN_REQUIRE_PLUGIN_WASM=1` so a missing guest
//! fails instead of skipping.
//!
//! Step 4 is the *minimum* a branch must run, not the maximum: it cannot see a test that reaches
//! the change through a path it does not name, and the gate still runs the whole suite.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::testkit_layout::{Layout, Selector};
use crate::Res;

/// Invariant test binaries: (package, cargo target selector). Each runs as its own `cargo test`
/// call, because `--test X` applies to every selected package.
const INVARIANT_TESTS: &[(&str, &[&str])] = &[
    ("mc-data", &["--test", "coverage"]),
    ("beichen-player", &["--lib"]),
    ("mc-loot", &["--tests"]),
    ("mc-worldgen", &["--test", "features", "--test", "surface"]),
    ("beichen-plugin-host", &["--test", "wit_surface"]),
];

/// The integration branch every slice targets, with the local copy as fallback for checkouts
/// without the remote. The diff always runs against this merge base — never against a `wt/*`
/// ref (see [`merge_base`]).
const BASE_REFS: &[&str] = &["origin/main", "main"];

/// A word found in more test files than this is shared plumbing (`item`, `mob`, `server`) rather
/// than a signal: the tests that match it are unrelated to the change.
const KEYWORD_DF_CAP: usize = 30;

/// Most testkit test files step 4(c) runs. Past this a selection stops being cheap, and the gate's
/// full suite is the right tool.
const SELECT_CAP: usize = 15;

/// Testkit tests the invariant steps already run (by module or top-level name); step 4 does not repeat them.
const INVARIANT_TESTKIT: &[&str] = &["mobs_passive", "features", "entity_tags"];

pub fn precheck(args: &[String]) -> Res<i32> {
    // `--select` prints step 4's selection and exits: the cheap way to ask "did precheck pick the
    // test for my change?" without paying for the workspace check.
    let mut select_only = false;
    let mut base: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--select" => select_only = true,
            "--base" => {
                let Some(v) = it.next() else {
                    return Err("precheck --base needs a ref (e.g. --base origin/wt/w84int)".to_string());
                };
                base = Some(v.clone());
            }
            other => {
                return Err(format!(
                    "precheck takes no arguments (or --select / --base <ref>), got '{other}'"
                ))
            }
        }
    }
    let base = base.as_deref();
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    // Guest resolution is pinned to this checkout's private target (see
    // xtask::guests): the tests below must exercise this tree's guests, and a
    // missing one fails loudly instead of loading whatever `plugins/target`
    // — a shared link across worktrees — last built.
    crate::guests::pin(&root);
    if select_only {
        let steps = selection(&root, base)?;
        if steps.is_empty() {
            println!("precheck: no crate unit tests or testkit tests selected");
        }
        for step in &steps {
            println!("precheck: branch {} ({})", step.name, step.why);
        }
        return Ok(0);
    }
    let mut failed: Vec<String> = Vec::new();

    let (eula_code, eula_out) = capture(
        "cargo",
        &["run", "-q", "-p", "beichen-vanilla-extract", "--", "check-eula"],
        &root,
    )?;
    report(
        "eula",
        eula_code == 0,
        &eula_out.lines().collect::<Vec<_>>(),
        &mut failed,
    );

    let check = capture("cargo", &["check", "--workspace", "--all-targets", "--message-format", "short"], &root)?;
    let diagnostics: Vec<&str> = check.1.lines().filter(|l| crate::gate::is_check_diagnostic(l)).collect();
    report("check", check.0 == 0 && diagnostics.is_empty(), &diagnostics, &mut failed);

    let check_no_default = capture(
        "cargo",
        &[
            "check",
            "-p",
            "beichen-server",
            "--no-default-features",
            "--message-format",
            "short",
        ],
        &root,
    )?;
    let mut no_default_diags: Vec<&str> = check_no_default
        .1
        .lines()
        .filter(|l| crate::gate::is_check_diagnostic(l))
        .collect();
    if check_no_default.0 != 0 && no_default_diags.is_empty() {
        no_default_diags = check_no_default
            .1
            .lines()
            .filter(|l| l.contains("error"))
            .collect();
    }
    report(
        "check no-default-features",
        check_no_default.0 == 0 && no_default_diags.is_empty(),
        &no_default_diags,
        &mut failed,
    );

    #[cfg(unix)]
    {
        let (fuzz_code, fuzz_out) = capture(
            "cargo",
            &[
                "check",
                "--manifest-path",
                "fuzz/Cargo.toml",
                "--message-format",
                "short",
            ],
            &root,
        )?;
        let fuzz_diags: Vec<&str> = fuzz_out
            .lines()
            .filter(|l| l.contains("error") || l.starts_with("fuzz"))
            .collect();
        report("fuzz check", fuzz_code == 0, &fuzz_diags, &mut failed);
    }
    #[cfg(not(unix))]
    {
        println!(
            "precheck: fuzz check SKIP (non-Unix host: libfuzzer-sys requires a C++ toolchain, honoring the Windows GNU no-cc invariant)"
        );
    }
    let (rustc_code, rustc) = capture("rustc", &["-vV"], &root)?;
    let _host = rustc.lines().find_map(|line| line.strip_prefix("host: "))
        .filter(|_| rustc_code == 0)
        .ok_or("rustc -vV did not report a host triple")?;

    for (pkg, selector) in INVARIANT_TESTS {
        let mut a: Vec<&str> = vec!["test", "--no-fail-fast", "-p", pkg];
        a.extend_from_slice(selector);
        let (code, out) = capture("cargo", &a, &root)?;
        report(&format!("tests {pkg}"), code == 0, &test_failures(&out), &mut failed);
    }
    let layout = Layout::load(&root)?;
    for name in INVARIANT_TESTKIT {
        let label = format!("tests beichen-testkit {name}");
        let Some(sel) = layout.selector_named(name) else {
            let why = format!("no testkit test named `{name}`");
            report(&label, false, &[why.as_str()], &mut failed);
            continue;
        };
        let mut args: Vec<&str> = vec!["test", "--no-fail-fast", "-p", "beichen-testkit"];
        let selector = sel.cargo_args();
        args.extend(selector.iter().map(String::as_str));
        let (code, out) = capture("cargo", &args, &root)?;
        report(&label, code == 0, &test_failures(&out), &mut failed);
    }

    // A top-level testkit file the table does not name is built by no binary (`autotests = false`):
    // it would pass every check unseen. The table, the module files, the generated mains and the manifest
    // must agree.
    let problems = layout.problems()?;
    report("testkit layout", problems.is_empty(), &problems.iter().map(String::as_str).collect::<Vec<_>>(), &mut failed);

    // Step 4: what this branch changed, so the gate cannot be the first to run it.
    let steps = selection(&root, base)?;
    for step in &steps {
        println!("precheck: branch {} ({})", step.name, step.why);
    }

    // The guests the selected test binaries load, built from THIS tree into
    // the pinned private target — `plugins/target` is shared across worktrees
    // and `cargo test` never rebuilds a wasm it loads as data (2026-11-18:
    // plugin_data_files failed on a stale probe.wasm from another worktree).
    let guest_files: Vec<PathBuf> = steps.iter().flat_map(|s| s.files.iter().cloned()).collect();
    match crate::guests::ensure_built(&root, &guest_files) {
        Ok(names) if !names.is_empty() => println!("precheck: guests built: {}", names.join(", ")),
        Ok(_) => {}
        Err(e) => report("guests", false, &[e.as_str()], &mut failed),
    }
    for step in &steps {
        let args = step.argv();
        let (code, out) = capture("cargo", &args, &root)?;
        report(&step.name, code == 0, &test_failures(&out), &mut failed);
    }

    if failed.is_empty() {
        println!("precheck: PASS");
        Ok(0)
    } else {
        println!("precheck: FAIL {}", failed.join(", "));
        Ok(1)
    }
}

/// One selected step of the branch's blast radius: a crate's unit tests, or one testkit test.
struct Step {
    /// `unit tests <crate>` / `test <name>`, also the PASS/FAIL label.
    name: String,
    why: String,
    pkg: String,
    /// `--lib`, or `--test <binary>` with an optional `<module>::` filter.
    selector: Vec<String>,
    /// The test sources this step compiles, for the guest scan (`guests::ensure_built`).
    files: Vec<PathBuf>,
}

impl Step {
    fn argv(&self) -> Vec<&str> {
        let mut a = vec!["test", "--no-fail-fast", "-p", self.pkg.as_str()];
        a.extend(self.selector.iter().map(String::as_str));
        a
    }
}

/// Step 4: what the branch changed, and therefore what it must run.
fn selection(root: &Path, base: Option<&str>) -> Res<Vec<Step>> {
    let Some((base_ref, base_sha)) = merge_base(root, base)? else {
        println!("precheck: selection skipped (this checkout has no {} ref)", BASE_REFS[0]);
        return Ok(Vec::new());
    };
    // `git diff <base>` compares the base to the working tree: the branch's commits plus anything
    // still uncommitted, which is what a worker iterating locally has. A gate checkout is clean, so
    // there it is exactly `git diff <base> HEAD`.
    let (code, out) = capture("git", &["diff", "--name-only", &base_sha], root)?;
    if code != 0 {
        println!("precheck: selection skipped (git diff against {base_ref} failed)");
        return Ok(Vec::new());
    }
    let mut changed: Vec<String> = out.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
    // A new test file is not in any diff yet; `ls-files --others` is how it gets selected.
    let (_, untracked) = capture("git", &["ls-files", "--others", "--exclude-standard"], root)?;
    for f in untracked.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !changed.iter().any(|c| c == f) {
            changed.push(f.to_string());
        }
    }
    changed.sort();
    let short = base_sha.get(..8).unwrap_or(&base_sha);
    println!("precheck: branch changes {} file(s) vs {base_ref} ({short})", changed.len());
    let packages = crate_packages(root)?;

    // (a) unit tests of every changed crate; a profile maps to the crates that read it.
    let mut lib: BTreeSet<(String, String)> = BTreeSet::new();
    for file in &changed {
        if let Some(dir) = crate_dir(file) {
            if let Some(pkg) = packages.get(&dir) {
                lib.insert((dir, pkg.clone()));
            }
        }
        if let Some(profile) = file.strip_prefix("profiles/") {
            if !profile.ends_with(".toml") {
                continue;
            }
            let users = profile_readers(root, profile, &packages)?;
            if users.is_empty() {
                println!("precheck: profile {profile} is read by no crate; nothing to select for it");
            }
            for dir in users {
                if let Some(pkg) = packages.get(&dir) {
                    lib.insert((dir, pkg.clone()));
                }
            }
        }
    }

    // (b) the testkit tests the branch changed: a top-level file, or a module of a domain binary.
    let layout = Layout::load(root)?;
    let mut tests: BTreeMap<Selector, String> = BTreeMap::new();
    for file in &changed {
        if let Some(sel) = layout.selector_for_path(file) {
            tests.insert(sel, "changed by this branch".to_string());
        }
    }

    // (c) the testkit tests that mention a symbol from the changed hunks.
    for (sel, why) in keyword_tests(root, &layout, &base_sha, &changed, &tests)? {
        tests.insert(sel, why);
    }

    let invariant: Vec<Selector> = INVARIANT_TESTKIT.iter().filter_map(|n| layout.selector_named(n)).collect();
    let mut steps = Vec::new();
    for (dir, pkg) in lib {
        // `cargo check --all-targets` above already proves it compiles; a crate with no unit tests
        // would only add an empty step. The invariant steps cover their own `--lib` runs.
        let Some(selector) = unit_test_selector(root, &dir) else { continue };
        if INVARIANT_TESTS.iter().any(|(p, sel)| *p == pkg && sel.contains(&selector)) {
            continue;
        }
        steps.push(Step {
            name: format!("unit tests {pkg}"),
            why: format!("{dir} changed"),
            pkg,
            selector: vec![selector.into()],
            files: Vec::new(),
        });
    }
    for (sel, why) in tests {
        if invariant.contains(&sel) {
            continue;
        }
        steps.push(Step {
            name: format!("test {}", sel.label()),
            why,
            pkg: "beichen-testkit".into(),
            selector: sel.cargo_args(),
            files: layout.files(&sel),
        });
    }
    Ok(steps)
}

/// `(base ref, merge-base sha)` for the diff that selects tests.
///
/// `explicit` wins (`--base <ref>`). Otherwise the base is the merge base with the integration
/// branch every slice targets — `origin/main`, then the local `main` (a gate lane's
/// detached checkout may not know the remote). `origin/wt/w*int` refs are deliberately NOT
/// consulted: a stale one (`w86int`, ~9.3k files behind) was picked as "nearest" on 2026-11-17,
/// and the diff against its ancient merge base failed the ledger step and selected unrelated
/// tests for two workers. `None` when neither ref exists (a bare clone), which skips selection
/// with a note rather than failing.
fn merge_base(root: &Path, explicit: Option<&str>) -> Res<Option<(String, String)>> {
    if let Some(r) = explicit {
        let (code, out) = capture("git", &["merge-base", "HEAD", r], root)?;
        let sha = out.trim().to_string();
        if code == 0 && sha.len() == 40 {
            return Ok(Some((r.to_string(), sha)));
        }
        return Err(format!("--base {r}: not a ref, or not an ancestor of HEAD"));
    }
    for r in BASE_REFS {
        let (code, out) = capture("git", &["merge-base", "HEAD", r], root)?;
        let sha = out.trim().to_string();
        if code == 0 && sha.len() == 40 {
            println!("precheck: base {r}");
            return Ok(Some(((*r).to_string(), sha)));
        }
    }
    Ok(None)
}

/// Crate directory holding `file`: a base crate, a game library, or `xtask`.
fn crate_dir(file: &str) -> Option<String> {
    let mut parts = file.split('/');
    match (parts.next(), parts.next()) {
        (Some("crates"), Some(d)) => Some(format!("crates/{d}")),
        (Some("xtask"), _) => Some("xtask".to_string()),
        (Some("plugins"), Some("lib")) => parts.next().map(|d| format!("plugins/lib/{d}")),
        _ => None,
    }
}

/// Crate directory (relative to the repo root, as `crate_dir` returns it) → package name.
fn crate_packages(root: &Path) -> Res<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for prefix in ["crates", "plugins/lib"] {
        let crates = root.join(prefix);
        if !crates.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&crates).map_err(|e| format!("readdir {}: {e}", crates.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let dir = entry.file_name().to_string_lossy().into_owned();
            if let Some(name) = package_name(&entry.path().join("Cargo.toml"))? {
                out.insert(format!("{prefix}/{dir}"), name);
            }
        }
    }
    if let Some(name) = package_name(&root.join("xtask/Cargo.toml"))? {
        out.insert("xtask".to_string(), name);
    }
    Ok(out)
}

fn package_name(manifest: &Path) -> Res<Option<String>> {
    let Ok(text) = fs::read_to_string(manifest) else { return Ok(None) };
    let value: toml::Value = text.parse().map_err(|e| format!("parse {}: {e}", manifest.display()))?;
    Ok(value.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str()).map(str::to_string))
}

/// Every crate whose sources read `profiles/<profile>` — an `include_str!` or a path literal, as
/// `beichen-paper` does for `profiles/meetups.toml`. That crate holds the profile's tests.
fn profile_readers(root: &Path, profile: &str, packages: &BTreeMap<String, String>) -> Res<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for dir in packages.keys() {
        let mut files = Vec::new();
        walk_rs(&root.join(dir).join("src"), &mut files)?;
        walk_rs(&root.join(dir).join("tests"), &mut files)?;
        if files.iter().any(|f| fs::read_to_string(f).is_ok_and(|t| t.contains(profile))) {
            out.insert(dir.clone());
        }
    }
    Ok(out)
}

/// The cargo target selector that runs this crate's unit tests, or `None` when it has none.
///
/// A library crate is `--lib`. A binary crate (`xtask`: no `src/lib.rs`) keeps its unit tests in the
/// bin target's module tree, so `--lib` there is a cargo error and `--bins` is what runs them —
/// without this, a branch that only touched `xtask/src/` selected nothing at all and its own unit
/// tests (the gate's parser and verdict functions live there) never ran before the gate.
fn unit_test_selector(root: &Path, dir: &str) -> Option<&'static str> {
    let crate_root = root.join(dir);
    let (selector, src) = if crate_root.join("src/lib.rs").is_file() {
        ("--lib", crate_root.join("src"))
    } else {
        ("--bins", crate_root.join("src"))
    };
    let mut files = Vec::new();
    if walk_rs(&src, &mut files).is_err() {
        return None;
    }
    files.iter().any(|f| fs::read_to_string(f).is_ok_and(|t| t.contains("#[test]"))).then_some(selector)
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) -> Res<()> {
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let ty = entry.file_type().map_err(|e| format!("stat {}: {e}", path.display()))?;
        if ty.is_dir() {
            walk_rs(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    Ok(())
}

/// Step 4(c): score every testkit test source (a top-level file, or a module of a domain binary)
/// against the identifiers the diff touched and return at most `SELECT_CAP` of them, each with the
/// keywords that chose it.
///
/// A keyword counts for more where a test's intent lives: the file header (`//!` lines that say
/// what the test is about) 4x, its `fn` lines 3x, its body 1x. That is the difference between
/// `villager_inventory` ("Villager inventory pickup") and an unrelated test that mentions
/// `pickup` in passing.
fn keyword_tests(
    root: &Path,
    layout: &Layout,
    base_sha: &str,
    changed: &[String],
    taken: &BTreeMap<Selector, String>,
) -> Res<Vec<(Selector, String)>> {
    let weights = keyword_weights(root, base_sha, changed)?;
    if weights.is_empty() {
        return Ok(Vec::new());
    }
    let mut texts: Vec<Test> = Vec::new();
    for (sel, path) in layout.sources() {
        let text = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        texts.push(Test::parse(sel, &text));
    }
    // Keep the words that identify the change: present in some test, absent from most.
    let mut kept: Vec<(&String, Keyword, usize)> = Vec::new();
    for (word, kw) in &weights {
        let df = texts.iter().filter(|t| t.count(word) > 0).count();
        if df > 0 && df <= KEYWORD_DF_CAP {
            kept.push((word, *kw, df));
        }
    }
    if kept.is_empty() {
        return Ok(Vec::new());
    }
    // Deterministic order (rarest first) so the printed reasons are stable between runs.
    kept.sort_by(|a, b| (a.2, a.0).cmp(&(b.2, b.0)));
    let mut score: BTreeMap<Selector, (u32, bool, Vec<String>)> = BTreeMap::new();
    for (word, kw, _) in &kept {
        for test in &texts {
            let Some((n, mult)) = test.best(word) else { continue };
            let e = score.entry(test.sel.clone()).or_default();
            e.0 += kw.weight * mult * n.min(3) as u32;
            // A word that only shows up in a test's body is a coincidence: `pickup` appears eight
            // times in `paper_fixes` as `pickup_delay`, Paper's despawn knob, which this change
            // does not touch. The test is about the change when the diff names the identifier
            // itself (`mob_pickup_pass`) or the word is in the test's header comment or a fn name
            // ("Villager inventory pickup").
            e.1 |= (kw.named && kw.weight >= 3) || mult >= 3;
            e.2.push(format!("{word}×{n}"));
        }
    }
    let mut ranked: Vec<(Selector, u32, Vec<String>)> =
        score.into_iter().filter(|(_, (_, strong, _))| *strong).map(|(n, (s, _, why))| (n, s, why)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.retain(|(sel, _, _)| !taken.contains_key(sel));
    if ranked.len() > SELECT_CAP {
        println!("precheck: keyword selection keeps {SELECT_CAP} of {} matching tests", ranked.len());
        ranked.truncate(SELECT_CAP);
    }
    Ok(ranked
        .into_iter()
        .map(|(sel, _, why)| {
            let mut why = why;
            why.truncate(3);
            (sel, format!("keyword {}", why.join(", ")))
        })
        .collect())
}

/// One testkit test file, split where its meaning is: the header comment, the `fn` lines, the body.
struct Test {
    sel: Selector,
    header: String,
    fns: String,
    body: String,
}

impl Test {
    fn parse(sel: Selector, text: &str) -> Test {
        let (mut header, mut fns, mut body) = (String::new(), String::new(), String::new());
        let mut in_header = true;
        for line in text.lines() {
            let s = line.trim();
            if in_header {
                if s.starts_with("//") {
                    header.push_str(&s.to_lowercase());
                    header.push('\n');
                    continue;
                }
                if s.is_empty() || s.starts_with("#[") || s.starts_with("use ") || s.starts_with("mod ") {
                    continue;
                }
                in_header = false;
            }
            if s.starts_with("fn ") || s.starts_with("pub fn ") {
                fns.push_str(&s.to_lowercase());
                fns.push('\n');
            }
            body.push_str(&s.to_lowercase());
            body.push('\n');
        }
        Test { sel, header, fns, body }
    }

    /// `(occurrences, weight)` at the most meaningful section `word` appears in.
    fn best(&self, word: &str) -> Option<(usize, u32)> {
        for (section, mult) in [(&self.header, 4), (&self.fns, 3), (&self.body, 1)] {
            let n = word_count(section, word);
            if n > 0 {
                return Some((n, mult));
            }
        }
        None
    }

    fn count(&self, word: &str) -> usize {
        word_count(&self.header, word) + word_count(&self.fns, word) + word_count(&self.body, word)
    }
}

/// A word the diff puts in a test's reach.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Keyword {
    /// 4 for a hunk's enclosing item, 3 for an identifier written in a changed line, 1 for a word
    /// split out of one.
    weight: u32,
    /// The diff writes this identifier itself (`mob_pickup_pass`), not only as part of a longer name.
    named: bool,
}

/// Symbols the diff touched → how strongly each one names the change.
///
/// A named identifier is one the diff writes verbatim: the item a hunk opens in (4), a definition it
/// adds or removes or any other identifier written like a symbol (3) — `mob_pickup_pass`,
/// `ITEM_PICKUP_REACH`, `getBoundingBox`. A word is a piece split out of one (1): `pickup` from
/// `mob_pickup_pass`, which a test tends to carry in its header rather than verbatim.
///
/// Plain lowercase words in a code line do not count. They are the identifiers every file has
/// (`set`, `args`, `files`, `value`), and on the 2026-10-22 wave-72 diff they buried the real
/// signal (`pickup`) under 15 unrelated tests.
fn keyword_weights(root: &Path, base_sha: &str, files: &[String]) -> Res<BTreeMap<String, Keyword>> {
    let mut weights: BTreeMap<String, Keyword> = BTreeMap::new();
    for file in files {
        // Test files are selected by name in step 4(b); their text would only match itself. And the
        // harness (`xtask/`) is not the game: its vocabulary — `merge`, `header`, `usage` — is not a
        // signal for a gameplay test, and its own tests are selected by name in step 4(a).
        if !file.ends_with(".rs") || file.starts_with("crates/testkit/tests/") || !file.starts_with("crates/") {
            continue;
        }
        let (code, diff) = capture("git", &["diff", "-U0", base_sha, "--", file], root)?;
        if code != 0 {
            continue;
        }
        for line in diff.lines() {
            if let Some(rest) = line.strip_prefix("@@") {
                // `@@ -a,b +c,d @@ fn enclosing_item(...)`: the item the change lands in.
                if let Some((_, ctx)) = rest.split_once("@@") {
                    add_definitions(ctx, 4, &mut weights);
                }
            } else if (line.starts_with('+') || line.starts_with('-')) && !line.starts_with("+++") && !line.starts_with("---") {
                let body = &line[1..];
                if body.trim_start().starts_with("//") {
                    continue;
                }
                add_definitions(body, 3, &mut weights);
                let mut start = None;
                for (i, c) in body.char_indices().chain(std::iter::once((body.len(), ' '))) {
                    if c.is_alphanumeric() || c == '_' {
                        start.get_or_insert(i);
                        continue;
                    }
                    let Some(from) = start.take() else { continue };
                    let ident = &body[from..i];
                    // `foo.bar_baz()` is a std method call, not something this branch named.
                    let method = body[..from].ends_with('.');
                    if !method && looks_like_symbol(ident) {
                        add_symbol(ident, 3, &mut weights);
                    }
                }
            }
        }
    }
    Ok(weights)
}

/// `fn <name>`, `struct <name>`, … in `text`, each as a symbol worth 2 more than `weight`.
fn add_definitions(text: &str, weight: u32, out: &mut BTreeMap<String, Keyword>) {
    for keyword in ["fn", "struct", "enum", "trait", "const", "static", "type", "impl", "mod"] {
        for (i, _) in text.match_indices(keyword) {
            let rest = &text[i + keyword.len()..];
            let Some(name) = rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty()) else {
                continue;
            };
            // The match must be the whole word (`fn` in `offset` is not a definition).
            if !text[..i].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_')) {
                continue;
            }
            add_symbol(name, weight + 1, out);
        }
    }
}

fn add_symbol(name: &str, weight: u32, out: &mut BTreeMap<String, Keyword>) {
    if name.len() < 3 || !name.starts_with(|c: char| c.is_alphabetic()) {
        return;
    }
    let name = name.to_lowercase();
    if is_rust_word(&name) {
        return;
    }
    out.entry(name.clone()).and_modify(|k| k.weight = k.weight.max(weight)).or_insert(Keyword { weight, named: true });
    for word in split_ident(&name) {
        // A word that is also written verbatim somewhere in the diff stays named.
        let named = out.get(&word).is_some_and(|k| k.named);
        out.entry(word).and_modify(|k| k.weight = k.weight.max(1)).or_insert(Keyword { weight: 1, named });
    }
}

/// An identifier written like a name the tests would mention: `mob_pickup_pass`,
/// `ITEM_PICKUP_REACH`, `getBoundingBox`.
fn looks_like_symbol(ident: &str) -> bool {
    ident.len() >= 5
        && ident.starts_with(|c: char| c.is_alphabetic())
        && (ident.contains('_') || ident.chars().skip(1).any(char::is_uppercase))
}

/// Rust's own vocabulary and the std names a diff always carries: it says nothing about what a
/// test exercises.
fn is_rust_word(word: &str) -> bool {
    const RUST: &[&str] = &[
        // language keywords
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false",
        "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
        "self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while",
        // std types and traits
        "arc", "btreemap", "btreeset", "cstring", "hashmap", "hashset", "mutex", "option", "pathbuf", "rc",
        "result", "rwlock", "string", "vec", "vecdeque", "display", "debug", "default", "clone", "copy",
        "partial_eq", "send", "sync", "sized", "iterator", "serde_json", "serde", "toml",
        // ubiquitous std methods
        "and_then", "as_mut", "as_ref", "as_str", "assert", "assert_eq", "assert_ne", "collect", "extend",
        "from_iter", "from_str", "from_utf8", "into_iter", "is_empty", "is_err", "is_none", "is_ok", "is_some",
        "iter_mut", "map_err", "read_dir", "read_to_string", "to_lowercase", "to_owned", "to_string",
        "to_uppercase", "try_from", "try_into", "unwrap", "unwrap_or", "unwrap_or_default", "unwrap_or_else",
        "write_all",
    ];
    RUST.contains(&word)
}

/// `mob_pickup_pass` / `getBoundingBox` → the words worth grepping (`pickup`, `bounding`).
fn split_ident(ident: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in ident.chars() {
        if c == '_' || c == ':' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase();
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words.retain(|w| w.len() >= 4);
    words
}

/// Occurrences of `word` in the lowercased `hay` on word boundaries (`_` separates words).
fn word_count(hay: &str, word: &str) -> usize {
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric());
    let mut n = 0;
    for (i, _) in hay.match_indices(word) {
        let before = hay[..i].chars().next_back();
        let after = hay[i + word.len()..].chars().next();
        if !is_word(before) && !is_word(after) {
            n += 1;
        }
    }
    n
}

/// Runs `prog args` in `dir`, returning (exit code, combined output).
fn capture(prog: &str, args: &[&str], dir: &Path) -> Res<(i32, String)> {
    let out = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("spawn {prog}: {e}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(1), text))
}

/// The `test <name> ... FAILED` lines of a `cargo test` run.
fn test_failures(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.trim_end().ends_with("... FAILED")).collect()
}

fn report(name: &str, ok: bool, details: &[&str], failed: &mut Vec<String>) {
    if ok {
        println!("precheck: {name} PASS");
        return;
    }
    println!("precheck: {name} FAIL");
    for d in details.iter().take(20) {
        println!("    {d}");
    }
    failed.push(name.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// An empty-tree repo: `git init` works without a user identity, `commit-tree` + `update-ref`
    /// build the history a `merge-base` needs without touching the index.
    struct TestRepo {
        root: PathBuf,
    }
    impl TestRepo {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "xtask-precheck-base-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            fs::create_dir_all(&root).expect("mkdir");
            let out = Command::new("git").arg("init").current_dir(&root).output().expect("git init");
            assert!(out.status.success());
            TestRepo { root }
        }
        fn commit(&self, parent: Option<&str>) -> String {
            let mut args: Vec<&str> = vec!["commit-tree", "4b825dc642cb6eb9a060e54bf8d69288fbee4904", "-m", "x"];
            if let Some(p) = parent {
                args.push("-p");
                args.push(p);
            }
            git(&self.root, &args)
        }
        fn set_ref(&self, name: &str, sha: &str) {
            git(&self.root, &["update-ref", name, sha]);
        }
        fn set_head(&self, sha: &str) {
            git(&self.root, &["update-ref", "HEAD", sha]);
        }
    }
    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// The 2026-11-17 incident: `origin/wt/w86int` was stale (~9.3k files behind HEAD) and the
    /// "nearest integration ref" rule chose it over main, so the selection diff ran against
    /// its ancient merge base — the ledger step failed and two workers ran unrelated tests. Here
    /// the stale ref sits CLOSER to HEAD than main and still cannot win: the base is always
    /// `merge-base HEAD origin/main`.
    #[test]
    fn the_base_is_mains_merge_base_never_a_wt_ref() {
        let repo = TestRepo::new();
        let a = repo.commit(None);
        repo.set_ref("refs/remotes/origin/main", &a);
        let b = repo.commit(Some(&a));
        let c = repo.commit(Some(&b));
        // `w86int` advanced past the fork one commit further than HEAD did: nearer, and stale.
        repo.set_ref("refs/remotes/origin/wt/w86int", &c);
        let d = repo.commit(Some(&b));
        repo.set_head(&d);
        let Some((name, sha)) = merge_base(&repo.root, None).expect("merge_base works") else {
            panic!("a base");
        };
        assert_eq!(name, "origin/main");
        assert_eq!(sha, a);
    }

    /// `--base <ref>` is kept: it overrides the main default when the ref exists.
    #[test]
    fn an_explicit_base_still_wins() {
        let repo = TestRepo::new();
        let a = repo.commit(None);
        repo.set_ref("refs/remotes/origin/main", &a);
        let b = repo.commit(Some(&a));
        repo.set_ref("refs/tags/base-tag", &b);
        let d = repo.commit(Some(&b));
        repo.set_head(&d);
        let Some((name, sha)) = merge_base(&repo.root, Some("base-tag")).expect("merge_base works") else {
            panic!("a base");
        };
        assert_eq!(name, "base-tag");
        assert_eq!(sha, b);
        // A base that shares no history is an error, not a silent fallback. A second message —
        // commit shas are content-addressed, so an identical root commit IS `a`.
        let e = git(&repo.root, &["commit-tree", "4b825dc642cb6eb9a060e54bf8d69288fbee4904", "-m", "orphan"]);
        let err = merge_base(&repo.root, Some(e.as_str())).unwrap_err();
        assert!(err.contains("not a ref, or not an ancestor"), "got: {err}");
        // And a ref that does not exist errors the same way.
        assert!(merge_base(&repo.root, Some("refs/heads/gone")).is_err());
    }

    /// A checkout that knows no main ref selects nothing instead of failing.
    #[test]
    fn no_main_ref_selects_no_base() {
        let repo = TestRepo::new();
        let a = repo.commit(None);
        repo.set_head(&a);
        assert_eq!(merge_base(&repo.root, None).expect("merge_base works"), None);
    }

    /// Only the local branch (a detached gate checkout that never fetched `origin`) is the
    /// documented fallback.
    #[test]
    fn a_local_main_is_the_fallback() {
        let repo = TestRepo::new();
        let a = repo.commit(None);
        repo.set_ref("refs/heads/main", &a);
        let d = repo.commit(Some(&a));
        repo.set_head(&d);
        let Some((name, sha)) = merge_base(&repo.root, None).expect("merge_base works") else {
            panic!("a base");
        };
        assert_eq!(name, "main");
        assert_eq!(sha, a);
    }
}

#[cfg(test)]
mod pattern_tests {
    use super::*;

    /// A binary crate has no `src/lib.rs`, so `cargo test -p xtask --lib` is a cargo error and this
    /// slice — `xtask/src/gate.rs` and `xtask/src/precheck.rs` only — selected NOTHING: the base
    /// detection ran, printed "3 file(s) vs origin/wt/w85int" and then zero steps, so the gate was
    /// the first to run the harness's own unit tests. `--bins` is the selector that runs them.
    #[test]
    fn a_binary_crate_selects_its_unit_tests_with_bins() {
        let root = std::env::temp_dir().join(format!(
            "xtask-precheck-bins-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let bin = root.join("bin_only");
        fs::create_dir_all(bin.join("src")).expect("mkdir");
        fs::write(bin.join("src/main.rs"), "#[test]\nfn it_works() { assert!(true); }\n").expect("write");
        assert_eq!(unit_test_selector(&root, "bin_only"), Some("--bins"), "a bin target runs under --bins");

        // A library crate keeps `--lib`, and a crate with no unit tests selects no step at all.
        let lib = root.join("with_lib");
        fs::create_dir_all(lib.join("src")).expect("mkdir");
        fs::write(lib.join("src/lib.rs"), "#[test]\nfn it_works() {}\n").expect("write");
        assert_eq!(unit_test_selector(&root, "with_lib"), Some("--lib"));

        let bare = root.join("no_tests");
        fs::create_dir_all(bare.join("src")).expect("mkdir");
        fs::write(bare.join("src/lib.rs"), "pub fn f() {}\n").expect("write");
        assert_eq!(unit_test_selector(&root, "no_tests"), None, "no unit tests, no step");

        let _ = fs::remove_dir_all(&root);
    }
}
