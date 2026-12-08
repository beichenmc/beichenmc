//! Bidirectional Java 26.3 <-> Bedrock Edition Play-phase packet translator for `beichen-geyser`.
//!
//! Delegates all Java 26.3 -> Bedrock translation to [`beichen_bedrock::bridge::JavaToBedrockEncoder`]
//! (supporting both protocol `2225` and `944`), adds proxy-side `LevelChunkWithLight` translation,
//! and translates inbound Bedrock gameplay packets into Java 26.3 serverbound packets.

use beichen_bedrock::bridge::JavaToBedrockEncoder;
use mc_data::math::{BlockPos, Vec3};
use mc_data::packets::play::{clientbound as jc, serverbound as js};
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::{BitSet, BlockHitResult, Decode, Encode, Instant as McInstant, VarInt};

use crate::auth::BedrockIdentity;
use crate::chunk::translate_java_chunk_to_bedrock;
use crate::config::GeyserConfig;
use crate::mapping::PLAYER_EYE_HEIGHT;
use crate::proto::batch::RawBedrockPacket;
use crate::proto::packets::{
    decode_command_request, decode_container_close, decode_request_chunk_radius,
    encode_chunk_radius_updated, input_flags, BedrockInventoryTx, PKT_COMMAND_REQUEST,
    PKT_CONTAINER_CLOSE, PKT_INVENTORY_TRANSACTION, PKT_MOB_EQUIPMENT, PKT_PLAYER_ACTION,
    PKT_PLAYER_AUTH_INPUT, PKT_REQUEST_CHUNK_RADIUS, PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, PKT_TEXT,
};

/// One encoded Java 26.3 serverbound packet `(packet_id, body_bytes)`.
#[derive(Debug, Clone)]
pub struct JavaOutbound {
    pub id: i32,
    pub body: Vec<u8>,
}

impl JavaOutbound {
    pub fn from_packet<P: Encode>(id: i32, pkt: &P) -> Self {
        let mut body = Vec::new();
        pkt.encode(&mut body);
        Self { id, body }
    }
}

/// Output batch emitted by a single translation step.
#[derive(Debug, Default)]
pub struct TranslateOut {
    pub to_bedrock: Vec<RawBedrockPacket>,
    pub to_java: Vec<JavaOutbound>,
    pub disconnect_reason: Option<String>,
}

/// Per-connection bidirectional Java 26.3 <-> Bedrock gameplay translator.
pub struct SessionTranslator {
    pub encoder: JavaToBedrockEncoder,
    pub sprinting: bool,
    pub sneaking: bool,
    pub action_sequence: i32,
}

impl SessionTranslator {
    pub fn new(identity: BedrockIdentity, cfg: &GeyserConfig) -> Self {
        Self::with_protocol(identity, cfg, cfg.protocol_version)
    }

    pub fn with_protocol(
        identity: BedrockIdentity,
        cfg: &GeyserConfig,
        protocol_version: i32,
    ) -> Self {
        let encoder = JavaToBedrockEncoder::new(
            identity,
            protocol_version,
            cfg.game_version.clone(),
            cfg.view_distance,
            cfg.show_coordinates,
        );
        Self {
            encoder,
            sprinting: false,
            sneaking: false,
            action_sequence: 1,
        }
    }

    /// Translate one Java 26.3 Play-phase clientbound packet `(packet_id, body)`.
    pub fn on_java_packet(&mut self, packet_id: i32, body: &[u8]) -> TranslateOut {
        if packet_id == jc::LEVEL_CHUNK_WITH_LIGHT {
            let mut out = TranslateOut::default();
            let mut r = body;
            let (Ok(cx), Ok(cz)) = (i32::decode(&mut r), i32::decode(&mut r)) else {
                return out;
            };
            if let Ok(sections_bytes) = extract_java_chunk_sections(r)
                && let Ok(encoded) = translate_java_chunk_to_bedrock(
                    sections_bytes,
                    self.encoder.section_count,
                    self.encoder.min_section_y,
                )
            {
                out.to_bedrock.push(self.encoder.codec.encode_level_chunk(
                    cx,
                    cz,
                    self.encoder.dimension,
                    encoded.sub_chunk_count,
                    &encoded.payload,
                ));
            }
            return out;
        }

        let res = self.encoder.on_java_packet(packet_id, body);
        TranslateOut {
            to_bedrock: res.to_bedrock,
            to_java: res
                .java_acks
                .into_iter()
                .map(|(id, body)| JavaOutbound { id, body })
                .collect(),
            disconnect_reason: res.disconnect_reason,
        }
    }

