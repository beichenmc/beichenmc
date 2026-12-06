//! Bidirectional Java 26.3 <-> Bedrock Edition Play-phase packet translator.
//!
//! Pure state machine (`SessionTranslator`) taking decoded/raw Java 26.3 packets and
//! emitting Bedrock [`RawBedrockPacket`]s, and vice versa — making it cleanly unit-testable
//! AND fast in live async sessions.

use mc_data::math::{BlockPos, Vec3};
use mc_data::packets::play::{clientbound as jc, serverbound as js};
use mc_protocol::packets::play_clientbound_ui as jui;
use mc_protocol::packets::play_clientbound_world as jw;
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::{BitSet, BlockHitResult, Instant as McInstant};
use mc_protocol::{Decode, Encode, VarInt};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::auth::BedrockIdentity;
use crate::chunk::translate_java_chunk_to_bedrock;
use crate::config::GeyserConfig;
use crate::mapping::{
    java_dimension_to_bedrock, java_text_to_bedrock_legacy, BedrockMappings, PLAYER_EYE_HEIGHT,
};
use crate::proto::batch::RawBedrockPacket;
use crate::proto::io::{BedrockBlockPos, Vec3f};
use crate::proto::packets::{
    decode_command_request, decode_container_close, decode_inventory_transaction,
    decode_mob_equipment_hotbar, decode_player_action, decode_player_auth_input,
    decode_request_chunk_radius, decode_text, encode_actor_event, encode_add_actor,
    encode_add_player, encode_animate, encode_biome_definition_list, encode_change_dimension,
    encode_chunk_radius_updated, encode_creative_content, encode_disconnect, encode_item_registry,
    encode_level_chunk, encode_mob_equipment, encode_move_actor_absolute, encode_move_player,
    encode_network_chunk_publisher_update, encode_remove_actor, encode_set_difficulty,
    encode_set_player_game_type, encode_set_time, encode_set_title, encode_start_game, encode_text,
    encode_transfer, encode_update_attributes, encode_update_block, input_flags, BedrockAttribute,
    BedrockInventoryTx, BedrockItemStack, BedrockTextType, MoveMode, PlayStatus, StartGameParams,
    PKT_COMMAND_REQUEST, PKT_CONTAINER_CLOSE, PKT_INVENTORY_TRANSACTION, PKT_MOB_EQUIPMENT,
    PKT_PLAYER_ACTION, PKT_PLAYER_AUTH_INPUT, PKT_REQUEST_CHUNK_RADIUS,
    PKT_SET_LOCAL_PLAYER_AS_INITIALIZED, PKT_TEXT,
};
use crate::proto::packets::encode_play_status;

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

#[derive(Debug, Clone)]
struct TrackedEntity {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub is_player: bool,
}

/// Per-connection bidirectional Java 26.3 <-> Bedrock gameplay translator.
pub struct SessionTranslator {
    pub identity: BedrockIdentity,
    pub game_version: String,
    pub show_coordinates: bool,
    pub player_entity_id: i32,
    pub dimension: i32,
    pub section_count: usize,
    pub min_section_y: i8,
    pub pos_x: f64,
    pub pos_y: f64,
    pub pos_z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub sprinting: bool,
    pub sneaking: bool,
    pub tick: u64,
    pub chunk_radius: i32,
    pub started: bool,
    pub action_sequence: i32,
    pub title_fade_in: i32,
    pub title_stay: i32,
    pub title_fade_out: i32,
    entities: FxHashMap<i32, TrackedEntity>,
    player_names: FxHashMap<Uuid, String>,
    player_entity_type_id: i32,
}

impl SessionTranslator {
    pub fn new(identity: BedrockIdentity, cfg: &GeyserConfig) -> Self {
        let player_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player")
                .unwrap_or(149);
        Self {
            identity,
            game_version: cfg.game_version.clone(),
            show_coordinates: cfg.show_coordinates,
            player_entity_id: 1,
            dimension: 0,
            section_count: 24,
            min_section_y: -4,
            pos_x: 0.0,
            pos_y: 64.0,
            pos_z: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            on_ground: true,
            sprinting: false,
            sneaking: false,
            tick: 0,
            chunk_radius: cfg.view_distance.clamp(2, 32),
            started: false,
            action_sequence: 1,
            title_fade_in: 10,
            title_stay: 70,
            title_fade_out: 20,
            entities: FxHashMap::default(),
            player_names: FxHashMap::default(),
            player_entity_type_id,
        }
    }

