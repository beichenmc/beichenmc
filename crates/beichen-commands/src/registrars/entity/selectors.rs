//! `EntitySelector` (`EntitySelector`), `EntitySelectorParser` and
//! `EntitySelectorOptions` (26.2): the `@a`/`@e`/`@n`/`@p`/`@r`/`@s`
//! grammar, its option block and its runtime. Every option is ported except
//! `predicate`: it needs the datapack predicate registry, which the port does
//! not load, so it errors instead of matching nothing.
//!
//! Options that depend on the target (`scores`, `advancements`, `nbt`, …) are
//! predicates evaluated per candidate, like vanilla's `contextFreePredicates`.

use mc_data::entity::EntityType;
use mc_nbt::{Compound, Tag};
use rand::seq::SliceRandom;

use crate::{entity_display_name, lang_msg, CommandCtx};
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::host::CommandHost;
use beichen_world::LevelId;

/// `EntitySelector.INFINITE` (`EntitySelector`).
const INFINITE: usize = usize::MAX;

/// One matched entity.
#[derive(Debug, Clone, Copy)]
pub struct SelectedEntity {
    pub id: i32,
    pub is_player: bool,
}

/// The command source a selector resolves against (`CommandSourceStack`): its level, its
/// position, the entity it acts as (`@s`) if any, and whether it holds `COMMANDS_ENTITY_SELECTORS`
/// (`EntitySelector.checkPermissions`, `EntitySelector`).
#[derive(Debug, Clone, Copy)]
pub struct SelectorSource {
    pub level: LevelId,
    pub pos: (f64, f64, f64),
    pub entity: Option<i32>,
    pub selectors: bool,
}

/// `MinMaxBounds` over one number type: `None` on a side is open.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds<T> {
    pub min: Option<T>,
    pub max: Option<T>,
}

impl<T: Copy + PartialOrd> Bounds<T> {
    /// `MinMaxBounds.Ints.matches` (`MinMaxBounds`).
    fn matches(&self, v: T) -> bool {
        self.min.is_none_or(|m| m <= v) && self.max.is_none_or(|m| m >= v)
    }
}

/// `EntitySelector.Order` — `ORDER_NEAREST`/`ORDER_FURTHEST`/`ORDER_RANDOM`
/// and `ORDER_ARBITRARY` (`EntitySelectorParser`, `EntitySelector`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Order {
    Arbitrary,
    Nearest,
    Furthest,
    Random,
}

/// A context-free predicate (`EntitySelectorOptions` `addPredicate` call).
#[derive(Debug, Clone)]
enum Pred {
    /// `Entity::isAlive` — added for `@e` and `@n` (`EntitySelectorParser`).
    IsAlive,
    /// `name=` / `name=!` — `getPlainTextName()` equality.
    Name { name: String, inverted: bool },
    /// `gamemode=` — players only; a non-player never matches, inverted or not.
    Gamemode { mode: i32, inverted: bool },
    /// `team=` — `getTeam()` name; `""` is "no team".
    Team { team: String, inverted: bool },
    /// `type=<id>` — exact `EntityType` match.
    Type { ty: EntityType, inverted: bool },
    /// `type=#<tag>` — `Entity.is(TagKey)`.
    TypeTag { tag: String, inverted: bool },
    /// `tag=` — the scoreboard tags (`EntitySelectorOptions`).
    Tag { tag: String, inverted: bool },
    /// `nbt=` — `NbtUtils.compareNbt(tag, saveWithoutId, true)`.
    Nbt { expected: Tag, inverted: bool },
    /// `scores={objective=range,…}`.
    Scores(Vec<(String, Bounds<i32>)>),
    /// `advancements={id=bool | id={criterion=bool}}`.
    Advancements(Vec<(String, AdvancementExpect)>),
    /// `level=` — players only, `experienceLevel`.
    Level(Bounds<i32>),
    /// `x_rotation=` (`createRotationPredicate`, `EntitySelectorParser`).
    RotX(Bounds<f32>),
    /// `y_rotation=`.
    RotY(Bounds<f32>),
    /// `predicate=<id>` (`EntitySelectorOptions`'s `predicate` option): the
    /// datapack condition is tested with the entity as `THIS_ENTITY`/`ORIGIN`.
    Predicate { id: mc_protocol::Identifier, inverted: bool },
}

#[derive(Debug, Clone)]
enum AdvancementExpect {
    /// `id=true|false` — `AdvancementProgress.isDone()`.
    Done(bool),
    /// `id={criterion=bool,…}`.
    Criteria(Vec<(String, bool)>),
}

/// One parsed selector (`EntitySelector` with the options applied).
#[derive(Debug, Clone)]
pub struct EntitySelector {
    /// `maxResults` — `limit=` overrides the type default.
    max_results: usize,
    /// `includesEntities` — `false` for `@a`/`@p`/`@r` and player-only options.
    includes_entities: bool,
    /// `worldLimited` — `distance=`, `x`/`y`/`z`, `dx`/`dy`/`dz` search only the source's level.
    world_limited: bool,
    predicates: Vec<Pred>,
    /// `range` — `distance=`, compared on squared distances (`matchesSqr`).
    distance: Option<Bounds<f64>>,
    /// `x`/`y`/`z` overrides of the source position.
    origin: [Option<f64>; 3],
    /// The box relative to the origin (`createAabb`, or `±max` for `distance=..max`).
    aabb: Option<[f64; 6]>,
    order: Order,
    /// `@s` — the source entity itself.
    current_entity: bool,
}

/// Per-option state (`InvertableSetOptionState`, `InvertableSetOptionState`).
#[derive(Debug, Default, Clone, PartialEq)]
enum Limitation {
    #[default]
    None,
    Single,
    Multiple,
}

#[derive(Debug, Default, Clone)]
struct InvertableState {
    limitation: Limitation,
    tags: Vec<String>,
}

impl InvertableState {
    fn can_parse_positive(&self) -> bool {
        self.limitation == Limitation::None
    }
    fn can_parse_negative(&self) -> bool {
        self.limitation != Limitation::Single
    }
    fn can_parse_any(&self) -> bool {
        self.limitation != Limitation::Single
    }
    fn can_parse_element(&self, inverted: bool) -> bool {
        if inverted {
            self.can_parse_negative()
        } else {
            self.can_parse_positive()
        }
    }
    fn can_parse_tag(&self, tag: &str) -> bool {
        self.can_parse_negative() && !self.tags.iter().any(|t| t == tag)
    }
    fn mark_element(&mut self, inverted: bool) {
        self.limitation = if inverted { Limitation::Multiple } else { Limitation::Single };
    }
    fn mark_tag(&mut self, tag: &str) {
        self.limitation = Limitation::Multiple;
        self.tags.push(tag.to_string());
    }
}

/// Parser state: the `EntitySelectorParser` fields the options write to.
struct Parser<'a> {
    /// The cursor of the first option error (`parse_options`), where the reader stopped on it.
    fault: Option<usize>,
    r: Reader<'a>,
    max_results: usize,
    includes_entities: bool,
    world_limited: bool,
    distance: Option<Bounds<f64>>,
    level: Option<Bounds<i32>>,
    origin: [Option<f64>; 3],
    delta: [Option<f64>; 3],
    rot: [Option<Bounds<f32>>; 2],
    predicates: Vec<Pred>,
    order: Order,
    current_entity: bool,
    name_state: InvertableState,
    gamemode_state: InvertableState,
    team_state: InvertableState,
    type_state: InvertableState,
    limit_seen: bool,
    sort_seen: bool,
    scores_seen: bool,
    advancements_seen: bool,
    /// Set when a `type=` option fails: the parse error's context cursor is then the selector's end.
    type_error: bool,
}

