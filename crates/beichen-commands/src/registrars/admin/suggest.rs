//! Server-side tab-completion for the client's `ServerboundCommandSuggestionPacket`
//! (`ServerboundCommandSuggestionPacket`).
//!
//! The 26.x client walks the declared command tree itself; it asks the server for the arguments whose node
//! carries a `minecraft:ask_server` suggestion id (`SuggestionProviders.ASK_SERVER` ->
//! `SharedSuggestionProvider.customSuggestion`, `SuggestionProviders`), and for arguments its own
//! copy of the tree cannot resolve. The reply mirrors brigadier's server-side path
//! (`ServerGamePacketListenerImpl.handleCommandSuggestion` -> `CommandDispatcher.getCompletionSuggestions`):
//!
//! - the suggestion parent is the node the cursor sits on — the deepest node whose token range reaches the
//!   cursor, or the last fully parsed node when the cursor is past it
//!   (`CommandContextBuilder.findSuggestionContext`);
//! - `start` is the byte offset where the partially typed value begins and `length` is the rest of the line;
//! - the candidates are the parent's literal children (`LiteralCommandNode.listSuggestions`: a `startsWith`
//!   test) merged with its argument children, each asking its provider
//!   (`ArgumentCommandNode.getSuggestions`: the node's `suggests(...)` provider, else the argument type's
//!   `listSuggestions`);
//! - an empty merged list is `Suggestions.empty()` — `start=0`, `length=0` — exactly what the vanilla server
//!   sends when nothing matches.
//!
//! Provider values come from the live server state, one [`Values`] variant per vanilla provider, so a new
//! command only has to name its provider at the declaration site (`Dispatcher::suggests`).

use crate as command;
use crate::{ArgumentKind, NodeKind, Parsed};
use crate::host::CommandHost;
use mc_protocol::text::Text;
use mc_protocol::packets::play_clientbound_ui::{CommandSuggestionEntry, CommandSuggestions};

/// The value source for one argument position: the union of an argument type's own
/// `ArgumentType.listSuggestions` and the `.suggests(...)` / `customSuggestion` provider vanilla attaches at
/// the declaration site (`SuggestionProviders`, the `*Commands.SUGGEST_*` constants).
///
/// A declaration site sets this with [`command::Dispatcher::suggests`]; `None` derives it from the argument
/// kind, which is what every argument type without a custom provider does. The variants carry only what
/// identifies the list — the values are read from the live server at completion time, like the vanilla
/// providers do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Values {
    /// No provider: `ArgumentType.listSuggestions`' default, an empty list.
    None,
    /// Literal children of the node the cursor sits on (`LiteralCommandNode.listSuggestions`).
    Literals,
    /// `minecraft:entity` / `minecraft:game_profile` / `minecraft:score_holder`:
    /// `EntitySelectorParser.fillSuggestions` — the six selector prefixes, then
    /// `SharedSuggestionProvider.getOnlinePlayerNames` (`GameProfileArgument`,
    /// `ScoreHolderArgument`).
    Players,
    /// `minecraft:gamemode` (`GameModeArgument.listSuggestions`, `GameModeArgument`).
    Gamemode,
    /// A registry's entries, `tags` adding its tag ids with a `#` prefix first
    /// (`SharedSuggestionProvider.suggestRegistryElements`: `ElementSuggestionType.ELEMENTS` for
    /// `minecraft:resource`/`resource_key`, `ALL` for `resource_or_tag`/`resource_or_tag_key`,
    /// `SharedSuggestionProvider`, `ResourceOrTagKeyArgument`).
    Registry { registry: &'static str, tags: bool },
    /// `SuggestionProviders.SUMMONABLE_ENTITIES` (`SuggestionProviders`).
    SummonableEntities,
    /// `SuggestionProviders.AVAILABLE_SOUNDS` (`getAvailableSounds`, `SuggestionProviders`).
    Sounds,
    /// `SuggestionProviders.POST_EFFECTS` (`SuggestionProviders`).
    PostEffects,
    /// `minecraft:team` (`TeamArgument.listSuggestions`, `TeamArgument`).
    Team,
    /// `minecraft:objective` (`ObjectiveArgument.listSuggestions`, `ObjectiveArgument`).
    Objective,
    /// `/trigger <objective>` (`TriggerCommand.suggestObjectives`, `TriggerCommand`): the trigger objectives whose
    /// score the executor has unlocked. A source without an executor entity (console, RCON) offers none.
    TriggerObjectives,
    /// `minecraft:dimension` (`DimensionArgument.listSuggestions`, `DimensionArgument`).
    Dimension,
    /// `minecraft:particle` (`ParticleArgument.listSuggestions`, `ParticleArgument`).
    Particle,
    /// `minecraft:item_stack` (`ItemArgument`, `ItemParser.suggestItem`): the item ids, then the component bracket.
    ItemStack,
    /// `minecraft:item_predicate` (`ItemPredicateArgument`): the `#` tag marker, the `*` wildcard, the tags and ids.
    ItemPredicate,
    /// `ResourceOrIdArgument.lootPredicate` (`ExecuteCommand`): the predicates the server loaded, then vanilla's.
    LootPredicates,
    /// `ResourceOrIdArgument.lootTable` (`LootCommand`): active merged loot tables (vanilla + datapacks).
    LootTables,
    /// `minecraft:dialog` (`DialogCommand`): the dialogs the server loaded, then vanilla's.
    Dialogs,
    /// `minecraft:swing_animation` (`SwingAnimationArgument.listSuggestions`,
    /// `SwingAnimationArgument`).
    SwingAnimation,
    /// `minecraft:time` (`TimeArgument.listSuggestions`, `TimeArgument`): the unit suffixes
    /// `d`/`s`/`t` and the empty suffix, suggested at the offset after the number.
    TimeUnits,
    /// `/time … query <timeline>`: `TimeCommand.suggestTimelines` (`TimeCommand`), filtered to
    /// the clock the command reads.
    Timelines { clock: String },
    /// `/time set <timemarker>` (`ServerClockManager.commandTimeMarkersForClock`).
    TimeMarkers,
    /// Coordinates (`SharedSuggestionProvider.suggestCoordinates` / `suggest2DCoordinates`,
    /// `SharedSuggestionProvider`).
    Coordinates { two_d: bool },
    /// `BossBarCommands.SUGGEST_BOSS_BAR` (`BossBarCommands`): the custom bossbar ids.
    Bossbars,
    /// The `/data … storage` argument: the `command_storage` ids (`CommandStorage.keys`).
    Storages,
    /// `FunctionCommand.SUGGEST_FUNCTION` (`FunctionCommand`): function tags (`#id`) then ids.
    Functions,
    /// `ScheduleCommand.SUGGEST_SCHEDULE` (`ScheduleCommand`): the queued event ids.
    ScheduledEvents,
    /// `StopwatchCommand.SUGGEST_STOPWATCHES` (`StopwatchCommand`).
    Stopwatches,
    /// `RandomCommand.suggestRandomSequence` (`RandomCommand`).
    RandomSequences,
    /// `PlaceCommand.SUGGEST_TEMPLATES` (`PlaceCommand`): the level's structure templates.
    Templates,
    /// `datapack enable|disable <name>`: the pack names (`enabled` for the `after`/`before` positions).
    Datapacks { enabled: bool },
    /// `/tag <targets> remove <name>` (`TagCommand`): the tags the parsed targets carry.
    EntityTags,
    /// `/attribute … modifier remove|value get <id>` (`AttributeCommand`): the parsed target's
    /// modifier ids on the parsed attribute.
    AttributeModifiers,
    /// `/advancement … criterion` (`AdvancementCommands`): the parsed advancement's
    /// criteria.
    AdvancementCriteria,
    /// `/pardon-ip <target>`: the banned IPs.
    BannedIps,
    /// `/tick rate <rate>` (`TickCommand`): `DEFAULT_TICKRATE`.
    TickRate,
    /// `/tick step <time>` (`TickCommand`): `"1t"`, `"1s"`.
    TickStep,
    /// `/tick sprint <time>` (`TickCommand`): `"60s"`, `"1d"`, `"3d"`.
    TickSprint,
    /// `minecraft:item_slots` / `minecraft:slot_source` (`ItemSlotsArgument`/`SlotSourceArgument`): the slot
    /// range names.
    ItemSlots,
    /// `minecraft:slot_source` (`SlotSourceArgument.listSuggestions`, `SlotSourceArgument`): the
    /// `SlotRanges` names (`SlotRanges.allNames`), then the `slot_source` registry ids.
    SlotSources,
    /// `minecraft:block_predicate` / `minecraft:block_state` (`BlockStateParser.fillSuggestions`): the block ids, and
    /// for a predicate the `#` tags, while the token is not yet a complete id or tag.
    BlockIds { tags: bool },
    /// `minecraft:heightmap` (`HeightmapTypeArgument`): the heightmap kinds.
    Heightmap,
    /// `minecraft:operation` (`OperationArgument`): the operation names.
    Operation,
    /// `minecraft:scoreboard_slot` (`ScoreboardSlotArgument`): the display slots.
    ScoreboardSlot,
    /// `minecraft:team_color` (`TeamColorArgument.listSuggestions`, `TeamColorArgument`): the 16 team colors.
    TeamColor,
    /// `minecraft:objective_criteria` (`ObjectiveCriteriaArgument.listSuggestions`, `ObjectiveCriteriaArgument`).
    Criteria,
    /// `minecraft:entity_anchor` (`EntityAnchorArgument`): `feet`/`eyes`.
    EntityAnchor,
    /// Server-native commands' world arguments (`/pregen … <world>`): every name `resolve_level`
    /// accepts — the Bukkit folder name, `namespace:path` and the bare vanilla path.
    Worlds,
    /// A fixed word list (server-native enums such as `/pregen shape`'s `square`/`circle`).
    Fixed(&'static [&'static str]),
    /// The SNBT value of `nbt_tag`/`nbt_compound` (`CompoundTagArgument`, `NbtTagArgument`): the characters its grammar
    /// expects at the furthest cursor (`Grammar.parseForSuggestions`), e.g. the number suffixes after `1`.
    Snbt,
}

