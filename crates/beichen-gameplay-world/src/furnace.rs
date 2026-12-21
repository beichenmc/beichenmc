//! Furnace-family tick host — `Feature::Furnaces` system.
//!
//! The block entity itself lives in `beichen_world::furnace`; this module
//! registers the tick, wires the cooking tables (`beichen_menu::cooking`)
//! as [`CookingRecipes`], opens the menu from `try_open_block_menu`, mirrors
//! live timer data slots to whoever has the furnace open, and awards stored
//! recipe XP when the result is taken or the furnace is removed.
//!
//! Vanilla anchors: `AbstractFurnaceBlockEntity.serverTick` /
//! `awardUsedRecipesAndPopExperience`, `AbstractFurnaceMenu`, `FurnaceMenu`,
//! `FurnaceResultSlot.checkTakeAchievements`.

use crate::host::WorldOps as _;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_menu::{FurnaceKind, MenuKind};
use beichen_player::conn::ConnExt;
use beichen_world::access::LevelAccess;
use beichen_world::furnace::{persist, server_tick, CookingOutput, CookingRecipes, Furnace};

/// `CookingRecipes` over the vanilla cooking tables for one furnace family.
pub struct VanillaRecipes {
    pub kind: beichen_menu::cooking::CookingKind,
    /// `minecraft:block/fast_cooking` (`ConditionalValue` in `fuel.json`).
    fast: bool,
}

impl VanillaRecipes {
    /// The cooking view of one furnace family. `fast` is the block's
    /// `minecraft:block/fast_cooking` membership (smoker, blast furnace;
    /// `predicate/block/fast_cooking.json`). The 26.3 cooking providers
    /// (`context_int_provider/cooking/*`, `context_float_provider/cooking/speed_default`)
    /// read only this predicate from the context vanilla builds in
    /// `BaseContainerBlockEntity.getLootContext` (called from
    /// `AbstractFurnaceBlockEntity`), so the block kind stands in for it.
    pub fn for_kind(kind: FurnaceKind) -> Self {
        let fast = beichen_menu::cooking::fuel_values().is_fast_cooking_block(kind.block_name());
        Self { kind: kind.cooking_kind(), fast }
    }
}

impl CookingRecipes for VanillaRecipes {
    fn find_recipe(&self, input: &ItemStack) -> Option<CookingOutput> {
        let r = beichen_menu::cooking::find_cooking(self.kind, input)?;
        Some(CookingOutput {
            id: r.id.clone(),
            cooking_time: r.cooking_time,
            experience: r.experience,
            result: r.assemble(),
        })
    }
    fn burn_duration(&self, fuel: &ItemStack) -> i32 {
        beichen_menu::cooking::fuel_values().burn_duration(fuel, self.fast)
    }
    fn speed_multiplier(&self, fuel: &ItemStack) -> f32 {
        beichen_menu::cooking::fuel_values().speed_multiplier(fuel, self.fast)
    }
    fn crafting_remainder(&self, stack: &ItemStack) -> Option<ItemStack> {
        beichen_menu::recipes::crafting_remainder(stack.item).map(|template| template.create())
    }
}

/// Block name → furnace family (`AbstractFurnaceBlock` subclasses).
pub fn furnace_kind_of(block_name: &str) -> Option<FurnaceKind> {
    Some(match block_name {
        "minecraft:furnace" => FurnaceKind::Furnace,
        "minecraft:blast_furnace" => FurnaceKind::BlastFurnace,
        "minecraft:smoker" => FurnaceKind::Smoker,
        _ => return None,
    })
}