    /// Translate one Bedrock Play-phase serverbound packet (from client -> Java server).
    pub fn on_bedrock_packet(&mut self, pkt: &RawBedrockPacket) -> TranslateOut {
        let mut out = TranslateOut::default();

        match pkt.id {
            PKT_PLAYER_AUTH_INPUT => {
                if let Ok(inp) = self.encoder.codec.decode_player_auth_input(&pkt.body) {
                    self.encoder.tick = inp.tick;
                    self.encoder.pos_x = f64::from(inp.position.x);
                    self.encoder.pos_y = f64::from(inp.position.y - PLAYER_EYE_HEIGHT);
                    self.encoder.pos_z = f64::from(inp.position.z);
                    self.encoder.yaw = inp.yaw;
                    self.encoder.pitch = inp.pitch;

                    out.to_java.push(JavaOutbound::from_packet(
                        js::MOVE_PLAYER_POS_ROT,
                        &jsb::MovePlayerPosRot {
                            x: self.encoder.pos_x,
                            y: self.encoder.pos_y,
                            z: self.encoder.pos_z,
                            y_rot: self.encoder.yaw,
                            x_rot: self.encoder.pitch,
                            on_ground: self.encoder.on_ground,
                            horizontal_collision: false,
                        },
                    ));

                    let want_sprint = (inp.input_flags & input_flags::START_SPRINTING) != 0
                        || ((inp.input_flags & input_flags::SPRINTING) != 0
                            && (inp.input_flags & input_flags::STOP_SPRINTING) == 0);
                    if want_sprint != self.sprinting {
                        self.sprinting = want_sprint;
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.encoder.player_entity_id,
                                action: if want_sprint { 1 } else { 2 },
                                data: 0,
                            },
                        ));
                    }
                    self.sneaking = (inp.input_flags & input_flags::SNEAKING) != 0;

                    out.to_java
                        .push(JavaOutbound::from_packet(js::CLIENT_TICK_END, &jsb::ClientTickEnd));
                }
            }
            PKT_TEXT => {
                if let Ok((_ty, _src, msg)) = self.encoder.codec.decode_text(&pkt.body) {
                    if let Some(cmd) = msg.strip_prefix('/') {
                        out.to_java.push(JavaOutbound::from_packet(
                            js::CHAT_COMMAND,
                            &jsb::ChatCommand {
                                command: cmd.to_string(),
                            },
                        ));
                    } else if !msg.is_empty() {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_millis() as i64);
                        out.to_java.push(JavaOutbound::from_packet(
                            js::CHAT,
                            &jsb::Chat {
                                message: msg,
                                time_stamp: McInstant(now_ms),
                                salt: 0,
                                signature: None,
                                last_seen_offset: 0,
                                last_seen_acknowledged: BitSet::with_capacity_bits(20),
                                last_seen_checksum: 0,
                            },
                        ));
                    }
                }
            }
            PKT_COMMAND_REQUEST => {
                if let Ok(raw_cmd) = decode_command_request(&pkt.body) {
                    let clean = raw_cmd.strip_prefix('/').unwrap_or(&raw_cmd).to_string();
                    if !clean.is_empty() {
                        out.to_java.push(JavaOutbound::from_packet(
                            js::CHAT_COMMAND,
                            &jsb::ChatCommand { command: clean },
                        ));
                    }
                }
            }
            PKT_REQUEST_CHUNK_RADIUS => {
                if let Ok(req) = decode_request_chunk_radius(&pkt.body) {
                    self.encoder.chunk_radius = req.clamp(2, 32);
                    out.to_bedrock
                        .push(encode_chunk_radius_updated(self.encoder.chunk_radius));
                }
            }
            PKT_MOB_EQUIPMENT => {
                if let Ok(slot) = self.encoder.codec.decode_mob_equipment_hotbar(&pkt.body) {
                    out.to_java.push(JavaOutbound::from_packet(
                        js::SET_CARRIED_ITEM,
                        &jsb::SetCarriedItem {
                            slot: i16::from(slot.min(8)),
                        },
                    ));
                }
            }
            PKT_PLAYER_ACTION => {
                if let Ok((_rid, action, pos, face)) =
                    self.encoder.codec.decode_player_action(&pkt.body)
                {
                    self.action_sequence = self.action_sequence.wrapping_add(1);
                    let seq = self.action_sequence;
                    let bp = BlockPos::new(pos.x, pos.y, pos.z);
                    let dir = (face.clamp(0, 5)) as u8;
                    match action {
                        0 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 0,
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        1 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 2,
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        2 | 13 | 26 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 3,
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        7 => out.to_java.push(JavaOutbound::from_packet(
                            js::CLIENT_COMMAND,
                            &jsb::ClientCommand { action: 0 },
                        )),
                        9 | 10 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.encoder.player_entity_id,
                                action: if action == 9 { 1 } else { 2 },
                                data: 0,
                            },
                        )),
                        _ => {}
                    }
                }
            }
            PKT_INVENTORY_TRANSACTION => {
                if let Ok(tx) = self.encoder.codec.decode_inventory_transaction(&pkt.body) {
                    self.action_sequence = self.action_sequence.wrapping_add(1);
                    let seq = self.action_sequence;
                    match tx {
                        BedrockInventoryTx::ItemUseOnEntity {
                            entity_runtime_id,
                            action_type,
                            ..
                        } => {
                            let eid = entity_runtime_id as i32;
                            if action_type == 1 {
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::ATTACK,
                                    &jsb::Attack { entity_id: eid },
                                ));
                            } else {
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::INTERACT,
                                    &jsb::Interact {
                                        entity_id: eid,
                                        hand: 0,
                                        location: Vec3::ZERO,
                                        using_secondary_action: self.sneaking,
                                    },
                                ));
                            }
                        }
                        BedrockInventoryTx::ItemUse {
                            action_type,
                            block_pos,
                            face,
                            click_pos,
                            ..
                        } => {
                            if action_type == 0 {
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::USE_ITEM_ON,
                                    &jsb::UseItemOn {
                                        hand: 0,
                                        block_hit: BlockHitResult {
                                            pos: BlockPos::new(
                                                block_pos.x,
                                                block_pos.y,
                                                block_pos.z,
                                            ),
                                            direction: (face.clamp(0, 5)) as u8,
                                            cursor: Vec3::new(
                                                f64::from(click_pos.x),
                                                f64::from(click_pos.y),
                                                f64::from(click_pos.z),
                                            ),
                                            inside: false,
                                            world_border_hit: false,
                                        },
                                        sequence: seq,
                                    },
                                ));
                            } else if action_type == 1 {
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::USE_ITEM,
                                    &jsb::UseItem {
                                        hand: 0,
                                        sequence: seq,
                                        y_rot: self.encoder.yaw,
                                        x_rot: self.encoder.pitch,
                                    },
                                ));
                            }
                        }
                        BedrockInventoryTx::ItemRelease { .. } => {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::PLAYER_ACTION,
                                &jsb::PlayerAction {
                                    action: 6,
                                    pos: BlockPos::new(0, 0, 0),
                                    direction: 0,
                                    sequence: seq,
                                },
                            ));
                        }
                        BedrockInventoryTx::Normal | BedrockInventoryTx::NormalActions { .. } => {}
                    }
                }
            }
            PKT_CONTAINER_CLOSE => {
                if let Ok(cid) = decode_container_close(&pkt.body) {
                    out.to_java.push(JavaOutbound::from_packet(
                        js::CONTAINER_CLOSE,
                        &jsb::ContainerClose {
                            container_id: i32::from(cid),
                        },
                    ));
                }
            }
            PKT_SET_LOCAL_PLAYER_AS_INITIALIZED => {
                out.to_java
                    .push(JavaOutbound::from_packet(js::PLAYER_LOADED, &jsb::PlayerLoaded));
            }
            _ => {}
        }

        out
    }
}