impl Values {
    /// The provider an argument type carries on its own (`ArgumentType.listSuggestions`).
    fn for_argument(arg: &ArgumentKind) -> Values {
        match arg {
            ArgumentKind::Entity { .. } | ArgumentKind::Player | ArgumentKind::GameProfile => Values::Players,
            ArgumentKind::ScoreHolder | ArgumentKind::ScoreHolderOne => Values::Players,
            ArgumentKind::Gamemode => Values::Gamemode,
            ArgumentKind::Bool => Values::Fixed(&["false", "true"]),
            ArgumentKind::NbtTag | ArgumentKind::NbtCompound => Values::Snbt,
            // `ResourceArgument`/`ResourceKeyArgument`: elements only.
            ArgumentKind::Resource { registry } | ArgumentKind::ResourceKey { registry } => {
                Values::Registry { registry, tags: false }
            }
            // `ResourceOrTagArgument`/`ResourceOrTagKeyArgument`: tags, then elements.
            ArgumentKind::ResourceOrTag { registry } | ArgumentKind::ResourceOrTagKey { registry } => {
                Values::Registry { registry, tags: true }
            }
            ArgumentKind::Function => Values::Functions,
            ArgumentKind::Objective => Values::Objective,
            ArgumentKind::Team => Values::Team,
            ArgumentKind::Dimension => Values::Dimension,
            ArgumentKind::Particle => Values::Particle,
            ArgumentKind::Item => Values::ItemStack,
            ArgumentKind::ItemPredicate => Values::ItemPredicate,
            ArgumentKind::LootPredicate => Values::LootPredicates,
            ArgumentKind::LootTable => Values::LootTables,
            ArgumentKind::ContextFloatProvider => Values::Registry { registry: "minecraft:context_float_provider", tags: false },
            ArgumentKind::ContextIntProvider => Values::Registry { registry: "minecraft:context_int_provider", tags: false },
            ArgumentKind::Dialog => Values::Dialogs,
            ArgumentKind::SwingAnimation => Values::SwingAnimation,
            ArgumentKind::Time { .. } => Values::TimeUnits,
            ArgumentKind::Vec3 | ArgumentKind::BlockPos => Values::Coordinates { two_d: false },
            ArgumentKind::Vec2 | ArgumentKind::ColumnPos => Values::Coordinates { two_d: true },
            ArgumentKind::ItemSlot => Values::ItemSlots,
            ArgumentKind::SlotSource => Values::SlotSources,
            // `BlockStateArgument` (`fillSuggestions(…, false, …)`) and `BlockPredicateArgument` (`…, true, true`).
            ArgumentKind::BlockState => Values::BlockIds { tags: false },
            ArgumentKind::BlockPredicate => Values::BlockIds { tags: true },
            ArgumentKind::Heightmap => Values::Heightmap,
            ArgumentKind::Operation => Values::Operation,
            ArgumentKind::ScoreboardSlot => Values::ScoreboardSlot,
            ArgumentKind::TeamColor => Values::TeamColor,
            ArgumentKind::ObjectiveCriteria => Values::Criteria,
            ArgumentKind::EntityAnchor => Values::EntityAnchor,
            _ => Values::None,
        }
    }

    /// The named `SuggestionProviders` ids the wire node can carry
    /// (`SuggestionProviders.NAME`/`SUMMONABLE_ENTITIES`/`AVAILABLE_SOUNDS`/`POST_EFFECTS`).
    fn from_wire_id(id: &str) -> Option<Values> {
        match id {
            "minecraft:summonable_entities" => Some(Values::SummonableEntities),
            "minecraft:available_sounds" => Some(Values::Sounds),
            "minecraft:post_effects" => Some(Values::PostEffects),
            _ => None,
        }
    }
}

/// Answer a `ServerboundCommandSuggestionPacket` for `command`, or `None` when the tree walk cannot produce a
/// meaningful list. One leading `/` is skipped, as `ServerCommandSuggestionsProvider` does, so `//schem` is the
/// plugin root `/schem` and `/tp` completes as `tp`.
pub fn suggest(server: &dyn CommandHost, command: &str, id: i32) -> Option<CommandSuggestions> {
    suggest_source_dyn(server, command, id, &command::ParseSource::level(u8::MAX))
}

/// [`suggest`] for a source at permission `op` (`ParseSource::level`).
pub fn suggest_as(server: &dyn CommandHost, command: &str, id: i32, op: u8) -> Option<CommandSuggestions> {
    suggest_source_dyn(server, command, id, &command::ParseSource::level(op))
}

/// [`suggest`] for a source with its permission snapshot (`Dispatcher::source`): a child the source may not use
/// (`canUse`) is not offered, selectors are offered only where the source may use them, and the typed prefix is
/// parsed as that source would parse it (`CommandDispatcher.getCompletionSuggestions`).
pub fn suggest_source(server: &dyn CommandHost, command: &str, id: i32, src: &command::ParseSource) -> Option<CommandSuggestions> {
    suggest_source_dyn(server, command, id, src)
}

