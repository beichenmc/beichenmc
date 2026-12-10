//! Event dispatch bookkeeping for `beichenmc:plugin@0.14.0`: the handler
//! table record, the per-variant `merge_mutable` and the cancel/kind
//! projections of [`Event`].
//!
//! The mutable fields merged back per event variant are exactly the ones
//! of the A2 event table (`docs/plugin-api.md` § "Events"); every other
//! field of a returned record and the discriminant are ignored.

use crate::bindings::beichenmc::plugin::events::{
    Event, EventKind, GuiClickEvent, GuiClickResult,
};
use crate::bindings::beichenmc::plugin::types::Priority;

/// One registered `events.register` call. The table is sorted by
/// `(priority, plugin load order, registration order)`; `id` is the
/// per-plugin handler id the guest receives back in `on-event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Handler {
    /// Index into `PluginHost::plugins` (plugin load order).
    pub plugin: usize,
    /// The event kind this handler was registered for.
    pub kind: EventKind,
    /// Dispatch slot.
    pub priority: Priority,
    /// Skip the handler while the event is already cancelled.
    pub ignore_cancelled: bool,
    /// Per-plugin handler id (the `handler` argument of `on-event`).
    pub id: u32,
    /// Per-handler listening flag (default `true`; toggled via `set_handler_listening`).
    pub listening: bool,
}

/// Dispatch order of [`Priority`] — `Lowest` first, `Monitor` last.
pub fn priority_rank(p: Priority) -> u8 {
    match p {
        Priority::Lowest => 0,
        Priority::Low => 1,
        Priority::Normal => 2,
        Priority::High => 3,
        Priority::Highest => 4,
        Priority::Monitor => 5,
    }
}

/// Dispatch phase band index (`0` = Lowest/Low, `1` = Normal/High/Highest,
/// `2` = Monitor). Matches the three `dispatch_phase` calls in `dispatch_with_gui`.
#[inline]
pub(crate) fn band_index(p: Priority) -> usize {
    match p {
        Priority::Lowest | Priority::Low => 0,
        Priority::Normal | Priority::High | Priority::Highest => 1,
        Priority::Monitor => 2,
    }
}

/// Number of `EventKind` variants (kept exact at compile time via [`kind_index`]).
pub(crate) const NUM_KINDS: usize = 84;