/// Brigadier-style cursor over one selector token.
struct Reader<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }
    fn can_read(&self) -> bool {
        self.pos < self.s.len()
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn skip(&mut self) {
        if let Some(c) = self.peek() {
            self.pos += c.len_utf8();
        }
    }
    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.skip();
        }
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.skip();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.eat(c) {
            Ok(())
        } else {
            Err(format!("Expected '{c}'"))
        }
    }
    /// `StringReader.readUnquotedString`: `[0-9A-Za-z_\-.+]*`.
    fn read_unquoted(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+')) {
            self.skip();
        }
        self.s[start..self.pos].to_string()
    }
    /// `StringReader.readString`: a quoted string (with `\` escapes) or an unquoted one.
    fn read_string(&mut self) -> Result<String, String> {
        let Some(quote @ ('"' | '\'')) = self.peek() else { return Ok(self.read_unquoted()) };
        self.skip();
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err("Unclosed quoted string".into()),
                Some(c) if c == quote => {
                    self.skip();
                    return Ok(out);
                }
                Some('\\') => {
                    self.skip();
                    match self.peek() {
                        Some(n) if n == quote || n == '\\' => {
                            out.push(n);
                            self.skip();
                        }
                        _ => return Err("Invalid escape sequence in quoted string".into()),
                    }
                }
                Some(c) => {
                    out.push(c);
                    self.skip();
                }
            }
        }
    }
    /// The numeric token at the cursor (`[0-9.-]`). `range_aware` stops before a `..`.
    fn numeric_token(&mut self, range_aware: bool) -> &'a str {
        // A range at the cursor: `..` (both bounds open), optionally followed
        // by a number — `MinMaxBounds.fromReader` reads the `..` first and
        // never folds it into the number (`"..180"` yields no minimum).
        let s: &'a str = self.s;
        let start = self.pos;
        if range_aware && self.rest().starts_with("..") {
            return &s[start..start];
        }
        // A leading `-` only when a digit follows (`-180`, not a bare `-`).
        if self.peek() == Some('-') && self.rest().as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
            self.skip();
        }
        loop {
            match self.peek() {
                Some(c) if c.is_ascii_digit() => self.skip(),
                Some('.') => {
                    // `MinMaxBounds.isAllowedInputChar` (MinMaxBounds): a `.` ends the
                    // number only when another `.` follows.
                    if range_aware && self.rest().as_bytes().get(1) == Some(&b'.') {
                        break;
                    }
                    self.skip();
                }
                _ => break,
            }
        }
        &s[start..self.pos]
    }
    /// `StringReader.readDouble`.
    fn read_double(&mut self) -> Result<f64, String> {
        let tok = self.numeric_token(false);
        // `StringReader.readDouble`: an empty number is `parsing.double.expected`, an unparsable one `parsing.double.invalid`.
        if tok.is_empty() {
            return Err(lang_msg("parsing.double.expected", &[]));
        }
        tok.parse().map_err(|_| lang_msg("parsing.double.invalid", &[tok]))
    }
    /// `StringReader.readInt`.
    fn read_int(&mut self) -> Result<i32, String> {
        let tok = self.numeric_token(false);
        // `StringReader.readInt`: an empty number is `parsing.int.expected`, an unparsable one `parsing.int.invalid`.
        if tok.is_empty() {
            return Err(lang_msg("parsing.int.expected", &[]));
        }
        tok.parse().map_err(|_| lang_msg("parsing.int.invalid", &[tok]))
    }
    /// `Identifier.read`: `namespace:path`, `minecraft` when the namespace is absent.
    /// No identifier characters read the empty identifier `minecraft:` (26.4 `Identifier.read` accepts an
    /// empty path), so the caller's own lookup reports it — an unknown entity type, an options-end error
    /// at the following character — never `argument.id.invalid`.
    fn read_identifier(&mut self) -> Result<String, String> {
        let s: &'a str = self.s;
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.' | '/' | ':')) {
            self.skip();
        }
        let raw = &s[start..self.pos];
        if crate::parser::identifier_arg(raw, start).is_err() {
            self.pos = start;
            return Err(lang_msg("argument.id.invalid", &[]));
        }
        Ok(if raw.contains(':') { raw.to_string() } else { format!("minecraft:{raw}") })
    }
    /// `readBoolean` (`StringReader.readBoolean`): an empty word is `parsing.bool.expected`, any other
    /// word `parsing.bool.invalid` naming it.
    fn read_bool(&mut self) -> Result<bool, String> {
        let word = self.read_unquoted();
        match word.as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            "" => Err(lang_msg("parsing.bool.expected", &[])),
            other => Err(lang_msg("parsing.bool.invalid", &[other])),
        }
    }
    /// `MinMaxBounds.Bounds.fromReader`: `N`, `N..`, `..N`, `N..M`.
    fn read_bounds<T: Copy + PartialOrd>(&mut self, parse: fn(&str) -> Option<T>) -> Result<Bounds<T>, String> {
        if !self.can_read() {
            return Err(lang_msg("argument.range.empty", &[]));
        }
        let min = self.read_number(parse)?;
        let max = if self.rest().starts_with("..") {
            self.pos += 2;
            self.read_number(parse)?
        } else {
            min
        };
        if min.is_none() && max.is_none() {
            return Err(lang_msg("argument.range.empty", &[]));
        }
        if let (Some(a), Some(b)) = (min, max) {
            if a > b {
                return Err(lang_msg("argument.range.swapped", &[]));
            }
        }
        Ok(Bounds { min, max })
    }
    fn read_number<T>(&mut self, parse: fn(&str) -> Option<T>) -> Result<Option<T>, String> {
        let tok = self.numeric_token(true);
        if tok.is_empty() {
            return Ok(None);
        }
        parse(tok).map(Some).ok_or_else(|| format!("Invalid number '{tok}'"))
    }
    /// `TagParser.parseCompoundAsArgument`: the SNBT value at the cursor (the grammar stops where the
    /// value ends, so the selector's `]` stays unread), which must read as a compound. The error is the
    /// SNBT grammar's own message with the byte offset it stopped at; a non-compound value is
    /// `argument.nbt.expected.compound` ("Expected compound tag") at the value's end.
    fn read_compound(&mut self) -> Result<Compound, (String, usize)> {
        let start = self.pos;
        let (tag, used) = mc_nbt::snbt::parse_prefix(&self.s[start..])
            .map_err(|e| (e.message, start + e.pos))?;
        match tag {
            mc_nbt::Tag::Compound(compound) => {
                self.pos = start + used;
                Ok(compound)
            }
            _ => Err(("Expected compound tag".to_string(), start + used)),
        }
    }
}

/// Splits the tokens of one selector argument. The option block `[…]` may hold spaces, so
/// the tokens run through the `]` that closes it (quote-aware). A selector without `[` and a
/// non-selector token are one token.
pub fn token_count(tokens: &[&str]) -> usize {
    let Some(first) = tokens.first() else { return 0 };
    if !first.starts_with('@') {
        return 1;
    }
    let (mut depth, mut quote, mut esc) = (0i32, None::<char>, false);
    for (i, tok) in tokens.iter().enumerate() {
        for c in tok.chars() {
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
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return i + 1;
                    }
                }
                _ => {}
            }
        }
        if depth == 0 {
            return i + 1;
        }
    }
    // Unclosed block: take everything so `parse` reports the missing `]`.
    tokens.len()
}

