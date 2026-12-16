//! `ClientboundCommands` (`DeclareCommands`) wire translator for protocols 763..=26.4.
//!
//! Remaps every command argument parser ID and safely degrades unknown newer argument
//! parsers to `brigadier:string (SINGLE_WORD)` / `minecraft:word` so older or newer
//! clients never fail to decode a server's command graph.

use crate::generated::{ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::*;

/// Exact 26.4 `minecraft:command_suggestion_type` protocol ID order (`0..=4`).
const SUGGESTION_NAMES: [&str; 5] = [
    "minecraft:ask_server",
    "minecraft:available_sounds",
    "minecraft:summonable_entities",
    "minecraft:post_effects",
    "minecraft:literal",
];

fn suggestion_name_to_id(name: &str) -> i32 {
    SUGGESTION_NAMES
        .iter()
        .position(|&s| s == name)
        .unwrap_or(0) as i32
}

fn suggestion_id_to_name(id: i32) -> &'static str {
    SUGGESTION_NAMES
        .get(id as usize)
        .copied()
        .unwrap_or("minecraft:ask_server")
}

/// 26.4-only parser properties that are absent from `<=26.3` wire schemas.
#[derive(Clone, Copy)]
enum ParserProp264 {
    Bool(bool),
    ContextKeySet(i32),
}

impl ParserProp264 {
    fn write(self, out: &mut Vec<u8>) {
        match self {
            Self::Bool(v) => write_bool(out, v),
            Self::ContextKeySet(id) => write_varint(out, id),
        }
    }
}

/// Safe defaults synthesized when upgrading a `<=26.3` node to a 26.4 parser
/// that now carries one of the new property fields.
fn default_264_parser_prop(parser_name: &str) -> Option<ParserProp264> {
    match parser_name {
        "minecraft:vec2" | "minecraft:vec3" => Some(ParserProp264::Bool(true)),
        "minecraft:context_float_provider" | "minecraft:context_int_provider" => {
            Some(ParserProp264::ContextKeySet(6))
        }
        "minecraft:loot_modifier" => Some(ParserProp264::ContextKeySet(4)),
        "minecraft:loot_predicate" => Some(ParserProp264::ContextKeySet(3)),
        "minecraft:loot_table" => Some(ParserProp264::ContextKeySet(2)),
        "minecraft:slot_source" => Some(ParserProp264::ContextKeySet(5)),
        _ => None,
    }
}

/// Write destination parser properties: 26.4-only properties are preserved
/// between 26.4 peers, stripped on downgrade to `<=26.3`, and synthesized with
/// safe defaults on upgrade from `<=26.3`.
fn emit_parser_properties(
    parser_name: &str,
    src_264: bool,
    dst_264: bool,
    prop_buf: &[u8],
    out: &mut Vec<u8>,
) {
    if src_264 != dst_264 {
        if let Some(default_prop) = default_264_parser_prop(parser_name) {
            if dst_264 {
                default_prop.write(out);
            }
            return;
        }
    }
    out.extend_from_slice(prop_buf);
}

/// Read a 26.4 `command_suggestion_type` entry (`VarInt id`, plus string list if `id == 4` `minecraft:literal`).
fn read_v264_suggestion(r: &mut &[u8], out_verbatim: Option<&mut Vec<u8>>) -> WireResult<i32> {
    let id = read_varint(r)?;
    if let Some(out) = out_verbatim {
        write_varint(out, id);
        if id == 4 {
            let n = read_count(r, 65536)?;
            write_varint(out, n as i32);
            for _ in 0..n {
                copy_str(r, out)?;
            }
        }
    } else if id == 4 {
        let n = read_count(r, 65536)?;
        for _ in 0..n {
            let _ = read_str(r)?;
        }
    }
    Ok(id)
}

