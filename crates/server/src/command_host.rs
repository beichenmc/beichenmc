//! [`beichen_commands::CommandHost`] implementation for [`Server`], plus
//! forwarding inherent methods for datapack functions (`functions_tick`,
//! `scheduled_events_tick`, `reload_functions`, etc.) so all existing
//! `beichen-server` and `beichen-testkit` callers remain 100% source-compatible.

use beichen_commands::host::{
    AdvancementAction, ChunkLoadFailed, CommandHost, RaidReport, StructureLocateResult, SummonError,
};
use beichen_commands::item_predicate::ItemPredicate;
use beichen_commands::Dispatcher;
use beichen_net::ConnId;
use beichen_player::RespawnConfig;
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use beichen_state::domains::{EffectQueue, PlayerSet, RuntimeServices, ServerCore, WorldSet};
use beichen_state::level::LevelId;
use beichen_state::misc_state::SoundSource;
use beichen_state::waypoints::WaypointIcon;
use beichen_world::chunkgen::LocatorHandle;
use beichen_world::game_event::GameEvent;
use beichen_world::update::EntityId;
use mc_advancements::PlayerAdvancements;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_loot::{EntityInfo, LootCondition};
use mc_nbt::Compound;
use mc_protocol::Identifier;
use mc_protocol::item::{DataComponentPatch, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::text::Text;
use mc_random::RandomSource;
use mc_rules::damage::DamageSource;
use mc_rules::effects::MobEffectInstance;
use mc_rules::enchant::EntityQuery;
use mc_rules::spear::AttackAnimation;
use mc_worldgen::feature::config::ConfiguredFeature;
use mc_worldgen::structure::StructureStart;
use mc_worldgen::structure::template::{StructurePlaceSettings, StructureTemplate};

use crate::server::Server;

fn to_adv_action(a: AdvancementAction) -> crate::gameplay::advancements::Action {
    match a {
        AdvancementAction::Grant => crate::gameplay::advancements::Action::Grant,
        AdvancementAction::Revoke => crate::gameplay::advancements::Action::Revoke,
    }
}

impl CommandHost for Server {
    #[inline]
    fn as_command_host(&self) -> &dyn CommandHost {
        self
    }

    #[inline]
    fn as_command_host_mut(&mut self) -> &mut dyn CommandHost {
        self
    }

    #[inline]
    fn services(&self) -> &RuntimeServices {
        &self.0.services
    }

    #[inline]
    fn services_mut(&mut self) -> &mut RuntimeServices {
        &mut self.0.services
    }

    #[inline]
    fn split_all_mut(
        &mut self,
    ) -> (
        &mut ServerCore,
        &mut WorldSet,
        &mut PlayerSet,
        &mut EffectQueue,
        &mut RuntimeServices,
    ) {
        (
            &mut self.0.core,
            &mut self.0.worlds,
            &mut self.0.players,
            &mut self.0.effects,
            &mut self.0.services,
        )
    }

    // ------------------------------------------------------------------
    // Plugin/game dispatch, clocks, chat, sound
    // ------------------------------------------------------------------

    fn game_command(&mut self, player: Option<i32>, label: &str, args: &[String]) -> (bool, String) {
        Server::game_command(self, player, label, args)
    }

    fn team_message(&self, sender: i32, message: &str) -> Result<usize, String> {
        crate::chat::team_message(self, sender, message).map_err(|e| e.text().to_string())
    }

    fn clock_update(&self, name: &str) -> Vec<wp::ClockUpdate> {
        Server::clock_update(self, name)
    }

    fn clock_updates_full(&self) -> Vec<wp::ClockUpdate> {
        Server::clock_updates_full(self)
    }

    fn broadcast_set_time(&self, clocks: Vec<wp::ClockUpdate>) {
        crate::gameplay::sleep::broadcast_set_time(self, clocks);
    }

    fn broadcast_game_event(&self, event: u8, param: f32) {
        crate::gameplay::sleep::broadcast_game_event(self, event, param);
    }

    fn broadcast_sound(
        &self,
        level: LevelId,
        name: &str,
        pos: Vec3,
        source: SoundSource,
        volume: f32,
        pitch: f32,
    ) {
        crate::gameplay::entities::broadcast_sound(self, level, name, pos, source, volume, pitch);
    }

    // ------------------------------------------------------------------
    // Player lifecycle, combat, effects, stats, experience
    // ------------------------------------------------------------------

    fn remove_player(&mut self, conn: ConnId, eid: i32) {
        Server::remove_player(self, conn, eid);
    }

    fn teleport_player_with(
        &mut self,
        id: i32,
        to: LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    ) {
        Server::teleport_player_with(self, id, to, pos, y_rot, x_rot, relatives);
    }

    fn set_respawn_position(&mut self, eid: i32, cfg: RespawnConfig, show_message: bool) {
        crate::gameplay::sleep::set_respawn_position(self, eid, cfg, show_message);
    }

    fn set_world_spawn(&mut self, pos: BlockPos, yaw: f32, pitch: f32) {
        Server::set_world_spawn(self, pos, yaw, pitch);
    }

    fn set_camera(&mut self, eid: i32, new_camera: Option<i32>) {
        crate::gameplay::spectator::set_camera(self, eid, new_camera);
    }

    fn player_save_root(&self, eid: i32) -> Option<Compound> {
        Server::player_save_root(self, eid)
    }

    fn give_item_stack(
        &mut self,
        player_id: i32,
        item_name: &str,
        count: i32,
        patch: DataComponentPatch,
    ) -> anyhow::Result<ItemStack> {
        Server::give_item_stack(self, player_id, item_name, count, patch)
    }

    fn give_experience_points(&mut self, eid: i32, amount: i32) {
        if let Some(p) = self.0.players.players.get_mut(&eid) {
            crate::gameplay::health::give_experience_points(p, amount);
        }
    }

    fn give_experience_levels(&mut self, eid: i32, amount: i32) {
        if let Some(p) = self.0.players.players.get_mut(&eid) {
            crate::gameplay::health::give_experience_levels(p, amount);
        }
    }

    fn heal_player(&mut self, eid: i32, amount: f32) {
        crate::gameplay::health::heal_player(self, eid, amount);
    }

    fn kill_player(&mut self, eid: i32) {
        crate::gameplay::health::kill_player(self, eid);
    }

    fn hurt_player(
        &mut self,
        eid: i32,
        source: DamageSource<'_>,
        amount: f32,
        extra_knockback: Option<Vec3>,
    ) {
        crate::gameplay::health::hurt_player(self, eid, source, amount, extra_knockback);
    }

    fn hurt_player_with_attacker(
        &mut self,
        eid: i32,
        source: DamageSource<'_>,
        amount: f32,
        extra_knockback: Option<Vec3>,
        attacker: Option<i32>,
    ) -> bool {
        crate::gameplay::health::hurt_player_with_attacker(
            self,
            eid,
            source,
            amount,
            extra_knockback,
            attacker,
        )
    }

    fn food_eat_event(&mut self, eid: i32, nutrition: i32, saturation: f32) -> Option<i32> {
        crate::gameplay::health::food_eat_event(self, eid, nutrition, saturation)
    }

    fn mk_simple_source(&self, name: &str) -> DamageSource<'static> {
        crate::gameplay::health::mk_simple_source(name)
    }

    fn mk_simple_source_leaked(&self, name: &str) -> Option<DamageSource<'static>> {
        crate::gameplay::health::mk_simple_source_leaked(name)
    }

    fn refresh_attributes(&mut self, eid: i32) {
        crate::gameplay::health::refresh_attributes(self, eid);
    }

    fn remove_mob_effect(&mut self, eid: i32, effect_id: u16) -> bool {
        crate::gameplay::mobs::remove_effect_mob(self, eid, effect_id)
    }

    fn apply_effect_to(&mut self, eid: i32, inst: MobEffectInstance) -> bool {
        crate::gameplay::mobs::apply_effect_to(self, eid, inst)
    }

    fn apply_effect_mob(&mut self, eid: i32, inst: MobEffectInstance) -> bool {
        crate::gameplay::mobs::apply_effect_mob(self, eid, inst)
    }

    fn swing_animate(
        &mut self,
        player_id: i32,
        hand: u8,
        anim: AttackAnimation,
        and_self: bool,
    ) -> bool {
        crate::gameplay::combat::swing_animate(self, player_id, hand, anim, and_self)
    }

    fn broadcast_swing(&mut self, eid: i32, hand: u8, anim: AttackAnimation, and_self: bool) {
        crate::gameplay::combat::broadcast_swing(self, eid, hand, anim, and_self);
    }

    fn post_effect_add(&mut self, eid: i32, id: Identifier) -> bool {
        crate::gameplay::post_effects::add(self, eid, id)
    }

    fn post_effect_remove(&mut self, eid: i32, id: &Identifier) -> bool {
        crate::gameplay::post_effects::remove(self, eid, id)
    }

    fn post_effect_clear(&mut self, eid: i32) -> bool {
        crate::gameplay::post_effects::clear(self, eid)
    }

    // ------------------------------------------------------------------
    // Advancements, recipes, entity loot predicates & info
    // ------------------------------------------------------------------

    fn advancement_name(&self, idx: usize) -> Text {
        crate::gameplay::advancements::advancement_name(idx)
    }

    fn advancement_command_targets(&self, idx: usize, parents: bool, children: bool) -> Vec<usize> {
        crate::gameplay::advancements::command_targets(idx, parents, children)
    }

    fn advancement_perform_action(
        &mut self,
        eid: i32,
        action: AdvancementAction,
        ids: &[usize],
        show: bool,
    ) -> usize {
        crate::gameplay::advancements::perform_action(self, eid, to_adv_action(action), ids, show)
    }

    fn advancement_perform_criterion_action(
        &mut self,
        eid: i32,
        action: AdvancementAction,
        idx: usize,
        criterion: &str,
    ) -> bool {
        crate::gameplay::advancements::perform_criterion_action(
            self,
            eid,
            to_adv_action(action),
            idx,
            criterion,
        )
    }

    fn advancement_state_of(&self, eid: i32) -> Option<&PlayerAdvancements> {
        crate::gameplay::advancements::state_of(self, eid)
    }

    fn unlock_recipes(&mut self, eid: i32, recipe_ids: &[String], notify: bool) -> usize {
        crate::gameplay::advancements::unlock_recipes(self, eid, recipe_ids, notify)
    }

    fn forget_recipes(&mut self, eid: i32, recipe_ids: &[String]) -> usize {
        crate::gameplay::advancements::forget_recipes(self, eid, recipe_ids)
    }

    fn player_entity_info(&self, eid: i32) -> Option<EntityInfo<'static>> {
        crate::gameplay::mobs::player_entity_info(self, eid)
    }

    fn any_entity_info(&self, eid: i32) -> Option<EntityInfo<'static>> {
        crate::gameplay::advancements::any_entity_info(self, eid)
    }

    fn test_selector_predicate_player(&self, eid: i32, condition: &LootCondition) -> bool {
        let Some(subject) = crate::gameplay::advancements::PlayerSubject::capture(self, eid) else {
            return false;
        };
        let info = subject.info();
        let level = self.player_level(eid);
        let holder = self.players.players.get(&eid).map(|p| p.identity.name.as_str());
        let score_fn = |target: mc_loot::EntityTarget, obj: &str| match target {
            mc_loot::EntityTarget::This => holder
                .and_then(|h| self.players.scoreboard.score(h, obj))
                .map(|s| s.value),
            _ => None,
        };
        let ctx = mc_loot::LootContext {
            this_entity: Some(&info),
            origin: info.pos,
            predicates: Some(&self.0.core.predicates),
            raining: Some(self.0.core.weather_rain),
            thundering: Some(self.0.core.weather_thunder),
            day_time: Some(self.level(level).world.level_dat.time_of_day),
            entity_score: Some(&score_fn),
            ..Default::default()
        };
        let mut rng = self.game_rng();
        mc_loot::conditions_match(std::slice::from_ref(condition), &ctx, &mut rng)
    }

    fn test_command_predicate(
        &self,
        condition: &LootCondition,
        origin: [f64; 3],
        entity: Option<i32>,
    ) -> bool {
        let subject =
            entity.and_then(|eid| crate::gameplay::advancements::PlayerSubject::capture(self, eid));
        let mob = match (&subject, entity) {
            (None, Some(eid)) => (0..self.0.worlds.levels.len())
                .map(|i| LevelId(i as u8))
                .find_map(|lid| self.level(lid).entities.get(eid)),
            _ => None,
        };
        let mob_info = mob.map(|e| mc_loot::EntityInfo {
            type_name: Some(e.kind.type_name()),
            is_living: matches!(e.data, EntData::Mob(_)),
            pos: Some([e.pos.x, e.pos.y, e.pos.z]),
            ..Default::default()
        });
        let info = match &subject {
            Some(s) => Some(s.info()),
            None => mob_info,
        };
        let level = entity.map(|eid| self.entity_level(eid)).unwrap_or(LevelId::OVERWORLD);
        let holder: Option<String> = entity.and_then(|eid| {
            if let Some(p) = self.players.players.get(&eid) {
                Some(p.identity.name.clone())
            } else {
                self.entity_of(eid).map(|e| e.uuid.to_string())
            }
        });
        let score_fn = |target: mc_loot::EntityTarget, obj: &str| match target {
            mc_loot::EntityTarget::This => holder
                .as_deref()
                .and_then(|h| self.players.scoreboard.score(h, obj))
                .map(|s| s.value),
            _ => None,
        };
        let ctx = mc_loot::LootContext {
            this_entity: info.as_ref(),
            origin: Some(origin),
            predicates: Some(&self.0.core.predicates),
            raining: Some(self.0.core.weather_rain),
            thundering: Some(self.0.core.weather_thunder),
            day_time: Some(self.level(level).world.level_dat.time_of_day),
            entity_score: Some(&score_fn),
            ..Default::default()
        };
        let mut rng = self.game_rng();
        mc_loot::conditions_match(std::slice::from_ref(condition), &ctx, &mut rng)
    }

    fn entity_query(&self, eid: i32) -> Option<EntityQuery<'static>> {
        crate::gameplay::entities::entity_query(self, eid)
    }

    // ------------------------------------------------------------------
    // Entities, mobs, passengers, merchants, waypoints, raids
    // ------------------------------------------------------------------

    fn entity_eye_height_non_player(&self, e: &NonPlayerEntity) -> f64 {
        crate::gameplay::explosion::eye_height(e, e.kind)
    }

    fn mob_teleport_target(
        &self,
        current: (f32, f32),
        at: Vec3,
        rot: Option<(f32, f32)>,
    ) -> Option<(Vec3, Option<(f32, f32)>)> {
        crate::server::mob_teleport_target(current, at, rot)
    }

    fn summon_from_nbt(
        &mut self,
        level: LevelId,
        name: &str,
        pos: Vec3,
        nbt: &Compound,
    ) -> Result<i32, SummonError> {
        crate::gameplay::mobs::summon_from_nbt(self, level, name, pos, nbt).map_err(|e| match e {
            crate::gameplay::mobs::SummonError::DuplicateUuid => SummonError::DuplicateUuid,
            crate::gameplay::mobs::SummonError::Failed => SummonError::Failed,
        })
    }

    fn debug_summon(
        &mut self,
        level: LevelId,
        what: &str,
        pos: Vec3,
        motion: Option<Vec3>,
        owner: Option<i32>,
    ) -> Option<i32> {
        crate::gameplay::entities::debug_summon(self, level, what, pos, motion, owner)
    }

    fn spawn_dropped_item(&mut self, level: LevelId, pos: Vec3, stack: ItemStack) -> i32 {
        let half_y = mc_physics::Kinematics::default_half_extents("minecraft:item").y;
        crate::gameplay::entities::spawn_entity_built(
            self,
            level,
            None,
            Vec3::new(pos.x, pos.y + half_y, pos.z),
            |rng| {
                let yaw = rng.next_f32() * 360.0;
                let vx = rng.next_f64() * 0.2 - 0.1;
                let vz = rng.next_f64() * 0.2 - 0.1;
                (
                    EntData::Item {
                        stack,
                        pickup_delay: 10,
                        age: 0,
                        thrower: None,
                        target: None,
                        health: crate::entity::store::ITEM_DEFAULT_HEALTH,
                    },
                    Vec3::new(vx, 0.2, vz),
                    yaw,
                    0.0,
                )
            },
        )
    }

    fn drop_entity_contents(&mut self, eid: i32) -> bool {
        crate::gameplay::chest_loot::drop_entity_contents(self, eid)
    }

    fn hurt_mob(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        attacker: Option<i32>,
    ) -> bool {
        crate::gameplay::mobs::hurt_mob(self, eid, source, amount, attacker)
    }

    fn hurt_vehicle(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        attacker: Option<i32>,
    ) -> bool {
        let creative = attacker
            .and_then(|id| self.players.players.get(&id))
            .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
        let Some(e) = self.entity_of(eid) else { return false };
        if e.is_invulnerable() && !creative && !source.is("bypasses_invulnerability") {
            return false;
        }
        match &e.data {
            EntData::Boat(_) => crate::gameplay::vehicle::boat::hurt_boat(self, eid, amount, creative),
            EntData::MinecartTnt { .. } if source.is("is_fire") || source.is("is_explosion") => {
                crate::gameplay::entities::hurt_minecart_tnt(self, eid, source, None, attacker);
                true
            }
            EntData::Minecart(_) | EntData::MinecartTnt { .. } => {
                crate::gameplay::vehicle::minecart::hurt_minecart(self, eid, amount, creative, attacker)
            }
            _ => false,
        }
    }

    fn hurt_armor_stand(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        causing: Option<i32>,
    ) -> bool {
        crate::gameplay::entities::hurt_armor_stand(self, eid, source, causing)
    }

    fn hurt_crystal(
        &mut self,
        eid: i32,
        source: &DamageSource<'_>,
        amount: f32,
        player: Option<i32>,
    ) -> bool {
        crate::gameplay::mobs::crystal::hurt_crystal(self, eid, source, amount, player)
    }

    fn hurt_dragon(
        &mut self,
        eid: i32,
        part: Option<u8>,
        source: &DamageSource<'_>,
        amount: f32,
        player: Option<i32>,
    ) -> bool {
        crate::gameplay::mobs::dragon::hurt_dragon(self, eid, part, source, amount, player)
    }

    fn kill_dragon(&mut self, eid: i32) {
        crate::gameplay::mobs::dragon::kill_dragon(self, eid);
    }

    fn on_crystal_destroyed(&mut self, crystal_eid: i32, player: Option<i32>) {
        crate::gameplay::end_fight::on_crystal_destroyed(self, crystal_eid, player);
    }

    fn broadcast_mob_equipment(&mut self, eid: i32) {
        crate::gameplay::mobs::broadcast_mob_equipment(self, eid);
    }

    fn merchant_stop_trading(&mut self, trader: i32) {
        crate::gameplay::merchant::stop_trading(self, trader);
    }

    fn merchant_reprice_for_trading_player(&mut self, entity_id: i32) {
        crate::gameplay::merchant::reprice_for_trading_player(self, entity_id);
    }

    fn passengers_mount(&mut self, passenger: i32, vehicle: i32) -> bool {
        crate::gameplay::passengers::mount(self, passenger, vehicle)
    }

    fn passengers_mount_forced(&mut self, passenger: i32, vehicle: i32) -> bool {
        crate::gameplay::passengers::mount_forced(self, passenger, vehicle)
    }

    fn passengers_dismount(&mut self, passenger: i32) {
        crate::gameplay::passengers::dismount(self, passenger);
    }

    fn passengers_detach(&mut self, passenger: i32) {
        crate::gameplay::passengers::detach(self, passenger);
    }

    fn passengers_vehicle_of(&self, passenger: i32) -> Option<i32> {
        crate::gameplay::passengers::vehicle_of(self, passenger)
    }

    fn send_teleport_transition_to_players(
        &self,
        eid: i32,
        transition_pos: Vec3,
        transition_rot: (f32, f32),
        relatives: i32,
    ) {
        crate::gameplay::passengers::send_teleport_transition_to_players(
            self,
            eid,
            transition_pos,
            transition_rot,
            relatives,
        );
    }

    fn waypoints_refresh_level(&mut self, level: LevelId) {
        crate::gameplay::waypoints::refresh_level(self, level);
    }

    fn waypoints_break_connections(&mut self, level: LevelId) {
        crate::gameplay::waypoints::break_connections(self, level);
    }

    fn waypoints_set_icon(&mut self, eid: i32, icon: WaypointIcon) {
        crate::gameplay::waypoints::set_icon(self, eid, icon);
    }

    fn raid_get_at(&mut self, level: LevelId, pos: BlockPos) -> Option<i32> {
        crate::gameplay::raids::get_raid_at(self, level, pos)
    }

    fn raid_create_or_extend(&mut self, player_eid: i32, raid_position: BlockPos) -> Option<i32> {
        crate::gameplay::raids::create_or_extend_raid(self, player_eid, raid_position)
    }

    fn raid_stop(&mut self, level: LevelId, id: i32) {
        crate::gameplay::raids::stop(self, level, id);
    }

    fn raid_report(&mut self, level: LevelId, id: i32) -> Option<RaidReport> {
        crate::gameplay::raids::report(self, level, id).map(|r| RaidReport {
            groups_spawned: r.groups_spawned,
            omen_level: r.omen_level,
            raiders_alive: r.raiders_alive,
            health_alive: r.health_alive,
            total_health: r.total_health,
        })
    }

    fn raid_omen_level(&mut self, level: LevelId, id: i32) -> Option<i32> {
        crate::gameplay::raids::omen_level(self, level, id)
    }

    fn raid_set_omen_level(&mut self, level: LevelId, id: i32, omen: i32) {
        crate::gameplay::raids::set_omen_level(self, level, id, omen);
    }

    fn raid_spawn_leader(&mut self, level: LevelId, pos: Vec3) -> Option<i32> {
        crate::gameplay::raids::spawn_leader(self, level, pos)
    }

    fn raid_raider_eids(&mut self, level: LevelId, id: i32) -> Vec<i32> {
        crate::gameplay::raids::raider_eids(self, level, id)
    }

    // ------------------------------------------------------------------
    // Items, containers, inventories, block entities
    // ------------------------------------------------------------------

    fn clear_or_count_matching_items(
        &mut self,
        pid: i32,
        predicate: &ItemPredicate,
        counting_only: bool,
        amount_to_remove: i32,
    ) -> i32 {
        use beichen_commands::item_cmds::{self, EntitySlot};
        let order = (0..36)
            .map(EntitySlot::Items)
            .chain([
                EntitySlot::Armor(3),
                EntitySlot::Armor(2),
                EntitySlot::Armor(1),
                EntitySlot::Armor(0),
                EntitySlot::Offhand,
            ])
            .chain((0..4).map(EntitySlot::Crafting))
            .chain([EntitySlot::Cursor]);
        let mut count = 0;
        for slot in order {
            let Some(stack) = item_cmds::player_slot_get(self, pid, slot) else { continue };
            if stack.is_empty() || !predicate.test(&stack) {
                continue;
            }
            if counting_only {
                count += stack.count;
                continue;
            }
            let removed = if amount_to_remove < 0 {
                stack.count
            } else {
                (amount_to_remove - count).min(stack.count)
            };
            if removed <= 0 {
                continue;
            }
            count += removed;
            let left = mc_protocol::item::ItemStack { count: stack.count - removed, ..stack };
            item_cmds::player_slot_set(self, pid, slot, left);
        }
        count
    }

    fn refresh_open_menu(&mut self, player_id: i32) {
        crate::gameplay::containers::refresh_open_menu(self, player_id);
    }

    fn broadcast_open_menu(&mut self, player_id: i32) {
        crate::gameplay::inventory::broadcast_open_menu(self, player_id);
    }

    fn broadcast_inventory(&mut self, player_id: i32) {
        crate::gameplay::inventory::broadcast_inventory(self, player_id);
    }

    fn broadcast_current_menu(&mut self, player_id: i32) {
        crate::gameplay::inventory::broadcast_current_menu(self, player_id);
    }

    fn recompute_craft_grid(&mut self, pid: i32) {
        let enchantments = self.0.core.enchantments.clone();
        let lid = self.player_level(pid);
        let (world, players) = (
            &self.0.worlds.levels[lid.0 as usize].world,
            &mut self.0.players.players,
        );
        let Some(p) = players.get_mut(&pid) else {
            return;
        };
        let mut menu = crate::gameplay::inventory::player_menu_with_grid(p);
        menu.inputs_dirty = true;
        let mut ctx = crate::menu::click::MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative: false,
            enchantments: &enchantments,
            spectator: false,
            xp_level: p.xp_level,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        };
        crate::menu::menus::slots_changed(&mut ctx, &mut menu);
        crate::gameplay::inventory::flush_inventory_result_sends(p, &mut menu);
        crate::gameplay::inventory::save_grid_to_player(p, &menu);
    }

    fn loot_bundle_set_contents_fn(&self) -> fn(&ItemStack, &[ItemStack]) -> ItemStack {
        crate::gameplay::containers::loot_bundle_set_contents
    }

    fn is_furnace_block(&self, block_name: &str) -> bool {
        crate::gameplay::furnace::furnace_kind_of(block_name).is_some()
    }

    fn set_furnace_slot(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: &ItemStack) {
        let block_id = self
            .level(level)
            .world
            .block_state(pos)
            .block()
            .name()
            .to_string();
        let world = &mut self.level_mut(level).world;
        world.ensure_furnace(pos);
        if let (Some(kind), Some(f)) = (
            crate::gameplay::furnace::furnace_kind_of(&block_id),
            world.furnace_mut(pos),
        ) {
            let recipes = crate::gameplay::furnace::VanillaRecipes::for_kind(kind);
            f.set_item(slot, stack.clone(), &recipes);
        }
        if let Some(f) = world.furnace(pos).cloned() {
            beichen_world::furnace::persist(world, pos, &f, &block_id);
        }
    }

    fn set_bookshelf_slot(&mut self, level: LevelId, pos: BlockPos, slot: usize, stack: &ItemStack) {
        let mut ctx = self.level_ctx(level);
        ctx.level.world.ensure_chiseled_bookshelf(pos);
        let new = ctx.level.world.chiseled_put_book(pos, slot, stack.clone());
        crate::gameplay::chiseled_bookshelf::write_flags(&mut ctx, pos, new);
    }

    fn set_jukebox_item(&mut self, level: LevelId, pos: BlockPos, stack: ItemStack) {
        self.level_mut(level).world.ensure_jukebox(pos);
        crate::gameplay::jukebox::set_the_item(&mut self.level_ctx(level), pos, stack);
    }

    fn shelf_set_changed(&mut self, level: LevelId, pos: BlockPos, event: Option<GameEvent>) {
        crate::gameplay::shelf::shelf_set_changed(self, level, pos, event);
    }

    fn unpack_chest_loot_table(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        player_id: Option<i32>,
    ) -> bool {
        crate::gameplay::chest_loot::unpack_loot_table(self, level, pos, player_id)
    }

    fn unpack_vehicle_loot_table(&mut self, eid: i32) {
        crate::gameplay::chest_loot::unpack_entity_loot_table(self, eid, None);
    }

    fn unpack_pot_loot_table(&mut self, level: LevelId, pos: BlockPos) {
        crate::gameplay::decorated_pot::unpack_loot_table(self, level, pos);
    }

    fn block_entity_changed(&mut self, level: LevelId, pos: BlockPos) {
        beichen_world::behavior::block_entity_changed(&mut self.level_ctx(level), pos);
    }

    fn command_block_set_auto(&mut self, level: LevelId, pos: BlockPos, auto: bool) {
        crate::gameplay::command_block::set_auto(self, level, pos, auto);
    }

    // ------------------------------------------------------------------
    // World, blocks, chunks, features, border, admin, anticheat
    // ------------------------------------------------------------------

    fn destroy_block(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        drop: bool,
        breaker: Option<EntityId>,
    ) -> bool {
        Server::destroy_block(self, level, pos, drop, breaker)
    }

    fn update_from_neighbour_shapes(
        &mut self,
        level: LevelId,
        pos: BlockPos,
        state: BlockState,
    ) -> BlockState {
        crate::gameplay::items::update_from_neighbour_shapes(self, level, pos, state)
    }

    fn load_chunk_for_command(
        &mut self,
        level: LevelId,
        pos: ChunkPos,
    ) -> Result<(), ChunkLoadFailed> {
        crate::world::initial_spawn::load_chunk_for_command(self, level, pos).map_err(|e| {
            ChunkLoadFailed {
                pos: e.pos,
                budget: e.budget,
            }
        })
    }

    fn load_chunks_for_command(
        &mut self,
        level: LevelId,
        chunks: &[ChunkPos],
    ) -> Result<(), ChunkLoadFailed> {
        crate::world::initial_spawn::load_chunks_for_command(self, level, chunks).map_err(|e| {
            ChunkLoadFailed {
                pos: e.pos,
                budget: e.budget,
            }
        })
    }

    fn world_border_sync_collision(&mut self, level: LevelId) {
        crate::world::border::sync_collision(self, level);
    }

    fn find_nearest_structures(
        &self,
        level: LevelId,
        from: BlockPos,
        wanted: Vec<String>,
        max_search_radius: i32,
        create_reference: bool,
    ) -> Option<StructureLocateResult> {
        let generator = self.level(level).world.generator.as_ref()?;
        crate::gameplay::maps::locate::find_nearest_structures(
            generator,
            &|_: ChunkPos, _: &str| false,
            from,
            wanted,
            max_search_radius,
            create_reference,
        )
        .map(|found| StructureLocateResult {
            pos: found.pos,
            structure: found.structure,
        })
    }

    fn generate_structure_start(
        &self,
        locator: &LocatorHandle,
        seed: i64,
        id: &str,
        pos: BlockPos,
    ) -> Option<StructureStart> {
        crate::gameplay::live_features::generate_structure_start(locator, seed, id, pos)
    }

    fn place_structure_start(
        &mut self,
        level: LevelId,
        locator: &LocatorHandle,
        start: &StructureStart,
    ) {
        let mut lctx = self.level_ctx(level);
        crate::gameplay::live_features::place_structure_start(&mut lctx, locator, start);
    }

    fn place_jigsaw(
        &mut self,
        level: LevelId,
        locator: &LocatorHandle,
        pool: &str,
        target: &str,
        max_depth: i32,
        pos: BlockPos,
    ) -> bool {
        let mut lctx = self.level_ctx(level);
        crate::gameplay::live_features::place_jigsaw(&mut lctx, locator, pool, target, max_depth, pos)
    }

    fn place_template(
        &mut self,
        level: LevelId,
        template: &StructureTemplate,
        pos: BlockPos,
        settings: &mut StructurePlaceSettings,
        random: &mut RandomSource,
        flags: i32,
    ) -> bool {
        let mut lctx = self.level_ctx(level);
        crate::gameplay::live_features::place_template(
            &mut lctx, template, pos, settings, random, flags,
        )
    }

    fn place_configured_feature(&mut self, level: LevelId, id: &str, pos: BlockPos) -> bool {
        let mut lctx = self.level_ctx(level);
        crate::gameplay::live_features::place_configured_feature(&mut lctx, id, pos)
    }

    fn place_inline_feature(
        &mut self,
        level: LevelId,
        feature: &ConfiguredFeature,
        pos: BlockPos,
    ) -> bool {
        let mut lctx = self.level_ctx(level);
        crate::gameplay::live_features::place_inline_feature(&mut lctx, feature, pos)
    }

    fn save_everything(&mut self, flush: bool) {
        let players: Vec<i32> = self.0.players.players.keys().copied().collect();
        for &eid in &players {
            self.save_player_data(eid);
            crate::gameplay::advancements::save_player(self, eid);
        }
        if flush {
            beichen_world::fswriter::drain();
        }
        for i in 0..self.0.worlds.levels.len() {
            let lid = self.0.worlds.levels[i].id;
            {
                let level = &mut self.0.worlds.levels[i];
                level.save_all_entity_chunks();
                if flush {
                    level.world.save_dirty(&level.world_ticks);
                    level.poi.flush_all();
                } else {
                    level.world.queue_dirty(&level.world_ticks);
                    level.poi.queue_dirty();
                }
                level.save_chunk_tickets();
            }
            crate::gameplay::end_fight::save(self, lid);
            crate::gameplay::raids::save(self, lid);
            crate::world::border::save(self, lid);
        }
        for level in self.0.worlds.levels.iter() {
            if flush {
                level.world.save_level_dat();
            } else {
                level.world.save_level_dat_after_writes();
            }
        }
        {
            let root = &self.level(LevelId::OVERWORLD).world;
            let _ = beichen_world::weather::save(&root.dir, &root.weather);
        }
        crate::world::gamerules::save_file(&self.0.core.config.world_dir, &self.0.core.gamerules);
        crate::world::world_gen_settings::save_file(
            &self.0.core.config.world_dir,
            self.level(LevelId::OVERWORLD).world.level_dat.seed,
        );
        crate::gameplay::maps::save_dirty(self);
        crate::scoreboard::save(self);
        self.0.core
            .random_sequences
            .save(&self.0.core.config.world_dir);
        beichen_commands::bossbar_cmds::save(
            &self.0.core.config.world_dir,
            &mut self.0.players.custom_bossbars,
        );
        self.0.core
            .scheduled_events
            .save(&self.0.core.config.world_dir);
        self.0.core.stopwatches.save();
        if flush {
            beichen_world::fswriter::drain();
        }
    }

    fn anticheat_format_status(&self) -> String {
        crate::anticheat_bridge::format_status(self)
    }

    fn anticheat_sync_world_xray_encoders(&mut self) {
        crate::anticheat_bridge::sync_world_xray_encoders(self);
    }

    fn plugin_admin(&mut self, op: beichen_state::hooks::PluginAdminOp) -> Result<String, String> {
        let mut slot = self.take_game_slot();
        let res = match slot.as_mut() {
            Some(game) => game.plugin_admin(self, op),
            None => Err("Cannot manage plugins from inside a plugin callback.".into()),
        };
        let _ = self.swap_game_slot(slot);
        res
    }

    fn after_datapack_reload(&mut self) {
        use beichen_player::ConnExt;
        let eids: Vec<i32> = self.players().players.keys().copied().collect();
        if eids.is_empty() {
            return;
        }
        let tags_pkt = self.services().shared_net.update_tags_packet();
        let mut tags_frames: Vec<(Option<usize>, bytes::Bytes)> = Vec::new();
        for eid in eids {
            if let Some(player) = self.players().players.get(&eid) {
                self.send_update_recipes(player);
                if player.conn.is_bedrock() {
                    player.conn.send(mc_data::packets::play::clientbound::UPDATE_TAGS, &tags_pkt);
                } else {
                    let threshold = player.conn.threshold();
                    let frame = match tags_frames.iter().find(|(t, _)| *t == threshold) {
                        Some((_, f)) => f.clone(),
                        None => {
                            let encoded = crate::net::frame_fill(
                                mc_data::packets::play::clientbound::UPDATE_TAGS,
                                |b| mc_protocol::Encode::encode(&tags_pkt, b),
                                threshold,
                            );
                            tags_frames.push((threshold, encoded.clone()));
                            encoded
                        }
                    };
                    player.conn.send_frame(&frame);
                }
            }
            crate::gameplay::advancements::send_initial_recipe_book(self, eid);
            crate::gameplay::advancements::flush_now(self, eid, true);
        }
    }
}

