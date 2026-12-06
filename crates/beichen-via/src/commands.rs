//! `ClientboundCommands` (`DeclareCommands`) wire translator for protocols 769..=777.
//!
//! Remaps every command argument parser ID and safely degrades unknown newer argument
//! parsers to `brigadier:string (SINGLE_WORD)` so older clients never fail to decode
//! a server's command graph.

use crate::generated::{ProtocolVersion, RegistryKind};
use crate::mappings::ViaMappings;
use crate::wire::*;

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

    let brig_string_dst = maps
        .registry_id_by_name(RegistryKind::CommandArgumentType, dst, "brigadier:string")
        .unwrap_or(5);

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
                .unwrap_or("brigadier:string");

            // Read source parser properties into `prop_buf`
            let mut prop_buf = Vec::new();
            copy_parser_properties(parser_name, r, &mut prop_buf)?;

            // Check if exact/equivalent parser exists in `dst`
            let mapped_id = maps.map_registry(RegistryKind::CommandArgumentType, src, dst, parser_id);
            let mapped_name = mapped_id
                .and_then(|id| maps.registry_name(RegistryKind::CommandArgumentType, dst, id))
                .unwrap_or("");

            // Only keep parser properties if the target parser has identical wire properties!
            let exact_equiv = mapped_name == parser_name
                || (parser_name == "minecraft:team_color" && mapped_name == "minecraft:color")
                || (parser_name == "minecraft:color" && mapped_name == "minecraft:team_color");

            if let Some(dst_pid) = mapped_id.filter(|_| exact_equiv) {
                write_varint(out, dst_pid);
                out.extend_from_slice(&prop_buf);
            } else {
                // Safe fallback: brigadier:string with SINGLE_WORD (0)
                write_varint(out, brig_string_dst);
                write_varint(out, 0);
            }

            if flags & 0x10 != 0 {
                // suggestions_type
                copy_str(r, out)?;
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
                .unwrap_or("brigadier:string");
            copy_parser_properties(parser_name, &mut r, &mut tail)?;
            if flags & 0x10 != 0 {
                copy_str(&mut r, &mut tail)?;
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

        let brig_string_id = maps
            .registry_id_by_name(RegistryKind::CommandArgumentType, proto, "brigadier:string")
            .unwrap_or(5);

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
                write_varint(&mut tail, brig_string_id);
                write_varint(&mut tail, 2); // GREEDY_PHRASE
                write_str(&mut tail, "minecraft:ask_server"); // triggers C2S CommandSuggestion on <TAB>!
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

/// Copy exact parser-specific wire properties for all Mojang `ArgumentTypeInfos` across 769..=777.
fn copy_parser_properties(parser: &str, r: &mut &[u8], out: &mut Vec<u8>) -> WireResult<()> {
    match parser {
        "brigadier:float" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 4)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 4)?;
            }
        }
        "brigadier:double" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 8)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 8)?;
            }
        }
        "brigadier:integer" => {
            let flags = read_u8(r)?;
            out.push(flags);
            if flags & 0x01 != 0 {
                copy_bytes(r, out, 4)?;
            }
            if flags & 0x02 != 0 {
                copy_bytes(r, out, 4)?;
            }
        }
        "brigadier:long" => {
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
            copy_bytes(r, out, 4)?; // min: i32
        }
        "minecraft:resource_or_tag"
        | "minecraft:resource_or_tag_key"
        | "minecraft:resource"
        | "minecraft:resource_key"
        | "minecraft:resource_selector" => {
            copy_str(r, out)?; // registry identifier
        }
        _ => {
            // All other vanilla argument types carry zero property bytes on the wire.
        }
    }
    Ok(())
}
