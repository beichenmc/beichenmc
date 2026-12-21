//! Leashes — the server half of `Leashable` (`world/entity/Leashable`,
//! 26.1.2): link broadcasting, the per-tick spring/snap/close-range pass,
//! tie/untie interactions and the fence-knot entity lifecycle
//! (`LeashFenceKnotEntity`).
//!
//! Data model: [`beichen_player::entity::leash::LeashData`] on the leashee
//! (`MobData.leash` / `BoatData.leash`); the holder is a live entity eid or a
//! fence-knot cell. Vanilla calls `Leashable.tickLeash` from `Entity.baseTick`
//! (`Entity`), which maps onto `entities::entity_base_tick`.
//!
//! Divergence: `PathfinderMob.closeRangeLeashBehaviour`
//! (`PathfinderMob`) would drive the mob's navigation to stay
//! within 2 blocks of the holder; our AI runtime owns navigation from inside
//! goals, so the port applies the elastic spring only (the pull that matters
//! once the lead is taut) and leaves the short-range follow to the AI's own
//! wander goals for a non-panicking mob.

use crate::host::WorldOps as _;
use bytes::Bytes;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::Tag;
use mc_protocol::Encode;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_player::entity::leash::{DeferredLeash, LeashData, LeashHolder};
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use crate::entities::send_entity_packet_to_trackers;
use beichen_state::entity_util::InteractionResult;
use beichen_world::LevelAccess as _;
use beichen_state::misc_state::SoundSource;

/// `Leashable.LEASH_TOO_FAR_DIST` re-export for call sites.
pub use beichen_player::entity::leash::{LEASH_ELASTIC_DIST, LEASH_TOO_FAR_DIST};

// ---------------------------------------------------------------------------
// Data access
// ---------------------------------------------------------------------------

/// The leash of a store entity, if it is `Leashable` (mobs, boats).
pub fn leash_of(e: &NonPlayerEntity) -> Option<&LeashData> {
    match &e.data {
        EntData::Mob(m) => m.leash.as_ref(),
        EntData::Boat(b) => b.leash.as_ref(),
        _ => None,
    }
}

/// The leash *slot* of a `Leashable` entity — `None` for non-leashable kinds,
/// `Some(None)` for a leashable entity that was never leashed
/// (`Mob` keeps a nullable `leashData`).
fn leash_slot_mut(e: &mut NonPlayerEntity) -> Option<&mut Option<LeashData>> {
    match &mut e.data {
        EntData::Mob(m) => Some(&mut m.leash),
        EntData::Boat(b) => Some(&mut b.leash),
        _ => None,
    }
}

fn leash_of_id(server: &beichen_state::ServerState, eid: i32) -> Option<&LeashData> {
    leash_of(server.entity_of(eid)?)
}

/// `Mob.canBeLeashed` (`Mob`): `!(this instanceof Enemy)` —
/// `Enemy` implementors are `Monster` + Slime/MagmaCube, Ghast, Phantom,
/// Shulker, Hoglin, EnderDragon (26.1.2 `implements Enemy` list). Boats are
/// `Leashable` with the default `true`.
pub fn can_be_leashed(server: &beichen_state::ServerState, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    match &e.data {
        EntData::Mob(mob) => {
            let name = mob.type_name().strip_prefix("minecraft:").unwrap_or(mob.type_name());
            !matches!(
                name,
                "slime" | "magma_cube" | "ghast" | "phantom" | "shulker" | "hoglin" | "ender_dragon"
            ) && !mc_data::entity::is_monster(name)
        }
        EntData::Boat(_) => true,
        _ => false,
    }
}

/// AABB centre of a store entity OR a player (vanilla
/// `getBoundingBox().getCenter()`).
fn center_of(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&eid) {
        // Players: 0.6 x 1.8 (`EntityType.PLAYER`), `pos` is the feet.
        return Some(Vec3::new(p.pos.x, p.pos.y + 0.9, p.pos.z));
    }
    let e = server.entity_of(eid)?;
    let (_, h) = e.kind.dims();
    let feet = e.feet_pos();
    Some(Vec3::new(feet.x, feet.y + h as f64 / 2.0, feet.z))
}

