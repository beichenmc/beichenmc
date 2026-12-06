//! `EnderDragon.tickDeath` → `EnderDragonFight.setDragonKilled`
//! (`EnderDragon`, `EnderDragonFight`): a fight
//! dragon that runs out of health finishes its 200-tick death animation, and
//! the fight lights the exit portal and lays the egg on the first kill.
//! Also pins the two seams that broke this on a real End world: the arena
//! chunks stay resident while the boss bar has players (`TicketType.DRAGON`),
//! and a dragon loaded from disk re-adopts its fight by UUID
//! (`EnderDragon.aiStep`, `EnderDragon`).

use std::path::Path;

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};

const END: LevelId = LevelId(2);
const NAME: &str = "EndKill";

fn dragon_eid(srv: &TestServer) -> Option<i32> {
    srv.server
        .level(END)
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Dragon(_)))
        .map(|e| e.eid)
}

fn count_blocks(srv: &TestServer, name: &str) -> usize {
    let w = &srv.server.level(END).world;
    let (lo, hi) = (srv.server.level(END).spec.min_y, 100);
    let mut n = 0;
    for y in lo..hi {
        for x in -3..=3 {
            for z in -3..=3 {
                if w.block_state(BlockPos::new(x, y, z)).block().name() == name {
                    n += 1;
                }
            }
        }
    }
    n
}

#[test]
fn fight_dragon_death_lights_the_exit_portal_and_lays_the_egg() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot crosslevel fixture");
    srv.cmd("gamerule fall_damage false");
    let mut client = FakeClient::connect(&mut srv, NAME);
    client.sync(&mut srv, 8);
    let eid = srv.eid(NAME);
    srv.server.teleport_player(eid, END, Vec3::new(0.5, 90.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 8);
    assert_eq!(srv.player(NAME).level, END);

    // The arena player arms `TicketType.DRAGON`: radius-9 chunks around
    // (0, 0) are requested and kept resident; the fight then creates its
    // dragon (no saved dragon UUID). The spawn gate is `isArenaLoaded`
    // (`EnderDragonFight`): the -8..=8 square (ticket distance 8)
    // and the origin's 3x3 entity chunks. The radius-9 ring is not part of
    // that gate, so the dragon can spawn while the outer ring is still loading
    // (region-read installs are budgeted per tick, `CHUNK_INSTALLS_PER_TICK`).
    client.until_server(&mut srv, "fight dragon created", 4000, |s| {
        s.level(END).entities.iter().any(|e| matches!(e.data, EntData::Dragon(_)))
    });
    // Wait for the ticket to bring the whole radius-9 area in (bounded), then
    // assert residency below.
    client.until_server(&mut srv, "dragon ticket area resident", 4000, |s| {
        (-9..=9).all(|x| (-9..=9).all(|z| s.level(END).world.chunk(ChunkPos::new(x, z)).is_some()))
    });
    for (x, z) in [(9, 9), (-9, -9), (9, -9), (-9, 9)] {
        assert!(
            srv.server.level(END).world.chunk(ChunkPos::new(x, z)).is_some(),
            "dragon ticket must keep arena chunk ({x}, {z}) resident"
        );
    }
    let dragon = dragon_eid(&srv).unwrap();
    let fight_uuid = beichen_server::gameplay::end_fight::dragon_uuid(&srv.server, END);
    assert_eq!(fight_uuid, srv.server.level(END).entities.get(dragon).map(|e| e.uuid));

    // A dragon read back from disk carries no fight link: drop it and the
    // next dragon tick must re-adopt the fight by UUID.
    if let Some(e) = srv.server.level_mut(END).entities.get_mut(dragon) {
        if let EntData::Dragon(d) = &mut e.data {
            d.fight = false;
        }
    }
    srv.tick_n(2);
    let relinked = srv
        .server
        .level(END)
        .entities
        .get(dragon)
        .is_some_and(|e| matches!(&e.data, EntData::Dragon(d) if d.fight));
    assert!(relinked, "the loaded dragon must re-adopt the fight by UUID");

    assert_eq!(count_blocks(&srv, "minecraft:end_portal"), 0, "no exit portal before the kill");
    // Out of health: `isDeadOrDying` starts the 200-tick `tickDeath`.
    if let Some(e) = srv.server.level_mut(END).entities.get_mut(dragon) {
        if let EntData::Dragon(d) = &mut e.data {
            d.health = 0.0;
        }
    }
    client.until_server(&mut srv, "dragon death animation finished", 400, |s| {
        s.level(END).entities.get(dragon).is_none()
    });
    assert!(beichen_server::gameplay::end_fight::has_previously_killed(&srv.server, END));
    assert_eq!(count_blocks(&srv, "minecraft:end_portal"), 20, "the exit portal lights on the kill");
    assert_eq!(count_blocks(&srv, "minecraft:dragon_egg"), 1, "the first kill lays the egg");
}

