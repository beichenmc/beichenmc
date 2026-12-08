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

/// Execute a single Bedrock [`StackRequest`] atomically on `menu` and `ctx.inv`.
///
/// On any validation or rule failure, all mutations to `menu`, `ctx.inv`,
/// `ctx.drops`, `ctx.xp_drain`, `ctx.xp_award`, `ctx.crafted`, and
/// `ctx.crafted_items` are rolled back and [`StackResponseStatus::Error`] is
/// returned — guaranteeing zero ghost items.
pub fn execute_request(
    ctx: &mut MenuCtx<'_>,
    menu: &mut Menu,
    req: &StackRequest,
    id_gen: &mut StackNetworkIdGen,
) -> StackResponse {
    if ctx.spectator {
        return StackResponse {
            status: StackResponseStatus::Error,
            request_id: req.request_id,
            containers: Vec::new(),
        };
    }

    // Snapshot for atomic rollback.
    let snap_menu = menu.clone();
    let snap_inv_slots = ctx.inv.slots.clone();
    let snap_inv_carried = ctx.inv.carried.clone();
    let snap_inv_dirty = ctx.inv.dirty.clone();
    let snap_xp_drain = ctx.xp_drain;
    let snap_xp_award = ctx.xp_award;
    let snap_drops_len = ctx.drops.len();
    let snap_crafted_len = ctx.crafted.len();
    let snap_crafted_items_len = ctx.crafted_items.len();
    let snap_equip_dirty = ctx.equipment_dirty;

    match execute_request_inner(ctx, menu, req, id_gen) {
        Ok(containers) => {
            if matches!(menu.kind, MenuKind::Player) {
                ctx.inv.carried = menu.carried.clone();
            }
            menu.increment_state_id();
            StackResponse {
                status: StackResponseStatus::Ok,
                request_id: req.request_id,
                containers,
            }
        }
        Err(()) => {
            *menu = snap_menu;
            ctx.inv.slots = snap_inv_slots;
            ctx.inv.carried = snap_inv_carried;
            ctx.inv.dirty = snap_inv_dirty;
            ctx.xp_drain = snap_xp_drain;
            ctx.xp_award = snap_xp_award;
            ctx.drops.truncate(snap_drops_len);
            ctx.crafted.truncate(snap_crafted_len);
            ctx.crafted_items.truncate(snap_crafted_items_len);
            ctx.equipment_dirty = snap_equip_dirty;
            StackResponse {
                status: StackResponseStatus::Error,
                request_id: req.request_id,
                containers: Vec::new(),
            }
        }
    }
}