// ---------------------------------------------------------------------------
// Link broadcasting / save
// ---------------------------------------------------------------------------

/// `sendToTrackingPlayers(entity, new ClientboundSetEntityLinkPacket(entity,
/// holder))` (`Leashable`) — `dest 0` unlinks.
pub fn broadcast_set_entity_link(server: &beichen_state::ServerState, leashee: i32, dest: i32) {
    let mut body = Vec::with_capacity(8);
    wp::SetEntityLink { source_id: leashee, dest_id: dest }.encode(&mut body);
    send_entity_packet_to_trackers(server, leashee, wp::SetEntityLink::ID, Bytes::from(body), false);
}

/// Normalize a leash save tag for `entity_to_nbt` — the leashee writes
/// `leash` (`Leashable`); returns `None` when unleashed.
pub fn leash_save_tag(data: &LeashData, holder_uuid: Option<uuid::Uuid>) -> Option<Tag> {
    beichen_player::entity::leash::leash_to_nbt(data, holder_uuid)
}

// ---------------------------------------------------------------------------
// Fence knots (`LeashFenceKnotEntity`)
// ---------------------------------------------------------------------------

/// `LeashFenceKnotEntity.getOrCreateKnot` (`LeashFenceKnotEntity`):
/// the knot already at `pos` when present, else a fresh knot entity.
pub fn get_or_create_knot(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> i32 {
    if let Some(eid) = find_knot(server, level, pos) {
        return eid;
    }
    spawn_knot(server, level, pos)
}

/// `LeashFenceKnotEntity.getKnot`.
pub fn find_knot(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Option<i32> {
    server
        .level(level)
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::LeashKnot { pos: k } if *k == pos))
        .map(|e| e.eid)
}

/// `LeashFenceKnotEntity.createKnot` + `level.addFreshEntity`
/// (`LeashFenceKnotEntity`): the entity sits at
/// `(x + 0.5, y + OFFSET_Y 0.375, z + 0.5)`.
pub fn spawn_knot(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> i32 {
    crate::entities::spawn_entity(
        server,
        level,
        EntData::LeashKnot { pos },
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.375, pos.z as f64 + 0.5),
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    )
}

/// `BlockAttachedEntity.tick` + `LeashFenceKnotEntity.survives`
/// (`BlockAttachedEntity`, `LeashFenceKnotEntity`):
/// every 100 ticks a knot whose fence is gone discards itself and plays
/// `LEAD_UNTIED` (`dropItem`).
pub fn tick_knot(server: &mut beichen_state::ServerState, eid: i32) {
    let Some((level, pos, check_interval)) = ({
        let Some(e) = server.entity_of(eid) else { return };
        let EntData::LeashKnot { pos } = &e.data else { return };
        Some((e.level, *pos, e.check_interval))
    }) else {
        return;
    };
    if let Some(e) = server.entity_of_mut(eid) {
        e.check_interval = e.check_interval.wrapping_add(1);
    }
    if check_interval != 100 {
        return;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.check_interval = 0;
    }
    let survives = server
        .level(level)
        .world
        .block_state(pos)
        .block()
        .is_in_tag("minecraft:fences");
    if !survives {
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:item.lead.untied",
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Neutral, // SoundSource.NEUTRAL
            1.0,
            1.0,
        );
        // `Leashable.tickLeash` (Leashable) drops or removes each lead
        // when its holder is gone, using the `entity_drops` rule at that tick.
        crate::entities::remove_entity(server, eid);
    }
}

// ---------------------------------------------------------------------------
// Tie / untie
// ---------------------------------------------------------------------------

