//! Native atomic `ItemStackRequest` executor directly on `beichen-menu`'s
//! real [`Inventory`] and [`Menu`].
//!
//! Instead of translating Bedrock `ItemStackRequest` actions into synthetic
//! Java `ContainerClick` packets (which loses atomicity and creates ghost items),
//! this module maps Bedrock container IDs and slot indices directly onto
//! `Menu`/`Inventory` slots, runs every action in a request inside an atomic
//! snapshot/rollback transaction, invokes the real `menus::slots_changed`,
//! `menus::on_take`, `menus::slot_may_place_menu`, `menus::slot_may_pickup_menu`,
//! and `menus::set_item_name` rules, and returns the exact `ItemStackResponse`.

use std::collections::{HashMap, HashSet, VecDeque};

use mc_data::components as comp;
use mc_protocol::item::{DataComponent, ItemStack};

use crate::click::MenuCtx;
use crate::{
    damage, empty_stack, is_stackable, menus, same_item_same_components, slot_get, slot_item,
    slot_max_stack, slot_set, to_slot, Backing, Inventory, Menu, MenuKind, SlotKind,
};

/// Bedrock `ContainerEnumName` container identifiers used by `ItemStackRequest`
/// and `ItemStackResponse` (exact Bedrock `1.26.65` / protocol `2225` values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BedrockContainer {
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

impl BedrockContainer {
    /// Decode a Bedrock `FullContainerName.ContainerID` wire byte without silently
    /// aliasing unknown containers to `Inventory`.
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

/// Slot reference inside an `ItemStackRequest` action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackSlotRef {
    pub container: BedrockContainer,
    pub slot: u8,
    pub stack_network_id: i32,
    pub dynamic_container_id: Option<u32>,
}

/// One atomic action inside a Bedrock `ItemStackRequest`.
#[derive(Debug, Clone, PartialEq)]
pub enum StackAction {
    Take {
        count: u8,
        src: StackSlotRef,
        dst: StackSlotRef,
    },
    Place {
        count: u8,
        src: StackSlotRef,
        dst: StackSlotRef,
    },
    Swap {
        src: StackSlotRef,
        dst: StackSlotRef,
    },
    Drop {
        count: u8,
        src: StackSlotRef,
        randomly: bool,
    },
    Destroy {
        count: u8,
        src: StackSlotRef,
    },
    Consume {
        count: u8,
        src: StackSlotRef,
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
        resolved_item: Option<ItemStack>,
    },
    CraftResultsDeprecated {
        results: Vec<ItemStack>,
        times_crafted: u8,
    },
    /// `CreateStackRequestAction` (ID 8): selects/acknowledges a staged result slot (e.g. remainder item).
    Create {
        results_slot: u8,
    },
    /// `CraftRecipeOptionalStackRequestAction` (ID 15): Anvil rename/repair & Cartography table craft.
    CraftRecipeOptional {
        recipe_network_id: u32,
        filter_string_index: i32,
    },
    /// `CraftGrindstoneRecipeStackRequestAction` (ID 16): Grindstone repair / disenchant + XP award.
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
}

/// One Bedrock `ItemStackRequest` transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct StackRequest {
    pub request_id: i32,
    pub actions: Vec<StackAction>,
    pub filter_strings: Vec<String>,
}

/// Result status for an executed `StackRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StackResponseStatus {
    Ok = 0,
    Error = 1,
}

/// Updated slot entry returned in a `StackResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct StackResponseSlot {
    pub slot: u8,
    pub hotbar_slot: u8,
    pub count: u8,
    pub stack_network_id: i32,
    pub custom_name: String,
    pub durability_correction: i32,
    pub item: Option<ItemStack>,
}

/// Per-container slot updates returned in a `StackResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct StackResponseContainer {
    pub container: BedrockContainer,
    pub dynamic_container_id: Option<u32>,
    pub slots: Vec<StackResponseSlot>,
}

/// Authoritative response to one `StackRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct StackResponse {
    pub status: StackResponseStatus,
    pub request_id: i32,
    pub containers: Vec<StackResponseContainer>,
    /// Deduplicated `(BedrockContainer, u8)` slots touched or rejected by this request.
    /// On [`StackResponseStatus::Error`], always includes all request `src`/`dst` slots
    /// (plus any resolved owning bundle slots) and `(BedrockContainer::Cursor, 0)` so
    /// the server can unconditionally flush authoritative `InventorySlot` packets.
    pub touched_slots: Vec<(BedrockContainer, u8)>,
}

/// Resolved target inside `Menu` / `Inventory` for a Bedrock container+slot pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedSlot {
    /// Index into `menu.slots`.
    MenuSlot(usize),
    /// Direct flat index into `inv.slots` (0..46), used when a Bedrock player
    /// references armor/offhand while another menu is open.
    DirectInv(usize),
    /// The cursor (`menu.carried` / `inv.carried`).
    Cursor,
    /// Temporary `CreatedOutput` slot (backed by the menu's result slot when
    /// applicable, or by the request-local creative/crafted output buffer).
    CreatedOutput(Option<usize>),
}

