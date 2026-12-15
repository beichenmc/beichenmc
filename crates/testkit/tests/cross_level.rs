//! Cross-level movement — the vanilla `ServerPlayer.teleport(TeleportTransition)`
//! sequence (`dimension::change_level`) driven through the real server path:
//! `Server::teleport_player` queues `CrossLevelOp::MovePlayer`, the next
//! tick's `CROSS_LEVEL` system flushes it into `change_level`, and the client
//! gets the full dimension-change burst.
//!
//! Vanilla anchors: `ServerPlayer` (teleport sequence),
//! `PlayerList` (`respawn` + `sendLevelInfo`),
//! `ClientboundRespawnPacket` (`data_to_keep` 3 = attribute modifiers |
//! entity data), `ClientboundSetChunkCacheCenterPacket` (chunk-cache restart
//! after the client drops its cache on `Respawn`), `ClientboundGameEventPacket`
//! 13 = `LEVEL_CHUNKS_LOAD_START`.
//!
//! Requires the `test-crosslevel` fixture profile (3 loaded dimensions —
//! levels[1] = `minecraft:the_nether`).

use std::path::{Path, PathBuf};

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Identifier;

const N: &str = "CrossA";
/// `ClientboundGameEventPacket.LEVEL_CHUNKS_LOAD_START` (`13`).
const LEVEL_CHUNKS_LOAD_START: u8 = 13;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// Count of `GameEvent 13` packets in the client's journal.
fn chunks_load_start_count(c: &FakeClient) -> usize {
    c.all::<wp::GameEvent>()
        .iter()
        .filter(|g| g.event == LEVEL_CHUNKS_LOAD_START)
        .count()
}

#[test]
fn change_level_preserves_inventory_and_health() {
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir())
        .expect("boot cross-level server");
    // The fixture profile loads all three dimensions; nether = levels[1].
    assert_eq!(srv.server.worlds.levels.len(), 3, "fixture must load 3 dimensions");
    let nether = LevelId(1);
    assert_eq!(
        srv.server.level(nether).dimension,
        Identifier::new("minecraft", "the_nether")
    );

    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let eid = srv.eid(N);
    assert_eq!(srv.player(N).level, LevelId::OVERWORLD);

    // --- state that must carry across: inventory + non-default health ---
    srv.give(N, "diamond", 5);
    srv.give(N, "iron_ingot", 2);
    c.sync(&mut srv, 6);
    assert_eq!(srv.count_item(N, "diamond"), 5, "give must land");
    assert_eq!(srv.count_item(N, "iron_ingot"), 2);
    let diamond_slot = srv.find_slot(N, "diamond");
    let iron_slot = srv.find_slot(N, "iron_ingot");
    srv.player_mut(N).health = 13.5;
    srv.player_mut(N).sync_health();
    c.sync(&mut srv, 2);
    assert_eq!(srv.health(N), 13.5);

    // Join already sent one `GameEvent 13` and the initial chunk-cache
    // center; everything below is a delta against these counters.
    let respawns_before = c.count_id(&srv, wp::Respawn::ID);
    let centers_before = c.count_id(&srv, wp::SetChunkCacheCenter::ID);
    let load_starts_before = chunks_load_start_count(&c);

    // --- the real path: overworld → nether (queued, flushed next tick) ---
    srv.server
        .teleport_player(eid, nether, Vec3::new(32.5, 200.0, 32.5), 90.0, 0.0);

    let mut ticks = 0;
    while c.count_id(&srv, wp::Respawn::ID) == respawns_before
        || c.count_id(&srv, wp::SetChunkCacheCenter::ID) == centers_before
        || chunks_load_start_count(&c) == load_starts_before
    {
        c.sync(&mut srv, 1);
        ticks += 1;
        assert!(
            ticks < 200,
            "cross-level packet sequence missing after {ticks} ticks \
             (respawn {} -> {}, center {} -> {}, game13 {} -> {})",
            respawns_before,
            c.count_id(&srv, wp::Respawn::ID),
            centers_before,
            c.count_id(&srv, wp::SetChunkCacheCenter::ID),
            load_starts_before,
            chunks_load_start_count(&c),
        );
    }

    // (a) exactly one `Respawn`, addressed at the destination dimension with
    //     `data_to_keep = 3` (attribute modifiers | entity data).
    assert_eq!(
        c.count_id(&srv, wp::Respawn::ID),
        respawns_before + 1,
        "exactly one Respawn for the move"
    );
    let respawn = c.last::<wp::Respawn>().expect("Respawn packet received");
    assert_eq!(
        respawn.data_to_keep, 3,
        "keep attribute modifiers + entity data"
    );
    assert_eq!(
        respawn.common.dimension,
        Identifier::new("minecraft", "the_nether")
    );
    assert_eq!(
        respawn.common.dimension_type,
        srv.server.level(nether).dimension_type
    );
    // `CommonPlayerSpawnInfo.sea_level` rides the destination generator
    // (`noise_settings/nether.json` sea_level 32) — the value the client's
    // HUD/bed logic reads, so it must follow the dimension change.
    assert_eq!(
        respawn.common.sea_level, 32,
        "nether Respawn must carry sea_level 32"
    );

    // (b) the player's level reflects the new dimension server-side.
    assert_eq!(srv.player(N).level, nether);
    assert_eq!(srv.server.player_level(eid), nether);

    // (d) chunk-cache restart + `LEVEL_CHUNKS_LOAD_START` sentinel.
    assert!(
        c.count_id(&srv, wp::SetChunkCacheCenter::ID) > centers_before,
        "SetChunkCacheCenter after the chunk-cache reset"
    );
    assert!(
        chunks_load_start_count(&c) > load_starts_before,
        "GameEvent 13 (chunks load start)"
    );

    // (c) inventory + health unchanged; the client mirror was re-synced.
    assert_eq!(srv.count_item(N, "diamond"), 5, "server inventory");
    assert_eq!(srv.count_item(N, "iron_ingot"), 2);
    assert_eq!(srv.find_slot(N, "diamond"), diamond_slot);
    assert_eq!(srv.find_slot(N, "iron_ingot"), iron_slot);
    assert_eq!(srv.health(N), 13.5, "health preserved across levels");
    assert_eq!(c.inv_count("diamond"), 5, "client inventory after resync");
    assert_eq!(c.health, 13.5, "client health after resync");

    // Settle the teleport ack + follow-up syncs: nothing may drift.
    c.sync(&mut srv, 10);
    assert_eq!(srv.player(N).level, nether);
    assert_eq!(srv.health(N), 13.5);
    assert_eq!(srv.count_item(N, "diamond"), 5);
    assert_eq!(c.count_id(&srv, wp::Respawn::ID), respawns_before + 1);
    assert!(
        (c.pos.x - 32.5).abs() < 0.01
            && (c.pos.y - 200.0).abs() < 0.01
            && (c.pos.z - 32.5).abs() < 0.01,
        "client position should follow the cross-level teleport, got {:?}",
        c.pos
    );
}

