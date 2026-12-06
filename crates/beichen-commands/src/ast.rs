//! Command tree AST, syntax errors, parse results, feedback tap, and source permissions.

use mc_protocol::packets::play_clientbound_ui::CommandArgument;
use mc_protocol::Encode;

use crate::{CommandCtx, VERBATIM_KEY, lang_msg};
use crate::{item_modifier_library, predicate_library};

/// The key dispatch returns for an unknown or unusable command
/// (`dispatcherUnknownCommand`, BrigadierExceptions). [`unknown_command`]
/// renders it with the input, as `run_command` does for every such reply.
pub const UNKNOWN_COMMAND: &str = "command.unknown.command";

/// `dispatcherUnknownCommand` raised with the reader at the start of the line (no root
/// literal matched, or the source may not use it): the cursor is 0, so the context is the
/// whole input (on the oracle: `Unknown or incomplete command. See below for
/// errorfoo bar<--[HERE]`).
pub fn unknown_command(line: &str) -> String {
    syntax_error(line, 0, lang_msg(UNKNOWN_COMMAND, &[]))
}

/// Brigadier's `CommandSyntaxException.CONTEXT_AMOUNT`: how many characters before the
/// cursor the context shows.
pub const CONTEXT_AMOUNT: usize = 10;

/// A command-syntax error (`Commands.finishParsing`, `Commands`): the raw message, then the
/// context: `...` when the cursor is past [`CONTEXT_AMOUNT`], the `CONTEXT_AMOUNT` characters before the
/// cursor, the rest of the input from the cursor on, then `command.context.here`. Vanilla sends the message
/// and the context as two failures, and an RCON source glues them with no separator
/// (`RconConsoleSource.sendSystemMessage`, `RconConsoleSource`). The four parts are joined by
/// [`CONTEXT_SEP`]: [`plain_reply`] runs them together (the RCON and console text), [`player_lines`] sends
/// them as the two messages a player sees.
///
/// Only PARSE errors (`createWithContext`) carry it; an execution error
/// (`No entity was found`, plain `create()`) is the message alone.
/// `cursor` is a byte offset into `input`, clamped like vanilla
/// (`Math.min(input.length(), cursor)`) and floored to a char boundary.
pub(crate) fn syntax_error(input: &str, cursor: usize, message: String) -> String {
    let mut cursor = cursor.min(input.len());
    while !input.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let before = &input[..cursor];
    // The `CONTEXT_AMOUNT`-th character back from the cursor (or the line start).
    let start = before.char_indices().rev().nth(CONTEXT_AMOUNT - 1).map_or(0, |(i, _)| i);
    let mut out = message;
    out.push(CONTEXT_SEP);
    if before.chars().count() > CONTEXT_AMOUNT {
        out.push_str("...");
    }
    out.push_str(&input[start..cursor]);
    out.push(CONTEXT_SEP);
    out.push_str(&input[cursor..]);
    out.push(CONTEXT_SEP);
    out.push_str(&lang_msg("command.context.here", &[]));
    out
}

/// Separates the four parts of a syntax error in an error or reply string ([`syntax_error`]): the message,
/// the context before the cursor (with its `...`), the input from the cursor on, and `command.context.here`.
pub const CONTEXT_SEP: char = '\u{1e}';

/// First byte of an error string that is a parse failure with no context: vanilla
/// `CommandSyntaxException.create()` (`Commands.getParseException`, Commands) —
/// the command never ran, so no `CommandResultCallback` fires (the probe records `[]`) and the
/// message renders without a `<--[HERE]` line. `ObjectiveArgument`/`ScoreHolderArgument` lookups
/// (unknown objective, `arguments.objective.notFound`) fail this way inside `execute store`'s
/// chain bind.
pub const NO_CONTEXT_ERR: char = '\u{1f}';

/// A reply's plain text, as the RCON and console sources receive it: a syntax error's parts run together
/// (`RconConsoleSource.sendSystemMessage` appends each `getString()`, `RconConsoleSource`).
pub fn plain_reply(raw: &str) -> String {
    raw.split(CONTEXT_SEP).collect()
}

/// A reply's lines as a player receives them: one system message per line. A syntax error is two of them,
/// the message in red then the context (`Commands.finishParsing`, `Commands`): grey, suggesting
/// the command on click, with the input from the cursor red and underlined and `<--[HERE]` red italic.
pub fn player_lines(raw: &str, line: &str) -> Vec<mc_protocol::text::Text> {
    use mc_protocol::text::{ClickEvent, Text};
    raw.split('\n')
        .flat_map(|row| match row.split(CONTEXT_SEP).collect::<Vec<_>>().as_slice() {
            [message, before, rest, _here] => vec![
                Text::literal(*message).named("red"),
                Text::literal("")
                    .named("gray")
                    .click(ClickEvent::SuggestCommand(format!("/{line}")))
                    .then(Text::literal(*before))
                    .then(Text::literal(*rest).named("red").underlined())
                    .then(Text::translatable("command.context.here").named("red").italic()),
            ],
            _ => vec![Text::literal(row)],
        })
        .collect()
}

/// A parse error a handler raises for an argument our tree accepts loosely (registry
/// lookups, `TimeArgument` on a `word` node): the translation of `key` with Brigadier's
/// context at `cursor` (a byte offset into [`CommandCtx::line`], usually
/// [`CommandCtx::arg_start`] or [`CommandCtx::arg_end`]).
pub(crate) fn parse_error(ctx: &CommandCtx, cursor: usize, key: &str, args: &[&str]) -> String {
    syntax_error(&ctx.line, cursor, lang_msg(key, args))
}



/// A Brigadier `CommandSyntaxException` before rendering: the translation, its arguments, and
/// the reader cursor (byte offset into the command line) it was created with.
#[derive(Debug)]
pub(crate) struct SyntaxError {
    pub(crate) key: &'static str,
    pub(crate) args: Vec<String>,
    pub(crate) cursor: usize,
}

impl SyntaxError {
    pub(crate) fn new(key: &'static str, args: Vec<String>, cursor: usize) -> Self {
        Self { key, args, cursor }
    }

    /// The translated message (`CommandSyntaxException.getRawMessage`), without the context suffix. The
    /// [`VERBATIM_KEY`] sentinel carries its one argument as the message (a parser's own text, with no translation).
    pub(crate) fn message(&self) -> String {
        if self.key == VERBATIM_KEY {
            return self.args.first().cloned().unwrap_or_default();
        }
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        lang_msg(self.key, &args)
    }

    /// The RCON text ([`syntax_error`]) against `line`.
    pub(crate) fn render(&self, line: &str) -> String {
        syntax_error(line, self.cursor, self.message())
    }
}

