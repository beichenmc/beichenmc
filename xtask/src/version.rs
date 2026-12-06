//! `cargo xtask version fetch|activate <id>` — pinned vanilla server trees.
//!
//! `versions/<id>.toml` pins one vanilla release: the server jar URL and sha1,
//! protocol, world version, pack versions and Java major. `.vanilla/` always
//! holds the *active* release; every other release is staged in
//! `.vanilla-<id>/` and swapped in by `activate`. Pins are read from the checkout
//! this runs in (they are tracked code); the trees come from the main checkout,
//! where the git-ignored `.vanilla*` directories live, so worktrees see the same files.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha1::{Digest, Sha1};

use crate::serve::{self, Ctx};
use crate::sys;
use crate::worktree;
use crate::{Res, ORACLE_GAME_PORT, ORACLE_RCON_PORT, PAPER_ORACLE_GAME_PORT, PAPER_ORACLE_RCON_PORT};

/// The tree `.vanilla/` always names: the active release.
pub const ACTIVE: &str = ".vanilla";
const PINS_DIR: &str = "versions";
const ORACLE_UNIT: &str = "beichen-oracle";
const VERSION_JSON: &str = "version.json";
const PACKETS: &str = "generated/reports/packets.json";
const ORACLE_PROPERTIES: &str = "oracle/server.properties";
const ORACLE_EULA: &str = "oracle/eula.txt";

pub fn version(args: &[String]) -> Res<i32> {
    const USAGE: &str = "usage: version fetch <id> | version activate <id>";
    let (cmd, id) = match (args.first(), args.get(1)) {
        (Some(c), Some(id)) if c == "fetch" || c == "activate" => (c.as_str(), id.as_str()),
        _ => return Err(USAGE.into()),
    };
    if !valid_id(id) {
        return Err(format!("bad release id '{id}'"));
    }
    // Pins are tracked code: read them from the checkout this runs in. The
    // `.vanilla*` trees are shared and git-ignored: they live in the main checkout.
    let pins = Ctx::new()?.root;
    let assets = worktree::main_checkout()?;
    match cmd {
        "fetch" => fetch(&pins, &assets, id),
        _ => activate(&pins, &assets, id),
    }
}

/// Release ids name a directory (`.vanilla-<id>`), so keep them to plain tokens.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && !id.contains("..")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// One `versions/<id>.toml` pin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    pub id: String,
    pub server_jar_url: String,
    pub server_jar_sha1: String,
    pub protocol: u32,
    pub world_version: u32,
    pub pack_resource: String,
    pub pack_data: String,
    pub java_major: u32,
}

impl Pin {
    pub fn parse(text: &str) -> Res<Pin> {
        let pin: Pin = toml::from_str(text).map_err(|e| format!("pin: {e}"))?;
        if !valid_id(&pin.id) {
            return Err(format!("pin: bad id '{}'", pin.id));
        }
        if !pin.server_jar_url.starts_with("https://") {
            return Err(format!("pin {}: server_jar_url must be https", pin.id));
        }
        if !is_sha1(&pin.server_jar_sha1) {
            return Err(format!("pin {}: server_jar_sha1 must be 40 lowercase hex digits", pin.id));
        }
        for (key, value) in [("pack_resource", &pin.pack_resource), ("pack_data", &pin.pack_data)] {
            if !is_pack_version(value) {
                return Err(format!("pin {}: {key} must look like 88.0, got '{value}'", pin.id));
            }
        }
        Ok(pin)
    }

    pub fn load(root: &Path, id: &str) -> Res<Pin> {
        let path = root.join(PINS_DIR).join(format!("{id}.toml"));
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let pin = Pin::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if pin.id != id {
            return Err(format!("{}: pins id '{}', expected '{id}'", path.display(), pin.id));
        }
        Ok(pin)
    }
}

