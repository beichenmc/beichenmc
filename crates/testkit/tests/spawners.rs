//! M5 mob spawners in-process.
//!
//! - A `/setblock`-placed blaze spawner with an alive non-spectator player
//!   within `RequiredPlayerRange` (16) spawns blazes within 800 ticks
//!   (`BaseSpawner.serverTick`, `BaseSpawner`).
//! - `MaxNearbyEntities` gates the per-cycle spawn count.
//! - With no player in range the spawner stops entirely
//!   (`EntityGetter.hasNearbyAlivePlayer`, `EntityGetter`).
//! - `delay`/`SpawnData`/`SpawnPotentials` round-trip through
//!   `BaseSpawner.save`/`load` (`BaseSpawner`).
//! - A spawn egg retargets the spawner (`SpawnEggItem.useOn` →
//!   `SpawnerBlockEntity.setEntityId`) and pushes the block-entity data
//!   packet.
//! - Breaking a spawner drops 15..43 XP (`SpawnerBlock.spawnAfterBreak`).

use beichen_player::entity::store::EntData;
use beichen_player::{GAMEMODE_CREATIVE, GAMEMODE_SURVIVAL};
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::spawner::{CustomSpawnRules, SpawnData, SpawnPotential, Spawner};
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};

const N: &str = "SpawnT";

fn boot(gamemode: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    // Night: `Monster.getWalkTargetValue` (`-getPathfindingCostFromLightLevels`)
    // needs `maxLocalRawBrightness <= 12` (overworld); sky darken 11 puts the
    // open-air spawn volume at 4.
    srv.cmd("time set 18000");
    (srv, c)
}

/// A deterministic spawn arena: stone floor at y=200, clear air above.
fn arena(srv: &mut TestServer) {
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 205 4 minecraft:air");
}

/// `/setblock` a spawner and retarget it to `minecraft:blaze` through the
/// live list (`Spawner.setEntityId`, the same call the egg path makes).
fn place_blaze_spawner(srv: &mut TestServer, pos: BlockPos) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:spawner",
        pos.x, pos.y, pos.z
    ));
    assert!(!out.contains("rror"), "setblock spawner: {out}");
    let level = srv.player(N).level;
    let lvl = srv.server.level_mut(level);
    lvl.world.ensure_spawner(pos);
    let mut random = lvl.world_ticks.random;
    let s = lvl.world.spawner_mut(pos).expect("spawner registered on setblock");
    s.set_entity_id("minecraft:blaze", &mut random);
    lvl.world_ticks.random = random;
}

fn blaze_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:blaze")
        .count()
}

/// Freeze + persist every blaze: `no_ai` keeps them where they spawned so
/// the near-entity accounting is stable, `persistence_required` blocks the
/// random despawn pass while the player is far away.
fn freeze_blazes(srv: &mut TestServer) {
    for e in srv.server.overworld_mut().entities.iter_mut() {
        if let EntData::Mob(m) = &mut e.data {
            if m.type_name() == "minecraft:blaze" {
                m.no_ai = true;
                m.persistence_required = true;
            }
        }
    }
}

#[test]
fn blaze_spawner_spawns_blazes_near_player() {
    let (mut srv, mut c) = boot(GAMEMODE_CREATIVE);
    c.sync(&mut srv, 8);
    arena(&mut srv);
    let pos = BlockPos::new(0, 201, 0);
    place_blaze_spawner(&mut srv, pos);
    srv.tick_until("a blaze spawns from the spawner", 800, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:blaze")
    });
    assert!(blaze_count(&srv) > 0, "spawner produced a blaze");

    // The tick persisted the live state into the BE compound
    // (`BaseSpawner.save`): re-armed Delay, one potential, blaze entity.
    let level = srv.player(N).level;
    let world = &srv.server.level(level).world;
    let be = world.block_entity(pos).expect("spawner BE written by the tick");
    assert_eq!(be.get_str("id"), Some("minecraft:mob_spawner"));
    let delay = be.get_short("Delay").expect("Delay");
    assert!(delay > 0, "delay re-armed after a spawn, got {delay}");
    assert_eq!(be.get_short("RequiredPlayerRange"), Some(16));
    assert_eq!(be.get_short("SpawnCount"), Some(4));
    assert_eq!(be.get_short("MaxNearbyEntities"), Some(6));
    assert_eq!(be.get_list("SpawnPotentials").map(|l| l.len()), Some(1));
    let sd = be.get_compound("SpawnData").expect("SpawnData");
    assert_eq!(
        sd.get_compound("entity").and_then(|e| e.get_str("id")),
        Some("minecraft:blaze")
    );
}

