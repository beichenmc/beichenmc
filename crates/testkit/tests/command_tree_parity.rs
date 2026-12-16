//! The `ClientboundCommands` tree the server sends, against vanilla 26.4's command report
//! (`.vanilla/generated/reports/commands.json`, the data generator's `CommandsReport`).
//! Completions are checked separately by the command parsing oracle.
//!
//! `FakeClient` decodes the packet; both sides are normalised to the report's shape: `type`,
//! `executable`, `parser`, `properties`, `redirect` (the target's path of names from
//! the root) and `children` keyed by name. The report's `permissions` are server-side only, so they
//! are dropped from the vanilla side. Every difference is listed; the test fails on any that is new or
//! resolved against `fixtures/command_tree_open_diffs.txt`.
//!
//! Open divergences at op 4 (by cause):
//! - server-native extras (16: `/chat`, `/autoteamchat`, `/tps`,
//!   `/debugpoi`, the `/vanish`, `/sv`, `/v`, `/supervanish` family, the `/invsee`, `/invgive`, `/invclear`,
//!   `/endersee`, `/endergive`, `/enderclear` family, `/raid`, `/warden_spawn_tracker`): deliberate server
//!   features, kept in the baseline by decision.
//! - the `execute run` and `return run` root redirects are compared (`root_redirects`), so none is open.
//! - feature commands not implemented (5): `jfr`, `perf`, `publish`, `test`, `unpublish`.
//! - experiment-gated subtrees the generated report carries but a default-features server never
//!   builds are projected out of the report (`default_feature_projection`), not baselined below:
//!   `max_minecart_speed` (both spellings) exists only under the `minecart_improvements`
//!   experiment, which `DEFAULT_FLAGS = VANILLA_SET` does not enable, so neither a dedicated
//!   vanilla server nor this server's registrar builds its `/gamerule` literal.
//!
//! The visible tree at op levels 0-3 is ratcheted too (`fixtures/command_tree_permission_diffs.txt`, one
//! `L{level} {path} vanilla-only|server-only` per line): the same server-native extras show at their own levels,
//! and the feature commands are `vanilla-only` at levels 2-3. `difficulty`, `tp` and `xp` are gated at gamemasters
//! (`DifficultyCommand`, `TeleportCommand`, `ExperienceCommand`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::{Decode, VarInt};
use serde_json::{Map, Value};

fn report_path() -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let primary = root.join(".vanilla/generated/reports/commands.json");
    if primary.is_file() {
        primary
    } else {
        root.join(format!(".vanilla-cache/{}/generated/reports/commands.json", mc_data::GAME_VERSION))
    }
}

fn name_of(node: &up::CommandNode) -> &str {
    match &node.stub {
        up::CommandNodeStub::Root => "",
        up::CommandNodeStub::Literal { name } => name,
        up::CommandNodeStub::Argument { name, .. } => name,
    }
}

/// The report's `parser` key for a decoded argument (the `command_argument_type` registry name).
fn parser_name(arg: &up::CommandArgument) -> String {
    use up::CommandArgument as A;
    let name = match arg {
        A::Bool => "brigadier:bool",
        A::Float { .. } => "brigadier:float",
        A::Double { .. } => "brigadier:double",
        A::Integer { .. } => "brigadier:integer",
        A::Long { .. } => "brigadier:long",
        A::String(_) => "brigadier:string",
        A::Entity { .. } => "minecraft:entity",
        A::GameProfile => "minecraft:game_profile",
        A::BlockPos => "minecraft:block_pos",
        A::Vec3 => "minecraft:vec3",
        A::ItemStack => "minecraft:item_stack",
        A::Message => "minecraft:message",
        A::ResourceLocation => "minecraft:resource_location",
        A::Time { .. } => "minecraft:time",
        A::Raw { id, .. } => {
            return mc_data::registry::entry_name("minecraft:command_argument_type", *id).unwrap_or("?").to_string();
        }
    };
    name.to_string()
}

