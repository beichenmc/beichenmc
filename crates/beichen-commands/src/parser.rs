//! Argument validators, coordinate tokenizers, wire-graph serialization, and command parser.

use std::collections::HashMap;

use mc_protocol::packets::play_clientbound_ui::{CommandNode, CommandNodeStub};

use crate::ast::*;
use crate::components::parse_gamemode;
use crate::coords::parse_world_coord;
use crate::teleport::resolve_entities;
use crate::{CommandCtx, Dispatcher, VERBATIM_KEY, lang_msg};
use crate::{item_cmds, item_predicate, nbt_path_arg, particle_cmds, player_cmds, selectors, world_cmds};

/// `StringReader.isAllowedNumber`: the characters `readInt`/`readFloat`/`readDouble` scan.
pub(crate) fn number_len(tok: &str) -> usize {
    tok.bytes().take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b'-').count()
}

/// `StringReader.isAllowedInUnquotedString`: `0-9 A-Z a-z _ - . +`.
pub(crate) fn unquoted_len(tok: &str) -> usize {
    tok.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+')).count()
}

/// `StringReader.readInt|readFloat|readDouble` on `tok` (which starts at byte `start` of the
/// line): an empty number is `parsing.<kind>.expected`, an unparsable one
/// `parsing.<kind>.invalid` with the cursor reset to the start. Returns the value and the
/// bytes consumed.
fn read_number<T: std::str::FromStr>(
    tok: &str,
    start: usize,
    expected: &'static str,
    invalid: &'static str,
) -> Result<(T, usize), SyntaxError> {
    let len = number_len(tok);
    let number = &tok[..len];
    if number.is_empty() {
        return Err(SyntaxError::new(expected, Vec::new(), start));
    }
    match number.parse() {
        Ok(v) => Ok((v, len)),
        Err(_) => Err(SyntaxError::new(invalid, vec![number.to_string()], start)),
    }
}

/// `CommandDispatcher.parseNodes`' `dispatcherExpectedArgumentSeparator`: an argument that
/// parsed must be followed by a space or the end of the input.
fn expect_separator(tok: &str, start: usize, used: usize) -> Result<(), SyntaxError> {
    if used < tok.len() {
        return Err(SyntaxError::new("command.expected.separator", Vec::new(), start + used));
    }
    Ok(())
}

/// The identifier characters at the start of `tok` (`Identifier.isAllowedInIdentifier`: `a-z 0-9 _ - . : /`), the text
/// `Identifier.read` takes. No identifier characters is the empty identifier.
pub(crate) fn identifier_len(tok: &str) -> usize {
    tok.bytes()
        .take_while(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || matches!(b, b'_' | b':' | b'/' | b'.' | b'-'))
        .count()
}

/// `Identifier.read` for `ResourceKeyArgument` / `ResourceLocationArgument`: the identifier characters form an identifier
/// (`argument.id.invalid` at the start otherwise; no characters is the empty identifier), then the separator check.
/// The 26.4 read accepts an empty path (`minecraft:` reads as the id `minecraft:` — a registry lookup of it then
/// fails with the element's own error, never `argument.id.invalid`) and an empty namespace (`:x` reads as
/// `minecraft:x`), so only a second `:` is `argument.id.invalid`.
pub(crate) fn identifier_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let len = identifier_len(tok);
    let read = &tok[..len];
    if read.matches(':').count() > 1 {
        return Err(SyntaxError::new("argument.id.invalid", Vec::new(), start));
    }
    expect_separator(tok, start, len)
}

/// `MinMaxBounds.Floats.fromReader` (`brigadier:float_range`, the `execute … stopwatch <range>` bounds): like
/// [`int_range_arg`] over floats, but a bound that is not a float is `parsing.double.invalid` over the whole
/// scanned run (`1.5.5` reads as one run and is not a double), both bounds empty is `argument.range.empty`, and
/// `min > max` is `argument.range.swapped` — every error at the token's start. An open bound stops the scan
/// there, so `1..a` reads the range `1..` and the `a` is the separator error after it.
pub(crate) fn float_range_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let bytes = tok.as_bytes();
    let read = |from: usize| -> Result<(Option<f64>, usize), SyntaxError> {
        let mut end = from;
        while end < bytes.len() {
            let c = bytes[end];
            let dot_ok = c == b'.' && (end + 2 > bytes.len() || bytes[end + 1] != b'.');
            if !(c.is_ascii_digit() || c == b'-' || dot_ok) {
                break;
            }
            end += 1;
        }
        let number = &tok[from..end];
        if number.is_empty() {
            return Ok((None, end));
        }
        number
            .parse::<f64>()
            .map(|v| (Some(v), end))
            .map_err(|_| SyntaxError::new("parsing.double.invalid", vec![number.to_string()], start))
    };
    let (min, mut pos) = read(0)?;
    let max = if tok[pos..].starts_with("..") {
        let (max, end) = read(pos + 2)?;
        pos = end;
        max
    } else {
        min
    };
    if min.is_none() && max.is_none() {
        return Err(SyntaxError::new("argument.range.empty", Vec::new(), start));
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(SyntaxError::new("argument.range.swapped", Vec::new(), start));
        }
    }
    expect_separator(tok, start, pos)
}

/// Every entry name of a registry, in registry order: the synchronized registries first
/// (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`, the order the client stores them in), then the static
/// tables, with the datapack registries `mc_data` carries as id tables, the worldgen structure ids and the
/// vanilla advancements. `None` when no table carries the registry.
pub(crate) fn registry_ids(registry: &str) -> Option<Vec<&'static str>> {
    if let Some(ids) = mc_data::datapack_ids::vanilla(registry) {
        return Some(ids);
    }
    if registry == "minecraft:worldgen/structure" {
        return Some(mc_worldgen::structure::assets::ids(mc_worldgen::structure::assets::STRUCTURE));
    }
    if registry == "minecraft:advancement" {
        return Some(mc_advancements::ADVANCEMENTS.iter().map(|(id, _)| *id).collect());
    }
    if registry == "minecraft:context_float_provider" || registry == "minecraft:context_int_provider" {
        return Some(mc_loot::context_provider_ids(registry == "minecraft:context_float_provider"));
    }
    if let Some(r) = mc_data::synced::ALL.iter().find(|r| r.name == registry) {
        return Some(r.entries.to_vec());
    }
    let tables: &[mc_data::registry::RegistryTable] = &mc_data::registry::ALL;
    let t = tables
        .binary_search_by(|r| r.name.cmp(registry))
        .ok()
        .map(|i| &tables[i])?;
    Some(t.entries_by_id.to_vec())
}

/// The tag ids of a registry (`Registry.listTagIds`), fully qualified.
pub(crate) fn registry_tag_ids(registry: &str) -> Vec<&'static str> {
    if registry == "minecraft:worldgen/structure" {
        return mc_worldgen::structure::assets::STRUCTURE_TAGS.iter().map(|(name, _)| *name).collect();
    }
    mc_data::tags::tag_names(registry)
}

/// `IntegerArgumentType.parse` (bounds reset the cursor to the start) plus the separator check.
pub(crate) fn int_arg(tok: &str, start: usize, min: i32, max: i32) -> Result<i32, SyntaxError> {
    let (v, used) = read_number::<i32>(tok, start, "parsing.int.expected", "parsing.int.invalid")?;
    if v < min {
        return Err(SyntaxError::new("argument.integer.low", vec![min.to_string(), v.to_string()], start));
    }
    if v > max {
        return Err(SyntaxError::new("argument.integer.big", vec![max.to_string(), v.to_string()], start));
    }
    expect_separator(tok, start, used)?;
    Ok(v)
}

/// `MinMaxBounds.Ints.fromReader` (`advancements/predicates/MinMaxBounds, 308-318`) for a `matches` range:
/// `min`, `min..max`, `..max`. A bound reads the digits, `-` and a `.` that does not start `..`
/// (`isAllowedInputChar`); a bound that is not an integer is `parsing.int.invalid`, both bounds empty is `argument.range.empty`,
/// and `min > max` is `argument.range.swapped`. The errors sit at the token start (`Bounds.fromReader` resets the cursor).
pub(crate) fn int_range_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let bytes = tok.as_bytes();
    let read = |from: usize| -> Result<(Option<i32>, usize), SyntaxError> {
        let mut end = from;
        while end < bytes.len() {
            let c = bytes[end];
            let dot_ok = c == b'.' && (end + 2 > bytes.len() || bytes[end + 1] != b'.');
            if !(c.is_ascii_digit() || c == b'-' || dot_ok) {
                break;
            }
            end += 1;
        }
        let number = &tok[from..end];
        if number.is_empty() {
            return Ok((None, end));
        }
        number
            .parse::<i32>()
            .map(|v| (Some(v), end))
            .map_err(|_| SyntaxError::new("parsing.int.invalid", vec![number.to_string()], start))
    };
    let (min, mut pos) = read(0)?;
    let max = if tok[pos..].starts_with("..") {
        let (max, end) = read(pos + 2)?;
        pos = end;
        max
    } else {
        min
    };
    if min.is_none() && max.is_none() {
        return Err(SyntaxError::new("argument.range.empty", Vec::new(), start));
    }
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Err(SyntaxError::new("argument.range.swapped", Vec::new(), start));
        }
    }
    expect_separator(tok, start, pos)
}

/// `UuidArgument.parse` (`commands/arguments/UuidArgument`): the run of `[-A-Fa-f0-9]` at the token start, read
/// with `UUID.fromString`. `UUID.fromString` takes five dash-separated hex groups, each a `long` (`Long.parseLong(…, 16)`),
/// and at most 36 characters. A run that is not a UUID is `argument.uuid.invalid` at the token start; the run's end must
/// then end the argument (`expect_separator`).
pub(crate) fn uuid_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let len = tok.bytes().take_while(|b| b.is_ascii_hexdigit() || *b == b'-').count();
    let run = &tok[..len];
    let groups: Vec<&str> = run.split('-').collect();
    let valid = run.len() <= 36 && groups.len() == 5 && groups.iter().all(|g| !g.is_empty() && i64::from_str_radix(g, 16).is_ok());
    if !valid {
        return Err(SyntaxError::new("argument.uuid.invalid", Vec::new(), start));
    }
    expect_separator(tok, start, len)
}

/// `SwizzleArgument.parse` (`commands/arguments/coordinates/SwizzleArgument`): each of `x`, `y`, `z` at most once,
/// read up to a space. A letter that is not an axis, or a repeated one, is `arguments.swizzle.invalid` with the cursor after it.
pub(crate) fn swizzle_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let mut seen = [false; 3];
    for (i, c) in tok.char_indices() {
        let slot = match c {
            'x' => 0,
            'y' => 1,
            'z' => 2,
            _ => return Err(SyntaxError::new("arguments.swizzle.invalid", Vec::new(), start + i + c.len_utf8())),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err(SyntaxError::new("arguments.swizzle.invalid", Vec::new(), start + i + 1));
        }
    }
    Ok(())
}

/// `HexColorArgument.parse` (`commands/arguments/HexColorArgument`): `readUnquotedString`, then three or six hex
/// digits. Any other length is `argument.hexcolor.invalid` with the string read, at the cursor after it (an empty string,
/// as for `#ff0000`, sits at the token start).
pub(crate) fn hex_color_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    let len = unquoted_len(tok);
    if !matches!(len, 3 | 6) {
        return Err(SyntaxError::new("argument.hexcolor.invalid", vec![tok[..len].to_string()], start + len));
    }
    // The digits are read pair by pair (`Integer.parseInt(pair, 16)` per channel):
    // a non-hex pair is the number-format error, with the reader at the word's end.
    let word = &tok[..len];
    let bad_pair = if len == 6 {
        (0..len).step_by(2).map(|i| &word[i..i + 2]).find(|pair| !pair.bytes().all(|b| b.is_ascii_hexdigit()))
    } else {
        word.chars().find(|c| !c.is_ascii_hexdigit()).map(|c| {
            let at = word.find(c).unwrap_or(0);
            &word[at..at + c.len_utf8()]
        })
    };
    if let Some(pair) = bad_pair {
        return Err(SyntaxError::new(
            VERBATIM_KEY,
            vec![format!("Could not parse command: Error at index 0 in: \"{pair}\"")],
            start + len,
        ));
    }
    expect_separator(tok, start, len)
}

/// `EntitySelectorParser.parseNameOrUUID` over the unquoted word a name token reads:
/// a UUID, or a 1–16 char `[A-Za-z0-9_]` player name. Anything else (an empty read at a
/// character the unquoted-string grammar stops on, a 17-char name, a broken UUID) is
/// `argument.entity.invalid` at the token's start.
fn entity_name_arg(tok: &str, start: usize) -> Result<(), SyntaxError> {
    // `parseNameOrUUID` reads a `StringReader` string first: a quoted name is read
    // through its closing quote (an unclosed one is the quoted-string error at the
    // text's end), and only the read content is validated as name or UUID.
    if let Some(quote @ ('"' | '\'')) = tok.chars().next() {
        let mut content = String::new();
        let mut esc = false;
        let mut closed = None;
        for (i, c) in tok.char_indices().skip(1) {
            if esc {
                if c != quote && c != '\\' {
                    return Err(SyntaxError::new(
                        VERBATIM_KEY,
                        vec![format!("Invalid escape sequence '\\{c}' in quoted string")],
                        start + i,
                    ));
                }
                content.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == quote {
                closed = Some(i + 1);
                break;
            } else {
                content.push(c);
            }
        }
        let Some(end) = closed else {
            return Err(SyntaxError::new(VERBATIM_KEY, vec!["Unclosed quoted string".to_string()], start + tok.len()));
        };
        if !valid_name_or_uuid(&content) {
            return Err(SyntaxError::new("argument.entity.invalid", Vec::new(), start));
        }
        return expect_separator(tok, start, end);
    }
    let len = unquoted_len(tok);
    let read = &tok[..len];
    if !valid_name_or_uuid(read) {
        return Err(SyntaxError::new("argument.entity.invalid", Vec::new(), start));
    }
    expect_separator(tok, start, len)
}

fn valid_name_or_uuid(read: &str) -> bool {
    let groups: Vec<&str> = read.split('-').collect();
    let uuid = read.len() <= 36
        && groups.len() == 5
        && groups.iter().all(|g| !g.is_empty() && i64::from_str_radix(g, 16).is_ok());
    let name = !read.is_empty()
        && read.len() <= 16
        && read.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    uuid || name
}

/// How many tokens a `Phrase` (`QuotablePhrase`) spans: an unquoted word is one token; a
/// quoted string runs through its closing quote, spaces included (all tokens when unclosed,
/// so the quoted-string check reports the unclosed string at the line's end).
fn phrase_token_count(tokens: &[&str]) -> usize {
    let Some(first) = tokens.first() else { return 0 };
    let Some(quote @ ('"' | '\'')) = first.chars().next() else { return 1 };
    let (mut esc, mut opened) = (false, false);
    for (i, tok) in tokens.iter().enumerate() {
        for c in tok.chars() {
            if !opened {
                opened = true;
                continue;
            }
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == quote {
                return i + 1;
            }
        }
        if !opened {
            return i + 1;
        }
    }
    tokens.len()
}

/// `BlockPredicateArgument.parse` for a `#tag` (`BlockStateParser.parseForPredicate`): the
/// tag is looked up first (an unknown tag sits on the `#`), then the `[…]` properties are
/// read against no block at all — a property needs a value and may not repeat, but its name
/// and value are not checked (a tag spans many blocks), and the errors name the empty
/// `minecraft:` block.
fn block_tag_predicate_arg(text: &str, start: usize) -> Result<(), SyntaxError> {
    let tag_len = 1 + identifier_len(&text[1..]);
    let id = player_cmds::namespaced(&text[1..tag_len]);
    if mc_data::tags::get("minecraft:block", &id).is_none() {
        return Err(SyntaxError::new(VERBATIM_KEY, vec![format!("Unknown block tag '{id}'")], start));
    }
    if text.as_bytes().get(tag_len) != Some(&b'[') {
        return block_tag_suffix(text, start, tag_len);
    }
    // The properties are read one by one before the closing `]` is required
    // (`BlockStateParser.readProperties`): a property without a value or a
    // repeated property fails where it stands even when the `]` never comes.
    let close_at = text[tag_len..].find(']').map(|close| tag_len + close);
    let body = match close_at {
        Some(close_at) => &text[tag_len + 1..close_at],
        None => &text[tag_len + 1..],
    };
    let mut value_end: Option<usize> = None;
    if !body.trim().is_empty() {
        let segs: Vec<&str> = body.split(',').collect();
        let last = segs.len() - 1;
        let mut seen: Vec<String> = Vec::new();
        let mut seg_at = tag_len + 1;
        for (idx, seg) in segs.iter().enumerate() {
            let trimmed = seg.trim();
            let key_at = seg_at + (seg.len() - seg.trim_start().len());
            seg_at += seg.len() + 1;
            if trimmed.is_empty() && idx == last && !seen.is_empty() {
                continue;
            }
            let (key, _) = match trimmed.split_once('=') {
                Some(kv) => kv,
                None => {
                    return Err(SyntaxError::new(
                        "argument.block.property.novalue",
                        vec![trimmed.to_string(), "minecraft:".to_string()],
                        start + key_at,
                    ));
                }
            };
            let eq = trimmed.find('=').unwrap_or(0);
            value_end = Some(key_at + eq + 1 + unquoted_len(&trimmed[eq + 1..]));
            let key = key.trim();
            if seen.iter().any(|name| name == key) {
                return Err(SyntaxError::new(
                    "argument.block.property.duplicate",
                    vec![key.to_string(), "minecraft:".to_string()],
                    start + key_at,
                ));
            }
            seen.push(key.to_string());
        }
    }
    let Some(close_at) = close_at else {
        // `readProperties` stands past the last value (whitespace skipped) when
        // the `]` is missing, so the error sits on the junk or at the end.
        let at = if text.trim_end().ends_with(',') {
            text.len()
        } else {
            value_end.map_or(text.len(), |mut at| {
                while text.as_bytes().get(at) == Some(&b' ') {
                    at += 1;
                }
                at
            })
        };
        return Err(SyntaxError::new(
            VERBATIM_KEY,
            vec!["Expected closing ] for block state properties".to_string()],
            start + at,
        ));
    };
    block_tag_suffix(text, start, close_at + 1)
}

fn block_tag_suffix(text: &str, start: usize, offset: usize) -> Result<(), SyntaxError> {
    let after = &text[offset..];
    if after.starts_with('{') {
        let (tag, used) = snbt_prefix(after, start + offset)?;
        if !matches!(tag, mc_nbt::Tag::Compound(_)) {
            return Err(SyntaxError::new("argument.nbt.expected.compound", Vec::new(), start + offset + used));
        }
        return expect_separator(after, start + offset, used);
    }
    expect_separator(text, start, offset)
}

/// The SNBT grammar's number failure as vanilla words it: the `NumberFormatException`
/// detail wrapped in single quotes (`Failed to parse number '<detail>'`), where the
/// grammar's own store joins it with a colon.
fn snbt_error_message(message: String) -> String {
    match message.strip_prefix("Failed to parse number: ") {
        Some(detail) => format!("Failed to parse number '{detail}'"),
        None => message,
    }
}

/// The parse-time SNBT read of an inline `ResourceOrIdArgument` value: the tag and the
/// bytes it consumed, with the TagParser's own error at its cursor (the `Component` arm's
/// precedent).
fn snbt_prefix(text: &str, start: usize) -> Result<(mc_nbt::Tag, usize), SyntaxError> {
    mc_nbt::snbt::parse_prefix(text)
        .map_err(|e| SyntaxError::new(VERBATIM_KEY, vec![snbt_error_message(e.message)], start + e.pos))
}

/// `Failed to parse structure: <detail>` at the inline value's end (`ResourceOrIdArgument`
///'s codec failures sit at the end of the SNBT that read).
fn structure_error(detail: String, start: usize, used: usize) -> SyntaxError {
    SyntaxError::new(VERBATIM_KEY, vec![format!("Failed to parse structure: {detail}")], start + used)
}

/// The inline loot-predicate value (`ResourceOrIdArgument.lootPredicate`): an SNBT condition
/// object read by the `loot_condition_type` dispatch codec while parsing. No `type` is
/// "No key type", an unknown one the registry-key error, and the rest is the production
/// condition codec's own verdict (`mc_loot::parse_condition`, the execute handler's).
fn inline_predicate_arg(text: &str, start: usize) -> Result<(), SyntaxError> {
    let (tag, used) = snbt_prefix(text, start)?;
    let compact = mc_nbt::snbt::to_snbt(&tag);
    if !matches!(tag, mc_nbt::Tag::Compound(_)) {
        return Err(structure_error(format!("Not a map: {compact}"), start, used));
    }
    let json = mc_nbt::json::nbt_to_json(&tag);
    let ty = json
        .get("type")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("condition").and_then(|v| v.as_str()));
    let Some(ty) = ty else {
        return Err(structure_error(format!("No key type in MapLike[{compact}]"), start, used));
    };
    match mc_loot::parse_condition(&json) {
        Ok(_) => expect_separator(text, start, used),
        Err(e) => {
            let msg = e.to_string();
            if msg.starts_with("unsupported loot condition") {
                Err(structure_error(
                    format!(
                        "Unknown registry key in ResourceKey[minecraft:root / minecraft:loot_condition_type]: {}",
                        player_cmds::namespaced(ty)
                    ),
                    start,
                    used,
                ))
            } else {
                Err(structure_error(msg, start, used))
            }
        }
    }
}

/// Both slot sources and modifiers accept a typed object or a sequence of
/// them. Report codec failures at the end of the consumed SNBT, not at the
/// following argument. The runtime codec validates the fields in each object.
fn inline_collection_arg(arg: &ArgumentKind, text: &str, start: usize) -> Result<(), SyntaxError> {
    let (tag, used) = snbt_prefix(text, start)?;
    let slots = matches!(arg, ArgumentKind::SlotSource);
    let list = matches!(tag, mc_nbt::Tag::List(_));
    if !list && !matches!(tag, mc_nbt::Tag::Compound(_)) {
        return Err(structure_error(format!("Not a map: {}", mc_nbt::snbt::to_snbt(&tag)), start, used));
    }
    let mut json = mc_nbt::nbt_to_json(&tag);
    let result = if slots {
        mc_loot::parse_slot_source(&json).map(drop).map_err(|e| e.to_string())
    } else {
        item_cmds::inline_modifier(&mut json).map(drop)
    };
    let ty = json.get("type").and_then(|v| v.as_str());
    if list || ty.is_some() {
        match &result {
            Ok(()) => return expect_separator(text, start, used),
            Err(e) if list => return Err(structure_error(e.clone(), start, used)),
            _ => {}
        }
    }
    let compact = mc_nbt::snbt::to_snbt(&tag);
    let first = match (ty, result) {
        (Some(ty), Err(msg)) => {
            if msg.starts_with("unsupported loot function") || msg.starts_with("unknown slot source") {
                let registry = if slots { "minecraft:slot_source_type" } else { "minecraft:loot_function_type" };
                format!(
                    "Unknown registry key in ResourceKey[minecraft:root / {registry}]: {}",
                    player_cmds::namespaced(ty)
                )
            } else {
                msg
            }
        }
        _ => format!("No key type in MapLike[{compact}]"),
    };
    Err(structure_error(
        format!(
            "Failed to parse either. First: {first}; Second: Failed to parse either. First: Not a string; Second: Failed to parse either. First: Not a list: {compact}; Second: {first}"
        ),
        start,
        used,
    ))
}