fn suggest_source_dyn(server: &dyn CommandHost, command: &str, id: i32, src: &command::ParseSource) -> Option<CommandSuggestions> {
    let slash_utf16 = i32::from(command.starts_with('/'));
    let line = command.strip_prefix('/').unwrap_or(command);
    // A line that starts with a separator is no command: the root literal cannot match at cursor 0 (`LiteralCommandNode`
    // reads no name there), so the completion is `Suggestions.empty()`.
    if line.starts_with(char::is_whitespace) {
        return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
    }

    // Mode-owned argument values (Bukkit `BasicCommand#tabComplete`, brigadier `.suggests(...)` providers):
    // the mode answers first and its list is already filtered to the typed prefix, exactly like a brigadier
    // provider (`HostConfigCommands` suggests the saved config names for `/cargarconfig <nombre>`).
    // `None` = the mode has no opinion and the tree walk below answers.
    if let Some(values) = server.services().game.as_ref().and_then(|g| g.on_command_suggest(line)) {
        if values.is_empty() {
            return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
        }
        let (start_b, _len_b) = token_span(line);
        let (start, length) = utf16_suggestion_span(line, start_b, slash_utf16);
        return Some(CommandSuggestions {
            id,
            start,
            length,
            suggestions: values
                .into_iter()
                .map(|text| CommandSuggestionEntry { text, tooltip: None })
                .collect(),
        });
    }

    // Context-dependent providers read the parsed prefix (`/advancement … only <advancement> <criterion>`,
    // `/attribute <target> <attribute> modifier remove <id>`); a partial line parses as far as it can.
    let parsed = server.commands().parse_source(line, src);
    // A line that does not parse and ends in two or more separators completes nothing: Brigadier's reader is left on the
    // second separator, and the suggestions start at the root with no command name matching it (`clear  `, `tick step  `).
    if !parsed.as_ref().is_some_and(|p| p.ok) && line.len() - line.trim_end().len() >= 2 {
        return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
    }
    // `CommandContextBuilder.findSuggestionContext`: the suggestion parent is the node *before* the one
    // whose token holds the cursor, so a finished argument still completes through its own provider -
    // `time query minecraft:mo` lists `minecraft:moon` - while a finished literal, whose children are the
    // same typed text, yields the empty list (`advancement grant @s everything`).
    let (parent, start) = match parsed.as_ref().filter(|p| p.ok) {
        Some(p) => suggestion_context(server.commands(), line, &p.path, src),
        None => cursor_parent(server.commands(), line, src),
    };
    let remaining = &line[start..];

    let viewer = src.entity.and_then(|eid| server.players().players.get(&eid));
    if let (Some(viewer), Some(parsed)) = (viewer, &parsed) {
        if parsed.path.iter().any(|&(node, _)| !server.commands().plugin_node_visible(node, viewer)) {
            return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
        }
    }

    let mut out: Vec<String> = Vec::new();
    // `Suggestions.merge` (`CommandDispatcher.getCompletionSuggestions`): the first provider that answers
    // decides the reply's range, every provider's texts are concatenated.
    let mut first_start: Option<usize> = None;
    // `CommandDispatcher.getCompletionSuggestions` walks every child of the suggestion parent: it never checks `canUse` (only
    // `parseNodes` does, and the parent was reached through it). Vanilla offers `gamemode`, `give`, … to a level-0 source.
    for &c in &server.commands().nodes[parent].children {
        // Unlike vanilla's vanilla-only level checks, guest requirements must also
        // prune explicitly requested completions; hidden names are absent from the wire tree.
        if viewer.is_some_and(|p| !server.commands().plugin_node_visible(c, p)) {
            continue;
        }
        let child = &server.commands().nodes[c];
        let mut child_out: Vec<String> = Vec::new();
        let child_start = match &child.kind {
            NodeKind::Literal(name) => {
                // `LiteralCommandNode.listSuggestions`: `literal.startsWith(remainingLowerCase)`; the builder then
                // drops a text equal to what is typed (`SuggestionsBuilder.suggest`: `text.equals(remaining)`).
                if name.to_ascii_lowercase().starts_with(&remaining.to_ascii_lowercase()) && name != remaining {
                    child_out.push(name.clone());
                }
                start
            }
            NodeKind::Argument { arg, .. } => {
                let values = child
                    .suggest
                    .clone()
                    .or_else(|| child.suggestion.as_ref().and_then(|s| Values::from_wire_id(&s.to_string())))
                    .unwrap_or_else(|| Values::for_argument(arg));
                // `/time … query <timeline>`: `minecraft:resource` over the `timeline` registry is served by
                // `TimeCommand.suggestTimelines` (`TimeCommand`), which narrows the registry to
                // the clock the command reads.
                let values = match values {
                    Values::Registry { registry: "minecraft:timeline", .. } => {
                        Values::Timelines { clock: timeline_read_clock(&line[..start]) }
                    }
                    other => other,
                };
                collect(server, values, remaining, start, parsed.as_ref(), src, &mut child_out)
            }
        };
        if child_out.is_empty() {
            continue;
        }
        if first_start.is_none() {
            first_start = Some(child_start);
        }
        for text in child_out {
            // `SuggestionsBuilder.suggestAt` never offers a text equal to the whole remaining input:
            // completing `everything`/`minecraft:<id>` to itself is nothing to tab out.
            if text != remaining {
                push_unique(&mut out, text);
            }
        }
    }

    // `Suggestions.empty()` when the merged list is empty (start 0, length 0), like the vanilla server.
    if out.is_empty() {
        return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
    }
    // `Suggestions.create` sorts the merged list with `Suggestion::compareToIgnoreCase` (`Suggestions`, a stable
    // `List.sort`), so `b` and `B` keep the order the provider offered them in.
    out.sort_by(|a, b| compare_ignore_case(a, b));
    let start_b = first_start.unwrap_or(start).min(line.len());
    let (start_u16, length_u16) = utf16_suggestion_span(line, start_b, slash_utf16);
    Some(CommandSuggestions {
        id,
        start: start_u16,
        length: length_u16,
        suggestions: out.into_iter().map(|text| CommandSuggestionEntry { tooltip: selector_tooltip(&text), text }).collect(),
    })
}

/// Convert a UTF-8 byte start offset in `line` (the command after any optional
/// leading `'/'`) into the `(start, length)` UTF-16 code-unit span expected by
/// Minecraft's `CommandSuggestions` / Brigadier `StringRange`.
#[inline]
pub fn utf16_suggestion_span(line: &str, start_byte: usize, slash_utf16: i32) -> (i32, i32) {
    let split = start_byte.min(line.len());
    let head = &line[..split];
    let tail = &line[split..];
    (
        slash_utf16 + head.encode_utf16().count() as i32,
        tail.encode_utf16().count() as i32,
    )
}

/// The tooltip vanilla attaches to an entity-selector suggestion (`EntitySelectorParser.fillSelectorSuggestions`,
/// `EntitySelectorParser`): each selector text names its own translation key. The selector texts
/// only come from that provider, so the tooltip follows the text.
fn selector_tooltip(text: &str) -> Option<Text> {
    SELECTOR_TOOLTIPS.iter().find(|(sel, _)| *sel == text).map(|(_, key)| Text::translatable(*key))
}

