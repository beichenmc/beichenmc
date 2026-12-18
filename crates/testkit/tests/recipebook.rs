//! Recipe book on the live server: the join-time `ClientboundUpdateRecipes`
//! packet, the initial `ClientboundRecipeBookAdd`/settings send, the
//! `recipe_unlocked` path on inventory change, `/recipe give|take`, the
//! `RecipeBookSeenRecipe` highlight clear and the recipe-book placement
//! (`PlaceRecipe`, `ServerPlaceRecipe`).
//!
//! Vanilla: `PlayerList`, `ServerRecipeBook`,
//! `ServerGamePacketListenerImpl, 1979-2007`,
//! `RecipeCommand`.

use beichen_server::gameplay::advancements;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_serverbound as sp;

const N: &str = "RecBook";

/// Planks held in the player's own slots (9..45), excluding the crafting grid.
fn held(c: &FakeClient, item: &str) -> i32 {
    let want = format!("minecraft:{item}");
    (9..45)
        .filter_map(|i| c.inv.get(i).and_then(|s| s.0.as_ref()))
        .filter(|s| s.item.name() == want)
        .map(|s| s.count)
        .sum()
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.cmd(&format!("clear {N}"));
    srv.cmd(&format!("gamemode survival {N}"));
    c.sync(&mut srv, 4);
    (srv, c)
}

/// `PlayerList`: the join sends the real
/// `ClientboundUpdateRecipesPacket` (nine property sets + the stonecutter
/// entries) and then the recipe book (settings + replace-all add).
#[test]
fn join_sends_update_recipes_and_the_recipe_book() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 6);
    c.clear_journal();
    // Reconnect a second player and inspect only that client's journal.
    let mut d = FakeClient::connect(&mut srv, "RecBook2");
    d.sync(&mut srv, 6);
    let ids: Vec<i32> = d.seen_ids();
    assert!(
        ids.contains(&up::UpdateRecipes::ID),
        "ClientboundUpdateRecipesPacket on join — journal: {ids:?}"
    );
    assert!(ids.contains(&up::SetRecipeBookSettings::ID), "recipe book settings on join");
    assert!(ids.contains(&up::RecipeBookAdd::ID), "initial ClientboundRecipeBookAdd on join");
    // The update-recipes body is the real one: nine property sets
    // (`RecipeManager.RECIPE_PROPERTY_SETS`).
    let pkt = d.last::<up::UpdateRecipes>().expect("update recipes decoded");
    assert_eq!(pkt.item_sets.len(), 9, "the nine synchronized property sets");
    assert!(pkt.stonecutter_recipes.len() > 200, "stonecutter entries: {}", pkt.stonecutter_recipes.len());
    let keys: Vec<String> = pkt.item_sets.iter().map(|(k, _)| k.to_string()).collect();
    assert_eq!(
        keys,
        vec![
            "minecraft:smithing_addition",
            "minecraft:smithing_base",
            "minecraft:smithing_template",
            "minecraft:furnace_input",
            "minecraft:blast_furnace_input",
            "minecraft:smoker_input",
            "minecraft:campfire_input",
            "minecraft:brewing_input",
            "minecraft:brewing_reagent",
        ]
    );
    // The initial add is a replace (`sendInitialRecipeBook` sends
    // `new ClientboundRecipeBookAddPacket(entries, true)`).
    let adds = d.all::<up::RecipeBookAdd>();
    assert!(!adds.is_empty(), "initial book add");
    assert!(adds.first().expect("first add").replace, "the first book packet replaces the client's set");
    let _ = &mut c;
}

