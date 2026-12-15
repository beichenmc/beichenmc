//! Pure vanilla translation formatting (`lang_msg`) and `BlockStateParser`
//! (`name[k=v,...]{nbt}`) shared between `region_jobs`, commands, and plugins.

use mc_data::block::{self, BlockState};

/// Sentinel key whose single argument is rendered verbatim (SNBT parser error text).
pub const VERBATIM_KEY: &str = "%s";

/// Vanilla translation `key` rendered in English (`Component.getString()`).
pub fn lang_msg(key: &str, args: &[&str]) -> String {
    let args = args.iter().map(|a| mc_protocol::text::Text::literal(*a)).collect();
    mc_protocol::text::Text::translatable_with(key, args).to_plain()
}

/// `BlockInput`: parsed block state, explicitly named properties, and optional BE NBT.
pub struct BlockInput {
    pub state: BlockState,
    pub props: Vec<String>,
    pub nbt: Option<mc_nbt::Compound>,
}

/// A `BlockStateParser` failure with translation key, arguments, and byte cursor.
#[derive(Debug)]
pub struct BlockStateError {
    pub key: &'static str,
    pub args: Vec<String>,
    pub at: usize,
}

impl BlockStateError {
    pub fn message(&self) -> String {
        if self.key == VERBATIM_KEY {
            return self.args.first().cloned().unwrap_or_default();
        }
        let args: Vec<&str> = self.args.iter().map(String::as_str).collect();
        lang_msg(self.key, &args)
    }
}

/// The identifier characters at the start of `tok` (`Identifier.isAllowedInIdentifier`:
/// `a-z 0-9 _ - . : /`), the text the block-name read takes. An uppercase letter or a
/// `]` stops the read, so `Minecraft:stone` reads the empty identifier (`minecraft:`)
/// and `oak_stairs]` reads `oak_stairs`.
fn identifier_len(tok: &str) -> usize {
    tok.bytes()
        .take_while(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || matches!(b, b'_' | b':' | b'/' | b'.' | b'-'))
        .count()
}

/// `StringReader.isAllowedInUnquotedString`: `0-9 A-Z a-z _ - . +`, the run a property
/// value reads.
fn unquoted_len(tok: &str) -> usize {
    tok.bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+')).count()
}

/// `BlockStateParser.parseForBlock`: `name`, then `[k=v,…]`, then `{…}` when `allow_nbt`.
pub fn parse_block_input(tok: &str, allow_nbt: bool) -> Result<BlockInput, BlockStateError> {
    let fail = |key: &'static str, args: Vec<String>, at: usize| BlockStateError { key, args, at };
    if tok.starts_with('#') {
        return Err(fail(
            VERBATIM_KEY,
            vec!["Tags aren't allowed here; only actual blocks are".to_string()],
            0,
        ));
    }
    let name_len = identifier_len(tok);
    let name_read = &tok[..name_len];
    let id = match name_read.split_once(':') {
        Some(("", path)) => format!("minecraft:{path}"),
        Some(_) => name_read.to_string(),
        None => format!("minecraft:{name_read}"),
    };
    let block = block::Block::from_name(&id)
        .ok_or_else(|| fail("argument.block.id.invalid", vec![id.clone()], 0))?;
    let mut state = block.default_state();
    let mut names: Vec<String> = Vec::new();
    let bytes = tok.as_bytes();
    let mut pos = name_len;
    if bytes.get(pos) == Some(&b'[') {
        let base = pos + 1;
        let close_at = tok[base..].find(']').map(|close| base + close);
        let body = &tok[base..close_at.unwrap_or(tok.len())];
        let mut last_value_end: Option<usize> = None;
        if !body.trim().is_empty() {
            // A separator before ']' is legal; an empty property in the middle isn't.
            let mut seg_at = base;
            for kv in body.trim_end().split_terminator(',') {
                let seg_end = seg_at + kv.len();
                let trimmed = kv.trim();
                let key_at = seg_at + (kv.len() - kv.trim_start().len());
                let (k, value_raw) = match trimmed.split_once('=') {
                    Some((k, v)) => (k.trim(), Some(v)),
                    None => (trimmed, None),
                };
                // The property is looked up before its value is required, so an
                // unknown bare word (`[ x`) is the unknown-property error at the
                // word, not the missing-value error.
                if state.property(k).is_none() {
                    return Err(fail(
                        "argument.block.property.unknown",
                        vec![id.clone(), k.to_string()],
                        key_at,
                    ));
                }
                let Some(value_raw) = value_raw else {
                    return Err(fail(
                        "argument.block.property.novalue",
                        vec![k.to_string(), id.clone()],
                        key_at + k.len(),
                    ));
                };
                if names.iter().any(|n| n == k) {
                    return Err(fail(
                        "argument.block.property.duplicate",
                        vec![k.to_string(), id.clone()],
                        key_at,
                    ));
                }
                let eq = trimmed.find('=').unwrap_or(0);
                let value_at = key_at + eq + 1 + (value_raw.len() - value_raw.trim_start().len());
                let value_text = value_raw.trim_start();
                let v = &value_text[..unquoted_len(value_text)];
                state = state.with_property(k, v).ok_or_else(|| {
                    fail(
                        "argument.block.property.invalid",
                        vec![id.clone(), v.to_string(), k.to_string()],
                        value_at,
                    )
                })?;
                names.push(k.to_string());
                let value_end = value_at + v.len();
                last_value_end = Some(value_end);
                // Anything past the value's unquoted run (spaces skipped) inside
                // the segment is where the closing `]` was expected.
                let mut p = value_end;
                while p < seg_end && bytes[p] == b' ' {
                    p += 1;
                }
                if p < seg_end {
                    return Err(fail("argument.block.property.unclosed", Vec::new(), p));
                }
                seg_at += kv.len() + 1;
            }
        }
        let Some(close) = close_at else {
            // Past the last value (whitespace skipped) when the `]` is missing,
            // so the error sits on the junk or at the end; a trailing separator
            // is consumed to the end.
            let at = if tok.trim_end().ends_with(',') {
                tok.len()
            } else if let Some(mut p) = last_value_end {
                while bytes.get(p) == Some(&b' ') {
                    p += 1;
                }
                p
            } else {
                tok.len()
            };
            return Err(fail("argument.block.property.unclosed", Vec::new(), at));
        };
        pos = close + 1;
    }
    if pos == tok.len() {
        return Ok(BlockInput { state, props: names, nbt: None });
    }
    if allow_nbt && bytes[pos] == b'{' {
        let raw = &tok[pos..];
        let (tag, used) = mc_nbt::snbt::parse_prefix(raw)
            .map_err(|e| fail(VERBATIM_KEY, vec![e.message], pos + e.pos))?;
        let mc_nbt::Tag::Compound(nbt) = tag else {
            return Err(fail("argument.nbt.expected.compound", Vec::new(), pos + used));
        };
        if used < raw.len() {
            return Err(fail("command.expected.separator", Vec::new(), pos + used));
        }
        return Ok(BlockInput { state, props: names, nbt: Some(nbt) });
    }
    Err(fail("command.expected.separator", Vec::new(), pos))
}

