//! Server-side virtual players (PvP bots) controlled through `beichenmc:bot@0.1.0`.
//!
//! A virtual player is a real [`Player`] in `Server::players` backed by a sink
//! [`beichen_net::ConnHandle`] (zero TCP socket, zero outbound packet encoding).
//! Because every combat, item-use, block-placement, shield, totem, and knockback
//! action routes through the exact same `gameplay::*` handlers real clients use,
//! bots follow 100% vanilla rules and cannot bypass cooldowns, reach, or timing.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::net::SocketAddr;

use bytes::Bytes;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_physics::{FluidMode, ShapeMode};
use mc_protocol::item::ProfileProperty;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{BlockHitResult, Encode};
use mc_rules::explosion::{DEFAULT_DAMAGE_CALCULATOR, get_seen_percent};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use beichen_net::{ConnHandle, ConnId, Profile};
use beichen_player::{BotInput, ClientOptions, KeepAliveState, Player, TrackingView, pose, shared_flags};

use crate::entity::store::PhysicsWorld;
use crate::entity::TrackedEntity;
use crate::gameplay::{blocks, combat, health, inventory, items};
use crate::level::LevelId;
use crate::player::conn::ConnExt;
use crate::server::Server;

pub use beichen_state::hooks::{
    BotCombatState as CombatState, BotNearbyEntity as NearbyEntity, BotRaycastHit as RaycastHit,
};

/// Deterministic offline-style v3 UUID for a bot name (`OfflinePlayer:<name>`).
pub fn bot_uuid_for_name(name: &str) -> Uuid {
    let input = format!("OfflinePlayer:{name}");
    Uuid::new_v3(&Uuid::NAMESPACE_OID, input.as_bytes())
}

