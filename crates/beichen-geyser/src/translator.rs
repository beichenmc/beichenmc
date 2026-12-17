//! Bidirectional Java 26.4 <-> Bedrock Edition Play-phase packet translator for `beichen-geyser`.
//!
//! Delegates all Java 26.4 -> Bedrock translation to [`beichen_bedrock::bridge::JavaToBedrockEncoder`]
//! (supporting both protocol `2225` and `944`), adds proxy-side `LevelChunkWithLight` translation
//! (sections, waterlogging, 3D biomes, and initial-chunk block entities), and translates inbound
//! Bedrock gameplay & `ItemStackRequest` inventory packets into Java 26.4 serverbound packets.

use beichen_bedrock::bridge::JavaToBedrockEncoder;
use beichen_bedrock::proto::codec::BedrockCodec;
use beichen_bedrock::proto::spec::CanonicalContainerEnum;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_data::packets::play::{clientbound as jc, serverbound as js};
use mc_nbt::Compound;
use mc_protocol::item::{DataComponentPatch, HashedStack, ItemStack, Slot};
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::{BitSet, BlockHitResult, Decode, Encode, Instant as McInstant, VarInt};

use crate::auth::BedrockIdentity;
use crate::chunk::{translate_java_chunk_to_bedrock_with_entities, JavaChunkBlockEntity};
use crate::config::GeyserConfig;
use crate::mapping::{BedrockMappings, PLAYER_EYE_HEIGHT};
use crate::proto::batch::RawBedrockPacket;
use crate::proto::entities::decode_respawn;
use crate::proto::inventory::{
    decode_item_stack_request, ItemStackRequestAction, ItemStackRequestEntry,
    ItemStackResponseEntry, ItemStackResponseStatus, StackRequestSlotInfo,
};
use crate::proto::io::{BedrockBlockPos, Vec3f};
use crate::proto::packets::{
    decode_command_request, decode_container_close, decode_request_chunk_radius, decode_rider_jump,
    encode_chunk_radius_updated, input_flags, BedrockInventoryTx, PKT_ANIMATE,
    PKT_BLOCK_ENTITY_DATA, PKT_CHAT, PKT_COMMAND_REQUEST, PKT_CONTAINER_CLOSE, PKT_EMOTE,
    PKT_INTERACT, PKT_INVENTORY_TRANSACTION, PKT_ITEM_STACK_REQUEST, PKT_LECTERN_UPDATE,
    PKT_MOB_EQUIPMENT, PKT_NETWORK_STACK_LATENCY, PKT_PACKET_VIOLATION_WARNING, PKT_PLAYER_ACTION,
    PKT_PLAYER_AUTH_INPUT, PKT_POSITION_TRACKING_DB_CLIENT_REQUEST, PKT_REQUEST_CHUNK_RADIUS,
    PKT_RESPAWN, PKT_RIDER_JUMP, PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, PKT_TEXT,
};
use crate::proto::world_ui::{
    decode_network_stack_latency, decode_packet_violation_warning, encode_network_stack_latency,
    AIM_ASSIST_ACTION_CLEAR,
};

/// One encoded Java 26.4 serverbound packet `(packet_id, body_bytes)`.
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

