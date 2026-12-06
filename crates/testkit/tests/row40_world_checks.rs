//! Row 40 headless checks (old-client reports: book pages as red glyphs, cocoa upside
//! down, leaves decaying fast). Podzol and water holes need world-generation diffs
//! (`cargo xtask worldgen-diff`) and are not covered here.
//!
//! * Books: the component bytes a written book carries after it is opened on the server
//!   (`gameplay/book.rs` `resolve_for_item`) and after a disk load (`items_nbt.rs`
//!   `filterable_from_nbt`, the row-7 fix). Both must be the vanilla 26.3
//!   `WrittenBookContent` layout (WrittenBookContent, Filterable).
//! * Cocoa: a `CocoaDecorator` pod (CocoaDecorator) placed on a jungle trunk
//!   faces the log it hangs on. The block-state ids are checked in
//!   `crates/data/tests/cocoa_block_states.rs`.
//! * Leaves: the canopy of a cut tree decays at the vanilla random-tick rate
//!   (`LeavesBlock.randomTick`; `tickChunk` picks 3 positions per section per tick at
//!   `randomTickSpeed` 3), and persistent leaves never decay.

use std::collections::HashMap;
use std::sync::Arc;

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt::stack_from_be;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_nbt::{snbt, Tag};
use mc_protocol::item::{component_id, DataComponent, Filterable, WrittenBookContent};
use mc_protocol::text::{Text, TextContent};
use mc_random::RandomSource;
use mc_worldgen::biome_source::biome_climates;
use mc_worldgen::feature::registry;
use mc_worldgen::feature::tree::decorators::{TreeDecorator, TreeDecoratorContext};
use mc_worldgen::feature::{FeatureLevel, FluidState, HeightmapType, WorldgenContext};

const N: &str = "RowFortyBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// The value bytes a component has on the wire (`DataComponent::encode_typed`).
fn component_bytes(name: &str, c: &DataComponent) -> Vec<u8> {
    let mut out = Vec::new();
    c.encode_typed(component_id(name).expect("component id"), &mut out);
    out
}

/// A written book opened by the player is resolved on the server (`openItemGui`,
/// `ServerPlayer`): the pages reach the client as resolved components.
#[test]
fn book_resolved_on_open_has_vanilla_component_bytes() {
    let (mut srv, mut c) = boot();
    srv.give(N, "written_book", 1);
    let flat = c.hold(&mut srv, "written_book") as usize;
    c.sync(&mut srv, 2);
    {
        let stack = srv.player_mut(N).inventory.slots[flat].0.as_mut().expect("given written book");
        stack.patch.set_named(
            "written_book_content",
            DataComponent::WrittenBookContent(WrittenBookContent {
                title: Filterable::raw("T".to_string()),
                author: "A".to_string(),
                generation: 0,
                pages: vec![
                    Filterable::raw(Text::literal("hi")),
                    Filterable::raw(Text {
                        content: TextContent::Score {
                            name: N.to_string(),
                            objective: "obj".into(),
                            value: None,
                        },
                        style: Default::default(),
                        extra: vec![],
                    }),
                ],
                resolved: false,
            }),
        );
    }
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 4);

    let stack = srv.player(N).inventory.slots[flat].0.clone().expect("book stack");
    let content = stack.patch.get_named("written_book_content").expect("book content");
    assert!(
        matches!(content, DataComponent::WrittenBookContent(w) if w.resolved),
        "opening the book resolves it"
    );
    assert_eq!(
        component_bytes("written_book_content", content),
        [
            0x01, 0x54, 0x00, // title raw "T", no filtered
            0x01, 0x41, // author "A"
            0x00, // generation 0
            0x02, // two pages
            0x08, 0x00, 0x02, 0x68, 0x69, 0x00, // literal "hi", no filtered
            0x08, 0x00, 0x00, 0x00, // score resolves to the empty component (no objectives), no filtered
            0x01, // resolved
        ]
    );
}

