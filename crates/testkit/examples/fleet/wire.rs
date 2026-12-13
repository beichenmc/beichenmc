//! Real TCP bots for the fleet benchmark: each bot speaks the actual
//! wire protocol through the real proxy `McConn` (handshake → login →
//! configuration → play), answering teleports, keepalives, pings, chunk-batch
//! finishes and the GameEvent-13 player-loaded signal exactly like a vanilla
//! client, and walking a precomputed seeded waypoint table on tick commands
//! from the harness main thread.
//!
//! Wire accounting is exact on both legs: inbound uses the complete framed
//! length (`RawWireFrame::wire_frame`) before the packet is materialised, and
//! outbound uses the exact frame length of `McConn`'s uncompressed branches
//! (no threshold, or below the negotiated threshold). Every packet a bot
//! sends is tiny (moves, tick-end, keepalive/ping echoes — all far below the
//! pinned 256 client-leg threshold), so the codec always takes the
//! below-threshold uncompressed branch in the measured loop; a packet at or
//! above the threshold fails the bot closed instead of simulating a
//! re-deflation for accounting. `McConn` exposes no framed-length accessor
//! (its frame encoder is private to the proxy crate), so that branch is
//! mirrored arithmetically — exact for the branch always taken.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use beichen_proxy::framing::{McConn, RawPacket};
use beichen_via::{
    ConfigClientbound, ConfigServerbound, LoginClientbound, LoginServerbound, PlayClientbound,
    PlayServerbound, ProtocolVersion, ViaMappings,
};
use mc_protocol::packets::configuration as cfg;
use mc_protocol::packets::login::LoginDisconnect;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;
use mc_protocol::text::Text;
use mc_protocol::{Decode, Encode, VarInt};

/// The client-leg compression threshold every bot must negotiate. The
/// benchmark pins the proxy's `compression_threshold` to 256 regardless of
/// `--backend-threshold` (which changes only the backend TestServer); a bot
/// negotiating anything else — including no compression at all — fails
/// closed, so a successful run proves both the 774 and 778 classes
/// negotiated 256 with the proxy.
pub const EXPECTED_CLIENT_COMPRESSION_THRESHOLD: usize = 256;

/// Per-version wire-byte counters (one pair shared by every bot of a class).
#[derive(Debug, Default)]
pub struct Counters {
    /// Server→client complete wire frames, both directions of the leg.
    pub s2c: AtomicU64,
    /// Client→server complete wire frames as framed by `McConn`.
    pub c2s: AtomicU64,
}

impl Counters {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        self.s2c.store(0, Ordering::Relaxed);
        self.c2s.store(0, Ordering::Relaxed);
    }

    pub fn load(&self) -> (u64, u64) {
        (
            self.s2c.load(Ordering::Relaxed),
            self.c2s.load(Ordering::Relaxed),
        )
    }
}

/// Static per-bot inputs, precomputed by the harness before spawn.
pub struct BotSpec {
    pub name: String,
    pub version: ProtocolVersion,
    /// `(dx, dz)` offsets from the bot's teleport home, cycled every 20 moves.
    pub waypoints: Vec<(f64, f64)>,
}

/// Every packet id the bot needs for one client version, resolved up front
/// from the via maps so a missing mapping fails the run before any bot spawns.
#[derive(Clone, Copy)]
pub struct PacketIds {
    pub(crate) login_ack: i32,
    pub(crate) login_hello_c2s: i32,
    /// Version-aware login encryption request: `Hello` clientbound before
    /// 26.4, replaced by `Key` on 26.4+ (the 26.4 via maps have no `Hello`
    /// id at all). The offline bench never expects it; it is resolved only
    /// so an (unexpected) encryption request fails the bot by name instead
    /// of matching some other packet. Mirrors the proxy's split.
    pub(crate) login_encryption_request_s2c: i32,
    /// Version-aware login compression setup: `LoginCompression` before
    /// 26.4 (takes effect immediately), `SetupCompression` on 26.4+
    /// (staged until `LoginFinished` is acknowledged). Genuinely required:
    /// the bench must actually negotiate the pinned client-leg threshold,
    /// so a version missing its compression-setup packet fails closed.
    pub(crate) login_compression_s2c: i32,
    pub(crate) login_finished_s2c: i32,
    pub(crate) login_disconnect_s2c: i32,
    pub(crate) cfg_client_information: i32,
    pub(crate) cfg_custom_payload: i32,
    pub(crate) cfg_select_known_packs_s2c: i32,
    pub(crate) cfg_select_known_packs_c2s: i32,
    pub(crate) cfg_finish_s2c: i32,
    pub(crate) cfg_finish_c2s: i32,
    pub(crate) cfg_keep_alive_s2c: i32,
    pub(crate) cfg_keep_alive_c2s: i32,
    pub(crate) cfg_ping_s2c: i32,
    pub(crate) cfg_pong_c2s: i32,
    pub(crate) cfg_disconnect_s2c: i32,
    pub(crate) play_login_s2c: i32,
    pub(crate) play_disconnect_s2c: i32,
    pub(crate) play_keep_alive_s2c: i32,
    pub(crate) play_keep_alive_c2s: i32,
    pub(crate) play_ping_s2c: i32,
    pub(crate) play_pong_c2s: i32,
    pub(crate) play_chunk_batch_finished_s2c: i32,
    pub(crate) play_chunk_batch_received_c2s: i32,
    pub(crate) play_player_position_s2c: i32,
    pub(crate) play_accept_teleportation_c2s: i32,
    pub(crate) play_game_event_s2c: i32,
    pub(crate) play_player_loaded_c2s: i32,
    pub(crate) play_move_player_pos_rot_c2s: i32,
    pub(crate) play_client_tick_end_c2s: i32,
    /// Only the `flight` client mode tracks delivered chunks (holes /
    /// catch-up evidence); resolved for every class so a missing mapping
    /// fails closed before any bot spawns.
    pub(crate) play_level_chunk_with_light_s2c: i32,
    pub(crate) play_forget_level_chunk_s2c: i32,
}