/// Skip the Java 26.3 `Heightmaps` prefix in `LevelChunkWithLight.data` and return the raw
/// `chunk_sections` byte slice.
fn extract_java_chunk_sections(chunk_data: &[u8]) -> anyhow::Result<&[u8]> {
    let mut r = chunk_data;
    let hm_count = VarInt::decode(&mut r)
        .map_err(|e| anyhow::anyhow!("heightmap count: {e}"))?
        .0
        .max(0) as usize;
    for _ in 0..hm_count {
        let _hm_type = VarInt::decode(&mut r).map_err(|e| anyhow::anyhow!("hm type: {e}"))?;
        let long_count = VarInt::decode(&mut r)
            .map_err(|e| anyhow::anyhow!("hm longs: {e}"))?
            .0
            .max(0) as usize;
        let byte_len = long_count.saturating_mul(8);
        if r.len() < byte_len {
            anyhow::bail!("truncated heightmap longs");
        }
        r = &r[byte_len..];
    }
    let sections_len = VarInt::decode(&mut r)
        .map_err(|e| anyhow::anyhow!("sections len: {e}"))?
        .0
        .max(0) as usize;
    if r.len() < sections_len {
        anyhow::bail!("truncated chunk sections");
    }
    Ok(&r[..sections_len])
}