fn is_sha1(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `MAJOR.MINOR`, as vanilla prints pack versions.
fn is_pack_version(s: &str) -> bool {
    match s.split_once('.') {
        Some((major, minor)) => {
            let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
            digits(major) && digits(minor)
        }
        None => false,
    }
}

/// The fields of a tree's `version.json` that a pin fixes.
#[derive(Deserialize)]
struct Generated {
    id: String,
    protocol_version: u32,
    world_version: u32,
    pack_version: PackVersion,
    java_version: u32,
}

#[derive(Deserialize)]
struct PackVersion {
    resource_major: u32,
    resource_minor: u32,
    data_major: u32,
    data_minor: u32,
}

/// Compares a tree's own `version.json` (extracted from the server jar) with
/// the pin. Every mismatch is reported, not just the first.
pub fn check_generated(pin: &Pin, text: &str) -> Res<()> {
    let g: Generated = serde_json::from_str(text).map_err(|e| format!("version.json: {e}"))?;
    let resource = format!("{}.{}", g.pack_version.resource_major, g.pack_version.resource_minor);
    let data = format!("{}.{}", g.pack_version.data_major, g.pack_version.data_minor);
    let checks = [
        ("id", g.id.clone(), pin.id.clone()),
        ("protocol", g.protocol_version.to_string(), pin.protocol.to_string()),
        ("world_version", g.world_version.to_string(), pin.world_version.to_string()),
        ("pack_resource", resource, pin.pack_resource.clone()),
        ("pack_data", data, pin.pack_data.clone()),
        ("java_major", g.java_version.to_string(), pin.java_major.to_string()),
    ];
    let bad: Vec<String> = checks
        .into_iter()
        .filter(|(_, got, want)| got != want)
        .map(|(key, got, want)| format!("{key} {got} != pin {want}"))
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!("generated version data disagrees with {PINS_DIR}/{}.toml: {}", pin.id, bad.join("; ")))
    }
}

/// The files a `.vanilla*` tree holds after `fetch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tree {
    pub version_json: bool,
    pub packets: bool,
    pub oracle: bool,
}

impl Tree {
    pub fn scan(dir: &Path) -> Tree {
        Tree {
            version_json: dir.join(VERSION_JSON).is_file(),
            packets: dir.join(PACKETS).is_file(),
            oracle: dir.join(ORACLE_PROPERTIES).is_file(),
        }
    }

    /// The release itself is present; `oracle/` may still be missing.
    pub fn release_present(&self) -> bool {
        self.version_json && self.packets
    }

    /// Fully fetched, oracle included. Only complete trees can be activated.
    pub fn complete(&self) -> bool {
        self.release_present() && self.oracle
    }

    fn missing(&self) -> Vec<&'static str> {
        [
            (VERSION_JSON, self.version_json),
            (PACKETS, self.packets),
            (ORACLE_PROPERTIES, self.oracle),
        ]
        .into_iter()
        .filter(|(_, present)| !present)
        .map(|(name, _)| name)
        .collect()
    }
}

#[derive(Deserialize)]
struct Head {
    id: String,
}

/// Release id of a tree, from its `version.json` (the launcher json in
/// `.vanilla/`, the bundler json in `.vanilla-<id>/`).
pub fn tree_id(dir: &Path) -> Res<String> {
    let path = dir.join(VERSION_JSON);
    let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let head: Head = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(head.id)
}

/// Id of the active `.vanilla/` tree. Read relative to the cwd, like the other
/// `.vanilla/` readers: they run from the repo root or a worktree, where
/// `.vanilla` is a link.
pub fn active_id() -> Res<String> {
    tree_id(Path::new(ACTIVE))
}

/// Id of the active tree under `root` (`root/.vanilla/version.json`). The gate and `serve`
/// use this instead of [`active_id`] so they never depend on the process cwd, and so the
/// shared main checkout (`worktree::main_checkout`) can be read from any worktree.
pub fn active_id_at(root: &Path) -> Res<String> {
    tree_id(&root.join(ACTIVE))
}

/// The native mineflayer stack the bots must speak for a release, from the tree's own id
/// (`tools/bots/lib/harness.js` reads it as `BEICHEN_BOT_PROTOCOL`).
///
/// `None` is today's behaviour: the default 26.1 stack from `tools/bots/node_modules`, which
/// reaches a newer backend through the Velocity+Via front, and the oracle-diff bots' own 26.2
/// default in `tools/bots/suite.sh`. `Some(proto)` names the native stack
/// (`tools/bots/node<proto without dots>/`, installed at `/srv/beichen-bots<proto>` on the build host
/// and linked into worktrees).
///
/// Unknown release ids fail closed: a tree with no stack would otherwise run a whole bot suite
/// against the wrong protocol and report nonsense.
pub fn native_bots(tree: &str) -> Res<Option<&'static str>> {
    match tree {
        "26.1.2" | "26.2" => Ok(None),
        "26.3" => Ok(Some("26.3")),
        other => Err(format!(
            "no bot stack for vanilla {other}: add its row to version::native_bots (and install \
             tools/bots/node<id>/ at /srv/beichen-bots<id> when it needs a native stack)"
        )),
    }
}