/// `ThrownTrident.tick` (`ThrownTrident`,
/// 26.3) finds its return owner from the trident's own level. A same-level gate
/// keeps a trident in the old dimension from homing on its owner's coordinates
/// in the destination; the ALLOWED pickup must drop at the trident instead.
#[test]
fn loyal_trident_drops_when_the_owner_changes_dimension() {
    use beichen_server::gameplay::entities;
    use mc_protocol::item::ItemStack;

    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir())
        .expect("boot cross-level server");
    let nether = LevelId(1);
    assert_eq!(
        srv.server.level(nether).dimension,
        Identifier::new("minecraft", "the_nether")
    );
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let owner = srv.eid(N);
    let stack = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:trident").expect("trident item"),
        count: 1,
        patch: Default::default(),
    };
    let trident = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        beichen_server::entity::store::EntData::Trident {
            base_damage: 8.0,
            pickup: 1,
            life: 0,
            loyalty: 3,
            owner: Some(owner),
            dealt: true,
            in_ground: false,
            in_ground_time: 0,
            no_physics: false,
            return_ticks: 0,
            stack: stack.clone(),
        },
        Vec3::new(4.5, 202.0, 0.5),
        Vec3::default(),
        0.0,
        0.0,
        Some(owner),
    );
    srv.server
        .teleport_player(owner, nether, Vec3::new(32.5, 200.0, 32.5), 90.0, 0.0);
    srv.tick_until("the owner reaches the nether", 200, |s| {
        s.find_player(N)
            .and_then(|eid| s.players.players.get(&eid))
            .is_some_and(|p| p.level == nether)
    });
    srv.tick();
    assert_eq!(srv.player(N).level, nether);
    assert!(
        srv.server.entity_of(trident).is_none_or(|e| e.removed),
        "the overworld trident must not chase a nether owner"
    );
    let dropped = srv
        .server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .any(|e| matches!(&e.data, beichen_server::entity::store::EntData::Item { stack, .. }
            if !e.removed && stack.item.name() == "minecraft:trident"));
    assert!(dropped, "the ALLOWED trident dropped in its own dimension");
}

/// Every cross-level `Respawn` carries the *destination* level's sea level
/// (`CommonPlayerSpawnInfo.sea_level` = `ChunkGenerator.getSeaLevel()`,
/// `noise_settings/<dim>.json`): overworld 63, nether 32, end 0.  This locks
/// the `change_level` (teleport) path to the destination value; the
/// death-respawn path — which regressed to a hardcoded overworld 63 — is
/// covered by `respawn_blocks::anchor_charges_sets_spawn_and_cross_dimension_respawn_depletes`
/// (asserts the nether's 32).
#[test]
fn change_level_respawn_carries_destination_sea_level() {
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir())
        .expect("boot cross-level server");
    assert_eq!(srv.server.worlds.levels.len(), 3, "fixture must load 3 dimensions");
    let end = LevelId(2);
    assert_eq!(
        srv.server.level(end).dimension,
        Identifier::new("minecraft", "the_end")
    );
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let eid = srv.eid(N);
    assert_eq!(srv.player(N).level, LevelId::OVERWORLD);

    // overworld -> end: sea_level 0.  The op is queued and flushed on the
    // next tick, so wait for the packet rather than guessing tick counts.
    let before = c.count_id(&srv, wp::Respawn::ID);
    srv.server
        .teleport_player(eid, end, Vec3::new(0.5, 100.0, 0.5), 0.0, 0.0);
    let mut ticks = 0;
    while c.count_id(&srv, wp::Respawn::ID) == before {
        c.sync(&mut srv, 1);
        ticks += 1;
        assert!(ticks < 200, "no Respawn for the end move");
    }
    assert_eq!(srv.player(N).level, end, "moved to the end");
    let respawn = c.last::<wp::Respawn>().expect("Respawn for the end move");
    assert_eq!(respawn.common.dimension, Identifier::new("minecraft", "the_end"));
    assert_eq!(respawn.common.sea_level, 0, "end Respawn must carry sea_level 0");

    // end -> overworld: back to 63 (not carried over from the end).
    let before = c.count_id(&srv, wp::Respawn::ID);
    srv.server
        .teleport_player(eid, LevelId::OVERWORLD, Vec3::new(0.5, 201.0, 0.5), 0.0, 0.0);
    let mut ticks = 0;
    while c.count_id(&srv, wp::Respawn::ID) == before {
        c.sync(&mut srv, 1);
        ticks += 1;
        assert!(ticks < 200, "no Respawn for the overworld move");
    }
    assert_eq!(srv.player(N).level, LevelId::OVERWORLD, "moved back");
    let respawn = c.last::<wp::Respawn>().expect("Respawn for the overworld move");
    assert_eq!(
        respawn.common.sea_level, 63,
        "overworld Respawn must carry sea_level 63"
    );
}

/// `PlayerList.sendLevelInfo` (`PlayerList`): a joining client hears about rain
/// only while the level rains. A clear level sends no weather event at all.
#[test]
fn a_client_joining_a_clear_level_gets_no_weather_events() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "ClearJoin");
    let events: Vec<u8> = c.all::<wp::GameEvent>().iter().map(|g| g.event).collect();
    assert!(
        events.iter().all(|e| !matches!(e, 1 | 2 | 7 | 8)),
        "weather events on a clear level: {events:?}"
    );
    assert_eq!(chunks_load_start_count(&c), 1);
}

/// A rainy level sends `START_RAINING` (1), the rain level (7) and the thunder level (8) before
/// `LEVEL_CHUNKS_LOAD_START` (13), in that order.
#[test]
fn a_client_joining_a_rainy_level_gets_the_weather_before_the_chunks_load_start() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("weather rain");
    assert!(srv.server.overworld().world.weather.raining, "weather rain did not start");
    let c = FakeClient::connect(&mut srv, "RainyJoin");
    let events: Vec<u8> = c.all::<wp::GameEvent>().iter().map(|g| g.event).collect();
    let at = |id: u8| events.iter().position(|e| *e == id).unwrap_or_else(|| panic!("no GameEvent {id} in {events:?}"));
    assert!(at(1) < at(7) && at(7) < at(8) && at(8) < at(13), "order of weather and chunk events: {events:?}");
}

const OVERWORLD_WITNESS: &str = "ScopeOverworld";
const NETHER_WITNESS: &str = "ScopeNether";
const NETHER: LevelId = LevelId(1);
const WITNESS_POS: Vec3 = Vec3::new(4.5, 201.0, 4.5);

