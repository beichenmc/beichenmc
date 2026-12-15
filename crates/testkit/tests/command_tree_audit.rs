//! Audit of the declared command tree (`ClientboundCommands`) against the runtime dispatcher.
//!
//! Both are the same `Dispatcher`, so what can drift is the wiring around it:
//!
//! - a command the server answers *outside* the tree (PL-Hide's plugin-list roots used to be
//!   player-only intercepts: the client never saw `/pl` or `/plugins`, and console dispatch
//!   reported "unknown command") — pinned here by dispatching them;
//! - an `executable` node without a handler: `Server::run_command` only claims a line whose
//!   parsed node `has_handler`, so such a node makes a declared, client-visible command
//!   unreachable;
//! - an argument whose values are enumerable (`brigadier:string` words — worlds, shapes,
//!   schematic names, item ids) with no suggestion provider: the client completes `brigadier:string`
//!   locally with nothing, and the node needs `minecraft:ask_server` + a `suggests(...)` provider
//!   (`Dispatcher::suggests`, `suggest::Values`).
//!
//! Vanilla commands are exempt from the provider rule: their wire nodes must stay byte-identical
//! to vanilla's `ClientboundCommandsPacket` (`command_tree_parity.rs`), where the report carries
//! no suggestion ids. The vanilla root set is read from `commands.json`, the same report the
//! parity test diffs against. Manifest-declared plugin roots are exempt too: their completions
//! are served by the owning guest (`plugins::suggest_to_guests`, `BasicCommand#tabComplete`).

use std::collections::HashSet;

use beichen_server::command::suggest;
use beichen_server::command::{ArgumentKind, NodeKind};
use beichen_testkit::TestServer;

fn report_path() -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let primary = root.join(".vanilla/generated/reports/commands.json");
    if primary.is_file() {
        primary
    } else {
        root.join(format!(".vanilla-cache/{}/generated/reports/commands.json", mc_data::GAME_VERSION))
    }
}

/// The root command literals of vanilla's command report (`commands.json` `children`).
fn vanilla_roots() -> HashSet<String> {
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(report_path()).expect("read commands.json")).expect("parse commands.json");
    report["children"]
        .as_object()
        .expect("report children")
        .keys()
        .cloned()
        .collect()
}

/// A vanilla element of a registry a `resource` / `resource_key` /
/// `resource_or_tag(_key)` argument reads: those parsers look the id up while
/// parsing (`ResourceArgument.parse` &co., against `ParseRegistries`), so a
/// bare word is an unknown id, not a sample. A registry the parse registries
/// do not carry is resolved by its handler, so any identifier reads there.
fn resource_sample(registry: &str) -> &'static str {
    match registry {
        "minecraft:attribute" => "minecraft:max_health",
        "minecraft:entity_type" => "minecraft:pig",
        "minecraft:mob_effect" => "minecraft:speed",
        "minecraft:enchantment" => "minecraft:sharpness",
        "minecraft:damage_type" => "minecraft:generic",
        "minecraft:timeline" => "minecraft:day",
        "minecraft:world_clock" => "minecraft:overworld",
        "minecraft:worldgen/biome" => "minecraft:plains",
        "minecraft:worldgen/structure" => "minecraft:village_plains",
        "minecraft:worldgen/template_pool" => "minecraft:village/desert/town_centers",
        "minecraft:worldgen/feature" => "minecraft:ore_coal",
        "minecraft:advancement" => "minecraft:story/root",
        "minecraft:recipe" => "minecraft:crafting_table",
        "minecraft:point_of_interest_type" => "minecraft:farmer",
        _ => "x",
    }
}

