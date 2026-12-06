//! Server glue for `CombatTracker` (`CombatTracker`): the per-hit recording
//! (fall location, fall distance, the causing and direct entities as display names, the causing living entity's
//! custom-named main-hand item) and the enter/end combat packets (`ClientboundPlayerCombatEnterPacket` /
//! `ClientboundPlayerCombatEndPacket`, from `LivingEntity.onEnterCombat`/`onLeaveCombat` — `LivingEntity:
//! 3403-3407`, `ServerPlayer`).
//!
//! `FallLocation.getCurrentFallLocation` (`FallLocation`): the last climbable block the entity stood on
//! maps through `blockToFallLocation`; with none, an entity in water reports WATER, else `null`.

use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::text::Text;
use mc_rules::combat_tracker::{
    remove_click_actions, CombatEntryOwned, CombatTracker, EntityName, FallLocation, ItemName,
};

use beichen_player::entity::store::EntData;
use beichen_player::conn::ConnExt;
use beichen_state::ServerState;

/// `FallLocation.getCurrentFallLocation` and `fallDistance` for the victim at this moment. `None` when
/// the victim is unknown.
pub fn fall_location_of(server: &mut ServerState, eid: i32) -> Option<(Option<FallLocation>, f32)> {
    if let Some((level, fall, last_climbable, pos)) = server.players().players.get(&eid).map(|p| {
        (
            p.level,
            p.last_fall_distance.max(p.last_hurt_fall_distance) as f32,
            p.last_climbable,
            BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32),
        )
    }) {
        let in_water = beichen_state::entity_util::is_water_state(server.level(level).world.block_state(pos));
        let loc = current_fall_location(server, level, last_climbable, in_water);
        return Some((loc, fall));
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return Some((None, 0.0)) };
    let loc = current_fall_location(server, e.level, None, mob.ai.state.in_water);
    Some((loc, mob.living.fall_distance as f32))
}

/// The `FallLocation` for a last-climbable cell (or water).
fn current_fall_location(
    server: &ServerState,
    level: beichen_state::level::LevelId,
    last_climbable: Option<BlockPos>,
    in_water: bool,
) -> Option<FallLocation> {
    if let Some(pos) = last_climbable {
        let state = server.level(level).world.block_state(pos);
        let name = state.block().name();
        let trapdoor = state.block().is_in_tag("minecraft:trapdoors");
        return Some(FallLocation::of_climbable(name, trapdoor));
    }
    in_water.then_some(FallLocation::Water)
}

/// `Entity.getDisplayName` inputs of a player or a store mob (`Entity.getName`, `Entity`): the
/// custom name with its click events removed, else the type's translatable name.
pub fn entity_name_of(server: &ServerState, eid: i32) -> Option<EntityName> {
    if let Some(p) = server.players().players.get(&eid) {
        let name = p.identity.name.clone();
        return Some(EntityName {
            type_id: "minecraft:player".to_string(),
            uuid: p.identity.uuid,
            // `Player.getDisplayName` (`Player`): `PlayerTeam.formatNameForTeam` puts the team's prefix,
            // suffix and colour around the name; the hover reads the plain name (`EntityName::hover`).
            name: mc_rules::combat_tracker::format_name_for_team(
                server.players().scoreboard.team_of(&name).map(|(_, t)| t.name_style()).as_ref(),
                Text::literal(name.clone()),
            ),
            player_name: Some(name),
        });
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    let type_id = mob.type_name().to_string();
    let name = match &e.custom_name {
        Some(custom) => remove_click_actions(custom),
        None => Text::translatable(format!("entity.{}", type_id.replace(':', "."))),
    };
    Some(EntityName { type_id, uuid: e.uuid, name, player_name: None })
}

/// The custom-named main-hand item of a living entity (`LivingEntity.getMainHandItem`, read only when
/// `has(CUSTOM_NAME)`: `DamageSource`, `CombatTracker`).
pub fn held_custom_item_of(server: &ServerState, eid: i32) -> Option<ItemName> {
    if let Some(p) = server.players().players.get(&eid) {
        return custom_named_item(&beichen_menu::slot_item(p.inventory.main_hand()));
    }
    let e = server.entity_of(eid)?;
    let EntData::Mob(mob) = &e.data else { return None };
    custom_named_item(&mob.living.equipment[beichen_player::entity::living::SLOT_MAINHAND])
}

/// `ItemStack.getDisplayName`'s inputs (`ItemStack`).
fn custom_named_item(stack: &ItemStack) -> Option<ItemName> {
    let Some(DataComponent::Component(custom_name)) = stack.patch.get(mc_data::components::CUSTOM_NAME) else {
        return None;
    };
    Some(ItemName {
        item_id: stack.item.name().to_string(),
        custom_name: (**custom_name).clone(),
        rarity_color: rarity_color(stack),
    })
}

/// `ItemStack.getRarity` (`ItemStack`): the stack's `minecraft:rarity` (its own override, else the item's
/// default) and whether it is enchanted (`isEnchanted`, a non-empty `minecraft:enchantments`), as the shared colour.
fn rarity_color(stack: &ItemStack) -> &'static str {
    let base = match stack.patch.get(mc_data::components::RARITY) {
        Some(DataComponent::Rarity(ordinal)) => *ordinal,
        _ => mc_rules::combat_tracker::item_default_rarity(stack.item.name()),
    };
    let enchanted = matches!(
        stack.patch.get(mc_data::components::ENCHANTMENTS),
        Some(DataComponent::Enchantments(list)) if !list.is_empty()
    );
    mc_rules::combat_tracker::rarity_color(base, enchanted)
}