/// S2C login packet carrying the encryption request on `ver`: `Hello`
/// before 26.4, `Key` on 26.4+ (mirrors the proxy's version split).
fn login_encryption_request_packet(ver: ProtocolVersion) -> LoginClientbound {
    if ver >= ProtocolVersion::V26_4 {
        LoginClientbound::Key
    } else {
        LoginClientbound::Hello
    }
}

/// S2C login packet that sets up compression on `ver`: `LoginCompression`
/// before 26.4, `SetupCompression` on 26.4+ (mirrors the proxy's split).
fn login_compression_packet(ver: ProtocolVersion) -> LoginClientbound {
    if ver >= ProtocolVersion::V26_4 {
        LoginClientbound::SetupCompression
    } else {
        LoginClientbound::LoginCompression
    }
}

impl PacketIds {
    pub fn resolve(maps: &ViaMappings, ver: ProtocolVersion) -> Result<Self> {
        let need = |label: &str, v: Option<i32>| -> Result<i32> {
            v.with_context(|| {
                format!(
                    "via mappings have no {label} packet id for protocol {}",
                    ver.protocol()
                )
            })
        };
        Ok(Self {
            login_ack: need(
                "login acknowledged (c2s)",
                maps.login_c2s(ver, LoginServerbound::LoginAcknowledged),
            )?,
            login_hello_c2s: need(
                "login hello (c2s login start)",
                maps.login_c2s(ver, LoginServerbound::Hello),
            )?,
            login_encryption_request_s2c: need(
                "login encryption request (s2c hello/key)",
                maps.login_s2c(ver, login_encryption_request_packet(ver)),
            )?,
            login_compression_s2c: need(
                "login compression setup (s2c login-compression/setup-compression)",
                maps.login_s2c(ver, login_compression_packet(ver)),
            )?,
            login_finished_s2c: need(
                "login finished",
                maps.login_s2c(ver, LoginClientbound::LoginFinished),
            )?,
            login_disconnect_s2c: need(
                "login disconnect",
                maps.login_s2c(ver, LoginClientbound::LoginDisconnect),
            )?,
            cfg_client_information: need(
                "configuration client information",
                maps.config_c2s(ver, ConfigServerbound::ClientInformation),
            )?,
            cfg_custom_payload: need(
                "configuration custom payload",
                maps.config_c2s(ver, ConfigServerbound::CustomPayload),
            )?,
            cfg_select_known_packs_s2c: need(
                "configuration select known packs (s2c)",
                maps.config_s2c(ver, ConfigClientbound::SelectKnownPacks),
            )?,
            cfg_select_known_packs_c2s: need(
                "configuration select known packs (c2s)",
                maps.config_c2s(ver, ConfigServerbound::SelectKnownPacks),
            )?,
            cfg_finish_s2c: need(
                "configuration finish (s2c)",
                maps.config_s2c(ver, ConfigClientbound::FinishConfiguration),
            )?,
            cfg_finish_c2s: need(
                "configuration finish (c2s)",
                maps.config_c2s(ver, ConfigServerbound::FinishConfiguration),
            )?,
            cfg_keep_alive_s2c: need(
                "configuration keep alive (s2c)",
                maps.config_s2c(ver, ConfigClientbound::KeepAlive),
            )?,
            cfg_keep_alive_c2s: need(
                "configuration keep alive (c2s)",
                maps.config_c2s(ver, ConfigServerbound::KeepAlive),
            )?,
            cfg_ping_s2c: need(
                "configuration ping (s2c)",
                maps.config_s2c(ver, ConfigClientbound::Ping),
            )?,
            cfg_pong_c2s: need(
                "configuration pong (c2s)",
                maps.config_c2s(ver, ConfigServerbound::Pong),
            )?,
            cfg_disconnect_s2c: need(
                "configuration disconnect",
                maps.config_s2c(ver, ConfigClientbound::Disconnect),
            )?,
            play_login_s2c: need("play login", maps.play_s2c(ver, PlayClientbound::Login))?,
            play_disconnect_s2c: need(
                "play disconnect",
                maps.play_s2c(ver, PlayClientbound::Disconnect),
            )?,
            play_keep_alive_s2c: need(
                "play keep alive (s2c)",
                maps.play_s2c(ver, PlayClientbound::KeepAlive),
            )?,
            play_keep_alive_c2s: need(
                "play keep alive (c2s)",
                maps.play_c2s(ver, PlayServerbound::KeepAlive),
            )?,
            play_ping_s2c: need("play ping (s2c)", maps.play_s2c(ver, PlayClientbound::Ping))?,
            play_pong_c2s: need("play pong (c2s)", maps.play_c2s(ver, PlayServerbound::Pong))?,
            play_chunk_batch_finished_s2c: need(
                "play chunk batch finished",
                maps.play_s2c(ver, PlayClientbound::ChunkBatchFinished),
            )?,
            play_chunk_batch_received_c2s: need(
                "play chunk batch received",
                maps.play_c2s(ver, PlayServerbound::ChunkBatchReceived),
            )?,
            play_player_position_s2c: need(
                "play player position",
                maps.play_s2c(ver, PlayClientbound::PlayerPosition),
            )?,
            play_accept_teleportation_c2s: need(
                "play accept teleportation",
                maps.play_c2s(ver, PlayServerbound::AcceptTeleportation),
            )?,
            play_game_event_s2c: need(
                "play game event",
                maps.play_s2c(ver, PlayClientbound::GameEvent),
            )?,
            play_player_loaded_c2s: need(
                "play player loaded",
                maps.play_c2s(ver, PlayServerbound::PlayerLoaded),
            )?,
            play_move_player_pos_rot_c2s: need(
                "play move player pos rot",
                maps.play_c2s(ver, PlayServerbound::MovePlayerPosRot),
            )?,
            play_client_tick_end_c2s: need(
                "play client tick end",
                maps.play_c2s(ver, PlayServerbound::ClientTickEnd),
            )?,
            play_level_chunk_with_light_s2c: need(
                "play level chunk with light",
                maps.play_s2c(ver, PlayClientbound::LevelChunkWithLight),
            )?,
            play_forget_level_chunk_s2c: need(
                "play forget level chunk",
                maps.play_s2c(ver, PlayClientbound::ForgetLevelChunk),
            )?,
        })
    }
}

