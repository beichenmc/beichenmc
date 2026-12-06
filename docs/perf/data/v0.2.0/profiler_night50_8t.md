# Profile profiler-20261206-011227-3296-0
server= mc=26.3 base=beichenmc sha=unknown
started=2026-12-06T01:12:27Z duration=61243ms interval=1000us threads=tick only_ticks_over_ms=off symbols=dwarf rss=2688MB
host=AMD Ryzen 9 5900XT 16-Core Processor (8 cores, 22015MB) players=50 entities=8100 chunks=20377 vd=8 sd=8
plugins=[]

## Findings
- phase `entities` = 32.6% of tick time
- frame `syscall` = 26.0% self time
- 27% of slow-tick time is blocked or waiting for a CPU

## MSPT
min=40.36 median=48.59 p95=61.26 p99=66.74 max=80.66 mean=49.89 | tps s1=19.80 s5=20.00 m1=20.00

## Phases (wall avg | wall max | cpu avg | blocked avg | % of tick)
| phase | wall avg ms | wall max ms | cpu avg ms | blocked avg ms | % |
|---|---|---|---|---|---|
| events | 5.24 | 8.91 | 2.23 | 1.67 | 10.7 |
| chunk-io | 0.60 | 6.30 | 0.23 | 1.61 | 1.2 |
| world-border | 0.04 | 0.14 | 0.02 | 0.03 | 0.1 |
| player-tick | 0.70 | 2.99 | 0.29 | 0.52 | 1.4 |
| entity-sync | 3.49 | 11.52 | 0.85 | 1.80 | 7.1 |
| world-housekeeping | 0.86 | 3.96 | 0.36 | 0.79 | 1.8 |
| world-ticks | 1.18 | 18.68 | 0.49 | 1.22 | 2.4 |
| block-updates | 0.06 | 0.80 | 0.03 | 0.06 | 0.1 |
| light-flush | 0.88 | 2.75 | 0.37 | 0.65 | 1.8 |
| health | 0.36 | 0.77 | 0.15 | 0.17 | 0.7 |
| entities | 15.95 | 26.48 | 4.06 | 7.05 | 32.6 |
| game-hook | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| random-ticks | 8.03 | 14.78 | 1.97 | 5.35 | 16.4 |
| level-event-flush | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| cross-level | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| natural-spawn | 5.12 | 11.70 | 0.50 | 3.27 | 10.5 |
| block-entities | 6.40 | 11.54 | 2.74 | 2.34 | 13.1 |
| region-jobs | 0.00 | 0.02 | 0.00 | 0.00 | 0.0 |
| empty-time | 0.00 | 0.02 | 0.00 | 0.00 | 0.0 |
| block-events | 0.00 | 0.04 | 0.00 | 0.00 | 0.0 |

## Top 40 frames by self time
| frame | self | ms |
|---|---|---|
| `syscall` | 26.0% | 14020.00 |
| `core::intrinsics::likely` | 6.2% | 3330.00 |
| `<mc_world::bits::BitStorage>::get_nonzero_unchecked` | 5.0% | 2704.00 |
| `<core::option::Option<alloc::sync::Arc<mc_world::section::Section>>>::as_ref` | 2.8% | 1518.00 |
| `<beichen_world::state::World>::is_ticking` | 2.2% | 1172.00 |
| `beichen_gameplay_world::hopper::suck_items_in_area::{closure#0}` | 2.0% | 1065.00 |
| `<mc_world::palette::Palette>::single_value` | 1.9% | 1046.00 |
| `<core::option::Option<mc_ai::world::EntityRef>>::as_ref` | 1.8% | 984.00 |
| `beichen_gameplay_world::hopper::container_at::{closure#14}` | 1.7% | 897.00 |
| `<beichen_server::server::Server>::snap_entity` | 1.6% | 854.00 |
| `beichen_mobs::mobs::parallel::is_serial_residual_mob` | 1.5% | 813.00 |
| `core::core_arch::x86::sse2::_mm_movemask_epi8` | 1.5% | 790.00 |
| `<mc_world::chunk::Chunk>::section_index` | 1.3% | 712.00 |
| `<beichen_mobs::mobs::shared::ally::AllyTable>::record_entity` | 1.3% | 684.00 |
| `<core::option::Option<alloc::collections::btree::node::NodeRef<alloc::collections::btree::node::marker::Owned, u16, mc_rules::effects::MobEffectInstance, alloc::collections::btree::node::marker::LeafOrInternal>>>::as_ref` | 1.3% | 679.00 |
| `<[u8] as core::cmp::PartialEq>::eq` | 1.1% | 578.00 |
| `<mc_world::palette::Palette>::indirect_value` | 1.1% | 575.00 |
| `<beichen_player::entity::living::MobData>::type_name` | 0.9% | 509.00 |
| `_mi_page_malloc_zero` | 0.9% | 506.00 |
| `<mc_world::light::layer::LightData>::get_index` | 0.9% | 500.00 |
| `<mc_world::container::PalettedContainer>::get_block` | 0.7% | 388.00 |
| `<mc_world::light::layer::LightData>::exists` | 0.7% | 351.00 |
| `<mc_world::chunk::Chunk>::get_block` | 0.6% | 340.00 |
| `beichen_gameplay_world::entity_core::arrows::arrow_entity_hits` | 0.6% | 331.00 |
| `<hashbrown::control::bitmask::BitMask>::lowest_set_bit` | 0.6% | 324.00 |
| `<u8 as core::slice::cmp::SlicePartialEq<u8>>::equal_same_length` | 0.6% | 324.00 |
| `<beichen_world::chunk_map::ChunkMap<beichen_world::state::LoadedChunk>>::slot_via_tls::{closure#0}` | 0.6% | 314.00 |
| `beichen_mobs::mobs::core::world_view::store_mob_entity_ref` | 0.6% | 304.00 |
| `beichen_gameplay_world::piston_entities::store_half` | 0.6% | 298.00 |
| `beichen_gameplay_world::piston_entities::store_box` | 0.5% | 290.00 |
| `<core::ptr::non_null::NonNull<beichen_player::entity::store::NonPlayerEntity> as core::cmp::PartialEq>::eq` | 0.5% | 282.00 |
| `<beichen_player::entity::store::EntityKind>::type_name` | 0.5% | 281.00 |
| `<beichen_mobs::spawning::LocalMobCapCalculator>::near_set` | 0.5% | 265.00 |
| `<beichen_world::state::World>::wants_housekeeping::{closure#0}` | 0.5% | 260.00 |
| `<beichen_server::server::Server>::snapshot_tracked` | 0.4% | 241.00 |
| `<std::sync::once_lock::OnceLock<f64>>::get` | 0.4% | 198.00 |
| `<beichen_player::entity::living::MobData>::dims` | 0.4% | 192.00 |
| `<beichen_anticheat::combat::EntityHistory>::push` | 0.4% | 189.00 |
| `libc.so.6+0x188d91` | 0.3% | 169.00 |
| `mi_free` | 0.3% | 163.00 |