/// Spawn a server-side virtual player (bot) in `level` at `pos`.
/// Returns `(eid, uuid)` on success.
#[allow(clippy::too_many_arguments)]
pub fn spawn_bot(
    server: &mut Server,
    name: String,
    uuid_override: Option<Uuid>,
    skin_value: Option<String>,
    skin_signature: Option<String>,
    level: LevelId,
    pos: Vec3,
    yaw: f32,
    pitch: f32,
) -> Option<(i32, Uuid)> {
    let clean_name: String = name.chars().take(16).collect();
    if clean_name.is_empty() {
        return None;
    }
    let uuid = uuid_override.unwrap_or_else(|| bot_uuid_for_name(&clean_name));
    // Reject duplicate UUID or duplicate online name.
    if server.0.players.player_uuid_index.contains_key(&uuid)
        || server
            .0
            .players
            .player_name_index
            .contains_key(&clean_name.to_ascii_lowercase())
    {
        return None;
    }

    let eid = server.alloc_eid();
    let conn_id: ConnId = server.alloc_bot_conn_id();
    let handle = ConnHandle::sink(conn_id, uuid, clean_name.clone());
    handle
        .compression
        .store(server.0.core.config.compression_threshold, std::sync::atomic::Ordering::Relaxed);

    let mut properties = Vec::new();
    if let Some(val) = skin_value {
        if !val.is_empty() {
            properties.push(ProfileProperty {
                name: "textures".to_string(),
                value: val,
                signature: skin_signature.filter(|s| !s.is_empty()),
            });
        }
    }

    let identity = Profile {
        uuid,
        name: clean_name.clone(),
        properties,
        address: SocketAddr::from(([127, 0, 0, 1], 0)),
    };

    let mut random = mc_random::GameRng::stream(server.rng_base(), eid as u64);
    let enchantment_seed = random.next_int(i32::MAX);
    let yaw = crate::player::movement::wrap_degrees(yaw);
    let pitch = crate::player::movement::wrap_degrees(pitch).clamp(-90.0, 90.0);

    let chunk = ChunkPos::new((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4);
    let mut player = Player {
        conn: handle,
        conn_id,
        identity: identity.clone(),
        eid,
        random,
        pos,
        level,
        last_death_location: None,
        y_rot: yaw,
        x_rot: pitch,
        on_ground: true,
        horizontal_collision: false,
        delta: Vec3::default(),
        expected_dist: Vec3::default(),
        is_flying: false,
        may_fly: None,
        fly_speed: 0.05,
        awaiting_teleport: 0,
        awaiting_pos: None,
        awaiting_teleport_time: 0,
        first_good: pos,
        last_good: pos,
        client_loaded: true,
        waiting_for_respawn: false,
        client_load_timeout: 0,
        burp_delay_ticks: 0,
        burp_pitch: 0.0,
        next_chat_index: 0,
        received_move_packet_count: 0,
        received_position_this_tick: false,
        known_move_packet_count: 0,
        step_contact_dy: 0.0,
        gamemode: crate::player::GAMEMODE_SURVIVAL,
        previous_gamemode: None,
        requested_view_distance: 2,
        view: TrackingView {
            center: chunk,
            view_distance: 2,
        },
        chunk_sender: Default::default(),
        view_loads: false,
        keepalive: KeepAliveState::default(),
        last_action: std::time::Instant::now(),
        inventory: beichen_player::Inventory::default(),
        ender_items: std::array::from_fn(|_| mc_protocol::item::Slot(None)),
        post_effects: Vec::new(),
        post_effects_dirty: false,
        shared_flag_bits: 0,
        pose: pose::STANDING,
        health: 20.0,
        food: 20,
        saturation: 5.0,
        last_teleport_relatives: 0,
        last_sent_health: 20.0,
        last_sent_food: 20,
        last_sent_sat_zero: false,
        xp_progress: 0.0,
        xp_level: 0,
        xp_total: 0,
        score: 0,
        hurt_marked: false,
        velocity_sync: false,
        fall_distance: 0.0,
        step: beichen_world::game_event::StepTracker::default(),
        experience_consumed: false,
        input_shift: false,
        first_tick: false,
        locator_icon: mc_protocol::packets::tracked_waypoint::WaypointIcon::null(),
        waypoint_remake: false,
        last_use_on: None,
        input_sprint: false,
        input_forward: false,
        input_backward: false,
        input_left: false,
        input_right: false,
        input_jump: false,
        declared_input: None,
        ac_pending_move: None,
        ac_move_colliders: Vec::new(),
        ac_seen_client_tick_end: false,
        last_vehicle: None,
        active_location: Vec::new(),
        attr_inputs: None,
        last_block_pos: None,
        vehicle_first_good: pos,
        vehicle_last_good: pos,
        vehicle_position_last_reset_at: 0,
        client_is_floating: false,
        above_ground_tick_count: 0,
        client_vehicle_is_floating: false,
        above_ground_vehicle_tick_count: 0,
        vehicle: None,
        passengers: Vec::new(),
        boarding_cooldown: 0,
        chat_spam_count: 0,
        command_spam_count: 0,
        drop_throttle: beichen_player::conn::TickThrottler::new(20, 1480),
        locale: "en_us".to_string(),
        model_customisation: 0x7f, // all skin layers enabled (cape, jacket, sleeves, pants, hat)
        main_hand: 1,              // right hand
        client_options: ClientOptions {
            view_distance: 2,
            chat_visibility: 0,
            chat_colors: true,
            text_filtering: false,
            allows_listing: true,
            particle_status: 0,
        },
        plugin_channels: Default::default(),
        handshake: beichen_net::Handshake {
            host: String::new(),
            port: 0,
            protocol_version: mc_data::PROTOCOL_VERSION,
        },
        hidden_entities: Default::default(),
        hidden_tab_entries: Default::default(),
        skin_hidden: false,
        skin_mask_bypass: false,
        hidden_by_default: false,
        container_silent_viewers: None,
        hidden_command_paths: Vec::new(),
        brand: Some("beichen-bot".to_string()),
        last_sent_tick: 0,
        moved_chunk: false,
        op_level: 0,
        perms: None,
        meta_dirty: true,
        meta_shadow: Default::default(),
        equipment_dirty: true,
        equipment_changed: [true; 6],
        last_equipment: Default::default(),
        open_menu: None,
        container_counter: 1,
        enchantment_seed,
        effects: Default::default(),
        raid_omen_position: None,
        attributes: mc_rules::attributes::AttributeMap::player(),
        food_data: mc_rules::food::FoodData::default(),
        exhaustion: 0.0,
        absorption: 0.0,
        dead: false,
        disconnected: false,
        tick_count: 0,
        damage_cooldown_time: 0,
        last_hurt: 0.0,
        air_supply: 300,
        drowning_ticks: 0,
        effect_particles_shadow: Some((Vec::new(), false)),
        crystal_sound_intensity: 0.0,
        last_crystal_sound_tick: 0,
        fire_ticks: 0,
        ticks_frozen: 0,
        is_in_powder_snow: false,
        stuck_speed_multiplier: Vec3::default(),
        xp_pickup_delay: 0,
        game_ticks: 0,
        destroying: None,
        destroy_start_tick: 0,
        delayed_destroy: None,
        last_sent_destroy_state: -1,
        destroy_direction: 0,
        xp_dirty: false,
        last_level_up_tick: 0,
        pending_level_up_volume: None,
        meta_queue: Vec::new(),
        stuck: Default::default(),
        last_fall_distance: 0.0,
        last_hurt_fall_distance: 0.0,
        combat: Default::default(),
        last_hurt_by_mob: None,
        last_hurt_mob: None,
        last_damage: None,
        last_climbable: None,
        craft_grid: Default::default(),
        craft_result: Default::default(),
        respawn_point: None,
        sleeping_pos: None,
        sleep_timer: 0,
        stats: beichen_world::stats::ServerStatsCounter::default(),
        use_item_stack: None,
        living_flags: 0,
        use_item_hand: 0,
        use_item_remaining: 0,
        block_changed_ack_pending: -1,
        item_cooldowns: std::collections::HashMap::new(),
        attack_strength_ticks: 100,
        swing_state: Default::default(),
        auto_spin_attack_ticks: 0,
        auto_spin_attack_dmg: 0.0,
        auto_spin_attack_stack: None,
        impulse_impact: None,
        impulse_grace: 0,
        auto_spin_prev_pos: pos,
        fall_fly_ticks: 0,
        camera: None,
        last_known_speed: Vec3::default(),
        last_known_position: None,
        recent_kinetic_enemies: std::collections::HashMap::new(),
        last_mainhand_item: None,
        use_item_duration: 0,
        portal_cooldown: 0,
        portal_process: None,
        seen_credits: false,
        won_game: false,
        spawn_extra_particles_on_fall: false,
        edge_tcp_telemetry: None,
        edge_client_meta: None,
        ac_ping_seq: 0,
        ac_pending_pings: std::collections::VecDeque::new(),
        fishing: None,
        health_score: None,
        entered_nether_position: None,
        starting_to_fall_position: None,
        entered_lava_on_vehicle_position: None,
        current_explosion_impact_pos: None,
        current_explosion_cause: None,
        levitation_start_pos: None,
        levitation_start_time: 0,
        warden_spawn_tracker: Default::default(),
        shoulder_entity_left: None,
        shoulder_entity_right: None,
        time_entity_sat_on_shoulder: 0,
        tablist_name: None,
        chat_name: None,
        advancement_name: None,
        advancement_guest: None,
        tags: Vec::new(),
        is_bot: true,
        forced_pose: None,
        respawn_chunk_wait: None,
        bot_input: BotInput {
            yaw,
            pitch,
            ..Default::default()
        },
        bot_jump_cooldown: 0,
    };

    // Respect hidden-by-default flags if any plugin set them.
    let newcomer_hidden = server.0.players.hidden_by_default.contains(&uuid);
    player.hidden_by_default = newcomer_hidden;
    if newcomer_hidden {
        for other in server.0.players.players.values_mut() {
            other.hidden_entities.insert(eid);
            other.hidden_tab_entries.insert(eid);
        }
    }

    // Tell existing human players about the bot's PlayerInfo entry (required
    // by the Minecraft client before spawning a Player entity).
    let mut info_body = Vec::with_capacity(64);
    wp::PlayerInfoUpdate {
        actions: crate::server::info_add_actions_pub(),
        entries: vec![crate::server::info_entry_add_pub(&player)],
    }
    .encode(&mut info_body);
    let add_shared = Bytes::from(info_body);
    if !newcomer_hidden {
        for other in server.0.players.players.values() {
            if !other.is_bot {
                other
                    .conn
                    .send_shared(wp::PlayerInfoUpdate::ID, add_shared.clone());
            }
        }
    }

    // Register in entity tracker so human viewers spawn and track the bot.
    let mut tracked = TrackedEntity::new(
        eid,
        crate::server::player_type_id_pub(),
        "minecraft:player",
        pos,
        level,
    );
    tracked.range = crate::gameplay::entities::tracking_range_for_knobs(
        server.level_knobs(level),
        "minecraft:player",
    );
    tracked.enable_stepped();
    tracked.init_from_entity(
        player.pos,
        player.y_rot,
        player.x_rot,
        player.y_rot,
        player.on_ground,
        player.delta,
        beichen_player::entity::track_deltas_for("minecraft:player"),
    );
    server.0.players.tracker.tracked.insert(eid, tracked);
    server.0.players.tracker.mark_dirty(eid);
    server.0.players.conn_eid.insert(conn_id, eid);
    server.0.players.player_uuid_index.insert(uuid, eid);
    server
        .0
        .players
        .player_name_index
        .entry(clean_name.to_ascii_lowercase())
        .or_default()
        .push(eid);
    player.queue_client_model_options();
    server.0.players.players.insert(eid, player);
    server.0.players.bot_count += 1;
    server.level_mut(level).player_order.insert(eid);
    server.mob_ai_players_changed();
    crate::gameplay::waypoints::on_join(server, eid);

    tracing::info!(bot = %clean_name, eid, "spawned virtual PvP bot");
    Some((eid, uuid))
}

/// Despawn a virtual player bot cleanly.
pub fn despawn_bot(server: &mut Server, eid: i32) -> bool {
    let Some((is_bot, conn_id)) = server.0.players.players.get(&eid).map(|p| (p.is_bot, p.conn_id)) else {
        return false;
    };
    if !is_bot {
        return false;
    }
    server.remove_player(conn_id, eid);
    true
}

/// Vanilla server-side movement physics tick for a virtual player bot.
///
/// Mirrors `LivingEntity.aiStep` + `LivingEntity.travel` + `Entity.move` using
/// `mc_physics::collide`, handling ground/air acceleration, sprint-jumping,
/// sneaking, item-use slowdown, water swimming, cobweb drag, gravity,
/// knockback velocity integration, and fall distance / landing damage.
pub fn bot_physics_tick(server: &mut Server, eid: i32) {
    let snap = {
        let Some(p) = server.0.players.players.get_mut(&eid) else {
            return;
        };
        if !p.is_bot || p.dead || p.gamemode == crate::player::GAMEMODE_SPECTATOR {
            return;
        }
        if p.bot_jump_cooldown > 0 {
            p.bot_jump_cooldown -= 1;
        }

        let input = p.bot_input;
        let yaw = crate::player::movement::wrap_degrees(input.yaw);
        let pitch = crate::player::movement::wrap_degrees(input.pitch).clamp(-90.0, 90.0);
        p.y_rot = yaw;
        p.x_rot = pitch;

        let using_item = p.use_item_stack.is_some();
        let sneak = input.sneak;
        let can_sprint = input.sprint
            && input.forward > 0.1
            && !sneak
            && !using_item
            && p.food > 6;

        let mut flags = p.shared_flag_bits;
        if sneak {
            flags |= shared_flags::SHIFT;
        } else {
            flags &= !shared_flags::SHIFT;
        }
        if can_sprint {
            flags |= shared_flags::SPRINTING;
        } else {
            flags &= !shared_flags::SPRINTING;
        }
        if flags != p.shared_flag_bits {
            p.shared_flag_bits = flags;
            p.meta_dirty = true;
        }
        p.input_shift = sneak;
        p.input_sprint = can_sprint;
        p.input_forward = input.forward > 0.1;
        p.input_backward = input.forward < -0.1;
        p.input_left = input.strafe > 0.1;
        p.input_right = input.strafe < -0.1;
        p.input_jump = input.jump;

        let new_pose = if sneak {
            pose::CROUCHING
        } else {
            pose::STANDING
        };
        if p.pose != new_pose {
            p.pose = new_pose;
            p.meta_dirty = true;
        }

        let move_speed = p.attributes.value_now("movement_speed");
        let step_height = p.attributes.value_now("step_height").max(0.6);
        let scale = p.scale();
        let gravity = p.attributes.value_now("gravity");
        let jump_strength = p.attributes.value_now("jump_strength");
        let jump_boost = p
            .effects
            .get(&health::effect_id("minecraft:jump_boost"))
            .map(|e| (e.amplifier + 1) as f64 * 0.1)
            .unwrap_or(0.0);
        let slow_falling = p
            .effects
            .contains_key(&health::effect_id("minecraft:slow_falling"));
        let levitation = p
            .effects
            .get(&health::effect_id("minecraft:levitation"))
            .map(|e| e.amplifier);

        (
            p.level,
            p.pos,
            p.delta,
            p.on_ground,
            p.pose,
            p.fall_distance,
            p.bot_jump_cooldown,
            yaw,
            input,
            can_sprint,
            sneak,
            using_item,
            move_speed,
            step_height,
            scale,
            gravity,
            jump_strength + jump_boost,
            slow_falling,
            levitation,
        )
    };

    let (
        level_id,
        pos,
        mut vel,
        was_on_ground,
        pose_id,
        fall_distance,
        jump_cd,
        yaw,
        input,
        sprinting,
        sneaking,
        using_item,
        base_speed,
        step_height,
        scale,
        grav_attr,
        jump_vel,
        slow_falling,
        levitation,
    ) = snap;

    // Inspect surrounding fluid / cobweb / ground friction.
    let (in_water, in_lava, in_cobweb, ground_friction, actual_move, v_collided, h_collided) = {
        let world = &server.level(level_id).world;
        let getter = PhysicsWorld { world };
        let feet_bp = BlockPos::new(
            pos.x.floor() as i32,
            pos.y.floor() as i32,
            pos.z.floor() as i32,
        );
        let head_bp = BlockPos::new(feet_bp.x, (pos.y + 1.0).floor() as i32, feet_bp.z);
        let feet_st = world.block_state(feet_bp);
        let head_st = world.block_state(head_bp);

        let is_water = |s: mc_data::block::BlockState| {
            let n = s.block().name();
            n == "minecraft:water" || n == "minecraft:bubble_column"
        };
        let is_lava = |s: mc_data::block::BlockState| s.block().name() == "minecraft:lava";
        let in_water = is_water(feet_st) || is_water(head_st);
        let in_lava = is_lava(feet_st) || is_lava(head_st);
        let in_cobweb =
            feet_st.block().name() == "minecraft:cobweb" || head_st.block().name() == "minecraft:cobweb";

        // Collapse tiny vanilla epsilon components.
        if vel.x.abs() < 0.003 {
            vel.x = 0.0;
        }
        if vel.y.abs() < 0.003 {
            vel.y = 0.0;
        }
        if vel.z.abs() < 0.003 {
            vel.z = 0.0;
        }

        // Jump impulse.
        let mut jumped = false;
        if input.jump && jump_cd == 0 {
            if in_water || in_lava {
                vel.y += 0.04;
            } else if was_on_ground {
                vel.y = jump_vel;
                if sprinting {
                    let rad = (yaw as f64).to_radians();
                    vel.x -= rad.sin() * 0.2;
                    vel.z += rad.cos() * 0.2;
                }
                jumped = true;
            }
        }
        let _ = jumped;

        // Movement input scaling (sneaking 0.3x, item-use 0.2x).
        let mut fwd = input.forward.clamp(-1.0, 1.0) as f64;
        let mut strf = input.strafe.clamp(-1.0, 1.0) as f64;
        if sneaking {
            fwd *= 0.3;
            strf *= 0.3;
        }
        if using_item {
            fwd *= 0.2;
            strf *= 0.2;
        }

        // Block friction under feet.
        let block_fric = if was_on_ground {
            mc_physics::fluid::block_friction(pos, &getter) as f64
        } else {
            1.0
        };
        let friction = block_fric * 0.91;

        // Apply sprint speed boost if not already reflected by attribute (vanilla +30%).
        let eff_speed = if sprinting && base_speed < 0.12 {
            base_speed * 1.3
        } else {
            base_speed
        };

        let accel = if in_water || in_lava {
            0.02
        } else if was_on_ground {
            let f3 = block_fric * block_fric * block_fric;
            eff_speed * (0.21600002 / f3.max(0.01))
        } else if sprinting {
            0.026
        } else {
            0.02
        };

        // Vanilla `Entity.moveRelative(accel, (strafe, 0, forward))`.
        let mag_sq = strf * strf + fwd * fwd;
        if mag_sq >= 1.0e-7 {
            let scale = if mag_sq > 1.0 {
                accel / mag_sq.sqrt()
            } else {
                accel
            };
            let sx = strf * scale;
            let sz = fwd * scale;
            let rad = (yaw as f64).to_radians();
            let sin_y = rad.sin();
            let cos_y = rad.cos();
            vel.x += sx * cos_y - sz * sin_y;
            vel.z += sz * cos_y + sx * sin_y;
        }

        // Cobweb stuck multiplier (`WebBlock.entityInside`).
        if in_cobweb {
            vel.x *= 0.25;
            vel.y *= 0.05;
            vel.z *= 0.25;
        }

        // Collide AABB against blocks with step-up.
        let aabb = crate::player::movement::player_box_scaled(pose_id, pos, scale);
        let mut ctx = mc_physics::EntityCtx::moving(pos.y, sneaking);
        ctx.fall_distance = fall_distance;
        let (actual, _) = mc_physics::collide(
            aabb,
            vel,
            step_height as f32,
            was_on_ground,
            &getter,
            &[],
            Some(ctx),
        );

        let v_collided = (vel.y - actual.y).abs() > 1.0e-7;
        let h_collided = (vel.x - actual.x).abs() > 1.0e-7 || (vel.z - actual.z).abs() > 1.0e-7;

        (
            in_water,
            in_lava,
            in_cobweb,
            friction,
            actual,
            v_collided,
            h_collided,
        )
    };

    let new_pos = Vec3::new(
        pos.x + actual_move.x,
        pos.y + actual_move.y,
        pos.z + actual_move.z,
    );
    let on_ground = v_collided && vel.y < 0.0;

    // Post-collision velocity normalization + gravity + drag.
    let mut next_vx = if (vel.x - actual_move.x).abs() > 1.0e-7 {
        0.0
    } else {
        vel.x
    };
    let mut next_vz = if (vel.z - actual_move.z).abs() > 1.0e-7 {
        0.0
    } else {
        vel.z
    };
    let mut next_vy = if v_collided { 0.0 } else { vel.y };

    if in_water {
        next_vx *= 0.8;
        next_vz *= 0.8;
        next_vy = (next_vy - 0.02) * 0.8;
    } else if in_lava {
        next_vx *= 0.5;
        next_vz *= 0.5;
        next_vy = (next_vy - 0.02) * 0.5;
    } else {
        let grav = mc_rules::effects::effective_gravity(grav_attr, next_vy <= 0.0, slow_falling);
        next_vy = levitation
            .map(|a| mc_rules::effects::levitation_delta_y(next_vy, a))
            .unwrap_or(next_vy - grav)
            * 0.98;
        next_vx *= ground_friction;
        next_vz *= ground_friction;
    }

    let old_chunk = ChunkPos::new((pos.x.floor() as i32) >> 4, (pos.z.floor() as i32) >> 4);
    let new_chunk = ChunkPos::new(
        (new_pos.x.floor() as i32) >> 4,
        (new_pos.z.floor() as i32) >> 4,
    );

    if let Some(tr) = server.0.players.tracker.tracked.get_mut(&eid) {
        tr.record_movement(actual_move);
    }

    let mut landed_fall = false;
    let mut bot_level = None;
    if let Some(p) = server.0.players.players.get_mut(&eid) {
        bot_level = Some(p.level);
        p.pos = new_pos;
        p.on_ground = on_ground;
        p.horizontal_collision = h_collided;
        p.delta = Vec3::new(next_vx, next_vy, next_vz);
        p.last_known_speed = actual_move;
        p.last_known_position = Some(pos);
        p.first_good = new_pos;
        p.last_good = new_pos;
        if was_on_ground && !on_ground && actual_move.y > 0.0 {
            p.bot_jump_cooldown = 2;
        }

        // Fall distance accumulation (used by melee crits, mace smash, and fall damage).
        if in_water || in_cobweb {
            p.fall_distance = 0.0;
        } else if actual_move.y < 0.0 {
            p.fall_distance =
                mc_rules::fall::accumulate_fall_distance(p.fall_distance, actual_move.y, false);
        }
        if on_ground {
            if p.fall_distance > 0.0 {
                p.last_fall_distance = p.last_fall_distance.max(p.fall_distance);
                landed_fall = true;
            }
            p.fall_distance = 0.0;
        } else if actual_move.y > 0.0 {
            p.fall_distance = 0.0;
        }
        if in_lava && p.fire_ticks < 300 {
            p.fire_ticks = 300;
        }
        if in_water && p.fire_ticks > 0 {
            p.fire_ticks = 0;
        }
    }
    if let Some(lvl) = bot_level {
        server.0.sync_waypoint_transmitter_pos(lvl, eid, new_pos);
    }

    if old_chunk != new_chunk {
        if let Some(p) = server.0.players.players.get_mut(&eid) {
            p.view.center = new_chunk;
        }
        server.0.players.tracker.mark_dirty(eid);
    }
    let _ = landed_fall;
}

/// Resolve a bot eid by UUID or name; returns `Some(eid)` only if it is a live bot.
pub fn resolve_bot_eid(server: &Server, who: &str) -> Option<i32> {
    let eid = resolve_any_player_eid(server, who)?;
    server
        .0
        .players
        .players
        .get(&eid)
        .filter(|p| p.is_bot)
        .map(|_| eid)
}

/// Resolve any online player or bot eid by hyphenated UUID or case-insensitive name.
pub fn resolve_any_player_eid(server: &Server, who: &str) -> Option<i32> {
    if let Ok(uuid) = Uuid::parse_str(who) {
        if let Some(&eid) = server.0.players.player_uuid_index.get(&uuid) {
            return Some(eid);
        }
    }
    server
        .0
        .players
        .player_name_index
        .get(&who.to_ascii_lowercase())
        .and_then(|ids| ids.first().copied())
}

pub fn set_bot_input(server: &mut Server, bot_eid: i32, input: BotInput) -> bool {
    let Some(p) = server.0.players.players.get_mut(&bot_eid) else {
        return false;
    };
    if !p.is_bot {
        return false;
    }
    p.bot_input = input;
    p.y_rot = crate::player::movement::wrap_degrees(input.yaw);
    p.x_rot = crate::player::movement::wrap_degrees(input.pitch).clamp(-90.0, 90.0);
    true
}

pub fn bot_attack(server: &mut Server, bot_eid: i32, target_eid: i32) -> bool {
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot || p.dead {
        return false;
    }
    server.with_acting(bot_eid, |s| {
        combat::handle_attack(s, bot_eid, target_eid);
        // Broadcast main-hand swing animation so human viewers see every swing.
        combat::swing_animate(
            s,
            bot_eid,
            combat::MAIN_HAND,
            mc_rules::spear::AttackAnimation::DEFAULT,
            false,
        );
    });
    true
}

pub fn bot_use_item(server: &mut Server, bot_eid: i32, hand: u8) -> bool {
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot || p.dead {
        return false;
    }
    let h = if hand == 0 { 0 } else { 1 };
    server.with_acting(bot_eid, |s| {
        items::handle_use_item(s, bot_eid, h, 0);
    });
    true
}

pub fn bot_release_use_item(server: &mut Server, bot_eid: i32) -> bool {
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot || p.dead {
        return false;
    }
    server.with_acting(bot_eid, |s| {
        items::handle_release_use_item(s, bot_eid);
    });
    true
}

pub fn bot_use_item_on(
    server: &mut Server,
    bot_eid: i32,
    pos: BlockPos,
    face: u8,
    hit: Vec3,
    hand: u8,
) -> bool {
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot || p.dead {
        return false;
    }
    // Convert world-space hit point into vanilla block-local cursor coordinates (0.0..=1.0).
    let local_x = if (-0.5..=1.5).contains(&hit.x) && pos.x.abs() > 2 {
        hit.x
    } else {
        hit.x - pos.x as f64
    };
    let local_y = if (-0.5..=1.5).contains(&hit.y) && pos.y.abs() > 2 {
        hit.y
    } else {
        hit.y - pos.y as f64
    };
    let local_z = if (-0.5..=1.5).contains(&hit.z) && pos.z.abs() > 2 {
        hit.z
    } else {
        hit.z - pos.z as f64
    };
    let bhr = BlockHitResult {
        pos,
        direction: face.min(5),
        cursor: Vec3::new(
            local_x.clamp(0.0, 1.0),
            local_y.clamp(0.0, 1.0),
            local_z.clamp(0.0, 1.0),
        ),
        inside: false,
        world_border_hit: false,
    };
    let h = if hand == 0 { 0 } else { 1 };
    server.with_acting(bot_eid, |s| {
        blocks::handle_use_item_on(s, bot_eid, bhr, 0, h);
    });
    true
}

pub fn bot_select_slot(server: &mut Server, bot_eid: i32, slot: u8) -> bool {
    if slot >= 9 {
        return false;
    }
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot {
        return false;
    }
    inventory::handle_set_carried_item(server, bot_eid, slot as i16);
    true
}

pub fn bot_swap_offhand(server: &mut Server, bot_eid: i32) -> bool {
    let Some(p) = server.0.players.players.get(&bot_eid) else {
        return false;
    };
    if !p.is_bot || p.dead {
        return false;
    }
    inventory::handle_swap_offhand(server, bot_eid);
    true
}

pub fn bot_swap_slots(server: &mut Server, bot_eid: i32, slot_a: u8, slot_b: u8) -> bool {
    let (a, b) = (slot_a as usize, slot_b as usize);
    if a >= 46 || b >= 46 {
        return false;
    }
    let Some(p) = server.0.players.players.get_mut(&bot_eid) else {
        return false;
    };
    if !p.is_bot {
        return false;
    }
    p.inventory.slots.swap(a, b);
    p.equipment_dirty = true;
    p.equipment_changed = [true; 6];
    health::refresh_attributes(server, bot_eid);
    true
}

pub fn combat_state(server: &Server, eid: i32) -> Option<CombatState> {
    let p = server.0.players.players.get(&eid)?;
    let world_name = server.level(p.level).dimension.to_string();
    let feet_bp = BlockPos::new(
        p.pos.x.floor() as i32,
        p.pos.y.floor() as i32,
        p.pos.z.floor() as i32,
    );
    let feet_st = server.level(p.level).world.block_state(feet_bp);
    let in_water = feet_st.block().name() == "minecraft:water";
    let in_cobweb = feet_st.block().name() == "minecraft:cobweb";

    let attack_speed = p.attributes.value_now("attack_speed");
    let attack_strength =
        mc_rules::attack::attack_strength_scale(p.attack_strength_ticks, attack_speed);
    let using_ticks = if p.use_item_stack.is_some() {
        (p.use_item_duration - p.use_item_remaining).max(0)
    } else {
        0
    };
    let using_item = p
        .use_item_stack
        .as_ref()
        .map(|s| s.item.name().to_string())
        .unwrap_or_default();
    let is_blocking_shield = using_item == "minecraft:shield" && using_ticks >= 5;
    let shield_cooldown = p
        .item_cooldowns
        .get("minecraft:shield")
        .copied()
        .unwrap_or(0);
    let main_hand_item = p.inventory.slots[p.inventory.selected_flat()]
        .0
        .as_ref()
        .map(|s| s.item.name().to_string())
        .unwrap_or_default();
    let off_hand_item = p.inventory.slots[45]
        .0
        .as_ref()
        .map(|s| s.item.name().to_string())
        .unwrap_or_default();

    Some(CombatState {
        eid: p.eid,
        uuid: p.identity.uuid,
        name: p.identity.name.clone(),
        is_bot: p.is_bot,
        world: world_name,
        pos: p.pos,
        vel: p.delta,
        yaw: p.y_rot,
        pitch: p.x_rot,
        health: p.health,
        max_health: p.attributes.value_now("max_health") as f32,
        absorption: p.absorption,
        food: p.food,
        on_ground: p.on_ground,
        in_water,
        in_cobweb,
        is_sprinting: (p.shared_flag_bits & shared_flags::SPRINTING) != 0,
        is_sneaking: (p.shared_flag_bits & shared_flags::SHIFT) != 0,
        is_dead: p.dead,
        fall_distance: p.fall_distance,
        fire_ticks: p.fire_ticks,
        hurt_cooldown: p.damage_cooldown_time,
        attack_strength,
        is_using_item: p.use_item_stack.is_some(),
        using_item,
        using_ticks,
        is_blocking_shield,
        shield_cooldown,
        selected_slot: p.inventory.selected as u8,
        main_hand_item,
        off_hand_item,
    })
}

pub fn nearby_entities(
    server: &Server,
    level: LevelId,
    center: Vec3,
    radius: f64,
) -> Vec<NearbyEntity> {
    let r2 = radius * radius;
    let mut out = Vec::with_capacity(16);

    for p in server.0.players.players.values() {
        if p.level != level || p.dead {
            continue;
        }
        let dx = p.pos.x - center.x;
        let dy = p.pos.y - center.y;
        let dz = p.pos.z - center.z;
        if dx * dx + dy * dy + dz * dz <= r2 {
            out.push(NearbyEntity {
                eid: p.eid,
                kind: "minecraft:player".to_string(),
                pos: p.pos,
                vel: p.delta,
                is_player: true,
                is_bot: p.is_bot,
                uuid: p.identity.uuid.hyphenated().to_string(),
            });
        }
    }

    for ent in server.level(level).entities.iter() {
        if ent.removed {
            continue;
        }
        let kind = ent.kind.type_name();
        if !matches!(
            kind,
            "minecraft:end_crystal"
                | "minecraft:arrow"
                | "minecraft:spectral_arrow"
                | "minecraft:ender_pearl"
                | "minecraft:wind_charge"
                | "minecraft:breeze_wind_charge"
                | "minecraft:splash_potion"
                | "minecraft:fireball"
                | "minecraft:small_fireball"
                | "minecraft:tnt"
        ) {
            continue;
        }
        let pos = ent.feet_pos();
        let dx = pos.x - center.x;
        let dy = pos.y - center.y;
        let dz = pos.z - center.z;
        if dx * dx + dy * dy + dz * dz <= r2 {
            out.push(NearbyEntity {
                eid: ent.eid,
                kind: kind.to_string(),
                pos,
                vel: ent.vel,
                is_player: false,
                is_bot: false,
                uuid: String::new(),
            });
        }
    }
    out
}

pub fn raycast(
    server: &Server,
    level: LevelId,
    origin: Vec3,
    dir: Vec3,
    max_dist: f64,
) -> Option<RaycastHit> {
    let len = (dir.x * dir.x + dir.y * dir.y + dir.z * dir.z).sqrt();
    if len < 1.0e-6 || max_dist <= 0.0 {
        return None;
    }
    let scale = max_dist.min(128.0) / len;
    let to = Vec3::new(
        origin.x + dir.x * scale,
        origin.y + dir.y * scale,
        origin.z + dir.z * scale,
    );
    let world = &server.level(level).world;
    let getter = PhysicsWorld { world };
    let hit = mc_physics::clip_blocks(origin, to, &getter, ShapeMode::Collider, FluidMode::None)?;
    let state = world.block_state(hit.pos);
    Some(RaycastHit {
        pos: hit.pos,
        face: hit.face as u8,
        hit: hit.location,
        block_state: state.block().name().to_string(),
    })
}

/// Estimate post-exposure, post-armor vanilla explosion damage against `target_eid`.
pub fn estimate_explosion_damage(
    server: &Server,
    level: LevelId,
    center: Vec3,
    power: f32,
    target_eid: i32,
) -> f32 {
    let Some(p) = server.0.players.players.get(&target_eid) else {
        return 0.0;
    };
    if p.level != level || p.dead || p.gamemode == crate::player::GAMEMODE_CREATIVE {
        return 0.0;
    }
    let double_r = (power * 2.0) as f64;
    let dist = ((p.pos.x - center.x).powi(2)
        + (p.pos.y - center.y).powi(2)
        + (p.pos.z - center.z).powi(2))
    .sqrt();
    if dist > double_r {
        return 0.0;
    }

    let world = &server.level(level).world;
    let getter = PhysicsWorld { world };
    let bb = p.bounding_box();
    // Ignore the source cell itself (e.g. a Respawn Anchor removes itself before
    // detonating in vanilla `RespawnAnchorBlock.explode`).
    let src_bp = BlockPos::new(
        center.x.floor() as i32,
        center.y.floor() as i32,
        center.z.floor() as i32,
    );
    let exposure = get_seen_percent(center, &bb, |from, to| {
        match mc_physics::clip_blocks(from, to, &getter, ShapeMode::Collider, FluidMode::None) {
            None => true,
            Some(hit) => hit.pos == src_bp,
        }
    });
    if exposure <= 0.0 {
        return 0.0;
    }

    let mut dmg = DEFAULT_DAMAGE_CALCULATOR.entity_damage_amount(power, dist, exposure);

    // Vanilla difficulty scaling for player-originated / world explosions.
    match server.0.core.config.difficulty_id() {
        0 => return 0.0,
        1 => dmg = (dmg / 2.0 + 1.0).min(dmg),
        3 => dmg *= 1.5,
        _ => {}
    }

    // Armor + toughness reduction (`CombatRules.getDamageAfterAbsorb`).
    let armor = p.attributes.value_now("armor") as f32;
    let toughness = p.attributes.value_now("armor_toughness") as f32;
    let f = (2.0 + toughness / 4.0).max(0.01);
    let defense = (armor - dmg / f).clamp(armor * 0.2, 20.0);
    dmg *= 1.0 - defense / 25.0;

    // Resistance potion effect (-20% per level).
    if let Some(res) = p.effects.get(&health::effect_id("minecraft:resistance")) {
        let lvl = (res.amplifier + 1).clamp(1, 5) as f32;
        dmg *= (1.0 - 0.2 * lvl).max(0.0);
    }

    // Approximate Protection / Blast Protection enchantment EPF (capped at 20 = 80%).
    let mut epf: f32 = 0.0;
    for slot_idx in 5..=8 {
        if let Some(stack) = &p.inventory.slots[slot_idx].0 {
            let comps = health::stack_components(&server.0.core.enchantments, stack);
            if let Some(enchs) = comps.get_compound("minecraft:enchantments") {
                if let Some(lvl) = enchs.get_int("minecraft:protection") {
                    epf += lvl as f32;
                }
                if let Some(lvl) = enchs.get_int("minecraft:blast_protection") {
                    epf += (lvl * 2) as f32;
                }
            }
        }
    }
    epf = epf.min(20.0);
    dmg *= 1.0 - epf / 25.0;

    dmg.max(0.0)
}

#[derive(Copy, Clone, Eq, PartialEq)]
struct PathNode {
    f: i32,
    g: i32,
    pos: BlockPos,
}

impl Ord for PathNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other.f.cmp(&self.f).then_with(|| other.g.cmp(&self.g))
    }
}

