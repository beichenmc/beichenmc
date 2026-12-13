//! Container blocks with menus but no ticking BE: barrel, shulker box, ender
//! chest. Owns their open/close side effects (block events, `open` state,
//! animation) and the item→block-entity component transfer on placement.
//!
//! Vanilla anchors: `BarrelBlock.useWithoutItem`/`BarrelBlockEntity
//! .ContainerOpenersCounter`, `ShulkerBoxBlock.useWithoutItem`/
//! `ShulkerBoxBlockEntity.startOpen`/`stopOpen`/`triggerEvent`,
//! `EnderChestBlock.useWithoutItem`, `BlockItem.updateBlockEntityComponents`.

use crate::host::WorldOps as _;
use std::sync::Arc;

use mc_data::math::BlockPos;
use mc_protocol::item::ItemStack;
use mc_protocol::Encode;

use beichen_menu::MenuKind;
use beichen_player::conn::ConnExt;
use beichen_world::shulker;
use beichen_world::LevelAccess as _;
use beichen_state::misc_state::SoundSource;

/// The audience a silent open kept for its close (`None` when the open was not silent).
fn silent_audience(server: &beichen_state::ServerState, player_id: i32) -> Option<Vec<i32>> {
    server.players().players.get(&player_id).and_then(|p| p.container_silent_viewers.clone())
}

/// The dimension the viewer's open menu's container lives in: the viewer's level. A dimension change closes an open menu
/// (`Player.remove` → `doCloseContainer`, `Player`), so an open menu's container is always in this level.
pub fn open_menu_level(server: &beichen_state::ServerState, player_id: i32) -> beichen_state::level::LevelId {
    let Some(p) = server.players().players.get(&player_id) else { return beichen_state::level::LevelId::OVERWORLD };
    p.level
}

/// `player.containerMenu.stillValid(player)` (`AbstractContainerMenu`,
/// implementations / `ItemCombinerMenu` /
/// `Container`): the block is still there AND the player's EYE is
/// within `minecraft:block_interaction_range + 4.0` of it
/// (`Player.isWithinBlockInteractionRange`, `Player`). The eye and
/// the attribute live on the server, so the menu crate takes them as arguments
/// and this is the one place every handler reads them from.
pub fn menu_still_valid(server: &beichen_state::ServerState, player_id: i32, menu: &beichen_menu::Menu) -> bool {
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return false };
    // `ContainerEntity.isChestVehicleStillValid` (`ContainerEntity`): the vehicle is not removed and the
    // player is within entity reach of its box. `AbstractMountInventoryMenu.stillValid` also needs the mount alive.
    let entity_container = match menu.kind {
        MenuKind::EntityChest { entity, .. } | MenuKind::EntityHopper { entity } => Some((entity, false)),
        MenuKind::MountInventory { entity, .. } => Some((entity, true)),
        _ => None,
    };
    // `MerchantMenu.stillValid` (`MerchantMenu`) is `trader.stillValid(player)`
    // (`AbstractVillager`): the trader is alive, within entity reach, in the player's
    // level, and this player is its `getTradingPlayer()`. It needs the entity store, so it lives in
    // the merchant glue (like the vehicle/mount arms above).
    if let MenuKind::Merchant { entity_id } = menu.kind {
        return server.merchant_still_valid( player_id, entity_id);
    }
    if let Some((entity, needs_alive)) = entity_container {
        let viewer_level = open_menu_level(server, player_id);
        let Some(e) = server.entity_of(entity) else { return false };
        // `player.isWithinEntityInteractionRange(this.mount, 4.0)` measures the player against the
        // mount's own position; an entity in another level is not the mount this menu was opened
        // on (a dimension change closes the menu first, `Player.remove` → `doCloseContainer`,
        // `Player`).
        if e.level != viewer_level {
            return false;
        }
        if e.removed {
            return false;
        }
        if needs_alive && matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if m.living.dead || m.living.health <= 0.0) {
            return false;
        }
        if !reach.within_entity(crate::vehicle::entity_aabb_of(e.kind, e.pos), 4.0) {
            return false;
        }
    }
    beichen_menu::menus::still_valid(
        menu,
        &server.level(open_menu_level(server, player_id)).world,
        reach.eye,
        reach.block,
    )
}

/// `ServerPlayer.doTick`'s `containerMenu.stillValid` check (`ServerPlayer`; `tick`
/// runs the same check) for the block-backed menus: a menu whose container is gone or
/// out of reach closes on this tick (`closeContainer`). The container is read in its own level, and
/// the reach is the player's position in whatever level he stands in, as vanilla's `stillValid` does.
pub fn close_if_invalid(server: &mut beichen_state::ServerState, player_id: i32) {
    let (container_id, valid) = {
        let Some(p) = server.players().players.get(&player_id) else { return };
        let Some(menu) = p.open_menu.as_ref() else { return };
        (menu.id, menu_still_valid(server, player_id, menu))
    };
    if valid {
        return;
    }
    crate::inventory::handle_container_close(server, player_id, container_id);
    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send(mc_protocol::packets::play_clientbound_world::ContainerClose::ID, &mc_protocol::packets::play_clientbound_world::ContainerClose { container_id });
    }
}

/// `ServerLevel.gameEvent(entity, event, pos)` (`LevelAccessor`) at
/// a container cell — the `CONTAINER_OPEN`/`CONTAINER_CLOSE` half of
/// `ContainerOpenersCounter.incrementOpeners`/`decrementOpeners`
/// (`ContainerOpenersCounter`) and of
/// `ShulkerBoxBlockEntity.startOpen`/`stopOpen`
/// (`ShulkerBoxBlockEntity`).
///
/// `opener` is the `LivingEntity` that opened/closed (`null` for the
/// recheck pass, `ContainerOpenersCounter`). A silent open/close
/// skips the event; turning it into an unsourced event would still activate sculk.
fn container_game_event(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    event: beichen_world::game_event::GameEvent,
    pos: BlockPos,
    opener: Option<i32>,
    silent: bool,
) {
    if silent {
        return;
    }
    server.level_ctx(level).game_event_at(
        event,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(opener),
    );
}

/// `ServerLevel.blockEvent` → `ClientboundBlockEventPacket` to every player
/// tracking the chunk (`ChunkMap` broadcast) — the BE's own `triggerEvent`
/// half runs locally at the call site.
pub fn broadcast_block_event(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, b0: u8, b1: u8, block: mc_data::block::Block) {
    broadcast_block_event_viewers(server, level, pos, b0, b1, block, None);
}

/// `broadcast_block_event` narrowed to `viewers`, the list a guest answered for `container-open`
/// (`None`: every player in the level).
#[allow(clippy::too_many_arguments)]
pub fn broadcast_block_event_viewers(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, b0: u8, b1: u8, block: mc_data::block::Block, viewers: Option<&[i32]>) {
    let include = viewers.map(|v| v.iter().copied().collect::<rustc_hash::FxHashSet<i32>>());
    broadcast_block_event_filter(server, level, pos, b0, b1, block, include.as_ref(), None);
}

/// The one-packet fanout of [`broadcast_block_event_viewers`] with an include/exclude set pair: the
/// synthetic opening edge of a widening lid addresses the newly visible clients, which may be "all
/// but the old silent audience". Membership is O(1) per player (`BMC-55` witness: the old list scan
/// was O(players × audience) on every lid event).
#[allow(clippy::too_many_arguments)]
fn broadcast_block_event_filter(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    b0: u8,
    b1: u8,
    block: mc_data::block::Block,
    include: Option<&rustc_hash::FxHashSet<i32>>,
    exclude: Option<&rustc_hash::FxHashSet<i32>>,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(16);
    wp::BlockEvent { pos, b0, b1, block }.encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    let cp = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let actor = server.level(level).acting;
    for (eid, p) in server.players().players.iter() {
        if p.level != level
            || include.is_some_and(|v| !v.contains(eid))
            || exclude.is_some_and(|v| v.contains(eid))
            || actor.is_some_and(|a| p.hides_entity(a))
        {
            continue;
        }
        if p.view.contains(cp.x, cp.z) {
            p.conn.send_shared(wp::BlockEvent::ID, bytes.clone());
        }
    }
}

/// The viewers of one container open, for `container-open`: `None` unless a guest listens, otherwise every
/// player in the opener's level narrowed by the guests, and whether a guest made the open silent. A silent
/// open keeps its audience on the opener until the close (`silent_audience`).
fn plugin_open_viewers(server: &mut beichen_state::ServerState, opener: i32, level: beichen_state::level::LevelId, pos: BlockPos, container: &str) -> (Option<Vec<i32>>, bool) {
    if !server.listens(beichen_state::hooks::EventKind::ContainerOpen) {
        return (None, false);
    }
    let mut viewers: Vec<i32> = server.players().players.iter().filter(|(_, p)| p.level == level).map(|(&eid, _)| eid).collect();
    let mut silent = false;
    let mut g = server.take_game_slot();
    if let Some(g) = g.as_mut() {
        g.on_container_open(server.as_host_ops_mut(), opener, level, pos, container, &mut viewers, &mut silent);
    }
    let _ = server.swap_game_slot(g);
    if let Some(p) = server.players_mut().players.get_mut(&opener) {
        p.container_silent_viewers = silent.then(|| viewers.clone());
    }
    (Some(viewers), silent)
}

type ContainerKey = (beichen_state::level::LevelId, BlockPos);

/// `ContainerOpenersCounter.maxInteractionRange` plus the identities that can still own this
/// container. Vanilla finds them through the level's entity query; keeping the identities avoids
/// scanning every player and mob for every open container while producing the same recount.
pub use beichen_state::misc_state::ContainerOpenerState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CounterKind {
    Chest,
    Barrel,
    EnderChest,
}

const RECHECK_DELAY: i64 = 5;

fn counter_kind(name: &str) -> Option<CounterKind> {
    if beichen_world::blocks::misc::is_chest_family(name) {
        Some(CounterKind::Chest)
    } else if name == "minecraft:barrel" {
        Some(CounterKind::Barrel)
    } else if name == "minecraft:ender_chest" {
        Some(CounterKind::EnderChest)
    } else {
        None
    }
}