fn fetch(pins: &Path, assets: &Path, id: &str) -> Res<i32> {
    let pin = Pin::load(pins, id)?;
    let active = assets.join(ACTIVE);
    let dir = if tree_id(&active).is_ok_and(|cur| cur == id) {
        active.clone()
    } else {
        assets.join(format!(".vanilla-{id}"))
    };
    if Tree::scan(&dir).release_present() {
        println!("up to date: {id} in {}", dir.display());
    } else {
        println!("fetching {id} into {}", dir.display());
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    ensure_jar(&pin, &dir)?;
    ensure_generated(&pin, &dir)?;
    ensure_root_version(&pin, &dir)?;
    for made in seed_oracle(&dir, &active)? {
        println!("created {}", made.display());
    }
    let root_version = dir.join(VERSION_JSON);
    let text = fs::read_to_string(&root_version).map_err(|e| format!("{}: {e}", root_version.display()))?;
    check_generated(&pin, &text)?;
    println!("verified {id} against {PINS_DIR}/{id}.toml");
    Ok(0)
}

fn jar_name(id: &str) -> String {
    format!("server-{id}.jar")
}

/// The bundler jar, whose sha1 the pin names. Never overwritten: a mismatch is
/// an error, so a damaged download cannot silently replace a tree's jar.
fn ensure_jar(pin: &Pin, dir: &Path) -> Res<()> {
    let jar = dir.join(jar_name(&pin.id));
    if jar.is_file() {
        return check_sha1(&jar, &pin.server_jar_sha1);
    }
    download(&pin.server_jar_url, &jar, &pin.server_jar_sha1)?;
    println!("downloaded {}", jar.display());
    Ok(())
}

fn download(url: &str, dest: &Path, sha1: &str) -> Res<()> {
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let part_s = part.display().to_string();
    let dir = dest.parent().unwrap_or(Path::new("."));
    let code = sys::run_in("curl", &["-fsSL", "-o", part_s.as_str(), url], dir)?;
    if code != 0 {
        let _ = fs::remove_file(&part);
        return Err(format!("curl {url} failed ({code})"));
    }
    if let Err(e) = check_sha1(&part, sha1) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    fs::rename(&part, dest).map_err(|e| format!("rename {}: {e}", part.display()))
}

fn check_sha1(path: &Path, want: &str) -> Res<()> {
    let got = sha1_hex(path)?;
    if got == want {
        Ok(())
    } else {
        Err(format!("{} sha1 {got} != pin {want}; move it aside and re-run", path.display()))
    }
}

fn sha1_hex(path: &Path) -> Res<String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Sha1::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn java() -> String {
    std::env::var("JAVA").unwrap_or_else(|_| "java".to_string())
}

fn run_java(dir: &Path, args: &[&str]) -> Res<()> {
    let code = sys::run_in(&java(), args, dir)?;
    if code != 0 {
        return Err(format!("java {} exited {code} in {}", args.join(" "), dir.display()));
    }
    Ok(())
}

/// Bundler step: unpacks `versions/<id>/server-<id>.jar` and `libraries/` into
/// the tree and writes `generated/` (`tools/vanilla-setup.md` step 2). The
/// bundler writes no root `version.json`; `ensure_root_version` provides it.
fn ensure_generated(pin: &Pin, dir: &Path) -> Res<()> {
    let done = |d: &Path| d.join(PACKETS).is_file();
    if done(dir) {
        return Ok(());
    }
    let jar = jar_name(&pin.id);
    run_java(
        dir,
        &["-DbundlerMainClass=net.minecraft.data.Main", "-jar", jar.as_str(), "--all", "--output", "generated"],
    )?;
    if !done(dir) {
        return Err(format!("bundler ran in {} but wrote no {PACKETS}", dir.display()));
    }
    println!("generated {PACKETS} in {}", dir.display());
    Ok(())
}

/// Root `version.json`: extracted directly from the `server-<id>.jar` zip entry
/// (no decompilation) so launchers and `tools/oracle-start.sh` can read the release id.
fn ensure_root_version(pin: &Pin, dir: &Path) -> Res<()> {
    let dest = dir.join(VERSION_JSON);
    if dest.is_file() {
        return Ok(());
    }
    let inner = format!("versions/{0}/server-{0}.jar", pin.id);
    if !dir.join(&inner).is_file() {
        return Err(format!("{}/{inner} missing; the generator step must run first", dir.display()));
    }
    let out = std::process::Command::new("unzip")
        .args(["-p", inner.as_str(), VERSION_JSON])
        .current_dir(dir)
        .output()
        .map_err(|e| format!("running unzip on {inner}: {e}"))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(format!("unzip -p {inner} {VERSION_JSON} failed ({})", out.status));
    }
    fs::write(&dest, &out.stdout).map_err(|e| format!("write {}: {e}", dest.display()))?;
    println!("created {}", dest.display());
    Ok(())
}

