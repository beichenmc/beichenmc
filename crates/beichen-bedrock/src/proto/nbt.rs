//! Bedrock Network Little-Endian VarInt NBT encoder & decoder, plus canonical
//! Bedrock disk LE-NBT encoder for FNV-1a 32-bit block-state runtime hashing.
//!
//! Bedrock Edition uses TWO little-endian NBT variants:
//! - **Network NBT** (inside packets like `StartGame`, `BiomeDefinitionList`, `ItemRegistry`):
//!   String lengths are `VarUInt32`; `Int` is ZigZag `VarInt32`; `Long` is ZigZag `VarInt64`;
//!   List / IntArray / ByteArray lengths are ZigZag `VarInt32`; `Short`, `Float`, `Double` are LE.
//! - **Disk LE-NBT** (used for FNV-1a 32-bit `block_network_ids_hashed` runtime IDs):
//!   All integer lengths and values are plain fixed-width little-endian (NO VarInts),
//!   with compound entries sorted lexicographically by key!

use mc_nbt::{Compound, Tag};

use crate::proto::io::{BedrockIoError, BedrockReader, BedrockWriter, IoResult};

const TAG_END: u8 = 0;
const TAG_BYTE: u8 = 1;
const TAG_SHORT: u8 = 2;
const TAG_INT: u8 = 3;
const TAG_LONG: u8 = 4;
const TAG_FLOAT: u8 = 5;
const TAG_DOUBLE: u8 = 6;
const TAG_BYTE_ARRAY: u8 = 7;
const TAG_STRING: u8 = 8;
const TAG_LIST: u8 = 9;
const TAG_COMPOUND: u8 = 10;
const TAG_INT_ARRAY: u8 = 11;
const TAG_LONG_ARRAY: u8 = 12;

fn tag_id(tag: &Tag) -> u8 {
    match tag {
        Tag::End => TAG_END,
        Tag::Byte(_) => TAG_BYTE,
        Tag::Short(_) => TAG_SHORT,
        Tag::Int(_) => TAG_INT,
        Tag::Long(_) => TAG_LONG,
        Tag::Float(_) => TAG_FLOAT,
        Tag::Double(_) => TAG_DOUBLE,
        Tag::ByteArray(_) => TAG_BYTE_ARRAY,
        Tag::String(_) => TAG_STRING,
        Tag::List(_) => TAG_LIST,
        Tag::Compound(_) => TAG_COMPOUND,
        Tag::IntArray(_) => TAG_INT_ARRAY,
        Tag::LongArray(_) => TAG_LONG_ARRAY,
    }
}

/// Write a root named `Compound` in **Bedrock Network LE-VarInt NBT** format.
pub fn write_network_nbt_compound(w: &mut BedrockWriter, root_name: &str, c: &Compound) {
    w.write_u8(TAG_COMPOUND);
    w.write_string(root_name);
    write_network_compound_body(w, c);
}

fn write_network_compound_body(w: &mut BedrockWriter, c: &Compound) {
    for (k, v) in c.iter() {
        w.write_u8(tag_id(v));
        w.write_string(k);
        write_network_tag_payload(w, v);
    }
    w.write_u8(TAG_END);
}

fn write_network_tag_payload(w: &mut BedrockWriter, tag: &Tag) {
    match tag {
        Tag::End => {},
        Tag::Byte(v) => w.write_i8(*v),
        Tag::Short(v) => w.write_i16_le(*v),
        Tag::Int(v) => w.write_var_i32(*v),
        Tag::Long(v) => w.write_var_i64(*v),
        Tag::Float(v) => w.write_f32_le(*v),
        Tag::Double(v) => w.write_f64_le(*v),
        Tag::ByteArray(arr) => {
            w.write_var_i32(arr.len() as i32);
            for &b in arr {
                w.write_i8(b);
            }
        }
        Tag::String(s) => w.write_string(s),
        Tag::List(items) => {
            let elem_id = items.0.first().map_or(TAG_END, tag_id);
            w.write_u8(elem_id);
            w.write_var_i32(items.0.len() as i32);
            for item in &items.0 {
                write_network_tag_payload(w, item);
            }
        }
        Tag::Compound(c) => write_network_compound_body(w, c),
        Tag::IntArray(arr) => {
            w.write_var_i32(arr.len() as i32);
            for &v in arr {
                w.write_var_i32(v);
            }
        }
        Tag::LongArray(arr) => {
            w.write_var_i32(arr.len() as i32);
            for &v in arr {
                w.write_var_i64(v);
            }
        }
    }
}

const MAX_NBT_NODES: usize = 100_000;

/// Read a root named `Compound` in **Bedrock Network LE-VarInt NBT** format.
pub fn read_network_nbt_compound(r: &mut BedrockReader<'_>) -> IoResult<(String, Compound)> {
    let tid = r.read_u8()?;
    if tid != TAG_COMPOUND {
        return Err(BedrockIoError::Invalid("expected root NBT compound"));
    }
    let name = r.read_string(32767)?;
    let mut budget = MAX_NBT_NODES;
    let c = read_network_compound_body(r, 0, &mut budget)?;
    Ok((name, c))
}