/// Forget every `ContainerOpenersCounter` whose block entity a direct [`beichen_world::World::set_block`]
/// / `set_blocks` write replaced since the last drain. The world crate cannot see the server's
/// counter maps, so it records the positions (`World::take_replaced_block_entities`) and the host
/// drains them at the next `level_ctx` or container operation.
pub fn forget_replaced_container_counters(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId) {
    if !server.level(level).world.has_replaced_block_entities() {
        return;
    }
    let replaced = server.level_mut(level).world.take_replaced_block_entities();
    for pos in replaced {
        forget_container_counter(server, (level, pos));
    }
}

/// A block-entity replacement takes its transient opener counter with it. Same-block property
/// updates (notably a barrel's `open` bit) keep both the counter and its pending recount.
pub fn forget_container_counter(server: &mut beichen_state::ServerState, key: ContainerKey) {
    let w = server.worlds_mut();
    forget_container_counter_in(
        &mut w.chest_open_counts,
        &mut w.container_opener_states,
        &mut w.container_rechecks,
        key,
    );
}

/// [`forget_container_counter`] over the split borrows [`crate::host::WorldLevelCtx`] holds: its
/// `set_block` is the single `LevelChunk.setBlockState` funnel (`LevelChunk`) every
/// fluid, piston and falling-block write goes through, and it has no `&mut Server`.
pub fn forget_container_counter_in(
    counts: &mut std::collections::HashMap<ContainerKey, i32>,
    states: &mut std::collections::HashMap<ContainerKey, ContainerOpenerState>,
    rechecks: &mut Vec<(ContainerKey, i64)>,
    key: ContainerKey,
) {
    counts.remove(&key);
    states.remove(&key);
    rechecks.retain(|(pending, _)| *pending != key);
}

/// Whether a state write at one position replaces the block entity that carries the
/// `ContainerOpenersCounter` — `LevelChunk.setBlockState`'s block-entity half
/// (`LevelChunk`): `blockChanged && oldState.hasBlockEntity() &&
/// !state.shouldChangedStateKeepBlockEntity(oldState)` (`BlockBehaviour`). The keep
/// rule itself is `mc_world::chunk::keeps_block_entity`, shared with `Chunk::set_block`, so a
/// copper chest keeps both its contents and its counter across waxing/oxidation
/// (`CopperChestBlock`).
pub fn replaces_container_block_entity(old: mc_data::block::BlockState, new: mc_data::block::BlockState) -> bool {
    old.block() != new.block() && old.physics().has_block_entity && !mc_world::chunk::keeps_block_entity(old, new)
}

fn container_user_range(server: &beichen_state::ServerState, eid: i32) -> f64 {
    if let Some(p) = server.players().players.get(&eid) {
        p.attributes.value_now("block_interaction_range")
    } else if server.entity_of(eid).is_some_and(|e| {
        matches!(&e.data, beichen_player::entity::store::EntData::Mob(m) if matches!(&m.variant, beichen_player::entity::living::MobVariant::CopperGolem { .. }))
    }) {
        3.0 // `CopperGolem.getContainerInteractionRange` (`CopperGolem`)
    } else {
        0.0
    }
}

fn schedule_recheck(server: &mut beichen_state::ServerState, key: ContainerKey) {
    if server.worlds().container_rechecks.iter().any(|(pending, _)| *pending == key) {
        return;
    }
    let due = server.level(key.0).world_ticks.game_time() + RECHECK_DELAY;
    server.worlds_mut().container_rechecks.push((key, due));
}

/// The recorded lid audience of an open container — the audience its first open recorded, widened
/// when a non-silent opener joined — and whether the lid has only ever been silently open.
/// `None` when no counter exists at `key` (a close on a block entity that was already replaced).
fn container_lid_audience(server: &beichen_state::ServerState, key: ContainerKey) -> Option<(Option<Arc<[i32]>>, bool)> {
    server.worlds().container_opener_states.get(&key).map(|s| (s.viewers.clone(), s.silent))
}

/// `Option<Arc<[i32]>>` from a borrowed list (the fallback audience of a close whose counter a
/// replacement already dropped).
fn arc_audience(viewers: Option<&[i32]>) -> Option<Arc<[i32]>> {
    viewers.map(|v| Arc::<[i32]>::from(v.to_vec()))
}

/// Record one audience list into the state (`None`: every player in the level).
fn set_lid_audience(state: &mut ContainerOpenerState, viewers: Option<&[i32]>) {
    state.viewers = viewers.map(|v| Arc::<[i32]>::from(v.to_vec()));
    state.members = viewers.map(|v| v.iter().copied().collect());
}

/// Union an opener's audience into the recorded list. `None` on either side is "every player in the
/// level" and wins; otherwise only ids not already recorded are appended, and an unchanged list
/// keeps its `Arc` and its set (no allocation for the common single-opener recount).
fn union_audience(
    viewers: &mut Option<Arc<[i32]>>,
    members: &mut Option<rustc_hash::FxHashSet<i32>>,
    open: Option<&[i32]>,
) {
    let Some(open) = open else {
        // "Every player in the level" wins over any narrowed list.
        *viewers = None;
        *members = None;
        return;
    };
    let Some(current) = viewers.as_ref() else { return };
    let Some(set) = members.as_mut() else { return };
    let mut added: Vec<i32> = Vec::new();
    for eid in open {
        if set.insert(*eid) {
            added.push(*eid);
        }
    }
    if added.is_empty() {
        return;
    }
    let mut merged = Vec::with_capacity(current.len() + added.len());
    merged.extend_from_slice(current);
    merged.extend_from_slice(&added);
    *viewers = Some(Arc::from(merged));
}

/// The players an opening edge must reach because they joined a lid's audience: everyone who was
/// not in the recorded audience. `None` when nobody joined.
enum AudienceDelta {
    /// Broadcast to all, except these (the old silent audience).
    Exclude(Arc<[i32]>),
    /// Broadcast only to these (the joining opener's audience minus the old one).
    Include(Arc<[i32]>),
}

impl AudienceDelta {
    fn between(old: Option<&Arc<[i32]>>, old_members: Option<&rustc_hash::FxHashSet<i32>>, open: Option<&[i32]>) -> Option<Self> {
        let old = old?;
        match open {
            None => Some(AudienceDelta::Exclude(old.clone())),
            Some(open) => {
                let newly: Vec<i32> = open
                    .iter()
                    .copied()
                    .filter(|eid| old_members.is_none_or(|m| !m.contains(eid)))
                    .collect();
                (!newly.is_empty()).then(|| AudienceDelta::Include(Arc::from(newly)))
            }
        }
    }
}

/// What one open did to a lid's recorded audience.
struct LidChange {
    /// The audience this container's events must address (an `Arc` clone, never a rebuilt list).
    audience: Option<Arc<[i32]>>,
    /// Whether the lid is still only silently open.
    silent: bool,
    /// A non-silent opener joined a lid that was only silently open: the guest suppressed the 0→1
    /// visible half of `onOpen`, so the caller plays it now. This is independent of `edge`: the
    /// widened audience may add nobody (every player already saw the silent lid, or the guest
    /// narrowed the opener's audience to ids already in it), but the level-wide barrel `open` state
    /// and the sound still have to happen.
    revealed: bool,
    /// The clients that joined the audience through this open (a reveal or a plain union) and so
    /// never saw the lid's opening event. A shulker client opens its lid only on `b1 == 1`
    /// (`ShulkerBoxBlockEntity`), so they need a synthetic `(1,1)` first.
    edge: Option<AudienceDelta>,
}

/// The sticky lid audience (`BMC-55`): record the audience and `silent` flag of the open that
/// raised the lid off zero, widen both when a non-silent opener joins — clearing `silent`, since
/// the lid is visible to both from then on — and union on every other open.
///
/// The caller plays the visible half of `onOpen` when `revealed` (the guest suppressed it at the 0→1
/// edge) and addresses the shulker `(1,1)` opening edge to `edge`.
///
/// `first_open` is `previous == 0` for a `ContainerOpenersCounter` container. A shulker box keeps
/// its count on the block entity (`ShulkerBoxBlockEntity.openCount`) and passes
/// `previous <= 0`, because `startOpen` clamps a stale negative first.
fn change_lid_audience(
    server: &mut beichen_state::ServerState,
    key: ContainerKey,
    first_open: bool,
    viewers: Option<&[i32]>,
    silent: bool,
) -> LidChange {
    let state = server.worlds_mut().container_opener_states.entry(key).or_default();
    if first_open {
        set_lid_audience(state, viewers);
        state.silent = silent;
        return LidChange { audience: state.viewers.clone(), silent: state.silent, revealed: false, edge: None };
    }
    // A viewer may now see the lid: widen to both audiences and clear `silent`; the edge game
    // event stays skipped (vanilla only posts `CONTAINER_OPEN` at 0→1). Every other open unions.
    let revealed = !silent && state.silent;
    let edge = AudienceDelta::between(state.viewers.as_ref(), state.members.as_ref(), viewers);
    union_audience(&mut state.viewers, &mut state.members, viewers);
    if revealed {
        state.silent = false;
    }
    LidChange { audience: state.viewers.clone(), silent: state.silent, revealed, edge }
}

