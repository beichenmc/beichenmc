//! Player statistics — the counters the server awards and the
//! `ClientboundAwardStats` reply.
//!
//! `ServerStatsCounter`, `Stats`.
//!
//! The counter store is [`beichen_world::stats::ServerStatsCounter`]; this
//! module owns the wire half and the two villager award points:
//!
//! * `Player.awardStat(Stats.TALKED_TO_VILLAGER)` on a main-hand villager or
//!   wandering-trader click (`Villager`, `WanderingTrader`).
//! * `Player.awardStat(Stats.TRADED_WITH_VILLAGER)` in
//!   `MerchantResultSlot.onTake` (`MerchantResultSlot`).
//!
//! `ServerGamePacketListenerImpl.handleClientCommand`'s REQUEST_STATS answers
//! with one `ClientboundAwardStatsPacket` built from the dirty set
//! (`ServerGamePacketListenerImpl`,
//! `ServerStatsCounter`).
//!
//! No per-tick work: awarding and sending happen only on a click, a trade and a
//! client request.

use beichen_world::stats::{
    ServerStatsCounter, StatCategory, RAID_TRIGGER, RAID_WIN, TALKED_TO_VILLAGER,
    TRADED_WITH_VILLAGER,
};
use mc_protocol::packets::play_clientbound_ui as wp;

use beichen_player::conn::ConnExt;

/// The `minecraft:custom_stat` protocol id of a serialized stat id
/// (`registries.json`), the `StatEntry.value` of the wire pair.
fn custom_stat_id(stat: &str) -> Option<i32> {
    mc_data::registry::protocol_id("minecraft:custom_stat", stat)
}

/// `Player.awardStat(StatType.get(value), amount)` for a registry-typed
/// category (`Stats`). One map increment, no scan. When a
/// `minecraft.<stat_type>:<entry>` objective exists, `ServerPlayer.awardStat`
/// adds `amount` to its score (`Scoreboard.forAllObjectives`) — a delta, not
/// the lifetime counter, so a late-created objective starts at the next award
/// and a hand-set score keeps its value plus the delta.
pub fn award_stat(server: &mut beichen_state::ServerState, player_id: i32, category: StatCategory, entry: &str, amount: i32) {
    if amount == 0 {
        return;
    }
    // The common case (no objective tracks this entry) is one map increment:
    // no holder clone, no objective-name allocation. An entry that cannot be
    // a criterion (past the inline limit) cannot have an objective either.
    let criteria = beichen_state::scoreboard::StatEntryName::new(entry)
        .map(|e| beichen_state::scoreboard::Criteria::Stat(category, e));
    let Some(criteria) = criteria.filter(|c| beichen_state::scoreboard::has_criteria(server.players(), *c)) else {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.stats.award_stat(category, entry, amount);
        }
        return;
    };
    let Some(holder) = server.players_mut().players.get_mut(&player_id).map(|p| {
        p.stats.award_stat(category, entry, amount);
        p.identity.name.clone()
    }) else {
        return;
    };
    beichen_state::scoreboard::for_each_criteria(server.players_mut(), criteria, &holder, |s| {
        s.value = s.value.wrapping_add(amount);
    });
}

/// `Player.awardStat(Stats.ITEM_USED.get(item))` — the per-item use counter
/// (`Stats`; `KnowledgeBookItem` is the ported caller).
pub fn award_item_used(server: &mut beichen_state::ServerState, player_id: i32, item: &str) {
    award_stat(server, player_id, StatCategory::USED, item, 1);
}

/// `Player.killedEntity` → `awardStat(Stats.ENTITY_KILLED.get(entity.getType()))`
/// (`Player`).
pub fn award_entity_killed(server: &mut beichen_state::ServerState, player_id: i32, type_name: &str) {
    award_stat(server, player_id, StatCategory::KILLED, type_name, 1);
}

/// `ServerPlayer.die` → `awardStat(Stats.ENTITY_KILLED_BY.get(killer.getType()))`
/// (`ServerPlayer`).
pub fn award_killed_by(server: &mut beichen_state::ServerState, player_id: i32, type_name: &str, amount: i32) {
    award_stat(server, player_id, StatCategory::KILLED_BY, type_name, amount);
}

/// `Block.playerDestroy` → `awardStat(Stats.BLOCK_MINED.get(this))`
/// (`Block`).
pub fn award_block_mined(server: &mut beichen_state::ServerState, player_id: i32, block: &str) {
    award_stat(server, player_id, StatCategory::MINED, block, 1);
}

/// `ItemStack.onCraftedBy` → `awardStat(Stats.ITEM_CRAFTED.get(item), craftCount)`
/// (`ItemStack`).
pub fn award_item_crafted(server: &mut beichen_state::ServerState, player_id: i32, item: &str, count: i32) {
    award_stat(server, player_id, StatCategory::CRAFTED, item, count);
}

/// `ServerPlayer.onEquippedItemBroken` → `awardStat(Stats.ITEM_BROKEN.get(item))`
/// (`ServerPlayer`).
pub fn award_item_broken(server: &mut beichen_state::ServerState, player_id: i32, item: &str) {
    award_stat(server, player_id, StatCategory::BROKEN, item, 1);
}