/// Dense `0..NUM_KINDS` index for [`EventKind`] so `PluginHost` can index
/// per-kind handler slices in O(1) without hashing.
#[inline]
pub(crate) fn kind_index(kind: EventKind) -> usize {
    match kind {
        EventKind::PlayerJoin => 0,
        EventKind::PlayerQuit => 1,
        EventKind::AsyncChat => 2,
        EventKind::PlayerCommandPreprocess => 3,
        EventKind::EntityDamage => 4,
        EventKind::PlayerDeath => 5,
        EventKind::BlockBreak => 6,
        EventKind::BlockPlace => 7,
        EventKind::PlayerInteract => 8,
        EventKind::PlayerAnimation => 9,
        EventKind::PlayerItemConsume => 10,
        EventKind::PlayerTeleport => 11,
        EventKind::PlayerMove => 12,
        EventKind::PlayerPortal => 13,
        EventKind::EntityPortal => 14,
        EventKind::ProjectileHit => 15,
        EventKind::InventoryClick => 16,
        EventKind::GuiClick => 17,
        EventKind::PlayerRespawn => 18,
        EventKind::TeleportDenied => 19,
        EventKind::DuelRespawn => 20,
        EventKind::HealthScore => 21,
        EventKind::EntityDeath => 22,
        EventKind::CreatureSpawn => 23,
        EventKind::LootGenerate => 24,
        EventKind::DialogResponse => 25,
        EventKind::ResourcePackStatus => 26,
        EventKind::PluginMessage => 27,
        EventKind::RegionJobFinished => 28,
        EventKind::PotionEffect => 29,
        EventKind::CraftItem => 30,
        EventKind::PrepareItemCraft => 31,
        EventKind::ItemHeld => 32,
        EventKind::PickupItem => 33,
        EventKind::PlayerPickupArrow => 34,
        EventKind::DropItem => 35,
        EventKind::LeavesDecay => 36,
        EventKind::ItemSpawn => 37,
        EventKind::DimensionChange => 38,
        EventKind::Attack => 39,
        EventKind::EnchantItem => 40,
        EventKind::PrepareAnvil => 41,
        EventKind::RegainHealth => 42,
        EventKind::FoodLevelChange => 43,
        EventKind::Explode => 44,
        EventKind::PotionSplash => 45,
        EventKind::ItemDamage => 46,
        EventKind::BlockDropItem => 47,
        EventKind::Advancement => 48,
        EventKind::VillagerInteract => 49,
        EventKind::Trade => 50,
        EventKind::Sneak => 51,
        EventKind::GameModeChange => 52,
        EventKind::EntityInteract => 53,
        EventKind::Fish => 54,
        EventKind::WeatherChange => 55,
        EventKind::WorldLoad => 56,
        EventKind::PortalCreate => 57,
        EventKind::HopperPickup => 58,
        EventKind::InventoryDrag => 59,
        EventKind::BlockBreakExp => 60,
        EventKind::VillagerAcquireTrade => 61,
        EventKind::SpectateStart => 62,
        EventKind::HotbarPacket => 63,
        EventKind::ClientTickEnd => 64,
        EventKind::AttackPacket => 65,
        EventKind::AppliedSlotChange => 66,
        EventKind::PvpHit => 67,
        EventKind::ShieldDisarm => 68,
        EventKind::MeleeHit => 69,
        EventKind::FireballHit => 70,
        EventKind::ExplosionPrime => 71,
        EventKind::MenuClose => 72,
        EventKind::ProjectileLaunch => 73,
        EventKind::EntityRemove => 74,
        EventKind::PlayerLeashEntity => 75,
        EventKind::EntityMount => 76,
        EventKind::EntityPickupItem => 77,
        EventKind::EntityDropItem => 78,
        EventKind::ProjectileImpact => 79,
        EventKind::ContainerOpen => 80,
        EventKind::InventoryChanged => 81,
        EventKind::EnderChestChanged => 82,
        EventKind::GuiClickApplied => 83,
    }
}

/// Sort the handler table by `(priority, plugin load order, registration
/// order)` (stable: equal keys keep `events.register` order).
pub fn sort_handlers(handlers: &mut [Handler]) {
    handlers.sort_by_key(|h| (priority_rank(h.priority), h.plugin, h.id));
}

