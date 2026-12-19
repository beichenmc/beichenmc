//! Advancements on the live server: the per-player store, the save files, the packets, the
//! rewards and the chat announcement. The data and the progress rules are in `mc-advancements`
//! (`advancements**`, `server/PlayerAdvancements`); this module is the
//! `ServerPlayer` side of them.
//!
//! Vanilla anchors (26.2):
//! - `PlayerAdvancements.award` / `revoke` / `flushDirty` / `setSelectedTab`
//!   (`PlayerAdvancements`) — the `mc-advancements` calls wrapped here.
//! - `ServerPlayer.doTick` flushes every tick (`ServerPlayer`).
//! - `AdvancementRewards.grant` (`AdvancementRewards`): experience, loot, recipes, function.
//! - `AdvancementType.createAnnouncement` + `PlayerAdvancements.award`: the chat line,
//!   gated by `show_advancement_messages` and `DisplayInfo.announce_to_chat`.
//! - `ServerGamePacketListenerImpl.handleSeenAdvancements`.
//! - Save: `<world>/players/advancements/<uuid>.json` (`PlayerAdvancements.save`).
//!
//! Layout: [`AdvancementStore`] lives on `Server` and is keyed by player UUID, so the progress of
//! a player who left stays in the file and is reloaded on join.

use crate::host::WorldOps as _;
use std::path::PathBuf;

use mc_advancements::model::DisplayInfo;
use mc_advancements::{
    triggers, AdvancementNode, AdvancementRewards, AdvancementTree, AdvancementUpdate, AwardOutcome, Event,
    InventoryView, PlayerAdvancements, TriggerKind,
};
use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_loot::{ActiveEffect, DamageSourceInfo, EntityEquipment, EntityFlagsState, EntityInfo};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_serverbound::SeenAdvancements;
use mc_protocol::text::{HoverEvent, Text};
use mc_protocol::item::ItemStack;
use mc_protocol::{Identifier, Instant};
use uuid::Uuid;

use beichen_player::conn::ConnExt;

pub use beichen_state::advancements::{AdvancementStore, PlayerState, tree};

fn file_path(server: &beichen_state::ServerState, uuid: Uuid) -> PathBuf {
    beichen_world::playerdata::advancements_path(&server.overworld().world.dir, &uuid)
}

/// `Identifier` from a namespaced string (`minecraft:story/root`).
fn ident(s: &str) -> Identifier {
    match s.split_once(':') {
        Some((ns, path)) => Identifier::new(ns, path),
        None => Identifier::vanilla(s),
    }
}

fn ns_id(id: &Identifier) -> String {
    format!("{}:{}", id.namespace, id.path)
}

fn uuid_of(server: &beichen_state::ServerState, eid: i32) -> Option<Uuid> {
    server.players().players.get(&eid).map(|p| p.identity.uuid)
}

/// `PlayerAdvancements.load`: the save file (missing or unreadable → empty progress), then the recipe book
/// from the player's playerdata. Called when a player joins. `saved` is the file text the login task read
/// (`None`: read it here); `playerdata` is the root the login task read.
pub fn on_join(
    server: &mut beichen_state::ServerState,
    eid: i32,
    saved: Option<std::io::Result<String>>,
    playerdata: &mc_nbt::Compound,
) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    let path = file_path(server, uuid);
    let text = saved.unwrap_or_else(|| beichen_world::fswriter::read_text(&path));
    let advancements = match text {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text)
            .map_err(|e| e.to_string())
            .and_then(|v| PlayerAdvancements::from_save(tree(), &v).map_err(|e| e.to_string()))
        {
            Ok(pa) => pa,
            Err(e) => {
                tracing::warn!("advancements: ignoring unreadable {}: {e}", path.display());
                PlayerAdvancements::new(tree())
            }
        },
        Err(_) => PlayerAdvancements::new(tree()),
    };
    let book = playerdata.get_compound("recipeBook");
    let read_list = |name: &str| -> beichen_state::advancements::RecipeSet {
        let mut out = beichen_state::advancements::RecipeSet::new();
        if let Some(list) = book.and_then(|rb| rb.get_list(name)) {
            for t in &list.0 {
                if let mc_nbt::Tag::String(s) = t {
                    // `ServerRecipeBook.loadUntrusted`'s validator: a recipe
                    // the manager no longer knows is dropped with an error.
                    if beichen_menu::recipebook::table_ref(s).is_some() {
                        out.insert_str(s);
                    } else {
                        tracing::debug!("recipebook: dropping unknown recipe {s} from playerdata");
                    }
                }
            }
        }
        out
    };
    let recipes = read_list("recipes");
    let mut recipe_highlight = beichen_state::advancements::RecipeSet::new();
    for r in read_list("toBeDisplayed").iter() {
        if recipes.contains(r) {
            recipe_highlight.insert_str(r);
        }
    }
    let book_settings = read_book_settings(book);
    let joined_tick = server.core().tick_count;
    server
        .players_mut().advancements
        .players
        .insert(uuid, PlayerState { advancements, recipes, recipe_highlight, book_settings, joined_tick });
}

/// `RecipeBookSettings.MAP_CODEC` (`RecipeBookSettings`): the four
/// `TypeSettings` map codecs, each `isGuiOpen`/`isFilteringCraftable` pairs.
fn read_book_settings(book: Option<&mc_nbt::Compound>) -> mc_protocol::packets::play_clientbound_ui::RecipeBookSettings {
    use mc_protocol::packets::play_clientbound_ui::{RecipeBookSettings, RecipeBookTypeSettings};
    fn pair(book: Option<&mc_nbt::Compound>, open: &str, filtering: &str) -> RecipeBookTypeSettings {
        let get = |name: &str| {
            book.and_then(|rb| rb.get(name))
                .is_some_and(|t| matches!(t, mc_nbt::Tag::Byte(v) if *v != 0))
        };
        RecipeBookTypeSettings { open: get(open), filtering: get(filtering) }
    }
    RecipeBookSettings {
        crafting: pair(book, "isGuiOpen", "isFilteringCraftable"),
        furnace: pair(book, "isFurnaceGuiOpen", "isFurnaceFilteringCraftable"),
        blast_furnace: pair(book, "isBlastingFurnaceGuiOpen", "isBlastingFurnaceFilteringCraftable"),
        smoker: pair(book, "isSmokerGuiOpen", "isSmokerFilteringCraftable"),
    }
}

/// Drop a player's in-memory state after they left (the file was written by `save_player`). The state is removed here
/// and freed on the fs-writer: its drop (the progress map and recipe sets of a whole advancement tree) cost the quit
/// tick about 0.4 ms a player.
pub fn forget(server: &mut beichen_state::ServerState, uuid: Uuid) {
    let state = server.players_mut().advancements.players.remove(&uuid);
    beichen_world::fswriter::submit(move || drop(state));
}

/// `PlayerAdvancements.save` for one online player (called from `save_player_data`).
pub fn save_player(server: &beichen_state::ServerState, eid: i32) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    let Some(st) = server.players().advancements.players.get(&uuid) else { return };
    let value = st.advancements.to_save(tree(), mc_data::DATA_VERSION);
    let path = file_path(server, uuid);
    let text = serde_json::to_string_pretty(&value).expect("json value serializes");
    beichen_world::fswriter::write_text_file(path, text, "advancements");
    beichen_world::playerdata::note_save(&uuid);
}

/// The recipe book as playerdata `recipeBook` (`recipes` = the unlocked ids; `toBeDisplayed` is
/// the subset still flagged as new — `recipe_highlight`, loaded back by `on_join`).
pub fn recipe_book_tag(server: &beichen_state::ServerState, eid: i32) -> Option<mc_nbt::Compound> {
    let uuid = uuid_of(server, eid)?;
    let st = server.players().advancements.players.get(&uuid)?;
    let mut rb = mc_nbt::Compound::new();
    rb.insert(
        "recipes",
        mc_nbt::Tag::List(mc_nbt::List::from_vec(st.recipes.iter().map(|r| mc_nbt::Tag::String(r.to_owned())).collect())),
    );
    rb.insert(
        "toBeDisplayed",
        mc_nbt::Tag::List(mc_nbt::List::from_vec(
            st.recipe_highlight.iter().map(|r| mc_nbt::Tag::String(r.to_owned())).collect(),
        )),
    );
    // `RecipeBookSettings.MAP_CODEC` — the four types' `open`/`filtering`
    // flags (`RecipeBookSettings.TypeSettings.*_MAP_CODEC`). Each flag is an
    // `optionalFieldOf(..., false)`: the codec omits a flag still at its
    // default, so a closed, unfiltered book saves no boolean keys at all
    // (a vanilla-written player file with every flag false has neither
    // `isGuiOpen` nor its seven siblings). Writing explicit `false` bytes
    // was pure extra data — harmless on reload (the reader defaults absent
    // to false) but not vanilla's file shape. Only a true flag is written.
    let s = st.book_settings;
    for (open, filtering, pair) in [
        ("isGuiOpen", "isFilteringCraftable", s.crafting),
        ("isFurnaceGuiOpen", "isFurnaceFilteringCraftable", s.furnace),
        ("isBlastingFurnaceGuiOpen", "isBlastingFurnaceFilteringCraftable", s.blast_furnace),
        ("isSmokerGuiOpen", "isSmokerFilteringCraftable", s.smoker),
    ] {
        if pair.open {
            rb.insert(open, mc_nbt::Tag::Byte(1));
        }
        if pair.filtering {
            rb.insert(filtering, mc_nbt::Tag::Byte(1));
        }
    }
    Some(rb)
}

// ---------------------------------------------------------------------------
// ServerRecipeBook (`ServerRecipeBook`)
// ---------------------------------------------------------------------------