/// Picking up planks raises the `recipes/*` advancements' `has_planks`
/// criterion, whose reward unlocks the stick recipe through
/// `ServerRecipeBook.addRecipes` → `ClientboundRecipeBookAddPacket`.
#[test]
fn inventory_change_unlocks_recipes_and_sends_the_add_packet() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("advancement revoke {N} everything"));
    srv.cmd(&format!("recipe take {N} *"));
    c.sync(&mut srv, 2);
    c.clear_journal();
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:stick"));
    srv.give(N, "oak_planks", 8);
    c.until(&mut srv, "recipe book add", 4000, |c| c.count(up::RecipeBookAdd::ID) > 0);
    assert!(
        advancements::knows_recipe(&srv.server, eid, "minecraft:stick"),
        "the stick recipe is unlocked by the recipes/misc stick advancement"
    );
    let adds = c.all::<up::RecipeBookAdd>();
    assert!(!adds.is_empty(), "add packets arrive");
    // The join add is a replace; unlock adds are not.
    let unlock_adds: Vec<&up::RecipeBookAdd> = adds.iter().filter(|a| !a.replace).collect();
    assert!(!unlock_adds.is_empty(), "an unlock add arrives after the pickup: {adds:?}");
    let stick_id = beichen_menu::recipebook::displays_for_recipe("minecraft:stick")[0].display.id;
    let entry = unlock_adds
        .iter()
        .flat_map(|a| &a.entries)
        .find(|e| e.contents.id == stick_id)
        .expect("the stick display is sent");
    assert_eq!(entry.contents.crafting_requirements.as_ref().map(Vec::len), Some(2));
    assert_eq!(entry.contents.category, *beichen_menu::recipebook::category::CRAFTING_MISC);
}

/// `/recipe give` unlocks (#4 the reply wording), `/recipe take` forgets, and
/// a second give of the same recipe fails with vanilla's message.
#[test]
fn recipe_command_gives_and_takes() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    c.clear_journal();
    // Deterministic start: a stale playerdata recipeBook (same offline UUID,
    // reused world dir) would make the give a no-op.
    srv.cmd(&format!("recipe take {N} minecraft:crafting_table"));
    c.sync(&mut srv, 2);
    c.clear_journal();
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:crafting_table"));
    let out = srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    assert!(out.contains("Unlocked 1 recipe(s)"), "reply: {out}");
    assert!(advancements::knows_recipe(&srv.server, eid, "minecraft:crafting_table"));
    c.until(&mut srv, "grant add", 2000, |c| c.count(up::RecipeBookAdd::ID) > 0);
    let add = c.last::<up::RecipeBookAdd>().expect("add");
    assert_eq!(add.entries.len(), 1, "crafting_table has one display");
    assert_eq!(
        add.entries[0].flags & 1,
        1,
        "show_notification=true → notification flag; crafting_table sets show_notification=false"
    );
    let again = srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    assert!(again.contains("No new recipes were learned"), "reply: {again}");
    c.clear_journal();
    let out = srv.cmd(&format!("recipe take {N} minecraft:crafting_table"));
    assert!(out.contains("Took 1 recipe(s)"), "reply: {out}");
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:crafting_table"));
    c.until(&mut srv, "remove packet", 2000, |c| c.count(up::RecipeBookRemove::ID) > 0);
    let rm = c.last::<up::RecipeBookRemove>().expect("remove");
    assert_eq!(rm.recipes.len(), 1);
    let gone = srv.cmd(&format!("recipe take {N} minecraft:crafting_table"));
    assert!(gone.contains("No recipes could be forgotten"), "reply: {gone}");
    // 26.4 rejects the unknown registry key while parsing and reports its cursor.
    let bad = srv.cmd(&format!("recipe give {N} minecraft:not_a_recipe"));
    assert_eq!(bad, "Can't find element 'minecraft:not_a_recipe' of type 'minecraft:recipe'...t_a_recipe<--[HERE]");
}

/// `/recipe give *` and `/recipe take *` walk `getLearnableRecipes()`
/// (`RecipeCommand`): the `isSpecial()` recipes are never given.
#[test]
fn recipe_command_all_walks_the_learnable_recipes() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("recipe take {N} *"));
    c.sync(&mut srv, 2);
    c.clear_journal();
    // `ShapedRecipe.display()` and `ShapelessRecipe.display()` each return a single display
    // (`ShapedRecipe`, `ShapelessRecipe`): pinned here, not read back from the port.
    for id in ["minecraft:stick", "minecraft:crafting_table", "minecraft:oak_planks"] {
        assert_eq!(beichen_menu::recipebook::displays_for_recipe(id).len(), 1, "{id}");
    }
    // `ServerRecipeBook.addRecipes` returns `recipesToAdd.size()` (`ServerRecipeBook`):
    // one entry per display, not per recipe, and the reply prints that total.
    let want: usize = beichen_menu::recipebook::learnable_recipes()
        .map(|m| beichen_menu::recipebook::displays_for_recipe(m.id).len())
        .sum();
    let out = srv.cmd(&format!("recipe give {N} *"));
    assert!(out.contains(&format!("Unlocked {want} recipe(s)")), "reply: {out}");
    assert!(advancements::knows_recipe(&srv.server, eid, "minecraft:crafting_table"));
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:shield_decoration"));
}

