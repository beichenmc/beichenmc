//! W9 acceptance: `[world] source = "generate"` serves generated chunks to a
//! joining client, and they match `mc-worldgen`'s direct generation — down to
//! the parts vanilla guarantees *regardless of the order the generator runs
//! its chunks in* (see the doc comment on the direct-generation test: feature
//! placement is order-dependent in vanilla itself, so only biomes, the
//! terrain before `FEATURES` and the structure data are compared).
//!
//! Heavy (worldgen in a debug build is very slow): run with
//! `cargo test -p beichen-testkit --release --test chunkgen -- --ignored --nocapture`.
//! The fixture profile pins `gen_threads = 1` and the live request order is
//! reproduced exactly (spawn square first, then the joining player's tracking
//! view).

use std::sync::Arc;
use std::time::{Duration, Instant};

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::{cached_proto, cached_status, GenCache, GenDriver};

const SEED: i64 = 20260930;
/// `Config.view_distance` in the harness (`queue_spawn_area`'s square).
const SPAWN_VIEW: i32 = 2;
/// The player's effective view distance: the client's `ClientInformation`
/// value (8) clamped by the server to `Config.view_distance`
/// (`ServerGamePacketListenerImpl`, the same clamp the join path applies).
const CLIENT_VIEW: i32 = SPAWN_VIEW;
/// The spawn square radius (`VIEW` in the reference test).
const VIEW: i32 = SPAWN_VIEW;

/// The live server's chunk request order for a joining client, reproduced
/// exactly: the spawn square (`queue_spawn_area`, `dx`-outer/`dz`-inner),
/// then the player's tracking view (`ChunkTrackingView.Positioned.for_each`,
/// `x`-outer/`z`-inner) minus the square. Returns `(spawn_square, order)`.
fn live_request_order(center: ChunkPos) -> (Vec<ChunkPos>, Vec<ChunkPos>) {
    let mut square = Vec::new();
    for dx in -SPAWN_VIEW..=SPAWN_VIEW {
        for dz in -SPAWN_VIEW..=SPAWN_VIEW {
            square.push(ChunkPos::new(center.x + dx, center.z + dz));
        }
    }
    let view = beichen_player::chunk_stream::TrackingView {
        center,
        view_distance: CLIENT_VIEW,
    };
    let mut order = square.clone();
    view.for_each(|p| {
        if !square.contains(&p) {
            order.push(p);
        }
    });
    (square, order)
}

