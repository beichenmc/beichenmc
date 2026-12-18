//! Native FreedomChat + SignedVelocity chat-signing stripper (`advanced.strip-chat-signing`).
//!
//! When enabled, makes proxy-side chat muting, command interception (`/ban`, `/server`, etc.),
//! and unsigned chat work seamlessly in front of **Paper / Purpur / Vanilla 1.20.1–26.3**
//! backends without needing `SignedVelocity` or `FreedomChat` backend plugins:
//!
//! - **S2C `Login`**: forces `enforces_secure_chat = false` (final byte = `0`).
//! - **S2C `PlayerChat`**: converts to `DisguisedChat` (`Component message` + `ChatType.Bound`),
//!   preserving exact formatting, sender/target names, whispers, `/me`, and custom chat types
//!   while eliminating client-side signature validation & red "Not Secure" banners. The caller
//!   immediately sends `PlayServerbound::ChatAck(VarInt(1))` back to the backend so Paper's
//!   20-slot `LastSeenMessagesValidator` queue stays at `0` forever!
//! - **S2C `DeleteChat`**: dropped cleanly.
//! - **C2S `ChatSessionUpdate` & `ChatAck`**: dropped cleanly (backend never binds a signing key).
//! - **C2S `Chat`**: strips salt/signature/last-seen offset/acknowledged/checksum so silently
//!   dropping muted messages never desyncs the backend's chat validation chain.
//! - **C2S `ChatCommandSigned`**: downgraded to unsigned `ChatCommand` (strips argument signatures
//!   and last-seen state).

use beichen_via::text::{read_text_ver, write_plain_text_ver, write_text_ver};
use beichen_via::wire::{
    read_bool, read_i64, read_str, read_u8, read_uuid, read_varint, write_bool, write_str,
    write_varint,
};
use beichen_via::ProtocolVersion;
use mc_protocol::Encode;

/// Flip the trailing `enforces_secure_chat` boolean in `PlayClientbound::Login` to `false`.
/// Across `1.20.5..=26.3 (766..=777)`, `enforces_secure_chat` is the exact final byte of `Login`
/// (older `763..=765` Login packets end with `portal_cooldown` instead — callers must gate on
/// `ver >= ProtocolVersion::V1_20_5`).
pub fn strip_login_enforces_secure_chat(body: &[u8]) -> Option<Vec<u8>> {
    if body.is_empty() || *body.last()? == 0 {
        return None;
    }
    let mut out = body.to_vec();
    if let Some(last) = out.last_mut() {
        *last = 0;
    }
    Some(out)
}

/// Convert a `PlayClientbound::PlayerChat` payload (in `ver`, `769..=777`) into a
/// `PlayClientbound::DisguisedChat` payload (`Component message` + `ChatType.Bound`).
///
/// Preserves `unsigned_content` if the backend supplied a formatted component; otherwise wraps
/// `body.content` as an NBT string text component, followed verbatim by `chat_type`!
pub fn player_chat_to_disguised_chat(body: &[u8], ver: ProtocolVersion) -> Option<Vec<u8>> {
    let mut r = body;

    // 1. `global_index` (VarInt, present in 1.21.5+)
    if ver >= ProtocolVersion::V1_21_5 {
        let _global_idx = read_varint(&mut r).ok()?;
    }

    // 2. `sender` (UUID) + `index` (VarInt)
    let _sender = read_uuid(&mut r).ok()?;
    let _index = read_varint(&mut r).ok()?;

    // 3. `signature`: Option<[u8; 256]>
    if read_bool(&mut r).ok()? {
        if r.len() < 256 {
            return None;
        }
        r = &r[256..];
    }

    // 4. `body: SignedMessageBodyPacked`
    let plain_content = read_str(&mut r).ok()?;
    let _timestamp = read_i64(&mut r).ok()?;
    let _salt = read_i64(&mut r).ok()?;
    let n_prev = read_varint(&mut r).ok()?.max(0) as usize;
    if n_prev > 64 {
        return None;
    }
    for _ in 0..n_prev {
        let id_plus_1 = read_varint(&mut r).ok()?;
        if id_plus_1 == 0 {
            if r.len() < 256 {
                return None;
            }
            r = &r[256..];
        }
    }

    // 5. `unsigned_content`: Option<Text> (JSON string in 763..=764, Network NBT in 765+)
    let unsigned_tag = if read_bool(&mut r).ok()? {
        Some(read_text_ver(&mut r, ver).ok()?)
    } else {
        None
    };

    // 6. `filter_mask`: VarInt type (0 = PassThrough, 1 = FullyFiltered, 2 = PartiallyFiltered + BitSet)
    let filter_type = read_varint(&mut r).ok()?;
    match filter_type {
        0 => {}
        1 => {
            // FullyFiltered -> don't leak filtered content
            return None;
        }
        2 => {
            // BitSet wire encoding changed in 26.3 (777): byte[] (`VarInt byte_len | bytes`)
            // instead of `VarInt long_len | i64[long_len]`.
            let bytes_needed = if ver >= ProtocolVersion::V26_3 {
                read_varint(&mut r).ok()?.max(0) as usize
            } else {
                let n_longs = read_varint(&mut r).ok()?.max(0) as usize;
                n_longs.checked_mul(8)?
            };
            if r.len() < bytes_needed {
                return None;
            }
            r = &r[bytes_needed..];
        }
        _ => return None,
    }

    // 7. Remaining bytes are `chat_type: ChatType.Bound` — byte-identical in `DisguisedChat`!
    if r.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(plain_content.len() + r.len() + 16);
    if let Some(tag) = unsigned_tag {
        write_text_ver(&mut out, &tag, ver).ok()?;
    } else {
        write_plain_text_ver(&mut out, &plain_content, ver);
    }
    out.extend_from_slice(r);
    Some(out)
}