/// Check whether `reg_name` exists in `dst`'s client-side `HolderLookup.Provider`
/// (`RegistryAccess.Frozen` = built-in client registries + synced dynamic registries).
///
/// In `<= 26.3`, `ResourceArgument`, `ResourceOrTagArgument`, and `ResourceSelectorArgument`
/// call `registries.lookupOrThrow(registryKey)` when decoding `ClientboundCommandsPacket`,
/// disconnecting the client with `IllegalStateException: Registry <X> not found` if a
/// server-only or newer-version registry (e.g. `minecraft:worldgen/structure`,
/// `minecraft:worldgen/template_pool`, `minecraft:advancement`, `minecraft:recipe`, or
/// `minecraft:world_clock` on `<= 1.21.11`) is sent.
///
/// Minecraft 26.4 merged `resource_key` / `resource_or_tag_key` into `resource` /
/// `resource_or_tag`, so downgrading to `<= 26.3` must emit `minecraft:resource_key` /
/// `minecraft:resource_or_tag_key` whenever the target registry is not client-known in `dst`.
fn is_client_known_registry(maps: &ViaMappings, dst: ProtocolVersion, reg_name: &str) -> bool {
    let canon = if reg_name.contains(':') {
        std::borrow::Cow::Borrowed(reg_name)
    } else {
        std::borrow::Cow::Owned(format!("minecraft:{reg_name}"))
    };
    if maps.synced_registry(dst, &canon).is_some() {
        return true;
    }
    if let Some(kind) = RegistryKind::from_name(&canon) {
        return match kind {
            RegistryKind::DataComponentType | RegistryKind::MapDecorationType => {
                dst >= ProtocolVersion::V1_20_5
            }
            RegistryKind::SlotDisplay
            | RegistryKind::RecipeDisplay
            | RegistryKind::ConsumeEffectType => dst >= ProtocolVersion::V1_21_2,
            RegistryKind::Enchantment => dst <= ProtocolVersion::V1_20_5,
            _ => true,
        };
    }
    match canon.as_ref() {
        "minecraft:point_of_interest_type"
        | "minecraft:fluid"
        | "minecraft:game_event"
        | "minecraft:villager_type"
        | "minecraft:villager_profession"
        | "minecraft:stat_type"
        | "minecraft:position_source_type" => true,
        "minecraft:environment_attribute" => dst >= ProtocolVersion::V26_1,
        _ => false,
    }
}

/// Resolve cross-26.4 renamed command argument parser names directly in `dst`.
fn renamed_parser_in_dst(parser_name: &str, dst_264: bool) -> Option<&'static str> {
    if dst_264 {
        match parser_name {
            "brigadier:bool" => Some("minecraft:bool"),
            "brigadier:float" => Some("minecraft:float"),
            "brigadier:double" => Some("minecraft:double"),
            "brigadier:integer" => Some("minecraft:integer"),
            "brigadier:long" => Some("minecraft:long"),
            "minecraft:resource_key" => Some("minecraft:resource"),
            "minecraft:resource_or_tag_key" => Some("minecraft:resource_or_tag"),
            _ => None,
        }
    } else {
        match parser_name {
            "minecraft:bool" => Some("brigadier:bool"),
            "minecraft:float" => Some("brigadier:float"),
            "minecraft:double" => Some("brigadier:double"),
            "minecraft:integer" => Some("brigadier:integer"),
            "minecraft:long" => Some("brigadier:long"),
            _ => None,
        }
    }
}

