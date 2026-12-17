//! Complete stateful Java 26.3 -> Bedrock Edition (`BedrockCodec` for `2225` & `944`)
//! gameplay packet encoder (`JavaToBedrockEncoder`), reusable by BOTH standalone `beichenmc`
//! and `beichenmc-proxy` / `beichen-geyser`.

pub mod recipes;
pub mod tables;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_data::packets::play::{clientbound as jc, serverbound as js};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::{
    comp as item_comp, ArmorTrim, DataComponent, DataComponentPatch, EquipmentSlot,
    FireworkExplosion, ItemStack, Slot, SoundEvent, DYE_FIREWORK_COLOR,
};
use mc_protocol::metadata::{decode_packed as decode_entity_metadata, EntityDataValue};
use mc_protocol::packets::map_item::MapItemData;
use mc_protocol::packets::play_clientbound_ui as jui;
use mc_protocol::packets::play_clientbound_world as jw;
use mc_protocol::packets::play_serverbound as jsb;
use mc_protocol::text::{Text, TextContent};
use mc_protocol::{Angle, Decode, Encode, LpVec3, VarInt, VarLong};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::auth::{BedrockIdentity, BedrockSkin};
use crate::mapping::{
    bedrock_item_color_meta, java_dimension_to_bedrock, java_text_to_bedrock_legacy,
    BedrockMappings, PLAYER_EYE_HEIGHT,
};
use crate::proto::batch::RawBedrockPacket;
use crate::proto::codec::{BedrockCodec, BedrockProtocolVersion, PROTOCOL_2225};
use crate::proto::io::{BedrockBlockPos, BedrockWriter, Vec2f, Vec3f};
use crate::proto::nbt::{bedrock_block_state_hash, write_disk_nbt_compound};
use crate::proto::packets::{
    actor_data_key, actor_flags, actor_flags_ext, build_lodestone_tracking_nbt,
    encode_available_actor_identifiers, encode_change_dimension, encode_chunk_radius_updated,
    encode_container_close, encode_container_set_data, encode_correct_player_move_prediction,
    encode_jigsaw_structure_data_empty, encode_level_event, encode_mob_effect,
    encode_modal_form_request, encode_move_actor_absolute,
    encode_network_chunk_publisher_update, encode_play_status, encode_player_hotbar,
    encode_remove_actor, encode_remove_objective, encode_respawn, encode_set_actor_motion,
    encode_set_difficulty, encode_set_display_objective, encode_set_entity_link,
    encode_set_player_game_type, encode_set_time, encode_set_title, encode_take_item_actor,
    encode_update_abilities, encode_update_attributes, encode_update_player_game_type,
    encode_update_trade, encode_voxel_shapes_empty, AbilityLayer, ActorDataValue,
    AvailableCommandEntry, BedrockAttribute, BedrockItemStack, BedrockMapDecoration,
    BedrockMapItemData, BedrockMapTrackedObject, BedrockTextType,
    CorrectPlayerMovePredictionPacket, ItemStackResponseEntry, MoveMode, PlayStatus,
    PlayerListAddEntry, ScoreEntry, SetActorDataPacket, StartGameParams, SubChunkBlockEntry,
    PKT_BOSS_EVENT, PKT_LEVEL_CHUNK, PKT_SUB_CHUNK,
    POS_TRACK_BROADCAST_NOT_FOUND, POS_TRACK_BROADCAST_UPDATE,
};

/// Bedrock `BlockEvent` packet ID (`0x1A`).
const PKT_BLOCK_EVENT: u32 = 0x1A;
/// Bedrock `OpenSign` packet ID (`0x12F`).
const PKT_OPEN_SIGN: u32 = 0x12F;
/// Bedrock `actor_flags` bit `58` (`EntityDataFlagSpinAttack`).
const ACTOR_FLAG_SPIN_ATTACK: u64 = 1 << 58;

/// Default Bedrock `SetActorData` flags for living entities / players so they obey gravity,
/// collide with blocks, and don't show the underwater air-bubbles HUD on dry land.
const DEFAULT_LIVING_FLAGS: u64 =
    actor_flags::BREATHING | actor_flags::HAS_COLLISION | actor_flags::HAS_GRAVITY;

/// Native Bedrock outbound events (from `beichen-server` / `beichen-net`) that bypass Java packet translation.
#[derive(Debug, Clone)]
pub enum BedrockNativeOut {
    CorrectMovement {
        pos: [f32; 3],
        delta: [f32; 3],
        on_ground: bool,
        tick: u64,
    },
    ItemStackResponse(Vec<ItemStackResponseEntry>),
    ModalFormRequest {
        form_id: u32,
        form_json: String,
    },
    BorderParticles {
        points: Vec<[f32; 3]>,
        warning_text: Option<String>,
    },
    ActionBar {
        text: String,
    },
    ChunkRadiusUpdated {
        radius: i32,
    },
    PublisherUpdate {
        center_x: i32,
        center_y: i32,
        center_z: i32,
        radius_blocks: u32,
    },
    LevelChunkRaw(Vec<u8>),
    SubChunkRaw(Vec<u8>),
    LevelEvent {
        event_id: i32,
        pos: [f32; 3],
        data: i32,
    },
    InventorySlotRaw {
        window_id: u8,
        slot: u32,
        item: BedrockItemStack,
    },
    Disconnect {
        reason: String,
    },
}

/// Output of translating a single Java 26.4 clientbound packet.
#[derive(Debug, Default)]
pub struct JavaToBedrockOut {
    pub to_bedrock: Vec<RawBedrockPacket>,
    /// Optional Java serverbound ack packets `(packet_id, body)` (e.g. `AcceptTeleportation`,
    /// `KeepAlive`, `Pong`, `ChunkBatchReceived`) used by proxy sessions.
    pub java_acks: Vec<(i32, Vec<u8>)>,
    /// Off-tick Mojang skin URLs `(player_uuid, skin_url, slim, cape_url)` to fetch asynchronously
    /// and deliver back via [`JavaToBedrockEncoder::encode_skin_refresh`].
    pub pending_skin_fetches: Vec<(Uuid, String, bool, Option<String>)>,
    /// Emitted `(window_id, slot, stack_network_id)` tuples from `InventoryContent` / `InventorySlot`
    /// so the tick-thread `ItemStackRequest` latency grace ring tracks exact ID rotations.
    pub emitted_slot_ids: Vec<(u32, u32, i32)>,
    pub disconnect_reason: Option<String>,
}

#[derive(Debug, Clone)]
struct TrackedEntity {
    entity_type: i32,
    x: f64,
    y: f64,
    z: f64,
    vx: f32,
    vy: f32,
    vz: f32,
    yaw: f32,
    pitch: f32,
    head_yaw: f32,
    is_player: bool,
    is_item: bool,
    is_creeper: bool,
    is_text_display: bool,
    creeper_primed: bool,
    item_spawned: bool,
    main_hand_is_shield: bool,
    off_hand_is_shield: bool,
    armor: [BedrockItemStack; 5], // head, chest, legs, feet, body
}

#[derive(Debug, Clone)]
struct CachedItemFrame {
    pos: BedrockBlockPos,
    facing: u8, // Java AddEntity.data (0=Down,1=Up,2=North,3=South,4=West,5=East)
    glow: bool,
    item: Option<BedrockItemStack>,
    item_nbt: Option<Compound>,
    has_map: bool,
    rotation: i32,
}

#[derive(Debug, Clone)]
struct TrackedPlayerInfo {
    name: String,
    skin: BedrockSkin,
    list_sent: bool,
}

#[derive(Debug, Clone)]
struct TrackedObjective {
    display_name: String,
    /// owner -> (scoreboard_id, score, custom_name)
    scores: FxHashMap<String, (i64, i32, String)>,
}

#[derive(Debug, Clone)]
struct TrackedBossBar {
    bid: i64,
    title: String,
    progress: f32,
    color: u8,
    overlay: u8,
}

#[derive(Debug, Clone, Copy)]
struct PendingDimChange {
    new_dim: i32,
    is_death_respawn: bool,
}

#[derive(Debug, Clone, Copy)]
struct AwaitingDimChangeAck {
    dest_eye_pos: Vec3f,
    is_death_respawn: bool,
}

/// Stateful Java 26.3 -> Bedrock (`2225` / `944`) protocol encoder.
pub struct JavaToBedrockEncoder {
    pub identity: BedrockIdentity,
    pub codec: BedrockCodec,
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
    pub tick: u64,
    pub chunk_radius: i32,
    pub started: bool,
    pending_respawn: bool,
    pending_dim_change: Option<PendingDimChange>,
    awaiting_dim_change_ack: Option<AwaitingDimChangeAck>,
    pub title_fade_in: i32,
    pub title_stay: i32,
    pub title_fade_out: i32,
    player_entity_type_id: i32,
    item_entity_type_id: i32,
    creeper_entity_type_id: i32,
    sheep_entity_type_id: i32,
    item_frame_entity_type_id: i32,
    glow_item_frame_entity_type_id: i32,
    text_display_entity_type_id: i32,
    current_health: f32,
    max_health: f32,
    absorption: f32,
    max_absorption: f32,
    local_selected_slot: u8,
    local_hotbar_is_shield: [bool; 9],
    local_off_hand_is_shield: bool,
    local_crossbow_charged: [bool; 9],
    local_offhand_crossbow_charged: bool,
    entities: FxHashMap<i32, TrackedEntity>,
    players: FxHashMap<Uuid, TrackedPlayerInfo>,
    objectives: FxHashMap<String, TrackedObjective>,
    displayed_objectives: FxHashMap<&'static str, String>,
    next_score_id: i64,
    boss_bars: FxHashMap<Uuid, TrackedBossBar>,
    next_boss_id: i64,
    last_interacted_block: Option<BedrockBlockPos>,
    open_container_id: Option<u8>,
    open_container_type: u8,
    open_container_local_count: usize,
    open_container_menu_type: i32,
    open_container_entity_id: i64,
    last_container_state_id: i32,
    override_opened_window: Option<u8>,
    beacon_levels: i32,
    beacon_primary: i32,
    beacon_secondary: i32,
    crafter_disabled_mask: u16,
    /// Tracks active passengers per vehicle for clean unlink on empty `SetPassengers`.
    vehicle_passengers: FxHashMap<i32, Vec<i32>>,
    /// Tracks persisted Bedrock entity flag bits (key 0) per entity ID so partial Java
    /// `SetEntityData` updates never wipe `BREATHING`, `HAS_COLLISION`, or `HAS_GRAVITY`.
    entity_flags: FxHashMap<i32, u64>,
    /// Tracks persisted Bedrock extended entity flag bits (key 92, e.g. `BLOCKING`) per entity ID.
    entity_flags_ext: FxHashMap<i32, u64>,
    /// Last tick a hurt flash was emitted per entity ID (deduplicates `DamageEvent` + `HurtAnimation`).
    last_hurt_tick: FxHashMap<i32, u64>,
    /// Block coordinates currently waterlogged on Layer 1 so dry placements avoid redundant Layer-1
    /// traffic while breaking or un-waterlogging always clears phantom Layer-1 water.
    waterlogged_blocks: FxHashSet<BedrockBlockPos>,
    /// Lodestone compass tracking database keyed by `(bedrock_dim, [x, y, z]) -> tracking_id`.
    lodestone_tracks: FxHashMap<(i32, [i32; 3]), i32>,
    /// Reverse lookup `tracking_id -> (bedrock_dim, Option<[x, y, z]>)` for `PositionTrackingDBClientRequest`.
    lodestone_by_id: FxHashMap<i32, (i32, Option<[i32; 3]>)>,
    next_lodestone_id: i32,
    /// Java `ItemFrame` / `GlowItemFrame` entities projected as Bedrock frame blocks + block entities.
    item_frame_cache: FxHashMap<i32, CachedItemFrame>,
    /// Reverse spatial index `frame block pos -> Java entity ID` for Bedrock click/punch interception.
    item_frame_by_pos: FxHashMap<BedrockBlockPos, i32>,
    /// Cross-chunk double-chest pairing backlog: `expected_neighbor_pos -> (waiting_half_pos, waiting_is_left)`.
    pending_half_chests: FxHashMap<BedrockBlockPos, (BedrockBlockPos, bool)>,
    /// Chest block positions already observed on the client (for deterministic double-chest linking).
    known_chests: FxHashSet<BedrockBlockPos>,
    /// Synced overworld day-cycle clock state so periodic empty-clock `SetTime` keepalives
    /// advance smoothly from `last_clock_ticks` instead of overwriting Bedrock's sky with `game_time`.
    has_clock_sync: bool,
    last_clock_ticks: i64,
    last_clock_game_time: i64,
    clock_rate: f32,
}

impl JavaToBedrockEncoder {
    pub fn new(
        identity: BedrockIdentity,
        protocol_version: i32,
        game_version: String,
        view_distance: i32,
        show_coordinates: bool,
    ) -> Self {
        let codec = BedrockCodec::for_protocol(protocol_version)
            .unwrap_or_else(|| BedrockCodec::new(BedrockProtocolVersion::V2225(PROTOCOL_2225)));
        let player_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player")
                .unwrap_or(149);
        let item_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:item").unwrap_or(65);
        let creeper_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:creeper")
                .unwrap_or(28);
        let sheep_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:sheep")
                .unwrap_or(106);
        let item_frame_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:item_frame")
                .unwrap_or(-1);
        let glow_item_frame_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:glow_item_frame")
                .unwrap_or(-1);
        let text_display_entity_type_id =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:text_display")
                .unwrap_or(-1);
        Self {
            identity,
            codec,
            game_version,
            show_coordinates,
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
            tick: 0,
            chunk_radius: view_distance.clamp(2, 32),
            started: false,
            pending_respawn: false,
            pending_dim_change: None,
            awaiting_dim_change_ack: None,
            title_fade_in: 10,
            title_stay: 70,
            title_fade_out: 20,
            player_entity_type_id,
            item_entity_type_id,
            creeper_entity_type_id,
            sheep_entity_type_id,
            item_frame_entity_type_id,
            glow_item_frame_entity_type_id,
            text_display_entity_type_id,
            current_health: 20.0,
            max_health: 20.0,
            absorption: 0.0,
            max_absorption: 16.0,
            local_selected_slot: 0,
            local_hotbar_is_shield: [false; 9],
            local_off_hand_is_shield: false,
            local_crossbow_charged: [false; 9],
            local_offhand_crossbow_charged: false,
            entities: FxHashMap::default(),
            players: FxHashMap::default(),
            objectives: FxHashMap::default(),
            displayed_objectives: FxHashMap::default(),
            next_score_id: 1,
            boss_bars: FxHashMap::default(),
            next_boss_id: 1_000_000,
            last_interacted_block: None,
            open_container_id: None,
            open_container_type: 0,
            open_container_local_count: 0,
            open_container_menu_type: -1,
            open_container_entity_id: -1,
            last_container_state_id: 0,
            override_opened_window: None,
            beacon_levels: 0,
            beacon_primary: 0,
            beacon_secondary: 0,
            crafter_disabled_mask: 0,
            vehicle_passengers: FxHashMap::default(),
            entity_flags: FxHashMap::default(),
            entity_flags_ext: FxHashMap::default(),
            last_hurt_tick: FxHashMap::default(),
            waterlogged_blocks: FxHashSet::default(),
            lodestone_tracks: FxHashMap::default(),
            lodestone_by_id: FxHashMap::default(),
            next_lodestone_id: 1,
            item_frame_cache: FxHashMap::default(),
            item_frame_by_pos: FxHashMap::default(),
            pending_half_chests: FxHashMap::default(),
            known_chests: FxHashSet::default(),
            has_clock_sync: false,
            last_clock_ticks: 0,
            last_clock_game_time: 0,
            clock_rate: 1.0,
        }
    }

    /// Convert a Java [`Slot`] into a Bedrock [`BedrockItemStack`], allocating or reusing
    /// real lodestone compass tracking handles in this encoder's position-tracking table.
    pub fn java_slot_to_bedrock_with_encoder(
        &mut self,
        slot: &Slot,
        maps: &BedrockMappings,
    ) -> BedrockItemStack {
        let mut alloc = LodestoneTrackAlloc {
            tracks: &mut self.lodestone_tracks,
            by_id: &mut self.lodestone_by_id,
            next_id: &mut self.next_lodestone_id,
        };
        java_slot_to_bedrock_inner(slot, maps, Some(&mut alloc))
    }

    /// Respond to a Bedrock `PositionTrackingDBClientRequest` (`154`) with a
    /// `PositionTrackingDBServerBroadcast` (`153`) (`Update` if tracked with a valid
    /// coordinate, else `NotFound`).
    pub fn handle_position_tracking_request(&self, tracking_id: i32) -> RawBedrockPacket {
        match self.lodestone_by_id.get(&tracking_id) {
            Some(&(dim, Some(pos))) => {
                let nbt = build_lodestone_tracking_nbt(tracking_id, dim, Some(pos));
                self.codec.encode_position_tracking_db_broadcast(
                    POS_TRACK_BROADCAST_UPDATE,
                    tracking_id,
                    &nbt,
                )
            }
            Some(&(dim, None)) => {
                let nbt = build_lodestone_tracking_nbt(tracking_id, dim, None);
                self.codec.encode_position_tracking_db_broadcast(
                    POS_TRACK_BROADCAST_NOT_FOUND,
                    tracking_id,
                    &nbt,
                )
            }
            None => {
                let nbt = build_lodestone_tracking_nbt(tracking_id, self.dimension, None);
                self.codec.encode_position_tracking_db_broadcast(
                    POS_TRACK_BROADCAST_NOT_FOUND,
                    tracking_id,
                    &nbt,
                )
            }
        }
    }

    /// Look up the Java entity ID of a cached `ItemFrame` / `GlowItemFrame` projected onto
    /// `pos`, so Bedrock right-click/punch interactions on the frame block can be routed back
    /// into Java `INTERACT` / `ATTACK`.
    pub fn item_frame_at(&self, pos: BedrockBlockPos) -> Option<i32> {
        self.item_frame_by_pos.get(&pos).copied()
    }

    /// Encode the PS5-safe vanilla `TrimData` (`302`) packet to send during client join.
    pub fn encode_join_trim_data(&self) -> RawBedrockPacket {
        self.codec
            .encode_trim_data(tables::VANILLA_TRIM_PATTERNS, tables::VANILLA_TRIM_MATERIALS)
    }

    /// Synchronize the local player's latest pose & client tick from inbound `PlayerAuthInput`.
    /// `y` is Bedrock eye-level Y (converted internally to Java feet Y).
    #[allow(clippy::too_many_arguments)]
    pub fn sync_client_pose(
        &mut self,
        x: f32,
        y: f32,
        z: f32,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
        tick: u64,
    ) {
        self.pos_x = f64::from(x);
        self.pos_y = f64::from(y - PLAYER_EYE_HEIGHT);
        self.pos_z = f64::from(z);
        self.yaw = yaw;
        self.pitch = pitch;
        self.on_ground = on_ground;
        self.tick = tick;
    }

    /// Update a tracked player's skin once an async off-tick Mojang PNG fetch completes.
    /// Emits `PlayerList::Add` (for retail `1.26.5x+` where `PlayerSkin` alone can silently fail)
    /// followed by `PlayerSkin` (`0x5D`).
    pub fn encode_skin_refresh(&mut self, uuid: Uuid, mut skin: BedrockSkin) -> Vec<RawBedrockPacket> {
        crate::skin::sanitize_bedrock_skin(&mut skin, uuid);
        let Some(info) = self.players.get_mut(&uuid) else {
            return Vec::new();
        };
        info.skin = skin.clone();
        info.list_sent = true;
        let entity_unique_id = (uuid.as_u128() as i64).abs().max(1);
        let entry = PlayerListAddEntry {
            uuid,
            entity_unique_id,
            username: info.name.clone(),
            xuid: String::new(),
            platform_chat_id: String::new(),
            build_platform: 8,
            skin: skin.clone(),
            is_teacher: false,
            is_host: false,
            is_sub_client: false,
            color: 0xFFFF_FFFF,
        };
        vec![
            self.codec.encode_player_list_add(&[entry]),
            self.codec.encode_player_skin(uuid, &skin),
        ]
    }

    /// Record the last block position interacted with by the Bedrock client (used as a
    /// fallback `ContainerPosition` for proxy-mode `OPEN_SCREEN` packets without an override).
    pub fn set_last_interacted_block(&mut self, pos: BedrockBlockPos) {
        self.last_interacted_block = Some(pos);
    }

    /// Complete a pending cross-dimension transition when the Bedrock client acknowledges
    /// `ChangeDimension` via `PlayerAction(DimensionChangeAck = 14)`.
    pub fn on_dimension_change_ack(&mut self) -> Vec<RawBedrockPacket> {
        let mut out = Vec::new();
        let Some(ack) = self.awaiting_dim_change_ack.take() else {
            return out;
        };
        if ack.is_death_respawn {
            out.push(encode_respawn(
                ack.dest_eye_pos,
                1,
                self.player_entity_id as u64,
            ));
        }
        out.push(self.codec.encode_move_player(
            self.player_entity_id as u64,
            ack.dest_eye_pos,
            self.pitch,
            self.yaw,
            self.yaw,
            MoveMode::Teleport,
            self.on_ground,
            self.tick,
        ));
        self.entity_flags
            .insert(self.player_entity_id, DEFAULT_LIVING_FLAGS);
        self.entity_flags_ext.insert(self.player_entity_id, 0);
        out.push(self.encode_local_player_actor_data());
        out.push(encode_network_chunk_publisher_update(
            BedrockBlockPos::new(self.pos_x as i32, self.pos_y as i32, self.pos_z as i32),
            (self.chunk_radius as u32) * 16,
        ));
        out.push(encode_play_status(PlayStatus::PlayerSpawn));
        out
    }