fn execute_request_inner(
    ctx: &mut MenuCtx<'_>,
    menu: &mut Menu,
    req: &StackRequest,
    id_gen: &mut StackNetworkIdGen,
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
    let mut consumed_items: Vec<(mc_data::item::Item, i32)> = Vec::new();
    let mut required_consumed_groups: Vec<(Vec<mc_data::item::Item>, i32)> = Vec::new();
    let mut created_output: Option<ItemStack> = None;
    let mut extra_created_outputs: Vec<ItemStack> = Vec::new();
    let mut touched: Vec<StackSlotRef> = Vec::new();
    let mut record_touch = |r: StackSlotRef| {
        if r.container == BedrockContainer::CreatedOutput {
            return;
        }
        if !touched
            .iter()
            .any(|t| t.container == r.container && t.slot == r.slot && t.dynamic_container_id == r.dynamic_container_id)
        {
            touched.push(r);
        }
    };

    for action in &req.actions {
        match action {
            StackAction::Take { count, src, dst } | StackAction::Place { count, src, dst } => {
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                let dst_res = resolve_slot(menu, dst.container, dst.slot).ok_or(())?;

                // Cannot place into CreatedOutput.
                if matches!(dst_res, ResolvedSlot::CreatedOutput(_)) {
                    return Err(());
                }

                // Read source stack & validate pickup rules.
                let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                if src_stack.is_empty() {
                    return Err(());
                }
                let is_result_take = is_result_slot(menu, src_res);
                if !can_pickup_resolved(menu, ctx, src_res, &created_output) {
                    return Err(());
                }

                // For result slots (crafting / anvil / smithing / etc.), Bedrock takes the full output count.
                let move_count = if is_result_take {
                    if count > src_stack.count {
                        return Err(());
                    }
                    count
                } else {
                    if count > src_stack.count {
                        return Err(());
                    }
                    count
                };

                let mut moving = src_stack.clone();
                moving.count = move_count;

                // Validate destination placement rules.
                if !can_place_resolved(menu, dst_res, &moving) {
                    return Err(());
                }
                let dst_stack = read_resolved(menu, ctx.inv, dst_res, &created_output);
                let dst_cap = max_stack_resolved(menu, dst_res, &moving);

                let new_dst = if dst_stack.is_empty() {
                    if moving.count > dst_cap {
                        return Err(());
                    }
                    moving.clone()
                } else {
                    if !same_item_same_components(&dst_stack, &moving) || !is_stackable(&dst_stack) {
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
                        src_stack.count -= move_count;
                        slot_set(menu, ctx.inv, idx, src_stack);
                        menus::on_take(ctx, menu, idx, &taken);
                        menus::slots_changed(ctx, menu);
                    }
                    _ => {
                        src_stack.count -= move_count;
                        write_resolved(menu, ctx, src_res, src_stack);
                    }
                }

                // Apply destination write.
                write_resolved(menu, ctx, dst_res, new_dst);

                record_touch(*src);
                record_touch(*dst);
            }

            StackAction::Swap { src, dst } => {
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                let dst_res = resolve_slot(menu, dst.container, dst.slot).ok_or(())?;
                if matches!(src_res, ResolvedSlot::CreatedOutput(_))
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

                write_resolved(menu, ctx, src_res, dst_stack);
                write_resolved(menu, ctx, dst_res, src_stack);
                record_touch(*src);
                record_touch(*dst);
            }

            StackAction::Drop { count, src, .. } => {
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                if !can_pickup_resolved(menu, ctx, src_res, &created_output) {
                    return Err(());
                }
                let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                if src_stack.is_empty() || count > src_stack.count {
                    return Err(());
                }
                let mut dropped = src_stack.clone();
                dropped.count = count;
                src_stack.count -= count;
                write_resolved(menu, ctx, src_res, src_stack);
                ctx.drops.push((dropped, true));
                record_touch(*src);
            }

            StackAction::Destroy { count, src } => {
                if !ctx.creative {
                    return Err(());
                }
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                if src_stack.is_empty() || count > src_stack.count {
                    return Err(());
                }
                src_stack.count -= count;
                write_resolved(menu, ctx, src_res, src_stack);
                record_touch(*src);
            }

            StackAction::Consume { count, src } => {
                let count = *count as i32;
                if count <= 0 {
                    return Err(());
                }
                let src_res = resolve_slot(menu, src.container, src.slot).ok_or(())?;
                let mut src_stack = read_resolved(menu, ctx.inv, src_res, &created_output);
                if src_stack.is_empty() || count > src_stack.count {
                    return Err(());
                }
                let consumed_item = src_stack.item;
                if let Some(entry) = consumed_items.iter_mut().find(|(it, _)| *it == consumed_item) {
                    entry.1 += count;
                } else {
                    consumed_items.push((consumed_item, count));
                }
                src_stack.count -= count;
                write_resolved(menu, ctx, src_res, src_stack);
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
                    // Compute required grid ingredients now and verify `Consume` fulfills every one
                    // instead of double-consuming inside `menus::on_take`.
                    let grid_end = match menu.kind {
                        MenuKind::Player => 5usize.min(menu.locals.len()),
                        MenuKind::Crafting { .. } => 10usize.min(menu.locals.len()),
                        _ => 1,
                    };
                    let mut min_avail = i32::MAX;
                    let mut grid_reqs: Vec<(mc_data::item::Item, i32)> = Vec::new();
                    for local in &menu.locals[1..grid_end] {
                        if let Some(st) = &local.0
                            && !st.is_empty()
                        {
                            min_avail = min_avail.min(st.count);
                            if let Some(e) = grid_reqs.iter_mut().find(|(it, _)| *it == st.item) {
                                e.1 += times;
                            } else {
                                grid_reqs.push((st.item, times));
                            }
                        }
                    }
                    if grid_reqs.is_empty() || times > min_avail {
                        return Err(());
                    }
                    for (it, cnt) in grid_reqs {
                        required_consumed_groups.push((vec![it], cnt));
                    }
                    for _ in 0..times {
                        let mut taken = out.clone();
                        crate::click::crafted_by(ctx, menu, result_idx, &mut taken);
                    }
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    out.count = per_craft.saturating_mul(times);
                    created_output = Some(out);
                } else {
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
                        menus::slots_changed(ctx, menu);
                        total += per_craft;
                    }
                    if total <= 0 {
                        return Err(());
                    }
                    out.count = total;
                    created_output = Some(out);
                }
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

            StackAction::CraftResultsDeprecated { results, .. } => {
                if created_output.is_none()
                    && let Some(first) = results.first()
                    && !first.is_empty()
                {
                    created_output = Some(first.clone());
                }
                if extra_created_outputs.is_empty() && results.len() > 1 {
                    extra_created_outputs.extend(results.iter().skip(1).cloned());
                }
            }

            StackAction::Create { results_slot } => {
                // `CreateStackRequestAction` acknowledges a staged crafting/remainder result slot.
                let idx = *results_slot as usize;
                if idx == 0 {
                    if created_output.is_none() {
                        return Err(());
                    }
                } else if let Some(extra) = extra_created_outputs.get(idx - 1).cloned() {
                    if !extra.is_empty() {
                        created_output = Some(extra);
                    }
                }
            }

            StackAction::CraftRecipeOptional {
                filter_string_index,
                ..
            } => {
                match menu.kind {
                    MenuKind::Anvil { .. } => {
                        if *filter_string_index >= 0
                            && let Some(name) = req.filter_strings.get(*filter_string_index as usize)
                        {
                            menus::set_item_name(ctx, menu, name);
                        } else {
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
                                required_consumed_groups.push((vec![in0.item], in0.count));
                            }
                            let in1 = slot_get(menu, ctx.inv, 1);
                            if !in1.is_empty() && !menu.only_renaming {
                                let mat_need = if menu.repair_item_count_cost > 0 {
                                    menu.repair_item_count_cost
                                } else {
                                    in1.count
                                };
                                required_consumed_groups.push((vec![in1.item], mat_need));
                            }
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            menu.data[0] = 0;
                            menu.repair_item_count_cost = 0;
                            created_output = Some(out);
                        } else {
                            slot_set(menu, ctx.inv, result_idx, empty_stack());
                            menus::on_take(ctx, menu, result_idx, &out);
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
                                    required_consumed_groups.push((vec![cur.item], 1));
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
            }

            StackAction::CraftGrindstone { times_crafted, .. } => {
                if !matches!(menu.kind, MenuKind::Grindstone { .. }) {
                    return Err(());
                }
                let times = (*times_crafted).max(1) as i32;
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
                        required_consumed_groups.push((vec![top.item], times));
                    }
                    if !bottom.is_empty() {
                        required_consumed_groups.push((vec![bottom.item], times));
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
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    created_output = Some(out);
                } else {
                    slot_set(menu, ctx.inv, result_idx, empty_stack());
                    menus::on_take(ctx, menu, result_idx, &out);
                    menus::slots_changed(ctx, menu);
                    created_output = Some(out);
                }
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
                    if banner.is_empty() || dye.is_empty() {
                        return Err(());
                    }
                    required_consumed_groups.push((vec![banner.item], times));
                    required_consumed_groups.push((vec![dye.item], times));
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
                    // Payment may still sit in local slot 0 (Consume follows) or may have
                    // just been consumed by an earlier Consume action in this same request.
                    let pay_item = {
                        let cur = slot_get(menu, ctx.inv, crate::beacon::PAYMENT_SLOT);
                        if !cur.is_empty() && crate::beacon::payment_may_place_item(&cur) {
                            Some(cur.item)
                        } else {
                            consumed_items
                                .iter()
                                .find(|(it, cnt)| {
                                    *cnt > 0
                                        && crate::beacon::payment_may_place_item(&ItemStack {
                                            item: *it,
                                            count: 1,
                                            patch: Default::default(),
                                        })
                                })
                                .map(|(it, _)| *it)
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
                    required_consumed_groups.push((vec![pay_item], 1));
                } else if !crate::beacon::update_effects(menu, primary, secondary) {
                    return Err(());
                }
            }
        }
    }

    // Verify all recipe-required ingredient groups were genuinely consumed by `Consume` actions,
    // debiting from a mutable pool so the same consumed item cannot satisfy two groups.
    let mut remaining_consumed = consumed_items;
    for (allowed_items, req_count) in &required_consumed_groups {
        let mut need = *req_count;
        for (it, avail) in &mut remaining_consumed {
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

    // Build per-container response entries for every touched slot.
    let mut containers: Vec<StackResponseContainer> = Vec::new();
    for t in touched {
        let Some(res) = resolve_slot(menu, t.container, t.slot) else {
            continue;
        };
        let stack = read_resolved(menu, ctx.inv, res, &created_output);
        let (count, net_id, custom_name, durability_correction, item_opt) = if stack.is_empty() {
            (0u8, 0i32, String::new(), 0i32, None)
        } else {
            let custom_name = match crate::patched_id(&stack, comp::CUSTOM_NAME) {
                Some(DataComponent::Component(txt)) => match &txt.content {
                    mc_protocol::text::TextContent::Text(s) => s.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            (
                stack.count.clamp(0, u8::MAX as i32) as u8,
                id_gen.alloc(),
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
        let sharp_id = mc_data::registry::protocol_id("minecraft:enchantment", "minecraft:sharpness").unwrap_or(0);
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
}
