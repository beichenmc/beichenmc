//! Protocol-neutral Bedrock session, inbound, and outbound event types.
//!
//! These types form the engine seam between the dedicated Tokio Bedrock
//! transport/codec tasks (RakNet / NetherNet) and the main server tick thread,
//! keeping the Java hot path zero-overhead while allowing divergent Bedrock
//! mechanics (`PlayerAuthInput`, `ItemStackRequest`, `ModalFormResponse`,
//! worldborder particles, movement corrections) to execute natively.

use bytes::Bytes;
use mc_protocol::item::ItemStack;

/// Metadata captured during a Bedrock login handshake.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BedrockSessionMeta {
    /// Xbox Live User ID (empty string in offline mode).
    pub xuid: String,
    /// Bedrock `DeviceOS` enum integer (1=Android, 2=iOS, 7=Win10, 11=PlayStation, 12=Switch, 13=Xbox, ...).
    pub device_os: i32,
    /// Bedrock `CurrentInputMode` (1=Mouse/KB, 2=Touch, 3=Gamepad, 4=MotionController).
    pub input_mode: i32,
    /// Negotiated Bedrock wire protocol version (e.g. 944+).
    pub bedrock_protocol: i32,
    /// Bedrock skin identifier from client data JWT.
    pub skin_id: String,
}

/// Wire protocol spoken by a connected client.
///
/// Checking `is_bedrock()` on the tick thread is a single enum tag test with
/// zero allocation or dynamic dispatch on the Java path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ClientProtocol {
    /// Native Java Edition 26.3 (protocol 777).
    #[default]
    Java777,
    /// Native Bedrock Edition over RakNet or NetherNet.
    Bedrock(BedrockSessionMeta),
}

impl ClientProtocol {
    #[inline]
    pub fn is_bedrock(&self) -> bool {
        matches!(self, Self::Bedrock(_))
    }

    #[inline]
    pub fn bedrock_meta(&self) -> Option<&BedrockSessionMeta> {
        match self {
            Self::Bedrock(meta) => Some(meta),
            Self::Java777 => None,
        }
    }
}

/// Decoded input flags from a Bedrock `PlayerAuthInput` packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BedrockInputFlags {
    pub sneaking: bool,
    pub sprinting: bool,
    pub jumping: bool,
    pub swimming: bool,
    pub gliding: bool,
    pub start_sneaking: bool,
    pub stop_sneaking: bool,
    pub start_sprinting: bool,
    pub stop_sprinting: bool,
    pub start_swimming: bool,
    pub stop_swimming: bool,
    pub start_gliding: bool,
    pub stop_gliding: bool,
    pub start_jumping: bool,
    pub start_break: bool,
    pub abort_break: bool,
    pub stop_break: bool,
    pub item_use: bool,
    pub item_interact: bool,
    pub horizontal_collision: bool,
    pub vertical_collision: bool,
}

/// Block-digging action attached to a Bedrock `PlayerAuthInput` packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BedrockBlockActionKind {
    StartBreak,
    AbortBreak,
    StopBreak,
    CrackBreak,
    PredictDestroyBlock,
    ContinueBreak,
}

/// One block action delivered inside `PlayerAuthInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockBlockAction {
    pub kind: BedrockBlockActionKind,
    pub pos: [i32; 3],
    pub face: i32,
}

/// Item-use / block-interact payload delivered inside `PlayerAuthInput`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BedrockItemUseAction {
    /// Bedrock `UseItem` action type (0=ClickBlock, 1=ClickAir, 2=DestroyBlock).
    pub action_type: u8,
    pub block_pos: [i32; 3],
    pub face: i32,
    pub hotbar_slot: i32,
    pub click_pos: [f32; 3],
    pub head_pos: [f32; 3],
}

/// Decoded `PlayerAuthInput` tick frame from a Bedrock client.
///
/// Note: `pos` is Bedrock's **eye-level** position (standing eye height `1.62`
/// above feet). The tick-thread handler converts this to Java feet-level
/// coordinates using the player's active pose eye height.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockAuthInputEvent {
    /// Bedrock eye-level position `[x, y, z]`.
    pub pos: [f32; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub head_yaw: f32,
    /// `[strafe, forward]` analog movement vector in `[-1.0, 1.0]`.
    pub move_vec: [f32; 2],
    pub flags: BedrockInputFlags,
    /// Client-reported per-tick velocity delta `[dx, dy, dz]`.
    pub delta: [f32; 3],
    /// Monotonic client simulation tick.
    pub tick: u64,
    /// Optional block break/abort/stop actions bundled in this input frame.
    pub block_actions: Vec<BedrockBlockAction>,
    /// Optional item-use / block-placement action bundled in this input frame.
    pub item_use: Option<BedrockItemUseAction>,
}

