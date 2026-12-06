//! Gameplay checks for the advancement predicates the port now models: the `biomes` and
//! `structures` location predicates, `looking_at`, the lightning `type_specific` and bystander
//! checks, the jukebox `match_tool` on an item used on a block, the ominous-banner `equipment`
//! components, and the subject-player distance origin. A `nbt` predicate is an
//! `NbtPredicate` over the entity's saved tag.
//!
//! Vanilla anchors:
//! - `ServerPlayer.doTick` raises `LOCATION` every 20 ticks (`ServerPlayer`).
//! - `EntityPredicate.createContext(player, entity)` puts ORIGIN at the player
//!   (`EntityPredicate`), so `distance` is measured from the player.
//! - `LightningStrikeTrigger.trigger` (`LightningStrikeTrigger`): the bolt and every
//!   entity in its 15-block box are checked against `lightning` and `bystander`.
//! - `ServerPlayerGameMode.useItemOn` raises `ITEM_USED_ON_BLOCK` (`ServerPlayerGameMode`).
//! - `PlayerPredicate.looking_at` (`PlayerPredicate`).
//! - `SpyglassItem.getUseDuration` (`SpyglassItem`): 1200 ticks of `using_item`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use beichen_player::entity::living::SLOT_HEAD;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::advancements::{self, tree};
use beichen_server::gameplay::raids;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::chunkgen::ChunkGenerator;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::Identifier;

const N: &str = "Predicates";
const ADVENTURING_TIME: &str = "minecraft:adventure/adventuring_time";
const SPYGLASS_AT_GHAST: &str = "minecraft:adventure/spyglass_at_ghast";
const LIGHTNING_ROD: &str = "minecraft:adventure/lightning_rod_with_villager_no_fire";
const JUKEBOX_MEADOWS: &str = "minecraft:adventure/play_jukebox_in_meadows";
const VOLUNTARY_EXILE: &str = "minecraft:adventure/voluntary_exile";
const FIND_FORTRESS: &str = "minecraft:nether/find_fortress";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    (srv, c)
}

fn criterion_done(srv: &TestServer, eid: i32, id: &str, criterion: &str) -> bool {
    advancements::state_of(&srv.server, eid)
        .and_then(|s| s.progress(id))
        .is_some_and(|p| p.is_criterion_done(criterion))
}

/// The criteria of `id` the player has completed.
fn criteria_done(srv: &TestServer, eid: i32, id: &str) -> BTreeSet<String> {
    let t = tree();
    let idx = t.index_of(id).unwrap_or_else(|| panic!("{id} missing"));
    t.node(idx)
        .advancement
        .criteria
        .keys()
        .filter(|c| criterion_done(srv, eid, id, c))
        .cloned()
        .collect()
}

/// Pump the client one tick at a time until `done` holds, within `limit` ticks.
fn run_until(srv: &mut TestServer, c: &mut FakeClient, limit: u32, what: &str, done: impl Fn(&TestServer) -> bool) {
    for _ in 0..limit {
        if done(srv) {
            return;
        }
        c.sync(srv, 1);
    }
    assert!(done(srv), "{what}: not reached within {limit} ticks");
}

/// Summon a vanilla entity and return its eid (the last one of that type).
fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain pillager can roll the 6% patrol-leader
    // banner and random equipment, and these tests read the raid/ominous state.
    srv.summon_plain(kind, x, y, z)
}

/// Give the biome quart (the 4x4x4 cell `LevelChunkSection` stores biomes in) holding `pos` the
/// biome `name`. `ServerLevel.getBiome` reads it back through `World::biome_at`.
fn set_biome(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let id = mc_data::synced::entry_id("minecraft:worldgen/biome", name).unwrap_or_else(|| panic!("{name} is a biome"));
    let chunk = srv
        .server
        .overworld_mut()
        .world
        .chunks
        .get_mut(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
        .expect("the platform chunk is resident");
    let idx = chunk.chunk.section_index(pos.y).expect("section for the position");
    let section = chunk.chunk.section_mut(idx).expect("section present");
    section.biomes.set(
        ((pos.x & 15) >> 2) as usize,
        ((pos.y & 15) >> 2) as usize,
        ((pos.z & 15) >> 2) as usize,
        id,
    );
}

// ---------------------------------------------------------------------------
// `location.biomes` — adventure/adventuring_time
// ---------------------------------------------------------------------------

/// `adventuring_time` has one `location` criterion per biome. Standing in a biome for one `LOCATION`
/// tick completes that biome's criterion and no other.
#[test]
fn standing_in_a_biome_completes_only_its_adventuring_time_criterion() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let before = criteria_done(&srv, eid, ADVENTURING_TIME);

    set_biome(&mut srv, BlockPos::new(0, 201, 0), "minecraft:badlands");
    run_until(&mut srv, &mut c, 60, "badlands criterion", |s| {
        criterion_done(s, eid, ADVENTURING_TIME, "minecraft:badlands")
    });

    let gained: BTreeSet<String> = criteria_done(&srv, eid, ADVENTURING_TIME).difference(&before).cloned().collect();
    assert_eq!(gained, BTreeSet::from(["minecraft:badlands".to_string()]), "one biome visit, one criterion");
}