/// Put two loaded players at identical coordinates on identical floors.
fn overlapping_players() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("execute in minecraft:the_nether run forceload add 0 0");
    srv.tick_until("nether platform chunk", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.chunks.contains_key(&mc_data::math::ChunkPos::new(0, 0))
    });
    let floor = srv.cmd("execute in minecraft:the_nether run fill 0 200 0 15 200 15 minecraft:stone");
    assert!(floor.contains("filled"), "{floor}");
    srv.cmd("execute in minecraft:the_nether run fill 0 201 0 15 208 15 minecraft:air");

    let mut overworld = FakeClient::connect(&mut srv, OVERWORLD_WITNESS);
    srv.tp(OVERWORLD_WITNESS, WITNESS_POS.x, WITNESS_POS.y, WITNESS_POS.z);
    let mut nether = FakeClient::connect(&mut srv, NETHER_WITNESS);
    let nether_eid = srv.eid(NETHER_WITNESS);
    srv.server.teleport_player(nether_eid, NETHER, WITNESS_POS, 0.0, 0.0);
    nether.until_server(&mut srv, "Nether player loaded", 400, |s| {
        let p = &s.players.players[&nether_eid];
        p.level == NETHER && p.has_client_loaded() && p.awaiting_pos.is_none()
    });
    overworld.sync(&mut srv, 4);
    assert_eq!(srv.player(OVERWORLD_WITNESS).level, LevelId::OVERWORLD);
    assert!(srv.player(OVERWORLD_WITNESS).has_client_loaded());
    srv.player_mut(OVERWORLD_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    assert_eq!(srv.player(OVERWORLD_WITNESS).pos, WITNESS_POS);
    assert_eq!(srv.player(NETHER_WITNESS).pos, WITNESS_POS);
    (srv, overworld, nether)
}

#[test]
fn an_item_cannot_be_picked_up_from_another_level() {
    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let stack = mc_protocol::item::ItemStack {
        count: 1,
        item: mc_data::item::Item::from_name("minecraft:diamond").unwrap(),
        patch: Default::default(),
    };
    let item = beichen_server::gameplay::entities::spawn_item_entity_exact_with_delay(
        &mut srv.server, NETHER, WITNESS_POS, Vec3::ZERO, stack, 0,
    ).expect("spawn Nether item");
    srv.tick_n(3);
    assert_eq!(srv.count_item(OVERWORLD_WITNESS, "diamond"), 0);
    assert!(srv.server.entity_of(item).is_some(), "the Nether item is still there");

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(3);
    assert_eq!(srv.count_item(NETHER_WITNESS, "diamond"), 1);
}

#[test]
fn an_xp_orb_is_not_attracted_to_a_player_in_another_level() {
    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let orb = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, NETHER, Vec3::new(WITNESS_POS.x + 3.0, WITNESS_POS.y + 0.5, WITNESS_POS.z), 1,
    );
    // A new orb gets `ExperienceOrb`'s random spawn motion; zero it so any x motion below is attraction.
    srv.server.entity_of_mut(orb).expect("the orb exists").vel = Vec3::new(0.0, 0.0, 0.0);
    srv.tick_n(3);
    assert_eq!(srv.server.entity_of(orb).unwrap().vel.x, 0.0, "no local player to attract the orb");

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let nether_xp = srv.player(NETHER_WITNESS).xp_total;
    let overworld_xp = srv.player(OVERWORLD_WITNESS).xp_total;
    srv.tick_n(1);
    assert!(srv.server.entity_of(orb).unwrap().vel.x < 0.0, "orb follows the local player");
    srv.tick_n(60);
    assert_eq!(srv.player(NETHER_WITNESS).xp_total, nether_xp + 1);
    assert_eq!(srv.player(OVERWORLD_WITNESS).xp_total, overworld_xp);
}

#[test]
fn a_snowball_does_not_collide_with_a_player_in_another_level() {
    use beichen_player::entity::store::{EntData, ThrowableKind};

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let fire = |srv: &mut TestServer| {
        beichen_server::gameplay::entities::spawn_entity(
            &mut srv.server,
            NETHER,
            EntData::Throwable {
                kind: ThrowableKind::Snowball,
                owner: None,
                life: 0,
                stack: mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:snowball").unwrap(),
                    count: 1,
                    patch: Default::default(),
                },
                accel: 0.0,
            },
            Vec3::new(WITNESS_POS.x - 1.0, WITNESS_POS.y + 0.9, WITNESS_POS.z),
            Vec3::new(1.6, 0.0, 0.0),
            0.0,
            0.0,
            None,
        )
    };
    let ball = fire(&mut srv);
    srv.tick_n(1);
    assert!(srv.server.entity_of(ball).is_some_and(|e| !e.removed && e.pos.x > WITNESS_POS.x));

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let ball = fire(&mut srv);
    srv.tick_n(1);
    assert!(srv.server.entity_of(ball).is_none_or(|e| e.removed), "local player stops the ball");
}

fn firework_stack() -> mc_protocol::item::ItemStack {
    mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:firework_rocket").unwrap(),
        count: 1,
        patch: Default::default(),
    }
}

#[test]
fn a_firework_does_not_collide_with_a_player_in_another_level() {
    use beichen_server::gameplay::entities::spawn_firework_at_angle;

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let fire = |srv: &mut TestServer| {
        let rocket = spawn_firework_at_angle(
            &mut srv.server, NETHER, Vec3::new(WITNESS_POS.x - 1.0, WITNESS_POS.y + 0.9, WITNESS_POS.z),
            None, None, &firework_stack(), true,
        );
        srv.server.entity_of_mut(rocket).unwrap().vel = Vec3::new(1.6, 0.0, 0.0);
        rocket
    };
    let rocket = fire(&mut srv);
    srv.tick_n(1);
    assert!(srv.server.entity_of(rocket).is_some_and(|e| !e.removed && e.pos.x > WITNESS_POS.x));

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let rocket = fire(&mut srv);
    srv.tick_n(1);
    assert!(srv.server.entity_of(rocket).is_none_or(|e| e.removed), "local player stops the rocket");
}

#[test]
fn a_firework_blast_only_damages_players_in_its_own_level() {
    use beichen_player::entity::store::EntData;
    use mc_protocol::item::{DataComponent, FireworkExplosion, Fireworks};

    let (mut srv, _overworld, _nether) = overlapping_players();
    let mut stack = firework_stack();
    stack.patch.set_named("fireworks", DataComponent::Fireworks(Fireworks {
        flight_duration: 1,
        explosions: vec![FireworkExplosion {
            shape: 0, colors: vec![0xff0000], fade_colors: Vec::new(), has_trail: false, has_twinkle: false,
        }],
    }));
    let rocket = beichen_server::gameplay::entities::spawn_firework(
        &mut srv.server, NETHER, Vec3::new(WITNESS_POS.x + 2.0, WITNESS_POS.y + 0.9, WITNESS_POS.z),
        None, None, &stack,
    );
    let EntData::Firework { life, lifetime, .. } = &mut srv.server.entity_of_mut(rocket).unwrap().data else {
        panic!("not a rocket");
    };
    *life = *lifetime;
    let overworld_health = srv.health(OVERWORLD_WITNESS);
    let nether_health = srv.health(NETHER_WITNESS);
    srv.tick_n(1);
    assert_eq!(srv.health(OVERWORLD_WITNESS), overworld_health);
    assert!(srv.health(NETHER_WITNESS) < nether_health, "Nether player takes rocket damage");
}

