//! Vehicle entity payloads — boats (`AbstractBoat`, `AbstractChestBoat`) and
//! minecarts (`AbstractMinecart`, `MinecartChest`, `MinecartFurnace`,
//! `MinecartHopper`).
//!
//! Vanilla anchors (26.1.2): `AbstractBoat` (synched paddle /
//! bubble time, `Status`, `paddlePositions`, chest vehicle items via
//! `AbstractChestBoat`), `VehicleEntity` (hurt hurtDir
//! damage synched triple), `AbstractMinecart` (flipped /
//! onRails / display block+offset), `MinecartFurnace` (fuel +
//! push), `MinecartHopper` (enabled + 5 slots).
//!
//! The physics/tick half lives in the server crate
//! (`gameplay::vehicle::{boat,minecart}`); this module owns the state, the
//! synched-data ids and the NBT codec.

use mc_protocol::item::ItemStack;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use crate::entity::living::empty_stack;
use crate::entity::store::MetaOut;

/// `AbstractBoat.Status` (`AbstractBoat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BoatStatus {
    #[default]
    InWater,
    UnderWater,
    UnderFlowingWater,
    OnLand,
    InAir,
}

/// `AbstractBoat` state (`AbstractBoat`), including the
/// `VehicleEntity` synched triple (ids 8-10).
pub struct BoatData {
    /// `minecraft:entity_type` protocol id (`oak_boat` … `bamboo_chest_raft`).
    pub type_id: u16,
    /// `status` / `oldStatus` (`AbstractBoat`).
    pub status: BoatStatus,
    pub old_status: BoatStatus,
    /// `DATA_ID_PADDLE_LEFT` (11) / `DATA_ID_PADDLE_RIGHT` (12).
    pub paddle_left: bool,
    pub paddle_right: bool,
    /// `DATA_ID_BUBBLE_TIME` (13).
    pub bubble_time: i32,
    /// `VehicleEntity` synched hurt(8) / hurtDir(9) / damage(10).
    pub hurt_time: i32,
    pub hurt_dir: i32,
    pub damage: f32,
    /// `paddlePositions[2]` (`AbstractBoat`).
    pub paddle_positions: [f32; 2],
    /// `outOfControlTicks` — 60 ticks underwater ejects riders.
    pub out_of_control_ticks: f32,
    /// `deltaRotation` — how much the boat yawed this tick.
    pub delta_rotation: f32,
    /// `waterLevel` — max fluid top over the checked cells.
    pub water_level: f64,
    /// `landFriction`.
    pub land_friction: f32,
    /// `lastYd`.
    pub last_yd: f64,
    /// `isAboveBubbleColumn` / `bubbleColumnDirectionIsDown`.
    pub above_bubble_column: bool,
    pub bubble_column_down: bool,
    /// `AbstractChestBoat.itemStacks` (27); empty for plain boats.
    pub items: Vec<ItemStack>,
    /// `ContainerEntity.lootTable` (`ContainerEntity`) — a pending
    /// loot table rolled on first access (`unpackChestVehicleLootTable`,
    /// `ContainerEntity`); chest boats normally get one only
    /// from data (`/summon … {LootTable:…}`).
    pub loot_table: Option<String>,
    /// `ContainerEntity.lootTableSeed` — a non-zero seed rolls its own
    /// `RandomSource` (`LootContext`).
    pub loot_table_seed: i64,
    /// `AbstractBoat.leashData` (`AbstractBoat`) — `Leashable`
    /// state; the whole boat save is the leash node plus the chest items
    /// (`AbstractBoat`).
    pub leash: Option<crate::entity::leash::LeashData>,
}