/// `Player.attack` → `EndCrystal.hurtServer` (`EndCrystal`): a
/// melee hit destroys a (non-invulnerable) crystal — before, the
/// non-living melee path only removed arrows, so a crystal punched in
/// survival never broke.
#[test]
fn melee_hit_destroys_an_end_crystal() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot crosslevel fixture");
    srv.setup_platform();
    let mut client = FakeClient::connect(&mut srv, "CrystalPuncher");
    srv.tp("CrystalPuncher", 0.5, 201.0, 0.5);
    client.sync(&mut srv, 8);
    // Center pos: the crystal is 2 tall, so its feet sit on the platform.
    let crystal = beichen_server::gameplay::mobs::crystal::spawn_crystal(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(2.5, 202.0, 0.5),
        false,
        None,
    );
    client.sync(&mut srv, 4);
    client.attack(&mut srv, crystal);
    client.sync(&mut srv, 4);
    assert!(
        srv.server.level(LevelId::OVERWORLD).entities.get(crystal).is_none(),
        "a punched end crystal must be destroyed"
    );
}

/// `EnderDragon.checkCrystals` (`EnderDragon`): while a live
/// crystal is the dragon's `nearestCrystal`, every 10th tick with
/// `health < maxHealth` restores exactly 1.0 HP. Removing that crystal stops
/// the healing (`isRemoved` → `nearestCrystal = null`), which is what makes
/// breaking the crystals the actual mechanic of the fight.
#[test]
fn a_live_crystal_heals_the_dragon_one_per_ten_ticks() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot crosslevel fixture");
    srv.cmd("gamerule fall_damage false");
    let mut client = FakeClient::connect(&mut srv, NAME);
    client.sync(&mut srv, 8);
    let eid = srv.eid(NAME);
    srv.server.teleport_player(eid, END, Vec3::new(0.5, 90.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 8);
    client.until_server(&mut srv, "fight dragon created", 4000, |s| {
        s.level(END).entities.iter().any(|e| matches!(e.data, EntData::Dragon(_)))
    });
    let dragon = dragon_eid(&srv).expect("the fight dragon");

    // One crystal right beside the dragon so it becomes `nearestCrystal`.
    let dragon_pos = srv.server.level(END).entities.get(dragon).map(|e| e.pos).unwrap();
    let crystal = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        END,
        EntData::Crystal(Box::new(
            beichen_player::entity::crystal::CrystalData::new(None, false),
        )),
        Vec3::new(dragon_pos.x + 2.0, dragon_pos.y, dragon_pos.z),
        Vec3::default(),
        0.0,
        0.0,
        None,
    );
    // Wound the dragon so the `health < maxHealth` gate passes.
    let wounded = {
        let e = srv.server.level_mut(END).entities.get_mut(dragon).unwrap();
        let EntData::Dragon(d) = &mut e.data else { panic!() };
        // `EnderDragon.createAttributes` MAX_HEALTH is 200.0
        // (EnderDragon).
        d.health = 180.0;
        d.health
    };
    srv.tick_n(40); // four 10-tick healing windows
    let healed = {
        let e = srv.server.level(END).entities.get(dragon).unwrap();
        let EntData::Dragon(d) = &e.data else { panic!() };
        d.health
    };
    assert!(
        healed > wounded,
        "a live nearest crystal heals 1 HP per 10 ticks (EnderDragon): \
         {wounded} -> {healed}"
    );

    // Remove the crystal: `checkCrystals` clears `nearestCrystal`, so the
    // dragon stops healing.
    if let Some(e) = srv.server.level_mut(END).entities.get_mut(crystal) {
        e.removed = true;
    }
    let before = {
        let e = srv.server.level(END).entities.get(dragon).unwrap();
        let EntData::Dragon(d) = &e.data else { panic!() };
        d.health
    };
    srv.tick_n(40);
    let after = {
        let e = srv.server.level(END).entities.get(dragon).unwrap();
        let EntData::Dragon(d) = &e.data else { panic!() };
        d.health
    };
    assert!(
        after <= before,
        "with the crystal gone the dragon stops healing: {before} -> {after}"
    );
}

/// The `SUMMONING_PILLARS` spike explosion: `level.explode(null, cx + 0.5F,
/// height, cz + 0.5F, 5.0F, Level.ExplosionInteraction.BLOCK)`
/// (`DragonRespawnStage`),
/// which `Level.explode` maps to
/// `getDestroyType(GameRules.BLOCK_EXPLOSION_DROP_DECAY)`
/// (`ServerLevel`; default `true` at
/// `GameRules`). The live stage
/// clears the 21³ box around the spike immediately before the blast
/// (`DragonRespawnStage`), so the rule can only be seen on a field
/// the blast actually reaches — that is what this test builds.
#[test]
fn respawn_spike_blast_honors_block_explosion_drop_decay() {
    let (destroyed, dropped) = spike_blast(false);
    assert!(
        destroyed > 100,
        "the blast must actually destroy the field (it destroyed {destroyed})"
    );
    assert_eq!(
        dropped, destroyed,
        "`block_explosion_drop_decay false` must drop every destroyed dirt block"
    );
    let (destroyed, dropped) = spike_blast(true);
    assert!(
        destroyed > 100,
        "the blast must actually destroy the field (it destroyed {destroyed})"
    );
    assert!(
        dropped > 0 && dropped < destroyed,
        "with the vanilla default (`true`) the decayed drops must be a strict subset \
         (dropped {dropped} of {destroyed})"
    );
}