fn spend_node(budget: &mut usize) -> IoResult<()> {
    if *budget == 0 {
        return Err(BedrockIoError::Invalid("NBT node budget exceeded"));
    }
    *budget -= 1;
    Ok(())
}

fn read_network_compound_body(
    r: &mut BedrockReader<'_>,
    depth: usize,
    budget: &mut usize,
) -> IoResult<Compound> {
    if depth > 64 {
        return Err(BedrockIoError::Invalid("NBT depth limit exceeded"));
    }
    let mut c = Compound::new();
    loop {
        let tid = r.read_u8()?;
        if tid == TAG_END {
            break;
        }
        spend_node(budget)?;
        let key = r.read_string(32767)?;
        let val = read_network_tag_payload(r, tid, depth + 1, budget)?;
        c.insert(key, val);
    }
    Ok(c)
}

fn read_network_tag_payload(
    r: &mut BedrockReader<'_>,
    tid: u8,
    depth: usize,
    budget: &mut usize,
) -> IoResult<Tag> {
    if depth > 64 {
        return Err(BedrockIoError::Invalid("NBT depth limit exceeded"));
    }
    match tid {
        TAG_BYTE => Ok(Tag::Byte(r.read_i8()?)),
        TAG_SHORT => Ok(Tag::Short(r.read_i16_le()?)),
        TAG_INT => Ok(Tag::Int(r.read_var_i32()?)),
        TAG_LONG => Ok(Tag::Long(r.read_var_i64()?)),
        TAG_FLOAT => Ok(Tag::Float(r.read_f32_le()?)),
        TAG_DOUBLE => Ok(Tag::Double(r.read_f64_le()?)),
        TAG_BYTE_ARRAY => {
            let len = r.read_var_i32()?.max(0) as usize;
            if len > 1 << 20 {
                return Err(BedrockIoError::LengthLimit(len, 1 << 20));
            }
            let raw = r.read_exact(len)?;
            Ok(Tag::ByteArray(raw.iter().map(|&b| b as i8).collect()))
        }
        TAG_STRING => Ok(Tag::String(r.read_string(32767)?)),
        TAG_LIST => {
            let elem_id = r.read_u8()?;
            let len = r.read_var_i32()?.max(0) as usize;
            if len > 100_000 {
                return Err(BedrockIoError::LengthLimit(len, 100_000));
            }
            if elem_id == TAG_END {
                if len == 0 {
                    return Ok(Tag::List(mc_nbt::List(Vec::new())));
                }
                return Err(BedrockIoError::Invalid("non-empty TAG_END list"));
            }
            let mut items = Vec::with_capacity(len.min(r.remaining()));
            for _ in 0..len {
                spend_node(budget)?;
                items.push(read_network_tag_payload(r, elem_id, depth + 1, budget)?);
            }
            Ok(Tag::List(mc_nbt::List(items)))
        }
        TAG_COMPOUND => Ok(Tag::Compound(read_network_compound_body(r, depth + 1, budget)?)),
        TAG_INT_ARRAY => {
            let len = r.read_var_i32()?.max(0) as usize;
            if len > 100_000 {
                return Err(BedrockIoError::LengthLimit(len, 100_000));
            }
            let mut items = Vec::with_capacity(len.min(r.remaining()));
            for _ in 0..len {
                items.push(r.read_var_i32()?);
            }
            Ok(Tag::IntArray(items))
        }
        TAG_LONG_ARRAY => {
            let len = r.read_var_i32()?.max(0) as usize;
            if len > 100_000 {
                return Err(BedrockIoError::LengthLimit(len, 100_000));
            }
            let mut items = Vec::with_capacity(len.min(r.remaining()));
            for _ in 0..len {
                items.push(r.read_var_i64()?);
            }
            Ok(Tag::LongArray(items))
        }
        _ => Err(BedrockIoError::Invalid("unknown NBT tag id")),
    }
}

/// Write a root named `Compound` in **Bedrock Disk Little-Endian NBT** format
/// (`u16_le` string lengths, fixed `i32_le`/`i64_le`, `i32_le` list/array lengths — no VarInts).
/// Used inside Bedrock `itemUserData` (`ItemInstance` / `ItemStack` NBT payload).
pub fn write_disk_nbt_compound(w: &mut BedrockWriter, root_name: &str, compound: &Compound) {
    w.write_u8(TAG_COMPOUND);
    write_disk_writer_str(w, root_name);
    write_disk_compound_body(w, compound);
}

fn write_disk_writer_str(w: &mut BedrockWriter, s: &str) {
    let bytes = s.as_bytes();
    let len = bytes.len().min(u16::MAX as usize);
    w.write_u16_le(len as u16);
    w.write_raw(&bytes[..len]);
}

fn write_disk_compound_body(w: &mut BedrockWriter, c: &Compound) {
    for (k, v) in c.iter() {
        w.write_u8(tag_id(v));
        write_disk_writer_str(w, k);
        write_disk_writer_payload(w, v);
    }
    w.write_u8(TAG_END);
}