## Slowest ticks
| tick | wall ms | cpu ms | runq ms | blocked ms | dominant | top stack |
|---|---|---|---|---|---|---|
| 2500 | 66.56 | 47.12 | 0.23 | 19.21 | entities | — |
| 2305 | 66.50 | 50.32 | 0.36 | 15.82 | entities | — |
| 2494 | 65.83 | 46.18 | 3.93 | 15.72 | entities | — |
| 2323 | 64.09 | 38.83 | 5.85 | 19.41 | entities | — |
| 2082 | 63.05 | 49.00 | 4.09 | 9.96 | entities | — |
| 2137 | 62.84 | 45.25 | 0.13 | 17.46 | entities | — |
| 2151 | 62.06 | 52.40 | 2.36 | 7.30 | entities | — |
| 2308 | 61.60 | 46.67 | 4.05 | 10.87 | entities | — |
| 2297 | 61.51 | 42.36 | 4.28 | 14.87 | entities | — |
| 2301 | 61.49 | 46.36 | 0.27 | 14.87 | entities | — |
| 2495 | 61.34 | 45.96 | 2.92 | 12.46 | entities | — |
| 2577 | 61.24 | 40.65 | 0.34 | 20.24 | entities | — |
| 2918 | 61.06 | 42.99 | 0.25 | 17.82 | entities | — |
| 2296 | 60.78 | 44.37 | 3.37 | 13.04 | entities | — |
| 2306 | 60.69 | 44.87 | 1.42 | 14.40 | entities | — |
| 2917 | 60.57 | 44.85 | 5.31 | 10.41 | entities | — |
| 2518 | 60.45 | 40.91 | 5.76 | 13.77 | entities | — |
| 2372 | 60.32 | 39.70 | 0.65 | 19.97 | entities | — |
| 2324 | 59.82 | 42.08 | 2.00 | 15.74 | entities | — |
| 2507 | 59.73 | 38.28 | 0.13 | 21.32 | entities | — |
| 2260 | 59.71 | 49.95 | 1.92 | 7.84 | entities | — |
| 2307 | 59.69 | 44.38 | 0.78 | 14.53 | entities | — |
| 2526 | 59.67 | 43.98 | 0.34 | 15.35 | entities | — |
| 2900 | 59.43 | 45.81 | 0.31 | 13.30 | entities | — |
| 2393 | 59.38 | 42.23 | 3.21 | 13.94 | entities | — |
| 2514 | 59.38 | 35.59 | 1.19 | 22.60 | entities | — |
| 2575 | 59.19 | 41.90 | 0.12 | 17.17 | entities | — |
| 2299 | 58.95 | 43.16 | 2.96 | 12.82 | entities | — |
| 2395 | 58.90 | 45.77 | 1.82 | 11.32 | entities | — |
| 2069 | 58.75 | 45.59 | 0.15 | 13.01 | entities | — |
| 2256 | 58.68 | 46.27 | 2.21 | 10.20 | entities | — |
| 2300 | 58.56 | 45.14 | 5.37 | 8.05 | entities | — |

## Threads
| thread | tid | samples | % |
|---|---|---|---|
| tick | 12995 | 53920 | 100.0 |