/// `Level.tickBlockEntities` for furnace-family BEs — registered only when
/// `Feature::Furnaces` is on (`build_systems`). Each ticker runs only inside
/// `Level.shouldTickBlocksAt` (`Level`,
/// `ServerLevel`).
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let mut ctx = server.level_ctx(id);
        let mut furnaces = std::mem::take(&mut ctx.world_mut().furnaces);
        // Liveness is decided here (the list is the host's), so `server_tick`
        // runs exactly one `get_block` per in-range furnace per tick.
        let mut dead = Vec::new();
        for (j, (pos, f)) in furnaces.iter_mut().enumerate() {
            if !ctx.world().should_tick_block_entity_at(*pos) {
                continue;
            }
            let name = ctx.get_block(*pos).block().name();
            let Some(kind) = furnace_kind_of(name) else {
                dead.push(j);
                continue;
            };
            let recipes = VanillaRecipes::for_kind(kind);
            if server_tick(&mut ctx, *pos, f, &recipes) {
                // The live inventory changed without a set_block_entity write.
                // A sleeping hopper must see the result even if LIT stays true.
                ctx.world_mut().wake_hoppers_near(*pos);
                // `AbstractFurnaceBlockEntity` `setChanged` on a slot change (`BlockEntity`). The
                // compound is serialized at save and unload (`World::persist_block_entities`), not here.
                beichen_world::behavior::block_entity_changed(&mut ctx, *pos);
            }
        }
        for j in dead.into_iter().rev() {
            furnaces.swap_remove(j);
        }
        ctx.world_mut().furnaces = furnaces;
    }
}


fn apply_furnace(menu: &mut beichen_menu::Menu, f: &Furnace) {
    for i in 0..3 {
        if i < menu.locals.len() {
            beichen_menu::update_slot(&mut menu.locals[i], &f.items[i]);
        }
    }
    if menu.data.len() >= 4 {
        // `AbstractFurnaceBlockEntity.dataAccess` order.
        menu.data[0] = f.lit_time_remaining;
        menu.data[1] = f.lit_total_time;
        menu.data[2] = f.cooking_timer;
        menu.data[3] = f.cooking_total_time;
    }
}

/// Flush open furnace-menu locals into the ticking BE (click path) —
/// `Slot.set` → `AbstractFurnaceBlockEntity.setItem` semantics for each of
/// the three slots (the input slot resets the cook timer when its stack
/// identity changed).
pub fn flush_open(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    let MenuKind::Furnace { pos, kind } = menu.kind else { return };
    let menu = menu.clone();
    let recipes = VanillaRecipes::for_kind(kind);
    let level = p.level;
    let world = &mut server.level_mut(level).world;
    world.ensure_furnace(pos);
    let Some(f) = world.furnace_mut(pos) else { return };
    for i in 0..3 {
        let stack = menu
            .locals
            .get(i)
            .and_then(|s| s.0.clone())
            .unwrap_or_else(beichen_menu::empty_stack);
        f.set_item(i, stack, &recipes);
    }
    let f = f.clone();
    let name = world.block_state(pos).block().name().to_string();
    persist(world, pos, &f, &name);
}

/// Fill a freshly opened furnace menu from the BE.
pub fn fill_menu(menu: &mut beichen_menu::Menu, world: &beichen_world::World, pos: BlockPos) {
    if let Some(f) = world.furnace(pos) {
        apply_furnace(menu, f);
        return;
    }
    if let Some(be) = world.block_entity(pos) {
        let f = Furnace::from_nbt(be);
        apply_furnace(menu, &f);
    }
}

/// `AbstractFurnaceBlockEntity.awardUsedRecipesAndPopExperience`
/// (`AbstractFurnaceBlockEntity`), XP half: the XP pops at the
/// taking player's position (`getRecipesToAwardAndPopExperience(player.level(),
/// player.position())`). Called from the click path when the result slot
/// was taken (`FurnaceResultSlot.checkTakeAchievements`), after [`award_taken_recipes`].
pub fn award_taken_xp(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let level = crate::containers::open_menu_level(server, player_id);
    let Some(position) = server.players().players.get(&player_id).map(|p| p.pos) else { return };
    let mut ctx = server.level_ctx(level);
    if pop_recipe_xp(&mut ctx, pos, position) {
        // The result-slot take clears the history even if the recipe was
        // removed by a datapack. Persist it so a reload cannot pay it again.
        let world = ctx.world_mut();
        let name = world.block_state(pos).block().name();
        if let Some(f) = world.furnace(pos).cloned() {
            persist(world, pos, &f, name);
        }
    }
}

