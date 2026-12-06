//! The recipe-book play handlers — `ServerGamePacketListenerImpl`'s
//! `handlePlaceRecipe` / `handleRecipeBookChangeSettingsPacket` /
//! `handleRecipeBookSeenRecipePacket` plus the
//! `RecipeBookMenu.handlePlacement` glue for the player inventory (2x2), the
//! crafting table (3x3) and the furnace family (1x1).
//!
//! The pure half (grid walk, ingredient picking, grid clearing) is in
//! `beichen-menu`'s [`beichen_menu::place`]; this module binds it to the live
//! menu/inventory state and sends the packets.

use crate::host::WorldOps as _;
use beichen_menu::place::{self, CraftingMenuAccess, InventoryView, PlacementPlan, PostPlaceAction};
use beichen_menu::recipes::Recipe;
use beichen_menu::stacked::StackedContents;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_ui as up;

use beichen_player::conn::ConnExt;
use beichen_player::GAMEMODE_CREATIVE;
use beichen_player::GAMEMODE_SPECTATOR;

/// `RecipeBookType` ordinals (`RecipeBookType`).
pub const BOOK_TYPE_CRAFTING: i32 = 0;
pub const BOOK_TYPE_FURNACE: i32 = 1;
pub const BOOK_TYPE_BLAST_FURNACE: i32 = 2;
pub const BOOK_TYPE_SMOKER: i32 = 3;

/// `handlePlaceRecipe` (`ServerGamePacketListenerImpl`).
pub fn handle_place_recipe(server: &mut beichen_state::ServerState, eid: i32, container_id: i32, display_id: i32, use_max_items: bool) {
    // `player.resetLastActionTime()` — the port has no idle-timeout clock
    // (`Player.lastActionTime` is client-side only), so there is nothing to
    // reset.
    if server.players().players.get(&eid).map(|p| p.gamemode) == Some(GAMEMODE_SPECTATOR) {
        return;
    }
    // `player.containerMenu.containerId == packet.containerId()`: container 0
    // is the always-open player inventory menu.
    let open_id = server.players().players.get(&eid).and_then(|p| p.open_menu.as_ref()).map_or(0, |m| m.id);
    if open_id != container_id {
        return;
    }
    // `handlePlaceRecipe` (`ServerGamePacketListenerImpl`)
    // checks `containerMenu.stillValid(player)` before it looks up the recipe.
    // An invalid menu must not consume inventory items into a detached grid.
    let valid = match server.players().players.get(&eid).and_then(|p| p.open_menu.as_ref()) {
        Some(menu) => crate::containers::menu_still_valid(server, eid, menu),
        None => true,
    };
    if !valid {
        return;
    }
    // `getRecipeFromDisplay` (`RecipeManager`).
    let Some(display) = beichen_menu::recipebook::display_by_id(display_id) else { return };
    let recipe_id = display.recipe_id.clone();
    // `player.getRecipeBook().contains(recipe.id())`.
    if !crate::advancements::knows_recipe(server, eid, &recipe_id) {
        return;
    }
    let actionable = match menu_family(server, eid, container_id) {
        Some(f) => f,
        None => return,
    };
    let action = match actionable {
        MenuFamily::Crafting { grid_width, grid_height } => {
            let Some(recipe) = beichen_menu::recipebook::recipe_by_id(&recipe_id) else { return };
            // `recipe.value().placementInfo().isImpossibleToPlace()`.
            if recipe.is_special() {
                return;
            }
            place_into_crafting(server, eid, container_id, &recipe, grid_width, grid_height, use_max_items)
        }
        MenuFamily::Furnace(kind) => {
            place_into_furnace(server, eid, container_id, &recipe_id, kind, use_max_items)
        }
        MenuFamily::Other => return,
    };
    if action == PostPlaceAction::PlaceGhostRecipe
        && let Some(p) = server.players().players.get(&eid)
    {
        // `send(new ClientboundPlaceGhostRecipePacket(containerId, display.display()))`
        p.conn.send(
            up::PlaceGhostRecipe::ID,
            &up::PlaceGhostRecipe {
                container_id: p.open_menu.as_ref().map_or(0, |m| m.id),
                recipe_display: display.display.display,
            },
        );
    }
}