/// `Leashable.setLeashedTo(holder, true)` (`Leashable`):
/// replaces the holder, broadcasts the link and stops the leashee riding.
pub fn tie_to(server: &mut beichen_state::ServerState, leashee: i32, holder: LeashHolder) {
    // `setLeashedTo` calls `stopRiding()` when the leashee is a passenger
    // (`Leashable`).
    if crate::passengers::vehicle_of(server, leashee).is_some() {
        crate::passengers::dismount(server, leashee);
    }
    let Some(level) = server.entity_of(leashee).map(|e| e.level) else { return };
    // `Leashable.LeashData.CODEC` writes the live holder's UUID or knot position.
    let holder_uuid = match holder {
        LeashHolder::Entity(h) => holder_uuid(server, h),
        LeashHolder::Knot(_) => None,
    };
    let Some(e) = server.entity_of_mut(leashee) else { return };
    let Some(slot) = leash_slot_mut(e) else {
        // Not leashable (callers gate on `can_be_leashed`).
        return;
    };
    let d = slot.get_or_insert_with(LeashData::default);
    d.holder = Some(holder);
    d.deferred = None;
    d.angular_momentum = 0.0;
    d.holder_uuid = holder_uuid;
    let dest = match holder {
        LeashHolder::Entity(h) => h,
        LeashHolder::Knot(pos) => find_knot(server, level, pos).unwrap_or(0),
    };
    broadcast_set_entity_link(server, leashee, dest);
}

/// `Leashable.dropLeash` / `removeLeash`
/// (`Leashable`).
pub fn drop_leash(server: &mut beichen_state::ServerState, leashee: i32, drop_lead: bool) {
    let Some(e) = server.entity_of_mut(leashee) else { return };
    let level = e.level;
    let Some(slot) = leash_slot_mut(e) else { return };
    let Some(holder) = slot.as_ref().and_then(|data| data.holder) else { return };
    *slot = None;
    if drop_lead {
        spawn_lead(server, leashee);
    }
    broadcast_set_entity_link(server, leashee, 0);
    if let Some(pos) = holder_knot_pos(server, holder) {
        notify_knot_leashee_removed(server, level, pos);
    }
}

fn spawn_lead(server: &mut beichen_state::ServerState, leashee: i32) {
    crate::entities::spawn_at_location(server, leashee, mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:lead").unwrap(),
        count: 1,
        patch: Default::default(),
    });
}

fn holder_uuid(server: &beichen_state::ServerState, eid: i32) -> Option<uuid::Uuid> {
    server.players().players.get(&eid).map(|p| p.identity.uuid).or_else(|| server.entity_of(eid).map(|e| e.uuid))
}

fn holder_knot_pos(server: &beichen_state::ServerState, holder: LeashHolder) -> Option<BlockPos> {
    match holder {
        LeashHolder::Knot(pos) => Some(pos),
        LeashHolder::Entity(eid) => match &server.entity_of(eid)?.data {
            EntData::LeashKnot { pos } => Some(*pos),
            _ => None,
        },
    }
}

/// `LeashFenceKnotEntity.notifyLeasheeRemoved`
/// (`LeashFenceKnotEntity`).
fn notify_knot_leashee_removed(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let Some(knot) = find_knot(server, level, pos) else { return };
    if !server.level(level).entities.iter().any(|e| {
        !e.removed && match leash_of(e).and_then(|data| data.holder) {
            Some(LeashHolder::Knot(p)) => p == pos,
            Some(LeashHolder::Entity(h)) => h == knot,
            None => false,
        }
    }) {
        crate::entities::remove_entity(server, knot);
    }
}

