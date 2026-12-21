//! [`beichen_state::hooks::HostOps`] implementation for [`Server`].
//!
//! Bridges `beichen-state` domains and `beichen-server` gameplay / command /
//! replay / AI helpers behind the object-safe `HostOps` trait so
//! `beichen-plugin-bridge` and `GameHooks` implementations never depend on
//! `beichen-server`, `beichen-commands`, or `mc-ai`.

use std::any::Any;

use beichen_player::entity::store::{EntData, RemovalCause};
use beichen_player::PermSnapshot;
use beichen_state::domains::{DbSlot, EffectQueue, PlayerSet, ServerCore, WorldSet};
use beichen_state::gui::GuiState;
use beichen_state::hooks::{
    EventMask, GameHooks, GameSlot, HostOps, MenuSyncOp, ParticleReq, PassengerOp, PluginArgKind,
    PluginCommandPermRule, PluginCommandSpec, PluginManifestArg, PluginManifestSub, ReplayOp,
};
use beichen_state::level::LevelId;
use beichen_state::permissions::PermissionCache;
use beichen_state::profile::Profile;
use beichen_state::region_jobs::RegionJobs;
use beichen_state::schematic_baker::SchematicBaker;
use beichen_world::stats::StatCategory;
use bytes::Bytes;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::item::ItemStack;
use mc_protocol::text::Text;
use mc_rules::effects::MobEffectInstance;
use mc_rules::explosion::BlockInteraction;
use uuid::Uuid;

use crate::command::{ArgumentKind, Dispatcher, NodeKind, PluginCommandPermission};
use crate::server::Server;

impl HostOps for Server {
    #[inline]
    fn refresh_player_info(&mut self, uuid: Uuid) {
        // Inherent `Server::refresh_player_info` (same crate) wins over
        // this trait method in resolution.
        self.refresh_player_info(uuid);
    }

    #[inline]
    fn refresh_skin_masked_for_viewer(&mut self, viewer_uuid: Uuid) {
        self.refresh_skin_masked_for_viewer(viewer_uuid);
    }

    #[inline]
    fn core(&self) -> &ServerCore {
        &self.0.core
    }

    #[inline]
    fn core_mut(&mut self) -> &mut ServerCore {
        &mut self.0.core
    }

    #[inline]
    fn worlds(&self) -> &WorldSet {
        &self.0.worlds
    }

    #[inline]
    fn worlds_mut(&mut self) -> &mut WorldSet {
        &mut self.0.worlds
    }

    #[inline]
    fn players(&self) -> &PlayerSet {
        &self.0.players
    }

    #[inline]
    fn players_mut(&mut self) -> &mut PlayerSet {
        self.0.players_mut()
    }

    #[inline]
    fn effects(&self) -> &EffectQueue {
        &self.0.effects
    }

    #[inline]
    fn effects_mut(&mut self) -> &mut EffectQueue {
        &mut self.0.effects
    }

    #[inline]
    fn state_split_mut(&mut self) -> (&mut ServerCore, &mut WorldSet, &mut PlayerSet, &mut EffectQueue) {
        self.0.state_split_mut()
    }

    // ---- Service-slot accessors ----

    #[inline]
    fn db_slot(&self) -> &DbSlot {
        &self.0.services.db
    }

    #[inline]
    fn plugin_guis(&self) -> &GuiState {
        &self.0.services.plugin_guis
    }

    #[inline]
    fn plugin_guis_mut(&mut self) -> &mut GuiState {
        &mut self.0.services.plugin_guis
    }

    #[inline]
    fn region_jobs(&self) -> &RegionJobs {
        &self.0.services.region_jobs
    }

    #[inline]
    fn region_jobs_mut(&mut self) -> &mut RegionJobs {
        &mut self.0.services.region_jobs
    }

    fn submit_region_job(&mut self, job: beichen_state::region_jobs::Job, chunks: &[ChunkPos]) -> u64 {
        crate::region_jobs::submit(self, job, chunks)
    }

    fn cancel_region_job(&mut self, id: u64) -> bool {
        crate::region_jobs::cancel(self, id)
    }

    #[inline]
    fn schematic_baker_mut(&mut self) -> &mut SchematicBaker {
        &mut self.0.services.schematic_baker
    }

    #[inline]
    fn tick_profile_mut(&mut self) -> &mut Profile {
        &mut self.0.services.tick_profile
    }

    #[inline]
    fn tier2(&self) -> &beichen_state::tier2::Tier2Pool {
        &self.0.services.tier2
    }

    #[inline]
    fn take_game_slot(&mut self) -> GameSlot {
        self.0.services.game.take()
    }

    #[inline]
    fn swap_game_slot(&mut self, slot: GameSlot) -> GameSlot {
        std::mem::replace(&mut self.0.services.game, slot)
    }

    #[inline]
    fn take_plugin_prewarm(&mut self) -> Option<beichen_state::hooks::PluginPrewarmHandle> {
        self.0.services.plugin_prewarm.take()
    }

    #[inline]
    fn set_plugin_commands(&mut self, cmds: Vec<String>) {
        self.0.services.plugin_commands = cmds;
    }

    #[inline]
    fn add_plugin_command(&mut self, cmd: String) {
        if !self.0.services.plugin_commands.iter().any(|c| c.eq_ignore_ascii_case(&cmd)) {
            self.0.services.plugin_commands.push(cmd);
        }
    }

    #[inline]
    fn set_listen_mask(&mut self, mask: EventMask) {
        Server::set_listen_mask(self, mask);
    }

    #[inline]
    fn set_native_listen_mask(&mut self, mask: EventMask) {
        Server::set_native_listen_mask(self, mask);
    }

    #[inline]
    fn set_native_portal_handler_version(&mut self, version: u64) {
        Server::set_native_portal_handler_version(self, version);
    }

    #[inline]
    fn set_game_hooks(&mut self, game: Box<dyn GameHooks>) {
        Server::set_game_hooks(self, game);
    }

    // ---- Commands & permissions ----