impl Default for BedrockAuthInputEvent {
    fn default() -> Self {
        Self {
            pos: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            head_yaw: 0.0,
            move_vec: [0.0; 2],
            flags: BedrockInputFlags::default(),
            delta: [0.0; 3],
            tick: 0,
            block_actions: Vec::new(),
            item_use: None,
        }
    }
}

/// Bedrock `ContainerEnumName` container identifiers used by `ItemStackRequest`
/// and `ItemStackResponse` (exact Bedrock `1.26.65` / protocol `2225` values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BedrockContainerId {
    AnvilInput = 0,
    AnvilMaterial = 1,
    AnvilResult = 2,
    SmithingTableInput = 3,
    SmithingTableMaterial = 4,
    SmithingTableResult = 5,
    Armor = 6,
    Container = 7,
    BeaconPayment = 8,
    BrewingInput = 9,
    BrewingResult = 10,
    BrewingFuel = 11,
    HotbarAndInventory = 12,
    CraftingInput = 13,
    CraftingOutput = 14,
    EnchantingInput = 22,
    EnchantingMaterial = 23,
    FurnaceFuel = 24,
    FurnaceIngredient = 25,
    FurnaceResult = 26,
    HorseEquip = 27,
    Hotbar = 28,
    Inventory = 29,
    ShulkerBox = 30,
    TradeIngredient1 = 31,
    TradeIngredient2 = 32,
    TradeResult = 33,
    Offhand = 34,
    LoomInput = 41,
    LoomDye = 42,
    LoomMaterial = 43,
    LoomResult = 44,
    BlastFurnaceIngredient = 45,
    SmokerIngredient = 46,
    Trade2Ingredient1 = 47,
    Trade2Ingredient2 = 48,
    Trade2Result = 49,
    GrindstoneInput = 50,
    GrindstoneAdditional = 51,
    GrindstoneResult = 52,
    StonecutterInput = 53,
    StonecutterResult = 54,
    CartographyInput = 55,
    CartographyAdditional = 56,
    CartographyResult = 57,
    Barrel = 58,
    Cursor = 59,
    CreatedOutput = 60,
    SmithingTableTemplate = 61,
    Crafter = 62,
    Dynamic = 63,
}

impl BedrockContainerId {
    /// Decode a Bedrock `FullContainerName.ContainerID` wire byte cleanly.
    pub const fn from_u8(id: u8) -> Option<Self> {
        Some(match id {
            0 => Self::AnvilInput,
            1 => Self::AnvilMaterial,
            2 => Self::AnvilResult,
            3 => Self::SmithingTableInput,
            4 => Self::SmithingTableMaterial,
            5 => Self::SmithingTableResult,
            6 => Self::Armor,
            7 => Self::Container,
            8 => Self::BeaconPayment,
            9 => Self::BrewingInput,
            10 => Self::BrewingResult,
            11 => Self::BrewingFuel,
            12 => Self::HotbarAndInventory,
            13 => Self::CraftingInput,
            14 => Self::CraftingOutput,
            22 => Self::EnchantingInput,
            23 => Self::EnchantingMaterial,
            24 => Self::FurnaceFuel,
            25 => Self::FurnaceIngredient,
            26 => Self::FurnaceResult,
            27 => Self::HorseEquip,
            28 => Self::Hotbar,
            29 => Self::Inventory,
            30 => Self::ShulkerBox,
            31 => Self::TradeIngredient1,
            32 => Self::TradeIngredient2,
            33 => Self::TradeResult,
            34 => Self::Offhand,
            41 => Self::LoomInput,
            42 => Self::LoomDye,
            43 => Self::LoomMaterial,
            44 => Self::LoomResult,
            45 => Self::BlastFurnaceIngredient,
            46 => Self::SmokerIngredient,
            47 => Self::Trade2Ingredient1,
            48 => Self::Trade2Ingredient2,
            49 => Self::Trade2Result,
            50 => Self::GrindstoneInput,
            51 => Self::GrindstoneAdditional,
            52 => Self::GrindstoneResult,
            53 => Self::StonecutterInput,
            54 => Self::StonecutterResult,
            55 => Self::CartographyInput,
            56 => Self::CartographyAdditional,
            57 => Self::CartographyResult,
            58 => Self::Barrel,
            59 => Self::Cursor,
            60 => Self::CreatedOutput,
            61 => Self::SmithingTableTemplate,
            62 => Self::Crafter,
            63 => Self::Dynamic,
            _ => return None,
        })
    }
}