fn write_disk_writer_payload(w: &mut BedrockWriter, tag: &Tag) {
    match tag {
        Tag::End => {}
        Tag::Byte(v) => w.write_i8(*v),
        Tag::Short(v) => w.write_i16_le(*v),
        Tag::Int(v) => w.write_i32_le(*v),
        Tag::Long(v) => w.write_i64_le(*v),
        Tag::Float(v) => w.write_f32_le(*v),
        Tag::Double(v) => w.write_f64_le(*v),
        Tag::ByteArray(arr) => {
            w.write_i32_le(arr.len() as i32);
            for &b in arr {
                w.write_i8(b);
            }
        }
        Tag::String(s) => write_disk_writer_str(w, s),
        Tag::List(items) => {
            let elem_id = items.0.first().map_or(TAG_END, tag_id);
            w.write_u8(elem_id);
            w.write_i32_le(items.0.len() as i32);
            for item in &items.0 {
                write_disk_writer_payload(w, item);
            }
        }
        Tag::Compound(c) => write_disk_compound_body(w, c),
        Tag::IntArray(arr) => {
            w.write_i32_le(arr.len() as i32);
            for &v in arr {
                w.write_i32_le(v);
            }
        }
        Tag::LongArray(arr) => {
            w.write_i32_le(arr.len() as i32);
            for &v in arr {
                w.write_i64_le(v);
            }
        }
    }
}

/// Compute Bedrock's canonical FNV-1a 32-bit block-state runtime hash (`block_network_ids_hashed`).
///
/// Serializes `{ "name": bedrock_name, "states": { ...sorted... } }` as Bedrock Disk LE-NBT
/// (root name `""`, no `version` tag — Bedrock 1.19.80+ strips `version` before hashing,
/// except `minecraft:unknown` which hashes to `-2`) and runs 32-bit FNV-1a.
pub fn bedrock_block_state_hash(bedrock_name: &str, states: &[(&str, Tag)]) -> i32 {
    if bedrock_name == "minecraft:unknown" {
        return -2;
    }
    let mut buf = Vec::with_capacity(64);
    // Root Compound with empty name
    buf.push(TAG_COMPOUND);
    buf.extend_from_slice(&0u16.to_le_bytes());

    // Entry 1: "name" (String)
    buf.push(TAG_STRING);
    write_disk_str(&mut buf, "name");
    write_disk_str(&mut buf, bedrock_name);

    // Entry 2: "states" (Compound with keys sorted alphabetically)
    buf.push(TAG_COMPOUND);
    write_disk_str(&mut buf, "states");
    let mut sorted: Vec<(&str, &Tag)> = states.iter().map(|(k, v)| (*k, v)).collect();
    sorted.sort_by_key(|(k, _)| *k);
    for (k, v) in sorted {
        buf.push(tag_id(v));
        write_disk_str(&mut buf, k);
        write_disk_tag_payload(&mut buf, v);
    }
    buf.push(TAG_END);

    // End root compound
    buf.push(TAG_END);

    fnv1a_32(&buf) as i32
}

fn write_disk_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn write_disk_tag_payload(buf: &mut Vec<u8>, tag: &Tag) {
    match tag {
        Tag::Byte(v) => buf.push(*v as u8),
        Tag::Short(v) => buf.extend_from_slice(&v.to_le_bytes()),
        Tag::Int(v) => buf.extend_from_slice(&v.to_le_bytes()),
        Tag::Long(v) => buf.extend_from_slice(&v.to_le_bytes()),
        Tag::Float(v) => buf.extend_from_slice(&v.to_le_bytes()),
        Tag::Double(v) => buf.extend_from_slice(&v.to_le_bytes()),
        Tag::String(s) => write_disk_str(buf, s),
        _ => {}
    }
}

/// 32-bit FNV-1a hash (offset basis `0x811c9dc5`, prime `0x01000193`).
pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in data {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_empty_tag_end_list_and_truncated_huge_arrays() {
        // Root compound "" -> list "a" of TAG_END with len=1000
        let mut w = BedrockWriter::with_capacity(32);
        w.write_u8(TAG_COMPOUND);
        w.write_string("");
        w.write_u8(TAG_LIST);
        w.write_string("a");
        w.write_u8(TAG_END);
        w.write_var_i32(1000);
        w.write_u8(TAG_END);
        let mut r = BedrockReader::new(w.as_slice());
        assert!(read_network_nbt_compound(&mut r).is_err());

        // Truncated IntArray declaring 99_999 entries with 0 payload bytes (must not pre-allocate 400 KiB)
        let mut w2 = BedrockWriter::with_capacity(16);
        w2.write_u8(TAG_COMPOUND);
        w2.write_string("");
        w2.write_u8(TAG_INT_ARRAY);
        w2.write_string("b");
        w2.write_var_i32(99_999);
        let mut r2 = BedrockReader::new(w2.as_slice());
        assert!(read_network_nbt_compound(&mut r2).is_err());
    }
}