    fn run_command(&mut self, sender: Option<i32>, line: &str) -> String {
        let (source_name, op_level) = match sender.and_then(|eid| self.0.players.players.get(&eid)) {
            Some(p) => (p.identity.name.clone(), p.op_level),
            None => ("Server".to_string(), 4),
        };
        Server::run_command(self, sender, &source_name, line, op_level)
    }

    fn run_command_as(&mut self, sender: Option<i32>, source_name: &str, line: &str, op_level: u8) -> String {
        Server::run_command(self, sender, source_name, line, op_level)
    }

    fn request_stop(&mut self) {
        Server::request_stop(self);
    }

    fn set_view_distance(&mut self, new_vd: i32) -> (i32, usize) {
        Server::set_view_distance(self, new_vd)
    }

    fn mob_cap(&self, category: &str) -> Option<i32> {
        Server::mob_cap(self, category)
    }

    fn set_mob_cap(&mut self, category: &str, limit: i32) -> Result<(i32, i32), String> {
        Server::set_mob_cap(self, category, limit)
    }

    fn request_hot_restart(&mut self, caller: &str) -> Result<String, String> {
        let Some(cb) = self.0.services.hot_restart_request.clone() else {
            return Err(
                "hot restart requires running `beichenmc --supervise` on Linux".into(),
            );
        };
        cb(caller)
    }

    fn has_command_root(&self, name: &str) -> bool {
        self.commands().root_of(name).is_some()
    }

    fn command_root_names(&self) -> Vec<String> {
        self.commands().root_names()
    }

    fn register_plugin_command(&mut self, spec: &PluginCommandSpec) {
        let cmds = self.commands_mut();
        let builtin = cmds.root_of(&spec.name).is_some();
        let merge = builtin && spec.replaces_builtin;
        let tree: Vec<TypedArg> = spec.tree.iter().map(convert_arg).collect();
        let literals = (!spec.literals.is_empty()).then_some(spec.literals.as_slice());
        if !tree.is_empty() {
            if merge {
                register_merged_plugin_command(cmds, &spec.name, spec.op, Some(&tree), literals);
            } else {
                register_typed_plugin_command(cmds, &spec.name, spec.op, &tree);
            }
        } else if merge {
            register_merged_plugin_command(cmds, &spec.name, spec.op, None, literals);
        } else {
            register_plugin_command(cmds, &spec.name, spec.op);
        }
        if !spec.subs.is_empty()
            && let Some(root) = cmds.root_of(&spec.name)
        {
            register_sub_tree(cmds, root, &spec.name, spec.op, &spec.subs);
        }
    }

    fn reset_plugin_commands(&mut self) {
        let rebuilt = Dispatcher::new();
        if !self.commands().is_empty() {
            rebuilt.set_parse_registries_arc(self.commands().parse_registries());
        }
        *self.commands_mut() = rebuilt;
        self.0.services.plugin_commands.clear();
    }

    fn broadcast_command_trees(&self) {
        for p in self.0.players.players.values() {
            self.send_command_tree(p);
        }
    }

    fn set_plugin_command_permission(
        &mut self,
        path: &[String],
        rule: PluginCommandPermRule,
        cache: PermissionCache,
    ) -> bool {
        self.commands_mut().set_plugin_permission(
            path,
            PluginCommandPermission {
                nodes: rule.nodes,
                parent: rule.parent,
                op: rule.op,
                inheritance: rule.inheritance,
            },
            cache,
        )
    }

    fn set_command_hidden(&mut self, eid: i32, paths: &[String], hidden: bool) {
        Server::set_command_hidden(self, eid, paths, hidden);
    }

    fn set_player_perms(&mut self, uuid: Uuid, perms: Option<PermSnapshot>) -> bool {
        Server::set_player_perms(self, uuid, perms)
    }

    fn send_permission_level(&mut self, eid: i32) {
        Server::send_permission_level(self, eid);
    }

    // ---- Player / combat / vitals / inventory / GUI / visibility ----

    fn give_item(&mut self, player: i32, item: &str, count: i32) -> anyhow::Result<()> {
        Server::give_item(self, player, item, count)
    }

    fn set_gamemode(&mut self, eid: i32, mode: i32) {
        Server::set_gamemode(self, eid, mode);
    }

    fn teleport_player(&mut self, eid: i32, to: LevelId, pos: Vec3, y_rot: f32, x_rot: f32) {
        Server::teleport_player(self, eid, to, pos, y_rot, x_rot);
    }

    fn hurt_player_generic(&mut self, eid: i32, amount: f32) {
        let src = crate::gameplay::health::mk_simple_source("minecraft:generic");
        crate::gameplay::health::hurt_player(self, eid, src, amount, None);
    }

    fn kill_player_generic(&mut self, eid: i32) {
        let source = crate::gameplay::health::mk_simple_source("minecraft:generic");
        crate::gameplay::health::die(self, eid, &source);
    }

    fn respawn_killed_player(&mut self, eid: i32) -> bool {
        crate::gameplay::health::respawn_killed(self, eid)
    }

    fn clear_player_effects(&mut self, eid: i32) {
        let _ = crate::gameplay::health::clear_effects(self, eid);
    }

    fn apply_player_effect(&mut self, eid: i32, inst: MobEffectInstance) {
        let _ = crate::gameplay::health::apply_effect(self, eid, inst);
    }

    fn remove_player_effect(&mut self, eid: i32, effect_id: u16) -> bool {
        crate::gameplay::health::remove_effect(self, eid, effect_id)
    }

    fn drop_player_item(&mut self, eid: i32, stack: ItemStack) {
        let _ = crate::gameplay::entities::drop_item(self, eid, stack, false, 0);
    }

    fn add_item_cooldown(&mut self, eid: i32, group: String, ticks: i32) {
        crate::gameplay::items::add_cooldown(self, eid, group, ticks);
    }

    fn award_stat(&mut self, eid: i32, category: StatCategory, entry: &str, delta: i32) {
        crate::gameplay::statistics::award_stat(self, eid, category, entry, delta);
    }

    fn swing_main_hand(&mut self, eid: i32) {
        crate::gameplay::combat::swing_animate(
            self,
            eid,
            crate::gameplay::combat::MAIN_HAND,
            mc_rules::spear::AttackAnimation::DEFAULT,
            false,
        );
    }

