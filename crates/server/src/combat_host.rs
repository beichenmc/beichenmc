//! Concrete [`beichen_combat::CombatUpcalls`] table registered at `Server::new`.
//!
//! Connects `beichen-combat` to `beichen-gameplay-world`, `beichen-mobs`,
//! anticheat, replay, and `beichen-server` lifecycle hooks without generic
//! monomorphization.

use beichen_combat::CombatUpcalls;
use beichen_gameplay_world::WorldOps as _;
use beichen_world::LevelAccess as _;
use mc_advancements::TriggerKind;

use crate::gameplay;
use crate::server::Server;

pub(crate) static COMBAT_UPCALLS: CombatUpcalls = CombatUpcalls {
    // ------------------------------------------------------------------
    // Level / Server lifecycle & LevelAccess verbs
    // ------------------------------------------------------------------
    emit_game_event: |s, level, event, pos, ctx| {
        s.level_ctx(level).game_event(event, pos, ctx);
    },
    emit_game_event_at: |s, level, event, pos, ctx| {
        s.level_ctx(level).game_event_at(event, pos, ctx);
    },
    destroy_block_in_level: |s, level, pos, drop, breaker| {
        s.level_ctx(level).destroy_block(pos, drop, breaker)
    },
    sculk_catalyst_post_collect: |s, level, event, pos, ctx| {
        beichen_world::sculk_catalyst::post_collect(&mut s.level_ctx(level), event, pos, ctx)
    },
    sculk_catalyst_apply_hit: |s, level, hit, reward, drops| {
        beichen_world::sculk_catalyst::apply_hit(&mut s.level_ctx(level), hit, reward, drops)
    },
    big_dripleaf_entity_tilt: |s, level, pos, feet_y, on_ground| {
        beichen_world::blocks::misc::big_dripleaf_entity_tilt(
            &mut s.level_ctx(level),
            pos,
            feet_y,
            on_ground,
        );
    },
    pressure_plate_entity_inside: |s, level, pos, source| {
        beichen_world::blocks::misc::pressure_plate_entity_inside(
            &mut s.level_ctx(level),
            pos,
            source,
        );
    },
    string_entity_inside: |s, level, pos| {
        beichen_world::blocks::tripwire::string_entity_inside(&mut s.level_ctx(level), pos);
    },
    is_raining_at: |s, level, raining, pos, sea_level| {
        beichen_world::weather::is_raining_at_world(&s.level(level).world, raining, pos, sea_level)
    },
    block_step_on: |s, level, pos, state, stepper| {
        if let Some(effect) = beichen_world::blocks::step_on::try_step_on_pure(state, stepper) {
            return effect;
        }
        beichen_world::blocks::step_on::step_on(&mut s.level_ctx(level), pos, state, stepper)
    },
    client_seed_hash: |s| Server::client_seed_hash(Server::from_state(s)),
    mob_ai_players_changed: |s| Server::mob_ai_players_changed(Server::from_state_mut(s)),
    detach_player_from_level: |s, eid| Server::detach_player_from_level(Server::from_state_mut(s), eid),
    attach_player_to_level: |s, eid, level, center| {
        let srv = Server::from_state_mut(s);
        Server::attach_player_to_level(srv, eid, level, center);
        if let Some((pos, on_ground)) = srv.0.players.players.get(&eid).map(|p| (p.pos, p.on_ground)) {
            crate::anticheat_bridge::on_dimension_change(srv, eid, pos, on_ground);
        }
    },
    send_level_info: |s, eid, level, yaw, pitch| {
        Server::send_level_info(Server::from_state_mut(s), eid, level, yaw, pitch);
    },
    disconnect_player: |s, eid, reason| {
        Server::disconnect_player(Server::from_state_mut(s), eid, reason);
    },
    run_function_as_entity: |s, id, target, position, rotation, level| {
        Server::run_function_as_entity(
            Server::from_state_mut(s),
            id,
            target,
            position,
            rotation,
            level,
        );
    },

    // ------------------------------------------------------------------
    // World-entity / gameplay-world verbs
    // ------------------------------------------------------------------
    broadcast_sound: gameplay::entities::broadcast_sound,
    broadcast_actor_sound: gameplay::entities::broadcast_actor_sound,
    broadcast_entity_event: gameplay::entities::broadcast_entity_event,
    broadcast_sound_except: gameplay::entities::broadcast_sound_except,
    broadcast_entity_sound: gameplay::entities::broadcast_entity_sound,
    broadcast_damage_event: gameplay::entities::broadcast_damage_event,
    send_particles_at: gameplay::entities::send_particles_at,
    entity_query: gameplay::entities::entity_query,
    tick_stuck_counts: gameplay::entities::tick_stuck_counts,
    farmland_fall_on_player: |s, level, pos, fall_distance, player| {
        gameplay::entities::farmland_fall_on(
            s,
            level,
            pos,
            fall_distance,
            gameplay::entities::Lander::Player(player),
        );
    },
    explode_effect: gameplay::entities::explode_effect,
    explode_at_owned: gameplay::entities::explode_at_owned,
    wind_charged_burst: gameplay::entities::wind_charged_burst,
    check_left_owner: gameplay::entities::check_left_owner,
    entity_base_tick: gameplay::entities::entity_base_tick,
    drop_inventory_stack: gameplay::entities::drop_inventory_stack,
    spawn_at_location_offset: gameplay::entities::spawn_at_location_offset,
    spawn_entity_built_dyn: |s, level, owner, pos, build| {
        gameplay::entities::spawn_entity_built(s, level, owner, pos, build)
    },
    spawn_item_entity_overwritten: gameplay::entities::spawn_item_entity_overwritten,
    spawn_experience_orb_raw: gameplay::entities::spawn_experience_orb_raw,
    orb_pickup_scan: gameplay::entities::orb_pickup_scan,
    hurt_projectile_victim: gameplay::entities::hurt_projectile_victim,
    can_simulate_movement: gameplay::entities::can_simulate_movement,
    notify_projectile_impact: gameplay::entities::notify_projectile_impact,

    hurt_hand: gameplay::items::hurt_hand,
    after_use_side_effects: gameplay::items::after_use_side_effects,
    tick_inventory_items: gameplay::items::tick_inventory_items,
    bundle_use_tick: gameplay::items::bundle_use_tick,
    complete_item_use: gameplay::items::complete_use,
    remove_player_menus: gameplay::inventory::remove_player_menus,
    drop_respawning_players_leashes: gameplay::leash::drop_respawning_players_leashes,
    maps_tick_player: gameplay::maps::render::tick_player,
    blocks_tick_destroy: gameplay::blocks::tick_destroy,
    brushable_use_tick: gameplay::brushable::use_tick,
    layered_cauldron_inside: gameplay::cauldron::layered_cauldron_inside,
    spawn_lightning: gameplay::lightning::spawn_lightning,
    interaction_record_attack: gameplay::interaction::record_attack,
    passenger_detach: gameplay::passengers::detach,

    stop_sleeping: gameplay::sleep::stop_sleeping,
    bed_can_set_spawn: gameplay::sleep::bed_can_set_spawn,
    entity_is_in_water_nonplayer: gameplay::vehicle::minecart::is_in_water,

    frame_hurt: gameplay::hanging::frame_hurt,
    painting_hurt: gameplay::hanging::painting_hurt,
    push_frame: gameplay::hanging::push_frame,
    push_painting: gameplay::hanging::push_painting,
    hurt_armor_stand: gameplay::entities::hurt_armor_stand,
    hurt_item_entity: gameplay::entities::hurt_item_entity,
    hurt_orb_entity: gameplay::entities::hurt_orb_entity,
    hurt_minecart_tnt: gameplay::entities::hurt_minecart_tnt,
    cushion_hurt: gameplay::cushion::hurt,
    cushion_push: gameplay::cushion::push,
    hurt_boat: gameplay::vehicle::boat::hurt_boat,
    hurt_minecart: gameplay::vehicle::minecart::hurt_minecart,

    // ------------------------------------------------------------------
    // Statistics & Advancements
    // ------------------------------------------------------------------
    award_item_used: gameplay::statistics::award_item_used,
    award_item_broken: gameplay::statistics::award_item_broken,
    award_killed_by: gameplay::statistics::award_killed_by,
    adv_listening: gameplay::advancements::listening,
    adv_hurt_entity: gameplay::advancements::hurt_entity,
    adv_used_totem: gameplay::advancements::used_totem,
    adv_item_durability_changed: gameplay::advancements::item_durability_changed,
    adv_player_died: |s, eid, killer, source| {
        if let Some(victim) = gameplay::advancements::PlayerSubject::capture(s, eid) {
            let victim_info = victim.info();
            let killer_subject =
                killer.and_then(|k| gameplay::advancements::PlayerSubject::capture(s, k));
            let killer_info = killer_subject.as_ref().map(|sub| sub.info());
            let causer_info = mc_loot::EntityInfo {
                type_name: source.causing.as_ref().and_then(|q| q.entity_type_name),
                is_living: true,
                pos: source.effective_source_position().map(|(x, y, z)| [x, y, z]),
                ..Default::default()
            };
            let direct_info =
                gameplay::mobs::direct_entity_info(s, source, killer_info.as_ref());
            let damage = mc_loot::DamageSourceInfo {
                damage_type: Some(source.ty.name),
                direct_entity: direct_info.as_ref(),
                source_entity: killer_info.as_ref(),
                is_direct: source.is_direct(),
            };
            if let Some(k) = killer {
                gameplay::advancements::killed(
                    s,
                    k,
                    TriggerKind::PlayerKilledEntity,
                    &victim_info,
                    &damage,
                );
            }
            if source.causing.is_some() {
                let other = killer_info.as_ref().unwrap_or(&causer_info);
                gameplay::advancements::killed(
                    s,
                    eid,
                    TriggerKind::EntityKilledPlayer,
                    other,
                    &damage,
                );
            }
        }
    },
    adv_dimension_changed: gameplay::advancements::dimension_changed,
    adv_effects_changed: gameplay::advancements::effects_changed,
    adv_entered_block_cells: gameplay::advancements::entered_block_cells,
    adv_slide_down_block: gameplay::advancements::slide_down_block,
    adv_using_item: gameplay::advancements::using_item,
    adv_fishing_rod_hooked: gameplay::advancements::fishing_rod_hooked,
    adv_shot_crossbow: gameplay::advancements::shot_crossbow,
    adv_spear_mobs: gameplay::advancements::spear_mobs,

    // ------------------------------------------------------------------
    // Mob / raid / shoulder verbs
    // ------------------------------------------------------------------
    hurt_mob: gameplay::mobs::hurt_mob,
    hurt_mob_dealt: gameplay::mobs::hurt_mob_dealt,
    hurt_dragon: gameplay::mobs::dragon::hurt_dragon,
    dragon_part_owner: gameplay::mobs::dragon::part_owner,
    hurt_crystal: gameplay::mobs::crystal::hurt_crystal,
    knockback_mob: gameplay::mobs::knockback_mob,
    set_last_hurt_mob: gameplay::mobs::set_last_hurt_mob,
    apply_effect_mob: gameplay::mobs::apply_effect_mob,
    ignite_entity_seconds: gameplay::mobs::ignite_entity_seconds,
    mark_mob_velocity_synced: gameplay::mobs::mark_mob_velocity_synced,
    deflect_projectile_aim: gameplay::mobs::fireball::deflect_aim,
    spawn_mob_inner: gameplay::mobs::spawn_mob_inner,
    spawn_mob_from_spawner: gameplay::mobs::spawn_mob_from_spawner,
    slime_set_size: gameplay::mobs::slime::set_size,
    ravager_blocked_by_item: gameplay::mobs::ravager::blocked_by_item,
    hoglin_blocked_by_item_throw: gameplay::mobs::hoglin::blocked_by_item_throw,
    sweep_allied: gameplay::mobs::ally::sweep_allied,
    mob_equipment_attributes: gameplay::mobs::mob_equipment_attributes,
    visit_store_mobs_in_box: |s, level, lo, hi, visit| {
        gameplay::mobs::visit_store_mobs_in_box(s, level, lo, hi, visit);
    },
    visit_store_hit_entities_in_box: |s, level, lo, hi, visit| {
        gameplay::mobs::visit_store_hit_entities_in_box(s, level, lo, hi, visit);
    },
    raids_bad_omen_tick: gameplay::raids::bad_omen_tick,
    raids_raid_omen_effect_id: gameplay::raids::raid_omen_effect_id,
    raids_raid_omen_expired: gameplay::raids::raid_omen_expired,
    handle_shoulder_entities: gameplay::shoulder::handle_shoulder_entities,

    // ------------------------------------------------------------------
    // Anticheat / replay / bedrock hooks
    // ------------------------------------------------------------------
    ac_on_player_velocity: |s, eid, vel| {
        crate::anticheat_bridge::on_player_velocity(Server::from_state_mut(s), eid, vel);
    },
    ac_on_player_teleport: |s, eid, pos| {
        crate::anticheat_bridge::on_player_teleport(Server::from_state_mut(s), eid, pos);
    },
    ac_on_riptide_launch: |s, eid| {
        crate::anticheat_bridge::on_riptide_launch(Server::from_state_mut(s), eid);
    },
    ac_viewer_gets_redacted: |s, viewer_eid, target_eid| {
        crate::anticheat_bridge::viewer_gets_redacted(Server::from_state(s), viewer_eid, target_eid)
    },
    bedrock_on_shield_disabled: |s, eid, ticks| {
        crate::bedrock_play::on_shield_disabled(Server::from_state_mut(s), eid, ticks);
    },
    bedrock_on_player_death: |s, eid| {
        let srv = Server::from_state_mut(s);
        crate::bedrock_play::on_player_death(srv, eid);
        gameplay::inventory::restore_bedrock_virtual_gui_blocks(&mut srv.0, eid);
    },
    replay_record_damage: |s, victim_eid, attacker_eid, dealt, is_crit, blocked| {
        crate::replay::record_damage(
            Server::from_state_mut(s),
            victim_eid,
            attacker_eid,
            dealt,
            is_crit,
            blocked,
        );
    },
    replay_record_death: |s, victim_eid| {
        crate::replay::record_death(Server::from_state_mut(s), victim_eid);
    },
};
