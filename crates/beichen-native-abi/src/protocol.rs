//! Typed request/response and event wire schema for `beichen-native-abi`.

use serde::{Deserialize, Serialize};

/// Bitmask constants returned by [`crate::AddonVtable::listened_events`].
pub mod event_mask {
    pub const JOIN: u64 = 1 << 0;
    pub const QUIT: u64 = 1 << 1;
    pub const CHAT: u64 = 1 << 2;
    pub const COMMAND_PREPROCESS: u64 = 1 << 3;
    pub const BLOCK_BREAK: u64 = 1 << 4;
    pub const BLOCK_PLACE: u64 = 1 << 5;
    pub const BLOCK_DROP_ITEM: u64 = 1 << 6;
    pub const BLOCK_INTERACT: u64 = 1 << 7;
    pub const EXPLODE: u64 = 1 << 8;
    pub const DAMAGE_PLAYER: u64 = 1 << 9;
    pub const DAMAGE_ENTITY: u64 = 1 << 10;
    pub const DEATH_PLAYER: u64 = 1 << 11;
    pub const DEATH_MOB: u64 = 1 << 12;
    pub const RESPAWN: u64 = 1 << 13;
    pub const MOVE: u64 = 1 << 14;
    pub const TELEPORT: u64 = 1 << 15;
    pub const PORTAL: u64 = 1 << 16;
    pub const ENTITY_PORTAL: u64 = 1 << 17;
    pub const DIMENSION_CHANGE: u64 = 1 << 18;
    pub const GAMEMODE_CHANGE: u64 = 1 << 19;
    pub const ITEM_USE: u64 = 1 << 20;
    pub const ITEM_CONSUME: u64 = 1 << 21;
    pub const ITEM_DAMAGE: u64 = 1 << 22;
    pub const ITEM_HELD: u64 = 1 << 23;
    pub const DROP_ITEM: u64 = 1 << 24;
    pub const PICKUP_ITEM: u64 = 1 << 25;
    pub const INVENTORY_CLICK: u64 = 1 << 26;
    pub const INVENTORY_DRAG: u64 = 1 << 27;
    pub const GUI_CLICK: u64 = 1 << 28;
    pub const MENU_CLOSE: u64 = 1 << 29;
    pub const CRAFT_ITEM: u64 = 1 << 30;
    pub const PREPARE_CRAFT: u64 = 1 << 31;
    pub const PREPARE_ANVIL: u64 = 1 << 32;
    pub const ENCHANT_ITEM: u64 = 1 << 33;
    pub const FOOD_LEVEL_CHANGE: u64 = 1 << 34;
    pub const REGAIN_HEALTH: u64 = 1 << 35;
    pub const POTION_EFFECT: u64 = 1 << 36;
    pub const POTION_SPLASH: u64 = 1 << 37;
    pub const PROJECTILE_LAUNCH: u64 = 1 << 38;
    pub const PROJECTILE_IMPACT: u64 = 1 << 39;
    pub const EXPLOSION_PRIME: u64 = 1 << 40;
    pub const CREATURE_SPAWN: u64 = 1 << 41;
    pub const ENTITY_REMOVE: u64 = 1 << 42;
    pub const ENTITY_INTERACT: u64 = 1 << 43;
    pub const VILLAGER_INTERACT: u64 = 1 << 44;
    pub const VILLAGER_ACQUIRE_TRADE: u64 = 1 << 45;
    pub const TRADE: u64 = 1 << 46;
    pub const LEAVES_DECAY: u64 = 1 << 47;
    pub const ITEM_SPAWN: u64 = 1 << 48;
    pub const ADVANCEMENT: u64 = 1 << 49;
    pub const RESOURCE_PACK_STATUS: u64 = 1 << 50;
    pub const PLUGIN_MESSAGE: u64 = 1 << 51;
    pub const CUSTOM_CLICK: u64 = 1 << 52;
    pub const SPECTATE_START: u64 = 1 << 53;
    pub const FISH: u64 = 1 << 54;
    pub const WEATHER_CHANGE: u64 = 1 << 55;
    pub const WORLD_LOAD: u64 = 1 << 56;
    pub const SNEAK: u64 = 1 << 57;
    pub const SWING: u64 = 1 << 58;
    pub const COMBAT_PACKETS: u64 = 1 << 59;
    pub const SHIELD_DISARM: u64 = 1 << 60;
    pub const LOOT_GENERATE: u64 = 1 << 61;
    pub const INVENTORY_CHANGED: u64 = 1 << 62;
    pub const ALL: u64 = (1u64 << 63) - 1;
}