/// `Entity.teleportCrossDimension` restores from NBT before removing the old entity's leash
/// without dropping a lead (`Entity`).
/// The replacement must resolve the saved attachment in the destination, never reuse a live eid.
pub fn restore_transferred_leash(server: &mut beichen_state::ServerState, entity: &mut NonPlayerEntity) {
    let old_level = entity.level;
    let Some(slot) = leash_slot_mut(entity) else { return };
    let Some(data) = slot.take() else { return };
    let knot = data.holder.and_then(|holder| holder_knot_pos(server, holder));
    let deferred = if let Some(pos) = knot {
        notify_knot_leashee_removed(server, old_level, pos);
        Some(DeferredLeash::Knot(pos))
    } else if let Some(LeashHolder::Entity(eid)) = data.holder {
        data.holder_uuid.or_else(|| holder_uuid(server, eid)).map(DeferredLeash::Uuid)
    } else {
        data.deferred
    };
    if let Some(deferred) = deferred {
        *slot = Some(LeashData { deferred: Some(deferred), ..LeashData::default() });
        // A fresh entity has `tickCount == 0`, so it gets the full restore window.
        entity.tick_count = 0;
    }
}

/// `PlayerList.respawn` removes the old player and creates a new object with the same wire id
/// (`PlayerList`). A lead held by the old object must
/// not end up on the replacement when the port reuses its player entry.
pub fn drop_respawning_players_leashes(server: &mut beichen_state::ServerState, player: i32) {
    let drop_lead = entity_drops(server);
    let leashee_ids: Vec<_> = server.worlds().levels.iter().flat_map(|level| level.entities.iter())
        .filter(|e| !e.removed && leash_of(e).and_then(|data| data.holder) == Some(LeashHolder::Entity(player)))
        .map(|e| e.eid)
        .collect();
    for eid in leashee_ids {
        drop_leash(server, eid, drop_lead);
    }
}

fn entity_drops(server: &beichen_state::ServerState) -> bool {
    beichen_world::gamerules::get_bool(&server.core().gamerules, beichen_world::gamerules::rules::ENTITY_DROPS)
}

/// `Entity.canInteractWithLevel` and `LivingEntity.isAlive`
/// (`Entity`, `LivingEntity`).
fn can_interact_with_level(entity: &NonPlayerEntity) -> bool {
    !entity.removed && match &entity.data {
        EntData::Mob(mob) => mob.living.health > 0.0,
        EntData::Dragon(dragon) => dragon.health > 0.0,
        _ => true,
    }
}

/// `Leashable.leashableInArea(entity, l -> l.getLeashHolder() == holder)`
/// : every leashable entity within the 32-block scan box whose
/// holder is `holder` (a player or another store entity).
pub fn leashable_leashed_to(server: &beichen_state::ServerState, holder: i32) -> Vec<i32> {
    let level = match server.players().players.get(&holder) {
        Some(p) => p.level,
        None => match server.entity_of(holder) {
            Some(e) => e.level,
            None => return Vec::new(),
        },
    };
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && matches!(leash_of(e), Some(d) if d.holder == Some(LeashHolder::Entity(holder)))
        })
        .map(|e| e.eid)
        .collect()
}

/// `Leashable.canHaveALeashAttachedTo(holder)`:
/// the distance gate plus `canBeLeashed`.
fn can_have_leash_attached_to(server: &beichen_state::ServerState, leashee: i32, holder: i32) -> bool {
    if leashee == holder || !can_be_leashed(server, leashee) {
        return false;
    }
    let (Some(a), Some(b)) = (center_of(server, leashee), center_of(server, holder)) else {
        return false;
    };
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    (dx * dx + dy * dy + dz * dz).sqrt() <= LEASH_TOO_FAR_DIST
}

/// `Player.isCreative` (`Player.hasInfiniteMaterials`).
fn has_infinite_materials(server: &beichen_state::ServerState, player_id: i32) -> bool {
    server
        .players().players
        .get(&player_id)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false)
}

fn play_sound_at_entity(server: &beichen_state::ServerState, eid: i32, name: &str) {
    let Some(e) = server.entity_of(eid) else { return };
    let p = e.feet_pos();
    crate::entities::broadcast_sound(server, server.entity_level(eid), name, p, SoundSource::Neutral, 1.0, 1.0);
}