/// `ServerRecipeBook.addRecipes`: unlock every recipe not known
/// yet whose value is not special, flag it for highlight, send the
/// `ClientboundRecipeBookAddPacket` for its displays and raise
/// `recipe_unlocked` per new recipe. Returns how many displays were sent
/// (`advancement recipe` count in `/recipe give`).
pub fn unlock_recipes(server: &mut beichen_state::ServerState, eid: i32, recipe_ids: &[String], notify: bool) -> usize {
    use beichen_player::conn::ConnExt;
    let Some(uuid) = uuid_of(server, eid) else { return 0 };
    let mut entries: Vec<up::RecipeBookAddEntry> = Vec::new();
    let mut fresh: Vec<String> = Vec::new();
    {
        let Some(st) = server.players_mut().advancements.players.get_mut(&uuid) else { return 0 };
        for id in recipe_ids {
            if st.recipes.contains(id) || is_special_recipe(id) {
                continue;
            }
            st.recipes.insert_str(id);
            st.recipe_highlight.insert_str(id);
            fresh.push(id.clone());
            for info in beichen_menu::recipebook::displays_for_recipe(id) {
                entries.push(up::RecipeBookAddEntry::new(info.display, notify, true));
            }
        }
    }
    if entries.is_empty() && fresh.is_empty() {
        return 0;
    }
    let sent = entries.len();
    if !entries.is_empty()
        && let Some(p) = server.players().players.get(&eid)
    {
        p.conn.send(up::RecipeBookAdd::ID, &up::RecipeBookAdd { entries, replace: false });
    }
    for recipe in &fresh {
        trigger(server, eid, &Event::RecipeUnlocked { recipe });
    }
    sent
}

/// `Recipe.isSpecial()` — the `CustomRecipe` subclasses (`CustomRecipe`
/// plus `crafting_special_*`/`crafting_decorated_pot`): they are never added to
/// the book and never sent. `crafting_dye` is not one of them: `DyeRecipe`
/// extends `NormalCraftingRecipe` and is placeable.
pub fn is_special_recipe(id: &str) -> bool {
    beichen_menu::recipebook::recipe_by_id(id).is_some_and(|r| r.is_special())
}

/// `ServerRecipeBook.removeRecipes`: forget the known recipes and
/// send the removed display ids. Returns the displayed count.
pub fn forget_recipes(server: &mut beichen_state::ServerState, eid: i32, recipe_ids: &[String]) -> usize {
    use beichen_player::conn::ConnExt;
    let Some(uuid) = uuid_of(server, eid) else { return 0 };
    let mut removed: Vec<i32> = Vec::new();
    {
        let Some(st) = server.players_mut().advancements.players.get_mut(&uuid) else { return 0 };
        for id in recipe_ids {
            if !st.recipes.remove(id) {
                continue;
            }
            st.recipe_highlight.remove(id);
            for info in beichen_menu::recipebook::displays_for_recipe(id) {
                removed.push(info.display.id);
            }
        }
    }
    let sent = removed.len();
    if !removed.is_empty()
        && let Some(p) = server.players().players.get(&eid)
    {
        p.conn.send(up::RecipeBookRemove::ID, &up::RecipeBookRemove { recipes: removed });
    }
    sent
}

/// `ServerRecipeBook.removeHighlight`, the `RecipeBookSeenRecipe`
/// handler's effect (`ServerGamePacketListenerImpl`).
pub fn remove_highlight(server: &mut beichen_state::ServerState, eid: i32, recipe: &str) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    if let Some(st) = server.players_mut().advancements.players.get_mut(&uuid) {
        st.recipe_highlight.remove(recipe);
    }
}

/// `ServerRecipeBook.sendInitialRecipeBook`: the settings packet,
/// then one `ClientboundRecipeBookAddPacket` with `replace = true` carrying
/// every known display (highlight flag for the still-flagged recipes).
pub fn send_initial_recipe_book(server: &beichen_state::ServerState, eid: i32) {
    use beichen_player::conn::ConnExt;
    let Some(uuid) = uuid_of(server, eid) else { return };
    let Some(st) = server.players().advancements.players.get(&uuid) else { return };
    let Some(p) = server.players().players.get(&eid) else { return };
    p.conn.send(up::SetRecipeBookSettings::ID, &up::SetRecipeBookSettings { book_settings: st.book_settings });
    let mut entries: Vec<up::RecipeBookAddEntry> = Vec::new();
    for id in &st.recipes {
        for info in beichen_menu::recipebook::displays_for_recipe(id) {
            entries.push(up::RecipeBookAddEntry::new(info.display, false, st.recipe_highlight.contains(id)));
        }
    }
    // Include active plugin custom recipes so they appear craftable in the
    // crafting-table recipe book immediately on join (even before any explicit
    // `/recipe give` or advancement unlock).
    for recipe in beichen_menu::recipes::custom_recipes() {
        if recipe.is_special() || st.recipes.contains(recipe.id()) {
            continue;
        }
        for info in beichen_menu::recipebook::custom_displays(recipe.id()) {
            entries.push(up::RecipeBookAddEntry::new(info.display, false, false));
        }
    }
    p.conn.send(up::RecipeBookAdd::ID, &up::RecipeBookAdd { entries, replace: true });
}

/// `ServerRecipeBook.setBookSetting` (`RecipeBook`): the
/// `RecipeBookChangeSettings` handler.
pub fn set_book_setting(
    server: &mut beichen_state::ServerState,
    eid: i32,
    book_type: i32,
    open: bool,
    filtering: bool,
) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    let Some(settings) = server.players_mut().advancements.book_settings_mut(uuid) else { return };
    // `RecipeBookType` ordinals (`RecipeBookType`): 0 CRAFTING,
    // 1 FURNACE, 2 BLAST_FURNACE, 3 SMOKER.
    let target = match book_type {
        0 => &mut settings.crafting,
        1 => &mut settings.furnace,
        2 => &mut settings.blast_furnace,
        3 => &mut settings.smoker,
        _ => return,
    };
    target.open = open;
    target.filtering = filtering;
}

/// `PlayerAdvancements.award(holder, criterion)` for the player in `eid`, plus everything the
/// server does on a new completion: rewards, the chat line, the advancement event.
pub fn award(server: &mut beichen_state::ServerState, eid: i32, id: &str, criterion: &str) -> AwardOutcome {
    let none = AwardOutcome { granted: false, completed: false };
    let Some(uuid) = uuid_of(server, eid) else { return none };
    let tree = tree();
    let Some(idx) = tree.index_of(id) else { return none };
    let now = now_ms();
    let st = server.players_mut().advancements.state_mut(uuid);
    let out = st.advancements.award(tree, idx, criterion, now);
    if out.completed {
        complete(server, eid, idx);
    }
    out
}

/// `PlayerAdvancements.revoke(holder, criterion)` for the player in `eid`.
pub fn revoke(server: &mut beichen_state::ServerState, eid: i32, id: &str, criterion: &str) -> bool {
    let Some(uuid) = uuid_of(server, eid) else { return false };
    let tree = tree();
    let Some(idx) = tree.index_of(id) else { return false };
    server.players_mut().advancements.state_mut(uuid).advancements.revoke(tree, idx, criterion)
}

/// `AdvancementCommands.Action` (`AdvancementCommands`): what `/advancement grant|revoke` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Grant,
    Revoke,
}

impl Action {
    /// `commands.advancement.<action>`: the prefix of the command's replies (`Action.getKey`).
    pub fn key(self) -> &'static str {
        match self {
            Action::Grant => "commands.advancement.grant",
            Action::Revoke => "commands.advancement.revoke",
        }
    }
}

/// `AdvancementCommands.getAdvancements`: the target, its ancestors nearest first when
/// `parents`, and its descendants depth first when `children`.
pub fn command_targets(idx: usize, parents: bool, children: bool) -> Vec<usize> {
    let tree = tree();
    let mut out = Vec::new();
    if parents {
        let mut up = tree.node(idx).parent;
        while let Some(p) = up {
            out.push(p);
            up = tree.node(p).parent;
        }
    }
    out.push(idx);
    if children {
        push_descendants(tree, idx, &mut out);
    }
    out
}

fn push_descendants(tree: &AdvancementTree, idx: usize, out: &mut Vec<usize>) {
    for &child in &tree.node(idx).children {
        out.push(child);
        push_descendants(tree, child, out);
    }
}

/// `ServerAdvancementManager.getAllAdvancements`: every advancement of the tree.
pub fn all_advancements() -> Vec<usize> {
    (0..tree().len()).collect()
}

/// `Advancement.name(holder)`: the decorated `[title]`, or the id when the advancement has no display.
pub fn advancement_name(idx: usize) -> Text {
    let node = tree().node(idx);
    match node.advancement.display.as_ref() {
        Some(d) => name_component(d),
        None => Text::literal(node.id.clone()),
    }
}

/// Send the pending advancement changes now (`PlayerAdvancements.flushDirty(player, show)`).
fn flush_now(server: &mut beichen_state::ServerState, eid: i32, show: bool) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    let update = server.players_mut().advancements.players.get_mut(&uuid).and_then(|st| st.advancements.flush_dirty(tree(), show));
    if let Some(u) = update {
        send_update(server, eid, &u);
    }
}

/// `AdvancementCommands.Action.perform(player, advancements, showAdvancements)`: applies
/// `action` to each advancement and returns how many changed. Without `show` the change goes out as a
/// silent update, flushed before and after (`flushDirty(player, true)`, then `flushDirty(player, false)`).
pub fn perform_action(server: &mut beichen_state::ServerState, eid: i32, action: Action, ids: &[usize], show: bool) -> usize {
    if !show {
        flush_now(server, eid, true);
    }
    let mut count = 0;
    for &idx in ids {
        if perform_one(server, eid, action, idx) {
            count += 1;
        }
    }
    if !show {
        flush_now(server, eid, false);
    }
    count
}

/// `Action.perform(player, advancement)` (`AdvancementCommands`): grant every remaining
/// criterion of an advancement that is not done, or revoke every completed one. `false` when there is
/// nothing to change.
fn perform_one(server: &mut beichen_state::ServerState, eid: i32, action: Action, idx: usize) -> bool {
    let Some(uuid) = uuid_of(server, eid) else { return false };
    let tree = tree();
    let node = tree.node(idx);
    let names = {
        let progress = server.players_mut().advancements.state_mut(uuid).advancements.get_or_start(tree, idx);
        match action {
            Action::Grant if progress.is_done(&node.advancement.requirements) => return false,
            Action::Grant => progress.remaining(),
            Action::Revoke if !progress.has_progress() => return false,
            Action::Revoke => progress.completed(),
        }
    };
    for name in names {
        match action {
            Action::Grant => {
                award(server, eid, &node.id, &name);
            }
            Action::Revoke => {
                revoke(server, eid, &node.id, &name);
            }
        }
    }
    true
}

