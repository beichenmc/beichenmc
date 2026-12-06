//! Handshake state (protocol 776).
//!
//! Ports `net.minecraft.network.protocol.handshake` (vanilla 26.1.2,
//! `vanilla-reference`). One serverbound
//! packet: `ClientIntentionPacket` -> [`Intention`].

use crate::types::{read_utf8, write_utf8, VarInt};
use crate::{Decode, DecodeError, Encode, PacketId};

/// `ClientIntentionPacket` — `VarInt protocolVersion | utf8(255) hostName |
/// u16 port | VarInt intention` (ClientIntentionPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct Intention {
    /// Client's declared protocol version (`776` for 26.2).
    pub protocol_version: i32,
    /// Host name the client connected to (may be SNI-forged; proxies rewrite).
    pub host_name: String,
    /// Server port the client connected to.
    pub port: u16,
    /// `ClientIntent` id: 1 = status, 2 = login, 3 = transfer.
    pub intention: i32,
}

impl Intention {
    pub const ID: PacketId = mc_data::packets::handshake::serverbound::INTENTION;
    /// `ClientIntent.STATUS`.
    pub const INTENT_STATUS: i32 = 1;
    /// `ClientIntent.LOGIN`.
    pub const INTENT_LOGIN: i32 = 2;
    /// `ClientIntent.TRANSFER`.
    pub const INTENT_TRANSFER: i32 = 3;
}

impl Encode for Intention {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.protocol_version).encode(out);
        write_utf8(out, &self.host_name, 255);
        self.port.encode(out);
        VarInt(self.intention).encode(out);
    }
}

impl<'a> Decode<'a> for Intention {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let protocol_version = VarInt::decode(r)?.0;
        let host_name = read_utf8(r, 255)?;
        let port = u16::decode(r)?;
        // `ClientIntent.byId` throws for anything outside 1..=3
        // (`ClientIntent`).
        let intention = VarInt::decode(r)?.0;
        if !(1..=3).contains(&intention) {
            return Err(DecodeError::InvalidEnum { what: "ClientIntent", id: intention });
        }
        Ok(Intention { protocol_version, host_name, port, intention })
    }
}

/// Serverbound handshake packets — only [`Intention`] is registered in 26.1.
#[derive(Debug)]
pub enum ServerboundHandshake {
    Intention(Intention),
}

impl ServerboundHandshake {
    /// `HandshakeProtocols.decode` — read packet id + body.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == Intention::ID => ServerboundHandshake::Intention(Intention::decode(&mut r)?),
            // `IdDispatchCodec.decode` throws for an unregistered id
            // (`IdDispatchCodec`).
            _ => return Err(DecodeError::UnknownPacket(id, "handshake")),
        })
    }
}
