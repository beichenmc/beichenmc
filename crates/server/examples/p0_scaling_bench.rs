//! BeichenMC 0.4.2 P0 Scaling Benchmark & Differential Parity Harness.
//!
//! Exercises the real `beichen-server` engine paths (zero network sockets, zero
//! timing flakiness, 100% deterministic RNG & chunk setup) across:
//!   1. `spawning`  — natural spawning across 50/100/128/129/200/512 players,
//!                    UHC (distributed) vs Deathmatch (concentrated),
//!                    uniform vd>=8 vs mixed vd (incl. vd=6), mob-spawn-range 8 vs 6,
//!                    plus deterministic spawning parity digest.
//!   2. `waypoints` — locator_bar=true (steady + dynamic moving) & locator_bar=false
//!                    across 50/100/128/129/200/512 players and UHC vs Deathmatch,
//!                    plus deterministic raw wire-packet parity digest.
//!   3. `probes`    — step-on & health/vitals (`tick_player_shim`, `tick_step_on`,
//!                    `is_raining_at`) on ordinary terrain, raining + burning
//!                    (exposed vs roofed), and special step blocks (magma, slime,
//!                    unlit/lit redstone ore, turtle egg, sculk sensor, sculk shrieker),
//!                    plus deterministic state parity digest.
//!   4. `fulltick`  — 200-player UHC full `Server::tick()` + movement packets with
//!                    per-phase tick breakdown (`profile::Profile::slot_stats` and
//!                    optional `--features fleet-profile` sub-phase breakdown).
//!
//! Usage:
//!   cargo run --release -p beichen-server --example p0_scaling_bench -- [OPTIONS]
//!
//! Options:
//!   --suite all|spawning|waypoints|probes|fulltick   (default: all)
//!   --players 50,100,128,129,200,512                 (default: 50,100,128,129,200,512)
//!   --json                                           (emit JSON to stdout)
//!   --verify-determinism                             (run parity passes twice & assert equality)

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64};
use std::sync::Arc;
use std::time::Instant;

use beichen_net::config::Config;
use beichen_net::{ClientInfo, ConnHandle, Handshake, NetEvent, NetShared, OutBatch, OutMsg, Profile};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{entities, health, sculk_sensor, spawning, waypoints};
use beichen_server::level::LevelId;
use beichen_server::play;
use beichen_server::tick::phase;
use beichen_server::Server;
use beichen_world::blocks::step_on::on_pos_legacy;
use beichen_world::state::{ChunkStatus, LoadedChunk};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_serverbound::{ClientTickEnd, MovePlayerPos, ServerboundPlay};
use mc_random::LegacyRandomSource;
use mc_world::chunk::HeightRange;
use mc_world::heightmap::HEIGHTMAP_KINDS;
use mc_world::light::{LightData, SectionLight, SkyLightSources};
use mc_world::section::Section;
use mc_world::{Chunk, ContainerKind, PalettedContainer};
use rustc_hash::FxHashSet;
use serde::Serialize;
use tokio::sync::mpsc;
use uuid::Uuid;

const DEFAULT_PLAYER_COUNTS: &[usize] = &[50, 100, 128, 129, 200, 512];
const BASE_RNG_SEED: u64 = 0x5030_B34C_414E_2640;
const SURFACE_Y: i32 = 63;
const PLAYER_Y: f64 = 64.0;

// ---------------------------------------------------------------------------
// Deterministic 128-bit digest (zero external deps, collision-resistant)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Digest128 {
    lo: u64,
    hi: u64,
    count: u64,
}

impl Digest128 {
    fn new() -> Self {
        Self {
            lo: 0xcbf2_9ce4_8422_2325,
            hi: 0x8422_2325_cbf2_9ce4,
            count: 0,
        }
    }

    #[inline]
    fn mix_u64(&mut self, v: u64) {
        self.count = self.count.wrapping_add(1);
        self.lo ^= v;
        self.lo = self.lo.wrapping_mul(0x0000_0100_0000_01b3);
        self.hi ^= v.rotate_left(31) ^ self.count.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.hi = self.hi.wrapping_mul(0x94d0_49bb_1331_11eb);
        self.lo ^= self.hi >> 29;
    }

    #[inline]
    fn mix_i32(&mut self, v: i32) {
        self.mix_u64(v as u32 as u64);
    }

    #[inline]
    fn mix_f32(&mut self, v: f32) {
        self.mix_u64(v.to_bits() as u64);
    }

    #[inline]
    fn mix_f64(&mut self, v: f64) {
        self.mix_u64(v.to_bits());
    }

    #[inline]
    fn mix_bool(&mut self, v: bool) {
        self.mix_u64(u64::from(v));
    }

    #[inline]
    fn mix_bytes(&mut self, bytes: &[u8]) {
        self.mix_u64(bytes.len() as u64);
        let mut chunks = bytes.chunks_exact(8);
        for c in chunks.by_ref() {
            let word = u64::from_le_bytes(c.try_into().unwrap());
            self.mix_u64(word);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.mix_u64(u64::from_le_bytes(tail));
        }
    }

    #[inline]
    fn mix_str(&mut self, s: &str) {
        self.mix_bytes(s.as_bytes());
    }

    fn hex(&self) -> String {
        format!("{:016x}{:016x}", self.hi, self.lo)
    }
}

// ---------------------------------------------------------------------------
// Deterministic LCG for player scatter
// ---------------------------------------------------------------------------

struct DetRng(u64);

impl DetRng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 32) as f64) / (u32::MAX as f64 + 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Topology {
    Uhc,
    Deathmatch,
}

impl Topology {
    fn as_str(self) -> &'static str {
        match self {
            Topology::Uhc => "uhc",
            Topology::Deathmatch => "deathmatch",
        }
    }

    fn half_extent(self) -> f64 {
        match self {
            Topology::Uhc => 500.0,
            Topology::Deathmatch => 32.0,
        }
    }
}

fn generate_positions(topology: Topology, n: usize) -> Vec<Vec3> {
    let seed = match topology {
        Topology::Uhc => 0x1234_5678_9ABC_DEF0u64 ^ (n as u64).wrapping_mul(0x9E37_79B9),
        Topology::Deathmatch => 0x0FED_CBA9_8765_4321u64 ^ (n as u64).wrapping_mul(0x9E37_79B9),
    };
    let mut rng = DetRng::new(seed);
    let half = topology.half_extent();
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let x = -half + rng.next_f64() * (2.0 * half);
        let z = -half + rng.next_f64() * (2.0 * half);
        out.push(Vec3::new(x, PLAYER_Y, z));
    }
    out
}

