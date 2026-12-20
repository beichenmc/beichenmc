//! [`PluginGame`] — the `GameMode` that wraps the compiled mode and the
//! WASM plugins together.
//!
//! Every hook of the A2 event table (`docs/plugin-api.md` § "Events")
//! builds the WIT record, calls `Plugins::dispatch` with the wrapped
//! mode's hook as the NORMAL slot and writes the merged mutable fields
//! back to the hook's out-params/return. `listens()` is the wrapped mode's mask ∪ the kinds an enabled, unmuted handler
//! listens to (plus `Tick`/`Command`, which drive the scheduler and command routing). `on_tick` runs the
//! mode's `on_tick` and then the due scheduler tasks in id order;
//! `on_command` offers manifest commands to the owning plugin first, then
//! forwards to the wrapped mode.
//!
//! While a guest call runs, the plugin host is taken out of `Server.game`
//! (the dispatch call sites do `game.take()`), so hooks fired from inside
//! a host function see `game == None` and are skipped — the same
//! re-entrancy rule compiled modes follow.

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, MerchantOffer};
use mc_protocol::{Decode, Encode};
use mc_rules::effects::{MobEffect, MobEffectInstance};

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use beichen_plugin_host::{Event, EventKind as WitKind, GuiClickResult};
use beichen_player::PortalKind;
use wit::events as ev;

use super::{HostPtr, host_ptr};
use beichen_menu::{FurnaceKind, MenuKind};
use beichen_state::hooks::{
    AcquireTradeInfo, DamageInfo, DeathInfo, DeathOutcome, EnchantOffer, EnchantPreviewOffer,
    EventKind, EventMask, GameHooks, GuiClick, HostOps, PluginProfileStats, PotionEffectAction,
    RespawnChoice,
};
use beichen_state::level::LevelId;

use super::Plugins;
use super::ctx::{block_state_string, stack_from_bytes, stack_to_bytes};

/// The wrapped compiled mode + the plugin host. Installed by
/// `plugins::install` when `Feature::Plugins` is on and ≥ 1 plugin
/// loaded (zero plugins → nothing is wrapped).
pub struct PluginGame {
    pub inner: Option<Box<dyn GameHooks>>,
    pub plugins: Plugins,
    /// Set by the guest `entity-death` dispatch in [`GameMode::on_mob_death`] when the guest zeroed
    /// `dropped-experience`; read and cleared by [`GameMode::on_entity_death`] later in the same death.
    xp_suppressed_by_guest: bool,
    /// R79 (WIT-D2) + R-NEW-longcat-AuditWorldDispatch: `leaves-decay` records
    /// the world sim produced, with the level each decayed in. The hook takes no
    /// `Server` (it runs inside a `LevelCtx` borrow), so the guest dispatch is
    /// deferred to the next [`GameMode::on_tick`], the tick where the decay
    /// happened, and the record's `extra-drops` spawn there.
    pending_leaves_decay: Vec<(LevelId, BlockPos, mc_data::block::BlockState)>,
    /// `portal-create` fires whose frame the compiled hook allowed and a guest
    /// listens to (R-NEW-longcat-AuditWorldDispatch). The lighting is deferred to
    /// the next [`GameMode::on_tick`], which lights the frame only if the guest
    /// allows.
    pending_portal_create: Vec<(LevelId, BlockPos, String)>,
    /// ET6: reusable `on_tick_batch` scratch buffers + cached `eid -> (uuid, hyphenated_str)`
    /// avoiding per-move UUID formatting and Vec reallocations.
    batch_moves_scratch: Vec<beichen_plugin_host::MoveBatchItem>,
    batch_tick_ends_scratch: Vec<String>,
    pid_cache: rustc_hash::FxHashMap<i32, (uuid::Uuid, String)>,
}

/// Wire `(ContainerInput, button)` → the Bukkit `ClickType` the plugin
/// branches on, plus the hotbar key for a number-key swap.
///
/// `ContainerInput`: 0 pickup, 1 quick-move, 2 swap, 3 clone, 4 throw,
/// 5 quick-craft, 6 pickup-all (`beichen_menu::click::input`). `button` is
/// the hotbar index for a swap and `-999` for a drop out of the window.
fn click_type_of(input: i32, button: i8) -> (ev::ClickType, i32) {
    match input {
        // `PICKUP`: button 0 primary, 1 secondary.
        0 => (
            if button == 1 {
                ev::ClickType::Right
            } else {
                ev::ClickType::Left
            },
            0,
        ),
        // `QUICK_MOVE` (shift) — the button carries which mouse button.
        1 => (
            if button == 1 {
                ev::ClickType::ShiftRight
            } else {
                ev::ClickType::ShiftLeft
            },
            0,
        ),
        // `SWAP` with button 40 is F (offhand); 1..=9 are the number keys.
        2 => {
            if button == 40 {
                (ev::ClickType::SwapOffhand, 0)
            } else {
                (ev::ClickType::NumberKey, button as i32)
            }
        }
        // `THROW`: a full-stack throw. (The out-of-window drop is the
        // `slot == -999` arm, which a `THROW` with button -1 never carries —
        // `button` is an i8 and -999 does not fit it, so the caller's slot
        // decides `DropAll` below.)
        4 => {
            if button < 0 {
                (ev::ClickType::DropAll, 0)
            } else {
                (ev::ClickType::Drop, 0)
            }
        }
        _ => (ev::ClickType::Other, 0),
    }
}

/// `Direction` 3D data value → the WIT `block-face` enum.
fn block_face(dir: u8) -> ev::BlockFace {
    match dir {
        0 => ev::BlockFace::Down,
        2 => ev::BlockFace::North,
        3 => ev::BlockFace::South,
        4 => ev::BlockFace::West,
        5 => ev::BlockFace::East,
        _ => ev::BlockFace::Up,
    }
}

/// The packet's `InteractionHand` ordinal (0 main, 1 off) as the WIT `hand`
/// enum. `ServerGamePacketListenerImpl.handleUseItem`/`handleUseItemOn` read
/// `packet.hand()` (`ServerGamePacketListenerImpl`);
/// `PlayerInteractEvent` carries that same hand.
fn wit_hand(hand: u8) -> ev::Hand {
    if hand == 1 {
        ev::Hand::OffHand
    } else {
        ev::Hand::MainHand
    }
}

/// `PlayerInteractEvent.getItem()` — the stack in the interacting hand
/// (`Inventory.getItem(hand)`). The event used to report the main-hand slot
/// for every click, which is wrong for an off-hand interaction.
fn hand_item(sp: HostPtr, player: i32, hand: u8) -> Option<Vec<u8>> {
    unsafe { sp.unwrap().as_ref() }
        .players().players
        .get(&player)
        .and_then(|p| {
            p.inventory
                .slots
                .get(beichen_state::hooks::hand_slot(p, hand))
                .and_then(|s| s.0.clone())
        })
        .map(|s| stack_to_bytes(&s))
}

/// The port's spawn-reason string → the WIT `spawn-reason` enum.
fn spawn_reason(reason: &str) -> ev::SpawnReason {
    match reason {
        "natural" => ev::SpawnReason::Natural,
        "spawner" => ev::SpawnReason::Spawner,
        "spawn_egg" | "spawn-egg" => ev::SpawnReason::SpawnerEgg,
        "chunk_generation" | "chunk-generation" => ev::SpawnReason::ChunkGeneration,
        "breeding" => ev::SpawnReason::Breeding,
        "structure" => ev::SpawnReason::Structure,
        "patrol" => ev::SpawnReason::Patrol,
        "raid" => ev::SpawnReason::Raid,
        "reinforcement" => ev::SpawnReason::Reinforcement,
        "command" => ev::SpawnReason::Command,
        // `"trap"`/`"event"` are the adapter's scenario spawn reasons and
        // `"custom"` the plugin one (`SpawnReason.CUSTOM`, `World.spawn`): all
        // three are deliberate spawns and share the WIT `scripted` arm, whose
        // canonical name the guest maps back to `"trap"` — the spelling the
        // UHC lobby's veto exempts (`LobbyWorldService`).
        "trap" | "event" | "custom" => ev::SpawnReason::Scripted,
        _ => ev::SpawnReason::Other,
    }
}

/// The WIT `resource-pack-status` of a `ServerboundResourcePackPacket.Action` ordinal
/// (`configuration::resource_pack_action`); `None` for an ordinal vanilla does not define.
fn resource_pack_status(action: i32) -> Option<ev::ResourcePackStatus> {
    use mc_protocol::packets::configuration::resource_pack_action as a;
    Some(match action {
        a::SUCCESSFULLY_LOADED => ev::ResourcePackStatus::SuccessfullyLoaded,
        a::DECLINED => ev::ResourcePackStatus::Declined,
        a::FAILED_DOWNLOAD => ev::ResourcePackStatus::FailedDownload,
        a::ACCEPTED => ev::ResourcePackStatus::Accepted,
        a::DOWNLOADED => ev::ResourcePackStatus::Downloaded,
        a::INVALID_URL => ev::ResourcePackStatus::InvalidUrl,
        a::FAILED_RELOAD => ev::ResourcePackStatus::FailedReload,
        a::DISCARDED => ev::ResourcePackStatus::Discarded,
        _ => return None,
    })
}

/// The `GameMode` hook kinds one WIT event kind gates at its call sites.
pub(super) fn wit_kind_mask(kind: WitKind) -> &'static [EventKind] {
    use EventKind as K;
    match kind {
        WitKind::PlayerJoin => &[K::Join],
        WitKind::PlayerQuit => &[K::Quit],
        WitKind::AsyncChat => &[K::Chat],
        WitKind::PlayerCommandPreprocess => &[K::Command],
        // One event, three hook shapes: the player damage pipeline
        // (`on_damage_ctx`), the simple legacy path (`on_damage`) and the
        // non-player entity path (`on_entity_damage`).
        WitKind::EntityDamage => &[K::DamageCtx, K::Damage, K::EntityDamage],
        WitKind::PlayerDeath => &[K::DeathCtx, K::Death],
        WitKind::BlockBreak => &[K::BlockBreak],
        WitKind::BlockPlace => &[K::BlockPlace],
        // Right-click block (`on_block_interact`), air/item (`on_item_use`) and the
        // left-click dig start (`on_block_left_click`) share the `player-interact` event.
        WitKind::PlayerInteract => &[K::BlockInteract, K::ItemUse, K::BlockLeftClick],
        WitKind::PlayerAnimation => &[K::Swing],
        WitKind::PlayerItemConsume => &[K::ItemConsume],
        WitKind::PlayerTeleport => &[K::TeleportAllowed],
        WitKind::PlayerMove => &[K::MoveAllowed],
        WitKind::PlayerPortal => &[K::Portal],
        WitKind::EntityPortal => &[K::EntityPortal],
        WitKind::ProjectileHit => &[K::ProjectileHit, K::ProjectileHitBlock],
        WitKind::InventoryClick => &[K::InventoryClick],
        WitKind::GuiClick => &[K::GuiClick],
        WitKind::GuiClickApplied => &[K::GuiClickApplied],
        WitKind::EnderChestChanged => &[K::EnderChestChanged],
        WitKind::PlayerRespawn => &[K::Respawn],
        WitKind::TeleportDenied => &[K::TeleportDenied],
        WitKind::DuelRespawn => &[K::DuelRespawn],
        WitKind::HealthScore => &[K::HealthScore],
        // `EntityDeathEvent` for a non-player: the compiled mode has both the
        // `on_entity_death` (cancel) and `on_mob_death` (mutate drops) hooks;
        // one WIT event gates both call sites.
        WitKind::EntityDeath => &[K::EntityDeath, K::MobDeath],
        WitKind::CreatureSpawn => &[K::CreatureSpawn],
        WitKind::EntityRemove => &[K::EntityRemove],
        WitKind::PlayerLeashEntity => &[K::PlayerLeashEntity],
        WitKind::EntityMount => &[K::EntityMount],
        WitKind::EntityPickupItem => &[K::EntityPickupItem],
        WitKind::EntityDropItem => &[K::EntityDropItem],
        WitKind::ProjectileImpact => &[K::ProjectileImpact],
        WitKind::ContainerOpen => &[K::ContainerOpen],
        WitKind::PlayerPickupArrow => &[K::PlayerPickupArrow],
        WitKind::InventoryChanged => &[K::InventoryChanged],
        WitKind::LootGenerate => &[K::Loot],
        WitKind::DialogResponse => &[K::CustomClick],
        WitKind::ResourcePackStatus => &[K::ResourcePackStatus],
        WitKind::PluginMessage => &[K::PluginMessage],
        WitKind::RegionJobFinished => &[K::RegionJobFinished],
        WitKind::PotionEffect => &[K::PotionEffect],
        WitKind::CraftItem => &[K::CraftItem],
        WitKind::PrepareItemCraft => &[K::PrepareItemCraft],
        WitKind::ItemHeld => &[K::ItemHeld],
        WitKind::PickupItem => &[K::PickupItem],
        WitKind::DropItem => &[K::DropItem],
        WitKind::LeavesDecay => &[K::LeavesDecay],
        WitKind::ItemSpawn => &[K::ItemSpawn],
        WitKind::DimensionChange => &[K::DimensionChange],
        WitKind::Attack => &[K::Attack],
        WitKind::EnchantItem => &[K::EnchantItem],
        WitKind::PrepareAnvil => &[K::PrepareAnvil],
        WitKind::RegainHealth => &[K::RegainHealth],
        WitKind::FoodLevelChange => &[K::FoodLevelChange],
        WitKind::Explode => &[K::Explode],
        WitKind::PotionSplash => &[K::PotionSplash],
        WitKind::ItemDamage => &[K::ItemDamage],
        WitKind::BlockDropItem => &[K::BlockDropItem],
        WitKind::Advancement => &[K::Advancement],
        WitKind::VillagerInteract => &[K::VillagerInteract],
        WitKind::Trade => &[K::Trade],
        WitKind::Sneak => &[K::Sneak],
        WitKind::GameModeChange => &[K::GameModeChange],
        WitKind::EntityInteract => &[K::EntityInteract],
        WitKind::Fish => &[K::Fish],
        WitKind::WeatherChange => &[K::WeatherChange],
        WitKind::WorldLoad => &[K::WorldLoad],
        WitKind::PortalCreate => &[K::PortalCreate],
        WitKind::HopperPickup => &[K::HopperPickup],
        WitKind::InventoryDrag => &[K::InventoryDrag],
        WitKind::BlockBreakExp => &[K::BlockBreakExp],
        WitKind::VillagerAcquireTrade => &[K::VillagerAcquireTrade],
        WitKind::SpectateStart => &[K::SpectatorStart],
        // R78 (WIT-D2): the combat seams all ride `CombatTelemetry` at their
        // call sites; `melee-hit` rides `Attack`.
        WitKind::HotbarPacket => &[K::CombatTelemetry],
        WitKind::ClientTickEnd => &[K::CombatTelemetry],
        WitKind::AttackPacket => &[K::CombatTelemetry],
        WitKind::AppliedSlotChange => &[K::CombatTelemetry],
        WitKind::PvpHit => &[K::CombatTelemetry],
        WitKind::ShieldDisarm => &[K::CombatTelemetry],
        WitKind::MeleeHit => &[K::Attack],
        // R79: `fireball-hit`/`explosion-prime` are their own kinds;
        // `menu-close` has no mask bit (`on_menu_close` runs unconditionally).
        WitKind::FireballHit => &[K::FireballHit],
        WitKind::ExplosionPrime => &[K::ExplosionPrime],
        WitKind::ProjectileLaunch => &[K::ProjectileLaunch],
        WitKind::MenuClose => &[],
    }
}