/// The registration key of an event record.
pub fn kind_of(event: &Event) -> EventKind {
    match event {
        Event::PlayerJoin(_) => EventKind::PlayerJoin,
        Event::PlayerQuit(_) => EventKind::PlayerQuit,
        Event::AsyncChat(_) => EventKind::AsyncChat,
        Event::PlayerCommandPreprocess(_) => EventKind::PlayerCommandPreprocess,
        Event::EntityDamage(_) => EventKind::EntityDamage,
        Event::PlayerDeath(_) => EventKind::PlayerDeath,
        Event::BlockBreak(_) => EventKind::BlockBreak,
        Event::BlockPlace(_) => EventKind::BlockPlace,
        Event::PlayerInteract(_) => EventKind::PlayerInteract,
        Event::PlayerAnimation(_) => EventKind::PlayerAnimation,
        Event::PlayerItemConsume(_) => EventKind::PlayerItemConsume,
        Event::PlayerTeleport(_) => EventKind::PlayerTeleport,
        Event::PlayerMove(_) => EventKind::PlayerMove,
        Event::PlayerPortal(_) => EventKind::PlayerPortal,
        Event::EntityPortal(_) => EventKind::EntityPortal,
        Event::ProjectileHit(_) => EventKind::ProjectileHit,
        Event::InventoryClick(_) => EventKind::InventoryClick,
        Event::GuiClick(_) => EventKind::GuiClick,
        Event::PlayerRespawn(_) => EventKind::PlayerRespawn,
        Event::TeleportDenied(_) => EventKind::TeleportDenied,
        Event::DuelRespawn(_) => EventKind::DuelRespawn,
        Event::HealthScore(_) => EventKind::HealthScore,
        Event::EntityDeath(_) => EventKind::EntityDeath,
        Event::CreatureSpawn(_) => EventKind::CreatureSpawn,
        Event::LootGenerate(_) => EventKind::LootGenerate,
        Event::DialogResponse(_) => EventKind::DialogResponse,
        Event::ResourcePackStatus(_) => EventKind::ResourcePackStatus,
        Event::PluginMessage(_) => EventKind::PluginMessage,
        Event::RegionJobFinished(_) => EventKind::RegionJobFinished,
        Event::PotionEffect(_) => EventKind::PotionEffect,
        Event::CraftItem(_) => EventKind::CraftItem,
        Event::PrepareItemCraft(_) => EventKind::PrepareItemCraft,
        Event::ItemHeld(_) => EventKind::ItemHeld,
        Event::PickupItem(_) => EventKind::PickupItem,
        Event::PlayerPickupArrow(_) => EventKind::PlayerPickupArrow,
        Event::DropItem(_) => EventKind::DropItem,
        Event::LeavesDecay(_) => EventKind::LeavesDecay,
        Event::ItemSpawn(_) => EventKind::ItemSpawn,
        Event::DimensionChange(_) => EventKind::DimensionChange,
        Event::Attack(_) => EventKind::Attack,
        Event::EnchantItem(_) => EventKind::EnchantItem,
        Event::PrepareAnvil(_) => EventKind::PrepareAnvil,
        Event::RegainHealth(_) => EventKind::RegainHealth,
        Event::FoodLevelChange(_) => EventKind::FoodLevelChange,
        Event::Explode(_) => EventKind::Explode,
        Event::PotionSplash(_) => EventKind::PotionSplash,
        Event::ItemDamage(_) => EventKind::ItemDamage,
        Event::BlockDropItem(_) => EventKind::BlockDropItem,
        Event::Advancement(_) => EventKind::Advancement,
        Event::VillagerInteract(_) => EventKind::VillagerInteract,
        Event::Trade(_) => EventKind::Trade,
        Event::Sneak(_) => EventKind::Sneak,
        Event::GameModeChange(_) => EventKind::GameModeChange,
        Event::EntityInteract(_) => EventKind::EntityInteract,
        Event::Fish(_) => EventKind::Fish,
        Event::WeatherChange(_) => EventKind::WeatherChange,
        Event::WorldLoad(_) => EventKind::WorldLoad,
        Event::PortalCreate(_) => EventKind::PortalCreate,
        Event::HopperPickup(_) => EventKind::HopperPickup,
        Event::InventoryDrag(_) => EventKind::InventoryDrag,
        Event::BlockBreakExp(_) => EventKind::BlockBreakExp,
        Event::VillagerAcquireTrade(_) => EventKind::VillagerAcquireTrade,
        Event::SpectateStart(_) => EventKind::SpectateStart,
        // R78/R79 (WIT-D2): the combat seams, the fireball pair and the menu
        // close.
        Event::HotbarPacket(_) => EventKind::HotbarPacket,
        Event::ClientTickEnd(_) => EventKind::ClientTickEnd,
        Event::AttackPacket(_) => EventKind::AttackPacket,
        Event::AppliedSlotChange(_) => EventKind::AppliedSlotChange,
        Event::PvpHit(_) => EventKind::PvpHit,
        Event::ShieldDisarm(_) => EventKind::ShieldDisarm,
        Event::MeleeHit(_) => EventKind::MeleeHit,
        Event::FireballHit(_) => EventKind::FireballHit,
        Event::ExplosionPrime(_) => EventKind::ExplosionPrime,
        Event::MenuClose(_) => EventKind::MenuClose,
        Event::ProjectileLaunch(_) => EventKind::ProjectileLaunch,
        Event::EntityRemove(_) => EventKind::EntityRemove,
        Event::PlayerLeashEntity(_) => EventKind::PlayerLeashEntity,
        Event::EntityMount(_) => EventKind::EntityMount,
        Event::EntityPickupItem(_) => EventKind::EntityPickupItem,
        Event::EntityDropItem(_) => EventKind::EntityDropItem,
        Event::ProjectileImpact(_) => EventKind::ProjectileImpact,
        Event::ContainerOpen(_) => EventKind::ContainerOpen,
        Event::InventoryChanged(_) => EventKind::InventoryChanged,
        Event::EnderChestChanged(_) => EventKind::EnderChestChanged,
        Event::GuiClickApplied(_) => EventKind::GuiClickApplied,
    }
}