/// The first malformed selector in `text` (a `minecraft:message` argument's body) as
/// `(message, byte offset)`, or `None` when every selector in it reads.
/// `MessageArgument` treats an `@` that does not open a selector variable
/// (`@x`, a trailing `@`) as literal text, but once a variable char
/// (`a e n p r s`) follows, the selector is parsed for real and its error
/// (`@e[`, `@a[limit=0]`, `@e[type=nope]`) is the argument's parse error.
pub fn message_error(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' && matches!(bytes.get(i + 1), Some(b'a' | b'e' | b'n' | b'p' | b'r' | b's')) {
            match EntitySelector::parse_at_len(&text[i..]) {
                Ok((_, used)) => {
                    i += used.max(1);
                    continue;
                }
                Err((message, at)) => return Some((message, i + at)),
            }
        }
        i += 1;
    }
    None
}

/// Vanilla gamemode names (`GameType.CODEC`).
fn gamemode_by_name(name: &str) -> Option<i32> {
    match name {
        "survival" => Some(beichen_player::GAMEMODE_SURVIVAL),
        "creative" => Some(beichen_player::GAMEMODE_CREATIVE),
        "adventure" => Some(beichen_player::GAMEMODE_ADVENTURE),
        "spectator" => Some(beichen_player::GAMEMODE_SPECTATOR),
        _ => None,
    }
}

fn parse_f64(s: &str) -> Option<f64> {
    s.parse().ok()
}
fn parse_f32(s: &str) -> Option<f32> {
    s.parse().ok()
}
fn parse_i32(s: &str) -> Option<i32> {
    s.parse().ok()
}

impl<'a> Parser<'a> {
    fn new(tok: &'a str) -> Self {
        Self {
            r: Reader { s: tok, pos: 0 },
            max_results: INFINITE,
            includes_entities: true,
            world_limited: false,
            distance: None,
            level: None,
            origin: [None; 3],
            delta: [None; 3],
            rot: [None, None],
            predicates: Vec::new(),
            order: Order::Arbitrary,
            current_entity: false,
            name_state: InvertableState::default(),
            gamemode_state: InvertableState::default(),
            team_state: InvertableState::default(),
            type_state: InvertableState::default(),
            limit_seen: false,
            sort_seen: false,
            scores_seen: false,
            advancements_seen: false,
            fault: None,
            type_error: false,
        }
    }

    /// `EntitySelectorParser.parseSelector`.
    fn parse_selector(&mut self) -> Result<(), String> {
        if !self.r.eat('@') {
            return Err("Expected '@'".into());
        }
        let Some(kind) = self.r.peek() else {
            return Err(lang_msg("argument.entity.selector.missing", &[]));
        };
        // An unknown type's error sits on the type character itself (`rollbackAndThrow` at the
        // cursor the type was read from), not past it.
        let kind_at = self.r.pos;
        self.r.skip();
        match kind {
            'a' => {
                self.max_results = INFINITE;
                self.includes_entities = false;
                self.order = Order::Arbitrary;
            }
            'e' => {
                self.max_results = INFINITE;
                self.includes_entities = true;
                self.order = Order::Arbitrary;
            }
            'n' => {
                self.max_results = 1;
                self.includes_entities = true;
                self.order = Order::Nearest;
            }
            'p' => {
                self.max_results = 1;
                self.includes_entities = false;
                self.order = Order::Nearest;
            }
            'r' => {
                self.max_results = 1;
                self.includes_entities = false;
                self.order = Order::Random;
            }
            's' => {
                self.max_results = 1;
                self.includes_entities = true;
                self.current_entity = true;
            }
            other => {
                self.fault.get_or_insert(kind_at);
                return Err(lang_msg("argument.entity.selector.unknown", &[&format!("@{other}")]));
            }
        }
        // `EntitySelectorParser`: `e` and `n` yield true → `Entity::isAlive`.
        if matches!(kind, 'e' | 'n') {
            self.predicates.push(Pred::IsAlive);
        }
        if self.r.eat('[') {
            self.parse_options()?;
        }
        Ok(())
    }

    /// `EntitySelectorParser.parseOptions`.
    fn parse_options(&mut self) -> Result<(), String> {
        self.r.skip_ws();
        while self.r.can_read() && self.r.peek() != Some(']') {
            self.r.skip_ws();
            let key_at = self.r.pos;
            let key = self.r.read_string()?;
            // `EntitySelectorParser.parseOptions` reads the key, then demands `=` before it
            // looks the key up: `@e[ x` is "Expected value for option 'x'", not "unknown
            // option", even though `x` alone is a key. `rollbackAndThrow(parser, start, …)`
            // (`EntitySelectorOptions`) and `setCursor(start)` before
            // `ERROR_EXPECTED_OPTION_VALUE` (`EntitySelectorParser`): an option-key error sits at the key.
            self.r.skip_ws();
            if !self.r.eat('=') {
                self.fault.get_or_insert(key_at);
                // An empty key (`@e[,]`): dispatching it fails as an unknown option before
                // any `=` is demanded, unlike a named key (`@e[team]`, `@e[ x`).
                return Err(if key.is_empty() {
                    lang_msg("argument.entity.options.unknown", &[&key])
                } else {
                    lang_msg("argument.entity.options.valueless", &[&key])
                });
            }
            if !self.can_use(&key) {
                self.fault.get_or_insert(key_at);
                return Err(if is_known_option(&key) {
                    lang_msg("argument.entity.options.inapplicable", &[&key])
                } else {
                    lang_msg("argument.entity.options.unknown", &[&key])
                });
            }
            self.r.skip_ws();
            let value_at = self.r.pos;
            if let Err(message) = self.option(&key) {
                // An option's own error sits at the value it read (`EntitySelectorOptions`, `limit` and `x` alike), not past it.
                self.fault.get_or_insert(value_at);
                self.type_error |= key == "type";
                return Err(message);
            }
            self.r.skip_ws();
            if let Some(c) = self.r.peek() {
                if c != ',' {
                    if c != ']' {
                        return Err(lang_msg("argument.entity.options.unterminated", &[]));
                    }
                    break;
                }
                self.r.skip();
            }
        }
        if self.r.can_read() {
            self.r.skip();
            Ok(())
        } else {
            Err(lang_msg("argument.entity.options.unterminated", &[]))
        }
    }

    /// The `canUse` predicates of `EntitySelectorOptions.register` (`EntitySelectorOptions`).
    fn can_use(&self, key: &str) -> bool {
        match key {
            "name" => self.name_state.can_parse_any(),
            "distance" => self.distance.is_none(),
            "level" => self.level.is_none(),
            "x" => self.origin[0].is_none(),
            "y" => self.origin[1].is_none(),
            "z" => self.origin[2].is_none(),
            "dx" => self.delta[0].is_none(),
            "dy" => self.delta[1].is_none(),
            "dz" => self.delta[2].is_none(),
            "x_rotation" => self.rot[0].is_none(),
            "y_rotation" => self.rot[1].is_none(),
            "limit" => !self.current_entity && !self.limit_seen,
            "sort" => !self.current_entity && !self.sort_seen,
            "gamemode" => self.gamemode_state.can_parse_any(),
            "team" => self.team_state.can_parse_any(),
            "type" => self.type_state.can_parse_any(),
            "scores" => !self.scores_seen,
            "advancements" => !self.advancements_seen,
            "tag" | "nbt" | "predicate" => true,
            _ => false,
        }
    }

    /// `shouldInvertValue`: an optional `!` before the value.
    fn invert(&mut self) -> bool {
        self.r.skip_ws();
        if self.r.eat('!') {
            self.r.skip_ws();
            true
        } else {
            false
        }
    }

