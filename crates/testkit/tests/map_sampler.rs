//! The held-map sampler end to end (`MapItem.update`, `MapItem`): the colour
//! bytes follow the blocks under the holder, the dirty rectangle reaches the client
//! (`ServerPlayer.synchronizeSpecialItemUpdates`, `ServerPlayer`), and the
//! client's copy converges to the server's.
//!
//! Fixture: the platform of `setup_platform` (stone at y=200, air above), recoloured to
//! sand over `-15..=15`. The holder stands at `(2.5, 201, -2.5)`, so the map centred at
//! `(0, 0)` (`createFresh`, `MapItemSavedData`) puts the holder's pixel at
//! `(66, 61)` (`Mth.floor(x - centerX) / scale + 64`, `MapItem`), over block
//! column `(2, -3)`.
//!
//! Timing: the 128x128 map covers blocks `-64..=63`, i.e. chunks `-4..=3`. Those chunks
//! are loaded asynchronously, and a pixel over a chunk that is not in memory keeps its
//! colour (`render.rs` deviations). Residency is not enough: a chunk is installed
//! `Decorated`, and its post-processing replay (`postprocess.rs`, `setBlock`s of its marks)
//! runs only once its 3×3 ring is resident, so its blocks change when it promotes to
//! `Full`. So every test first pins the map area and waits until each chunk under it is
//! ticking ([`pin_map_area`]), then waits for a quiet window ([`settle`]) instead of a fixed
//! tick count. Every window ends with the client's delivery barrier ([`FakeClient::barrier`]):
//! a map packet still in the socket ferry is counted in the window that produced it, never
//! in the next one.
//!
//! Static world: the sampler resends any colour that changes, so a block in the mapped area
//! that changes on its own during a measured window would read as a sampler fault. Before any
//! chunk is pinned, [`freeze_world`] stops each source a rule can stop, and
//! [`drain_scheduled_ticks`] waits out the one no rule stops:
//! - random ticks (grass and mycelium spread and decay, leaf decay, crop, sapling, cactus,
//!   sugar cane, bamboo and kelp growth, snow and ice melt): `random_tick_speed 0`. The chunk
//!   tick runs its random-block loop and its precipitation loop `tickSpeed` times
//!   (`ticks.rs` `tick_chunk`, the `iceandsnow` loop of `ServerLevel`), so a speed
//!   of 0 runs neither.
//! - weather, which starts lightning fires and forms and melts snow and ice:
//!   `weather clear` then `advance_weather false`. With the rule off the weather state never
//!   advances, so the cleared flags hold (`ServerLevel`, `player_cmds.rs`).
//! - mob spawning, and the block edits of the mobs it brings: `spawn_mobs false`, one half of
//!   `ServerLevel.isSpawningMonsters` (`ServerLevel`).
//! - scheduled block and fluid ticks, queued by the fill and by generation's post-processing.
//!   They run at a later tick, so [`drain_scheduled_ticks`] waits until none is queued in the
//!   mapped chunks; ticks queued outside those chunks are not waited for.

use std::time::Instant;

use beichen_server::gameplay::maps;
use beichen_testkit::{FakeClient, IO_WAIT_TICKS, TestServer};
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::DataComponent;
use mc_protocol::packets::map_item::MapItemData;

const N: &str = "Sampler";
/// `MapColor.SAND` (`MapColor`, id 2) packed with `Brightness.NORMAL` (id 1):
/// `MapColor.getPackedId` = `id << 2 | brightness & 3` (`MapColor`).
const SAND_NORMAL: u8 = 2 << 2 | 1;
/// `MapColor.STONE` (`MapColor`, id 11) packed NORMAL.
const STONE_NORMAL: u8 = 11 << 2 | 1;
/// The holder's pixel (see the module doc).
const PIXEL: (i32, i32) = (66, 61);
/// Ticks in one quiet window. A full sampler pass is 16 ticks (`imgX & 15` stripes).
const WINDOW: u32 = 40;

fn boot(name: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    pin_map_area(&mut srv);
    let c = FakeClient::connect(&mut srv, name);
    srv.tp(name, 2.5, 201.0, -2.5);
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:sand");
    drain_scheduled_ticks(&mut srv);
    (srv, c)
}

/// The chunks of a centred 128-block map: blocks `-64..=63` (`MapItemSavedData.createFresh`).
const MAP_CHUNKS: std::ops::RangeInclusive<i32> = -4..=3;

/// Stops every rule-controlled source of block changes in the mapped area: weather, random
/// ticks and mob spawning (see the module doc). `weather clear` sets the weather flags, and
/// only then does `advance_weather false` freeze them (`player_cmds.rs`, `register_weather`).
fn freeze_world(srv: &mut TestServer) {
    srv.cmd("weather clear");
    srv.cmd("gamerule advance_weather false");
    srv.cmd("gamerule random_tick_speed 0");
    srv.cmd("gamerule spawn_mobs false");
}

