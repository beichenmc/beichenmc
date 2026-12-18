//! `recipes` interface — runtime crafting-recipe registration.
//!
//! Bukkit's `Server.addRecipe` / `removeRecipe` / `clearRecipes`. The host
//! side already models custom recipes
//! (`beichen_menu::recipes::{add_recipe, remove_recipe, clear_custom_recipes}`,
//! checked before the vanilla table at `recipes.rs:1488-1492`); this module
//! is the guest-facing bridge over them.
//!
//! Scoped per plugin: `clear` only drops the ids this plugin registered, so
//! two guests cannot stomp each other's recipes (Bukkit's `clearRecipes` is
//! server-wide and would).
//!
//! The client recipe book needs no per-recipe packet here: custom recipes are
//! not in vanilla's `RecipeManager` registry, so they never appear as
//! `ClientboundUpdateRecipes` display entries. They still *craft* client-side
//! because the client resolves a craft by the grid recipe list it was sent —
//! `Server::send_recipes` (the join `UpdateRecipes`) — and a custom recipe
//! that shadows a vanilla shape reuses that vanilla entry's display slot. A
//! custom recipe with no vanilla twin crafts server-side only, which is what
//! the plugin API can promise without a registry entry.

use super::super::ctx::ServerCtx;
use super::super::ctx::stack_from_bytes;
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

use beichen_menu::recipes::Recipe;
use beichen_menu::recipes::{Ingredient, ResultSpec};
use mc_data::item::Item;

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, RwLock};

/// Ownership is process-wide for the same reason `beichen_menu`'s recipe
/// table is process-wide. A vanilla id stays hidden while any enabled guest
/// owns it; the last owner releasing it restores the recipe.
static VANILLA_OWNERS: LazyLock<RwLock<HashMap<String, HashSet<String>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn hide_vanilla_owned(plugin: &str, id: &str) {
    VANILLA_OWNERS
        .write()
        .expect("vanilla recipe ownership lock poisoned")
        .entry(plugin.to_string())
        .or_default()
        .insert(id.to_string());
    beichen_menu::recipes::disable_vanilla(id);
}

/// Drop one owner and restore the recipe only when no guest still owns it.
fn release_vanilla_owned(plugin: &str, id: &str) -> bool {
    let mut owners = VANILLA_OWNERS
        .write()
        .expect("vanilla recipe ownership lock poisoned");
    if let Some(ids) = owners.get_mut(plugin) {
        ids.remove(id);
    }
    if owners.get(plugin).is_some_and(HashSet::is_empty) {
        owners.remove(plugin);
    }
    let restore = !owners.values().any(|ids| ids.contains(id));
    drop(owners);
    if restore {
        beichen_menu::recipes::enable_vanilla(id);
    }
    restore
}

/// Drop every vanilla hide owned by a trapped/cleared guest. Returns the ids
/// that became unowned and were actually restored.
fn release_all_vanilla_owned(plugin: &str) -> Vec<String> {
    let mut owners = VANILLA_OWNERS
        .write()
        .expect("vanilla recipe ownership lock poisoned");
    let Some(ids) = owners.remove(plugin) else { return Vec::new() };
    let restore: Vec<String> = ids
        .into_iter()
        .filter(|id| !owners.values().any(|owned| owned.contains(id)))
        .collect();
    drop(owners);
    for id in &restore {
        beichen_menu::recipes::enable_vanilla(id);
    }
    restore
}

/// A guest's registered custom-recipe ids, shared between its `ServerCtx` and
/// the loader (see `PluginState::recipe_ids`).
pub(crate) type RecipeIds = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// Release all process-wide recipe state a failed or trapped guest owned: its
/// vanilla hides (restored when no other guest owns them) and every custom
/// recipe it registered. Runs for a trap in a guest window and for a trap in
/// `on-enable`, where the guest's store is already dropped.
pub(crate) fn cleanup_plugin_recipes(plugin: &str, custom: &RecipeIds) {
    release_all_vanilla_owned(plugin);
    for id in std::mem::take(&mut *custom.lock().expect("recipe ids lock poisoned")) {
        let _ = beichen_menu::recipebook::remove_custom_displays(&id);
        beichen_menu::recipes::remove_recipe(&id);
    }
}

