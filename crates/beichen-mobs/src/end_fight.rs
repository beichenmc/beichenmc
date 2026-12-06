//! `EnderDragonFight` — the per-dimension End boss fight SavedData
//! (`EnderDragonFight`, `DragonRespawnStage`, 26.1.2).
//!
//! The fight owns the boss bar, the arena gate, the exit-portal/gateway
//! placement, the dragon acquisition loop and the crystal-respawn animation.
//! It is created for dimensions whose `DimensionType.has_ender_dragon_fight`
//! is set (`ServerLevel`) — in vanilla data only the End.
//!
//! Persistence: `<world.dir>/data/minecraft/ender_dragon_fight.dat`, gzip NBT
//! `{data: <compound>, DataVersion}` (`SavedDataStorage`).
//!
//! # Port mapping notes
//!
//! - `ServerLevel.getChunkSource().addTicketWithRadius(TicketType.DRAGON, …)`
//!   (`EnderDragonFight`) maps onto `World::add_dragon_ticket`:
//!   the arena chunks within radius 9 of `(0, 0)` are requested and skip
//!   the unload sweep while the boss bar has players; the port's
//!   residency has no ticket levels, so the whole radius stays resident
//!   (vanilla's outer two rings are border-loaded only).
//! - `isArenaLoaded` maps `ChunkStatus.FULL` + `FullChunkStatus.BLOCK_TICKING`
//!   onto the port's chunk residency (`World::chunks` holds only fully
//!   generated chunks; there is no per-chunk tick status).
//! - `chunk.getBlockEntities()` has no `TheEndPortalBlockEntity` in the port
//!   (the end portal carries no block entity), so "an active exit portal
//!   exists" is detected by scanning the chunks' palettes for `end_portal`
//!   blocks — the same set of positions the block entities would occupy.
//! - `waitForLightBeforeSending` has no port equivalent (the
//!   port's light is settled synchronously in `World::set_block`).
//! - The borrow split (`EndFightState` lives inside `Level`, every entry
//!   point takes it out, runs, and puts it back) means a callback that
//!   re-enters this module from inside the fight's own tick finds no state
//!   and is dropped. The only such window is the respawn stage's own
//!   explosions destroying a crystal (`EndCrystal.hurtServer` →
//!   `EnderDragonFight.onCrystalDestroyed`); `stage_tick` replays that
//!   callback for every crystal the explosion removed
//!   (`EndFightState::replay_crystal_destroyed`).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::text::Text;
use mc_random::{RandomSource, SingleThreadedRandomSource};
use uuid::Uuid;

use crate::{entities, mobs::crystal, mobs::dragon};
use beichen_gameplay_world::end_structures;
use beichen_state::level::LevelId;
use beichen_gameplay_world::WorldOps as _;
use beichen_player::entity::store::{EntData, NonPlayerEntity};
use beichen_world::blocks::dir;

/// `EnderDragonFight.MAX_TICKS_BEFORE_DRAGON_RESPAWN` (`EnderDragonFight`).
const MAX_TICKS_BEFORE_DRAGON_RESPAWN: i32 = 1200;
/// `EnderDragonFight.TIME_BETWEEN_CRYSTAL_SCANS`.
const TIME_BETWEEN_CRYSTAL_SCANS: i32 = 100;
/// `EnderDragonFight.TIME_BETWEEN_PLAYER_SCANS`.
pub const TIME_BETWEEN_PLAYER_SCANS: i32 = 20;
/// `EnderDragonFight.ARENA_SIZE_CHUNKS`.
const ARENA_SIZE_CHUNKS: i32 = 8;
/// `EnderDragonFight.GATEWAY_COUNT`.
const GATEWAY_COUNT: i32 = 20;
/// `EnderDragonFight.GATEWAY_DISTANCE`.
const GATEWAY_DISTANCE: f64 = 96.0;
/// `EnderDragonFight.DRAGON_SPAWN_Y`.
pub const DRAGON_SPAWN_Y: i32 = 128;
/// `EnderDragon.createAttributes` max health (`EnderDragon`).
const DRAGON_MAX_HEALTH: f32 = 200.0;
/// The `0.15707963267948966` (π/20) gateway-angle step
/// (`EnderDragonFight`).
const GATEWAY_ANGLE_STEP: f64 = 0.15707963267948966;
/// `<world>/data/minecraft/ender_dragon_fight.dat` (`SavedDataStorage.getDataFile`).
const FIGHT_FILE: &str = "minecraft/ender_dragon_fight.dat";

/// `Direction.Plane.HORIZONTAL.faces` (`Direction`) — `[N, E, S, W]`.
const PLANE_HORIZONTAL: [u8; 4] = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST];

// ---------------------------------------------------------------------------
// DragonRespawnStage
// ---------------------------------------------------------------------------

/// `DragonRespawnStage` (`DragonRespawnStage`).
pub use beichen_state::misc_state::RespawnStage;


// ---------------------------------------------------------------------------
// ServerBossEvent
// ---------------------------------------------------------------------------

/// `ServerBossEvent` — the shared implementation lives in
/// `beichen_state::boss_bar`; the fight only pins the End's styling:
/// `BossBarColor.PINK` + `BossBarOverlay.PROGRESS` and
/// `setPlayBossMusic(true).setCreateWorldFog(true)`
/// (`EnderDragonFight`).
use beichen_state::misc_state::dragon_bar;

// ---------------------------------------------------------------------------
// BlockPattern (the exit portal bedrock pattern)
// ---------------------------------------------------------------------------

/// `EnderDragonFight.exitPortalPattern` (`EnderDragonFight`) —
/// 7 wide × 7 high × 5 deep, `#` = `minecraft:bedrock`.
const EXIT_PORTAL_AISLES: [[&str; 7]; 5] = [
    ["       ", "       ", "       ", "   #   ", "       ", "       ", "       "],
    ["       ", "       ", "       ", "   #   ", "       ", "       ", "       "],
    ["       ", "       ", "       ", "   #   ", "       ", "       ", "       "],
    ["  ###  ", " #   # ", "#     #", "#  #  #", "#     #", " #   # ", "  ###  "],
    ["       ", "  ###  ", " ##### ", " ##### ", " ##### ", "  ###  ", "       "],
];

const PATTERN_WIDTH: i32 = 7;
const PATTERN_HEIGHT: i32 = 7;
const PATTERN_DEPTH: i32 = 5;

/// `BlockPatternBuilder.createPattern` cell lookup — `[aisle][row][col]`
/// (`BlockPatternBuilder`).
fn pattern_cell(aisle: usize, row: usize, col: usize) -> bool {
    EXIT_PORTAL_AISLES[aisle][row].as_bytes()[col] == b'#'
}

/// `BlockPattern.translateAndRotate` (`BlockPattern`):
/// `origin + up * -down + (forwards × up) * right + forwards * forwards`.
fn translate_and_rotate(
    origin: BlockPos,
    forwards: u8,
    up: u8,
    right: i32,
    down: i32,
    forward: i32,
) -> BlockPos {
    let f = dir::step(forwards);
    let u = dir::step(up);
    let r = (f.1 * u.2 - f.2 * u.1, f.2 * u.0 - f.0 * u.2, f.0 * u.1 - f.1 * u.0);
    BlockPos::new(
        origin.x + u.0 * -down + r.0 * right + f.0 * forward,
        origin.y + u.1 * -down + r.1 * right + f.1 * forward,
        origin.z + u.2 * -down + r.2 * right + f.2 * forward,
    )
}

/// `BlockPattern.BlockPatternMatch` (`BlockPattern`) — the
/// anchored orientation of a matched pattern.
#[derive(Clone, Copy)]
pub struct PatternMatch {
    front_top_left: BlockPos,
    forwards: u8,
    up: u8,
}

impl PatternMatch {
    /// `BlockPatternMatch.getBlock(right, down, forwards)`.
    fn block_pos(self, right: i32, down: i32, forwards: i32) -> BlockPos {
        translate_and_rotate(self.front_top_left, self.forwards, self.up, right, down, forwards)
    }
}

fn is_bedrock(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    server.get_block(level, pos).block().name() == "minecraft:bedrock"
}

/// `BlockPattern.matches(origin, forwards, up)` (`BlockPattern`).
fn pattern_matches(server: &beichen_state::ServerState, level: LevelId, origin: BlockPos, forwards: u8, up: u8) -> bool {
    for x in 0..PATTERN_WIDTH {
        for y in 0..PATTERN_HEIGHT {
            for z in 0..PATTERN_DEPTH {
                if !pattern_cell(z as usize, y as usize, x as usize) {
                    continue;
                }
                let p = translate_and_rotate(origin, forwards, up, x, y, z);
                if !is_bedrock(server, level, p) {
                    return false;
                }
            }
        }
    }
    true
}