/// Record a hit on the victim and emit the combat packets its edges call for: the end packet when the timeout
/// ended a previous combat, then the enter packet on the `inCombat` edge (`recordDamage`, `CombatTracker`).
pub fn record_combat_damage(server: &mut ServerState, eid: i32, entry: CombatEntryOwned) {
    let at_tick = server.core().tick_count as i32;
    let alive = match server.players().players.get(&eid) {
        Some(p) => !p.dead && p.health > 0.0,
        None => match server.entity_of(eid) {
            Some(e) => match &e.data {
                EntData::Mob(m) => !m.living.dead && m.living.health > 0.0,
                _ => return,
            },
            None => return,
        },
    };
    let edges = if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.combat.record_damage(at_tick, alive, entry)
    } else if let Some(e) = server.entity_of_mut(eid) {
        match &mut e.data {
            // `LivingEntity.combatTracker` exists on every living entity; the port lazily allocates the store
            // mob's copy. Mobs send no packets.
            EntData::Mob(mob) => mob.combat.get_or_insert_with(CombatTracker::default).record_damage(at_tick, alive, entry),
            _ => return,
        }
    } else {
        return;
    };
    if let Some(duration) = edges.left_combat {
        send_combat_end(server, eid, duration);
    }
    if edges.entered_combat && server.players().players.contains_key(&eid) {
        send_combat_enter(server, eid);
    }
}

/// `ClientboundPlayerCombatEnterPacket` (`LivingEntity.onEnterCombat`).
fn send_combat_enter(server: &mut ServerState, eid: i32) {
    use mc_protocol::Encode;
    let Some(p) = server.players().players.get(&eid) else { return };
    let mut body = Vec::with_capacity(1);
    mc_protocol::packets::play_clientbound_world::PlayerCombatEnter.encode(&mut body);
    p.conn.send_shared(
        mc_protocol::packets::play_clientbound_world::PlayerCombatEnter::ID,
        bytes::Bytes::from(body),
    );
}

/// `ClientboundPlayerCombatEndPacket(tracker)` (`ServerPlayer.onLeaveCombat`, `ServerPlayer`): the
/// duration is `getCombatDuration()` at the moment the combat ended.
fn send_combat_end(server: &ServerState, eid: i32, duration: i32) {
    use mc_protocol::Encode;
    let Some(p) = server.players().players.get(&eid) else { return };
    let mut body = Vec::with_capacity(8);
    mc_protocol::packets::play_clientbound_world::PlayerCombatEnd { duration_ticks: duration }.encode(&mut body);
    p.conn.send_shared(
        mc_protocol::packets::play_clientbound_world::PlayerCombatEnd::ID,
        bytes::Bytes::from(body),
    );
}

/// `CombatTracker.recheckStatus` for a player (`CombatTracker`) with `alive` as `LivingEntity.isAlive()`.
/// Called at death by `ServerPlayer.die` (`ServerPlayer`).
pub fn recheck_combat(server: &mut ServerState, eid: i32, alive: bool) {
    let at_tick = server.core().tick_count as i32;
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if let Some(duration) = p.combat.recheck_status(at_tick, alive) {
        send_combat_end(server, eid, duration);
    }
}

/// The per-tick combat tick of a living player: `LivingEntity.tick` runs `recheckStatus` only when
/// `tickCount % 20 == 0` (`LivingEntity`, 26.3).
pub fn tick_combat(server: &mut ServerState, eid: i32) {
    let at_tick = server.core().tick_count as i32;
    let alive = server.players().players.get(&eid).is_some_and(|p| !p.dead && p.health > 0.0);
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if let Some(duration) = p.combat.tick_recheck(at_tick, alive) {
        send_combat_end(server, eid, duration);
    }
}