/// The report's `properties` for a decoded argument; `None` when the report omits them.
fn properties(arg: &up::CommandArgument) -> Option<Value> {
    use up::CommandArgument as A;
    let mut m = Map::new();
    match arg {
        A::Integer { min, max } => {
            if let Some(v) = min {
                m.insert("min".into(), Value::from(*v));
            }
            if let Some(v) = max {
                m.insert("max".into(), Value::from(*v));
            }
        }
        A::Long { min, max } => {
            if let Some(v) = min {
                m.insert("min".into(), Value::from(*v));
            }
            if let Some(v) = max {
                m.insert("max".into(), Value::from(*v));
            }
        }
        A::Float { min, max } => {
            if let Some(v) = min {
                m.insert("min".into(), Value::from(f64::from(*v)));
            }
            if let Some(v) = max {
                m.insert("max".into(), Value::from(f64::from(*v)));
            }
        }
        A::Double { min, max } => {
            if let Some(v) = min {
                m.insert("min".into(), Value::from(*v));
            }
            if let Some(v) = max {
                m.insert("max".into(), Value::from(*v));
            }
        }
        A::String(kind) => {
            let ty = match *kind as i32 {
                0 => "word",
                1 => "phrase",
                _ => "greedy",
            };
            m.insert("type".into(), Value::from(ty));
        }
        A::Entity { single, players_only } => {
            m.insert("type".into(), Value::from(if *players_only { "players" } else { "entities" }));
            m.insert("amount".into(), Value::from(if *single { "single" } else { "multiple" }));
        }
        A::Time { min } => {
            m.insert("min".into(), Value::from(*min));
        }
        A::Vec3 => {
            m.insert("auto_center".into(), Value::Bool(true));
        }
        A::Raw { id: 60 | 61, bytes } => {
            m.insert("auto_center".into(), Value::Bool(bytes.first().is_some_and(|b| *b != 0)));
        }
        A::Raw { id: 7 | 8 | 30 | 31 | 32 | 50, bytes } => {
            let mut r = bytes.as_slice();
            if let Ok(VarInt(ctx)) = VarInt::decode(&mut r) {
                if let Some(name) = mc_data::registry::entry_name("minecraft:context_key_set", ctx) {
                    m.insert("context".into(), Value::from(name));
                }
            }
        }
        A::Raw { id: 43 | 45 | 46, bytes } => {
            // `minecraft:resource` (43), `minecraft:resource_or_tag` (45),
            // `minecraft:resource_selector` (46) carry the registry key `Identifier`
            // (VarInt length, UTF-8), which the report prints as `registry`.
            if let Some(&len) = bytes.first() {
                let len = usize::from(len);
                if bytes.len() >= 1 + len {
                    let key = String::from_utf8_lossy(&bytes[1..1 + len]).into_owned();
                    m.insert("registry".into(), Value::from(key));
                }
            }
        }
        // `minecraft:score_holder` (48 in 26.4) flags: bit 0 is `multiple` (`amount`).
        A::Raw { id: 48, bytes } => {
            let multiple = bytes.first().is_some_and(|b| b & 1 != 0);
            m.insert("amount".into(), Value::from(if multiple { "multiple" } else { "single" }));
        }
        _ => {}
    }
    (!m.is_empty()).then_some(Value::Object(m))
}

/// Names of the first path from the root to each node (the report's redirect format).
fn paths(tree: &up::Commands) -> Vec<Option<Vec<String>>> {
    let mut out: Vec<Option<Vec<String>>> = vec![None; tree.entries.len()];
    let root = tree.root_index as usize;
    let mut stack = vec![(root, Vec::<String>::new())];
    while let Some((idx, path)) = stack.pop() {
        if out[idx].is_some() {
            continue;
        }
        out[idx] = Some(path.clone());
        for &c in &tree.entries[idx].children {
            let mut p = path.clone();
            p.push(name_of(&tree.entries[c as usize]).to_string());
            stack.push((c as usize, p));
        }
    }
    out
}