/// Pins the chunks under a centred 128-block map: the world is frozen first (`freeze_world`),
/// `forceload` keeps the chunks loaded after their tickets expire (an unviewed chunk unloads
/// after 200 ticks, `World::tick`), `ensure_chunks` waits until they are in memory, the wait
/// then runs until each one is ticking (`Full`), and the ticks that promotion queued are
/// drained ([`drain_scheduled_ticks`]).
fn pin_map_area(srv: &mut TestServer) {
    freeze_world(srv);
    srv.cmd("forceload add -64 -64 63 63");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 4);
    srv.tick_until("map area ticking", IO_WAIT_TICKS, |s| {
        let world = &s.overworld().world;
        MAP_CHUNKS.clone().all(|x| {
            MAP_CHUNKS
                .clone()
                .all(|z| world.is_ticking(ChunkPos::new(x, z)))
        })
    });
    drain_scheduled_ticks(srv);
}

/// Ticks until no scheduled block or fluid tick is queued in the mapped chunks. Such a tick
/// runs at a later tick and can change a mapped block, so it must finish before a window
/// starts. `chunks_with_ticks` lists every chunk whose `LevelTicks` container holds a queued
/// tick. Bounded by `IO_WAIT_TICKS`: a tick that never drains fails loudly.
fn drain_scheduled_ticks(srv: &mut TestServer) {
    fn in_map_area(cp: &ChunkPos) -> bool {
        MAP_CHUNKS.contains(&cp.x) && MAP_CHUNKS.contains(&cp.z)
    }
    srv.tick_until(
        "scheduled ticks in the map area drained",
        IO_WAIT_TICKS,
        |s| {
            let ticks = &s.overworld().world_ticks;
            !ticks.blocks.chunks_with_ticks().iter().any(in_map_area)
                && !ticks.fluids.chunks_with_ticks().iter().any(in_map_area)
        },
    );
}

/// The id of the filled map in the selected hotbar slot, if any.
fn held_map_id(srv: &TestServer, name: &str) -> Option<i32> {
    let slot = srv.player(name).inventory.selected_item();
    match slot.0.as_ref()?.patch.get_named("map_id")? {
        DataComponent::MapId(id) => Some(*id),
        _ => None,
    }
}

/// Hands `name` one filled map in the main hand. Using the last empty map fills the hand
/// (`EmptyMapItem`), and the map is centred on the holder (`MapItem.create`).
fn hold_filled_map(srv: &mut TestServer, c: &mut FakeClient, name: &str) -> i32 {
    srv.give(name, "map", 1);
    c.hold(srv, "map");
    c.barrier(srv);
    c.use_item(srv, 0);
    c.barrier(srv);
    held_map_id(srv, name).expect("the main hand holds a filled map")
}

/// Ticks until one full window passes with no map packet: the sampler has then finished
/// every pending colour change. Each window is closed by the delivery barrier, so every map
/// packet the server produced is in the journal before the count. Bounded, so a sampler that
/// never settles fails loudly.
fn settle(srv: &mut TestServer, c: &mut FakeClient) {
    c.barrier(srv);
    let mut seen = c.all::<MapItemData>().len();
    for _ in 0..50 {
        srv.tick_n(WINDOW);
        c.barrier(srv);
        let now = c.all::<MapItemData>().len();
        if now == seen {
            return;
        }
        seen = now;
    }
    panic!("the held map never went quiet");
}

/// The client's copy of map `id`: every colour patch it has received, replayed in order.
fn client_colors(c: &FakeClient, id: i32) -> Vec<u8> {
    let mut colors = vec![0u8; 128 * 128];
    for pkt in c.all::<MapItemData>() {
        if pkt.map_id != id {
            continue;
        }
        if let Some(p) = pkt.color_patch {
            let (w, h) = (p.width as usize, p.height as usize);
            for y in 0..h {
                for x in 0..w {
                    let at = (p.start_x as usize + x) + (p.start_y as usize + y) * 128;
                    colors[at] = p.colors[x + y * w];
                }
            }
        }
    }
    colors
}

fn server_colors(srv: &mut TestServer, id: i32) -> Vec<u8> {
    maps::data(&mut srv.server, id).expect("map data").colors.clone()
}