/// A book loaded from disk (`items_nbt.rs` `stack_from_be`). Vanilla writes every page through
/// `Filterable.codec` (Filterable): the full record `{raw, filtered?}` or a bare component.
/// Before the row-7 fix the record itself became the page component, which clients fail to decode.
#[test]
fn book_loaded_from_disk_has_vanilla_component_bytes() {
    let entry = snbt::parse_compound(
        r#"{Slot:3,id:"minecraft:written_book",count:1,components:{"minecraft:written_book_content":{title:{raw:"T"},author:"A",generation:0,resolved:1b,pages:[{raw:"hi",filtered:"HI"},"bare",{raw:"hi"}]}}}"#,
    )
    .expect("book snbt");
    let (slot, stack) = stack_from_be(&Tag::Compound(entry)).expect("book entry");
    assert_eq!(slot, 3);
    let content = stack.patch.get_named("written_book_content").expect("book content");
    assert_eq!(
        component_bytes("written_book_content", content),
        [
            0x01, 0x54, 0x00, // title raw "T", no filtered
            0x01, 0x41, // author "A"
            0x00, // generation 0
            0x03, // three pages
            0x08, 0x00, 0x02, 0x68, 0x69, 0x01, 0x08, 0x00, 0x02, 0x48, 0x49, // {raw "hi", filtered "HI"}
            0x08, 0x00, 0x04, 0x62, 0x61, 0x72, 0x65, 0x00, // bare "bare", no filtered
            0x08, 0x00, 0x02, 0x68, 0x69, 0x00, // {raw "hi"}, no filtered
            0x01, // resolved
        ]
    );
}

/// A `FeatureLevel` backed by a map: every cell not written is air.
#[derive(Default)]
struct MapLevel {
    blocks: HashMap<BlockPos, BlockState>,
}

impl FeatureLevel for MapLevel {
    fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.blocks.get(&pos).copied().unwrap_or(BlockState::AIR)
    }
    fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
        FluidState::EMPTY
    }
    fn set_block(&mut self, pos: BlockPos, state: BlockState, _flags: i32) -> bool {
        self.blocks.insert(pos, state);
        true
    }
    fn ensure_can_write(&self, _pos: BlockPos) -> bool {
        true
    }
    fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
        64
    }
    fn min_y(&self) -> i32 {
        -64
    }
    fn height(&self) -> i32 {
        384
    }
    fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
    fn get_biome(&self, _pos: BlockPos) -> u16 {
        0
    }
}

/// `CocoaDecorator.place` (CocoaDecorator): a pod goes on the cell next to a log, on
/// the side opposite the chosen direction, with `FACING` = that direction, so `FACING` points at
/// the log it hangs on. Only logs within two blocks of the lowest one get pods.
#[test]
fn jungle_tree_cocoa_faces_the_log_it_hangs_on() {
    let log = Block::from_name("minecraft:jungle_log").expect("jungle_log").default_state();
    let worldgen = WorldgenContext {
        min_y: -64,
        gen_depth: 384,
        sea_level: 63,
        seed: 0,
        use_legacy_random: false,
        climates: Arc::from(biome_climates()),
    };
    let registry = registry::registry();
    let logs: Vec<BlockPos> = (0..4).map(|y| BlockPos::new(0, y, 0)).collect();

    let mut pods = 0usize;
    for seed in 0..300i64 {
        let mut level = MapLevel::default();
        for pos in &logs {
            level.blocks.insert(*pos, log);
        }
        let mut random = RandomSource::create(seed);
        {
            let mut context = TreeDecoratorContext {
                level: &mut level,
                random: &mut random,
                logs: logs.clone(),
                leaves: Vec::new(),
                roots: Vec::new(),
                decorations: Vec::new(),
                flags: 19,
                worldgen: &worldgen,
                registry,
            };
            TreeDecorator::Cocoa { probability: 1.0 }.place(&mut context);
        }

        for (pos, state) in &level.blocks {
            if state.block().name() != "minecraft:cocoa" {
                continue;
            }
            pods += 1;
            let facing = state.property("facing").expect("cocoa facing");
            let (dx, dz) = match facing {
                "north" => (0, -1),
                "south" => (0, 1),
                "west" => (-1, 0),
                "east" => (1, 0),
                other => panic!("cocoa facing {other}"),
            };
            let age: u32 = state.property("age").and_then(|a| a.parse().ok()).expect("cocoa age");
            assert!(age <= 2, "cocoa age {age} at {pos:?}");
            assert!((0..=2).contains(&pos.y), "pod {pos:?} sits within two blocks of the lowest log");
            let support = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
            assert_eq!(
                level.blocks.get(&support).copied(),
                Some(log),
                "cocoa at {pos:?} faces {facing}, which is not a log"
            );
        }
    }
    assert!(pods >= 300, "the decorator placed too few pods to judge ({pods})");
}

