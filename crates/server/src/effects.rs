//! Re-exports [`EffectQueue`], [`EffectBatch`], and effect record types from
//! `beichen-state`, plus the `Server`-bound deterministic phase flushers.

pub use beichen_state::effects::*;

use crate::player::conn::ConnExt;

impl crate::server::Server {
    /// Drain the requested phase slice of `self.effects` deterministically.
    pub fn drain_effect_phase(&mut self, phase: PhaseFlushKind) {
        match phase {
            PhaseFlushKind::LevelEventsBeforeBlockUpdates => {
                self.flush_level_events_before_block_updates();
            }
            PhaseFlushKind::LevelEventsAndBlockEvents => {
                self.flush_level_events();
            }
            PhaseFlushKind::PendingHangingMoves => {
                self.flush_pending_hanging_moves();
            }
            PhaseFlushKind::SpawnRequests => {
                crate::world::spawn::drain_spawn_requests(self);
            }
            PhaseFlushKind::EntityEffects => {
                self.flush_entity_effects();
            }
            PhaseFlushKind::CrossLevel => {
                self.cross_level_flush();
            }
        }
    }

    /// Flush queued positional sounds immediately.
    pub(crate) fn flush_sounds(&mut self) {
        if self.effects.sounds.is_empty() {
            return;
        }
        let sounds = std::mem::take(&mut self.effects.sounds);
        for s in sounds {
            if let Some(except) = s.except {
                crate::gameplay::entities::broadcast_sound_except(
                    self, s.level, except, &s.sound, s.pos, s.source, s.volume, s.pitch,
                );
            } else {
                crate::gameplay::entities::broadcast_actor_sound(
                    self, s.level, &s.sound, s.pos, s.source, s.volume, s.pitch, s.actor,
                );
            }
        }
    }

    /// Record deferred removal causes on their level stores without yet deleting
    /// the entity.
    pub(crate) fn flush_removal_causes(&mut self) {
        if self.effects.removals.is_empty() {
            return;
        }
        let removals = std::mem::take(&mut self.effects.removals);
        for r in removals {
            if let Some(level) = self.worlds.levels.get_mut(r.level.0 as usize) {
                if let Some(e) = level.entities.get_mut(r.eid) {
                    e.removed = true;
                }
                level.entities.set_removal_cause(r.eid, r.cause);
            }
        }
    }

    /// Flush queued mob/player heals and damage intents immediately.
    pub(crate) fn flush_damage_and_heals(&mut self) {
        if !self.effects.heals.is_empty() {
            let heals = std::mem::take(&mut self.effects.heals);
            for h in heals {
                if self.players.players.contains_key(&h.eid) {
                    crate::gameplay::health::heal_player(self, h.eid, h.amount);
                } else {
                    crate::gameplay::mobs::heal_mob(self, h.eid, h.amount);
                }
            }
        }
        if !self.effects.damage.is_empty() {
            let damage = std::mem::take(&mut self.effects.damage);
            for d in damage {
                let src = crate::gameplay::health::mk_simple_source(d.source_type);
                if self.players.players.contains_key(&d.victim_eid) {
                    crate::gameplay::health::hurt_player_full(
                        self,
                        d.victim_eid,
                        src,
                        d.amount,
                        d.knockback,
                        d.attacker_eid,
                    );
                } else {
                    crate::gameplay::mobs::hurt_mob(
                        self,
                        d.victim_eid,
                        &src,
                        d.amount,
                        d.attacker_eid,
                    );
                    if let Some(kb) = d.knockback
                        && let Some(e) = self.entity_of_mut(d.victim_eid)
                    {
                        e.vel.x += kb.x;
                        e.vel.y += kb.y;
                        e.vel.z += kb.z;
                    }
                }
            }
        }
    }