/// One token (or token span) an `ArgumentKind` accepts at parse time, for the
/// line synthesised in [`walk_tree`]. Multi-token kinds join to one argument.
fn sample(arg: &ArgumentKind) -> Vec<String> {
    let toks: Vec<String> = match arg {
        ArgumentKind::Bool => vec!["true".into()],
        ArgumentKind::Gamemode => vec!["survival".into()],
        ArgumentKind::SwingAnimation => vec!["whack".into()],
        ArgumentKind::TemplateMirror => vec!["none".into()],
        ArgumentKind::TemplateRotation => vec!["none".into()],
        ArgumentKind::EntityAnchor => vec!["feet".into()],
        ArgumentKind::TeamColor => vec!["red".into()],
        // `HexColorArgument` reads an unquoted string: no `#` (`HexColorArgument`).
        ArgumentKind::HexColor => vec!["FFFFFF".into()],
        ArgumentKind::Uuid => vec!["00000000-0000-0000-0000-000000000001".into()],
        ArgumentKind::Entity { .. } | ArgumentKind::Player | ArgumentKind::ScoreHolder | ArgumentKind::ScoreHolderOne => {
            vec!["@s".into()]
        }
        // `GameProfileArgument.parse`: a selector that includes entities (`@s`)
        // is `argument.player.entities`; a bare player name reads cleanly.
        ArgumentKind::GameProfile => vec!["Steve".into()],
        ArgumentKind::Integer => vec!["1".into()],
        // A value inside the declared bounds (`int_arg`'s range check).
        ArgumentKind::IntegerRange { min, max } => {
            vec![min.unwrap_or(1).max(1).min(max.unwrap_or(i32::MAX)).to_string()]
        }
        ArgumentKind::Float | ArgumentKind::Double => vec!["1.0".into()],
        ArgumentKind::FloatMin { min } => vec![(*min).max(1.0).to_string()],
        ArgumentKind::FloatBounded { min, max } => vec![(*min).max(1.0).min(*max).to_string()],
        ArgumentKind::DoubleRange { min, max } => {
            vec![min.unwrap_or(1.0).max(1.0).min(max.unwrap_or(f64::MAX)).to_string()]
        }
        ArgumentKind::Time { min } => vec![format!("{}t", (*min).max(1))],
        ArgumentKind::IntRange | ArgumentKind::FloatRange => vec!["1".into()],
        ArgumentKind::Vec3 | ArgumentKind::BlockPos => vec!["0".into(), "0".into(), "0".into()],
        ArgumentKind::Vec2 | ArgumentKind::Rotation | ArgumentKind::ColumnPos => vec!["0".into(), "0".into()],
        ArgumentKind::Swizzle => vec!["x".into()],
        ArgumentKind::Operation => vec!["+=".into()],
        ArgumentKind::ScoreboardSlot => vec!["sidebar".into()],
        // Validated at parse time like vanilla (`ObjectiveCriteriaArgument.parse`, `ObjectiveCriteriaArgument`).
        ArgumentKind::ObjectiveCriteria => vec!["dummy".into()],
        ArgumentKind::Particle => vec!["minecraft:cloud".into()],
        // Validated at parse time like vanilla (`BlockStateArgument.parse`, `BlockPredicateArgument.parse`): the sample
        // must name a real block.
        ArgumentKind::BlockState | ArgumentKind::BlockPredicate => vec!["minecraft:stone".into()],
        // `ResourceOrIdArgument` resolves an id at parse time (`ResourceOrIdArgument`) and a bare number
        // reads as an id; an inline `{…}` constant is the registry-free sample.
        ArgumentKind::ContextFloatProvider => vec![r#"{type:"minecraft:constant",value:1.0}"#.into()],
        ArgumentKind::ContextIntProvider => vec![r#"{type:"minecraft:constant",value:1}"#.into()],
        // Validated at parse time: a loot slot name (`SlotArgument.parse`), a `minecraft:predicate` id (a vanilla
        // predicate, `datapack_ids`), an item predicate (`ItemPredicateArgument.parse`) and the item modifier (vanilla
        // ships none, so an inline function is the sample, as for the providers above).
        ArgumentKind::ItemSlot => vec!["container.0".into()],
        ArgumentKind::LootPredicate => vec!["minecraft:block/fast_cooking".into()],
        ArgumentKind::LootTable => vec!["minecraft:blocks/stone".into()],
        ArgumentKind::ItemPredicate => vec!["minecraft:stone".into()],
        // `ItemParser.readItem` checks the id at parse time: a real item, with its `[…]` list when there is one.
        ArgumentKind::Item => vec!["minecraft:stone".into()],
        ArgumentKind::LootModifier => vec![r#"{type:"minecraft:set_count",count:1}"#.into()],
        // `SlotSourceArgument.parse` reads a `SlotRanges` name first: a canonical slot name.
        ArgumentKind::SlotSource => vec!["container.0".into()],
        // `FeatureArgument` (`ResourceOrIdArgument` over `minecraft:worldgen/feature`): a registry id.
        ArgumentKind::Feature => vec!["minecraft:ore_coal".into()],
        // `ResourceOrIdArgument` over `minecraft:dialog`: an inline dialog value (a `type` + `title`).
        ArgumentKind::Dialog => vec![r#"{type:"minecraft:notice",title:"Hi"}"#.into()],
        // `StyleArgument.style`: an SNBT style map; the empty map is the empty style.
        ArgumentKind::Style => vec!["{}".into()],
        ArgumentKind::Resource { registry } | ArgumentKind::ResourceKey { registry } => vec![resource_sample(registry).into()],
        ArgumentKind::ResourceOrTag { registry } | ArgumentKind::ResourceOrTagKey { registry } => {
            vec![resource_sample(registry).into()]
        }
        // `CompoundTagArgument` / `NbtTagArgument` read the SNBT value at parse time: a real compound or tag.
        ArgumentKind::NbtCompound => vec!["{}".into()],
        ArgumentKind::NbtTag => vec!["1".into()],
        // Greedy/message/SNBT kinds consume the rest of the line — they only
        // appear as the last argument, so one word is enough.
        _ => vec!["x".into()],
    };
    toks
}

/// Everything a real dispatch needs, walked for every registered node. Returns
/// `(executable problems, dead nodes, synthesised lines that failed to parse)`.
///
/// `lines` holds, per executable node, the token path that reaches it (`line` =
/// root literal + literal names + [`sample`] tokens for argument ancestors).
fn walk_tree(d: &beichen_server::command::Dispatcher, out_lines: &mut Vec<String>) -> Vec<String> {
    let mut path: Vec<String> = Vec::new();
    let mut visited = vec![false; d.nodes().len()];
    let mut problems = Vec::new();

    fn usage(d: &beichen_server::command::Dispatcher, node: usize) -> String {
        match &d.nodes()[node].kind {
            NodeKind::Literal(name) => name.clone(),
            NodeKind::Argument { name, .. } => format!("<{name}>"),
        }
    }

    fn rec(
        d: &beichen_server::command::Dispatcher,
        node: usize,
        path: &mut Vec<String>,
        visited: &mut [bool],
        problems: &mut Vec<String>,
        out_lines: &mut Vec<String>,
    ) {
        if visited[node] || path.len() > 48 {
            return;
        }
        visited[node] = true;
        let n = &d.nodes()[node];
        if n.executable {
            if !d.has_handler(node) {
                problems.push(format!("executable node {} has no handler ({})", usage(d, node), path.join(" ")));
            }
            out_lines.push(path.join(" "));
        } else if n.children.is_empty() && n.redirect.is_none() {
            problems.push(format!("dead node {} ({}): no handler, no children, no redirect", usage(d, node), path.join(" ")));
        }
        for &c in &n.children {
            // The path below `node` is literal names and `sample` tokens; the
            // node's own tokens were pushed by its parent's iteration.
            let mark = path.len();
            match &d.nodes()[c].kind {
                NodeKind::Literal(name) => path.push(name.clone()),
                NodeKind::Argument { arg, .. } => path.extend(sample(arg)),
            }
            rec(d, c, path, visited, problems, out_lines);
            path.truncate(mark);
        }
    }

    for &root in &d.nodes()[0].children {
        let mark = path.len();
        match &d.nodes()[root].kind {
            NodeKind::Literal(name) => path.push(name.clone()),
            NodeKind::Argument { arg, .. } => path.extend(sample(arg)),
        }
        rec(d, root, &mut path, &mut visited, &mut problems, out_lines);
        path.truncate(mark);
    }

    // Node 0 is the root itself; the walk starts at its children.
    visited[0] = true;
    // Every registered node must be reachable from a root through child edges.
    for (i, seen) in visited.iter().enumerate() {
        if !*seen {
            problems.push(format!("unreachable node {i} ({})", usage(d, i)));
        }
    }
    problems
}

#[test]
fn every_command_the_parser_accepts_is_declared_and_dispatchable() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let d = srv.server.commands();
    let mut lines = Vec::new();
    let problems = walk_tree(d, &mut lines);
    assert!(problems.is_empty(), "command tree audit:\n{}", problems.join("\n"));

    // Every synthesised command line (one per executable node) must parse to
    // an executable, handler-backed node — the same test the client performs
    // when it sends the line up.
    let mut bad = Vec::new();
    for line in &lines {
        match d.parse(line) {
            Some(p) if p.ok && d.has_handler(p.node) => {}
            Some(p) => bad.push(format!("{line:?} -> node {} ok={} handler={}", p.node, p.ok, d.has_handler(p.node))),
            None => bad.push(format!("{line:?} -> no parse")),
        }
    }
    assert!(bad.is_empty(), "declared paths that do not parse:\n{}", bad.join("\n"));

    // The plugin-list roots (`/pl`, `/plugins`) are the `plhide` guest's now: the host declares neither.
    for alias in ["ver", "bukkit:ver", "bukkit:version"] {
        let parsed = srv.server.commands().parse(alias);
        assert!(
            parsed.is_some_and(|p| p.ok),
            "/{alias} should parse through its redirect to /version"
        );
    }
}

#[test]
fn enumerable_arguments_carry_suggestion_providers() {
    let srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let d = srv.server.commands();
    let vanilla = vanilla_roots();
    let plugin_roots: HashSet<&str> = srv.server.services.plugin_commands.iter().map(String::as_str).collect();

    // The root a node hangs under: BFS from each root literal.
    let mut root_of: Vec<Option<usize>> = vec![None; d.nodes().len()];
    let mut queue = Vec::new();
    for &r in &d.nodes()[0].children {
        root_of[r] = Some(r);
        queue.push(r);
    }
    while let Some(i) = queue.pop() {
        for &c in &d.nodes()[i].children {
            if root_of[c].is_none() {
                root_of[c] = root_of[i];
                queue.push(c);
            }
        }
    }
    let root_name = |i: usize| -> String {
        match &d.nodes()[root_of[i].unwrap_or(i)].kind {
            NodeKind::Literal(name) => name.clone(),
            _ => String::new(),
        }
    };

    let mut missing = Vec::new();
    for (i, node) in d.nodes().iter().enumerate() {
        let NodeKind::Argument { name, arg } = &node.kind else { continue };
        // Only `brigadier:string` single/phrase words are enumerable-but-untyped:
        // the client completes them with nothing and needs `ask_server` + a
        // provider. Every other kind either completes client-side
        // (registries, entities, gamemode, bool…) or is free text (greedy,
        // message, SNBT).
        if !matches!(arg, ArgumentKind::Word | ArgumentKind::Phrase) {
            continue;
        }
        let root = root_name(i);
        if vanilla.contains(&root) || plugin_roots.contains(root.as_str()) {
            continue;
        }
        if node.suggest.is_none() && node.suggestion.is_none() {
            missing.push(format!("{root}/…/{name}"));
        }
    }
    assert!(
        missing.is_empty(),
        "enumerable word arguments with no suggestion provider (add `ask_server` + `suggests`):\n{}",
        missing.join("\n")
    );
}

#[test]
fn pregen_tree_matches_its_grammar() {
    let srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    let d = srv.server.commands();

    // Every accepted form (Chunky's `/chunky` grammar): a bare `/pregen`
    // summary, `world` alone (source's world) and each documented argument
    // chain — each parses to an executable, handler-backed node.
    for line in [
        "pregen",
        "pregen world",
        "pregen world world",
        "pregen center 0 0",
        "pregen radius 5000",
        "pregen shape square",
        "pregen start",
        "pregen start world",
        "pregen start world square",
        "pregen start world square 0 0",
        "pregen start world square 0 0 5000",
        "pregen pause",
        "pregen pause world",
        "pregen continue world_nether",
        "pregen cancel world_the_end",
        "pregen progress",
        // The redirect alias walks the same tree.
        "pregenerate start world square 0 0 5000",
        "pregenerate progress",
    ] {
        let parsed = d.parse(line);
        assert!(
            parsed.is_some_and(|p| p.ok && d.has_handler(p.node)),
            "{line:?} should parse to an executable handler node"
        );
    }
    // `pregenerate` alone is incomplete like `/pregen` is on vanilla's `/tp`
    // pattern: the redirect target must be executable for the alias to run
    // (Brigadier ends on the redirect node itself).
    assert!(d.parse("pregenerate").is_none() || !d.parse("pregenerate").unwrap().ok);
}

#[test]
fn pregen_suggestions_cover_every_argument() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();

    let complete = |srv: &TestServer, line: &str| -> Vec<String> {
        let mut out: Vec<String> = suggest::suggest(&srv.server, line, 1)
            .map(|s| s.suggestions.into_iter().map(|e| e.text).collect())
            .unwrap_or_default();
        out.sort();
        out.dedup();
        out
    };

    // Root children: every subcommand literal the tree declares.
    let subs = complete(&srv, "pregen ");
    for word in ["world", "center", "radius", "shape", "start", "pause", "continue", "cancel", "progress"] {
        assert!(subs.iter().any(|s| s == word), "pregen subcommand {word} not suggested: {subs:?}");
    }
    // World arguments answer every name `resolve_level` accepts.
    for line in ["pregen world ", "pregen start ", "pregen pause "] {
        let worlds = complete(&srv, line);
        assert!(
            worlds.iter().any(|s| s == "world") && worlds.iter().any(|s| s == "minecraft:overworld"),
            "{line:?} should suggest world names, got {worlds:?}"
        );
    }
    // The shape argument offers exactly the accepted words.
    for line in ["pregen shape ", "pregen start world "] {
        let shapes = complete(&srv, line);
        assert_eq!(shapes, ["circle", "square"], "{line:?}");
    }
}

#[test]
fn plugin_shaped_tree_passes_the_same_audit() {
    // The manifest path (`register_plugin_command` + `register_sub_tree`): a
    // literal root, a greedy `args` fallback and literal subcommands. The same
    // invariants must hold for tree shapes plugins add at load time.
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    {
        let d = srv.server.commands_mut();
        let root = d.literal("uhc");
        d.mark_executable(root);
        let args = d.child(root, NodeKind::Argument { name: "args".into(), arg: ArgumentKind::Greedy }, 0);
        d.mark_executable(args);
        let spec = d.child(root, NodeKind::Literal("spec".into()), 0);
        let list = d.child(spec, NodeKind::Literal("list".into()), 0);
        d.mark_executable(list);
        srv.server.services.plugin_commands.push("uhc".to_string());
    }
    let d = srv.server.commands();
    let mut lines = Vec::new();
    let mut problems = walk_tree(d, &mut lines);
    // Handler-less executables are legal for plugin routing (`game_command`),
    // so filter that one complaint out for the synthetic root.
    problems.retain(|p| !p.contains("has no handler"));
    assert!(problems.is_empty(), "plugin-shaped tree audit:\n{}", problems.join("\n"));
    assert!(d.parse("uhc spec list").is_some_and(|p| p.ok));
    // An unknown subcommand root word still lands on the greedy `args` fallback
    // (`register_plugin_command`'s catch-all for `/uhc <anything>`).
    assert!(d.parse("uhc anything").is_some_and(|p| p.ok));
    // …but a declared literal sibling wins the branch: once `spec` matched, its
    // children are the only candidates (`CommandNode.getRelevantNodes`), so a
    // word `spec` does not accept is a parse error, not greedy `args` input —
    // the same rule `command_suggest_plugin_tree`'s header documents.
    assert!(d.parse("uhc spec anything").is_none());
}

/// The grant rule reads `mc_data::command_roots` (`Dispatcher::granted_nodes`); it must list exactly the roots of the
/// report this audit and `command_tree_parity` diff against, or `minecraft.command.<root>` would open the wrong set.
#[test]
fn the_vanilla_root_list_is_the_command_report_children() {
    let from_report = vanilla_roots();
    let from_data: HashSet<String> = mc_data::command_roots::vanilla_roots().map(str::to_string).collect();
    assert_eq!(from_data, from_report, "run tools/extractor/gen_command_roots.sh");
}