impl BoatData {
    /// `AbstractBoat`/`AbstractChestBoat` construction for a ported boat type
    /// name. `None` for a non-boat entity type.
    pub fn new(type_name: &str) -> Option<Self> {
        let type_id = mc_data::registry::protocol_id("minecraft:entity_type", type_name)? as u16;
        let path = type_name.strip_prefix("minecraft:").unwrap_or(type_name);
        let chest = path.contains("chest");
        let items = if chest {
            vec![empty_stack(); 27]
        } else {
            Vec::new()
        };
        Some(Self {
            type_id,
            status: BoatStatus::InWater,
            old_status: BoatStatus::InWater,
            paddle_left: false,
            paddle_right: false,
            bubble_time: 0,
            hurt_time: 0,
            hurt_dir: 1,
            damage: 0.0,
            paddle_positions: [0.0; 2],
            out_of_control_ticks: 0.0,
            delta_rotation: 0.0,
            water_level: 0.0,
            land_friction: 0.0,
            last_yd: 0.0,
            above_bubble_column: false,
            bubble_column_down: false,
            items,
            loot_table: None,
            loot_table_seed: 0,
            leash: None,
        })
    }

    /// True for `AbstractChestBoat` (has the 27-slot container).
    pub fn is_chest(&self) -> bool {
        !self.items.is_empty()
    }

    /// True for `Raft`/`ChestRaft` (bamboo) — `rideHeight` differs. Match on the
    /// path only: the `minecraft:` namespace itself contains `raft`, so a plain
    /// `contains("raft")` marks every boat a raft.
    pub fn is_raft(&self) -> bool {
        let path = self.type_name().rsplit(':').next().unwrap_or_default();
        path.ends_with("_raft")
    }

    /// `AbstractBoat.getMaxPassengers` — 2 plain, 1 chest
    /// (`AbstractBoat`, `AbstractChestBoat`).
    pub fn max_passengers(&self) -> usize {
        if self.is_chest() { 1 } else { 2 }
    }

    /// `Boat.rideHeight` / `Raft.rideHeight` (`Boat`,
    /// `Raft`).
    pub fn ride_height(&self, height: f32) -> f64 {
        if self.is_raft() {
            height as f64 * 0.888_888_9
        } else {
            height as f64 / 3.0
        }
    }

    /// `AbstractChestBoat.getSinglePassengerXOffset` = 0.15, plain 0.0
    /// (`AbstractBoat`, `AbstractChestBoat`).
    pub fn single_passenger_x_offset(&self) -> f32 {
        if self.is_chest() { 0.15 } else { 0.0 }
    }

    /// `EntityType` name (`minecraft:oak_boat`).
    pub fn type_name(&self) -> &'static str {
        mc_data::registry::entry_name("minecraft:entity_type", self.type_id as i32)
            .unwrap_or("minecraft:oak_boat")
    }

    /// `VehicleEntity`(8-10) + `AbstractBoat`(11-13) synched data.
    pub fn metadata(&self, out: &mut MetaOut) {
        out.push(EntityDataItem::new(8, EntityDataValue::Int(self.hurt_time)));
        out.push(EntityDataItem::new(9, EntityDataValue::Int(self.hurt_dir)));
        out.push(EntityDataItem::new(10, EntityDataValue::Float(self.damage)));
        out.push(EntityDataItem::new(11, EntityDataValue::Boolean(self.paddle_left)));
        out.push(EntityDataItem::new(12, EntityDataValue::Boolean(self.paddle_right)));
        out.push(EntityDataItem::new(13, EntityDataValue::Int(self.bubble_time)));
    }
}

/// Which `AbstractMinecart` subclass a [`MinecartData`] carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinecartKind {
    /// `Minecart` — rideable, 1 passenger.
    Rideable,
    /// `MinecartChest` — 27 slots.
    Chest,
    /// `MinecartFurnace` — fuel push.
    Furnace,
    /// `MinecartHopper` — 5 slots + item suction.
    Hopper,
    /// `MinecartCommandBlock` — a `BaseCommandBlock` that an
    /// activated (powered) activator rail runs
    /// (`MinecartCommandBlock`).
    CommandBlock,
    /// `MinecartSpawner` — a `BaseSpawner` ticking at the
    /// cart's position (`MinecartSpawner`).
    Spawner,
    /// `MinecartTNT` — a `Minecart`-shaped cart whose only own state is the
    /// fuse (`MinecartTNT`); the synched data is the shared
    /// `VehicleEntity`/`AbstractMinecart` set (`EntityData` ids 8-12), so it
    /// carries a [`MinecartData`] like every other cart.
    Tnt,
}