/// Creates the missing `oracle/server.properties` (copied from the active tree's
/// oracle) and `oracle/eula.txt`. Returns the files it created.
fn seed_oracle(dir: &Path, active_dir: &Path) -> Res<Vec<PathBuf>> {
    let mut made = Vec::new();
    let props = dir.join(ORACLE_PROPERTIES);
    if !props.is_file() {
        let src = active_dir.join(ORACLE_PROPERTIES);
        if dir == active_dir || !src.is_file() {
            return Err(format!("{} is missing and {} has nothing to copy", props.display(), src.display()));
        }
        fs::create_dir_all(dir.join("oracle")).map_err(|e| format!("mkdir {}/oracle: {e}", dir.display()))?;
        fs::copy(&src, &props).map_err(|e| format!("copy {} -> {}: {e}", src.display(), props.display()))?;
        made.push(props);
    }
    let eula = dir.join(ORACLE_EULA);
    if !eula.is_file() {
        fs::write(&eula, "eula=true\n").map_err(|e| format!("{}: {e}", eula.display()))?;
        made.push(eula);
    }
    Ok(made)
}

/// What `activate` did.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    AlreadyActive,
    /// `previous` is the release parked at `.vanilla-<previous>/`, if there was one.
    Switched { previous: Option<String> },
}

fn activate(pins: &Path, assets: &Path, id: &str) -> Res<i32> {
    Pin::load(pins, id)?;
    match activate_in(assets, id, runtime_busy)? {
        Outcome::AlreadyActive => println!("{id} is already active"),
        Outcome::Switched { previous: Some(prev) } => {
            println!("activated {id}: .vanilla/ now holds {id}; {prev} parked at .vanilla-{prev}/")
        }
        Outcome::Switched { previous: None } => println!("activated {id}: .vanilla/ created"),
    }
    Ok(0)
}

/// Swaps `.vanilla-<id>/` in as `.vanilla/`, parking the current tree at
/// `.vanilla-<current>/`. Already-active is a no-op. `busy` is consulted only
/// when a swap is needed; any reason it returns refuses the swap.
pub fn activate_in(root: &Path, id: &str, busy: impl FnOnce() -> Res<Vec<String>>) -> Res<Outcome> {
    let active = root.join(ACTIVE);
    let current = if active.exists() { Some(tree_id(&active)?) } else { None };
    if current.as_deref() == Some(id) {
        return Ok(Outcome::AlreadyActive);
    }

    let staged = root.join(format!(".vanilla-{id}"));
    let state = Tree::scan(&staged);
    if !state.complete() {
        return Err(format!(
            "{} is not fetched (missing: {}); run `cargo xtask version fetch {id}` first",
            staged.display(),
            state.missing().join(", ")
        ));
    }
    if tree_id(&staged)? != id {
        return Err(format!("{}/{VERSION_JSON} does not name {id}", staged.display()));
    }
    let parked = match &current {
        Some(cur) if valid_id(cur) => Some(root.join(format!(".vanilla-{cur}"))),
        Some(cur) => return Err(format!("active tree names a bad release id '{cur}'")),
        None => None,
    };
    if let Some(p) = &parked {
        if p.exists() || sys::is_link(p) {
            return Err(format!("{} already exists; move it aside before activating {id}", p.display()));
        }
    }

    let reasons = busy()?;
    if !reasons.is_empty() {
        return Err(format!("refusing to activate {id}: {}", reasons.join("; ")));
    }

    if let Some(p) = &parked {
        fs::rename(&active, p).map_err(|e| format!("park {} as {}: {e}", active.display(), p.display()))?;
    }
    if let Err(e) = fs::rename(&staged, &active) {
        if let Some(p) = &parked {
            let _ = fs::rename(p, &active);
        }
        return Err(format!("activate {}: {e}", staged.display()));
    }
    Ok(Outcome::Switched { previous: current })
}