/// Source-compatible inherent forwarders for datapack function helpers that
/// previously lived in `impl Server` inside `crates/server/src/command/functions.rs`.
impl Server {
    pub fn game_loop_source(&self) -> beichen_commands::functions::FnSource {
        beichen_commands::functions::game_loop_source(self)
    }

    pub fn functions_tick(&mut self) {
        beichen_commands::functions::functions_tick(self);
    }

    pub fn scheduled_events_tick(&mut self) {
        beichen_commands::functions::scheduled_events_tick(self);
    }

    pub fn run_named_function(&mut self, id: &Identifier, args: Option<&Compound>) {
        beichen_commands::functions::run_named_function(self, id, args);
    }

    pub fn run_function_ids(&mut self, ids: &[Identifier], args: Option<&Compound>) {
        beichen_commands::functions::run_function_ids(self, ids, args);
    }

    pub fn reload_functions(&mut self, dispatcher: &Dispatcher) {
        beichen_commands::functions::reload_functions(self, dispatcher);
    }

    pub fn run_function_as_entity(
        &mut self,
        id: &Identifier,
        target: i32,
        position: (f64, f64, f64),
        rotation: (f32, f32),
        level: LevelId,
    ) {
        beichen_commands::functions::run_function_as_entity(
            self, id, target, position, rotation, level,
        );
    }
}