/// Slot reference in a Bedrock `ItemStackRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockStackSlotInfo {
    pub container: BedrockContainerId,
    pub slot: u8,
    pub stack_network_id: i32,
    /// Optional dynamic container id (e.g. bundle) for 1.21.40+ wire frames.
    pub dynamic_container_id: Option<u32>,
}

/// One atomic action inside a Bedrock `ItemStackRequest`.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockStackAction {
    Take {
        count: u8,
        src: BedrockStackSlotInfo,
        dst: BedrockStackSlotInfo,
    },
    Place {
        count: u8,
        src: BedrockStackSlotInfo,
        dst: BedrockStackSlotInfo,
    },
    Swap {
        src: BedrockStackSlotInfo,
        dst: BedrockStackSlotInfo,
    },
    Drop {
        count: u8,
        src: BedrockStackSlotInfo,
        randomly: bool,
    },
    Destroy {
        count: u8,
        src: BedrockStackSlotInfo,
    },
    Consume {
        count: u8,
        src: BedrockStackSlotInfo,
    },
    CraftRecipe {
        recipe_network_id: u32,
        times_crafted: u8,
    },
    CraftRecipeAuto {
        recipe_network_id: u32,
        times_crafted: u8,
        resolved_output: Option<ItemStack>,
        required_ingredients: Vec<(mc_data::item::Item, i32)>,
    },
    /// Station-checked, tag-aware recipe-book autocraft (`ItemTag` ingredient groups + 2x2 vs 3x3 gate).
    CraftRecipeAutoTagged {
        recipe_network_id: u32,
        times_crafted: u8,
        requires_3x3: bool,
        resolved_output: Option<ItemStack>,
        required_ingredient_groups: Vec<(Vec<mc_data::item::Item>, i32)>,
    },
    CraftCreative {
        creative_item_network_id: u32,
        times_crafted: u8,
        /// Resolved Java `ItemStack` when the Bedrock codec mapped the creative item ID.
        resolved_item: Option<ItemStack>,
    },
    CraftResultsDeprecated {
        results: Vec<ItemStack>,
        times_crafted: u8,
    },
    /// `CreateStackRequestAction` (ID 8): selects/acknowledges a staged result slot.
    Create {
        results_slot: u8,
    },
    /// `CraftRecipeOptionalStackRequestAction` (ID 15): Anvil rename/repair & Cartography craft.
    CraftRecipeOptional {
        recipe_network_id: u32,
        filter_string_index: i32,
    },
    /// `CraftGrindstoneRecipeStackRequestAction` (ID 16): Grindstone repair / disenchant.
    CraftGrindstone {
        recipe_network_id: u32,
        times_crafted: u8,
        cost: i32,
    },
    /// `CraftLoomRecipeStackRequestAction` (ID 17): Loom banner pattern application.
    CraftLoom {
        pattern_id: String,
        times_crafted: u8,
    },
    /// `BeaconPaymentStackRequestAction` (ID 9): Beacon effect selection & payment consume.
    BeaconPayment {
        primary_effect: i32,
        secondary_effect: i32,
    },
    /// Durability prediction from mining a block.
    MineBlock {
        predicted_durability: i32,
        network_id: i32,
        hotbar_slot: i32,
    },
}

/// One Bedrock `ItemStackRequest` transaction (executed atomically).
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockStackRequest {
    pub request_id: i32,
    pub actions: Vec<BedrockStackAction>,
    pub filter_strings: Vec<String>,
}

/// Result status for an executed `BedrockStackRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BedrockStackResponseStatus {
    Ok = 0,
    Error = 1,
}

/// Updated slot state returned in a `BedrockStackResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockStackResponseSlot {
    pub slot: u8,
    pub hotbar_slot: u8,
    pub count: u8,
    pub stack_network_id: i32,
    pub custom_name: String,
    pub durability_correction: i32,
    /// Optional updated Java `ItemStack` so the Bedrock encoder can also emit
    /// metadata/inventory sync if required.
    pub item: Option<ItemStack>,
}

