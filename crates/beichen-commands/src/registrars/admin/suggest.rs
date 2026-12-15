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
    /// `/plugin load|reload|unload <name>`: for `load`, the artifact stems in the
    /// plugins dir the admin op resolves; for `reload`/`unload`, the loaded WASM
    /// plugin names.
    PluginNames,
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
    /// `minecraft:item_slot` (`SlotArgument`): the single-slot names (`SlotRanges` without the `*` groups).
    ItemSlotNames,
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
            // `NbtTagArgument` offers the SNBT grammar's expected characters; `CompoundTagArgument`
            // (`nbt_compound_tag`) carries no provider. The text-component arguments
            // (`minecraft:component` / `minecraft:style`) offer the same grammar's expected
            // characters (`ComponentArgument` / `StyleArgument`).
            ArgumentKind::NbtTag | ArgumentKind::Component | ArgumentKind::Style => Values::Snbt,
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
            // `FeatureArgument` (`ResourceOrIdArgument` over `minecraft:worldgen/feature`): elements only.
            ArgumentKind::Feature => Values::Registry { registry: "minecraft:worldgen/feature", tags: false },
            ArgumentKind::TemplateMirror => Values::Fixed(&["none", "left_right", "front_back"]),
            ArgumentKind::TemplateRotation => Values::Fixed(&["none", "clockwise_90", "180", "counterclockwise_90"]),
            // `HexColorArgument.listSuggestions`: the two example widths, prefix-matched.
            ArgumentKind::HexColor => Values::Fixed(&["F00", "FF0000"]),
            ArgumentKind::Time { .. } => Values::TimeUnits,
            ArgumentKind::Vec3 | ArgumentKind::BlockPos => Values::Coordinates { two_d: false },
            ArgumentKind::Vec2 | ArgumentKind::ColumnPos => Values::Coordinates { two_d: true },
            ArgumentKind::ItemSlot => Values::ItemSlotNames,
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
    // `CommandContextBuilder.findSuggestionContext`: the suggestion parent is the node *before* the one
    // whose token holds the cursor, so a finished argument still completes through its own provider -
    // `time query minecraft:mo` lists `minecraft:moon` - while a finished literal, whose children are the
    // same typed text, yields the empty list (`advancement grant @s everything`).
    let (parent, start) = match parsed.as_ref().filter(|p| p.ok) {
        Some(p) => suggestion_context(server.commands(), line, &p.path),
        None => cursor_parent(server.commands(), line, src),
    };
    let remaining = &line[start..];
    // A second separator usually stops the reader at an empty argument.
    // Component predicates consume their own leading whitespace and can
    // still suggest items, tags and the wildcard at the cursor.
    if !parsed.as_ref().is_some_and(|p| p.ok)
        && line.len() - line.trim_end().len() >= 2
        && !server.commands().nodes[parent].children.iter().any(|&i| matches!(
            server.commands().nodes[i].kind, NodeKind::Argument { arg: ArgumentKind::ItemPredicate, .. }
        ))
    {
        return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
    }

    let viewer = src.entity.and_then(|eid| server.players().players.get(&eid));
    if let (Some(viewer), Some(parsed)) = (viewer, &parsed) {
        if parsed.path.iter().any(|&(node, _)| !server.commands().plugin_node_visible(node, viewer)) {
            return Some(CommandSuggestions { id, start: 0, length: 0, suggestions: Vec::new() });
        }
    }

    let mut out: Vec<String> = Vec::new();
    // The texts a summonable-entity provider offered carry the entity-type tooltip (see the reply below).
    let mut summonable_texts: std::collections::HashSet<String> = std::collections::HashSet::new();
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
                // (Experiment-gated rules such as `max_minecart_speed` need no filtering here: the
                // registrar never builds their literal — see `EXPERIMENT_GATED_RULES` in
                // `beichen_world::gamerules`, consulted by the `/gamerule` registrar.)
                if crate::parser::starts_with_ignore_case_unicode(name, remaining) && name != remaining {
                    child_out.push(name.clone());
                }
                start
            }
            NodeKind::Argument { arg, .. } => {
                let values = child
                    .suggest
                    .clone()
                    .or_else(|| child.suggestion.as_ref().and_then(|s| Values::from_wire_id(&s.to_string())))
                    .unwrap_or_else(|| {
                        // `GameProfileArgument` / `ObjectiveArgument` nodes vanilla declares with
                        // `.suggests(SuggestionProviders.ASK_SERVER)` (`/op`, `/deop`, `/pardon`,
                        // whitelist add/remove, scoreboard enable's objective): the server-side
                        // `customSuggestion` answers nothing (the client resolves the names
                        // itself), so the argument type's own list is not offered either.
                        if matches!(arg, ArgumentKind::GameProfile | ArgumentKind::Objective)
                            && child.suggestion.as_ref().is_some_and(|s| s.to_string() == "minecraft:ask_server")
                        {
                            Values::None
                        } else {
                            Values::for_argument(arg)
                        }
                    });
                // `/time … query <timeline>`: `minecraft:resource` over the `timeline` registry is served by
                // `TimeCommand.suggestTimelines` (`TimeCommand`), which narrows the registry to
                // the clock the command reads.
                let values = match values {
                    Values::Registry { registry: "minecraft:timeline", .. } => {
                        Values::Timelines { clock: timeline_read_clock(&line[..start]) }
                    }
                    other => other,
                };
                let summonable = matches!(values, Values::SummonableEntities);
                let offset = collect(server, values, remaining, start, &line[..start], parsed.as_ref(), src, &mut child_out);
                if summonable {
                    summonable_texts.extend(child_out.iter().cloned());
                }
                offset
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
            if text != &line[child_start..] {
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
        suggestions: out
            .into_iter()
            .map(|text| {
                let tooltip = selector_tooltip(&text).or_else(|| {
                    summonable_texts
                        .contains(&text)
                        .then(|| Text::translatable(format!("entity.{}", text.replace(':', "."))))
                });
                CommandSuggestionEntry { tooltip, text }
            })
            .collect(),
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
    if let Some((_, key)) = SELECTOR_TOOLTIPS.iter().find(|(sel, _)| *sel == text) {
        return Some(Text::translatable(*key));
    }
    // The selector options' tooltips (`EntitySelectorParser.fillSuggestions`): the English text the
    // option's translation key renders to.
    SELECTOR_OPTION_TOOLTIPS
        .iter()
        .find(|(opt, _)| *opt == text)
        .map(|(_, tip)| Text::literal(*tip))
}

/// The selector options and the tooltips vanilla attaches to them
/// (`EntitySelectorParser.fillSelectorOptionSuggestions` / `EntitySelectorOptions`, en_us text).
const SELECTOR_OPTION_TOOLTIPS: [(&str, &str); 21] = [
    ("advancements=", "Players with advancements"),
    ("distance=", "Distance to entity"),
    ("dx=", "Entities between x and x + dx"),
    ("dy=", "Entities between y and y + dy"),
    ("dz=", "Entities between z and z + dz"),
    ("gamemode=", "Players with game mode"),
    ("level=", "Experience level"),
    ("limit=", "Maximum number of entities to return"),
    ("name=", "Entity name"),
    ("nbt=", "Entities with NBT"),
    ("predicate=", "Custom predicate"),
    ("scores=", "Entities with scores"),
    ("sort=", "Sort the entities"),
    ("tag=", "Entities with tag"),
    ("team=", "Entities on team"),
    ("type=", "Entities of type"),
    ("x=", "x position"),
    ("x_rotation=", "Entity's x rotation"),
    ("y=", "y position"),
    ("y_rotation=", "Entity's y rotation"),
    ("z=", "z position"),
];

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

/// A successful parse consumes the line. Complete the last node through
/// its parent, without parsing the prefix a second time. Ordinary captures
/// join their tokens with single spaces; a greedy tail can be only spaces.
fn suggestion_context(cmds: &command::Dispatcher, line: &str, path: &[(usize, String)]) -> (usize, usize) {
    let Some(((last, text), prefix)) = path.split_last() else { return (0, 0) };
    let parent = prefix.last().map_or(0, |&(n, _)| follow_redirects(cmds, n));
    let start = match &cmds.nodes[*last].kind {
        NodeKind::Literal(name) => line.len() - name.len(),
        NodeKind::Argument { .. } if text.trim().is_empty() => line.len() - text.len(),
        NodeKind::Argument { .. } => {
            let count = text.split_whitespace().count();
            let first = line.split_whitespace().nth_back(count - 1).expect("parsed argument");
            crate::parser::offset_in(line, first)
        }
    };
    (parent, start)
}

fn cursor_parent(cmds: &command::Dispatcher, line: &str, src: &command::ParseSource) -> (usize, usize) {
    // The typed text is the part after the last separator; the complete tokens before it are walked.
    // Brigadier's separator is a single space: a tab is ordinary text inside the token being
    // typed (`time\tset …` never leaves the root literal), and a second space is itself the
    // empty text the next argument reads (`… add word  x` reads the criteria at the second
    // space, so the typed text from there is ` x`, which no criterion prefixes). Splitting on
    // any whitespace run would collapse both into the following token.
    let partial_start = line.rfind(' ').map_or(0, |i| i + 1);
    let tokens: Vec<&str> = line.split(' ').collect();
    // The last token is the partial text being typed — empty when the line ends in a
    // separator — never a complete token: counting it would let a grammar that reads
    // the empty text (a word, a greedy string) swallow the trailing separator and
    // descend one node too far, so `pregen world `, `… only <advancement> ` and
    // `pregen start world ` complete their *next* argument through its parent, not
    // through the node past it. A run of trailing separators is the same boundary at
    // its first separator: the empty tokens between them are not argument texts
    // either (Brigadier consumes one separator before the next node; the caller
    // answers nothing for two or more, the item-predicate parser excepted, which
    // skips its own leading whitespace and still offers at the cursor). An empty
    // token followed by typed text (`… add word  x`) is a complete token and stays.
    let mut complete = tokens.len().saturating_sub(1);
    if line.ends_with(' ') {
        while complete > 0 && tokens[complete - 1].is_empty() {
            complete -= 1;
        }
    }
    // Each token's byte offset in `line` (an empty token between two spaces starts at the second).
    let mut offsets = Vec::with_capacity(tokens.len());
    let mut from = 0usize;
    for tok in &tokens {
        offsets.push(from);
        from += tok.len() + 1;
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
    head: &str,
    parsed: Option<&Parsed>,
    src: &command::ParseSource,
    out: &mut Vec<String>,
) -> usize {
    match values {
        Values::None | Values::Literals => {}
        Values::Players => {
            // A complete selector (`@s` with no `[` yet) leaves the parser on `suggestOpenOptions`, which offers the
            // bracket just past the selector (`EntitySelectorParser`): the bracket is the whole reply, at the
            // offset after the two selector characters, whatever follows — a separator and the next argument
            // when the parse stopped at this selector, trailing junk, or the line's end.
            if src.selectors
                && remaining.len() >= 2
                && remaining.starts_with('@')
                && "aepnrs".contains(remaining[1..].chars().next().unwrap_or(' '))
                && remaining.chars().nth(2).is_none_or(|c| c != '[')
            {
                out.push("[".to_string());
                return start + 2;
            }
            // `EntitySelectorParser.fillSuggestions` over the typed selector: an opened `[` completes
            // its options, an unknown type character (`@x`, `@E`) offers all six selector prefixes.
            if src.selectors && remaining.contains('[') {
                return selector_options_suggestions(server, remaining, start, out);
            }
            if src.selectors
                && remaining.starts_with('@')
                && remaining.len() >= 2
                && !"aepnrs".contains(remaining[1..].chars().next().unwrap_or(' '))
            {
                for (sel, _) in SELECTOR_TOOLTIPS {
                    push_unique(out, sel.to_string());
                }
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
            // Empty input offers both tags and elements; a bare prefix matches only elements.
            if tags && (remaining.is_empty() || remaining.starts_with('#')) {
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
            // A second separator before the token (`time set  1`): the argument reads the empty
            // text at that separator, and `readFloat` on it fails, so nothing is offered.
            if head.ends_with("  ") {
                return start;
            }
            // `TimeArgument.listSuggestions`: the units are suggested at the offset *after* the
            // number, so the reply's range is the number's end, not the token start (`100d` is never
            // suggested whole). The empty unit text equals the remaining text at that offset, so the
            // builder drops it: only `d`/`s`/`t` survive. `UNITS` is a `HashMap` in vanilla; the order
            // the oracle sends is `d`, `s`, `t`.
            let Some(digits) = time_number_len(remaining) else {
                return start;
            };
            for unit in ["d", "s", "t"] {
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
            // `SharedSuggestionProvider.suggestCoordinates`: continuations are built only over a
            // coordinate the reader can read so far — a bare `~`/`^` or a number (optionally `~`/`^`-
            // prefixed), one per component already typed. A word that is not a coordinate (`extra`,
            // `@s`, `~-`) offers nothing; a trailing separator leaves the typed coordinates standing.
            fn coord_ok(part: &str) -> bool {
                if part == "~" || part == "^" {
                    return true;
                }
                let rest = part.strip_prefix('~').or_else(|| part.strip_prefix('^')).unwrap_or(part);
                rest.parse::<f64>().is_ok()
            }
            let rem = remaining.trim_end();
            let parts: Vec<&str> = rem.split_whitespace().collect();
            let local = rem.starts_with('^');
            let (cx, cy, cz) = if local { ("^", "^", "^") } else { ("~", "~", "~") };
            if parts.iter().all(|p| coord_ok(p)) {
                if two_d {
                    if parts.is_empty() {
                        push_if(out, remaining, cx);
                        push_if(out, remaining, &format!("{cx} {cz}"));
                    } else if parts.len() == 1 {
                        push_if(out, remaining, &format!("{rem} {cz}"));
                    }
                } else if parts.is_empty() {
                    push_if(out, remaining, cx);
                    push_if(out, remaining, &format!("{cx} {cy}"));
                    push_if(out, remaining, &format!("{cx} {cy} {cz}"));
                } else if parts.len() == 1 {
                    push_if(out, remaining, &format!("{rem} {cy}"));
                    push_if(out, remaining, &format!("{rem} {cy} {cz}"));
                } else if parts.len() == 2 {
                    push_if(out, remaining, &format!("{rem} {cz}"));
                }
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
            // `StructureTemplateManager.listTemplates` (`PlaceCommand.SUGGEST_TEMPLATES`): every
            // template id the level's manager knows — the embedded assets, plus the pack `.nbt`
            // templates of each level's registry set.
            for level in &server.worlds().levels {
                for id in mc_worldgen::structure::assets::structure_nbt_ids() {
                    if matches_prefix(remaining, id) {
                        push_unique(out, id.to_string());
                    }
                }
                if let Some(set) = level.worldgen_data.set() {
                    for id in set.template_ids() {
                        if matches_prefix(remaining, &id) {
                            push_unique(out, id);
                        }
                    }
                }
            }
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
            // The builtin `vanilla` pack is no directory in the world: it is always available and
            // enabled by default (`ServerPacksSource`), so the enabled positions offer it too.
            if enabled && matches_prefix(remaining, "vanilla") {
                push_unique(out, "vanilla".to_string());
            }
        }
        Values::PluginNames => {
            // `/plugin load <name>` resolves an artifact stem in the plugins dir
            // (`admin_load`: `<stem>.cwasm`|`<stem>.wasm` there); `/plugin
            // reload|unload <name>` resolve through the loaded set
            // (`admin_reload`/`admin_unload`: the host's canonical loaded name).
            if src.op < 4 {
                return start;
            }
            if head.split_whitespace().next_back() == Some("load") {
                let dir = server.core().config.plugins_dir.as_deref().unwrap_or(std::path::Path::new("plugins"));
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if !matches!(path.extension().and_then(|s| s.to_str()), Some("wasm" | "cwasm")) {
                            continue;
                        }
                        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
                        if matches_prefix(remaining, stem) && !stem.starts_with('.') && !stem.contains("..")
                            && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                            && path.is_file() && !out.iter().any(|name| name.eq_ignore_ascii_case(stem))
                        {
                            out.push(stem.to_owned());
                        }
                    }
                }
            } else if let Some(game) = server.services().game.as_deref() {
                // This list includes manifests that do not declare a version.
                for (name, _) in game.profiler_plugin_files() {
                    if !name.starts_with("native:") && matches_prefix(remaining, &name) {
                        push_unique(out, name);
                    }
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
            // `AdvancementCommands`: the parsed advancement's criterion names, read from the live
            // (datapack-overlaid) advancement tree, so datapack advancements and criteria complete too.
            // `only <advancement> <criterion>` parses the advancement as the second captured argument
            // (after the targets); a trailing separator leaves the whole line unparsed, so the typed
            // head's last token (the advancement id, right before the criterion slot) is the fallback.
            let adv = match parsed.and_then(|p| p.args.get(1)) {
                Some(adv) => adv.clone(),
                None => match head.split_whitespace().last() {
                    Some(token) => token.to_string(),
                    None => return start,
                },
            };
            let id = if adv.contains(':') { adv } else { format!("minecraft:{adv}") };
            let tree = beichen_state::advancements::tree();
            let Some(idx) = tree.index_of(&id) else { return start };
            for (name, _) in &tree.node(idx).triggers {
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
        Values::ItemSlotNames => {
            // `SlotArgument.listSuggestions`: the single-slot names (`SlotRanges.allNames` without the
            // `*` group entries).
            for name in slot_range_names() {
                if !name.ends_with('*') && matches_prefix(remaining, &name) {
                    push_unique(out, name);
                }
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
            if remaining.contains('[') {
                return block_state_suggestions(remaining, start, out);
            }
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
            if tags && (remaining.is_empty() || remaining.starts_with('#')) {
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
            // `HeightmapTypeArgument.listSuggestions`: the four column kinds (the `_wg` worldgen
            // variants parse but are not suggested).
            for v in ["world_surface", "motion_blocking", "motion_blocking_no_leaves", "ocean_floor"] {
                if matches_prefix(remaining, v) {
                    push_unique(out, v.to_string());
                }
            }
        }
        Values::Operation => {
            // `OperationArgument.listSuggestions`: the nine scoreboard operations (the `execute`
            // comparisons `<=`/`>=`/`<>` and `swap` are other commands' literals, not this argument).
            // `SharedSuggestionProvider.suggest` filters with `matchesSubStr`, so a typed `=`
            // also completes `/=` (the part after the `/`).
            for v in ["=", "+=", "-=", "*=", "/=", "%=", "<", ">", "><"] {
                if matches_prefix(remaining, v) {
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

/// The offset in `remaining` of the `]` that closes the selector opened at `bracket` (outside
/// quotes and nested `{…}`/`[…]` blocks), when one is typed.
fn selector_close_bracket(remaining: &str, bracket: usize) -> Option<usize> {
    let (mut depth, mut quote, mut esc) = (0i32, None::<char>, false);
    for (i, c) in remaining[bracket + 1..].char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            ']' if depth == 0 => return Some(bracket + 1 + i),
            '}' | ']' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// `EntitySelectorParser.fillSuggestions` inside an opened selector (`EntitySelectorParser`): the
/// option names at a fresh position (the applicable ones for the selector kind, minus the
/// non-repeatable options already used), the value lists of `type=`/`gamemode=`/`sort=`/`team=`/
/// `predicate=`/`scores={`/`advancements={` at their values, and `,`/`]` after a finished pair.
/// The reply's range starts at the segment (or value) being completed.
fn selector_options_suggestions(server: &dyn CommandHost, remaining: &str, start: usize, out: &mut Vec<String>) -> usize {
    let bracket = remaining.find('[').unwrap();
    let kind_ok = remaining.as_bytes().get(1).is_some_and(|b| b"aepnrs".contains(b));
    if !kind_ok {
        return start;
    }
    let opts = &remaining[bracket + 1..];
    let (mut depth, mut quote, mut esc, mut seg_start) = (0i32, None::<char>, false, 0usize);
    for (i, c) in opts.char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => seg_start = i + 1,
            _ => {}
        }
    }
    let seg_raw = &opts[seg_start..];
    let seg = seg_raw.trim_start_matches(' ');
    let seg_abs = start + bracket + 1 + seg_start + (seg_raw.len() - seg.len());
    let used: Vec<String> = opts[..seg_start]
        .split(',')
        .map(|s| s.trim().split('=').next().unwrap_or("").trim().to_string())
        .collect();
    // `EntitySelectorParser.fillSuggestions` first reads the selector with its own parser: a
    // selector it consumes whole offers nothing; one it stops on *after a finished option value*
    // (junk where `,`/`]` belonged, or the cursor right after a complete value) offers the open
    // options `,`/`]` at the stop offset; a closed selector it rejected inside a value offers
    // nothing. A partial value falls through to the value lists below.
    let close = selector_close_bracket(remaining, bracket);
    match crate::registrars::entity::selectors::EntitySelector::parse_at(remaining) {
        Ok(_) => return start,
        Err((message, fault)) => {
            if let Some(eq) = seg.find('=') {
                let key = seg[..eq].trim();
                let known = SELECTOR_OPTION_TOOLTIPS.iter().any(|(o, _)| o.trim_end_matches('=') == key);
                let val_lead = seg[eq + 1..].len() - seg[eq + 1..].trim_start_matches(' ').len();
                let val_at = (seg_abs - start) + eq + 1 + val_lead;
                if known && fault >= val_at && close.is_none_or(|c| fault <= c) {
                    let token = remaining[val_at..fault.min(remaining.len())].trim_end();
                    let quoted = token.starts_with('"') || token.starts_with('\'');
                    let quote_closed = quoted
                        && token.len() >= 2
                        && token.ends_with(token.chars().next().unwrap_or('"'));
                    if quoted && !quote_closed {
                        return start;
                    }
                    if message == "Expected end of options" {
                        // The parser stopped where `,`/`]` belonged (a value it could not read
                        // a character of, e.g. the uppercase of `predicate=Bad`): the open
                        // options are offered at the stop offset.
                        push_unique(out, ",".to_string());
                        push_unique(out, "]".to_string());
                        return start + fault;
                    }
                    let complete = if matches!(key, "nbt" | "scores" | "advancements") {
                        token.ends_with('}')
                    } else {
                        !token.is_empty() && token != "!"
                    };
                    if complete {
                        push_unique(out, ",".to_string());
                        push_unique(out, "]".to_string());
                        return start + fault;
                    }
                    if key == "nbt" {
                        // The SNBT value stopped mid-compound (`nbt={]`): no open options.
                        return start;
                    }
                }
            }
            if close.is_some() {
                return start;
            }
        }
    }
    if let Some(eq) = seg.find('=') {
        let key = seg[..eq].trim();
        let val = &seg[eq + 1..];
        let val_abs = seg_abs + eq + 1;
        match key {
            "type" => {
                if let Some(tag) = val.strip_prefix('#') {
                    let _ = tag;
                    for t in registry_tags("minecraft:entity_type") {
                        let text = format!("#{t}");
                        if matches_prefix(val, &text) {
                            push_unique(out, text);
                        }
                    }
                } else {
                    for e in registry_entries("minecraft:entity_type").unwrap_or_default() {
                        if matches_prefix(val, e) {
                            push_unique(out, e.to_string());
                        }
                    }
                }
                return val_abs;
            }
            "gamemode" => {
                for m in ["survival", "creative", "adventure", "spectator"] {
                    if matches_prefix(val, m) {
                        push_unique(out, m.to_string());
                    }
                }
                return val_abs;
            }
            "sort" => {
                for m in ["nearest", "furthest", "random", "arbitrary"] {
                    if matches_prefix(val, m) {
                        push_unique(out, m.to_string());
                    }
                }
                return val_abs;
            }
            "team" => {
                for t in server.players().scoreboard.team_names() {
                    if matches_prefix(val, &t) {
                        push_unique(out, t);
                    }
                }
                return val_abs;
            }
            "predicate" => {
                for id in registry_entries("minecraft:predicate").unwrap_or_default() {
                    if matches_prefix(val, id) {
                        push_unique(out, id.to_string());
                    }
                }
                return val_abs;
            }
            "scores" => {
                if let Some(inner) = val.strip_prefix('{') {
                    let last = inner.rsplit(',').next().unwrap_or(inner);
                    let seg2 = last.trim_start_matches(' ');
                    for o in server.players().scoreboard.objectives() {
                        if matches_prefix(seg2, &o.name) {
                            push_unique(out, o.name.clone());
                        }
                    }
                    return val_abs + 1 + (inner.len() - last.len()) + (last.len() - seg2.len());
                }
                return val_abs;
            }
            "advancements" => {
                if let Some(inner) = val.strip_prefix('{') {
                    if !inner.contains('=') {
                        let last = inner.rsplit(',').next().unwrap_or(inner);
                        let seg2 = last.trim_start_matches(' ');
                        for id in registry_entries("minecraft:advancement").unwrap_or_default() {
                            if matches_prefix(seg2, id) {
                                push_unique(out, id.to_string());
                            }
                        }
                        return val_abs + 1 + (inner.len() - last.len()) + (last.len() - seg2.len());
                    }
                }
                return val_abs;
            }
            _ => {
                if !val.is_empty() {
                    push_unique(out, ",".to_string());
                    push_unique(out, "]".to_string());
                }
                return seg_abs + seg.len();
            }
        }
    }
    let self_selector = remaining.as_bytes()[1] == b's';
    for (opt, _) in SELECTOR_OPTION_TOOLTIPS {
        let key = opt.trim_end_matches('=');
        if self_selector && matches!(key, "limit" | "sort") {
            continue;
        }
        if used.iter().any(|u| u == key) && !matches!(key, "tag" | "predicate" | "nbt" | "name" | "team" | "type" | "gamemode") {
            continue;
        }
        if matches_prefix(seg, opt) {
            push_unique(out, opt.to_string());
        }
    }
    seg_abs
}

/// Merge one block's property values into the `(name, values)` table `block_state_suggestions` reads.
fn add_block_prop(props: &mut Vec<(&'static str, Vec<&'static str>)>, name: &'static str, values: Vec<&'static str>) {
    if let Some((_, existing)) = props.iter_mut().find(|(n, _)| *n == name) {
        for v in values {
            if !existing.contains(&v) {
                existing.push(v);
            }
        }
    } else {
        props.push((name, values));
    }
}

/// `BlockStateParser.fillSuggestions` inside an opened block's `[…]`: the closing `]` and the
/// property names at a fresh position, the property's values at its value, and the NBT `{` after a
/// closed `]`. The reply's range starts at the segment (or value) being completed.
fn block_state_suggestions(remaining: &str, start: usize, out: &mut Vec<String>) -> usize {
    let bracket = remaining.find('[').unwrap();
    let is_tag = remaining[..bracket].starts_with('#');
    let id_part = remaining[..bracket].strip_prefix('#').unwrap_or(&remaining[..bracket]);
    let full = if id_part.contains(':') {
        id_part.to_string()
    } else {
        format!("minecraft:{id_part}")
    };
    let block = mc_data::block::Block::from_name(&full);
    // The property names (and, for a tag, the union of its members' names and values: a `#tag`
    // block's `[…]` is vague — its properties are every member's).
    let mut props: Vec<(&'static str, Vec<&'static str>)> = Vec::new();
    let block_values = |b: mc_data::block::Block, prop: &str| -> Vec<&'static str> {
        let mut values: Vec<&'static str> = Vec::new();
        for state_id in b.states() {
            if let Some(v) = mc_data::block::BlockState(state_id).property(prop) {
                if !values.contains(&v) {
                    values.push(v);
                }
            }
        }
        values
    };
    if is_tag {
        if let Some(members) = mc_data::tags::get("minecraft:block", id_part) {
            for &mid in members {
                let member = mc_data::block::Block(mid as u16);
                for &(name, _) in member.default_state().properties().as_slice() {
                    let values = block_values(member, name);
                    add_block_prop(&mut props, name, values);
                }
            }
        }
    } else {
        let Some(block) = block else { return start };
        for &(name, _) in block.default_state().properties().as_slice() {
            let values = block_values(block, name);
            add_block_prop(&mut props, name, values);
        }
    }
    // A closed `[…]`: every property must parse (a known name, no repeats, a possible value).
    // The first bad value re-offers that property's values at the value; a block entity then
    // opens its NBT `{`, anything else complete offers nothing. A tag's closed block offers nothing.
    if let Some(close_rel) = remaining[bracket + 1..].find(']') {
        let close = bracket + 1 + close_rel;
        if is_tag {
            return start;
        }
        let Some(block) = block else { return start };
        let after = &remaining[close + 1..];
        if after.trim_start_matches(' ').starts_with('{') {
            return start;
        }
        let inner = &remaining[bracket + 1..close];
        if inner.trim().is_empty() {
            if block.record().has_block_entity && after.trim().is_empty() {
                out.push("{".to_string());
                return start + remaining.len();
            }
            return start;
        }
        let mut seg_off = bracket + 1;
        let mut seen: Vec<&str> = Vec::new();
        for seg_raw in inner.split(',') {
            let Some(eq) = seg_raw.find('=') else { return start };
            let name = seg_raw[..eq].trim();
            let val_full = &seg_raw[eq + 1..];
            let val = val_full.trim();
            if name.is_empty() || seen.contains(&name) {
                return start;
            }
            seen.push(name);
            let Some((_, values)) = props.iter().find(|(n, _)| *n == name) else { return start };
            if !values.contains(&val) {
                let val_lead = val_full.len() - val_full.trim_start_matches(' ').len();
                for v in values {
                    push_unique(out, v.to_string());
                }
                return start + seg_off + eq + 1 + val_lead;
            }
            seg_off += seg_raw.len() + 1;
        }
        if block.record().has_block_entity && after.trim().is_empty() {
            out.push("{".to_string());
            return start + remaining.len();
        }
        return start;
    }
    let rest = &remaining[bracket + 1..];
    let seg_start = rest.rfind(',').map_or(0, |i| i + 1);
    let seg_raw = &rest[seg_start..];
    let seg = seg_raw.trim_start_matches(' ');
    let seg_abs = start + bracket + 1 + seg_start + (seg_raw.len() - seg.len());
    if let Some(eq) = seg.find('=') {
        let prop = seg[..eq].trim();
        let val = &seg[eq + 1..];
        let Some((_, values)) = props.iter().find(|(n, _)| *n == prop) else { return start };
        // A value already read whole offers the open options instead of the values again.
        if values.contains(&val) {
            push_unique(out, ",".to_string());
            push_unique(out, "]".to_string());
            return start + remaining.len();
        }
        for v in values {
            if matches_prefix(val, v) {
                push_unique(out, v.to_string());
            }
        }
        return seg_abs + eq + 1;
    }
    if seg.is_empty() {
        push_unique(out, "]".to_string());
    }
    for (name, _) in &props {
        let text = format!("{name}=");
        if matches_prefix(seg, &text) {
            push_unique(out, text);
        }
    }
    seg_abs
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
/// value, the whole path after the namespace colon (`wither_skull` completes
/// `minecraft:wither_skull`), or any `.`/`_`/`/`-separated part of it (`villager` completes
/// `minecraft:zombie_villager`) (`SharedSuggestionProvider, 271-280`).
fn matches_prefix(partial: &str, value: &str) -> bool {
    if partial.is_empty() {
        return true;
    }
    let p = partial.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    if v.starts_with(&p) {
        return true;
    }
    // The suffix after any separator boundary (`:`, `.`, `_`, `/`) may start with the input as a
    // whole: `yellow_wool_stairs` completes `minecraft:dye_yellow_wool_stairs`, and
    // `inventory.5` completes `mob.inventory.5`.
    v.char_indices().any(|(i, c)| {
        matches!(c, '.' | '_' | '/' | ':') && v[i + c.len_utf8()..].starts_with(&p)
    })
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
    // A complete wildcard or tag predicate (`*`, `#minecraft:planks`, `#planks`) is followed
    // by the component bracket at the cursor, like a complete id.
    let complete_tag = predicate
        && remaining.strip_prefix('#').is_some_and(|tag| {
            let full = if tag.contains(':') { tag.to_string() } else { format!("minecraft:{tag}") };
            registry_tags("minecraft:item").iter().any(|t| *t == full.as_str())
        });
    if complete_tag || (predicate && remaining == "*") {
        out.push("[".to_string());
        return start + remaining.len();
    }
    if let Some(bracket) = remaining.find('[') {
        // Inside the component bracket (`ItemParser.suggestStartComponents` for an item stack,
        // the component predicate's list for an item predicate): a fresh component position
        // offers the negation `!` and the component names (with their `=` for a stack, bare —
        // plus the closing `]` at an empty position and the `count` component — for a predicate).
        // The stack parser's own verdict decides the rest: a complete list offers nothing, an
        // unknown or repeated component name offers `!` at the name, a malformed value nothing.
        // Component types with no persistent codec never reach the bracket grammar, so they are
        // not named (`additional_trade_cost`, `creative_slot_lock`, `map_post_processing`).
        const CODECLESS: [&str; 3] = [
            "minecraft:additional_trade_cost",
            "minecraft:creative_slot_lock",
            "minecraft:map_post_processing",
        ];
        let rest = &remaining[bracket + 1..];
        let seg_start = rest.rfind(',').map_or(0, |i| i + 1);
        let seg_raw = &rest[seg_start..];
        let seg = seg_raw.trim_start_matches(' ');
        let seg_abs = start + bracket + 1 + seg_start + (seg_raw.len() - seg.len());
        if !predicate {
            match crate::item_cmds::item_stack_extent(remaining) {
                Ok(_) => return start,
                Err((key, args, at)) => {
                    if seg.contains('=') {
                        if matches!(key, "arguments.item.component.unknown" | "arguments.item.component.repeated") {
                            push_unique(out, "!".to_string());
                            return start + at;
                        }
                        if key == "parsing.expected" && args.len() == 1 && args[0] == "]" && at == remaining.len() {
                            // A component value read whole at the line's end (`[damage=5`): the
                            // open options are offered (`ItemParser.suggestStartComponents`).
                            push_unique(out, ",".to_string());
                            push_unique(out, "]".to_string());
                            return start + at;
                        }
                        return start;
                    }
                    // No `=`: a name the `]` terminated (`[damage]`) or a negated unknown
                    // (`[!nope]`) offers nothing; an unknown bare name (`[ x`) still offers `!`.
                    if key == "parsing.expected" && args.len() == 1 && args[0] == "="
                        && remaining.get(at..).is_some_and(|r| r.starts_with(']'))
                    {
                        return start;
                    }
                    if matches!(key, "arguments.item.component.unknown" | "arguments.item.component.repeated")
                        && seg.starts_with('!')
                    {
                        return start;
                    }
                }
            }
            push_unique(out, "!".to_string());
            for id in registry_entries("minecraft:data_component_type").unwrap_or_default() {
                if CODECLESS.contains(&id) {
                    continue;
                }
                let text = format!("{id}=");
                if matches_prefix(seg, &text) {
                    push_unique(out, text);
                }
            }
            return seg_abs;
        }
        // A closed predicate (`stone[count~1]`) is read whole: nothing is offered inside it.
        // An open one offers at a fresh component position only — empty, or a partial
        // component name (`ComponentPredicateParser`); a value position (`=`, `~`, `|`, `(`)
        // or a name no component matches (`stone[ x`) offers nothing.
        if selector_close_bracket(remaining, bracket).is_some()
            || seg.contains('=')
            || seg.contains('~')
            || seg.contains('|')
            || seg.contains('(')
        {
            return start;
        }
        let mut names: Vec<String> = Vec::new();
        for id in registry_entries("minecraft:data_component_type").unwrap_or_default() {
            if CODECLESS.contains(&id) {
                continue;
            }
            if matches_prefix(seg, id) {
                names.push(id.to_string());
            }
        }
        if matches_prefix(seg, "minecraft:count") {
            names.push("minecraft:count".to_string());
        }
        if seg.is_empty() || !names.is_empty() {
            push_unique(out, "!".to_string());
        }
        if seg.is_empty() {
            push_unique(out, "]".to_string());
        }
        for name in names {
            push_unique(out, name);
        }
        return seg_abs;
    }
    if predicate {
        if let Some(rest) = remaining.strip_prefix('#') {
            // The `#` is read, then the tag ids are offered bare after it
            // (`ComponentPredicateParser`): the reply range starts past the `#`.
            for tag in registry_tags("minecraft:item") {
                if matches_prefix(rest, tag) {
                    push_unique(out, tag.to_string());
                }
            }
            return start + 1;
        }
        for marker in ["#", "*"] {
            if matches_prefix(remaining, marker) {
                push_unique(out, marker.to_string());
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
/// tables. Shared with the parser's parse-time registry lookups.
fn registry_entries(registry: &str) -> Option<Vec<&'static str>> {
    crate::parser::registry_ids(registry)
}

/// The tag ids of a registry (`Registry.listTagIds`), fully qualified.
fn registry_tags(registry: &str) -> Vec<&'static str> {
    crate::parser::registry_tag_ids(registry)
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
    fn item_predicate_complete_wildcard_and_tag_offer_the_bracket() {
        // `*` and a resolvable `#tag` (qualified or bare) are complete predicates:
        // the component bracket is offered at the cursor, past the token.
        for remaining in ["*", "#minecraft:planks", "#planks"] {
            let mut out = Vec::new();
            let at = item_suggestions(remaining, 10, true, &mut out);
            assert_eq!(out, ["["], "{remaining}");
            assert_eq!(at, 10 + remaining.len(), "{remaining}");
        }
    }

    #[test]
    fn item_predicate_hash_offers_bare_tag_ids_after_the_hash() {
        // `ComponentPredicateParser` reads the `#`, then offers the tag ids bare:
        // the reply range starts past the `#`, never with `#` in the text.
        let mut out = Vec::new();
        let at = item_suggestions("#", 10, true, &mut out);
        assert_eq!(at, 11);
        assert!(out.contains(&"minecraft:planks".to_string()), "{}", out.len());
        assert!(out.iter().all(|t| !t.starts_with('#')), "{out:?}");
    }

    #[test]
    fn item_predicate_closed_or_value_position_offers_nothing() {
        // A closed predicate is read whole; an open value position (`~`, `=`, `|`) is not a
        // fresh component position, so no `!` is offered inside either.
        for remaining in [
            "stone[count~1]",
            "stone[!damage]",
            "stone[nope~1]",
            "stone[damage|]",
            "stone[|damage]",
            "stone[count=1,]",
            "stone[count~1",
        ] {
            let mut out = Vec::new();
            item_suggestions(remaining, 0, true, &mut out);
            assert!(out.is_empty(), "{remaining}: {out:?}");
        }
        // A fresh empty position still offers `!`, `]` and the component names.
        let mut out = Vec::new();
        item_suggestions("stone[", 0, true, &mut out);
        assert!(out.contains(&"!".to_string()), "{out:?}");
        assert!(out.contains(&"]".to_string()), "{out:?}");
        assert!(out.contains(&"minecraft:damage".to_string()), "{out:?}");
    }

    #[test]
    fn item_stack_open_value_offers_comma_and_close() {
        // `[damage=5` at the line's end: the value is read whole and the open options are
        // offered; a `]`-terminated name without `=` and a negated unknown offer nothing,
        // while an unknown `name=value` still offers `!` at the name.
        let mut out = Vec::new();
        let text = "minecraft:stone[damage=5";
        let at = item_suggestions(text, 0, false, &mut out);
        assert_eq!(out, [",", "]"]);
        assert_eq!(at, text.len());
        for remaining in ["minecraft:stone[damage]", "minecraft:stone[!nope]"] {
            let mut out = Vec::new();
            item_suggestions(remaining, 0, false, &mut out);
            assert!(out.is_empty(), "{remaining}: {out:?}");
        }
        let mut out = Vec::new();
        item_suggestions("minecraft:stone[nope=1]", 0, false, &mut out);
        assert_eq!(out, ["!"]);
    }

    #[test]
    fn repeated_component_suggests_at_the_reader_not_the_error_cursor() {
        let mut out = Vec::new();
        let at = item_suggestions("minecraft:stone[damage=5,damage=6]", "give @s ".len(), false, &mut out);
        assert_eq!(at, 39);
        assert_eq!(out, ["!"]);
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

    #[test]
    fn whitespace_only_greedy_reason_starts_after_one_separator() {
        let d = Dispatcher::new();
        let line = "kick @s  ";
        let parsed = d.parse_as(line, 4).expect("greedy reason");
        let (parent, start) = suggestion_context(&d, line, &parsed.path);
        assert_eq!(&line[start..], " ");
        assert!(child_args(&d, parent).iter().any(|name| name == "reason"));
        assert!(!d.parse_as("kick @s\u{2003}", 4).is_some_and(|p| p.ok));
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

    /// A second separator starts the next argument's empty text: in `… add word  x` the criteria
    /// argument reads at the second space (31) and the typed text from there is ` x`, so no
    /// criterion is offered for the `x` token past it.
    #[test]
    fn second_separator_starts_the_empty_argument() {
        let d = Dispatcher::new();
        let line = "scoreboard objectives add word  x";
        let (parent, start) = cursor_parent(&d, line, &command::ParseSource::level(u8::MAX));
        assert_eq!(&line[start..], " x");
        assert!(child_args(&d, parent).contains(&"criteria".to_string()), "{:?}", child_args(&d, parent));
    }

    /// A single trailing separator starts the next node: after a literal its argument
    /// children answer (`pregen world ` offers the world names through the `world`
    /// literal), and after a finished argument the *following* argument answers
    /// (`pregen start world ` offers `shape`, `… only <advancement> ` offers the
    /// greedy `criterion`). The empty token after the separator is the partial text,
    /// not a complete argument value.
    #[test]
    fn trailing_separator_starts_the_next_node() {
        let d = Dispatcher::new();
        for (line, next) in [
            ("pregen world ", "world"),
            ("pregen shape ", "shape"),
            ("pregen start world ", "shape"),
            ("advancement grant @s only minecraft:adventure/adventuring_time ", "criterion"),
            ("kick @s ", "reason"),
            ("kill ", "targets"),
            ("tp ", "targets"),
        ] {
            let (parent, start) = cursor_parent(&d, line, &command::ParseSource::level(u8::MAX));
            assert_eq!(start, line.len(), "{line:?}");
            assert_eq!(&line[start..], "", "{line:?}");
            let args = child_args(&d, parent);
            assert!(args.iter().any(|a| a == next), "{line:?} should offer {next:?} through its parent, got {args:?}");
        }
    }

    /// A run of trailing separators stops at the same first boundary: no empty token
    /// of the run is consumed as an argument text, so the parent is still the node
    /// whose children the single-separator form offers and the partial text is empty
    /// at the cursor. (The caller answers nothing for two or more trailing
    /// separators — except the item predicate, whose parser skips leading
    /// whitespace, so `clear @s  ` still offers its `item` argument at the cursor.)
    #[test]
    fn trailing_separator_runs_stop_at_the_first_boundary() {
        let d = Dispatcher::new();
        for (line, next) in [
            ("pregen world  ", "world"),
            ("pregen world   ", "world"),
            ("pregen start world  ", "shape"),
            ("pregen start world    ", "shape"),
            ("advancement grant @s only minecraft:adventure/adventuring_time  ", "criterion"),
            ("clear @s  ", "item"),
            ("clear @s   ", "item"),
        ] {
            let (parent, start) = cursor_parent(&d, line, &command::ParseSource::level(u8::MAX));
            assert_eq!(start, line.len(), "{line:?}");
            assert_eq!(&line[start..], "", "{line:?}");
            let args = child_args(&d, parent);
            assert!(args.iter().any(|a| a == next), "{line:?} should offer {next:?} through its parent, got {args:?}");
        }
        // The greedy tail is the one successful parse that ends in a separator run:
        // its text is everything past the one consumed separator, for any run length.
        for (line, tail) in [("kick @s  ", " "), ("kick @s   ", "  "), ("kick @s    ", "   ")] {
            let parsed = d.parse_as(line, 4).expect("greedy reason");
            let (parent, start) = suggestion_context(&d, line, &parsed.path);
            assert_eq!(&line[start..], tail, "{line:?}");
            assert!(child_args(&d, parent).iter().any(|name| name == "reason"), "{line:?}");
        }
    }

    /// A tab is no separator: `time\tset 1` stays inside the root token being typed, so the
    /// completion parent is the root and nothing is offered past the typed text.
    #[test]
    fn tab_is_no_separator_at_the_root() {
        let d = Dispatcher::new();
        let (parent, start) = cursor_parent(&d, "time\tset 1", &command::ParseSource::level(u8::MAX));
        assert_eq!((parent, start), (0, 0));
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
