//! A chunk that exists only as ring support (`World::halo`: the 3×3 a ticking
//! chunk's post-processing replay needs — `ChunkMap.prepareTickingChunk`,
//! `ChunkMap`) is at generation status `FULL` but below
//! `FullChunkStatus.ENTITY_TICKING` (`ChunkLevel`): vanilla ticks
//! it only once it is promoted, its `EntityTickList` only ever holds entities
//! of `ENTITY_TICKING` chunks (`PersistentEntitySectionManager`)
//! and only a sendable chunk is encoded.
//!
//! The halo chunk here is installed exactly the way the live server installs
//! one: a pending promotion asks for its 3×3 (`request_missing_ring`), the
//! position lands in `World::halo`, and the region response installs it.
//!
//! Coverage: no random ticks (crops do not grow, with the promoted centre as
//! the control), no entity ticks (a falling mob does not move, and does once
//! the chunk is promoted), no packet body or frame, and a view request
//! (`request_load`) promotes it to a ticking, encoded chunk.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::chunkio::IoResp;
use beichen_world::state::ChunkStatus;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::Chunk;

const CENTER: ChunkPos = ChunkPos { x: 70, z: 70 };
/// Ring support, one step east of the centre. The player's view is 2 chunks
/// (`view_distance` has a floor of 2, `Server`), so the centre is
/// placed 3 chunks east of the player's chunk to keep HALO outside the view
/// while the simulation distance still covers it.
const HALO: ChunkPos = ChunkPos { x: 71, z: 70 };
/// The player's own chunk. CENTER is 3 chunks east of it: `view_distance = 2`
/// covers chunks −2..+2, so CENTER is outside the view too — which is only
/// true if the player is placed relative to CENTER deliberately (below).
const BOT_CHUNK: ChunkPos = ChunkPos { x: CENTER.x - 3, z: CENTER.z };
const BOT: &str = "HaloBot";

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// A 16×16 block of wheat on farmland in the chunk's middle y, so a random-tick
/// pass that does reach the chunk grows some of it with certainty.
fn plant_field(chunk: &mut Chunk, cp: ChunkPos) {
    let base_y = 70;
    for dx in 0..16 {
        for dz in 0..16 {
            let x = cp.x * 16 + dx;
            let z = cp.z * 16 + dz;
            chunk.set_block(BlockPos::new(x, base_y - 1, z), named("minecraft:farmland"));
            chunk.set_block(BlockPos::new(x, base_y, z), named("minecraft:wheat"));
        }
    }
}

fn field_age(srv: &TestServer, cp: ChunkPos) -> u32 {
    let mut total = 0;
    for dx in 0..16 {
        for dz in 0..16 {
            let pos = BlockPos::new(cp.x * 16 + dx, 70, cp.z * 16 + dz);
            total += srv
                .server
                .overworld()
                .world
                .block_state(pos)
                .property("age")
                .and_then(|a| a.parse::<u32>().ok())
                .unwrap_or(0);
        }
    }
    total
}