/// Which `RecipeBookMenu` the player's current container is, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuFamily {
    Crafting { grid_width: usize, grid_height: usize },
    Furnace(beichen_menu::FurnaceKind),
    Other,
}

fn menu_family(server: &beichen_state::ServerState, eid: i32, container_id: i32) -> Option<MenuFamily> {
    let menu = server.players().players.get(&eid).and_then(|p| p.open_menu.as_ref());
    match (container_id, menu) {
        // Container 0 with no open menu is `InventoryMenu` (2x2).
        (0, None) => Some(MenuFamily::Crafting { grid_width: 2, grid_height: 2 }),
        (_, Some(m)) => Some(match m.kind {
            // `CraftingMenu` — 3x3 (`CraftingMenu`).
            beichen_menu::MenuKind::Crafting { .. } => MenuFamily::Crafting { grid_width: 3, grid_height: 3 },
            // `InventoryMenu` opened as a menu is container 0 only.
            beichen_menu::MenuKind::Furnace { kind, .. } => MenuFamily::Furnace(kind),
            _ => MenuFamily::Other,
        }),
        _ => None,
    }
}

/// `AbstractCraftingMenu.handlePlacement` (`AbstractCraftingMenu`)
/// for the player inventory (2x2) and the crafting table (3x3).
fn place_into_crafting(
    server: &mut beichen_state::ServerState,
    eid: i32,
    container_id: i32,
    recipe: &Recipe,
    grid_width: usize,
    grid_height: usize,
    use_max_items: bool,
) -> PostPlaceAction {
    let grid_slots = grid_width * grid_height;
    let is_open = container_id != 0;
    let mut menu = if is_open {
        match server.players_mut().players.get_mut(&eid).and_then(|p| p.open_menu.take()) {
            Some(m) => m,
            None => return PostPlaceAction::Nothing,
        }
    } else {
        // The container-0 menu is rebuilt per action from the persisted
        // result + 2x2 grid (`player_menu_with_grid`).
        match server.players().players.get(&eid) {
            Some(p) => crate::inventory::player_menu_with_grid(p),
            None => return PostPlaceAction::Nothing,
        }
    };
    let creative = server.players().players.get(&eid).map(|p| p.gamemode == GAMEMODE_CREATIVE).unwrap_or(false);
    let (action, dropped) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return PostPlaceAction::Nothing };
        let mut access = CraftingAccess { menu: &mut menu };
        let mut view = InventoryView::new(&mut p.inventory);
        let outcome = place::try_place(
            &mut access,
            &mut view,
            recipe,
            grid_width,
            grid_height,
            grid_slots,
            &(0..grid_slots).collect::<Vec<_>>(),
            use_max_items,
            // `allowDroppingItemsToClear` = `player.isCreative()`.
            creative,
        );
        (outcome.action, outcome.dropped)
    };
    drop_clear_overflow(server, eid, dropped);
    let refresh = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return PostPlaceAction::Nothing };
        if is_open {
            p.open_menu = Some(menu);
            true
        } else {
            // Write the rebuilt container-0 menu back to the player, then
            // recompute the result slot the way the click path does.
            crate::inventory::save_grid_to_player(p, &menu);
            false
        }
    };
    // `finishPlacingRecipe` → `slotChangedCraftingGrid`: the result slot is
    // recomputed and sent (`CraftingMenu`).
    if refresh {
        crate::inventory::refresh_open_crafting_result(server, eid);
    } else {
        crate::inventory::refresh_inventory_crafting_result(server, eid);
    }
    action
}

/// The menu binding for the 2x2/3x3 crafting grids: grid cells are
/// `locals[1..]`, the result is `locals[0]` (`AbstractCraftingMenu`).
struct CraftingAccess<'a> {
    menu: &'a mut beichen_menu::Menu,
}

