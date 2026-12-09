//! Declarative rolling `N` / `N-1` Bedrock protocol specifications (`ProtocolSpec`)
//! and `const`-constructible bidirectional wire ID maps (`EnumMap`).
//!
//! Adding a new rolling Bedrock protocol revision (for example `2259` or `2269`)
//! requires only a compact incremental `ProtocolSpec` constant using Rust
//! struct-update inheritance (`..SPEC_2225`) plus any shifted `EnumMap` tables.

use crate::proto::codec::{PROTOCOL_2225, PROTOCOL_2259, PROTOCOL_944};
use crate::proto::packets::{
    PKT_ACTOR_EVENT, PKT_BLOCK_ENTITY_DATA, PKT_CLIENTBOUND_CLOSE_FORM,
    PKT_CLIENTBOUND_MAP_ITEM_DATA, PKT_CLIENT_CAMERA_AIM_ASSIST,
    PKT_CLIENT_MOVEMENT_PREDICTION_SYNC, PKT_CLIENT_START_ITEM_COOLDOWN, PKT_CONTAINER_OPEN,
    PKT_EMOTE, PKT_INVENTORY_CONTENT, PKT_INVENTORY_SLOT, PKT_ITEM_REGISTRY,
    PKT_ITEM_STACK_REQUEST, PKT_ITEM_STACK_RESPONSE, PKT_LECTERN_UPDATE, PKT_LEVEL_CHUNK,
    PKT_LEVEL_EVENT, PKT_PLAYER_AUTH_INPUT, PKT_PLAYER_LIST, PKT_PLAYER_SKIN,
    PKT_POSITION_TRACKING_DB_CLIENT_REQUEST, PKT_POSITION_TRACKING_DB_SERVER_BROADCAST,
    PKT_START_GAME, PKT_SUB_CHUNK, PKT_TEXT, PKT_TRIM_DATA, PKT_UPDATE_BLOCK,
    PKT_UPDATE_PLAYER_GAME_TYPE, PKT_UPDATE_TRADE,
};