#[test]
fn spawner_respects_max_nearby_entities() {
    let (mut srv, mut c) = boot(GAMEMODE_CREATIVE);
    c.sync(&mut srv, 8);
    arena(&mut srv);
    let pos = BlockPos::new(0, 201, 0);
    place_blaze_spawner(&mut srv, pos);
    {
        let level = srv.player(N).level;
        let world = &mut srv.server.level_mut(level).world;
        let s = world.spawner_mut(pos).expect("registered");
        // Fast cycles so the cap is reached inside the tick budget.
        s.min_spawn_delay = 1;
        s.max_spawn_delay = 2;
        s.spawn_count = 4;
        s.max_nearby_entities = 2;
        s.spawn_delay = 0;
    }
    for _ in 0..600 {
        srv.tick_n(1);
        freeze_blazes(&mut srv);
    }
    let n = blaze_count(&srv);
    assert!(n >= 1, "spawner produced nothing");
    assert!(n <= 2, "maxNearbyEntities 2 exceeded: {n} blazes");
}

#[test]
fn spawner_stops_when_no_player_in_range() {
    let (mut srv, mut c) = boot(GAMEMODE_CREATIVE);
    c.sync(&mut srv, 8);
    arena(&mut srv);
    let pos = BlockPos::new(0, 201, 0);
    place_blaze_spawner(&mut srv, pos);
    {
        let level = srv.player(N).level;
        let world = &mut srv.server.level_mut(level).world;
        let s = world.spawner_mut(pos).expect("registered");
        s.min_spawn_delay = 1;
        s.max_spawn_delay = 2;
        s.spawn_count = 4;
        s.spawn_delay = 0;
    }
    srv.tick_until("first blaze", 300, |s| {
        s.overworld()
            .entities
            .iter()
            .any(|e| !e.removed && e.kind.type_name() == "minecraft:blaze")
    });
    // Freeze + persist the spawned blazes before leaving so the count cannot
    // change for any reason other than the spawner itself.
    freeze_blazes(&mut srv);
    let before = blaze_count(&srv);
    // 100 blocks away: outside `RequiredPlayerRange` 16.
    srv.tp(N, 100.5, 201.0, 0.5);
    srv.tick_n(5);
    srv.tick_n(200);
    assert_eq!(
        blaze_count(&srv),
        before,
        "no spawns without a player in range"
    );
}

#[test]
fn spawner_nbt_round_trips_and_tag_strips_potentials() {
    let mut s = Spawner::default();
    s.spawn_delay = 123;
    s.min_spawn_delay = 100;
    s.max_spawn_delay = 400;
    s.spawn_count = 2;
    s.max_nearby_entities = 3;
    s.required_player_range = 8;
    s.spawn_range = 2;

    let mut sd = SpawnData::default();
    sd.set_entity_id("minecraft:skeleton");
    sd.rules = Some(CustomSpawnRules {
        block_light: Some((0, 7)),
        sky_light: None,
    });
    s.next_spawn_data = Some(sd);
    s.potentials = vec![
        SpawnPotential {
            data: {
                let mut d = SpawnData::default();
                d.set_entity_id("minecraft:zombie");
                d
            },
            weight: 3,
        },
        SpawnPotential {
            data: {
                let mut d = SpawnData::default();
                d.set_entity_id("minecraft:spider");
                d
            },
            weight: 1,
        },
    ];

    let mut nbt = Compound::new();
    nbt.put_str("id", "minecraft:mob_spawner");
    nbt.put_int("x", 0);
    s.to_nbt(&mut nbt);
    let s2 = Spawner::from_nbt(&nbt);
    assert_eq!(s2.spawn_delay, 123);
    assert_eq!(s2.min_spawn_delay, 100);
    assert_eq!(s2.max_spawn_delay, 400);
    assert_eq!(s2.spawn_count, 2);
    assert_eq!(s2.max_nearby_entities, 3);
    assert_eq!(s2.required_player_range, 8);
    assert_eq!(s2.spawn_range, 2);
    assert_eq!(s2.potentials.len(), 2);
    assert_eq!(s2.potentials[0].weight, 3);
    assert_eq!(
        s2.potentials[0].data.entity_id(),
        Some("minecraft:zombie")
    );
    assert_eq!(s2.potentials[1].data.entity_id(), Some("minecraft:spider"));
    let sd2 = s2.next_spawn_data.expect("SpawnData");
    assert_eq!(sd2.entity_id(), Some("minecraft:skeleton"));
    let rules = sd2.rules.expect("custom_spawn_rules");
    assert_eq!(rules.block_light, Some((0, 7)));
    assert_eq!(rules.sky_light, None);
    assert!(rules.is_valid_position(7, 15));
    assert!(!rules.is_valid_position(8, 15));

    // `SpawnerBlockEntity.getUpdateTag` — the client packet payload drops
    // `SpawnPotentials`.
    let mut update = Compound::new();
    update.put_str("id", "minecraft:mob_spawner");
    s.update_tag(&mut update);
    assert!(update.get("SpawnPotentials").is_none());
    assert!(update.get("SpawnData").is_some());

    // `WeightedList.getRandom` — every draw from a non-empty list returns an
    // entry; a single non-zero entry always draws.
    let mut rng = mc_random::LegacyRandomSource::new(1);
    for _ in 0..50 {
        assert!(beichen_world::spawner::draw_potential(&s.potentials, &mut rng).is_some());
    }
    let one = vec![SpawnPotential {
        data: {
            let mut d = SpawnData::default();
            d.set_entity_id("minecraft:blaze");
            d
        },
        weight: 1,
    }];
    for _ in 0..50 {
        let drawn = beichen_world::spawner::draw_potential(&one, &mut rng).expect("draw");
        assert_eq!(drawn.entity_id(), Some("minecraft:blaze"));
    }
    // Zero-weight entries never draw.
    let zero = vec![SpawnPotential {
        data: {
            let mut d = SpawnData::default();
            d.set_entity_id("minecraft:blaze");
            d
        },
        weight: 0,
    }];
    assert!(beichen_world::spawner::draw_potential(&zero, &mut rng).is_none());
}