// ---------------------------------------------------------------------------
// RAII temp world dir + shared flat chunk template
// ---------------------------------------------------------------------------

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> anyhow::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "beichen-p0-bench-{}-{}-{tag}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Build one canonical flat overworld chunk template (`bedrock` at -64, `stone`
/// -63..=59, `dirt` 60..=62, `grass_block` at 63, biome `minecraft:plains`,
/// sky light 15 at y>=64, block light 0). Cloning this template shares all
/// `Arc<Section>` pointers in O(1) with copy-on-write on mutation.
fn build_flat_chunk_template() -> Chunk {
    let range = HeightRange::OVERWORLD;
    let bedrock = Block::from_name("minecraft:bedrock").unwrap().default_state();
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    let dirt = Block::from_name("minecraft:dirt").unwrap().default_state();
    let grass = Block::from_name("minecraft:grass_block").unwrap().default_state();
    let biome_id = mc_data::synced::biome_id("minecraft:plains").unwrap_or(0);

    let mut column = vec![BlockState::AIR; range.height];
    for y_abs in range.min_y..range.max_y() {
        let idx = (y_abs - range.min_y) as usize;
        column[idx] = if y_abs == -64 {
            bedrock
        } else if y_abs < 60 {
            stone
        } else if y_abs < 63 {
            dirt
        } else if y_abs == 63 {
            grass
        } else {
            BlockState::AIR
        };
    }

    let section_count = range.section_count();
    let mut sections = Vec::with_capacity(section_count);
    for s in 0..section_count {
        let base = s * 16;
        let slice = &column[base..base + 16];
        let first = slice[0].0;
        if slice.iter().all(|st| st.0 == first) {
            sections.push(Some(Section::intern_uniform(first, biome_id)));
        } else {
            let mut states = [0u16; 4096];
            for (ly, st) in slice.iter().enumerate() {
                let start = ly << 8;
                states[start..start + 256].fill(st.0);
            }
            let blocks = PalettedContainer::from_yzx_slice(ContainerKind::Blocks, 0, &states);
            let biomes = PalettedContainer::new(ContainerKind::Biomes, biome_id);
            sections.push(Some(Section::new(blocks, biomes).into_shared_arc()));
        }
    }

    let mut chunk = Chunk::new(ChunkPos::new(0, 0), range);
    chunk.sections = sections;

    let bits_per_entry = mc_world::Heightmap::height_bits(range.height);
    for &kind in &HEIGHTMAP_KINDS {
        let first_avail_rel = column
            .iter()
            .rposition(|&st| kind.counts_block(st))
            .map(|top| (top + 1) as u32)
            .unwrap_or(0);
        let mut bits = mc_world::bits::BitStorage::new(bits_per_entry, 256);
        for col in 0..256 {
            bits.set(col, first_avail_rel);
        }
        let raw: Vec<i64> = bits.raw().iter().map(|&v| v as i64).collect();
        chunk.set_heightmap_raw(kind, &raw);
    }

    chunk.sky_sources = SkyLightSources::fill_from_new(&chunk);
    // Light section index = sec_y - min_light_section (min_light_section = -5).
    // Surface is y = 63 (sec_y = 3, light_idx = 8). Sections y >= 64 (sec_y >= 4, light_idx >= 9)
    // have full sky light 15; below has empty sky light. Block light is empty everywhere.
    let min_light_sec = range.min_light_section();
    for (i, slot) in chunk.light.iter_mut().enumerate() {
        let sec_y = min_light_sec + i as i32;
        *slot = SectionLight {
            sky: if sec_y >= 4 {
                LightData::Filled(15)
            } else {
                LightData::Empty
            },
            block: LightData::Empty,
        };
    }
    chunk.light_correct = true;
    chunk.set_dirty(false);
    chunk
}

fn populate_chunks_around(server: &mut Server, positions: &[Vec3], radius: i32, template: &Chunk) {
    let mut needed = FxHashSet::default();
    for p in positions {
        let cx = (p.x.floor() as i32) >> 4;
        let cz = (p.z.floor() as i32) >> 4;
        for dx in -radius..=radius {
            for dz in -radius..=radius {
                needed.insert(ChunkPos::new(cx + dx, cz + dz));
            }
        }
    }
    let world = &mut server.level_mut(LevelId::OVERWORLD).world;
    for cp in needed {
        if world.chunks.contains_key(&cp) {
            continue;
        }
        let mut c = template.clone();
        c.pos = cp;
        world.chunks.insert(
            cp,
            LoadedChunk {
                chunk: c,
                unviewed_ticks: 0,
                status: ChunkStatus::Full,
                in_halo: false,
            },
        );
    }
}

struct BenchWorld {
    _dir: TempDirGuard,
    server: Server,
    eids: Vec<i32>,
    out_rxs: Vec<mpsc::UnboundedReceiver<OutMsg>>,
}

impl BenchWorld {
    fn new(
        tag: &str,
        n_players: usize,
        server_view_dist: i32,
        sim_dist: i32,
        client_vds: &[i8],
        positions: &[Vec3],
        chunk_radius: i32,
        template: &Chunk,
    ) -> anyhow::Result<Self> {
        let dir = TempDirGuard::new(tag)?;
        let mut config = Config::default();
        config.bind = "127.0.0.1".into();
        config.port = 0;
        config.world_dir = dir.0.clone();
        config.server_root = dir.0.clone();
        config.profile = "vanilla".into();
        config.profiles_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles");
        config.max_players = (n_players as i32).max(600);
        config.view_distance = server_view_dist;
        config.simulation_distance = sim_dist;
        config.rcon.enabled = false;
        config.ops_file = dir.0.join("ops.toml");
        config.difficulty = "normal".into();
        config.rng_seed = Some(BASE_RNG_SEED);
        config.level_type = "minecraft:flat".into();
        config.allow_nether = false;
        config.max_tick_time_ms = 0;

        let (inbound_tx, inbound_rx) = crossbeam_channel::unbounded();
        let net = NetShared::new(inbound_tx);
        *net.inbound_rx.lock() = Some(inbound_rx);
        let stopping = Arc::new(AtomicBool::new(false));
        let mut server = Server::new(config, net.clone(), stopping)?;

        // Pre-populate flat chunks around both spawn (0, 0) and all player destinations
        // BEFORE players join so zero async chunk IO or missing chunks occur.
        let mut all_centers = Vec::with_capacity(positions.len() + 1);
        all_centers.push(Vec3::new(0.0, PLAYER_Y, 0.0));
        all_centers.extend_from_slice(positions);
        populate_chunks_around(&mut server, &all_centers, chunk_radius, template);

        let mut out_rxs = Vec::with_capacity(n_players);
        let mut names = Vec::with_capacity(n_players);
        for i in 0..n_players {
            let conn_id = (i + 1) as u64;
            let (tx, rx) = mpsc::unbounded_channel();
            out_rxs.push(rx);
            let handle = Arc::new(ConnHandle {
                id: conn_id,
                tx: tx.clone(),
                addr: "127.0.0.1:0".parse().unwrap(),
                compression: AtomicI32::new(-1),
                closed: AtomicBool::new(false),
                terminal: AtomicBool::new(false),
                recv_play: AtomicU64::new(0),
                uuid: Default::default(),
                name: Default::default(),
                out: OutBatch::new(tx),
                protocol: beichen_net::ClientProtocol::Java777,
                sink: false,
            });
            net.conns.lock().insert(conn_id, handle);

            let name = format!("P0Bench{i:04}");
            let uuid = Uuid::from_u128(0x0050_0000_0000_0000 + i as u128 + 1);
            let vd = client_vds.get(i).copied().unwrap_or(server_view_dist as i8);
            names.push(name.clone());
            let _ = net.inbound.send(NetEvent::Join(Box::new(beichen_net::JoinEvent {
                conn: conn_id,
                profile: Profile {
                    uuid,
                    name,
                    properties: Vec::new(),
                    address: "127.0.0.1:0".parse().unwrap(),
                },
                client_info: ClientInfo {
                    locale: "en_us".into(),
                    view_distance: vd,
                    chat_visibility: 0,
                    chat_colors: true,
                    skin_parts: 0x7f,
                    main_hand: 1,
                    text_filtering: false,
                    allows_listing: true,
                    particle_status: 0,
                },
                brand: None,
                handshake: Handshake {
                    host: "127.0.0.1".into(),
                    port: 25565,
                    protocol_version: 777,
                },
                channels: BTreeSet::new(),
                playerdata: None,
                stats: None,
                advancements: None,
                save_generation: 0,
                protocol: beichen_net::ClientProtocol::Java777,
            })));
        }

        server.pump_events();
        // Run one tick so players clear `first_tick` and complete join state.
        server.tick();

        let eids: Vec<i32> = names
            .iter()
            .map(|n| server.find_player(n).expect("player joined"))
            .collect();

        // Position players deterministically, set view center/distance, grounded, clear awaiting_teleport.
        for (i, &eid) in eids.iter().enumerate() {
            let pos = positions[i];
            server.teleport_player(eid, LevelId::OVERWORLD, pos, 0.0, 0.0);
            let vd = (client_vds.get(i).copied().unwrap_or(server_view_dist as i8) as i32)
                .clamp(2, server_view_dist);
            if let Some(p) = server.players.players.get_mut(&eid) {
                p.pos = pos;
                p.on_ground = true;
                p.first_tick = false;
                p.awaiting_teleport = 0;
                p.awaiting_pos = None;
                p.first_good = pos;
                p.last_good = pos;
                p.client_loaded = true;
                p.client_load_timeout = 0;
                p.view.center = ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4);
                p.view.view_distance = vd;
                p.health = 20.0;
                p.food = 20;
                p.food_data.food_level = 20;
                p.saturation = 5.0;
                p.food_data.saturation_level = 5.0;
                p.fire_ticks = 0;
                p.damage_cooldown_time = 0;
                p.delta = Vec3::new(0.0, 0.0, 0.0);
                p.input_shift = false;
            }
        }
        entities::refresh_ticket_levels(&mut server);
        // Remove any mobs that happened to spawn during the initial boot tick.
        clear_overworld_mobs(&mut server);