fn scoped_mob(srv: &mut TestServer, level: LevelId, kind: &str, pos: Vec3) -> i32 {
    beichen_server::gameplay::mobs::summon_mob_raw(&mut srv.server, level, kind, pos)
        .expect("spawn the mob fixture")
}

fn mob_state(srv: &TestServer, eid: i32) -> &beichen_player::entity::living::MobData {
    match &srv.server.entity_of(eid).unwrap().data {
        beichen_player::entity::store::EntData::Mob(mob) => mob,
        _ => panic!("not a mob"),
    }
}

#[test]
fn a_hive_angers_bees_only_at_players_in_its_level() {
    use beichen_server::gameplay::beehive::anger_nearby_bees;
    use mc_data::math::BlockPos;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let overworld = scoped_mob(&mut srv, LevelId::OVERWORLD, "minecraft:bee", WITNESS_POS);
    let nether = scoped_mob(&mut srv, NETHER, "minecraft:bee", WITNESS_POS);
    // Replay the same selection roll. With a shared two-player list both rolls
    // pick the same id, so at least one level fails to give its bee a target.
    for (level, bee, expected) in [
        (LevelId::OVERWORLD, overworld, srv.eid(OVERWORLD_WITNESS)),
        (NETHER, nether, srv.eid(NETHER_WITNESS)),
    ] {
        srv.server.reset_game_rng();
        anger_nearby_bees(&mut srv.server, level, BlockPos::new(4, 201, 4));
        assert_eq!(mob_state(&srv, bee).ai.state.target.as_ref().map(|t| t.id as i32), Some(expected));
    }
}

