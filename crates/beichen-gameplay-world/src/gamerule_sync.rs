//! Centralized live side effects for gamerule changes (`MinecraftServer.onGameRuleChanged`).
//!
//! Invoked by `/gamerule`, the WASM plugin bridge (`world.set-gamerule`), and
//! the native addon host (`HostRequest::SetGameRule`) so toggling any gamerule
//! immediately broadcasts the required protocol/state updates to connected
//! players (`advance_time`, `immediate_respawn`, `limited_crafting`,
//! `locator_bar`, `reduced_debug_info`).

use std::sync::LazyLock;

use beichen_player::conn::ConnExt as _;
use beichen_state::hooks::HostOps;
use beichen_state::level::LevelId;
use bytes::Bytes;
use mc_protocol::Encode as _;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::tracked_waypoint::{TrackedWaypoint, WaypointIcon};
use mc_rules::attributes;

use crate::waypoints::{Actor, WaypointWorld, locator_changed};

static NULL_ICON: LazyLock<WaypointIcon> = LazyLock::new(WaypointIcon::null);

/// Parse, store, and apply live side effects for one gamerule mutation on any
/// [`HostOps`] host. Returns the stored value (`0`/`1` for booleans, raw `i64`
/// for integers), or `None` when `rule` is unknown or `value` fails to parse.
pub fn set_gamerule(server: &mut dyn HostOps, rule: &str, value: &str) -> Option<i64> {
    let set = beichen_world::gamerules::parse_set(&mut server.core_mut().gamerules, rule, value)?;
    apply_gamerule_side_effects(server, rule, set);
    Some(set)
}

/// Apply all vanilla live side effects for a gamerule that was just written to
/// `server.core().gamerules`.
pub fn apply_gamerule_side_effects(server: &mut dyn HostOps, rule: &str, set: i64) {
    let name = beichen_world::gamerules::unnamespace(rule);
    let on = set != 0;

    // `MinecraftServer.onGameRuleChanged(ADVANCE_TIME)`: full clock sync with
    // `rate = 0` when paused/disabled so clients immediately freeze/resume sky.
    if name == beichen_world::gamerules::rules::ADVANCE_TIME {
        let clocks = clock_updates_full(server, on);
        let pkt = wp::SetTime {
            game_time: server.overworld().world_ticks.game_time(),
            clocks,
        };
        let mut body = Vec::with_capacity(24);
        pkt.encode(&mut body);
        server.broadcast_raw(wp::SetTime::ID, Bytes::from(body));
        return;
    }

    // `MinecraftServer.onGameRuleChanged(IMMEDIATE_RESPAWN | LIMITED_CRAFTING)`:
    // `ClientboundGameEventPacket` type 11 (`IMMEDIATE_RESPAWN`) or 12
    // (`LIMITED_CRAFTING`) with `param = value ? 1.0 : 0.0` to every player.
    let game_event = if name == beichen_world::gamerules::rules::IMMEDIATE_RESPAWN {
        Some(11u8)
    } else if name == "limited_crafting" {
        Some(12u8)
    } else {
        None
    };
    if let Some(event) = game_event {
        let mut body = Vec::with_capacity(5);
        wp::GameEvent {
            event,
            param: if on { 1.0 } else { 0.0 },
        }
        .encode(&mut body);
        server.broadcast_raw(wp::GameEvent::ID, Bytes::from(body));
        return;
    }

    // `MinecraftServer.onGameRuleChanged(LOCATOR_BAR)`: re-evaluate every
    // player in every level when turned on, or immediately break every live
    // locator-bar connection (sending `Untrack`) when turned off.
    if name == "locator_bar" {
        sync_locator_bar(server, on);
        return;
    }

    // `GameRules.REDUCED_DEBUG_INFO`: `ClientboundEntityEventPacket` 22 (reduced)
    // or 23 (full) sent per player with that player's own entity id.
    if name == "reduced_debug_info" {
        let event_id = if on {
            mc_data::entity_event::REDUCED_DEBUG_INFO
        } else {
            mc_data::entity_event::FULL_DEBUG_INFO
        };
        for (&eid, p) in &server.players().players {
            p.conn.send(
                wp::EntityEvent::ID,
                &wp::EntityEvent {
                    entity_id: eid,
                    event_id,
                },
            );
        }
    }
}

fn world_clock_id(name: &str) -> i32 {
    mc_data::synced::entry_id("minecraft:world_clock", name)
        .map(i32::from)
        .unwrap_or(0)
}

fn clock_update_of(
    name: &str,
    total_ticks: i64,
    run: beichen_world::saved_data::ClockRun,
    advance_time: bool,
) -> wp::ClockUpdate {
    wp::ClockUpdate {
        clock: world_clock_id(name),
        total_ticks,
        partial_tick: run.partial_tick,
        rate: if run.paused || !advance_time {
            0.0
        } else {
            run.rate
        },
    }
}