/// Strip cryptographic signature & last-seen acknowledgments from `PlayServerbound::Chat`
/// (in `ver`, `769..=777`), keeping message and timestamp cleanly valid for unsigned backends.
pub fn strip_serverbound_chat(body: &[u8], ver: ProtocolVersion) -> Option<Vec<u8>> {
    let mut r = body;
    let message = read_str(&mut r).ok()?;
    let timestamp = read_i64(&mut r).ok()?;
    // Validate remaining structure minimally so malformed packets aren't silently mangled
    let _salt = read_i64(&mut r).ok()?;
    if read_bool(&mut r).ok()? {
        if r.len() < 256 {
            return None;
        }
        r = &r[256..];
    }
    let _offset = read_varint(&mut r).ok()?;
    if r.len() < 3 {
        return None;
    }
    r = &r[3..]; // FixedBitSet(20)
    if ver >= ProtocolVersion::V1_21_5 {
        let _checksum = read_u8(&mut r).ok()?;
    }

    let mut out = Vec::with_capacity(message.len() + 32);
    write_str(&mut out, &message);
    timestamp.encode(&mut out);
    0i64.encode(&mut out); // salt = 0
    write_bool(&mut out, false); // has_signature = false
    write_varint(&mut out, 0); // offset = 0
    out.extend_from_slice(&[0u8; 3]); // acknowledged = empty
    if ver >= ProtocolVersion::V1_21_5 {
        out.push(0u8); // checksum = 0 (unchecked)
    }
    Some(out)
}