    /// The modifier of one option (`EntitySelectorOptions`).
    fn option(&mut self, key: &str) -> Result<(), String> {
        match key {
            "name" => {
                let inverted = self.invert();
                let name = match self.r.read_string() {
                    Ok(name) => name,
                    Err(message) => {
                        // The string reader's own error (an unclosed quote) sits where it stopped.
                        self.fault.get_or_insert(self.r.pos);
                        return Err(message);
                    }
                };
                if !self.name_state.can_parse_element(inverted) {
                    return Err(lang_msg("argument.entity.options.inapplicable", &[key]));
                }
                self.name_state.mark_element(inverted);
                self.predicates.push(Pred::Name { name, inverted });
            }
            "distance" => {
                let b = self.r.read_bounds(parse_f64)?;
                if negative(b.min) || negative(b.max) {
                    return Err(lang_msg("argument.entity.options.distance.negative", &[]));
                }
                self.distance = Some(b);
                self.world_limited = true;
            }
            "level" => {
                let b = self.r.read_bounds(parse_i32)?;
                if negative(b.min) || negative(b.max) {
                    return Err(lang_msg("argument.entity.options.level.negative", &[]));
                }
                self.level = Some(b);
                self.includes_entities = false;
            }
            "x" | "y" | "z" => {
                let v = self.r.read_double()?;
                self.origin[axis(key)] = Some(v);
                self.world_limited = true;
            }
            "dx" | "dy" | "dz" => {
                let v = self.r.read_double()?;
                self.delta[axis(&key[1..])] = Some(v);
                self.world_limited = true;
            }
            "x_rotation" | "y_rotation" => {
                // `MinMaxBounds.FloatDegrees.fromReader`: no swapped check.
                let b = self.read_float_bounds()?;
                self.rot[usize::from(key == "y_rotation")] = Some(b);
            }
            "limit" => {
                let count = self.r.read_int()?;
                if count < 1 {
                    return Err(lang_msg("argument.entity.options.limit.toosmall", &[]));
                }
                self.max_results = count as usize;
                self.limit_seen = true;
            }
            "sort" => {
                let name = self.r.read_unquoted();
                self.order = match name.as_str() {
                    "nearest" => Order::Nearest,
                    "furthest" => Order::Furthest,
                    "random" => Order::Random,
                    "arbitrary" => Order::Arbitrary,
                    _ => return Err(lang_msg("argument.entity.options.sort.irreversible", &[&name])),
                };
                self.sort_seen = true;
            }
            "gamemode" => {
                let inverted = self.invert();
                if !self.gamemode_state.can_parse_element(inverted) {
                    return Err(lang_msg("argument.entity.options.inapplicable", &[key]));
                }
                let name = self.r.read_unquoted();
                let Some(mode) = gamemode_by_name(&name) else {
                    return Err(lang_msg("argument.entity.options.mode.invalid", &[&name]));
                };
                self.includes_entities = false;
                self.predicates.push(Pred::Gamemode { mode, inverted });
                self.gamemode_state.mark_element(inverted);
            }
            "team" => {
                let inverted = self.invert();
                if !self.team_state.can_parse_element(inverted) {
                    return Err(lang_msg("argument.entity.options.inapplicable", &[key]));
                }
                let team = self.r.read_unquoted();
                self.predicates.push(Pred::Team { team, inverted });
                self.team_state.mark_element(inverted);
            }
            "type" => self.type_option()?,
            "tag" => {
                let inverted = self.invert();
                let tag = self.r.read_unquoted();
                self.predicates.push(Pred::Tag { tag, inverted });
            }
            "nbt" => {
                let inverted = self.invert();
                let expected = match self.r.read_compound() {
                    Ok(compound) => compound,
                    Err((message, at)) => {
                        self.fault.get_or_insert(at);
                        return Err(message);
                    }
                };
                self.predicates.push(Pred::Nbt { expected: Tag::Compound(expected), inverted });
            }
            "scores" => self.scores_option()?,
            "advancements" => self.advancements_option()?,
            "predicate" => {
                let inverted = self.invert();
                let raw = self.r.read_identifier()?;
                let id = match raw.split_once(':') {
                    Some((ns, path)) => mc_protocol::Identifier::new(ns, path),
                    None => mc_protocol::Identifier::vanilla(raw),
                };
                self.predicates.push(Pred::Predicate { id, inverted });
            }
            other => return Err(lang_msg("argument.entity.options.unknown", &[other])),
        }
        Ok(())
    }

    /// `x_rotation`/`y_rotation`: `MinMaxBounds.FloatDegrees.fromReader`.
    fn read_float_bounds(&mut self) -> Result<Bounds<f32>, String> {
        self.r.read_bounds(parse_f32)
    }

    /// `type=` (`EntitySelectorOptions`).
    fn type_option(&mut self) -> Result<(), String> {
        let inverted = self.invert();
        self.r.skip_ws();
        if self.r.eat('#') {
            self.r.skip_ws();
            if !self.type_state.can_parse_negative() {
                return Err(lang_msg("argument.entity.options.inapplicable", &["type"]));
            }
            let tag = self.r.read_identifier()?;
            if !self.type_state.can_parse_tag(&tag) {
                return Err(lang_msg("argument.entity.options.inapplicable", &["type"]));
            }
            self.predicates.push(Pred::TypeTag { tag: tag.clone(), inverted });
            self.type_state.mark_tag(&tag);
        } else {
            if !self.type_state.can_parse_element(inverted) {
                return Err(lang_msg("argument.entity.options.inapplicable", &["type"]));
            }
            let id = self.r.read_identifier()?;
            let Some(ty) = EntityType::from_name(&id) else {
                return Err(lang_msg("argument.entity.options.type.invalid", &[&id]));
            };
            if ty.name() == "minecraft:player" && !inverted {
                self.includes_entities = false;
            }
            self.predicates.push(Pred::Type { ty, inverted });
            self.type_state.mark_element(inverted);
        }
        Ok(())
    }

    /// `scores={objective=range,…}` (`EntitySelectorOptions`).
    fn scores_option(&mut self) -> Result<(), String> {
        self.r.expect('{')?;
        self.r.skip_ws();
        let mut expected = Vec::new();
        while self.r.can_read() && self.r.peek() != Some('}') {
            self.r.skip_ws();
            let name = self.r.read_unquoted();
            self.r.skip_ws();
            // A missing `=` sits where the reader stopped (after the name), not at the `{`.
            self.fault = Some(self.r.pos);
            self.r.expect('=')?;
            self.fault = None;
            self.r.skip_ws();
            // `Bounds.fromReader` resets its cursor to the bounds' start, so a bad range sits
            // where its value was expected, not where the option value began.
            let bounds_at = self.r.pos;
            let bounds = match self.r.read_bounds(parse_i32) {
                Ok(bounds) => bounds,
                Err(message) => {
                    self.fault.get_or_insert(bounds_at);
                    return Err(message);
                }
            };
            expected.push((name, bounds));
            self.r.skip_ws();
            self.r.eat(',');
        }
        // A missing `}` sits where the reader stopped, not at the `{`.
        self.fault = Some(self.r.pos);
        self.r.expect('}')?;
        self.fault = None;
        if !expected.is_empty() {
            self.predicates.push(Pred::Scores(expected));
        }
        self.scores_seen = true;
        Ok(())
    }