/// Player-caused lead attachment: the veto precedes dismount, old-leash removal,
/// lead consumption and the new link (`Entity`, Paper event).
fn player_tie_to(server: &mut beichen_state::ServerState, player: i32, entity: i32, holder: LeashHolder, hand: u8) -> bool {
    let holder_id = match holder {
        LeashHolder::Entity(id) => id,
        LeashHolder::Knot(pos) => find_knot(server, server.entity_level(entity), pos).unwrap_or(0),
    };
    if !crate::entity_events::allowed(server,
        crate::entity_events::EntityAction::Leash { player, entity, holder: holder_id, hand })
    {
        // Undo the client's predicted attachment without sending a false new link.
        let previous = leash_of_id(server, entity).and_then(|d| d.holder).map(|h| match h {
            LeashHolder::Entity(id) => id,
            LeashHolder::Knot(pos) => find_knot(server, server.entity_level(entity), pos).unwrap_or(0),
        }).unwrap_or(0);
        broadcast_set_entity_link(server, entity, previous);
        return false;
    }
    if leash_of_id(server, entity).is_some_and(|d| d.is_leashed()) {
        drop_leash(server, entity, false);
    }
    tie_to(server, entity, holder);
    true
}

/// `Entity.interact`'s `Leashable` arm (`Entity`) — runs
/// before the per-type interaction for mobs and before mounting for boats
/// (`AbstractBoat.interact` calls `super.interact` first).
pub fn leash_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
) -> InteractionResult {
    // Only leashable targets reach the arm — mobs and boats, even before the
    // first tie (`Leashable` is a type property, not a data one).
    let leashable = matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Mob(_) | EntData::Boat(_))
    );
    if !leashable {
        return InteractionResult::Pass;
    }
    let sneaking = server
        .players().players
        .get(&player_id)
        .map(|p| p.input_shift)
        .unwrap_or(false);
    let (alive, is_baby) = match server.entity_of(entity_id).map(|e| &e.data) {
        Some(EntData::Mob(m)) => (!m.living.dead && m.living.health > 0.0, m.age < 0),
        Some(EntData::Boat(_)) => (true, false),
        _ => (false, false),
    };
    if !alive {
        return InteractionResult::Pass;
    }

    // 1. Sneak + leashable: tie every mob already leashed to this player
    //    onto the target ("leash train", `Entity`).
    if sneaking && can_be_leashed(server, entity_id) && !is_baby {
        let mobs = leashable_leashed_to(server, player_id);
        let mut any = false;
        for m in mobs {
            if m == entity_id {
                continue;
            }
            if can_have_leash_attached_to(server, m, entity_id) {
                any |= player_tie_to(server, player_id, m, LeashHolder::Entity(entity_id), hand);
            }
        }
        if any {
            play_sound_at_entity(server, entity_id, "minecraft:item.lead.tied");
            return InteractionResult::Success;
        }
    }

    // 2. Leashed to this player: untie (`Entity`).
    let holder_is_player = matches!(
        leash_of_id(server, entity_id).and_then(|d| d.holder),
        Some(LeashHolder::Entity(h)) if server.players().players.contains_key(&h) && h == player_id
    );
    if holder_is_player {
        if has_infinite_materials(server, player_id) {
            // `removeLeash` — no item drop.
            drop_leash(server, entity_id, false);
        } else {
            drop_leash(server, entity_id, true);
        }
        play_sound_at_entity(server, entity_id, "minecraft:item.lead.untied");
        return InteractionResult::Success;
    }

    // 3. Shears on an unsneaking player cut a non-mob leashable entity's
    //    leash (e.g., boats) and any leashes attached to it before vehicle
    //    interaction. Mobs handle shearing (mooshroom/sheep/equipment) first.
    let stack = server.held_stack(player_id, hand);
    let is_mob = matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(beichen_player::entity::store::EntData::Mob(_))
    );
    if !sneaking && !is_mob && stack.item.name() == "minecraft:shears" {
        if try_shear_leash(server, player_id, entity_id, hand) {
            return InteractionResult::Success;
        }
    }

    // 4. Holding a lead next to a not-player-held target: tie it
    //    (`Entity`).
    if stack.item.name() == "minecraft:lead"
        && !matches!(
            leash_of_id(server, entity_id).and_then(|d| d.holder),
            Some(LeashHolder::Entity(h)) if server.players().players.contains_key(&h)
        )
        && can_have_leash_attached_to(server, entity_id, player_id)
    {
        if !player_tie_to(server, player_id, entity_id, LeashHolder::Entity(player_id), hand) {
            return InteractionResult::Fail;
        }
        play_sound_at_entity(server, entity_id, "minecraft:item.lead.tied");
        crate::items::consume_one(server, player_id, hand);
        return InteractionResult::Success;
    }

    InteractionResult::Pass
}

