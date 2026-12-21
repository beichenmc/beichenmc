//! The frozen WIT 0.14.0 surface against `docs/plugin-api.md`.
//!
//! Text checks only: no guest, no wasm. Forward: every WIT function, every event
//! case and every type is named in the doc. Reverse: every `interface.fn(` the doc
//! writes, every row of the Events table and of the WIT type index names something
//! the WIT still declares. Precheck runs this binary (`INVARIANT_TESTS` in
//! `xtask/src/precheck.rs`).
//! Separate freeze pins protect the main WIT package and the optional GUI context.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// One WIT interface: its functions and its top-level types.
#[derive(Default)]
struct Interface {
    funcs: Vec<String>,
    /// (name, members): record fields, enum/flags cases, variant cases.
    types: Vec<(String, Vec<String>)>,
}

/// The WIT package: interfaces by name, and the case names of `variant event`.
struct Wit {
    ifaces: BTreeMap<String, Interface>,
    events: Vec<String>,
}

enum Item {
    Func(String),
    Type(String, Vec<String>),
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// The text after an opening `{` up to its matching `}`.
fn block_body(s: &str) -> &str {
    let mut depth = 1usize;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &s[..i];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces in WIT");
}

/// Splits a type body at commas outside `<…>` and `(…)`. Only type bodies go
/// through here: a function's `->` would unbalance the angle count.
fn split_top(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// The top-level items of an interface body. An item ends at its `;`, or at the
/// `}` that closes its block (`record`, `enum`, `variant`, …).
fn items(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for c in body.chars() {
        match c {
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                depth -= 1;
                cur.push(c);
                if depth == 0 {
                    out.push(std::mem::take(&mut cur));
                }
            }
            ';' if depth == 0 => {
                cur.push(c);
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    out.into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn classify(item: &str) -> Option<Item> {
    let item = item.trim_end_matches(';').trim();
    if let Some(colon) = item.find(':') {
        let lhs = item[..colon].trim();
        if item[colon + 1..].trim_start().starts_with("func") && !lhs.contains(char::is_whitespace) {
            return Some(Item::Func(lhs.trim_start_matches('%').to_string()));
        }
    }
    let (kw, rest) = item.split_once(char::is_whitespace)?;
    let kind = match kw {
        "record" | "enum" | "variant" | "flags" | "resource" | "type" => kw,
        _ => return None,
    };
    let name: String = rest
        .trim_start()
        .trim_start_matches('%')
        .chars()
        .take_while(|&c| is_name_char(c))
        .collect();
    let members = match item.find('{') {
        Some(open) if kind != "resource" => split_top(block_body(&item[open + 1..]))
            .into_iter()
            .map(|m| {
                let cut = match kind {
                    "record" => m.find(':'),
                    "variant" => m.find('('),
                    _ => None,
                };
                let name = match cut {
                    Some(i) => &m[..i],
                    None => m.as_str(),
                };
                name.trim().trim_start_matches('%').to_string()
            })
            .collect(),
        _ => Vec::new(),
    };
    Some(Item::Type(name, members))
}

fn load() -> (Wit, String) {
    let files = wit_files("wit")
        .into_iter()
        .chain(wit_files("wit-gui-context"))
        .chain(wit_files("wit-arena"))
        .chain(wit_files("wit-team-nametag"))
        .chain(wit_files("wit-skin-mask"))
        .chain(wit_files("wit-skin-mask-bypass"))
        .chain(wit_files("wit-udp"))
        .chain(wit_files("wit-world-nbt"))
        .chain(wit_files("wit-biome-blocks"))
        .chain(wit_files("wit-block-physics"))
        .chain(wit_files("wit-damage"))
        .chain(wit_files("wit-enchant"))
        .chain(wit_files("wit-lunge"))
        .chain(wit_files("wit-db-write"))
        .chain(wit_files("wit-item-meta"))
        .chain(wit_files("wit-hot-restart"))
        .chain(wit_files("wit-fluid-regions"));
    let mut wit = Wit {
        ifaces: BTreeMap::new(),
        events: Vec::new(),
    };
    for file in files {
        let text: String = fs::read_to_string(&file)
            .expect("read a wit file")
            .lines()
            .map(|l| l.find("//").map_or(l, |i| &l[..i]))
            .collect::<Vec<_>>()
            .join("\n");
        let mut rest = text.as_str();
        while let Some(at) = rest.find("interface ") {
            let after = &rest[at + "interface ".len()..];
            let open = after.find('{').expect("interface body");
            let name = after[..open].trim().trim_start_matches('%').to_string();
            let body = block_body(&after[open + 1..]);
            let mut iface = Interface::default();
            for item in items(body) {
                match classify(&item) {
                    Some(Item::Func(f)) => iface.funcs.push(f),
                    Some(Item::Type(n, members)) => {
                        if name == "events" && n == "event" {
                            wit.events = members.clone();
                        }
                        iface.types.push((n, members));
                    }
                    None => {}
                }
            }
            wit.ifaces.insert(name, iface);
            rest = &after[open + 1 + body.len()..];
        }
    }
    assert!(!wit.ifaces.is_empty(), "no interfaces parsed from crates/plugin-host/wit");
    let doc = fs::read_to_string(repo().join("docs/plugin-api.md")).expect("read docs/plugin-api.md");
    (wit, doc)
}

/// Whether `doc` writes `token` with no name character right after it, so
/// `` `x` `` does not count as `` `x-y` ``.
fn mentions(doc: &str, token: &str) -> bool {
    doc.match_indices(token)
        .any(|(i, _)| !doc[i + token.len()..].starts_with(is_name_char))
}

/// Every `` `iface.fn( `` the doc writes, as (iface, fn).
fn refs(doc: &str) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    for (i, _) in doc.match_indices('`') {
        let rest = &doc[i + 1..];
        let rest = rest.strip_prefix('%').unwrap_or(rest);
        let iface: String = rest.chars().take_while(|&c| is_name_char(c)).collect();
        let Some(after) = rest[iface.len()..].strip_prefix('.') else {
            continue;
        };
        let func: String = after.chars().take_while(|&c| is_name_char(c)).collect();
        if !iface.is_empty() && !func.is_empty() && after[func.len()..].starts_with('(') {
            out.insert((iface, func));
        }
    }
    out
}

/// The body of a `## …` section: from its heading to the next `## ` heading.
fn section<'a>(doc: &'a str, heading: &str) -> &'a str {
    let start = doc
        .find(heading)
        .unwrap_or_else(|| panic!("docs/plugin-api.md has no `{}` section", heading.trim()));
    let body = &doc[start + heading.len()..];
    &body[..body.find("\n## ").unwrap_or(body.len())]
}

fn report(what: &str, items: &[String]) -> String {
    format!("{what}:\n  {}\nFix docs/plugin-api.md (or the WIT, if the doc is right).", items.join("\n  "))
}

#[test]
fn every_wit_function_is_documented() {
    let (wit, doc) = load();
    let missing: Vec<String> = wit
        .ifaces
        .iter()
        .flat_map(|(iface, i)| i.funcs.iter().map(move |f| format!("{iface}.{f}")))
        .filter(|name| !mentions(&doc, &format!("`{name}")))
        .collect();
    assert!(
        missing.is_empty(),
        "{}",
        report("WIT functions missing from the function table", &missing)
    );
}

#[test]
fn every_event_case_is_documented() {
    let (wit, doc) = load();
    assert!(!wit.events.is_empty(), "no `variant event` cases parsed from events.wit");
    let missing: Vec<String> = wit
        .events
        .iter()
        .filter(|case| !mentions(&doc, &format!("`{case}")))
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "{}",
        report("WIT event cases missing from the Events table", &missing)
    );
}

#[test]
fn every_wit_type_is_in_the_type_index() {
    let (wit, doc) = load();
    assert!(
        section(&doc, "## WIT type index\n").contains('|'),
        "the WIT type index section is empty"
    );
    let mut missing = Vec::new();
    for (iface, i) in &wit.ifaces {
        for (name, _) in &i.types {
            // Event payload records (`<case>-event`) and the `event` variant
            // itself are described by the Events table, not the type index.
            if iface == "events" && (name == "event" || name.ends_with("-event")) {
                continue;
            }
            if !doc.contains(&format!("`{name}`")) {
                missing.push(format!("{iface}.{name}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "{}",
        report("WIT types missing from the WIT type index", &missing)
    );
}

#[test]
fn doc_names_only_wit_items_that_exist() {
    let (wit, doc) = load();
    let mut stale = BTreeSet::new();
    for (iface, func) in refs(&doc) {
        if let Some(i) = wit.ifaces.get(&iface) {
            if !i.funcs.contains(&func) {
                stale.insert(format!("`{iface}.{func}(`: no such function in the WIT"));
            }
        }
    }
    for line in section(&doc, "## Events\n").lines().filter(|l| l.starts_with("| `")) {
        let case = line.split('`').nth(1).unwrap_or("");
        if !wit.events.iter().any(|e| e == case) {
            stale.insert(format!("Events table row `{case}`: no such event case"));
        }
    }
    for line in section(&doc, "## WIT type index\n").lines().filter(|l| l.starts_with("| `")) {
        let cells: Vec<&str> = line.split('|').map(|c| c.trim().trim_matches('`')).collect();
        let (iface, name) = (cells.get(1).copied().unwrap_or(""), cells.get(2).copied().unwrap_or(""));
        let known = wit
            .ifaces
            .get(iface)
            .is_some_and(|i| i.types.iter().any(|(n, _)| n == name));
        if !known {
            stale.insert(format!("type index row `{iface}.{name}`: no such type in the WIT"));
        }
    }
    let stale: Vec<String> = stale.into_iter().collect();
    assert!(
        stale.is_empty(),
        "{}",
        report("docs/plugin-api.md names WIT items that no longer exist", &stale)
    );
}

/// The `.wit` files of the package, sorted by file name.
fn wit_files(package: &str) -> Vec<PathBuf> {
    let dir = repo().join("crates/plugin-host").join(package);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.expect("wit dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "wit"))
        .collect();
    files.sort();
    files
}

/// The text the freeze hashes: each `.wit` file's name, then its text with `//`
/// comments dropped and every whitespace run collapsed to one space, files in
/// name order.
fn normalised_wit(package: &str) -> String {
    let mut out = String::new();
    for file in wit_files(package) {
        let name = file.file_name().expect("wit file name").to_string_lossy().into_owned();
        let text = fs::read_to_string(&file).expect("read a wit file");
        let words: Vec<&str> = text
            .lines()
            .flat_map(|l| l.find("//").map_or(l, |i| &l[..i]).split_whitespace())
            .collect();
        out.push_str(&format!("{name}\n{}\n", words.join(" ")));
    }
    out
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of [`normalised_wit`] for the frozen WIT 0.14.0 package. A change to
/// any `.wit` file changes it, so `wit_0_14_0_is_frozen` fails until the package
/// is bumped and this pin is updated with it.
const WIT_0_14_0_SHA256: &str = "6578e448213a8aff7279f823925afe82adcadbfa909181280e8c4ff4d98ffdda";

/// The freeze pin: the normalised package still hashes to [`WIT_0_14_0_SHA256`].
#[test]
fn wit_0_14_0_is_frozen() {
    let hash = sha256_hex(&normalised_wit("wit"));
    assert_eq!(
        hash, WIT_0_14_0_SHA256,
        "WIT 0.14.0 is frozen: bump the package version (0.15.0) and update docs/plugin-api.md and this pin (the WIT now hashes to {hash})"
    );
}

#[test]
fn gui_context_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-gui-context")),
        "2363ee3933171450762d91d7746d2fde73097192696f781f54773512db0a1ac6"
    );
}

#[test]
fn arena_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-arena")),
        "2a3bf096678b48247ba2a2abe08cd08d979f0b7b7add8a7ee263c20540592829"
    );
}

#[test]
fn team_nametag_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-team-nametag")),
        "200b662e7176cb655a3b1b6699bda853db6e0f6b9814e8cf417a6e9e9d82c988"
    );
}

#[test]
fn skin_mask_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-skin-mask")),
        "dc2f238220e45c3eb8523be7c67f53f01a12422157f1e02ceb08cdfca160d0a7"
    );
}