    /// `advancements={…}` (`EntitySelectorOptions`).
    fn advancements_option(&mut self) -> Result<(), String> {
        self.r.expect('{')?;
        self.r.skip_ws();
        let mut expected = Vec::new();
        while self.r.can_read() && self.r.peek() != Some('}') {
            self.r.skip_ws();
            let id = self.r.read_identifier()?;
            self.r.skip_ws();
            // A missing `=` sits where the reader stopped; a bad boolean value sits at the
            // value itself (just past the `=`), per `rollbackAndThrow` over `readBoolean`.
            let eq_at = self.r.pos;
            self.fault.get_or_insert(eq_at);
            self.r.expect('=')?;
            self.r.skip_ws();
            if self.r.peek() == Some('{') {
                self.r.skip();
                self.r.skip_ws();
                let mut criteria = Vec::new();
                while self.r.can_read() && self.r.peek() != Some('}') {
                    self.r.skip_ws();
                    let criterion = self.r.read_unquoted();
                    self.r.skip_ws();
                    self.fault = Some(self.r.pos);
                    self.r.expect('=')?;
                    self.r.skip_ws();
                    self.fault = Some(self.r.pos);
                    let value = self.r.read_bool()?;
                    criteria.push((criterion, value));
                    self.fault = None;
                    self.r.skip_ws();
                    self.r.eat(',');
                }
                self.r.skip_ws();
                self.r.expect('}')?;
                self.r.skip_ws();
                expected.push((id, AdvancementExpect::Criteria(criteria)));
            } else {
                self.fault = Some(self.r.pos);
                let value = self.r.read_bool()?;
                expected.push((id, AdvancementExpect::Done(value)));
            }
            self.fault = None;
            self.r.skip_ws();
            self.r.eat(',');
        }
        self.r.expect('}')?;
        if !expected.is_empty() {
            self.predicates.push(Pred::Advancements(expected));
            self.includes_entities = false;
        }
        self.advancements_seen = true;
        Ok(())
    }

    /// `EntitySelectorParser.getSelector` + `finalizePredicates`.
    fn finish(mut self) -> EntitySelector {
        if let Some(b) = self.rot[0] {
            self.predicates.push(Pred::RotX(b));
        }
        if let Some(b) = self.rot[1] {
            self.predicates.push(Pred::RotY(b));
        }
        if let Some(b) = self.level {
            self.predicates.push(Pred::Level(b));
        }
        let aabb = if self.delta.iter().any(Option::is_some) {
            let [x, y, z] = self.delta.map(|d| d.unwrap_or(0.0));
            Some(create_aabb(x, y, z))
        } else {
            None
        };
        EntitySelector {
            max_results: self.max_results,
            includes_entities: self.includes_entities,
            world_limited: self.world_limited,
            predicates: self.predicates,
            distance: self.distance,
            origin: self.origin,
            aabb,
            order: self.order,
            current_entity: self.current_entity,
        }
    }
}

fn negative<T: Copy + PartialOrd + Default>(v: Option<T>) -> bool {
    v.is_some_and(|v| v < T::default())
}

/// `EntitySelectorParser.createAabb`.
fn create_aabb(x: f64, y: f64, z: f64) -> [f64; 6] {
    let lo = |v: f64| if v < 0.0 { v } else { 0.0 };
    let hi = |v: f64| (if v < 0.0 { 0.0 } else { v }) + 1.0;
    [lo(x), lo(y), lo(z), hi(x), hi(y), hi(z)]
}

fn axis(key: &str) -> usize {
    match key {
        "x" => 0,
        "y" => 1,
        _ => 2,
    }
}

/// The option names `EntitySelectorOptions` registers (to tell "inapplicable" from "unknown").
fn is_known_option(key: &str) -> bool {
    matches!(
        key,
        "name"
            | "distance"
            | "level"
            | "x"
            | "y"
            | "z"
            | "dx"
            | "dy"
            | "dz"
            | "x_rotation"
            | "y_rotation"
            | "limit"
            | "sort"
            | "gamemode"
            | "team"
            | "type"
            | "tag"
            | "nbt"
            | "scores"
            | "advancements"
            | "predicate"
    )
}

/// One candidate entity: a player (`server.players`) or a store entity.
#[derive(Clone, Copy)]
enum Target<'a> {
    Player(i32, &'a beichen_player::Player),
    Mob(&'a NonPlayerEntity),
}

impl Target<'_> {
    fn is_player(&self) -> bool {
        matches!(self, Target::Player(..))
    }
    fn level(&self) -> LevelId {
        match self {
            Target::Player(_, p) => p.level,
            Target::Mob(e) => e.level,
        }
    }
    /// `Entity.getType()`.
    fn entity_type(&self) -> EntityType {
        let name = match self {
            Target::Player(..) => "minecraft:player",
            Target::Mob(e) => e.kind.type_name(),
        };
        EntityType::from_name(name).expect("every port entity kind is a registry type")
    }
    /// `Entity.position()` — the feet.
    fn feet(&self) -> [f64; 3] {
        match self {
            Target::Player(_, p) => [p.pos.x, p.pos.y, p.pos.z],
            Target::Mob(e) => {
                let f = e.feet_pos();
                [f.x, f.y, f.z]
            }
        }
    }
    /// The half extents of `Entity.getBoundingBox()` (`x`/`z` half width, `y` half height).
    fn half_extents(&self) -> [f64; 3] {
        let name = match self {
            Target::Player(..) => "minecraft:player",
            Target::Mob(e) => e.kind.type_name(),
        };
        let h = mc_physics::Kinematics::default_half_extents(name);
        [h.x, h.y, h.z]
    }
    /// `Entity.isAlive()`: not removed and, for living entities, health > 0.
    fn alive(&self) -> bool {
        match self {
            Target::Player(_, p) => !p.dead,
            Target::Mob(e) => {
                !e.removed && !matches!(&e.data, EntData::Mob(mob) if mob.living.dead)
            }
        }
    }
    /// `Entity.getScoreboardName()`: the player name, or the entity UUID.
    fn holder(&self) -> String {
        match self {
            Target::Player(_, p) => p.identity.name.clone(),
            Target::Mob(e) => e.uuid.to_string(),
        }
    }
    /// `Entity.entityTags()` (`Entity`): player data `Tags` or a mob's own list.
    fn tags(&self) -> &[String] {
        match self {
            Target::Player(_, p) => &p.tags,
            Target::Mob(e) => &e.tags,
        }
    }
    fn rotation(&self) -> (f32, f32) {
        match self {
            Target::Player(_, p) => (p.y_rot, p.x_rot),
            Target::Mob(e) => (e.y_rot, e.x_rot),
        }
    }
}

/// `Mth.wrapDegrees(float)` (`Mth`): into `[-180, 180)`.
fn wrap_degrees(angle: f32) -> f32 {
    let mut n = angle % 360.0;
    if n >= 180.0 {
        n -= 360.0;
    }
    if n < -180.0 {
        n += 360.0;
    }
    n
}

/// `createRotationPredicate` (`EntitySelectorParser`).
fn rotation_matches(b: Bounds<f32>, rotation: f32) -> bool {
    let min = wrap_degrees(b.min.unwrap_or(0.0));
    let max = wrap_degrees(b.max.unwrap_or(359.0));
    let r = wrap_degrees(rotation);
    if min > max {
        r >= min || r <= max
    } else {
        r >= min && r <= max
    }
}

impl EntitySelector {
    /// True when the token is a selector (`@e`, `@a`, `@p`, `@r`, `@s`, `@n`) rather than a name.
    pub fn is_selector(tok: &str) -> bool {
        tok.starts_with('@')
    }

    /// [`EntitySelector::parse`] with the byte offset in `tok` where the parser stopped on its error (the reader's
    /// cursor, `EntitySelectorParser.parse`): the option's value for an option error, else the reader's end.
    pub fn parse_at(tok: &str) -> Result<Self, (String, usize)> {
        let mut p = Parser::new(tok);
        if let Err(message) = p.parse_selector() {
            return Err((message, p.fault.unwrap_or(p.r.pos)));
        }
        if p.r.can_read() {
            return Err((lang_msg("command.expected.separator", &[]), p.r.pos));
        }
        Ok(p.finish())
    }