/// Translate `ClientboundCommandsPacket` body (`Vec<CommandNode> | root_index: VarInt`).
pub fn translate_commands(
    r: &mut &[u8],
    out: &mut Vec<u8>,
    src: ProtocolVersion,
    dst: ProtocolVersion,
) -> WireResult<()> {
    let maps = ViaMappings::global();
    let count = read_count(r, 65536)?;
    write_varint(out, count as i32);

    let src_264 = src >= ProtocolVersion::V26_4;
    let dst_264 = dst >= ProtocolVersion::V26_4;

    let brig_string_dst = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, dst, "brigadier:string")
        .unwrap_or(5);
    let word_dst = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, dst, "minecraft:word")
        .unwrap_or(62);
    let quoted_dst = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, dst, "minecraft:quoted_string")
        .unwrap_or(42);
    let greedy_dst = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, dst, "minecraft:greedy_string")
        .unwrap_or(20);

    for _ in 0..count {
        let flags = read_u8(r)?;
        out.push(flags);

        let n_children = read_count(r, 65536)?;
        write_varint(out, n_children as i32);
        for _ in 0..n_children {
            write_varint(out, read_varint(r)?);
        }

        if flags & 0x08 != 0 {
            // redirect_node
            write_varint(out, read_varint(r)?);
        }

        let node_type = flags & 0x03;
        if node_type == 1 || node_type == 2 {
            // name
            copy_str(r, out)?;
        }

        if node_type == 2 {
            let parser_id = read_varint(r)?;
            let parser_name = maps
                .registry_name(RegistryKind::CommandArgumentType, src, parser_id)
                .unwrap_or(if src_264 { "minecraft:word" } else { "brigadier:string" });

            // Special cross-26.4 string/time parser conversions
            if !src_264 && dst_264 && parser_name == "brigadier:string" {
                let behavior = read_varint(r)?;
                let dst_pid = match behavior {
                    1 => quoted_dst,
                    2 => greedy_dst,
                    _ => word_dst,
                };
                write_varint(out, dst_pid);
            } else if src_264
                && !dst_264
                && matches!(
                    parser_name,
                    "minecraft:word" | "minecraft:quoted_string" | "minecraft:greedy_string"
                )
            {
                let behavior = match parser_name {
                    "minecraft:quoted_string" => 1,
                    "minecraft:greedy_string" => 2,
                    _ => 0,
                };
                write_varint(out, brig_string_dst);
                write_varint(out, behavior);
            } else if parser_name == "minecraft:time" && src_264 != dst_264 {
                let min = if src_264 {
                    let tf = read_u8(r)?;
                    let mn = if tf & 0x01 != 0 { Some(read_i32(r)?) } else { None };
                    if tf & 0x02 != 0 {
                        let _mx = read_i32(r)?;
                    }
                    mn.unwrap_or(0)
                } else {
                    read_i32(r)?
                };
                if let Some(dst_pid) =
                    maps.map_registry(RegistryKind::CommandArgumentType, src, dst, parser_id)
                {
                    write_varint(out, dst_pid);
                    if dst_264 {
                        out.push(0x01); // min present
                        out.extend_from_slice(&min.to_be_bytes());
                    } else {
                        out.extend_from_slice(&min.to_be_bytes());
                    }
                } else if dst_264 {
                    write_varint(out, word_dst);
                } else {
                    write_varint(out, brig_string_dst);
                    write_varint(out, 0);
                }
            } else if !dst_264
                && matches!(
                    parser_name,
                    "minecraft:resource" | "minecraft:resource_or_tag" | "minecraft:resource_selector"
                )
            {
                let reg_name = read_str(r)?;
                let target_parser = if is_client_known_registry(maps, dst, &reg_name) {
                    Some(parser_name)
                } else {
                    match parser_name {
                        "minecraft:resource" => Some("minecraft:resource_key"),
                        "minecraft:resource_or_tag" => Some("minecraft:resource_or_tag_key"),
                        // `resource_selector` has no `_key` counterpart in `<= 26.3`; degrade safely.
                        _ => None,
                    }
                };
                if let Some(dst_pid) = target_parser.and_then(|name| {
                    maps.registry_id_by_name(RegistryKind::CommandArgumentType, dst, name)
                }) {
                    write_varint(out, dst_pid);
                    write_str(out, &reg_name);
                } else {
                    write_varint(out, brig_string_dst);
                    write_varint(out, 0);
                }
            } else {
                // Read source parser properties into `prop_buf`
                let mut prop_buf = Vec::new();
                copy_parser_properties(parser_name, src_264, r, &mut prop_buf)?;

                // Check if exact/equivalent parser exists in `dst`
                let mapped_id = maps
                    .map_registry(RegistryKind::CommandArgumentType, src, dst, parser_id)
                    .or_else(|| {
                        renamed_parser_in_dst(parser_name, dst_264).and_then(|name| {
                            maps.registry_id_by_name(RegistryKind::CommandArgumentType, dst, name)
                        })
                    });
                let mapped_name = mapped_id
                    .and_then(|id| maps.registry_name(RegistryKind::CommandArgumentType, dst, id))
                    .unwrap_or("");

                // Only keep parser properties if the target parser has identical wire properties!
                let exact_equiv = mapped_name == parser_name
                    || matches!(
                        (parser_name, mapped_name),
                        ("minecraft:team_color", "minecraft:color")
                            | ("minecraft:color", "minecraft:team_color")
                            | ("brigadier:bool", "minecraft:bool")
                            | ("minecraft:bool", "brigadier:bool")
                            | ("brigadier:float", "minecraft:float")
                            | ("minecraft:float", "brigadier:float")
                            | ("brigadier:double", "minecraft:double")
                            | ("minecraft:double", "brigadier:double")
                            | ("brigadier:integer", "minecraft:integer")
                            | ("minecraft:integer", "brigadier:integer")
                            | ("brigadier:long", "minecraft:long")
                            | ("minecraft:long", "brigadier:long")
                            | ("minecraft:resource_key", "minecraft:resource")
                            | ("minecraft:resource_or_tag_key", "minecraft:resource_or_tag")
                    );

                if let Some(dst_pid) = mapped_id.filter(|_| exact_equiv) {
                    write_varint(out, dst_pid);
                    emit_parser_properties(parser_name, src_264, dst_264, &prop_buf, out);
                } else if dst_264 {
                    write_varint(out, word_dst);
                } else {
                    // Safe fallback: brigadier:string with SINGLE_WORD (0)
                    write_varint(out, brig_string_dst);
                    write_varint(out, 0);
                }
            }

            if flags & 0x10 != 0 {
                // suggestions_type: <=26.3 Identifier string, 26.4+ VarInt registry ID
                match (src_264, dst_264) {
                    (false, false) => copy_str(r, out)?,
                    (true, true) => {
                        let _ = read_v264_suggestion(r, Some(out))?;
                    }
                    (false, true) => {
                        let s = read_str(r)?;
                        let sid = suggestion_name_to_id(&s);
                        // Avoid emitting bare `literal` (4) without a string list.
                        write_varint(out, if sid == 4 { 0 } else { sid });
                    }
                    (true, false) => {
                        let id = read_v264_suggestion(r, None)?;
                        let name = if id == 4 { "minecraft:ask_server" } else { suggestion_id_to_name(id) };
                        write_str(out, name);
                    }
                }
            }
        }
    }

    // root_index
    write_varint(out, read_varint(r)?);
    Ok(())
}