/// Whether the event is in its cancelled state (the record's `cancelled`
/// field where it has one; `gui-click` answers through `result = cancel`).
pub fn is_cancelled(event: &Event) -> bool {
    match event {
        Event::AsyncChat(e) => e.cancelled,
        Event::PlayerCommandPreprocess(e) => e.cancelled,
        Event::EntityDamage(e) => e.cancelled,
        Event::BlockBreak(e) => e.cancelled,
        Event::BlockPlace(e) => e.cancelled,
        Event::PlayerInteract(e) => e.cancelled,
        Event::PlayerItemConsume(e) => e.cancelled,
        Event::PlayerTeleport(e) => e.cancelled,
        Event::PlayerMove(e) => e.cancelled,
        Event::PlayerPortal(e) => e.cancelled,
        Event::EntityPortal(e) => e.cancelled,
        Event::InventoryClick(e) => e.cancelled,
        Event::GuiClick(e) => e.result == GuiClickResult::Cancel,
        Event::CreatureSpawn(e) => e.cancelled,
        Event::PotionEffect(e) => e.cancelled,
        Event::CraftItem(e) => e.cancelled,
        Event::ItemHeld(e) => e.cancelled,
        Event::PickupItem(e) => e.cancelled,
        Event::PlayerPickupArrow(e) => e.cancelled,
        Event::DropItem(e) => e.cancelled,
        Event::Attack(e) => e.cancelled,
        Event::EnchantItem(e) => e.cancelled,
        Event::RegainHealth(e) => e.cancelled,
        Event::FoodLevelChange(e) => e.cancelled,
        Event::Explode(e) => e.cancelled,
        Event::PotionSplash(e) => e.cancelled,
        Event::ItemDamage(e) => e.cancelled,
        Event::BlockDropItem(e) => e.cancelled,
        Event::VillagerInteract(e) => e.cancelled,
        Event::EntityInteract(e) => e.cancelled,
        Event::Fish(e) => e.cancelled,
        Event::WeatherChange(e) => e.cancelled,
        Event::PortalCreate(e) => e.cancelled,
        Event::HopperPickup(e) => e.cancelled,
        Event::InventoryDrag(e) => e.cancelled,
        Event::PlayerLeashEntity(e) => e.cancelled,
        Event::EntityMount(e) => e.cancelled,
        Event::EntityPickupItem(e) => e.cancelled,
        Event::EntityDropItem(e) => e.cancelled,
        Event::SpectateStart(e) => e.cancelled,
        // R78/R79 (WIT-D2): only `explosion-prime` can cancel; every other new
        // kind is observe-only.
        Event::ExplosionPrime(e) => e.cancelled,
        _ => false,
    }
}

/// Largest incoming channel a guest may register, in characters: Paper's `Messenger.MAX_CHANNEL_SIZE`
/// default (`Short.MAX_VALUE`, `.paper/paper-api/.../Messenger`), the same bound as the wire `Identifier`.
pub const MAX_CHANNEL_CHARS: usize = 32767;

/// Channels the server handles itself, so no guest can register them: the client's registration lists
/// and its brand (`minecraft:register`, `minecraft:unregister`, `minecraft:brand`).
const RESERVED_CHANNELS: [&str; 3] = ["minecraft:register", "minecraft:unregister", "minecraft:brand"];

/// Whether `events.register-incoming-channel` accepts `channel`: a `namespace:path` name in lowercase, within
/// [`MAX_CHANNEL_CHARS`] (the checks of Paper's `StandardMessenger.validateAndCorrectChannel`), and not reserved.
pub fn incoming_channel_valid(channel: &str) -> bool {
    channel.chars().count() <= MAX_CHANNEL_CHARS
        && channel.contains(':')
        && channel.to_lowercase() == channel
        && !RESERVED_CHANNELS.contains(&channel)
}

