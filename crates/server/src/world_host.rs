//! Concrete [`beichen_gameplay_world::WorldUpcalls`] table registered at `Server::new`.
//!
//! Connects `beichen-gameplay-world` (and its `LevelCtx`) to `beichen-mobs`,
//! `beichen-commands`, anticheat, and `beichen-server` lifecycle hooks without
//! generic monomorphization.

use beichen_gameplay_world::host::{MobBlockEvent, MobDispenserOp, WorldUpcalls};
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use mc_protocol::item::DataComponent;
use mc_nbt::Tag;

use crate::gameplay;
use crate::server::Server;

pub(crate) static WORLD_UPCALLS: WorldUpcalls = WorldUpcalls {
    // ------------------------------------------------------------------
    // LevelCtx upward mob hooks (2 total)
    // ------------------------------------------------------------------
    warden_try_warn: |players, entities, level, probes, pos, trigger| {
        gameplay::mobs::warden::try_warn(players, entities, level, probes, pos, trigger)
    },
    creaking_heart_pre_remove: gameplay::creaking_heart::pre_remove_side_effects,

    // ------------------------------------------------------------------
    // Server / lifecycle / teleport / clock / query verbs
    // ------------------------------------------------------------------
    flush_removal_causes: |s| Server::flush_removal_causes(Server::from_state_mut(s)),
    clock_updates_full: |s| Server::clock_updates_full(Server::from_state(s)),
    teleport_player_with: |s, id, to, pos, y_rot, x_rot, relatives| {
        Server::teleport_player_with(
            Server::from_state_mut(s),
            id,
            to,
            pos,
            y_rot,
            x_rot,
            relatives,
        );
    },
    teleport_player_keeping_seat: |s, id, to, pos, y_rot, x_rot, relatives| {
        Server::teleport_player_keeping_seat(
            Server::from_state_mut(s),
            id,
            to,
            pos,
            y_rot,
            x_rot,
            relatives,
        );
    },
    send_connection_teleport: |s, id, pos, y_rot, x_rot| {
        Server::send_connection_teleport(Server::from_state_mut(s), id, pos, y_rot, x_rot);
    },
    refresh_player_info: |s, uuid| {
        Server::refresh_player_info(Server::from_state_mut(s), uuid);
    },
    refresh_skin_masked_for_viewer: |s, viewer_uuid| {
        Server::refresh_skin_masked_for_viewer(Server::from_state_mut(s), viewer_uuid);
    },
    give_item_stack: |s, player_id, item_name, count, patch| {
        Server::give_item_stack(Server::from_state_mut(s), player_id, item_name, count, patch)
    },
    find_nearby_player_positions: |s, level, lo, hi| {
        let mut out = Vec::new();
        gameplay::mobs::find_nearby_player_position(s, level, lo, hi, |eid, x, z, _| {
            out.push((eid, x, z));
            None::<()>
        });
        out
    },

    // ------------------------------------------------------------------
    // Command verbs
    // ------------------------------------------------------------------
    run_command_at: |s, source_name, entity, position, rotation, level, line, op_level| {
        Server::run_command_from_source(
            Server::from_state_mut(s),
            source_name,
            crate::command::ExecSource {
                entity,
                position: Some(position),
                rotation: Some(rotation),
                level: Some(level),
                ..Default::default()
            },
            line,
            op_level,
        )
    },
    run_command_for_player: |s, player, source_name, line, op_level| {
        Server::run_command_for_player(Server::from_state_mut(s), player, source_name, line, op_level)
    },
    record_command_feedback: beichen_commands::record_feedback,
    tag_to_component: beichen_commands::components::tag_to_component_public,

    // ------------------------------------------------------------------
    // Anticheat verbs
    // ------------------------------------------------------------------
    ac_check_block_break: |s, eid, pos, instant_break, expected_ticks, elapsed_ticks| {
        crate::anticheat_bridge::check_block_break(
            Server::from_state_mut(s),
            eid,
            pos,
            instant_break,
            expected_ticks,
            elapsed_ticks,
        )
    },
    ac_check_block_place: |s, eid, clicked_pos, placed_pos, face| {
        crate::anticheat_bridge::check_block_place(
            Server::from_state_mut(s),
            eid,
            clicked_pos,
            placed_pos,
            face,
        )
    },
    ac_on_block_broken: |s, eid, pos, broken_state| {
        crate::anticheat_bridge::on_block_broken(Server::from_state_mut(s), eid, pos, broken_state);
    },
    ac_on_entity_removed: |s, eid| {
        crate::anticheat_bridge::on_entity_removed(Server::from_state_mut(s), eid);
    },
    ac_on_player_explosion_velocity: |s, eid, vel| {
        crate::anticheat_bridge::on_player_explosion_velocity(Server::from_state_mut(s), eid, vel);
    },
    ac_on_player_firework_boost: |s, eid| {
        crate::anticheat_bridge::on_player_firework_boost(Server::from_state_mut(s), eid);
    },

    // ------------------------------------------------------------------
    // Mob & orchestrator verbs
    // ------------------------------------------------------------------
    mob_goals_fn: || gameplay::mobs::mob_goals,
    register_mob_goals: |s, mob| gameplay::mobs::register_goals(s, mob),
    create_mob_for_spawn: gameplay::mobs::create_mob,
    add_mob_at: gameplay::mobs::add_mob,
    finalize_mob_spawn_at: |s, level, eid, pos, reason| {
        let difficulty = gameplay::spawning::difficulty_instance(s, level, pos);
        gameplay::spawning::finalize_spawn_for_reason(s, eid, &difficulty, None, reason);
    },
    play_mob_ambient_sound: gameplay::mobs::ambient::play_ambient_sound,
    summon_mob_raw: gameplay::mobs::summon_mob_raw,
    set_mob_age_synced: gameplay::mobs::set_age_synced,
    spawn_crystal: gameplay::mobs::crystal::spawn_crystal,
    crystal_set_show_bottom: gameplay::mobs::crystal::set_show_bottom,
    apply_instant_mob: gameplay::mobs::apply_instant_mob,
    apply_effect_to: gameplay::mobs::apply_effect_to,
    push_mob_shared_flags_meta: gameplay::mobs::push_shared_flags_meta,
    hurt_mob_equipment: gameplay::mobs::hurt_mob_equipment,
    breeze_deflect_entity_hit: gameplay::mobs::breeze::deflect_entity_hit,
    axolotl_rehydrate: gameplay::mobs::axolotl::rehydrate,
    controlling_mob_player: |s, eid| {
        let e = s.entity_of(eid)?;
        match e.kind.type_name() {
            "minecraft:horse"
            | "minecraft:donkey"
            | "minecraft:mule"
            | "minecraft:skeleton_horse"
            | "minecraft:zombie_horse"
            | "minecraft:llama"
            | "minecraft:trader_llama"
            | "minecraft:camel"
            | "minecraft:camel_husk" => gameplay::mobs::horse::controlling_player_rider(s, eid),
            "minecraft:pig" | "minecraft:strider" => {
                gameplay::mobs::steer::controlling_player_rider(s, eid)
            }
            "minecraft:happy_ghast" => gameplay::mobs::happy_ghast::controlling_player(s, eid),
            _ if gameplay::mobs::nautilus::is_nautilus_family(s, eid) => {
                gameplay::mobs::nautilus::controlling_player(s, eid)
            }
            _ => None,
        }
    },
    load_mob_from_bucket: |s, eid, stack| {
        if let Some(e) = s.entity_of_mut(eid)
            && let EntData::Mob(m) = &mut e.data
        {
            gameplay::mobs::water::apply_variant_components(m, stack);
        }
        if let Some(DataComponent::Nbt(Tag::Compound(tag))) =
            stack.patch.get(mc_data::components::BUCKET_ENTITY_DATA)
        {
            gameplay::mobs::water::load_from_bucket_tag(s, eid, tag);
        }
        if let Some(DataComponent::SulfurCubeContent(template)) =
            stack.patch.get(mc_data::components::SULFUR_CUBE_CONTENT)
        {
            gameplay::mobs::sulfur_cube::set_sulfur_cube_content(s, eid, template);
        }
    },
    food_on_a_stick_use: gameplay::mobs::steer::food_on_a_stick_use,
    lightning_mob_convert: |s, eid, bolt_uuid| {
        let Some((creeper, villager, pig, mooshroom)) =
            s.entity_of(eid).and_then(|e| match &e.data {
                EntData::Mob(mob) => Some((
                    matches!(mob.variant, MobVariant::Creeper { .. }),
                    matches!(mob.variant, MobVariant::Villager { .. }),
                    matches!(mob.variant, MobVariant::Pig { .. }),
                    matches!(mob.variant, MobVariant::Mooshroom { .. }),
                )),
                _ => None,
            })
        else {
            return false;
        };
        if creeper {
            gameplay::mobs::creeper::thunder_hit(s, eid);
        }
        if villager && gameplay::mobs::villagers::thunder_hit(s, eid) {
            return true;
        }
        if pig && gameplay::mobs::pig_thunder_hit(s, eid) {
            return true;
        }
        if mooshroom {
            if let Some(bolt_uuid) = bolt_uuid {
                gameplay::mobs::mooshroom_thunder_hit(s, eid, bolt_uuid);
            }
            return true;
        }
        false
    },
    mob_block_event: |s, event| match event {
        MobBlockEvent::PiglinAnger {
            player_id,
            opened_container,
        } => {
            gameplay::mobs::piglin::anger_nearby_piglins(s, player_id, opened_container);
            true
        }
        MobBlockEvent::VillagerRingBell { level, pos } => {
            gameplay::mobs::villagers::ring_bell(s, level, pos);
            true
        }
        MobBlockEvent::VillagerKickOutOfBed { level, pos } => {
            gameplay::mobs::villagers::kick_villager_out_of_bed(s, level, pos)
        }
        MobBlockEvent::WitherCheckSpawn { level, pos } => {
            gameplay::mobs::wither::check_spawn(s, level, pos)
        }
        MobBlockEvent::WitherCanSpawn { level, pos } => {
            gameplay::mobs::wither::can_spawn_mob(s, level, pos)
        }
        MobBlockEvent::CopperGolemChestBlocked { level, pos } => {
            gameplay::mobs::copper_golem::is_chest_blocked(s, level, pos)
        }
        MobBlockEvent::AllayJukeboxEvent {
            level,
            pos,
            playing,
        } => {
            gameplay::mobs::allay::jukebox_event(s, level, pos, playing);
            true
        }
        MobBlockEvent::WardenSweepVibrations { level } => {
            gameplay::mobs::warden::sweep_vibration_listeners(s, level);
            true
        }
        MobBlockEvent::WardenShriekerResponse { level, response } => {
            gameplay::mobs::warden::shrieker_response(s, level, response);
            true
        }
        MobBlockEvent::HappyGhastPassengerAdded { vehicle } => {
            gameplay::mobs::happy_ghast::on_passenger_added(s, vehicle);
            true
        }
        MobBlockEvent::HappyGhastPassengerRemoved { vehicle } => {
            gameplay::mobs::happy_ghast::on_passenger_removed(s, vehicle);
            true
        }
        MobBlockEvent::EndFightTryRespawn { level } => {
            gameplay::end_fight::try_respawn(s, level);
            true
        }
    },
    mob_dispenser_op: |s, op| match op {
        MobDispenserOp::BeehiveReleaseForBottle { level, pos } => {
            gameplay::beehive::release_full_hive_for_bottle(s, level, pos)
        }
        MobDispenserOp::BeehiveShear { level, pos, tool } => {
            gameplay::beehive::shear_full_hive(s, level, pos, tool)
        }
        MobDispenserOp::ShearMobInCell { level, cell, tool } => {
            gameplay::mobs::interact::shear_mob_in_cell(s, level, cell, tool)
        }
        MobDispenserOp::BrushArmadillo { eid } => {
            gameplay::mobs::misc::brush_armadillo(s, eid, None)
        }
        MobDispenserOp::SulfurCubeEquipItem { eid, stack } => {
            gameplay::mobs::sulfur_cube::equip_item(s, eid, stack)
        }
        MobDispenserOp::SulfurCubeCanExplode { eid } => s.entity_of(eid).is_some_and(|e| {
            matches!(
                &e.data,
                EntData::Mob(m) if gameplay::mobs::sulfur_cube::can_explode(m)
            )
        }),
        MobDispenserOp::SulfurCubePrimeTime { eid, imminent } => {
            gameplay::mobs::sulfur_cube::prime_time(s, eid, imminent)
        }
        MobDispenserOp::HorseEquipDispensedChest { eid } => {
            gameplay::mobs::horse::equip_dispensed_chest(s, eid)
        }
    },
    beehive_use: gameplay::beehive::use_beehive,
    beehive_on_player_destroy: gameplay::beehive::on_player_destroy,
    creaking_heart_on_damaged_removal: gameplay::creaking_heart::on_damaged_removal,
    merchant_still_valid: gameplay::merchant::still_valid,
    merchant_apply_menu_events: |s, player_id| {
        let _ = gameplay::merchant::apply_menu_events(s, player_id);
    },
    spawner_category_is_friendly: gameplay::spawning::category_is_friendly,
    spawner_effective_sky_brightness: gameplay::spawning::effective_sky_brightness,
    spawner_check_spawn_rules: |s, level, type_id, pos, random| {
        gameplay::spawning::spawner_check_spawn_rules(s, level, type_id, pos, random)
    },
    spawner_check_instance_and_obstruction: |s, level, type_id, block_pos, spawn_pos, check_instance| {
        (!check_instance
            || gameplay::spawning::mob_instance_check_spawn_rules(s, level, type_id, block_pos))
            && gameplay::spawning::check_spawn_obstruction(s, level, type_id, spawn_pos)
    },
};