// ---------------------------------------------------------------------------
// `location.structures` — nether/find_fortress
// ---------------------------------------------------------------------------

fn nether_level(srv: &TestServer) -> LevelId {
    let nether = Identifier::new("minecraft", "the_nether");
    let idx = srv.server.worlds.levels.iter().position(|l| l.dimension == nether).expect("the nether is loaded");
    LevelId(idx as u8)
}

/// Generate `chunk` through the generator pool and wait for it. A chunk's structure references
/// (what `structure_piece_at` reads) exist only once the chunk has been generated.
fn generate(generator: &ChunkGenerator, chunk: ChunkPos) {
    generator.request(chunk);
    let deadline = Instant::now() + Duration::from_secs(60);
    while generator.pending() > 0 {
        assert!(Instant::now() < deadline, "chunk {chunk:?} did not generate");
        generator.drain();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A block inside a fortress piece. The fortress starts nearest the origin are found through
/// `started_structures`; each start chunk is generated, then its columns are probed with
/// `structure_piece_at` (`StructureManager.getStructureWithPieceAt`).
fn block_in_a_fortress_piece(srv: &TestServer, level: LevelId) -> Option<BlockPos> {
    let generator = srv.server.level(level).world.generator.as_ref()?;
    let is_fortress = |name: &str| name == "minecraft:fortress";
    for radius in 0..=24i32 {
        for cx in -radius..=radius {
            for cz in -radius..=radius {
                if cx.abs().max(cz.abs()) != radius {
                    continue;
                }
                let chunk = ChunkPos::new(cx, cz);
                if !generator.started_structures(chunk).iter().any(|s| s == "minecraft:fortress") {
                    continue;
                }
                generate(generator, chunk);
                for x in (cx * 16)..(cx * 16 + 16) {
                    for z in (cz * 16)..(cz * 16 + 16) {
                        for y in 32..=120 {
                            let pos = BlockPos::new(x, y, z);
                            if generator.structure_piece_at(pos, &is_fortress) {
                                return Some(pos);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// `find_fortress`: a player standing inside a generated fortress piece completes the `location`
/// criterion on its next `LOCATION` tick (`LocationPredicate.matches` → `getStructureWithPieceAt`).
#[test]
fn standing_in_a_fortress_piece_completes_find_fortress() {
    let mut srv = TestServer::with_profile_dir("test-nether-generate", fixtures_dir()).expect("boot nether");
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    let eid = srv.eid(N);
    let nether = nether_level(&srv);
    let inside = block_in_a_fortress_piece(&srv, nether).expect("a fortress piece within 24 chunks of spawn");

    srv.server.teleport_player(
        eid,
        nether,
        Vec3::new(f64::from(inside.x) + 0.5, f64::from(inside.y), f64::from(inside.z) + 0.5),
        0.0,
        0.0,
    );
    run_until(&mut srv, &mut c, 120, "find_fortress", |s| criterion_done(s, eid, FIND_FORTRESS, "fortress"));
    assert_eq!(srv.server.player_level(eid), nether, "the player stands in the nether");
}

// ---------------------------------------------------------------------------
// `type_specific/player.looking_at` — adventure/spyglass_at_ghast
// ---------------------------------------------------------------------------

/// Aim the player's view at the centre of `ghast` (it drifts while the spyglass is up).
fn aim_at_ghast(srv: &mut TestServer, c: &mut FakeClient, ghast: i32) {
    let g = srv.server.entity_of(ghast).expect("the ghast is alive").pos;
    c.look_at(srv, Vec3::new(g.x, g.y + 2.0, g.z));
}

/// `spyglass_at_ghast`: `using_item` with the spyglass, `looking_at` a ghast. The view ray must hit
/// the ghast (`PlayerPredicate`). Looking away, the same use does not complete it.
#[test]
fn looking_at_a_ghast_through_a_spyglass_completes_spyglass_at_ghast() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let ghast = summon(&mut srv, "ghast", 8.5, 201.0, 0.5);
    srv.give(N, "spyglass", 1);
    c.hold(&mut srv, "spyglass");

    c.look_at(&mut srv, Vec3::new(-8.0, 202.6, 0.5));
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 6);
    assert!(!criterion_done(&srv, eid, SPYGLASS_AT_GHAST, "spyglass_at_ghast"), "the ghast is behind the player");

    look_until_spyglass_at_ghast(&mut srv, &mut c, ghast, eid, 60);
}

/// Re-aims at the ghast every tick until the criterion completes, within `limit` ticks.
fn look_until_spyglass_at_ghast(srv: &mut TestServer, c: &mut FakeClient, ghast: i32, eid: i32, limit: u32) {
    for _ in 0..limit {
        if criterion_done(srv, eid, SPYGLASS_AT_GHAST, "spyglass_at_ghast") {
            return;
        }
        aim_at_ghast(srv, c, ghast);
        c.sync(srv, 1);
    }
    assert!(criterion_done(srv, eid, SPYGLASS_AT_GHAST, "spyglass_at_ghast"), "spyglass_at_ghast not reached");
}

// ---------------------------------------------------------------------------
// `type_specific/lightning` + `bystander` — adventure/lightning_rod_with_villager_no_fire
// ---------------------------------------------------------------------------

/// A strike within 30 blocks with a villager in the bolt's 15-block box, and no block set on fire.
/// Without the villager the same strike does not complete the criterion (`bystander`).
#[test]
fn a_strike_with_a_villager_nearby_and_no_fire_completes_lightning_rod_with_villager_no_fire() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    // `LightningBolt`: the bolt's `spawnFire` (the `blocks_set_on_fire` count) runs only on
    // Normal and Hard, so Easy is the difficulty where the strike sets nothing alight.
    srv.server.core.config.difficulty = "easy".into();

    summon(&mut srv, "lightning_bolt", 9.5, 201.0, 0.5);
    c.sync(&mut srv, 60);
    assert!(!criterion_done(&srv, eid, LIGHTNING_ROD, "lightning_rod_with_villager_no_fire"), "no villager in reach");

    summon(&mut srv, "villager", 4.5, 201.0, 0.5);
    summon(&mut srv, "lightning_bolt", 9.5, 201.0, 0.5);
    run_until(&mut srv, &mut c, 60, "lightning_rod_with_villager_no_fire", |s| {
        criterion_done(s, eid, LIGHTNING_ROD, "lightning_rod_with_villager_no_fire")
    });
}

// ---------------------------------------------------------------------------
// `item_used_on_block` with `location_check.biomes` + `match_tool` — adventure/play_jukebox_in_meadows
// ---------------------------------------------------------------------------

fn has_record(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("has_record") == Some("true")
}

/// A music disc inserted into a jukebox in a meadow completes the criterion; the same disc in a
/// plains jukebox does not. `location_check` reads the biome of the clicked jukebox.
#[test]
fn playing_a_disc_on_a_jukebox_in_a_meadow_completes_play_jukebox_in_meadows() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let plains = BlockPos::new(4, 201, 0);
    let meadow = BlockPos::new(-4, 201, 0);
    set_biome(&mut srv, plains, "minecraft:plains");
    set_biome(&mut srv, meadow, "minecraft:meadow");
    srv.cmd("setblock 4 201 0 minecraft:jukebox");
    srv.cmd("setblock -4 201 0 minecraft:jukebox");
    srv.give(N, "music_disc_13", 2);
    c.hold(&mut srv, "music_disc_13");
    c.sync(&mut srv, 2);

    c.place(&mut srv, plains, 1);
    c.sync(&mut srv, 3);
    assert!(has_record(&srv, plains), "the disc went into the plains jukebox");
    assert!(!criterion_done(&srv, eid, JUKEBOX_MEADOWS, "play_jukebox_in_meadows"), "not a meadow");

    // Each disc is its own stack (max stack size 1): the next one has to be brought into the hand.
    c.hold(&mut srv, "music_disc_13");
    c.place(&mut srv, meadow, 1);
    c.sync(&mut srv, 3);
    assert!(has_record(&srv, meadow), "the disc went into the meadow jukebox");
    run_until(&mut srv, &mut c, 20, "play_jukebox_in_meadows", |s| {
        criterion_done(s, eid, JUKEBOX_MEADOWS, "play_jukebox_in_meadows")
    });
}

// ---------------------------------------------------------------------------
// `equipment.head.components` (exact `banner_patterns` + `item_name`) — adventure/voluntary_exile
// ---------------------------------------------------------------------------

/// Put `stack` on a mob's head.
fn wear_head(srv: &mut TestServer, mob: i32, stack: ItemStack) {
    let e = srv.server.entity_of_mut(mob).expect("the mob is alive");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    m.living.equipment[SLOT_HEAD] = stack;
}

/// Punch a mob to death with the player's fist, so the real mob death path builds the victim view
/// (head equipment included) and raises `PLAYER_KILLED_ENTITY` for the player.
fn punch_to_death(srv: &mut TestServer, c: &mut FakeClient, mob: i32) {
    let e = srv.server.entity_of_mut(mob).expect("the mob is alive");
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    m.living.health = 1.0;
    c.look_at(srv, srv.server.entity_of(mob).expect("alive").pos);
    c.attack(srv, mob);
    c.sync(srv, 2);
    let dead = matches!(&srv.server.entity_of(mob).expect("the mob is still tracked").data, EntData::Mob(m) if m.living.health <= 0.0);
    assert!(dead, "the punch killed the mob");
}

/// A pillager with a plain white banner does not complete `voluntary_exile`: the head's
/// `banner_patterns` and `item_name` must match the ominous banner exactly. The raid's ominous
/// banner (`Raid.getOminousBannerInstance`) does.
#[test]
fn a_raider_in_an_ominous_banner_completes_voluntary_exile() {
    let (mut srv, mut c) = boot();
    let eid = srv.eid(N);
    let plain_pillager = summon(&mut srv, "pillager", 1.5, 201.0, 0.5);
    let plain = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:white_banner").expect("white banner"),
        count: 1,
        patch: Default::default(),
    };
    wear_head(&mut srv, plain_pillager, plain);
    punch_to_death(&mut srv, &mut c, plain_pillager);
    assert!(!criterion_done(&srv, eid, VOLUNTARY_EXILE, "voluntary_exile"), "a plain banner is not an ominous one");

    let ominous_pillager = summon(&mut srv, "pillager", 1.5, 201.0, -1.5);
    let ominous = raids::ominous_banner_item().expect("the ominous banner builds");
    wear_head(&mut srv, ominous_pillager, ominous);
    punch_to_death(&mut srv, &mut c, ominous_pillager);
    assert!(criterion_done(&srv, eid, VOLUNTARY_EXILE, "voluntary_exile"), "the raid banner completes it");
}

// ---------------------------------------------------------------------------
// `distance` origin = the player — adventure/sniper_duel
// ---------------------------------------------------------------------------

const SNIPER_DUEL: &str = "minecraft:adventure/sniper_duel";

fn skeleton_at(x: f64) -> mc_loot::EntityInfo<'static> {
    mc_loot::EntityInfo {
        type_name: Some("minecraft:skeleton"),
        is_living: true,
        pos: Some([x, 201.0, 0.5]),
        ..Default::default()
    }
}

/// `sniper_duel` wants a skeleton at least 50 blocks horizontally away from the player
/// (`EntityPredicate.createContext` → ORIGIN = the player). The distance is from the killer, not from
/// the skeleton: a kill 30 blocks out does not pass, one 60 blocks out does.
#[test]
fn a_skeleton_shot_from_50_blocks_away_completes_sniper_duel() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    let arrow = mc_loot::DamageSourceInfo {
        damage_type: Some("minecraft:arrow"),
        direct_entity: None,
        source_entity: None,
        is_direct: true,
    };

    advancements::killed(&mut srv.server, eid, mc_advancements::TriggerKind::PlayerKilledEntity, &skeleton_at(30.0), &arrow);
    assert!(!criterion_done(&srv, eid, SNIPER_DUEL, "killed_skeleton"), "29.5 blocks is short of 50");

    advancements::killed(&mut srv.server, eid, mc_advancements::TriggerKind::PlayerKilledEntity, &skeleton_at(60.0), &arrow);
    assert!(criterion_done(&srv, eid, SNIPER_DUEL, "killed_skeleton"), "59.5 blocks passes the minimum");
}