/// A dirt field around the spike's 5.0-radius blast, exploded by
/// [`beichen_server::gameplay::end_fight::explode_respawn_spike`]:
/// `(destroyed dirt blocks, dirt items dropped)`.
fn spike_blast(decay: bool) -> (usize, usize) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    if !decay {
        let out = srv.cmd("gamerule block_explosion_drop_decay false");
        assert!(
            !out.contains("rror") && !out.contains("Unknown"),
            "gamerule write failed: {out}"
        );
        assert!(
            !beichen_world::gamerules::get_bool(
                &srv.server.core.gamerules,
                beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
            ),
            "the rule must read back false: {out}"
        );
    }
    // `radius * (0.7..1.3)` reaches 6.5 from the (0.5, 206.0, 0.5) centre; the
    // field spans it and stays inside the force-loaded platform.
    srv.cmd("fill -8 201 -8 8 211 8 minecraft:dirt");
    assert_eq!(
        srv.block_name(BlockPos::new(0, 201, 0)),
        "minecraft:dirt",
        "the field must be in place"
    );
    let spike = mc_worldgen::feature::end::EndSpike {
        center_x: 0,
        center_z: 0,
        radius: 1,
        height: 206,
        guarded: false,
    };
    beichen_server::gameplay::end_fight::explode_respawn_spike(
        &mut srv.server,
        LevelId::OVERWORLD,
        &spike,
    );
    let mut destroyed = 0;
    for x in -8..=8 {
        for y in 201..=211 {
            for z in -8..=8 {
                if srv
                    .server
                    .overworld()
                    .world
                    .block_state(BlockPos::new(x, y, z))
                    .is_air()
                {
                    destroyed += 1;
                }
            }
        }
    }
    let dropped: i32 = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == "minecraft:dirt" => Some(stack.count),
            _ => None,
        })
        .sum();
    (destroyed, dropped as usize)
}

/// The arena gate must cover **every** arena chunk, not just the one row
/// vanilla's literal loop reads.
///
/// `EnderDragonFight.isArenaLoaded` (`EnderDragonFight`) checks
/// `-8 <= x <= 8` but its z-loop reads
/// `for (int z = 8 + chunkOrigin.z(); z <= 8 + chunkOrigin.z(); z++)`,
/// so only the z = 8 row gates the fight. Vanilla tolerates that because
/// `Level.setBlock` loads the target chunk synchronously
/// (`getChunk(x, z, ChunkStatus.FULL, true)`), so a tick that starts with the
/// rest of the arena still arriving still places its pillars, crystals, gateways
/// and exit portal. The port's `Level::set_block` → `World::write_block` returns
/// `None` for an absent chunk (`crates/beichen-world/src/state.rs:2195`) and the
/// write is dropped, so a partial arena would silently lose those writes.
#[test]
fn the_fight_waits_for_every_arena_chunk() {
    use beichen_server::gameplay::end_fight;

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir("test-crosslevel", fixtures).expect("boot crosslevel fixture");
    srv.cmd("gamerule fall_damage false");
    let mut client = FakeClient::connect(&mut srv, "ArenaGate");
    client.sync(&mut srv, 8);
    let eid = srv.eid("ArenaGate");
    srv.server.teleport_player(eid, END, Vec3::new(0.5, 90.0, 0.5), 0.0, 0.0);
    client.sync(&mut srv, 8);
    client.until_server(&mut srv, "dragon ticket area resident", 4000, |s| {
        (-9..=9).all(|x| (-9..=9).all(|z| s.level(END).world.chunk(ChunkPos::new(x, z)).is_some()))
    });
    assert!(
        end_fight::arena_loaded(&srv.server, END, BlockPos::ZERO),
        "the whole arena is resident"
    );

    // Fresh fight, no dragon, then one arena chunk goes away. A tick must not
    // spawn the dragon while the gate is false; with the chunk back, it must.
    let dragon = dragon_eid(&srv).expect("the first dragon");
    srv.server.remove_entity(dragon);
    srv.server.level_mut(END).dragon_fight = None;
    let taken = ChunkPos::new(5, 0);
    let chunk = srv
        .server
        .level_mut(END)
        .world
        .chunks
        .remove(&taken)
        .expect("arena chunk (5, 0) is resident");
    assert!(
        !end_fight::arena_loaded(&srv.server, END, BlockPos::ZERO),
        "({}, {}) is part of the arena the fight writes into",
        taken.x,
        taken.z
    );
    end_fight::tick_fight(&mut srv.server);
    assert!(
        dragon_eid(&srv).is_none(),
        "the fight must not run while an arena chunk is absent (the vanilla literal z = 8 row would let it)"
    );
    srv.server.level_mut(END).world.chunks.insert(taken, chunk);
    end_fight::tick_fight(&mut srv.server);
    assert!(dragon_eid(&srv).is_some(), "the fight resumes once the arena is resident again");
}