/// The inline dialog value (`ResourceOrIdArgument.createGrammar` over `Dialog.DIRECT_CODEC`):
/// the `dialog_type` dispatch and the `title` every dialog requires, mirroring the
/// `dialog_cmds` handler's own checks. Plain ids use the active parse registry;
/// a token that reads no identifier is the SNBT string failing as "Not a map".
fn inline_dialog_arg(text: &str, tok: &str, start: usize) -> Result<(), SyntaxError> {
    if text.starts_with('{') {
        let (tag, used) = snbt_prefix(text, start)?;
        let compact = mc_nbt::snbt::to_snbt(&tag);
        let mc_nbt::Tag::Compound(map) = &tag else {
            return Err(structure_error(format!("Not a map: {compact}"), start, used));
        };
        let ty = match map.get("type") {
            Some(mc_nbt::Tag::String(s)) => s.clone(),
            Some(other) => {
                return Err(structure_error(
                    format!("Not a string: {}", mc_nbt::snbt::to_snbt(other)),
                    start,
                    used,
                ));
            }
            None => return Err(structure_error(format!("No key type in MapLike[{compact}]"), start, used)),
        };
        let bare = ty.strip_prefix("minecraft:").unwrap_or(&ty);
        if !matches!(bare, "notice" | "server_links" | "dialog_list" | "multi_action" | "confirmation") {
            return Err(structure_error(
                format!(
                    "Unknown registry key in ResourceKey[minecraft:root / minecraft:dialog_type]: {}",
                    player_cmds::namespaced(&ty)
                ),
                start,
                used,
            ));
        }
        if !map.contains_key("title") {
            return Err(structure_error(format!("No key title in MapLike[{compact}]"), start, used));
        }
        return expect_separator(text, start, used);
    }
    if identifier_len(tok) == 0 {
        let (tag, used) = snbt_prefix(text, start)?;
        let compact = mc_nbt::snbt::to_snbt(&tag);
        return Err(structure_error(format!("Not a map: {compact}"), start, used));
    }
    expect_separator(tok, start, identifier_len(tok))
}

/// `ResourceOrIdArgument.parse` for `minecraft:context_float_provider` /
/// `context_int_provider` over an inline SNBT value (an identifier-shaped token is the
/// registry branch, [`provider_id_arg`]): the value is a number or a dispatched provider
/// object, read by the codec while parsing (`Failed to parse either. First: Not a number;
/// Second: …` at the value's end). Validity is the production codec's
/// (`mc_loot::parse_context_provider`, the compute handler's), with the dispatch and
/// missing-field errors rendered as the codec renders them. A provider type the port's
/// codec does not model yet (`score`/`storage`) is left to the handler.
fn context_provider_inline(text: &str, start: usize, float: bool) -> Result<(), SyntaxError> {
    let (tag, used) = snbt_prefix(text, start)?;
    let compact = mc_nbt::snbt::to_snbt(&tag);
    let either = |second: String| {
        structure_error(
            format!("Failed to parse either. First: Not a number; Second: {second}"),
            start,
            used,
        )
    };
    let mc_nbt::Tag::Compound(map) = &tag else {
        return Err(either(format!("Not a map: {compact}")));
    };
    let json = mc_nbt::json::nbt_to_json(&tag);
    let Some(ty) = json.get("type").and_then(|v| v.as_str()) else {
        return Err(either(format!("No key type in MapLike[{compact}]")));
    };
    match mc_loot::parse_context_provider(&json) {
        Ok(_) => expect_separator(text, start, used),
        Err(e) => {
            let msg = e.to_string();
            if msg.starts_with("unsupported number provider") {
                let registry = if float {
                    "minecraft:context_float_provider_type"
                } else {
                    "minecraft:context_int_provider_type"
                };
                Err(either(format!(
                    "Unknown registry key in ResourceKey[minecraft:root / {registry}]: {}",
                    player_cmds::namespaced(ty)
                )))
            } else if msg.contains("not modelled") {
                expect_separator(text, start, used)
            } else {
                // The required fields of the known types (the codec's `req` calls), rendered
                // as the map codec's missing-key list in key order.
                let required: &[&str] = match ty.strip_prefix("minecraft:").unwrap_or(ty) {
                    "constant" => &["value"],
                    "uniform" => &["max", "min"],
                    "binomial" => &["n", "p"],
                    "sum" => &["summands"],
                    "add" | "mul" | "max" | "min" | "avg" | "length" => &["inputs"],
                    "div" | "sub" | "mod" | "floor_mod" | "floor_div" => &["left", "right"],
                    "pow" => &["base", "exponent"],
                    "abs" | "negate" | "floor" | "ceil" | "round" | "truncate" | "sin" | "cos" | "sqrt"
                    | "from_int" | "from_float" => &["input"],
                    "conditional" => &["condition", "on_false", "on_true"],
                    "enchantment_level" => &["amount"],
                    "environment_attribute" => &["attribute"],
                    "weighted_list" => &["distribution"],
                    _ => &[],
                };
                let missing: Vec<&str> = required.iter().copied().filter(|f| !map.contains_key(*f)).collect();
                if missing.is_empty() {
                    Err(either(msg))
                } else {
                    let second = missing
                        .iter()
                        .map(|f| format!("No key {f} in MapLike[{compact}]"))
                        .collect::<Vec<_>>()
                        .join("; ");
                    Err(either(second))
                }
            }
        }
    }
}

/// `FloatArgumentType.parse` (`argument.float.low|big` print `Float.toString`).
pub(crate) fn float_arg(tok: &str, start: usize, min: f32, max: f32) -> Result<f32, SyntaxError> {
    let (v, used) = read_number::<f32>(tok, start, "parsing.float.expected", "parsing.float.invalid")?;
    if v < min {
        return Err(SyntaxError::new("argument.float.low", vec![java_float(min), java_float(v)], start));
    }
    if v > max {
        return Err(SyntaxError::new("argument.float.big", vec![java_float(max), java_float(v)], start));
    }
    expect_separator(tok, start, used)?;
    Ok(v)
}

/// `DoubleArgumentType.parse` (`argument.double.low|big` print `Double.toString`).
pub(crate) fn double_arg(tok: &str, start: usize, min: f64, max: f64) -> Result<f64, SyntaxError> {
    let (v, used) = read_number::<f64>(tok, start, "parsing.double.expected", "parsing.double.invalid")?;
    if v < min {
        return Err(SyntaxError::new("argument.double.low", vec![java_double(min), java_double(v)], start));
    }
    if v > max {
        return Err(SyntaxError::new("argument.double.big", vec![java_double(max), java_double(v)], start));
    }
    expect_separator(tok, start, used)?;
    Ok(v)
}

/// `TimeArgument.parse` (TimeArgument): `readDouble`, then `readUnquotedString` as
/// the unit (`""`/`t` = 1, `s` = 20, `d` = 24000; anything else is
/// `argument.time.invalid_unit`), `Math.round(value * factor)` and the minimum check, both
/// with the cursor after the unit.
pub(crate) fn time_arg(tok: &str, start: usize, min: i32) -> Result<i32, SyntaxError> {
    let (value, num_len) = read_number::<f64>(tok, start, "parsing.double.expected", "parsing.double.invalid")?;
    let unit_len = unquoted_len(&tok[num_len..]);
    let end = num_len + unit_len;
    let factor: f64 = match &tok[num_len..end] {
        "" | "t" => 1.0,
        "s" => 20.0,
        "d" => 24000.0,
        _ => return Err(SyntaxError::new("argument.time.invalid_unit", Vec::new(), start + end)),
    };
    // `Math.round(double)` = `floor(v + 0.5)`, saturating like the Java cast.
    let ticks = (value * factor + 0.5).floor() as i32;
    if ticks < min {
        return Err(SyntaxError::new(
            "argument.time.tick_count_too_low",
            vec![min.to_string(), ticks.to_string()],
            start + end,
        ));
    }
    expect_separator(tok, start, end)?;
    Ok(ticks)
}

/// `ResourceOrIdArgument.parse` for `minecraft:context_float_provider` / `context_int_provider`
/// (`ResourceOrIdArgument`, `ReferenceResult`): an identifier-shaped token is a registry id, read
/// and looked up while parsing, so a bare number (`1` is the id `minecraft:1`) is an error at the token's end.
/// Anything else is an inline value, read by the handler.
pub(crate) fn provider_id_arg(tok: &str, start: usize, float: bool) -> Result<(), SyntaxError> {
    if tok.parse::<mc_protocol::Identifier>().is_err() {
        return Ok(());
    }
    let full = if tok.contains(':') { tok.to_string() } else { format!("minecraft:{tok}") };
    let registry = if float { "minecraft:context_float_provider" } else { "minecraft:context_int_provider" };
    if mc_loot::context_provider_json(float, &full).is_some() {
        return Ok(());
    }
    Err(SyntaxError::new("argument.resource_or_id.no_such_element", vec![full, registry.to_string()], start + tok.len()))
}

/// `BoolArgumentType.parse` → `StringReader.readBoolean`: an empty word is
/// `parsing.bool.expected`, anything but `true`/`false` `parsing.bool.invalid` at the start.
pub(crate) fn bool_arg(tok: &str, start: usize) -> Result<bool, SyntaxError> {
    let len = unquoted_len(tok);
    let value = match &tok[..len] {
        "" => return Err(SyntaxError::new("parsing.bool.expected", Vec::new(), start)),
        "true" => true,
        "false" => false,
        other => return Err(SyntaxError::new("parsing.bool.invalid", vec![other.to_string()], start)),
    };
    expect_separator(tok, start, len)?;
    Ok(value)
}

/// `GameModeArgument.parse` (GameModeArgument): `readUnquotedString`, then
/// `argument.gamemode.invalid` with the cursor after the word.
pub(crate) fn gamemode_arg(tok: &str, start: usize) -> Result<i32, SyntaxError> {
    let len = unquoted_len(tok);
    let word = &tok[..len];
    let mode = parse_gamemode(word)
        .ok_or_else(|| SyntaxError::new("argument.gamemode.invalid", vec![word.to_string()], start + len))?;
    expect_separator(tok, start, len)?;
    Ok(mode)
}

/// `SwingAnimationArgument.parse` (SwingAnimationArgument): `readUnquotedString`,
/// then `SwingAnimationType.byName`. An unknown word is `argument.swing_animation.invalid`
/// with the cursor after the word.
pub(crate) fn swing_animation_arg(tok: &str, start: usize) -> Result<mc_rules::spear::SwingAnimationType, SyntaxError> {
    let len = unquoted_len(tok);
    let word = &tok[..len];
    let kind = match word {
        "none" => mc_rules::spear::SwingAnimationType::None,
        "whack" => mc_rules::spear::SwingAnimationType::Whack,
        "stab" => mc_rules::spear::SwingAnimationType::Stab,
        _ => {
            return Err(SyntaxError::new(
                "argument.swing_animation.invalid",
                vec![word.to_string()],
                start + len,
            ))
        }
    };
    expect_separator(tok, start, len)?;
    Ok(kind)
}

/// How many of `tokens` an SNBT argument spans: the tokens the value's text overlaps, read over the tokens joined by one
/// space. A value the grammar rejects spans the rest of the line, so its error is reported where it is found.
pub(crate) fn snbt_token_count(tokens: &[&str]) -> usize {
    match mc_nbt::snbt::parse_prefix(&tokens.join(" ")) {
        Ok((_, used)) => tokens_covering(tokens, used),
        Err(_) => tokens.len(),
    }
}

/// How many of `tokens` an NBT path spans: the tokens the path's text overlaps, read over the tokens joined by one
/// space (a quoted node may hold spaces of its own, so `"quoted key".x` is one path over two tokens). A path the
/// grammar rejects spans the rest of the line, so its error is reported where it is found.
pub(crate) fn nbt_path_token_count(tokens: &[&str]) -> usize {
    // Only the extent matters here (the error text is reported by `check_arg` over the line's own suffix), so the
    // joined tokens are read as a line of their own: a `[` at their end is an error either way and spans the rest.
    let text = tokens.join(" ");
    match nbt_path_arg::path_extent(&text, 0, text.len()) {
        Ok(used) => tokens_covering(tokens, used).max(1),
        Err(_) => tokens.len(),
    }
}

/// The tokens that the first `used` bytes of `tokens` joined by one space overlap.
pub(crate) fn tokens_covering(tokens: &[&str], used: usize) -> usize {
    let mut start = 0;
    let mut n = 0;
    for tok in tokens {
        if n > 0 && start >= used {
            break;
        }
        n += 1;
        start += tok.len() + 1;
    }
    n
}

/// The style fields of a text component (`Style` codec fields, ComponentSerialization).
const STYLE_KEYS: &[&str] = &[
    "color",
    "font",
    "shadow_color",
    "bold",
    "italic",
    "underlined",
    "strikethrough",
    "obfuscated",
    "insertion",
    "click_event",
    "hover_event",
];

/// The sixteen named text colors (`TextColor.NAMED_COLORS`).
const NAMED_COLORS: &[&str] = &[
    "black", "dark_blue", "dark_green", "dark_aqua", "dark_red", "dark_purple", "gold", "gray", "dark_gray", "blue",
    "green", "aqua", "red", "light_purple", "yellow", "white",
];

fn snbt_string(tag: &mc_nbt::Tag) -> Option<&str> {
    match tag {
        mc_nbt::Tag::String(s) => Some(s),
        _ => None,
    }
}

/// The inner codec error of a component/style compound's style fields (`Style` codec), or `None` when they read.
fn style_inner_error(map: &mc_nbt::Compound) -> Option<String> {
    if let Some(v) = map.get("color").and_then(snbt_string) {
        if let Some(hex) = v.strip_prefix('#') {
            if !(hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())) {
                return Some(format!("Invalid color value: {v}"));
            }
        } else if !NAMED_COLORS.contains(&v) {
            return Some(format!("Invalid color name: {v}"));
        }
    }
    for key in ["bold", "italic", "underlined", "strikethrough", "obfuscated"] {
        if matches!(map.get(key), Some(mc_nbt::Tag::String(_))) {
            return Some("Not a number".to_string());
        }
    }
    if let Some(v) = map.get("font").and_then(snbt_string) {
        let (ns, path) = v.split_once(':').unwrap_or(("minecraft", v));
        let valid = |t: &str, slash: bool| {
            !t.is_empty()
                && t
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') || (slash && c == '/'))
        };
        let ns_ok = valid(ns, false);
        let path_ok = valid(path, true);
        if !ns_ok || !path_ok {
            let full = if v.contains(':') { v.to_string() } else { format!("minecraft:{v}") };
            let where_ = if v.contains(':') && !ns_ok { "namespace" } else { "path" };
            return Some(format!(
                "Not a valid resource location: {v} Non [a-z0-9/._-] character in {where_} of location: {full}"
            ));
        }
    }
    if let Some(mc_nbt::Tag::Compound(em)) = map.get("click_event") {
        if let Some(action) = em.get("action").and_then(snbt_string) {
            let field = match action {
                "open_url" => Some("url"),
                "run_command" | "suggest_command" => Some("command"),
                "change_page" => Some("page"),
                "copy_to_clipboard" => Some("text"),
                "open_file" => Some("file"),
                "show_dialog" => None,
                _ => return Some(format!("Unknown element name: {action}")),
            };
            if let Some(field) = field {
                if !em.contains_key(field) {
                    return Some(format!(
                        "No key {field} in MapLike[{}]",
                        mc_nbt::snbt::to_snbt(&mc_nbt::Tag::Compound(em.clone()))
                    ));
                }
            }
        }
    }
    if let Some(mc_nbt::Tag::Compound(em)) = map.get("hover_event") {
        if let Some(action) = em.get("action").and_then(snbt_string) {
            match action {
                "show_text" => {
                    if !em.contains_key("value") {
                        return Some(format!(
                            "No key value in MapLike[{}]",
                            mc_nbt::snbt::to_snbt(&mc_nbt::Tag::Compound(em.clone()))
                        ));
                    }
                }
                "show_item" | "show_entity" => {}
                _ => return Some(format!("Unknown element name: {action}")),
            }
        }
    }
    None
}

/// Whether a compound's content of the given kind (`text`, `translatable`, …) does not read: a missing or
/// mistyped content field, an unparseable selector, a score without both fields, an `nbt` without exactly
/// one source. DFU dispatch then finds no codec for the compound at all.
fn component_content_invalid(map: &mc_nbt::Compound, kind: &str) -> bool {
    match kind {
        "text" => map.get("text").map_or(true, |v| snbt_string(v).is_none()),
        "translatable" => {
            if map.get("translate").map_or(true, |v| snbt_string(v).is_none()) {
                return true;
            }
            if matches!(map.get("fallback"), Some(v) if snbt_string(v).is_none()) {
                return true;
            }
            match map.get("with") {
                None => false,
                Some(mc_nbt::Tag::List(items)) => items.iter().any(|el| component_inner_error(el).is_some()),
                Some(_) => true,
            }
        }
        "selector" => {
            let Some(sel) = map.get("selector").and_then(snbt_string) else { return true };
            if selectors::EntitySelector::parse_at(sel).is_err() {
                return true;
            }
            matches!(map.get("separator"), Some(v) if component_inner_error(v).is_some())
        }
        "score" => match map.get("score") {
            Some(mc_nbt::Tag::Compound(sm)) => {
                sm.get("name").and_then(snbt_string).is_none() || sm.get("objective").and_then(snbt_string).is_none()
            }
            _ => true,
        },
        "nbt" => {
            if map.get("nbt").and_then(snbt_string).is_none() {
                return true;
            }
            if ["entity", "block", "storage"].iter().filter(|k| map.contains_key(**k)).count() != 1 {
                return true;
            }
            if let Some(sel) = map.get("entity").and_then(snbt_string) {
                if selectors::EntitySelector::parse_at(sel).is_err() {
                    return true;
                }
            } else if map.contains_key("entity") {
                return true;
            }
            (map.contains_key("block") && map.get("block").and_then(snbt_string).is_none())
                || (map.contains_key("storage") && map.get("storage").and_then(snbt_string).is_none())
        }
        "keybind" => map.get("keybind").and_then(snbt_string).is_none(),
        "object" => map.get("object").and_then(snbt_string).is_none(),
        _ => true,
    }
}

/// The inner codec error of a text component compound (`ComponentSerialization` dispatch), or `None` when it reads.
fn component_map_error(map: &mc_nbt::Compound) -> Option<String> {
    let compact = mc_nbt::snbt::to_snbt(&mc_nbt::Tag::Compound(map.clone()));
    let no_matching = || {
        format!(
            "Failed to parse either. First: Failed to parse either. First: Not a string; Second: Not a list: {compact}; Second: No matching codec found"
        )
    };
    if let Some(t) = map.get("type") {
        let Some(kind) = snbt_string(t) else { return Some(no_matching()) };
        if !["text", "translatable", "selector", "score", "nbt", "keybind", "object"].contains(&kind) {
            return Some(format!(
                "Failed to parse either. First: Failed to parse either. First: Not a string; Second: Not a list: {compact}; Second: Unknown element id: {kind}"
            ));
        }
        if component_content_invalid(map, kind) {
            return Some(no_matching());
        }
    } else {
        match ["text", "translate", "selector", "score", "nbt", "keybind", "object"]
            .iter()
            .find(|k| map.contains_key(**k))
        {
            Some(&key) => {
                let kind = if key == "translate" { "translatable" } else { key };
                if component_content_invalid(map, kind) {
                    return Some(no_matching());
                }
            }
            None => {
                if map.is_empty() || !map.keys().all(|k| STYLE_KEYS.contains(&k.as_str())) {
                    return Some(no_matching());
                }
            }
        }
    }
    if let Some(extra) = map.get("extra") {
        match extra {
            mc_nbt::Tag::List(items) => {
                for el in items.iter() {
                    if let Some(e) = component_inner_error(el) {
                        return Some(e);
                    }
                }
            }
            other => return Some(format!("Not a list: {}", mc_nbt::snbt::to_snbt(other))),
        }
    }
    style_inner_error(map)
}