#[test]
fn held_map_pixel_is_the_packed_colour_of_the_block_below() {
    let (mut srv, mut c) = boot(N);
    let id = hold_filled_map(&mut srv, &mut c, N);
    settle(&mut srv, &mut c);

    let d = maps::data(&mut srv.server, id).expect("map data");
    assert_eq!((d.x_center, d.z_center), (0, 0), "centred on the holder's cell");
    assert_eq!(d.color(PIXEL.0, PIXEL.1), SAND_NORMAL, "sand under the holder, flat: NORMAL");
    let server = d.colors.clone();
    assert_eq!(client_colors(&c, id), server, "the client's copy converged to the server's");
}

#[test]
fn dirty_rectangle_goes_quiet_once_the_colours_converge() {
    let (mut srv, mut c) = boot(N);
    let id = hold_filled_map(&mut srv, &mut c, N);
    settle(&mut srv, &mut c);
    let converged = c.all::<MapItemData>().len();
    assert!(converged > 0, "the first update sends the whole map");

    srv.tick_n(WINDOW);
    c.barrier(&mut srv);
    assert_eq!(
        c.all::<MapItemData>().len(),
        converged,
        "an unchanged world sends no map packet"
    );
    assert_eq!(client_colors(&c, id), server_colors(&mut srv, id));
}

#[test]
fn a_block_change_resends_only_the_pixel_it_touches() {
    let (mut srv, mut c) = boot(N);
    let id = hold_filled_map(&mut srv, &mut c, N);
    settle(&mut srv, &mut c);
    let before = c.all::<MapItemData>().len();

    // Stone over sand, the same height: one column, one pixel, NORMAL shading.
    srv.cmd("setblock 2 200 -3 minecraft:stone");
    settle(&mut srv, &mut c);

    let fresh: Vec<MapItemData> = c.all::<MapItemData>().into_iter().skip(before).collect();
    let patches: Vec<_> = fresh.iter().filter_map(|p| p.color_patch.as_ref()).collect();
    let rects: Vec<(u8, u8, u8, u8)> =
        patches.iter().map(|p| (p.start_x, p.start_y, p.width, p.height)).collect();
    assert_eq!(patches.len(), 1, "one changed pixel, one colour patch: {rects:?}");
    assert_eq!(
        (patches[0].start_x as i32, patches[0].start_y as i32, patches[0].width, patches[0].height),
        (PIXEL.0, PIXEL.1, 1, 1),
        "the patch is the changed pixel alone"
    );
    let d = maps::data(&mut srv.server, id).expect("map data");
    assert_eq!(d.color(PIXEL.0, PIXEL.1), STONE_NORMAL);
    let server = d.colors.clone();
    assert_eq!(client_colors(&c, id), server);
}

/// Cost report (no assertion on time): ten holders on the platform, each with its own held
/// map, over a testkit tick loop; then the same loop with the maps taken out of every hand.
/// The difference is the sampler, the send path included. Prints the per holder-tick figure
/// for the performance record (TPS gate).
#[test]
fn ten_holders_sampler_cost_is_reported() {
    const HOLDERS: usize = 10;
    const TICKS: u32 = 200;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    pin_map_area(&mut srv);
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:sand");
    drain_scheduled_ticks(&mut srv);
    let names: Vec<String> = (0..HOLDERS).map(|i| format!("Holder{i:02}")).collect();
    let mut clients = Vec::new();
    for (i, name) in names.iter().enumerate() {
        clients.push(FakeClient::connect(&mut srv, name));
        // Spread across the platform so the holders' stripes and pixels differ.
        srv.tp(name, -12.5 + 2.5 * i as f64, 201.0, -12.5 + 2.5 * i as f64);
    }
    for (name, c) in names.iter().zip(clients.iter_mut()) {
        hold_filled_map(&mut srv, c, name);
    }
    // Warm up: the first updates send whole-map patches and the holders converge.
    srv.tick_n(WINDOW);
    for c in clients.iter_mut() {
        c.barrier(&mut srv);
    }

    let t0 = Instant::now();
    srv.tick_n(TICKS);
    let with_maps = t0.elapsed();

    let slots: Vec<usize> = names.iter().map(|n| srv.player(n).inventory.selected_flat()).collect();
    for (name, flat) in names.iter().zip(&slots) {
        srv.player_mut(name).inventory.remove(*flat, 1);
    }
    srv.tick_n(WINDOW);
    let t1 = Instant::now();
    srv.tick_n(TICKS);
    let without = t1.elapsed();

    let per_holder_tick = with_maps.saturating_sub(without).as_nanos() as f64
        / (TICKS as f64 * HOLDERS as f64);
    eprintln!(
        "map sampler cost, {HOLDERS} holders, {TICKS} ticks: with maps {:?}, without {:?}, \
         sampler ≈ {:.1} µs per holder-tick",
        with_maps,
        without,
        per_holder_tick / 1000.0
    );
}