impl CraftingAccess<'_> {
    fn grid_len(&self) -> usize {
        match self.menu.kind {
            beichen_menu::MenuKind::Player => 4,
            _ => 9,
        }
    }
}

impl CraftingMenuAccess for CraftingAccess<'_> {
    fn fill_craft_slots_stacked_contents(&self, contents: &mut StackedContents) {
        for i in 0..self.grid_len() {
            let stack = self.grid_item(i);
            // `TransientCraftingContainer.fillStackedContents`: `accountSimpleStack`
            // skips damaged, enchanted and renamed stacks (`Inventory.isUsableForCrafting`).
            if !stack.is_empty() && place::usable_for_crafting(&stack) {
                contents.account(stack.item, beichen_menu::max_stack_size(&stack).min(stack.count));
            }
        }
    }

    fn clear_crafting_content(&mut self) {
        // `resultSlots.clearContent(); craftSlots.clearContent();`
        if let Some(result) = self.menu.locals.first_mut() {
            *result = mc_protocol::item::Slot(None);
        }
        for i in 0..self.grid_len() {
            if let Some(slot) = self.menu.locals.get_mut(i + 1) {
                *slot = mc_protocol::item::Slot(None);
            }
        }
        self.menu.inputs_dirty = true;
    }

    fn grid_item(&self, grid: usize) -> ItemStack {
        self.menu
            .locals
            .get(grid + 1)
            .and_then(|s| s.0.clone())
            .unwrap_or_else(beichen_menu::empty_stack)
    }

    fn set_grid_item(&mut self, grid: usize, stack: ItemStack) {
        if let Some(slot) = self.menu.locals.get_mut(grid + 1) {
            *slot = beichen_menu::to_slot(stack);
            self.menu.inputs_dirty = true;
        }
    }
}

/// `AbstractFurnaceMenu.handlePlacement` (`AbstractFurnaceMenu`):
/// a 1x1 grid at slot 0, slots 0 (input) and 2 (result) cleared, the fuel slot
/// left alone.
fn place_into_furnace(
    server: &mut beichen_state::ServerState,
    eid: i32,
    _container_id: i32,
    recipe_id: &str,
    kind: beichen_menu::FurnaceKind,
    use_max_items: bool,
) -> PostPlaceAction {
    let Some(cooking) = beichen_menu::cooking::recipe_by_id(recipe_id) else {
        // Not a cooking recipe for this family: vanilla's cast would be a
        // client bug; ignore it.
        return PostPlaceAction::Nothing;
    };
    if cooking.kind != kind.cooking_kind() {
        return PostPlaceAction::Nothing;
    }
    let plan = PlacementPlan {
        ingredients: vec![cooking.input.clone()],
        entries: vec![0],
        shaped: None,
    };
    // Vanilla slots read the live furnace, not another viewer's cached menu.
    crate::containers::refresh_open_menu(server, eid);
    let creative = server.players().players.get(&eid).map(|p| p.gamemode == GAMEMODE_CREATIVE).unwrap_or(false);
    let Some(mut menu) = server.players_mut().players.get_mut(&eid).and_then(|p| p.open_menu.take()) else {
        return PostPlaceAction::Nothing;
    };
    let beichen_menu::MenuKind::Furnace { pos, .. } = menu.kind else { unreachable!("furnace menu family") };
    let outcome = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return PostPlaceAction::Nothing };
        let mut access = FurnaceAccess { menu: &mut menu };
        let mut view = InventoryView::new(&mut p.inventory);
        // `slotsToClear = List.of(getSlot(0), getSlot(2))`.
        place::try_place_plan(&mut access, &mut view, &plan, 1, 1, 1, &[0, 2], use_max_items, creative)
    };
    drop_clear_overflow(server, eid, outcome.dropped);
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.open_menu = Some(menu);
    }
    let level = crate::containers::open_menu_level(server, eid);
    if outcome.amount > 0 || outcome.action == PostPlaceAction::PlaceGhostRecipe {
        // Replay `clearGrid`'s intermediate empty input so the flush resets
        // both cook timers even when the replacement stack is the same item (MH-104).
        if let Some(furnace) = server.level_mut(level).world.furnace_mut(pos) {
            furnace.items[beichen_world::furnace::SLOT_INPUT] = beichen_menu::empty_stack();
        }
    }
    // Always flush placed/cleared slots back to the furnace BE before syncing so
    // the next tick cannot restore cleared items (#10 dupe fix) and pulse comparators.
    crate::furnace::flush_open(server, eid);
    beichen_world::behavior::block_entity_changed(&mut server.level_ctx(level), pos);
    crate::containers::refresh_open_menu(server, eid);
    crate::inventory::broadcast_open_menu(server, eid);
    outcome.action
}