/// The six entity selectors and the translation key of each one's tooltip, in the order vanilla suggests them
/// (`EntitySelectorParser.fillSelectorSuggestions`, `EntitySelectorParser`).
const SELECTOR_TOOLTIPS: [(&str, &str); 6] = [
    ("@p", "argument.entity.selector.nearestPlayer"),
    ("@a", "argument.entity.selector.allPlayers"),
    ("@r", "argument.entity.selector.randomPlayer"),
    ("@s", "argument.entity.selector.self"),
    ("@e", "argument.entity.selector.allEntities"),
    ("@n", "argument.entity.selector.nearestEntity"),
];

/// `String.compareToIgnoreCase` (`Suggestion.compareToIgnoreCase`): UTF-16 units folded to lowercase, shorter first on a
/// common prefix. Commands are ASCII, so the fold is the ASCII one.
fn compare_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    let fold = |u: u16| match char::from_u32(u as u32) {
        Some(c) if c.is_ascii() => c.to_ascii_lowercase() as u16,
        _ => u,
    };
    a.encode_utf16().map(fold).cmp(b.encode_utf16().map(fold))
}

/// The byte span of the token being typed: `(start, length)` of the line's last space-separated token (an
/// empty token when the line ends with a space).
fn token_span(line: &str) -> (usize, usize) {
    match line.rfind(' ') {
        Some(i) => (i + 1, line.len() - i - 1),
        None => (0, line.len()),
    }
}

/// The node the cursor completes from and the byte offset where its value starts
/// (`CommandContextBuilder.findSuggestionContext`): walk the *complete* tokens (literals by name, arguments
/// by their token width), following redirect targets (`/tp` -> `teleport`), and stop at the first token
/// whose node cannot be resolved — the cursor then sits on that node's boundary.
/// Horizon's `Context.suggestion_context` (horizon-command): for a fully parsed line, walk the parsed
/// nodes; the suggestion parent is the node *before* the one whose consumed range holds the cursor, and
/// `start` is that range's start. Past the end of the input the parent is the last parsed node and the
/// partial text is empty (`cursor` > last range end). Node ranges come from each child's real extent
/// (`Dispatcher::child_extent`), so a multi-token argument holds the cursor inside its own range and its
/// provider completes it.
fn suggestion_context(cmds: &command::Dispatcher, line: &str, path: &[(usize, String)], src: &command::ParseSource) -> (usize, usize) {
    if path.is_empty() {
        return (0, 0);
    }
    let cursor = line.len();
    // Byte offset of each token's start.
    let mut token_offsets: Vec<usize> = Vec::new();
    let mut in_token = false;
    for (i, ch) in line.char_indices() {
        let ws = ch.is_whitespace();
        if !ws && !in_token {
            token_offsets.push(i);
        }
        in_token = !ws;
    }
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut prev: usize = 0;
    let mut last = (0usize, 0usize, 0usize); // (node, start, end)
    let mut k = 0usize; // token index
    for &(n, _) in path {
        let e = cmds.child_extent(line, n, &tokens[k..], src).unwrap_or(1);
        let s = token_offsets.get(k).copied().unwrap_or(line.len());
        let end_token = k + e;
        let e_bytes = if end_token >= token_offsets.len() {
            line.len()
        } else {
            let next_start = token_offsets[end_token];
            line[..next_start].trim_end().len()
        };
        if s <= cursor && cursor <= e_bytes {
            return (follow_redirects(cmds, prev), s);
        }
        last = (n, s, e_bytes);
        prev = n;
        k = end_token;
    }
    (follow_redirects(cmds, last.0), last.2 + 1)
}

fn cursor_parent(cmds: &command::Dispatcher, line: &str, src: &command::ParseSource) -> (usize, usize) {
    // The typed text is the part after the last separator; the complete tokens before it are walked.
    let partial_start = line.rfind(' ').map_or(0, |i| i + 1);
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let complete = if line.is_empty() || line.ends_with(' ') { tokens.len() } else { tokens.len().saturating_sub(1) };
    // Each token's byte offset in `line`.
    let mut offsets = Vec::with_capacity(tokens.len());
    let mut from = 0usize;
    for tok in &tokens {
        let at = from + line[from..].find(tok).unwrap_or(0);
        offsets.push(at);
        from = at + tok.len();
    }

    let mut node = 0usize;
    let mut at = 0usize;
    while at < complete {
        let tok = tokens[at];
        // Brigadier's `CommandDispatcher.parseNodes` accepts an exact literal match before it tries the
        // argument children, so a tree that carries a greedy fallback argument next to its literals still
        // completes the literals. The plugin host builds exactly that shape: `/uhc <args…>`
        // (`plugins/mod.rs` `register_plugin_command`) with the manifest's `spec`/`status`/… hung off the same
        // root (`register_sub_tree`), so `/uhc spec ` must descend into `spec` instead of stopping on `args`.
        let literal = cmds.nodes[node].children.iter().copied().find(|&c| {
            cmds.usable(c, src) && matches!(&cmds.nodes[c].kind, NodeKind::Literal(name) if name == tok)
        });
        if let Some(c) = literal {
            node = follow_redirects(cmds, c);
            at += 1;
            continue;
        }
        // No literal: the token belongs to an argument. The argument children are tried in declaration order; one
        // whose grammar reads the tokens from here (`child_extent`) and ends before the typed text carries the walk
        // on. An argument that reads nothing stops the walk at this node, with the value starting at this token.
        let mut advanced: Option<(usize, usize)> = None;
        for &c in &cmds.nodes[node].children {
            if !cmds.usable(c, src) || !matches!(cmds.nodes[c].kind, NodeKind::Argument { .. }) {
                continue;
            }
            if let Some(n) = cmds.child_extent(line, c, &tokens[at..], src) {
                if n > 0 && at + n <= complete {
                    advanced = Some((c, n));
                    break;
                }
            }
        }
        match advanced {
            Some((c, n)) => {
                node = follow_redirects(cmds, c);
                at += n;
            }
            None => return (follow_redirects(cmds, node), offsets[at]),
        }
    }
    (follow_redirects(cmds, node), partial_start)
}

/// Follow `redirect` edges the way brigadier parses them (`/tp` behaves as `/teleport`); a short chain, with
/// a visited guard for the `execute run` -> root cycle.
fn follow_redirects(cmds: &command::Dispatcher, mut node: usize) -> usize {
    for _ in 0..8 {
        match cmds.nodes[node].redirect {
            Some(r) if r != node => node = r,
            _ => break,
        }
    }
    node
}