/// `Action.performCriterion` (`AdvancementCommands`): grant or revoke one criterion.
/// `true` when it changed.
pub fn perform_criterion_action(server: &mut beichen_state::ServerState, eid: i32, action: Action, idx: usize, criterion: &str) -> bool {
    let id = tree().node(idx).id.clone();
    match action {
        Action::Grant => award(server, eid, &id, criterion).granted,
        Action::Revoke => revoke(server, eid, &id, criterion),
    }
}

/// `ServerRecipeBook.contains` (`ServerRecipeBook`): whether the player's
/// recipe book has `recipe` unlocked (namespaced id).
pub fn knows_recipe(server: &beichen_state::ServerState, eid: i32, recipe: &str) -> bool {
    uuid_of(server, eid)
        .and_then(|u| server.players().advancements.players.get(&u))
        .is_some_and(|st| st.recipes.contains(recipe))
}

/// Mutable access to a player's advancement state (for the command and trigger layers).
pub fn state_of(server: &beichen_state::ServerState, eid: i32) -> Option<&PlayerAdvancements> {
    let uuid = uuid_of(server, eid)?;
    server.players().advancements.players.get(&uuid).map(|s| &s.advancements)
}

/// `PlayerAdvancements.award` completion edge: rewards then announcement
/// (`PlayerAdvancements`).
fn complete(server: &mut beichen_state::ServerState, eid: i32, idx: usize) {
    let tree = tree();
    let node = tree.node(idx);
    let id = node.id.clone();
    let rewards = node.advancement.rewards.clone();
    grant_rewards(server, eid, &rewards);
    // `PlayerAdvancementDoneEvent` is for real advancements; recipe unlocks are filtered out
    // (`event.getAdvancement().getKey().getKey().startsWith("recipes/")`).
    // The guest can publish the name used by the announcement below (R132),
    // like `AdvancementListener` sets the message before delivery.
    if !id.starts_with("minecraft:recipes/") && server.listens(beichen_state::hooks::EventKind::Advancement) {
        let mut g = server.take_game_slot();
        if let Some(m) = g.as_mut() {
            m.on_advancement(server.as_host_ops_mut(), eid, &id);
        }
        let _ = server.swap_game_slot(g);
    }
    if let Some(display) = node.advancement.display.as_ref()
        && display.announce_to_chat
        && beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::SHOW_ADVANCEMENT_MESSAGES)
    {
        announce(server, eid, display);
    }
}

/// `AdvancementType.createAnnouncement`: `chat.type.advancement.<frame>` with the player's name and
/// the advancement's `[title]` (hover: title and description).
fn announce(server: &beichen_state::ServerState, eid: i32, display: &DisplayInfo) {
    let Some(p) = server.players().players.get(&eid) else { return };
    // The name the mode shows instead of the profile name (Teams Reveal's
    // `<obf>` scramble, `AdvancementListener`); `None` = vanilla.
    let name = server.advancement_name(eid).unwrap_or_else(|| {
        mc_rules::combat_tracker::format_name_for_team(
            server
                .players()
                .scoreboard
                .team_of(&p.identity.name)
                .map(|(_, t)| t.name_style())
                .as_ref(),
            Text::literal(p.identity.name.clone()),
        )
    });
    let line = Text::translatable_with(
        format!("chat.type.advancement.{}", frame_name(display)),
        vec![name, name_component(display)],
    );
    // SuperVanish's HideAdvancementMessages and spectators deliver the line only to that player
    // so popups still work without spamming alive/spectating chat.
    if p.hidden_by_default || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        use mc_protocol::packets::play_clientbound_ui::SystemChat;
        p.conn.send(SystemChat::ID, &SystemChat { content: line, overlay: false });
        return;
    }
    // `AdvancementType.createAnnouncement` reaches the command's source too: the oracle records a
    // `/give` or `/item replace` advancement among the command's messages.
    server.record_command_feedback(&line);
    server.broadcast_system_chat(line);
}

fn frame_name(d: &DisplayInfo) -> &'static str {
    use mc_advancements::AdvancementType::*;
    match d.frame {
        Task => "task",
        Challenge => "challenge",
        Goal => "goal",
    }
}

/// `AdvancementType.getChatColor` (TASK and GOAL green, CHALLENGE dark purple).
fn frame_color(d: &DisplayInfo) -> &'static str {
    match d.frame {
        mc_advancements::AdvancementType::Challenge => "dark_purple",
        _ => "green",
    }
}

/// `Advancement.decorateName`: `[title]`, coloured by frame, hover = title + "\n" + description.
fn name_component(d: &DisplayInfo) -> Text {
    let color = frame_color(d);
    let tooltip = Text::translatable(d.title.clone())
        .named(color)
        .then(Text::literal("\n"))
        .then(Text::translatable(d.description.clone()));
    let title = Text::translatable(d.title.clone()).hover(HoverEvent::ShowText(Box::new(tooltip)));
    Text::literal("[").then(title).then(Text::literal("]")).named(color)
}

/// `AdvancementRewards.grant`.
fn grant_rewards(server: &mut beichen_state::ServerState, eid: i32, rewards: &AdvancementRewards) {
    if rewards.experience > 0
        && let Some(p) = server.players_mut().players.get_mut(&eid)
    {
        beichen_combat::health::give_experience_points(p, rewards.experience);
        p.sync_xp();
    }
    for table in &rewards.loot {
        grant_loot(server, eid, table);
    }
    if !rewards.recipes.is_empty() {
        award_recipes(server, eid, &rewards.recipes);
    }
    if let Some(function) = &rewards.function {
        if let Ok(id) = function.parse::<mc_protocol::Identifier>() {
            let level = server.entity_level(eid);
            if let Some(p) = server.players().players.get(&eid) {
                let pos = (p.pos.x, p.pos.y, p.pos.z);
                let rot = (p.y_rot, p.x_rot);
                beichen_combat::host::CombatOps::run_function_as_entity(
                    server, &id, eid, pos, rot, level,
                );
            }
        } else {
            tracing::warn!("advancement function reward {function}: invalid identifier");
        }
    }
}

/// `LootTable.getRandomItems` with `ADVANCEMENT_REWARD` (`this_entity` + `origin`), each stack
/// given to the player the way `/give` hands items over.
fn grant_loot(server: &mut beichen_state::ServerState, eid: i32, table: &str) {
    let tables = server.core().loot_tables.clone();
    let Some(table_def) = tables.get(table) else {
        tracing::warn!("advancement loot reward {table}: table not found");
        return;
    };
    let Some(info) = server.player_entity_info(eid) else { return };
    let Some(p) = server.players().players.get(&eid) else { return };
    let origin = [p.pos.x, p.pos.y, p.pos.z];
    let level = server.entity_level(eid);
    let sequence = tables.named_random_sequence(table);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        this_entity: Some(&info),
        origin: Some(origin),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let stacks = mc_loot::eval_table_with_tables_and_enchantments(
        table_def,
        &ctx,
        Some(&tables),
        &server.core().enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    for s in stacks {
        if let Err(e) = server.give_item_stack(eid, s.item.name(), s.count, s.patch) {
            tracing::warn!("advancement loot reward {table}: {e}");
        }
    }
}

/// `ServerPlayer.awardRecipesByKey` → `ServerRecipeBook.addRecipes`: unlock every recipe not known
/// yet, and raise `recipe_unlocked` for each new one (`ServerRecipeBook`).
pub fn award_recipes(server: &mut beichen_state::ServerState, eid: i32, recipes: &[String]) {
    unlock_recipes(server, eid, recipes, true);
}

/// Static `BlockState.0 -> bool` LUT of block states that can satisfy at least one
/// `minecraft:enter_block` criterion in the vanilla advancement tree (~28 KiB L1-resident).
static ENTER_BLOCK_STATE_LUT: std::sync::LazyLock<Box<[bool]>> = std::sync::LazyLock::new(|| {
    let t = tree();
    let mut preds: Vec<Option<&mc_loot::BlockPredicate>> = Vec::new();
    for i in 0..t.len() {
        for (_, inst) in &t.node(i).triggers {
            if let triggers::Conditions::EnterBlock { block, .. } = &inst.conditions {
                preds.push(block.as_ref());
            }
        }
    }
    let count = mc_data::block::state_count();
    let mut table = vec![false; count];
    if preds.iter().any(Option::is_none) {
        table.fill(true);
    } else if !preds.is_empty() {
        for id in 0..count {
            let state = mc_data::block::BlockState(id as u16);
            if preds.iter().any(|p| p.is_some_and(|bp| mc_loot::block_predicate_matches(bp, state))) {
                table[id] = true;
            }
        }
    }
    table.into_boxed_slice()
});

/// `CriteriaTriggers.*.trigger` for the player in `eid`: every open criterion of the event's kind
/// whose trigger accepts the event is awarded (`SimpleCriterionTrigger.trigger`). With no open
/// criterion of that kind the call returns before any predicate or player state is read.
pub fn trigger(server: &mut beichen_state::ServerState, eid: i32, event: &Event<'_>) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    let kind = event.kind();
    let tree = tree();
    let hits = {
        let Some(st) = server.players().advancements.players.get(&uuid) else { return };
        if st.advancements.listener_count(kind) == 0 {
            return;
        }
        let Some(p) = server.players().players.get(&eid) else { return };
        let origin = [p.pos.x, p.pos.y, p.pos.z];
        let level = p.level;
        let vehicle = p.vehicle.and_then(|v| {
            let e = server.entity_of(v)?;
            let (_, h) = e.kind.dims();
            Some(EntityInfo {
                type_name: Some(e.kind.type_name()),
                is_living: matches!(&e.data, beichen_player::entity::store::EntData::Mob(_)),
                flags: EntityFlagsState {
                    is_baby: matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.variant.is_baby()),
                    ..Default::default()
                },
                pos: Some([e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z]),
                ..Default::default()
            })
        });
        let slot_ref = |i: usize| p.inventory.slots[i].0.as_ref();
        let mut info = EntityInfo {
            type_name: Some("minecraft:player"),
            is_living: true,
            flags: EntityFlagsState {
                is_on_ground: p.on_ground,
                is_on_fire: p.fire_ticks > 0,
                is_sneaking: p.is_sneaking(),
                is_sprinting: p.is_sprinting(),
                ..Default::default()
            },
            equipment: EntityEquipment::of(
                slot_ref(5),
                slot_ref(6),
                slot_ref(7),
                slot_ref(8),
                None,
                slot_ref(36 + p.inventory.selected as usize),
                slot_ref(45),
                None,
            ),
            pos: Some(origin),
            dimension: dimension_name(&server.level(level).dimension),
            xp_level: p.xp_level,
            spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
            ..Default::default()
        };
        if let Some(v) = &vehicle {
            info.vehicle = Some(v);
        }
        // Single-entry memoization collapses 50+ identical `(x, y, z)` biome/block
        // queries inside `Event::Location` (e.g. Adventuring Time) into 1 lookup.
        let cached_block: std::cell::Cell<Option<((i32, i32, i32), mc_data::block::BlockState)>> =
            std::cell::Cell::new(None);
        let block_at = |x: i32, y: i32, z: i32| {
            let key = (x, y, z);
            if let Some((k, s)) = cached_block.get()
                && k == key
            {
                return Some(s);
            }
            let s = server.get_block(level, BlockPos::new(x, y, z));
            cached_block.set(Some((key, s)));
            Some(s)
        };
        let cached_biome: std::cell::Cell<Option<((i32, i32, i32), Option<u16>)>> =
            std::cell::Cell::new(None);
        let biome_at = |x: i32, y: i32, z: i32| {
            let key = (x, y, z);
            if let Some((k, b)) = cached_biome.get()
                && k == key
            {
                return b;
            }
            let b = server.level(level).world.biome_at(BlockPos::new(x, y, z));
            cached_biome.set(Some((key, b)));
            b
        };
        let structures_at = |x: i32, y: i32, z: i32, wanted: &dyn Fn(&str) -> bool| {
            server
                .level(level)
                .world
                .generator
                .as_ref()
                .is_some_and(|g| g.structure_piece_at(BlockPos::new(x, y, z), wanted))
        };
        let scope = triggers::TriggerScope {
            origin,
            block_at: &block_at,
            biome_at: &biome_at,
            structures_at: &structures_at,
        };
        // `PlayerPredicate.looking_at` (`PlayerPredicate`): the
        // view ray is only cast when a criterion's predicate asks for it.
        let looking = || looking_at_entity(server, eid);
        info.looking_at = Some(&looking);
        let mut rng = server.game_rng();
        let accepts = |inst: &mc_advancements::TriggerInstance| {
            triggers::matches(&inst.conditions, &info, event, &scope, &mut rng)
        };
        match event {
            Event::RecipeUnlocked { recipe } => st.advancements.matching_recipe(tree, recipe, accepts),
            _ => st.advancements.matching(tree, kind, accepts),
        }
    };
    for (idx, criterion) in hits {
        award(server, eid, &tree.node(idx).id, criterion);
    }
}

