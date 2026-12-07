//! Login state (protocol 776) — offline-mode auth handshake.
//!
//! Ports `net.minecraft.network.protocol.login` (vanilla 26.1.2,
//! `vanilla-reference`) plus the cookie
//! request/response shared types from `net.minecraft.network.protocol.cookie`.
//! Offline-mode server: `ClientboundHelloPacket` carries an empty server id
//! and no real key exchange; we keep the full shape anyway.

use uuid::Uuid;

use crate::item::GameProfile;
use crate::types::{read_byte_array, read_utf8, write_byte_array, write_utf8, Identifier, VarInt};
use crate::{Decode, DecodeError, Encode, PacketId};

// ---------------------------------------------------------------------------
// Clientbound
// ---------------------------------------------------------------------------

/// `ClientboundLoginDisconnectPacket` — `lenientJson(262144) reason`
/// (ClientboundLoginDisconnectPacket). Stored as the raw JSON
/// string; use [`crate::text::Text::from_json`] upstream if needed.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginDisconnect {
    pub reason_json: String,
}

impl LoginDisconnect {
    pub const ID: PacketId = mc_data::packets::login::clientbound::LOGIN_DISCONNECT;
}

impl Encode for LoginDisconnect {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.reason_json, 262_144);
    }
}

/// `ClientboundHelloPacket` — `utf8(20) serverId | byte[] publicKey |
/// byte[] challenge | bool shouldAuthenticate`
/// (ClientboundHelloPacket). Offline mode sends `""` server id and
/// arbitrary key bytes; `should_authenticate` gates encryption.
#[derive(Debug, Clone, PartialEq)]
pub struct Hello {
    pub server_id: String,
    pub public_key: Vec<u8>,
    pub challenge: Vec<u8>,
    pub should_authenticate: bool,
}

impl Hello {
    pub const ID: PacketId = mc_data::packets::login::clientbound::HELLO;
}

impl Encode for Hello {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.server_id, 20);
        write_byte_array(out, &self.public_key);
        write_byte_array(out, &self.challenge);
        self.should_authenticate.encode(out);
    }
}

/// `ClientboundLoginFinishedPacket` (26.2): `GameProfile` (uuid + utf8(16) name +
/// properties<=16) + `UUID sessionId` (`UUIDUtil.STREAM_CODEC`, msb then lsb).
/// `ClientboundLoginFinishedPacket`; `ServerLoginPacketListenerImpl`.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginFinished {
    pub profile: GameProfile,
    pub session_id: Uuid,
}

impl LoginFinished {
    pub const ID: PacketId = mc_data::packets::login::clientbound::LOGIN_FINISHED;
}

impl Encode for LoginFinished {
    fn encode(&self, out: &mut Vec<u8>) {
        self.profile.encode(out);
        self.session_id.encode(out);
    }
}

/// `ClientboundLoginCompressionPacket` — `VarInt compressionThreshold`
/// (ClientboundLoginCompressionPacket). Sent before
/// [`LoginFinished`]; sets `codec::FrameDecoder` threshold on both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginCompression {
    pub compression_threshold: i32,
}

impl LoginCompression {
    pub const ID: PacketId = mc_data::packets::login::clientbound::LOGIN_COMPRESSION;
}

impl Encode for LoginCompression {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.compression_threshold).encode(out);
    }
}

/// `ClientboundCustomQueryPacket` — `VarInt transactionId | Identifier
/// channel | payload bytes to EOF` (ClientboundCustomQueryPacket;
/// `readUnknownPayload` caps at 1_048_576 bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomQuery {
    pub transaction_id: i32,
    pub channel: Identifier,
    /// Raw payload; vanilla discards it (`DiscardedQueryPayload`) — kept here
    /// for logging/debugging.
    pub payload: Vec<u8>,
}

impl CustomQuery {
    pub const ID: PacketId = mc_data::packets::login::clientbound::CUSTOM_QUERY;
}

impl Encode for CustomQuery {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.transaction_id).encode(out);
        self.channel.encode(out);
        out.extend_from_slice(&self.payload);
    }
}

/// `ClientboundCookieRequestPacket` — `Identifier key`
/// (cookie/ClientboundCookieRequestPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieRequest {
    pub key: Identifier,
}

impl CookieRequest {
    pub const ID: PacketId = mc_data::packets::login::clientbound::COOKIE_REQUEST;
}

impl Encode for CookieRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
    }
}

// ---------------------------------------------------------------------------
// Serverbound
// ---------------------------------------------------------------------------

/// `ServerboundHelloPacket` — `utf8(16) name | uuid profileId`
/// (ServerboundHelloPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct HelloRequest {
    pub name: String,
    pub profile_id: Uuid,
}

impl HelloRequest {
    pub const ID: PacketId = mc_data::packets::login::serverbound::HELLO;
}

impl<'a> Decode<'a> for HelloRequest {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(HelloRequest { name: read_utf8(r, 16)?, profile_id: Uuid::decode(r)? })
    }
}

/// `ServerboundKeyPacket` — `byte[] keybytes | byte[] encryptedChallenge`
/// (ServerboundKeyPacket). Only used when the server sent
/// [`Hello::should_authenticate`]; offline servers never see this.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyResponse {
    pub keybytes: Vec<u8>,
    pub encrypted_challenge: Vec<u8>,
}

impl KeyResponse {
    pub const ID: PacketId = mc_data::packets::login::serverbound::KEY;
}