/// `ingredient` (WIT variant) → the menu model, deduplicated per plugin.
fn ingredient_of(i: &wit_ingredient) -> Option<Ingredient> {
    Some(match i {
        wit_ingredient::Item(id) => Ingredient::Items(vec![Item::from_name(id)?]),
        wit_ingredient::Tag(tag) => Ingredient::Tag(tag.clone()),
    })
}

/// The WIT ingredient type, named for the `#[cfg]`-free helper signature.
#[allow(non_camel_case_types)]
type wit_ingredient = wit::recipes::Ingredient;

/// `item-stack` → `ResultSpec` (item + count + the components we can carry).
fn result_of(bytes: &[u8]) -> Option<ResultSpec> {
    let stack = stack_from_bytes(bytes)?;
    Some(ResultSpec {
        item: stack.item,
        count: stack.count,
        patch: stack.patch,
    })
}

/// Build a `Recipe::Shaped` from the WIT record. `None` on a ragged pattern,
/// an unmapped key, a duplicate id, or a result that does not decode.
fn shaped_of(r: &wit::recipes::ShapedRecipe) -> Option<Recipe> {
    let height = r.pattern.len();
    if height == 0 || height > 3 {
        return None;
    }
    let width = r.pattern[0].chars().count();
    if width == 0 || width > 3 {
        return None;
    }
    if r.pattern.iter().any(|row| row.chars().count() != width) {
        return None;
    }
    // `keys` maps a one-character key to its ingredient.
    let mut keymap: Vec<(char, Ingredient)> = Vec::with_capacity(r.keys.len());
    for (k, ing) in &r.keys {
        let mut chars = k.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            return None;
        };
        keymap.push((c, ingredient_of(ing)?));
    }
    let mut ingredients: Vec<Option<Ingredient>> = Vec::with_capacity(width * height);
    let mut ingredient_count = 0usize;
    for row in &r.pattern {
        for c in row.chars() {
            if c == ' ' {
                ingredients.push(None);
                continue;
            }
            let ing = keymap
                .iter()
                .find(|(k, _)| *k == c)
                .map(|(_, i)| i.clone())?;
            ingredients.push(Some(ing));
            ingredient_count += 1;
        }
    }
    if ingredient_count == 0 {
        return None;
    }
    let result = result_of(&r.output)?;
    Some(Recipe::Shaped {
        id: r.id.clone(),
        width,
        height,
        ingredients,
        ingredient_count,
        // `Util.isSymmetrical(ItemStack, width, height)` returns FALSE for any
        // shaped recipe whose result has a non-empty `.getIngredients()` —
        // i.e. every shaped recipe with a real item — so vanilla always tries
        // the unmirrored pattern first, then the mirrored one
        // (`ShapedRecipe.matches`). `symmetrical: false` is that path.
        symmetrical: false,
        result,
    })
}

fn shapeless_of(r: &wit::recipes::ShapelessRecipe) -> Option<Recipe> {
    if r.ingredients.is_empty() {
        return None;
    }
    let mut ingredients = Vec::with_capacity(r.ingredients.len());
    for i in &r.ingredients {
        ingredients.push(ingredient_of(i)?);
    }
    let result = result_of(&r.output)?;
    Some(Recipe::Shapeless {
        id: r.id.clone(),
        ingredients,
        result,
    })
}

impl<'a> Api<'a> {
    /// `Server.addRecipe` — replace-by-id then push, so re-registering the
    /// same key swaps the definition (vanilla `RecipeManager.replaceRecipes`
    /// dedupes by id). Registers recipe-book display entries and broadcasts
    /// `RecipeBookAdd` (plus `RecipeBookRemove` for any replaced display ids)
    /// to online players so custom recipes appear craftable in the crafting
    /// table recipe book immediately. Returns whether the recipe stuck.
    pub fn add_custom_recipe(&mut self, recipe: Recipe) -> bool {
        let id = recipe.id().to_string();
        if !self.owns_recipe(&id) {
            return false;
        }
        let replaced_display_ids = beichen_menu::recipebook::remove_custom_displays(&id);
        beichen_menu::recipes::remove_recipe(&id);
        beichen_menu::recipes::add_recipe(recipe);
        let new_displays = beichen_menu::recipebook::custom_displays(&id);
        {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_ui as cbui;
            if !replaced_display_ids.is_empty() {
                let rm = cbui::RecipeBookRemove { recipes: replaced_display_ids };
                for p in self.server.players().players.values() {
                    p.conn.send(cbui::RecipeBookRemove::ID, &rm);
                }
            }
            if !new_displays.is_empty() {
                let entries: Vec<cbui::RecipeBookAddEntry> = new_displays
                    .into_iter()
                    .map(|info| cbui::RecipeBookAddEntry::new(info.display, false, false))
                    .collect();
                let add = cbui::RecipeBookAdd { entries, replace: false };
                for p in self.server.players().players.values() {
                    p.conn.send(cbui::RecipeBookAdd::ID, &add);
                }
            }
        }
        true
    }