#[test]
fn skin_mask_bypass_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-skin-mask-bypass")),
        "271aa323de758ea4858752cc28f1e5f567795b1431d11ad45850baa96229ec61"
    );
}

#[test]
fn udp_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-udp")),
        "d314a1ba4a6b70df70d4d8668432407377a25448cb13187171b65375e99fa67c"
    );
}

#[test]
fn world_nbt_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-world-nbt")),
        "3ada4fc53e4a62a3f10b290aefb1379bc763ab2815671a503fb60036142c9f50"
    );
}

#[test]
fn biome_blocks_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-biome-blocks")),
        "0d4f74bc8d0ee2e2a890f0e4ad4920a4b547b69c0e96fa60bf475daac1309d28"
    );
}

#[test]
fn tick_batch_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-tick-batch")),
        "7546feb8192c95fba19748538c54b8321b8f519080643e8f4a1857ae647bd3ed"
    );
}

#[test]
fn damage_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-damage")),
        "2273a3b2779c31ea5fb7b479617c2d300aac6e3a0fae0ee9f6cb17a673da6cca"
    );
}

#[test]
fn enchant_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-enchant")),
        "fc42883c677456e3a0f4e8ad196cb723a1e0ef348f750443b93e34a9f42f741b"
    );
}

#[test]
fn lunge_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-lunge")),
        "0ced9c38d9a03662d8ef504fa363fb6e2f929422865ab332ed9ec1c31a16f7e7"
    );
}

