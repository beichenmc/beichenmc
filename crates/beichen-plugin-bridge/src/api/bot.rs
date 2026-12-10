//! `beichenmc:bot@0.1.0` WIT host implementation for [`ServerCtx`].

use beichen_player::BotInput;
use beichen_plugin_host::bot_ext::beichenmc::bot::bot as bw;
use mc_data::math::{BlockPos, Vec3};
use uuid::Uuid;

use super::super::ctx::ServerCtx;
use super::level_id_for;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl bw::Host for ServerCtx {
    fn spawn(
        &mut self,
        profile: bw::BotProfile,
        world: String,
        pos: bw::Vec3,
        yaw: f32,
        pitch: f32,
    ) -> R<Option<String>> {
        beichen_plugin_host::stats::name_host_call("bot.spawn");
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let uuid_override = if profile.uuid.trim().is_empty() {
            None
        } else {
            Uuid::parse_str(profile.uuid.trim()).ok()
        };
        let res = api.server.bot_spawn(
            profile.name,
            uuid_override,
            profile.skin_value,
            profile.skin_signature,
            level,
            Vec3::new(pos.x, pos.y, pos.z),
            yaw,
            pitch,
        );
        Ok(res.map(|(_, u)| u.hyphenated().to_string()))
    }

    fn despawn(&mut self, bot: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.despawn");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_despawn(eid))
    }

    fn is_bot(&mut self, player: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.is_bot");
        let api = self.api()?;
        Ok(api.server.bot_resolve_eid(&player).is_some())
    }

    fn set_input(&mut self, bot: String, input: bw::BotInput) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.set_input");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_set_input(
            eid,
            BotInput {
                forward: input.forward,
                strafe: input.strafe,
                jump: input.jump,
                sprint: input.sprint,
                sneak: input.sneak,
                yaw: input.yaw,
                pitch: input.pitch,
            },
        ))
    }

    fn attack(&mut self, bot: String, target_eid: i32) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.attack");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_attack(eid, target_eid))
    }

    fn use_item(&mut self, bot: String, hand: u8) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.use_item");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_use_item(eid, hand))
    }

    fn release_use_item(&mut self, bot: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.release_use_item");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_release_use_item(eid))
    }

    fn use_item_on(
        &mut self,
        bot: String,
        pos: bw::BlockPos,
        face: u8,
        hit: bw::Vec3,
        hand: u8,
    ) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.use_item_on");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_use_item_on(
            eid,
            BlockPos::new(pos.x, pos.y, pos.z),
            face,
            Vec3::new(hit.x, hit.y, hit.z),
            hand,
        ))
    }

    fn select_slot(&mut self, bot: String, slot: u8) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.select_slot");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_select_slot(eid, slot))
    }

    fn swap_offhand(&mut self, bot: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.swap_offhand");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_swap_offhand(eid))
    }

    fn swap_slots(&mut self, bot: String, slot_a: u8, slot_b: u8) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.swap_slots");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_eid(&bot) else {
            return Ok(false);
        };
        Ok(api.server.bot_swap_slots(eid, slot_a, slot_b))
    }

    fn get_combat_state(&mut self, player: String) -> R<Option<bw::CombatState>> {
        beichen_plugin_host::stats::name_host_call("bot.get_combat_state");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_any_player_eid(&player) else {
            return Ok(None);
        };
        let Some(s) = api.server.bot_combat_state(eid) else {
            return Ok(None);
        };
        Ok(Some(bw::CombatState {
            eid: s.eid,
            uuid: s.uuid.hyphenated().to_string(),
            name: s.name,
            is_bot: s.is_bot,
            world: s.world,
            pos: bw::Vec3 {
                x: s.pos.x,
                y: s.pos.y,
                z: s.pos.z,
            },
            vel: bw::Vec3 {
                x: s.vel.x,
                y: s.vel.y,
                z: s.vel.z,
            },
            yaw: s.yaw,
            pitch: s.pitch,
            health: s.health,
            max_health: s.max_health,
            absorption: s.absorption,
            food: s.food,
            on_ground: s.on_ground,
            in_water: s.in_water,
            in_cobweb: s.in_cobweb,
            is_sprinting: s.is_sprinting,
            is_sneaking: s.is_sneaking,
            is_dead: s.is_dead,
            fall_distance: s.fall_distance,
            fire_ticks: s.fire_ticks,
            hurt_cooldown: s.hurt_cooldown,
            attack_strength: s.attack_strength,
            is_using_item: s.is_using_item,
            using_item: s.using_item,
            using_ticks: s.using_ticks,
            is_blocking_shield: s.is_blocking_shield,
            shield_cooldown: s.shield_cooldown,
            selected_slot: s.selected_slot,
            main_hand_item: s.main_hand_item,
            off_hand_item: s.off_hand_item,
        }))
    }

    fn nearby_entities(
        &mut self,
        world: String,
        center: bw::Vec3,
        radius: f64,
    ) -> R<Vec<bw::NearbyEntity>> {
        beichen_plugin_host::stats::name_host_call("bot.nearby_entities");
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        let ents = api.server.bot_nearby_entities(
            level,
            Vec3::new(center.x, center.y, center.z),
            radius,
        );
        Ok(ents
            .into_iter()
            .map(|e| bw::NearbyEntity {
                eid: e.eid,
                kind: e.kind,
                pos: bw::Vec3 {
                    x: e.pos.x,
                    y: e.pos.y,
                    z: e.pos.z,
                },
                vel: bw::Vec3 {
                    x: e.vel.x,
                    y: e.vel.y,
                    z: e.vel.z,
                },
                is_player: e.is_player,
                is_bot: e.is_bot,
                uuid: e.uuid,
            })
            .collect())
    }

    fn raycast(
        &mut self,
        world: String,
        origin: bw::Vec3,
        dir: bw::Vec3,
        max_dist: f64,
    ) -> R<Option<bw::RaycastHit>> {
        beichen_plugin_host::stats::name_host_call("bot.raycast");
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(None);
        };
        let hit = api.server.bot_raycast(
            level,
            Vec3::new(origin.x, origin.y, origin.z),
            Vec3::new(dir.x, dir.y, dir.z),
            max_dist,
        );
        Ok(hit.map(|h| bw::RaycastHit {
            pos: bw::BlockPos {
                x: h.pos.x,
                y: h.pos.y,
                z: h.pos.z,
            },
            face: h.face,
            hit: bw::Vec3 {
                x: h.hit.x,
                y: h.hit.y,
                z: h.hit.z,
            },
            block_state: h.block_state,
        }))
    }

    fn pathfind(
        &mut self,
        world: String,
        from: bw::BlockPos,
        to: bw::BlockPos,
        max_nodes: u32,
    ) -> R<Vec<bw::BlockPos>> {
        beichen_plugin_host::stats::name_host_call("bot.pathfind");
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(Vec::new());
        };
        let path = api.server.bot_pathfind(
            level,
            BlockPos::new(from.x, from.y, from.z),
            BlockPos::new(to.x, to.y, to.z),
            max_nodes,
        );
        Ok(path
            .into_iter()
            .map(|bp| bw::BlockPos {
                x: bp.x,
                y: bp.y,
                z: bp.z,
            })
            .collect())
    }

    fn estimate_explosion_damage(
        &mut self,
        world: String,
        center: bw::Vec3,
        power: f32,
        target: String,
    ) -> R<f32> {
        beichen_plugin_host::stats::name_host_call("bot.estimate_explosion_damage");
        let api = self.api()?;
        let Some(level) = level_id_for(api.server, &world) else {
            return Ok(0.0);
        };
        let Some(eid) = api.server.bot_resolve_any_player_eid(&target) else {
            return Ok(0.0);
        };
        Ok(api.server.bot_estimate_explosion_damage(
            level,
            Vec3::new(center.x, center.y, center.z),
            power,
            eid,
        ))
    }

    fn set_slot_potion(&mut self, player: String, slot: u8, potion: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.set_slot_potion");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_any_player_eid(&player) else {
            return Ok(false);
        };
        Ok(api.server.bot_set_slot_potion(eid, slot, &potion))
    }

    fn has_effect(&mut self, player: String, effect: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("bot.has_effect");
        let api = self.api()?;
        let Some(eid) = api.server.bot_resolve_any_player_eid(&player) else {
            return Ok(false);
        };
        Ok(api.server.bot_has_effect(eid, &effect))
    }
}