#[test]
fn a_player_in_another_level_does_not_suppress_a_fox_screech() {
    use beichen_server::gameplay::mobs::ambient::ambient_sound_now;

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.cmd("time set 18000");
    srv.tick_n(1);
    srv.player_mut(OVERWORLD_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let fox = scoped_mob(&mut srv, LevelId::OVERWORLD, "minecraft:fox", WITNESS_POS);
    let rng = srv.server.entity_random(fox).unwrap();
    for _ in 0..256 {
        if rng.clone().next_f32() < 0.1 {
            break;
        }
        rng.next_f32();
    }
    let roll = rng.clone();
    assert!(roll.clone().next_f32() < 0.1, "fixture requires a screech roll");
    assert_eq!(ambient_sound_now(&mut srv.server, fox), Some("minecraft:entity.fox.screech"));

    srv.player_mut(OVERWORLD_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    *srv.server.entity_random(fox).unwrap() = roll;
    assert_eq!(ambient_sound_now(&mut srv.server, fox), Some("minecraft:entity.fox.ambient"));
}

#[test]
fn a_player_in_another_level_cannot_hold_a_happy_ghast_still() {
    use beichen_player::entity::living::MobVariant;
    use beichen_server::gameplay::mobs::happy_ghast::pre_tick;

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let ghast = scoped_mob(&mut srv, NETHER, "minecraft:happy_ghast", WITNESS_POS);
    let height = f64::from(mob_state(&srv, ghast).dims().1);
    srv.server.entity_of_mut(ghast).unwrap().pos.y = WITNESS_POS.y - height / 2.0;
    pre_tick(&mut srv.server, ghast);
    assert!(matches!(mob_state(&srv, ghast).variant, MobVariant::HappyGhast { still_timeout: 0, .. }));

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    pre_tick(&mut srv.server, ghast);
    assert!(matches!(mob_state(&srv, ghast).variant, MobVariant::HappyGhast { still_timeout, .. } if still_timeout > 0));
}

#[test]
fn fangs_only_damage_players_in_their_level() {
    use beichen_player::entity::store::EntData;
    use beichen_server::gameplay::{entities::spawn_entity, mobs::illager::tick_fangs};

    let (mut srv, _overworld, _nether) = overlapping_players();
    let fangs = spawn_entity(
        &mut srv.server, NETHER,
        EntData::EvokerFangs { warmup: -7, life: 14, sent_spike_event: true, owner: None },
        Vec3::new(WITNESS_POS.x, WITNESS_POS.y + 0.4, WITNESS_POS.z), Vec3::ZERO, 0.0, 0.0, None,
    );
    let (before_overworld, before_nether) = (srv.health(OVERWORLD_WITNESS), srv.health(NETHER_WITNESS));
    tick_fangs(&mut srv.server, fangs);
    assert_eq!(srv.health(OVERWORLD_WITNESS), before_overworld);
    assert!(srv.health(NETHER_WITNESS) < before_nether);
}

#[test]
fn a_ravager_roar_only_damages_players_in_its_level() {
    let (mut srv, _overworld, _nether) = overlapping_players();
    let ravager = scoped_mob(&mut srv, NETHER, "minecraft:ravager", Vec3::new(6.5, 201.0, 4.5));
    let (before_overworld, before_nether) = (srv.health(OVERWORLD_WITNESS), srv.health(NETHER_WITNESS));
    beichen_server::gameplay::mobs::ravager::roar(&mut srv.server, ravager);
    assert_eq!(srv.health(OVERWORLD_WITNESS), before_overworld);
    assert!(srv.health(NETHER_WITNESS) < before_nether);
}

#[test]
fn a_shulker_bullet_only_collides_with_players_in_its_level() {
    use beichen_player::entity::store::EntData;
    use beichen_server::gameplay::{entities::spawn_entity, mobs::shulker::tick_bullet};

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let shoot = |srv: &mut TestServer| {
        spawn_entity(
            &mut srv.server, NETHER,
            EntData::ShulkerBullet {
                owner: None, target: None, move_dir: 0xff, flight_steps: 0, td_x: 0.0, td_y: 0.0, td_z: 0.0,
            },
            Vec3::new(3.5, 201.9, 4.5), Vec3::new(1.6, 0.0, 0.0), 0.0, 0.0, None,
        )
    };
    let bullet = shoot(&mut srv);
    tick_bullet(&mut srv.server, bullet);
    assert!(srv.server.entity_of(bullet).is_some_and(|e| !e.removed));

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let bullet = shoot(&mut srv);
    tick_bullet(&mut srv.server, bullet);
    assert!(srv.server.entity_of(bullet).is_none_or(|e| e.removed));
}

#[test]
fn sulfur_cube_contact_and_push_only_use_players_in_its_level() {
    use beichen_server::gameplay::mobs::sulfur_cube;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let cube = scoped_mob(&mut srv, NETHER, "minecraft:sulfur_cube", Vec3::new(4.8, 201.0, 4.5));
    sulfur_cube::set_sulfur_cube_content(&mut srv.server, cube, &mc_protocol::item::ItemStackTemplate {
        item: i32::from(mc_data::item::Item::from_name("minecraft:magma_block").unwrap().0),
        count: 1, patch: Default::default(),
    });
    let (before_overworld, before_nether) = (srv.health(OVERWORLD_WITNESS), srv.health(NETHER_WITNESS));
    srv.player_mut(OVERWORLD_WITNESS).last_known_speed = Vec3::new(0.5, 0.0, 0.0);
    srv.player_mut(NETHER_WITNESS).last_known_speed = Vec3::ZERO;
    sulfur_cube::post_tick(&mut srv.server, cube);
    assert_eq!(srv.health(OVERWORLD_WITNESS), before_overworld);
    assert!(srv.health(NETHER_WITNESS) < before_nether);
    assert_eq!(srv.server.entity_of(cube).unwrap().vel.x, 0.0, "only the foreign player moved");

    srv.player_mut(NETHER_WITNESS).last_known_speed = Vec3::new(0.5, 0.0, 0.0);
    sulfur_cube::post_tick(&mut srv.server, cube);
    assert!(srv.server.entity_of(cube).unwrap().vel.x > 0.0, "a local player can push the cube");
}

#[test]
fn a_wither_side_head_does_not_acquire_a_player_in_another_level() {
    use beichen_player::entity::living::MobVariant;
    use beichen_server::gameplay::mobs::wither::pre_tick;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let wither = scoped_mob(&mut srv, NETHER, "minecraft:wither", Vec3::new(6.5, 201.0, 4.5));
    srv.player_mut(NETHER_WITNESS).dead = true;
    pre_tick(&mut srv.server, wither);
    let MobVariant::Wither { target_b, target_c, .. } = mob_state(&srv, wither).variant else { panic!("not a wither") };
    assert_eq!((target_b, target_c), (0, 0));
}

/// `WitherBoss.customServerAiStep` (`WitherBoss`) with a SURVIVAL player in range on the
/// wither's own level: `getNearbyEntities(LivingEntity.class, …)` selects the player,
/// the head's `current` check (`level.getEntity`) accepts it, and `performRangedAttack`
/// fires a skull at it. The first head pick happens on the first tick (`nextHeadUpdate` 0); the next
/// cadence (`tickCount + 10 + nextInt(10)`) checks the target, so a skull must appear within
/// 20 ticks. Before the fix the store lookup rejected every player, so the head re-rolled forever.
/// The overworld player at the same coordinates must never become a side-head target.
#[test]
fn a_wither_side_head_acquires_and_fires_at_a_player_in_its_level() {
    use beichen_player::entity::living::MobVariant;
    use beichen_player::entity::store::EntData;
    use beichen_server::gameplay::mobs::wither::pre_tick;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let wither = scoped_mob(&mut srv, NETHER, "minecraft:wither", Vec3::new(6.5, 201.0, 4.5));
    let overworld_player = srv.eid(OVERWORLD_WITNESS);
    let mut first_skull_tick = None;
    for tick in 0..40 {
        pre_tick(&mut srv.server, wither);
        let MobVariant::Wither { target_b, target_c, .. } = mob_state(&srv, wither).variant else {
            panic!("not a wither")
        };
        assert!(
            target_b != overworld_player && target_c != overworld_player,
            "a side head targeted a player in another level at tick {tick}"
        );
        let fired = srv.server.level(NETHER).entities.iter().any(|e| {
            matches!(e.data, EntData::WitherSkull { owner: Some(o), .. } if o == wither)
        });
        if fired && first_skull_tick.is_none() {
            first_skull_tick = Some(tick);
        }
        srv.server.entity_of_mut(wither).unwrap().bump_tick();
    }
    let first = first_skull_tick.expect("the side head never fired at the player in its level");
    assert!(first <= 20, "first skull at tick {first}; vanilla cadence allows at most 19 after the first pick");
}

#[test]
fn an_elder_guardian_only_fatigues_players_in_its_level() {
    use beichen_server::gameplay::mobs::guardian::post_tick;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let guardian = scoped_mob(&mut srv, NETHER, "minecraft:elder_guardian", WITNESS_POS);
    let e = srv.server.entity_of_mut(guardian).unwrap();
    for _ in 0..(-(e.tick_count() + guardian)).rem_euclid(1200) {
        e.bump_tick();
    }
    let fatigue = mc_rules::effects::MobEffect::from_name("minecraft:mining_fatigue").unwrap().id;
    post_tick(&mut srv.server, guardian);
    assert!(!srv.player(OVERWORLD_WITNESS).effects.contains_key(&fatigue));
    assert!(srv.player(NETHER_WITNESS).effects.contains_key(&fatigue));
}

#[test]
fn a_stuck_arrow_cannot_be_picked_up_from_another_level() {
    use beichen_player::entity::store::EntData;

    let (mut srv, _overworld, _nether) = overlapping_players();
    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let arrow = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server, NETHER,
        EntData::Arrow {
            base_damage: 2.0, crit: false, pickup: 1, life: 0, in_ground: false,
            in_ground_time: 0, in_block_state: None, pierce: 0, owner: None, spectral: false,
            potion: None, fired_from_weapon: None, potion_scale: 1.0, pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(5.15, 203.0, 4.5), Vec3::new(0.0, -1.0, 0.0), 0.0, 0.0, None,
    );
    srv.tick_n(14);
    assert_eq!(srv.count_item(OVERWORLD_WITNESS, "arrow"), 0);
    assert!(srv.server.entity_of(arrow).is_some_and(|e| matches!(e.data, EntData::Arrow {
        in_ground: true, in_ground_time: 7.., ..
    })));

    srv.player_mut(NETHER_WITNESS).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(2);
    assert_eq!(srv.count_item(NETHER_WITNESS, "arrow"), 1);
}

#[test]
fn a_falling_anvil_only_damages_players_in_its_level() {
    let (mut srv, _overworld, _nether) = overlapping_players();
    let summoned = srv.cmd(concat!(
        "execute in minecraft:the_nether run summon minecraft:falling_block 4.5 209 4.5 ",
        "{BlockState:{Name:\"minecraft:anvil\"},HurtEntities:1b,FallHurtAmount:2.0f,FallHurtMax:40}"
    ));
    assert!(summoned.contains("Summoned"), "{summoned}");
    let (before_overworld, before_nether) = (srv.health(OVERWORLD_WITNESS), srv.health(NETHER_WITNESS));
    srv.tick_n(40);
    assert_eq!(srv.health(OVERWORLD_WITNESS), before_overworld);
    assert!(srv.health(NETHER_WITNESS) < before_nether);
}

#[test]
fn sword_sweeps_only_hit_players_in_the_attackers_level() {
    use beichen_server::gameplay::combat::handle_attack;

    let (mut srv, _overworld, _nether) = overlapping_players();
    let mut attacker = FakeClient::connect(&mut srv, "ScopeAttacker");
    srv.tp("ScopeAttacker", 2.5, 201.0, 4.5);
    srv.give("ScopeAttacker", "diamond_sword", 1);
    attacker.hold(&mut srv, "diamond_sword");
    let mut primary = FakeClient::connect(&mut srv, "ScopePrimary");
    srv.tp("ScopePrimary", 3.5, 201.0, 4.5);
    primary.sync(&mut srv, 4);
    let attacker_eid = srv.eid("ScopeAttacker");
    let primary_eid = srv.eid("ScopePrimary");
    let zombie = srv.summon("minecraft:zombie", 3.5, 201.0, 4.5, "{NoAI:1b}");
    for target in [primary_eid, zombie] {
        let p = srv.player_mut("ScopeAttacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.on_ground = true;
        p.delta = Vec3::ZERO;
        let (before_overworld, before_nether) = (srv.health(OVERWORLD_WITNESS), srv.health(NETHER_WITNESS));
        handle_attack(&mut srv.server, attacker_eid, target);
        assert_eq!(srv.health(NETHER_WITNESS), before_nether);
        assert!(srv.health(OVERWORLD_WITNESS) < before_overworld, "a local bystander took sweep damage");
        srv.tick_n(20);
    }
}

#[test]
fn global_sound_events_reach_other_levels_but_the_gamerule_can_scope_them() {
    use mc_data::math::BlockPos;

    let (mut srv, mut overworld, mut nether) = overlapping_players();
    let near = BlockPos::new(6, 201, 4);
    let far = BlockPos::new(100, 201, 4);
    let listener = BlockPos::new(4, 201, 4);
    for event_type in [1023, 1028, 1038] {
        overworld.clear_journal();
        nether.clear_journal();
        srv.server.broadcast_global_level_event_at(LevelId::OVERWORLD, event_type, far, 0);
        overworld.sync(&mut srv, 3);
        nether.sync(&mut srv, 3);
        let local = overworld.all::<wp::LevelEvent>().into_iter().find(|e| e.event_type == event_type).unwrap();
        let remote = nether.all::<wp::LevelEvent>().into_iter().find(|e| e.event_type == event_type).unwrap();
        assert!(local.global_event && remote.global_event);
        assert_eq!(local.pos, BlockPos::new(36, 201, 4), "distant source is clamped to 32 blocks");
        assert_eq!(remote.pos, listener, "a source in another level plays at the listener");
    }

    srv.cmd("gamerule global_sound_events false");
    overworld.clear_journal();
    nether.clear_journal();
    srv.server.broadcast_global_level_event_at(LevelId::OVERWORLD, 1038, near, 0);
    overworld.sync(&mut srv, 3);
    nether.sync(&mut srv, 3);
    let local = overworld.all::<wp::LevelEvent>().into_iter().find(|e| e.event_type == 1038).unwrap();
    assert!(!local.global_event);
    assert_eq!(local.pos, near);
    assert!(nether.all::<wp::LevelEvent>().iter().all(|e| e.event_type != 1038));
}

#[test]
fn quitting_removes_the_player_entity_only_from_its_trackers() {
    let (mut srv, mut overworld, mut nether) = overlapping_players();
    let mut quitter = FakeClient::connect(&mut srv, "ScopeQuitter");
    srv.tp("ScopeQuitter", WITNESS_POS.x + 2.0, WITNESS_POS.y, WITNESS_POS.z);
    quitter.sync(&mut srv, 4);
    let quitter_eid = srv.eid("ScopeQuitter");
    let overworld_eid = srv.eid(OVERWORLD_WITNESS);
    let nether_eid = srv.eid(NETHER_WITNESS);
    overworld.until_server(&mut srv, "Overworld player tracks quitter", 200, |s| {
        s.players.tracker.tracked[&quitter_eid].seen_by.contains(&overworld_eid)
    });
    assert!(!srv.server.players.tracker.tracked[&quitter_eid].seen_by.contains(&nether_eid));

    overworld.clear_journal();
    nether.clear_journal();
    quitter.quit(&mut srv);
    overworld.until_server(&mut srv, "quitter left", 200, |s| !s.players.players.contains_key(&quitter_eid));
    overworld.sync(&mut srv, 3);
    nether.sync(&mut srv, 3);
    let removed = |c: &FakeClient| c.all::<wp::RemoveEntities>().iter().any(|e| e.entity_ids.contains(&quitter_eid));
    assert!(removed(&overworld));
    assert!(!removed(&nether));
}

#[test]
fn an_overworld_rocket_launch_is_not_heard_at_the_same_coordinates_in_the_nether() {
    use mc_protocol::item::SoundEvent;

    let (mut srv, mut overworld, mut nether) = overlapping_players();
    overworld.clear_journal();
    nether.clear_journal();
    beichen_server::gameplay::entities::spawn_firework(
        &mut srv.server, LevelId::OVERWORLD, Vec3::new(6.5, 201.0, 4.5), None, None, &firework_stack(),
    );
    overworld.sync(&mut srv, 4);
    nether.sync(&mut srv, 4);
    let launch = SoundEvent::named("minecraft:entity.firework_rocket.launch");
    let heard = |c: &FakeClient| c.all::<wp::Sound>().iter().any(|s| s.sound == launch);
    assert!(heard(&overworld));
    assert!(!heard(&nether));
}

/// `ThrownEnderpearl.onHit` plays the teleport sound after the owner has moved, with no except
/// (`ThrownEnderpearl`). A cross-level owner's move is deferred to the
/// `CROSS_LEVEL` flush, so the sound must follow the move there. Broadcast at once it reaches the
/// pearl's level while the owner is still in the source level, and the owner is filtered out.
#[test]
fn a_pearl_crossing_levels_plays_its_teleport_sound_to_its_owner() {
    use beichen_player::entity::store::{EntData, ThrowableKind};
    use mc_protocol::item::SoundEvent;

    let (mut srv, mut overworld, _nether) = overlapping_players();
    let owner = srv.eid(OVERWORLD_WITNESS);
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:ender_pearl").expect("pearl"),
        count: 1,
        patch: Default::default(),
    };
    // A pearl that crossed a portal: it lies in the nether while its owner stands in the overworld.
    let pearl = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        NETHER,
        EntData::Throwable { kind: ThrowableKind::EnderPearl, owner: Some(owner), life: 0, stack, accel: 0.0 },
        Vec3::new(6.5, 201.0, 4.5),
        Vec3::ZERO,
        0.0,
        0.0,
        Some(owner),
    );
    overworld.clear_journal();
    beichen_server::gameplay::entities::pearl_hit_entity_for_test(&mut srv.server, pearl);
    overworld.sync(&mut srv, 4);
    assert_eq!(srv.player(OVERWORLD_WITNESS).level, NETHER, "the pearl dragged its owner through");
    let teleport = SoundEvent::named("minecraft:entity.player.teleport");
    assert!(
        overworld.all::<wp::Sound>().iter().any(|s| s.sound == teleport),
        "the owner did not hear the pearl's teleport sound"
    );
}

/// `ThrownEnderpearl.onHit` creates the 5% endermite in the pearl's
/// `ServerLevel` but snaps it to the owner's pre-teleport position and rotation
/// (`ThrownEnderpearl`). The source coordinates are intentional
/// even when the pearl crossed dimensions; moving the mite to the owner's
/// level would diverge from vanilla.
#[test]
fn a_cross_level_pearl_spawns_its_endermite_in_the_pearl_level_at_the_owner_position() {
    use beichen_player::entity::store::{EntData, ThrowableKind};
    use mc_random::GameRng;

    let (mut srv, mut overworld, _nether) = overlapping_players();
    srv.cmd("gamerule spawn_mobs true");
    srv.cmd("gamerule spawn_monsters true");
    let owner = srv.eid(OVERWORLD_WITNESS);
    srv.tp(OVERWORLD_WITNESS, -7.5, 203.0, 11.5);
    srv.player_mut(OVERWORLD_WITNESS).y_rot = 37.0;
    srv.player_mut(OVERWORLD_WITNESS).x_rot = -19.0;
    overworld.sync(&mut srv, 4);
    let owner_pos = srv.player(OVERWORLD_WITNESS).pos;
    let owner_rot = (srv.player(OVERWORLD_WITNESS).y_rot, srv.player(OVERWORLD_WITNESS).x_rot);
    assert_eq!(srv.player(OVERWORLD_WITNESS).level, LevelId::OVERWORLD);

    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:ender_pearl").expect("pearl"),
        count: 1,
        patch: Default::default(),
    };
    let pearl = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        NETHER,
        EntData::Throwable { kind: ThrowableKind::EnderPearl, owner: Some(owner), life: 0, stack, accel: 0.0 },
        Vec3::new(40.5, 201.0, 40.5),
        Vec3::ZERO,
        0.0,
        0.0,
        Some(owner),
    );
    // GameRng's first draw from seed 10 is 0.0333, inside vanilla's 5% roll.
    srv.server.entity_of_mut(pearl).expect("pearl").random = GameRng::from_seed(10);
    let before: Vec<i32> = srv.server.level(NETHER).entities.iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:endermite")
        .map(|e| e.eid)
        .collect();
    let overworld_before: Vec<i32> = srv.server.overworld().entities.iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:endermite")
        .map(|e| e.eid)
        .collect();

    beichen_server::gameplay::entities::pearl_hit_entity_for_test(&mut srv.server, pearl);

    let spawned: Vec<_> = srv.server.level(NETHER).entities.iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:endermite" && !before.contains(&e.eid))
        .map(|e| (e.feet_pos(), e.y_rot, e.x_rot))
        .collect();
    assert_eq!(spawned.len(), 1, "the forced 5% roll spawns one endermite");
    assert_eq!(spawned[0].0, owner_pos, "vanilla uses the owner's source coordinates");
    assert_eq!((spawned[0].1, spawned[0].2), owner_rot, "the mite keeps the owner's rotation");
    assert!(
        !srv.server.overworld().entities.iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:endermite" && !overworld_before.contains(&e.eid)),
        "the mite belongs to the pearl's level, not the owner's source level"
    );
}