impl PartialOrd for PathNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Bounded 3D ground/water A* pathfinder operating directly on `&World`.
pub fn pathfind(
    server: &Server,
    level: LevelId,
    from: BlockPos,
    to: BlockPos,
    max_nodes: u32,
) -> Vec<BlockPos> {
    let budget = max_nodes.clamp(16, 512) as usize;
    let world = &server.level(level).world;

    let is_passable = |bp: BlockPos| -> bool {
        let st = world.block_state(bp);
        if st.is_air() {
            return true;
        }
        let name = st.block().name();
        if matches!(
            name,
            "minecraft:water"
                | "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:cobweb"
                | "minecraft:fire"
                | "minecraft:soul_fire"
                | "minecraft:lava"
        ) {
            return true;
        }
        !st.physics().blocks_motion
    };

    let is_solid_floor = |bp: BlockPos| -> bool {
        let st = world.block_state(bp);
        st.physics().blocks_motion || st.block().name() == "minecraft:water"
    };

    let cell_penalty = |bp: BlockPos| -> i32 {
        let name = world.block_state(bp).block().name();
        match name {
            "minecraft:lava" => 120,
            "minecraft:fire" | "minecraft:soul_fire" => 60,
            "minecraft:cobweb" => 40,
            "minecraft:water" => 12,
            _ => 0,
        }
    };

    let can_stand = |bp: BlockPos| -> bool {
        is_passable(bp)
            && is_passable(BlockPos::new(bp.x, bp.y + 1, bp.z))
            && is_solid_floor(BlockPos::new(bp.x, bp.y - 1, bp.z))
    };

    let heuristic = |a: BlockPos, b: BlockPos| -> i32 {
        ((a.x - b.x).abs() + (a.y - b.y).abs() * 2 + (a.z - b.z).abs()) * 10
    };

    let mut open = BinaryHeap::new();
    let mut came_from: FxHashMap<BlockPos, BlockPos> = FxHashMap::default();
    let mut g_score: FxHashMap<BlockPos, i32> = FxHashMap::default();
    let mut closed: FxHashSet<BlockPos> = FxHashSet::default();

    g_score.insert(from, 0);
    open.push(PathNode {
        f: heuristic(from, to),
        g: 0,
        pos: from,
    });

    let mut best_pos = from;
    let mut best_h = heuristic(from, to);
    let mut expanded = 0usize;

    const DIRS: [(i32, i32, i32); 8] = [
        (1, 0, 10),
        (-1, 0, 10),
        (0, 1, 10),
        (0, -1, 10),
        (1, 1, 14),
        (1, -1, 14),
        (-1, 1, 14),
        (-1, -1, 14),
    ];

    while let Some(cur) = open.pop() {
        if cur.pos == to || (cur.pos.x - to.x).abs() + (cur.pos.z - to.z).abs() <= 1 && (cur.pos.y - to.y).abs() <= 1 {
            best_pos = cur.pos;
            break;
        }
        if !closed.insert(cur.pos) {
            continue;
        }
        expanded += 1;
        if expanded >= budget {
            break;
        }
        let h = heuristic(cur.pos, to);
        if h < best_h {
            best_h = h;
            best_pos = cur.pos;
        }

        for &(dx, dz, step_cost) in &DIRS {
            // Prevent diagonal corner clipping.
            if dx != 0 && dz != 0 {
                let s1 = BlockPos::new(cur.pos.x + dx, cur.pos.y, cur.pos.z);
                let s2 = BlockPos::new(cur.pos.x, cur.pos.y, cur.pos.z + dz);
                if !is_passable(s1) || !is_passable(s2) {
                    continue;
                }
            }

            // Try flat (0), step up (+1), or drop (-1..-3).
            let mut candidate = None;
            let flat = BlockPos::new(cur.pos.x + dx, cur.pos.y, cur.pos.z + dz);
            if can_stand(flat) {
                candidate = Some((flat, step_cost));
            } else {
                let up = BlockPos::new(cur.pos.x + dx, cur.pos.y + 1, cur.pos.z + dz);
                let head_clear = is_passable(BlockPos::new(cur.pos.x, cur.pos.y + 2, cur.pos.z));
                if head_clear && can_stand(up) {
                    candidate = Some((up, step_cost + 6));
                } else if is_passable(flat) && is_passable(BlockPos::new(flat.x, flat.y + 1, flat.z))
                {
                    for drop in 1..=3 {
                        let down = BlockPos::new(cur.pos.x + dx, cur.pos.y - drop, cur.pos.z + dz);
                        if can_stand(down) {
                            candidate = Some((down, step_cost + drop * 4));
                            break;
                        }
                        if !is_passable(down) {
                            break;
                        }
                    }
                }
            }

            let Some((next, move_cost)) = candidate else {
                continue;
            };
            if closed.contains(&next) {
                continue;
            }
            let tent_g = cur.g + move_cost + cell_penalty(next);
            if tent_g < *g_score.get(&next).unwrap_or(&i32::MAX) {
                came_from.insert(next, cur.pos);
                g_score.insert(next, tent_g);
                open.push(PathNode {
                    f: tent_g + heuristic(next, to),
                    g: tent_g,
                    pos: next,
                });
            }
        }
    }

    let mut path = Vec::new();
    let mut cur = best_pos;
    while cur != from {
        path.push(cur);
        match came_from.get(&cur) {
            Some(&prev) => cur = prev,
            None => break,
        }
    }
    path.reverse();
    path
}