        let mut bw = Self {
            _dir: dir,
            server,
            eids,
            out_rxs,
        };
        bw.drain_out();
        Ok(bw)
    }

    fn drain_out(&mut self) {
        for rx in self.out_rxs.iter_mut() {
            while rx.try_recv().is_ok() {}
        }
    }

    /// Drain all queued outbound messages in exact player index + FIFO order,
    /// hashing raw `OutMsg::Frame` bytes into `digest`. Returns `(frames, bytes)`.
    fn drain_and_hash_frames(&mut self, digest: &mut Digest128) -> (u64, u64) {
        let mut frames = 0u64;
        let mut bytes_total = 0u64;
        for (idx, rx) in self.out_rxs.iter_mut().enumerate() {
            while let Ok(msg) = rx.try_recv() {
                if let OutMsg::Frame(bytes) = msg {
                    digest.mix_u64(idx as u64);
                    digest.mix_bytes(&bytes);
                    frames += 1;
                    bytes_total += bytes.len() as u64;
                }
            }
        }
        (frames, bytes_total)
    }
}

fn clear_overworld_mobs(server: &mut Server) {
    let ids: Vec<i32> = server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .map(|e| e.eid)
        .collect();
    for id in ids {
        entities::remove_entity(server, id);
    }
}

fn set_mob_spawn_knobs(server: &mut Server, mob_spawn_range: i32, per_player: bool) {
    server.core.knobs.spigot.mob_spawn_range = mob_spawn_range;
    server.core.knobs.paper_world.per_player_mob_spawns = per_player;
    for lk in server.core.level_knobs.iter_mut().flatten() {
        lk.spigot.mob_spawn_range = mob_spawn_range;
        lk.paper_world.per_player_mob_spawns = per_player;
    }
    let resolved = spawning::spawn_knobs(server, LevelId::OVERWORLD);
    assert_eq!(resolved.mob_spawn_range, mob_spawn_range.min(8));
    assert_eq!(resolved.per_player_mob_spawns, per_player);
}

// ---------------------------------------------------------------------------
// Suite 1: Spawning
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct SpawningRow {
    config: String,
    topology: String,
    players: usize,
    mob_spawn_range: i32,
    mixed_vd: bool,
    per_player_mob_spawns: bool,
    us_per_tick: f64,
    p50_us: f64,
    p95_us: f64,
    measured_ticks: usize,
    parity_mobs_spawned: u64,
    parity_chunks_tried: u64,
    parity_digest: String,
}

struct SpawnCfgSpec {
    name: &'static str,
    mob_spawn_range: i32,
    mixed_vd: bool,
    per_player: bool,
}

const SPAWN_CONFIGS: &[SpawnCfgSpec] = &[
    SpawnCfgSpec {
        name: "uniform_vd8_range8",
        mob_spawn_range: 8,
        mixed_vd: false,
        per_player: false,
    },
    SpawnCfgSpec {
        name: "mixed_vd6_range8",
        mob_spawn_range: 8,
        mixed_vd: true,
        per_player: false,
    },
    SpawnCfgSpec {
        name: "uniform_vd8_range6",
        mob_spawn_range: 6,
        mixed_vd: false,
        per_player: false,
    },
    SpawnCfgSpec {
        name: "per_player_vd8_range8",
        mob_spawn_range: 8,
        mixed_vd: false,
        per_player: true,
    },
];