    /// `Bukkit.removeRecipe` — only this plugin's ids.
    pub fn remove_custom_recipe(&mut self, id: &str) -> bool {
        if !self.owns_recipe(id) {
            return false;
        }
        let had = beichen_menu::recipes::custom_recipes()
            .iter()
            .any(|r| r.id() == id);
        if had {
            let removed_ids = beichen_menu::recipebook::remove_custom_displays(id);
            beichen_menu::recipes::remove_recipe(id);
            self.shared.recipe_ids.lock().expect("recipe ids lock poisoned").retain(|r| r != id);
            if !removed_ids.is_empty() {
                use beichen_player::conn::ConnExt;
                use mc_protocol::packets::play_clientbound_ui as cbui;
                let rm = cbui::RecipeBookRemove { recipes: removed_ids };
                for p in self.server.players().players.values() {
                    p.conn.send(cbui::RecipeBookRemove::ID, &rm);
                }
            }
        }
        had
    }

    /// `Bukkit.clearRecipes`, scoped to this plugin, including the vanilla
    /// ids it hid through `disable_vanilla`.
    pub fn clear_custom_recipes(&mut self) -> u32 {
        let ids = std::mem::take(&mut *self.shared.recipe_ids.lock().expect("recipe ids lock poisoned"));
        release_all_vanilla_owned(self.plugin);
        let mut removed_ids = Vec::new();
        for id in &ids {
            removed_ids.extend(beichen_menu::recipebook::remove_custom_displays(id));
            beichen_menu::recipes::remove_recipe(id);
        }
        if !removed_ids.is_empty() {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_ui as cbui;
            let rm = cbui::RecipeBookRemove { recipes: removed_ids };
            for p in self.server.players().players.values() {
                p.conn.send(cbui::RecipeBookRemove::ID, &rm);
            }
        }
        ids.len() as u32
    }

    /// Whether `id` is (or may become) this plugin's. A plugin may claim a
    /// free id; it may not touch one another plugin claimed — or a
    /// host-compiled one (`CUSTOM_RECIPES` ids registered by the mode code).
    fn owns_recipe(&mut self, id: &str) -> bool {
        if self.shared.recipe_ids.lock().expect("recipe ids lock poisoned").iter().any(|r| r == id) {
            return true;
        }
        // Unclaimed: only allow when no compiled-in recipe already uses it.
        !beichen_menu::recipes::custom_recipes()
            .iter()
            .any(|r| r.id() == id)
    }
}

impl wit::recipes::Host for ServerCtx {
    fn add_shaped(&mut self, recipe: wit::recipes::ShapedRecipe) -> R<bool> {
        let Some(built) = shaped_of(&recipe) else {
            return Ok(false);
        };
        let id = recipe.id.clone();
        let mut api = self.api()?;
        if !api.add_custom_recipe(built) {
            return Ok(false);
        }
        if !api.shared.recipe_ids.lock().expect("recipe ids lock poisoned").iter().any(|r| *r == id) {
            api.shared.recipe_ids.lock().expect("recipe ids lock poisoned").push(id);
        }
        Ok(true)
    }

    fn add_shapeless(&mut self, recipe: wit::recipes::ShapelessRecipe) -> R<bool> {
        let Some(built) = shapeless_of(&recipe) else {
            return Ok(false);
        };
        let id = recipe.id.clone();
        let mut api = self.api()?;
        if !api.add_custom_recipe(built) {
            return Ok(false);
        }
        if !api.shared.recipe_ids.lock().expect("recipe ids lock poisoned").iter().any(|r| *r == id) {
            api.shared.recipe_ids.lock().expect("recipe ids lock poisoned").push(id);
        }
        Ok(true)
    }

    fn remove(&mut self, id: String) -> R<bool> {
        let mut api = self.api()?;
        Ok(api.remove_custom_recipe(&id))
    }

    fn clear(&mut self) -> R<u32> {
        let mut api = self.api()?;
        Ok(api.clear_custom_recipes())
    }