/// Cut any leash held by or attached to `entity_id` with shears (unsneaking),
/// returning `true` when at least one leash was snipped.
pub fn try_shear_leash(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
) -> bool {
    let self_leashed = leash_of_id(server, entity_id).is_some_and(|d| d.is_leashed());
    let held_leashees = leashable_leashed_to(server, entity_id);
    if !self_leashed && held_leashees.is_empty() {
        return false;
    }
    let drop_lead = !has_infinite_materials(server, player_id);
    if self_leashed {
        drop_leash(server, entity_id, drop_lead);
    }
    for child in held_leashees {
        drop_leash(server, child, drop_lead);
    }
    crate::items::hurt_hand(server, player_id, hand, 1);
    play_sound_at_entity(server, entity_id, "minecraft:item.shears.snip");
    if let Some((level, feet)) = server.entity_of(entity_id).map(|e| (e.level, e.feet_pos())) {
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::SHEAR,
            feet,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
    }
    true
}

/// `LeadItem.useOn` (`LeadItem`) → `bindPlayerMobs`: every mob leashed to
/// the player within 32 blocks ties onto a (created-on-demand) knot at the clicked fence. Returns
/// SUCCESS_SERVER when anything tied, PASS otherwise.
pub fn on_lead_use_on(server: &mut beichen_state::ServerState, player_id: i32, level: beichen_state::level::LevelId, pos: BlockPos, hand: u8) -> InteractionResult {
    if !server
        .level(level)
        .world
        .block_state(pos)
        .block()
        .is_in_tag("minecraft:fences")
    {
        return InteractionResult::Pass;
    }
    let existing = find_knot(server, level, pos);
    let mobs = leashable_leashed_to(server, player_id);
    let mut any = false;
    let mut knot_eid = existing.unwrap_or(0);
    for m in mobs {
        if knot_eid == 0 {
            knot_eid = get_or_create_knot(server, level, pos);
        }
        if can_have_leash_attached_to(server, m, knot_eid) {
            any |= player_tie_to(server, player_id, m, LeashHolder::Knot(pos), hand);
        }
    }
    if any {
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:item.lead.tied",
            Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Neutral,
            1.0,
            1.0,
        );
        // `level.gameEvent(GameEvent.BLOCK_ATTACH, pos, Context.of(player))`
        // (`LeadItem`) — after the placement sound, with the player
        // as the source.
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_ATTACH,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
        return InteractionResult::SuccessServer;
    }
    // `existingKnot.isEmpty()` → `activeKnot.discard()`.
    if existing.is_none() && knot_eid != 0 {
        crate::entities::remove_entity(server, knot_eid);
    }
    InteractionResult::Pass
}

// ---------------------------------------------------------------------------
// Per-tick pass (`Leashable.tickLeash`)
// ---------------------------------------------------------------------------