impl<'a> Decode<'a> for KeyResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        const MAX_KEY_RESPONSE_BYTES: usize = 1024;
        Ok(KeyResponse {
            keybytes: read_byte_array(r, MAX_KEY_RESPONSE_BYTES)?.to_vec(),
            encrypted_challenge: read_byte_array(r, MAX_KEY_RESPONSE_BYTES)?.to_vec(),
        })
    }
}

/// `ServerboundCustomQueryAnswerPacket` — `VarInt transactionId |
/// nullable(byte[] payload to EOF)` (ServerboundCustomQueryAnswerPacket:
/// 17-39; `writeNullable` = bool + bytes, `readUnknownPayload` skips the rest).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomQueryAnswer {
    pub transaction_id: i32,
    /// `None` = client declined / doesn't understand the query.
    pub payload: Option<Vec<u8>>,
}

impl CustomQueryAnswer {
    pub const ID: PacketId = mc_data::packets::login::serverbound::CUSTOM_QUERY_ANSWER;
}

impl<'a> Decode<'a> for CustomQueryAnswer {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let transaction_id = VarInt::decode(r)?.0;
        let payload = if bool::decode(r)? {
            let n = r.len();
            if n > 1_048_576 {
                return Err(DecodeError::Other(format!("query answer payload {n} > 1048576")));
            }
            Some(r[..n].to_vec())
        } else {
            None
        };
        Ok(CustomQueryAnswer { transaction_id, payload })
    }
}

/// `ServerboundLoginAcknowledgedPacket` — unit packet; client confirms the
/// login transition to configuration state
/// (ServerboundLoginAcknowledgedPacket: `StreamCodec.unit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoginAcknowledged;

impl LoginAcknowledged {
    pub const ID: PacketId = mc_data::packets::login::serverbound::LOGIN_ACKNOWLEDGED;
}

impl<'a> Decode<'a> for LoginAcknowledged {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(LoginAcknowledged)
    }
}

/// `ServerboundCookieResponsePacket` — `Identifier key | nullable(byte[]
/// payload<=5120)` (cookie/ServerboundCookieResponsePacket; payload
/// codec is `ClientboundStoreCookiePacket.PAYLOAD_STREAM_CODEC` =
/// `byteArray(5120)`).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieResponse {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}

impl CookieResponse {
    pub const ID: PacketId = mc_data::packets::login::serverbound::COOKIE_RESPONSE;
    /// `ClientboundStoreCookiePacket.PAYLOAD_STREAM_CODEC` bound.
    pub const MAX_PAYLOAD: usize = 5120;
}

impl<'a> Decode<'a> for CookieResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let key = Identifier::decode(r)?;
        let payload = if bool::decode(r)? {
            let b = read_byte_array(r, Self::MAX_PAYLOAD)?;
            Some(b.to_vec())
        } else {
            None
        };
        Ok(CookieResponse { key, payload })
    }
}

/// Serverbound login packets in `LoginProtocols` (serverbound side).
#[derive(Debug)]
pub enum ServerboundLogin {
    Hello(HelloRequest),
    Key(KeyResponse),
    CustomQueryAnswer(CustomQueryAnswer),
    LoginAcknowledged(LoginAcknowledged),
    CookieResponse(CookieResponse),
}

impl ServerboundLogin {
    /// `LoginProtocols.decode` — read packet id + body.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == HelloRequest::ID => ServerboundLogin::Hello(HelloRequest::decode(&mut r)?),
            i if i == KeyResponse::ID => ServerboundLogin::Key(KeyResponse::decode(&mut r)?),
            i if i == CustomQueryAnswer::ID => {
                ServerboundLogin::CustomQueryAnswer(CustomQueryAnswer::decode(&mut r)?)
            }
            i if i == LoginAcknowledged::ID => {
                ServerboundLogin::LoginAcknowledged(LoginAcknowledged::decode(&mut r)?)
            }
            i if i == CookieResponse::ID => {
                ServerboundLogin::CookieResponse(CookieResponse::decode(&mut r)?)
            }
            // `IdDispatchCodec.decode` throws for an unregistered id
            // (`IdDispatchCodec`).
            _ => return Err(DecodeError::UnknownPacket(id, "login")),
        })
    }
}

// ---------------------------------------------------------------------------
// Client-side impls (fake clients / test harnesses)
// ---------------------------------------------------------------------------

impl Encode for LoginAcknowledged {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Decode<'_> for LoginDisconnect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LoginDisconnect { reason_json: read_utf8(r, 262_144)? })
    }
}

impl Decode<'_> for LoginFinished {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LoginFinished { profile: GameProfile::decode(r)?, session_id: Uuid::decode(r)? })
    }
}

impl Decode<'_> for LoginCompression {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LoginCompression { compression_threshold: VarInt::decode(r)?.0 })
    }
}

impl Encode for HelloRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.name, 16);
        self.profile_id.encode(out);
    }
}

impl Decode<'_> for Hello {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        const MAX_KEY_BYTES: usize = 1024;
        Ok(Hello {
            server_id: read_utf8(r, 20)?,
            public_key: read_byte_array(r, MAX_KEY_BYTES)?.to_vec(),
            challenge: read_byte_array(r, MAX_KEY_BYTES)?.to_vec(),
            should_authenticate: bool::decode(r)?,
        })
    }
}

impl Encode for KeyResponse {
    fn encode(&self, out: &mut Vec<u8>) {
        write_byte_array(out, &self.keybytes);
        write_byte_array(out, &self.encrypted_challenge);
    }
}