/// Rewrite a `ClientboundCommands` packet in protocol `proto`:
/// - Parses ALL Brigadier nodes including argument nodes (`node_type == 2`) cleanly using
///   exact per-parser wire properties for `proto` (`769..=777`).
/// - Filters root literal children via `keep_root_literal(name)` (for PlHide blacklist/whitelist).
/// - Appends any missing root literals from `add_roots` (each executable + with a greedy string
///   argument child so clients tab-complete and syntax-highlight proxy commands like `/server`, `/ban`, `/2fa`).
///
/// Existing node indices are preserved verbatim (filtered edges are only removed from `root.children`
/// and added proxy nodes are appended at the end), so all redirect and child references stay valid.
pub fn rewrite_commands_tree<F>(
    body: &[u8],
    proto: ProtocolVersion,
    keep_root_literal: F,
    add_roots: &[&str],
) -> WireResult<Vec<u8>>
where
    F: Fn(&str) -> bool,
{
    let maps = ViaMappings::global();
    let is_264 = proto >= ProtocolVersion::V26_4;
    let mut r = body;
    let count = read_count(&mut r, 65536)?;

    struct ParsedNode {
        flags: u8,
        children: Vec<i32>,
        literal_name: Option<String>,
        tail: Vec<u8>,
    }

    let init_nodes = bounded_cap(count, r.len(), 2)
        .saturating_add(add_roots.len().saturating_mul(2).min(256));
    let mut nodes: Vec<ParsedNode> = Vec::with_capacity(init_nodes);
    for _ in 0..count {
        let flags = read_u8(&mut r)?;
        let n_children = read_count(&mut r, 65536)?;
        let mut children = Vec::with_capacity(bounded_cap(n_children, r.len(), 1));
        for _ in 0..n_children {
            children.push(read_varint(&mut r)?);
        }

        let mut tail = Vec::new();
        if flags & 0x08 != 0 {
            write_varint(&mut tail, read_varint(&mut r)?);
        }

        let node_type = flags & 0x03;
        let mut literal_name = None;
        if node_type == 1 || node_type == 2 {
            let nm = read_str(&mut r)?;
            write_str(&mut tail, &nm);
            if node_type == 1 {
                literal_name = Some(nm);
            }
        }
        if node_type == 2 {
            let parser_id = read_varint(&mut r)?;
            write_varint(&mut tail, parser_id);
            let parser_name = maps
                .registry_name(RegistryKind::CommandArgumentType, proto, parser_id)
                .unwrap_or(if is_264 { "minecraft:word" } else { "brigadier:string" });
            copy_parser_properties(parser_name, is_264, &mut r, &mut tail)?;
            if flags & 0x10 != 0 {
                if is_264 {
                    let _ = read_v264_suggestion(&mut r, Some(&mut tail))?;
                } else {
                    copy_str(&mut r, &mut tail)?;
                }
            }
        }

        nodes.push(ParsedNode {
            flags,
            children,
            literal_name,
            tail,
        });
    }

    let root_idx = read_count(&mut r, 65536)?;
    if root_idx >= nodes.len() {
        return Ok(body.to_vec());
    }

    // 1. Filter root literal children
    let names: Vec<Option<String>> = nodes.iter().map(|n| n.literal_name.clone()).collect();
    nodes[root_idx].children.retain(|&cid| {
        let Some(Some(nm)) = names.get(cid as usize) else {
            return true;
        };
        keep_root_literal(nm)
    });

    // 2. Append missing proxy root commands (executable literal + greedy string args child)
    if !add_roots.is_empty() {
        let existing_roots: rustc_hash::FxHashSet<String> = nodes[root_idx]
            .children
            .iter()
            .filter_map(|&cid| names.get(cid as usize).and_then(|o| o.as_ref()))
            .map(|s| s.to_ascii_lowercase())
            .collect();

        let greedy_id = if is_264 {
            maps.registry_id_by_name(RegistryKind::CommandArgumentType, proto, "minecraft:greedy_string")
                .unwrap_or(20)
        } else {
            maps.registry_id_by_name(RegistryKind::CommandArgumentType, proto, "brigadier:string")
                .unwrap_or(5)
        };

        // Shared greedy-string argument node (`args`) for proxy command parameters
        let mut shared_arg_idx: Option<i32> = None;

        for &cmd in add_roots {
            let lower = cmd.to_ascii_lowercase();
            if existing_roots.contains(&lower) {
                continue;
            }
            let arg_idx = *shared_arg_idx.get_or_insert_with(|| {
                let idx = nodes.len() as i32;
                let mut tail = Vec::new();
                write_str(&mut tail, "args");
                write_varint(&mut tail, greedy_id);
                if is_264 {
                    write_varint(&mut tail, 0); // 0 = minecraft:ask_server
                } else {
                    write_varint(&mut tail, 2); // GREEDY_PHRASE
                    write_str(&mut tail, "minecraft:ask_server"); // triggers C2S CommandSuggestion on <TAB>!
                }
                nodes.push(ParsedNode {
                    flags: 0x02 | 0x04 | 0x10, // argument | executable | has_suggestions_type
                    children: Vec::new(),
                    literal_name: None,
                    tail,
                });
                idx
            });

            let lit_idx = nodes.len() as i32;
            let mut tail = Vec::new();
            write_str(&mut tail, cmd);
            nodes.push(ParsedNode {
                flags: 0x01 | 0x04, // literal | executable
                children: vec![arg_idx],
                literal_name: Some(cmd.to_owned()),
                tail,
            });
            nodes[root_idx].children.push(lit_idx);
        }
    }

    // 3. Re-encode packet body
    let mut out = Vec::with_capacity(body.len() + add_roots.len() * 16);
    write_varint(&mut out, nodes.len() as i32);
    for node in &nodes {
        out.push(node.flags);
        write_varint(&mut out, node.children.len() as i32);
        for &c in &node.children {
            write_varint(&mut out, c);
        }
        out.extend_from_slice(&node.tail);
    }
    write_varint(&mut out, root_idx as i32);
    Ok(out)
}