/// `BlockPattern.find(level, origin)` (`BlockPattern`): walk the
/// `dist³` cube at `origin` (`dist = max(width, height, depth)`), in
/// `BlockPos.betweenClosed` order (x fastest, then z, then y), trying every
/// valid `(forwards, up)` pair from `Direction.values()`.
fn pattern_find(server: &beichen_state::ServerState, level: LevelId, origin: BlockPos) -> Option<PatternMatch> {
    let dist = PATTERN_WIDTH.max(PATTERN_HEIGHT).max(PATTERN_DEPTH);
    for dy in 0..dist {
        for dz in 0..dist {
            for dx in 0..dist {
                let test = BlockPos::new(origin.x + dx, origin.y + dy, origin.z + dz);
                for &forwards in &dir::ALL {
                    for &up in &dir::ALL {
                        if up == forwards || up == dir::opposite(forwards) {
                            continue;
                        }
                        if pattern_matches(server, level, test, forwards, up) {
                            return Some(PatternMatch { front_top_left: test, forwards, up });
                        }
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Persisted state
// ---------------------------------------------------------------------------

/// `EnderDragonFight` (`EnderDragonFight`).
pub use beichen_state::misc_state::EndFightState;


/// `Mth.createInsecureUUID` (`UUIDUtil.uuidToIntArray` order) — `[I; a, b, c, d]`.
fn uuid_int_array(uuid: Uuid) -> Vec<i32> {
    let v = uuid.as_u128();
    let msb = (v >> 64) as u64;
    let lsb = v as u64;
    vec![(msb >> 32) as i32, msb as i32, (lsb >> 32) as i32, lsb as i32]
}

/// The arena residency gate `EndFightState::is_arena_loaded` uses, also the
/// test surface for the full-square requirement documented there.
pub fn arena_loaded(server: &beichen_state::ServerState, level: LevelId, origin: BlockPos) -> bool {
    let chunk_origin = ChunkPos::new(origin.x >> 4, origin.z >> 4);
    for x in (-ARENA_SIZE_CHUNKS + chunk_origin.x)..=(ARENA_SIZE_CHUNKS + chunk_origin.x) {
        for z in (-ARENA_SIZE_CHUNKS + chunk_origin.z)..=(ARENA_SIZE_CHUNKS + chunk_origin.z) {
            if server.level(level).world.chunk(ChunkPos::new(x, z)).is_none() {
                return false;
            }
        }
    }

    for dx in -1..=1 {
        for dz in -1..=1 {
            let pos = ChunkPos::new(chunk_origin.x + dx, chunk_origin.z + dz);
            if !server.level(level).world.entities_loaded(pos) {
                return false;
            }
        }
    }
    true
}

#[allow(dead_code)]
pub trait EndFightExt {
    fn init(&mut self, server: &mut beichen_state::ServerState, level: LevelId);
    fn tick(&mut self, server: &mut beichen_state::ServerState);
    fn scan_state(&mut self, server: &mut beichen_state::ServerState);
    fn find_or_create_dragon(&mut self, server: &mut beichen_state::ServerState);
    fn set_respawn_stage(&mut self, server: &mut beichen_state::ServerState, stage: RespawnStage);
    fn has_active_exit_portal(&self, server: &beichen_state::ServerState) -> bool;
    fn find_exit_portal(&mut self, server: &beichen_state::ServerState) -> Option<PatternMatch>;
    fn is_arena_loaded(&self, server: &beichen_state::ServerState) -> bool;
    fn update_players(&mut self, server: &beichen_state::ServerState);
    fn update_crystal_count(&mut self, server: &beichen_state::ServerState);
    fn killed_by(&mut self, server: &mut beichen_state::ServerState, dragon_uuid: Uuid);
    fn spawn_new_gateway(&mut self, server: &mut beichen_state::ServerState);
    fn place_gateway(&self, server: &mut beichen_state::ServerState, pos: BlockPos);
    fn spawn_exit_portal(&mut self, server: &mut beichen_state::ServerState, activated: bool);
    fn create_new_dragon(&mut self, server: &mut beichen_state::ServerState) -> Option<i32>;
    fn dragon_updated(&mut self, server: &beichen_state::ServerState, dragon_uuid: Uuid, dragon_eid: i32);
    fn crystal_destroyed(
        &mut self,
        server: &mut beichen_state::ServerState,
        crystal_eid: i32,
        crystal_uuid: Uuid,
        player: Option<i32>,
    );
    fn replay_crystal_destroyed(&mut self, server: &mut beichen_state::ServerState, before: &[(i32, Uuid)]);
    fn abort_respawn_sequence(&mut self, server: &mut beichen_state::ServerState);
    fn try_respawn(&mut self, server: &mut beichen_state::ServerState);
    fn respawn_dragon(&mut self, server: &mut beichen_state::ServerState, crystals: Vec<i32>);
    fn reset_spike_crystals(&mut self, server: &mut beichen_state::ServerState);
    fn stage_tick(&mut self, server: &mut beichen_state::ServerState, crystals: &[i32], time: i32);
    fn spikes(&self, server: &beichen_state::ServerState) -> Vec<mc_worldgen::feature::end::EndSpike>;
    fn dragon_eid(&self, server: &beichen_state::ServerState) -> Option<i32>;
    fn respawn_crystal_eids(&self, server: &beichen_state::ServerState) -> Vec<i32>;
    fn to_nbt(&self) -> Compound;
    fn from_nbt(tag: &Compound) -> Option<Self> where Self: Sized;
}

impl EndFightExt for EndFightState {
    /// `EnderDragonFight.init` (`EnderDragonFight`).
    fn init(&mut self, server: &mut beichen_state::ServerState, level: LevelId) {
        self.level = level;
        self.origin = BlockPos::ZERO;
        self.boss = dragon_bar(Text::translatable("entity.minecraft.ender_dragon"));
        if self.gateways.is_empty() {
            let seed = server.level(level).world.level_dat.seed;
            let mut random = RandomSource::SingleThreaded(SingleThreadedRandomSource::new(seed));
            // `Util.shuffle(newGateways, RandomSource.createThreadLocalInstance(seed))`
            // — descending Fisher-Yates (`Util.shuffle`).
            let mut gateways: Vec<i32> = (0..GATEWAY_COUNT).collect();
            let mut i = gateways.len();
            while i > 1 {
                let j = random.next_int_bound(i as i32) as usize;
                gateways.swap(i - 1, j);
                i -= 1;
            }
            self.gateways = gateways;
            self.dirty = true;
        }
    }

    /// `EnderDragonFight.tick` (`EnderDragonFight`).
    fn tick(&mut self, server: &mut beichen_state::ServerState) {
        self.boss.set_visible(server.players(), !self.dragon_killed);
        self.ticks_since_last_player_scan += 1;
        if self.ticks_since_last_player_scan >= TIME_BETWEEN_PLAYER_SCANS {
            self.update_players(server);
            self.ticks_since_last_player_scan = 0;
        }

        if self.boss.players.is_empty() {
            // `removeTicketWithRadius(TicketType.DRAGON, ChunkPos(0, 0), 9)`.
            server.level_mut(self.level).world.remove_dragon_ticket();
            return;
        }
        // `addTicketWithRadius(TicketType.DRAGON, ChunkPos(0, 0), 9)`.
        server.level_mut(self.level).world.add_dragon_ticket(ChunkPos::new(0, 0), 9);

        if !self.is_arena_loaded(server) {
            return;
        }

        if self.needs_state_scanning {
            self.scan_state(server);
            self.needs_state_scanning = false;
            self.dirty = true;
        }

        if self.respawn_stage.is_some() {
            let crystals = self.respawn_crystal_eids(server);
            if crystals.is_empty() {
                self.abort_respawn_sequence(server);
                return;
            }
            let time = self.respawn_time;
            self.respawn_time += 1;
            self.stage_tick(server, &crystals, time);
            self.dirty = true;
        }

        if !self.dragon_killed {
            let spawn = if self.dragon_uuid.is_none() {
                true
            } else {
                self.ticks_since_dragon_seen += 1;
                self.ticks_since_dragon_seen >= MAX_TICKS_BEFORE_DRAGON_RESPAWN
            };
            if spawn {
                self.find_or_create_dragon(server);
                self.ticks_since_dragon_seen = 0;
            }

            self.ticks_since_crystals_scanned += 1;
            if self.ticks_since_crystals_scanned >= TIME_BETWEEN_CRYSTAL_SCANS {
                self.update_crystal_count(server);
                self.ticks_since_crystals_scanned = 0;
            }
        }
    }

    /// `EnderDragonFight.scanState` (`EnderDragonFight`).
    fn scan_state(&mut self, server: &mut beichen_state::ServerState) {
        tracing::info!("Scanning for legacy world dragon fight...");
        let active_portal_exists = self.has_active_exit_portal(server);
        if active_portal_exists {
            tracing::info!("Found that the dragon has been killed in this world already.");
            self.has_previously_killed_dragon = true;
        } else {
            tracing::info!("Found that the dragon has not yet been killed in this world.");
            self.has_previously_killed_dragon = false;
            if self.find_exit_portal(server).is_none() {
                self.spawn_exit_portal(server, false);
            }
        }

        let dragons = dragons_in_level(server, self.level);
        if dragons.is_empty() {
            self.dragon_killed = true;
        } else {
            let dragon_eid = dragons[0];
            self.dragon_uuid = entity_uuid(server, self.level, dragon_eid);
            tracing::info!("Found that there's a dragon still alive ({})", dragon_eid);
            self.dragon_killed = false;
            if !active_portal_exists {
                tracing::info!("But we didn't have a portal, let's remove it.");
                entities::remove_entity(server, dragon_eid);
                self.dragon_uuid = None;
            }
        }

        if !self.has_previously_killed_dragon && self.dragon_killed {
            self.dragon_killed = false;
        }

        self.dirty = true;
    }

    /// `EnderDragonFight.findOrCreateDragon` (`EnderDragonFight`).
    fn find_or_create_dragon(&mut self, server: &mut beichen_state::ServerState) {
        let dragons = dragons_in_level(server, self.level);
        if dragons.is_empty() {
            tracing::debug!("Haven't seen the dragon, respawning it");
            self.create_new_dragon(server);
        } else {
            tracing::debug!("Haven't seen our dragon, but found another one to use.");
            self.dragon_uuid = entity_uuid(server, self.level, dragons[0]);
            self.dirty = true;
        }
    }

    /// `EnderDragonFight.setRespawnStage` (`EnderDragonFight`).
    fn set_respawn_stage(&mut self, server: &mut beichen_state::ServerState, stage: RespawnStage) {
        self.respawn_time = 0;
        if stage == RespawnStage::End {
            self.respawn_stage = None;
            self.dragon_killed = false;
            // `EnderDragonFight`: every player shown the dragon bar
            // (`dragonEvent.getPlayers()`) gets `SUMMONED_ENTITY` for the new dragon.
            let viewers = self.boss.players.clone();
            if let Some(dragon_eid) = self.create_new_dragon(server) {
                for pid in viewers {
                    beichen_gameplay_world::advancements::summoned_entity(server, pid, dragon_eid);
                }
            }
        } else {
            self.respawn_stage = Some(stage);
        }
        self.dirty = true;
    }

    /// `EnderDragonFight.hasActiveExitPortal` (`EnderDragonFight`).
    fn has_active_exit_portal(&self, server: &beichen_state::ServerState) -> bool {
        // The vanilla loop is absolute (`x = -8..8`, `z = -8..8`), not
        // origin-relative; `origin` is `BlockPos.ZERO` so both agree.
        for x in -ARENA_SIZE_CHUNKS..=ARENA_SIZE_CHUNKS {
            for z in -ARENA_SIZE_CHUNKS..=ARENA_SIZE_CHUNKS {
                if !end_portal_positions(server, self.level, ChunkPos::new(x, z)).is_empty() {
                    return true;
                }
            }
        }
        false
    }

    /// `EnderDragonFight.findExitPortal` (`EnderDragonFight`).
    fn find_exit_portal(&mut self, server: &beichen_state::ServerState) -> Option<PatternMatch> {
        let chunk_origin = ChunkPos::new(self.origin.x >> 4, self.origin.z >> 4);
        for x in (-ARENA_SIZE_CHUNKS + chunk_origin.x)..=(ARENA_SIZE_CHUNKS + chunk_origin.x) {
            for z in (-ARENA_SIZE_CHUNKS + chunk_origin.z)..=(ARENA_SIZE_CHUNKS + chunk_origin.z) {
                for be_pos in end_portal_positions(server, self.level, ChunkPos::new(x, z)) {
                    if let Some(m) = pattern_find(server, self.level, be_pos) {
                        let pos_in_world = m.block_pos(3, 3, 3);
                        if self.exit_portal_location.is_none() {
                            self.exit_portal_location = Some(pos_in_world);
                            self.dirty = true;
                        }
                        return Some(m);
                    }
                }
            }
        }

        let podium_location = BlockPos::new(self.origin.x, self.origin.y, self.origin.z);
        let max_y = heightmap_motion_blocking(server, self.level, podium_location.x, podium_location.z);
        for y in (server.level(self.level).spec.min_y..=max_y).rev() {
            let probe = BlockPos::new(podium_location.x, y, podium_location.z);
            if let Some(m) = pattern_find(server, self.level, probe) {
                if self.exit_portal_location.is_none() {
                    self.exit_portal_location = Some(m.block_pos(3, 3, 3));
                    self.dirty = true;
                }
                return Some(m);
            }
        }

        None
    }

    /// `EnderDragonFight.isArenaLoaded` (`EnderDragonFight`).
    ///
    /// `ChunkStatus.FULL` + `BLOCK_TICKING` map onto the port's chunk residency,
    /// and `areEntitiesLoaded` onto `World::entities_loaded`. The x-loop is
    /// literal, but the gate covers the whole `-8..=8` square rather than the
    /// single `z = 8` row vanilla's z-loop reads (
    /// `for (int z = 8 + chunkOrigin.z(); z <= 8 + chunkOrigin.z(); z++)`).
    /// Vanilla survives that row-only check because `Level.setBlock` loads the
    /// target chunk synchronously (`getChunk(x, z, ChunkStatus.FULL, true)`), so
    /// a tick that starts before the rest of the arena has arrived still writes
    /// its pillars, crystals, gateways and exit portal. The port's
    /// `Level::set_block` → `World::write_block` returns `None` for an absent
    /// chunk (`crates/beichen-world/src/state.rs:2195`) and drops the write, so
    /// the gate has to cover every chunk the fight writes into (gateways at
    /// radius 96 = chunk 6, respawn spikes inside chunk 3, the exit portal and
    /// the dragon at the origin).
    fn is_arena_loaded(&self, server: &beichen_state::ServerState) -> bool {
        arena_loaded(server, self.level, self.origin)
    }

    /// `EnderDragonFight.updatePlayers` (`EnderDragonFight`).
    fn update_players(&mut self, server: &beichen_state::ServerState) {
        let mut new_players: Vec<i32> = Vec::new();
        for (eid, player) in server.players().players.iter() {
            if player.level != self.level {
                continue;
            }
            // `EntitySelector.ENTITY_STILL_ALIVE` + `withinDistance(origin.x,
            // 128 + origin.y, origin.z, 192.0)` (`EnderDragonFight`).
            if player.dead || player.health <= 0.0 {
                continue;
            }
            let dx = player.pos.x - self.origin.x as f64;
            let dy = player.pos.y - (DRAGON_SPAWN_Y + self.origin.y) as f64;
            let dz = player.pos.z - self.origin.z as f64;
            if dx * dx + dy * dy + dz * dz > 192.0 * 192.0 {
                continue;
            }
            self.boss.add_player(server.players(), *eid);
            new_players.push(*eid);
        }

        let to_remove: Vec<i32> = self
            .boss
            .players
            .iter()
            .copied()
            .filter(|eid| !new_players.contains(eid))
            .collect();
        for eid in to_remove {
            self.boss.remove_player(server.players(), eid);
        }
    }

    /// `EnderDragonFight.updateCrystalCount` (`EnderDragonFight`).
    fn update_crystal_count(&mut self, server: &beichen_state::ServerState) {
        self.ticks_since_crystals_scanned = 0;
        self.alive_crystals = 0;
        for spike in self.spikes(server) {
            self.alive_crystals +=
                crystals_in_spike(server, self.level, &spike).len() as i32;
        }
        tracing::debug!("Found {} end crystals still alive", self.alive_crystals);
    }

    /// `EnderDragonFight.setDragonKilled` (`EnderDragonFight`).
    fn killed_by(&mut self, server: &mut beichen_state::ServerState, dragon_uuid: Uuid) {
        if self.dragon_uuid != Some(dragon_uuid) {
            tracing::debug!(%dragon_uuid, fight = ?self.dragon_uuid, "setDragonKilled ignored: not the fight's dragon");
            return;
        }
        self.boss.set_progress(server.players(), 0.0);
        self.boss.set_visible(server.players(), false);
        self.spawn_exit_portal(server, true);
        self.spawn_new_gateway(server);
        if !self.has_previously_killed_dragon {
            let y = heightmap_motion_blocking(server, self.level, self.origin.x, self.origin.z);
            let egg = block_state("minecraft:dragon_egg");
            server.set_block(
                self.level,
                BlockPos::new(self.origin.x, y, self.origin.z),
                egg,
                beichen_world::update::flags::UPDATE_ALL,
            );
        }

        self.has_previously_killed_dragon = true;
        self.dragon_killed = true;
        self.dirty = true;
    }

    /// `EnderDragonFight.spawnNewGateway()` (`EnderDragonFight`).
    fn spawn_new_gateway(&mut self, server: &mut beichen_state::ServerState) {
        if self.gateways.is_empty() {
            return;
        }
        let gateway = self.gateways.pop().expect("checked non-empty");
        let pos = gateway_pos(gateway);
        // A gateway the arena already carries keeps its block entity (its
        // `Age` beam and `exit_portal`): `place_gateway` would rewrite the
        // shape and reset both. Vanilla's `EndGatewayFeature.place` does the
        // same write, so this is the port's guard for the shared arena.
        if beichen_gameplay_world::end_gateway::is_gateway_at(&server.level_ctx(self.level), pos) {
            self.dirty = true;
            return;
        }
        self.place_gateway(server, pos);
        self.dirty = true;
    }

    /// `EnderDragonFight.spawnNewGateway(BlockPos)` (`EnderDragonFight`).
    fn place_gateway(&self, server: &mut beichen_state::ServerState, pos: BlockPos) {
        server.broadcast_level_event_at(self.level, 3000, pos, 0);
        end_structures::place_gateway_delayed(server.level_mut(self.level), pos);
    }

    /// `EnderDragonFight.spawnExitPortal` (`EnderDragonFight`).
    fn spawn_exit_portal(&mut self, server: &mut beichen_state::ServerState, activated: bool) {
        if self.exit_portal_location.is_none() {
            // `getHeightmapPos(MOTION_BLOCKING_NO_LEAVES, …).below()` — the End
            // arena has no leaves, so MOTION_BLOCKING and NO_LEAVES agree.
            let mut y = heightmap_motion_blocking(server, self.level, self.origin.x, self.origin.z) - 1;
            while is_bedrock(server, self.level, BlockPos::new(self.origin.x, y, self.origin.z))
                && y > 63
            {
                y -= 1;
            }
            let y = y.max(server.level(self.level).spec.min_y + 1);
            self.exit_portal_location = Some(BlockPos::new(self.origin.x, y, self.origin.z));
            self.dirty = true;
        }

        let pos = self.exit_portal_location.expect("just ensured");
        let li = self.level.0 as usize;
        let (_, worlds, _, effects) = server.state_split_mut();
        end_structures::place_exit_podium(&mut worlds.levels[li], effects, pos, activated);
    }

    /// `EnderDragonFight.createNewDragon` (`EnderDragonFight`).
    fn create_new_dragon(&mut self, server: &mut beichen_state::ServerState) -> Option<i32> {
        // `this.level.getChunkAt(new BlockPos(origin.x, 128 + origin.y, origin.z))`
        // — the port cannot force-load synchronously. `is_arena_loaded` checks the
        // z = 8 row and the origin's entity chunks, not this chunk, so it can still be
        // queued behind the install budget; the dragon is stored in the level's entity
        // store regardless (`spawn_entity_reserved`).
        // `EnderDragonFight.createNewDragon`'s spawn yaw is
        // `level.getRandom().nextFloat() * 360` (`EnderDragonFight`) —
        // the shared game stream is the level stand-in.
        let yaw = server.game_rng().next_f32() * 360.0;
        let eid = dragon::spawn_dragon(server, self.level, true, yaw)?;
        self.dragon_uuid = entity_uuid(server, self.level, eid);
        self.dirty = true;
        Some(eid)
    }

    /// `EnderDragonFight.updateDragon` (`EnderDragonFight`).
    fn dragon_updated(&mut self, server: &beichen_state::ServerState, dragon_uuid: Uuid, dragon_eid: i32) {
        if self.dragon_uuid != Some(dragon_uuid) {
            return;
        }
        let health = dragon_health(server, self.level, dragon_eid).unwrap_or(0.0);
        self.boss.set_progress(server.players(), health / DRAGON_MAX_HEALTH);
        self.ticks_since_dragon_seen = 0;
        if let Some(name) = dragon_custom_name(server, self.level, dragon_eid) {
            self.boss.set_name(server.players(), name);
        }
    }

    /// `EnderDragonFight.onCrystalDestroyed` (`EnderDragonFight`).
    fn crystal_destroyed(
        &mut self,
        server: &mut beichen_state::ServerState,
        crystal_eid: i32,
        crystal_uuid: Uuid,
        player: Option<i32>,
    ) {
        if self.respawn_stage.is_some() && self.respawn_crystals.contains(&crystal_uuid) {
            self.abort_respawn_sequence(server);
        } else {
            self.update_crystal_count(server);
            if let Some(dragon_eid) = self.dragon_eid(server) {
                dragon::on_crystal_destroyed(server, dragon_eid, crystal_eid, player);
            }
        }
    }

    /// The fight tick runs with the state taken out of the `Level` (see the
    /// module docs), so a crystal that the stage's own explosion destroys
    /// cannot re-enter [`EndFightState::crystal_destroyed`] the way
    /// `EndCrystal.hurtServer` → `EnderDragonFight.onCrystalDestroyed`
    /// (`EnderDragonFight`) would. Replay that callback for every
    /// crystal the explosion removed, in snapshot order — the removed entity
    /// is gone, so its UUID comes from the pre-explosion snapshot.
    fn replay_crystal_destroyed(&mut self, server: &mut beichen_state::ServerState, before: &[(i32, Uuid)]) {
        let after: Vec<i32> = crystal_snapshot(server, self.level)
            .into_iter()
            .map(|(eid, _)| eid)
            .collect();
        let destroyed: Vec<(i32, Uuid)> = before
            .iter()
            .copied()
            .filter(|(eid, _)| !after.contains(eid))
            .collect();
        for (crystal_eid, crystal_uuid) in destroyed {
            // `source` is the explosion (no player entity) — `None` lets the
            // dragon resolve the nearest player exactly like
            // `EnderDragon.onCrystalDestroyed` does (`EnderDragon`).
            self.crystal_destroyed(server, crystal_eid, crystal_uuid, None);
        }
    }

    /// `EnderDragonFight.abortRespawnSequence` (`EnderDragonFight`).
    fn abort_respawn_sequence(&mut self, server: &mut beichen_state::ServerState) {
        tracing::debug!("Aborting respawn sequence");
        self.respawn_stage = None;
        self.respawn_time = 0;
        self.reset_spike_crystals(server);
        self.spawn_exit_portal(server, true);
        self.dirty = true;
    }

    /// `EnderDragonFight.tryRespawn` (`EnderDragonFight`).
    fn try_respawn(&mut self, server: &mut beichen_state::ServerState) {
        if !self.dragon_killed || self.respawn_stage.is_some() {
            return;
        }

        if self.exit_portal_location.is_none() {
            if self.find_exit_portal(server).is_none() {
                tracing::debug!("Couldn't find a portal, so we made one.");
                self.spawn_exit_portal(server, true);
            } else {
                tracing::debug!("Found the exit portal & saved its location for next time.");
            }
        }
        let Some(location) = self.exit_portal_location else {
            return;
        };

        let center = BlockPos::new(location.x, location.y + 1, location.z);
        let mut crystals: Vec<i32> = Vec::new();
        for direction in PLANE_HORIZONTAL {
            let (sx, _, sz) = dir::step(direction);
            let target = BlockPos::new(center.x + 3 * sx, center.y, center.z + 3 * sz);
            // `new AABB(Vec3i)` — the 1x1x1 cell at the target block.
            let found = crystals_in_box(
                server,
                self.level,
                Vec3::new(target.x as f64, target.y as f64, target.z as f64),
                Vec3::new(target.x as f64 + 1.0, target.y as f64 + 1.0, target.z as f64 + 1.0),
            );
            if found.is_empty() {
                return;
            }
            crystals.extend(found);
        }

        tracing::debug!("Found all crystals, respawning dragon.");
        self.respawn_dragon(server, crystals);
    }

    /// `EnderDragonFight.respawnDragon` (`EnderDragonFight`).
    fn respawn_dragon(&mut self, server: &mut beichen_state::ServerState, crystals: Vec<i32>) {
        if !self.dragon_killed || self.respawn_stage.is_some() {
            return;
        }

        let end_stone = block_state("minecraft:end_stone");
        loop {
            let Some(m) = self.find_exit_portal(server) else { break };
            for x in 0..PATTERN_WIDTH {
                for y in 0..PATTERN_HEIGHT {
                    for z in 0..PATTERN_DEPTH {
                        let pos = m.block_pos(x, y, z);
                        let name = server.get_block(self.level, pos).block().name();
                        if name == "minecraft:bedrock" || name == "minecraft:end_portal" {
                            server.set_block(
                                self.level,
                                pos,
                                end_stone,
                                beichen_world::update::flags::UPDATE_ALL,
                            );
                        }
                    }
                }
            }
        }

        self.respawn_stage = Some(RespawnStage::Start);
        self.respawn_time = 0;
        self.spawn_exit_portal(server, false);
        self.respawn_crystals = crystals
            .iter()
            .filter_map(|eid| entity_uuid(server, self.level, *eid))
            .collect();
        self.dirty = true;
    }

    /// `EnderDragonFight.resetSpikeCrystals` (`EnderDragonFight`; clears `setPermanentlyInvulnerable`).
    fn reset_spike_crystals(&mut self, server: &mut beichen_state::ServerState) {
        for spike in self.spikes(server) {
            for eid in crystals_in_spike(server, self.level, &spike) {
                if let Some(e) = server.level_mut(self.level).entities.get_mut(eid) {
                    e.permanently_invulnerable = false;
                }
                crystal::set_beam_target(server, eid, None);
            }
        }
    }

    /// `DragonRespawnStage.tick` (`DragonRespawnStage`).
    fn stage_tick(&mut self, server: &mut beichen_state::ServerState, crystals: &[i32], time: i32) {
        match self.respawn_stage {
            Some(RespawnStage::Start) => {
                let beam = BlockPos::new(0, DRAGON_SPAWN_Y, 0);
                for eid in crystals {
                    crystal::set_beam_target(server, *eid, Some(beam));
                }
                self.set_respawn_stage(server, RespawnStage::PreparingToSummonPillars);
            }
            Some(RespawnStage::PreparingToSummonPillars) => {
                if time < 100 {
                    if time == 0 || time == 50 || time == 51 || time == 52 || time >= 95 {
                        server.broadcast_level_event_at(
                            self.level,
                            3001,
                            BlockPos::new(0, DRAGON_SPAWN_Y, 0),
                            0,
                        );
                    }
                } else {
                    self.set_respawn_stage(server, RespawnStage::SummoningPillars);
                }
            }
            Some(RespawnStage::SummoningPillars) => {
                let start_of_beam = time % 40 == 0;
                let end_of_beam = time % 40 == 39;
                if !(start_of_beam || end_of_beam) {
                    return;
                }
                let spikes = self.spikes(server);
                let index = (time / 40).max(0) as usize;
                if index < spikes.len() {
                    let spike = spikes[index].clone();
                    if start_of_beam {
                        let beam = BlockPos::new(spike.center_x, spike.height + 1, spike.center_z);
                        for eid in crystals {
                            crystal::set_beam_target(server, *eid, Some(beam));
                        }
                    } else {
                        // `for (BlockPos pos : BlockPos.betweenClosed(cx-10,
                        // height-10, cz-10 .. cx+10, height+10, cz+10))
                        // level.removeBlock(pos, false)`
                        let air = BlockState::AIR;
                        for dy in -10..=10 {
                            for dz in -10..=10 {
                                for dx in -10..=10 {
                                    let pos = BlockPos::new(
                                        spike.center_x + dx,
                                        spike.height + dy,
                                        spike.center_z + dz,
                                    );
                                    server.set_block(
                                        self.level,
                                        pos,
                                        air,
                                        beichen_world::update::flags::UPDATE_ALL,
                                    );
                                }
                            }
                        }
                        // `level.explode(null, cx + 0.5F, height, cz + 0.5F,
                        // 5.0F, ExplosionInteraction.BLOCK)`.
                        let before = crystal_snapshot(server, self.level);
                        explode_respawn_spike(server, self.level, &spike);
                        self.replay_crystal_destroyed(server, &before);
                        // `Feature.END_SPIKE.place(EndSpikeConfiguration(true,
                        // [spike], (0, 128, 0)), level, …, (cx, 45, cz))`.
                        let seed = server.level(self.level).world.level_dat.seed;
                        if let Some(center) = end_structures::place_end_spike_live(
                            server.level_mut(self.level),
                            seed,
                            &spike,
                            true,
                        ) {
                            end_structures::spawn_spike_crystal(server, self.level, center, true);
                        }
                    }
                } else if start_of_beam {
                    self.set_respawn_stage(server, RespawnStage::SummoningDragon);
                }
            }
            Some(RespawnStage::SummoningDragon) => {
                if time >= 100 {
                    self.set_respawn_stage(server, RespawnStage::End);
                    self.reset_spike_crystals(server);
                    // Vanilla reads `crystal.getX()/getY()/getZ()` off the
                    // entity object each iteration — a crystal removed by an
                    // earlier explosion in this same loop keeps its last
                    // position, so snapshot the positions up front.
                    let positions: Vec<(i32, Vec3)> = crystals
                        .iter()
                        .filter_map(|eid| {
                            server
                                .level(self.level)
                                .entities
                                .get(*eid)
                                .map(|e| (*eid, e.feet_pos()))
                        })
                        .collect();
                    for (eid, center) in positions {
                        crystal::set_beam_target(server, eid, None);
                        // `level.explode(crystal, x, y, z, 6.0F, NONE)` — the
                        // crystal is the explosion's source entity.
                        let before = crystal_snapshot(server, self.level);
                        entities::explode_at_owned(
                            server,
                            self.level,
                            center,
                            6.0,
                            "minecraft:explosion",
                            mc_rules::explosion::BlockInteraction::Keep,
                            Some(eid),
                            Some(eid),
                            false,
                        );
                        self.replay_crystal_destroyed(server, &before);
                        entities::remove_entity(server, eid);
                    }
                } else if time >= 80 {
                    server.broadcast_level_event_at(
                        self.level,
                        3001,
                        BlockPos::new(0, DRAGON_SPAWN_Y, 0),
                        0,
                    );
                } else if time == 0 {
                    let beam = BlockPos::new(0, DRAGON_SPAWN_Y, 0);
                    for eid in crystals {
                        crystal::set_beam_target(server, *eid, Some(beam));
                    }
                } else if time < 5 {
                    server.broadcast_level_event_at(
                        self.level,
                        3001,
                        BlockPos::new(0, DRAGON_SPAWN_Y, 0),
                        0,
                    );
                }
            }
            Some(RespawnStage::End) | None => {}
        }
    }

    /// `EnderDragonFight.getSpikesForLevel` → `EndSpikeFeature.getSpikesForLevel`
    /// (`EndSpikeFeature`), keyed by the level seed.
    fn spikes(&self, server: &beichen_state::ServerState) -> Vec<mc_worldgen::feature::end::EndSpike> {
        mc_worldgen::feature::end::get_spikes_for_level(server.level(self.level).world.level_dat.seed)
    }

    /// `this.level.getEntity(this.dragonUUID) instanceof EnderDragon`.
    fn dragon_eid(&self, server: &beichen_state::ServerState) -> Option<i32> {
        let uuid = self.dragon_uuid?;
        server
            .level(self.level)
            .entities
            .iter()
            .find(|e| e.uuid == uuid && matches!(e.data, EntData::Dragon(_)) && !e.removed)
            .map(|e| e.eid)
    }

    /// `this.respawnCrystals.stream().map(e -> e.getEntity(level, EndCrystal.class))
    /// .filter(Objects::nonNull).toList()`.
    fn respawn_crystal_eids(&self, server: &beichen_state::ServerState) -> Vec<i32> {
        self.respawn_crystals
            .iter()
            .filter_map(|uuid| {
                server
                    .level(self.level)
                    .entities
                    .iter()
                    .find(|e| e.uuid == *uuid && matches!(e.data, EntData::Crystal(_)) && !e.removed)
                    .map(|e| e.eid)
            })
            .collect()
    }

    /// `EnderDragonFight.CODEC` encode half (`EnderDragonFight`).
    fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.put_bool("needs_state_scanning", self.needs_state_scanning);
        tag.put_bool("dragon_killed", self.dragon_killed);
        tag.put_bool("previously_killed", self.has_previously_killed_dragon);
        if let Some(stage) = self.respawn_stage {
            tag.put_str("respawn_stage", stage.serialized_name());
        }
        tag.put_int("respawn_time", self.respawn_time);
        if let Some(uuid) = self.dragon_uuid {
            tag.put_int_array("dragon_uuid", uuid_int_array(uuid));
        }
        if let Some(pos) = self.exit_portal_location {
            tag.put_int_array("exit_portal_location", vec![pos.x, pos.y, pos.z]);
        }
        tag.put_list(
            "gateways",
            List::from_vec(self.gateways.iter().map(|g| Tag::Int(*g)).collect()),
        );
        // `Codec.list(EntityReference.codec()).optionalFieldOf("respawn_crystals",
        // [])` — an EMPTY list is the default, so vanilla omits the key. Writing
        // `respawn_crystals: []` made every world differ from vanilla's save for
        // no reason (the same shape `raids.dat` had before 08b2b1eb).
        if !self.respawn_crystals.is_empty() {
            tag.put_list(
                "respawn_crystals",
                List::from_vec(
                    self.respawn_crystals
                        .iter()
                        .map(|u| Tag::IntArray(uuid_int_array(*u)))
                        .collect(),
                ),
            );
        }
        tag
    }

    /// `EnderDragonFight.CODEC` decode half. `None` = the compound does not
    /// parse, which vanilla turns into `createDefault()` (`SavedDataStorage
    /// .readSavedData` → `resultOrPartial` → null → `computeIfAbsent`).
    fn from_nbt(tag: &Compound) -> Option<Self> {
        let mut state = EndFightState::default();
        if let Some(v) = strict_bool(tag, "needs_state_scanning")? {
            state.needs_state_scanning = v;
        }
        if let Some(v) = strict_bool(tag, "dragon_killed")? {
            state.dragon_killed = v;
        }
        if let Some(v) = strict_bool(tag, "previously_killed")? {
            state.has_previously_killed_dragon = v;
        }
        match tag.get("respawn_stage") {
            None => {}
            Some(Tag::String(s)) => state.respawn_stage = Some(RespawnStage::parse(s)?),
            Some(_) => return None,
        }
        if let Some(v) = strict_int(tag, "respawn_time")? {
            state.respawn_time = v;
        }
        // `UUIDUtil.CODEC.lenientOptionalFieldOf` / `BlockPos.CODEC
        // .lenientOptionalFieldOf` — a present-but-invalid value is ignored.
        state.dragon_uuid = beichen_player::entity::nbt::read_uuid(tag.get("dragon_uuid"));
        state.exit_portal_location = tag.get("exit_portal_location").and_then(read_block_pos);
        // `Codec.list(Codec.INT).lenientOptionalFieldOf("gateways", [])`.
        if let Some(Tag::List(list)) = tag.get("gateways") {
            let mut gateways = Vec::with_capacity(list.len());
            for v in list.iter() {
                match v {
                    Tag::Byte(b) => gateways.push(*b as i32),
                    Tag::Short(s) => gateways.push(*s as i32),
                    Tag::Int(i) => gateways.push(*i),
                    _ => {
                        gateways.clear();
                        break;
                    }
                }
            }
            state.gateways = gateways;
        }
        // `Codec.list(EntityReference.codec()).optionalFieldOf("respawn_crystals", [])`.
        if let Some(v) = tag.get("respawn_crystals") {
            let Tag::List(list) = v else { return None };
            let mut crystals = Vec::with_capacity(list.len());
            for e in list.iter() {
                crystals.push(beichen_player::entity::nbt::read_uuid(Some(e))?);
            }
            state.respawn_crystals = crystals;
        }
        Some(state)
    }
}

/// The `SUMMONING_PILLARS` spike explosion:
/// `level.explode(null, cx + 0.5F, height, cz + 0.5F, 5.0F,
/// Level.ExplosionInteraction.BLOCK)`
/// (`DragonRespawnStage`).
/// `BLOCK` maps to `getDestroyType(GameRules.BLOCK_EXPLOSION_DROP_DECAY)`
/// (`ServerLevel`; default `true` at
/// `GameRules`). The stage clears
/// the 21³ box around `spike.height` immediately before this call
/// (`DragonRespawnStage`), so the live blast only meets air — the
/// rule still decides the mask for any block it does reach (and the call keeps
/// vanilla's interaction).
pub fn explode_respawn_spike(
    server: &mut beichen_state::ServerState,
    level: LevelId,
    spike: &mc_worldgen::feature::end::EndSpike,
) {
    let drop_decay = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
    );
    let interaction = mc_rules::explosion::block_interaction(
        mc_rules::explosion::ExplosionInteraction::Block,
        drop_decay,
    );
    entities::explode_at(
        server,
        level,
        Vec3::new(
            spike.center_x as f64 + 0.5,
            spike.height as f64,
            spike.center_z as f64 + 0.5,
        ),
        5.0,
        "minecraft:explosion",
        interaction,
    );
}

/// `Codec.BOOL.fieldOf(name).orElse(default)` — absent → `Ok(None)`,
/// present-non-numeric → decode error.
fn strict_bool(tag: &Compound, key: &str) -> Option<Option<bool>> {
    match tag.get(key) {
        None => Some(None),
        Some(Tag::Byte(b)) => Some(Some(*b != 0)),
        Some(Tag::Int(i)) => Some(Some(*i != 0)),
        Some(Tag::Short(s)) => Some(Some(*s != 0)),
        Some(_) => None,
    }
}

/// `Codec.INT.fieldOf(name).orElse(default)`.
fn strict_int(tag: &Compound, key: &str) -> Option<Option<i32>> {
    match tag.get(key) {
        None => Some(None),
        Some(Tag::Byte(b)) => Some(Some(*b as i32)),
        Some(Tag::Short(s)) => Some(Some(*s as i32)),
        Some(Tag::Int(i)) => Some(Some(*i)),
        Some(_) => None,
    }
}

/// `BlockPos.CODEC` = `Codec.INT_STREAM` of 3 (`NbtOps` int array).
fn read_block_pos(tag: &Tag) -> Option<BlockPos> {
    match tag {
        Tag::IntArray(v) if v.len() == 3 => Some(BlockPos::new(v[0], v[1], v[2])),
        Tag::List(list) if list.len() == 3 => Some(BlockPos::new(
            list.get(0)?.as_f64()? as i32,
            list.get(1)?.as_f64()? as i32,
            list.get(2)?.as_f64()? as i32,
        )),
        _ => None,
    }
}

fn block_state(name: &str) -> BlockState {
    mc_data::block::Block::from_name(name)
        .unwrap_or_else(|| panic!("block {name} registered"))
        .default_state()
}

/// `Level.getHeightmapPos(Heightmap.Types.MOTION_BLOCKING, pos).getY()` —
/// `Level.getHeight` returns the heightmap's first-available row, or
/// `getMinY()` when the chunk is not loaded (`Level`).
fn heightmap_motion_blocking(server: &beichen_state::ServerState, level: LevelId, x: i32, z: i32) -> i32 {
    match server.level(level).world.chunk(ChunkPos::new(x >> 4, z >> 4)) {
        Some(lc) => lc
            .chunk
            .motion_blocking_first_available((x & 15) as usize, (z & 15) as usize),
        None => server.level(level).spec.min_y,
    }
}

/// `Mth.floor(GATEWAY_DISTANCE * cos/sin(2.0 * (-π + 0.15707963267948966 *
/// gateway)))` at `y = 75` (`EnderDragonFight`).
fn gateway_pos(gateway: i32) -> BlockPos {
    let angle = 2.0 * (-std::f64::consts::PI + GATEWAY_ANGLE_STEP * gateway as f64);
    let x = (GATEWAY_DISTANCE * angle.cos()).floor() as i32;
    let z = (GATEWAY_DISTANCE * angle.sin()).floor() as i32;
    BlockPos::new(x, 75, z)
}

fn is_end_portal(state_id: u16) -> bool {
    BlockState::from_id(state_id).is_some_and(|s| s.block().name() == "minecraft:end_portal")
}

/// Every `minecraft:end_portal` block position in a resident chunk — the port
/// stand-in for `chunk.getBlockEntities()` + `TheEndPortalBlockEntity`
/// (`EnderDragonFight`). The palette gate keeps the scan
/// off chunks that cannot contain a portal.
fn end_portal_positions(server: &beichen_state::ServerState, level: LevelId, pos: ChunkPos) -> Vec<BlockPos> {
    let Some(lc) = server.level(level).world.chunk(pos) else {
        return Vec::new();
    };
    let chunk = &lc.chunk;
    let mut out = Vec::new();
    for (si, section) in chunk.sections.iter().enumerate() {
        let Some(section) = section else { continue };
        if !section.states.maybe_has(is_end_portal) {
            continue;
        }
        let base_y = (chunk.range.min_section() + si as i32) * 16;
        for y in 0..16usize {
            for z in 0..16usize {
                for x in 0..16usize {
                    if is_end_portal(section.states.get(x, y, z)) {
                        out.push(BlockPos::new(
                            pos.x * 16 + x as i32,
                            base_y + y as i32,
                            pos.z * 16 + z as i32,
                        ));
                    }
                }
            }
        }
    }
    out
}

/// `EndSpike.getTopBoundingBox()` (`EndSpikeFeature`) — the
/// static `DimensionType.MIN_Y/MAX_Y` bounds, i.e. the full column over
/// `center ± radius`.
fn crystal_in_spike_bbox(center: Vec3, spike: &mc_worldgen::feature::end::EndSpike) -> bool {
    // `EndCrystal` is 2x2x2 (`EntityType.END_CRYSTAL`), so its box is the
    // physics center ± 1 on every axis; `AABB.intersects` uses strict bounds.
    let (min_x, max_x) = (center.x - 1.0, center.x + 1.0);
    let (min_z, max_z) = (center.z - 1.0, center.z + 1.0);
    let r = spike.radius as f64;
    min_x < spike.center_x as f64 + r
        && max_x > spike.center_x as f64 - r
        && min_z < spike.center_z as f64 + r
        && max_z > spike.center_z as f64 - r
}

/// Every live `EndCrystal` in the level as `(eid, uuid)` — the snapshot the
/// explosion replay diffs against.
fn crystal_snapshot(server: &beichen_state::ServerState, level: LevelId) -> Vec<(i32, Uuid)> {
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Crystal(_)) && !e.removed)
        .map(|e| (e.eid, e.uuid))
        .collect()
}

/// `level.getEntitiesOfClass(EndCrystal.class, spike.getTopBoundingBox())`.
fn crystals_in_spike(
    server: &beichen_state::ServerState,
    level: LevelId,
    spike: &mc_worldgen::feature::end::EndSpike,
) -> Vec<i32> {
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Crystal(_)) && !e.removed)
        .filter(|e| crystal_in_spike_bbox(e.pos, spike))
        .map(|e| e.eid)
        .collect()
}