    fn set_dimension(&mut self, dim_name: &str) {
        self.dimension = java_dimension_to_bedrock(dim_name);
        if self.dimension == 0 {
            self.section_count = 24;
            self.min_section_y = -4;
        } else {
            self.section_count = 16;
            self.min_section_y = 0;
        }
    }

    /// Translate one Java 26.3 Play-phase clientbound packet `(packet_id, body)`.
    pub fn on_java_packet(&mut self, packet_id: i32, body: &[u8]) -> TranslateOut {
        let mut out = TranslateOut::default();
        let mut r = body;
        let maps = BedrockMappings::global();

        match packet_id {
            id if id == jc::LOGIN => {
                let Ok(pkt) = jw::Login::decode(&mut r) else {
                    return out;
                };
                self.player_entity_id = pkt.player_id;
                self.set_dimension(&pkt.common.dimension.to_string());
                self.chunk_radius = pkt.chunk_radius.clamp(2, 32);
                let gm = pkt.common.game_type.0.clamp(0, 3);

                if !self.started {
                    self.started = true;
                    let start_game = encode_start_game(&StartGameParams {
                        entity_unique_id: i64::from(pkt.player_id),
                        entity_runtime_id: pkt.player_id as u64,
                        player_gamemode: gm,
                        player_position: Vec3f::new(
                            self.pos_x as f32,
                            self.pos_y as f32 + PLAYER_EYE_HEIGHT,
                            self.pos_z as f32,
                        ),
                        pitch: self.pitch,
                        yaw: self.yaw,
                        seed: pkt.common.seed as u64,
                        dimension: self.dimension,
                        generator: 1,
                        world_gamemode: gm,
                        difficulty: 2,
                        spawn_pos: BedrockBlockPos::new(0, 64, 0),
                        level_id: "beichen-geyser".to_string(),
                        level_name: "Beichen".to_string(),
                        game_version: self.game_version.clone(),
                        show_coordinates: self.show_coordinates,
                        block_network_ids_hashed: true,
                    });
                    out.to_bedrock.push(start_game);
                    out.to_bedrock.push(encode_biome_definition_list());
                    out.to_bedrock.push(encode_creative_content());
                    out.to_bedrock.push(encode_item_registry(&maps.item_registry));
                    out.to_bedrock
                        .push(encode_chunk_radius_updated(self.chunk_radius));
                    out.to_bedrock.push(encode_network_chunk_publisher_update(
                        BedrockBlockPos::new(self.pos_x as i32, self.pos_y as i32, self.pos_z as i32),
                        (self.chunk_radius as u32) * 16,
                    ));
                    out.to_bedrock.push(encode_play_status(PlayStatus::PlayerSpawn));
                }
            }
            id if id == jc::RESPAWN => {
                let Ok(pkt) = jw::Respawn::decode(&mut r) else {
                    return out;
                };
                self.set_dimension(&pkt.common.dimension.to_string());
                self.entities.clear();
                out.to_bedrock.push(encode_change_dimension(
                    self.dimension,
                    Vec3f::new(
                        self.pos_x as f32,
                        self.pos_y as f32 + PLAYER_EYE_HEIGHT,
                        self.pos_z as f32,
                    ),
                    true,
                ));
                out.to_bedrock
                    .push(encode_set_player_game_type(pkt.common.game_type.0.clamp(0, 3)));
            }
            id if id == jc::PLAYER_POSITION => {
                let Ok(pkt) = jw::PlayerPosition::decode(&mut r) else {
                    return out;
                };
                let rel = pkt.relatives.0;
                self.pos_x = if (rel & 0x01) != 0 {
                    self.pos_x + pkt.change.pos.x
                } else {
                    pkt.change.pos.x
                };
                self.pos_y = if (rel & 0x02) != 0 {
                    self.pos_y + pkt.change.pos.y
                } else {
                    pkt.change.pos.y
                };
                self.pos_z = if (rel & 0x04) != 0 {
                    self.pos_z + pkt.change.pos.z
                } else {
                    pkt.change.pos.z
                };
                self.yaw = if (rel & 0x08) != 0 {
                    self.yaw + pkt.change.y_rot
                } else {
                    pkt.change.y_rot
                };
                self.pitch = if (rel & 0x10) != 0 {
                    self.pitch + pkt.change.x_rot
                } else {
                    pkt.change.x_rot
                };

                // Confirm teleport back to Java immediately.
                out.to_java.push(JavaOutbound::from_packet(
                    js::ACCEPT_TELEPORTATION,
                    &jsb::AcceptTeleportation {
                        id: pkt.teleport_id,
                        x: self.pos_x,
                        y: self.pos_y,
                        z: self.pos_z,
                        y_rot: self.yaw,
                        x_rot: self.pitch,
                    },
                ));

                out.to_bedrock.push(encode_move_player(
                    self.player_entity_id as u64,
                    Vec3f::new(
                        self.pos_x as f32,
                        self.pos_y as f32 + PLAYER_EYE_HEIGHT,
                        self.pos_z as f32,
                    ),
                    self.pitch,
                    self.yaw,
                    self.yaw,
                    MoveMode::Teleport,
                    self.on_ground,
                    self.tick,
                ));
                out.to_bedrock.push(encode_network_chunk_publisher_update(
                    BedrockBlockPos::new(self.pos_x as i32, self.pos_y as i32, self.pos_z as i32),
                    (self.chunk_radius as u32) * 16,
                ));
            }
            id if id == jc::LEVEL_CHUNK_WITH_LIGHT => {
                let (Ok(cx), Ok(cz)) = (i32::decode(&mut r), i32::decode(&mut r)) else {
                    return out;
                };
                if let Ok(sections_bytes) = extract_java_chunk_sections(r)
                    && let Ok(encoded) = translate_java_chunk_to_bedrock(
                        sections_bytes,
                        self.section_count,
                        self.min_section_y,
                    )
                {
                    out.to_bedrock.push(encode_level_chunk(
                        cx,
                        cz,
                        self.dimension,
                        encoded.sub_chunk_count,
                        &encoded.payload,
                    ));
                }
            }
            id if id == jc::CHUNK_BATCH_FINISHED => {
                // Acknowledge Java 1.20.2+ chunk batches so the server keeps streaming chunks!
                out.to_java.push(JavaOutbound::from_packet(
                    js::CHUNK_BATCH_RECEIVED,
                    &jsb::ChunkBatchReceived {
                        desired_chunks_per_tick: 16.0,
                    },
                ));
            }
            id if id == jc::BLOCK_UPDATE => {
                let Ok(pkt) = jw::BlockUpdate::decode(&mut r) else {
                    return out;
                };
                let rid = maps.java_block_state_to_bedrock(i32::from(pkt.state.0));
                out.to_bedrock.push(encode_update_block(
                    BedrockBlockPos::new(pkt.pos.x, pkt.pos.y, pkt.pos.z),
                    rid,
                    3, // Neighbors | Network
                    0,
                ));
            }
            id if id == jc::PLAYER_INFO_UPDATE => {
                if let Ok(pkt) = jw::PlayerInfoUpdate::decode(&mut r) {
                    for entry in pkt.entries {
                        if let Some(profile) = entry.profile {
                            self.player_names.insert(entry.profile_id, profile.name);
                        }
                    }
                }
            }
            id if id == jc::ADD_ENTITY => {
                let Ok(pkt) = jw::AddEntity::decode(&mut r) else {
                    return out;
                };
                let yaw = (pkt.y_rot.0 as f32) * (360.0 / 256.0);
                let pitch = (pkt.x_rot.0 as f32) * (360.0 / 256.0);
                let head_yaw = (pkt.y_head_rot.0 as f32) * (360.0 / 256.0);
                let is_player = pkt.entity_type == self.player_entity_type_id;
                self.entities.insert(
                    pkt.id,
                    TrackedEntity {
                        x: pkt.x,
                        y: pkt.y,
                        z: pkt.z,
                        yaw,
                        pitch,
                        is_player,
                    },
                );
                let pos = Vec3f::new(pkt.x as f32, pkt.y as f32, pkt.z as f32);
                let vel = Vec3f::new(
                    pkt.movement.x as f32,
                    pkt.movement.y as f32,
                    pkt.movement.z as f32,
                );
                if is_player {
                    let name = self
                        .player_names
                        .get(&pkt.uuid)
                        .cloned()
                        .unwrap_or_else(|| "Player".to_string());
                    out.to_bedrock.push(encode_add_player(
                        pkt.uuid,
                        &name,
                        pkt.id as u64,
                        pos,
                        vel,
                        pitch,
                        yaw,
                        head_yaw,
                        &BedrockItemStack::air(),
                    ));
                } else {
                    let bedrock_type = maps.java_entity_to_bedrock(pkt.entity_type);
                    out.to_bedrock.push(encode_add_actor(
                        i64::from(pkt.id),
                        pkt.id as u64,
                        bedrock_type,
                        pos,
                        vel,
                        pitch,
                        yaw,
                        head_yaw,
                    ));
                }
            }
            id if id == jc::MOVE_ENTITY_POS => {
                if let Ok(pkt) = jw::MoveEntityPos::decode(&mut r)
                    && let Some(ent) = self.entities.get_mut(&pkt.entity_id)
                {
                    let (dx, dy, dz) = vec_delta_sum(&pkt.delta);
                    ent.x += f64::from(dx) / 4096.0;
                    ent.y += f64::from(dy) / 4096.0;
                    ent.z += f64::from(dz) / 4096.0;
                    let y_off = if ent.is_player { PLAYER_EYE_HEIGHT } else { 0.0 };
                    out.to_bedrock.push(encode_move_actor_absolute(
                        pkt.entity_id as u64,
                        Vec3f::new(ent.x as f32, ent.y as f32 + y_off, ent.z as f32),
                        ent.pitch,
                        ent.yaw,
                        ent.yaw,
                        pkt.on_ground,
                        false,
                    ));
                }
            }
            id if id == jc::MOVE_ENTITY_POS_ROT => {
                if let Ok(pkt) = jw::MoveEntityPosRot::decode(&mut r)
                    && let Some(ent) = self.entities.get_mut(&pkt.entity_id)
                {
                    let (dx, dy, dz) = vec_delta_sum(&pkt.delta);
                    ent.x += f64::from(dx) / 4096.0;
                    ent.y += f64::from(dy) / 4096.0;
                    ent.z += f64::from(dz) / 4096.0;
                    ent.yaw = (pkt.y_rot.0 as f32) * (360.0 / 256.0);
                    ent.pitch = (pkt.x_rot.0 as f32) * (360.0 / 256.0);
                    let y_off = if ent.is_player { PLAYER_EYE_HEIGHT } else { 0.0 };
                    out.to_bedrock.push(encode_move_actor_absolute(
                        pkt.entity_id as u64,
                        Vec3f::new(ent.x as f32, ent.y as f32 + y_off, ent.z as f32),
                        ent.pitch,
                        ent.yaw,
                        ent.yaw,
                        pkt.on_ground,
                        false,
                    ));
                }
            }
            id if id == jc::TELEPORT_ENTITY => {
                if let Ok(pkt) = jw::TeleportEntity::decode(&mut r)
                    && let Some(ent) = self.entities.get_mut(&pkt.id)
                {
                    ent.x = pkt.change.pos.x;
                    ent.y = pkt.change.pos.y;
                    ent.z = pkt.change.pos.z;
                    ent.yaw = pkt.change.y_rot;
                    ent.pitch = pkt.change.x_rot;
                    let y_off = if ent.is_player { PLAYER_EYE_HEIGHT } else { 0.0 };
                    out.to_bedrock.push(encode_move_actor_absolute(
                        pkt.id as u64,
                        Vec3f::new(ent.x as f32, ent.y as f32 + y_off, ent.z as f32),
                        ent.pitch,
                        ent.yaw,
                        ent.yaw,
                        pkt.on_ground,
                        true,
                    ));
                }
            }
            id if id == jc::REMOVE_ENTITIES => {
                if let Ok(pkt) = jw::RemoveEntities::decode(&mut r) {
                    for eid in pkt.entity_ids {
                        self.entities.remove(&eid);
                        out.to_bedrock.push(encode_remove_actor(i64::from(eid)));
                    }
                }
            }
            id if id == jc::HURT_ANIMATION => {
                if let Ok(eid) = VarInt::decode(&mut r) {
                    out.to_bedrock
                        .push(encode_actor_event(eid.0 as u64, 2, 0)); // HurtAnimation
                }
            }
            id if id == jc::SWING_ANIMATION => {
                if let Ok(pkt) = jw::SwingAnimation::decode(&mut r) {
                    out.to_bedrock
                        .push(encode_animate(1, pkt.entity_id as u64)); // SwingArm
                }
            }
            id if id == jc::SET_HEALTH => {
                if let Ok(pkt) = jw::SetHealth::decode(&mut r) {
                    let attrs = vec![
                        BedrockAttribute {
                            name: "minecraft:health".to_string(),
                            min: 0.0,
                            max: 20.0,
                            value: pkt.health.clamp(0.0, 20.0),
                            default_value: 20.0,
                        },
                        BedrockAttribute {
                            name: "minecraft:player.hunger".to_string(),
                            min: 0.0,
                            max: 20.0,
                            value: (pkt.food as f32).clamp(0.0, 20.0),
                            default_value: 20.0,
                        },
                        BedrockAttribute {
                            name: "minecraft:player.saturation".to_string(),
                            min: 0.0,
                            max: 20.0,
                            value: pkt.saturation.clamp(0.0, 20.0),
                            default_value: 5.0,
                        },
                    ];
                    out.to_bedrock.push(encode_update_attributes(
                        self.player_entity_id as u64,
                        &attrs,
                        self.tick,
                    ));
                }
            }
            id if id == jc::SET_HELD_SLOT => {
                if let Ok(pkt) = jw::SetHeldSlot::decode(&mut r) {
                    let slot = (pkt.slot.clamp(0, 8)) as u8;
                    out.to_bedrock.push(encode_mob_equipment(
                        self.player_entity_id as u64,
                        &BedrockItemStack::air(),
                        slot,
                        slot,
                    ));
                }
            }
            id if id == jc::SET_TIME => {
                if let Ok(pkt) = jw::SetTime::decode(&mut r) {
                    out.to_bedrock.push(encode_set_time(pkt.game_time as i32));
                }
            }
            id if id == jc::CHANGE_DIFFICULTY => {
                if let Ok(diff) = u8::decode(&mut r) {
                    out.to_bedrock.push(encode_set_difficulty(u32::from(diff)));
                }
            }
            id if id == jc::GAME_EVENT => {
                if let Ok(pkt) = jw::GameEvent::decode(&mut r)
                    && pkt.event == 3
                {
                    // ChangeGameMode
                    out.to_bedrock
                        .push(encode_set_player_game_type((pkt.param as i32).clamp(0, 3)));
                }
            }
            id if id == jc::SYSTEM_CHAT => {
                if let Ok(pkt) = jui::SystemChat::decode(&mut r) {
                    let msg = java_text_to_bedrock_legacy(&pkt.content);
                    let ty = if pkt.overlay {
                        BedrockTextType::JukeboxPopup
                    } else {
                        BedrockTextType::System
                    };
                    out.to_bedrock.push(encode_text(ty, "", &msg));
                }
            }
            id if id == jc::SET_ACTION_BAR_TEXT => {
                if let Ok(pkt) = jui::SetActionBarText::decode(&mut r) {
                    let msg = java_text_to_bedrock_legacy(&pkt.text);
                    out.to_bedrock
                        .push(encode_text(BedrockTextType::JukeboxPopup, "", &msg));
                }
            }
            id if id == jc::SET_TITLE_TEXT => {
                if let Ok(pkt) = jui::SetTitleText::decode(&mut r) {
                    let msg = java_text_to_bedrock_legacy(&pkt.text);
                    out.to_bedrock.push(encode_set_title(
                        2,
                        &msg,
                        self.title_fade_in,
                        self.title_stay,
                        self.title_fade_out,
                    ));
                }
            }
            id if id == jc::SET_SUBTITLE_TEXT => {
                if let Ok(pkt) = jui::SetSubtitleText::decode(&mut r) {
                    let msg = java_text_to_bedrock_legacy(&pkt.text);
                    out.to_bedrock.push(encode_set_title(
                        3,
                        &msg,
                        self.title_fade_in,
                        self.title_stay,
                        self.title_fade_out,
                    ));
                }
            }
            id if id == jc::SET_TITLES_ANIMATION => {
                if let Ok(pkt) = jui::SetTitlesAnimation::decode(&mut r) {
                    self.title_fade_in = pkt.fade_in;
                    self.title_stay = pkt.stay;
                    self.title_fade_out = pkt.fade_out;
                    out.to_bedrock.push(encode_set_title(
                        5,
                        "",
                        pkt.fade_in,
                        pkt.stay,
                        pkt.fade_out,
                    ));
                }
            }
            id if id == jc::CLEAR_TITLES => {
                if let Ok(pkt) = jui::ClearTitles::decode(&mut r) {
                    let ty = if pkt.reset_times { 1 } else { 0 };
                    out.to_bedrock.push(encode_set_title(ty, "", 0, 0, 0));
                }
            }
            id if id == jc::KEEP_ALIVE => {
                if let Ok(pkt) = jw::KeepAlive::decode(&mut r) {
                    out.to_java.push(JavaOutbound::from_packet(
                        js::KEEP_ALIVE,
                        &jsb::KeepAlive { id: pkt.id },
                    ));
                }
            }
            id if id == jc::PING => {
                if let Ok(pkt) = jw::Ping::decode(&mut r) {
                    out.to_java.push(JavaOutbound::from_packet(
                        js::PONG,
                        &jsb::Pong { id: pkt.id },
                    ));
                }
            }
            id if id == jc::TRANSFER => {
                if let Ok(pkt) = jui::Transfer::decode(&mut r) {
                    out.to_bedrock
                        .push(encode_transfer(&pkt.host, pkt.port as u16));
                }
            }
            id if id == jc::DISCONNECT => {
                let reason = jw::Disconnect::decode(&mut r)
                    .map(|p| java_text_to_bedrock_legacy(&p.reason))
                    .unwrap_or_else(|_| "Disconnected".to_string());
                out.to_bedrock.push(encode_disconnect(&reason));
                out.disconnect_reason = Some(reason);
            }
            _ => {}
        }

        out
    }

