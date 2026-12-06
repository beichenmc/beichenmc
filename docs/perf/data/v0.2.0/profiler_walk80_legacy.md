# Profile profiler-20261206-012945-8d3-0
server= mc=26.3 base=beichenmc sha=unknown
started=2026-12-06T01:29:45Z duration=60040ms interval=1000us threads=tick only_ticks_over_ms=off symbols=dwarf rss=679MB
host=AMD Ryzen 9 5900XT 16-Core Processor (8 cores, 22015MB) players=80 entities=436 chunks=957 vd=6 sd=6
plugins=[bench_move_legacy]

## Findings
- phase `events` = 31.5% of tick time
- frame `syscall` = 90.8% self time

## MSPT
min=5.17 median=6.44 p95=7.89 p99=9.32 max=14.57 mean=6.59 | tps s1=20.00 s5=20.00 m1=20.00

## Phases (wall avg | wall max | cpu avg | blocked avg | % of tick)
| phase | wall avg ms | wall max ms | cpu avg ms | blocked avg ms | % |
|---|---|---|---|---|---|
| events | 2.19 | 3.80 | 1.52 | 0.52 | 31.5 |
| chunk-io | 0.05 | 2.54 | 0.03 | 0.11 | 0.7 |
| world-border | 0.02 | 0.12 | 0.02 | 0.01 | 0.3 |
| player-tick | 0.51 | 1.66 | 0.35 | 0.39 | 7.3 |
| entity-sync | 1.01 | 2.11 | 0.39 | 0.60 | 14.6 |
| world-housekeeping | 0.02 | 0.29 | 0.02 | 0.01 | 0.3 |
| world-ticks | 0.10 | 1.19 | 0.07 | 0.30 | 1.4 |
| block-updates | 0.01 | 0.15 | 0.01 | 0.02 | 0.2 |
| light-flush | 0.08 | 6.52 | 0.06 | 0.09 | 1.2 |
| health | 0.35 | 0.76 | 0.24 | 0.11 | 5.0 |
| entities | 1.06 | 1.97 | 0.22 | 0.79 | 15.2 |
| game-hook | 0.00 | 0.04 | 0.00 | 0.00 | 0.0 |
| plugins | 0.49 | 0.86 | 0.00 | 0.36 | 7.1 |
| random-ticks | 0.87 | 5.29 | 0.21 | 0.63 | 12.6 |
| level-event-flush | 0.00 | 0.03 | 0.00 | 0.00 | 0.0 |
| cross-level | 0.00 | 0.02 | 0.00 | 0.00 | 0.0 |
| natural-spawn | 0.01 | 0.06 | 0.01 | 0.00 | 0.1 |
| block-entities | 0.15 | 0.42 | 0.10 | 0.04 | 2.1 |
| region-jobs | 0.00 | 0.02 | 0.00 | 0.00 | 0.0 |
| empty-time | 0.00 | 0.02 | 0.00 | 0.00 | 0.0 |

## Top 40 frames by self time
| frame | self | ms |
|---|---|---|
| `syscall` | 90.8% | 54507.00 |
| `anon+0xb5b` | 1.2% | 740.00 |
| `<mc_world::bits::BitStorage>::get_nonzero_unchecked` | 0.5% | 290.00 |
| `<mc_world::container::PalettedContainer>::get_block` | 0.3% | 155.00 |
| `core::intrinsics::likely` | 0.2% | 138.00 |
| `mc_physics::collide::for_each_block_group_dyn` | 0.2% | 120.00 |
| `<core::option::Option<mc_data::block::Block> as core::cmp::PartialEq>::eq` | 0.2% | 115.00 |
| `_mi_page_malloc_zero` | 0.2% | 93.00 |
| `<mc_world::palette::Palette>::single_value` | 0.2% | 91.00 |
| `beichen_gameplay_world::waypoints::ignores_source::<beichen_gameplay_world::waypoints::ServerWorld>` | 0.1% | 82.00 |
| `<beichen_world::chunk_map::ChunkMap<beichen_world::state::LoadedChunk>>::slot_via_tls::{closure#0}` | 0.1% | 78.00 |
| `<core::option::Option<alloc::sync::Arc<mc_world::section::Section>>>::as_ref` | 0.1% | 73.00 |
| `core::core_arch::x86::sse2::_mm_movemask_epi8` | 0.1% | 70.00 |
| `<[u8] as core::cmp::PartialEq>::eq` | 0.1% | 66.00 |
| `<std::sync::once_lock::OnceLock<f64>>::get` | 0.1% | 57.00 |
| `<core::ops::range::RangeInclusive<i32> as core::iter::range::RangeInclusiveIteratorImpl>::spec_next` | 0.1% | 47.00 |
| `<i32 as core::cmp::PartialOrd>::lt` | 0.1% | 45.00 |
| `<beichen_world::state::World>::block_state` | 0.1% | 44.00 |
| `libc.so.6+0x188919` | 0.1% | 43.00 |
| `<beichen_player::entity::store::PhysicsWorld as mc_physics::BlockGetter>::block_state` | 0.1% | 42.00 |
| `beichen_state::entity_sync::viewer_changes_indexed` | 0.1% | 41.00 |
| `<mc_world::chunk::Chunk>::section_index` | 0.1% | 41.00 |
| `<beichen_player::Player>::chunk_pos` | 0.1% | 40.00 |
| `<beichen_state::waypoints::WaypointManager as beichen_gameplay_world::waypoints::WaypointManagerExt>::update_row_fast::<beichen_gameplay_world::waypoints::ServerWorld>` | 0.1% | 39.00 |
| `<beichen_server::server::Server>::snap_entity` | 0.1% | 39.00 |
| `<beichen_menu::RemoteSlot>::matches_stack` | 0.1% | 39.00 |
| `<mc_world::bits::BitStorage>::cell_and_bit` | 0.1% | 37.00 |
| `<core::option::Option<mc_protocol::item::ItemStack>>::as_ref` | 0.1% | 34.00 |
| `mc_physics::fluid::fluid_height_impl` | 0.1% | 32.00 |
| `<mc_world::chunk::Chunk>::get_block` | 0.0% | 30.00 |
| `write` | 0.0% | 29.00 |
| `<hashbrown::raw::RawTableInner>::probe_seq` | 0.0% | 27.00 |
| `<i32 as core::cmp::PartialOrd>::__chaining_lt` | 0.0% | 27.00 |
| `<mc_world::light::layer::LightData>::get_index` | 0.0% | 26.00 |
| `mc_physics::collide::is_large_collision_shape::{closure#0}` | 0.0% | 26.00 |
| `<u8 as core::slice::cmp::SlicePartialEq<u8>>::equal_same_length` | 0.0% | 26.00 |
| `beichen_mobs::mobs::parallel::is_serial_residual_mob` | 0.0% | 26.00 |
| `<parking_lot::raw_mutex::RawMutex as lock_api::mutex::RawMutex>::lock` | 0.0% | 25.00 |
| `<hashbrown::control::tag::Tag>::full` | 0.0% | 23.00 |
| `<mc_world::chunk::HeightRange>::contains_y` | 0.0% | 21.00 |

## Plugins
| plugin | calls | guest cpu ms | guest wall ms | host ms |
|---|---|---|---|---|
| bench_move_legacy | 182307 | 299.49 | 270.07 | 65.57 |
|  ↳ entry `event:EventKind::ClientTickEnd` | 98644 | 144.00 | | |
|  ↳ entry `event:EventKind::PlayerMove` | 83663 | 126.07 | | |

## Threads
| thread | tid | samples | % |
|---|---|---|---|
| tick | 2288 | 60033 | 100.0 |