    fn detect_chat_rate_spam(&mut self, eid: i32) {
        crate::play::detect_rate_spam(self, eid, true);
    }

    fn menu_sync(&mut self, eid: i32, op: MenuSyncOp) {
        match op {
            MenuSyncOp::BroadcastInventory => crate::gameplay::inventory::broadcast_inventory(self, eid),
            MenuSyncOp::BroadcastCurrentMenu => crate::gameplay::inventory::broadcast_current_menu(self, eid),
            MenuSyncOp::BroadcastOpenMenu => crate::gameplay::inventory::broadcast_open_menu(self, eid),
            MenuSyncOp::BroadcastOpenMenuFull => crate::gameplay::inventory::broadcast_open_menu_full(self, eid),
            MenuSyncOp::CloseOpenMenuForReplace => crate::gameplay::inventory::close_open_menu_for_replace(self, eid),
            MenuSyncOp::ReturnCursorToInventory => crate::gameplay::inventory::return_cursor_to_inventory(self, eid),
        }
    }

    fn set_hidden_by_default(&mut self, uuid: Uuid, hidden: bool) {
        Server::set_hidden_by_default(self, uuid, hidden);
    }

    fn set_tab_hidden(&mut self, viewer: i32, subject: i32, hidden: bool) -> bool {
        Server::set_tab_hidden(self, viewer, subject, hidden)
    }

    fn set_tablist_name(&mut self, eid: i32, name: Option<&Text>) {
        Server::set_tablist_name(self, eid, name);
    }

    fn refresh_status(&self) {
        Server::refresh_status(self);
    }

    fn play_threshold(&self) -> Option<usize> {
        Server::play_threshold(self)
    }

    fn reeval_entity_viewers(&mut self, eid: i32, threshold: Option<usize>) {
        Server::reeval_entity_viewers(self, eid, threshold);
    }

    fn waypoint_hide_changed(&mut self, eid: i32) {
        crate::gameplay::waypoints::hide_changed(self, eid);
    }

    fn send_entity_packet_to_trackers(&self, eid: i32, packet_id: i32, body: Bytes, include_self: bool) {
        crate::gameplay::entities::send_entity_packet_to_trackers(self, eid, packet_id, body, include_self);
    }

    // ---- Entity / mob / AI / loot / passengers ----