/// `ContainerOpenersCounter.incrementOpeners` / `decrementOpeners`
/// (`ContainerOpenersCounter`). The caller performs the 0→1 / 1→0 `onOpen`/`onClose`
/// edge and always performs `openerCountChanged` with the returned pair.
///
/// The decrement is floored at zero: vanilla guards `decrementOpeners` behind
/// `!blockEntity.remove` (`ChestBlockEntity`), so a counter that a block-entity
/// replacement already dropped is never decremented; a close through a menu that outlived the
/// reset (a chest family block change `menus::still_valid` accepts) must not wrap to `-1` and
/// broadcast count 255. Such a close is not a 1→0 edge either — the callers fire `onClose` only
/// when `previous > 0` and the count reaches zero.
///
/// `viewers` and `silent` are the audience the guest hook gave this open
/// (`ServerHooks::on_container_open`); the open that raises the counter off zero records them for
/// the five-tick recount and for every later close, so a guest-narrowed open never leaks through
/// another opener's events.
///
/// A NON-silent opener joining a container that was only silently open makes the lid visible: the
/// recorded audience widens to both, `silent` clears, and the visible half of `onOpen` (the open
/// sound and the barrel's `open` state, not the already-skipped edge game event) runs once for the
/// widened audience. The widening is sticky until the counter returns to zero — a later silent
/// close must still reach every client, or their lid stays open.
fn change_container_openers(server: &mut beichen_state::ServerState, key: ContainerKey, opening: bool, opener: Option<i32>, viewers: Option<&[i32]>, silent: bool) -> (i32, i32) {
    let previous = server.worlds().chest_open_counts.get(&key).copied().unwrap_or(0);
    let current = if opening { previous + 1 } else { (previous - 1).max(0) };
    if current == 0 {
        server.worlds_mut().chest_open_counts.remove(&key);
    } else {
        server.worlds_mut().chest_open_counts.insert(key, current);
    }

    let range = opener.map_or(0.0, |eid| container_user_range(server, eid));
    {
        let state = server.worlds_mut().container_opener_states.entry(key).or_default();
        if opening {
            if let Some(eid) = opener {
                if !state.openers.contains(&eid) {
                    state.openers.push(eid);
                }
            }
            state.max_interaction_range = state.max_interaction_range.max(range);
        } else if let Some(eid) = opener {
            state.openers.retain(|open| *open != eid);
        }
    }
    let mut reveal: Option<Option<Arc<[i32]>>> = None;
    if opening {
        let change = change_lid_audience(server, key, previous == 0, viewers, silent);
        if change.revealed {
            reveal = Some(change.audience);
        }
        if previous == 0 {
            schedule_recheck(server, key);
        }
    } else if current == 0 {
        server.worlds_mut().container_opener_states.remove(&key);
        server.worlds_mut().container_rechecks.retain(|(pending, _)| *pending != key);
    }
    if let Some(audience) = reveal {
        container_visible_open(server, key, audience.as_deref());
    }
    (previous, current)
}

fn player_owns_container(p: &beichen_player::Player, level: beichen_state::level::LevelId, pos: BlockPos, kind: CounterKind) -> bool {
    if p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR {
        return false;
    }
    let Some(menu) = p.open_menu.as_ref() else { return false };
    match (&menu.kind, kind) {
        (MenuKind::Chest { pos: open, pos2, .. }, CounterKind::Chest) => *open == pos || *pos2 == Some(pos),
        (MenuKind::Chest { pos: open, .. }, CounterKind::Barrel) => *open == pos,
        (MenuKind::EnderChest { pos: open }, CounterKind::EnderChest) => *open == pos,
        _ => false,
    }
}

fn golem_owns_chest(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, opened: BlockPos) -> bool {
    if opened == pos {
        return true;
    }
    let world = &server.level(level).world;
    let state = world.block_state(opened);
    if !beichen_world::blocks::misc::is_chest_family(state.block().name()) || state.property("type") == Some("single") {
        return false;
    }
    let (sx, _, sz) = beichen_world::blocks::dir::step(beichen_world::blocks::misc::chest_connected_dir(state));
    BlockPos::new(opened.x + sx, opened.y, opened.z + sz) == pos
}

/// `ContainerOpenersCounter.hasContainerOpen` for an identity recorded by an earlier
/// increment. The search box is the vanilla `AABB(pos).inflate(maxInteractionRange + 4.0)`.
fn opener_if_owned(server: &beichen_state::ServerState, key: ContainerKey, eid: i32, search: mc_data::math::Aabb, kind: CounterKind) -> Option<f64> {
    let (level, pos) = key;
    if let Some(p) = server.players().players.get(&eid) {
        if !player_owns_container(p, level, pos, kind) {
            return None;
        }
        let bounds = beichen_player::movement::player_box(p.pose, p.pos);
        return search.intersects(&bounds).then(|| p.attributes.value_now("block_interaction_range"));
    }
    if kind != CounterKind::Chest {
        return None;
    }
    let e = server.entity_of(eid)?;
    if e.removed || e.level != level {
        return None;
    }
    let beichen_player::entity::store::EntData::Mob(mob) = &e.data else { return None };
    let beichen_player::entity::living::MobVariant::CopperGolem { opened_chest_pos, .. } = &mob.variant else { return None };
    let opened = (*opened_chest_pos)?;
    if !golem_owns_chest(server, level, pos, opened) {
        return None;
    }
    search.intersects(&crate::piston_entities::store_box(e)).then_some(3.0)
}

fn chest_edge_sound(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, state: mc_data::block::BlockState, opening: bool, viewers: Option<&[i32]>) {
    let name = state.block().name();
    let ty = state.property("type").unwrap_or("single");
    if ty == "left" {
        return;
    }
    let (open_sound, close_sound) = chest_sounds(name);
    let mut x = pos.x as f64 + 0.5;
    let y = pos.y as f64 + 0.5;
    let mut z = pos.z as f64 + 0.5;
    if ty == "right" {
        let d = beichen_world::blocks::misc::chest_connected_dir(state);
        let (sx, _, sz) = beichen_world::blocks::dir::step(d);
        x += sx as f64 * 0.5;
        z += sz as f64 * 0.5;
    }
    let pitch = server.game_rng().next_f32() * 0.1 + 0.9;
    crate::entities::broadcast_sound_viewers(
        server,
        level,
        if opening { open_sound } else { close_sound },
        mc_data::math::Vec3::new(x, y, z),
        SoundSource::Blocks,
        0.5,
        pitch,
        viewers,
    );
}

fn barrel_edge(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, state: mc_data::block::BlockState, opening: bool, silent: bool, viewers: Option<&[i32]>) {
    crate::entities::broadcast_sound_viewers(
        server,
        level,
        if opening { "minecraft:block.barrel.open" } else { "minecraft:block.barrel.close" },
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks,
        0.5,
        0.9,
        viewers,
    );
    if opening && silent {
        return;
    }
    let changed = beichen_world::blocks::set(state, "open", if opening { "true" } else { "false" });
    server.set_block(level, pos, changed, beichen_world::update::flags::UPDATE_ALL);
}

fn ender_edge_sound(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, opening: bool, viewers: Option<&[i32]>) {
    crate::entities::broadcast_sound_viewers(
        server,
        level,
        if opening { "minecraft:block.ender_chest.open" } else { "minecraft:block.ender_chest.close" },
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks,
        0.5,
        0.9,
        viewers,
    );
}

/// The counter's `onOpen`/`onClose`, followed by its edge `CONTAINER_OPEN`/`CONTAINER_CLOSE`.
fn container_edge(server: &mut beichen_state::ServerState, key: ContainerKey, opening: bool, opener: Option<i32>, silent: bool, viewers: Option<&[i32]>) {
    let (level, pos) = key;
    let state = server.level(level).world.block_state(pos);
    let Some(kind) = counter_kind(state.block().name()) else { return };
    match kind {
        CounterKind::Chest => chest_edge_sound(server, level, pos, state, opening, viewers),
        CounterKind::Barrel => barrel_edge(server, level, pos, state, opening, silent, viewers),
        CounterKind::EnderChest => ender_edge_sound(server, level, pos, opening, viewers),
    }
    container_game_event(
        server,
        level,
        if opening { beichen_world::game_event::GameEvent::CONTAINER_OPEN } else { beichen_world::game_event::GameEvent::CONTAINER_CLOSE },
        pos,
        opener,
        silent,
    );
}

/// The visible half of `onOpen` without the counter's edge game event: the open sound for the
/// container's kind, plus the barrel's `open=true` block state (`BarrelBlockEntity.updateBlockState`,
/// `BarrelBlockEntity`). Used when a non-silent opener joins a container that was only
/// silently open: the guest suppressed vanilla's 0→1 `onOpen`, so the port plays its visible
/// effects as soon as a viewer is allowed to see the lid. Vanilla posts `CONTAINER_OPEN` only at
/// the 0→1 edge (`ContainerOpenersCounter`), so the join posts no game event.
fn container_visible_open(server: &mut beichen_state::ServerState, key: ContainerKey, viewers: Option<&[i32]>) {
    let (level, pos) = key;
    let state = server.level(level).world.block_state(pos);
    let Some(kind) = counter_kind(state.block().name()) else { return };
    match kind {
        CounterKind::Chest => chest_edge_sound(server, level, pos, state, true, viewers),
        CounterKind::Barrel => barrel_edge(server, level, pos, state, true, false, viewers),
        CounterKind::EnderChest => ender_edge_sound(server, level, pos, true, viewers),
    }
}

/// `openerCountChanged`: chest and ender chest send action 1 / count; barrel's override is empty
/// (`BarrelBlockEntity`). Vanilla calls this even when a recount leaves the count equal.
fn container_count_changed(server: &mut beichen_state::ServerState, key: ContainerKey, current: i32, viewers: Option<&[i32]>) {
    let (level, pos) = key;
    let state = server.level(level).world.block_state(pos);
    if matches!(counter_kind(state.block().name()), Some(CounterKind::Chest | CounterKind::EnderChest)) {
        broadcast_block_event_viewers(server, level, pos, 1, current as u8, state.block(), viewers);
    }
}

fn has_counter_block_entity(server: &beichen_state::ServerState, key: ContainerKey, kind: CounterKind) -> bool {
    let world = &server.level(key.0).world;
    let Some(id) = world.block_entity(key.1).and_then(|be| be.get_str("id")) else { return false };
    match kind {
        CounterKind::Chest => beichen_world::blocks::misc::is_chest_family(id),
        CounterKind::Barrel => id == "minecraft:barrel",
        CounterKind::EnderChest => id == "minecraft:ender_chest",
    }
}

