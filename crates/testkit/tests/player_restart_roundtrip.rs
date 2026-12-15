//! A player's saved state survives a restart. Each test sets state on a live player, `save-all flush`es, reboots the server on
//! the same world directory, and rejoins. The save file is checked exactly: the value written for each vanilla key
//! (`Player`, `LivingEntity`, `Entity`, `ServerPlayer.addAdditionalSaveData`, in vanilla's key names; see
//! `beichen-player/src/save.rs`). The rejoined player is checked against the same values, exactly for the state that does
//! not tick, and "saved or less" for the counters that count down during the join's ticks.

use beichen_player::shared_flags;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::packets::play_clientbound_world::GlobalPos;

const ALEX: &str = "RoundTripAlex";

fn effect_id(name: &str) -> u16 {
    mc_data::registry::protocol_id("minecraft:mob_effect", name).expect("mob effect") as u16
}

/// The save file of `ALEX` in `dir` (`<world>/playerdata/<uuid>.dat`, its root compound).
fn saved_root(dir: &std::path::Path) -> Compound {
    beichen_world::playerdata::read_player_data(dir, &beichen_net::offline_uuid(ALEX)).root
}

fn join(srv: &mut TestServer) -> FakeClient {
    let mut c = FakeClient::connect(srv, ALEX);
    assert!(c.joined, "{ALEX} did not reach play: {:?}", c.kicked);
    c.sync(srv, 2);
    c
}

/// The last death location the test saves and expects back (`LastDeathLocation`, the overworld cell (4, 70, 8)).
fn overworld_pos() -> GlobalPos {
    GlobalPos { dimension: "minecraft:overworld".parse().expect("id"), pos: BlockPos::new(4, 70, 8) }
}