/// `level.getEntitiesOfClass(EndCrystal.class, aabb)` for an axis-aligned box.
fn crystals_in_box(server: &beichen_state::ServerState, level: LevelId, min: Vec3, max: Vec3) -> Vec<i32> {
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Crystal(_)) && !e.removed)
        .filter(|e| {
            let (bx0, bx1) = (e.pos.x - 1.0, e.pos.x + 1.0);
            let (by0, by1) = (e.pos.y - 1.0, e.pos.y + 1.0);
            let (bz0, bz1) = (e.pos.z - 1.0, e.pos.z + 1.0);
            bx0 < max.x && bx1 > min.x && by0 < max.y && by1 > min.y && bz0 < max.z && bz1 > min.z
        })
        .map(|e| e.eid)
        .collect()
}

/// `ServerLevel.getDragons()` — `getEntities(ENDER_DRAGON, LivingEntity::isAlive)`
/// (`ServerLevel`).
fn dragons_in_level(server: &beichen_state::ServerState, level: LevelId) -> Vec<i32> {
    server
        .level(level)
        .entities
        .iter()
        .filter(|e| dragon_alive(e))
        .map(|e| e.eid)
        .collect()
}

/// `LivingEntity.isAlive()` for the port's dragon payload.
fn dragon_alive(e: &NonPlayerEntity) -> bool {
    match &e.data {
        EntData::Dragon(d) => !e.removed && d.health > 0.0,
        _ => false,
    }
}