fn recheck_container(server: &mut beichen_state::ServerState, key: ContainerKey) {
    forget_replaced_container_counters(server, key.0);
    let state = server.level(key.0).world.block_state(key.1);
    let Some(kind) = counter_kind(state.block().name()) else {
        forget_container_counter(server, key);
        return;
    };
    if !has_counter_block_entity(server, key, kind) {
        forget_container_counter(server, key);
        return;
    }
    let Some(counter) = server.worlds().container_opener_states.get(&key) else {
        forget_container_counter(server, key);
        return;
    };
    let inflate = counter.max_interaction_range + 4.0;
    // The recount is the same lid/game-event obligation as the open that started the counter, so
    // it reuses the audience and `silent` flag that open recorded (`ServerHooks::on_container_open`
    // owns `viewers`; a guest-narrowed or silent open must not leak through the periodic resend).
    let viewers = counter.viewers.clone();
    let silent = counter.silent;
    let search = mc_data::math::Aabb::new(
        key.1.x as f64 - inflate,
        key.1.y as f64 - inflate,
        key.1.z as f64 - inflate,
        key.1.x as f64 + 1.0 + inflate,
        key.1.y as f64 + 1.0 + inflate,
        key.1.z as f64 + 1.0 + inflate,
    );
    let mut openers = server.worlds_mut().container_opener_states.get_mut(&key).map(|s| std::mem::take(&mut s.openers)).unwrap_or_default();
    let mut max_interaction_range: f64 = 0.0;
    let mut i = 0;
    while i < openers.len() {
        if let Some(range) = opener_if_owned(server, key, openers[i], search, kind) {
            max_interaction_range = max_interaction_range.max(range);
            i += 1;
        } else {
            openers.swap_remove(i);
        }
    }
    let current = openers.len() as i32;
    let previous = server.worlds().chest_open_counts.get(&key).copied().unwrap_or(0);
    if previous != current && ((current > 0 && previous == 0) || current == 0) {
        container_edge(server, key, current > 0, None, silent, viewers.as_deref());
    }
    if current == 0 {
        server.worlds_mut().chest_open_counts.remove(&key);
        server.worlds_mut().container_opener_states.remove(&key);
    } else {
        server.worlds_mut().chest_open_counts.insert(key, current);
        let counter = server.worlds_mut().container_opener_states.get_mut(&key).expect("counter retained during recount");
        counter.openers = openers;
        counter.max_interaction_range = max_interaction_range;
    }
    container_count_changed(server, key, current, viewers.as_deref());
    if current > 0 {
        schedule_recheck(server, key);
    }
}

/// The scheduled `ChestBlock.tick` / `BarrelBlock.tick` / `EnderChestBlock.tick` bodies
/// (`ContainerOpenersCounter.scheduleRecheck`). Shulker boxes have no such tick.
pub fn recheck_openers(server: &mut beichen_state::ServerState) {
    if server.worlds().container_rechecks.is_empty() {
        return;
    }
    let mut pending = std::mem::take(&mut server.worlds_mut().container_rechecks);
    let mut i = 0;
    while i < pending.len() {
        let (key, due) = pending[i];
        if due > server.level(key.0).world_ticks.game_time() {
            i += 1;
        } else {
            pending.swap_remove(i);
            recheck_container(server, key);
        }
    }
    server.worlds_mut().container_rechecks.append(&mut pending);
}

/// `StonecutterBlock.useWithoutItem` (`StonecutterBlock`) —
/// `player.openMenu` with `container.stonecutter` + the menu's selected-recipe
/// data slot.
pub fn open_stonecutter_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    open_simple_workstation(server, player_id, pos, "minecraft:stonecutter", "minecraft:stonecutter", "container.stonecutter", beichen_menu::menus::stonecutter_menu);
}

/// `LoomBlock.useWithoutItem` (`LoomBlock`) — title
/// `container.loom`.
pub fn open_loom_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    open_simple_workstation(server, player_id, pos, "minecraft:loom", "minecraft:loom", "container.loom", beichen_menu::menus::loom_menu);
}

/// `CartographyTableBlock.useWithoutItem` (`CartographyTableBlock`)
/// — title `container.cartography_table`.
pub fn open_cartography_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    open_simple_workstation(server, player_id, pos, "minecraft:cartography_table", "minecraft:cartography_table", "container.cartography_table", beichen_menu::menus::cartography_menu);
}

/// Shared open shape for the stateless workstation menus (no block entity):
/// close-return the previous menu's inputs, bump `containerCounter`, send
/// `OpenScreen` + the full content/data sync.
fn open_simple_workstation(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    block_name: &str,
    menu_name: &str,
    title_key: &str,
    build: fn(BlockPos, i32) -> beichen_menu::Menu,
) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let lid = server.player_level(player_id);
    if server.level(lid).world.block_state(pos).block().name() != block_name {
        return;
    }
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", menu_name).unwrap_or(0);
    let menu = build(pos, id);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable(title_key),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `BarrelBlock.useWithoutItem` (`BarrelBlock`)
/// calls `openMenu` only with a barrel block entity.
pub fn open_barrel_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    // The barrel is in the opener's dimension (`BarrelBlock.useWithoutItem` runs on `level`).
    let level = server.player_level(player_id);
    forget_replaced_container_counters(server, level);
    let world = &server.level(level).world;
    let state = world.block_state(pos);
    if state.block().name() != "minecraft:barrel"
        || world.block_entity(pos).and_then(|be| be.get_str("id")) != Some("minecraft:barrel")
    {
        return false;
    }
    crate::inventory::close_open_menu_for_replace(server, player_id);
    // `BarrelBlockEntity.createMenu` (`BarrelBlockEntity`)
    // → `RandomizableContainerBlockEntity.createMenu`: `canOpen`
    // then `unpackLootTable(player)` before the menu snapshots `Items`.
    if !crate::chest_loot::can_open_container(server, level, pos, player_id) {
        return false;
    }
    crate::chest_loot::unpack_loot_table(
        server,
        level,
        pos,
        Some(player_id),
    );
    let mut contents = vec![beichen_menu::empty_stack(); 27];
    if let Some(be) = server.level(level).world.block_entity(pos) {
        contents = beichen_world::items_nbt::items_from_be(be, 27);
    }
    let cid = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type =
        mc_data::registry::protocol_id("minecraft:menu", "minecraft:generic_9x3").unwrap_or(2);
    let mut menu = beichen_menu::menus::chest_menu(pos, None, cid, 3, contents);
    menu.id = cid;
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    p.container_counter = cid;
    {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
            container_id: cid,
            menu_type,
            title: mc_protocol::text::Text::translatable("container.barrel"),
        });
    }
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
    // `BarrelBlockEntity.startOpen` (`BarrelBlockEntity`) counts
    // nobody who is a spectator, so `openersCounter.incrementOpeners` never
    // runs: no `onOpen` lid state, no open sound and no `CONTAINER_OPEN`
    // (`ContainerOpenersCounter`). The menu itself opened above —
    // a spectator still gets the screen (`ServerPlayerGameMode.useItemOn`,
    // `ServerPlayerGameMode`).
    let spectator = server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR);
    if !spectator {
        let (viewers, silent) = plugin_open_viewers(server, player_id, level, pos, "minecraft:barrel");
        let (previous, _) = change_container_openers(server, (level, pos), true, Some(player_id), viewers.as_deref(), silent);
        if previous == 0 {
            container_edge(server, (level, pos), true, Some(player_id), silent, viewers.as_deref());
        }
    }
    true
}

/// `BarrelBlockEntity.onClose` — `updateBlockState(state, false)`.
/// `opener` is the player whose menu closed (`ContainerOpenersCounter
/// .decrementOpeners`'s `entity`). `BarrelBlockEntity.stopOpen`
/// (`BarrelBlockEntity`) counts nobody who is a spectator, so a
/// spectator's close is a no-op — the lid stays with the real openers.
pub fn close_barrel(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, opener: Option<i32>, silent: Option<&[i32]>) {
    if opener.is_some_and(|eid| {
        server.players().players.get(&eid).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
    }) {
        return;
    }
    if server.level(level).world.block_state(pos).block().name() != "minecraft:barrel" {
        return;
    }
    // The lid addresses the audience the counter recorded: once a visible opener opened the barrel
    // the widening is sticky, so a silent closer still plays the close sound to the clients that
    // see the lid (`container_lid_audience`). A counter already dropped falls back to the closer's.
    let key = (level, pos);
    let before = container_lid_audience(server, key);
    let (previous, current) = change_container_openers(server, key, false, opener, None, false);
    let (lid_viewers, lid_silent) = before.unwrap_or((arc_audience(silent), silent.is_some()));
    // `BarrelBlockEntity.stopOpen` (`BarrelBlockEntity`) reaches `decrementOpeners`
    // only on a live block entity; a barrel a menu outlived starts at zero, so its close has no
    // 1→0 edge to play (no close sound, no `CONTAINER_CLOSE`, no `open=false` write).
    if previous > 0 && current == 0 {
        container_edge(server, key, false, opener, lid_silent, lid_viewers.as_deref());
    }
}

/// `ShulkerBoxBlock.canOpen` (`ShulkerBoxBlock`):
/// only a closed box checks the half-block swept by the opening lid.
fn shulker_lid_clear(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, state: mc_data::block::BlockState) -> bool {
    use beichen_player::entity::{living::MobVariant, store::EntData};
    use beichen_world::blocks::dir;
    use mc_data::math::Aabb;
    use mc_physics::AabbExt;

    if server.level(level).world.shulker_box(pos).is_some_and(|b| b.animation_status != shulker::AnimationStatus::Closed) {
        return true;
    }
    let facing = state.property("facing").and_then(dir::from_name).unwrap_or(dir::UP);
    let (x, y, z) = dir::step(facing);
    let (x, y, z) = (f64::from(x), f64::from(y), f64::from(z));
    // `Shulker.getProgressDeltaAabb` (`Shulker`)
    // for size 1 and progress 0 → 0.5.
    let lid = Aabb::UNIT.expanded_towards(x * 0.5, y * 0.5, z * 0.5)
        .contracted(-x, -y, -z)
        .moved(f64::from(pos.x), f64::from(pos.y), f64::from(pos.z))
        .inflated_uniform(-1.0e-6);
    if !server.no_collision( level, lid) {
        return false;
    }
    // No source entity: `EntityGetter.getEntityCollisions`
    // (`EntityGetter`) checks hard-collidable entities only.
    let lid = lid.inflated_uniform(1.0e-7);
    let entities = &mut server.level_mut(level).entities;
    let mut candidates = Vec::new();
    entities.nearby_entity_eids(lid, &mut candidates);
    !candidates.into_iter().filter_map(|id| entities.get(id)).any(|e| {
        if e.removed {
            return false;
        }
        let solid = match &e.data {
            EntData::Boat(_) => true,
            EntData::Mob(m) if m.living.health > 0.0 => match m.variant {
                MobVariant::Shulker { .. } => true,
                MobVariant::HappyGhast { .. } => {
                    m.age >= 0 && beichen_state::entity_util::happy_ghast_is_on_still_timeout(m)
                }
                _ => false,
            },
            _ => false,
        };
        solid && crate::piston_entities::store_box(e).intersects(&lid)
    })
}