/// The WIT `portal-kind` of a portal the traveller entered.
fn portal_kind_wit(portal: PortalKind) -> ev::PortalKind {
    match portal {
        PortalKind::Nether => ev::PortalKind::Nether,
        PortalKind::End => ev::PortalKind::End,
        PortalKind::EndGateway => ev::PortalKind::EndGateway,
    }
}

/// The Bukkit `PotionEffectAction` of the hook's action.
fn potion_action(action: PotionEffectAction) -> ev::PotionEffectAction {
    match action {
        PotionEffectAction::Added => ev::PotionEffectAction::Added,
        PotionEffectAction::Changed => ev::PotionEffectAction::Changed,
        PotionEffectAction::Removed => ev::PotionEffectAction::Removed,
        PotionEffectAction::Cleared => ev::PotionEffectAction::Cleared,
        PotionEffectAction::Expired => ev::PotionEffectAction::Expired,
    }
}

/// The `effect-spec` view of one `MobEffectInstance`; the registry name drops
/// its `minecraft:` prefix, as `effect-spec.effect` names it.
fn effect_spec_of(inst: &MobEffectInstance) -> wit::types::EffectSpec {
    wit::types::EffectSpec {
        effect: MobEffect::from_id(inst.effect)
            .map(|d| {
                d.name
                    .strip_prefix("minecraft:")
                    .unwrap_or(d.name)
                    .to_string()
            })
            .unwrap_or_default(),
        duration_ticks: inst.duration,
        amplifier: inst.amplifier,
        ambient: inst.ambient,
        show_particles: inst.visible,
        show_icon: inst.show_icon,
    }
}

/// Write a guest's `effect-spec` into the instance's mutable fields (the
/// registry name is read only).
fn apply_effect_spec(inst: &mut MobEffectInstance, spec: &wit::types::EffectSpec) {
    inst.duration = spec.duration_ticks;
    inst.amplifier = spec.amplifier.clamp(0, 255);
    inst.ambient = spec.ambient;
    inst.visible = spec.show_particles;
    inst.show_icon = spec.show_icon;
}

/// The guest-published advancement name, while the guest that published it is still enabled. A name whose guest a trap disabled
/// no longer speaks for the player, and a name with no recorded owner never does.
fn live_advancement_name(
    name: Option<&mc_protocol::text::Text>,
    guest: Option<&str>,
    enabled: impl Fn(&str) -> bool,
) -> Option<mc_protocol::text::Text> {
    let owner = guest?;
    if enabled(owner) { name.cloned() } else { None }
}

#[cfg(test)]
mod advancement_owner_tests {
    use super::live_advancement_name;
    use mc_protocol::text::Text;

    /// An override set by a guest that is enabled applies; the same override after the guest is disabled does not, and neither does
    /// one whose owner was never recorded.
    #[test]
    fn a_disabled_guests_advancement_name_stops_applying() {
        let name = Text::literal("Vanilla");
        let live = |g: &str| g == "teams-reveal";
        assert_eq!(live_advancement_name(Some(&name), Some("teams-reveal"), live), Some(name.clone()));
        assert_eq!(live_advancement_name(Some(&name), Some("other"), live), None);
        assert_eq!(live_advancement_name(Some(&name), None, live), None);
        assert_eq!(live_advancement_name(None, Some("teams-reveal"), live), None);
    }
}

/// The dimension id (`namespace:path`) of a level, as `world-id` names it.
#[inline]
fn world_of(server: &dyn HostOps, level: LevelId) -> String {
    server.level(level).dimension_name.clone()
}

/// The `game-mode` of a vanilla `GameType` ordinal.
fn game_mode_wit(mode: i32) -> wit::types::GameMode {
    match mode {
        1 => wit::types::GameMode::Creative,
        2 => wit::types::GameMode::Adventure,
        3 => wit::types::GameMode::Spectator,
        _ => wit::types::GameMode::Survival,
    }
}

/// `InteractionHand` of the wire hand id (1 = off hand).
fn hand_of(hand: u8) -> ev::Hand {
    if hand == 1 {
        ev::Hand::OffHand
    } else {
        ev::Hand::MainHand
    }
}

fn block_pos_wit(pos: BlockPos) -> wit::types::BlockPos {
    wit::types::BlockPos {
        x: pos.x,
        y: pos.y,
        z: pos.z,
    }
}

fn vec3_wit(v: Vec3) -> wit::types::Vec3 {
    wit::types::Vec3 {
        x: v.x,
        y: v.y,
        z: v.z,
    }
}

/// The `menu-kind` of an inventory menu; positions and payloads are dropped.
fn menu_kind_wit(kind: &MenuKind) -> ev::MenuKind {
    match kind {
        MenuKind::Player => ev::MenuKind::Player,
        MenuKind::Crafting { .. } => ev::MenuKind::Crafting,
        MenuKind::Chest { .. } => ev::MenuKind::Chest,
        MenuKind::Enchant { .. } => ev::MenuKind::Enchant,
        MenuKind::Anvil { .. } => ev::MenuKind::Anvil,
        MenuKind::Smithing { .. } => ev::MenuKind::Smithing,
        MenuKind::Grindstone { .. } => ev::MenuKind::Grindstone,
        MenuKind::Brewing { .. } => ev::MenuKind::Brewing,
        MenuKind::Furnace {
            kind: FurnaceKind::Furnace,
            ..
        } => ev::MenuKind::Furnace,
        MenuKind::Furnace {
            kind: FurnaceKind::BlastFurnace,
            ..
        } => ev::MenuKind::BlastFurnace,
        MenuKind::Furnace {
            kind: FurnaceKind::Smoker,
            ..
        } => ev::MenuKind::Smoker,
        MenuKind::Shulker { .. } => ev::MenuKind::Shulker,
        MenuKind::EnderChest { .. } => ev::MenuKind::EnderChest,
        // The frozen WIT has one entity-container kind; a hopper minecart is
        // still an entity-backed container for plugins.
        MenuKind::EntityChest { .. } | MenuKind::EntityHopper { .. } => ev::MenuKind::EntityChest,
        MenuKind::MountInventory { .. } => ev::MenuKind::MountInventory,
        MenuKind::Stonecutter { .. } => ev::MenuKind::Stonecutter,
        MenuKind::Loom { .. } => ev::MenuKind::Loom,
        MenuKind::Cartography { .. } => ev::MenuKind::Cartography,
        MenuKind::Gui { .. } => ev::MenuKind::Gui,
        MenuKind::TeamInventory { .. } => ev::MenuKind::TeamInventory,
        MenuKind::Merchant { .. } => ev::MenuKind::Merchant,
        MenuKind::Beacon { .. } => ev::MenuKind::Beacon,
        MenuKind::Lectern { .. } => ev::MenuKind::Lectern,
        MenuKind::Hopper { .. } => ev::MenuKind::Hopper,
        MenuKind::Dispenser { .. } => ev::MenuKind::Dispenser,
        MenuKind::Crafter { .. } => ev::MenuKind::Crafter,
        MenuKind::FreeGui { .. } => ev::MenuKind::FreeGui,
    }
}

fn gui_kind_of(menu: &beichen_menu::Menu) -> ev::GuiKind {
    match menu.kind {
        MenuKind::Gui { .. } => ev::GuiKind::Simple,
        MenuKind::FreeGui { .. } => ev::GuiKind::Free,
        MenuKind::TeamInventory { .. } => ev::GuiKind::TeamInventory,
        _ => ev::GuiKind::Other,
    }
}

/// R94: a free GUI's top grid as WIT `gui-item`s — the non-empty `locals`
/// slots, encoded the way `gui.open` decodes them (`stack_to_bytes`).
fn free_gui_items(menu: &beichen_menu::Menu) -> Vec<wit::types::GuiItem> {
    menu.locals
        .iter()
        .enumerate()
        .filter_map(|(slot, s)| {
            let stack = s.0.as_ref().filter(|stack| !stack.is_empty())?;
            Some(wit::types::GuiItem {
                slot: slot as i32,
                stack: stack_to_bytes(stack),
            })
        })
        .collect()
}

fn open_plugin_gui(server: &dyn HostOps, player: i32) -> Option<(&beichen_menu::Menu, beichen_plugin_host::GuiOwner)> {
    let menu = server.players().players.get(&player)?.open_menu.as_ref()?;
    let open = server.plugin_guis().get(player, menu.id)?;
    Some((
        menu,
        beichen_plugin_host::GuiOwner { plugin: open.plugin.clone(), instance: open.instance },
    ))
}

/// The empty `ItemStack` (air) that a zero-length `item-stack` names.
fn air_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::AIR,
        count: 0,
        patch: Default::default(),
    }
}

/// The `item-stack` view of an optional stack (`None` is the absent value).
fn opt_stack_view(stack: &Option<ItemStack>) -> Option<Vec<u8>> {
    stack.as_ref().map(stack_to_bytes)
}

/// Write a guest's optional `item-stack` back; an absent or empty value clears
/// it, undecodable bytes leave it unchanged.
fn apply_opt_stack(dst: &mut Option<ItemStack>, guest: &Option<Vec<u8>>) {
    match guest {
        None => *dst = None,
        Some(bytes) if bytes.is_empty() => *dst = None,
        Some(bytes) => {
            if let Some(stack) = stack_from_bytes(bytes) {
                *dst = Some(stack);
            }
        }
    }
}

/// Write a guest's `item-stack` back into a stack; an empty value is air,
/// undecodable bytes leave it unchanged.
fn apply_stack(dst: &mut ItemStack, guest: &[u8]) {
    if guest.is_empty() {
        *dst = air_stack();
    } else if let Some(stack) = stack_from_bytes(guest) {
        *dst = stack;
    }
}

/// The `item-stack` list view of a stack list.
fn stacks_view(stacks: &[ItemStack]) -> Vec<Vec<u8>> {
    stacks.iter().map(stack_to_bytes).collect()
}

/// Replace a stack list with a guest's, dropping air and undecodable entries.
fn apply_stacks(dst: &mut Vec<ItemStack>, guest: &[Vec<u8>]) {
    *dst = guest
        .iter()
        .filter_map(|bytes| stack_from_bytes(bytes))
        .collect();
}

/// The `(registry name, level)` view of an enchant offer list.
fn enchants_view(offers: &[EnchantOffer]) -> Vec<(String, i32)> {
    offers.iter().map(|o| (o.name.clone(), o.level)).collect()
}

/// Rebuild the offer list from a guest's `(name, level)` pairs: a pair keeps
/// the registry id of the offer it names; a name the offer did not carry is
/// dropped.
fn apply_enchants(dst: &mut Vec<EnchantOffer>, guest: &[(String, i32)]) {
    let offered = dst.clone();
    *dst = guest
        .iter()
        .filter_map(|(name, level)| {
            offered
                .iter()
                .find(|o| &o.name == name)
                .map(|o| EnchantOffer {
                    id: o.id,
                    name: o.name.clone(),
                    level: *level,
                })
        })
        .collect();
}

/// The `block-pos` list view of a block list.
fn blocks_view(blocks: &[BlockPos]) -> Vec<wit::types::BlockPos> {
    blocks.iter().map(|p| block_pos_wit(*p)).collect()
}

/// Replace a block list with a guest's.
fn apply_blocks(dst: &mut Vec<BlockPos>, guest: &[wit::types::BlockPos]) {
    *dst = guest
        .iter()
        .map(|p| BlockPos {
            x: p.x,
            y: p.y,
            z: p.z,
        })
        .collect();
}

/// The `merchant-offer` bytes of an optional offer (`None` when absent).
fn offer_view(offer: &Option<MerchantOffer>) -> Option<Vec<u8>> {
    offer.as_ref().map(|o| {
        let mut out = Vec::new();
        o.encode(&mut out);
        out
    })
}

/// Write a guest's `merchant-offer` back; an absent or empty value cancels the
/// offer, undecodable bytes leave it unchanged.
fn apply_offer(dst: &mut Option<MerchantOffer>, guest: &Option<Vec<u8>>) {
    match guest {
        Some(bytes) if !bytes.is_empty() => match MerchantOffer::decode(&mut &bytes[..]) {
            Ok(offer) => *dst = Some(offer),
            Err(e) => {
                tracing::warn!(
                    bytes_len = bytes.len(),
                    "failed to decode guest merchant-offer bytes ({e}); leaving offer unchanged"
                );
            }
        },
        _ => *dst = None,
    }
}

#[cfg(test)]
mod apply_offer_tests {
    use super::{apply_offer, offer_view};
    use mc_data::item::Item;
    use mc_protocol::item::{ItemCost, ItemStack, MerchantOffer};

    fn sample_offer(xp: i32) -> MerchantOffer {
        MerchantOffer::new(
            ItemCost {
                item: Item::from_name("minecraft:emerald").unwrap(),
                count: 1,
                components: Default::default(),
            },
            None,
            ItemStack {
                item: Item::from_name("minecraft:bread").unwrap(),
                count: 3,
                patch: Default::default(),
            },
            12,
            xp,
            0.05,
        )
    }

    #[test]
    fn apply_offer_preserves_on_decode_error_and_clears_on_empty() {
        let initial = sample_offer(5);
        let mut dst = Some(initial.clone());

        // Undecodable bytes must leave `dst` unchanged (and log a warning).
        apply_offer(&mut dst, &Some(vec![0xff, 0xff, 0xff]));
        assert_eq!(dst, Some(initial));

        // Valid encoded bytes replace `dst`.
        let updated = sample_offer(10);
        let encoded = offer_view(&Some(updated.clone())).unwrap();
        apply_offer(&mut dst, &Some(encoded));
        assert_eq!(dst, Some(updated));

        // Empty or `None` clears `dst`.
        apply_offer(&mut dst, &Some(Vec::new()));
        assert_eq!(dst, None);
        dst = Some(sample_offer(1));
        apply_offer(&mut dst, &None);
        assert_eq!(dst, None);
    }
}