/// `Level.playSound` draws a fresh seed per sound: `this.soundSeedGenerator.nextLong()` (`Level`).
/// Two sounds in one tick must not share a seed, which the tick count gave them before.
#[test]
fn two_sounds_in_one_tick_get_different_seeds() {
    use beichen_server::gameplay::entities::{broadcast_sound, SoundSource};
    use mc_protocol::item::SoundEvent;

    let (mut srv, mut overworld, _nether) = overlapping_players();
    overworld.clear_journal();
    let anvil = "minecraft:block.anvil.land";
    broadcast_sound(&srv.server, LevelId::OVERWORLD, anvil, WITNESS_POS, SoundSource::Blocks, 1.0, 1.0);
    broadcast_sound(&srv.server, LevelId::OVERWORLD, anvil, WITNESS_POS, SoundSource::Blocks, 1.0, 1.0);
    overworld.sync(&mut srv, 2);
    let event = SoundEvent::named(anvil);
    let seeds: Vec<i64> = overworld
        .all::<wp::Sound>()
        .iter()
        .filter(|s| s.sound == event)
        .map(|s| s.seed)
        .collect();
    assert_eq!(seeds.len(), 2, "both sounds reach the listener: {seeds:?}");
    assert_ne!(seeds[0], seeds[1], "two sounds in one tick share seed {}", seeds[0]);
}