fn node_json(tree: &up::Commands, paths: &[Option<Vec<String>>], idx: usize) -> Value {
    let node = &tree.entries[idx];
    let mut m = Map::new();
    let ty = match &node.stub {
        up::CommandNodeStub::Root => "root",
        up::CommandNodeStub::Literal { .. } => "literal",
        up::CommandNodeStub::Argument { .. } => "argument",
    };
    m.insert("type".into(), Value::from(ty));
    if node.executable {
        m.insert("executable".into(), Value::Bool(true));
    }
    if let up::CommandNodeStub::Argument { properties: arg, .. } = &node.stub {
        m.insert("parser".into(), Value::from(parser_name(arg)));
        if let Some(p) = properties(arg) {
            m.insert("properties".into(), p);
        }
    }
    if !node.children.is_empty() {
        let mut children = Map::new();
        for &c in &node.children {
            children.insert(name_of(&tree.entries[c as usize]).to_string(), node_json(tree, paths, c as usize));
        }
        m.insert("children".into(), Value::Object(children));
    }
    if let Some(r) = node.redirect {
        let path = paths[r as usize].clone().unwrap_or_default();
        m.insert("redirect".into(), Value::from(path));
    }
    Value::Object(m)
}

/// Project 26.4's argument codecs onto the packet fields used by `node_json`.
/// Loot contexts and centering rules are encoded as the `context` / `auto_center`
/// argument properties.
fn wire_projection(v: &mut Value) {
    let m = v.as_object_mut().expect("command node");
    m.remove("permissions");
    m.remove("custom_suggestion");
    if let Some(Value::Object(mut props)) = m.remove("argument") {
        let ty = props.remove("type").expect("argument codec");
        let parser = match ty.as_str().unwrap() {
            "minecraft:word" | "minecraft:quoted_string" | "minecraft:greedy_string" => {
                let kind = match ty.as_str().unwrap() {
                    "minecraft:word" => "word",
                    "minecraft:quoted_string" => "phrase",
                    _ => "greedy",
                };
                props.insert("type".into(), Value::from(kind));
                "brigadier:string"
            }
            "minecraft:integer" => "brigadier:integer",
            "minecraft:float" => "brigadier:float",
            "minecraft:double" => "brigadier:double",
            "minecraft:long" => "brigadier:long",
            "minecraft:bool" => "brigadier:bool",
            "minecraft:entity" => {
                let players = props.remove("players_only").unwrap().as_bool().unwrap();
                let single = props.remove("single_result").unwrap().as_bool().unwrap();
                props.insert("type".into(), Value::from(if players { "players" } else { "entities" }));
                props.insert("amount".into(), Value::from(if single { "single" } else { "multiple" }));
                "minecraft:entity"
            }
            "minecraft:score_holder" => {
                let multiple = props.remove("multiple").unwrap().as_bool().unwrap();
                props.insert("amount".into(), Value::from(if multiple { "multiple" } else { "single" }));
                "minecraft:score_holder"
            }
            "minecraft:time" => {
                props.entry("min").or_insert(Value::from(i32::MIN));
                "minecraft:time"
            }
            other => other,
        };
        m.insert("parser".into(), Value::from(parser));
        if !props.is_empty() {
            m.insert("properties".into(), Value::Object(props));
        }
    }
    if let Some(Value::Object(children)) = m.get_mut("children") {
        for child in children.values_mut() {
            wire_projection(child);
        }
    }
}

/// Project the generated report onto a default-features dedicated server's tree. The report
/// (`CommandsReport`) is generated with every experiment enabled, so it carries subtrees a
/// default world (`DEFAULT_FLAGS = VANILLA_SET`, `FeatureFlags`) never builds — today the
/// `minecart_improvements`-gated `max_minecart_speed` rule, whose `/gamerule` literal only
/// `GameRuleCommand.buildRuleArguments` builds for a world enabling that flag (a dedicated
/// oracle server likewise excludes it). Drop those `/gamerule` subtrees, in both spellings,
/// by the same `beichen_world::gamerules::EXPERIMENT_GATED_RULES` the registrar consults, so
/// registration and projection cannot drift. Only vanilla-side nodes the default feature set
/// cannot produce are removed: a server that wrongly registered a gated rule still diffs as
/// server-only, so nothing here masks a divergence into the open-diffs baseline.
fn default_feature_projection(v: &mut Value) {
    if let Some(children) = v.pointer_mut("/children/gamerule/children").and_then(Value::as_object_mut) {
        for rule in beichen_world::gamerules::EXPERIMENT_GATED_RULES {
            children.remove(*rule);
            children.remove(&format!("minecraft:{rule}"));
        }
    }
}