thread_local! {
    /// Reusable wire-encoding scratch buffer for zero-alloc post-dispatch mutation checks.
    static CMP_SCRATCH: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[inline]
fn stack_matches_bytes(stack: &ItemStack, bytes: &[u8]) -> bool {
    if stack.count <= 0 {
        return bytes.is_empty();
    }
    CMP_SCRATCH.with_borrow_mut(|buf| {
        buf.clear();
        stack.encode(buf);
        buf.as_slice() == bytes
    })
}

#[inline]
fn opt_stack_matches_bytes(stack: &Option<ItemStack>, bytes: &Option<Vec<u8>>) -> bool {
    match (stack, bytes) {
        (None, None) => true,
        (Some(s), Some(b)) if s.count > 0 => stack_matches_bytes(s, b),
        _ => false,
    }
}

#[inline]
fn stacks_match_bytes(stacks: &[ItemStack], bytes: &[Vec<u8>]) -> bool {
    stacks.len() == bytes.len()
        && stacks
            .iter()
            .zip(bytes.iter())
            .all(|(s, b)| stack_matches_bytes(s, b))
}

#[inline]
fn enchants_match(offers: &[EnchantOffer], guest: &[(String, i32)]) -> bool {
    offers.len() == guest.len()
        && offers
            .iter()
            .zip(guest.iter())
            .all(|(o, (name, level))| o.name == *name && o.level == *level)
}

#[inline]
fn blocks_match(blocks: &[BlockPos], guest: &[wit::types::BlockPos]) -> bool {
    blocks.len() == guest.len()
        && blocks
            .iter()
            .zip(guest.iter())
            .all(|(a, b)| a.x == b.x && a.y == b.y && a.z == b.z)
}

#[inline]
fn offer_matches_bytes(offer: &Option<MerchantOffer>, guest: &Option<Vec<u8>>) -> bool {
    match (offer, guest) {
        (None, None) => true,
        (Some(o), Some(b)) => CMP_SCRATCH.with_borrow_mut(|buf| {
            buf.clear();
            o.encode(buf);
            buf.as_slice() == b.as_slice()
        }),
        _ => false,
    }
}

#[inline]
fn opt_effect_matches(
    effect: Option<&MobEffectInstance>,
    guest: &Option<wit::types::EffectSpec>,
) -> bool {
    match (effect, guest) {
        (None, None) => true,
        (Some(inst), Some(spec)) => {
            let expected_name = MobEffect::from_id(inst.effect)
                .map(|d| d.name.strip_prefix("minecraft:").unwrap_or(d.name))
                .unwrap_or("");
            spec.effect == expected_name
                && spec.duration_ticks == inst.duration
                && spec.amplifier == inst.amplifier
                && spec.ambient == inst.ambient
                && spec.show_particles == inst.visible
                && spec.show_icon == inst.show_icon
        }
        _ => false,
    }
}

impl PluginGame {
    pub fn new(inner: Option<Box<dyn GameHooks>>, mut plugins: Plugins) -> Self {
        // The compiled mode's mask is fixed for the game's life; the guests' kinds are added on top (`Plugins::listen_mask`).
        plugins.set_listen_base(inner.as_ref().map_or(EventMask::EMPTY, |g| g.listens()));
        Self {
            inner,
            plugins,
            xp_suppressed_by_guest: false,
            pending_leaves_decay: Vec::new(),
            pending_portal_create: Vec::new(),
            batch_moves_scratch: Vec::new(),
            batch_tick_ends_scratch: Vec::new(),
            pid_cache: rustc_hash::FxHashMap::default(),
        }
    }

    /// Cached hyphenated UUID string lookup for `eid` (`ET6`), eliminating repeated
    /// `Uuid::to_string()` formatting across all event dispatches.
    #[inline]
    fn pid_cached_ref(&mut self, server: &dyn HostOps, eid: i32) -> &str {
        let Some(p) = server.players().players.get(&eid) else {
            return "";
        };
        let uuid = p.identity.uuid;
        let hit = self
            .pid_cache
            .get(&eid)
            .is_some_and(|(cached_u, _)| *cached_u == uuid);
        if !hit {
            let mut buf = [0u8; 36];
            let s = uuid.hyphenated().encode_lower(&mut buf).to_owned();
            if self.pid_cache.len() > server.players().players.len().saturating_mul(2).saturating_add(16) {
                self.pid_cache.clear();
            }
            self.pid_cache.insert(eid, (uuid, s));
        }
        self.pid_cache.get(&eid).map_or("", |(_, s)| s.as_str())
    }

    #[inline]
    fn pid_cached(&mut self, server: &dyn HostOps, eid: i32) -> String {
        self.pid_cached_ref(server, eid).to_owned()
    }

    /// Resolve an eid to an `entity-ref` (cached player uuid or plain entity id).
    #[inline]
    fn eref_cached(&mut self, server: &dyn HostOps, eid: i32) -> ev::EntityRef {
        if server.players().players.contains_key(&eid) {
            ev::EntityRef::Player(self.pid_cached(server, eid))
        } else {
            ev::EntityRef::Entity(eid)
        }
    }

    /// The game-slot proxy a guest call window installs (`Plugins::window_once`): a `PluginGame`
    /// with no compiled mode and no host, whose hooks capture the events the guests listen to for delivery
    /// after the window. `listened` is the live host's enabled kinds when the window opened. The compiled mode itself
    /// is not reachable from a nested hook, so only the guests see nested events.
    pub(super) fn capture_proxy(listened: std::sync::Arc<[WitKind]>) -> Box<dyn GameHooks> {
        Box::new(Self::new(None, Plugins::capture(listened)))
    }

    /// Send one loot-table roll through the guest `loot-generate` event and
    /// apply the returned drop list.
    pub fn dispatch_loot(&mut self, server: &mut dyn HostOps, info: &mut beichen_state::hooks::LootInfo<'_>) {
        self.dispatch_loot_inner(host_ptr(server), info);
    }

    /// Hostless variant of [`Self::dispatch_loot`] for `LevelCtx`-only container
    /// and pot drops (`unpack_for_drop`, `decorated_pot::on_removed`) that have
    /// no `&mut dyn HostOps` in scope.
    pub fn dispatch_loot_no_host(&mut self, info: &mut beichen_state::hooks::LootInfo<'_>) {
        self.dispatch_loot_inner(None, info);
    }

    fn dispatch_loot_inner(&mut self, sp: HostPtr, info: &mut beichen_state::hooks::LootInfo<'_>) {
        if !self.plugins.has_enabled_handler(WitKind::LootGenerate) {
            return;
        }
        let killer = sp.and_then(|s| {
            info.killer
                .filter(|k| unsafe { s.as_ref() }.players().players.contains_key(k))
                .map(|k| self.pid_cached(unsafe { s.as_ref() }, k))
        });
        let event = Event::LootGenerate(ev::LootGenerateEvent {
            loot_table: info.table.to_string(),
            killer,
            tool: info.tool.map(super::ctx::stack_to_bytes),
            killed_by_lightning: info.killed_by_lightning,
            // R84: `Ageable.isBaby()` of the killed entity, read at the death;
            // false when the roll came from a block or a non-mob source.
            victim_is_baby: info.victim_is_baby,
            drops: info.drops.iter().map(super::ctx::stack_to_bytes).collect(),
        });
        let out = self.plugins.dispatch(sp, event, |_| {});
        if let Event::LootGenerate(e) = out {
            // A guest that returned the same number of stacks replaced the
            // list; a shorter one removed drops (`setLoot`), and an empty one
            // means "drop nothing" — all three are respected.
            let new_drops: Vec<ItemStack> = e
                .drops
                .iter()
                .filter_map(|b| super::ctx::stack_from_bytes(b))
                .collect();
            if new_drops.len() == e.drops.len() {
                *info.drops = new_drops;
            }
        }
    }

    /// Send one hopper ground pickup through the guest `hopper-pickup` event
    /// (R79) and answer the veto. The compiled mode's own hook still runs at
    /// the same `LevelCtx` call site; this half only adds the guests.
    pub fn dispatch_hopper_pickup(
        &mut self,
        server: &mut dyn HostOps,
        pos: BlockPos,
        stack: &ItemStack,
    ) -> bool {
        if !self.plugins.has_enabled_handler(WitKind::HopperPickup) {
            return true;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::HopperPickup(ev::HopperPickupEvent {
            pos: block_pos_wit(pos),
            stack: stack_to_bytes(stack),
            cancelled: false,
        });
        let out = self.plugins.dispatch(sp, event, |_| {});
        match out {
            Event::HopperPickup(e) => !e.cancelled,
            _ => true,
        }
    }
}

/// `GameMode` for the plugin bridge. Hooks not in the A2 event table are
/// pure forwarders to the wrapped mode (its behavior must survive the
/// wrap).
impl GameHooks for PluginGame {
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn listens(&self) -> EventMask {
        self.plugins.listen_mask()
    }

    fn on_join(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerJoin) {
            if let Some(g) = self.inner.as_mut() {
                g.on_join(server, player);
            }
            return;
        }
        // Replay each plugin's scoreboard models to the joiner — the
        // compiled mode's `send_mode_state` equivalent, before the guest
        // handlers run (`Meetups::on_join` expects the boards in place).
        self.plugins.replay_join(server, player);
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerJoin(ev::PlayerJoinEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_join(server, player);
            }
        });
    }

    fn on_quit(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        let uuid = server.players().players.get(&player).map(|p| p.identity.uuid);
        if let Some(uuid) = uuid {
            self.plugins.forget_personal_sidebar(uuid);
        }
        if !self.plugins.has_enabled_handler(WitKind::PlayerQuit) {
            if let Some(g) = self.inner.as_mut() {
                g.on_quit(server, player);
            }
            self.pid_cache.remove(&player);
            if let Some(uuid) = uuid {
                self.plugins.on_player_quit(uuid);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerQuit(ev::PlayerQuitEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_quit(server, player);
            }
        });
        self.pid_cache.remove(&player);
        if let Some(uuid) = uuid {
            self.plugins.on_player_quit(uuid);
        }
    }

    fn on_chat(&mut self, host: &mut dyn HostOps, player: i32, message: &mut String) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::AsyncChat) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_chat(server, player, message))
                .unwrap_or(false);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::AsyncChat(ev::AsyncChatEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            message: message.clone(),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::AsyncChat(ev) = e {
                // The mode's hook sees the low-priority handlers' text and
                // its edits land before the normal/high band.
                std::mem::swap(message, &mut ev.message);
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if g.on_chat(server, player, message) {
                        ev.cancelled = true;
                    }
                }
                std::mem::swap(message, &mut ev.message);
            }
        });
        if let Event::AsyncChat(ev) = event {
            *message = ev.message;
            return ev.cancelled;
        }
        false
    }

    fn on_command_preprocess(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        name: &mut String,
        args: &mut Vec<String>,
    ) -> bool {
        let server = host;
        if !self
            .plugins
            .has_enabled_handler(WitKind::PlayerCommandPreprocess)
        {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_command_preprocess(server, player, name, args))
                .unwrap_or(false);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerCommandPreprocess(ev::PlayerCommandPreprocessEvent {
            player: player.map(|p| self.pid_cached(unsafe { sp.unwrap().as_ref() }, p)),
            name: name.clone(),
            args: args.clone(),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerCommandPreprocess(ev) = e {
                std::mem::swap(name, &mut ev.name);
                std::mem::swap(args, &mut ev.args);
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if g.on_command_preprocess(server, player, name, args) {
                        ev.cancelled = true;
                    }
                }
                std::mem::swap(name, &mut ev.name);
                std::mem::swap(args, &mut ev.args);
            }
        });
        if let Event::PlayerCommandPreprocess(ev) = event {
            *name = ev.name;
            *args = ev.args;
            return ev.cancelled;
        }
        false
    }

    fn on_damage_committed(&mut self, host: &mut dyn HostOps, info: &DamageInfo, dealt: f32, absorbed: f32) {
        if let Some(inner) = &mut self.inner {
            inner.on_damage_committed(host, info, dealt, absorbed);
        }
        if !self.plugins.supports_damage_receipts() {
            return;
        }
        let hit = beichen_plugin_host::DamageReceipt {
            victim: self.pid_cached(host, info.victim),
            attacker: info.attacker
                .filter(|id| host.players().players.contains_key(id))
                .map(|id| self.pid_cached(host, id)),
            cause: info.cause.to_owned(),
            direct_type: info.direct_entity_type.map(str::to_owned),
            dealt,
            absorbed,
        };
        self.plugins.damage_committed(host_ptr(host), hit);
    }

    fn on_damage_ctx(&mut self, host: &mut dyn HostOps, info: &mut DamageInfo) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EntityDamage) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_damage_ctx(server, info))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::EntityDamage(ev::EntityDamageEvent {
            victim: ev::EntityRef::Player(self.pid_cached(unsafe { sp.unwrap().as_ref() }, info.victim)),
            entity_type: "minecraft:player".to_string(),
            damager: info.attacker.map(|a| self.eref_cached(unsafe { sp.unwrap().as_ref() }, a)),
            // R80: `source.getDirectEntity()` on the player-victim path too —
            // the projectile that landed (`DamageInfo.direct_eid`), none for
            // melee/fall/fire.
            direct: info.direct_eid,
            cause: info.cause.to_string(),
            amount: info.amount,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::EntityDamage(ev) = e {
                info.amount = ev.amount;
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_damage_ctx(server, info) {
                        ev.cancelled = true;
                    }
                }
                ev.amount = info.amount;
            }
        });
        if let Event::EntityDamage(ev) = event {
            info.amount = ev.amount;
            return !ev.cancelled;
        }
        true
    }

    fn on_entity_damage(
        &mut self,
        host: &mut dyn HostOps,
        eid: i32,
        entity_type: &str,
        damage_type: &str,
        damager: Option<i32>,
        direct: Option<i32>,
        amount: &mut f32,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EntityDamage) {
            return self
                .inner
                .as_mut()
                .map(|g| {
                    g.on_entity_damage(
                        server,
                        eid,
                        entity_type,
                        damage_type,
                        damager,
                        direct,
                        amount,
                    )
                })
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::EntityDamage(ev::EntityDamageEvent {
            victim: self.eref_cached(unsafe { sp.unwrap().as_ref() }, eid),
            entity_type: entity_type.to_string(),
            damager: damager.map(|d| self.eref_cached(unsafe { sp.unwrap().as_ref() }, d)),
            direct,
            cause: damage_type.to_string(),
            amount: *amount,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::EntityDamage(ev) = e {
                *amount = ev.amount;
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_entity_damage(
                        server,
                        eid,
                        entity_type,
                        damage_type,
                        damager,
                        direct,
                        amount,
                    ) {
                        ev.cancelled = true;
                    }
                }
                ev.amount = *amount;
            }
        });
        if let Event::EntityDamage(ev) = event {
            *amount = ev.amount;
            return !ev.cancelled;
        }
        true
    }

    fn on_death_ctx(&mut self, host: &mut dyn HostOps, mut info: DeathInfo) -> DeathOutcome {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerDeath) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_death_ctx(server, info))
                .unwrap_or_default();
        }
        // A death a guest call caused: wasmtime cannot re-enter the guest, so the event is captured
        // and delivered once the window closes (`Plugins::deliver_captured`), and the mode replays
        // the death from `pending_death_events` (`mode_impl.rs:1470-1495`, the guest's `on_tick`).
        // Java suppresses the vanilla line of every PLAYING death (`UhcListeners`) and
        // the replay owns the single line — outside PLAYING it prints the untouched original
        // itself (`events_death::player_death`) — so the host suppresses now instead of printing a
        // first, raw line the replay would duplicate. A compiled mode behind the guests could not
        // answer here either (its replay runs with no `DeathOutcome` and never suppresses), so it
        // keeps the vanilla line rather than losing one.
        let guest_owns_line = self.plugins.is_capture()
            && self
                .inner
                .as_ref()
                .is_none_or(|g| !g.listens().has(EventKind::DeathCtx));
        if guest_owns_line {
            info.deferred_line = true;
        }
        if self.plugins.is_capture() {
            // Fired by a guest call's hostcall: listeners get the record after that window. The
            // poll API (`extras.take-pending-deaths`) keeps the nested death it always got.
            //
            // `drops` is EMPTY on both records: `die` runs the vanilla scatter for this death
            // before the replay (`gameplay/health.rs` step 5, `Player.dropEquipment`,
            // `Player`), so the stacks are already item entities on the ground.
            // Handing them over again let a death-chest scenario sink a second copy into a chest
            // (`SafeLootScen`, `DeathLootChests.fill`).
            let event = Event::PlayerDeath(super::api::extras::parked_death_record(server, &info));
            let sp: HostPtr = host_ptr(server);
            self.plugins.dispatch(sp, event, |_| {});
            server.players_mut().pending_death_events.push(info);
            return DeathOutcome {
                suppress_drops: false,
                suppress_message: guest_owns_line,
                ..DeathOutcome::default()
            };
        }
        let event = Event::PlayerDeath(super::api::extras::death_record(server, &info));
        let sp: HostPtr = host_ptr(server);
        let mut inner_drops = None;
        let mut inner_dropped_xp = None;
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerDeath(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    let outcome = g.on_death_ctx(server, info);
                    if outcome.suppress_drops {
                        ev.keep_drops = false;
                    }
                    if outcome.suppress_message {
                        ev.show_death_message = false;
                    }
                    inner_drops = outcome.drops;
                    inner_dropped_xp = outcome.dropped_xp;
                }
            }
        });
        if let Event::PlayerDeath(ev) = event {
            return DeathOutcome {
                suppress_drops: !ev.keep_drops,
                suppress_message: !ev.show_death_message,
                drops: inner_drops,
                dropped_xp: inner_dropped_xp,
            };
        }
        DeathOutcome::default()
    }

    fn on_block_break(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: mc_data::block::BlockState,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::BlockBreak) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_block_break(server, player, pos, state))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::BlockBreak(ev::BlockBreakEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            pos: wit::types::BlockPos {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            state: block_state_string(state),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::BlockBreak(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_block_break(server, player, pos, state) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::BlockBreak(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_block_place(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: mc_data::block::BlockState,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::BlockPlace) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_block_place(server, player, pos, state))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::BlockPlace(ev::BlockPlaceEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            pos: wit::types::BlockPos {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            state: block_state_string(state),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::BlockPlace(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_block_place(server, player, pos, state) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::BlockPlace(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_block_interact(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos) -> bool {
        let server = host;
        // No face on this signature (only the faced variant has it).
        self.on_block_interact_faced(server, player, pos, 1, 0)
    }

    fn on_block_interact_faced(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        face: u8,
        hand: i32,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerInteract) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_block_interact(server, player, pos))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        // The packet's `InteractionHand` ordinal (0 main, 1 off) drives both
        // the reported item and the hand.
        let hand = if hand == 1 { 1u8 } else { 0u8 };
        let event = Event::PlayerInteract(ev::PlayerInteractEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            action: ev::InteractAction::RightClickBlock,
            pos: Some(wit::types::BlockPos {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            }),
            // `Direction` id 0..5 → the `block-face` enum.
            face: Some(block_face(face)),
            // `PlayerInteractEvent.getItem()` is the stack in the interacting
            // hand (`Inventory.getItem(hand)`, `PlayerInteractEvent`), so
            // an off-hand click reports the off-hand stack.
            item: hand_item(sp, player, hand),
            hand: Some(wit_hand(hand)),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerInteract(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_block_interact(server, player, pos) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerInteract(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    /// `PlayerInteractEvent` (LEFT_CLICK_BLOCK) on a dig start. `face` is the dig packet's face.
    fn on_block_left_click(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos, face: u8) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerInteract) {
            return true;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerInteract(ev::PlayerInteractEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            action: ev::InteractAction::LeftClickBlock,
            pos: Some(wit::types::BlockPos { x: pos.x, y: pos.y, z: pos.z }),
            face: Some(block_face(face)),
            item: hand_item(sp, player, 0),
            hand: Some(wit_hand(0)),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |_| {});
        if let Event::PlayerInteract(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    /// `RegionJobFinished`: one `region_jobs` job's outcome, observe-only.
    fn on_region_job_finished(&mut self, host: &mut dyn HostOps, job: &beichen_state::region_jobs::JobReport) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::RegionJobFinished) {
            return;
        }
        let event = Event::RegionJobFinished(ev::RegionJobFinishedEvent {
            job_id: job.job,
            owner: job.owner.to_string(),
            kind: super::api::region_jobs::wit_job_kind(job.kind),
            changed: job.changed,
            cancelled: job.cancelled,
        });
        let sp: HostPtr = host_ptr(server);
        self.plugins.dispatch(sp, event, |_| {});
    }

    fn on_item_use(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        stack: &mc_protocol::item::ItemStack,
        hand: u8,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerInteract) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_item_use(server, player, stack, hand))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerInteract(ev::PlayerInteractEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            action: ev::InteractAction::RightClickAir,
            pos: None,
            face: None,
            item: Some(stack_to_bytes(stack)),
            // The hand the `use_item` packet named (`packet.hand()` →
            // `ServerPlayerGameMode.useItem(..., hand)`,
            // `ServerGamePacketListenerImpl`): Bukkit fires one
            // `PlayerInteractEvent` per hand, so an off-hand use is
            // `Hand.OFF_HAND` — the UHC gadget gate (`getHand() == HAND`)
            // depends on it.
            hand: Some(wit_hand(hand)),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerInteract(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_item_use(server, player, stack, hand) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerInteract(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_swing(&mut self, host: &mut dyn HostOps, player: i32, stack: &ItemStack) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerAnimation) {
            if let Some(g) = self.inner.as_mut() {
                g.on_swing(server, player, stack);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerAnimation(ev::PlayerAnimationEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            item: stack_to_bytes(stack),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_swing(server, player, stack);
            }
        });
    }

    fn on_item_consume(&mut self, host: &mut dyn HostOps, player: i32, item_name: &str) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerItemConsume) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_item_consume(server, player, item_name))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerItemConsume(ev::PlayerItemConsumeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            item_name: item_name.to_string(),
            item: Vec::new(),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerItemConsume(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_item_consume(server, player, item_name) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerItemConsume(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_item_consume_stack(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        stack: &ItemStack,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerItemConsume) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_item_consume_stack(server, player, stack))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerItemConsume(ev::PlayerItemConsumeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            item_name: stack.item.name().to_string(),
            item: stack_to_bytes(stack),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerItemConsume(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_item_consume_stack(server, player, stack) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerItemConsume(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_teleport_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerTeleport) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_teleport_allowed(server, player, to))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerTeleport(ev::PlayerTeleportEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            to: wit::types::Vec3 {
                x: to.x,
                y: to.y,
                z: to.z,
            },
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerTeleport(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_teleport_allowed(server, player, to) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerTeleport(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_teleport_denied(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::TeleportDenied) {
            if let Some(g) = self.inner.as_mut() {
                g.on_teleport_denied(server, player);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::TeleportDenied(ev::TeleportDeniedEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_teleport_denied(server, player);
            }
        });
    }

    fn on_move_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let server = host;
        let hybrid = self.plugins.supports_tick_batch();
        let has_sync = if hybrid {
            self.plugins.has_unbatched_handler(WitKind::PlayerMove)
        } else {
            self.plugins.has_enabled_handler(WitKind::PlayerMove)
        };
        if !has_sync {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_move_allowed(server, player, to))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerMove(ev::PlayerMoveEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            to: wit::types::Vec3 {
                x: to.x,
                y: to.y,
                z: to.z,
            },
            cancelled: false,
        });
        let inner_cb = |e: &mut Event| {
            if let Event::PlayerMove(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_move_allowed(server, player, to) {
                        ev.cancelled = true;
                    }
                }
            }
        };
        let event = if hybrid {
            self.plugins.dispatch_unbatched_only(sp, event, inner_cb)
        } else {
            self.plugins.dispatch(sp, event, inner_cb)
        };
        if let Event::PlayerMove(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_portal(&mut self, host: &mut dyn HostOps, player: i32, portal: PortalKind) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerPortal) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_portal(server, player, portal))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerPortal(ev::PlayerPortalEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            portal: portal_kind_wit(portal),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerPortal(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_portal(server, player, portal) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerPortal(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_entity_portal(&mut self, host: &mut dyn HostOps, entity: i32, portal: PortalKind) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EntityPortal) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_entity_portal(server, entity, portal))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::EntityPortal(ev::EntityPortalEvent {
            entity,
            portal: portal_kind_wit(portal),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::EntityPortal(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_entity_portal(server, entity, portal) {
                        ev.cancelled = true;
                    }
                }
            }
        });
        if let Event::EntityPortal(ev) = event {
            return !ev.cancelled;
        }
        true
    }

    fn on_projectile_impact(
        &mut self,
        host: &mut dyn HostOps,
        projectile: i32,
        shooter: Option<i32>,
        hit_entity: Option<i32>,
        hit_block: Option<BlockPos>,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ProjectileImpact) {
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_impact(server, projectile, shooter, hit_entity, hit_block);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        self.plugins.dispatch(sp, Event::ProjectileImpact(ev::ProjectileImpactEvent {
            projectile, shooter, hit_entity, hit_block: hit_block.map(block_pos_wit),
        }), |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_impact(unsafe { sp.unwrap().as_mut() }, projectile, shooter, hit_entity, hit_block);
            }
        });
    }

    fn on_entity_action(
        &mut self,
        host: &mut dyn HostOps,
        action: beichen_state::hooks::EntityAction<'_>,
    ) -> bool {
        let server = host;
        use beichen_state::hooks::EntityAction as A;
        let kind = match action {
            A::Leash { .. } => WitKind::PlayerLeashEntity,
            A::Mount { .. } => WitKind::EntityMount,
            A::Pickup { .. } => WitKind::EntityPickupItem,
            A::Drop { .. } => WitKind::EntityDropItem,
        };
        if !self.plugins.has_enabled_handler(kind) {
            return self.inner.as_mut().is_none_or(|g| g.on_entity_action(server, action));
        }
        let event = match action {
            A::Leash { player, entity, holder, hand } => Event::PlayerLeashEntity(ev::PlayerLeashEntityEvent {
                player: self.pid_cached(server, player), entity, holder, hand: hand_of(hand), cancelled: false,
            }),
            A::Mount { entity, vehicle } => Event::EntityMount(ev::EntityMountEvent { entity, vehicle, cancelled: false }),
            A::Pickup { entity, item, stack } => Event::EntityPickupItem(ev::EntityPickupItemEvent {
                entity, item, stack: stack_to_bytes(stack), cancelled: false,
            }),
            A::Drop { entity, stack } => Event::EntityDropItem(ev::EntityDropItemEvent {
                entity, stack: stack_to_bytes(stack), cancelled: false,
            }),
        };
        let sp: HostPtr = host_ptr(server);
        let event = self.plugins.dispatch(sp, event, |e| {
            if self.inner.as_mut().is_some_and(|g| !g.on_entity_action(unsafe { sp.unwrap().as_mut() }, action)) {
                match e {
                    Event::PlayerLeashEntity(e) => e.cancelled = true,
                    Event::EntityMount(e) => e.cancelled = true,
                    Event::EntityPickupItem(e) => e.cancelled = true,
                    Event::EntityDropItem(e) => e.cancelled = true,
                    _ => {}
                }
            }
        });
        !beichen_plugin_host::events::is_cancelled(&event)
    }

    fn on_entity_remove(
        &mut self,
        host: &mut dyn HostOps,
        entity: i32,
        cause: beichen_player::entity::store::RemovalCause,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EntityRemove) {
            if let Some(inner) = self.inner.as_mut() {
                inner.on_entity_remove(server, entity, cause);
            }
            return;
        }
        let native_cause = cause;
        use beichen_player::entity::store::RemovalCause as C;
        let cause = match cause {
            C::Death => ev::EntityRemoveCause::Death,
            C::Despawn => ev::EntityRemoveCause::Despawn,
            C::Drop => ev::EntityRemoveCause::Drop,
            C::EnterBlock => ev::EntityRemoveCause::EnterBlock,
            C::Explode => ev::EntityRemoveCause::Explode,
            C::Hit => ev::EntityRemoveCause::Hit,
            C::Merge => ev::EntityRemoveCause::Merge,
            C::OutOfWorld => ev::EntityRemoveCause::OutOfWorld,
            C::Pickup => ev::EntityRemoveCause::Pickup,
            C::PlayerQuit => ev::EntityRemoveCause::PlayerQuit,
            C::Plugin => ev::EntityRemoveCause::Plugin,
            C::Transformation => ev::EntityRemoveCause::Transformation,
            C::Unload => ev::EntityRemoveCause::Unload,
            C::Discard => ev::EntityRemoveCause::Discard,
            C::DimensionChange => ev::EntityRemoveCause::DimensionChange,
        };
        let sp: HostPtr = host_ptr(server);
        self.plugins.dispatch(sp, Event::EntityRemove(ev::EntityRemoveEvent { entity, cause }), |_| {
            if let Some(inner) = self.inner.as_mut() {
                inner.on_entity_remove(unsafe { sp.unwrap().as_mut() }, entity, native_cause);
            }
        });
    }

    fn on_container_open(
        &mut self,
        host: &mut dyn HostOps,
        opener: i32,
        level: beichen_state::level::LevelId,
        pos: mc_data::math::BlockPos,
        container: &str,
        viewers: &mut Vec<i32>,
        silent: &mut bool,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ContainerOpen) {
            return;
        }
        let event = Event::ContainerOpen(ev::ContainerOpenEvent {
            opener: self.pid_cached(server, opener),
            dimension: world_of(server, level),
            pos: block_pos_wit(pos),
            container: container.to_string(),
            viewers: viewers.iter().map(|&eid| self.pid_cached(server, eid)).collect(),
            silent: false,
        });
        let sp: HostPtr = host_ptr(server);
        if let Event::ContainerOpen(answer) = self.plugins.dispatch_no_inner(sp, event) {
            // The guests name players by id: keep the candidates they left in the list.
            let server = unsafe { sp.unwrap().as_ref() };
            viewers.retain(|&eid| {
                let pid = self.pid_cached_ref(server, eid);
                answer.viewers.iter().any(|v| v == pid)
            });
            *silent = answer.silent;
        }
    }

    fn on_inventory_changed(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::InventoryChanged) {
            return;
        }
        let event = Event::InventoryChanged(ev::InventoryChangedEvent {
            player: self.pid_cached(server, player),
            changes: changes
                .iter()
                .map(|(slot, before, after)| ev::InventorySlotChange {
                    slot: *slot as i32,
                    before: opt_stack_view(&before.0).unwrap_or_default(),
                    after: opt_stack_view(&after.0).unwrap_or_default(),
                })
                .collect(),
        });
        let sp: HostPtr = host_ptr(server);
        self.plugins.dispatch(sp, event, |_| {});
    }

    fn on_ender_chest_changed(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EnderChestChanged) {
            return;
        }
        let event = Event::EnderChestChanged(ev::EnderChestChangedEvent {
            player: self.pid_cached(server, player),
            changes: changes
                .iter()
                .map(|(slot, before, after)| ev::InventorySlotChange {
                    slot: *slot as i32,
                    before: opt_stack_view(&before.0).unwrap_or_default(),
                    after: opt_stack_view(&after.0).unwrap_or_default(),
                })
                .collect(),
        });
        let sp: HostPtr = host_ptr(server);
        self.plugins.dispatch(sp, event, |_| {});
    }

    fn on_gui_click_applied(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::GuiClickApplied) {
            return;
        }
        let Some((menu, owner)) = open_plugin_gui(server, player) else { return };
        let items = free_gui_items(menu);
        let pid = self.pid_cached(server, player);
        let sp: HostPtr = host_ptr(server);
        let event = Event::GuiClickApplied(ev::GuiClickAppliedEvent {
            player: pid,
            items,
        });
        self.plugins.dispatch_with_gui(sp, event, Some(owner), |_| {});
    }

    fn on_projectile_hit(&mut self, host: &mut dyn HostOps, shooter: i32, victim: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ProjectileHit) {
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_hit(server, shooter, victim);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::ProjectileHit(ev::ProjectileHitEvent {
            shooter: Some(shooter),
            hit_entity: Some(victim),
            hit_block: None,
            item_name: String::new(),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_hit(server, shooter, victim);
            }
        });
    }

    fn on_projectile_hit_block(
        &mut self,
        host: &mut dyn HostOps,
        shooter: Option<i32>,
        pos: BlockPos,
        item_name: &str,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ProjectileHit) {
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_hit_block(server, shooter, pos, item_name);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::ProjectileHit(ev::ProjectileHitEvent {
            shooter,
            hit_entity: None,
            hit_block: Some(wit::types::BlockPos {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            }),
            item_name: item_name.to_string(),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_projectile_hit_block(server, shooter, pos, item_name);
            }
        });
    }

    fn on_inventory_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        current: Option<&ItemStack>,
        cursor: Option<&ItemStack>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::InventoryClick) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_inventory_click(server, player, current, cursor))
                .unwrap_or(true);
        }
        let mut current = current.cloned();
        let mut cursor = cursor.cloned();
        self.on_inventory_click_ctx(server, player, -999, true, 0, 0, &mut current, &mut cursor)
    }

    fn on_inventory_click_ctx(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        slot: i32,
        player_inventory: bool,
        input: i32,
        button: i8,
        current: &mut Option<ItemStack>,
        cursor: &mut Option<ItemStack>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::InventoryClick) {
            return self
                .inner
                .as_mut()
                .map(|g| {
                    g.on_inventory_click_ctx(
                        server,
                        player,
                        slot,
                        player_inventory,
                        input,
                        button,
                        current,
                        cursor,
                    )
                })
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let (click_type, hotbar_key) = click_type_of(input, button);
        // R85: the open container's kind and, for a grindstone, its own grid
        // (`event.getInventory()` — menu locals: the two inputs and the
        // result). Every other menu sends an empty grid.
        let (menu, grid) = match unsafe { sp.unwrap().as_ref() }
            .players().players
            .get(&player)
            .and_then(|p| p.open_menu.as_ref())
        {
            Some(m) => (
                menu_kind_wit(&m.kind),
                if matches!(m.kind, MenuKind::Grindstone { .. }) {
                    m.locals
                        .iter()
                        .map(|s| stack_to_bytes(&beichen_menu::slot_item(s)))
                        .collect()
                } else {
                    Vec::new()
                },
            ),
            None => (ev::MenuKind::Player, Vec::new()),
        };
        let event = Event::InventoryClick(ev::InventoryClickEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            slot,
            player_inventory,
            click_type,
            hotbar_key,
            shift: input == 1,
            current: current.as_ref().map(stack_to_bytes),
            cursor: cursor.as_ref().map(stack_to_bytes),
            cancelled: false,
            menu,
            grid,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::InventoryClick(ev) = e {
                    // `event.setCurrentItem` / `setCursor` from a LOW-band
                    // handler land in the live hand-off BEFORE the compiled mode
                    // reads the stacks (Bukkit mutates one shared `ItemStack`).
                    if !opt_stack_matches_bytes(current, &ev.current) {
                        *current = ev.current.as_deref().and_then(stack_from_bytes);
                    }
                    if !opt_stack_matches_bytes(cursor, &ev.cursor) {
                        *cursor = ev.cursor.as_deref().and_then(stack_from_bytes);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_inventory_click_ctx(
                            server,
                            player,
                            slot,
                            player_inventory,
                            input,
                            button,
                            current,
                            cursor,
                        ) {
                            ev.cancelled = true;
                        }
                    }
                    ev.current = current.as_ref().map(stack_to_bytes);
                    ev.cursor = cursor.as_ref().map(stack_to_bytes);
                }
            })
        };
        if let Event::InventoryClick(ev) = event {
            // R85: adopt the guest's rewrite of the clicked slot and cursor
            // (the hosts's merge_mutable copies `current`/`cursor`).
            if !opt_stack_matches_bytes(current, &ev.current) {
                *current = ev.current.as_deref().and_then(stack_from_bytes);
            }
            if !opt_stack_matches_bytes(cursor, &ev.cursor) {
                *cursor = ev.cursor.as_deref().and_then(stack_from_bytes);
            }
            return !ev.cancelled;
        }
        true
    }

    fn on_gui_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        slot: i32,
        input: i32,
        button: i32,
    ) -> GuiClick {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::GuiClick) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_gui_click(server, player, slot, input, button))
                .unwrap_or(GuiClick::Allow);
        }
        let (kind, items, owner) = match open_plugin_gui(server, player) {
            Some((menu, owner)) => {
                let kind = gui_kind_of(menu);
                let items = if kind == ev::GuiKind::Free { free_gui_items(menu) } else { Vec::new() };
                (kind, items, Some(owner))
            }
            None => (ev::GuiKind::Other, Vec::new(), None),
        };
        let sp: HostPtr = host_ptr(server);
        let event = Event::GuiClick(ev::GuiClickEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            slot,
            input,
            button,
            kind,
            items,
            result: GuiClickResult::Allow,
        });
        let event = self.plugins.dispatch_with_gui(sp, event, owner, |e| {
            if let Event::GuiClick(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    // Merge like any other handler: the mode's neutral
                    // answer (`Allow`) never overwrites a LOW/LOWEST band
                    // write — only a non-neutral one does.
                    match g.on_gui_click(server, player, slot, input, button) {
                        GuiClick::Cancel => ev.result = GuiClickResult::Cancel,
                        GuiClick::Close => ev.result = GuiClickResult::Close,
                        GuiClick::Allow => {}
                    }
                }
            }
        });
        if let Event::GuiClick(ev) = event {
            return match ev.result {
                GuiClickResult::Cancel => GuiClick::Cancel,
                GuiClickResult::Allow => GuiClick::Allow,
                GuiClickResult::Close => GuiClick::Close,
            };
        }
        GuiClick::Allow
    }

    fn on_respawn(&mut self, host: &mut dyn HostOps, player: i32) -> RespawnChoice {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerRespawn) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_respawn(server, player))
                .unwrap_or(RespawnChoice::Default);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerRespawn(ev::PlayerRespawnEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            respawn: ev::RespawnChoice::Default,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerRespawn(ev) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    // Neutral `Default` keeps the in-flight choice (a
                    // LOW/LOWEST band `spectate` must survive it).
                    match g.on_respawn(server, player) {
                        RespawnChoice::Default => {}
                        RespawnChoice::Spectate(v) => {
                            ev.respawn = ev::RespawnChoice::Spectate(wit::types::Vec3 {
                                x: v.x,
                                y: v.y,
                                z: v.z,
                            })
                        }
                    }
                }
            }
        });
        if let Event::PlayerRespawn(ev) = event {
            return match ev.respawn {
                ev::RespawnChoice::Default => RespawnChoice::Default,
                ev::RespawnChoice::Spectate(v) => RespawnChoice::Spectate(Vec3::new(v.x, v.y, v.z)),
            };
        }
        RespawnChoice::Default
    }

    fn duel_respawn_hook(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::DuelRespawn) {
            if let Some(g) = self.inner.as_mut() {
                g.duel_respawn_hook(server, player);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::DuelRespawn(ev::DuelRespawnEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.duel_respawn_hook(server, player);
            }
        });
    }

    fn on_health_score(&mut self, host: &mut dyn HostOps, player: i32, score: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::HealthScore) {
            if let Some(g) = self.inner.as_mut() {
                g.on_health_score(server, player, score);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::HealthScore(ev::HealthScoreEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            score,
        });
        self.plugins.dispatch(sp, event, |_| {
            let server = unsafe { sp.unwrap().as_mut() };
            if let Some(g) = self.inner.as_mut() {
                g.on_health_score(server, player, score);
            }
        });
    }

    // ---- command routing + tick/shutdown ----

    fn on_command(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        label: &str,
        args: &[String],
    ) -> (bool, String) {
        let server = host;
        let sp: HostPtr = host_ptr(server);
        // Manifest commands are offered to the owning plugin first
        // (`console_reply` capture: the output string is the lines the
        // plugin sent to `chat-target.console` during the dispatch).
        if let Some(owner) = self.plugins.owner_of(label).map(str::to_string) {
            let sender = super::player_sender(player, unsafe { sp.unwrap().as_ref() });
            let (handled, out) = self.plugins.command_to(sp, &owner, &sender, label, args);
            if handled {
                return (true, out);
            }
        }
        let server = unsafe { sp.unwrap().as_mut() };
        if let Some(g) = self.inner.as_mut() {
            return g.on_command(server, player, label, args);
        }
        (false, String::new())
    }

    fn on_tick(&mut self, host: &mut dyn HostOps) {
        let server = host;
        let sp: HostPtr = host_ptr(server);
        // R79: the leaf decays the world sim produced this tick. The queue is
        // almost always empty, so the drain costs one `Vec::is_empty` test.
        // The guest's `extra-drops` spawn at the block centre, in the level the
        // leaf decayed in.
        if !self.pending_leaves_decay.is_empty() {
            let batch = std::mem::take(&mut self.pending_leaves_decay);
            for (level, pos, state) in batch {
                if !self.plugins.has_enabled_handler(WitKind::LeavesDecay) {
                    continue;
                }
                let event = Event::LeavesDecay(ev::LeavesDecayEvent {
                    pos: block_pos_wit(pos),
                    state: block_state_string(state),
                    extra_drops: Vec::new(),
                });
                if let Event::LeavesDecay(e) = self.plugins.dispatch(sp, event, |_| {}) {
                    let server = unsafe { sp.unwrap().as_mut() };
                    for bytes in e.extra_drops {
                        if let Some(stack) = stack_from_bytes(&bytes) {
                            server.spawn_item_entity_at(level, pos, stack);
                        }
                    }
                }
            }
        }
        // R-NEW-longcat-AuditWorldDispatch: fires whose frame the compiled hook
        // allowed. The guest decides; the frame is lit here only on allow.
        if !self.pending_portal_create.is_empty() {
            let batch = std::mem::take(&mut self.pending_portal_create);
            for (level, pos, reason) in batch {
                if !self.plugins.has_enabled_handler(WitKind::PortalCreate) {
                    continue;
                }
                let event = Event::PortalCreate(ev::PortalCreateEvent {
                    pos: block_pos_wit(pos),
                    reason,
                    cancelled: false,
                });
                if let Event::PortalCreate(e) = self.plugins.dispatch(sp, event, |_| {})
                    && !e.cancelled
                {
                    let server = unsafe { sp.unwrap().as_mut() };
                    let _ = server.try_light_portal(level, pos);
                }
            }
        }
        if let Some(g) = self.inner.as_mut() {
            // Reborrow from `sp`, never from `server` again: the raw
            // pointer is the borrow that outlives this call.
            g.on_tick(unsafe { sp.unwrap().as_mut() });
        }
        // Per-tick plugin budgets + due scheduler tasks in id order.
        self.plugins.begin_tick();
        self.plugins.run_due_tasks(sp);
        // SAFETY: all guest windows are closed and the tick still owns the server.
        self.plugins.retire_disabled(unsafe { sp.unwrap().as_mut() });
    }

    fn on_shutdown(&mut self, host: &mut dyn HostOps) {
        let server = host;
        // Disable is a host-call window too: guests remove transient entities
        // and flush their stores here. A null context silently prevented every
        // guest's gameplay cleanup from running.
        // Each step is contained: a panic is logged and the stop carries on, so the caller still saves the world (`save_on_stop`).
        let plugins = &mut self.plugins;
        let sp: HostPtr = host_ptr(server);
        if let Err(msg) = beichen_fault::recoverable(|| plugins.shutdown(sp)) {
            tracing::error!("plugin shutdown panicked; the stop carries on: {msg}");
        }
        if let Some(g) = self.inner.as_mut()
            && let Err(msg) = beichen_fault::recoverable(|| g.on_shutdown(server))
        {
            tracing::error!("mode shutdown panicked; the stop carries on: {msg}");
        }
    }

    fn on_hot_save(&mut self, host: &mut dyn HostOps) -> Vec<(String, Vec<u8>)> {
        let sp: HostPtr = host_ptr(host);
        let mut out = match beichen_fault::recoverable(|| self.plugins.save_hot_restart_states(sp))
        {
            Ok(states) => states,
            Err(msg) => {
                tracing::error!("plugin on_hot_save panicked: {msg}");
                Vec::new()
            }
        };
        if let Some(g) = self.inner.as_mut() {
            match beichen_fault::recoverable(|| g.on_hot_save(host)) {
                Ok(inner_states) => out.extend(inner_states),
                Err(msg) => tracing::error!("inner mode on_hot_save panicked: {msg}"),
            }
        }
        // One sanitized, order-preserving list for both sources: WASM guest
        // entries (already capped by PluginHost) come first, then native
        // inner-mode entries; duplicate ids keep the first entry, oversized
        // / excess blobs are dropped. Bounds a native inner mode that
        // returns unbounded state exactly like a misbehaving guest.
        beichen_plugin_host::sanitize_plugin_hot_states(out)
    }

    fn on_hot_restore(&mut self, host: &mut dyn HostOps, states: &[(String, Vec<u8>)]) {
        if states.is_empty() {
            return;
        }
        // Sanitize once so the WASM host and the native inner mode see the
        // same bounded, deduplicated pairs (first entry per plugin wins).
        let states = beichen_plugin_host::sanitize_plugin_hot_states(states.to_vec());
        if states.is_empty() {
            return;
        }
        let sp: HostPtr = host_ptr(host);
        if let Err(msg) = beichen_fault::recoverable(|| {
            self.plugins.restore_hot_restart_states(sp, &states)
        }) {
            tracing::error!("plugin on_hot_restore panicked: {msg}");
        }
        if let Some(g) = self.inner.as_mut()
            && let Err(msg) = beichen_fault::recoverable(|| g.on_hot_restore(host, &states))
        {
            tracing::error!("inner mode on_hot_restore panicked: {msg}");
        }
    }

    // ---- pure forwarders (the wrapped mode must keep its behavior) ----

    fn on_gamemode_change(&mut self, host: &mut dyn HostOps, player: i32, mode: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::GameModeChange) {
            if let Some(g) = self.inner.as_mut() {
                g.on_gamemode_change(server, player, mode);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::GameModeChange(ev::GameModeChangeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            mode: game_mode_wit(mode),
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_gamemode_change(unsafe { sp.unwrap().as_mut() }, player, mode);
            }
        });
    }

    fn on_death(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if let Some(g) = self.inner.as_mut() {
            g.on_death(server, player);
        }
    }

    fn on_damage(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        let server = host;
        self.inner
            .as_mut()
            .map(|g| g.on_damage(server, player, amount))
            .unwrap_or(true)
    }

    fn on_attack(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Attack) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_attack(server, player, target))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Attack(ev::AttackEvent {
            attacker: player,
            target,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::Attack(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_attack(server, player, target) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::Attack(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_custom_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        id: &str,
        payload: Option<&mc_nbt::Compound>,
    ) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::DialogResponse) {
            let sp: HostPtr = host_ptr(server);
            // The client merges the dialog's inputs into the click payload as
            // a compound of `key → value`; flatten the scalars to strings
            // (`DialogResponseView.getText(key)`), which is all the plugin
            // reads.
            let inputs: Vec<(String, String)> = payload
                .map(|c| {
                    c.iter()
                        .filter_map(|(k, v)| {
                            let text = match v {
                                mc_nbt::Tag::String(s) => s.clone(),
                                mc_nbt::Tag::Byte(b) => b.to_string(),
                                mc_nbt::Tag::Short(i) => i.to_string(),
                                mc_nbt::Tag::Int(i) => i.to_string(),
                                mc_nbt::Tag::Long(i) => i.to_string(),
                                mc_nbt::Tag::Float(f) => f.to_string(),
                                mc_nbt::Tag::Double(f) => f.to_string(),
                                _ => return None,
                            };
                            Some((k.to_string(), text))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let event = Event::DialogResponse(ev::DialogResponseEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
                action_id: id.to_string(),
                // The wire action carries no button index; the plugin routes
                // on the action id alone.
                slot: -1,
                inputs,
            });
            self.plugins.dispatch(sp, event, |_| {});
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_custom_click(server, player, id, payload);
        }
    }

    fn on_resource_pack_status(&mut self, host: &mut dyn HostOps, player: i32, id: uuid::Uuid, action: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::ResourcePackStatus) {
            let sp: HostPtr = host_ptr(server);
            if let Some(status) = resource_pack_status(action) {
                let event = Event::ResourcePackStatus(ev::ResourcePackStatusEvent {
                    player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
                    id: id.to_string(),
                    status,
                });
                self.plugins.dispatch(sp, event, |_| {});
            }
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_resource_pack_status(server, player, id, action);
        }
    }

    fn on_plugin_message(&mut self, host: &mut dyn HostOps, player: i32, channel: &str, data: &[u8]) {
        let server = host;
        if self.plugins.channel_listened(channel) && self.plugins.has_enabled_handler(WitKind::PluginMessage) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::PluginMessage(ev::PluginMessageEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
                channel: channel.to_owned(),
                data: data.to_vec(),
            });
            self.plugins.dispatch(sp, event, |_| {});
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_plugin_message(server, player, channel, data);
        }
    }

    fn on_regain_health(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::RegainHealth) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_regain_health(server, player, amount))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::RegainHealth(ev::RegainHealthEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            amount,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::RegainHealth(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_regain_health(server, player, amount) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::RegainHealth(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_food_level_change(&mut self, host: &mut dyn HostOps, player: i32, level: &mut i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::FoodLevelChange) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_food_level_change(server, player, level))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let base = *level;
        let event = Event::FoodLevelChange(ev::FoodLevelChangeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            level: base,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::FoodLevelChange(r) = e {
                if r.level != base {
                    *level = r.level;
                }
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_food_level_change(server, player, level) {
                        r.cancelled = true;
                    }
                }
                r.level = *level;
            }
        });
        if let Event::FoodLevelChange(r) = event {
            if r.level != *level {
                *level = r.level;
            }
            return !r.cancelled;
        }
        true
    }

    fn on_potion_effect(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        action: PotionEffectAction,
        mut effect: Option<&mut MobEffectInstance>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PotionEffect) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_potion_effect(server, player, action, effect))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PotionEffect(ev::PotionEffectEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            action: potion_action(action),
            effect: effect.as_deref().map(effect_spec_of),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::PotionEffect(r) = e {
                    if !opt_effect_matches(effect.as_deref(), &r.effect) {
                        if let (Some(inst), Some(spec)) = (effect.as_deref_mut(), r.effect.as_ref()) {
                            apply_effect_spec(inst, spec);
                        }
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_potion_effect(server, player, action, effect.as_deref_mut()) {
                            r.cancelled = true;
                        }
                    }
                    r.effect = effect.as_deref().map(effect_spec_of);
                }
            })
        };
        if let Event::PotionEffect(r) = event {
            if !opt_effect_matches(effect.as_deref(), &r.effect) {
                if let (Some(inst), Some(spec)) = (effect.as_deref_mut(), r.effect.as_ref()) {
                    apply_effect_spec(inst, spec);
                }
            }
            return !r.cancelled;
        }
        true
    }

    fn on_craft_item(&mut self, host: &mut dyn HostOps, player: i32, result: &mut ItemStack) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::CraftItem) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_craft_item(server, player, result))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::CraftItem(ev::CraftItemEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            result: stack_to_bytes(result),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::CraftItem(r) = e {
                    if !stack_matches_bytes(result, &r.result) {
                        apply_stack(result, &r.result);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_craft_item(server, player, result) {
                            r.cancelled = true;
                        }
                    }
                    r.result = stack_to_bytes(result);
                }
            })
        };
        if let Event::CraftItem(r) = event {
            if !stack_matches_bytes(result, &r.result) {
                apply_stack(result, &r.result);
            }
            return !r.cancelled;
        }
        true
    }

    fn on_enchant_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        table: BlockPos,
        cost: i32,
        button: i32,
        enchants: &mut Vec<EnchantOffer>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EnchantItem) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_enchant_item(server, player, table, cost, button, enchants))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::EnchantItem(ev::EnchantItemEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            table: block_pos_wit(table),
            cost,
            button,
            enchants: enchants_view(enchants),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::EnchantItem(r) = e {
                    if !enchants_match(enchants, &r.enchants) {
                        apply_enchants(enchants, &r.enchants);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_enchant_item(server, player, table, cost, button, enchants) {
                            r.cancelled = true;
                        }
                    }
                    r.enchants = enchants_view(enchants);
                }
            })
        };
        if let Event::EnchantItem(r) = event {
            if !enchants_match(enchants, &r.enchants) {
                apply_enchants(enchants, &r.enchants);
            }
            return !r.cancelled;
        }
        true
    }

    fn on_enchant_offers(
        &mut self,
        host: &mut dyn HostOps,
        offers: &[EnchantPreviewOffer],
    ) -> Vec<bool> {
        let mut verdicts = self
            .inner
            .as_mut()
            .map(|g| g.on_enchant_offers(host, offers))
            .unwrap_or_else(|| vec![true; offers.len()]);
        let wit_offers: Vec<beichen_plugin_host::EnchantPreviewOffer> = offers
            .iter()
            .map(|o| beichen_plugin_host::EnchantPreviewOffer {
                shelves: o.shelves,
                hint: o.hint.clone(),
            })
            .collect();
        let guest = self
            .plugins
            .enchant_offers_allowed(host_ptr(host), &wit_offers);
        for (slot, verdict) in verdicts.iter_mut().zip(guest.iter()) {
            if !*verdict {
                *slot = false;
            }
        }
        verdicts
    }

    fn on_lunge_cooldown(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        level: i32,
    ) -> i32 {
        let inner_cd = self
            .inner
            .as_mut()
            .map(|g| g.on_lunge_cooldown(host, player, level))
            .unwrap_or(0)
            .max(0);
        if !self.plugins.any_supports_lunge_cooldown() {
            return inner_cd;
        }
        let pid = self.pid_cached(host, player);
        let guest_cd = self
            .plugins
            .lunge_cooldown(host_ptr(host), &pid, level)
            .max(0);
        inner_cd.max(guest_cd)
    }

    fn on_prepare_anvil(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        result: &mut Option<ItemStack>,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PrepareAnvil) {
            if let Some(g) = self.inner.as_mut() {
                g.on_prepare_anvil(server, player, result);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        // R87: `event.getInventory().getFirstItem()` / `getSecondItem()` —
        // the anvil menu's locals 0 and 1, as `AnvilMenu.createResult` holds
        // them when the output is recomputed.
        let inputs: Vec<Vec<u8>> = unsafe { sp.unwrap().as_ref() }
            .players().players
            .get(&player)
            .and_then(|p| p.open_menu.as_ref())
            .filter(|m| matches!(m.kind, MenuKind::Anvil { .. }))
            .map(|m| {
                m.locals
                    .iter()
                    .take(2)
                    .map(|s| stack_to_bytes(&beichen_menu::slot_item(s)))
                    .collect()
            })
            .unwrap_or_default();
        let event = Event::PrepareAnvil(ev::PrepareAnvilEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            result: opt_stack_view(result),
            inputs,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::PrepareAnvil(r) = e {
                    if !opt_stack_matches_bytes(result, &r.result) {
                        apply_opt_stack(result, &r.result);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        g.on_prepare_anvil(server, player, result);
                    }
                    r.result = opt_stack_view(result);
                }
            })
        };
        if let Event::PrepareAnvil(r) = event {
            if !opt_stack_matches_bytes(result, &r.result) {
                apply_opt_stack(result, &r.result);
            }
        }
    }

    fn on_pickup_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        item: i32,
        stack: &mut ItemStack,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PickupItem) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_pickup_item(server, player, item, stack))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PickupItem(ev::PickupItemEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            item,
            stack: stack_to_bytes(stack),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::PickupItem(r) = e {
                    if !stack_matches_bytes(stack, &r.stack) {
                        apply_stack(stack, &r.stack);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_pickup_item(server, player, item, stack) {
                            r.cancelled = true;
                        }
                    }
                    r.stack = stack_to_bytes(stack);
                }
            })
        };
        if let Event::PickupItem(r) = event {
            if !stack_matches_bytes(stack, &r.stack) {
                apply_stack(stack, &r.stack);
            }
            return !r.cancelled;
        }
        true
    }

    fn on_pickup_arrow(&mut self, host: &mut dyn HostOps, player: i32, arrow: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PlayerPickupArrow) {
            return self.inner.as_mut().map(|g| g.on_pickup_arrow(server, player, arrow)).unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PlayerPickupArrow(ev::PlayerPickupArrowEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            arrow,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PlayerPickupArrow(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_pickup_arrow(server, player, arrow) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::PlayerPickupArrow(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_drop_item(&mut self, host: &mut dyn HostOps, player: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::DropItem) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_drop_item(server, player))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::DropItem(ev::DropItemEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::DropItem(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_drop_item(server, player) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::DropItem(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_explode(
        &mut self,
        host: &mut dyn HostOps,
        center: Vec3,
        source: Option<i32>,
        blocks: &mut Vec<BlockPos>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Explode) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_explode(server, center, source, blocks))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Explode(ev::ExplodeEvent {
            center: vec3_wit(center),
            source,
            blocks: blocks_view(blocks),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::Explode(r) = e {
                    if !blocks_match(blocks, &r.blocks) {
                        apply_blocks(blocks, &r.blocks);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_explode(server, center, source, blocks) {
                            r.cancelled = true;
                        }
                    }
                    r.blocks = blocks_view(blocks);
                }
            })
        };
        if let Event::Explode(r) = event {
            if !blocks_match(blocks, &r.blocks) {
                apply_blocks(blocks, &r.blocks);
            }
            return !r.cancelled;
        }
        true
    }

    fn on_potion_splash(&mut self, host: &mut dyn HostOps, thrower: Option<i32>, pos: Vec3) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PotionSplash) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_potion_splash(server, thrower, pos))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PotionSplash(ev::PotionSplashEvent {
            thrower,
            pos: vec3_wit(pos),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::PotionSplash(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_potion_splash(server, thrower, pos) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::PotionSplash(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_item_held(&mut self, host: &mut dyn HostOps, player: i32, slot: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ItemHeld) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_item_held(server, player, slot))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::ItemHeld(ev::ItemHeldEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            slot,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::ItemHeld(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_item_held(server, player, slot) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::ItemHeld(r) = event {
            return !r.cancelled;
        }
        true
    }

    // ---- combat telemetry (`EventKind::CombatTelemetry`, 2.3.99-2.3.101-B).
    // R78 (WIT-D2): each seam also dispatches its observe-only guest event at
    // the same point, then forwards to the wrapped mode.

    fn on_hotbar_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::HotbarPacket) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::HotbarPacket(ev::HotbarPacketEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            });
            if let Some(g) = self.inner.as_mut() {
                self.plugins.dispatch(sp, event, |_| g.on_hotbar_packet(unsafe { sp.unwrap().as_mut() }, player));
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_hotbar_packet(server, player);
        }
    }

    fn on_client_tick_end(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        let hybrid = self.plugins.supports_tick_batch();
        let has_sync = if hybrid {
            self.plugins.has_unbatched_handler(WitKind::ClientTickEnd)
        } else {
            self.plugins.has_enabled_handler(WitKind::ClientTickEnd)
        };
        if has_sync {
            let sp: HostPtr = host_ptr(server);
            let event = Event::ClientTickEnd(ev::ClientTickEndEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            });
            if let Some(g) = self.inner.as_mut() {
                let inner_cb = |_: &mut Event| g.on_client_tick_end(unsafe { sp.unwrap().as_mut() }, player);
                if hybrid {
                    self.plugins.dispatch_unbatched_only(sp, event, inner_cb);
                } else {
                    self.plugins.dispatch(sp, event, inner_cb);
                }
            } else if hybrid {
                self.plugins.dispatch_no_inner_unbatched_only(sp, event);
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_client_tick_end(server, player);
        }
    }

    fn on_attack_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::AttackPacket) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::AttackPacket(ev::AttackPacketEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            });
            if let Some(g) = self.inner.as_mut() {
                self.plugins.dispatch(sp, event, |_| g.on_attack_packet(unsafe { sp.unwrap().as_mut() }, player));
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_attack_packet(server, player);
        }
    }

    fn on_slot_change(&mut self, host: &mut dyn HostOps, player: i32, from: i32, to: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::AppliedSlotChange) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::AppliedSlotChange(ev::AppliedSlotChangeEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
                from,
                to,
            });
            if let Some(g) = self.inner.as_mut() {
                self.plugins.dispatch(sp, event, |_| g.on_slot_change(unsafe { sp.unwrap().as_mut() }, player, from, to));
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_slot_change(server, player, from, to);
        }
    }

    fn on_pvp_hit(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::PvpHit) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::PvpHit(ev::PvpHitEvent {
                attacker: self.pid_cached(unsafe { sp.unwrap().as_ref() }, attacker),
                victim: self.pid_cached(unsafe { sp.unwrap().as_ref() }, victim),
            });
            if let Some(g) = self.inner.as_mut() {
                self.plugins.dispatch(sp, event, |_| g.on_pvp_hit(unsafe { sp.unwrap().as_mut() }, attacker, victim));
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_pvp_hit(server, attacker, victim);
        }
    }

    fn on_shield_disarm(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::ShieldDisarm) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::ShieldDisarm(ev::ShieldDisarmEvent {
                attacker: self.pid_cached(unsafe { sp.unwrap().as_ref() }, attacker),
                victim: self.pid_cached(unsafe { sp.unwrap().as_ref() }, victim),
            });
            if let Some(g) = self.inner.as_mut() {
                self.plugins.dispatch(sp, event, |_| g.on_shield_disarm(unsafe { sp.unwrap().as_mut() }, attacker, victim));
            } else {
                self.plugins.dispatch_no_inner(sp, event);
            }
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_shield_disarm(server, attacker, victim);
        }
    }

    /// A landed melee hit (`CustomItemManager.onPlayerDamageEntity`). Observe
    /// only; `target` may name a player or a mob.
    fn on_melee_hit(
        &mut self,
        host: &mut dyn HostOps,
        attacker: i32,
        target: i32,
        critical: bool,
        final_damage: f32,
    ) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::MeleeHit) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::MeleeHit(ev::MeleeHitEvent {
                attacker: self.pid_cached(unsafe { sp.unwrap().as_ref() }, attacker),
                target,
                critical,
                final_damage,
            });
            self.plugins.dispatch(sp, event, |_| {
                if let Some(g) = self.inner.as_mut() {
                    g.on_melee_hit(unsafe { sp.unwrap().as_mut() }, attacker, target, critical, final_damage);
                }
            });
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_melee_hit(server, attacker, target, critical, final_damage);
        }
    }

    /// `ProjectileHitEvent` against a fireball (`Fireball.onHit`,
    /// `Fireball`). Observe-only.
    fn on_fireball_hit(&mut self, host: &mut dyn HostOps, fireball: i32) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::FireballHit) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::FireballHit(ev::FireballHitEvent {
                fireball,
                cancelled: false,
            });
            self.plugins.dispatch(sp, event, |_| {
                if let Some(g) = self.inner.as_mut() {
                    g.on_fireball_hit(unsafe { sp.unwrap().as_mut() }, fireball);
                }
            });
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_fireball_hit(server, fireball);
        }
    }

    /// `ProjectileLaunchEvent` for a player-owned projectile (`entities::notify_projectile_launch`).
    /// Observe-only.
    fn on_projectile_launch(&mut self, host: &mut dyn HostOps, projectile: i32, shooter: i32, kind: &str) {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::ProjectileLaunch) {
            let shooter_uuid = server.players().players.get(&shooter).map(|p| p.identity.uuid.to_string()).unwrap_or_default();
            let sp: HostPtr = host_ptr(server);
            let event = Event::ProjectileLaunch(ev::ProjectileLaunchEvent {
                projectile,
                shooter: shooter_uuid,
                kind: kind.to_string(),
            });
            self.plugins.dispatch(sp, event, |_| {
                if let Some(g) = self.inner.as_mut() {
                    g.on_projectile_launch(unsafe { sp.unwrap().as_mut() }, projectile, shooter, kind);
                }
            });
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_projectile_launch(server, projectile, shooter, kind);
        }
    }

    /// `ExplosionPrimeEvent` (`LargeFireball.onHit`, `LargeFireball`)
    /// — `None` cancels the explosion, else the `(radius, fire)` it uses.
    fn on_explosion_prime(
        &mut self,
        host: &mut dyn HostOps,
        fireball: i32,
        radius: f32,
        fire: bool,
    ) -> Option<(f32, bool)> {
        let server = host;
        if self.plugins.has_enabled_handler(WitKind::ExplosionPrime) {
            let sp: HostPtr = host_ptr(server);
            let event = Event::ExplosionPrime(ev::ExplosionPrimeEvent {
                fireball,
                radius,
                fire,
                cancelled: false,
            });
            let mut answer = Some((radius, fire));
            let event = self.plugins.dispatch(sp, event, |e| {
                let (mut radius, mut fire) = answer.unwrap_or((radius, fire));
                if let Event::ExplosionPrime(r) = e {
                    // The handler may have set any f32: NaN or infinity is ignored (the radius stays what the previous
                    // handler or vanilla chose) and a finite value is capped (`plugin_explosion_power`).
                    radius = super::api::entity::plugin_explosion_power(r.radius).unwrap_or(radius);
                    fire = r.fire;
                }
                let outcome = self.inner.as_mut().and_then(|g| {
                    g.on_explosion_prime(unsafe { sp.unwrap().as_mut() }, fireball, radius, fire)
                });
                answer = outcome;
                if let Event::ExplosionPrime(r) = e {
                    match outcome {
                        Some((ar, af)) => {
                            r.radius = ar;
                            r.fire = af;
                        }
                        None => r.cancelled = true,
                    }
                }
            });
            if let Event::ExplosionPrime(r) = event {
                return if r.cancelled {
                    None
                } else {
                    Some((r.radius, r.fire))
                };
            }
            return answer;
        }
        self.inner
            .as_mut()
            .and_then(|g| g.on_explosion_prime(server, fireball, radius, fire))
    }

    fn on_loot(&mut self, mut info: beichen_state::hooks::LootInfo<'_>) {
        if let Some(g) = self.inner.as_mut() {
            g.on_loot(beichen_state::hooks::LootInfo {
                table: info.table,
                killer: info.killer,
                tool: info.tool,
                killed_by_lightning: info.killed_by_lightning,
                victim_is_baby: info.victim_is_baby,
                drops: info.drops,
            });
        }
        // Hostless container/pot unpack paths (`LevelCtx::drop_block_entity_contents`,
        // `decorated_pot::on_removed`) have no `&mut dyn HostOps` and do not follow
        // up with `on_loot_with_host`. Dispatch to WASM guests directly for non-block
        // and non-entity tables (player block breaks and mob deaths immediately follow
        // `on_loot` with `on_loot_with_host` carrying live `HostOps` + `tool`/`killer`).
        if !info.table.starts_with("minecraft:blocks/")
            && !info.table.starts_with("minecraft:entities/")
        {
            self.dispatch_loot_no_host(&mut info);
        }
    }

    /// `LeavesDecayEvent` — forwarded to the compiled mode, and queued for the
    /// guest (R79, R-NEW-longcat-AuditWorldDispatch). The hook carries no
    /// `Server`, so the guest dispatch happens at the next `on_tick`, in the
    /// same tick as the decay; the guest's `extra-drops` spawn there.
    fn on_leaves_decay(&mut self, info: beichen_state::hooks::LeavesDecayInfo<'_>) {
        if self.plugins.has_enabled_handler(WitKind::LeavesDecay) {
            self.pending_leaves_decay
                .push((info.level, info.pos, info.state));
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_leaves_decay(info);
        }
    }

    fn on_item_spawn(
        &mut self,
        host: &mut dyn HostOps,
        level: LevelId,
        pos: Vec3,
        stack: &mut ItemStack,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ItemSpawn) {
            if let Some(g) = self.inner.as_mut() {
                g.on_item_spawn(server, level, pos, stack);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::ItemSpawn(ev::ItemSpawnEvent {
            world: world_of(unsafe { sp.unwrap().as_ref() }, level),
            pos: vec3_wit(pos),
            stack: stack_to_bytes(stack),
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::ItemSpawn(r) = e {
                    if !stack_matches_bytes(stack, &r.stack) {
                        apply_stack(stack, &r.stack);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        g.on_item_spawn(server, level, pos, stack);
                    }
                    r.stack = stack_to_bytes(stack);
                }
            })
        };
        if let Event::ItemSpawn(r) = event {
            if !stack_matches_bytes(stack, &r.stack) {
                apply_stack(stack, &r.stack);
            }
        }
    }

    fn on_item_damage(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        item_name: &str,
        amount: i32,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::ItemDamage) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_item_damage(server, player, item_name, amount))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::ItemDamage(ev::ItemDamageEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            item_name: item_name.to_string(),
            amount,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::ItemDamage(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_item_damage(server, player, item_name, amount) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::ItemDamage(r) = event {
            return !r.cancelled;
        }
        true
    }

    /// `EntityDeathEvent` (non-player) — the guest `entity-death` event. `mobs::die` fires this once
    /// per death, before the drops spawn, with the pre-scatter list and the credited killer. The guest
    /// may replace `drops` (applied only when it changed the list) and zero `dropped-experience`
    /// (`setDroppedExp(0)`); that verdict waits for [`GameMode::on_entity_death`], which `die` calls
    /// later in the same death.
    fn on_mob_death(
        &mut self,
        host: &mut dyn HostOps,
        eid: i32,
        entity_type: &str,
        killer: Option<i32>,
        drops: &mut Vec<ItemStack>,
    ) {
        let server = host;
        /// `entity-death-event.dropped-experience` before the award is rolled (see `events.wit`).
        const ENTITY_DEATH_XP_UNROLLED: i32 = -1;
        self.xp_suppressed_by_guest = false;
        if !self.plugins.has_enabled_handler(WitKind::EntityDeath) {
            if let Some(g) = self.inner.as_mut() {
                g.on_mob_death(server, eid, entity_type, killer, drops);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let (pos, killer_pid) = {
            let server = unsafe { sp.unwrap().as_ref() };
            let pos = server
                .entity_of(eid)
                .map(|e| e.feet_pos())
                .unwrap_or(Vec3::ZERO);
            let killer_pid = killer
                .filter(|k| server.players().players.contains_key(k))
                .map(|k| self.pid_cached(server, k));
            (pos, killer_pid)
        };
        let event = Event::EntityDeath(ev::EntityDeathEvent {
            victim: eid,
            entity_type: entity_type.to_string(),
            killer: killer_pid,
            // The damage type is not passed to the mob-death hook.
            cause: String::new(),
            pos: ev::Vec3 {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            dropped_experience: ENTITY_DEATH_XP_UNROLLED,
            drops: stacks_view(drops),
        });
        // Guests in the early bands run before the compiled hook, which appends its scenario
        // drops after any replacement; late-band guests see the compiled hook's result.
        let out = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::EntityDeath(r) = e {
                    if !stacks_match_bytes(drops, &r.drops) {
                        apply_stacks(drops, &r.drops);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        g.on_mob_death(server, eid, entity_type, killer, drops);
                    }
                    r.drops = stacks_view(drops);
                }
            })
        };
        if let Event::EntityDeath(r) = out {
            if !stacks_match_bytes(drops, &r.drops) {
                apply_stacks(drops, &r.drops);
            }
            self.xp_suppressed_by_guest = r.dropped_experience == 0;
        }
    }

    /// `EntityDeathEvent` (non-player) — the experience gate. The guest event already went out in
    /// [`Self::on_mob_death`] earlier in this death; its `dropped-experience = 0` suppresses the award.
    fn on_entity_death(&mut self, host: &mut dyn HostOps, eid: i32, kind: &str) -> bool {
        let server = host;
        let inner = self
            .inner
            .as_mut()
            .map(|g| g.on_entity_death(server, eid, kind))
            .unwrap_or(true);
        let guest_suppressed = std::mem::take(&mut self.xp_suppressed_by_guest);
        inner && !guest_suppressed
    }

    fn on_block_drop_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: mc_data::block::BlockState,
        drops: &mut Vec<ItemStack>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::BlockDropItem) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_block_drop_item(server, player, pos, state, drops))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::BlockDropItem(ev::BlockDropItemEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            pos: block_pos_wit(pos),
            state: block_state_string(state),
            drops: stacks_view(drops),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::BlockDropItem(r) = e {
                    if !stacks_match_bytes(drops, &r.drops) {
                        apply_stacks(drops, &r.drops);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_block_drop_item(server, player, pos, state, drops) {
                            r.cancelled = true;
                        }
                    }
                    r.drops = stacks_view(drops);
                }
            })
        };
        if let Event::BlockDropItem(r) = event {
            if !stacks_match_bytes(drops, &r.drops) {
                apply_stacks(drops, &r.drops);
            }
            return !r.cancelled;
        }
        true
    }

    /// `BlockBreakEvent.getExpToDrop()` (`ServerPlayerGameMode.destroyBlock`,
    /// Paper patch #9). `xp` starts none (vanilla); `some(n)` from a guest or
    /// from the wrapped mode replaces the vanilla amount.
    fn on_block_break_exp(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: mc_data::block::BlockState,
    ) -> Option<i32> {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::BlockBreakExp) {
            return self
                .inner
                .as_mut()
                .and_then(|g| g.on_block_break_exp(server, player, pos, state));
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::BlockBreakExp(ev::BlockBreakExpEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            pos: block_pos_wit(pos),
            state: block_state_string(state),
            xp: None,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::BlockBreakExp(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                let inner_xp = self
                    .inner
                    .as_mut()
                    .and_then(|g| g.on_block_break_exp(server, player, pos, state));
                if inner_xp.is_some() {
                    r.xp = inner_xp;
                }
            }
        });
        match event {
            Event::BlockBreakExp(r) => r.xp,
            _ => None,
        }
    }

    fn on_creature_spawn(
        &mut self,
        host: &mut dyn HostOps,
        level: beichen_state::level::LevelId,
        mob: &str,
        pos: Vec3,
        reason: &str,
    ) -> bool {
        let server = host;
        let inner = self
            .inner
            .as_mut()
            .map(|g| g.on_creature_spawn(server, level, mob, pos, reason));
        if !self.plugins.has_enabled_handler(WitKind::CreatureSpawn) {
            return inner.unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::CreatureSpawn(ev::CreatureSpawnEvent {
            // The level the creature is born into, the same dimension id
            // `ItemSpawnEvent` carries: the guest's lobby veto keys on it.
            world: world_of(unsafe { sp.unwrap().as_ref() }, level),
            entity_type: mob.to_string(),
            reason: spawn_reason(reason),
            pos: ev::Vec3 {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            cancelled: false,
        });
        let out = self.plugins.dispatch(sp, event, |_| {});
        if let Event::CreatureSpawn(e) = out {
            // `event.setCancelled(true)` refuses the spawn; a guest cannot
            // force one the compiled mode already vetoed.
            if e.cancelled {
                return false;
            }
        }
        inner.unwrap_or(true)
    }

    fn on_advancement(&mut self, host: &mut dyn HostOps, player: i32, advancement: &str) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Advancement) {
            if let Some(g) = self.inner.as_mut() {
                g.on_advancement(server, player, advancement);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Advancement(ev::AdvancementEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            advancement: advancement.to_string(),
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_advancement(unsafe { sp.unwrap().as_mut() }, player, advancement);
            }
        });
    }

    /// R132: read the name the guest published before this announcement, while the guest that published it is enabled.
    fn advancement_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        let server = host;
        server
            .players().players
            .get(&player)
            .and_then(|p| {
                live_advancement_name(p.advancement_name.as_ref(), p.advancement_guest.as_deref(), |g| self.plugins.guest_enabled(g))
            })
            .or_else(|| {
                self.inner
                    .as_ref()
                    .and_then(|g| g.advancement_name(server, player))
            })
    }

    /// The chat-type name argument. The guest cannot answer
    /// `GameMode::chat_name` (the hook takes `&self` and never re-enters wasm),
    /// so it publishes the value through `player.set-chat-name` from its
    /// `async-chat` handler — every delivered line's sender is stamped before
    /// the host reads this. A guest that never publishes leaves the record
    /// empty and the wrapped mode's own answer stands, so a compiled mode
    /// behind the bridge keeps its behaviour.
    fn chat_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        let server = host;
        server
            .players().players
            .get(&player)
            .and_then(|p| p.chat_name.clone())
            .or_else(|| {
                self.inner
                    .as_ref()
                    .and_then(|g| g.chat_name(server, player))
            })
    }

    fn on_villager_interact(&mut self, host: &mut dyn HostOps, player: i32, villager: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::VillagerInteract) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_villager_interact(server, player, villager))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::VillagerInteract(ev::VillagerInteractEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            villager,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::VillagerInteract(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_villager_interact(server, player, villager) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::VillagerInteract(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_trade(&mut self, host: &mut dyn HostOps, player: i32) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Trade) {
            if let Some(g) = self.inner.as_mut() {
                g.on_trade(server, player);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Trade(ev::TradeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_trade(unsafe { sp.unwrap().as_mut() }, player);
            }
        });
    }

    /// `VillagerAcquireTradeEvent` (`AbstractVillager.tryAcquireTrade`). The
    /// offer is mutable: a guest's none or empty value cancels it.
    fn on_villager_acquire_trade(
        &mut self,
        host: &mut dyn HostOps,
        villager: i32,
        info: AcquireTradeInfo<'_>,
    ) {
        let server = host;
        if !self
            .plugins
            .has_enabled_handler(WitKind::VillagerAcquireTrade)
        {
            if let Some(g) = self.inner.as_mut() {
                g.on_villager_acquire_trade(server, villager, info);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::VillagerAcquireTrade(ev::VillagerAcquireTradeEvent {
            villager,
            profession: info.profession.to_string(),
            villager_level: info.villager_level,
            offer: offer_view(info.offer),
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::VillagerAcquireTrade(r) = e {
                    if !offer_matches_bytes(info.offer, &r.offer) {
                        apply_offer(info.offer, &r.offer);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        g.on_villager_acquire_trade(
                            server,
                            villager,
                            AcquireTradeInfo {
                                profession: info.profession,
                                villager_level: info.villager_level,
                                offer: &mut *info.offer,
                            },
                        );
                    }
                    r.offer = offer_view(info.offer);
                }
            })
        };
        if let Event::VillagerAcquireTrade(r) = event {
            if !offer_matches_bytes(info.offer, &r.offer) {
                apply_offer(info.offer, &r.offer);
            }
        }
    }

    fn on_prepare_item_craft(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        matrix: &[ItemStack],
        result: &mut Option<ItemStack>,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::PrepareItemCraft) {
            if let Some(g) = self.inner.as_mut() {
                g.on_prepare_item_craft(server, player, matrix, result);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::PrepareItemCraft(ev::PrepareItemCraftEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            matrix: stacks_view(matrix),
            result: opt_stack_view(result),
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::PrepareItemCraft(r) = e {
                    if !opt_stack_matches_bytes(result, &r.result) {
                        apply_opt_stack(result, &r.result);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        g.on_prepare_item_craft(server, player, matrix, result);
                    }
                    r.result = opt_stack_view(result);
                }
            })
        };
        if let Event::PrepareItemCraft(r) = event {
            if !opt_stack_matches_bytes(result, &r.result) {
                apply_opt_stack(result, &r.result);
            }
        }
    }

    fn on_sneak(&mut self, host: &mut dyn HostOps, player: i32, sneaking: bool) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Sneak) {
            if let Some(g) = self.inner.as_mut() {
                g.on_sneak(server, player, sneaking);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Sneak(ev::SneakEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            sneaking,
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_sneak(unsafe { sp.unwrap().as_mut() }, player, sneaking);
            }
        });
    }

    fn on_entity_interact(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        entity_id: i32,
        hand: u8,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::EntityInteract) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_entity_interact(server, player, entity_id, hand))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::EntityInteract(ev::EntityInteractEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            entity: entity_id,
            hand: hand_of(hand),
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::EntityInteract(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_entity_interact(server, player, entity_id, hand) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::EntityInteract(r) = event {
            return !r.cancelled;
        }
        true
    }

    fn on_spectate_start(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::SpectateStart) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_spectate_start(server, player, target))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::SpectateStart(ev::SpectateStartEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            target,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::SpectateStart(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_spectate_start(server, player, target) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::SpectateStart(r) = event {
            return !r.cancelled;
        }
        true
    }

    /// `on_fish` (`PlayerFishEvent`): the cast (`fishing`) or the catch
    /// (`caught_fish`). `caught` is mutable.
    fn on_fish(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        state: &str,
        caught: &mut Option<ItemStack>,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::Fish) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_fish(server, player, state, caught))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::Fish(ev::FishEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            state: state.to_string(),
            caught: opt_stack_view(caught),
            cancelled: false,
        });
        let event = if self.inner.is_none() {
            self.plugins.dispatch_no_inner(sp, event)
        } else {
            self.plugins.dispatch(sp, event, |e| {
                if let Event::Fish(r) = e {
                    if !opt_stack_matches_bytes(caught, &r.caught) {
                        apply_opt_stack(caught, &r.caught);
                    }
                    let server = unsafe { sp.unwrap().as_mut() };
                    if let Some(g) = self.inner.as_mut() {
                        if !g.on_fish(server, player, state, caught) {
                            r.cancelled = true;
                        }
                    }
                    r.caught = opt_stack_view(caught);
                }
            })
        };
        if let Event::Fish(r) = event {
            if !opt_stack_matches_bytes(caught, &r.caught) {
                apply_opt_stack(caught, &r.caught);
            }
            return !r.cancelled;
        }
        true
    }

    /// `on_weather_change` (`WeatherChangeEvent` / `ThunderChangeEvent`).
    fn on_weather_change(
        &mut self,
        host: &mut dyn HostOps,
        world: &str,
        thunder: bool,
        to: bool,
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::WeatherChange) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_weather_change(server, world, thunder, to))
                .unwrap_or(true);
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::WeatherChange(ev::WeatherChangeEvent {
            world: world.to_string(),
            thunder,
            to,
            cancelled: false,
        });
        let event = self.plugins.dispatch(sp, event, |e| {
            if let Event::WeatherChange(r) = e {
                let server = unsafe { sp.unwrap().as_mut() };
                if let Some(g) = self.inner.as_mut() {
                    if !g.on_weather_change(server, world, thunder, to) {
                        r.cancelled = true;
                    }
                }
            }
        });
        if let Event::WeatherChange(r) = event {
            return !r.cancelled;
        }
        true
    }

    /// `on_world_load` (`WorldLoadEvent`): observe-only.
    fn on_world_load(&mut self, host: &mut dyn HostOps, world: &str) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::WorldLoad) {
            if let Some(g) = self.inner.as_mut() {
                g.on_world_load(server, world);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::WorldLoad(ev::WorldLoadEvent {
            world: world.to_string(),
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_world_load(unsafe { sp.unwrap().as_mut() }, world);
            }
        });
    }

    /// `on_dimension_change` (`PlayerChangedWorldEvent` at MONITOR): observe-only.
    fn on_dimension_change(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        from: LevelId,
        to: LevelId,
    ) {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::DimensionChange) {
            if let Some(g) = self.inner.as_mut() {
                g.on_dimension_change(server, player, from, to);
            }
            return;
        }
        let sp: HostPtr = host_ptr(server);
        let event = Event::DimensionChange(ev::DimensionChangeEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            from: world_of(unsafe { sp.unwrap().as_ref() }, from),
            to: world_of(unsafe { sp.unwrap().as_ref() }, to),
        });
        self.plugins.dispatch(sp, event, |_| {
            if let Some(g) = self.inner.as_mut() {
                g.on_dimension_change(unsafe { sp.unwrap().as_mut() }, player, from, to);
            }
        });
    }

    /// `InventoryDragEvent`: false rejects the proposed distribution.
    fn on_inventory_drag(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        menu_kind: &MenuKind,
        old_cursor: Option<&ItemStack>,
        new_items: &[(i32, ItemStack)],
    ) -> bool {
        let server = host;
        if !self.plugins.has_enabled_handler(WitKind::InventoryDrag) {
            return self.inner.as_mut().is_none_or(|g| {
                g.on_inventory_drag(server, player, menu_kind, old_cursor, new_items)
            });
        }
        let owner = open_plugin_gui(server, player).map(|(_, owner)| owner);
        let sp: HostPtr = host_ptr(server);
        let event = Event::InventoryDrag(ev::InventoryDragEvent {
            player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
            menu: menu_kind_wit(menu_kind),
            old_cursor: old_cursor.map(stack_to_bytes),
            new_items: new_items.iter().map(|(slot, stack)| (*slot, stack_to_bytes(stack))).collect(),
            cancelled: false,
        });
        let event = self.plugins.dispatch_with_gui(sp, event, owner, |e| {
            if let Event::InventoryDrag(e) = e {
                if let Some(g) = self.inner.as_mut() {
                    e.cancelled |= !g.on_inventory_drag(
                        unsafe { sp.unwrap().as_mut() }, player, menu_kind, old_cursor, new_items,
                    );
                }
            }
        });
        !matches!(event, Event::InventoryDrag(e) if e.cancelled)
    }

    /// `portal_create_allowed` (`PortalCreateEvent`). R79 leaves it guest-free:
    /// the only call site (`BaseFireBlock.onPlace`) runs inside a `LevelCtx`
    /// borrow of one of the `Server`'s own levels, so a `*mut Server` there
    /// would alias a live `&mut` — the guest dispatch needs a call site that
    /// holds the `Server` instead. The wrapped mode's answer is forwarded
    /// unchanged.
    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        self.inner
            .as_mut()
            .map(|g| g.portal_create_allowed(pos, reason))
            .unwrap_or(true)
    }

    /// `portal_create_allowed` with the level the fire is in
    /// (R-NEW-longcat-AuditWorldDispatch). The compiled answer decides first.
    /// When it allows and a guest listens to `portal-create`, the lighting is
    /// deferred to the next [`GameMode::on_tick`], which dispatches the guest
    /// and lights the frame only if the guest allows. This call returns `false`
    /// so the world sim keeps the fire (the `canSurvive` branch), which is the
    /// state a compiled veto leaves: a guest veto then leaves the frame unlit
    /// with the fire burning.
    fn portal_create_allowed_in(&mut self, level: LevelId, pos: BlockPos, reason: &str) -> bool {
        let allow = self.portal_create_allowed(pos, reason);
        if allow && self.plugins.has_enabled_handler(WitKind::PortalCreate) {
            self.pending_portal_create
                .push((level, pos, reason.to_string()));
            return false;
        }
        allow
    }

    fn block_piston_allowed(
        &mut self,
        world_key: &str,
        piston: BlockPos,
        direction: u8,
        extending: bool,
        moved_from: &[BlockPos],
        moved_to: &[BlockPos],
        destroyed: &[BlockPos],
    ) -> bool {
        if let Some(g) = self.inner.as_mut()
            && !g.block_piston_allowed(
                world_key,
                piston,
                direction,
                extending,
                moved_from,
                moved_to,
                destroyed,
            )
        {
            return false;
        }
        self.plugins.block_piston_allowed(
            world_key,
            piston,
            direction,
            extending,
            moved_from,
            moved_to,
            destroyed,
        )
    }

    fn block_from_to_allowed(&mut self, world_key: &str, from: BlockPos, to: BlockPos, fluid: &str) -> bool {
        if let Some(g) = self.inner.as_mut()
            && !g.block_from_to_allowed(world_key, from, to, fluid)
        {
            return false;
        }
        self.plugins.block_from_to_allowed(world_key, from, to, fluid)
    }

    fn block_spread_allowed(&mut self, world_key: &str, source: BlockPos, target: BlockPos, block: &str) -> bool {
        if let Some(g) = self.inner.as_mut()
            && !g.block_spread_allowed(world_key, source, target, block)
        {
            return false;
        }
        self.plugins.block_spread_allowed(world_key, source, target, block)
    }

    /// `hopper_pickup_allowed` (`InventoryPickupItemEvent`) — forwarded here.
    /// The guest half is dispatched from the call site that holds the
    /// `Server` ([`dispatch_hopper_pickup_to_guests`], R79).
    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &ItemStack) -> bool {
        self.inner
            .as_mut()
            .map(|g| g.hopper_pickup_allowed(pos, stack))
            .unwrap_or(true)
    }


    fn on_loot_with_host(&mut self, host: &mut dyn HostOps, info: &mut beichen_state::hooks::LootInfo<'_>) {
        let server = host;
        if let Some(g) = self.inner.as_mut() {
            g.on_loot_with_host(server, info);
        }
        self.dispatch_loot(server, info);
    }

    fn on_hopper_pickup_with_host(
        &mut self,
        host: &mut dyn HostOps,
        pos: BlockPos,
        stack: &ItemStack,
    ) -> bool {
        let server = host;
        self.dispatch_hopper_pickup(server, pos, stack)
    }

    fn suggest_command(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        command: &str,
    ) -> Option<Vec<String>> {
        let server = host;
        let trimmed = command.strip_prefix('/').unwrap_or(command);
        if trimmed.starts_with(char::is_whitespace) {
            return None;
        }
        // ET6/FT7: check plugin ownership BEFORE allocating `label` or `args`.
        let label = trimmed.split_whitespace().next()?;
        let owner = self.plugins.owner_of(label)?.to_string();
        let rest = &trimmed[label.len()..];
        let trailing_blank = rest.ends_with(|c: char| c.is_whitespace());
        let mut args: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
        if trailing_blank {
            args.push(String::new());
        }
        let sp: HostPtr = host_ptr(server);
        let sender = super::player_sender(player, unsafe { sp.unwrap().as_ref() });
        let out = self.plugins.tab_complete_to(sp, &owner, &sender, label, &args);
        (!out.is_empty()).then_some(out)
    }

    fn on_menu_close_owned(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        menu: &beichen_menu::Menu,
        owner: Option<super::api::gui::OpenGui>,
    ) {
        let server = host;
        self.notify_menu_close(server, player, menu, owner);
    }

    fn reset_longest_host_call(&mut self) {
        beichen_plugin_host::stats::reset_longest_host();
    }

    fn longest_host_call(&self) -> Option<(u64, &'static str)> {
        beichen_plugin_host::stats::longest_host_call()
            .map(|(d, name)| (d.as_nanos() as u64, name))
    }

    fn tick_host_agg(&self) -> (u64, u64) {
        beichen_plugin_host::stats::tick_host_agg()
    }

    fn profiler_plugin_files(&self) -> Vec<(String, std::path::PathBuf)> {
        self.plugins
            .plugin_files()
            .into_iter()
            .map(|p| (p.name, p.file))
            .collect()
    }

    fn set_plugin_profiling(&mut self, on: bool) {
        self.plugins.set_profiling(on);
    }

    fn take_plugin_stats(&mut self) -> Vec<PluginProfileStats> {
        self.plugins
            .take_stats()
            .into_iter()
            .map(|(name, s)| PluginProfileStats {
                name,
                calls: s.calls,
                guest_cpu_ns: s.guest_cpu_ns,
                guest_wall_ns: s.guest_wall_ns,
                host_ns: s.host_ns,
                by_entry: s.by_entry.into_iter().collect(),
                by_import: s.by_import.into_iter().collect(),
            })
            .collect()
    }

    fn peek_plugin_stats(&self) -> Vec<PluginProfileStats> {
        self.plugins
            .peek_stats()
            .into_iter()
            .map(|(name, s)| PluginProfileStats {
                name,
                calls: s.calls,
                guest_cpu_ns: s.guest_cpu_ns,
                guest_wall_ns: s.guest_wall_ns,
                host_ns: s.host_ns,
                by_entry: s.by_entry.into_iter().collect(),
                by_import: s.by_import.into_iter().collect(),
            })
            .collect()
    }

    fn supports_tick_batch(&self) -> bool {
        self.plugins.supports_tick_batch()
    }

    fn has_unbatched_move_handler(&self) -> bool {
        self.plugins.has_unbatched_handler(WitKind::PlayerMove)
    }

    fn has_unbatched_client_tick_end_handler(&self) -> bool {
        self.plugins.has_unbatched_handler(WitKind::ClientTickEnd)
    }

    fn on_tick_batch(
        &mut self,
        host: &mut dyn HostOps,
        moves: &[(i32, Vec3, Vec3)],
        tick_ends: &[i32],
    ) -> Vec<bool> {
        use beichen_plugin_host::{MoveBatchItem, TickBatchVec3};
        if !self.plugins.supports_tick_batch() {
            return vec![true; moves.len()];
        }
        let sp: HostPtr = host_ptr(host);
        let server_ref = unsafe { sp.unwrap().as_ref() };
        let mut wit_moves = std::mem::take(&mut self.batch_moves_scratch);
        wit_moves.clear();
        wit_moves.reserve(moves.len());
        for &(eid, from, to) in moves {
            let player = self.pid_cached(server_ref, eid);
            wit_moves.push(MoveBatchItem {
                player,
                from: TickBatchVec3 {
                    x: from.x,
                    y: from.y,
                    z: from.z,
                },
                to: TickBatchVec3 {
                    x: to.x,
                    y: to.y,
                    z: to.z,
                },
            });
        }
        let mut wit_tick_ends = std::mem::take(&mut self.batch_tick_ends_scratch);
        wit_tick_ends.clear();
        wit_tick_ends.reserve(tick_ends.len());
        for &eid in tick_ends {
            wit_tick_ends.push(self.pid_cached(server_ref, eid));
        }
        let verdicts = self.plugins.dispatch_tick_batch(sp, &wit_moves, &wit_tick_ends);
        wit_moves.clear();
        wit_tick_ends.clear();
        self.batch_moves_scratch = wit_moves;
        self.batch_tick_ends_scratch = wit_tick_ends;
        let mut allow = vec![true; moves.len()];
        for v in verdicts {
            if let Some(slot) = allow.get_mut(v.index as usize)
                && v.cancelled
            {
                *slot = false;
            }
        }
        allow
    }

    fn plugin_admin(
        &mut self,
        host: &mut dyn HostOps,
        op: beichen_state::hooks::PluginAdminOp,
    ) -> Result<String, String> {
        self.plugins.admin(host, op)
    }

    fn loaded_plugin_versions(&self) -> Vec<(String, String)> {
        self.plugins.loaded_plugin_versions()
    }
}