/// `PlayerPredicate.LOOKING_AT_RANGE` (`PlayerPredicate`).
const LOOKING_AT_RANGE: f64 = 100.0;

/// `PlayerPredicate.matches`'s `looking_at` half (`PlayerPredicate`): the entity
/// `ProjectileUtil.getEntityHitResult` picks along the 100-block view ray, then
/// `player.hasLineOfSight(target)` (`LivingEntity`). `None` = the ray hit no
/// entity, or the target is not in line of sight (the predicate fails).
fn looking_at_entity(server: &beichen_state::ServerState, eid: i32) -> Option<EntityInfo<'static>> {
    use mc_physics::AabbExt as _;
    let p = server.players().players.get(&eid)?;
    let level = server.player_level(eid);
    // `Entity.getEyePosition()` + `getViewVector(1.0F)`; `calculate_view_vector` is the same
    // trig as `Entity.calculateViewVector` (`Entity`).
    let from = p.eye_pos();
    let view = beichen_state::entity_util::view_vector(p.x_rot, p.y_rot);
    let to = Vec3::new(
        from.x + view.x * LOOKING_AT_RANGE,
        from.y + view.y * LOOKING_AT_RANGE,
        from.z + view.z * LOOKING_AT_RANGE,
    );
    // `new AABB(from, to).inflate(1.0)`: the search area the candidates must touch.
    let search = Aabb::new(from.x.min(to.x), from.y.min(to.y), from.z.min(to.z), from.x.max(to.x), from.y.max(to.y), from.z.max(to.z))
        .inflated_uniform(1.0);
    // `getEntityHitResult`: the nearest clip of a candidate's box wins (strict `<`, so the first
    // candidate at a tied distance keeps it).
    let mut nearest: Option<(f64, i32)> = None;
    let mut consider = |candidate: i32, bb: Aabb| {
        let Some((hit, _)) = bb.clip(from, to) else { return };
        let dd = (hit.x - from.x).powi(2) + (hit.y - from.y).powi(2) + (hit.z - from.z).powi(2);
        if nearest.is_none_or(|(n, _)| dd < n) {
            nearest = Some((dd, candidate));
        }
    };
    {
        let lvl = server.level(level);
        for e in lvl.entities.iter() {
            if e.removed || e.eid == eid {
                continue;
            }
            let bb = crate::vehicle::entity_aabb_of(e.kind, e.pos);
            if bb.intersects(&search) {
                consider(e.eid, bb);
            }
        }
    }
    for other in server.players().players.values() {
        if other.eid == eid || other.level != level || other.gamemode == beichen_player::GAMEMODE_SPECTATOR {
            continue;
        }
        let bb = beichen_combat::health::player_hitbox(other.pos);
        if bb.intersects(&search) {
            consider(other.eid, bb);
        }
    }
    let (_, target) = nearest?;
    // `hasLineOfSight(target)`: `target.level() == level`, eye to eye within 128 blocks, then a
    // collider block clip that must miss.
    let target_eye = match server.players().players.get(&target) {
        Some(t) => t.eye_pos(),
        None => {
            let e = server.entity_of(target)?;
            let (_, h) = e.kind.dims();
            let center_base = e.pos.y - f64::from(h) / 2.0;
            Vec3::new(e.pos.x, center_base + f64::from(h) * 0.85, e.pos.z)
        }
    };
    let eye_to = Vec3::new(target_eye.x, target_eye.y, target_eye.z);
    if (eye_to.x - from.x).powi(2) + (eye_to.y - from.y).powi(2) + (eye_to.z - from.z).powi(2) > 128.0 * 128.0 {
        return None;
    }
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
    if mc_physics::clip_blocks(from, eye_to, &getter, mc_physics::ShapeMode::Collider, mc_physics::FluidMode::None).is_some() {
        return None;
    }
    any_entity_info(server, target)
}

/// The player as a trigger subject: owned copies of what the predicates read, so an event can
/// borrow it while the server is mutated.
pub struct PlayerSubject {
    pos: [f64; 3],
    dimension: Option<&'static str>,
    xp_level: i32,
    spectator: bool,
    on_ground: bool,
    sneaking: bool,
    sprinting: bool,
    on_fire: bool,
    /// head, chest, legs, feet, mainhand, offhand (`EntityEquipment` order without body/saddle).
    equipment: [Option<ItemStack>; 6],
    /// `Entity.getVehicle()` — the entity the player rides, captured as the owned fields the
    /// `vehicle` predicate reads.
    vehicle: Option<VehicleSubject>,
}

/// `Entity.getVehicle()` as trigger-subject data: the type, feet position and baby flag.
pub struct VehicleSubject {
    type_name: &'static str,
    pos: [f64; 3],
    baby: bool,
    is_living: bool,
}

impl PlayerSubject {
    /// `EntityPredicate.createContext(player, player)` inputs for `eid`.
    pub fn capture(server: &beichen_state::ServerState, eid: i32) -> Option<Self> {
        let p = server.players().players.get(&eid)?;
        let slot = |i: usize| p.inventory.slots[i].0.clone();
        Some(PlayerSubject {
            pos: [p.pos.x, p.pos.y, p.pos.z],
            dimension: dimension_name(&server.level(p.level).dimension),
            xp_level: p.xp_level,
            spectator: p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
            on_ground: p.on_ground,
            sneaking: p.is_sneaking(),
            sprinting: p.is_sprinting(),
            on_fire: p.fire_ticks > 0,
            equipment: [
                slot(5),
                slot(6),
                slot(7),
                slot(8),
                slot(36 + p.inventory.selected as usize),
                slot(45),
            ],
            vehicle: p.vehicle.and_then(|v| {
                let e = server.entity_of(v)?;
                let (_, h) = e.kind.dims();
                Some(VehicleSubject {
                    type_name: e.kind.type_name(),
                    pos: [e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z],
                    baby: matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.variant.is_baby()),
                    is_living: matches!(&e.data, beichen_player::entity::store::EntData::Mob(_)),
                })
            }),
        })
    }

    /// The riding entity's `EntityInfo` (`EntityPredicate`'s `vehicle` key).
    pub fn vehicle_info(&self) -> Option<EntityInfo<'static>> {
        let v = self.vehicle.as_ref()?;
        Some(EntityInfo {
            type_name: Some(v.type_name),
            is_living: v.is_living,
            flags: EntityFlagsState { is_baby: v.baby, ..Default::default() },
            pos: Some(v.pos),
            ..Default::default()
        })
    }

    /// The `EntityInfo` view the loot predicates read. Flags the port does not track (swimming,
    /// in water, flying, fall flying, baby) read as false.
    pub fn info(&self) -> EntityInfo<'_> {
        let e = &self.equipment;
        EntityInfo {
            type_name: Some("minecraft:player"),
            is_living: true,
            flags: EntityFlagsState {
                is_on_ground: self.on_ground,
                is_on_fire: self.on_fire,
                is_sneaking: self.sneaking,
                is_sprinting: self.sprinting,
                ..Default::default()
            },
            equipment: EntityEquipment::of(
                e[0].as_ref(),
                e[1].as_ref(),
                e[2].as_ref(),
                e[3].as_ref(),
                None,
                e[4].as_ref(),
                e[5].as_ref(),
                None,
            ),
            pos: Some(self.pos),
            dimension: self.dimension,
            xp_level: self.xp_level,
            spectator: self.spectator,
            ..Default::default()
        }
    }
}