/// The inner codec error of a text component value (`ComponentArgument`'s SNBT reading), or `None` when it reads:
/// a string is plain text, a non-empty list is a component list, a compound dispatches on its content keys.
fn component_inner_error(tag: &mc_nbt::Tag) -> Option<String> {
    match tag {
        mc_nbt::Tag::String(_) => None,
        mc_nbt::Tag::List(items) => {
            if items.iter().count() == 0 {
                return Some(
                    "Failed to parse either. First: Failed to parse either. First: Not a string; Second: List must have contents; Second: Not a map: []"
                        .to_string(),
                );
            }
            // The component-list codec (`ComponentSerialization`): every element that
            // does not read contributes its error, last element first, and the list
            // branch then fails the non-empty check before the map branch is tried.
            let errs: Vec<String> = items.iter().filter_map(component_inner_error).collect();
            if errs.is_empty() {
                None
            } else {
                // The list branch's own `Failed to parse either. First:` above is the
                // outermost either level of the first (last-element) error, so that
                // error contributes the rest of its text only; the following element
                // errors keep their full either form (the `[1,2]` oracle).
                let joined = errs
                    .iter()
                    .rev()
                    .enumerate()
                    .map(|(i, e)| {
                        if i == 0 {
                            e.strip_prefix("Failed to parse either. First: ").unwrap_or(e)
                        } else {
                            e
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                Some(format!(
                    "Failed to parse either. First: Failed to parse either. First: Not a string; Second: Failed to parse either. First: {joined}; List must have contents; Second: Not a map: {}",
                    mc_nbt::snbt::to_snbt(tag)
                ))
            }
        }
        mc_nbt::Tag::Compound(map) => component_map_error(map),
        other => {
            let c = mc_nbt::snbt::to_snbt(other);
            Some(format!(
                "Failed to parse either. First: Failed to parse either. First: Not a string; Second: Not a list: {c}; Second: Not a map: {c}"
            ))
        }
    }
}

/// The parse-time check of the argument types whose Brigadier grammar the tree models exactly:
/// numbers with their bounds, `bool`, `time`, `gamemode` and the `minecraft:entity` selector's
/// `single` limit. A token that fails here is rejected like Brigadier rejects it, so a sibling
/// branch gets the line (`/time set noon` reaches the time-marker node) and the failure walk
/// reports this exact message. Other kinds accept any token; their handlers raise the parse
/// errors that need registries. `full` is the whole argument text (a selector may span tokens).
pub(crate) fn check_arg(arg: &ArgumentKind, tok: &str, start: usize, full: &str, selectors: bool) -> Result<(), SyntaxError> {
    match arg {
        ArgumentKind::Integer => int_arg(tok, start, i32::MIN, i32::MAX).map(drop),
        ArgumentKind::IntegerRange { min, max } => {
            int_arg(tok, start, min.unwrap_or(i32::MIN), max.unwrap_or(i32::MAX)).map(drop)
        }
        // `IntRange` (`score … matches`): `MinMaxBounds.Ints.fromReader`, `int_range_arg`.
        ArgumentKind::IntRange => int_range_arg(tok, start),
        // `FloatRange` (`execute … stopwatch <range>`): `MinMaxBounds.Floats.fromReader`, `float_range_arg`.
        ArgumentKind::FloatRange => float_range_arg(tok, start),
        // `UuidArgument.parse` (`UuidArgument`), `uuid_arg`.
        ArgumentKind::Uuid => uuid_arg(tok, start),
        // `SwizzleArgument.parse` (`coordinates/SwizzleArgument`), `swizzle_arg`.
        ArgumentKind::Swizzle => swizzle_arg(tok, start),
        // `HexColorArgument.parse` (`HexColorArgument`), `hex_color_arg`.
        ArgumentKind::HexColor => hex_color_arg(tok, start),
        // `BlockStateArgument.parse` / `BlockPredicateArgument.parse` (`BlockStateParser.parseForBlock`): an unknown
        // block, a bad property or a bad NBT compound is a parse error at the cursor vanilla reports, so the command
        // never reaches its handler. A `#tag` predicate is checked by the handler (its tag lookup).
        ArgumentKind::BlockState => world_cmds::parse_block_input(full, true)
            .map(drop)
            .map_err(|e| SyntaxError::new(e.key, e.args, start + e.at)),
        ArgumentKind::BlockPredicate if full.starts_with('#') => block_tag_predicate_arg(full, start),
        ArgumentKind::BlockPredicate if !full.starts_with('#') => world_cmds::parse_block_input(full, true)
            .map(drop)
            .map_err(|e| SyntaxError::new(e.key, e.args, start + e.at)),
        ArgumentKind::Double => double_arg(tok, start, -f64::MAX, f64::MAX).map(drop),
        ArgumentKind::DoubleRange { min, max } => {
            double_arg(tok, start, min.unwrap_or(-f64::MAX), max.unwrap_or(f64::MAX)).map(drop)
        }
        ArgumentKind::Float => float_arg(tok, start, f32::MIN, f32::MAX).map(drop),
        ArgumentKind::FloatMin { min } => float_arg(tok, start, *min, f32::MAX).map(drop),
        ArgumentKind::FloatBounded { min, max } => float_arg(tok, start, *min, *max).map(drop),
        ArgumentKind::Time { min } => time_arg(tok, start, *min).map(drop),
        ArgumentKind::Bool => bool_arg(tok, start).map(drop),
        // `ResourceKeyArgument.parse` and `ResourceLocationArgument.parse` (`Identifier.read`, no lookup at parse time):
        // the identifier's characters, then the separator. `Bad` reads no identifier characters, so it is the separator
        // error at its start.
        ArgumentKind::Dimension | ArgumentKind::ResourceKey { .. } | ArgumentKind::ResourceLocation => identifier_arg(tok, start),
        // `FunctionArgument.parse` (`FunctionArgument`): an optional `#`, then the identifier
        // (`Identifier.read` — an uppercase letter reads no identifier, so the separator error
        // sits where the identifier stood empty).
        ArgumentKind::ScheduledEvent | ArgumentKind::Function => match tok.strip_prefix('#') {
            Some(id) => identifier_arg(id, start + 1),
            None => identifier_arg(tok, start),
        },
        // `SlotArgument.parse` (`SlotRanges.read`, SlotArgument): the word, then its slot name. An unknown name is
        // `slot.unknown` at the word's end (`SlotRanges.read` throws after the word).
        ArgumentKind::ItemSlot => {
            let len = unquoted_len(tok);
            if item_cmds::slot_ids(&tok[..len]).is_err() {
                return Err(SyntaxError::new("slot.unknown", vec![tok[..len].to_string()], start + len));
            }
            expect_separator(tok, start, len)
        }
        // `CompoundTagArgument.parse` / `NbtTagArgument.parse` (`TagParser.parseAsArgument`): the SNBT value, read from the
        // argument's text (`full`, which spans the tokens the value covers). A compound argument that reads another tag is
        // `argument.nbt.expected.compound` at the value's end (`TagParser.castToCompoundOrThrow`).
        ArgumentKind::NbtCompound | ArgumentKind::NbtTag => {
            let text = if full.is_empty() { tok } else { full };
            let (tag, used) = mc_nbt::snbt::parse_prefix(text)
                .map_err(|e| SyntaxError::new(VERBATIM_KEY, vec![snbt_error_message(e.message)], start + e.pos))?;
            if matches!(arg, ArgumentKind::NbtCompound) && !matches!(tag, mc_nbt::Tag::Compound(_)) {
                return Err(SyntaxError::new("argument.nbt.expected.compound", Vec::new(), start + used));
            }
            expect_separator(text, start, used)
        }
        // `NbtPathArgument.parse` (NbtPathArgument): the path's nodes, read over the argument's text (`full`, which
        // spans the SNBT of a `{…}` node). The path ends at a space, so only its own errors can fail here. `full` is
        // the line's suffix from `start` (`try_child`), so `start + text.len()` is the line's length — the absolute
        // end the unguarded peek after `[` is measured against (the empty-`full` diagnostic reads empty text).
        ArgumentKind::NbtPath => {
            let text = if full.is_empty() { tok } else { full };
            nbt_path_arg::path_extent(text, start, start + text.len())
                .map(drop)
                .map_err(|(message, at)| SyntaxError::new(VERBATIM_KEY, vec![message], start + at))
        }
        // `ItemParser` (ItemParser): the id and its `[…]` component list, read from the argument's whole text
        // (`full`, which spans the brackets). An empty `full` is the bare token.
        ArgumentKind::Item => {
            let text = if full.is_empty() { tok } else { full };
            // Only the syntax error for a repeated component has no cursor.
            // Completions still need the exact end of the component name.
            let used = item_cmds::item_stack_extent(text).map_err(|(key, args, at)| {
                let cursor = if key == "arguments.item.component.repeated" {
                    crate::ast::NO_CURSOR
                } else {
                    start + at
                };
                SyntaxError::new(key, args, cursor)
            })?;
            expect_separator(text, start, used)
        }
        // `ItemPredicateArgument.parse`: the predicate's own grammar, with the error at the cursor the parser stood on.
        ArgumentKind::ItemPredicate => item_predicate::parse_at(full)
            .map(drop)
            .map_err(|(message, at)| SyntaxError::new(VERBATIM_KEY, vec![message], start + at)),
        ArgumentKind::ContextFloatProvider | ArgumentKind::ContextIntProvider => {
            let float = matches!(arg, ArgumentKind::ContextFloatProvider);
            if tok.parse::<mc_protocol::Identifier>().is_ok() {
                provider_id_arg(tok, start, float)
            } else {
                let text = if full.is_empty() { tok } else { full };
                context_provider_inline(text, start, float)
            }
        }
        ArgumentKind::Gamemode => gamemode_arg(tok, start).map(drop),
        ArgumentKind::SwingAnimation => swing_animation_arg(tok, start).map(drop),
        // `EntitySelectorParser.parse` (`EntitySelectorParser`): a selector needs `allowSelectors` —
        // `COMMANDS_ENTITY_SELECTORS`, which `LevelBasedPermissionSet` grants from gamemasters up
        // (`LevelBasedPermissionSet`) and Paper's `hasPermission` extends to holders of
        // `minecraft.command.selector`. The error sits on the `@`.
        ArgumentKind::Entity { .. } | ArgumentKind::ScoreHolder | ArgumentKind::ScoreHolderOne if tok.starts_with('@') && !selectors => {
            Err(SyntaxError::new("argument.entity.selector.not_allowed", Vec::new(), start))
        }
        // `ScoreHolderArgument.parse` (`ScoreHolderArgument`): a `@` token is a selector, read by the same parser as
        // `minecraft:entity`; any other word is a score holder name.
        ArgumentKind::ScoreHolder | ArgumentKind::ScoreHolderOne if tok.starts_with('@') => {
            let text = if full.is_empty() { tok } else { full };
            match selectors::EntitySelector::parse_at_len(text) {
                Ok((selector, used)) => {
                    if matches!(arg, ArgumentKind::ScoreHolderOne) && selector.max_results() > 1 {
                        Err(SyntaxError::new("argument.entity.toomany", Vec::new(), start + used))
                    } else if used < text.len() {
                        Err(SyntaxError::new("command.expected.separator", Vec::new(), start + used))
                    } else {
                        Ok(())
                    }
                }
                Err((message, at)) => Err(SyntaxError::new(VERBATIM_KEY, vec![message], start + at)),
            }
        }
        // `GameProfileArgument.parse` (`GameProfileArgument`): a `@` token is a selector
        // (with selectors allowed, like `minecraft:entity`), and one that includes entities
        // is `argument.player.entities` at the selector's end; any other token is the
        // unquoted name/UUID word.
        ArgumentKind::GameProfile => {
            let text = if full.is_empty() { tok } else { full };
            if !text.starts_with('@') {
                return expect_separator(tok, start, unquoted_len(tok));
            }
            if !selectors {
                return Err(SyntaxError::new("argument.entity.selector.not_allowed", Vec::new(), start));
            }
            let (sel, used) = match selectors::EntitySelector::parse_at_len(text) {
                Ok(parsed) => parsed,
                Err((message, at)) => return Err(SyntaxError::new(VERBATIM_KEY, vec![message], start + at)),
            };
            if sel.includes_entities() {
                return Err(SyntaxError::new("argument.player.entities", Vec::new(), start + used));
            }
            if used < text.len() {
                return Err(SyntaxError::new("command.expected.separator", Vec::new(), start + used));
            }
            Ok(())
        }
        // `MessageArgument.parse` (`MessageArgument`): the rest of the line as text and
        // selector components. With selectors allowed, a malformed selector component
        // (`@e[`, `@a[limit=0]`) is a parse error; without them the text is literal.
        ArgumentKind::Message => {
            if !selectors {
                return Ok(());
            }
            let text = if full.is_empty() { tok } else { full };
            match selectors::message_error(text) {
                Some((message, at)) => Err(SyntaxError::new(VERBATIM_KEY, vec![message], start + at)),
                None => Ok(()),
            }
        }
        // `StringArgumentType.word` (`StringReader.readUnquotedString`): the word ends at
        // the first character outside the unquoted set, and what follows it must be the
        // argument separator (`bad!name` is the word `bad` and trailing data at `!`).
        ArgumentKind::Word => expect_separator(tok, start, unquoted_len(tok)),
        // A quoted phrase may escape only its opening delimiter and the backslash.
        ArgumentKind::Phrase => {
            let text = if full.is_empty() { tok } else { full };
            let Some(quote @ ('"' | '\'')) = text.chars().next() else {
                return expect_separator(text, start, unquoted_len(text));
            };
            let mut esc = false;
            let mut closed = None;
            for (i, c) in text.char_indices().skip(1) {
                if esc {
                    if c != quote && c != '\\' {
                        return Err(SyntaxError::new(
                            VERBATIM_KEY,
                            vec![format!("Invalid escape sequence '\\{c}' in quoted string")],
                            start + i,
                        ));
                    }
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == quote {
                    closed = Some(i + 1);
                    break;
                }
            }
            match closed {
                Some(end) => expect_separator(text, start, end),
                None => Err(SyntaxError::new(VERBATIM_KEY, vec!["Unclosed quoted string".to_string()], start + text.len())),
            }
        }
        ArgumentKind::Entity { single, players_only } => {
            // `EntityArgument.parse` (`EntityArgument`): a single-target selector with more than one
            // result, then a player-only argument given a selector that includes entities (other than `@s`). Both
            // errors put the cursor at 0 (`reader.setCursor(0)`, so `<--[HERE]` sits at the line start).
            // `EntitySelectorParser.parse`: a player name is not a selector; it is read by
            // `parseNameOrUUID` and validated there, and a selector's own error sits at the
            // cursor the parser stopped on.
            let text = if full.is_empty() { tok } else { full };
            if !text.starts_with('@') {
                entity_name_arg(text, start)?;
                if *players_only && tok.len() > 16 {
                    return Err(SyntaxError::new("argument.player.entities", Vec::new(), 0));
                }
                return Ok(());
            }
            let (sel, used) = match selectors::EntitySelector::parse_at_len(text) {
                Ok(parsed) => parsed,
                Err((message, at)) => return Err(SyntaxError::new(VERBATIM_KEY, vec![message], start + at)),
            };
            if *single && sel.max_results() > 1 {
                let key = if *players_only { "argument.player.toomany" } else { "argument.entity.toomany" };
                return Err(SyntaxError::new(key, Vec::new(), 0));
            }
            if *players_only && sel.includes_entities() && !sel.is_self_selector() {
                return Err(SyntaxError::new("argument.player.entities", Vec::new(), 0));
            }
            // The selector read cleanly: trailing characters are the dispatcher's separator error.
            if used < text.len() {
                return Err(SyntaxError::new("command.expected.separator", Vec::new(), start + used));
            }
            Ok(())
        }
        // `ObjectiveCriteriaArgument.parse` (ObjectiveCriteriaArgument): the word up to the space, then
        // `ObjectiveCriteria.byName`; an unknown name is `argument.criteria.invalid` with the cursor at the token start.
        ArgumentKind::ObjectiveCriteria => beichen_state::scoreboard::Criteria::by_name(tok)
            .map(drop)
            .ok_or_else(|| SyntaxError::new("argument.criteria.invalid", vec![tok.to_string()], start)),
        // `ScoreboardSlotArgument.parse` (ScoreboardSlotArgument): `readUnquotedString`, then `DisplaySlot`
        // by name; an unknown name is `argument.scoreboardDisplaySlot.invalid` with the cursor after the word.
        ArgumentKind::ScoreboardSlot => {
            let len = unquoted_len(tok);
            let word = &tok[..len];
            if !beichen_state::scoreboard::DISPLAY_SLOT_NAMES.contains(&word) {
                return Err(SyntaxError::new("argument.scoreboardDisplaySlot.invalid", vec![word.to_string()], start + len));
            }
            expect_separator(tok, start, len)
        }
        // `TeamColorArgument.parse` (TeamColorArgument): `readUnquotedString`, then `TeamColor.byName`; an
        // unknown name is `argument.color.invalid` with the cursor after the word.
        ArgumentKind::TeamColor => {
            let len = unquoted_len(tok);
            let word = &tok[..len];
            if !beichen_state::scoreboard::TEAM_COLOR_NAMES.contains(&word) {
                return Err(SyntaxError::new("argument.color.invalid", vec![word.to_string()], start + len));
            }
            expect_separator(tok, start, len)
        }
        // `EntityAnchorArgument.parse` (`EntityAnchorArgument`): `readUnquotedString`, then feet/eyes;
        // anything else is `argument.anchor.invalid` at the token's start.
        ArgumentKind::EntityAnchor => {
            let len = unquoted_len(tok);
            let word = &tok[..len];
            if !matches!(word, "feet" | "eyes") {
                return Err(SyntaxError::new("argument.anchor.invalid", vec![word.to_string()], start));
            }
            expect_separator(tok, start, len)
        }
        // `HeightmapArgument.parse` (`HeightmapTypeArgument`): `readUnquotedString`, then the heightmap
        // types by name; anything else is "Invalid value" with the cursor after the word.
        ArgumentKind::Heightmap => {
            const HEIGHTMAPS: &[&str] = &[
                "world_surface",
                "world_surface_wg",
                "motion_blocking",
                "motion_blocking_no_leaves",
                "ocean_floor",
                "ocean_floor_wg",
            ];
            let len = unquoted_len(tok);
            let word = &tok[..len];
            if !HEIGHTMAPS.contains(&word) {
                return Err(SyntaxError::new(VERBATIM_KEY, vec![format!("Invalid value '{word}'")], start + len));
            }
            expect_separator(tok, start, len)
        }
        // `OperationArgument.parse` (`OperationArgument`): the operator word, one of the nine scoreboard
        // operations; anything else is "Invalid operation" with no reader cursor.
        ArgumentKind::Operation => {
            const OPERATIONS: &[&str] = &["=", "+=", "-=", "*=", "/=", "%=", "<", ">", "><"];
            if !OPERATIONS.contains(&tok) {
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec!["Invalid operation".to_string()],
                    crate::ast::NO_CURSOR,
                ));
            }
            Ok(())
        }
        // `TemplateMirrorArgument` / `TemplateRotationArgument`: the fixed word, else "Invalid value"
        // with the cursor after the word.
        ArgumentKind::TemplateMirror | ArgumentKind::TemplateRotation => {
            let words: &[&str] = match arg {
                ArgumentKind::TemplateMirror => &["none", "left_right", "front_back"],
                _ => &["none", "clockwise_90", "180", "counterclockwise_90"],
            };
            let len = unquoted_len(tok);
            let word = &tok[..len];
            if !words.contains(&word) {
                return Err(SyntaxError::new(VERBATIM_KEY, vec![format!("Invalid value '{word}'")], start + len));
            }
            expect_separator(tok, start, len)
        }
        // `ComponentArgument.textComponent` / `StyleArgument.style`: the SNBT value (`TagParser` over the
        // argument's text), then its codec — a component that does not read is "Invalid chat component
        // '<codec error>'" and a style that is not a style map "Invalid style '<codec error>'", both at
        // the token's start; the SNBT grammar's own errors sit where the grammar stopped.
        ArgumentKind::Component => {
            let text = if full.is_empty() { tok } else { full };
            let (tag, used) = mc_nbt::snbt::parse_prefix(text)
                .map_err(|e| SyntaxError::new(VERBATIM_KEY, vec![snbt_error_message(e.message)], start + e.pos))?;
            if let Some(inner) = component_inner_error(&tag) {
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec![format!("Invalid chat component '{inner}'")],
                    start,
                ));
            }
            expect_separator(text, start, used)
        }
        ArgumentKind::Style => {
            let text = if full.is_empty() { tok } else { full };
            let (tag, used) = mc_nbt::snbt::parse_prefix(text)
                .map_err(|e| SyntaxError::new(VERBATIM_KEY, vec![snbt_error_message(e.message)], start + e.pos))?;
            match &tag {
                mc_nbt::Tag::Compound(map) => {
                    if let Some(inner) = style_inner_error(map) {
                        return Err(SyntaxError::new(VERBATIM_KEY, vec![format!("Invalid style '{inner}'")], start));
                    }
                }
                other => {
                    return Err(SyntaxError::new(
                        VERBATIM_KEY,
                        vec![format!("Invalid style 'Not a map: {}'", mc_nbt::snbt::to_snbt(other))],
                        start,
                    ));
                }
            }
            expect_separator(text, start, used)
        }
        _ => Ok(()),
    }
}

/// `StringReader.readInt|readDouble` at `pos` of `s` (the rest of the line): the number's end. An empty number is
/// `parsing.<kind>.expected` at `pos`, an unparsable one `parsing.<kind>.invalid` with the cursor reset to `pos`.
fn coord_number(s: &str, pos: usize, int: bool) -> Result<usize, SyntaxError> {
    let len = number_len(&s[pos..]);
    let number = &s[pos..pos + len];
    let (expected, invalid) = if int {
        ("parsing.int.expected", "parsing.int.invalid")
    } else {
        ("parsing.double.expected", "parsing.double.invalid")
    };
    if number.is_empty() {
        return Err(SyntaxError::new(expected, Vec::new(), pos));
    }
    let parsed = if int { number.parse::<i32>().is_ok() } else { number.parse::<f64>().is_ok() };
    if !parsed {
        return Err(SyntaxError::new(invalid, vec![number.to_string()], pos));
    }
    Ok(pos + len)
}

/// `WorldCoordinate.parseInt` / `parseDouble` (WorldCoordinate) at `pos` of `s`: the end of one
/// coordinate. A `~` makes it relative and then reads a double; an empty value is 0.
fn world_coord(s: &str, pos: usize, int: bool) -> Result<usize, SyntaxError> {
    if s[pos..].starts_with('^') {
        return Err(SyntaxError::new("argument.pos.mixed", Vec::new(), pos));
    }
    if pos >= s.len() {
        let key = if int { "argument.pos.missing.int" } else { "argument.pos.missing.double" };
        return Err(SyntaxError::new(key, Vec::new(), pos));
    }
    let (relative, at) = if s.as_bytes()[pos] == b'~' { (true, pos + 1) } else { (false, pos) };
    if at < s.len() && s.as_bytes()[at] != b' ' {
        // `parseInt` reads an absolute value as an integer, everything else as a double.
        return coord_number(s, at, int && !relative);
    }
    Ok(at)
}

/// `WorldCoordinates.parseInt` / `parseDouble` (WorldCoordinates) on `s` from `pos`: three
/// single-space-separated coordinates. A missing separator or value is `argument.pos3d.incomplete` at `pos`.
fn world_coords(s: &str, pos: usize, int: bool) -> Result<usize, SyntaxError> {
    let x = world_coord(s, pos, int)?;
    if s.as_bytes().get(x) == Some(&b' ') {
        let y = world_coord(s, x + 1, int)?;
        if s.as_bytes().get(y) == Some(&b' ') {
            return world_coord(s, y + 1, int);
        }
    }
    Err(SyntaxError::new("argument.pos3d.incomplete", Vec::new(), pos))
}

/// `LocalCoordinates.readDouble` (LocalCoordinates) at `at`: each component starts with `^`, and a
/// component that does not is `argument.pos.mixed` at the argument's start (`start`).
fn local_coord(s: &str, at: usize, start: usize) -> Result<usize, SyntaxError> {
    if at >= s.len() {
        return Err(SyntaxError::new("argument.pos.missing.double", Vec::new(), at));
    }
    if s.as_bytes()[at] != b'^' {
        return Err(SyntaxError::new("argument.pos.mixed", Vec::new(), start));
    }
    let next = at + 1;
    if next < s.len() && s.as_bytes()[next] != b' ' {
        return coord_number(s, next, false);
    }
    Ok(next)
}

/// `LocalCoordinates.parse` (LocalCoordinates) on `s` from `pos`.
fn local_coords(s: &str, pos: usize) -> Result<usize, SyntaxError> {
    let x = local_coord(s, pos, pos)?;
    if s.as_bytes().get(x) == Some(&b' ') {
        let y = local_coord(s, x + 1, pos)?;
        if s.as_bytes().get(y) == Some(&b' ') {
            return local_coord(s, y + 1, pos);
        }
    }
    Err(SyntaxError::new("argument.pos3d.incomplete", Vec::new(), pos))
}

/// `Vec3Argument.parse` / `BlockPosArgument.parse` (Vec3Argument, BlockPosArgument) on `s`
/// (from its first coordinate): a `^` starts local coordinates, anything else world coordinates (`int` for block positions).
pub(crate) fn coordinates_end(s: &str, int: bool) -> Result<usize, SyntaxError> {
    if s.starts_with('^') {
        local_coords(s, 0)
    } else {
        world_coords(s, 0, int)
    }
}

/// `Vec2Argument.parse` / `RotationArgument.parse` / `ColumnPosArgument.parse` (two coordinates separated by one
/// space, `Vec2Argument`, `RotationArgument`, `ColumnPosArgument`): a missing second
/// value or separator is `incomplete` at the start.
pub(crate) fn two_coords(s: &str, int: bool, incomplete: &'static str, local: bool) -> Result<usize, SyntaxError> {
    if local && s.starts_with('^') {
        let x = local_coord(s, 0, 0)?;
        if s.as_bytes().get(x) == Some(&b' ') {
            return local_coord(s, x + 1, 0);
        }
        return Err(SyntaxError::new(incomplete, Vec::new(), 0));
    }
    let x = world_coord(s, 0, int)?;
    if s.as_bytes().get(x) == Some(&b' ') {
        return world_coord(s, x + 1, int);
    }
    Err(SyntaxError::new(incomplete, Vec::new(), 0))
}

/// Read one coordinate argument at the head of the line from `tok_start` with `grammar` (which reads from the start of
/// its text) and return the number of tokens it spans. The grammar's errors move to the line's cursors; a token that
/// follows the argument without a space is `command.expected.separator`.
fn coordinate_tokens(line: &str, tok_start: usize, grammar: impl Fn(&str) -> Result<usize, SyntaxError>) -> Result<usize, SyntaxError> {
    let s = &line[tok_start..];
    let end = grammar(s).map_err(|mut e| {
        e.cursor += tok_start;
        e
    })?;
    // `CommandDispatcher.parseNodes`: an argument must be followed by a space or the end of the input.
    if end < s.len() && s.as_bytes()[end] != b' ' {
        return Err(SyntaxError::new("command.expected.separator", Vec::new(), tok_start + end));
    }
    Ok(s[..end].split_whitespace().count())
}