#[test]
fn spawn_egg_retargets_spawner_and_sends_be_data() {
    for (gamemode, remaining) in [(GAMEMODE_CREATIVE, 1), (GAMEMODE_SURVIVAL, 0)] {
        let (mut srv, mut c) = boot(gamemode);
        c.sync(&mut srv, 8);
        let pos = BlockPos::new(0, 201, 0);
        srv.cmd("setblock 0 201 0 minecraft:spawner");
        c.sync(&mut srv, 2);
        // Empty spawner: no entity to spawn yet.
        let level = srv.player(N).level;
        {
            let world = &srv.server.level(level).world;
            let s = world
                .spawner(pos)
                .expect("registered");
            assert!(s.next_spawn_data.as_ref().and_then(|d| d.entity_id()).is_none());
        }
        srv.give(N, "blaze_spawn_egg", 1);
        c.hold(&mut srv, "blaze_spawn_egg");
        assert_eq!(c.inv_count("minecraft:blaze_spawn_egg"), 1);
        c.clear_journal();
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 2);
        let world = &srv.server.level(level).world;
        let s = world.spawner(pos).expect("still registered");
        assert_eq!(
            s.next_spawn_data.as_ref().and_then(|d| d.entity_id()),
            Some("minecraft:blaze"),
            "the egg retargeted the spawner"
        );
        // `SpawnerBlockEntity.getUpdatePacket` went out with the new SpawnData.
        assert!(
            c.saw::<mc_protocol::packets::play_clientbound_world::BlockEntityData>(),
            "block entity data packet after the retarget"
        );
        // SpawnEggItem.useOn shrinks the stack (`SpawnEggItem`),
        // but creative restores its count (`ServerPlayerGameMode`).
        // Read both server and client inventories: the namespaced mirror lookup
        // used to return zero even while the creative player still had the egg.
        assert_eq!(srv.count_item(N, "minecraft:blaze_spawn_egg"), remaining);
        assert_eq!(c.inv_count("minecraft:blaze_spawn_egg"), remaining);
    }
}

/// A spawner needs a pickaxe for its drops (`requiresCorrectToolForDrops`,
/// `Blocks`): `ServerPlayerGameMode.destroyBlock` runs
/// `playerDestroy` — and with it `spawnAfterBreak`'s XP — only when
/// `hasCorrectToolForDrops` (`ServerPlayerGameMode`), so the
/// player mines it with an iron pickaxe here.
#[test]
fn breaking_spawner_drops_spawner_xp() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.sync(&mut srv, 8);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe 1"));
    c.hold(&mut srv, "iron_pickaxe");
    let pos = BlockPos::new(2, 201, 0);
    // Stand ~4.5 blocks from the spawner: inside the 6-block break reach,
    // outside the orb's immediate pickup box, so the award stays observable
    // as an orb regardless of the tick it lands on.
    srv.tp(N, 6.5, 201.0, 0.5);
    let xp_before = srv.player(N).xp_total;
    srv.cmd("setblock 2 201 0 minecraft:spawner");
    c.sync(&mut srv, 2);
    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(c.block_at(pos), Some("minecraft:air"), "spawner must break");
    // `SpawnerBlock.spawnAfterBreak` drops `15 + nextInt(15) + nextInt(15)`
    // XP. The award is one orb (`ExperienceOrb.award` denomination split is
    // skipped) that the nearby player may already have absorbed —
    // `ExperienceOrb.playerTouch` grants the full value and removes the orb —
    // so measure live orb values plus the player's gained total experience
    // (`Player.xp_total`), which cannot double-count.
    let orbs: i32 = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            // `value * count`: a merged orb pays `value` per pickup.
            EntData::Orb { value, count, .. } => Some(*value * *count),
            _ => None,
        })
        .sum();
    let gained = srv.player(N).xp_total - xp_before;
    let xp = orbs + gained;
    assert!(
        (15..=43).contains(&xp),
        "SpawnerBlock.spawnAfterBreak drops 15..43 xp, got {xp} (orbs {orbs}, gained {gained})"
    );
    // No item form without silk touch either (vanilla has no spawner item).
    assert_eq!(srv.item_entities().len(), 0);
}