const TREE_X: i32 = 10;
const TREE_Z: i32 = 10;
const TRUNK_BOTTOM: i32 = 202;
const TRUNK_TOP: i32 = 206;
/// Canopy leaves sit at Manhattan distance 1..=CANOPY_REACH from the trunk, inside the
/// six-step reach of a log (`LeavesBlock.getDistanceAt`), so none decays while the trunk stands.
const CANOPY_REACH: i32 = 4;
/// Persistent leaves and the lone test leaf sit above the canopy, clear of it.
const LONE_Y: i32 = 212;

/// Canopy cells with their distance to the trunk, all within reach.
fn canopy_cells() -> Vec<(BlockPos, u32)> {
    let mut cells = Vec::new();
    for y in (TRUNK_BOTTOM - 1)..=(TRUNK_TOP + 3) {
        let gap = (TRUNK_BOTTOM - y).max(y - TRUNK_TOP).max(0);
        for x in (TREE_X - CANOPY_REACH)..=(TREE_X + CANOPY_REACH) {
            for z in (TREE_Z - CANOPY_REACH)..=(TREE_Z + CANOPY_REACH) {
                let distance = (x - TREE_X).abs() + (z - TREE_Z).abs() + gap;
                if (1..=CANOPY_REACH).contains(&distance) {
                    cells.push((BlockPos::new(x, y, z), distance as u32));
                }
            }
        }
    }
    cells
}

/// Persistent leaves, all at distance 7 with no log anywhere near them.
fn lone_positions() -> Vec<BlockPos> {
    (0..5).flat_map(|x| (2..6).map(move |z| BlockPos::new(x, LONE_Y, z))).collect()
}

/// The `distance` of the oak leaf at `pos`, or `None` when no leaf is there.
fn leaf_distance(srv: &TestServer, pos: BlockPos) -> Option<u32> {
    let state = srv.server.overworld().world.block_state(pos);
    if state.block().name() != "minecraft:oak_leaves" {
        return None;
    }
    state.property("distance").and_then(|d| d.parse::<u32>().ok())
}

fn alive(srv: &TestServer, cells: &[BlockPos]) -> Vec<BlockPos> {
    cells.iter().copied().filter(|p| leaf_distance(srv, *p).is_some()).collect()
}

/// One leaf survives `ticks` random ticks with probability `(1 - 1/4096)^(3 * ticks)`: each tick draws
/// 3 uniform positions from the section's 4096 blocks (`tickChunk`), so the mean life of a leaf is
/// 4096 / 3 ≈ 1365 ticks. Survivors are binomial; the tolerance is 4 sigma.
fn assert_survivors(alive: usize, k0: usize, ticks: u32) {
    let p = (1.0 - 1.0 / 4096.0_f64).powf(3.0 * f64::from(ticks));
    let mean = k0 as f64 * p;
    let sigma = (k0 as f64 * p * (1.0 - p)).sqrt();
    let tolerance = 4.0 * sigma;
    let diff = (alive as f64 - mean).abs();
    assert!(
        diff <= tolerance,
        "after {ticks} ticks {alive} of {k0} leaves survive; expected {mean:.1} ± {tolerance:.1}"
    );
}