/// `Leashable.tickLeash` (`Leashable`).
/// A live holder in another level remains attached but does not pull or snap the lead.
pub fn tick_leash(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(e) = server.entity_of(eid) else { return };
    let Some(data) = leash_of(e) else { return };
    let level = e.level;
    let leashee_can_interact = can_interact_with_level(e);
    let holder = if let Some(deferred) = data.deferred {
        resolve_deferred(server, eid, level, e.tick_count(), deferred)
    } else {
        data.holder
    };
    let Some(holder) = holder else { return };

    let (holder_eid, holder_level, holder_can_interact) = match holder {
        LeashHolder::Entity(h) => {
            if let Some(p) = server.players().players.get(&h) {
                // `ServerPlayer.showEndCredits` removes the player pending respawn
                // (`ServerPlayer`).
                (h, p.level, !p.dead && p.health > 0.0 && !p.won_game
                    && p.gamemode != beichen_player::GAMEMODE_SPECTATOR)
            } else if let Some(e) = server.entity_of(h) {
                (h, e.level, can_interact_with_level(e))
            } else {
                (h, level, false)
            }
        }
        LeashHolder::Knot(pos) => match find_knot(server, level, pos) {
            Some(k) => (k, level, true),
            None => (0, level, false),
        },
    };
    if !holder_can_interact || !leashee_can_interact {
        drop_leash(server, eid, entity_drops(server));
        return;
    }
    if holder_level != level {
        return;
    }

    let (Some(ent_center), Some(holder_center)) = (center_of(server, eid), holder_center(server, holder_eid))
    else {
        return;
    };
    let distance = ((ent_center.x - holder_center.x).powi(2)
        + (ent_center.y - holder_center.y).powi(2)
        + (ent_center.z - holder_center.z).powi(2))
    .sqrt();

    if distance > LEASH_TOO_FAR_DIST {
        // `LEVEL_EVENT` LEAD_BREAK at the holder, then drop the leash
        // (`Leashable`).
        let hp = server.entity_of(holder_eid).map(|e| e.feet_pos()).unwrap_or(holder_center);
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:item.lead.break",
            hp,
            SoundSource::Neutral,
            1.0,
            1.0,
        );
        drop_leash(server, eid, true);
        return;
    }

    // Widths for the elastic threshold (`Leashable`).
    let (ent_w, _) = server.entity_of(eid).map(|e| e.kind.dims()).unwrap_or((0.6, 1.8));
    let holder_w = holder_width(server, holder_eid);

    // `checkElasticInteractions` — the dampened spring on the
    // single attachment-point pair. Computed from immutable state; applied
    // in the mutable tail below.
    let elastic = if distance > LEASH_ELASTIC_DIST - holder_w - ent_w as f64 {
        elastic_delta(server, eid, holder_eid)
    } else {
        None
    };

    // Angular friction needs the block under the feet — read it before the
    // mutable borrow (`angularFriction`).
    let (pos, on_ground) = {
        let Some(e) = server.entity_of(eid) else { return };
        (e.pos, e.on_ground)
    };
    let friction = server
        .level(level)
        .world
        .block_state(BlockPos::new(
            pos.x.floor() as i32,
            pos.y.floor() as i32 - 1,
            pos.z.floor() as i32,
        ))
        .physics()
        .friction;
    let decay = beichen_player::entity::leash::angular_friction(on_ground, false, friction);

    let Some(e) = server.entity_of_mut(eid) else { return };
    if let Some((delta, torque)) = elastic {
        e.vel = Vec3::new(e.vel.x + delta.x, e.vel.y + delta.y, e.vel.z + delta.z);
        if let Some(d) = leash_slot_mut(e).and_then(|s| s.as_mut()) {
            d.angular_momentum += torque;
        }
    }
    // `setYRot(getYRot() - angularMomentum)` then the decay.
    let momentum = leash_slot_mut(e)
        .and_then(|s| s.as_ref())
        .map(|d| d.angular_momentum)
        .unwrap_or(0.0);
    e.y_rot -= momentum as f32;
    if let Some(d) = leash_slot_mut(e).and_then(|s| s.as_mut()) {
        d.angular_momentum *= decay as f64;
    }
}