impl MinecartKind {
    pub fn of(type_name: &str) -> Option<Self> {
        match type_name.strip_prefix("minecraft:").unwrap_or(type_name) {
            "minecart" => Some(MinecartKind::Rideable),
            "chest_minecart" => Some(MinecartKind::Chest),
            "furnace_minecart" => Some(MinecartKind::Furnace),
            "hopper_minecart" => Some(MinecartKind::Hopper),
            "command_block_minecart" => Some(MinecartKind::CommandBlock),
            "spawner_minecart" => Some(MinecartKind::Spawner),
            "tnt_minecart" => Some(MinecartKind::Tnt),
            _ => None,
        }
    }

    /// `AbstractMinecartContainer.getContainerSize` (36 base is overridden:
    /// chest 27, hopper 5) — `MinecartChest`,
    /// `MinecartHopper`; the rideable/furnace carts carry none.
    pub fn container_size(self) -> usize {
        match self {
            MinecartKind::Chest => 27,
            MinecartKind::Hopper => 5,
            MinecartKind::Rideable
            | MinecartKind::Furnace
            | MinecartKind::CommandBlock
            | MinecartKind::Spawner
            | MinecartKind::Tnt => 0,
        }
    }

    /// `AbstractMinecart.getDefaultDisplayOffset` — 6 base, chest 8,
    /// hopper 1 (`MinecartChest`, `MinecartHopper`).
    pub fn default_display_offset(self) -> i32 {
        match self {
            MinecartKind::Chest => 8,
            MinecartKind::Hopper => 1,
            _ => 6,
        }
    }

    /// `AbstractMinecart.isRideable` — only the plain `Minecart`.
    pub fn is_rideable(self) -> bool {
        matches!(self, MinecartKind::Rideable)
    }

    /// `AbstractMinecart.isFurnace`.
    pub fn is_furnace(self) -> bool {
        matches!(self, MinecartKind::Furnace)
    }

    /// True when the cart implements `ContainerEntity` (chest/hopper).
    pub fn is_container(self) -> bool {
        self.container_size() > 0
    }

    /// The drop item name — `getDropItem` per subclass; the entity and item
    /// registry names agree for every cart.
    pub fn drop_item_name(self) -> &'static str {
        match self {
            MinecartKind::Rideable => "minecraft:minecart",
            MinecartKind::Chest => "minecraft:chest_minecart",
            MinecartKind::Furnace => "minecraft:furnace_minecart",
            MinecartKind::Hopper => "minecraft:hopper_minecart",
            // `Items.MINECART` for both special carts
            // (`getDropItem`, `MinecartCommandBlock`,
            // `MinecartSpawner`).
            MinecartKind::CommandBlock | MinecartKind::Spawner => "minecraft:minecart",
            // `MinecartTNT.getDropItem` returns `Items.TNT_MINECART`
            // (`MinecartTNT`).
            MinecartKind::Tnt => "minecraft:tnt_minecart",
        }
    }
}

/// `MinecartFurnace.FUEL_TICKS_PER_ITEM` (`MinecartFurnace`).
pub const FURNACE_FUEL_TICKS_PER_ITEM: i32 = 3600;
/// `MinecartFurnace.MAX_FUEL_TICKS` (`MinecartFurnace`).
pub const FURNACE_MAX_FUEL_TICKS: i32 = 32000;