impl PluginGame {
    pub(super) fn notify_menu_close(
        &mut self,
        server: &mut dyn HostOps,
        player: i32,
        menu: &beichen_menu::Menu,
        owner: Option<super::api::gui::OpenGui>,
    ) {
        if self.plugins.has_enabled_handler(WitKind::MenuClose) {
            let owner = owner.map(|old| beichen_plugin_host::GuiOwner {
                plugin: old.plugin,
                instance: old.instance,
            });
            // R79: `menu-close` — observe-only, dispatched on every close
            // (the hook itself runs unconditionally: there is no mask bit).
            let sp: HostPtr = host_ptr(server);
            let kind = if owner.is_some() { gui_kind_of(menu) } else { ev::GuiKind::Other };
            let items = if kind == ev::GuiKind::Free { free_gui_items(menu) } else { Vec::new() };
            let event = Event::MenuClose(ev::MenuCloseEvent {
                player: self.pid_cached(unsafe { sp.unwrap().as_ref() }, player),
                kind,
                items,
            });
            if self.plugins.is_capture() {
                super::capture(event, owner);
                return;
            }
            self.plugins.dispatch_with_gui(sp, event, owner, |_| {
                if let Some(g) = self.inner.as_mut() {
                    g.on_menu_close(unsafe { sp.unwrap().as_mut() }, player, menu);
                }
            });
            return;
        }
        if let Some(g) = self.inner.as_mut() {
            g.on_menu_close(server, player, menu);
        }
    }
}