/// Copy exact parser-specific wire properties for all Mojang `ArgumentTypeInfos` across 763..=26.4.
fn copy_parser_properties(
    parser: &str,
    is_264: bool,
    r: &mut &[u8],
    out: &mut Vec<u8>,
) -> WireResult<()> {
    match parser {
        "brigadier:float" | "minecraft:float" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 4)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 4)?;
            }
        }
        "brigadier:double" | "minecraft:double" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 8)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 8)?;
            }
        }
        "brigadier:integer" | "minecraft:integer" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 4)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 4)?;
            }
        }
        "brigadier:long" | "minecraft:long" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 8)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 8)?;
            }
        }
        "brigadier:string" => {
            write_varint(out, read_varint(r)?);
        }
        "minecraft:entity" | "minecraft:score_holder" => {
            copy_bytes(r, out, 1)?;
        }
        "minecraft:time" => {
            if is_264 {
                let flags = read_u8(r)?;
                out.push(flags);
                if flags & 0x01 != 0 {
                    copy_bytes(r, out, 4)?;
                }
                if flags & 0x02 != 0 {
                    copy_bytes(r, out, 4)?;
                }
            } else {
                copy_bytes(r, out, 4)?; // min: i32
            }
        }
        "minecraft:pattern" if is_264 => {
            copy_str(r, out)?;
            let has_msg = read_bool(r)?;
            write_bool(out, has_msg);
            if has_msg {
                let tag = read_nbt(r)?;
                try_write_nbt(out, &tag)?;
            }
        }
        "minecraft:resource_or_tag"
        | "minecraft:resource_or_tag_key"
        | "minecraft:resource"
        | "minecraft:resource_key"
        | "minecraft:resource_selector" => {
            copy_str(r, out)?; // registry identifier
        }
        "minecraft:vec2" | "minecraft:vec3" => {
            if is_264 {
                let center_correct = read_bool(r)?;
                write_bool(out, center_correct);
            }
        }
        "minecraft:context_float_provider"
        | "minecraft:context_int_provider"
        | "minecraft:loot_modifier"
        | "minecraft:loot_predicate"
        | "minecraft:loot_table"
        | "minecraft:slot_source" => {
            if is_264 {
                write_varint(out, read_varint(r)?);
            }
        }
        _ => {
            // All other vanilla argument types carry zero property bytes on the wire.
        }
    }
    Ok(())
}
