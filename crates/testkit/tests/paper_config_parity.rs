//! Runtime verification for Paper / Spigot / Bukkit / Purpur config parity knobs.

use beichen_player::GAMEMODE_CREATIVE;
use beichen_server::gameplay::spawning::spawn_knobs;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos};
use mc_worldgen::mob_spawns::MobCategory;

fn prep_floor(srv: &mut TestServer, x: i32, y: i32) {
    srv.ensure_chunks(BlockPos::new(x, y, 0), 2);
    let cx = x >> 4;
    for dx in -2..=2 {
        for dz in -2..=2 {
            srv.server
                .overworld_mut()
                .world
                .force_loaded_mode
                .insert(ChunkPos::new(cx + dx, dz));
        }
    }
    srv.cmd(&format!(
        "fill {} {} -15 {} {} 15 minecraft:stone",
        x - 15,
        y,
        x + 15,
        y
    ));
    srv.cmd(&format!(
        "fill {} {} -15 {} {} 15 minecraft:air",
        x - 15,
        y + 1,
        x + 15,
        y + 15
    ));
}

#[test]
fn paper_despawn_ranges_hard_override_despawns_mob_at_custom_distance() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("difficulty normal");
    prep_floor(&mut srv, 0, 200);
    prep_floor(&mut srv, 40, 200);
    prep_floor(&mut srv, 60, 200);
    let _c = FakeClient::connect(&mut srv, "DespRange");
    srv.tp("DespRange", 0.5, 201.0, 0.5);
    srv.player_mut("DespRange").gamemode = GAMEMODE_CREATIVE;

    srv.server.core_mut().knobs.paper_world.despawn_ranges.monster.hard = Some(50);
    srv.server.core_mut().knobs.paper_world.despawn_ranges.monster.soft = Some(24);

    let near = srv.summon_eid("minecraft:spider", 40.5, 201.0, 0.5, "{}");
    let far = srv.summon_eid("minecraft:spider", 60.5, 201.0, 0.5, "{}");
    srv.tick_n(3);

    assert!(
        srv.server.entity_of(near).is_some(),
        "spider at 40 blocks must survive with hard despawn range 50"
    );
    assert!(
        srv.server.entity_of(far).is_none(),
        "spider at 60 blocks must despawn immediately with hard despawn range 50"
    );
}

#[test]
fn paper_spawn_limits_and_ticks_per_spawn_override_bukkit_defaults() {
    let mut srv = TestServer::new().expect("boot");
    {
        let k = &mut srv.server.core_mut().knobs;
        k.bukkit.spawn_limits.monsters = 10;
        k.bukkit.spawn_limits.animals = 10;
        k.bukkit.ticks_per.monster_spawns = 10;
        k.bukkit.ticks_per.water_spawns = 400;
        k.bukkit.ticks_per.water_ambient_spawns = 400;
        k.paper_world.spawn_limits.monster = 8;
        k.paper_world.spawn_limits.creature = 6;
        k.paper_world.ticks_per_spawn.monster = 15;
        k.paper_world.ticks_per_spawn.creature = 25;
        k.paper_world.ticks_per_spawn.ambient = 300;
    }

    let sk = spawn_knobs(&srv.server, LevelId::OVERWORLD);
    assert_eq!(sk.spawn_limits[MobCategory::Monster.index()], 8);
    assert_eq!(sk.spawn_limits[MobCategory::Creature.index()], 6);
    assert_eq!(sk.ticks_per[MobCategory::Monster.index()], 15);
    assert_eq!(sk.ticks_per[MobCategory::Creature.index()], 25);
    assert_eq!(sk.ticks_per[MobCategory::Ambient.index()], 300);
    assert_eq!(sk.ticks_per[MobCategory::WaterCreature.index()], 400);
    assert_eq!(sk.ticks_per[MobCategory::WaterAmbient.index()], 400);
}

#[test]
fn paper_allow_player_cramming_damage_false_spares_player() {
    let mut srv = TestServer::new().expect("boot");
    srv.cmd("gamerule max_entity_cramming 24");
    prep_floor(&mut srv, 0, 200);
    let _c = FakeClient::connect(&mut srv, "CramPlayer");
    srv.tp("CramPlayer", 0.5, 201.0, 0.5);

    srv.server
        .core_mut()
        .knobs
        .paper_world
        .allow_player_cramming_damage = false;

    for _ in 0..30 {
        srv.summon_eid("minecraft:pig", 0.5, 201.0, 0.5, "{Invulnerable:1b,NoAI:1b}");
    }
    srv.tick_n(40);
    assert_eq!(
        srv.player("CramPlayer").health,
        20.0,
        "allow-player-cramming-damage=false must prevent cramming damage on players"
    );
}

#[test]
fn paper_armor_stands_tick_false_holds_gravity_stand() {
    let mut srv = TestServer::new().expect("boot");
    prep_floor(&mut srv, 0, 200);
    let _c = FakeClient::connect(&mut srv, "StandT");
    srv.tp("StandT", 0.5, 201.0, 0.5);
    srv.player_mut("StandT").gamemode = GAMEMODE_CREATIVE;

    srv.server.core_mut().knobs.paper_world.armor_stands_tick = false;
    let stand = srv.summon_eid("minecraft:armor_stand", 2.5, 210.0, 0.5, "{}");
    let start_y = srv.server.entity_of(stand).expect("stand").pos.y;
    srv.tick_n(15);
    let held_y = srv.server.entity_of(stand).expect("stand").pos.y;
    assert_eq!(
        held_y, start_y,
        "armor-stands.tick=false must freeze armor stand physics ticks"
    );

    srv.server.core_mut().knobs.paper_world.armor_stands_tick = true;
    srv.tick_n(15);
    let fallen_y = srv.server.entity_of(stand).expect("stand").pos.y;
    assert!(
        fallen_y < start_y - 1.0,
        "re-enabling armor-stands.tick must allow the stand to fall (start={start_y}, after={fallen_y})"
    );
}

#[test]
fn purpur_enchantment_clamp_levels_controls_enchant_command_cap() {
    let mut srv = TestServer::new().expect("boot");
    prep_floor(&mut srv, 0, 200);
    let _c = FakeClient::connect(&mut srv, "EnchT");
    srv.cmd("give EnchT minecraft:diamond_sword");
    srv.tick_n(2);

    srv.server.core_mut().knobs.purpur.enchantment_clamp_levels = true;
    let denied = srv.cmd("enchant EnchT minecraft:sharpness 10");
    assert!(
        denied.contains("10") || denied.contains("5") || denied.contains("maximum"),
        "clamp-levels=true should reject sharpness 10: {denied:?}"
    );

    srv.server.core_mut().knobs.purpur.enchantment_clamp_levels = false;
    let allowed = srv.cmd("enchant EnchT minecraft:sharpness 10");
    assert!(
        !allowed.contains("maximum") && !allowed.contains("cannot"),
        "clamp-levels=false should allow sharpness 10: {allowed:?}"
    );
}
