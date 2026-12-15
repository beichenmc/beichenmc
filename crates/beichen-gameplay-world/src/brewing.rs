//! Brewing-stand tick host — `Feature::Brewing` system.
//!
//! The block entity itself lives in `beichen-world::brewing`; this module
//! registers the tick, wires `PotionBrewing` as [`BrewingRecipes`], opens the
//! menu from `try_open_block_menu`, and mirrors live brew-time, fuel and their
//! totals to whoever has the stand open.

use crate::host::WorldOps as _;
use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;

use beichen_menu::brewing::VANILLA;
use beichen_menu::MenuKind;
use beichen_world::access::LevelAccess;
use beichen_world::brewing::{server_tick, BrewingRecipes, BrewingStand};

struct VanillaRecipes;

impl BrewingRecipes for VanillaRecipes {
    fn is_ingredient(&self, ingredient: &ItemStack) -> bool {
        VANILLA.is_ingredient(ingredient)
    }
    fn has_mix(&self, source: &ItemStack, ingredient: &ItemStack) -> bool {
        VANILLA.has_mix(source, ingredient)
    }
    fn mix(&self, ingredient: &ItemStack, source: &ItemStack) -> ItemStack {
        VANILLA.mix(ingredient, source)
    }
    fn crafting_remainder(&self, stack: &ItemStack) -> Option<ItemStack> {
        beichen_menu::recipes::crafting_remainder(stack.item).map(|template| template.create())
    }
}

/// `Level.tickBlockEntities` for brewing stands — registered only when
/// `Feature::Brewing` is on (`build_systems`).
pub fn tick(server: &mut beichen_state::ServerState) {
    let recipes = VanillaRecipes;
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `Level.tickBlockEntities` runs inside `ServerLevel.tick`'s
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let mut ctx = server.level_ctx(id);
        let mut stands = std::mem::take(&mut ctx.world_mut().brewing_stands);
        // Liveness is decided here (the list is the host's). `server_tick` reads the stand's
        // block only on a fuel refill (`fuel_values`) and when the bottle bits change.
        let mut dead = Vec::new();
        for (j, (pos, stand)) in stands.iter_mut().enumerate() {
            if !ctx.world().should_tick_block_entity_at(*pos) {
                continue;
            }
            if ctx.get_block(*pos).block().name() != "minecraft:brewing_stand" {
                dead.push(j);
                continue;
            }
            if server_tick(&mut ctx, *pos, stand, &recipes) {
                // As with furnaces, the live slots change before serialization.
                ctx.world_mut().wake_hoppers_near(*pos);
                // `BrewingStandBlockEntity` `setChanged` on a slot change (`BlockEntity`). The
                // compound is serialized at save and unload (`World::persist_block_entities`), not here.
                beichen_world::behavior::block_entity_changed(&mut ctx, *pos);
            }
        }
        for j in dead.into_iter().rev() {
            stands.swap_remove(j);
        }
        ctx.world_mut().brewing_stands = stands;
    }
}


fn apply_stand(menu: &mut beichen_menu::Menu, stand: &BrewingStand) {
    for i in 0..5 {
        if i < menu.locals.len() {
            beichen_menu::update_slot(&mut menu.locals[i], &stand.items[i]);
        }
    }
    // `BrewingStandBlockEntity.dataAccess` (`BrewingStandBlockEntity`):
    // brewTime, fuel, totalBrewTime, totalFuel.
    if menu.data.len() >= 4 {
        menu.data[0] = stand.brew_time;
        menu.data[1] = stand.fuel;
        menu.data[2] = stand.total_brew_time;
        menu.data[3] = stand.total_fuel;
    }
}

/// Flush open brewing-menu locals into the ticking BE (click path).
pub fn flush_open(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::Brewing { .. }) {
        return;
    }
    let menu = menu.clone();
    beichen_menu::menus::flush_brewing(&menu, &mut server.level_mut(server.player_level(player_id)).world);
}

/// Fill a freshly opened brewing menu from the stand.
pub fn fill_menu(menu: &mut beichen_menu::Menu, world: &beichen_world::World, pos: BlockPos) {
    if let Some(stand) = world.brewing_stand(pos) {
        apply_stand(menu, stand);
        return;
    }
    if let Some(be) = world.block_entity(pos) {
        let stand = BrewingStand::from_nbt(be);
        apply_stand(menu, &stand);
    }
}