fn varint_len(value: u32) -> u64 {
    let mut v = value;
    let mut n = 1u64;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Exact framed length `McConn` emits for `(id, body)` in its uncompressed
/// branches (mirrors the `None` and below-threshold arms of
/// `framing::encode_frame_with_level` arithmetically; no deflation is
/// simulated). At or above `threshold` the codec would deflate — bots only
/// ever send tiny sub-threshold packets, so this fails closed there instead
/// of reproducing a compressed size for accounting.
pub fn framed_wire_len(id: i32, body: &[u8], threshold: Option<usize>) -> Result<u64> {
    let mut id_bytes = Vec::with_capacity(5);
    VarInt(id).encode(&mut id_bytes);
    let uncomp = (id_bytes.len() + body.len()) as u32;
    match threshold {
        None => Ok(varint_len(uncomp) + uncomp as u64),
        Some(t) if (uncomp as usize) < t => Ok(varint_len(1 + uncomp) + 1 + uncomp as u64),
        Some(t) => bail!(
            "fleet bot packet id={id} uncompressed_len={uncomp} reaches the \
             negotiated compression threshold {t}; refusing simulated re-deflation \
             for wire accounting (bench packets are expected to stay tiny)"
        ),
    }
}

pub(crate) struct Bot {
    pub(crate) conn: McConn,
    pub(crate) ids: PacketIds,
    pub(crate) version: ProtocolVersion,
    pub(crate) counters: Arc<Counters>,
    pub(crate) threshold: Option<usize>,
    pub(crate) pos: Option<(f64, f64, f64, f32, f32)>,
    pub(crate) home: Option<(f64, f64, f64)>,
    pub(crate) joined: bool,
}

impl Bot {
    pub(crate) async fn send(&mut self, id: i32, body: &[u8]) -> Result<()> {
        let wire = framed_wire_len(id, body, self.threshold).context("outbound wire accounting")?;
        self.conn.write_packet(id, body).await?;
        self.counters.c2s.fetch_add(wire, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) async fn next_packet(&mut self) -> Result<Option<RawPacket>> {
        match self.conn.read_raw_frame().await? {
            None => Ok(None),
            Some(frame) => {
                let wire = frame.wire_frame.len() as u64;
                let pkt = frame.into_raw_packet()?;
                self.counters.s2c.fetch_add(wire, Ordering::Relaxed);
                Ok(Some(pkt))
            }
        }
    }

    async fn next_packet_or_err(&mut self, phase: &str) -> Result<RawPacket> {
        self.next_packet()
            .await?
            .with_context(|| format!("connection closed during {phase}"))
    }

    /// Handshake → login → configuration → play entry on the proxy. Bounded
    /// by the caller's timeout; any unexpected packet, disconnect, encryption
    /// request or EOF fails the bot (and therefore the whole run).
    pub(crate) async fn connect(&mut self, name: &str, proxy_addr: SocketAddr, view_distance: i8) -> Result<()> {
        let mut hs = Vec::new();
        VarInt(self.version.protocol()).encode(&mut hs);
        mc_protocol::write_utf8(&mut hs, "127.0.0.1", 255);
        proxy_addr.port().encode(&mut hs);
        VarInt(2).encode(&mut hs); // next state: login
        // Handshake packet id 0 is invariant across versions (not via-mapped).
        self.send(0, &hs).await?;

        let mut hello = Vec::new();
        mc_protocol::write_utf8(&mut hello, name, 16);
        uuid::Uuid::nil().encode(&mut hello);
        self.send(self.ids.login_hello_c2s, &hello).await?;

        // Login: compression is applied immediately below 26.4; on 26.4 it is
        // staged by SetupCompression and activates after LoginFinished /
        // LoginAcknowledged (the proxy mirrors the same split). Either way
        // the negotiated value must be the pinned client-leg 256 — the
        // backend threshold never reaches this leg.
        let mut pending_threshold: Option<usize> = None;
        let mut negotiated_threshold: Option<usize> = None;
        loop {
            let pkt = self.next_packet_or_err("login").await?;
            if pkt.id == self.ids.login_disconnect_s2c {
                bail!(
                    "{name}: login disconnect: {}",
                    login_disconnect_text(&pkt.body)
                );
            } else if pkt.id == self.ids.login_encryption_request_s2c {
                bail!("{name}: unexpected login encryption request (offline proxy expected)");
            } else if pkt.id == self.ids.login_compression_s2c {
                let mut r = &pkt.body[..];
                let t = VarInt::decode(&mut r)?.0;
                if t != EXPECTED_CLIENT_COMPRESSION_THRESHOLD as i32 {
                    bail!(
                        "{name}: negotiated client compression threshold {t}, \
                         bench requires the pinned {EXPECTED_CLIENT_COMPRESSION_THRESHOLD} \
                         (protocol {})",
                        self.version.protocol()
                    );
                }
                negotiated_threshold = Some(t as usize);
                if self.version >= ProtocolVersion::V26_4 {
                    pending_threshold = Some(t as usize);
                } else {
                    self.conn.set_compression(Some(t as usize));
                    self.threshold = Some(t as usize);
                }
            } else if pkt.id == self.ids.login_finished_s2c {
                if negotiated_threshold != Some(EXPECTED_CLIENT_COMPRESSION_THRESHOLD) {
                    bail!(
                        "{name}: LoginFinished without a negotiated \
                         {EXPECTED_CLIENT_COMPRESSION_THRESHOLD} client compression \
                         threshold (got {negotiated_threshold:?}, protocol {})",
                        self.version.protocol()
                    );
                }
                self.send(self.ids.login_ack, &[]).await?;
                if let Some(t) = pending_threshold {
                    self.conn.set_compression(Some(t));
                    self.threshold = Some(t);
                }
                break;
            } else {
                bail!("{name}: unexpected login packet id {}", pkt.id);
            }
        }

        // Configuration (mirrors a vanilla client): information + brand up
        // front, echo the offered known packs, answer keepalive/ping, ack finish.
        let info = cfg::ClientInformation {
            language: "en_us".into(),
            view_distance,
            chat_visibility: 0,
            chat_colors: true,
            model_customisation: 0x7F,
            main_hand: 1,
            text_filtering_enabled: false,
            allows_listing: true,
            particle_status: 0,
        };
        let mut info_body = Vec::new();
        info.encode(&mut info_body);
        self.send(self.ids.cfg_client_information, &info_body)
            .await?;

        let mut brand = Vec::new();
        mc_protocol::write_utf8(&mut brand, "minecraft:brand", 32767);
        mc_protocol::write_utf8(&mut brand, "beichen-bench", 32767);
        self.send(self.ids.cfg_custom_payload, &brand).await?;

        loop {
            let pkt = self.next_packet_or_err("configuration").await?;
            if pkt.id == self.ids.cfg_disconnect_s2c {
                bail!(
                    "{name}: configuration disconnect: {}",
                    nbt_disconnect_text(&pkt.body)
                );
            } else if pkt.id == self.ids.cfg_finish_s2c {
                self.send(self.ids.cfg_finish_c2s, &[]).await?;
                break;
            } else if pkt.id == self.ids.cfg_select_known_packs_s2c {
                // Echo the offered packs verbatim (negotiated → id-only registries).
                self.send(self.ids.cfg_select_known_packs_c2s, &pkt.body)
                    .await?;
            } else if pkt.id == self.ids.cfg_keep_alive_s2c {
                self.send(self.ids.cfg_keep_alive_c2s, &pkt.body).await?;
            } else if pkt.id == self.ids.cfg_ping_s2c {
                self.send(self.ids.cfg_pong_c2s, &pkt.body).await?;
            }
            // RegistryData / tags / resource-pack push / links: nothing owed
            // back before FinishConfiguration on the vanilla profile.
        }
        Ok(())
    }

    pub(crate) fn resolved_position(&mut self, pkt: &RawPacket) -> Result<(i32, ResolvedPos)> {
        let cur = self.pos.unwrap_or((0.0, 0.0, 0.0, 0.0, 0.0));
        decode_player_position(&pkt.body, cur)
    }

    pub(crate) async fn handle_play(&mut self, pkt: &RawPacket) -> Result<()> {
        if pkt.id == self.ids.play_disconnect_s2c {
            bail!("play disconnect: {}", nbt_disconnect_text(&pkt.body));
        } else if pkt.id == self.ids.play_login_s2c {
            self.joined = true;
        } else if pkt.id == self.ids.play_player_position_s2c {
            let (tid, resolved) = self.resolved_position(pkt)?;
            self.pos = Some(resolved);
            if self.home.is_none() {
                self.home = Some((resolved.0, resolved.1, resolved.2));
            }
            let body = accept_teleportation_body(self.version, tid, resolved);
            self.send(self.ids.play_accept_teleportation_c2s, &body)
                .await?;
        } else if pkt.id == self.ids.play_keep_alive_s2c {
            self.send(self.ids.play_keep_alive_c2s, &pkt.body).await?;
        } else if pkt.id == self.ids.play_ping_s2c {
            self.send(self.ids.play_pong_c2s, &pkt.body).await?;
        } else if pkt.id == self.ids.play_chunk_batch_finished_s2c {
            let mut body = Vec::new();
            sb::ChunkBatchReceived {
                desired_chunks_per_tick: 80.0,
            }
            .encode(&mut body);
            self.send(self.ids.play_chunk_batch_received_c2s, &body)
                .await?;
        } else if pkt.id == self.ids.play_game_event_s2c {
            let mut r = &pkt.body[..];
            let event = u8::decode(&mut r)?;
            if event == 13 {
                // "Wait for level chunks" → vanilla client answers PlayerLoaded.
                self.send(self.ids.play_player_loaded_c2s, &[]).await?;
            }
        }
        Ok(())
    }
}

/// Resolved player position: `(x, y, z, y_rot, x_rot)` after applying the
/// teleport's relative mask to the bot's current position.
type ResolvedPos = (f64, f64, f64, f32, f32);

/// Decode a clientbound `PlayerPosition` body and resolve it against `cur`.
///
/// Both bench classes (774 = 1.21.11 and 778 = 26.4) receive the 1.21.2+
/// wire format — VarInt teleport id first, then `PositionMoveRotation`, then
/// the `Relatives` mask — because the backend is 778 and via's
/// `PlayClientbound::PlayerPosition` translation pass-throughs the body
/// verbatim when `src_new == dst_new` (both >= 1.21.2), so the pre-1.21.2
/// layout (`x y z yaw pitch | relatives u8 | teleport id`) must never be
/// used here, not even for 774. Only the *ack* coordinate echo is gated at
/// 26.3 (see [`accept_teleportation_body`]).
///
/// `change.delta` does not enter the resolved position: the backend sends
/// a zero delta on every teleport and via's pending-teleport tracking
/// likewise resolves coords from `pos` + relatives alone; the bot's next
/// explicit `MovePlayerPosRot` sets its absolute position regardless.
///
/// Fails closed on trailing bytes: the canonical body is exactly
/// VarInt(id) + 6*f64 + 2*f32 + i32 relatives, so leftovers mean the wire
/// layout drifted from what was decoded.
fn decode_player_position(body: &[u8], cur: ResolvedPos) -> Result<(i32, ResolvedPos)> {
    let mut r = body;
    let p = wp::PlayerPosition::decode(&mut r)
        .context("decoding PlayerPosition (1.21.2+ teleport-id-first format)")?;
    if !r.is_empty() {
        bail!(
            "PlayerPosition packet has {} trailing byte(s) after the \
             teleport-id-first payload (body is {} bytes)",
            r.len(),
            body.len()
        );
    }
    let mask = p.relatives.0;
    let c = p.change;
    Ok((
        p.teleport_id,
        (
            if mask & wp::Relatives::X != 0 {
                cur.0 + c.pos.x
            } else {
                c.pos.x
            },
            if mask & wp::Relatives::Y != 0 {
                cur.1 + c.pos.y
            } else {
                c.pos.y
            },
            if mask & wp::Relatives::Z != 0 {
                cur.2 + c.pos.z
            } else {
                c.pos.z
            },
            if mask & wp::Relatives::Y_ROT != 0 {
                cur.3 + c.y_rot
            } else {
                c.y_rot
            },
            if mask & wp::Relatives::X_ROT != 0 {
                cur.4 + c.x_rot
            } else {
                c.x_rot
            },
        ),
    ))
}

/// Body of the bot's `AcceptTeleportation` reply for `version`.
///
/// The 26.3 gate applies only here: on 26.3+ the client echoes the resolved
/// coords (`VarInt id | x y z | yRot xRot`, via's serverbound
/// `AcceptTeleportation` with `src_coords`), while on <= 26.2 (774 here)
/// the ack is the teleport id alone and via fills the coords for the 778
/// backend from its pending-teleport tracking.
fn accept_teleportation_body(version: ProtocolVersion, tid: i32, resolved: ResolvedPos) -> Vec<u8> {
    let mut body = Vec::new();
    if version >= ProtocolVersion::V26_3 {
        sb::AcceptTeleportation {
            id: tid,
            x: resolved.0,
            y: resolved.1,
            z: resolved.2,
            y_rot: resolved.3,
            x_rot: resolved.4,
        }
        .encode(&mut body);
    } else {
        VarInt(tid).encode(&mut body);
    }
    body
}

/// Character bound for a disconnect diagnostic. Generous enough to carry a
/// full plausible reason verbatim (the run fails on the disconnect itself
/// either way), small enough that a hostile or corrupt packet cannot flood
/// the failure log.
const MAX_DISCONNECT_TEXT_CHARS: usize = 4096;

/// Make `raw` safe to embed in a one-line failure message: every control
/// character (NUL included — a misparsed NBT string otherwise leaks one and
/// truncates the visible reason) becomes a space, and the result is capped
/// at [`MAX_DISCONNECT_TEXT_CHARS`] chars with an explicit marker.
fn sanitize_disconnect_text(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for ch in raw.chars() {
        if count >= MAX_DISCONNECT_TEXT_CHARS {
            truncated = true;
            break;
        }
        out.push(if ch.is_control() { ' ' } else { ch });
        count += 1;
    }
    if truncated {
        out.push_str("… (truncated)");
    }
    out.trim().to_owned()
}

/// Last-resort disconnect diagnostic for a body no structured parser could
/// read: the full lossy text, sanitized — the reason stays visible instead
/// of hiding behind a raw-byte count.
fn raw_disconnect_fallback(body: &[u8]) -> String {
    let text = sanitize_disconnect_text(&String::from_utf8_lossy(body));
    if text.is_empty() {
        format!("<unparseable disconnect reason: {} raw bytes>", body.len())
    } else {
        text
    }
}

/// Plain text of a login-disconnect JSON component (`{"text": ...}` /
/// `"..."` / arrays / `extra` / `with` args). Non-text fields yield "".
fn json_text_plain(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(a) => a.iter().map(json_text_plain).collect(),
        serde_json::Value::Object(m) => {
            let mut out = String::new();
            if let Some(s) = m.get("text").and_then(serde_json::Value::as_str) {
                out.push_str(s);
            }
            if let Some(key) = m.get("translate").and_then(serde_json::Value::as_str) {
                // Prefer the fallback text; the untranslated key at least
                // names the reason when no fallback was sent.
                match m.get("fallback").and_then(serde_json::Value::as_str) {
                    Some(f) => out.push_str(f),
                    None => out.push_str(key),
                }
            }
            for key in ["with", "extra"] {
                if let Some(child) = m.get(key) {
                    out.push_str(&json_text_plain(child));
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// Human-readable login disconnect reason.
///
/// Login disconnect is the one phase whose reason is a UTF-8 (lenient JSON)
/// string — `ClientboundLoginDisconnectPacket` — unlike configuration/play,
/// whose reasons are network-NBT text components. Parsing those as a login
/// UTF-8 string reads the NBT tag/length bytes as a VarInt length and shows
/// only a NUL plus the first few chars of the reason.
fn login_disconnect_text(body: &[u8]) -> String {
    let mut r = body;
    if let Ok(d) = LoginDisconnect::decode(&mut r) {
        let raw = &d.reason_json;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
            let plain = json_text_plain(&v);
            // A parsed component with no text fields (score/selector/...)
            // still shows its full JSON rather than nothing.
            return sanitize_disconnect_text(if plain.is_empty() { raw } else { &plain });
        }
        return sanitize_disconnect_text(raw);
    }
    raw_disconnect_fallback(body)
}

/// Collect every `TAG_String` value in an NBT tag (depth-bounded).
fn collect_nbt_strings(tag: &mc_nbt::Tag, depth: usize, out: &mut String) {
    if depth > 32 {
        return;
    }
    match tag {
        mc_nbt::Tag::String(s) => out.push_str(s),
        mc_nbt::Tag::List(l) => {
            for e in l.iter() {
                collect_nbt_strings(e, depth + 1, out);
            }
        }
        mc_nbt::Tag::Compound(c) => {
            for (_k, v) in c.iter() {
                collect_nbt_strings(v, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Human-readable configuration/play disconnect reason: a network-NBT text
/// component (`Component.trustedStreamCodec`), decoded as `Text` and
/// flattened with `to_plain()`. Falls back to the raw NBT strings, then to
/// the sanitized lossy body, so the full reason is shown either way.
fn nbt_disconnect_text(body: &[u8]) -> String {
    let mut r = body;
    if let Ok(text) = Text::decode(&mut r) {
        let plain = text.to_plain();
        if !plain.is_empty() {
            return sanitize_disconnect_text(&plain);
        }
    }
    let mut r = body;
    if let Ok(tag) = mc_nbt::read_network(&mut r) {
        let mut out = String::new();
        collect_nbt_strings(&tag, 0, &mut out);
        if !out.is_empty() {
            return sanitize_disconnect_text(&out);
        }
    }
    raw_disconnect_fallback(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framed_len_uncompressed_matches_manual_accounting() {
        // No threshold: VarInt(frame_len) + VarInt(id) + body.
        let body = [7u8; 10];
        assert_eq!(framed_wire_len(3, &body, None).unwrap(), 1 + 1 + 10);
        // Below threshold: extra data_len=0 byte, still uncompressed.
        assert_eq!(
            framed_wire_len(3, &body, Some(256)).unwrap(),
            1 + 1 + 1 + 10
        );
        // Multi-byte id: VarInt(frame_len=2) + VarInt(300) (2 bytes).
        assert_eq!(framed_wire_len(300, &[], None).unwrap(), 1 + 2);
    }

    #[test]
    fn login_packet_names_are_version_aware() {
        // 774 (1.21.11): the legacy names, both present in its via maps.
        assert_eq!(
            login_encryption_request_packet(ProtocolVersion::V1_21_11),
            LoginClientbound::Hello
        );
        assert_eq!(
            login_compression_packet(ProtocolVersion::V1_21_11),
            LoginClientbound::LoginCompression
        );
        // 778 (26.4): `Hello` (s2c) and `LoginCompression` no longer exist
        // in the via maps (-1); the proxy uses `Key` / `SetupCompression`.
        // Resolving the legacy names on 778 was the pre-join failure
        // ("via mappings have no login hello ... packet id for protocol
        // 778"), so pin the 26.4 split here.
        assert_eq!(
            login_encryption_request_packet(ProtocolVersion::V26_4),
            LoginClientbound::Key
        );
        assert_eq!(
            login_compression_packet(ProtocolVersion::V26_4),
            LoginClientbound::SetupCompression
        );
    }

    #[test]
    fn framed_len_at_threshold_fails_closed_instead_of_simulating_deflation() {
        // Id 3 is one byte: a 254-byte body is 255 uncompressed (< 256, the
        // exact below-threshold frame: VarInt(256)=2 bytes + data_len 0 +
        // 255); a 255-byte body reaches 256 and must fail closed rather
        // than be accounted by a simulated re-deflation.
        assert_eq!(
            framed_wire_len(3, &[0u8; 254], Some(256)).unwrap(),
            2 + 1 + 255
        );
        assert!(framed_wire_len(3, &[0u8; 255], Some(256)).is_err());
        assert!(framed_wire_len(3, &vec![b'a'; 4096], Some(256)).is_err());
    }

    #[test]
    fn player_position_uses_teleport_first_format_for_both_774_and_778() {
        // Canonical 1.21.2+ body (`wp::PlayerPosition::encode` — the exact
        // bytes the 778 backend emits and via pass-throughs verbatim to
        // both dst classes): VarInt(300) | pos | delta | yaw/pitch |
        // relatives i32. VarInt(300) is [0xAC, 0x02], so the teleport id
        // must be the first field on the wire for 774 and 778 alike.
        let pkt = wp::PlayerPosition {
            teleport_id: 300,
            change: wp::PositionMoveRotation {
                pos: mc_data::math::Vec3::new(10.0, 64.0, -5.0),
                delta: mc_data::math::Vec3::new(0.0, 0.0, 0.0),
                y_rot: 90.0,
                x_rot: -10.0,
            },
            relatives: wp::Relatives(0),
        };
        let mut body = Vec::new();
        pkt.encode(&mut body);
        assert_eq!(&body[..2], &[0xAC, 0x02]);
        assert_eq!(body.len(), 2 + 6 * 8 + 2 * 4 + 4);
        for ver in [ProtocolVersion::V1_21_11, ProtocolVersion::V26_4] {
            assert!(
                matches!(ver.protocol(), 774 | 778),
                "protocol {}",
                ver.protocol()
            );
            assert_eq!(
                decode_player_position(&body, (1.0, 2.0, 3.0, 4.0, 5.0)).unwrap(),
                (300, (10.0, 64.0, -5.0, 90.0, -10.0))
            );
        }
        // Relative X / Y_ROT resolve against the bot's current position.
        let rel_pkt = wp::PlayerPosition {
            teleport_id: 300,
            change: pkt.change,
            relatives: wp::Relatives(wp::Relatives::X | wp::Relatives::Y_ROT),
        };
        let mut rel_body = Vec::new();
        rel_pkt.encode(&mut rel_body);
        for ver in [ProtocolVersion::V1_21_11, ProtocolVersion::V26_4] {
            assert!(
                matches!(ver.protocol(), 774 | 778),
                "protocol {}",
                ver.protocol()
            );
            assert_eq!(
                decode_player_position(&rel_body, (1.0, 2.0, 3.0, 4.0, 5.0)).unwrap(),
                (300, (11.0, 64.0, -5.0, 94.0, -10.0))
            );
        }
        // No trailing data is tolerated: one extra byte fails closed.
        let mut trailing = body.clone();
        trailing.push(0);
        let err = decode_player_position(&trailing, (0.0, 0.0, 0.0, 0.0, 0.0)).unwrap_err();
        assert!(err.to_string().contains("trailing"), "{err}");
        // The pre-1.21.2 layout (pos/rot | relatives u8 | teleport id)
        // must not silently decode on either bench class: decoded as
        // teleport-first it runs out of bytes and fails closed.
        let mut old = Vec::new();
        10.0f64.encode(&mut old);
        64.0f64.encode(&mut old);
        (-5.0f64).encode(&mut old);
        90.0f32.encode(&mut old);
        (-10.0f32).encode(&mut old);
        0u8.encode(&mut old);
        VarInt(300).encode(&mut old);
        assert!(decode_player_position(&old, (0.0, 0.0, 0.0, 0.0, 0.0)).is_err());
    }

    #[test]
    fn accept_teleportation_body_gates_coords_at_26_3_only() {
        let resolved: ResolvedPos = (10.0, 64.0, -5.0, 90.0, -10.0);
        // 774 (<= 26.2): id-only ack; via synthesizes the coords backend-side.
        assert_eq!(ProtocolVersion::V1_21_11.protocol(), 774);
        let body774 = accept_teleportation_body(ProtocolVersion::V1_21_11, 7, resolved);
        assert_eq!(body774, vec![7]);
        let mut r = &body774[..];
        assert_eq!(VarInt::decode(&mut r).unwrap().0, 7);
        assert!(r.is_empty());
        // 778 (26.4 >= 26.3): id + resolved coords echo, consumed exactly.
        assert_eq!(ProtocolVersion::V26_4.protocol(), 778);
        let body778 = accept_teleportation_body(ProtocolVersion::V26_4, 7, resolved);
        let mut r = &body778[..];
        assert_eq!(
            sb::AcceptTeleportation::decode(&mut r).unwrap(),
            sb::AcceptTeleportation {
                id: 7,
                x: 10.0,
                y: 64.0,
                z: -5.0,
                y_rot: 90.0,
                x_rot: -10.0,
            }
        );
        assert!(r.is_empty());
    }

    #[test]
    fn play_disconnect_text_parses_nbt_text_not_login_utf8() {
        // A bare-string NBT reason longer than the old misparse window:
        // read as a login UTF-8 VarInt string this used to surface only a
        // NUL plus "multip…" of "multiple".
        let reason = "banned: cheating (multiple offences recorded on this account)";
        let mut body = Vec::new();
        Text::literal(reason).encode(&mut body);
        let shown = nbt_disconnect_text(&body);
        assert_eq!(shown, reason);
        assert!(!shown.contains('\0'));
        // Styled/sibling compound: contents + extra flatten in order.
        let mut body = Vec::new();
        Text::literal("banned: multiple ")
            .then(Text::literal("offences recorded"))
            .encode(&mut body);
        assert_eq!(
            nbt_disconnect_text(&body),
            "banned: multiple offences recorded"
        );
        // Unparseable body: bounded sanitized fallback still carries the
        // full reason text and never a NUL/control byte.
        let mut body = vec![0xff, 0x00];
        body.extend_from_slice(b"multip\x00le reason\x1b[31m");
        let shown = nbt_disconnect_text(&body);
        assert!(shown.contains("multip"), "{shown:?}");
        assert!(shown.contains("le reason"), "{shown:?}");
        assert!(!shown.chars().any(|c| c.is_control()), "{shown:?}");
    }

    #[test]
    fn login_disconnect_text_parses_json_utf8() {
        // Proxy shape: UTF-8 VarInt string holding {"text": reason}.
        let reason = "already connected: duplicate login for this bot name";
        let json = serde_json::json!({ "text": reason }).to_string();
        let mut body = Vec::new();
        mc_protocol::write_utf8(&mut body, &json, 262_144);
        let shown = login_disconnect_text(&body);
        assert_eq!(shown, reason);
        assert!(!shown.contains('\0'));
        // Non-JSON string fallback: the raw reason, sanitized.
        let mut body = Vec::new();
        mc_protocol::write_utf8(&mut body, "plain refusal reason", 262_144);
        assert_eq!(login_disconnect_text(&body), "plain refusal reason");
        // An embedded NUL in the JSON text becomes a space, never a NUL.
        let json = serde_json::json!({ "text": "a\u{0}b full reason" }).to_string();
        let mut body = Vec::new();
        mc_protocol::write_utf8(&mut body, &json, 262_144);
        let shown = login_disconnect_text(&body);
        assert_eq!(shown, "a b full reason");
        assert!(!shown.contains('\0'));
    }

    #[test]
    fn disconnect_sanitizer_bounds_and_strips_controls() {
        let shown = sanitize_disconnect_text("a\0b\x1bc\nd\te");
        assert_eq!(shown, "a b c d e");
        assert!(!shown.chars().any(|c| c.is_control()));
        let long = sanitize_disconnect_text(&"x".repeat(MAX_DISCONNECT_TEXT_CHARS + 500));
        assert!(long.starts_with('x'));
        assert!(long.contains("truncated"), "{long:?}");
        assert!(
            long.chars().count() <= MAX_DISCONNECT_TEXT_CHARS + 20,
            "len {}",
            long.chars().count()
        );
        assert!(!long.chars().any(|c| c.is_control()));
    }
}