    /// R-NEW-WasmSuiteMisc: `Bukkit.removeRecipe` on a vanilla key
    /// (`DeathLocatorScen`) — the guest has no other way to hide a
    /// vanilla recipe. Captures display ids before hiding so connected clients
    /// immediately receive `RecipeBookRemove` (`P2-16`).
    fn disable_vanilla(&mut self, id: String) -> R<bool> {
        let display_ids: Vec<i32> = beichen_menu::recipebook::displays_for_vanilla_unfiltered(&id)
            .into_iter()
            .map(|d| d.display.id)
            .collect();
        hide_vanilla_owned(&self.plugin, &id);
        if !display_ids.is_empty()
            && let Ok(api) = self.api()
        {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_ui as cbui;
            let pkt = cbui::RecipeBookRemove {
                recipes: display_ids,
            };
            for p in api.server.players().players.values() {
                if api
                    .server
                    .players()
                    .advancements
                    .recipes_of(p.identity.uuid)
                    .is_some_and(|set| set.contains(&id))
                {
                    p.conn.send(cbui::RecipeBookRemove::ID, &pkt);
                }
            }
        }
        Ok(beichen_menu::recipes::is_vanilla_disabled(&id))
    }

    /// R-NEW-WasmSuiteMisc: `Bukkit.addRecipe(original)` restoring a vanilla
    /// key (`DeathLocatorScen`). Re-publishes `RecipeBookAdd` to online clients
    /// that already unlocked `id` (`P2-16`).
    fn enable_vanilla(&mut self, id: String) -> R<bool> {
        let was = beichen_menu::recipes::is_vanilla_disabled(&id);
        let restored = release_vanilla_owned(&self.plugin, &id);
        if restored
            && let Ok(api) = self.api()
        {
            use beichen_player::conn::ConnExt;
            use mc_protocol::packets::play_clientbound_ui as cbui;
            let entries: Vec<cbui::RecipeBookAddEntry> =
                beichen_menu::recipebook::displays_for_recipe(&id)
                    .into_iter()
                    .map(|info| cbui::RecipeBookAddEntry::new(info.display, false, false))
                    .collect();
            if !entries.is_empty() {
                let pkt = cbui::RecipeBookAdd {
                    entries,
                    replace: false,
                };
                for p in api.server.players().players.values() {
                    if api
                        .server
                        .players()
                        .advancements
                        .recipes_of(p.identity.uuid)
                        .is_some_and(|set| set.contains(&id))
                    {
                        p.conn.send(cbui::RecipeBookAdd::ID, &pkt);
                    }
                }
            }
        }
        Ok(was)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `enable_vanilla`/`clear`/trap cleanup restore a vanilla id only after
    /// its last owning guest releases it (`Bukkit.addRecipe` restore path).
    #[test]
    fn vanilla_recipe_hides_are_restored_by_the_last_owner() {
        const A: &str = "audit-owner-a";
        const B: &str = "audit-owner-b";
        const ID: &str = "minecraft:audit_owned_recipe";
        cleanup_plugin_recipes(A, &RecipeIds::default());
        cleanup_plugin_recipes(B, &RecipeIds::default());
        beichen_menu::recipes::enable_vanilla(ID);

        hide_vanilla_owned(A, ID);
        assert!(beichen_menu::recipes::is_vanilla_disabled(ID));
        assert!(release_vanilla_owned(A, ID));
        assert!(!beichen_menu::recipes::is_vanilla_disabled(ID), "single owner restores on clear/enable");

        hide_vanilla_owned(A, ID);
        hide_vanilla_owned(B, ID);
        assert!(!release_vanilla_owned(A, ID), "B still owns it");
        assert!(beichen_menu::recipes::is_vanilla_disabled(ID));
        assert!(release_vanilla_owned(B, ID));
        assert!(!beichen_menu::recipes::is_vanilla_disabled(ID));

        hide_vanilla_owned(A, ID);
        hide_vanilla_owned(B, ID);
        assert!(!release_all_vanilla_owned(A).contains(&ID.to_string()), "B still owns it");
        assert!(beichen_menu::recipes::is_vanilla_disabled(ID), "A clear keeps B's hide");
        cleanup_plugin_recipes(B, &RecipeIds::default());
        assert!(!beichen_menu::recipes::is_vanilla_disabled(ID), "trap cleanup restores the last hide");
    }
}