/// One random tick at `pos`, dispatched as `ServerLevel` does for a picked block.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// A cut tree's canopy decays at the vanilla rate (mean life 1365 ticks per leaf at
/// `randomTickSpeed` 3), and persistent leaves in the same world never decay.
#[test]
fn cut_tree_canopy_decays_at_the_vanilla_random_tick_rate() {
    let (mut srv, _c) = boot();
    // Random ticks wait until the placed canopy has settled: a leaf's distance is recomputed from its neighbours as each
    // neighbour is placed, so a leaf can be briefly stale (even at distance 7) while the rest of the canopy goes in,
    // and a random tick that lands on it in that window decays it. The settle ticks run with random ticks off.
    srv.cmd("gamerule random_tick_speed 0");
    // Only random ticks may remove a leaf here: no natural spawns (a mob or a creeper
    // blast near the canopy is not part of the decay rate under test).
    srv.cmd("gamerule spawn_mobs false");

    for y in TRUNK_BOTTOM..=TRUNK_TOP {
        srv.cmd(&format!("setblock {TREE_X} {y} {TREE_Z} minecraft:oak_log[axis=y]"));
    }
    let canopy = canopy_cells();
    for (pos, distance) in &canopy {
        srv.cmd(&format!(
            "setblock {} {} {} minecraft:oak_leaves[distance={distance},persistent=false]",
            pos.x, pos.y, pos.z
        ));
    }
    let lone = lone_positions();
    for pos in &lone {
        srv.cmd(&format!(
            "setblock {} {} {} minecraft:oak_leaves[distance=7,persistent=true]",
            pos.x, pos.y, pos.z
        ));
    }
    let canopy_positions: Vec<BlockPos> = canopy.iter().map(|(pos, _)| *pos).collect();
    assert_eq!(alive(&srv, &canopy_positions).len(), canopy.len(), "every canopy leaf was placed");
    assert_eq!(alive(&srv, &lone).len(), lone.len(), "every persistent leaf was placed");

    // Settle the canopy's neighbour updates with random ticks off, then turn the random tick rate on.
    srv.tick_n(5);
    srv.cmd("gamerule random_tick_speed 3");
    // While the trunk stands every leaf is in reach, so none decays.
    srv.tick_n(5);
    assert_eq!(alive(&srv, &canopy_positions).len(), canopy.len(), "no leaf decays with its log in reach");

    // Cut the trunk: each removed log updates its neighbours, and the canopy recomputes its distance
    // down to 7 (no log left in reach).
    for y in TRUNK_BOTTOM..=TRUNK_TOP {
        srv.cmd(&format!("setblock {TREE_X} {y} {TREE_Z} minecraft:air"));
    }
    let mut settled = false;
    for _ in 0..400 {
        let all_seven = canopy_positions
            .iter()
            .filter_map(|pos| leaf_distance(&srv, *pos))
            .all(|distance| distance == 7);
        if all_seven {
            settled = true;
            break;
        }
        srv.tick_n(1);
    }
    assert!(settled, "canopy distances did not settle to 7 after the cut");

    // Every survivor now sits at distance 7 and is decaying: count from here.
    let k0 = alive(&srv, &canopy_positions).len();
    assert!(k0 > 200, "enough canopy leaves survive the settle window to measure ({k0})");
    srv.tick_n(683);
    assert_survivors(alive(&srv, &canopy_positions).len(), k0, 683);
    srv.tick_n(682);
    assert_survivors(alive(&srv, &canopy_positions).len(), k0, 1365);

    assert_eq!(alive(&srv, &lone).len(), lone.len(), "persistent leaves survive 1365 ticks");
}

/// A distance-7 non-persistent leaf decays on its next random tick; a persistent one never does.
#[test]
fn distance_seven_leaf_decays_on_its_random_tick_persistent_never_does() {
    let (mut srv, _c) = boot();

    let lone = BlockPos::new(8, LONE_Y, 0);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:oak_leaves[distance=7,persistent=false]",
        lone.x, lone.y, lone.z
    ));
    assert_eq!(leaf_distance(&srv, lone), Some(7));
    random_tick(&mut srv, lone);
    assert!(
        srv.server.overworld().world.block_state(lone).is_air(),
        "a distance-7 leaf decays on its random tick (LeavesBlock.randomTick)"
    );

    let persistent = BlockPos::new(0, LONE_Y, 0);
    srv.cmd(&format!(
        "setblock {} {} {} minecraft:oak_leaves[distance=7,persistent=true]",
        persistent.x, persistent.y, persistent.z
    ));
    for _ in 0..1000 {
        random_tick(&mut srv, persistent);
    }
    assert_eq!(leaf_distance(&srv, persistent), Some(7), "a persistent leaf survives 1000 random ticks");
}