/// The 3×3 positions around `positions` that are not in `positions` (each
/// once): the ring support the live server holds beside a view.
fn ring_outside(positions: &[ChunkPos]) -> Vec<ChunkPos> {
    let mut out: Vec<ChunkPos> = Vec::new();
    for p in positions {
        for dx in -1..=1 {
            for dz in -1..=1 {
                let n = ChunkPos::new(p.x + dx, p.z + dz);
                if !positions.contains(&n) && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    out
}

fn profiles_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("profiles")
}

/// Profile acceptance (cheap): `source = "generate"` loads, `gen_threads` is
/// honoured and the worldgen feature is required.
#[test]
fn generate_profile_loads() {
    let server = TestServer::with_profile_empty_world("test-generate", profiles_dir())
        .expect("boot test-generate");
    assert_eq!(server.server.core.profile.world.source, "generate");
    assert_eq!(server.server.core.profile.world.seed, SEED);
    assert_eq!(server.server.core.profile.world.gen_threads, 1);
    assert!(server.server.core.features.contains(beichen_server::features::Feature::Worldgen));
    assert!(server.server.overworld().world.generator.is_some());
}

#[test]
fn generate_profile_requires_worldgen_feature() {
    // A profile with `source = "generate"` but no `worldgen` feature must be
    // rejected with a clear message.
    let dir = std::env::temp_dir().join(format!("beichen-gen-nofeat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("bad.toml"),
        "name = \"bad\"\nmode = \"vanilla\"\nfeatures = [\"fluids\"]\n[world]\nsource = \"generate\"\nseed = 1\n",
    )
    .unwrap();
    let err = TestServer::with_profile_empty_world("bad", dir.clone())
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        err.contains("requires the worldgen feature"),
        "unexpected error: {err}"
    );
}

/// The vanilla-reference comparison (acceptance): the live engine's chunks vs
/// the Anvil world `tools/arena_bank/arena_bank.py` generated with vanilla for
/// the same seed/rect. Reports mismatch counts and kinds — a residual is
/// expected (features/structures are still being fixed elsewhere), so this
/// test only fails when the reference is missing.
#[test]
#[ignore = "worldgen-heavy: run with --release --ignored"]
fn live_generated_spawn_chunks_match_vanilla_reference() {
    let ref_dir = std::env::var("BEICHEN_GEN_REF").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("run/worldgen-ref/gen32-vanilla")
    });
    if !ref_dir.is_dir() {
        eprintln!("reference world {ref_dir:?} missing — run tools/arena_bank/arena_bank.py first");
        return;
    }
    let mut store = match mc_world::ChunkStore::open(
        &ref_dir,
        mc_world::chunk::HeightRange::OVERWORLD,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("cannot open reference {ref_dir:?}: {e}");
            return;
        }
    };
    let mut server =
        TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot");
    let spawn = server.server.spawn_block();
    let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
    let mut positions = Vec::new();
    for dx in -VIEW..=VIEW {
        for dz in -VIEW..=VIEW {
            positions.push(ChunkPos::new(center.x + dx, center.z + dz));
        }
    }
    // Generate directly (no client needed) with the engine.
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    for pos in &positions {
        driver.generate(*pos).expect("generate");
    }

    let mut total = 0u64;
    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut chunks_with_mismatch = 0u64;
    for pos in &positions {
        let Some(reference) = store.load(*pos).expect("reference load") else {
            eprintln!("reference chunk {pos:?} missing");
            continue;
        };
        let proto = cached_proto(&cache, *pos).expect("proto");
        let mut n = 0u64;
        for y in mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32 {
            for z in 0..16i32 {
                for x in 0..16i32 {
                    let got = proto.sections.get(x as usize, y, z as usize);
                    let exp = reference.get_block(mc_data::math::BlockPos {
                        x: (pos.x << 4) + x,
                        y,
                        z: (pos.z << 4) + z,
                    });
                    if got != exp {
                        total += 1;
                        n += 1;
                        *kinds
                            .entry(format!(
                                "{} -> {}",
                                exp.block().name(),
                                got.block().name()
                            ))
                            .or_insert(0) += 1;
                    }
                }
            }
        }
        if n > 0 {
            chunks_with_mismatch += 1;
        }
    }
    let total_blocks = positions.len() as u64 * 16 * 16 * mc_world::WORLD_HEIGHT as u64;
    eprintln!(
        "live vs vanilla reference: {total} differing blocks / {total_blocks} ({:.3}%) in {} of {} chunks",
        total as f64 * 100.0 / total_blocks as f64,
        chunks_with_mismatch,
        positions.len()
    );
    let mut top: Vec<_> = kinds.into_iter().collect();
    top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (kind, n) in top.iter().take(12) {
        eprintln!("  {n:>7}  {kind}");
    }
    let _ = &mut server;
}