/// Copy exactly the mutable fields of the A2 event table from a handler's
/// returned record into the in-flight event. Everything else (including
/// the discriminant) is ignored: a handler returning a different variant
/// than the dispatched one mutates nothing.
pub fn merge_mutable(in_flight: &mut Event, returned: Event) {
    match (in_flight, returned) {
        // `LeavesDecayEvent`: the extra stacks are the mutable half (R79);
        // the leaf's position and state are read-only.
        (Event::LeavesDecay(dst), Event::LeavesDecay(src)) => {
            dst.extra_drops = src.extra_drops;
        }
        (Event::AsyncChat(dst), Event::AsyncChat(src)) => {
            dst.message = src.message;
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerCommandPreprocess(dst), Event::PlayerCommandPreprocess(src)) => {
            dst.name = src.name;
            dst.args = src.args;
            dst.cancelled = src.cancelled;
        }
        (Event::EntityDamage(dst), Event::EntityDamage(src)) => {
            dst.amount = src.amount;
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerDeath(dst), Event::PlayerDeath(src)) => {
            dst.keep_drops = src.keep_drops;
            dst.show_death_message = src.show_death_message;
        }
        (Event::BlockBreak(dst), Event::BlockBreak(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::BlockPlace(dst), Event::BlockPlace(src)) => {
            dst.cancelled = src.cancelled;
        }
        // `EntityDeathEvent`: the drop list and the experience are the
        // mutable halves (the killer and cause are read-only).
        (Event::EntityDeath(dst), Event::EntityDeath(src)) => {
            dst.drops = src.drops;
            dst.dropped_experience = src.dropped_experience;
        }
        // `CreatureSpawnEvent`: only the cancel flag is mutable.
        (Event::CreatureSpawn(dst), Event::CreatureSpawn(src)) => {
            dst.cancelled = src.cancelled;
        }
        // `LootGenerateEvent`: the generated items, in place.
        (Event::LootGenerate(dst), Event::LootGenerate(src)) => {
            dst.drops = src.drops;
        }
        (Event::PlayerInteract(dst), Event::PlayerInteract(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerItemConsume(dst), Event::PlayerItemConsume(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerTeleport(dst), Event::PlayerTeleport(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerMove(dst), Event::PlayerMove(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerPortal(dst), Event::PlayerPortal(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::EntityPortal(dst), Event::EntityPortal(src)) => {
            dst.cancelled = src.cancelled;
        }
        // `InventoryClickEvent`: `cancelled` plus the R85 stacks
        // (`event.setCurrentItem`/`setCursor` — the rewrite the call site
        // writes back into the live slot and cursor).
        (Event::InventoryClick(dst), Event::InventoryClick(src)) => {
            dst.current = src.current;
            dst.cursor = src.cursor;
            dst.cancelled = src.cancelled;
        }
        (Event::GuiClick(dst), Event::GuiClick(src)) => {
            dst.result = src.result;
        }
        (Event::PlayerRespawn(dst), Event::PlayerRespawn(src)) => {
            dst.respawn = src.respawn;
        }
        // `on_potion_effect`: the instance is mutable (`effect`); the registry name is read only.
        (Event::PotionEffect(dst), Event::PotionEffect(src)) => {
            dst.effect = src.effect;
            dst.cancelled = src.cancelled;
        }
        (Event::CraftItem(dst), Event::CraftItem(src)) => {
            dst.result = src.result;
            dst.cancelled = src.cancelled;
        }
        (Event::PrepareItemCraft(dst), Event::PrepareItemCraft(src)) => {
            dst.result = src.result;
        }
        (Event::ItemHeld(dst), Event::ItemHeld(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PickupItem(dst), Event::PickupItem(src)) => {
            dst.stack = src.stack;
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerPickupArrow(dst), Event::PlayerPickupArrow(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::DropItem(dst), Event::DropItem(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::ItemSpawn(dst), Event::ItemSpawn(src)) => {
            dst.stack = src.stack;
        }
        (Event::Attack(dst), Event::Attack(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::EnchantItem(dst), Event::EnchantItem(src)) => {
            dst.enchants = src.enchants;
            dst.cancelled = src.cancelled;
        }
        (Event::PrepareAnvil(dst), Event::PrepareAnvil(src)) => {
            dst.result = src.result;
        }
        (Event::RegainHealth(dst), Event::RegainHealth(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::FoodLevelChange(dst), Event::FoodLevelChange(src)) => {
            dst.level = src.level;
            dst.cancelled = src.cancelled;
        }
        (Event::Explode(dst), Event::Explode(src)) => {
            dst.blocks = src.blocks;
            dst.cancelled = src.cancelled;
        }
        (Event::PotionSplash(dst), Event::PotionSplash(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::ItemDamage(dst), Event::ItemDamage(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::BlockDropItem(dst), Event::BlockDropItem(src)) => {
            dst.drops = src.drops;
            dst.cancelled = src.cancelled;
        }
        (Event::VillagerInteract(dst), Event::VillagerInteract(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::EntityInteract(dst), Event::EntityInteract(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::Fish(dst), Event::Fish(src)) => {
            dst.caught = src.caught;
            dst.cancelled = src.cancelled;
        }
        (Event::WeatherChange(dst), Event::WeatherChange(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PortalCreate(dst), Event::PortalCreate(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::HopperPickup(dst), Event::HopperPickup(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::PlayerLeashEntity(dst), Event::PlayerLeashEntity(src)) => dst.cancelled = src.cancelled,
        (Event::EntityMount(dst), Event::EntityMount(src)) => dst.cancelled = src.cancelled,
        (Event::EntityPickupItem(dst), Event::EntityPickupItem(src)) => dst.cancelled = src.cancelled,
        (Event::EntityDropItem(dst), Event::EntityDropItem(src)) => dst.cancelled = src.cancelled,
        (Event::InventoryDrag(dst), Event::InventoryDrag(src)) => {
            dst.cancelled = src.cancelled;
        }
        (Event::BlockBreakExp(dst), Event::BlockBreakExp(src)) => {
            dst.xp = src.xp;
        }
        (Event::VillagerAcquireTrade(dst), Event::VillagerAcquireTrade(src)) => {
            dst.offer = src.offer;
        }
        (Event::SpectateStart(dst), Event::SpectateStart(src)) => {
            dst.cancelled = src.cancelled;
        }
        // `ExplosionPrimeEvent` (R79): the radius and fire flag are mutable
        // (`setRadius`/`setFire`) and `cancelled` is the hook's `None`.
        (Event::ExplosionPrime(dst), Event::ExplosionPrime(src)) => {
            dst.radius = src.radius;
            dst.fire = src.fire;
            dst.cancelled = src.cancelled;
        }
        // `ContainerOpenEvent`: the viewer list is the mutable half. The host passes
        // every candidate in the opener's level, so a handler may narrow the audience
        // but never widen it: keep only the ids already present.
        (Event::ContainerOpen(dst), Event::ContainerOpen(src)) => {
            let kept: Vec<_> = src.viewers.into_iter().filter(|v| dst.viewers.contains(v)).collect();
            dst.viewers = kept;
            dst.silent = src.silent;
        }
        // Read-only events and mismatched variants merge nothing.
        _ => {}
    }
}

/// The `gui-click` answer used by the bridge to write `on_gui_click`'s
/// out-parameter (`GuiClick`).
pub fn gui_click_result(event: &Event) -> Option<&GuiClickEvent> {
    match event {
        Event::GuiClick(e) => Some(e),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bindings::beichenmc::plugin::events::{ContainerOpenEvent, InventoryChangedEvent};
    use crate::bindings::beichenmc::plugin::types::BlockPos;

    fn open(viewers: &[&str]) -> Event {
        Event::ContainerOpen(ContainerOpenEvent {
            opener: "opener".to_string(),
            dimension: "minecraft:overworld".to_string(),
            pos: BlockPos { x: 1, y: 201, z: 1 },
            container: "minecraft:chest".to_string(),
            viewers: viewers.iter().map(|v| v.to_string()).collect(),
            silent: false,
        })
    }

    #[test]
    fn container_open_merge_narrows_the_audience_and_never_widens_it() {
        let mut in_flight = open(&["a", "b", "c"]);
        merge_mutable(&mut in_flight, open(&["c", "a", "z"]));
        let Event::ContainerOpen(e) = in_flight else { panic!("still a container open") };
        assert_eq!(e.viewers, ["c", "a"]);
    }

    #[test]
    fn the_new_events_register_under_their_own_kinds() {
        assert!(matches!(kind_of(&open(&[])), EventKind::ContainerOpen));
        let changed = Event::InventoryChanged(InventoryChangedEvent {
            player: "a".to_string(),
            changes: Vec::new(),
        });
        assert!(matches!(kind_of(&changed), EventKind::InventoryChanged));
    }
}