/// Per-connection bidirectional Java 26.4 <-> Bedrock gameplay translator.
pub struct SessionTranslator {
    pub encoder: JavaToBedrockEncoder,
    pub sprinting: bool,
    pub sneaking: bool,
    pub flying: bool,
    pub action_sequence: i32,
    disable_aim_assist: bool,
    emote_offhand_swap: bool,
    last_player_input: jsb::PlayerInput,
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
        let game_version = if protocol_version == cfg.protocol_version {
            cfg.game_version.clone()
        } else {
            BedrockCodec::for_protocol(protocol_version)
                .map(|c| c.spec().default_game_version.to_string())
                .unwrap_or_else(|| cfg.game_version.clone())
        };
        let encoder = JavaToBedrockEncoder::new(
            identity,
            protocol_version,
            game_version,
            cfg.view_distance,
            cfg.show_coordinates,
        );
        Self {
            encoder,
            sprinting: false,
            sneaking: false,
            flying: false,
            action_sequence: 1,
            disable_aim_assist: cfg.disable_aim_assist,
            emote_offhand_swap: cfg.emote_offhand_swap,
            last_player_input: jsb::PlayerInput {
                forward: false,
                backward: false,
                left: false,
                right: false,
                jump: false,
                shift: false,
                sprint: false,
            },
        }
    }

    /// Translate one Java 26.4 Play-phase clientbound packet `(packet_id, body)`.
    pub fn on_java_packet(&mut self, packet_id: i32, body: &[u8]) -> TranslateOut {
        if packet_id == jc::LEVEL_CHUNK_WITH_LIGHT {
            let mut out = TranslateOut::default();
            let mut r = body;
            let (Ok(cx), Ok(cz)) = (i32::decode(&mut r), i32::decode(&mut r)) else {
                tracing::warn!("failed to decode LevelChunkWithLight chunk coords");
                return out;
            };
            match extract_java_chunk_data(r, cx, cz) {
                Ok((sections_bytes, block_entities)) => {
                    match translate_java_chunk_to_bedrock_with_entities(
                        sections_bytes,
                        self.encoder.section_count,
                        self.encoder.min_section_y,
                        &block_entities,
                    ) {
                        Ok(encoded) => {
                            out.to_bedrock.push(self.encoder.codec.encode_level_chunk(
                                cx,
                                cz,
                                self.encoder.dimension,
                                encoded.sub_chunk_count,
                                &encoded.payload,
                            ));
                        }
                        Err(e) => {
                            tracing::warn!(cx, cz, err = %e, "failed to translate Java 26.4 chunk to Bedrock");
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(cx, cz, err = %e, "failed to extract Java 26.4 chunk data");
                }
            }
            return out;
        }

        let mut res = self.encoder.on_java_packet(packet_id, body);
        if packet_id == jc::PLAYER_ABILITIES
            && let Some(&flags) = body.first()
        {
            self.flying = (flags & 0x02) != 0;
        }
        if packet_id == jc::LOGIN && self.disable_aim_assist {
            res.to_bedrock.push(
                self.encoder
                    .codec
                    .encode_client_camera_aim_assist("", AIM_ASSIST_ACTION_CLEAR, false),
            );
        }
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
                    if (inp.input_flags & input_flags::VERTICAL_COLLISION) != 0
                        && inp.delta.y <= 0.0
                    {
                        self.encoder.on_ground = true;
                    } else if (inp.input_flags & input_flags::JUMPING) != 0 || inp.delta.y > 0.05 {
                        self.encoder.on_ground = false;
                    }

                    out.to_java.push(JavaOutbound::from_packet(
                        js::MOVE_PLAYER_POS_ROT,
                        &jsb::MovePlayerPosRot {
                            x: self.encoder.pos_x,
                            y: self.encoder.pos_y,
                            z: self.encoder.pos_z,
                            y_rot: self.encoder.yaw,
                            x_rot: self.encoder.pitch,
                            on_ground: self.encoder.on_ground,
                            horizontal_collision: (inp.input_flags
                                & input_flags::HORIZONTAL_COLLISION)
                                != 0,
                        },
                    ));

                    let start_swim = (inp.input_flags & input_flags::START_SWIMMING) != 0;
                    let stop_swim = (inp.input_flags & input_flags::STOP_SWIMMING) != 0;
                    let want_sprint = (inp.input_flags & input_flags::START_SPRINTING) != 0
                        || start_swim
                        || ((inp.input_flags & input_flags::SPRINTING) != 0
                            && (inp.input_flags & input_flags::STOP_SPRINTING) == 0
                            && !stop_swim);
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
                    self.sneaking = (inp.input_flags & input_flags::START_SNEAKING) != 0
                        || ((inp.input_flags & input_flags::SNEAKING) != 0
                            && (inp.input_flags & input_flags::STOP_SNEAKING) == 0);

                    let start_fly = (inp.input_flags & input_flags::START_FLYING) != 0;
                    let stop_fly = (inp.input_flags & input_flags::STOP_FLYING) != 0;
                    if start_fly && !self.flying {
                        self.flying = true;
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ABILITIES,
                            &jsb::PlayerAbilities { is_flying: true },
                        ));
                    } else if stop_fly && self.flying {
                        self.flying = false;
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ABILITIES,
                            &jsb::PlayerAbilities { is_flying: false },
                        ));
                    }

                    let next_input = jsb::PlayerInput {
                        forward: inp.move_vec.y > 0.05,
                        backward: inp.move_vec.y < -0.05,
                        left: inp.move_vec.x > 0.05,
                        right: inp.move_vec.x < -0.05,
                        jump: (inp.input_flags & input_flags::JUMPING) != 0,
                        shift: self.sneaking,
                        sprint: self.sprinting,
                    };
                    if next_input != self.last_player_input {
                        self.last_player_input = next_input;
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_INPUT,
                            &next_input,
                        ));
                    }

                    if (inp.input_flags & input_flags::START_GLIDING) != 0 {
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.encoder.player_entity_id,
                                action: 6, // START_FALL_FLYING
                                data: 0,
                            },
                        ));
                    }

                    if let Some(inter) = inp.item_interaction {
                        self.translate_item_use(
                            inter.action_type,
                            inter.block_pos,
                            inter.face,
                            inter.click_pos,
                            &mut out,
                        );
                    }

                    for ba in &inp.block_actions {
                        if let Some(pos) = ba.pos {
                            self.translate_block_action(ba.action_type, pos, ba.face, &mut out);
                        }
                    }

                    if let Some(req) = inp.item_stack_request {
                        self.handle_item_stack_requests(&[req], &mut out);
                    }

                    out.to_java
                        .push(JavaOutbound::from_packet(js::CLIENT_TICK_END, &jsb::ClientTickEnd));
                }
            }
            PKT_ITEM_STACK_REQUEST => {
                if let Ok(requests) = decode_item_stack_request(&pkt.body) {
                    self.handle_item_stack_requests(&requests, &mut out);
                }
            }
            PKT_TEXT => {
                if let Ok((_ty, _src, msg)) = self.encoder.codec.decode_text(&pkt.body) {
                    push_java_chat_or_command(&mut out, msg);
                }
            }
            PKT_CHAT => {
                if let Ok((_author, msg)) = self.encoder.codec.decode_chat(&pkt.body) {
                    push_java_chat_or_command(&mut out, msg);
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
                    match action {
                        0 | 1 | 2 | 13 | 26 => {
                            self.translate_block_action(action, pos, face, &mut out);
                        }
                        6 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.encoder.player_entity_id,
                                action: 0, // STOP_SLEEPING
                                data: 0,
                            },
                        )),
                        7 => out.to_java.push(JavaOutbound::from_packet(
                            js::CLIENT_COMMAND,
                            &jsb::ClientCommand { action: 0 },
                        )),
                        9 | 10 => {
                            self.sprinting = action == 9;
                            out.to_java.push(JavaOutbound::from_packet(
                                js::PLAYER_COMMAND,
                                &jsb::PlayerCommand {
                                    id: self.encoder.player_entity_id,
                                    action: if action == 9 { 1 } else { 2 },
                                    data: 0,
                                },
                            ));
                        }
                        11 | 12 => {
                            self.sneaking = action == 11;
                            let mut next = self.last_player_input;
                            next.shift = self.sneaking;
                            if next != self.last_player_input {
                                self.last_player_input = next;
                                out.to_java
                                    .push(JavaOutbound::from_packet(js::PLAYER_INPUT, &next));
                            }
                        }
                        14 => {
                            out.to_bedrock.extend(self.encoder.on_dimension_change_ack());
                        }
                        15 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.encoder.player_entity_id,
                                action: 6, // START_FALL_FLYING
                                data: 0,
                            },
                        )),
                        21 | 22 => {
                            let want = action == 21;
                            if want != self.sprinting {
                                self.sprinting = want;
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::PLAYER_COMMAND,
                                    &jsb::PlayerCommand {
                                        id: self.encoder.player_entity_id,
                                        action: if want { 1 } else { 2 },
                                        data: 0,
                                    },
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
            PKT_ANIMATE => {
                if let Ok((action_id, _rid)) = self.encoder.codec.decode_animate(&pkt.body)
                    && action_id == 1
                {
                    out.to_java
                        .push(JavaOutbound::from_packet(js::PUNCH, &jsb::Punch));
                }
            }
            PKT_POSITION_TRACKING_DB_CLIENT_REQUEST => {
                if let Ok((_action, tracking_id)) = self
                    .encoder
                    .codec
                    .decode_position_tracking_db_client_request(&pkt.body)
                {
                    out.to_bedrock
                        .push(self.encoder.handle_position_tracking_request(tracking_id));
                }
            }
            PKT_INVENTORY_TRANSACTION => {
                if let Ok(tx) = self.encoder.codec.decode_inventory_transaction(&pkt.body) {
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
                            self.translate_item_use(
                                action_type,
                                block_pos,
                                face,
                                click_pos,
                                &mut out,
                            );
                        }
                        BedrockInventoryTx::ItemRelease { .. } => {
                            self.action_sequence = self.action_sequence.wrapping_add(1);
                            out.to_java.push(JavaOutbound::from_packet(
                                js::PLAYER_ACTION,
                                &jsb::PlayerAction {
                                    action: 6,
                                    pos: BlockPos::new(0, 0, 0),
                                    direction: 0,
                                    sequence: self.action_sequence,
                                },
                            ));
                        }
                        BedrockInventoryTx::Normal | BedrockInventoryTx::NormalActions { .. } => {}
                    }
                }
            }
            PKT_CONTAINER_CLOSE => {
                if let Ok(cid) = decode_container_close(&pkt.body) {
                    self.encoder.note_client_container_close(cid);
                    out.to_java.push(JavaOutbound::from_packet(
                        js::CONTAINER_CLOSE,
                        &jsb::ContainerClose {
                            container_id: i32::from(cid),
                        },
                    ));
                }
            }
            PKT_INTERACT => {
                if let Ok((action_type, _target_rid)) =
                    self.encoder.codec.decode_interact(&pkt.body)
                {
                    match action_type {
                        3 => {
                            // InteractActionLeaveVehicle (3): signal dismount via Java PlayerInput shift.
                            self.sneaking = true;
                            let mut next = self.last_player_input;
                            next.shift = true;
                            self.last_player_input = next;
                            out.to_java
                                .push(JavaOutbound::from_packet(js::PLAYER_INPUT, &next));
                        }
                        6 => {
                            // InteractActionOpenInventory (6): reply with ContainerOpen(window=0, type=-1/0xFF).
                            out.to_bedrock.push(self.encoder.codec.encode_container_open(
                                0,
                                0xFF,
                                BedrockBlockPos::new(
                                    self.encoder.pos_x as i32,
                                    self.encoder.pos_y as i32,
                                    self.encoder.pos_z as i32,
                                ),
                                i64::from(self.encoder.player_entity_id),
                            ));
                        }
                        _ => {}
                    }
                }
            }
            PKT_RESPAWN => {
                if let Ok((_pos, state, _rid)) = decode_respawn(&pkt.body)
                    && state == 2
                {
                    // RespawnStateClientReadyToSpawn (2): player clicked Respawn.
                    out.to_java.push(JavaOutbound::from_packet(
                        js::CLIENT_COMMAND,
                        &jsb::ClientCommand { action: 0 },
                    ));
                }
            }
            PKT_RIDER_JUMP => {
                if let Ok(strength) = decode_rider_jump(&pkt.body) {
                    let clamped = strength.clamp(0, 100);
                    out.to_java.push(JavaOutbound::from_packet(
                        js::PLAYER_COMMAND,
                        &jsb::PlayerCommand {
                            id: self.encoder.player_entity_id,
                            action: if clamped > 0 { 3 } else { 4 }, // START_RIDING_JUMP / STOP_RIDING_JUMP
                            data: clamped,
                        },
                    ));
                }
            }
            PKT_BLOCK_ENTITY_DATA => {
                if let Ok((bpos, nbt)) = self.encoder.codec.decode_block_entity_data(&pkt.body) {
                    let id = nbt.get_str("id").unwrap_or("");
                    let front = nbt
                        .get("FrontText")
                        .and_then(|t| t.as_compound())
                        .and_then(|c| c.get_str("Text"))
                        .or_else(|| nbt.get_str("Text"));
                    let back = nbt
                        .get("BackText")
                        .and_then(|t| t.as_compound())
                        .and_then(|c| c.get_str("Text"));
                    if matches!(id, "Sign" | "HangingSign") || front.is_some() || back.is_some() {
                        let pos = BlockPos::new(bpos.x, bpos.y, bpos.z);
                        if front.is_some() || back.is_none() {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::SIGN_UPDATE,
                                &jsb::SignUpdate {
                                    pos,
                                    lines: split_sign_lines(front.unwrap_or("")),
                                    slot: 1, // SignTextSlot::FRONT
                                },
                            ));
                        }
                        if let Some(back_text) = back
                            && !back_text.is_empty()
                        {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::SIGN_UPDATE,
                                &jsb::SignUpdate {
                                    pos,
                                    lines: split_sign_lines(back_text),
                                    slot: 0, // SignTextSlot::BACK
                                },
                            ));
                        }
                    }
                }
            }
            PKT_LECTERN_UPDATE => {
                if let Ok(lu) = self.encoder.codec.decode_lectern_update(&pkt.body)
                    && let Some(cid) = self.encoder.open_container_id()
                {
                    // Java LecternMenu buttons: 3 = take book, 100 + page = jump to page.
                    let button_id = if lu.drop_book {
                        3
                    } else {
                        100 + i32::from(lu.page)
                    };
                    out.to_java.push(JavaOutbound::from_packet(
                        js::CONTAINER_BUTTON_CLICK,
                        &jsb::ContainerButtonClick {
                            container_id: i32::from(cid),
                            button_id,
                        },
                    ));
                }
            }
            PKT_NETWORK_STACK_LATENCY => {
                if let Ok((ts, from_server)) = decode_network_stack_latency(&pkt.body)
                    && !from_server
                {
                    out.to_bedrock
                        .push(encode_network_stack_latency(ts, false));
                }
            }
            PKT_EMOTE => {
                if self.emote_offhand_swap
                    && matches!(self.encoder.identity.current_input_mode, 2 | 3)
                    && self.encoder.codec.decode_emote(&pkt.body).is_ok()
                {
                    self.action_sequence = self.action_sequence.wrapping_add(1);
                    out.to_java.push(JavaOutbound::from_packet(
                        js::PLAYER_ACTION,
                        &jsb::PlayerAction {
                            action: 8, // SWAP_ITEM_WITH_OFFHAND (Java 26.4 ordinal)
                            pos: BlockPos::new(0, 0, 0),
                            direction: 0,
                            sequence: self.action_sequence,
                        },
                    ));
                }
            }
            PKT_PACKET_VIOLATION_WARNING => {
                if let Ok(w) = decode_packet_violation_warning(&pkt.body) {
                    tracing::warn!(
                        vtype = w.violation_type,
                        severity = w.severity,
                        bad_pkt_id = w.packet_id,
                        bad_pkt_hex = format!("0x{:02X}", w.packet_id),
                        context = %w.context,
                        "Bedrock client reported PacketViolationWarning"
                    );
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

    /// Translate a Bedrock block-breaking action (`PlayerAction` or embedded `PlayerAuthInput.block_actions`)
    /// into Java 26.4 `PlayerAction` (or `Attack` when punching a projected ItemFrame block).
    fn translate_block_action(
        &mut self,
        action: i32,
        pos: BedrockBlockPos,
        face: i32,
        out: &mut TranslateOut,
    ) {
        if action == 0
            && let Some(frame_eid) = self.encoder.item_frame_at(pos)
        {
            out.to_java.push(JavaOutbound::from_packet(
                js::ATTACK,
                &jsb::Attack {
                    entity_id: frame_eid,
                },
            ));
            return;
        }
        let java_action = match action {
            0 => 0,          // START_DESTROY_BLOCK
            1 => 2,          // ABORT_DESTROY_BLOCK
            2 | 13 | 26 => 3, // STOP_DESTROY_BLOCK
            _ => return,
        };
        self.action_sequence = self.action_sequence.wrapping_add(1);
        out.to_java.push(JavaOutbound::from_packet(
            js::PLAYER_ACTION,
            &jsb::PlayerAction {
                action: java_action,
                pos: BlockPos::new(pos.x, pos.y, pos.z),
                direction: (face.clamp(0, 5)) as u8,
                sequence: self.action_sequence,
            },
        ));
    }

    /// Translate a Bedrock `ItemUse` (`InventoryTransaction` or embedded `PlayerAuthInput.item_interaction`)
    /// into Java 26.4 `UseItemOn`, `UseItem`, or `Interact` (when targeting a projected ItemFrame block).
    fn translate_item_use(
        &mut self,
        action_type: u32,
        block_pos: BedrockBlockPos,
        face: i32,
        click_pos: Vec3f,
        out: &mut TranslateOut,
    ) {
        if action_type == 0 {
            if let Some(frame_eid) = self.encoder.item_frame_at(block_pos) {
                out.to_java.push(JavaOutbound::from_packet(
                    js::INTERACT,
                    &jsb::Interact {
                        entity_id: frame_eid,
                        hand: 0,
                        location: Vec3::ZERO,
                        using_secondary_action: self.sneaking,
                    },
                ));
                return;
            }
            self.encoder.set_last_interacted_block(block_pos);
            self.action_sequence = self.action_sequence.wrapping_add(1);
            out.to_java.push(JavaOutbound::from_packet(
                js::USE_ITEM_ON,
                &jsb::UseItemOn {
                    hand: 0,
                    block_hit: BlockHitResult {
                        pos: BlockPos::new(block_pos.x, block_pos.y, block_pos.z),
                        direction: (face.clamp(0, 5)) as u8,
                        cursor: Vec3::new(
                            f64::from(click_pos.x),
                            f64::from(click_pos.y),
                            f64::from(click_pos.z),
                        ),
                        inside: false,
                        world_border_hit: false,
                    },
                    sequence: self.action_sequence,
                },
            ));
        } else if action_type == 1 {
            self.action_sequence = self.action_sequence.wrapping_add(1);
            out.to_java.push(JavaOutbound::from_packet(
                js::USE_ITEM,
                &jsb::UseItem {
                    hand: 0,
                    sequence: self.action_sequence,
                    y_rot: self.encoder.yaw,
                    x_rot: self.encoder.pitch,
                },
            ));
        }
    }

    /// Resolve a protocol-specific Bedrock `FullContainerName.container_id` wire byte
    /// into its canonical [`CanonicalContainerEnum`] using the active [`ProtocolSpec`].
    #[inline]
    fn container_enum(&self, wire_id: u8) -> Option<CanonicalContainerEnum> {
        self.encoder
            .codec
            .spec()
            .container_enums
            .from_wire(wire_id)
    }

    /// Translate one or more Bedrock `ItemStackRequestEntry` records into Java 26.4
    /// `ContainerClick` / `PlaceRecipe` / `SetCreativeModeSlot` / `SetBeacon` packets and
    /// emit the matching protocol-versioned Bedrock `ItemStackResponse` acknowledgement.
    fn handle_item_stack_requests(
        &mut self,
        requests: &[ItemStackRequestEntry],
        out: &mut TranslateOut,
    ) {
        if requests.is_empty() {
            return;
        }
        let mut responses = Vec::with_capacity(requests.len());
        let active_cid = self.encoder.open_container_id().map(i32::from).unwrap_or(0);
        let state_id = self.encoder.last_container_state_id();

        for req in requests {
            let mut handled_any = false;
            let mut pending_creative: Option<(Item, u8)> = None;

            for action in &req.actions {
                match action {
                    ItemStackRequestAction::Take {
                        count,
                        source,
                        destination,
                    }
                    | ItemStackRequestAction::Place {
                        count,
                        source,
                        destination,
                    } => {
                        // Creative pull followed by Place into a player slot -> SetCreativeModeSlot
                        if let Some((item, base_count)) = pending_creative.take()
                            && self.container_enum(source.container_id)
                                == Some(CanonicalContainerEnum::CreatedOutput)
                            && let Some((0, dst_slot)) = self.map_bedrock_slot(destination)
                        {
                            let final_count = i32::from((*count).max(base_count).max(1));
                            out.to_java.push(JavaOutbound::from_packet(
                                js::SET_CREATIVE_MODE_SLOT,
                                &jsb::SetCreativeModeSlot {
                                    slot_num: dst_slot,
                                    item_stack: Slot(Some(ItemStack {
                                        item,
                                        count: final_count,
                                        patch: DataComponentPatch::default(),
                                    })),
                                },
                            ));
                            handled_any = true;
                            continue;
                        }

                        if self.translate_move_action(
                            *count,
                            source,
                            destination,
                            state_id,
                            &mut out.to_java,
                        ) {
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::Swap {
                        source,
                        destination,
                    } => {
                        if self.translate_swap_action(source, destination, state_id, &mut out.to_java)
                        {
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::Drop { count, source, .. } => {
                        if self.container_enum(source.container_id)
                            == Some(CanonicalContainerEnum::Cursor)
                        {
                            // Drop from cursor -> click slot -999 (button 1 = single, 0 = full stack).
                            let button = if *count == 1 { 1 } else { 0 };
                            push_container_click(
                                &mut out.to_java,
                                active_cid,
                                state_id,
                                -999,
                                button,
                                0, // PICKUP
                            );
                            handled_any = true;
                        } else if let Some((cid, slot_num)) = self.map_bedrock_slot(source) {
                            // Throw from inventory slot (container_input=4 THROW: 0=single, 1=full).
                            let button = if *count == 1 { 0 } else { 1 };
                            push_container_click(
                                &mut out.to_java,
                                cid,
                                state_id,
                                slot_num,
                                button,
                                4, // THROW
                            );
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::Destroy { source, .. } => {
                        if self.container_enum(source.container_id)
                            == Some(CanonicalContainerEnum::Cursor)
                        {
                            push_container_click(&mut out.to_java, active_cid, state_id, -999, 0, 0);
                            handled_any = true;
                        } else if let Some((cid, slot_num)) = self.map_bedrock_slot(source) {
                            if cid == 0 {
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::SET_CREATIVE_MODE_SLOT,
                                    &jsb::SetCreativeModeSlot {
                                        slot_num,
                                        item_stack: Slot(None),
                                    },
                                ));
                            } else {
                                push_container_click(&mut out.to_java, cid, state_id, slot_num, 1, 4);
                            }
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::CraftRecipe {
                        recipe_network_id,
                        times_crafted,
                    } => {
                        let open_type = self.encoder.open_container_type();
                        if open_type == 3 && (1..=3).contains(recipe_network_id) {
                            // Enchanting table slot selection (1..=3 -> button 0..=2).
                            out.to_java.push(JavaOutbound::from_packet(
                                js::CONTAINER_BUTTON_CLICK,
                                &jsb::ContainerButtonClick {
                                    container_id: active_cid,
                                    button_id: (*recipe_network_id - 1) as i32,
                                },
                            ));
                        } else if open_type == 15 && *recipe_network_id > 0 {
                            // Villager/Merchant trade selection (1-based netId -> 0-based trade index).
                            out.to_java.push(JavaOutbound::from_packet(
                                js::SELECT_TRADE,
                                &jsb::SelectTrade {
                                    item: (*recipe_network_id - 1) as i32,
                                },
                            ));
                        } else {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::PLACE_RECIPE,
                                &jsb::PlaceRecipe {
                                    container_id: active_cid,
                                    recipe: *recipe_network_id as i32,
                                    use_max_items: *times_crafted > 1,
                                },
                            ));
                        }
                        handled_any = true;
                    }
                    ItemStackRequestAction::CraftRecipeAuto {
                        recipe_network_id,
                        times_crafted,
                        ..
                    } => {
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLACE_RECIPE,
                            &jsb::PlaceRecipe {
                                container_id: active_cid,
                                recipe: *recipe_network_id as i32,
                                use_max_items: *times_crafted > 1,
                            },
                        ));
                        handled_any = true;
                    }
                    ItemStackRequestAction::CraftRecipeOptional {
                        recipe_network_id,
                        filter_string_index,
                    } => {
                        let open_type = self.encoder.open_container_type();
                        if open_type == 3 && (1..=3).contains(recipe_network_id) {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::CONTAINER_BUTTON_CLICK,
                                &jsb::ContainerButtonClick {
                                    container_id: active_cid,
                                    button_id: (*recipe_network_id - 1) as i32,
                                },
                            ));
                            handled_any = true;
                        } else if open_type == 5
                            && let Ok(idx) = usize::try_from(*filter_string_index)
                            && let Some(name) = req.filter_strings.get(idx)
                        {
                            // Anvil rename via filtered string table -> Java RenameItem.
                            let mut body = Vec::with_capacity(name.len() + 4);
                            VarInt(name.len() as i32).encode(&mut body);
                            body.extend_from_slice(name.as_bytes());
                            out.to_java.push(JavaOutbound {
                                id: js::RENAME_ITEM,
                                body,
                            });
                            handled_any = true;
                        } else if open_type == 15 && *recipe_network_id > 0 {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::SELECT_TRADE,
                                &jsb::SelectTrade {
                                    item: (*recipe_network_id - 1) as i32,
                                },
                            ));
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::CraftGrindstone { .. }
                    | ItemStackRequestAction::CraftLoom { .. } => {
                        // Workstation craft markers accompanying Take/Place from CreatedOutput.
                        handled_any = true;
                    }
                    ItemStackRequestAction::CraftCreative {
                        creative_item_network_id,
                        times_crafted,
                    } => {
                        let maps = BedrockMappings::global();
                        if let Some((nid, cnt, _, _)) =
                            maps.creative_item_by_net_id(*creative_item_network_id)
                            && let Some(jname) = maps.java_item_name_by_bedrock_id(nid)
                            && let Some(item) = Item::from_name(jname)
                        {
                            let count = (cnt as u8).saturating_mul((*times_crafted).max(1)).max(1);
                            pending_creative = Some((item, count));
                            handled_any = true;
                        }
                    }
                    ItemStackRequestAction::BeaconPayment {
                        primary_effect,
                        secondary_effect,
                    } => {
                        let primary = (*primary_effect > 0).then_some(*primary_effect - 1);
                        let secondary = (*secondary_effect > 0).then_some(*secondary_effect - 1);
                        out.to_java.push(JavaOutbound::from_packet(
                            js::SET_BEACON,
                            &jsb::SetBeacon { primary, secondary },
                        ));
                        handled_any = true;
                    }
                    ItemStackRequestAction::Consume { .. }
                    | ItemStackRequestAction::Create { .. }
                    | ItemStackRequestAction::CraftResultsDeprecated { .. } => {
                        // Auxiliary crafting lifecycle markers accompanying CraftRecipe/Take.
                        handled_any = true;
                    }
                    _ => {}
                }
            }

            responses.push(ItemStackResponseEntry {
                status: if handled_any {
                    ItemStackResponseStatus::Ok
                } else {
                    ItemStackResponseStatus::Error
                },
                request_id: req.request_id,
                containers: Vec::new(),
            });
        }

        out.to_bedrock
            .push(self.encoder.codec.encode_item_stack_response(&responses));
    }

    fn translate_move_action(
        &self,
        count: u8,
        source: &StackRequestSlotInfo,
        destination: &StackRequestSlotInfo,
        state_id: i32,
        to_java: &mut Vec<JavaOutbound>,
    ) -> bool {
        let src_kind = self.container_enum(source.container_id);
        let dst_kind = self.container_enum(destination.container_id);
        let src_is_cursor = src_kind == Some(CanonicalContainerEnum::Cursor);
        let dst_is_cursor = dst_kind == Some(CanonicalContainerEnum::Cursor);

        if !src_is_cursor && dst_is_cursor {
            // Take from slot -> cursor.
            if let Some((cid, src_slot)) = self.map_bedrock_slot(source) {
                push_container_click(to_java, cid, state_id, src_slot, 0, 0);
                return true;
            }
            return false;
        }
        if src_is_cursor && !dst_is_cursor {
            // Place from cursor -> slot.
            if let Some((cid, dst_slot)) = self.map_bedrock_slot(destination) {
                let button = if count == 1 { 1 } else { 0 };
                push_container_click(to_java, cid, state_id, dst_slot, button, 0);
                return true;
            }
            return false;
        }
        if !src_is_cursor && !dst_is_cursor {
            // Direct slot -> slot move (e.g. shift-click or crafting output -> inventory).
            let Some((src_cid, src_slot)) = self.map_bedrock_slot(source) else {
                return false;
            };
            let Some((dst_cid, dst_slot)) = self.map_bedrock_slot(destination) else {
                return false;
            };
            if src_cid == dst_cid {
                if matches!(
                    src_kind,
                    Some(
                        CanonicalContainerEnum::CreatedOutput
                            | CanonicalContainerEnum::CraftingOutput
                    )
                ) {
                    // Taking crafted output directly into inventory -> QUICK_MOVE on output slot.
                    push_container_click(to_java, src_cid, state_id, src_slot, 0, 1);
                } else {
                    // Exact slot-to-slot transfer: pick up from src, place into dst.
                    push_container_click(to_java, src_cid, state_id, src_slot, 0, 0);
                    let place_btn = if count == 1 { 1 } else { 0 };
                    push_container_click(to_java, dst_cid, state_id, dst_slot, place_btn, 0);
                }
                return true;
            }
        }
        false
    }

    fn translate_swap_action(
        &self,
        source: &StackRequestSlotInfo,
        destination: &StackRequestSlotInfo,
        state_id: i32,
        to_java: &mut Vec<JavaOutbound>,
    ) -> bool {
        let src_kind = self.container_enum(source.container_id);
        let dst_kind = self.container_enum(destination.container_id);

        if src_kind == Some(CanonicalContainerEnum::Cursor) {
            if let Some((cid, dst_slot)) = self.map_bedrock_slot(destination) {
                push_container_click(to_java, cid, state_id, dst_slot, 0, 0);
                return true;
            }
            return false;
        }
        if dst_kind == Some(CanonicalContainerEnum::Cursor) {
            if let Some((cid, src_slot)) = self.map_bedrock_slot(source) {
                push_container_click(to_java, cid, state_id, src_slot, 0, 0);
                return true;
            }
            return false;
        }
        let Some((src_cid, src_slot)) = self.map_bedrock_slot(source) else {
            return false;
        };
        let Some((dst_cid, dst_slot)) = self.map_bedrock_slot(destination) else {
            return false;
        };
        if src_cid != dst_cid {
            return false;
        }
        // If destination is a hotbar slot (0..=8), use Java SWAP (container_input=2).
        if dst_kind == Some(CanonicalContainerEnum::Hotbar) && destination.slot < 9 {
            push_container_click(
                to_java,
                src_cid,
                state_id,
                src_slot,
                destination.slot as i8,
                2, // SWAP
            );
            return true;
        }
        if src_kind == Some(CanonicalContainerEnum::Hotbar) && source.slot < 9 {
            push_container_click(
                to_java,
                dst_cid,
                state_id,
                dst_slot,
                source.slot as i8,
                2, // SWAP
            );
            return true;
        }
        // General swap via cursor: pick src, swap with dst, put remainder back in src.
        push_container_click(to_java, src_cid, state_id, src_slot, 0, 0);
        push_container_click(to_java, dst_cid, state_id, dst_slot, 0, 0);
        push_container_click(to_java, src_cid, state_id, src_slot, 0, 0);
        true
    }

    /// Map a Bedrock `StackRequestSlotInfo` (`FullContainerName.container_id`, `slot`) into
    /// `(java_container_id, java_slot_num)` for the currently open window (or player inventory `0`).
    ///
    /// Resolves `container_id` via the active [`ProtocolSpec::container_enums`] table so both
    /// `944` (`26.10`) and `2225`/`2259+` (`1.26.66+`/`1.26.70+`) container enum layouts map cleanly.
    fn map_bedrock_slot(&self, info: &StackRequestSlotInfo) -> Option<(i32, i16)> {
        let kind = self.container_enum(info.container_id)?;
        let open_cid = self.encoder.open_container_id().map(i32::from);
        let local_count = self.encoder.open_container_local_count();
        let slot = usize::from(info.slot);

        if let Some(cid) = open_cid {
            match kind {
                // Player hotbar (0..=8) inside an open container menu sits at `local_count + 27..36`.
                CanonicalContainerEnum::Hotbar if slot < 9 => {
                    return Some((cid, (local_count + 27 + slot) as i16));
                }
                // Player main inventory (9..=35 in Bedrock) sits at `local_count + 0..27`.
                CanonicalContainerEnum::Inventory if (9..36).contains(&slot) => {
                    return Some((cid, (local_count + (slot - 9)) as i16));
                }
                // Combined hotbar+inventory (0..=8 hotbar, 9..=35 main).
                CanonicalContainerEnum::HotbarAndInventory if slot < 9 => {
                    return Some((cid, (local_count + 27 + slot) as i16));
                }
                CanonicalContainerEnum::HotbarAndInventory if (9..36).contains(&slot) => {
                    return Some((cid, (local_count + (slot - 9)) as i16));
                }
                // Generic storage containers (Chest/Barrel/Shulker/Hopper/Dispenser/Crafter).
                CanonicalContainerEnum::Container
                | CanonicalContainerEnum::ShulkerBox
                | CanonicalContainerEnum::Barrel
                | CanonicalContainerEnum::Crafter
                    if slot < local_count =>
                {
                    return Some((cid, slot as i16));
                }
                // Workstation local slots mapped to Java menu slot indices:
                // Crafting table 3x3: Bedrock CraftingInput slots 32..=40 -> Java 1..=9; Output -> 0.
                CanonicalContainerEnum::CraftingInput if (32..41).contains(&slot) => {
                    return Some((cid, (slot - 31) as i16));
                }
                CanonicalContainerEnum::CraftingOutput | CanonicalContainerEnum::CreatedOutput => {
                    return Some((cid, 0));
                }
                // Anvil (input=0, material=1, result=2)
                CanonicalContainerEnum::AnvilInput => return Some((cid, 0)),
                CanonicalContainerEnum::AnvilMaterial => return Some((cid, 1)),
                CanonicalContainerEnum::AnvilResult => return Some((cid, 2)),
                // Smithing table (template->0, base->1, addition->2, result->3)
                CanonicalContainerEnum::SmithingTableTemplate => return Some((cid, 0)),
                CanonicalContainerEnum::SmithingTableInput => return Some((cid, 1)),
                CanonicalContainerEnum::SmithingTableMaterial => return Some((cid, 2)),
                CanonicalContainerEnum::SmithingTableResult => return Some((cid, 3)),
                // Beacon payment -> slot 0
                CanonicalContainerEnum::BeaconPayment => return Some((cid, 0)),
                // Brewing stand (ingredient->3, bottle 0..2->0..2, fuel->4)
                CanonicalContainerEnum::BrewingInput => return Some((cid, 3)),
                CanonicalContainerEnum::BrewingResult if slot < 3 => {
                    return Some((cid, slot as i16));
                }
                CanonicalContainerEnum::BrewingFuel => return Some((cid, 4)),
                // Enchanting table (item->0, lapis->1)
                CanonicalContainerEnum::EnchantingInput => return Some((cid, 0)),
                CanonicalContainerEnum::EnchantingMaterial => return Some((cid, 1)),
                // Furnace / BlastFurnace / Smoker (ingredient->0, fuel->1, result->2)
                CanonicalContainerEnum::FurnaceIngredient
                | CanonicalContainerEnum::BlastFurnaceIngredient
                | CanonicalContainerEnum::SmokerIngredient => return Some((cid, 0)),
                CanonicalContainerEnum::FurnaceFuel => return Some((cid, 1)),
                CanonicalContainerEnum::FurnaceResult => return Some((cid, 2)),
                // Horse equip
                CanonicalContainerEnum::HorseEquip if slot < local_count => {
                    return Some((cid, slot as i16));
                }
                // Villager trade (in1->0, in2->1, result->2)
                CanonicalContainerEnum::TradeIngredient1
                | CanonicalContainerEnum::Trade2Ingredient1 => return Some((cid, 0)),
                CanonicalContainerEnum::TradeIngredient2
                | CanonicalContainerEnum::Trade2Ingredient2 => return Some((cid, 1)),
                CanonicalContainerEnum::TradeResult | CanonicalContainerEnum::Trade2Result => {
                    return Some((cid, 2));
                }
                // Loom (banner->0, dye->1, pattern->2, result->3)
                CanonicalContainerEnum::LoomInput => return Some((cid, 0)),
                CanonicalContainerEnum::LoomDye => return Some((cid, 1)),
                CanonicalContainerEnum::LoomMaterial => return Some((cid, 2)),
                CanonicalContainerEnum::LoomResult => return Some((cid, 3)),
                // Grindstone (in1->0, in2->1, result->2)
                CanonicalContainerEnum::GrindstoneInput => return Some((cid, 0)),
                CanonicalContainerEnum::GrindstoneAdditional => return Some((cid, 1)),
                CanonicalContainerEnum::GrindstoneResult => return Some((cid, 2)),
                // Stonecutter (input->0, result->1)
                CanonicalContainerEnum::StonecutterInput => return Some((cid, 0)),
                CanonicalContainerEnum::StonecutterResult => return Some((cid, 1)),
                // Cartography (map->0, additional->1, result->2)
                CanonicalContainerEnum::CartographyInput => return Some((cid, 0)),
                CanonicalContainerEnum::CartographyAdditional => return Some((cid, 1)),
                CanonicalContainerEnum::CartographyResult => return Some((cid, 2)),
                _ => {}
            }
        }

        // Player inventory (Java container_id = 0):
        // 0 = 2x2 craft output, 1..=4 = 2x2 craft input, 5..=8 = armor,
        // 9..=35 = main inventory, 36..=44 = hotbar, 45 = offhand.
        match kind {
            CanonicalContainerEnum::Hotbar if slot < 9 => Some((0, (36 + slot) as i16)),
            CanonicalContainerEnum::Inventory if (9..36).contains(&slot) => Some((0, slot as i16)),
            CanonicalContainerEnum::HotbarAndInventory if slot < 9 => Some((0, (36 + slot) as i16)),
            CanonicalContainerEnum::HotbarAndInventory if (9..36).contains(&slot) => {
                Some((0, slot as i16))
            }
            CanonicalContainerEnum::Armor if slot < 4 => Some((0, (5 + slot) as i16)),
            CanonicalContainerEnum::Offhand => Some((0, 45)),
            // Player 2x2 crafting grid: Bedrock UI slots 28..=31 -> Java 1..=4.
            CanonicalContainerEnum::CraftingInput if (28..32).contains(&slot) => {
                Some((0, (slot - 27) as i16))
            }
            CanonicalContainerEnum::CraftingOutput | CanonicalContainerEnum::CreatedOutput => {
                Some((0, 0))
            }
            _ => None,
        }
    }
}

fn push_container_click(
    out: &mut Vec<JavaOutbound>,
    container_id: i32,
    state_id: i32,
    slot_num: i16,
    button_num: i8,
    container_input: i32,
) {
    out.push(JavaOutbound::from_packet(
        js::CONTAINER_CLICK,
        &jsb::ContainerClick {
            container_id,
            state_id,
            slot_num,
            button_num,
            container_input,
            changed_slots: Vec::new(),
            carried_item: HashedStack::Empty,
        },
    ));
}

/// Skip the Java 26.4 `Heightmaps` prefix in `LevelChunkWithLight.data`, return the raw
/// `chunk_sections` byte slice, and parse the trailing `BlockEntityInfo` list into
/// [`JavaChunkBlockEntity`] entries for initial-chunk Bedrock NBT emission.
fn extract_java_chunk_data(
    chunk_data: &[u8],
    cx: i32,
    cz: i32,
) -> anyhow::Result<(&[u8], Vec<JavaChunkBlockEntity>)> {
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
    let sections = &r[..sections_len];
    r = &r[sections_len..];

    let mut block_entities = Vec::new();
    if !r.is_empty() {
        let be_count = VarInt::decode(&mut r)
            .map_err(|e| anyhow::anyhow!("block_entity count: {e}"))?
            .0
            .clamp(0, 4096) as usize;
        block_entities.reserve(be_count.min(64));
        for _ in 0..be_count {
            let packed_xz = u8::decode(&mut r)
                .map_err(|e| anyhow::anyhow!("block_entity packed_xz: {e}"))?;
            let y = i16::decode(&mut r).map_err(|e| anyhow::anyhow!("block_entity y: {e}"))?;
            let entity_type = VarInt::decode(&mut r)
                .map_err(|e| anyhow::anyhow!("block_entity type: {e}"))?
                .0;
            let tag = mc_protocol::nbt_helpers::read_optional_compound(&mut r)
                .map_err(|e| anyhow::anyhow!("block_entity nbt: {e}"))?
                .unwrap_or_else(Compound::new);
            let local_x = i32::from((packed_xz >> 4) & 0x0F);
            let local_z = i32::from(packed_xz & 0x0F);
            let world_x = cx.saturating_mul(16).saturating_add(local_x);
            let world_z = cz.saturating_mul(16).saturating_add(local_z);
            block_entities.push(JavaChunkBlockEntity {
                pos: BedrockBlockPos::new(world_x, i32::from(y), world_z),
                entity_type,
                tag,
            });
        }
    }

    Ok((sections, block_entities))
}

fn split_sign_lines(text: &str) -> [String; 4] {
    let mut lines = [String::new(), String::new(), String::new(), String::new()];
    for (i, line) in text.split('\n').take(4).enumerate() {
        lines[i] = line.trim_end_matches('\r').to_string();
    }
    lines
}

/// Translate a Bedrock player chat/command string (from `PKT_TEXT` or `2259+` `PKT_CHAT`)
/// into the corresponding Java 26.4 `ChatCommand` or `Chat` serverbound packet.
fn push_java_chat_or_command(out: &mut TranslateOut, msg: String) {
    if let Some(cmd) = msg.strip_prefix('/') {
        if !cmd.is_empty() {
            out.to_java.push(JavaOutbound::from_packet(
                js::CHAT_COMMAND,
                &jsb::ChatCommand {
                    command: cmd.to_string(),
                },
            ));
        }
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