/// `const`-constructible bidirectional map between a canonical internal IR enum `K`
/// and a protocol-specific wire representation `W`.
#[derive(Debug, Clone, Copy)]
pub struct EnumMap<K: Copy + Eq + 'static, W: Copy + Eq + 'static>(pub &'static [(K, W)]);

impl<K: Copy + Eq + 'static, W: Copy + Eq + 'static> EnumMap<K, W> {
    /// Translate a canonical internal IR enum key into its wire ID for this protocol.
    #[inline]
    pub fn to_wire(&self, key: K) -> Option<W> {
        self.0.iter().find(|&&(k, _)| k == key).map(|&(_, w)| w)
    }

    /// Translate a protocol wire ID back into its canonical internal IR enum key.
    #[inline]
    pub fn from_wire(&self, wire: W) -> Option<K> {
        self.0.iter().find(|&&(_, w)| w == wire).map(|&(k, _)| k)
    }

    /// Return the underlying slice of `(canonical_key, wire_id)` entries.
    #[inline]
    pub const fn entries(&self) -> &'static [(K, W)] {
        self.0
    }

    /// Return the number of mapped entries.
    #[inline]
    pub const fn len(&self) -> usize {
        self.0.len()
    }

    /// Return `true` when the map has no entries.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Verify that the mapping is strictly bijective: zero duplicate canonical keys
    /// and zero duplicate wire IDs.
    pub fn validate_bijective(&self) -> Result<(), String> {
        for i in 0..self.0.len() {
            let (ki, wi) = self.0[i];
            for j in (i + 1)..self.0.len() {
                let (kj, wj) = self.0[j];
                if ki == kj {
                    return Err(format!(
                        "duplicate canonical key at entries {i} and {j}"
                    ));
                }
                if wi == wj {
                    return Err(format!(
                        "duplicate wire id at entries {i} and {j}"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Canonical internal IR for Bedrock `ActorEvent` (`0x1B`) ordinals at latest protocol `N = 2225`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalActorEvent {
    Hurt,
    Death,
    StartAttacking,
    StopAttacking,
    TamingFailed,
    TamingSucceeded,
    ShakeWetness,
    UseItem,
    EatGrass,
    LoveHearts,
    VillagerAngry,
    VillagerHappy,
    FireworksExplode,
    PrimeCreeper,
    Shake,
    Feed,
    BabyEat,
    InstantDeath,
    NotifyTrade,
    TalismanActivate,
    FinishedChargingItem,
    ActorGrowUp,
    DrinkMilk,
    WetnessStop,
    KineticDamageDealt,
    HurtWithoutReceivingDamage,
}

/// Canonical internal IR for Bedrock `ContainerEnumName` (`FullContainerName.ContainerID`)
/// variants (`AnvilInput = 0` .. `Dynamic = 63` at protocol `2225`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalContainerEnum {
    AnvilInput,
    AnvilMaterial,
    AnvilResult,
    SmithingTableInput,
    SmithingTableMaterial,
    SmithingTableResult,
    Armor,
    Container,
    BeaconPayment,
    BrewingInput,
    BrewingResult,
    BrewingFuel,
    HotbarAndInventory,
    CraftingInput,
    CraftingOutput,
    EnchantingInput,
    EnchantingMaterial,
    FurnaceFuel,
    FurnaceIngredient,
    FurnaceResult,
    HorseEquip,
    Hotbar,
    Inventory,
    ShulkerBox,
    TradeIngredient1,
    TradeIngredient2,
    TradeResult,
    Offhand,
    LoomInput,
    LoomDye,
    LoomMaterial,
    LoomResult,
    BlastFurnaceIngredient,
    SmokerIngredient,
    Trade2Ingredient1,
    Trade2Ingredient2,
    Trade2Result,
    GrindstoneInput,
    GrindstoneAdditional,
    GrindstoneResult,
    StonecutterInput,
    StonecutterResult,
    CartographyInput,
    CartographyAdditional,
    CartographyResult,
    Barrel,
    Cursor,
    CreatedOutput,
    SmithingTableTemplate,
    Crafter,
    Dynamic,
}

/// Canonical internal IR for Bedrock `LevelEvent` (`0x19`) event IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalLevelEvent {
    SoundClick,
    SoundAnvilBroken,
    SoundAnvilUsed,
    SoundAnvilLand,
    ParticlesDestroyBlock,
    StartRain,
    StartThunder,
    StopRain,
    StopThunder,
    StartBlockCracking,
    StopBlockCracking,
    UpdateBlockCracking,
}

/// Canonical internal IR for Bedrock gameplay & control packet IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalPacketId {
    Text,
    StartGame,
    UpdateBlock,
    LevelEvent,
    ActorEvent,
    ContainerOpen,
    InventoryContent,
    InventorySlot,
    BlockEntityData,
    LevelChunk,
    PlayerList,
    ClientBoundMapItemData,
    UpdateTrade,
    PlayerSkin,
    LecternUpdate,
    Emote,
    PlayerAuthInput,
    ItemStackRequest,
    ItemStackResponse,
    UpdatePlayerGameType,
    PositionTrackingDBServerBroadcast,
    PositionTrackingDBClientRequest,
    ItemRegistry,
    SubChunk,
    ClientStartItemCooldown,
    TrimData,
    ClientBoundCloseForm,
    ClientCameraAimAssist,
    ClientMovementPredictionSync,
}

/// Declarative per-revision Bedrock protocol capabilities and bidirectional wire ID tables.
#[derive(Debug, Clone, Copy)]
pub struct ProtocolSpec {
    pub protocol: i32,
    pub min_protocol: i32,
    pub max_protocol: i32,
    pub default_game_version: &'static str,
    pub mapping_archive_filename: &'static str,
    pub rewind_history_size: i32,
    pub signed_block_pos: bool,
    pub cereal_v2225_text: bool,
    pub cereal_v2225_player_list: bool,
    pub cereal_v2225_item_registry: bool,
    pub cereal_v2225_map_optional: bool,
    pub actor_event_fire_at_pos: bool,
    pub lectern_has_drop_book: bool,
    pub supports_container_dynamic_bundle: bool,
    /// `NetworkSettings (143)` carries a trailing `u8` `SCTPRecoveryProfile` (`2259+` / `1.26.70+`).
    pub network_settings_sctp_profile: bool,
    /// `Text (9)` category 2 (`Translation`/`Popup`/`JukeboxPopup`) carries a `queue: bool` after `parameters` (`2259+`).
    pub text_queue_flag: bool,
    /// `PlaySound (86)` carries trailing `Optional<f32> StartDelaySeconds` + `Optional<SoundAttachOptions>` (`2259+`).
    pub play_sound_attach_options: bool,
    /// `Transfer (85)` carries trailing `Optional<TransferUIOptions>` (`2259+`).
    pub transfer_ui_options: bool,
    pub actor_events: EnumMap<CanonicalActorEvent, u8>,
    pub container_enums: EnumMap<CanonicalContainerEnum, u8>,
    pub level_events: EnumMap<CanonicalLevelEvent, i32>,
    pub packet_ids: EnumMap<CanonicalPacketId, u32>,
}

impl ProtocolSpec {
    /// Resolve a negotiated client wire protocol number to its active [`ProtocolSpec`].
    pub fn for_protocol(proto: i32) -> Option<&'static ProtocolSpec> {
        SUPPORTED_SPECS
            .iter()
            .copied()
            .find(|spec| (spec.min_protocol..=spec.max_protocol).contains(&proto))
    }

    /// Return the latest supported rolling [`ProtocolSpec`] (`N = 2259`, Bedrock `1.26.70`).
    #[inline]
    pub const fn latest() -> &'static ProtocolSpec {
        &SPEC_2259
    }
}

const ACTOR_EVENTS_944: EnumMap<CanonicalActorEvent, u8> = EnumMap(&[
    (CanonicalActorEvent::Hurt, 2),
    (CanonicalActorEvent::Death, 3),
    (CanonicalActorEvent::StartAttacking, 4),
    (CanonicalActorEvent::StopAttacking, 5),
    (CanonicalActorEvent::TamingFailed, 6),
    (CanonicalActorEvent::TamingSucceeded, 7),
    (CanonicalActorEvent::ShakeWetness, 8),
    (CanonicalActorEvent::UseItem, 9),
    (CanonicalActorEvent::EatGrass, 10),
    (CanonicalActorEvent::LoveHearts, 21),
    (CanonicalActorEvent::VillagerAngry, 22),
    (CanonicalActorEvent::VillagerHappy, 23),
    (CanonicalActorEvent::FireworksExplode, 25),
    (CanonicalActorEvent::PrimeCreeper, 32),
    (CanonicalActorEvent::Shake, 39),
    (CanonicalActorEvent::Feed, 57),
    (CanonicalActorEvent::BabyEat, 60),
    (CanonicalActorEvent::InstantDeath, 61),
    (CanonicalActorEvent::NotifyTrade, 62),
    (CanonicalActorEvent::TalismanActivate, 65),
    (CanonicalActorEvent::FinishedChargingItem, 74),
    (CanonicalActorEvent::ActorGrowUp, 76),
    (CanonicalActorEvent::DrinkMilk, 78),
    (CanonicalActorEvent::WetnessStop, 79),
    (CanonicalActorEvent::KineticDamageDealt, 80),
]);

const ACTOR_EVENTS_2225: EnumMap<CanonicalActorEvent, u8> = EnumMap(&[
    (CanonicalActorEvent::Hurt, 2),
    (CanonicalActorEvent::Death, 3),
    (CanonicalActorEvent::StartAttacking, 4),
    (CanonicalActorEvent::StopAttacking, 5),
    (CanonicalActorEvent::TamingFailed, 6),
    (CanonicalActorEvent::TamingSucceeded, 7),
    (CanonicalActorEvent::ShakeWetness, 8),
    (CanonicalActorEvent::UseItem, 9),
    (CanonicalActorEvent::EatGrass, 10),
    (CanonicalActorEvent::LoveHearts, 21),
    (CanonicalActorEvent::VillagerAngry, 22),
    (CanonicalActorEvent::VillagerHappy, 23),
    (CanonicalActorEvent::FireworksExplode, 25),
    (CanonicalActorEvent::PrimeCreeper, 32),
    (CanonicalActorEvent::Shake, 39),
    (CanonicalActorEvent::Feed, 57),
    (CanonicalActorEvent::BabyEat, 60),
    (CanonicalActorEvent::InstantDeath, 61),
    (CanonicalActorEvent::NotifyTrade, 62),
    (CanonicalActorEvent::TalismanActivate, 65),
    (CanonicalActorEvent::FinishedChargingItem, 74),
    (CanonicalActorEvent::ActorGrowUp, 76),
    (CanonicalActorEvent::DrinkMilk, 78),
    (CanonicalActorEvent::WetnessStop, 79),
    (CanonicalActorEvent::KineticDamageDealt, 80),
    (CanonicalActorEvent::HurtWithoutReceivingDamage, 81),
]);

const CONTAINER_ENUMS_944: EnumMap<CanonicalContainerEnum, u8> = EnumMap(&[
    (CanonicalContainerEnum::AnvilInput, 0),
    (CanonicalContainerEnum::AnvilMaterial, 1),
    (CanonicalContainerEnum::AnvilResult, 2),
    (CanonicalContainerEnum::SmithingTableInput, 3),
    (CanonicalContainerEnum::SmithingTableMaterial, 4),
    (CanonicalContainerEnum::SmithingTableResult, 5),
    (CanonicalContainerEnum::Armor, 6),
    (CanonicalContainerEnum::Container, 7),
    (CanonicalContainerEnum::BeaconPayment, 8),
    (CanonicalContainerEnum::BrewingInput, 9),
    (CanonicalContainerEnum::BrewingResult, 10),
    (CanonicalContainerEnum::BrewingFuel, 11),
    (CanonicalContainerEnum::HotbarAndInventory, 12),
    (CanonicalContainerEnum::CraftingInput, 13),
    (CanonicalContainerEnum::CraftingOutput, 14),
    (CanonicalContainerEnum::EnchantingInput, 21),
    (CanonicalContainerEnum::EnchantingMaterial, 22),
    (CanonicalContainerEnum::FurnaceFuel, 23),
    (CanonicalContainerEnum::FurnaceIngredient, 24),
    (CanonicalContainerEnum::FurnaceResult, 25),
    (CanonicalContainerEnum::HorseEquip, 26),
    (CanonicalContainerEnum::Hotbar, 27),
    (CanonicalContainerEnum::Inventory, 28),
    (CanonicalContainerEnum::ShulkerBox, 29),
    (CanonicalContainerEnum::TradeIngredient1, 30),
    (CanonicalContainerEnum::TradeIngredient2, 31),
    (CanonicalContainerEnum::TradeResult, 32),
    (CanonicalContainerEnum::Offhand, 33),
    (CanonicalContainerEnum::LoomInput, 40),
    (CanonicalContainerEnum::LoomDye, 41),
    (CanonicalContainerEnum::LoomMaterial, 42),
    (CanonicalContainerEnum::LoomResult, 43),
    (CanonicalContainerEnum::BlastFurnaceIngredient, 44),
    (CanonicalContainerEnum::SmokerIngredient, 45),
    (CanonicalContainerEnum::Trade2Ingredient1, 46),
    (CanonicalContainerEnum::Trade2Ingredient2, 47),
    (CanonicalContainerEnum::Trade2Result, 48),
    (CanonicalContainerEnum::GrindstoneInput, 49),
    (CanonicalContainerEnum::GrindstoneAdditional, 50),
    (CanonicalContainerEnum::GrindstoneResult, 51),
    (CanonicalContainerEnum::StonecutterInput, 52),
    (CanonicalContainerEnum::StonecutterResult, 53),
    (CanonicalContainerEnum::CartographyInput, 54),
    (CanonicalContainerEnum::CartographyAdditional, 55),
    (CanonicalContainerEnum::CartographyResult, 56),
    (CanonicalContainerEnum::Barrel, 57),
    (CanonicalContainerEnum::Cursor, 58),
    (CanonicalContainerEnum::CreatedOutput, 59),
    (CanonicalContainerEnum::SmithingTableTemplate, 60),
    (CanonicalContainerEnum::Crafter, 61),
    (CanonicalContainerEnum::Dynamic, 62),
]);

const CONTAINER_ENUMS_2225: EnumMap<CanonicalContainerEnum, u8> = EnumMap(&[
    (CanonicalContainerEnum::AnvilInput, 0),
    (CanonicalContainerEnum::AnvilMaterial, 1),
    (CanonicalContainerEnum::AnvilResult, 2),
    (CanonicalContainerEnum::SmithingTableInput, 3),
    (CanonicalContainerEnum::SmithingTableMaterial, 4),
    (CanonicalContainerEnum::SmithingTableResult, 5),
    (CanonicalContainerEnum::Armor, 6),
    (CanonicalContainerEnum::Container, 7),
    (CanonicalContainerEnum::BeaconPayment, 8),
    (CanonicalContainerEnum::BrewingInput, 9),
    (CanonicalContainerEnum::BrewingResult, 10),
    (CanonicalContainerEnum::BrewingFuel, 11),
    (CanonicalContainerEnum::HotbarAndInventory, 12),
    (CanonicalContainerEnum::CraftingInput, 13),
    (CanonicalContainerEnum::CraftingOutput, 14),
    (CanonicalContainerEnum::EnchantingInput, 22),
    (CanonicalContainerEnum::EnchantingMaterial, 23),
    (CanonicalContainerEnum::FurnaceFuel, 24),
    (CanonicalContainerEnum::FurnaceIngredient, 25),
    (CanonicalContainerEnum::FurnaceResult, 26),
    (CanonicalContainerEnum::HorseEquip, 27),
    (CanonicalContainerEnum::Hotbar, 28),
    (CanonicalContainerEnum::Inventory, 29),
    (CanonicalContainerEnum::ShulkerBox, 30),
    (CanonicalContainerEnum::TradeIngredient1, 31),
    (CanonicalContainerEnum::TradeIngredient2, 32),
    (CanonicalContainerEnum::TradeResult, 33),
    (CanonicalContainerEnum::Offhand, 34),
    (CanonicalContainerEnum::LoomInput, 41),
    (CanonicalContainerEnum::LoomDye, 42),
    (CanonicalContainerEnum::LoomMaterial, 43),
    (CanonicalContainerEnum::LoomResult, 44),
    (CanonicalContainerEnum::BlastFurnaceIngredient, 45),
    (CanonicalContainerEnum::SmokerIngredient, 46),
    (CanonicalContainerEnum::Trade2Ingredient1, 47),
    (CanonicalContainerEnum::Trade2Ingredient2, 48),
    (CanonicalContainerEnum::Trade2Result, 49),
    (CanonicalContainerEnum::GrindstoneInput, 50),
    (CanonicalContainerEnum::GrindstoneAdditional, 51),
    (CanonicalContainerEnum::GrindstoneResult, 52),
    (CanonicalContainerEnum::StonecutterInput, 53),
    (CanonicalContainerEnum::StonecutterResult, 54),
    (CanonicalContainerEnum::CartographyInput, 55),
    (CanonicalContainerEnum::CartographyAdditional, 56),
    (CanonicalContainerEnum::CartographyResult, 57),
    (CanonicalContainerEnum::Barrel, 58),
    (CanonicalContainerEnum::Cursor, 59),
    (CanonicalContainerEnum::CreatedOutput, 60),
    (CanonicalContainerEnum::SmithingTableTemplate, 61),
    (CanonicalContainerEnum::Crafter, 62),
    (CanonicalContainerEnum::Dynamic, 63),
]);

const LEVEL_EVENTS_COMMON: EnumMap<CanonicalLevelEvent, i32> = EnumMap(&[
    (CanonicalLevelEvent::SoundClick, 1000),
    (CanonicalLevelEvent::SoundAnvilBroken, 1020),
    (CanonicalLevelEvent::SoundAnvilUsed, 1021),
    (CanonicalLevelEvent::SoundAnvilLand, 1022),
    (CanonicalLevelEvent::ParticlesDestroyBlock, 2001),
    (CanonicalLevelEvent::StartRain, 3001),
    (CanonicalLevelEvent::StartThunder, 3002),
    (CanonicalLevelEvent::StopRain, 3003),
    (CanonicalLevelEvent::StopThunder, 3004),
    (CanonicalLevelEvent::StartBlockCracking, 3600),
    (CanonicalLevelEvent::StopBlockCracking, 3601),
    (CanonicalLevelEvent::UpdateBlockCracking, 3602),
]);

const PACKET_IDS_COMMON: EnumMap<CanonicalPacketId, u32> = EnumMap(&[
    (CanonicalPacketId::Text, PKT_TEXT),
    (CanonicalPacketId::StartGame, PKT_START_GAME),
    (CanonicalPacketId::UpdateBlock, PKT_UPDATE_BLOCK),
    (CanonicalPacketId::LevelEvent, PKT_LEVEL_EVENT),
    (CanonicalPacketId::ActorEvent, PKT_ACTOR_EVENT),
    (CanonicalPacketId::ContainerOpen, PKT_CONTAINER_OPEN),
    (CanonicalPacketId::InventoryContent, PKT_INVENTORY_CONTENT),
    (CanonicalPacketId::InventorySlot, PKT_INVENTORY_SLOT),
    (CanonicalPacketId::BlockEntityData, PKT_BLOCK_ENTITY_DATA),
    (CanonicalPacketId::LevelChunk, PKT_LEVEL_CHUNK),
    (CanonicalPacketId::PlayerList, PKT_PLAYER_LIST),
    (
        CanonicalPacketId::ClientBoundMapItemData,
        PKT_CLIENTBOUND_MAP_ITEM_DATA,
    ),
    (CanonicalPacketId::UpdateTrade, PKT_UPDATE_TRADE),
    (CanonicalPacketId::PlayerSkin, PKT_PLAYER_SKIN),
    (CanonicalPacketId::LecternUpdate, PKT_LECTERN_UPDATE),
    (CanonicalPacketId::Emote, PKT_EMOTE),
    (CanonicalPacketId::PlayerAuthInput, PKT_PLAYER_AUTH_INPUT),
    (CanonicalPacketId::ItemStackRequest, PKT_ITEM_STACK_REQUEST),
    (CanonicalPacketId::ItemStackResponse, PKT_ITEM_STACK_RESPONSE),
    (
        CanonicalPacketId::UpdatePlayerGameType,
        PKT_UPDATE_PLAYER_GAME_TYPE,
    ),
    (
        CanonicalPacketId::PositionTrackingDBServerBroadcast,
        PKT_POSITION_TRACKING_DB_SERVER_BROADCAST,
    ),
    (
        CanonicalPacketId::PositionTrackingDBClientRequest,
        PKT_POSITION_TRACKING_DB_CLIENT_REQUEST,
    ),
    (CanonicalPacketId::ItemRegistry, PKT_ITEM_REGISTRY),
    (CanonicalPacketId::SubChunk, PKT_SUB_CHUNK),
    (
        CanonicalPacketId::ClientStartItemCooldown,
        PKT_CLIENT_START_ITEM_COOLDOWN,
    ),
    (CanonicalPacketId::TrimData, PKT_TRIM_DATA),
    (
        CanonicalPacketId::ClientBoundCloseForm,
        PKT_CLIENTBOUND_CLOSE_FORM,
    ),
    (
        CanonicalPacketId::ClientCameraAimAssist,
        PKT_CLIENT_CAMERA_AIM_ASSIST,
    ),
    (
        CanonicalPacketId::ClientMovementPredictionSync,
        PKT_CLIENT_MOVEMENT_PREDICTION_SYNC,
    ),
]);

/// Rolling `N-1` Bedrock protocol specification (`944`, Bedrock `26.10`, wire range `800..=1000`).
pub const SPEC_944: ProtocolSpec = ProtocolSpec {
    protocol: PROTOCOL_944,
    min_protocol: 800,
    max_protocol: 1000,
    default_game_version: "26.10",
    mapping_archive_filename: "mappings_944.bin.zlib",
    rewind_history_size: 40,
    signed_block_pos: false,
    cereal_v2225_text: false,
    cereal_v2225_player_list: false,
    cereal_v2225_item_registry: false,
    cereal_v2225_map_optional: false,
    actor_event_fire_at_pos: false,
    lectern_has_drop_book: true,
    supports_container_dynamic_bundle: true,
    network_settings_sctp_profile: false,
    text_queue_flag: false,
    play_sound_attach_options: false,
    transfer_ui_options: false,
    actor_events: ACTOR_EVENTS_944,
    container_enums: CONTAINER_ENUMS_944,
    level_events: LEVEL_EVENTS_COMMON,
    packet_ids: PACKET_IDS_COMMON,
};

/// Rolling `N-1` Bedrock protocol specification (`2225`, BDS `1.26.66.1`, wire range `2000..=2258`),
/// inheriting unchanged defaults and tables from [`SPEC_944`].
pub const SPEC_2225: ProtocolSpec = ProtocolSpec {
    protocol: PROTOCOL_2225,
    min_protocol: 2000,
    max_protocol: 2258,
    default_game_version: "1.26.66",
    mapping_archive_filename: "mappings_2225.bin.zlib",
    signed_block_pos: true,
    cereal_v2225_text: true,
    cereal_v2225_player_list: true,
    cereal_v2225_item_registry: true,
    cereal_v2225_map_optional: true,
    actor_event_fire_at_pos: true,
    lectern_has_drop_book: false,
    actor_events: ACTOR_EVENTS_2225,
    container_enums: CONTAINER_ENUMS_2225,
    ..SPEC_944
};

/// Rolling `N` Bedrock protocol specification (`2259`, Bedrock `1.26.70`, wire range `2259..=3000`),
/// inheriting all unchanged `2225` flags and tables via struct-update inheritance.
pub const SPEC_2259: ProtocolSpec = ProtocolSpec {
    protocol: PROTOCOL_2259,
    min_protocol: PROTOCOL_2259,
    max_protocol: 3000,
    default_game_version: "1.26.70",
    mapping_archive_filename: "mappings_2259.bin.zlib",
    network_settings_sctp_profile: true,
    text_queue_flag: true,
    play_sound_attach_options: true,
    transfer_ui_options: true,
    ..SPEC_2225
};

/// All supported rolling Bedrock protocol specifications ordered newest-first (`N`, `N-1`, ...).
pub const SUPPORTED_SPECS: &[&ProtocolSpec] = &[&SPEC_2259, &SPEC_2225, &SPEC_944];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_map_detects_duplicates_and_roundtrips() {
        let dup_key: EnumMap<u8, u8> = EnumMap(&[(1, 10), (1, 20)]);
        assert!(dup_key.validate_bijective().is_err());

        let dup_wire: EnumMap<u8, u8> = EnumMap(&[(1, 10), (2, 10)]);
        assert!(dup_wire.validate_bijective().is_err());

        let valid: EnumMap<u8, u8> = EnumMap(&[(1, 10), (2, 20)]);
        assert!(valid.validate_bijective().is_ok());
        assert_eq!(valid.to_wire(1), Some(10));
        assert_eq!(valid.from_wire(20), Some(2));
        assert_eq!(valid.to_wire(3), None);
        assert_eq!(valid.from_wire(30), None);
    }

    #[test]
    fn supported_specs_resolve_and_validate() {
        assert_eq!(ProtocolSpec::latest().protocol, PROTOCOL_2259);
        assert_eq!(
            ProtocolSpec::for_protocol(PROTOCOL_2259).map(|s| s.protocol),
            Some(PROTOCOL_2259)
        );
        assert_eq!(
            ProtocolSpec::for_protocol(PROTOCOL_2225).map(|s| s.protocol),
            Some(PROTOCOL_2225)
        );
        assert_eq!(
            ProtocolSpec::for_protocol(PROTOCOL_944).map(|s| s.protocol),
            Some(PROTOCOL_944)
        );
        assert!(ProtocolSpec::for_protocol(100).is_none());

        for spec in SUPPORTED_SPECS {
            assert!(spec.actor_events.validate_bijective().is_ok());
            assert!(spec.container_enums.validate_bijective().is_ok());
            assert!(spec.level_events.validate_bijective().is_ok());
            assert!(spec.packet_ids.validate_bijective().is_ok());
        }

        // Verify container enum shift between 944 and 2225.
        assert_eq!(
            SPEC_944.container_enums.to_wire(CanonicalContainerEnum::Cursor),
            Some(58)
        );
        assert_eq!(
            SPEC_2225
                .container_enums
                .to_wire(CanonicalContainerEnum::Cursor),
            Some(59)
        );
        assert_eq!(
            SPEC_2225
                .container_enums
                .to_wire(CanonicalContainerEnum::Dynamic),
            Some(63)
        );
    }
}