/// The byte offset of `tok` (a slice of `line`, as `split_whitespace` yields) in `line`.
pub(crate) fn offset_in(line: &str, tok: &str) -> usize {
    tok.as_ptr() as usize - line.as_ptr() as usize
}

/// `TeleportCommand.formatDouble` (TeleportCommand): `String.format("%f")`.
pub(crate) fn format_double(v: f64) -> String {
    format!("{v:.6}")
}

/// `String.format(Locale.ROOT, "%.<digits>f", value)` — Java rounds the decimal representation
/// half *up*, while Rust's `{:.n}` rounds half to even, so round the scaled value first.
pub(crate) fn fixed(value: f64, digits: u32) -> String {
    // `Formatter` prints a non-finite double as its name: `Infinity`, `-Infinity`, `NaN`.
    if !value.is_finite() {
        return if value.is_nan() {
            "NaN".into()
        } else if value > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    let factor = 10f64.powi(digits as i32);
    let scaled = value * factor;
    let rounded = (scaled.abs() + 0.5).floor() as i64;
    let negative = value < 0.0;
    if digits == 0 {
        return format!("{s}{n}", s = if negative { "-" } else { "" }, n = rounded);
    }
    let base = factor as i64;
    let int_part = rounded / base;
    let frac = rounded % base;
    format!(
        "{s}{int_part}.{frac:0>width$}",
        s = if negative { "-" } else { "" },
        width = digits as usize
    )
}

/// `Double.toString` for the magnitudes the border bounds quote: Java switches to scientific at
/// 1e7 (`Double.toString(59999968.0)` → `5.9999968E7`), Rust's `{}` never does.
pub(crate) fn sci_double(value: f64) -> String {
    let e = format!("{value:e}");
    let (mantissa, exp) = e.split_once('e').unwrap_or((e.as_str(), "0"));
    let mantissa = if mantissa.contains('.') { mantissa.to_string() } else { format!("{mantissa}.0") };
    format!("{mantissa}E{exp}")
}

/// `Double.toString` (a `double` translation argument, `String.valueOf`): plain decimal in
/// `[1e-3, 1e7)` and `0`, scientific beyond (`sci_double`), always with a decimal point.
pub(crate) fn java_double(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let magnitude = value.abs();
    if magnitude == 0.0 || (1e-3..1e7).contains(&magnitude) {
        format!("{value:?}")
    } else {
        sci_double(value)
    }
}

/// `Float.toString` — plain below magnitude 1e7, scientific beyond, always with a decimal point.
pub(crate) fn java_float(value: f32) -> String {
    let magnitude = value.abs();
    if magnitude != 0.0 && (magnitude < 1e-3 || magnitude >= 1e7) {
        let e = format!("{value:e}");
        let (mantissa, exp) = e.split_once('e').unwrap_or((e.as_str(), "0"));
        let mantissa = if mantissa.contains('.') { mantissa.to_string() } else { format!("{mantissa}.0") };
        return format!("{mantissa}E{exp}");
    }
    let s = format!("{value:?}");
    if s.contains('.') || s.contains('e') || s.contains("inf") || s.contains("NaN") {
        s
    } else {
        format!("{s}.0")
    }
}

/// `TimeArgument.time()` read in a handler ([`time_arg`], minimum 0).
pub(crate) fn time_at(ctx: &CommandCtx, at: usize) -> Result<i32, String> {
    time_at_min(ctx, at, 0)
}

/// [`time_at`] with the argument node's declared minimum (`TimeArgument.time(min)`:
/// `ticks < this.minimum` is `argument.time.tick_count_too_low`), for nodes the tree does not
/// declare as [`ArgumentKind::Time`].
pub(crate) fn time_at_min(ctx: &CommandCtx, at: usize, min: i32) -> Result<i32, String> {
    time_arg(&ctx.parsed.args[at], ctx.arg_start(at), min).map_err(|e| e.render(&ctx.line))
}

/// `SwingAnimationArgument.getSwingAnimationType` read in a handler ([`swing_animation_arg`]).
pub(crate) fn swing_animation_at(
    ctx: &CommandCtx,
    at: usize,
) -> Result<mc_rules::spear::SwingAnimationType, String> {
    swing_animation_arg(&ctx.parsed.args[at], ctx.arg_start(at)).map_err(|e| e.render(&ctx.line))
}

/// `DoubleArgumentType.double(min, max)` read in a handler ([`double_arg`]).
pub(crate) fn double_at(ctx: &CommandCtx, at: usize, min: f64, max: f64) -> Result<f64, String> {
    double_arg(&ctx.parsed.args[at], ctx.arg_start(at), min, max).map_err(|e| e.render(&ctx.line))
}

/// `FloatArgumentType.floatArg(min)` read in a handler ([`float_arg`]).
pub(crate) fn float_at(ctx: &CommandCtx, at: usize, min: f32) -> Result<f32, String> {
    float_in(ctx, at, min, f32::MAX)
}

/// `FloatArgumentType.floatArg(min, max)` read in a handler ([`float_arg`]).
pub(crate) fn float_in(ctx: &CommandCtx, at: usize, min: f32, max: f32) -> Result<f32, String> {
    float_arg(&ctx.parsed.args[at], ctx.arg_start(at), min, max).map_err(|e| e.render(&ctx.line))
}

/// `IntegerArgumentType.integer(min)` read in a handler ([`int_arg`]).
pub(crate) fn int_min_at(ctx: &CommandCtx, at: usize, min: i32) -> Result<i32, String> {
    int_at(ctx, at, min, i32::MAX)
}

/// `IntegerArgumentType.integer(min, max)` read in a handler ([`int_arg`]).
pub(crate) fn int_at(ctx: &CommandCtx, at: usize, min: i32, max: i32) -> Result<i32, String> {
    int_arg(&ctx.parsed.args[at], ctx.arg_start(at), min, max).map_err(|e| e.render(&ctx.line))
}

/// `GameModeArgument.getGameMode` ([`gamemode_arg`]).
pub(crate) fn gamemode_at(ctx: &CommandCtx, at: usize) -> Result<i32, String> {
    gamemode_arg(&ctx.parsed.args[at], ctx.arg_start(at)).map_err(|e| e.render(&ctx.line))
}

/// `ResourceArgument` / `ResourceKeyArgument` read in a handler, for a registry the tree
/// cannot look up at parse time: `Identifier.read` takes the identifier characters
/// (`a-z 0-9 _ - . : /`, `Identifier.isAllowedInIdentifier`) and defaults the namespace to
/// `minecraft`, then the lookup fails with `argument.resource.not_found` `(id, registry)`
/// (`ResourceArgument`) at the cursor after the identifier; a known id
/// followed by other characters is the separator error. Returns the namespaced id.
pub(crate) fn resource_at(
    ctx: &CommandCtx,
    at: usize,
    registry: &str,
    exists: impl Fn(&str) -> bool,
) -> Result<String, String> {
    let tok = &ctx.parsed.args[at];
    let start = ctx.arg_start(at);
    let len = identifier_len(tok);
    let id = player_cmds::namespaced(&tok[..len]);
    if !exists(&id) {
        return Err(parse_error(ctx, start + len, "argument.resource.not_found", &[&id, registry]));
    }
    expect_separator(tok, start, len).map_err(|e| e.render(&ctx.line))?;
    Ok(id)
}

/// `Vec2Argument.getVec2` — the two world coordinates resolved against the source position with
/// the center correction `vec2()` requests (`Vec2Argument`, `WorldCoordinate`).
pub(crate) fn vec2_at(ctx: &CommandCtx, at: usize) -> Result<(f64, f64), String> {
    let (sx, _, sz) = ctx.source_position();
    let x = parse_world_coord(&ctx.parsed.args[at], true)?.resolve(sx)?;
    let z = parse_world_coord(&ctx.parsed.args[at + 1], true)?.resolve(sz)?;
    Ok((x, z))
}

/// `EntityArgument.players()` + `getPlayers` (`EntityArgument`):
/// the matches that are players (a selector may also match mobs — they are
/// dropped), or `argument.entity.notfound.player`.
pub(crate) fn players_targets(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<i32>, String> {
    let ids = resolve_entities(ctx, raw)?;
    let out: Vec<i32> =
        ids.into_iter().filter(|id| ctx.server.players().players.contains_key(id)).collect();
    if out.is_empty() {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    Ok(out)
}

/// Unicode case-insensitive equality with a zero-allocation ASCII fast path.
#[inline]
pub fn eq_ignore_case_unicode(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// Unicode case-insensitive prefix check with a zero-allocation ASCII fast path.
#[inline]
pub fn starts_with_ignore_case_unicode(haystack: &str, prefix: &str) -> bool {
    if haystack.is_ascii() && prefix.is_ascii() {
        haystack.len() >= prefix.len()
            && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    } else {
        haystack.to_lowercase().starts_with(&prefix.to_lowercase())
    }
}

impl Dispatcher {
    pub fn new() -> Self {
        let mut d = Self {
            nodes: vec![Node {
                kind: NodeKind::Literal(String::new()),
                children: Vec::new(),
                op: 0,
                executable: false,
                redirect: None,
                suggestion: None,
                permission: None,
                plugin_permission: None,
                restricted: false,
                suggest: None,
                wire: None,
            }],
            roots: Vec::new(),
            handlers: HashMap::new(),
            execute_root: None,
            return_run: None,
            permission_nodes: Vec::new(),
            parse_registries: std::sync::RwLock::new(std::sync::Arc::new(ParseRegistries::vanilla())),
            fn_line_cache: std::sync::RwLock::default(),
            slot_spec_cache: std::sync::RwLock::default(),
            item_pred_cache: std::sync::RwLock::default(),
        };
        d.register_builtins();
        d
    }

    /// Whether this dispatcher is an empty placeholder (`Dispatcher::default()`).
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Clone the shared datapack parse registries handle.
    pub fn parse_registries(&self) -> std::sync::Arc<ParseRegistries> {
        self.parse_registries.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replace the shared datapack parse registries handle directly.
    pub fn set_parse_registries_arc(&self, registries: std::sync::Arc<ParseRegistries>) {
        *self.parse_registries.write().unwrap_or_else(|e| e.into_inner()) = registries;
    }

    /// `reload_functions` hands the parser the registries of the datapacks it just loaded.
    pub fn set_parse_registries(&self, registries: ParseRegistries) {
        *self.parse_registries.write().unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(registries);
        self.clear_parse_caches();
    }

    /// Drop cached function lines, slot specs, and item predicates (called on datapack reload).
    pub(crate) fn clear_parse_caches(&self) {
        self.fn_line_cache.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.slot_spec_cache.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.item_pred_cache.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Parse a plain `.mcfunction` line, reusing a bounded per-`Dispatcher` cache
    /// cleared on datapack reload. Only valid (`p.ok`) parses are cached.
    pub(crate) fn cached_parse_line(&self, line: &str) -> Option<Parsed> {
        const CAP: usize = 16_384;
        if let Some(hit) = self
            .fn_line_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(line)
            .cloned()
        {
            return Some(hit);
        }
        let parsed = self.parse(line).filter(|p| p.ok)?;
        let mut cache = self.fn_line_cache.write().unwrap_or_else(|e| e.into_inner());
        if cache.len() < CAP {
            cache.insert(line.to_string(), parsed.clone());
        }
        Some(parsed)
    }

    /// Parse a slot selector spec (`execute if items` / `if slots`), reusing a bounded cache.
    pub(crate) fn cached_slot_spec(
        &self,
        raw: &str,
    ) -> Result<std::sync::Arc<crate::item_slots::SlotSpec>, String> {
        const CAP: usize = 2_048;
        if let Some(hit) = self
            .slot_spec_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(raw)
            .cloned()
        {
            return Ok(hit);
        }
        let spec = std::sync::Arc::new(crate::item_slots::parse_spec(raw)?);
        let mut cache = self.slot_spec_cache.write().unwrap_or_else(|e| e.into_inner());
        if cache.len() < CAP {
            cache.insert(raw.to_string(), std::sync::Arc::clone(&spec));
        }
        Ok(spec)
    }

    /// Parse an item predicate (`execute if items`), reusing a bounded cache.
    pub(crate) fn cached_item_predicate(
        &self,
        raw: &str,
    ) -> Result<std::sync::Arc<crate::item_predicate::ItemPredicate>, String> {
        const CAP: usize = 4_096;
        if let Some(hit) = self
            .item_pred_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(raw)
            .cloned()
        {
            return Ok(hit);
        }
        let pred = std::sync::Arc::new(crate::item_predicate::parse(raw)?);
        let mut cache = self.item_pred_cache.write().unwrap_or_else(|e| e.into_inner());
        if cache.len() < CAP {
            cache.insert(raw.to_string(), std::sync::Arc::clone(&pred));
        }
        Ok(pred)
    }

    /// `check_arg` plus the registry lookups of [`ParseRegistries`]. A `minecraft:resource` /
    /// `resource_key` / `resource_or_tag(_key)` id is read and looked up while parsing
    /// (`ResourceArgument` / `ResourceKeyArgument` / `ResourceOrTagArgument`: an empty read is
    /// `minecraft:`, so an unknown id fails at its end; an unknown `#tag` is
    /// `argument.resource_tag.not_found`), and a `minecraft:item_modifier` / `predicate` /
    /// `loot_table` / `feature` id that is the whole token and names no element is
    /// `argument.resource_or_id.no_such_element` at the id's end
    /// (`ResourceOrIdArgument.ReferenceResult.parse`). A token that reads no identifier at all
    /// (`Bad`) is read as an SNBT string and fails the codec as "Not a map". An inline `{…}`
    /// value is left to the handler, except the particle's typed options, whose required keys
    /// the codec checks while parsing (`ParticleArgument`).
    fn check_arg_at(&self, arg: &ArgumentKind, tok: &str, start: usize, full: &str, selectors: bool) -> Result<(), SyntaxError> {
        match arg {
            ArgumentKind::Resource { registry } | ArgumentKind::ResourceKey { registry } => {
                return self.check_resource(registry, tok, start, false);
            }
            ArgumentKind::ResourceOrTag { registry } | ArgumentKind::ResourceOrTagKey { registry } => {
                return self.check_resource(registry, tok, start, true);
            }
            ArgumentKind::Feature => return self.check_feature(tok, start, full),
            ArgumentKind::Particle => return self.check_particle(tok, start, full),
            _ => {}
        }
        check_arg(arg, tok, start, full, selectors)?;
        // An inline SNBT value of a `ResourceOrIdArgument` is decoded by its codec while
        // parsing (`ResourceOrIdArgument.ReferenceResult.parse`), not by the handler: a
        // loot predicate / item modifier / dialog that does not read is a parse error.
        {
            let text = if full.is_empty() { tok } else { full };
            match arg {
                ArgumentKind::LootPredicate if text.starts_with('{') || text.starts_with('[') => {
                    return inline_predicate_arg(text, start);
                }
                ArgumentKind::LootModifier | ArgumentKind::SlotSource if text.starts_with('{') || text.starts_with('[') => {
                    return inline_collection_arg(arg, text, start);
                }
                // An inline loot table reads its SNBT while parsing
                // (`ResourceOrIdArgument.ReferenceResult.parse`): a grammar failure
                // is the SNBT error, a non-compound is "Not a map" at its end; the
                // table codec's own verdict is the handler's.
                ArgumentKind::LootTable if text.starts_with('{') || text.starts_with('[') => {
                    let (tag, used) = snbt_prefix(text, start)?;
                    if !matches!(tag, mc_nbt::Tag::Compound(_)) {
                        let compact = mc_nbt::snbt::to_snbt(&tag);
                        return Err(structure_error(format!("Not a map: {compact}"), start, used));
                    }
                    return expect_separator(text, start, used);
                }
                ArgumentKind::SlotSource if item_cmds::slot_ids(tok).is_ok() => return Ok(()),
                ArgumentKind::Dialog if text.starts_with('{') || identifier_len(tok) == 0 => {
                    return inline_dialog_arg(text, tok, start);
                }
                _ => {}
            }
        }
        let (registry, key) = match arg {
            ArgumentKind::Dialog => ("minecraft:dialog", "argument.resource_or_id.no_such_element"),
            ArgumentKind::LootModifier => ("minecraft:item_modifier", "argument.resource_or_id.no_such_element"),
            ArgumentKind::SlotSource => ("minecraft:slot_source", "argument.resource_or_id.no_such_element"),
            ArgumentKind::LootPredicate => ("minecraft:predicate", "argument.resource_or_id.no_such_element"),
            ArgumentKind::LootTable => ("minecraft:loot_table", "argument.resource_or_id.no_such_element"),
            _ => return Ok(()),
        };
        if tok.starts_with('{') {
            return Ok(());
        }
        let len = identifier_len(tok);
        if len == 0 {
            // The SNBT string read (`ResourceOrIdArgument`): the codec fails at the
            // string's end. A loot-modifier value tries the map, tag-id, list and
            // map codecs in turn (`ItemModifier`'s dispatch), the others the map alone.
            let word = &tok[..unquoted_len(tok)];
            let detail = if matches!(arg, ArgumentKind::LootModifier) {
                format!(
                    "Failed to parse either. First: Not a map: \"{word}\"; Second: Failed to parse either. First: Not a tag id; Second: Failed to parse either. First: Not a list: \"{word}\"; Second: Not a map: \"{word}\""
                )
            } else {
                format!("Not a map: \"{word}\"")
            };
            return Err(SyntaxError::new(
                VERBATIM_KEY,
                vec![format!("Failed to parse structure: {detail}")],
                start + word.len(),
            ));
        }
        if len != tok.len() {
            return expect_separator(tok, start, len);
        }
        let id = player_cmds::namespaced(tok);
        let registries = self.parse_registries();
        let known = match arg {
            ArgumentKind::Dialog => registries.dialogs.contains(&id),
            ArgumentKind::LootModifier => registries.item_modifiers.contains(&id),
            ArgumentKind::LootPredicate => registries.predicates.contains(&id),
            ArgumentKind::LootTable => registries.loot_tables.contains(&id),
            _ => mc_data::registry::protocol_id(registry, &id).is_some(),
        };
        if known {
            return Ok(());
        }
        Err(SyntaxError::new(key, vec![id, registry.to_string()], start + len))
    }

    /// `ResourceArgument.parse` / `ResourceKeyArgument.parse` / `ResourceOrTagArgument.parse`: the
    /// identifier (or `#tag`) is read and looked up in the parse registries; an unknown element is
    /// `argument.resource.not_found`, an unknown tag `argument.resource_tag.not_found`, both at the
    /// identifier's end (an empty read is `minecraft:` at the token's start). A registry with no
    /// vanilla table is left to the handler. The separator follows the identifier.
    fn check_resource(&self, registry: &str, tok: &str, start: usize, tags: bool) -> Result<(), SyntaxError> {
        let registries = self.parse_registries();
        if tags && tok.starts_with('#') {
            let len = 1 + identifier_len(&tok[1..]);
            let id = player_cmds::namespaced(&tok[1..len]);
            if registries.resources.contains_key(registry)
                && mc_data::tags::get(registry, &id).is_none()
                && !(registry == "minecraft:worldgen/structure"
                    && mc_worldgen::structure::assets::STRUCTURE_TAGS.iter().any(|(name, _)| *name == id))
            {
                return Err(SyntaxError::new(
                    "argument.resource_tag.not_found",
                    vec![id, registry.to_string()],
                    start + len,
                ));
            }
            return expect_separator(tok, start, len);
        }
        let len = identifier_len(tok);
        let read = &tok[..len];
        if read.matches(':').count() > 1 || read.starts_with(':') {
            return Err(SyntaxError::new("argument.id.invalid", Vec::new(), start));
        }
        let id = player_cmds::namespaced(read);
        if let Some(set) = registries.resources.get(registry) {
            if !set.contains(id.as_str()) {
                return Err(SyntaxError::new(
                    "argument.resource.not_found",
                    vec![id, registry.to_string()],
                    start + len,
                ));
            }
        }
        expect_separator(tok, start, len)
    }

    /// `FeatureArgument` (`ResourceOrIdArgument` over `minecraft:worldgen/feature`): an id is looked
    /// up while parsing (`argument.resource_or_id.no_such_element`, "in registry
    /// 'minecraft:worldgen/feature'"); a token that reads no identifier is read as an SNBT string and
    /// fails the feature codec as "Not a map"; an inline `{…}` is left to the handler.
    fn check_feature(&self, tok: &str, start: usize, full: &str) -> Result<(), SyntaxError> {
        let registry = "minecraft:worldgen/feature";
        let text = if full.is_empty() { tok } else { full };
        if text.starts_with('{') {
            let (_, used) = mc_nbt::snbt::parse_prefix(text)
                .map_err(|e| {
                    SyntaxError::new(
                        VERBATIM_KEY,
                        vec![format!("Failed to parse structure: {}", snbt_error_message(e.message))],
                        start + e.pos,
                    )
                })?;
            return expect_separator(text, start, used);
        }
        let len = identifier_len(text);
        if len == 0 {
            let word = &text[..unquoted_len(text)];
            return Err(SyntaxError::new(
                VERBATIM_KEY,
                vec![format!("Failed to parse structure: Not a map: \"{word}\"")],
                start + word.len(),
            ));
        }
        let read = &text[..len];
        if read.matches(':').count() > 1 || read.starts_with(':') {
            return Err(SyntaxError::new("argument.id.invalid", Vec::new(), start));
        }
        let id = player_cmds::namespaced(read);
        if let Some(set) = self.parse_registries().resources.get(registry) {
            if !set.contains(id.as_str()) {
                return Err(SyntaxError::new(
                    "argument.resource_or_id.no_such_element",
                    vec![id, registry.to_string()],
                    start + len,
                ));
            }
        }
        expect_separator(text, start, len)
    }

    /// `ParticleArgument.parse` (`ParticleArgument`): the type id is looked up in the particle type
    /// registry ("Unknown particle" at the id's end), an optional `{…}` options block follows, and a
    /// type with required options (`dust`, `block`) has them decoded by codec while parsing — a
    /// missing key is "Can't parse particle options: No key … in MapLike[…]" with no reader cursor.
    fn check_particle(&self, tok: &str, start: usize, full: &str) -> Result<(), SyntaxError> {
        let text = if full.is_empty() { tok } else { full };
        let id_end = text.find('{').unwrap_or(text.len());
        let id_tok = &text[..id_end];
        let len = identifier_len(id_tok);
        let read = &id_tok[..len];
        if read.matches(':').count() > 1 || read.starts_with(':') {
            return Err(SyntaxError::new("argument.id.invalid", Vec::new(), start));
        }
        let id = player_cmds::namespaced(read);
        if let Some(set) = self.parse_registries().resources.get("minecraft:particle_type") {
            if !set.contains(id.as_str()) {
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec![format!("Unknown particle '{id}'")],
                    start + len,
                ));
            }
        }
        if id_tok.len() != len {
            return expect_separator(text, start, len);
        }
        if id_end == text.len() {
            // No options block: the typed particles that require one fail the codec over the empty map.
            if id == "minecraft:dust" {
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec!["Can't parse particle options: No key scale in MapLike[{}]; No key color in MapLike[{}]".to_string()],
                    crate::ast::NO_CURSOR,
                ));
            }
            if id == "minecraft:block" || id == "minecraft:falling_dust" || id == "minecraft:block_marker" {
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec!["Can't parse particle options: No key block_state in MapLike[{}]".to_string()],
                    crate::ast::NO_CURSOR,
                ));
            }
            return Ok(());
        }
        let (tag, used) = mc_nbt::snbt::parse_prefix(&text[id_end..])
            .map_err(|e| SyntaxError::new(VERBATIM_KEY, vec![snbt_error_message(e.message)], start + id_end + e.pos))?;
        let opts = match &tag {
            mc_nbt::Tag::Compound(map) => map.clone(),
            _ => mc_nbt::Compound::new(),
        };
        let compact = mc_nbt::snbt::to_snbt(&tag);
        if id == "minecraft:dust" {
            let missing: Vec<&str> = ["scale", "color"].iter().copied().filter(|k| !opts.contains_key(k)).collect();
            if !missing.is_empty() {
                let list = missing
                    .iter()
                    .map(|k| format!("No key {k} in MapLike[{compact}]"))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(SyntaxError::new(
                    VERBATIM_KEY,
                    vec![format!("Can't parse particle options: {list}")],
                    crate::ast::NO_CURSOR,
                ));
            }
        }
        if id == "minecraft:block" || id == "minecraft:falling_dust" || id == "minecraft:block_marker" {
            match opts.get("block_state") {
                None => {
                    return Err(SyntaxError::new(
                        VERBATIM_KEY,
                        vec![format!("Can't parse particle options: No key block_state in MapLike[{compact}]")],
                        crate::ast::NO_CURSOR,
                    ));
                }
                Some(mc_nbt::Tag::Compound(state)) if !state.contains_key("id") => {
                    let state_compact = mc_nbt::snbt::to_snbt(&mc_nbt::Tag::Compound(state.clone()));
                    return Err(SyntaxError::new(
                        VERBATIM_KEY,
                        vec![format!(
                            "Can't parse particle options: Failed to parse either. First: Failed to parse either. First: Not a string; Second: No key id in MapLike[{state_compact}]; Second: Not a string"
                        )],
                        crate::ast::NO_CURSOR,
                    ));
                }
                _ => {}
            }
        }
        expect_separator(text, start, id_end + used)
    }

    /// Register a literal command name → returns the literal node index.
    pub fn literal(&mut self, name: &str) -> usize {
        if let Some(&i) = self.roots.iter().find(|&&i| {
            matches!(&self.nodes[i].kind, NodeKind::Literal(n) if n == name)
        }) {
            return i;
        }
        let idx = self.push(NodeKind::Literal(name.to_string()), false, 0);
        self.nodes[0].children.push(idx);
        self.roots.push(idx);
        idx
    }

    /// Literal names of the command roots, registration order (`commands.root-names`).
    pub fn root_names(&self) -> Vec<String> {
        self.roots
            .iter()
            .filter_map(|&i| match &self.nodes[i].kind {
                NodeKind::Literal(name) => Some(name.clone()),
                NodeKind::Argument { .. } => None,
            })
            .collect()
    }

    /// The literal names `words` run under, with each alias replaced by the name of the node it redirects to
    /// (`tp` → `teleport`, `TeleportCommand`). A word that is not a literal child ends the walk; the
    /// rest is kept as typed. A redirect node answers for its own children and the target's.
    pub fn canonical_path(&self, words: &[&str]) -> Vec<String> {
        let mut out = Vec::with_capacity(words.len());
        let mut at = 0usize;
        for (i, &word) in words.iter().enumerate() {
            let mut candidates = self.nodes[at].children.clone();
            if let Some(r) = self.nodes[at].redirect {
                candidates.extend(self.nodes[r].children.iter().copied());
            }
            let found = candidates
                .into_iter()
                .find(|&c| matches!(&self.nodes[c].kind, NodeKind::Literal(n) if n == word));
            let Some(child) = found else {
                out.extend(words[i..].iter().map(|w| w.to_string()));
                break;
            };
            let name = match self.nodes[child].redirect.map(|r| &self.nodes[r].kind) {
                Some(NodeKind::Literal(target)) => target.as_str(),
                _ => word,
            };
            out.push(name.to_string());
            at = child;
        }
        out
    }

    /// Attach a child node; returns its index.
    pub fn child(&mut self, parent: usize, kind: NodeKind, op: u8) -> usize {
        // Merge duplicate literal/argument children.
        for &c in &self.nodes[parent].children {
            let same = match (&kind, &self.nodes[c].kind) {
                (NodeKind::Literal(a), NodeKind::Literal(b)) => a == b,
                (
                    NodeKind::Argument { name: a, .. },
                    NodeKind::Argument { name: b, .. },
                ) => a == b,
                _ => false,
            };
            if same {
                return c;
            }
        }
        let idx = self.push(kind, false, op);
        self.nodes[parent].children.push(idx);
        idx
    }

    /// Override `node`'s wire argument with a `Raw` parser id and explicit
    /// property bytes (per-registration `context_key_set`, uncentered `vec3`).
    pub(crate) fn wire_raw(&mut self, node: usize, parser: &str, bytes: Vec<u8>) {
        debug_assert!(matches!(&self.nodes[node].kind, NodeKind::Argument { .. }));
        self.nodes[node].wire = Some(crate::ast::raw_argument(parser, bytes));
    }

    /// Set a `context_key_set`-carrying `Raw` argument body on `node`.
    pub(crate) fn wire_context(&mut self, node: usize, parser: &str, context_key_set: &str) {
        self.wire_raw(node, parser, crate::ast::context_key_set_bytes(context_key_set));
    }

    fn push(&mut self, kind: NodeKind, executable: bool, op: u8) -> usize {
        self.nodes.push(Node {
            kind,
            children: Vec::new(),
            op,
            executable,
            redirect: None,
            suggestion: None,
            permission: None,
            plugin_permission: None,
            restricted: false,
            suggest: None,
            wire: None,
        });
        self.nodes.len() - 1
    }

    /// Make `node` executable and set its handler.
    pub fn on(
        &mut self,
        node: usize,
        op: u8,
        handler: impl Fn(&mut CommandCtx) -> Result<(), String> + Send + 'static,
    ) {
        self.nodes[node].executable = true;
        self.nodes[node].op = op;
        self.handlers.insert(node, Box::new(handler));
    }

    /// Whether the rest of a token slice satisfies the argument's parse-time
    /// token shape, as `parse_exact` decides it (see its `step` match).
    fn argument_token_ok(arg: &ArgumentKind, tokens: &[&str]) -> bool {
        let tok = tokens[0];
        match arg {
            ArgumentKind::Integer | ArgumentKind::IntegerRange { .. } => tok.parse::<i32>().is_ok(),
            ArgumentKind::Vec3 | ArgumentKind::BlockPos => tokens.len() >= 3,
            ArgumentKind::Rotation | ArgumentKind::Vec2 | ArgumentKind::ColumnPos => tokens.len() >= 2,
            ArgumentKind::Bool | ArgumentKind::TemplateMirror | ArgumentKind::TemplateRotation => {
                fixed_token_ok(arg, tok)
            }
            ArgumentKind::Greedy
            | ArgumentKind::Message
            | ArgumentKind::NbtCompound
            | ArgumentKind::Component
            | ArgumentKind::Style => !tokens.is_empty(),
            ArgumentKind::Entity { .. } => !tokens.is_empty(),
            _ => !tok.is_empty(),
        }
    }

    /// How many tokens the argument consumes (`parse_exact`'s `step` arms).
    fn argument_token_len(arg: &ArgumentKind, tokens: &[&str]) -> usize {
        match arg {
            ArgumentKind::Vec3 | ArgumentKind::BlockPos => 3,
            ArgumentKind::Rotation | ArgumentKind::Vec2 | ArgumentKind::ColumnPos => 2,
            ArgumentKind::Greedy
            | ArgumentKind::Message
            | ArgumentKind::NbtCompound
            | ArgumentKind::Component
            | ArgumentKind::Style => tokens.len(),
            // `minecraft:block_state` / `minecraft:block_predicate` (`BlockStateParser`): the `[…]` and `{…}` parts may
            // hold spaces (`readProperties`, `readNbt`), so the bracket-balanced run is one argument.
            ArgumentKind::BlockState | ArgumentKind::BlockPredicate => item_predicate::token_extent(tokens),
            ArgumentKind::Entity { .. } => crate::selectors::token_count(tokens),
            ArgumentKind::LootModifier => item_predicate::token_extent(tokens),
            ArgumentKind::LootTable => item_predicate::token_extent(tokens),
            ArgumentKind::Dialog => item_predicate::token_extent(tokens),
            ArgumentKind::LootPredicate => item_predicate::token_extent(tokens),
            ArgumentKind::Feature => item_predicate::token_extent(tokens),
            ArgumentKind::ContextFloatProvider | ArgumentKind::ContextIntProvider => item_predicate::token_extent(tokens),
            ArgumentKind::SlotSource => item_predicate::token_extent(tokens),
            _ => 1,
        }
    }

    /// `CommandNode.getUsageText()` (`ArgumentCommandNode`,
    /// `LiteralCommandNode`): the literal's name, or `<name>`.
    pub(crate) fn usage_text(&self, node: usize) -> String {
        match &self.nodes[node].kind {
            NodeKind::Literal(n) => n.clone(),
            NodeKind::Argument { name, .. } => format!("<{name}>"),
        }
    }

    /// `CommandNode.canUse(source)`: the node's permission level is at most the
    /// source's (`ArgumentBuilder.requires` → `CommandNode.canUse`).
    pub(crate) fn can_use(&self, node: usize, op: u8) -> bool {
        self.nodes[node].op <= op
    }

    /// `CommandNode.canUse(source)` under a [`ParseSource`]: the level check, or a permission
    /// grant that reaches the node (`granted_nodes`/`reachable_from` — Paper's
    /// `minecraft.command.<name>` makes the whole command usable at any op level).
    pub(crate) fn usable(&self, node: usize, src: &ParseSource) -> bool {
        self.nodes[node].op <= src.op || src.open.as_deref().is_some_and(|open| open[node])
    }

    /// The [`ParseSource`] of a source at `op` behind `perms` (Paper's `CommandSourceStack.hasPermission`):
    /// selectors for gamemasters or `minecraft.command.selector` holders, and the nodes the snapshot's
    /// `minecraft.command.<name>`/`minecraft.command.*` grants open below their level, with the path down to
    /// each granted node (`leads_to`), so a granted subcommand under a higher-level root parses, as the tree
    /// the client was sent shows it.
    pub fn source(&self, op: u8, perms: Option<&beichen_player::PermSnapshot>) -> ParseSource {
        match perms {
            None => ParseSource::level(op),
            Some(p) => {
                let granted = self.granted_nodes(p);
                let mut open = self.reachable_from(&granted, op);
                for (o, l) in open.iter_mut().zip(self.leads_to(&granted)) {
                    *o |= l;
                }
                ParseSource {
                    op,
                    selectors: op >= 2 || p.has("minecraft.command.selector") == Some(true),
                    open: Some(open),
                    entity: None,
                }
            }
        }
    }

    /// Brigadier `CommandDispatcher.getSmartUsage(node, source)`
    /// (`CommandDispatcher`): one usage line per visible child,
    /// in registration order.
    pub fn smart_usage(&self, node: usize, op: u8) -> Vec<String> {
        self.smart_usage_for(node, op, None)
    }

    pub(crate) fn smart_usage_for(&self, node: usize, op: u8, viewer: Option<&beichen_player::Player>) -> Vec<String> {
        let can_use = |node| self.can_use(node, op)
            && viewer.is_none_or(|p| self.plugin_node_visible(node, p));
        let optional = self.nodes[node].executable;
        let mut out = Vec::new();
        for &c in &self.nodes[node].children {
            if let Some(u) = self.smart_usage_of(c, &can_use, optional, false) {
                out.push(u);
            }
        }
        out
    }

    /// The private `getSmartUsage(node, source, optional, deep)`
    /// (`CommandDispatcher`).
    fn smart_usage_of(&self, node: usize, can_use: &impl Fn(usize) -> bool, optional: bool, deep: bool) -> Option<String> {
        if !can_use(node) {
            return None;
        }
        let self_text = if optional {
            format!("[{}]", self.usage_text(node))
        } else {
            self.usage_text(node)
        };
        let child_optional = self.nodes[node].executable;
        let (open, close) = if child_optional { ("[", "]") } else { ("(", ")") };
        if !deep {
            if let Some(r) = self.nodes[node].redirect {
                let redirect = if r == 0 {
                    "...".to_string()
                } else {
                    format!("-> {}", self.usage_text(r))
                };
                return Some(format!("{self_text} {redirect}"));
            }
            let children: Vec<usize> = self.nodes[node]
                .children
                .iter()
                .copied()
                .filter(|&c| can_use(c))
                .collect();
            if children.len() == 1 {
                if let Some(u) = self.smart_usage_of(children[0], can_use, child_optional, child_optional) {
                    return Some(format!("{self_text} {u}"));
                }
            } else if children.len() > 1 {
                let mut child_usage: Vec<String> = Vec::new();
                for &c in &children {
                    if let Some(u) = self.smart_usage_of(c, can_use, child_optional, true) {
                        if !child_usage.contains(&u) {
                            child_usage.push(u);
                        }
                    }
                }
                if child_usage.len() == 1 {
                    let u = child_usage.into_iter().next().unwrap_or_default();
                    let u = if child_optional { format!("[{u}]") } else { u };
                    return Some(format!("{self_text} {u}"));
                } else if !child_usage.is_empty() {
                    let mut builder = String::from(open);
                    let mut count = 0;
                    for &c in &children {
                        if count > 0 {
                            builder.push('|');
                        }
                        builder.push_str(&self.usage_text(c));
                        count += 1;
                    }
                    if count > 0 {
                        builder.push_str(close);
                        return Some(format!("{self_text} {builder}"));
                    }
                }
            }
        }
        Some(self_text)
    }

    /// The node a `help <command…>` line reaches — `ParseResults.getContext()
    /// .getNodes()`'s last node (`HelpCommand`). Brigadier keeps
    /// parsing while a child matches, so a partial line (`give`, an unfinished
    /// argument chain) still resolves; only a line whose first token matches
    /// nothing gives `None` (`commands.help.failed`).
    pub fn parsed_tail(&self, line: &str) -> Option<usize> {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut cur = 0usize;
        let mut depth = 0usize;
        let mut i = 0usize;
        while i < tokens.len() {
            let tok = tokens[i];
            let mut next = None;
            for &c in &self.nodes[cur].children {
                let matched = match &self.nodes[c].kind {
                    NodeKind::Literal(n) => n == tok,
                    NodeKind::Argument { arg, .. } => Self::argument_token_ok(arg, &tokens[i..]),
                };
                if matched {
                    let len = match &self.nodes[c].kind {
                        NodeKind::Argument { arg, .. } => Self::argument_token_len(arg, &tokens[i..]),
                        NodeKind::Literal(_) => 1,
                    };
                    next = Some((c, len));
                    break;
                }
            }
            let Some((c, consumed)) = next else { break };
            cur = c;
            depth += 1;
            i += consumed.max(1);
        }
        // A redirect node recurses into its target (`tp` → `teleport`).
        while let Some(r) = self.nodes[cur].redirect {
            cur = r;
            depth += 1;
        }
        (depth > 0).then_some(cur)
    }

    /// Find an existing literal command root (Unicode case-insensitive) — used by
    /// the plugin subsystem to detect builtin shadowing.
    pub fn root_of(&self, name: &str) -> Option<usize> {
        self.roots.iter().copied().find(|&i| {
            matches!(&self.nodes[i].kind, NodeKind::Literal(n) if eq_ignore_case_unicode(n, name))
        })
    }

    fn literal_child(&self, node: usize, word: &str) -> Option<usize> {
        self.nodes[node].children.iter().copied().find(|&c| {
            matches!(&self.nodes[c].kind, NodeKind::Literal(name) if name == word)
        })
    }

    fn literal_child_ignore_case(&self, node: usize, word: &str) -> Option<usize> {
        self.nodes[node].children.iter().copied().find(|&c| {
            matches!(&self.nodes[c].kind, NodeKind::Literal(name) if eq_ignore_case_unicode(name, word))
        })
    }

    pub fn set_plugin_permission(
        &mut self,
        path: &[String],
        rule: PluginCommandPermission,
        cache: beichen_state::permissions::PermissionCache,
    ) -> bool {
        let Some(node) = path.iter().try_fold(0, |at, word| self.literal_child(at, word)) else {
            return false;
        };
        self.nodes[node].plugin_permission = Some(Box::new((rule, cache)));
        true
    }

    fn plugin_permission_allows(
        &self,
        node: usize,
        op: u8,
        perms: Option<&beichen_player::PermSnapshot>,
        uuid: Option<uuid::Uuid>,
    ) -> bool {
        let Some((rule, cache)) = self.nodes[node].plugin_permission.as_deref() else {
            return true;
        };
        let verdict = |name: &str| {
            perms.and_then(|p| p.has(name))
                .or_else(|| beichen_state::permissions::permission_hint(cache, uuid?, name))
        };
        rule.nodes.iter().any(|(name, default)| {
            // Exact verdict first (the rule's `parent` node counts as the
            // exact node's fallback grant, as before); ancestors from the
            // declaring plugin's children tree grant only past an exact
            // `None` — an explicit denial outranks inheritance. This one
            // predicate backs execution, typed-argument reachability, and
            // the visible tree, so all three agree.
            let exact = verdict(name.as_str()).or_else(|| rule.parent.as_deref().and_then(verdict));
            beichen_state::permissions::permission_verdict_inherited(
                name,
                exact,
                &verdict,
                &rule.inheritance,
                op >= rule.op,
                *default,
                true,
            )
        })
    }

    pub(crate) fn plugin_node_visible(&self, node: usize, viewer: &beichen_player::Player) -> bool {
        self.plugin_permission_allows(node, viewer.op_level, viewer.perms.as_deref(), Some(viewer.identity.uuid))
    }

    /// Whether a literal prefix names a guest command the player is allowed to discover.
    pub fn plugin_path_visible(&self, line: &str, viewer: &beichen_player::Player) -> bool {
        self.plugin_completion_visible(line, "", viewer)
    }

    /// Check a completed literal path without allocating a line for every candidate.
    pub fn plugin_completion_visible(&self, prefix: &str, replacement: &str, viewer: &beichen_player::Player) -> bool {
        let mut at = 0;
        for (depth, word) in prefix.split_whitespace().chain(replacement.split_whitespace()).enumerate() {
            let Some(node) = (if depth == 0 {
                self.literal_child_ignore_case(at, word)
            } else {
                self.literal_child(at, word)
            }) else {
                break;
            };
            if !self.plugin_node_visible(node, viewer) {
                return false;
            }
            at = node;
        }
        true
    }

    /// Mark `node` executable without a builtin handler (`Server` falls
    /// back to plugins for handler-less executable nodes — `Commands` with
    /// `has_handler` false still route through `plugin_command`).
    pub fn mark_executable(&mut self, node: usize) {
        self.nodes[node].executable = true;
    }

    /// Whether `node` has a builtin handler registered.
    pub fn has_handler(&self, node: usize) -> bool {
        self.handlers.contains_key(&node)
    }

    /// Every registered node, for audits that walk the declared tree (node 0 is
    /// the root; [`Node::children`] holds the command literals).
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Whether this is the empty swap-out used by `Server::run_command`
    /// (`Dispatcher::default()`, no builtins).
    pub fn is_placeholder(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Set the permission level required to see/use `node` (vanilla
    /// `ArgumentBuilder.requires`).
    /// `Commands.literal(...).requires(...)`: the op level gates dispatch *and* sets the wire
    /// `restricted` flag, because vanilla's inspector asks the node's own requirement
    /// (`Commands`) and `.requires` sits on the command root.
    pub fn require(&mut self, node: usize, op: u8) {
        self.nodes[node].op = op;
        self.nodes[node].restricted = op > 0;
    }

    /// Write the wire `restricted` flag on `node` without setting an op level: the inner nodes vanilla
    /// marks separately (`/random … sequence`, `/datapack create`, `/debug function`).
    pub fn restrict(&mut self, node: usize) {
        self.nodes[node].restricted = true;
    }

    /// Attach the argument's suggestion provider (vanilla's `.suggests(...)` / `customSuggestion`).
    pub fn suggests(&mut self, node: usize, values: crate::suggest::Values) {
        self.nodes[node].suggest = Some(values);
    }

    /// Gate `node` on the permission node `perm` (resolved by `PermSnapshot::has`): a player who holds it may use
    /// `node` and everything under it at any op level, and the tree sent to that player keeps the path down to it.
    /// The `beichen.pregen.<sub>` nodes are gated this way.
    pub fn permission(&mut self, node: usize, perm: impl Into<String>) {
        self.nodes[node].permission = Some(perm.into());
        self.permission_nodes.push(node);
    }

    /// The nodes `perms` grants outright: a literal root whose `minecraft.command.<name>` node it holds, and every node
    /// whose own permission (`Dispatcher::permission`) it holds. Paper's `minecraft.command.<name>` exists only for
    /// vanilla commands (`VanillaCommandWrapper.getPermission`), so the root-literal grant applies only to a root that
    /// is a vanilla 26.3 root (`mc_data::command_roots`): a server-native or plugin root answers its own nodes alone, and
    /// `minecraft.command.pregen` or `minecraft.command.*` opens nothing under `/pregen`. The vanilla root resolves
    /// through its redirects, so `/tp` answers `minecraft.command.teleport` (`VanillaCommandWrapper.getPermission` walks
    /// the redirect to its target), and the target must itself be a vanilla name. LuckPerms resolves each node with the
    /// usual wildcards (`PermSnapshot::has`). How far the grant reaches below the node is `reachable_from`'s question.
    pub(crate) fn granted_nodes(&self, perms: &beichen_player::PermSnapshot) -> Vec<usize> {
        let roots = self.roots.iter().copied().filter(|&r| {
            let NodeKind::Literal(root_name) = &self.nodes[r].kind else {
                return false;
            };
            if !mc_data::command_roots::is_vanilla_root(root_name) {
                return false;
            }
            let mut at = r;
            while let Some(t) = self.nodes[at].redirect {
                at = t;
            }
            match &self.nodes[at].kind {
                NodeKind::Literal(name) => {
                    mc_data::command_roots::is_vanilla_root(name)
                        && perms.has(&format!("minecraft.command.{name}")) == Some(true)
                }
                NodeKind::Argument { .. } => false,
            }
        });
        // A gate the player is denied closes the subtree below it: Brigadier parses a child only through its parent, so an
        // explicit `false` on `beichen.pregen` takes `/pregen progress` with it, whatever `*` grants below (Paper's root
        // `requires`, `PermissionProviderCheck`). A gate left unset (`None`) closes nothing.
        let gated: Vec<usize> = self
            .permission_nodes
            .iter()
            .copied()
            .filter(|&n| self.nodes[n].permission.as_deref().is_some_and(|p| perms.has(p) == Some(true)))
            .collect();
        let denied = (!gated.is_empty()).then(|| self.below_denied_gate(perms));
        let gated = gated.into_iter().filter(move |&n| denied.as_ref().is_none_or(|d| !d[n]));
        roots.chain(gated).collect()
    }

    /// Whether each node sits at or below an explicit denial: a node whose own permission `perms` holds `false`, or any
    /// node under one (see `granted_nodes`). Walks from the roots through child edges, the way the tree is parsed.
    pub(crate) fn below_denied_gate(&self, perms: &beichen_player::PermSnapshot) -> Vec<bool> {
        // 1 = reached open, 2 = reached under a denial; a node may be reached both ways, and only the denied visit
        // goes on to the children with the flag set.
        let mut seen = vec![0u8; self.nodes.len()];
        let mut stack: Vec<(usize, bool)> = self.roots.iter().map(|&r| (r, false)).collect();
        while let Some((i, under)) = stack.pop() {
            let under = under || self.nodes[i].permission.as_deref().is_some_and(|p| perms.has(p) == Some(false));
            let mark = if under { 2 } else { 1 };
            if seen[i] >= mark {
                continue;
            }
            seen[i] = mark;
            for &c in &self.nodes[i].children {
                stack.push((c, under));
            }
        }
        seen.into_iter().map(|s| s == 2).collect()
    }

    /// The nodes from which a `granted` node is reachable through child and redirect edges: the path down to a
    /// granted node, which the tree keeps so the client sees the granted node under its root. A redirect into the
    /// dispatcher root is not followed, as in `reachable_from`.
    pub(crate) fn leads_to(&self, granted: &[usize]) -> Vec<bool> {
        let mut seen = vec![false; self.nodes.len()];
        if granted.is_empty() {
            return seen;
        }
        let mut parents: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for (i, node) in self.nodes.iter().enumerate() {
            let redirect = node.redirect.filter(|&r| r != 0);
            for &c in node.children.iter().chain(redirect.iter()) {
                parents[c].push(i);
            }
        }
        let mut stack = Vec::with_capacity(granted.len());
        for &g in granted {
            if !seen[g] {
                seen[g] = true;
                stack.push(g);
            }
        }
        while let Some(i) = stack.pop() {
            for &p in &parents[i] {
                if !seen[p] {
                    seen[p] = true;
                    stack.push(p);
                }
            }
        }
        seen
    }

    /// Nodes reachable from `roots` through child and redirect edges (`tp` → `teleport`), walking only into nodes
    /// whose own requirement the source at `op` satisfies. A node vanilla marks with its own `.requires(...)`
    /// (`restricted` — `/datapack create` at OWNERS, `/random reset` at GAMEMASTERS) keeps its level check under a
    /// grant, as Paper checks it: its `PermissionProviderCheck` patch ORs the Bukkit permission only on the command
    /// ROOT, so an inner `.requires` node falls back to the plain vanilla level
    /// (`paper-server/patches/sources/PermissionProviderCheck`,
    /// `CommandSourceStack.hasPermission(Permission, String)`, and `Commands`'s root-only `vanillaNode` loop).
    /// Nodes without their own requirement (`s -> true` in Brigadier) open under the grant whatever their dispatch
    /// level, because the level only ever reached them through the parent the grant replaced. A redirect into the
    /// dispatcher root is not followed: `run` re-enters any command, and each command it reaches is checked on its
    /// own.
    pub(crate) fn reachable_from(&self, roots: &[usize], op: u8) -> Vec<bool> {
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = Vec::with_capacity(roots.len());
        for &r in roots {
            if !seen[r] {
                seen[r] = true;
                stack.push(r);
            }
        }
        while let Some(i) = stack.pop() {
            let node = &self.nodes[i];
            let redirect = node.redirect.filter(|&r| r != 0);
            for &c in node.children.iter().chain(redirect.iter()) {
                // Paper's `PermissionProviderCheck` test: an inner `.requires` node answers the vanilla level alone.
                if self.nodes[c].restricted && op < self.nodes[c].op {
                    continue;
                }
                if !seen[c] {
                    seen[c] = true;
                    stack.push(c);
                }
            }
        }
        seen
    }

    /// Whether the source of `ctx` may run `node`: its op level meets the node's requirement, or the player holds
    /// a permission that grants `node` (`granted_nodes`) and `node` is reachable from it. Console and RCON (no
    /// player) keep the op check alone.
    pub(crate) fn may_run(&self, ctx: &CommandCtx, node: usize) -> bool {
        if ctx.op_level >= self.nodes[node].op {
            return true;
        }
        let Some(perms) = ctx
            .player
            .and_then(|eid| ctx.server.players().players.get(&eid))
            .and_then(|p| p.perms.as_deref())
        else {
            return false;
        };
        let granted = self.granted_nodes(perms);
        !granted.is_empty() && self.reachable_from(&granted, ctx.op_level)[node]
    }

    /// Encode the `ClientboundCommandsPacket` nodes + root index.
    ///
    /// `op_level` filters the tree like vanilla `Commands.fillUsableCommands`
    /// (`Commands`): a node whose required op exceeds `op_level`
    /// is omitted together with its subtree, and surviving children are
    /// reindexed into the compact list. Nodes that `perms` grant (see `granted_nodes`) are kept at any op level,
    /// and so is the path down to them.
    pub fn wire_nodes(&self, op_level: u8, perms: Option<&beichen_player::PermSnapshot>) -> (Vec<CommandNode>, i32) {
        self.wire_nodes_for(op_level, perms, None)
    }

    pub fn wire_nodes_for_player(&self, player: &beichen_player::Player) -> (Vec<CommandNode>, i32) {
        self.wire_nodes_for(player.op_level, player.perms.as_deref(), Some(player.identity.uuid))
    }

    /// Cheap, allocation-free fingerprint of the filtered `ClientboundCommandsPacket`
    /// that [`Self::wire_nodes_for_player`] + viewer hidden-path pruning would produce
    /// for `player` at compression `threshold`. Changes whenever the dispatcher tree,
    /// op level, permission grants, plugin permission verdicts, hidden paths, or
    /// compression threshold change.
    pub fn wire_fingerprint_for_player(
        &self,
        player: &beichen_player::Player,
        threshold: Option<usize>,
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        threshold.hash(&mut h);
        player.op_level.hash(&mut h);
        self.nodes.len().hash(&mut h);
        let perms = player.perms.as_deref();
        let uuid = Some(player.identity.uuid);
        // Hash tree structure + permission verdicts directly so any runtime mutation
        // (plugin command register, permission edit, /reload) busts the cache immediately.
        for (idx, n) in self.nodes.iter().enumerate() {
            n.op.hash(&mut h);
            n.executable.hash(&mut h);
            n.restricted.hash(&mut h);
            n.redirect.hash(&mut h);
            n.children.len().hash(&mut h);
            match &n.kind {
                NodeKind::Literal(name) => {
                    0u8.hash(&mut h);
                    name.hash(&mut h);
                }
                NodeKind::Argument { name, .. } => {
                    1u8.hash(&mut h);
                    name.hash(&mut h);
                }
            }
            n.suggestion.hash(&mut h);
            if n.plugin_permission.is_some() {
                idx.hash(&mut h);
                self.plugin_permission_allows(idx, player.op_level, perms, uuid)
                    .hash(&mut h);
            }
        }
        if let Some(p) = perms {
            // Hash the exact set of nodes granted by `perms` (no Vec allocation).
            for &r in &self.roots {
                let NodeKind::Literal(root_name) = &self.nodes[r].kind else {
                    continue;
                };
                if !mc_data::command_roots::is_vanilla_root(root_name) {
                    continue;
                }
                let mut at = r;
                while let Some(t) = self.nodes[at].redirect {
                    at = t;
                }
                if let NodeKind::Literal(target) = &self.nodes[at].kind
                    && mc_data::command_roots::is_vanilla_root(target)
                {
                    let mut buf = [0u8; 96];
                    let prefix = b"minecraft.command.";
                    let granted = if prefix.len() + target.len() <= buf.len() {
                        buf[..prefix.len()].copy_from_slice(prefix);
                        buf[prefix.len()..prefix.len() + target.len()]
                            .copy_from_slice(target.as_bytes());
                        let key = std::str::from_utf8(&buf[..prefix.len() + target.len()])
                            .unwrap_or("");
                        p.has(key) == Some(true)
                    } else {
                        p.has(&format!("minecraft.command.{target}")) == Some(true)
                    };
                    if granted {
                        r.hash(&mut h);
                    }
                }
            }
            0xFFFF_FFFF_usize.hash(&mut h);
            for &n in &self.permission_nodes {
                if self.nodes[n]
                    .permission
                    .as_deref()
                    .is_some_and(|perm| p.has(perm) == Some(true))
                {
                    n.hash(&mut h);
                }
            }
        }
        // Order-independent hash of `player.hidden_command_paths` (zero allocs).
        let mut hidden_acc = 0u64;
        for path in &player.hidden_command_paths {
            let mut ph = rustc_hash::FxHasher::default();
            path.len().hash(&mut ph);
            for w in path {
                w.hash(&mut ph);
            }
            hidden_acc = hidden_acc.wrapping_add(ph.finish().rotate_left(13) ^ 0x9E37_79B9_7F4A_7C15);
        }
        player.hidden_command_paths.len().hash(&mut h);
        hidden_acc.hash(&mut h);
        h.finish()
    }

    fn wire_nodes_for(
        &self,
        op_level: u8,
        perms: Option<&beichen_player::PermSnapshot>,
        uuid: Option<uuid::Uuid>,
    ) -> (Vec<CommandNode>, i32) {
        if self.nodes.is_empty() {
            return (vec![CommandNode::root(Vec::new())], 0);
        }
        let granted = perms.map_or_else(Vec::new, |p| self.granted_nodes(p));
        let open = self.reachable_from(&granted, op_level);
        let leads = self.leads_to(&granted);
        // Check guest requirements on the traversal edge, as `fillUsableCommands` does
        // (`Commands`). Neither a vanilla grant nor
        // an independently granted child can expose a denied plugin ancestor.
        let usable = |node: usize| {
            (self.nodes[node].op <= op_level || open[node] || leads[node])
                && self.plugin_permission_allows(node, op_level, perms, uuid)
        };
        let mut include = vec![false; self.nodes.len()];
        include[0] = true;
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            for &c in &self.nodes[i].children {
                if !include[c] && usable(c) {
                    include[c] = true;
                    stack.push(c);
                }
            }
            // Redirect nodes (`tp` → `teleport`,
            // `TeleportCommand`) carry no
            // children of their own — the wire packet still
            // emits them with the redirect edge, so walk the
            // redirect target too.
            if let Some(r) = self.nodes[i].redirect {
                if !include[r] && usable(r) {
                    include[r] = true;
                    stack.push(r);
                }
            }
        }
        // Drop non-executable husks whose children were all filtered out
        // (e.g. `/gamemode` literal stays at op 0 while its children require
        // 2 — vanilla puts `requires` on the literal itself). A redirect
        // node stays: its redirect edge IS its purpose.
        // Every child created by `child()` has index > parent, so a single
        // bottom-up reverse sweep reaches the exact fixed point in O(V+E)
        // with zero allocations; `had_back_edge` guards any hypothetical DAG
        // back-edge by iterating to convergence.
        let mut had_back_edge = false;
        loop {
            let mut changed = false;
            for i in (1..self.nodes.len()).rev() {
                if include[i] && !self.nodes[i].executable && self.nodes[i].redirect.is_none() {
                    let mut any = false;
                    for &c in &self.nodes[i].children {
                        if c <= i {
                            had_back_edge = true;
                        }
                        if include[c] {
                            any = true;
                            break;
                        }
                    }
                    if !any {
                        include[i] = false;
                        changed = true;
                    }
                }
            }
            if !changed || !had_back_edge {
                break;
            }
        }
        let mut remap = vec![None; self.nodes.len()];
        let mut next = 0i32;
        for (i, keep) in include.iter().enumerate() {
            if *keep {
                remap[i] = Some(next);
                next += 1;
            }
        }
        let mut out = Vec::with_capacity(next as usize);
        for (i, n) in self.nodes.iter().enumerate() {
            if !include[i] {
                continue;
            }
            let stub = match &n.kind {
                NodeKind::Literal(name) if name.is_empty() => CommandNodeStub::Root,
                NodeKind::Literal(name) => CommandNodeStub::Literal { name: name.clone() },
                NodeKind::Argument { name, arg } => CommandNodeStub::Argument {
                    name: name.clone(),
                    properties: n.wire.clone().unwrap_or_else(|| arg.wire()),
                    suggestion: n.suggestion.clone(),
                },
            };
            let mut children: Vec<i32> = n.children.iter().copied().filter_map(|c| remap[c]).collect();
            children.sort_unstable();
            out.push(CommandNode {
                redirect: n.redirect.and_then(|r| remap[r]),
                executable: n.executable,
                // The node's own `.requires(...)` (`Commands`); a permission that grants the
                // node keeps it usable, but the flag is the vanilla declaration-time bit.
                // Vanilla writes `.requires(...)` where the requirement is introduced (its inspector asks the
                // node's own predicate, `Commands`); `require()`/`restrict()` are that declaration
                // here. A command whose tree carries the level on its children instead keeps a `false` flag
                // (listed in `tools/bots/fixtures/command_tree_oracle_baseline.txt`).
                restricted: n.restricted && !(open[i] || leads[i]),
                children,
                stub,
            });
        }
        (out, remap[0].unwrap_or(0))
    }

    /// Parse `line` (no leading `/`) against the tree; returns captures +
    /// terminal node. Greedy/message args consume the rest of the line.
    ///
    /// Like brigadier, sibling branches are tried with backtracking, so
    /// `/tp <player> <player>` and `/tp <player> <x> <y> <z>` coexist. When no
    /// branch consumes the whole line on an executable node, the greedy
    /// first-match walk below reports how far the line got (for usage errors).
    /// `parse` for an unrestricted source (every node is usable); see [`Dispatcher::parse_as`].
    pub fn parse(&self, line: &str) -> Option<Parsed> {
        self.parse_as(line, u8::MAX)
    }

    /// `parse` for a source at permission `op`: a child whose node requires more than `op` is not part of
    /// the tree the reader walks (`CommandNode.canUse` in `parseNodes`; the source reaches the dispatcher
    /// through `Commands.performCommand`, `Commands`), so the line parses
    /// as if that command did not exist. Selectors follow `ParseSource::level(op)`.
    pub fn parse_as(&self, line: &str, op: u8) -> Option<Parsed> {
        self.parse_source(line, &ParseSource::level(op))
    }

    /// `parse_as` for a source with its permission snapshot (`Dispatcher::source`): the level, the selector
    /// permission and the nodes a grant opens (`CommandNode.canUse`, `EntityArgument`).
    pub fn parse_source(&self, line: &str, src: &ParseSource) -> Option<Parsed> {
        // Brigadier's root literal cannot match at cursor 0 when the line starts with a separator (`LiteralCommandNode.parse`
        // reads no name there), so such a line is no command at all.
        if line.starts_with(char::is_whitespace) {
            return None;
        }
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.is_empty() {
            return None;
        }
        // The swap-out placeholder carries no root node. It is transiently visible
        // to reentrant plugin code while the live tree is checked out; fail closed
        // instead of indexing node 0 if no active tree is available.
        if self.nodes.is_empty() {
            return None;
        }
        // At the root Brigadier stops at the first literal space, not a tab.
        if tokens[0].len() != line.find(' ').unwrap_or(line.len()) {
            return None;
        }
        let mut caps = Captures::default();
        if let Some(node) = self.parse_exact(line, 0, &tokens, &mut caps, src) {
            // Brigadier leaves the separator after the last node unread, and `Commands.getParseException`
            // reports unread input (`Commands`): the line is no command unless a greedy argument
            // took the separator with its text.
            if line.ends_with(char::is_whitespace) && !self.ends_greedy(&caps.path) {
                return None;
            }
            let Captures { args, spans, path } = caps;
            return Some(Parsed { args, spans, node, ok: true, source_level: None, path, exec: None });
        }
        self.parse_greedy(line, &tokens, src)
    }

    /// Whether the last node of `path` is a greedy argument (`greedyString`, `message`), which reads the rest
    /// of the line, separators included.
    fn ends_greedy(&self, path: &[(usize, String)]) -> bool {
        path.last().is_some_and(|(n, _)| {
            matches!(&self.nodes[*n].kind, NodeKind::Argument { arg: ArgumentKind::Greedy | ArgumentKind::Message, .. })
        })
    }

    /// How many tokens argument `arg` spans at the head of `tokens`, or `None` when its shape
    /// cannot start there. The grammar checks of [`check_arg`] come on top of this.
    fn arg_extent(arg: &ArgumentKind, tokens: &[&str]) -> Option<usize> {
        match arg {
            ArgumentKind::Greedy | ArgumentKind::Message => Some(tokens.len()),
            // `Vec3`/`BlockPos` are read by `coordinate_tokens` in `try_child`; their grammar is not a token shape.
            ArgumentKind::Vec3 | ArgumentKind::BlockPos => None,
            ArgumentKind::Integer
            | ArgumentKind::IntegerRange { .. }
            | ArgumentKind::Word
            | ArgumentKind::Player
            | ArgumentKind::ItemSlot
            // `minecraft:gamemode` / `minecraft:resource` / `minecraft:entity_anchor`
            // all parse one unquoted string token.
            | ArgumentKind::Gamemode
            | ArgumentKind::SwingAnimation
            | ArgumentKind::Resource { .. }
            | ArgumentKind::ResourceKey { .. }
            | ArgumentKind::EntityAnchor
            // The `execute` condition/store parsers
            // (`brigadier:double`, `float_range`,
            // `int_range`, `minecraft:swizzle`,
            // `block_predicate`, `item_predicate`,
            // `dimension`, `resource_or_tag`,
            // `function`, `objective`, `nbt_path`,
            // `loot_predicate`, `score_holder`,
            // `resource_location`, `item_slots`,
            // `heightmap`) each consume one token
            // at parse time.
            | ArgumentKind::Double
            | ArgumentKind::FloatRange
            | ArgumentKind::Swizzle
            | ArgumentKind::Dimension
            | ArgumentKind::ResourceOrTag { .. }
            | ArgumentKind::ResourceOrTagKey { .. }
            | ArgumentKind::Function
            | ArgumentKind::Objective
            | ArgumentKind::Uuid
            | ArgumentKind::IntRange
            | ArgumentKind::ObjectiveCriteria
            | ArgumentKind::Operation
            | ArgumentKind::ScoreboardSlot
            | ArgumentKind::ResourceLocation
            | ArgumentKind::ScheduledEvent
            | ArgumentKind::ItemSlots
            | ArgumentKind::Heightmap
            | ArgumentKind::DoubleRange { .. }
            | ArgumentKind::Float
            | ArgumentKind::FloatMin { .. }
            | ArgumentKind::FloatBounded { .. }
            | ArgumentKind::Time { .. }
            // `minecraft:team` / `minecraft:team_color` each read one unquoted word
            // (`TeamArgument`, `TeamColorArgument`).
            | ArgumentKind::Team
            | ArgumentKind::TeamColor
            | ArgumentKind::HexColor
            // `brigadier:bool` — its grammar is `check_arg`'s.
            | ArgumentKind::Bool => Some(1),
            // `minecraft:block_state` / `minecraft:block_predicate` (`BlockStateParser`): the `[…]` and `{…}` parts may
            // hold spaces (`readProperties`, `readNbt`), so the bracket-balanced run is one argument.
            ArgumentKind::BlockState | ArgumentKind::BlockPredicate => Some(item_predicate::token_extent(tokens)),
            // `minecraft:entity` — a selector's `[…]` option block may hold spaces
            // (`EntitySelectorParser.parseOptions` skips whitespace), so the tokens run
            // through the `]` that closes it (`selectors::token_count`); a bare name is one token,
            // and a quoted name runs through its closing quote (`phrase_token_count`), so an
            // unclosed quote is reported at the line's end.
            ArgumentKind::Entity { .. } => {
                Some(if tokens.first().is_some_and(|t| matches!(t.chars().next(), Some('"' | '\''))) {
                    phrase_token_count(tokens)
                } else {
                    selectors::token_count(tokens)
                })
            }
            // `minecraft:score_holder` / `minecraft:game_profile` — the same selector
            // grammar (`ScoreHolderArgument` / `GameProfileArgument` read through
            // `EntitySelectorParser`), so the `[…]` block spans tokens the same way.
            ArgumentKind::GameProfile | ArgumentKind::ScoreHolder | ArgumentKind::ScoreHolderOne => {
                Some(selectors::token_count(tokens))
            }
            // `brigadier:string` phrase (`StringArgumentType.phrase`): a quoted string
            // spans tokens through its closing quote.
            ArgumentKind::Phrase => Some(phrase_token_count(tokens)),
            // `minecraft:particle` — a type id plus an optional `{…}` options block that may
            // hold spaces (`ParticleArgument`): the brace-balanced span is one argument.
            ArgumentKind::Particle => match particle_cmds::particle_token_count(tokens) {
                // An unbalanced `{…}` reads to the line's end, where the SNBT
                // grammar inside it fails (`ParticleArgument`).
                0 => Some(tokens.len()),
                n => Some(n),
            },
            // `Vec2`, `Rotation` and `ColumnPos` are read by `coordinate_tokens` in `try_child`.
            ArgumentKind::Vec2 | ArgumentKind::Rotation | ArgumentKind::ColumnPos => None,
            // `brigadier:item_predicate` and `minecraft:item` — one `<type>[<components>]`
            // argument whose brackets may span tokens (`item_predicate::token_extent`), so
            // a quoted component value with spaces stays one argument.
            // `minecraft:loot_modifier` (`ResourceOrIdArgument.createGrammar`): an inline
            // SNBT value (`{function:…}`) may hold spaces, so it spans tokens up to the
            // brace that closes it; an id is one token.
            ArgumentKind::ItemPredicate
            | ArgumentKind::Item
            | ArgumentKind::LootModifier
            | ArgumentKind::LootTable
            | ArgumentKind::Feature
            | ArgumentKind::Dialog
            | ArgumentKind::LootPredicate
            | ArgumentKind::SlotSource
            | ArgumentKind::ContextFloatProvider
            | ArgumentKind::ContextIntProvider => {
                Some(item_predicate::token_extent(tokens))
            }
            // `CompoundTagArgument` / `NbtTagArgument`: the tokens the SNBT value spans (`snbt_token_count`), so a
            // following token is the next argument, as the grammar reads it.
            ArgumentKind::NbtCompound | ArgumentKind::NbtTag => Some(snbt_token_count(tokens)),
            // `minecraft:nbt_path` — a quoted node may hold spaces, so the path spans the tokens its text
            // overlaps (`nbt_path_token_count`).
            ArgumentKind::NbtPath => Some(nbt_path_token_count(tokens)),
            // `minecraft:component` / `minecraft:style`: one SNBT value (which may hold spaces inside its
            // brackets or quotes), not the rest of the line — what follows it is the separator error.
            ArgumentKind::Component | ArgumentKind::Style => Some(snbt_token_count(tokens)),
            // The template enums read one word; `check_arg` rejects a word outside the fixed names.
            ArgumentKind::TemplateMirror | ArgumentKind::TemplateRotation => Some(1),
        }
    }

    /// How many of `tokens` the child `c` reads when it parses them (its grammar, [`Dispatcher::try_child`]), or
    /// `None` when it does not parse. Completion walks only the nodes that parse, like Brigadier's
    /// `findSuggestionContext` over the parsed nodes.
    pub(crate) fn child_extent(&self, line: &str, c: usize, tokens: &[&str], src: &ParseSource) -> Option<usize> {
        self.try_child(line, c, tokens, src).ok()
    }

    /// Child `c` applied to the head of `tokens` (slices of `line`): `Ok(n)` tokens consumed
    /// (a literal takes one), `Err(None)` when the child does not apply (a literal of another
    /// name, an argument of another shape), `Err(Some(e))` when an argument's grammar rejects
    /// the token with Brigadier's exception `e`.
    fn try_child(&self, line: &str, c: usize, tokens: &[&str], src: &ParseSource) -> Result<usize, Option<SyntaxError>> {
        let tok = tokens[0];
        // `Commands` reads one separator after the previous token: a literal or argument
        // begins after exactly one separator, so a second one starts its text (empty for
        // a literal, the empty read for an argument) before `tok` — never `tok` itself.
        let at = offset_in(line, tok);
        let after_sep = line[..at].trim_end().len() + 1;
        match &self.nodes[c].kind {
            NodeKind::Literal(name) => {
                if name == tok && after_sep >= at {
                    Ok(1)
                } else {
                    Err(None)
                }
            }
            NodeKind::Argument { arg, .. } => {
                // The coordinate kinds read their own grammar (`coordinate_tokens`): the grammar's error is the
                // rejection, and a sibling child is tried as in Brigadier.
                if matches!(arg, ArgumentKind::Vec3 | ArgumentKind::BlockPos | ArgumentKind::Vec2 | ArgumentKind::Rotation | ArgumentKind::ColumnPos) {
                    let grammar = |s: &str| match arg {
                        ArgumentKind::Vec3 => coordinates_end(s, false),
                        ArgumentKind::BlockPos => coordinates_end(s, true),
                        // `Vec2Argument` / `ColumnPosArgument` read local coordinates
                        // (`LocalCoordinates`); `RotationArgument` does not.
                        ArgumentKind::Vec2 => two_coords(s, false, "argument.pos2d.incomplete", true),
                        ArgumentKind::Rotation => two_coords(s, false, "argument.rotation.incomplete", false),
                        _ => two_coords(s, true, "argument.pos2d.incomplete", true),
                    };
                    return coordinate_tokens(line, offset_in(line, tok), grammar).map_err(Some);
                }
                let n = Self::arg_extent(arg, tokens).filter(|&n| n > 0).ok_or(None)?;
                // A selector's `[…]` block may span tokens (`selectors::token_count`);
                // the parse-time check needs the joined argument text. A message reads
                // the line's rest from the token, separators included.
                // An NBT path reads the line's rest too (`NbtPathArgument` over the whole-line reader): its `[` peek
                // at the line's end must see the real end — a trailing separator included — not the joined tokens'.
                let full = match arg {
                    ArgumentKind::Message | ArgumentKind::NbtPath => line[at..].to_string(),
                    ArgumentKind::Entity { .. }
                    | ArgumentKind::GameProfile
                    | ArgumentKind::ScoreHolder
                    | ArgumentKind::ScoreHolderOne
                    | ArgumentKind::Phrase
                    | ArgumentKind::BlockState
                    | ArgumentKind::BlockPredicate
                    | ArgumentKind::ItemPredicate
                    | ArgumentKind::Item
                    | ArgumentKind::NbtCompound
                    | ArgumentKind::NbtTag
                    | ArgumentKind::Particle
                    | ArgumentKind::Feature
                    | ArgumentKind::Component
                    | ArgumentKind::Style
                    | ArgumentKind::ContextFloatProvider
                    | ArgumentKind::ContextIntProvider
                    | ArgumentKind::SlotSource
                    | ArgumentKind::LootPredicate
                    | ArgumentKind::LootModifier
                    | ArgumentKind::LootTable
                    | ArgumentKind::Dialog => tokens[..n].join(" "),
                    _ => String::new(),
                };
                // A bare `@` token: the reader behind the token still holds the character after
                // the `@` (the separator), so `@ x` reads the unknown type `'@ '` at the space
                // rather than the missing type of a token at the line's end.
                let full = if matches!(
                    arg,
                    ArgumentKind::Entity { .. }
                        | ArgumentKind::GameProfile
                        | ArgumentKind::ScoreHolder
                        | ArgumentKind::ScoreHolderOne
                ) && full == "@"
                {
                    match line[at + tok.len()..].chars().next().filter(|c| c.is_whitespace()) {
                        Some(c) => format!("@{c}"),
                        None => full,
                    }
                } else {
                    full
                };
                // `Commands` reads an argument one separator after the previous token: a second space before the token
                // makes the argument's text empty, read at that second separator. The empty text's own grammar
                // error rejects the branch (`MinMaxBounds.Bounds.fromReader` reports at that first space); a grammar
                // the empty text satisfies consumed the empty text instead, so this token is not its to take.
                if after_sep < at
                    && matches!(
                        arg,
                        ArgumentKind::IntRange
                            | ArgumentKind::Integer
                            | ArgumentKind::IntegerRange { .. }
                            | ArgumentKind::Float
                            | ArgumentKind::FloatMin { .. }
                            | ArgumentKind::FloatBounded { .. }
                            | ArgumentKind::Double
                            | ArgumentKind::DoubleRange { .. }
                            | ArgumentKind::Time { .. }
                            | ArgumentKind::Entity { .. }
                            | ArgumentKind::GameProfile
                            | ArgumentKind::Bool
                            | ArgumentKind::Uuid
                            | ArgumentKind::Gamemode
                            | ArgumentKind::SwingAnimation
                            | ArgumentKind::Dimension
                            | ArgumentKind::Resource { .. }
                            | ArgumentKind::ResourceKey { .. }
                            | ArgumentKind::ResourceLocation
                            | ArgumentKind::ScheduledEvent
                            | ArgumentKind::ResourceOrTag { .. }
                            | ArgumentKind::ResourceOrTagKey { .. }
                            | ArgumentKind::FloatRange
                            | ArgumentKind::EntityAnchor
                            | ArgumentKind::ItemSlot
                            | ArgumentKind::ObjectiveCriteria
                            | ArgumentKind::Swizzle
                            | ArgumentKind::Heightmap
                            | ArgumentKind::TemplateMirror
                            | ArgumentKind::TemplateRotation
                            | ArgumentKind::TeamColor
                            | ArgumentKind::ScoreboardSlot
                    )
                {
                    match check_arg(arg, "", after_sep, "", src.selectors) {
                        Err(error) => return Err(Some(error)),
                        Ok(()) => return Err(None),
                    }
                }
                self.check_arg_at(arg, tok, at, &full, src.selectors).map_err(Some)?;
                Ok(n)
            }
        }
    }

    /// Depth-first search for a branch that consumes every token and ends on
    /// an executable node. `caps` holds the captures of the successful path.
    pub(crate) fn parse_exact(&self, line: &str, cur: usize, tokens: &[&str], caps: &mut Captures, src: &ParseSource) -> Option<usize> {
        struct Frame {
            cur: usize,
            token: usize,
            candidates: Option<Vec<usize>>,
            next_candidate: usize,
            mark: (usize, usize),
        }
        let mut stack = vec![Frame { cur, token: 0, candidates: None, next_candidate: 0, mark: (0, 0) }];
        loop {
            let Some(frame) = stack.last_mut() else { return None };
            if frame.token == tokens.len() {
                // A redirect node skips one separator and lets its target's greedy child read the empty tail.
                if self.nodes[frame.cur].children.is_empty() && line.ends_with(char::is_whitespace) {
                    if let Some(r) = self.nodes[frame.cur].redirect {
                        if let Some(g) = self.greedy_rest(line, r, src, caps) {
                            return Some(g);
                        }
                    }
                }
                // Two separators skip one before the greedy child reads the rest.
                if line.len() - line.trim_end().len() >= 2 {
                    if let Some(g) = self.greedy_rest(line, frame.cur, src, caps) {
                        return Some(g);
                    }
                }
                if self.nodes[frame.cur].executable {
                    return Some(frame.cur);
                }
            } else {
                // Childless redirects hop without consuming native stack.
                if self.nodes[frame.cur].children.is_empty() {
                    if let Some(r) = self.nodes[frame.cur].redirect {
                        frame.cur = r;
                        continue;
                    }
                }
                if frame.candidates.is_none() {
                    let literal = self.nodes[frame.cur].children.iter().copied().find(|&c| {
                        self.usable(c, src)
                            && matches!(&self.nodes[c].kind, NodeKind::Literal(name) if name == tokens[frame.token])
                    });
                    frame.candidates = Some(match literal {
                        Some(c) => vec![c],
                        None => self.nodes[frame.cur].children.iter().copied().filter(|&c| self.usable(c, src)).collect(),
                    });
                }
                if frame.next_candidate == frame.candidates.as_ref().unwrap().len() {
                    let failed = stack.pop().expect("parser stack is nonempty");
                    caps.args.truncate(failed.mark.0);
                    caps.spans.truncate(failed.mark.0);
                    caps.path.truncate(failed.mark.1);
                    if let Some(parent) = stack.last() {
                        caps.args.truncate(parent.mark.0);
                        caps.spans.truncate(parent.mark.0);
                        caps.path.truncate(parent.mark.1);
                    }
                    continue;
                }
                let c = frame.candidates.as_ref().unwrap()[frame.next_candidate];
                frame.next_candidate += 1;
                if let Ok(n) = self.try_child(line, c, &tokens[frame.token..], src) {
                    let capture = match &self.nodes[c].kind {
                        NodeKind::Literal(_) => String::new(),
                        NodeKind::Argument { arg, .. } => {
                            let used = &tokens[frame.token..frame.token + n];
                            let span = |first: &str, last: &str| (offset_in(line, first), offset_in(line, last) + last.len());
                            if matches!(arg, ArgumentKind::Vec3 | ArgumentKind::BlockPos | ArgumentKind::Rotation | ArgumentKind::Vec2 | ArgumentKind::ColumnPos) {
                                for t in used {
                                    caps.args.push((*t).to_string());
                                    caps.spans.push(span(*t, *t));
                                }
                            } else {
                                caps.args.push(used.join(" "));
                                caps.spans.push(span(used[0], used[n - 1]));
                            }
                            used.join(" ")
                        }
                    };
                    caps.path.push((c, capture));
                    let mark = (caps.args.len(), caps.path.len());
                    let next_token = frame.token + n;
                    stack.push(Frame { cur: c, token: next_token, candidates: None, next_candidate: 0, mark });
                    continue;
                }
                continue;
            }
            let failed = stack.pop().expect("parser stack is nonempty");
            caps.args.truncate(failed.mark.0);
            caps.spans.truncate(failed.mark.0);
            caps.path.truncate(failed.mark.1);
            if let Some(parent) = stack.last() {
                caps.args.truncate(parent.mark.0);
                caps.spans.truncate(parent.mark.0);
                caps.path.truncate(parent.mark.1);
            }
        }
    }

    /// The executable greedy child of `cur` (`greedyString`/`message`) that reads the text after the trailing separators of
    /// `line` (empty when the line ends in one separator after a redirect), recorded in `caps`.
    fn greedy_rest(&self, line: &str, cur: usize, src: &ParseSource, caps: &mut Captures) -> Option<usize> {
        let body_end = line.trim_end().len();
        let g = self.nodes[cur].children.iter().copied().find(|&g| {
            self.usable(g, src)
                && self.nodes[g].executable
                && matches!(&self.nodes[g].kind, NodeKind::Argument { arg: ArgumentKind::Greedy | ArgumentKind::Message, .. })
        })?;
        // Brigadier consumes a single ASCII space, not the first byte of
        // an arbitrary Unicode whitespace character.
        let start = body_end + 1;
        let rest = line[body_end..].strip_prefix(' ')?.to_string();
        caps.args.push(rest.clone());
        caps.spans.push((start, line.len()));
        caps.path.push((g, rest));
        Some(g)
    }

    /// Brigadier's error for a line that did not parse, rendered for RCON ([`syntax_error`]):
    /// `CommandDispatcher.parseNodes` walked as far as it gets, then
    /// `Commands.getParseException` / `finishParsing` (`Commands`):
    ///
    /// * the whole line was read but ends on a node without a command → `dispatcherUnknownCommand`
    ///   at the end of the input (`/time query`);
    /// * exactly one argument rejected the next token → that argument's own exception at its own
    ///   cursor (`Expected integer`, `Invalid unit`, `Unknown game mode: …`);
    /// * otherwise, before any node parsed → `dispatcherUnknownCommand` at the reader cursor
    ///   (`/foo`), and after one → `dispatcherUnknownArgument` (`Incorrect argument for
    ///   command`) at the start of the token no child took.
    pub fn parse_error(&self, line: &str) -> String {
        self.parse_error_source(line, &ParseSource::level(u8::MAX))
    }

    /// [`Dispatcher::parse_error`] for a source with its permission snapshot (see [`Dispatcher::source`]).
    pub fn parse_error_source(&self, line: &str, src: &ParseSource) -> String {
        let (message, cursor) = self.parse_failure_source(line, src);
        syntax_error(line, cursor, message)
    }

    /// The raw message and the byte cursor of the error [`Dispatcher::parse_error`] renders, for a source at
    /// permission `op` (`CommandSyntaxException.getRawMessage` / `getCursor`, before the context suffix).
    pub fn parse_failure(&self, line: &str, op: u8) -> (String, usize) {
        self.parse_failure_source(line, &ParseSource::level(op))
    }

    /// `parse_failure` for a source with its permission snapshot (see [`Dispatcher::parse_source`]).
    pub fn parse_failure_source(&self, line: &str, src: &ParseSource) -> (String, usize) {
        // The same cursor-0 failure as `parse_source` for a leading separator (`command.unknown.command` at 0).
        if line.starts_with(char::is_whitespace) {
            return (lang_msg(UNKNOWN_COMMAND, &[]), 0);
        }
        // The separators after the command text are unread (see `parse_as`): the tree is read to the end of
        // the command, so the error is `dispatcherUnknownArgument` at the reader's cursor, not an incomplete
        // command. `body` is the line without them.
        let body = line.trim_end();
        let tokens: Vec<&str> = body.split_whitespace().collect();
        if tokens.is_empty() {
            return (lang_msg(UNKNOWN_COMMAND, &[]), 0);
        }
        // At the root Brigadier stops at the first literal space, not a tab
        // (`parse_source`): a tab inside the first word makes the whole line an
        // unknown command at 0.
        if tokens[0].len() != line.find(' ').unwrap_or(line.len()) {
            return (lang_msg(UNKNOWN_COMMAND, &[]), 0);
        }
        // A placeholder has no root whose children could reject the token; the
        // whole command is unknown at cursor 0 rather than an indexing panic.
        if self.nodes.is_empty() {
            return (lang_msg(UNKNOWN_COMMAND, &[]), 0);
        }
        let stuck = self.stuck(line, 0, &tokens, true, src);
        if stuck.at_end {
            // Brigadier's reader after the last node: the separator is skipped when `canRead(2)` (or `canRead(1)`
            // after a redirect), and what is left unread makes the error. One trailing space after a plain node
            // stays unread (`dispatcherUnknownArgument` at that space). Two or more skip one separator, and the
            // argument children of the last node read the empty text at the second (`CommandDispatcher.parseNodes`):
            // one grammar error is the parse error, otherwise the reader is left at the second separator. A redirect
            // with one space left reads it, and the redirect target then finds the end (`dispatcherUnknownCommand` at
            // the line's end, `Commands.getParseException`, `Commands`).
            let trailing = line.len() - body.len();
            if trailing == 0 || (stuck.redirect && trailing == 1) {
                return (lang_msg(UNKNOWN_COMMAND, &[]), line.len());
            }
            // A branch past an executable argument node failed and the reader was
            // reset to that node's next token (`stuck.reset`): the unread tail
            // reports there, whatever separators trail the line.
            if let Some(reset) = stuck.reset {
                return (lang_msg("command.unknown.argument", &[]), reset);
            }
            if trailing == 1 {
                return (lang_msg("command.unknown.argument", &[]), body.len());
            }
            let at = body.len() + 1;
            let errors = self.empty_tail_errors(stuck.node, src, at);
            if let [only] = errors.as_slice() {
                return (only.message(), only.cursor);
            }
            return (lang_msg("command.unknown.argument", &[]), at);
        }
        if let [only] = stuck.errors.as_slice() {
            return (only.message(), only.cursor);
        }
        let key = if stuck.root { UNKNOWN_COMMAND } else { "command.unknown.argument" };
        (lang_msg(key, &[]), stuck.cursor)
    }

    /// `CommandDispatcher.parseNodes` from `cur` over `tokens`, for a line `parse_exact`
    /// rejected: a matching literal is the only candidate (`getRelevantNodes`), otherwise every
    /// argument child is tried; the children that parse are followed and the best result is
    /// kept like Brigadier's sort (the input read to the end first, then one without errors).
    fn stuck(&self, line: &str, cur: usize, tokens: &[&str], root: bool, src: &ParseSource) -> Stuck {
        struct Frame {
            cur: usize,
            token: usize,
            root: bool,
            hopped: bool,
            cursor: usize,
            candidates: Option<Vec<usize>>,
            next_candidate: usize,
            errors: Vec<SyntaxError>,
            best: Option<Stuck>,
            reset: Option<usize>,
        }
        let mut stack = vec![Frame {
            cur,
            token: 0,
            root,
            hopped: false,
            cursor: 0,
            candidates: None,
            next_candidate: 0,
            errors: Vec::new(),
            best: None,
            reset: None,
        }];
        let mut result: Option<Stuck> = None;
        loop {
            if let Some(child) = result.take() {
                let Some(frame) = stack.last_mut() else { return child };
                let better = match &frame.best {
                    None => true,
                    Some(best) => {
                        (child.at_end && !best.at_end)
                            || (child.at_end == best.at_end && child.errors.is_empty() && !best.errors.is_empty())
                    }
                };
                if better {
                    frame.best = Some(child);
                }
                continue;
            }
            let Some(frame) = stack.last_mut() else { unreachable!("diagnostic parser result was returned") };
            if frame.token == tokens.len() {
                result = Some(Stuck {
                    at_end: true,
                    cursor: line.len(),
                    errors: Vec::new(),
                    root: frame.root,
                    redirect: self.nodes[frame.cur].redirect.is_some(),
                    node: frame.cur,
                    reset: frame.reset,
                });
                stack.pop();
                continue;
            }
            if !frame.hopped && self.nodes[frame.cur].children.is_empty() {
                frame.hopped = true;
                if let Some(r) = self.nodes[frame.cur].redirect {
                    frame.cur = r;
                }
            }
            if frame.candidates.is_none() {
                frame.cursor = offset_in(line, tokens[frame.token]);
                let literal = self.nodes[frame.cur].children.iter().copied().find(|&c| {
                    self.usable(c, src)
                        && matches!(&self.nodes[c].kind, NodeKind::Literal(name) if name == tokens[frame.token])
                });
                frame.candidates = Some(match literal {
                    Some(c) => vec![c],
                    None => self.nodes[frame.cur]
                        .children
                        .iter()
                        .copied()
                        .filter(|&c| !matches!(self.nodes[c].kind, NodeKind::Literal(_)) && self.usable(c, src))
                        .collect(),
                });
                if frame.candidates.as_ref().unwrap().is_empty() && frame.token > 0 {
                    // No child can take this token: Brigadier's reader stands one
                    // separator past the previous token here (`parseNodes` skips
                    // the separator before looking for a child), so with two
                    // separators the second is where reading stopped.
                    frame.cursor = line[..offset_in(line, tokens[frame.token])].trim_end().len() + 1;
                }
            }
            if frame.next_candidate == frame.candidates.as_ref().unwrap().len() {
                let frame = stack.pop().expect("diagnostic parser stack is nonempty");
                result = Some(frame.best.unwrap_or(Stuck {
                    at_end: false,
                    cursor: frame.cursor,
                    errors: frame.errors,
                    root: frame.root,
                    redirect: false,
                    node: frame.cur,
                    reset: frame.reset,
                }));
                continue;
            }
            let c = frame.candidates.as_ref().unwrap()[frame.next_candidate];
            frame.next_candidate += 1;
            match self.try_child(line, c, &tokens[frame.token..], src) {
                Ok(n) => {
                    let next_token = frame.token + n;
                    // Past an argument node, a failed child branch resets the
                    // reader to the cursor saved before that child — but only a
                    // sibling argument branch can fail after this child, so only
                    // a node with two or more argument children to try
                    // (`teleport`'s targets: location or destination; the
                    // targets node itself carries no command in vanilla's tree,
                    // so its own executability does not gate the reset) resets.
                    // A literal-branching argument (`bossbar`'s id: name/value/…)
                    // and a single-child argument (`spectate`'s target) keep the
                    // reader where the child ended.
                    let reset = frame.reset.or_else(|| {
                        let arg_siblings = self.nodes[frame.cur]
                            .children
                            .iter()
                            .filter(|&&c| {
                                self.usable(c, src) && matches!(self.nodes[c].kind, NodeKind::Argument { .. })
                            })
                            .count();
                        (matches!(self.nodes[frame.cur].kind, NodeKind::Argument { .. }) && arg_siblings >= 2)
                            .then(|| offset_in(line, tokens[frame.token]))
                    });
                    stack.push(Frame {
                        cur: c,
                        token: next_token,
                        root: false,
                        hopped: false,
                        cursor: 0,
                        candidates: None,
                        next_candidate: 0,
                        errors: Vec::new(),
                        best: None,
                        reset,
                    })
                }
                Err(Some(error)) => frame.errors.push(error),
                Err(None) => frame.errors.push(SyntaxError::new("command.unknown.argument", Vec::new(), frame.cursor)),
            }
        }
    }

    /// The grammar errors of the argument children of `node` once `stuck` ran out of tokens and the line ends in two or
    /// more separators: the argument children read the empty text at `at` (the second separator). A redirect node has no
    /// children of its own, so its target's children read it.
    fn empty_tail_errors(&self, node: usize, src: &ParseSource, at: usize) -> Vec<SyntaxError> {
        let node = match self.nodes[node].redirect {
            Some(r) if self.nodes[node].children.is_empty() => r,
            _ => node,
        };
        self.nodes[node]
            .children
            .iter()
            .filter_map(|&c| match &self.nodes[c].kind {
                NodeKind::Argument { arg, .. } if self.usable(c, src) => Self::empty_arg_error(arg, at, src.selectors),
                _ => None,
            })
            .collect()
    }

    /// The grammar error of argument `arg` read from the empty text at `at`, the second of two trailing separators. The
    /// messages and cursors are vanilla's (`command_parse` oracle): the number and range parsers report at `at`; a
    /// coordinate, an item id and an SNBT value read one separator further, at the end of the line. Arguments whose
    /// empty text is valid report nothing.
    fn empty_arg_error(arg: &ArgumentKind, at: usize, selectors: bool) -> Option<SyntaxError> {
        let (key, cursor) = match arg {
            ArgumentKind::IntRange => ("argument.range.empty", at),
            ArgumentKind::Entity { .. } | ArgumentKind::Player => ("argument.entity.invalid", at),
            ArgumentKind::Vec3 | ArgumentKind::Rotation | ArgumentKind::Vec2 => ("argument.pos.missing.double", at + 1),
            ArgumentKind::BlockPos | ArgumentKind::ColumnPos => ("argument.pos.missing.int", at + 1),
            ArgumentKind::ItemPredicate => ("argument.id.invalid", at + 1),
            ArgumentKind::Item => return Some(SyntaxError::new("argument.item.id.invalid", vec!["minecraft:".into()], at)),
            ArgumentKind::Resource { registry } | ArgumentKind::ResourceOrTag { registry } => {
                return Some(SyntaxError::new("argument.resource.not_found", vec!["minecraft:".into(), registry.to_string()], at));
            }
            ArgumentKind::NbtCompound | ArgumentKind::NbtTag | ArgumentKind::Component | ArgumentKind::Style | ArgumentKind::LootModifier => {
                ("snbt.parser.expected_unquoted_string", at + 1)
            }
            ArgumentKind::EntityAnchor => return Some(SyntaxError::new("argument.anchor.invalid", vec![String::new()], at)),
            _ => return check_arg(arg, "", at, "", selectors).err(),
        };
        Some(SyntaxError::new(key, Vec::new(), cursor))
    }

    /// First-match walk without backtracking (diagnostic fallback), over the children a source may use.
    fn parse_greedy(&self, line: &str, mut tokens: &[&str], src: &ParseSource) -> Option<Parsed> {
        let mut cur = 0usize;
        let mut args = Vec::new();
        let mut spans = Vec::new();
        while !tokens.is_empty() {
            if self.nodes[cur].children.is_empty() && let Some(target) = self.nodes[cur].redirect {
                cur = target;
            }
            // Diagnostics may select the first partial branch, but must never
            // accept text or consume a different extent than the exact walk.
            let children = &self.nodes[cur].children;
            let literal = children.iter().copied().find(|&c| {
                self.usable(c, src) && matches!(&self.nodes[c].kind, NodeKind::Literal(name) if name == tokens[0])
            });
            let (c, n) = if let Some(c) = literal {
                (c, self.try_child(line, c, tokens, src).ok()?)
            } else {
                children.iter().copied().filter(|&c| self.usable(c, src)).find_map(|c| {
                    self.try_child(line, c, tokens, src).ok().map(|n| (c, n))
                })?
            };
            let (used, rest) = tokens.split_at(n);
            if let NodeKind::Argument { arg, .. } = &self.nodes[c].kind {
                if matches!(arg, ArgumentKind::Vec3 | ArgumentKind::BlockPos | ArgumentKind::Rotation | ArgumentKind::Vec2 | ArgumentKind::ColumnPos) {
                    for &t in used {
                        let at = offset_in(line, t);
                        args.push(t.to_string());
                        spans.push((at, at + t.len()));
                    }
                } else {
                    let end = offset_in(line, used[n - 1]) + used[n - 1].len();
                    args.push(used.join(" "));
                    spans.push((offset_in(line, used[0]), end));
                }
            }
            tokens = rest;
            cur = c;
        }
        Some(Parsed { args, spans, node: cur, ok: self.nodes[cur].executable, source_level: None, path: Vec::new(), exec: None })
    }

}

#[cfg(test)]
mod ft7_parser_tests {
    use super::*;

    #[test]
    fn bottom_up_husk_pruning_drops_deep_non_executable_chains() {
        let mut d = Dispatcher::new();
        // Build a 4-deep non-executable literal chain whose leaf requires op 4:
        // a (op 0) -> b (op 0) -> c (op 0) -> d_leaf (op 4, executable).
        let a = d.child(0, NodeKind::Literal("ft7_chain_a".into()), 0);
        let b = d.child(a, NodeKind::Literal("ft7_chain_b".into()), 0);
        let c = d.child(b, NodeKind::Literal("ft7_chain_c".into()), 0);
        let leaf = d.child(c, NodeKind::Literal("ft7_chain_leaf".into()), 4);
        d.mark_executable(leaf);

        let (op0_nodes, _) = d.wire_nodes(0, None);
        let has_a_op0 = op0_nodes.iter().any(|n| {
            matches!(&n.stub, CommandNodeStub::Literal { name } if name == "ft7_chain_a")
        });
        assert!(!has_a_op0, "entire non-executable husk chain must be pruned for op 0");

        let (op4_nodes, _) = d.wire_nodes(4, None);
        let has_leaf_op4 = op4_nodes.iter().any(|n| {
            matches!(&n.stub, CommandNodeStub::Literal { name } if name == "ft7_chain_leaf")
        });
        assert!(has_leaf_op4, "chain must survive when leaf is accessible for op 4");
    }

    /// A plugin command gated on `example.host` with the declaring
    /// plugin's staff → host children: the one predicate behind execution,
    /// typed-argument reachability, and visible trees grants a staff-only
    /// snapshot, refuses an explicit host denial under it, and refuses an
    /// empty snapshot.
    #[test]
    fn plugin_permission_inheritance_reaches_execution_and_visibility() {
        use beichen_state::permissions::{PermissionCache, PermissionInheritance};

        let mut d = Dispatcher::new();
        let root = d.child(0, NodeKind::Literal("ft7_perm".into()), 0);
        let mut children: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        children.insert("example.staff".into(), vec!["example.host".into(), "example.vip".into()]);
        children.insert("example.host".into(), vec!["example.vip".into()]);
        assert!(d.set_plugin_permission(
            &["ft7_perm".to_string()],
            PluginCommandPermission {
                nodes: vec![("example.host".into(), None)],
                parent: None,
                op: 1,
                inheritance: PermissionInheritance::from_children(&children),
            },
            PermissionCache::default(),
        ));
        let uuid = uuid::Uuid::from_u128(7);
        let allows = |nodes: &[(&str, bool)]| {
            let snapshot = beichen_player::PermSnapshot::from_nodes(nodes.iter().copied());
            d.plugin_permission_allows(root, 0, Some(&snapshot), Some(uuid))
        };
        assert!(allows(&[("example.staff", true)]), "staff-only reaches the host-gated node");
        assert!(allows(&[("example.host", true)]), "direct grant still works");
        assert!(!allows(&[("example.staff", true), ("example.host", false)]), "explicit deny outranks inheritance");
        assert!(!allows(&[]), "no grant, no entry");
        assert!(!allows(&[("example.vip", true)]), "inheritance never flows upward to host");
    }

    #[test]
    fn unicode_case_insensitive_root_lookup_and_prefix_matching() {
        let mut d = Dispatcher::new();
        let mec = d.literal("mecánicas");
        let exito = d.literal("éxito");
        let cmd = d.literal("cmd");

        assert_eq!(d.root_of("mecánicas"), Some(mec));
        assert_eq!(d.root_of("MECÁNICAS"), Some(mec));
        assert_eq!(d.root_of("ÉXITO"), Some(exito));
        assert_eq!(d.root_of("CMD"), Some(cmd));

        assert!(starts_with_ignore_case_unicode("mecánicas", "MECÁ"));
        assert!(starts_with_ignore_case_unicode("éxito", "Éx"));
        assert!(starts_with_ignore_case_unicode("cmd", "CM"));
        assert!(!starts_with_ignore_case_unicode("mecánicas", "MECA"));
        assert!(!starts_with_ignore_case_unicode("éxito", "Ex"));

        assert_eq!(d.literal_child_ignore_case(0, "MECÁNICAS"), Some(mec));
        assert_eq!(d.literal_child_ignore_case(0, "CMD"), Some(cmd));
    }

    /// One root literal with one executable argument child, for the grammar checks.
    fn tiny(arg: ArgumentKind) -> Dispatcher {
        let mut d = Dispatcher::new();
        let root = d.literal("t");
        let a = d.child(root, NodeKind::Argument { name: "a".into(), arg }, 0);
        d.mark_executable(a);
        d
    }

    #[test]
    fn message_arguments_validate_selector_components() {
        let d = tiny(ArgumentKind::Message);
        // Unknown variables are literal text; a malformed selector component is not.
        assert!(d.parse_as("t @x hello @", 2).is_some());
        assert!(d.parse_as("t hi @e[type=pig] there", 2).is_some());
        assert!(d.parse_as("t @e[", 2).is_none());
        assert_eq!(d.parse_failure("t @e[", 2), ("Expected end of options".to_string(), 5));
        assert_eq!(d.parse_failure("t @a[limit=0]", 2), ("Limit must be at least 1".to_string(), 11));
        // Without selector permission the same text is literal (`/me` at permission 0).
        assert!(d.parse_as("t @e[", 0).is_some());
    }

    #[test]
    fn game_profile_arguments_read_selectors_like_entities() {
        let d = tiny(ArgumentKind::GameProfile);
        assert!(d.parse_as("t @a", 4).is_some());
        assert!(d.parse_as("t Steve", 4).is_some());
        assert!(d.parse_as("t @s", 4).is_none());
        assert_eq!(
            d.parse_failure("t @s", 4),
            (
                "Only players may be affected by this command, but the provided selector includes entities".to_string(),
                4
            )
        );
        assert_eq!(
            d.parse_failure("t @x", 4),
            ("Unknown selector type '@x'".to_string(), 3)
        );
        // The selector spans tokens, so the valueless option reports at its key.
        assert_eq!(
            d.parse_failure("t @e[ x", 4),
            ("Expected value for option 'x'".to_string(), 6)
        );
    }

    #[test]
    fn score_comparisons_require_single_entities_and_slot_sources_resolve_before_dispatch() {
        let single = tiny(ArgumentKind::ScoreHolderOne);
        assert!(single.parse_as("t @a", 4).is_none());
        assert_eq!(single.parse_failure("t @a", 4).1, 4);
        assert!(single.parse_as("t @e[limit=1]", 4).is_some());
        assert!(tiny(ArgumentKind::ScoreHolder).parse_as("t @a", 4).is_some());
        let slots = tiny(ArgumentKind::SlotSource);
        assert!(slots.parse_as("t container.*", 4).is_some());
        assert!(slots.parse_as("t {type:\"empty\"}", 4).is_some());
        assert!(slots.parse_as("t [{type:\"empty\"}]", 4).is_some());
        assert!(slots.parse_as("t {source:\"container\"}", 4).is_none());
        assert_eq!(slots.parse_failure("t nope", 4).1, 6);
    }

    #[test]
    fn entity_names_are_name_or_uuid_and_double_space_reads_empty() {
        let d = tiny(ArgumentKind::Entity { single: true, players_only: true });
        assert!(d.parse_as("t Steve_1", 4).is_some());
        // A UUID may identify a nonplayer entity, unlike a bare player name.
        assert!(d.parse_as("t 00000000-0000-0000-0000-000000000000", 4).is_none());
        let entities = tiny(ArgumentKind::Entity { single: true, players_only: false });
        assert!(entities.parse_as("t 00000000-0000-0000-0000-000000000000", 4).is_some());
        assert!(d.parse_as("t é", 4).is_none());
        assert_eq!(d.parse_failure("t é", 4), ("Invalid name or UUID".to_string(), 2));
        assert!(d.parse_as("t xyyyyyyyyyyyyyyyy", 4).is_none());
        // A second separator makes the argument read the empty text at it.
        assert!(d.parse_as("t  Steve", 4).is_none());
        assert_eq!(d.parse_failure("t  Steve", 4), ("Invalid name or UUID".to_string(), 2));
        // A quoted name is read as a string first; an unclosed quote fails at the line's end.
        assert!(d.parse_as("t \"Steve_1\"", 4).is_some());
        assert_eq!(d.parse_failure("t \"Bob", 4), ("Unclosed quoted string".to_string(), 6));
        assert_eq!(d.parse_failure("t \"Bob x", 4), ("Unclosed quoted string".to_string(), 8));
        // A bare `@` before a separator is the unknown type `'@ '`, not the end-of-line missing type.
        assert_eq!(
            d.parse_failure("t @ x", 4),
            ("Unknown selector type '@ '".to_string(), 3)
        );
        assert_eq!(d.parse_failure("t @", 4), ("Missing selector type".to_string(), 3));
    }

    #[test]
    fn phrase_arguments_read_quoted_strings() {
        let d = tiny(ArgumentKind::Phrase);
        assert!(d.parse_as("t \"quoted phrase\"", 2).is_some());
        assert!(d.parse_as("t 'quoted phrase'", 2).is_some());
        assert!(d.parse_as("t plain", 2).is_some());
        assert_eq!(
            d.parse_failure("t \"unterminated", 2),
            ("Unclosed quoted string".to_string(), 15)
        );
        let (msg, cursor) = d.parse_failure("t \"bad\\escape\"", 2);
        assert!(msg.contains("Invalid escape sequence '\\e'"), "{msg}");
        assert_eq!(cursor, 7);
    }

    #[test]
    fn word_arguments_end_at_the_unquoted_charset() {
        let d = tiny(ArgumentKind::Word);
        assert!(d.parse_as("t bad-name_1.2", 2).is_some());
        assert!(d.parse_as("t bad!name", 2).is_none());
        assert_eq!(
            d.parse_failure("t bad!name", 2),
            (
                "Expected whitespace to end one argument, but found trailing data".to_string(),
                5
            )
        );
    }

    #[test]
    fn hex_color_arguments_read_hex_pairs() {
        let d = tiny(ArgumentKind::HexColor);
        assert!(d.parse_as("t ff0000", 2).is_some());
        assert!(d.parse_as("t gggggg", 2).is_none());
        assert_eq!(
            d.parse_failure("t gggggg", 2),
            ("Could not parse command: Error at index 0 in: \"gg\"".to_string(), 8)
        );
    }

    #[test]
    fn block_tag_predicates_check_tag_and_properties() {
        let d = tiny(ArgumentKind::BlockPredicate);
        assert!(d.parse_as("t #minecraft:logs[axis=y]", 4).is_some());
        assert!(d.parse_as("t #minecraft:logs{}", 4).is_some());
        assert!(d.parse_as("t #minecraft:logs[axis=y,]", 4).is_some());
        assert_eq!(
            d.parse_failure("t #nope", 4),
            ("Unknown block tag 'minecraft:nope'".to_string(), 2)
        );
        let (msg, _) = d.parse_failure("t #minecraft:logs[axis]", 4);
        assert!(msg.contains("Expected value for property 'axis' on block minecraft:"), "{msg}");
        let (msg, _) = d.parse_failure("t #minecraft:logs[axis=y,axis=x]", 4);
        assert!(msg.contains("Property 'axis' can only be set once for block minecraft:"), "{msg}");
        let (msg, cursor) = d.parse_failure("t #minecraft:logs[", 4);
        assert_eq!(msg, "Expected closing ] for block state properties");
        assert_eq!(cursor, 18);
    }

    #[test]
    fn inline_loot_values_are_decoded_at_parse_time() {
        let predicate = tiny(ArgumentKind::LootPredicate);
        assert!(predicate.parse_as("t {type:\"minecraft:random_chance\",chance:0.5}", 4).is_some());
        assert!(predicate.parse_as("t {}", 4).is_none());
        assert_eq!(
            predicate.parse_failure("t {}", 4),
            ("Failed to parse structure: No key type in MapLike[{}]".to_string(), 4)
        );
        let (msg, _) = predicate.parse_failure("t {type:\"minecraft:nope\"}", 4);
        assert!(msg.contains("minecraft:loot_condition_type"), "{msg}");

        let modifier = tiny(ArgumentKind::LootModifier);
        assert!(modifier.parse_as("t {type:\"minecraft:set_count\",count:1}", 4).is_some());
        assert!(modifier.parse_as("t {}", 4).is_none());
        // The dispatch reads `type`, not the datapack-file `function` key.
        assert!(modifier.parse_as("t {\"function\":\"minecraft:set_count\",count:1}", 4).is_none());
        let (msg, _) = modifier.parse_failure("t {}", 4);
        assert!(msg.starts_with("Failed to parse structure: Failed to parse either. First: No key type in MapLike[{}]"), "{msg}");
    }

    #[test]
    fn inline_dialogs_check_type_and_title() {
        let d = tiny(ArgumentKind::Dialog);
        assert!(d.parse_as("t {type:\"notice\",title:\"hi\"}", 4).is_some());
        assert!(d.parse_as("t {type:\"minecraft:nope\"}", 4).is_none());
        let (msg, _) = d.parse_failure("t {type:\"minecraft:nope\"}", 4);
        assert!(msg.contains("minecraft:dialog_type"), "{msg}");
        assert_eq!(
            d.parse_failure("t Bad", 4),
            ("Failed to parse structure: Not a map: \"Bad\"".to_string(), 5)
        );
        assert!(d.parse_as("t foo:bar", 4).is_none());
        let mut active = ParseRegistries::vanilla();
        active.dialogs.insert("foo:bar".to_string());
        d.set_parse_registries(active);
        assert!(d.parse_as("t foo:bar", 4).is_some());
    }

    #[test]
    fn inline_providers_are_decoded_at_parse_time() {
        let d = tiny(ArgumentKind::ContextIntProvider);
        assert!(d.parse_as("t {type:\"minecraft:constant\",value:3}", 4).is_some());
        assert!(d.parse_as("t {min:1,max:5}", 4).is_none());
        let (msg, _) = d.parse_failure("t {min:1,max:5}", 4);
        assert!(msg.contains("No key type in MapLike"), "{msg}");
        let (msg, _) = d.parse_failure("t {type:\"minecraft:uniform\",min_inclusive:1,max_inclusive:5}", 4);
        assert!(msg.contains("No key max in MapLike"), "{msg}");
        assert!(msg.contains("No key min in MapLike"), "{msg}");
        let (msg, _) = d.parse_failure("t {type:\"minecraft:nope\"}", 4);
        assert!(msg.contains("context_int_provider_type"), "{msg}");
        let (msg, _) = d.parse_failure("t [1,2]", 4);
        assert!(msg.contains("Not a map: [1,2]"), "{msg}");
    }

    #[test]
    fn nbt_compounds_do_not_swallow_following_tokens() {
        let d = tiny(ArgumentKind::NbtCompound);
        assert!(d.parse_as("t {a:1}", 4).is_some());
        assert!(d.parse_as("t {} extra", 4).is_none());
        assert_eq!(
            d.parse_failure("t {} extra", 4).1,
            5
        );
        // The number detail is wrapped in single quotes, as vanilla words it.
        assert_eq!(
            d.parse_failure("t {a:300b}", 4),
            (
                "Failed to parse number 'Value out of range. Value:\"300\" Radix:10'".to_string(),
                9
            )
        );
    }

    #[test]
    fn identifiers_accept_an_empty_namespace() {
        assert!(identifier_arg(":x", 0).is_ok());
        assert_eq!(identifier_arg("minecraft::x", 3).unwrap_err().cursor, 3);
        let d = Dispatcher::new();
        assert_eq!(
            d.parse_failure("attribute @s minecraft:air_drag_modifier modifier add :x x", 4),
            ("Expected double".to_string(), 57)
        );
    }

    #[test]
    fn enum_words_fail_after_the_word() {
        let d = tiny(ArgumentKind::Heightmap);
        assert_eq!(d.parse_failure("t surface", 2), ("Invalid value 'surface'".to_string(), 9));
        assert!(tiny(ArgumentKind::Heightmap).parse_as("t world_surface", 2).is_some());
        let d = tiny(ArgumentKind::TemplateRotation);
        assert_eq!(d.parse_failure("t clockwise", 2), ("Invalid value 'clockwise'".to_string(), 11));
    }

    #[test]
    fn component_lists_join_element_errors_last_first() {
        let (tag, _) = mc_nbt::snbt::parse_prefix("[1,2]").unwrap();
        assert_eq!(
            component_inner_error(&tag).unwrap(),
            "Failed to parse either. First: Failed to parse either. First: Not a string; Second: Failed to parse either. First: Failed to parse either. First: Not a string; Second: Not a list: 2; Second: Not a map: 2; Failed to parse either. First: Failed to parse either. First: Not a string; Second: Not a list: 1; Second: Not a map: 1; List must have contents; Second: Not a map: [1,2]"
        );
    }

    #[test]
    fn block_tag_predicates_read_properties_before_the_close() {
        let d = tiny(ArgumentKind::BlockPredicate);
        let (msg, cursor) = d.parse_failure("t #minecraft:logs[ x", 4);
        assert!(msg.contains("Expected value for property 'x' on block minecraft:"), "{msg}");
        assert_eq!(cursor, 19);
        let (msg, cursor) = d.parse_failure("t #minecraft:logs[axis=y x", 4);
        assert_eq!(msg, "Expected closing ] for block state properties");
        assert_eq!(cursor, 25);
    }

    #[test]
    fn vec2_reads_local_coordinates_but_rotation_does_not() {
        assert_eq!(two_coords("^ ^", false, "argument.pos2d.incomplete", true).unwrap(), 3);
        let e = two_coords("^ ^", false, "argument.rotation.incomplete", false).unwrap_err();
        assert_eq!(e.cursor, 0);
    }

    #[test]
    fn failure_walk_reports_separator_cursors() {
        let d = Dispatcher::new();
        // A failed branch past the executable targets node resets the reader to
        // the position of the location/destination argument.
        assert_eq!(
            d.parse_failure("teleport @s 0 64 0 ", 4),
            ("Incorrect argument for command".to_string(), 12)
        );
        assert_eq!(
            d.parse_failure("teleport @s 0 64 0  ", 4),
            ("Incorrect argument for command".to_string(), 12)
        );
        assert_eq!(d.parse_failure("tp @s @s ", 4), ("Incorrect argument for command".to_string(), 6));
        // One child only: no sibling fails after it, so the reader stays at the tail.
        assert_eq!(
            d.parse_failure("spectate @s @s ", 4),
            ("Incorrect argument for command".to_string(), 14)
        );
        // A second separator makes the next argument's text empty.
        let (msg, cursor) = d.parse_failure("execute facing entity @s  x", 4);
        assert!(msg.contains("Invalid entity anchor position ''"), "{msg}");
        assert_eq!(cursor, 25);
        let (msg, cursor) = d.parse_failure("loot replace entity @s  x", 4);
        assert!(msg.contains("Unknown slot ''"), "{msg}");
        assert_eq!(cursor, 23);
        let (msg, cursor) = d.parse_failure("scoreboard objectives add word  x", 4);
        assert!(msg.contains("Unknown criterion ''"), "{msg}");
        assert_eq!(cursor, 31);
        assert_eq!(
            d.parse_failure("execute align  x", 4),
            ("Incorrect argument for command".to_string(), 15)
        );
        assert_eq!(
            d.parse_failure("bossbar set minecraft:stone value 1  x", 4),
            ("Incorrect argument for command".to_string(), 36)
        );
        assert_eq!(
            d.parse_failure("defaultgamemode survival  x", 4),
            ("Incorrect argument for command".to_string(), 25)
        );
        // A tab is no separator at the root.
        assert_eq!(
            d.parse_failure("time\tset 1", 4),
            ("Unknown or incomplete command. See below for error".to_string(), 0)
        );
        assert_eq!(d.parse_failure("spreadplayers ^ ^ x", 4), ("Expected float".to_string(), 18));
        assert_eq!(
            d.parse_failure("particle minecraft:dust{", 4),
            ("Expected literal \"".to_string(), 24)
        );
        assert_eq!(
            d.parse_failure("loot replace entity @s container.0 fish {", 4),
            ("Expected literal \"".to_string(), 41)
        );
        assert_eq!(
            d.parse_failure("execute if function Foo:bar", 4),
            (
                "Expected whitespace to end one argument, but found trailing data".to_string(),
                20
            )
        );
    }

    #[test]
    fn parse_caches_reuse_entries_and_clear_on_registry_reload() {
        let d = Dispatcher::new();

        let p1 = d.cached_parse_line("say hello").expect("valid line");
        let p2 = d.cached_parse_line("say hello").expect("cached line");
        assert_eq!(p1.node, p2.node);
        assert_eq!(p1.args, p2.args);
        assert_eq!(d.fn_line_cache.read().unwrap().len(), 1);
        assert!(d.cached_parse_line("definitely_not_a_command").is_none());
        assert_eq!(d.fn_line_cache.read().unwrap().len(), 1);

        let s1 = d.cached_slot_spec("hotbar.0").expect("valid slot spec");
        let s2 = d.cached_slot_spec("hotbar.0").expect("cached slot spec");
        assert!(std::sync::Arc::ptr_eq(&s1, &s2));
        assert_eq!(d.slot_spec_cache.read().unwrap().len(), 1);

        let i1 = d
            .cached_item_predicate("minecraft:cookie[minecraft:custom_data~{a:1b}]")
            .expect("valid item predicate");
        let i2 = d
            .cached_item_predicate("minecraft:cookie[minecraft:custom_data~{a:1b}]")
            .expect("cached item predicate");
        assert!(std::sync::Arc::ptr_eq(&i1, &i2));
        assert_eq!(d.item_pred_cache.read().unwrap().len(), 1);

        d.set_parse_registries(ParseRegistries::vanilla());
        assert!(d.fn_line_cache.read().unwrap().is_empty());
        assert!(d.slot_spec_cache.read().unwrap().is_empty());
        assert!(d.item_pred_cache.read().unwrap().is_empty());
    }
}