/// Boot with the centre chunk pending promotion, so its ring request installs
/// `HALO` as ring support; all eight neighbours are answered so the centre
/// actually promotes. Returns the server and the halo mob's eid.
fn boot() -> (TestServer, i32, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    // The player stands in the centre with a 0-chunk view, so nothing requests
    // the halo chunk as a ticking chunk while simulation distance still covers
    // it (the live view-edge layout the ring gate creates).
    // View 2 (the floor, `Server`), simulation 4: the centre chunk is
    // inside the simulation range but outside the view, so random ticks would
    // reach it if it ticked — the control — while nothing in the view requests
    // the halo chunk.
    srv.server.core.config.view_distance = 2;
    srv.server.core.config.simulation_distance = 4;
    srv.setup_platform();

    // The bot joins before the ring fixture exists. The handshake is real socket I/O and ticks run
    // unpaced, so the number of ticks a join takes varies with host load (130 to 240 in the
    // flaking runs). The fixture's halo chunk has no ticket or view until the bot is placed, and
    // the port unloads an unviewed chunk after 200 ticks (`World::tick`, the 10 s grace), so a
    // fixture built before the join could age out before the placement (`ring-check` ticks at
    // join 200+: HALO unloaded, `is_halo` false). Joining first keeps the fixture's ticks few.
    // `FakeClient::connect` returns before the server has a player; `sync` waits for it.
    let mut client = FakeClient::connect(&mut srv, BOT);
    client.sync(&mut srv, 20);
    assert!(
        srv.server.players.players.values().any(|_| true),
        "the bot joined before the fixture places it"
    );
    let mut halo_chunk = Some(Chunk::new(HALO, HeightRange::OVERWORLD));
    plant_field(halo_chunk.as_mut().unwrap(), HALO);
    // A chest: a block entity that must stay out of the ticking lists.
    halo_chunk
        .as_mut()
        .unwrap()
        .set_block(BlockPos::new(HALO.x * 16 + 9, 80, HALO.z * 16 + 9), named("minecraft:chest"));
    // The ring request below also issues a real region read for HALO, and its
    // answer lands later, on wall-clock IO time. That answer would overwrite the
    // injected chunk with an empty one: the field and the chest vanish, and a
    // cow dropped onto the field falls through it (or, when the field is still
    // there, dies on landing). The same planted chunk is therefore also saved to
    // the overworld's region storage first, so the real answer carries identical
    // data whichever response lands last.
    {
        let mut buf = Vec::new();
        let tag = mc_world::chunk_to_nbt(halo_chunk.as_ref().unwrap());
        mc_nbt::write_named("", &tag, &mut buf).expect("serialise the halo chunk");
        srv.server.overworld().world.io.save(HALO, buf);
    }

    let mut centre = Chunk::new(CENTER, HeightRange::OVERWORLD);
    plant_field(&mut centre, CENTER);
    // A mark forces the centre through `take_post_process_ready`, whose ring
    // request is what puts `HALO` in the halo set.
    centre.mark_post_processing(BlockPos::new(CENTER.x * 16 + 1, 70, CENTER.z * 16 + 1));

    {
        let world = &mut srv.server.overworld_mut().world;
        world.on_io_resp(IoResp::Loaded { sky_top: None, pos: CENTER, chunk: Some(centre), error: None });
    }
    // The ring request runs in the post-processing drain, which the server
    // budgets by wall-clock time (`promote_budget.affordable`, `server.rs`).
    // Under load the share can be spent before the centre is reached, so the
    // mark may need more than one tick: pump until it lands, as the promotion
    // walk below does, instead of assuming the first tick did it.
    for _ in 0..200 {
        if srv.server.overworld().world.is_halo(HALO) {
            break;
        }
        srv.tick();
    }
    assert!(
        srv.server.overworld().world.is_halo(HALO),
        "the ring request marked HALO as ring support"
    );
    // Answer every neighbour's read; HALO brings the crops and the chest.
    for dx in -1..=1 {
        for dz in -1..=1 {
            if (dx, dz) == (0, 0) {
                continue;
            }
            let pos = ChunkPos::new(CENTER.x + dx, CENTER.z + dz);
            let chunk = if pos == HALO { halo_chunk.take().expect("halo chunk") } else { Chunk::new(pos, HeightRange::OVERWORLD) };
            srv.server.overworld_mut().world.on_io_resp(IoResp::Loaded {
                sky_top: None,
                pos,
                chunk: Some(chunk),
                error: None,
            });
        }
    }
    // The promotion walk: the centre's 3×3 is complete, so it promotes and
    // takes its ticking half; HALO stays ring support.
    //
    // `ChunkMap.prepareTickingChunk`'s replay is charged against a wall-clock
    // share (`IoBudget`, `Server::CHUNK_PROMOTE_COST`) so a promotion storm
    // cannot stall a tick: under load the remaining share can be 0 and the
    // promotion then waits for the next chunk-IO phase. That budget is the
    // port's own (vanilla promotes when the neighbourhood settles), so a test
    // must pump rather than assume one tick — this is the flake both
    // `ring_support_chunk_is_not_encoded` and
    // `crop_in_a_ring_support_chunk_does_not_grow` had. The assertions below
    // are unchanged; only the "how many ticks" assumption is gone.
    for _ in 0..64 {
        if srv.server.overworld().world.chunk(CENTER).map(|c| c.status)
            == Some(ChunkStatus::Full)
            && srv.server.overworld().world.is_ticking(CENTER)
        {
            break;
        }
        srv.tick();
    }
    assert_eq!(
        srv.server.overworld().world.chunk(CENTER).map(|c| c.status),
        Some(ChunkStatus::Full),
        "the centre promoted"
    );
    assert!(
        !srv.server.overworld().world.is_ticking(HALO),
        "the halo chunk is resident but not ticking"
    );

    // The player stands in `BOT_CHUNK`: three chunks west of CENTER and four
    // west of HALO, so neither is in the 2-chunk view while both are inside
    // the 2-chunk simulation distance of the centre.
    srv.tp(BOT, f64::from(BOT_CHUNK.x * 16) + 8.5, 70.0, f64::from(BOT_CHUNK.z * 16) + 8.5);
    // The tp's ticket refresh runs in the chunk-IO phase, which is budgeted
    // the same way: pump until the player's ticket has been published instead
    // of assuming the first tick did it.
    for _ in 0..64 {
        srv.tick();
        if srv.server.overworld().world.is_entity_ticking(HALO) {
            break;
        }
    }
    assert!(
        srv.server.overworld().world.is_halo(HALO),
        "the 0-chunk view never re-requested the halo chunk"
    );
    // The player's simulation ticket must actually cover the halo chunk
    // (`ChunkLevel.isEntityTicking`), or the control has nothing to promote.
    assert!(
        srv.server.overworld().world.is_entity_ticking(HALO),
        "the placed player's simulation ticket covers the halo chunk \
         (level {}, want <= 31)",
        srv.server.overworld().world.tickets().level(HALO)
    );
    // A short drop: the cow lands on the planted field from 2.5 blocks. From 90 it
    // fell about 20 blocks, and fall damage (10 health) killed it on landing.
    let mob = summon(&mut srv, "cow", f64::from(HALO.x * 16) + 4.5, 72.5, f64::from(HALO.z * 16) + 4.5);
    (srv, mob, client)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`; a plain cow rolls no variant that matters here,
    // but the helper is the shared summon seam, so it stays uniform.
    srv.summon_plain(kind, x, y, z)
}

/// The real random-tick section (`ServerChunkCache.forEachBlockTickingChunk`
/// → `ServerLevel.tickChunk`, ServerChunkCache), at a speed high
/// enough that a chunk inside the section grows most of its field.
fn random_ticks(srv: &mut TestServer, n: u32) {
    // `GameRules.RULE_RANDOMTICKING` (`GameRules`, default 3): set high
    // so a chunk that IS in the section grows its field with certainty. The
    // stream stays vanilla — only the roll count per chunk changes.
    srv.server
        .core.gamerules
        .insert(beichen_world::gamerules::rules::RANDOM_TICK_SPEED.to_string(), 4096);
    let level = srv.server.overworld().id;
    for _ in 0..n {
        let mut ctx = srv.server.level_ctx(level);
        beichen_world::ticks::tick_level_random(&mut ctx);
    }
}

#[test]
fn ring_support_chunk_is_resident_at_full_but_not_ticking() {
    let (srv, _mob, _c) = boot();
    let world = &srv.server.overworld().world;
    assert!(world.chunk(HALO).is_some(), "the ring request loaded the chunk");
    assert_eq!(
        world.chunk(HALO).unwrap().status,
        ChunkStatus::Full,
        "it reached generation status FULL"
    );
    assert!(!world.is_ticking(HALO), "but not ENTITY_TICKING (ChunkLevel)");
    assert!(world.is_ticking(CENTER), "the promoted centre is ticking");
}

#[test]
fn ring_support_chunk_is_not_encoded() {
    let (mut srv, _mob, _c) = boot();
    let world = &mut srv.server.overworld_mut().world;
    assert!(
        world.packet_body(HALO).is_none(),
        "a chunk below FULL is not encoded (ChunkMap.playerLoadedChunk)"
    );
    assert!(
        world.framed_chunk(HALO, None).is_none(),
        "nor framed: nothing is sent before prepareTickingChunk"
    );
    assert!(world.packet_body(CENTER).is_some(), "the ticking centre encodes");
}

#[test]
fn crop_in_a_ring_support_chunk_does_not_grow() {
    let (mut srv, _mob, _c) = boot();
    let halo_before = field_age(&srv, HALO);
    let centre_before = field_age(&srv, CENTER);
    random_ticks(&mut srv, 40);
    assert!(
        field_age(&srv, CENTER) > centre_before,
        "control: the promoted centre chunk is in the random-tick section"
    );
    assert_eq!(
        field_age(&srv, HALO),
        halo_before,
        "the ring-support chunk is not: no random ticks below ENTITY_TICKING"
    );
}

/// A mob high above the ground in the halo chunk, given downward velocity: if
/// it ticked, it would fall. After a view request promotes the chunk it does.
#[test]
fn mob_in_a_ring_support_chunk_does_not_move() {
    let (mut srv, mob, _c) = boot();
    srv.server.entity_of_mut(mob).expect("mob").vel = mc_data::math::Vec3::new(0.0, -1.0, 0.0);
    let before = srv.server.entity_of(mob).expect("mob").pos;
    for _ in 0..40 {
        beichen_server::gameplay::entities::tick(&mut srv.server);
    }
    let after = srv.server.entity_of(mob).expect("mob").pos;
    assert_eq!(
        (before.x, before.y, before.z),
        (after.x, after.y, after.z),
        "an entity outside the EntityTickList does not tick"
    );
    // Control: the same entity in a ticking chunk moves.
    srv.server.overworld_mut().world.request_load(HALO);
    srv.tick();
    assert!(srv.server.overworld().world.is_ticking(HALO));
    let before2 = srv.server.entity_of(mob).expect("mob").pos;
    for _ in 0..40 {
        beichen_server::gameplay::entities::tick(&mut srv.server);
    }
    let after2 = srv.server.entity_of(mob).expect("mob").pos;
    assert_ne!(
        (before2.x, before2.y, before2.z),
        (after2.x, after2.y, after2.z),
        "control: the same mob ticks once its chunk is ENTITY_TICKING"
    );
}

#[test]
fn a_view_request_makes_the_ring_support_chunk_tick() {
    let (mut srv, mob, _c) = boot();
    assert!(!srv.server.overworld().world.is_ticking(HALO));
    srv.server.overworld_mut().world.request_load(HALO);
    assert!(
        !srv.server.overworld().world.is_ticking(HALO),
        "queued Full halo upgrade stays non-ticking until on_promoted commits"
    );
    srv.tick();
    assert!(
        srv.server.overworld().world.is_ticking(HALO),
        "a view request promotes it out of ring support"
    );
    assert!(
        srv.server.overworld_mut().world.packet_body(HALO).is_some(),
        "and it is encoded, lazily, now"
    );
    assert!(srv.server.entity_of(mob).is_some(), "its entity payload is handed over too");
}