/// `RecipeBookSeenRecipe` clears the highlight flag the add packet set; the
/// next join's replace-all add carries highlight=false.
#[test]
fn seen_recipe_clears_the_highlight() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    c.sync(&mut srv, 2);
    let uuid = srv.server.players.players.get(&eid).expect("player").identity.uuid;
    assert!(
        srv.server.players.advancements.state_mut(uuid).recipe_highlight.contains("minecraft:crafting_table"),
        "give flags the entry"
    );
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:crafting_table")[0].display.id;
    c.send(sp::RecipeBookSeenRecipe::ID, &sp::RecipeBookSeenRecipe { recipe: display });
    c.until_server(&mut srv, "highlight cleared", 200, |s| {
        !s.players.advancements.recipe_highlight(uuid).is_some_and(|h| h.contains("minecraft:crafting_table"))
    });
}

/// `RecipeBookChangeSettings` stores the open/filtering flags per book type.
#[test]
fn change_settings_updates_the_book_type() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let uuid = srv.server.players.players.get(&eid).expect("player").identity.uuid;
    c.send(
        sp::RecipeBookChangeSettings::ID,
        &sp::RecipeBookChangeSettings { book_type: 0, is_open: true, is_filtering: true },
    );
    // The packet is processed on the next pump/tick: wait for the effect
    // rather than assuming one sync is enough.
    c.until_server(&mut srv, "crafting settings", 200, |s| {
        s.players.advancements.book_settings(uuid).is_some_and(|b| b.crafting.open && b.crafting.filtering)
    });
    {
        let settings = srv.server.players.advancements.book_settings_mut(uuid).expect("settings");
        assert!(settings.crafting.open);
        assert!(settings.crafting.filtering);
        assert!(!settings.furnace.open, "other types untouched");
    }
    // Furnace type now.
    c.send(
        sp::RecipeBookChangeSettings::ID,
        &sp::RecipeBookChangeSettings { book_type: 1, is_open: false, is_filtering: true },
    );
    c.until_server(&mut srv, "furnace settings", 200, |s| {
        s.players.advancements.book_settings(uuid).is_some_and(|b| !b.furnace.open && b.furnace.filtering)
    });
    let settings = srv.server.players.advancements.book_settings_mut(uuid).expect("settings");
    assert!(!settings.furnace.open);
    assert!(settings.furnace.filtering);
    // The crafting flags survived.
    assert!(settings.crafting.open && settings.crafting.filtering);
}

/// Placement into the 2x2 grid: `/recipe give` the crafting table recipe, then
/// `PlaceRecipe` moves four planks from the inventory into the grid cells and
/// the result slot shows a crafting table.
#[test]
fn place_recipe_fills_the_two_by_two_grid() {
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_planks", 8);
    c.until(&mut srv, "planks", 4000, |c| c.inv_slot("oak_planks").is_some());
    srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    c.sync(&mut srv, 2);
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:crafting_table")[0].display.id;
    assert!(
        advancements::knows_recipe(&srv.server, srv.eid(N), "minecraft:crafting_table"),
        "the command unlocked the recipe before the placement"
    );
    c.send(sp::PlaceRecipe::ID, &sp::PlaceRecipe { container_id: 0, recipe: display, use_max_items: false });
    c.until(&mut srv, "grid filled", 4000, |c| {
        c.inv.get(1).and_then(|s| s.0.as_ref()).map(|s| s.item.name()) == Some("minecraft:oak_planks")
    });
    for slot in 1..=4 {
        let stack = c.inv[slot].0.as_ref().unwrap_or_else(|| panic!("grid slot {slot} filled"));
        assert_eq!(stack.item.name(), "minecraft:oak_planks", "grid slot {slot}");
        assert_eq!(stack.count, 1, "one craft's worth per slot");
    }
    let result = c.inv[0].0.as_ref().expect("result slot");
    assert_eq!(result.item.name(), "minecraft:crafting_table");
    assert_eq!(result.count, 1);
    assert_eq!(held(&c, "oak_planks"), 4, "four planks consumed into the grid");
}

