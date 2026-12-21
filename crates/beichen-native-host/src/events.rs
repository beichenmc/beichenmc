//! [`GameHooks`] implementation for [`NativePluginGame`], chaining seamlessly
//! with any inner [`GameHooks`] (including WASM `PluginGame`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use beichen_native_abi::{
    BlockPosDto, CommandRequest, EnchantOfferDto, NativeEvent, PotionEffectDto, TabCompleteRequest,
    Vec3Dto, event_mask as nm,
};
use beichen_state::hooks::{
    AcquireTradeInfo, DamageInfo, DeathInfo, DeathOutcome, EnchantOffer, EnchantPreviewOffer,
    EntityAction, EventMask, GameHooks, GuiClick, HostOps, LeavesDecayInfo, LootInfo,
    PluginAdminOp, PluginProfileStats, PotionEffectAction, RespawnChoice,
};
use beichen_state::level::LevelId;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_rules::effects::{MobEffect, MobEffectInstance};

use crate::dispatch::{
    block_state_string, json_text, level_short_name, player_to_dto, stack_from_b64, stack_to_b64,
    text_to_json,
};
use crate::{NativePluginGame, native_mask_to_hook_mask};

impl NativePluginGame {
    #[inline]
    fn any_listens(&self, bit: u64) -> bool {
        (self.cached_combined_mask & bit) != 0
    }

    fn dispatch_all(
        &mut self,
        host: &mut dyn HostOps,
        bit: u64,
        event: &NativeEvent,
    ) -> Vec<beichen_native_abi::NativeEventOutcome> {
        if !self.any_listens(bit) {
            return Vec::new();
        }
        let Ok(payload) = serde_json::to_vec(event) else {
            return Vec::new();
        };
        let mut outcomes = Vec::new();
        let mut disabled_any = false;
        for addon in &mut self.addons {
            let was_enabled = addon.enabled;
            if let Some(o) = addon.invoke_event_raw(host, bit, &payload) {
                outcomes.push(o);
            }
            if was_enabled && !addon.enabled {
                disabled_any = true;
            }
        }
        if disabled_any {
            self.recompute_cached_mask();
            // A listener disabled mid-dispatch may have been a portal
            // handler behind an unchanged aggregate mask; publish the new
            // identity now instead of waiting for the next tick's sync.
            self.publish_portal_identity(host);
        }
        outcomes
    }

    /// FT7: check `any_listens(bit)` BEFORE constructing `NativeEvent` (zero
    /// `String`/`Vec`/base64 allocations when no native addon listens to `bit`).
    #[inline]
    fn dispatch_lazy(
        &mut self,
        host: &mut dyn HostOps,
        bit: u64,
        build: impl FnOnce(&dyn HostOps) -> NativeEvent,
    ) -> Vec<beichen_native_abi::NativeEventOutcome> {
        if !self.any_listens(bit) {
            return Vec::new();
        }
        let ev = build(host);
        self.dispatch_all(host, bit, &ev)
    }
}

impl GameHooks for NativePluginGame {
    fn listens(&self) -> EventMask {
        let base = self.inner.as_ref().map_or(EventMask::EMPTY, |g| g.listens());
        base | native_mask_to_hook_mask(self.combined_native_mask())
    }