/// `ShulkerBoxBlock.useWithoutItem` (`ShulkerBoxBlock`)
/// calls `openMenu` only for a shulker box whose lid can open.
pub fn open_shulker_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    let level = server.player_level(player_id);
    forget_replaced_container_counters(server, level);
    let world = &server.level(level).world;
    let state = world.block_state(pos);
    if !shulker::is_shulker_box(state.block().name())
        || world.block_entity(pos).and_then(|be| be.get_str("id")) != Some("minecraft:shulker_box")
        || !shulker_lid_clear(server, level, pos, state)
    {
        return false;
    }
    crate::inventory::close_open_menu_for_replace(server, player_id);
    // `RandomizableContainerBlockEntity.createMenu`: a pending
    // loot table rolls into the box's `Items` before `ensure_shulker_box`
    // seeds the runtime slots.
    if !crate::chest_loot::can_open_container(server, level, pos, player_id) {
        return false;
    }
    crate::chest_loot::unpack_loot_table(
        server,
        level,
        pos,
        Some(player_id),
    );
    let contents = {
        let world = &mut server.level_mut(level).world;
        world.ensure_shulker_box(pos);
        world
            .shulker_box(pos)
            .map(|s| s.items.to_vec())
            .unwrap_or_else(|| vec![beichen_menu::empty_stack(); 27])
    };
    let cid = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type =
        mc_data::registry::protocol_id("minecraft:menu", "minecraft:shulker_box").unwrap_or(20);
    let mut menu = beichen_menu::menus::shulker_menu(pos, cid, contents);
    menu.id = cid;
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    p.container_counter = cid;
    {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
            container_id: cid,
            menu_type,
            title: mc_protocol::text::Text::translatable("container.shulkerBox"),
        });
    }
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
    let (viewers, silent) = plugin_open_viewers(server, player_id, level, pos, "minecraft:shulker_box");
    on_shulker_open(server, level, pos, state.block(), Some(player_id), silent, viewers.as_deref());
    true
}

/// `ShulkerBoxBlockEntity.startOpen`: openCount++, block event, sound on the
/// first opener — and on that same 0→1 edge `level.gameEvent(containerUser,
/// CONTAINER_OPEN, worldPosition)` (`ShulkerBoxBlockEntity`).
/// The whole body is under `!containerUser.getLivingEntity().isSpectator()`
/// so a spectator's open changes nothing.
///
/// 26.3 gives a shulker box no `ContainerOpenersCounter`, but the guest-narrowed
/// audience (`ServerHooks::on_container_open`) and the sticky widening are the same
/// obligation as a chest's (`change_lid_audience`): every count and sound this lid
/// sends addresses the audience the raise-off-zero open recorded until the count
/// returns to zero.
pub fn on_shulker_open(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    block: mc_data::block::Block,
    opener: Option<i32>,
    silent: bool,
    viewers: Option<&[i32]>,
) {
    if opener.is_some_and(|eid| {
        server.players().players.get(&eid).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
    }) {
        return;
    }
    let key = (level, pos);
    let (previous, count) = {
        let world = &mut server.level_mut(level).world;
        world.ensure_shulker_box(pos);
        match world.shulker_box_mut(pos) {
            Some(sb) => {
                let previous = sb.open_count;
                (previous, sb.start_open())
            }
            None => return,
        }
    };
    let LidChange { audience: lid_viewers, silent: lid_silent, revealed, edge } =
        change_lid_audience(server, key, previous <= 0, viewers, silent);
    if let Some(delta) = edge.as_ref() {
        // `ShulkerBoxBlockEntity.triggerEvent` opens the lid only for `b1 == 1`
        // (`ShulkerBoxBlockEntity`); the real count below is `2`, which a client only
        // stores. A client that joined the audience without seeing the opening edge (a silent lid
        // that became visible, or a viewer who gained visibility after the first open) needs a
        // synthetic 0→1 opening event before the count, or its lid stays closed until some later
        // close.
        let (include, exclude) = match delta {
            AudienceDelta::Include(newly) => {
                let set: rustc_hash::FxHashSet<i32> = newly.iter().copied().collect();
                (Some(set), None)
            }
            AudienceDelta::Exclude(old) => {
                let set: rustc_hash::FxHashSet<i32> = old.iter().copied().collect();
                (None, Some(set))
            }
        };
        broadcast_block_event_filter(server, level, pos, 1, 1, block, include.as_ref(), exclude.as_ref());
    }
    trigger_shulker_event(server, level, pos, count, block, lid_viewers.as_deref());
    if previous <= 0 {
        crate::entities::broadcast_sound_viewers(
            server,
            level,
            "minecraft:block.shulker_box.open",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            0.5,
            0.9,
            lid_viewers.as_deref(),
        );
        container_game_event(
            server,
            level,
            beichen_world::game_event::GameEvent::CONTAINER_OPEN,
            pos,
            opener,
            lid_silent,
        );
    } else if revealed {
        // A non-silent opener joined a lid that was only silently open: the guest suppressed the
        // 0→1 sound, so play it now for the widened audience. `CONTAINER_OPEN` stays skipped —
        // vanilla posts it at the 0→1 edge only.
        crate::entities::broadcast_sound_viewers(
            server,
            level,
            "minecraft:block.shulker_box.open",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            0.5,
            0.9,
            lid_viewers.as_deref(),
        );
    }
}

/// `ShulkerBoxBlockEntity.stopOpen` — openCount--, block event, close sound
/// once the last opener left, then `level.gameEvent(containerUser,
/// CONTAINER_CLOSE, worldPosition)` on that edge
/// (`ShulkerBoxBlockEntity`). The whole body is under
/// `!containerUser.getLivingEntity().isSpectator()`, so a
/// spectator's close changes nothing — the count keeps the real openers.
///
/// A box the menu outlived (recoloured under it: `ShulkerBoxMenu.stillValid`
/// accepts any `ShulkerBoxBlock`) starts at zero, and `stop_open` reports that
/// no-op — vanilla's `!remove` guard skips the block event, the sound and the
/// game event, so nothing here may reach the fresh box.
///
/// A close addresses the audience the raise-off-zero open recorded
/// (`change_lid_audience`), not the closing player's own list: a vanished
/// opener closing last after a visible opener joined must still deliver count
/// 0 and the close sound to every client that sees the lid.
pub fn on_shulker_close(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    block: mc_data::block::Block,
    opener: Option<i32>,
    silent: Option<&[i32]>,
) {
    if opener.is_some_and(|eid| {
        server.players().players.get(&eid).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
    }) {
        return;
    }
    let key = (level, pos);
    let before = container_lid_audience(server, key);
    let count = {
        let world = &mut server.level_mut(level).world;
        let Some(sb) = world.shulker_box_mut(pos) else { return };
        match sb.stop_open() {
            Some(count) => count,
            None => return,
        }
    };
    let (lid_viewers, lid_silent) = before.unwrap_or((arc_audience(silent), silent.is_some()));
    trigger_shulker_event(server, level, pos, count, block, lid_viewers.as_deref());
    if count <= 0 {
        server.worlds_mut().container_opener_states.remove(&key);
        server.worlds_mut().container_rechecks.retain(|(pending, _)| *pending != key);
        crate::entities::broadcast_sound_viewers(
            server,
            level,
            "minecraft:block.shulker_box.close",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            0.5,
            0.9,
            lid_viewers.as_deref(),
        );
        container_game_event(
            server,
            level,
            beichen_world::game_event::GameEvent::CONTAINER_CLOSE,
            pos,
            opener,
            lid_silent,
        );
    }
}

/// `ServerLevel.doBlockEvent` + packet fanout for shulker event 1.
fn trigger_shulker_event(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, count: i32, block: mc_data::block::Block, viewers: Option<&[i32]>) {
    {
        let world = &mut server.level_mut(level).world;
        if let Some(sb) = world.shulker_box_mut(pos) {
            sb.trigger_event(shulker::EVENT_SET_OPEN_COUNT, count);
        }
    }
    broadcast_block_event_viewers(server, level, pos, 1, count as u8, block, viewers);
}

/// `EnderChestBlock.useWithoutItem` (`EnderChestBlock`):
/// the player's `EnderItems` menu needs an ender chest block entity with no conductor above it.
pub fn open_ender_chest_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    let level = server.player_level(player_id);
    forget_replaced_container_counters(server, level);
    let world = &server.level(level).world;
    let state = world.block_state(pos);
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if state.block().name() != "minecraft:ender_chest"
        || world.block_entity(pos).and_then(|be| be.get_str("id")) != Some("minecraft:ender_chest")
        || world.block_state(above).physics().is_redstone_conductor
    {
        return false;
    }
    crate::inventory::close_open_menu_for_replace(server, player_id);
    let contents: Vec<ItemStack> = server
        .players().players
        .get(&player_id)
        .map(|p| p.ender_items.iter().map(|s| s.0.clone().unwrap_or_else(beichen_menu::empty_stack)).collect())
        .unwrap_or_else(|| vec![beichen_menu::empty_stack(); 27]);
    let cid = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type =
        mc_data::registry::protocol_id("minecraft:menu", "minecraft:generic_9x3").unwrap_or(2);
    let mut menu = beichen_menu::menus::ender_chest_menu(pos, cid, contents);
    menu.id = cid;
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    p.container_counter = cid;
    {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
            container_id: cid,
            menu_type,
            title: mc_protocol::text::Text::translatable("container.enderchest"),
        });
    }
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
    // `EnderChestBlockEntity.startOpen` (`EnderChestBlockEntity`)
    // counts nobody who is a spectator, so `incrementOpeners` never runs: no
    // lid block event, no open sound and no `CONTAINER_OPEN`
    // (`ContainerOpenersCounter`). The menu itself opened above.
    let spectator = server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR);
    if !spectator {
        let (viewers, silent) = plugin_open_viewers(server, player_id, level, pos, "minecraft:ender_chest");
        let (previous, current) = change_container_openers(server, (level, pos), true, Some(player_id), viewers.as_deref(), silent);
        if previous == 0 {
            container_edge(server, (level, pos), true, Some(player_id), silent, viewers.as_deref());
        }
        // `openerCountChanged` sends action 1 / current on every change.
        container_count_changed(server, (level, pos), current, viewers.as_deref());
    }
    true
}