/// Convert `PlayServerbound::ChatCommandSigned` into unsigned `PlayServerbound::ChatCommand`
/// body (`command: String` only).
pub fn signed_command_to_unsigned_body(body: &[u8]) -> Option<Vec<u8>> {
    let mut r = body;
    let command = read_str(&mut r).ok()?;
    let mut out = Vec::with_capacity(command.len() + 4);
    write_str(&mut out, &command);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_via::wire::write_nbt;
    use mc_nbt::Tag;
    use uuid::Uuid;

    #[test]
    fn converts_signed_player_chat_to_disguised_chat_for_1_21_4_26_3_and_26_4() {
        for ver in [
            ProtocolVersion::V1_21_4,
            ProtocolVersion::V26_3,
            ProtocolVersion::V26_4,
        ] {
            let mut pkt = Vec::new();
            if ver >= ProtocolVersion::V1_21_5 {
                write_varint(&mut pkt, 42); // global_index
            }
            Uuid::new_v4().encode(&mut pkt); // sender
            write_varint(&mut pkt, 7); // index
            write_bool(&mut pkt, true);
            pkt.extend_from_slice(&[0xAAu8; 256]); // 256-byte signature
            write_str(&mut pkt, "hello signed world");
            1_700_000_000_000i64.encode(&mut pkt); // timestamp
            99999i64.encode(&mut pkt); // salt
            write_varint(&mut pkt, 1); // 1 last_seen entry (inline signature)
            write_varint(&mut pkt, 0);
            pkt.extend_from_slice(&[0xBBu8; 256]);
            write_bool(&mut pkt, false); // no unsigned_content
            write_varint(&mut pkt, 0); // FilterMask::PassThrough
            // ChatType.Bound: ref id 0 (+1 = 1), sender name "Steve", no target
            let mut chat_type = Vec::new();
            write_varint(&mut chat_type, 1);
            write_nbt(&mut chat_type, &Tag::String("Steve".into()));
            write_bool(&mut chat_type, false);
            pkt.extend_from_slice(&chat_type);

            let disguised = player_chat_to_disguised_chat(&pkt, ver).expect("conversion must succeed");
            let mut r = disguised.as_slice();
            let msg = mc_nbt::read_network(&mut r).unwrap();
            assert_eq!(msg, Tag::String("hello signed world".into()));
            assert_eq!(r, chat_type.as_slice(), "ChatType.Bound bytes must be preserved verbatim");
        }
    }

    #[test]
    fn strips_serverbound_chat_and_signed_command_and_login_flag() {
        // Signed C2S Chat in 26.3
        let mut c2s = Vec::new();
        write_str(&mut c2s, "gg!");
        123456789i64.encode(&mut c2s);
        55555i64.encode(&mut c2s);
        write_bool(&mut c2s, true);
        c2s.extend_from_slice(&[0xCCu8; 256]);
        write_varint(&mut c2s, 3);
        c2s.extend_from_slice(&[0x01, 0x02, 0x03]);
        c2s.push(0x7F); // checksum

        for ver in [ProtocolVersion::V26_3, ProtocolVersion::V26_4] {
            let stripped = strip_serverbound_chat(&c2s, ver).unwrap();
            let mut r = stripped.as_slice();
            assert_eq!(read_str(&mut r).unwrap(), "gg!");
            assert_eq!(read_i64(&mut r).unwrap(), 123456789);
            assert_eq!(read_i64(&mut r).unwrap(), 0); // salt zeroed
            assert!(!read_bool(&mut r).unwrap()); // signature stripped
            assert_eq!(read_varint(&mut r).unwrap(), 0); // offset zeroed
            assert_eq!(r, &[0, 0, 0, 0]); // acknowledged zeroed + checksum 0
        }

        // Signed C2S Command -> unsigned command body
        let mut scmd = Vec::new();
        write_str(&mut scmd, "msg Alex hi");
        123456i64.encode(&mut scmd);
        let ucmd = signed_command_to_unsigned_body(&scmd).unwrap();
        let mut ur = ucmd.as_slice();
        assert_eq!(read_str(&mut ur).unwrap(), "msg Alex hi");
        assert!(ur.is_empty());

        // Login enforces_secure_chat trailing byte
        let login = vec![0x01, 0x02, 0x01];
        assert_eq!(strip_login_enforces_secure_chat(&login), Some(vec![0x01, 0x02, 0x00]));
        assert_eq!(strip_login_enforces_secure_chat(&[0x01, 0x00]), None);
    }

    #[test]
    fn converts_partially_filtered_player_chat_bitset_across_26_3_boundary() {
        for ver in [
            ProtocolVersion::V1_21_11,
            ProtocolVersion::V26_3,
            ProtocolVersion::V26_4,
        ] {
            let mut pkt = Vec::new();
            write_varint(&mut pkt, 1); // global_index
            Uuid::new_v4().encode(&mut pkt);
            write_varint(&mut pkt, 2); // index
            write_bool(&mut pkt, false); // no signature
            write_str(&mut pkt, "filtered chat");
            1_700_000_000_000i64.encode(&mut pkt);
            12345i64.encode(&mut pkt);
            write_varint(&mut pkt, 0); // 0 prev
            write_bool(&mut pkt, false); // no unsigned_content
            write_varint(&mut pkt, 2); // FilterMask::PartiallyFiltered
            if ver >= ProtocolVersion::V26_3 {
                // 26.3+: byte-array BitSet (e.g. 3 bytes, not a multiple of 8!)
                write_varint(&mut pkt, 3);
                pkt.extend_from_slice(&[0x01, 0x02, 0x04]);
            } else {
                // <=26.2: long-array BitSet (1 long = 8 bytes)
                write_varint(&mut pkt, 1);
                pkt.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0]);
            }
            let mut chat_type = Vec::new();
            write_varint(&mut chat_type, 1);
            write_nbt(&mut chat_type, &Tag::String("Alex".into()));
            write_bool(&mut chat_type, false);
            pkt.extend_from_slice(&chat_type);

            let disguised = player_chat_to_disguised_chat(&pkt, ver)
                .expect("PartiallyFiltered PlayerChat must convert cleanly");
            let mut r = disguised.as_slice();
            let msg = mc_nbt::read_network(&mut r).unwrap();
            assert_eq!(msg, Tag::String("filtered chat".into()));
            assert_eq!(r, chat_type.as_slice());
        }
    }
}