/// Config passed from `beichen-native-host` into [`crate::AddonInitFn`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddonInitConfig {
    pub server_root: String,
    pub plugins_dir: String,
    pub native_dir: String,
    pub world_dir: String,
    pub minecraft_version: String,
    pub protocol_version: i32,
    pub eula_accepted: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Vec3Dto {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct BlockPosDto {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationDto {
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfilePropertyDto {
    pub name: String,
    pub value: String,
    pub signature: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PotionEffectDto {
    pub effect: String,
    pub amplifier: i32,
    pub duration_ticks: i32,
    pub ambient: bool,
    pub show_particles: bool,
    pub show_icon: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlayerDto {
    pub eid: i32,
    pub uuid: String,
    pub name: String,
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub on_ground: bool,
    pub gamemode: i32,
    pub health: f32,
    pub max_health: f64,
    pub absorption: f32,
    pub food: i32,
    pub saturation: f32,
    pub xp_level: i32,
    pub xp_progress: f32,
    pub fire_ticks: i32,
    pub fall_distance: f64,
    pub sneaking: bool,
    pub sprinting: bool,
    pub allow_flight: bool,
    pub flying: bool,
    pub fly_speed: f32,
    pub invulnerable: bool,
    pub dead: bool,
    pub held_slot: i32,
    pub op_level: u8,
    pub ping_ms: i32,
    pub brand: Option<String>,
    pub locale: Option<String>,
    pub protocol_version: i32,
    pub remote_ip: Option<String>,
    pub remote_port: u16,
    #[serde(default)]
    pub hostname: Option<String>,
    pub properties: Vec<ProfilePropertyDto>,
}

/// Compact per-tick mutable player state emitted only for players whose state changed
/// since the addon's previous `OnlinePlayerDeltas` poll (omits static identity/profile fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerTickDto {
    pub eid: i32,
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub on_ground: bool,
    pub gamemode: i32,
    pub health: f32,
    pub max_health: f64,
    pub absorption: f32,
    pub food: i32,
    pub saturation: f32,
    pub xp_level: i32,
    pub xp_progress: f32,
    pub fire_ticks: i32,
    pub fall_distance: f64,
    pub sneaking: bool,
    pub sprinting: bool,
    pub allow_flight: bool,
    pub flying: bool,
    pub fly_speed: f32,
    pub invulnerable: bool,
    pub dead: bool,
    pub held_slot: i32,
    pub op_level: u8,
    pub ping_ms: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntityDto {
    pub eid: i32,
    pub uuid: String,
    pub kind: String,
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f32,
    pub pitch: f32,
    pub vx: f64,
    pub vy: f64,
    pub vz: f64,
    pub health: Option<f32>,
    pub max_health: Option<f64>,
    pub custom_name_json: Option<String>,
    pub custom_name_visible: bool,
    pub invulnerable: bool,
    pub no_gravity: bool,
    pub no_ai: bool,
    pub silent: bool,
    pub glowing: bool,
    pub vehicle: Option<i32>,
    pub passengers: Vec<i32>,
    /// Wire-encoded `ItemStack` bytes (base64) when this entity is a dropped item.
    pub item_stack_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldBorderDto {
    pub center_x: f64,
    pub center_z: f64,
    pub size: f64,
    pub damage_amount: f64,
    pub damage_buffer: f64,
    pub warning_distance: i32,
    pub warning_time_ticks: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldDto {
    pub id: String,
    pub name: String,
    pub dimension_type: String,
    pub seed: i64,
    pub min_y: i32,
    pub max_y: i32,
    pub spawn: BlockPosDto,
    pub time: i64,
    pub storm: bool,
    pub thunder: bool,
    pub difficulty: String,
    pub border: WorldBorderDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfoDto {
    pub minecraft_version: String,
    pub protocol_version: i32,
    pub brand: String,
    pub max_players: i32,
    pub tps: f64,
    pub tick: u64,
    pub online_mode: bool,
    pub hardcore: bool,
    pub allow_nether: bool,
    pub default_gamemode: String,
    pub difficulty: String,
    pub world_dir: String,
    pub plugins_dir: String,
    pub server_root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandSpecDto {
    pub name: String,
    pub op_level: u8,
    pub replaces_builtin: bool,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRequest {
    /// `None` for console / RCON.
    pub player_eid: Option<i32>,
    pub player_uuid: Option<String>,
    pub player_name: Option<String>,
    pub op_level: u8,
    pub label: String,
    pub args: Vec<String>,
    pub raw_line: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommandResponse {
    pub handled: bool,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabCompleteRequest {
    pub player_eid: Option<i32>,
    pub player_uuid: Option<String>,
    pub command_line: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabCompleteResponse {
    pub suggestions: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermNodeDto {
    pub node: String,
    pub value: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermSnapshotDto {
    pub nodes: Vec<PermNodeDto>,
    pub primary_group: String,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub weight: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuiSlotItemDto {
    pub slot: i32,
    /// Protocol-encoded `ItemStack` bytes in base64 (`""` = air/empty).
    pub stack_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipeIngredientDto {
    /// Allowed registry item names (e.g. `["minecraft:gold_ingot"]`). Empty = empty slot.
    pub items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnchantOfferDto {
    pub id: i32,
    pub name: String,
    pub level: i32,
}

/// Defines an internally-tagged JSON enum whose `Deserialize` implementation avoids
/// `serde::__private::de::Content` buffering (which breaks `f32`/`f64` fields whenever
/// `serde_json/arbitrary_precision` is enabled anywhere in the Cargo workspace).
macro_rules! tagged_json_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident (tag = $tag:literal) {
            $(
                $(#[$vmeta:meta])*
                $variant:ident $( { $( $(#[$fmeta:meta])* $field:ident : $fty:ty ),* $(,)? } )?
            ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize)]
        #[serde(tag = $tag, rename_all = "snake_case")]
        $vis enum $name {
            $(
                $(#[$vmeta])*
                $variant $( { $( $(#[$fmeta])* $field : $fty ),* } )?,
            )*
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                #[derive(Deserialize)]
                #[serde(rename_all = "snake_case")]
                enum External {
                    $(
                        $variant $( { $( $field : $fty ),* } )?,
                    )*
                }

                let mut map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
                let tag = match map.remove($tag) {
                    Some(serde_json::Value::String(s)) => s,
                    Some(_) => {
                        return Err(serde::de::Error::custom(concat!(
                            "field '",
                            $tag,
                            "' must be a string"
                        )));
                    }
                    None => return Err(serde::de::Error::missing_field($tag)),
                };
                let is_empty = map.is_empty();
                let mut outer = serde_json::Map::with_capacity(1);
                outer.insert(tag.clone(), serde_json::Value::Object(map));
                let ext: External = match serde_json::from_value(serde_json::Value::Object(outer)) {
                    Ok(v) => v,
                    Err(e) if is_empty => serde_json::from_value(serde_json::Value::String(tag))
                        .map_err(|_| serde::de::Error::custom(e))?,
                    Err(e) => return Err(serde::de::Error::custom(e)),
                };
                Ok(match ext {
                    $(
                        External::$variant $( { $( $field ),* } )? =>
                            Self::$variant $( { $( $field ),* } )?,
                    )*
                })
            }
        }
    };
}

tagged_json_enum! {
/// Structured host request envelope (`HOST_OP_JSON`).
pub enum HostRequest (tag = "op") {
    // --- Server & Commands ---
    Log { level: String, message: String },
    GetServerInfo,
    RunCommand { sender_eid: Option<i32>, line: String },
    RegisterCommand { spec: CommandSpecDto },
    BroadcastCommandTrees,
    SendChat { target_eid: Option<i32>, json_text: String },
    SendPluginMessage { target_eid: i32, channel: String, data_b64: String },
    PlaySound { world: String, target_eid: Option<i32>, sound: String, category: String, pos: Option<Vec3Dto>, volume: f32, pitch: f32 },
    RequestStop,

    // --- Permissions (WASM <-> Native Coexistence) ---
    HasPermission { uuid: String, node: String },
    ExplicitPermission { uuid: String, node: String },
    GetRankInfo { uuid: String },
    SetPlayerPerms { uuid: String, snapshot: Option<PermSnapshotDto> },

    // --- Players ---
    OnlinePlayers,
    OnlinePlayerDeltas,
    GetPlayer { eid: Option<i32>, uuid: Option<String>, name: Option<String> },
    GetOfflinePlayer { name: Option<String>, uuid: Option<String> },
    TeleportPlayer { eid: i32, to: LocationDto },
    SetPlayerVelocity { eid: i32, velocity: Vec3Dto },
    SetGameMode { eid: i32, mode: i32 },
    SetHealth { eid: i32, health: f32 },
    SetMaxHealth { eid: i32, max_health: f64 },
    SetAbsorption { eid: i32, amount: f32 },
    SetFood { eid: i32, food: i32, saturation: f32 },
    SetXp { eid: i32, level: i32, progress: Option<f32> },
    SetFireTicks { eid: i32, ticks: i32 },
    SetFallDistance { eid: i32, distance: f64 },
    SetFlight { eid: i32, allow: bool, flying: bool, fly_speed: Option<f32> },
    SetForcedPose { eid: i32, pose: Option<String> },
    SetInvulnerable { eid: i32, invulnerable: bool },
    AddPotionEffect { eid: i32, effect: PotionEffectDto },
    RemovePotionEffect { eid: i32, effect: String },
    ClearPotionEffects { eid: i32 },
    GetPotionEffects { eid: i32 },
    SetAttribute { eid: i32, attribute: String, base_value: f64 },
    GetAttribute { eid: i32, attribute: String },
    DamagePlayer { eid: i32, amount: f32 },
    RespawnPlayer { eid: i32 },
    KickPlayer { eid: i32, reason_json: String },
    TransferPlayer { eid: i32, host: String, port: u16 },
    SendActionBar { eid: i32, json_text: String },
    SendTitle { eid: i32, title_json: Option<String>, subtitle_json: Option<String>, fade_in: i32, stay: i32, fade_out: i32 },
    SendTabList { eid: i32, header_json: String, footer_json: String },
    SetTabListName { eid: i32, name_json: Option<String> },
    HideEntity { viewer_eid: i32, target_eid: i32 },
    ShowEntity { viewer_eid: i32, target_eid: i32 },
    PushResourcePack { eid: i32, id: String, url: String, hash: String, required: bool, prompt_json: Option<String> },
    PopResourcePack { eid: i32, id: Option<String> },
    SendBlockChange { eid: i32, pos: BlockPosDto, state: String },
    SetItemCooldown { eid: i32, group: String, ticks: i32 },
    GetItemCooldown { eid: i32, group: String },
    SwingHand { eid: i32, offhand: bool },
    SetSpectatorTarget { eid: i32, target_eid: Option<i32> },
    SetRespawnLocation { eid: i32, world: String, pos: BlockPosDto, forced: bool },

    // --- Inventories & Custom GUIs ---
    GetInventoryContents { eid: i32 },
    SetInventorySlot { eid: i32, slot: u32, stack_b64: String },
    SetInventoryContents { eid: i32, slots_b64: Vec<String> },
    GetHeldSlot { eid: i32 },
    SetHeldSlot { eid: i32, slot: i32 },
    GetCursorStack { eid: i32 },
    SetCursorStack { eid: i32, stack_b64: String },
    GetEnderChest { eid: i32 },
    SetEnderChest { eid: i32, slots_b64: Vec<String> },
    GiveItem { eid: i32, stack_b64: String },
    OpenGui { eid: i32, title_json: String, rows: i32, free: bool, items: Vec<GuiSlotItemDto> },
    SetOpenGuiSlot { eid: i32, slot: u32, stack_b64: String },
    CloseInventory { eid: i32 },

    // --- Worlds & Blocks ---
    ListWorlds,
    GetWorldInfo { world: String },
    GetBlock { world: String, pos: BlockPosDto },
    SetBlock { world: String, pos: BlockPosDto, state: String, physics: bool },
    SetBlocksBatch { world: String, changes: Vec<(BlockPosDto, String)>, physics: bool },
    HighestBlockY { world: String, x: i32, z: i32, heightmap: String },
    BiomeAt { world: String, pos: BlockPosDto },
    GetTemperature { world: String, pos: BlockPosDto },
    IsChunkLoaded { world: String, cx: i32, cz: i32 },
    RequestChunk { world: String, cx: i32, cz: i32 },
    ReleaseChunk { world: String, cx: i32, cz: i32 },
    SetWorldBorder { world: String, border: WorldBorderDto },
    MoveWorldBorder { world: String, target_size: f64, seconds: i64, damage_buffer: f64 },
    GetWorldBorder { world: String },
    SetGameRule { world: String, name: String, value: String },
    GetGameRule { world: String, name: String },
    SetTime { world: String, time: i64 },
    SetWeather { world: String, storm: bool, thunder: bool, duration_ticks: Option<i32> },
    SetDifficulty { world: String, difficulty: String },
    SetSpawnLocation { world: String, pos: BlockPosDto, yaw: f32 },
    CreateLevel { key: String, dimension_type: String, void_world: bool },
    UnloadLevel { world: String },
    BreakBlockNaturally { world: String, pos: BlockPosDto, tool_b64: Option<String> },
    SpawnExplosion { world: String, pos: Vec3Dto, radius: f32, fire: bool, break_blocks: bool },
    LevelEvent { world: String, event_id: i32, pos: BlockPosDto, data: i32 },
    SetBlockEntityNbt { world: String, pos: BlockPosDto, nbt_b64: String },
    GetBlockEntityNbt { world: String, pos: BlockPosDto },

    // --- Entities ---
    ListEntities { world: String, kind: Option<String> },
    GetEntity { eid: i32 },
    SummonEntity { world: String, kind: String, pos: Vec3Dto, nbt_b64: Option<String> },
    SpawnItem { world: String, pos: Vec3Dto, stack_b64: String, pickup_delay: i32 },
    SpawnXpOrb { world: String, pos: Vec3Dto, xp: i32 },
    RemoveEntity { eid: i32 },
    TeleportEntity { eid: i32, to: LocationDto },
    SetEntityVelocity { eid: i32, velocity: Vec3Dto },
    SetEntityHealth { eid: i32, health: f32 },
    SetEntityCustomName { eid: i32, name_json: Option<String>, visible: Option<bool> },
    SetEntityFlags { eid: i32, invulnerable: Option<bool>, gravity: Option<bool>, ai: Option<bool>, silent: Option<bool>, glowing: Option<bool>, collidable: Option<bool>, pose: Option<String> },
    GetEntityEquipment { eid: i32, slot: String },
    SetEntityEquipment { eid: i32, slot: String, stack_b64: String, drop_chance: f32 },
    MountEntity { passenger_eid: i32, vehicle_eid: i32 },
    DismountEntity { eid: i32 },
    SetMobTarget { mob_eid: i32, target_eid: Option<i32> },
    MobMoveTo { mob_eid: i32, target_eid: i32, speed: f64 },
    TameEntity { mob_eid: i32, owner_eid: i32 },
    AddEntityEffect { eid: i32, effect: PotionEffectDto },
    GetEntityNbt { eid: i32 },
    MergeEntityNbt { eid: i32, nbt_b64: String },

    // --- Recipes & Loot ---
    AddShapedRecipe { id: String, width: usize, height: usize, ingredients: Vec<RecipeIngredientDto>, result_b64: String },
    AddShapelessRecipe { id: String, ingredients: Vec<RecipeIngredientDto>, result_b64: String },
    RemoveRecipe { id: String },
    DisableVanillaRecipe { id: String },
    EnableVanillaRecipe { id: String },
    RollLootTable { table: String, origin: Vec3Dto, subject_eid: Option<i32> },
}
}

tagged_json_enum! {
/// Structured host response envelope.
pub enum HostResponse (tag = "res") {
    Ok,
    Err { message: String },
    Bool { value: bool },
    OptBool { value: Option<bool> },
    Int { value: i64 },
    Float { value: f64 },
    OptFloat { value: Option<f64> },
    Text { value: String },
    OptText { value: Option<String> },
    BytesB64 { value: String },
    OptBytesB64 { value: Option<String> },
    BytesListB64 { values: Vec<String> },
    ServerInfo { info: ServerInfoDto },
    RankInfo { primary_group: Option<String>, prefix: Option<String>, suffix: Option<String>, op_level: u8 },
    Players { players: Vec<PlayerDto> },
    PlayerDeltas { players: Vec<PlayerTickDto> },
    OptPlayer { player: Option<PlayerDto> },
    OfflinePlayer { uuid: Option<String>, name: Option<String>, played_before: bool },
    Worlds { worlds: Vec<WorldDto> },
    OptWorld { world: Option<WorldDto> },
    WorldBorder { border: WorldBorderDto },
    Entities { entities: Vec<EntityDto> },
    OptEntity { entity: Option<EntityDto> },
    OptEid { eid: Option<i32> },
    CommandOut { output: String },
    PotionEffects { effects: Vec<PotionEffectDto> },
}
}

tagged_json_enum! {
/// Event delivered from BeichenMC to a native addon via [`crate::AddonVtable::on_event`].
pub enum NativeEvent (tag = "event") {
    Join { player: PlayerDto },
    Quit { eid: i32, uuid: String, name: String },
    Chat { eid: i32, uuid: String, message: String },
    CommandPreprocess { player_eid: Option<i32>, name: String, args: Vec<String> },
    BlockBreak { eid: i32, world: String, pos: BlockPosDto, state: String, state_id: u32 },
    BlockPlace { eid: i32, world: String, pos: BlockPosDto, state: String, state_id: u32 },
    BlockDropItem { eid: i32, world: String, pos: BlockPosDto, state: String, drops_b64: Vec<String> },
    BlockInteract { eid: i32, world: String, pos: BlockPosDto, face: u8, hand: u8 },
    Explode { world: String, center: Vec3Dto, source_eid: Option<i32>, blocks: Vec<BlockPosDto> },
    DamagePlayer { victim_eid: i32, damager_eid: Option<i32>, direct_eid: Option<i32>, cause: String, amount: f32 },
    DamageEntity { eid: i32, entity_type: String, cause: String, damager_eid: Option<i32>, direct_eid: Option<i32>, amount: f32 },
    DeathPlayer { victim_eid: i32, killer_eid: Option<i32>, cause: String, death_message_json: String, drops_b64: Vec<String>, dropped_xp: i32 },
    DeathMob { eid: i32, entity_type: String, killer_eid: Option<i32>, drops_b64: Vec<String> },
    Respawn { eid: i32 },
    Move { eid: i32, to: Vec3Dto },
    Teleport { eid: i32, to: Vec3Dto },
    Portal { eid: i32, portal_kind: String },
    EntityPortal { eid: i32, portal_kind: String },
    DimensionChange { eid: i32, from_world: String, to_world: String },
    GameModeChange { eid: i32, mode: i32 },
    ItemUse { eid: i32, stack_b64: String, hand: u8 },
    ItemConsume { eid: i32, stack_b64: String },
    ItemDamage { eid: i32, item_name: String, amount: i32 },
    ItemHeld { eid: i32, from_slot: i32, to_slot: i32 },
    DropItem { eid: i32 },
    PickupItem { eid: i32, item_eid: i32, stack_b64: String },
    InventoryClick { eid: i32, slot: i32, player_inventory: bool, input: i32, button: i8, current_b64: String, cursor_b64: String },
    InventoryDrag { eid: i32, old_cursor_b64: String, new_items: Vec<(i32, String)> },
    GuiClick { eid: i32, slot: i32, input: i32, button: i32 },
    MenuClose { eid: i32 },
    CraftItem { eid: i32, result_b64: String },
    PrepareItemCraft { eid: i32, matrix_b64: Vec<String>, result_b64: String },
    PrepareAnvil {
        eid: i32,
        result_b64: String,
        #[serde(default)]
        rename_text: Option<String>,
    },
    EnchantItem { eid: i32, table: BlockPosDto, cost: i32, button: i32, enchants: Vec<EnchantOfferDto> },
    FoodLevelChange { eid: i32, level: i32 },
    RegainHealth { eid: i32, amount: f32 },
    PotionEffect { eid: i32, action: String, effect: Option<PotionEffectDto> },
    PotionSplash { thrower_eid: Option<i32>, pos: Vec3Dto },
    ProjectileLaunch { projectile_eid: i32, shooter_eid: i32, kind: String },
    ProjectileImpact { projectile_eid: i32, shooter_eid: Option<i32>, hit_entity: Option<i32>, hit_block: Option<BlockPosDto> },
    ExplosionPrime { eid: i32, radius: f32, fire: bool },
    CreatureSpawn { world: String, mob: String, pos: Vec3Dto, reason: String },
    EntityRemove { eid: i32, cause: String },
    EntityInteract { eid: i32, target_eid: i32, hand: u8 },
    VillagerInteract { eid: i32, villager_eid: i32 },
    Trade { eid: i32 },
    LeavesDecay { world: String, pos: BlockPosDto, state: String },
    ItemSpawn { world: String, pos: Vec3Dto, stack_b64: String },
    Advancement { eid: i32, advancement: String },
    ResourcePackStatus { eid: i32, pack_id: String, action: i32 },
    PluginMessage { eid: i32, channel: String, data_b64: String },
    CustomClick { eid: i32, id: String, payload_nbt_b64: Option<String> },
    SpectateStart { eid: i32, target_eid: i32 },
    Fish { eid: i32, state: String, caught_b64: Option<String> },
    WeatherChange { world: String, thunder: bool, to: bool },
    WorldLoad { world: String },
    Sneak { eid: i32, sneaking: bool },
    Swing { eid: i32, stack_b64: String },
    HotbarPacket { eid: i32 },
    ClientTickEnd { eid: i32 },
    AttackPacket { eid: i32 },
    ShieldDisarm { attacker_eid: i32, victim_eid: i32 },
    LootGenerate { table: String, killer_eid: Option<i32>, drops_b64: Vec<String> },
    InventoryChanged { eid: i32, changes: Vec<(u16, String)> },
}
}

/// Mutable verdict returned from [`crate::AddonVtable::on_event`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NativeEventOutcome {
    pub cancelled: bool,
    pub message: Option<String>,
    pub command_name: Option<String>,
    pub command_args: Option<Vec<String>>,
    pub amount: Option<f32>,
    pub food_level: Option<i32>,
    pub drops_b64: Option<Vec<String>>,
    pub suppress_drops: bool,
    pub suppress_death_message: bool,
    pub death_message_json: Option<String>,
    pub dropped_xp: Option<i32>,
    pub stack_b64: Option<String>,
    pub clear_result: bool,
    pub current_b64: Option<String>,
    pub cursor_b64: Option<String>,
    pub blocks: Option<Vec<BlockPosDto>>,
    pub enchants: Option<Vec<EnchantOfferDto>>,
    pub potion_duration: Option<i32>,
    pub potion_amplifier: Option<i32>,
    pub explosion_radius: Option<f32>,
    pub explosion_fire: Option<bool>,
    pub respawn_location: Option<LocationDto>,
    pub respawn_spectator: bool,
    #[serde(default)]
    pub anvil_cost: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_enums_roundtrip_floats_and_units() {
        let req_json = r#"{"op":"teleport_player","eid":140,"to":{"world":"custom_lobby","x":0.5,"y":101.0,"z":34.5,"yaw":180.0,"pitch":0.0}}"#;
        let parsed: HostRequest = serde_json::from_str(req_json).expect("teleport_player");
        match parsed {
            HostRequest::TeleportPlayer { eid, to } => {
                assert_eq!(eid, 140);
                assert_eq!(to.world, "custom_lobby");
                assert!((to.z - 34.5).abs() < 1e-6);
                assert!((to.yaw - 180.0).abs() < 1e-6);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let food: HostRequest =
            serde_json::from_str(r#"{"op":"set_food","eid":7,"food":20,"saturation":20.0}"#)
                .expect("set_food");
        assert!(matches!(food, HostRequest::SetFood { eid: 7, food: 20, .. }));

        let border: HostRequest = serde_json::from_str(
            r#"{"op":"set_world_border","world":"world","border":{"center_x":0.0,"center_z":0.0,"size":600.0,"damage_amount":0.2,"damage_buffer":5.0,"warning_distance":0,"warning_time_ticks":300}}"#,
        )
        .expect("set_world_border");
        assert!(matches!(border, HostRequest::SetWorldBorder { .. }));

        let unit: HostRequest = serde_json::from_str(r#"{"op":"online_players"}"#).expect("unit");
        assert!(matches!(unit, HostRequest::OnlinePlayers));

        let empty_opt: HostRequest =
            serde_json::from_str(r#"{"op":"get_player"}"#).expect("all-optional struct");
        assert!(matches!(empty_opt, HostRequest::GetPlayer { eid: None, uuid: None, name: None }));

        let ok_resp: HostResponse = serde_json::from_str(r#"{"res":"ok"}"#).expect("ok resp");
        assert!(matches!(ok_resp, HostResponse::Ok));

        let float_resp: HostResponse =
            serde_json::from_str(r#"{"res":"float","value":19.95}"#).expect("float resp");
        assert!(matches!(float_resp, HostResponse::Float { .. }));

        let mv = NativeEvent::Move {
            eid: 1,
            to: Vec3Dto { x: 1.25, y: 64.0, z: -3.5 },
        };
        let mv_str = serde_json::to_string(&mv).expect("serialize move");
        let mv_back: NativeEvent = serde_json::from_str(&mv_str).expect("deserialize move");
        assert!(matches!(mv_back, NativeEvent::Move { eid: 1, .. }));
    }

    #[test]
    fn additive_protocol_fields_remain_backwards_compatible() {
        // Older payloads without `rename_text` still deserialize cleanly.
        let legacy_anvil = r#"{"event":"prepare_anvil","eid":7,"result_b64":""}"#;
        let parsed: NativeEvent = serde_json::from_str(legacy_anvil).expect("legacy prepare_anvil");
        assert!(matches!(
            parsed,
            NativeEvent::PrepareAnvil { eid: 7, rename_text: None, .. }
        ));

        // Roundtrip with `rename_text` populated.
        let with_rename = NativeEvent::PrepareAnvil {
            eid: 7,
            result_b64: String::new(),
            rename_text: Some("&cTestBlade".to_string()),
        };
        let encoded = serde_json::to_string(&with_rename).expect("encode prepare_anvil");
        let decoded: NativeEvent = serde_json::from_str(&encoded).expect("decode prepare_anvil");
        assert!(matches!(
            decoded,
            NativeEvent::PrepareAnvil {
                eid: 7,
                rename_text: Some(ref t),
                ..
            } if t == "&cTestBlade"
        ));

        // Older `NativeEventOutcome` payloads without `anvil_cost` default to `None`.
        let legacy_out = r#"{"cancelled":false,"suppress_drops":false,"suppress_death_message":false,"clear_result":false,"respawn_spectator":false}"#;
        let out: NativeEventOutcome = serde_json::from_str(legacy_out).expect("legacy outcome");
        assert_eq!(out.anvil_cost, None);

        // `PlayerDto` without `hostname` defaults to `None`, and with `hostname` preserves it.
        let legacy_player = r#"{
            "eid":1,"uuid":"00000000-0000-0000-0000-000000000001","name":"Tester","world":"world",
            "x":0.0,"y":64.0,"z":0.0,"yaw":0.0,"pitch":0.0,"vx":0.0,"vy":0.0,"vz":0.0,
            "on_ground":true,"gamemode":0,"health":20.0,"max_health":20.0,"absorption":0.0,
            "food":20,"saturation":5.0,"xp_level":0,"xp_progress":0.0,"fire_ticks":0,
            "fall_distance":0.0,"sneaking":false,"sprinting":false,"allow_flight":false,
            "flying":false,"fly_speed":0.05,"invulnerable":false,"dead":false,
            "held_slot":0,"op_level":0,"ping_ms":10,"brand":null,"locale":null,
            "protocol_version":777,"remote_ip":null,"remote_port":0,"properties":[]
        }"#;
        let mut dto: PlayerDto = serde_json::from_str(legacy_player).expect("legacy player dto");
        assert_eq!(dto.hostname, None);
        dto.hostname = Some("play.example.com".to_string());
        let dto_back: PlayerDto =
            serde_json::from_str(&serde_json::to_string(&dto).unwrap()).unwrap();
        assert_eq!(dto_back.hostname.as_deref(), Some("play.example.com"));
    }
}