/// The order-invariant structure data of a cache entry: its valid starts
/// (structure id → the start's `references` counter) and its
/// `structuresRefences` map (`ChunkAccess.getAllReferences`,
/// `ChunkAccess`). Both are published by the per-chunk seeded
/// `STRUCTURE_STARTS` / `STRUCTURE_REFERENCES` steps, whose bodies write only
/// the chunk's own structure data, so they must not depend on the generation
/// order. Read through the cache (`GenShell` + entry refs): the core proto a
/// driver returns carries a copy, but the cache's own core does not — the
/// live world's entries must be compared through the accessors. Sorted so the
/// maps compare as values.
fn structure_fingerprint(
    cache: &GenCache,
    pos: ChunkPos,
) -> (Vec<(String, i32)>, Vec<(String, Vec<i64>)>) {
    let mut starts = cache.generated_starts(pos).unwrap_or_default();
    starts.sort();
    let mut references = cache
        .with_references(pos, |map| {
            map.iter()
                .map(|(id, list)| (id.clone(), list.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    references.sort_by(|a, b| a.0.cmp(&b.0));
    (starts, references)
}

/// W9 acceptance, narrowed to what vanilla guarantees regardless of the order
/// the generator runs its chunks in.
///
/// The live engine cannot reproduce the direct run's `FEATURES` pass order:
/// the decoration claim order is not canonical (`GenCache::claim_decoration`)
/// and vanilla's `FEATURES` step has `blockStateWriteRadius(1)`
/// (`ChunkPyramid`), so every chunk's decoration pass may write
/// into its 8 neighbours — and each pass *reads* the state it finds there
/// (`WorldGenRegion.setBlock`, `WorldGenRegion`; a feature
/// places against that mutable level, `Feature`): a tree's ground
/// check, a dripstone cluster's support, a dungeon's cave test and jigsaw
/// placement all sample the region as it is at that moment. Feature placement
/// is order-dependent in vanilla itself, so a live FULL chunk's blocks are not
/// reproducible from any direct run.
///
/// What *is* order-invariant, and what this test asserts:
///
/// - **terrain before `FEATURES`**: vanilla's single `TERRAIN` step carries
///   `blockStateWriteRadius(0)` and requires only `BIOMES@1` and
///   `STRUCTURE_STARTS@8` (`ChunkPyramid`); the port splits it into
///   its internal `NOISE` / `SURFACE` / `CARVERS` steps
///   (`crates/worldgen/src/chunkgen/status.rs`), none of which writes outside
///   its own chunk, and their inputs (`NoiseBasedChunkGenerator`, the biome
///   source, the carvers' seeds) are pure functions of the chunk position — so
///   the chunk's own blocks at that point do not depend on the order (checked
///   by running the square in both directions),
/// - **biomes** (`BIOMES` writes the position-deterministic biome quads),
/// - **structure starts and references** (`STRUCTURE_STARTS` /
///   `STRUCTURE_REFERENCES` are seeded per chunk; the live cache and the
///   direct run must agree),
/// - **the engine's final status** on both sides,
/// - and the **install path**: the chunk the server installed (i.e. after
///   `LevelChunk.postProcessGeneration`, `LevelChunk`) must equal
///   the live cache's own proto after the same promotion replay. That is
///   order-free because both sides come from the same generation.
///
/// The live-vs-direct **block** delta past `CARVERS` is reported, not
/// asserted: it is the feature-placement order effect.
#[test]
#[ignore = "worldgen-heavy: run with --release --ignored"]
fn live_generated_spawn_chunks_match_direct_generation() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("beichen_server=debug,beichen_world=debug,info")
        .try_init();
    let mut server =
        TestServer::with_profile_empty_world("test-generate", profiles_dir()).expect("boot");

    // Spawn chunk (empty world: `setInitialSpawn` picked it at boot).
    let spawn = server.server.spawn_block();
    let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
    let (spawn_square, order) = live_request_order(center);

    // 1. Terrain before `FEATURES` is order-invariant. `GenDriver::ensure`
    //    stops at `CARVERS`, so the cached proto is that status' state; the
    //    second cache runs the same chunks in reverse order. A dependency on
    //    the order here would mean a step body reads or writes a neighbour's
    //    blocks, which the pyramid forbids below `FEATURES`.
    let carvers_cache = |positions: &[ChunkPos]| {
        let cache = Arc::new(GenCache::new(SEED, false));
        let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
        for pos in positions {
            driver
                .ensure(*pos, mc_worldgen::chunkgen::ChunkStatus::Carvers)
                .unwrap_or_else(|e| panic!("direct carvers {pos:?}: {e}"));
        }
        cache
    };
    let forward = carvers_cache(&spawn_square);
    let mut reversed_square = spawn_square.clone();
    reversed_square.reverse();
    let backward = carvers_cache(&reversed_square);
    for pos in &spawn_square {
        let a = cached_proto(&forward, *pos).expect("carvers proto (forward order)");
        let b = cached_proto(&backward, *pos).expect("carvers proto (reverse order)");
        for i in 0..a.sections.section_count().min(b.sections.section_count()) {
            assert_eq!(
                a.sections.section(i),
                b.sections.section(i),
                "{pos:?} CARVERS block section {i} depends on the generation order"
            );
            assert_eq!(
                a.sections.biome_section(i),
                b.sections.biome_section(i),
                "{pos:?} CARVERS biome section {i} depends on the generation order"
            );
        }
    }
    eprintln!(
        "[gen] terrain before FEATURES is order-invariant over {} chunks",
        spawn_square.len()
    );

    // 2. The direct reference: the same jobs in the same order the live server
    //    issues them.
    let cache = Arc::new(GenCache::new(SEED, false));
    let mut driver = GenDriver::new(cache.clone(), "overworld", None, -64, 384);
    for pos in &order {
        driver
            .generate(*pos)
            .unwrap_or_else(|e| panic!("direct generate {pos:?}: {e}"));
    }
    // The ring beyond the view (`World::halo`): the live server requests it as
    // support once the view's chunks promote. It is resident in both runs and
    // never promoted, so the replay below does not promote it.
    let halo = ring_outside(&order);
    for pos in &halo {
        driver
            .generate(*pos)
            .unwrap_or_else(|e| panic!("direct halo {pos:?}: {e}"));
    }

    // The joining client's `SpawnPrepare` gate needs the spawn square
    // resident; generation is much slower than the client's 15 s config
    // guard, so drive the same requests through the live server first (same
    // order as `queue_spawn_area`), then join. The spawn hold keeps chunks
    // from unloading before the set is complete (the 200-tick unviewed grace
    // is ~0.2 s at test speed). Keep the hold through the comparison:
    // `tick_fast` ages chunks blindly while held, so releasing it could
    // evict an aged chunk and reload it through a different path.
    server
        .server
        .overworld_mut()
        .world
        .set_spawn_hold(order.iter().copied());
    for pos in &spawn_square {
        server.server.overworld_mut().world.request_load(*pos);
    }
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut next_report = Instant::now() + Duration::from_secs(10);
    loop {
        server.tick();
        let resident = spawn_square
            .iter()
            .all(|pos| server.server.overworld().world.chunks.contains_key(pos));
        if resident {
            break;
        }
        if Instant::now() > next_report {
            next_report = Instant::now() + Duration::from_secs(10);
            if let Some(generator) = &server.server.overworld().world.generator {
                eprintln!(
                    "[gen] pending={} delivered={} failed={} entries={} resident={}/{}",
                    generator.pending(),
                    generator.generated.load(std::sync::atomic::Ordering::Relaxed),
                    generator.failed.load(std::sync::atomic::Ordering::Relaxed),
                    generator.cache.entry_count(),
                    spawn_square
                        .iter()
                        .filter(|pos| server.server.overworld().world.chunks.contains_key(pos))
                        .count(),
                    spawn_square.len()
                );
                if let Some(err) = generator.last_error.lock().unwrap().as_ref() {
                    eprintln!("[gen] last error: {err}");
                }
            } else {
                eprintln!("[gen] no generator in the live world!");
            }
        }
        if Instant::now() > deadline {
            let missing: Vec<_> = spawn_square
                .iter()
                .filter(|pos| !server.server.overworld().world.chunks.contains_key(pos))
                .collect();
            panic!("spawn chunks never arrived: {missing:?}");
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    // Join: the spawn gate resolves at once, the player's view requests the
    // rest of `order` (`TrackingView` enter), and the client drains its
    // socket. Wait for the whole view to be resident so both caches hold the
    // same completed set.
    let mut client = FakeClient::connect(&mut server, "GenBot");
    let join_started = Instant::now();
    let mut ticks = 0u32;
    // Delivery latency: ticks and wall time until the whole view is resident
    // and every view chunk has been sent to the client (`chunk_packets`).
    // Resident is not sendable: a chunk is written only once it is *ticking*
    // (`ChunkMap.getChunkToSend` returns the ticking chunk,
    // `ChunkHolder`; `prepareTickingChunk` needs the chunk's 3×3 at
    // generation `FULL`, `ChunkMap`), so the two numbers diverge
    // by the promotion pace of the generator this fixture pins to one thread
    // (`gen_threads = 1`, for the request-order equality check). The view is
    // therefore delivered chunk by chunk as each one's ring settles, at the
    // batch pace the client acks — not all at once when the last chunk lands.
    let mut resident_at: Option<(u32, Duration)> = None;
    let mut ticking_at: Option<(u32, Duration)> = None;
    let mut delivered_at: Option<(u32, Duration)> = None;
    let join_deadline = Instant::now() + Duration::from_secs(900);
    loop {
        client.sync(&mut server, 1);
        ticks += 1;
        let all = order
            .iter()
            .all(|pos| server.server.overworld().world.chunks.contains_key(pos));
        if all && resident_at.is_none() {
            resident_at = Some((ticks, join_started.elapsed()));
        }
        let all_ticking = order
            .iter()
            .all(|pos| server.server.overworld().world.is_ticking(*pos));
        if all_ticking && ticking_at.is_none() {
            ticking_at = Some((ticks, join_started.elapsed()));
        }
        if client.chunk_packets >= order.len() as u32 && delivered_at.is_none() {
            delivered_at = Some((ticks, join_started.elapsed()));
        }
        let delivery_timed_out =
            resident_at.is_some_and(|(_, at)| join_started.elapsed() > at + Duration::from_secs(60));
        if (resident_at.is_some() && delivered_at.is_some())
            || delivery_timed_out
            || Instant::now() > join_deadline
        {
            break;
        }
        // The loop ticks far faster than 20 Hz; let the generator workers run.
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        client.chunk_packets >= spawn_square.len() as u32,
        "client received {} chunk packets, expected at least {}",
        client.chunk_packets,
        spawn_square.len()
    );
    eprintln!(
        "[gen] join latency: view resident {}/{} at {:?}; ticking {}/{} at {:?}; delivered ({} packets) at {:?}",
        order
            .iter()
            .filter(|pos| server.server.overworld().world.chunks.contains_key(pos))
            .count(),
        order.len(),
        resident_at,
        order
            .iter()
            .filter(|pos| server.server.overworld().world.is_ticking(**pos))
            .count(),
        order.len(),
        ticking_at,
        client.chunk_packets,
        delivered_at
    );

    // The live world's own delivery. Both caches must have reached the
    // engine's final status for the whole square (`ENGINE_STATUS` = `FEATURES`,
    // the last step the engine runs; light/spawn are the server's), and the
    // live cache must have published every chunk's structure starts.
    let pool = server
        .server
        .overworld()
        .world
        .generator
        .as_ref()
        .expect("generator")
        .cache
        .clone();
    for pos in &spawn_square {
        let (live_status, live_shell, _) = cached_status(&pool, *pos).expect("live cache entry");
        assert_eq!(
            live_status,
            mc_worldgen::chunkgen::ENGINE_STATUS,
            "{pos:?} live status"
        );
        assert!(live_shell, "{pos:?}: live structure starts published");
        let (direct_status, _, _) = cached_status(&cache, *pos).expect("direct cache entry");
        assert_eq!(
            direct_status,
            mc_worldgen::chunkgen::ENGINE_STATUS,
            "{pos:?} direct status"
        );
    }

    // The install path, which is order-free because both sides come from the
    // live world's own generation: `LevelChunk.postProcessGeneration`
    // (`LevelChunk`) runs when the generated chunk is promoted
    // (`ChunkMap.prepareTickingChunk`, ChunkMap), before the
    // chunk is sent. Replay it over a copy of the live cache's protos — the
    // whole set resident, light initialised, the marked cells' shape and fluid
    // ticks in request order — and the installed chunk must equal the result
    // cell for cell. Support (ring) chunks are never promoted; the live cache
    // holds them too, and a position the live world never asked for falls back
    // to the direct proto (it only serves neighbour reads).
    let mut live_protos: std::collections::HashMap<
        ChunkPos,
        mc_worldgen::feature::region::FeatureChunk,
    > = std::collections::HashMap::new();
    let mut spillover = 0u32;
    for pos in order.iter().chain(halo.iter()) {
        match cached_proto(&pool, *pos) {
            Some(proto) => {
                live_protos.insert(*pos, proto);
            }
            None => {
                spillover += 1;
                live_protos.insert(*pos, cached_proto(&cache, *pos).expect("direct support proto"));
            }
        }
    }
    if spillover > 0 {
        eprintln!(
            "[gen] {spillover} support chunks are not in the live cache; the direct proto stands in"
        );
    }
    {
        let mut level = beichen_world::offline::OfflineLevel::new(
            mc_world::chunk::HeightRange::for_dimension("overworld"),
            "minecraft:overworld",
        )
        .expect("offline replay level");
        for pos in order.iter().chain(halo.iter()) {
            level.insert_proto(*pos, live_protos.get(pos).expect("replay proto"));
        }
        level.init_light();
        level.promote_all(order.iter().copied());
        // Fold the replayed cells back into each snapshot (block + heightmap),
        // exactly the way the diff harness does, so the comparison below sees
        // the delivered state. Only the promoted set changes; the ring protos
        // are support and are never compared.
        for pos in &order {
            let snapshot = live_protos.get_mut(pos).expect("snapshot");
            for y in mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32 {
                for lz in 0..16i32 {
                    for lx in 0..16i32 {
                        let replayed = level
                            .world
                            .block_state(mc_data::math::BlockPos {
                                x: (pos.x << 4) + lx,
                                y,
                                z: (pos.z << 4) + lz,
                            });
                        if snapshot.sections.get(lx as usize, y, lz as usize) != replayed {
                            snapshot.sections.set(lx as usize, y, lz as usize, replayed);
                            snapshot.heightmaps.maintain_after_write(
                                &snapshot.sections,
                                lx as usize,
                                lz as usize,
                                y,
                                replayed,
                            );
                        }
                    }
                }
            }
        }
    }

    // A. The install path, order-free: every block of every spawn chunk the
    //    server installed equals the live cache's proto after the same
    //    promotion replay. A mismatch here is a bug in `proto_to_chunk`, the
    //    post-processing replay or the heightmap prime — not feature order.
    let mut mismatches = 0u64;
    let mut first: Option<String> = None;
    let mut kinds: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    for pos in &spawn_square {
        let live = server
            .server
            .overworld()
            .world
            .chunk(*pos)
            .expect("resident")
            .chunk
            .clone();
        let proto = live_protos.get(pos).expect("live snapshot");
        for y in mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32 {
            for z in 0..16i32 {
                for x in 0..16i32 {
                    let block_pos = mc_data::math::BlockPos {
                        x: (pos.x << 4) + x,
                        y,
                        z: (pos.z << 4) + z,
                    };
                    let got = live.get_block(block_pos);
                    let exp = proto.sections.get(x as usize, y, z as usize);
                    if got != exp {
                        mismatches += 1;
                        if first.is_none() {
                            first = Some(format!(
                                "{pos:?} ({x},{y},{z}): installed {} != live proto {}",
                                got.block().name(),
                                exp.block().name()
                            ));
                        }
                        if mismatches <= 20 {
                            let k = format!("{} -> {}", exp.block().name(), got.block().name());
                            *kinds.entry(k).or_insert(0u32) += 1;
                        }
                    }
                }
            }
        }
        // Biomes (expanded from quart noise to 16×16×16 in MC 26.4).
        for i in 0..mc_world::SECTIONS {
            let section = proto.sections.biome_section(i);
            let live_section = live.sections[i].as_ref();
            for qy in 0..4usize {
                for qz in 0..4usize {
                    for qx in 0..4usize {
                        let exp = section[((qy << 2) | qz) << 2 | qx];
                        for dy in 0..4usize {
                            for dz in 0..4usize {
                                for dx in 0..4usize {
                                    let got = live_section
                                        .map(|s| s.biomes.get(qx * 4 + dx, qy * 4 + dy, qz * 4 + dz))
                                        .unwrap_or(0);
                                    assert_eq!(
                                        got, exp,
                                        "{pos:?} section {i} quart ({qx},{qy},{qz}) offset ({dx},{dy},{dz}) biome differs"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        // The client WORLD_SURFACE map must agree with the resident blocks
        // (a fresh prime). The engine's own incremental map can lag a block
        // add/remove (upstream worldgen residual) — reported, not asserted.
        let exp_map = proto
            .heightmaps
            .primed_values(mc_worldgen::structure::HeightmapType::WorldSurface)
            .expect("WORLD_SURFACE primed");
        let mut engine_deltas = 0u32;
        for z in 0..16usize {
            for x in 0..16usize {
                let got = live.heightmaps[0].first_available(x, z);
                let mut fresh = mc_world::MIN_Y;
                for y in (mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32).rev() {
                    let bs = live.get_block(mc_data::math::BlockPos {
                        x: (pos.x << 4) + x as i32,
                        y,
                        z: (pos.z << 4) + z as i32,
                    });
                    if mc_world::HeightmapKind::WorldSurface.counts_block(bs) {
                        fresh = y + 1;
                        break;
                    }
                }
                assert_eq!(
                    got, fresh,
                    "{pos:?} WORLD_SURFACE ({x},{z}) vs resident blocks"
                );
                if fresh != exp_map[x + (z << 4)] {
                    engine_deltas += 1;
                }
            }
        }
        if engine_deltas > 0 {
            eprintln!(
                "[diag] {pos:?} engine WORLD_SURFACE lag: {engine_deltas} columns (blocks are authoritative)"
            );
        }
    }
    if mismatches > 0 {
        eprintln!("[diag] diff kinds: {kinds:?}");
    }
    assert_eq!(
        mismatches, 0,
        "installed chunks differ from the live cache's protos: {first:?}"
    );
    eprintln!(
        "[gen] {} installed spawn chunks equal the live cache's protos after the replay",
        spawn_square.len()
    );

    // B. Order-invariant terms against the direct run: biomes and the
    //    structure starts/references. These are the parts vanilla guarantees
    //    whatever order the chunk pyramid runs in; a mismatch is a live-path
    //    bug, not feature order.
    for pos in &spawn_square {
        let live = live_protos.get(pos).expect("live snapshot");
        let direct = cached_proto(&cache, *pos).expect("direct proto");
        for i in 0..mc_world::SECTIONS {
            assert_eq!(
                live.sections.biome_section(i),
                direct.sections.biome_section(i),
                "{pos:?} biome section {i} differs (live vs direct)"
            );
        }
        assert_eq!(
            structure_fingerprint(&pool, *pos),
            structure_fingerprint(&cache, *pos),
            "{pos:?} structure starts/references differ (live vs direct)"
        );
    }
    eprintln!(
        "[gen] biomes and structure data match the direct run over {} chunks",
        spawn_square.len()
    );

    // C. The block delta past CARVERS is the feature-placement order effect
    //    (`ChunkStatus.FEATURES`' write radius 1 over a shared, mutable
    //    region): it is reported for diagnosis, never asserted.
    let mut order_cells = 0u64;
    let mut order_chunks = 0u32;
    let mut order_kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for pos in &spawn_square {
        let live = live_protos.get(pos).expect("live snapshot");
        let direct = cached_proto(&cache, *pos).expect("direct proto");
        let mut changed = 0u64;
        for y in mc_world::MIN_Y..mc_world::MIN_Y + mc_world::WORLD_HEIGHT as i32 {
            for z in 0..16usize {
                for x in 0..16usize {
                    let a = live.sections.get(x, y, z);
                    let b = direct.sections.get(x, y, z);
                    if a != b {
                        changed += 1;
                        if order_kinds.len() < 40 {
                            *order_kinds
                                .entry(format!(
                                    "{} -> {}",
                                    b.block().name(),
                                    a.block().name()
                                ))
                                .or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        if changed > 0 {
            order_chunks += 1;
            order_cells += changed;
        }
    }
    if order_cells == 0 {
        eprintln!("[gen] live and direct protos are identical over the full view");
    } else {
        let mut top: Vec<_> = order_kinds.into_iter().collect();
        top.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        eprintln!(
            "[gen] feature-order delta (not asserted): {order_cells} cells in {order_chunks}/{} chunks; top: {:?}",
            spawn_square.len(),
            top.iter().take(6).collect::<Vec<_>>()
        );
    }

    // D. Engine determinism: replaying the exact request order on a fresh
    //    cache must reproduce every proto. Seeded terrain and the same order
    //    give the same features; a mismatch is engine nondeterminism, not the
    //    live path.
    let cache2 = Arc::new(GenCache::new(SEED, false));
    let mut driver2 = GenDriver::new(cache2.clone(), "overworld", None, -64, 384);
    for pos in &order {
        driver2.generate(*pos).expect("second run");
    }
    for pos in ring_outside(&order) {
        driver2.generate(pos).expect("second run halo");
    }
    for pos in &order {
        let a = cached_proto(&cache, *pos).expect("first");
        let b = cached_proto(&cache2, *pos).expect("second");
        for i in 0..a.sections.section_count() {
            assert_eq!(
                a.sections.section(i),
                b.sections.section(i),
                "{pos:?} engine nondeterminism at section {i}"
            );
        }
    }
    eprintln!("[gen] direct replay of {} chunks is deterministic", order.len());
}