/// `Level.dimension()` registry key of the three vanilla dimensions (`minecraft:overworld`, …).
pub fn dimension_name(id: &Identifier) -> Option<&'static str> {
    match (id.namespace.as_str(), id.path.as_str()) {
        ("minecraft", "overworld") => Some("minecraft:overworld"),
        ("minecraft", "the_nether") => Some("minecraft:the_nether"),
        ("minecraft", "the_end") => Some("minecraft:the_end"),
        _ => None,
    }
}

/// `ServerPlayer.triggerDimensionChangeTriggers` → `CHANGED_DIMENSION`.
pub fn dimension_changed(server: &mut beichen_state::ServerState, eid: i32, from: &Identifier, to: &Identifier) {
    let from = format!("{}:{}", from.namespace, from.path);
    let to = format!("{}:{}", to.namespace, to.path);
    trigger(server, eid, &Event::ChangedDimension { from: &from, to: &to });
}

/// `CriteriaTriggers.PLAYER_KILLED_ENTITY` (subject = killer, `other` = victim) or
/// `ENTITY_KILLED_PLAYER` (subject = victim, `other` = killer).
pub fn killed(server: &mut beichen_state::ServerState, subject: i32, kind: TriggerKind, other: &EntityInfo<'_>, damage: &DamageSourceInfo<'_>) {
    trigger(server, subject, &Event::Killed { kind, other, damage });
}

/// `Consumable.onConsume` → `CONSUME_ITEM` with the consumed stack.
pub fn consumed(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    trigger(server, eid, &Event::ConsumeItem { stack });
}

/// `UsedEnderEyeTrigger` (`USED_ENDER_EYE`, `EnderEyeItem`): the squared horizontal
/// distance from the player to the located feature (`UsedEnderEyeTrigger`).
pub fn used_ender_eye(server: &mut beichen_state::ServerState, eid: i32, sqr_distance: f64) {
    trigger(server, eid, &Event::UsedEnderEye { sqr_distance });
}

/// `ShotCrossbowTrigger` (`SHOT_CROSSBOW`, `CrossbowItem`): the crossbow that fired.
pub fn shot_crossbow(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    trigger(server, eid, &Event::ShotCrossbow { stack });
}

/// `SpearMobsTrigger.trigger` (`SpearMobsTrigger`), raised by
/// `KineticWeapon.damageEntities` after a landed charge (`KineticWeapon`).
pub fn spear_mobs(server: &mut beichen_state::ServerState, eid: i32, count: i32) {
    trigger(server, eid, &Event::SpearMobs { count });
}

/// `TameAnimalTrigger` (`TAME_ANIMAL`, `TamableAnimal`): the animal the player just tamed.
pub fn tamed(server: &mut beichen_state::ServerState, eid: i32, animal: i32) {
    let Some(info) = server.mob_entity_info( animal) else { return };
    trigger(server, eid, &Event::TameAnimal { entity: &info });
}

/// `VillagerTrade` (`TRADE`, `AbstractVillager`): the trader and the taken offer's result.
pub fn villager_traded(server: &mut beichen_state::ServerState, eid: i32, villager: i32, result: &ItemStack) {
    let Some(info) = server.mob_entity_info( villager) else { return };
    trigger(server, eid, &Event::VillagerTrade { villager: &info, result });
}

/// `ServerPlayer.triggerRecipeCrafted` (`ServerPlayer`) → `RECIPE_CRAFTED` with the
/// recipe id and the used ingredient stacks (`RecipeCraftingHolder.awardUsedRecipes`
/// `RecipeCraftingHolder`, from `ResultSlot.checkTakeAchievements`
/// `ResultSlot` and `SmithingMenu.onTake` `SmithingMenu`).
pub fn recipe_crafted(server: &mut beichen_state::ServerState, eid: i32, recipe: &str, ingredients: &[ItemStack]) {
    trigger(server, eid, &Event::RecipeCrafted { recipe, ingredients });
}

/// `ServerPlayer.onInsideBlock` (`ServerPlayer`) → `ENTER_BLOCK` for each cell of the
/// player's box. The caller passes the cells its inside-block scan visited (`feet`, `head` — the
/// port's approximation of `Entity.checkInsideBlocks`, `Entity`). Air cells are
/// skipped (`Entity.checkInsideBlocks`: `if (state.isAir()) return;`) and the listener count is
/// checked before the block is read, so a player with no open `enter_block` criterion (the common
/// case) costs one map lookup per tick.
pub fn entered_block_cells(server: &mut beichen_state::ServerState, eid: i32, cells: &[BlockPos]) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    if server.players().advancements.players.get(&uuid).is_none_or(|st| st.advancements.listener_count(TriggerKind::EnterBlock) == 0) {
        return;
    }
    let level = server.player_level(eid);
    let lut = &*ENTER_BLOCK_STATE_LUT;
    for &pos in cells {
        let state = server.get_block(level, pos);
        if state.is_air() || !lut.get(state.0 as usize).copied().unwrap_or(false) {
            continue;
        }
        trigger(server, eid, &Event::EnterBlock { state });
    }
}

/// `Animal.finalizeSpawnChildFromBreeding` (`Animal`): the breeding cause gets
/// `BRED_ANIMALS(cause, this, partner, offspring)`.
pub fn bred_animals(
    server: &mut beichen_state::ServerState,
    eid: i32,
    parent: &EntityInfo<'_>,
    partner: &EntityInfo<'_>,
    child: Option<&EntityInfo<'_>>,
) {
    trigger(server, eid, &Event::BredAnimals { parent, partner, child });
}

/// `ServerPlayer.onEffectAdded`/`onEffectUpdated`/`onEffectsRemoved`
/// (`ServerPlayer`) → `EFFECTS_CHANGED` with the player's active effects. The
/// `source` predicate is `null` here: the port's `apply_effect` has no causing entity. Listener
/// count first: a player with no open criterion costs one map lookup per effect change.
pub fn effects_changed(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    if server.players().advancements.players.get(&uuid).is_none_or(|st| st.advancements.listener_count(TriggerKind::EffectsChanged) == 0) {
        return;
    }
    let mut active: Vec<(String, ActiveEffect)> = Vec::new();
    if let Some(p) = server.players().players.get(&eid) {
        for (id, inst) in &p.effects {
            if let Some(name) = mc_data::registry::entry_name("minecraft:mob_effect", *id as i32) {
                active.push((
                    name.to_owned(),
                    ActiveEffect {
                        amplifier: inst.amplifier,
                        duration: inst.duration,
                        ambient: inst.ambient,
                        visible: inst.visible,
                    },
                ));
            }
        }
    }
    trigger(server, eid, &Event::EffectsChanged { effects: &active, source: None });
}

/// `ItemUsedOnLocationTrigger.trigger` for `PLACED_BLOCK` (`kind` = `PlacedBlock`) and
/// `ITEM_USED_ON_BLOCK` (`kind` = `ItemUsedOnBlock`). The block at `pos` is read at the call, as
/// vanilla's `level.getBlockState(pos)` is, so each caller invokes this where the vanilla call
/// site does (before or after the block changes).
pub fn used_on_block(server: &mut beichen_state::ServerState, eid: i32, kind: TriggerKind, pos: BlockPos, tool: &ItemStack) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    // The O(1) fast path: no open criterion of this kind, so the block is never read.
    if server.players().advancements.players.get(&uuid).is_none_or(|st| st.advancements.listener_count(kind) == 0) {
        return;
    }
    let level = server.player_level(eid);
    let state = server.get_block(level, pos);
    trigger(server, eid, &Event::UsedOnLocation { kind, origin: [pos.x, pos.y, pos.z], state, tool });
}

/// `FilledBucketTrigger` (`FILLED_BUCKET`): the player took `bucket` from the world
/// (`BucketItem`, `Bucketable`).
pub fn filled_bucket(server: &mut beichen_state::ServerState, eid: i32, bucket: &ItemStack) {
    trigger(server, eid, &Event::FilledBucket { stack: bucket });
}

/// `EntityInfo` of any store entity: players, mobs, lightning bolts and item
/// entities. Predicates that read equipment/effects are only populated for the
/// shapes the advancement triggers need (type, position, flags).
pub fn any_entity_info(server: &beichen_state::ServerState, eid: i32) -> Option<EntityInfo<'static>> {
    if server.players().players.contains_key(&eid) {
        return server.player_entity_info( eid);
    }
    let e = server.entity_of(eid)?;
    match &e.data {
        beichen_player::entity::store::EntData::Mob(_) => server.mob_entity_info( eid),
        beichen_player::entity::store::EntData::Lightning { blocks_set_on_fire, .. } => Some(EntityInfo {
            type_name: Some("minecraft:lightning_bolt"),
            pos: Some([e.pos.x, e.pos.y, e.pos.z]),
            lightning_fire: Some(*blocks_set_on_fire as i32),
            ..Default::default()
        }),
        beichen_player::entity::store::EntData::Item { stack, .. } => Some(EntityInfo {
            type_name: Some("minecraft:item"),
            pos: Some([e.pos.x, e.pos.y, e.pos.z]),
            // The hooked item stack a `fishing_rod_hooked` item predicate reads
            // is passed separately; the view stays stack-less here.
            components: {
                let _ = stack;
                None
            },
            ..Default::default()
        }),
        // Arrows as a direct entity (`player_hurt_entity`'s `damage.type.direct_entity`
        // over `#minecraft:arrows`, `adventure/shoot_arrow`).
        beichen_player::entity::store::EntData::Arrow { .. } => Some(EntityInfo {
            type_name: Some(e.kind.type_name()),
            pos: Some([e.pos.x, e.pos.y, e.pos.z]),
            ..Default::default()
        }),
        // Throwables and explosion sources — `fall_after_explosion`'s `cause` is a wind charge
        // (`FallAfterExplosionTrigger`), and a blast's direct source is primed/minecart TNT or a
        // fireball (`ServerPlayer.onExplosionHit`, `ServerPlayer`).
        beichen_player::entity::store::EntData::Throwable { .. }
        | beichen_player::entity::store::EntData::Tnt { .. }
        | beichen_player::entity::store::EntData::MinecartTnt { .. }
        | beichen_player::entity::store::EntData::LargeFireball { .. } => Some(EntityInfo {
            type_name: Some(e.kind.type_name()),
            pos: Some([e.pos.x, e.pos.y, e.pos.z]),
            ..Default::default()
        }),
        _ => None,
    }
}