/// The holder's AABB centre (`Entity.getBoundingBox().getCenter()`).
fn holder_center(server: &beichen_state::ServerState, holder: i32) -> Option<Vec3> {
    if let Some(p) = server.players().players.get(&holder) {
        return Some(Vec3::new(p.pos.x, p.pos.y + 0.9, p.pos.z));
    }
    center_of(server, holder)
}

fn holder_width(server: &beichen_state::ServerState, holder: i32) -> f64 {
    if server.players().players.contains_key(&holder) {
        return 0.6;
    }
    server
        .entity_of(holder)
        .map(|e| e.kind.dims().0 as f64)
        .unwrap_or(0.6)
}

/// `Leashable.computeElasticInteraction` inputs from the store: positions
/// (feet), dimensions, yaw and known movement (`vel`, the port's mirror of
/// `getKnownMovement`).
fn elastic_delta(server: &beichen_state::ServerState, eid: i32, holder_eid: i32) -> Option<(Vec3, f64)> {
    let e = server.entity_of(eid)?;
    let (ent_w, ent_h) = e.kind.dims();
    let ent_feet = e.feet_pos();
    let (hx, hy, hz, h_y_rot, h_vel, h_w, h_h) = if let Some(p) = server.players().players.get(&holder_eid) {
        (p.pos.x, p.pos.y, p.pos.z, p.y_rot, p.delta, 0.6f32, 1.8f32)
    } else {
        let h = server.entity_of(holder_eid)?;
        let (w, hh) = h.kind.dims();
        let feet = h.feet_pos();
        (feet.x, feet.y, feet.z, h.y_rot, h.vel, w, hh)
    };
    let holder_movement = if let Some(h) = server.entity_of(holder_eid) {
        // `getHolderMovement` (`Leashable`): a NoAI holder
        // reports zero motion.
        if matches!(&h.data, EntData::Mob(m) if m.no_ai) { Vec3::ZERO } else { h_vel }
    } else {
        h_vel
    };
    beichen_player::entity::leash::elastic_interaction(
        ent_feet,
        Vec3::new(ent_w as f64, ent_h as f64, ent_w as f64),
        e.y_rot,
        e.vel,
        Vec3::new(hx, hy, hz),
        Vec3::new(h_w as f64, h_h as f64, h_w as f64),
        h_y_rot,
        holder_movement,
    )
}

/// `Leashable.restoreLeashFromSave` (`Leashable`):
/// resolve only in the leashee's level, and turn an unresolved UUID into a lead after 100 ticks.
fn resolve_deferred(
    server: &mut beichen_state::ServerState, eid: i32, level: beichen_state::level::LevelId, age: i32, deferred: DeferredLeash,
) -> Option<LeashHolder> {
    let holder = match deferred {
        DeferredLeash::Uuid(uuid) => {
            let store = &server.level(level).entities;
            let entity = if store.uuid_loaded(uuid) {
                store.iter().find(|e| !e.removed && e.uuid == uuid).map(|e| e.eid)
            } else {
                None
            };
            let player = server.players().player_uuid_index.get(&uuid).copied()
                .filter(|h| server.players().players.get(h).is_some_and(|p| p.level == level && !p.won_game));
            let Some(holder) = entity.or(player).filter(|&h| h != eid) else {
                if age > 100 {
                    spawn_lead(server, eid);
                    if let Some(slot) = server.entity_of_mut(eid).and_then(leash_slot_mut) {
                        *slot = None;
                    }
                }
                return None;
            };
            LeashHolder::Entity(holder)
        }
        DeferredLeash::Knot(pos) => {
            get_or_create_knot(server, level, pos);
            LeashHolder::Knot(pos)
        }
    };
    tie_to(server, eid, holder);
    Some(holder)
}