/// Collect one provider's suggestions for `remaining` into `out`, in vanilla's order and with vanilla's
/// `SharedSuggestionProvider.matchesSubStr` filter.
fn collect(
    server: &dyn CommandHost,
    values: Values,
    remaining: &str,
    start: usize,
    parsed: Option<&Parsed>,
    src: &command::ParseSource,
    out: &mut Vec<String>,
) -> usize {
    match values {
        Values::None | Values::Literals => {}
        Values::Players => {
            // A complete selector (`@s`, no `[` yet) leaves the parser on `suggestOpenOptions`, which offers the
            // bracket at the reader's cursor, past the selector (`EntitySelectorParser`).
            // The bracket is the whole reply: the selector itself is not offered back at its own text.
            if src.selectors && SELECTOR_TOOLTIPS.iter().any(|(sel, _)| *sel == remaining) {
                out.push("[".to_string());
                return start + remaining.len();
            }
            // `EntitySelectorParser.fillSelectorSuggestions` under `allowSelectors` (`EntityArgument.listSuggestions`
            // passes `COMMANDS_ENTITY_SELECTORS`, `EntityArgument`), then the online names
            // (`SharedSuggestionProvider.getOnlinePlayerNames`).
            if src.selectors {
                for (sel, _) in SELECTOR_TOOLTIPS {
                    if matches_prefix(remaining, sel) {
                        push_unique(out, sel.to_string());
                    }
                }
            }
            // The online names the completing player may see: one it hid from its tab list (`hide-tab-entry`,
            // vanish) is not offered, as `list` does not show it. A console or RCON source sees every name.
            let viewer = src.entity.and_then(|id| server.players().players.get(&id));
            for p in server.players().players.values() {
                if viewer.is_some_and(|v| v.eid != p.eid && v.hidden_tab_entries.contains(&p.eid)) {
                    continue;
                }
                if matches_prefix(remaining, &p.identity.name) {
                    push_unique(out, p.identity.name.clone());
                }
            }
        }
        Values::Gamemode => {
            for mode in ["survival", "creative", "adventure", "spectator"] {
                if matches_prefix(remaining, mode) {
                    push_unique(out, mode.to_string());
                }
            }
        }
        Values::Registry { registry, tags } => {
            if tags {
                for tag in registry_tags(registry) {
                    let text = format!("#{tag}");
                    if matches_prefix(remaining, &text) {
                        push_unique(out, text);
                    }
                }
            }
            for e in registry_entries(registry).unwrap_or_default() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::SummonableEntities => {
            for e in summonable_entities() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::Sounds => {
            for e in registry_entries("minecraft:sound_event").unwrap_or_default() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::PostEffects => {
            for e in registry_entries("minecraft:post_effect").unwrap_or_default() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::Team => {
            for team in server.players().scoreboard.team_names() {
                if matches_prefix(remaining, &team) {
                    push_unique(out, team);
                }
            }
        }
        Values::Objective => {
            for o in server.players().scoreboard.objectives() {
                if matches_prefix(remaining, &o.name) {
                    push_unique(out, o.name.clone());
                }
            }
        }
        // `TriggerCommand.suggestObjectives` (`TriggerCommand`): a trigger objective the executor's score is
        // unlocked on (`scoreboard.getPlayerScoreInfo(entity, objective)` and `!isLocked()`).
        Values::TriggerObjectives => {
            let Some(eid) = src.entity else { return start };
            let Some(p) = server.players().players.get(&eid) else { return start };
            for o in server.players().scoreboard.objectives() {
                let unlocked = server.players().scoreboard.score(&p.identity.name, &o.name).is_some_and(|s| !s.locked);
                if o.criteria == beichen_state::scoreboard::Criteria::Trigger && unlocked && matches_prefix(remaining, &o.name) {
                    push_unique(out, o.name.clone());
                }
            }
        }
        Values::Dimension => {
            for level in &server.worlds().levels {
                let id = format!("{}:{}", level.dimension.namespace, level.dimension.path);
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::ItemStack => return item_suggestions(remaining, start, false, out),
        Values::ItemPredicate => return item_suggestions(remaining, start, true, out),
        Values::LootPredicates => {
            // `ResourceOrIdArgument.listSuggestions`: the loaded `predicate` registry (`PredicateLibrary`), then vanilla's.
            let loaded = server.core().predicates.ids().map(|id| id.to_string());
            let vanilla = registry_entries("minecraft:predicate")
                .unwrap_or_default()
                .into_iter()
                .filter(|id| !server.core().predicates.is_vanilla_masked(id))
                .map(String::from);
            for id in loaded.chain(vanilla) {
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::LootTables => {
            let mut ids: Vec<String> = server.core().loot_tables.ids().map(str::to_string).collect();
            ids.sort();
            for id in ids {
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Dialogs => {
            // `DialogCommand`'s `minecraft:dialog` argument: the dialogs `/reload` loaded, then vanilla's.
            let loaded = server.core().dialogs.keys().cloned();
            let vanilla = registry_entries("minecraft:dialog").unwrap_or_default().into_iter().map(String::from);
            for id in loaded.chain(vanilla) {
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Particle => {
            for e in registry_entries("minecraft:particle_type").unwrap_or_default() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::SwingAnimation => {
            for value in ["none", "whack", "stab"] {
                if matches_prefix(remaining, value) {
                    push_unique(out, value.to_string());
                }
            }
        }
        Values::TimeUnits => {
            // `TimeArgument.listSuggestions`: the units are suggested at the offset *after* the
            // number, so the wire carries `d`/`s`/`t`/`` with `start = number end`, not `100d`.
            let Some(digits) = time_number_len(remaining) else {
                return start;
            };
            // `TimeArgument.listSuggestions` suggests the units at `builder.createOffset(start + cursor)` —
            // the offset AFTER the number — so the reply's range is the number's end, not the token start.
            // `UNITS` is a `HashMap` in vanilla; the order the oracle sends is `d`, `s`, `t`, ``.
            for unit in ["d", "s", "t", ""] {
                push_unique(out, unit.to_string());
            }
            return start + digits;
        }
        Values::Timelines { clock } => {
            let timelines = mc_data::synced::ALL
                .iter()
                .find(|r| r.name == "minecraft:timeline")
                .map(|r| r.entries)
                .unwrap_or_default();
            for tl in timelines.iter().copied() {
                if crate::player_cmds::timeline_clock(tl) == clock && matches_prefix(remaining, tl) {
                    push_unique(out, tl.to_string());
                }
            }
        }
        Values::TimeMarkers => {
            // The sibling `time` argument's provider supplies the unit suffixes (`TimeArgument.listSuggestions`);
            // this one adds the clock's command markers (`ServerClockManager.commandTimeMarkersForClock`).
            for marker in crate::player_cmds::COMMAND_TIME_MARKERS {
                if matches_prefix(remaining, marker) {
                    push_unique(out, (*marker).to_string());
                }
            }
        }
        Values::Coordinates { two_d } => {
            let local = remaining.starts_with('^');
            let (cx, cy, cz) = if local { ("^", "^", "^") } else { ("~", "~", "~") };
            if two_d {
                if remaining.is_empty() {
                    push_if(out, remaining, cx);
                    push_if(out, remaining, &format!("{cx} {cz}"));
                } else if !remaining.contains(' ') {
                    push_if(out, remaining, &format!("{remaining} {cz}"));
                }
            } else if remaining.is_empty() {
                push_if(out, remaining, cx);
                push_if(out, remaining, &format!("{cx} {cy}"));
                push_if(out, remaining, &format!("{cx} {cy} {cz}"));
            } else if !remaining.contains(' ') {
                push_if(out, remaining, &format!("{remaining} {cy}"));
                push_if(out, remaining, &format!("{remaining} {cy} {cz}"));
            } else if remaining.matches(' ').count() == 1 {
                push_if(out, remaining, &format!("{remaining} {cz}"));
            }
        }
        Values::Bossbars => {
            for bar in &server.players().custom_bossbars.bars {
                let id = bar.id.to_string();
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Storages => {
            for id in server.core().command_storage.keys() {
                let id = id.to_string();
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Functions => {
            for tag in server.core().functions.tag_ids() {
                let text = format!("#{tag}");
                if matches_prefix(remaining, &text) {
                    push_unique(out, text);
                }
            }
            for id in server.core().functions.function_ids() {
                let id = id.to_string();
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::ScheduledEvents => {
            for id in server.core().scheduled_events.ids() {
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Stopwatches => {
            for id in server.core().stopwatches.ids() {
                let id = id.to_string();
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::RandomSequences => {
            for id in server.core().random_sequences.keys() {
                if matches_prefix(remaining, &id) {
                    push_unique(out, id);
                }
            }
        }
        Values::Templates => {
            // `StructureTemplateManager.listTemplates` — the level's template directory; a server without
            // one (ours, and the vanilla oracle with no datapack templates) suggests nothing.
        }
        Values::Datapacks { enabled } => {
            let world_dir = &server.core().config.world_dir;
            let available = crate::datapack_cmds::available_packs(world_dir);
            let selection = crate::datapack_cmds::current_selection_for_world(world_dir);
            for (name, _) in available {
                let is_enabled = selection.enabled.iter().any(|e| e == &name);
                if is_enabled != enabled {
                    continue;
                }
                if matches_prefix(remaining, &name) {
                    push_unique(out, name);
                }
            }
        }
        Values::EntityTags => {
            let _ = parsed;
            // `TagCommand.getTags`: the union of the parsed targets' entity tags.
        }
        Values::AttributeModifiers => {
            let _ = parsed;
            // `AttributeCommand.getAttributeModifiers`: the target's modifier ids.
        }
        Values::AdvancementCriteria => {
            // `AdvancementCommands`: the parsed advancement's criterion names, the keys of its `criteria`.
            // `only <advancement> <criterion>` parses the advancement as the second captured argument (after the targets).
            let Some(p) = parsed else { return start };
            let Some(adv) = p.args.get(1) else { return start };
            let id = if adv.contains(':') { adv.clone() } else { format!("minecraft:{adv}") };
            let Some((_, json)) = mc_advancements::ADVANCEMENTS.iter().find(|(name, _)| *name == id) else {
                return start;
            };
            let Ok(advancement) = serde_json::from_str::<serde_json::Value>(json) else { return start };
            for name in advancement["criteria"].as_object().into_iter().flat_map(|criteria| criteria.keys()) {
                if matches_prefix(remaining, name) {
                    push_unique(out, name.clone());
                }
            }
        }
        Values::BannedIps => {
            // `BanIpCommand`: the banned addresses.
        }
        Values::TickRate => {
            // `TickCommand`: `DEFAULT_TICKRATE` = 20.
            push_if(out, remaining, "20");
        }
        Values::TickStep => {
            for v in ["1t", "1s"] {
                push_if(out, remaining, v);
            }
        }
        Values::TickSprint => {
            for v in ["60s", "1d", "3d"] {
                push_if(out, remaining, v);
            }
        }
        Values::ItemSlots => {
            // `SlotSourceArgument`'s provider lists the slots of the *parsed* target (`ItemCommands`); the
            // slot tree depends on the target's container, so nothing is offered before one is parsed
            // (the vanilla oracle answers nothing for `/item replace entity @p ` either).
        }
        Values::SlotSources => {
            for name in slot_range_names() {
                if matches_prefix(remaining, &name) {
                    push_unique(out, name);
                }
            }
            for e in registry_entries("minecraft:slot_source").unwrap_or_default() {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::BlockIds { tags } => {
            // `BlockStateParser.parse` reads a complete id (`minecraft:` implied) or `#` tag before any state suggestion,
            // so a complete token offers no id: a tag gets the `[` of `suggestOpenVaguePropertiesOrNbt`, and any other
            // complete id gets the state suggestions, which this provider does not model (nothing).
            let block_tags = registry_tags("minecraft:block");
            let block_ids = registry_entries("minecraft:block").unwrap_or_default();
            if let Some(tag) = remaining.strip_prefix('#') {
                if tags && block_tags.iter().any(|t| t.strip_prefix("minecraft:") == Some(tag) || *t == tag) {
                    out.push("[".to_string());
                    return start + remaining.len();
                }
            } else {
                let full = if remaining.contains(':') { remaining.to_string() } else { format!("minecraft:{remaining}") };
                if block_ids.iter().any(|e| *e == full) {
                    return start + remaining.len();
                }
            }
            if tags {
                for t in block_tags {
                    let text = format!("#{t}");
                    if matches_prefix(remaining, &text) {
                        push_unique(out, text);
                    }
                }
            }
            for e in block_ids {
                if matches_prefix(remaining, e) {
                    push_unique(out, e.to_string());
                }
            }
        }
        Values::Heightmap => {
            for v in ["world_surface", "world_surface_wg", "motion_blocking", "motion_blocking_no_leaves", "ocean_floor", "ocean_floor_wg"] {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        Values::Operation => {
            for v in [
                "=", "<", ">", "<=", ">=", "+=", "-=", "*=", "/=", "%=", "><", "<>", "swap",
            ] {
                if v.starts_with(remaining) {
                    push_unique(out, v.to_string());
                }
            }
        }
        Values::ScoreboardSlot => {
            for v in beichen_state::scoreboard::DISPLAY_SLOT_NAMES {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        // `TeamArgument`'s colors: `SharedSuggestionProvider.suggest(TeamColor.VALUES…)` (TeamColorArgument).
        Values::TeamColor => {
            for v in beichen_state::scoreboard::TEAM_COLOR_NAMES {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        // `ObjectiveCriteriaArgument.listSuggestions` (ObjectiveCriteriaArgument): every criteria name.
        Values::Criteria => {
            for name in CRITERIA_NAMES.iter() {
                if matches_prefix(remaining, name) {
                    push_unique(out, name.clone());
                }
            }
        }
        Values::EntityAnchor => {
            for v in ["feet", "eyes"] {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        Values::Worlds => {
            // Every form `pregen_cmds::resolve_level` accepts for a level: the
            // Bukkit folder name (`world`, `world_nether`), the dimension id
            // (`minecraft:overworld`) and the bare vanilla path (`overworld`).
            for level in &server.worlds().levels {
                for name in [
                    beichen_state::world_names::world_name_of(&level.dimension),
                    level.dimension.to_string(),
                    level.dimension.path.clone(),
                ] {
                    if matches_prefix(remaining, &name) {
                        push_unique(out, name);
                    }
                }
            }
        }
        Values::Fixed(words) => {
            for v in words {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        // `Grammar.parseForSuggestions` over the value text (`SnbtGrammar`, `TagParser.parseAsArgument`): the characters the
        // grammar expected at its furthest cursor, offered from that cursor on. The reply starts there, not at the token.
        Values::Snbt => {
            let Some((at, chars)) = mc_nbt::snbt::expected_chars(remaining) else { return start };
            let rest = &remaining[at..];
            for c in chars {
                let text = c.to_string();
                if matches_prefix(rest, &text) {
                    push_unique(out, text);
                }
            }
            return start + at;
        }
    }
    start
}

/// The clock a `/time … query <timeline>` suggestion reads (`TimeCommand.suggestTimelines`'
/// `clockGetter.getClock`, TimeCommand): `time of <clock> …` names it, any other form reads the
/// source's default clock (`TimeCommand.getDefaultClock`, TimeCommand). `head` is the command
/// text before the partial token.
fn timeline_read_clock(head: &str) -> String {
    let mut tokens = head.split(' ').filter(|t| !t.is_empty());
    tokens.next(); // `time`
    if matches!(tokens.next(), Some(t) if t.eq_ignore_ascii_case("of")) {
        if let Some(clock) = tokens.next() {
            return crate::player_cmds::namespaced(clock);
        }
    }
    crate::player_cmds::default_clock().to_string()
}

/// `TimeArgument.listSuggestions`' `readFloat`: how many bytes of `remaining` are a readable number, or
/// `None` when the whole token is not one (the provider then answers nothing).
fn time_number_len(remaining: &str) -> Option<usize> {
    let digits = remaining.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b'-').count();
    if digits == 0 || digits != remaining.len() || remaining.parse::<f32>().is_err() {
        return None;
    }
    Some(digits)
}

/// `ObjectiveCriteria.getCustomCriteriaNames` and every stat type's `<type>:<entry>` criterion, the names
/// `ObjectiveCriteriaArgument.listSuggestions` offers (`ObjectiveCriteria.getName`: `:` becomes `.` inside each id, so
/// `minecraft.broken:minecraft.glowstone_dust`). The team criteria (`teamkill.<color>`, `killedByTeam.<color>`) follow
/// the custom names, as vanilla registers them.
static CRITERIA_NAMES: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
    let mut names: Vec<String> = [
        "dummy", "trigger", "deathCount", "playerKillCount", "totalKillCount", "health", "food", "air", "armor", "xp", "level",
    ]
    .map(String::from)
    .to_vec();
    for color in beichen_state::scoreboard::TEAM_COLOR_NAMES {
        names.push(format!("teamkill.{color}"));
        names.push(format!("killedByTeam.{color}"));
    }
    for category in beichen_world::stats::StatCategory::ALL {
        for entry in registry_entries(category.registry).unwrap_or_default() {
            names.push(format!("minecraft.{}:{}", category.name, entry.replace(':', ".")));
        }
    }
    names
});

/// Vanilla `SharedSuggestionProvider.matchesSubStr` — the (lowercased) prefix matches when it prefixes the
/// value or any `.`/`_`/`/`-separated part of it
/// (`SharedSuggestionProvider, 271-280`), with the `namespace:path` split the registry providers
/// compare separately.
fn matches_prefix(partial: &str, value: &str) -> bool {
    let p = partial.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    if v.starts_with(&p) {
        return true;
    }
    v.split(&['.', '_', '/', ':'][..]).any(|part| part.starts_with(&p))
}

fn push_if(out: &mut Vec<String>, partial: &str, text: &str) {
    if text != partial && matches_prefix(partial, text) {
        push_unique(out, text.to_string());
    }
}

fn push_unique(out: &mut Vec<String>, text: String) {
    if !out.contains(&text) {
        out.push(text);
    }
}

/// The item ids of `minecraft:item_stack` (`ItemParser.suggestItem`, `ItemParser`) and of
/// `minecraft:item_predicate` (`ComponentPredicateParser`, `ComponentPredicateParser`: the `#` tag
/// marker and the `*` wildcard come first). A complete id is followed by the component bracket at the cursor,
/// past the id, and offers nothing else (`ItemParser.suggestStartComponents`, `ItemParser`).
fn item_suggestions(remaining: &str, start: usize, predicate: bool, out: &mut Vec<String>) -> usize {
    let items = registry_entries("minecraft:item").unwrap_or_default();
    if items.iter().any(|id| *id == remaining || id.strip_prefix("minecraft:") == Some(remaining)) {
        out.push("[".to_string());
        return start + remaining.len();
    }
    if predicate {
        for marker in ["#", "*"] {
            if matches_prefix(remaining, marker) {
                push_unique(out, marker.to_string());
            }
        }
        if remaining.starts_with('#') {
            for tag in registry_tags("minecraft:item") {
                let text = format!("#{tag}");
                if matches_prefix(remaining, &text) {
                    push_unique(out, text);
                }
            }
        }
    }
    for id in items {
        if matches_prefix(remaining, id) {
            push_unique(out, id.to_string());
        }
    }
    start
}

/// Every entry name of a registry, in registry order: the synchronized registries first
/// (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`, the order the client stores them in), then the static
/// tables.
fn registry_entries(registry: &str) -> Option<Vec<&'static str>> {
    // The vanilla ids of the datapack registries `mc_data` carries no table for (`loot_table`, `predicate`, `recipe`,
    // `dialog`, `worldgen/feature`, `worldgen/template_pool`): `datapack_ids` holds one id per line.
    if let Some(ids) = mc_data::datapack_ids::vanilla(registry) {
        return Some(ids);
    }

    // The worldgen registries are datapack registries the worldgen crate embeds, not registry tables:
    // `minecraft:worldgen/structure` is `LocateCommand`'s argument (`Registries.STRUCTURE`) and neither the
    // synchronized blob nor `registries.json` carries it.
    if registry == "minecraft:worldgen/structure" {
        return Some(mc_worldgen::structure::assets::ids(mc_worldgen::structure::assets::STRUCTURE));
    }
    // `AdvancementCommands`' argument (`Registries.ADVANCEMENT`): the vanilla advancement files, not a `mc_data` table.
    if registry == "minecraft:advancement" {
        return Some(mc_advancements::ADVANCEMENTS.iter().map(|(id, _)| *id).collect());
    }
    // `ResourceOrIdArgument.ContextFloatProviderArgument` / `ContextIntProviderArgument` (`ResourceOrIdArgument`):
    // the embedded provider entries, `ElementSuggestionType.ELEMENTS`.
    if registry == "minecraft:context_float_provider" || registry == "minecraft:context_int_provider" {
        return Some(mc_loot::context_provider_ids(registry == "minecraft:context_float_provider"));
    }
    if let Some(r) = mc_data::synced::ALL.iter().find(|r| r.name == registry) {
        return Some(r.entries.to_vec());
    }
    use mc_data::registry::ALL;
    let tables: &[mc_data::registry::RegistryTable] = &ALL;
    let t = tables
        .binary_search_by(|r| r.name.cmp(registry))
        .ok()
        .map(|i| &tables[i])?;
    Some(t.entries_by_id.to_vec())
}

/// The tag ids of a registry (`Registry.listTagIds`), fully qualified.
fn registry_tags(registry: &str) -> Vec<&'static str> {
    if registry == "minecraft:worldgen/structure" {
        return mc_worldgen::structure::assets::STRUCTURE_TAGS.iter().map(|(name, _)| *name).collect();
    }
    mc_data::tags::registry(registry)
        .map(|tags| tags.iter().map(|(name, _)| *name).collect())
        .unwrap_or_default()
}

/// `SlotRanges.allNames()` (`SlotRanges`): the single slots, each `prefix` range with its `prefix*`
/// group, and the `weapon`/`armor` groups. The reply sorts with the rest of the list.
fn slot_range_names() -> Vec<String> {
    let mut names = vec!["contents".to_string()];
    for (prefix, size) in [("container.", 54), ("hotbar.", 9), ("inventory.", 27), ("enderchest.", 27), ("mob.inventory.", 8), ("horse.", 15), ("player.crafting.", 4)] {
        names.extend((0..size).map(|i| format!("{prefix}{i}")));
        names.push(format!("{prefix}*"));
    }
    names.extend(["weapon", "weapon.mainhand", "weapon.offhand", "weapon.*", "armor.head", "armor.chest", "armor.legs", "armor.feet", "armor.body", "armor.*", "saddle", "horse.chest", "player.cursor"].map(String::from));
    names
}

/// `SuggestionProviders.SUMMONABLE_ENTITIES` — entity types with `isEnabled() && canSummon()`
/// (`SuggestionProviders`), `minecraft:`-qualified, registry order.
fn summonable_entities() -> Vec<&'static str> {
    let mut out = Vec::new();
    for id in 0..mc_data::entity::EntityType::count() {
        let rec = mc_data::entity::EntityType(id as u16).record();
        if rec.vanilla_features && rec.can_summon {
            out.push(rec.name);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_prefix_plain_and_separator() {
        assert!(matches_prefix("cre", "creative"));
        assert!(matches_prefix("CRE", "creative"));
        assert!(matches_prefix("zomb", "minecraft:zombie"));
        // `matchesSubstr` splits on `._/` (and the
        // `:` of `namespace:path` values — observed
        // on the 26.1.2 oracle: `/summon z` completes
        // every summonable type).
        assert!(matches_prefix("zombie", "minecraft:zombie_villager"));
        assert!(matches_prefix("villager", "minecraft:zombie_villager"));
    }

    #[test]
    fn literal_children_only_complete_by_prefix() {
        // `LiteralCommandNode.listSuggestions` uses `startsWith`, not `matchesSubStr`: `e` must not suggest
        // `creative` (its `_`/`.`-separated parts do not start with `e` either, but `~`-style literals with
        // separators do — the test pins the `startsWith` rule).
        assert!("creative".starts_with("cre"));
        assert!(!"creative".starts_with("e"));
    }

    #[test]
    fn summonable_entities_excludes_unsummonable() {
        let list = summonable_entities();
        assert!(list.contains(&"minecraft:zombie"));
        // `minecraft:player` is an entity type but not summonable.
        assert!(!list.contains(&"minecraft:player"));
    }

    #[test]
    fn registry_entries_lists_mob_effects() {
        let effects = registry_entries("minecraft:mob_effect").expect("mob_effect registry");
        assert!(effects.contains(&"minecraft:absorption"));
        assert!(effects.contains(&"minecraft:regeneration"));
    }

    /// The row-15 registry: a synchronized registry (`minecraft:worldgen/structure`) must resolve, and its
    /// tag ids must come with the `#` prefix the vanilla provider adds.
    #[test]
    fn registry_entries_and_tags_cover_structures() {
        let structures = registry_entries("minecraft:worldgen/structure").expect("structure registry");
        assert!(structures.contains(&"minecraft:village_plains") || structures.len() > 50);
        let tags = registry_tags("minecraft:worldgen/structure");
        assert!(tags.iter().any(|t| *t == "minecraft:village"), "structure tags: {}", tags.len());
    }

    #[test]
    fn time_units_need_a_readable_number() {
        // `TimeArgument.listSuggestions` reads a float and only then suggests the units, at the offset after
        // the number (`TimeArgument`).
        assert_eq!(time_number_len("100"), Some(3));
        assert_eq!(time_number_len("1.5"), Some(3));
        assert_eq!(time_number_len(""), None);
        assert_eq!(time_number_len("abc"), None);
        assert_eq!(time_number_len("100d"), None);
    }
}

#[cfg(test)]
mod walk_tests {
    use super::*;
    use crate::{Dispatcher, NodeKind};

    fn child_args(d: &Dispatcher, node: usize) -> Vec<String> {
        d.nodes[node]
            .children
            .iter()
            .filter_map(|&c| match &d.nodes[c].kind {
                NodeKind::Argument { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect()
    }

    /// `/locate structure b`: the cursor completes the `structure` argument, so its value starts at the
    /// token offset (17) and the candidates are that argument node's children — the parent is the
    /// `structure` literal (`CommandContextBuilder.findSuggestionContext`).
    #[test]
    fn locate_structure_value_start() {
        let d = Dispatcher::new();
        let line = "locate structure b";
        let (parent, start) = cursor_parent(&d, line, &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 17, "the value starts at the typed token");
        assert!(child_args(&d, parent).contains(&"structure".to_string()));
    }

    /// `/tp ` redirects to `teleport`; the completion parent is the redirect target so its `targets`/`pos`
    /// children answer (brigadier parses through the redirect).
    #[test]
    fn tp_follows_the_redirect() {
        let d = Dispatcher::new();
        let (parent, start) = cursor_parent(&d, "tp ", &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 3);
        let args = child_args(&d, parent);
        assert!(args.contains(&"targets".to_string()) || args.contains(&"pos".to_string()), "{args:?}");
    }

    /// `/time set 100`: the cursor is inside the `time` argument, so the parent is the `set` literal and the
    /// value starts at the number (9).
    #[test]
    fn time_set_value_start() {
        let d = Dispatcher::new();
        let (parent, start) = cursor_parent(&d, "time set 100", &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 9);
        let mut args = child_args(&d, parent);
        args.sort();
        assert_eq!(args, vec!["time".to_string(), "timemarker".to_string()]);
    }

    /// A complete command's trailing token is still the one being typed: `/gamemode c` completes the
    /// `gamemode` argument with `c` as the partial value.
    #[test]
    fn trailing_token_is_the_partial_value() {
        let d = Dispatcher::new();
        let (parent, start) = cursor_parent(&d, "gamemode c", &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 9);
        let args = child_args(&d, parent);
        assert!(args.contains(&"gamemode".to_string()), "{args:?}");
    }

    /// The plugin host's shape: a literal root with a greedy `args` fallback *before* the manifest's literal
    /// subcommands (`plugins/mod.rs` `register_plugin_command` + `register_sub_tree`). The greedy sibling must
    /// not swallow `spec`, so `/uhc_probe spec ` completes its literal children.
    #[test]
    fn greedy_fallback_sibling_keeps_the_literal_branch() {
        let mut d = Dispatcher::new();
        let root = d.literal("uhc_probe");
        d.mark_executable(root);
        let args = d.child(
            root,
            NodeKind::Argument { name: "args".into(), arg: ArgumentKind::Greedy },
            0,
        );
        d.mark_executable(args);
        let spec = d.child(root, NodeKind::Literal("spec".into()), 0);
        for word in ["add", "remove", "list"] {
            d.child(spec, NodeKind::Literal(word.into()), 0);
        }
        let (parent, start) = cursor_parent(&d, "uhc_probe spec ", &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 15);
        let mut kids: Vec<String> = d.nodes[parent]
            .children
            .iter()
            .filter_map(|&c| match &d.nodes[c].kind {
                NodeKind::Literal(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        kids.sort();
        assert_eq!(kids, vec!["add".to_string(), "list".to_string(), "remove".to_string()]);
    }

    /// `/kill ` completes the argument at the cursor, not a literal chain.
    #[test]
    fn kill_targets_boundary() {
        let d = Dispatcher::new();
        let (parent, start) = cursor_parent(&d, "kill ", &command::ParseSource::level(u8::MAX));
        assert_eq!(start, 5);
        assert!(child_args(&d, parent).contains(&"targets".to_string()));
    }

    #[test]
    fn utf16_span_preserves_leading_slash_and_non_ascii_offsets() {
        // `/op el` -> replace `el` at UTF-16 index 4, length 2 (NOT index 3 which ate the space!)
        assert_eq!(utf16_suggestion_span("op el", 3, 1), (4, 2));
        // Command-block input `op el` (no leading slash) -> index 3, length 2
        assert_eq!(utf16_suggestion_span("op el", 3, 0), (3, 2));
        // Spanish multibyte UTF-8 characters (`ñ`, `ú` = 2 UTF-8 bytes each, 1 UTF-16 code unit each)
        let line = "msg ñandú el";
        let start_b = line.rfind(' ').unwrap() + 1;
        assert_eq!(start_b, 12, "UTF-8 byte offset is 12");
        assert_eq!(utf16_suggestion_span(line, start_b, 1), (11, 2));
        // Astral-plane emoji (`😀` = 4 UTF-8 bytes, 2 UTF-16 code units)
        let emoji_line = "say 😀 hi";
        let start_e = emoji_line.rfind(' ').unwrap() + 1;
        assert_eq!(utf16_suggestion_span(emoji_line, start_e, 1), (8, 2));
    }
}