/// `ServerPlaceRecipe.clearGrid` places the grid back with
/// `Prediction.SERVER_ONLY` (`ServerPlaceRecipe`): what the inventory
/// cannot take is dropped at the player (`Inventory`).
fn drop_clear_overflow(server: &mut beichen_state::ServerState, eid: i32, dropped: Vec<ItemStack>) {
    for stack in dropped {
        crate::entities::drop_item_from_player(
            server,
            eid,
            stack,
            false,
            false,
            crate::entities::Prediction::ServerOnly,
        );
    }
}

/// The furnace menu binding: slot 0 = input, 1 = fuel, 2 = result
/// (`AbstractFurnaceMenu`).
struct FurnaceAccess<'a> {
    menu: &'a mut beichen_menu::Menu,
}

impl CraftingMenuAccess for FurnaceAccess<'_> {
    fn fill_craft_slots_stacked_contents(&self, contents: &mut StackedContents) {
        // `AbstractFurnaceBlockEntity.fillStackedContents`:
        // `accountStack` (not `accountSimpleStack`) over the three slots.
        for i in 0..3 {
            let stack = self.menu.locals.get(i).and_then(|s| s.0.clone()).unwrap_or_else(beichen_menu::empty_stack);
            if !stack.is_empty() {
                contents.account(stack.item, beichen_menu::max_stack_size(&stack).min(stack.count));
            }
        }
    }

    fn clear_crafting_content(&mut self) {
        // `slotsToClear.forEach(s -> s.set(ItemStack.EMPTY))` — input + result.
        for i in [0usize, 2] {
            if let Some(slot) = self.menu.locals.get_mut(i) {
                *slot = mc_protocol::item::Slot(None);
            }
        }
        self.menu.inputs_dirty = true;
    }

    fn grid_item(&self, grid: usize) -> ItemStack {
        self.menu.locals.get(grid).and_then(|s| s.0.clone()).unwrap_or_else(beichen_menu::empty_stack)
    }

    fn set_grid_item(&mut self, grid: usize, stack: ItemStack) {
        if let Some(slot) = self.menu.locals.get_mut(grid) {
            *slot = beichen_menu::to_slot(stack);
            self.menu.inputs_dirty = true;
        }
    }
}

/// `handleRecipeBookChangeSettingsPacket` (`ServerGamePacketListenerImpl`)
/// → `RecipeBook.setBookSetting`.
pub fn handle_change_settings(server: &mut beichen_state::ServerState, eid: i32, book_type: i32, open: bool, filtering: bool) {
    crate::advancements::set_book_setting(server, eid, book_type, open, filtering);
}

/// `handleRecipeBookSeenRecipePacket` (`ServerGamePacketListenerImpl`):
/// the display's parent recipe loses its highlight flag.
pub fn handle_seen_recipe(server: &mut beichen_state::ServerState, eid: i32, display_id: i32) {
    let Some(display) = beichen_menu::recipebook::display_by_id(display_id) else { return };
    crate::advancements::remove_highlight(server, eid, &display.recipe_id);
}