/// `LivingEntity.hurtServer`'s trigger pair (`LivingEntity`):
/// `ENTITY_HURT_PLAYER` (subject = the hurt player) and `PLAYER_HURT_ENTITY`
/// (subject = the causing player, `victim` = the hurt entity). `original` is
/// the damage before item blocking, `actual` the value after it.
pub fn hurt_entity(
    server: &mut beichen_state::ServerState,
    subject: i32,
    kind: TriggerKind,
    victim: Option<i32>,
    source: &mc_rules::damage::DamageSource<'_>,
    original: f32,
    actual: f32,
    blocked: bool,
) {
    let victim_info = victim.and_then(|v| any_entity_info(server, v));
    // Capture owned equipment snapshots for player direct/source entities so
    // advancement predicates (e.g. `overoverkill` checking the attacker's mainhand
    // mace) see the attacker's live equipment.
    let subject_snap = PlayerSubject::capture(server, subject);
    let direct_player_snap = source
        .direct_eid
        .and_then(|id| PlayerSubject::capture(server, id));
    let direct_info = direct_player_snap
        .as_ref()
        .map(PlayerSubject::info)
        .or_else(|| source.direct_eid.and_then(|id| any_entity_info(server, id)))
        .or_else(|| {
            if kind == TriggerKind::PlayerHurtEntity && source.is_direct() {
                subject_snap.as_ref().map(PlayerSubject::info)
            } else {
                None
            }
        })
        .or_else(|| {
            source.direct.as_ref().map(|q| EntityInfo {
                type_name: q.entity_type_name,
                is_living: true,
                pos: source.effective_source_position().map(|(x, y, z)| [x, y, z]),
                ..Default::default()
            })
        });
    let source_info = if kind == TriggerKind::PlayerHurtEntity && source.causing.is_some() {
        subject_snap.as_ref().map(PlayerSubject::info)
    } else if source.is_direct() {
        direct_player_snap
            .as_ref()
            .map(PlayerSubject::info)
            .or_else(|| source.direct_eid.and_then(|id| any_entity_info(server, id)))
    } else {
        None
    }
    .or_else(|| {
        source.causing.as_ref().map(|q| EntityInfo {
            type_name: q.entity_type_name,
            is_living: true,
            pos: source.effective_source_position().map(|(x, y, z)| [x, y, z]),
            ..Default::default()
        })
    });
    let damage = DamageSourceInfo {
        damage_type: Some(source.ty.name),
        direct_entity: direct_info.as_ref(),
        source_entity: source_info.as_ref(),
        is_direct: source.is_direct(),
    };
    trigger(
        server,
        subject,
        &Event::HurtEntity { kind, victim: victim_info.as_ref(), source: &damage, original, actual, blocked },
    );
}

/// `EnchantmentMenu` → `ENCHANTED_ITEM` with the item as enchanted and `button + 1`.
pub fn enchanted_item(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack, levels: i32) {
    trigger(server, eid, &Event::EnchantedItem { stack, levels });
}

/// `BrewingStandMenu` → `BREWED_POTION` with the potion taken out.
pub fn brewed_potion(server: &mut beichen_state::ServerState, eid: i32, potion: &str) {
    trigger(server, eid, &Event::BrewedPotion { potion });
}

/// `BeaconBlockEntity` → `CONSTRUCT_BEACON` for one player in range.
pub fn construct_beacon(server: &mut beichen_state::ServerState, eid: i32, levels: i32) {
    trigger(server, eid, &Event::ConstructBeacon { levels });
}

/// `LivingEntity` → `USED_TOTEM` with the totem as it was consumed.
pub fn used_totem(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    trigger(server, eid, &Event::UsedTotem { stack });
}

/// `ServerPlayer.triggerDimensionChangeTriggers` (`ServerPlayer`):
/// leaving the nether for the overworld fires `nether_travel` with the
/// overworld position recorded on entry.
pub fn nether_travelled(server: &mut beichen_state::ServerState, eid: i32, start: [f64; 3]) {
    trigger(server, eid, &Event::Distance { kind: TriggerKind::NetherTravel, start });
}

/// `ServerPlayer.resetFallDistance` (`ServerPlayer`): a landed fall
/// fires `fall_from_height` with the position the fall started at.
pub fn fall_from_height(server: &mut beichen_state::ServerState, eid: i32, start: [f64; 3]) {
    trigger(server, eid, &Event::Distance { kind: TriggerKind::FallFromHeight, start });
}

/// `ServerPlayer.doTick` (`ServerPlayer`): while a levitation
/// effect is active, `LEVITATION` fires each tick with the effect's start
/// position and its elapsed tick count.
pub fn levitated(server: &mut beichen_state::ServerState, eid: i32, start: [f64; 3], duration: i32) {
    trigger(server, eid, &Event::Levitation { start, duration });
}

/// `Entity.startRiding` (`Entity`): every player in the vehicle's
/// passenger chain fires `started_riding`.
pub fn started_riding(server: &mut beichen_state::ServerState, eid: i32) {
    trigger(server, eid, &Event::PlayerOnly { kind: TriggerKind::StartedRiding });
}

/// `CriteriaTriggers.SLEPT_IN_BED.trigger(this)` (`ServerPlayer`): the player entered
/// a bed and is now sleeping. No conditions (`PlayerTrigger.TriggerInstance`).
pub fn slept_in_bed(server: &mut beichen_state::ServerState, eid: i32) {
    trigger(server, eid, &Event::PlayerOnly { kind: TriggerKind::SleptInBed });
}

/// Whether the player in `eid` has an open criterion of `kind` — the O(1) gate hot-path callers
/// use before cloning a stack or building an `EntityInfo`: with no listener the event would be
/// dropped by [`trigger`] anyway.
pub fn listening(server: &beichen_state::ServerState, eid: i32, kind: TriggerKind) -> bool {
    let Some(uuid) = uuid_of(server, eid) else { return false };
    server
        .players().advancements
        .players
        .get(&uuid)
        .is_some_and(|st| st.advancements.listener_count(kind) > 0)
}

/// Whether any online player has an open criterion of `kind`: lets a multi-player event (the
/// summoned-entity player sweep) skip its query when nobody listens.
pub fn listening_any(server: &beichen_state::ServerState, kind: TriggerKind) -> bool {
    server
        .players().advancements
        .players
        .values()
        .any(|st| st.advancements.listener_count(kind) > 0)
}

/// `CriteriaTriggers.SUMMONED_ENTITY.trigger(player, entity)` (`CarvedPumpkinBlock`,
/// `WitherSkullBlock`, `EnderDragonFight`).
pub fn summoned_entity(server: &mut beichen_state::ServerState, eid: i32, entity: i32) {
    let Some(info) = any_entity_info(server, entity) else { return };
    trigger(server, eid, &Event::SummonedEntity { entity: &info });
}

/// `CriteriaTriggers.GENERATE_LOOT.trigger(player, table)` (`RandomizableContainer`,
/// `ContainerEntity`, `BrushableBlockEntity`).
pub fn generate_loot(server: &mut beichen_state::ServerState, eid: i32, loot_table: &str) {
    trigger(server, eid, &Event::GeneratedContainerLoot { table: loot_table });
}

/// `CriteriaTriggers.KILL_MOB_NEAR_SCULK_CATALYST.trigger(player, mob, damageSource)`
/// (`SculkCatalystBlockEntity`). The port keeps no `lastDamageSource` per mob, so the
/// source is the player's attack (`level.damageSources().playerAttack(player)`, the same fallback).
pub fn killed_mob_near_sculk_catalyst(server: &mut beichen_state::ServerState, eid: i32, victim: i32) {
    let Some(victim_info) = any_entity_info(server, victim) else { return };
    let killer = server.player_entity_info( eid);
    let damage = DamageSourceInfo {
        damage_type: Some("minecraft:player_attack"),
        direct_entity: killer.as_ref(),
        source_entity: killer.as_ref(),
        is_direct: true,
    };
    trigger(
        server,
        eid,
        &Event::Killed { kind: TriggerKind::KillMobNearSculkCatalyst, other: &victim_info, damage: &damage },
    );
}

/// `Entity.getUUID()` → its live eid: the online players first, then the entity
/// stores. One shared resolver ([`Server::find_entity_by_uuid`]) so the command
/// arguments (`EntitySelectorParser.parseNameOrUUID`) and this gameplay path
/// cannot drift.
fn entity_eid_by_uuid(server: &beichen_state::ServerState, uuid: Uuid) -> Option<i32> {
    server.find_entity_by_uuid(uuid)
}

/// `ItemEntity.getOwner()` (`ItemEntity`): the thrower UUID recorded on the item.
pub fn item_thrower(server: &beichen_state::ServerState, item_eid: i32) -> Option<Uuid> {
    match server.entity_of(item_eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Item { thrower, .. }) => *thrower,
        _ => None,
    }
}

/// `ItemEntity.playerTouch` → `Player.take` + `onItemPickup` (`ItemEntity`).
/// `LivingEntity.onItemPickup` raises `THROWN_ITEM_PICKED_UP_BY_ENTITY` on the
/// item's thrower (a player) with the picking entity; `ServerPlayer.onItemPickup`
/// (`ServerPlayer`) additionally raises `THROWN_ITEM_PICKED_UP_BY_PLAYER` on the
/// picking player with the thrower as `entity`. With neither criterion open this costs two map
/// lookups.
pub fn item_picked_up(server: &mut beichen_state::ServerState, picker: i32, stack: &ItemStack, thrower: Option<Uuid>) {
    let Some(uuid) = thrower else { return };
    let entity_kind = TriggerKind::ThrownItemPickedUpByEntity;
    let player_kind = TriggerKind::ThrownItemPickedUpByPlayer;
    if !listening_any(server, entity_kind) && !listening_any(server, player_kind) {
        return;
    }
    let Some(thrower_eid) = entity_eid_by_uuid(server, uuid) else { return };
    let picker_info = any_entity_info(server, picker);
    trigger(server, thrower_eid, &Event::PickedUpItem { kind: entity_kind, stack, entity: picker_info.as_ref() });
    if server.players().players.contains_key(&picker) {
        let thrower_info = any_entity_info(server, thrower_eid);
        trigger(server, picker, &Event::PickedUpItem { kind: player_kind, stack, entity: thrower_info.as_ref() });
    }
}