#[test]
fn block_physics_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-block-physics")),
        "ee0c7bdfd180236cf15476afa87e4500562ec8d4dfff688ab82f3d47f158c01a"
    );
}

#[test]
fn db_write_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-db-write")),
        "e0940fb68eef4f2efa74b7fe4a57de34931040dcd2ee7d67b61c4b96f1ce5055"
    );
}

#[test]
fn item_meta_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-item-meta")),
        "6f9d895e29445f32cb34c34eb0c970453f7ce0df8da225c8fc234d5f53920e67"
    );
}

#[test]
fn hot_restart_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-hot-restart")),
        "5e756305dc3b4739e206d18ab2fa4d106301c9f787406d026a46989ddf05878e"
    );
}

#[test]
fn fluid_regions_0_1_0_is_frozen_independently() {
    assert_eq!(
        sha256_hex(&normalised_wit("wit-fluid-regions")),
        "6eada037f0de8ac28d92f419d6331552a20d1e7693d217e6792cfdf854a573ff"
    );
}

#[test]
fn hot_restart_0_1_0_exposes_expected_additive_surface() {
    let wit_text = normalised_wit("wit-hot-restart");
    for expected in [
        "package beichenmc:hot-restart@0.1.0;",
        "interface hot-restart",
        "on-hot-save: func() -> result<list<u8>, string>;",
        "on-hot-restore: func(state: list<u8>) -> result<_, string>;",
        "world hot-restart-extension",
        "export hot-restart;",
    ] {
        assert!(
            wit_text.contains(expected),
            "wit-hot-restart/hot-restart.wit missing expected declaration: {expected}"
        );
    }
    // Additive-only: the extension world exports nothing beyond hot-restart,
    // so legacy guests keep the frozen beichenmc:plugin@0.14.0 lifecycle.
    assert_eq!(wit_text.matches("export ").count(), 1);
}