/// `AbstractMinecart` + subclass state.
pub struct MinecartData {
    /// `minecraft:entity_type` protocol id.
    pub type_id: u16,
    pub kind: MinecartKind,
    /// `VehicleEntity` synched triple (ids 8-10).
    pub hurt_time: i32,
    pub hurt_dir: i32,
    pub damage: f32,
    /// `AbstractMinecart.flipped` (`AbstractMinecart`).
    pub flipped: bool,
    /// `AbstractMinecart.onRails` — plain field, set by the behavior tick.
    pub on_rails: bool,
    /// Authoritative feet Y (`Entity.position().y`): the store keeps the
    /// physics center in `Entity.pos`, and `center = feet + half` cannot
    /// represent every feet value — the ULP doubles when the center crosses
    /// the binade at 64.0, so `(63.96 + half) - half` is one ULP off
    /// `63.96`. Vanilla stores the feet position itself, so the minecart
    /// move paths keep it here and derive the center from it. `None` until
    /// a minecart move (or probe placement) writes it; readers then fall
    /// back to `center - half`.
    pub feet_y: Option<f64>,
    /// `DATA_ID_CUSTOM_DISPLAY_BLOCK` (11) — unset unless data-driven.
    pub display_block: Option<u16>,
    /// `DATA_ID_DISPLAY_OFFSET` (12).
    pub display_offset: i32,
    /// `AbstractMinecartContainer.itemStacks` (`chest`: 27, `hopper`: 5).
    pub items: Vec<ItemStack>,
    /// `AbstractMinecartContainer.lootTable` — worldgen writes it on
    /// the abandoned-mineshaft chest cart (`MineShaftCorridor.createChest`)
    /// and the first access rolls it (`ContainerEntity`).
    pub loot_table: Option<String>,
    /// `AbstractMinecartContainer.lootTableSeed`.
    pub loot_table_seed: i64,
    /// `MinecartHopper.enabled` (default true).
    pub enabled: bool,
    /// `MinecartHopper.suckCooldown` — `Hopper`-side cooldown gate (vanilla
    /// keeps it on the block-entity helper; the port keeps the field for the
    /// tick loop).
    pub suck_cooldown: i32,
    /// `MinecartFurnace.fuel` (0..=32000).
    pub fuel: i32,
    /// `MinecartFurnace.push`.
    pub push_x: f64,
    pub push_z: f64,
    /// `MinecartCommandBlock.commandBlock` (`MinecartCommandBlock`)
    /// — `Some` only for [`MinecartKind::CommandBlock`].
    pub command_block: Option<Box<CommandBlockData>>,
    /// `MinecartSpawner.spawner` (`MinecartSpawner`)
    /// — `Some` only for [`MinecartKind::Spawner`].
    pub spawner: Option<Box<SpawnerMinecartData>>,
}

impl MinecartData {
    /// A fresh `MinecartTNT` cart state: the `AbstractMinecart` synched set
    /// with `Blocks.TNT` as its default display block
    /// (`MinecartTNT`).
    pub fn tnt() -> Self {
        Self::new("minecraft:tnt_minecart").expect("tnt_minecart is a registered entity type")
    }

    pub fn new(type_name: &str) -> Option<Self> {
        let kind = MinecartKind::of(type_name)?;
        let type_id = mc_data::registry::protocol_id("minecraft:entity_type", type_name)? as u16;
        Some(Self {
            type_id,
            kind,
            hurt_time: 0,
            hurt_dir: 1,
            damage: 0.0,
            flipped: false,
            on_rails: false,
            feet_y: None,
            display_block: None,
            display_offset: kind.default_display_offset(),
            items: if kind.container_size() > 0 {
                vec![empty_stack(); kind.container_size()]
            } else {
                Vec::new()
            },
            loot_table: None,
            loot_table_seed: 0,
            enabled: true,
            suck_cooldown: 0,
            fuel: 0,
            push_x: 0.0,
            push_z: 0.0,
            command_block: matches!(kind, MinecartKind::CommandBlock)
                .then(CommandBlockData::default)
                .map(Box::new),
            spawner: matches!(kind, MinecartKind::Spawner)
                .then(SpawnerMinecartData::default)
                .map(Box::new),
        })
    }