/// `ItemStack.applyDamage` (`ItemStack`) → `ITEM_DURABILITY_CHANGED` with
/// `getDamageValue() + amount` (unclamped), before the damage value is written.
pub fn item_durability_changed(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack, new_durability: i32) {
    trigger(server, eid, &Event::ItemDurabilityChanged { stack, new_durability });
}

/// `ServerPlayer.updateUsingItem` (`ServerPlayer`) → `USING_ITEM` every tick with
/// the stack being used. The caller checks [`listening`] first, so a tick with no open criterion
/// costs one map lookup and never clones the stack.
pub fn using_item(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    trigger(server, eid, &Event::UsingItem { stack });
}

/// `ServerGamePacketListenerImpl.handleInteract` (`ServerGamePacketListenerImpl`):
/// `PLAYER_INTERACTED_WITH_ENTITY` with the stack the interaction was awarded for (empty when the
/// success was not an item interaction) and the entity interacted with.
pub fn player_interacted_with_entity(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack, target: i32) {
    let Some(info) = any_entity_info(server, target) else { return };
    let slots = mob_equipment(server, target);
    let info = with_equipment(info, &slots);
    trigger(
        server,
        eid,
        &Event::PlayerInteracted { kind: TriggerKind::PlayerInteractedWithEntity, stack, entity: &info },
    );
}

/// A living entity's equipment as owned stacks, indexed by the `living::SLOT_*` constants
/// (`LivingEntity.getItemBySlot`). Empty slots are `None`. Owned, because an `EntityInfo` only
/// borrows its equipment and the `any_entity_info` view is `'static`.
fn mob_equipment(server: &beichen_state::ServerState, eid: i32) -> [Option<ItemStack>; 8] {
    let mut out: [Option<ItemStack>; 8] = Default::default();
    if let Some(e) = server.entity_of(eid)
        && let beichen_player::entity::store::EntData::Mob(mob) = &e.data
    {
        for (slot, stack) in mob.living.equipment.iter().enumerate() {
            if !stack.is_empty() {
                out[slot] = Some(stack.clone());
            }
        }
    }
    out
}

/// `info` with its equipment slots borrowed from `slots` (see [`mob_equipment`]).
fn with_equipment<'a>(info: EntityInfo<'static>, slots: &'a [Option<ItemStack>; 8]) -> EntityInfo<'a> {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
    };
    EntityInfo {
        equipment: EntityEquipment::of(
            slots[SLOT_HEAD].as_ref(),
            slots[SLOT_CHEST].as_ref(),
            slots[SLOT_LEGS].as_ref(),
            slots[SLOT_FEET].as_ref(),
            slots[SLOT_BODY].as_ref(),
            slots[SLOT_MAINHAND].as_ref(),
            slots[SLOT_OFFHAND].as_ref(),
            slots[SLOT_SADDLE].as_ref(),
        ),
        ..info
    }
}

/// `Mob.shearItem` (`Mob`, also `SulfurCube`) →
/// `PLAYER_SHEARED_EQUIPMENT` with the sheared equipment stack and the mob.
pub fn player_sheared_equipment(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack, target: i32) {
    let Some(info) = any_entity_info(server, target) else { return };
    trigger(
        server,
        eid,
        &Event::PlayerInteracted { kind: TriggerKind::PlayerShearedEquipment, stack, entity: &info },
    );
}

/// `BeehiveBlock.playerDestroy` (`BeehiveBlock`) → `BEE_NEST_DESTROYED` with the hive
/// state, the tool and `getOccupantCount()` captured before the release.
pub fn bee_nest_destroyed(
    server: &mut beichen_state::ServerState,
    eid: i32,
    state: mc_data::block::BlockState,
    tool: &ItemStack,
    bees_inside: i32,
) {
    trigger(server, eid, &Event::BeeNestDestroyed { state, stack: tool, bees_inside });
}

/// `HoneyBlock.maybeDoSlideAchievement` (`HoneyBlock`): a player sliding down a honey
/// block raises `SLIDE_DOWN_BLOCK` every 20 game ticks with the honey block's state.
pub fn slide_down_block(server: &mut beichen_state::ServerState, eid: i32, state: mc_data::block::BlockState) {
    trigger(server, eid, &Event::SlideDownBlock { state });
}

/// `CriteriaTriggers.AVOID_VIBRATION.trigger(player)`
/// (`VibrationSystem`): queued by `isValidVibration`'s sneak
/// branch when a sculk sensor or warden listener suppresses the vibration, on
/// the player who sneaked. No conditions (`PlayerTrigger.TriggerInstance`).
pub fn avoid_vibration(server: &mut beichen_state::ServerState, eid: i32) {
    trigger(server, eid, &Event::PlayerOnly { kind: TriggerKind::AvoidVibration });
}

/// `AllayAi.onItemThrown` (`AllayAi`) → `ALLAY_DROP_ITEM_ON_BLOCK` with the deposit
/// cell (`targetPos.below()`) and the dropped stack, in the ADVANCEMENT_LOCATION context
/// (`ItemUsedOnLocationTrigger.trigger`).
pub fn allay_drop_item_on_block(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos, item: &ItemStack) {
    used_on_block(server, eid, TriggerKind::AllayDropItemOnBlock, pos, item);
}

/// `ServerPlayer.trackEnteredOrExitedLavaOnVehicle` (`ServerPlayer`) →
/// `RIDE_ENTITY_IN_LAVA` with the position the vehicle entered the lava at.
pub fn ride_entity_in_lava(server: &mut beichen_state::ServerState, eid: i32, start: [f64; 3]) {
    trigger(server, eid, &Event::Distance { kind: TriggerKind::RideEntityInLava, start });
}

/// `ServerPlayer.trackStartFallingPosition` (`ServerPlayer`) →
/// `FALL_AFTER_EXPLOSION` with the explosion's impact position and the causing entity captured at
/// blast time (`onExplosionHit` keeps the `Entity` alive; the port snapshots the predicate view
/// because a wind charge is discarded before the fall starts).
pub fn fall_after_explosion(
    server: &mut beichen_state::ServerState,
    eid: i32,
    start: [f64; 3],
    cause: Option<&beichen_player::ExplosionCause>,
) {
    let info = cause.map(|c| EntityInfo {
        type_name: c.type_name,
        pos: c.pos,
        dimension: c.dimension,
        is_living: c.is_living,
        ..Default::default()
    });
    trigger(server, eid, &Event::FallAfterExplosion { start, cause: info.as_ref() });
}

/// `ZombieVillager.finishConversion` (`ZombieVillager`) → `CURED_ZOMBIE_VILLAGER`
/// with the zombie as it was (captured by the caller before the data swap) and the villager it
/// became (the same entity id).
pub fn cured_zombie_villager(server: &mut beichen_state::ServerState, eid: i32, villager_eid: i32, zombie: &EntityInfo<'_>) {
    let Some(villager) = server.mob_entity_info( villager_eid) else { return };
    trigger(server, eid, &Event::CuredZombieVillager { zombie, villager: &villager });
}

/// `DefaultBlockInteractionTrigger.trigger` (`ServerPlayerGameMode`, `default_block_use`)
/// and `AnyBlockInteractionTrigger.trigger` (`ServerGamePacketListenerImpl`,
/// `any_block_use`): the clicked cell's state at the call, with the used tool when the trigger's
/// context carries one.
pub fn block_use(server: &mut beichen_state::ServerState, eid: i32, kind: TriggerKind, pos: BlockPos, tool: Option<&ItemStack>) {
    if !listening(server, eid, kind) {
        return;
    }
    let level = server.player_level(eid);
    let state = server.get_block(level, pos);
    trigger(server, eid, &Event::BlockUse { kind, origin: [pos.x, pos.y, pos.z], state, tool });
}

/// `FishingHook.retrieve` (`FishingHook`): `FISHING_ROD_HOOKED`
/// with the rod, the hooked entity (or the hook itself) and the looted items.
pub fn fishing_rod_hooked(server: &mut beichen_state::ServerState, eid: i32, rod: &ItemStack, hook: i32, hooked_in: Option<i32>, items: &[ItemStack]) {
    let hooked_info = hooked_in
        .and_then(|t| any_entity_info(server, t))
        .or_else(|| any_entity_info(server, hook));
    let hooked_item: Option<ItemStack> = hooked_in.and_then(|t| match server.entity_of(t).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Item { stack, .. }) => Some(stack.clone()),
        _ => None,
    });
    trigger(
        server,
        eid,
        &Event::FishingRodHooked { rod, hooked: hooked_info.as_ref(), hooked_item: hooked_item.as_ref(), items },
    );
}

/// `AbstractArrow` → `KILLED_BY_ARROW` with the struck victims and
/// the weapon the arrow was fired from.
pub fn killed_by_arrow(server: &mut beichen_state::ServerState, eid: i32, victims: &[i32], weapon: Option<&ItemStack>) {
    let mut infos = Vec::with_capacity(victims.len());
    for &v in victims {
        if let Some(info) = any_entity_info(server, v) {
            infos.push(info);
        }
    }
    let unique = infos
        .iter()
        .filter_map(|i| i.type_name)
        .collect::<std::collections::BTreeSet<_>>()
        .len() as i32;
    trigger(server, eid, &Event::KilledByArrow { victims: &infos, unique_entity_types: unique, fired_from_weapon: weapon });
}

/// `LightningBolt` → `LIGHTNING_STRIKE` with the bolt and the
/// bystanders in its radius.
pub fn lightning_struck(server: &mut beichen_state::ServerState, eid: i32, bolt: i32, bystanders: &[i32]) {
    let Some(bolt_info) = any_entity_info(server, bolt) else { return };
    // `LightningBolt.getHitEntities` — the `type_specific/lightning`
    // `entity_struck` half (`LightningBoltPredicate`).
    let struck_ids: Vec<i32> = match server.entity_of(bolt).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Lightning { hit_entities, .. }) => hit_entities.clone(),
        _ => Vec::new(),
    };
    let struck: Vec<EntityInfo<'static>> =
        struck_ids.iter().filter_map(|&s| any_entity_info(server, s)).collect();
    let bolt_info = EntityInfo { struck_entities: &struck, ..bolt_info };
    let mut infos = Vec::with_capacity(bystanders.len());
    for &b in bystanders {
        if let Some(info) = any_entity_info(server, b) {
            infos.push(info);
        }
    }
    trigger(server, eid, &Event::LightningStrike { lightning: &bolt_info, bystanders: &infos });
}

