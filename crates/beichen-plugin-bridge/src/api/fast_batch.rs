//! Host implementation for the additive `beichenmc:fast-batch@0.1.0` WIT interface.
//!
//! Provides batched, low-allocation snapshots of online player state, multi-node
//! permission queries (list + 64-bit bitmask), and lightweight inventory slot
//! summaries without touching the frozen `0.14.0` WIT package.

use beichen_plugin_host::{FastHostLookup, ItemSummary, LightPlayerState};
use mc_data::math::BlockPos;

use super::player::is_water_block;
use crate::ctx::{ServerCtx, eid_by_any, uuid_by_any};

impl FastHostLookup for ServerCtx {
    fn fast_online_player_states(&mut self) -> Vec<LightPlayerState> {
        beichen_plugin_host::stats::name_host_call("fast_host.online_player_states");
        let Ok(api) = self.api() else {
            return Vec::new();
        };
        let ps = api.server.players();
        let mut rows: Vec<(i32, &beichen_player::Player)> =
            ps.players.iter().map(|(&eid, p)| (eid, p)).collect();
        rows.sort_unstable_by_key(|(eid, _)| *eid);

        let mut out = Vec::with_capacity(rows.len());
        let mut uuid_buf = [0u8; 36];
        for (_, p) in rows {
            let level = api.server.level(p.level);
            let in_water = is_water_block(
                level
                    .world
                    .block_state(BlockPos::new(
                        p.pos.x.floor() as i32,
                        p.pos.y.floor() as i32,
                        p.pos.z.floor() as i32,
                    ))
                    .block(),
            );
            let max_health = p
                .attributes
                .get("max_health")
                .map(|i| i.value_now() as f32)
                .unwrap_or(20.0);
            out.push(LightPlayerState {
                player: p.identity.uuid.hyphenated().encode_lower(&mut uuid_buf).to_owned(),
                name: p.identity.name.clone(),
                world: level.dimension_name.clone(),
                x: p.pos.x,
                y: p.pos.y,
                z: p.pos.z,
                yaw: p.y_rot,
                pitch: p.x_rot,
                vx: p.delta.x,
                vy: p.delta.y,
                vz: p.delta.z,
                health: p.health,
                max_health,
                absorption: p.absorption,
                food: p.food,
                xp_level: p.xp_level,
                game_mode: p.gamemode.clamp(0, 3) as u8,
                op: p.op_level > 0,
                sneaking: (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0,
                in_water,
            });
        }
        out
    }

    fn fast_has_permissions_batch(&mut self, player: &str, nodes: &[String]) -> Vec<bool> {
        beichen_plugin_host::stats::name_host_call("fast_host.has_permissions_batch");
        if nodes.is_empty() {
            return Vec::new();
        }
        let Ok(api) = self.api() else {
            return vec![false; nodes.len()];
        };
        let Some(uuid) = uuid_by_any(api.server, player) else {
            return vec![false; nodes.len()];
        };
        let ps = api.server.players();
        let Some(p) = ps
            .player_uuid_index
            .get(&uuid)
            .and_then(|eid| ps.players.get(eid))
            .or_else(|| ps.players.values().find(|p| p.identity.uuid == uuid))
        else {
            return vec![false; nodes.len()];
        };
        let is_op = p.op_level > 0;
        let check_cache = api
            .shared
            .perm_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed);
        let explicit_of = |n: &str| {
            p.perms.as_ref().and_then(|pm| pm.has(n)).or_else(|| {
                if check_cache {
                    crate::ctx::permission_hint(&api.shared.perm_cache, uuid, n)
                } else {
                    None
                }
            })
        };
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            out.push(beichen_state::permissions::permission_verdict_inherited(
                node,
                explicit_of(node),
                &explicit_of,
                &api.shared.perm_inheritance,
                is_op,
                api.shared.perm_defaults.get(node).copied(),
                true,
            ));
        }
        out
    }

    fn fast_has_permissions_mask(&mut self, player: &str, nodes: &[String]) -> u64 {
        beichen_plugin_host::stats::name_host_call("fast_host.has_permissions_mask");
        if nodes.is_empty() {
            return 0;
        }
        let Ok(api) = self.api() else {
            return 0;
        };
        let Some(uuid) = uuid_by_any(api.server, player) else {
            return 0;
        };
        let ps = api.server.players();
        let Some(p) = ps
            .player_uuid_index
            .get(&uuid)
            .and_then(|eid| ps.players.get(eid))
            .or_else(|| ps.players.values().find(|p| p.identity.uuid == uuid))
        else {
            return 0;
        };
        let is_op = p.op_level > 0;
        let check_cache = api
            .shared
            .perm_cache_nonempty
            .load(std::sync::atomic::Ordering::Relaxed);
        let explicit_of = |n: &str| {
            p.perms.as_ref().and_then(|pm| pm.has(n)).or_else(|| {
                if check_cache {
                    crate::ctx::permission_hint(&api.shared.perm_cache, uuid, n)
                } else {
                    None
                }
            })
        };
        let mut mask = 0u64;
        for (i, node) in nodes.iter().take(64).enumerate() {
            if beichen_state::permissions::permission_verdict_inherited(
                node,
                explicit_of(node),
                &explicit_of,
                &api.shared.perm_inheritance,
                is_op,
                api.shared.perm_defaults.get(node).copied(),
                true,
            ) {
                mask |= 1u64 << i;
            }
        }
        mask
    }

    fn fast_get_item_summaries(&mut self, player: &str) -> Vec<ItemSummary> {
        beichen_plugin_host::stats::name_host_call("fast_host.get_item_summaries");
        let Ok(api) = self.api() else {
            return Vec::new();
        };
        let Some((eid, _)) = eid_by_any(api.server, player) else {
            return Vec::new();
        };
        let Some(p) = api.server.players().players.get(&eid) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(p.inventory.slots.len());
        for (slot_idx, slot) in p.inventory.slots.iter().enumerate() {
            if let Some(stack) = slot.0.as_ref()
                && stack.count > 0
            {
                out.push(ItemSummary {
                    slot: slot_idx as u16,
                    item_id: stack.item.name().to_owned(),
                    count: stack.count.clamp(0, u8::MAX as i32) as u8,
                });
            }
        }
        out
    }
}