/// Shulker write-back: menu locals → the ticking BE, then cache the exact
/// persisted list on the live menu so the next click cannot use an ABA-stale copy.
pub fn flush_shulker(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::Shulker { .. }) {
        return;
    }
    let Some(mut menu) = server.players_mut().players.get_mut(&player_id).and_then(|p| p.open_menu.take()) else { return };
    let lid = open_menu_level(server, player_id);
    beichen_menu::menus::flush_shulker(&mut menu, &mut server.level_mut(lid).world);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.open_menu = Some(menu);
    }
}

/// `Container.setChanged` for the block entities an open menu writes back: the comparators that
/// read them update (`BlockEntity.setChanged`, `BlockEntity`). Vanilla runs it per
/// `setItem`; the menu flush is the port's batch of those writes. A pulse that changes nothing
/// leaves every comparator output as it was, so the batch is safe.
pub fn pulse_menu_containers(server: &mut beichen_state::ServerState, player_id: i32, menu: &beichen_menu::Menu) {
    use beichen_menu::MenuKind as K;
    let cells: Vec<BlockPos> = match menu.kind {
        K::Chest { pos, pos2, .. } => std::iter::once(pos).chain(pos2).collect(),
        K::Hopper { pos } | K::Dispenser { pos } | K::Crafter { pos } | K::Brewing { pos } | K::Shulker { pos } => vec![pos],
        K::Furnace { pos, .. } => vec![pos],
        _ => return,
    };
    let lid = open_menu_level(server, player_id);
    for pos in cells {
        beichen_world::behavior::block_entity_changed(&mut server.level_ctx(lid), pos);
    }

}

/// Hopper, dispenser and crafter write-back: menu locals → the block entity's
/// `Items`, updating the live menu's snapshot to the list just written.
pub fn flush_item_block(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::Hopper { .. } | MenuKind::Dispenser { .. } | MenuKind::Crafter { .. }) {
        return;
    }
    let Some(mut menu) = server.players_mut().players.get_mut(&player_id).and_then(|p| p.open_menu.take()) else { return };
    let lid = open_menu_level(server, player_id);
    beichen_menu::menus::flush_item_block(&mut menu, &mut server.level_mut(lid).world);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.open_menu = Some(menu);
    }
}

/// `Slot.getItem` (`Slot`):
/// every shared container is authoritative, not only chests. Refresh before a
/// click and the tick's diff so two viewers cannot take the same cached stack.
/// No broadcast here: handleContainerClick installs predictions before diffing.
pub fn refresh_open_menu(server: &mut beichen_state::ServerState, player_id: i32) {
    let lid = open_menu_level(server, player_id);
    let Some(mut menu) = server.players_mut().players.get_mut(&player_id).and_then(|p| p.open_menu.take()) else { return };
    if !menu.block_entities_valid(&server.level(lid).world) {
        // The container's block entity was replaced: `stillValidBlockEntity` (`Container`)
        // already invalidated this menu, so refreshing it would rebind the old slots to the
        // replacement's `Items`.
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.open_menu = Some(menu);
        }
        return;
    }
    let changed = beichen_menu::menus::refresh_container(&mut menu, &server.level(lid).world);
    match menu.kind {
        MenuKind::Furnace { pos, .. } => {
            crate::furnace::fill_menu(&mut menu, &server.level(lid).world, pos);
        }
        MenuKind::Brewing { pos } => {
            crate::brewing::fill_menu(&mut menu, &server.level(lid).world, pos);
        }
        MenuKind::Lectern { pos } => {
            if let Some(l) = server.level(lid).world.lectern(pos) {
                let stored = l.book.clone().unwrap_or_else(beichen_menu::empty_stack);
                beichen_menu::update_slot(&mut menu.locals[beichen_menu::lectern::BOOK_SLOT], &stored);
                if !menu.data.is_empty() {
                    menu.data[0] = l.page;
                }
            }
        }
        MenuKind::EnderChest { .. } => {
            if let Some(p) = server.players().players.get(&player_id) {
                for (local, stored) in menu.locals.iter_mut().zip(&p.ender_items) {
                    if local != stored {
                        local.clone_from(stored);
                    }
                }
            }
        }
        MenuKind::EntityChest { entity, .. } | MenuKind::EntityHopper { entity } => {
            if let Some(e) = server.entity_of(entity) {
                let items = match &e.data {
                    beichen_player::entity::store::EntData::Boat(boat) if boat.is_chest() => Some(boat.items.as_slice()),
                    beichen_player::entity::store::EntData::Minecart(cart) if cart.kind.is_container() => Some(cart.items.as_slice()),
                    _ => None,
                };
                if let Some(items) = items {
                    for (local, stored) in menu.locals.iter_mut().zip(items) {
                        beichen_menu::update_slot(local, stored);
                    }
                }
            }
        }
        MenuKind::MountInventory { entity, .. } => {
            if let Some(e) = server.entity_of(entity)
                && let beichen_player::entity::store::EntData::Mob(mob) = &e.data
            {
                beichen_menu::update_slot(&mut menu.locals[0], &mob.living.equipment[beichen_player::entity::living::SLOT_SADDLE]);
                beichen_menu::update_slot(&mut menu.locals[1], &mob.living.equipment[beichen_player::entity::living::SLOT_BODY]);
                let items = beichen_state::entity_util::horse_mount_inventory_items_of(mob).unwrap_or(&[]);
                let empty = beichen_menu::empty_stack();
                for (i, local) in menu.locals.iter_mut().skip(2).enumerate() {
                    beichen_menu::update_slot(local, items.get(i).unwrap_or(&empty));
                }
            }
        }
        _ => {}
    }
    if changed && matches!(menu.kind, MenuKind::Crafter { .. }) {
        let (core, worlds, _, _) = server.state_split_mut();
        beichen_menu::menus::refresh_crafter_result(&mut menu, Some(&mut crate::maps::ServerMaps {
            store: &mut core.maps, dir: &worlds.levels[0].world.dir,
        }));
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.open_menu = Some(menu);
    }
}

/// Chest write-back on the click path: the open chest's locals → its block entity's `Items` (a double chest writes both
/// halves), then cache both written lists on the live menu. Vanilla's chest slots are the block entity's own container,
/// so a click that moves a stack is in the chest at once.
pub fn flush_chest(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::Chest { .. }) {
        return;
    }
    let Some(mut menu) = server.players_mut().players.get_mut(&player_id).and_then(|p| p.open_menu.take()) else { return };
    let lid = open_menu_level(server, player_id);
    beichen_menu::menus::flush_chest(&mut menu, &mut server.level_mut(lid).world);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.open_menu = Some(menu);
    }
}

/// `ServerGamePacketListenerImpl.handleContainerSlotStateChanged`
/// (`ServerGamePacketListenerImpl`): a crafter grid slot is
/// toggled. Vanilla ignores spectators and containers that are not the open
/// crafter, then calls `CrafterBlockEntity.setSlotState`
/// (`CrafterBlockEntity`), which only changes an empty slot.
pub fn handle_crafter_slot_state(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    slot_id: i32,
    container_id: i32,
    new_state: bool,
) {
    if server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR) {
        return;
    }
    let Ok(slot) = usize::try_from(slot_id) else { return };
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    let Some(menu) = p.open_menu.as_mut() else { return };
    if menu.id != container_id {
        return;
    }
    let MenuKind::Crafter { pos } = menu.kind else { return };
    if !beichen_menu::menus::set_crafter_slot_state(menu, slot, new_state) {
        return;
    }
    let disabled: [bool; 9] = std::array::from_fn(|i| menu.data[i] != 0);
    let lid = open_menu_level(server, player_id);
    if let Some(mut be) = server.level(lid).world.block_entity(pos).cloned() {
        beichen_world::items_nbt::set_crafter_disabled_slots(&mut be, &disabled);
        server.level_mut(lid).world.set_block_entity(pos, be);
    }
    crate::inventory::broadcast_open_menu(server, player_id);
}

/// `RandomizableContainerBlockEntity.createMenu` (`RandomizableContainerBlockEntity`)
/// for the hopper, dispenser and crafter: `canOpen`, then `unpackLootTable`,
/// then the menu over a snapshot of the block entity's `Items`. Returns false
/// when the player may not open it.
fn open_item_block_menu(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    size: usize,
    menu_name: &str,
    title: &str,
    build: impl FnOnce(i32, Vec<ItemStack>, &mc_nbt::Compound) -> beichen_menu::Menu,
) -> bool {
    let lid = server.player_level(player_id);
    if !crate::chest_loot::can_open_container(server, lid, pos, player_id) {
        return false;
    }
    crate::chest_loot::unpack_loot_table(server, lid, pos, Some(player_id));
    let Some(be) = server.level(lid).world.block_entity(pos).cloned() else { return false };
    let contents = beichen_world::items_nbt::items_from_be(&be, size);
    let cid = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type =
        mc_data::registry::protocol_id("minecraft:menu", menu_name).expect("menu type is in the protocol registry");
    let menu = {
        let mut menu = build(cid, contents, &be);
        menu.bind_block_entities(&server.level(lid).world);
        menu
    };
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    p.container_counter = cid;
    {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
            container_id: cid,
            menu_type,
            title: mc_protocol::text::Text::translatable(title),
        });
    }
    p.open_menu = Some(menu);
    true
}