    /// [`EntitySelector::parse_at`] without the trailing-data error: the selector and the byte
    /// offset it consumed, so a caller whose own checks run between the selector's parse and the
    /// dispatcher's separator check (the players-only / single-target guards of `EntityArgument`)
    /// can order its errors as vanilla does.
    pub fn parse_at_len(tok: &str) -> Result<(Self, usize), (String, usize)> {
        let mut p = Parser::new(tok);
        if let Err(message) = p.parse_selector() {
            return Err((message, p.fault.unwrap_or(p.r.pos)));
        }
        let used = p.r.pos;
        Ok((p.finish(), used))
    }

    /// `EntitySelectorParser.parse` for the runtime resolvers: on a parse error it also returns the
    /// selector offset the context cursor should point at. An unknown `type=` renders its context
    /// after the whole selector (`/kill @e[type=minecraft:nope]<--[HERE]`, oracle), every other error
    /// where the reader stopped.
    pub fn parse_for_command(tok: &str) -> Result<Self, (String, Option<usize>)> {
        let mut p = Parser::new(tok);
        p.parse_selector().map_err(|e| {
            let cursor = if p.type_error { tok.len() } else { p.r.pos };
            (e, Some(cursor.min(tok.len())))
        })?;
        if p.r.can_read() {
            return Err((format!("Unexpected text after selector '{tok}'"), Some(p.r.pos)));
        }
        Ok(p.finish())
    }

    /// Parses `@<type>[<options>]` (`EntitySelectorParser.parse`) — the message only; [`parse_at`] adds the
    /// parser's cursor, and callers that render a `<--[HERE]` context line at run time use [`parse_for_command`].
    pub fn parse(tok: &str) -> Result<Self, String> {
        Self::parse_at(tok).map_err(|(message, _)| message)
    }

    /// `EntitySelector.getMaxResults()`: `1` for a single-target selector.
    pub fn max_results(&self) -> usize {
        self.max_results
    }

    /// `EntitySelector.includesEntities()`: false for `@a`/`@p`/`@r` and the player-only options.
    pub fn includes_entities(&self) -> bool {
        self.includes_entities
    }

    /// `EntitySelector.isSelfSelector()`: `@s`.
    pub fn is_self_selector(&self) -> bool {
        self.current_entity
    }

    /// `EntitySelector.findEntities` for a command source (`CommandCtx`).
    pub fn resolve(&self, ctx: &CommandCtx) -> Result<Vec<SelectedEntity>, String> {
        self.resolve_from(&*ctx.server, &ctx.selector_source())
    }

    /// `EntitySelector.findEntities` (`EntitySelector`): the
    /// candidates that pass every predicate, sorted by `order`, cut to `max_results`.
    /// Players are included when `includes_entities` is false (`findPlayers`).
    pub fn resolve_from(&self, server: &dyn CommandHost, src: &SelectorSource) -> Result<Vec<SelectedEntity>, String> {
        // `EntitySelector.checkPermissions` (`EntitySelector`): every selector is `usesSelector`
        // (`EntitySelectorParser.parse` reads the `@`), so a source without the permission is refused before any lookup.
        if !src.selectors {
            return Err(lang_msg("argument.entity.selector.not_allowed", &[]));
        }
        let source_pos = src.pos;
        let origin = [
            self.origin[0].unwrap_or(source_pos.0),
            self.origin[1].unwrap_or(source_pos.1),
            self.origin[2].unwrap_or(source_pos.2),
        ];
        let abs_box = self.aabb.map(|b| {
            [origin[0] + b[0], origin[1] + b[1], origin[2] + b[2], origin[0] + b[3], origin[1] + b[4], origin[2] + b[5]]
        });

        if self.current_entity {
            let Some(eid) = src.entity else { return Ok(Vec::new()) };
            let Some(t) = find_target(server, eid) else { return Ok(Vec::new()) };
            if !self.includes_entities && !t.is_player() {
                return Ok(Vec::new());
            }
            if self.world_limited && t.level() != src.level {
                return Ok(Vec::new());
            }
            return Ok(if self.accepts(server, &t, origin, abs_box)? {
                vec![SelectedEntity { id: eid, is_player: t.is_player() }]
            } else {
                Vec::new()
            });
        }

        let source_level = src.level;
        let levels: Vec<LevelId> = if self.world_limited {
            vec![source_level]
        } else {
            (0..server.worlds().levels.len()).map(|i| LevelId(i as u8)).collect()
        };

        let mut out: Vec<(SelectedEntity, f64)> = Vec::new();
        if self.includes_entities {
            for lid in &levels {
                for e in server.level(*lid).entities.iter() {
                    if e.removed || e.level != *lid {
                        continue;
                    }
                    let t = Target::Mob(e);
                    if self.accepts(server, &t, origin, abs_box)? {
                        out.push((SelectedEntity { id: e.eid, is_player: false }, dist2(t.feet(), origin)));
                    }
                }
            }
        }
        for (eid, p) in server.players().players.iter() {
            if self.world_limited && p.level != source_level {
                continue;
            }
            let t = Target::Player(*eid, p);
            if self.accepts(server, &t, origin, abs_box)? {
                out.push((SelectedEntity { id: *eid, is_player: true }, dist2(t.feet(), origin)));
            }
        }

        match self.order {
            Order::Arbitrary => {}
            Order::Nearest => out.sort_by(|a, b| a.1.total_cmp(&b.1)),
            Order::Furthest => out.sort_by(|a, b| b.1.total_cmp(&a.1)),
            Order::Random => out.shuffle(&mut rand::rng()),
        }
        out.truncate(self.max_results);
        Ok(out.into_iter().map(|(e, _)| e).collect())
    }