    pub fn type_name(&self) -> &'static str {
        mc_data::registry::entry_name("minecraft:entity_type", self.type_id as i32)
            .unwrap_or("minecraft:minecart")
    }

    /// True when this cart carries a container.
    pub fn is_container(&self) -> bool {
        !self.items.is_empty()
    }

    /// `MinecartFurnace.hasFuel` — synched `DATA_ID_FUEL` (13) is
    /// `fuel > 0` (`MinecartFurnace`).
    pub fn has_fuel(&self) -> bool {
        self.fuel > 0
    }

    /// `VehicleEntity`(8-10) + `AbstractMinecart`(11-12) + the furnace's
    /// `DATA_ID_FUEL`(13) synched data.
    pub fn metadata(&self, out: &mut MetaOut) {
        out.push(EntityDataItem::new(8, EntityDataValue::Int(self.hurt_time)));
        out.push(EntityDataItem::new(9, EntityDataValue::Int(self.hurt_dir)));
        out.push(EntityDataItem::new(10, EntityDataValue::Float(self.damage)));
        let display = self
            .display_block
            .and_then(mc_data::block::BlockState::from_id)
            .or_else(|| self.default_display_state());
        out.push(EntityDataItem::new(11, EntityDataValue::OptionalBlockState(display)));
        out.push(EntityDataItem::new(12, EntityDataValue::Int(self.display_offset)));
        if self.kind.is_furnace() {
            out.push(EntityDataItem::new(13, EntityDataValue::Boolean(self.has_fuel())));
        }
        // exactly one kind, so the furnace's 13 and these never
        // co-emit).
        if self.kind == MinecartKind::CommandBlock {
            let cb = self.command_block.as_deref();
            out.push(EntityDataItem::new(
                CB_META_COMMAND,
                EntityDataValue::String(cb.map(|c| c.command.clone()).unwrap_or_default()),
            ));
            out.push(EntityDataItem::new(
                CB_META_LAST_OUTPUT,
                EntityDataValue::Component(Box::new(
                    cb.map(|c| c.last_output_or_empty()).unwrap_or_default(),
                )),
            ));
        }
    }

    /// `getDefaultDisplayBlockState` per subclass
    /// (`MinecartChest` chest[facing=north],
    /// `MinecartFurnace` furnace[facing=north,lit],
    /// `MinecartHopper` hopper).
    fn default_display_state(&self) -> Option<mc_data::block::BlockState> {
        let props: &[(&str, &str)] = match self.kind {
            MinecartKind::Chest => &[("facing", "north")],
            MinecartKind::Furnace => &[
                ("facing", "north"),
                ("lit", if self.has_fuel() { "true" } else { "false" }),
            ],
            MinecartKind::Hopper => &[],
            // `MinecartCommandBlock.getDefaultDisplayBlockState`
            //  — the command block itself is the
            // display block.
            MinecartKind::CommandBlock => &[("conditional", "false")],
            // `MinecartSpawner.getDefaultDisplayBlockState`
            //  — a plain spawner.
            MinecartKind::Spawner => &[],
            // `MinecartTNT.getDefaultDisplayBlockState` is
            // `Blocks.TNT.defaultBlockState()` (`MinecartTNT`).
            MinecartKind::Tnt => &[],
            MinecartKind::Rideable => return None,
        };
        let name = match self.kind {
            MinecartKind::Chest => "minecraft:chest",
            MinecartKind::Furnace => "minecraft:furnace",
            MinecartKind::Hopper => "minecraft:hopper",
            MinecartKind::Rideable => return None,
            // `Blocks.COMMAND_BLOCK.defaultBlockState()`.
            MinecartKind::CommandBlock => "minecraft:command_block",
            // `Blocks.SPAWNER.defaultBlockState()`.
            MinecartKind::Spawner => "minecraft:spawner",
            MinecartKind::Tnt => "minecraft:tnt",
        };
        let mut state = mc_data::block::Block::from_name(name)?.default_state();
        for (k, v) in props {
            state = beichen_world::blocks::set(state, k, v);
        }
        Some(state)
    }
}
// ---------------------------------------------------------------------------
// `MinecartCommandBlock` (`minecart
// MinecartCommandBlock`)
// ---------------------------------------------------------------------------

/// The cart's `BaseCommandBlock` (`BaseCommandBlock`) —
/// the command-block half of `MinecartCommandBlock`. The
/// `CloseableCommandBlockSource` feedback pass is the tick's
/// [`crate::server`] job (it needs the dispatcher), so the port
/// keeps the persistent fields and the result bookkeeping only.
#[derive(Clone, Debug)]
pub struct CommandBlockData {
    /// `BaseCommandBlock.command`.
    pub command: String,
    /// `BaseCommandBlock.successCount`.
    pub success_count: i32,
    /// `BaseCommandBlock.trackOutput` (default true).
    pub track_output: bool,
    /// `BaseCommandBlock.lastOutput` (`getLastOutput` reads
    /// `CommonComponents.EMPTY` when null — stored as `None`).
    pub last_output: Option<mc_protocol::text::Text>,
    /// `BaseCommandBlock.customName` (`getName` reads
    /// `DEFAULT_NAME` = `"@"` when null).
    pub custom_name: Option<mc_protocol::text::Text>,
    /// `BaseCommandBlock.updateLastExecution` (default true).
    pub update_last_execution: bool,
    /// `BaseCommandBlock.lastExecution` (`-1` = never run).
    pub last_execution: i64,
    /// `MinecartCommandBlock.lastActivated` (`MinecartCommandBlock`)
    /// — the 4-tick activation throttle (`ACTIVATION_DELAY` = 4).
    pub last_activated: i32,
}