/// Shift-placement (`useMaxItems`): 16 planks fill each cell with 4
/// (`ServerPlaceRecipe.calculateAmountToCraft` → the biggest craftable stack).
#[test]
fn place_recipe_shift_uses_the_max_stack() {
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_planks", 16);
    c.until(&mut srv, "planks", 4000, |c| held(c, "oak_planks") == 16);
    srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    c.sync(&mut srv, 2);
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:crafting_table")[0].display.id;
    c.send(sp::PlaceRecipe::ID, &sp::PlaceRecipe { container_id: 0, recipe: display, use_max_items: true });
    c.until(&mut srv, "grid filled", 4000, |c| {
        c.inv.get(1).and_then(|s| s.0.as_ref()).map(|s| s.count) == Some(4)
    });
    for slot in 1..=4 {
        assert_eq!(c.inv[slot].0.as_ref().map(|s| s.count), Some(4), "slot {slot}");
    }
    assert_eq!(held(&c, "oak_planks"), 0, "all 16 planks placed");
    // The result slot holds one craft's output (`slotChangedCraftingGrid` →
    // `recipe.assemble`), not the craft count.
    assert_eq!(c.inv[0].0.as_ref().map(|s| (s.item.name(), s.count)), Some(("minecraft:crafting_table", 1)));
}

/// A recipe whose ingredients are missing sends `ClientboundPlaceGhostRecipe`
/// and leaves the grid empty (`ServerPlaceRecipe.tryPlaceRecipe`'s
/// `PLACE_GHOST_RECIPE` branch).
#[test]
fn place_recipe_without_items_sends_the_ghost() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("recipe give {N} minecraft:crafting_table"));
    c.sync(&mut srv, 2);
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:crafting_table")[0].display.id;
    c.clear_journal();
    c.send(sp::PlaceRecipe::ID, &sp::PlaceRecipe { container_id: 0, recipe: display, use_max_items: false });
    c.until(&mut srv, "ghost recipe", 4000, |c| c.count(up::PlaceGhostRecipe::ID) > 0);
    let ghost = c.last::<up::PlaceGhostRecipe>().expect("ghost");
    assert_eq!(ghost.container_id, 0);
    assert!(matches!(ghost.recipe_display, up::RecipeDisplay::ShapedCrafting { .. }));
    for slot in 1..=4 {
        assert!(c.inv[slot].0.is_none(), "grid slot {slot} stays empty");
    }
}

/// Creative placement with no room in the inventory: the grid's iron ingot
/// cannot go back, so `ServerPlaceRecipe.clearGrid` hands it to
/// `Inventory.placeItemBackInInventory`, whose `player.drop` throws it at
/// the player (`ServerPlaceRecipe`, `Inventory`).
#[test]
fn clear_overflow_is_dropped_at_the_player() {
    let (mut srv, mut c) = boot();
    srv.cmd(&format!("gamemode creative {N}"));
    c.sync(&mut srv, 4);
    srv.give(N, "iron_ingot", 3);
    c.until(&mut srv, "iron", 4000, |c| c.inv_slot("iron_ingot").is_some());
    let from = c.inv_slot("iron_ingot").expect("iron slot");
    c.click(&mut srv, from as i16);
    c.click(&mut srv, 1);
    for _ in 0..36 {
        srv.give(N, "diamond", 64);
    }
    c.sync(&mut srv, 4);
    srv.cmd(&format!("recipe give {N} minecraft:oak_planks"));
    c.sync(&mut srv, 2);
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:oak_planks")[0].display.id;
    c.clear_journal();
    c.send(sp::PlaceRecipe::ID, &sp::PlaceRecipe { container_id: 0, recipe: display, use_max_items: false });
    c.until(&mut srv, "ghost recipe", 4000, |c| c.count(up::PlaceGhostRecipe::ID) > 0);
    for slot in 1..=4 {
        assert!(c.inv[slot].0.is_none(), "grid slot {slot} cleared");
    }
    let dropped: Vec<String> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.item_entity_name(*eid))
        .collect();
    assert!(dropped.iter().any(|n| n == "minecraft:iron_ingot"), "overflow dropped: {dropped:?}");
}