/// Apply vanilla `potion_contents` (e.g. `minecraft:strong_healing`) to a player or bot's
/// container-0 wire slot (`0..=45`) and sync their inventory.
pub fn set_slot_potion(server: &mut Server, eid: i32, slot: u8, potion_name: &str) -> bool {
    let normalized = if potion_name.contains(':') {
        potion_name.to_string()
    } else {
        format!("minecraft:{potion_name}")
    };
    let Some(potion_id) = mc_data::registry::protocol_id("minecraft:potion", &normalized) else {
        return false;
    };
    let idx = slot as usize;
    let updated = {
        let Some(p) = server.0.players.players.get_mut(&eid) else {
            return false;
        };
        if idx >= p.inventory.slots.len() {
            return false;
        }
        let Some(stack) = p.inventory.slots[idx].0.as_mut() else {
            return false;
        };
        stack.patch.set_named(
            "potion_contents",
            mc_protocol::item::DataComponent::PotionContents(mc_protocol::item::PotionContents {
                potion: Some(potion_id),
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            }),
        );
        true
    };
    if updated {
        inventory::broadcast_inventory(server, eid);
    }
    updated
}

/// Returns true if player/bot `eid` currently has the named mob effect.
pub fn has_effect(server: &Server, eid: i32, effect_name: &str) -> bool {
    let Some(p) = server.0.players.players.get(&eid) else {
        return false;
    };
    let normalized = if effect_name.contains(':') {
        effect_name.to_string()
    } else {
        format!("minecraft:{effect_name}")
    };
    let id = health::effect_id(&normalized);
    p.effects.contains_key(&id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_state::hooks::HostOps;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    fn test_server(tag: &str) -> (Server, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "beichen-bot-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = crate::config::Config::default();
        config.bind = "127.0.0.1".into();
        config.port = 0;
        config.world_dir = dir.clone();
        config.level_type = "minecraft:flat".into();
        config.online_mode = false;
        let (tx, rx) = crossbeam_channel::unbounded();
        let shared = beichen_net::NetShared::new(tx).with_receiver(rx);
        let stopping = Arc::new(AtomicBool::new(false));
        let server = Server::new(config, shared, stopping).expect("test server init");
        (server, dir)
    }

    #[test]
    fn bot_spawn_input_combat_state_and_despawn() {
        let (mut server, dir) = test_server("lifecycle");
        assert_eq!(server.0.players.bot_count, 0);

        let spawn_pos = Vec3::new(0.5, 65.0, 0.5);
        let (eid, uuid) = {
            let host: &mut dyn HostOps = &mut server;
            host.bot_spawn(
                "TestBot".to_string(),
                None,
                None,
                None,
                LevelId::OVERWORLD,
                spawn_pos,
                90.0,
                -15.0,
            )
            .expect("spawn virtual bot")
        };

        assert_eq!(uuid, bot_uuid_for_name("TestBot"));
        assert_eq!(server.0.players.bot_count, 1);
        assert!(server.0.players.players.get(&eid).unwrap().is_bot);
        assert!(server.0.players.players.get(&eid).unwrap().conn.sink);

        // Resolve by UUID and case-insensitive name.
        assert_eq!(resolve_bot_eid(&server, &uuid.hyphenated().to_string()), Some(eid));
        assert_eq!(resolve_bot_eid(&server, "testbot"), Some(eid));

        // Duplicate name must be rejected cleanly.
        assert!(spawn_bot(
            &mut server,
            "TestBot".to_string(),
            None,
            None,
            None,
            LevelId::OVERWORLD,
            spawn_pos,
            0.0,
            0.0,
        )
        .is_none());

        // Set movement/look input and step physics ticks.
        assert!(set_bot_input(
            &mut server,
            eid,
            BotInput {
                forward: 1.0,
                strafe: 0.0,
                jump: false,
                sprint: true,
                sneak: false,
                yaw: 0.0,
                pitch: 5.0,
            },
        ));
        for _ in 0..3 {
            bot_physics_tick(&mut server, eid);
        }

        // Select hotbar slot & read combat state through HostOps.
        assert!(bot_select_slot(&mut server, eid, 2));
        assert!(!bot_select_slot(&mut server, eid, 9));
        let state = {
            let host: &dyn HostOps = &server;
            host.bot_combat_state(eid).expect("combat state")
        };
        assert_eq!(state.eid, eid);
        assert_eq!(state.uuid, uuid);
        assert_eq!(state.name, "TestBot");
        assert!(state.is_bot);
        assert_eq!(state.selected_slot, 2);
        assert!(state.pos.z > spawn_pos.z, "bot moved forward along +Z (yaw=0): {:?}", state.pos);
        assert!(state.health > 0.0);
        assert!(!has_effect(&server, eid, "minecraft:speed"));

        let nearby = nearby_entities(&server, LevelId::OVERWORLD, state.pos, 8.0);
        assert!(nearby.iter().any(|e| e.eid == eid && e.is_player && e.is_bot));

        // Despawn cleanly and verify bot_count returns to 0.
        assert!(despawn_bot(&mut server, eid));
        assert_eq!(server.0.players.bot_count, 0);
        assert!(resolve_bot_eid(&server, "TestBot").is_none());
        assert!(!despawn_bot(&mut server, eid));

        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bot_death_hook_despawn_does_not_panic_under_keep_inventory() {
        use beichen_state::hooks::{DeathInfo, DeathOutcome, EventKind, EventMask, GameHooks};

        struct DespawnOnDeathMode;
        impl GameHooks for DespawnOnDeathMode {
            fn listens(&self) -> EventMask {
                EventMask::of(&[EventKind::DeathCtx])
            }
            fn on_death_ctx(&mut self, server: &mut dyn HostOps, info: DeathInfo) -> DeathOutcome {
                assert!(server.bot_despawn(info.victim));
                DeathOutcome {
                    suppress_drops: true,
                    suppress_message: true,
                    ..Default::default()
                }
            }
        }

        for keep_inv in [true, false] {
            let (mut server, dir) = test_server(if keep_inv { "death_keep" } else { "death_scatter" });
            server.0.core.gamerules.insert(
                beichen_world::gamerules::rules::KEEP_INVENTORY.to_string(),
                if keep_inv { 1 } else { 0 },
            );
            server.0.services.listen_mask = EventMask::of(&[EventKind::DeathCtx]);
            server.0.services.game.set(Box::new(DespawnOnDeathMode));

            let (eid, _) = spawn_bot(
                &mut server,
                "DoomedBot".to_string(),
                None,
                None,
                None,
                LevelId::OVERWORLD,
                Vec3::new(0.5, 65.0, 0.5),
                0.0,
                0.0,
            )
            .expect("spawn bot");
            assert_eq!(server.0.players.bot_count, 1);

            let src = crate::gameplay::health::mk_simple_source("minecraft:player_attack");
            crate::gameplay::health::die(&mut server.0, eid, &src);

            assert_eq!(server.0.players.bot_count, 0);
            assert!(!server.0.players.players.contains_key(&eid));

            drop(server);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