fn clock_updates_full(server: &dyn HostOps, advance_time: bool) -> Vec<wp::ClockUpdate> {
    let ld = &server.overworld().world.level_dat;
    vec![
        clock_update_of(
            "minecraft:overworld",
            ld.time_of_day,
            ld.overworld_run,
            advance_time,
        ),
        clock_update_of(
            "minecraft:the_end",
            ld.end_clock_ticks,
            ld.end_run,
            advance_time,
        ),
    ]
}

fn sync_locator_bar(server: &mut dyn HostOps, enabled: bool) {
    let lids: Vec<LevelId> = server.worlds().levels.iter().map(|l| l.id).collect();
    for lid in lids {
        let players: Vec<i32> = if enabled {
            server
                .players()
                .players
                .iter()
                .filter(|(_, p)| p.level == lid)
                .map(|(&eid, _)| eid)
                .collect()
        } else {
            Vec::new()
        };
        let mut manager = std::mem::take(&mut server.level_mut(lid).waypoints);
        {
            let world = HostWaypointWorld { server };
            let player_map = &server.players().players;
            let mut out = |receiver: i32, packet: TrackedWaypoint| {
                if let Some(p) = player_map.get(&receiver) {
                    p.conn.send(TrackedWaypoint::ID, &packet);
                }
            };
            locator_changed(&mut manager, &world, &mut out, &players, enabled);
        }
        server.level_mut(lid).waypoints = manager;
    }
}

struct HostWaypointWorld<'a> {
    server: &'a dyn HostOps,
}

fn host_passengers_contain(
    server: &dyn HostOps,
    source: i32,
    receiver: i32,
    depth: u32,
) -> bool {
    if depth > 64 {
        return false;
    }
    let Some(e) = server.entity_of(source) else {
        return false;
    };
    e.passengers
        .iter()
        .any(|&p| p == receiver || host_passengers_contain(server, p, receiver, depth + 1))
}

impl WaypointWorld for HostWaypointWorld<'_> {
    fn actor(&self, eid: i32) -> Option<Actor<'_>> {
        if let Some(p) = self.server.players().players.get(&eid) {
            return Some(Actor {
                uuid: p.identity.uuid,
                pos: (p.pos.x, p.pos.y, p.pos.z),
                transmit_range: p.attributes.value_of_now(&attributes::WAYPOINT_TRANSMIT_RANGE),
                receive_range: p.attributes.value_of_now(&attributes::WAYPOINT_RECEIVE_RANGE),
                spectator: p.gamemode == 3,
                first_tick: p.first_tick,
                view: Some(p.view),
                icon: &p.locator_icon,
                team_rgb: None,
            });
        }
        let e = self.server.entity_of(eid)?;
        Some(Actor {
            uuid: e.uuid,
            pos: (e.pos.x, e.pos.y, e.pos.z),
            transmit_range: 6.0E7,
            receive_range: 0.0,
            spectator: false,
            first_tick: e.first_tick,
            view: None,
            icon: &NULL_ICON,
            team_rgb: None,
        })
    }

    fn locator_bar(&self) -> bool {
        beichen_world::gamerules::get_bool(&self.server.core().gamerules, "locator_bar")
    }

    fn has_indirect_passenger(&self, source: i32, receiver: i32) -> bool {
        host_passengers_contain(self.server, source, receiver, 0)
    }

    fn hides(&self, receiver: i32, source: i32) -> bool {
        self.server
            .players()
            .players
            .get(&receiver)
            .is_some_and(|p| p.hides_entity(source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_world::saved_data::ClockRun;

    #[test]
    fn clock_update_zeros_rate_when_advance_time_disabled_or_paused() {
        let running = ClockRun {
            partial_tick: 0.25,
            rate: 1.0,
            paused: false,
        };
        let paused = ClockRun {
            partial_tick: 0.25,
            rate: 1.0,
            paused: true,
        };

        let on = clock_update_of("minecraft:overworld", 6000, running, true);
        assert_eq!(on.total_ticks, 6000);
        assert_eq!(on.rate, 1.0);

        let off = clock_update_of("minecraft:overworld", 6000, running, false);
        assert_eq!(off.total_ticks, 6000);
        assert_eq!(off.rate, 0.0);

        let clock_paused = clock_update_of("minecraft:overworld", 6000, paused, true);
        assert_eq!(clock_paused.rate, 0.0);
    }

    #[test]
    fn unnamespace_recognizes_namespaced_live_sync_rules() {
        assert_eq!(
            beichen_world::gamerules::unnamespace("minecraft:locator_bar"),
            "locator_bar"
        );
        assert_eq!(
            beichen_world::gamerules::unnamespace("minecraft:advance_time"),
            beichen_world::gamerules::rules::ADVANCE_TIME
        );
        assert_eq!(
            beichen_world::gamerules::unnamespace("minecraft:reduced_debug_info"),
            "reduced_debug_info"
        );
        assert_eq!(
            beichen_world::gamerules::unnamespace("minecraft:immediate_respawn"),
            beichen_world::gamerules::rules::IMMEDIATE_RESPAWN
        );
        assert_eq!(
            beichen_world::gamerules::unnamespace("minecraft:limited_crafting"),
            "limited_crafting"
        );
    }
}