/// The same break by hand: no correct tool, so `ServerPlayerGameMode.destroyBlock`
/// never reaches `playerDestroy` (`ServerPlayerGameMode`) and the
/// spawner pays no XP (B5's old gameplay arm paid it regardless of the tool).
#[test]
fn breaking_spawner_by_hand_drops_no_xp() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    srv.tp(N, 6.5, 201.0, 0.5);
    let xp_before = srv.player(N).xp_total;
    srv.cmd("setblock 2 201 0 minecraft:spawner");
    c.sync(&mut srv, 2);
    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(c.block_at(pos), Some("minecraft:air"), "spawner must break");
    let orbs: i32 = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some(*value * *count),
            _ => None,
        })
        .sum();
    let gained = srv.player(N).xp_total - xp_before;
    assert_eq!((orbs, gained), (0, 0), "a hand-broken spawner pays no XP");
    assert_eq!(srv.item_entities().len(), 0);
}

#[test]
fn has_nearby_alive_player_filters_spectators_and_dead() {
    use beichen_world::access::PlayerProbe;
    use beichen_world::spawner::has_nearby_alive_player;
    let probe = |x: f64, spectator: bool, alive: bool| PlayerProbe {
        eid: 0,
        pos: mc_data::math::Vec3::new(x, 0.0, 0.0),
        chunk: mc_data::math::ChunkPos::new(0, 0),
        spectator,
        creative: false,
        alive,
        sneaking: false,
        open_chest: None,
    };
    let near = vec![probe(1.0, false, true)];
    assert!(has_nearby_alive_player(0.5, 0.5, 0.5, 16, &near));
    let far = vec![probe(100.0, false, true)];
    assert!(!has_nearby_alive_player(0.5, 0.5, 0.5, 16, &far));
    let spectator = vec![probe(1.0, true, true)];
    assert!(!has_nearby_alive_player(0.5, 0.5, 0.5, 16, &spectator));
    let dead = vec![probe(1.0, false, false)];
    assert!(!has_nearby_alive_player(0.5, 0.5, 0.5, 16, &dead));
    // Negative range matches any player (vanilla `range < 0`).
    assert!(has_nearby_alive_player(0.5, 0.5, 0.5, -1, &far));
    // NBT round-trip of a fresh spawner (no SpawnData written until
    // `setEntityId`/the first delay).
    let mut nbt = Compound::new();
    Spawner::default().to_nbt(&mut nbt);
    assert!(matches!(nbt.get("SpawnData"), None | Some(Tag::Compound(_))));
}

/// `BaseSpawner.load` reads `SpawnPotentials` as present when the key exists, even as an empty
/// list, so no `WeightedList.of(nextSpawnData)` fallback runs (`BaseSpawner`). A
/// structure spawner stored that way (`write_spawner_entity_id`) must save back the same empty
/// list through the chunk-unload persist, and carry the `components` key every full
/// `BlockEntity.saveWithoutMetadata` writes (`BlockEntity`).
#[test]
fn a_stored_empty_spawn_potentials_list_stays_empty_through_load_and_save() {
    let (mut srv, _client) = boot(GAMEMODE_SURVIVAL);
    arena(&mut srv);
    let pos = BlockPos::new(0, 201, 0);
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:spawner", pos.x, pos.y, pos.z));
    assert!(!out.contains("rror"), "setblock spawner: {out}");
    let level = srv.player(N).level;
    let world = &mut srv.server.level_mut(level).world;
    let mut be = world.block_entity(pos).cloned().expect("spawner BE");
    be.insert("SpawnPotentials", Tag::List(mc_nbt::List::new()));
    world.set_block_entity(pos, be);
    world.ensure_spawner(pos);
    world.unload_spawners_in_chunk(mc_data::math::ChunkPos::new(0, 0));
    let be = world.block_entity(pos).expect("spawner BE after persist");
    assert_eq!(be.get_list("SpawnPotentials").map(|l| l.len()), Some(0));
    assert!(matches!(be.get("components"), Some(Tag::Compound(c)) if c.is_empty()));
}