fn dragon_health(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<f32> {
    match &server.level(level).entities.get(eid)?.data {
        EntData::Dragon(d) => Some(d.health),
        _ => None,
    }
}

fn dragon_custom_name(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<Text> {
    server.level(level).entities.get(eid)?.custom_name.as_deref().cloned()
}

fn entity_uuid(server: &beichen_state::ServerState, level: LevelId, eid: i32) -> Option<Uuid> {
    server.level(level).entities.get(eid).map(|e| e.uuid)
}

/// The level an entity lives in (`Server::entity_level` is tracker-based; the
/// fight only ever needs stored entities, so resolve through the stores).
fn level_of_entity(server: &beichen_state::ServerState, eid: i32) -> Option<LevelId> {
    (0..server.worlds().levels.len())
        .map(|i| LevelId(i as u8))
        .find(|&l| server.level(l).entities.get(eid).is_some())
}

fn take(server: &mut beichen_state::ServerState, level: LevelId) -> Option<EndFightState> {
    server.level_mut(level).dragon_fight.take()
}

fn put(server: &mut beichen_state::ServerState, level: LevelId, fight: EndFightState) {
    server.level_mut(level).dragon_fight = Some(fight);
}

// ---------------------------------------------------------------------------
// Frozen entry points
// ---------------------------------------------------------------------------

/// `ServerLevel` constructor's `computeIfAbsent(EnderDragonFight.TYPE)` +
/// `fight.init(level, seed, BlockPos.ZERO)` (`ServerLevel`).
/// Called once per level that has `has_ender_dragon_fight`; no-op afterwards.
pub fn init_level(server: &mut beichen_state::ServerState, level: LevelId) {
    if !server.level(level).spec.has_ender_dragon_fight {
        return;
    }
    if server.level(level).dragon_fight.is_some() {
        return;
    }
    load(server, level);
    if let Some(mut fight) = take(server, level) {
        fight.init(server, level);
        put(server, level, fight);
    }
}

/// Called from `Server::tick` (see `build_systems`) for every tick; lazily
/// loads the level's fight data on first use.
pub fn tick_fight(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        beichen_state::tick_phase::set_work(beichen_state::tick_phase::work::FIGHT_TICK, i as u64);
        let level = LevelId(i as u8);
        if !server.level(level).spec.has_ender_dragon_fight {
            continue;
        }
        // `ServerLevel.tick`: `dragonFight.tick()` sits inside the
        // `emptyTime < 300` gate (`ServerLevel`).
        if !server.level(level).entities_tick() {
            continue;
        }
        if server.level(level).dragon_fight.is_none() {
            init_level(server, level);
        }
        let Some(mut fight) = take(server, level) else { continue };
        fight.tick(server);
        put(server, level, fight);
    }
    beichen_state::tick_phase::clear_work();
}

/// `EnderDragon.aiStep` → `dragonFight.updateDragon` (`EnderDragon`).
pub fn update_dragon(server: &mut beichen_state::ServerState, dragon_eid: i32) {
    let Some(level) = level_of_entity(server, dragon_eid) else { return };
    let Some(uuid) = entity_uuid(server, level, dragon_eid) else { return };
    let Some(mut fight) = take(server, level) else { return };
    fight.dragon_updated(server, uuid, dragon_eid);
    put(server, level, fight);
}

/// `EnderDragon.tickDeath` / `kill` → `EnderDragonFight.setDragonKilled`
/// (`EnderDragonFight`).
pub fn set_dragon_killed(server: &mut beichen_state::ServerState, dragon_eid: i32) {
    let Some(level) = level_of_entity(server, dragon_eid) else { return };
    let Some(uuid) = entity_uuid(server, level, dragon_eid) else { return };
    let Some(mut fight) = take(server, level) else { return };
    fight.killed_by(server, uuid);
    put(server, level, fight);
}

/// `EndCrystal.onDestroyedBy` → `EnderDragonFight.onCrystalDestroyed`
/// (`EnderDragonFight`).
pub fn on_crystal_destroyed(server: &mut beichen_state::ServerState, crystal_eid: i32, player: Option<i32>) {
    let Some(level) = level_of_entity(server, crystal_eid) else { return };
    let Some(uuid) = entity_uuid(server, level, crystal_eid) else { return };
    let Some(mut fight) = take(server, level) else { return };
    fight.crystal_destroyed(server, crystal_eid, uuid, player);
    put(server, level, fight);
}

/// `EnderDragonFight.aliveCrystals()` (`EnderDragonFight`).
pub fn alive_crystals(server: &beichen_state::ServerState, level: LevelId) -> i32 {
    server
        .level(level)
        .dragon_fight
        .as_ref()
        .map(|f| f.alive_crystals)
        .unwrap_or(0)
}

/// `EnderDragonFight.hasPreviouslyKilledDragon()` (`EnderDragonFight`).
/// `false` while the level's fight data has not been loaded yet (the
/// fresh-world default the lazy loader starts from).
pub fn has_previously_killed(server: &beichen_state::ServerState, level: LevelId) -> bool {
    server
        .level(level)
        .dragon_fight
        .as_ref()
        .map(|f| f.has_previously_killed_dragon)
        .unwrap_or(false)
}

/// `EnderDragonFight.dragonUUID()` — `None` before the fight loads or when it
/// tracks no dragon.
pub fn dragon_uuid(server: &beichen_state::ServerState, level: LevelId) -> Option<Uuid> {
    server.level(level).dragon_fight.as_ref().and_then(|f| f.dragon_uuid)
}

/// `EnderDragonFight.tryRespawn()` (`EnderDragonFight`).
pub fn try_respawn(server: &mut beichen_state::ServerState, level: LevelId) {
    let Some(mut fight) = take(server, level) else { return };
    fight.try_respawn(server);
    put(server, level, fight);
}

/// Write the fight `.dat` when dirty (`EnderDragonFight.TYPE` codec shape).
pub fn save(server: &mut beichen_state::ServerState, level: LevelId) {
    let path = server.level(level).data_dir.join(FIGHT_FILE);
    let Some(fight) = server.level_mut(level).dragon_fight.as_mut() else { return };
    if !fight.dirty {
        return;
    }

    // `SavedDataStorage.save`: `{data: <codec value>, DataVersion}`.
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(fight.to_nbt()));
    root.put_int("DataVersion", mc_world::DATA_VERSION);
    fight.dirty = false;

    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!("ender_dragon_fight: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "ender_dragon_fight");
}

/// Read the fight `.dat` into `Level.dragon_fight`.
///
/// A missing/unparseable file yields `createDefault()` and — like
/// `SavedDataStorage.computeIfAbsent` → `set` → `SavedData.setDirty` — that
/// fresh state is marked dirty so the next save writes it out.
pub fn load(server: &mut beichen_state::ServerState, level: LevelId) {
    let path = server.level(level).data_dir.join(FIGHT_FILE);
    let mut fresh = false;
    let mut state = std::fs::read(&path)
        .ok()
        .and_then(|bytes| {
            let (_name, root) = mc_nbt::read_gzip_named(&bytes).ok()?;
            let data = root.get_compound("data")?;
            EndFightState::from_nbt(data)
        })
        .unwrap_or_else(|| {
            tracing::debug!("ender_dragon_fight: no usable data file, starting fresh");
            fresh = true;
            EndFightState::default()
        });
    if fresh {
        state.dirty = true;
    }
    server.level_mut(level).dragon_fight = Some(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `UUIDUtil.uuidToIntArray` order — a fixed UUID maps to the Java int
    /// array and `read_uuid` (the `UUIDUtil.CODEC` reader) round-trips it.
    #[test]
    fn uuid_int_array_matches_java_order() {
        let uuid = Uuid::from_u128(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        assert_eq!(
            uuid_int_array(uuid),
            vec![0x1234_5678, 0x9abc_def0u32 as i32, 0x1122_3344, 0x5566_7788]
        );
        assert_eq!(
            beichen_player::entity::nbt::read_uuid(Some(&Tag::IntArray(uuid_int_array(uuid)))),
            Some(uuid)
        );
    }

    /// `EnderDragonFight.CODEC` encode → decode keeps every persisted key.
    #[test]
    fn state_nbt_round_trip() {
        let mut state = EndFightState::default();
        state.needs_state_scanning = false;
        state.dragon_killed = true;
        state.has_previously_killed_dragon = true;
        state.respawn_stage = Some(RespawnStage::SummoningPillars);
        state.respawn_time = 77;
        state.dragon_uuid = Some(Uuid::from_u128(0xabcd_ef01));
        state.exit_portal_location = Some(BlockPos::new(0, 65, 0));
        state.gateways = vec![3, 1, 4, 19, 0];
        state.respawn_crystals = vec![Uuid::from_u128(1), Uuid::from_u128(2)];

        let tag = state.to_nbt();
        let back = EndFightState::from_nbt(&tag).expect("round-trip parses");
        assert!(!back.needs_state_scanning);
        assert!(back.dragon_killed);
        assert!(back.has_previously_killed_dragon);
        assert_eq!(back.respawn_stage, Some(RespawnStage::SummoningPillars));
        assert_eq!(back.respawn_time, 77);
        assert_eq!(back.dragon_uuid, state.dragon_uuid);
        assert_eq!(back.exit_portal_location, state.exit_portal_location);
        assert_eq!(back.gateways, state.gateways);
        assert_eq!(back.respawn_crystals, state.respawn_crystals);
        // Re-encoding is byte-stable.
        assert_eq!(
            Tag::Compound(back.to_nbt()).to_snbt(),
            Tag::Compound(tag).to_snbt()
        );
    }

    /// The staged oracle file's shape
    /// (`run/worlds/oracle-copy/dimensions/minecraft/the_end/data/minecraft/
    /// ender_dragon_fight.dat`, byte-decoded: `09` TAG_List of `03` TAG_Int ×20
    /// for `gateways`, `01` TAG_Byte for the flags, `03` TAG_Int for
    /// `respawn_time`), so every other key is absent and takes its codec
    /// default.
    #[test]
    fn parses_the_staged_oracle_shape() {
        let data = mc_nbt::snbt::parse_compound(
            "{gateways:[5,16,6,17,15,0,7,13,14,4,9,12,10,3,8,1,2,11,18,19],\
             dragon_killed:0b,respawn_time:0,needs_state_scanning:1b,previously_killed:0b}",
        )
        .expect("snbt parses");
        let state = EndFightState::from_nbt(&data).expect("staged shape parses");
        assert!(state.needs_state_scanning);
        assert!(!state.dragon_killed);
        assert!(!state.has_previously_killed_dragon);
        assert_eq!(state.respawn_time, 0);
        assert_eq!(state.gateways.len(), 20);
        assert_eq!(state.gateways[0], 5);
        assert_eq!(state.gateways[19], 19);
        assert!(state.respawn_stage.is_none());
        assert!(state.dragon_uuid.is_none());
        assert!(state.exit_portal_location.is_none());
        assert!(state.respawn_crystals.is_empty());
    }

    /// A present-but-invalid strict field rejects the whole file (vanilla
    /// `resultOrPartial` → `createDefault()`); the lenient fields do not.
    #[test]
    fn strict_fields_reject_a_corrupt_file() {
        let bad = mc_nbt::snbt::parse_compound("{dragon_killed:\"nope\"}").unwrap();
        assert!(EndFightState::from_nbt(&bad).is_none());
        let bad_stage = mc_nbt::snbt::parse_compound("{respawn_stage:\"wat\"}").unwrap();
        assert!(EndFightState::from_nbt(&bad_stage).is_none());
        // `dragon_uuid` is `lenientOptionalFieldOf` — junk is ignored.
        let lenient = mc_nbt::snbt::parse_compound("{dragon_uuid:\"junk\"}").unwrap();
        let state = EndFightState::from_nbt(&lenient).expect("lenient junk ignored");
        assert!(state.dragon_uuid.is_none());
    }

    /// `BlockPattern.translateAndRotate` (`BlockPattern`) for the
    /// axis-aligned orientation: `right = forwards × up`.
    #[test]
    fn pattern_translate_and_rotate_north_up() {
        let origin = BlockPos::new(10, 60, 10);
        assert_eq!(translate_and_rotate(origin, dir::NORTH, dir::UP, 0, 0, 0), origin);
        // right = NORTH × UP = EAST → +x; down walks along -up.
        assert_eq!(
            translate_and_rotate(origin, dir::NORTH, dir::UP, 3, 3, 0),
            BlockPos::new(13, 57, 10)
        );
        // forwards = NORTH → -z.
        assert_eq!(
            translate_and_rotate(origin, dir::NORTH, dir::UP, 0, 0, 4),
            BlockPos::new(10, 60, 6)
        );
    }

    /// `EnderDragonFight.exitPortalPattern` transcription: 7 wide × 7 high ×
    /// 5 deep, 41 `#` cells; the three pillar aisles carry exactly the centre
    /// column cell (`EnderDragonFight`).
    #[test]
    fn exit_portal_pattern_geometry() {
        let mut total = 0;
        for aisle in 0..PATTERN_DEPTH as usize {
            for row in 0..PATTERN_HEIGHT as usize {
                for col in 0..PATTERN_WIDTH as usize {
                    if pattern_cell(aisle, row, col) {
                        total += 1;
                    }
                }
            }
        }
        assert_eq!(total, 41);
        for aisle in 0..3 {
            for row in 0..PATTERN_HEIGHT as usize {
                for col in 0..PATTERN_WIDTH as usize {
                    assert_eq!(pattern_cell(aisle, row, col), row == 3 && col == 3);
                }
            }
        }
    }

    /// `EnderDragonFight.spawnNewGateway` positions for gateways 0/5/10/19 —
    /// `Mth.floor` truncates toward negative infinity, so the tiny negative
    /// sine at `-π` lands on `-1`, not `0` (`EnderDragonFight`).
    #[test]
    fn gateway_positions() {
        assert_eq!(gateway_pos(0), BlockPos::new(96, 75, 0));
        assert_eq!(gateway_pos(5), BlockPos::new(-1, 75, 96));
        assert_eq!(gateway_pos(10), BlockPos::new(-96, 75, -1));
        assert_eq!(gateway_pos(19), BlockPos::new(91, 75, -30));
    }

    /// `DragonRespawnStage.CODEC` round-trips every name and rejects junk.
    #[test]
    fn respawn_stage_names() {
        for stage in [
            RespawnStage::Start,
            RespawnStage::PreparingToSummonPillars,
            RespawnStage::SummoningPillars,
            RespawnStage::SummoningDragon,
            RespawnStage::End,
        ] {
            assert_eq!(RespawnStage::parse(stage.serialized_name()), Some(stage));
        }
        assert_eq!(RespawnStage::parse("nope"), None);
    }

    /// End-to-end read of the staged oracle file when the fixture is present:
    /// gzip NBT → `{data, DataVersion}` (an older version than the server's, as
    /// vanilla leaves unchanged saved data alone on upgrade) → the codec defaults
    /// for the keys the file omits. Silently passes when the fixture is absent (a
    /// `--fresh` checkout, CI).
    #[test]
    fn reads_the_staged_oracle_file_when_present() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../run/worlds/oracle-copy/dimensions/minecraft/the_end/data/minecraft/ender_dragon_fight.dat"
        );
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let (_name, root) = mc_nbt::read_gzip_named(&bytes).expect("gzip nbt decodes");
        // Vanilla upgrades saved data in memory and writes back only dirty
        // files (SavedDataStorage
        // collectDirtyTagsToSave), so an untouched file may carry an older
        // DataVersion than DATA_VERSION. Reading it must still succeed.
        let version = root.get_int("DataVersion").expect("DataVersion present");
        assert!(version <= mc_world::DATA_VERSION, "DataVersion {version} newer than server");
        let data = root.get_compound("data").expect("data compound");
        let state = EndFightState::from_nbt(data).expect("staged file parses");
        assert!(state.needs_state_scanning);
        assert!(!state.dragon_killed);
        assert!(!state.has_previously_killed_dragon);
        assert_eq!(state.gateways.len(), 20);
        assert_eq!(state.respawn_time, 0);
        assert!(state.respawn_stage.is_none());
        assert!(state.dragon_uuid.is_none());
        assert!(state.exit_portal_location.is_none());
        assert!(state.respawn_crystals.is_empty());
    }
}