    fn spawn_entity(
        &mut self,
        level: LevelId,
        data: EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32 {
        crate::gameplay::entities::spawn_entity(self, level, data, pos, vel, y_rot, x_rot, owner)
    }

    fn spawn_entity_reserved(
        &mut self,
        level: LevelId,
        eid: i32,
        data: EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32 {
        crate::gameplay::entities::spawn_entity_reserved(self, level, eid, data, pos, vel, y_rot, x_rot, owner)
    }

    fn spawn_item_ctor(&mut self, level: LevelId, pos: Vec3, pickup_delay: i32, stack: ItemStack) -> Option<i32> {
        crate::gameplay::entities::spawn_item_ctor(self, level, pos, pickup_delay, stack)
    }

    fn spawn_item_entity_at(&mut self, level: LevelId, pos: BlockPos, stack: ItemStack) {
        let center = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        crate::gameplay::entities::spawn_item_entity(self, level, center, stack);
    }

    fn spawn_experience_orb(&mut self, level: LevelId, pos: Vec3, xp: i32) -> i32 {
        crate::gameplay::entities::spawn_experience_orb(self, level, pos, xp)
    }

    fn explode_at(&mut self, level: LevelId, pos: Vec3, radius: f32, damage_type: &str, interaction: BlockInteraction) {
        crate::gameplay::entities::explode_at(self, level, pos, radius, damage_type, interaction);
    }

    fn summon_mob_with_reason(&mut self, level: LevelId, name: &str, pos: Vec3, reason: &str) -> Option<i32> {
        crate::gameplay::mobs::summon_mob_with_reason(self, level, name, pos, reason)
    }

    fn spawn_dragon_at(&mut self, level: LevelId, pos: Vec3, fight: bool, yaw: f32) -> Option<i32> {
        crate::gameplay::mobs::dragon::spawn_dragon_at(self, level, pos, fight, yaw)
    }

    fn summon_entity_from_nbt(&mut self, level: LevelId, name: &str, pos: Vec3, nbt: &Compound) -> Result<i32, String> {
        crate::gameplay::mobs::summon_from_nbt(self, level, name, pos, nbt).map_err(|e| format!("{e:?}"))
    }

    fn load_nbt_into_entity(&mut self, eid: i32, nbt: &Compound) -> bool {
        crate::command::data_cmds::load_into_entity(self, eid, nbt).is_ok()
    }

    fn remove_entity(&mut self, eid: i32) {
        crate::gameplay::entities::remove_entity(self, eid);
    }

    fn remove_entity_with_cause(&mut self, eid: i32, cause: RemovalCause) {
        crate::gameplay::entities::remove_entity_with_cause(self, eid, cause);
    }

    fn mark_entity_removed(&mut self, eid: i32, cause: RemovalCause) {
        crate::gameplay::entities::mark_removed(self, eid, cause);
    }

    fn move_entity_across(
        &mut self,
        eid: i32,
        from: LevelId,
        to: LevelId,
        pos: Vec3,
        vel: Vec3,
        rot: Option<(f32, f32)>,
        stop_riding: bool,
        ticket: Option<BlockPos>,
        place_ticket: bool,
    ) -> bool {
        Server::move_entity_across(self, eid, from, to, pos, vel, rot, stop_riding, ticket, place_ticket).is_some()
    }

    fn passenger_op(&mut self, op: PassengerOp) -> bool {
        match op {
            PassengerOp::Mount { passenger, vehicle } => {
                crate::gameplay::passengers::mount(self, passenger, vehicle)
            }
            PassengerOp::MountOnPlayer { passenger, vehicle } => {
                crate::gameplay::passengers::mount_on_player(self, passenger, vehicle)
            }
            PassengerOp::Dismount { entity } => {
                crate::gameplay::passengers::dismount(self, entity);
                true
            }
            PassengerOp::EjectPassengers { vehicle } => {
                crate::gameplay::passengers::eject_passengers(self, vehicle);
                true
            }
            PassengerOp::RemountForced { passenger, vehicle } => {
                crate::gameplay::passengers::remount_forced(self, passenger, vehicle)
            }
            PassengerOp::CanAddPassenger { vehicle, passenger } => {
                crate::gameplay::passengers::can_add_passenger(self, vehicle, passenger)
            }
            PassengerOp::BroadcastSetPassengers { vehicle, extra_viewer } => {
                crate::gameplay::passengers::broadcast_set_passengers(self, vehicle, extra_viewer);
                true
            }
        }
    }

    fn vehicle_of(&self, eid: i32) -> Option<i32> {
        crate::gameplay::passengers::vehicle_of(self, eid)
    }

    fn set_mob_target_player(&mut self, mob: i32, target: Option<i32>) -> bool {
        crate::gameplay::mobs::set_mob_target(self, mob, target);
        true
    }

    fn mob_nav_move_to(&mut self, id: i32, target: i32, speed: f64) -> bool {
        let Some((level, target_pos)) = self
            .players
            .players
            .get(&target)
            .map(|p| (p.level, p.pos))
            .or_else(|| {
                self.entity_of(target)
                    .and_then(|e| matches!(e.data, EntData::Mob(_)).then(|| (e.level, e.feet_pos())))
            })
        else {
            return false;
        };
        let Some(e) = self.entity_of(id) else {
            return false;
        };
        if e.level != level {
            return false;
        }
        if !crate::gameplay::mobs::sync_ai_body_for_host(self, id) {
            return false;
        }
        beichen_mobs::navigate_mob_to(self, id, target_pos, speed)
    }

    fn sync_mob_attributes(&mut self, eid: i32) {
        crate::gameplay::health::sync_mob_attributes(self, eid);
    }

    fn instantiate_entity_chunk(&mut self, level: LevelId, pos: ChunkPos, payload: Vec<Compound>) -> usize {
        Server::instantiate_entity_chunk(self, level, pos, payload)
    }

    fn roll_loot_table_for(&mut self, table: &str, origin: [f64; 3], subject: Uuid) -> Option<Vec<ItemStack>> {
        let tables = self.0.core.loot_tables.clone();
        let loot_table = tables.get(table)?;
        let looted_eid = self
            .players
            .players
            .iter()
            .find(|(_, p)| p.identity.uuid == subject)
            .map(|(eid, _)| *eid);
        let looted = looted_eid.and_then(|eid| crate::gameplay::advancements::PlayerSubject::capture(self, eid));
        let looted_info = looted.as_ref().map(|s| s.info());
        let item_modifiers = self.0.core.item_modifiers.clone();
        let predicates = self.0.core.predicates.clone();
        let enchantments = self.0.core.enchantments.clone();
        let raining = self.0.core.weather_rain;
        let thundering = self.0.core.weather_thunder;
        let day_time = self.level(LevelId::OVERWORLD).world.level_dat.time_of_day;
        let ctx = mc_loot::LootContext {
            origin: Some(origin),
            luck: 0.0,
            this_entity: looted_info.as_ref(),
            attacker: looted_info.as_ref(),
            attacking_player: looted_info.as_ref(),
            item_modifiers: Some(&item_modifiers),
            predicates: Some(&predicates),
            raining: Some(raining),
            thundering: Some(thundering),
            day_time: Some(day_time),
            ..Default::default()
        };
        let sequence = tables.named_random_sequence(table);
        let mut stream = self.take_loot_stream(LevelId::OVERWORLD, sequence.as_deref());
        let drops = mc_loot::eval_table_with_tables_and_enchantments(
            loot_table,
            &ctx,
            Some(&tables),
            &enchantments,
            &mut stream.rng(),
        );
        self.put_loot_stream(LevelId::OVERWORLD, stream);
        Some(drops)
    }

    fn eval_loot_table(
        &mut self,
        table: &str,
        killer_eid: Option<i32>,
        tool: Option<&ItemStack>,
        killed_by_lightning: bool,
        origin: Option<[f64; 3]>,
    ) -> Vec<ItemStack> {
        let tables = self.0.core.loot_tables.clone();
        let Some(loot_table) = tables.get(table) else {
            return Vec::new();
        };
        let killer = killer_eid.and_then(|eid| crate::gameplay::mobs::player_entity_info(self, eid));
        let damage = (killed_by_lightning || killer.is_some()).then(|| mc_loot::DamageSourceInfo {
            damage_type: killed_by_lightning.then_some("minecraft:lightning_bolt"),
            direct_entity: None,
            source_entity: killer.as_ref(),
            is_direct: !killed_by_lightning,
        });
        let item_modifiers = self.0.core.item_modifiers.clone();
        let predicates = self.0.core.predicates.clone();
        let enchantments = self.0.core.enchantments.clone();
        let raining = self.0.core.weather_rain;
        let thundering = self.0.core.weather_thunder;
        let day_time = self.level(LevelId::OVERWORLD).world.level_dat.time_of_day;
        let ctx = mc_loot::LootContext {
            item_modifiers: Some(&item_modifiers),
            predicates: Some(&predicates),
            bundle_set_contents: Some(&crate::gameplay::containers::loot_bundle_set_contents),
            tool,
            attacker: killer.as_ref(),
            direct_attacker: killer.as_ref(),
            attacking_player: killer.as_ref(),
            damage_source: damage.as_ref(),
            origin,
            raining: Some(raining),
            thundering: Some(thundering),
            day_time: Some(day_time),
            ..Default::default()
        };
        let sequence = tables.named_random_sequence(table);
        let mut stream = self.take_loot_stream(LevelId::OVERWORLD, sequence.as_deref());
        let drops = mc_loot::eval_table_with_tables_and_enchantments(
            loot_table,
            &ctx,
            Some(&tables),
            &enchantments,
            &mut stream.rng(),
        );
        self.put_loot_stream(LevelId::OVERWORLD, stream);
        drops
    }

    // ---- World / blocks / levels / particles / replay ----

    fn broadcast_block_entity(&self, level: LevelId, pos: BlockPos, tag: Compound) {
        crate::gameplay::blocks::broadcast_block_entity(self, level, pos, tag);
    }

    fn set_block(&mut self, level: LevelId, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        beichen_world::access::LevelAccess::set_block(&mut self.level_ctx(level), pos, state, flags)
    }

    fn add_level(
        &mut self,
        key: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId> {
        Server::add_level(self, key, generate)
    }

    fn add_level_typed(
        &mut self,
        key: &str,
        dimension_type: &str,
        generate: Option<beichen_world::chunkgen::GenerateSpec>,
    ) -> Option<LevelId> {
        Server::add_level_typed(self, key, dimension_type, generate)
    }

    /// `Bukkit.unloadWorld`: queued cross-level moves out of the level are
    /// applied first (see `Server::remove_level`); refuses while a player
    /// remains inside, leaving the level intact.
    fn remove_level(&mut self, id: LevelId) -> bool {
        Server::remove_level(self, id)
    }

    fn cross_level_flush(&mut self) {
        Server::cross_level_flush(self);
    }

    fn ensure_chunk_loaded(&mut self, level: LevelId, pos: ChunkPos) -> bool {
        if self.level(level).world.chunks.contains_key(&pos) {
            return true;
        }
        crate::world::initial_spawn::load_chunk_for_command(self, level, pos).is_ok()
    }

    fn queue_block_update(&mut self, level: LevelId, pos: BlockPos) {
        Server::queue_block_update(self, level, pos);
    }

    fn update_neighbours_on_block_set(&mut self, level: LevelId, pos: BlockPos, old: BlockState) {
        Server::update_neighbours_on_block_set(self, level, pos, old);
    }

    fn ack_block_changes_up_to(&mut self, eid: i32, sequence: i32) {
        crate::gameplay::blocks::ack_block_changes_up_to(self, eid, sequence);
    }

    fn forget_replaced_container_counters(&mut self, level: LevelId) {
        crate::gameplay::containers::forget_replaced_container_counters(self, level);
    }

    fn sync_border_collision(&mut self, level: LevelId) {
        crate::world::border::sync_collision(self, level);
    }

    fn broadcast_level_event(&mut self, level: LevelId, event: i32, pos: BlockPos, data: i32) {
        crate::gameplay::entities::broadcast_level_event(self, level, event, pos, data);
    }

    fn break_block_collect_drops(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        tool: Option<&ItemStack>,
    ) -> Option<Vec<ItemStack>> {
        let state = self.level(level).world.block_state(pos);
        if state.is_air() {
            return None;
        }
        let mut ctx = self.level_ctx(level);
        let mut drops = beichen_world::update::block_drop_list(&mut ctx, pos, state, tool, None);
        if !ctx.destroy_block_with_drop_exp(pos, false, false, None, tool, None, None) {
            return None;
        }
        drops.retain(|s| !s.is_empty());
        Some(drops)
    }

    fn break_block_naturally(&mut self, level: LevelId, pos: BlockPos, tool: Option<&ItemStack>) -> bool {
        let mut ctx = self.level_ctx(level);
        ctx.destroy_block_with_drop_exp(pos, true, false, None, tool, None, None)
    }

    fn try_light_portal(&mut self, level: LevelId, pos: BlockPos) -> bool {
        let mut ctx = self.level_ctx(level);
        beichen_world::portal::try_light_portal(&mut ctx, pos)
    }

    fn chiseled_shelf_set(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: ItemStack) -> bool {
        if slot >= beichen_world::chiseled_bookshelf::MAX_BOOKS_IN_STORAGE {
            return false;
        }
        if self.level(level).world.chiseled_bookshelf(pos).is_none() {
            return false;
        }
        let mut ctx = self.level_ctx(level);
        let new_state = if stack.is_empty() {
            ctx.level
                .world
                .chiseled_take_book(pos, slot)
                .and_then(|(_, state)| state)
        } else {
            ctx.level.world.chiseled_put_book(pos, slot, stack)
        };
        crate::gameplay::chiseled_bookshelf::write_flags(&mut ctx, pos, new_state);
        beichen_world::behavior::block_entity_changed(&mut ctx, pos);
        true
    }

    fn send_particles(&self, req: ParticleReq<'_>) {
        match req {
            ParticleReq::At {
                level,
                pos,
                particle,
                count,
                offset,
                speed,
                force,
                viewer,
            } => {
                if let Ok(parsed) = crate::command::particle_cmds::parse_particle(particle) {
                    crate::gameplay::entities::send_particles_at(
                        self, level, pos, parsed, count, offset, speed, force, viewer,
                    );
                }
            }
            ParticleReq::AtOptions {
                level,
                pos,
                particle,
                count,
                offset,
                speed,
                force,
                viewer,
            } => {
                crate::gameplay::entities::send_particles_at(
                    self, level, pos, particle, count, offset, speed, force, viewer,
                );
            }
            ParticleReq::Within {
                level,
                pos,
                particle,
                count,
                offset,
                speed,
                force,
                radius,
            } => {
                if let Ok(parsed) = crate::command::particle_cmds::parse_particle(particle) {
                    crate::gameplay::entities::send_particles_within(
                        self, level, pos, parsed, count, offset, speed, force, radius, None,
                    );
                }
            }
            ParticleReq::OptionsTo {
                viewer,
                particle,
                pos,
                count,
                offset,
                speed,
                force,
            } => {
                if let Some(p) = self.0.players.players.get(&viewer) {
                    crate::gameplay::fishing::send_particle_options_to(
                        p, particle, pos, count, offset, speed, force,
                    );
                }
            }
        }
    }

    fn replay_op(&mut self, op: ReplayOp<'_>) -> bool {
        match op {
            ReplayOp::StartPveRun {
                level,
                snapshot_id,
                target_chunk_x,
                target_chunk_z,
                player_name,
                run_id,
                meta_json,
            } => crate::replay::start_pve_run(
                self,
                level,
                snapshot_id,
                target_chunk_x,
                target_chunk_z,
                player_name,
                run_id,
                meta_json,
            ),
            ReplayOp::RecordPveEvent { run_id, kind, label } => {
                crate::replay::record_pve_event(self, run_id, kind, label)
            }
            ReplayOp::StartMatch {
                level,
                snapshot_id,
                origin_chunk_x,
                origin_chunk_z,
                mode,
                run_id,
                roster_json,
                meta_json,
            } => crate::replay::start_match(
                self,
                level,
                snapshot_id,
                origin_chunk_x,
                origin_chunk_z,
                mode,
                run_id,
                roster_json,
                meta_json,
            ),
            ReplayOp::StartLiveMatch {
                level_dims,
                half_size,
                mode,
                run_id,
                roster_json,
                meta_json,
            } => crate::replay::start_live_match(
                self,
                level_dims,
                half_size,
                mode,
                run_id,
                roster_json,
                meta_json,
            ),
            ReplayOp::AddParticipant {
                run_id,
                uuid_str,
                name,
                color,
            } => crate::replay::add_participant(self, run_id, uuid_str, name, color),
            ReplayOp::FinishPveRun { run_id, summary_json } => {
                crate::replay::finish_pve_run(self, run_id, summary_json)
            }
        }
    }

    fn resend_chunks_to_viewers(&mut self, level: LevelId, chunks: &[ChunkPos]) {
        Server::resend_chunks_to_viewers(self, level, chunks);
    }

    fn poll_bake_schematic(&mut self, job_id: u64) -> Result<Option<u64>, String> {
        self.0.services
            .schematic_baker
            .poll(job_id, &mut self.0.worlds.arena_snapshots)
    }

    fn team_inventory_sync(&mut self, player: i32, refresh: bool) {
        beichen_state::gui::team_inventory_sync_on(
            &mut self.0.players,
            &mut self.0.services.plugin_guis,
            player,
            refresh,
        );
    }

    // ---- Virtual PvP bot host operations (`beichenmc:bot@0.1.0`) ----

    fn bot_spawn(
        &mut self,
        name: String,
        uuid_override: Option<Uuid>,
        skin_value: Option<String>,
        skin_signature: Option<String>,
        level: LevelId,
        pos: Vec3,
        yaw: f32,
        pitch: f32,
    ) -> Option<(i32, Uuid)> {
        crate::bot::spawn_bot(self, name, uuid_override, skin_value, skin_signature, level, pos, yaw, pitch)
    }

    fn bot_despawn(&mut self, eid: i32) -> bool {
        crate::bot::despawn_bot(self, eid)
    }

    fn bot_resolve_eid(&self, who: &str) -> Option<i32> {
        crate::bot::resolve_bot_eid(self, who)
    }

    fn bot_resolve_any_player_eid(&self, who: &str) -> Option<i32> {
        crate::bot::resolve_any_player_eid(self, who)
    }

    fn bot_set_input(&mut self, bot_eid: i32, input: beichen_player::BotInput) -> bool {
        crate::bot::set_bot_input(self, bot_eid, input)
    }

    fn bot_attack(&mut self, bot_eid: i32, target_eid: i32) -> bool {
        crate::bot::bot_attack(self, bot_eid, target_eid)
    }

    fn bot_use_item(&mut self, bot_eid: i32, hand: u8) -> bool {
        crate::bot::bot_use_item(self, bot_eid, hand)
    }

    fn bot_release_use_item(&mut self, bot_eid: i32) -> bool {
        crate::bot::bot_release_use_item(self, bot_eid)
    }

    fn bot_use_item_on(
        &mut self,
        bot_eid: i32,
        pos: BlockPos,
        face: u8,
        hit: Vec3,
        hand: u8,
    ) -> bool {
        crate::bot::bot_use_item_on(self, bot_eid, pos, face, hit, hand)
    }

    fn bot_select_slot(&mut self, bot_eid: i32, slot: u8) -> bool {
        crate::bot::bot_select_slot(self, bot_eid, slot)
    }

    fn bot_swap_offhand(&mut self, bot_eid: i32) -> bool {
        crate::bot::bot_swap_offhand(self, bot_eid)
    }

    fn bot_swap_slots(&mut self, bot_eid: i32, slot_a: u8, slot_b: u8) -> bool {
        crate::bot::bot_swap_slots(self, bot_eid, slot_a, slot_b)
    }

    fn bot_combat_state(&self, eid: i32) -> Option<beichen_state::hooks::BotCombatState> {
        crate::bot::combat_state(self, eid)
    }

    fn bot_nearby_entities(
        &self,
        level: LevelId,
        center: Vec3,
        radius: f64,
    ) -> Vec<beichen_state::hooks::BotNearbyEntity> {
        crate::bot::nearby_entities(self, level, center, radius)
    }

    fn bot_raycast(
        &self,
        level: LevelId,
        origin: Vec3,
        dir: Vec3,
        max_dist: f64,
    ) -> Option<beichen_state::hooks::BotRaycastHit> {
        crate::bot::raycast(self, level, origin, dir, max_dist)
    }

    fn bot_pathfind(
        &self,
        level: LevelId,
        from: BlockPos,
        to: BlockPos,
        max_nodes: u32,
    ) -> Vec<BlockPos> {
        crate::bot::pathfind(self, level, from, to, max_nodes)
    }

    fn bot_estimate_explosion_damage(
        &self,
        level: LevelId,
        center: Vec3,
        power: f32,
        target_eid: i32,
    ) -> f32 {
        crate::bot::estimate_explosion_damage(self, level, center, power, target_eid)
    }

    fn bot_set_slot_potion(&mut self, eid: i32, slot: u8, potion_name: &str) -> bool {
        crate::bot::set_slot_potion(self, eid, slot, potion_name)
    }

    fn bot_has_effect(&self, eid: i32, effect_name: &str) -> bool {
        crate::bot::has_effect(self, eid, effect_name)
    }

    #[inline]
    fn as_any(&self) -> &dyn Any {
        self
    }

    #[inline]
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Plugin Brigadier command registration helpers (translated from PluginCommandSpec)
// ---------------------------------------------------------------------------

struct TypedArg {
    name: String,
    kind: ArgumentKind,
    executable: bool,
}

fn convert_arg(arg: &PluginManifestArg) -> TypedArg {
    let kind = match &arg.kind {
        PluginArgKind::Word => ArgumentKind::Word,
        PluginArgKind::Greedy => ArgumentKind::Greedy,
        PluginArgKind::Phrase => ArgumentKind::Phrase,
        PluginArgKind::Message => ArgumentKind::Message,
        PluginArgKind::Integer => ArgumentKind::Integer,
        PluginArgKind::IntegerRange { min, max } => ArgumentKind::IntegerRange { min: *min, max: *max },
        PluginArgKind::FloatBounded { min, max } => ArgumentKind::FloatBounded { min: *min, max: *max },
        PluginArgKind::Bool => ArgumentKind::Bool,
        PluginArgKind::Player => ArgumentKind::Player,
        PluginArgKind::Entity { single, players_only } => ArgumentKind::Entity {
            single: *single,
            players_only: *players_only,
        },
        PluginArgKind::Vec3 => ArgumentKind::Vec3,
        PluginArgKind::BlockPos => ArgumentKind::BlockPos,
        PluginArgKind::Rotation => ArgumentKind::Rotation,
        PluginArgKind::Item => ArgumentKind::Item,
        PluginArgKind::Particle => ArgumentKind::Particle,
        PluginArgKind::Gamemode => ArgumentKind::Gamemode,
        PluginArgKind::Dimension => ArgumentKind::Dimension,
        PluginArgKind::Time { min } => ArgumentKind::Time { min: *min },
        PluginArgKind::Resource { registry } => ArgumentKind::Resource {
            registry: Box::leak(registry.clone().into_boxed_str()),
        },
    };
    TypedArg {
        name: arg.name.clone(),
        kind,
        executable: arg.executable,
    }
}

fn effective_command_player(ctx: &crate::command::CommandCtx<'_>) -> Option<i32> {
    ctx.parsed
        .exec
        .as_ref()
        .and_then(|e| e.entity)
        .filter(|eid| ctx.server.players().players.contains_key(eid))
        .or(ctx.player)
}

fn register_typed_plugin_command(cmds: &mut Dispatcher, name: &str, op: u8, tree: &[TypedArg]) {
    let root = cmds.literal(name);
    cmds.mark_executable(root);
    let bare = name.to_string();
    cmds.on(root, op, move |ctx| {
        let sender = effective_command_player(ctx);
        let (handled, out) = ctx.server.game_command(sender, &bare, &[]);
        if !handled {
            return Err(crate::command::UNKNOWN_COMMAND.to_string());
        }
        if !out.is_empty() {
            ctx.output.push(out);
        }
        Ok(())
    });
    register_typed_chain(cmds, root, name, op, tree);
}

fn plugin_argument(cmds: &mut Dispatcher, parent: usize, op: u8, name: String, arg: ArgumentKind) -> usize {
    // Strings and numbers have no client-side choices. Ask the plugin for those, but
    // preserve native completion (e.g. selectors) and any node merged with a builtin.
    let ask = matches!(
        arg,
        ArgumentKind::Word | ArgumentKind::Phrase | ArgumentKind::Greedy
        | ArgumentKind::Integer | ArgumentKind::IntegerRange { .. } | ArgumentKind::FloatBounded { .. }
    );
    let next = cmds.nodes().len();
    let node = cmds.child(parent, NodeKind::Argument { name, arg }, op);
    if ask && node == next {
        cmds.ask_server(node);
    }
    node
}

fn register_typed_chain(cmds: &mut Dispatcher, root: usize, name: &str, op: u8, tree: &[TypedArg]) {
    let mut parent = root;
    let last = tree.len().saturating_sub(1);
    for (i, a) in tree.iter().enumerate() {
        let node = plugin_argument(cmds, parent, op, a.name.clone(), a.kind.clone());
        if a.executable || i == last {
            cmds.mark_executable(node);
            let label = name.to_string();
            cmds.on(node, op, move |ctx| {
                let args: Vec<String> = ctx.parsed.args.clone();
                let sender = effective_command_player(ctx);
                let (handled, out) = ctx.server.game_command(sender, &label, &args);
                if !handled {
                    return Err(crate::command::UNKNOWN_COMMAND.to_string());
                }
                if !out.is_empty() {
                    ctx.output.push(out);
                }
                Ok(())
            });
        }
        parent = node;
    }
}

fn register_merged_plugin_command(
    cmds: &mut Dispatcher,
    name: &str,
    op: u8,
    tree: Option<&[TypedArg]>,
    literals: Option<&[String]>,
) {
    let root = cmds.literal(name);
    if !cmds.has_handler(root) {
        let bare = name.to_string();
        cmds.on(root, op, move |ctx| {
            let sender = effective_command_player(ctx);
            let (handled, out) = ctx.server.game_command(sender, &bare, &[]);
            if !handled {
                return Err(crate::command::UNKNOWN_COMMAND.to_string());
            }
            if !out.is_empty() {
                ctx.output.push(out);
            }
            Ok(())
        });
    }
    if let Some(tree) = tree.filter(|t| !t.is_empty()) {
        register_typed_chain(cmds, root, name, op, tree);
    }
    if let Some(words) = literals {
        for word in words {
            let node = cmds.child(root, NodeKind::Literal(word.clone()), op);
            let label = name.to_string();
            let word_bare = word.clone();
            cmds.on(node, op, move |ctx| {
                let mut args = vec![word_bare.clone()];
                args.extend(ctx.parsed.args.iter().cloned());
                let sender = effective_command_player(ctx);
                let (handled, out) = ctx.server.game_command(sender, &label, &args);
                if !handled {
                    return Err(crate::command::UNKNOWN_COMMAND.to_string());
                }
                if !out.is_empty() {
                    ctx.output.push(out);
                }
                Ok(())
            });
            // Also accept trailing arguments under the literal subcommand (e.g. `/team create Foo`).
            // Without this child, Brigadier prefers `Literal("create")` over `root`'s sibling
            // `Greedy` argument and rejects any extra tokens as "Incorrect argument for command".
            let sub_args = cmds.child(
                node,
                NodeKind::Argument {
                    name: "args".into(),
                    arg: ArgumentKind::Greedy,
                },
                op,
            );
            cmds.mark_executable(sub_args);
            cmds.ask_server(sub_args);
            let label = name.to_string();
            let word_with_args = word.clone();
            cmds.on(sub_args, op, move |ctx| {
                let mut args = vec![word_with_args.clone()];
                if let Some(tail) = ctx.parsed.args.first() {
                    args.extend(tail.split_whitespace().map(|t| t.to_string()));
                }
                let sender = effective_command_player(ctx);
                let (handled, out) = ctx.server.game_command(sender, &label, &args);
                if !handled {
                    return Err(crate::command::UNKNOWN_COMMAND.to_string());
                }
                if !out.is_empty() {
                    ctx.output.push(out);
                }
                Ok(())
            });
        }
    }
    let args = cmds.child(
        root,
        NodeKind::Argument {
            name: "args".into(),
            arg: ArgumentKind::Greedy,
        },
        op,
    );
    cmds.mark_executable(args);
    cmds.ask_server(args);
    let label = name.to_string();
    cmds.on(args, op, move |ctx| {
        let args: Vec<String> = ctx
            .parsed
            .args
            .first()
            .map(|s| s.split_whitespace().map(|t| t.to_string()).collect())
            .unwrap_or_default();
        let sender = effective_command_player(ctx);
        let (handled, out) = ctx.server.game_command(sender, &label, &args);
        if !handled {
            return Err(crate::command::UNKNOWN_COMMAND.to_string());
        }
        if !out.is_empty() {
            ctx.output.push(out);
        }
        Ok(())
    });
}

fn register_sub_tree(cmds: &mut Dispatcher, root: usize, name: &str, op: u8, subs: &[PluginManifestSub]) {
    fn wire(cmds: &mut Dispatcher, node: usize, name: &str, op: u8, path: &[String]) {
        let name = name.to_string();
        let path = path.to_vec();
        cmds.on(node, op, move |ctx| {
            let mut args = path.clone();
            args.extend(
                ctx.parsed
                    .args
                    .iter()
                    .flat_map(|a| a.split_whitespace().map(str::to_string)),
            );
            let sender = effective_command_player(ctx);
            let (handled, out) = ctx.server.game_command(sender, &name, &args);
            if !handled {
                return Err(crate::command::UNKNOWN_COMMAND.to_string());
            }
            if !out.is_empty() {
                ctx.output.push(out);
            }
            Ok(())
        });
    }
    for sub in subs {
        let mut node = root;
        for word in &sub.path {
            node = cmds.child(node, NodeKind::Literal(word.clone()), op);
        }
        if sub.executable {
            wire(cmds, node, name, op, &sub.path);
        }
        for (index, arg) in sub.args.iter().enumerate() {
            let typed = convert_arg(arg);
            node = plugin_argument(cmds, node, op, typed.name, typed.kind);
            if typed.executable || index + 1 == sub.args.len() {
                wire(cmds, node, name, op, &sub.path);
            }
        }
    }
}

fn register_plugin_command(cmds: &mut Dispatcher, name: &str, op: u8) {
    let root = cmds.literal(name);
    cmds.mark_executable(root);
    let args = cmds.child(
        root,
        NodeKind::Argument {
            name: "args".into(),
            arg: ArgumentKind::Greedy,
        },
        op,
    );
    cmds.mark_executable(args);
    cmds.ask_server(args);
    let bare = name.to_string();
    cmds.on(root, op, move |ctx| {
        let sender = effective_command_player(ctx);
        let (handled, out) = ctx.server.game_command(sender, &bare, &[]);
        if !handled {
            return Err(crate::command::UNKNOWN_COMMAND.to_string());
        }
        if !out.is_empty() {
            ctx.output.push(out);
        }
        Ok(())
    });
    let label = name.to_string();
    cmds.on(args, op, move |ctx| {
        let args: Vec<String> = ctx
            .parsed
            .args
            .first()
            .map(|s| s.split_whitespace().map(|t| t.to_string()).collect())
            .unwrap_or_default();
        let sender = effective_command_player(ctx);
        let (handled, out) = ctx.server.game_command(sender, &label, &args);
        if !handled {
            return Err(crate::command::UNKNOWN_COMMAND.to_string());
        }
        if !out.is_empty() {
            ctx.output.push(out);
        }
        Ok(())
    });
}

#[cfg(test)]
mod plugin_command_suggestion_tests {
    use super::*;
    use mc_protocol::packets::play_clientbound_ui::CommandNodeStub;

    fn arg_suggestion(
        nodes: &[mc_protocol::packets::play_clientbound_ui::CommandNode],
        cmd: &str,
        arg: &str,
    ) -> Option<String> {
        let cmd_node = nodes
            .iter()
            .find(|n| matches!(&n.stub, CommandNodeStub::Literal { name } if name == cmd))
            .expect("command literal node");
        let arg_node = cmd_node
            .children
            .iter()
            .map(|&idx| &nodes[idx as usize])
            .find(|n| matches!(&n.stub, CommandNodeStub::Argument { name, .. } if name == arg))
            .expect("command argument node");
        match &arg_node.stub {
            CommandNodeStub::Argument { suggestion, .. } => suggestion.as_ref().map(|s| s.to_string()),
            _ => unreachable!(),
        }
    }

    #[test]
    fn plugin_command_greedy_args_advertises_ask_server() {
        let mut d = Dispatcher::new();
        register_plugin_command(&mut d, "duel", 0);
        register_merged_plugin_command(&mut d, "team", 0, None, Some(&["create".to_string()]));
        let (nodes, _) = d.wire_nodes(0, None);
        assert_eq!(
            arg_suggestion(&nodes, "duel", "args").as_deref(),
            Some("minecraft:ask_server"),
            "register_plugin_command greedy args must set minecraft:ask_server"
        );
        assert_eq!(
            arg_suggestion(&nodes, "team", "args").as_deref(),
            Some("minecraft:ask_server"),
            "register_merged_plugin_command greedy args must set minecraft:ask_server"
        );
    }
}