/// The crafting table's 3x3 grid takes the same placement, and a 2x2 recipe
/// lands in the top-left block (`PlaceRecipeHelper` non-centred layout).
#[test]
fn place_recipe_into_the_crafting_table() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 4);
    c.until(&mut srv, "logs", 4000, |c| c.inv_slot("oak_log").is_some());
    srv.cmd(&format!("recipe give {N} minecraft:oak_planks"));
    c.sync(&mut srv, 2);
    let pos = mc_data::math::BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:crafting_table", pos.x, pos.y, pos.z));
    c.place_at(&mut srv, pos, 1, mc_data::math::Vec3::new(0.5, 1.0, 0.5));
    c.until(&mut srv, "crafting menu", 4000, |c| c.count(wp::OpenScreen::ID) > 0);
    let container = c.last::<wp::OpenScreen>().expect("open screen").container_id;
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:oak_planks")[0].display.id;
    c.send(sp::PlaceRecipe::ID, &sp::PlaceRecipe { container_id: container, recipe: display, use_max_items: false });
    c.until(&mut srv, "table grid filled", 4000, |c| c.open_slot_name(1) == Some("minecraft:oak_log"));
    // Slot 1 is the grid's first cell (slot 0 is the result).
    assert_eq!(c.open_slot_name(0), Some("minecraft:oak_planks"), "result slot shows planks");
    for slot in 2..=9 {
        assert_eq!(c.open_slot_name(slot), None, "grid slot {slot} stays empty");
    }
}