/// Reasons a swap must wait: a live slot in any checkout, a listener on an
/// oracle port, or the oracle unit running. Fails closed when systemd cannot answer.
fn runtime_busy() -> Res<Vec<String>> {
    let mut busy = Vec::new();
    for checkout in worktree::registered_worktrees()? {
        for (k, pid) in serve::alive_slots(&checkout)? {
            busy.push(format!("slot t{k} alive (pid {pid}) in {}", checkout.display()));
        }
    }
    for port in [ORACLE_GAME_PORT, ORACLE_RCON_PORT, PAPER_ORACLE_GAME_PORT, PAPER_ORACLE_RCON_PORT] {
        if !sys::listening_pids(port)?.is_empty() {
            busy.push(format!("port {port} is listening"));
        }
    }
    let state = sys::output("systemctl", ["--user", "is-active", ORACLE_UNIT])?;
    match state.lines().next().unwrap_or("").trim() {
        "active" | "activating" | "deactivating" | "reloading" => busy.push(format!("{ORACLE_UNIT} is active")),
        "inactive" | "failed" => {}
        other => return Err(format!("cannot read {ORACLE_UNIT} state (systemctl said '{other}')")),
    }
    Ok(busy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const PIN_2612: &str = include_str!("../../versions/26.1.2.toml");
    const PIN_262: &str = include_str!("../../versions/26.2.toml");

    /// The `version.json` fields inside the 26.2 server jar.
    const GEN_262: &str = r#"{
        "id": "26.2", "name": "26.2", "world_version": 4903, "protocol_version": 776,
        "pack_version": {"resource_major": 88, "resource_minor": 0, "data_major": 107, "data_minor": 1},
        "java_version": 25
    }"#;

    /// Scratch directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("xtask-version-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A tree as `fetch` leaves it; `oracle` adds `oracle/server.properties`.
    fn fetched_tree(dir: &Path, id: &str, oracle: bool) {
        write(&dir.join(VERSION_JSON), &format!(r#"{{"id":"{id}"}}"#));
        write(&dir.join(PACKETS), "{}");
        if oracle {
            write(&dir.join(ORACLE_PROPERTIES), "level-seed=1\n");
        }
    }

    fn two_trees(root: &Path) {
        fetched_tree(&root.join(ACTIVE), "26.1.2", true);
        fetched_tree(&root.join(".vanilla-26.2"), "26.2", true);
    }

    #[test]
    fn shipped_pins_parse() {
        let old = Pin::parse(PIN_2612).unwrap();
        assert_eq!(old.id, "26.1.2");
        assert_eq!((old.protocol, old.world_version, old.java_major), (775, 4790, 25));
        assert_eq!((old.pack_resource.as_str(), old.pack_data.as_str()), ("84.0", "101.1"));

        let new = Pin::parse(PIN_262).unwrap();
        assert_eq!(new.id, "26.2");
        assert_eq!((new.protocol, new.world_version, new.java_major), (776, 4903, 25));
        assert_eq!((new.pack_resource.as_str(), new.pack_data.as_str()), ("88.0", "107.1"));
        assert_eq!(new.server_jar_sha1, "823e2250d24b3ddac457a60c92a6a941943fcd6a");
    }

    #[test]
    fn pin_rejects_bad_fields() {
        let good = PIN_262;
        assert!(Pin::parse(&good.replace("protocol = 776", "")).is_err(), "missing key");
        assert!(Pin::parse(&format!("{good}extra = 1\n")).is_err(), "unknown key");
        assert!(Pin::parse(&good.replace("823e2250d24b3ddac457a60c92a6a941943fcd6a\"", "823E\"")).is_err(), "sha1 case");
        assert!(Pin::parse(&good.replace("\"88.0\"", "\"88\"")).is_err(), "pack version shape");
        assert!(Pin::parse(&good.replace("https://", "http://")).is_err(), "plain http url");
    }

    #[test]
    fn pin_file_must_name_its_own_id() {
        let s = Scratch::new("pinid");
        write(&s.path().join("versions/26.9.toml"), PIN_262);
        assert!(Pin::load(s.path(), "26.9").unwrap_err().contains("expected '26.9'"));
        assert!(Pin::load(s.path(), "26.8").is_err(), "no such file");
    }

    #[test]
    fn release_ids_are_plain_tokens() {
        assert!(valid_id("26.2") && valid_id("26.1.2") && valid_id("1.21-rc1"));
        assert!(!valid_id("") && !valid_id("../x") && !valid_id("26/2") && !valid_id(".hidden") && !valid_id("a..b"));
    }

    /// `native_bots` is the one place that decides which stack the bots speak for a tree, and the
    /// gate, `serve` and `suite.sh` all read it: 26.1.2/26.2 keep the 26.1 default bots (Via
    /// translates through the front, and the diff bots use their own 26.2 stack), 26.3 needs the
    /// native 777 stack, and an unlisted release fails closed instead of running a suite against the
    /// wrong protocol.
    #[test]
    fn a_tree_id_picks_the_native_bot_stack() {
        assert_eq!(native_bots("26.1.2").unwrap(), None);
        assert_eq!(native_bots("26.2").unwrap(), None);
        assert_eq!(native_bots("26.3").unwrap(), Some("26.3"));
        let err = native_bots("26.4").unwrap_err();
        assert!(err.contains("no bot stack for vanilla 26.4"), "{err}");
        assert!(err.contains("tools/bots/node<id>"), "the message names where the stack goes: {err}");
        // Every shipped pin must resolve: an unlisted pin would fail the gate at its first line.
        for pin in ["26.1.2", "26.2", "26.3"] {
            assert!(native_bots(pin).is_ok(), "{pin} has no bot stack row");
        }
        // The stack directory is the protocol without dots, matching `tools/bots/harness.js`.
        assert_eq!(format!("node{}", "26.3".replace('.', "")), "node263");
    }

    /// `active_id_at` reads `<root>/.vanilla/version.json`, which is a symlink in every worktree, and
    /// fails with the path (not a bare io error) when the tree is missing.
    #[test]
    fn active_id_at_reads_the_root_tree_and_names_the_missing_file() {
        let s = Scratch::new("activeat");
        write(&s.path().join(ACTIVE).join(VERSION_JSON), r#"{"id":"26.3"}"#);
        assert_eq!(active_id_at(s.path()).unwrap(), "26.3");
        let empty = Scratch::new("activeat-empty");
        let err = active_id_at(empty.path()).unwrap_err();
        assert!(err.contains(VERSION_JSON), "{err}");
    }

    #[test]
    fn generated_data_must_match_pin() {
        let pin = Pin::parse(PIN_262).unwrap();
        check_generated(&pin, GEN_262).unwrap();

        let err = check_generated(&pin, &GEN_262.replace("776", "775")).unwrap_err();
        assert!(err.contains("protocol 775 != pin 776"), "{err}");

        let err = check_generated(&pin, &GEN_262.replace("4903", "4790")).unwrap_err();
        assert!(err.contains("world_version 4790 != pin 4903"), "{err}");

        let err = check_generated(&pin, &GEN_262.replace("\"resource_major\": 88", "\"resource_major\": 84")).unwrap_err();
        assert!(err.contains("pack_resource 84.0 != pin 88.0"), "{err}");

        let err = check_generated(&pin, &GEN_262.replace("\"java_version\": 25", "\"java_version\": 21")).unwrap_err();
        assert!(err.contains("java_major 21 != pin 25"), "{err}");
    }

    #[test]
    fn completeness_requires_the_oracle() {
        let s = Scratch::new("complete");
        let dir = s.path().join("t");
        assert_eq!(Tree::scan(&dir).missing().len(), 3);

        fetched_tree(&dir, "26.2", false);
        let t = Tree::scan(&dir);
        assert!(t.release_present());
        assert!(!t.complete());
        assert_eq!(t.missing(), vec![ORACLE_PROPERTIES]);

        fetched_tree(&dir, "26.2", true);
        assert!(Tree::scan(&dir).complete());
    }

    #[test]
    fn oracle_is_seeded_once_from_the_active_tree() {
        let s = Scratch::new("oracle");
        let active = s.path().join(ACTIVE);
        let staged = s.path().join(".vanilla-26.2");
        write(&active.join(ORACLE_PROPERTIES), "level-seed=20260930\n");
        fs::create_dir_all(&staged).unwrap();

        let made = seed_oracle(&staged, &active).unwrap();
        assert_eq!(made.len(), 2);
        assert_eq!(fs::read_to_string(staged.join(ORACLE_PROPERTIES)).unwrap(), "level-seed=20260930\n");
        assert_eq!(fs::read_to_string(staged.join(ORACLE_EULA)).unwrap(), "eula=true\n");
        assert!(seed_oracle(&staged, &active).unwrap().is_empty(), "second run creates nothing");
    }

    #[test]
    fn active_tree_without_oracle_is_not_seeded_from_itself() {
        let s = Scratch::new("noseed");
        let active = s.path().join(ACTIVE);
        fs::create_dir_all(&active).unwrap();
        assert!(seed_oracle(&active, &active).is_err());
    }

    #[test]
    fn sha1_matches_known_vector() {
        let s = Scratch::new("sha1");
        let f = s.path().join("abc");
        fs::write(&f, b"abc").unwrap();
        assert_eq!(sha1_hex(&f).unwrap(), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn activate_refuses_when_busy_and_touches_nothing() {
        let s = Scratch::new("busy");
        two_trees(s.path());
        let err = activate_in(s.path(), "26.2", || Ok(vec!["slot t3 alive (pid 42)".into()])).unwrap_err();
        assert!(err.contains("refusing to activate 26.2") && err.contains("t3"), "{err}");
        assert_eq!(tree_id(&s.path().join(ACTIVE)).unwrap(), "26.1.2");
        assert!(s.path().join(".vanilla-26.2").is_dir());
        assert!(!s.path().join(".vanilla-26.1.2").exists());
    }

    #[test]
    fn activate_is_a_noop_when_already_active() {
        let s = Scratch::new("noop");
        two_trees(s.path());
        let out = activate_in(s.path(), "26.1.2", || -> Res<Vec<String>> { panic!("busy must not be consulted") });
        assert_eq!(out.unwrap(), Outcome::AlreadyActive);
    }

    #[test]
    fn activate_swaps_and_parks_the_previous_tree() {
        let s = Scratch::new("swap");
        two_trees(s.path());
        let out = activate_in(s.path(), "26.2", || Ok(Vec::new())).unwrap();
        assert_eq!(out, Outcome::Switched { previous: Some("26.1.2".into()) });
        assert_eq!(tree_id(&s.path().join(ACTIVE)).unwrap(), "26.2");
        assert_eq!(tree_id(&s.path().join(".vanilla-26.1.2")).unwrap(), "26.1.2");
        assert!(!s.path().join(".vanilla-26.2").exists());
    }

    #[test]
    fn activate_creates_active_when_none_exists() {
        let s = Scratch::new("first");
        fetched_tree(&s.path().join(".vanilla-26.2"), "26.2", true);
        let out = activate_in(s.path(), "26.2", || Ok(Vec::new())).unwrap();
        assert_eq!(out, Outcome::Switched { previous: None });
        assert_eq!(tree_id(&s.path().join(ACTIVE)).unwrap(), "26.2");
    }

    #[test]
    fn activate_needs_a_complete_tree_and_a_free_parking_name() {
        let s = Scratch::new("incomplete");
        fetched_tree(&s.path().join(ACTIVE), "26.1.2", true);
        fetched_tree(&s.path().join(".vanilla-26.2"), "26.2", false);

        let err = activate_in(s.path(), "26.2", || Ok(Vec::new())).unwrap_err();
        assert!(err.contains(ORACLE_PROPERTIES) && err.contains("version fetch 26.2"), "{err}");

        write(&s.path().join(".vanilla-26.2").join(ORACLE_PROPERTIES), "x");
        fs::create_dir_all(s.path().join(".vanilla-26.1.2")).unwrap();
        let err = activate_in(s.path(), "26.2", || Ok(Vec::new())).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(tree_id(&s.path().join(ACTIVE)).unwrap(), "26.1.2");
    }
}
