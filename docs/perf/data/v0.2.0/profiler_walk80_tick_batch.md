# Profile profiler-20261206-013129-99d-0
server= mc=26.3 base=beichenmc sha=unknown
started=2026-12-06T01:31:29Z duration=60038ms interval=1000us threads=tick only_ticks_over_ms=off symbols=dwarf rss=662MB
host=AMD Ryzen 9 5900XT 16-Core Processor (8 cores, 22015MB) players=80 entities=400 chunks=877 vd=6 sd=6
plugins=[bench_tick_batch]

## Findings
- frame `syscall` = 92.2% self time

## MSPT
min=4.70 median=5.89 p95=7.13 p99=7.88 max=10.03 mean=5.99 | tps s1=20.00 s5=20.00 m1=20.00

## Phases (wall avg | wall max | cpu avg | blocked avg | % of tick)
| phase | wall avg ms | wall max ms | cpu avg ms | blocked avg ms | % |
|---|---|---|---|---|---|
| events | 1.68 | 3.11 | 1.15 | 0.51 | 28.4 |
| chunk-io | 0.04 | 1.72 | 0.03 | 0.11 | 0.7 |
| world-border | 0.02 | 0.10 | 0.02 | 0.01 | 0.4 |
| player-tick | 0.51 | 1.31 | 0.35 | 0.53 | 8.6 |
| entity-sync | 1.06 | 2.17 | 0.40 | 0.67 | 17.9 |
| world-housekeeping | 0.02 | 0.24 | 0.01 | 0.01 | 0.4 |
| world-ticks | 0.10 | 1.48 | 0.07 | 0.31 | 1.8 |
| block-updates | 0.01 | 0.18 | 0.01 | 0.02 | 0.2 |
| light-flush | 0.08 | 0.77 | 0.05 | 0.09 | 1.3 |
| health | 0.35 | 1.07 | 0.24 | 0.13 | 5.9 |
| entities | 1.00 | 1.91 | 0.20 | 0.79 | 16.9 |
| game-hook | 0.00 | 0.05 | 0.00 | 0.00 | 0.1 |
| plugins | 0.04 | 0.23 | 0.00 | 0.04 | 0.8 |
| random-ticks | 0.83 | 2.12 | 0.19 | 0.63 | 14.0 |
| level-event-flush | 0.00 | 0.01 | 0.00 | 0.00 | 0.0 |
| cross-level | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| natural-spawn | 0.01 | 0.04 | 0.00 | 0.00 | 0.1 |
| block-entities | 0.14 | 0.47 | 0.09 | 0.04 | 2.3 |
| region-jobs | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| empty-time | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |

## Top 40 frames by self time
| frame | self | ms |
|---|---|---|
| `syscall` | 92.2% | 55356.00 |
| `<mc_world::bits::BitStorage>::get_nonzero_unchecked` | 0.5% | 283.00 |
| `core::intrinsics::likely` | 0.2% | 146.00 |
| `_mi_page_malloc_zero` | 0.2% | 134.00 |
| `<mc_world::container::PalettedContainer>::get_block` | 0.2% | 133.00 |
| `<core::option::Option<mc_data::block::Block> as core::cmp::PartialEq>::eq` | 0.2% | 112.00 |
| `mc_physics::collide::for_each_block_group_dyn` | 0.2% | 109.00 |
| `<mc_world::palette::Palette>::single_value` | 0.2% | 100.00 |
| `<core::option::Option<alloc::sync::Arc<mc_world::section::Section>>>::as_ref` | 0.2% | 100.00 |
| `anon+0xb5b` | 0.2% | 93.00 |
| `beichen_gameplay_world::waypoints::ignores_source::<beichen_gameplay_world::waypoints::ServerWorld>` | 0.1% | 83.00 |
| `<[u8] as core::cmp::PartialEq>::eq` | 0.1% | 76.00 |
| `<beichen_world::chunk_map::ChunkMap<beichen_world::state::LoadedChunk>>::slot_via_tls::{closure#0}` | 0.1% | 70.00 |
| `<mc_world::chunk::Chunk>::section_index` | 0.1% | 63.00 |
| `core::core_arch::x86::sse2::_mm_movemask_epi8` | 0.1% | 62.00 |
| `mc_physics::collide::is_large_collision_shape::{closure#0}` | 0.1% | 52.00 |
| `<std::sync::once_lock::OnceLock<f64>>::get` | 0.1% | 48.00 |
| `libc.so.6+0x188919` | 0.1% | 47.00 |
| `<beichen_player::entity::store::PhysicsWorld as mc_physics::BlockGetter>::block_state` | 0.1% | 47.00 |
| `<beichen_world::state::World>::block_state` | 0.1% | 42.00 |
| `<core::ops::range::RangeInclusive<i32> as core::iter::range::RangeInclusiveIteratorImpl>::spec_next` | 0.1% | 40.00 |
| `beichen_state::entity_sync::viewer_changes_indexed` | 0.1% | 38.00 |
| `<beichen_state::waypoints::WaypointManager as beichen_gameplay_world::waypoints::WaypointManagerExt>::update_row_fast::<beichen_gameplay_world::waypoints::ServerWorld>` | 0.1% | 36.00 |
| `libc.so.6+0x188de6` | 0.1% | 36.00 |
| `<beichen_player::Player>::chunk_pos` | 0.1% | 36.00 |
| `beichen_mobs::mobs::parallel::is_serial_residual_mob` | 0.1% | 35.00 |
| `<hashbrown::raw::RawTableInner>::probe_seq` | 0.1% | 33.00 |
| `mi_free` | 0.1% | 32.00 |
| `<i32 as core::cmp::PartialOrd>::lt` | 0.1% | 32.00 |
| `<core::option::Option<mc_protocol::item::ItemStack>>::as_ref` | 0.1% | 31.00 |
| `<mc_world::bits::BitStorage>::cell_and_bit` | 0.0% | 29.00 |
| `mc_physics::fluid::fluid_height_impl` | 0.0% | 28.00 |
| `write` | 0.0% | 28.00 |
| `<beichen_server::server::Server>::snapshot_tracked` | 0.0% | 27.00 |
| `<beichen_menu::RemoteSlot>::matches_stack` | 0.0% | 27.00 |
| `mi_theap_umalloc` | 0.0% | 27.00 |
| `<mc_data::block::BlockState>::block` | 0.0% | 25.00 |
| `<mc_world::chunk::Chunk>::get_block` | 0.0% | 24.00 |
| `<mc_world::light::layer::LightData>::exists` | 0.0% | 24.00 |
| `<mc_world::light::layer::LightData>::get_index` | 0.0% | 24.00 |

## Plugins
| plugin | calls | guest cpu ms | guest wall ms | host ms |
|---|---|---|---|---|
| bench_tick_batch | 1201 | 27.65 | 23.90 | 18.89 |
|  ↳ entry `tick-batch` | 1201 | 23.90 | | |

## Slowest ticks
| tick | wall ms | cpu ms | runq ms | blocked ms | dominant | top stack |
|---|---|---|---|---|---|---|
| 43 | 61.46 | 63.85 | 0.00 | 0.00 | player-tick | — |

## Threads
| thread | tid | samples | % |
|---|---|---|---|
| tick | 2490 | 60036 | 100.0 |