/// What a node matches in a command line.
#[derive(Debug, Clone)]
pub enum NodeKind {
    Literal(String),
    Argument { name: String, arg: ArgumentKind },
}

/// Token sets of the fixed-value kinds: `brigadier:bool`, `minecraft:template_mirror`
/// (`Mirror.getSerializedName`) and `minecraft:template_rotation` (`Rotation.getSerializedName`).
pub(crate) fn fixed_token_ok(kind: &ArgumentKind, tok: &str) -> bool {
    match kind {
        ArgumentKind::Bool => matches!(tok, "true" | "false"),
        ArgumentKind::TemplateMirror => matches!(tok, "none" | "left_right" | "front_back"),
        ArgumentKind::TemplateRotation => matches!(tok, "none" | "clockwise_90" | "180" | "counterclockwise_90"),
        _ => false,
    }
}

/// Simplified argument kinds — each maps to a `CommandArgument` wire parser.
#[derive(Debug, Clone)]
pub enum ArgumentKind {
    Word,          // brigadier:string word
    /// `brigadier:string phrase` (`StringArgumentType.string()`'s quotable phrase, wire kind
    /// `QuotablePhrase`), read as one token like `Word`.
    Phrase,
    /// `minecraft:block_state` (`BlockStateArgument`, registry id 12, singleton): one token.
    BlockState,
    /// `minecraft:game_profile` (`GameProfileArgument`, registry id 7, singleton): one token.
    GameProfile,
    /// `minecraft:feature` (`FeatureArgument`/`ConfiguredFeatureArgument`, registry id 59, singleton):
    /// one token.
    Feature,
    /// `brigadier:float` without bounds (`FloatArgumentType.floatArg()`): one token.
    Float,
    Greedy,        // brigadier:string greedy
    Integer,       // brigadier:integer
    /// `brigadier:integer` with `IntegerArgumentType.integer(min, max)` bounds
    /// (wire flags + optional min/max — `/item replace … count`).
    IntegerRange { min: Option<i32>, max: Option<i32> },
    Player,        // minecraft:entity (single, players only)
    Vec3,          // minecraft:vec3
    BlockPos,      // minecraft:block_pos
    Item,          // minecraft:item_stack
    /// `minecraft:item_slot` (`SlotArgument`, registry id 34, singleton
    /// properties) — a `SlotRanges` single-slot name → integer slot id.
    ItemSlot,
    Message,       // minecraft:message
    /// `minecraft:particle` (`ParticleArgument.particle`, registry id 27,
    /// `SingletonArgumentInfo.contextAware` — no property bytes). The text is a
    /// particle type id, optionally followed by a `{…}` SNBT options block that
    /// may hold spaces (`ParticleArgument`); see `particle_cmds`.
    Particle,
    /// `brigadier:float` with both bounds — `FloatArgumentType.floatArg(min, max)`
    /// (`PlaySoundCommand`, `pitch` 0..2, `minVolume` 0..1).
    FloatBounded { min: f32, max: f32 },
    /// `minecraft:entity` with the `players_only`/`single` flags the
    /// vanilla `EntityArgument.Info` wire carries (EntityArgument)
    /// — the runtime match is a player name or an `EntitySelector`
    /// (`EntityArgument.parse`). `single` is a parse-time
    /// `ERROR_NOT_SINGLE_ENTITY` guard, not a different parser.
    Entity { single: bool, players_only: bool },
    /// `minecraft:gamemode` (`GameModeArgument`, registry id 42 —
    /// client-side suggestions from the four `GameType` names).
    Gamemode,
    /// `minecraft:swing_animation` (`SwingAnimationArgument`, registry id 60). Words
    /// `none|whack|stab` (`SwingAnimationType.byName`); an unknown word is a parse-time
    /// `argument.swing_animation.invalid`.
    SwingAnimation,
    /// `minecraft:resource` with a `minecraft:<registry>` property
    /// (`ResourceArgument.Info.serializeToNetwork` — registry key, then
    /// a VarInt `filterable` flag; the client suggests the synced
    /// registry's entries). Runtime: a bare/minecraft:-qualified
    /// registry id, resolved by the handler.
    Resource { registry: &'static str },
    /// `minecraft:resource_key` (`ResourceKeyArgument.Info`, registry id 47 — the registry key
    /// Identifier only, like `resource`). `/advancement` targets (`AdvancementCommands`).
    ResourceKey { registry: &'static str },
    /// `minecraft:rotation` (`RotationArgument`, registry id 29 —
    /// `<yRot> <xRot>` world coordinates, no center correction).
    Rotation,
    /// `minecraft:entity_anchor` (`EntityAnchorArgument.anchor`,
    /// registry id 38 — one of `feet`/`eyes`).
    EntityAnchor,
    /// `minecraft:nbt_compound_tag` (`CompoundTagArgument`, registry
    /// id 21 — a full SNBT compound, which may contain spaces, so the
    /// runtime match is greedy: the whole remaining line).
    NbtCompound,
    /// `minecraft:nbt_tag` (`NbtTagArgument`, registry id 22) — any SNBT
    /// value, e.g. the `/data modify … value <nbt>` operand
    /// (`DataCommands`). Greedy like `NbtCompound`: the line
    /// tail is one capture.
    NbtTag,
    /// `brigadier:bool` (`BoolArgumentType.bool`, registry id 0).
    Bool,
    /// `brigadier:double` (`DoubleArgumentType.double`,
    /// registry id 2) — the `execute store … <scale>`
    /// factor (`ExecuteCommand`).
    Double,
    /// `brigadier:float_range` (`FloatRangeArgument.floatRange`,
    /// registry id 40) — the `execute if|unless stopwatch
    /// <id> <range>` bounds (`ExecuteCommand`).
    FloatRange,
    /// `minecraft:swizzle` (`SwizzleArgument.swizzle`,
    /// registry id 32) — the `execute align <axes>` axes
    /// (`ExecuteCommand`).
    Swizzle,
    /// `minecraft:block_predicate` (`BlockPredicateArgument.
    /// blockPredicate`, registry id 13) — the
    /// `execute if|unless block <pos> <block>` test
    /// (`ExecuteCommand`).
    BlockPredicate,
    /// `minecraft:dimension` (`DimensionArgument.dimension`,
    /// registry id 41) — the `execute in <dimension>` and
    /// `execute if|unless dimension <dimension>` level
    /// selector (`ExecuteCommand`).
    Dimension,
    /// `minecraft:resource_or_tag` (`ResourceOrTagArgument`,
    /// registry id 44) — the `execute if|unless biome <pos>
    /// <biome>` test; a biome id or `#tag`
    /// (`ExecuteCommand`).
    ResourceOrTag { registry: &'static str },
    /// `minecraft:resource_or_tag_key` (`ResourceOrTagKeyArgument`, registry id 45) — a structure id
    /// or `#tag` (`/locate structure`, LocateCommand).
    ResourceOrTagKey { registry: &'static str },
    /// `brigadier:item_predicate` (`ItemPredicateArgument`,
    /// registry id 15) — the `execute if|unless items …
    /// <item_predicate>` test (`ExecuteCommand`).
    ItemPredicate,
    /// `minecraft:function` (`FunctionArgument`, registry id 37)
    /// — the `execute if|unless function <name>` test
    /// (`ExecuteCommand`).
    Function,
    /// `minecraft:objective` (`ObjectiveArgument`, registry id 24)
    /// — the scoreboard objective names in `execute if|unless
    /// score …` (`ExecuteCommand`).
    Objective,
    /// `minecraft:nbt_path` (`NbtPathArgument`, registry id 23)
    /// — the `execute if|unless data … <path>` test
    /// (`ExecuteCommand`).
    NbtPath,
    /// `minecraft:loot_predicate` (`LootPredicateArgument`,
    /// registry id 53) — the `execute if|unless predicate
    /// <predicate>` test (`ExecuteCommand`).
    LootPredicate,
    /// `minecraft:loot_table` (`ResourceOrIdArgument.LootTableArgument`,
    /// registry id 52, `SingletonArgumentInfo.contextAware` — no property
    /// bytes) — the `/loot <fish|loot> <loot_table>` reference
    /// (`LootCommand`).
    LootTable,
    /// `minecraft:dialog` (`ResourceOrIdArgument.DialogArgument`, registry id 58,
    /// `SingletonArgumentInfo.contextAware` — no property bytes): the `dialog show <targets> <dialog>` id
    /// (`DialogCommand`). An unknown id is `argument.resource_or_id.no_such_element`.
    Dialog,
    /// `minecraft:uuid` (`UuidArgument`, registry id 61 — no property bytes; `ArgumentTypeInfos`): a
    /// hyphenated UUID token (`argument.uuid.invalid`). The `fetchprofile id` operand.
    Uuid,
    /// `minecraft:template_mirror` (`TemplateMirrorArgument.templateMirror`,
    /// registry id 49 — no property bytes): `none|left_right|front_back`.
    TemplateMirror,
    /// `minecraft:template_rotation` (`TemplateRotationArgument.templateRotation`,
    /// registry id 50 — no property bytes): `none|clockwise_90|180|counterclockwise_90`.
    TemplateRotation,
    /// `brigadier:int_range` (`IntegerArgumentType.integerRange`,
    /// registry id 39) — the `execute if|unless score … matches
    /// <range>` bounds (`ExecuteCommand`).
    IntRange,
    /// `minecraft:score_holder` (`ScoreHolderArgument`, registry
    /// id 31, `minecraft:ask_server` suggestions) — the
    /// `execute if|unless score <target> …` and
    /// `execute store … score <targets> …` operands
    /// (`ExecuteCommand`, `223-247`).
    ScoreHolder,
    /// `minecraft:resource_location` (`ResourceLocationArgument`,
    /// registry id 36, `minecraft:ask_server` suggestions) — the
    /// `execute if|unless stopwatch <id>` and
    /// `execute store … storage <target>` identifiers
    /// (`ExecuteCommand`, `250-262`).
    ResourceLocation,
    /// `minecraft:item_slots` (`ItemSlotsArgument`, registry id 35)
    /// — the `execute if|unless items … <slots>` test
    /// (`ExecuteCommand`).
    ItemSlots,
    /// `minecraft:heightmap` (`HeightmapArgument`, registry id 51)
    /// — the `execute positioned over <heightmap>` motion-blocking
    /// column scan (`ExecuteCommand`).
    Heightmap,
    /// `minecraft:objective_criteria` (`ObjectiveCriteriaArgument`, registry id 25) — the
    /// `/scoreboard objectives add <criteria>` word.
    ObjectiveCriteria,
    /// `minecraft:operation` (`OperationArgument`, registry id 26) — `/scoreboard players operation`.
    Operation,
    /// `minecraft:scoreboard_slot` (`ScoreboardSlotArgument`, registry id 30) — a `DisplaySlot` name.
    ScoreboardSlot,
    /// `minecraft:score_holder` with the `single` flag (`ScoreHolderArgument.scoreHolder()`, flags 0).
    ScoreHolderOne,
    /// `minecraft:component` (`ComponentArgument.textComponent`, registry id 18): an SNBT text
    /// component, the rest of the line.
    Component,
    /// `minecraft:style` (`StyleArgument.style`, registry id 19): an SNBT style compound, the rest of the line.
    Style,
    /// `brigadier:double` with `DoubleArgumentType.double(min, max)` bounds — the
    /// `/worldborder add|set <distance>` range (`WorldBorderCommand`).
    DoubleRange { min: Option<f64>, max: Option<f64> },
    /// `brigadier:float` with a minimum — `/worldborder damage <amount|buffer> <value>`
    /// (`WorldBorderCommand`).
    FloatMin { min: f32 },
    /// `minecraft:time` (`TimeArgument.time(min)`, registry id 43, one i32 min on the
    /// wire) — the `/worldborder` durations (`WorldBorderCommand`).
    Time { min: i32 },
    /// `minecraft:vec2` (`Vec2Argument.vec2()`, registry id 11, singleton) —
    /// `<x> <z>` world coordinates with center correction (`Vec2Argument`).
    Vec2,
    /// `minecraft:column_pos` (`ColumnPosArgument`, registry id 9, singleton) — `<x> <z>` block
    /// coordinates; two tokens, each an integer (`ColumnPosArgument`).
    ColumnPos,
    /// `minecraft:team` (`TeamArgument.team`, registry id 33, no property bytes) — an existing
    /// team name (`TeamArgument`), read by `team.notFound`.
    Team,
    /// `minecraft:team_color` (`TeamColorArgument.teamColor`, registry id 16, no property bytes)
    /// — one of the 16 `TeamColor` names (`TeamColorArgument`).
    TeamColor,
    /// `minecraft:hex_color` (`HexColorArgument.hexColor`, registry id 17, no
    /// property bytes) — an RGB int written as `#RRGGBB` (`/waypoint modify …
    /// color hex`).
    HexColor,
    /// `minecraft:loot_modifier` (`ResourceOrIdArgument.LootModifierArgument`, registry id 54,
    /// `SingletonArgumentInfo.contextAware` — no property bytes): an `item_modifier` id or the
    /// inline SNBT function form `{function:…}` (`ResourceOrIdArgument.createGrammar` —
    /// an Identifier or an SNBT value, ResourceOrIdArgument). The inline form's
    /// braces may hold spaces, so the capture spans tokens up to the closing `}`.
    LootModifier,
    /// `minecraft:context_float_provider` (`ResourceOrIdArgument.floatProvider`, registry id 55,
    /// `SingletonArgumentInfo.contextAware` — no property bytes): a `context_float_provider` id
    /// or an inline SNBT value (a bare number or a `{type:…}` object, which may hold spaces).
    ContextFloatProvider,
    /// `minecraft:context_int_provider` (`ResourceOrIdArgument.intProvider`, registry id 56,
    /// `SingletonArgumentInfo.contextAware` — no property bytes): a `context_int_provider` id
    /// or an inline SNBT value (a bare number or a `{type:…}` object, which may hold spaces).
    ContextIntProvider,
    /// `minecraft:slot_source` (`SlotSourceArgument`, registry id 57,
    /// `SingletonArgumentInfo.contextAware` — no property bytes): a `SlotRanges` name or an
    /// `ItemCommands` slot source. An inline SNBT `{…}` source may hold spaces, so the
    /// capture spans tokens up to its closing brace.
    SlotSource,
}

/// A registry key as the wire writes it: the `Identifier` only (`FriendlyByteBuf.writeResourceKey`,
/// FriendlyByteBuf), shared by the `resource` and `resource_key` argument parsers.
fn registry_key_bytes(registry: &str) -> Vec<u8> {
    let mut b = Vec::new();
    registry.parse::<mc_protocol::Identifier>().expect("static registry key").encode(&mut b);
    b
}

impl ArgumentKind {
    pub(crate) fn wire(&self) -> CommandArgument {
        use mc_protocol::packets::play_clientbound_ui::StringArgumentKind;
        match self {
            ArgumentKind::Word => CommandArgument::String(StringArgumentKind::SingleWord),
            ArgumentKind::Phrase => CommandArgument::String(StringArgumentKind::QuotablePhrase),
            // `minecraft:block_state` (registry id 12, `BlockStateArgument`: `SingletonArgumentInfo`).
            ArgumentKind::BlockState => CommandArgument::Raw { id: 12, bytes: Vec::new() },
            ArgumentKind::GameProfile => CommandArgument::GameProfile,
            // `minecraft:feature` (registry id 59, singleton).
            ArgumentKind::Feature => CommandArgument::Raw { id: 59, bytes: Vec::new() },
            ArgumentKind::Float => CommandArgument::Float { min: None, max: None },
            ArgumentKind::Greedy => CommandArgument::String(StringArgumentKind::GreedyPhrase),
            ArgumentKind::Integer => CommandArgument::Integer { min: None, max: None },
            ArgumentKind::IntegerRange { min, max } => CommandArgument::Integer { min: *min, max: *max },
            ArgumentKind::Player => CommandArgument::Entity { single: true, players_only: true },
            ArgumentKind::Vec3 => CommandArgument::Vec3,
            ArgumentKind::BlockPos => CommandArgument::BlockPos,
            ArgumentKind::Item => CommandArgument::ItemStack,
            // `ArgumentTypeInfos` registry id 34 (`minecraft:item_slot`,
            // `SingletonArgumentInfo.contextFree(SlotArgument::slot)` —
            // no property bytes).
            ArgumentKind::ItemSlot => CommandArgument::Raw { id: 34, bytes: Vec::new() },
            ArgumentKind::Message => CommandArgument::Message,
            // `minecraft:particle` (registry id 27, `ParticleArgument` is `SingletonArgumentInfo.contextAware`).
            ArgumentKind::Particle => CommandArgument::Raw { id: 27, bytes: Vec::new() },
            // `minecraft:entity` (registry id 6) — the vanilla
            // `EntityArgument.Info` wire: one flags byte, bit 0
            // `single`, bit 1 `players_only` (EntityArgument).
            ArgumentKind::Entity { single, players_only } => {
                CommandArgument::Entity { single: *single, players_only: *players_only }
            }
            // `minecraft:gamemode` (registry id 42,
            // `SingletonArgumentInfo.contextFree(GameModeArgument::gameMode)`
            // — no property bytes; the client suggests the four
            // `GameType` names itself, GameModeArgument).
            ArgumentKind::Gamemode => CommandArgument::Raw { id: 42, bytes: Vec::new() },
            // `minecraft:swing_animation` (registry id 60, `ArgumentTypeInfos`:
            // `SingletonArgumentInfo.contextFree(SwingAnimationArgument::swingAnimationType)`,
            // no property bytes; the client suggests nothing for it).
            ArgumentKind::SwingAnimation => CommandArgument::Raw { id: 60, bytes: Vec::new() },
            // `minecraft:resource` (registry id 46,
            // `ResourceArgument.Info.serializeToNetwork` — ONLY
            // the registry key Identifier; the client suggests
            // the synced registry's entries itself).
            ArgumentKind::Resource { registry } => CommandArgument::Raw { id: 46, bytes: registry_key_bytes(registry) },
            // `minecraft:resource_key` (registry id 47, `ResourceKeyArgument.Info.serializeToNetwork`:
            // `out.writeResourceKey(template.registryKey)`, ResourceKeyArgument).
            ArgumentKind::ResourceKey { registry } => CommandArgument::Raw { id: 47, bytes: registry_key_bytes(registry) },
            // `minecraft:rotation` (registry id 29,
            // `SingletonArgumentInfo.contextFree(RotationArgument::rotation)`).
            ArgumentKind::Rotation => CommandArgument::Raw { id: 29, bytes: Vec::new() },
            // `minecraft:entity_anchor` (registry id 38,
            // `SingletonArgumentInfo.contextFree(EntityAnchorArgument::anchor)`).
            ArgumentKind::EntityAnchor => CommandArgument::Raw { id: 38, bytes: Vec::new() },
            // `minecraft:nbt_compound_tag` (registry id 21,
            // `SingletonArgumentInfo.contextFree(CompoundTagArgument::compoundTag)`).
            ArgumentKind::NbtCompound => CommandArgument::Raw { id: 21, bytes: Vec::new() },
            // `minecraft:nbt_tag` (registry id 22,
            // `SingletonArgumentInfo.contextFree(NbtTagArgument::nbtTag)`).
            ArgumentKind::NbtTag => CommandArgument::Raw { id: 22, bytes: Vec::new() },
            ArgumentKind::Bool => CommandArgument::Bool,
            // `brigadier:double` (registry id 2,
            // `SingletonArgumentInfo.contextFree(DoubleArgumentType.
            // double(0.0, …))` — the scale carries no
            // min/max on this server's wire form).
            ArgumentKind::Double => CommandArgument::Double { min: None, max: None },
            // `brigadier:float_range` (registry id 40,
            // `minecraft:float_range` on the 26.1 wire
            // carries no property bytes — the stopwatch
            // range is unbounded here).
            ArgumentKind::FloatRange => CommandArgument::Raw { id: 40, bytes: Vec::new() },
            // `minecraft:swizzle` (registry id 32,
            // `SingletonArgumentInfo.contextFree(SwizzleArgument.
            // swizzle())` — no property bytes).
            ArgumentKind::Swizzle => CommandArgument::Raw { id: 32, bytes: Vec::new() },
            // `minecraft:block_predicate` (registry id 13,
            // `SingletonArgumentInfo.contextFree(BlockPredicateArgument.
            // blockPredicate())` — no property bytes).
            ArgumentKind::BlockPredicate => CommandArgument::Raw { id: 13, bytes: Vec::new() },
            // `minecraft:dimension` (registry id 41,
            // `SingletonArgumentInfo.contextFree(DimensionArgument.
            // dimension())` — no property bytes).
            ArgumentKind::Dimension => CommandArgument::Raw { id: 41, bytes: Vec::new() },
            // `minecraft:resource_or_tag` (registry id 44,
            // `ResourceOrTagArgument.Info.serializeToNetwork` —
            // the registry key Identifier, like `resource`).
            ArgumentKind::ResourceOrTag { registry } => CommandArgument::Raw {
                id: 44,
                bytes: {
                    let mut b = Vec::new();
                    registry
                        .parse::<mc_protocol::Identifier>()
                        .expect("static registry key")
                        .encode(&mut b);
                    b
                },
            },
            // `minecraft:resource_or_tag_key` (registry id 45, `ResourceOrTagKeyArgument.Info`:
            // the registry key Identifier, like `resource_or_tag`).
            ArgumentKind::ResourceOrTagKey { registry } => CommandArgument::Raw { id: 45, bytes: registry_key_bytes(registry) },
            // `brigadier:item_predicate` (registry id 15,
            // `SingletonArgumentInfo.contextFree(ItemPredicateArgument.
            // itemPredicate())` — no property bytes).
            ArgumentKind::ItemPredicate => CommandArgument::Raw { id: 15, bytes: Vec::new() },
            // `minecraft:function` (registry id 37,
            // `SingletonArgumentInfo.contextFree(FunctionArgument.
            // functions())` — no property bytes).
            ArgumentKind::Function => CommandArgument::Raw { id: 37, bytes: Vec::new() },
            // `minecraft:objective` (registry id 24,
            // `SingletonArgumentInfo.contextFree(ObjectiveArgument.
            // objective())` — no property bytes).
            ArgumentKind::Objective => CommandArgument::Raw { id: 24, bytes: Vec::new() },
            // `minecraft:nbt_path` (registry id 23,
            // `SingletonArgumentInfo.contextFree(NbtPathArgument.
            // nbtPath())` — no property bytes).
            ArgumentKind::NbtPath => CommandArgument::Raw { id: 23, bytes: Vec::new() },
            // `minecraft:loot_predicate` (registry id 53,
            // `SingletonArgumentInfo.contextFree(LootPredicateArgument.
            // lootPredicate())` — no property bytes).
            ArgumentKind::LootPredicate => CommandArgument::Raw { id: 53, bytes: Vec::new() },
            // `minecraft:loot_table` (`ResourceOrIdArgument.LootTableArgument`,
            // registry id 52, `SingletonArgumentInfo.contextAware(ResourceOrIdArgument::lootTable)`
            // — no property bytes).
            ArgumentKind::LootTable => CommandArgument::Raw { id: 52, bytes: Vec::new() },
            // `minecraft:dialog` (`ResourceOrIdArgument.DialogArgument`, registry id 58,
            // `SingletonArgumentInfo.contextAware` — no property bytes).
            ArgumentKind::Dialog => CommandArgument::Raw { id: 58, bytes: Vec::new() },
            // `minecraft:uuid` (`UuidArgument`, registry id 61 — no property bytes).
            ArgumentKind::Uuid => CommandArgument::Raw { id: 61, bytes: Vec::new() },
            ArgumentKind::TemplateMirror => CommandArgument::Raw { id: 49, bytes: Vec::new() },
            ArgumentKind::TemplateRotation => CommandArgument::Raw { id: 50, bytes: Vec::new() },
            // `brigadier:int_range` (registry id 39,
            // `minecraft:int_range` on the 26.1 wire
            // carries no property bytes — the
            // `matches` range is unbounded here).
            ArgumentKind::IntRange => CommandArgument::Raw { id: 39, bytes: Vec::new() },
            // `minecraft:score_holder` (registry id 31,
            // `ScoreHolderArgument.Info.serializeToNetwork` —
            // ONE flags byte, bit 0 `multiple`
            // (ScoreHolderArgument); the client
            // asks the server for suggestions via
            // `minecraft:ask_server`). The `execute score`/
            // `store score` operands accept multiple holders.
            ArgumentKind::ScoreHolder => CommandArgument::Raw { id: 31, bytes: vec![0x01] },
            // `minecraft:resource_location` (registry id 36,
            // `SingletonArgumentInfo.contextFree(ResourceLocationArgument.
            // resourceLocation())` — no property bytes).
            ArgumentKind::ResourceLocation => CommandArgument::Raw { id: 36, bytes: Vec::new() },
            // `minecraft:item_slots` (registry id 35,
            // `SingletonArgumentInfo.contextFree(ItemSlotsArgument.
            // itemSlots())` — no property bytes).
            ArgumentKind::ItemSlots => CommandArgument::Raw { id: 35, bytes: Vec::new() },
            // `minecraft:heightmap` (registry id 51,
            // `SingletonArgumentInfo.contextFree(HeightmapArgument.
            // heightmap())` — no property bytes).
            ArgumentKind::Heightmap => CommandArgument::Raw { id: 51, bytes: Vec::new() },
            // `minecraft:objective_criteria` (`ObjectiveCriteriaArgument.criteria()`, registry id 25,
            // `SingletonArgumentInfo.contextFree`, no property bytes).
            ArgumentKind::ObjectiveCriteria => CommandArgument::Raw { id: 25, bytes: Vec::new() },
            // `minecraft:operation` (`OperationArgument.operation()`, registry id 26, no property bytes).
            ArgumentKind::Operation => CommandArgument::Raw { id: 26, bytes: Vec::new() },
            // `minecraft:scoreboard_slot` (`ScoreboardSlotArgument.displaySlot()`, registry id 30, no property bytes).
            ArgumentKind::ScoreboardSlot => CommandArgument::Raw { id: 30, bytes: Vec::new() },
            // `ScoreHolderArgument.scoreHolder()` (single): the same registry id 31, flags bit 0 clear.
            ArgumentKind::ScoreHolderOne => CommandArgument::Raw { id: 31, bytes: vec![0x00] },
            // `minecraft:component` (`ComponentArgument.textComponent`, registry id 18, contextAware, no property bytes).
            ArgumentKind::Component => CommandArgument::Raw { id: 18, bytes: Vec::new() },
            // `minecraft:style` (`StyleArgument.style`, registry id 19, contextAware, no property bytes).
            ArgumentKind::Style => CommandArgument::Raw { id: 19, bytes: Vec::new() },
            // `minecraft:loot_modifier` (`ResourceOrIdArgument.LootModifierArgument`, registry id 54,
            // `SingletonArgumentInfo.contextAware` — `serializeToNetwork` writes nothing).
            ArgumentKind::LootModifier => CommandArgument::Raw { id: 54, bytes: Vec::new() },
            // `minecraft:context_float_provider` (`ResourceOrIdArgument.floatProvider`, registry id 55,
            // `SingletonArgumentInfo.contextAware` — `serializeToNetwork` writes nothing).
            ArgumentKind::ContextFloatProvider => CommandArgument::Raw { id: 55, bytes: Vec::new() },
            // `minecraft:context_int_provider` (`ResourceOrIdArgument.intProvider`, registry id 56,
            // `SingletonArgumentInfo.contextAware` — `serializeToNetwork` writes nothing).
            ArgumentKind::ContextIntProvider => CommandArgument::Raw { id: 56, bytes: Vec::new() },
            // `minecraft:slot_source` (`SlotSourceArgument`, registry id 57,
            // `SingletonArgumentInfo.contextAware` — `serializeToNetwork` writes nothing).
            ArgumentKind::SlotSource => CommandArgument::Raw { id: 57, bytes: Vec::new() },
            ArgumentKind::DoubleRange { min, max } => CommandArgument::Double { min: *min, max: *max },
            ArgumentKind::FloatMin { min } => CommandArgument::Float { min: Some(*min), max: None },
            ArgumentKind::FloatBounded { min, max } => CommandArgument::Float { min: Some(*min), max: Some(*max) },
            ArgumentKind::Time { min } => CommandArgument::Time { min: *min },
            ArgumentKind::Vec2 => CommandArgument::Raw { id: 11, bytes: Vec::new() },
            ArgumentKind::ColumnPos => CommandArgument::Raw { id: 9, bytes: Vec::new() },
            // `minecraft:team` (`SingletonArgumentInfo.contextFree(TeamArgument::team)`, id 33).
            ArgumentKind::Team => CommandArgument::Raw { id: 33, bytes: Vec::new() },
            // `minecraft:team_color` (`SingletonArgumentInfo.contextFree(TeamColorArgument::teamColor)`, id 16).
            ArgumentKind::TeamColor => CommandArgument::Raw { id: 16, bytes: Vec::new() },
            // `minecraft:hex_color` (`SingletonArgumentInfo.contextFree(HexColorArgument::hexColor)`, id 17).
            ArgumentKind::HexColor => CommandArgument::Raw { id: 17, bytes: Vec::new() },
        }
    }
}

/// A guest's command visibility predicate, independent of dispatch authorization.
#[derive(Debug)]
pub struct PluginCommandPermission {
    pub nodes: Vec<(String, Option<beichen_state::permissions::PermDefault>)>,
    pub parent: Option<String>,
    pub op: u8,
}

#[derive(Debug)]
pub struct Node {
    pub kind: NodeKind,
    pub children: Vec<usize>,
    /// Op level required (0 = everyone). Restricted nodes are flagged in the
    /// wire tree and rejected at dispatch.
    pub op: u8,
    pub executable: bool,
    /// The node a `teleport`-style redirect points at (the wire
    /// node's `redirect` index, `ClientboundCommandsPacket`).
    /// Vanilla's `/tp` is `literal("tp").redirect(teleport)`
    /// (TeleportCommand) — a redirect node parses
    /// its children like any literal but reports the redirect
    /// target to the client.
    pub redirect: Option<usize>,
    /// `minecraft:ask_server` suggestion id (the wire node's
    /// `FLAG_CUSTOM_SUGGESTIONS` property). Vanilla's
    /// `EntityArgument`/`SUMMONABLE_ENTITIES` nodes carry
    /// `minecraft:ask_server` / `minecraft:summonable_entities`
    /// (`SuggestionProviders`); the client then
    /// asks the server for completions.
    pub suggestion: Option<mc_protocol::Identifier>,
    /// Permission node (`Dispatcher::permission`) that lets a player below `op` use this node, resolved like
    /// `PermSnapshot::has`.
    pub permission: Option<String>,
    pub(crate) plugin_permission: Option<Box<(PluginCommandPermission, beichen_state::permissions::PermissionCache)>>,
    /// The wire `FLAG_RESTRICTED` bit: `Commands.COMMAND_NODE_INSPECTOR.isRestricted`
    /// (`Commands`) reports whether the node's own `requires` predicate rejects a source with no
    /// permissions. Vanilla writes `.requires(...)` on the command root (and on a few inner nodes such as
    /// `random … sequence`), so this is a *declaration-time* flag, never derived from `op`: children inherit
    /// reachability in brigadier, not the flag (`Commands`).
    pub restricted: bool,
    /// The value source for the argument's suggestions (`ArgumentCommandNode.getCustomSuggestions`, the
    /// `suggests(...)`/`customSuggestion` providers). `None` derives the source from the argument kind, the
    /// way each vanilla `ArgumentType.listSuggestions` does; declaration sites set it where vanilla attaches a
    /// per-command provider (`BossBarCommands.SUGGEST_BOSS_BAR` and friends).
    pub suggest: Option<crate::suggest::Values>,
}

/// A parsed command line: literal path + captured argument values.
#[derive(Clone)]
pub struct Parsed {
    /// Raw token strings for the argument nodes, in capture order.
    pub args: Vec<String>,
    /// Byte range of each `args` entry in the command line ([`CommandCtx::line`]), the
    /// positions Brigadier's reader stood at around that argument. Empty for the greedy
    /// diagnostic fallback.
    pub spans: Vec<(usize, usize)>,
    /// The node that terminated the parse.
    pub node: usize,
    /// Whether the tail was fully consumed on an executable node.
    pub ok: bool,
    /// `/execute in <dimension>` — the level this dispatch's coordinates
    /// resolve against (`CommandSourceStack.getLevel`); `None` until an
    /// `execute in` swap sets it, read through [`CommandCtx::source_level`]
    /// (which falls back to the executor's own level).
    pub source_level: Option<beichen_state::level::LevelId>,
    /// The node path from the command literal to the terminal node,
    /// with the captured argument (empty string for literal nodes).
    /// Populated by `parse_exact`; used by the `/execute` modifier
    /// chain reconstruction (`ExecuteCommand`) — the
    /// modifier literals (`as`/`at`/`in`/…) carry no capture, so the
    /// path is the only record of WHICH modifiers ran.
    pub path: Vec<(usize, String)>,
    /// `/execute` source modifications accumulated by
    /// `Dispatcher::dispatch_execute` — the `CommandSourceStack`
    /// swaps the modifier chain applies (`ExecuteCommand`).
    pub exec: Option<Box<ExecSource>>,
}

/// The captures `Dispatcher::parse_exact` accumulates along the branch it is trying
/// ([`Parsed::args`], [`Parsed::spans`], [`Parsed::path`]).
#[derive(Default)]
pub(crate) struct Captures {
    pub(crate) args: Vec<String>,
    pub(crate) spans: Vec<(usize, usize)>,
    pub(crate) path: Vec<(usize, String)>,
}

/// Where `Dispatcher::stuck` left Brigadier's reader: `at_end` when the whole line was read,
/// otherwise the `cursor` of the token no child took, the exceptions the argument children
/// raised there, and whether that was still the root (`getContext().getRange().isEmpty()`).
/// `redirect` is whether the node that consumed the last token redirects: Brigadier skips the
/// separator after such a node only when one character remains (`canRead(redirect == null ? 2 : 1)`,
/// `CommandDispatcher.parseNodes`, `CommandDispatcher` bytecode of brigadier 1.3.11).
pub(crate) struct Stuck {
    pub(crate) at_end: bool,
    pub(crate) cursor: usize,
    pub(crate) errors: Vec<SyntaxError>,
    pub(crate) root: bool,
    pub(crate) redirect: bool,
    /// The node that consumed the last token: its argument children read the separator tail (`empty_tail_errors`).
    pub(crate) node: usize,
}

/// The `CommandSourceStack` modifications an `/execute` modifier
/// chain accumulates (`ExecuteCommand`). Each field is
/// `Some` only when a modifier set it; `None` falls back to the
/// executor's own value (the `CommandSourceStack` default).
#[derive(Debug, Default, Clone)]
pub struct ExecSource {
    /// `as <entity>` — the acting entity id
    /// (`withEntity`, `ExecuteCommand`).
    pub entity: Option<i32>,
    /// `at <entity>` / `positioned <x> <y> <z>` — the source
    /// position (`withPosition`, `ExecuteCommand`).
    pub position: Option<(f64, f64, f64)>,
    /// `at <entity>` / `rotated <yRot> <xRot>` / `facing …` — the
    /// source rotation (`withRotation`, `ExecuteCommand`).
    pub rotation: Option<(f32, f32)>,
    /// `in <dimension>` — the source level (`withLevel`,
    /// `ExecuteCommand`).
    pub level: Option<beichen_state::level::LevelId>,
    /// `anchored <eyes|feet>` — the anchor
    /// (`withAnchor`, `ExecuteCommand`).
    /// `"eyes"` or `"feet"`.
    pub anchor: Option<String>,
    /// The `store` sinks planned for this branch, in chain order (`wrapStores`' redirect modifier plans them
    /// against each source, `ExecuteCommand`). A branch that forks later inherits them.
    pub stores: Vec<crate::exec_store::StoreSink>,
    /// `ChainModifiers.isForked`: an earlier stage of the flat chain was a `fork`, so errors drop one source silently
    /// (`BuildContexts`). Carried into a nested `run execute`.
    pub forked: bool,
    /// `ChainModifiers.isReturn`: the chain sits under `return run`, which runs the final command for the first
    /// source only (`BuildContexts`).
    pub returning: bool,
}

/// `BuildContexts.ERROR_FORK_LIMIT_REACHED` (`tasks/BuildContexts`):
/// a fork that would reach `max_command_forks` stops the chain. `CommandSourceStack
/// .handleError` sends the failure only while the chain is not forked yet and only
/// traces it once it is (`CommandSourceStack`).
pub(crate) fn fork_limit_failure(limit: usize, forked: bool) -> Result<(), String> {
    if forked {
        Ok(())
    } else {
        Err(lang_msg("command.forkLimit", &[&limit.to_string()]))
    }
}

/// CH-07: a nested `execute run` segment re-enters the dispatcher
/// (`dispatch` → `dispatch_execute` → the tail's `dispatch`), so every segment costs
/// native stack. Vanilla queues the chain and drains it iteratively, bounded only by
/// the command quota (`ExecutionContext`), so its depth is not a stack
/// concern; this ceiling stops the recursion before the tick thread's 16 MiB stack
/// (`mc_nbt::DECODE_THREAD_STACK`) runs out. One level costs ~14 KiB in the debug
/// build (measured through the guard's stack addresses), so 512 levels peak at
/// ~7 MiB, under half the tick stack (release frames are smaller); 512 also equals
/// twice the function-nesting cap, so a `return run execute` recursion reaches the
/// pre-existing 256-function ceiling before this one. A real datapack nests a
/// handful of segments per line.
pub(crate) const MAX_EXECUTE_DEPTH: u32 = 512;

thread_local! {
    /// The live `dispatch_execute` recursion on this thread (see [`MAX_EXECUTE_DEPTH`]).
    static EXECUTE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The state of the innermost `return run` frame (`Frame.returnValueConsumer`, `FallthroughTask`): [`RETURN_RAN`]
/// once a final command ran for the frame's first source, so no later source runs it; any other value while the
/// frame is open and has run nothing, which falls through as a failure.
pub(crate) const RETURN_RAN: u8 = 2;

thread_local! {
    pub(crate) static RETURN_STATE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// Set by a chain that reached its `return run` stage with sources left. A chain that emptied before it queues
    /// nothing there (`ReturnFromCommandCustomModifier.apply`, `ReturnCommand`), so the function keeps
    /// running; `functions::run_parsed` reads this to decide whether the line ended the function.
    pub(crate) static RETURN_REACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Opens a return frame for the chain that owns it and restores the enclosing frame's state when dropped.
pub(crate) struct ReturnScope(u8);

impl ReturnScope {
    pub(crate) fn enter() -> Self {
        ReturnScope(RETURN_STATE.with(|s| s.replace(1)))
    }
}

impl Drop for ReturnScope {
    fn drop(&mut self) {
        RETURN_STATE.with(|s| s.set(self.0));
    }
}

/// Decrements [`EXECUTE_DEPTH`] when its `dispatch_execute` frame returns, however it
/// returns.
pub(crate) struct ExecuteDepthGuard;

impl ExecuteDepthGuard {
    pub(crate) fn enter() -> Option<Self> {
        EXECUTE_DEPTH.with(|depth| {
            let next = depth.get() + 1;
            if next > MAX_EXECUTE_DEPTH {
                return None;
            }
            depth.set(next);
            Some(ExecuteDepthGuard)
        })
    }
}

impl Drop for ExecuteDepthGuard {
    fn drop(&mut self) {
        EXECUTE_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// The registry ids the parser reads while it reads an argument. `ResourceOrIdArgument.parse` looks an id up as the
/// grammar reads it, so an unknown id is the parse error at the id's end, not a handler error after the line parsed.
/// `reload_functions` rebuilds it from the datapacks (`ParseRegistries::load`); `vanilla()` holds until the first reload.
#[derive(Default)]
pub struct ParseRegistries {
    /// `minecraft:item_modifier`: the datapack entries (vanilla ships none).
    pub(crate) item_modifiers: std::collections::HashSet<String>,
    /// `minecraft:predicate`: the vanilla ids (`datapack_ids`) and the datapack entries.
    pub(crate) predicates: std::collections::HashSet<String>,
}

impl ParseRegistries {
    /// The vanilla ids only: no datapack loaded.
    pub fn vanilla() -> Self {
        Self {
            item_modifiers: std::collections::HashSet::new(),
            predicates: mc_data::datapack_ids::vanilla("minecraft:predicate")
                .expect("minecraft:predicate is a datapack_ids registry")
                .into_iter()
                .map(str::to_string)
                .collect(),
        }
    }

    /// `vanilla()` plus the entries `RegistryDataLoader` read from the packs, which the reload loaded into `item_modifiers`
    /// and `predicates`.
    pub fn load(item_modifiers: &item_modifier_library::ItemModifierLibrary, predicates: &predicate_library::PredicateLibrary) -> Self {
        let mut registries = Self::vanilla();
        registries.item_modifiers.extend(item_modifiers.ids().map(|id| id.to_string()));
        registries.predicates.extend(predicates.ids().map(|id| id.to_string()));
        registries
    }
}

/// What one dispatched command reports back to its sender. `text` is the console-style output
/// (`CommandCtx::output`, lines joined by `\n`, a syntax error's parts run together as RCON receives them);
/// `lines` is the same reply as the player receives it, one system message per line ([`player_lines`]);
/// `result` is what its `CommandResultCallback` received (`None` when it reported nothing); `feedback` is
/// every system message sent to the player during the dispatch, in send order (`send_system`). Internal, not
/// WIT: `Server::run_command_detailed` returns it for the command-exec parity probe.
#[derive(Default)]
pub struct CommandRun {
    pub text: String,
    pub lines: Vec<mc_protocol::text::Text>,
    pub result: Option<(bool, i32)>,
    pub feedback: Vec<mc_protocol::text::Text>,
}

thread_local! {
    /// Feedback recorded while a capturing dispatch runs (`None` when no capture is active).
    static FEEDBACK: std::cell::RefCell<Option<Vec<mc_protocol::text::Text>>> =
        const { std::cell::RefCell::new(None) };
}

/// Starts recording player feedback for the dispatch that follows (`Server::dispatch_line`).
pub fn begin_feedback_tap() {
    FEEDBACK.with(|feedback| *feedback.borrow_mut() = Some(Vec::new()));
}

/// Stops recording and returns what was sent to the player since `begin_feedback_tap`.
pub fn end_feedback_tap() -> Vec<mc_protocol::text::Text> {
    FEEDBACK.with(|feedback| feedback.borrow_mut().take().unwrap_or_default())
}

/// Records one system message sent to a player, while a capture is active.
pub fn record_feedback(content: &mc_protocol::text::Text) {
    FEEDBACK.with(|feedback| {
        if let Some(messages) = feedback.borrow_mut().as_mut() {
            messages.push(content.clone());
        }
    });
}


/// The command source as the parse walk sees it (`CommandSourceStack` as a
/// `PermissionSetSupplier`): the permission level `canUse` compares node requirements
/// against, whether entity selectors are allowed (`Permissions.COMMANDS_ENTITY_SELECTORS`,
/// `EntitySelectorParser.allowSelectors`), and the nodes a permission grant opens
/// (`Dispatcher::granted_nodes`/`reachable_from` — Paper's `minecraft.command.<name>` /
/// `minecraft.command.selector` nodes, which `PermSnapshot::has` resolves with the
/// LuckPerms wildcards). `open` is `None` for a source without a player permission
/// snapshot (console, RCON, the level-only test helpers).
#[derive(Clone, Debug)]
pub struct ParseSource {
    /// `CommandSourceStack.permissions().level()` — the node's required level must not exceed it.
    pub op: u8,
    /// `allowSelectors`: selectors parse for gamemasters and, on Paper, for players holding
    /// `minecraft.command.selector` (`EntitySelectorParser`).
    pub selectors: bool,
    /// Nodes reachable from a granted permission node (`minecraft.command.*` wildcards
    /// included), and the path down to one: usable below their required level, like the tree
    /// `wire_nodes` sends. Running a node still takes `may_run` (the path alone runs nothing).
    pub open: Option<Vec<bool>>,
    /// `CommandSourceStack.getEntity()`: the executor's entity id, read by the providers that ask the executor's own
    /// scores (`/trigger`, `TriggerCommand.suggestObjectives`). `None` for a server, console or RCON source.
    pub entity: Option<i32>,
}

impl ParseSource {
    /// A level-only source (no permission snapshot): Paper's `hasPermission` with no player
    /// behind it is the level check alone.
    pub(crate) fn level(op: u8) -> Self {
        ParseSource { op, selectors: op >= 2, open: None, entity: None }
    }

    /// The same source with `eid` as its executor entity.
    pub fn with_entity(mut self, eid: i32) -> Self {
        self.entity = Some(eid);
        self
    }
}