/// Block state without block-entity NBT (particles, WorldEdit patterns): `name[k=v,…]`.
pub fn parse_block_state(tok: &str) -> Result<BlockState, String> {
    parse_block_input(tok, false).map(|input| input.state).map_err(|e| e.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(tok: &str) -> (&'static str, Vec<String>, usize) {
        match parse_block_input(tok, true) {
            Ok(_) => panic!("{tok:?} parsed"),
            Err(e) => (e.key, e.args, e.at),
        }
    }

    #[test]
    fn block_name_reads_identifier_grammar() {
        assert_eq!(err("oak_stairs]"), ("command.expected.separator", Vec::new(), 10));
        assert_eq!(
            err("Minecraft:stone"),
            ("argument.block.id.invalid", vec!["minecraft:".to_string()], 0)
        );
        assert_eq!(
            err("#minecraft:logs"),
            (
                VERBATIM_KEY,
                vec!["Tags aren't allowed here; only actual blocks are".to_string()],
                0
            )
        );
        assert!(parse_block_input(":stone", true).is_ok());
        assert!(parse_block_input("oak_stairs[facing=north]", true).is_ok());
    }

    #[test]
    fn block_properties_read_before_the_close() {
        assert_eq!(
            err("oak_stairs[ x"),
            (
                "argument.block.property.unknown",
                vec!["minecraft:oak_stairs".to_string(), "x".to_string()],
                12
            )
        );
        assert_eq!(err("oak_stairs[facing=north x"), ("argument.block.property.unclosed", Vec::new(), 24));
        assert_eq!(err("oak_stairs[facing=north]x"), ("command.expected.separator", Vec::new(), 24));
        assert_eq!(err("oak_stairs[facing=north"), ("argument.block.property.unclosed", Vec::new(), 23));
    }

    #[test]
    fn block_properties_keep_their_pinned_cursors() {
        assert_eq!(
            err("oak_stairs[facing]"),
            (
                "argument.block.property.novalue",
                vec!["facing".to_string(), "minecraft:oak_stairs".to_string()],
                17
            )
        );
        assert_eq!(
            err("oak_stairs[nope=1]"),
            (
                "argument.block.property.unknown",
                vec!["minecraft:oak_stairs".to_string(), "nope".to_string()],
                11
            )
        );
        assert_eq!(
            err("oak_stairs[facing=up]"),
            (
                "argument.block.property.invalid",
                vec![
                    "minecraft:oak_stairs".to_string(),
                    "up".to_string(),
                    "facing".to_string()
                ],
                18
            )
        );
        assert_eq!(
            err("oak_stairs[facing=north,facing=south]"),
            (
                "argument.block.property.duplicate",
                vec!["facing".to_string(), "minecraft:oak_stairs".to_string()],
                24
            )
        );
        let spaced = parse_block_input("oak_stairs[ facing = north ]", true).expect("spaced properties");
        assert_eq!(spaced.props, vec!["facing".to_string()]);
        assert!(parse_block_input("oak_stairs[facing=north,]", true).is_ok());
        assert!(parse_block_input("minecraft:oak_stairs[facing=north]{a:1}", true).is_ok());
    }
}