/// `LightningBolt` → `CHANNELED_LIGHTNING` with the struck entities.
pub fn channeled_lightning(server: &mut beichen_state::ServerState, eid: i32, victims: &[i32]) {
    let mut infos = Vec::with_capacity(victims.len());
    for &v in victims {
        if let Some(info) = any_entity_info(server, v) {
            infos.push(info);
        }
    }
    trigger(server, eid, &Event::ChanneledLightning { victims: &infos });
}

/// The player's container stacks and the changed slots, captured before a sync drains the dirty
/// set (`AbstractContainerMenu.broadcastChanges` → `slotChanged`, ServerPlayer).
pub struct InventorySnapshot {
    /// The 41 inventory-container slots, menu order 5..=45 (empty = `None`).
    stacks: Vec<Option<ItemStack>>,
    /// Occupied slots whose count is at the max stack size.
    full: i32,
    /// One entry per changed slot.
    changed: Vec<Option<ItemStack>>,
}

/// Menu index range of the player's inventory container (armor, main, hotbar, offhand).
const INVENTORY_SLOTS: std::ops::RangeInclusive<usize> = 5..=45;

/// `Some` when some changed inventory slot could matter: an inventory-changed listener is open
/// for the player and an inventory slot is dirty. `None` costs one hash lookup.
pub fn inventory_snapshot(server: &beichen_state::ServerState, eid: i32) -> Option<InventorySnapshot> {
    let p = server.players().players.get(&eid)?;
    if p.inventory.dirty.is_empty() {
        return None;
    }
    let uuid = p.identity.uuid;
    let st = server.players().advancements.players.get(&uuid)?;
    if st.advancements.listener_count(TriggerKind::InventoryChanged) == 0 {
        return None;
    }
    // A dirty slot that is empty now and was empty at the last sync is not a change:
    // vanilla `AbstractContainerMenu.triggerSlotListeners` fires `slotChanged`
    // only when `lastSlots` differs from the current stack. `clear()` of an empty slot
    // (a winner reset clears all 46) must not raise one `inventory_changed` per slot.
    // `SlotDirtyMask::iter()` yields indices in ascending order — no sort needed.
    let dirty: Vec<usize> = p
        .inventory
        .dirty
        .iter()
        .filter(|i| INVENTORY_SLOTS.contains(i))
        .filter(|&i| !(p.inventory.slots[i].0.is_none() && remote_is_empty(&p.inventory.remote_slots[i])))
        .collect();
    if dirty.is_empty() {
        return None;
    }
    let stacks: Vec<Option<ItemStack>> = INVENTORY_SLOTS.map(|i| p.inventory.slots[i].0.clone()).collect();
    let full = stacks
        .iter()
        .flatten()
        .filter(|s| s.count >= beichen_menu::max_stack_size(s))
        .count() as i32;
    let changed = dirty.iter().map(|&i| p.inventory.slots[i].0.clone()).collect();
    Some(InventorySnapshot { stacks, full, changed })
}

/// The client's copy of a slot is known to be empty (the `lastSlots` side of the vanilla diff).
fn remote_is_empty(remote: &beichen_menu::RemoteSlot) -> bool {
    matches!(remote, beichen_menu::RemoteSlot::Stack(s) if s.is_empty())
}

/// Raise `inventory_changed` for each changed slot of a snapshot.
pub fn inventory_changed(server: &mut beichen_state::ServerState, eid: i32, snap: InventorySnapshot) {
    let refs: Vec<Option<&ItemStack>> = snap.stacks.iter().map(Option::as_ref).collect();
    for changed in &snap.changed {
        trigger(
            server,
            eid,
            &Event::InventoryChanged(InventoryView { stacks: &refs, full: snap.full, changed: changed.as_ref() }),
        );
    }
}

/// The per-tick flush (`ServerPlayer.doTick` → `flushDirty(this, true)`): send what changed.
pub fn tick_player(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(uuid) = uuid_of(server, eid) else { return };
    // `ServerPlayer.doTick`: `TICK`, then `LEVITATION` while the effect is
    // active (`ServerPlayer`), then `LOCATION` every 20 ticks of
    // the player's clock.
    trigger(server, eid, &Event::Tick);
    let levitation = server.players().players.get(&eid).and_then(|p| {
        p.levitation_start_pos
            .map(|s| ([s.x, s.y, s.z], server.core().tick_count as i32 - p.levitation_start_time))
    });
    if let Some((start, duration)) = levitation {
        levitated(server, eid, start, duration);
    }
    let joined = server.players().advancements.players.get(&uuid).map(|s| s.joined_tick);
    if joined.is_some_and(|j| server.core().tick_count.saturating_sub(j) % 20 == 0) {
        trigger(server, eid, &Event::Location);
    }
    flush_now(server, eid, true);
}

/// `ServerboundSeenAdvancementsPacket`: opening a tab selects it (`setSelectedTab`); closing the
/// screen does nothing in vanilla.
pub fn seen(server: &mut beichen_state::ServerState, eid: i32, action: i32, tab: Option<&Identifier>) {
    if action != SeenAdvancements::OPENED_TAB {
        return;
    }
    let Some(tab) = tab else { return };
    let tree = tree();
    let id = ns_id(tab);
    let Some(idx) = tree.index_of(&id) else { return };
    let Some(uuid) = uuid_of(server, eid) else { return };
    let Some(sel) = server.players_mut().advancements.state_mut(uuid).advancements.set_selected_tab(tree, Some(idx)) else { return };
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send(up::SelectAdvancementsTab::ID, &up::SelectAdvancementsTab { tab: sel.as_deref().map(ident) });
    }
}

fn send_update(server: &beichen_state::ServerState, eid: i32, u: &AdvancementUpdate) {
    let tree = tree();
    let pkt = up::UpdateAdvancements {
        reset: u.reset,
        added: u
            .added
            .iter()
            .map(|&i| {
                let node = tree.node(i);
                // `PositionedAdvancement`: the display's tree coordinates, or
                // 0/0 when the advancement has no display
                // (`ClientboundUpdateAdvancementsPacket`).
                let (x, y) = node
                    .advancement
                    .display
                    .as_ref()
                    .map_or((0.0, 0.0), |d| (d.x, d.y));
                up::PositionedAdvancement { holder: holder_entry(server, node), x, y }
            })
            .collect(),
        removed: u.removed.iter().map(|id| ident(id)).collect(),
        progress: u
            .progress
            .iter()
            .map(|(id, p)| {
                let criteria = p
                    .criteria()
                    .map(|(name, c)| {
                        (name.to_owned(), up::CriterionProgress { obtained: c.obtained.map(Instant) })
                    })
                    .collect();
                (ident(id), up::AdvancementProgressData { criteria })
            })
            .collect(),
        show_advancements: u.show_advancements,
    };
    if let Some(p) = server.players().players.get(&eid) {
        p.conn.send(up::UpdateAdvancements::ID, &pkt);
    }
}

/// `Advancement.write` + `AdvancementHolder`: id, parent, display, requirements, telemetry flag.
fn holder_entry(server: &beichen_state::ServerState, node: &AdvancementNode) -> up::AdvancementHolderEntry {
    let a = &node.advancement;
    up::AdvancementHolderEntry {
        id: ident(&node.id),
        value: up::AdvancementData {
            parent: a.parent.as_deref().map(ident),
            display: a.display.as_ref().map(|d| display_packet(server, d)),
            requirements: a.requirements.groups.clone(),
            sends_telemetry_event: a.sends_telemetry_event,
        },
    }
}

/// `DisplayInfo.serializeToNetwork`: the icon's wire id is the item's protocol
/// id and its `components` JSON patch becomes the wire
/// `DataComponentPatch` (`ItemStackTemplate` is `id + count + patch`,
/// `ItemStackTemplate.STREAM_CODEC`). Three shipped advancements carry
/// components (`adventure/hero_of_the_village` and
/// `adventure/voluntary_exile` an ominous-banner white banner — banner
/// patterns, `item_name`, `rarity: uncommon` and a `tooltip_display` hiding
/// the patterns; `adventure/craft_decorated_pot_using_only_sherds` a
/// `pot_decorations` pot), and dropping them made the client draw a plain
/// white banner and an undecorated pot.
fn display_packet(server: &beichen_state::ServerState, d: &DisplayInfo) -> up::DisplayInfo {
    let item = mc_data::item::Item::from_name(&d.icon.item).map(|i| i.0 as i32).unwrap_or(0);
    up::DisplayInfo {
        title: Text::translatable(d.title.clone()),
        description: Text::translatable(d.description.clone()),
        icon: mc_protocol::item::ItemStackTemplate {
            item,
            count: d.icon.count,
            patch: icon_components(server, d.icon.components.as_ref()),
        },
        frame: d.frame.wire_id(),
        background: d.background.as_deref().map(ident),
        show_toast: d.show_toast,
        hidden: d.hidden,
    }
}

/// The advancement icon's `components` JSON object → the wire
/// `DataComponentPatch`, through the same SNBT → component path `/give` uses
/// (`command::tag_to_component`, which owns the per-component codec rules).
/// A component the port cannot encode is skipped with a warning rather than
/// failing the whole packet — vanilla's `ItemStackTemplate.CODEC` would reject
/// the datapack instead, but an advancement that cannot load would hide its
/// tab, which is worse than a plain icon.
fn icon_components(
    server: &beichen_state::ServerState,
    components: Option<&serde_json::Value>,
) -> mc_protocol::item::DataComponentPatch {
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    let Some(serde_json::Value::Object(map)) = components else {
        return patch;
    };
    for (name, value) in map {
        let tag = mc_nbt::json_to_nbt(value);
        match server.tag_to_component(name, &tag) {
            Ok(comp) => {
                patch.set_named(name, comp);
            }
            Err(e) => tracing::warn!("advancement icon: component {name}: {e}"),
        }
    }
    patch
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
