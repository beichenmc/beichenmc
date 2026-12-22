//! `Server` — the tick-thread-owned world state + join/dispatch logic.
//!
//! Everything here runs on the single tick thread (ARCHITECTURE.md
//! §Runtime model): all `HashMap`s are plain (not `DashMap`), all mutation
//! happens in `tick`. Connection tasks only *produce* `NetEvent`s consumed
//! via `net_events`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_nbt::Compound;
use mc_protocol::item::GameProfile;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound::ServerboundPlay;
use mc_protocol::text::{Text, TextArg};
use mc_protocol::{DecodeError, Encode, VarInt};
use rustc_hash::{FxHashMap, FxHashSet};

use beichen_world::ticks::WorldTicks;

/// Originals a journal restore writes back per server tick (`journal_restore_tick`). The measured reset was 294 ms for
/// 65 240 writes (about 4.5 µs each), so 2 048 writes is about 9 ms per tick — derived, not measured per tick.
const JOURNAL_RESTORE_PER_TICK: usize = 2048;

/// Entity chunks serialized per tick by the autosave drain
/// (`PersistentEntitySectionManager.autoSave` spread like `ChunkMap`'s
/// `saveChunksEagerly`, `ChunkMap`). A chunk's entity NBT is
/// ~0.1-0.3 ms of tick-thread encode; 8 keeps the drain under ~2 ms.
const ENTITY_AUTOSAVE_PER_TICK: usize = 8;

/// Players serialized per tick by the `PlayerList.saveAll` drain
/// (`MinecraftServer.saveEverything`, `MinecraftServer`).
/// One `save_player_data` is ~1-2 ms (playerdata read + view merge +
/// advancements/stats JSON); 2 keeps the drain under ~4 ms.
const PLAYER_AUTOSAVE_PER_TICK: usize = 2;

/// Players drained per `checkpoint_dirty` call (the checkpoint player slice
/// of the same `player_autosave` queue the housekeeping autosave drains).
/// Each is a cache-only snapshot (no synchronous disk read or gzip on the
/// tick thread; a cache miss primes asynchronously off-thread and the
/// player is retried after the current slice). 2 keeps a checkpoint step at
/// the same ~4 ms ceiling as the autosave drain.
const CHECKPOINT_PLAYERS_PER_STEP: usize = 2;

/// Outcome of one cache-only player snapshot (see
/// `Server::save_player_snapshot_cached`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlayerSnapshotOutcome {
    /// Snapshot queued to the writer (gzip + disk off the tick thread).
    Saved,
    /// Base data not cached yet; an async prime is in flight. Retry later.
    Deferred,
    /// Gone/bot player, or the file is unreadable: settled, nothing queued.
    Skipped,
}

/// Enqueue checkpoint-due players (deduped against the queue and within
/// `online`) at the back — FIFO fair, and the queue can never exceed the
/// online player count plus whatever the autosave cycle already queued.
/// Called once at checkpoint cycle start, never per step, so players
/// settled earlier in a cycle are not re-enqueued by later steps.
fn enqueue_checkpoint_players(
    queue: &mut std::collections::VecDeque<i32>,
    online: impl IntoIterator<Item = i32>,
) {
    let mut queued: FxHashSet<i32> = queue.iter().copied().collect();
    for eid in online {
        if queued.insert(eid) {
            queue.push_back(eid);
        }
    }
}

/// Place a pending read behind one slice of work. Moving it to the very
/// back can evict every primed entry before reuse when more players are
/// online than fit in the read cache, indefinitely blocking autosaves.
fn defer_player(queue: &mut std::collections::VecDeque<i32>, eid: i32) {
    queue.insert(queue.len().min(PLAYER_AUTOSAVE_PER_TICK), eid);
}

/// The budget counts pops, including deferrals.
fn drain_player_queue(
    queue: &mut std::collections::VecDeque<i32>,
    budget: usize,
    mut save: impl FnMut(i32) -> bool,
    still_online: impl Fn(i32) -> bool,
) -> usize {
    let mut popped = 0;
    while popped < budget {
        let Some(eid) = queue.pop_front() else { break };
        popped += 1;
        if !save(eid) && still_online(eid) {
            defer_player(queue, eid);
        }
    }
    popped
}

#[cfg(test)]
mod checkpoint_queue_tests {
    use super::{drain_player_queue, enqueue_checkpoint_players};
    use std::collections::VecDeque;

    /// Enqueueing a checkpoint cycle dedupes against the existing queue and
    /// within the online list, preserving FIFO order — the queue can never
    /// exceed the number of distinct players.
    #[test]
    fn enqueue_dedupes_and_preserves_fifo() {
        let mut queue: VecDeque<i32> = [2, 5].into_iter().collect();
        enqueue_checkpoint_players(&mut queue, [1, 2, 3, 2, 5, 4]);
        assert_eq!(queue.into_iter().collect::<Vec<_>>(), vec![2, 5, 1, 3, 4]);
    }

    /// A deferred (priming) player goes to the back and the pop budget
    /// still bounds the drain: with the first player always deferring, the
    /// others settle and the drain terminates at exactly `budget` pops.
    #[test]
    fn drain_defers_to_back_and_still_bounds_pops() {
        let mut queue: VecDeque<i32> = [1, 2, 3].into_iter().collect();
        let popped = drain_player_queue(&mut queue, 2, |eid| eid != 1, |_| true);
        assert_eq!(popped, 2);
        assert_eq!(queue.into_iter().collect::<Vec<_>>(), vec![3, 1], "deferred player rotated to the back");
    }

    #[test]
    fn large_queue_settles_before_freshly_primed_entries_can_be_evicted() {
        let mut queue: VecDeque<_> = (0..256).collect();
        let mut cache = VecDeque::new();
        let mut writes = 0;
        for _ in 0..300 {
            drain_player_queue(&mut queue, 2, |eid| {
                if cache.contains(&eid) {
                    writes += 1;
                    true
                } else {
                    if cache.len() == 64 { cache.pop_front(); }
                    cache.push_back(eid);
                    false
                }
            }, |_| true);
            if queue.is_empty() { break; }
        }
        assert_eq!(writes, 256);
    }

    /// One permanently-deferring player cannot spin the drain or starve the
    /// budget: pops stop at the budget even when every attempt defers.
    #[test]
    fn drain_never_spins_on_a_single_deferring_player() {
        let mut queue: VecDeque<i32> = [7].into_iter().collect();
        let popped = drain_player_queue(&mut queue, 3, |_| false, |_| true);
        assert_eq!(popped, 3);
        assert_eq!(queue.into_iter().collect::<Vec<_>>(), vec![7], "still queued for a later tick");
    }

    /// A deferred player who left in the meantime is dropped, not rotated.
    #[test]
    fn drain_drops_deferred_player_who_left() {
        let mut queue: VecDeque<i32> = [9].into_iter().collect();
        let popped = drain_player_queue(&mut queue, 2, |_| false, |_| false);
        assert_eq!(popped, 1);
        assert!(queue.is_empty());
    }
}

#[cfg(test)]
mod chunk_io_budget_tests {
    use super::Server;

    #[test]
    fn quiet_tick_stays_at_baseline_cap_and_share() {
        let (icap, ishare, pcap, pshare) =
            Server::chunk_io_budget_params_adaptive(false, 1, 8, 4, 4.0);
        assert_eq!(icap, 16);
        assert_eq!(pcap, 16);
        assert_eq!(ishare, 2.0);
        assert_eq!(pshare, 2.0);
    }

    #[test]
    fn single_player_saturated_backlog_scales_but_stays_bounded() {
        let (icap, ishare, pcap, pshare) =
            Server::chunk_io_budget_params_adaptive(false, 1, 169, 0, 5.0);
        assert_eq!(icap, 128, "single-player burst stays < 169 so saturation spans ticks");
        assert_eq!(ishare, 4.0);
        assert_eq!(pcap, 128);
        assert_eq!(pshare, 2.0);
    }

    #[test]
    fn hundred_player_scatter_scales_dynamically_with_ample_headroom() {
        let (icap, ishare, pcap, pshare) =
            Server::chunk_io_budget_params_adaptive(false, 100, 40_000, 500, 10.0);
        assert_eq!(icap, 800);
        assert_eq!(pcap, 800);
        assert!((ishare + pshare - 18.0).abs() < 1e-6, "ample headroom uses up to 18 ms cap");
        assert!(ishare > pshare, "install-heavy backlog allocates larger share to installs");
        assert!(pshare >= 4.0, "promotion share never starves");

        // Promote-heavy backlog flips the ratio toward promotion.
        let (_, ishare_p, _, pshare_p) =
            Server::chunk_io_budget_params_adaptive(false, 100, 100, 4_000, 10.0);
        assert!(pshare_p > ishare_p, "promote-heavy backlog allocates larger share to promotion");
        assert!((ishare_p + pshare_p - 18.0).abs() < 1e-6);
    }

    #[test]
    fn tight_tick_headroom_throttles_chunk_io_to_protect_50ms_tps() {
        let (icap, ishare, pcap, pshare) =
            Server::chunk_io_budget_params_adaptive(false, 100, 40_000, 500, 36.0);
        assert_eq!(icap, 800);
        assert_eq!(pcap, 800);
        assert!(
            ishare + pshare <= 6.5,
            "tight headroom (36 ms non-CHUNK_IO EMA) must throttle chunk-IO to floor ({ishare} + {pshare})"
        );
        assert!(
            ishare + pshare >= 6.0,
            "guaranteed floor keeps chunk pipeline moving ({ishare} + {pshare})"
        );
        // Moderate headroom (28 ms non-CHUNK_IO EMA) targets 42 - 28 = 14 ms.
        let (_, ishare_m, _, pshare_m) =
            Server::chunk_io_budget_params_adaptive(false, 100, 1_000, 1_000, 28.0);
        assert!((ishare_m + pshare_m - 14.0).abs() < 1e-6);
        assert!((ishare_m - 7.0).abs() < 1e-6);
        assert!((pshare_m - 7.0).abs() < 1e-6);
    }

    #[test]
    fn join_in_flight_uses_bounded_spawn_share() {
        let (icap, ishare, pcap, pshare) = Server::chunk_io_budget_params(true, 1, 50, 50);
        assert_eq!(icap, usize::MAX);
        assert_eq!(pcap, usize::MAX);
        assert_eq!(ishare, 4.0);
        assert_eq!(pshare, 4.0);
    }

    #[test]
    fn non_chunk_io_ema_tracks_fast_changes() {
        let mut stats = beichen_state::tick_stats::TickStats::default();
        stats.record_non_chunk_io_ms(10.0);
        assert!((stats.non_chunk_io_ema_ms - 10.0).abs() < 1e-6);
        stats.record_non_chunk_io_ms(30.0);
        assert!((stats.non_chunk_io_ema_ms - 15.0).abs() < 1e-6);
    }
}

use crate::command::Dispatcher;
use crate::config::Config;
use crate::entity::{
    can_track, encode_add_entity, entity_changes, send_changes_if_viewed, Broadcast, EntitySnap, EntityTracker, TrackedEntity,
};
use crate::entity::store::EntData;
use crate::gameplay::{GameHooks, GameMode, GameSlot, NoopHooks};
use crate::features::{Feature, FeatureSet, SystemEntry, SystemId};
use crate::net::{ClientInfo, ConnHandle, ConnId, NetEvent, NetShared, Profile};
use crate::player::chunk_stream::TrackingView;
use crate::player::conn::{ConnExt, KeepAliveState};
use crate::player::Player;
use crate::world::World;
use crate::gameplay::entities::SoundSource;

/// Player entity type id — `minecraft:player` from the registry.
fn player_type_id() -> i32 {
    mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:player").unwrap_or(88)
}

pub(crate) use crate::level::preset_for;
pub use crate::tick_stats::{AutosaveCycle, TickStats};

/// `Server` — everything the tick thread owns, wrapping [`beichen_state::ServerState`]
/// transparently so downstream gameplay crates operate on `&mut ServerState` directly
/// while `beichen-server` keeps inherent server-lifecycle methods.
#[repr(transparent)]
pub struct Server(pub beichen_state::ServerState);

impl std::ops::Deref for Server {
    type Target = beichen_state::ServerState;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Server {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Server {
    /// Zero-cost reference projection from `ServerState` to `Server`.
    #[inline]
    pub(crate) fn from_state(state: &beichen_state::ServerState) -> &Self {
        // SAFETY: `Server` is `#[repr(transparent)]` over `beichen_state::ServerState`.
        unsafe { &*(state as *const beichen_state::ServerState as *const Self) }
    }

    /// Zero-cost mutable reference projection from `ServerState` to `Server`.
    #[inline]
    pub(crate) fn from_state_mut(state: &mut beichen_state::ServerState) -> &mut Self {
        // SAFETY: `Server` is `#[repr(transparent)]` over `beichen_state::ServerState`.
        unsafe { &mut *(state as *mut beichen_state::ServerState as *mut Self) }
    }

    /// Primary split-borrow accessor — lets any tick phase borrow disjoint
    /// domains simultaneously without fighting the borrow checker.
    #[inline]
    pub fn split_mut(
        &mut self,
    ) -> (
        &mut crate::domains::ServerCore,
        &mut crate::domains::WorldSet,
        &mut crate::domains::PlayerSet,
        &mut crate::domains::RuntimeServices,
        &mut crate::domains::EffectQueue,
    ) {
        self.0.split_mut()
    }

    #[inline]
    pub fn commands(&self) -> &Dispatcher {
        self.0
            .services
            .commands
            .get::<Dispatcher>()
            .expect("Dispatcher installed")
    }

    #[inline]
    pub fn commands_mut(&mut self) -> &mut Dispatcher {
        self.0
            .services
            .commands
            .get_mut::<Dispatcher>()
            .expect("Dispatcher installed")
    }

    #[inline]
    pub fn mob_ai(&self) -> &crate::gameplay::mobs::MobAiScratch {
        self.0
            .worlds
            .mob_ai
            .get::<crate::gameplay::mobs::MobAiScratch>()
            .expect("MobAiScratch installed")
    }

    #[inline]
    pub fn mob_ai_mut(&mut self) -> &mut crate::gameplay::mobs::MobAiScratch {
        self.0
            .worlds
            .mob_ai
            .get_mut::<crate::gameplay::mobs::MobAiScratch>()
            .expect("MobAiScratch installed")
    }

    #[inline]
    pub fn mob_ai_players_changed(&mut self) {
        self.mob_ai_mut().players_changed();
    }
}

impl beichen_state::boss_bar::PlayerLookup for Server {
    #[inline]
    fn lookup_player(&self, eid: i32) -> Option<&Player> {
        self.0.players.players.get(&eid)
    }
}

impl Server {
    pub fn new(config: Config, net: Arc<NetShared>, stopping: Arc<AtomicBool>) -> anyhow::Result<Self> {
        let standby = crate::hot_restart::StandbyBoot::prepare(
            config,
            crate::boot_plugins::default_db_slot(),
            None,
        )?;
        Self::from_standby(standby, net, stopping, Arc::new(AtomicBool::new(false)))
    }

    /// Complete server construction from a pre-prepared [`crate::hot_restart::StandbyBoot`].
    /// Opens world directories exclusively — safe to call immediately after the previous
    /// worker releases disk ownership during a hot-restart takeover.
    pub fn from_standby(
        standby: crate::hot_restart::StandbyBoot,
        net: Arc<NetShared>,
        stopping: Arc<AtomicBool>,
        handoff_armed: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let crate::hot_restart::StandbyBoot {
            mut config,
            profile,
            features,
            knobs,
            ops,
            plugin_prewarm,
            db_slot,
            prewarmed_online: _,
            tier2,
        } = standby;
        // `/profiler` live-viewer channel (`crate::profiler`): the HTTP
        // responder pushes `ViewerMsg` here, `pump_events` drains it.
        let (viewer_tx, viewer_rx) = tokio::sync::mpsc::unbounded_channel::<crate::profiler::ViewerMsg>();
        // Recover before opening any region, entity or player files. Standby
        // boot cannot touch the active worker's world or its redo record.
        beichen_world::checkpoint::recover(&config.world_dir)?;
        // Select the current dimension layout before any reader or writer
        // chooses a path. Existing legacy saves must stay in their own tree.
        if !config.world_dir.join("region").try_exists()? {
            std::fs::create_dir_all(config.world_dir.join("dimensions/minecraft/overworld"))?;
        }
        // Datapack terrain packs: one registry overlay per world, shared by
        // worldgen and the client registry sync. Loads `[world] datapacks`
        // (strict) plus any enabled `<world>/datapacks/*` (dirs or `.zip`s)
        // when at least one pack carries worldgen/biome/structure content.
        let allow_incompatible_datapacks = profile.world.allow_incompatible_datapacks
            || std::env::var("BEICHEN_ALLOW_INCOMPATIBLE_DATAPACKS")
                .ok()
                .is_some_and(|v| {
                    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
                });
        mc_data::pack::set_allow_incompatible_format(allow_incompatible_datapacks);
        let datapack_runtime: Option<beichen_world::chunkgen::DatapackRuntime> = {
            let selection = crate::command::datapack_cmds::DatapackSelection::load(&config.world_dir);
            let (strict_profile, lenient_world) = crate::command::datapack_cmds::resolve_split(
                &config.world_dir,
                &profile.world.datapacks,
                &selection,
            );
            let has_profile_packs = !strict_profile.is_empty();
            // P2-07: per-source strictness (profile packs strict, world packs lenient).
            let stack = mc_data::pack::PackStack::open_layered(&strict_profile, &lenient_world)
                .map_err(|e| anyhow::anyhow!("[world] datapacks: {e}"))?;
            let runtime = if has_profile_packs
                || mc_data::registry_set::RegistrySet::stack_has_worldgen(&stack)
            {
                beichen_world::chunkgen::load_datapacks_from_stack(&stack)
                    .map_err(|e| anyhow::anyhow!("[world] datapacks: {e}"))?
            } else {
                None
            };
            if let Some(rt) = &runtime {
                net.set_worldgen(rt.set.clone());
                mc_worldgen::feature::climate::set_active_climates(Some(Arc::from(rt.data.climates())));
                let skipped = rt.data.feature_registry().skipped();
                tracing::info!(
                    "[world] datapacks: packs=[{}] biomes={} skipped_documents={}",
                    rt.set.packs().join(", "),
                    rt.set.biome_names().len(),
                    skipped.len()
                );
                for line in skipped {
                    tracing::warn!("[world] datapacks: skipped {line}");
                }
            } else {
                mc_worldgen::feature::climate::set_active_climates(None);
            }
            runtime
        };
        // `[world] source = "generate"` (W9) runs the live generator pool for
        // every level from the start; `[world] generate_missing` runs the same
        // pool on region misses only (`World::on_io_resp` hands a clean miss to
        // the pool instead of synthesizing an empty chunk) — which is what the
        // production `region` nether/end need, since their region folders are
        // absent and every chunk they serve is generated.
        let flat_gen = config.is_flat_world().then(|| {
            beichen_world::chunkgen::FlatGeneratorConfig::from_generator_settings(
                &config.generator_settings,
            )
        });
        let is_flat_world = flat_gen.is_some();
        let worldgen_profile = if config.is_turbo_world() {
            mc_worldgen::WorldgenProfile::Turbo
        } else {
            mc_worldgen::WorldgenProfile::Vanilla
        };
        let worldgen_salt = mc_worldgen::WorldgenConfig::resolve_server_salt(
            (!config.worldgen_salt.is_empty()).then_some(config.worldgen_salt.as_str()),
        );
        let worldgen_config = mc_worldgen::WorldgenConfig::new(worldgen_profile, worldgen_salt);
        if worldgen_config.profile.is_turbo() || worldgen_config.is_salted() {
            tracing::info!(
                profile = worldgen_config.profile.as_str(),
                salted = worldgen_config.is_salted(),
                "worldgen config active"
            );
        }
        let want_generator =
            profile.world.source == "generate" || profile.world.generate_missing || flat_gen.is_some();
        let generate = if want_generator {
            Some(
                beichen_world::chunkgen::GenerateSpec::overworld(
                    profile.world.seed,
                    profile.world.gen_threads,
                    datapack_runtime.as_ref().map(|rt| rt.data.clone()),
                    // The running world's own region storage: new chunks blend with its old chunks
                    // (skipped for superflat worlds).
                    if flat_gen.is_some() {
                        None
                    } else {
                        beichen_world::old_chunks::open_for_generation(
                            &config.world_dir,
                            beichen_world::dimension::DimensionSpec::for_dimension(
                                "minecraft:overworld",
                            )
                            .height_range(),
                        )
                    },
                    // Live generation keeps vanilla's unspecified pass order.
                    mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
                    profile.world.gen_cache_budget_mb * 1024 * 1024,
                    Some(config.world_dir.clone()),
                )
                .with_flat(flat_gen)
                .with_worldgen_config(worldgen_config),
            )
        } else {
            None
        };
        if let Some(level) = profile.world.region_zlib_level {
            mc_world::anvil::set_region_zlib_level_default(level);
        }
        mc_world::RegionCache::set_default_cap(
            knobs.paper_global.region_file_cache_size.max(1) as usize,
        );
        beichen_menu::enchant::set_enchantment_clamp_levels(
            knobs.purpur.enchantment_clamp_levels,
        );
        let io_threads = profile.world.io_threads;
        let overworld_spec = beichen_world::dimension::DimensionSpec::for_dimension("minecraft:overworld");
        if !is_flat_world {
            let authoritative_seed = beichen_world::state::read_recorded_seed(&config.world_dir)
                .or_else(|| generate.as_ref().map(|spec| spec.seed));
            beichen_world::state::validate_or_record_worldgen_identity_with_seed(
                &config.world_dir,
                worldgen_config,
                authoritative_seed,
                beichen_world::state::allow_worldgen_mismatch_from_env(),
            )?;
        }
        let mut world = World::open_at(
            config.world_dir.clone(),
            true,
            generate,
            io_threads,
            overworld_spec.height_range(),
            // `new ThreadedLevelLightEngine(…, hasSkyLight, …)` (ChunkMap).
            overworld_spec.has_skylight,
        )?;
        world.worldgen_config = worldgen_config;
        // Play threshold for prebuilt chunk frames — same value the login
        // packets hand every conn (`Config.compression_threshold`).
        world.set_frame_threshold(if config.compression_threshold >= 0 {
            Some(config.compression_threshold as usize)
        } else {
            None
        });
        let commands = Dispatcher::new();
        let inbound_rx = net
            .take_receiver()
            .ok_or_else(|| anyhow::anyhow!("net inbound receiver already taken"))?;
        let millis_base = std::time::Instant::now();
        let behaviors = beichen_world::blocks::BlockBehaviors::build(
            beichen_world::blocks::BehaviorGates {
                fluids: features.contains(Feature::Fluids),
                fire: features.contains(Feature::Fire),
                falling: features.contains(Feature::FallingBlocks),
                scheduled_ticks: features.contains(Feature::ScheduledTicks),
            },
        );
        let systems = Self::build_systems(features);
        // `MinecraftServer.createLevels` restricted to `profile.world.dimensions`
        // (`Server::new` — the loaded levels, index = `LevelId`). Overworld is
        // always index 0; each extra dimension opens the vanilla 26.1
        // per-dimension folder `<world>/dimensions/<namespace>/<path>/`
        // (`LevelStorageSource.getDimensionPath`) and never writes its own
        // `level.dat` (the seed/time/hardcore come from the overworld).
        let overlay_set = datapack_runtime.as_ref().map(|rt| rt.set.as_ref());
        let mut levels = vec![crate::level::Level::new(
            crate::level::LevelId::OVERWORLD,
            mc_protocol::Identifier::new("minecraft", "overworld"),
            beichen_world::dimension::DimensionSpec::for_dimension_with_set(
                "minecraft:overworld",
                overlay_set,
            ),
            world,
            datapack_runtime.as_ref().map(|rt| rt.data.clone()),
        )];
        // Sub-dimensions share the overworld seed (the 26.1 layout has no
        // `level.dat` there; vanilla's `WorldGenSettings` is per-world).
        // Unify before `Level::new` for sub-dimensions so `WorldgenContext` is
        // built once per dimension instead of double-built at boot (EM8).
        let (seed, seed_hash, hardcore) = {
            let ld = &mut levels[0].world.level_dat;
            if config.hardcore {
                ld.hardcore = true;
            }
            (ld.seed, ld.seed_hash, ld.hardcore)
        };
        if hardcore {
            config.hardcore = true;
            config.difficulty = "hard".to_string();
        }
        for name in &profile.world.dimensions {
            // Parse through `Identifier` — the validated charset (lowercase,
            // digits, `.`/`_`/`-` and `/`) is what keeps `..` out of the
            // dimension folder path.
            let dim: mc_protocol::Identifier = name
                .parse()
                .map_err(|e| anyhow::anyhow!("profile {}: bad dimension id {name}: {e}", profile.name))?;
            if dim.namespace == "minecraft" && dim.path == "overworld" {
                continue; // always loaded as levels[0]
            }
            // Paper `allow-nether` / Bukkit `allow-end` gates
            // (`MinecraftServer`, `PaperConfig.allowNether`):
            // a gated dimension is simply not loaded.
            if dim.namespace == "minecraft" && dim.path == "the_nether" && !knobs.server.allow_nether {
                continue;
            }
            if dim.namespace == "minecraft" && dim.path == "the_end" && !knobs.bukkit.allow_end {
                continue;
            }
            if levels.len() >= u8::MAX as usize {
                anyhow::bail!("profile {}: too many dimensions (max 255)", profile.name);
            }
            let dir = config
                .world_dir
                .join("dimensions")
                .join(&dim.namespace)
                .join(&dim.path);
            let spec = beichen_world::dimension::DimensionSpec::for_dimension_with_set(
                &dim.to_string(),
                overlay_set,
            );
            // `want_generator` drives every level's generator pool, not just
            // the overworld: the nether/end generators use their own biome
            // presets (worldgen `nether`/`end`), seeded from the profile seed
            // like the overworld (vanilla `WorldGenSettings` is per-world; the
            // 26.1 layout has no `level.dat` under `dimensions/`).
            let generate = if want_generator {
                Some(beichen_world::chunkgen::GenerateSpec {
                    old_chunks: beichen_world::old_chunks::open_for_generation(&dir, spec.height_range()),
                    // Share the overworld's authoritative recorded seed, not the raw config seed.
                    seed,
                    threads: profile.world.gen_threads,
                    preset: preset_for(&dim),
                    // The level's `LevelHeightAccessor`, not the noise
                    // settings' band (`ChunkMap.createEmptyChunk`).
                    level_min_y: spec.min_y,
                    level_height: spec.max_y - spec.min_y,
                    data: datapack_runtime.as_ref().map(|rt| rt.data.clone()),
                    // Live generation keeps vanilla's unspecified pass order.
                    deco_order: mc_worldgen::chunkgen::DecoOrder::ClaimOrWait,
                    cache_budget_bytes: profile.world.gen_cache_budget_mb * 1024 * 1024,
                    spill_dir: Some(dir.clone()),
                    flat: None,
                    worldgen_config,
                })
            } else {
                None
            };
            let mut sub = World::open_at(dir, false, generate, io_threads, spec.height_range(), spec.has_skylight)?;
            sub.worldgen_config = worldgen_config;
            sub.level_dat.seed = seed;
            sub.level_dat.seed_hash = seed_hash;
            sub.level_dat.hardcore = hardcore;
            let id = crate::level::LevelId(levels.len() as u8);
            levels.push(crate::level::Level::new(
                id,
                dim,
                spec,
                sub,
                datapack_runtime.as_ref().map(|rt| rt.data.clone()),
            ));
        }

        // Only rebuild `WorldgenContext` if a level's seed actually changed (EM8).
        for level in &mut levels {
            let level_seed = level.world.level_dat.seed;
            if level.worldgen.seed != level_seed {
                level.worldgen = mc_worldgen::feature::WorldgenContext::for_preset(
                    &level.worldgen_data,
                    preset_for(&level.dimension),
                    level_seed,
                );
            }
            // At a region-only spawn frontier the winning biome quart can
            // still land in an unloaded chunk. Prepare the overworld's
            // sampler before accepting players, not in the first spawn pass.
            if features.contains(Feature::NaturalSpawning)
                && (level.world.generator.is_some() || level.id == crate::level::LevelId::OVERWORLD)
            {
                level.prewarm_noise_biome();
            }
        }
        // `ServerLevel`'s per-world config (`paper-world.yml` +
        // `world-settings.<name>`): one resolved `Knobs` per level, `None`
        // when the world has no overrides.
        let level_knobs: Vec<Option<beichen_paper::Knobs>> = levels
            .iter()
            .map(|level| {
                profile
                    .world_knobs
                    .get(crate::gameplay::world_names::world_name_of(&level.dimension).as_str())
                    .cloned()
            })
            .collect();

        // One RNG seed for the whole server: `Config.rng_seed` (tests set
        // it), or boot entropy when unset — production behavior unchanged.
        // Every gameplay stream derives from `rng_base`: per-level
        // `Level.random`/`randValue` + game-rng streams here, and
        // `Server::game_rng` for the server-side draws.
        let rng_seed = config.rng_seed;
        let rng_base = rng_seed.unwrap_or_else(rand::random::<u64>);
        let game_time = levels[0].world.level_dat.game_time;
        for (i, level) in levels.iter_mut().enumerate() {
            let lk = level_knobs
                .get(i)
                .and_then(|o| o.as_ref())
                .unwrap_or(&knobs);
            level.world.max_auto_save_chunks_per_tick =
                lk.paper_world.max_auto_save_chunks_per_tick.max(1) as usize;
            level.world.chunk_gc_period_in_ticks = knobs.bukkit.chunk_gc_period_in_ticks;
            level.entity_save_limits = lk.paper_world.entity_per_chunk_save_limit.clone();
            level.world_ticks = WorldTicks::seeded(rng_base, i as u64);
            level.world_ticks.set_game_time(game_time);
            // The level's saved `WeatherData` (`saveddata/WeatherData`):
            // a fresh world has the all-zero default, so its first tick
            // samples a rain delay exactly like vanilla.
            level.world.weather = beichen_world::weather::load(&level.world.dir);
            let w = level.world.weather;
            level.world.rain_level = if w.raining { 1.0 } else { 0.0 };
            level.world.o_rain_level = level.world.rain_level;
            level.world.thunder_level = if w.thundering { 1.0 } else { 0.0 };
            level.world.o_thunder_level = level.world.thunder_level;
        }
        let usercache = crate::usercache::UserCache::load(&config.server_root.join(crate::usercache::FILE_NAME));
        usercache.set_save_on_stop_only(knobs.spigot.save_user_cache_on_stop_only);
        let scoreboard = crate::scoreboard::read(&config.world_dir);
        // `RandomSequences.TYPE` (`random_sequences.dat`) is server-wide saved
        // data: a stream advanced by `/random`/loot must resume, not restart.
        let random_sequences = crate::command::random_cmds::load_random_sequences(&config.world_dir);
        // `CustomBossEvents.TYPE` (`custom_boss_events.dat`): `/bossbar` bars
        // survive a restart.
        let mut custom_bossbars = crate::command::bossbar_cmds::CustomBossEvents::default();
        crate::command::bossbar_cmds::load(&config.world_dir, &mut custom_bossbars);
        // `MinecraftServer.commandStorage` over the same `data/` folder.
        let mut command_storage = crate::command::command_storage::CommandStorage::new(config.world_dir.clone());
        command_storage.load_all();
        let scheduled_events = crate::command::functions::TimerQueue::load(&config.world_dir);
        let stopwatches = crate::command::stopwatch_cmds::store_for(&config.world_dir);
        let predicates = crate::command::predicate_library::PredicateLibrary::default();
        let mut anticheat = crate::anticheat_bridge::AnticheatRuntime::from_config(&config);
        crate::anticheat_bridge::load_env_guest(&mut anticheat);
        let mut replay = crate::replay::ServerReplayState::from_config(&config.replay);
        replay.uploader = crate::boot_plugins::replay_uploader();
        let telemetry = Arc::new(beichen_telemetry::TelemetryEngine::new(
            config.brand.clone(),
            config.profile.clone(),
        ));
        let metrics_http = if config.telemetry.enabled {
            config.telemetry.metrics_port.and_then(|port| {
                match beichen_telemetry::MetricsHttpServer::bind_loopback(port, Arc::clone(&telemetry)) {
                    Ok(srv) => {
                        tracing::info!(
                            "telemetry exporter listening on http://127.0.0.1:{port}/metrics"
                        );
                        Some(srv)
                    }
                    Err(e) => {
                        tracing::warn!("telemetry exporter failed to bind 127.0.0.1:{port}: {e}");
                        None
                    }
                }
            })
        } else {
            None
        };
        let snapshot_cache_dir = config.world_dir.join(".beichen-snapshot-cache");
        let tick_profile = crate::profile::Profile::new(knobs.beichen.profiler.slow_tick_ms);
        let (init_rain, init_thunder) = levels
            .first()
            .map(|l| (l.world.weather.raining, l.world.weather.thundering))
            .unwrap_or((false, false));
        let mut server = Self(beichen_state::ServerState {
            core: crate::domains::ServerCore {
                config,
                profile,
                features,
                knobs,
                level_knobs,
                behaviors,
                systems,
                ops,
                usercache,
                tick_count: 0,
                tickrate: crate::tickrate::TickRateManager::default(),
                stats: TickStats::default(),
                millis_base,
                gamerules: crate::world::gamerules::defaults(),
                weather_rain: init_rain,
                weather_thunder: init_thunder,
                rng_seed,
                rng_base,
                rng_counter: std::cell::Cell::new(0),
                sound_seed_counter: std::cell::Cell::new(0),
                next_eid: 1,
                next_bot_conn: 1u64 << 62,
                tnt_this_tick: 0,
                player_idle_timeout: 0,
                enchantments: std::sync::Arc::new(mc_rules::enchant::Enchantments::build(Vec::new()).0),
                random_sequences,
                command_storage,
                functions: Default::default(),
                scheduled_events,
                stopwatches,
                predicates,
                dialogs: Default::default(),
                item_modifiers: Default::default(),
                loot_tables: std::sync::Arc::new(mc_loot::LootTables::vanilla_overlay()),
                maps: crate::gameplay::maps::MapStore::default(),
                debug_done: false,
                stopping,
                handoff_armed,
            },
            worlds: crate::domains::WorldSet {
                levels,
                chest_open_counts: HashMap::new(),
                container_opener_states: HashMap::new(),
                container_rechecks: Vec::new(),
                sign_editors: HashMap::new(),
                patrol_spawner: crate::gameplay::spawning::PatrolSpawner::new(),
                phantom_spawner: crate::gameplay::spawning::PhantomSpawner::new(),
                cat_spawner: crate::gameplay::spawning::CatSpawner::new(),
                village_siege: crate::gameplay::spawning::VillageSiege::new(),
                arena_snapshots: beichen_world::snapshot::ArenaSnapshotStore::new(),
                autosave_cycle: None,
                mob_ai: crate::domains::StateSlot::new(crate::gameplay::mobs::MobAiScratch::default()),
                probe_scratch: Vec::new(),
            },
            players: crate::domains::PlayerSet {
                players: FxHashMap::default(),
                player_uuid_index: FxHashMap::default(),
                player_name_index: FxHashMap::default(),
                conn_eid: HashMap::new(),
                player_push_scratch: Vec::new(),
                player_ids_scratch: Vec::new(),
                hidden_by_default: Default::default(),
                movement_bypass_players: Default::default(),
                last_whisper_partner: Default::default(),
                advancements: Default::default(),
                scoreboard,
                team_chat: rustc_hash::FxHashSet::default(),
                chat_team_prefix: None,
                tracker: EntityTracker::default(),
                entity_sync: crate::entity_sync::EntitySyncIndex::default(),
                custom_bossbars,
                wither_bars: HashMap::new(),
                last_attacker: HashMap::new(),
                player_damage_log: Vec::new(),
                player_autosave: std::collections::VecDeque::new(),
                pending_permission: Vec::new(),
                pending_death_events: Vec::new(),
                inventory_baseline: HashMap::new(),
                ender_baseline: HashMap::new(),
                portal_trusted: FxHashSet::default(),
                bot_count: 0,
            },
            services: crate::domains::RuntimeServices {
                shared_net: net.clone(),
                net,
                inbound_rx,
                pending_spawns: Vec::new(),
                pending_spawn_conns: FxHashSet::default(),
                deferred_commands: Vec::new(),
                parked_events: std::collections::VecDeque::new(),
                commands: crate::domains::StateSlot::new(commands),
                region_jobs: Default::default(),
                pregen: Default::default(),
                anticheat,
                replay,
                tick_profile,
                tier2,
                profiler: None,
                viewer_tx,
                viewer_rx,
                telemetry,
                metrics_http,
                game: GameSlot::new(Some(Box::new(NoopHooks))),
                listen_mask: crate::gameplay::EventMask::EMPTY,
                base_listen_mask: crate::gameplay::EventMask::EMPTY,
                native_listen_mask: crate::gameplay::EventMask::EMPTY,
                native_portal_handler_version: 0,
                plugin_commands: Vec::new(),
                command_aliases: std::collections::BTreeMap::new(),
                plugin_guis: Default::default(),
                plugin_prewarm,
                schematic_baker: beichen_state::schematic_baker::SchematicBaker::with_cache_dir(
                    snapshot_cache_dir,
                ),
                db: db_slot,
                updates: beichen_state::update_check::UpdateState::default(),
                hot_restart_request: None,
                pending_plugin_hot_states: Vec::new(),
            },
            effects: crate::domains::EffectQueue::default(),
        });
        let tree = std::mem::take(server.commands_mut());
        server.reload_functions(&tree);
        *server.commands_mut() = tree;
        // `MinecraftServer` — `gameRules = new GameRules(enabledFeatures,
        // savedDataStorage.computeIfAbsent(GameRuleMap.TYPE))`: the saved map is
        // read BEFORE anything ticks, and a rule it does not carry keeps its
        // default (`GameRules`). Without this a `/gamerule` write
        // reverted on every restart.
        {
            let dir = server.0.worlds.levels[0].world.dir.clone();
            crate::world::gamerules::load_file(&dir, &mut server.0.core.gamerules);
        }
        // `MinecraftServer.createLevels` (`MinecraftServer`): a
        // new world (no `level.dat`, or `initialized` 0) gets its spawn from
        // `setInitialSpawn` before anything else loads or any player joins.
        // An existing world keeps the spawn its `level.dat` carries.
        if !server.overworld().world.level_dat.initialized {
            crate::world::initial_spawn::set_initial_spawn(&mut server);
        }
        // `WorldBorder` is `SavedData` (`WorldBorder.TYPE`): `applyInitialSettings`
        // runs at server start, so a saved border is live before the first player.
        for i in 0..server.0.worlds.levels.len() {
            let lid = server.0.worlds.levels[i].id;
            crate::world::border::load(&mut server, lid);
            // `WanderingTraderData` is `SavedData` too: the spawn counter
            // survives a restart (`wandering_trader.dat`).
            crate::gameplay::wandering_trader::load(&mut server, lid);
            // `TicketStorage` (`chunk_tickets.dat`): `/forceload`ed chunks
            // come back with their level (`prepareLevels`,
            // `MinecraftServer`).
            server.0.worlds.levels[i].load_chunk_tickets();
        }
        // Seed the simulation ticket snapshots (`DistanceManager
        // .runAllUpdates` at start): a level restored with `/forceload`ed
        // chunks and no player must answer `isEntityTicking` correctly before
        // the first tick.
        crate::gameplay::entities::refresh_ticket_levels(&mut server);
        crate::anticheat_bridge::sync_world_xray_encoders(&mut server);
        Ok(server)
    }

    /// Clientbound biome seed hash (`Login` / `Respawn`). Mixes in a per-boot random salt when
    /// `[anticheat] obfuscate_biome_seed = true` so seed-cracker mods cannot recover world seeds.
    pub fn client_seed_hash(&self) -> i64 {
        let base = self.overworld().world.level_dat.seed_hash;
        if self.0.services.anticheat.obfuscate_biome_seed {
            base ^ self.0.services.anticheat.seed_salt
        } else {
            base
        }
    }

    /// Install the game-mode hooks (Meetups) — refreshes `listen_mask`
    /// from the driver's `listens()` so hook call sites only build args
    /// for events with a listener.
    /// Install a [`GameHooks`] implementation directly (e.g. `PluginGame`, `NoopHooks`).
    pub fn set_game_hooks(&mut self, g: Box<dyn GameHooks>) {
        let mask = g.listens();
        self.0.services.base_listen_mask = mask;
        self.0.players.portal_trusted.clear();
        self.apply_listen_mask();
        self.0.services.game.set(g);
    }

    pub fn set_game(&mut self, g: Box<dyn GameMode>) {
        self.set_game_hooks(Box::new(crate::gameplay::LegacyGameModeAdapter(g)));
    }

    /// Publish the listen mask a guest window computed (`plugins::Plugins`).
    /// Combines cleanly with [`Self::set_native_listen_mask`] so dynamic WASM
    /// listener updates never clear active native addon hooks (and vice versa).
    pub fn set_listen_mask(&mut self, mask: crate::gameplay::EventMask) {
        self.0.services.base_listen_mask = mask;
        self.apply_listen_mask();
    }

    /// Publish the listen mask computed by loaded native addons.
    /// Combined via bitwise union with `base_listen_mask`.
    pub fn set_native_listen_mask(&mut self, mask: crate::gameplay::EventMask) {
        if self.0.services.native_listen_mask != mask {
            self.0.players.portal_trusted.clear();
        }
        self.0.services.native_listen_mask = mask;
        self.apply_listen_mask();
    }

    /// Record a new effective native `PlayerPortal` handler identity.
    ///
    /// The aggregate listen mask cannot express this change: a second
    /// native portal listener (or a swap of listeners) behind the already
    /// set `Portal` bit leaves `native_listen_mask` — and, when a WASM/mode
    /// listener also carries the bit, the combined mask — unchanged, so
    /// [`Self::set_native_listen_mask`] / [`Self::apply_listen_mask`] never
    /// fire. The native host therefore publishes a monotonic version per
    /// effective handler-set change; trust earned under the previous set
    /// (a trip some handler allowed) must not carry over to a set that may
    /// veto. Re-publishing the same version is the steady-state per-tick
    /// sync case and clears nothing.
    pub fn set_native_portal_handler_version(&mut self, version: u64) {
        if self.0.services.native_portal_handler_version != version {
            self.0.services.native_portal_handler_version = version;
            self.0.players.portal_trusted.clear();
        }
    }

    fn apply_listen_mask(&mut self) {
        use crate::gameplay::EventKind as K;
        let was = self.0.services.listen_mask;
        let mask = self.0.services.base_listen_mask | self.0.services.native_listen_mask;
        self.0.services.listen_mask = mask;
        if was != mask {
            self.0.players.portal_trusted.clear();
        }
        let capture = mask.has(K::EntityRemove);
        for level in &mut self.0.worlds.levels {
            level.entities.capture_removals(capture);
        }
        if mask.has(K::InventoryChanged) && !was.has(K::InventoryChanged) {
            self.0.players.inventory_baseline =
                self.0.players.players.iter().map(|(&eid, p)| (eid, p.inventory.slots.to_vec())).collect();
        }
        if mask.has(K::EnderChestChanged) && !was.has(K::EnderChestChanged) {
            self.0.players.ender_baseline =
                self.0.players.players.iter().map(|(&eid, p)| (eid, p.ender_items.to_vec())).collect();
        }
    }

    /// Fresh gameplay RNG — the one source for every server-side draw that
    /// is not a port-exact vanilla stream (mob AI jitter, damage rolls,
    /// loot, projectile spread, sound pitch). Stream `n` derives from
    /// `rng_seed` (or boot entropy when unset), so a seeded server replays
    /// the exact same sequence of draws. `&self` + the counter `Cell` keep
    /// it callable in the middle of split-borrowed code.
    pub fn game_rng(&self) -> mc_random::GameRng {
        let index = self.0.core.rng_counter.get();
        self.0.core.rng_counter.set(index.wrapping_add(1));
        mc_random::GameRng::stream(self.0.core.rng_base, index)
    }

    /// `Level.soundSeedGenerator.nextLong()` (`Level`): the seed each sound packet
    /// carries, one fresh draw per sound. It is its own stream, salted off `rng_base`, so it neither moves
    /// nor is moved by the `game_rng()` stream or the per-entity streams the parity harnesses compare.
    pub fn next_sound_seed(&self) -> i64 {
        const SOUND_SEED_SALT: u64 = 0x534F_554E_4453_4544;
        let index = self.0.core.sound_seed_counter.get();
        self.0.core.sound_seed_counter.set(index.wrapping_add(1));
        mc_random::GameRng::stream(self.0.core.rng_base ^ SOUND_SEED_SALT, index).next_u64() as i64
    }

    /// Test-support: pin the shared game-rng stream position to 0 so a
    /// measured window replays from the same index regardless of how many
    /// draws load-timed async chunk/entity IO made during setup. Under
    /// `cargo test --workspace` on a loaded box those draws slide the
    /// counter, which slid a summoned mob's AI stream off the vanilla window
    /// and flaked the walk-speed probe. Production never calls this.
    ///
    /// Also restarts the per-ENTITY stream counter when
    /// [`crate::gameplay::entities::pin_entity_streams`] has armed it (a
    /// no-op otherwise), so the entities a measured window spawns replay the
    /// same `Entity.random` streams whatever eids boot handed out — the
    /// counter and the id are the two halves of the same lottery.
    pub fn reset_game_rng(&mut self) {
        self.0.core.rng_counter.set(0);
        crate::gameplay::entities::reset_entity_stream_counter();
    }

    /// Resolved game-rng base seed (the level seeds derive from it too) —
    /// for subsystems that seed their own long-lived RNG at boot.
    pub fn rng_base(&self) -> u64 {
        self.0.core.rng_base
    }

    pub fn request_stop(&mut self) {
        self.0.core.stopping.store(true, Ordering::Relaxed);
        // Wake the net runtime: `main`'s `block_on` selects on this token —
        // without it the listeners keep accepting and the process lingers
        // after the tick thread exits.
        self.0.services.net.cancel.cancel();
    }

    /// ms since server start.
    pub fn millis(&self) -> i64 {
        self.0.core.millis_base.elapsed().as_millis() as i64
    }

    /// Find a player's entity id by name, case-insensitively
    /// (`PlayerList.getPlayerByName`, `PlayerList`). The index
    /// keeps every case-variant session until its own eid leaves.
    pub fn find_player(&self, name: &str) -> Option<i32> {
        name_index_eid(&self.0.players.player_name_index, name).filter(|eid| {
            self.0.players.players
                .get(eid)
                .is_some_and(|p| p.identity.name.eq_ignore_ascii_case(name))
        })
    }

    /// `Entity.getUUID()` → its live eid, across the online players and every
    /// level's entity store.
    ///
    /// One shared resolver for command arguments (`EntitySelectorParser`'s
    /// `parseNameOrUUID`, `EntitySelectorParser`: the argument is
    /// tried as a UUID FIRST and only then as a player name) and for the
    /// gameplay paths that already had their own copy (`advancements`,
    /// `spectator`). Deliberately not indexed: the callers are command
    /// dispatches and one-off event lookups, never a tick loop, and an index
    /// would have to be invalidated on every entity add/remove to stay honest.
    pub fn find_entity_by_uuid(&self, uuid: uuid::Uuid) -> Option<i32> {
        if let Some((eid, _)) = self.0.players.players.iter().find(|(_, p)| p.identity.uuid == uuid) {
            return Some(*eid);
        }
        for level in &self.0.worlds.levels {
            if let Some(e) = level.entities.iter().find(|e| e.uuid == uuid && !e.removed) {
                return Some(e.eid);
            }
        }
        None
    }

    /// `PlayerList.sendPlayerPermissionLevel` (`PlayerList`,
    /// `PlayerList`): EntityEvent 24..28 for levels 0..4, then the
    /// filtered command tree (`Commands.sendCommands` → `fillUsableCommands`).
    ///
    /// During `run_command` the dispatcher is swapped for an empty placeholder;
    /// those calls queue a resend that `flush_permission_levels` delivers after
    /// the real tree is restored.
    pub fn send_permission_level(&mut self, eid: i32) {
        if self.commands().is_placeholder() {
            if !self.0.players.pending_permission.contains(&eid) {
                self.0.players.pending_permission.push(eid);
            }
            return;
        }
        if let Some(p) = self.0.players.players.get(&eid) {
            self.emit_permission_level(p);
        }
    }

    fn flush_permission_levels(&mut self) {
        let pending = std::mem::take(&mut self.0.players.pending_permission);
        for eid in pending {
            self.send_permission_level(eid);
        }
    }

    /// Add (`hidden`) or remove the hidden command paths `paths` of the player `eid`
    /// (`commands.hide-node` / `show-node`). The tree is resent once, and only when the set
    /// changed. Empty paths are skipped; an unknown player is a no-op.
    ///
    /// The resend goes through `send_permission_level`, so a change made while `run_command`
    /// holds the placeholder dispatcher (a guest's hide during a command) is delivered after the
    /// real tree is restored, instead of sending the empty placeholder tree. The level event
    /// repeats the unchanged level, which the client ignores.
    pub fn set_command_hidden(&mut self, eid: i32, paths: &[String], hidden: bool) {
        let Some(p) = self.0.players.players.get_mut(&eid) else { return };
        let mut changed = false;
        for path in paths {
            let words: Vec<String> = path.split_whitespace().map(str::to_string).collect();
            if words.is_empty() {
                continue;
            }
            match (hidden, p.hidden_command_paths.iter().position(|w| *w == words)) {
                (true, None) => {
                    p.hidden_command_paths.push(words);
                    changed = true;
                }
                (false, Some(i)) => {
                    p.hidden_command_paths.swap_remove(i);
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            self.send_permission_level(eid);
        }
    }

    pub(crate) fn send_update_recipes(&self, player: &Player) {
        // Cache the pre-framed packet per (compression threshold, recipe
        // generation) so join storms and `/reload` broadcasts send 0-copy
        // `Bytes` while `/reload` and plugin recipe changes invalidate it
        // immediately.
        if player.conn.is_bedrock() {
            player.conn.send(up::UpdateRecipes::ID, &beichen_menu::recipebook::update_recipes_packet());
            return;
        }
        let threshold = player.conn.threshold();
        let recipe_gen = beichen_menu::recipes::generation();
        thread_local! {
            static RECIPES_FRAME_CACHE: std::cell::RefCell<Option<(Option<usize>, u64, Bytes)>> =
                const { std::cell::RefCell::new(None) };
        }
        let frame = RECIPES_FRAME_CACHE.with(|c| {
            let mut slot = c.borrow_mut();
            if let Some((cached_th, cached_gen, ref bytes)) = *slot
                && cached_th == threshold
                && cached_gen == recipe_gen
            {
                return bytes.clone();
            }
            let pkt = beichen_menu::recipebook::update_recipes_packet();
            let encoded = crate::net::frame_fill(
                up::UpdateRecipes::ID,
                |b| pkt.encode(b),
                threshold,
            );
            *slot = Some((threshold, recipe_gen, encoded.clone()));
            encoded
        });
        player.conn.send_frame(&frame);
    }

    pub(crate) fn emit_permission_level(&self, player: &Player) {
        let level = player.op_level.min(4);
        player.conn.send(wp::EntityEvent::ID, &wp::EntityEvent {
            entity_id: player.eid,
            event_id: mc_data::entity_event::PERMISSION_LEVEL_ALL + level,
        });
        self.send_command_tree(player);
    }

    /// The `Commands` packet for one viewer: the dispatcher tree for its op level and permissions, without the
    /// nodes it hid (`commands.hide-node` / `hide-nodes`, which a guest sets per viewer).
    /// ET2: caches pre-framed `Bytes` keyed by `Dispatcher::wire_fingerprint_for_player` so
    /// 25-bot join storms frame the command tree once per distinct visibility profile.
    pub fn send_command_tree(&self, player: &Player) {
        if player.conn.is_bedrock() {
            let (nodes, root) = self.commands().wire_nodes_for_player(player);
            let (nodes, root) = crate::command::viewer_hide::prune(nodes, root, &player.hidden_command_paths);
            player.conn.send(up::Commands::ID, &up::Commands { entries: nodes, root_index: root });
            return;
        }
        let threshold = player.conn.threshold();
        let fp = self.commands().wire_fingerprint_for_player(player, threshold);
        thread_local! {
            static COMMANDS_FRAME_CACHE: std::cell::RefCell<Vec<(u64, Bytes)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let cached = COMMANDS_FRAME_CACHE.with(|c| {
            c.borrow().iter().find(|(k, _)| *k == fp).map(|(_, b)| b.clone())
        });
        if let Some(frame) = cached {
            player.conn.send_frame(&frame);
            return;
        }
        let (nodes, root) = self.commands().wire_nodes_for_player(player);
        let (nodes, root) = crate::command::viewer_hide::prune(nodes, root, &player.hidden_command_paths);
        let frame = crate::net::frame_fill(
            up::Commands::ID,
            |b| up::Commands { entries: nodes, root_index: root }.encode(b),
            threshold,
        );
        COMMANDS_FRAME_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.len() >= 16 {
                cache.remove(0);
            }
            cache.push((fp, frame.clone()));
        });
        player.conn.send_frame(&frame);
    }

    /// `give` an item (adds to inventory + syncs).
    pub fn give_item(&mut self, player_id: i32, item_name: &str, count: i32) -> anyhow::Result<()> {
        self.give_item_stack(player_id, item_name, count, Default::default()).map(|_| ())
    }

    /// `GiveCommand.giveItem` (`GiveCommand`) for one player,
    /// with a pre-built component patch (`item[components]` syntax).
    ///
    /// The requested count is handed over as `min(maxStackSize, remaining)`
    /// stacks (`GiveCommand`), so a max-stack-1 item lands in as
    /// many slots as its count. A stack that fits is announced the vanilla
    /// way (`GiveCommand`): a fake, never-picked-up `ItemEntity`
    /// (`makeFakeItem`, `ItemEntity`) is dropped at the player
    /// so the client plays the pickup, `ITEM_PICKUP` is broadcast at the
    /// player, and `containerMenu.broadcastChanges()` sends the changed
    /// slots as `ContainerSetSlot`. A stack the inventory cannot take is
    /// dropped as a real item with no pickup delay, targeted at the player
    /// (`GiveCommand`).
    ///
    /// Returns the prototype (`input.createItemStack(1)`) so the command can
    /// name the item in its reply.
    pub fn give_item_stack(
        &mut self,
        player_id: i32,
        item_name: &str,
        count: i32,
        patch: mc_protocol::item::DataComponentPatch,
    ) -> anyhow::Result<mc_protocol::item::ItemStack> {
        let name = if item_name.contains(':') { item_name.to_string() } else { format!("minecraft:{item_name}") };
        let item = mc_data::item::Item::from_name(&name).ok_or_else(|| anyhow::anyhow!("unknown item {name}"))?;
        let prototype = mc_protocol::item::ItemStack { item, count: 1, patch: patch.clone() };
        // `GiveCommand.giveItem` (`GiveCommand`): the limit is
        // `prototype.getMaxStackSize() * 100`, read through the patched
        // `max_stack_size` component (`ItemStack.getMaxStackSize`,
        // ItemStack), and the failure names the item.
        let max = crate::menu::max_stack_size(&prototype).max(1);
        let max_allowed = max * 100;
        if count > max_allowed {
            let item_name = crate::command::item_cmds::item_display_name(&prototype).to_plain();
            return Err(anyhow::anyhow!(crate::command::lang_msg(
                "commands.give.failed.toomanyitems",
                &[&max_allowed.to_string(), &item_name],
            )));
        }
        let mut remaining = count.max(1);
        while remaining > 0 {
            let size = remaining.min(max);
            remaining -= size;
            let copy = mc_protocol::item::ItemStack { item, count: size, patch: patch.clone() };
            let (leftover, pos, uuid) = {
                let p = self.0.players.players.get_mut(&player_id).ok_or_else(|| anyhow::anyhow!("player gone"))?;
                let leftover = p.inventory.add(copy);
                (leftover, p.pos, p.identity.uuid)
            };
            match leftover {
                None => {
                    // `player.drop(prototype.copy(), false)` + `makeFakeItem()`:
                    // never picked up, and `age = lifespan - 1` so the entity is
                    // discarded on its next tick (`ItemEntity`;
                    // vanilla's lifespan is 6000, Paper's is the world's
                    // `item-despawn-rate`, which `tick_item` also reads). A fixed
                    // 5999 left a never-pickup ghost item for 3000 ticks under
                    // the arena profile's 9000 (playtest 2026-11-13).
                    // `setNeverPickUp` is pickup delay `32767`.
                    let lifespan = self.entity_knobs(player_id).spigot.item_despawn_rate;
                    if let Some(eid) = crate::gameplay::entities::drop_item(self, player_id, prototype.clone(), false, 32767) {
                        if let Some(e) = self.entity_of_mut(eid) {
                            if let EntData::Item { age, .. } = &mut e.data {
                                *age = lifespan - 1;
                            }
                        }
                    }
                    // `level.playSound(null, ..., ITEM_PICKUP, PLAYERS, 0.2F, pitch)`
                    // with `pitch = ((nextFloat - nextFloat) * 0.7F + 1.0F) * 2.0F`
                    // (`GiveCommand`). Vanilla draws from the
                    // player's unseeded `RandomSource`; these draws are seeded
                    // from the tick and the player id.
                    let mut rng = mc_random::RandomSource::create(self.0.core.tick_count as i64 ^ (i64::from(player_id) << 32));
                    let pitch = ((rng.next_float() - rng.next_float()) * 0.7_f32 + 1.0) * 2.0_f32;
                    crate::gameplay::entities::broadcast_sound(self, self.player_level(player_id), "minecraft:entity.item.pickup", pos, SoundSource::Players, 0.2, pitch);
                    // `player.containerMenu.broadcastChanges()` (`GiveCommand`).
                    crate::gameplay::inventory::broadcast_current_menu(self, player_id);
                }
                Some(left) => {
                    // `player.drop(copyToDrop, false)` + `setNoPickUpDelay()` +
                    // `setTarget(player.getUUID())` (`GiveCommand`).
                    if let Some(eid) = crate::gameplay::entities::drop_item(self, player_id, left, false, 0) {
                        if let Some(e) = self.entity_of_mut(eid) {
                            if let EntData::Item { target, .. } = &mut e.data {
                                *target = Some(uuid);
                            }
                        }
                    }
                }
            }
        }
        Ok(prototype)
    }

    /// `Player.teleportTo` → resync + send `player_position` (await ack).
    /// Destinations clamp to world bounds (vanilla `clampHorizontal` /
    /// `clampVertical`, PacketUtils) — unclamped RCON/extreme
    /// coordinates would poison the move-validation anchors (`first_good` /
    /// `last_good`), making every later legit move look absurdly large.
    pub fn teleport_player(&mut self, id: i32, to: crate::level::LevelId, pos: Vec3, y_rot: f32, x_rot: f32) {
        self.teleport_player_with(id, to, pos, y_rot, x_rot, 0)
    }

    /// [`teleport_player`] with the `player_position` relative mask.
    ///
    /// `/teleport` builds it from the destination's own `~` markers and, for a
    /// call with no rotation argument, always adds `Relative.ROTATION`
    /// (`TeleportCommand.getRelatives`, `TeleportCommand`);
    /// `Mob.teleportTo` uses `Relative.union(DELTA, ROTATION)`
    /// (`ServerPlayer`). Everything else that goes through the plain
    /// `teleport(x, y, z, yRot, xRot)` overload passes an EMPTY set
    /// (`ServerGamePacketListenerImpl`).
    ///
    /// `y_rot`/`x_rot` are the DESTINATION in vanilla's relative form
    /// (`ServerGamePacketListenerImpl.teleport(PositionMoveRotation, Set<Relative>)`): under `Y_ROT`/`X_ROT`
    /// they are deltas from the player's current rotation. The server state takes
    /// `PositionMoveRotation.calculateAbsolute` (`PositionMoveRotation`: yaw = current + delta,
    /// pitch = clamp(current + delta, -90, 90)) and the packet carries the destination verbatim, so a
    /// `/teleport` without rotation (0, 0 under `Relative.ROTATION`) and an ender pearl leave the client
    /// its own rotation. `pos` is always absolute: no caller sets `X`/`Y`/`Z`.
    pub fn teleport_player_with(
        &mut self,
        id: i32,
        to: crate::level::LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    ) {
        // `ServerPlayer.teleport` (`ServerPlayer`) / `Entity.teleport` (`Entity`):
        // `if (!transition.asPassenger()) this.removeVehicle()`. A riding player leaves the seat before the
        // destination is written; `tick_riders` would otherwise re-seat it on the next tick (same level) or
        // seat it at old-dimension coordinates (cross-level). A rider moved WITH its vehicle takes the
        // vehicle's own transition (`calculatePassengerTransition`) and never reaches this entry.
        if self.0.players.players.get(&id).is_some_and(|p| p.vehicle.is_some()) {
            crate::gameplay::passengers::detach(self, id);
            crate::anticheat_bridge::on_mount_change(self, id);
        }
        self.teleport_player_keeping_seat(id, to, pos, y_rot, x_rot, relatives);
    }

    /// [`Self::teleport_player_with`] without `removeVehicle`: the connection teleport `ServerPlayer.startRiding`
    /// sends to seat a new rider (`ServerPlayer`), where the vehicle link was just made.
    pub(crate) fn teleport_player_keeping_seat(
        &mut self,
        id: i32,
        to: crate::level::LevelId,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    ) {
        use mc_protocol::packets::play_clientbound_world::Relatives;
        // A NaN destination would be stored as the position and both move-check anchors (`p.pos`, `first_good`, `last_good`),
        // sent to the client, and saved: the player could never move again and would be kicked on every rejoin.
        let Some(pos) = clamp_teleport_pos(pos) else { return };
        // `ServerPlayer.teleport` wakes a sleeper first (`ServerPlayer`).
        if self.0.players.players.get(&id).is_some_and(|p| p.sleeping_pos.is_some()) {
            crate::gameplay::sleep::stop_sleeping(self, id);
        }
        self.mob_ai_players_changed();
        let Some(p) = self.0.players.players.get_mut(&id) else { return };
        // `Entity.teleportSetPosition` stores the rotation through `setYRot` / `setXRot`, which discard a non-finite value
        // (`Entity`). A command rotation can overflow to infinity (`/tp @s ~ ~ ~ 0 1e39`, then
        // `wrapDegrees` makes it NaN), so the destination angle is replaced by "no change" before it is stored or sent:
        // the current rotation when absolute, a zero delta when relative.
        let y_rot_relative = relatives & Relatives::Y_ROT != 0;
        let x_rot_relative = relatives & Relatives::X_ROT != 0;
        let y_rot = if y_rot.is_finite() { y_rot } else if y_rot_relative { 0.0 } else { p.y_rot };
        let x_rot = if x_rot.is_finite() { x_rot } else if x_rot_relative { 0.0 } else { p.x_rot };
        let mut abs_y_rot = if y_rot_relative { p.y_rot + y_rot } else { y_rot };
        let mut packet_y_rot = y_rot;
        // A finite relative sum can still overflow `f32`.
        if !abs_y_rot.is_finite() {
            abs_y_rot = p.y_rot;
            packet_y_rot = if y_rot_relative { 0.0 } else { p.y_rot };
        }
        let (abs_x_rot, packet_x_rot) = if x_rot_relative {
            let sum = p.x_rot + x_rot;
            if sum.is_finite() {
                (sum.clamp(-90.0, 90.0), x_rot)
            } else {
                (p.x_rot, 0.0)
            }
        } else {
            let clamped = x_rot.clamp(-90.0, 90.0);
            (clamped, clamped)
        };
        // Cross-level moves queue for `CROSS_LEVEL` (Phase 10 runs the
        // real dimension-change sequence there); same-level falls through.
        let dest_chunk = ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4);
        if to != p.level {
            self.0.effects.cross_level.push(crate::level::CrossLevelOp::MovePlayer {
                eid: id,
                to,
                pos,
                yaw: abs_y_rot,
                pitch: abs_x_rot,
            });
            self.prewarm_landing_ring(to, dest_chunk, 2);
            crate::bedrock_play::cancel_or_clear_bedrock_use(self, id, true);
            crate::gameplay::inventory::restore_bedrock_virtual_gui_blocks(&mut self.0, id);
            crate::anticheat_bridge::on_dimension_change(self, id, pos, false);
            return;
        }
        // Teleports reset fall distance (vanilla `Entity.teleportTo` → fall
        // reset; RCON /tp must not bank fall damage for the next landing).
        p.fall_distance = 0.0;
        p.last_fall_distance = 0.0;
        p.pos = pos;
        p.step_contact_dy = 0.0;
        p.y_rot = abs_y_rot;
        p.x_rot = abs_x_rot;
        let center_moved = dest_chunk != p.view.center;
        let p_conn = p.conn.clone();
        // Pre-warm the r<=2 landing ring on the async load + high-priority CPU
        // framing pools immediately so teleports and 50-player UHC scatters do
        // not wait for next tick's view diff before starting destination frames.
        self.prewarm_landing_ring(to, dest_chunk, 2);
        if center_moved && !p_conn.is_bedrock() {
            // Re-center the client's chunk cache immediately on teleport instead
            // of waiting for next tick's `PlayersTick` view diff.
            p_conn.send(wp::SetChunkCacheCenter::ID, &wp::SetChunkCacheCenter { x: dest_chunk.x, z: dest_chunk.z });
        }
        self.send_connection_teleport_with(id, pos, packet_y_rot, packet_x_rot, relatives);
        // `Entity.setPos` → `levelCallback.onMove` (`Entity`):
        // a teleport is a move for the waypoint manager too.
        crate::gameplay::waypoints::on_move(self, id);
    }

    /// Asynchronously pre-warm the landing chunk ring (`radius` around `center`)
    /// by queuing async chunk loads for cold chunks and high-priority CPU framing
    /// jobs for already-resident chunks.
    pub fn prewarm_landing_ring(&mut self, level: crate::level::LevelId, center: ChunkPos, radius: i32) {
        let Some(lv) = self.0.worlds.levels.get_mut(level.0 as usize) else {
            return;
        };
        let threshold = (self.0.core.config.compression_threshold >= 0)
            .then_some(self.0.core.config.compression_threshold as usize);
        let world = &mut lv.world;
        // Spiral / ring order (r = 0, 1, ..., radius) so the exact landing chunk
        // hits the high-priority framing queue first.
        for r in 0..=radius {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dz.abs()) != r {
                        continue;
                    }
                    let cp = ChunkPos::new(center.x + dx, center.z + dz);
                    if world.is_loaded(cp) {
                        let _ = world.framed_probe_with_priority(cp, threshold, true);
                    } else {
                        let prio = beichen_world::chunkio::LoadPriority::for_distance(center, cp);
                        world.request_load_with_priority(cp, prio);
                    }
                }
            }
        }
        self.flush_poi_prefetches(level);
    }

    /// Test seam: the `player_position` send with an explicit relative mask,
    /// i.e. what `/teleport` and `PlayerList.respawn` put on the wire. Used by
    /// `testkit/tests/p1_packet_parity.rs`, which pins the mask itself (the
    /// command's source-level routing is a separate concern).
    /// The relative mask the last teleport to this player carried — what
    /// `player_position` put on the wire.
    pub fn teleport_mask_for_test(&self, id: i32) -> i32 {
        self.0.players.players.get(&id).map(|p| p.last_teleport_relatives).unwrap_or(-1)
    }

    pub fn teleport_with_relatives_for_test(&mut self, id: i32, pos: mc_data::math::Vec3, relatives: i32) -> i32 {
        let (y_rot, x_rot) = self
            .players.players
            .get(&id)
            .map(|p| (p.y_rot, p.x_rot))
            .unwrap_or((0.0, 0.0));
        self.send_connection_teleport_with(id, pos, y_rot, x_rot, relatives);
        relatives
    }

    /// Test seam: `Level.destroyBlockProgress(id, pos, stage)`
    /// (`ServerLevel`) — the crack-overlay broadcast, without a
    /// packet or a mining session. Used by
    /// `testkit/tests/p1_packet_parity.rs` to pin "the breaker never receives
    /// it, every other player within 32 blocks does".
    pub fn gameplay_break_stage_for_test(&mut self, id: i32, pos: mc_data::math::BlockPos, stage: i32) {
        crate::gameplay::blocks::send_destroy_stage(self, id, pos, stage);
    }

    /// Test seam: `ServerboundUseItemPacket`'s handled effect — start a use of
    /// the held stack (`ServerGamePacketListenerImpl.handleUseItem`,
    /// ).
    pub fn gameplay_use_item_for_test(&mut self, eid: i32) -> bool {
        crate::gameplay::health::start_using_item(self, eid, 0)
    }

    /// Test seam: `LivingEntity.completeUsingItem` — the finish
    /// half of the eat path, which is where the slot sync and the health gate
    /// live.
    pub fn gameplay_finish_use_for_test(&mut self, eid: i32) {
        crate::gameplay::items::complete_use(self, eid);
    }

    /// `ServerGamePacketListenerImpl.teleport(x, y, z, yRot, xRot)` for a player
    /// already placed at `pos`: zero the delta, arm the confirmation
    /// (`awaitingPositionFromClient`), send `PlayerPosition` and rebase the tracker.
    pub(crate) fn send_connection_teleport(&mut self, id: i32, pos: Vec3, y_rot: f32, x_rot: f32) {
        self.send_connection_teleport_with(id, pos, y_rot, x_rot, 0)
    }

    /// [`send_connection_teleport`] with an explicit `Relatives` mask.
    ///
    /// `ServerGamePacketListenerImpl.teleport(PositionMoveRotation, Set<Relative>)`
    /// (`ServerGamePacketListenerImpl`) puts the caller's relative
    /// set on the wire verbatim: `/teleport` without a rotation argument sends
    /// `Relative.ROTATION` = X_ROT|Y_ROT = 24
    /// (`TeleportCommand.getRelatives`, `TeleportCommand`), and
    /// `PlayerList.respawn` uses the 5-argument overload, which passes
    /// `Collections.emptySet()` (`PlayerList`).
    pub(crate) fn send_connection_teleport_with(
        &mut self,
        id: i32,
        pos: Vec3,
        y_rot: f32,
        x_rot: f32,
        relatives: i32,
    ) {
        let Some(p) = self.0.players.players.get_mut(&id) else { return };
        // `Entity.teleportSetPosition` sets the rotation (`Entity`); a relative teleport already set its
        // absolute one in the caller.
        if relatives == 0 {
            p.y_rot = y_rot;
            p.x_rot = x_rot;
        }
        p.delta = Vec3::default();
        // `Entity.teleportSetPosition` (`Entity`) moves the player at the command itself;
        // the client's accept (`handleAcceptTeleportPacket`) only confirms it. So the block
        // effects of the next tick (`BasePressurePlateBlock.entityInside` and the rest) see the new place,
        // not the old one until the ACK arrives. `awaiting_pos` still gates the client's own moves.
        if p.pos.x != pos.x || p.pos.z != pos.z {
            self.0.worlds
                .mob_ai
                .get_mut::<crate::gameplay::mobs::MobAiScratch>()
                .expect("MobAiScratch installed")
                .players_changed();
        }
        let p_level = p.level;
        p.pos = pos;
        p.step_contact_dy = 0.0;
        p.awaiting_pos = Some(pos);
        p.awaiting_teleport += 1;
        if p.awaiting_teleport == i32::MAX {
            p.awaiting_teleport = 0;
        }
        self.0.services.anticheat
            .engine
            .push_teleport(beichen_anticheat::PlayerId(id as u64), pos);
        p.awaiting_teleport_time = self.0.core.tick_count;
        p.first_good = pos;
        p.last_good = pos;
        p.last_teleport_relatives = relatives;
        let conn = p.conn.clone();
        let tid = p.awaiting_teleport;
        self.0.sync_waypoint_transmitter_pos(p_level, id, pos);
        conn.send(wp::PlayerPosition::ID, &wp::PlayerPosition {
            teleport_id: tid,
            change: wp::PositionMoveRotation { pos, delta: Vec3::default(), y_rot, x_rot },
            relatives: wp::Relatives(relatives),
        });
        // Update tracker position base so deltas stay sane after teleport.
        if let Some(tr) = self.0.players.tracker.tracked.get_mut(&id) {
            tr.codec.set_base(pos);
            tr.teleport_delay = 401; // force EntityPositionSync next send
        }
        self.check_chunk_crossing(id);
    }

    /// `ServerPlayer.setGameMode` (`ServerPlayer`): the mode
    /// moves through `ServerPlayerGameMode.changeGameModeForPlayer`
    /// (`ServerPlayerGameMode`), the `CHANGE_GAME_MODE` event goes
    /// out, the spectator edges run (`removeEntitiesOnShoulder`,
    /// `stopRiding`, `stopUsingItem`, `stopLocationBasedEffects` in; or
    /// `setCamera(this)` + `runLocationChangedEffects` out), then
    /// `onUpdateAbilities` resends the abilities packet and
    /// `updateInvisibilityStatus` flips shared-flags bit 5 in BOTH
    /// directions — a leaving spectator becomes visible again, which the
    /// old bit-set-only path never did.
    pub fn set_gamemode(&mut self, id: i32, mode: i32) {
        let Some(p) = self.0.players.players.get(&id) else { return };
        if p.gamemode == mode {
            return;
        }
        let was_spectator = p.gamemode == crate::player::GAMEMODE_SPECTATOR;
        // `changeGameModeForPlayer` (`ServerPlayerGameMode`): a
        // flying player grounded by `isInRangeOfGround`
        // (`ServerPlayerGameMode`) loses `abilities.flying` when
        // the new mode is not spectator — the spectator who was hovering a
        // metre up in creative keeps flying out of habit, while the one who
        // landed mid-swap walks again. Computed BEFORE `setGameModeForPlayer`
        // rewrites the abilities, like vanilla's ordering inside
        // `changeGameModeForPlayer`.
        let in_range_of_ground = {
            let (pos, level, pose, scale) = {
                let p = self.0.players.players.get(&id).unwrap();
                (p.pos, p.level, p.pose, p.scale())
            };
            let aabb = crate::player::movement::player_box_scaled(pose, pos, scale);
            // `collectAllColliders(player, level, aabb)` — the entity
            // colliders are gathered first since that pass needs `&mut
            // Server` (the mob snapshot), then the block half runs against
            // the level's world.
            let mut clip_colliders: Vec<mc_data::math::Aabb> = Vec::new();
            crate::gameplay::mobs::player_entity_colliders(
                self, level, id, aabb, &mut clip_colliders,
            );
            let clipping = {
                let getter = crate::entity::store::PhysicsWorld { world: &self.level(level).world };
                mc_physics::box_collides(aabb, &getter, &clip_colliders, None)
            };
            if clipping {
                false
            } else {
                // `getAvailableSpaceBelow(1.0) < 1.0` (`Entity`)
                // — one metre of air below the feet is "in range of ground".
                let below = mc_data::math::Aabb::new(
                    aabb.min_x,
                    aabb.min_y - 1.0,
                    aabb.min_z,
                    aabb.max_x,
                    aabb.min_y,
                    aabb.max_z,
                );
                let mut below_colliders: Vec<mc_data::math::Aabb> = Vec::new();
                crate::gameplay::mobs::player_entity_colliders(
                    self, level, id, below, &mut below_colliders,
                );
                let getter = crate::entity::store::PhysicsWorld { world: &self.level(level).world };
                mc_physics::box_collides(below, &getter, &below_colliders, None)
            }
        };
        let Some(p) = self.0.players.players.get_mut(&id) else { return };
        // `changeGameModeForPlayer` (`ServerPlayerGameMode`):
        // `setGameModeForPlayer` rewrites the mode + abilities
        // (`GameType.updatePlayerAbilities`, `GameType`), so a
        // plugin's `setAllowFlight` does not outlive the change.
        p.previous_gamemode = Some(p.gamemode);
        p.gamemode = mode;
        p.may_fly = None;
        if mode != crate::player::GAMEMODE_SPECTATOR && p.is_flying && in_range_of_ground {
            p.is_flying = false;
        }
        // `onUpdateAbilities` #1 (`ServerPlayerGameMode`): the mode
        // change flushes abilities immediately, BEFORE the player-info
        // broadcast — packet order on the wire is abilities → player_info
        // → game_event → abilities (verified against the 26.3 oracle).
        p.update_abilities();
        // `broadcastAll(ClientboundPlayerInfoUpdatePacket UPDATE_GAME_MODE)`
        // (`ServerPlayerGameMode`). `updateSleepingPlayerList`
        //  has no counterpart to send — the level's player list is
        // maintained by the sleep/damage passes.
        let entry = wp::PlayerInfoEntry {
            profile_id: p.identity.uuid,
            profile: None,
            chat_session: None,
            game_mode: Some(wp::GameType(mode)),
            listed: None,
            latency: None,
            display_name: None,
            show_hat: None,
            list_order: None,
        };
        self.0.sync_waypoint_transmitter(id);
        let mut body = Vec::with_capacity(32);
        wp::PlayerInfoUpdate {
            actions: vec![wp::PlayerInfoAction::UpdateGameMode],
            entries: vec![entry],
        }
        .encode(&mut body);
        self.broadcast_about(id, wp::PlayerInfoUpdate::ID, Bytes::from(body));
        // `ClientboundGameEventPacket CHANGE_GAME_MODE`
        // (`ServerPlayer`), sent to the subject only.
        if let Some(p) = self.0.players.players.get_mut(&id) {
            p.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 3, param: mode as f32 });
        }
        crate::anticheat_bridge::on_gamemode_change(self, id);
        // The spectator edges (`ServerPlayer`).
        if mode == crate::player::GAMEMODE_SPECTATOR {
            // `removeEntitiesOnShoulder` — a parrot riding in pops back out.
            crate::gameplay::shoulder::remove_entities_on_shoulder(self, id);
            // `stopRiding` → `removeVehicle` (`Entity,
            // 2569-2574`): link drop + `SetPassengers`, no repositioning —
            // a spectator does not need a dismount spot.
            crate::gameplay::passengers::detach(self, id);
            // `stopUsingItem`.
            crate::gameplay::health::stop_using_item(self, id);
            // `EnchantmentHelper.stopLocationBasedEffects`
            // (`EnchantmentHelper`).
            crate::gameplay::enchant_effects::stop_location_based_effects(self, id);
        } else {
            // `setCamera(this)` — a spectating target that left spectator
            // sees through its own eyes again (`SetCamera` with the
            // player's own id; `ServerPlayer.setCamera`).
            crate::gameplay::spectator::set_camera(self, id, None);
            if was_spectator {
                // `runLocationChangedEffects` — soul speed and friends come
                // back on the way out (`EnchantmentHelper`).
                crate::gameplay::enchant_effects::run_location_changed_effects(self, id);
            }
        }
        // `onUpdateAbilities` #2 + `updateEffectVisibility`
        // (`ServerPlayer`) — vanilla sends the abilities
        // packet a second time after the spectator edges, then marks the
        // dirty metadata (the spectator edge's `setInvisible(true)` rides
        // this same tick's `sendDirtyEntityData`).
        if let Some(p) = self.0.players.players.get_mut(&id) {
            p.update_abilities();
        }
        crate::gameplay::health::update_invisibility_status(self, id);
        // `ServerPlayer.updatePlayerAttributes` (`ServerPlayer`,
        // called from `doTick` each tick) — the creative block/entity
        // interaction-range modifiers ride the same tick's attribute flush
        // when the mode turns creative, and leave it when it does not.
        crate::gameplay::health::refresh_attributes(self, id);
        // Vanilla does NOT re-evaluate entity pairing on a mode edge:
        // `ChunkMap.TrackedEntity.updatePlayer` re-runs `broadcastToPlayer`
        // only when a mover crosses a section (`ChunkMap.move`,
        // `ChunkMap`), so a fresh spectator stays tracked —
        // hidden by the invisible flag, unpaired on the next real move.
        // Marking dirty here produced a non-vanilla remove_entity/spawn
        // churn (and a self-spawn on the subject's own conn).
        // `PlayerGameModeChangeEvent` (MONITOR) — the UHC host-spectate-return
        // tracker arms on this edge; every other mode ignores it (default).
        if self.0.services.listen_mask.has(crate::gameplay::EventKind::GameModeChange) {
            let mut g = self.0.services.game.take();
            if let Some(g) = g.as_mut() {
                g.on_gamemode_change(self, id, mode);
            }
            self.0.services.game = g;
        }
    }

    /// `HealthScore` edge for one player (`health::tick_player`, which runs the
    /// rounded-health compare for every player each tick). The mode takes the
    /// hook only when it listens (meetups, while the health objectives show).
    pub fn notify_health_score(&mut self, eid: i32, score: i32) {
        if !self.0.services.listen_mask.has(crate::gameplay::EventKind::HealthScore) {
            return;
        }
        let mut g = self.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_health_score(self, eid, score);
        }
        self.0.services.game = g;
    }

    /// Broadcast a system chat line (unsigned).
    pub fn broadcast_chat(&self, text: &str) {
        self.broadcast_system_chat(mc_protocol::text::Text::literal(text));
    }
    /// `ClientboundSystemChatPacket` to everyone.
    pub fn broadcast_system_chat(&self, content: mc_protocol::text::Text) {
        let mut body = Vec::with_capacity(64);
        up::SystemChat { content, overlay: false }.encode(&mut body);
        self.broadcast_raw(up::SystemChat::ID, Bytes::from(body));
    }

    /// Encode `id|payload` once into `Bytes` and send to every connection.
    /// Framing (length + zlib) happens ONCE: every play connection shares the
    /// server-wide compression threshold, so the framed bytes are identical
    /// per viewer — one framing serves N viewers instead of N framings.
    pub fn broadcast_raw(&self, id: i32, body: Bytes) {
        let threshold = self.play_threshold();
        let frame = crate::net::frame_one(id, &body, threshold);
        for p in self.0.players.players.values() {
            p.conn.send_frame(&frame);
        }
    }

    /// `PlayerList.broadcastAll(packet, dimension)`
    /// (`PlayerList`): the world-border listeners send their
    /// packets to the players OF THAT LEVEL only, so a `/worldborder` in the
    /// overworld never reaches a player standing in the nether.
    ///
    /// Encoding and framing stay shared (one frame for every viewer of the
    /// level), exactly like [`Self::broadcast_raw`].
    pub fn broadcast_to_level(&self, level: crate::level::LevelId, id: i32, body: Bytes) {
        let frame = crate::net::frame_one(id, &body, self.play_threshold());
        for p in self.0.players.players.values() {
            if p.level == level {
                p.conn.send_frame(&frame);
            }
        }
    }

    /// `broadcast_raw` for a packet about one player (tab entry, tracker removal, gamemode). A
    /// viewer that hid the subject's tab entry (`Server::set_tab_hidden`) gets nothing about it;
    /// the subject's own client always gets its packet.
    pub fn broadcast_about(&self, subject: i32, id: i32, body: Bytes) {
        let frame = crate::net::frame_one(id, &body, self.play_threshold());
        for p in self.0.players.players.values() {
            if p.eid == subject || !p.hidden_tab_entries.contains(&subject) {
                p.conn.send_frame(&frame);
            }
        }
    }

    /// `player.setPlayerListName` for one online player (`eid`). The name is
    /// stored on the player record first: that is what every later ADD_PLAYER
    /// reads (`info_entry_add`), so a `/vanish` reappear returns the name the
    /// viewers last saw. One UPDATE_DISPLAY_NAME then goes through
    /// `broadcast_about`, so a vanished subject reaches `sv.see` viewers only.
    /// Diff before send: the game re-renders every name each tab cycle, and an
    /// unchanged name sends nothing. An offline uuid has no record, so it is a no-op.
    /// Vanilla: `ServerPlayer.getTabListDisplayName` (ServerPlayer).
    pub fn set_tablist_name(&mut self, eid: i32, name: Option<&Text>) {
        let Some(p) = self.0.players.players.get_mut(&eid) else { return };
        if p.tablist_name.as_ref() == name {
            return;
        }
        p.tablist_name = name.cloned();
        let mut body = Vec::with_capacity(64);
        wp::PlayerInfoUpdate {
            actions: vec![wp::PlayerInfoAction::UpdateDisplayName],
            entries: vec![wp::PlayerInfoEntry {
                profile_id: p.identity.uuid,
                profile: None,
                chat_session: None,
                game_mode: None,
                listed: None,
                latency: None,
                display_name: Some(name.cloned()),
                list_order: None,
                show_hat: None,
            }],
        }
        .encode(&mut body);
        self.broadcast_about(eid, wp::PlayerInfoUpdate::ID, Bytes::from(body));
    }

    /// Current play-state compression threshold shared by every connection.
    /// The first connected player sets it during login (`>= 0`); before that
    /// there are no play viewers, so `None` (uncompressed) is correct.
    pub(crate) fn play_threshold(&self) -> Option<usize> {
        self.0
            .players
            .players
            .values()
            .find(|p| !p.is_bot && !p.conn.is_bedrock())
            .map(|p| p.conn.threshold())
            .unwrap_or_else(|| {
                (self.0.core.config.compression_threshold >= 0)
                    .then_some(self.0.core.config.compression_threshold as usize)
            })
    }

    /// Broadcast to an entity's trackers (from `TrackedEntity.seen_by`),
    /// optionally including the entity itself (for players).
    pub fn broadcast_to_trackers(&self, eid: i32, id: i32, body: Bytes, and_self: bool) {
        let Some(tr) = self.0.players.tracker.tracked.get(&eid) else { return };
        let frame = crate::net::frame_one(id, &body, self.play_threshold());
        for &cid in &tr.seen_by {
            if let Some(p) = self.0.players.players.get(&cid) {
                p.conn.send_frame(&frame);
            }
        }
        if and_self && let Some(p) = self.0.players.players.get(&eid) {
            p.conn.send_frame(&frame);
        }
    }

    /// Queue a `block_update` broadcast on a level (position-level
    /// batching — the send pass aggregates per section into
    /// `SectionBlocksUpdate` when adjacent).
    pub fn queue_block_update(&mut self, level: crate::level::LevelId, pos: BlockPos) {
        self.level_mut(level).block_updates.push(pos);
    }

    // ------------------------------------------------------------------
    // Net event pump
    // ------------------------------------------------------------------

    /// Publish (or clear) one online player's permission snapshot, the
    /// `perms.set-player-perms` path. A changed snapshot resends the
    /// permission level and the command tree, since the tree is filtered by
    /// both vanilla permission grants and manifest command permissions. False when the player is
    /// not online.
    pub fn set_player_perms(&mut self, uuid: uuid::Uuid, perms: Option<beichen_player::PermSnapshot>) -> bool {
        let Some(&eid) = self.0.players.player_uuid_index.get(&uuid) else { return false };
        let Some(p) = self.0.players.players.get_mut(&eid) else { return false };
        let perms = perms.map(beichen_player::PermSnapshot::intern);
        let changed = p.perms != perms;
        p.perms = perms;
        if changed {
            self.send_permission_level(eid);
        }
        true
    }

    /// Drain the inbound channel and dispatch everything.
    pub fn pump_events(&mut self) {
        let _prof_pump_total = crate::movement_profile::Guard::new(crate::movement_profile::PUMP_TOTAL);
        // Coarse per-tick segments for the slow-tick line (profile.rs
        // `note_pump`): route/dispatch vs the batched guest flush below.
        // Three reads per tick (the route-end read chains into the batch
        // start below); the loop body itself is untimed here.
        const SLOW_NET_EVENT_THRESHOLD: std::time::Duration = std::time::Duration::from_millis(10);

        #[derive(Clone, Copy)]
        enum PumpEventKind {
            Connected(ConnId),
            Disconnected(ConnId),
            Command,
            Packet { conn: ConnId, id: i32 },
            SpawnPrepare(ConnId),
            Join(ConnId),
            BedrockAuthInput(ConnId),
            BedrockItemStackRequest(ConnId),
            BedrockModalFormResponse(ConnId),
            BedrockChunkRadius(ConnId),
            BedrockSubChunkRequest(ConnId),
            BedrockHotbarDrop(ConnId),
            BedrockSignUpdate(ConnId),
            BedrockLeaveVehicle(ConnId),
            BedrockEmote(ConnId),
            BedrockLecternUpdate(ConnId),
        }

        impl PumpEventKind {
            fn of(ev: &NetEvent) -> Self {
                match ev {
                    NetEvent::Connected(c) => Self::Connected(*c),
                    NetEvent::Disconnected(c) => Self::Disconnected(*c),
                    NetEvent::Command { .. } => Self::Command,
                    NetEvent::Packet { conn, id, .. } => Self::Packet { conn: *conn, id: *id },
                    NetEvent::SpawnPrepare { conn, .. } => Self::SpawnPrepare(*conn),
                    NetEvent::Join(join) => Self::Join(join.conn),
                    NetEvent::BedrockAuthInput { conn, .. } => Self::BedrockAuthInput(*conn),
                    NetEvent::BedrockItemStackRequest { conn, .. } => Self::BedrockItemStackRequest(*conn),
                    NetEvent::BedrockModalFormResponse { conn, .. } => Self::BedrockModalFormResponse(*conn),
                    NetEvent::BedrockChunkRadius { conn, .. } => Self::BedrockChunkRadius(*conn),
                    NetEvent::BedrockSubChunkRequest { conn, .. } => Self::BedrockSubChunkRequest(*conn),
                    NetEvent::BedrockHotbarDrop { conn, .. } => Self::BedrockHotbarDrop(*conn),
                    NetEvent::BedrockSignUpdate { conn, .. } => Self::BedrockSignUpdate(*conn),
                    NetEvent::BedrockLeaveVehicle { conn } => Self::BedrockLeaveVehicle(*conn),
                    NetEvent::BedrockEmote { conn, .. } => Self::BedrockEmote(*conn),
                    NetEvent::BedrockLecternUpdate { conn, .. } => Self::BedrockLecternUpdate(*conn),
                }
            }

            fn name(self) -> &'static str {
                match self {
                    Self::Connected(_) => "Connected",
                    Self::Disconnected(_) => "Disconnected",
                    Self::Command => "Command",
                    Self::Packet { .. } => "Packet",
                    Self::SpawnPrepare(_) => "SpawnPrepare",
                    Self::Join(_) => "Join",
                    Self::BedrockAuthInput(_) => "BedrockAuthInput",
                    Self::BedrockItemStackRequest(_) => "BedrockItemStackRequest",
                    Self::BedrockModalFormResponse(_) => "BedrockModalFormResponse",
                    Self::BedrockChunkRadius(_) => "BedrockChunkRadius",
                    Self::BedrockSubChunkRequest(_) => "BedrockSubChunkRequest",
                    Self::BedrockHotbarDrop(_) => "BedrockHotbarDrop",
                    Self::BedrockSignUpdate(_) => "BedrockSignUpdate",
                    Self::BedrockLeaveVehicle(_) => "BedrockLeaveVehicle",
                    Self::BedrockEmote(_) => "BedrockEmote",
                    Self::BedrockLecternUpdate(_) => "BedrockLecternUpdate",
                }
            }

            fn conn(self) -> Option<ConnId> {
                match self {
                    Self::Connected(c)
                    | Self::Disconnected(c)
                    | Self::Packet { conn: c, .. }
                    | Self::SpawnPrepare(c)
                    | Self::Join(c)
                    | Self::BedrockAuthInput(c)
                    | Self::BedrockItemStackRequest(c)
                    | Self::BedrockModalFormResponse(c)
                    | Self::BedrockChunkRadius(c)
                    | Self::BedrockSubChunkRequest(c)
                    | Self::BedrockHotbarDrop(c)
                    | Self::BedrockSignUpdate(c)
                    | Self::BedrockLeaveVehicle(c)
                    | Self::BedrockEmote(c)
                    | Self::BedrockLecternUpdate(c) => Some(c),
                    Self::Command => None,
                }
            }
        }

        let pump_t0 = std::time::Instant::now();
        let mut ev_t0 = pump_t0;
        let mut saw_event = false;
        // No `collect()` into a temp Vec: `try_recv` yields owned events one
        // at a time and its borrow ends with the call, so dispatch (`&mut
        // self`) runs free inside the loop (walk-50 move packets arrive at
        // ~50/tick, every tick).
        loop {
            let ev = match self.0.services.parked_events.pop_front() {
                Some(ev) => ev,
                None => match self.0.services.inbound_rx.try_recv() {
                    Ok(ev) => ev,
                    Err(_) => break,
                },
            };
            let ev_kind = PumpEventKind::of(&ev);
            match ev {
                NetEvent::Connected(_) => {}
                NetEvent::Disconnected(conn) => {
                    self.0.services.pending_spawns.retain(|(c, _)| *c != conn);
                    // A conn that dropped mid-configuration never runs the
                    // `Join` handover below; releasing its share here is the
                    // `purgeStaleTickets` timeout analog (`TicketStorage`'s
                    // timed tickets, `TicketType`).
                    self.release_spawn_hold_conn(conn);
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        self.remove_player(conn, eid);
                    }
                }
                // Console/RCON tasks are not packet handling: vanilla runs them
                // from `runAllTasks` after `tickServer` (see `deferred_commands`).
                NetEvent::Command { source, line, reply } => self.0.services.deferred_commands.push((source, line, reply)),
                // `charge` refunds the connection's inbound backlog when the event drops at the end of the arm —
                // the accounting lives entirely on the producer side (beichen-net `InGate`).
                NetEvent::Packet { conn, id, body, charge: _ } => self.route_packet(conn, id, &body),
                // `SynchronizeRegistriesTask` → `PrepareSpawnTask`: queue the
                // spawn view; resolve `reply` once it's resident (checked in
                // `tick` after the io drain).
                NetEvent::SpawnPrepare { conn, reply } => {
                    self.0.services.pending_spawn_conns.insert(conn);
                    self.queue_spawn_area();
                    self.0.services.pending_spawns.push((conn, reply));
                }
                NetEvent::Join(join) => {
                    let beichen_net::JoinEvent { conn, profile, client_info, brand, playerdata, stats, advancements, save_generation, handshake, channels, protocol: _ } = *join;
                    self.join_player(conn, profile, client_info, brand, playerdata, stats, advancements, save_generation, handshake, channels);
                }
                NetEvent::BedrockAuthInput { conn, input } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_auth_input(self, eid, *input);
                    }
                }
                NetEvent::BedrockItemStackRequest { conn, requests } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_item_stack_request(self, eid, requests);
                    }
                }
                NetEvent::BedrockModalFormResponse { conn, form_id, response_json } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_modal_form_response(self, eid, form_id, response_json);
                    }
                }
                NetEvent::BedrockChunkRadius { conn, radius } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_chunk_radius(self, eid, radius);
                    }
                }
                NetEvent::BedrockSubChunkRequest { conn, dimension, base_pos, offsets } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_subchunk_request(self, eid, dimension, base_pos, offsets);
                    }
                }
                NetEvent::BedrockHotbarDrop { conn, event } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_hotbar_drop(self, eid, event);
                    }
                }
                NetEvent::BedrockSignUpdate { conn, event } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_sign_update(self, eid, event);
                    }
                }
                NetEvent::BedrockLeaveVehicle { conn } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_leave_vehicle(self, eid);
                    }
                }
                NetEvent::BedrockEmote { conn, event } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_emote(self, eid, event);
                    }
                }
                NetEvent::BedrockLecternUpdate { conn, event } => {
                    if let Some(&eid) = self.0.players.conn_eid.get(&conn) {
                        crate::bedrock_play::handle_lectern_update(self, eid, event);
                    }
                }
            }
            saw_event = true;
            let now = std::time::Instant::now();
            let ev_dur = now.saturating_duration_since(ev_t0);
            ev_t0 = now;
            if ev_dur > SLOW_NET_EVENT_THRESHOLD {
                let ms = ev_dur.as_secs_f64() * 1000.0;
                match ev_kind {
                    PumpEventKind::Packet { conn, id } => {
                        let player = self
                            .0
                            .players
                            .conn_eid
                            .get(&conn)
                            .and_then(|eid| self.0.players.players.get(eid))
                            .map(|p| p.identity.name.as_str())
                            .unwrap_or("<unknown>");
                        tracing::warn!(
                            variant = "Packet",
                            packet_id = id,
                            packet_hex = format_args!("0x{id:02x}"),
                            conn,
                            player,
                            elapsed_ms = format_args!("{ms:.2}"),
                            "slow NetEvent in pump_events"
                        );
                    }
                    other => {
                        let player = other.conn().and_then(|c| {
                            self.0
                                .players
                                .conn_eid
                                .get(&c)
                                .and_then(|eid| self.0.players.players.get(eid))
                                .map(|p| p.identity.name.as_str())
                        });
                        tracing::warn!(
                            variant = other.name(),
                            conn = ?other.conn(),
                            player = player.unwrap_or("<none>"),
                            elapsed_ms = format_args!("{ms:.2}"),
                            "slow NetEvent in pump_events"
                        );
                    }
                }
            }
        }
        let pump_route_dur = if saw_event {
            ev_t0.saturating_duration_since(pump_t0)
        } else {
            pump_t0.elapsed()
        };
        let pump_route_ns = pump_route_dur.as_nanos() as u64;
        // Deliver batched `PlayerMove` / `ClientTickEnd` events to opting-in
        // `beichenmc:tick-batch@0.1.0` guests in one host->guest crossing.
        // The route-end instant is the batch start — no second read.
        let batch_t0 = pump_t0 + pump_route_dur;
        self.flush_tick_batch();
        let pump_batch_ns = batch_t0.elapsed().as_nanos() as u64;
        self.0.services.tick_profile.note_pump(pump_route_ns, pump_batch_ns);
        // `/profiler` live viewer: answer any `data.json` snapshot requests
        // waiting on the channel (`crate::profiler::drain_viewer`).
        crate::profiler::drain_viewer(self);
    }

    /// Flush buffered `PlayerMove` and `ClientTickEnd` packets queued during
    /// `pump_events` through a single `GameHooks::on_tick_batch` call, rolling
    /// back any cancelled moves to their earliest cancelled `from` position.
    fn flush_tick_batch(&mut self) {
        if self.0.effects.move_batch.is_empty() && self.0.effects.client_tick_ends.is_empty() {
            return;
        }
        let _prof_tick_batch = crate::movement_profile::Guard::new(crate::movement_profile::TICK_BATCH);
        let mut moves = std::mem::take(&mut self.0.effects.move_batch);
        let mut tick_ends = std::mem::take(&mut self.0.effects.client_tick_ends);
        let mut g = self.0.services.game.take();
        let verdicts = match g.as_mut() {
            Some(g) => g.on_tick_batch(self, &moves, &tick_ends),
            None => Vec::new(),
        };
        self.0.services.game = g;

        if verdicts.iter().any(|&allow| !allow) {
            let mut rolled_back = rustc_hash::FxHashSet::default();
            for ((eid, from, _to), allow) in moves.iter().copied().zip(verdicts.into_iter()) {
                if !allow && rolled_back.insert(eid) {
                    if let Some((level, yr, xr)) = self
                        .players
                        .players
                        .get(&eid)
                        .map(|p| (p.level, p.y_rot, p.x_rot))
                    {
                        self.teleport_player(eid, level, from, yr, xr);
                    }
                }
            }
        }

        moves.clear();
        tick_ends.clear();
        if self.0.effects.move_batch.is_empty() {
            self.0.effects.move_batch = moves;
        }
        if self.0.effects.client_tick_ends.is_empty() {
            self.0.effects.client_tick_ends = tick_ends;
        }
    }

    /// Queue the spawn area for load: the client's view (chunk radius =
    /// view distance) **and at least** vanilla's `PrepareSpawnTask` square
    /// (`PREPARE_CHUNK_RADIUS = 3`, `PrepareSpawnTask`).
    ///
    /// Vanilla's join requests the two separately: the `PLAYER_SPAWN` ticket
    /// with radius 3 (`addTicketAndLoadWithRadius`,
    /// `ServerChunkCache`) is what `PrepareSpawnTask` waits on,
    /// and the client's tracking view follows `placeNewPlayer`. With
    /// `view_distance < 3` (the testkit harness runs 2) the prepare square is
    /// *larger* than the view, so requesting only the view would leave the
    /// gate's outer ring unrequested and the join waiting forever.
    ///
    /// Also installs the spawn hold: until the joiner's own view takes over,
    /// these chunks are exempt from the unload sweep — a join must not lose
    /// the area to the 200-tick grace while the worker pool is slow (framefix
    /// 2026-10-05). The hold outlives the `SpawnPrepare` reply like vanilla's
    /// `PLAYER_SPAWN` ticket outlives the task (`Ready.keepAlive`,
    /// `PrepareSpawnTask`): `join_player` releases it only after
    /// the view's `request_load` pass ran (see [`Self::release_spawn_hold_conn`]),
    /// mirroring the `addPlayer` handover where `PLAYER_SIMULATION` and
    /// `PLAYER_LOADING` are already in place before the prepare ticket
    /// expires (`DistanceManager`). Requesting a
    /// position as a view (`request_load`) also
    /// clears any ring-support mark it picked up, which is what keeps
    /// `spawn_area_ready`'s `is_ticking` check answerable.
    fn queue_spawn_area(&mut self) {
        let spawn = self.spawn_block();
        let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
        let view = self.0.core.config.view_distance.min(32).max(Self::PREPARE_CHUNK_RADIUS);
        let cap = ((2 * view + 1) * (2 * view + 1)) as usize;
        // ET2: request chunks center-out (`dx*dx + dz*dz`) so the inner spawn
        // prepare radius finishes loading & lighting before outer rings.
        let mut ring: Vec<(i32, ChunkPos)> = Vec::with_capacity(cap);
        for dx in -view..=view {
            for dz in -view..=view {
                ring.push((dx * dx + dz * dz, ChunkPos::new(center.x + dx, center.z + dz)));
            }
        }
        ring.sort_unstable_by_key(|&(d2, _)| d2);
        let mut hold = Vec::with_capacity(cap);
        for (_, pos) in ring {
            hold.push(pos);
            self.overworld_mut().world.request_load(pos);
        }
        self.overworld_mut().world.set_spawn_hold(hold);
        self.flush_poi_prefetches(crate::level::LevelId::OVERWORLD);
    }

    /// Ends the spawn hold's claim for one connection; the world hold itself
    /// is released once the last waiting conn has joined (`pending_spawn_conns`
    /// empties). Call only after the joiner's view has requested its chunks —
    /// vanilla's handover order (`ChunkMap.updatePlayerStatus` adds the
    /// player tickets, `ChunkMap` + `DistanceManager.addPlayer`,
    /// before the `PLAYER_SPAWN` ticket lapses).
    fn release_spawn_hold_conn(&mut self, conn: beichen_net::ConnId) {
        if self.0.services.pending_spawn_conns.remove(&conn) && self.0.services.pending_spawn_conns.is_empty() {
            self.overworld_mut().world.clear_spawn_hold();
        }
    }

    /// Spawn block position — `level.dat` spawn, else the config fallback.
    pub fn spawn_block(&self) -> BlockPos {
        let mut spawn = self.overworld().world.level_dat.spawn;
        if spawn.y <= mc_world::MIN_Y + 1 {
            spawn = BlockPos::new(
                self.0.core.config.spawn.x as i32,
                self.0.core.config.spawn.y as i32,
                self.0.core.config.spawn.z as i32,
            );
        }
        spawn
    }

    /// The overworld spawn angles a joining player starts with, as `Entity.setYRot` / `setXRot` would store them
    /// (`Entity`): a non-finite value in `level.dat` reads as 0, the pitch clamps to ±90. A NaN here would be
    /// the new player's rotation and `contains_invalid` kicks on it.
    pub fn spawn_angles(&self) -> (f32, f32) {
        let dat = &self.overworld().world.level_dat;
        let mut angles = (0.0, 0.0);
        beichen_player::rotation::set_y_rot(&mut angles.0, dat.spawn_yaw);
        beichen_player::rotation::set_x_rot(&mut angles.1, dat.spawn_pitch);
        angles
    }

    /// `ClientboundSetDefaultSpawnPositionPacket` for the overworld spawn: the `RespawnData` of `level.dat`
    /// at `pos` with its yaw/pitch (`ServerLevel`'s respawn data, `MinecraftServer`).
    pub fn default_spawn_packet(&self, pos: BlockPos) -> wp::SetDefaultSpawnPosition {
        let (yaw, pitch) = self.spawn_angles();
        wp::SetDefaultSpawnPosition {
            respawn: wp::RespawnData {
                global_pos: wp::GlobalPos { dimension: self.overworld().dimension.clone(), pos },
                yaw,
                pitch,
            },
        }
    }

    /// `MinecraftServer.setRespawnData` (MinecraftServer): store the overworld spawn in
    /// `level.dat`, and when it actually changed, send the default-spawn packet to every player.
    pub fn set_world_spawn(&mut self, pos: BlockPos, yaw: f32, pitch: f32) {
        // `LevelData.RespawnData.of` (`LevelData`) stores `Mth.wrapDegrees(yaw)` and `Mth.clamp(pitch, -90, 90)`, which
        // is what `RespawnData.CODEC` (`floatRange(-180, 180)` / `floatRange(-90, 90)`) needs to decode again: a spawn outside
        // it would reset the whole world spawn on the next load. `/setworldspawn ~ ~ ~ 1e39` overflows the angle to infinity and
        // `wrapDegrees` makes it NaN, so a non-finite angle is stored as 0.
        let yaw = if yaw.is_finite() { beichen_player::movement::wrap_degrees(yaw) } else { 0.0 };
        let pitch = if pitch.is_finite() { pitch.clamp(-90.0, 90.0) } else { 0.0 };
        let dat = &mut self.overworld_mut().world.level_dat;
        if dat.spawn == pos && dat.spawn_yaw == yaw && dat.spawn_pitch == pitch {
            return;
        }
        dat.spawn = pos;
        dat.spawn_yaw = yaw;
        dat.spawn_pitch = pitch;
        let mut body = Vec::with_capacity(32);
        self.default_spawn_packet(pos).encode(&mut body);
        self.broadcast_raw(wp::SetDefaultSpawnPosition::ID, bytes::Bytes::from(body));
    }

    /// Runtime view-distance update (`PlayerList.setViewDistance`, runtime-only;
    /// does not modify `server.properties`). Updates the server and per-level
    /// knobs, sends Bedrock `ChunkRadiusUpdated` and, for a Java player whose
    /// effective radius changes, `SetChunkCacheRadius` in safe order (expand:
    /// radius packet before new chunks; shrink: drop leaving chunks before
    /// radius packet), and resizes each online player's tracking view without
    /// exceeding their own client slider.
    ///
    /// Returns `(old_view_distance, players_resized)`.
    pub fn set_view_distance(&mut self, new_vd: i32) -> (i32, usize) {
        let new_vd = new_vd.clamp(2, 32);
        let old_vd = self.0.core.config.view_distance;
        self.0.core.config.view_distance = new_vd;
        self.0.core.knobs.server.view_distance = new_vd;
        for lk in self.0.core.level_knobs.iter_mut().flatten() {
            lk.server.view_distance = new_vd;
        }
        if new_vd == old_vd {
            return (old_vd, 0);
        }

        let expanding = new_vd > old_vd;
        let bedrock_cap = self.0.core.config.bedrock.view_distance.clamp(2, 32);
        let targets: Vec<_> = self
            .0
            .players
            .players
            .iter()
            .map(|(&eid, p)| (eid, p.conn.clone(), p.client_options.view_distance as i32))
            .collect();

        let mut resized = 0usize;
        for (eid, conn, client_vd) in targets {
            if conn.is_bedrock() {
                let target_vd =
                    crate::play::requested_view_distance(client_vd, new_vd.min(bedrock_cap));
                if expanding {
                    conn.send_bedrock(beichen_net::BedrockOutboundEvent::ChunkRadiusUpdated {
                        radius: target_vd,
                    });
                    if crate::play::apply_player_view_resize(self, eid, target_vd) {
                        resized += 1;
                    }
                } else {
                    if crate::play::apply_player_view_resize(self, eid, target_vd) {
                        resized += 1;
                    }
                    conn.send_bedrock(beichen_net::BedrockOutboundEvent::ChunkRadiusUpdated {
                        radius: target_vd,
                    });
                }
            } else {
                let old_target_vd = crate::play::requested_view_distance(client_vd, old_vd);
                let target_vd = crate::play::requested_view_distance(client_vd, new_vd);
                // A player whose own slider already capped both the old and new server distances has
                // the same effective view after this resize; its cache radius packet would be noise.
                let radius_changed = target_vd != old_target_vd;
                if expanding {
                    // Expand client chunk-cache ring BEFORE entering chunks can be sent.
                    if radius_changed {
                        conn.send(
                            wp::SetChunkCacheRadius::ID,
                            &wp::SetChunkCacheRadius { radius: new_vd },
                        );
                    }
                    if crate::play::apply_player_view_resize(self, eid, target_vd) {
                        resized += 1;
                    }
                } else {
                    // Drop leaving chunks (`ForgetLevelChunk`) before shrinking client cache.
                    if crate::play::apply_player_view_resize(self, eid, target_vd) {
                        resized += 1;
                    }
                    if radius_changed {
                        conn.send(
                            wp::SetChunkCacheRadius::ID,
                            &wp::SetChunkCacheRadius { radius: new_vd },
                        );
                    }
                }
            }
        }
        (old_vd, resized)
    }

    /// Resolve a canonical or alias mob-cap category name (`monsters`/`monster`,
    /// `animals`/`creature`, `water_animals`/`water_creature`, `water_ambient`,
    /// `underground_water`/`water_underground_creature`, `axolotls`, `ambient`).
    fn canonical_mob_cap_category(category: &str) -> Option<&'static str> {
        match category.trim().to_ascii_lowercase().as_str() {
            "monsters" | "monster" => Some("monsters"),
            "animals" | "animal" | "creature" | "creatures" => Some("animals"),
            "water_animals" | "water_animal" | "water_creature" | "water-animals" | "water-creature" => {
                Some("water_animals")
            }
            "water_ambient" | "water-ambient" => Some("water_ambient"),
            "underground_water"
            | "underground_water_creature"
            | "water_underground_creature"
            | "water-underground-creature"
            | "underground-water" => Some("underground_water"),
            "axolotls" | "axolotl" => Some("axolotls"),
            "ambient" => Some("ambient"),
            _ => None,
        }
    }

    /// Read the live effective spawn limit for `category` (honouring any
    /// overworld `paper-world` override when `>= 0`, else global `bukkit.yml`).
    pub fn mob_cap(&self, category: &str) -> Option<i32> {
        let cat = Self::canonical_mob_cap_category(category)?;
        let l = &self.0.core.knobs.bukkit.spawn_limits;
        let pl = self
            .0
            .core
            .level_knobs
            .first()
            .and_then(|o| o.as_ref())
            .map(|lk| &lk.paper_world.spawn_limits);
        let pick = |paper: Option<i32>, bukkit: i32| match paper {
            Some(v) if v >= 0 => v,
            _ => bukkit,
        };
        Some(match cat {
            "monsters" => pick(pl.map(|p| p.monster), l.monsters),
            "animals" => pick(pl.map(|p| p.creature), l.animals),
            "water_animals" => pick(pl.map(|p| p.water_creature), l.water_animals),
            "water_ambient" => pick(pl.map(|p| p.water_ambient), l.water_ambient),
            "underground_water" => {
                pick(pl.map(|p| p.underground_water_creature), l.water_underground_creature)
            }
            "axolotls" => pick(pl.map(|p| p.axolotls), l.axolotls),
            "ambient" => pick(pl.map(|p| p.ambient), l.ambient),
            _ => return None,
        })
    }

    /// Runtime-only update of a mob spawn cap across global `bukkit.spawn_limits`
    /// and any per-world `paper_world.spawn_limits` overrides. Takes effect on
    /// the very next natural spawn tick without restarting or writing YAML files.
    pub fn set_mob_cap(&mut self, category: &str, limit: i32) -> Result<(i32, i32), String> {
        let cat = Self::canonical_mob_cap_category(category)
            .ok_or_else(|| format!("Unknown mob cap category '{category}'."))?;
        let max_cap = self.0.core.knobs.beichen.mob_cap.max.clamp(0, 512);
        if limit < 0 {
            return Err(format!("Mob cap {limit} must be >= 0."));
        }
        if limit > max_cap {
            return Err(format!(
                "Mob cap {limit} exceeds the configured maximum of {max_cap} (beichen.mob-cap.max)."
            ));
        }
        let old = self.mob_cap(cat).unwrap_or(0);
        let l = &mut self.0.core.knobs.bukkit.spawn_limits;
        match cat {
            "monsters" => l.monsters = limit,
            "animals" => l.animals = limit,
            "water_animals" => l.water_animals = limit,
            "water_ambient" => l.water_ambient = limit,
            "underground_water" => l.water_underground_creature = limit,
            "axolotls" => l.axolotls = limit,
            "ambient" => l.ambient = limit,
            _ => unreachable!(),
        }
        for lk in self.0.core.level_knobs.iter_mut().flatten() {
            let p = &mut lk.paper_world.spawn_limits;
            let slot = match cat {
                "monsters" => &mut p.monster,
                "animals" => &mut p.creature,
                "water_animals" => &mut p.water_creature,
                "water_ambient" => &mut p.water_ambient,
                "underground_water" => &mut p.underground_water_creature,
                "axolotls" => &mut p.axolotls,
                "ambient" => &mut p.ambient,
                _ => unreachable!(),
            };
            if *slot >= 0 {
                *slot = limit;
            }
        }
        Ok((old, limit))
    }

    /// `set_time`'s clock payload — the overworld day clock's total ticks
    /// (`ServerClockManager.ClockInstance.totalTicks`). `advance_time` gates
    /// this clock only (`ClockInstance.tick` runs under it,
    /// `ServerClockManager`; `packNetworkState` reports rate 0 when
    /// it is off); the packet's `gameTime` field is the world AGE, which always
    /// advances (`ServerLevel.tickTime` is constructed `true` for the
    /// overworld, `MinecraftServer`, independent of the gamerule).
    ///
    /// `level_dat.time_of_day` IS `ClockInstance.totalTicks` — `day_time_tick`
    /// increments it once per tick exactly like `ClockInstance.tick`. Adding
    /// `tick_count` on top (as this used to) put two ticks of advance into every
    /// tick of playback, so the client's day ran at 2x while the server's own
    /// environment queries read the correct field: the "day/night cycle feels
    /// too fast" report.
    pub fn day_time_wire(&self) -> i64 {
        self.overworld().world.level_dat.time_of_day
    }

    /// `ClientboundSetTimePacket`'s `age` — `ServerClockManager.getGameTime()`
    /// = the overworld's game time, which `ServerLevel.tickTime` advances
    /// every tick regardless of `advance_time` (`ServerLevel`).
    pub fn world_age_wire(&self) -> i64 {
        self.0.world_age_wire()
    }

    /// `ServerClockManager.createFullSyncPacket` (`ServerClockManager`):
    /// EVERY registered clock in registry order (`WorldClocks`:
    /// `overworld` = 0, `the_end` = 1), each at its own `total_ticks` and the
    /// network rate. Used by the join (`PlayerList.sendLevelInfo`,
    /// `PlayerList`) and by an `advance_time` gamerule change
    /// (`MinecraftServer.onGameRuleChanged`, `MinecraftServer`).
    ///
    /// `ClockNetworkState.packNetworkState` (`ServerClockManager`)
    /// reports `rate = 0` when `advance_time` is off, so a paused world still
    /// carries both clocks — the oracle's `daycycle` `cycle-off` step reads
    /// `clockIds: [0, 1]` with `rates: [0]` (only the gamerule-change packet
    /// lists them; the 20-tick resend's map is empty).
    pub fn clock_updates_full(&self) -> Vec<wp::ClockUpdate> {
        let ld = &self.overworld().world.level_dat;
        let advance = self.advance_time_on();
        vec![
            clock_update_of("minecraft:overworld", ld.time_of_day, ld.overworld_run, advance),
            clock_update_of("minecraft:the_end", ld.end_clock_ticks, ld.end_run, advance),
        ]
    }

    /// `ServerClockManager.modifyClock` (`ServerClockManager`): ONE
    /// clock whose state just changed — `/time set|add|pause|resume|rate` on the
    /// clock `name`. The oracle's `time set 6000` answers
    /// `[{"id":0,"totalTicks":6000,"partialTick":0,"rate":1}]`, and with
    /// `advance_time` off the same command answers `rate: 0`.
    pub fn clock_update(&self, name: &str) -> Vec<wp::ClockUpdate> {
        let ld = &self.overworld().world.level_dat;
        let (total, run) = if name == "minecraft:the_end" {
            (ld.end_clock_ticks, ld.end_run)
        } else {
            (ld.time_of_day, ld.overworld_run)
        };
        vec![clock_update_of(name, total, run, self.advance_time_on())]
    }

    /// `ADVANCE_TIME` (`MinecraftServer`): the global gate `ServerClockManager.tick` reads.
    pub fn advance_time_on(&self) -> bool {
        crate::world::gamerules::get_bool(&self.0.core.gamerules, crate::world::gamerules::rules::ADVANCE_TIME)
    }

    /// `PrepareSpawnTask.PREPARE_CHUNK_RADIUS` — the ticket radius the joining
    /// connection waits on (`PrepareSpawnTask`,
    /// `addTicketAndLoadWithRadius(TicketType.PLAYER_SPAWN, spawnChunk, 3)`).
    const PREPARE_CHUNK_RADIUS: i32 = 3;

    /// True once the spawn area vanilla's `PrepareSpawnTask` waits for is
    /// ticking: the square of [`Self::PREPARE_CHUNK_RADIUS`] around the spawn
    /// chunk, at `ChunkStatus::Full`.
    ///
    /// Vanilla: `PrepareSpawnTask.Preparing.tick` calls
    /// `addTicketAndLoadWithRadius(PLAYER_SPAWN, spawnChunk, 3)` and waits on
    /// the resulting `getChunkRangeFuture(holder, 3, distance -> FULL)`
    /// (`PrepareSpawnTask`, `ServerChunkCache`,
    /// `ChunkMap`): a 7×7 square, every chunk at generation
    /// status `FULL` — *not* `FullChunkStatus.ENTITY_TICKING`, and *not* the
    /// client's view distance.
    ///
    /// The port used to wait on `view_distance` (8 → a 17×17 square on `uhc`,
    /// 289 chunks, versus vanilla's 49) *and* on `is_ticking` (the ENTITY
    /// gate, stricter than `FULL`). Both made the join strictly harder than
    /// vanilla's, and on a region world whose chunks carry
    /// `PostProcessing` marks the wait could not complete at all (see
    /// `World::take_post_process_ready_up_to`). The larger square is still
    /// queued for load (the joining player's view asks for it); it is just not
    /// what gates `finish_configuration`.
    ///
    /// `is_resident` is the port's `ChunkStatus::Full` **generation** status:
    /// the chunk is installed and its data is final (a `Decorated` chunk with
    /// marks recorded is generation-complete; the post-processing replay is
    /// `prepareTickingChunk`'s work and runs later, after the client already
    /// has the chunk queued). Missing region data is synthesized as empty by
    /// `on_io_resp`, so this always completes — the gate can never wedge,
    /// which is the property the reported hang lost.
    fn spawn_area_ready(&self) -> bool {
        let spawn = self.spawn_block();
        let center = ChunkPos::new(spawn.x >> 4, spawn.z >> 4);
        let r = Self::PREPARE_CHUNK_RADIUS;
        for dx in -r..=r {
            for dz in -r..=r {
                if self.overworld().world.chunk(ChunkPos::new(center.x + dx, center.z + dz)).is_none() {
                    return false;
                }
            }
        }
        true
    }

    /// Inbound packet → `ServerboundPlay` decode → `play::handle`.
    fn route_packet(&mut self, conn: ConnId, id: i32, body: &[u8]) {
        let pkt = {
            let _prof_decode = crate::movement_profile::Guard::new(crate::movement_profile::DECODE);
            match ServerboundPlay::decode(id, body) {
                Ok(p) => p,
                Err(e) => {
                    self.play_decode_fault(conn, id, &e);
                    return;
                }
            }
        };
        let Some(&eid) = self.0.players.conn_eid.get(&conn) else {
            return; // not yet a player (login/config) — handled by conn task
        };
        // Watchdog probe: name this packet (kind + owner) while dispatched.
        // Two relaxed stores + clear; no allocation on the packet path.
        crate::tick::set_inbound(id, conn);
        crate::play::handle(self, eid, pkt);
        crate::tick::clear_inbound();
    }

    /// Any malformed serverbound Play packet is a fail-closed connection fault:
    /// send `ClientboundDisconnectPacket` with `disconnect.genericReason` and
    /// close the connection so desynced or malicious clients cannot stay attached.
    fn play_decode_fault(&mut self, conn: ConnId, id: i32, e: &DecodeError) {
        let reason = Self::decode_fault_reason(e);
        // Some DecodeError variants contain client-controlled strings. Keep the
        // packet class and fault category, not chat, identifiers or raw payloads.
        let fault = match e {
            DecodeError::UnexpectedEof { .. } => "underrun",
            DecodeError::TrailingBytes(_) => "trailing_bytes",
            DecodeError::InvalidEnum { .. } => "invalid_enum",
            DecodeError::InvalidUtf8(_) => "invalid_utf8",
            DecodeError::InvalidIdentifier(_) => "invalid_identifier",
            DecodeError::Nbt(_) | DecodeError::BadNbtRoot { .. } => "nbt",
            DecodeError::UnknownPacket(..) => "unknown_packet",
            DecodeError::UnknownComponent(_) | DecodeError::UnsupportedComponent(_) => "component",
            _ => "invalid_packet",
        };
        tracing::warn!(connection = conn, packet = id, fault, "play packet rejected; closing connection");
        match self.0.players.conn_eid.get(&conn).copied() {
            Some(eid) => self.disconnect_player(eid, reason),
            None => {
                // Play state before the join handover: send the same terminal
                // packet; there is no player record to clean up yet.
                let handle = self.0.services.shared_net.conns.lock().get(&conn).cloned();
                if let Some(handle) = handle {
                    handle.disconnect_text(reason);
                }
            }
        }
    }

    /// `Connection.exceptionCaught`'s fault reason
    /// (`Connection`):
    /// `Component.translatable("disconnect.genericReason", "Internal Exception: "
    /// + cause)`. The `en_us` pattern for that key is `"%s"`
    /// (`assets/minecraft/lang/en_us.json`), so the client shows the argument.
    /// A `String` argument rides the wire as a primitive tag, not a component:
    /// `TranslatableContents.ARG_CODEC` tries `PRIMITIVE_ARG_CODEC` first
    /// (`TranslatableContents`).
    fn decode_fault_reason(e: &DecodeError) -> Text {
        let arg = mc_nbt::Tag::String(format!("Internal Exception: {e}"));
        Text::translatable("disconnect.genericReason").arg(TextArg::Primitive(arg))
    }

    /// Load Bukkit/Paper `commands.yml` aliases from the server directory
    /// (beside `ops.json`), if the file exists. Called once at boot right
    /// after plugins have registered their own command trees.
    pub fn load_command_aliases(&mut self) {
        let dir = self
            .0
            .core
            .config
            .ops_file
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let path = dir.join("commands.yml");
        self.load_command_aliases_from(&path);
    }

    /// Load Bukkit/Paper `commands.yml` aliases from `path`. Aliases whose
    /// root already exists in the command tree (vanilla or plugin) are skipped
    /// so real commands take precedence.
    pub fn load_command_aliases_from(&mut self, path: &std::path::Path) {
        let parsed = match beichen_paper::commands_yml::load_commands_yml(path) {
            Ok(Some(c)) => c,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!("commands.yml: {e}");
                return;
            }
        };
        let mut loaded = 0usize;
        for (alias, templates) in parsed.aliases {
            if self.commands().root_of(&alias).is_some() {
                tracing::debug!(
                    "commands.yml: skipping alias '/{alias}' (command already registered)"
                );
                continue;
            }
            let inherited_op = beichen_paper::commands_yml::first_target_root(&templates)
                .and_then(|target| self.commands().root_of(&target))
                .map(|node| self.commands().op_of(node))
                .unwrap_or(0);
            let cmds = self.commands_mut();
            let root = cmds.literal(&alias);
            cmds.mark_executable(root);
            let arg_node = cmds.child(
                root,
                crate::command::NodeKind::Argument {
                    name: "args".into(),
                    arg: crate::command::ArgumentKind::Greedy,
                },
                inherited_op,
            );
            cmds.mark_executable(arg_node);
            // Attach op-gated no-op handlers so `root` carries `inherited_op`
            // in the client DeclareCommands packet (direct execution expands
            // in `dispatch_line_from` before Brigadier runs).
            cmds.on(root, inherited_op, |_| Ok(()));
            cmds.on(arg_node, inherited_op, |_| Ok(()));
            self.0.services.command_aliases.insert(alias, templates);
            loaded += 1;
        }
        if loaded > 0 {
            tracing::info!("commands.yml: registered {loaded} command alias(es) from {}", path.display());
        }
    }

    /// Run a command line for a player or console. Returns output text.
    /// Two-phase: `parse` borrows `self.commands`; `dispatch` needs `&mut
    /// self` — take the dispatcher out, run, put it back.
    ///
    /// Command flow: the `on_command_preprocess` hook fires first
    /// (Bukkit `PlayerCommandPreprocessEvent` — silently cancels, may
    /// rewrite `name`/`args`); then the builtin tree dispatches.
    /// Plugin-manifest commands are literal roots with handlers that route
    /// to [`Server::game_command`] → `PluginGame::on_command` (the owning
    /// plugin first, then the compiled mode).
    fn dispatch_line(&mut self, player: Option<i32>, source_name: &str, line: &str, op_level: u8, capture: bool) -> crate::command::CommandRun {
        self.dispatch_line_from(player, source_name, line, op_level, capture, None)
    }

    /// [`Self::dispatch_line`] under an explicit `CommandSourceStack` base (`base`): the entity, position,
    /// rotation and level a `/execute` chain would otherwise have to rebuild, so a source that is neither a
    /// player nor the console (a command block, a command block minecart) resolves `~`, `^`, `@s`, `@p` and
    /// `distance=` from itself instead of from the world spawn.
    fn dispatch_line_from(
        &mut self,
        player: Option<i32>,
        source_name: &str,
        line: &str,
        op_level: u8,
        capture: bool,
        base: Option<crate::command::ExecSource>,
    ) -> crate::command::CommandRun {
        // Split name + raw args for the preprocess gate (whitespace
        // tokenized, Bukkit-style `String[] args`).
        let mut it = line.split_whitespace();
        let mut name = it.next().unwrap_or("").to_string();
        let mut args: Vec<String> = it.map(|s| s.to_string()).collect();
        // 1) `on_command_preprocess` gate (true = cancel, silent like
        //    Bukkit; `name`/`args` are mutable).
        let orig = (name.clone(), args.clone());
        let cancel = {
            let mut g = self.0.services.game.take();
            let c = g
                .as_mut()
                .map(|g| g.on_command_preprocess(self, player, &mut name, &mut args))
                .unwrap_or(false);
            self.0.services.game = g;
            c
        };
        if cancel {
            return crate::command::CommandRun::default();
        }
        // Bukkit/Paper `commands.yml` alias expansion (non-colliding aliases
        // registered by `load_command_aliases_from`, bounded against recursion).
        let alias_key = if name.is_ascii() {
            name.to_ascii_lowercase()
        } else {
            name.to_lowercase()
        };
        if let Some(templates) = self.0.services.command_aliases.get(&alias_key).cloned() {
            const MAX_ALIAS_DEPTH: u8 = 8;
            thread_local! {
                static ALIAS_DEPTH: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
            }
            let depth = ALIAS_DEPTH.with(|d| d.get());
            if depth >= MAX_ALIAS_DEPTH {
                let err = format!("Command alias recursion limit exceeded for '/{alias_key}'");
                return crate::command::CommandRun {
                    text: err.clone(),
                    lines: vec![Text::literal(err).named("red")],
                    result: Some((false, 0)),
                    feedback: Vec::new(),
                };
            }
            match beichen_paper::commands_yml::expand_alias(&templates, &args) {
                Ok(expanded) => {
                    ALIAS_DEPTH.with(|d| d.set(depth + 1));
                    let mut combined = crate::command::CommandRun::default();
                    let mut texts = Vec::new();
                    for sub_line in expanded {
                        let sub = self.dispatch_line_from(
                            player,
                            source_name,
                            &sub_line,
                            op_level,
                            capture,
                            base.clone(),
                        );
                        if !sub.text.is_empty() {
                            texts.push(sub.text);
                        }
                        combined.lines.extend(sub.lines);
                        combined.feedback.extend(sub.feedback);
                        combined.result = sub.result;
                    }
                    ALIAS_DEPTH.with(|d| d.set(depth));
                    combined.text = texts.join("\n");
                    return combined;
                }
                Err(e) => {
                    let msg = e.to_string();
                    let colored = Text::literal(msg.clone()).named("red");
                    return crate::command::CommandRun {
                        text: msg,
                        lines: vec![colored],
                        result: Some((false, 0)),
                        feedback: Vec::new(),
                    };
                }
            }
        }
        // The dispatch line reflects a gate rewrite (no leading `/`).
        let rewritten;
        let line = if orig.0 != name || orig.1 != args {
            rewritten = if args.is_empty() {
                name.clone()
            } else {
                format!("{name} {}", args.join(" "))
            };
            rewritten.as_str()
        } else {
            line
        };
        if self.commands().is_empty() {
            // A plugin or datapack function can re-enter command dispatch while an
            // enclosing dispatch holds the tree out of `server.commands`. Use that
            // live tree, but build the parse source from THIS nested command's
            // sender, op level, and permission snapshot inside dispatch_with_tree.
            if let Some(run) = beichen_commands::functions::with_current_dispatcher(|cmds| {
                let (res, output, result) = self.dispatch_with_tree(
                    cmds,
                    player,
                    source_name,
                    line,
                    op_level,
                    capture,
                    base.clone(),
                );
                self.finish_command_run(line, capture, res, output, result)
            }) {
                return run;
            }
            // No enclosing tree exists (only reachable through an externally
            // forced placeholder): fail closed as an empty tree instead of
            // indexing node 0 in the parser.
            let placeholder = Dispatcher::default();
            let (res, output, result) = self.dispatch_with_tree(
                &placeholder,
                player,
                source_name,
                line,
                op_level,
                capture,
                base,
            );
            return self.finish_command_run(line, capture, res, output, result);
        }

        // Take the dispatcher out (two-phase borrow: parse borrows
        // `self.commands`, dispatch needs `&mut self`), but swap in a
        // placeholder with `Default` — NOT `Dispatcher::new()`, which would
        // re-register every builtin and invalidate node indexes on return.
        let cmds = std::mem::replace(self.commands_mut(), Dispatcher::default());
        let (res, output, result) = self.dispatch_with_tree(
            &cmds,
            player,
            source_name,
            line,
            op_level,
            capture,
            base,
        );
        if self.commands().is_empty() {
            *self.commands_mut() = cmds;
        } else {
            self.commands().set_parse_registries_arc(cmds.parse_registries());
        }
        self.finish_command_run(line, capture, res, output, result)
    }

    /// Parse and dispatch one already-rewritten command line against `cmds`.
    /// The tree is borrowed independently of `self` so handlers may mutate the
    /// server; the caller owns any swap-out/restoration of `server.commands`.
    fn dispatch_with_tree(
        &mut self,
        cmds: &Dispatcher,
        player: Option<i32>,
        source_name: &str,
        line: &str,
        op_level: u8,
        capture: bool,
        base: Option<crate::command::ExecSource>,
    ) -> (Result<(), String>, Vec<String>, Option<(bool, i32)>) {
        // The line parses as the source is: its level, its selector permission and the nodes its permission nodes open
        // (`Dispatcher::source`), so a non-op holding `minecraft.command.selector` gets selectors and nothing else extra.
        let perms = player.and_then(|eid| self.0.players.players.get(&eid)).and_then(|p| p.perms.as_deref());
        let src = cmds.source(op_level, perms);
        // 2) Builtin dispatch for fully-parsed handler-backed commands
        //    only (plugin manifest literals carry handlers into
        //    `game_command`).
        let claimed = cmds.parse_source(line, &src).and_then(|parsed| {
            (parsed.ok && cmds.has_handler(parsed.node)).then_some(parsed.node)
        });
        if capture {
            crate::command::begin_feedback_tap();
        }
        match claimed {
            Some(_) => match cmds.parse_source(line, &src) {
                Some(mut parsed) => {
                    if let Some(base) = base {
                        parsed.exec = Some(Box::new(base));
                    }
                    let mut ctx = crate::command::CommandCtx {
                        server: self,
                        player,
                        source_name,
                        op_level,
                        parsed,
                        output: Vec::new(),
                        // The tree moved out of `self` above; hand the handler
                        // the same tree (`/help`'s smart usage, `/function`'s body).
                        dispatcher: Some(cmds),
                        result: None,
                        ret: None,
                        reports_nothing: false,
                        silent: false,
                        line: line.to_string(),
                    };
                    let r = beichen_commands::functions::with_active_dispatcher(cmds, || {
                        cmds.dispatch(&mut ctx)
                    });
                    // An execution error (no context, `CommandSyntaxException.create`) reports `(false, 0)` to its
                    // callback (`CommandSourceStack.handleError`). A parse error reports nothing: vanilla raises it
                    // before any callback exists (`Commands.finishParsing`, `Commands`).
                    let result = match &r {
                        Ok(()) => ctx.result,
                        // A parse error reports nothing: the callback does not exist yet.
                        // `CONTEXT_SEP` carries the `<--[HERE]` context; `NO_CONTEXT_ERR` is
                        // `create()` — a parse error with no context (marker stripped below).
                        Err(e) if e.contains(crate::command::CONTEXT_SEP) => None,
                        Err(e) if e.starts_with(crate::command::NO_CONTEXT_ERR) => None,
                        Err(e) if e == crate::command::UNKNOWN_COMMAND => None,
                        Err(_) => Some((false, 0)),
                    };
                    (r, std::mem::take(&mut ctx.output), result)
                }
                // Brigadier's `getParseException` (see `Dispatcher::parse_error`): a bare
                // token is `dispatcherUnknownCommand`, a stranded argument is that argument's
                // own `parsing.<type>.expected`, several together are
                // `command.unknown.argument` — each with the `<--[HERE]` context suffix.
                None => (Err(cmds.parse_error_source(line, &src)), Vec::new(), None),
            },
            None => (Err(cmds.parse_error_source(line, &src)), Vec::new(), None),
        }
    }

    /// Restore deferred permission-tree resends and render one dispatch result.
    /// This runs after the caller has put an owned tree back into
    /// `server.commands`; reentrant dispatch leaves restoration to its enclosing
    /// owner, while its permission changes stay queued for that owner.
    fn finish_command_run(
        &mut self,
        line: &str,
        capture: bool,
        res: Result<(), String>,
        output: Vec<String>,
        result: Option<(bool, i32)>,
    ) -> crate::command::CommandRun {
        self.flush_permission_levels();
        let raw = match res {
            Ok(()) => output.join("\n"),
            // Dispatch's unknown-command key is rendered with the input, as vanilla shows
            // `dispatcherUnknownCommand` (see `command::unknown_command`).
            Err(e) if e == crate::command::UNKNOWN_COMMAND => crate::command::unknown_command(line),
            // `NO_CONTEXT_ERR` is a parse error without context: the message only.
            Err(e) if e.starts_with(crate::command::NO_CONTEXT_ERR) => {
                e.trim_start_matches(crate::command::NO_CONTEXT_ERR).to_string()
            }
            Err(e) => e,
        };
        let feedback = if capture { crate::command::end_feedback_tap() } else { Vec::new() };
        let lines = if raw.is_empty() { Vec::new() } else { crate::command::player_lines(&raw, line) };
        crate::command::CommandRun { text: crate::command::plain_reply(&raw), lines, result, feedback }
    }

    /// `Commands.performPrefixedCommand` for a `CommandSourceStack` that is a bare position or a non-player
    /// entity (`BaseCommandBlock.createCommandSourceStack`, `CommandBlockEntity`,
    /// `MinecartCommandBlock`): `source` carries its entity, position, rotation and level.
    /// Returns the feedback text, like [`Self::run_command`].
    pub fn run_command_from_source(&mut self, source_name: &str, source: crate::command::ExecSource, line: &str, op_level: u8) -> String {
        self.dispatch_line_from(None, source_name, line, op_level, false, Some(source)).text
    }

    /// Run a command line for a player or console. Returns the feedback text.
    pub fn run_command(&mut self, player: Option<i32>, source_name: &str, line: &str, op_level: u8) -> String {
        self.dispatch_line(player, source_name, line, op_level, false).text
    }

    /// `run_command`, reporting what the sender was told: the feedback messages sent to the player, the
    /// console-style text and the `CommandResultCallback` pair. Internal, not WIT (the command-exec probe).
    pub fn run_command_detailed(&mut self, player: Option<i32>, source_name: &str, line: &str, op_level: u8) -> crate::command::CommandRun {
        self.dispatch_line(player, source_name, line, op_level, true)
    }

    /// `run_command` for a line a player typed in chat or on a sign: the reply as the player receives it, one
    /// system message per line (a syntax error is two of them, `command::player_lines`).
    pub fn run_command_for_player(&mut self, player: i32, source_name: &str, line: &str, op_level: u8) -> Vec<mc_protocol::text::Text> {
        let trimmed = line.trim().trim_start_matches('/');
        if trimmed.eq_ignore_ascii_case("offhand") {
            crate::bedrock_play::handle_offhand_command(self, player);
            return Vec::new();
        }
        self.dispatch_line(Some(player), source_name, line, op_level, false).lines
    }

    /// Dispatch a command to the game mode (`GameMode::on_command` —
    /// `PlayerCommandPreprocessEvent`-equivalent for mode-registered
    /// commands). `player`/`args` match `run_command`'s split. Returns
    /// `(handled, output)`: the mode's reply string is handed back so
    /// console/RCON callers see it, and `handled = false` reports the
    /// line unclaimed (the route answers `UNKNOWN_COMMAND`).
    pub fn game_command(
        &mut self,
        player: Option<i32>,
        label: &str,
        args: &[String],
    ) -> (bool, String) {
        let mut g = self.0.services.game.take();
        let mut out = (false, String::new());
        if let Some(g) = g.as_mut() {
            if self.0.services.listen_mask.has(crate::gameplay::EventKind::Command) {
                out = g.on_command(self, player, label, args);
            }
        }
        self.0.services.game = g;
        out
    }

    // ------------------------------------------------------------------
    // Join
    // ------------------------------------------------------------------

    /// `PlayerList.placeNewPlayer` order (PlayerList:placeNewPlayer).
    fn join_player(
        &mut self,
        conn: ConnId,
        identity: Profile,
        client_info: ClientInfo,
        brand: Option<String>,
        playerdata: Option<beichen_world::playerdata::PlayerData>,
        stats: Option<beichen_world::stats::ServerStatsCounter>,
        advancements: Option<std::io::Result<String>>,
        save_generation: u64,
        handshake: beichen_net::Handshake,
        channels: std::collections::BTreeSet<String>,
    ) {
        let Some(handle) = self.0.services.net.handle(conn) else { return }; // gone mid-config
        // `checkCanJoin` — duplicate session: kick the older copy.
        let dupe: Option<i32> = self
            .players.players
            .values()
            .find(|p| is_duplicate_session(&p.identity, &identity))
            .map(|p| p.eid);
        if let Some(old_eid) = dupe {
            if let Some(old) = self.0.players.players.get(&old_eid) {
                old.conn.disconnect_text(mc_protocol::text::Text::translatable("multiplayer.disconnect.duplicate_login"));
            }
            let old_conn = self.0.players.players.get(&old_eid).map(|p| p.conn_id).unwrap_or(conn);
            self.remove_player(old_conn, old_eid);
        }
        // H1: the login task read the three files before this join's kick saved the old session (a duplicate session),
        // or before any other save for this player landed (the logout race). Either way the file reads may predate the
        // latest state. The caches (`read_player_data`, `ServerStatsCounter::read`, `read_text`) hold that state and answer
        // without a disk read, so such a join re-reads them here, on the tick.
        let stale = dupe.is_some()
            || save_generation != beichen_world::playerdata::save_generation(&identity.uuid);
        let (playerdata, stats, advancements) =
            if stale { (None, None, None) } else { (playerdata, stats, advancements) };
        let human_count = self
            .0
            .players
            .players
            .len()
            .saturating_sub(self.0.players.bot_count);
        if human_count as i32 >= self.0.core.config.max_players
            && !self
                .0
                .services
                .shared_net
                .ops_bypasses_player_limit(&self.0.core.config.ops_file, &identity.uuid)
        {
            handle.disconnect_text(Text::translatable("multiplayer.disconnect.server_full"));
            return;
        }
        // `PlayerDataStorage.load` — `Inventory` + `EnderItems` off `<world>/players/data/<uuid>.dat` (`Player.readAdditionalSaveData`):
        // what the player had when they last quit — or what a guest GUI's close wrote back for them while they were offline (W3.8).
        // A file that cannot be read is NOT replaced by an empty player: the logout save would overwrite the only copy. The join is
        // refused and the file stays as it is (vanilla would start the player fresh here; that is safe only for a missing or
        // corrupt file, which `load_player_data` already handles).
        let pd = match playerdata {
            Some(pd) => pd,
            None => match beichen_world::playerdata::load_player_data(&self.overworld().world.dir, &identity.uuid) {
                Ok(pd) => pd,
                Err(e) => {
                    tracing::error!("playerdata {}: cannot read, refusing the join: {e}", identity.name);
                    handle.disconnect("Your player data could not be read, so you cannot join right now. Your file was not changed; try again shortly.");
                    return;
                }
            },
        };
        // `PlayerList.placeNewPlayer` → `profileCache.add(gameProfile)` (PlayerList).
        self.0.core.usercache.add(identity.uuid, &identity.name);
        let eid = self.0.core.next_eid;
        self.0.core.next_eid += 1;
        // Spawn: level.dat or config, on the top solid block
        // (`PlayerList.placeNewPlayer` → `respawn` position).
        let spawn = self.spawn_block();
        // Spawn view was queued by `SpawnPrepare`; only re-queue if not yet resident.
        if !self.spawn_area_ready() {
            self.queue_spawn_area();
        }
        // Auto-scale framed chunk LRU cache for active player count (`DW1`).
        let target_cache_cap = (self.0.players.players.len() + 1).saturating_mul(64).max(2048);
        self.overworld_mut().world.ensure_framed_cache_cap(target_cache_cap);
        // `PrepareSpawnTask` resolves the join position from the spawn area it
        // WAITED for (`Preparing.tick` → `Ready`, `PrepareSpawnTask`;
        // `Ready.spawn` then `player.snapTo(this.spawnPosition, …)`), and
        // `SpawnPrepare` already gates CONFIGURATION, so the chunk is normally
        // resident here.
        //
        // Do NOT read the height through `top_solid` though: its documented
        // missing-chunk fallback is `HeightRange::max_y()` (320 in 26.2), so a
        // first join that beat the chunk delivery — the fresh-world case, where
        // generation takes ~30 s — teleported the player to y=321 and dropped
        // them from there. That is bug sheet row 4. `top_solid_opt` returns
        // `None` instead, and the fallback is the level's OWN spawn Y (the
        // `level.dat` value or the config one), never the build ceiling.
        let surface = self.overworld().world.top_solid_opt(spawn.x, spawn.z);
        let y = surface.unwrap_or(spawn.y);
        let pos = Vec3 { x: spawn.x as f64 + 0.5, y: y.max(-60) as f64, z: spawn.z as f64 + 0.5 };

        let vd = crate::play::requested_view_distance(
            client_info.view_distance as i32,
            self.0.core.config.view_distance,
        );
        // `Entity.random` (`Entity`) — the player's own per-entity
        // stream, seeded from the base seed and the eid like every entity's
        // (`entities::entity_random_stream`).
        let mut random = crate::gameplay::entities::entity_random_stream(self.rng_base(), eid);
        // `Player.enchantmentSeed` = `this.random.nextInt()`
        // (`Player`), refreshed on enchant use
        // (`resetEnchantmentSeed`).
        let enchantment_seed = (random.next_u32() as i32 & 0x7fff_ffff).max(1);
        // `Player.readAdditionalSaveData` / `Entity.load` (`Pos`, `Dimension`): the saved position and level are read here, before
        // the literal, because the tracking view and the first-good position are built from them.
        let saved = beichen_player::save::read(&pd.root);
        let level_id = saved
            .dimension
            .as_deref()
            .and_then(|d| self.level_for_dimension(d))
            .unwrap_or(crate::level::LevelId::OVERWORLD);
        let pos = saved.pos.unwrap_or(pos);
        let mut player = Player {
            conn: handle.clone(),
            conn_id: conn,
            identity: identity.clone(),
            eid,
            random,
            pos,
            level: level_id,
            last_death_location: None,
            y_rot: self.spawn_angles().0,
            x_rot: self.spawn_angles().1,
            on_ground: false,
            horizontal_collision: false,
            delta: Vec3::default(),
            expected_dist: Vec3::default(),
            is_flying: false,
            may_fly: None,
            fly_speed: 0.05,
            awaiting_teleport: 0,
            awaiting_pos: None,
            awaiting_teleport_time: 0,
            first_good: pos,
            last_good: pos,
            client_loaded: false,
            waiting_for_respawn: false,
            respawn_chunk_wait: None,
            client_load_timeout: 60,
            burp_delay_ticks: 0,
            burp_pitch: 0.95,
            next_chat_index: 0,
            received_move_packet_count: 0,
            received_position_this_tick: false,
            known_move_packet_count: 0,
            step_contact_dy: 0.0,
            gamemode: self.0.core.config.gamemode_id(),
            previous_gamemode: None,
            requested_view_distance: vd,
            view: TrackingView { center: player_chunk(pos), view_distance: vd },
            chunk_sender: {
                let mut cs = beichen_player::chunk_stream::ChunkSender::default();
                cs.set_level(level_id.0);
                cs.max_send_rate_per_sec = self.0.core.knobs.paper_global.player_max_chunk_send_rate;
                cs.max_load_rate_per_sec = self.0.core.knobs.paper_global.player_max_chunk_load_rate;
                cs
            },
            view_loads: true,
            keepalive: KeepAliveState::default(),
            last_action: std::time::Instant::now(),
            inventory: crate::pd_slots::pd_to_inventory(&pd.inventory),
            ender_items: {
                // `PlayerEnderChestContainer` off the same file.
                let mut arr: [mc_protocol::item::Slot; 27] =
                    std::array::from_fn(|_| mc_protocol::item::Slot(None));
                for (i, s) in pd.ender_items.iter().cloned().enumerate().take(27) {
                    arr[i] = s;
                }
                arr
            },
            // `ServerPlayer.readAdditionalSaveData` `post_effects` (`ServerPlayer`). Vanilla
            // reads `Codec.list(Identifier.CODEC)`, which fails as a whole on any bad element.
            post_effects: pd
                .root
                .get_list("post_effects")
                .and_then(|l| l.iter().map(|t| t.as_str()?.parse::<mc_protocol::Identifier>().ok()).collect::<Option<Vec<_>>>())
                .unwrap_or_default(),
            post_effects_dirty: true,
            shared_flag_bits: 0,
            pose: crate::player::pose::STANDING,
            forced_pose: None,
            health: 20.0,
            food: 20,
            saturation: 5.0,
            // `ServerPlayer.lastSentHealth = -1.0E8F` (`ServerPlayer`):
            // the first gated tick always sends.
            last_teleport_relatives: 0,
            last_sent_health: -1.0e8,
            last_sent_food: -99999999,
            last_sent_sat_zero: true,
            xp_progress: 0.0,
            xp_level: 0,
            xp_total: 0,
            score: pd.root.get_int("Score").unwrap_or(0),
            hurt_marked: false,
            velocity_sync: false,
            fall_distance: 0.0,
            step: beichen_world::game_event::StepTracker::default(),
            experience_consumed: false,
            input_shift: false,
            first_tick: false,
            locator_icon: mc_protocol::packets::tracked_waypoint::WaypointIcon::null(),
            waypoint_remake: false,
            last_use_on: None,
            input_sprint: false,
            input_forward: false,
            input_backward: false,
            input_left: false,
            input_right: false,
            input_jump: false,
            declared_input: None,
            ac_pending_move: None,
            ac_move_colliders: Vec::new(),
            ac_seen_client_tick_end: false,
            last_vehicle: None,
            active_location: Vec::new(),
            attr_inputs: None,
            last_block_pos: None,
            vehicle_first_good: pos,
            vehicle_last_good: pos,
            vehicle_position_last_reset_at: 0,
            client_is_floating: false,
            above_ground_tick_count: 0,
            client_vehicle_is_floating: false,
            above_ground_vehicle_tick_count: 0,
            vehicle: None,
            passengers: Vec::new(),
            boarding_cooldown: 0,
            chat_spam_count: 0,
            command_spam_count: 0,
            drop_throttle: beichen_player::conn::TickThrottler::new(20, 1480),
            locale: client_info.locale.clone(),
            // `ClientInformation` from configuration: the skin-part bitmask and main hand
            // the `Avatar` entity data carries (`ServerPlayer.updateOptions`).
            model_customisation: client_info.skin_parts,
            main_hand: beichen_player::humanoid_arm_id(client_info.main_hand),
            client_options: beichen_player::ClientOptions {
                view_distance: client_info.view_distance,
                chat_visibility: client_info.chat_visibility,
                chat_colors: client_info.chat_colors,
                text_filtering: client_info.text_filtering,
                allows_listing: client_info.allows_listing,
                particle_status: client_info.particle_status,
            },
            plugin_channels: channels,
            handshake,
            hidden_entities: Default::default(),
            hidden_tab_entries: Default::default(),
            skin_hidden: false,
            skin_mask_bypass: false,
            hidden_by_default: false,
            container_silent_viewers: None,
            hidden_command_paths: Vec::new(),
            brand,
            last_sent_tick: 0,
            moved_chunk: true,
            op_level: self.0.core.ops.level_of(&identity.uuid, &identity.name),
            perms: None,
            meta_dirty: false,
            meta_shadow: Default::default(),
            equipment_dirty: false,
            equipment_changed: [false; 6],
            last_equipment: Default::default(),
            // E1 health/death/effects state (defaults = fresh vanilla player;
            // `Server::tick` (health::tick_player_shim) drives them).
            open_menu: None,
            container_counter: 1,
            // `Player.enchantmentSeed` — drawn above from the player's own
            // `Entity.random` stream (`Player`).
            enchantment_seed,
            effects: mc_rules::effects::EffectMap::new(),
            raid_omen_position: None,
            attributes: mc_rules::attributes::AttributeMap::player(),
            food_data: mc_rules::food::FoodData::default(),
            exhaustion: 0.0,
            absorption: 0.0,
            dead: false,
            disconnected: false,
            // `ServerPlayer` is a fresh object at join: `Entity.tickCount` = 0.
            tick_count: 0,
            damage_cooldown_time: 0,
            last_hurt: 0.0,
            // `Entity.getAirSupply` default 300 (LivingEntity max air).
            air_supply: 300,
            drowning_ticks: 0,
            // `SynchedEntityData` starts `DATA_EFFECT_PARTICLES`/`DATA_EFFECT_AMBIENCE`
            // at `List.of()`/`false` (`LivingEntity`), so a
            // `set` with the same value never dirties; seeding the shadow
            // identically keeps the first `update_invisibility_status` call
            // from emitting a phantom particles-only packet.
            effect_particles_shadow: Some((Vec::new(), false)),
            crystal_sound_intensity: 0.0,
            last_crystal_sound_tick: 0,
            fire_ticks: 0,
            ticks_frozen: 0,
            is_in_powder_snow: false,
            stuck_speed_multiplier: mc_data::math::Vec3::default(),
            xp_pickup_delay: 0,
            game_ticks: 0,
            destroying: None,
            destroy_start_tick: 0,
            delayed_destroy: None,
            last_sent_destroy_state: -1,
            // `Direction.DOWN.ordinal()` — ServerPlayerGameMode.
            destroy_direction: 0,
            xp_dirty: false,
            last_level_up_tick: 0,
            pending_level_up_volume: None,
            meta_queue: Vec::new(),
            stuck: Default::default(),
            last_fall_distance: 0.0,
            last_hurt_fall_distance: 0.0,
            combat: Default::default(),
            last_hurt_by_mob: None,
            last_hurt_mob: None,
            last_damage: None,
            last_climbable: None,
            craft_grid: Default::default(),
            craft_result: Default::default(),
            respawn_point: None,
            sleeping_pos: None,
            sleep_timer: 0,
            // `ServerPlayer.getStats()` — loaded from `<world>/players/stats/<uuid>.json`
            // (`ServerStatsCounter`, `PlayerList`'s load path).
            stats: stats.unwrap_or_else(|| {
                beichen_world::stats::ServerStatsCounter::read(&self.overworld().world.dir, &identity.uuid)
            }),
            use_item_stack: None,
            // `LivingEntity.DATA_LIVING_ENTITY_FLAGS` default 0
            // (`LivingEntity`).
            living_flags: 0,
            use_item_hand: 0,
            use_item_remaining: 0,
            block_changed_ack_pending: -1,
            item_cooldowns: HashMap::new(),
            attack_strength_ticks: 0,
            swing_state: Default::default(),
            auto_spin_attack_ticks: 0,
            auto_spin_attack_dmg: 0.0,
            auto_spin_attack_stack: None,
            impulse_impact: None,
            impulse_grace: 0,
            auto_spin_prev_pos: pos,
            fall_fly_ticks: 0,
            camera: None,
            last_known_speed: Vec3::default(),
            last_known_position: None,
            recent_kinetic_enemies: HashMap::new(),
            last_mainhand_item: None,
            use_item_duration: 0,
            // `Entity.portalCooldown` / `portalProcess` / `ServerPlayer`
            // dimension-change bookkeeping (Phase 10 D1/D2).
            portal_cooldown: 0,
            portal_process: None,
            seen_credits: false,
            won_game: false,
            spawn_extra_particles_on_fall: false,
            edge_tcp_telemetry: None,
            edge_client_meta: None,
            ac_ping_seq: 0,
            ac_pending_pings: std::collections::VecDeque::new(),
            fishing: None,
            health_score: None,
            entered_nether_position: None,
            starting_to_fall_position: None,
            // `ServerPlayer.readAdditionalSaveData` (`ServerPlayer`):
            // `last_explosion_impact_pos` feeds the next FALL_AFTER_EXPLOSION.
            entered_lava_on_vehicle_position: None,
            current_explosion_impact_pos: beichen_player::entity::nbt::read_vec3(
                pd.root.get("last_explosion_impact_pos"),
            ),
            current_explosion_cause: None,
            levitation_start_pos: None,
            levitation_start_time: 0,
            // `ServerPlayer.readAdditionalSaveData`'s `warden_spawn_tracker`
            // (`ServerPlayer`).
            warden_spawn_tracker: pd
                .root
                .get_compound("warden_spawn_tracker")
                .map(beichen_player::warden_spawn_tracker::WardenSpawnTracker::from_nbt)
                .unwrap_or_default(),
            // `ServerPlayer.addAdditionalSaveData`'s `ShoulderEntityLeft`/`_Right`
            // (`ServerPlayer`), read back by `Player.readAdditionalSaveData`.
            shoulder_entity_left: pd.root.get_compound("ShoulderEntityLeft").cloned(),
            shoulder_entity_right: pd.root.get_compound("ShoulderEntityRight").cloned(),
            time_entity_sat_on_shoulder: 0,
            tablist_name: None,
            chat_name: None,
            advancement_name: None,
            advancement_guest: None,
            // `Entity.load`'s `Tags` list (`Entity`).
            tags: pd
                .root
                .get_list("Tags")
                .map(|l| l.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            is_bot: false,
            bot_input: Default::default(),
            bot_jump_cooldown: 0,
        };
        // `Player.readAdditionalSaveData` / `ServerPlayer.readAdditionalSaveData`: the rest of the saved state, before the packets
        // that carry it (the game type and last death location go out on `Login`).
        beichen_player::save::apply(&saved, &mut player);

        // 1) `ClientboundLoginPacket` (hardcore, dimension, view/sim dist,
        //    etc.). `showDeathScreen` is the negated `immediate_respawn` rule
        //    of the level the player joins (`PlayerList`):
        //    `boolean immediateRespawn = gameRules.get(GameRules.IMMEDIATE_RESPAWN);`
        //    … `new ClientboundLoginPacket(…, reducedDebugInfo, !immediateRespawn, doLimitedCrafting, …)`.
        player.conn.send(wp::Login::ID, &wp::Login {
            player_id: eid,
            hardcore: self.0.core.config.hardcore || self.overworld().world.level_dat.hardcore,
            levels: self.0.worlds.levels.iter().map(|l| l.dimension.clone()).collect(),
            max_players: self.0.core.config.max_players,
            chunk_radius: self.0.core.config.view_distance,
            simulation_distance: self.0.core.config.simulation_distance,
            reduced_debug_info: crate::world::gamerules::get_bool(
                &self.0.core.gamerules,
                "reduced_debug_info",
            ),
            show_death_screen: !crate::world::gamerules::get_bool(
                &self.0.core.gamerules,
                crate::world::gamerules::rules::IMMEDIATE_RESPAWN,
            ),
            do_limited_crafting: crate::world::gamerules::get_bool(
                &self.0.core.gamerules,
                "limited_crafting",
            ),
            common: wp::CommonPlayerSpawnInfo {
                dimension_type: self.level(player.level).dimension_type,
                dimension: self.level(player.level).dimension.clone(),
                game_type: wp::GameType(player.gamemode),
                previous_game_type: player.previous_gamemode.map(wp::GameType),
                is_flat: player.level == crate::level::LevelId::OVERWORLD
                    && self.0.core.config.is_flat_world(),
                // The join also carries `Player.lastDeathLocation`
                // (`Player`); a fresh player has none.
                last_death_location: player.last_death_location.clone(),
                portal_cooldown: 0,
                sea_level: self.level(player.level).spec.sea_level,
            },
            // Reflect the resolved authentication mode (`usesAuthentication()`).
            online_mode: self.0.core.config.online_mode,
            enforces_secure_chat: false,
        });

        // 2) difficulty
        let is_hardcore = self.0.core.config.hardcore || self.overworld().world.level_dat.hardcore;
        player.conn.send(wp::ChangeDifficulty::ID, &wp::ChangeDifficulty {
            difficulty: wp::Difficulty(if is_hardcore { 3 } else { self.0.core.config.difficulty_id() }),
            locked: is_hardcore,
        });

        // 3) abilities (vanilla `PlayerAbilities` flags; walking 0.1,
        //    flying 0.05).
        player.update_abilities();
        // `ServerPlayer.onUpdateAbilities` (`ServerPlayer`)
        // also recomputes `updateInvisibilityStatus`: a player saved as
        // spectator joins invisible to every tracker. The `Player` is still
        // local (inserted below), so the bit goes straight onto the struct —
        // `health::update_invisibility_status` only ever recomputes this
        // same result once the player is in `self.0.players`.
        if player.gamemode == crate::player::GAMEMODE_SPECTATOR {
            player.shared_flag_bits |= crate::player::shared_flags::INVISIBLE;
            player.meta_dirty = true;
        }

        // 4) held slot (hotbar 0).
        player.conn.send(wp::SetHeldSlot::ID, &wp::SetHeldSlot { slot: 0 });

        // 5) `ClientboundUpdateRecipesPacket` (`PlayerList`):
        //    the synchronized `RecipePropertySet`s + the stonecutter entries
        //    (`RecipeManager.getSynchronizedItemProperties` /
        //    `getSynchronizedStonecutterRecipes`).
        self.send_update_recipes(&player);

        // 6) `EntityEvent` op level + filtered command tree.
        //    Vanilla `PlayerList.sendPlayerPermissionLevel` (`PlayerList`,
        //    `PlayerList`).
        self.emit_permission_level(&player);

        // 8) `set_default_spawn_position` (respawn anchor = world spawn).
        player.conn.send(wp::SetDefaultSpawnPosition::ID, &self.default_spawn_packet(spawn));

        // 9) `player_position` teleport — the client must ack before
        //    movement is trusted (`updateAwaitingTeleport` in
        //    ServerGamePacketListenerImpl).
        player.awaiting_teleport = 1;
        player.awaiting_pos = Some(pos);
        player.awaiting_teleport_time = self.0.core.tick_count;
        player.conn.send(wp::PlayerPosition::ID, &wp::PlayerPosition {
            teleport_id: 1,
            change: wp::PositionMoveRotation {
                pos,
                delta: Vec3::default(),
                y_rot: player.y_rot,
                x_rot: player.x_rot,
            },
            relatives: wp::Relatives(0),
        });

        // 10) `PlayerList.sendLevelInfo`'s weather trio (`PlayerList`): sent only while
        //     the level rains, ahead of the chunk sentinel. A client joining mid-storm must know, or it
        //     draws clear skies until the level next changes.
        {
            let (raining, rain_level, thunder_level) = {
                let l = self.level(player.level);
                (l.world.weather.raining, l.world.rain_level, l.world.thunder_level)
            };
            if raining {
                player.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 1, param: 0.0 });
                player.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 7, param: rain_level });
                player.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 8, param: thunder_level });
            }
        }
        // 10c) `GameEvent 13` — "wait for level chunks" sentinel (`PlayerList`); the client
        //      answers with `player_loaded` when the spawn area lands.
        player.conn.send(wp::GameEvent::ID, &wp::GameEvent { event: 13, param: 0.0 });

        // `player.set-hidden-by-default`: a subject a guest flagged stays out of this newcomer's replay and
        // tracking, and a flagged newcomer reaches no viewer's tab list or tracker. The guest shows the pairs
        // again for the viewers it allows, on `player-join`.
        let newcomer_hidden = self.0.players.hidden_by_default.contains(&identity.uuid);
        player.hidden_by_default = newcomer_hidden;
        if newcomer_hidden && matches!(self.0.core.config.forwarding, beichen_net::config::Forwarding::Velocity { .. }) {
            Self::send_proxy_visibility(&player);
        }
        for other in self.0.players.players.values() {
            if self.0.players.hidden_by_default.contains(&other.identity.uuid) {
                player.hidden_entities.insert(other.eid);
                player.hidden_tab_entries.insert(other.eid);
            }
        }
        if newcomer_hidden {
            for other in self.0.players.players.values_mut() {
                other.hidden_entities.insert(eid);
                other.hidden_tab_entries.insert(eid);
            }
        }

        // 11) `PlayerInfoUpdate` add-player — self + everyone already on.
        player.conn.send(wp::PlayerInfoUpdate::ID, &wp::PlayerInfoUpdate {
            actions: info_add_actions(),
            entries: info_entries_all(self, &player),
        });

        // Tell existing players about the newcomer. When the newcomer is
        // skin-hidden, authorized bypass viewers still receive real textures.
        if !newcomer_hidden {
            let mut body_masked = Vec::with_capacity(64);
            wp::PlayerInfoUpdate {
                actions: info_add_actions(),
                entries: vec![info_entry_add_for(&player, false)],
            }
            .encode(&mut body_masked);
            let add_masked = Bytes::from(body_masked);
            let mut add_unmasked: Option<Bytes> = None;
            for other in self.0.players.players.values() {
                if player.skin_hidden && other.skin_mask_bypass {
                    let buf = add_unmasked.get_or_insert_with(|| {
                        let mut b = Vec::with_capacity(64);
                        wp::PlayerInfoUpdate {
                            actions: info_add_actions(),
                            entries: vec![info_entry_add_for(&player, true)],
                        }
                        .encode(&mut b);
                        Bytes::from(b)
                    });
                    other.conn.send_shared(wp::PlayerInfoUpdate::ID, buf.clone());
                } else {
                    other.conn.send_shared(wp::PlayerInfoUpdate::ID, add_masked.clone());
                }
            }
        }

        // 12) `set_time` (advance_time-aware) + `initialize_border` (the
        // real `Server.border` model — Meetups overrides per round).
        send_set_time(&player.conn, self.world_age_wire(), self.clock_updates_full());
        let border_pkt = self.level(player.level).border.initialize_packet();
        player.conn.send(up::InitializeBorder::ID, &border_pkt);
        // `ServerTickRateManager.updateJoiningPlayer`
        // (`ServerTickRateManager`): a client joining a frozen or
        // re-rated server starts in the same state.
        crate::tickrate::send_to_joining_player(&player.conn, &self.0.core.tickrate);

        // 13) inventory + attributes + health.
        player.sync_inventory();
        // Ensure any persisted non-default or permanently-modified syncable
        // attributes (e.g. `minecraft:max_health = 40.0` from Double Health) are
        // materialized (so pairing snapshots, `send_all_player_info`, and
        // respawns include them) and sent BEFORE `SetHealth` so the client
        // immediately renders the true heart bar on reconnect.
        if player.attributes.materialize_non_default_syncable() {
            let mut attrs: Vec<wp::AttributeSnapshot> = player
                .attributes
                .syncable_instances()
                .filter(|inst| {
                    inst.base_value() != inst.supplier_base()
                        || inst.permanent_modifiers().next().is_some()
                })
                .map(crate::gameplay::health::attribute_snapshot)
                .collect();
            if !attrs.is_empty() {
                attrs.sort_by_key(|a| a.attribute);
                player.conn.send(
                    wp::UpdateAttributes::ID,
                    &wp::UpdateAttributes { entity_id: eid, attributes: attrs },
                );
            }
        }
        // A saved corpse receives its first health update from `ServerPlayer.doTick`
        // (`ServerPlayer`), not a replay of
        // `die`. Zero health is enough for the client's GUI to handle respawn.
        if !player.dead {
            player.sync_health();
        }
        player.sync_xp();

        // Register into tables before the game hook so `players` is complete.
        let mut tracked = TrackedEntity::new(eid, player_type_id(), "minecraft:player", pos, player.level);
        // `ChunkMap.TrackedEntity` range: vanilla `EntityType.clientTrackingRange`
        // (`EntityType` builder); Paper/Spigot category range scaled by
        // `entity-broadcast-range-percentage` (`SpigotWorldConfig`).
        tracked.range = crate::gameplay::entities::tracking_range_for_knobs(self.level_knobs(player.level), "minecraft:player");
        // `ServerPlayer` is a `LivingEntity`: `SteppedInterpolationHandler.create` gives it the stepped
        // tracker on the server (`LivingEntity`, `SteppedInterpolationHandler`).
        tracked.enable_stepped();
        // `ServerEntity` constructor (ServerEntity): the baseline is the player as it stands now, and
        // `needsSync` is clear (a fresh `Entity`, Entity). `TrackedEntity::new` starts with `needs_sync` set and a
        // zero motion baseline, so the first `sendChanges` pass would send the gravity residue to every viewer.
        tracked.init_from_entity(
            player.pos,
            player.y_rot,
            player.x_rot,
            player.y_rot,
            player.on_ground,
            player.delta,
            beichen_player::entity::track_deltas_for("minecraft:player"),
        );
        self.0.players.tracker.tracked.insert(eid, tracked);
        self.0.players.conn_eid.insert(conn, eid);
        self.0.players.player_uuid_index.insert(player.identity.uuid, eid);
        index_player_name(&mut self.0.players.player_name_index, &player.identity.name, eid);
        // `ServerPlayer` constructor → `updateOptions` (`ServerPlayer`): the owner's own skin
        // parts and main hand ride its first entity-data flush (`queue_client_model_options`).
        player.queue_client_model_options();
        let join_level = player.level;
        self.0.players.players.insert(eid, player);
        self.level_mut(join_level).player_order.insert(eid);
        crate::anticheat_bridge::on_player_join(self, eid);
        self.mob_ai_players_changed();
        // `ServerLevel.onTrackingStart` → `updateSleepingPlayerList` (ServerLevel).
        crate::gameplay::sleep::update_sleeping_player_list(self, join_level);
        // `ServerLevel.onTrackingStart` → waypoint manager (`ServerLevel`).
        crate::gameplay::waypoints::on_join(self, eid);
        // `ServerTickRateManager.updateJoiningPlayer`.

        crate::gameplay::advancements::on_join(self, eid, advancements, &pd.root);
        // `player.getRecipeBook().sendInitialRecipeBook(player)`
        // (`PlayerList`): the settings packet then the replace-all
        // `ClientboundRecipeBookAddPacket`, right after the playerdata load.
        crate::gameplay::advancements::send_initial_recipe_book(self, eid);
        crate::scoreboard::send_join_state(self, eid);
        crate::gameplay::player_persist::load(self, eid, &pd.root);

        // Paper `PlayerList.sendAllPlayerInfo` (`PlayerList` #20,
        // `PlayerList`): full attribute set + held slot + the
        // CraftBukkit tail (reduced-debug entity event, `IMMEDIATE_RESPAWN`
        // game event). The vanilla join only sends `SetHeldSlot` (step 4,
        // `PlayerList`); Paper-only, gated on the base knob. Runs
        // after the player/tracker inserts so the attribute rebuild and the
        // tracker fan-out both see the new player.
        if self.0.core.knobs.base != beichen_paper::KnobBase::Vanilla {
            crate::gameplay::health::send_all_player_info(self, eid);
        }
        // Re-sync any persisted mob effects to the rejoining client and rebuild
        // transient effect attribute modifiers (even under Vanilla base knobs).
        let restored_effects: Vec<wp::UpdateMobEffect> = self
            .0
            .players
            .players
            .get(&eid)
            .map(|p| {
                p.effects
                    .values()
                    .map(|inst| wp::UpdateMobEffect {
                        entity_id: eid,
                        effect: inst.effect as i32,
                        amplifier: inst.amplifier,
                        duration_ticks: inst.duration,
                        ambient: inst.ambient,
                        visible: inst.visible,
                        show_icon: inst.show_icon,
                        blend: false,
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !restored_effects.is_empty() {
            if let Some(p) = self.0.players.players.get(&eid) {
                for pkt in &restored_effects {
                    p.conn.send(wp::UpdateMobEffect::ID, pkt);
                }
            }
            if self.0.core.knobs.base == beichen_paper::KnobBase::Vanilla {
                crate::gameplay::health::refresh_attributes(self, eid);
            }
        }

        // `PlayerList.placeNewPlayer` → `player.getStats().markAllDirty()`
        // (`PlayerList`): the counters loaded from
        // `<world>/players/stats/<uuid>.json` are handed out on the first
        // REQUEST_STATS.
        crate::gameplay::statistics::mark_all_dirty(self, eid);

        // `ChunkMap.addEntity` (ChunkMap):
        //   1. `trackedEntity.updatePlayers` — existing viewers see the
        //      newcomer (their chunks are already in `seen`).
        //   2. `updatePlayerStatus` — EMPTY→Positioned view: cache center
        //      + mark every ready view chunk pending (`applyChunkTrackingView`; a chunk
        //      still loading is marked when it becomes ready).
        //   3. other entities `updatePlayer(new)` — newcomer sees them;
        //      `isChunkTracked` is false while pending, so this is a no-op
        //      until `sendNextChunks` actually writes the chunk.
        // We used to pair *before* marking pending, so `!isPending` was
        // vacuously true and `add_entity` raced the chunk packets.
        self.pair_existing_viewers_to(eid);

        let view = self.0.players.players.get(&eid).unwrap().view;
        self.0.players.players.get(&eid).unwrap().conn.send(
            wp::SetChunkCacheCenter::ID,
            &wp::SetChunkCacheCenter { x: view.center.x, z: view.center.z },
        );
        let mut pending = Vec::new();
        view.for_each(|cp| pending.push(cp));
        // Nearest-first, like the send walk: vanilla spreads the view's
        // PLAYER_LOADING tickets in distance order (`ChunkTaskPriorityQueue`,
        // ChunkMap), so a fresh view's chunks complete
        // centre-out. Queueing in distance order keeps our region workers'
        // FIFO completion order the same, so nearer chunks promote (and are
        // marked pending) before farther ones — the global nearest-first
        // stream the client expects.
        pending.sort_by_key(|cp| {
            let dx = (cp.x - view.center.x) as i64;
            let dz = (cp.z - view.center.z) as i64;
            dx * dx + dz * dz
        });
        let join_level = self.0.players.players.get(&eid).unwrap().level;
        let spectators_load = crate::level::spectators_load_chunks(&self.0.core.gamerules, &self.0.core.knobs);
        let loads = beichen_player::chunk_stream::view_loads_chunks(
            self.0.players.players.get(&eid).unwrap().gamemode,
            spectators_load,
        );
        for cp in pending {
            let world = &mut self.level_mut(join_level).world;
            if loads {
                let prio = beichen_world::chunkio::LoadPriority::for_distance(view.center, cp);
                world.request_view_load_with_priority(cp, prio);
            }
            if world.is_sendable(cp) {
                self.0.players.players.get_mut(&eid).unwrap().chunk_sender.mark_pending(cp);
            }
        }
        self.flush_poi_prefetches(join_level);

        // Vanilla's ticket handover: `updatePlayerStatus` adds the player's
        // `PLAYER_SIMULATION` ticket and starts the tracking view's
        // `PLAYER_LOADING` tickets (ChunkMap →
        // DistanceManager) while the `PLAYER_SPAWN`
        // ticket from `PrepareSpawnTask` is still alive. The port's version:
        // the view's `request_load` pass above has run, so the spawn hold can
        // go — any tick between the reply and here kept these chunks exempt
        // instead of evicting and re-reading them (the spawn-hold gap).
        self.release_spawn_hold_conn(conn);

        self.pair_newcomer_to_existing(eid);
        self.0.players.tracker.mark_dirty(eid);
        self.0.players.tracker.mark_viewer_dirty(eid);

        let mut g = self.0.services.game.take();
        if let Some(g) = g.as_mut() {
            if self.0.services.listen_mask.has(crate::gameplay::EventKind::Join) {
                g.on_join(self, eid);
            }
        }
        self.0.services.game = g;
        if let Some(p) = self.0.players.players.get(&eid)
            && p.op_level >= 2
        {
            let updates = self.0.services.updates.snapshot();
            if !updates.is_empty() {
                for content in beichen_state::update_check::format_chat_lines(&updates) {
                    p.conn.send(
                        up::SystemChat::ID,
                        &up::SystemChat { content, overlay: false },
                    );
                }
            }
        }
        self.refresh_status();
        tracing::info!("{} joined (eid {eid}, conn {conn})", self.0.players.players.get(&eid).unwrap().identity.name);
    }

    /// Keep the status-line `online`/`sample` in sync for the server list ping (called on join/quit and when a
    /// guest flags a player hidden by default). A flagged player (a vanished staff member) is in neither the count
    /// nor the sample: the ping is the same for every client, so it cannot show the player to some and not others.
    pub(crate) fn refresh_status(&self) {
        let mut st = self.0.services.net.status.lock();
        let visible = || {
            self.0
                .players
                .players
                .values()
                .filter(|p| !p.is_bot && !self.0.players.hidden_by_default.contains(&p.identity.uuid))
        };
        st.online = visible().count() as i32;
        st.sample = visible().take(12).map(|p| (p.identity.name.clone(), p.identity.uuid)).collect();
    }

    /// `player.set-hidden-by-default`: flags (or unflags) the player with `uuid`, online or not. The set is what a join
    /// and the status line read; an online player's own copy is what mob targeting reads (`player_entity_ref`).
    pub fn set_hidden_by_default(&mut self, uuid: uuid::Uuid, hidden: bool) {
        if hidden {
            self.0.players.hidden_by_default.insert(uuid);
        } else {
            self.0.players.hidden_by_default.remove(&uuid);
        }
        let forwarded = matches!(self.0.core.config.forwarding, beichen_net::config::Forwarding::Velocity { .. });
        for p in self.0.players.players.values_mut().filter(|p| p.identity.uuid == uuid) {
            if p.hidden_by_default != hidden {
                p.hidden_by_default = hidden;
                if forwarded {
                    Self::send_proxy_visibility(p);
                }
            }
        }
    }

    /// The edge consumes this private control packet on the subject's own
    /// backend leg. No other viewer is told who is hidden.
    fn send_proxy_visibility(p: &Player) {
        let payload = format!("{}|{}", p.identity.uuid, u8::from(p.hidden_by_default));
        p.conn.send(mc_data::packets::play::clientbound::CUSTOM_PAYLOAD, &up::CustomPayload {
            channel: "beichen:vanish".parse().expect("static channel"),
            payload: Bytes::from(payload),
        });
    }

    /// `ChunkMap.TrackedEntity.updatePlayers` for a newly added player
    /// entity: existing viewers receive `add_entity` (`ChunkMap`).
    /// PlayerInfo for the newcomer was already broadcast, matching
    /// `placeNewPlayer` sending `createPlayerInitializing` *before*
    /// `level.addNewPlayer` (PlayerList).
    fn pair_existing_viewers_to(&mut self, new_eid: i32) {
        let (new_pos, new_chunk) = {
            let p = self.0.players.players.get(&new_eid).unwrap();
            (p.pos, p.chunk_pos())
        };
        let add_body = {
            let p = self.0.players.players.get(&new_eid).unwrap();
            encode_add_entity(
                new_eid, p.identity.uuid, player_type_id(), p.pos,
                p.y_rot, p.x_rot, p.y_rot, 0, p.delta,
            )
        };
        // `sendPairingData` only sends `ClientboundSetEntityDataPacket` when
        // `trackedDataValues` is non-null — `getNonDefaultValues()` found at
        // least one non-default entry (`ServerEntity`,
        // `SynchedEntityData`). An all-default newcomer carries
        // no metadata packet.
        let meta_body = {
            let items = self.0.players.players.get(&new_eid).unwrap().full_metadata();
            if items.is_empty() {
                None
            } else {
                let mut mbody = Vec::with_capacity(64);
                VarInt(new_eid).encode(&mut mbody);
                mc_protocol::metadata::encode_packed(&items, &mut mbody);
                Some(Bytes::from(mbody))
            }
        };
        // `broadcastToPlayer`: a spectator newcomer is not broadcast to
        // non-spectator viewers (same rule as the re-eval paths).
        let new_broadcast = self.entity_broadcast(new_eid);
        // `TrackedEntity.updatePlayers` re-evaluates each viewer with the
        // entity's own tracking range (`this.range` via `updatePlayer`,
        // ChunkMap, reached from addEntity at ChunkMap),
        // the same range the steady-state re-eval paths use. The old literal
        // 160 paired newcomers beyond the knob range at join, then the next
        // dirty re-eval removed them again (add/remove churn for those viewers).
        let Some(range) = self.0.players.tracker.tracked.get(&new_eid).map(|t| t.effective_range()) else { return };
        let extras = self.pairing_extras(new_eid, None);
        let cids: Vec<i32> = self.0.players.players.keys().copied().collect();
        for cid in cids {
            if cid == new_eid {
                continue;
            }
            let other = self.0.players.players.get(&cid).unwrap();
            let elvl = self.entity_level(new_eid);
            if can_track(other, elvl, new_pos, new_chunk, range, new_broadcast) && !other.hides_entity(new_eid) {
                if self.0.players.tracker.tracked.get_mut(&new_eid).unwrap().seen_by.insert(cid) {
                    self.0.players.entity_sync.record_pair(cid, new_eid);
                }
                crate::entity::send_pairing_bundle(&other.conn, add_body.clone(), meta_body.clone(), &extras);
            }
        }
    }

    /// Other entities `updatePlayer(newcomer)` (`ChunkMap`).
    /// No-op while the newcomer's spawn chunks are still pending; pairing
    /// retries from `entity_sync_tick` once `sendNextChunks` fills `seen`.
    fn pair_newcomer_to_existing(&mut self, new_eid: i32) {
        let new_conn = self.0.players.players.get(&new_eid).unwrap().conn.clone();
        let ids: Vec<i32> = self.0.players.tracker.tracked.keys().copied().collect();
        for eid in ids {
            if eid == new_eid {
                continue;
            }
            let Some((epos, echunk, elev)) = self.entity_pos(eid) else { continue };
            let Some(p) = self.0.players.players.get(&new_eid) else { break };
            let range = self.0.players.tracker.tracked.get(&eid).map(|t| t.effective_range()).unwrap_or(160.0);
            let entity_broadcast = self.entity_broadcast(eid);
            if can_track(p, elev, epos, echunk, range, entity_broadcast) && !p.hides_entity(eid) {
                if self.0.players.tracker.tracked.get_mut(&eid).unwrap().seen_by.insert(new_eid) {
                    self.0.players.entity_sync.record_pair(new_eid, eid);
                }
                let (add, meta) = self.add_pairing_packets(eid);
                let extras = self.pairing_extras(eid, Some(new_eid));
                crate::entity::send_pairing_bundle(&new_conn, add, meta, &extras);
            }
        }
    }

    /// `PlayerDataStorage.save` — write one online player's data file
    /// (`<world>/players/data/<uuid>.dat`, `Inventory` + `EnderItems`). The
    /// file is read first so the fields this server does not model survive
    /// the write (`Player.save` keeps them on vanilla; a closed offline view's
    /// write-back depends on the same non-clobbering write).
    pub fn save_player_data(&self, eid: i32) {
        let Some(p) = self.0.players.players.get(&eid) else { return };
        if p.is_bot {
            return;
        }
        self.save_player_snapshot(eid);
        self.save_player_stats_and_advancements_for(eid);
    }

    /// The stats + advancements tail of [`Self::save_player_data`], shared by
    /// the synchronous-disk path and the cache-only drain path.
    fn save_player_stats_and_advancements_for(&self, eid: i32) {
        let Some(p) = self.0.players.players.get(&eid) else { return };
        let uuid = p.identity.uuid;
        let dir = self.overworld().world.dir.clone();
        // Register the queued write NOW, on this thread, like
        // playerdata (`write_player_data`'s in-flight insert) and
        // advancements (`save_player`): `stats.save` puts the bytes in
        // fswriter's `QUEUED` map and bumps the save generation before
        // returning, and only the disk landing stays on the writer.
        // Wrapping it in `fswriter::submit` deferred both to a writer
        // job, so a same-tick duplicate-login rejoin (which kicks this
        // session above and reloads in `join_player`) read the stale
        // disk file whenever the writer queue had not run that job yet
        // — the kicked session's leave was overwritten by the new
        // session's quit, losing a count.
        if let Err(e) = p.stats.save(&dir, &uuid) {
            tracing::warn!("stats save failed: {e}");
        }
        crate::gameplay::advancements::save_player(self, eid);
    }

    /// Lay one player's live view over a base `PlayerData` (its cached or
    /// freshly read file root) and queue the write. The merge itself is
    /// in-memory; gzip + disk happen on the fs-writer / checkpoint writer.
    /// Returns `false` when the player has no save view (nothing written).
    fn write_player_snapshot_over(&self, eid: i32, mut data: beichen_world::playerdata::PlayerData) -> bool {
        let Some(p) = self.0.players.players.get(&eid) else { return false };
        let dir = &self.overworld().world.dir;
        let Some(view) = self.player_save_root(eid) else { return false };
        data.ender_items = p.ender_items.to_vec();
        data.inventory = crate::pd_slots::inventory_to_pd(&p.inventory);
        // A key the view omits (no tag, no effects, no respawn point, no explosion impact, no mount, no pearl...) must not
        // come back from the file, so every key the view can write is cleared before the view is laid over the file's
        // other fields (`PLAYER_VIEW_KEYS`).
        for key in Self::PLAYER_VIEW_KEYS {
            data.root.remove(key);
        }
        for (key, tag) in view.iter() {
            data.root.insert(key, tag.clone());
        }
        if let Err(e) = beichen_world::playerdata::write_player_data(dir, &p.identity.uuid, &data) {
            tracing::warn!("playerdata save failed for {}: {e}", p.identity.name);
        }
        true
    }

    fn save_player_snapshot(&self, eid: i32) {
        let Some(p) = self.0.players.players.get(&eid) else { return };
        if p.is_bot { return; }
        let dir = self.overworld().world.dir.clone();
        // A file that cannot be read now is kept as it is: an empty view laid over it would replace the only copy (see `join_player`).
        match beichen_world::playerdata::load_player_data(&dir, &p.identity.uuid) {
            Ok(data) => {
                self.write_player_snapshot_over(eid, data);
            }
            Err(e) => tracing::error!("playerdata save skipped for {}: the file cannot be read: {e}", p.identity.name),
        }
    }

    /// Cache-only snapshot for the bounded drains (checkpoint step and the
    /// housekeeping autosave): never reads or gunzips a player file on the
    /// tick thread. A cache miss primes asynchronously on the fs-writer and
    /// answers [`PlayerSnapshotOutcome::Deferred`] — the caller re-queues
    /// the player fairly instead of merging over an empty base, so unknown
    /// NBT fields are preserved exactly as the join-time load read them.
    fn save_player_snapshot_cached(&self, eid: i32) -> PlayerSnapshotOutcome {
        use beichen_world::playerdata::CachedPlayerData;
        let Some(p) = self.0.players.players.get(&eid) else { return PlayerSnapshotOutcome::Skipped };
        if p.is_bot { return PlayerSnapshotOutcome::Skipped; }
        let dir = self.overworld().world.dir.clone();
        match beichen_world::playerdata::cached_player_data(&dir, &p.identity.uuid) {
            CachedPlayerData::Ready(data) => {
                self.write_player_snapshot_over(eid, data);
                PlayerSnapshotOutcome::Saved
            }
            CachedPlayerData::Priming => PlayerSnapshotOutcome::Deferred,
            CachedPlayerData::Unreadable => {
                tracing::error!(
                    "playerdata save skipped for {}: the file cannot be read",
                    p.identity.name
                );
                PlayerSnapshotOutcome::Skipped
            }
        }
    }

    /// Full cache-only save for the bounded drains: snapshot as in
    /// [`Self::save_player_snapshot_cached`], plus the stats/advancements
    /// tail once the snapshot is queued. Returns `false` only when deferred
    /// for priming (caller re-queues the player); gone/bot/unreadable settle
    /// as `true` exactly like the synchronous path settling them.
    fn save_player_data_cached(&self, eid: i32) -> bool {
        match self.save_player_snapshot_cached(eid) {
            PlayerSnapshotOutcome::Saved => {
                self.save_player_stats_and_advancements_for(eid);
                true
            }
            PlayerSnapshotOutcome::Deferred => false,
            PlayerSnapshotOutcome::Skipped => true,
        }
    }

    /// Cache-first quit save for [`Self::remove_player`]: uses the fast
    /// in-memory `save_player_data_cached` path whenever the player's base
    /// file is cached, and on a cache miss (`Deferred`) offloads the base
    /// read-merge-write to the fs-writer while keeping the overlay visible in
    /// `pending_quit` for quick rejoins and shutdown drains.
    fn save_player_data_on_quit(&self, eid: i32) {
        if self.save_player_data_cached(eid) {
            return;
        }
        let Some(p) = self.0.players.players.get(&eid) else { return };
        if p.is_bot {
            return;
        }
        if let Some(view) = self.player_save_root(eid) {
            let dir = &self.overworld().world.dir;
            beichen_world::playerdata::queue_deferred_quit_save(
                dir,
                &p.identity.uuid,
                &p.identity.name,
                beichen_world::playerdata::QuitOverlay {
                    ender_items: p.ender_items.to_vec(),
                    inventory: crate::pd_slots::inventory_to_pd(&p.inventory),
                    view,
                    clear_keys: Self::PLAYER_VIEW_KEYS,
                },
            );
        }
        self.save_player_stats_and_advancements_for(eid);
    }

    /// Build a live player's merged `PlayerData` root compound in memory (using the
    /// in-process `WRITTEN` cache so no disk read occurs) and encode it to named NBT
    /// bytes for Tier 2 `memfd` handoff.
    pub(crate) fn encode_player_data_for_handoff(&self, eid: i32) -> Option<Vec<u8>> {
        let p = self.0.players.players.get(&eid)?;
        let dir = self.overworld().world.dir.clone();
        let view = self.player_save_root(eid)?;
        let mut data = beichen_world::playerdata::load_player_data(&dir, &p.identity.uuid)
            .unwrap_or_else(|_| beichen_world::playerdata::PlayerData::empty());
        let ender = p.ender_items.to_vec();
        let inv = crate::pd_slots::inventory_to_pd(&p.inventory);
        for key in Self::PLAYER_VIEW_KEYS {
            data.root.remove(key);
        }
        for (key, tag) in view.iter() {
            data.root.insert(key, tag.clone());
        }
        beichen_world::playerdata::put_items(&mut data.root, &ender, &inv);
        let mut out = Vec::new();
        mc_nbt::write_named("", &data.root, &mut out).ok()?;
        Some(out)
    }

    /// Every top-level key `player_save_root` can write, whether it is always written or only when the player has that state.
    /// `save_player_data` clears these from the file before it lays the view over it, so a key the player no longer has
    /// (no effects, no respawn point, no tag, no pearl, no mount...) does not come back from the previous save. The keys
    /// are the writers' own: `beichen-player` `save::write`, `player_persist::save`, `shoulder::write_shoulder_nbt`,
    /// `put_items`, and the inserts in `player_save_root`. Keep this list next to them. The `stale_playerdata_keys` test
    /// checks every key of a fresh player's view is listed here, and that the conditional keys are cleared.
    pub const PLAYER_VIEW_KEYS: &[&str] = &[
        "AbsorptionAmount", "Air", "Brain", "DataVersion", "DeathTime", "Dimension", "EnderItems", "FallFlying", "Fire",
        "Health", "HurtTime", "Inventory", "Invulnerable", "LastDeathLocation", "Motion", "OnGround", "PortalCooldown",
        "Pos", "Rotation", "RootVehicle", "ShoulderEntityLeft", "ShoulderEntityRight", "SelectedItemSlot", "SleepTimer",
        "Score", "Tags", "TicksFrozen", "UUID", "XpLevel", "XpP", "XpSeed", "XpTotal", "abilities", "active_effects",
        "attributes", "current_explosion_impact_pos", "current_impulse_context_reset_grace_time", "ender_pearls",
        "entered_nether_pos", "fall_distance", "foodExhaustionLevel", "foodLevel", "foodSaturationLevel", "foodTickTimer",
        "invulnerable_time", "last_explosion_impact_pos", "last_hurt_by_player", "last_hurt_by_player_memory_time",
        "playerGameType", "post_effects", "previousPlayerGameType",
        "raid_omen_position", "recipeBook", "respawn", "seenCredits", "spawn_extra_particles_on_fall",
        "warden_spawn_tracker",
    ];

    /// The player's save compound: `Entity.saveWithoutId` plus `LivingEntity`, `Player` and `ServerPlayer.addAdditionalSaveData`
    /// for the keys this server models. `save_player_data` writes it into the playerdata file, and `data get entity` prints it
    /// (`NbtPredicate.getEntityTagToCompare`, which adds only `SelectedItem`).
    pub fn player_save_root(&self, eid: i32) -> Option<Compound> {
        let p = self.0.players.players.get(&eid)?;
        let mut root = Compound::new();
        // `Dimension` is the player's level id (`ServerPlayer`).
        let level = self.level(p.level);
        let dim_id = format!("{}:{}", level.dimension.namespace, level.dimension.path);
        beichen_player::save::write(p, &dim_id, &mut root);
        crate::gameplay::player_persist::save(self, eid, &mut root);
        // `Entity.saveWithoutId`'s `Tags` list, written only when there is a tag (`Entity`).
        if !p.tags.is_empty() {
            root.insert(
                "Tags",
                mc_nbt::Tag::List(mc_nbt::List::from_vec(p.tags.iter().map(|t| mc_nbt::Tag::String(t.clone())).collect())),
            );
        }
        // `ServerPlayer.addAdditionalSaveData` `post_effects` (`ServerPlayer`).
        root.insert(
            "post_effects",
            mc_nbt::Tag::List(mc_nbt::List::from_vec(
                p.post_effects.iter().map(|id| mc_nbt::Tag::String(id.to_string())).collect(),
            )),
        );
        // `Player.addAdditionalSaveData`'s `Score` (`Player`): `getScore()`.
        root.put_int("Score", p.score);
        // `ServerPlayer.addAdditionalSaveData`'s `warden_spawn_tracker` (`ServerPlayer`).
        root.insert("warden_spawn_tracker", p.warden_spawn_tracker.to_nbt().into());
        // `ServerPlayer`: `storeNullable("last_explosion_impact_pos", …)`, absent when null.
        if let Some(pos) = p.current_explosion_impact_pos {
            root.insert("last_explosion_impact_pos", beichen_player::entity::nbt::vec3_tag(pos));
        }
        // `recipeBook` (`Player.addAdditionalSaveData` → `ServerRecipeBook.addToSaveData`).
        if let Some(rb) = crate::gameplay::advancements::recipe_book_tag(self, eid) {
            root.insert("recipeBook", rb.into());
        }
        // `ServerPlayer.addAdditionalSaveData`'s shoulder compounds (`ServerPlayer`).
        crate::gameplay::shoulder::write_shoulder_nbt(&mut root, p);
        // `EnderItems` and `Inventory` (`Player`).
        beichen_world::playerdata::put_items(&mut root, &p.ender_items.to_vec(), &crate::pd_slots::inventory_to_pd(&p.inventory));
        Some(root)
    }

    /// The level whose dimension id (`ns:path`) is `dim`, when this server has it.
    pub fn level_for_dimension(&self, dim: &str) -> Option<crate::level::LevelId> {
        self.0.worlds.levels.iter().enumerate().find_map(|(i, l)| {
            (format!("{}:{}", l.dimension.namespace, l.dimension.path) == dim).then_some(crate::level::LevelId(i as u8))
        })
    }

    /// `PlayerList.remove` (`PlayerList`): the quitter's ender pearls, and the mount it rides with the passengers
    /// only it keeps, are removed from the world with `UNLOADED_WITH_PLAYER`. The file written just before keeps both
    /// (`ender_pearls`, `RootVehicle`), and join brings them back (`player_persist::load`).
    fn unload_quitter_entities(&mut self, eid: i32) {
        // `player.isPassenger()` → `getRootVehicle()`; a vehicle with exactly one player passenger (the quitter) goes with them.
        let mut vehicle = crate::gameplay::passengers::vehicle_of(self, eid);
        let mut root = None;
        while let Some(v) = vehicle {
            root = Some(v);
            vehicle = crate::gameplay::passengers::vehicle_of(self, v);
        }
        if let Some(root) = root {
            let riders = crate::gameplay::passengers::self_and_passengers(self, root);
            let only_player = crate::gameplay::passengers::has_exactly_one_player_passenger(self, root);
            crate::gameplay::passengers::detach(self, eid);
            if only_player {
                for id in riders {
                    if !self.0.players.players.contains_key(&id) {
                        crate::gameplay::entities::remove_entity_with_cause(
                            self,
                            id,
                            beichen_player::entity::store::RemovalCause::Unload,
                        );
                    }
                }
            }
        }
        // `ServerPlayer.saveEnderPearls` keeps every pearl this player owns; `PlayerList.remove` then removes them from the world.
        let pearls: Vec<i32> = self
            .worlds.levels
            .iter()
            .flat_map(|l| l.entities.iter())
            .filter(|e| {
                matches!(
                    &e.data,
                    beichen_player::entity::store::EntData::Throwable {
                        kind: beichen_player::entity::store::ThrowableKind::EnderPearl,
                        owner: Some(o),
                        ..
                    } if *o == eid
                )
            })
            .map(|e| e.eid)
            .collect();
        for id in pearls {
            crate::gameplay::entities::remove_entity_with_cause(
                self,
                id,
                beichen_player::entity::store::RemovalCause::Unload,
            );
        }
    }

    /// Queue a play disconnect and run the listener's disconnection cleanup on
    /// this tick. `ServerCommonPacketListenerImpl.disconnect`
    /// (`ServerCommonPacketListenerImpl`) sends the terminal packet;
    /// `Connection.disconnect` closes the channel (`Connection`)
    /// and schedules `Connection.handleDisconnection` (`Connection`).
    /// The play listener then removes the player
    /// (`ServerGamePacketListenerImpl`). Doing both here keeps a
    /// half-open kicked client out of subsequent packet dispatch.
    pub(crate) fn disconnect_player(&mut self, eid: i32, reason: mc_protocol::text::Text) {
        let Some(p) = self.0.players.players.get(&eid) else { return };
        if p.disconnected {
            return;
        }
        let conn = p.conn.clone();
        let conn_id = p.conn_id;
        conn.disconnect_text(reason);
        self.remove_player(conn_id, eid);
    }

    /// Remove a player on disconnect (`PlayerList.remove`). Mode quit hooks
    /// run BEFORE the player record is dropped — `GameMode::on_quit` is
    /// documented as "before the player is removed (can still read
    /// `server.0.players`)", and the meetups duel grace (`on_quit` → uuid via
    /// `server.0.players`) never arms otherwise: the duel stays live with no
    /// grace deadline and the disconnect-win never fires (duels 11/12).
    pub fn remove_player(&mut self, conn: ConnId, eid: i32) {
        if !self.0.players.players.contains_key(&eid) {
            return;
        }
        #[cfg(feature = "wasm-plugins")]
        if let Some(uuid) = self.0.players.players.get(&eid).map(|p| p.identity.uuid) {
            beichen_plugin_bridge::bedrock_forms::clear_player_forms(uuid);
        }
        let _ = beichen_net::bedrock::take_virtual_gui_blocks(eid);
        crate::bedrock_play::clear_bedrock_play_state(eid);
        crate::anticheat_bridge::on_player_quit(self, eid);
        // `ServerGamePacketListenerImpl.removePlayerFromWorld` → `Player.disconnect`
        // → `stopSleepInBed(true, false)` (`ServerPlayer`), before the save.
        if self.0.players.players.get(&eid).is_some_and(|p| p.sleeping_pos.is_some()) {
            crate::gameplay::sleep::stop_sleep_in_bed(self, eid, true, false);
        }
        // `PlayerList.remove` counts the leave (`PlayerList`) — kicks and
        // clean disconnects alike — before it saves (`PlayerList`), then
        // `removePlayerImmediately` → `Player.remove` (`Player`):
        // `inventoryMenu.removed` (cursor + 2x2 grid) and `doCloseContainer` for
        // an open menu (a guest GUI's close runs its write-back there). The
        // player has disconnected, so `dropOrPlaceInInventory`
        // (`AbstractContainerMenu`) drops every stack as an item
        // entity: none of them is in the saved file, so nothing dupes or vanishes.
        let is_bot = self.0.players.players.get(&eid).is_some_and(|p| p.is_bot);
        if !is_bot {
            if let Some(p) = self.0.players.players.get_mut(&eid) {
                p.stats.award_on_leave();
            }
            self.save_player_data_on_quit(eid);
        }
        self.unload_quitter_entities(eid);
        if let Some(p) = self.0.players.players.get_mut(&eid) {
            p.disconnected = true;
        }
        crate::gameplay::inventory::remove_player_menus(self, eid);
        if !is_bot && self.0.services.listen_mask.has(crate::gameplay::EventKind::Quit) {
            let mut slot = self.0.services.game.take();
            if let Some(g) = slot.as_mut() {
                g.on_quit(self, eid);
            }
            self.0.services.game = slot;
        }
        let Some(player) = self.0.players.players.remove(&eid) else { return };
        if player.is_bot {
            self.0.players.bot_count = self.0.players.bot_count.saturating_sub(1);
        } else {
            // Honor Paper's `chunks.delay-chunk-unloads-by`: keep the departing
            // player's simulation radius entity-ticking for the grace window so
            // hostile mobs run `checkDespawn` after disconnect (PvE-logging)
            // and chunks do not drop immediately.
            let delay_ticks = self
                .level_knobs(player.level)
                .paper_world
                .delay_chunk_unloads_by_ticks;
            if delay_ticks > 0 {
                let sim_dist = self.0.core.config.simulation_distance;
                let lvl = self.level_mut(player.level);
                lvl.world
                    .place_unload_delay_ticket(player.chunk_pos(), sim_dist, delay_ticks);
                lvl.reset_empty_time();
            }
        }
        self.0.players.inventory_baseline.remove(&eid);
        self.0.players.ender_baseline.remove(&eid);
        self.level_mut(player.level).player_order.shift_remove(&eid);
        self.mob_ai_players_changed();
        self.0.players.player_uuid_index.remove(&player.identity.uuid);
        self.0.players.movement_bypass_players.remove(&player.identity.uuid);
        unindex_player_name(&mut self.0.players.player_name_index, &player.identity.name, eid);
        crate::gameplay::sleep::update_sleeping_player_list(self, player.level);
        // `ServerLevel.onTrackingEnd` → `ServerWaypointManager.removePlayer` (`ServerLevel`).
        crate::gameplay::waypoints::on_leave(self, eid, player.level);
        self.0.players.conn_eid.remove(&conn);
        let name = player.identity.name.clone();
        let uuid = player.identity.uuid;
        crate::gameplay::advancements::forget(self, uuid);
        // Un-pair from every tracker this viewer actually sees in O(seen) via `viewer_seeing`.
        if let Some(seeing) = self.0.players.entity_sync.viewer_seeing.remove(&eid) {
            for sub_eid in seeing {
                if let Some(tr) = self.0.players.tracker.tracked.get_mut(&sub_eid)
                    && tr.seen_by.remove(&eid)
                {
                    self.0.players.entity_sync.dec_expected_seen(sub_eid);
                }
            }
        }
        // `ServerEntity.removePairing` (`ServerEntity`) removes
        // the entity from trackers only. `PlayerList.remove` (`PlayerList`) separately
        // broadcasts the tab entry removal server-wide.
        let mut rm = Vec::with_capacity(16);
        wp::RemoveEntities { entity_ids: vec![eid] }.encode(&mut rm);
        self.broadcast_to_trackers(eid, wp::RemoveEntities::ID, Bytes::from(rm), false);
        let mut body = Vec::with_capacity(32);
        wp::PlayerInfoRemove { profile_ids: vec![uuid] }.encode(&mut body);
        self.broadcast_about(eid, wp::PlayerInfoRemove::ID, Bytes::from(body));
        // The quitting subject's entity id may be reused: no viewer keeps a hide keyed by it.
        for p in self.0.players.players.values_mut() {
            p.hidden_entities.remove(&eid);
            p.hidden_tab_entries.remove(&eid);
        }
        self.0.players.tracker.tracked.remove(&eid);
        self.0.players.entity_sync.remove_viewer(eid);
        self.0.services.region_jobs.forget(uuid);
        self.refresh_status();
        if is_bot {
            tracing::debug!("{name} despawned (virtual bot)");
        } else {
            tracing::info!("{name} left");
        }
    }

    /// `hide-tab-entry` / `show-tab-entry` (`plugins/api/player.rs`): `viewer` stops getting the
    /// tab entry of the online player `subject` while it is hidden. Hiding sends the viewer a
    /// PLAYER_INFO remove now; showing sends the entry back. False for an unknown viewer or
    /// subject, and for a self-hide.
    pub fn set_tab_hidden(&mut self, viewer: i32, subject: i32, hidden: bool) -> bool {
        if viewer == subject {
            return false;
        }
        let viewer_bypass = self
            .0
            .players
            .players
            .get(&viewer)
            .is_some_and(|v| v.skin_mask_bypass);
        let Some(subject_p) = self.0.players.players.get(&subject) else { return false };
        let (uuid, entry) = (
            subject_p.identity.uuid,
            info_entry_add_for(subject_p, viewer_bypass),
        );
        let Some(v) = self.0.players.players.get_mut(&viewer) else { return false };
        let changed = if hidden {
            v.hidden_tab_entries.insert(subject)
        } else {
            v.hidden_tab_entries.remove(&subject)
        };
        if changed {
            if hidden {
                v.conn.send(wp::PlayerInfoRemove::ID, &wp::PlayerInfoRemove { profile_ids: vec![uuid] });
            } else {
                v.conn.send(
                    wp::PlayerInfoUpdate::ID,
                    &wp::PlayerInfoUpdate { actions: info_add_actions(), entries: vec![entry] },
                );
            }
        }
        true
    }

    // ------------------------------------------------------------------
    // Tick
    // ------------------------------------------------------------------

    /// One server tick — `MinecraftServer.tickServer` subset. The section
    /// bodies below were `timed_section` closures until the `[features]`
    /// registry landed; they are now plain methods so `build_systems` can
    /// register them as `fn(&mut Server)` pointers.
    pub fn tick(&mut self) {
        // `MinecraftServer.tickChildren` suspends flushing on every player
        // connection for the whole tick (`MinecraftServer`) and
        // resumes it — one `Connection.flushChannel` per connection — at the
        // end. The port defers its per-connection writer wake
        // the same way: every frame queued below reaches the writer when
        // this scope drops, in queue order (`beichen_net::FlushScope`).
        let flush_scope = crate::net::defer_flushes();
        self.0.core.tick_count += 1;
        // Opt-in bug-report tick-start ring (no-op unless BEICHEN_BUG_REPORTS=1):
        // lets /bug reports name the exact start of the tick 200 ticks ago.
        beichen_commands::registrars::player::bug_cmds::record_tick_start(self.0.core.tick_count);
        // Per-tick safety barrier: prevent any out-of-tick direct player field
        // mutation from surviving across tick boundaries in `WaypointManager::snaps`.
        self.0.invalidate_waypoint_transmitters();
        // Refresh tick-freeze / step state before running game elements,
        // datapack functions, or scheduled callbacks.
        self.0.core.tickrate.tick();
        let runs_normally = self.0.core.tickrate.runs_normally();
        // Watchdog context: the world shape this tick runs over (four relaxed
        // stores; printed if the tick wedges).
        crate::tick::publish_counts(
            self.0
                .players
                .players
                .len()
                .saturating_sub(self.0.players.bot_count),
            self.0.worlds.levels.iter().map(|l| l.entities.len()).sum(),
            self.0.worlds.levels.iter().map(|l| l.world.loaded_count()).sum(),
            self.0.worlds.levels
                .iter()
                .map(|l| l.world.io_backlog_len() + l.world.entity_loads_pending())
                .sum(),
        );
        crate::profile::begin_tick(self);
        // Order is exactly `build_systems`' registration order — a fixed
        // vector of (phase, fn) entries walked once per tick. Dispatch cost
        // is the same indirect call the old closures compiled to, plus one
        // bounds check per entry.
        let tick_t0 = std::time::Instant::now();
        let mut telem_phases = [0u64; beichen_telemetry::TickPhase::COUNT];
        // Batch consecutive systems sharing the same `phase` under one
        // timed section, and chain the boundary reads across groups: each
        // group's end read is the next group's start (one `Instant::now()`
        // per phase group instead of a pair — ~160 systems -> ~20 reads/tick).
        let mut boundary = tick_t0;
        if runs_normally {
            crate::tick::set_phase(crate::tick::phase::FUNCTIONS);
            let (dt, fn_end) = crate::profile::time_from(
                self,
                crate::tick::phase::FUNCTIONS,
                boundary,
                |srv| {
                    srv.functions_tick();
                    srv.scheduled_events_tick();
                },
            );
            boundary = fn_end;
            telem_phases[beichen_telemetry::TickPhase::World as usize] =
                telem_phases[beichen_telemetry::TickPhase::World as usize].saturating_add(dt);
        }
        let n_sys = self.0.core.systems.len();
        let mut i = 0;
        while i < n_sys {
            let ph = self.0.core.systems[i].phase;
            let mut end = i + 1;
            while end < n_sys && self.0.core.systems[end].phase == ph {
                end += 1;
            }
            // `/tick freeze` stops the world simulation but not the players,
            // the connections or the packet flushes (`frozen_skips` names the
            // vanilla gates each skipped phase mirrors).
            if !runs_normally && crate::tickrate::frozen_skips(ph) {
                // Re-anchor so skipped time is not attributed to the next
                // run phase (frozen ticks pay this one extra read).
                boundary = std::time::Instant::now();
                i = end;
                continue;
            }
            crate::tick::set_phase(ph);
            let (dt, group_end) = crate::profile::time_from(self, ph, boundary, |srv| {
                for j in i..end {
                    let id = srv.core.systems[j].id;
                    srv.dispatch_system(id);
                }
            });
            boundary = group_end;
            let bucket = match ph {
                crate::tick::phase::PLAYER_TICK => beichen_telemetry::TickPhase::PlayerTick,
                crate::tick::phase::ENTITIES | crate::tick::phase::ENTITY_SYNC => {
                    beichen_telemetry::TickPhase::Entities
                }
                crate::tick::phase::EVENTS => beichen_telemetry::TickPhase::Events,
                crate::tick::phase::PLUGINS | crate::tick::phase::GAME_HOOK => {
                    beichen_telemetry::TickPhase::Plugins
                }
                crate::tick::phase::CHUNK_IO => beichen_telemetry::TickPhase::ChunkSend,
                _ => beichen_telemetry::TickPhase::World,
            };
            telem_phases[bucket as usize] = telem_phases[bucket as usize].saturating_add(dt);
            i = end;
        }
        crate::tick::set_phase(crate::tick::phase::REPLAY);
        let (_, boundary) = crate::profile::time_from(self, crate::tick::phase::REPLAY, boundary, |srv| {
            crate::anticheat_bridge::record_tick_poses(srv);
            crate::replay::tick(srv);
        });
        // `MinecraftServer.runAllTasks` (after `tickServer`): console commands
        // queued during this tick's `pump_events` run now, so their entity
        // spawns/slot writes are first seen by the next tick's `sendChanges`.
        crate::tick::set_phase(crate::tick::phase::DEFERRED_COMMANDS);
        let (_, boundary) = crate::profile::time_from(
            self,
            crate::tick::phase::DEFERRED_COMMANDS,
            boundary,
            |srv| {
                srv.run_deferred_commands();
                // End-of-tick safety barrier: invalidate cached transmitter snaps after
                // all tick phases and deferred commands complete.
                srv.0.invalidate_waypoint_transmitters();
            },
        );
        // Resume flushing (`MinecraftServer`).
        crate::tick::set_phase(crate::tick::phase::NET_FLUSH);
        let (net_flush_ns, flush_end) = crate::profile::time_from(
            self,
            crate::tick::phase::NET_FLUSH,
            boundary,
            |_| {
                drop(flush_scope);
            },
        );
        let total_tick_ns = flush_end.duration_since(tick_t0).as_nanos() as u64;
        let chunk_io_ns = telem_phases[beichen_telemetry::TickPhase::ChunkSend as usize];
        self.0
            .core
            .stats
            .record_non_chunk_io_ms(total_tick_ns.saturating_sub(chunk_io_ns) as f64 / 1e6);
        if self.0.core.config.telemetry.enabled {
            telem_phases[beichen_telemetry::TickPhase::NetFlush as usize] = net_flush_ns;
            self.0.services.telemetry
                .ticks()
                .record_tick_phases(&telem_phases, total_tick_ns);
        }
        self.0.services.tier2.maybe_shrink_scratch(self.0.core.tick_count);
        self.0.services.tier2.park_until_next_tick();
        crate::profile::finish_tick(self);
    }

    /// `MinecraftServer.runAllTasks` (`MinecraftServer`): run every console/RCON command
    /// queued so far, in arrival order.
    fn run_deferred_commands(&mut self) {
        for (source, line, reply) in std::mem::take(&mut self.0.services.deferred_commands) {
            let out = self.run_command(None, &source, &line, 4);
            let _ = reply.send(out);
        }
    }

    /// `MinecraftServer.waitUntilNextTick` (`MinecraftServer`): `runAllTasks`, then wait
    /// for the next tick. Vanilla's wait is a park that a submitted task unparks
    /// (`BlockableEventLoop.schedule` → `LockSupport.unpark`), so a console or RCON command that
    /// arrives during the wait runs at once, before the next tick. A batch of commands sent back to
    /// back therefore lands in one gap and no tick runs between them. Here the wait blocks on the
    /// inbound channel: a command runs in the gap; any other event is parked for the next
    /// `pump_events`, which keeps arrival order.
    pub fn wait_until_next_tick(&mut self, deadline: std::time::Instant) {
        loop {
            if self.0.core.stopping.load(Ordering::Relaxed)
                || self.0.core.handoff_armed.load(Ordering::Acquire)
            {
                return;
            }
            self.run_deferred_commands();
            if !self.0.services.net.wait_command_until(deadline) {
                return;
            }
            if self.0.core.stopping.load(Ordering::Relaxed)
                || self.0.core.handoff_armed.load(Ordering::Acquire)
            {
                return;
            }
            while let Ok(ev) = self.0.services.inbound_rx.try_recv() {
                match ev {
                    NetEvent::Command { source, line, reply } => {
                        let out = self.run_command(None, &source, &line, 4);
                        let _ = reply.send(out);
                    }
                    other => self.0.services.parked_events.push_back(other),
                }
                // A steady stream of packets must not hold the tick past its deadline.
                if std::time::Instant::now() >= deadline {
                    return;
                }
            }
        }
    }

    /// `systems` in tick order — always-registered sections plus the ones
    /// their profile feature gates (`day_cycle`, `world_border`,
    /// `scheduled_ticks`/`random_ticks` splitting the old `tick_level`,
    /// `lighting`, `plugins`). Built once; the tick loop never re-checks.
    pub(crate) fn dispatch_system(&mut self, id: SystemId) {
        match id {
            SystemId::PumpEvents => {
                Self::pump_events(self);
                // Early interactive flush: push packets emitted during PumpEvents
                // (combat hits/knockback/hurt, inventory clicks, block placement acks,
                // teleports, chat/commands) to their writer tasks immediately instead
                // of waiting behind ChunkIo, NaturalSpawn, and EntitiesTick.
                // Zero-cost no-op when nothing was deferred; FlushScope stays active
                // for the remainder of the tick and preserves per-connection order.
                crate::net::flush_deferred();
            }
            SystemId::ChunkIo => Self::chunk_io_tick(self),
            SystemId::JournalRestore => Self::journal_restore_tick(self),
            SystemId::PregenTick => crate::command::pregen_cmds::tick(self),
            SystemId::NightSkip => crate::gameplay::sleep::night_skip_tick(self),
            SystemId::Weather => Self::weather_tick(self),
            SystemId::DayTime => Self::day_time_tick(self),
            SystemId::Thunder => crate::gameplay::thunder::thunder_tick(self),
            SystemId::WorldBorder => crate::world::border::tick_world_border(self),
            SystemId::PlayersTick => Self::players_tick(self),
            SystemId::ScoreboardPlayerCriteria => crate::scoreboard::tick_player_criteria(self),
            SystemId::RefreshTicketLevels => crate::gameplay::entities::refresh_ticket_levels(self),
            SystemId::EntitySync => Self::entity_sync_tick(self),
            SystemId::PosesTick => Self::poses_tick(self),
            SystemId::Housekeeping => Self::housekeeping_tick(self),
            SystemId::HandlingTickBegin => Self::handling_tick_begin_sys(self),
            SystemId::TickLevelScheduled => Self::tick_level_scheduled_sys(self),
            SystemId::RecheckOpeners => crate::gameplay::containers::recheck_openers(self),
            SystemId::TickLevelRandom => Self::tick_level_random_sys(self),
            SystemId::FlushLevelEventsBeforeBlockUpdates => {
                Self::flush_level_events_before_block_updates(self)
            }
            SystemId::FlushBlockUpdates => Self::flush_block_updates(self),
            SystemId::TickLevelBlockEvents => Self::tick_level_block_events_sys(self),
            SystemId::HandlingTickEnd => Self::handling_tick_end_sys(self),
            SystemId::EmptyTime => crate::gameplay::entities::empty_time_tick(self),
            SystemId::TickLevelMovingPistons => Self::tick_level_moving_pistons_sys(self),
            SystemId::HopperTick => crate::gameplay::hopper::tick(self),
            SystemId::CrafterTick => crate::gameplay::crafter::tick(self),
            SystemId::SculkSensorTick => crate::gameplay::sculk_sensor::tick(self),
            SystemId::ClearInvalidSignEditors => {
                crate::gameplay::blocks::clear_invalid_sign_editors(self)
            }
            SystemId::BrewingTick => crate::gameplay::brewing::tick(self),
            SystemId::FurnaceTick => crate::gameplay::furnace::tick(self),
            SystemId::CampfireTick => crate::gameplay::campfire::tick(self),
            SystemId::SpawnerTick => crate::gameplay::spawner::tick(self),
            SystemId::TrialSpawnerTick => crate::gameplay::spawner::trial_tick(self),
            SystemId::VaultTick => crate::gameplay::vault::tick(self),
            SystemId::CreakingHeartTick => crate::gameplay::creaking_heart::tick(self),
            SystemId::BeehiveTick => crate::gameplay::beehive::tick(self),
            SystemId::JukeboxTick => crate::gameplay::jukebox::tick(self),
            SystemId::EndGatewayTick => crate::gameplay::end_gateway::tick(self),
            SystemId::PotentSulfurTick => crate::gameplay::potent_sulfur::tick(self),
            SystemId::BeaconTick => crate::gameplay::beacon::tick(self),
            SystemId::ConduitTick => crate::gameplay::conduit::tick(self),
            SystemId::DaylightDetectorTick => crate::gameplay::daylight_detector::tick(self),
            SystemId::RegionJobsTick => crate::region_jobs::tick(self),
            SystemId::FlushLevelEvents => Self::flush_level_events(self),
            SystemId::RegionJobsLightFlush => {
                #[cfg(feature = "fleet-profile")]
                let _scope =
                    beichen_world::tick_profile::Guard::new(beichen_world::tick_profile::Phase::LightPackets);
                crate::region_jobs::light_flush(self)
            }
            SystemId::NaturalSpawn => crate::gameplay::spawning::natural_spawn_tick(self),
            SystemId::HealthTick => {
                crate::gameplay::health::tick_player_shim(self);
                self.flush_post_health_player_metadata();
            }
            SystemId::EntitiesTick => {
                crate::gameplay::entities::tick(self);
                // EntitiesTick is the final Tier-2 parallel phase of the tick;
                // park workers immediately so they don't spin across NetFlush.
                self.0.services.tier2.park_until_next_tick();
            }
            SystemId::TickRiders => crate::gameplay::passengers::tick_riders(self),
            SystemId::EndFightTick => crate::gameplay::end_fight::tick_fight(self),
            SystemId::RaidsTick => Self::raids_tick_sys(self),
            SystemId::GameHookTick => Self::game_hook_tick(self),
            SystemId::CrossLevelFlush => Self::cross_level_flush(self),
            SystemId::Custom(f) => f(self),
        }
    }

    fn build_systems(features: FeatureSet) -> Vec<SystemEntry> {
        use crate::tick::phase as p;
        let mut v: Vec<SystemEntry> = Vec::with_capacity(56);
        v.push(SystemEntry { phase: p::EVENTS, id: SystemId::PumpEvents });
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::ChunkIo });
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::JournalRestore });
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::PregenTick });
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::NightSkip });
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::Weather });
        if features.contains(Feature::DayCycle) {
            v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::DayTime });
        }
        v.push(SystemEntry { phase: p::CHUNK_IO, id: SystemId::Thunder });
        if features.contains(Feature::WorldBorder) {
            v.push(SystemEntry { phase: p::WORLD_BORDER, id: SystemId::WorldBorder });
        }
        v.push(SystemEntry { phase: p::PLAYER_TICK, id: SystemId::PlayersTick });
        v.push(SystemEntry { phase: p::PLAYER_TICK, id: SystemId::ScoreboardPlayerCriteria });
        v.push(SystemEntry { phase: p::PLAYER_TICK, id: SystemId::RefreshTicketLevels });
        v.push(SystemEntry { phase: p::ENTITY_SYNC, id: SystemId::EntitySync });
        v.push(SystemEntry { phase: p::ENTITY_SYNC, id: SystemId::PosesTick });
        v.push(SystemEntry { phase: p::WORLD_HOUSEKEEPING, id: SystemId::Housekeeping });
        v.push(SystemEntry { phase: p::SCHEDULED_TICKS, id: SystemId::HandlingTickBegin });
        if features.contains(Feature::ScheduledTicks) {
            v.push(SystemEntry { phase: p::SCHEDULED_TICKS, id: SystemId::TickLevelScheduled });
            v.push(SystemEntry { phase: p::SCHEDULED_TICKS, id: SystemId::RecheckOpeners });
        }
        if features.contains(Feature::RandomTicks) {
            v.push(SystemEntry { phase: p::RANDOM_TICKS, id: SystemId::TickLevelRandom });
        }
        v.push(SystemEntry { phase: p::BLOCK_UPDATES, id: SystemId::FlushLevelEventsBeforeBlockUpdates });
        v.push(SystemEntry { phase: p::BLOCK_UPDATES, id: SystemId::FlushBlockUpdates });
        v.push(SystemEntry { phase: p::BLOCK_EVENTS, id: SystemId::TickLevelBlockEvents });
        v.push(SystemEntry { phase: p::BLOCK_EVENTS, id: SystemId::HandlingTickEnd });
        v.push(SystemEntry { phase: p::EMPTY_TIME, id: SystemId::EmptyTime });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::TickLevelMovingPistons });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::HopperTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::CrafterTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::SculkSensorTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::ClearInvalidSignEditors });
        if features.contains(Feature::Brewing) {
            v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::BrewingTick });
        }
        if features.contains(Feature::Furnaces) {
            v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::FurnaceTick });
            v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::CampfireTick });
        }
        if features.contains(Feature::Spawners) {
            v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::SpawnerTick });
            v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::TrialSpawnerTick });
        }
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::VaultTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::CreakingHeartTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::BeehiveTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::JukeboxTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::EndGatewayTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::PotentSulfurTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::BeaconTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::ConduitTick });
        v.push(SystemEntry { phase: p::BLOCK_ENTITIES, id: SystemId::DaylightDetectorTick });
        v.push(SystemEntry { phase: p::REGION_JOBS, id: SystemId::RegionJobsTick });
        v.push(SystemEntry { phase: p::LEVEL_EVENT_FLUSH, id: SystemId::FlushLevelEvents });
        v.push(SystemEntry { phase: p::LIGHT_FLUSH, id: SystemId::RegionJobsLightFlush });
        if features.contains(Feature::NaturalSpawning) {
            v.push(SystemEntry { phase: p::NATURAL_SPAWN, id: SystemId::NaturalSpawn });
        }
        v.push(SystemEntry { phase: p::HEALTH, id: SystemId::HealthTick });
        v.push(SystemEntry { phase: p::ENTITIES, id: SystemId::EntitiesTick });
        v.push(SystemEntry { phase: p::ENTITIES, id: SystemId::TickRiders });
        v.push(SystemEntry { phase: p::ENTITIES, id: SystemId::EndFightTick });
        if features.contains(Feature::Raids) {
            v.push(SystemEntry { phase: p::ENTITIES, id: SystemId::RaidsTick });
        }
        v.push(SystemEntry { phase: p::GAME_HOOK, id: SystemId::GameHookTick });
        v.push(SystemEntry { phase: p::CROSS_LEVEL, id: SystemId::CrossLevelFlush });
        v
    }

    /// Baseline region-read chunk installs per level per tick (`World::next_io_resp`)
    /// on quiet ticks (0–1 players, small backlog). Under multi-player scatter or
    /// sustained backlog, [`Self::chunk_io_budget_params`] scales the count ceiling up
    /// toward [`Self::CHUNK_INSTALLS_MAX_PER_TICK`] while the wall-clock share remains
    /// the real spike guard.
    const CHUNK_INSTALLS_PER_TICK: usize = 16;

    /// Upper ceiling on installs / promotions per level per tick under heavy
    /// multi-player backlog (bounded even on fast hardware so no single tick can
    /// chase workers indefinitely).
    const CHUNK_INSTALLS_MAX_PER_TICK: usize = 1024;

    /// Single-player / low-player backlog ceiling (strictly `< 169` so even a
    /// saturated single-player view remains spread across ticks).
    const CHUNK_INSTALLS_SINGLE_BURST_CAP: usize = 128;

    /// Target total tick budget (ms) before leaving safety margin inside the 50 ms slot.
    const CHUNK_IO_HEADROOM_TARGET_MS: f64 = 42.0;

    /// Upper cap on combined install + promote wall-clock share per level per tick (ms)
    /// when tick headroom is plentiful under heavy multi-player scatter.
    const CHUNK_IO_MAX_SHARE_MS: f64 = 18.0;

    /// Wall-clock share of one tick the chunk-IO phase may spend on installs
    /// per level on quiet ticks (`MinecraftServer.haveTime`). Split from the
    /// promotion share so neither half can starve the other.
    const CHUNK_INSTALL_SHARE_MS: f64 = 2.0;

    /// Expanded install share on single-player burst ticks.
    const CHUNK_INSTALL_BURST_SHARE_MS: f64 = 4.0;

    /// Promotion half of the quiet-tick phase share: post-processing walk and
    /// ticking half (saved ticks, block-entity registration, entity hand-over).
    const CHUNK_PROMOTE_SHARE_MS: f64 = 2.0;

    /// Expanded promotion share on single-player burst ticks.
    const CHUNK_PROMOTE_BURST_SHARE_MS: f64 = 4.0;

    /// Install and promotion shares while a join waits on the spawn area
    /// (`pending_spawns` non-empty): larger than the quiet baseline, still bounded.
    const CHUNK_SPAWN_SHARE_MS: f64 = 4.0;

    /// Synthetic lower-bound cost charged per install toward the wall-clock share.
    /// Pregenerated/lit chunk installs take ~10–35 µs of real CPU (framing is lazy
    /// off-thread), so 20 µs prevents an artificial ~13/tick cap while real
    /// `Instant::now()` elapsed time immediately halts on expensive unlit or
    /// decorator-heavy installs.
    const CHUNK_INSTALL_COST: std::time::Duration = std::time::Duration::from_micros(20);

    /// Synthetic lower-bound cost charged per promoted chunk half toward the
    /// promotion share (replay + ticking half each charge once = 20 µs/chunk),
    /// with real wall-clock time guarding heavy post-processing replays.
    const CHUNK_PROMOTE_COST: std::time::Duration = std::time::Duration::from_micros(10);

    /// Compute `(install_cap, install_share_ms, promote_cap, promote_share_ms)` for
    /// one live, non-pregen level assuming moderate non-`CHUNK_IO` load (8 ms).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn chunk_io_budget_params(
        joining: bool,
        players_in_level: usize,
        install_backlog: usize,
        promote_backlog: usize,
    ) -> (usize, f64, usize, f64) {
        Self::chunk_io_budget_params_adaptive(
            joining,
            players_in_level,
            install_backlog,
            promote_backlog,
            8.0,
        )
    }

    /// Headroom-aware adaptive budget sizing: computes
    /// `(install_cap, install_share_ms, promote_cap, promote_share_ms)` from
    /// active player count, install/promote queue depths, and the fast EMA of
    /// non-`CHUNK_IO` tick duration (`non_chunk_io_ema_ms`).
    pub(crate) fn chunk_io_budget_params_adaptive(
        joining: bool,
        players_in_level: usize,
        install_backlog: usize,
        promote_backlog: usize,
        non_chunk_io_ema_ms: f64,
    ) -> (usize, f64, usize, f64) {
        if joining {
            return (
                usize::MAX,
                Self::CHUNK_SPAWN_SHARE_MS,
                usize::MAX,
                Self::CHUNK_SPAWN_SHARE_MS,
            );
        }
        let max_cap = if players_in_level <= 1 {
            Self::CHUNK_INSTALLS_SINGLE_BURST_CAP
        } else {
            players_in_level
                .saturating_mul(8)
                .clamp(Self::CHUNK_INSTALLS_SINGLE_BURST_CAP, Self::CHUNK_INSTALLS_MAX_PER_TICK)
        };
        let install_cap = if install_backlog > 32 {
            max_cap
        } else if install_backlog > 16 {
            64.min(max_cap)
        } else {
            Self::CHUNK_INSTALLS_PER_TICK.max(players_in_level.saturating_mul(2).min(64))
        };
        let promote_cap = if promote_backlog > 32 {
            max_cap
        } else {
            install_cap
        };

        // Single-player / quiet server keeps crisp, bounded shares so saturation
        // spreads evenly across ticks.
        if players_in_level <= 1 {
            let install_share = if install_backlog > 32 {
                Self::CHUNK_INSTALL_BURST_SHARE_MS
            } else {
                Self::CHUNK_INSTALL_SHARE_MS
            };
            let promote_share = if promote_backlog > 32 {
                Self::CHUNK_PROMOTE_BURST_SHARE_MS
            } else {
                Self::CHUNK_PROMOTE_SHARE_MS
            };
            return (install_cap, install_share, promote_cap, promote_share);
        }

        let heavy_scatter =
            install_backlog > 32 || promote_backlog > 32 || players_in_level >= 8;
        if !heavy_scatter {
            return (
                install_cap,
                Self::CHUNK_INSTALL_SHARE_MS,
                promote_cap,
                Self::CHUNK_PROMOTE_SHARE_MS,
            );
        }

        // Idle high-player tick with zero backlog: keep modest standby shares.
        if install_backlog == 0 && promote_backlog == 0 {
            return (
                install_cap,
                Self::CHUNK_INSTALL_BURST_SHARE_MS,
                promote_cap,
                Self::CHUNK_PROMOTE_BURST_SHARE_MS,
            );
        }

        let huge_backlog =
            install_backlog.saturating_add(promote_backlog) > 256 || install_backlog > 128 || promote_backlog > 128;
        let ema = non_chunk_io_ema_ms.max(0.0);
        // Protect 50 ms TPS under tight tick headroom (> 32 ms non-CHUNK_IO work)
        // while guaranteeing a strong 10 ms floor when backlog is huge and headroom allows.
        let floor_ms = if ema > 32.0 {
            6.0
        } else if huge_backlog {
            10.0
        } else {
            8.0
        };
        let total_ms = (Self::CHUNK_IO_HEADROOM_TARGET_MS - ema)
            .clamp(floor_ms, Self::CHUNK_IO_MAX_SHARE_MS);

        let (install_share, promote_share) = if install_backlog > 0 && promote_backlog > 0 {
            let ratio = (install_backlog as f64
                / (install_backlog.saturating_add(promote_backlog)) as f64)
                .clamp(0.30, 0.75);
            let ishare = total_ms * ratio;
            (ishare, (total_ms - ishare).max(2.0))
        } else if install_backlog > 0 {
            let ishare = (total_ms * 0.70).max(4.0).min(total_ms);
            (ishare, (total_ms - ishare).max(2.0))
        } else {
            let pshare = (total_ms * 0.75).max(4.0).min(total_ms);
            ((total_ms - pshare).max(2.0), pshare)
        };
        (install_cap, install_share, promote_cap, promote_share)
    }

    /// Drain newly requested chunk loads on `level_id` directly into `PoiManager::request_chunk`
    /// so POI reads run concurrently with terrain Anvil reads on the same tick.
    fn flush_poi_prefetches(&mut self, level_id: crate::level::LevelId) {
        if let Some(level) = self.0.worlds.levels.get_mut(level_id.0 as usize) {
            let crate::level::Level { world, poi, .. } = level;
            for pos in world.drain_poi_prefetch() {
                poi.request_chunk(pos);
            }
        }
    }

    /// Drain newly requested chunk loads across all loaded levels into each level's `PoiManager`.
    fn flush_all_poi_prefetches(&mut self) {
        for level in &mut self.0.worlds.levels {
            let crate::level::Level { world, poi, .. } = level;
            for pos in world.drain_poi_prefetch() {
                poi.request_chunk(pos);
            }
        }
    }

    /// Pregeneration may lift request/install/replay budgets while at most
    /// `fast_max_players` are online (default `1`) and no client is mid-login
    /// or waiting between `SpawnPrepare` and `FinishConfiguration` ack.
    pub fn pregen_fast_mode(&self) -> bool {
        let pregen = &self.0.core.knobs.beichen.pregen;
        let authed_conns = self
            .0
            .services
            .shared_net
            .conns
            .lock()
            .values()
            .filter(|conn| conn.uuid.lock().is_some())
            .count();
        beichen_state::pregen::fast_mode_allowed(
            pregen.fast_when_empty,
            pregen.fast_max_players,
            self.0.players.players.len(),
            self.0.services.pending_spawns.len(),
            self.0.services.pending_spawn_conns.len(),
            authed_conns,
        )
    }

    /// Chunk-IO phase body — drain region-read completions, mark pending
    /// chunks for viewers that track them, instantiate the entity payloads
    /// that arrived with them (`processPendingLoads`), promote the chunks
    /// whose neighbourhood settled, then resolve `SpawnPrepare` waiters once
    /// the spawn view is resident.
    ///
    /// Both halves run under their own [`beichen_world::state::IoBudget`] per
    /// level, in a fixed order (region installs, generator installs,
    /// promotion, ticking half): whatever does not fit stays queued —
    /// `io_backlog`, `gen_backlog`, `post_process_pending`,
    /// `promoted_pending` — and the next tick resumes from exactly there, so
    /// the outcome is the unbudgeted one, spread over ticks.
    ///
    /// Saved block/fluid ticks are unpacked at promotion, after replay
    /// (`ChunkMap`,
    /// `ServerLevel`).
    pub(crate) fn chunk_io_tick(&mut self) {
        let joining = !self.0.services.pending_spawns.is_empty();
        let fast = self.pregen_fast_mode();
        let has_cross_level = !self.0.effects.cross_level.is_empty();
        let non_chunk_io_ema_ms = self.0.core.stats.non_chunk_io_ema_ms;
        // Compact L1-resident viewer table rebuilt once per level so
        // `handle_ready_chunk` scans 16 B/player instead of chasing giant
        // `Player` structs and scanning `cross_level` for every ready chunk.
        let mut level_viewers: Vec<(i32, TrackingView)> = Vec::new();
        // Per level: every loaded dimension owns its own `ChunkIo` worker
        // pool, so Nether/End chunk reads land through the same system
        // (Phase 10 per-level sweep; previously overworld-only). The
        // generator pool drains through the same path (`None` on
        // region-backed levels).
        for i in 0..self.0.worlds.levels.len() {
            let level_id = self.0.worlds.levels[i].id;
            level_viewers.clear();
            if !self.0.players.players.is_empty() {
                for p in self.0.players.players.values() {
                    if p.level != level_id || p.chunk_sender.level_id() != level_id.0 {
                        continue;
                    }
                    if has_cross_level
                        && self.0.effects.cross_level.iter().any(|op| {
                            matches!(
                                op,
                                crate::level::CrossLevelOp::MovePlayer { eid, to, .. }
                                    if *eid == p.eid && *to != level_id
                            )
                        })
                    {
                        continue;
                    }
                    level_viewers.push((p.eid, p.view));
                }
            }
            let players_in_level = level_viewers.len();
            let fast_level = fast && self.0.services.pregen.running_in(level_id);
            // Drain worker responses into the priority-tiered backlog BEFORE sizing
            // this tick's adaptive budget so fresh bursts scale up immediately.
            let (install_backlog, cap, install_share) = {
                let level = &mut self.0.worlds.levels[i];
                level.world.begin_io_tick();
                let install_backlog = level.world.io_backlog_len() + level.world.gen_backlog_len();
                let initial_promote_backlog = level.world.promote_backlog_len();
                let (install_cap, install_share, _, _) = Self::chunk_io_budget_params_adaptive(
                    joining,
                    players_in_level,
                    install_backlog,
                    initial_promote_backlog,
                    non_chunk_io_ema_ms,
                );
                // Bounded even without a wall-clock share: do not chase a worker
                // producing new responses forever in the same tick.
                let cap = if fast_level { Self::CHUNK_INSTALLS_MAX_PER_TICK } else { install_cap };
                let poi_window = if fast_level || joining {
                    Self::CHUNK_INSTALLS_MAX_PER_TICK
                } else {
                    cap
                };
                // Poll completed POI prefetches, kick off POI reads for all newly
                // requested chunks immediately, plus two install windows of any
                // already-backlogged terrain loads in priority order (High → Mid → Low).
                level.poi.poll_prefetched();
                let crate::level::Level { world, poi, .. } = level;
                for pos in world.drain_poi_prefetch() {
                    poi.request_chunk(pos);
                }
                for pos in world.backlog_loaded_positions().take(2 * poi_window) {
                    poi.request_chunk(pos);
                }
                (install_backlog, cap, install_share)
            };
            // Two independent budgets so neither half can starve the other;
            // together they bound the phase within the tick slot.
            let install_t0 = std::time::Instant::now();
            let mut budget = if fast_level {
                beichen_world::state::IoBudget::unlimited(cap)
            } else {
                beichen_world::state::IoBudget::new(install_share, cap, Self::CHUNK_INSTALL_COST)
            };
            loop {
                // Non-blocking POI readiness check: if the front chunk in a tier
                // isn't POI-resident yet, defer only that chunk so ready chunks
                // behind it install immediately without triggering `pass_blocked_install()`.
                let next = {
                    let crate::level::Level { world, poi, .. } = &mut self.0.worlds.levels[i];
                    world.next_io_resp_where(&mut budget, |pos| poi.is_resident(pos))
                };
                let Some(resp) = next else { break };
                let ready = self.0.worlds.levels[i].world.on_io_resp(resp);
                for rc in ready {
                    self.handle_ready_chunk(level_id, rc, &level_viewers);
                }
            }
            // Restore any POI-deferred chunks to the front of their priority
            // queues in original FIFO order for the next tick.
            self.0.worlds.levels[i].world.restore_poi_deferred();
            // Generated chunks (`[world] source = "generate"`): the pool's
            // responses carry the proto chunk + SPAWN biome. A generation
            // response still costs its install on this thread (and its SPAWN
            // step runs `spawnOriginalMobs`), so it is charged like one; what
            // does not fit waits in `gen_backlog`, never dropped.
            while let Some(resp) =
                self.0.worlds.levels[i]
                    .world
                    .next_gen_resp(&mut budget, Self::CHUNK_INSTALL_COST)
            {
                let ready = self.0.worlds.levels[i].world.on_gen_resp(resp);
                for rc in ready {
                    self.handle_ready_chunk(level_id, rc, &level_viewers);
                }
            }
            let install_elapsed_ms = install_t0.elapsed().as_secs_f64() * 1e3;
            // Chunks that went straight to ticking in the installs above have
            // no generation marks to replay. Unpack their saved ticks now, on
            // both housekeeping paths, before replay can schedule neighbours.
            self.0.worlds.levels[i].install_chunk_ticks();
            // Start the independent promotion share *after* installs, sized to
            // the live ready promotion backlog (including chunks installed just above).
            let promote_backlog = self.0.worlds.levels[i].world.promote_backlog_len();
            let (_, _, promote_cap, mut promote_share) = Self::chunk_io_budget_params_adaptive(
                joining,
                players_in_level,
                install_backlog,
                promote_backlog,
                non_chunk_io_ema_ms,
            );
            // If installs finished under budget and promotions are backlogged,
            // carry unused install headroom into promotion without exceeding the
            // combined headroom-aware cap.
            if !joining && players_in_level >= 2 && promote_backlog > 32 && install_elapsed_ms < install_share {
                let max_combined = (Self::CHUNK_IO_HEADROOM_TARGET_MS - non_chunk_io_ema_ms)
                    .clamp(6.0, Self::CHUNK_IO_MAX_SHARE_MS);
                let carry = (install_share + promote_share - install_elapsed_ms)
                    .min(max_combined - install_elapsed_ms);
                if carry > promote_share {
                    promote_share = carry;
                }
            }
            let promotion = if fast_level {
                beichen_world::state::IoBudget::unlimited(Self::CHUNK_INSTALLS_MAX_PER_TICK)
            } else {
                beichen_world::state::IoBudget::new(promote_share, promote_cap, Self::CHUNK_PROMOTE_COST)
            };
            let promoted = beichen_world::state::World::promote_ready(
                &mut self.level_ctx(level_id), promotion,
            );
            self.0.worlds.levels[i].install_chunk_ticks();
            for rc in promoted {
                self.handle_ready_chunk(level_id, rc, &level_viewers);
            }
            // Start POI prefetches for any 3×3 halo ring chunks queued by promotion.
            self.flush_poi_prefetches(level_id);
        }
        if !self.0.services.pending_spawns.is_empty() {
            if self.spawn_area_ready() {
                for (_, tx) in self.0.services.pending_spawns.drain(..) {
                    let _ = tx.send(());
                }
                // The spawn hold is NOT released here: vanilla's PLAYER_SPAWN
                // ticket outlives the task (`Ready.keepAlive`,
                // `PrepareSpawnTask`) until the player's own
                // tickets take over on placement (`DistanceManager.addPlayer`,
                // `DistanceManager`). Releasing it now, before the
                // join's view pass, left an un-ticketed window in which aged
                // view chunks evicted and re-loaded mid-join (lost frames,
                // wasted IO — the spawn-hold gap). `join_player` releases the
                // hold after its `request_load` pass; `Disconnected` covers a
                // conn that never finishes configuration.
                if self.0.services.pending_spawn_conns.is_empty() {
                    // Every waiter disconnected before its Join
                    // (`Disconnected` already dropped each from
                    // `pending_spawn_conns`); with the replies drained there
                    // is no handover left to wait for, so the hold ends here —
                    // otherwise the re-arm below would pin the area forever
                    // for dead conns.
                    self.overworld_mut().world.clear_spawn_hold();
                }
            } else if !self.overworld().world.has_spawn_hold() || self.0.core.tick_count % 20 == 0 {
                // Re-arm only when the spawn hold is absent or as periodic 1 Hz
                // insurance — avoids re-scanning and rebuilding `spawn_hold` every
                // tick during a join storm (ET2).
                self.queue_spawn_area();
            }
        }
    }

    /// Journal restore pacing: write at most [`JOURNAL_RESTORE_PER_TICK`] queued originals of
    /// the overworld per tick and queue a client update for each position they touched. A
    /// reset of a full 65 536-entry journal is then spread over ~32 ticks instead of one
    /// multi-hundred-millisecond tick (the measured 294 ms stall of the Meetups reset). An
    /// empty queue costs one length test.
    pub(crate) fn journal_restore_tick(&mut self) {
        if self.overworld().world.journal_restore_queue.is_empty() {
            return;
        }
        let touched = self.overworld_mut().world.journal_restore_step(JOURNAL_RESTORE_PER_TICK);
        for pos in touched {
            self.queue_block_update(crate::level::LevelId::OVERWORLD, pos);
        }
    }

    /// One resident-chunk event from the IO or generator pools: run the
    /// SPAWN step for freshly generated chunks (before world-gen entities
    /// load, `ChunkStatusTasks` order), mark the chunk pending for viewers
    /// that track it, instantiate the entity payload (`processPendingLoads`).
    fn handle_ready_chunk(
        &mut self,
        level_id: crate::level::LevelId,
        rc: beichen_world::state::ReadyChunk,
        level_viewers: &[(i32, TrackingView)],
    ) {
        let pos = rc.pos;
        // `ChunkStatusTasks.generateSpawn` → `spawnOriginalMobs` runs before
        // the chunk is finalized, so its mobs see no world-gen entities yet.
        if let Some(biome) = rc.spawn_biome {
            self.spawn_generated_mobs(level_id, pos, biome);
        }
        if rc.promoted && !level_viewers.is_empty() {
            for &(eid, view) in level_viewers {
                if view.contains(pos.x, pos.z)
                    && let Some(p) = self.0.players.players.get_mut(&eid)
                    && !p.chunk_sender.seen.contains(&pos)
                {
                    p.chunk_sender.mark_pending(pos);
                }
            }
        }
        if let Some(payload) = rc.entities {
            self.instantiate_entity_chunk(level_id, pos, payload);
        }
        // `SerializableChunkData.read` → `PoiManager.checkConsistencyWithBlocks`
        // for every section of the chunk that just became resident. Disk-loaded
        // chunks carry an off-thread `ChunkPoiScan` so the 99%+ of chunks with
        // zero POI blocks finish in O(1) (two hash lookups, zero section scans);
        // already-checked promotions skip rescan unless POI needs rebuilding.
        {
            let level = &mut self.0.worlds.levels[level_id.0 as usize];
            let crate::level::Level { poi, world, .. } = level;
            if let Some(scan) = rc.poi_scan.as_ref() {
                poi.apply_prescanned_consistency(pos, scan);
            } else if !rc.poi_checked || poi.chunk_needs_rescan(pos) {
                if let Some(lc) = world.chunk(pos) {
                    let min_section = lc.chunk.range.min_section();
                    for (si, section) in lc.chunk.sections.iter().enumerate() {
                        let Some(section) = section else { continue };
                        poi.check_consistency_with_blocks(pos, min_section + si as i32, section);
                    }
                }
            }
        }
    }

    /// `NoiseBasedChunkGenerator.spawnOriginalMobs`
    /// (`NoiseBasedChunkGenerator`): the creature pass for a
    /// freshly generated chunk (the SPAWN status).
    fn spawn_generated_mobs(&mut self, level_id: crate::level::LevelId, pos: ChunkPos, biome: u16) {
        // `new WorldgenRandom(new LegacyRandomSource(generateUniqueSeed()))`
        // + `setDecorationSeed(seed, minBlockX, minBlockZ)` — the unique-seed
        // draw is unobservable (the decoration seed reseeds the stream).
        let mut random = mc_random::WorldgenRandom::new(mc_random::RandomSource::create(0));
        random.set_decoration_seed(
            self.level(level_id).world.level_dat.seed,
            pos.x << 4,
            pos.z << 4,
        );
        let Some(legacy) = random.legacy_mut() else {
            return;
        };
        // `WorldGenRegion.getRandom()` (`WorldGenRegion`):
        // `randomState.getOrCreateRandomFactory(WORLDGEN_REGION_RANDOM).at(center.getWorldPosition())`.
        // The SPAWN step's `SpawnPlacements.checkSpawnRules` calls read THIS stream
        // (`NaturalSpawner`), not the decoration random above. The generator
        // settings' `legacy_random_source` flag is what picks Legacy vs Xoroshiro
        // (`WorldgenContext.use_legacy_random`); the live pool always builds with it off,
        // the vanilla overworld default.
        let use_legacy = self
            .level(level_id)
            .world
            .generator
            .as_ref()
            .is_some_and(|g| g.cache.use_legacy_random);
        let mut region_random = mc_worldgen::feature::region::region_random_for(
            self.level(level_id).world.level_dat.seed,
            (pos.x, pos.z),
            use_legacy,
        );
        crate::gameplay::spawning::spawn_mobs_for_chunk_generation(
            self,
            level_id,
            biome,
            pos,
            legacy,
            &mut region_random,
        );
    }

    /// Day-time advance (`ServerLevel.tick` → `advanceTimeOfDay` —
    /// `ServerLevel` gated on `GameRules.RULE_DAYLIGHT`):
    /// `time_of_day += 1` while `advance_time` is set. `day_cycle`-gated.
    /// `ServerLevelData` day-time is the overworld's level.dat field.
    /// `ServerLevel.advanceWeatherCycle` (`ServerLevel`): advance
    /// the saved `WeatherData` (when `advance_weather` is on), ease the rain and
    /// thunder levels, and send the four game events to the level's players.
    ///
    /// The state machine is `beichen_world::weather::advance`; this method owns
    /// only the level plumbing. `weather_rain`/`weather_thunder` stay as the
    /// flat mirror the rest of the server reads, refreshed here so they can
    /// never disagree.
    fn weather_tick(&mut self) {
        if !self.0.core.tickrate.runs_normally() {
            return;
        }
        let advance_rule = crate::world::gamerules::get_bool(
            &self.0.core.gamerules,
            crate::world::gamerules::rules::ADVANCE_WEATHER,
        );
        let lvl = self.overworld_mut();
        let before_raining = lvl.world.weather.raining;
        let before_thundering = lvl.world.weather.thundering;
        if advance_rule {
            // `this.random` is the LEVEL's `Level.random`
            // (`ServerLevel`), i.e. `WorldTicks.random` — the
            // same stream the block/fluid random ticks draw from.
            let rng = &mut lvl.world_ticks.random;
            beichen_world::weather::advance(&mut lvl.world.weather, &mut |bound| rng.next_int_bound(bound));
        }
        let world = &mut self.overworld_mut().world;
        beichen_world::weather::ease(
            &mut world.rain_level,
            &mut world.o_rain_level,
            &mut world.thunder_level,
            &mut world.o_thunder_level,
            &world.weather,
        );
        let (o_rain, rain) = (world.o_rain_level, world.rain_level);
        let (o_thunder, thunder) = (world.o_thunder_level, world.thunder_level);
        let raining = world.weather.raining;
        let thundering = world.weather.thundering;
        // `WeatherChangeEvent` / `ThunderChangeEvent` (CraftBukkit patches on
        // `ServerLevel.advanceWeatherCycle`): a cancel restores the flag the
        // caller sampled before the advance, so the next tick re-rolls it
        // (`CustomWeatherScen`).
        let (raining, thundering) = self.weather_change_vetoes(raining, thundering, before_raining, before_thundering);
        // Compare against the last broadcast flag so command-driven flips
        // (`/weather rain|clear|thunder`, which mutate `weather.raining` before
        // `weather_tick` runs) still emit `START_RAINING`/`STOP_RAINING`.
        let prev_sent_raining = self.0.core.weather_rain;
        self.0.core.weather_rain = raining;
        self.0.core.weather_thunder = thundering;
        if o_rain != rain {
            crate::gameplay::sleep::broadcast_game_event(self, 7, rain);
        }
        if o_thunder != thunder {
            crate::gameplay::sleep::broadcast_game_event(self, 8, thunder);
        }
        if prev_sent_raining != raining {
            crate::gameplay::sleep::broadcast_game_event(self, if prev_sent_raining { 2 } else { 1 }, 0.0);
            crate::gameplay::sleep::broadcast_game_event(self, 7, rain);
            crate::gameplay::sleep::broadcast_game_event(self, 8, thunder);
        }
    }

    /// Apply the `WeatherChangeEvent`/`ThunderChangeEvent` vetoes to the
    /// values `advance` just produced: only the flags that actually FLIPPED
    /// fire, and a refusal restores the pre-tick value (the same one captured
    /// in `before_raining` and in the level's `WeatherData`).
    fn weather_change_vetoes(
        &mut self,
        raining: bool,
        thundering: bool,
        before_raining: bool,
        before_thundering: bool,
    ) -> (bool, bool) {
        if !self.listens(crate::gameplay::EventKind::WeatherChange) {
            return (raining, thundering);
        }
        let before = (before_raining, before_thundering);
        let mut raining = raining;
        let mut thundering = thundering;
        if before.0 != raining {
            let mut g = self.0.services.game.take();
            let allow = g
                .as_mut()
                .map(|g| g.on_weather_change(self, "world", false, raining))
                .unwrap_or(true);
            self.0.services.game = g;
            if !allow {
                raining = before.0;
                self.0.worlds.levels[0].world.weather.raining = before.0;
            }
        }
        if before.1 != thundering {
            let mut g = self.0.services.game.take();
            let allow = g
                .as_mut()
                .map(|g| g.on_weather_change(self, "world", true, thundering))
                .unwrap_or(true);
            self.0.services.game = g;
            if !allow {
                thundering = before.1;
                self.0.worlds.levels[0].world.weather.thundering = before.1;
            }
        }
        (raining, thundering)
    }

    fn day_time_tick(&mut self) {
        // `ServerLevel.tick` gates `tickTime()` under `runsNormally()`
        // (`ServerLevel`): a frozen server keeps its clock.
        if !self.0.core.tickrate.runs_normally() {
            return;
        }
        if crate::world::gamerules::get_bool(&self.0.core.gamerules, crate::world::gamerules::rules::ADVANCE_TIME) {
            // `ServerClockManager.tick` ticks EVERY registered clock, the end's included,
            // each by its own `ServerClockInstance.tick`: paused clocks hold, rates accrue.
            let ld = &mut self.overworld_mut().world.level_dat;
            let day = clock_step(&mut ld.overworld_run);
            let end = clock_step(&mut ld.end_run);
            ld.time_of_day += day;
            ld.end_clock_ticks += end;
        }
    }

    /// `Entity.baseTick` → `updateSwimming` then `Player.tick` →
    /// `updatePlayerPose` for every player (see the system list for why this
    /// runs after the metadata flush).
    fn poses_tick(&mut self) {
        if self.0.players.players.is_empty() {
            return;
        }
        let mut player_ids = std::mem::take(&mut self.0.players.player_ids_scratch);
        player_ids.clear();
        player_ids.extend(self.0.players.players.keys().copied());
        for &id in &player_ids {
            crate::gameplay::poses::tick_player_pose(self, id);
        }
        self.0.players.player_ids_scratch = player_ids;
    }

    /// Per-player updates: view diffing, chunk send, keepalive,
    /// abilities/meta flush.
    fn players_tick(&mut self) {
        if self.0.players.players.is_empty() {
            return;
        }
        let mut player_ids = std::mem::take(&mut self.0.players.player_ids_scratch);
        player_ids.clear();
        player_ids.extend(self.0.players.players.keys().copied());
        for &id in &player_ids {
            self.player_tick(id);
        }
        self.0.players.player_ids_scratch = player_ids;
        // Start POI prefetches immediately for any chunk loads requested by
        // player movement / chunk crossings during this tick.
        self.flush_all_poi_prefetches();
        // The port runs the `ServerPlayer.doTick` push tail in a separate
        // pass. Vanilla runs it in connection insertion order, via
        // `ServerConnectionListener`
        // and `ServerGamePacketListenerImpl`.
        // Pushes only contact entities in their current level
        // (`LivingEntity`), so group
        // by level to reuse the spatial index, retaining connection order
        // within each level. Read levels after updates, which can move players.
        let mut pushers = std::mem::take(&mut self.0.players.player_push_scratch);
        pushers.clear();
        for (&id, p) in &self.0.players.players {
            // A player shoves mobs here, not other players: skip levels with no entities.
            if !self.0.worlds.levels[p.level.0 as usize].entities.is_empty() {
                pushers.push((p.level, p.conn_id, id));
            }
        }
        if pushers.len() > 1 {
            pushers.sort_unstable();
        }
        for (level, _, id) in pushers.drain(..) {
            crate::gameplay::mobs::pushing::push_entities(self, level, id, false);
        }
        self.0.players.player_push_scratch = pushers;
        self.kick_idle_players();
    }

    /// `ServerGamePacketListenerImpl.tick` (ServerGamePacketListenerImpl):
    /// a player whose last action is older than `player_idle_timeout` minutes is
    /// disconnected with `multiplayer.disconnect.idling`.
    fn kick_idle_players(&mut self) {
        if self.0.core.player_idle_timeout <= 0 {
            return;
        }
        use crate::player::conn::ConnExt;
        let limit = std::time::Duration::from_secs(self.0.core.player_idle_timeout as u64 * 60);
        let idle: Vec<i32> = self
            .players.players
            .iter()
            .filter(|(_, p)| !p.is_bot && !p.won_game && p.last_action.elapsed() > limit)
            .map(|(eid, _)| *eid)
            .collect();
        for eid in idle {
            let Some((conn, conn_id)) = self.0.players.players.get(&eid).map(|p| (p.conn.clone(), p.conn_id)) else {
                continue;
            };
            conn.disconnect("You have been idle for too long!");
            self.remove_player(conn_id, eid);
        }
    }

    /// World housekeeping — autosave + the chunk unload sweep per level.
    /// The four spread drains inside it are timed the way `level_autosave`
    /// is: a housekeeping tick whose own work exceeds 5 ms prints one
    /// `housekeeping slow:` line naming its costs, so a save-related stall
    /// is attributable to the step, not just the phase.
    fn housekeeping_tick(&mut self) {
        let debug_probes = tracing::enabled!(tracing::Level::DEBUG);
        let t_all = debug_probes.then(std::time::Instant::now);
        let mut probes: Vec<(&str, u64)> = if debug_probes {
            Vec::with_capacity(self.0.worlds.levels.len() * 5 + 2)
        } else {
            Vec::new()
        };
        macro_rules! probe {
            ($name:literal, $body:expr) => {{
                if debug_probes {
                    let t = std::time::Instant::now();
                    $body;
                    probes.push(($name, t.elapsed().as_nanos() as u64));
                } else {
                    $body;
                }
            }};
        }
        // `MinecraftServer.saveEverything` saves every player before any chunk (`MinecraftServer`). When this tick's
        // autosave fires, the players are queued now, before any chunk of the cycle is queued or drained; the drains below are
        // held until they are all on disk (`autosave_hold`). The fs-writer finishes player writes on its own thread, so this tick
        // only reads the in-flight count and never waits on the disk.
        if self.overworld().world.autosave_fires_this_tick() {
            self.0.players.player_autosave.extend(self.0.players.players.keys().copied());
        }
        // Autosave runs every 6000 ticks and the unload sweep matters
        // only past the 200-tick grace: skip the per-tick viewed-set
        // build (P × ~200 chunks insert) except when either can fire.
        // `wants_housekeeping` mirrors the tick-light fast path below.
        // `PlayerList.saveAll`'s queued part (`MinecraftServer
        // .saveEverything` → `getPlayerList().saveAll()`,
        // `MinecraftServer`): serialize a bounded count per tick
        // like the entity-chunk drain below, not all players in one tick.
        let mut players_saved = 0usize;
        let mut players_ns = 0u64;
        for _ in 0..PLAYER_AUTOSAVE_PER_TICK {
            let Some(eid) = self.0.players.player_autosave.pop_front() else { break };
            // Cache-only save: a player whose base data is not cached yet
            // (prime in flight on the fs-writer) is retried after this slice
            // instead of paying a synchronous disk read + gunzip here; the
            // pop still counts against the per-tick budget, so priming
            // players rotate fairly and settled players always progress.
            let settled = if debug_probes {
                let t = std::time::Instant::now();
                let settled = self.save_player_data_cached(eid);
                players_ns += t.elapsed().as_nanos() as u64;
                settled
            } else {
                self.save_player_data_cached(eid)
            };
            if !settled && self.0.players.players.contains_key(&eid) {
                defer_player(&mut self.0.players.player_autosave, eid);
            }
            players_saved += 1;
        }
        // The chunk drains wait for every queued player file to be written, not just handed to the fs-writer: the chunk IO
        // workers are separate threads and would otherwise race the player writes to the disk.
        let hold = !self.0.players.player_autosave.is_empty() || beichen_world::playerdata::writes_in_flight() > 0;
        for l in self.0.worlds.levels.iter_mut() {
            l.world.autosave_hold = hold;
        }
        if players_saved > 0 {
            probes.push(("players", players_ns));
        }
        let fast_pregen = self.pregen_fast_mode();
        let mut total_unloaded_chunks = 0usize;
        for i in 0..self.0.worlds.levels.len() {
            let lid = self.0.worlds.levels[i].id;
            let fast_level = fast_pregen && self.0.services.pregen.running_in(lid);
            let unload_grace = if fast_level { 40 } else { 200 };
            if !self.0.worlds.levels[i].world.wants_housekeeping_with_grace(unload_grace) {
                probe!("tick-fast", {
                    let l = &mut self.0.worlds.levels[i];
                    l.world.tick_fast(&l.world_ticks)
                });
                // `PoiManager.tick(haveTime)` — bound the dirty-chunk writes
                // per tick (vanilla's `SectionStorage.tick` budget).
                probe!("poi", self.0.worlds.levels[i].poi.tick(if fast_level { 64 } else { 4 }));
                // The entity store drains the same way:
                // `PersistentEntitySectionManager.autoSave`'s queued chunks.
                if !hold {
                    let budget = self.level_knobs(lid).paper_world.max_auto_save_chunks_per_tick.max(1) as usize;
                    let limit = if fast_level { 64 } else { budget.max(ENTITY_AUTOSAVE_PER_TICK) };
                    probe!("entity-drain", self.0.worlds.levels[i].drain_entity_autosave(limit));
                }
                // `WanderingTraderSpawner.tick` (a per-level `CustomSpawner`).
                probe!("wandering-trader", crate::gameplay::wandering_trader::tick(self, lid));
                probe!("level-autosave", self.level_autosave(i));
                self.note_autosave_sweep(i);
                continue;
            }
            // Incremental refcounted `viewed` chunk set per level: when a player
            // crosses a chunk boundary, diff only the ~19 entering + ~19 leaving
            // chunks via `TrackingView::difference` instead of clearing and
            // reinserting all `P * (2*vd+1)^2` (~36,100) chunks on every roam tick.
            struct LevelViewedCache {
                players: FxHashMap<i32, TrackingView>,
                counts: FxHashMap<ChunkPos, u32>,
                set: FxHashSet<ChunkPos>,
            }
            impl LevelViewedCache {
                fn new() -> Self {
                    Self {
                        players: FxHashMap::default(),
                        counts: FxHashMap::default(),
                        set: FxHashSet::default(),
                    }
                }
                #[inline]
                fn add_chunk(&mut self, cp: ChunkPos) {
                    let c = self.counts.entry(cp).or_insert(0);
                    if *c == 0 {
                        self.set.insert(cp);
                    }
                    *c += 1;
                }
                #[inline]
                fn remove_chunk(&mut self, cp: ChunkPos) {
                    if let std::collections::hash_map::Entry::Occupied(mut e) = self.counts.entry(cp) {
                        if *e.get() <= 1 {
                            e.remove();
                            self.set.remove(&cp);
                        } else {
                            *e.get_mut() -= 1;
                        }
                    }
                }
            }
            thread_local! {
                static VIEWED_CACHE: std::cell::RefCell<
                    FxHashMap<crate::level::LevelId, LevelViewedCache>,
                > = std::cell::RefCell::new(FxHashMap::default());
                static VIEWED_SCRATCH: std::cell::RefCell<(
                    Vec<(i32, TrackingView)>,
                    Vec<ChunkPos>,
                    Vec<ChunkPos>,
                )> = const { std::cell::RefCell::new((Vec::new(), Vec::new(), Vec::new())) };
            }
            // `PersistentEntitySectionManager.tick`: store + unload the
            // entities of every evicted chunk, then `autoSave()` on the
            // 6000-tick cadence. A deferred store (the chunk's entity read is
            // still in flight) keeps the chunk's entities for the next pass
            // — vanilla leaves the chunk in `chunksToUnload`.
            probe!("world-tick", {
                let unloaded = VIEWED_SCRATCH.with(|scratch_cell| {
                    VIEWED_CACHE.with(|cache_cell| {
                        let mut cache = cache_cell.borrow_mut();
                        let entry = cache.entry(lid).or_insert_with(LevelViewedCache::new);
                        // 1) Remove players who left the server or switched level.
                        let mut scratch = scratch_cell.borrow_mut();
                        let (removed, enters, leaves) = &mut *scratch;
                        removed.clear();
                        let live_players = &self.0.players.players;
                        for (&pid, &old_view) in &entry.players {
                            if !live_players.get(&pid).is_some_and(|p| p.level == lid) {
                                removed.push((pid, old_view));
                            }
                        }
                        for (pid, old_view) in removed.drain(..) {
                            entry.players.remove(&pid);
                            old_view.for_each(|cp| entry.remove_chunk(cp));
                        }
                        // 2) Diff moved/joined players in O(enters + leaves).
                        for (&pid, p) in live_players {
                            if p.level != lid {
                                continue;
                            }
                            let new_view = p.view;
                            match entry.players.get(&pid).copied() {
                                Some(old_view) if old_view == new_view => {}
                                Some(old_view) => {
                                    entry.players.insert(pid, new_view);
                                    enters.clear();
                                    leaves.clear();
                                    TrackingView::difference(
                                        Some(old_view),
                                        new_view,
                                        |cp| enters.push(cp),
                                        |cp| leaves.push(cp),
                                    );
                                    for cp in enters.drain(..) {
                                        entry.add_chunk(cp);
                                    }
                                    for cp in leaves.drain(..) {
                                        entry.remove_chunk(cp);
                                    }
                                }
                                None => {
                                    entry.players.insert(pid, new_view);
                                    new_view.for_each(|cp| entry.add_chunk(cp));
                                }
                            }
                        }
                        let viewed = &entry.set;
                        let l = &mut self.0.worlds.levels[i];
                        if fast_level {
                            // Match `chunk_io_tick`'s 256/tick install cap and shorten halo
                            // retention to 40 ticks (2 s) so empty-server pregen chunks unload
                            // continuously at full throughput without OOMing small containers.
                            l.world.tick_with_unload_limits(viewed, &l.world_ticks, 256, 256, unload_grace)
                        } else {
                            // Live play: bound both count (`32` dirty / `96` clean) and wall-clock
                            // (`2.5 ms/tick`) so mass convergence evictions drain cleanly without
                            // spiking tick P99.
                            l.world.tick_with_unload_budget(
                                viewed,
                                &l.world_ticks,
                                beichen_world::state::UNLOAD_DIRTY_CHUNKS_PER_TICK,
                                beichen_world::state::UNLOAD_CLEAN_CHUNKS_PER_TICK,
                                unload_grace,
                                Some(beichen_world::state::UNLOAD_WALL_CLOCK_BUDGET),
                            )
                        }
                    })
                });
                total_unloaded_chunks += unloaded.len();
                // `SectionStorage` leaves with the chunk (`processChunkUnload`): a dirty POI chunk is written, then its
                // sections are forgotten. A later query reads them back from the region.
                // `ServerLevel.unload` → `unregisterTickContainerFromLevel`: the chunk's scheduled ticks leave the
                // level with it. `World::tick` saved them into the chunk before it was serialized.
                if !unloaded.is_empty() {
                    for u in &unloaded {
                        self.0.worlds.levels[i].poi.unload_chunk(u.pos);
                        self.0.worlds.levels[i].world_ticks.remove_chunk(u.pos);
                    }
                    // Single O(E + U) pass to index root entities across all unloaded chunks
                    // instead of scanning every entity in the level twice per chunk (O(U * E)).
                    let unload_positions: FxHashSet<ChunkPos> =
                        unloaded.iter().map(|u| u.pos).collect();
                    let roots_by_chunk = self.0.worlds.levels[i]
                        .index_root_entities_for_chunks(&unload_positions);
                    let mut eids_to_remove: Vec<i32> = Vec::new();
                    for u in unloaded {
                        // Store first: `storeChunkSections` serializes the chunk's
                        // live entities, so they must still be in the store.
                        let roots = roots_by_chunk
                            .get(&u.pos)
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        if let Some(eids) = self.0.worlds.levels[i]
                            .unload_entity_chunk_with_roots(u.pos, u.entities, roots)
                        {
                            // `unloadEntity` — the stored file is authoritative now.
                            eids_to_remove.extend(eids);
                        }
                        // A deferred store (the read is still in flight) is logged by
                        // `unload_entity_chunk` itself (debug — ordinary transient);
                        // the chunk stays queued in `deferred_unloads` and retries
                        // below once the read lands.
                    }
                    for eid in eids_to_remove {
                        crate::gameplay::entities::remove_entity_with_cause(
                            self, eid, crate::entity::store::RemovalCause::Unload,
                        );
                    }
                }
            });
            // Retry the evictions whose store was deferred (`chunksToUnload`).
            let retried_eids = self.0.worlds.levels[i].retry_deferred_unloads_with_eids();
            for eid in retried_eids {
                crate::gameplay::entities::remove_entity_with_cause(
                    self, eid, crate::entity::store::RemovalCause::Unload,
                );
            }
            // `SectionStorage.tick` — write up to 4 dirty POI chunks (64 in empty-server pregen).
            probe!("poi", self.0.worlds.levels[i].poi.tick(if fast_level { 64 } else { 4 }));
            // `PersistentEntitySectionManager.autoSave`'s queued chunks.
            if !hold {
                let limit = if fast_level { 64 } else { ENTITY_AUTOSAVE_PER_TICK };
                probe!("entity-drain", self.0.worlds.levels[i].drain_entity_autosave(limit));
            }
            // `WanderingTraderSpawner.tick`.
            probe!("wandering-trader", crate::gameplay::wandering_trader::tick(self, lid));
            probe!("level-autosave", self.level_autosave(i));
            self.note_autosave_sweep(i);
        }
        let chunk_gc_period = self.0.core.knobs.bukkit.chunk_gc_period_in_ticks;
        let gc_due = chunk_gc_period > 0
            && self.0.core.tick_count > 0
            && self.0.core.tick_count % chunk_gc_period as u64 == 0;
        // Rate-limit allocator trimming so mass eviction waves don't stall tick P99:
        // - During active eviction (`total_unloaded_chunks > 0`), use non-forced
        //   `trim_allocator_soft()` every >= 512 unloads / >= 100 ticks and only fall
        //   back to a hard trim on sustained waves (>= 4096 unloads AND >= 200 ticks).
        // - On the first quiet tick after eviction drains (`total_unloaded_chunks == 0`
        //   with >= 256 accumulated unloads and >= 40 ticks since last hard trim), run a
        //   single full `trim_allocator()` so RSS drops back cleanly off eviction ticks.
        thread_local! {
            static UNLOADED_SINCE_TRIM: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
            static LAST_TRIM_TICK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
            static LAST_SOFT_TRIM_TICK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        }
        let accum = UNLOADED_SINCE_TRIM.with(|c| {
            let next = c.get().saturating_add(total_unloaded_chunks);
            c.set(next);
            next
        });
        let now_tick = self.0.core.tick_count;
        let since_hard = now_tick.saturating_sub(LAST_TRIM_TICK.with(|c| c.get()));
        let since_soft = now_tick.saturating_sub(LAST_SOFT_TRIM_TICK.with(|c| c.get()));
        let quiet_post_evict_trim = total_unloaded_chunks == 0 && accum >= 256 && since_hard >= 40;
        let sustained_evict_trim = accum >= 4096 && since_hard >= 200;
        if gc_due || quiet_post_evict_trim || sustained_evict_trim {
            UNLOADED_SINCE_TRIM.with(|c| c.set(0));
            LAST_TRIM_TICK.with(|c| c.set(now_tick));
            LAST_SOFT_TRIM_TICK.with(|c| c.set(now_tick));
            if self.0.players.players.is_empty() {
                crate::trim_allocator();
            } else {
                // Never run synchronous full-heap `mi_collect(true)` / `malloc_trim(0)` on
                // the tick thread while players are online (causes 100-140 ms kernel
                // `madvise` TLB-shootdown stalls on 40k-chunk heaps); `trim_allocator_soft()`
                // runs non-forced collection and lets mimalloc purge empty segments smoothly.
                crate::trim_allocator_soft();
            }
        } else if total_unloaded_chunks > 0 && accum >= 512 && since_soft >= 100 {
            LAST_SOFT_TRIM_TICK.with(|c| c.set(now_tick));
            crate::trim_allocator_soft();
        }
        if let Some(t_all) = t_all {
            let total_ns = t_all.elapsed().as_nanos() as u64;
            if total_ns > 5_000_000 {
                // One entry per step name: the probes above run once per level, so
                // a raw dump repeats every name once per loaded level.
                let mut seen: Vec<(&str, u64)> = Vec::with_capacity(probes.len());
                for (name, ns) in probes {
                    match seen.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, acc)) => *acc += ns,
                        None => seen.push((name, ns)),
                    }
                }
                let detail: Vec<String> = seen
                    .iter()
                    .map(|(n, ns)| format!("{n}={:.2}", *ns as f64 / 1e6))
                    .collect();
                // Diagnostic only — nobody acts on it live, so it stays reachable
                // at DEBUG (RUST_LOG) and out of the default console.
                tracing::debug!(
                    "housekeeping slow: {:.2} ms steps=[{}]",
                    total_ns as f64 / 1e6,
                    detail.join(" ")
                );
            }
        }
    }

    /// Fold one level's finished autosave sweep into the open
    /// [`AutosaveCycle`]: `World::sweep_done` is set the tick the level's
    /// drain emptied both queues (or immediately by `begin_autosave` when
    /// nothing was dirty). The level that ends the cycle prints the single
    /// `Saved the game (…)` line the whole autosave gets.
    fn note_autosave_sweep(&mut self, i: usize) {
        let lid = self.0.worlds.levels[i].id;
        // `level.dat` is written after this level's chunks, entities and POI (`MinecraftServer.saveAllChunks`,
        // `MinecraftServer`): the flag is set by `level_autosave` and taken once both chunk queues are empty and no POI
        // chunk is still waiting for its encode (`poi.tick` drains them). The write is queued behind the chunk writes already handed
        // to the IO pool, and behind the POI writes already queued on the fs-writer, so it reaches the disk after all of them.
        if !self.0.worlds.levels[i].entity_autosave_pending()
            && !self.0.worlds.levels[i].poi.has_dirty()
            && self.0.worlds.levels[i].world.take_level_dat_after_sweep()
        {
            self.0.worlds.levels[i].world.save_level_dat_after_writes();
        }
        let Some((chunks, _ticks, worst_ns)) = self.0.worlds.levels[i].world.sweep_done.take() else {
            return;
        };
        let Some(cycle) = self.0.worlds.autosave_cycle.as_mut() else {
            // A sweep outside a cycle (a `begin_autosave` this host did not
            // see, e.g. a world loaded mid-cycle): drop the report.
            return;
        };
        cycle.pending.remove(&lid);
        cycle.chunks += u64::from(chunks);
        cycle.worst_drain_ns = cycle.worst_drain_ns.max(worst_ns);
        if cycle.pending.is_empty() {
            let chunks = cycle.chunks;
            let worst = cycle.worst_drain_ns;
            self.0.worlds.autosave_cycle = None;
            // `commands.save.success` ("Saved the game",
            // `SaveAllCommand`) — the one INFO line an autosave
            // cycle earns; the per-level detail lines are DEBUG.
            tracing::info!("Saved the game ({chunks} chunks, worst drain {:.2} ms)", worst as f64 / 1e6);
        }
    }

    /// The periodic save of one level, on the `autosavePeriod` cadence the
    /// world's tick sets `autosave_due` for (`MinecraftServer.saveEverything`
    /// silent autosave, `MinecraftServer` →
    /// `ChunkMap.saveAllChunks(false)`): POI sections, entity chunks and the
    /// `SavedDataStorage` files of the level, plus the server-wide stores
    /// when this is the overworld. The world's own part (block entities +
    /// dirty chunks) already ran inside `world.tick`/`tick_fast`
    /// (`begin_autosave`/`drain_autosave`). Timed per step and reported in
    /// one line — this block is what made `world-housekeeping` a 50+ ms
    /// tick every 5 minutes.
    fn level_autosave(&mut self, i: usize) {
        let lid = self.0.worlds.levels[i].id;
        if !self.0.worlds.levels[i].world.take_autosave_due() {
            return;
        }
        // This level joined the open autosave cycle (`MinecraftServer.autoSave`,
        // `MinecraftServer`): `note_autosave_sweep` collects its
        // `sweep_done` report until `pending` empties and the one INFO line prints.
        self.0.worlds.autosave_cycle
            .get_or_insert_with(|| AutosaveCycle {
                pending: FxHashSet::default(),
                chunks: 0,
                worst_drain_ns: 0,
            })
            .pending
            .insert(lid);
        let mut steps: Vec<(&str, u64)> = Vec::with_capacity(16);
        macro_rules! step {
            ($name:literal, $body:expr) => {{
                let t = std::time::Instant::now();
                $body;
                steps.push(($name, t.elapsed().as_nanos() as u64));
            }};
        }
        step!("poi-flush", self.0.worlds.levels[i].poi.queue_all());
        step!("entity-queue", self.0.worlds.levels[i].begin_entity_autosave());
        self.0.worlds.levels[i].world.level_dat_due = true;
        // `SavedDataStorage.scheduleSave` rides the autosave
        // (`EnderDragonFight.setDirty` marks the fight data).
        step!("end-fight", crate::gameplay::end_fight::save(self, lid));
        // `Raids.setDirty` rides the same autosave (`raids.dat`).
        step!("raids", crate::gameplay::raids::save(self, lid));
        // `WanderingTraderData` is `SavedData` too (`wandering_trader.dat`).
        step!("wandering-trader", crate::gameplay::wandering_trader::save(self, lid));
        // The border is `SavedData` too (`WorldBorder.TYPE`,
        // `world_border.dat`), saved with every autosave.
        step!("border", crate::world::border::save(self, lid));
        // `TicketStorage` (`chunk_tickets.dat`), the same store.
        step!("tickets", self.0.worlds.levels[i].save_chunk_tickets());
        // Map saved data rides the overworld's autosave (it lives in its `data/` folder).
        if lid == crate::level::LevelId::OVERWORLD {
            // `GameRuleMap` lives in the same server-wide `data/` folder and
            // rides the same `SavedDataStorage` schedule (Rule 11: one small
            // NBT write per autosave, never per tick).
            step!("gamerules", crate::world::gamerules::save_file(
                &self.0.core.config.world_dir,
                &self.0.core.gamerules,
            ));
            step!(
                "worldgen-settings",
                crate::world::world_gen_settings::save_file(
                    &self.0.core.config.world_dir,
                    self.overworld().world.level_dat.seed,
                )
            );
            step!("maps", crate::gameplay::maps::save_dirty(self));
            step!("scoreboard", crate::scoreboard::save(self));
            // The remaining server-wide stores ride the same
            // `SavedDataStorage.scheduleSave` (Rule 11: one small NBT write
            // per autosave, never per tick).
            step!("random-sequences", self.0.core.random_sequences.save(&self.0.core.config.world_dir));
            step!(
                "bossbars",
                crate::command::bossbar_cmds::save(&self.0.core.config.world_dir, &mut self.0.players.custom_bossbars)
            );
            step!("scheduled-events", self.0.core.scheduled_events.save(&self.0.core.config.world_dir));
            step!("stopwatches", self.0.core.stopwatches.save());
            // `SavedDataStorage.save` for `command_storage` — the
            // `/data … storage` tags written since the last save.
            step!("command-storage", self.0.core.command_storage.save());
        }
        let world = &self.0.worlds.levels[i].world;
        let detail: Vec<String> = steps
            .iter()
            .map(|(n, ns)| format!("{n}={:.2}", *ns as f64 / 1e6))
            .collect();
        tracing::debug!(
            "autosave level {}: begin={:.2}ms(q={:.2}/s={:.2}) drain(last)={:.2}ms backlog={}+be{} steps=[{}]",
            lid.0,
            world.last_begin_autosave_ns as f64 / 1e6,
            world.last_begin_queue_ns as f64 / 1e6,
            world.last_begin_scan_ns as f64 / 1e6,
            world.last_drain_autosave_ns as f64 / 1e6,
            world.autosave_backlog.len(),
            world.autosave_be_backlog.len(),
            detail.join(" ")
        );
    }

    /// Game hooks (`GameMode::on_tick`) — the mode is taken out while it
    /// runs so the host can borrow `&mut Server`, then put back; host-
    /// driven deaths inside `on_tick` land in `pending_death_events` and
    /// are cleared here after the hook.
    /// `Raids.tick` behind the freeze gate.
    fn raids_tick_sys(&mut self) {
        if self.0.core.tickrate.runs_normally() {
            crate::gameplay::raids::tick(self);
        }
    }

    fn game_hook_tick(&mut self) {
        crate::gameplay::entities::drain_removal_events(self);
        if self.0.services.listen_mask.has(crate::gameplay::EventKind::Tick) {
            let mut g = self.0.services.game.take();
            if let Some(g) = g.as_mut() {
                g.on_tick(self);
                crate::profile::section_close(self);
            }
            self.0.services.game = g;
        }
        if self.0.services.listen_mask.has(crate::gameplay::EventKind::InventoryChanged) {
            crate::gameplay::inventory::notify_inventory_changes(self);
        } else {
            self.0.players.inventory_baseline.clear();
        }
        if self.0.services.listen_mask.has(crate::gameplay::EventKind::EnderChestChanged) {
            crate::gameplay::inventory::notify_ender_chest_changes(self);
        } else {
            self.0.players.ender_baseline.clear();
        }
        self.0.players.pending_death_events.clear();
    }
    /// The connection tick of one player; `physics` adds its `ServerPlayer.doTick` movement. The move probe runs it
    /// without, since the oracle's `doTick` is a no-op.
    pub(crate) fn player_tick(&mut self, id: i32) {
        self.player_tick_with(id, true);
    }

    /// `ServerPlayer.doTick`'s movement for one player (`LivingEntity.travel` on the server player: gravity, friction,
    /// and the vertical collision that refreshes on-ground). Travel can touch a block before the connection restores
    /// the packet-owned position. Keep the contact displacement for `stepOn`, never in the movement anchors.
    fn player_do_tick_physics(&mut self, id: i32) {
        let _prof_tick_physics = crate::movement_profile::Guard::new(crate::movement_profile::TICK_PHYSICS);
        // `LivingEntity.aiStep`'s fall-flying hook (`LivingEntity`):
        // `if (isFallFlying()) updateFallFlying();` runs before `travel`, and
        // `LivingEntity.tick`'s tail bumps `fallFlyTicks` on a
        // gliding tick and zeroes it otherwise. `updateFallFlying` reads
        // `fallFlyTicks + 1`, so the counter advances here, one tick ahead of
        // the tail — vanilla's `aiStep`/`tick`-tail order inside one tick.
        if crate::gameplay::glide::player_is_fall_flying(
            self.0.players.players.get(&id).unwrap(),
        ) {
            crate::gameplay::glide::update_fall_flying(self, id);
            if let Some(p) = self.0.players.players.get_mut(&id) {
                p.fall_fly_ticks += 1;
            }
        } else if let Some(p) = self.0.players.players.get_mut(&id) {
            p.fall_fly_ticks = 0;
        }
        // `LivingEntity.travel`'s deltaMovement bookkeeping for the server
        // player (`Player.travel` → `travelInAir`, LivingEntity:
        // 2422-2444 + Player): `Entity.move` inside
        // `handleRelativeFrictionAndCalculateMovement` already ran the
        // post-move normalization (26.2 `Block.getBounceRestitution()`,
        // `Block`, is the landing hook: ordinary blocks have
        // restitution 0, so `delta.y` is still zeroed on landing as 26.1.2's
        // `updateEntityMovementAfterFallOn` did at `Block`;
        // `handleOnClimbable` clamps it on climbables,
        // LivingEntity), then the vertical component gains
        // one step of effective gravity under 0.98 drag — a standing
        // player sits at `(0 - 0.08) * 0.98 = -0.0784`, which is what
        // `LivingEntity.knockback` folds into `min(0.4, dy/2 + 0.4)` =
        // 0.3608 on hit. Horizontal axes are NOT touched: the input accel
        // (`moveRelative`) is approximated by adopting the accepted
        // move-packet displacement, and friction-decaying stale horizontal
        // delta would fight that proxy. Skipped on the branches `travel`
        // takes instead: in fluid (`travelInFluid`), fall-flying
        // (`travelFallFlying`), riding (`travelRidden`), spectator
        // (`noPhysics`), and `abilities.flying` (`Player.travel` restores
        // `originalY * 0.6` after `travelFlying`'s gravity math).
        let snap = {
            let Some(p) = self.0.players.players.get(&id) else { return };
            let riding = p.vehicle.is_some();
            let spectator = p.gamemode == crate::player::GAMEMODE_SPECTATOR;
            let fall_flying = p.pose == crate::player::pose::FALL_FLYING;
            if riding || spectator || fall_flying {
                return;
            }
            let flying = p.is_flying;
            let feet = crate::gameplay::entities::block_pos_of(p.pos);
            let world = &self.level(p.level).world;
            let cached = beichen_world::state::CachedWorld4x4::new(world);
            let st = cached.block_state(feet);
            let on_climbable = !st.is_air() && mc_data::tags::block_contains("climbable", st.block().0);
            // The pre-gravity vertical delta with the pre-move
            // normalizations: `handleOnClimbable` clamps on climbables
            // (LivingEntity) and `aiStep` collapses
            // |y| < 0.003 (LivingEntity).
            let mut dy = p.delta.y;
            if on_climbable {
                dy = dy.max(-0.15000000596046448);
            }
            if dy.abs() < 0.003 {
                dy = 0.0;
            }
            if flying {
                // `Player.travel` flying tail (Player): `originalY * 0.6`, no fluid/friction needed.
                if let Some(p) = self.0.players.players.get_mut(&id) {
                    p.delta.y = dy * 0.6;
                }
                return;
            }
            let aabb = p.bounding_box();
            // EE4: fuse `is_in_water`, `is_in_lava`, and lava `fluid_height <= 0.4`
            // into ONE `CachedWorld4x4` scan over `aabb.deflated(0.001)`.
            let (in_water, in_lava, lava_shallow) = {
                use mc_physics::{AabbExt as _, BlockGetter as _};
                let shrunk = aabb.deflated(0.001, 0.001, 0.001);
                let x0 = shrunk.min_x.floor() as i32;
                let y0 = shrunk.min_y.floor() as i32;
                let z0 = shrunk.min_z.floor() as i32;
                let x1 = shrunk.max_x.ceil() as i32 - 1;
                let y1 = shrunk.max_y.ceil() as i32 - 1;
                let z1 = shrunk.max_z.ceil() as i32 - 1;
                let mut water = false;
                let mut lava_h = 0.0f64;
                'fluid_scan: for x in x0..=x1 {
                    for y in y0..=y1 {
                        for z in z0..=z1 {
                            let pos = BlockPos::new(x, y, z);
                            let state = cached.block_state(pos);
                            if state.is_air() {
                                continue;
                            }
                            let phys = state.physics();
                            if !phys.has_fluid {
                                continue;
                            }
                            let ft = phys.fluid_type;
                            if ft != 1 && ft != 2 {
                                continue;
                            }
                            let h = cached.fluid_height_at(pos);
                            let top = y as f64 + h;
                            if top < shrunk.min_y {
                                continue;
                            }
                            let depth = top - aabb.min_y;
                            if depth <= 0.0 {
                                continue;
                            }
                            if ft == 1 {
                                water = true;
                                break 'fluid_scan;
                            } else if depth > lava_h {
                                lava_h = depth;
                            }
                        }
                    }
                }
                let lava = !water && lava_h > 0.0;
                (water, lava, lava && lava_h <= 0.4)
            };
            // `EntityCollisionContext.of(player)` (the `new
            // EntityCollisionContext(entity, false, false)` branch):
            // `entityBottom` = feet y, `descending` = shift.
            let mut ctx = mc_physics::EntityCtx::moving(p.pos.y, p.input_shift);
            ctx.fall_distance = p.fall_distance;
            ctx.can_walk_on_powder_snow = crate::player::can_walk_on_powder_snow(p);
            // `travelInAir`'s horizontal friction
            // (LivingEntity, 2443):
            // `friction = blockFriction * 0.91` applied to
            // the horizontal deltaMovement every tick.
            let friction = if !in_water && !in_lava {
                if p.on_ground {
                    mc_physics::fluid::block_friction(p.pos, &cached) as f64 * 0.91
                } else {
                    0.91
                }
            } else {
                0.91
            };
            let (dx_pre, dz_pre) = (p.delta.x, p.delta.z);
            let (slow_falling, levitation) = if p.effects.is_empty() {
                (false, None)
            } else {
                static SLOW_FALLING_ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
                static LEVITATION_ID: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
                let sf_id = *SLOW_FALLING_ID
                    .get_or_init(|| crate::gameplay::health::effect_id("minecraft:slow_falling"));
                let lev_id = *LEVITATION_ID
                    .get_or_init(|| crate::gameplay::health::effect_id("minecraft:levitation"));
                (
                    p.effects.contains_key(&sf_id),
                    p.effects.get(&lev_id).map(|l| l.amplifier),
                )
            };
            (
                dy,
                in_water,
                in_lava,
                lava_shallow,
                p.input_jump,
                slow_falling,
                levitation,
                p.attributes.value_now("gravity"),
                aabb,
                ctx,
                p.level,
                dx_pre,
                dz_pre,
                dx_pre * friction,
                dz_pre * friction,
            )
        };
        let (
            dy_pre,
            in_water,
            in_lava,
            lava_shallow,
            input_jump,
            slow_falling,
            levitation,
            grav_attr,
            aabb,
            ctx,
            level_id,
            dx_pre,
            dz_pre,
            dx_friction,
            dz_friction,
        ) = snap;
        if in_water || in_lava {
            // `LivingEntity.aiStep` → `jumpInLiquid` (`+0.04/tick` upward buoyancy when
            // holding jump in lava), then `travelInFluid` (`travelInWater` / `travelInLava`):
            // decay velocity under fluid drag instead of leaving pre-entry fall
            // velocity frozen on `p.delta` (otherwise lava/fire `markHurt`
            // resends stale negative velocity via `SetEntityMotion`).
            let dy_pre = if in_lava && input_jump { dy_pre + 0.04 } else { dy_pre };
            let getter = beichen_world::state::CachedWorld4x4::new(&self.level(level_id).world);
            let (movement, _) =
                mc_physics::collide(aabb, Vec3::new(0.0, dy_pre, 0.0), 0.0, false, &getter, &[], Some(ctx));
            let v_collided = dy_pre != movement.y;
            let dy_move = if v_collided { 0.0 } else { movement.y };
            let grav =
                mc_rules::effects::effective_gravity(grav_attr, dy_pre <= 0.0, slow_falling);
            let fluid_fall_adj = |y: f64| -> f64 {
                if grav == 0.0 {
                    return y;
                }
                if dy_pre <= 0.0 && (y - 0.005).abs() >= 0.003 && (y - grav / 16.0).abs() < 0.003 {
                    -0.003
                } else {
                    y - grav / 16.0
                }
            };
            let (dx, dy, dz) = if in_lava {
                let y = if lava_shallow {
                    // `fluid_fall_adj` already applies gravity (`- grav / 16.0`);
                    // do not subtract `grav / 4.0` a second time here.
                    fluid_fall_adj(dy_move * 0.800_000_011_920_929)
                } else {
                    let mut y = dy_move * 0.5;
                    if grav != 0.0 {
                        y -= grav / 4.0;
                    }
                    y
                };
                (dx_pre * 0.5, y, dz_pre * 0.5)
            } else {
                let y = fluid_fall_adj(dy_move * 0.800_000_011_920_929);
                (dx_pre * 0.8, y, dz_pre * 0.8)
            };
            if let Some(p) = self.0.players.players.get_mut(&id) {
                if dy_pre.abs() > 0.0 {
                    p.on_ground = v_collided && dy_pre < 0.0;
                    if p.on_ground {
                        p.step_contact_dy = movement.y;
                    }
                }
                p.delta.x = dx;
                p.delta.y = dy;
                p.delta.z = dz;
            }
        } else {
            // `move(SELF, (0, dy, 0))`: a shortened move = vertical
            // collision → `updateEntityMovementAfterFallOn` zeroes y;
            // `verticalCollisionBelow` refreshes `on_ground` (only
            // when `|dy| > 0`, Entity).
            let getter = beichen_world::state::CachedWorld4x4::new(&self.level(level_id).world);
            let (movement, _) =
                mc_physics::collide(aabb, Vec3::new(0.0, dy_pre, 0.0), 0.0, false, &getter, &[], Some(ctx));
            let v_collided = dy_pre != movement.y;
            let dy_move = if v_collided { 0.0 } else { movement.y };
            let grav =
                mc_rules::effects::effective_gravity(grav_attr, dy_move <= 0.0, slow_falling);
            let dy = levitation
                .map(|a| mc_rules::effects::levitation_delta_y(dy_move, a))
                .unwrap_or(dy_move - grav)
                * 0.98;
            if let Some(p) = self.0.players.players.get_mut(&id) {
                if dy_pre.abs() > 0.0 {
                    p.on_ground = v_collided && dy_pre < 0.0;
                    if p.on_ground {
                        p.step_contact_dy = movement.y;
                    }
                }
                p.delta.y = dy;
                p.delta.x = dx_friction;
                p.delta.z = dz_friction;
            }
        }
    }

    /// Keepalive + chunk-center + view-diff + chunk send for one player (`tickPlayer`); `physics` runs `doTick` first.
    pub(crate) fn player_tick_with(&mut self, id: i32, physics: bool) {
        let (was_first_tick, fire_burp) = if let Some(p) = self.0.players.players.get_mut(&id) {
            // `Entity.firstTick` is cleared by the first tick (`Entity`).
            let was_first_tick = p.first_tick;
            p.first_tick = false;
            p.step_contact_dy = 0.0;
            let burp = if p.burp_delay_ticks > 0 {
                p.burp_delay_ticks -= 1;
                if p.burp_delay_ticks == 0 {
                    Some((p.level, p.pos, p.burp_pitch))
                } else {
                    None
                }
            } else {
                None
            };
            (was_first_tick, burp)
        } else {
            (false, None)
        };
        if was_first_tick {
            self.0.sync_waypoint_transmitter(id);
        }
        if let Some((b_level, b_pos, b_pitch)) = fire_burp {
            use beichen_combat::CombatOps as _;
            self.broadcast_actor_sound(
                b_level,
                "minecraft:entity.player.burp",
                b_pos,
                beichen_state::misc_state::SoundSource::Players,
                0.5,
                b_pitch,
                Some(id),
            );
        }
        let now_ms = self.millis();
        // `ServerEntity.sendChanges` (`ServerLevel.tick` → `chunkSource.tick`, `ServerLevel`) drains the dirty
        // attribute set before the connection tick, where `ServerGamePacketListenerImpl.tickPlayer` runs
        // `ServerPlayer.doTick` (`ServerGamePacketListenerImpl`) and so `detectEquipmentUpdates`
        // (`LivingEntity`). So the changes made by this tick's inbound packets ship here, and the ones the
        // detection pass and `updatePlayerAttributes` mark ship on the next tick (the oracle's `sweeping_damage_ratio`
        // packet, then its `player.block_break_speed` packet one tick later, `uhc-crit-sprint`).
        // The waypoint half of `updatePlayerAttributes` and `refreshDirtyAttributes`: the crouch modifier, then the
        // receive and transmit hooks of every attribute the tick changed (`gameplay::waypoints::tick_player`).
        crate::gameplay::waypoints::tick_player(self, id);
        crate::gameplay::health::flush_attribute_sync(self, id);
        // Menu slots read live shared backing, before any click/diff can use
        // a stale copy left by another viewer or a hopper.
        let container_rate = self
            .0
            .players
            .players
            .get(&id)
            .map(|p| self.level_knobs(p.level).paper_world.tick_rates.container_update)
            .unwrap_or(1);
        if container_rate <= 1 || self.0.core.tick_count % container_rate as u64 == 0 {
            crate::gameplay::containers::refresh_open_menu(self, id);
        }
        beichen_state::gui::team_inventory_sync_on(
            &mut self.0.players,
            &mut self.0.services.plugin_guis,
            id,
            true,
        );
        // `ServerPlayer.doTick` → `PlayerAdvancements.flushDirty` (ServerPlayer).
        crate::gameplay::advancements::tick_player(self, id);
        // `ServerPlayer.doTick` → `sendPostEffects` when dirty (`ServerPlayer`).
        crate::gameplay::post_effects::tick_player(self, id);
        // `ServerPlayer.tick` → `trackEnteredOrExitedLavaOnVehicle`
        // (`ServerPlayer`).
        crate::gameplay::vehicle::track_entered_or_exited_lava_on_vehicle(self, id);
        // `ServerPlayer.doTick` → `containerMenu.stillValid` (`ServerPlayer`): a block-backed menu
        // whose container is gone or out of reach closes on this tick, and a merchant menu whose trader left
        // trade reach does too.
        crate::gameplay::containers::close_if_invalid(self, id);
        crate::gameplay::merchant::close_if_invalid(self, id);
        let (conn, is_bot) = {
            let Some(p) = self.0.players.players.get(&id) else { return };
            (p.conn.clone(), p.is_bot)
        };
        // `ServerCommonPacketListenerImpl.keepConnectionAlive` (Paper 30 s timeout +
        // multi-pending queue): send a fresh challenge every 15 s per player and
        // disconnect only if the oldest unanswered challenge is >= 30 s old.
        // Virtual bots have no client socket and never time out on keepalive.
        if !is_bot {
            let ka_action = self.0.players.players.get_mut(&id).map(|p| {
                if p.keepalive.is_timed_out(now_ms) {
                    Err((p.keepalive.oldest_pending_ms().unwrap_or(now_ms), p.keepalive.idle_ticks))
                } else if p.keepalive.should_send(now_ms) {
                    let id_r = self.0.core.tick_count as i64 ^ rand_u64() as i64;
                    p.keepalive.record_sent(id_r, now_ms);
                    Ok(Some(id_r))
                } else {
                    Ok(None)
                }
            });
            match ka_action {
                Some(Err((oldest_ms, idle_ticks))) => {
                    tracing::warn!(
                        eid = id,
                        elapsed_ms = now_ms.saturating_sub(oldest_ms),
                        idle_ticks,
                        "disconnecting player on keepalive timeout"
                    );
                    // `TIMEOUT_DISCONNECTION_MESSAGE` (`ServerCommonPacketListenerImpl, 118-130`).
                    conn.disconnect_text(Text::translatable("disconnect.timeout"));
                    self.remove_player(conn.id, id);
                    return;
                }
                Some(Ok(Some(id_r))) => {
                    conn.send(wp::KeepAlive::ID, &wp::KeepAlive { id: id_r });
                }
                _ => {}
            }
        }

        // `ServerPlayer.tick`'s `wardenSpawnTracker.tick()` (`ServerPlayer`).
        if let Some(p) = self.0.players.players.get_mut(&id) {
            p.warden_spawn_tracker.tick();
        }

        // `Player.tick`'s sleep counter and `LivingEntity.tick`'s bed-exists wake.
        crate::gameplay::sleep::sleep_tick(self, id);
        // `Entity.baseTick` → `handlePortal` (`Entity`,
        // `Entity`) — runs before the connection-side
        // movement/chunk work below, matching vanilla's entity tick order.
        self.portal_tick(id);
        // `LivingEntity.recheckStatus` → `onLeaveCombat`
        // (`CombatTracker`): the combat window expiry sends
        // `ClientboundPlayerCombatEndPacket` with the duration.
        crate::gameplay::combat_tracker_support::tick_combat(self, id);
        if !self.0.players.players.contains_key(&id) {
            return; // portal travel removed the player (kicked/disconnected)
        }

        // `LivingEntity.detectEquipmentUpdates` (LivingEntity, every tick):
        // a changed equipment stack re-applies its item's attribute modifiers, and the
        // syncable attributes that moved reach the player and its trackers.
        let changed = crate::gameplay::health::collect_equipment_changes(self, id);
        if !changed.is_empty() {
            // `LivingEntity.collectEquipmentChanges` runs the changed slots' location effects
            // (`LivingEntity`) before the attribute refresh.
            crate::gameplay::health::apply_equipment_changes(self, id, &changed);
            crate::gameplay::health::refresh_attributes_changed(self, id, &changed);
        }

        // Wire day-time (computed before the `players` mut-borrow — it
        // reads `self.gamerules`/`self.world`).
        let world_age_wire = self.world_age_wire();
        // `receivedMovePacketCount` merges into `known` each tick
        // (ServerGamePacketListenerImpl.tick).
        // `ServerGamePacketListenerImpl.tickPlayer` tail:
        // capture the root vehicle the player controls and re-anchor the
        // vehicle move-validation positions. Both anti-fly kicks ARE enforced
        // below, as vanilla: the player kick (`multiplayer.disconnect.flying`,
        // ) and the vehicle kick; the floating flags are
        // computed from the claimed `oyDist`, so a falling vehicle never counts.
        // `ServerGamePacketListenerImpl.tick`: the anti-fly kicks.
        //
        // `getMaximumFlyingTicks(entity)`:
        // `gravity < 1e-5 → i32::MAX`, else
        // `ceil(80 * max(0.08 / gravity, 1))` — so an ordinary 0.08-gravity
        // entity gets 80 ticks and anything heavier is allowed longer in
        // proportion.
        fn max_flying_ticks(gravity: f64) -> i32 {
            if gravity < 9.999999747378752e-6 {
                return i32::MAX;
            }
            let modifier = 0.08 / gravity;
            (80.0 * modifier.max(1.0)).ceil() as i32
        }
        // EE4: only evaluate `attributes.value_now("gravity")` when the player
        // is actually flagged floating (>99.9% of ticks skip the attribute lookup).
        let kick_player = {
            let Some(p) = self.0.players.players.get_mut(&id) else { return };
            let eligible = p.client_is_floating
                && p.sleeping_pos.is_none()
                && p.vehicle.is_none()
                && !p.dead;
            if eligible {
                let player_limit = max_flying_ticks(p.attributes.value_now("gravity"));
                p.above_ground_tick_count += 1;
                p.above_ground_tick_count > player_limit
            } else {
                p.client_is_floating = false;
                p.above_ground_tick_count = 0;
                false
            }
        };
        if kick_player {
            // `disconnect(Component.translatable("multiplayer.disconnect.flying"))`.
            if let Some(p) = self.0.players.players.get_mut(&id) {
                p.conn.disconnect_text(mc_protocol::text::Text::translatable(
                    "multiplayer.disconnect.flying",
                ));
            }
            if let Some(conn_id) = self.0.players.players.get(&id).map(|p| p.conn_id) {
                self.remove_player(conn_id, id);
            }
            return;
        }
        let controlled = crate::gameplay::vehicle::controlled_vehicle(self, id);
        let vehicle_feet = controlled.and_then(|v| self.entity_of(v).map(|ve| (v, ve.feet_pos())));
        // A store entity has no `gravity` attribute, so vanilla's
        // `Entity.getGravity()` default (0.08) applies (`Entity`).
        let vehicle_gravity = 0.08;
        let vehicle_limit = max_flying_ticks(vehicle_gravity);
        let kick_vehicle = {
            let Some(p) = self.0.players.players.get_mut(&id) else { return };
            match vehicle_feet {
                Some((v, feet)) => {
                    p.last_vehicle = Some(v);
                    p.vehicle_first_good = feet;
                    p.vehicle_last_good = feet;
                    if p.client_vehicle_is_floating {
                        p.above_ground_vehicle_tick_count += 1;
                        p.above_ground_vehicle_tick_count > vehicle_limit
                    } else {
                        p.above_ground_vehicle_tick_count = 0;
                        false
                    }
                }
                None => {
                    p.last_vehicle = None;
                    p.client_vehicle_is_floating = false;
                    p.above_ground_vehicle_tick_count = 0;
                    false
                }
            }
        };
        if kick_vehicle {
            if let Some(p) = self.0.players.players.get_mut(&id) {
                p.conn.disconnect_text(mc_protocol::text::Text::translatable(
                    "multiplayer.disconnect.flying",
                ));
            }
            if let Some(conn_id) = self.0.players.players.get(&id).map(|p| p.conn_id) {
                self.remove_player(conn_id, id);
            }
            return;
        }
        if !self.0.players.players.contains_key(&id) {
            return;
        }
        // `ServerPlayer.tick`'s camera block (`ServerPlayer`):
        // a spectator whose camera is another entity is snapped onto it, and
        // the camera is released on sneak or when the entity is gone.
        crate::gameplay::spectator::tick_camera(self, id);
        if !self.0.players.players.contains_key(&id) {
            return;
        }
        if physics {
            if is_bot {
                crate::bot::bot_physics_tick(self, id);
            } else {
                self.player_do_tick_physics(id);
            }
        }


        let Some(p) = self.0.players.players.get_mut(&id) else { return };
        // The move validator's `expectedDist` is per-tick: vanilla compares the
        // client's claim against `deltaMovement` as it stands when the packet
        // arrives, and an impulse from a previous tick is not a licence to move
        // fast this tick. `p.delta` cannot serve as that yardstick (it carries
        // the display Motion and the `travelInAir` friction tail), so its own
        // copy resets here, after the movement above has been accounted for.
        p.expected_dist = Vec3::default();
        p.known_move_packet_count = p.received_move_packet_count;
        // `ServerGamePacketListenerImpl.tick` → `resetPosition`: BOTH
        // moved-validation anchors re-snap to the authoritative position at
        // the start of each tick (`tickPlayer` runs before inbound packets;
        // previously only `first_good` re-snapped, so `last_good` went stale
        // across teleports/mode moves and the next legit move claimed a
        // huge/NaN delta against it).
        p.first_good = p.pos;
        p.last_good = p.pos;
        if p.boarding_cooldown > 0 {
            p.boarding_cooldown -= 1;
        }
        // `ServerGamePacketListenerImpl.tick` (`ServerGamePacketListenerImpl`):
        // both spam throttlers decay one count per tick (`TickThrottler.tick`,
        // `TickThrottler`).
        if p.chat_spam_count > 0 {
            p.chat_spam_count -= 1;
        }
        if p.command_spam_count > 0 {
            p.command_spam_count -= 1;
        }
        // `dropSpamThrottler.tick()` (`ServerGamePacketListenerImpl`).
        p.drop_throttle.tick();
        p.keepalive.idle_ticks += 1;
        // `tickClientLoadTimeout` — movement unlocks after 60 ticks even if
        // `player_loaded` never arrives (vanilla safety net).
        if p.client_load_timeout > 0 {
            p.client_load_timeout -= 1;
        }
        // `ChunkMap.move` re-runs `skipPlayer` every tick (ChunkMap): a spectator that regains chunk
        // loading (a game-mode or `spectators_generate_chunks` change) requests its whole view, as the `addPlayer` in
        // that branch does. A chunk crossing below requests only the chunks it enters.
        let chunks_sent = if is_bot {
            0
        } else {
        let spectators_load = crate::level::spectators_load_chunks(&self.0.core.gamerules, &self.0.core.knobs);
        let loads = beichen_player::chunk_stream::view_loads_chunks(p.gamemode, spectators_load);
        // If a cross-level teleport is already queued for this player this tick,
        // skip outgoing-dimension chunk streaming so no old-dimension chunks are
        // dispatched right ahead of `CrossLevelFlush`'s `Respawn`.
        let pending_cross_level = self.0.effects.cross_level.iter().any(|op| {
            matches!(
                op,
                crate::level::CrossLevelOp::MovePlayer { eid, to, .. }
                    if *eid == id && *to != p.level
            )
        });
        if !pending_cross_level {
            if loads && !p.view_loads {
                let level = p.level;
                let center = p.view.center;
                let mut whole = Vec::new();
                p.view.for_each(|c| whole.push(c));
                for pos in whole {
                    let world = &mut self.0.worlds.levels[level.0 as usize].world;
                    let prio = beichen_world::chunkio::LoadPriority::for_distance(center, pos);
                    world.request_view_load_with_priority(pos, prio);
                    if world.is_sendable(pos) {
                        p.chunk_sender.mark_pending(pos);
                    }
                }
            }
            p.view_loads = loads;
            // Chunk crossing: `ServerPlayer.checkMovement` → update center +
            // tracking view diff.
            let cp = p.chunk_pos();
            if cp != p.view.center {
                let old = p.view;
                p.view.center = cp;
                let new_view = p.view;
                let conn2 = p.conn.clone();
                conn2.send(wp::SetChunkCacheCenter::ID, &wp::SetChunkCacheCenter { x: cp.x, z: cp.z });
                let mut enters = Vec::new();
                let mut leaves = Vec::new();
                TrackingView::difference(Some(old), new_view, |c| enters.push(c), |c| leaves.push(c));
                // Nearest-first requests, as at join: the IO workers serve a
                // region's queue FIFO, so entering chunks load (and promote)
                // roughly distance-ordered, matching vanilla's
                // `ChunkTaskPriorityQueue` spread (ChunkMap).
                enters.sort_by_key(|pos| {
                    let dx = (pos.x - cp.x) as i64;
                    let dz = (pos.z - cp.z) as i64;
                    dx * dx + dz * dz
                });
                let p_level = p.level;
                let throttle_loads = p.chunk_sender.max_load_rate_per_sec > 0.0;
                for pos in &enters {
                    let world = &mut self.0.worlds.levels[p_level.0 as usize].world;
                    // `ChunkMap.applyChunkTrackingView` marks only a ready chunk (ChunkMap); a chunk still
                    // loading is marked by `handle_ready_chunk`. Skip `pending_loads` for already-ticking
                    // chunks so hot chunks never burn `load_quota` ahead of genuinely unloaded ones.
                    if world.is_sendable(*pos) {
                        p.chunk_sender.mark_pending(*pos);
                    } else if loads {
                        if throttle_loads {
                            p.chunk_sender.queue_pending_load(*pos);
                        } else {
                            let prio = beichen_world::chunkio::LoadPriority::for_distance(cp, *pos);
                            world.request_view_load_with_priority(*pos, prio);
                        }
                    }
                }
                // Fast-moving players and spectators move into chunks that entered their
                // view ticks ago at `r = vd` (`Low` priority). Promote any still-loading
                // or backlogged chunks in the new inner 5×5 (`r <= 2`) to `High` in O(1).
                if loads {
                    let world = &mut self.0.worlds.levels[p_level.0 as usize].world;
                    for dx in -2..=2 {
                        for dz in -2..=2 {
                            let inner = ChunkPos::new(cp.x + dx, cp.z + dz);
                            if !world.is_sendable(inner) && world.is_loading(inner) {
                                world.boost_load_priority(
                                    inner,
                                    beichen_world::chunkio::LoadPriority::High,
                                );
                            }
                        }
                    }
                }
                // `dropChunk` sends `ForgetLevelChunk` only for a living player (PlayerChunkSender).
                let alive = !p.dead && p.health > 0.0;
                for pos in &leaves {
                    p.chunk_sender.drop_chunk(&conn2, *pos, alive);
                }
                if !leaves.is_empty() {
                    // Deferred loads for chunks that just left fall out of
                    // the queue here instead of accumulating behind the
                    // player during sustained movement.
                    p.chunk_sender.retain_pending_loads_in_view(p.view);
                }
                self.0.players.tracker.mark_dirty(id);
                self.0.players.tracker.mark_viewer_dirty(id);
            }
            // Drain any rate-limited chunk-load requests (`player-max-chunk-load-rate`).
            if loads && !p.chunk_sender.pending_loads.is_empty() {
                let p_level = p.level;
                let world = &mut self.0.worlds.levels[p_level.0 as usize].world;
                if p.chunk_sender.max_load_rate_per_sec > 0.0 {
                    // Preserve fractional credit even when the next spend rounds up.
                    p.chunk_sender.load_quota = beichen_player::chunk_stream::load_quota_after_accrual(
                        p.chunk_sender.load_quota,
                        p.chunk_sender.max_load_rate_per_sec,
                    );
                    let mut budget = p.chunk_sender.load_quota.floor() as usize;
                    while budget > 0 {
                        let Some(pos) = p.chunk_sender.pop_pending_load() else { break };
                        if !p.view.contains(pos.x, pos.z) {
                            continue;
                        }
                        if world.is_sendable(pos) {
                            p.chunk_sender.mark_pending(pos);
                            continue;
                        }
                        // No is_loading shortcut: `request_view_load_with_priority` also
                        // upgrades an in-flight POI-gate probe (halo-only
                        // install) to a real view load and boosts priority if nearer.
                        let prio = beichen_world::chunkio::LoadPriority::for_distance(p.view.center, pos);
                        world.request_view_load_with_priority(pos, prio);
                        p.chunk_sender.load_quota -= 1.0;
                        budget -= 1;
                    }
                } else {
                    while let Some(pos) = p.chunk_sender.pop_pending_load() {
                        if p.view.contains(pos.x, pos.z) {
                            if world.is_sendable(pos) {
                                p.chunk_sender.mark_pending(pos);
                            } else {
                                let prio = beichen_world::chunkio::LoadPriority::for_distance(p.view.center, pos);
                                world.request_view_load_with_priority(pos, prio);
                            }
                        }
                    }
                }
            }
        }
        // `PlayerChunkSender.sendNextChunks` — framed variant: the chunk's
        // framed bytes are cached per chunk per threshold, so a chunk shared
        // by K viewers costs 1 encode + 1 zlib pass total (not K framings).
        // Compute the threshold from the already-borrowed player BEFORE
        // touching `self` again (all play conns share one threshold).
        let threshold = p.conn.threshold();
        let p_conn = p.conn.clone();
        let p_pos = p.chunk_pos();
        let p_level = p.level;
        // Split borrow: `p` (players) + the level's world stay disjoint.
        let levels = &mut self.0.worlds.levels;
        let world = &mut levels[p_level.0 as usize].world;
        let sender = &mut p.chunk_sender;
        // The Java sender retries in-flight chunks without blocking the
        // nearest ready frames. Unsendable chunks have no frame to wait for.
        if pending_cross_level {
            0
        } else if p_conn.is_bedrock() {
            crate::bedrock_play::stream_bedrock_chunks(
                sender,
                world,
                p_pos,
                p.pos.y as i32,
                crate::bedrock_play::bedrock_dimension_id(p_level),
                &p_conn,
            )
        } else {
            sender.send_next_chunks_framed_for_level(p_level.0, p_pos, &p_conn, &mut |pos| {
                use beichen_player::chunk_stream::Probe;
                let high_priority = (pos.x - p_pos.x).abs().max((pos.z - p_pos.z).abs()) <= 2;
                match world.framed_probe_with_priority(pos, threshold, high_priority) {
                    beichen_world::state::FrameProbe::Ready(b) => Probe::Send(b),
                    beichen_world::state::FrameProbe::InFlight => Probe::Wait,
                    beichen_world::state::FrameProbe::Unsendable => Probe::Gone,
                }
            })
        }
        };

        // Per-player synced metadata diff (pose/flags/health changes) —
        // bodies built while `p` is mut-borrowed, fanned out after.
        // Queued `meta_queue` items (absorption/effects from health.rs) ride
        // the same `set_entity_data` packet (`SynchedEntityData` packs every
        // dirty entry together).
        // `SynchedEntityData.packDirty` (`SynchedEntityData`):
        // only the entries whose value differs from the shadow go out, then the
        // shadow adopts them. The old all-or-nothing flush resent all five core
        // entries on every dirty tick, so an underwater player (air supply -1
        // per tick, `health.rs`) re-sent `pose=SWIMMING` every tick where
        // vanilla sends it once, and the pose rode the same packet as the
        // shared flags the input had just changed.
        let meta_items = {
            use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
            let shadow = p.meta_shadow;
            let flags = p.shared_flag_bits as i8;
            // At most five core entries plus whatever `meta_queue` holds; the
            // vector only allocates when something is actually dirty.
            let mut items: Vec<EntityDataItem> = Vec::new();
            if !shadow.sent || shadow.flags != flags {
                items.push(EntityDataItem::new(crate::player::meta::SHARED_FLAGS, EntityDataValue::Byte(flags)));
            }
            if !shadow.sent || shadow.pose != p.pose {
                items.push(EntityDataItem::new(crate::player::meta::POSE, EntityDataValue::Pose(p.pose)));
            }
            if !shadow.sent || shadow.health != p.health {
                items.push(EntityDataItem::new(crate::player::meta::HEALTH, EntityDataValue::Float(p.health)));
            }
            if !shadow.sent || shadow.absorption != p.absorption {
                items.push(EntityDataItem::new(crate::player::meta::ABSORPTION, EntityDataValue::Float(p.absorption)));
            }
            if !shadow.sent || shadow.air != p.air_supply {
                items.push(EntityDataItem::new(crate::player::meta::AIR_SUPPLY, EntityDataValue::Int(p.air_supply)));
            }
            // `DATA_LIVING_ENTITY_FLAGS` (`LivingEntity`, default 0
            // ) is stored entity data: it goes out only when a
            // `setLivingEntityFlag` write moved it off the shadow, exactly
            // like the other accessors here (`SynchedEntityData.packDirty`).
            // No `!shadow.sent` arm: vanilla's pairing sends non-defaults
            // only, and a fresh player byte is 0.
            if shadow.living_flags != p.living_flags {
                items.push(EntityDataItem::new(
                    crate::player::meta::LIVING_FLAGS,
                    EntityDataValue::Byte(p.living_flags),
                ));
            }
            items.extend(std::mem::take(&mut p.meta_queue));
            if items.is_empty() {
                None
            } else {
                p.meta_dirty = false;
                p.meta_shadow = crate::player::MetaShadow {
                    flags,
                    living_flags: p.living_flags,
                    pose: p.pose,
                    health: p.health,
                    absorption: p.absorption,
                    air: p.air_supply,
                    sent: true,
                };
                Some(items)
            }
        };
        let meta_body = meta_items.as_ref().map(|items| {
            let mut body = Vec::with_capacity(32);
            VarInt(p.eid).encode(&mut body);
            mc_protocol::metadata::encode_packed(items, &mut body);
            Bytes::from(body)
        });
        // Equipment for VIEWERS: only the slots that changed since the last flush
        // (`equipment_changed`, OR-ed by `collect_equipment_changes`). Vanilla
        // `handleEquipmentChanges` (LivingEntity) sends the `changedItems` slots
        // to trackers, and `sendPairingData` (ServerEntity) sends the non-empty
        // ones to a viewer that starts tracking the entity. Nothing is sent when no slot changed.
        let equip_slots = if p.equipment_dirty {
            p.equipment_dirty = false;
            let changed = std::mem::take(&mut p.equipment_changed);
            const WIRE: [mc_protocol::item::EquipmentSlot; 6] = [
                mc_protocol::item::EquipmentSlot::MainHand,
                mc_protocol::item::EquipmentSlot::OffHand,
                mc_protocol::item::EquipmentSlot::Feet,
                mc_protocol::item::EquipmentSlot::Legs,
                mc_protocol::item::EquipmentSlot::Chest,
                mc_protocol::item::EquipmentSlot::Head,
            ];
            let flats = crate::gameplay::health::equipment_flat_indices(&p.inventory);
            let slots: Vec<wp::EquipmentEntry> = (0..6)
                .filter(|&i| changed[i])
                .map(|i| wp::EquipmentEntry { slot: WIRE[i], stack: p.inventory.slots[flats[i]].clone() })
                .collect();
            if slots.is_empty() { None } else { Some(slots) }
        } else {
            None
        };
        let equip_body = equip_slots.as_ref().map(|slots| {
            let mut body = Vec::with_capacity(16 + 16 * slots.len());
            mc_protocol::Encode::encode(
                &wp::SetEquipment { entity: p.eid, slots: slots.clone() },
                &mut body,
            );
            Bytes::from(body)
        });

        // `set_time` every 20 ticks with an EMPTY clock map
        // (`MinecraftServer.forceGameTimeSynchronization`, `MinecraftServer
        // ): the resend exists to keep `gameTime` fresh so the client
        // can interpolate; a clock entry only travels when its state CHANGED
        // (`ServerClockManager.modifyClock`), so listing the day
        // clock here was extra traffic vanilla never sends (packet_diff
        // `daycycle`, "we list only clock 0 where vanilla lists []").
        if self.0.core.tick_count - p.last_sent_tick >= 20 {
            p.last_sent_tick = self.0.core.tick_count;
            send_set_time(&p.conn, world_age_wire, Vec::new());
        }
        // `isChunkTracked` just flipped true for the chunks we wrote this
        // tick (`PlayerChunkSender.sendNextChunks` removes them from pending,
        // PlayerChunkSender). Vanilla re-pairs on the next
        // `ChunkMap.move` (ServerGamePacketListenerImpl); we mark
        // the viewer dirty so `entity_sync_tick` (this same tick, after
        // PLAYER_TICK) sends `add_entity` now that the chunk is tracked.
        if chunks_sent > 0 {
            self.0.players.tracker.mark_viewer_dirty(id);
        }

        // Frame once, fan out as framed bytes: the old path re-framed the same
        // body per viewer (N framings + N copies for N viewers) and built a
        // `viewers` Vec per dirty player per tick. The framed bytes are
        // identical per viewer (shared play threshold) — one framing total.
        let threshold = self.play_threshold();
        let meta_frame = meta_body.as_ref().map(|b| crate::net::frame_one(wp::SetEntityData::ID, b, threshold));
        let equip_frame = equip_body.as_ref().map(|b| crate::net::frame_one(wp::SetEquipment::ID, b, threshold));
        if let Some(f) = &meta_frame {
            // Vanilla `ServerEntity.sendChanges` sends the entity's own
            // metadata diff to the entity itself too (`sendToTrackingAndSelf`,
            // ServerEntity); without this the client never sees
            // its own ON_FIRE shared flag (lava_sets_on_fire), absorption, or
            // air-supply updates.
            if let Some(p2) = self.0.players.players.get(&id) {
                p2.conn.send_frame(f);
            }
        }
        // Vanilla NEVER sends a player its own equipment: `handleEquipmentChanges`
        // pushes `ClientboundSetEquipmentPacket` only to `sendToTrackingPlayers`
        // (LivingEntity), while metadata/attributes go to
        // `sendToTrackingPlayersAndSelf` (ServerEntity). The
        // client owns its inventory slots via container packets; an equipment
        // packet addressed at itself overwrites them (helmet vanishes when the
        // held item changes). Fan out to viewers only.
        if meta_frame.is_some() || equip_frame.is_some() {
            let antiesp_on = self.0.services.anticheat.engine.config.enabled
                && self.0.services.anticheat.engine.config.antiesp.enabled;
            // Dual-frame Anti-ESP redaction: at most ONE extra frame encoding per dirty player
            // (never O(viewers)), preventing live health/absorption/offhand/enchant leaks to
            // enemy viewers while keeping full fidelity for self, teammates, and spectators.
            let redacted_meta_frame = if antiesp_on && self.0.services.anticheat.engine.config.antiesp.redact_enemy_health {
                meta_items.as_ref().and_then(|items| {
                    let touches_health = items.iter().any(|i| {
                        i.index == crate::player::meta::HEALTH
                            || i.index == crate::player::meta::ABSORPTION
                    });
                    if !touches_health {
                        return meta_frame.clone();
                    }
                    let mut redacted = items.clone();
                    crate::anticheat_bridge::redact_player_metadata(
                        &mut redacted,
                        beichen_anticheat::VisibilityDecision::Visible {
                            redact_equipment: false,
                            redact_health: true,
                        },
                    );
                    let mut body = Vec::with_capacity(32);
                    VarInt(id).encode(&mut body);
                    mc_protocol::metadata::encode_packed(&redacted, &mut body);
                    Some(crate::net::frame_one(wp::SetEntityData::ID, &body, threshold))
                })
            } else {
                meta_frame.clone()
            };
            let redacted_equip_frame = if antiesp_on && self.0.services.anticheat.engine.config.antiesp.redact_enemy_equipment {
                equip_slots.as_ref().and_then(|slots| {
                    let mut redacted = slots.clone();
                    crate::anticheat_bridge::redact_equipment_entries(
                        &mut redacted,
                        beichen_anticheat::VisibilityDecision::Visible {
                            redact_equipment: true,
                            redact_health: false,
                        },
                    );
                    if redacted.is_empty() {
                        return None;
                    }
                    let mut body = Vec::with_capacity(16 + 16 * redacted.len());
                    mc_protocol::Encode::encode(
                        &wp::SetEquipment { entity: id, slots: redacted },
                        &mut body,
                    );
                    Some(crate::net::frame_one(wp::SetEquipment::ID, &body, threshold))
                })
            } else {
                equip_frame.clone()
            };

            let seen: Vec<i32> = self
                .players.tracker
                .tracked
                .get(&id)
                .map(|t| t.seen_by.iter().copied().filter(|&cid| cid != id).collect())
                .unwrap_or_default();
            for cid in seen {
                let (red_h, red_e) = if antiesp_on {
                    crate::anticheat_bridge::viewer_gets_redacted(self, cid, id)
                } else {
                    (false, false)
                };
                if let Some(o) = self.0.players.players.get(&cid) {
                    if let Some(f) = if red_h { &redacted_meta_frame } else { &meta_frame } {
                        o.conn.send_frame(f);
                    }
                    if let Some(f) = if red_e { &redacted_equip_frame } else { &equip_frame } {
                        o.conn.send_frame(f);
                    }
                }
            }
        }
        // `ServerPlayer.tick` (`ServerPlayer`):
        // every tick reconciles the active menu, including cursor-only and
        // direct slot mutations that do not mark Inventory.dirty.
        crate::gameplay::inventory::broadcast_current_menu(self, id);
        // `ServerPlayer.tick`'s `updatePlayerAttributes` (`ServerPlayer`):
        // the attributes the tick reads through `getAttribute` exist on every player
        // that has ticked — this is what a pairing packet reports for a fresh player.
        crate::gameplay::health::tick_player_attributes(self, id);
    }

    /// Flush player metadata dirtied during `HealthTick` (`complete_use` →
    /// `stop_using_item` clearing `DATA_LIVING_ENTITY_FLAGS`, golden-apple
    /// `ABSORPTION`, health/air updates) in the **same tick** as `EntityEvent(9)`
    /// (`USE_ITEM_COMPLETE`). Deferring `SetEntityData(LIVING_FLAGS = 0)` to the
    /// next tick's `PlayersTick` cancels continuous right-click re-eating on
    /// clients with `RTT >= 50 ms`.
    fn flush_post_health_player_metadata(&mut self) {
        use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
        use mc_protocol::packets::play_clientbound_world as wp;
        use mc_protocol::{Encode as _, VarInt};

        let dirty_ids: Vec<i32> = self
            .0
            .players
            .players
            .iter()
            .filter_map(|(&id, p)| (p.meta_dirty || !p.meta_queue.is_empty()).then_some(id))
            .collect();
        if dirty_ids.is_empty() {
            return;
        }

        let threshold = self.play_threshold();
        let antiesp_on = self.0.services.anticheat.engine.config.enabled
            && self.0.services.anticheat.engine.config.antiesp.enabled;
        let redact_health_cfg =
            antiesp_on && self.0.services.anticheat.engine.config.antiesp.redact_enemy_health;

        for id in dirty_ids {
            let meta_items = {
                let Some(p) = self.0.players.players.get_mut(&id) else {
                    continue;
                };
                let shadow = p.meta_shadow;
                let flags = p.shared_flag_bits as i8;
                let mut items: Vec<EntityDataItem> = Vec::new();
                if !shadow.sent || shadow.flags != flags {
                    items.push(EntityDataItem::new(
                        crate::player::meta::SHARED_FLAGS,
                        EntityDataValue::Byte(flags),
                    ));
                }
                if !shadow.sent || shadow.pose != p.pose {
                    items.push(EntityDataItem::new(
                        crate::player::meta::POSE,
                        EntityDataValue::Pose(p.pose),
                    ));
                }
                if !shadow.sent || shadow.health != p.health {
                    items.push(EntityDataItem::new(
                        crate::player::meta::HEALTH,
                        EntityDataValue::Float(p.health),
                    ));
                }
                if !shadow.sent || shadow.absorption != p.absorption {
                    items.push(EntityDataItem::new(
                        crate::player::meta::ABSORPTION,
                        EntityDataValue::Float(p.absorption),
                    ));
                }
                if !shadow.sent || shadow.air != p.air_supply {
                    items.push(EntityDataItem::new(
                        crate::player::meta::AIR_SUPPLY,
                        EntityDataValue::Int(p.air_supply),
                    ));
                }
                if shadow.living_flags != p.living_flags {
                    items.push(EntityDataItem::new(
                        crate::player::meta::LIVING_FLAGS,
                        EntityDataValue::Byte(p.living_flags),
                    ));
                }
                items.extend(std::mem::take(&mut p.meta_queue));
                p.meta_dirty = false;
                if items.is_empty() {
                    None
                } else {
                    p.meta_shadow = crate::player::MetaShadow {
                        flags,
                        living_flags: p.living_flags,
                        pose: p.pose,
                        health: p.health,
                        absorption: p.absorption,
                        air: p.air_supply,
                        sent: true,
                    };
                    Some(items)
                }
            };

            let Some(items) = meta_items else {
                continue;
            };
            let mut body = Vec::with_capacity(32);
            VarInt(id).encode(&mut body);
            mc_protocol::metadata::encode_packed(&items, &mut body);
            let meta_frame = crate::net::frame_one(wp::SetEntityData::ID, &body, threshold);

            if let Some(p2) = self.0.players.players.get(&id) {
                p2.conn.send_frame(&meta_frame);
            }

            let redacted_meta_frame = if redact_health_cfg {
                let touches_health = items.iter().any(|i| {
                    i.index == crate::player::meta::HEALTH
                        || i.index == crate::player::meta::ABSORPTION
                });
                if touches_health {
                    let mut redacted = items;
                    crate::anticheat_bridge::redact_player_metadata(
                        &mut redacted,
                        beichen_anticheat::VisibilityDecision::Visible {
                            redact_equipment: false,
                            redact_health: true,
                        },
                    );
                    let mut rbody = Vec::with_capacity(32);
                    VarInt(id).encode(&mut rbody);
                    mc_protocol::metadata::encode_packed(&redacted, &mut rbody);
                    Some(crate::net::frame_one(wp::SetEntityData::ID, &rbody, threshold))
                } else {
                    Some(meta_frame.clone())
                }
            } else {
                Some(meta_frame.clone())
            };

            let seen: Vec<i32> = self
                .players
                .tracker
                .tracked
                .get(&id)
                .map(|t| t.seen_by.iter().copied().filter(|&cid| cid != id).collect())
                .unwrap_or_default();
            for cid in seen {
                let red_h = if antiesp_on {
                    crate::anticheat_bridge::viewer_gets_redacted(self, cid, id).0
                } else {
                    false
                };
                if let Some(o) = self.0.players.players.get(&cid) {
                    if let Some(f) = if red_h {
                        redacted_meta_frame.as_ref()
                    } else {
                        Some(&meta_frame)
                    } {
                        o.conn.send_frame(f);
                    }
                }
            }
        }
    }

    /// `ServerEntity.sendChanges` for every tracked entity + incremental
    /// viewer updates when an entity crosses a chunk.
    fn entity_sync_tick(&mut self) {
        // `ChunkMap.TrackedEntity.getEffectiveRange`'s passenger term: recompute the rider range of every chain touched
        // since the last pass (a mount, a dismount, a record insert). Event-driven, never a scan.
        let riders = std::mem::take(&mut self.0.players.tracker.riders_dirty);
        for eid in riders {
            // A changed range marks the vehicle for a pairing pass (see `refresh_rider_range`).
            crate::gameplay::passengers::refresh_rider_range(self, eid);
        }
        // 1) Incremental viewer maintenance on chunk crossing — O(P+E) per
        //    moved entity/viewer, never O(P²): a MOVED entity (or join/leave)
        //    is re-evaluated against every VIEWER, and a MOVED viewer against
        //    every entity — vanilla `ChunkMap.updatePlayerStatus` +
        //    `updatePlayers(moved)` re-evaluate only the moved member.
        //    There is NO periodic re-check: `TrackedEntity.updatePlayer`
        //    runs only for movers (`ChunkMap.move`, `ChunkMap`)
        //    — a steady spectator stays tracked-but-invisible under
        //    `broadcastToPlayer`, and a periodic pass produced a non-vanilla
        //    silent unpair (the remove landed between capture windows)
        //    followed by a re-pair `spawn_entity` burst the oracle never sends.
        let dirty = std::mem::take(&mut self.0.players.tracker.dirty);
        let viewer_dirty = std::mem::take(&mut self.0.players.tracker.viewer_dirty);
        // Copy positional viewer dirties into reusable scratch, then clear the
        // set in place. Unlike `mem::take` on the set itself, this keeps both
        // allocations across movement-heavy ticks.
        let mut viewer_pos_dirty = std::mem::take(&mut self.0.players.entity_sync.viewer_pos_scratch);
        viewer_pos_dirty.clear();
        if !self.0.players.tracker.viewer_pos_dirty.is_empty() {
            viewer_pos_dirty.extend(self.0.players.tracker.viewer_pos_dirty.iter().copied());
            self.0.players.tracker.viewer_pos_dirty.clear();
        }
        if !dirty.is_empty() || !viewer_dirty.is_empty() || !viewer_pos_dirty.is_empty() {
            let threshold = self.play_threshold();
            // Entity-moved: re-evaluate the moved entity against viewers. Use the spatial player grid when a
            // batch of entities/players moved (>= 4) to avoid O(dirty * P) full scans.
            if dirty.len() >= 4 {
                self.0.players.entity_sync.build_player_grid(&self.0.players.players);
                for eid in dirty.iter().copied() {
                    self.reeval_entity_viewers_indexed(eid, threshold);
                }
            } else {
                self.0.players.entity_sync.player_grid_built = false;
                for eid in dirty.iter().copied() {
                    self.reeval_entity_viewers(eid, threshold);
                }
            }
            // Viewer-moved: when only a few viewers crossed a chunk boundary on
            // a populous server, query `EntityStore`'s always-maintained 32-block
            // `NearbyEntities` grid directly instead of rebuilding the full
            // `snapshot_tracked` index over all 8,000+ tracked entities every tick.
            if !viewer_dirty.is_empty() {
                if viewer_dirty.len() <= 16 && self.0.players.tracker.tracked.len() >= 256 {
                    for cid in viewer_dirty.iter().copied() {
                        self.reeval_viewer_entities_direct(cid, &dirty, threshold);
                    }
                } else {
                    self.snapshot_tracked(&dirty);
                    for cid in viewer_dirty.iter().copied() {
                        self.reeval_viewer_entities_indexed(cid, threshold);
                    }
                }
            }
            // Same-chunk positional moves cannot change chunk visibility, but
            // can cross the exact continuous tracking-distance boundary. Use
            // the direct spatial pass for every such viewer (modest bursts and
            // high-count batches alike): it reads the reverse-seen index plus
            // `NearbyEntities`/player spatial candidates and never pays the
            // O(E) `snapshot_tracked` rebuild reserved for chunk-visibility
            // changes above. The sets are disjoint by construction; the contains
            // guard also covers direct `viewer_dirty` insertion on restore paths.
            for &cid in &viewer_pos_dirty {
                if !viewer_dirty.contains(&cid) {
                    self.reeval_viewer_entities_direct(cid, &dirty, threshold);
                }
            }
        }
        viewer_pos_dirty.clear();
        self.0.players.entity_sync.viewer_pos_scratch = viewer_pos_dirty;

        // 2) sendChanges — but only for due entities. `send_changes` itself
        //    gates on `tick_count % update_interval == 0`, so passing every
        //    entity every tick mostly spun the borrow dance + snapshot reads
        //    for entities that send nothing; pre-gate here (players:
        //    interval 2, items/orbs: 20, default: 3) and skip the rest
        //    unless their metadata queue is non-empty, advancing `stepped`
        //    inline when `!sync_position` (EE2: fixes `tr.stepped.is_some()`
        //    defeating `update_interval` on every living entity & player!).
        let threshold = self.play_threshold();
        if let Some(pool) = self.0.services.tier2.pool_arc()
            && self.0.players.tracker.tracked.len() >= 512
        {
            self.entity_sync_send_changes_parallel(threshold, &pool);
        } else {
            let mut eids = std::mem::take(&mut self.0.players.entity_sync.eids_scratch);
            eids.clear();
            eids.extend(self.0.players.tracker.tracked.keys().copied());
            // Store mobs whose `attributesToSync` is non-empty: `ServerEntity.sendChanges` ends
            // in `sendDirtyEntityData` (`ServerEntity`), so their attribute pack
            // leaves in this pass. Collected here (the tracker record borrows `self.tracker`
            // for the whole iteration) and flushed right after it.
            let mut mob_attr_dirty = std::mem::take(&mut self.0.players.entity_sync.attr_dirty_scratch);
            mob_attr_dirty.clear();
            for &eid in &eids {
                // One tracked lookup per entity, held for the whole pass. The record
                // borrows `self.tracker` only, so `players` and `levels` stay reachable.
                let Some(tr) = self.0.players.tracker.tracked.get_mut(&eid) else { continue };
                let lvl = tr.level;
                let (is_player, sync_velocity, pos, y_rot, x_rot, y_head, on_ground, delta, dirty_meta, is_passenger) =
                    if let Some(p) = self.0.players.players.get(&eid) {
                        let sync_velocity = p.velocity_sync;
                        let due = tr.update_due() || tr.needs_sync || tr.sync_position || sync_velocity;
                        if !due {
                            if let Some(st) = tr.stepped.as_mut() {
                                let mut sp = false;
                                st.update_tracking(Vec3::ZERO, &mut sp);
                            }
                            tr.tick_count += 1;
                            continue;
                        }
                        (true, sync_velocity, p.pos, p.y_rot, p.x_rot, p.y_rot, p.on_ground, p.delta, None, p.vehicle.is_some())
                    } else {
                        let store = &mut self.0.worlds.levels[lvl.0 as usize].entities;
                        let Some(e) = store.get_mut(eid) else {
                            let due = tr.update_due() || tr.needs_sync || tr.sync_position;
                            if !due {
                                if let Some(st) = tr.stepped.as_mut() {
                                    let mut sp = false;
                                    st.update_tracking(Vec3::ZERO, &mut sp);
                                }
                                tr.tick_count += 1;
                            }
                            continue;
                        };
                        let has_meta = e.has_pending_meta();
                        let sync_velocity = matches!(&e.data, EntData::Mob(m) if m.ai.state.hurt_marked);
                        let due = tr.update_due() || tr.needs_sync || tr.sync_position || sync_velocity;
                        if !due && !has_meta {
                            if let Some(st) = tr.stepped.as_mut() {
                                let mut sp = false;
                                st.update_tracking(Vec3::ZERO, &mut sp);
                            }
                            tr.tick_count += 1;
                            continue;
                        }
                        debug_assert_eq!(
                            mc_data::registry::protocol_id("minecraft:entity_type", e.kind.type_name()),
                            Some(tr.entity_type), "entity type changed without retrack_type",
                        );
                        let y_head = crate::entity::head_yaw_of(&e.data);
                        let power = e.hurting_projectile_power();
                        let snap = (e.feet_pos(), e.y_rot, e.x_rot, y_head, e.on_ground, e.vel, e.vehicle.is_some());
                        let fly = matches!(&e.data, EntData::Mob(m) if m.living.fall_flying);
                        if sync_velocity {
                            if let EntData::Mob(m) = &mut e.data {
                                m.ai.state.hurt_marked = false;
                            }
                        }
                        if matches!(&e.data, EntData::Mob(m) if m.living.attributes.has_pending_sync()) {
                            mob_attr_dirty.push(eid);
                        }
                        let meta = e.drain_meta_opt();
                        tr.acceleration_power = power;
                        tr.fall_flying = fly;
                        (false, sync_velocity, snap.0, snap.1, snap.2, snap.3, snap.4, snap.5, meta, snap.6)
                    };
                let self_conn: Option<i32> = None;
                let mut emit = |viewers: &beichen_player::entity::SmallSeenBy, id: i32, body: Bytes| {
                    // No viewer (entity outside every player's tracking range): the packet
                    // goes nowhere, so skip the framing copy/deflate. `send_changes` still
                    // advanced the entity's sent-state before calling this, like vanilla's
                    // `ServerEntity.sendChanges` with an empty `seenBy`.
                    if viewers.is_empty() {
                        return;
                    }
                    // Frame once per packet: identical bytes for every viewer.
                    let frame = crate::net::frame_one(id, &body, threshold);
                    for &cid in viewers {
                        if let Some(o) = self.0.players.players.get(&cid) {
                            o.conn.send_frame(&frame);
                        }
                    }
                };
                tr.min_viewer_dist_sq = if !tr.is_player && !tr.seen_by.is_empty() && tr.update_due() {
                    let mut min_sq = f64::INFINITY;
                    for &cid in &tr.seen_by {
                        if let Some(o) = self.0.players.players.get(&cid) {
                            let dx = pos.x - o.pos.x;
                            let dz = pos.z - o.pos.z;
                            let dsq = dx * dx + dz * dz;
                            if dsq < min_sq {
                                min_sq = dsq;
                            }
                        }
                    }
                    if min_sq.is_finite() { min_sq } else { 0.0 }
                } else {
                    0.0
                };
                tr.sync_velocity = sync_velocity;
                send_changes_if_viewed(tr, pos, y_rot, x_rot, y_head, on_ground, delta, self_conn, dirty_meta, is_passenger, &mut emit);
                if sync_velocity && is_player {
                    // A player's tail also reaches its own client (`sendToTrackingPlayersAndSelf`, `ServerEntity`).
                    // The self copy goes out after this entity's pass, where vanilla's tail sits in the loop.
                    if let Some(p) = self.0.players.players.get_mut(&eid) {
                        p.velocity_sync = false;
                        let mut body = Vec::with_capacity(16);
                        wp::SetEntityMotion { id: eid, movement: delta }.encode(&mut body);
                        p.conn.send_frame(&crate::net::frame_one(wp::SetEntityMotion::ID, &body, threshold));
                    }
                    crate::anticheat_bridge::on_player_velocity(self, eid, delta);
                }
            }
            self.0.players.entity_sync.eids_scratch = eids;
            for &eid in &mob_attr_dirty {
                crate::gameplay::health::sync_mob_attributes(self, eid);
            }
            mob_attr_dirty.clear();
            self.0.players.entity_sync.attr_dirty_scratch = mob_attr_dirty;
        }

        // 3) Native LOS + acoustic Anti-ESP player visibility refresh (spatial-grid + 4-tick
        //    staggered amortization, zero work when off).
        if self.0.services.anticheat.engine.config.enabled
            && self.0.services.anticheat.engine.config.antiesp.enabled
            && self.0.players.players.len() >= 2
        {
            self.refresh_antiesp_player_visibility(threshold);
        }
    }

    /// Tier 2 parallel `ServerEntity.sendChanges` diffing + wire packet framing
    /// across `self.0.players.tracker.tracked` (`>= 512` tracked entities).
    ///
    /// Reuses persistent `WorkerScratch::frame_encode_buf` per worker split via
    /// `WorkerScratchPool::checkout` plus thread-local reusable worker sinks &
    /// `drained_meta` map (zero per-tick sink/map reallocations), then joins
    /// serially onto the tick thread to enqueue framed bytes, clear dirty
    /// velocity flags, notify anticheat velocity hooks, and flush mob attributes.
    fn entity_sync_send_changes_parallel(
        &mut self,
        threshold: Option<usize>,
        pool: &beichen_world::fork_join::ForkJoinPool,
    ) {
        struct SyncEntityOut {
            eid: i32,
            frames: Vec<Bytes>,
            sync_velocity: Option<(beichen_world::LevelId, bool, Vec3)>,
            attr_dirty: bool,
        }
        thread_local! {
            static DRAINED_META_SCRATCH: std::cell::RefCell<
                FxHashMap<i32, Vec<mc_protocol::metadata::EntityDataItem>>,
            > = std::cell::RefCell::new(FxHashMap::default());
            static HURT_MARKED_SCRATCH: std::cell::RefCell<FxHashSet<i32>> =
                std::cell::RefCell::new(FxHashSet::default());
            static WORKER_SINKS_SCRATCH: std::cell::RefCell<Vec<std::sync::Mutex<Vec<SyncEntityOut>>>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }

        // Pre-drain pending metadata AND record `hurt_marked` mobs in the same
        // contiguous entity scan so parallel workers can skip `entities.get(eid)`
        // completely for the ~2/3 of mobs whose `update_interval` is not due.
        let mut drained_meta = DRAINED_META_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
        drained_meta.clear();
        let mut hurt_marked = HURT_MARKED_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
        hurt_marked.clear();
        for lvl in &mut self.0.worlds.levels {
            if lvl.entities.is_empty() {
                continue;
            }
            let (entries, _, _) = lvl.entities.entries_and_grid_mut();
            for e in entries {
                if e.has_pending_meta()
                    && self.0.players.tracker.tracked.contains_key(&e.eid)
                    && let Some(meta) = e.drain_meta_opt()
                {
                    drained_meta.insert(e.eid, meta);
                }
                if matches!(&e.data, EntData::Mob(m) if m.ai.state.hurt_marked) {
                    hurt_marked.insert(e.eid);
                }
            }
        }

        let scratch_pool = self.0.services.tier2.scratch_arc();
        let n_threads = pool.num_threads();
        let mut worker_sinks = WORKER_SINKS_SCRATCH.with(|c| std::mem::take(&mut *c.borrow_mut()));
        if worker_sinks.len() < n_threads {
            worker_sinks.resize_with(n_threads, || std::sync::Mutex::new(Vec::new()));
        }
        for s in &mut worker_sinks {
            s.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        }
        {
            let tracker = &mut self.0.players.tracker.tracked;
            let players = &self.0.players.players;
            let levels = &self.0.worlds.levels;
            let meta_map = &drained_meta;
            let hurt_set = &hurt_marked;
            let mut tracked_refs: Vec<&mut crate::entity::TrackedEntity> =
                Vec::with_capacity(tracker.len());
            tracked_refs.extend(tracker.values_mut());

            struct WorkerSyncState<'a> {
                wid: usize,
                scratch: beichen_state::tier2::ScratchGuard,
                local: Vec<SyncEntityOut>,
                sinks: &'a [std::sync::Mutex<Vec<SyncEntityOut>>],
            }
            impl Drop for WorkerSyncState<'_> {
                fn drop(&mut self) {
                    if !self.local.is_empty() {
                        let mut slot = self.sinks[self.wid]
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if slot.is_empty() {
                            *slot = std::mem::take(&mut self.local);
                        } else {
                            slot.append(&mut self.local);
                        }
                    }
                }
            }

            pool.for_each_chunk_mut_with_init(
                &mut tracked_refs,
                64,
                |wid| WorkerSyncState {
                    wid,
                    scratch: scratch_pool.checkout(),
                    local: Vec::new(),
                    sinks: &worker_sinks,
                },
                |state, _ci, chunk| {
                    let scratch = &mut state.scratch;
                    for tr in chunk.iter_mut() {
                        let tr: &mut crate::entity::TrackedEntity = *tr;
                        let eid = tr.eid;
                        let lvl = tr.level;
                        let (
                            is_player,
                            sync_velocity,
                            pos,
                            y_rot,
                            x_rot,
                            y_head,
                            on_ground,
                            delta,
                            dirty_meta,
                            is_passenger,
                            attr_dirty,
                        ) = if tr.is_player {
                            let Some(p) = players.get(&eid) else {
                                let due = tr.update_due()
                                    || tr.needs_sync
                                    || tr.sync_position;
                                if !due {
                                    if let Some(st) = tr.stepped.as_mut() {
                                        let mut sp = false;
                                        st.update_tracking(Vec3::ZERO, &mut sp);
                                    }
                                    tr.tick_count += 1;
                                }
                                continue;
                            };
                            let sync_velocity = p.velocity_sync;
                            let due = tr.update_due()
                                || tr.needs_sync
                                || tr.sync_position
                                || sync_velocity;
                            if !due {
                                if let Some(st) = tr.stepped.as_mut() {
                                    let mut sp = false;
                                    st.update_tracking(Vec3::ZERO, &mut sp);
                                }
                                tr.tick_count += 1;
                                continue;
                            }
                            (
                                true,
                                sync_velocity,
                                p.pos,
                                p.y_rot,
                                p.x_rot,
                                p.y_rot,
                                p.on_ground,
                                p.delta,
                                None,
                                p.vehicle.is_some(),
                                false,
                            )
                        } else {
                            // Fast pre-gate BEFORE probing `EntityStore`: ~2/3 of mobs
                            // have `update_interval = 3` and need neither position sync
                            // nor metadata/velocity sync this tick.
                            let has_meta = !meta_map.is_empty() && meta_map.contains_key(&eid);
                            let sync_velocity = !hurt_set.is_empty() && hurt_set.contains(&eid);
                            let due = tr.update_due()
                                || tr.needs_sync
                                || tr.sync_position
                                || sync_velocity;
                            if !due && !has_meta {
                                if let Some(st) = tr.stepped.as_mut() {
                                    let mut sp = false;
                                    st.update_tracking(Vec3::ZERO, &mut sp);
                                }
                                tr.tick_count += 1;
                                continue;
                            }
                            let Some(e) = levels[lvl.0 as usize].entities.get(eid) else {
                                continue;
                            };
                            debug_assert_eq!(
                                mc_data::registry::protocol_id(
                                    "minecraft:entity_type",
                                    e.kind.type_name()
                                ),
                                Some(tr.entity_type),
                                "entity type changed without retrack_type",
                            );
                            let y_head = crate::entity::head_yaw_of(&e.data);
                            let power = e.hurting_projectile_power();
                            let fly = matches!(&e.data, EntData::Mob(m) if m.living.fall_flying);
                            let attr = matches!(
                                &e.data,
                                EntData::Mob(m) if m.living.attributes.has_pending_sync()
                            );
                            let meta = if has_meta { meta_map.get(&eid).cloned() } else { None };
                            tr.acceleration_power = power;
                            tr.fall_flying = fly;
                            (
                                false,
                                sync_velocity,
                                e.feet_pos(),
                                e.y_rot,
                                e.x_rot,
                                y_head,
                                e.on_ground,
                                e.vel,
                                meta,
                                e.vehicle.is_some(),
                                attr,
                            )
                        };

                        let mut frames: Vec<Bytes> = Vec::new();
                        let mut emit = |viewers: &beichen_player::entity::SmallSeenBy, id: i32, body: Bytes| {
                            if viewers.is_empty() {
                                return;
                            }
                            frames.push(scratch.encode_frame_bytes(id, &body, threshold));
                        };
                        tr.min_viewer_dist_sq = if !tr.is_player && !tr.seen_by.is_empty() && tr.update_due() {
                            let mut min_sq = f64::INFINITY;
                            for &cid in &tr.seen_by {
                                if let Some(o) = players.get(&cid) {
                                    let dx = pos.x - o.pos.x;
                                    let dz = pos.z - o.pos.z;
                                    let dsq = dx * dx + dz * dz;
                                    if dsq < min_sq {
                                        min_sq = dsq;
                                    }
                                }
                            }
                            if min_sq.is_finite() { min_sq } else { 0.0 }
                        } else {
                            0.0
                        };
                        tr.sync_velocity = sync_velocity;
                        send_changes_if_viewed(
                            tr,
                            pos,
                            y_rot,
                            x_rot,
                            y_head,
                            on_ground,
                            delta,
                            None,
                            dirty_meta,
                            is_passenger,
                            &mut emit,
                        );
                        if frames.is_empty() && !sync_velocity && !attr_dirty {
                            continue;
                        }
                        state.local.push(SyncEntityOut {
                            eid,
                            frames,
                            sync_velocity: sync_velocity.then_some((lvl, is_player, delta)),
                            attr_dirty,
                        });
                    }
                },
            );
        }

        let mut mob_attr_dirty = std::mem::take(&mut self.0.players.entity_sync.attr_dirty_scratch);
        mob_attr_dirty.clear();
        for sink in &mut worker_sinks {
            let entries = sink.get_mut().unwrap_or_else(|e| e.into_inner());
            for out in entries.drain(..) {
                if !out.frames.is_empty()
                    && let Some(tr) = self.0.players.tracker.tracked.get(&out.eid)
                {
                    for frame in &out.frames {
                        for &cid in &tr.seen_by {
                            if let Some(o) = self.0.players.players.get(&cid) {
                                o.conn.send_frame(frame);
                            }
                        }
                    }
                }
                if let Some((lvl, is_player, delta)) = out.sync_velocity {
                    if is_player {
                        if let Some(p) = self.0.players.players.get_mut(&out.eid) {
                            p.velocity_sync = false;
                            let mut body = Vec::with_capacity(16);
                            wp::SetEntityMotion { id: out.eid, movement: delta }.encode(&mut body);
                            p.conn.send_frame(&crate::net::frame_one(
                                wp::SetEntityMotion::ID,
                                &body,
                                threshold,
                            ));
                        }
                        crate::anticheat_bridge::on_player_velocity(self, out.eid, delta);
                    } else if let Some(EntData::Mob(m)) =
                        self.0.worlds.levels[lvl.0 as usize].entities.get_mut(out.eid).map(|e| &mut e.data)
                    {
                        m.ai.state.hurt_marked = false;
                    }
                }
                if out.attr_dirty {
                    mob_attr_dirty.push(out.eid);
                }
            }
        }
        drained_meta.clear();
        DRAINED_META_SCRATCH.with(|c| *c.borrow_mut() = drained_meta);
        HURT_MARKED_SCRATCH.with(|c| *c.borrow_mut() = hurt_marked);
        WORKER_SINKS_SCRATCH.with(|c| *c.borrow_mut() = worker_sinks);
        for &eid in &mob_attr_dirty {
            crate::gameplay::health::sync_mob_attributes(self, eid);
        }
        mob_attr_dirty.clear();
        self.0.players.entity_sync.attr_dirty_scratch = mob_attr_dirty;
    }

    /// Re-evaluate native LOS + acoustic Anti-ESP visibility using `entity_sync.player_grid`
    /// and 4-tick bucket staggering (`O(nearby pairs / 4)` instead of `O(players^2)`).
    fn refresh_antiesp_player_visibility(&mut self, threshold: Option<usize>) {
        if !self.0.players.entity_sync.player_grid_built {
            self.0.players.entity_sync.build_player_grid(&self.0.players.players);
        }
        let bucket = self.0.core.tick_count & 3;
        let max_vis = self.0.services.anticheat.engine.config.antiesp.max_visibility_range;
        let targets: Vec<i32> = self
            .players.players
            .keys()
            .copied()
            .filter(|&eid| ((eid as u64) & 3) == bucket)
            .collect();
        let mut candidates: Vec<i32> = Vec::with_capacity(16);

        for target_eid in targets {
            let Some((target_level, target_range)) = self
                .players.tracker
                .tracked
                .get(&target_eid)
                .map(|t| (t.level, t.effective_range()))
            else {
                continue;
            };
            let Some((target_pos, target_chunk)) = self
                .players.players
                .get(&target_eid)
                .map(|p| (p.pos, p.chunk_pos()))
            else {
                continue;
            };

            candidates.clear();
            let radius = target_range.min(max_vis);
            if let Some((min_x, max_x, min_z, max_z)) = crate::entity_sync::cell_range(target_pos, radius) {
                for cx in min_x..=max_x {
                    for cz in min_z..=max_z {
                        for &snap_idx in self.0.players.entity_sync.player_grid.cell(target_level, cx, cz) {
                            let viewer_eid = self.0.players.entity_sync.player_snaps[snap_idx as usize].cid;
                            if viewer_eid != target_eid {
                                candidates.push(viewer_eid);
                            }
                        }
                    }
                }
            }
            // Include currently-paired viewers so targets that moved beyond `radius` still unpair.
            if let Some(tr) = self.0.players.tracker.tracked.get(&target_eid) {
                for &viewer_eid in &tr.seen_by {
                    if viewer_eid != target_eid {
                        candidates.push(viewer_eid);
                    }
                }
            }
            candidates.sort_unstable();
            candidates.dedup();

            for &viewer_eid in &candidates {
                let Some(vp) = self.0.players.players.get(&viewer_eid) else {
                    continue;
                };
                if vp.level != target_level || vp.hides_entity(target_eid) {
                    continue;
                }
                let dx = vp.pos.x - target_pos.x;
                let dz = vp.pos.z - target_pos.z;
                let in_range = (dx * dx + dz * dz) <= target_range * target_range
                    && vp.is_chunk_tracked(target_chunk);
                let currently_seen = self
                    .players.tracker
                    .tracked
                    .get(&target_eid)
                    .is_some_and(|t| t.seen_by.contains(&viewer_eid));
                if !in_range && !currently_seen {
                    continue;
                }
                let vis = crate::anticheat_bridge::check_player_visibility(self, viewer_eid, target_eid);
                let visible = !matches!(vis, beichen_anticheat::VisibilityDecision::Hidden);
                if visible && in_range && !currently_seen {
                    let (body, meta) = self.add_pairing_packets_with_vis(target_eid, vis);
                    let extras = self.pairing_extras_with_vis(target_eid, Some(viewer_eid), vis);
                    if let Some(tr) = self.0.players.tracker.tracked.get_mut(&target_eid)
                        && tr.seen_by.insert(viewer_eid)
                    {
                        self.0.players.entity_sync.record_pair(viewer_eid, target_eid);
                    }
                    if let Some(vp) = self.0.players.players.get(&viewer_eid) {
                        crate::entity::send_pairing_bundle(&vp.conn, body, meta, &extras);
                    }
                } else if !visible && currently_seen {
                    if let Some(tr) = self.0.players.tracker.tracked.get_mut(&target_eid)
                        && tr.seen_by.remove(&viewer_eid)
                    {
                        self.0.players.entity_sync.record_unpair(viewer_eid, target_eid);
                    }
                    if let Some(vp) = self.0.players.players.get(&viewer_eid) {
                        let frame = crate::net::frame_fill(
                            wp::RemoveEntities::ID,
                            |b| wp::RemoveEntities { entity_ids: vec![target_eid] }.encode(b),
                            threshold,
                        );
                        vp.conn.send_frame(&frame);
                    }
                }
            }
        }
    }

    /// Re-evaluate one entity's viewers (`ChunkMap.updatePlayerStatus`): the
    /// moved entity against every current player. The transitions are computed
    /// first, then applied in player order, so the packets match the per-pair
    /// loop they replace.
    pub(crate) fn reeval_entity_viewers(&mut self, eid: i32, threshold: Option<usize>) {
        let (is_player, level, range) = self
            .players.tracker
            .tracked
            .get(&eid)
            .map_or_else(
                || (self.0.players.players.contains_key(&eid), beichen_world::LevelId::OVERWORLD, 160.0),
                |t| (t.is_player, t.level, t.effective_range()),
            );
        let e = Self::snap_entity(&self.0.players.players, &self.0.worlds.levels, eid, is_player, level, range);
        if !e.present {
            return;
        }
        let mut changes = std::mem::take(&mut self.0.players.tracker.changes);
        changes.clear();
        {
            // `seen_by` is read through one lookup for the whole pass.
            let seen_by = self.0.players.tracker.tracked.get(&eid).map(|t| &t.seen_by);
            entity_changes(
                &e,
                self.0.players.players
                    .iter()
                    .map(|(&cid, p)| (cid, p, seen_by.is_some_and(|s| s.contains(&cid)))),
                &mut changes,
            );
        }
        self.apply_entity_viewer_changes(eid, threshold, &changes);
        self.0.players.tracker.changes = changes;
    }

    /// Spatial-grid version of [`Self::reeval_entity_viewers`] using the player grid built once per tick.
    fn reeval_entity_viewers_indexed(&mut self, eid: i32, threshold: Option<usize>) {
        let (is_player, level, range) = self
            .players.tracker
            .tracked
            .get(&eid)
            .map_or_else(
                || (self.0.players.players.contains_key(&eid), beichen_world::LevelId::OVERWORLD, 160.0),
                |t| (t.is_player, t.level, t.effective_range()),
            );
        let e = Self::snap_entity(&self.0.players.players, &self.0.worlds.levels, eid, is_player, level, range);
        if !e.present {
            return;
        }
        let mut changes = std::mem::take(&mut self.0.players.tracker.changes);
        changes.clear();
        {
            let seen_by = self.0.players.tracker.tracked.get(&eid).map(|t| &t.seen_by);
            crate::entity_sync::entity_changes_indexed(&e, seen_by, &self.0.players.players, &self.0.players.entity_sync, &mut changes);
        }
        self.apply_entity_viewer_changes(eid, threshold, &changes);
        self.0.players.tracker.changes = changes;
    }

    fn apply_entity_viewer_changes(&mut self, eid: i32, threshold: Option<usize>, changes: &[crate::entity::Change]) {
        if changes.is_empty() {
            return;
        }
        let is_player_subject = self.0.players.players.contains_key(&eid);
        // EE3: deduplicate unredacted pairing bundles and `RemoveEntities` frames across
        // all viewers entering/leaving range of `eid` in the same tick.
        let mut plain_bundle: Option<(Bytes, Option<Bytes>, Vec<(i32, Bytes)>)> = None;
        let mut remove_frame: Option<Bytes> = None;
        for ch in changes {
            if !self.0.players.players.contains_key(&ch.id) {
                continue;
            }
            if ch.add {
                let vis = if is_player_subject {
                    crate::anticheat_bridge::check_player_visibility(self, ch.id, eid)
                } else {
                    beichen_anticheat::VisibilityDecision::Visible {
                        redact_equipment: false,
                        redact_health: false,
                    }
                };
                if matches!(vis, beichen_anticheat::VisibilityDecision::Hidden) {
                    continue;
                }
                let can_reuse = ch.id != eid
                    && matches!(
                        vis,
                        beichen_anticheat::VisibilityDecision::Visible {
                            redact_equipment: false,
                            redact_health: false,
                        }
                    );
                if let Some(tr) = self.0.players.tracker.tracked.get_mut(&eid) {
                    if tr.seen_by.insert(ch.id) {
                        self.0.players.entity_sync.record_pair(ch.id, eid);
                    }
                }
                if can_reuse {
                    if plain_bundle.is_none() {
                        let (body, meta) = self.add_pairing_packets_with_vis(eid, vis);
                        let extras = self.pairing_extras_with_vis(eid, Some(ch.id), vis);
                        plain_bundle = Some((body, meta, extras));
                    }
                    if let (Some(p), Some((body, meta, extras))) =
                        (self.0.players.players.get(&ch.id), plain_bundle.as_ref())
                    {
                        crate::entity::send_pairing_bundle(&p.conn, body.clone(), meta.clone(), extras);
                    }
                } else {
                    let (body, meta) = self.add_pairing_packets_with_vis(eid, vis);
                    let extras = self.pairing_extras_with_vis(eid, Some(ch.id), vis);
                    if let Some(p) = self.0.players.players.get(&ch.id) {
                        crate::entity::send_pairing_bundle(&p.conn, body, meta, &extras);
                    }
                }
            } else {
                if let Some(tr) = self.0.players.tracker.tracked.get_mut(&eid) {
                    if tr.seen_by.remove(&ch.id) {
                        self.0.players.entity_sync.record_unpair(ch.id, eid);
                    }
                }
                if let Some(p) = self.0.players.players.get(&ch.id) {
                    let frame = remove_frame.get_or_insert_with(|| {
                        crate::net::frame_fill(
                            wp::RemoveEntities::ID,
                            |b| wp::RemoveEntities { entity_ids: vec![eid] }.encode(b),
                            threshold,
                        )
                    });
                    p.conn.send_frame(frame);
                }
            }
        }
    }

    /// Copy every tracked entity into `tracker.snaps` and rebuild `entity_sync.entity_grid` + `eid_to_snap` once
    /// per tick for all `viewer_dirty` passes.
    fn snapshot_tracked(&mut self, dirty: &FxHashSet<i32>) {
        let tracker = &mut self.0.players.tracker;
        let sync = &mut self.0.players.entity_sync;
        tracker.snaps.clear();
        sync.eid_to_snap.clear();
        sync.entity_grid.clear();
        sync.max_entity_range = 0.0;
        sync.dirty_bits.clear();
        if tracker.tracked.is_empty() {
            return;
        }
        tracker.snaps.reserve(tracker.tracked.len());
        sync.eid_to_snap.reserve(tracker.tracked.len());
        let has_dirty = !dirty.is_empty();
        if has_dirty {
            sync.dirty_bits.resize(tracker.tracked.len().div_ceil(64), 0);
        }
        for (&eid, tr) in tracker.tracked.iter() {
            let expected = sync.expected_seen_len.get(&eid).copied().unwrap_or(0) as usize;
            if tr.seen_by.len() != expected {
                sync.reconcile_entity_seen(eid, &tr.seen_by);
            }
            let snap = Self::snap_entity(
                &self.0.players.players,
                &self.0.worlds.levels,
                eid,
                tr.is_player,
                tr.level,
                tr.effective_range(),
            );
            let idx = tracker.snaps.len() as u32;
            sync.eid_to_snap.insert(eid, idx);
            if has_dirty && dirty.contains(&eid) {
                sync.dirty_bits[(idx as usize) >> 6] |= 1u64 << (idx & 63);
            }
            if snap.present && snap.range > 0.0 {
                if snap.range > sync.max_entity_range {
                    sync.max_entity_range = snap.range;
                }
                sync.entity_grid.push(idx, snap.level, snap.pos);
            }
            tracker.snaps.push(snap);
        }
        if sync.seen_stamp.len() < tracker.snaps.len() {
            sync.seen_stamp.resize(tracker.snaps.len(), 0);
        }
        if sync.expected_seen_len.len() > tracker.tracked.len() + 64 {
            sync.expected_seen_len.retain(|eid, _| tracker.tracked.contains_key(eid));
        }
        sync.entity_grid.finish();
    }

    /// The snapshot record of tracked entity `eid`. A player reads its own
    /// position, level and flags (`ChunkMap.TrackedEntity` reads `Player` the
    /// same way); any other entity reads its store entry in `level`.
    /// `present` is false when there is no live record.
    fn snap_entity(
        players: &FxHashMap<i32, Player>,
        levels: &[crate::level::Level],
        eid: i32,
        is_player: bool,
        level: beichen_world::LevelId,
        range: f64,
    ) -> EntitySnap {
        if is_player {
            if let Some(p) = players.get(&eid) {
                return EntitySnap {
                    eid,
                    present: true,
                    pos: p.pos,
                    chunk: p.chunk_pos(),
                    level: p.level,
                    range,
                    spectator: p.gamemode == crate::player::GAMEMODE_SPECTATOR,
                    camera_self: p.camera.is_none(),
                };
            }
            return EntitySnap {
                eid,
                present: false,
                camera_self: true,
                pos: Vec3::default(),
                chunk: ChunkPos::default(),
                level,
                range,
                spectator: false,
            };
        }
        match levels[level.0 as usize].entities.get(eid) {
            Some(e) => EntitySnap {
                eid,
                present: true,
                pos: e.pos,
                chunk: ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4),
                level,
                range,
                spectator: false,
                camera_self: true,
            },
            None => EntitySnap {
                eid,
                present: false,
                camera_self: true,
                pos: Vec3::default(),
                chunk: ChunkPos::default(),
                level,
                range,
                spectator: false,
            },
        }
    }

    /// Direct spatial viewer re-evaluation for small `viewer_dirty` bursts
    /// without rebuilding `snapshot_tracked` over all tracked entities.
    fn reeval_viewer_entities_direct(
        &mut self,
        cid: i32,
        dirty: &FxHashSet<i32>,
        threshold: Option<usize>,
    ) {
        let Some((vp, viewer_level, view_blocks, viewer_spectator, has_hidden)) =
            self.0.players.players.get(&cid).map(|p| {
                (
                    p.pos,
                    p.level,
                    (p.view.view_distance * 16) as f64,
                    p.gamemode == crate::player::GAMEMODE_SPECTATOR,
                    !p.hidden_entities.is_empty(),
                )
            })
        else {
            return;
        };
        let mut changes = std::mem::take(&mut self.0.players.tracker.changes);
        changes.clear();

        // Pre-query `EntityStore`'s always-maintained 32-block grid around `vp`
        // (needs `&mut EntityStore` to flush any dirty positions first). The
        // candidate vector is reused across viewers and ticks: positional moves
        // reach this pass on ordinary sub-chunk movement, so a fresh Vec here
        // would be per-player per-tick allocation churn.
        let mut nearby_non_players = std::mem::take(&mut self.0.players.entity_sync.nearby_scratch);
        nearby_non_players.clear();
        if view_blocks > 0.0 {
            let r = view_blocks + 16.0;
            let query_box = mc_data::math::Aabb::new(
                vp.x - r,
                -1.0e6,
                vp.z - r,
                vp.x + r,
                1.0e6,
                vp.z + r,
            );
            self.0.worlds.levels[viewer_level.0 as usize]
                .entities
                .nearby_entity_eids(query_box, &mut nearby_non_players);
        }

        {
            let players = &self.0.players.players;
            let Some(viewer) = players.get(&cid) else {
                self.0.players.tracker.changes = changes;
                nearby_non_players.clear();
                self.0.players.entity_sync.nearby_scratch = nearby_non_players;
                return;
            };
            let levels = &self.0.worlds.levels;
            let tracker = &self.0.players.tracker;
            let sync = &mut self.0.players.entity_sync;
            let mask = crate::entity_sync::ChunkSeenMask::from_player(viewer);
            let has_dirty = !dirty.is_empty();

            // 1) Removals from this viewer's currently-seen set + stale prune.
            sync.prune_scratch.clear();
            if let Some(seeing) = sync.viewer_seeing.get(&cid) {
                for &eid in seeing {
                    let Some(tr) = tracker.tracked.get(&eid) else {
                        sync.prune_scratch.push(eid);
                        continue;
                    };
                    if !tr.seen_by.contains(&cid) {
                        sync.prune_scratch.push(eid);
                        continue;
                    }
                    if has_dirty && dirty.contains(&eid) {
                        continue;
                    }
                    let e = Self::snap_entity(
                        players,
                        levels,
                        eid,
                        tr.is_player,
                        tr.level,
                        tr.effective_range(),
                    );
                    if !e.present || e.eid == cid {
                        sync.prune_scratch.push(eid);
                        continue;
                    }
                    let visible = crate::entity_sync::can_track_masked(
                        viewer_level,
                        vp,
                        view_blocks,
                        viewer_spectator,
                        &mask,
                        viewer,
                        &e,
                    ) && (!has_hidden || !viewer.hides_entity(eid));
                    if !visible {
                        changes.push(crate::entity::Change { id: eid, add: false });
                    }
                }
            }
            if !sync.prune_scratch.is_empty() {
                if let Some(seeing) = sync.viewer_seeing.get_mut(&cid) {
                    for &eid in &sync.prune_scratch {
                        seeing.remove(&eid);
                    }
                }
                sync.prune_scratch.clear();
            }

            // 2) Additions: nearby non-player entities + same-level players.
            if !mask.empty && view_blocks > 0.0 {
                let mut check_add = |eid: i32| {
                    if eid == cid || (has_dirty && dirty.contains(&eid)) {
                        return;
                    }
                    let Some(tr) = tracker.tracked.get(&eid) else {
                        return;
                    };
                    if tr.seen_by.contains(&cid) {
                        return;
                    }
                    let range = tr.effective_range();
                    if range <= 0.0 {
                        return;
                    }
                    let e = Self::snap_entity(players, levels, eid, tr.is_player, tr.level, range);
                    if !e.present || e.level != viewer_level {
                        return;
                    }
                    let dx = vp.x - e.pos.x;
                    let dz = vp.z - e.pos.z;
                    let visible = if e.range < view_blocks { e.range } else { view_blocks };
                    if dx * dx + dz * dz > visible * visible {
                        return;
                    }
                    let bc = e.broadcast();
                    let broadcast_ok = if viewer_spectator {
                        bc.to_spectators
                    } else {
                        bc.to_players
                    };
                    if !broadcast_ok {
                        return;
                    }
                    if mask.contains(e.chunk, viewer) && (!has_hidden || !viewer.hides_entity(eid)) {
                        changes.push(crate::entity::Change { id: eid, add: true });
                    }
                };
                for &eid in &nearby_non_players {
                    check_add(eid);
                }
                // Player subjects are not in `EntityStore`. When the entity
                // batch already built the player grid this tick (the common
                // many-movers case), query only cells overlapping this viewer's
                // tracking box instead of scanning the whole player table per
                // viewer. A small one-off burst keeps the linear scan: it is
                // cheaper than building an O(P) grid for one or two movers.
                if sync.player_grid_built {
                    if let Some((cx0, cx1, cz0, cz1)) = crate::entity_sync::cell_range(vp, view_blocks) {
                        for cx in cx0..=cx1 {
                            for cz in cz0..=cz1 {
                                for &pidx in sync.player_grid.cell(viewer_level, cx, cz) {
                                    check_add(sync.player_snaps[pidx as usize].cid);
                                }
                            }
                        }
                    }
                } else {
                    for (&other_pid, other_p) in players {
                        if other_p.level == viewer_level {
                            check_add(other_pid);
                        }
                    }
                }
            }
        }

        nearby_non_players.clear();
        self.0.players.entity_sync.nearby_scratch = nearby_non_players;
        self.apply_viewer_changes(cid, &changes, threshold);
        self.0.players.tracker.changes = changes;
    }

    /// Re-evaluate one viewer's pairings (`ChunkMap.updatePlayers(moved)`):
    /// uses `entity_sync` (`viewer_seeing` for removals, `entity_grid` for additions, and `ChunkSeenMask`
    /// for chunk visibility) and skips `dirty` entities already evaluated this tick.
    fn reeval_viewer_entities_indexed(&mut self, cid: i32, threshold: Option<usize>) {
        let Some(p) = self.0.players.players.get(&cid) else { return };
        let mut changes = std::mem::take(&mut self.0.players.tracker.changes);
        changes.clear();
        crate::entity_sync::viewer_changes_indexed(
            cid,
            p,
            &self.0.players.tracker.snaps,
            &mut self.0.players.entity_sync,
            &mut changes,
        );
        self.apply_viewer_changes(cid, &changes, threshold);
        self.0.players.tracker.changes = changes;
    }

    fn apply_viewer_changes(
        &mut self,
        cid: i32,
        changes: &[crate::entity::Change],
        threshold: Option<usize>,
    ) {
        let mut removals: Vec<i32> = Vec::new();
        for ch in changes {
            if ch.add {
                let vis = if self.0.players.players.contains_key(&ch.id) {
                    crate::anticheat_bridge::check_player_visibility(self, cid, ch.id)
                } else {
                    beichen_anticheat::VisibilityDecision::Visible {
                        redact_equipment: false,
                        redact_health: false,
                    }
                };
                if matches!(vis, beichen_anticheat::VisibilityDecision::Hidden) {
                    continue;
                }
                let (body, meta) = self.add_pairing_packets_with_vis(ch.id, vis);
                let extras = self.pairing_extras_with_vis(ch.id, Some(cid), vis);
                if let Some(tr) = self.0.players.tracker.tracked.get_mut(&ch.id) {
                    if tr.seen_by.insert(cid) {
                        self.0.players.entity_sync.record_pair(cid, ch.id);
                    }
                }
                if let Some(p) = self.0.players.players.get(&cid) {
                    crate::entity::send_pairing_bundle(&p.conn, body, meta, &extras);
                }
            } else {
                if let Some(tr) = self.0.players.tracker.tracked.get_mut(&ch.id) {
                    if tr.seen_by.remove(&cid) {
                        self.0.players.entity_sync.record_unpair(cid, ch.id);
                    }
                }
                removals.push(ch.id);
            }
        }
        if !removals.is_empty()
            && let Some(p) = self.0.players.players.get(&cid)
        {
            let frame = crate::net::frame_fill(
                wp::RemoveEntities::ID,
                |b| wp::RemoveEntities { entity_ids: removals }.encode(b),
                threshold,
            );
            p.conn.send_frame(&frame);
        }
    }

    /// The subject's `broadcastToPlayer` inputs: the `can_track` inputs that come from its player
    /// record. Non-player entities are broadcast to every viewer.
    fn entity_broadcast(&self, eid: i32) -> Broadcast {
        self.0.players.players.get(&eid).map_or(Broadcast::of(false, true), |p| {
            Broadcast::of(p.gamemode == crate::player::GAMEMODE_SPECTATOR, p.camera.is_none())
        })
    }

    /// `(pos, chunk, level)` of any tracked entity — players read
    /// `Player.level`, store entries carry `level` on the record.
    fn entity_pos(&self, eid: i32) -> Option<(Vec3, ChunkPos, crate::level::LevelId)> {
        if let Some(p) = self.0.players.players.get(&eid) {
            return Some((p.pos, p.chunk_pos(), p.level));
        }
        let lvl = self.entity_level(eid);
        self.level(lvl).entities.get(eid).map(|e| {
            (
                e.pos,
                ChunkPos::new(e.pos.x.floor() as i32 >> 4, e.pos.z.floor() as i32 >> 4),
                lvl,
            )
        })
    }

    /// `(add_entity body, Option<metadata body>)` for pairing.
    fn add_pairing_packets(&self, eid: i32) -> (Bytes, Option<Bytes>) {
        self.add_pairing_packets_with_vis(
            eid,
            beichen_anticheat::VisibilityDecision::Visible {
                redact_equipment: false,
                redact_health: false,
            },
        )
    }

    fn add_pairing_packets_with_vis(
        &self,
        eid: i32,
        vis: beichen_anticheat::VisibilityDecision,
    ) -> (Bytes, Option<Bytes>) {
        if let Some(p) = self.0.players.players.get(&eid) {
            let add = encode_add_entity(
                eid, p.identity.uuid, player_type_id(), p.pos,
                p.y_rot, p.x_rot, p.y_rot, 0, p.delta,
            );
            let mut items = p.full_metadata();
            crate::anticheat_bridge::redact_player_metadata(&mut items, vis);
            let meta = if items.is_empty() {
                None
            } else {
                let mut mbody = Vec::with_capacity(64);
                VarInt(eid).encode(&mut mbody);
                mc_protocol::metadata::encode_packed(&items, &mut mbody);
                Some(Bytes::from(mbody))
            };
            (add, meta)
        } else if let Some(e) = self.level(self.entity_level(eid)).entities.get(eid) {
            // Non-player entity: add packet at the CURRENT position/velocity
            // (the spawn-time body would place late viewers at the spawn
            // point) + full metadata (`ServerEntity.sendPairingData`).
            // `yHeadRot`: only living entities track a head rotation
            // (`LivingEntity.setYHeadRot`); the base `Entity` field stays 0, so
            // arrows/projectiles/items carry 0 on the wire (`Projectile
            // .getAddEntityPacket` → `ClientboundAddEntityPacket(entity, …)`).
            let y_head = crate::entity::head_yaw_of(&e.data);
            let type_id = self.0.players.tracker.tracked.get(&eid).map(|t| t.entity_type).unwrap_or(0);
            let add = encode_add_entity(
                eid, e.uuid, type_id, beichen_player::entity::hanging::wire_pos_of(&e.data).unwrap_or_else(|| e.feet_pos()),
                e.y_rot, e.x_rot, y_head, e.spawn_data, e.vel,
            );
            // Same `trackedDataValues` gate: `pairing_meta` is the non-default
            // set, so an all-default entity carries no metadata packet.
            let items = e.pairing_meta();
            let meta = if items.is_empty() {
                None
            } else {
                let mut mbody = Vec::with_capacity(64);
                VarInt(eid).encode(&mut mbody);
                mc_protocol::metadata::encode_packed(&items, &mut mbody);
                Some(Bytes::from(mbody))
            };
            (add, meta)
        } else {
            (Bytes::new(), None)
        }
    }

    /// `ServerEntity.sendPairingData` after the add and metadata pair
    /// (`ServerEntity`): living entities' attributes
    /// and equipment, the entity's and its vehicle's passengers, and the leash of any leashable.
    /// `viewer` is the player being paired (`sendPairingData`'s `player`
    /// argument): the attribute pack is skipped for a player pairing with
    /// ITSELF, because vanilla never self-pairs — a respawn creates a new
    /// `ServerPlayer` and a player is only ever sent its own attributes through
    /// the Paper `sendAllPlayerInfo` path (`paper_fixes::
    /// join_and_respawn_send_all_attributes_paper_only`).
    fn pairing_extras(&self, eid: i32, viewer: Option<i32>) -> Vec<(i32, Bytes)> {
        self.pairing_extras_with_vis(
            eid,
            viewer,
            beichen_anticheat::VisibilityDecision::Visible {
                redact_equipment: false,
                redact_health: false,
            },
        )
    }

    fn pairing_extras_with_vis(
        &self,
        eid: i32,
        viewer: Option<i32>,
        vis: beichen_anticheat::VisibilityDecision,
    ) -> Vec<(i32, Bytes)> {
        use mc_protocol::item::EquipmentSlot;
        let mut out = Vec::new();
        // `ServerEntity.sendPairingData`'s attribute branch (`ServerEntity`,
        // sent BEFORE the equipment of): `getSyncableAttributes()` — the
        // syncable instances the entity's map HOLDS. For a player that is the three the
        // tick path materializes plus everything gameplay touched; for a store mob
        // whatever the mob's own code materialized (a `/attribute` write, an effect
        // modifier, equipment, a size-based base write). One rule for both, exactly like
        // the per-tick dirty pack. `viewer != Some(eid)` because a player is never
        // self-paired (`TrackedEntity.updatePlayer`, `ChunkMap`).
        if viewer != Some(eid) {
            let attrs: Vec<wp::AttributeSnapshot> = match self.0.players.players.get(&eid) {
                Some(p) => crate::gameplay::health::pairing_attribute_snapshot(&p.attributes),
                None => match self.entity_of(eid).map(|e| &e.data) {
                    Some(EntData::Mob(mob)) => {
                        crate::gameplay::health::pairing_attribute_snapshot(&mob.living.attributes)
                    }
                    _ => Vec::new(),
                },
            };
            if !attrs.is_empty() {
                let mut body = Vec::with_capacity(64);
                wp::UpdateAttributes { entity_id: eid, attributes: attrs }.encode(&mut body);
                out.push((wp::UpdateAttributes::ID, Bytes::from(body)));
            }
        }
        // `LivingEntity` equipment, non-empty slots only (ServerEntity).
        let mut equipment: Vec<wp::EquipmentEntry> = if let Some(p) = self.0.players.players.get(&eid) {
            let s = &p.inventory.slots;
            [
                (EquipmentSlot::MainHand, s[p.inventory.selected_flat()].clone()),
                (EquipmentSlot::OffHand, s[45].clone()),
                (EquipmentSlot::Feet, s[8].clone()),
                (EquipmentSlot::Legs, s[7].clone()),
                (EquipmentSlot::Chest, s[6].clone()),
                (EquipmentSlot::Head, s[5].clone()),
            ]
            .into_iter()
            .filter(|(_, stack)| stack.0.as_ref().is_some_and(|s| !s.is_empty()))
            .map(|(slot, stack)| wp::EquipmentEntry { slot, stack })
            .collect()
        } else if let Some(e) = self.level(self.entity_level(eid)).entities.get(eid) {
            match &e.data {
                EntData::Mob(mob) => [
                    (EquipmentSlot::MainHand, crate::entity::living::SLOT_MAINHAND),
                    (EquipmentSlot::OffHand, crate::entity::living::SLOT_OFFHAND),
                    (EquipmentSlot::Feet, crate::entity::living::SLOT_FEET),
                    (EquipmentSlot::Legs, crate::entity::living::SLOT_LEGS),
                    (EquipmentSlot::Chest, crate::entity::living::SLOT_CHEST),
                    (EquipmentSlot::Head, crate::entity::living::SLOT_HEAD),
                    (EquipmentSlot::Body, crate::entity::living::SLOT_BODY),
                    (EquipmentSlot::Saddle, crate::entity::living::SLOT_SADDLE),
                ]
                .into_iter()
                .filter(|(_, idx)| !mob.living.equipment[*idx].is_empty())
                .map(|(slot, idx)| wp::EquipmentEntry {
                    slot,
                    stack: mc_protocol::item::Slot(Some(mob.living.equipment[idx].clone())),
                })
                .collect(),
                EntData::ArmorStand { equipment, .. } => [
                    (EquipmentSlot::MainHand, crate::entity::living::SLOT_MAINHAND),
                    (EquipmentSlot::OffHand, crate::entity::living::SLOT_OFFHAND),
                    (EquipmentSlot::Feet, crate::entity::living::SLOT_FEET),
                    (EquipmentSlot::Legs, crate::entity::living::SLOT_LEGS),
                    (EquipmentSlot::Chest, crate::entity::living::SLOT_CHEST),
                    (EquipmentSlot::Head, crate::entity::living::SLOT_HEAD),
                ]
                .into_iter()
                .filter(|(_, idx)| !equipment[*idx].is_empty())
                .map(|(slot, idx)| wp::EquipmentEntry {
                    slot,
                    stack: mc_protocol::item::Slot(Some(equipment[idx].clone())),
                })
                .collect(),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if self.0.players.players.contains_key(&eid) {
            crate::anticheat_bridge::redact_equipment_entries(&mut equipment, vis);
        }
        if !equipment.is_empty() {
            let mut body = Vec::with_capacity(64);
            wp::SetEquipment { entity: eid, slots: equipment }.encode(&mut body);
            out.push((wp::SetEquipment::ID, Bytes::from(body)));
        }
        // `Entity.getPassengers` and the vehicle's passenger list (ServerEntity).
        let own_passengers: Vec<i32> = match self.0.players.players.get(&eid) {
            Some(p) => p.passengers.clone(),
            None => self.entity_of(eid).map(|e| e.passengers.clone()).unwrap_or_default(),
        };
        if !own_passengers.is_empty() {
            let mut body = Vec::with_capacity(16);
            wp::SetPassengers { vehicle: eid, passengers: own_passengers }.encode(&mut body);
            out.push((wp::SetPassengers::ID, Bytes::from(body)));
        }
        if let Some(vehicle) = crate::gameplay::passengers::vehicle_of(self, eid) {
            let riders: Vec<i32> = match self.0.players.players.get(&vehicle) {
                Some(p) => p.passengers.clone(),
                None => self.entity_of(vehicle).map(|e| e.passengers.clone()).unwrap_or_default(),
            };
            let mut body = Vec::with_capacity(16);
            wp::SetPassengers { vehicle, passengers: riders }.encode(&mut body);
            out.push((wp::SetPassengers::ID, Bytes::from(body)));
        }
        // Any `Leashable` with a live holder (ServerEntity).
        // A knot that is not loaded has no entity to link to.
        if let Some(e) = self.entity_of(eid)
            && let Some(data) = crate::gameplay::leash::leash_of(e)
            && let Some(holder) = data.holder
        {
            let dest = match holder {
                beichen_player::entity::leash::LeashHolder::Entity(h) => Some(h),
                beichen_player::entity::leash::LeashHolder::Knot(pos) => {
                    crate::gameplay::leash::find_knot(self, e.level, pos)
                }
            };
            if let Some(dest) = dest {
                let mut body = Vec::with_capacity(8);
                wp::SetEntityLink { source_id: eid, dest_id: dest }.encode(&mut body);
                out.push((wp::SetEntityLink::ID, Bytes::from(body)));
            }
        }
        out
    }

    /// Broadcast queued `block_update`s: individual when sparse,
    /// `SectionBlocksUpdate` per section when dense. Mirrors vanilla's
    /// `ServerChunkCache.blockChanged` merge rule (>64 per chunk → whole
    /// section resend; we send per-section groups regardless of count to
    /// keep packets small and ordered).
    fn flush_block_updates(&mut self) {
        #[cfg(feature = "fleet-profile")]
        let _scope =
            beichen_world::tick_profile::Guard::new(beichen_world::tick_profile::Phase::BlockPackets);
        let xray_table = (self.0.services.anticheat.engine.config.enabled
            && self.0.services.anticheat.engine.config.xray.obfuscate)
            .then(|| self.0.services.anticheat.engine.ore_table_arc());
        const DIRS: [(i32, i32, i32); 6] = [
            (1, 0, 0),
            (-1, 0, 0),
            (0, 1, 0),
            (0, -1, 0),
            (0, 0, 1),
            (0, 0, -1),
        ];
        for li in 0..self.0.worlds.levels.len() {
            let lid = self.0.worlds.levels[li].id;
            if self.0.worlds.levels[li].block_updates.is_empty()
                && self.0.worlds.levels[li].pending_block_entities.is_empty()
            {
                continue;
            }
            let updates = std::mem::take(&mut self.0.worlds.levels[li].block_updates);
            let level_players: Vec<&crate::player::Player> = self
                .0
                .players
                .players
                .values()
                .filter(|p| p.level == lid)
                .collect();
            if level_players.is_empty() {
                continue;
            }
            // Group by (chunk, section y).
            let mut per_section: FxHashMap<(ChunkPos, i32), Vec<(u16, mc_data::block::BlockState)>> =
                FxHashMap::default();
            for pos in updates {
                let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
                let sec_y = pos.y >> 4;
                let state = self.level(lid).world.block_state(pos);
                // `SectionPos.sectionRelativePos` = x<<8 | z<<4 | y (was
                // packed y<<8|z<<4|x — the client read x/y swapped).
                let packed = (((pos.x & 15) as u16) << 8) | (((pos.z & 15) as u16) << 4) | ((pos.y & 15) as u16);
                per_section.entry((chunk, sec_y)).or_default().push((packed, state));
                // Inline Anti-Xray reveal: whenever an explosion, piston, fluid, fire, or
                // block break leaves a cell transparent, merge any orthogonally adjacent hidden
                // ores into the same batched `SectionBlocksUpdate` (deduplicated below).
                if let Some(table) = xray_table.as_deref()
                    && table.is_transparent(state)
                {
                    let world = &self.level(lid).world;
                    for (dx, dy, dz) in DIRS {
                        let npos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                        let nstate = world.block_state(npos);
                        if table.is_hidden_id(nstate.0) {
                            let nchunk = ChunkPos::new(npos.x >> 4, npos.z >> 4);
                            let nsec_y = npos.y >> 4;
                            let npacked = (((npos.x & 15) as u16) << 8)
                                | (((npos.z & 15) as u16) << 4)
                                | ((npos.y & 15) as u16);
                            per_section.entry((nchunk, nsec_y)).or_default().push((npacked, nstate));
                        }
                    }
                }
            }
            for ((chunk, sec_y), mut changes) in per_section {
                // Skip sorting and packet encoding entirely when no player tracks this chunk.
                let Some(first_idx) = level_players.iter().position(|p| p.is_chunk_tracked(chunk)) else {
                    continue;
                };
                // `ChunkHolder.blockChanged` (`ChunkHolder`) keeps a
                // `ShortSet` per section: a cell changed twice in one tick is ONE
                // entry, so it goes out as a lone `block_update`
                // (`broadcastChanges`), never as a section packet
                // repeating the same cell. The state is read at flush time, so
                // the duplicates already carry the same value.
                changes.sort_unstable_by_key(|&(packed, _)| packed);
                changes.dedup_by_key(|&mut (packed, _)| packed);
                if changes.len() == 1 {
                    let (packed, state) = changes[0];
                    let pos = BlockPos::new(
                        (chunk.x << 4) | ((packed >> 8) & 15) as i32,
                        (sec_y << 4) | (packed & 15) as i32,
                        (chunk.z << 4) | ((packed >> 4) & 15) as i32,
                    );
                    let mut body = Vec::with_capacity(24);
                    wp::BlockUpdate { pos, state }.encode(&mut body);
                    let bytes = Bytes::from(body);
                    level_players[first_idx].conn.send_shared(wp::BlockUpdate::ID, bytes.clone());
                    for p in &level_players[first_idx + 1..] {
                        if p.is_chunk_tracked(chunk) {
                            p.conn.send_shared(wp::BlockUpdate::ID, bytes.clone());
                        }
                    }
                } else {
                    let changes_vec: Vec<wp::SectionBlockChange> = changes
                        .iter()
                        .map(|&(packed_pos, state)| wp::SectionBlockChange { packed_pos, state })
                        .collect();
                    let mut body = Vec::with_capacity(16 + changes_vec.len() * 4);
                    wp::SectionBlocksUpdate {
                        section_x: chunk.x,
                        section_y: sec_y,
                        section_z: chunk.z,
                        changes: changes_vec,
                    }
                    .encode(&mut body);
                    let bytes = Bytes::from(body);
                    level_players[first_idx].conn.send_shared(wp::SectionBlocksUpdate::ID, bytes.clone());
                    for p in &level_players[first_idx + 1..] {
                        if p.is_chunk_tracked(chunk) {
                            p.conn.send_shared(wp::SectionBlocksUpdate::ID, bytes.clone());
                        }
                    }
                }
            }
            // Flush queued block-entity updates strictly AFTER `block_updates`
            // so clients never receive `tile_entity_data` while the target cell
            // is still the previous block (e.g. `air` on `/setblock ... sign{...}`).
            if !self.0.worlds.levels[li].pending_block_entities.is_empty() {
                let pending = std::mem::take(&mut self.0.worlds.levels[li].pending_block_entities);
                for (pos, tag) in pending {
                    crate::gameplay::blocks::broadcast_block_entity(&self.0, lid, pos, tag);
                }
            }
        }
        // `ServerGamePacketListenerImpl.tick()`'s ack flush: once
        // per tick, after the block updates above — the client's prediction
        // handler reverts unconfirmed predictions on this packet, so it must
        // never precede the server's own block change for the same action.
        for p in self.0.players.players.values() {
            let seq = p.block_changed_ack_pending;
            if seq > -1 {
                p.conn.send(wp::BlockChangedAck::ID, &wp::BlockChangedAck { sequence: seq });
            }
        }
        for p in self.0.players.players.values_mut() {
            p.block_changed_ack_pending = -1;
        }
    }
}

impl Server {
    /// `ChunkMap.move` (ChunkMap, called from every accepted
    /// `handleMovePlayer`, ServerGamePacketListenerImpl): re-evaluate
    /// this player as an entity (others see them) and as a viewer (they see
    /// others). Previously we only dirtied on a chunk-*center* change, so a
    /// join whose `add_entity` landed before the viewer's spawn chunk was
    /// never retried until the 80-tick full recheck (4 s) — past smoke-join's
    /// 1.5 s visibility window.
    pub fn check_chunk_crossing(&mut self, id: i32) {
        let _prof_chunk_cross = crate::movement_profile::Guard::new(crate::movement_profile::CHUNK_CROSS);
        self.0.players.tracker.mark_dirty(id);
        self.0.players.tracker.mark_viewer_dirty(id);
    }

    /// Movement-path tracking update (`W4`): always marks the moved player as a
    /// dirty entity. A chunk crossing needs the full viewer pass (newly visible
    /// chunks can pair entities at any distance inside the view), while a
    /// same-chunk horizontal move still needs the exact continuous-distance
    /// term re-evaluated. The latter uses the direct spatial pass, so sub-chunk
    /// movement never rebuilds the whole-tracker `snapshot_tracked` index.
    pub fn check_move_tracking(&mut self, id: i32, old_pos: Vec3, new_pos: Vec3) {
        let _prof_chunk_cross = crate::movement_profile::Guard::new(crate::movement_profile::CHUNK_CROSS);
        if old_pos == new_pos {
            return;
        }
        self.0.players.tracker.mark_dirty(id);
        let old_cx = old_pos.x.floor() as i32 >> 4;
        let old_cz = old_pos.z.floor() as i32 >> 4;
        let new_cx = new_pos.x.floor() as i32 >> 4;
        let new_cz = new_pos.z.floor() as i32 >> 4;
        if old_cx != new_cx || old_cz != new_cz {
            self.0.players.tracker.mark_viewer_dirty(id);
        } else if old_pos.x != new_pos.x || old_pos.z != new_pos.z {
            self.0.players.tracker.mark_viewer_pos_dirty(id);
        }
    }

    /// Test seam: apply a player's pending teleport as if its ACK had arrived.
    ///
    /// `ServerGamePacketListenerImpl.handleAcceptTeleportPacket` →
    /// `accept_teleportation` (`play.rs`) snaps the server position to
    /// `awaiting_pos`. A test harness that issues `/tp` and then needs the
    /// position to be authoritative would otherwise have to pump ticks and wait
    /// for the socket round-trip — and `updateAwaitingTeleport` re-sends the
    /// teleport every 21 ticks, so a harness that cannot pump the client never
    /// converges and burns its whole budget instead.
    ///
    /// Returns true when a pending teleport was applied. Purely test-facing:
    /// gameplay never calls it, and a real client's ACK still takes the normal
    /// path.
    pub fn apply_pending_teleport_for_test(&mut self, id: i32) -> bool {
        let Some(p) = self.0.players.players.get_mut(&id) else { return false };
        let Some(pos) = p.awaiting_pos.take() else { return false };
        let p_level = p.level;
        p.pos = pos;
        p.step_contact_dy = 0.0;
        p.last_good = pos;
        p.delta = Vec3::ZERO;
        // Retire the applied id without ever reusing one: skip to an id that was never sent, so the client's later ACK of
        // the applied teleport mismatches, and the next teleport still gets a fresh id. Resetting to -1 made the next
        // teleport reuse id 0; with two id-0 teleports queued, the second ACK matched with no pending position and was
        // kicked (`ServerGamePacketListenerImpl.handleAcceptTeleportPacket` disconnects a matched id without
        // `awaitingPositionFromClient`), which the immediate removal of a kicked player now makes visible.
        p.awaiting_teleport += 1;
        if p.awaiting_teleport == i32::MAX {
            p.awaiting_teleport = 0;
        }
        self.0.sync_waypoint_transmitter_pos(p_level, id, pos);
        self.check_chunk_crossing(id);
        self.mob_ai_players_changed();
        true
    }

    /// One bounded step of a `BEICHEN_CHECKPOINT_TICKS` cycle: capture
    /// critical state after simulation, before publishing this tick's
    /// region and player writes. Returns `true` while checkpoint work
    /// remains — the tick loop should call again on subsequent ticks until
    /// it settles to `false` (each call publishes its own tick batch, so a
    /// crash keeps every completed batch and loses only the un-drained
    /// remainder, which is still live state a later cycle recaptures).
    ///
    /// Semantics (`BEICHEN_CHECKPOINT_TICKS=N`, N>0): a cycle starts on the
    /// interval tick — all online non-bot players are enqueued (deduped)
    /// onto the shared autosave queue and every level begins its bounded
    /// chunk/entity scan — then each step drains at most
    /// [`CHECKPOINT_PLAYERS_PER_STEP`] cache-only player saves (no
    /// synchronous player file read or gzip on the tick thread; misses
    /// prime asynchronously off-thread and re-queue fairly) plus, per
    /// level, [`beichen_state::world_state::persist::CHECKPOINT_CHUNK_SAVES_PER_STEP`]
    /// dirty-chunk saves, [`beichen_state::world_state::persist::CHECKPOINT_ENTITY_ROOTS_PER_STEP`]
    /// root serializations and
    /// [`beichen_state::world_state::persist::CHECKPOINT_ENTITY_WRITES_PER_STEP`]
    /// entity-chunk flushes (see `Level::checkpoint_step`). Work appearing
    /// mid-cycle (new players/chunks/entities) waits for the next cycle;
    /// nothing queued is ever the only copy (dirty/live/raw state stays
    /// resident until its successor lands), and queues are rebuilt per
    /// cycle from resident state, so they cannot grow without bound.
    /// Full/explicit saves are unchanged: [`Self::save_all_players`] and
    /// logout still save synchronously from disk, tier-2 included.
    pub(crate) fn checkpoint_dirty(&mut self) -> bool {
        if self.overworld().world.no_save || self.overworld().world.ephemeral_void {
            return false;
        }
        // Sweep start, exactly once: enqueue this sweep's players (deduped
        // against whatever the ordinary autosave already queued — the
        // shared queue is never reset or reordered, so neither drain can
        // starve the other) and begin every level's cycle. The sweep gate
        // on the overworld level stays high until the player queue is
        // empty AND every level cycle has completed, including across
        // steps this driver skips (e.g. while a checkpoint writer batch is
        // still in flight): levels finish before the player queue drains,
        // and without the gate a finished level would re-enqueue players
        // this sweep already settled and re-begin finished cycles.
        if !self.overworld().checkpoint_sweep_active() {
            let players = &mut self.0.players;
            let online = players.players.iter().filter(|(_, p)| !p.is_bot).map(|(&eid, _)| eid);
            enqueue_checkpoint_players(&mut players.player_autosave, online);
            self.overworld_mut().set_checkpoint_sweep_active(true);
            for level in &mut self.0.worlds.levels {
                level.begin_checkpoint_cycle();
            }
        }
        // The queue is taken out so the drain closures can borrow `self`
        // while it mutates; saves never touch the queue, and it is restored
        // before any level steps.
        let mut queue = std::mem::take(&mut self.0.players.player_autosave);
        drain_player_queue(
            &mut queue,
            CHECKPOINT_PLAYERS_PER_STEP,
            |eid| self.save_player_data_cached(eid),
            |eid| self.0.players.players.contains_key(&eid),
        );
        self.0.players.player_autosave = queue;
        let mut level_active = false;
        for level in &mut self.0.worlds.levels {
            if level.world.no_save || level.world.ephemeral_void {
                continue;
            }
            level_active |= level.checkpoint_step();
        }
        // Sweep end: both slices settled on the same step. Until then the
        // gate (and the true return) keeps the driver calling next tick;
        // the housekeeping autosave drain meanwhile keeps popping the same
        // shared queue (cache-only, defer-requeue), so players progress
        // even on ticks this driver is skipped.
        if self.0.players.player_autosave.is_empty() && !level_active {
            self.overworld_mut().set_checkpoint_sweep_active(false);
            return false;
        }
        true
    }

    /// Flush player and world data without disconnecting anyone.
    pub fn save_all(&mut self) {
        self.save_all_players();
        self.save_all_worlds(None);
    }

    /// Paper `MinecraftServer.stopServer`: after plugins are disabled, save players, synchronously
    /// remove them, then save the worlds (`MinecraftServer`).
    /// Ordinary `PlayerList.remove` closes each menu and drops its stacks before the entity save
    /// (`PlayerList`,
    /// `AbstractContainerMenu`).
    pub(crate) fn save_all_on_stop(
        &mut self,
        cut: Option<(&beichen_world::checkpoint::Journal, beichen_world::checkpoint::TickBatch)>,
    ) {
        if !self.0.players.players.is_empty() {
            if cut.is_none() {
                self.save_all_players();
                beichen_world::fswriter::drain();
            }
            let reason = mc_protocol::Text::translatable("multiplayer.disconnect.server_shutdown");
            let eids: Vec<_> = self.0.players.players.keys().copied().collect();
            for eid in eids {
                // remove_player snapshots the inventory before dropping menu
                // contents. Only already-disconnected players skip that path.
                if cut.is_some() && self.0.players.players.get(&eid).is_some_and(|p| p.disconnected) {
                    self.save_player_data(eid);
                }
                self.disconnect_player(eid, reason.clone());
            }
            for level in &mut self.0.worlds.levels {
                level.queue_live_entity_reads_for_save();
            }
        }
        self.save_all_worlds(cut);
    }

    /// Full synchronous save of every online player (`PlayerList.saveAll`):
    /// disk-fallback snapshot + stats + advancements. Used by explicit
    /// saves, shutdown, and the tier-2 hot-restart flush (players omitted
    /// from the memfd snapshot exist only in the live map). The bounded
    /// checkpoint/autosave drains use the cache-only path instead.
    pub(crate) fn save_all_players(&self) {
        for &eid in self.0.players.players.keys() {
            self.save_player_data(eid);
        }
    }

    fn save_all_worlds(&mut self, cut: Option<(&beichen_world::checkpoint::Journal, beichen_world::checkpoint::TickBatch)>) {
        // Explicit flushes retain the usual ordering. For a shutdown cut,
        // the journal lands player data before releasing any region worker.
        if cut.is_none() {
            beichen_world::fswriter::drain();
        }
        // `PersistentEntitySectionManager.saveAll` first waits for every
        // queued entity read (`processPendingLoads` between store passes), so
        // a chunk is never stored from a file that was still in flight.
        self.drain_entity_loads(std::time::Duration::from_secs(30));
        for l in self.0.worlds.levels.iter_mut() {
            // `PersistentEntitySectionManager.close` → `saveAll()`: store
            // every chunk with entities (or an entity file) before the
            // region handles close.
            l.save_all_entity_chunks();
            if cut.is_some() {
                l.world.queue_dirty(&l.world_ticks);
            } else {
                l.world.save_dirty(&l.world_ticks);
            }
        }
        if let Some((journal, batch)) = cut {
            // Neither fswriter::drain nor a per-level flush may split the
            // inventory, drops, and terrain into separate publications.
            batch.commit();
            if !beichen_world::fswriter::drain() || journal.failed() {
                tracing::error!("shutdown save failed; preserve the world and checkpoint for recovery");
                return;
            }
            if journal.rejections() != 0 {
                tracing::error!(skipped = journal.rejections(), "shutdown left quarantined records untouched");
            }
        }
        self.save_world_metadata_only();
    }

    /// Persist lightweight per-level and server-wide `.dat` metadata + POI without
    /// synchronously writing `.mca` chunks or entity chunks (shared by `save_all_worlds`
    /// and Tier 2 `memfd` hot-restart handoff).
    pub(crate) fn save_world_metadata_only(&mut self) {
        for l in self.0.worlds.levels.iter_mut() {
            // `SectionStorage.close` — flush + close every dirty `poi/` region file (portal links and job-site claims survive the
            // restart). Before the level data: vanilla's chunk save flushes the POI (`ChunkMap.saveAllChunks`, `ChunkMap`).
            l.poi.flush_all();
        }
        // `level.dat` once every level's chunks, entities and POI are on disk (`MinecraftServer.saveAllChunks`,
        // `MinecraftServer`, writes the level data after all levels' chunks).
        for l in self.0.worlds.levels.iter() {
            l.world.save_level_dat();
        }
        // `WeatherData` saved data (26.2 `saveddata/WeatherData`, stored
        // at `<world>/data/minecraft/weather.dat`). The storage is rooted
        // at the world root, so only the overworld level (whose dir is
        // the root) writes the one file; saving from a sub-dimension's
        // dir would create per-dimension copies vanilla never writes
        // (its weather cycle only advances the overworld's data), which
        // then linger as orphan files vanilla ignores.
        for l in self.0.worlds.levels.iter() {
            if l.id != crate::level::LevelId::OVERWORLD {
                continue;
            }
            if let Err(e) = beichen_world::weather::save(&l.world.dir, &l.world.weather) {
                tracing::warn!("weather save for {} failed: {e}", l.world.dir.display());
            }
        }
        // `SavedDataStorage.save` on stop — the fight `.dat` last so it
        // reflects everything the shutdown tick did.
        for i in 0..self.0.worlds.levels.len() {
            let lid = self.0.worlds.levels[i].id;
            crate::gameplay::end_fight::save(self, lid);
            crate::gameplay::raids::save(self, lid);
            // `WanderingTraderData` (`wandering_trader.dat`): the stop and
            // `/save-all` path writes it too, as `level_autosave` does.
            crate::gameplay::wandering_trader::save(self, lid);
            // The border's `SavedData` (`world_border.dat`).
            crate::world::border::save(self, lid);
            // `TicketStorage` (`chunk_tickets.dat`).
            self.0.worlds.levels[i].save_chunk_tickets();
        }
        // `GameRuleMap` `SavedData` (`data/minecraft/game_rules.dat`) — the
        // server-wide store, written under the overworld's `data/` folder.
        crate::world::gamerules::save_file(&self.0.core.config.world_dir, &self.0.core.gamerules);
        // `WorldGenSettings` `SavedData` (`data/minecraft/world_gen_settings.dat`)
        // — the same server-wide store. Load-bearing: vanilla reads it before
        // the level exists and refuses to boot the world without it
        // (`LevelStorageSource`, `MinecraftServer`).
        crate::world::world_gen_settings::save_file(
            &self.0.core.config.world_dir,
            self.overworld().world.level_dat.seed,
        );
        // `SavedDataStorage.save` for the map data (`MapItemSavedData` + `MapIndex`), the
        // server-wide store written under the overworld's `data/` folder.
        crate::gameplay::maps::save_dirty(self);
        // `Scoreboard.save` (`ScoreboardSaveData`): the objectives, scores and display slots.
        crate::scoreboard::save(self);
        // The other server-wide stores that `/save-all` already wrote.
        self.0.core.random_sequences.save(&self.0.core.config.world_dir);
        crate::command::bossbar_cmds::save(&self.0.core.config.world_dir, &mut self.0.players.custom_bossbars);
        // `command_storage` — the `/data … storage` tags (`CommandStorage`).
        self.0.core.command_storage.save();
        self.0.core.scheduled_events.save(&self.0.core.config.world_dir);
        self.0.core.stopwatches.save();
        // `PlayerList.saveAll` / shutdown: the usercache write must finish before the process exits.
        self.0.core.usercache.flush();
        // Every write queued above (level.dat, saved data, playerdata, POI) is on disk before the
        // caller stops or the testkit reboots from the files.
        beichen_world::fswriter::drain();
    }

    /// Drain queued entity reads and instantiate their payloads, blocking the
    /// (shutting-down) tick thread until none are left or `budget` expires.
    ///
    /// A read answered for a chunk that is not ticking keeps its payload in the slot (`on_io_resp`). The
    /// instantiation at the end adds it, as vanilla's `processPendingLoads` (`PersistentEntitySectionManager`)
    /// does for every answered read, so the store writes the chunk's entities and not an empty chunk over them.
    pub(crate) fn drain_entity_loads(&mut self, budget: std::time::Duration) {
        let deadline = std::time::Instant::now() + budget;
        loop {
            let mut drained_empty = true;
            for i in 0..self.0.worlds.levels.len() {
                let level_id = self.0.worlds.levels[i].id;
                let mut resps = self.0.worlds.levels[i].world.take_entity_reads_for_shutdown();
                resps.extend(self.0.worlds.levels[i].world.io.drain());
                drained_empty &= resps.is_empty();
                for resp in resps {
                    let ready = self.0.worlds.levels[i].world.on_io_resp(resp);
                    for rc in ready {
                        if let Some(payload) = rc.entities {
                            self.instantiate_entity_chunk(level_id, rc.pos, payload);
                        }
                    }
                }
            }
            let pending: usize = self
                .worlds.levels
                .iter()
                .map(|l| l.world.entity_loads_pending())
                .sum();
            if pending == 0 {
                self.instantiate_held_entity_payloads();
                return;
            }
            if std::time::Instant::now() > deadline {
                // These chunks' reads never answered: their live entities cannot be stored, and their files stay as
                // they were (`save_entity_chunk` skips a pending chunk). Logged as an error because it is a loss.
                tracing::error!(
                    "{pending} entity chunk read(s) still pending after {budget:?} at shutdown — their entities are not stored"
                );
                self.instantiate_held_entity_payloads();
                return;
            }
            if drained_empty {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    /// Instantiate every entity payload still held in an entity slot (`Loaded`), in position order so entity ids
    /// are allocated the same way on every run.
    fn instantiate_held_entity_payloads(&mut self) {
        for i in 0..self.0.worlds.levels.len() {
            let lid = self.0.worlds.levels[i].id;
            let mut held: Vec<ChunkPos> = self.0.worlds.levels[i]
                .world
                .entity_chunks
                .iter()
                .filter(|(_, s)| matches!(s, beichen_world::state::EntityChunkState::Loaded(_)))
                .map(|(p, _)| *p)
                .collect();
            held.sort_by_key(|c| (c.x, c.z));
            for pos in held {
                // An empty slot has nothing to add; `instantiate_entity_chunk` would also clear the chunk's raw entries.
                if let Some(payload) = self.0.worlds.levels[i].world.take_entities(pos).filter(|p| !p.is_empty()) {
                    self.instantiate_entity_chunk(lid, pos, payload);
                }
            }
        }
    }

    /// `PersistentEntitySectionManager.processPendingLoads` — instantiate a
    /// chunk's decoded entity payload (the NBT decode already ran on the IO
    /// worker; this is the tick-thread half).
    pub fn instantiate_entity_chunk(
        &mut self,
        lid: crate::level::LevelId,
        pos: ChunkPos,
        payload: Vec<Compound>,
    ) -> usize {
        let mut team_joins = Vec::new();
        let added = {
            let (core, worlds, players, _, _) = self.split_mut();
            let lk = crate::level::knobs_of_level(&core.level_knobs, &core.knobs, lid);
            let is_player_uuid = |uuid| {
                crate::gameplay::entities::online_player_uuid_in_level(
                    &players.player_uuid_index,
                    &players.players,
                    lid,
                    uuid,
                )
            };
            let added = worlds.levels[lid.0 as usize].instantiate_entity_chunk_with(
                &mut players.tracker,
                &mut core.next_eid,
                lk,
                pos,
                payload,
                &mut team_joins,
                &is_player_uuid,
                &mut |es, tr, eids, lid, ent, team, riders, knobs, tick, joins, is_player| {
                    crate::gameplay::entities::add_loaded_tree(
                        es, tr, eids, lid, ent, team, riders, knobs, tick, joins, is_player,
                    )
                },
            );
            if added > 0 {
                if let Some(raids) = worlds.levels[lid.0 as usize].raids.as_mut() {
                    raids.mark_needs_member_rebuild();
                }
            }
            added
        };
        // `Entity.load`'s `Team` key joins the scoreboard (`Entity`).
        for (entry, team) in team_joins {
            crate::scoreboard::join_loaded_entity(self, &entry, &team);
        }
        added
    }
}

impl Server {
    /// The bounded per-player damage ring (`player_damage_log`), oldest first.
    ///
    /// Test-facing: this is how a failing damage assertion names its cause
    /// instead of guessing. Gameplay code never reads it.
    pub fn player_damage_log(&self) -> &[crate::gameplay::health::PlayerDamageEvent] {
        &self.0.players.player_damage_log
    }

    /// Clear the damage ring (a test isolating one window of hits).
    pub fn clear_player_damage_log(&mut self) {
        self.0.players.player_damage_log.clear();
    }

    /// Resend pre-framed `LevelChunkWithLight` packets for `chunks` in `level`
    /// to every online player currently viewing each chunk (used after instant
    /// CoW arena snapshot restores). Each chunk is framed once per tick and
    /// shared across all its viewers.
    pub fn resend_chunks_to_viewers(&mut self, level: crate::level::LevelId, chunks: &[ChunkPos]) {
        if chunks.is_empty() {
            return;
        }
        let threshold = (self.0.core.config.compression_threshold >= 0)
            .then_some(self.0.core.config.compression_threshold as usize);
        let expected_range = self.level(level).world.range;
        let expected_sections = expected_range.section_count();
        for &cp in chunks {
            let mut has_viewer = false;
            for p in self.0.players.players.values() {
                let leaving = self.0.effects.cross_level.iter().any(|op| {
                    matches!(
                        op,
                        crate::level::CrossLevelOp::MovePlayer { eid, to, .. }
                            if *eid == p.eid && *to != level
                    )
                });
                if !leaving
                    && p.level == level
                    && p.chunk_sender.level_id() == level.0
                    && p.view.contains(cp.x, cp.z)
                {
                    has_viewer = true;
                    break;
                }
            }
            if !has_viewer {
                continue;
            }
            let Some(frame) = self
                .level_mut(level)
                .world
                .chunks
                .get_mut(&cp)
                .filter(|lc| {
                    lc.chunk.range == expected_range && lc.chunk.sections.len() == expected_sections
                })
                .map(|lc| lc.chunk.framed_packet(threshold))
            else {
                continue;
            };
            for p in self.0.players.players.values() {
                let leaving = self.0.effects.cross_level.iter().any(|op| {
                    matches!(
                        op,
                        crate::level::CrossLevelOp::MovePlayer { eid, to, .. }
                            if *eid == p.eid && *to != level
                    )
                });
                if !leaving
                    && p.level == level
                    && p.chunk_sender.level_id() == level.0
                    && p.view.contains(cp.x, cp.z)
                {
                    p.conn.send_frame(&frame);
                }
            }
        }
    }

    /// Allocate a fresh network entity id (`Entity.entityCounter`).
    pub fn alloc_eid(&mut self) -> i32 {
        let id = self.0.core.next_eid;
        self.0.core.next_eid += 1;
        id
    }

    /// `ServerLevel.addEntity` — spawn a non-player entity into `level`'s
    /// store and register it for tracking (`gameplay::entities::spawn_entity`
    /// builds the store entry + `TrackedEntity`).
    pub fn spawn_entity(
        &mut self,
        level: crate::level::LevelId,
        data: crate::entity::store::EntData,
        pos: Vec3,
        vel: Vec3,
        y_rot: f32,
        x_rot: f32,
        owner: Option<i32>,
    ) -> i32 {
        crate::gameplay::entities::spawn_entity(self, level, data, pos, vel, y_rot, x_rot, owner)
    }

    /// `Entity.discard` — remove an entity + un-pair its viewers.
    pub fn remove_entity(&mut self, eid: i32) {
        crate::gameplay::entities::remove_entity(self, eid);
    }

    /// `rand_u64` bound to `Server` — game-mode RNG seeding surface
    /// (tick-derived splitmix, `mode` port).
    pub fn rand_u64(&self) -> u64 {
        rand_u64()
    }

    /// Re-broadcast `uuid`'s player-info entry to every player, the player itself included:
    /// `PlayerInfoRemove` then the ADD_PLAYER bundle of the join path.
    ///
    /// This is the profile refresh a Paper backend performs for a proxy-side skin change
    /// (`SkinsRestorer 15.12.6` `PaperSkinApplier.applySkin` → `Player#setPlayerProfile`, and
    /// `ModernPaperSkinRefresher`, whose `refreshOther` is `UnsupportedOperationException`).
    /// A 1.20.2+ client renders a player's skin (and their own) from that player's
    /// player-info entry — `ClientPacketListener.handlePlayerInfoUpdate` replaces the
    /// profile of an entry the client already holds — so no respawn or entity re-pair is
    /// needed for the new textures to show.
    pub(crate) fn refresh_player_info(&mut self, uuid: uuid::Uuid) {
        let Some(p) = self.0.players.players.values().find(|p| p.identity.uuid == uuid) else { return };
        let remove = wp::PlayerInfoRemove { profile_ids: vec![uuid] };
        let mut add_masked = Vec::with_capacity(64);
        wp::PlayerInfoUpdate {
            actions: info_add_actions(),
            entries: vec![info_entry_add_for(p, false)],
        }
        .encode(&mut add_masked);
        let add_masked = Bytes::from(add_masked);
        let mut add_unmasked: Option<Bytes> = None;
        let subject = p.eid;
        for other in self.0.players.players.values() {
            // A viewer that hid the subject's tab entry gets no refresh; the subject's own client does.
            if other.identity.uuid == uuid || !other.hidden_tab_entries.contains(&subject) {
                other.conn.send(wp::PlayerInfoRemove::ID, &remove);
                if p.skin_hidden && other.skin_mask_bypass {
                    let buf = add_unmasked.get_or_insert_with(|| {
                        let mut b = Vec::with_capacity(64);
                        wp::PlayerInfoUpdate {
                            actions: info_add_actions(),
                            entries: vec![info_entry_add_for(p, true)],
                        }
                        .encode(&mut b);
                        Bytes::from(b)
                    });
                    other.conn.send_shared(wp::PlayerInfoUpdate::ID, buf.clone());
                } else {
                    other.conn.send_shared(wp::PlayerInfoUpdate::ID, add_masked.clone());
                }
            }
        }
    }

    /// Re-send player-info entries for all currently `skin_hidden` subjects
    /// to `viewer_uuid` alone, applying the viewer's current `skin_mask_bypass`.
    pub(crate) fn refresh_skin_masked_for_viewer(&mut self, viewer_uuid: uuid::Uuid) {
        let Some(viewer) = self
            .0
            .players
            .players
            .values()
            .find(|p| p.identity.uuid == viewer_uuid)
        else {
            return;
        };
        let bypass = viewer.skin_mask_bypass;
        let viewer_conn = viewer.conn.clone();
        let actions = info_add_actions();
        let mut packets = Vec::new();
        for p in self.0.players.players.values() {
            if !p.skin_hidden {
                continue;
            }
            if p.identity.uuid != viewer_uuid && viewer.hidden_tab_entries.contains(&p.eid) {
                continue;
            }
            packets.push((
                p.identity.uuid,
                info_entry_add_for(p, bypass),
            ));
        }
        for (subject_uuid, entry) in packets {
            viewer_conn.send(
                wp::PlayerInfoRemove::ID,
                &wp::PlayerInfoRemove {
                    profile_ids: vec![subject_uuid],
                },
            );
            viewer_conn.send(
                wp::PlayerInfoUpdate::ID,
                &wp::PlayerInfoUpdate {
                    actions: actions.clone(),
                    entries: vec![entry],
                },
            );
        }
    }

    /// `skin-mask.set-skin-hidden`: suppress or restore `uuid`'s skin
    /// textures in outgoing player-info entries and re-broadcast the
    /// entry. Delegates to the gameplay seam the plugin bridge calls;
    /// `true` when the mask state changed (duplicates are no-ops).
    pub fn set_player_skin_hidden(&mut self, uuid: uuid::Uuid, hidden: bool) -> bool {
        beichen_gameplay_world::skin_mask::set_skin_hidden(self, uuid, hidden)
    }

    /// `skin-mask-bypass.set-skin-mask-bypass`: grant or revoke a viewer's
    /// bypass of presentation-only skin masking and refresh currently
    /// skin-hidden subjects for that viewer alone.
    pub fn set_player_skin_mask_bypass(&mut self, viewer_uuid: uuid::Uuid, bypass: bool) -> bool {
        beichen_gameplay_world::skin_mask::set_skin_mask_bypass(self, viewer_uuid, bypass)
    }
}

/// The destination a teleport stores: the `ServerGamePacketListenerImpl.clampHorizontal` / `clampVertical` bounds (
/// ±3e7 horizontally, ±2e7 vertically; an infinity lands on the bound, like `Mth.clamp`), or `None` for a NaN coordinate, which `f64::clamp` would
/// keep and every later distance, anchor and chunk calculation would poison. Shared by the player teleport, the mob
/// teleport command and the plugin location check. Cost: three `is_nan` tests and three clamps per teleport.
pub fn clamp_teleport_pos(pos: Vec3) -> Option<Vec3> {
    if pos.x.is_nan() || pos.y.is_nan() || pos.z.is_nan() {
        return None;
    }
    Some(Vec3 { x: pos.x.clamp(-3.0e7, 3.0e7), y: pos.y.clamp(-2.0e7, 2.0e7), z: pos.z.clamp(-3.0e7, 3.0e7) })
}

/// What a mob teleport (`/tp`, `/spreadplayers`) stores: the destination through [`clamp_teleport_pos`] (`None` for NaN) and
/// the requested rotation through `Entity.setYRot` / `setXRot` on an entity that has `current` (`Entity`: a
/// non-finite angle is discarded, the pitch clamps to ±90).
pub fn mob_teleport_target(current: (f32, f32), at: Vec3, rot: Option<(f32, f32)>) -> Option<(Vec3, Option<(f32, f32)>)> {
    Some((clamp_teleport_pos(at)?, rot.map(|r| beichen_player::rotation::settled(current, r))))
}

fn player_chunk(pos: Vec3) -> ChunkPos {
    ChunkPos::new(pos.x.floor() as i32 >> 4, pos.z.floor() as i32 >> 4)
}

/// `PlayerInfoUpdate` add-player entry for `p`.
pub(crate) fn player_type_id_pub() -> i32 {
    player_type_id()
}

pub(crate) fn info_entry_add_pub(p: &Player) -> wp::PlayerInfoEntry {
    info_entry_add(p)
}

pub(crate) fn info_add_actions_pub() -> Vec<wp::PlayerInfoAction> {
    info_add_actions()
}

fn info_entry_add(p: &Player) -> wp::PlayerInfoEntry {
    info_entry_add_for(p, false)
}

fn info_entry_add_for(p: &Player, viewer_bypasses_skin_mask: bool) -> wp::PlayerInfoEntry {
    wp::PlayerInfoEntry {
        profile_id: p.identity.uuid,
        profile: Some(GameProfile {
            uuid: p.identity.uuid,
            name: p.identity.name.clone(),
            // `skin-mask.set-skin-hidden`: a masked player's entry omits
            // the `textures` property unless the viewer holds an explicit
            // bypass (`skin-mask-bypass.set-skin-mask-bypass`). Presentation
            // only — the identity keeps its authoritative properties.
            properties: if p.skin_hidden && !viewer_bypasses_skin_mask {
                p.identity
                    .properties
                    .iter()
                    .filter(|prop| prop.name != "textures")
                    .cloned()
                    .collect()
            } else {
                p.identity.properties.clone()
            },
        }),
        chat_session: None,
        game_mode: Some(wp::GameType(p.gamemode)),
        listed: Some(!p.is_bot),
        latency: Some(p.keepalive.latency),
        display_name: Some(p.tablist_name.clone()),
        show_hat: Some(true),
        list_order: Some(0),
    }
}

/// Actions of an ADD_PLAYER packet: profile, game mode, listing, latency,
/// display name, list order, and hat visibility (`createPlayerInitializing`).
/// Including `UpdateGameMode` is essential so joining/reconnecting spectators
/// and existing non-survival players have the right client `PlayerInfo` mode
/// (which drives `AbstractClientPlayer.isSpectator` / `noPhysics` and tab
/// rendering). The decoder reads actions in ordinal order, so keep this order.
fn info_add_actions() -> Vec<wp::PlayerInfoAction> {
    vec![
        wp::PlayerInfoAction::AddPlayer,
        wp::PlayerInfoAction::UpdateGameMode,
        wp::PlayerInfoAction::UpdateListed,
        wp::PlayerInfoAction::UpdateLatency,
        wp::PlayerInfoAction::UpdateDisplayName,
        wp::PlayerInfoAction::UpdateListOrder,
        wp::PlayerInfoAction::UpdateHat,
    ]
}

fn info_entries_all(server: &Server, include: &Player) -> Vec<wp::PlayerInfoEntry> {
    let bypass = include.skin_mask_bypass;
    let mut v: Vec<wp::PlayerInfoEntry> = server
        .players.players
        .values()
        .filter(|p| !include.hidden_tab_entries.contains(&p.eid))
        .map(|p| info_entry_add_for(p, bypass))
        .collect();
    v.push(info_entry_add_for(include, bypass));
    v
}

/// `set_time` — `game_time` = total world age plus the clock map.
/// `ClientboundSetTimePacket` carries `Map<Holder<WorldClock>,
/// ClockNetworkState>` (`ClientboundSetTimePacket`), and WHICH clocks
/// ride it is part of the contract:
///
/// * the periodic 20-tick resend sends an EMPTY map
///   (`MinecraftServer.forceGameTimeSynchronization`, `MinecraftServer`:
///   `new ClientboundSetTimePacket(age, Map.of())`);
/// * a single clock whose state changed (`/time set|add|pause|resume|rate`)
///   sends a one-entry map (`ServerClockManager.modifyClock`,
///   `ServerClockManager`);
/// * a join (`PlayerList.sendLevelInfo`, `PlayerList`) and an
///   `advance_time` gamerule change (`MinecraftServer.onGameRuleChanged`,
///   `MinecraftServer`) send EVERY clock
///   (`ServerClockManager.createFullSyncPacket`).
pub(crate) fn send_set_time(conn: &ConnHandle, age: i64, clocks: Vec<wp::ClockUpdate>) {
    conn.send(wp::SetTime::ID, &wp::SetTime { game_time: age, clocks });
}

/// `minecraft:world_clock` registry entry id (`WorldClocks.OVERWORLD` /
/// `WorldClocks.THE_END`, `WorldClocks`; sent as the plain id,
/// `holderRegistry`). `world_clock` is a data-driven registry — it is NOT in
/// `registries.json` (that report only covers the built-in synced registries),
/// so the id comes from the synced-registry table: `overworld` = 0,
/// `the_end` = 1, the same order the oracle's join packet carries.
fn world_clock_id(name: &str) -> i32 {
    mc_data::synced::entry_id("minecraft:world_clock", name).map(i32::from).unwrap_or(0)
}

/// `ServerClockInstance.tick` (`ServerClockManager`): a paused clock holds; otherwise the
/// rate accrues into `partialTick` and each whole tick is added to the total. Returns the whole ticks.
fn clock_step(run: &mut beichen_world::saved_data::ClockRun) -> i64 {
    if run.paused {
        return 0;
    }
    run.partial_tick += run.rate;
    let full = run.partial_tick.floor() as i32;
    run.partial_tick -= full as f32;
    i64::from(full)
}

/// `ServerClockInstance.packNetworkState` (`ServerClockManager`): `rate` is 0 while the
/// clock is paused or `advance_time` is off, so the client does not advance it locally.
fn clock_update_of(name: &str, total_ticks: i64, run: beichen_world::saved_data::ClockRun, advance_time: bool) -> wp::ClockUpdate {
    wp::ClockUpdate {
        clock: world_clock_id(name),
        total_ticks,
        partial_tick: run.partial_tick,
        rate: if run.paused || !advance_time { 0.0 } else { run.rate },
    }
}

/// `rand_u64` without pulling a full RNG — tick-derived splitmix.
fn rand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0) as u64;
    let mut x = nanos ^ 0x9E3779B97F4A7C15;
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58476D1CE4E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D049BB133111EB);
    x ^ (x >> 31)
}

/// `PlayerList.getPlayer`/`disconnectAllPlayersWithProfile` key on the UUID alone (`PlayerList`, the
/// `playersByUUID` map). A same-name login under another UUID is another account, not a second session of this one.
fn is_duplicate_session(existing: &Profile, joining: &Profile) -> bool {
    existing.uuid == joining.uuid
}

/// Add one live player to the lowercase-name index. Names compare
/// case-insensitively (`PlayerList.getPlayerByName`, `PlayerList`)
/// while identity is the UUID, so case variants coexist as separate entries.
pub(crate) fn index_player_name(index: &mut FxHashMap<String, Vec<i32>>, name: &str, eid: i32) {
    let eids = index.entry(name.to_ascii_lowercase()).or_default();
    if !eids.contains(&eid) {
        eids.push(eid);
    }
}

/// Remove exactly one player from the name index, keeping every other
/// case-variant session under the same lowercase key.
pub(crate) fn unindex_player_name(index: &mut FxHashMap<String, Vec<i32>>, name: &str, eid: i32) {
    let key = name.to_ascii_lowercase();
    let Some(eids) = index.get_mut(&key) else { return };
    eids.retain(|&id| id != eid);
    if eids.is_empty() {
        index.remove(&key);
    }
}

/// First-joined live eid under a case-insensitive name. Eids are allocated
/// monotonically, so the smallest live eid is the one vanilla's roster scan
/// would return first (`PlayerList`).
pub(crate) fn name_index_eid(index: &FxHashMap<String, Vec<i32>>, name: &str) -> Option<i32> {
    index.get(&name.to_ascii_lowercase()).and_then(|eids| eids.iter().copied().min())
}

#[cfg(test)]
mod duplicate_session_tests {
    use super::*;

    fn profile(uuid: u128, name: &str) -> Profile {
        Profile {
            uuid: uuid::Uuid::from_u128(uuid),
            name: name.into(),
            properties: Vec::new(),
            address: "127.0.0.1:1".parse().unwrap(),
        }
    }

    #[test]
    fn same_name_under_another_uuid_is_not_a_duplicate_session() {
        assert!(!is_duplicate_session(&profile(1, "Steve"), &profile(2, "steve")));
        assert!(is_duplicate_session(&profile(1, "Steve"), &profile(1, "Steve")));
    }

    #[test]
    fn case_variant_logout_keeps_the_other_name_index_entry() {
        let mut index: FxHashMap<String, Vec<i32>> = FxHashMap::default();
        index_player_name(&mut index, "Alice", 1);
        index_player_name(&mut index, "alice", 2);
        unindex_player_name(&mut index, "alice", 2);
        assert_eq!(
            name_index_eid(&index, "ALICE"),
            Some(1),
            "removing one UUID must not evict the other"
        );
        unindex_player_name(&mut index, "Alice", 1);
        assert!(index.is_empty(), "the key goes away with its last session");
    }
}