    fn on_join(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_join(host, player);
        }
        if !self.any_listens(nm::JOIN) {
            return;
        }
        if let Some(dto) = host.players().players.get(&player).map(|p| player_to_dto(host, p)) {
            let ev = NativeEvent::Join { player: dto };
            let _ = self.dispatch_all(host, nm::JOIN, &ev);
        }
    }

    fn on_quit(&mut self, host: &mut dyn HostOps, player: i32) {
        if self.any_listens(nm::QUIT)
            && let Some((uuid, name)) = host
                .players()
                .players
                .get(&player)
                .map(|p| (p.identity.uuid.to_string(), p.identity.name.clone()))
        {
            let ev = NativeEvent::Quit {
                eid: player,
                uuid,
                name,
            };
            let _ = self.dispatch_all(host, nm::QUIT, &ev);
        }
        if let Some(inner) = self.inner.as_mut() {
            inner.on_quit(host, player);
        }
    }

    fn on_tick(&mut self, host: &mut dyn HostOps) {
        self.pending_block_break = None;
        if let Some(inner) = self.inner.as_mut() {
            inner.on_tick(host);
        }
        let tick = host.core().tick_count;
        for addon in &mut self.addons {
            if !addon.enabled {
                continue;
            }
            // SAFETY: synchronous tick-thread callback; stack `ScopedHostCtx` stays alive across call.
            let res = addon.with_host_handle(host, |handle, vt| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                    (vt.on_tick)(vt.addon_ctx, handle, tick)
                }))
            });
            if res.is_err() {
                tracing::error!(
                    "native addon `{}` panicked in on_tick(tick={tick}); disabling addon",
                    addon.name
                );
                addon.enabled = false;
                addon.cached_mask = 0;
            }
        }
        self.sync_listen_mask(host);
    }

    fn on_shutdown(&mut self, host: &mut dyn HostOps) {
        for addon in &mut self.addons {
            if !addon.enabled {
                continue;
            }
            // SAFETY: synchronous tick-thread callback while players are still online.
            let res = addon.with_host_handle(host, |handle, vt| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                    (vt.on_disable)(vt.addon_ctx, handle)
                }))
            });
            if res.is_err() {
                tracing::error!("native addon `{}` panicked in on_disable", addon.name);
            }
            addon.enabled = false;
            addon.cached_mask = 0;
        }
        self.cached_combined_mask = 0;
        self.publish_portal_identity(host);
        if let Some(inner) = self.inner.as_mut() {
            inner.on_shutdown(host);
        }
    }

    fn on_gamemode_change(&mut self, host: &mut dyn HostOps, player: i32, mode: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_gamemode_change(host, player, mode);
        }
        let _ = self.dispatch_lazy(host, nm::GAMEMODE_CHANGE, |_| {
            NativeEvent::GameModeChange { eid: player, mode }
        });
    }

    fn on_health_score(&mut self, host: &mut dyn HostOps, player: i32, score: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_health_score(host, player, score);
        }
    }

    fn on_chat(&mut self, host: &mut dyn HostOps, player: i32, message: &mut String) -> bool {
        let mut cancelled = false;
        if let Some(inner) = self.inner.as_mut()
            && inner.on_chat(host, player, message)
        {
            cancelled = true;
        }
        if !self.any_listens(nm::CHAT) {
            return cancelled;
        }
        if let Some(uuid) = host
            .players()
            .players
            .get(&player)
            .map(|p| p.identity.uuid.to_string())
        {
            let ev = NativeEvent::Chat {
                eid: player,
                uuid,
                message: message.clone(),
            };
            for o in self.dispatch_all(host, nm::CHAT, &ev) {
                if let Some(m) = o.message {
                    *message = m;
                }
                if o.cancelled {
                    cancelled = true;
                }
            }
        }
        cancelled
    }

    fn on_command(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        label: &str,
        args: &[String],
    ) -> (bool, String) {
        // FT7: check `owns_command` BEFORE allocating `CommandRequest` strings/vecs.
        if self.addons.iter().any(|a| a.owns_command(label)) {
            let raw_line = if args.is_empty() {
                label.to_string()
            } else {
                format!("{label} {}", args.join(" "))
            };
            let (player_uuid, player_name, op_level) =
                match player.and_then(|eid| host.players().players.get(&eid)) {
                    Some(p) => (
                        Some(p.identity.uuid.to_string()),
                        Some(p.identity.name.clone()),
                        p.op_level,
                    ),
                    None => (None, None, 4),
                };
            let req = CommandRequest {
                player_eid: player,
                player_uuid,
                player_name,
                op_level,
                label: label.to_string(),
                args: args.to_vec(),
                raw_line,
            };
            let mut disabled_any = false;
            let mut result = None;
            for addon in &mut self.addons {
                if addon.owns_command(label) {
                    let was_enabled = addon.enabled;
                    let resp = addon.invoke_command(host, &req);
                    if was_enabled && !addon.enabled {
                        disabled_any = true;
                    }
                    if resp.handled {
                        result = Some((true, resp.output));
                        break;
                    }
                }
            }
            if disabled_any {
                self.recompute_cached_mask();
                self.publish_portal_identity(host);
            }
            if let Some(res) = result {
                return res;
            }
        }
        if let Some(inner) = self.inner.as_mut() {
            return inner.on_command(host, player, label, args);
        }
        (false, String::new())
    }

    fn suggest_command(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        command: &str,
    ) -> Option<Vec<String>> {
        let root = command.split_whitespace().next().unwrap_or("");
        // FT7: check `owns_command` BEFORE allocating `TabCompleteRequest`.
        if self.addons.iter().any(|a| a.owns_command(root)) {
            let player_uuid = player
                .and_then(|eid| host.players().players.get(&eid))
                .map(|p| p.identity.uuid.to_string());
            let req = TabCompleteRequest {
                player_eid: player,
                player_uuid,
                command_line: command.to_string(),
            };
            let mut disabled_any = false;
            let mut result = None;
            for addon in &mut self.addons {
                if addon.owns_command(root) {
                    let was_enabled = addon.enabled;
                    let s = addon.invoke_tab_complete(host, &req);
                    if was_enabled && !addon.enabled {
                        disabled_any = true;
                    }
                    if let Some(s) = s {
                        result = Some(s);
                        break;
                    }
                }
            }
            if disabled_any {
                self.recompute_cached_mask();
                self.publish_portal_identity(host);
            }
            if let Some(s) = result {
                return Some(s);
            }
        }
        self.inner
            .as_mut()
            .and_then(|g| g.suggest_command(host, player, command))
    }

    fn on_command_preprocess(
        &mut self,
        host: &mut dyn HostOps,
        player: Option<i32>,
        name: &mut String,
        args: &mut Vec<String>,
    ) -> bool {
        let mut cancelled = self
            .inner
            .as_mut()
            .is_some_and(|g| g.on_command_preprocess(host, player, name, args));
        if !self.any_listens(nm::COMMAND_PREPROCESS) {
            return cancelled;
        }
        let ev = NativeEvent::CommandPreprocess {
            player_eid: player,
            name: name.clone(),
            args: args.clone(),
        };
        for o in self.dispatch_all(host, nm::COMMAND_PREPROCESS, &ev) {
            if let Some(n) = o.command_name {
                *name = n;
            }
            if let Some(a) = o.command_args {
                *args = a;
            }
            if o.cancelled {
                cancelled = true;
            }
        }
        cancelled
    }

    fn on_block_break(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        self.pending_block_break = None;
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_block_break(host, player, pos, state));
        if !self.any_listens(nm::BLOCK_BREAK) {
            return allow;
        }
        let world = level_short_name(host, host.player_level(player));
        let ev = NativeEvent::BlockBreak {
            eid: player,
            world,
            pos: BlockPosDto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            state: block_state_string(state),
            state_id: state.0 as u32,
        };
        let mut suppress_drops = false;
        let mut dropped_xp: Option<i32> = None;
        for o in self.dispatch_all(host, nm::BLOCK_BREAK, &ev) {
            if o.suppress_drops {
                suppress_drops = true;
            }
            if let Some(xp) = o.dropped_xp {
                dropped_xp = Some(xp);
            }
            if o.cancelled {
                allow = false;
            }
        }
        if allow && (suppress_drops || dropped_xp.is_some()) {
            self.pending_block_break = Some((player, pos, suppress_drops, dropped_xp));
        }
        allow
    }

    fn on_block_break_exp(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: BlockState,
    ) -> Option<i32> {
        let base = self
            .inner
            .as_mut()
            .and_then(|g| g.on_block_break_exp(host, player, pos, state));
        if let Some((p, bpos, _, ref mut xp)) = self.pending_block_break
            && p == player
            && bpos == pos
            && let Some(override_xp) = xp.take()
        {
            return Some(override_xp);
        }
        base
    }

    fn on_block_place(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: BlockState,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_block_place(host, player, pos, state));
        if !self.any_listens(nm::BLOCK_PLACE) {
            return allow;
        }
        let world = level_short_name(host, host.player_level(player));
        let ev = NativeEvent::BlockPlace {
            eid: player,
            world,
            pos: BlockPosDto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            state: block_state_string(state),
            state_id: state.0 as u32,
        };
        for o in self.dispatch_all(host, nm::BLOCK_PLACE, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_block_interact_faced(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        face: u8,
        hand: i32,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_block_interact_faced(host, player, pos, face, hand));
        if !self.any_listens(nm::BLOCK_INTERACT) {
            return allow;
        }
        let world = level_short_name(host, host.player_level(player));
        let ev = NativeEvent::BlockInteract {
            eid: player,
            world,
            pos: BlockPosDto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            face,
            hand: hand as u8,
        };
        for o in self.dispatch_all(host, nm::BLOCK_INTERACT, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_block_drop_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        state: BlockState,
        drops: &mut Vec<ItemStack>,
    ) -> bool {
        let suppressed_by_break = match self.pending_block_break {
            Some((p, bpos, suppress, _)) if p == player => {
                self.pending_block_break = None;
                bpos == pos && suppress
            }
            _ => false,
        };
        if suppressed_by_break {
            drops.clear();
            return false;
        }
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_block_drop_item(host, player, pos, state, drops));
        if !self.any_listens(nm::BLOCK_DROP_ITEM) {
            if !allow {
                drops.clear();
            }
            return allow;
        }
        let level = host.player_level(player);
        let world = level_short_name(host, level);
        let ev = NativeEvent::BlockDropItem {
            eid: player,
            world,
            pos: BlockPosDto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            state: block_state_string(state),
            drops_b64: drops.iter().map(|s| stack_to_b64(Some(s))).collect(),
        };
        let mut extra_xp: Option<i32> = None;
        for o in self.dispatch_all(host, nm::BLOCK_DROP_ITEM, &ev) {
            if let Some(new_drops) = o.drops_b64 {
                *drops = new_drops
                    .iter()
                    .filter_map(|b| stack_from_b64(b))
                    .collect();
            }
            if let Some(xp) = o.dropped_xp {
                extra_xp = Some(xp);
            }
            if o.suppress_drops || o.cancelled {
                allow = false;
            }
        }
        if let Some(xp) = extra_xp
            && xp > 0
        {
            let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            let _ = host.spawn_experience_orb(level, center, xp);
        }
        if !allow {
            drops.clear();
        }
        allow
    }

    fn on_damage_committed(&mut self, host: &mut dyn HostOps, info: &DamageInfo, dealt: f32, absorbed: f32) {
        if let Some(inner) = &mut self.inner {
            inner.on_damage_committed(host, info, dealt, absorbed);
        }
    }

    fn on_damage_ctx(&mut self, host: &mut dyn HostOps, info: &mut DamageInfo) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_damage_ctx(host, info));
        if !self.any_listens(nm::DAMAGE_PLAYER) {
            return allow;
        }
        let ev = NativeEvent::DamagePlayer {
            victim_eid: info.victim,
            damager_eid: info.attacker,
            direct_eid: info.direct_eid,
            cause: info.cause.to_string(),
            amount: info.amount,
        };
        for o in self.dispatch_all(host, nm::DAMAGE_PLAYER, &ev) {
            if let Some(a) = o.amount {
                info.amount = a;
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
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
        let mut allow = self.inner.as_mut().map_or(true, |g| {
            g.on_entity_damage(host, eid, entity_type, damage_type, damager, direct, amount)
        });
        if !self.any_listens(nm::DAMAGE_ENTITY) {
            return allow;
        }
        let ev = NativeEvent::DamageEntity {
            eid,
            entity_type: entity_type.to_string(),
            cause: damage_type.to_string(),
            damager_eid: damager,
            direct_eid: direct,
            amount: *amount,
        };
        for o in self.dispatch_all(host, nm::DAMAGE_ENTITY, &ev) {
            if let Some(a) = o.amount {
                *amount = a;
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_death_ctx(&mut self, host: &mut dyn HostOps, info: DeathInfo) -> DeathOutcome {
        if !self.any_listens(nm::DEATH_PLAYER) {
            return self
                .inner
                .as_mut()
                .map(|g| g.on_death_ctx(host, info))
                .unwrap_or_default();
        }
        let orig_death_msg = info
            .death_message_component
            .as_ref()
            .map(text_to_json)
            .unwrap_or_default();
        let keep_inv = beichen_world::gamerules::get_bool(
            &host.core().gamerules,
            beichen_world::gamerules::rules::KEEP_INVENTORY,
        );
        let initial_xp = host
            .players()
            .players
            .get(&info.victim)
            .map(|p| {
                let scatter = !keep_inv && p.gamemode != 3;
                if scatter && !p.experience_consumed {
                    (p.xp_level * 7).min(100)
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let ev = NativeEvent::DeathPlayer {
            victim_eid: info.victim,
            killer_eid: info.killer,
            cause: info.cause.to_string(),
            death_message_json: orig_death_msg.clone(),
            drops_b64: info.drops.iter().map(|s| stack_to_b64(Some(s))).collect(),
            dropped_xp: initial_xp,
        };
        let mut outcome = self
            .inner
            .as_mut()
            .map(|g| g.on_death_ctx(host, info))
            .unwrap_or_default();
        let mut custom_msg: Option<String> = None;
        for o in self.dispatch_all(host, nm::DEATH_PLAYER, &ev) {
            if o.suppress_drops {
                outcome.suppress_drops = true;
            }
            if let Some(new_drops) = o.drops_b64 {
                outcome.drops = Some(
                    new_drops
                        .iter()
                        .filter_map(|b| stack_from_b64(b))
                        .collect(),
                );
            }
            if let Some(xp) = o.dropped_xp {
                outcome.dropped_xp = Some(xp.max(0));
            }
            if o.suppress_death_message {
                outcome.suppress_message = true;
                custom_msg = None;
            } else if let Some(msg) = o.death_message_json
                && !msg.is_empty()
                && msg != orig_death_msg
            {
                custom_msg = Some(msg);
            }
        }
        if let Some(msg) = custom_msg {
            outcome.suppress_message = true;
            host.broadcast_system_chat(json_text(&msg));
        }
        outcome
    }

    fn on_mob_death(
        &mut self,
        host: &mut dyn HostOps,
        eid: i32,
        entity_type: &str,
        killer: Option<i32>,
        drops: &mut Vec<ItemStack>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_mob_death(host, eid, entity_type, killer, drops);
        }
        if !self.any_listens(nm::DEATH_MOB) {
            return;
        }
        let ev = NativeEvent::DeathMob {
            eid,
            entity_type: entity_type.to_string(),
            killer_eid: killer,
            drops_b64: drops.iter().map(|s| stack_to_b64(Some(s))).collect(),
        };
        for o in self.dispatch_all(host, nm::DEATH_MOB, &ev) {
            if let Some(new_drops) = o.drops_b64 {
                *drops = new_drops
                    .iter()
                    .filter_map(|b| stack_from_b64(b))
                    .collect();
            }
        }
    }

    fn on_respawn(&mut self, host: &mut dyn HostOps, player: i32) -> RespawnChoice {
        let mut choice = self
            .inner
            .as_mut()
            .map_or(RespawnChoice::Default, |g| g.on_respawn(host, player));
        if !self.any_listens(nm::RESPAWN) {
            return choice;
        }
        let ev = NativeEvent::Respawn { eid: player };
        for o in self.dispatch_all(host, nm::RESPAWN, &ev) {
            if o.respawn_spectator
                && let Some(loc) = o.respawn_location
            {
                choice = RespawnChoice::Spectate(Vec3::new(loc.x, loc.y, loc.z));
            }
        }
        choice
    }

    fn on_move_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_move_allowed(host, player, to));
        if !self.any_listens(nm::MOVE) {
            return allow;
        }
        let ev = NativeEvent::Move {
            eid: player,
            to: Vec3Dto {
                x: to.x,
                y: to.y,
                z: to.z,
            },
        };
        for o in self.dispatch_all(host, nm::MOVE, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_teleport_allowed(&mut self, host: &mut dyn HostOps, player: i32, to: Vec3) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_teleport_allowed(host, player, to));
        if !self.any_listens(nm::TELEPORT) {
            return allow;
        }
        let ev = NativeEvent::Teleport {
            eid: player,
            to: Vec3Dto {
                x: to.x,
                y: to.y,
                z: to.z,
            },
        };
        for o in self.dispatch_all(host, nm::TELEPORT, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_portal(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        portal: beichen_player::PortalKind,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_portal(host, player, portal));
        if !self.any_listens(nm::PORTAL) {
            return allow;
        }
        let ev = NativeEvent::Portal {
            eid: player,
            portal_kind: format!("{portal:?}"),
        };
        for o in self.dispatch_all(host, nm::PORTAL, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_entity_portal(
        &mut self,
        host: &mut dyn HostOps,
        entity: i32,
        portal: beichen_player::PortalKind,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_entity_portal(host, entity, portal));
        if !self.any_listens(nm::ENTITY_PORTAL) {
            return allow;
        }
        let ev = NativeEvent::EntityPortal {
            eid: entity,
            portal_kind: format!("{portal:?}"),
        };
        for o in self.dispatch_all(host, nm::ENTITY_PORTAL, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_dimension_change(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        from: LevelId,
        to: LevelId,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_dimension_change(host, player, from, to);
        }
        let _ = self.dispatch_lazy(host, nm::DIMENSION_CHANGE, |h| {
            NativeEvent::DimensionChange {
                eid: player,
                from_world: level_short_name(h, from),
                to_world: level_short_name(h, to),
            }
        });
    }

    fn on_item_use(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        stack: &ItemStack,
        hand: u8,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_item_use(host, player, stack, hand));
        if !self.any_listens(nm::ITEM_USE) {
            return allow;
        }
        let ev = NativeEvent::ItemUse {
            eid: player,
            stack_b64: stack_to_b64(Some(stack)),
            hand,
        };
        for o in self.dispatch_all(host, nm::ITEM_USE, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_item_consume_stack(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        stack: &ItemStack,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_item_consume_stack(host, player, stack));
        if !self.any_listens(nm::ITEM_CONSUME) {
            return allow;
        }
        let ev = NativeEvent::ItemConsume {
            eid: player,
            stack_b64: stack_to_b64(Some(stack)),
        };
        for o in self.dispatch_all(host, nm::ITEM_CONSUME, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_item_damage(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        item_name: &str,
        amount: i32,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_item_damage(host, player, item_name, amount));
        if !self.any_listens(nm::ITEM_DAMAGE) {
            return allow;
        }
        let ev = NativeEvent::ItemDamage {
            eid: player,
            item_name: item_name.to_string(),
            amount,
        };
        for o in self.dispatch_all(host, nm::ITEM_DAMAGE, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_item_held(&mut self, host: &mut dyn HostOps, player: i32, slot: i32) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_item_held(host, player, slot));
        if !self.any_listens(nm::ITEM_HELD) {
            return allow;
        }
        let from_slot = host
            .players()
            .players
            .get(&player)
            .map(|p| p.inventory.selected)
            .unwrap_or(0);
        let ev = NativeEvent::ItemHeld {
            eid: player,
            from_slot,
            to_slot: slot,
        };
        for o in self.dispatch_all(host, nm::ITEM_HELD, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_drop_item(&mut self, host: &mut dyn HostOps, player: i32) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_drop_item(host, player));
        if !self.any_listens(nm::DROP_ITEM) {
            return allow;
        }
        let ev = NativeEvent::DropItem { eid: player };
        for o in self.dispatch_all(host, nm::DROP_ITEM, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_pickup_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        item: i32,
        stack: &mut ItemStack,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_pickup_item(host, player, item, stack));
        if !self.any_listens(nm::PICKUP_ITEM) {
            return allow;
        }
        let ev = NativeEvent::PickupItem {
            eid: player,
            item_eid: item,
            stack_b64: stack_to_b64(Some(stack)),
        };
        for o in self.dispatch_all(host, nm::PICKUP_ITEM, &ev) {
            if let Some(b64) = o.stack_b64
                && let Some(st) = stack_from_b64(&b64)
            {
                *stack = st;
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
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
        let mut allow = self.inner.as_mut().map_or(true, |g| {
            g.on_inventory_click_ctx(
                host,
                player,
                slot,
                player_inventory,
                input,
                button,
                current,
                cursor,
            )
        });
        if !self.any_listens(nm::INVENTORY_CLICK) {
            return allow;
        }
        let ev = NativeEvent::InventoryClick {
            eid: player,
            slot,
            player_inventory,
            input,
            button,
            current_b64: stack_to_b64(current.as_ref()),
            cursor_b64: stack_to_b64(cursor.as_ref()),
        };
        for o in self.dispatch_all(host, nm::INVENTORY_CLICK, &ev) {
            if let Some(c) = o.current_b64 {
                *current = stack_from_b64(&c);
            }
            if let Some(c) = o.cursor_b64 {
                *cursor = stack_from_b64(&c);
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_inventory_drag(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        menu_kind: &beichen_menu::MenuKind,
        old_cursor: Option<&ItemStack>,
        new_items: &[(i32, ItemStack)],
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_inventory_drag(host, player, menu_kind, old_cursor, new_items));
        if !self.any_listens(nm::INVENTORY_DRAG) {
            return allow;
        }
        let ev = NativeEvent::InventoryDrag {
            eid: player,
            old_cursor_b64: stack_to_b64(old_cursor),
            new_items: new_items
                .iter()
                .map(|(s, st)| (*s, stack_to_b64(Some(st))))
                .collect(),
        };
        for o in self.dispatch_all(host, nm::INVENTORY_DRAG, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_gui_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        slot: i32,
        input: i32,
        button: i32,
    ) -> GuiClick {
        let is_native_gui = host
            .players()
            .players
            .get(&player)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| host.plugin_guis().get(player, m.id))
            .is_some_and(|og| og.plugin.starts_with("native:"));
        if is_native_gui {
            let ev = NativeEvent::GuiClick {
                eid: player,
                slot,
                input,
                button,
            };
            let mut verdict = GuiClick::Allow;
            for o in self.dispatch_all(host, nm::GUI_CLICK, &ev) {
                if o.cancelled {
                    verdict = GuiClick::Cancel;
                }
            }
            return verdict;
        }
        self.inner
            .as_mut()
            .map_or(GuiClick::Allow, |g| g.on_gui_click(host, player, slot, input, button))
    }

    fn on_menu_close_owned(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        menu: &beichen_menu::Menu,
        owner: Option<beichen_state::gui::OpenGui>,
    ) {
        let is_native = owner
            .as_ref()
            .is_some_and(|og| og.plugin.starts_with("native:"));
        if is_native || (self.combined_native_mask() & nm::MENU_CLOSE) != 0 {
            let ev = NativeEvent::MenuClose { eid: player };
            let _ = self.dispatch_all(host, nm::MENU_CLOSE, &ev);
        }
        if !is_native
            && let Some(inner) = self.inner.as_mut()
        {
            inner.on_menu_close_owned(host, player, menu, owner);
        }
    }

    fn on_craft_item(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        result: &mut ItemStack,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_craft_item(host, player, result));
        if !self.any_listens(nm::CRAFT_ITEM) {
            return allow;
        }
        let ev = NativeEvent::CraftItem {
            eid: player,
            result_b64: stack_to_b64(Some(result)),
        };
        for o in self.dispatch_all(host, nm::CRAFT_ITEM, &ev) {
            if let Some(b64) = o.stack_b64
                && let Some(st) = stack_from_b64(&b64)
            {
                *result = st;
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_prepare_item_craft(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        matrix: &[ItemStack],
        result: &mut Option<ItemStack>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_prepare_item_craft(host, player, matrix, result);
        }
        if !self.any_listens(nm::PREPARE_CRAFT) {
            return;
        }
        let ev = NativeEvent::PrepareItemCraft {
            eid: player,
            matrix_b64: matrix.iter().map(|s| stack_to_b64(Some(s))).collect(),
            result_b64: stack_to_b64(result.as_ref()),
        };
        for o in self.dispatch_all(host, nm::PREPARE_CRAFT, &ev) {
            if o.clear_result {
                *result = None;
            } else if let Some(b64) = o.stack_b64 {
                *result = stack_from_b64(&b64);
            }
        }
    }

    fn on_prepare_anvil(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        result: &mut Option<ItemStack>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_prepare_anvil(host, player, result);
        }
        if !self.any_listens(nm::PREPARE_ANVIL) {
            return;
        }
        let rename_text = host
            .players()
            .players
            .get(&player)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| m.anvil_name.clone());
        let ev = NativeEvent::PrepareAnvil {
            eid: player,
            result_b64: stack_to_b64(result.as_ref()),
            rename_text,
        };
        let mut cost_override: Option<i32> = None;
        for o in self.dispatch_all(host, nm::PREPARE_ANVIL, &ev) {
            if o.clear_result {
                *result = None;
            } else if let Some(b64) = o.stack_b64 {
                *result = stack_from_b64(&b64);
            }
            if let Some(cost) = o.anvil_cost {
                cost_override = Some(cost.max(0));
            }
        }
        if let Some(cost) = cost_override
            && let Some(m) = host
                .players_mut()
                .players
                .get_mut(&player)
                .and_then(|p| p.open_menu.as_mut())
            && matches!(m.kind, beichen_menu::MenuKind::Anvil { .. })
            && !m.data.is_empty()
        {
            m.data[0] = cost;
        }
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
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_enchant_item(host, player, table, cost, button, enchants));
        if !self.any_listens(nm::ENCHANT_ITEM) {
            return allow;
        }
        let ev = NativeEvent::EnchantItem {
            eid: player,
            table: BlockPosDto {
                x: table.x,
                y: table.y,
                z: table.z,
            },
            cost,
            button,
            enchants: enchants
                .iter()
                .map(|e| EnchantOfferDto {
                    id: e.id,
                    name: e.name.clone(),
                    level: e.level,
                })
                .collect(),
        };
        for o in self.dispatch_all(host, nm::ENCHANT_ITEM, &ev) {
            if let Some(list) = o.enchants {
                *enchants = list
                    .into_iter()
                    .map(|e| EnchantOffer {
                        id: e.id,
                        name: e.name,
                        level: e.level,
                    })
                    .collect();
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_food_level_change(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        level: &mut i32,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_food_level_change(host, player, level));
        if !self.any_listens(nm::FOOD_LEVEL_CHANGE) {
            return allow;
        }
        let ev = NativeEvent::FoodLevelChange {
            eid: player,
            level: *level,
        };
        for o in self.dispatch_all(host, nm::FOOD_LEVEL_CHANGE, &ev) {
            if let Some(l) = o.food_level {
                *level = l;
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_regain_health(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_regain_health(host, player, amount));
        if !self.any_listens(nm::REGAIN_HEALTH) {
            return allow;
        }
        let ev = NativeEvent::RegainHealth {
            eid: player,
            amount,
        };
        for o in self.dispatch_all(host, nm::REGAIN_HEALTH, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_potion_effect(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        action: PotionEffectAction,
        effect: Option<&mut MobEffectInstance>,
    ) -> bool {
        let mut effect = effect;
        let mut allow = self.inner.as_mut().map_or(true, |g| {
            g.on_potion_effect(host, player, action, effect.as_deref_mut())
        });
        if !self.any_listens(nm::POTION_EFFECT) {
            return allow;
        }
        let dto = effect.as_ref().map(|e| PotionEffectDto {
            effect: MobEffect::from_id(e.effect)
                .map(|m| format!("minecraft:{}", m.name))
                .unwrap_or_default(),
            amplifier: e.amplifier,
            duration_ticks: e.duration,
            ambient: e.ambient,
            show_particles: e.visible,
            show_icon: e.show_icon,
        });
        let ev = NativeEvent::PotionEffect {
            eid: player,
            action: format!("{action:?}"),
            effect: dto,
        };
        for o in self.dispatch_all(host, nm::POTION_EFFECT, &ev) {
            if let Some(eff) = effect.as_deref_mut() {
                if let Some(d) = o.potion_duration {
                    eff.duration = d;
                }
                if let Some(a) = o.potion_amplifier {
                    eff.amplifier = a.max(0);
                }
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_potion_splash(
        &mut self,
        host: &mut dyn HostOps,
        thrower: Option<i32>,
        pos: Vec3,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_potion_splash(host, thrower, pos));
        if !self.any_listens(nm::POTION_SPLASH) {
            return allow;
        }
        let ev = NativeEvent::PotionSplash {
            thrower_eid: thrower,
            pos: Vec3Dto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
        };
        for o in self.dispatch_all(host, nm::POTION_SPLASH, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_explode(
        &mut self,
        host: &mut dyn HostOps,
        center: Vec3,
        source: Option<i32>,
        blocks: &mut Vec<BlockPos>,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_explode(host, center, source, blocks));
        if !self.any_listens(nm::EXPLODE) {
            return allow;
        }
        let ev = NativeEvent::Explode {
            world: "world".to_string(),
            center: Vec3Dto {
                x: center.x,
                y: center.y,
                z: center.z,
            },
            source_eid: source,
            blocks: blocks
                .iter()
                .map(|b| BlockPosDto {
                    x: b.x,
                    y: b.y,
                    z: b.z,
                })
                .collect(),
        };
        for o in self.dispatch_all(host, nm::EXPLODE, &ev) {
            if let Some(bs) = o.blocks {
                *blocks = bs.into_iter().map(|b| BlockPos::new(b.x, b.y, b.z)).collect();
            }
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_explosion_prime(
        &mut self,
        host: &mut dyn HostOps,
        fireball: i32,
        radius: f32,
        fire: bool,
    ) -> Option<(f32, bool)> {
        let (mut r, mut f) = self
            .inner
            .as_mut()
            .map_or(Some((radius, fire)), |g| g.on_explosion_prime(host, fireball, radius, fire))?;
        if !self.any_listens(nm::EXPLOSION_PRIME) {
            return Some((r, f));
        }
        let ev = NativeEvent::ExplosionPrime {
            eid: fireball,
            radius: r,
            fire: f,
        };
        for o in self.dispatch_all(host, nm::EXPLOSION_PRIME, &ev) {
            if o.cancelled {
                return None;
            }
            if let Some(nr) = o.explosion_radius {
                r = nr;
            }
            if let Some(nf) = o.explosion_fire {
                f = nf;
            }
        }
        Some((r, f))
    }

    fn on_projectile_launch(
        &mut self,
        host: &mut dyn HostOps,
        projectile: i32,
        shooter: i32,
        kind: &str,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_projectile_launch(host, projectile, shooter, kind);
        }
        let _ = self.dispatch_lazy(host, nm::PROJECTILE_LAUNCH, |_| {
            NativeEvent::ProjectileLaunch {
                projectile_eid: projectile,
                shooter_eid: shooter,
                kind: kind.to_string(),
            }
        });
    }

    fn on_projectile_impact(
        &mut self,
        host: &mut dyn HostOps,
        projectile: i32,
        shooter: Option<i32>,
        hit_entity: Option<i32>,
        hit_block: Option<BlockPos>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_projectile_impact(host, projectile, shooter, hit_entity, hit_block);
        }
        let _ = self.dispatch_lazy(host, nm::PROJECTILE_IMPACT, |_| {
            NativeEvent::ProjectileImpact {
                projectile_eid: projectile,
                shooter_eid: shooter,
                hit_entity,
                hit_block: hit_block.map(|b| BlockPosDto {
                    x: b.x,
                    y: b.y,
                    z: b.z,
                }),
            }
        });
    }

    fn on_creature_spawn(
        &mut self,
        host: &mut dyn HostOps,
        level: LevelId,
        mob: &str,
        pos: Vec3,
        reason: &str,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_creature_spawn(host, level, mob, pos, reason));
        if !self.any_listens(nm::CREATURE_SPAWN) {
            return allow;
        }
        let ev = NativeEvent::CreatureSpawn {
            world: level_short_name(host, level),
            mob: mob.to_string(),
            pos: Vec3Dto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            reason: reason.to_string(),
        };
        for o in self.dispatch_all(host, nm::CREATURE_SPAWN, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_entity_remove(
        &mut self,
        host: &mut dyn HostOps,
        entity: i32,
        cause: beichen_player::entity::store::RemovalCause,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_entity_remove(host, entity, cause);
        }
        let _ = self.dispatch_lazy(host, nm::ENTITY_REMOVE, |_| NativeEvent::EntityRemove {
            eid: entity,
            cause: format!("{cause:?}"),
        });
    }

    fn on_entity_interact(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        entity_id: i32,
        hand: u8,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_entity_interact(host, player, entity_id, hand));
        if !self.any_listens(nm::ENTITY_INTERACT) {
            return allow;
        }
        let ev = NativeEvent::EntityInteract {
            eid: player,
            target_eid: entity_id,
            hand,
        };
        for o in self.dispatch_all(host, nm::ENTITY_INTERACT, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_entity_action(&mut self, host: &mut dyn HostOps, action: EntityAction<'_>) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_entity_action(host, action))
    }

    fn on_villager_interact(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        villager: i32,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_villager_interact(host, player, villager));
        if !self.any_listens(nm::VILLAGER_INTERACT) {
            return allow;
        }
        let ev = NativeEvent::VillagerInteract {
            eid: player,
            villager_eid: villager,
        };
        for o in self.dispatch_all(host, nm::VILLAGER_INTERACT, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_villager_acquire_trade(
        &mut self,
        host: &mut dyn HostOps,
        villager: i32,
        info: AcquireTradeInfo<'_>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_villager_acquire_trade(host, villager, info);
        }
    }

    fn on_trade(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_trade(host, player);
        }
        let _ = self.dispatch_lazy(host, nm::TRADE, |_| NativeEvent::Trade { eid: player });
    }

    fn on_leaves_decay(&mut self, info: LeavesDecayInfo<'_>) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_leaves_decay(info);
        }
    }

    fn on_item_spawn(
        &mut self,
        host: &mut dyn HostOps,
        level: LevelId,
        pos: Vec3,
        stack: &mut ItemStack,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_item_spawn(host, level, pos, stack);
        }
        if !self.any_listens(nm::ITEM_SPAWN) {
            return;
        }
        let ev = NativeEvent::ItemSpawn {
            world: level_short_name(host, level),
            pos: Vec3Dto {
                x: pos.x,
                y: pos.y,
                z: pos.z,
            },
            stack_b64: stack_to_b64(Some(stack)),
        };
        for o in self.dispatch_all(host, nm::ITEM_SPAWN, &ev) {
            if let Some(b64) = o.stack_b64
                && let Some(st) = stack_from_b64(&b64)
            {
                *stack = st;
            }
        }
    }

    fn on_advancement(&mut self, host: &mut dyn HostOps, player: i32, advancement: &str) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_advancement(host, player, advancement);
        }
        let _ = self.dispatch_lazy(host, nm::ADVANCEMENT, |_| NativeEvent::Advancement {
            eid: player,
            advancement: advancement.to_string(),
        });
    }

    fn on_resource_pack_status(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        id: uuid::Uuid,
        action: i32,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_resource_pack_status(host, player, id, action);
        }
        let _ = self.dispatch_lazy(host, nm::RESOURCE_PACK_STATUS, |_| {
            NativeEvent::ResourcePackStatus {
                eid: player,
                pack_id: id.to_string(),
                action,
            }
        });
    }

    fn on_plugin_message(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        channel: &str,
        data: &[u8],
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_plugin_message(host, player, channel, data);
        }
        let _ = self.dispatch_lazy(host, nm::PLUGIN_MESSAGE, |_| NativeEvent::PluginMessage {
            eid: player,
            channel: channel.to_string(),
            data_b64: B64.encode(data),
        });
    }

    fn on_custom_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        id: &str,
        payload: Option<&mc_nbt::Compound>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_custom_click(host, player, id, payload);
        }
        let _ = self.dispatch_lazy(host, nm::CUSTOM_CLICK, |_| {
            let payload_nbt_b64 = payload.map(|c| {
                let mut buf = Vec::new();
                let _ = mc_nbt::write_network(&mc_nbt::Tag::Compound(c.clone()), &mut buf);
                B64.encode(&buf)
            });
            NativeEvent::CustomClick {
                eid: player,
                id: id.to_string(),
                payload_nbt_b64,
            }
        });
    }

    fn on_spectate_start(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_spectate_start(host, player, target));
        if !self.any_listens(nm::SPECTATE_START) {
            return allow;
        }
        let ev = NativeEvent::SpectateStart {
            eid: player,
            target_eid: target,
        };
        for o in self.dispatch_all(host, nm::SPECTATE_START, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_fish(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        state: &str,
        caught: &mut Option<ItemStack>,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_fish(host, player, state, caught));
        if !self.any_listens(nm::FISH) {
            return allow;
        }
        let ev = NativeEvent::Fish {
            eid: player,
            state: state.to_string(),
            caught_b64: caught.as_ref().map(|s| stack_to_b64(Some(s))),
        };
        for o in self.dispatch_all(host, nm::FISH, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_weather_change(
        &mut self,
        host: &mut dyn HostOps,
        world: &str,
        thunder: bool,
        to: bool,
    ) -> bool {
        let mut allow = self
            .inner
            .as_mut()
            .map_or(true, |g| g.on_weather_change(host, world, thunder, to));
        if !self.any_listens(nm::WEATHER_CHANGE) {
            return allow;
        }
        let ev = NativeEvent::WeatherChange {
            world: world.to_string(),
            thunder,
            to,
        };
        for o in self.dispatch_all(host, nm::WEATHER_CHANGE, &ev) {
            if o.cancelled {
                allow = false;
            }
        }
        allow
    }

    fn on_world_load(&mut self, host: &mut dyn HostOps, world: &str) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_world_load(host, world);
        }
        let _ = self.dispatch_lazy(host, nm::WORLD_LOAD, |_| NativeEvent::WorldLoad {
            world: world.to_string(),
        });
    }

    fn on_sneak(&mut self, host: &mut dyn HostOps, player: i32, sneaking: bool) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_sneak(host, player, sneaking);
        }
        let _ = self.dispatch_lazy(host, nm::SNEAK, |_| NativeEvent::Sneak {
            eid: player,
            sneaking,
        });
    }

    fn on_swing(&mut self, host: &mut dyn HostOps, player: i32, stack: &ItemStack) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_swing(host, player, stack);
        }
        let _ = self.dispatch_lazy(host, nm::SWING, |_| NativeEvent::Swing {
            eid: player,
            stack_b64: stack_to_b64(Some(stack)),
        });
    }

    fn on_hotbar_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_hotbar_packet(host, player);
        }
        let _ = self.dispatch_lazy(host, nm::COMBAT_PACKETS, |_| {
            NativeEvent::HotbarPacket { eid: player }
        });
    }

    fn on_client_tick_end(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_client_tick_end(host, player);
        }
        let _ = self.dispatch_lazy(host, nm::COMBAT_PACKETS, |_| {
            NativeEvent::ClientTickEnd { eid: player }
        });
    }

    fn on_attack_packet(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_attack_packet(host, player);
        }
        let _ = self.dispatch_lazy(host, nm::COMBAT_PACKETS, |_| {
            NativeEvent::AttackPacket { eid: player }
        });
    }

    fn on_shield_disarm(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_shield_disarm(host, attacker, victim);
        }
        let _ = self.dispatch_lazy(host, nm::SHIELD_DISARM, |_| NativeEvent::ShieldDisarm {
            attacker_eid: attacker,
            victim_eid: victim,
        });
    }

    fn on_loot_with_host(&mut self, host: &mut dyn HostOps, info: &mut LootInfo<'_>) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_loot_with_host(host, info);
        }
        if !self.any_listens(nm::LOOT_GENERATE) {
            return;
        }
        let ev = NativeEvent::LootGenerate {
            table: info.table.to_string(),
            killer_eid: info.killer,
            drops_b64: info.drops.iter().map(|s| stack_to_b64(Some(s))).collect(),
        };
        for o in self.dispatch_all(host, nm::LOOT_GENERATE, &ev) {
            if o.cancelled || o.suppress_drops {
                info.drops.clear();
            } else if let Some(new_drops) = o.drops_b64 {
                *info.drops = new_drops
                    .iter()
                    .filter_map(|b| stack_from_b64(b))
                    .collect();
            }
        }
    }

    // ---- Transparent forwarding for all remaining GameHooks methods ----

    fn on_death(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_death(host, player);
        }
    }

    fn on_damage(&mut self, host: &mut dyn HostOps, player: i32, amount: f32) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_damage(host, player, amount))
    }

    fn on_block_interact(&mut self, host: &mut dyn HostOps, player: i32, pos: BlockPos) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_block_interact(host, player, pos))
    }

    fn on_block_left_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        pos: BlockPos,
        face: u8,
    ) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_block_left_click(host, player, pos, face))
    }

    fn on_region_job_finished(
        &mut self,
        host: &mut dyn HostOps,
        job: &beichen_state::region_jobs::JobReport,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_region_job_finished(host, job);
        }
    }

    fn on_attack(&mut self, host: &mut dyn HostOps, player: i32, target: i32) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_attack(host, player, target))
    }

    fn on_melee_hit(
        &mut self,
        host: &mut dyn HostOps,
        attacker: i32,
        target: i32,
        critical: bool,
        final_damage: f32,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_melee_hit(host, attacker, target, critical, final_damage);
        }
    }

    fn on_command_suggest(&self, command: &str) -> Option<Vec<String>> {
        self.inner
            .as_ref()
            .and_then(|g| g.on_command_suggest(command))
    }

    fn duel_respawn_hook(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.duel_respawn_hook(host, player);
        }
    }

    fn on_item_consume(&mut self, host: &mut dyn HostOps, player: i32, item_name: &str) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_item_consume(host, player, item_name))
    }

    fn on_teleport_denied(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_teleport_denied(host, player);
        }
    }

    fn on_projectile_hit(&mut self, host: &mut dyn HostOps, shooter: i32, victim: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_projectile_hit(host, shooter, victim);
        }
    }

    fn on_projectile_hit_block(
        &mut self,
        host: &mut dyn HostOps,
        shooter: Option<i32>,
        pos: BlockPos,
        item_name: &str,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_projectile_hit_block(host, shooter, pos, item_name);
        }
    }

    fn on_pickup_arrow(&mut self, host: &mut dyn HostOps, player: i32, arrow: i32) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_pickup_arrow(host, player, arrow))
    }

    fn on_fireball_hit(&mut self, host: &mut dyn HostOps, fireball: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_fireball_hit(host, fireball);
        }
    }

    fn on_container_open(
        &mut self,
        host: &mut dyn HostOps,
        opener: i32,
        level: LevelId,
        pos: BlockPos,
        container: &str,
        viewers: &mut Vec<i32>,
        silent: &mut bool,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_container_open(host, opener, level, pos, container, viewers, silent);
        }
    }

    fn on_inventory_changed(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_inventory_changed(host, player, changes);
        }
        if !changes.is_empty() && self.any_listens(nm::INVENTORY_CHANGED) {
            let ev = NativeEvent::InventoryChanged {
                eid: player,
                changes: changes
                    .iter()
                    .map(|(slot, _old, new)| (*slot as u16, stack_to_b64(new.0.as_ref())))
                    .collect(),
            };
            let _ = self.dispatch_all(host, nm::INVENTORY_CHANGED, &ev);
        }
    }

    fn on_ender_chest_changed(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        changes: &[(usize, mc_protocol::item::Slot, mc_protocol::item::Slot)],
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_ender_chest_changed(host, player, changes);
        }
    }

    fn on_gui_click_applied(&mut self, host: &mut dyn HostOps, player: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_gui_click_applied(host, player);
        }
    }

    fn on_slot_change(&mut self, host: &mut dyn HostOps, player: i32, from: i32, to: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_slot_change(host, player, from, to);
        }
    }

    fn on_pvp_hit(&mut self, host: &mut dyn HostOps, attacker: i32, victim: i32) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_pvp_hit(host, attacker, victim);
        }
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        self.inner.as_mut().and_then(|g| g.as_any_mut())
    }

    fn on_loot(&mut self, info: LootInfo<'_>) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_loot(info);
        }
    }

    fn on_entity_death(&mut self, host: &mut dyn HostOps, eid: i32, kind: &str) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_entity_death(host, eid, kind))
    }

    fn on_inventory_click(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        current: Option<&ItemStack>,
        cursor: Option<&ItemStack>,
    ) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_inventory_click(host, player, current, cursor))
    }

    fn on_inventory_click_stacks(
        &mut self,
        host: &mut dyn HostOps,
        player: i32,
        current: &mut Option<ItemStack>,
        cursor: &mut Option<ItemStack>,
    ) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_inventory_click_stacks(host, player, current, cursor);
        }
    }

    fn on_menu_close(&mut self, host: &mut dyn HostOps, player: i32, menu: &beichen_menu::Menu) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_menu_close(host, player, menu);
        }
    }

    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.portal_create_allowed(pos, reason))
    }

    fn portal_create_allowed_in(&mut self, level: LevelId, pos: BlockPos, reason: &str) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.portal_create_allowed_in(level, pos, reason))
    }

    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &ItemStack) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.hopper_pickup_allowed(pos, stack))
    }

    fn on_hopper_pickup_with_host(
        &mut self,
        host: &mut dyn HostOps,
        pos: BlockPos,
        stack: &ItemStack,
    ) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.on_hopper_pickup_with_host(host, pos, stack))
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
        self.inner.as_mut().map_or(true, |g| {
            g.block_piston_allowed(
                world_key,
                piston,
                direction,
                extending,
                moved_from,
                moved_to,
                destroyed,
            )
        })
    }

    fn block_from_to_allowed(
        &mut self,
        world_key: &str,
        from: BlockPos,
        to: BlockPos,
        fluid: &str,
    ) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.block_from_to_allowed(world_key, from, to, fluid))
    }

    fn block_spread_allowed(
        &mut self,
        world_key: &str,
        source: BlockPos,
        target: BlockPos,
        block: &str,
    ) -> bool {
        self.inner
            .as_mut()
            .map_or(true, |g| g.block_spread_allowed(world_key, source, target, block))
    }

    fn advancement_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        self.inner.as_ref().and_then(|g| g.advancement_name(host, player))
    }

    fn chat_name(&self, host: &dyn HostOps, player: i32) -> Option<mc_protocol::text::Text> {
        self.inner.as_ref().and_then(|g| g.chat_name(host, player))
    }

    fn reset_longest_host_call(&mut self) {
        if let Some(inner) = self.inner.as_mut() {
            inner.reset_longest_host_call();
        }
    }

    fn longest_host_call(&self) -> Option<(u64, &'static str)> {
        self.inner.as_ref().and_then(|g| g.longest_host_call())
    }

    fn profiler_plugin_files(&self) -> Vec<(String, std::path::PathBuf)> {
        let mut out = self
            .inner
            .as_ref()
            .map(|g| g.profiler_plugin_files())
            .unwrap_or_default();
        for a in &self.addons {
            out.push((format!("native:{}", a.name), a.path.clone()));
        }
        out
    }

    fn set_plugin_profiling(&mut self, on: bool) {
        if let Some(inner) = self.inner.as_mut() {
            inner.set_plugin_profiling(on);
        }
    }

    fn take_plugin_stats(&mut self) -> Vec<PluginProfileStats> {
        self.inner
            .as_mut()
            .map(|g| g.take_plugin_stats())
            .unwrap_or_default()
    }

    fn peek_plugin_stats(&self) -> Vec<PluginProfileStats> {
        self.inner
            .as_ref()
            .map(|g| g.peek_plugin_stats())
            .unwrap_or_default()
    }

    fn supports_tick_batch(&self) -> bool {
        self.inner.as_ref().is_some_and(|g| g.supports_tick_batch())
    }

    fn has_unbatched_move_handler(&self) -> bool {
        (self.combined_native_mask() & nm::MOVE) != 0
            || self
                .inner
                .as_ref()
                .is_some_and(|g| g.has_unbatched_move_handler())
    }

    fn has_unbatched_client_tick_end_handler(&self) -> bool {
        (self.combined_native_mask() & nm::COMBAT_PACKETS) != 0
            || self
                .inner
                .as_ref()
                .is_some_and(|g| g.has_unbatched_client_tick_end_handler())
    }

    fn on_tick_batch(
        &mut self,
        host: &mut dyn HostOps,
        moves: &[(i32, Vec3, Vec3)],
        tick_ends: &[i32],
    ) -> Vec<bool> {
        self.inner
            .as_mut()
            .map(|g| g.on_tick_batch(host, moves, tick_ends))
            .unwrap_or_else(|| vec![true; moves.len()])
    }

    fn plugin_admin(
        &mut self,
        host: &mut dyn HostOps,
        op: PluginAdminOp,
    ) -> Result<String, String> {
        let mut base = match self.inner.as_mut() {
            Some(g) => g.plugin_admin(host, op.clone()),
            None => Ok(String::new()),
        };
        if matches!(op, PluginAdminOp::List) && !self.addons.is_empty() {
            let names: Vec<String> = self
                .addons
                .iter()
                .map(|a| format!("{} ({})", a.name, if a.enabled { "enabled" } else { "disabled" }))
                .collect();
            let line = format!("Native addons ({}): {}", names.len(), names.join(", "));
            base = match base {
                Ok(s) if s.is_empty() => Ok(line),
                Ok(s) => Ok(format!("{s}\n{line}")),
                Err(_) => Ok(line),
            };
        }
        base
    }

    fn loaded_plugin_versions(&self) -> Vec<(String, String)> {
        self.inner
            .as_ref()
            .map(|g| g.loaded_plugin_versions())
            .unwrap_or_default()
    }

    fn on_hot_save(&mut self, host: &mut dyn HostOps) -> Vec<(String, Vec<u8>)> {
        self.inner
            .as_mut()
            .map_or_else(Vec::new, |g| g.on_hot_save(host))
    }

    fn on_hot_restore(&mut self, host: &mut dyn HostOps, states: &[(String, Vec<u8>)]) {
        if let Some(inner) = self.inner.as_mut() {
            inner.on_hot_restore(host, states);
        }
    }

    fn on_enchant_offers(
        &mut self,
        host: &mut dyn HostOps,
        offers: &[EnchantPreviewOffer],
    ) -> Vec<bool> {
        self.inner
            .as_mut()
            .map_or_else(|| vec![true; offers.len()], |g| g.on_enchant_offers(host, offers))
    }

    fn on_lunge_cooldown(&mut self, host: &mut dyn HostOps, player: i32, level: i32) -> i32 {
        self.inner
            .as_mut()
            .map_or(0, |g| g.on_lunge_cooldown(host, player, level))
    }

    fn tick_host_agg(&self) -> (u64, u64) {
        self.inner.as_ref().map_or((0, 0), |g| g.tick_host_agg())
    }
}

#[allow(dead_code)]
fn _keep_json_text_used() {
    let _ = json_text;
}