/// `HopperBlock.useWithoutItem` → `openMenu` (`HopperBlock`): the
/// 5-slot `hopper` menu over the hopper block entity's `Items`.
pub fn open_hopper_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let opened = open_item_block_menu(server, player_id, pos, 5, "minecraft:hopper", "container.hopper", |cid, contents, _| {
        beichen_menu::menus::hopper_menu(pos, cid, contents)
    });
    if opened {
        crate::inventory::broadcast_open_menu_full(server, player_id);
    }
}

/// `DispenserBlock.useWithoutItem` → `openMenu` (`DispenserBlock`):
/// the 3x3 `generic_3x3` menu over a dispenser or dropper block entity. The
/// title follows the block (`DispenserBlockEntity` / `DropperBlockEntity`).
pub fn open_dispenser_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let lid = server.player_level(player_id);
    let title = if server.level(lid).world.block_state(pos).block().name() == "minecraft:dropper" {
        "container.dropper"
    } else {
        "container.dispenser"
    };
    let opened = open_item_block_menu(server, player_id, pos, 9, "minecraft:generic_3x3", title, |cid, contents, _| {
        beichen_menu::menus::dispenser_menu(pos, cid, contents)
    });
    if opened {
        crate::inventory::broadcast_open_menu_full(server, player_id);
    }
}

/// `CrafterBlock.useWithoutItem` → `openMenu` (`CrafterBlock`):
/// the 3x3 `crafter_3x3` menu with the disabled mask and `triggered` read from
/// the block entity (`CrafterBlockEntity`), and the result resolved
/// on open (`CrafterMenu`).
pub fn open_crafter_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let opened = open_item_block_menu(
        server,
        player_id,
        pos,
        9,
        "minecraft:crafter_3x3",
        "container.crafter",
        |cid, contents, be| {
            beichen_menu::menus::crafter_menu(
                pos,
                cid,
                contents,
                beichen_world::items_nbt::crafter_disabled_slots(be),
                beichen_world::items_nbt::crafter_triggered(be),
            )
        },
    );
    if opened {
        refresh_open_crafter_result(server, player_id);
        crate::inventory::broadcast_open_menu_full(server, player_id);
    }
}

/// Resolve the crafter result on open through the server's map store, the same
/// `ServerMaps` the click path passes (`inventory.rs`, `MenuCtx.maps`).
fn refresh_open_crafter_result(server: &mut beichen_state::ServerState, player_id: i32) {
    let (core, worlds, players, _) = server.state_split_mut();
    let Some(p) = players.players.get_mut(&player_id) else { return };
    let Some(menu) = p.open_menu.as_mut() else { return };
    beichen_menu::menus::refresh_crafter_result(
        menu,
        Some(&mut crate::maps::ServerMaps {
            store: &mut core.maps,
            dir: &worlds.levels[0].world.dir,
        }),
    );
}

/// Ender-chest write-back: menu locals → `player.ender_items`.
pub fn flush_ender_chest(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players().players.get(&player_id) else { return };
    let Some(menu) = p.open_menu.as_ref() else { return };
    if !matches!(menu.kind, MenuKind::EnderChest { .. }) {
        return;
    }
    let items: Vec<mc_protocol::item::Slot> = menu.locals.iter().take(27).cloned().collect();
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    for (i, s) in items.into_iter().enumerate() {
        p.ender_items[i] = s;
    }
}

/// Open/close side effects for a container menu, keyed off its kind
/// (`AbstractContainerMenu.removed` → `stopOpen`).
pub fn on_menu_closed(server: &mut beichen_state::ServerState, player_id: i32, menu: &beichen_menu::Menu) {
    let level = server.player_level(player_id);
    forget_replaced_container_counters(server, level);
    // `AbstractContainerMenu.removed` runs `stopOpen` on the container the menu captured. When a
    // block write replaced that block entity, vanilla's `stillValidBlockEntity`
    // (`Container`) already invalidated the menu: the old object is `remove`d
    // (`LevelChunk`) and its `stopOpen` is a no-op
    // (`ChestBlockEntity`), so nothing here may touch the replacement's counter, lid
    // or audience.
    if !menu.block_entities_valid(&server.level(level).world) {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.container_silent_viewers = None;
        }
        return;
    }
    let audience = silent_audience(server, player_id);
    let silent = audience.as_deref();
    let opener = Some(player_id);
    match menu.kind {
        MenuKind::Chest { pos, pos2, .. } => {
            // The chest sits in the dimension the player opened it in (`on_chest_opened`).
            let level = server.player_level(player_id);
            let name = server.level(level).world.block_state(pos).block().name().to_string();
            if name == "minecraft:barrel" {
                close_barrel(server, level, pos, opener, silent);
            } else {
                // `ChestBlockEntity.stopOpen` → `decrementOpeners`
                // (`ChestBlockEntity`, `ContainerOpenersCounter
                //  Java`) once per half of the `CompoundContainer`.
                // `ChestBlockEntity.stopOpen` counts nobody who is a spectator.
                let spectator = server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR);
                if !spectator {
                    chest_half_openers_changed(server, level, pos, false, opener, silent.is_some(), silent);
                    if let Some(pos2) = pos2 {
                        chest_half_openers_changed(server, level, pos2, false, opener, silent.is_some(), silent);
                    }
                }
            }
        }
        MenuKind::Shulker { pos } => {
            let level = server.player_level(player_id);
            let block = server.level(level).world.block_state(pos).block();
            on_shulker_close(server, level, pos, block, opener, silent);
        }
        MenuKind::EnderChest { pos } => {
            // `EnderChestBlockEntity.stopOpen` (`EnderChestBlockEntity`)
            // counts nobody who is a spectator, so a spectator's close sends no
            // lid block event, close sound or `CONTAINER_CLOSE`.
            let spectator = server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR);
            if !spectator {
                let level = server.player_level(player_id);
                if server.level(level).world.block_state(pos).block().name() == "minecraft:ender_chest" {
                    let key = (level, pos);
                    if server.worlds().chest_open_counts.get(&key).copied().unwrap_or(0) == 0 {
                        // A close that starts at zero never reaches `decrementOpeners`
                        // (`EnderChestBlockEntity`): no edge, no count event.
                        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                            p.container_silent_viewers = None;
                        }
                        return;
                    }
                    let before = container_lid_audience(server, key);
                    let (previous, current) = change_container_openers(server, key, false, opener, None, false);
                    let (lid_viewers, lid_silent) = container_lid_audience(server, key).or(before).unwrap_or((arc_audience(silent), silent.is_some()));
                    // `EnderChestBlockEntity.stopOpen` (`EnderChestBlockEntity`) only
                    // decrements a live block entity: a chest a menu outlived has no 1→0 edge.
                    if previous > 0 && current == 0 {
                        container_edge(server, key, false, opener, lid_silent, lid_viewers.as_deref());
                    }
                    container_count_changed(server, key, current, lid_viewers.as_deref());
                }
            }
        }
        // `MinecartChest.stopOpen` (`MinecartChest`) and
        // `AbstractChestBoat.stopOpen` (`AbstractChestBoat`)
        // post at the vehicle's position with the closing player as the
        // source.
        MenuKind::EntityChest { entity, .. } | MenuKind::EntityHopper { entity } => {
            if let Some(e) = server.entity_of(entity) {
                let (level, pos) = (e.level, e.pos);
                server.level_ctx(level).game_event(
                    beichen_world::game_event::GameEvent::CONTAINER_CLOSE,
                    pos,
                    beichen_world::game_event::GameEventCtx::of_source(if silent.is_some() { None } else { opener }),
                );
            }
        }
        _ => {}
    }
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.container_silent_viewers = None;
    }
}

/// `ChestBlockEntity.startOpen`/`stopOpen` (`ChestBlockEntity`)
/// for one half, in vanilla's order: `onOpen`/`onClose` (the `playSound` of
/// `ChestBlockEntity` — the left half is silent, the right half
/// is offset along its connected direction), then
/// `level.gameEvent(entity, CONTAINER_OPEN|CONTAINER_CLOSE, pos)`
/// (`ContainerOpenersCounter`), then
/// `openerCountChanged` → `signalOpenCount`'s block event.
///
/// A double chest is a `CompoundContainer` whose `startOpen`/`stopOpen`
/// forwards to both halves (`CompoundContainer`), so the caller
/// runs this once per half.
pub fn chest_half_openers_changed(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    opening: bool,
    opener: Option<i32>,
    silent: bool,
    viewers: Option<&[i32]>,
) {
    let state = server.level(level).world.block_state(pos);
    let name = state.block().name().to_string();
    if !beichen_world::blocks::misc::is_chest_family(name.as_str()) {
        return;
    }
    // `ContainerOpenersCounter.incrementOpeners`/`decrementOpeners`: one counter per
    // chest half, raised by every opener, players and golems alike.
    //
    // The lid's audience is the counter's recorded one: while only silent openers hold it, their
    // narrowed sv.see list; once a visible opener joined, the widened one (sticky until zero). A
    // close must address the same audience as the open — a silent closer on a visibly open chest
    // must still deliver count 0 to every client, or their lid stays open.
    let key = (level, pos);
    // `decrementOpeners` only runs on a live block entity (`!this.remove`,
    // `ChestBlockEntity`): a close that starts at zero is not a decrement at all, so
    // it sends neither `onClose` nor `openerCountChanged`.
    if !opening && server.worlds().chest_open_counts.get(&key).copied().unwrap_or(0) == 0 {
        return;
    }
    let before = container_lid_audience(server, key);
    let (previous, current) = change_container_openers(server, key, opening, opener, viewers, silent);
    let (lid_viewers, lid_silent) = container_lid_audience(server, key)
        .or(before)
        .unwrap_or((arc_audience(viewers), silent));
    // `onOpen` is the 0→1 edge and `onClose` the 1→0 edge (`ContainerOpenersCounter`).
    // A decrement that starts at zero is not a close: vanilla only reaches `decrementOpeners` on a
    // live block entity (`!this.remove`, `ChestBlockEntity`), so a menu that outlived
    // its block entity must not replay the close sound or `CONTAINER_CLOSE` on the fresh one.
    if (opening && previous == 0) || (!opening && previous > 0 && current == 0) {
        chest_edge_sound(server, level, pos, state, opening, lid_viewers.as_deref());
        container_game_event(
            server,
            level,
            if opening {
                beichen_world::game_event::GameEvent::CONTAINER_OPEN
            } else {
                beichen_world::game_event::GameEvent::CONTAINER_CLOSE
            },
            pos,
            opener,
            lid_silent,
        );
    }
    // `signalOpenCount` (`ChestBlockEntity`) — the lid event carries the
    // opener count (`openerCountChanged`, `ContainerOpenersCounter`).
    container_count_changed(server, key, current, lid_viewers.as_deref());
}