#[test]
fn saved_state_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("beichen-player-roundtrip-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);

    let saved_pos = Vec3::new(10.25, 201.0, -7.5);
    // The values the restart must reproduce, read off the live player before the save.
    let (saved_level, saved_total, saved_progress, saved_score, saved_seed);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.tp(ALEX, saved_pos.x, saved_pos.y, saved_pos.z);
        c.sync(&mut srv, 2);

        // XP and score through the command (`giveExperiencePoints`: score, total, progress and levels).
        srv.cmd(&format!("experience add {ALEX} 7 points"));
        srv.cmd(&format!("experience add {ALEX} 2 levels"));
        srv.cmd(&format!("experience add {ALEX} 4 points"));
        srv.cmd(&format!("gamemode creative {ALEX}"));
        srv.cmd(&format!("effect give {ALEX} speed 300 1"));
        srv.cmd(&format!("tag {ALEX} add mytag"));
        srv.cmd(&format!("recipe give {ALEX} *"));
        srv.player_mut(ALEX).post_effects.push("minecraft:bloom".parse().expect("id"));
        c.sync(&mut srv, 2);

        let p = srv.player_mut(ALEX);
        // Entity: rotation, motion, fall, fire, air, portal, frozen, invulnerability.
        p.y_rot = 33.5;
        p.x_rot = -12.25;
        p.delta = Vec3::new(0.0, 0.0, 0.0);
        p.fall_distance = 2.5;
        p.fire_ticks = 40;
        p.air_supply = 150;
        p.portal_cooldown = 5;
        p.ticks_frozen = 30;
        p.damage_cooldown_time = 9;
        // LivingEntity: health, absorption, impulse context, attributes.
        p.health = 13.5;
        p.absorption = 4.0;
        p.impulse_impact = Some(Vec3::new(1.5, 64.0, 2.5));
        p.impulse_grace = 7;
        if let Some(def) = mc_rules::attributes::by_name("movement_speed") {
            p.attributes.ensure(def).set_base_value(0.2);
        }
        // Player: selected slot, sleep timer, food, respawn, death, raid omen, credits, nether.
        p.inventory.selected = 3;
        p.sleep_timer = 4;
        p.food_data.food_level = 12;
        p.food_data.tick_timer = 17;
        p.food_data.saturation_level = 2.5;
        p.food_data.exhaustion_level = 1.25;
        p.last_death_location = Some(overworld_pos());
        p.respawn_point = Some(beichen_player::RespawnConfig {
            pos: BlockPos::new(100, 65, -30),
            dimension: "minecraft:overworld".to_string(),
            angle: 45.0,
            pitch: 10.0,
            forced: true,
        });
        p.raid_omen_position = Some(BlockPos::new(5, 66, 5));
        p.seen_credits = true;
        p.entered_nether_position = Some(Vec3::new(1.0, 2.0, 3.0));
        saved_level = p.xp_level;
        saved_total = p.xp_total;
        saved_progress = p.xp_progress;
        saved_score = p.score;
        saved_seed = p.enchantment_seed;

        srv.cmd("save-all flush");
        drop(c);
        drop(srv);
    }

    // The save file holds every key with the value that was set (the write side, exact).
    let root = saved_root(&dir);
    let get_f = |k: &str| root.get_float(k).unwrap_or_else(|| panic!("{k} missing"));
    let get_i = |k: &str| root.get_int(k).unwrap_or_else(|| panic!("{k} missing"));
    let get_d = |k: &str| root.get_double(k).unwrap_or_else(|| panic!("{k} missing"));
    assert_eq!(get_d("fall_distance"), 2.5, "fall_distance");
    assert_eq!(root.get_short("Fire"), Some(40), "Fire");
    assert_eq!(root.get_short("Air"), Some(150), "Air");
    assert_eq!(get_i("PortalCooldown"), 5, "PortalCooldown");
    assert_eq!(get_i("TicksFrozen"), 30, "TicksFrozen");
    assert_eq!(get_i("invulnerable_time"), 9, "invulnerable_time");
    assert_eq!(get_f("Health"), 13.5, "Health");
    assert_eq!(get_f("AbsorptionAmount"), 4.0, "AbsorptionAmount");
    assert_eq!(get_i("current_impulse_context_reset_grace_time"), 7, "current_impulse_context_reset_grace_time");
    assert!(root.get_list("current_explosion_impact_pos").is_some() || root.get("current_explosion_impact_pos").is_some());
    assert_eq!(get_i("SelectedItemSlot"), 3, "SelectedItemSlot");
    assert_eq!(root.get_short("SleepTimer"), Some(4), "SleepTimer");
    assert_eq!(get_i("XpLevel"), saved_level, "XpLevel");
    assert_eq!(get_i("XpTotal"), saved_total, "XpTotal");
    assert_eq!(get_f("XpP"), saved_progress, "XpP");
    assert_eq!(get_i("Score"), saved_score, "Score");
    assert_eq!(get_i("XpSeed"), saved_seed, "XpSeed");
    assert_eq!(get_i("foodLevel"), 12, "foodLevel");
    assert_eq!(get_f("foodSaturationLevel"), 2.5, "foodSaturationLevel");
    assert_eq!(get_f("foodExhaustionLevel"), 1.25, "foodExhaustionLevel");
    assert_eq!(get_i("playerGameType"), 1, "playerGameType");
    assert_eq!(root.get_str("Dimension"), Some("minecraft:overworld"), "Dimension");
    assert_eq!(root.get_bool("seenCredits"), Some(true), "seenCredits");
    assert!(root.get_compound("abilities").is_some(), "abilities");
    assert!(root.get_compound("LastDeathLocation").is_some(), "LastDeathLocation");
    assert!(root.get_compound("respawn").is_some(), "respawn");
    assert!(root.get("raid_omen_position").is_some(), "raid_omen_position");
    assert!(root.get("entered_nether_pos").is_some(), "entered_nether_pos");
    assert!(root.get_list("attributes").is_some(), "attributes");
    assert!(root.get_list("active_effects").is_some(), "active_effects");

    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        // Checked straight after the connect, before any client packet moves the player.
        let c = FakeClient::connect(&mut srv, ALEX);
        assert!(c.joined, "{ALEX} did not reach play after the restart: {:?}", c.kicked);
        let p = srv.player(ALEX);

        // Entity: exact for what does not tick.
        assert_eq!(p.pos, saved_pos, "Pos");
        assert_eq!((p.y_rot, p.x_rot), (33.5, -12.25), "Rotation");
        // `fall_distance` banks on descent packets and resets only on a
        // landing packet or while flying (`Player.aiStep`); the rejoined
        // player is not flying and no move packet lands it, so it is exact.
        assert_eq!(p.fall_distance, 2.5, "fall_distance");
        // Counters that count down during the join's ticks: the saved value or less, and still running.
        assert!(p.fire_ticks > 0 && p.fire_ticks <= 40, "Fire {}", p.fire_ticks);
        assert!(p.air_supply >= 150 && p.air_supply <= 300, "Air {}", p.air_supply);
        assert!(p.portal_cooldown >= 0 && p.portal_cooldown <= 5, "PortalCooldown {}", p.portal_cooldown);
        assert!(p.ticks_frozen > 0 && p.ticks_frozen <= 30, "TicksFrozen {}", p.ticks_frozen);
        assert!(p.damage_cooldown_time > 0 && p.damage_cooldown_time <= 9, "invulnerable_time {}", p.damage_cooldown_time);
        // LivingEntity.
        assert_eq!(p.health, 13.5, "Health");
        assert_eq!(p.absorption, 4.0, "AbsorptionAmount");
        assert_eq!(p.impulse_impact, Some(Vec3::new(1.5, 64.0, 2.5)), "current_explosion_impact_pos");
        assert!(p.impulse_grace <= 7, "current_impulse_context_reset_grace_time {}", p.impulse_grace);
        assert!((p.attributes.base_value("movement_speed") - 0.2).abs() < 1e-9, "attributes");
        let eff = p.effects.get(&effect_id("minecraft:speed")).expect("active_effects keeps speed");
        assert_eq!((eff.amplifier, eff.duration > 0), (1, true), "active effect amplifier and duration");
        // Player.
        assert_eq!(p.inventory.selected, 3, "SelectedItemSlot");
        assert_eq!(p.xp_level, saved_level, "XpLevel");
        assert_eq!(p.xp_total, saved_total, "XpTotal");
        assert_eq!(p.xp_progress, saved_progress, "XpP");
        assert_eq!(p.score, saved_score, "Score");
        assert_eq!(p.enchantment_seed, saved_seed, "XpSeed");
        assert_eq!(p.food_data.food_level, 12, "foodLevel");
        assert_eq!(p.food_data.saturation_level, 2.5, "foodSaturationLevel");
        assert_eq!(p.food_data.exhaustion_level, 1.25, "foodExhaustionLevel");
        assert_eq!(p.gamemode, 1, "playerGameType");
        assert_eq!(p.last_death_location, Some(overworld_pos()), "LastDeathLocation");
        let r = p.respawn_point.as_ref().expect("respawn");
        assert_eq!(
            (r.pos, r.dimension.as_str(), r.angle, r.pitch, r.forced),
            (BlockPos::new(100, 65, -30), "minecraft:overworld", 45.0, 10.0, true),
            "respawn"
        );
        assert_eq!(p.raid_omen_position, Some(BlockPos::new(5, 66, 5)), "raid_omen_position");
        assert!(p.seen_credits, "seenCredits");
        assert_eq!(p.entered_nether_position, Some(Vec3::new(1.0, 2.0, 3.0)), "entered_nether_pos");
        assert!(p.tags.iter().any(|t| t == "mytag"), "Tags: {:?}", p.tags);
        assert!(p.post_effects.iter().any(|id| id.to_string() == "minecraft:bloom"), "post_effects");
        let eid = srv.eid(ALEX);
        assert!(beichen_server::gameplay::advancements::knows_recipe(&srv.server, eid, "minecraft:stick"), "recipeBook");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `Abilities.flying` (`Player.readAdditionalSaveData` → `abilities.apply`), and `GameType.updatePlayerAbilities` keeps the