/// Map a Bedrock `(container, slot)` pair directly to a [`ResolvedSlot`] on the
/// active `menu`.
pub fn resolve_slot(menu: &Menu, container: BedrockContainer, slot: u8) -> Option<ResolvedSlot> {
    let s = slot as usize;
    match container {
        BedrockContainer::Cursor => (s == 0).then_some(ResolvedSlot::Cursor),

        BedrockContainer::Hotbar => {
            if s >= 9 {
                return None;
            }
            let flat = Inventory::items_slot(s);
            Some(find_inv_slot_in_menu(menu, flat))
        }

        BedrockContainer::HotbarAndInventory => {
            if s >= 36 {
                return None;
            }
            let flat = Inventory::items_slot(s);
            Some(find_inv_slot_in_menu(menu, flat))
        }

        BedrockContainer::Inventory => {
            if s >= 36 {
                return None;
            }
            let flat = Inventory::items_slot(s);
            Some(find_inv_slot_in_menu(menu, flat))
        }

        BedrockContainer::Armor => {
            if s >= 4 {
                return None;
            }
            let flat = 5 + s;
            Some(find_inv_slot_in_menu(menu, flat))
        }

        BedrockContainer::Offhand => {
            if s > 1 {
                return None;
            }
            Some(find_inv_slot_in_menu(menu, 45))
        }

        BedrockContainer::CreatedOutput => {
            if s != 0 && s != 50 {
                return None;
            }
            let result_idx = match menu.kind {
                MenuKind::Player | MenuKind::Crafting { .. } => Some(0),
                MenuKind::Anvil { .. }
                | MenuKind::Grindstone { .. }
                | MenuKind::Cartography { .. }
                | MenuKind::Merchant { .. } => Some(2),
                MenuKind::Smithing { .. } | MenuKind::Loom { .. } => Some(3),
                MenuKind::Stonecutter { .. } => Some(1),
                _ => None,
            };
            Some(ResolvedSlot::CreatedOutput(result_idx))
        }

        BedrockContainer::CraftingInput => match menu.kind {
            MenuKind::Player => {
                // Bedrock 2x2 player crafting grid uses slots 28..=31 (accept 0..=3 as relative).
                let rel = if (28..=31).contains(&s) {
                    s - 28
                } else if s < 4 {
                    s
                } else {
                    return None;
                };
                Some(ResolvedSlot::MenuSlot(1 + rel))
            }
            MenuKind::Crafting { .. } => {
                // Bedrock 3x3 crafting table grid uses slots 32..=40 (accept 0..=8 as relative).
                let rel = if (32..=40).contains(&s) {
                    s - 32
                } else if s < 9 {
                    s
                } else {
                    return None;
                };
                Some(ResolvedSlot::MenuSlot(1 + rel))
            }
            _ => None,
        },

        BedrockContainer::CraftingOutput => match menu.kind {
            MenuKind::Player | MenuKind::Crafting { .. } => Some(ResolvedSlot::MenuSlot(0)),
            _ => None,
        },

        BedrockContainer::Container => match menu.kind {
            MenuKind::Chest { .. }
            | MenuKind::Shulker { .. }
            | MenuKind::EnderChest { .. }
            | MenuKind::EntityChest { .. }
            | MenuKind::EntityHopper { .. }
            | MenuKind::Hopper { .. }
            | MenuKind::Dispenser { .. }
            | MenuKind::Crafter { .. }
            | MenuKind::Gui { .. }
            | MenuKind::FreeGui { .. }
            | MenuKind::TeamInventory { .. }
            | MenuKind::MountInventory { .. } => {
                (s < menu.locals.len()).then_some(ResolvedSlot::MenuSlot(s))
            }
            _ => None,
        },

        BedrockContainer::Barrel => match menu.kind {
            MenuKind::Chest { .. } => (s < menu.locals.len()).then_some(ResolvedSlot::MenuSlot(s)),
            _ => None,
        },

        BedrockContainer::ShulkerBox => match menu.kind {
            MenuKind::Shulker { .. } => (s < menu.locals.len()).then_some(ResolvedSlot::MenuSlot(s)),
            _ => None,
        },

        BedrockContainer::Crafter => match menu.kind {
            // Crafter 3x3 grid is locals 0..9 (local 9 is the read-only preview output).
            MenuKind::Crafter { .. } => (s < 9 && s < menu.locals.len()).then_some(ResolvedSlot::MenuSlot(s)),
            _ => None,
        },

        BedrockContainer::HorseEquip => match menu.kind {
            // MountInventory locals: 0=saddle, 1=armor/carpet, 2..=storage.
            MenuKind::MountInventory { .. } => (s < menu.locals.len()).then_some(ResolvedSlot::MenuSlot(s)),
            _ => None,
        },

        BedrockContainer::FurnaceIngredient
        | BedrockContainer::BlastFurnaceIngredient
        | BedrockContainer::SmokerIngredient => {
            matches!(menu.kind, MenuKind::Furnace { .. })
                .then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::FurnaceFuel => {
            matches!(menu.kind, MenuKind::Furnace { .. })
                .then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::FurnaceResult => {
            matches!(menu.kind, MenuKind::Furnace { .. })
                .then_some(ResolvedSlot::MenuSlot(2))
        }

        BedrockContainer::AnvilInput => {
            matches!(menu.kind, MenuKind::Anvil { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::AnvilMaterial => {
            matches!(menu.kind, MenuKind::Anvil { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::AnvilResult => {
            matches!(menu.kind, MenuKind::Anvil { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }

        BedrockContainer::EnchantingInput => {
            matches!(menu.kind, MenuKind::Enchant { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::EnchantingMaterial => {
            matches!(menu.kind, MenuKind::Enchant { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }

        BedrockContainer::GrindstoneInput => {
            matches!(menu.kind, MenuKind::Grindstone { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::GrindstoneAdditional => {
            matches!(menu.kind, MenuKind::Grindstone { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::GrindstoneResult => {
            matches!(menu.kind, MenuKind::Grindstone { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }

        BedrockContainer::StonecutterInput => {
            matches!(menu.kind, MenuKind::Stonecutter { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::StonecutterResult => {
            matches!(menu.kind, MenuKind::Stonecutter { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }

        BedrockContainer::LoomInput => {
            matches!(menu.kind, MenuKind::Loom { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::LoomDye => {
            matches!(menu.kind, MenuKind::Loom { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::LoomMaterial => {
            matches!(menu.kind, MenuKind::Loom { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }
        BedrockContainer::LoomResult => {
            matches!(menu.kind, MenuKind::Loom { .. }).then_some(ResolvedSlot::MenuSlot(3))
        }

        BedrockContainer::BrewingInput => {
            // Java BrewingStandMenu: 0..2 bottles, 3 ingredient, 4 blaze fuel.
            matches!(menu.kind, MenuKind::Brewing { .. }).then_some(ResolvedSlot::MenuSlot(3))
        }
        BedrockContainer::BrewingResult => {
            if !matches!(menu.kind, MenuKind::Brewing { .. }) {
                return None;
            }
            // Bedrock bottle slots are 1..=3 (accept 0..=2 relative).
            let bottle = if (1..=3).contains(&s) {
                s - 1
            } else if s < 3 {
                s
            } else {
                return None;
            };
            Some(ResolvedSlot::MenuSlot(bottle))
        }
        BedrockContainer::BrewingFuel => {
            matches!(menu.kind, MenuKind::Brewing { .. }).then_some(ResolvedSlot::MenuSlot(4))
        }

        BedrockContainer::SmithingTableTemplate => {
            matches!(menu.kind, MenuKind::Smithing { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::SmithingTableInput => {
            matches!(menu.kind, MenuKind::Smithing { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::SmithingTableMaterial => {
            matches!(menu.kind, MenuKind::Smithing { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }
        BedrockContainer::SmithingTableResult => {
            matches!(menu.kind, MenuKind::Smithing { .. }).then_some(ResolvedSlot::MenuSlot(3))
        }

        BedrockContainer::BeaconPayment => {
            matches!(menu.kind, MenuKind::Beacon { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }

        BedrockContainer::CartographyInput => {
            matches!(menu.kind, MenuKind::Cartography { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::CartographyAdditional => {
            matches!(menu.kind, MenuKind::Cartography { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::CartographyResult => {
            matches!(menu.kind, MenuKind::Cartography { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }

        BedrockContainer::TradeIngredient1 | BedrockContainer::Trade2Ingredient1 => {
            matches!(menu.kind, MenuKind::Merchant { .. }).then_some(ResolvedSlot::MenuSlot(0))
        }
        BedrockContainer::TradeIngredient2 | BedrockContainer::Trade2Ingredient2 => {
            matches!(menu.kind, MenuKind::Merchant { .. }).then_some(ResolvedSlot::MenuSlot(1))
        }
        BedrockContainer::TradeResult | BedrockContainer::Trade2Result => {
            matches!(menu.kind, MenuKind::Merchant { .. }).then_some(ResolvedSlot::MenuSlot(2))
        }

        BedrockContainer::Dynamic => None,
    }
}

fn find_inv_slot_in_menu(menu: &Menu, flat: usize) -> ResolvedSlot {
    if let Some(idx) = menu
        .slots
        .iter()
        .position(|ms| ms.backing == Backing::Inv(flat))
    {
        ResolvedSlot::MenuSlot(idx)
    } else {
        ResolvedSlot::DirectInv(flat)
    }
}

/// Per-player monotonic `stack_network_id` generator for Bedrock `ItemStackResponse`.
#[derive(Debug, Clone)]
pub struct StackNetworkIdGen {
    next: i32,
}

impl Default for StackNetworkIdGen {
    fn default() -> Self {
        Self { next: 1 }
    }
}

impl StackNetworkIdGen {
    pub fn new(start: i32) -> Self {
        Self {
            next: if start <= 0 { 1 } else { start },
        }
    }

    pub fn peek_next(&self) -> i32 {
        self.next
    }

    pub fn alloc(&mut self) -> i32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        if self.next <= 0 {
            self.next = 1;
        }
        id
    }
}

/// Maximum age in server ticks (20 TPS => 250 ms) that a recently rotated
/// `stack_network_id` remains valid in the latency grace ring when the live
/// item stack fingerprint is unchanged.
pub const GRACE_RING_TTL_TICKS: u64 = 5;

/// Number of recently rotated `stack_network_id` entries retained per slot.
pub const GRACE_RING_DEPTH: usize = 2;

/// Maximum distinct canonical slot keys tracked per session before expired
/// entries are pruned.
pub const MAX_TRACKED_SLOTS: usize = 256;

/// Maximum virtual slots inside a Bedrock `Dynamic` (`63`) bundle container.
pub const BUNDLE_DYNAMIC_MAX_SLOTS: u8 = 64;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

#[inline]
fn fnv_write(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

/// Compute a deterministic, non-mutating 64-bit fingerprint over an [`ItemStack`]'s
/// `(item_id, count, components)` — including added, removed, and opaque patch entries.
///
/// Order-independent with respect to patch insertion order so any two stacks where
/// [`crate::stacks_match`] holds always produce the same fingerprint.
pub fn item_fingerprint(stack: &ItemStack) -> u64 {
    let mut h = FNV_OFFSET_BASIS;
    if stack.is_empty() {
        fnv_write(&mut h, &[0u8; 6]);
        return h;
    }
    fnv_write(&mut h, &stack.item.0.to_le_bytes());
    fnv_write(&mut h, &stack.count.to_le_bytes());

    if stack.patch.is_empty() {
        fnv_write(&mut h, &[0u8]);
        return h;
    }
    fnv_write(&mut h, &[1u8]);

    let added = stack.patch.added();
    if !added.is_empty() {
        fnv_write(&mut h, &[0xA1]);
        fnv_write(&mut h, &(added.len() as u32).to_le_bytes());
        let mut order: Vec<usize> = (0..added.len()).collect();
        if order.len() > 1 {
            order.sort_unstable_by_key(|&i| added[i].0);
        }
        let mut scratch = Vec::new();
        for idx in order {
            let (id, val) = &added[idx];
            fnv_write(&mut h, &id.to_le_bytes());
            if val.is_network_synced() {
                scratch.clear();
                val.encode_typed(*id, &mut scratch);
                fnv_write(&mut h, &[1u8]);
                fnv_write(&mut h, &(scratch.len() as u32).to_le_bytes());
                fnv_write(&mut h, &scratch);
            } else {
                let dbg = format!("{val:?}");
                fnv_write(&mut h, &[2u8]);
                fnv_write(&mut h, &(dbg.len() as u32).to_le_bytes());
                fnv_write(&mut h, dbg.as_bytes());
            }
        }
    }

    let removed = stack.patch.removed();
    if !removed.is_empty() {
        fnv_write(&mut h, &[0xB2]);
        fnv_write(&mut h, &(removed.len() as u32).to_le_bytes());
        let mut sorted: Vec<i32> = removed.to_vec();
        if sorted.len() > 1 {
            sorted.sort_unstable();
        }
        for id in sorted {
            fnv_write(&mut h, &id.to_le_bytes());
        }
    }

    let opaque = stack.patch.opaque();
    if !opaque.is_empty() {
        fnv_write(&mut h, &[0xC3]);
        fnv_write(&mut h, &(opaque.len() as u32).to_le_bytes());
        let mut order: Vec<usize> = (0..opaque.len()).collect();
        if order.len() > 1 {
            order.sort_unstable_by(|&a, &b| opaque[a].0.cmp(&opaque[b].0));
        }
        for idx in order {
            let (k, tag) = &opaque[idx];
            fnv_write(&mut h, &(k.len() as u32).to_le_bytes());
            fnv_write(&mut h, k.as_bytes());
            let dbg = format!("{tag:?}");
            fnv_write(&mut h, &(dbg.len() as u32).to_le_bytes());
            fnv_write(&mut h, dbg.as_bytes());
        }
    }

    h
}

/// Normalize aliased Bedrock container+slot coordinates to a single canonical key
/// so `Hotbar(0)`, `Inventory(0)`, and `HotbarAndInventory(0)` share the same
/// grace ring and bundle binding identity.
pub fn canonical_slot_key(container: BedrockContainer, slot: u8) -> (BedrockContainer, u8) {
    match container {
        BedrockContainer::Hotbar | BedrockContainer::Inventory | BedrockContainer::HotbarAndInventory => {
            (BedrockContainer::HotbarAndInventory, slot)
        }
        BedrockContainer::Cursor => (BedrockContainer::Cursor, 0),
        BedrockContainer::Offhand => (BedrockContainer::Offhand, 0),
        BedrockContainer::CraftingInput => {
            let rel = if (28..=31).contains(&slot) {
                slot - 28
            } else if (32..=40).contains(&slot) {
                slot - 32
            } else {
                slot
            };
            (BedrockContainer::CraftingInput, rel)
        }
        BedrockContainer::CraftingOutput => (BedrockContainer::CraftingOutput, 0),
        BedrockContainer::Barrel
        | BedrockContainer::ShulkerBox
        | BedrockContainer::Crafter
        | BedrockContainer::HorseEquip => (BedrockContainer::Container, slot),
        BedrockContainer::FurnaceIngredient
        | BedrockContainer::BlastFurnaceIngredient
        | BedrockContainer::SmokerIngredient => (BedrockContainer::FurnaceIngredient, 0),
        BedrockContainer::FurnaceFuel => (BedrockContainer::FurnaceFuel, 0),
        BedrockContainer::FurnaceResult => (BedrockContainer::FurnaceResult, 0),
        BedrockContainer::AnvilInput => (BedrockContainer::AnvilInput, 0),
        BedrockContainer::AnvilMaterial => (BedrockContainer::AnvilMaterial, 0),
        BedrockContainer::AnvilResult => (BedrockContainer::AnvilResult, 0),
        BedrockContainer::EnchantingInput => (BedrockContainer::EnchantingInput, 0),
        BedrockContainer::EnchantingMaterial => (BedrockContainer::EnchantingMaterial, 0),
        BedrockContainer::GrindstoneInput => (BedrockContainer::GrindstoneInput, 0),
        BedrockContainer::GrindstoneAdditional => (BedrockContainer::GrindstoneAdditional, 0),
        BedrockContainer::GrindstoneResult => (BedrockContainer::GrindstoneResult, 0),
        BedrockContainer::StonecutterInput => (BedrockContainer::StonecutterInput, 0),
        BedrockContainer::StonecutterResult => (BedrockContainer::StonecutterResult, 0),
        BedrockContainer::LoomInput => (BedrockContainer::LoomInput, 0),
        BedrockContainer::LoomDye => (BedrockContainer::LoomDye, 0),
        BedrockContainer::LoomMaterial => (BedrockContainer::LoomMaterial, 0),
        BedrockContainer::LoomResult => (BedrockContainer::LoomResult, 0),
        BedrockContainer::BrewingInput => (BedrockContainer::BrewingInput, 0),
        BedrockContainer::BrewingResult => {
            let rel = if (1..=3).contains(&slot) { slot - 1 } else { slot };
            (BedrockContainer::BrewingResult, rel)
        }
        BedrockContainer::BrewingFuel => (BedrockContainer::BrewingFuel, 0),
        BedrockContainer::SmithingTableTemplate => (BedrockContainer::SmithingTableTemplate, 0),
        BedrockContainer::SmithingTableInput => (BedrockContainer::SmithingTableInput, 0),
        BedrockContainer::SmithingTableMaterial => (BedrockContainer::SmithingTableMaterial, 0),
        BedrockContainer::SmithingTableResult => (BedrockContainer::SmithingTableResult, 0),
        BedrockContainer::BeaconPayment => (BedrockContainer::BeaconPayment, 0),
        BedrockContainer::CartographyInput => (BedrockContainer::CartographyInput, 0),
        BedrockContainer::CartographyAdditional => (BedrockContainer::CartographyAdditional, 0),
        BedrockContainer::CartographyResult => (BedrockContainer::CartographyResult, 0),
        BedrockContainer::TradeIngredient1 | BedrockContainer::Trade2Ingredient1 => {
            (BedrockContainer::TradeIngredient1, 0)
        }
        BedrockContainer::TradeIngredient2 | BedrockContainer::Trade2Ingredient2 => {
            (BedrockContainer::TradeIngredient2, 0)
        }
        BedrockContainer::TradeResult | BedrockContainer::Trade2Result => {
            (BedrockContainer::TradeResult, 0)
        }
        other => (other, slot),
    }
}

fn is_player_persistent_container(c: BedrockContainer) -> bool {
    matches!(
        c,
        BedrockContainer::Hotbar
            | BedrockContainer::Inventory
            | BedrockContainer::HotbarAndInventory
            | BedrockContainer::Armor
            | BedrockContainer::Offhand
    )
}

/// One entry in a slot's 2-slot latency grace ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraceRingEntry {
    pub old_stack_network_id: i32,
    pub fingerprint: u64,
    pub expires_tick: u64,
}

/// Per-slot authoritative `stack_network_id` plus 2-slot circular latency grace ring.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotNetworkIdState {
    pub current_id: i32,
    pub ring: [Option<GraceRingEntry>; GRACE_RING_DEPTH],
    pub ring_cursor: u8,
}

/// Single-source-of-truth binding from a Bedrock `Dynamic` (`63`) container ID to
/// the live owning Bundle slot inside `Inventory`/`Menu`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleSlotBinding {
    pub container: BedrockContainer,
    pub slot: u8,
    pub bundle_item_id: i32,
}

/// Maximum number of recent `(request_id, slot_key) -> server_stack_network_id` mappings
/// retained to resolve Bedrock's pipelined negative `stack_network_id` references (e.g.
/// drag-splitting or rapid shift-clicks where request `-11` references the stack created by
/// earlier request `-9` before the client receives the server's `ItemStackResponse`).
const MAX_RECENT_REQUEST_SLOTS: usize = 256;

/// Per-Bedrock-session state for `ItemStackRequest` execution:
/// - 50-250 ms latency grace ring (`GRACE_RING_TTL_TICKS = 5`, depth 2 per slot),
/// - bounded recent `(request_id, slot_key) -> server_stack_network_id` resolution table for
///   pipelined negative `stack_network_id` references (drag-splitting / rapid clicks), and
/// - single-source-of-truth `Dynamic(63)` bundle slot bindings with atomic rebind/invalidation.
#[derive(Debug, Clone, Default)]
pub struct BedrockStackSessionState {
    slot_ids: HashMap<(BedrockContainer, u8), SlotNetworkIdState>,
    recent_request_slots: VecDeque<(i32, (BedrockContainer, u8), i32)>,
    pub dynamic_bundle_map: HashMap<u32, BundleSlotBinding>,
}

impl BedrockStackSessionState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a `stack_network_id` rotation (e.g. server-pushed `InventorySlot` or placement sync).
    ///
    /// When `old_id != 0 && old_id != new_id` and `item` is non-empty, pushes
    /// `(old_id, item_fingerprint(item), current_tick + GRACE_RING_TTL_TICKS)` into
    /// the slot's 2-slot circular grace ring while updating `current_id = new_id`.
    /// When `new_id == 0` or `item.is_empty()`, clears `current_id` and the ring.
    pub fn record_slot_id_rotation(
        &mut self,
        slot_key: (BedrockContainer, u8),
        old_id: i32,
        new_id: i32,
        item: &ItemStack,
        current_tick: u64,
    ) {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        if !self.slot_ids.contains_key(&key) && self.slot_ids.len() >= MAX_TRACKED_SLOTS {
            self.prune_expired_slots(current_tick);
        }
        let entry = self.slot_ids.entry(key).or_default();
        if new_id == 0 || item.is_empty() {
            entry.current_id = 0;
            entry.ring = [None; GRACE_RING_DEPTH];
            entry.ring_cursor = 0;
            return;
        }
        if old_id != 0 && old_id != new_id {
            let fp = item_fingerprint(item);
            let expires_tick = current_tick.saturating_add(GRACE_RING_TTL_TICKS);
            if let Some(existing) = entry
                .ring
                .iter_mut()
                .flatten()
                .find(|g| g.old_stack_network_id == old_id)
            {
                existing.fingerprint = fp;
                existing.expires_tick = expires_tick;
            } else {
                let idx = (entry.ring_cursor as usize) % GRACE_RING_DEPTH;
                entry.ring[idx] = Some(GraceRingEntry {
                    old_stack_network_id: old_id,
                    fingerprint: fp,
                    expires_tick,
                });
                entry.ring_cursor = ((idx + 1) % GRACE_RING_DEPTH) as u8;
            }
        }
        entry.current_id = new_id;
    }

    /// Set a slot's authoritative `stack_network_id` directly (e.g. initial container sync
    /// or after a genuine content mutation), clearing any stale grace-ring entries.
    pub fn set_slot_network_id(&mut self, slot_key: (BedrockContainer, u8), new_id: i32) {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        let entry = self.slot_ids.entry(key).or_default();
        entry.current_id = new_id;
        entry.ring = [None; GRACE_RING_DEPTH];
        entry.ring_cursor = 0;
    }

    /// Record the authoritative server `stack_network_id` produced for `slot_key` by
    /// `request_id` (always negative for client-originated Bedrock `ItemStackRequest`s).
    ///
    /// Allows subsequent pipelined requests (such as drag-splitting across a crafting grid)
    /// that pass `stack_network_id == prior_request_id` (`< 0`) to resolve against the
    /// exact server `stack_network_id` assigned by that prior request.
    pub fn record_request_slot(
        &mut self,
        request_id: i32,
        slot_key: (BedrockContainer, u8),
        server_stack_network_id: i32,
    ) {
        if request_id >= 0 {
            return;
        }
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        if let Some(existing) = self
            .recent_request_slots
            .iter_mut()
            .rev()
            .find(|(rid, k, _)| *rid == request_id && *k == key)
        {
            existing.2 = server_stack_network_id;
            return;
        }
        if self.recent_request_slots.len() >= MAX_RECENT_REQUEST_SLOTS {
            self.recent_request_slots.pop_front();
        }
        self.recent_request_slots
            .push_back((request_id, key, server_stack_network_id));
    }

    fn resolve_pipelined_request_id(
        &self,
        client_request_id: i32,
        key: (BedrockContainer, u8),
    ) -> Option<i32> {
        self.recent_request_slots
            .iter()
            .rev()
            .find(|(rid, k, _)| *rid == client_request_id && *k == key)
            .map(|(_, _, server_id)| *server_id)
    }

    /// Return the authoritative current `stack_network_id` tracked for `slot_key`, if any.
    pub fn current_slot_network_id(&self, slot_key: (BedrockContainer, u8)) -> Option<i32> {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        self.slot_ids.get(&key).map(|s| s.current_id)
    }

    /// Return the full [`SlotNetworkIdState`] tracked for `slot_key`, if any.
    pub fn slot_state(&self, slot_key: (BedrockContainer, u8)) -> Option<&SlotNetworkIdState> {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        self.slot_ids.get(&key)
    }

    /// Whether `slot_key` is currently tracked in the session's `stack_network_id` table.
    pub fn has_tracked_slot(&self, slot_key: (BedrockContainer, u8)) -> bool {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        self.slot_ids.contains_key(&key)
    }

    /// Validate a client-supplied `stack_network_id` against the slot's live `ItemStack`.
    ///
    /// Accepts:
    /// - `client_id == 0` when `live_item.is_empty()` (or a negative pipelined `request_id`
    ///   that emptied this exact slot),
    /// - exact match with the slot's current `stack_network_id`,
    /// - a negative pipelined `request_id` (`client_id < 0`) whose recorded server ID for
    ///   this slot matches `current_id` or an unexpired grace-ring entry, OR
    /// - an unexpired grace-ring entry (`current_tick <= expires_tick`) whose
    ///   `old_stack_network_id == effective_id` AND `fingerprint == item_fingerprint(live_item)`.
    pub fn validate_stack_network_id(
        &self,
        slot_key: (BedrockContainer, u8),
        client_id: i32,
        live_item: &ItemStack,
        current_tick: u64,
    ) -> bool {
        let key = canonical_slot_key(slot_key.0, slot_key.1);
        let effective_id = if client_id < 0 {
            let Some(resolved) = self.resolve_pipelined_request_id(client_id, key) else {
                return false;
            };
            resolved
        } else {
            client_id
        };
        if live_item.is_empty() {
            return effective_id == 0;
        }
        let Some(state) = self.slot_ids.get(&key) else {
            return false;
        };
        if state.current_id != 0 && effective_id == state.current_id {
            return true;
        }
        if effective_id == 0 {
            return false;
        }
        let live_fp = item_fingerprint(live_item);
        state.ring.iter().flatten().any(|entry| {
            entry.old_stack_network_id == effective_id
                && current_tick <= entry.expires_tick
                && entry.fingerprint == live_fp
        })
    }

    /// Bind a Bedrock `Dynamic` (`63`) container ID to the live Bundle item at `(container, slot)`.
    pub fn bind_bundle(
        &mut self,
        dynamic_container_id: u32,
        container: BedrockContainer,
        slot: u8,
        bundle_item_id: i32,
    ) {
        self.dynamic_bundle_map.insert(
            dynamic_container_id,
            BundleSlotBinding {
                container,
                slot,
                bundle_item_id,
            },
        );
    }

    /// Bind `dynamic_container_id` to `(container, slot)` only if `stack` is a valid
    /// single-count Bundle item. Returns `true` if bound.
    pub fn bind_bundle_from_stack(
        &mut self,
        dynamic_container_id: u32,
        container: BedrockContainer,
        slot: u8,
        stack: &ItemStack,
    ) -> bool {
        if stack.is_empty()
            || stack.count != 1
            || !crate::bundle::is_bundle(&stack.item)
            || crate::bundle::contents_of(stack).is_none()
        {
            return false;
        }
        self.bind_bundle(dynamic_container_id, container, slot, stack.item.0 as i32);
        true
    }

    /// Look up the live [`BundleSlotBinding`] for `dynamic_container_id`.
    pub fn get_bundle_binding(&self, dynamic_container_id: u32) -> Option<BundleSlotBinding> {
        self.dynamic_bundle_map.get(&dynamic_container_id).copied()
    }

    /// Invalidate a single `dynamic_container_id` binding.
    pub fn invalidate_bundle(&mut self, dynamic_container_id: u32) -> bool {
        self.dynamic_bundle_map.remove(&dynamic_container_id).is_some()
    }

    /// Invalidate every `dynamic_container_id` bound to `(container, slot)` (canonicalized).
    pub fn invalidate_bundles_at(&mut self, container: BedrockContainer, slot: u8) {
        let target = canonical_slot_key(container, slot);
        self.dynamic_bundle_map
            .retain(|_, b| canonical_slot_key(b.container, b.slot) != target);
    }

    /// Invalidate all active `Dynamic` bundle bindings (call on death, respawn, inventory clear,
    /// or screen transition).
    pub fn invalidate_all_bundles(&mut self) {
        self.dynamic_bundle_map.clear();
    }

    /// Reset transient container-scoped state on container close: invalidates all dynamic bundle
    /// bindings and drops non-player-inventory slot IDs (including cursor).
    pub fn on_container_close(&mut self) {
        self.invalidate_all_bundles();
        self.slot_ids
            .retain(|(c, _), _| is_player_persistent_container(*c));
        self.recent_request_slots
            .retain(|(_, (c, _), _)| is_player_persistent_container(*c));
    }

    /// Full session reset (disconnect / death / respawn).
    pub fn clear_all(&mut self) {
        self.slot_ids.clear();
        self.recent_request_slots.clear();
        self.dynamic_bundle_map.clear();
    }

    fn rebind_bundle_move(
        &mut self,
        src_container: BedrockContainer,
        src_slot: u8,
        dst_container: BedrockContainer,
        dst_slot: u8,
        src_now_empty: bool,
        dst_was_empty: bool,
        new_dst: &ItemStack,
    ) {
        let src_key = canonical_slot_key(src_container, src_slot);
        let dst_key = canonical_slot_key(dst_container, dst_slot);
        let valid_full_bundle_move = src_now_empty
            && dst_was_empty
            && !new_dst.is_empty()
            && new_dst.count == 1
            && crate::bundle::is_bundle(&new_dst.item)
            && crate::bundle::contents_of(new_dst).is_some();

        let mut to_remove = Vec::new();
        for (&dyn_id, binding) in &mut self.dynamic_bundle_map {
            let b_key = canonical_slot_key(binding.container, binding.slot);
            if b_key == src_key {
                if valid_full_bundle_move && new_dst.item.0 as i32 == binding.bundle_item_id {
                    binding.container = dst_container;
                    binding.slot = dst_slot;
                } else {
                    to_remove.push(dyn_id);
                }
            } else if b_key == dst_key {
                to_remove.push(dyn_id);
            }
        }
        for dyn_id in to_remove {
            self.dynamic_bundle_map.remove(&dyn_id);
        }
    }

    fn rebind_bundle_swap(
        &mut self,
        src_container: BedrockContainer,
        src_slot: u8,
        dst_container: BedrockContainer,
        dst_slot: u8,
        new_src_stack: &ItemStack,
        new_dst_stack: &ItemStack,
    ) {
        let src_key = canonical_slot_key(src_container, src_slot);
        let dst_key = canonical_slot_key(dst_container, dst_slot);
        let mut to_remove = Vec::new();
        for (&dyn_id, binding) in &mut self.dynamic_bundle_map {
            let b_key = canonical_slot_key(binding.container, binding.slot);
            if b_key == src_key {
                if !new_dst_stack.is_empty()
                    && new_dst_stack.count == 1
                    && crate::bundle::is_bundle(&new_dst_stack.item)
                    && new_dst_stack.item.0 as i32 == binding.bundle_item_id
                {
                    binding.container = dst_container;
                    binding.slot = dst_slot;
                } else {
                    to_remove.push(dyn_id);
                }
            } else if b_key == dst_key {
                if !new_src_stack.is_empty()
                    && new_src_stack.count == 1
                    && crate::bundle::is_bundle(&new_src_stack.item)
                    && new_src_stack.item.0 as i32 == binding.bundle_item_id
                {
                    binding.container = src_container;
                    binding.slot = src_slot;
                } else {
                    to_remove.push(dyn_id);
                }
            }
        }
        for dyn_id in to_remove {
            self.dynamic_bundle_map.remove(&dyn_id);
        }
    }

    fn prune_invalid_bundles(&mut self, menu: &Menu, inv: &Inventory) {
        self.dynamic_bundle_map.retain(|_, binding| {
            let Some(res) = resolve_slot(menu, binding.container, binding.slot) else {
                return false;
            };
            if matches!(res, ResolvedSlot::CreatedOutput(_)) {
                return false;
            }
            let stack = read_resolved(menu, inv, res, &None);
            !stack.is_empty()
                && stack.count == 1
                && crate::bundle::is_bundle(&stack.item)
                && stack.item.0 as i32 == binding.bundle_item_id
                && crate::bundle::contents_of(&stack).is_some()
        });
    }

    fn prune_expired_slots(&mut self, current_tick: u64) {
        for state in self.slot_ids.values_mut() {
            for slot in &mut state.ring {
                if let Some(entry) = slot
                    && current_tick > entry.expires_tick
                {
                    *slot = None;
                }
            }
        }
        self.slot_ids.retain(|(c, _), state| {
            is_player_persistent_container(*c)
                || state.current_id != 0
                || state.ring.iter().any(Option::is_some)
        });
    }
}

/// Collect every non-ephemeral `(BedrockContainer, u8)` slot coordinate referenced by `req`
/// (deduplicated, preserving order), unconditionally including `(BedrockContainer::Cursor, 0)`
/// so the server can flush authoritative `InventorySlot` packets (including `WindowIDUI(124)`
/// cursor slot `0`) on [`StackResponseStatus::Error`].
pub fn collect_request_slot_refs(req: &StackRequest) -> Vec<(BedrockContainer, u8)> {
    collect_request_slot_refs_inner(req, None)
}

/// Like [`collect_request_slot_refs`], also resolving any `BedrockContainer::Dynamic`
/// references via `session.dynamic_bundle_map` to include the owning bundle slot.
pub fn collect_request_slot_refs_with_session(
    req: &StackRequest,
    session: &BedrockStackSessionState,
) -> Vec<(BedrockContainer, u8)> {
    collect_request_slot_refs_inner(req, Some(session))
}

fn collect_request_slot_refs_inner(
    req: &StackRequest,
    session: Option<&BedrockStackSessionState>,
) -> Vec<(BedrockContainer, u8)> {
    let mut out: Vec<(BedrockContainer, u8)> = Vec::new();
    let mut push_unique = |pair: (BedrockContainer, u8)| {
        if !out.contains(&pair) {
            out.push(pair);
        }
    };
    let mut push_ref = |r: &StackSlotRef| match r.container {
        BedrockContainer::CreatedOutput => {}
        BedrockContainer::Dynamic => {
            if let Some(sess) = session
                && let Some(dyn_id) = r.dynamic_container_id
                && let Some(binding) = sess.get_bundle_binding(dyn_id)
            {
                push_unique((binding.container, binding.slot));
            }
        }
        c => push_unique((c, r.slot)),
    };

    for action in &req.actions {
        match action {
            StackAction::Take { src, dst, .. }
            | StackAction::Place { src, dst, .. }
            | StackAction::Swap { src, dst } => {
                push_ref(src);
                push_ref(dst);
            }
            StackAction::Drop { src, .. }
            | StackAction::Destroy { src, .. }
            | StackAction::Consume { src, .. } => {
                push_ref(src);
            }
            _ => {}
        }
    }
    push_unique((BedrockContainer::Cursor, 0));
    out
}

/// Execute a single Bedrock [`StackRequest`] atomically on `menu` and `ctx.inv`.
///
/// Backwards-compatible stateless entry point. Prefer [`execute_request_with_session`]
/// when tracking per-session `stack_network_id` grace rings and `Dynamic` (`63`) bundles.
///
/// On any validation or rule failure, all mutations to `menu`, `ctx.inv`,
/// `ctx.drops`, `ctx.xp_drain`, `ctx.xp_award`, `ctx.crafted`, `ctx.crafted_items`,
/// `ctx.potions_taken`, and `ctx.bundle_sounds` are rolled back and
/// [`StackResponseStatus::Error`] is returned — guaranteeing zero ghost items.
pub fn execute_request(
    ctx: &mut MenuCtx<'_>,
    menu: &mut Menu,
    req: &StackRequest,
    id_gen: &mut StackNetworkIdGen,
) -> StackResponse {
    let mut ephemeral = BedrockStackSessionState::default();
    execute_request_with_session(ctx, menu, req, id_gen, &mut ephemeral, 0)
}

/// Execute a single Bedrock [`StackRequest`] atomically using persistent per-session
/// [`BedrockStackSessionState`] (latency grace ring + single-source-of-truth `Dynamic`
/// bundle tracking).
///
/// On any validation, `stack_network_id`, bundle weight, or rule failure, all mutations
/// to `menu`, `ctx`, and `session` are atomically rolled back and
/// [`StackResponseStatus::Error`] is returned with `touched_slots` populated for
/// immediate `InventorySlot` resync (including `(BedrockContainer::Cursor, 0)`).
pub fn execute_request_with_session(
    ctx: &mut MenuCtx<'_>,
    menu: &mut Menu,
    req: &StackRequest,
    id_gen: &mut StackNetworkIdGen,
    session: &mut BedrockStackSessionState,
    current_tick: u64,
) -> StackResponse {
    if ctx.spectator {
        return StackResponse {
            status: StackResponseStatus::Error,
            request_id: req.request_id,
            containers: Vec::new(),
            touched_slots: collect_request_slot_refs_with_session(req, session),
        };
    }

    // Snapshot for atomic rollback.
    let snap_menu = menu.clone();
    let snap_inv_slots = ctx.inv.slots.clone();
    let snap_inv_carried = ctx.inv.carried.clone();
    let snap_inv_dirty = ctx.inv.dirty.clone();
    let snap_bundle_selected = ctx.inv.bundle_selected.clone();
    let snap_xp_drain = ctx.xp_drain;
    let snap_xp_award = ctx.xp_award;
    let snap_drops_len = ctx.drops.len();
    let snap_crafted_len = ctx.crafted.len();
    let snap_crafted_items_len = ctx.crafted_items.len();
    let snap_potions_len = ctx.potions_taken.len();
    let snap_bundle_sounds_len = ctx.bundle_sounds.len();
    let snap_equip_dirty = ctx.equipment_dirty;
    let snap_session = session.clone();

    match execute_request_inner(ctx, menu, req, id_gen, session, current_tick) {
        Ok(containers) => {
            if matches!(menu.kind, MenuKind::Player) {
                ctx.inv.carried = menu.carried.clone();
            }
            menu.increment_state_id();
            let mut touched_slots = Vec::new();
            for c in &containers {
                if c.container == BedrockContainer::Dynamic {
                    continue;
                }
                for s in &c.slots {
                    let pair = (c.container, s.slot);
                    if !touched_slots.contains(&pair) {
                        touched_slots.push(pair);
                    }
                }
            }
            StackResponse {
                status: StackResponseStatus::Ok,
                request_id: req.request_id,
                containers,
                touched_slots,
            }
        }
        Err(()) => {
            *menu = snap_menu;
            ctx.inv.slots = snap_inv_slots;
            ctx.inv.carried = snap_inv_carried;
            ctx.inv.dirty = snap_inv_dirty;
            ctx.inv.bundle_selected = snap_bundle_selected;
            ctx.xp_drain = snap_xp_drain;
            ctx.xp_award = snap_xp_award;
            ctx.drops.truncate(snap_drops_len);
            ctx.crafted.truncate(snap_crafted_len);
            ctx.crafted_items.truncate(snap_crafted_items_len);
            ctx.potions_taken.truncate(snap_potions_len);
            ctx.bundle_sounds.truncate(snap_bundle_sounds_len);
            ctx.equipment_dirty = snap_equip_dirty;
            *session = snap_session;
            StackResponse {
                status: StackResponseStatus::Error,
                request_id: req.request_id,
                containers: Vec::new(),
                touched_slots: collect_request_slot_refs_with_session(req, session),
            }
        }
    }
}

fn bundle_exact_weight(items: &[ItemStack]) -> Option<crate::bundle::Fraction> {
    let mut total = crate::bundle::Fraction::ZERO;
    for s in items {
        if s.is_empty() {
            continue;
        }
        let w = crate::bundle::item_weight(s)?;
        let sw = w.multiply(crate::bundle::Fraction::of_int(s.count as i64))?;
        total = total.add(sw)?;
    }
    Some(total)
}

/// Resolve a `BedrockContainer::Dynamic` slot reference directly to the live owning Bundle
/// stack in `menu` / `inv` (single source of truth). Fails if unbound, empty, stacked,
/// or no longer matching the bound bundle item ID.
fn resolve_live_bundle(
    menu: &Menu,
    inv: &Inventory,
    session: &BedrockStackSessionState,
    slot_ref: &StackSlotRef,
) -> Result<(u32, BundleSlotBinding, ResolvedSlot, ItemStack, Vec<ItemStack>), ()> {
    let dyn_id = slot_ref.dynamic_container_id.ok_or(())?;
    if slot_ref.slot >= BUNDLE_DYNAMIC_MAX_SLOTS {
        return Err(());
    }
    let binding = session.get_bundle_binding(dyn_id).ok_or(())?;
    let owner_res = resolve_slot(menu, binding.container, binding.slot).ok_or(())?;
    if matches!(owner_res, ResolvedSlot::CreatedOutput(_)) {
        return Err(());
    }
    let owner_stack = read_resolved(menu, inv, owner_res, &None);
    if owner_stack.is_empty()
        || owner_stack.count != 1
        || !crate::bundle::is_bundle(&owner_stack.item)
        || owner_stack.item.0 as i32 != binding.bundle_item_id
    {
        return Err(());
    }
    let templates = crate::bundle::contents_of(&owner_stack).ok_or(())?;
    let items: Vec<ItemStack> = templates
        .iter()
        .map(crate::bundle::template_to_stack)
        .collect();
    // Reject corrupted over-weight bundles rather than silently truncating contents.
    let weight = bundle_exact_weight(&items).ok_or(())?;
    if weight.num > weight.den {
        return Err(());
    }
    Ok((dyn_id, binding, owner_res, owner_stack, items))
}

/// Insert `moving` into a bundle's `items` list enforcing vanilla weight limits and
/// shulker-box exclusion. Returns the affected virtual dynamic slot indices to report.
fn insert_into_bundle_items(
    items: &mut Vec<ItemStack>,
    moving: ItemStack,
    dst_slot: u8,
) -> Result<Vec<u8>, ()> {
    if moving.is_empty() || moving.count <= 0 {
        return Err(());
    }
    if dst_slot >= BUNDLE_DYNAMIC_MAX_SLOTS {
        return Err(());
    }
    if !crate::bundle::can_item_be_in_bundle(&moving) {
        return Err(());
    }
    let cur_w = bundle_exact_weight(items).ok_or(())?;
    let item_w = crate::bundle::item_weight(&moving).ok_or(())?;
    let add_w = item_w
        .multiply(crate::bundle::Fraction::of_int(moving.count as i64))
        .ok_or(())?;
    let new_w = cur_w.add(add_w).ok_or(())?;
    if new_w.num > new_w.den {
        return Err(());
    }

    let dst_idx = dst_slot as usize;
    let stackable = is_stackable(&moving);
    let cap = crate::max_stack_size(&moving);

    if dst_idx < items.len()
        && stackable
        && same_item_same_components(&items[dst_idx], &moving)
        && items[dst_idx].count + moving.count <= cap
    {
        items[dst_idx].count += moving.count;
        return Ok(vec![dst_slot]);
    }
    if stackable
        && let Some(match_idx) = items
            .iter()
            .position(|s| same_item_same_components(s, &moving) && s.count + moving.count <= cap)
    {
        items[match_idx].count += moving.count;
        let mut affected = vec![match_idx as u8];
        if match_idx as u8 != dst_slot {
            affected.push(dst_slot);
        }
        return Ok(affected);
    }
    if dst_idx == 0 {
        items.insert(0, moving);
        return Ok((0..items.len()).map(|i| i as u8).collect());
    }
    if dst_idx >= items.len() {
        let placed_idx = items.len() as u8;
        items.push(moving);
        let mut affected = vec![placed_idx];
        if placed_idx != dst_slot {
            affected.push(dst_slot);
        }
        return Ok(affected);
    }
    // Occupied non-zero virtual slot holding a different item cannot be overwritten by Place/Take.
    Err(())
}

fn write_bundle_items_back(
    menu: &mut Menu,
    ctx: &mut MenuCtx<'_>,
    owner_res: ResolvedSlot,
    mut owner_stack: ItemStack,
    items: &[ItemStack],
) {
    let templates: Vec<_> = items
        .iter()
        .filter(|s| !s.is_empty())
        .map(crate::bundle::stack_to_template)
        .collect();
    crate::bundle::set_contents(&mut owner_stack, &templates);
    write_resolved(menu, ctx, owner_res, owner_stack);
}

fn execute_request_inner(
    ctx: &mut MenuCtx<'_>,
    menu: &mut Menu,
    req: &StackRequest,
    id_gen: &mut StackNetworkIdGen,
    session: &mut BedrockStackSessionState,
    current_tick: u64,
) -> Result<Vec<StackResponseContainer>, ()> {
    // Sync player carried into Player menu before execution.
    if matches!(menu.kind, MenuKind::Player) {
        menu.carried = ctx.inv.carried.clone();
    }

    // If this is an Anvil menu and the request carries a filter string, apply the rename.
    if matches!(menu.kind, MenuKind::Anvil { .. })
        && let Some(name) = req.filter_strings.first()
    {
        menus::set_item_name(ctx, menu, name);
    }

    let has_explicit_consume = req
        .actions
        .iter()
        .any(|a| matches!(a, StackAction::Consume { .. }));
    let mut consumed_by_slot: Vec<(ResolvedSlot, mc_data::item::Item, i32)> = Vec::new();
    let mut required_slot_consumes: Vec<(ResolvedSlot, mc_data::item::Item, i32)> = Vec::new();
    let mut required_consumed_groups: Vec<(Vec<mc_data::item::Item>, i32)> = Vec::new();
    let mut created_output: Option<ItemStack> = None;
    let mut touched: Vec<StackSlotRef> = Vec::new();
    let mut mutated_in_request: HashSet<(BedrockContainer, u8)> = HashSet::new();
    let mut pre_slot_snapshots: HashMap<(BedrockContainer, u8), (i32, u64)> = HashMap::new();

    let mut record_touch = |r: StackSlotRef| {
        if r.container == BedrockContainer::CreatedOutput {
            return;
        }
        if !touched.iter().any(|t| {
            t.container == r.container
                && t.slot == r.slot
                && t.dynamic_container_id == r.dynamic_container_id
        }) {
            touched.push(r);
        }
    };

    let record_pre_snapshot = |pre: &mut HashMap<(BedrockContainer, u8), (i32, u64)>,
                               sess: &BedrockStackSessionState,
                               container: BedrockContainer,
                               slot: u8,
                               live_item: &ItemStack| {
        if matches!(
            container,
            BedrockContainer::CreatedOutput | BedrockContainer::Dynamic
        ) {
            return;
        }
        let key = canonical_slot_key(container, slot);
        pre.entry(key).or_insert_with(|| {
            let old_id = sess.current_slot_network_id(key).unwrap_or(0);
            (old_id, item_fingerprint(live_item))
        });
    };

    let validate_slot_id = |sess: &BedrockStackSessionState,
                            mutated: &HashSet<(BedrockContainer, u8)>,
                            pre: &mut HashMap<(BedrockContainer, u8), (i32, u64)>,
                            slot_ref: &StackSlotRef,
                            live_item: &ItemStack|
     -> Result<(), ()> {
        if matches!(
            slot_ref.container,
            BedrockContainer::CreatedOutput | BedrockContainer::Dynamic
        ) {
            return Ok(());
        }
        let key = canonical_slot_key(slot_ref.container, slot_ref.slot);
        record_pre_snapshot(pre, sess, slot_ref.container, slot_ref.slot, live_item);
        if !mutated.contains(&key) && sess.has_tracked_slot(key) {
            if !sess.validate_stack_network_id(key, slot_ref.stack_network_id, live_item, current_tick) {
                return Err(());
            }
        }
        Ok(())
    };

    for action in &req.actions {
        match action {
            StackAction::Take { count, src, dst } | StackAction::Place { count, src, dst } => {
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }

                match (
                    src.container == BedrockContainer::Dynamic,
                    dst.container == BedrockContainer::Dynamic,
                ) {
                    // 1. Standard non-Dynamic transfer.
                    (false, false) => {
                        let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                        let dst_res = resolve_slot(menu, dst.container, dst.slot).ok_or(())?;

                        // Cannot place into CreatedOutput or transfer a slot onto itself (prevents self-merge dupe).
                        if matches!(dst_res, ResolvedSlot::CreatedOutput(_)) || src_res == dst_res {
                            return Err(());
                        }

                        // Read source stack & validate network ID + pickup rules.
                        let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                        let dst_stack = read_resolved(menu, ctx.inv, dst_res, &created_output);
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            src,
                            &src_stack,
                        )?;
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            dst,
                            &dst_stack,
                        )?;

                        if src_stack.is_empty() {
                            return Err(());
                        }
                        let is_result_take = is_result_slot(menu, src_res);
                        if !can_pickup_resolved(menu, ctx, src_res, &created_output) {
                            return Err(());
                        }
                        if count > src_stack.count {
                            return Err(());
                        }
                        let move_count = count;

                        let mut moving = src_stack.clone();
                        moving.count = move_count;

                        // Validate destination placement rules.
                        if !can_place_resolved(menu, dst_res, &moving) {
                            return Err(());
                        }
                        let dst_cap = max_stack_resolved(menu, dst_res, &moving);
                        let dst_was_empty = dst_stack.is_empty();

                        let new_dst = if dst_was_empty {
                            if moving.count > dst_cap {
                                return Err(());
                            }
                            moving.clone()
                        } else {
                            if !same_item_same_components(&dst_stack, &moving)
                                || !is_stackable(&dst_stack)
                            {
                                return Err(());
                            }
                            if dst_stack.count + moving.count > dst_cap {
                                return Err(());
                            }
                            let mut merged = dst_stack.clone();
                            merged.count += moving.count;
                            merged
                        };

                        // Apply source removal.
                        match src_res {
                            ResolvedSlot::CreatedOutput(menu_result_idx) => {
                                if let Some(ref mut buf) = created_output {
                                    buf.count -= move_count;
                                    if buf.count <= 0 {
                                        created_output = None;
                                    }
                                } else if let Some(idx) = menu_result_idx {
                                    let mut taken = moving.clone();
                                    crate::click::crafted_by(ctx, menu, idx, &mut taken);
                                    src_stack.count -= move_count;
                                    slot_set(menu, ctx.inv, idx, src_stack.clone());
                                    menus::on_take(ctx, menu, idx, &taken);
                                    menus::slots_changed(ctx, menu);
                                } else {
                                    return Err(());
                                }
                            }
                            ResolvedSlot::MenuSlot(idx) if is_result_take => {
                                let mut taken = moving.clone();
                                crate::click::crafted_by(ctx, menu, idx, &mut taken);
                                src_stack.count -= move_count;
                                slot_set(menu, ctx.inv, idx, src_stack.clone());
                                menus::on_take(ctx, menu, idx, &taken);
                                menus::slots_changed(ctx, menu);
                            }
                            _ => {
                                src_stack.count -= move_count;
                                write_resolved(menu, ctx, src_res, src_stack.clone());
                            }
                        }

                        // Apply destination write.
                        write_resolved(menu, ctx, dst_res, new_dst.clone());

                        // Atomically rebind or invalidate any Dynamic bundle binding on src/dst.
                        let src_now_empty = src_stack.is_empty();
                        if !matches!(src_res, ResolvedSlot::CreatedOutput(_)) {
                            session.rebind_bundle_move(
                                src.container,
                                src.slot,
                                dst.container,
                                dst.slot,
                                src_now_empty,
                                dst_was_empty,
                                &new_dst,
                            );
                        } else {
                            session.invalidate_bundles_at(dst.container, dst.slot);
                        }

                        if src.container != BedrockContainer::CreatedOutput {
                            mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                        }
                        mutated_in_request.insert(canonical_slot_key(dst.container, dst.slot));
                        record_touch(*src);
                        record_touch(*dst);
                    }

                    // 2. Extract from live Bundle (`Dynamic(63) -> Normal/Cursor`).
                    (true, false) => {
                        let (dyn_id, binding, owner_res, owner_stack, mut items) =
                            resolve_live_bundle(menu, ctx.inv, session, src)?;
                        let dst_res = resolve_slot(menu, dst.container, dst.slot).ok_or(())?;
                        if matches!(dst_res, ResolvedSlot::CreatedOutput(_)) || dst_res == owner_res {
                            return Err(());
                        }
                        let dst_stack = read_resolved(menu, ctx.inv, dst_res, &created_output);
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            dst,
                            &dst_stack,
                        )?;
                        record_pre_snapshot(
                            &mut pre_slot_snapshots,
                            session,
                            binding.container,
                            binding.slot,
                            &owner_stack,
                        );

                        let src_idx = src.slot as usize;
                        if src_idx >= items.len() || count > items[src_idx].count {
                            return Err(());
                        }
                        let mut moving = items[src_idx].clone();
                        moving.count = count;

                        if !can_place_resolved(menu, dst_res, &moving) {
                            return Err(());
                        }
                        let dst_cap = max_stack_resolved(menu, dst_res, &moving);
                        let new_dst = if dst_stack.is_empty() {
                            if moving.count > dst_cap {
                                return Err(());
                            }
                            moving.clone()
                        } else {
                            if !same_item_same_components(&dst_stack, &moving)
                                || !is_stackable(&dst_stack)
                                || dst_stack.count + moving.count > dst_cap
                            {
                                return Err(());
                            }
                            let mut merged = dst_stack.clone();
                            merged.count += moving.count;
                            merged
                        };

                        let old_len = items.len();
                        items[src_idx].count -= count;
                        let removed_entry = items[src_idx].count <= 0;
                        if removed_entry {
                            items.remove(src_idx);
                        }

                        write_bundle_items_back(menu, ctx, owner_res, owner_stack, &items);
                        write_resolved(menu, ctx, dst_res, new_dst);
                        ctx.bundle_sounds.push(crate::bundle::Sound::RemoveOne);

                        mutated_in_request.insert(canonical_slot_key(binding.container, binding.slot));
                        mutated_in_request.insert(canonical_slot_key(dst.container, dst.slot));
                        record_touch(StackSlotRef {
                            container: binding.container,
                            slot: binding.slot,
                            stack_network_id: 0,
                            dynamic_container_id: None,
                        });
                        record_touch(*dst);
                        if removed_entry {
                            for s in src_idx..old_len {
                                record_touch(StackSlotRef {
                                    container: BedrockContainer::Dynamic,
                                    slot: s as u8,
                                    stack_network_id: 0,
                                    dynamic_container_id: Some(dyn_id),
                                });
                            }
                        } else {
                            record_touch(*src);
                        }
                    }

                    // 3. Insert into live Bundle (`Normal/Cursor/CreatedOutput -> Dynamic(63)`).
                    (false, true) => {
                        let (dyn_id, binding, owner_res, owner_stack, mut items) =
                            resolve_live_bundle(menu, ctx.inv, session, dst)?;
                        let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                        // Structurally forbid inserting a bundle into itself!
                        if src_res == owner_res {
                            return Err(());
                        }
                        let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            src,
                            &src_stack,
                        )?;
                        record_pre_snapshot(
                            &mut pre_slot_snapshots,
                            session,
                            binding.container,
                            binding.slot,
                            &owner_stack,
                        );

                        if src_stack.is_empty() || count > src_stack.count {
                            return Err(());
                        }
                        let is_result_take = is_result_slot(menu, src_res);
                        if !can_pickup_resolved(menu, ctx, src_res, &created_output) {
                            return Err(());
                        }

                        let mut moving = src_stack.clone();
                        moving.count = count;
                        let affected_dyn = insert_into_bundle_items(&mut items, moving.clone(), dst.slot)?;

                        // Apply source removal.
                        match src_res {
                            ResolvedSlot::CreatedOutput(menu_result_idx) => {
                                if let Some(ref mut buf) = created_output {
                                    buf.count -= count;
                                    if buf.count <= 0 {
                                        created_output = None;
                                    }
                                } else if let Some(idx) = menu_result_idx {
                                    let mut taken = moving.clone();
                                    crate::click::crafted_by(ctx, menu, idx, &mut taken);
                                    src_stack.count -= count;
                                    slot_set(menu, ctx.inv, idx, src_stack);
                                    menus::on_take(ctx, menu, idx, &taken);
                                    menus::slots_changed(ctx, menu);
                                } else {
                                    return Err(());
                                }
                            }
                            ResolvedSlot::MenuSlot(idx) if is_result_take => {
                                let mut taken = moving.clone();
                                crate::click::crafted_by(ctx, menu, idx, &mut taken);
                                src_stack.count -= count;
                                slot_set(menu, ctx.inv, idx, src_stack);
                                menus::on_take(ctx, menu, idx, &taken);
                                menus::slots_changed(ctx, menu);
                            }
                            _ => {
                                src_stack.count -= count;
                                write_resolved(menu, ctx, src_res, src_stack);
                            }
                        }

                        // If `src` was itself a bound nested bundle, invalidate its top-level binding.
                        if !matches!(src_res, ResolvedSlot::CreatedOutput(_)) {
                            session.invalidate_bundles_at(src.container, src.slot);
                        }

                        write_bundle_items_back(menu, ctx, owner_res, owner_stack, &items);
                        ctx.bundle_sounds.push(crate::bundle::Sound::Insert);

                        if src.container != BedrockContainer::CreatedOutput {
                            mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                        }
                        mutated_in_request.insert(canonical_slot_key(binding.container, binding.slot));
                        record_touch(*src);
                        record_touch(StackSlotRef {
                            container: binding.container,
                            slot: binding.slot,
                            stack_network_id: 0,
                            dynamic_container_id: None,
                        });
                        for s in affected_dyn {
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: s,
                                stack_network_id: 0,
                                dynamic_container_id: Some(dyn_id),
                            });
                        }
                    }

                    // 4. Bundle-to-Bundle transfer (`Dynamic(A) -> Dynamic(B)`).
                    (true, true) => {
                        let (src_dyn_id, src_binding, src_owner_res, src_owner_stack, mut src_items) =
                            resolve_live_bundle(menu, ctx.inv, session, src)?;
                        let (dst_dyn_id, dst_binding, dst_owner_res, dst_owner_stack, mut dst_items) =
                            resolve_live_bundle(menu, ctx.inv, session, dst)?;
                        if src_owner_res == dst_owner_res {
                            return Err(());
                        }
                        record_pre_snapshot(
                            &mut pre_slot_snapshots,
                            session,
                            src_binding.container,
                            src_binding.slot,
                            &src_owner_stack,
                        );
                        record_pre_snapshot(
                            &mut pre_slot_snapshots,
                            session,
                            dst_binding.container,
                            dst_binding.slot,
                            &dst_owner_stack,
                        );

                        let src_idx = src.slot as usize;
                        if src_idx >= src_items.len() || count > src_items[src_idx].count {
                            return Err(());
                        }
                        let mut moving = src_items[src_idx].clone();
                        moving.count = count;
                        let affected_dst = insert_into_bundle_items(&mut dst_items, moving, dst.slot)?;

                        let old_src_len = src_items.len();
                        src_items[src_idx].count -= count;
                        let removed_src = src_items[src_idx].count <= 0;
                        if removed_src {
                            src_items.remove(src_idx);
                        }

                        write_bundle_items_back(menu, ctx, src_owner_res, src_owner_stack, &src_items);
                        write_bundle_items_back(menu, ctx, dst_owner_res, dst_owner_stack, &dst_items);
                        ctx.bundle_sounds.push(crate::bundle::Sound::Insert);

                        mutated_in_request
                            .insert(canonical_slot_key(src_binding.container, src_binding.slot));
                        mutated_in_request
                            .insert(canonical_slot_key(dst_binding.container, dst_binding.slot));
                        record_touch(StackSlotRef {
                            container: src_binding.container,
                            slot: src_binding.slot,
                            stack_network_id: 0,
                            dynamic_container_id: None,
                        });
                        record_touch(StackSlotRef {
                            container: dst_binding.container,
                            slot: dst_binding.slot,
                            stack_network_id: 0,
                            dynamic_container_id: None,
                        });
                        if removed_src {
                            for s in src_idx..old_src_len {
                                record_touch(StackSlotRef {
                                    container: BedrockContainer::Dynamic,
                                    slot: s as u8,
                                    stack_network_id: 0,
                                    dynamic_container_id: Some(src_dyn_id),
                                });
                            }
                        } else {
                            record_touch(*src);
                        }
                        for s in affected_dst {
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: s,
                                stack_network_id: 0,
                                dynamic_container_id: Some(dst_dyn_id),
                            });
                        }
                    }
                }
            }

            StackAction::Swap { src, dst } => {
                match (
                    src.container == BedrockContainer::Dynamic,
                    dst.container == BedrockContainer::Dynamic,
                ) {
                    (false, false) => {
                        let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                        let dst_res = resolve_slot(menu, dst.container, dst.slot).ok_or(())?;
                        if src_res == dst_res
                            || matches!(src_res, ResolvedSlot::CreatedOutput(_))
                            || matches!(dst_res, ResolvedSlot::CreatedOutput(_))
                        {
                            return Err(());
                        }
                        if is_result_slot(menu, src_res) || is_result_slot(menu, dst_res) {
                            return Err(());
                        }
                        if !can_pickup_resolved(menu, ctx, src_res, &created_output)
                            || !can_pickup_resolved(menu, ctx, dst_res, &created_output)
                        {
                            return Err(());
                        }
                        let src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                        let dst_stack = read_resolved(menu, ctx.inv, dst_res, &created_output);
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            src,
                            &src_stack,
                        )?;
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            dst,
                            &dst_stack,
                        )?;

                        if !src_stack.is_empty() {
                            if !can_place_resolved(menu, dst_res, &src_stack)
                                || src_stack.count > max_stack_resolved(menu, dst_res, &src_stack)
                            {
                                return Err(());
                            }
                        }
                        if !dst_stack.is_empty() {
                            if !can_place_resolved(menu, src_res, &dst_stack)
                                || dst_stack.count > max_stack_resolved(menu, src_res, &dst_stack)
                            {
                                return Err(());
                            }
                        }

                        write_resolved(menu, ctx, src_res, dst_stack.clone());
                        write_resolved(menu, ctx, dst_res, src_stack.clone());
                        session.rebind_bundle_swap(
                            src.container,
                            src.slot,
                            dst.container,
                            dst.slot,
                            &dst_stack,
                            &src_stack,
                        );
                        mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                        mutated_in_request.insert(canonical_slot_key(dst.container, dst.slot));
                        record_touch(*src);
                        record_touch(*dst);
                    }

                    (true, false) | (false, true) => {
                        let (dyn_ref, other_ref) = if src.container == BedrockContainer::Dynamic {
                            (src, dst)
                        } else {
                            (dst, src)
                        };
                        let (dyn_id, binding, owner_res, owner_stack, mut items) =
                            resolve_live_bundle(menu, ctx.inv, session, dyn_ref)?;
                        let other_res =
                            resolve_slot(menu, other_ref.container, other_ref.slot).ok_or(())?;
                        if other_res == owner_res
                            || matches!(other_res, ResolvedSlot::CreatedOutput(_))
                            || is_result_slot(menu, other_res)
                            || !can_pickup_resolved(menu, ctx, other_res, &created_output)
                        {
                            return Err(());
                        }
                        let other_stack = read_resolved(menu, ctx.inv, other_res, &created_output);
                        validate_slot_id(
                            session,
                            &mutated_in_request,
                            &mut pre_slot_snapshots,
                            other_ref,
                            &other_stack,
                        )?;
                        record_pre_snapshot(
                            &mut pre_slot_snapshots,
                            session,
                            binding.container,
                            binding.slot,
                            &owner_stack,
                        );

                        let dyn_idx = dyn_ref.slot as usize;
                        if dyn_idx >= items.len() {
                            return Err(());
                        }
                        let extracted = items[dyn_idx].clone();
                        if !can_place_resolved(menu, other_res, &extracted)
                            || extracted.count > max_stack_resolved(menu, other_res, &extracted)
                        {
                            return Err(());
                        }

                        let old_len = items.len();
                        let removed_entry = if other_stack.is_empty() {
                            items.remove(dyn_idx);
                            true
                        } else {
                            if !crate::bundle::can_item_be_in_bundle(&other_stack) {
                                return Err(());
                            }
                            items[dyn_idx] = other_stack;
                            let new_w = bundle_exact_weight(&items).ok_or(())?;
                            if new_w.num > new_w.den {
                                return Err(());
                            }
                            false
                        };

                        session.invalidate_bundles_at(other_ref.container, other_ref.slot);
                        write_bundle_items_back(menu, ctx, owner_res, owner_stack, &items);
                        write_resolved(menu, ctx, other_res, extracted);

                        mutated_in_request
                            .insert(canonical_slot_key(binding.container, binding.slot));
                        mutated_in_request
                            .insert(canonical_slot_key(other_ref.container, other_ref.slot));
                        record_touch(StackSlotRef {
                            container: binding.container,
                            slot: binding.slot,
                            stack_network_id: 0,
                            dynamic_container_id: None,
                        });
                        record_touch(*other_ref);
                        if removed_entry {
                            for s in dyn_idx..old_len {
                                record_touch(StackSlotRef {
                                    container: BedrockContainer::Dynamic,
                                    slot: s as u8,
                                    stack_network_id: 0,
                                    dynamic_container_id: Some(dyn_id),
                                });
                            }
                        } else {
                            record_touch(*dyn_ref);
                        }
                    }

                    (true, true) => {
                        let (src_dyn_id, src_binding, src_owner_res, src_owner_stack, mut src_items) =
                            resolve_live_bundle(menu, ctx.inv, session, src)?;
                        let (dst_dyn_id, dst_binding, dst_owner_res, dst_owner_stack, mut dst_items) =
                            resolve_live_bundle(menu, ctx.inv, session, dst)?;
                        let src_idx = src.slot as usize;
                        let dst_idx = dst.slot as usize;

                        if src_owner_res == dst_owner_res {
                            if src_idx == dst_idx
                                || src_idx >= src_items.len()
                                || dst_idx >= src_items.len()
                            {
                                return Err(());
                            }
                            record_pre_snapshot(
                                &mut pre_slot_snapshots,
                                session,
                                src_binding.container,
                                src_binding.slot,
                                &src_owner_stack,
                            );
                            src_items.swap(src_idx, dst_idx);
                            write_bundle_items_back(
                                menu,
                                ctx,
                                src_owner_res,
                                src_owner_stack,
                                &src_items,
                            );
                            mutated_in_request
                                .insert(canonical_slot_key(src_binding.container, src_binding.slot));
                            record_touch(StackSlotRef {
                                container: src_binding.container,
                                slot: src_binding.slot,
                                stack_network_id: 0,
                                dynamic_container_id: None,
                            });
                            record_touch(*src);
                            record_touch(*dst);
                        } else {
                            if src_idx >= src_items.len() || dst_idx >= dst_items.len() {
                                return Err(());
                            }
                            record_pre_snapshot(
                                &mut pre_slot_snapshots,
                                session,
                                src_binding.container,
                                src_binding.slot,
                                &src_owner_stack,
                            );
                            record_pre_snapshot(
                                &mut pre_slot_snapshots,
                                session,
                                dst_binding.container,
                                dst_binding.slot,
                                &dst_owner_stack,
                            );
                            let a = src_items[src_idx].clone();
                            let b = dst_items[dst_idx].clone();
                            if !crate::bundle::can_item_be_in_bundle(&a)
                                || !crate::bundle::can_item_be_in_bundle(&b)
                            {
                                return Err(());
                            }
                            src_items[src_idx] = b;
                            dst_items[dst_idx] = a;
                            let w_src = bundle_exact_weight(&src_items).ok_or(())?;
                            let w_dst = bundle_exact_weight(&dst_items).ok_or(())?;
                            if w_src.num > w_src.den || w_dst.num > w_dst.den {
                                return Err(());
                            }
                            write_bundle_items_back(
                                menu,
                                ctx,
                                src_owner_res,
                                src_owner_stack,
                                &src_items,
                            );
                            write_bundle_items_back(
                                menu,
                                ctx,
                                dst_owner_res,
                                dst_owner_stack,
                                &dst_items,
                            );
                            mutated_in_request
                                .insert(canonical_slot_key(src_binding.container, src_binding.slot));
                            mutated_in_request
                                .insert(canonical_slot_key(dst_binding.container, dst_binding.slot));
                            record_touch(StackSlotRef {
                                container: src_binding.container,
                                slot: src_binding.slot,
                                stack_network_id: 0,
                                dynamic_container_id: None,
                            });
                            record_touch(StackSlotRef {
                                container: dst_binding.container,
                                slot: dst_binding.slot,
                                stack_network_id: 0,
                                dynamic_container_id: None,
                            });
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: src.slot,
                                stack_network_id: 0,
                                dynamic_container_id: Some(src_dyn_id),
                            });
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: dst.slot,
                                stack_network_id: 0,
                                dynamic_container_id: Some(dst_dyn_id),
                            });
                        }
                    }
                }
            }

            StackAction::Drop { count, src, .. } => {
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                if src.container == BedrockContainer::Dynamic {
                    let (dyn_id, binding, owner_res, owner_stack, mut items) =
                        resolve_live_bundle(menu, ctx.inv, session, src)?;
                    record_pre_snapshot(
                        &mut pre_slot_snapshots,
                        session,
                        binding.container,
                        binding.slot,
                        &owner_stack,
                    );
                    let src_idx = src.slot as usize;
                    if src_idx >= items.len() || count > items[src_idx].count {
                        return Err(());
                    }
                    let mut dropped = items[src_idx].clone();
                    dropped.count = count;
                    let old_len = items.len();
                    items[src_idx].count -= count;
                    let removed_entry = items[src_idx].count <= 0;
                    if removed_entry {
                        items.remove(src_idx);
                    }
                    write_bundle_items_back(menu, ctx, owner_res, owner_stack, &items);
                    ctx.drops.push((dropped, true));
                    ctx.bundle_sounds.push(crate::bundle::Sound::DropContents);
                    mutated_in_request.insert(canonical_slot_key(binding.container, binding.slot));
                    record_touch(StackSlotRef {
                        container: binding.container,
                        slot: binding.slot,
                        stack_network_id: 0,
                        dynamic_container_id: None,
                    });
                    if removed_entry {
                        for s in src_idx..old_len {
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: s as u8,
                                stack_network_id: 0,
                                dynamic_container_id: Some(dyn_id),
                            });
                        }
                    } else {
                        record_touch(*src);
                    }
                } else {
                    let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                    if matches!(src_res, ResolvedSlot::CreatedOutput(_)) {
                        return Err(());
                    }
                    if !can_pickup_resolved(menu, ctx, src_res, &created_output) {
                        return Err(());
                    }
                    let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                    validate_slot_id(
                        session,
                        &mutated_in_request,
                        &mut pre_slot_snapshots,
                        src,
                        &src_stack,
                    )?;
                    if src_stack.is_empty() || count > src_stack.count {
                        return Err(());
                    }
                    let mut dropped = src_stack.clone();
                    dropped.count = count;
                    src_stack.count -= count;
                    write_resolved(menu, ctx, src_res, src_stack);
                    session.invalidate_bundles_at(src.container, src.slot);
                    ctx.drops.push((dropped, true));
                    mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                    record_touch(*src);
                }
            }

            StackAction::Destroy { count, src } => {
                if !ctx.creative {
                    return Err(());
                }
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                if src.container == BedrockContainer::Dynamic {
                    let (dyn_id, binding, owner_res, owner_stack, mut items) =
                        resolve_live_bundle(menu, ctx.inv, session, src)?;
                    record_pre_snapshot(
                        &mut pre_slot_snapshots,
                        session,
                        binding.container,
                        binding.slot,
                        &owner_stack,
                    );
                    let src_idx = src.slot as usize;
                    if src_idx >= items.len() || count > items[src_idx].count {
                        return Err(());
                    }
                    let old_len = items.len();
                    items[src_idx].count -= count;
                    let removed_entry = items[src_idx].count <= 0;
                    if removed_entry {
                        items.remove(src_idx);
                    }
                    write_bundle_items_back(menu, ctx, owner_res, owner_stack, &items);
                    mutated_in_request.insert(canonical_slot_key(binding.container, binding.slot));
                    record_touch(StackSlotRef {
                        container: binding.container,
                        slot: binding.slot,
                        stack_network_id: 0,
                        dynamic_container_id: None,
                    });
                    if removed_entry {
                        for s in src_idx..old_len {
                            record_touch(StackSlotRef {
                                container: BedrockContainer::Dynamic,
                                slot: s as u8,
                                stack_network_id: 0,
                                dynamic_container_id: Some(dyn_id),
                            });
                        }
                    } else {
                        record_touch(*src);
                    }
                } else {
                    let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                    if matches!(src_res, ResolvedSlot::CreatedOutput(_)) {
                        return Err(());
                    }
                    let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                    validate_slot_id(
                        session,
                        &mutated_in_request,
                        &mut pre_slot_snapshots,
                        src,
                        &src_stack,
                    )?;
                    if src_stack.is_empty() || count > src_stack.count {
                        return Err(());
                    }
                    src_stack.count -= count;
                    write_resolved(menu, ctx, src_res, src_stack);
                    session.invalidate_bundles_at(src.container, src.slot);
                    mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                    record_touch(*src);
                }
            }

            StackAction::Consume { count, src } => {
                if src.container == BedrockContainer::Dynamic {
                    return Err(());
                }
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                if matches!(src_res, ResolvedSlot::CreatedOutput(_)) {
                    return Err(());
                }
                let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                validate_slot_id(
                    session,
                    &mutated_in_request,
                    &mut pre_slot_snapshots,
                    src,
                    &src_stack,
                )?;
                if src_stack.is_empty() || count > src_stack.count {
                    return Err(());
                }
                let consumed_item = src_stack.item;
                if let Some(entry) = consumed_by_slot
                    .iter_mut()
                    .find(|(res, it, _)| *res == src_res && *it == consumed_item)
                {
                    entry.2 += count;
                } else {
                    consumed_by_slot.push((src_res, consumed_item, count));
                }
                src_stack.count -= count;
                write_resolved(menu, ctx, src_res, src_stack);
                session.invalidate_bundles_at(src.container, src.slot);
                mutated_in_request.insert(canonical_slot_key(src.container, src.slot));
                record_touch(*src);
            }

            StackAction::CraftRecipe { times_crafted, .. } => {
                let times = (*times_crafted).max(1) as i32;
                menus::slots_changed(ctx, menu);
                let result_idx = match menu.kind {
                    MenuKind::Player | MenuKind::Crafting { .. } => 0,
                    MenuKind::Anvil { .. }
                    | MenuKind::Grindstone { .. }
                    | MenuKind::Cartography { .. }
                    | MenuKind::Merchant { .. } => 2,
                    MenuKind::Smithing { .. } | MenuKind::Loom { .. } => 3,
                    MenuKind::Stonecutter { .. } => 1,
                    _ => return Err(()),
                };
                if !menus::slot_may_pickup_menu(menu, ctx.inv, result_idx, ctx.xp_level, ctx.creative) {
                    return Err(());
                }
                let mut out = slot_get(menu, ctx.inv, result_idx);
                if out.is_empty() {
                    return Err(());
                }
                let per_craft = out.count;
                let is_crafting_grid = matches!(menu.kind, MenuKind::Player | MenuKind::Crafting { .. });
                if is_crafting_grid && has_explicit_consume {
                    // Real Bedrock crafting sends explicit `Consume` actions right after `CraftRecipe`
                    // so the client receives updated grid slot counts in `ItemStackResponse`.
                    // Compute required grid ingredients now and verify `Consume` fulfills each grid slot
                    // instead of double-consuming inside `menus::on_take`.
                    let grid_end = match menu.kind {
                        MenuKind::Player => 5usize.min(menu.locals.len()),
                        MenuKind::Crafting { .. } => 10usize.min(menu.locals.len()),
                        _ => 1,
                    };
                    let mut min_avail = i32::MAX;
                    let mut grid_reqs: Vec<(ResolvedSlot, mc_data::item::Item, i32)> = Vec::new();
                    for (offset, local) in menu.locals[1..grid_end].iter().enumerate() {
                        if let Some(st) = &local.0
                            && !st.is_empty()
                        {
                            min_avail = min_avail.min(st.count);
                            grid_reqs.push((ResolvedSlot::MenuSlot(1 + offset), st.item, times));
                        }
                    }
                    if grid_reqs.is_empty() || times > min_avail {
                        return Err(());
                    }
                    required_slot_consumes.extend(grid_reqs);
                    for _ in 0..times {
                        let mut taken = out.clone();
                        crate::click::crafted_by(ctx, menu, result_idx, &mut taken);
                    }
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    out.count = per_craft.saturating_mul(times);
                    created_output = Some(out);
                } else if matches!(menu.kind, MenuKind::Smithing { .. }) && has_explicit_consume {
                    let t = slot_get(menu, ctx.inv, 0);
                    let b = slot_get(menu, ctx.inv, 1);
                    let a = slot_get(menu, ctx.inv, 2);
                    let mut min_avail = i32::MAX;
                    for (idx, st) in [(0usize, &t), (1, &b), (2, &a)] {
                        if !st.is_empty() {
                            min_avail = min_avail.min(st.count);
                            required_slot_consumes.push((ResolvedSlot::MenuSlot(idx), st.item, times));
                        }
                    }
                    if min_avail == i32::MAX || times > min_avail {
                        return Err(());
                    }
                    let input = crate::recipes::SmithingInput {
                        template: &t,
                        base: &b,
                        addition: &a,
                    };
                    if let Some((recipe, _)) = crate::recipes::find_smithing(&input) {
                        for _ in 0..times {
                            ctx.crafted
                                .push((recipe.id().to_string(), vec![t.clone(), b.clone(), a.clone()]));
                        }
                    }
                    for _ in 0..times {
                        let mut taken = out.clone();
                        crate::click::crafted_by(ctx, menu, result_idx, &mut taken);
                    }
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    out.count = per_craft.saturating_mul(times);
                    created_output = Some(out);
                } else if matches!(menu.kind, MenuKind::Stonecutter { .. }) && has_explicit_consume {
                    let input = slot_get(menu, ctx.inv, 0);
                    if input.is_empty() || times > input.count {
                        return Err(());
                    }
                    required_slot_consumes.push((ResolvedSlot::MenuSlot(0), input.item, times));
                    let sel = menu.data.first().copied().unwrap_or(-1);
                    for _ in 0..times {
                        let mut taken = out.clone();
                        crate::click::crafted_by(ctx, menu, result_idx, &mut taken);
                        ctx.crafted_items
                            .push((taken.item.name().to_string(), taken.count));
                        if sel >= 0
                            && let Some(recipe) =
                                crate::stonecutting::select_by_input(&input).get(sel as usize)
                        {
                            ctx.crafted.push((recipe.id.to_string(), vec![input.clone()]));
                        }
                    }
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    out.count = per_craft.saturating_mul(times);
                    created_output = Some(out);
                } else if matches!(menu.kind, MenuKind::Anvil { .. }) && has_explicit_consume {
                    if times != 1 {
                        return Err(());
                    }
                    crate::click::crafted_by(ctx, menu, result_idx, &mut out);
                    let cost = menu.data.first().copied().unwrap_or(0);
                    if !ctx.creative && cost > 0 {
                        ctx.xp_drain += cost;
                    }
                    let in0 = slot_get(menu, ctx.inv, 0);
                    if !in0.is_empty() {
                        required_slot_consumes.push((ResolvedSlot::MenuSlot(0), in0.item, in0.count));
                    }
                    let in1 = slot_get(menu, ctx.inv, 1);
                    if !in1.is_empty() && !menu.only_renaming {
                        let mat_need = if menu.repair_item_count_cost > 0 {
                            menu.repair_item_count_cost
                        } else {
                            in1.count
                        };
                        required_slot_consumes.push((ResolvedSlot::MenuSlot(1), in1.item, mat_need));
                    }
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    menu.data[0] = 0;
                    menu.repair_item_count_cost = 0;
                    menu.anvil_name = None;
                    created_output = Some(out);
                } else {
                    let is_anvil = matches!(menu.kind, MenuKind::Anvil { .. });
                    if is_anvil && times != 1 {
                        return Err(());
                    }
                    let mut total = 0i32;
                    for _ in 0..times {
                        let cur = slot_get(menu, ctx.inv, result_idx);
                        if cur.is_empty() || !same_item_same_components(&cur, &out) {
                            break;
                        }
                        let mut taken = cur.clone();
                        crate::click::crafted_by(ctx, menu, result_idx, &mut taken);
                        slot_set(menu, ctx.inv, result_idx, empty_stack());
                        menus::on_take(ctx, menu, result_idx, &taken);
                        if is_anvil {
                            menu.anvil_name = None;
                        }
                        menus::slots_changed(ctx, menu);
                        total += per_craft;
                    }
                    if total <= 0 {
                        return Err(());
                    }
                    out.count = total;
                    created_output = Some(out);
                }
                session.prune_invalid_bundles(menu, ctx.inv);
            }

            StackAction::CraftRecipeAuto {
                times_crafted,
                resolved_output,
                required_ingredients,
                ..
            } => {
                if !has_explicit_consume || required_ingredients.is_empty() {
                    return Err(());
                }
                let mut out = resolved_output.clone().ok_or(())?;
                if out.is_empty() {
                    return Err(());
                }
                let times = (*times_crafted).max(1) as i32;
                let total = out.count.saturating_mul(times);
                if total <= 0 {
                    return Err(());
                }
                for &(it, cnt) in required_ingredients {
                    let need = cnt.saturating_mul(times);
                    if need <= 0 {
                        return Err(());
                    }
                    required_consumed_groups.push((vec![it], need));
                }
                out.count = total;
                created_output = Some(out);
            }

            StackAction::CraftRecipeAutoTagged {
                times_crafted,
                requires_3x3,
                resolved_output,
                required_ingredient_groups,
                ..
            } => {
                // Enforce station / grid size gate: 3x3 recipes are forbidden inside 2x2 player inventory.
                if *requires_3x3 {
                    if !matches!(menu.kind, MenuKind::Crafting { .. }) {
                        return Err(());
                    }
                } else if !matches!(
                    menu.kind,
                    MenuKind::Player
                        | MenuKind::Crafting { .. }
                        | MenuKind::Stonecutter { .. }
                        | MenuKind::Smithing { .. }
                ) {
                    return Err(());
                }
                if !has_explicit_consume || required_ingredient_groups.is_empty() {
                    return Err(());
                }
                let mut out = resolved_output.clone().ok_or(())?;
                if out.is_empty() {
                    return Err(());
                }
                let times = (*times_crafted).max(1) as i32;
                let total = out.count.saturating_mul(times);
                if total <= 0 {
                    return Err(());
                }
                for (allowed, cnt) in required_ingredient_groups {
                    let need = cnt.saturating_mul(times);
                    if allowed.is_empty() || need <= 0 {
                        return Err(());
                    }
                    required_consumed_groups.push((allowed.clone(), need));
                }
                out.count = total;
                created_output = Some(out);
            }

            StackAction::CraftCreative {
                times_crafted,
                resolved_item,
                ..
            } => {
                if !ctx.creative {
                    return Err(());
                }
                let mut stack = resolved_item.clone().ok_or(())?;
                let times = (*times_crafted).max(1) as i32;
                stack.count = (stack.count.max(1) * times).min(crate::max_stack_size(&stack));
                created_output = Some(stack);
            }

            StackAction::CraftResultsDeprecated { .. } => {
                // Deprecated client-side hint sent alongside CraftRecipe/CraftRecipeAuto.
                // Never trust client-supplied result items to populate `created_output` or
                // `extra_created_outputs` (prevents arbitrary survival item forgery).
            }

            StackAction::Create { results_slot } => {
                // `CreateStackRequestAction` acknowledges a server-staged crafting result slot.
                if *results_slot != 0 || created_output.is_none() {
                    return Err(());
                }
            }

            StackAction::CraftRecipeOptional {
                filter_string_index,
                ..
            } => {
                match menu.kind {
                    MenuKind::Anvil { .. } => {
                        if *filter_string_index >= 0 {
                            let name = req
                                .filter_strings
                                .get(*filter_string_index as usize)
                                .ok_or(())?;
                            if menus::validate_anvil_name(name).is_none() {
                                return Err(());
                            }
                            menus::set_item_name(ctx, menu, name);
                        } else {
                            if req.filter_strings.is_empty() {
                                // Preserve the left input's existing custom name (if any) when no
                                // rename filter string was supplied so repairs neither strip the
                                // custom name nor add a spurious +1 naming XP fee.
                                let left = slot_get(menu, ctx.inv, 0);
                                menu.anvil_name = match crate::patched_id(&left, comp::CUSTOM_NAME) {
                                    Some(DataComponent::Component(t)) => match &t.content {
                                        mc_protocol::text::TextContent::Text(s) if !s.is_empty() => {
                                            Some(s.clone())
                                        }
                                        _ => None,
                                    },
                                    _ => None,
                                };
                            }
                            menus::slots_changed(ctx, menu);
                        }
                        let result_idx = 2usize;
                        if !menus::slot_may_pickup_menu(
                            menu,
                            ctx.inv,
                            result_idx,
                            ctx.xp_level,
                            ctx.creative,
                        ) {
                            return Err(());
                        }
                        let mut out = slot_get(menu, ctx.inv, result_idx);
                        if out.is_empty() {
                            return Err(());
                        }
                        crate::click::crafted_by(ctx, menu, result_idx, &mut out);
                        if has_explicit_consume {
                            let cost = menu.data.first().copied().unwrap_or(0);
                            if !ctx.creative && cost > 0 {
                                ctx.xp_drain += cost;
                            }
                            let in0 = slot_get(menu, ctx.inv, 0);
                            if !in0.is_empty() {
                                required_slot_consumes.push((
                                    ResolvedSlot::MenuSlot(0),
                                    in0.item,
                                    in0.count,
                                ));
                            }
                            let in1 = slot_get(menu, ctx.inv, 1);
                            if !in1.is_empty() && !menu.only_renaming {
                                let mat_need = if menu.repair_item_count_cost > 0 {
                                    menu.repair_item_count_cost
                                } else {
                                    in1.count
                                };
                                required_slot_consumes.push((
                                    ResolvedSlot::MenuSlot(1),
                                    in1.item,
                                    mat_need,
                                ));
                            }
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            menu.data[0] = 0;
                            menu.repair_item_count_cost = 0;
                            menu.anvil_name = None;
                            created_output = Some(out);
                        } else {
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            menus::on_take(ctx, menu, result_idx, &out);
                            menu.anvil_name = None;
                            menus::slots_changed(ctx, menu);
                            created_output = Some(out);
                        }
                    }
                    MenuKind::Cartography { .. } => {
                        menus::slots_changed(ctx, menu);
                        let result_idx = 2usize;
                        let mut out = slot_get(menu, ctx.inv, result_idx);
                        if out.is_empty() {
                            return Err(());
                        }
                        crate::click::crafted_by(ctx, menu, result_idx, &mut out);
                        if has_explicit_consume {
                            for slot_i in [0usize, 1] {
                                let cur = slot_get(menu, ctx.inv, slot_i);
                                if !cur.is_empty() {
                                    required_slot_consumes.push((
                                        ResolvedSlot::MenuSlot(slot_i),
                                        cur.item,
                                        1,
                                    ));
                                }
                            }
                            menu.cartography_take_pending = true;
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            created_output = Some(out);
                        } else {
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            menus::on_take(ctx, menu, result_idx, &out);
                            menus::slots_changed(ctx, menu);
                            created_output = Some(out);
                        }
                    }
                    _ => return Err(()),
                }
                session.prune_invalid_bundles(menu, ctx.inv);
            }

            StackAction::CraftGrindstone { times_crafted, .. } => {
                if !matches!(menu.kind, MenuKind::Grindstone { .. }) {
                    return Err(());
                }
                let times = (*times_crafted).max(1) as i32;
                if times != 1 {
                    return Err(());
                }
                menus::slots_changed(ctx, menu);
                let result_idx = 2usize;
                if !menus::slot_may_pickup_menu(
                    menu,
                    ctx.inv,
                    result_idx,
                    ctx.xp_level,
                    ctx.creative,
                ) {
                    return Err(());
                }
                let mut out = slot_get(menu, ctx.inv, result_idx);
                if out.is_empty() {
                    return Err(());
                }
                crate::click::crafted_by(ctx, menu, result_idx, &mut out);
                if has_explicit_consume {
                    let top = slot_get(menu, ctx.inv, 0);
                    let bottom = slot_get(menu, ctx.inv, 1);
                    if !top.is_empty() {
                        required_slot_consumes.push((ResolvedSlot::MenuSlot(0), top.item, times));
                    }
                    if !bottom.is_empty() {
                        required_slot_consumes.push((ResolvedSlot::MenuSlot(1), bottom.item, times));
                    }
                    let half_seed = top.count as i64 * 31 + bottom.count as i64;
                    let mut rng = mc_random::LegacyRandomSource::new(half_seed);
                    let award = crate::enchant::grindstone_experience_amount(
                        ctx.enchantments,
                        &top,
                        &bottom,
                        &mut |bound| if bound > 0 { rng.next_int_bound(bound) } else { 0 },
                    );
                    ctx.xp_award += award;
                    menu.grindstone_take_pending = true;
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    created_output = Some(out);
                } else {
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    menus::on_take(ctx, menu, result_idx, &out);
                    menus::slots_changed(ctx, menu);
                    created_output = Some(out);
                }
                session.prune_invalid_bundles(menu, ctx.inv);
            }

            StackAction::CraftLoom {
                pattern_id,
                times_crafted,
            } => {
                if !matches!(menu.kind, MenuKind::Loom { .. }) {
                    return Err(());
                }
                let times = (*times_crafted).max(1) as i32;
                menus::slots_changed(ctx, menu);
                let java_pat_name = bedrock_loom_pattern_to_java_name(pattern_id);
                let pat_proto_id = if java_pat_name.contains(':') {
                    mc_data::synced::entry_id("minecraft:banner_pattern", java_pat_name)
                        .map(i32::from)
                        .or_else(|| {
                            mc_data::registry::protocol_id("minecraft:banner_pattern", java_pat_name)
                        })
                } else {
                    mc_data::registry::with_minecraft_prefix(java_pat_name, |full| {
                        mc_data::synced::entry_id("minecraft:banner_pattern", full)
                            .map(i32::from)
                            .or_else(|| {
                                mc_data::registry::protocol_id("minecraft:banner_pattern", full)
                            })
                    })
                }
                .ok_or(())?;
                let btn_idx = menu
                    .loom_patterns
                    .iter()
                    .position(|&p| p == pat_proto_id)
                    .ok_or(())? as i32;
                if !menus::loom_click_button(ctx, menu, btn_idx) {
                    return Err(());
                }
                let result_idx = 3usize;
                let mut out = slot_get(menu, ctx.inv, result_idx);
                if out.is_empty() {
                    return Err(());
                }
                crate::click::crafted_by(ctx, menu, result_idx, &mut out);
                if has_explicit_consume {
                    let banner = slot_get(menu, ctx.inv, 0);
                    let dye = slot_get(menu, ctx.inv, 1);
                    if banner.is_empty() || dye.is_empty() || times > banner.count || times > dye.count {
                        return Err(());
                    }
                    required_slot_consumes.push((ResolvedSlot::MenuSlot(0), banner.item, times));
                    required_slot_consumes.push((ResolvedSlot::MenuSlot(1), dye.item, times));
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    out.count = out.count.saturating_mul(times);
                    created_output = Some(out);
                } else {
                    let mut total = 0i32;
                    for _ in 0..times {
                        let cur = slot_get(menu, ctx.inv, result_idx);
                        if cur.is_empty() {
                            break;
                        }
                        slot_set(menu, ctx.inv, result_idx, empty_stack());
                        menus::on_take(ctx, menu, result_idx, &cur);
                        menus::slots_changed(ctx, menu);
                        total += cur.count;
                    }
                    if total <= 0 {
                        return Err(());
                    }
                    out.count = total;
                    created_output = Some(out);
                }
                session.prune_invalid_bundles(menu, ctx.inv);
            }

            StackAction::BeaconPayment {
                primary_effect,
                secondary_effect,
            } => {
                if !matches!(menu.kind, MenuKind::Beacon { .. }) {
                    return Err(());
                }
                let primary = bedrock_beacon_effect_to_java(*primary_effect)?;
                let secondary = bedrock_beacon_effect_to_java(*secondary_effect)?;
                if has_explicit_consume {
                    let pay_slot_res = ResolvedSlot::MenuSlot(crate::beacon::PAYMENT_SLOT);
                    // Payment may still sit in local slot 0 (Consume follows) or may have
                    // just been consumed from PAYMENT_SLOT by an earlier Consume action in this request.
                    let pay_item = {
                        let cur = slot_get(menu, ctx.inv, crate::beacon::PAYMENT_SLOT);
                        if !cur.is_empty() && crate::beacon::payment_may_place_item(&cur) {
                            Some(cur.item)
                        } else {
                            consumed_by_slot
                                .iter()
                                .find(|(res, it, cnt)| {
                                    *res == pay_slot_res
                                        && *cnt > 0
                                        && crate::beacon::payment_may_place_item(&ItemStack {
                                            item: *it,
                                            count: 1,
                                            patch: Default::default(),
                                        })
                                })
                                .map(|(_, it, _)| *it)
                        }
                    }
                    .ok_or(())?;
                    if !beichen_world::beacon::validate_effects(
                        primary,
                        secondary,
                        crate::beacon::get_levels(menu),
                    ) {
                        return Err(());
                    }
                    if menu.data.len() >= 3 {
                        menu.data[1] = crate::beacon::encode_effect(primary);
                        menu.data[2] = crate::beacon::encode_effect(secondary);
                    }
                    menu.inputs_dirty = true;
                    required_slot_consumes.push((pay_slot_res, pay_item, 1));
                } else if !crate::beacon::update_effects(menu, primary, secondary) {
                    return Err(());
                }
                session.prune_invalid_bundles(menu, ctx.inv);
            }
        }
    }

    // 1. Verify all station-specific slot consumes were genuinely debited from the exact station slot.
    for &(req_res, req_item, req_count) in &required_slot_consumes {
        let mut need = req_count;
        for (res, it, avail) in &mut consumed_by_slot {
            if need <= 0 {
                break;
            }
            if *avail > 0 && *res == req_res && *it == req_item {
                let take = (*avail).min(need);
                *avail -= take;
                need -= take;
            }
        }
        if need > 0 {
            return Err(());
        }
    }

    // 2. Verify all auto-recipe ingredient groups were genuinely consumed from the remaining pool.
    for (allowed_items, req_count) in &required_consumed_groups {
        let mut need = *req_count;
        for (_, it, avail) in &mut consumed_by_slot {
            if need <= 0 {
                break;
            }
            if *avail > 0 && allowed_items.contains(it) {
                let take = (*avail).min(need);
                *avail -= take;
                need -= take;
            }
        }
        if need > 0 {
            return Err(());
        }
    }
    if has_explicit_consume {
        menus::slots_changed(ctx, menu);
    }
    session.prune_invalid_bundles(menu, ctx.inv);

    // Build per-container response entries for every touched slot and update session slot IDs.
    let mut containers: Vec<StackResponseContainer> = Vec::new();
    let mut allocated_ids: HashMap<(BedrockContainer, u8), i32> = HashMap::new();
    for t in touched {
        let stack = if t.container == BedrockContainer::Dynamic {
            if let Ok((_, _, _, _, items)) = resolve_live_bundle(menu, ctx.inv, session, &t) {
                items.get(t.slot as usize).cloned().unwrap_or_else(empty_stack)
            } else {
                empty_stack()
            }
        } else {
            let Some(res) = resolve_slot(menu, t.container, t.slot) else {
                continue;
            };
            read_resolved(menu, ctx.inv, res, &created_output)
        };

        let (count, net_id, custom_name, durability_correction, item_opt) = if stack.is_empty() {
            if t.container != BedrockContainer::Dynamic {
                let key = canonical_slot_key(t.container, t.slot);
                allocated_ids.entry(key).or_insert(0);
                session.set_slot_network_id(key, 0);
                session.record_request_slot(req.request_id, key, 0);
            }
            (0u8, 0i32, String::new(), 0i32, None)
        } else {
            let custom_name = match crate::patched_id(&stack, comp::CUSTOM_NAME) {
                Some(DataComponent::Component(txt)) => match &txt.content {
                    mc_protocol::text::TextContent::Text(s) => s.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            let net_id = if t.container == BedrockContainer::Dynamic {
                id_gen.alloc()
            } else {
                let key = canonical_slot_key(t.container, t.slot);
                let assigned = *allocated_ids.entry(key).or_insert_with(|| {
                    let id = id_gen.alloc();
                    let new_fp = item_fingerprint(&stack);
                    if let Some(&(old_id, old_fp)) = pre_slot_snapshots.get(&key)
                        && old_id != 0
                        && old_fp == new_fp
                    {
                        session.record_slot_id_rotation(key, old_id, id, &stack, current_tick);
                    } else {
                        session.set_slot_network_id(key, id);
                    }
                    session.record_request_slot(req.request_id, key, id);
                    id
                });
                assigned
            };
            (
                stack.count.clamp(0, u8::MAX as i32) as u8,
                net_id,
                custom_name,
                damage(&stack),
                Some(stack),
            )
        };
        let entry = StackResponseSlot {
            slot: t.slot,
            hotbar_slot: t.slot,
            count,
            stack_network_id: net_id,
            custom_name,
            durability_correction,
            item: item_opt,
        };
        if let Some(c) = containers
            .iter_mut()
            .find(|c| c.container == t.container && c.dynamic_container_id == t.dynamic_container_id)
        {
            c.slots.push(entry);
        } else {
            containers.push(StackResponseContainer {
                container: t.container,
                dynamic_container_id: t.dynamic_container_id,
                slots: vec![entry],
            });
        }
    }

    Ok(containers)
}

fn read_resolved(
    menu: &Menu,
    inv: &Inventory,
    res: ResolvedSlot,
    created_output: &Option<ItemStack>,
) -> ItemStack {
    match res {
        ResolvedSlot::MenuSlot(idx) => slot_get(menu, inv, idx),
        ResolvedSlot::DirectInv(flat) => slot_item(&inv.slots[flat]),
        ResolvedSlot::Cursor => slot_item(&menu.carried),
        ResolvedSlot::CreatedOutput(opt_idx) => {
            if let Some(buf) = created_output {
                buf.clone()
            } else if let Some(idx) = opt_idx {
                slot_get(menu, inv, idx)
            } else {
                empty_stack()
            }
        }
    }
}

fn write_resolved(menu: &mut Menu, ctx: &mut MenuCtx<'_>, res: ResolvedSlot, stack: ItemStack) {
    match res {
        ResolvedSlot::MenuSlot(idx) => {
            if let Backing::Inv(flat) = menu.slots[idx].backing
                && is_equipment_flat(flat, ctx.inv.selected_flat())
            {
                ctx.equipment_dirty = true;
            }
            slot_set(menu, ctx.inv, idx, stack);
            if matches!(menu.slots[idx].backing, Backing::Local(_)) {
                menus::slots_changed(ctx, menu);
            }
        }
        ResolvedSlot::DirectInv(flat) => {
            if is_equipment_flat(flat, ctx.inv.selected_flat()) {
                ctx.equipment_dirty = true;
            }
            ctx.inv.slots[flat] = to_slot(stack);
            ctx.inv.dirty.insert(flat);
        }
        ResolvedSlot::Cursor => {
            menu.carried = to_slot(stack);
        }
        ResolvedSlot::CreatedOutput(_) => {}
    }
}

fn is_equipment_flat(flat: usize, selected_flat: usize) -> bool {
    (5..=8).contains(&flat) || flat == 45 || flat == selected_flat
}

fn is_result_slot(menu: &Menu, res: ResolvedSlot) -> bool {
    match res {
        ResolvedSlot::CreatedOutput(_) => true,
        ResolvedSlot::MenuSlot(idx) => matches!(
            menu.slots[idx].kind,
            SlotKind::CraftResult
                | SlotKind::CombinerResult
                | SlotKind::FurnaceResult
                | SlotKind::StonecutterResult
                | SlotKind::LoomResult
                | SlotKind::CartographyResult
                | SlotKind::MerchantResult
        ),
        _ => false,
    }
}

fn can_pickup_resolved(
    menu: &Menu,
    ctx: &MenuCtx<'_>,
    res: ResolvedSlot,
    created_output: &Option<ItemStack>,
) -> bool {
    match res {
        ResolvedSlot::MenuSlot(idx) => {
            menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative)
        }
        ResolvedSlot::CreatedOutput(Some(idx)) => {
            // If `CraftRecipe` / `CraftCreative` already staged the output, pickup was
            // already validated when the recipe executed.
            if created_output.is_some() {
                true
            } else {
                menus::slot_may_pickup_menu(menu, ctx.inv, idx, ctx.xp_level, ctx.creative)
            }
        }
        ResolvedSlot::CreatedOutput(None) | ResolvedSlot::Cursor | ResolvedSlot::DirectInv(_) => true,
    }
}

fn can_place_resolved(menu: &Menu, res: ResolvedSlot, stack: &ItemStack) -> bool {
    match res {
        ResolvedSlot::MenuSlot(idx) => menus::slot_may_place_menu(menu, idx, stack),
        ResolvedSlot::DirectInv(flat) => {
            if (5..=8).contains(&flat) {
                let armor_idx = flat - 5;
                crate::equipment_slot_for(stack) == Some(crate::EquipTarget::Armor(armor_idx))
                    && crate::equippable_allowed_entities(stack)
            } else {
                true
            }
        }
        ResolvedSlot::Cursor => true,
        ResolvedSlot::CreatedOutput(_) => false,
    }
}

fn max_stack_resolved(menu: &Menu, res: ResolvedSlot, stack: &ItemStack) -> i32 {
    match res {
        ResolvedSlot::MenuSlot(idx) => slot_max_stack(menu, idx, stack),
        ResolvedSlot::DirectInv(flat) if (5..=8).contains(&flat) => 1,
        ResolvedSlot::DirectInv(_) | ResolvedSlot::Cursor => crate::max_stack_size(stack),
        ResolvedSlot::CreatedOutput(_) => crate::max_stack_size(stack),
    }
}

/// Map a Bedrock beacon effect numeric ID (`BeaconPaymentStackRequestAction`) to a Java
/// `minecraft:mob_effect` name. Returns `Err(())` for invalid non-zero IDs.
fn bedrock_beacon_effect_to_java(effect_id: i32) -> Result<Option<&'static str>, ()> {
    Ok(match effect_id {
        0 => None,
        1 => Some("minecraft:speed"),
        3 => Some("minecraft:haste"),
        5 => Some("minecraft:strength"),
        8 => Some("minecraft:jump_boost"),
        10 => Some("minecraft:regeneration"),
        11 => Some("minecraft:resistance"),
        _ => return Err(()),
    })
}

/// Map a Bedrock loom banner pattern code (e.g. `"cre"`, `"bs"`) or Java name to its
/// canonical Java `minecraft:banner_pattern` registry name.
fn bedrock_loom_pattern_to_java_name(code: &str) -> &str {
    match code {
        "b" => "minecraft:base",
        "bs" => "minecraft:stripe_bottom",
        "ts" => "minecraft:stripe_top",
        "ls" => "minecraft:stripe_left",
        "rs" => "minecraft:stripe_right",
        "cs" => "minecraft:stripe_center",
        "ms" => "minecraft:stripe_middle",
        "drs" => "minecraft:stripe_downright",
        "dls" => "minecraft:stripe_downleft",
        "ss" => "minecraft:small_stripes",
        "cr" => "minecraft:cross",
        "sc" => "minecraft:straight_cross",
        "ld" => "minecraft:diagonal_left",
        "rud" => "minecraft:diagonal_up_right",
        "lud" => "minecraft:diagonal_up_left",
        "rd" => "minecraft:diagonal_right",
        "vh" => "minecraft:half_vertical",
        "vhr" => "minecraft:half_vertical_right",
        "hh" => "minecraft:half_horizontal",
        "hhb" => "minecraft:half_horizontal_bottom",
        "bl" => "minecraft:square_bottom_left",
        "br" => "minecraft:square_bottom_right",
        "tl" => "minecraft:square_top_left",
        "tr" => "minecraft:square_top_right",
        "bt" => "minecraft:triangle_bottom",
        "tt" => "minecraft:triangle_top",
        "bts" => "minecraft:triangles_bottom",
        "tts" => "minecraft:triangles_top",
        "mc" => "minecraft:circle",
        "mr" => "minecraft:rhombus",
        "bo" => "minecraft:border",
        "cbo" => "minecraft:curly_border",
        "bri" => "minecraft:bricks",
        "gra" => "minecraft:gradient",
        "gru" => "minecraft:gradient_up",
        "cre" => "minecraft:creeper",
        "sku" => "minecraft:skull",
        "flo" => "minecraft:flower",
        "moj" => "minecraft:mojang",
        "glb" => "minecraft:globe",
        "pig" => "minecraft:piglin",
        "flw" => "minecraft:flow",
        "gus" => "minecraft:guster",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FurnaceKind;
    use beichen_world::World;
    use mc_data::item::Item;
    use mc_data::math::BlockPos;

    fn item(name: &str, count: i32) -> ItemStack {
        let it = Item::from_name(name).unwrap_or_else(|| panic!("unknown item {name}"));
        ItemStack {
            item: it,
            count,
            patch: Default::default(),
        }
    }

    fn test_world(tag: &str) -> World {
        let dir = std::env::temp_dir().join(format!(
            "beichen-bedrock-stack-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        World::open(dir, None).expect("open test world")
    }

    fn slot_ref(container: BedrockContainer, slot: u8) -> StackSlotRef {
        StackSlotRef {
            container,
            slot,
            stack_network_id: 1,
            dynamic_container_id: None,
        }
    }

    fn make_ctx<'a>(
        inv: &'a mut Inventory,
        world: &'a World,
        ench: &'a mc_rules::enchant::Enchantments,
        creative: bool,
        xp_level: i32,
    ) -> MenuCtx<'a> {
        MenuCtx {
            inv,
            world,
            maps: None,
            creative,
            enchantments: ench,
            spectator: false,
            xp_level,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        }
    }

    #[test]
    fn split_merge_and_swap_in_player_inventory() {
        let world = test_world("split");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:cobblestone", 64)); // hotbar 0
        inv.slots[37] = to_slot(item("minecraft:dirt", 10)); // hotbar 1
        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::default();

        // 1. Split 32 cobblestone from hotbar 0 -> cursor -> hotbar 2
        let req = StackRequest {
            request_id: 1,
            actions: vec![
                StackAction::Take {
                    count: 32,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::Cursor, 0),
                },
                StackAction::Place {
                    count: 32,
                    src: slot_ref(BedrockContainer::Cursor, 0),
                    dst: slot_ref(BedrockContainer::Hotbar, 2),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut menu, &req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).count, 32);
        assert_eq!(slot_item(&inv.slots[38]).count, 32);
        assert!(inv.carried.0.is_none());

        // 2. Merge 16 back from hotbar 2 into hotbar 0
        let req2 = StackRequest {
            request_id: 2,
            actions: vec![StackAction::Place {
                count: 16,
                src: slot_ref(BedrockContainer::Hotbar, 2),
                dst: slot_ref(BedrockContainer::Hotbar, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp2 = execute_request(&mut ctx, &mut menu, &req2, &mut id_gen);
        assert_eq!(resp2.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).count, 48);
        assert_eq!(slot_item(&inv.slots[38]).count, 16);

        // 3. Swap hotbar 0 (cobblestone 48) and hotbar 1 (dirt 10)
        let req3 = StackRequest {
            request_id: 3,
            actions: vec![StackAction::Swap {
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::Hotbar, 1),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp3 = execute_request(&mut ctx, &mut menu, &req3, &mut id_gen);
        assert_eq!(resp3.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).item.name(), "minecraft:dirt");
        assert_eq!(slot_item(&inv.slots[36]).count, 10);
        assert_eq!(slot_item(&inv.slots[37]).item.name(), "minecraft:cobblestone");
        assert_eq!(slot_item(&inv.slots[37]).count, 48);
    }

    #[test]
    fn shift_move_and_chest_transfer() {
        let world = test_world("chest");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:diamond", 12)); // hotbar 0
        let mut chest = menus::chest_menu(BlockPos::new(0, 64, 0), None, 1, 3, vec![]);
        let mut id_gen = StackNetworkIdGen::default();

        // Shift-move from hotbar 0 directly into chest slot 5
        let req = StackRequest {
            request_id: 10,
            actions: vec![StackAction::Place {
                count: 12,
                src: slot_ref(BedrockContainer::HotbarAndInventory, 0),
                dst: slot_ref(BedrockContainer::Container, 5),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut chest, &req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert!(inv.slots[36].0.is_none());
        assert_eq!(slot_item(&chest.locals[5]).item.name(), "minecraft:diamond");
        assert_eq!(slot_item(&chest.locals[5]).count, 12);

        // Take 4 back from chest slot 5 into main inventory slot 9
        let req2 = StackRequest {
            request_id: 11,
            actions: vec![StackAction::Take {
                count: 4,
                src: slot_ref(BedrockContainer::Container, 5),
                dst: slot_ref(BedrockContainer::Inventory, 9),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp2 = execute_request(&mut ctx, &mut chest, &req2, &mut id_gen);
        assert_eq!(resp2.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&chest.locals[5]).count, 8);
        assert_eq!(slot_item(&inv.slots[9]).item.name(), "minecraft:diamond");
        assert_eq!(slot_item(&inv.slots[9]).count, 4);
    }

    #[test]
    fn crafting_2x2_and_3x3_via_created_output() {
        let world = test_world("craft");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:oak_log", 2)); // hotbar 0
        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::default();

        // 2x2: put 1 oak_log in CraftingInput slot 28 -> CraftRecipe -> take 4 oak_planks from CreatedOutput to hotbar 1
        let req = StackRequest {
            request_id: 20,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::CraftingInput, 28),
                },
                StackAction::CraftRecipe {
                    recipe_network_id: 1,
                    times_crafted: 1,
                },
                StackAction::Take {
                    count: 4,
                    src: slot_ref(BedrockContainer::CreatedOutput, 0),
                    dst: slot_ref(BedrockContainer::Hotbar, 1),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut menu, &req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).count, 1);
        assert_eq!(slot_item(&inv.slots[37]).item.name(), "minecraft:oak_planks");
        assert_eq!(slot_item(&inv.slots[37]).count, 4);

        // 3x3 crafting table: 4 oak_planks in 2x2 pattern -> crafting_table!
        let mut craft_menu = menus::crafting_menu(BlockPos::new(0, 64, 0), 2);
        let req3x3 = StackRequest {
            request_id: 21,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::CraftingInput, 32),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::CraftingInput, 33),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::CraftingInput, 35),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::CraftingInput, 36),
                },
                StackAction::CraftRecipe {
                    recipe_network_id: 2,
                    times_crafted: 1,
                },
                StackAction::Take {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 0),
                    dst: slot_ref(BedrockContainer::Hotbar, 2),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp3x3 = execute_request(&mut ctx, &mut craft_menu, &req3x3, &mut id_gen);
        assert_eq!(resp3x3.status, StackResponseStatus::Ok);
        assert!(inv.slots[37].0.is_none());
        assert_eq!(slot_item(&inv.slots[38]).item.name(), "minecraft:crafting_table");
        assert_eq!(slot_item(&inv.slots[38]).count, 1);
    }

    #[test]
    fn furnace_fuel_and_input_validation_with_atomic_rollback() {
        let world = test_world("furnace");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:raw_iron", 8));
        inv.slots[37] = to_slot(item("minecraft:coal", 4));
        inv.slots[38] = to_slot(item("minecraft:dirt", 4));
        let mut furnace = menus::furnace_menu(BlockPos::new(0, 64, 0), FurnaceKind::Furnace, 3);
        let mut id_gen = StackNetworkIdGen::default();

        // Valid: iron -> ingredient, coal -> fuel
        let ok_req = StackRequest {
            request_id: 30,
            actions: vec![
                StackAction::Place {
                    count: 8,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::FurnaceIngredient, 0),
                },
                StackAction::Place {
                    count: 4,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::FurnaceFuel, 1),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut furnace, &ok_req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&furnace.locals[0]).item.name(), "minecraft:raw_iron");
        assert_eq!(slot_item(&furnace.locals[1]).item.name(), "minecraft:coal");

        // Invalid: placing dirt into FurnaceFuel after taking coal must roll back BOTH actions!
        let bad_req = StackRequest {
            request_id: 31,
            actions: vec![
                StackAction::Take {
                    count: 4,
                    src: slot_ref(BedrockContainer::FurnaceFuel, 1),
                    dst: slot_ref(BedrockContainer::Hotbar, 1),
                },
                StackAction::Place {
                    count: 4,
                    src: slot_ref(BedrockContainer::Hotbar, 2),
                    dst: slot_ref(BedrockContainer::FurnaceFuel, 1),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp_bad = execute_request(&mut ctx, &mut furnace, &bad_req, &mut id_gen);
        assert_eq!(resp_bad.status, StackResponseStatus::Error);
        assert_eq!(slot_item(&furnace.locals[1]).item.name(), "minecraft:coal");
        assert_eq!(slot_item(&furnace.locals[1]).count, 4);
        assert_eq!(slot_item(&inv.slots[38]).count, 4);
    }

    #[test]
    fn anvil_rename_and_drop_action() {
        let world = test_world("anvil");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:diamond_sword", 1));
        inv.slots[37] = to_slot(item("minecraft:apple", 5));
        let mut anvil = menus::anvil_menu(BlockPos::new(0, 64, 0), 4);
        let mut id_gen = StackNetworkIdGen::default();

        // Put sword in anvil input, rename via filter_strings, take result with sufficient XP level.
        let req = StackRequest {
            request_id: 40,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::AnvilInput, 0),
                },
                StackAction::CraftRecipe {
                    recipe_network_id: 0,
                    times_crafted: 1,
                },
                StackAction::Take {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 0),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec!["Excalibur".into()],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 10);
        let resp = execute_request(&mut ctx, &mut anvil, &req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert!(ctx.xp_drain >= 1);
        let renamed = slot_item(&inv.slots[36]);
        assert_eq!(renamed.item.name(), "minecraft:diamond_sword");
        match crate::patched_id(&renamed, comp::CUSTOM_NAME) {
            Some(DataComponent::Component(t)) => {
                assert_eq!(t.content, mc_protocol::text::TextContent::Text("Excalibur".into()));
            }
            other => panic!("expected renamed sword, got {other:?}"),
        }

        // Drop 2 apples from hotbar 1
        let drop_req = StackRequest {
            request_id: 41,
            actions: vec![StackAction::Drop {
                count: 2,
                src: slot_ref(BedrockContainer::Hotbar, 1),
                randomly: false,
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 10);
        let drop_resp = execute_request(&mut ctx, &mut anvil, &drop_req, &mut id_gen);
        assert_eq!(drop_resp.status, StackResponseStatus::Ok);
        assert_eq!(ctx.drops.len(), 1);
        assert_eq!(ctx.drops[0].0.item.name(), "minecraft:apple");
        assert_eq!(ctx.drops[0].0.count, 2);
        assert_eq!(slot_item(&inv.slots[37]).count, 3);
    }

    #[test]
    fn bedrock_manual_craft_with_explicit_consume_and_auto_craft_verify_ingredients() {
        let world = test_world("bedrock-craft-consume");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:oak_log", 3)); // hotbar 0
        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::new(100_000);

        // Step 1: Move 1 oak_log into 2x2 grid slot 28.
        let put_req = StackRequest {
            request_id: 50,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::CraftingInput, 28),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut menu, &put_req, &mut id_gen).status, StackResponseStatus::Ok);

        // Step 2: Real Bedrock craft sequence: CraftRecipe + CraftResultsDeprecated + Consume(CraftingInput 28) + Place(CreatedOutput 50 -> Cursor 0).
        let craft_req = StackRequest {
            request_id: 51,
            actions: vec![
                StackAction::CraftRecipe {
                    recipe_network_id: 1,
                    times_crafted: 1,
                },
                StackAction::CraftResultsDeprecated {
                    results: vec![item("minecraft:oak_planks", 4)],
                    times_crafted: 1,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::CraftingInput, 28),
                },
                StackAction::Place {
                    count: 4,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Cursor, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut menu, &craft_req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert!(menu.locals[1].0.is_none(), "grid slot 28 should be consumed");
        assert_eq!(slot_item(&inv.carried).item.name(), "minecraft:oak_planks");
        assert_eq!(slot_item(&inv.carried).count, 4);

        // Step 3: Recipe-book CraftRecipeAuto directly from hotbar 0 -> hotbar 1.
        let auto_req = StackRequest {
            request_id: 52,
            actions: vec![
                StackAction::CraftRecipeAuto {
                    recipe_network_id: 1,
                    times_crafted: 1,
                    resolved_output: Some(item("minecraft:oak_planks", 4)),
                    required_ingredients: vec![(Item::from_name("minecraft:oak_log").unwrap(), 1)],
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                },
                StackAction::Place {
                    count: 4,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 1),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let auto_resp = execute_request(&mut ctx, &mut menu, &auto_req, &mut id_gen);
        assert_eq!(auto_resp.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).count, 1);
        assert_eq!(slot_item(&inv.slots[37]).item.name(), "minecraft:oak_planks");
        assert_eq!(slot_item(&inv.slots[37]).count, 4);

        // Step 4: Forged CraftRecipeAuto missing required Consume must reject & roll back!
        let bad_auto = StackRequest {
            request_id: 53,
            actions: vec![
                StackAction::CraftRecipeAuto {
                    recipe_network_id: 1,
                    times_crafted: 1,
                    resolved_output: Some(item("minecraft:oak_planks", 4)),
                    required_ingredients: vec![(Item::from_name("minecraft:oak_log").unwrap(), 1)],
                },
                StackAction::Place {
                    count: 4,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 2),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let bad_resp = execute_request(&mut ctx, &mut menu, &bad_auto, &mut id_gen);
        assert_eq!(bad_resp.status, StackResponseStatus::Error);
        assert!(inv.slots[38].0.is_none());
    }

    #[test]
    fn extended_containers_barrel_shulker_blast_smoker_cartography_crafter_horse() {
        let world = test_world("ext-containers");
        let ench = mc_rules::enchant::registry();
        let mut id_gen = StackNetworkIdGen::new(200_000);

        // Verify from_u8 covers all 13 newly added container IDs and rejects unknown IDs.
        for (raw, expected) in [
            (27, BedrockContainer::HorseEquip),
            (30, BedrockContainer::ShulkerBox),
            (31, BedrockContainer::TradeIngredient1),
            (32, BedrockContainer::TradeIngredient2),
            (33, BedrockContainer::TradeResult),
            (45, BedrockContainer::BlastFurnaceIngredient),
            (46, BedrockContainer::SmokerIngredient),
            (55, BedrockContainer::CartographyInput),
            (56, BedrockContainer::CartographyAdditional),
            (57, BedrockContainer::CartographyResult),
            (58, BedrockContainer::Barrel),
            (62, BedrockContainer::Crafter),
            (63, BedrockContainer::Dynamic),
        ] {
            assert_eq!(BedrockContainer::from_u8(raw), Some(expected));
        }
        assert_eq!(BedrockContainer::from_u8(255), None);

        // 1. Barrel (58)
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:emerald", 10));
        let mut barrel = menus::chest_menu(BlockPos::new(0, 64, 0), None, 1, 3, vec![]);
        let req_barrel = StackRequest {
            request_id: 60,
            actions: vec![StackAction::Place {
                count: 6,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::Barrel, 4),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut barrel, &req_barrel, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&barrel.locals[4]).count, 6);
        assert_eq!(slot_item(&inv.slots[36]).count, 4);

        // 2. ShulkerBox (30)
        let mut shulker = menus::shulker_menu(BlockPos::new(1, 64, 0), 2, vec![]);
        let req_shulker = StackRequest {
            request_id: 61,
            actions: vec![StackAction::Place {
                count: 4,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::ShulkerBox, 2),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut shulker, &req_shulker, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&shulker.locals[2]).count, 4);

        // 3. BlastFurnaceIngredient (45) & SmokerIngredient (46)
        inv.slots[36] = to_slot(item("minecraft:raw_iron", 5));
        inv.slots[37] = to_slot(item("minecraft:porkchop", 3));
        let mut blast = menus::furnace_menu(BlockPos::new(2, 64, 0), FurnaceKind::BlastFurnace, 3);
        let req_blast = StackRequest {
            request_id: 62,
            actions: vec![StackAction::Place {
                count: 5,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::BlastFurnaceIngredient, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut blast, &req_blast, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&blast.locals[0]).item.name(), "minecraft:raw_iron");

        let mut smoker = menus::furnace_menu(BlockPos::new(3, 64, 0), FurnaceKind::Smoker, 4);
        let req_smoker = StackRequest {
            request_id: 63,
            actions: vec![StackAction::Place {
                count: 3,
                src: slot_ref(BedrockContainer::Hotbar, 1),
                dst: slot_ref(BedrockContainer::SmokerIngredient, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut smoker, &req_smoker, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&smoker.locals[0]).item.name(), "minecraft:porkchop");

        // 4. CartographyInput (55) & CartographyAdditional (56)
        let mut filled_map = item("minecraft:filled_map", 1);
        filled_map.patch.set(comp::MAP_ID, DataComponent::MapId(1));
        inv.slots[36] = to_slot(filled_map);
        inv.slots[37] = to_slot(item("minecraft:paper", 2));
        let mut carto = menus::cartography_menu(BlockPos::new(4, 64, 0), 5);
        let req_carto = StackRequest {
            request_id: 64,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::CartographyInput, 12),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::CartographyAdditional, 13),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut carto, &req_carto, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&carto.locals[0]).item.name(), "minecraft:filled_map");
        assert_eq!(slot_item(&carto.locals[1]).item.name(), "minecraft:paper");

        // 5. Crafter (62)
        inv.slots[36] = to_slot(item("minecraft:iron_ingot", 3));
        let mut crafter = menus::crafter_menu(BlockPos::new(5, 64, 0), 6, vec![], [false; 9], 0);
        let req_crafter = StackRequest {
            request_id: 65,
            actions: vec![StackAction::Place {
                count: 3,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::Crafter, 4),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut crafter, &req_crafter, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&crafter.locals[4]).item.name(), "minecraft:iron_ingot");
        assert_eq!(slot_item(&crafter.locals[4]).count, 3);

        // 6. HorseEquip (27) on MountInventory (saddle slot 0, horse armor slot 1)
        inv.slots[36] = to_slot(item("minecraft:saddle", 1));
        inv.slots[37] = to_slot(item("minecraft:diamond_horse_armor", 1));
        let mut horse = menus::mount_inventory_menu(
            100,
            "minecraft:horse",
            7,
            vec![],
            empty_stack(),
            empty_stack(),
        );
        let req_horse = StackRequest {
            request_id: 66,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::HorseEquip, 0),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::HorseEquip, 1),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut horse, &req_horse, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&horse.locals[0]).item.name(), "minecraft:saddle");
        assert_eq!(slot_item(&horse.locals[1]).item.name(), "minecraft:diamond_horse_armor");

        // 7. Legacy TradeIngredient1 (31) / TradeIngredient2 (32) + from_u8 coverage for all 13 new IDs
        inv.slots[36] = to_slot(item("minecraft:emerald", 5));
        inv.slots[37] = to_slot(item("minecraft:book", 1));
        let mut merchant = menus::merchant_menu(
            8,
            200,
            mc_protocol::item::MerchantOffers::new(),
            1,
            0,
            true,
            false,
        );
        let req_trade = StackRequest {
            request_id: 67,
            actions: vec![
                StackAction::Place {
                    count: 3,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::TradeIngredient1, 4),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::TradeIngredient2, 5),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut merchant, &req_trade, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&merchant.locals[0]).item.name(), "minecraft:emerald");
        assert_eq!(slot_item(&merchant.locals[0]).count, 3);
        assert_eq!(slot_item(&merchant.locals[1]).item.name(), "minecraft:book");

        for (raw, expected) in [
            (27, BedrockContainer::HorseEquip),
            (30, BedrockContainer::ShulkerBox),
            (31, BedrockContainer::TradeIngredient1),
            (32, BedrockContainer::TradeIngredient2),
            (33, BedrockContainer::TradeResult),
            (45, BedrockContainer::BlastFurnaceIngredient),
            (46, BedrockContainer::SmokerIngredient),
            (55, BedrockContainer::CartographyInput),
            (56, BedrockContainer::CartographyAdditional),
            (57, BedrockContainer::CartographyResult),
            (58, BedrockContainer::Barrel),
            (62, BedrockContainer::Crafter),
            (63, BedrockContainer::Dynamic),
        ] {
            assert_eq!(BedrockContainer::from_u8(raw), Some(expected));
        }
    }

    #[test]
    fn craft_recipe_auto_tagged_enforces_3x3_station_and_matches_plank_tags() {
        let world = test_world("auto-tagged");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        let oak_planks = Item::from_name("minecraft:oak_planks").unwrap();
        let spruce_planks = Item::from_name("minecraft:spruce_planks").unwrap();
        inv.slots[36] = to_slot(item("minecraft:oak_planks", 4));
        inv.slots[37] = to_slot(item("minecraft:spruce_planks", 4));
        let mut player_menu = Menu::inventory();
        let mut craft_table = menus::crafting_menu(BlockPos::new(0, 64, 0), 1);
        let mut id_gen = StackNetworkIdGen::new(210_000);

        // Chest requires 8 #planks and a 3x3 crafting table -> MUST fail in 2x2 player inventory!
        let chest_req = StackRequest {
            request_id: 70,
            actions: vec![
                StackAction::CraftRecipeAutoTagged {
                    recipe_network_id: 99,
                    times_crafted: 1,
                    requires_3x3: true,
                    resolved_output: Some(item("minecraft:chest", 1)),
                    required_ingredient_groups: vec![(vec![oak_planks, spruce_planks], 8)],
                },
                StackAction::Consume {
                    count: 4,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                },
                StackAction::Consume {
                    count: 4,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                },
                StackAction::Create { results_slot: 0 },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 2),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request(&mut ctx, &mut player_menu, &chest_req, &mut id_gen).status,
            StackResponseStatus::Error,
            "3x3 recipe must be rejected in 2x2 inventory"
        );
        assert_eq!(slot_item(&inv.slots[36]).count, 4, "atomic rollback preserved oak_planks");
        assert_eq!(slot_item(&inv.slots[37]).count, 4, "atomic rollback preserved spruce_planks");

        // Same request in a 3x3 CraftingTable MUST succeed, consuming 4 oak + 4 spruce planks!
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp = execute_request(&mut ctx, &mut craft_table, &chest_req, &mut id_gen);
        assert_eq!(resp.status, StackResponseStatus::Ok);
        assert!(inv.slots[36].0.is_none());
        assert!(inv.slots[37].0.is_none());
        assert_eq!(slot_item(&inv.slots[38]).item.name(), "minecraft:chest");
        assert_eq!(slot_item(&inv.slots[38]).count, 1);
    }

    #[test]
    fn craft_creative_anvil_optional_grindstone_loom_and_beacon_payment() {
        let world = test_world("workstations-ext");
        let ench = mc_rules::enchant::registry();
        let mut id_gen = StackNetworkIdGen::new(220_000);

        // 1. CraftCreative with resolved_item (succeeds in creative, rejected in survival)
        let mut inv = Inventory::default();
        let mut pmenu = Menu::inventory();
        let creative_req = StackRequest {
            request_id: 80,
            actions: vec![
                StackAction::CraftCreative {
                    creative_item_network_id: 42,
                    times_crafted: 1,
                    resolved_item: Some(item("minecraft:diamond_block", 64)),
                },
                StackAction::Place {
                    count: 64,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut pmenu, &creative_req, &mut id_gen).status, StackResponseStatus::Error);
        let mut ctx = make_ctx(&mut inv, &world, &ench, true, 0);
        assert_eq!(execute_request(&mut ctx, &mut pmenu, &creative_req, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).item.name(), "minecraft:diamond_block");
        assert_eq!(slot_item(&inv.slots[36]).count, 64);

        // 2. CraftRecipeOptional (Anvil rename with filter_string_index + explicit Consume)
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:iron_sword", 1));
        let mut anvil = menus::anvil_menu(BlockPos::new(0, 64, 0), 10);
        let put_sword = StackRequest {
            request_id: 81,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::AnvilInput, 1),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 10);
        assert_eq!(execute_request(&mut ctx, &mut anvil, &put_sword, &mut id_gen).status, StackResponseStatus::Ok);
        let anvil_opt = StackRequest {
            request_id: 82,
            actions: vec![
                StackAction::CraftRecipeOptional {
                    recipe_network_id: 0,
                    filter_string_index: 0,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::AnvilInput, 1),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec!["Blade".into()],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 10);
        assert_eq!(execute_request(&mut ctx, &mut anvil, &anvil_opt, &mut id_gen).status, StackResponseStatus::Ok);
        assert!(ctx.xp_drain >= 1);
        assert!(anvil.locals[0].0.is_none());
        assert_eq!(slot_item(&inv.slots[36]).item.name(), "minecraft:iron_sword");

        // 3. CraftGrindstone (disenchant an enchanted sword and award XP)
        let mut inv = Inventory::default();
        let mut ench_sword = item("minecraft:diamond_sword", 1);
        let sharp_id =
            mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness").map(i32::from).unwrap_or(0);
        ench_sword.patch.set(
            comp::ENCHANTMENTS,
            DataComponent::Enchantments(vec![(sharp_id, 3)]),
        );
        inv.slots[36] = to_slot(ench_sword);
        let mut grind = menus::grindstone_menu(BlockPos::new(0, 64, 0), 11);
        let put_grind = StackRequest {
            request_id: 83,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::GrindstoneInput, 16),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut grind, &put_grind, &mut id_gen).status, StackResponseStatus::Ok);
        let grind_req = StackRequest {
            request_id: 84,
            actions: vec![
                StackAction::CraftGrindstone {
                    recipe_network_id: 0,
                    times_crafted: 1,
                    cost: 0,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::GrindstoneInput, 16),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut grind, &grind_req, &mut id_gen).status, StackResponseStatus::Ok);
        assert!(ctx.xp_award > 0, "disenchanting must award XP");
        assert_eq!(slot_item(&inv.slots[36]).item.name(), "minecraft:diamond_sword");
        assert!(crate::enchantments_for_crafting(&slot_item(&inv.slots[36])).is_empty());

        // 4. CraftLoom (apply "bs" bottom stripe with red dye onto white banner)
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:white_banner", 1));
        inv.slots[37] = to_slot(item("minecraft:red_dye", 2));
        let mut loom = menus::loom_menu(BlockPos::new(0, 64, 0), 12);
        let put_loom = StackRequest {
            request_id: 85,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::LoomInput, 9),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::LoomDye, 10),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut loom, &put_loom, &mut id_gen).status, StackResponseStatus::Ok);
        let loom_req = StackRequest {
            request_id: 86,
            actions: vec![
                StackAction::CraftLoom {
                    pattern_id: "bs".into(),
                    times_crafted: 1,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::LoomInput, 9),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::LoomDye, 10),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut loom, &loom_req, &mut id_gen).status, StackResponseStatus::Ok);
        let out_banner = slot_item(&inv.slots[36]);
        assert_eq!(out_banner.item.name(), "minecraft:white_banner");
        assert_eq!(crate::loom::banner_layers(&out_banner).len(), 1);

        // 5. BeaconPayment (tier-1 speed accepted, tier-3 strength rejected & rolled back)
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:iron_ingot", 2));
        let mut beacon = crate::beacon::beacon_menu(BlockPos::new(0, 64, 0), 13);
        beacon.data[0] = 1; // tier 1 pyramid
        let put_pay = StackRequest {
            request_id: 87,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref(BedrockContainer::Hotbar, 0),
                dst: slot_ref(BedrockContainer::BeaconPayment, 27),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut beacon, &put_pay, &mut id_gen).status, StackResponseStatus::Ok);

        // Tier-3 Strength (5) must fail on a tier-1 pyramid and keep payment intact.
        let bad_beacon = StackRequest {
            request_id: 88,
            actions: vec![
                StackAction::BeaconPayment {
                    primary_effect: 5,
                    secondary_effect: 0,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::BeaconPayment, 27),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut beacon, &bad_beacon, &mut id_gen).status, StackResponseStatus::Error);
        assert!(crate::beacon::has_payment(&beacon));

        // Tier-1 Speed (1) must succeed and consume payment.
        let ok_beacon = StackRequest {
            request_id: 89,
            actions: vec![
                StackAction::BeaconPayment {
                    primary_effect: 1,
                    secondary_effect: 0,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::BeaconPayment, 27),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut beacon, &ok_beacon, &mut id_gen).status, StackResponseStatus::Ok);
        assert!(!crate::beacon::has_payment(&beacon));
        assert_eq!(crate::beacon::decode_effect(beacon.data[1]), Some("minecraft:speed"));
    }

    fn slot_ref_id(container: BedrockContainer, slot: u8, stack_network_id: i32) -> StackSlotRef {
        StackSlotRef {
            container,
            slot,
            stack_network_id,
            dynamic_container_id: None,
        }
    }

    fn dyn_ref(dynamic_id: u32, slot: u8) -> StackSlotRef {
        StackSlotRef {
            container: BedrockContainer::Dynamic,
            slot,
            stack_network_id: 0,
            dynamic_container_id: Some(dynamic_id),
        }
    }

    fn bundle_contents(stack: &ItemStack) -> Vec<ItemStack> {
        crate::bundle::contents_of(stack)
            .unwrap_or_default()
            .iter()
            .map(crate::bundle::template_to_stack)
            .collect()
    }

    fn tally_stack_recursive(stack: &ItemStack, counts: &mut HashMap<u16, i64>) {
        if stack.is_empty() {
            return;
        }
        *counts.entry(stack.item.0).or_insert(0) += stack.count as i64;
        if let Some(templates) = crate::bundle::contents_of(stack) {
            for t in templates {
                let inner = crate::bundle::template_to_stack(&t);
                tally_stack_recursive(&inner, counts);
            }
        }
    }

    fn tally_world_items(inv: &Inventory, drops: &[(ItemStack, bool)]) -> HashMap<u16, i64> {
        let mut counts = HashMap::new();
        for slot in &inv.slots {
            if let Some(s) = &slot.0 {
                tally_stack_recursive(s, &mut counts);
            }
        }
        if let Some(c) = &inv.carried.0 {
            tally_stack_recursive(c, &mut counts);
        }
        for (d, _) in drops {
            tally_stack_recursive(d, &mut counts);
        }
        counts
    }

    #[test]
    fn latency_grace_ring_validates_in_flight_rotations_and_rejects_changes_or_expiry() {
        let world = test_world("grace-ring");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        let cobble64 = item("minecraft:cobblestone", 64);
        let cobble63 = item("minecraft:cobblestone", 63);
        let dirt64 = item("minecraft:dirt", 64);
        let mut cobble64_named = cobble64.clone();
        cobble64_named.patch.set(
            comp::CUSTOM_NAME,
            DataComponent::Component(Box::new(mc_protocol::text::Text::literal("Rock"))),
        );

        let mut session = BedrockStackSessionState::new();
        let key = (BedrockContainer::Hotbar, 0);

        // 1. Direct unit checks on 2-slot circular grace ring & 5-tick TTL.
        session.set_slot_network_id(key, 10);
        assert!(session.validate_stack_network_id(key, 10, &cobble64, 100));
        assert!(!session.validate_stack_network_id(key, 99, &cobble64, 100));
        assert!(!session.validate_stack_network_id(key, 0, &cobble64, 100));

        // Rotate 10 -> 20 at tick 100 (e.g. server pushed InventorySlot sync for unchanged stack).
        session.record_slot_id_rotation(key, 10, 20, &cobble64, 100);
        assert!(session.validate_stack_network_id(key, 20, &cobble64, 100));
        // Old ID 10 passes within 5 ticks (ticks 100..=105) when fingerprint matches.
        assert!(session.validate_stack_network_id(key, 10, &cobble64, 100));
        assert!(session.validate_stack_network_id(key, 10, &cobble64, 103));
        assert!(session.validate_stack_network_id(key, 10, &cobble64, 105));
        // Aliased container name resolves to the exact same grace ring.
        assert!(session.validate_stack_network_id(
            (BedrockContainer::HotbarAndInventory, 0),
            10,
            &cobble64,
            105
        ));
        assert!(session.validate_stack_network_id(
            (BedrockContainer::Inventory, 0),
            10,
            &cobble64,
            105
        ));

        // Fingerprint mismatch rejects stale ID even within TTL!
        assert!(!session.validate_stack_network_id(key, 10, &cobble63, 102));
        assert!(!session.validate_stack_network_id(key, 10, &dirt64, 102));
        assert!(!session.validate_stack_network_id(key, 10, &cobble64_named, 102));
        assert!(!session.validate_stack_network_id(key, 10, &empty_stack(), 102));

        // TTL expiry (> 5 ticks => tick 106) rejects stale ID even when item is unchanged!
        assert!(!session.validate_stack_network_id(key, 10, &cobble64, 106));

        // 2-slot circular eviction: rotate 20 -> 30 (tick 101), then 30 -> 40 (tick 102).
        session.record_slot_id_rotation(key, 20, 30, &cobble64, 101);
        assert!(session.validate_stack_network_id(key, 10, &cobble64, 102));
        assert!(session.validate_stack_network_id(key, 20, &cobble64, 102));
        assert!(session.validate_stack_network_id(key, 30, &cobble64, 102));
        session.record_slot_id_rotation(key, 30, 40, &cobble64, 102);
        assert!(
            !session.validate_stack_network_id(key, 10, &cobble64, 102),
            "2-slot grace ring must evict oldest ID (10) on third rotation"
        );
        assert!(session.validate_stack_network_id(key, 20, &cobble64, 102));
        assert!(session.validate_stack_network_id(key, 30, &cobble64, 102));
        assert!(session.validate_stack_network_id(key, 40, &cobble64, 102));

        // 2. End-to-end execution via `execute_request_with_session`.
        inv.slots[36] = to_slot(cobble64.clone()); // hotbar 0
        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::new(500);
        let mut sess = BedrockStackSessionState::new();
        sess.set_slot_network_id((BedrockContainer::Hotbar, 0), 100);
        sess.set_slot_network_id((BedrockContainer::Hotbar, 1), 0);
        sess.record_slot_id_rotation((BedrockContainer::Hotbar, 0), 100, 101, &cobble64, 200);

        // Stale ID 100 after TTL (tick 206) must fail, roll back, and report touched_slots + Cursor(0).
        let expired_req = StackRequest {
            request_id: 901,
            actions: vec![StackAction::Take {
                count: 16,
                src: slot_ref_id(BedrockContainer::Hotbar, 0, 100),
                dst: slot_ref_id(BedrockContainer::Hotbar, 1, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let expired_resp =
            execute_request_with_session(&mut ctx, &mut menu, &expired_req, &mut id_gen, &mut sess, 206);
        assert_eq!(expired_resp.status, StackResponseStatus::Error);
        assert!(expired_resp.containers.is_empty());
        assert!(expired_resp.touched_slots.contains(&(BedrockContainer::Hotbar, 0)));
        assert!(expired_resp.touched_slots.contains(&(BedrockContainer::Hotbar, 1)));
        assert!(expired_resp.touched_slots.contains(&(BedrockContainer::Cursor, 0)));
        assert_eq!(slot_item(&inv.slots[36]).count, 64);
        assert!(inv.slots[37].0.is_none());

        // Same in-flight click at tick 204 (within 5 ticks) MUST succeed via the grace ring!
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let ok_resp =
            execute_request_with_session(&mut ctx, &mut menu, &expired_req, &mut id_gen, &mut sess, 204);
        assert_eq!(ok_resp.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).count, 48);
        assert_eq!(slot_item(&inv.slots[37]).count, 16);

        // Now Hotbar 0 mutated (64 -> 48) and got a new ID; replaying old ID 100 or 101 MUST fail!
        let replay_req = StackRequest {
            request_id: 902,
            actions: vec![StackAction::Take {
                count: 8,
                src: slot_ref_id(BedrockContainer::Hotbar, 0, 101),
                dst: slot_ref_id(BedrockContainer::Hotbar, 2, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let replay_resp =
            execute_request_with_session(&mut ctx, &mut menu, &replay_req, &mut id_gen, &mut sess, 204);
        assert_eq!(replay_resp.status, StackResponseStatus::Error);
        assert_eq!(slot_item(&inv.slots[36]).count, 48);
        assert!(inv.slots[38].0.is_none());
    }

    #[test]
    fn bundle_dynamic_insert_extract_partial_weight_and_shulker_rejection() {
        let world = test_world("bundle-ops");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        let bundle = item("minecraft:bundle", 1);
        inv.slots[36] = to_slot(bundle.clone()); // hotbar 0
        inv.slots[37] = to_slot(item("minecraft:cobblestone", 32)); // hotbar 1
        inv.slots[38] = to_slot(item("minecraft:ender_pearl", 10)); // hotbar 2 (max_stack 16 => weight 4 each)
        inv.slots[39] = to_slot(item("minecraft:dirt", 4)); // hotbar 3
        inv.slots[40] = to_slot(item("minecraft:shulker_box", 1)); // hotbar 4
        inv.slots[41] = to_slot(item("minecraft:red_shulker_box", 1)); // hotbar 5

        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::new(1000);
        let mut sess = BedrockStackSessionState::new();
        assert!(sess.bind_bundle_from_stack(77, BedrockContainer::Hotbar, 0, &bundle));

        // 1. Insert 20 cobblestone into Dynamic(77, 0).
        let req_ins1 = StackRequest {
            request_id: 100,
            actions: vec![StackAction::Place {
                count: 20,
                src: slot_ref_id(BedrockContainer::Hotbar, 1, 0),
                dst: dyn_ref(77, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp1 = execute_request_with_session(&mut ctx, &mut menu, &req_ins1, &mut id_gen, &mut sess, 1);
        assert_eq!(resp1.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[37]).count, 12);
        let live_contents = bundle_contents(&slot_item(&inv.slots[36]));
        assert_eq!(live_contents.len(), 1);
        assert_eq!(live_contents[0].item.name(), "minecraft:cobblestone");
        assert_eq!(live_contents[0].count, 20);
        // Response must contain BOTH the owning bundle slot (Hotbar 0) and Dynamic(77, 0)!
        assert!(resp1
            .containers
            .iter()
            .any(|c| c.container == BedrockContainer::Hotbar && c.slots.iter().any(|s| s.slot == 0)));
        assert!(resp1.containers.iter().any(|c| {
            c.container == BedrockContainer::Dynamic
                && c.dynamic_container_id == Some(77)
                && c.slots.iter().any(|s| s.slot == 0 && s.count == 20)
        }));

        // 2. Partial-stack merge: insert remaining 12 cobblestone into Dynamic(77, 0) => 32 total.
        let cobble_id = sess.current_slot_network_id((BedrockContainer::Hotbar, 1)).unwrap();
        let req_ins2 = StackRequest {
            request_id: 101,
            actions: vec![StackAction::Place {
                count: 12,
                src: slot_ref_id(BedrockContainer::Hotbar, 1, cobble_id),
                dst: dyn_ref(77, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp2 = execute_request_with_session(&mut ctx, &mut menu, &req_ins2, &mut id_gen, &mut sess, 2);
        assert_eq!(resp2.status, StackResponseStatus::Ok);
        assert!(inv.slots[37].0.is_none());
        let live_contents = bundle_contents(&slot_item(&inv.slots[36]));
        assert_eq!(live_contents.len(), 1);
        assert_eq!(live_contents[0].count, 32);

        // 3. Insert 8 ender pearls (weight 8 * 4 = 32 => 32 + 32 = 64/64 full!) at Dynamic(77, 1).
        let req_pearls = StackRequest {
            request_id: 102,
            actions: vec![StackAction::Place {
                count: 8,
                src: slot_ref_id(BedrockContainer::Hotbar, 2, 0),
                dst: dyn_ref(77, 1),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp3 = execute_request_with_session(&mut ctx, &mut menu, &req_pearls, &mut id_gen, &mut sess, 3);
        assert_eq!(resp3.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[38]).count, 2);
        let live_contents = bundle_contents(&slot_item(&inv.slots[36]));
        assert_eq!(live_contents.len(), 2);
        assert_eq!(live_contents[1].item.name(), "minecraft:ender_pearl");
        assert_eq!(live_contents[1].count, 8);

        // 4. Over-weight rejection: bundle is at 64/64 weight; inserting 1 dirt MUST fail!
        let req_over = StackRequest {
            request_id: 103,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref_id(BedrockContainer::Hotbar, 3, 0),
                dst: dyn_ref(77, 2),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp_over = execute_request_with_session(&mut ctx, &mut menu, &req_over, &mut id_gen, &mut sess, 4);
        assert_eq!(resp_over.status, StackResponseStatus::Error);
        assert_eq!(slot_item(&inv.slots[39]).count, 4);
        assert!(resp_over.touched_slots.contains(&(BedrockContainer::Hotbar, 0)));
        assert!(resp_over.touched_slots.contains(&(BedrockContainer::Hotbar, 3)));
        assert!(resp_over.touched_slots.contains(&(BedrockContainer::Cursor, 0)));

        // 5. Partial extract: take 8 cobblestone from Dynamic(77, 0) -> Hotbar 1 (leaving 24 in bundle).
        let req_ext = StackRequest {
            request_id: 104,
            actions: vec![StackAction::Take {
                count: 8,
                src: dyn_ref(77, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 1, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp_ext = execute_request_with_session(&mut ctx, &mut menu, &req_ext, &mut id_gen, &mut sess, 5);
        assert_eq!(resp_ext.status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[37]).count, 8);
        assert_eq!(bundle_contents(&slot_item(&inv.slots[36]))[0].count, 24);

        // 6. Shulker box rejection (both regular and dyed) even when weight room exists!
        for shulker_slot in [4u8, 5u8] {
            let req_shulker = StackRequest {
                request_id: 105 + shulker_slot as i32,
                actions: vec![StackAction::Place {
                    count: 1,
                    src: slot_ref_id(BedrockContainer::Hotbar, shulker_slot, 0),
                    dst: dyn_ref(77, 2),
                }],
                filter_strings: vec![],
            };
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            let resp_sh = execute_request_with_session(
                &mut ctx,
                &mut menu,
                &req_shulker,
                &mut id_gen,
                &mut sess,
                6,
            );
            assert_eq!(resp_sh.status, StackResponseStatus::Error);
            assert_eq!(slot_item(&inv.slots[36 + shulker_slot as usize]).count, 1);
        }

        // 7. Drop 4 cobblestone directly from Dynamic(77, 0).
        let req_drop = StackRequest {
            request_id: 111,
            actions: vec![StackAction::Drop {
                count: 4,
                src: dyn_ref(77, 0),
                randomly: false,
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let resp_drop = execute_request_with_session(&mut ctx, &mut menu, &req_drop, &mut id_gen, &mut sess, 7);
        assert_eq!(resp_drop.status, StackResponseStatus::Ok);
        assert_eq!(ctx.drops.len(), 1);
        assert_eq!(ctx.drops[0].0.count, 4);
        assert_eq!(bundle_contents(&slot_item(&inv.slots[36]))[0].count, 20);

        // 8. Creative Destroy directly from Dynamic(77, 0) fails in survival, succeeds in creative.
        let req_destroy = StackRequest {
            request_id: 112,
            actions: vec![StackAction::Destroy {
                count: 5,
                src: dyn_ref(77, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &req_destroy, &mut id_gen, &mut sess, 8).status,
            StackResponseStatus::Error
        );
        let mut ctx = make_ctx(&mut inv, &world, &ench, true, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &req_destroy, &mut id_gen, &mut sess, 8).status,
            StackResponseStatus::Ok
        );
        assert_eq!(bundle_contents(&slot_item(&inv.slots[36]))[0].count, 15);
    }

    #[test]
    fn bundle_anti_dupe_move_rebind_stale_drop_destroy_self_insert_and_close() {
        let world = test_world("bundle-antidupe");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();

        let mut bundle_a = item("minecraft:bundle", 1);
        crate::bundle::set_contents(
            &mut bundle_a,
            &[crate::bundle::stack_to_template(&item("minecraft:diamond", 10))],
        );
        let mut bundle_b = item("minecraft:red_bundle", 1);
        crate::bundle::set_contents(
            &mut bundle_b,
            &[crate::bundle::stack_to_template(&item("minecraft:emerald", 6))],
        );
        inv.slots[36] = to_slot(bundle_a.clone()); // hotbar 0
        inv.slots[37] = to_slot(bundle_b.clone()); // hotbar 1

        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::new(2000);
        let mut sess = BedrockStackSessionState::new();
        assert!(sess.bind_bundle_from_stack(1, BedrockContainer::Hotbar, 0, &bundle_a));
        assert!(sess.bind_bundle_from_stack(2, BedrockContainer::Hotbar, 1, &bundle_b));

        let initial_totals = tally_world_items(&inv, &[]);

        // 1. Self-insertion attempts (same container AND aliased HotbarAndInventory / Inventory) MUST fail!
        for container in [
            BedrockContainer::Hotbar,
            BedrockContainer::HotbarAndInventory,
            BedrockContainer::Inventory,
        ] {
            let self_ins = StackRequest {
                request_id: 201,
                actions: vec![StackAction::Place {
                    count: 1,
                    src: slot_ref_id(container, 0, 0),
                    dst: dyn_ref(1, 0),
                }],
                filter_strings: vec![],
            };
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            let resp = execute_request_with_session(&mut ctx, &mut menu, &self_ins, &mut id_gen, &mut sess, 10);
            assert_eq!(resp.status, StackResponseStatus::Error, "bundle self-insert must fail");
            assert_eq!(tally_world_items(&inv, &[]), initial_totals);
        }

        // 2. Move bundle_a from Hotbar 0 -> Hotbar 4; binding 1 MUST atomically rebind to Hotbar 4!
        let move_req = StackRequest {
            request_id: 202,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref_id(BedrockContainer::Hotbar, 0, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 4, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &move_req, &mut id_gen, &mut sess, 11).status,
            StackResponseStatus::Ok
        );
        assert!(inv.slots[36].0.is_none());
        assert_eq!(sess.get_bundle_binding(1).map(|b| (b.container, b.slot)), Some((BedrockContainer::Hotbar, 4)));

        // Extract 4 diamonds via Dynamic(1, 0) -> Hotbar 5: MUST decrement Hotbar 4's live bundle (no dupe)!
        let ext_req = StackRequest {
            request_id: 203,
            actions: vec![StackAction::Take {
                count: 4,
                src: dyn_ref(1, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 5, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &ext_req, &mut id_gen, &mut sess, 12).status,
            StackResponseStatus::Ok
        );
        assert_eq!(slot_item(&inv.slots[41]).count, 4); // hotbar 5
        assert_eq!(bundle_contents(&slot_item(&inv.slots[40]))[0].count, 6); // hotbar 4 reduced 10 -> 6
        assert_eq!(tally_world_items(&inv, &[]), initial_totals);

        // 3. Simultaneous Swap of bundle_a (Hotbar 4, dyn 1) and bundle_b (Hotbar 1, dyn 2)!
        let id4 = sess.current_slot_network_id((BedrockContainer::Hotbar, 4)).unwrap();
        let swap_bundles = StackRequest {
            request_id: 204,
            actions: vec![StackAction::Swap {
                src: slot_ref_id(BedrockContainer::Hotbar, 4, id4),
                dst: slot_ref_id(BedrockContainer::Hotbar, 1, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &swap_bundles, &mut id_gen, &mut sess, 13).status,
            StackResponseStatus::Ok
        );
        assert_eq!(sess.get_bundle_binding(1).map(|b| b.slot), Some(1));
        assert_eq!(sess.get_bundle_binding(2).map(|b| b.slot), Some(4));

        // Extracting from Dynamic(2, 0) extracts emeralds from Hotbar 4 (not diamonds!).
        let ext_b = StackRequest {
            request_id: 205,
            actions: vec![StackAction::Take {
                count: 2,
                src: dyn_ref(2, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 6, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &ext_b, &mut id_gen, &mut sess, 14).status,
            StackResponseStatus::Ok
        );
        assert_eq!(slot_item(&inv.slots[42]).item.name(), "minecraft:emerald");
        assert_eq!(slot_item(&inv.slots[42]).count, 2);
        assert_eq!(bundle_contents(&slot_item(&inv.slots[40]))[0].count, 4);
        assert_eq!(tally_world_items(&inv, &[]), initial_totals);

        // 4. Same-request Drop(bundle_a) + Dynamic(1, 0) extract MUST reject and roll back completely!
        let id1 = sess.current_slot_network_id((BedrockContainer::Hotbar, 1)).unwrap();
        let drop_and_extract = StackRequest {
            request_id: 206,
            actions: vec![
                StackAction::Drop {
                    count: 1,
                    src: slot_ref_id(BedrockContainer::Hotbar, 1, id1),
                    randomly: false,
                },
                StackAction::Take {
                    count: 2,
                    src: dyn_ref(1, 0),
                    dst: slot_ref_id(BedrockContainer::Hotbar, 7, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &drop_and_extract, &mut id_gen, &mut sess, 15).status,
            StackResponseStatus::Error
        );
        assert!(ctx.drops.is_empty(), "rolled-back drop must not spawn item");
        assert!(inv.slots[43].0.is_none());
        assert_eq!(sess.get_bundle_binding(1).map(|b| b.slot), Some(1), "binding restored on rollback");
        assert_eq!(tally_world_items(&inv, &[]), initial_totals);

        // 5. Drop bundle_a in request A, then try stale Dynamic(1, 0) extract in request B => Error, 0 dupes!
        let drop_only = StackRequest {
            request_id: 207,
            actions: vec![StackAction::Drop {
                count: 1,
                src: slot_ref_id(BedrockContainer::Hotbar, 1, id1),
                randomly: false,
            }],
            filter_strings: vec![],
        };
        let mut drops = Vec::new();
        {
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            assert_eq!(
                execute_request_with_session(&mut ctx, &mut menu, &drop_only, &mut id_gen, &mut sess, 16).status,
                StackResponseStatus::Ok
            );
            drops.extend(ctx.drops);
        }
        assert!(sess.get_bundle_binding(1).is_none(), "drop must invalidate dynamic binding");
        let stale_ext = StackRequest {
            request_id: 208,
            actions: vec![StackAction::Take {
                count: 1,
                src: dyn_ref(1, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 7, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &stale_ext, &mut id_gen, &mut sess, 17).status,
            StackResponseStatus::Error
        );
        assert!(inv.slots[43].0.is_none());
        assert_eq!(tally_world_items(&inv, &drops), initial_totals);

        // 6. Destroy bundle_b in creative, then try stale Dynamic(2, 0) extract => Error!
        let id4_now = sess.current_slot_network_id((BedrockContainer::Hotbar, 4)).unwrap();
        let destroy_b = StackRequest {
            request_id: 209,
            actions: vec![StackAction::Destroy {
                count: 1,
                src: slot_ref_id(BedrockContainer::Hotbar, 4, id4_now),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, true, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &destroy_b, &mut id_gen, &mut sess, 18).status,
            StackResponseStatus::Ok
        );
        assert!(sess.get_bundle_binding(2).is_none());
        let stale_ext_b = StackRequest {
            request_id: 210,
            actions: vec![StackAction::Take {
                count: 1,
                src: dyn_ref(2, 0),
                dst: slot_ref_id(BedrockContainer::Hotbar, 7, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, true, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &stale_ext_b, &mut id_gen, &mut sess, 19).status,
            StackResponseStatus::Error
        );
        assert!(inv.slots[43].0.is_none());

        // 7. Nested bundle insertion invalidates inner bundle's top-level dynamic ID, and
        //    on_container_close() invalidates remaining bindings.
        let outer = item("minecraft:bundle", 1);
        let inner = item("minecraft:blue_bundle", 1);
        inv.slots[36] = to_slot(outer.clone());
        inv.slots[37] = to_slot(inner.clone());
        sess.clear_all();
        assert!(sess.bind_bundle_from_stack(10, BedrockContainer::Hotbar, 0, &outer));
        assert!(sess.bind_bundle_from_stack(11, BedrockContainer::Hotbar, 1, &inner));
        let nest_req = StackRequest {
            request_id: 211,
            actions: vec![StackAction::Place {
                count: 1,
                src: slot_ref_id(BedrockContainer::Hotbar, 1, 0),
                dst: dyn_ref(10, 0),
            }],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request_with_session(&mut ctx, &mut menu, &nest_req, &mut id_gen, &mut sess, 20).status,
            StackResponseStatus::Ok
        );
        assert!(sess.get_bundle_binding(11).is_none(), "nested bundle must lose top-level binding");
        assert!(sess.get_bundle_binding(10).is_some());
        sess.on_container_close();
        assert!(sess.dynamic_bundle_map.is_empty());
    }

    #[test]
    fn anvil_repair_cost_smithing_explicit_consume_and_anti_forgery_audit() {
        let world = test_world("audit-edge-cases");
        let ench = mc_rules::enchant::registry();
        let mut id_gen = StackNetworkIdGen::new(3000);

        // 1. Anvil: repair of an already-named damaged sword with RepairCost=3 using
        //    CraftRecipeOptional { filter_string_index: -1 } preserves CUSTOM_NAME and increments RepairCost -> 7.
        let mut inv = Inventory::default();
        let mut sword = item("minecraft:diamond_sword", 1);
        sword.patch.set(comp::DAMAGE, DataComponent::Int(500));
        sword.patch.set(comp::REPAIR_COST, DataComponent::Int(3));
        sword.patch.set(
            comp::CUSTOM_NAME,
            DataComponent::Component(Box::new(mc_protocol::text::Text::literal("Excalibur"))),
        );
        inv.slots[36] = to_slot(sword);
        inv.slots[37] = to_slot(item("minecraft:diamond", 1));
        let mut anvil = menus::anvil_menu(BlockPos::new(0, 64, 0), 1);

        let setup_anvil = StackRequest {
            request_id: 300,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::AnvilInput, 1),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::AnvilMaterial, 2),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 20);
        assert_eq!(execute_request(&mut ctx, &mut anvil, &setup_anvil, &mut id_gen).status, StackResponseStatus::Ok);

        let repair_req = StackRequest {
            request_id: 301,
            actions: vec![
                StackAction::CraftRecipeOptional {
                    recipe_network_id: 0,
                    filter_string_index: -1,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::AnvilInput, 1),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::AnvilMaterial, 2),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 20);
        assert_eq!(execute_request(&mut ctx, &mut anvil, &repair_req, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(ctx.xp_drain, 4, "cost should be tax(3) + repair(1) with no spurious rename fee");
        let repaired = slot_item(&inv.slots[36]);
        assert!(damage(&repaired) < 500, "sword should be repaired");
        assert_eq!(crate::repair_cost(&repaired), 7, "RepairCost should increase 3 -> 7");
        match crate::patched_id(&repaired, comp::CUSTOM_NAME) {
            Some(DataComponent::Component(t)) => {
                assert_eq!(t.content, mc_protocol::text::TextContent::Text("Excalibur".into()));
            }
            other => panic!("existing CUSTOM_NAME should be preserved on non-rename repair, got {other:?}"),
        }

        // 2. Smithing Table with explicit Consume (real Bedrock flow: must NOT double-consume or fail!).
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:netherite_upgrade_smithing_template", 1));
        inv.slots[37] = to_slot(item("minecraft:diamond_sword", 1));
        inv.slots[38] = to_slot(item("minecraft:netherite_ingot", 1));
        inv.slots[39] = to_slot(item("minecraft:diamond_sword", 1)); // decoy in hotbar 3
        let mut smith = menus::smithing_menu(BlockPos::new(0, 64, 0), 2);
        let put_smith = StackRequest {
            request_id: 302,
            actions: vec![
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::SmithingTableTemplate, 53),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 1),
                    dst: slot_ref(BedrockContainer::SmithingTableInput, 51),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 2),
                    dst: slot_ref(BedrockContainer::SmithingTableMaterial, 52),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut smith, &put_smith, &mut id_gen).status, StackResponseStatus::Ok);

        // Spoofed Consume using decoy sword from Hotbar 3 instead of SmithingTableInput MUST fail!
        let spoof_smith = StackRequest {
            request_id: 303,
            actions: vec![
                StackAction::CraftRecipe {
                    recipe_network_id: 1,
                    times_crafted: 1,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::SmithingTableTemplate, 53),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::Hotbar, 3),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::SmithingTableMaterial, 52),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut smith, &spoof_smith, &mut id_gen).status, StackResponseStatus::Error);
        assert_eq!(slot_item(&smith.locals[1]).item.name(), "minecraft:diamond_sword");

        // Legitimate Smithing CraftRecipe + explicit Consume on all 3 station slots MUST succeed!
        let ok_smith = StackRequest {
            request_id: 304,
            actions: vec![
                StackAction::CraftRecipe {
                    recipe_network_id: 1,
                    times_crafted: 1,
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::SmithingTableTemplate, 53),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::SmithingTableInput, 51),
                },
                StackAction::Consume {
                    count: 1,
                    src: slot_ref(BedrockContainer::SmithingTableMaterial, 52),
                },
                StackAction::Place {
                    count: 1,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(execute_request(&mut ctx, &mut smith, &ok_smith, &mut id_gen).status, StackResponseStatus::Ok);
        assert_eq!(slot_item(&inv.slots[36]).item.name(), "minecraft:netherite_sword");
        assert!(smith.locals[0].0.is_none());
        assert!(smith.locals[1].0.is_none());
        assert!(smith.locals[2].0.is_none());

        // 3. Forged CraftResultsDeprecated MUST NEVER spawn items in survival!
        let mut inv = Inventory::default();
        let mut pmenu = Menu::inventory();
        let forged_results = StackRequest {
            request_id: 305,
            actions: vec![
                StackAction::CraftResultsDeprecated {
                    results: vec![item("minecraft:netherite_block", 64)],
                    times_crafted: 1,
                },
                StackAction::Place {
                    count: 64,
                    src: slot_ref(BedrockContainer::CreatedOutput, 50),
                    dst: slot_ref(BedrockContainer::Hotbar, 0),
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        assert_eq!(
            execute_request(&mut ctx, &mut pmenu, &forged_results, &mut id_gen).status,
            StackResponseStatus::Error
        );
        assert!(inv.slots[36].0.is_none());

        // 4. Self-transfer anti-dupe (same container AND aliased Hotbar <-> HotbarAndInventory) MUST fail!
        inv.slots[36] = to_slot(item("minecraft:diamond", 32));
        for dst_container in [BedrockContainer::Hotbar, BedrockContainer::HotbarAndInventory] {
            let self_merge = StackRequest {
                request_id: 306,
                actions: vec![StackAction::Place {
                    count: 16,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(dst_container, 0),
                }],
                filter_strings: vec![],
            };
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            assert_eq!(
                execute_request(&mut ctx, &mut pmenu, &self_merge, &mut id_gen).status,
                StackResponseStatus::Error
            );
            assert_eq!(slot_item(&inv.slots[36]).count, 32, "self-transfer must never duplicate");
        }

        // 5. Cursor rollback on multi-action failure restores carried cleanly and includes Cursor(0) in touched_slots.
        let bad_cursor_chain = StackRequest {
            request_id: 307,
            actions: vec![
                StackAction::Take {
                    count: 16,
                    src: slot_ref(BedrockContainer::Hotbar, 0),
                    dst: slot_ref(BedrockContainer::Cursor, 0),
                },
                StackAction::Place {
                    count: 16,
                    src: slot_ref(BedrockContainer::Cursor, 0),
                    dst: slot_ref(BedrockContainer::Armor, 0), // diamonds cannot go in helmet slot
                },
            ],
            filter_strings: vec![],
        };
        let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
        let cursor_err = execute_request(&mut ctx, &mut pmenu, &bad_cursor_chain, &mut id_gen);
        assert_eq!(cursor_err.status, StackResponseStatus::Error);
        assert!(pmenu.carried.0.is_none(), "menu.carried must roll back");
        assert!(inv.carried.0.is_none(), "inv.carried must roll back");
        assert_eq!(slot_item(&inv.slots[36]).count, 32);
        assert!(cursor_err.touched_slots.contains(&(BedrockContainer::Cursor, 0)));
    }

    #[test]
    fn randomized_item_conservation_invariant_across_bundle_and_inventory_ops() {
        let world = test_world("rand-conservation");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        let b1 = item("minecraft:bundle", 1);
        let b2 = item("minecraft:blue_bundle", 1);
        inv.slots[36] = to_slot(b1.clone()); // hotbar 0
        inv.slots[37] = to_slot(b2.clone()); // hotbar 1
        inv.slots[38] = to_slot(item("minecraft:cobblestone", 48)); // hotbar 2
        inv.slots[39] = to_slot(item("minecraft:diamond", 20)); // hotbar 3
        inv.slots[40] = to_slot(item("minecraft:ender_pearl", 12)); // hotbar 4
        inv.slots[41] = to_slot(item("minecraft:shulker_box", 1)); // hotbar 5
        inv.slots[42] = to_slot(item("minecraft:diamond_sword", 1)); // hotbar 6
        inv.slots[9] = to_slot(item("minecraft:oak_planks", 36)); // inv 9

        let mut menu = Menu::inventory();
        let mut id_gen = StackNetworkIdGen::new(10_000);
        let mut sess = BedrockStackSessionState::new();
        assert!(sess.bind_bundle_from_stack(1, BedrockContainer::Hotbar, 0, &b1));
        assert!(sess.bind_bundle_from_stack(2, BedrockContainer::Hotbar, 1, &b2));

        let initial_totals = tally_world_items(&inv, &[]);
        let mut all_drops: Vec<(ItemStack, bool)> = Vec::new();

        let mut seed: u64 = 0x5EED_C0DE_BEEF_1234;
        let mut next_u64 = || -> u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let pick_normal = |rng: &mut dyn FnMut() -> u64| -> (BedrockContainer, u8) {
            match rng() % 5 {
                0 => (BedrockContainer::Hotbar, (rng() % 9) as u8),
                1 => (BedrockContainer::HotbarAndInventory, (rng() % 12) as u8),
                2 => (BedrockContainer::Inventory, (rng() % 12) as u8),
                3 => (BedrockContainer::Cursor, 0),
                _ => (BedrockContainer::Hotbar, (rng() % 7) as u8),
            }
        };

        let mut ok_count = 0usize;
        let mut err_count = 0usize;

        for step in 0..600u64 {
            // Periodically rotate an unchanged slot's ID to exercise the latency grace ring live.
            if step % 17 == 0 {
                let s = (next_u64() % 9) as u8;
                let flat = Inventory::items_slot(s as usize);
                let live = slot_item(&inv.slots[flat]);
                if !live.is_empty() {
                    let old_id = sess.current_slot_network_id((BedrockContainer::Hotbar, s)).unwrap_or(0);
                    let new_id = id_gen.alloc();
                    sess.record_slot_id_rotation((BedrockContainer::Hotbar, s), old_id, new_id, &live, step);
                }
            }

            let mk_ref = |c: BedrockContainer, s: u8, rng: &mut dyn FnMut() -> u64| -> StackSlotRef {
                // Occasionally send a stale/wrong ID (15% of the time) to exercise grace-ring rejection.
                let id = if rng() % 7 == 0 {
                    999_999
                } else {
                    sess.current_slot_network_id((c, s)).unwrap_or(0)
                };
                slot_ref_id(c, s, id)
            };

            let op = next_u64() % 10;
            let actions = match op {
                // Normal Take / Place
                0 | 1 => {
                    let (sc, ss) = pick_normal(&mut next_u64);
                    let (dc, ds) = pick_normal(&mut next_u64);
                    let cnt = ((next_u64() % 16) + 1) as u8;
                    let src = mk_ref(sc, ss, &mut next_u64);
                    let dst = mk_ref(dc, ds, &mut next_u64);
                    if op == 0 {
                        vec![StackAction::Take { count: cnt, src, dst }]
                    } else {
                        vec![StackAction::Place { count: cnt, src, dst }]
                    }
                }
                // Normal Swap
                2 => {
                    let (sc, ss) = pick_normal(&mut next_u64);
                    let (dc, ds) = pick_normal(&mut next_u64);
                    vec![StackAction::Swap {
                        src: mk_ref(sc, ss, &mut next_u64),
                        dst: mk_ref(dc, ds, &mut next_u64),
                    }]
                }
                // Insert into Bundle Dynamic(1 or 2)
                3 | 4 => {
                    let (sc, ss) = pick_normal(&mut next_u64);
                    let dyn_id = ((next_u64() % 2) + 1) as u32;
                    let dslot = (next_u64() % 4) as u8;
                    let cnt = ((next_u64() % 10) + 1) as u8;
                    vec![StackAction::Place {
                        count: cnt,
                        src: mk_ref(sc, ss, &mut next_u64),
                        dst: dyn_ref(dyn_id, dslot),
                    }]
                }
                // Extract from Bundle Dynamic(1 or 2)
                5 | 6 => {
                    let dyn_id = ((next_u64() % 2) + 1) as u32;
                    let sslot = (next_u64() % 4) as u8;
                    let (dc, ds) = pick_normal(&mut next_u64);
                    let cnt = ((next_u64() % 10) + 1) as u8;
                    vec![StackAction::Take {
                        count: cnt,
                        src: dyn_ref(dyn_id, sslot),
                        dst: mk_ref(dc, ds, &mut next_u64),
                    }]
                }
                // Swap Dynamic <-> Normal or Dynamic <-> Dynamic
                7 => {
                    let dyn_id = ((next_u64() % 2) + 1) as u32;
                    let sslot = (next_u64() % 3) as u8;
                    if next_u64() % 2 == 0 {
                        let (dc, ds) = pick_normal(&mut next_u64);
                        vec![StackAction::Swap {
                            src: dyn_ref(dyn_id, sslot),
                            dst: mk_ref(dc, ds, &mut next_u64),
                        }]
                    } else {
                        let other_dyn = ((next_u64() % 2) + 1) as u32;
                        let dslot = (next_u64() % 3) as u8;
                        vec![StackAction::Swap {
                            src: dyn_ref(dyn_id, sslot),
                            dst: dyn_ref(other_dyn, dslot),
                        }]
                    }
                }
                // Bundle-to-Bundle Dynamic transfer
                8 => {
                    let src_dyn = ((next_u64() % 2) + 1) as u32;
                    let dst_dyn = ((next_u64() % 2) + 1) as u32;
                    let sslot = (next_u64() % 3) as u8;
                    let dslot = (next_u64() % 3) as u8;
                    let cnt = ((next_u64() % 6) + 1) as u8;
                    vec![StackAction::Take {
                        count: cnt,
                        src: dyn_ref(src_dyn, sslot),
                        dst: dyn_ref(dst_dyn, dslot),
                    }]
                }
                // Multi-action chain: Move/Swap + Drop (from normal or Dynamic)
                _ => {
                    if next_u64() % 2 == 0 {
                        let dyn_id = ((next_u64() % 2) + 1) as u32;
                        let sslot = (next_u64() % 3) as u8;
                        let cnt = ((next_u64() % 3) + 1) as u8;
                        vec![StackAction::Drop {
                            count: cnt,
                            src: dyn_ref(dyn_id, sslot),
                            randomly: false,
                        }]
                    } else {
                        let (sc, ss) = pick_normal(&mut next_u64);
                        let (mc, ms) = pick_normal(&mut next_u64);
                        let (dc, ds) = pick_normal(&mut next_u64);
                        let cnt = ((next_u64() % 8) + 1) as u8;
                        vec![
                            StackAction::Take {
                                count: cnt,
                                src: mk_ref(sc, ss, &mut next_u64),
                                dst: mk_ref(mc, ms, &mut next_u64),
                            },
                            StackAction::Place {
                                count: cnt,
                                src: slot_ref_id(mc, ms, -(step as i32) - 1),
                                dst: mk_ref(dc, ds, &mut next_u64),
                            },
                        ]
                    }
                }
            };

            let req = StackRequest {
                request_id: -(step as i32) - 1,
                actions,
                filter_strings: vec![],
            };
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            let resp = execute_request_with_session(&mut ctx, &mut menu, &req, &mut id_gen, &mut sess, step);
            match resp.status {
                StackResponseStatus::Ok => {
                    ok_count += 1;
                    all_drops.extend(ctx.drops);
                }
                StackResponseStatus::Error => {
                    err_count += 1;
                    assert!(ctx.drops.is_empty(), "rolled-back error must not emit drops");
                    assert!(resp.touched_slots.contains(&(BedrockContainer::Cursor, 0)));
                }
            }

            // Hard conservation invariant: total items across inventory + carried + bundles + drops
            // MUST equal initial totals after EVERY SINGLE step!
            assert_eq!(
                tally_world_items(&inv, &all_drops),
                initial_totals,
                "item conservation violated at randomized step {step} (status={:?})",
                resp.status
            );
        }

        assert!(ok_count > 50, "randomized fuzz should execute many valid ops (got ok={ok_count})");
        assert!(err_count > 50, "randomized fuzz should also reject many invalid ops (got err={err_count})");
    }

    #[test]
    fn fuzz_1500_step_multi_container_and_bundle_item_conservation() {
        fn tally_multi_container_items(
            inv: &Inventory,
            menu: &Menu,
            drops: &[(ItemStack, bool)],
        ) -> HashMap<u16, i64> {
            let mut counts = HashMap::new();
            for slot in &inv.slots {
                if let Some(s) = &slot.0 {
                    tally_stack_recursive(s, &mut counts);
                }
            }
            for slot in &menu.locals {
                if let Some(s) = &slot.0 {
                    tally_stack_recursive(s, &mut counts);
                }
            }
            if let Some(c) = &menu.carried.0 {
                tally_stack_recursive(c, &mut counts);
            }
            if let Some(c) = &inv.carried.0 {
                tally_stack_recursive(c, &mut counts);
            }
            for (d, _) in drops {
                tally_stack_recursive(d, &mut counts);
            }
            counts
        }

        let world = test_world("fuzz-1500-multi-container");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        let b1 = item("minecraft:bundle", 1);
        let b2 = item("minecraft:red_bundle", 1);
        let b3 = item("minecraft:cyan_bundle", 1);

        // Seed player hotbar & main inventory.
        inv.slots[36] = to_slot(b1.clone()); // hotbar 0
        inv.slots[37] = to_slot(b2.clone()); // hotbar 1
        inv.slots[38] = to_slot(item("minecraft:cobblestone", 64)); // hotbar 2
        inv.slots[39] = to_slot(item("minecraft:diamond", 32)); // hotbar 3
        inv.slots[40] = to_slot(item("minecraft:ender_pearl", 16)); // hotbar 4
        inv.slots[41] = to_slot(item("minecraft:shulker_box", 1)); // hotbar 5
        inv.slots[42] = to_slot(item("minecraft:diamond_sword", 1)); // hotbar 6
        inv.slots[9] = to_slot(item("minecraft:oak_planks", 48)); // inv 9
        inv.slots[10] = to_slot(item("minecraft:gold_ingot", 24)); // inv 10
        inv.slots[11] = to_slot(item("minecraft:emerald", 20)); // inv 11

        // Seed open 27-slot chest with items + a third bundle.
        let mut chest = menus::chest_menu(BlockPos::new(0, 64, 0), None, 1, 3, vec![]);
        chest.locals[0] = to_slot(b3.clone()); // chest 0
        chest.locals[1] = to_slot(item("minecraft:iron_ingot", 40)); // chest 1
        chest.locals[2] = to_slot(item("minecraft:cobblestone", 32)); // chest 2
        chest.locals[3] = to_slot(item("minecraft:diamond", 16)); // chest 3
        chest.locals[4] = to_slot(item("minecraft:oak_planks", 32)); // chest 4
        chest.locals[5] = to_slot(item("minecraft:ender_pearl", 8)); // chest 5

        let mut id_gen = StackNetworkIdGen::new(20_000);
        let mut sess = BedrockStackSessionState::new();
        assert!(sess.bind_bundle_from_stack(1, BedrockContainer::Hotbar, 0, &b1));
        assert!(sess.bind_bundle_from_stack(2, BedrockContainer::Hotbar, 1, &b2));
        assert!(sess.bind_bundle_from_stack(3, BedrockContainer::Container, 0, &b3));

        let initial_totals = tally_multi_container_items(&inv, &chest, &[]);
        let mut prev_totals = initial_totals.clone();
        let mut all_drops: Vec<(ItemStack, bool)> = Vec::new();

        // Deterministic SplitMix64 PRNG.
        let mut state: u64 = 0x1500_BEEF_CAFE_2225;
        let mut next_u64 = || -> u64 {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let pick_slot = |rng: &mut dyn FnMut() -> u64| -> (BedrockContainer, u8) {
            match rng() % 6 {
                0 => (BedrockContainer::Hotbar, (rng() % 9) as u8),
                1 => (BedrockContainer::HotbarAndInventory, (rng() % 14) as u8),
                2 => (BedrockContainer::Inventory, (rng() % 14) as u8),
                3 | 4 => (BedrockContainer::Container, (rng() % 12) as u8),
                _ => (BedrockContainer::Cursor, 0),
            }
        };

        let mut recent_rotated: Option<(BedrockContainer, u8, i32)> = None;
        let mut ok_count = 0usize;
        let mut err_count = 0usize;
        let mut forged_rejected = 0usize;
        let mut self_transfer_rejected = 0usize;
        let mut survival_destroy_rejected = 0usize;
        let mut bundle_ops_ok = 0usize;
        let mut grace_clicks = 0usize;

        for step in 0..1500u64 {
            // Periodically rotate an unchanged slot's stack_network_id to exercise the latency grace ring.
            if step % 13 == 0 {
                let target = if next_u64() % 2 == 0 {
                    (BedrockContainer::Hotbar, (next_u64() % 9) as u8)
                } else {
                    (BedrockContainer::Container, (next_u64() % 12) as u8)
                };
                if let Some(res) = resolve_slot(&chest, target.0, target.1) {
                    let live = read_resolved(&chest, &inv, res, &None);
                    if !live.is_empty() {
                        let old_id = sess.current_slot_network_id(target).unwrap_or(0);
                        let new_id = id_gen.alloc();
                        sess.record_slot_id_rotation(target, old_id, new_id, &live, step);
                        if old_id != 0 {
                            recent_rotated = Some((target.0, target.1, old_id));
                        }
                    }
                }
            }

            let mk_ref = |c: BedrockContainer,
                          s: u8,
                          rng: &mut dyn FnMut() -> u64,
                          stale_hint: Option<(BedrockContainer, u8, i32)>|
             -> StackSlotRef {
                let roll = rng() % 10;
                let id = if roll == 0 {
                    // Explicit bogus stale ID to force grace-ring rejection.
                    999_999
                } else if roll == 1
                    && let Some((rc, rs, old_id)) = stale_hint
                    && canonical_slot_key(rc, rs) == canonical_slot_key(c, s)
                {
                    old_id
                } else {
                    sess.current_slot_network_id((c, s)).unwrap_or(0)
                };
                slot_ref_id(c, s, id)
            };

            let op = next_u64() % 16;
            let mut creative_mode = false;
            let mut is_forged = false;
            let mut is_self_transfer = false;
            let mut is_survival_destroy = false;
            let mut touches_bundle = false;

            let actions = match op {
                // 0..=2: Take / Place across player hotbar + inventory + open chest + cursor
                0 | 1 | 2 => {
                    let (sc, ss) = pick_slot(&mut next_u64);
                    let (dc, ds) = pick_slot(&mut next_u64);
                    let cnt = ((next_u64() % 16) + 1) as u8;
                    let src = mk_ref(sc, ss, &mut next_u64, recent_rotated);
                    let dst = mk_ref(dc, ds, &mut next_u64, recent_rotated);
                    if op == 0 {
                        vec![StackAction::Take { count: cnt, src, dst }]
                    } else {
                        vec![StackAction::Place { count: cnt, src, dst }]
                    }
                }
                // 3: Swap across player / chest / cursor
                3 => {
                    let (sc, ss) = pick_slot(&mut next_u64);
                    let (dc, ds) = pick_slot(&mut next_u64);
                    vec![StackAction::Swap {
                        src: mk_ref(sc, ss, &mut next_u64, recent_rotated),
                        dst: mk_ref(dc, ds, &mut next_u64, recent_rotated),
                    }]
                }
                // 4..=5: ContainerDynamic(63) Bundle insert (from player / chest / cursor)
                4 | 5 => {
                    touches_bundle = true;
                    let (sc, ss) = pick_slot(&mut next_u64);
                    let dyn_id = ((next_u64() % 3) + 1) as u32;
                    let dslot = (next_u64() % 4) as u8;
                    let cnt = ((next_u64() % 10) + 1) as u8;
                    vec![StackAction::Place {
                        count: cnt,
                        src: mk_ref(sc, ss, &mut next_u64, recent_rotated),
                        dst: dyn_ref(dyn_id, dslot),
                    }]
                }
                // 6..=7: ContainerDynamic(63) Bundle withdraw (to player / chest / cursor)
                6 | 7 => {
                    touches_bundle = true;
                    let dyn_id = ((next_u64() % 3) + 1) as u32;
                    let sslot = (next_u64() % 4) as u8;
                    let (dc, ds) = pick_slot(&mut next_u64);
                    let cnt = ((next_u64() % 10) + 1) as u8;
                    vec![StackAction::Take {
                        count: cnt,
                        src: dyn_ref(dyn_id, sslot),
                        dst: mk_ref(dc, ds, &mut next_u64, recent_rotated),
                    }]
                }
                // 8: ContainerDynamic(63) Bundle-to-Bundle move or swap
                8 => {
                    touches_bundle = true;
                    let d1 = ((next_u64() % 3) + 1) as u32;
                    let d2 = ((next_u64() % 3) + 1) as u32;
                    let s1 = (next_u64() % 3) as u8;
                    let s2 = (next_u64() % 3) as u8;
                    if next_u64() % 2 == 0 {
                        let cnt = ((next_u64() % 6) + 1) as u8;
                        vec![StackAction::Take {
                            count: cnt,
                            src: dyn_ref(d1, s1),
                            dst: dyn_ref(d2, s2),
                        }]
                    } else {
                        vec![StackAction::Swap {
                            src: dyn_ref(d1, s1),
                            dst: dyn_ref(d2, s2),
                        }]
                    }
                }
                // 9: Drop (from normal/chest/cursor OR Dynamic bundle)
                9 => {
                    let cnt = ((next_u64() % 3) + 1) as u8;
                    if next_u64() % 2 == 0 {
                        touches_bundle = true;
                        let dyn_id = ((next_u64() % 3) + 1) as u32;
                        let sslot = (next_u64() % 3) as u8;
                        vec![StackAction::Drop {
                            count: cnt,
                            src: dyn_ref(dyn_id, sslot),
                            randomly: false,
                        }]
                    } else {
                        let (sc, ss) = pick_slot(&mut next_u64);
                        vec![StackAction::Drop {
                            count: cnt,
                            src: mk_ref(sc, ss, &mut next_u64, recent_rotated),
                            randomly: next_u64() % 2 == 0,
                        }]
                    }
                }
                // 10: Destroy (90% survival -> MUST reject; 10% creative -> monotonic non-increasing)
                10 => {
                    let (sc, ss) = pick_slot(&mut next_u64);
                    let cnt = ((next_u64() % 2) + 1) as u8;
                    if next_u64() % 10 == 0 {
                        creative_mode = true;
                    } else {
                        is_survival_destroy = true;
                    }
                    vec![StackAction::Destroy {
                        count: cnt,
                        src: mk_ref(sc, ss, &mut next_u64, recent_rotated),
                    }]
                }
                // 11: Forged CraftResultsDeprecated in survival -> MUST reject and never spawn items!
                11 => {
                    is_forged = true;
                    let (dc, ds) = pick_slot(&mut next_u64);
                    vec![
                        StackAction::CraftResultsDeprecated {
                            results: vec![item("minecraft:netherite_block", 64)],
                            times_crafted: 1,
                        },
                        StackAction::Place {
                            count: 64,
                            src: slot_ref(BedrockContainer::CreatedOutput, 50),
                            dst: mk_ref(dc, ds, &mut next_u64, recent_rotated),
                        },
                    ]
                }
                // 12: Explicit self-transfer (same slot or aliased Hotbar <-> HotbarAndInventory <-> Inventory)
                12 => {
                    is_self_transfer = true;
                    let slot_idx = (next_u64() % 9) as u8;
                    let aliases = [
                        BedrockContainer::Hotbar,
                        BedrockContainer::HotbarAndInventory,
                        BedrockContainer::Inventory,
                    ];
                    let sc = aliases[(next_u64() % 3) as usize];
                    let dc = aliases[(next_u64() % 3) as usize];
                    let id = sess.current_slot_network_id((sc, slot_idx)).unwrap_or(0);
                    let cnt = ((next_u64() % 8) + 1) as u8;
                    vec![StackAction::Place {
                        count: cnt,
                        src: slot_ref_id(sc, slot_idx, id),
                        dst: slot_ref_id(dc, slot_idx, id),
                    }]
                }
                // 13: Explicit grace-ring stale-ID click on recently rotated slot
                13 => {
                    grace_clicks += 1;
                    let (sc, ss, stale_id) = recent_rotated.unwrap_or((
                        BedrockContainer::Hotbar,
                        (next_u64() % 9) as u8,
                        888_888,
                    ));
                    let (dc, ds) = pick_slot(&mut next_u64);
                    let cnt = ((next_u64() % 6) + 1) as u8;
                    vec![StackAction::Take {
                        count: cnt,
                        src: slot_ref_id(sc, ss, stale_id),
                        dst: mk_ref(dc, ds, &mut next_u64, recent_rotated),
                    }]
                }
                // 14..=15: Multi-action chain (Take -> Place via Cursor across Chest <-> Player)
                _ => {
                    let (sc, ss) = pick_slot(&mut next_u64);
                    let (dc, ds) = pick_slot(&mut next_u64);
                    let cnt = ((next_u64() % 8) + 1) as u8;
                    let req_id = -(step as i32) - 1;
                    vec![
                        StackAction::Take {
                            count: cnt,
                            src: mk_ref(sc, ss, &mut next_u64, recent_rotated),
                            dst: mk_ref(BedrockContainer::Cursor, 0, &mut next_u64, recent_rotated),
                        },
                        StackAction::Place {
                            count: cnt,
                            src: slot_ref_id(BedrockContainer::Cursor, 0, req_id),
                            dst: mk_ref(dc, ds, &mut next_u64, recent_rotated),
                        },
                    ]
                }
            };

            let req = StackRequest {
                request_id: -(step as i32) - 1,
                actions,
                filter_strings: vec![],
            };
            let mut ctx = make_ctx(&mut inv, &world, &ench, creative_mode, 0);
            let resp =
                execute_request_with_session(&mut ctx, &mut chest, &req, &mut id_gen, &mut sess, step);

            if is_forged {
                assert_eq!(
                    resp.status,
                    StackResponseStatus::Error,
                    "forged CraftResultsDeprecated MUST fail at step {step}"
                );
                forged_rejected += 1;
            }
            if is_self_transfer {
                assert_eq!(
                    resp.status,
                    StackResponseStatus::Error,
                    "self-transfer MUST fail at step {step}"
                );
                self_transfer_rejected += 1;
            }
            if is_survival_destroy {
                assert_eq!(
                    resp.status,
                    StackResponseStatus::Error,
                    "survival Destroy MUST fail at step {step}"
                );
                survival_destroy_rejected += 1;
            }

            match resp.status {
                StackResponseStatus::Ok => {
                    ok_count += 1;
                    if touches_bundle {
                        bundle_ops_ok += 1;
                    }
                    all_drops.extend(ctx.drops);
                }
                StackResponseStatus::Error => {
                    err_count += 1;
                    assert!(ctx.drops.is_empty(), "rolled-back error must not emit drops");
                    assert!(resp.touched_slots.contains(&(BedrockContainer::Cursor, 0)));
                }
            }

            let current_totals = tally_multi_container_items(&inv, &chest, &all_drops);

            // STRICT item conservation invariant:
            // - No item type's total count across player + chest + cursor + bundles + dropped
            //   may EVER increase above `prev_totals` or `initial_totals` (zero dupes / zero spawns).
            for (&item_id, &count) in &current_totals {
                let prev_count = prev_totals.get(&item_id).copied().unwrap_or(0);
                let init_count = initial_totals.get(&item_id).copied().unwrap_or(0);
                assert!(
                    count <= prev_count && count <= init_count,
                    "ITEM DUPLICATION DETECTED at step {step} for item {item_id}: count={count}, prev={prev_count}, init={init_count}, op={op}, status={:?}",
                    resp.status
                );
            }
            // On every survival step and every rolled-back error step, exact conservation must hold!
            if !creative_mode || resp.status == StackResponseStatus::Error {
                assert_eq!(
                    current_totals, prev_totals,
                    "exact conservation violated at step {step} (op={op}, creative={creative_mode}, status={:?})",
                    resp.status
                );
            } else {
                prev_totals = current_totals;
            }
        }

        assert!(ok_count > 100, "expected >100 valid ops across 1500 steps (got {ok_count})");
        assert!(err_count > 100, "expected >100 rejected ops across 1500 steps (got {err_count})");
        assert!(forged_rejected > 20, "expected forged CraftResultsDeprecated rejections (got {forged_rejected})");
        assert!(self_transfer_rejected > 20, "expected self-transfer rejections (got {self_transfer_rejected})");
        assert!(survival_destroy_rejected > 20, "expected survival Destroy rejections (got {survival_destroy_rejected})");
        assert!(bundle_ops_ok > 10, "expected valid Dynamic(63) bundle ops (got {bundle_ops_ok})");
        assert!(grace_clicks > 20, "expected grace-ring stale-ID clicks (got {grace_clicks})");
    }

    #[test]
    fn pipelined_negative_stack_network_ids_succeed_during_crafting_drag() {
        let world = test_world("pipelined-drag");
        let ench = mc_rules::enchant::registry();
        let mut inv = Inventory::default();
        inv.slots[36] = to_slot(item("minecraft:oak_planks", 8));
        let mut menu = menus::crafting_menu(BlockPos::new(0, 64, 0), 1);
        let mut id_gen = StackNetworkIdGen::new(10);
        let mut session = BedrockStackSessionState::new();
        session.set_slot_network_id((BedrockContainer::HotbarAndInventory, 0), 10);

        let sref = |container: BedrockContainer, slot: u8, stack_network_id: i32| StackSlotRef {
            container,
            slot,
            stack_network_id,
            dynamic_container_id: None,
        };

        let mut run = |req: &StackRequest, tick: u64| {
            let mut ctx = make_ctx(&mut inv, &world, &ench, false, 0);
            execute_request_with_session(&mut ctx, &mut menu, req, &mut id_gen, &mut session, tick)
        };

        // 1. Pick up 8 oak planks into Cursor (request_id = -9).
        let r1 = run(
            &StackRequest {
                request_id: -9,
                actions: vec![StackAction::Take {
                    count: 8,
                    src: sref(BedrockContainer::HotbarAndInventory, 0, 10),
                    dst: sref(BedrockContainer::Cursor, 0, 0),
                }],
                filter_strings: Vec::new(),
            },
            1,
        );
        assert_eq!(r1.status, StackResponseStatus::Ok);

        // 2. Drag slot 1: Place 1 plank from Cursor(stack_network_id = -9) into 3x3 top-left (slot 32).
        let r2 = run(
            &StackRequest {
                request_id: -11,
                actions: vec![StackAction::Place {
                    count: 1,
                    src: sref(BedrockContainer::Cursor, 0, -9),
                    dst: sref(BedrockContainer::CraftingInput, 32, 0),
                }],
                filter_strings: Vec::new(),
            },
            1,
        );
        assert_eq!(r2.status, StackResponseStatus::Ok);

        // 3. Drag slot 2: Place 1 plank from Cursor(stack_network_id = -11) into 3x3 middle-left (slot 35).
        let r3 = run(
            &StackRequest {
                request_id: -13,
                actions: vec![StackAction::Place {
                    count: 1,
                    src: sref(BedrockContainer::Cursor, 0, -11),
                    dst: sref(BedrockContainer::CraftingInput, 35, 0),
                }],
                filter_strings: Vec::new(),
            },
            1,
        );
        assert_eq!(r3.status, StackResponseStatus::Ok);

        // 4. Return remaining 6 planks from Cursor(stack_network_id = -13) to emptied hotbar slot 0
        //    referencing the request (-9) that emptied it.
        let r4 = run(
            &StackRequest {
                request_id: -15,
                actions: vec![StackAction::Place {
                    count: 6,
                    src: sref(BedrockContainer::Cursor, 0, -13),
                    dst: sref(BedrockContainer::HotbarAndInventory, 0, -9),
                }],
                filter_strings: Vec::new(),
            },
            1,
        );
        assert_eq!(r4.status, StackResponseStatus::Ok);

        // 5. Unknown/forged negative request ID must still be rejected.
        let r5 = run(
            &StackRequest {
                request_id: -17,
                actions: vec![StackAction::Take {
                    count: 1,
                    src: sref(BedrockContainer::HotbarAndInventory, 0, -999),
                    dst: sref(BedrockContainer::Cursor, 0, 0),
                }],
                filter_strings: Vec::new(),
            },
            1,
        );
        assert_eq!(r5.status, StackResponseStatus::Error);

        assert_eq!(menu.locals[1].0.as_ref().map(|s| s.count), Some(1));
        assert_eq!(menu.locals[4].0.as_ref().map(|s| s.count), Some(1));
        assert_eq!(
            menu.locals[0].0.as_ref().map(|s| (s.item.name(), s.count)),
            Some(("minecraft:stick", 4))
        );
        assert_eq!(inv.slots[36].0.as_ref().map(|s| s.count), Some(6));
    }
}