/// The chest's open and close sound names (`ChestBlock.openSound`/
/// `closeSound`; copper chests use their oxidation stage's pair) — the same
/// table `gameplay::mobs::copper_golem` plays.
fn chest_sounds(name: &str) -> (&'static str, &'static str) {
    match beichen_world::blocks::misc::copper_chest_stage(name) {
        Some((0, _)) => ("minecraft:block.copper_chest.open", "minecraft:block.copper_chest.close"),
        Some((1 | 2, _)) => (
            "minecraft:block.copper_chest_weathered.open",
            "minecraft:block.copper_chest_weathered.close",
        ),
        Some(_) => ("minecraft:block.copper_chest_oxidized.open", "minecraft:block.copper_chest_oxidized.close"),
        None => ("minecraft:block.chest.open", "minecraft:block.chest.close"),
    }
}

/// `startOpen` for every half of the chest menu just opened.
pub fn on_chest_opened(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, pos2: Option<BlockPos>) {
    // `ChestBlockEntity.startOpen` (`ChestBlockEntity`): a spectator's menu
    // opens without counting as an opener, so it raises no lid event, sound or
    // `CONTAINER_OPEN` (`ServerPlayerGameMode.useItemOn`, opens the menu alone).
    if server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR) {
        return;
    }
    // The chest is in the opener's dimension (`ChestBlock.useWithoutItem` runs
    // on `player.level()`), so its state, lid event and sounds belong there.
    let level = server.player_level(player_id);
    let container = server.level(level).world.block_state(pos).block().name().to_string();
    let (viewers, silent) = plugin_open_viewers(server, player_id, level, pos, &container);
    chest_half_openers_changed(server, level, pos, true, Some(player_id), silent, viewers.as_deref());
    if let Some(pos2) = pos2 {
        chest_half_openers_changed(server, level, pos2, true, Some(player_id), silent, viewers.as_deref());
    }
}

/// `BlockItem.updateBlockEntityComponents` (`BlockItem`) →
/// `BlockEntity.applyComponentsFromItemStack`: seed a freshly placed
/// block entity from the item's components. Only the shulker-box
/// `container` transfer exists in this port (`ShulkerBoxBlockEntity
/// .applyImplicitComponents`, `ShulkerBoxBlockEntity`).
pub fn apply_item_components_to_be(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, stack: &ItemStack) {
    let name = server.level(level).world.block_state(pos).block().name().to_string();
    // `RandomizableContainer.applyComponents` (`container_loot`): the stack's loot table and seed
    // become the block entity's pending `LootTable`/`LootTableSeed`, which the chest unpack path reads
    // on open.
    if let Some(mc_protocol::item::DataComponent::ContainerLoot { loot_table, seed }) =
        stack.patch.get(mc_data::components::CONTAINER_LOOT)
    {
        let world = &mut server.level_mut(level).world;
        if let Some(be) = world.block_entity(pos).cloned() {
            let mut be = be;
            be.insert("LootTable", mc_nbt::Tag::String(loot_table.to_string()));
            be.insert("LootTableSeed", mc_nbt::Tag::Long(*seed));
            world.set_block_entity(pos, be);
        }
    }
    // `BlockEntity.applyComponentsFromItemStack` (`BlockItem.updateBlockEntityComponents`, `BlockItem`):
    // a banner takes its patterns, custom name and leftover components from the stack, then sends the new data
    // to the viewers (`ChunkHolder.broadcastBlockEntity`, the `BannerBlockEntity.getUpdatePacket` half).
    if beichen_world::banner::is_banner(&name) {
        if let Some(mut be) = server.level(level).world.block_entity(pos).cloned() {
            beichen_world::banner::apply_stack(&mut be, stack);
            server.level_mut(level).world.set_block_entity(pos, be.clone());
            crate::blocks::broadcast_block_entity(server, level, pos, be);
        }
        return;
    }
    if name == "minecraft:beehive" || name == "minecraft:bee_nest" {
        if let Some(mc_protocol::item::DataComponent::Bees(bees)) = beichen_menu::patched(stack, "bees")
            && !bees.is_empty()
        {
            let world = &mut server.level_mut(level).world;
            world.ensure_beehive(pos);
            if let Some(hive) = world.beehive_mut(pos) {
                for b in bees {
                    let mut entity_nbt = b.entity_tag.clone();
                    if let Some(ty) = mc_data::registry::entry_name("minecraft:entity_type", b.entity_type) {
                        entity_nbt.insert("id", mc_nbt::Tag::String(ty.to_string()));
                    }
                    hive.store_bee(beichen_world::beehive::Occupant {
                        entity_nbt,
                        ticks_in_hive: b.ticks_in_hive,
                        min_ticks_in_hive: b.min_ticks_in_hive,
                    });
                }
            }
            if let Some(hive) = world.beehive(pos).cloned() {
                beichen_world::beehive::persist(world, pos, &hive, &name);
            }
        }
        return;
    }
    if beichen_world::decorated_pot::is_decorated_pot(&name) {
        if let Some(mc_protocol::item::DataComponent::PotDecorations(templates)) =
            beichen_menu::patched(stack, "pot_decorations")
        {
            let sides = templates.each_ref().map(|opt| {
                opt.as_ref().and_then(|t| {
                    u16::try_from(t.item).ok().map(|raw| ItemStack {
                        item: mc_data::item::Item(raw),
                        count: t.count,
                        patch: t.patch.clone(),
                    })
                })
            });
            let world = &mut server.level_mut(level).world;
            world.ensure_decorated_pot(pos);
            if let Some(pot) = world.decorated_pot_mut(pos) {
                pot.set_decorations(beichen_world::decorated_pot::PotDecorations { sides });
            }
            world.persist_decorated_pot(pos);
            if let Some(be) = world.block_entity(pos).cloned() {
                crate::blocks::broadcast_block_entity(server, level, pos, be);
            }
        }
        return;
    }
    if shulker::is_shulker_box(&name)
        && let Some(contents) = container_component_items(stack)
    {
        let world = &mut server.level_mut(level).world;
        world.ensure_shulker_box(pos);
        if let Some(sb) = world.shulker_box_mut(pos) {
            for (i, stack) in contents.into_iter().enumerate().take(27) {
                sb.items[i] = stack.unwrap_or_else(beichen_menu::empty_stack);
            }
        }
        if let Some(sb) = world.shulker_box(pos).cloned() {
            shulker::persist(world, pos, &sb);
        }
    }
    let custom_name = match stack.patch.get_named("custom_name") {
        Some(mc_protocol::item::DataComponent::Component(text)) => Some(text.to_nbt()),
        _ => None,
    };
    let lock = match stack.patch.get_named("lock") {
        Some(mc_protocol::item::DataComponent::Lock(tag)) => Some(tag.clone()),
        _ => None,
    };
    if custom_name.is_some() || lock.is_some() {
        let world = &mut server.level_mut(level).world;
        if let Some(mut be) = world.block_entity(pos).cloned() {
            if let Some(nbt_name) = custom_name {
                be.insert("CustomName", nbt_name);
            }
            if let Some(nbt_lock) = lock {
                be.insert("lock", nbt_lock);
            }
            world.set_block_entity(pos, be);
        }
    }
}

/// `ContainerComponentManipulators.BUNDLE_CONTENTS.setContents` for the loot context: the bundle
/// weight model lives in `beichen-menu`, above `mc-loot` (`ContainerComponentManipulators`).
pub fn loot_bundle_set_contents(stack: &mc_protocol::item::ItemStack, items: &[mc_protocol::item::ItemStack]) -> mc_protocol::item::ItemStack {
    beichen_menu::bundle::set_contents_from_stacks(stack, items)
}

/// `ItemContainerContents` from a stack's `container` component (patch or
/// item default).
pub fn container_component_items(stack: &ItemStack) -> Option<Vec<Option<ItemStack>>> {
    use mc_protocol::item::{DataComponent, ItemStackTemplate};
    let slots: Vec<Option<ItemStackTemplate>> = match beichen_menu::patched_id(stack, mc_data::components::CONTAINER) {
        Some(DataComponent::ContainerContents(v)) => v.clone(),
        _ => return None,
    };
    Some(
        slots
            .into_iter()
            .map(|t| {
                t.map(|t| ItemStack {
                    item: mc_data::item::Item(t.item as u16),
                    count: t.count,
                    patch: t.patch,
                })
            })
            .collect(),
    )
}

/// Shulker-box contents for the dropped item's `container` component
/// (`ShulkerBoxBlockEntity.collectImplicitComponents` →
/// `ItemContainerContents.fromItems`): a dense list up to the last non-empty
/// slot.
pub fn shulker_container_component(items: &[ItemStack]) -> mc_protocol::item::DataComponent {
    use mc_protocol::item::{DataComponent, ItemStackTemplate};
    let Some(max_slot) = items.iter().rposition(|s| !s.is_empty()) else {
        return DataComponent::ContainerContents(Vec::new());
    };
    let mut slots: Vec<Option<ItemStackTemplate>> = Vec::with_capacity(max_slot + 1);
    for s in items.iter().take(max_slot + 1) {
        if s.is_empty() {
            slots.push(None);
        } else {
            slots.push(Some(ItemStackTemplate {
                item: s.item.0 as i32,
                count: s.count,
                patch: s.patch.clone(),
            }));
        }
    }
    DataComponent::ContainerContents(slots)
}