/// The report has no `redirect` on two nodes that redirect to the root: `execute … run` is
/// `redirect(dispatcher.getRoot())` (`ExecuteCommand`), and `return run` is
/// `forward(dispatcher.getRoot(), …)` (`ReturnCommand`). The generated report writes no redirect
/// to the root, so the vanilla side gets the empty path those sources set; the server sends it on the wire.
fn root_redirects(v: &mut Value) {
    for path in ["/children/execute/children/run", "/children/return/children/run"] {
        if let Some(Value::Object(m)) = v.pointer_mut(path) {
            m.insert("redirect".into(), Value::Array(Vec::new()));
        }
    }
}

fn same_number(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() <= 1e-6 * x.abs().max(1.0),
        _ => false,
    }
}

fn diff(path: &str, want: &Value, got: &Value, out: &mut Vec<String>) {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => {
            for (k, wv) in w {
                match g.get(k) {
                    Some(gv) => diff(&format!("{path}/{k}"), wv, gv, out),
                    None => out.push(format!("{path}/{k}: vanilla has {wv}, server has none")),
                }
            }
            for (k, gv) in g {
                if !w.contains_key(k) {
                    out.push(format!("{path}/{k}: server has {gv}, vanilla has none"));
                }
            }
        }
        _ if want.is_number() && got.is_number() => {
            if !same_number(want, got) {
                out.push(format!("{path}: vanilla {want}, server {got}"));
            }
        }
        _ if want != got => out.push(format!("{path}: vanilla {want}, server {got}")),
        _ => {}
    }
}

/// The open differences, one per line, as [`diff`] prints them. Every entry is a real divergence from
/// vanilla that is not yet ported; the test fails on a new one and on a resolved one (so the file
/// shrinks with every fix). Regenerate after a fix by copying the printed differences into the file.
const OPEN_DIFFS: &str = include_str!("fixtures/command_tree_open_diffs.txt");

#[test]
fn the_command_tree_matches_vanilla_report() {
    // No plugins: their commands (`/tps`, `/chat`, `/vanish`, the `//` WorldEdit family) are not vanilla.
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot vanilla");
    srv.setup_platform();
    // The join tree is filtered by the player's op level (`Commands.fillUsableCommands`,
    // `Commands`); the report is the full tree, so the player is an operator (level 4).
    let mut c = FakeClient::connect(&mut srv, "CmdTree");
    c.sync(&mut srv, 4);
    srv.cmd("op CmdTree");
    c.sync(&mut srv, 8);
    let tree = c.commands.clone().expect("the join sends ClientboundCommands");

    let p = paths(&tree);
    let server = node_json(&tree, &p, tree.root_index as usize);

    let mut vanilla: Value = serde_json::from_str(&std::fs::read_to_string(report_path()).expect("read commands.json"))
        .expect("parse commands.json");
    wire_projection(&mut vanilla);
    root_redirects(&mut vanilla);
    default_feature_projection(&mut vanilla);

    let mut out = Vec::new();
    diff("", &vanilla, &server, &mut out);
    let mut open: Vec<&str> = OPEN_DIFFS.lines().filter(|l| !l.is_empty()).collect();
    open.sort_unstable();
    let mut now: Vec<&str> = out.iter().map(String::as_str).collect();
    now.sort_unstable();
    let new: Vec<&&str> = now.iter().filter(|l| open.binary_search(l).is_err()).collect();
    let resolved: Vec<&&str> = open.iter().filter(|l| now.binary_search(l).is_err()).collect();
    assert!(
        new.is_empty() && resolved.is_empty(),
        "vanilla command tree: {} new difference(s), {} resolved (update fixtures/command_tree_open_diffs.txt):\nNEW:\n{}\nRESOLVED:\n{}",
        new.len(),
        resolved.len(),
        new.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("\n"),
        resolved.iter().map(|s| s.to_string()).collect::<Vec<_>>().join("\n"),
    );
}