fn run_spawning_parity_window(bw: &mut BenchWorld, seed: i64, ticks: usize) -> (String, u64, u64) {
    clear_overworld_mobs(&mut bw.server);
    bw.drain_out();
    bw.server.core.rng_counter.set(0);
    bw.server.core.sound_seed_counter.set(0);
    {
        let lv = bw.server.level_mut(LevelId::OVERWORLD);
        lv.world.level_dat.time_of_day = 18000; // midnight so monsters spawn
        lv.world_ticks = beichen_world::ticks::WorldTicks::seeded(seed as u64, 0);
        lv.world_ticks.set_game_time(1);
        lv.world_ticks.random = LegacyRandomSource::new(seed);
    }
    bw.server.core.next_eid = 100_000;
    spawning::reset_spawn_stats();

    let mut digest = Digest128::new();
    for t in 0..ticks {
        bw.server
            .level_mut(LevelId::OVERWORLD)
            .world_ticks
            .set_game_time((t + 1) as i64);
        spawning::natural_spawn_tick(&mut bw.server);
        bw.drain_out();

        // Hash all currently live mobs in deterministic EID order.
        let mut mobs: Vec<(i32, u16, u64, u64, u64, u32)> = bw
            .server
            .level(LevelId::OVERWORLD)
            .entities
            .iter()
            .filter_map(|e| {
                if e.removed {
                    return None;
                }
                if let EntData::Mob(m) = &e.data {
                    Some((
                        e.eid,
                        m.type_id(),
                        e.pos.x.to_bits(),
                        e.pos.y.to_bits(),
                        e.pos.z.to_bits(),
                        m.living.health.to_bits(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        mobs.sort_unstable_by_key(|row| row.0);
        digest.mix_u64(t as u64);
        digest.mix_u64(mobs.len() as u64);
        for (eid, tid, xb, yb, zb, hb) in mobs {
            digest.mix_i32(eid);
            digest.mix_u64(tid as u64);
            digest.mix_u64(xb);
            digest.mix_u64(yb);
            digest.mix_u64(zb);
            digest.mix_u64(hb as u64);
        }
    }

    let stats = spawning::spawn_stats();
    for c in stats.spawned {
        digest.mix_u64(c);
    }
    digest.mix_u64(stats.chunks_tried);
    digest.mix_u64(stats.candidates_tried);
    digest.mix_u64(stats.passed_distance);
    digest.mix_u64(stats.passed_validity);
    digest.mix_u64(stats.passed_charge);
    for f in stats.validity_fails {
        digest.mix_u64(f);
    }
    // Hash post-window RNG state via a cloned stream.
    let mut rng_probe = bw.server.level(LevelId::OVERWORLD).world_ticks.random;
    for _ in 0..4 {
        digest.mix_i32(rng_probe.next_int_bound(i32::MAX));
    }

    let total_spawned: u64 = stats.spawned.iter().sum();
    (digest.hex(), total_spawned, stats.chunks_tried)
}

fn run_spawning_suite(
    player_counts: &[usize],
    template: &Chunk,
    verify_det: bool,
    quiet: bool,
) -> anyhow::Result<Vec<SpawningRow>> {
    let mut rows = Vec::new();
    for &topo in &[Topology::Uhc, Topology::Deathmatch] {
        for &n in player_counts {
            let positions = generate_positions(topo, n);
            let default_vds = vec![8i8; n];
            let mut bw = BenchWorld::new(
                &format!("spawn-{}-{n}", topo.as_str()),
                n,
                8,
                8,
                &default_vds,
                &positions,
                9,
                template,
            )?;

            for cfg in SPAWN_CONFIGS {
                // Apply view distances (uniform 8 vs mixed with one player at 6).
                for (i, &eid) in bw.eids.iter().enumerate() {
                    if let Some(p) = bw.server.players.players.get_mut(&eid) {
                        p.view.view_distance = if cfg.mixed_vd && i == 0 { 6 } else { 8 };
                    }
                }
                set_mob_spawn_knobs(&mut bw.server, cfg.mob_spawn_range, cfg.per_player);

                let parity_seed = 0x5030_59A0_0000_0001u64 as i64
                    ^ ((n as i64) << 16)
                    ^ (cfg.mob_spawn_range as i64);
                let (parity_digest, parity_mobs, parity_chunks) =
                    run_spawning_parity_window(&mut bw, parity_seed, 5);
                if verify_det {
                    let (d2, m2, c2) = run_spawning_parity_window(&mut bw, parity_seed, 5);
                    assert_eq!(
                        (parity_digest.as_str(), parity_mobs, parity_chunks),
                        (d2.as_str(), m2, c2),
                        "spawning nondeterminism in {} {} n={}",
                        cfg.name,
                        topo.as_str(),
                        n
                    );
                }

                // Timing: bursts of 4 ticks from 0 mobs so both empty-world spawning
                // and non-empty SpawnState census (`add_mobs`) are measured without
                // ever saturating the mobcap.
                let burst_len = 4usize;
                let warmup_bursts = 1usize;
                let measured_bursts = if n >= 512 { 3 } else { 4 };
                let mut tick_us = Vec::with_capacity(measured_bursts * burst_len);

                for b in 0..(warmup_bursts + measured_bursts) {
                    clear_overworld_mobs(&mut bw.server);
                    bw.drain_out();
                    {
                        let lv = bw.server.level_mut(LevelId::OVERWORLD);
                        lv.world.level_dat.time_of_day = 18000;
                        lv.world_ticks.random =
                            LegacyRandomSource::new(parity_seed.wrapping_add(b as i64 * 17));
                    }
                    bw.server.core.next_eid = 200_000;
                    for t in 0..burst_len {
                        bw.server
                            .level_mut(LevelId::OVERWORLD)
                            .world_ticks
                            .set_game_time((t + 1) as i64);
                        let t0 = Instant::now();
                        spawning::natural_spawn_tick(&mut bw.server);
                        let dt = t0.elapsed().as_secs_f64() * 1e6;
                        bw.drain_out();
                        if b >= warmup_bursts {
                            tick_us.push(dt);
                        }
                    }
                }

                let (avg, p50, p95) = summarize_us(&mut tick_us);
                if !quiet {
                    eprintln!(
                        "[spawning] {:22} {:10} n={:3} avg={:8.1}us p50={:8.1}us p95={:8.1}us mobs={:4} chunks={:5} digest={}",
                        cfg.name,
                        topo.as_str(),
                        n,
                        avg,
                        p50,
                        p95,
                        parity_mobs,
                        parity_chunks,
                        &parity_digest[..16]
                    );
                }
                rows.push(SpawningRow {
                    config: cfg.name.to_string(),
                    topology: topo.as_str().to_string(),
                    players: n,
                    mob_spawn_range: cfg.mob_spawn_range,
                    mixed_vd: cfg.mixed_vd,
                    per_player_mob_spawns: cfg.per_player,
                    us_per_tick: avg,
                    p50_us: p50,
                    p95_us: p95,
                    measured_ticks: tick_us.len(),
                    parity_mobs_spawned: parity_mobs,
                    parity_chunks_tried: parity_chunks,
                    parity_digest,
                });
            }
        }
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Suite 2: Waypoints
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct WaypointsRow {
    topology: String,
    players: usize,
    steady_on_us_per_tick: f64,
    steady_on_ns_per_call: f64,
    dynamic_on_us_per_tick: f64,
    dynamic_on_ns_per_call: f64,
    off_us_per_tick: f64,
    off_ns_per_call: f64,
    parity_packets: u64,
    parity_bytes: u64,
    parity_digest: String,
}

fn reset_waypoint_positions(bw: &mut BenchWorld, positions: &[Vec3]) {
    for (i, &eid) in bw.eids.iter().enumerate() {
        let p = positions[i];
        if let Some(pl) = bw.server.players_mut().players.get_mut(&eid) {
            pl.pos = p;
            pl.view.center = ChunkPos::new(p.x.floor() as i32 >> 4, p.z.floor() as i32 >> 4);
        }
    }
    // Re-sync waypoint connections from scratch by cycling locator_bar off -> on.
    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar false", 4);
    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar true", 4);
    bw.drain_out();
}

fn step_waypoint_positions(bw: &mut BenchWorld, cur: &mut [Vec3], half: f64, step_tick: usize) {
    for (i, &eid) in bw.eids.iter().enumerate() {
        // Deterministic mix: every player walks smoothly, and every 4 ticks a subset jumps
        // 24 blocks so Block <-> Chunk <-> Azimuth transitions and remakes happen frequently.
        let (dx, dz) = if step_tick % 4 == 0 && i % 5 == 0 {
            (24.0, 12.0)
        } else {
            (1.5, 0.75)
        };
        let mut nx = cur[i].x + dx;
        let mut nz = cur[i].z + dz;
        if nx > half {
            nx -= 2.0 * half;
        }
        if nz > half {
            nz -= 2.0 * half;
        }
        cur[i] = Vec3::new(nx, PLAYER_Y, nz);
        if let Some(pl) = bw.server.players_mut().players.get_mut(&eid) {
            pl.pos = cur[i];
            pl.view.center = ChunkPos::new(nx.floor() as i32 >> 4, nz.floor() as i32 >> 4);
        }
    }
}

fn run_waypoint_parity_window(
    bw: &mut BenchWorld,
    base_positions: &[Vec3],
    half: f64,
) -> (String, u64, u64) {
    // Start with locator_bar false, reset positions, then toggle ON and capture ALL
    // packets emitted from initial Track + 8 ticks of dynamic moves + toggle OFF + 2 off ticks.
    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar false", 4);
    for (i, &eid) in bw.eids.iter().enumerate() {
        let p = base_positions[i];
        if let Some(pl) = bw.server.players_mut().players.get_mut(&eid) {
            pl.pos = p;
            pl.view.center = ChunkPos::new(p.x.floor() as i32 >> 4, p.z.floor() as i32 >> 4);
        }
    }
    bw.drain_out();

    let mut digest = Digest128::new();
    let mut total_frames = 0u64;
    let mut total_bytes = 0u64;

    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar true", 4);
    let (f0, b0) = bw.drain_and_hash_frames(&mut digest);
    total_frames += f0;
    total_bytes += b0;

    let mut cur = base_positions.to_vec();
    for t in 0..8usize {
        step_waypoint_positions(bw, &mut cur, half, t);
        let eids = bw.eids.clone();
        for eid in eids {
            waypoints::on_move(&mut bw.server, eid);
        }
        let (f, b) = bw.drain_and_hash_frames(&mut digest);
        total_frames += f;
        total_bytes += b;
    }

    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar false", 4);
    let (foff, boff) = bw.drain_and_hash_frames(&mut digest);
    total_frames += foff;
    total_bytes += boff;

    for _ in 0..2 {
        let eids = bw.eids.clone();
        for eid in eids {
            waypoints::on_move(&mut bw.server, eid);
        }
        let (f, b) = bw.drain_and_hash_frames(&mut digest);
        assert_eq!(f, 0, "locator_bar=false must emit zero waypoint packets");
        total_frames += f;
        total_bytes += b;
    }

    (digest.hex(), total_frames, total_bytes)
}

fn run_waypoints_suite(
    player_counts: &[usize],
    template: &Chunk,
    verify_det: bool,
    quiet: bool,
) -> anyhow::Result<Vec<WaypointsRow>> {
    let mut rows = Vec::new();
    for &topo in &[Topology::Uhc, Topology::Deathmatch] {
        let half = topo.half_extent();
        for &n in player_counts {
            let positions = generate_positions(topo, n);
            let client_vds = vec![4i8; n];
            let mut bw = BenchWorld::new(
                &format!("wp-{}-{n}", topo.as_str()),
                n,
                4,
                4,
                &client_vds,
                &positions,
                1,
                template,
            )?;

            // Parity window
            let (parity_digest, parity_packets, parity_bytes) =
                run_waypoint_parity_window(&mut bw, &positions, half);
            if verify_det {
                let (d2, p2, b2) = run_waypoint_parity_window(&mut bw, &positions, half);
                assert_eq!(
                    (parity_digest.as_str(), parity_packets, parity_bytes),
                    (d2.as_str(), p2, b2),
                    "waypoints nondeterminism in {} n={}",
                    topo.as_str(),
                    n
                );
            }

            // Steady locator_bar = true
            reset_waypoint_positions(&mut bw, &positions);
            let eids = bw.eids.clone();
            let warmup = if n >= 512 { 5 } else { 15 };
            let ticks_steady: u64 = if n <= 129 {
                100
            } else if n <= 200 {
                50
            } else {
                20
            };
            for _ in 0..warmup {
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
            }
            bw.drain_out();

            let t0 = Instant::now();
            for _ in 0..ticks_steady {
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
            }
            let dt_steady = t0.elapsed();
            bw.drain_out();

            // Dynamic moving locator_bar = true (real updates + packet framing)
            reset_waypoint_positions(&mut bw, &positions);
            let mut cur = positions.clone();
            let ticks_dyn: u64 = if n <= 129 {
                30
            } else if n <= 200 {
                20
            } else {
                6
            };
            let dyn_warmup = if n >= 512 { 2usize } else { 4usize };
            for w in 0..dyn_warmup {
                step_waypoint_positions(&mut bw, &mut cur, half, w);
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
                bw.drain_out();
            }
            let mut dyn_ns: u128 = 0;
            for t in 0..ticks_dyn as usize {
                step_waypoint_positions(&mut bw, &mut cur, half, t + dyn_warmup);
                let s = Instant::now();
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
                dyn_ns += s.elapsed().as_nanos();
                bw.drain_out();
            }

            // locator_bar = false
            let gr = bw
                .server
                .run_command(None, "bench", "gamerule locator_bar false", 4);
            assert!(gr.contains("false"), "unexpected gamerule reply: {gr}");
            bw.drain_out();
            let ticks_off: u64 = 200;
            for _ in 0..20 {
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
            }
            let t2 = Instant::now();
            for _ in 0..ticks_off {
                for &eid in &eids {
                    waypoints::on_move(&mut bw.server, eid);
                }
            }
            let dt_off = t2.elapsed();

            let steady_us = dt_steady.as_secs_f64() * 1e6 / ticks_steady as f64;
            let steady_ns_call =
                dt_steady.as_secs_f64() * 1e9 / (ticks_steady * n as u64) as f64;
            let dyn_us = (dyn_ns as f64 / 1e3) / ticks_dyn as f64;
            let dyn_ns_call = (dyn_ns as f64) / (ticks_dyn * n as u64) as f64;
            let off_us = dt_off.as_secs_f64() * 1e6 / ticks_off as f64;
            let off_ns_call = dt_off.as_secs_f64() * 1e9 / (ticks_off * n as u64) as f64;

            if !quiet {
                eprintln!(
                    "[waypoints] {:10} n={:3} steady={:8.1}us dyn={:8.1}us off={:6.2}us pkts={:6} digest={}",
                    topo.as_str(),
                    n,
                    steady_us,
                    dyn_us,
                    off_us,
                    parity_packets,
                    &parity_digest[..16]
                );
            }

            rows.push(WaypointsRow {
                topology: topo.as_str().to_string(),
                players: n,
                steady_on_us_per_tick: steady_us,
                steady_on_ns_per_call: steady_ns_call,
                dynamic_on_us_per_tick: dyn_us,
                dynamic_on_ns_per_call: dyn_ns_call,
                off_us_per_tick: off_us,
                off_ns_per_call: off_ns_call,
                parity_packets,
                parity_bytes,
                parity_digest,
            });
        }
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Suite 3: Step-on & Player-Probe / Vitals
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct ProbesRow {
    scenario: String,
    players: usize,
    us_per_tick: f64,
    ns_per_player: f64,
    p50_us: f64,
    p95_us: f64,
    measured_ticks: usize,
    parity_digest: String,
}

#[derive(Clone, Copy)]
enum ProbeScenario {
    OrdinaryClear,
    OrdinaryRainingBurning,
    SpecialBlocksRaining,
}

impl ProbeScenario {
    fn as_str(self) -> &'static str {
        match self {
            ProbeScenario::OrdinaryClear => "ordinary_clear",
            ProbeScenario::OrdinaryRainingBurning => "ordinary_raining_burning",
            ProbeScenario::SpecialBlocksRaining => "special_blocks_raining",
        }
    }
}

fn grid_positions(n: usize) -> Vec<Vec3> {
    // Space players 4 blocks apart on a deterministic grid centered around (0, 64, 0)
    // so every player owns an isolated supporting block and optional overhead roof block.
    let side = (n as f64).sqrt().ceil() as i32;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let gx = (i as i32 % side) - side / 2;
        let gz = (i as i32 / side) - side / 2;
        out.push(Vec3::new((gx * 4) as f64 + 0.5, PLAYER_Y, (gz * 4) as f64 + 0.5));
    }
    out
}

fn special_block_state(idx: usize) -> BlockState {
    match idx % 7 {
        0 => Block::from_name("minecraft:magma_block").unwrap().default_state(),
        1 => Block::from_name("minecraft:slime_block").unwrap().default_state(),
        2 => {
            let st = Block::from_name("minecraft:redstone_ore").unwrap().default_state();
            st.with_property("lit", "false").unwrap_or(st)
        }
        3 => {
            let st = Block::from_name("minecraft:redstone_ore").unwrap().default_state();
            st.with_property("lit", "true").unwrap_or(st)
        }
        4 => {
            let st = Block::from_name("minecraft:turtle_egg").unwrap().default_state();
            st.with_property("eggs", "4").unwrap_or(st)
        }
        5 => Block::from_name("minecraft:sculk_sensor").unwrap().default_state(),
        _ => Block::from_name("minecraft:sculk_shrieker").unwrap().default_state(),
    }
}

fn configure_probe_scenario(
    bw: &mut BenchWorld,
    positions: &[Vec3],
    scenario: ProbeScenario,
    seed: i64,
) {
    let grass = Block::from_name("minecraft:grass_block").unwrap().default_state();
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();
    let air = BlockState::AIR;

    let raining = !matches!(scenario, ProbeScenario::OrdinaryClear);
    bw.server.core.weather_rain = raining;
    bw.server.core.weather_thunder = false;
    bw.server.core.rng_counter.set(0);
    bw.server.core.sound_seed_counter.set(0);
    bw.server.players.player_damage_log.clear();
    {
        let lv = bw.server.level_mut(LevelId::OVERWORLD);
        lv.world.weather.raining = raining;
        lv.world.rain_level = if raining { 1.0 } else { 0.0 };
        lv.world.thunder_level = 0.0;
        lv.world_ticks = beichen_world::ticks::WorldTicks::seeded(seed as u64, 0);
        lv.world_ticks.set_game_time(100);
        lv.world_ticks.random = LegacyRandomSource::new(seed);
        lv.block_updates.clear();
        let _ = lv.world.take_shrieker_responses();
    }

    for (i, &eid) in bw.eids.iter().enumerate() {
        let pos = positions[i];
        let on_pos = on_pos_legacy(pos);
        let roof_pos = BlockPos::new(on_pos.x, SURFACE_Y + 5, on_pos.z);

        let support_state = match scenario {
            ProbeScenario::OrdinaryClear | ProbeScenario::OrdinaryRainingBurning => {
                if i % 2 == 0 {
                    grass
                } else {
                    stone
                }
            }
            ProbeScenario::SpecialBlocksRaining => special_block_state(i),
        };
        // In raining scenarios, 25% of players burn; half of burning players stand under a
        // stone roof at y+5 (shielded from rain) and half stand in open sky (extinguished by
        // `is_raining_at`). This makes `is_raining_at` parity sensitive to both true & false.
        let burning = raining && (i % 4 == 0);
        let roofed = burning && (i % 8 == 0);

        {
            let world = &mut bw.server.level_mut(LevelId::OVERWORLD).world;
            world.set_block(on_pos, support_state);
            world.set_block(roof_pos, if roofed { stone } else { air });
            // Reset sculk sensor/shrieker BE state cleanly if present.
            if let Some(s) = world.sculk_sensor_mut(on_pos) {
                s.last_vibration_frequency = 0;
                s.vibration = Default::default();
            }
            if let Some(sh) = world.sculk_shrieker_mut(on_pos) {
                sh.warning_level = 0;
                sh.vibration = Default::default();
            }
        }

        if let Some(p) = bw.server.players.players.get_mut(&eid) {
            p.pos = pos;
            p.on_ground = true;
            p.dead = false;
            p.health = 20.0;
            p.food = 20;
            p.food_data = Default::default();
            p.food_data.food_level = 20;
            p.food_data.saturation_level = 0.0;
            p.saturation = 0.0;
            p.exhaustion = 0.0;
            p.damage_cooldown_time = 0;
            p.last_hurt = 0.0;
            p.last_damage = None;
            p.hurt_marked = false;
            p.warden_spawn_tracker = Default::default();
            p.fire_ticks = if burning { 100 } else { 0 };
            p.delta = Vec3::new(0.25, 0.0, -0.15);
            // Exercise sneaking parity branch on 1/14th of special-block players.
            p.input_shift = matches!(scenario, ProbeScenario::SpecialBlocksRaining) && (i % 14 == 0);
            p.tick_count = 100;
            p.last_known_position = Some(pos);
            p.last_known_speed = Vec3::new(0.0, 0.0, 0.0);
        }
    }
    bw.drain_out();
}

fn run_probes_parity_window(
    bw: &mut BenchWorld,
    positions: &[Vec3],
    scenario: ProbeScenario,
    seed: i64,
    ticks: usize,
) -> String {
    configure_probe_scenario(bw, positions, scenario, seed);
    let mut digest = Digest128::new();

    for t in 0..ticks {
        bw.server
            .level_mut(LevelId::OVERWORLD)
            .world_ticks
            .set_game_time(100 + t as i64 + 1);
        health::tick_player_shim(&mut bw.server);
        if matches!(scenario, ProbeScenario::SpecialBlocksRaining) {
            sculk_sensor::tick(&mut bw.server);
        }
        bw.drain_out();
    }

    // Hash final player vitals + physics deltas + world supporting block states + sculk BEs.
    for (i, &eid) in bw.eids.iter().enumerate() {
        let on_pos = on_pos_legacy(positions[i]);
        if let Some(p) = bw.server.players.players.get(&eid) {
            digest.mix_i32(eid);
            digest.mix_f32(p.health);
            digest.mix_i32(p.food);
            digest.mix_f32(p.saturation);
            digest.mix_i32(p.fire_ticks);
            digest.mix_i32(p.damage_cooldown_time);
            digest.mix_bool(p.dead);
            digest.mix_f64(p.delta.x);
            digest.mix_f64(p.delta.y);
            digest.mix_f64(p.delta.z);
            digest.mix_i32(p.warden_spawn_tracker.warning_level);
            digest.mix_i32(p.warden_spawn_tracker.cooldown_ticks);
        }
        let world = &mut bw.server.level_mut(LevelId::OVERWORLD).world;
        let st = world.block_state(on_pos);
        digest.mix_u64(st.0 as u64);
        if let Some(s) = world.sculk_sensor(on_pos) {
            digest.mix_u64(0x5C01);
            digest.mix_u64(s.last_vibration_frequency as u64);
            digest.mix_i32(s.vibration.travel_time_in_ticks);
            if let Some(ref cur) = s.vibration.current {
                digest.mix_str(cur.game_event.0);
                digest.mix_i32(cur.source.unwrap_or(-1));
                digest.mix_f32(cur.distance);
            }
        }
        if let Some(sh) = world.sculk_shrieker_mut(on_pos) {
            digest.mix_u64(0x5C02);
            digest.mix_i32(sh.warning_level);
            digest.mix_i32(sh.vibration.travel_time_in_ticks);
            if let Some(ref cur) = sh.vibration.current {
                digest.mix_str(cur.game_event.0);
                digest.mix_i32(cur.source.unwrap_or(-1));
                digest.mix_f32(cur.distance);
            }
        }
    }
    let shrieker_responses = bw
        .server
        .level_mut(LevelId::OVERWORLD)
        .world
        .take_shrieker_responses();
    digest.mix_u64(shrieker_responses.len() as u64);
    for r in shrieker_responses {
        digest.mix_i32(r.pos.x);
        digest.mix_i32(r.pos.y);
        digest.mix_i32(r.pos.z);
        digest.mix_bool(r.can_summon);
        digest.mix_i32(r.warning_level);
    }

    digest.hex()
}

fn run_probes_suite(
    player_counts: &[usize],
    template: &Chunk,
    verify_det: bool,
    quiet: bool,
) -> anyhow::Result<Vec<ProbesRow>> {
    let mut rows = Vec::new();
    let scenarios = [
        ProbeScenario::OrdinaryClear,
        ProbeScenario::OrdinaryRainingBurning,
        ProbeScenario::SpecialBlocksRaining,
    ];

    for &n in player_counts {
        let positions = grid_positions(n);
        let client_vds = vec![4i8; n];
        let mut bw = BenchWorld::new(
            &format!("probes-{n}"),
            n,
            4,
            4,
            &client_vds,
            &positions,
            2,
            template,
        )?;

        for &scenario in &scenarios {
            let seed = 0x5030_9900_0000_0001u64 as i64 ^ ((n as i64) << 8) ^ (scenario as i64);
            let parity_digest = run_probes_parity_window(&mut bw, &positions, scenario, seed, 15);
            if verify_det {
                let d2 = run_probes_parity_window(&mut bw, &positions, scenario, seed, 15);
                assert_eq!(
                    parity_digest,
                    d2,
                    "probes nondeterminism in {} n={}",
                    scenario.as_str(),
                    n
                );
            }

            // Timing pass: reset scenario state every 20 ticks outside the timer so
            // burning/health/redstone-ore/turtle-egg states stay active during measurement.
            let warmup_ticks = 20usize;
            let measured_ticks = if n >= 512 { 60 } else { 100 };
            let mut samples = Vec::with_capacity(measured_ticks);

            configure_probe_scenario(&mut bw, &positions, scenario, seed);
            for t in 0..(warmup_ticks + measured_ticks) {
                if t > 0 && t % 20 == 0 {
                    configure_probe_scenario(
                        &mut bw,
                        &positions,
                        scenario,
                        seed.wrapping_add(t as i64),
                    );
                }
                bw.server
                    .level_mut(LevelId::OVERWORLD)
                    .world_ticks
                    .set_game_time(100 + (t % 20) as i64 + 1);
                let t0 = Instant::now();
                health::tick_player_shim(&mut bw.server);
                let dt = t0.elapsed().as_secs_f64() * 1e6;
                bw.drain_out();
                if t >= warmup_ticks {
                    samples.push(dt);
                }
            }

            let (avg, p50, p95) = summarize_us(&mut samples);
            let ns_per_player = (avg * 1e3) / n as f64;
            if !quiet {
                eprintln!(
                    "[probes]   {:24} n={:3} avg={:7.1}us ({:6.0}ns/p) p50={:7.1}us p95={:7.1}us digest={}",
                    scenario.as_str(),
                    n,
                    avg,
                    ns_per_player,
                    p50,
                    p95,
                    &parity_digest[..16]
                );
            }
            rows.push(ProbesRow {
                scenario: scenario.as_str().to_string(),
                players: n,
                us_per_tick: avg,
                ns_per_player,
                p50_us: p50,
                p95_us: p95,
                measured_ticks: samples.len(),
                parity_digest,
            });
        }
    }
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Suite 4: Full 200-Player UHC Server Tick Breakdown
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
struct PhaseTiming {
    phase: String,
    avg_us: f64,
    max_us: f64,
    pct_of_measured: f64,
}

#[derive(Clone, Serialize)]
struct SubphaseTiming {
    group: String,
    name: String,
    calls: u64,
    avg_us_per_tick: f64,
}

#[derive(Clone, Serialize)]
struct FullTickReport {
    players: usize,
    topology: String,
    measured_ticks: usize,
    move_handle_avg_us: f64,
    server_tick_avg_us: f64,
    server_tick_p50_us: f64,
    server_tick_p95_us: f64,
    server_tick_max_us: f64,
    total_avg_us: f64,
    live_mobs_end: usize,
    loaded_chunks: usize,
    phases: Vec<PhaseTiming>,
    fleet_subphases: Vec<SubphaseTiming>,
}

const REPORT_PHASES: &[u8] = &[
    phase::EVENTS,
    phase::CHUNK_IO,
    phase::WORLD_BORDER,
    phase::PLAYER_TICK,
    phase::ENTITY_SYNC,
    phase::WORLD_HOUSEKEEPING,
    phase::SCHEDULED_TICKS,
    phase::RANDOM_TICKS,
    phase::BLOCK_EVENTS,
    phase::EMPTY_TIME,
    phase::BLOCK_ENTITIES,
    phase::REGION_JOBS,
    phase::LEVEL_EVENT_FLUSH,
    phase::BLOCK_UPDATES,
    phase::LIGHT_FLUSH,
    phase::NATURAL_SPAWN,
    phase::HEALTH,
    phase::ENTITIES,
    phase::GAME_HOOK,
    phase::CROSS_LEVEL,
    phase::PLUGINS,
];

fn run_fulltick_suite(template: &Chunk, quiet: bool) -> anyhow::Result<FullTickReport> {
    let n = 200usize;
    let positions = generate_positions(Topology::Uhc, n);
    let client_vds = vec![8i8; n];
    let mut bw = BenchWorld::new(
        "fulltick-uhc-200",
        n,
        8,
        8,
        &client_vds,
        &positions,
        9,
        template,
    )?;

    // Configure realistic active UHC world: night time (active spawning), raining + 25% burning,
    // locator_bar = true, mob_spawn_range = 8, vanilla mobcaps.
    set_mob_spawn_knobs(&mut bw.server, 8, false);
    let _ = bw
        .server
        .run_command(None, "bench", "gamerule locator_bar true", 4);
    bw.server.core.weather_rain = true;
    {
        let lv = bw.server.level_mut(LevelId::OVERWORLD);
        lv.world.level_dat.time_of_day = 18000;
        lv.world.weather.raining = true;
        lv.world.rain_level = 1.0;
        lv.world_ticks.random = LegacyRandomSource::new(0x5030_F011_71C0_0200u64 as i64);
    }
    for (i, &eid) in bw.eids.iter().enumerate() {
        if let Some(p) = bw.server.players.players.get_mut(&eid) {
            if i % 4 == 0 {
                p.fire_ticks = 200;
            }
            p.awaiting_teleport = 0;
        }
    }
    bw.drain_out();

    let warmup = 10usize;
    let measured = 100usize;
    let mut cur = positions.clone();
    let eids = bw.eids.clone();

    let mut move_us_samples = Vec::with_capacity(measured);
    let mut tick_us_samples = Vec::with_capacity(measured);

    #[cfg(feature = "fleet-profile")]
    let mut world_prof = beichen_world::tick_profile::Summary::start();
    #[cfg(feature = "fleet-profile")]
    {
        let _ = beichen_server::movement_profile::take();
        let _ = spawning::spawn_profile_take();
    }

    for t in 0..(warmup + measured) {
        if t == warmup {
            #[cfg(feature = "fleet-profile")]
            {
                let _ = beichen_server::movement_profile::take();
                let _ = spawning::spawn_profile_take();
                world_prof = beichen_world::tick_profile::Summary::start();
            }
        }
        // Keep a subset of players burning periodically so rain-extinguish checks stay active.
        if t % 20 == 0 {
            for (i, &eid) in eids.iter().enumerate() {
                if i % 4 == 0
                    && let Some(p) = bw.server.players.players.get_mut(&eid)
                {
                    p.fire_ticks = 200;
                }
            }
        }
        // Drive realistic walking movement (~4.3 blocks/s = 0.215 blocks/tick) via
        // `play::handle` (MovePlayerPos + ClientTickEnd), crossing block borders every ~5 ticks.
        let tm0 = Instant::now();
        for (i, &eid) in eids.iter().enumerate() {
            let dir = if (t / 40 + i) % 2 == 0 { 1.0 } else { -1.0 };
            let nx = (cur[i].x + 0.18 * dir).clamp(-498.0, 498.0);
            let nz = (cur[i].z + 0.12 * dir).clamp(-498.0, 498.0);
            cur[i] = Vec3::new(nx, PLAYER_Y, nz);
            play::handle(
                &mut bw.server,
                eid,
                ServerboundPlay::MovePlayerPos(MovePlayerPos {
                    x: nx,
                    y: PLAYER_Y,
                    z: nz,
                    on_ground: true,
                    horizontal_collision: false,
                }),
            );
            play::handle(&mut bw.server, eid, ServerboundPlay::ClientTickEnd(ClientTickEnd));
        }
        let move_us = tm0.elapsed().as_secs_f64() * 1e6;
        if t == 0 {
            let p0 = bw.server.players.players.get(&eids[0]).unwrap().pos;
            assert!(
                (p0.x - positions[0].x).abs() > 0.05 || (p0.z - positions[0].z).abs() > 0.05,
                "fulltick player 0 did not move! initial={:?} after={:?}",
                positions[0],
                p0
            );
        }

        let tt0 = Instant::now();
        bw.server.tick();
        let tick_us = tt0.elapsed().as_secs_f64() * 1e6;
        bw.drain_out();

        if t >= warmup {
            move_us_samples.push(move_us);
            tick_us_samples.push(tick_us);
            #[cfg(feature = "fleet-profile")]
            {
                let _ = world_prof.finish_tick((t - warmup) as u32);
            }
        }
    }

    let (move_avg, _, _) = summarize_us(&mut move_us_samples);
    let (tick_avg, tick_p50, tick_p95) = summarize_us(&mut tick_us_samples);
    let tick_max = tick_us_samples.iter().copied().fold(0.0f64, f64::max);

    let tick_count = bw.server.core.tick_count;
    let mut raw_phases = Vec::with_capacity(REPORT_PHASES.len());
    let mut total_measured_ms = 0.0f64;
    for &ph in REPORT_PHASES {
        let (avg_ms, max_ms) = bw
            .server
            .services
            .tick_profile
            .slot_stats(tick_count, ph, measured);
        if ph != phase::PLUGINS {
            total_measured_ms += avg_ms;
        }
        raw_phases.push((ph, avg_ms, max_ms));
    }
    let phases: Vec<PhaseTiming> = raw_phases
        .into_iter()
        .map(|(ph, avg_ms, max_ms)| PhaseTiming {
            phase: phase::name(ph),
            avg_us: avg_ms * 1e3,
            max_us: max_ms * 1e3,
            pct_of_measured: 100.0 * avg_ms / total_measured_ms.max(1e-9),
        })
        .collect();

    #[allow(unused_mut)]
    let mut fleet_subphases = Vec::new();
    #[cfg(feature = "fleet-profile")]
    {
        for (name, calls, ns) in beichen_server::movement_profile::take() {
            fleet_subphases.push(SubphaseTiming {
                group: "movement".into(),
                name: name.into(),
                calls,
                avg_us_per_tick: (ns as f64 / 1e3) / measured as f64,
            });
        }
        for (name, calls, ns) in spawning::spawn_profile_take() {
            fleet_subphases.push(SubphaseTiming {
                group: "spawning".into(),
                name: name.into(),
                calls,
                avg_us_per_tick: (ns as f64 / 1e3) / measured as f64,
            });
        }
        for (name, calls, ns, _, _, _) in world_prof.rows() {
            fleet_subphases.push(SubphaseTiming {
                group: "world".into(),
                name: name.into(),
                calls,
                avg_us_per_tick: (ns as f64 / 1e3) / measured as f64,
            });
        }
    }

    let live_mobs_end = bw
        .server
        .level(LevelId::OVERWORLD)
        .entities
        .iter()
        .filter(|e| !e.removed)
        .count();
    let loaded_chunks = bw.server.level(LevelId::OVERWORLD).world.loaded_count();

    if !quiet {
        eprintln!(
            "[fulltick] uhc n={n} move_handle={move_avg:.1}us server_tick={tick_avg:.1}us (p50={tick_p50:.1}us p95={tick_p95:.1}us max={tick_max:.1}us) total={:.1}us mobs={live_mobs_end} chunks={loaded_chunks}",
            move_avg + tick_avg
        );
    }

    Ok(FullTickReport {
        players: n,
        topology: "uhc".into(),
        measured_ticks: measured,
        move_handle_avg_us: move_avg,
        server_tick_avg_us: tick_avg,
        server_tick_p50_us: tick_p50,
        server_tick_p95_us: tick_p95,
        server_tick_max_us: tick_max,
        total_avg_us: move_avg + tick_avg,
        live_mobs_end,
        loaded_chunks,
        phases,
        fleet_subphases,
    })
}

// ---------------------------------------------------------------------------
// Stats, CLI & Output
// ---------------------------------------------------------------------------

fn summarize_us(samples: &mut [f64]) -> (f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let avg = samples.iter().sum::<f64>() / samples.len() as f64;
    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = samples[samples.len() / 2];
    let p95_idx = ((samples.len() as f64 * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(samples.len() - 1);
    let p95 = samples[p95_idx];
    (avg, p50, p95)
}

#[derive(Serialize)]
struct BenchReport {
    suite: String,
    player_counts: Vec<usize>,
    fleet_profile_enabled: bool,
    spawning: Option<Vec<SpawningRow>>,
    waypoints: Option<Vec<WaypointsRow>>,
    probes: Option<Vec<ProbesRow>>,
    fulltick: Option<FullTickReport>,
}

fn print_human_report(report: &BenchReport) {
    if let Some(ref rows) = report.spawning {
        println!("\n=== SPAWNING BENCHMARK & PARITY ===");
        println!(
            "{:<23} {:<10} {:>5} {:>10} {:>10} {:>10} {:>6} {:>7}  {}",
            "config", "topology", "n", "avg_us", "p50_us", "p95_us", "mobs", "chunks", "parity_digest"
        );
        for r in rows {
            println!(
                "{:<23} {:<10} {:>5} {:>10.1} {:>10.1} {:>10.1} {:>6} {:>7}  {}",
                r.config,
                r.topology,
                r.players,
                r.us_per_tick,
                r.p50_us,
                r.p95_us,
                r.parity_mobs_spawned,
                r.parity_chunks_tried,
                r.parity_digest
            );
        }
    }

    if let Some(ref rows) = report.waypoints {
        println!("\n=== WAYPOINTS BENCHMARK & PARITY ===");
        println!(
            "{:<10} {:>5} {:>11} {:>11} {:>9} {:>8} {:>10}  {}",
            "topology", "n", "steady_us", "dyn_us", "off_us", "pkts", "bytes", "parity_digest"
        );
        for r in rows {
            println!(
                "{:<10} {:>5} {:>11.1} {:>11.1} {:>9.2} {:>8} {:>10}  {}",
                r.topology,
                r.players,
                r.steady_on_us_per_tick,
                r.dynamic_on_us_per_tick,
                r.off_us_per_tick,
                r.parity_packets,
                r.parity_bytes,
                r.parity_digest
            );
        }
    }

    if let Some(ref rows) = report.probes {
        println!("\n=== STEP-ON & VITALS PROBES BENCHMARK & PARITY ===");
        println!(
            "{:<25} {:>5} {:>10} {:>10} {:>10} {:>10}  {}",
            "scenario", "n", "avg_us", "ns/player", "p50_us", "p95_us", "parity_digest"
        );
        for r in rows {
            println!(
                "{:<25} {:>5} {:>10.1} {:>10.1} {:>10.1} {:>10.1}  {}",
                r.scenario,
                r.players,
                r.us_per_tick,
                r.ns_per_player,
                r.p50_us,
                r.p95_us,
                r.parity_digest
            );
        }
    }

    if let Some(ref ft) = report.fulltick {
        println!("\n=== FULL SERVER TICK BREAKDOWN (200-PLAYER UHC) ===");
        println!(
            "move_handle: {:.1} us/tick | server.tick(): {:.1} us/tick (p50={:.1}, p95={:.1}, max={:.1}) | total: {:.1} us/tick | mobs={} chunks={}",
            ft.move_handle_avg_us,
            ft.server_tick_avg_us,
            ft.server_tick_p50_us,
            ft.server_tick_p95_us,
            ft.server_tick_max_us,
            ft.total_avg_us,
            ft.live_mobs_end,
            ft.loaded_chunks
        );
        println!("{:<20} {:>10} {:>10} {:>8}", "phase", "avg_us", "max_us", "share%");
        for p in &ft.phases {
            if p.avg_us >= 0.5 || p.max_us >= 1.0 {
                println!(
                    "{:<20} {:>10.1} {:>10.1} {:>7.1}%",
                    p.phase, p.avg_us, p.max_us, p.pct_of_measured
                );
            }
        }
        if !ft.fleet_subphases.is_empty() {
            println!("\n--- FLEET-PROFILE SUB-PHASES ---");
            println!("{:<10} {:<24} {:>10} {:>12}", "group", "name", "calls", "avg_us/tick");
            for s in &ft.fleet_subphases {
                if s.calls > 0 || s.avg_us_per_tick > 0.0 {
                    println!(
                        "{:<10} {:<24} {:>10} {:>12.1}",
                        s.group, s.name, s.calls, s.avg_us_per_tick
                    );
                }
            }
        }
    }
}

fn main() -> anyhow::Result<()> {
    let mut suite = String::from("all");
    let mut json_out = false;
    let mut verify_det = false;
    let mut player_counts: Vec<usize> = DEFAULT_PLAYER_COUNTS.to_vec();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--suite" => {
                suite = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--suite requires a value"))?;
            }
            "--players" => {
                let raw = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--players requires a comma-separated list"))?;
                player_counts = raw
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|s| s.trim().parse::<usize>())
                    .collect::<Result<Vec<_>, _>>()?;
                if player_counts.is_empty() {
                    anyhow::bail!("--players list cannot be empty");
                }
            }
            "--json" => json_out = true,
            "--verify-determinism" => verify_det = true,
            "--help" | "-h" => {
                println!(
                    "Usage: p0_scaling_bench [--suite all|spawning|waypoints|probes|fulltick] [--players 50,100,128,129,200,512] [--json] [--verify-determinism]"
                );
                return Ok(());
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }

    match suite.as_str() {
        "all" | "spawning" | "waypoints" | "probes" | "fulltick" => {}
        other => anyhow::bail!(
            "invalid --suite '{other}'; expected one of: all, spawning, waypoints, probes, fulltick"
        ),
    }

    // Ensure vanilla-data is initialized once before building the chunk template.
    let template = build_flat_chunk_template();

    let run_spawning = suite == "all" || suite == "spawning";
    let run_waypoints = suite == "all" || suite == "waypoints";
    let run_probes = suite == "all" || suite == "probes";
    let run_fulltick = suite == "all" || suite == "fulltick";

    let spawning_rows = if run_spawning {
        Some(run_spawning_suite(&player_counts, &template, verify_det, json_out)?)
    } else {
        None
    };
    let waypoints_rows = if run_waypoints {
        Some(run_waypoints_suite(&player_counts, &template, verify_det, json_out)?)
    } else {
        None
    };
    let probes_rows = if run_probes {
        Some(run_probes_suite(&player_counts, &template, verify_det, json_out)?)
    } else {
        None
    };
    let fulltick_report = if run_fulltick {
        Some(run_fulltick_suite(&template, json_out)?)
    } else {
        None
    };

    let report = BenchReport {
        suite,
        player_counts,
        fleet_profile_enabled: cfg!(feature = "fleet-profile"),
        spawning: spawning_rows,
        waypoints: waypoints_rows,
        probes: probes_rows,
        fulltick: fulltick_report,
    };

    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human_report(&report);
    }

    Ok(())
}