    /// Flush all piston-displaced hanging-entity breaks queued in `post_hooks`.
    pub(crate) fn flush_pending_hanging_moves(&mut self) {
        if self.effects.post_hooks.is_empty() {
            return;
        }
        let mut pending = Vec::new();
        self.effects.post_hooks.retain(|hook| match *hook {
            PostEntityHook::PendingHangingMove { level, eid } => {
                pending.push((level, eid));
                false
            }
            _ => true,
        });
        for (level, eid) in pending {
            crate::gameplay::hanging::move_breaks(self, level, eid);
        }
    }

    /// Flush deferred entity-simulation effects.
    pub(crate) fn flush_entity_effects(&mut self) {
        if !self.effects.block_sets.is_empty() {
            let sets = std::mem::take(&mut self.effects.block_sets);
            for bs in sets {
                self.set_block(bs.level, bs.pos, bs.state, bs.flags);
            }
        }
        if !self.effects.block_destroys.is_empty() {
            let destroys = std::mem::take(&mut self.effects.block_destroys);
            for bd in destroys {
                beichen_world::LevelAccess::destroy_block(
                    &mut self.level_ctx(bd.level),
                    bd.pos,
                    bd.drop,
                    bd.actor,
                );
            }
        }
        if !self.effects.game_events.is_empty() {
            let mut ges = std::mem::take(&mut self.effects.game_events);
            for ge in ges.drain(..) {
                let mut ctx = self.level_ctx(ge.level);
                beichen_world::LevelAccess::game_event(
                    &mut ctx,
                    ge.event,
                    ge.pos,
                    beichen_world::game_event::GameEventCtx {
                        source: ge.source_eid,
                        affected: ge.block_state,
                    },
                );
            }
            if self.effects.game_events.is_empty() {
                self.effects.game_events = ges;
            }
        }
        self.flush_damage_and_heals();
        if !self.effects.status_effects.is_empty() {
            let status_effects = std::mem::take(&mut self.effects.status_effects);
            for se in status_effects {
                match se.op {
                    StatusEffectOp::Add {
                        effect_id,
                        duration,
                        amplifier,
                        ambient,
                        show_particles,
                        show_icon,
                    } => {
                        if let Some(eff) = mc_rules::effects::MobEffect::from_id(effect_id) {
                            let inst = mc_rules::effects::MobEffectInstance::with_details(
                                eff,
                                duration,
                                i32::from(amplifier),
                                ambient,
                                show_particles,
                                show_icon,
                            );
                            crate::gameplay::mobs::apply_effect_to(self, se.eid, inst);
                        }
                    }
                    StatusEffectOp::Remove { effect_id } => {
                        if self.players.players.contains_key(&se.eid) {
                            beichen_combat::health::remove_effect(self, se.eid, effect_id);
                        } else {
                            crate::gameplay::mobs::remove_effect_mob(self, se.eid, effect_id);
                        }
                    }
                    StatusEffectOp::Clear => {
                        if self.players.players.contains_key(&se.eid) {
                            beichen_combat::health::clear_effects(self, se.eid);
                        } else {
                            crate::gameplay::mobs::clear_effects_mob(self, se.eid);
                        }
                    }
                }
            }
        }
        if !self.effects.equipment_syncs.is_empty() {
            let syncs = std::mem::take(&mut self.effects.equipment_syncs);
            for eq in syncs {
                crate::gameplay::mobs::broadcast_mob_equipment(self, eq.eid);
            }
        }
        if !self.effects.particles.is_empty() {
            let particles = std::mem::take(&mut self.effects.particles);
            for p in particles {
                beichen_combat::fishing::send_particles(
                    self, p.level, p.kind, p.pos, p.count, p.delta, p.speed,
                );
            }
        }
        self.flush_sounds();
        if !self.effects.entity_events.is_empty() {
            let evs = std::mem::take(&mut self.effects.entity_events);
            for ev in evs {
                crate::gameplay::entities::broadcast_entity_event(self, ev.eid, ev.status);
            }
        }
        if !self.effects.packets.is_empty() {
            let pkts = std::mem::take(&mut self.effects.packets);
            for pkt in pkts {
                match pkt.audience {
                    PacketAudience::AllInLevel(level) => {
                        for p in self.players.players.values() {
                            if p.level == level {
                                p.conn.send_shared(pkt.packet_id, pkt.payload.clone());
                            }
                        }
                    }
                    PacketAudience::SinglePlayer(eid) => {
                        if let Some(p) = self.players.players.get(&eid) {
                            p.conn.send_shared(pkt.packet_id, pkt.payload);
                        }
                    }
                    PacketAudience::EntityTrackers { eid, include_self } => {
                        if let Some(tr) = self.players.tracker.tracked.get(&eid) {
                            for &cid in &tr.seen_by {
                                if !include_self && cid == eid {
                                    continue;
                                }
                                if let Some(p) = self.players.players.get(&cid) {
                                    p.conn.send_shared(pkt.packet_id, pkt.payload.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        if !self.effects.post_hooks.is_empty() {
            let mut deferred = Vec::new();
            let mut hooks = std::mem::take(&mut self.effects.post_hooks);
            for hook in hooks.drain(..) {
                match hook {
                    PostEntityHook::CreakingTeardown { .. }
                    | PostEntityHook::PendingHangingMove { .. }
                    | PostEntityHook::BellGlow { .. } => {
                        deferred.push(hook);
                    }
                    PostEntityHook::FarmlandTrample {
                        level,
                        pos,
                        fall_distance,
                        eid,
                    } => {
                        beichen_gameplay_world::entity_core::farmland_fall_on(
                            self,
                            level,
                            pos,
                            fall_distance,
                            beichen_gameplay_world::entity_core::Lander::Entity(eid),
                        );
                    }
                    PostEntityHook::EntityConversion { .. } => {}
                    PostEntityHook::MobLanding {
                        level,
                        eid,
                        fall_distance,
                        land_on,
                        below,
                    } => {
                        if self.entity_of(eid).is_none_or(|e| e.removed) {
                            continue;
                        }
                        let feet = self.entity_of(eid).map(|e| e.feet_pos()).unwrap_or_default();
                        beichen_gameplay_world::entity_core::farmland_fall_on(
                            self,
                            level,
                            below,
                            fall_distance,
                            beichen_gameplay_world::entity_core::Lander::Entity(eid),
                        );
                        crate::gameplay::mobs::cause_fall_damage_mob(self, eid, fall_distance, land_on);
                        beichen_world::LevelAccess::game_event(
                            &mut self.level_ctx(level),
                            beichen_world::game_event::GameEvent::HIT_GROUND,
                            feet,
                            beichen_world::game_event::GameEventCtx::of(Some(eid), Some(land_on)),
                        );
                    }
                    PostEntityHook::MobStepSounds {
                        eid,
                        effect_pos,
                        effect,
                        walk,
                        swim,
                        splash,
                    } => {
                        if self.entity_of(eid).is_none_or(|e| e.removed) {
                            continue;
                        }
                        if walk {
                            crate::gameplay::mobs::step_sounds::play_mob_step_sound(
                                self, eid, effect_pos, effect,
                            );
                            crate::gameplay::mobs::step_sounds::play_mob_amethyst_chime(
                                self, eid, effect,
                            );
                        }
                        if swim {
                            crate::gameplay::mobs::step_sounds::play_mob_swim_sound(self, eid);
                        }
                        if splash {
                            crate::gameplay::mobs::step_sounds::play_mob_splash_sound(self, eid);
                        }
                    }
                    PostEntityHook::MobBlockStepOn {
                        level,
                        eid,
                        on_pos,
                        state,
                        pos,
                        delta,
                    } => {
                        if self.entity_of(eid).is_none_or(|e| e.removed) {
                            continue;
                        }
                        let (warden, egg_immune) = match self.entity_of(eid).map(|e| &e.data) {
                            Some(beichen_player::entity::store::EntData::Mob(m)) => (
                                matches!(m.variant, beichen_player::entity::living::MobVariant::Warden { .. }),
                                matches!(m.type_name(), "minecraft:turtle" | "minecraft:bat")
                                    && beichen_world::blocks::step_on::classify(state)
                                        == beichen_world::blocks::step_on::StepOnKind::TurtleEgg,
                            ),
                            _ => (false, false),
                        };
                        let effect = if egg_immune {
                            beichen_world::blocks::step_on::StepOnEffect::Nothing
                        } else {
                            let stepper = beichen_world::blocks::step_on::Stepper {
                                stepping_carefully: false,
                                living: true,
                                player: false,
                                warden,
                                entity_type_name: self
                                    .entity_of(eid)
                                    .map(|e| e.kind.type_name())
                                    .unwrap_or("minecraft:player"),
                                delta,
                                position: pos,
                                entity: eid,
                            };
                            match beichen_world::blocks::step_on::try_step_on_pure(state, stepper) {
                                Some(effect) => effect,
                                None => beichen_world::blocks::step_on::step_on(
                                    &mut self.level_ctx(level),
                                    on_pos,
                                    state,
                                    stepper,
                                ),
                            }
                        };
                        beichen_combat::health::apply_step_on_effect(self, eid, pos, effect);
                    }
                    PostEntityHook::MobHeadSunDamage { eid, dmg } => {
                        crate::gameplay::mobs::hurt_mob_equipment(
                            self,
                            eid,
                            beichen_player::entity::living::SLOT_HEAD,
                            dmg,
                        );
                    }
                    PostEntityHook::MobAgeBoundary { eid } => {
                        crate::gameplay::mobs::age_boundary_reached(self, eid);
                    }
                    PostEntityHook::MobEquipmentReconcile { eid } => {
                        crate::gameplay::mobs::mob_equipment_attributes(self, eid);
                    }
                    PostEntityHook::MobDeathComplete {
                        eid,
                        protector_teardown,
                        ..
                    } => {
                        crate::gameplay::mobs::complete_mob_death(self, eid, protector_teardown);
                    }
                    PostEntityHook::MobPostTravel { eid } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            crate::gameplay::mobs::post_travel(self, eid);
                        }
                    }
                    PostEntityHook::PressurePlateTrigger { level, eid, pos } => {
                        beichen_world::blocks::misc::pressure_plate_entity_inside(
                            &mut self.level_ctx(level),
                            pos,
                            Some(eid),
                        );
                    }
                    PostEntityHook::TripwireTrigger { level, pos } => {
                        beichen_world::blocks::tripwire::string_entity_inside(
                            &mut self.level_ctx(level),
                            pos,
                        );
                    }
                    PostEntityHook::ButtonTrigger { level, pos } => {
                        beichen_world::blocks::misc::button_entity_inside(
                            &mut self.level_ctx(level),
                            pos,
                        );
                    }
                    PostEntityHook::DetectorRailTrigger { level, pos } => {
                        beichen_world::blocks::rails::detector_entity_inside(
                            &mut self.level_ctx(level),
                            pos,
                        );
                    }
                    PostEntityHook::BigDripleafTilt {
                        level,
                        pos,
                        feet_y,
                        on_ground,
                    } => {
                        beichen_world::blocks::misc::big_dripleaf_entity_tilt(
                            &mut self.level_ctx(level),
                            pos,
                            feet_y,
                            on_ground,
                        );
                    }
                    PostEntityHook::HopperEntityInside { level, eid, pos } => {
                        if let Some((kind, epos)) = self.entity_of(eid).filter(|e| !e.removed).map(|e| (e.kind, e.pos)) {
                            let aabb = beichen_gameplay_world::vehicle::entity_aabb_of(kind, epos);
                            beichen_gameplay_world::hopper::entity_inside(self, level, pos, eid, &aabb);
                        }
                    }
                    PostEntityHook::HoneySlideSound { level, pos } => {
                        if self.level_mut(level).world_ticks.random.next_int_bound(5) == 0 {
                            crate::gameplay::entities::broadcast_sound(
                                self,
                                level,
                                "minecraft:block.honey_block.slide",
                                pos,
                                beichen_state::misc_state::SoundSource::Neutral,
                                1.0,
                                1.0,
                            );
                        }
                    }
                    PostEntityHook::BubbleColumnParticles { level, pos } => {
                        beichen_gameplay_world::entity_core::send_bubble_column_particles(self, level, pos);
                    }
                    PostEntityHook::EnvDamage {
                        eid,
                        source_type,
                        amount,
                        ..
                    } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            beichen_gameplay_world::entity_core::hurt_by_environment(
                                self,
                                eid,
                                source_type,
                                amount,
                            );
                        }
                    }
                    PostEntityHook::ItemMergeCheck {
                        level,
                        eid,
                        lifespan,
                    } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            beichen_gameplay_world::entity_core::try_merge_items(self, eid, level, lifespan);
                        }
                    }
                    PostEntityHook::ItemPlayerPickup { level, eid } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            beichen_gameplay_world::entity_core::try_item_player_pickup(self, eid, level);
                        }
                    }
                    PostEntityHook::OrbMergeScan { level, eid } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            beichen_gameplay_world::entity_core::scan_orb_merges(self, eid, level);
                        }
                    }
                    PostEntityHook::ArrowPickup { eid, .. } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            beichen_gameplay_world::entity_core::arrow_try_pickup(self, eid, false);
                        }
                    }
                    PostEntityHook::FallingBlockLand { eid, .. } => {
                        if self.entity_of(eid).is_some_and(|e| !e.removed) {
                            let res = mc_physics::StepResult {
                                rest_skip: false,
                                applied: mc_data::math::Vec3::ZERO,
                                flags: Default::default(),
                                on_ground: true,
                                block_hit: None,
                                stuck_in_ground: false,
                            };
                            beichen_gameplay_world::entity_core::tick_falling_block(self, eid, &res);
                        }
                    }
                    PostEntityHook::LayeredCauldronDouse { level, eid } => {
                        if let Some((kind, pos, burning)) = self
                            .entity_of(eid)
                            .filter(|e| !e.removed)
                            .map(|e| (e.kind, e.pos, e.remaining_fire_ticks > 0))
                        {
                            let aabb = beichen_gameplay_world::vehicle::entity_aabb_of(kind, pos);
                            if beichen_gameplay_world::cauldron::layered_cauldron_inside(self, level, aabb, burning)
                                && burning
                                && let Some(e) = self.entity_of_mut(eid)
                            {
                                e.remaining_fire_ticks = e.remaining_fire_ticks.min(0);
                            }
                        }
                    }
                }
            }
            if !deferred.is_empty() {
                let mut rest = std::mem::take(&mut self.effects.post_hooks);
                deferred.append(&mut rest);
                self.effects.post_hooks = deferred;
            } else if self.effects.post_hooks.is_empty() {
                self.effects.post_hooks = hooks;
            }
        }
        if !self.effects.tracker_dirty.is_empty() {
            let mut dirty = std::mem::take(&mut self.effects.tracker_dirty);
            for d in dirty.drain(..) {
                self.players.tracker.mark_dirty(d.eid);
                if let Some(tr) = self.players.tracker.tracked.get_mut(&d.eid) {
                    if d.sync_pos {
                        tr.sync_position = true;
                    }
                    if d.sync_vel {
                        tr.needs_sync = true;
                    }
                }
                if d.moved_chunk {
                    crate::gameplay::entities::mark_chunk_crossing(self, d.eid);
                }
            }
            if self.effects.tracker_dirty.is_empty() {
                self.effects.tracker_dirty = dirty;
            }
        }
        if !self.effects.removals.is_empty() {
            let mut removals = std::mem::take(&mut self.effects.removals);
            for r in removals.drain(..) {
                crate::gameplay::entities::remove_entity_with_cause(self, r.eid, r.cause);
            }
            if self.effects.removals.is_empty() {
                self.effects.removals = removals;
            }
        }
        if !self.effects.spawns.is_empty() {
            crate::world::spawn::drain_spawn_requests(self);
        }
    }
}