    /// Translate one Bedrock Play-phase clientbound packet (from client -> Java server).
    pub fn on_bedrock_packet(&mut self, pkt: &RawBedrockPacket) -> TranslateOut {
        let mut out = TranslateOut::default();

        match pkt.id {
            PKT_PLAYER_AUTH_INPUT => {
                if let Ok(inp) = decode_player_auth_input(&pkt.body) {
                    self.tick = inp.tick;
                    self.pos_x = f64::from(inp.position.x);
                    self.pos_y = f64::from(inp.position.y - PLAYER_EYE_HEIGHT);
                    self.pos_z = f64::from(inp.position.z);
                    self.yaw = inp.yaw;
                    self.pitch = inp.pitch;

                    out.to_java.push(JavaOutbound::from_packet(
                        js::MOVE_PLAYER_POS_ROT,
                        &jsb::MovePlayerPosRot {
                            x: self.pos_x,
                            y: self.pos_y,
                            z: self.pos_z,
                            y_rot: self.yaw,
                            x_rot: self.pitch,
                            on_ground: self.on_ground,
                            horizontal_collision: false,
                        },
                    ));

                    // Sprint transitions
                    let want_sprint = (inp.input_flags & input_flags::START_SPRINTING) != 0
                        || ((inp.input_flags & input_flags::SPRINTING) != 0
                            && (inp.input_flags & input_flags::STOP_SPRINTING) == 0);
                    if want_sprint != self.sprinting {
                        self.sprinting = want_sprint;
                        out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.player_entity_id,
                                action: if want_sprint { 1 } else { 2 }, // START/STOP_SPRINTING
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
                if let Ok((_ty, _src, msg)) = decode_text(&pkt.body) {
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
                    self.chunk_radius = req.clamp(2, 32);
                    out.to_bedrock
                        .push(encode_chunk_radius_updated(self.chunk_radius));
                }
            }
            PKT_MOB_EQUIPMENT => {
                if let Ok(slot) = decode_mob_equipment_hotbar(&pkt.body) {
                    out.to_java.push(JavaOutbound::from_packet(
                        js::SET_CARRIED_ITEM,
                        &jsb::SetCarriedItem {
                            slot: i16::from(slot.min(8)),
                        },
                    ));
                }
            }
            PKT_PLAYER_ACTION => {
                if let Ok((_rid, action, pos, face)) = decode_player_action(&pkt.body) {
                    self.action_sequence = self.action_sequence.wrapping_add(1);
                    let seq = self.action_sequence;
                    let bp = BlockPos::new(pos.x, pos.y, pos.z);
                    let dir = (face.clamp(0, 5)) as u8;
                    match action {
                        0 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 0, // START_DESTROY_BLOCK
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        1 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 2, // ABORT_DESTROY_BLOCK (26.3 ordinal)
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        2 | 13 | 36 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_ACTION,
                            &jsb::PlayerAction {
                                action: 3, // STOP_DESTROY_BLOCK (26.3 ordinal)
                                pos: bp,
                                direction: dir,
                                sequence: seq,
                            },
                        )),
                        7 => out.to_java.push(JavaOutbound::from_packet(
                            js::CLIENT_COMMAND,
                            &jsb::ClientCommand { action: 0 }, // PERFORM_RESPAWN
                        )),
                        9 | 10 => out.to_java.push(JavaOutbound::from_packet(
                            js::PLAYER_COMMAND,
                            &jsb::PlayerCommand {
                                id: self.player_entity_id,
                                action: if action == 9 { 1 } else { 2 },
                                data: 0,
                            },
                        )),
                        _ => {}
                    }
                }
            }
            PKT_INVENTORY_TRANSACTION => {
                if let Ok(tx) = decode_inventory_transaction(&pkt.body) {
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
                                // ClickBlock -> UseItemOn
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
                                // ClickAir -> UseItem
                                out.to_java.push(JavaOutbound::from_packet(
                                    js::USE_ITEM,
                                    &jsb::UseItem {
                                        hand: 0,
                                        sequence: seq,
                                        y_rot: self.yaw,
                                        x_rot: self.pitch,
                                    },
                                ));
                            }
                        }
                        BedrockInventoryTx::ItemRelease { .. } => {
                            out.to_java.push(JavaOutbound::from_packet(
                                js::PLAYER_ACTION,
                                &jsb::PlayerAction {
                                    action: 6, // RELEASE_USE_ITEM (26.3 ordinal)
                                    pos: BlockPos::new(0, 0, 0),
                                    direction: 0,
                                    sequence: seq,
                                },
                            ));
                        }
                        BedrockInventoryTx::Normal => {}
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
    // Java 26.3 (`1.21.5+`): Heightmaps = `VarInt count`, each `(VarInt type, VarInt long_count, i64[long_count])`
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

fn vec_delta_sum(d: &jw::VecDelta) -> (i32, i32, i32) {
    match d {
        jw::VecDelta::Linear { xa, ya, za } => (i32::from(*xa), i32::from(*ya), i32::from(*za)),
        jw::VecDelta::Stepped(steps) => steps.iter().fold((0, 0, 0), |(x, y, z), st| {
            (x + i32::from(st.xa), y + i32::from(st.ya), z + i32::from(st.za))
        }),
    }
}