/// `awardUsedRecipesAndPopExperience`'s recipe half for the result-slot take:
/// `getRecipesToAwardAndPopExperience` returns the `RecipeHolder`s of every
/// `recipesUsed` key that still resolves, and the caller awards
/// each one and triggers `recipe_crafted` with the block's items before the
/// map is cleared.
///
/// The XP half is separate; breaking the block never awards recipe-book entries.
pub fn award_taken_recipes(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let level = crate::containers::open_menu_level(server, player_id);
    let (ids, items) = {
        let lvl = server.level(level);
        let Some(f) = lvl.world.furnace(pos) else { return };
        let ids: Vec<(String, i32)> = f
            .recipes_used
            .iter()
            .filter(|(_, n)| *n > 0)
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        // `player.triggerRecipeCrafted(recipe, this.items)`: the
        // furnace's three item slots, empty ones included.
        let items: Vec<mc_protocol::item::ItemStack> = f.items.to_vec();
        (ids, items)
    };
    let mut known: Vec<String> = Vec::with_capacity(ids.len());
    for (id, _count) in &ids {
        // `level.recipeAccess().byKey(key).ifPresent`: an id
        // the recipe table does not resolve is skipped, not awarded.
        if beichen_menu::cooking::recipe_by_id(id).is_none() {
            continue;
        }
        known.push(id.clone());
    }
    if !known.is_empty() {
        // `player.awardRecipes(recipesToAward)`.
        crate::advancements::award_recipes(server, player_id, &known);
        // `for (RecipeHolder<?> recipe : recipesToAward)
        //      player.triggerRecipeCrafted(recipe, this.items);`.
        for id in &known {
            crate::advancements::recipe_crafted(server, player_id, id, &items);
        }
    }
}

/// `AbstractFurnaceBlockEntity`:
/// award unused recipe XP from the old live block entity after its item spill.
pub fn pop_removed_xp(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos) {
    let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    pop_recipe_xp(ctx, pos, center);
}

/// `AbstractFurnaceBlockEntity`:
/// each resolved recipe pays floor(count × experience), with an independent
/// level-random draw against any fractional remainder.
fn pop_recipe_xp(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, position: Vec3) -> bool {
    let Some(furnace) = ctx.world_mut().furnace_mut(pos) else { return false };
    if furnace.recipes_used.is_empty() {
        return false;
    }
    for (id, count) in std::mem::take(&mut furnace.recipes_used) {
        if count <= 0 {
            continue;
        }
        let Some(recipe) = beichen_menu::cooking::recipe_by_id(&id) else { continue };
        let value = count as f32 * recipe.experience;
        let floor = value.floor();
        let fraction = value - floor;
        let reward = floor as i32
            + i32::from(fraction != 0.0 && ctx.world_ticks_mut().random.next_float() < fraction);
        crate::entities::spawn_experience_orb_ctx(ctx, position, reward);
    }
    true
}

/// `player.openMenu(furnaceProvider)` — `AbstractFurnaceBlock.useWithoutItem`
/// (`AbstractFurnaceBlock`). Title `container.furnace` /
/// `container.blast_furnace` / `container.smoker` (the block entity default
/// names, `AbstractFurnaceBlockEntity`).
pub fn open_furnace_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, kind: FurnaceKind) {
    use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let lid = server.player_level(player_id);
    server.level_mut(lid).world.ensure_furnace(pos);
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id(
        "minecraft:menu",
        match kind {
            FurnaceKind::Furnace => "minecraft:furnace",
            FurnaceKind::BlastFurnace => "minecraft:blast_furnace",
            FurnaceKind::Smoker => "minecraft:smoker",
        },
    )
    .unwrap_or(match kind {
        FurnaceKind::Furnace => 14,
        FurnaceKind::BlastFurnace => 10,
        FurnaceKind::Smoker => 22,
    });
    let mut menu = beichen_menu::menus::furnace_menu(pos, kind, id);
    fill_menu(&mut menu, &server.level(lid).world, pos);
    menu.bind_block_entities(&server.level(lid).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable(match kind {
            FurnaceKind::Furnace => "container.furnace",
            FurnaceKind::BlastFurnace => "container.blast_furnace",
            FurnaceKind::Smoker => "container.smoker",
        }),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}