/// The report's required level for a node (`permissions`, `minecraft:command_level`): gamemasters is 2,
/// admins 3, owners 4, and a node without `permissions` is shown to everyone.
fn required_level(node: &Value) -> u8 {
    match node.get("permissions").and_then(|p| p.get("permission")).and_then(|p| p.get("level")).and_then(Value::as_str) {
        Some("gamemasters") => 2,
        Some("admins") => 3,
        Some("owners") => 4,
        _ => 0,
    }
}

/// Paths of the vanilla report visible at `level`: a node is kept when its requirement is met, and its
/// subtree with it (`Commands.fillUsableCommands`, `Commands`).
fn visible_vanilla(node: &Value, level: u8, prefix: &str, out: &mut std::collections::BTreeSet<String>) {
    let Some(children) = node.get("children").and_then(Value::as_object) else { return };
    for (name, child) in children {
        if required_level(child) > level {
            continue;
        }
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
        out.insert(path.clone());
        visible_vanilla(child, level, &path, out);
    }
}

/// Paths of the packet's tree: every node the client was sent.
fn visible_server(tree: &up::Commands, idx: usize, prefix: &str, out: &mut std::collections::BTreeSet<String>) {
    for &c in &tree.entries[idx].children {
        let name = name_of(&tree.entries[c as usize]);
        let path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
        out.insert(path.clone());
        visible_server(tree, c as usize, &path, out);
    }
}

/// The open permission divergences, one per line (`L{level} {path} vanilla-only|server-only`); the test
/// fails on a new one and on a resolved one, as the tree ratchet does.
const PERM_DIFFS: &str = include_str!("fixtures/command_tree_permission_diffs.txt");

#[test]
fn the_visible_tree_matches_the_report_permissions_at_each_op_level() {
    let mut srv = TestServer::with_profile_no_plugins("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "CmdTree");
    c.sync(&mut srv, 4);
    srv.cmd("op CmdTree");
    c.sync(&mut srv, 4);
    let eid = srv.eid("CmdTree");
    let mut report: Value = serde_json::from_str(&std::fs::read_to_string(report_path()).expect("read commands.json"))
        .expect("parse commands.json");
    // Same default-features projection as the op-4 tree: the report's experiment-gated
    // `/gamerule` literals are not visible on a default server at any op level either.
    default_feature_projection(&mut report);

    let mut out: Vec<String> = Vec::new();
    for level in 0u8..=3 {
        // The packet is filtered by the player's op level, and `send_permission_level` resends it.
        srv.server.players.players.get_mut(&eid).expect("player").op_level = level;
        srv.server.send_permission_level(eid);
        c.sync(&mut srv, 2);
        let tree = c.commands.clone().expect("the level change sends ClientboundCommands");
        let mut want = std::collections::BTreeSet::new();
        visible_vanilla(&report, level, "", &mut want);
        let mut got = std::collections::BTreeSet::new();
        visible_server(&tree, tree.root_index as usize, "", &mut got);
        out.extend(want.difference(&got).map(|p| format!("L{level} {p} vanilla-only")));
        out.extend(got.difference(&want).map(|p| format!("L{level} {p} server-only")));
    }
    out.sort_unstable();
    let mut open: Vec<&str> = PERM_DIFFS.lines().filter(|l| !l.is_empty()).collect();
    open.sort_unstable();
    let new: Vec<&String> = out.iter().filter(|l| open.binary_search(&l.as_str()).is_err()).collect();
    let resolved: Vec<&&str> = open.iter().filter(|l| out.binary_search(&l.to_string()).is_err()).collect();
    assert!(
        new.is_empty() && resolved.is_empty(),
        "visible tree at op levels 0-3: {} new, {} resolved (update fixtures/command_tree_permission_diffs.txt):\nNEW:\n{}\nRESOLVED:\n{}",
        new.len(),
        resolved.len(),
        new.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"),
        resolved.iter().map(|s| **s).collect::<Vec<_>>().join("\n"),
    );
}