/// Furnace placement returns the finished stack and persists the new input.
#[test]
fn place_recipe_into_the_furnace() {
    use beichen_server::gameplay::recipebook;
    let (mut srv, mut c) = boot();
    let pos = mc_data::math::BlockPos::new(2, 201, 0);
    let at = format!("{} {} {}", pos.x, pos.y, pos.z);
    let recipe = "minecraft:iron_ingot_from_smelting_raw_iron";
    srv.cmd(&format!("setblock {at} minecraft:furnace"));
    let comparator = mc_data::math::BlockPos::new(3, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:comparator[facing=west,mode=compare,powered=false]");
    let signal = |srv: &TestServer| {
        srv.server.overworld().world.block_entity(comparator).and_then(|be| be.get_int("OutputSignal"))
    };
    srv.cmd(&format!("item replace block {at} container.0 with minecraft:raw_iron 32"));
    srv.cmd(&format!("item replace block {at} container.2 with minecraft:iron_ingot 64"));
    srv.cmd(&format!("recipe give {N} {recipe}"));
    c.place_at(&mut srv, pos, 1, mc_data::math::Vec3::new(0.5, 1.0, 0.5));
    c.until(&mut srv, "furnace menu", 4000, |c| c.open_slot_name(2) == Some("minecraft:iron_ingot"));
    srv.give(N, "raw_iron", 1);
    let eid = srv.eid(N);
    let container = srv.player(N).open_menu.as_ref().expect("open furnace").id;
    let display = beichen_menu::recipebook::displays_for_recipe(recipe)[0].display.id;
    assert_eq!(srv.count_item(N, "iron_ingot"), 0);
    srv.tick_n(4);
    assert_eq!(signal(&srv), Some(8), "the comparator includes the finished stack");
    let furnace = srv.server.overworld_mut().world.furnace_mut(pos).expect("live furnace");
    furnace.cooking_timer = 23;
    furnace.cooking_total_time = 160;

    recipebook::handle_place_recipe(&mut srv.server, eid, container, display, false);
    srv.tick_n(1);

    assert_eq!(srv.count_item(N, "iron_ingot"), 64, "the output was returned once");
    assert_eq!(srv.count_item(N, "raw_iron"), 0, "one more raw iron was placed");
    let furnace = srv.server.overworld().world.furnace(pos).expect("live furnace");
    assert!(furnace.items[2].is_empty(), "the block entity no longer holds the output");
    assert_eq!((furnace.items[0].item.name(), furnace.items[0].count), ("minecraft:raw_iron", 33));
    assert_eq!((furnace.cooking_timer, furnace.cooking_total_time), (0, 200), "replacing the input restarts the cook");
    srv.tick_n(4);
    assert_eq!(signal(&srv), Some(3), "the comparator now sees only the placed input");
}

/// `handlePlaceRecipe` refuses a menu whose block is gone before it looks
/// up the recipe (`ServerGamePacketListenerImpl`): the packet
/// must not consume inventory items into a detached grid.
#[test]
fn place_recipe_refuses_an_invalid_menu() {
    use beichen_server::gameplay::recipebook;
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give(N, "oak_log", 4);
    c.until(&mut srv, "logs", 4000, |c| c.inv_slot("oak_log").is_some());
    srv.cmd(&format!("recipe give {N} minecraft:oak_planks"));
    c.sync(&mut srv, 2);
    let pos = mc_data::math::BlockPos::new(2, 201, 0);
    srv.cmd(&format!("setblock {} {} {} minecraft:crafting_table", pos.x, pos.y, pos.z));
    c.place_at(&mut srv, pos, 1, mc_data::math::Vec3::new(0.5, 1.0, 0.5));
    c.until(&mut srv, "crafting menu", 4000, |c| c.count(wp::OpenScreen::ID) > 0);
    let container = c.last::<wp::OpenScreen>().expect("open screen").container_id;
    let eid = srv.eid(N);
    assert_eq!(srv.count_item(N, "oak_log"), 4, "four logs are in the inventory");
    assert_eq!(held(&c, "oak_log"), 4, "the client sees the same four logs");

    // The block is gone, but the menu is still open until the next tick's
    // `stillValid` close. The packet arrives inside that window.
    srv.cmd(&format!("setblock {} {} {} minecraft:air", pos.x, pos.y, pos.z));
    assert!(srv.player(N).open_menu.is_some(), "the menu has not been closed yet");
    let display = beichen_menu::recipebook::displays_for_recipe("minecraft:oak_planks")[0].display.id;
    recipebook::handle_place_recipe(&mut srv.server, eid, container, display, false);

    assert_eq!(srv.count_item(N, "oak_log"), 4, "an invalid menu consumes nothing");
    let menu = srv.player(N).open_menu.as_ref().expect("the menu is still open until the tick");
    for slot in 1..=9 {
        assert!(
            menu.locals[slot].0.is_none(),
            "the refused placement left grid slot {slot} empty"
        );
    }
}

/// Crafting a recipe unlocks it (`RecipeCraftingHolder.awardUsedRecipes`,
/// `RecipeCraftingHolder`): a recipe obtained without the
/// advancement reward lands in the book on the first craft.
#[test]
fn crafting_unlocks_the_used_recipe() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    // The `recipes/*` reward for logs may already have unlocked the planks
    // recipe on pickup; forget it again so only the craft can unlock it.
    srv.give(N, "oak_log", 2);
    c.until(&mut srv, "logs", 4000, |c| c.inv_slot("oak_log").is_some());
    c.sync(&mut srv, 4);
    srv.cmd(&format!("recipe take {N} minecraft:oak_planks"));
    c.sync(&mut srv, 2);
    assert!(!advancements::knows_recipe(&srv.server, eid, "minecraft:oak_planks"));
    let src = c.inv_slot("oak_log").expect("logs") as i16;
    c.click(&mut srv, src);
    c.click(&mut srv, 1);
    assert_eq!(
        c.inv[0].0.as_ref().map(|s| (s.item.name(), s.count)),
        Some(("minecraft:oak_planks", 4)),
        "the log crafts into planks"
    );
    c.clear_journal();
    c.click(&mut srv, 0);
    c.until_server(&mut srv, "oak_planks unlocked by crafting", 300, |s| {
        advancements::knows_recipe(s, eid, "minecraft:oak_planks")
    });
    c.until(&mut srv, "unlock add packet", 300, |c| c.count(up::RecipeBookAdd::ID) > 0);
    let add = c.last::<up::RecipeBookAdd>().expect("add");
    assert!(!add.replace);
    assert!(
        add.entries.iter().any(|e| beichen_menu::recipebook::display_by_id(e.contents.id)
            .is_some_and(|d| d.recipe_id == "minecraft:oak_planks")),
        "the planks display is added"
    );
}