/// Regression test: dynamic guest `set_listen_mask` updates must never clear
/// active native addon bits published via `set_native_listen_mask` (and vice versa).
#[test]
fn listen_mask_preserves_native_and_guest_channels_independently() {
    use beichen_server::gameplay::{EventKind, EventMask};

    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir())
        .expect("boot server");
    let native_mask = EventMask::EMPTY
        .with(EventKind::BlockPlace)
        .with(EventKind::BlockBreakExp)
        .with(EventKind::BlockDropItem)
        .with(EventKind::Chat)
        .with(EventKind::PrepareAnvil)
        .with(EventKind::Sneak)
        .with(EventKind::DeathCtx);
    let guest_mask = EventMask::EMPTY
        .with(EventKind::GuiClickApplied)
        .with(EventKind::InventoryChanged)
        .with(EventKind::EnderChestChanged);

    srv.server.set_native_listen_mask(native_mask);
    srv.server.set_listen_mask(guest_mask);
    for k in [
        EventKind::BlockPlace,
        EventKind::BlockBreakExp,
        EventKind::BlockDropItem,
        EventKind::Chat,
        EventKind::PrepareAnvil,
        EventKind::Sneak,
        EventKind::DeathCtx,
        EventKind::GuiClickApplied,
        EventKind::InventoryChanged,
        EventKind::EnderChestChanged,
    ] {
        assert!(srv.server.listens(k), "expected {k:?} to be active");
    }

    // Dynamic guest mask update shrinks guest bits -> native bits MUST stay set.
    srv.server.set_listen_mask(EventMask::EMPTY.with(EventKind::GuiClickApplied));
    assert!(srv.server.listens(EventKind::GuiClickApplied));
    assert!(!srv.server.listens(EventKind::InventoryChanged));
    assert!(srv.server.listens(EventKind::BlockPlace));
    assert!(srv.server.listens(EventKind::Chat));
    assert!(srv.server.listens(EventKind::PrepareAnvil));
    assert!(srv.server.listens(EventKind::Sneak));
    assert!(srv.server.listens(EventKind::DeathCtx));

    // Native mask update must preserve guest bits.
    srv.server.set_native_listen_mask(EventMask::EMPTY.with(EventKind::BlockPlace));
    assert!(srv.server.listens(EventKind::GuiClickApplied));
    assert!(srv.server.listens(EventKind::BlockPlace));
    assert!(!srv.server.listens(EventKind::Sneak));
}