#[test]
fn bedrock_0_1_0_exposes_expected_additive_surface() {
    let wit_text = fs::read_to_string(
        repo()
            .join("crates")
            .join("plugin-host")
            .join("wit-bedrock")
            .join("bedrock.wit"),
    )
    .expect("read wit-bedrock/bedrock.wit");
    for expected in [
        "package beichenmc:bedrock@0.1.0;",
        "enum bedrock-device-os",
        "enum bedrock-input-mode",
        "record bedrock-player-info",
        "is-bedrock: func(player: player-id) -> bool;",
        "device-os: func(player: player-id) -> option<bedrock-device-os>;",
        "input-mode: func(player: player-id) -> option<bedrock-input-mode>;",
        "xuid: func(player: player-id) -> option<string>;",
        "get-player-info: func(player: player-id) -> option<bedrock-player-info>;",
    ] {
        assert!(
            wit_text.contains(expected),
            "wit-bedrock/bedrock.wit missing expected declaration: {expected}"
        );
    }
}

#[test]
fn runtime_tuning_0_1_0_exposes_expected_additive_surface() {
    let wit_text = fs::read_to_string(
        repo()
            .join("crates")
            .join("plugin-host")
            .join("wit-runtime-tuning")
            .join("runtime-tuning.wit"),
    )
    .expect("read wit-runtime-tuning/runtime-tuning.wit");
    for expected in [
        "package beichenmc:runtime-tuning@0.1.0;",
        "record pregen-coverage",
        "view-distance: func() -> s32;",
        "max-view-distance: func() -> s32;",
        "set-view-distance: func(chunks: s32) -> result<s32, string>;",
        "mob-cap: func(category: string) -> option<s32>;",
        "max-mob-cap: func() -> s32;",
        "set-mob-cap: func(category: string, limit: s32) -> result<s32, string>;",
        "memory-limit-mb: func() -> option<u64>;",
        "get-pregen-coverage: func(%world: string, center-x: s32, center-z: s32, radius-blocks: s32) -> option<pregen-coverage>;",
    ] {
        assert!(
            wit_text.contains(expected),
            "wit-runtime-tuning/runtime-tuning.wit missing expected declaration: {expected}"
        );
    }
}

#[test]
fn fast_batch_0_1_0_exposes_expected_additive_surface() {
    let wit_text = fs::read_to_string(
        repo()
            .join("crates")
            .join("plugin-host")
            .join("wit-fast-batch")
            .join("fast-batch.wit"),
    )
    .expect("read wit-fast-batch/fast-batch.wit");
    for expected in [
        "package beichenmc:fast-batch@0.1.0;",
        "interface fast-host",
        "record light-player-state",
        "record item-summary",
        "online-player-states: func() -> list<light-player-state>;",
        "has-permissions-batch: func(player: string, nodes: list<string>) -> list<bool>;",
        "has-permissions-mask: func(player: string, nodes: list<string>) -> u64;",
        "get-item-summaries: func(player: string) -> list<item-summary>;",
        "set-handler-listening: func(handler: u32, listening: bool);",
    ] {
        assert!(
            wit_text.contains(expected),
            "wit-fast-batch/fast-batch.wit missing expected declaration: {expected}"
        );
    }
}