impl Default for CommandBlockData {
    /// `BaseCommandBlock` field initializers + `defineSynchedData`
    /// defaults (`MinecartCommandBlock`).
    fn default() -> Self {
        Self {
            command: String::new(),
            success_count: 0,
            track_output: true,
            last_output: None,
            custom_name: None,
            update_last_execution: true,
            last_execution: -1,
            // `private int lastActivated;` (`MinecartCommandBlock`): starts at 0, so the first
            // activation waits for `tickCount >= 4`.
            last_activated: 0,
        }
    }
}

impl CommandBlockData {
    /// `BaseCommandBlock.setCommand` — also resets the
    /// success count.
    pub fn set_command(&mut self, command: String) {
        self.command = command;
        self.success_count = 0;
    }

    /// `BaseCommandBlock.getLastOutput` — the wire form
    /// of the synched `DATA_ID_LAST_OUTPUT` (always a component).
    pub fn last_output_or_empty(&self) -> mc_protocol::text::Text {
        self.last_output
            .clone()
            .unwrap_or_else(mc_protocol::text::Text::default)
    }
}

/// `MinecartCommandBlock` metadata ids past the shared cart ids
/// (8-12): `DATA_ID_COMMAND_NAME` (13) + `DATA_ID_LAST_OUTPUT`
/// (14) (`MinecartCommandBlock`).
pub const CB_META_COMMAND: u8 = 13;
pub const CB_META_LAST_OUTPUT: u8 = 14;

// ---------------------------------------------------------------------------
// `MinecartSpawner` (`minecart
// MinecartSpawner`)
// ---------------------------------------------------------------------------

/// The cart's `BaseSpawner` (`BaseSpawner`) — the spawner half
/// of `MinecartSpawner`. The driver (`serverTick`) lives in
/// `beichen_server::gameplay::vehicle::minecart`; this is the
/// persisted state, mirroring `beichen_world::spawner::Spawner`
/// with the cart-relative `blockPosition()` = the cart's feet cell.
#[derive(Clone, Debug)]
pub struct SpawnerMinecartData {
    /// `BaseSpawner` plain state (`beichen_world::spawner::Spawner`).
    pub spawner: beichen_world::spawner::Spawner,
}

impl Default for SpawnerMinecartData {
    fn default() -> Self {
        Self {
            spawner: beichen_world::spawner::Spawner::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BoatData;

    /// The 26.x poplar boats need no poplar-specific code: both resolve
    /// through the generic entity_type registry path, the chest variant
    /// is detected by name (27 slots, one passenger), and neither is a
    /// raft (plain-boat ride height / two passengers for the open boat).
    #[test]
    fn poplar_boats_resolve_through_the_generic_path() {
        let plain = BoatData::new("minecraft:poplar_boat").expect("poplar_boat BoatData");
        assert!(!plain.is_chest());
        assert!(!plain.is_raft());
        assert_eq!(plain.max_passengers(), 2);
        assert_eq!(plain.type_name(), "minecraft:poplar_boat");

        let chest = BoatData::new("minecraft:poplar_chest_boat").expect("poplar_chest_boat BoatData");
        assert!(chest.is_chest());
        assert!(!chest.is_raft());
        assert_eq!(chest.items.len(), 27);
        assert_eq!(chest.max_passengers(), 1);
        assert_eq!(chest.type_name(), "minecraft:poplar_chest_boat");

        assert!(BoatData::new("minecraft:poplar_raft").is_none());
    }
}