/// Regression test: teleporting between a height-256 `minecraft:the_end` typed
/// level (16 sections) and height-384 `minecraft:overworld` (24 sections) must
/// never deliver a stale-dimension chunk across the `Respawn` boundary.
#[test]
fn end_to_overworld_cross_dimension_chunks_match_active_height() {
    use mc_protocol::Decode as _;
    use mc_protocol::VarInt;

    fn count_chunk_sections(body: &[u8]) -> usize {
        use mc_world::bits::BitStorage;
        use mc_world::ContainerKind;

        // Skip one PalettedContainer in its real 26.4 network form
        // (`PalettedContainer::write_network` / `Section::write_network` in
        // mc-world): u8 bits, then the palette — a lone VarInt id for Single
        // (0 bits), VarInt len + ids for indirect Linear/Hash (1..=8 bits),
        // nothing for Global above that — then packed longs with NO length
        // prefix (`writeFixedSizeLongArray`), counted by the encoder's own
        // `BitStorage::raw_len(bits, entry_count)`. Both kinds carry 4096
        // entries in 26.4 (`ContainerKind::entry_count`); biomes were
        // 64-entry (4x4x4) before 26.4, and assuming that here underskips
        // every biome container, misaligning all following sections.
        fn skip_container(sec: &mut &[u8], kind: ContainerKind) {
            use mc_protocol::Decode as _;
            use mc_protocol::VarInt;

            let bpe = sec[0];
            *sec = &sec[1..];
            if bpe == 0 {
                let _val = VarInt::decode(sec).expect("single palette value");
                return;
            }
            assert!(
                bpe <= kind.global_bits(),
                "{kind:?} bits-per-entry {bpe} exceeds its global width {}",
                kind.global_bits()
            );
            if bpe <= 8 {
                let plen = VarInt::decode(sec).expect("palette len").0 as usize;
                for _ in 0..plen {
                    let _ = VarInt::decode(sec).expect("palette entry");
                }
            }
            let longs = BitStorage::raw_len(bpe, kind.entry_count());
            *sec = &sec[longs * 8..];
        }

        let mut r = body;
        // Skip heightmaps: VarInt count + (VarInt type_id + VarInt long_count + 8*N bytes)
        let hm_count = VarInt::decode(&mut r).expect("hm_count").0 as usize;
        for _ in 0..hm_count {
            let _ty = VarInt::decode(&mut r).expect("hm_ty");
            let longs = VarInt::decode(&mut r).expect("hm_longs").0 as usize;
            r = &r[longs * 8..];
        }
        let sec_len = VarInt::decode(&mut r).expect("sec_len").0 as usize;
        let mut sec = &r[..sec_len];
        let mut sections = 0usize;
        while !sec.is_empty() {
            // Section (`Section::write_network`): non_empty_blocks (i16 BE)
            // + fluid_count (i16 BE), then block-state and biome containers.
            sec = &sec[4..];
            skip_container(&mut sec, ContainerKind::Blocks);
            skip_container(&mut sec, ContainerKind::Biomes);
            sections += 1;
        }
        sections
    }

    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures_dir())
        .expect("boot cross-level server");
    let custom_end = srv
        .server
        .add_level_typed("minecraft:custom_end_lobby", "minecraft:the_end", None)
        .expect("create typed end level");
    assert_eq!(srv.server.level(custom_end).world.range.height, 256);
    assert_eq!(srv.server.level(LevelId::OVERWORLD).world.range.height, 384);

    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "DimHeightBot");
    srv.tp("DimHeightBot", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    let eid = srv.eid("DimHeightBot");

    // Teleport Overworld (384 / 24 sections) -> custom_end_lobby (256 / 16 sections).
    c.clear_journal();
    srv.server
        .teleport_player(eid, custom_end, Vec3::new(0.5, 100.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 12);
    assert_eq!(srv.player("DimHeightBot").level, custom_end);
    assert_eq!(srv.player("DimHeightBot").chunk_sender.level_id(), custom_end.0);

    let end_pkts = c.packets();
    let end_respawn_idx = end_pkts
        .iter()
        .position(|(id, _)| *id == wp::Respawn::ID)
        .expect("Respawn packet into custom_end_lobby");
    let end_chunks: Vec<&[u8]> = end_pkts[end_respawn_idx + 1..]
        .iter()
        .filter(|(id, _)| *id == wp::LevelChunkWithLight::ID)
        .map(|(_, body)| &body[8..])
        .collect();
    assert!(
        !end_chunks.is_empty(),
        "expected chunks in custom_end_lobby after Respawn"
    );
    for ch in &end_chunks {
        assert_eq!(
            count_chunk_sections(ch),
            16,
            "every chunk after Respawn(the_end) must have exactly 16 sections"
        );
    }

    // Teleport custom_end_lobby (256 / 16 sections) -> Overworld (384 / 24 sections).
    c.clear_journal();
    srv.server
        .teleport_player(eid, LevelId::OVERWORLD, Vec3::new(64.5, 201.0, 64.5), 0.0, 0.0);
    c.sync(&mut srv, 12);
    assert_eq!(srv.player("DimHeightBot").level, LevelId::OVERWORLD);
    assert_eq!(
        srv.player("DimHeightBot").chunk_sender.level_id(),
        LevelId::OVERWORLD.0
    );

    let ow_pkts = c.packets();
    let ow_respawn_idx = ow_pkts
        .iter()
        .position(|(id, _)| *id == wp::Respawn::ID)
        .expect("Respawn packet into overworld");
    let ow_chunks: Vec<&[u8]> = ow_pkts[ow_respawn_idx + 1..]
        .iter()
        .filter(|(id, _)| *id == wp::LevelChunkWithLight::ID)
        .map(|(_, body)| &body[8..])
        .collect();
    assert!(
        !ow_chunks.is_empty(),
        "expected chunks in overworld after Respawn"
    );
    for ch in &ow_chunks {
        assert_eq!(
            count_chunk_sections(ch),
            24,
            "every chunk after Respawn(overworld) must have exactly 24 sections (height 384)"
        );
    }
}