/// `ItemEntity.playerTouch` → `awardStat(Stats.ITEM_PICKED_UP.get(item), orgCount)`
/// (`ItemEntity`).
pub fn award_item_picked_up(server: &mut beichen_state::ServerState, player_id: i32, item: &str, count: i32) {
    award_stat(server, player_id, StatCategory::PICKED_UP, item, count);
}

/// `ServerPlayer.drop` → `awardStat(Stats.ITEM_DROPPED.get(item), count)`
/// (`ServerPlayer`).
pub fn award_item_dropped(server: &mut beichen_state::ServerState, player_id: i32, item: &str, count: i32) {
    award_stat(server, player_id, StatCategory::DROPPED, item, count);
}

/// `Player.awardStat(Stats.CUSTOM.get(stat))` — the custom-stat half of
/// `Player.awardStat` → `ServerPlayer.awardStat`: the counter increment (and
/// its dirty mark) plus the same delta onto any
/// `minecraft.custom:<stat>` objective as the registry-typed categories.
pub fn award(server: &mut beichen_state::ServerState, player_id: i32, stat: &str) {
    award_stat(server, player_id, StatCategory::CUSTOM, stat, 1);
}

/// `Player.awardStat(Stats.TALKED_TO_VILLAGER)` (`Villager`,
/// `WanderingTrader`).
pub fn award_talked_to_villager(server: &mut beichen_state::ServerState, player_id: i32) {
    award(server, player_id, TALKED_TO_VILLAGER);
}

/// `Player.awardStat(Stats.TRADED_WITH_VILLAGER)`
/// (`MerchantResultSlot`).
pub fn award_traded_with_villager(server: &mut beichen_state::ServerState, player_id: i32) {
    award(server, player_id, TRADED_WITH_VILLAGER);
}

/// `player.awardStat(Stats.RAID_TRIGGER)` (`Raid`): the omen was
/// absorbed before the raid's first wave spawned.
pub fn award_raid_trigger(server: &mut beichen_state::ServerState, player_id: i32) {
    award(server, player_id, RAID_TRIGGER);
}

/// `playerHero.awardStat(Stats.RAID_WIN)` (`Raid`): the raid reached
/// `VICTORY` and the player is one of its heroes.
pub fn award_raid_win(server: &mut beichen_state::ServerState, player_id: i32) {
    award(server, player_id, RAID_WIN);
}

/// `ServerStatsCounter.sendStats(player)`: every dirty counter as
/// one `ClientboundAwardStatsPacket`. The dirty set is drained even when the
/// packet cannot be built, so a counter is never sent twice without a new
/// award.
///
/// Each dirty id is `"<category>:<entry>"` for a registry-typed `StatType`
/// (`used:minecraft:bow`) and a bare `minecraft:<stat>` for `Stats.CUSTOM`
/// (`beichen_world::stats::ServerStatsCounter::take_dirty`). The wire pair is
/// `StatEntry { stat_type, value }`: the category's `minecraft:stat_type`
/// protocol id and the entry's id in that stat type's registry
/// (`Stats`, `registries.json`).
pub fn send_stats(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    // `sendStats` sends the packet even for an empty dirty map (it drains the
    // set first), so a fresh player's REQUEST_STATS still gets a reply.
    let dirty = p.stats.take_dirty();
    let mut entries = Vec::with_capacity(dirty.len());
    for (stat, value) in dirty {
        let Some(entry) = stat_entry(&stat) else { continue };
        entries.push((entry, value));
    }
    let packet = wp::AwardStats { stats: entries };
    p.conn.send(wp::AwardStats::ID, &packet);
}

/// The `StatEntry` for a dirty id: `"<category>:<entry>"` for a registry-typed
/// category, `minecraft:<stat>` for `Stats.CUSTOM`. `None` when the entry is
/// not in its registry, which vanilla cannot produce but a hand-edited file
/// can.
fn stat_entry(dirty: &str) -> Option<wp::StatEntry> {
    if let Some((cat, entry)) = dirty.split_once(beichen_world::stats::CATEGORY_SEP)
        && let Some(category) = StatCategory::by_name(cat)
        && category != StatCategory::CUSTOM
    {
        let value = mc_data::registry::protocol_id(category.registry, entry)?;
        return Some(wp::StatEntry { stat_type: category.protocol_id, value });
    }
    let id = custom_stat_id(dirty)?;
    Some(wp::StatEntry::custom(id))
}

/// `ServerStatsCounter.markAllDirty` on join (`PlayerList`): the
/// loaded counters are re-sent on the client's first REQUEST_STATS.
pub fn mark_all_dirty(server: &mut beichen_state::ServerState, player_id: i32) {
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.stats.mark_all_dirty();
    }
}

/// The counter value of one stat for a player (test/command read side).
pub fn value(server: &beichen_state::ServerState, player_id: i32, stat: &str) -> i32 {
    server
        .players().players
        .get(&player_id)
        .map(|p| p.stats.get(stat))
        .unwrap_or(0)
}

/// A `ServerStatsCounter`'s JSON as the wire sees it, for tests.
pub fn snapshot(server: &beichen_state::ServerState, player_id: i32) -> Option<&ServerStatsCounter> {
    server.players().players.get(&player_id).map(|p| &p.stats)
}