    /// `EntitySelector.getPredicate`: the box, the distance range and every option predicate.
    fn accepts(&self, server: &dyn CommandHost, t: &Target, origin: [f64; 3], abs_box: Option<[f64; 6]>) -> Result<bool, String> {
        if let Some(b) = abs_box {
            // `AABB.intersects(Entity.getBoundingBox())`: strict overlap on every axis.
            let feet = t.feet();
            let h = t.half_extents();
            let (lo, hi) = ([feet[0] - h[0], feet[1], feet[2] - h[2]], [feet[0] + h[0], feet[1] + 2.0 * h[1], feet[2] + h[2]]);
            let overlaps = lo[0] < b[3] && hi[0] > b[0] && lo[1] < b[4] && hi[1] > b[1] && lo[2] < b[5] && hi[2] > b[2];
            if !overlaps {
                return Ok(false);
            }
        }
        if let Some(d) = self.distance {
            // `range.matchesSqr(distanceToSqr(pos))` — the bounds are squared (`MinMaxBounds.Doubles.boundsSqr`).
            let d2 = dist2(t.feet(), origin);
            let min2 = d.min.map(|m| m * m);
            let max2 = d.max.map(|m| m * m);
            if min2.is_some_and(|m| m > d2) || max2.is_some_and(|m| m < d2) {
                return Ok(false);
            }
        }
        let mut cached_nbt = None;
        for p in &self.predicates {
            if !p.test(server, t, &mut cached_nbt)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn dist2(p: [f64; 3], o: [f64; 3]) -> f64 {
    let (dx, dy, dz) = (p[0] - o[0], p[1] - o[1], p[2] - o[2]);
    dx * dx + dy * dy + dz * dz
}

/// The entity behind an eid: a player, else a store entity in any level.
fn find_target(server: &dyn CommandHost, eid: i32) -> Option<Target<'_>> {
    if let Some(p) = server.players().players.get(&eid) {
        return Some(Target::Player(eid, p));
    }
    server.entity_of(eid).map(Target::Mob)
}

impl Pred {
    fn test(
        &self,
        server: &dyn CommandHost,
        t: &Target,
        cached_nbt: &mut Option<Tag>,
    ) -> Result<bool, String> {
        Ok(match self {
            Pred::IsAlive => t.alive(),
            Pred::Name { name, inverted } => {
                let plain = match t {
                    Target::Player(_, p) => p.identity.name.clone(),
                    Target::Mob(e) => entity_display_name(server, e.eid).to_plain(),
                };
                (plain == *name) != *inverted
            }
            Pred::Gamemode { mode, inverted } => match t {
                Target::Player(_, p) => (p.gamemode == *mode) != *inverted,
                Target::Mob(_) => false,
            },
            Pred::Team { team, inverted } => {
                let current = server.players().scoreboard.team_of(&t.holder()).map_or("", |(name, _)| name);
                (current == team.as_str()) != *inverted
            }
            Pred::Type { ty, inverted } => (t.entity_type() == *ty) != *inverted,
            Pred::TypeTag { tag, inverted } => {
                mc_data::tags::contains("minecraft:entity_type", tag, t.entity_type().0) != *inverted
            }
            Pred::Tag { tag, inverted } => {
                let tags = t.tags();
                let is = if tag.is_empty() { tags.is_empty() } else { tags.iter().any(|x| x == tag) };
                is != *inverted
            }
            Pred::Nbt { expected, inverted } => {
                let actual = cached_nbt.get_or_insert_with(|| Tag::Compound(match t {
                    Target::Mob(e) => {
                        let mut c = beichen_player::entity::nbt::entity_to_nbt(e);
                        c.remove("id");
                        c
                    }
                    Target::Player(eid, _) => crate::data_cmds::player_data(server, *eid),
                }));
                mc_nbt::compare::compare_nbt(expected, Some(actual)) != *inverted
            }
            Pred::Scores(expected) => {
                let holder = t.holder();
                expected.iter().all(|(objective, bounds)| {
                    server.players().scoreboard.objective(objective).is_some()
                        && server
                            .players().scoreboard
                            .score(&holder, objective)
                            .is_some_and(|score| bounds.matches(score.value))
                })
            }
            Pred::Advancements(expected) => match t {
                Target::Player(eid, _) => {
                    let state = server.advancement_state_of(*eid);
                    let tree = beichen_state::advancements::tree();
                    expected.iter().all(|(id, check)| {
                        let Some(idx) = tree.index_of(id) else { return false };
                        let progress = state.and_then(|s| s.progress(id));
                        match check {
                            AdvancementExpect::Done(want) => {
                                state.is_some_and(|s| s.is_done(&tree, idx)) == *want
                            }
                            AdvancementExpect::Criteria(criteria) => criteria.iter().all(|(name, want)| {
                                progress
                                    .and_then(|p| p.criterion(name))
                                    .is_some_and(|c| c.obtained.is_some() == *want)
                            }),
                        }
                    })
                }
                Target::Mob(_) => false,
            },
            Pred::Level(bounds) => match t {
                Target::Player(_, p) => bounds.matches(p.xp_level),
                Target::Mob(_) => false,
            },
            Pred::RotX(b) => rotation_matches(*b, t.rotation().1),
            Pred::RotY(b) => rotation_matches(*b, t.rotation().0),
            Pred::Predicate { id, inverted } => {
                let Some(condition) = server.core().predicates.resolve(id) else { return Ok(false) };
                let matches = predicate_matches(server, t, condition);
                matches != *inverted
            }
        })
    }
}


/// `minecraft:predicate` selector option: `LootContextParamSets.SELECTOR` with
/// `THIS_ENTITY` and `ORIGIN` set, then `condition.test(context)`.
fn predicate_matches(server: &dyn CommandHost, t: &Target<'_>, condition: &mc_loot::LootCondition) -> bool {
    match t {
        Target::Player(eid, _) => server.test_selector_predicate_player(*eid, condition),
        Target::Mob(e) => {
            let info = mc_loot::EntityInfo {
                type_name: Some(e.kind.type_name()),
                is_living: matches!(e.data, EntData::Mob(_)),
                pos: Some([e.pos.x, e.pos.y, e.pos.z]),
                ..Default::default()
            };
            let holder = e.uuid.to_string();
            let score_fn = |target: mc_loot::EntityTarget, obj: &str| match target {
                mc_loot::EntityTarget::This => server
                    .players()
                    .scoreboard
                    .score(&holder, obj)
                    .map(|s| s.value),
                _ => None,
            };
            let level = server.entity_level(e.eid);
            let ctx = mc_loot::LootContext {
                this_entity: Some(&info),
                origin: info.pos,
                predicates: Some(&server.core().predicates),
                raining: Some(server.core().weather_rain),
                thundering: Some(server.core().weather_thunder),
                day_time: Some(server.level(level).world.level_dat.time_of_day),
                entity_score: Some(&score_fn),
                ..Default::default()
            };
            let mut rng = server.game_rng();
            mc_loot::conditions_match(std::slice::from_ref(condition), &ctx, &mut rng)
        }
    }
}

/// `ExecuteCommand.checkCustomPredicate` (ExecuteCommand): the condition, tested in the command's loot
/// context (`LootContextParamSets.COMMAND`). ORIGIN is the source position, and THIS_ENTITY is the source entity when it
/// has one: a player's login-time subject (as `predicate=` uses), or a non-player's type, living flag and position.
pub(crate) fn command_predicate_holds(
    server: &dyn CommandHost,
    condition: &mc_loot::LootCondition,
    origin: [f64; 3],
    entity: Option<i32>,
) -> bool {
    server.test_command_predicate(condition, origin, entity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_harness_selector() {
        let s = EntitySelector::parse(
            "@e[type=minecraft:zombie,x=3.50,y=201.00,z=0.50,distance=..6,limit=1]",
        )
        .unwrap();
        assert_eq!(s.max_results, 1);
        assert!(s.includes_entities);
        assert_eq!(s.origin, [Some(3.5), Some(201.0), Some(0.5)]);
        assert_eq!(s.distance, Some(Bounds { min: None, max: Some(6.0) }));
        assert!(s.world_limited);
        assert!(matches!(s.predicates[0], Pred::IsAlive));
    }

    #[test]
    fn unknown_predicate_id_parses_and_selects_nothing_malformed_id_errors() {
        // `Identifier.read` accepts any valid id, and the option returns false for a predicate
        // that is not registered (EntitySelectorOptions, "predicate"): not a parse error.
        assert!(EntitySelector::parse("@e[predicate=minecraft:x]").is_ok());
        // The uppercase B ends the path; a second colon invalidates the ID itself.
        let err = EntitySelector::parse("@e[predicate=minecraft:Bad]").unwrap_err();
        assert_eq!(err, "Expected end of options");
        let err = EntitySelector::parse("@e[predicate=minecraft:a:b]").unwrap_err();
        assert_eq!(err, "Invalid ID");
    }

    #[test]
    fn unknown_option_errors() {
        let err = EntitySelector::parse("@e[bogus=1]").unwrap_err();
        assert!(err.contains("bogus"), "{err}");
        // No `=`: the valueless error wins over the unknown-option one (`@e[ x` in a message).
        let (err, at) = EntitySelector::parse_at("@e[ bogus").unwrap_err();
        assert!(err.contains("Expected value for option 'bogus'"), "{err}");
        assert_eq!(at, 4);
    }

    #[test]
    fn message_error_scans_only_real_selector_variables() {
        // Unknown variables and a bare `@` are literal message text.
        assert_eq!(message_error("hi @x there @"), None);
        assert_eq!(message_error("@a hello @p"), None);
        assert_eq!(message_error("hi @e[type=pig] there"), None);
        // A recognized variable's malformed selector is the parse error, at its cursor.
        let (err, at) = message_error("say @e[").unwrap();
        assert_eq!(err, "Expected end of options");
        assert_eq!(at, 7);
        let (err, at) = message_error("@a[limit=0] hi").unwrap();
        assert_eq!(err, "Limit must be at least 1");
        assert_eq!(at, 9);
        let (err, at) = message_error("x @e[type=nope]").unwrap();
        assert!(err.contains("minecraft:nope"), "{err}");
        assert_eq!(at, 2 + 8);
    }

    #[test]
    fn empty_option_key_and_scores_advancements_cursors() {
        // `@e[,]`: the empty key is unknown, at the comma; a named valueless key is not.
        let (err, at) = EntitySelector::parse_at("@e[,]").unwrap_err();
        assert_eq!(err, "Unknown option ''");
        assert_eq!(at, 3);
        // scores: a missing `=` / `}` sits where the reader stopped, not at the `{`.
        let tok = "@e[scores={a}]";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert_eq!(err, "Expected '='");
        assert_eq!(at, tok.find('}').unwrap());
        let tok = "@e[scores={a=1";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert_eq!(err, "Expected '}'");
        assert_eq!(at, tok.len());
        let tok = "@e[scores={a=1 x";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert_eq!(err, "Expected '='");
        assert_eq!(at, tok.len());
        // advancements: a bad boolean sits at its value, just past the `=`.
        let tok = "@e[advancements={a=}]";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert_eq!(err, "Expected boolean");
        assert_eq!(at, tok.find('}').unwrap());
        let tok = "@e[advancements={minecraft:story/root=maybe}]";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert!(err.contains("Invalid boolean"), "{err}");
        assert_eq!(at, tok.find("maybe").unwrap());
        let tok = "@e[advancements={a={b=maybe}}]";
        let (err, at) = EntitySelector::parse_at(tok).unwrap_err();
        assert!(err.contains("Invalid boolean"), "{err}");
        assert_eq!(at, tok.find("maybe").unwrap());
    }

    #[test]
    fn tag_options_need_a_value() {
        assert!(EntitySelector::parse("@e[tag]").is_err());
        assert!(matches!(
            EntitySelector::parse("@e[tag=!smoke]").unwrap().predicates.last(),
            Some(Pred::Tag { tag, inverted: true }) if tag == "smoke"
        ));
        assert!(matches!(
            EntitySelector::parse("@e[tag=]").unwrap().predicates.last(),
            Some(Pred::Tag { tag, inverted: false }) if tag.is_empty()
        ));
        assert!(matches!(
            EntitySelector::parse("@e[tag=!]").unwrap().predicates.last(),
            Some(Pred::Tag { tag, inverted: true }) if tag.is_empty()
        ));
    }

    #[test]
    fn bare_selectors_and_orders() {
        assert!(EntitySelector::parse("@e").is_ok());
        let a = EntitySelector::parse("@a").unwrap();
        assert!(!a.includes_entities);
        assert_eq!(a.order, Order::Arbitrary);
        let p = EntitySelector::parse("@p").unwrap();
        assert_eq!((p.max_results, p.order), (1, Order::Nearest));
        let r = EntitySelector::parse("@r").unwrap();
        assert_eq!((r.max_results, r.order), (1, Order::Random));
        let n = EntitySelector::parse("@n").unwrap();
        assert_eq!((n.max_results, n.order, n.includes_entities), (1, Order::Nearest, true));
        let s = EntitySelector::parse("@s").unwrap();
        assert!(s.current_entity);
        assert!(EntitySelector::parse("@x").is_err());
    }

    #[test]
    fn limit_and_sort_are_rejected_on_s() {
        assert!(EntitySelector::parse("@s[limit=1]").is_err());
        assert!(EntitySelector::parse("@s[sort=nearest]").is_err());
        let s = EntitySelector::parse("@p[limit=3,sort=furthest]").unwrap();
        assert_eq!((s.max_results, s.order), (3, Order::Furthest));
        assert!(EntitySelector::parse("@e[limit=0]").is_err());
        assert!(EntitySelector::parse("@e[sort=random]").is_ok());
        assert!(EntitySelector::parse("@e[sort=bogus]").is_err());
    }

    #[test]
    fn negative_ranges_and_single_option_repeats_error() {
        assert!(EntitySelector::parse("@e[distance=-1]").is_err());
        assert!(EntitySelector::parse("@e[level=-1..3]").is_err());
        assert!(EntitySelector::parse("@e[distance=1,distance=2]").is_err());
        assert!(EntitySelector::parse("@e[x=1,x=2]").is_err());
        assert!(EntitySelector::parse("@e[distance=5..1]").is_err());
    }

    #[test]
    fn quoted_names_and_nbt_compounds() {
        assert!(matches!(
            EntitySelector::parse("@e[name=\"Joe Blow\"]").unwrap().predicates.last(),
            Some(Pred::Name { name, inverted: false }) if name == "Joe Blow"
        ));
        let s = EntitySelector::parse("@e[nbt={NoAI:1b},type=zombie]").unwrap();
        assert!(s.predicates.iter().any(|p| matches!(p, Pred::Nbt { .. })));
        assert!(EntitySelector::parse("@e[nbt={NoAI:1b]").is_err());
    }

    #[test]
    fn distance_range_tokens_split_only_on_a_double_dot() {
        // `..0.5` is an open-min range and `1.5..2.5` a closed one: a single `.` stays in the number.
        let open = EntitySelector::parse("@e[distance=..0.5]").expect("open min range");
        assert_eq!(open.distance, Some(Bounds { min: None, max: Some(0.5) }));
        assert!(open.aabb.is_none(), "distance-only selector must not impose strict AABB overlap");
        let closed = EntitySelector::parse("@e[distance=1.5..2.5]").expect("closed range");
        assert_eq!(closed.distance, Some(Bounds { min: Some(1.5), max: Some(2.5) }));
        let boxed = EntitySelector::parse("@e[dx=1]").expect("delta selector");
        assert!(boxed.aabb.is_some(), "dx/dy/dz selector must create an AABB");
    }

    #[test]
    fn token_count_spans_option_blocks() {
        assert_eq!(token_count(&["@e[name=\"Joe", "Blow\"]", "kill"]), 2);
        assert_eq!(token_count(&["@e", "x"]), 1);
        assert_eq!(token_count(&["steve", "x"]), 1);
        assert_eq!(token_count(&["@e[nbt={a:[1,2]}]", "x"]), 1);
        assert_eq!(token_count(&["@e[x=1", "y=2"]), 2);
    }

    #[test]
    fn nbt_partial_compare() {
        let mut actual = Compound::new();
        actual.put_str("a", "x");
        actual.put_str("b", "y");
        let mut expected = Compound::new();
        expected.put_str("a", "x");
        assert!(mc_nbt::compare::compare_nbt(&Tag::Compound(expected.clone()), Some(&Tag::Compound(actual.clone()))));
        expected.put_str("a", "z");
        assert!(!mc_nbt::compare::compare_nbt(&Tag::Compound(expected), Some(&Tag::Compound(actual))));
    }

    #[test]
    fn rotation_wraps_like_vanilla() {
        let b = Bounds { min: Some(170.0), max: Some(-170.0) };
        assert!(rotation_matches(b, 179.0));
        assert!(rotation_matches(b, -179.0));
        assert!(!rotation_matches(b, 0.0));
    }
}