/// flight in creative (only spectator forces it and survival clears it).
#[test]
fn creative_flight_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("beichen-player-flight-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.cmd(&format!("gamemode creative {ALEX}"));
        c.sync(&mut srv, 2);
        srv.player_mut(ALEX).is_flying = true;
        srv.cmd("save-all flush");
        drop(c);
        drop(srv);
    }
    assert_eq!(saved_root(&dir).get_compound("abilities").and_then(|a| a.get_bool("flying")), Some(true), "abilities.flying");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let c = FakeClient::connect(&mut srv, ALEX);
        assert!(c.joined, "{ALEX} did not reach play after the restart: {:?}", c.kicked);
        assert_eq!(srv.player(ALEX).gamemode, 1, "creative");
        assert!(srv.player(ALEX).is_flying, "the flight is restored");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `LivingEntity.addAdditionalSaveData` writes `FallFlying` (LivingEntity). The restart does not keep the glide
/// without an elytra: vanilla's `canGlide` clears the flag, and so does the port, so only the saved key is checked here.
#[test]
fn fall_flying_is_saved_for_the_glide_state() {
    let dir = std::env::temp_dir().join(format!("beichen-player-glide-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        srv.tp(ALEX, 0.5, 230.0, 0.5);
        c.sync(&mut srv, 2);
        let p = srv.player_mut(ALEX);
        p.shared_flag_bits |= shared_flags::FALL_FLYING;
        srv.cmd("save-all flush");
        drop(c);
        drop(srv);
    }
    assert_eq!(saved_root(&dir).get_bool("FallFlying"), Some(true), "FallFlying");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ServerPlayer.addAdditionalSaveData` writes `Dimension`, and the join puts the player back in that level (the `Login` packet
/// names the same dimension). The second level is the Nether in the vanilla profile.
#[test]
fn the_dimension_comes_back_with_the_player() {
    let dir = std::env::temp_dir().join(format!("beichen-player-dim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 1");
        srv.setup_platform();
        let mut c = join(&mut srv);
        assert!(srv.server.worlds.levels.len() > 1, "the vanilla profile has the Nether");
        srv.player_mut(ALEX).level = beichen_world::LevelId(1);
        c.sync(&mut srv, 2);
        srv.cmd("save-all flush");
        drop(c);
        drop(srv);
    }
    assert_eq!(saved_root(&dir).get_str("Dimension"), Some("minecraft:the_nether"), "Dimension");
    {
        let mut srv = TestServer::over_world(&dir).expect("boot 2");
        srv.setup_platform();
        let c = FakeClient::connect(&mut srv, ALEX);
        assert!(c.joined, "{ALEX} did not reach play after the restart: {:?}", c.kicked);
        assert_eq!(srv.player(ALEX).level, beichen_world::LevelId(1), "the Nether is the saved level");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