/// Per-container slot updates in a `BedrockStackResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockStackResponseContainer {
    pub container: BedrockContainerId,
    pub dynamic_container_id: Option<u32>,
    pub slots: Vec<BedrockStackResponseSlot>,
}

/// Authoritative response to one `BedrockStackRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockStackResponse {
    pub status: BedrockStackResponseStatus,
    pub request_id: i32,
    pub containers: Vec<BedrockStackResponseContainer>,
}

/// Native Bedrock outbound events emitted by the tick thread to a Bedrock
/// connection's dedicated Tokio encoder task.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockOutboundEvent {
    /// `CorrectPlayerMovePrediction` — authoritative rollback after collision or anticheat correction.
    CorrectMovement {
        /// Bedrock eye-level position `[x, y, z]`.
        pos: [f32; 3],
        delta: [f32; 3],
        on_ground: bool,
        tick: u64,
    },
    /// `ItemStackResponse` — authoritative result of one or more `ItemStackRequest`s.
    ItemStackResponse {
        responses: Vec<BedrockStackResponse>,
    },
    /// `ModalFormRequest` — native Bedrock Form JSON (`form` / `modal` / `custom_form`).
    ModalFormRequest {
        form_id: u32,
        form_json: String,
    },
    /// `ClientboundCloseForm` — dismisses any open Bedrock form.
    CloseForms,
    /// Periodic worldborder particle curtain & optional red warning actionbar cue.
    BorderParticles {
        points: Vec<[f32; 3]>,
        warning_text: Option<String>,
    },
    /// Native Bedrock actionbar / popup text (`Text` packet type `JukeboxPopup` / `Tip`).
    ActionBar {
        text: String,
    },
    /// `ChunkRadiusUpdated` — confirms the effective chunk radius to the Bedrock client.
    ChunkRadiusUpdated {
        radius: i32,
    },
    /// Pre-encoded Bedrock `LevelChunk` (`0x3A`) packet body from `ChunkIo`.
    LevelChunkRaw(Bytes),
    /// Pre-encoded Bedrock `SubChunk` (`0xAE`) packet body from `World::encode_bedrock_subchunk`.
    SubChunkRaw(Bytes),
    /// `NetworkChunkPublisherUpdate` (`0x79`) center + radius in blocks.
    PublisherUpdate {
        center_x: i32,
        center_y: i32,
        center_z: i32,
        radius_blocks: u32,
    },
    /// Graceful Bedrock `Disconnect` packet.
    Disconnect {
        reason: String,
    },
    /// Authoritative `ContainerOpen` override with exact block pos / entity ID / menu metadata.
    OpenContainer(BedrockContainerOpenSpec),
    /// Authoritative `ContainerClose` override with matching `ContainerType`.
    CloseContainer(BedrockContainerCloseSpec),
    /// Enchanting table options (`PlayerEnchantOptions`, `0x92`).
    EnchantOptions(Vec<BedrockEnchantOptionData>),
    /// Hotbar selection confirmation (`PlayerHotBar`, `0x30`).
    HotbarSelect {
        slot: u32,
    },
    /// Native Bedrock `LevelEvent` (`0x19`) — used for Java-paced mining cracks (`3600/3601/3602`).
    LevelEvent {
        event_id: i32,
        pos: [f32; 3],
        data: i32,
    },
    /// Targeted `InventorySlot` (`0x32`) resync — used on `ItemStackResponse::Error` to flush
    /// `src`, `dst`, and `WindowIDUI(124)` cursor slot `0` and prevent permanent slot/cursor lockups.
    SyncSlot {
        window_id: u8,
        slot: u32,
        item: mc_protocol::item::Slot,
    },
    /// Native Bedrock `ActorEvent::FEED` (`57`) eating-bite cue with packed `(item_net_id << 16) | meta`
    /// so Bedrock clients render first/third-person eating particles, chewing sounds, and mouth animation.
    EatingItem {
        runtime_id: u64,
        item: mc_protocol::item::Slot,
    },
}

/// One enchanting table option prepared for Bedrock `PlayerEnchantOptions` (`0x92`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockEnchantOptionData {
    pub cost: u32,
    /// Slot activation flags (`1 = all`, etc.).
    pub slot_flags: u32,
    /// `(bedrock_enchant_id, level)` pairs displayed/applied for this option.
    pub enchantments: Vec<(u8, u8)>,
    pub name: String,
    pub recipe_network_id: u32,
}