/// P12 regression: plugin custom recipes (e.g. a custom shaped crafting recipe)
/// generate `CUSTOM_DISPLAYS`, appear in `learnable_recipe_ids` and
/// `displays_for_recipe`, and are sent in `send_initial_recipe_book` to joining
/// clients so they show up as craftable in the crafting-table recipe book.
#[test]
fn custom_shaped_recipe_appears_in_initial_recipe_book_and_cleans_up() {
    use beichen_menu::recipes::{Ingredient, Recipe, ResultSpec};
    use mc_data::item::Item;

    const CUSTOM_ID: &str = "testkit:custom_golden_snack";
    let _ = beichen_menu::recipebook::remove_custom_displays(CUSTOM_ID);
    beichen_menu::recipes::remove_recipe(CUSTOM_ID);

    let gold = Item::from_name("minecraft:gold_ingot").expect("gold_ingot");
    let apple = Item::from_name("minecraft:apple").expect("apple");
    let gap = Item::from_name("minecraft:golden_apple").expect("golden_apple");
    let ing_gold = Some(Ingredient::Items(vec![gold]));
    let ing_apple = Some(Ingredient::Items(vec![apple]));
    let recipe = Recipe::Shaped {
        id: CUSTOM_ID.to_string(),
        width: 3,
        height: 3,
        ingredients: vec![
            ing_gold.clone(),
            ing_gold.clone(),
            ing_gold.clone(),
            ing_gold.clone(),
            ing_apple,
            ing_gold.clone(),
            ing_gold.clone(),
            ing_gold.clone(),
            ing_gold,
        ],
        ingredient_count: 9,
        symmetrical: false,
        result: ResultSpec {
            item: gap,
            count: 1,
            patch: Default::default(),
        },
    };
    beichen_menu::recipes::add_recipe(recipe);

    // 1. learnable_recipe_ids and displays_for_recipe expose the custom recipe.
    assert!(
        beichen_menu::recipebook::learnable_recipe_ids().iter().any(|id| id == CUSTOM_ID),
        "custom recipe must appear in learnable_recipe_ids"
    );
    let displays = beichen_menu::recipebook::displays_for_recipe(CUSTOM_ID);
    assert!(
        !displays.is_empty(),
        "displays_for_recipe must populate CUSTOM_DISPLAYS for custom recipes"
    );
    let custom_display_id = displays[0].display.id;

    // 2. A newly joining client receives the custom recipe display in its initial RecipeBookAdd.
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut joiner = FakeClient::connect(&mut srv, "CustomRecJoin");
    joiner.sync(&mut srv, 4);
    let saw_custom = joiner
        .all::<up::RecipeBookAdd>()
        .into_iter()
        .any(|pkt| pkt.replace && pkt.entries.iter().any(|e| e.contents.id == custom_display_id));
    assert!(
        saw_custom,
        "initial RecipeBookAdd on join must include active custom recipe display {custom_display_id}"
    );

    // 3. Removing custom displays returns the display id and clears it from lookup.
    let removed = beichen_menu::recipebook::remove_custom_displays(CUSTOM_ID);
    assert_eq!(removed, vec![custom_display_id]);
    beichen_menu::recipes::remove_recipe(CUSTOM_ID);
    assert!(beichen_menu::recipebook::displays_for_recipe(CUSTOM_ID).is_empty());
}