    /// Emit an authoritative `ContainerOpen` with exact block position or entity unique ID
    /// and record the window as override-opened so a subsequent Java `OPEN_SCREEN` /
    /// `MOUNT_SCREEN_OPEN` for the same `window_id` does not emit a duplicate `ContainerOpen`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_open_container_override(
        &mut self,
        window_id: u8,
        container_type: u8,
        pos: BedrockBlockPos,
        entity_unique_id: i64,
        local_slot_count: usize,
        java_menu_type: i32,
    ) -> RawBedrockPacket {
        self.open_container_id = Some(window_id);
        self.open_container_type = container_type;
        self.open_container_local_count = local_slot_count;
        self.open_container_menu_type = java_menu_type;
        self.open_container_entity_id = entity_unique_id;
        self.override_opened_window = Some(window_id);
        self.beacon_levels = 0;
        self.beacon_primary = 0;
        self.beacon_secondary = 0;
        self.crafter_disabled_mask = 0;
        if entity_unique_id == -1 {
            self.last_interacted_block = Some(pos);
        }
        self.codec
            .encode_container_open(window_id, container_type, pos, entity_unique_id)
    }

    /// Emit an authoritative `ContainerClose` and clear tracked open-container state.
    pub fn encode_close_container_override(
        &mut self,
        window_id: u8,
        container_type: u8,
        server_initiated: bool,
    ) -> RawBedrockPacket {
        if self.open_container_id == Some(window_id) {
            self.clear_open_container();
        }
        encode_container_close(window_id, container_type, server_initiated)
    }

    /// Clear tracked open-container state when the Bedrock client closes `window_id`.
    pub fn note_client_container_close(&mut self, window_id: u8) {
        if self.open_container_id == Some(window_id) {
            self.clear_open_container();
        }
    }

    pub fn open_container_id(&self) -> Option<u8> {
        self.open_container_id
    }

    pub fn open_container_type(&self) -> u8 {
        self.open_container_type
    }

    pub fn open_container_local_count(&self) -> usize {
        self.open_container_local_count
    }

    pub fn open_container_menu_type(&self) -> i32 {
        self.open_container_menu_type
    }

    pub fn last_container_state_id(&self) -> i32 {
        self.last_container_state_id
    }

    fn clear_open_container(&mut self) {
        self.open_container_id = None;
        self.open_container_type = 0;
        self.open_container_local_count = 0;
        self.open_container_menu_type = -1;
        self.open_container_entity_id = -1;
        self.override_opened_window = None;
        self.beacon_levels = 0;
        self.beacon_primary = 0;
        self.beacon_secondary = 0;
        self.crafter_disabled_mask = 0;
    }

    fn clear_local_blocking_and_emit(&mut self, out: &mut Vec<RawBedrockPacket>) {
        let ext = self.entity_flags_ext.entry(self.player_entity_id).or_insert(0);
        *ext &= !actor_flags_ext::BLOCKING;
        let ext_val = *ext;
        let flags_val = self
            .entity_flags
            .get(&self.player_entity_id)
            .copied()
            .unwrap_or(DEFAULT_LIVING_FLAGS);
        out.push(self.codec.encode_set_actor_data(&SetActorDataPacket {
            runtime_id: self.player_entity_id as u64,
            metadata: vec![
                (actor_data_key::FLAGS, ActorDataValue::Long(flags_val as i64)),
                (
                    actor_data_key::FLAGS_EXTENDED,
                    ActorDataValue::Long(ext_val as i64),
                ),
            ],
            int_properties: Vec::new(),
            float_properties: Vec::new(),
            tick: self.tick,
        }));
    }

    fn emit_beacon_block_entity(&self, pos: BedrockBlockPos) -> RawBedrockPacket {
        let mut nbt = Compound::new();
        nbt.insert("id", Tag::String("Beacon".to_string()));
        nbt.insert("x", Tag::Int(pos.x));
        nbt.insert("y", Tag::Int(pos.y));
        nbt.insert("z", Tag::Int(pos.z));
        nbt.insert("isMovable", Tag::Byte(1));
        nbt.insert("Levels", Tag::Int(self.beacon_levels));
        nbt.insert("primary", Tag::Int(self.beacon_primary));
        nbt.insert("secondary", Tag::Int(self.beacon_secondary));
        self.codec.encode_block_entity_data(pos, &nbt)
    }

    fn emit_crafter_block_entity(&self, pos: BedrockBlockPos) -> RawBedrockPacket {
        let mut nbt = Compound::new();
        nbt.insert("id", Tag::String("Crafter".to_string()));
        nbt.insert("x", Tag::Int(pos.x));
        nbt.insert("y", Tag::Int(pos.y));
        nbt.insert("z", Tag::Int(pos.z));
        nbt.insert("isMovable", Tag::Byte(1));
        nbt.insert("disabled_slots", Tag::Short(self.crafter_disabled_mask as i16));
        self.codec.encode_block_entity_data(pos, &nbt)
    }

    fn encode_local_player_actor_data(&self) -> RawBedrockPacket {
        let flags = self
            .entity_flags
            .get(&self.player_entity_id)
            .copied()
            .unwrap_or(DEFAULT_LIVING_FLAGS);
        self.codec.encode_set_actor_data(&SetActorDataPacket {
            runtime_id: self.player_entity_id as u64,
            metadata: vec![
                (actor_data_key::FLAGS, ActorDataValue::Long(flags as i64)),
                (actor_data_key::AIR_SUPPLY, ActorDataValue::Short(300)),
                (actor_data_key::SCALE, ActorDataValue::Float(1.0)),
                (actor_data_key::AIR_SUPPLY_MAX, ActorDataValue::Short(300)),
                (actor_data_key::BOUNDING_BOX_WIDTH, ActorDataValue::Float(0.6)),
                (actor_data_key::BOUNDING_BOX_HEIGHT, ActorDataValue::Float(1.8)),
            ],
            int_properties: Vec::new(),
            float_properties: Vec::new(),
            tick: self.tick,
        })
    }

    fn encode_block_event(&self, pos: BedrockBlockPos, event_type: i32, event_data: i32) -> RawBedrockPacket {
        let mut w = BedrockWriter::with_capacity(24);
        match self.codec.version() {
            BedrockProtocolVersion::V944(_) => w.write_u_block_pos(pos),
            BedrockProtocolVersion::V2225(_) | BedrockProtocolVersion::V2259(_) => {
                w.write_s_block_pos(pos)
            }
        }
        w.write_var_i32(event_type);
        w.write_var_i32(event_data);
        RawBedrockPacket::new(PKT_BLOCK_EVENT, w.into_bytes())
    }

    fn encode_open_sign(&self, pos: BedrockBlockPos, front_side: bool) -> RawBedrockPacket {
        let mut w = BedrockWriter::with_capacity(16);
        match self.codec.version() {
            BedrockProtocolVersion::V944(_) => w.write_u_block_pos(pos),
            BedrockProtocolVersion::V2225(_) | BedrockProtocolVersion::V2259(_) => {
                w.write_s_block_pos(pos)
            }
        }
        w.write_bool(front_side);
        RawBedrockPacket::new(PKT_OPEN_SIGN, w.into_bytes())
    }

    fn encode_boss_event_full(&self, bar: &TrackedBossBar, event_type: u8) -> RawBedrockPacket {
        match self.codec.version() {
            BedrockProtocolVersion::V944(_) => {
                if event_type == 2 {
                    self.codec.encode_boss_event_remove(bar.bid)
                } else {
                    self.codec.encode_boss_event_show(
                        bar.bid,
                        &bar.title,
                        bar.progress,
                        u32::from(bar.color),
                    )
                }
            }
            BedrockProtocolVersion::V2225(_) | BedrockProtocolVersion::V2259(_) => {
                let mut w = BedrockWriter::with_capacity(bar.title.len() * 2 + 24);
                w.write_var_i64(bar.bid);
                w.write_u8(event_type);
                w.write_string(&bar.title);
                w.write_string(&bar.title); // FilteredBossBarTitle
                w.write_f32_le(bar.progress);
                w.write_u8(bar.color);
                w.write_u8(bar.overlay);
                RawBedrockPacket::new(PKT_BOSS_EVENT, w.into_bytes())
            }
        }
    }

    fn on_chest_block_state_update(
        &mut self,
        pos: BedrockBlockPos,
        state: BlockState,
        out: &mut Vec<RawBedrockPacket>,
    ) {
        let name = state.block().name();
        if name == "minecraft:ender_chest" || !name.ends_with("chest") {
            if self.known_chests.remove(&pos) {
                self.pending_half_chests.retain(|_, (origin, _)| *origin != pos);
            }
            return;
        }
        let Some(chest_type) = state.property("type") else {
            return;
        };
        if self.known_chests.len() > 65_536 {
            self.known_chests.clear();
            self.pending_half_chests.clear();
        }
        self.known_chests.insert(pos);

        if chest_type == "left" || chest_type == "right" {
            let Some(facing) = state.property("facing") else {
                return;
            };
            let is_left = chest_type == "left";
            let (dx, dz) = match (facing, is_left) {
                ("north", true) | ("south", false) => (1, 0),
                ("north", false) | ("south", true) => (-1, 0),
                ("east", true) | ("west", false) => (0, 1),
                ("east", false) | ("west", true) => (0, -1),
                _ => return,
            };
            let neighbor = BedrockBlockPos::new(pos.x + dx, pos.y, pos.z + dz);
            let this_nbt = build_chest_pair_nbt(pos, Some((neighbor, is_left)));
            out.push(self.codec.encode_block_entity_data(pos, &this_nbt));

            if let Some((waiting_pos, waiting_is_left)) = self.pending_half_chests.remove(&pos) {
                let partner_nbt = build_chest_pair_nbt(waiting_pos, Some((pos, waiting_is_left)));
                out.push(self.codec.encode_block_entity_data(waiting_pos, &partner_nbt));
            } else if self.known_chests.contains(&neighbor) {
                let partner_nbt = build_chest_pair_nbt(neighbor, Some((pos, !is_left)));
                out.push(self.codec.encode_block_entity_data(neighbor, &partner_nbt));
            } else {
                self.pending_half_chests.insert(neighbor, (pos, is_left));
            }
        } else {
            self.pending_half_chests.retain(|_, (origin, _)| *origin != pos);
            let single_nbt = build_chest_pair_nbt(pos, None);
            out.push(self.codec.encode_block_entity_data(pos, &single_nbt));
        }
    }

    fn update_local_hotbar_crossbow(
        &mut self,
        hb: usize,
        is_charged: bool,
        out: &mut Vec<RawBedrockPacket>,
    ) {
        if hb >= 9 {
            return;
        }
        let prev = self.local_crossbow_charged[hb];
        self.local_crossbow_charged[hb] = is_charged;
        if !prev && is_charged && hb == usize::from(self.local_selected_slot.min(8)) {
            out.push(self.codec.encode_actor_event(
                self.player_entity_id as u64,
                tables::actor_event::FINISHED_CHARGING_ITEM,
                0,
            ));
        }
    }

    fn update_local_offhand_crossbow(
        &mut self,
        is_charged: bool,
        out: &mut Vec<RawBedrockPacket>,
    ) {
        let prev = self.local_offhand_crossbow_charged;
        self.local_offhand_crossbow_charged = is_charged;
        if !prev && is_charged {
            out.push(self.codec.encode_actor_event(
                self.player_entity_id as u64,
                tables::actor_event::FINISHED_CHARGING_ITEM,
                0,
            ));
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

    /// Translate a native Bedrock outbound event (`CorrectMovement`, `ItemStackResponse`,
    /// `ModalFormRequest`, `BorderParticles`, `LevelChunkRaw`, `SubChunkRaw`, etc.).
    pub fn on_bedrock_native(&mut self, ev: &BedrockNativeOut) -> Vec<RawBedrockPacket> {
        let mut out = Vec::new();
        match ev {
            BedrockNativeOut::CorrectMovement {
                pos,
                delta,
                on_ground,
                tick,
            } => {
                // `pos` is already in Bedrock eye-level coordinates (`feet_to_bedrock_eye`).
                out.push(encode_correct_player_move_prediction(
                    &CorrectPlayerMovePredictionPacket {
                        prediction_type: 0,
                        position: Vec3f::new(pos[0], pos[1], pos[2]),
                        delta: Vec3f::new(delta[0], delta[1], delta[2]),
                        rotation: Vec2f {
                            x: self.pitch,
                            y: self.yaw,
                        },
                        vehicle_angular_velocity: None,
                        on_ground: *on_ground,
                        tick: *tick,
                    },
                ));
            }
            BedrockNativeOut::ItemStackResponse(responses) => {
                out.push(self.codec.encode_item_stack_response(responses));
            }
            BedrockNativeOut::ModalFormRequest { form_id, form_json } => {
                out.push(encode_modal_form_request(*form_id, form_json));
            }
            BedrockNativeOut::BorderParticles {
                points,
                warning_text,
            } => {
                // Bedrock LevelEvent 0x4000 | 12 = ParticleTypeRisingBorderDust along worldborder.
                for p in points {
                    out.push(encode_level_event(
                        0x4000 | 12,
                        Vec3f::new(p[0], p[1], p[2]),
                        0,
                    ));
                }
                if let Some(warn) = warning_text {
                    out.push(self.codec.encode_text(BedrockTextType::JukeboxPopup, "", warn));
                }
            }
            BedrockNativeOut::ActionBar { text } => {
                out.push(self.codec.encode_text(BedrockTextType::JukeboxPopup, "", text));
            }
            BedrockNativeOut::ChunkRadiusUpdated { radius } => {
                self.chunk_radius = (*radius).clamp(2, 32);
                out.push(encode_chunk_radius_updated(self.chunk_radius));
            }
            BedrockNativeOut::PublisherUpdate {
                center_x,
                center_y,
                center_z,
                radius_blocks,
            } => {
                out.push(encode_network_chunk_publisher_update(
                    BedrockBlockPos::new(*center_x, *center_y, *center_z),
                    *radius_blocks,
                ));
            }
            BedrockNativeOut::LevelChunkRaw(body) => {
                out.push(RawBedrockPacket::new(PKT_LEVEL_CHUNK, body.clone()));
            }
            BedrockNativeOut::SubChunkRaw(body) => {
                out.push(RawBedrockPacket::new(PKT_SUB_CHUNK, body.clone()));
            }
            BedrockNativeOut::LevelEvent {
                event_id,
                pos,
                data,
            } => {
                out.push(encode_level_event(
                    *event_id,
                    Vec3f::new(pos[0], pos[1], pos[2]),
                    *data,
                ));
            }
            BedrockNativeOut::InventorySlotRaw {
                window_id,
                slot,
                item,
            } => {
                out.push(
                    self.codec
                        .encode_inventory_slot(u32::from(*window_id), *slot, item),
                );
            }
            BedrockNativeOut::Disconnect { reason } => {
                out.push(self.codec.encode_disconnect(reason));
            }
        }
        out
    }

    /// Translate one Java 26.3 Play-phase clientbound packet `(packet_id, body)` into Bedrock packets.
    pub fn on_java_packet(&mut self, packet_id: i32, body: &[u8]) -> JavaToBedrockOut {
        let mut out = JavaToBedrockOut::default();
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
                let gm = tables::java_gamemode_to_bedrock(pkt.common.game_type.0);

                if !self.started {
                    self.started = true;
                    // Bedrock 1.26.60+/2225+ requires JigsawStructureData (0x139) and VoxelShapes (0x151)
                    // BEFORE StartGame; omitting JigsawStructureData triggers DisconnectReason 148
                    // (MissingStructureData / "Boat").
                    if matches!(
                        self.codec.version(),
                        BedrockProtocolVersion::V2225(_) | BedrockProtocolVersion::V2259(_)
                    ) {
                        out.to_bedrock.push(encode_jigsaw_structure_data_empty());
                        out.to_bedrock.push(encode_voxel_shapes_empty());
                    }
                    let start_game = self.codec.encode_start_game(&StartGameParams {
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
                        seed: 0,
                        dimension: self.dimension,
                        generator: 1,
                        world_gamemode: gm,
                        difficulty: 2,
                        spawn_pos: BedrockBlockPos::new(0, 64, 0),
                        level_id: "beichenmc".to_string(),
                        level_name: "BeichenMC".to_string(),
                        game_version: self.game_version.clone(),
                        show_coordinates: self.show_coordinates,
                        block_network_ids_hashed: true,
                    });
                    out.to_bedrock.push(start_game);
                    // Bedrock 1.21.60+/1.26.x requires ItemRegistry BEFORE CreativeContent & CraftingData.
                    out.to_bedrock
                        .push(self.codec.encode_item_registry(&maps.item_registry));
                    out.to_bedrock.push(encode_available_actor_identifiers(
                        &maps.available_actor_identifiers_blob,
                    ));
                    out.to_bedrock.push(
                        self.codec
                            .encode_biome_definition_list(&maps.biome_definitions_blob),
                    );
                    out.to_bedrock
                        .push(self.codec.encode_creative_content(&maps.creative_content_blob));
                    let crafting_pkt = match self.codec.version() {
                        BedrockProtocolVersion::V2225(_) | BedrockProtocolVersion::V2259(_) => {
                            recipes::global_crafting_data_v2225().clone()
                        }
                        BedrockProtocolVersion::V944(_) => {
                            self.codec.encode_crafting_data_empty(true)
                        }
                    };
                    out.to_bedrock.push(crafting_pkt);
                    out.to_bedrock.push(self.encode_join_trim_data());
                    out.to_bedrock
                        .push(encode_chunk_radius_updated(self.chunk_radius));
                    out.to_bedrock.push(encode_network_chunk_publisher_update(
                        BedrockBlockPos::new(
                            self.pos_x as i32,
                            self.pos_y as i32,
                            self.pos_z as i32,
                        ),
                        (self.chunk_radius as u32) * 16,
                    ));
                    out.to_bedrock.push(encode_update_abilities(
                        i64::from(pkt.player_id),
                        1,
                        0,
                        &[AbilityLayer::default()],
                    ));
                    // Seed local player flags + air supply + hitbox so Bedrock has gravity,
                    // block collision, and no underwater bubbles on dry land from tick 0.
                    self.entity_flags.insert(pkt.player_id, DEFAULT_LIVING_FLAGS);
                    out.to_bedrock.push(self.codec.encode_set_actor_data(&SetActorDataPacket {
                        runtime_id: pkt.player_id as u64,
                        metadata: vec![
                            (
                                actor_data_key::FLAGS,
                                ActorDataValue::Long(DEFAULT_LIVING_FLAGS as i64),
                            ),
                            (actor_data_key::AIR_SUPPLY, ActorDataValue::Short(300)),
                            (actor_data_key::SCALE, ActorDataValue::Float(1.0)),
                            (actor_data_key::AIR_SUPPLY_MAX, ActorDataValue::Short(300)),
                            (actor_data_key::BOUNDING_BOX_WIDTH, ActorDataValue::Float(0.6)),
                            (actor_data_key::BOUNDING_BOX_HEIGHT, ActorDataValue::Float(1.8)),
                        ],
                        int_properties: Vec::new(),
                        float_properties: Vec::new(),
                        tick: self.tick,
                    }));
                    out.to_bedrock.push(encode_play_status(PlayStatus::PlayerSpawn));
                }
            }
            id if id == jc::RESPAWN => {
                let Ok(pkt) = jw::Respawn::decode(&mut r) else {
                    return out;
                };
                let prev_dim = self.dimension;
                self.set_dimension(&pkt.common.dimension.to_string());
                self.entities.clear();
                self.vehicle_passengers.clear();
                self.last_hurt_tick.clear();
                self.waterlogged_blocks.clear();
                self.item_frame_cache.clear();
                self.item_frame_by_pos.clear();
                self.pending_half_chests.clear();
                self.known_chests.clear();
                self.entity_flags.retain(|&id, _| id == self.player_entity_id);
                self.entity_flags_ext
                    .retain(|&id, _| id == self.player_entity_id);
                let is_death_respawn = pkt.data_to_keep == 0;
                let bgm = tables::java_gamemode_to_bedrock(pkt.common.game_type.0);
                out.to_bedrock.push(encode_set_player_game_type(bgm));
                out.to_bedrock.push(encode_update_player_game_type(
                    bgm,
                    i64::from(self.player_entity_id),
                    self.tick,
                ));
                if self.dimension != prev_dim {
                    // Defer ChangeDimension until PLAYER_POSITION delivers the real destination
                    // coordinates in the target dimension, then await DimensionChangeAck (14).
                    self.pending_respawn = false;
                    self.awaiting_dim_change_ack = None;
                    self.pending_dim_change = Some(PendingDimChange {
                        new_dim: self.dimension,
                        is_death_respawn,
                    });
                } else {
                    self.pending_dim_change = None;
                    self.awaiting_dim_change_ack = None;
                    self.pending_respawn = true;
                    self.entity_flags
                        .insert(self.player_entity_id, DEFAULT_LIVING_FLAGS);
                    self.entity_flags_ext.insert(self.player_entity_id, 0);
                    out.to_bedrock.push(self.encode_local_player_actor_data());
                }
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

                let mut ack = Vec::new();
                jsb::AcceptTeleportation {
                    id: pkt.teleport_id,
                    x: self.pos_x,
                    y: self.pos_y,
                    z: self.pos_z,
                    y_rot: self.yaw,
                    x_rot: self.pitch,
                }
                .encode(&mut ack);
                out.java_acks.push((js::ACCEPT_TELEPORTATION, ack));

                let eye_pos = Vec3f::new(
                    self.pos_x as f32,
                    self.pos_y as f32 + PLAYER_EYE_HEIGHT,
                    self.pos_z as f32,
                );
                if let Some(pdc) = self.pending_dim_change.take() {
                    // Emit ChangeDimension with real destination coordinates and hold
                    // PlayStatus::PlayerSpawn + Teleport until DimensionChangeAck (14) arrives.
                    out.to_bedrock.push(encode_change_dimension(
                        pdc.new_dim,
                        eye_pos,
                        pdc.is_death_respawn,
                    ));
                    self.awaiting_dim_change_ack = Some(AwaitingDimChangeAck {
                        dest_eye_pos: eye_pos,
                        is_death_respawn: pdc.is_death_respawn,
                    });
                } else if self.pending_respawn {
                    self.pending_respawn = false;
                    // Acknowledge spawn readiness so the server clears `client_loaded = false`
                    // immediately instead of stalling movement/block-breaking for 60 ticks.
                    out.java_acks.push((js::PLAYER_LOADED, Vec::new()));
                    // Dismiss Bedrock's "Respawning..." screen with Respawn(ReadyToSpawn = 1).
                    out.to_bedrock.push(encode_respawn(
                        eye_pos,
                        1,
                        self.player_entity_id as u64,
                    ));
                    out.to_bedrock.push(self.codec.encode_move_player(
                        self.player_entity_id as u64,
                        eye_pos,
                        self.pitch,
                        self.yaw,
                        self.yaw,
                        MoveMode::Teleport,
                        self.on_ground,
                        self.tick,
                    ));
                    out.to_bedrock.push(encode_play_status(PlayStatus::PlayerSpawn));
                    out.to_bedrock.push(encode_network_chunk_publisher_update(
                        BedrockBlockPos::new(
                            self.pos_x as i32,
                            self.pos_y as i32,
                            self.pos_z as i32,
                        ),
                        (self.chunk_radius as u32) * 16,
                    ));
                } else {
                    out.to_bedrock.push(self.codec.encode_move_player(
                        self.player_entity_id as u64,
                        eye_pos,
                        self.pitch,
                        self.yaw,
                        self.yaw,
                        MoveMode::Teleport,
                        self.on_ground,
                        self.tick,
                    ));
                    out.to_bedrock.push(encode_network_chunk_publisher_update(
                        BedrockBlockPos::new(
                            self.pos_x as i32,
                            self.pos_y as i32,
                            self.pos_z as i32,
                        ),
                        (self.chunk_radius as u32) * 16,
                    ));
                }
            }
            id if id == jc::CHUNK_BATCH_FINISHED => {
                let mut ack = Vec::new();
                jsb::ChunkBatchReceived {
                    desired_chunks_per_tick: 16.0,
                }
                .encode(&mut ack);
                out.java_acks.push((js::CHUNK_BATCH_RECEIVED, ack));
            }
            id if id == jc::BLOCK_UPDATE => {
                let Ok(pkt) = jw::BlockUpdate::decode(&mut r) else {
                    return out;
                };
                let (rid, is_waterlogged) =
                    maps.java_block_state_to_bedrock_full(i32::from(pkt.state.0));
                let pos = BedrockBlockPos::new(pkt.pos.x, pkt.pos.y, pkt.pos.z);
                out.to_bedrock
                    .push(self.codec.encode_update_block(pos, rid, 3, 0));
                if is_waterlogged {
                    if self.waterlogged_blocks.len() > 65_536 {
                        self.waterlogged_blocks.clear();
                    }
                    self.waterlogged_blocks.insert(pos);
                    out.to_bedrock.push(
                        self.codec
                            .encode_update_block(pos, maps.water_runtime_id, 3, 1),
                    );
                } else if self.waterlogged_blocks.remove(&pos) || pkt.state.is_air() {
                    out.to_bedrock.push(
                        self.codec
                            .encode_update_block(pos, maps.air_runtime_id, 3, 1),
                    );
                }
                self.on_chest_block_state_update(pos, pkt.state, &mut out.to_bedrock);
            }
            id if id == jc::SECTION_BLOCKS_UPDATE => {
                if let (Ok(sec_packed), Ok(count)) = (i64::decode(&mut r), VarInt::decode(&mut r)) {
                    let sx = (sec_packed >> 42) as i32;
                    let sy = ((sec_packed << 44) >> 44) as i32;
                    let sz = ((sec_packed << 22) >> 42) as i32;
                    let origin = BedrockBlockPos::new(sx << 4, sy << 4, sz << 4);
                    let mut layer0 = Vec::new();
                    let mut layer1 = Vec::new();
                    let mut chest_bes = Vec::new();
                    for _ in 0..count.0.clamp(0, 4096) {
                        let Ok(entry) = VarLong::decode(&mut r) else {
                            break;
                        };
                        let raw = entry.0 as u64;
                        let state_id = (raw >> 12) as i32;
                        let lx = ((raw >> 8) & 0xF) as i32;
                        let lz = ((raw >> 4) & 0xF) as i32;
                        let ly = (raw & 0xF) as i32;
                        let pos = BedrockBlockPos::new(origin.x + lx, origin.y + ly, origin.z + lz);
                        let (rid, wl) = maps.java_block_state_to_bedrock_full(state_id);
                        layer0.push(SubChunkBlockEntry {
                            pos,
                            runtime_id: rid,
                            flags: 3,
                            synced_update_entity_unique_id: 0,
                            synced_update_type: 0,
                        });
                        if wl {
                            if self.waterlogged_blocks.len() > 65_536 {
                                self.waterlogged_blocks.clear();
                            }
                            self.waterlogged_blocks.insert(pos);
                            layer1.push(SubChunkBlockEntry {
                                pos,
                                runtime_id: maps.water_runtime_id,
                                flags: 3,
                                synced_update_entity_unique_id: 0,
                                synced_update_type: 0,
                            });
                        } else if self.waterlogged_blocks.remove(&pos) || state_id == 0 {
                            layer1.push(SubChunkBlockEntry {
                                pos,
                                runtime_id: maps.air_runtime_id,
                                flags: 3,
                                synced_update_entity_unique_id: 0,
                                synced_update_type: 0,
                            });
                        }
                        if let Ok(raw_state) = u16::try_from(state_id)
                            && usize::from(raw_state) < BlockState::count()
                        {
                            self.on_chest_block_state_update(
                                pos,
                                BlockState(raw_state),
                                &mut chest_bes,
                            );
                        }
                    }
                    if !layer0.is_empty() {
                        out.to_bedrock.push(
                            self.codec
                                .encode_update_sub_chunk_blocks(origin, &layer0, &layer1),
                        );
                    }
                    out.to_bedrock.extend(chest_bes);
                }
            }
            id if id == jc::BLOCK_ENTITY_DATA => {
                if let Ok(pkt) = jw::BlockEntityData::decode(&mut r) {
                    let pos = BedrockBlockPos::new(pkt.pos.x, pkt.pos.y, pkt.pos.z);
                    let mut bedrock_nbt =
                        convert_java_block_entity_nbt(pos, pkt.entity_type, &pkt.tag, maps);
                    let mut extra_partner = None;
                    if bedrock_nbt.get_str("id") == Some("Chest") {
                        if self.known_chests.len() > 65_536 {
                            self.known_chests.clear();
                            self.pending_half_chests.clear();
                        }
                        self.known_chests.insert(pos);
                        if let Some((waiting_pos, waiting_is_left)) =
                            self.pending_half_chests.remove(&pos)
                        {
                            bedrock_nbt.insert("pairx", Tag::Int(waiting_pos.x));
                            bedrock_nbt.insert("pairz", Tag::Int(waiting_pos.z));
                            bedrock_nbt
                                .insert("pairlead", Tag::Byte(i8::from(waiting_is_left)));
                            let partner_nbt =
                                build_chest_pair_nbt(waiting_pos, Some((pos, waiting_is_left)));
                            extra_partner = Some((waiting_pos, partner_nbt));
                        } else if let (Some(Tag::Int(px)), Some(Tag::Int(pz))) =
                            (bedrock_nbt.get("pairx"), bedrock_nbt.get("pairz"))
                        {
                            let neighbor = BedrockBlockPos::new(*px, pos.y, *pz);
                            let this_is_left = !matches!(
                                bedrock_nbt.get("pairlead"),
                                Some(Tag::Byte(b)) if *b != 0
                            );
                            if self.known_chests.contains(&neighbor) {
                                let partner_nbt =
                                    build_chest_pair_nbt(neighbor, Some((pos, !this_is_left)));
                                extra_partner = Some((neighbor, partner_nbt));
                            } else {
                                self.pending_half_chests.insert(neighbor, (pos, this_is_left));
                            }
                        }
                    }
                    out.to_bedrock
                        .push(self.codec.encode_block_entity_data(pos, &bedrock_nbt));
                    if let Some((partner_pos, partner_nbt)) = extra_partner {
                        out.to_bedrock
                            .push(self.codec.encode_block_entity_data(partner_pos, &partner_nbt));
                    }
                }
            }
            id if id == jc::BLOCK_EVENT => {
                if let Ok(pkt) = jw::BlockEvent::decode(&mut r) {
                    let bname = pkt.block.name();
                    if pkt.b0 == 1
                        && (bname.ends_with("chest") || bname.ends_with("shulker_box"))
                    {
                        let pos = BedrockBlockPos::new(pkt.pos.x, pkt.pos.y, pkt.pos.z);
                        out.to_bedrock.push(self.encode_block_event(
                            pos,
                            1,
                            i32::from(pkt.b1),
                        ));
                    }
                }
            }
            id if id == jc::OPEN_SIGN_EDITOR => {
                if let Ok(pkt) = jw::OpenSignEditor::decode(&mut r) {
                    let pos = BedrockBlockPos::new(pkt.pos.x, pkt.pos.y, pkt.pos.z);
                    let front_side = pkt.slot == jw::SIGN_TEXT_SLOT_FRONT;
                    out.to_bedrock.push(self.encode_open_sign(pos, front_side));
                }
            }
            id if id == jc::PLAYER_INFO_UPDATE => {
                if let Ok(pkt) = jw::PlayerInfoUpdate::decode(&mut r) {
                    let mut add_entries = Vec::new();
                    for entry in pkt.entries {
                        if let Some(profile) = entry.profile {
                            let textures_b64 = profile
                                .properties
                                .iter()
                                .find(|p| p.name == "textures")
                                .map(|p| p.value.as_str());
                            let (mut skin, pending_fetch) = crate::skin::JavaSkinCache::global()
                                .resolve_from_textures_property_full(
                                    entry.profile_id,
                                    textures_b64,
                                );
                            crate::skin::sanitize_bedrock_skin(&mut skin, entry.profile_id);
                            if let Some((url, slim, cape_url)) = pending_fetch {
                                out.pending_skin_fetches
                                    .push((entry.profile_id, url, slim, cape_url));
                            }
                            self.players.insert(
                                entry.profile_id,
                                TrackedPlayerInfo {
                                    name: profile.name.clone(),
                                    skin: skin.clone(),
                                    list_sent: true,
                                },
                            );
                            add_entries.push(PlayerListAddEntry {
                                uuid: entry.profile_id,
                                entity_unique_id: (entry.profile_id.as_u128() as i64).abs().max(1),
                                username: profile.name,
                                xuid: String::new(),
                                platform_chat_id: String::new(),
                                build_platform: 8,
                                skin,
                                is_teacher: false,
                                is_host: false,
                                is_sub_client: false,
                                color: 0xFFFF_FFFF,
                            });
                        }
                    }
                    if !add_entries.is_empty() {
                        out.to_bedrock
                            .push(self.codec.encode_player_list_add(&add_entries));
                    }
                }
            }
            id if id == jc::PLAYER_INFO_REMOVE => {
                if let Ok(count) = VarInt::decode(&mut r) {
                    let mut uuids = Vec::new();
                    for _ in 0..count.0.clamp(0, 512) {
                        if let Ok(u) = Uuid::decode(&mut r) {
                            self.players.remove(&u);
                            uuids.push(u);
                        }
                    }
                    if !uuids.is_empty() {
                        out.to_bedrock
                            .push(self.codec.encode_player_list_remove(&uuids));
                    }
                }
            }
            id if id == jc::ADD_ENTITY => {
                let Ok(pkt) = jw::AddEntity::decode(&mut r) else {
                    return out;
                };
                let is_item_frame = pkt.entity_type == self.item_frame_entity_type_id
                    || pkt.entity_type == self.glow_item_frame_entity_type_id;
                if is_item_frame {
                    // Bedrock item frames are blocks + block entities, never actors.
                    let pos = BedrockBlockPos::new(
                        pkt.x.floor() as i32,
                        pkt.y.floor() as i32,
                        pkt.z.floor() as i32,
                    );
                    let facing = pkt.data.clamp(0, 5) as u8;
                    let glow = pkt.entity_type == self.glow_item_frame_entity_type_id;
                    let frame = CachedItemFrame {
                        pos,
                        facing,
                        glow,
                        item: None,
                        item_nbt: None,
                        has_map: false,
                        rotation: 0,
                    };
                    let rid = bedrock_item_frame_runtime_id(glow, facing, false);
                    let nbt = build_item_frame_block_entity_nbt(&frame);
                    self.item_frame_cache.insert(pkt.id, frame);
                    self.item_frame_by_pos.insert(pos, pkt.id);
                    out.to_bedrock
                        .push(self.codec.encode_update_block(pos, rid, 3, 0));
                    out.to_bedrock
                        .push(self.codec.encode_block_entity_data(pos, &nbt));
                    return out;
                }

                let yaw = (pkt.y_rot.0 as f32) * (360.0 / 256.0);
                let pitch = (pkt.x_rot.0 as f32) * (360.0 / 256.0);
                let head_yaw = (pkt.y_head_rot.0 as f32) * (360.0 / 256.0);
                let is_player = pkt.entity_type == self.player_entity_type_id;
                let is_item = pkt.entity_type == self.item_entity_type_id;
                let is_creeper = pkt.entity_type == self.creeper_entity_type_id;
                let is_text_display = pkt.entity_type == self.text_display_entity_type_id;
                let pos = Vec3f::new(pkt.x as f32, pkt.y as f32, pkt.z as f32);
                let vel = Vec3f::new(
                    pkt.movement.x as f32,
                    pkt.movement.y as f32,
                    pkt.movement.z as f32,
                );
                self.entities.insert(
                    pkt.id,
                    TrackedEntity {
                        entity_type: pkt.entity_type,
                        x: pkt.x,
                        y: pkt.y,
                        z: pkt.z,
                        vx: vel.x,
                        vy: vel.y,
                        vz: vel.z,
                        yaw,
                        pitch,
                        head_yaw,
                        is_player,
                        is_item,
                        is_creeper,
                        is_text_display,
                        creeper_primed: false,
                        item_spawned: false,
                        main_hand_is_shield: false,
                        off_hand_is_shield: false,
                        armor: std::array::from_fn(|_| BedrockItemStack::air()),
                    },
                );
                if is_player {
                    // Guarantee PlayerList Add with skin precedes AddPlayer
                    let info = self.players.entry(pkt.uuid).or_insert_with(|| {
                        let name = "Player".to_string();
                        let skin = synthesize_bedrock_skin(&name, pkt.uuid);
                        TrackedPlayerInfo {
                            name,
                            skin,
                            list_sent: false,
                        }
                    });
                    if !info.list_sent {
                        info.list_sent = true;
                        out.to_bedrock.push(self.codec.encode_player_list_add(&[
                            PlayerListAddEntry {
                                uuid: pkt.uuid,
                                entity_unique_id: i64::from(pkt.id),
                                username: info.name.clone(),
                                xuid: String::new(),
                                platform_chat_id: String::new(),
                                build_platform: 8,
                                skin: info.skin.clone(),
                                is_teacher: false,
                                is_host: false,
                                is_sub_client: false,
                                color: 0xFFFF_FFFF,
                            },
                        ]));
                    }
                    out.to_bedrock.push(self.codec.encode_add_player(
                        pkt.uuid,
                        &info.name,
                        pkt.id as u64,
                        pos,
                        vel,
                        pitch,
                        yaw,
                        head_yaw,
                        &BedrockItemStack::air(),
                    ));
                } else if is_item {
                    // Defer AddItemActor until SET_ENTITY_DATA(8, ItemStack) delivers the real
                    // dropped item stack (preserving `pos` and `vel` above without spawning a
                    // dummy stone item or duplicating the runtime ID).
                } else if is_text_display {
                    out.to_bedrock.push(self.codec.encode_add_actor(
                        i64::from(pkt.id),
                        pkt.id as u64,
                        "minecraft:armor_stand",
                        pos,
                        vel,
                        pitch,
                        yaw,
                        head_yaw,
                    ));
                    let holo_flags = actor_flags::INVISIBLE
                        | actor_flags::CAN_SHOW_NAMETAG
                        | actor_flags::ALWAYS_SHOW_NAMETAG;
                    self.entity_flags.insert(pkt.id, holo_flags);
                    out.to_bedrock.push(self.codec.encode_set_actor_data(
                        &SetActorDataPacket {
                            runtime_id: pkt.id as u64,
                            metadata: vec![
                                (actor_data_key::FLAGS, ActorDataValue::Long(holo_flags as i64)),
                                (tables::DATA_KEY_WIDTH, ActorDataValue::Float(0.0)),
                                (tables::DATA_KEY_HEIGHT, ActorDataValue::Float(0.0)),
                                (
                                    tables::DATA_KEY_ALWAYS_SHOW_NAMETAG,
                                    ActorDataValue::Byte(1),
                                ),
                            ],
                            int_properties: Vec::new(),
                            float_properties: Vec::new(),
                            tick: self.tick,
                        },
                    ));
                } else {
                    let bedrock_type = maps.java_entity_to_bedrock(pkt.entity_type);
                    out.to_bedrock.push(self.codec.encode_add_actor(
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
            id if id == jc::TAKE_ITEM_ENTITY => {
                if let (Ok(item_id), Ok(player_id)) = (VarInt::decode(&mut r), VarInt::decode(&mut r))
                {
                    out.to_bedrock
                        .push(encode_take_item_actor(item_id.0 as u64, player_id.0 as u64));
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
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            pkt.entity_id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Normal,
                            pkt.on_ground,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            pkt.entity_id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            pkt.on_ground,
                            false,
                        ));
                    }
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
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            pkt.entity_id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Normal,
                            pkt.on_ground,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            pkt.entity_id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            pkt.on_ground,
                            false,
                        ));
                    }
                }
            }
            id if id == jc::MOVE_ENTITY_ROT => {
                // Java 26.3 (`ClientboundMoveEntityPacket.Rot`) wire order:
                // `VarInt entityId | bool onGround | byte yRot | byte xRot`.
                if let (Ok(eid), Ok(on_ground), Ok(y_rot), Ok(x_rot)) = (
                    VarInt::decode(&mut r),
                    bool::decode(&mut r),
                    Angle::decode(&mut r),
                    Angle::decode(&mut r),
                ) && let Some(ent) = self.entities.get_mut(&eid.0)
                {
                    ent.yaw = (y_rot.0 as f32) * (360.0 / 256.0);
                    ent.pitch = (x_rot.0 as f32) * (360.0 / 256.0);
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            eid.0 as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Normal,
                            on_ground,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            eid.0 as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            on_ground,
                            false,
                        ));
                    }
                }
            }
            id if id == jc::ROTATE_HEAD => {
                if let (Ok(eid), Ok(y_head)) = (VarInt::decode(&mut r), Angle::decode(&mut r))
                    && let Some(ent) = self.entities.get_mut(&eid.0)
                {
                    ent.head_yaw = (y_head.0 as f32) * (360.0 / 256.0);
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            eid.0 as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Normal,
                            true,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            eid.0 as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            true,
                            false,
                        ));
                    }
                }
            }
            id if id == jc::ENTITY_POSITION_SYNC => {
                if let Ok(pkt) = jw::EntityPositionSync::decode(&mut r)
                    && let Some(ent) = self.entities.get_mut(&pkt.id)
                {
                    let end = pkt.position.end_position();
                    ent.x = end.x;
                    ent.y = end.y;
                    ent.z = end.z;
                    ent.yaw = pkt.y_rot;
                    ent.pitch = pkt.x_rot;
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            pkt.id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Normal,
                            pkt.on_ground,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            pkt.id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            pkt.on_ground,
                            false,
                        ));
                    }
                }
            }
            id if id == jc::TELEPORT_ENTITY => {
                if let Ok(pkt) = jw::TeleportEntity::decode(&mut r)
                    && let Some(ent) = self.entities.get_mut(&pkt.id)
                {
                    let rel = pkt.relatives.0;
                    ent.x = if (rel & 0x01) != 0 {
                        ent.x + pkt.change.pos.x
                    } else {
                        pkt.change.pos.x
                    };
                    ent.y = if (rel & 0x02) != 0 {
                        ent.y + pkt.change.pos.y
                    } else {
                        pkt.change.pos.y
                    };
                    ent.z = if (rel & 0x04) != 0 {
                        ent.z + pkt.change.pos.z
                    } else {
                        pkt.change.pos.z
                    };
                    ent.yaw = if (rel & 0x08) != 0 {
                        ent.yaw + pkt.change.y_rot
                    } else {
                        pkt.change.y_rot
                    };
                    ent.pitch = if (rel & 0x10) != 0 {
                        ent.pitch + pkt.change.x_rot
                    } else {
                        pkt.change.x_rot
                    };
                    ent.head_yaw = ent.yaw;
                    if ent.is_player {
                        out.to_bedrock.push(self.codec.encode_move_player(
                            pkt.id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32 + PLAYER_EYE_HEIGHT, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            MoveMode::Teleport,
                            pkt.on_ground,
                            self.tick,
                        ));
                    } else {
                        out.to_bedrock.push(encode_move_actor_absolute(
                            pkt.id as u64,
                            Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                            ent.pitch,
                            ent.yaw,
                            ent.head_yaw,
                            pkt.on_ground,
                            true,
                        ));
                    }
                }
            }
            id if id == jc::SET_ENTITY_MOTION => {
                if let (Ok(eid), Ok(vel)) = (VarInt::decode(&mut r), LpVec3::decode(&mut r)) {
                    let vx = vel.0.x as f32;
                    let vy = vel.0.y as f32;
                    let vz = vel.0.z as f32;
                    if let Some(ent) = self.entities.get_mut(&eid.0) {
                        ent.vx = vx;
                        ent.vy = vy;
                        ent.vz = vz;
                        if ent.is_item && !ent.item_spawned {
                            return out;
                        }
                    }
                    out.to_bedrock.push(encode_set_actor_motion(
                        eid.0 as u64,
                        Vec3f::new(vx, vy, vz),
                        self.tick,
                    ));
                }
            }
            id if id == jc::ADD_ENTITY_MOTION => {
                if let Ok(pkt) = jw::AddEntityMotion::decode(&mut r) {
                    let dx = pkt.impulse.x as f32;
                    let dy = pkt.impulse.y as f32;
                    let dz = pkt.impulse.z as f32;
                    let (vx, vy, vz) = if let Some(ent) = self.entities.get_mut(&pkt.id) {
                        ent.vx += dx;
                        ent.vy += dy;
                        ent.vz += dz;
                        if ent.is_item && !ent.item_spawned {
                            return out;
                        }
                        (ent.vx, ent.vy, ent.vz)
                    } else {
                        (dx, dy, dz)
                    };
                    out.to_bedrock.push(encode_set_actor_motion(
                        pkt.id as u64,
                        Vec3f::new(vx, vy, vz),
                        self.tick,
                    ));
                }
            }
            id if id == jc::SET_ENTITY_DATA => {
                if let (Ok(eid), Ok(items)) =
                    (VarInt::decode(&mut r), decode_entity_metadata(&mut r))
                {
                    if self.item_frame_cache.contains_key(&eid.0) {
                        let mut dirty = false;
                        let mut block_dirty = false;
                        for item in items {
                            match (item.index, item.value) {
                                (8, EntityDataValue::Direction(dir)) => {
                                    if let Some(frame) = self.item_frame_cache.get_mut(&eid.0) {
                                        let next_facing = dir.0.min(5);
                                        if frame.facing != next_facing {
                                            frame.facing = next_facing;
                                            block_dirty = true;
                                        }
                                    }
                                }
                                (8 | 9, EntityDataValue::ItemStack(slot)) => {
                                    let bstack = self.java_slot_to_bedrock_with_encoder(&slot, maps);
                                    let mut alloc = LodestoneTrackAlloc {
                                        tracks: &mut self.lodestone_tracks,
                                        by_id: &mut self.lodestone_by_id,
                                        next_id: &mut self.next_lodestone_id,
                                    };
                                    let item_nbt =
                                        slot_to_bedrock_item_compound(&slot, maps, Some(&mut alloc));
                                    let is_map = slot.0.as_ref().is_some_and(|s| {
                                        !s.is_empty() && s.item.name() == "minecraft:filled_map"
                                    });
                                    if let Some(frame) = self.item_frame_cache.get_mut(&eid.0) {
                                        frame.item = if bstack.network_id != 0 {
                                            Some(bstack)
                                        } else {
                                            None
                                        };
                                        frame.item_nbt = item_nbt;
                                        if frame.has_map != is_map {
                                            frame.has_map = is_map;
                                            block_dirty = true;
                                        }
                                        dirty = true;
                                    }
                                }
                                (9 | 10, EntityDataValue::Int(rot)) => {
                                    if let Some(frame) = self.item_frame_cache.get_mut(&eid.0) {
                                        frame.rotation = rot;
                                        dirty = true;
                                    }
                                }
                                _ => {}
                            }
                        }
                        if (dirty || block_dirty)
                            && let Some(frame) = self.item_frame_cache.get(&eid.0)
                        {
                            if block_dirty {
                                let rid = bedrock_item_frame_runtime_id(
                                    frame.glow,
                                    frame.facing,
                                    frame.has_map,
                                );
                                out.to_bedrock
                                    .push(self.codec.encode_update_block(frame.pos, rid, 3, 0));
                            }
                            let nbt = build_item_frame_block_entity_nbt(frame);
                            out.to_bedrock
                                .push(self.codec.encode_block_entity_data(frame.pos, &nbt));
                        }
                        return out;
                    }

                    let is_text_display = self
                        .entities
                        .get(&eid.0)
                        .is_some_and(|e| e.is_text_display);
                    let default_flags = if is_text_display {
                        actor_flags::INVISIBLE
                            | actor_flags::CAN_SHOW_NAMETAG
                            | actor_flags::ALWAYS_SHOW_NAMETAG
                    } else {
                        DEFAULT_LIVING_FLAGS
                    };
                    let mut flags = *self
                        .entity_flags
                        .entry(eid.0)
                        .or_insert(default_flags);
                    let mut flags_ext = *self.entity_flags_ext.entry(eid.0).or_insert(0);
                    let mut has_flags = false;
                    let mut has_flags_ext = false;
                    let mut meta = Vec::new();
                    for item in items {
                        match (item.index, item.value) {
                            (0, EntityDataValue::Byte(b)) => {
                                has_flags = true;
                                flags &= !(actor_flags::ON_FIRE
                                    | actor_flags::SNEAKING
                                    | actor_flags::SPRINTING
                                    | actor_flags::SWIMMING
                                    | actor_flags::INVISIBLE
                                    | actor_flags::GLIDING);
                                if (b & 0x01) != 0 {
                                    flags |= actor_flags::ON_FIRE;
                                }
                                if (b & 0x02) != 0 {
                                    flags |= actor_flags::SNEAKING;
                                }
                                if (b & 0x08) != 0 {
                                    flags |= actor_flags::SPRINTING;
                                }
                                if (b & 0x10) != 0 {
                                    flags |= actor_flags::SWIMMING;
                                }
                                if (b & 0x20) != 0 {
                                    flags |= actor_flags::INVISIBLE;
                                }
                                if ((b as u8) & 0x80) != 0 {
                                    flags |= actor_flags::GLIDING;
                                }
                                if is_text_display {
                                    flags |= actor_flags::INVISIBLE
                                        | actor_flags::CAN_SHOW_NAMETAG
                                        | actor_flags::ALWAYS_SHOW_NAMETAG;
                                    flags &= !(actor_flags::HAS_GRAVITY
                                        | actor_flags::HAS_COLLISION);
                                }
                            }
                            (1, EntityDataValue::Int(air)) => {
                                let clamped = air.clamp(0, 300) as i16;
                                meta.push((
                                    actor_data_key::AIR_SUPPLY,
                                    ActorDataValue::Short(clamped),
                                ));
                                meta.push((
                                    actor_data_key::AIR_SUPPLY_MAX,
                                    ActorDataValue::Short(300),
                                ));
                                has_flags = true;
                                if clamped >= 300 {
                                    flags |= actor_flags::BREATHING;
                                } else {
                                    flags &= !actor_flags::BREATHING;
                                }
                            }
                            (2, EntityDataValue::OptionalComponent(Some(txt))) => {
                                meta.push((
                                    actor_data_key::NAMETAG,
                                    ActorDataValue::String(java_text_to_bedrock_legacy(&txt)),
                                ));
                            }
                            (3, EntityDataValue::Boolean(vis)) => {
                                meta.push((
                                    actor_data_key::ALWAYS_SHOW_NAMETAG,
                                    ActorDataValue::Byte(i8::from(vis)),
                                ));
                                has_flags = true;
                                if vis {
                                    flags |= actor_flags::CAN_SHOW_NAMETAG
                                        | actor_flags::ALWAYS_SHOW_NAMETAG;
                                } else {
                                    flags &= !(actor_flags::CAN_SHOW_NAMETAG
                                        | actor_flags::ALWAYS_SHOW_NAMETAG);
                                }
                            }
                            (4, EntityDataValue::Boolean(silent)) => {
                                has_flags = true;
                                if silent {
                                    flags |= actor_flags::SILENT;
                                } else {
                                    flags &= !actor_flags::SILENT;
                                }
                            }
                            (5, EntityDataValue::Boolean(no_gravity)) => {
                                has_flags = true;
                                if no_gravity || is_text_display {
                                    flags &= !actor_flags::HAS_GRAVITY;
                                } else {
                                    flags |= actor_flags::HAS_GRAVITY;
                                }
                            }
                            (6, EntityDataValue::Pose(pose)) => {
                                // Java Pose: 1=FallFlying, 3=Swimming, 5=Crouching
                                has_flags = true;
                                flags &= !(actor_flags::GLIDING
                                    | actor_flags::SWIMMING
                                    | actor_flags::SNEAKING);
                                match pose {
                                    1 => flags |= actor_flags::GLIDING,
                                    3 => flags |= actor_flags::SWIMMING,
                                    5 => flags |= actor_flags::SNEAKING,
                                    _ => {}
                                }
                            }
                            (7, EntityDataValue::Int(ticks_frozen)) => {
                                // Java Entity::DATA_TICKS_FROZEN (0..=140) -> Bedrock FreezingEffectStrength (0.0..=1.0).
                                let strength = (ticks_frozen.clamp(0, 140) as f32) / 140.0;
                                meta.push((
                                    actor_data_key::FREEZING_EFFECT_STRENGTH,
                                    ActorDataValue::Float(strength),
                                ));
                            }
                            (8, EntityDataValue::ItemStack(slot))
                                if self.entities.get(&eid.0).is_some_and(|e| e.is_item) =>
                            {
                                // Spawn item actor with real ItemStack & cached throw velocity.
                                // Remove prior actor if stack metadata updates after initial spawn.
                                let bstack = self.java_slot_to_bedrock_with_encoder(&slot, maps);
                                if let Some(ent) = self.entities.get_mut(&eid.0) {
                                    if ent.item_spawned {
                                        out.to_bedrock.push(encode_remove_actor(i64::from(eid.0)));
                                    }
                                    ent.item_spawned = true;
                                    out.to_bedrock.push(self.codec.encode_add_item_actor(
                                        i64::from(eid.0),
                                        eid.0 as u64,
                                        &bstack,
                                        Vec3f::new(ent.x as f32, ent.y as f32, ent.z as f32),
                                        Vec3f::new(ent.vx, ent.vy, ent.vz),
                                        false,
                                    ));
                                }
                            }
                            (8, EntityDataValue::Byte(living_flags))
                                if !self.entities.get(&eid.0).is_some_and(|e| e.is_item) =>
                            {
                                // LivingEntity::DATA_LIVING_ENTITY_FLAGS:
                                // 0x01 = hand active (using item), 0x02 = offhand, 0x04 = riptide spin.
                                let using_item = (living_flags & 0x01) != 0;
                                let using_offhand = (living_flags & 0x02) != 0;
                                let spin_attack = (living_flags & 0x04) != 0;
                                has_flags = true;
                                if using_item {
                                    flags |= actor_flags::USING_ITEM;
                                } else {
                                    flags &= !actor_flags::USING_ITEM;
                                }
                                meta.push((
                                    actor_data_key::USING_ITEM,
                                    ActorDataValue::Byte(i8::from(using_item)),
                                ));
                                if spin_attack {
                                    flags |= ACTOR_FLAG_SPIN_ATTACK;
                                } else {
                                    flags &= !ACTOR_FLAG_SPIN_ATTACK;
                                }
                                let holding_shield = if eid.0 == self.player_entity_id {
                                    if using_offhand {
                                        self.local_off_hand_is_shield
                                    } else {
                                        self.local_hotbar_is_shield
                                            [usize::from(self.local_selected_slot.min(8))]
                                    }
                                } else if let Some(ent) = self.entities.get(&eid.0) {
                                    if using_offhand {
                                        ent.off_hand_is_shield
                                    } else {
                                        ent.main_hand_is_shield
                                    }
                                } else {
                                    false
                                };
                                let blocking = using_item && holding_shield;
                                let prev_blocking = (flags_ext & actor_flags_ext::BLOCKING) != 0;
                                if blocking != prev_blocking {
                                    has_flags_ext = true;
                                    if blocking {
                                        flags_ext |= actor_flags_ext::BLOCKING;
                                    } else {
                                        flags_ext &= !actor_flags_ext::BLOCKING;
                                    }
                                }
                            }
                            (15, EntityDataValue::Float(abs)) if eid.0 == self.player_entity_id => {
                                // Java Player DATA_PLAYER_ABSORPTION_ID -> Bedrock minecraft:absorption
                                self.absorption = abs.max(0.0);
                                let max_abs = self.max_absorption.max(self.absorption).max(16.0);
                                out.to_bedrock.push(encode_update_attributes(
                                    self.player_entity_id as u64,
                                    &[BedrockAttribute {
                                        name: "minecraft:absorption".to_string(),
                                        min: 0.0,
                                        max: max_abs,
                                        value: self.absorption.clamp(0.0, max_abs),
                                        default_value: 0.0,
                                    }],
                                    self.tick,
                                ));
                            }
                            (16, EntityDataValue::Int(swell_dir))
                                if self.entities.get(&eid.0).is_some_and(|e| e.is_creeper) =>
                            {
                                has_flags = true;
                                meta.push((
                                    actor_data_key::SWELL_DIRECTION,
                                    ActorDataValue::Int(swell_dir),
                                ));
                                let was_primed =
                                    self.entities.get(&eid.0).is_some_and(|e| e.creeper_primed);
                                if swell_dir > 0 {
                                    if let Some(ent) = self.entities.get_mut(&eid.0) {
                                        ent.creeper_primed = true;
                                    }
                                    if !was_primed {
                                        out.to_bedrock.push(self.codec.encode_actor_event(
                                            eid.0 as u64,
                                            tables::actor_event::PRIME_CREEPER,
                                            0,
                                        ));
                                    }
                                    flags |= actor_flags::IGNITED;
                                    meta.push((
                                        actor_data_key::FUSE_TIME,
                                        ActorDataValue::Int(30),
                                    ));
                                    meta.push((actor_data_key::SWELL, ActorDataValue::Int(1)));
                                } else {
                                    if let Some(ent) = self.entities.get_mut(&eid.0) {
                                        ent.creeper_primed = false;
                                    }
                                    flags &= !actor_flags::IGNITED;
                                    meta.push((actor_data_key::SWELL, ActorDataValue::Int(0)));
                                }
                            }
                            (16, EntityDataValue::Boolean(is_baby)) => {
                                has_flags = true;
                                if is_baby {
                                    flags |= actor_flags::BABY;
                                } else {
                                    flags &= !actor_flags::BABY;
                                }
                                meta.push((
                                    actor_data_key::SCALE,
                                    ActorDataValue::Float(if is_baby { 0.5 } else { 1.0 }),
                                ));
                            }
                            (17, EntityDataValue::Boolean(powered))
                                if self.entities.get(&eid.0).is_some_and(|e| e.is_creeper) =>
                            {
                                has_flags = true;
                                if powered {
                                    flags |= actor_flags::POWERED;
                                } else {
                                    flags &= !actor_flags::POWERED;
                                }
                            }
                            (18, EntityDataValue::Boolean(ignited))
                                if self.entities.get(&eid.0).is_some_and(|e| e.is_creeper) =>
                            {
                                has_flags = true;
                                if ignited {
                                    flags |= actor_flags::IGNITED;
                                    meta.push((
                                        actor_data_key::FUSE_TIME,
                                        ActorDataValue::Int(30),
                                    ));
                                } else {
                                    flags &= !actor_flags::IGNITED;
                                }
                            }
                            (17, EntityDataValue::Byte(sheep_data))
                                if self
                                    .entities
                                    .get(&eid.0)
                                    .is_some_and(|e| e.entity_type == self.sheep_entity_type_id) =>
                            {
                                meta.push((
                                    actor_data_key::COLOR_INDEX,
                                    ActorDataValue::Byte(sheep_data & 0x0F),
                                ));
                                has_flags = true;
                                if (sheep_data & 0x10) != 0 {
                                    flags |= actor_flags::SHEARED;
                                } else {
                                    flags &= !actor_flags::SHEARED;
                                }
                            }
                            (23, EntityDataValue::Component(txt)) if is_text_display => {
                                has_flags = true;
                                flags |= actor_flags::INVISIBLE
                                    | actor_flags::CAN_SHOW_NAMETAG
                                    | actor_flags::ALWAYS_SHOW_NAMETAG;
                                flags &= !(actor_flags::HAS_GRAVITY | actor_flags::HAS_COLLISION);
                                meta.push((
                                    actor_data_key::NAMETAG,
                                    ActorDataValue::String(java_text_to_bedrock_legacy(&txt)),
                                ));
                                meta.push((
                                    tables::DATA_KEY_ALWAYS_SHOW_NAMETAG,
                                    ActorDataValue::Byte(1),
                                ));
                            }
                            _ => {}
                        }
                    }
                    self.entity_flags.insert(eid.0, flags);
                    self.entity_flags_ext.insert(eid.0, flags_ext);
                    if has_flags {
                        meta.insert(0, (actor_data_key::FLAGS, ActorDataValue::Long(flags as i64)));
                    }
                    if has_flags_ext {
                        meta.push((
                            actor_data_key::FLAGS_EXTENDED,
                            ActorDataValue::Long(flags_ext as i64),
                        ));
                    }
                    if !meta.is_empty() {
                        out.to_bedrock.push(self.codec.encode_set_actor_data(&SetActorDataPacket {
                            runtime_id: eid.0 as u64,
                            metadata: meta,
                            int_properties: Vec::new(),
                            float_properties: Vec::new(),
                            tick: self.tick,
                        }));
                    }
                }
            }
            id if id == jc::SET_EQUIPMENT => {
                if let Ok(pkt) = jw::SetEquipment::decode(&mut r) {
                    let shield_nid = maps.shield_network_id();
                    let mut armor_dirty = false;
                    let mut armor = self
                        .entities
                        .get(&pkt.entity)
                        .map(|e| e.armor.clone())
                        .unwrap_or_else(|| std::array::from_fn(|_| BedrockItemStack::air()));
                    for e in pkt.slots {
                        let bstack = self.java_slot_to_bedrock_with_encoder(&e.stack, maps);
                        let is_shield = shield_nid != 0 && bstack.network_id == shield_nid;
                        match e.slot {
                            EquipmentSlot::MainHand => {
                                if let Some(ent) = self.entities.get_mut(&pkt.entity) {
                                    ent.main_hand_is_shield = is_shield;
                                }
                                out.to_bedrock.push(self.codec.encode_mob_equipment(
                                    pkt.entity as u64,
                                    &bstack,
                                    0,
                                    0,
                                ));
                            }
                            EquipmentSlot::OffHand => {
                                if let Some(ent) = self.entities.get_mut(&pkt.entity) {
                                    ent.off_hand_is_shield = is_shield;
                                }
                                // Remote entity offhand MUST use MobEquipment(window_id = 119),
                                // never InventorySlot(119, 0) which overwrites the local player's offhand!
                                out.to_bedrock.push(self.codec.encode_mob_equipment_window(
                                    pkt.entity as u64,
                                    &bstack,
                                    0,
                                    0,
                                    119,
                                ));
                            }
                            EquipmentSlot::Head => {
                                armor[0] = bstack;
                                armor_dirty = true;
                            }
                            EquipmentSlot::Chest => {
                                armor[1] = bstack;
                                armor_dirty = true;
                            }
                            EquipmentSlot::Legs => {
                                armor[2] = bstack;
                                armor_dirty = true;
                            }
                            EquipmentSlot::Feet => {
                                armor[3] = bstack;
                                armor_dirty = true;
                            }
                            EquipmentSlot::Body => {
                                armor[4] = bstack;
                                armor_dirty = true;
                            }
                            _ => {}
                        }
                    }
                    if armor_dirty {
                        out.to_bedrock.push(self.codec.encode_mob_armor_equipment(
                            pkt.entity as u64,
                            &armor[0],
                            &armor[1],
                            &armor[2],
                            &armor[3],
                            &armor[4],
                        ));
                        if let Some(ent) = self.entities.get_mut(&pkt.entity) {
                            ent.armor = armor;
                        }
                    }
                }
            }
            id if id == jc::REMOVE_ENTITIES => {
                if let Ok(pkt) = jw::RemoveEntities::decode(&mut r) {
                    for eid in pkt.entity_ids {
                        if let Some(frame) = self.item_frame_cache.remove(&eid) {
                            if self.item_frame_by_pos.get(&frame.pos) == Some(&eid) {
                                self.item_frame_by_pos.remove(&frame.pos);
                            }
                            out.to_bedrock.push(self.codec.encode_update_block(
                                frame.pos,
                                maps.air_runtime_id,
                                3,
                                0,
                            ));
                            continue;
                        }
                        self.entities.remove(&eid);
                        self.vehicle_passengers.remove(&eid);
                        self.entity_flags.remove(&eid);
                        self.entity_flags_ext.remove(&eid);
                        self.last_hurt_tick.remove(&eid);
                        out.to_bedrock.push(encode_remove_actor(i64::from(eid)));
                    }
                }
            }
            id if id == jc::HURT_ANIMATION => {
                if let Ok(eid) = VarInt::decode(&mut r) {
                    // Deduplicate against same-tick DamageEvent so the victim does not flash twice.
                    if self.last_hurt_tick.get(&eid.0).copied() != Some(self.tick) {
                        self.last_hurt_tick.insert(eid.0, self.tick);
                        out.to_bedrock.push(self.codec.encode_actor_event(
                            eid.0 as u64,
                            tables::actor_event::HURT,
                            0,
                        ));
                    }
                }
            }
            id if id == jc::DAMAGE_EVENT => {
                if let Ok(pkt) = jw::DamageEvent::decode(&mut r) {
                    if self.last_hurt_tick.get(&pkt.entity_id).copied() != Some(self.tick) {
                        self.last_hurt_tick.insert(pkt.entity_id, self.tick);
                        out.to_bedrock.push(self.codec.encode_actor_event(
                            pkt.entity_id as u64,
                            tables::actor_event::HURT,
                            0,
                        ));
                    }
                }
            }
            id if id == jc::ENTITY_EVENT => {
                if let (Ok(entity_id), Ok(event_id)) = (i32::decode(&mut r), u8::decode(&mut r)) {
                    let pos = self
                        .entities
                        .get(&entity_id)
                        .map(|e| Vec3f::new(e.x as f32, e.y as f32, e.z as f32))
                        .unwrap_or_else(|| {
                            Vec3f::new(self.pos_x as f32, self.pos_y as f32, self.pos_z as f32)
                        });
                    match event_id {
                        9 => out.to_bedrock.push(self.codec.encode_actor_event(
                            entity_id as u64,
                            tables::actor_event::FEED,
                            0,
                        )),
                        18 => out.to_bedrock.push(self.codec.encode_actor_event(
                            entity_id as u64,
                            tables::actor_event::LOVE_HEARTS,
                            0,
                        )),
                        29 => out.to_bedrock.push(self.codec.encode_play_sound(
                            "item.shield.block",
                            pos,
                            1.0,
                            1.0,
                        )),
                        30 => {
                            out.to_bedrock.push(self.codec.encode_play_sound(
                                "random.break",
                                pos,
                                1.0,
                                1.0,
                            ));
                            if entity_id == self.player_entity_id {
                                self.clear_local_blocking_and_emit(&mut out.to_bedrock);
                            }
                        }
                        47..=52 | 65 | 68 => out.to_bedrock.push(self.codec.encode_play_sound(
                            "random.break",
                            pos,
                            1.0,
                            1.0,
                        )),
                        other => {
                            if let Some(bedrock_ev) =
                                tables::java_entity_event_to_bedrock_actor_event(other)
                            {
                                out.to_bedrock.push(self.codec.encode_actor_event(
                                    entity_id as u64,
                                    bedrock_ev,
                                    0,
                                ));
                            }
                        }
                    }
                }
            }
            id if id == jc::ANIMATE => {
                if let Ok(pkt) = jw::Animate::decode(&mut r) {
                    let is_non_player_mob = pkt.id != self.player_entity_id
                        && self.entities.get(&pkt.id).is_some_and(|e| !e.is_player);
                    if matches!(pkt.action, 0 | 3) && is_non_player_mob {
                        // Bedrock plays melee arm-swing animations on non-player mobs via
                        // `ActorEvent::START_ATTACKING` (4); `Animate(1)` only animates players.
                        out.to_bedrock.push(self.codec.encode_actor_event(
                            pkt.id as u64,
                            tables::actor_event::START_ATTACKING,
                            0,
                        ));
                    } else {
                        let bedrock_action = match pkt.action {
                            0 | 3 => Some(1), // SwingArm
                            2 => Some(3),     // StopSleep
                            4 => Some(4),     // CriticalHit
                            5 => Some(5),     // MagicCriticalHit
                            _ => None,
                        };
                        if let Some(act) = bedrock_action {
                            out.to_bedrock
                                .push(self.codec.encode_animate(act, pkt.id as u64));
                        }
                    }
                }
            }
            id if id == jc::SWING_ANIMATION => {
                if let Ok(pkt) = jw::SwingAnimation::decode(&mut r) {
                    let is_non_player_mob = pkt.entity_id != self.player_entity_id
                        && self
                            .entities
                            .get(&pkt.entity_id)
                            .is_some_and(|e| !e.is_player);
                    if is_non_player_mob {
                        out.to_bedrock.push(self.codec.encode_actor_event(
                            pkt.entity_id as u64,
                            tables::actor_event::START_ATTACKING,
                            0,
                        ));
                    } else {
                        out.to_bedrock
                            .push(self.codec.encode_animate(1, pkt.entity_id as u64));
                    }
                }
            }
            id if id == jc::UPDATE_MOB_EFFECT => {
                if let (Ok(eid), Ok(effect), Ok(amp), Ok(dur), Ok(flags)) = (
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    u8::decode(&mut r),
                ) {
                    let bedrock_eff = java_mob_effect_id_to_bedrock(effect.0, maps);
                    out.to_bedrock.push(encode_mob_effect(
                        eid.0 as u64,
                        1, // Add
                        bedrock_eff,
                        amp.0,
                        (flags & 2) != 0,
                        dur.0,
                        self.tick,
                        (flags & 1) != 0,
                    ));
                }
            }
            id if id == jc::REMOVE_MOB_EFFECT => {
                if let (Ok(eid), Ok(effect)) = (VarInt::decode(&mut r), VarInt::decode(&mut r)) {
                    let bedrock_eff = java_mob_effect_id_to_bedrock(effect.0, maps);
                    out.to_bedrock.push(encode_mob_effect(
                        eid.0 as u64,
                        3, // Remove
                        bedrock_eff,
                        0,
                        false,
                        0,
                        self.tick,
                        false,
                    ));
                }
            }
            id if id == jc::SET_PASSENGERS => {
                if let Ok(pkt) = jw::SetPassengers::decode(&mut r) {
                    // Unlink previous passengers no longer riding and reset their seat metadata.
                    if let Some(prev) = self.vehicle_passengers.get(&pkt.vehicle).cloned() {
                        for old_p in prev {
                            if !pkt.passengers.contains(&old_p) {
                                out.to_bedrock.push(self.codec.encode_set_actor_data(
                                    &SetActorDataPacket {
                                        runtime_id: old_p as u64,
                                        metadata: vec![
                                            (
                                                tables::DATA_KEY_SEAT_OFFSET,
                                                ActorDataValue::Vec3f(Vec3f::ZERO),
                                            ),
                                            (
                                                tables::DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION,
                                                ActorDataValue::Byte(0),
                                            ),
                                            (
                                                tables::DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION_DEGREES,
                                                ActorDataValue::Float(0.0),
                                            ),
                                            (
                                                tables::DATA_KEY_SEAT_ROTATION_OFFSET,
                                                ActorDataValue::Byte(0),
                                            ),
                                            (
                                                tables::DATA_KEY_SEAT_ROTATION_OFFSET_DEGREES,
                                                ActorDataValue::Float(0.0),
                                            ),
                                        ],
                                        int_properties: Vec::new(),
                                        float_properties: Vec::new(),
                                        tick: self.tick,
                                    },
                                ));
                                out.to_bedrock.push(encode_set_entity_link(
                                    i64::from(pkt.vehicle),
                                    i64::from(old_p),
                                    0,
                                    true,
                                    false,
                                    0.0,
                                ));
                            }
                        }
                    }
                    let veh_name = self
                        .entities
                        .get(&pkt.vehicle)
                        .and_then(|veh| {
                            mc_data::registry::entry_name("minecraft:entity_type", veh.entity_type)
                        })
                        .unwrap_or("");
                    let passenger_count = pkt.passengers.len();
                    for (idx, &p) in pkt.passengers.iter().enumerate() {
                        let seat = tables::vehicle_seat_config(veh_name, idx, passenger_count);
                        out.to_bedrock.push(self.codec.encode_set_actor_data(
                            &SetActorDataPacket {
                                runtime_id: p as u64,
                                metadata: vec![
                                    (
                                        tables::DATA_KEY_SEAT_OFFSET,
                                        ActorDataValue::Vec3f(Vec3f::new(
                                            seat.offset[0],
                                            seat.offset[1],
                                            seat.offset[2],
                                        )),
                                    ),
                                    (
                                        tables::DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION,
                                        ActorDataValue::Byte(i8::from(seat.lock_rotation)),
                                    ),
                                    (
                                        tables::DATA_KEY_SEAT_LOCK_PASSENGER_ROTATION_DEGREES,
                                        ActorDataValue::Float(seat.lock_rotation_degrees),
                                    ),
                                    (
                                        tables::DATA_KEY_SEAT_ROTATION_OFFSET,
                                        ActorDataValue::Byte(i8::from(seat.rotation_offset)),
                                    ),
                                    (
                                        tables::DATA_KEY_SEAT_ROTATION_OFFSET_DEGREES,
                                        ActorDataValue::Float(seat.rotation_offset_degrees),
                                    ),
                                ],
                                int_properties: Vec::new(),
                                float_properties: Vec::new(),
                                tick: self.tick,
                            },
                        ));
                        let link_type = if idx == 0 { 1 } else { 2 };
                        out.to_bedrock.push(encode_set_entity_link(
                            i64::from(pkt.vehicle),
                            i64::from(p),
                            link_type,
                            true,
                            false,
                            0.0,
                        ));
                    }
                    self.vehicle_passengers.insert(pkt.vehicle, pkt.passengers);
                }
            }
            id if id == jc::OPEN_SCREEN => {
                if let (Ok(cid), Ok(menu_type)) = (VarInt::decode(&mut r), VarInt::decode(&mut r)) {
                    let window_id = (cid.0.clamp(1, 100)) as u8;
                    if self.override_opened_window == Some(window_id) {
                        // Authoritative OpenContainer override already emitted ContainerOpen for this
                        // window_id; consume the marker and skip duplicate ContainerOpen.
                        self.override_opened_window = None;
                    } else {
                        let container_type = java_menu_type_to_bedrock(menu_type.0);
                        let local_count = java_menu_local_slot_count(menu_type.0);
                        let pos = self.last_interacted_block.unwrap_or_else(|| {
                            BedrockBlockPos::new(
                                self.pos_x as i32,
                                self.pos_y as i32,
                                self.pos_z as i32,
                            )
                        });
                        self.open_container_id = Some(window_id);
                        self.open_container_type = container_type;
                        self.open_container_local_count = local_count;
                        self.open_container_menu_type = menu_type.0;
                        self.open_container_entity_id = -1;
                        out.to_bedrock.push(self.codec.encode_container_open(
                            window_id,
                            container_type,
                            pos,
                            -1,
                        ));
                    }
                }
            }
            id if id == jc::MOUNT_SCREEN_OPEN => {
                if let (Ok(cid), Ok(cols), Ok(entity_id)) = (
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    i32::decode(&mut r),
                ) {
                    let window_id = (cid.0.clamp(1, 100)) as u8;
                    if self.override_opened_window == Some(window_id) {
                        self.override_opened_window = None;
                    } else {
                        let local_count = 2usize.saturating_add((cols.0.max(0) as usize) * 3);
                        self.open_container_id = Some(window_id);
                        self.open_container_type = 12; // ContainerTypeHorse
                        self.open_container_local_count = local_count;
                        self.open_container_menu_type = -2;
                        self.open_container_entity_id = i64::from(entity_id);
                        out.to_bedrock.push(self.codec.encode_container_open(
                            window_id,
                            12,
                            BedrockBlockPos::default(),
                            i64::from(entity_id),
                        ));
                    }
                }
            }
            id if id == jc::CONTAINER_CLOSE => {
                if let Ok(cid) = VarInt::decode(&mut r) {
                    let window_id = (cid.0.clamp(0, 127)) as u8;
                    let ctype = if self.open_container_id == Some(window_id) {
                        let ct = self.open_container_type;
                        self.clear_open_container();
                        ct
                    } else {
                        0
                    };
                    out.to_bedrock
                        .push(encode_container_close(window_id, ctype, true));
                }
            }
            id if id == jc::CONTAINER_SET_CONTENT => {
                if let (Ok(cid), Ok(state_id), Ok(count)) = (
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                ) {
                    self.last_container_state_id = state_id.0;
                    let shield_nid = maps.shield_network_id();
                    let n_items = count.0.clamp(0, 128) as usize;
                    let mut items = Vec::with_capacity(n_items);
                    let mut charged_flags = Vec::with_capacity(n_items);
                    for _ in 0..n_items {
                        match Slot::decode(&mut r) {
                            Ok(s) => {
                                charged_flags.push(slot_is_charged_crossbow(&s));
                                items.push(self.java_slot_to_bedrock_with_encoder(&s, maps));
                            }
                            Err(_) => break,
                        }
                    }
                    let carried = Slot::decode(&mut r)
                        .ok()
                        .map(|s| self.java_slot_to_bedrock_with_encoder(&s, maps));

                    if cid.0 == 0 && items.len() >= 45 {
                        // Java InventoryMenu (cid 0): 5..=8 armor, 9..=35 main inv, 36..=44 hotbar, 45 offhand.
                        // Bedrock WindowIDInventory (0): 0..=8 hotbar, 9..=35 main inv;
                        // WindowIDArmour (120): 0..=3 head/chest/legs/feet; WindowIDOffHand (119): 0.
                        let mut inv36 = Vec::with_capacity(36);
                        let mut crossbow_events = Vec::new();
                        for (hb, slot) in items[36..45].iter().enumerate() {
                            self.local_hotbar_is_shield[hb] =
                                shield_nid != 0 && slot.network_id == shield_nid;
                            let is_cb = charged_flags.get(36 + hb).copied().unwrap_or(false);
                            self.update_local_hotbar_crossbow(hb, is_cb, &mut crossbow_events);
                            inv36.push(slot.clone());
                        }
                        for slot in &items[9..36] {
                            inv36.push(slot.clone());
                        }
                        out.to_bedrock.push(self.codec.encode_inventory_content_tracked(
                            0,
                            &inv36,
                            &mut out.emitted_slot_ids,
                        ));
                        out.to_bedrock.push(self.codec.encode_inventory_content_tracked(
                            120,
                            &items[5..9],
                            &mut out.emitted_slot_ids,
                        ));
                        if let Some(offhand) = items.get(45) {
                            self.local_off_hand_is_shield =
                                shield_nid != 0 && offhand.network_id == shield_nid;
                            let is_cb = charged_flags.get(45).copied().unwrap_or(false);
                            self.update_local_offhand_crossbow(is_cb, &mut crossbow_events);
                            out.to_bedrock.push(
                                self.codec.encode_inventory_content_tracked(
                                    119,
                                    std::slice::from_ref(offhand),
                                    &mut out.emitted_slot_ids,
                                ),
                            );
                        }
                        out.to_bedrock.extend(crossbow_events);
                    } else if cid.0 > 0 {
                        let wid = cid.0 as u8;
                        let is_open_win = self.open_container_id == Some(wid);
                        let ctype = if is_open_win { self.open_container_type } else { 0 };
                        let local_count = if is_open_win && self.open_container_local_count > 0 {
                            self.open_container_local_count.min(items.len())
                        } else {
                            items.len().saturating_sub(36)
                        };

                        if is_ui_workstation_container(ctype) {
                            // 0-storage UI workstations map input slots onto WindowIDUI (124)
                            // and must never receive InventoryContent(window_id = cid).
                            for (idx, item) in items[..local_count].iter().enumerate() {
                                if let Some(ui_slot) = map_workstation_java_slot_to_ui(ctype, idx) {
                                    out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                        124,
                                        ui_slot,
                                        item,
                                        &mut out.emitted_slot_ids,
                                    ));
                                }
                            }
                        } else if local_count > 0 {
                            let locals: Vec<BedrockItemStack> = if ctype == 4 && local_count >= 5 {
                                // BrewingStand: Java [0..2=bottles, 3=ing, 4=fuel] -> Bedrock [0=ing, 1..3=bottles, 4=fuel].
                                vec![
                                    items[3].clone(),
                                    items[0].clone(),
                                    items[1].clone(),
                                    items[2].clone(),
                                    items[4].clone(),
                                ]
                            } else if ctype == 0 && local_count < 27 {
                                // Pad 9x1/9x2 virtual chest GUIs to Bedrock 27-slot single chest.
                                let mut padded = items[..local_count].to_vec();
                                padded.resize(27, BedrockItemStack::air());
                                padded
                            } else if ctype == 0 && local_count > 27 && local_count < 54 {
                                // Pad 9x4/9x5 virtual chest GUIs to Bedrock 54-slot double chest.
                                let mut padded = items[..local_count].to_vec();
                                padded.resize(54, BedrockItemStack::air());
                                padded
                            } else {
                                items[..local_count].to_vec()
                            };
                            out.to_bedrock.push(self.codec.encode_inventory_content_tracked(
                                cid.0 as u32,
                                &locals,
                                &mut out.emitted_slot_ids,
                            ));
                        }

                        // Sync trailing 36 player inventory slots (main 27 + hotbar 9) to Window 0.
                        if items.len() >= local_count + 36 {
                            let player_slice = &items[local_count..local_count + 36];
                            let mut inv36 = Vec::with_capacity(36);
                            let mut crossbow_events = Vec::new();
                            for (hb, slot) in player_slice[27..36].iter().enumerate() {
                                self.local_hotbar_is_shield[hb] =
                                    shield_nid != 0 && slot.network_id == shield_nid;
                                let is_cb = charged_flags
                                    .get(local_count + 27 + hb)
                                    .copied()
                                    .unwrap_or(false);
                                self.update_local_hotbar_crossbow(hb, is_cb, &mut crossbow_events);
                                inv36.push(slot.clone());
                            }
                            for slot in &player_slice[0..27] {
                                inv36.push(slot.clone());
                            }
                            out.to_bedrock.push(self.codec.encode_inventory_content_tracked(
                                0,
                                &inv36,
                                &mut out.emitted_slot_ids,
                            ));
                            out.to_bedrock.extend(crossbow_events);
                        }
                    }

                    if let Some(cursor) = carried {
                        out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                            124,
                            0,
                            &cursor,
                            &mut out.emitted_slot_ids,
                        ));
                    }
                }
            }
            id if id == jc::CONTAINER_SET_SLOT => {
                if let (Ok(cid), Ok(state_id), Ok(slot_idx), Ok(slot)) = (
                    VarInt::decode(&mut r),
                    VarInt::decode(&mut r),
                    i16::decode(&mut r),
                    Slot::decode(&mut r),
                ) {
                    self.last_container_state_id = state_id.0;
                    let is_charged_cb = slot_is_charged_crossbow(&slot);
                    let bstack = self.java_slot_to_bedrock_with_encoder(&slot, maps);
                    let shield_nid = maps.shield_network_id();
                    let is_shield = shield_nid != 0 && bstack.network_id == shield_nid;
                    if cid.0 == 0 {
                        match slot_idx {
                            1..=4 => {
                                // 2x2 player crafting grid -> WindowIDUI (124) slots 28..=31
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    124,
                                    (27 + slot_idx) as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                            }
                            36..=44 => {
                                let hb = (slot_idx - 36) as usize;
                                self.local_hotbar_is_shield[hb] = is_shield;
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    0,
                                    hb as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                                self.update_local_hotbar_crossbow(
                                    hb,
                                    is_charged_cb,
                                    &mut out.to_bedrock,
                                );
                            }
                            9..=35 => {
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    0,
                                    slot_idx as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                            }
                            5..=8 => {
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    120,
                                    (slot_idx - 5) as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                            }
                            45 => {
                                self.local_off_hand_is_shield = is_shield;
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    119,
                                    0,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                                self.update_local_offhand_crossbow(
                                    is_charged_cb,
                                    &mut out.to_bedrock,
                                );
                            }
                            _ => {}
                        }
                    } else if cid.0 == -1 {
                        // Cursor item -> WindowIDUI (124) slot 0
                        out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                            124,
                            0,
                            &bstack,
                            &mut out.emitted_slot_ids,
                        ));
                    } else if slot_idx >= 0 {
                        let wid = cid.0 as u8;
                        let s = slot_idx as usize;
                        let is_open_win = self.open_container_id == Some(wid);
                        let ctype = if is_open_win { self.open_container_type } else { 0 };
                        let local_count = if is_open_win && self.open_container_local_count > 0 {
                            self.open_container_local_count
                        } else {
                            usize::MAX
                        };
                        if s >= local_count && s < local_count.saturating_add(36) {
                            let rel = s - local_count;
                            let mut hb_updated = None;
                            let inv_slot = if rel < 27 {
                                9 + rel
                            } else {
                                let hb = rel - 27;
                                self.local_hotbar_is_shield[hb] = is_shield;
                                hb_updated = Some(hb);
                                hb
                            };
                            out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                0,
                                inv_slot as u32,
                                &bstack,
                                &mut out.emitted_slot_ids,
                            ));
                            if let Some(hb) = hb_updated {
                                self.update_local_hotbar_crossbow(
                                    hb,
                                    is_charged_cb,
                                    &mut out.to_bedrock,
                                );
                            }
                        } else if s < local_count {
                            if is_ui_workstation_container(ctype) {
                                if let Some(ui_slot) = map_workstation_java_slot_to_ui(ctype, s) {
                                    out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                        124,
                                        ui_slot,
                                        &bstack,
                                        &mut out.emitted_slot_ids,
                                    ));
                                }
                            } else if ctype == 4 {
                                // BrewingStand slot remap: Java 0..2->1..3, 3->0, 4->4
                                let remapped = match s {
                                    0 => 1,
                                    1 => 2,
                                    2 => 3,
                                    3 => 0,
                                    other => other,
                                };
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    cid.0 as u32,
                                    remapped as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                            } else {
                                out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                    cid.0 as u32,
                                    s as u32,
                                    &bstack,
                                    &mut out.emitted_slot_ids,
                                ));
                            }
                        }
                    }
                }
            }
            id if id == jc::SET_PLAYER_INVENTORY => {
                if let (Ok(slot_idx), Ok(slot)) = (VarInt::decode(&mut r), Slot::decode(&mut r)) {
                    let is_charged_cb = slot_is_charged_crossbow(&slot);
                    let bstack = self.java_slot_to_bedrock_with_encoder(&slot, maps);
                    let shield_nid = maps.shield_network_id();
                    let is_shield = shield_nid != 0 && bstack.network_id == shield_nid;
                    match slot_idx.0 {
                        0..=35 => {
                            if slot_idx.0 < 9 {
                                self.local_hotbar_is_shield[slot_idx.0 as usize] = is_shield;
                            }
                            out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                0,
                                slot_idx.0 as u32,
                                &bstack,
                                &mut out.emitted_slot_ids,
                            ));
                            if slot_idx.0 < 9 {
                                self.update_local_hotbar_crossbow(
                                    slot_idx.0 as usize,
                                    is_charged_cb,
                                    &mut out.to_bedrock,
                                );
                            }
                        }
                        36..=39 => {
                            // Java Inventory armor order is 36=feet, 37=legs, 38=chest, 39=head;
                            // Bedrock WindowIDArmour (120) is 0=head, 1=chest, 2=legs, 3=feet.
                            out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                120,
                                (39 - slot_idx.0) as u32,
                                &bstack,
                                &mut out.emitted_slot_ids,
                            ));
                        }
                        40 => {
                            self.local_off_hand_is_shield = is_shield;
                            out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                                119,
                                0,
                                &bstack,
                                &mut out.emitted_slot_ids,
                            ));
                            self.update_local_offhand_crossbow(
                                is_charged_cb,
                                &mut out.to_bedrock,
                            );
                        }
                        _ => {}
                    }
                }
            }
            id if id == jc::SET_CURSOR_ITEM => {
                if let Ok(slot) = Slot::decode(&mut r) {
                    let bstack = self.java_slot_to_bedrock_with_encoder(&slot, maps);
                    out.to_bedrock.push(self.codec.encode_inventory_slot_tracked(
                        124,
                        0,
                        &bstack,
                        &mut out.emitted_slot_ids,
                    ));
                }
            }
            id if id == jc::CONTAINER_SET_DATA => {
                if let (Ok(cid), Ok(prop), Ok(val)) = (
                    VarInt::decode(&mut r),
                    i16::decode(&mut r),
                    i16::decode(&mut r),
                ) {
                    let wid = cid.0 as u8;
                    let ctype = if self.open_container_id == Some(wid) {
                        self.open_container_type
                    } else {
                        0
                    };
                    match ctype {
                        // Furnace (2), BlastFurnace (27), Smoker (28):
                        // Java 0=litTime, 1=litDuration, 2=cookTime, 3=cookTotal
                        // Bedrock 0=TickCount(cookTime), 1=LitTime, 2=LitDuration, 3=cookTotal/StoredXP
                        2 | 27 | 28 => {
                            let bedrock_prop = match prop {
                                0 => Some(1),
                                1 => Some(2),
                                2 => Some(0),
                                3 => Some(3),
                                _ => None,
                            };
                            if let Some(bp) = bedrock_prop {
                                out.to_bedrock.push(encode_container_set_data(
                                    wid,
                                    bp,
                                    i32::from(val),
                                ));
                            }
                        }
                        // BrewingStand (4): Java 0=brewTime, 1=fuelAmt -> Bedrock 0=brewTime, 1=fuelAmt, 2=fuelTotal(20)
                        4 => match prop {
                            0 => out.to_bedrock.push(encode_container_set_data(
                                wid,
                                0,
                                i32::from(val),
                            )),
                            1 => {
                                out.to_bedrock.push(encode_container_set_data(
                                    wid,
                                    1,
                                    i32::from(val),
                                ));
                                out.to_bedrock.push(encode_container_set_data(wid, 2, 20));
                            }
                            _ => {}
                        },
                        // Beacon (13): Java 0=levels, 1=primary(mob_effect+1, 0=none), 2=secondary(mob_effect+1, 0=none)
                        13 => {
                            match prop {
                                0 => self.beacon_levels = i32::from(val).max(0),
                                1 => {
                                    self.beacon_primary = if val > 0 {
                                        java_mob_effect_id_to_bedrock(i32::from(val) - 1, maps)
                                    } else {
                                        0
                                    };
                                }
                                2 => {
                                    self.beacon_secondary = if val > 0 {
                                        java_mob_effect_id_to_bedrock(i32::from(val) - 1, maps)
                                    } else {
                                        0
                                    };
                                }
                                _ => {}
                            }
                            if let Some(pos) = self.last_interacted_block {
                                out.to_bedrock.push(self.emit_beacon_block_entity(pos));
                            }
                        }
                        // Crafter (36): Java properties 0..=8 toggle slot disabled bitmask; emit
                        // updated Crafter BlockActorData + ContainerSetData.
                        36 => {
                            if (0..=8).contains(&prop) {
                                let bit = 1u16 << (prop as u16);
                                if val != 0 {
                                    self.crafter_disabled_mask |= bit;
                                } else {
                                    self.crafter_disabled_mask &= !bit;
                                }
                                if let Some(pos) = self.last_interacted_block {
                                    out.to_bedrock.push(self.emit_crafter_block_entity(pos));
                                }
                            }
                            out.to_bedrock.push(encode_container_set_data(
                                wid,
                                i32::from(prop),
                                i32::from(val),
                            ));
                        }
                        // Suppress raw Java property IDs on UI workstations where Bedrock uses
                        // separate packets (e.g. PlayerEnchantOptions for Enchantment).
                        3 | 5 | 24 | 25 | 29 => {}
                        _ => {
                            out.to_bedrock.push(encode_container_set_data(
                                wid,
                                i32::from(prop),
                                i32::from(val),
                            ));
                        }
                    }
                }
            }
            id if id == jc::MERCHANT_OFFERS => {
                if let Ok(pkt) = jw::MerchantOffers::decode(&mut r) {
                    let mut recipe_tags = Vec::with_capacity(pkt.offers.0.len());
                    for (idx, offer) in pkt.offers.0.iter().enumerate() {
                        let mut rec = Compound::new();
                        let cost_a_stack = offer.base_cost_a.item_stack();
                        rec.insert(
                            "buyA",
                            Tag::Compound(java_item_to_trade_nbt(&cost_a_stack, maps)),
                        );
                        rec.insert("buyCountA", Tag::Int(offer.base_cost_a.count));
                        if let Some(ref b) = offer.cost_b {
                            let cost_b_stack = b.item_stack();
                            rec.insert(
                                "buyB",
                                Tag::Compound(java_item_to_trade_nbt(&cost_b_stack, maps)),
                            );
                            rec.insert("buyCountB", Tag::Int(b.count));
                        } else {
                            rec.insert("buyCountB", Tag::Int(0));
                        }
                        rec.insert(
                            "sell",
                            Tag::Compound(java_item_to_trade_nbt(&offer.result, maps)),
                        );
                        rec.insert("uses", Tag::Int(offer.uses));
                        rec.insert("maxUses", Tag::Int(offer.max_uses));
                        rec.insert("rewardExp", Tag::Byte(i8::from(offer.reward_exp)));
                        rec.insert("traderExp", Tag::Int(offer.xp));
                        rec.insert("tier", Tag::Int((pkt.villager_level - 1).max(0)));
                        rec.insert("demand", Tag::Int(offer.demand));
                        rec.insert("priceMultiplierA", Tag::Float(offer.price_multiplier));
                        rec.insert("priceMultiplierB", Tag::Float(0.0));
                        rec.insert("netId", Tag::Int((idx + 1) as i32));
                        recipe_tags.push(Tag::Compound(rec));
                    }
                    let mut offers_nbt = Compound::new();
                    offers_nbt.insert("Recipes", Tag::List(List(recipe_tags)));
                    out.to_bedrock.push(encode_update_trade(
                        pkt.container_id as u8,
                        15, // ContainerTypeTrading
                        pkt.offers.0.len() as i32,
                        pkt.villager_level.max(1),
                        self.open_container_entity_id,
                        i64::from(self.player_entity_id),
                        "Villager",
                        true,
                        true, // demandBasedPrices
                        &offers_nbt,
                    ));
                }
            }
            id if id == jc::MAP_ITEM_DATA => {
                if let Ok(pkt) = MapItemData::decode(&mut r) {
                    let map_id = i64::from(pkt.map_id);
                    let included = [map_id];
                    let decos: Option<Vec<BedrockMapDecoration>> =
                        pkt.decorations.as_ref().map(|list| {
                            list.iter()
                                .map(|d| BedrockMapDecoration {
                                    deco_type: tables::java_map_decoration_to_bedrock(d.type_id),
                                    rotation: (d.rot & 0x0F) as u8,
                                    x: (i16::from(d.x) + 128).clamp(0, 255) as u8,
                                    y: (i16::from(d.y) + 128).clamp(0, 255) as u8,
                                    label: d.name.clone().unwrap_or_default(),
                                    rgba: map_decoration_rgba(d.type_id),
                                })
                                .collect()
                        });
                    let tracked: Option<Vec<BedrockMapTrackedObject>> = None;
                    let pixels: Option<Vec<[u8; 4]>> = pkt.color_patch.as_ref().map(|patch| {
                        patch
                            .colors
                            .iter()
                            .map(|&b| tables::java_map_color_to_rgba(b))
                            .collect()
                    });
                    let (width, height, x_offset, y_offset) = match pkt.color_patch {
                        Some(ref patch) => (
                            Some(i32::from(patch.width)),
                            Some(i32::from(patch.height)),
                            Some(i32::from(patch.start_x)),
                            Some(i32::from(patch.start_y)),
                        ),
                        None => (None, None, None, None),
                    };
                    out.to_bedrock
                        .push(self.codec.encode_map_item_data(&BedrockMapItemData {
                            map_id,
                            dimension: self.dimension.clamp(0, 2) as u8,
                            locked: pkt.locked,
                            origin: BedrockBlockPos::default(),
                            maps_included_in: Some(&included),
                            scale: Some(pkt.scale.max(0) as u8),
                            tracked_objects: tracked.as_deref(),
                            decorations: decos.as_deref(),
                            width,
                            height,
                            x_offset,
                            y_offset,
                            pixels_rgba: pixels.as_deref(),
                        }));
                }
            }
            id if id == jc::COOLDOWN => {
                if let Ok(pkt) = jw::Cooldown::decode(&mut r) {
                    let group_full = pkt.group.to_string();
                    let bare = group_full
                        .strip_prefix("minecraft:")
                        .unwrap_or(&group_full);
                    out.to_bedrock.push(
                        self.codec
                            .encode_client_start_item_cooldown(bare, pkt.duration_ticks),
                    );
                    if (group_full == "minecraft:shield" || bare.ends_with("shield"))
                        && pkt.duration_ticks > 0
                    {
                        self.clear_local_blocking_and_emit(&mut out.to_bedrock);
                    }
                }
            }
            id if id == jc::SET_OBJECTIVE => {
                if let Ok(pkt) = jui::SetObjective::decode(&mut r) {
                    match pkt.method {
                        jui::SetObjective::METHOD_REMOVE => {
                            self.objectives.remove(&pkt.objective_name);
                            self.displayed_objectives
                                .retain(|_, v| v != &pkt.objective_name);
                            out.to_bedrock
                                .push(encode_remove_objective(&pkt.objective_name));
                        }
                        _ => {
                            let disp = java_text_to_bedrock_legacy(&pkt.display_name);
                            let entry = self
                                .objectives
                                .entry(pkt.objective_name.clone())
                                .or_insert_with(|| TrackedObjective {
                                    display_name: disp.clone(),
                                    scores: FxHashMap::default(),
                                });
                            entry.display_name = disp.clone();
                            // If already displayed in any slot, refresh the header on Bedrock.
                            if pkt.method == jui::SetObjective::METHOD_CHANGE {
                                for (&slot, obj_name) in &self.displayed_objectives {
                                    if obj_name == &pkt.objective_name {
                                        out.to_bedrock.push(encode_set_display_objective(
                                            slot,
                                            &pkt.objective_name,
                                            &disp,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            id if id == jc::SET_DISPLAY_OBJECTIVE => {
                if let Ok(pkt) = jui::SetDisplayObjective::decode(&mut r) {
                    let slot = match pkt.slot.0 {
                        0 => "list",
                        2 => "belowname",
                        _ => "sidebar",
                    };
                    if pkt.objective_name.is_empty() {
                        // Clear the previously displayed objective in this slot (never RemoveObjective("")).
                        if let Some(prev) = self.displayed_objectives.remove(slot)
                            && !prev.is_empty()
                        {
                            out.to_bedrock.push(encode_remove_objective(&prev));
                        }
                    } else {
                        self.displayed_objectives
                            .insert(slot, pkt.objective_name.clone());
                        let disp = self
                            .objectives
                            .get(&pkt.objective_name)
                            .map(|o| o.display_name.clone())
                            .unwrap_or_else(|| pkt.objective_name.clone());
                        out.to_bedrock.push(encode_set_display_objective(
                            slot,
                            &pkt.objective_name,
                            &disp,
                        ));
                        // Flush any scores that arrived before SetDisplayObjective.
                        if let Some(obj) = self.objectives.get(&pkt.objective_name)
                            && !obj.scores.is_empty()
                        {
                            let entries: Vec<ScoreEntry> = obj
                                .scores
                                .values()
                                .map(|(sid, score, custom_name)| ScoreEntry {
                                    scoreboard_id: *sid,
                                    objective_name: pkt.objective_name.clone(),
                                    score: *score,
                                    custom_name: custom_name.clone(),
                                })
                                .collect();
                            out.to_bedrock
                                .push(self.codec.encode_set_score(false, &entries));
                        }
                    }
                }
            }
            id if id == jc::SET_SCORE => {
                if let Ok(pkt) = jui::SetScore::decode(&mut r) {
                    let custom_name = pkt
                        .display
                        .as_ref()
                        .map(java_text_to_bedrock_legacy)
                        .unwrap_or_else(|| pkt.owner.clone());
                    let obj = self
                        .objectives
                        .entry(pkt.objective_name.clone())
                        .or_insert_with(|| TrackedObjective {
                            display_name: pkt.objective_name.clone(),
                            scores: FxHashMap::default(),
                        });
                    let sid = match obj.scores.get_mut(&pkt.owner) {
                        Some((sid, sc, name)) => {
                            *sc = pkt.score;
                            *name = custom_name.clone();
                            *sid
                        }
                        None => {
                            let id = self.next_score_id;
                            self.next_score_id += 1;
                            obj.scores
                                .insert(pkt.owner.clone(), (id, pkt.score, custom_name.clone()));
                            id
                        }
                    };
                    out.to_bedrock.push(self.codec.encode_set_score(
                        false,
                        &[ScoreEntry {
                            scoreboard_id: sid,
                            objective_name: pkt.objective_name,
                            score: pkt.score,
                            custom_name,
                        }],
                    ));
                }
            }
            id if id == jc::RESET_SCORE => {
                if let Ok(owner) = String::decode(&mut r) {
                    let has_obj = bool::decode(&mut r).unwrap_or(false);
                    let target_obj = if has_obj {
                        String::decode(&mut r).ok()
                    } else {
                        None
                    };
                    let mut to_remove = Vec::new();
                    for (obj_name, obj) in &mut self.objectives {
                        if target_obj.as_deref().is_none_or(|t| t == obj_name)
                            && let Some((sid, _, _)) = obj.scores.remove(&owner)
                        {
                            to_remove.push(ScoreEntry {
                                scoreboard_id: sid,
                                objective_name: obj_name.clone(),
                                score: 0,
                                custom_name: String::new(),
                            });
                        }
                    }
                    if !to_remove.is_empty() {
                        out.to_bedrock
                            .push(self.codec.encode_set_score(true, &to_remove));
                    }
                }
            }
            id if id == jc::BOSS_EVENT => {
                if let Ok(pkt) = jui::BossEvent::decode(&mut r) {
                    match pkt.operation {
                        jui::BossEventOperation::Add {
                            name,
                            progress,
                            color,
                            overlay,
                            ..
                        } => {
                            let title = java_text_to_bedrock_legacy(&name);
                            let color_u8 = tables::java_boss_color_to_bedrock(color as i32);
                            let overlay_u8 = overlay as u8;
                            let bid = match self.boss_bars.get(&pkt.id) {
                                Some(b) => b.bid,
                                None => {
                                    let id = self.next_boss_id;
                                    self.next_boss_id += 1;
                                    id
                                }
                            };
                            let bar = TrackedBossBar {
                                bid,
                                title,
                                progress: progress.clamp(0.0, 1.0),
                                color: color_u8,
                                overlay: overlay_u8,
                            };
                            out.to_bedrock.push(self.encode_boss_event_full(&bar, 0));
                            self.boss_bars.insert(pkt.id, bar);
                        }
                        jui::BossEventOperation::Remove => {
                            if let Some(bar) = self.boss_bars.remove(&pkt.id) {
                                out.to_bedrock
                                    .push(self.codec.encode_boss_event_remove(bar.bid));
                            }
                        }
                        jui::BossEventOperation::UpdateProgress { progress } => {
                            if let Some(bar) = self.boss_bars.get_mut(&pkt.id) {
                                bar.progress = progress.clamp(0.0, 1.0);
                                let snap = bar.clone();
                                out.to_bedrock.push(self.encode_boss_event_full(&snap, 4));
                            }
                        }
                        jui::BossEventOperation::UpdateName { name } => {
                            if let Some(bar) = self.boss_bars.get_mut(&pkt.id) {
                                bar.title = java_text_to_bedrock_legacy(&name);
                                let snap = bar.clone();
                                out.to_bedrock.push(self.encode_boss_event_full(&snap, 5));
                            }
                        }
                        jui::BossEventOperation::UpdateStyle { color, overlay } => {
                            if let Some(bar) = self.boss_bars.get_mut(&pkt.id) {
                                bar.color = tables::java_boss_color_to_bedrock(color as i32);
                                bar.overlay = overlay as u8;
                                let snap = bar.clone();
                                out.to_bedrock.push(self.encode_boss_event_full(&snap, 7));
                            }
                        }
                        _ => {}
                    }
                }
            }
            id if id == jc::SET_HEALTH => {
                if let Ok(pkt) = jw::SetHealth::decode(&mut r) {
                    let max_hp = self.max_health.max(pkt.health).max(1.0);
                    self.current_health = pkt.health.clamp(0.0, max_hp);
                    let attrs = vec![
                        BedrockAttribute {
                            name: "minecraft:health".to_string(),
                            min: 0.0,
                            max: max_hp,
                            value: self.current_health,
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
            id if id == jc::SET_EXPERIENCE => {
                if let (Ok(progress), Ok(level)) = (f32::decode(&mut r), VarInt::decode(&mut r)) {
                    let attrs = vec![
                        BedrockAttribute {
                            name: "minecraft:player.experience".to_string(),
                            min: 0.0,
                            max: 1.0,
                            value: progress.clamp(0.0, 1.0),
                            default_value: 0.0,
                        },
                        BedrockAttribute {
                            name: "minecraft:player.level".to_string(),
                            min: 0.0,
                            max: 24791.0,
                            value: (level.0 as f32).clamp(0.0, 24791.0),
                            default_value: 0.0,
                        },
                    ];
                    out.to_bedrock.push(encode_update_attributes(
                        self.player_entity_id as u64,
                        &attrs,
                        self.tick,
                    ));
                }
            }
            id if id == jc::UPDATE_ATTRIBUTES => {
                if let Ok(pkt) = jw::UpdateAttributes::decode(&mut r) {
                    let is_self = pkt.entity_id == self.player_entity_id;
                    let mut attrs = Vec::new();
                    for snap in pkt.attributes {
                        let Some(bare) = tables::java_attribute_name(snap.attribute) else {
                            continue;
                        };
                        let Some((bname, min, max, def)) =
                            tables::java_attribute_to_bedrock(snap.attribute)
                        else {
                            continue;
                        };
                        let effective =
                            tables::compute_effective_attribute(snap.base, &snap.modifiers) as f32;
                        match bare {
                            "max_health" => {
                                let eff_max = effective.clamp(1.0, max);
                                let val = if is_self {
                                    self.max_health = eff_max;
                                    self.current_health = self.current_health.clamp(0.0, eff_max);
                                    self.current_health
                                } else {
                                    eff_max
                                };
                                attrs.push(BedrockAttribute {
                                    name: bname.to_string(),
                                    min,
                                    max: eff_max,
                                    value: val,
                                    default_value: def,
                                });
                            }
                            "max_absorption" => {
                                let eff_max = effective.clamp(0.0, 1024.0);
                                let val = if is_self {
                                    self.max_absorption = eff_max;
                                    self.absorption.clamp(0.0, eff_max.max(self.absorption))
                                } else {
                                    0.0
                                };
                                attrs.push(BedrockAttribute {
                                    name: bname.to_string(),
                                    min,
                                    max: eff_max.max(val),
                                    value: val,
                                    default_value: def,
                                });
                            }
                            _ => {
                                attrs.push(BedrockAttribute {
                                    name: bname.to_string(),
                                    min,
                                    max,
                                    value: effective.clamp(min, max),
                                    default_value: def,
                                });
                            }
                        }
                    }
                    if !attrs.is_empty() {
                        out.to_bedrock.push(encode_update_attributes(
                            pkt.entity_id as u64,
                            &attrs,
                            self.tick,
                        ));
                    }
                }
            }
            id if id == jc::PLAYER_ABILITIES => {
                if let (Ok(flags), Ok(fly_speed), Ok(walk_speed)) =
                    (u8::decode(&mut r), f32::decode(&mut r), f32::decode(&mut r))
                {
                    let layer = tables::java_abilities_to_bedrock_layer(
                        (flags & 1) != 0,
                        (flags & 2) != 0,
                        (flags & 4) != 0,
                        (flags & 8) != 0,
                        fly_speed,
                        walk_speed,
                    );
                    out.to_bedrock.push(encode_update_abilities(
                        i64::from(self.player_entity_id),
                        1,
                        0,
                        &[layer],
                    ));
                }
            }
            id if id == jc::COMMANDS => {
                if let Ok(pkt) = jui::Commands::decode(&mut r)
                    && let Some(root) = pkt.entries.get(pkt.root_index as usize)
                {
                    let mut cmds = Vec::new();
                    for &child_idx in &root.children {
                        if let Some(node) = pkt.entries.get(child_idx as usize)
                            && let jui::CommandNodeStub::Literal { ref name } = node.stub
                        {
                            cmds.push(AvailableCommandEntry {
                                name: name.clone(),
                                description: String::new(),
                                flags: 0,
                                permission_level: if node.restricted { 1 } else { 0 },
                            });
                        }
                    }
                    if !cmds.is_empty() {
                        out.to_bedrock
                            .push(self.codec.encode_available_commands(&cmds));
                    }
                }
            }
            id if id == jc::SET_HELD_SLOT => {
                if let Ok(pkt) = jw::SetHeldSlot::decode(&mut r) {
                    let slot = (pkt.slot.clamp(0, 8)) as u8;
                    self.local_selected_slot = slot;
                    out.to_bedrock
                        .push(encode_player_hotbar(u32::from(slot), 0, true));
                }
            }
            id if id == jc::SET_TIME => {
                if let Ok(pkt) = jw::SetTime::decode(&mut r) {
                    // Use the day-cycle clock (preferring `minecraft:overworld`, else first clock)
                    // when present. Periodic Java `SetTime` keepalives send an empty `clocks` slice
                    // with `game_time` (which starts at 0 on server restart and can be out of phase
                    // with `time_of_day`); extrapolate from the synced clock rather than snapping
                    // Bedrock's sky back to `game_time`!
                    let clock = pkt
                        .clocks
                        .iter()
                        .find(|c| {
                            mc_data::registry::entry_name("minecraft:world_clock", c.clock)
                                == Some("minecraft:overworld")
                        })
                        .or_else(|| pkt.clocks.first());
                    let day_ticks = if let Some(c) = clock {
                        self.has_clock_sync = true;
                        self.last_clock_ticks = c.total_ticks;
                        self.last_clock_game_time = pkt.game_time;
                        self.clock_rate = c.rate;
                        c.total_ticks
                    } else if self.has_clock_sync {
                        let elapsed = (pkt.game_time - self.last_clock_game_time).max(0);
                        let adv = ((elapsed as f64) * f64::from(self.clock_rate)).round() as i64;
                        self.last_clock_ticks.saturating_add(adv)
                    } else {
                        pkt.game_time
                    };
                    out.to_bedrock.push(encode_set_time(day_ticks as i32));
                }
            }
            id if id == jc::CHANGE_DIFFICULTY => {
                if let Ok(diff) = u8::decode(&mut r) {
                    out.to_bedrock.push(encode_set_difficulty(u32::from(diff)));
                }
            }
            id if id == jc::GAME_EVENT => {
                if let Ok(pkt) = jw::GameEvent::decode(&mut r) {
                    match pkt.event {
                        // Java 1 = START_RAINING -> Bedrock 3001 (StartRaining)
                        1 => out
                            .to_bedrock
                            .push(encode_level_event(3001, Vec3f::ZERO, 10000)),
                        // Java 2 = STOP_RAINING -> Bedrock 3003 (StopRaining)
                        2 => out
                            .to_bedrock
                            .push(encode_level_event(3003, Vec3f::ZERO, 0)),
                        3 => {
                            let bgm = tables::java_gamemode_to_bedrock(pkt.param as i32);
                            out.to_bedrock.push(encode_set_player_game_type(bgm));
                            out.to_bedrock.push(encode_update_player_game_type(
                                bgm,
                                i64::from(self.player_entity_id),
                                self.tick,
                            ));
                        }
                        7 => {
                            let ev = if pkt.param > 0.0 { 3001 } else { 3003 };
                            out.to_bedrock.push(encode_level_event(
                                ev,
                                Vec3f::ZERO,
                                (pkt.param * 65535.0) as i32,
                            ));
                        }
                        8 => {
                            let ev = if pkt.param > 0.0 { 3002 } else { 3004 };
                            out.to_bedrock.push(encode_level_event(
                                ev,
                                Vec3f::ZERO,
                                (pkt.param * 65535.0) as i32,
                            ));
                        }
                        _ => {}
                    }
                }
            }
            id if id == jc::SOUND => {
                if let Ok(pkt) = jw::Sound::decode(&mut r) {
                    let sound_name = resolve_sound_name(&pkt.sound, maps);
                    out.to_bedrock.push(self.codec.encode_play_sound(
                        &sound_name,
                        Vec3f::new(pkt.x as f32 / 8.0, pkt.y as f32 / 8.0, pkt.z as f32 / 8.0),
                        pkt.volume,
                        pkt.pitch,
                    ));
                }
            }
            id if id == jc::SOUND_ENTITY => {
                if let Ok(pkt) = jw::SoundEntity::decode(&mut r) {
                    let sound_name = resolve_sound_name(&pkt.sound, maps);
                    let pos = self
                        .entities
                        .get(&pkt.entity_id)
                        .map(|e| Vec3f::new(e.x as f32, e.y as f32, e.z as f32))
                        .unwrap_or(Vec3f::new(
                            self.pos_x as f32,
                            self.pos_y as f32,
                            self.pos_z as f32,
                        ));
                    out.to_bedrock
                        .push(self.codec.encode_play_sound(&sound_name, pos, pkt.volume, pkt.pitch));
                }
            }
            id if id == jc::EXPLODE => {
                // 26.4 moved player knockback out of `Explode` into `AddEntityMotion`.
                if let (Ok(center), Ok(radius), Ok(_block_count)) = (
                    mc_data::math::Vec3::decode(&mut r),
                    f32::decode(&mut r),
                    i32::decode(&mut r),
                ) {
                    let center_f = Vec3f::new(center.x as f32, center.y as f32, center.z as f32);
                    // Bedrock ParticleTypeLargeExplode (15) / ParticleTypeHugeExplosion (16).
                    let particle = if radius < 2.0 { 15 } else { 16 };
                    out.to_bedrock
                        .push(encode_level_event(0x4000 | particle, center_f, 0));
                    out.to_bedrock.push(self.codec.encode_play_sound(
                        "random.explode",
                        center_f,
                        4.0,
                        0.9,
                    ));
                }
            }
            id if id == jc::LEVEL_EVENT => {
                if let (Ok(ev_type), Ok(pos), Ok(data)) = (
                    i32::decode(&mut r),
                    BlockPos::decode(&mut r),
                    i32::decode(&mut r),
                ) {
                    let center = Vec3f::new(
                        pos.x as f32 + 0.5,
                        pos.y as f32 + 0.5,
                        pos.z as f32 + 0.5,
                    );
                    match ev_type {
                        // Dispenser click/fail/launch & smoke/bonemeal
                        1000 | 1001 | 1002 | 2000 | 2005 => {
                            out.to_bedrock.push(encode_level_event(ev_type, center, data));
                        }
                        // Fire extinguish / lava fizz -> EventSoundFizz (1004)
                        1009 | 1501 => {
                            out.to_bedrock.push(encode_level_event(1004, center, 0));
                        }
                        // Blaze shoot -> EventSoundBlazeFireball (1009; NOT raw 1018 EndermanTeleport!)
                        1018 => {
                            out.to_bedrock.push(encode_level_event(1009, center, 0));
                        }
                        // Anvil break / use / land -> Bedrock 1020 / 1021 / 1022
                        1029 => out.to_bedrock.push(encode_level_event(1020, center, 0)),
                        1030 => out.to_bedrock.push(encode_level_event(1021, center, 0)),
                        1031 => out.to_bedrock.push(encode_level_event(1022, center, 0)),
                        // Portal travel / brewing / lectern page turn sounds
                        1032 => out.to_bedrock.push(self.codec.encode_play_sound(
                            "portal.travel",
                            center,
                            1.0,
                            1.0,
                        )),
                        1035 => out.to_bedrock.push(self.codec.encode_play_sound(
                            "random.potion.brewed",
                            center,
                            1.0,
                            1.0,
                        )),
                        1043 => out.to_bedrock.push(self.codec.encode_play_sound(
                            "item.book.page_turn",
                            center,
                            1.0,
                            1.0,
                        )),
                        // Composter fill (1500) & Bonemeal crop growth (1505) -> ParticleCropGrowth (2005)
                        1500 => out.to_bedrock.push(encode_level_event(2005, center, 0)),
                        1505 => out.to_bedrock.push(encode_level_event(2005, center, data)),
                        // Destroy block (2001) & Brush finish (3008): map Java state ID -> Bedrock RID
                        2001 | 3008 => {
                            let (bedrock_rid, _) = maps.java_block_state_to_bedrock_full(data);
                            out.to_bedrock.push(encode_level_event(
                                2001,
                                center,
                                bedrock_rid as i32,
                            ));
                        }
                        // Splash potion (2002) & Instant splash potion (2007 -> 2024) with opaque ARGB
                        2002 => {
                            let argb = (data as u32 | 0xFF00_0000) as i32;
                            out.to_bedrock.push(encode_level_event(2002, center, argb));
                        }
                        2007 => {
                            let argb = (data as u32 | 0xFF00_0000) as i32;
                            out.to_bedrock.push(encode_level_event(2024, center, argb));
                        }
                        // Sponge vaporize -> ParticleEvaporateWater (2020)
                        2009 => out.to_bedrock.push(encode_level_event(2020, center, 0)),
                        // Mace smash -> ParticleSmashAttackGroundDust (2037)
                        2013 => out.to_bedrock.push(encode_level_event(2037, center, data)),
                        // Eat/consume burst -> ParticleTypeItemBreak (0x4000 | 14)
                        2017 => out.to_bedrock.push(encode_level_event(0x4000 | 14, center, data)),
                        // Java 26.3 mining progress events (2019/2020) collide with Bedrock
                        // DestroyEgg (2019) / EvaporateWater smoke (2020); Bedrock renders cracks locally.
                        2019 | 2020 => {}
                        // Electric spark (3002), WaxOn (3003), WaxOff (3004), Scrape (3005), Sculk shriek (3007)
                        3002 => out.to_bedrock.push(encode_level_event(2033, center, data)),
                        3003 => out.to_bedrock.push(encode_level_event(2030, center, data)),
                        3004 => out.to_bedrock.push(encode_level_event(2031, center, data)),
                        3005 => out.to_bedrock.push(encode_level_event(2032, center, data)),
                        3007 => out.to_bedrock.push(encode_level_event(2035, center, data)),
                        _ => {}
                    }
                }
            }
            id if id == jc::LEVEL_PARTICLES => {
                if let Ok(pkt) = jw::LevelParticles::decode(&mut r)
                    && let Some(name) =
                        mc_data::registry::entry_name("minecraft:particle_type", pkt.particle.particle_type)
                    && let Some(bedrock_particle) = java_particle_name_to_bedrock_id(name)
                {
                    out.to_bedrock.push(encode_level_event(
                        0x4000 | bedrock_particle,
                        Vec3f::new(pkt.x as f32, pkt.y as f32, pkt.z as f32),
                        0,
                    ));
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
                    out.to_bedrock.push(self.codec.encode_text(ty, "", &msg));
                }
            }
            id if id == jc::DISGUISED_CHAT => {
                if let Ok(pkt) = jui::DisguisedChat::decode(&mut r) {
                    let sender = java_text_to_bedrock_legacy(&pkt.chat_type.name);
                    let msg = java_text_to_bedrock_legacy(&pkt.message);
                    out.to_bedrock
                        .push(self.codec.encode_text(BedrockTextType::Chat, &sender, &msg));
                }
            }
            id if id == jc::PLAYER_CHAT => {
                if let Ok(pkt) = jui::PlayerChat::decode(&mut r) {
                    let sender = java_text_to_bedrock_legacy(&pkt.chat_type.name);
                    let msg = pkt
                        .unsigned_content
                        .as_ref()
                        .map(java_text_to_bedrock_legacy)
                        .unwrap_or(pkt.body.content);
                    out.to_bedrock
                        .push(self.codec.encode_text(BedrockTextType::Chat, &sender, &msg));
                }
            }
            id if id == jc::SET_ACTION_BAR_TEXT => {
                if let Ok(pkt) = jui::SetActionBarText::decode(&mut r) {
                    let msg = java_text_to_bedrock_legacy(&pkt.text);
                    out.to_bedrock
                        .push(self.codec.encode_text(BedrockTextType::JukeboxPopup, "", &msg));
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
                    let mut ack = Vec::new();
                    jsb::KeepAlive { id: pkt.id }.encode(&mut ack);
                    out.java_acks.push((js::KEEP_ALIVE, ack));
                }
            }
            id if id == jc::PING => {
                if let Ok(pkt) = jw::Ping::decode(&mut r) {
                    let mut ack = Vec::new();
                    jsb::Pong { id: pkt.id }.encode(&mut ack);
                    out.java_acks.push((js::PONG, ack));
                }
            }
            id if id == jc::TRANSFER => {
                if let Ok(pkt) = jui::Transfer::decode(&mut r) {
                    out.to_bedrock
                        .push(self.codec.encode_transfer(&pkt.host, pkt.port as u16));
                }
            }
            id if id == jc::DISCONNECT => {
                let reason = jw::Disconnect::decode(&mut r)
                    .map(|p| java_text_to_bedrock_legacy(&p.reason))
                    .unwrap_or_else(|_| "Disconnected".to_string());
                out.to_bedrock.push(self.codec.encode_disconnect(&reason));
                out.disconnect_reason = Some(reason);
            }
            _ => {}
        }

        out
    }
}

struct LodestoneTrackAlloc<'a> {
    tracks: &'a mut FxHashMap<(i32, [i32; 3]), i32>,
    by_id: &'a mut FxHashMap<i32, (i32, Option<[i32; 3]>)>,
    next_id: &'a mut i32,
}

impl LodestoneTrackAlloc<'_> {
    fn alloc(&mut self, dim: i32, pos: [i32; 3]) -> i32 {
        if let Some(&existing) = self.tracks.get(&(dim, pos)) {
            self.by_id.insert(existing, (dim, Some(pos)));
            return existing;
        }
        if self.tracks.len() > 16_384 {
            self.tracks.clear();
            self.by_id.clear();
        }
        let id = (*self.next_id).max(1);
        *self.next_id = id.wrapping_add(1).max(1);
        self.tracks.insert((dim, pos), id);
        self.by_id.insert(id, (dim, Some(pos)));
        id
    }
}

fn synced_or_static_entry_name(registry: &str, entry_id: i32) -> Option<&'static str> {
    if entry_id < 0 {
        return None;
    }
    if let Some(name) = mc_data::registry::entry_name(registry, entry_id) {
        return Some(name);
    }
    mc_data::synced::ALL
        .iter()
        .find(|r| r.name == registry)
        .and_then(|r| r.entries.get(entry_id as usize).copied())
}

fn is_vanilla_armor_item(java_name: &str) -> bool {
    let bare = java_name.strip_prefix("minecraft:").unwrap_or(java_name);
    matches!(
        bare,
        "leather_helmet"
            | "leather_chestplate"
            | "leather_leggings"
            | "leather_boots"
            | "chainmail_helmet"
            | "chainmail_chestplate"
            | "chainmail_leggings"
            | "chainmail_boots"
            | "iron_helmet"
            | "iron_chestplate"
            | "iron_leggings"
            | "iron_boots"
            | "copper_helmet"
            | "copper_chestplate"
            | "copper_leggings"
            | "copper_boots"
            | "golden_helmet"
            | "golden_chestplate"
            | "golden_leggings"
            | "golden_boots"
            | "diamond_helmet"
            | "diamond_chestplate"
            | "diamond_leggings"
            | "diamond_boots"
            | "netherite_helmet"
            | "netherite_chestplate"
            | "netherite_leggings"
            | "netherite_boots"
            | "turtle_helmet"
    )
}

fn resolve_vanilla_armor_trim(trim: &ArmorTrim) -> Option<(&'static str, &'static str)> {
    let pat_owned: String = if trim.pattern.holder_id > 0 {
        synced_or_static_entry_name("minecraft:trim_pattern", trim.pattern.entry_id())?.to_owned()
    } else {
        trim.inline
            .as_deref()
            .and_then(|i| i.pattern.as_ref())
            .map(|p| p.asset_id.to_string())?
    };
    let mat_owned: String = if trim.material.holder_id > 0 {
        synced_or_static_entry_name("minecraft:trim_material", trim.material.entry_id())?
            .to_owned()
    } else {
        trim.inline
            .as_deref()
            .and_then(|i| i.material.as_ref())
            .map(|m| m.palette_id.to_string())?
    };
    if !tables::is_vanilla_trim_pattern(&pat_owned) || !tables::is_vanilla_trim_material(&mat_owned)
    {
        return None;
    }
    let pat_bare = pat_owned.strip_prefix("minecraft:").unwrap_or(&pat_owned);
    let mat_bare = mat_owned.strip_prefix("minecraft:").unwrap_or(&mat_owned);
    let pat_static = tables::VANILLA_TRIM_PATTERNS
        .iter()
        .find(|p| p.pattern_id == pat_bare)
        .map(|p| p.pattern_id)?;
    let mat_static = tables::VANILLA_TRIM_MATERIALS
        .iter()
        .find(|m| m.material_id == mat_bare)
        .map(|m| m.material_id)?;
    Some((pat_static, mat_static))
}

fn text_is_ominous_banner(txt: &Text) -> bool {
    match &txt.content {
        TextContent::Translatable { key, .. } => key == "block.minecraft.ominous_banner",
        TextContent::Text(s) => s.eq_ignore_ascii_case("Ominous Banner"),
        _ => false,
    }
}

fn layers_match_ominous_banner(layers: &[(i32, i32)]) -> bool {
    if layers.len() < 6 {
        return false;
    }
    let first = layers.first().and_then(|&(pid, col)| {
        let code = synced_or_static_entry_name("minecraft:banner_pattern", pid)
            .and_then(tables::java_banner_pattern_to_bedrock_code)?;
        Some((code, col))
    });
    let last = layers.last().and_then(|&(pid, col)| {
        let code = synced_or_static_entry_name("minecraft:banner_pattern", pid)
            .and_then(tables::java_banner_pattern_to_bedrock_code)?;
        Some((code, col))
    });
    // Canonical Pillager Ominous Banner: cyan rhombus ("mr", 9) first, black border ("bo", 15) last.
    first == Some(("mr", 9)) && last == Some(("bo", 15))
}

fn firework_rgb_to_bedrock_dye(rgb: i32) -> i8 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    let mut best_java_idx = 0usize;
    let mut best_dist = i64::MAX;
    for (idx, &palette_rgb) in DYE_FIREWORK_COLOR.iter().enumerate() {
        let pr = (palette_rgb >> 16) & 0xFF;
        let pg = (palette_rgb >> 8) & 0xFF;
        let pb = palette_rgb & 0xFF;
        let dr = i64::from(r - pr);
        let dg = i64::from(g - pg);
        let db = i64::from(b - pb);
        let dist = dr * dr + dg * dg + db * db;
        if dist < best_dist {
            best_dist = dist;
            best_java_idx = idx;
        }
    }
    tables::java_dye_to_bedrock_banner_color(best_java_idx as i32) as i8
}

fn convert_firework_explosion(exp: &FireworkExplosion) -> Compound {
    let mut c = Compound::new();
    c.insert("FireworkType", Tag::Byte(exp.shape.clamp(0, 4) as i8));
    c.insert(
        "FireworkColor",
        Tag::ByteArray(
            exp.colors
                .iter()
                .map(|&rgb| firework_rgb_to_bedrock_dye(rgb))
                .collect(),
        ),
    );
    c.insert(
        "FireworkFade",
        Tag::ByteArray(
            exp.fade_colors
                .iter()
                .map(|&rgb| firework_rgb_to_bedrock_dye(rgb))
                .collect(),
        ),
    );
    c.insert("FireworkTrail", Tag::Byte(i8::from(exp.has_trail)));
    c.insert("FireworkFlicker", Tag::Byte(i8::from(exp.has_twinkle)));
    c
}

fn slot_is_charged_crossbow(slot: &Slot) -> bool {
    slot.0.as_ref().is_some_and(|st| {
        !st.is_empty()
            && st.item.name() == "minecraft:crossbow"
            && matches!(
                st.patch.get(item_comp::CHARGED_PROJECTILES),
                Some(DataComponent::ItemStackTemplates(list)) if !list.is_empty()
            )
    })
}

fn build_bedrock_item_nbt(
    item: mc_data::item::Item,
    patch: &DataComponentPatch,
    maps: &BedrockMappings,
    mut lodestone_alloc: Option<&mut LodestoneTrackAlloc<'_>>,
    depth: u8,
) -> (u32, Compound) {
    let item_name = item.name();
    let mut nbt = Compound::new();
    let mut display = Compound::new();
    let mut damage = bedrock_item_color_meta(item_name).unwrap_or(0);
    let mut has_custom_name = false;
    let mut is_ominous_banner = false;
    let mut glint_override = false;

    for (comp_id, val) in patch.added() {
        match (*comp_id, val) {
            (id, DataComponent::Component(txt)) if id == item_comp::CUSTOM_NAME => {
                has_custom_name = true;
                if text_is_ominous_banner(txt) {
                    is_ominous_banner = true;
                }
                display.insert("Name", Tag::String(java_text_to_bedrock_legacy(txt)));
            }
            (id, DataComponent::Component(txt)) if id == item_comp::ITEM_NAME => {
                if text_is_ominous_banner(txt) {
                    is_ominous_banner = true;
                }
                if !has_custom_name {
                    display.insert("Name", Tag::String(java_text_to_bedrock_legacy(txt)));
                }
            }
            (id, DataComponent::Lore(lines)) if id == item_comp::LORE => {
                let lore_tags: Vec<Tag> = lines
                    .iter()
                    .map(|l| Tag::String(java_text_to_bedrock_legacy(l)))
                    .collect();
                display.insert("Lore", Tag::List(List(lore_tags)));
            }
            (id, DataComponent::Int(dmg)) if id == item_comp::DAMAGE => {
                damage = (*dmg).max(0) as u32;
                nbt.insert("Damage", Tag::Int(*dmg));
            }
            (id, DataComponent::Int(cost)) if id == item_comp::REPAIR_COST => {
                nbt.insert("RepairCost", Tag::Int(*cost));
            }
            (id, DataComponent::Unit) if id == item_comp::UNBREAKABLE => {
                nbt.insert("Unbreakable", Tag::Byte(1));
            }
            (id, DataComponent::Bool(true)) if id == item_comp::ENCHANTMENT_GLINT_OVERRIDE => {
                glint_override = true;
            }
            (id, DataComponent::Int(_)) if id == item_comp::OMINOUS_BOTTLE_AMPLIFIER => {
                is_ominous_banner = true;
            }
            (id, DataComponent::Enchantments(enchs))
                if id == item_comp::ENCHANTMENTS || id == item_comp::STORED_ENCHANTMENTS =>
            {
                let mut list = Vec::with_capacity(enchs.len());
                for &(eid, lvl) in enchs {
                    let mut c = Compound::new();
                    c.insert(
                        "id",
                        Tag::Short(tables::java_enchantment_id_to_bedrock_id(eid)),
                    );
                    c.insert("lvl", Tag::Short(lvl as i16));
                    list.push(Tag::Compound(c));
                }
                nbt.insert("ench", Tag::List(List(list)));
            }
            (id, DataComponent::DyedColor(rgb)) if id == item_comp::DYED_COLOR => {
                nbt.insert("customColor", Tag::Int(*rgb | (0xFF << 24)));
            }
            (id, DataComponent::PotionContents(pc)) if id == item_comp::POTION_CONTENTS => {
                if let Some(pid) = pc.potion {
                    let mut aux = tables::java_potion_id_to_bedrock_aux(pid);
                    // Tipped arrows in Bedrock offset potion aux by +1
                    if item_name == "minecraft:tipped_arrow" {
                        aux = aux.saturating_add(1);
                    }
                    damage = aux;
                }
            }
            (id, DataComponent::ArmorTrim(trim)) if id == item_comp::TRIM => {
                // PS5-safe whitelist: only emit Bedrock Trim NBT for vanilla armor pieces
                // with both pattern and material in the vanilla whitelist.
                if is_vanilla_armor_item(item_name)
                    && let Some((pat, mat)) = resolve_vanilla_armor_trim(trim)
                {
                    let mut trim_c = Compound::new();
                    trim_c.insert("Pattern", Tag::String(pat.to_string()));
                    trim_c.insert("Material", Tag::String(mat.to_string()));
                    nbt.insert("Trim", Tag::Compound(trim_c));
                }
            }
            (id, DataComponent::BaseColor(java_color)) if id == item_comp::BASE_COLOR => {
                nbt.insert(
                    "Base",
                    Tag::Int(tables::java_dye_to_bedrock_banner_color(*java_color)),
                );
            }
            (id, DataComponent::BannerPatterns(layers)) if id == item_comp::BANNER_PATTERNS => {
                if layers_match_ominous_banner(layers) {
                    is_ominous_banner = true;
                }
                let mut patterns = Vec::with_capacity(layers.len().min(6));
                for &(pat_id, layer_color) in layers {
                    if patterns.len() >= 6 {
                        break;
                    }
                    let Some(pat_name) =
                        synced_or_static_entry_name("minecraft:banner_pattern", pat_id)
                    else {
                        continue;
                    };
                    let Some(code) = tables::java_banner_pattern_to_bedrock_code(pat_name) else {
                        continue;
                    };
                    let mut layer_c = Compound::new();
                    layer_c.insert(
                        "Color",
                        Tag::Int(tables::java_dye_to_bedrock_banner_color(layer_color)),
                    );
                    layer_c.insert("Pattern", Tag::String(code.to_string()));
                    patterns.push(Tag::Compound(layer_c));
                }
                if !patterns.is_empty() {
                    nbt.insert("Patterns", Tag::List(List(patterns)));
                }
            }
            (id, DataComponent::MapId(map_id))
                if id == item_comp::MAP_ID && item_name == "minecraft:filled_map" =>
            {
                nbt.insert("map_uuid", Tag::Long(i64::from(*map_id)));
                nbt.insert("map_display_players", Tag::Byte(1));
            }
            (id, DataComponent::LodestoneTracker(lt)) if id == item_comp::LODESTONE_TRACKER => {
                if let Some(ref target) = lt.target
                    && let Some(alloc) = lodestone_alloc.as_deref_mut()
                {
                    let dim = java_dimension_to_bedrock(&target.dimension.to_string());
                    let tid = alloc.alloc(dim, [target.pos.x, target.pos.y, target.pos.z]);
                    nbt.insert("trackingHandle", Tag::Int(tid));
                }
            }
            (id, DataComponent::WrittenBookContent(book))
                if id == item_comp::WRITTEN_BOOK_CONTENT =>
            {
                nbt.insert("title", Tag::String(book.title.raw.clone()));
                nbt.insert("author", Tag::String(book.author.clone()));
                nbt.insert("generation", Tag::Int(book.generation));
                let pages: Vec<Tag> = book
                    .pages
                    .iter()
                    .map(|p| {
                        let mut pc = Compound::new();
                        pc.insert("text", Tag::String(java_text_to_bedrock_legacy(&p.raw)));
                        pc.insert("photoname", Tag::String(String::new()));
                        Tag::Compound(pc)
                    })
                    .collect();
                nbt.insert("pages", Tag::List(List(pages)));
            }
            (id, DataComponent::WritableBookContent(book))
                if id == item_comp::WRITABLE_BOOK_CONTENT =>
            {
                let pages: Vec<Tag> = book
                    .pages
                    .iter()
                    .map(|p| {
                        let mut pc = Compound::new();
                        pc.insert("text", Tag::String(p.raw.clone()));
                        pc.insert("photoname", Tag::String(String::new()));
                        Tag::Compound(pc)
                    })
                    .collect();
                nbt.insert("pages", Tag::List(List(pages)));
            }
            (id, DataComponent::Fireworks(fw)) if id == item_comp::FIREWORKS => {
                let mut fw_c = Compound::new();
                fw_c.insert("Flight", Tag::Byte(fw.flight_duration.clamp(0, 127) as i8));
                let explosions: Vec<Tag> = fw
                    .explosions
                    .iter()
                    .map(|e| Tag::Compound(convert_firework_explosion(e)))
                    .collect();
                fw_c.insert("Explosions", Tag::List(List(explosions)));
                nbt.insert("Fireworks", Tag::Compound(fw_c));
            }
            (id, DataComponent::FireworkExplosion(exp)) if id == item_comp::FIREWORK_EXPLOSION => {
                nbt.insert("FireworksItem", Tag::Compound(convert_firework_explosion(exp)));
            }
            (id, DataComponent::ItemStackTemplates(projs))
                if id == item_comp::CHARGED_PROJECTILES && depth < 4 =>
            {
                if let Some(proj) = projs.first()
                    && proj.count > 0
                    && let Ok(raw_id) = u16::try_from(proj.item)
                    && usize::from(raw_id) < mc_data::item::Item::count()
                {
                    let proj_item = mc_data::item::Item(raw_id);
                    let bname = maps
                        .java_item_entry(proj.item)
                        .map(|m| m.name.as_str())
                        .unwrap_or_else(|| proj_item.name());
                    let (proj_meta, proj_nbt) =
                        build_bedrock_item_nbt(proj_item, &proj.patch, maps, None, depth + 1);
                    let mut charged = Compound::new();
                    charged.insert("Name", Tag::String(bname.to_owned()));
                    charged.insert("Count", Tag::Byte(proj.count.clamp(1, 64) as i8));
                    charged.insert("Damage", Tag::Short(proj_meta as i16));
                    if !proj_nbt.is_empty() {
                        charged.insert("tag", Tag::Compound(proj_nbt));
                    }
                    nbt.insert("chargedItem", Tag::Compound(charged));
                }
            }
            _ => {}
        }
    }

    if is_ominous_banner
        && (item_name.ends_with("_banner")
            || item_name == "minecraft:banner"
            || item_name == "minecraft:shield")
    {
        nbt.insert("Type", Tag::Int(1));
    }

    if glint_override && !nbt.contains_key("ench") {
        nbt.insert("ench", Tag::List(List(Vec::new())));
    }

    if !display.is_empty() {
        nbt.insert("display", Tag::Compound(display));
    }

    (damage, nbt)
}

fn java_slot_to_bedrock_inner(
    slot: &Slot,
    maps: &BedrockMappings,
    lodestone_alloc: Option<&mut LodestoneTrackAlloc<'_>>,
) -> BedrockItemStack {
    let Some(ref stack) = slot.0 else {
        return BedrockItemStack::air();
    };
    if stack.is_empty() {
        return BedrockItemStack::air();
    }
    let mapping = maps.java_item_entry(i32::from(stack.item.0));
    let network_id = mapping.map_or(i32::from(stack.item.0), |m| i32::from(m.network_id));
    let block_runtime_id = mapping.map_or(0, |m| m.block_runtime_id);

    let (damage, nbt) = build_bedrock_item_nbt(stack.item, &stack.patch, maps, lodestone_alloc, 0);

    let is_shield = network_id != 0 && network_id == maps.shield_network_id();
    let extra_data = if nbt.is_empty() {
        Vec::new()
    } else {
        let mut w = BedrockWriter::with_capacity(64);
        w.write_i16_le(-1); // nbt_version marker
        w.write_u8(1); // nbt version = 1
        // Bedrock itemUserData requires Disk LE-NBT (u16_le string lengths, fixed i32/i64).
        write_disk_nbt_compound(&mut w, "", &nbt);
        w.write_i32_le(0); // can_place_on count
        w.write_i32_le(0); // can_destroy count
        if is_shield {
            w.write_i64_le(0); // shield blocking_tick
        }
        w.into_bytes()
    };

    BedrockItemStack {
        network_id,
        count: stack.count.clamp(1, 255) as u16,
        metadata: damage,
        block_runtime_id,
        extra_data,
    }
}

/// Convert a Java 26.4 [`Slot`] (including armor trims, banners/shields, filled maps,
/// books, fireworks, crossbows, repair cost, custom name, lore, damage, enchantments,
/// dyed color, and potion contents) into a Bedrock [`BedrockItemStack`].
pub fn java_slot_to_bedrock(slot: &Slot, maps: &BedrockMappings) -> BedrockItemStack {
    java_slot_to_bedrock_inner(slot, maps, None)
}

fn slot_to_bedrock_item_compound(
    slot: &Slot,
    maps: &BedrockMappings,
    lodestone_alloc: Option<&mut LodestoneTrackAlloc<'_>>,
) -> Option<Compound> {
    let stack = slot.0.as_ref()?;
    if stack.is_empty() {
        return None;
    }
    Some(item_stack_to_bedrock_compound(stack, maps, lodestone_alloc))
}

fn item_stack_to_bedrock_compound(
    stack: &ItemStack,
    maps: &BedrockMappings,
    lodestone_alloc: Option<&mut LodestoneTrackAlloc<'_>>,
) -> Compound {
    let mut c = Compound::new();
    let bname = maps
        .java_item_entry(i32::from(stack.item.0))
        .map(|m| m.name.as_str())
        .unwrap_or_else(|| stack.item.name());
    let (aux, tag) = build_bedrock_item_nbt(stack.item, &stack.patch, maps, lodestone_alloc, 0);
    c.insert("Name", Tag::String(bname.to_owned()));
    c.insert("Count", Tag::Byte(stack.count.clamp(1, 64) as i8));
    c.insert("Damage", Tag::Short(aux as i16));
    if !tag.is_empty() {
        c.insert("tag", Tag::Compound(tag));
    }
    c
}

fn java_item_to_trade_nbt(stack: &ItemStack, maps: &BedrockMappings) -> Compound {
    item_stack_to_bedrock_compound(stack, maps, None)
}

fn build_chest_pair_nbt(pos: BedrockBlockPos, pair: Option<(BedrockBlockPos, bool)>) -> Compound {
    let mut nbt = Compound::new();
    nbt.insert("id", Tag::String("Chest".to_string()));
    nbt.insert("x", Tag::Int(pos.x));
    nbt.insert("y", Tag::Int(pos.y));
    nbt.insert("z", Tag::Int(pos.z));
    nbt.insert("isMovable", Tag::Byte(1));
    nbt.insert("Findable", Tag::Byte(0));
    if let Some((other_pos, is_left)) = pair {
        nbt.insert("pairx", Tag::Int(other_pos.x));
        nbt.insert("pairz", Tag::Int(other_pos.z));
        nbt.insert("pairlead", Tag::Byte(i8::from(!is_left)));
    }
    nbt
}

fn bedrock_item_frame_runtime_id(glow: bool, facing: u8, has_map: bool) -> u32 {
    let name = if glow {
        "minecraft:glow_frame"
    } else {
        "minecraft:frame"
    };
    bedrock_block_state_hash(
        name,
        &[
            ("facing_direction", Tag::Int(i32::from(facing.min(5)))),
            ("item_frame_map_bit", Tag::Byte(i8::from(has_map))),
            ("item_frame_photo_bit", Tag::Byte(0)),
        ],
    ) as u32
}

fn build_item_frame_block_entity_nbt(frame: &CachedItemFrame) -> Compound {
    let mut nbt = Compound::new();
    nbt.insert(
        "id",
        Tag::String(if frame.glow {
            "GlowItemFrame".to_string()
        } else {
            "ItemFrame".to_string()
        }),
    );
    nbt.insert("x", Tag::Int(frame.pos.x));
    nbt.insert("y", Tag::Int(frame.pos.y));
    nbt.insert("z", Tag::Int(frame.pos.z));
    nbt.insert("isMovable", Tag::Byte(1));
    nbt.insert("ItemDropChance", Tag::Float(1.0));
    nbt.insert(
        "ItemRotation",
        Tag::Float((frame.rotation.rem_euclid(8)) as f32 * 45.0),
    );
    if let Some(ref item_c) = frame.item_nbt {
        nbt.insert("Item", Tag::Compound(item_c.clone()));
    }
    nbt
}

fn map_decoration_rgba(type_id: i32) -> [u8; 4] {
    let Some(name) = mc_data::registry::entry_name("minecraft:map_decoration_type", type_id) else {
        return [255, 255, 255, 255];
    };
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    let Some(color) = bare.strip_prefix("banner_") else {
        return [255, 255, 255, 255];
    };
    let rgb = sign_color_name_to_argb(color) as u32;
    [
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
        255,
    ]
}

fn java_mob_effect_id_to_bedrock(java_effect_id: i32, maps: &BedrockMappings) -> i32 {
    if let Some(name) = mc_data::registry::entry_name("minecraft:mob_effect", java_effect_id)
        && let Some(bid) = maps.java_effect_name_to_bedrock(name)
    {
        return bid as i32;
    }
    maps.java_effect_to_bedrock(java_effect_id)
}

fn resolve_java_effect_tag_to_bedrock(tag: &Tag, maps: &BedrockMappings) -> Option<i32> {
    match tag {
        Tag::String(name) => maps
            .java_effect_name_to_bedrock(name)
            .map(|id| id as i32)
            .or_else(|| {
                let full = if name.contains(':') {
                    name.clone()
                } else {
                    format!("minecraft:{name}")
                };
                mc_data::registry::protocol_id("minecraft:mob_effect", &full)
                    .map(|jid| java_mob_effect_id_to_bedrock(jid, maps))
            }),
        Tag::Int(jid) if *jid >= 0 => Some(java_mob_effect_id_to_bedrock(*jid, maps)),
        _ => None,
    }
}

fn convert_lectern_book_nbt(book_java: &Compound) -> (Compound, i32) {
    let java_id = match book_java.get("id") {
        Some(Tag::String(s)) => s.as_str(),
        _ => "minecraft:written_book",
    };
    let bedrock_name = if java_id.ends_with("writable_book") {
        "minecraft:writable_book"
    } else {
        "minecraft:written_book"
    };

    let mut book_tag = Compound::new();
    let mut pages_out = Vec::new();

    let extract_filterable_text = |tag: &Tag| -> String {
        match tag {
            Tag::Compound(c) => {
                if let Some(raw) = c.get("raw") {
                    extract_nbt_text_string(raw).unwrap_or_default()
                } else {
                    extract_nbt_text_string(tag).unwrap_or_default()
                }
            }
            _ => extract_nbt_text_string(tag).unwrap_or_default(),
        }
    };

    let mut fill_from_content = |content: &Compound| {
        if let Some(title_tag) = content.get("title") {
            book_tag.insert("title", Tag::String(extract_filterable_text(title_tag)));
        }
        if let Some(Tag::String(author)) = content.get("author") {
            book_tag.insert("author", Tag::String(author.clone()));
        }
        if let Some(Tag::Int(generation)) = content.get("generation") {
            book_tag.insert("generation", Tag::Int(*generation));
        }
        if let Some(Tag::List(pages)) = content.get("pages") {
            for p in &pages.0 {
                let mut pc = Compound::new();
                pc.insert("text", Tag::String(extract_filterable_text(p)));
                pc.insert("photoname", Tag::String(String::new()));
                pages_out.push(Tag::Compound(pc));
            }
        }
    };

    if let Some(Tag::Compound(comps)) = book_java.get("components") {
        if let Some(Tag::Compound(wc)) = comps
            .get("minecraft:written_book_content")
            .or_else(|| comps.get("written_book_content"))
        {
            fill_from_content(wc);
        } else if let Some(Tag::Compound(wc)) = comps
            .get("minecraft:writable_book_content")
            .or_else(|| comps.get("writable_book_content"))
        {
            fill_from_content(wc);
        }
    } else if let Some(Tag::Compound(legacy)) = book_java.get("tag") {
        fill_from_content(legacy);
    }

    let total_pages = pages_out.len() as i32;
    book_tag.insert("pages", Tag::List(List(pages_out)));

    let mut bedrock_book = Compound::new();
    bedrock_book.insert("Name", Tag::String(bedrock_name.to_string()));
    bedrock_book.insert("Count", Tag::Byte(1));
    bedrock_book.insert("Damage", Tag::Short(0));
    bedrock_book.insert("tag", Tag::Compound(book_tag));
    (bedrock_book, total_pages)
}

/// Convert a Java block-entity update compound into Bedrock LE-NBT, resolving the real
/// Bedrock block-entity `"id"` from `entity_type` (`minecraft:block_entity_type` protocol ID),
/// preserving double-chest `pairx`/`pairz`/`pairlead`, sign `FrontText`/`BackText` (with color,
/// glow, wax, and `Compound` text messages), custom names, banners, beacons, beds, lecterns,
/// shulkers, and spawners.
pub fn convert_java_block_entity_nbt(
    pos: BedrockBlockPos,
    entity_type: i32,
    java: &Compound,
    maps: &BedrockMappings,
) -> Compound {
    let mut out = Compound::new();
    out.insert("x", Tag::Int(pos.x));
    out.insert("y", Tag::Int(pos.y));
    out.insert("z", Tag::Int(pos.z));
    out.insert("isMovable", Tag::Byte(1));

    let java_id = mc_data::registry::entry_name("minecraft:block_entity_type", entity_type)
        .or_else(|| match java.get("id") {
            Some(Tag::String(s)) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("");
    let bedrock_id = maps
        .java_block_entity_to_bedrock(java_id)
        .or_else(|| java_block_entity_fallback_id(java_id))
        .unwrap_or(if java_id.is_empty() { "Sign" } else { java_id });
    out.insert("id", Tag::String(bedrock_id.to_string()));

    // Preserve double-chest pairing tags if provided on the compound.
    if let Some(Tag::Int(px)) = java.get("pairx") {
        out.insert("pairx", Tag::Int(*px));
    }
    if let Some(Tag::Int(pz)) = java.get("pairz") {
        out.insert("pairz", Tag::Int(*pz));
    }
    if let Some(Tag::Byte(pl)) = java.get("pairlead") {
        out.insert("pairlead", Tag::Byte(*pl));
    }

    if let Some(cn) = java.get("CustomName") {
        if let Some(rendered) = extract_nbt_text_string(cn) {
            out.insert("CustomName", Tag::String(rendered));
        }
    }

    match bedrock_id {
        "Sign" | "HangingSign" => {
            if let Some(Tag::Compound(front)) = java.get("front_text") {
                out.insert("FrontText", Tag::Compound(convert_sign_side(front)));
            }
            if let Some(Tag::Compound(back)) = java.get("back_text") {
                out.insert("BackText", Tag::Compound(convert_sign_side(back)));
            }
            let waxed = matches!(java.get("is_waxed"), Some(Tag::Byte(b)) if *b != 0);
            out.insert("IsWaxed", Tag::Byte(i8::from(waxed)));
            out.insert("LockedForEditingBy", Tag::Long(-1));
        }
        "Chest" => {
            out.insert("Findable", Tag::Byte(0));
        }
        "Bed" => {
            if let Some(Tag::Byte(col)) = java.get("color") {
                out.insert("color", Tag::Byte(*col));
            }
        }
        "ShulkerBox" => {
            if let Some(Tag::Byte(f)) = java.get("facing") {
                out.insert("facing", Tag::Byte(*f));
            }
        }
        "Beacon" => {
            let levels = match java.get("Levels").or_else(|| java.get("levels")) {
                Some(Tag::Int(l)) => *l,
                _ => 0,
            };
            let primary = java
                .get("primary_effect")
                .or_else(|| java.get("Primary"))
                .or_else(|| java.get("primary"))
                .and_then(|t| resolve_java_effect_tag_to_bedrock(t, maps))
                .unwrap_or(0);
            let secondary = java
                .get("secondary_effect")
                .or_else(|| java.get("Secondary"))
                .or_else(|| java.get("secondary"))
                .and_then(|t| resolve_java_effect_tag_to_bedrock(t, maps))
                .unwrap_or(0);
            out.insert("Levels", Tag::Int(levels));
            out.insert("primary", Tag::Int(primary));
            out.insert("secondary", Tag::Int(secondary));
        }
        "Crafter" => {
            let mut mask: u16 = 0;
            match java.get("disabled_slots") {
                Some(Tag::IntArray(arr)) => {
                    for &idx in arr {
                        if (0..9).contains(&idx) {
                            mask |= 1u16 << (idx as u16);
                        }
                    }
                }
                Some(Tag::List(list)) => {
                    for item in &list.0 {
                        if let Tag::Int(idx) = item
                            && (0..9).contains(idx)
                        {
                            mask |= 1u16 << (*idx as u16);
                        }
                    }
                }
                Some(Tag::Short(s)) => {
                    mask = *s as u16;
                }
                _ => {}
            }
            out.insert("disabled_slots", Tag::Short(mask as i16));
        }
        "Lectern" => {
            let page = match java.get("Page") {
                Some(Tag::Int(p)) => *p,
                _ => 0,
            };
            if let Some(Tag::Compound(book_java)) = java.get("Book") {
                let (bedrock_book, page_cnt) = convert_lectern_book_nbt(book_java);
                out.insert("hasBook", Tag::Byte(1));
                out.insert("book", Tag::Compound(bedrock_book));
                out.insert("page", Tag::Int(page));
                out.insert("totalPages", Tag::Int(page_cnt.max(page + 1).max(1)));
            } else {
                out.insert("hasBook", Tag::Byte(0));
            }
        }
        "MobSpawner" => {
            if let Some(Tag::Compound(sd)) = java.get("SpawnData")
                && let Some(Tag::Compound(ent)) = sd.get("entity")
                && let Some(Tag::String(eid)) = ent.get("id")
            {
                out.insert("EntityIdentifier", Tag::String(eid.clone()));
            }
        }
        _ => {}
    }
    out
}

fn java_block_entity_fallback_id(java_id: &str) -> Option<&'static str> {
    let bare = java_id.strip_prefix("minecraft:").unwrap_or(java_id);
    Some(match bare {
        "sign" => "Sign",
        "hanging_sign" => "HangingSign",
        "chest" | "trapped_chest" | "copper_chest" => "Chest",
        "ender_chest" => "EnderChest",
        "barrel" => "Barrel",
        "shulker_box" => "ShulkerBox",
        "furnace" => "Furnace",
        "blast_furnace" => "BlastFurnace",
        "smoker" => "Smoker",
        "banner" => "Banner",
        "skull" => "Skull",
        "mob_spawner" => "MobSpawner",
        "campfire" => "Campfire",
        "enchanting_table" => "EnchantTable",
        "beacon" => "Beacon",
        "bed" => "Bed",
        "flower_pot" => "FlowerPot",
        "lectern" => "Lectern",
        "jukebox" => "Jukebox",
        "hopper" => "Hopper",
        "dispenser" => "Dispenser",
        "dropper" => "Dropper",
        "brewing_stand" => "BrewingStand",
        "bell" => "Bell",
        "crafter" => "Crafter",
        "brushable_block" => "BrushableBlock",
        "decorated_pot" => "DecoratedPot",
        "chiseled_bookshelf" => "ChiseledBookshelf",
        _ => return None,
    })
}

fn extract_nbt_text_string(tag: &Tag) -> Option<String> {
    match tag {
        Tag::String(s) => Some(s.clone()),
        Tag::Compound(_) | Tag::List(_) => Text::from_nbt(tag)
            .ok()
            .map(|t| java_text_to_bedrock_legacy(&t)),
        _ => None,
    }
}

fn sign_color_name_to_argb(color: &str) -> i32 {
    let rgb: u32 = match color {
        "white" => 0x00F0_F0F0,
        "orange" => 0x00F9_801D,
        "magenta" => 0x00C7_4EBD,
        "light_blue" => 0x003A_B3DA,
        "yellow" => 0x00FE_D83D,
        "lime" => 0x0080_C71F,
        "pink" => 0x00F3_8BAA,
        "gray" => 0x0047_4F52,
        "light_gray" => 0x009D_9D97,
        "cyan" => 0x0016_9C9C,
        "purple" => 0x0089_32B8,
        "blue" => 0x003C_44AA,
        "brown" => 0x0083_5432,
        "green" => 0x005E_7C16,
        "red" => 0x00B0_2E26,
        _ => 0x0000_0000, // black
    };
    (0xFF00_0000u32 | rgb) as i32
}

fn convert_sign_side(side: &Compound) -> Compound {
    let mut out = Compound::new();
    let mut lines: Vec<String> = Vec::with_capacity(4);
    if let Some(Tag::List(msgs)) = side.get("messages") {
        for m in msgs.0.iter().take(4) {
            lines.push(extract_nbt_text_string(m).unwrap_or_default());
        }
    }
    let glowing = matches!(side.get("has_glowing_text"), Some(Tag::Byte(b)) if *b != 0);
    let color_argb = match side.get("color") {
        Some(Tag::String(c)) => sign_color_name_to_argb(c),
        _ => 0xFF00_0000u32 as i32,
    };
    out.insert("Text", Tag::String(lines.join("\n")));
    out.insert("SignTextColor", Tag::Int(color_argb));
    out.insert("IgnoreLighting", Tag::Byte(i8::from(glowing)));
    out.insert("PersistFormatting", Tag::Byte(1));
    out.insert("HideGlowOutline", Tag::Byte(0));
    out
}

fn java_menu_type_to_bedrock(menu_type: i32) -> u8 {
    if let Some(name) = mc_data::registry::entry_name("minecraft:menu", menu_type) {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        return match bare {
            "generic_9x1" | "generic_9x2" | "generic_9x3" | "generic_9x4" | "generic_9x5"
            | "generic_9x6" | "shulker_box" => 0, // Container
            "generic_3x3" => 6,       // Dispenser (Dropper overrides to 7)
            "crafter_3x3" => 36,      // Crafter
            "anvil" => 5,             // Anvil
            "beacon" => 13,           // Beacon
            "blast_furnace" => 27,    // BlastFurnace
            "brewing_stand" => 4,     // BrewingStand
            "crafting" => 1,          // Workbench
            "enchantment" => 3,       // Enchantment
            "furnace" => 2,           // Furnace
            "grindstone" => 26,       // Grindstone
            "hopper" => 8,            // Hopper
            "lectern" => 25,          // Lectern
            "loom" => 24,             // Loom
            "merchant" => 15,         // Trading
            "smithing" => 33,         // SmithingTable
            "smoker" => 28,           // Smoker
            "cartography_table" => 30, // Cartography
            "stonecutter" => 29,      // Stonecutter
            _ => 0,
        };
    }
    match menu_type {
        0..=5 | 8 | 21 => 0,
        6 => 6,
        7 => 36,
        9 => 5,
        10 => 13,
        11 => 27,
        12 => 4,
        13 => 1,
        14 => 3,
        15 => 2,
        16 => 26,
        17 => 8,
        18 => 25,
        19 => 24,
        20 => 15,
        22 => 33,
        23 => 28,
        24 => 30,
        25 => 29,
        _ => 0,
    }
}

fn java_menu_local_slot_count(menu_type: i32) -> usize {
    if let Some(name) = mc_data::registry::entry_name("minecraft:menu", menu_type) {
        let bare = name.strip_prefix("minecraft:").unwrap_or(name);
        return match bare {
            "generic_9x1" => 9,
            "generic_9x2" => 18,
            "generic_9x3" | "shulker_box" => 27,
            "generic_9x4" => 36,
            "generic_9x5" => 45,
            "generic_9x6" => 54,
            "generic_3x3" | "crafter_3x3" => 9,
            "anvil" | "blast_furnace" | "furnace" | "smoker" | "grindstone" | "merchant"
            | "cartography_table" => 3,
            "beacon" | "lectern" | "jukebox" => 1,
            "brewing_stand" | "hopper" => 5,
            "crafting" => 10,
            "enchantment" | "stonecutter" => 2,
            "loom" | "smithing" => 4,
            _ => 0,
        };
    }
    match menu_type {
        0 => 9,
        1 => 18,
        2 | 21 => 27,
        3 => 36,
        4 => 45,
        5 => 54,
        6 | 7 => 9,
        9 | 11 | 15 | 16 | 20 | 23 | 24 => 3,
        8 | 10 | 18 => 1,
        12 | 17 => 5,
        13 => 10,
        14 | 25 => 2,
        19 | 22 => 4,
        _ => 0,
    }
}

/// Returns `true` for 0-storage Bedrock UI workstations whose slots live in `WindowIDUI (124)`
/// rather than receiving `InventoryContent(window_id = cid)`.
fn is_ui_workstation_container(container_type: u8) -> bool {
    matches!(container_type, 1 | 3 | 5 | 13 | 15 | 24 | 25 | 26 | 29 | 30 | 33)
}

/// Map a Java workstation local slot index to its Bedrock `WindowIDUI (124)` slot index
/// (returning `None` for derived output slots that Bedrock previews client-side).
fn map_workstation_java_slot_to_ui(container_type: u8, java_slot: usize) -> Option<u32> {
    match container_type {
        // Workbench (CraftingTable): Java 0=result, 1..=9 -> UI 32..=40
        1 if (1..=9).contains(&java_slot) => Some((31 + java_slot) as u32),
        // Enchantment: Java 0=input->14, 1=lapis->15
        3 => match java_slot {
            0 => Some(14),
            1 => Some(15),
            _ => None,
        },
        // Anvil: Java 0=input->1, 1=material->2
        5 => match java_slot {
            0 => Some(1),
            1 => Some(2),
            _ => None,
        },
        // Beacon: Java 0=payment->27
        13 if java_slot == 0 => Some(27),
        // Trading (Merchant): Java 0->4, 1->5
        15 => match java_slot {
            0 => Some(4),
            1 => Some(5),
            _ => None,
        },
        // Loom: Java 0=banner->9, 1=dye->10, 2=pattern->11
        24 => match java_slot {
            0 => Some(9),
            1 => Some(10),
            2 => Some(11),
            _ => None,
        },
        // Grindstone: Java 0->16, 1->17
        26 => match java_slot {
            0 => Some(16),
            1 => Some(17),
            _ => None,
        },
        // Stonecutter: Java 0->3
        29 if java_slot == 0 => Some(3),
        // Cartography: Java 0->12, 1->13
        30 => match java_slot {
            0 => Some(12),
            1 => Some(13),
            _ => None,
        },
        // SmithingTable: Java 0=template->53, 1=base->51, 2=addition->52
        33 => match java_slot {
            0 => Some(53),
            1 => Some(51),
            2 => Some(52),
            _ => None,
        },
        _ => None,
    }
}

fn java_particle_name_to_bedrock_id(name: &str) -> Option<i32> {
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match bare {
        "bubble" => 1,
        "crit" | "damage_indicator" | "enchanted_hit" => 3,
        "smoke" => 5,
        "poof" | "cloud" => 6,
        "flame" | "small_flame" => 8,
        "lava" => 9,
        "large_smoke" => 10,
        "dust" => 11,
        "explosion" => 15,
        "explosion_emitter" => 16,
        "heart" => 18,
        "portal" => 21,
        "splash" => 23,
        "dripping_water" => 26,
        "dripping_lava" => 27,
        "angry_villager" => 38,
        "happy_villager" => 39,
        "enchant" => 40,
        "note" => 42,
        "end_rod" => 46,
        "totem_of_undying" => 49,
        "campfire_cosy_smoke" => 66,
        "campfire_signal_smoke" => 67,
        "soul_fire_flame" => 70,
        "soul" => 71,
        "snowflake" => 74,
        "cherry_leaves" => 86,
        _ => return None,
    })
}

fn resolve_sound_name(sound: &SoundEvent, maps: &BedrockMappings) -> String {
    match sound {
        SoundEvent::Direct { name, .. } => maps.java_sound_to_bedrock(&name.to_string()).to_string(),
        SoundEvent::Reference(holder_id) => {
            let entry_id = holder_id.saturating_sub(1);
            if let Some(name) = mc_data::registry::entry_name("minecraft:sound_event", entry_id) {
                maps.java_sound_to_bedrock(name).to_string()
            } else {
                "random.pop".to_string()
            }
        }
    }
}

fn synthesize_bedrock_skin(_username: &str, uuid: Uuid) -> BedrockSkin {
    crate::skin::deterministic_fallback_skin(uuid, None)
}

fn vec_delta_sum(d: &jw::VecDelta) -> (i32, i32, i32) {
    match d {
        jw::VecDelta::Linear { xa, ya, za } => (i32::from(*xa), i32::from(*ya), i32::from(*za)),
        jw::VecDelta::Stepped { steps, .. } => steps.iter().fold((0, 0, 0), |(x, y, z), st| {
            (
                x + i32::from(st.xa),
                y + i32::from(st.ya),
                z + i32::from(st.za),
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{offline_java_uuid, BedrockIdentity};
    use crate::proto::packets::{
        PKT_ADD_ITEM_ACTOR, PKT_ADD_PLAYER, PKT_AVAILABLE_ACTOR_IDENTIFIERS,
        PKT_AVAILABLE_COMMANDS, PKT_BIOME_DEFINITION_LIST, PKT_BOSS_EVENT, PKT_CONTAINER_CLOSE,
        PKT_CONTAINER_OPEN, PKT_CREATIVE_CONTENT, PKT_ITEM_REGISTRY, PKT_JIGSAW_STRUCTURE_DATA,
        PKT_MOB_ARMOR_EQUIPMENT, PKT_MOB_EFFECT, PKT_MODAL_FORM_REQUEST, PKT_PLAYER_LIST,
        PKT_PLAY_STATUS, PKT_SET_ACTOR_DATA, PKT_SET_ACTOR_MOTION, PKT_SET_DISPLAY_OBJECTIVE,
        PKT_SET_SCORE, PKT_START_GAME, PKT_UPDATE_ABILITIES, PKT_UPDATE_BLOCK, PKT_VOXEL_SHAPES,
    };
    use mc_data::block::BlockState;
    use mc_data::item::Item;
    use mc_data::math::Vec3;
    use mc_protocol::item::{DataComponentPatch, ItemStack};
    use mc_protocol::text::Text;
    use mc_protocol::Identifier;

    fn test_encoder() -> JavaToBedrockEncoder {
        let id = BedrockIdentity {
            bedrock_name: "Tester".into(),
            java_username: "B_Tester".into(),
            java_uuid: offline_java_uuid("B_Tester"),
            xuid: "2535400000000001".into(),
            device_os: 7,
            current_input_mode: 1,
            language_code: "en_US".into(),
            game_version: "1.26.66".into(),
            skin_id: "Standard_Steve".into(),
            skin: BedrockSkin::default_steve(),
            client_public_key_b64: String::new(),
            authenticated_via_oidc: false,
        };
        JavaToBedrockEncoder::new(id, PROTOCOL_2225, "1.26.66".into(), 8, true)
    }

    #[test]
    fn emits_bds_2225_login_sequence_and_player_list_before_add_player() {
        let mut enc = test_encoder();
        let login = jw::Login {
            player_id: 7,
            hardcore: false,
            levels: vec![Identifier::new("minecraft", "overworld")],
            max_players: 20,
            chunk_radius: 8,
            simulation_distance: 8,
            reduced_debug_info: false,
            show_death_screen: true,
            do_limited_crafting: false,
            common: jw::CommonPlayerSpawnInfo {
                dimension_type: 0,
                dimension: Identifier::new("minecraft", "overworld"),
                game_type: jw::GameType(0),
                previous_game_type: None,
                is_flat: false,
                last_death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            enforces_secure_chat: false,
            online_mode: false,
        };
        let mut body = Vec::new();
        login.encode(&mut body);
        let out = enc.on_java_packet(jc::LOGIN, &body);
        let ids: Vec<u32> = out.to_bedrock.iter().map(|p| p.id).collect();
        for req in [
            PKT_JIGSAW_STRUCTURE_DATA,
            PKT_VOXEL_SHAPES,
            PKT_START_GAME,
            PKT_BIOME_DEFINITION_LIST,
            PKT_CREATIVE_CONTENT,
            PKT_ITEM_REGISTRY,
            PKT_AVAILABLE_ACTOR_IDENTIFIERS,
            PKT_UPDATE_ABILITIES,
            PKT_PLAY_STATUS,
        ] {
            assert!(ids.contains(&req), "missing packet 0x{req:02X} in {ids:?}");
        }
        let pos_jigsaw = ids.iter().position(|&x| x == PKT_JIGSAW_STRUCTURE_DATA).unwrap();
        let pos_voxel = ids.iter().position(|&x| x == PKT_VOXEL_SHAPES).unwrap();
        let pos_start = ids.iter().position(|&x| x == PKT_START_GAME).unwrap();
        let pos_items = ids.iter().position(|&x| x == PKT_ITEM_REGISTRY).unwrap();
        let pos_creative = ids.iter().position(|&x| x == PKT_CREATIVE_CONTENT).unwrap();
        assert!(pos_jigsaw < pos_start && pos_voxel < pos_start && pos_items < pos_creative);

        // AddEntity for a remote Java player without prior PlayerInfoUpdate must still emit PlayerList BEFORE AddPlayer
        let other_uuid = Uuid::new_v4();
        let add_p = jw::AddEntity {
            id: 42,
            uuid: other_uuid,
            entity_type: enc.player_entity_type_id,
            x: 1.0,
            y: 64.0,
            z: 2.0,
            movement: Vec3::new(0.0, 0.0, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        };
        let mut abody = Vec::new();
        add_p.encode(&mut abody);
        let aout = enc.on_java_packet(jc::ADD_ENTITY, &abody);
        assert_eq!(aout.to_bedrock[0].id, PKT_PLAYER_LIST);
        assert_eq!(aout.to_bedrock[1].id, PKT_ADD_PLAYER);
        assert!(aout.to_bedrock[0].body.len() > 64 * 64 * 4);
    }

    #[test]
    fn translates_entities_metadata_equipment_blocks_containers_ui_and_native_events() {
        let mut enc = test_encoder();

        // Item entity -> deferred until SET_ENTITY_DATA(8, ItemStack) delivers real stack
        let add_item = jw::AddEntity {
            id: 55,
            uuid: Uuid::new_v4(),
            entity_type: enc.item_entity_type_id,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            movement: Vec3::new(0.0, 0.1, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        };
        let mut buf = Vec::new();
        add_item.encode(&mut buf);
        assert!(
            enc.on_java_packet(jc::ADD_ENTITY, &buf).to_bedrock.is_empty(),
            "ADD_ENTITY for item must defer AddItemActor until SET_ENTITY_DATA(8) arrives"
        );

        // SetEntityData(8, ItemStack) -> spawns AddItemActor with real stack + cached velocity
        buf.clear();
        jw::SetEntityData {
            id: 55,
            items: vec![mc_protocol::metadata::EntityDataItem::new(
                8,
                EntityDataValue::ItemStack(Slot(Some(ItemStack {
                    item: Item::from_name("minecraft:crafting_table").unwrap_or(Item(1)),
                    count: 1,
                    patch: DataComponentPatch::EMPTY,
                }))),
            )],
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::SET_ENTITY_DATA, &buf).to_bedrock[0].id,
            PKT_ADD_ITEM_ACTOR
        );

        // SetEntityMotion (after item is spawned) -> SetActorMotion
        buf.clear();
        jw::SetEntityMotion {
            id: 55,
            movement: Vec3::new(0.2, 0.4, -0.1),
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::SET_ENTITY_MOTION, &buf).to_bedrock[0].id,
            PKT_SET_ACTOR_MOTION
        );

        // SetEntityData -> SetActorData
        buf.clear();
        jw::SetEntityData {
            id: 55,
            items: vec![
                mc_protocol::metadata::EntityDataItem::new(0, EntityDataValue::Byte(0x01 | 0x02)),
                mc_protocol::metadata::EntityDataItem::new(
                    2,
                    EntityDataValue::OptionalComponent(Some(Box::new(Text::literal("Boss")))),
                ),
            ],
        }
        .encode(&mut buf);
        let meta_out = enc.on_java_packet(jc::SET_ENTITY_DATA, &buf);
        assert_eq!(meta_out.to_bedrock[0].id, PKT_SET_ACTOR_DATA);
        let decoded_meta = crate::proto::entities::decode_set_actor_data_v2225(&meta_out.to_bedrock[0].body).unwrap();
        assert_eq!(decoded_meta.runtime_id, 55);

        // SetEquipment armor -> MobArmorEquipment
        buf.clear();
        jw::SetEquipment {
            entity: 55,
            slots: vec![jw::EquipmentEntry {
                slot: EquipmentSlot::Head,
                stack: Slot(Some(ItemStack {
                    item: Item(1),
                    count: 1,
                    patch: DataComponentPatch::EMPTY,
                })),
            }],
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::SET_EQUIPMENT, &buf).to_bedrock[0].id,
            PKT_MOB_ARMOR_EQUIPMENT
        );

        // UpdateMobEffect -> MobEffect
        buf.clear();
        jw::UpdateMobEffect {
            entity_id: 7,
            effect: 0,
            amplifier: 1,
            duration_ticks: 200,
            ambient: false,
            visible: true,
            show_icon: true,
            blend: false,
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::UPDATE_MOB_EFFECT, &buf).to_bedrock[0].id,
            PKT_MOB_EFFECT
        );

        // BlockUpdate for dry stone -> single Layer 0 UpdateBlock (Phase 1 waterlogged_blocks optimization)
        buf.clear();
        jw::BlockUpdate {
            pos: BlockPos::new(1, 64, 2),
            state: BlockState(1),
        }
        .encode(&mut buf);
        let b_out = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
        assert_eq!(b_out.to_bedrock.len(), 1);
        assert_eq!(b_out.to_bedrock[0].id, PKT_UPDATE_BLOCK);

        // OpenScreen + ContainerClose
        buf.clear();
        jw::OpenScreen {
            container_id: 1,
            menu_type: 2,
            title: Text::literal("Chest"),
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::OPEN_SCREEN, &buf).to_bedrock[0].id,
            PKT_CONTAINER_OPEN
        );
        buf.clear();
        jw::ContainerClose { container_id: 1 }.encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::CONTAINER_CLOSE, &buf).to_bedrock[0].id,
            PKT_CONTAINER_CLOSE
        );

        // Scoreboard + BossEvent
        buf.clear();
        jui::SetObjective::add("uhc", Text::literal("UHC")).encode(&mut buf);
        let _ = enc.on_java_packet(jc::SET_OBJECTIVE, &buf);
        buf.clear();
        jui::SetDisplayObjective {
            slot: jui::DisplaySlot::SIDEBAR,
            objective_name: "uhc".into(),
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::SET_DISPLAY_OBJECTIVE, &buf).to_bedrock[0].id,
            PKT_SET_DISPLAY_OBJECTIVE
        );
        buf.clear();
        jui::SetScore {
            owner: "Alice".into(),
            objective_name: "uhc".into(),
            score: 10,
            display: None,
            number_format: None,
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::SET_SCORE, &buf).to_bedrock[0].id,
            PKT_SET_SCORE
        );
        buf.clear();
        jui::BossEvent::add(
            Uuid::new_v4(),
            Text::literal("Dragon"),
            0.75,
            jui::BossBarColor::Purple,
            jui::BossBarOverlay::Progress,
            jui::BossBarProperties::default(),
        )
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::BOSS_EVENT, &buf).to_bedrock[0].id,
            PKT_BOSS_EVENT
        );

        // PlayerAbilities -> UpdateAbilities & Commands -> AvailableCommands
        buf.clear();
        jw::PlayerAbilities {
            invulnerable: true,
            flying: true,
            can_fly: true,
            instabuild: true,
            flying_speed: 0.05,
            walking_speed: 0.1,
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::PLAYER_ABILITIES, &buf).to_bedrock[0].id,
            PKT_UPDATE_ABILITIES
        );

        buf.clear();
        jui::Commands {
            entries: vec![
                jui::CommandNode::root(vec![1, 2]),
                jui::CommandNode::literal("uhc", vec![], true),
                jui::CommandNode::literal("offhand", vec![], true),
            ],
            root_index: 0,
        }
        .encode(&mut buf);
        assert_eq!(
            enc.on_java_packet(jc::COMMANDS, &buf).to_bedrock[0].id,
            PKT_AVAILABLE_COMMANDS
        );

        // Native outbound ModalFormRequest
        let nat = enc.on_bedrock_native(&BedrockNativeOut::ModalFormRequest {
            form_id: 9,
            form_json: r#"{"type":"modal","title":"T","content":"C","button1":"A","button2":"B"}"#
                .into(),
        });
        assert_eq!(nat[0].id, PKT_MODAL_FORM_REQUEST);
    }

    #[test]
    fn wave_b_fixes_items_containers_weather_gamemode_offhand_and_dimension_fsm() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::{
            PKT_BLOCK_ENTITY_DATA, PKT_CHANGE_DIMENSION, PKT_CONTAINER_SET_DATA,
            PKT_INVENTORY_CONTENT, PKT_INVENTORY_SLOT, PKT_LEVEL_EVENT, PKT_MOB_EQUIPMENT,
            PKT_MOVE_PLAYER, PKT_PLAYER_HOTBAR, PKT_REMOVE_OBJECTIVE, PKT_SET_PLAYER_GAME_TYPE,
        };

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();

        // 1. sync_client_pose converts eye Y -> feet Y & updates yaw/pitch/tick
        enc.sync_client_pose(10.5, 65.62, -4.5, 90.0, 15.0, true, 42);
        assert!((enc.pos_y - 64.0).abs() < 1e-3);
        assert_eq!(enc.tick, 42);

        // 2. encode_open_container_override suppresses duplicate OPEN_SCREEN
        let open_pkt = enc.encode_open_container_override(
            3,
            1, // Workbench
            BedrockBlockPos::new(10, 64, -4),
            -1,
            10,
            13, // crafting
        );
        assert_eq!(open_pkt.id, PKT_CONTAINER_OPEN);
        let mut buf = Vec::new();
        jw::OpenScreen {
            container_id: 3,
            menu_type: 13,
            title: Text::literal("Crafting"),
        }
        .encode(&mut buf);
        assert!(
            enc.on_java_packet(jc::OPEN_SCREEN, &buf).to_bedrock.is_empty(),
            "duplicate OPEN_SCREEN after override must be skipped"
        );

        // Workbench CONTAINER_SET_CONTENT must NOT emit InventoryContent(window_id=3);
        // it routes local inputs to WindowIDUI(124) and player 36 slots to Window 0.
        buf.clear();
        VarInt(3).encode(&mut buf); // cid
        VarInt(1).encode(&mut buf); // state_id
        VarInt(46).encode(&mut buf); // 10 local + 36 player
        for _ in 0..46 {
            Slot(None).encode(&mut buf);
        }
        Slot(None).encode(&mut buf); // carried
        let content_out = enc.on_java_packet(jc::CONTAINER_SET_CONTENT, &buf);
        assert!(
            content_out.to_bedrock.iter().all(|p| {
                if p.id == PKT_INVENTORY_CONTENT {
                    let mut rd = BedrockReader::new(&p.body);
                    rd.read_var_u32().unwrap() == 0
                } else {
                    true
                }
            }),
            "Workbench must never send InventoryContent to window_id=3"
        );
        let close_pkt = enc.encode_close_container_override(3, 1, true);
        assert_eq!(close_pkt.id, PKT_CONTAINER_CLOSE);

        // 3. Furnace CONTAINER_SET_DATA remaps Java 0->1 (litTime), 1->2 (litDur), 2->0 (cookTime)
        let _ = enc.encode_open_container_override(4, 2, BedrockBlockPos::new(1, 64, 1), -1, 3, 14);
        for (jprop, jval, expected_bprop) in [(0i16, 1600i16, 1i32), (1, 1600, 2), (2, 75, 0), (3, 200, 3)] {
            buf.clear();
            VarInt(4).encode(&mut buf);
            jprop.encode(&mut buf);
            jval.encode(&mut buf);
            let out = enc.on_java_packet(jc::CONTAINER_SET_DATA, &buf);
            assert_eq!(out.to_bedrock[0].id, PKT_CONTAINER_SET_DATA);
            let mut rd = BedrockReader::new(&out.to_bedrock[0].body);
            assert_eq!(rd.read_u8().unwrap(), 4);
            assert_eq!(rd.read_var_i32().unwrap(), expected_bprop);
            assert_eq!(rd.read_var_i32().unwrap(), i32::from(jval));
        }

        // 4. Remote SET_EQUIPMENT(OffHand) -> MobEquipment(window_id=119), NEVER InventorySlot!
        buf.clear();
        jw::SetEquipment {
            entity: 99,
            slots: vec![jw::EquipmentEntry {
                slot: EquipmentSlot::OffHand,
                stack: Slot(Some(ItemStack {
                    item: Item::from_name("minecraft:shield").unwrap_or(Item(1)),
                    count: 1,
                    patch: DataComponentPatch::EMPTY,
                })),
            }],
        }
        .encode(&mut buf);
        let eq_out = enc.on_java_packet(jc::SET_EQUIPMENT, &buf);
        assert_eq!(eq_out.to_bedrock.len(), 1);
        assert_eq!(eq_out.to_bedrock[0].id, PKT_MOB_EQUIPMENT);
        assert_ne!(eq_out.to_bedrock[0].id, PKT_INVENTORY_SLOT);
        assert_eq!(*eq_out.to_bedrock[0].body.last().unwrap(), 119);

        // 5. SET_HELD_SLOT -> PlayerHotBar (0x30)
        buf.clear();
        jw::SetHeldSlot { slot: 5 }.encode(&mut buf);
        let hb_out = enc.on_java_packet(jc::SET_HELD_SLOT, &buf);
        assert_eq!(hb_out.to_bedrock[0].id, PKT_PLAYER_HOTBAR);

        // 6. GAME_EVENT: Rain 1->3001, StopRain 2->3003, Spectator 3->6
        buf.clear();
        jw::GameEvent { event: 1, param: 0.0 }.encode(&mut buf);
        let rain_out = enc.on_java_packet(jc::GAME_EVENT, &buf);
        assert_eq!(rain_out.to_bedrock[0].id, PKT_LEVEL_EVENT);
        assert_eq!(BedrockReader::new(&rain_out.to_bedrock[0].body).read_var_i32().unwrap(), 3001);

        buf.clear();
        jw::GameEvent { event: 2, param: 0.0 }.encode(&mut buf);
        let stop_out = enc.on_java_packet(jc::GAME_EVENT, &buf);
        assert_eq!(BedrockReader::new(&stop_out.to_bedrock[0].body).read_var_i32().unwrap(), 3003);

        buf.clear();
        jw::GameEvent { event: 3, param: 3.0 }.encode(&mut buf);
        let spec_out = enc.on_java_packet(jc::GAME_EVENT, &buf);
        assert_eq!(spec_out.to_bedrock[0].id, PKT_SET_PLAYER_GAME_TYPE);
        assert_eq!(BedrockReader::new(&spec_out.to_bedrock[0].body).read_var_i32().unwrap(), 6);

        // 7. LEVEL_EVENT 1018 (BlazeFireball) -> Bedrock 1009 (NOT 1018 EndermanTeleport)
        buf.clear();
        1018i32.encode(&mut buf);
        BlockPos::new(0, 64, 0).encode(&mut buf);
        0i32.encode(&mut buf);
        let blaze_out = enc.on_java_packet(jc::LEVEL_EVENT, &buf);
        assert_eq!(BedrockReader::new(&blaze_out.to_bedrock[0].body).read_var_i32().unwrap(), 1009);

        // 8. java_slot_to_bedrock Disk LE-NBT + shield trailing i64 + colored bed metadata
        let mut shield_patch = DataComponentPatch::EMPTY;
        shield_patch.set(item_comp::DAMAGE, DataComponent::Int(5));
        let shield_stack = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:shield").unwrap(),
                count: 1,
                patch: shield_patch,
            })),
            maps,
        );
        // Disk LE-NBT starts after i16(-1) + u8(1) with TAG_Compound(10) + u16_le(0)
        assert_eq!(&shield_stack.extra_data[0..3], &[0xFF, 0xFF, 0x01]);
        assert_eq!(&shield_stack.extra_data[3..6], &[0x0A, 0x00, 0x00]);
        // Trailing can_place(4B) + can_break(4B) + shield blocking_tick(8B) = 16 zero bytes
        assert!(shield_stack.extra_data.ends_with(&[0u8; 16]));

        let red_bed = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:red_bed").unwrap(),
                count: 1,
                patch: DataComponentPatch::EMPTY,
            })),
            maps,
        );
        assert_eq!(red_bed.metadata, 14);

        // 9. Cross-dimension ChangeDimension FSM: RESPAWN defers -> PLAYER_POSITION emits ChangeDimension -> ACK emits PlayerSpawn
        buf.clear();
        jw::Respawn {
            common: jw::CommonPlayerSpawnInfo {
                dimension_type: 1,
                dimension: Identifier::new("minecraft", "the_nether"),
                game_type: jw::GameType(0),
                previous_game_type: None,
                is_flat: false,
                last_death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            data_to_keep: 3, // portal travel (NOT death)
        }
        .encode(&mut buf);
        let resp_out = enc.on_java_packet(jc::RESPAWN, &buf);
        assert!(
            resp_out.to_bedrock.iter().all(|p| p.id != PKT_CHANGE_DIMENSION),
            "RESPAWN must defer ChangeDimension until PLAYER_POSITION delivers destination coords"
        );
        buf.clear();
        jw::PlayerPosition {
            teleport_id: 7,
            change: jw::PositionMoveRotation {
                pos: Vec3::new(100.5, 70.0, -50.5),
                delta: Vec3::new(0.0, 0.0, 0.0),
                y_rot: 0.0,
                x_rot: 0.0,
            },
            relatives: jw::Relatives(0),
        }
        .encode(&mut buf);
        let pos_out = enc.on_java_packet(jc::PLAYER_POSITION, &buf);
        assert!(pos_out.to_bedrock.iter().any(|p| p.id == PKT_CHANGE_DIMENSION));
        assert!(
            pos_out.to_bedrock.iter().all(|p| p.id != PKT_PLAY_STATUS),
            "PlayStatus::PlayerSpawn must wait for DimensionChangeAck(14)"
        );
        let ack_out = enc.on_dimension_change_ack();
        assert!(ack_out.iter().any(|p| p.id == PKT_MOVE_PLAYER));
        assert!(ack_out.iter().any(|p| p.id == PKT_SET_ACTOR_DATA));
        assert!(ack_out.iter().any(|p| p.id == PKT_PLAY_STATUS));

        // 10. Scoreboard buffers pre-display scores and skips RemoveObjective("")
        buf.clear();
        jui::SetDisplayObjective {
            slot: jui::DisplaySlot::SIDEBAR,
            objective_name: String::new(),
        }
        .encode(&mut buf);
        assert!(
            enc.on_java_packet(jc::SET_DISPLAY_OBJECTIVE, &buf)
                .to_bedrock
                .iter()
                .all(|p| p.id != PKT_REMOVE_OBJECTIVE),
            "Clearing an empty slot must not emit RemoveObjective(\"\")"
        );

        // 11. BLOCK_ENTITY_DATA preserves real entity_type & ZigZag y=65
        let chest_be_id =
            mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:chest")
                .unwrap_or(1);
        buf.clear();
        jw::BlockEntityData {
            pos: BlockPos::new(4, 65, -2),
            entity_type: chest_be_id,
            tag: Compound::new(),
        }
        .encode(&mut buf);
        let be_out = enc.on_java_packet(jc::BLOCK_ENTITY_DATA, &buf);
        assert_eq!(be_out.to_bedrock[0].id, PKT_BLOCK_ENTITY_DATA);
        let (dec_pos, dec_nbt) = enc
            .codec
            .decode_block_entity_data(&be_out.to_bedrock[0].body)
            .expect("decode BlockEntityData v2225");
        assert_eq!(dec_pos, BedrockBlockPos::new(4, 65, -2));
        assert_eq!(dec_nbt.get_str("id"), Some("Chest"));

        // 12. java_menu_type_to_bedrock fixes Crafter/Lectern/Cartography (26.4 inserted jukebox at 8)
        assert_eq!(java_menu_type_to_bedrock(7), 36); // Crafter
        assert_eq!(java_menu_type_to_bedrock(18), 25); // Lectern
        assert_eq!(java_menu_type_to_bedrock(24), 30); // Cartography

        // 13. Particle off-by-1 fixes
        assert_eq!(java_particle_name_to_bedrock_id("minecraft:campfire_cosy_smoke"), Some(66));
        assert_eq!(java_particle_name_to_bedrock_id("minecraft:cherry_leaves"), Some(86));
    }

    #[test]
    fn same_dimension_respawn_emits_player_loaded_ack() {
        use crate::proto::packets::PKT_RESPAWN;

        let mut enc = test_encoder();
        let mut buf = Vec::new();
        jw::Respawn {
            common: jw::CommonPlayerSpawnInfo {
                dimension_type: 0,
                dimension: Identifier::new("minecraft", "overworld"),
                game_type: jw::GameType(0),
                previous_game_type: None,
                is_flat: false,
                last_death_location: None,
                portal_cooldown: 0,
                sea_level: 63,
            },
            data_to_keep: 0, // death respawn in same dimension
        }
        .encode(&mut buf);
        let resp_out = enc.on_java_packet(jc::RESPAWN, &buf);
        assert!(
            resp_out.java_acks.is_empty(),
            "RESPAWN itself must not emit PLAYER_LOADED before PLAYER_POSITION"
        );

        buf.clear();
        jw::PlayerPosition {
            teleport_id: 9,
            change: jw::PositionMoveRotation {
                pos: Vec3::new(0.5, 65.0, 0.5),
                delta: Vec3::new(0.0, 0.0, 0.0),
                y_rot: 0.0,
                x_rot: 0.0,
            },
            relatives: jw::Relatives(0),
        }
        .encode(&mut buf);
        let pos_out = enc.on_java_packet(jc::PLAYER_POSITION, &buf);
        assert!(
            pos_out.java_acks.iter().any(|(id, _)| *id == js::ACCEPT_TELEPORTATION),
            "respawn PLAYER_POSITION must emit ACCEPT_TELEPORTATION"
        );
        assert!(
            pos_out
                .java_acks
                .iter()
                .any(|(id, body)| *id == js::PLAYER_LOADED && body.is_empty()),
            "respawn PLAYER_POSITION must emit empty (js::PLAYER_LOADED, vec![])"
        );
        assert!(pos_out.to_bedrock.iter().any(|p| p.id == PKT_RESPAWN));
        assert!(pos_out.to_bedrock.iter().any(|p| p.id == PKT_PLAY_STATUS));

        // Subsequent non-respawn teleport must NOT re-emit PLAYER_LOADED.
        let normal_pos_out = enc.on_java_packet(jc::PLAYER_POSITION, &buf);
        assert!(
            normal_pos_out
                .java_acks
                .iter()
                .all(|(id, _)| *id != js::PLAYER_LOADED),
            "non-respawn PLAYER_POSITION must not emit PLAYER_LOADED"
        );
    }

    /// Minimal Bedrock Disk LE-NBT compound decoder for unit-testing `BedrockItemStack.extra_data`.
    fn decode_item_extra_nbt(extra: &[u8]) -> Option<Compound> {
        use crate::proto::io::BedrockReader;
        if extra.len() < 6 {
            return None;
        }
        let mut r = BedrockReader::new(extra);
        let marker = r.read_i16_le().ok()?;
        if marker != -1 {
            return None;
        }
        let _ver = r.read_u8().ok()?;
        let root_ty = r.read_u8().ok()?;
        assert_eq!(root_ty, 10);
        let _root_name = read_disk_str(&mut r);
        Some(read_disk_compound(&mut r))
    }

    fn read_disk_str(r: &mut crate::proto::io::BedrockReader<'_>) -> String {
        let len = r.read_u16_le().unwrap() as usize;
        let bytes = r.read_exact(len).unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn read_disk_compound(r: &mut crate::proto::io::BedrockReader<'_>) -> Compound {
        let mut c = Compound::new();
        loop {
            let tid = r.read_u8().unwrap();
            if tid == 0 {
                break;
            }
            let key = read_disk_str(r);
            let val = read_disk_payload(r, tid);
            c.insert(key, val);
        }
        c
    }

    fn read_disk_payload(r: &mut crate::proto::io::BedrockReader<'_>, tid: u8) -> Tag {
        match tid {
            1 => Tag::Byte(r.read_i8().unwrap()),
            2 => Tag::Short(r.read_i16_le().unwrap()),
            3 => Tag::Int(r.read_i32_le().unwrap()),
            4 => Tag::Long(r.read_i64_le().unwrap()),
            5 => Tag::Float(r.read_f32_le().unwrap()),
            6 => Tag::Double(r.read_f64_le().unwrap()),
            7 => {
                let len = r.read_i32_le().unwrap() as usize;
                let raw = r.read_exact(len).unwrap();
                Tag::ByteArray(raw.iter().map(|&b| b as i8).collect())
            }
            8 => Tag::String(read_disk_str(r)),
            9 => {
                let elem = r.read_u8().unwrap();
                let len = r.read_i32_le().unwrap() as usize;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(read_disk_payload(r, elem));
                }
                Tag::List(List(items))
            }
            10 => Tag::Compound(read_disk_compound(r)),
            11 => {
                let len = r.read_i32_le().unwrap() as usize;
                let mut arr = Vec::with_capacity(len);
                for _ in 0..len {
                    arr.push(r.read_i32_le().unwrap());
                }
                Tag::IntArray(arr)
            }
            12 => {
                let len = r.read_i32_le().unwrap() as usize;
                let mut arr = Vec::with_capacity(len);
                for _ in 0..len {
                    arr.push(r.read_i64_le().unwrap());
                }
                Tag::LongArray(arr)
            }
            other => panic!("unexpected disk NBT tag id {other}"),
        }
    }

    #[test]
    fn waterlogged_block_transition_to_dry_clears_layer1_air() {
        use crate::proto::io::BedrockReader;

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();
        let pos = BlockPos::new(5, 64, 5);
        let bpos = BedrockBlockPos::new(5, 64, 5);

        let wl_state_id = (0..BlockState::count() as i32)
            .find(|&id| maps.java_block_state_to_bedrock_full(id).1);

        let mut buf = Vec::new();
        if let Some(wl_id) = wl_state_id {
            jw::BlockUpdate {
                pos,
                state: BlockState(wl_id as u16),
            }
            .encode(&mut buf);
            let wl_out = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
            assert_eq!(wl_out.to_bedrock.len(), 2);
            let mut r1 = BedrockReader::new(&wl_out.to_bedrock[1].body);
            assert_eq!(r1.read_s_block_pos().unwrap(), bpos);
            assert_eq!(r1.read_var_u32().unwrap(), maps.water_runtime_id);
            let _flags = r1.read_var_u32().unwrap();
            assert_eq!(r1.read_var_u32().unwrap(), 1);
        } else {
            enc.waterlogged_blocks.insert(bpos);
        }

        // Replacing waterlogged block with dry stone must emit BOTH Layer 0 (stone) and Layer 1 (air).
        buf.clear();
        jw::BlockUpdate {
            pos,
            state: BlockState(1),
        }
        .encode(&mut buf);
        let dry_out = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
        assert_eq!(dry_out.to_bedrock.len(), 2);
        assert_eq!(dry_out.to_bedrock[0].id, PKT_UPDATE_BLOCK);
        assert_eq!(dry_out.to_bedrock[1].id, PKT_UPDATE_BLOCK);
        let mut r_air = BedrockReader::new(&dry_out.to_bedrock[1].body);
        assert_eq!(r_air.read_s_block_pos().unwrap(), bpos);
        assert_eq!(r_air.read_var_u32().unwrap(), maps.air_runtime_id);
        let _flags = r_air.read_var_u32().unwrap();
        assert_eq!(r_air.read_var_u32().unwrap(), 1);

        // Subsequent dry update at the same coordinate emits only Layer 0.
        let dry_again = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
        assert_eq!(dry_again.to_bedrock.len(), 1);
    }

    #[test]
    fn ps5_safe_armor_trims_allow_vanilla_and_strip_custom() {
        use crate::proto::packets::PKT_TRIM_DATA;
        use mc_protocol::item::{InlineTrim, RegistryHolder, TrimMaterialValue, TrimPatternValue};

        let enc = test_encoder();
        let maps = BedrockMappings::global();
        assert_eq!(enc.encode_join_trim_data().id, PKT_TRIM_DATA);

        let pat_id = mc_data::synced::entry_id("minecraft:trim_pattern", "minecraft:wayfinder")
            .expect("wayfinder trim pattern") as i32;
        let mat_id = mc_data::synced::entry_id("minecraft:trim_material", "minecraft:netherite")
            .expect("netherite trim material") as i32;

        // 1. Vanilla armor + vanilla trim -> Trim compound emitted.
        let mut patch = DataComponentPatch::EMPTY;
        patch.set(
            item_comp::TRIM,
            DataComponent::ArmorTrim(ArmorTrim::reference(mat_id, pat_id)),
        );
        let chestplate = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:diamond_chestplate").unwrap(),
                count: 1,
                patch: patch.clone(),
            })),
            maps,
        );
        let nbt = decode_item_extra_nbt(&chestplate.extra_data).expect("trim nbt");
        let trim_c = nbt.get_compound("Trim").expect("Trim compound");
        assert_eq!(trim_c.get_str("Pattern"), Some("wayfinder"));
        assert_eq!(trim_c.get_str("Material"), Some("netherite"));

        // 2. Non-armor item with vanilla trim -> stripped.
        let sword = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:diamond_sword").unwrap(),
                count: 1,
                patch,
            })),
            maps,
        );
        assert!(sword.extra_data.is_empty(), "non-armor item must strip Trim");

        // 3. Custom / unknown inline trim on vanilla armor -> stripped (PS5 safety).
        let mut custom_patch = DataComponentPatch::EMPTY;
        custom_patch.set(
            item_comp::TRIM,
            DataComponent::ArmorTrim(ArmorTrim {
                material: RegistryHolder { holder_id: 0 },
                pattern: RegistryHolder { holder_id: 0 },
                inline: Some(Box::new(InlineTrim {
                    material: Some(TrimMaterialValue {
                        palette_id: Identifier::new("custom", "unobtanium"),
                        description: Text::literal("Unobtanium"),
                    }),
                    pattern: Some(TrimPatternValue {
                        asset_id: Identifier::new("custom", "fake_pattern"),
                        description: Text::literal("Fake"),
                        decal: false,
                    }),
                })),
            }),
        );
        let stripped = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:netherite_helmet").unwrap(),
                count: 1,
                patch: custom_patch,
            })),
            maps,
        );
        assert!(
            stripped.extra_data.is_empty(),
            "custom trim must be stripped for PS5 safety"
        );
    }

    #[test]
    fn banner_and_shield_inverted_colors_6_layer_cap_and_ominous_banner() {
        let maps = BedrockMappings::global();
        let stripe_bottom =
            mc_data::synced::entry_id("minecraft:banner_pattern", "minecraft:stripe_bottom")
                .expect("stripe_bottom") as i32;
        let flower =
            mc_data::synced::entry_id("minecraft:banner_pattern", "minecraft:flower")
                .expect("flower") as i32;

        // 1. Shield with white base (0 -> Bedrock 15) and 8 layers -> capped at 6 layers.
        let mut shield_patch = DataComponentPatch::EMPTY;
        shield_patch.set(item_comp::BASE_COLOR, DataComponent::BaseColor(0));
        let layers = vec![
            (stripe_bottom, 14), // red -> 1
            (flower, 11),        // blue -> 4
            (stripe_bottom, 15), // black -> 0
            (flower, 0),         // white -> 15
            (stripe_bottom, 4),  // yellow -> 11
            (flower, 5),         // lime -> 10
            (stripe_bottom, 1),  // layer 7 (must be dropped)
            (flower, 2),         // layer 8 (must be dropped)
        ];
        shield_patch.set(
            item_comp::BANNER_PATTERNS,
            DataComponent::BannerPatterns(layers),
        );
        let shield = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:shield").unwrap(),
                count: 1,
                patch: shield_patch,
            })),
            maps,
        );
        let nbt = decode_item_extra_nbt(&shield.extra_data).expect("shield nbt");
        assert_eq!(nbt.get("Base"), Some(&Tag::Int(15)));
        let Some(Tag::List(pats)) = nbt.get("Patterns") else {
            panic!("missing Patterns list");
        };
        assert_eq!(pats.0.len(), 6, "Bedrock caps banner/shield layers at 6");
        let Tag::Compound(first) = &pats.0[0] else {
            panic!("layer 0 must be compound");
        };
        assert_eq!(first.get("Color"), Some(&Tag::Int(1)));
        assert_eq!(first.get_str("Pattern"), Some("bs"));

        // 2. Ominous Banner -> Type = Int(1)
        let mut om_patch = DataComponentPatch::EMPTY;
        om_patch.item_name(Text::translatable("block.minecraft.ominous_banner"));
        let ominous = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:white_banner").unwrap(),
                count: 1,
                patch: om_patch,
            })),
            maps,
        );
        let om_nbt = decode_item_extra_nbt(&ominous.extra_data).expect("ominous nbt");
        assert_eq!(om_nbt.get("Type"), Some(&Tag::Int(1)));
    }

    #[test]
    fn books_fireworks_crossbow_and_anvil_repair_cost() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::PKT_ACTOR_EVENT;
        use mc_protocol::item::{
            Filterable, Fireworks, ItemStackTemplate, WritableBookContent, WrittenBookContent,
        };

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();

        // 1. Written book with mandatory "photoname": ""
        let mut book_patch = DataComponentPatch::EMPTY;
        book_patch.set(
            item_comp::WRITTEN_BOOK_CONTENT,
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("Guide".into()),
                author: "Steve".into(),
                generation: 1,
                pages: vec![
                    Filterable::raw(Text::literal("Page One")),
                    Filterable::raw(Text::literal("Page Two")),
                ],
                resolved: true,
            }),
        );
        let wbook = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:written_book").unwrap(),
                count: 1,
                patch: book_patch,
            })),
            maps,
        );
        let bnbt = decode_item_extra_nbt(&wbook.extra_data).expect("book nbt");
        assert_eq!(bnbt.get_str("title"), Some("Guide"));
        assert_eq!(bnbt.get_str("author"), Some("Steve"));
        assert_eq!(bnbt.get("generation"), Some(&Tag::Int(1)));
        let Some(Tag::List(pages)) = bnbt.get("pages") else {
            panic!("missing pages");
        };
        assert_eq!(pages.0.len(), 2);
        for (idx, expected) in ["Page One", "Page Two"].iter().enumerate() {
            let Tag::Compound(pc) = &pages.0[idx] else {
                panic!("page must be compound");
            };
            assert_eq!(pc.get_str("text"), Some(*expected));
            assert_eq!(pc.get_str("photoname"), Some(""));
        }

        // 2. Writable book with mandatory "photoname": ""
        let mut wb_patch = DataComponentPatch::EMPTY;
        wb_patch.set(
            item_comp::WRITABLE_BOOK_CONTENT,
            DataComponent::WritableBookContent(WritableBookContent {
                pages: vec![Filterable::raw("Draft".into())],
            }),
        );
        let qbook = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:writable_book").unwrap(),
                count: 1,
                patch: wb_patch,
            })),
            maps,
        );
        let qnbt = decode_item_extra_nbt(&qbook.extra_data).expect("writable book nbt");
        let Some(Tag::List(qpages)) = qnbt.get("pages") else {
            panic!("missing writable pages");
        };
        let Tag::Compound(q0) = &qpages.0[0] else {
            panic!("writable page compound");
        };
        assert_eq!(q0.get_str("text"), Some("Draft"));
        assert_eq!(q0.get_str("photoname"), Some(""));

        // 3. Firework rocket
        let mut fw_patch = DataComponentPatch::EMPTY;
        fw_patch.set(
            item_comp::FIREWORKS,
            DataComponent::Fireworks(Fireworks {
                flight_duration: 2,
                explosions: vec![FireworkExplosion {
                    shape: 2, // star
                    colors: vec![DYE_FIREWORK_COLOR[14]], // red -> Bedrock 1
                    fade_colors: vec![DYE_FIREWORK_COLOR[0]], // white -> Bedrock 15
                    has_trail: true,
                    has_twinkle: true,
                }],
            }),
        );
        let rocket = java_slot_to_bedrock(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:firework_rocket").unwrap(),
                count: 3,
                patch: fw_patch,
            })),
            maps,
        );
        let fnbt = decode_item_extra_nbt(&rocket.extra_data).expect("firework nbt");
        let fwc = fnbt.get_compound("Fireworks").expect("Fireworks compound");
        assert_eq!(fwc.get("Flight"), Some(&Tag::Byte(2)));
        let Some(Tag::List(exps)) = fwc.get("Explosions") else {
            panic!("missing Explosions");
        };
        let Tag::Compound(e0) = &exps.0[0] else {
            panic!("explosion compound");
        };
        assert_eq!(e0.get("FireworkType"), Some(&Tag::Byte(2)));
        assert_eq!(e0.get("FireworkColor"), Some(&Tag::ByteArray(vec![1])));
        assert_eq!(e0.get("FireworkFade"), Some(&Tag::ByteArray(vec![15])));
        assert_eq!(e0.get("FireworkTrail"), Some(&Tag::Byte(1)));
        assert_eq!(e0.get("FireworkFlicker"), Some(&Tag::Byte(1)));

        // 4. Crossbow chargedItem + Anvil RepairCost + FINISHED_CHARGING_ITEM transition
        let arrow = Item::from_name("minecraft:arrow").unwrap();
        let mut cb_patch = DataComponentPatch::EMPTY;
        cb_patch.set(
            item_comp::CHARGED_PROJECTILES,
            DataComponent::ItemStackTemplates(vec![ItemStackTemplate {
                item: i32::from(arrow.0),
                count: 1,
                patch: DataComponentPatch::EMPTY,
            }]),
        );
        cb_patch.set(item_comp::REPAIR_COST, DataComponent::Int(7));
        let charged_slot = Slot(Some(ItemStack {
            item: Item::from_name("minecraft:crossbow").unwrap(),
            count: 1,
            patch: cb_patch,
        }));
        let cb = java_slot_to_bedrock(&charged_slot, maps);
        let cbnbt = decode_item_extra_nbt(&cb.extra_data).expect("crossbow nbt");
        assert_eq!(cbnbt.get("RepairCost"), Some(&Tag::Int(7)));
        let charged = cbnbt.get_compound("chargedItem").expect("chargedItem");
        assert_eq!(charged.get_str("Name"), Some("minecraft:arrow"));
        assert_eq!(charged.get("Count"), Some(&Tag::Byte(1)));
        assert_eq!(charged.get("Damage"), Some(&Tag::Short(0)));

        // Loading crossbow in active hotbar slot 0 emits ActorEvent::FINISHED_CHARGING_ITEM (74)
        let mut slot_buf = Vec::new();
        VarInt(0).encode(&mut slot_buf); // cid 0
        VarInt(1).encode(&mut slot_buf); // state_id
        36i16.encode(&mut slot_buf); // hotbar slot 0
        charged_slot.encode(&mut slot_buf);
        let slot_out = enc.on_java_packet(jc::CONTAINER_SET_SLOT, &slot_buf);
        let actor_ev = slot_out
            .to_bedrock
            .iter()
            .find(|p| p.id == PKT_ACTOR_EVENT)
            .expect("FINISHED_CHARGING_ITEM ActorEvent");
        let mut rd = BedrockReader::new(&actor_ev.body);
        assert_eq!(rd.read_var_u64().unwrap(), enc.player_entity_id as u64);
        assert_eq!(
            rd.read_u8().unwrap(),
            tables::actor_event::FINISHED_CHARGING_ITEM
        );
    }

    #[test]
    fn filled_map_item_and_map_item_data_and_lodestone_compass_tracking() {
        use crate::proto::io::BedrockReader;
        use crate::proto::nbt::read_network_nbt_compound;
        use crate::proto::packets::{
            PKT_CLIENTBOUND_MAP_ITEM_DATA, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST,
        };
        use mc_protocol::item::{GlobalPos, LodestoneTracker};
        use mc_protocol::packets::map_item::{MapDecoration, MapPatch};

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();

        // 1. Filled map item NBT carries map_uuid + map_display_players
        let mut map_patch = DataComponentPatch::EMPTY;
        map_patch.set(item_comp::MAP_ID, DataComponent::MapId(42));
        let map_item = enc.java_slot_to_bedrock_with_encoder(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:filled_map").unwrap(),
                count: 1,
                patch: map_patch,
            })),
            maps,
        );
        let mnbt = decode_item_extra_nbt(&map_item.extra_data).expect("map item nbt");
        assert_eq!(mnbt.get("map_uuid"), Some(&Tag::Long(42)));
        assert_eq!(mnbt.get("map_display_players"), Some(&Tag::Byte(1)));

        // 2. jc::MAP_ITEM_DATA -> ClientBoundMapItemData (67)
        let mansion_id =
            mc_data::registry::protocol_id("minecraft:map_decoration_type", "minecraft:mansion")
                .unwrap_or(0);
        let map_pkt = MapItemData {
            map_id: 42,
            scale: 1,
            locked: true,
            decorations: Some(vec![MapDecoration {
                type_id: mansion_id,
                x: -16,
                y: 24,
                rot: 4,
                name: Some("Mansion".into()),
            }]),
            color_patch: Some(MapPatch {
                start_x: 2,
                start_y: 3,
                width: 2,
                height: 1,
                colors: vec![(8 << 2) | 2, (1 << 2) | 2], // Snow + Grass at full shade
            }),
        };
        let mut buf = Vec::new();
        map_pkt.encode(&mut buf);
        let map_out = enc.on_java_packet(jc::MAP_ITEM_DATA, &buf);
        assert_eq!(map_out.to_bedrock.len(), 1);
        assert_eq!(map_out.to_bedrock[0].id, PKT_CLIENTBOUND_MAP_ITEM_DATA);
        let mut mr = BedrockReader::new(&map_out.to_bedrock[0].body);
        assert_eq!(mr.read_var_i64().unwrap(), 42);
        assert_eq!(mr.read_u8().unwrap(), 0);
        assert!(mr.read_bool().unwrap());

        // 3. Lodestone compass allocates trackingHandle and answers PositionTrackingDBClientRequest
        let mut lpatch = DataComponentPatch::EMPTY;
        lpatch.set(
            item_comp::LODESTONE_TRACKER,
            DataComponent::LodestoneTracker(LodestoneTracker {
                target: Some(GlobalPos {
                    dimension: Identifier::new("minecraft", "the_nether"),
                    pos: BlockPos::new(10, 64, -20),
                }),
                tracked: true,
            }),
        );
        let compass = enc.java_slot_to_bedrock_with_encoder(
            &Slot(Some(ItemStack {
                item: Item::from_name("minecraft:compass").unwrap(),
                count: 1,
                patch: lpatch,
            })),
            maps,
        );
        let cnbt = decode_item_extra_nbt(&compass.extra_data).expect("compass nbt");
        let Some(&Tag::Int(tid)) = cnbt.get("trackingHandle") else {
            panic!("missing trackingHandle");
        };
        assert!(tid > 0);

        let bcast = enc.handle_position_tracking_request(tid);
        assert_eq!(bcast.id, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST);
        let mut tr = BedrockReader::new(&bcast.body);
        assert_eq!(tr.read_u8().unwrap(), POS_TRACK_BROADCAST_UPDATE);
        assert_eq!(tr.read_var_i32().unwrap(), tid);
        let (_, payload) = read_network_nbt_compound(&mut tr).unwrap();
        assert_eq!(payload.get("dim"), Some(&Tag::Int(1)));
        assert_eq!(
            payload.get("pos"),
            Some(&Tag::List(List(vec![
                Tag::Int(10),
                Tag::Int(64),
                Tag::Int(-20),
            ])))
        );

        let missing = enc.handle_position_tracking_request(9999);
        assert_eq!(missing.id, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST);
        let mut tr2 = BedrockReader::new(&missing.body);
        assert_eq!(tr2.read_u8().unwrap(), POS_TRACK_BROADCAST_NOT_FOUND);
    }

    #[test]
    fn shield_cooldown_clears_blocking_and_actor_events_match_2225() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::{
            PKT_ACTOR_EVENT, PKT_CLIENT_START_ITEM_COOLDOWN, PKT_PLAY_SOUND,
        };

        let mut enc = test_encoder();
        enc.entity_flags_ext
            .insert(enc.player_entity_id, actor_flags_ext::BLOCKING);

        // 1. COOLDOWN("minecraft:shield", 100) -> ClientStartItemCooldown + SetActorData clearing BLOCKING
        let mut buf = Vec::new();
        jw::Cooldown {
            group: Identifier::new("minecraft", "shield"),
            duration_ticks: 100,
        }
        .encode(&mut buf);
        let cd_out = enc.on_java_packet(jc::COOLDOWN, &buf);
        assert_eq!(cd_out.to_bedrock.len(), 2);
        assert_eq!(cd_out.to_bedrock[0].id, PKT_CLIENT_START_ITEM_COOLDOWN);
        let mut cr = BedrockReader::new(&cd_out.to_bedrock[0].body);
        assert_eq!(cr.read_string(64).unwrap(), "shield");
        assert_eq!(cr.read_var_i32().unwrap(), 100);

        assert_eq!(cd_out.to_bedrock[1].id, PKT_SET_ACTOR_DATA);
        let meta = crate::proto::entities::decode_set_actor_data_v2225(&cd_out.to_bedrock[1].body)
            .unwrap();
        let ext_val = meta
            .metadata
            .iter()
            .find(|(k, _)| *k == actor_data_key::FLAGS_EXTENDED)
            .map(|(_, v)| v.clone());
        assert_eq!(ext_val, Some(ActorDataValue::Long(0)));
        assert_eq!(
            enc.entity_flags_ext.get(&enc.player_entity_id).copied(),
            Some(0)
        );

        // 2. ENTITY_EVENT 30 (shield break) plays random.break & clears BLOCKING on local player
        enc.entity_flags_ext
            .insert(enc.player_entity_id, actor_flags_ext::BLOCKING);
        buf.clear();
        enc.player_entity_id.encode(&mut buf);
        30u8.encode(&mut buf);
        let ev30 = enc.on_java_packet(jc::ENTITY_EVENT, &buf);
        assert_eq!(ev30.to_bedrock[0].id, PKT_PLAY_SOUND);
        assert_eq!(ev30.to_bedrock[1].id, PKT_SET_ACTOR_DATA);
        assert_eq!(
            enc.entity_flags_ext.get(&enc.player_entity_id).copied(),
            Some(0)
        );

        // 3. Complete 2225 ActorEvent mappings
        for (java_ev, expected_bedrock_ev) in [
            (2u8, tables::actor_event::KINETIC_DAMAGE_DEALT),
            (9, tables::actor_event::FEED),
            (17, tables::actor_event::FIREWORKS_EXPLODE),
            (18, tables::actor_event::LOVE_HEARTS),
            (35, tables::actor_event::TALISMAN_ACTIVATE),
            (56, tables::actor_event::WETNESS_STOP),
        ] {
            buf.clear();
            77i32.encode(&mut buf);
            java_ev.encode(&mut buf);
            let out = enc.on_java_packet(jc::ENTITY_EVENT, &buf);
            assert_eq!(out.to_bedrock.len(), 1, "event {java_ev}");
            assert_eq!(out.to_bedrock[0].id, PKT_ACTOR_EVENT);
            let mut r = BedrockReader::new(&out.to_bedrock[0].body);
            assert_eq!(r.read_var_u64().unwrap(), 77);
            assert_eq!(r.read_u8().unwrap(), expected_bedrock_ev, "event {java_ev}");
        }

        // 4. Creeper swell transition emits PRIME_CREEPER (32) once
        buf.clear();
        jw::AddEntity {
            id: 88,
            uuid: Uuid::new_v4(),
            entity_type: enc.creeper_entity_type_id,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            movement: Vec3::new(0.0, 0.0, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        }
        .encode(&mut buf);
        let _ = enc.on_java_packet(jc::ADD_ENTITY, &buf);

        buf.clear();
        jw::SetEntityData {
            id: 88,
            items: vec![mc_protocol::metadata::EntityDataItem::new(
                16,
                EntityDataValue::Int(1),
            )],
        }
        .encode(&mut buf);
        let prime_out = enc.on_java_packet(jc::SET_ENTITY_DATA, &buf);
        let prime_pkt = prime_out
            .to_bedrock
            .iter()
            .find(|p| p.id == PKT_ACTOR_EVENT)
            .expect("PRIME_CREEPER ActorEvent");
        let mut pr = BedrockReader::new(&prime_pkt.body);
        assert_eq!(pr.read_var_u64().unwrap(), 88);
        assert_eq!(pr.read_u8().unwrap(), tables::actor_event::PRIME_CREEPER);
    }

    #[test]
    fn item_frame_cache_spawn_update_lookup_and_remove() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::{PKT_ADD_ACTOR, PKT_BLOCK_ENTITY_DATA, PKT_REMOVE_ACTOR};

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();
        let expected_pos = BedrockBlockPos::new(10, 65, -4);

        // 1. ADD_ENTITY for glow_item_frame -> UpdateBlock + BlockActorData (never AddActor)
        let mut buf = Vec::new();
        jw::AddEntity {
            id: 301,
            uuid: Uuid::new_v4(),
            entity_type: enc.glow_item_frame_entity_type_id,
            x: 10.5,
            y: 65.5,
            z: -3.5,
            movement: Vec3::new(0.0, 0.0, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 3, // South
        }
        .encode(&mut buf);
        let add_out = enc.on_java_packet(jc::ADD_ENTITY, &buf);
        assert!(add_out.to_bedrock.iter().all(|p| p.id != PKT_ADD_ACTOR));
        assert_eq!(add_out.to_bedrock.len(), 2);
        assert_eq!(add_out.to_bedrock[0].id, PKT_UPDATE_BLOCK);
        assert_eq!(add_out.to_bedrock[1].id, PKT_BLOCK_ENTITY_DATA);
        assert_eq!(enc.item_frame_at(expected_pos), Some(301));

        let (be_pos, be_nbt) = enc
            .codec
            .decode_block_entity_data(&add_out.to_bedrock[1].body)
            .unwrap();
        assert_eq!(be_pos, expected_pos);
        assert_eq!(be_nbt.get_str("id"), Some("GlowItemFrame"));
        assert_eq!(be_nbt.get("ItemRotation"), Some(&Tag::Float(0.0)));

        // 2. SET_ENTITY_DATA updating item & rotation -> re-emits BlockActorData
        buf.clear();
        jw::SetEntityData {
            id: 301,
            items: vec![
                mc_protocol::metadata::EntityDataItem::new(
                    9,
                    EntityDataValue::ItemStack(Slot(Some(ItemStack {
                        item: Item::from_name("minecraft:diamond").unwrap(),
                        count: 1,
                        patch: DataComponentPatch::EMPTY,
                    }))),
                ),
                mc_protocol::metadata::EntityDataItem::new(10, EntityDataValue::Int(2)),
            ],
        }
        .encode(&mut buf);
        let upd_out = enc.on_java_packet(jc::SET_ENTITY_DATA, &buf);
        assert_eq!(upd_out.to_bedrock.len(), 1);
        assert_eq!(upd_out.to_bedrock[0].id, PKT_BLOCK_ENTITY_DATA);
        let (_, upd_nbt) = enc
            .codec
            .decode_block_entity_data(&upd_out.to_bedrock[0].body)
            .unwrap();
        assert_eq!(upd_nbt.get("ItemRotation"), Some(&Tag::Float(90.0)));
        let item_c = upd_nbt.get_compound("Item").expect("framed Item compound");
        assert_eq!(item_c.get_str("Name"), Some("minecraft:diamond"));

        // 3. REMOVE_ENTITIES clears frame cache & emits UpdateBlock(air)
        buf.clear();
        jw::RemoveEntities {
            entity_ids: vec![301],
        }
        .encode(&mut buf);
        let rem_out = enc.on_java_packet(jc::REMOVE_ENTITIES, &buf);
        assert!(rem_out.to_bedrock.iter().all(|p| p.id != PKT_REMOVE_ACTOR));
        assert_eq!(rem_out.to_bedrock.len(), 1);
        assert_eq!(rem_out.to_bedrock[0].id, PKT_UPDATE_BLOCK);
        let mut ur = BedrockReader::new(&rem_out.to_bedrock[0].body);
        assert_eq!(ur.read_s_block_pos().unwrap(), expected_pos);
        assert_eq!(ur.read_var_u32().unwrap(), maps.air_runtime_id);
        assert_eq!(enc.item_frame_at(expected_pos), None);
    }

    #[test]
    fn text_display_projects_to_invisible_zero_hitbox_hologram() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::PKT_ADD_ACTOR;

        let mut enc = test_encoder();
        let mut buf = Vec::new();
        jw::AddEntity {
            id: 401,
            uuid: Uuid::new_v4(),
            entity_type: enc.text_display_entity_type_id,
            x: 0.0,
            y: 70.0,
            z: 0.0,
            movement: Vec3::new(0.0, 0.0, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        }
        .encode(&mut buf);
        let add_out = enc.on_java_packet(jc::ADD_ENTITY, &buf);
        assert_eq!(add_out.to_bedrock.len(), 2);
        assert_eq!(add_out.to_bedrock[0].id, PKT_ADD_ACTOR);
        let mut ar = BedrockReader::new(&add_out.to_bedrock[0].body);
        let _uid = ar.read_var_i64().unwrap();
        let _rid = ar.read_var_u64().unwrap();
        assert_eq!(ar.read_string(128).unwrap(), "minecraft:armor_stand");

        assert_eq!(add_out.to_bedrock[1].id, PKT_SET_ACTOR_DATA);
        let init_meta =
            crate::proto::entities::decode_set_actor_data_v2225(&add_out.to_bedrock[1].body)
                .unwrap();
        let find_key = |m: &SetActorDataPacket, key: u32| {
            m.metadata.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone())
        };
        let Some(ActorDataValue::Long(f)) = find_key(&init_meta, actor_data_key::FLAGS) else {
            panic!("missing FLAGS");
        };
        assert_ne!((f as u64) & actor_flags::INVISIBLE, 0);
        assert_eq!((f as u64) & actor_flags::HAS_GRAVITY, 0);
        assert_eq!((f as u64) & actor_flags::HAS_COLLISION, 0);
        assert_eq!(
            find_key(&init_meta, tables::DATA_KEY_WIDTH),
            Some(ActorDataValue::Float(0.0))
        );
        assert_eq!(
            find_key(&init_meta, tables::DATA_KEY_HEIGHT),
            Some(ActorDataValue::Float(0.0))
        );
        assert_eq!(
            find_key(&init_meta, tables::DATA_KEY_ALWAYS_SHOW_NAMETAG),
            Some(ActorDataValue::Byte(1))
        );

        // Update TextDisplay text (index 23) -> updates NAMETAG while keeping invisible
        buf.clear();
        jw::SetEntityData {
            id: 401,
            items: vec![
                mc_protocol::metadata::EntityDataItem::new(0, EntityDataValue::Byte(0)),
                mc_protocol::metadata::EntityDataItem::new(
                    23,
                    EntityDataValue::Component(Box::new(Text::literal("Spawn Hub"))),
                ),
            ],
        }
        .encode(&mut buf);
        let txt_out = enc.on_java_packet(jc::SET_ENTITY_DATA, &buf);
        assert_eq!(txt_out.to_bedrock[0].id, PKT_SET_ACTOR_DATA);
        let txt_meta =
            crate::proto::entities::decode_set_actor_data_v2225(&txt_out.to_bedrock[0].body)
                .unwrap();
        assert_eq!(
            find_key(&txt_meta, actor_data_key::NAMETAG),
            Some(ActorDataValue::String("Spawn Hub".to_string()))
        );
        assert_eq!(
            find_key(&txt_meta, tables::DATA_KEY_ALWAYS_SHOW_NAMETAG),
            Some(ActorDataValue::Byte(1))
        );
        let Some(ActorDataValue::Long(f2)) = find_key(&txt_meta, actor_data_key::FLAGS) else {
            panic!("missing FLAGS on text update");
        };
        assert_ne!((f2 as u64) & actor_flags::INVISIBLE, 0);
    }

    #[test]
    fn multi_seat_happy_ghast_passengers_emit_and_reset_seat_metadata() {
        use crate::proto::packets::PKT_SET_ENTITY_LINK;

        let mut enc = test_encoder();
        let ghast_type =
            mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:happy_ghast")
                .expect("happy_ghast entity_type");

        let mut buf = Vec::new();
        jw::AddEntity {
            id: 500,
            uuid: Uuid::new_v4(),
            entity_type: ghast_type,
            x: 0.0,
            y: 80.0,
            z: 0.0,
            movement: Vec3::new(0.0, 0.0, 0.0),
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        }
        .encode(&mut buf);
        let _ = enc.on_java_packet(jc::ADD_ENTITY, &buf);

        buf.clear();
        jw::SetPassengers {
            vehicle: 500,
            passengers: vec![10, 11, 12, 13],
        }
        .encode(&mut buf);
        let mount_out = enc.on_java_packet(jc::SET_PASSENGERS, &buf);
        // 4 passengers * (SetActorData + SetEntityLink) = 8 packets
        assert_eq!(mount_out.to_bedrock.len(), 8);
        let expected_offsets = [
            Vec3f::new(0.0, 3.8, 1.7),
            Vec3f::new(-1.7, 3.8, 0.0),
            Vec3f::new(0.0, 3.8, -1.7),
            Vec3f::new(1.7, 3.8, 0.0),
        ];
        for (idx, expected_off) in expected_offsets.iter().enumerate() {
            let meta_pkt = &mount_out.to_bedrock[idx * 2];
            let link_pkt = &mount_out.to_bedrock[idx * 2 + 1];
            assert_eq!(meta_pkt.id, PKT_SET_ACTOR_DATA);
            assert_eq!(link_pkt.id, PKT_SET_ENTITY_LINK);
            let decoded =
                crate::proto::entities::decode_set_actor_data_v2225(&meta_pkt.body).unwrap();
            assert_eq!(decoded.runtime_id, (10 + idx) as u64);
            let seat_off = decoded
                .metadata
                .iter()
                .find(|(k, _)| *k == tables::DATA_KEY_SEAT_OFFSET)
                .map(|(_, v)| v.clone());
            assert_eq!(seat_off, Some(ActorDataValue::Vec3f(*expected_off)));
        }

        // Dismount all -> resets seat offset to ZERO and unlinks
        buf.clear();
        jw::SetPassengers {
            vehicle: 500,
            passengers: Vec::new(),
        }
        .encode(&mut buf);
        let dismount_out = enc.on_java_packet(jc::SET_PASSENGERS, &buf);
        assert_eq!(dismount_out.to_bedrock.len(), 8);
        let first_reset =
            crate::proto::entities::decode_set_actor_data_v2225(&dismount_out.to_bedrock[0].body)
                .unwrap();
        let reset_off = first_reset
            .metadata
            .iter()
            .find(|(k, _)| *k == tables::DATA_KEY_SEAT_OFFSET)
            .map(|(_, v)| v.clone());
        assert_eq!(reset_off, Some(ActorDataValue::Vec3f(Vec3f::ZERO)));
    }

    #[test]
    fn cross_chunk_double_chest_workstation_nbt_and_merchant_offers() {
        use crate::proto::packets::{
            decode_update_trade_display_and_nbt, PKT_BLOCK_ENTITY_DATA, PKT_CONTAINER_SET_DATA,
            PKT_UPDATE_TRADE,
        };
        use mc_data::block::Block;
        use mc_protocol::item::{ItemCost, MerchantOffer, MerchantOffers as ProtoMerchantOffers};

        let mut enc = test_encoder();
        let maps = BedrockMappings::global();

        // 1. Cross-chunk double chest: half A at (15, 64, 0) [chunk 0], half B at (16, 64, 0) [chunk 1]
        let chest_block = Block::from_name("minecraft:chest").expect("chest block");
        let left_north = (0..BlockState::count() as u16)
            .map(BlockState)
            .find(|s| {
                s.block() == chest_block
                    && s.property("facing") == Some("north")
                    && s.property("type") == Some("left")
            })
            .expect("chest[facing=north,type=left]");
        let right_north = (0..BlockState::count() as u16)
            .map(BlockState)
            .find(|s| {
                s.block() == chest_block
                    && s.property("facing") == Some("north")
                    && s.property("type") == Some("right")
            })
            .expect("chest[facing=north,type=right]");

        let mut buf = Vec::new();
        jw::BlockUpdate {
            pos: BlockPos::new(15, 64, 0),
            state: left_north,
        }
        .encode(&mut buf);
        let out_a = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
        let bes_a: Vec<_> = out_a
            .to_bedrock
            .iter()
            .filter(|p| p.id == PKT_BLOCK_ENTITY_DATA)
            .collect();
        assert_eq!(bes_a.len(), 1);
        assert!(enc
            .pending_half_chests
            .contains_key(&BedrockBlockPos::new(16, 64, 0)));

        buf.clear();
        jw::BlockUpdate {
            pos: BlockPos::new(16, 64, 0),
            state: right_north,
        }
        .encode(&mut buf);
        let out_b = enc.on_java_packet(jc::BLOCK_UPDATE, &buf);
        let bes_b: Vec<_> = out_b
            .to_bedrock
            .iter()
            .filter(|p| p.id == PKT_BLOCK_ENTITY_DATA)
            .collect();
        assert_eq!(
            bes_b.len(),
            2,
            "second cross-chunk half must emit BlockActorData for BOTH halves"
        );
        let (p0, n0) = enc.codec.decode_block_entity_data(&bes_b[0].body).unwrap();
        let (p1, n1) = enc.codec.decode_block_entity_data(&bes_b[1].body).unwrap();
        assert_eq!(p0, BedrockBlockPos::new(16, 64, 0));
        assert_eq!(n0.get("pairx"), Some(&Tag::Int(15)));
        assert_eq!(n0.get("pairlead"), Some(&Tag::Byte(1)));
        assert_eq!(p1, BedrockBlockPos::new(15, 64, 0));
        assert_eq!(n1.get("pairx"), Some(&Tag::Int(16)));
        assert_eq!(n1.get("pairlead"), Some(&Tag::Byte(0)));

        // 2. Beacon BlockEntityData + ContainerSetData
        let beacon_be_id =
            mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:beacon")
                .unwrap_or(14);
        let mut beacon_java = Compound::new();
        beacon_java.insert("Levels", Tag::Int(4));
        beacon_java.insert(
            "primary_effect",
            Tag::String("minecraft:speed".to_string()),
        );
        beacon_java.insert(
            "secondary_effect",
            Tag::String("minecraft:regeneration".to_string()),
        );
        let beacon_nbt = convert_java_block_entity_nbt(
            BedrockBlockPos::new(0, 64, 0),
            beacon_be_id,
            &beacon_java,
            maps,
        );
        let speed_jid = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:speed")
            .unwrap_or(0);
        let regen_jid =
            mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:regeneration")
                .unwrap_or(9);
        let expected_speed = java_mob_effect_id_to_bedrock(speed_jid, maps);
        let expected_regen = java_mob_effect_id_to_bedrock(regen_jid, maps);
        assert_eq!(beacon_nbt.get_str("id"), Some("Beacon"));
        assert_eq!(beacon_nbt.get("Levels"), Some(&Tag::Int(4)));
        assert_eq!(beacon_nbt.get("primary"), Some(&Tag::Int(expected_speed)));
        assert_eq!(beacon_nbt.get("secondary"), Some(&Tag::Int(expected_regen)));
        if maps.loaded_from_archive {
            assert_eq!(expected_speed, 1);
            assert_eq!(expected_regen, 10);
        }

        let beacon_pos = BedrockBlockPos::new(2, 65, 2);
        let _ = enc.encode_open_container_override(5, 13, beacon_pos, -1, 1, 10);
        for (prop, val) in [(0i16, 4i16), (1, (speed_jid + 1) as i16)] {
            buf.clear();
            VarInt(5).encode(&mut buf);
            prop.encode(&mut buf);
            val.encode(&mut buf);
            let out = enc.on_java_packet(jc::CONTAINER_SET_DATA, &buf);
            assert_eq!(out.to_bedrock[0].id, PKT_BLOCK_ENTITY_DATA);
            let (bp, bn) = enc
                .codec
                .decode_block_entity_data(&out.to_bedrock[0].body)
                .unwrap();
            assert_eq!(bp, beacon_pos);
            assert_eq!(bn.get("Levels"), Some(&Tag::Int(4)));
            if prop == 1 {
                assert_eq!(bn.get("primary"), Some(&Tag::Int(expected_speed)));
            }
        }

        // 3. Crafter BlockEntityData + ContainerSetData bitmask
        let crafter_be_id =
            mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:crafter")
                .unwrap_or(42);
        let mut crafter_java = Compound::new();
        crafter_java.insert("disabled_slots", Tag::IntArray(vec![0, 4, 8]));
        let crafter_nbt = convert_java_block_entity_nbt(
            BedrockBlockPos::new(3, 64, 3),
            crafter_be_id,
            &crafter_java,
            maps,
        );
        assert_eq!(crafter_nbt.get_str("id"), Some("Crafter"));
        assert_eq!(
            crafter_nbt.get("disabled_slots"),
            Some(&Tag::Short((1 << 0) | (1 << 4) | (1 << 8)))
        );

        let crafter_pos = BedrockBlockPos::new(3, 64, 3);
        let _ = enc.encode_open_container_override(6, 36, crafter_pos, -1, 9, 7);
        buf.clear();
        VarInt(6).encode(&mut buf);
        2i16.encode(&mut buf); // slot 2 disabled
        1i16.encode(&mut buf);
        let c_out = enc.on_java_packet(jc::CONTAINER_SET_DATA, &buf);
        assert_eq!(c_out.to_bedrock.len(), 2);
        assert_eq!(c_out.to_bedrock[0].id, PKT_BLOCK_ENTITY_DATA);
        assert_eq!(c_out.to_bedrock[1].id, PKT_CONTAINER_SET_DATA);
        let (_, cn) = enc
            .codec
            .decode_block_entity_data(&c_out.to_bedrock[0].body)
            .unwrap();
        assert_eq!(cn.get("disabled_slots"), Some(&Tag::Short(1 << 2)));

        // 4. Lectern BlockEntityData with written book
        let lectern_be_id =
            mc_data::registry::protocol_id("minecraft:block_entity_type", "minecraft:lectern")
                .unwrap_or(28);
        let mut wc = Compound::new();
        let mut title_c = Compound::new();
        title_c.insert("raw", Tag::String("LoreBook".into()));
        wc.insert("title", Tag::Compound(title_c));
        wc.insert("author", Tag::String("Librarian".into()));
        let mut p0 = Compound::new();
        p0.insert("raw", Tag::String("Chapter 1".into()));
        wc.insert("pages", Tag::List(List(vec![Tag::Compound(p0)])));
        let mut comps = Compound::new();
        comps.insert("minecraft:written_book_content", Tag::Compound(wc));
        let mut book_c = Compound::new();
        book_c.insert("id", Tag::String("minecraft:written_book".into()));
        book_c.insert("count", Tag::Int(1));
        book_c.insert("components", Tag::Compound(comps));
        let mut lectern_java = Compound::new();
        lectern_java.insert("Book", Tag::Compound(book_c));
        lectern_java.insert("Page", Tag::Int(0));
        let lnbt = convert_java_block_entity_nbt(
            BedrockBlockPos::new(4, 64, 4),
            lectern_be_id,
            &lectern_java,
            maps,
        );
        assert_eq!(lnbt.get_str("id"), Some("Lectern"));
        assert_eq!(lnbt.get("hasBook"), Some(&Tag::Byte(1)));
        assert_eq!(lnbt.get("page"), Some(&Tag::Int(0)));
        assert_eq!(lnbt.get("totalPages"), Some(&Tag::Int(1)));
        let bbook = lnbt.get_compound("book").expect("Lectern book compound");
        assert_eq!(bbook.get_str("Name"), Some("minecraft:written_book"));
        let btag = bbook.get_compound("tag").expect("Lectern book tag");
        assert_eq!(btag.get_str("title"), Some("LoreBook"));
        assert_eq!(btag.get_str("author"), Some("Librarian"));
        let Some(Tag::List(bpages)) = btag.get("pages") else {
            panic!("Lectern pages missing");
        };
        let Tag::Compound(bp0) = &bpages.0[0] else {
            panic!("Lectern page 0 compound");
        };
        assert_eq!(bp0.get_str("text"), Some("Chapter 1"));
        assert_eq!(bp0.get_str("photoname"), Some(""));

        // 5. MerchantOffers preserves enchanted result metadata & demandBasedPrices = true
        let mut sell_patch = DataComponentPatch::EMPTY;
        let sharp_id = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness")
            .map(i32::from)
            .unwrap_or(0);
        sell_patch.set(
            item_comp::STORED_ENCHANTMENTS,
            DataComponent::Enchantments(vec![(sharp_id, 5)]),
        );
        let offer = MerchantOffer {
            base_cost_a: ItemCost::new(Item::from_name("minecraft:emerald").unwrap(), 18),
            cost_b: Some(ItemCost::new(Item::from_name("minecraft:book").unwrap(), 1)),
            result: ItemStack {
                item: Item::from_name("minecraft:enchanted_book").unwrap(),
                count: 1,
                patch: sell_patch,
            },
            uses: 2,
            max_uses: 12,
            reward_exp: true,
            special_price_diff: 0,
            demand: 4,
            price_multiplier: 0.2,
            xp: 10,
        };
        buf.clear();
        jw::MerchantOffers {
            container_id: 7,
            offers: ProtoMerchantOffers(vec![offer]),
            villager_level: 3,
            villager_xp: 120,
            show_progress: true,
            can_restock: true,
        }
        .encode(&mut buf);
        let trade_out = enc.on_java_packet(jc::MERCHANT_OFFERS, &buf);
        assert_eq!(trade_out.to_bedrock.len(), 1);
        assert_eq!(trade_out.to_bedrock[0].id, PKT_UPDATE_TRADE);
        let (_, _, offers_nbt) =
            decode_update_trade_display_and_nbt(&trade_out.to_bedrock[0].body).unwrap();
        let Some(Tag::List(recs)) = offers_nbt.get("Recipes") else {
            panic!("missing Recipes");
        };
        let Tag::Compound(rec0) = &recs.0[0] else {
            panic!("recipe 0 compound");
        };
        let sell_c = rec0.get_compound("sell").expect("sell compound");
        let sell_tag = sell_c.get_compound("tag").expect("sell item tag");
        assert!(
            sell_tag.get("ench").is_some(),
            "merchant trade sell item must preserve enchantments"
        );
        assert_eq!(rec0.get("maxUses"), Some(&Tag::Int(12)));
        assert_eq!(rec0.get("uses"), Some(&Tag::Int(2)));
        assert_eq!(rec0.get("demand"), Some(&Tag::Int(4)));
    }

    #[test]
    fn mob_swing_emits_actor_event_start_attacking_and_player_emits_animate() {
        use crate::proto::io::BedrockReader;
        use crate::proto::packets::{PKT_ACTOR_EVENT, PKT_ANIMATE};
        let mut enc = test_encoder();
        enc.player_entity_id = 1;
        // Spawn a zombie (entity_id = 42, non-player) and a remote player (entity_id = 77).
        let zombie_type = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:zombie")
            .unwrap_or(140);
        let mut buf = Vec::new();
        jw::AddEntity {
            id: 42,
            uuid: Uuid::from_u128(42),
            entity_type: zombie_type,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            movement: Vec3::ZERO,
            x_rot: mc_protocol::Angle(0),
            y_rot: mc_protocol::Angle(0),
            y_head_rot: mc_protocol::Angle(0),
            data: 0,
        }
        .encode(&mut buf);
        let _ = enc.on_java_packet(jc::ADD_ENTITY, &buf);

        buf.clear();
        jw::AddEntity {
            id: 77,
            uuid: Uuid::from_u128(77),
            entity_type: enc.player_entity_type_id,
            x: 2.0,
            y: 64.0,
            z: 0.0,
            movement: Vec3::ZERO,
            x_rot: mc_protocol::Angle(0),
            y_rot: mc_protocol::Angle(0),
            y_head_rot: mc_protocol::Angle(0),
            data: 0,
        }
        .encode(&mut buf);
        let _ = enc.on_java_packet(jc::ADD_ENTITY, &buf);

        // Zombie swing via SwingAnimation -> ActorEvent(START_ATTACKING = 4).
        buf.clear();
        jw::SwingAnimation {
            entity_id: 42,
            hand: 0,
            animation: 1,
            duration: 6,
        }
        .encode(&mut buf);
        let z_swing = enc.on_java_packet(jc::SWING_ANIMATION, &buf);
        assert_eq!(z_swing.to_bedrock.len(), 1);
        assert_eq!(z_swing.to_bedrock[0].id, PKT_ACTOR_EVENT);
        let mut rd = BedrockReader::new(&z_swing.to_bedrock[0].body);
        assert_eq!(rd.read_var_u64().unwrap(), 42);
        assert_eq!(rd.read_u8().unwrap(), tables::actor_event::START_ATTACKING);

        // Zombie swing via Animate(0) -> ActorEvent(START_ATTACKING = 4).
        buf.clear();
        jw::Animate { id: 42, action: 0 }.encode(&mut buf);
        let z_anim = enc.on_java_packet(jc::ANIMATE, &buf);
        assert_eq!(z_anim.to_bedrock.len(), 1);
        assert_eq!(z_anim.to_bedrock[0].id, PKT_ACTOR_EVENT);

        // Remote player swing -> Animate(1).
        buf.clear();
        jw::SwingAnimation {
            entity_id: 77,
            hand: 0,
            animation: 1,
            duration: 6,
        }
        .encode(&mut buf);
        let p_swing = enc.on_java_packet(jc::SWING_ANIMATION, &buf);
        assert_eq!(p_swing.to_bedrock.len(), 1);
        assert_eq!(p_swing.to_bedrock[0].id, PKT_ANIMATE);
    }

    #[test]
    fn set_time_empty_keepalive_preserves_synced_overworld_day_clock() {
        use crate::proto::io::BedrockReader;
        let mut enc = test_encoder();
        // Initial login SetTime: game_time=0 (fresh restart), overworld clock=18000 (midnight).
        let mut buf = Vec::new();
        jw::SetTime {
            game_time: 0,
            clocks: vec![jw::ClockUpdate {
                clock: 0,
                total_ticks: 18_000,
                partial_tick: 0.0,
                rate: 1.0,
            }],
        }
        .encode(&mut buf);
        let out1 = enc.on_java_packet(jc::SET_TIME, &buf);
        assert_eq!(out1.to_bedrock.len(), 1);
        assert_eq!(
            BedrockReader::new(&out1.to_bedrock[0].body)
                .read_var_i32()
                .unwrap(),
            18_000
        );

        // 20-tick periodic keepalive with empty clocks: must extrapolate to 18_020, NOT snap to 20!
        buf.clear();
        jw::SetTime {
            game_time: 20,
            clocks: Vec::new(),
        }
        .encode(&mut buf);
        let out2 = enc.on_java_packet(jc::SET_TIME, &buf);
        assert_eq!(out2.to_bedrock.len(), 1);
        assert_eq!(
            BedrockReader::new(&out2.to_bedrock[0].body)
                .read_var_i32()
                .unwrap(),
            18_020
        );
    }

    #[test]
    fn living_flags_using_item_sets_both_flag_bit_and_metadata_key_25() {
        use crate::proto::packets::decode_set_actor_data_v2225;
        let mut enc = test_encoder();
        enc.player_entity_id = 1;
        let mut buf = Vec::new();
        VarInt(1).encode(&mut buf);
        mc_protocol::metadata::encode_packed(
            &[mc_protocol::metadata::EntityDataItem::new(
                8,
                EntityDataValue::Byte(1),
            )],
            &mut buf,
        );
        let out = enc.on_java_packet(jc::SET_ENTITY_DATA, &buf);
        assert_eq!(out.to_bedrock.len(), 1);
        let decoded = decode_set_actor_data_v2225(&out.to_bedrock[0].body).unwrap();
        let flags = decoded
            .metadata
            .iter()
            .find_map(|(k, v)| match (*k, v) {
                (actor_data_key::FLAGS, &ActorDataValue::Long(f)) => Some(f as u64),
                _ => None,
            })
            .expect("FLAGS entry");
        assert_ne!(flags & actor_flags::USING_ITEM, 0);
        let using_byte = decoded
            .metadata
            .iter()
            .find_map(|(k, v)| match (*k, v) {
                (actor_data_key::USING_ITEM, &ActorDataValue::Byte(b)) => Some(b),
                _ => None,
            })
            .expect("USING_ITEM metadata key 25");
        assert_eq!(using_byte, 1);
    }

    #[test]
    fn sheep_sheared_uses_bit_31_and_baby_sets_bit_11_plus_freezing_and_item_nbt() {
        use crate::proto::packets::{decode_rider_jump, decode_set_actor_data_v2225, encode_rider_jump};
        use mc_data::item::Item;

        // 1. RiderJump codec roundtrip (0x14)
        let rj = encode_rider_jump(75);
        assert_eq!(rj.id, crate::proto::packets::PKT_RIDER_JUMP);
        assert_eq!(decode_rider_jump(&rj.body).unwrap(), 75);

        let mut enc = test_encoder();
        let sheep_type = enc.sheep_entity_type_id;

        // 2. Spawn sheep and apply sheared (bit 0x10) + color 14 (red) + ticks_frozen=70 (0.5)
        let mut add_buf = Vec::new();
        jw::AddEntity {
            id: 50,
            uuid: Uuid::from_u128(50),
            entity_type: sheep_type,
            x: 0.0,
            y: 64.0,
            z: 0.0,
            movement: mc_data::math::Vec3::ZERO,
            x_rot: Angle(0),
            y_rot: Angle(0),
            y_head_rot: Angle(0),
            data: 0,
        }
        .encode(&mut add_buf);
        let _ = enc.on_java_packet(jc::ADD_ENTITY, &add_buf);

        let mut meta_buf = Vec::new();
        VarInt(50).encode(&mut meta_buf);
        mc_protocol::metadata::encode_packed(
            &[
                mc_protocol::metadata::EntityDataItem::new(7, EntityDataValue::Int(70)),
                mc_protocol::metadata::EntityDataItem::new(16, EntityDataValue::Boolean(true)),
                mc_protocol::metadata::EntityDataItem::new(17, EntityDataValue::Byte(0x10 | 14)),
            ],
            &mut meta_buf,
        );
        let out = enc.on_java_packet(jc::SET_ENTITY_DATA, &meta_buf);
        assert_eq!(out.to_bedrock.len(), 1);
        let decoded = decode_set_actor_data_v2225(&out.to_bedrock[0].body).unwrap();
        let flags = decoded
            .metadata
            .iter()
            .find_map(|(k, v)| match (*k, v) {
                (actor_data_key::FLAGS, &ActorDataValue::Long(f)) => Some(f as u64),
                _ => None,
            })
            .expect("FLAGS entry");
        assert_ne!(flags & actor_flags::SHEARED, 0, "sheared must set bit 31");
        assert_ne!(flags & actor_flags::BABY, 0, "is_baby must set bit 11");

        let freeze = decoded
            .metadata
            .iter()
            .find_map(|(k, v)| match (*k, v) {
                (actor_data_key::FREEZING_EFFECT_STRENGTH, &ActorDataValue::Float(f)) => Some(f),
                _ => None,
            })
            .expect("FREEZING_EFFECT_STRENGTH key 120");
        assert!((freeze - 0.5).abs() < 1e-4);

        // Unshearing must clear bit 31 WITHOUT clearing BABY bit 11!
        meta_buf.clear();
        VarInt(50).encode(&mut meta_buf);
        mc_protocol::metadata::encode_packed(
            &[mc_protocol::metadata::EntityDataItem::new(
                17,
                EntityDataValue::Byte(14),
            )],
            &mut meta_buf,
        );
        let out2 = enc.on_java_packet(jc::SET_ENTITY_DATA, &meta_buf);
        let decoded2 = decode_set_actor_data_v2225(&out2.to_bedrock[0].body).unwrap();
        let flags2 = decoded2
            .metadata
            .iter()
            .find_map(|(k, v)| match (*k, v) {
                (actor_data_key::FLAGS, &ActorDataValue::Long(f)) => Some(f as u64),
                _ => None,
            })
            .expect("FLAGS entry");
        assert_eq!(flags2 & actor_flags::SHEARED, 0, "unsheared must clear bit 31");
        assert_ne!(flags2 & actor_flags::BABY, 0, "unshearing must preserve BABY bit 11");

        // 3. Unbreakable + EnchantmentGlintOverride item NBT parity
        let maps = BedrockMappings::global();
        let mut patch = DataComponentPatch::default();
        patch.set(item_comp::UNBREAKABLE, DataComponent::Unit);
        patch.set(item_comp::ENCHANTMENT_GLINT_OVERRIDE, DataComponent::Bool(true));
        let (_aux, nbt) = build_bedrock_item_nbt(
            Item::from_name("minecraft:diamond_sword").unwrap(),
            &patch,
            maps,
            None,
            0,
        );
        assert_eq!(nbt.get("Unbreakable"), Some(&Tag::Byte(1)));
        assert!(matches!(nbt.get("ench"), Some(Tag::List(l)) if l.0.is_empty()));
    }
}