/// Authoritative container-open context passed from `beichen-server` to the Bedrock encoder
/// so block-backed, entity-backed, and virtual plugin containers open with exact target metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockContainerOpenSpec {
    pub window_id: u8,
    pub container_type: u8,
    pub pos: [i32; 3],
    pub entity_unique_id: i64,
    /// Number of container-local slots (excluding the 36 trailing player slots).
    pub local_slot_count: usize,
    /// Java `minecraft:menu` registry protocol ID for exact slot-layout / data remapping.
    pub java_menu_type: i32,
    /// Virtual GUI row count (`Some(1..=6)`) when backed by temporary fake chest block(s).
    pub virtual_rows: Option<u8>,
    pub title: String,
}

/// Authoritative container-close context carrying the matching Bedrock `ContainerType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockContainerCloseSpec {
    pub window_id: u8,
    pub container_type: u8,
    pub server_initiated: bool,
}

/// Hotbar `Q` / `Ctrl+Q` drop decoded from Bedrock `InventoryTransaction::Normal` (`SourceType=2 World`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockHotbarDropEvent {
    pub slot: u8,
    pub count: u8,
    pub legacy_request_id: i32,
}

/// Sign edit submitted via Bedrock C2S `BlockActorData` (`0x38`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockSignUpdateEvent {
    pub pos: [i32; 3],
    pub front_text: String,
    pub back_text: String,
}

/// Emote packet submitted by a Bedrock client (`Emote` `0x8A`), optionally mapped
/// to offhand swap for touch/gamepad ergonomics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockEmoteEvent {
    pub emote_id: String,
}

/// Lectern page turn or take-book action submitted by a Bedrock client (`LecternUpdate` `0x7D`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BedrockLecternUpdateEvent {
    pub pos: [i32; 3],
    pub page: u8,
    pub page_count: u8,
    pub drop_book: bool,
}

static BEDROCK_VIRTUAL_GUI_BLOCKS: std::sync::LazyLock<
    parking_lot::Mutex<rustc_hash::FxHashMap<i32, (u8, Vec<[i32; 3]>)>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(rustc_hash::FxHashMap::default()));

/// Record temporary client-side fake chest block positions sent to a Bedrock player
/// to back a virtual plugin GUI (`MenuKind::Gui` / `FreeGui` / `TeamInventory`).
pub fn record_virtual_gui_blocks(player_eid: i32, level_id: u8, positions: Vec<[i32; 3]>) {
    BEDROCK_VIRTUAL_GUI_BLOCKS
        .lock()
        .insert(player_eid, (level_id, positions));
}

/// Remove and return any recorded temporary virtual-GUI block positions for `player_eid`
/// so the server can restore the real world blocks on container close or disconnect.
pub fn take_virtual_gui_blocks(player_eid: i32) -> Option<(u8, Vec<[i32; 3]>)> {
    BEDROCK_VIRTUAL_GUI_BLOCKS.lock().remove(&player_eid)
}

static BEDROCK_EMITTED_SLOT_IDS: std::sync::LazyLock<
    parking_lot::Mutex<rustc_hash::FxHashMap<u64, Vec<(u32, u32, i32)>>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(rustc_hash::FxHashMap::default()));

/// Record `(window_id, slot, stack_network_id)` tuples emitted on the wire by the Bedrock
/// network task (`InventoryContent` / `InventorySlot`) so the tick-thread `ItemStackRequest`
/// latency grace ring always observes exact server-pushed ID rotations.
pub fn push_emitted_slot_ids(conn_id: u64, entries: &[(u32, u32, i32)]) {
    if entries.is_empty() {
        return;
    }
    let mut guard = BEDROCK_EMITTED_SLOT_IDS.lock();
    let buf = guard.entry(conn_id).or_default();
    if buf.len() > 2048 {
        buf.drain(..buf.len() - 1024);
    }
    buf.extend_from_slice(entries);
}

/// Drain all recorded `(window_id, slot, stack_network_id)` rotations for `conn_id`.
pub fn drain_emitted_slot_ids(conn_id: u64) -> Vec<(u32, u32, i32)> {
    BEDROCK_EMITTED_SLOT_IDS
        .lock()
        .get_mut(&conn_id)
        .map(std::mem::take)
        .unwrap_or_default()
}

/// Clear emitted slot-id tracking when a Bedrock connection terminates.
pub fn clear_emitted_slot_ids(conn_id: u64) {
    BEDROCK_EMITTED_SLOT_IDS.lock().remove(&conn_id);
}
