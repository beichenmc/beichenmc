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

/// `BlockStateParser.parseForBlock`: `name`, then `[k=v,…]`, then `{…}` when `allow_nbt`.
pub fn parse_block_input(tok: &str, allow_nbt: bool) -> Result<BlockInput, BlockStateError> {
    let fail = |key: &'static str, args: Vec<String>, at: usize| BlockStateError { key, args, at };
    let (head, nbt_at) = match tok.find('{') {
        Some(i) if allow_nbt => (&tok[..i], Some(i)),
        _ => (tok, None),
    };
    let (name_raw, props_raw) = match head.split_once('[') {
        Some((n, rest)) => (n, Some((n.len() + 1, rest))),
        None => (head, None),
    };
    let id = if name_raw.contains(':') {
        name_raw.to_string()
    } else {
        format!("minecraft:{name_raw}")
    };
    let block = block::Block::from_name(&id)
        .ok_or_else(|| fail("argument.block.id.invalid", vec![id.clone()], 0))?;
    let mut state = block.default_state();
    let mut names: Vec<String> = Vec::new();
    if let Some((base, rest)) = props_raw {
        let body = rest
            .strip_suffix(']')
            .ok_or_else(|| fail("argument.block.property.unclosed", Vec::new(), head.len()))?;
        let mut at = base;
        if !body.trim().is_empty() {
            for kv in body.split(',') {
                let key_at = at;
                at += kv.len() + 1;
                let (k, v) = kv
                    .split_once('=')
                    .map(|(k, v)| (k.trim(), v.trim()))
                    .ok_or_else(|| {
                        fail(
                            "argument.block.property.novalue",
                            vec![kv.trim().to_string(), id.clone()],
                            key_at + kv.len(),
                        )
                    })?;
                if state.property(k).is_none() {
                    return Err(fail(
                        "argument.block.property.unknown",
                        vec![id.clone(), k.to_string()],
                        key_at,
                    ));
                }
                if names.iter().any(|n| n == k) {
                    return Err(fail(
                        "argument.block.property.duplicate",
                        vec![k.to_string(), id.clone()],
                        key_at,
                    ));
                }
                state = state.with_property(k, v).ok_or_else(|| {
                    fail(
                        "argument.block.property.invalid",
                        vec![id.clone(), v.to_string(), k.to_string()],
                        key_at + k.len() + 1,
                    )
                })?;
                names.push(k.to_string());
            }
        }
    }
    let nbt = match nbt_at {
        None => None,
        Some(i) => {
            let raw = &tok[i..];
            let (tag, used) = mc_nbt::snbt::parse_prefix(raw)
                .map_err(|e| fail(VERBATIM_KEY, vec![e.message], i + e.pos))?;
            let mc_nbt::Tag::Compound(nbt) = tag else {
                return Err(fail("argument.nbt.expected.compound", Vec::new(), i + used));
            };
            if used < raw.len() {
                return Err(fail("command.expected.separator", Vec::new(), i + used));
            }
            Some(nbt)
        }
    };
    Ok(BlockInput { state, props: names, nbt })
}

/// Block state without block-entity NBT (particles, WorldEdit patterns): `name[k=v,…]`.
pub fn parse_block_state(tok: &str) -> Result<BlockState, String> {
    parse_block_input(tok, false).map(|input| input.state).map_err(|e| e.message())
}
