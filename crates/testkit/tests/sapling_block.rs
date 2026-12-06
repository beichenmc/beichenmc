//! `SaplingBlock` (`SaplingBlock`) —
//! random-tick growth (`randomTick`: `getMaxLocalRawBrightness(
//! pos.above()) >= 9 && random.nextInt(7) == 0` → `advanceTree`:
//! STAGE 0 → STAGE 1 with `Block.UPDATE_NONE` (260), STAGE 1 →
//! `TreeGrower.growTree`), the `BonemealableBlock` triple (
//! `isBonemealSuccess` = `nextFloat() < 0.45`), and the
//! `TreeGrower` table (`TreeGrower`): oak grows `oak`/`fancy_oak`
//!  and the 2×2 mega path (`growTree`) grows
//! `mega_spruce`/`mega_pine`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "SaplingBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Headroom for the tree canopies (the platform air stops at y 215).
    srv.cmd("fill -15 201 -15 15 240 15 minecraft:air");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

/// Drive the `BlockState.randomTick` dispatch `n` times at `pos`.
fn random_tick_n(srv: &mut TestServer, pos: BlockPos, n: u32) {
    for _ in 0..n {
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
    }
}

/// Drive `SaplingBlock.advanceTree` (`SaplingBlock`) — the
/// growth step after a random-tick/bonemeal roll succeeded.
fn advance_tree(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::blocks::misc::sapling_advance(&mut srv.server.level_ctx(level), pos, state);
}

/// Any `minecraft:oak_leaves` in the canopy box around `pos`.
fn oak_leaves_near(srv: &TestServer, pos: BlockPos) -> bool {
    (202..=225).any(|y| {
        (-5..=5).any(|x| {
            (-5..=5).any(|z| name_at(srv, BlockPos::new(pos.x + x, y, pos.z + z)) == "minecraft:oak_leaves")
        })
    })
}

#[test]
fn oak_sapling_grows_to_a_tree_within_random_ticks() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 2 201 0 minecraft:oak_sapling");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    assert_eq!(name_at(&srv, BlockPos::new(2, 201, 0)), "minecraft:oak_sapling");

    // `SaplingBlock.randomTick` (`SaplingBlock`): the 1/7 roll
    // carries STAGE 0 → 1 and then `TreeGrower.growTree`
    // (`TreeGrower`) — the trunk lands on the sapling cell.
    random_tick_n(&mut srv, BlockPos::new(2, 201, 0), 500);
    assert_eq!(
        name_at(&srv, BlockPos::new(2, 201, 0)),
        "minecraft:oak_log",
        "the trunk lands on the sapling cell"
    );
    assert!(
        oak_leaves_near(&srv, BlockPos::new(2, 201, 0)),
        "the oak canopy grew"
    );
}

#[test]
fn oak_sapling_grows_via_bonemeal() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    srv.cmd("setblock 2 201 0 minecraft:oak_sapling");
    srv.tick_n(2);

    srv.give(N, "bone_meal", 64);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");

    // `SaplingBlock.isBonemealSuccess` (`SaplingBlock`) rolls
    // `nextFloat() < 0.45` per click and `performBonemeal` runs
    // `advanceTree`; every click consumes a meal. Bounded at 30 clicks —
    // the 0.55 tail is ~1e-7 there.
    let pos = BlockPos::new(2, 201, 0);
    let mut clicks = 0;
    while name_at(&srv, pos) != "minecraft:oak_log" && clicks < 30 {
        c.place(&mut srv, pos, 1);
        c.sync(&mut srv, 4);
        clicks += 1;
    }
    assert_eq!(
        name_at(&srv, pos),
        "minecraft:oak_log",
        "bonemeal grew the oak within {clicks} clicks"
    );
    assert!(srv.count_item(N, "bone_meal") < before, "meals were consumed");
    assert!(oak_leaves_near(&srv, pos), "the oak canopy grew");
}

#[test]
fn two_by_two_spruce_saplings_grow_a_mega_tree() {
    let (mut srv, mut c) = boot();
    for (x, z) in [(2, 2), (3, 2), (2, 3), (3, 3)] {
        srv.cmd(&format!("setblock {x} 200 {z} minecraft:grass_block"));
        srv.cmd(&format!("setblock {x} 201 {z} minecraft:spruce_sapling"));
    }
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `advanceTree` twice on one sapling of the 2×2: STAGE 0 → 1, then
    // `TreeGrower.growTree`'s mega path (`TreeGrower`) finds
    // the 2×2 (`isTwoByTwoSapling`) and grows
    // `mega_spruce`/`mega_pine` from the footprint's lower corner.
    advance_tree(&mut srv, BlockPos::new(3, 201, 3));
    advance_tree(&mut srv, BlockPos::new(3, 201, 3));

    for (x, z) in [(2, 2), (3, 2), (2, 3), (3, 3)] {
        assert_eq!(
            name_at(&srv, BlockPos::new(x, 201, z)),
            "minecraft:spruce_log",
            "the giant trunk covers the whole 2×2 footprint"
        );
    }
    // `GiantTrunkPlacer` (`mega_spruce`/`mega_pine`) grows ≥ 10 blocks up.
    assert!(
        (2..=3).any(|x| (2..=3).any(|z| {
            name_at(&srv, BlockPos::new(x, 211, z)) == "minecraft:spruce_log"
        })),
        "the giant trunk reaches up"
    );
}

/// A live-grown tree next to flowers is an `oak_bees_005` tree (`TreeGrower`): its `BeehiveDecorator`
/// places a nest with probability 0.05 and then stores `2 + nextInt(2)` bees in it through
/// `ServerLevel.getBlockEntity(hivePos, BEEHIVE)` (`BeehiveDecorator`). Grow trees until one places a nest
/// and check the nest's block entity and live store hold the bees.
#[test]
fn a_live_grown_bee_tree_stores_its_bees() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    let mut found = None;
    for _ in 0..800 {
        srv.cmd("fill -8 201 -8 8 230 8 minecraft:air");
        srv.cmd("setblock 2 200 0 minecraft:grass_block");
        srv.cmd("setblock 3 200 0 minecraft:grass_block");
        srv.cmd("setblock 3 201 0 minecraft:poppy");
        srv.cmd("setblock 2 201 0 minecraft:oak_sapling");
        advance_tree(&mut srv, pos);
        advance_tree(&mut srv, pos);
        found = (-8..=8)
            .flat_map(|x| (201..=230).flat_map(move |y| (-8..=8).map(move |z| BlockPos::new(x, y, z))))
            .find(|p| name_at(&srv, *p) == "minecraft:bee_nest");
        if found.is_some() {
            break;
        }
    }
    let nest = found.expect("a bee tree placed its nest within 800 growths");
    let world = &srv.server.overworld().world;
    let tag = world.live_block_entity(nest).expect("the nest has a block entity").into_owned();
    let bees = tag.get_list("bees").expect("the nest stores its occupants");
    assert!((2..=3).contains(&bees.len()), "2 + nextInt(2) bees, got {}", bees.len());
    assert_eq!(world.beehive(nest).map(|h| h.stored.len()), Some(bees.len()), "the live store holds them too");
}

fn block_state(name: &str) -> mc_data::block::BlockState {
    mc_data::block::Block::from_name(name).expect("block").default_state()
}

/// A block entity staged by `LiveLevel::block_entity_nbt_mut` must not corrupt the world when the same level then
/// replaces the block: the cell ends as stone with NO block entity (no ghost), and an unwinding-free drop flushes.
#[test]
fn a_staged_block_entity_edit_never_leaves_a_ghost_after_the_block_is_replaced() {
    use mc_worldgen::feature::FeatureLevel;
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 4);
    let level = srv.server.overworld().id;
    {
        let mut ctx = srv.server.level_ctx(level);
        let mut live = beichen_server::gameplay::live_features::LiveLevel::new(&mut ctx);
        assert!(live.set_block(pos, block_state("minecraft:bee_nest"), 3));
        live.block_entity_nbt_mut(pos).expect("a nest owns a block entity").put_str("probe_a", "staged");
        assert!(live.set_block(pos, block_state("minecraft:stone"), 3));
    }
    let world = &srv.server.overworld().world;
    assert_eq!(name_at(&srv, pos), "minecraft:stone");
    assert!(world.block_entity(pos).is_none(), "no ghost block entity under a stone block");
    assert!(world.live_block_entity(pos).is_none());
}

/// Other block-entity accessors on the same level see the staged edit and never overwrite it with a stale clone:
/// a `merge_block_entity_nbt` after a staged edit keeps both writes, and `block_entity_nbt` reads the staged copy.
#[test]
fn other_block_entity_accessors_see_the_staged_edit() {
    use mc_worldgen::feature::FeatureLevel;
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 6);
    let level = srv.server.overworld().id;
    {
        let mut ctx = srv.server.level_ctx(level);
        let mut live = beichen_server::gameplay::live_features::LiveLevel::new(&mut ctx);
        assert!(live.set_block(pos, block_state("minecraft:bee_nest"), 3));
        live.block_entity_nbt_mut(pos).unwrap().put_str("probe_a", "staged");
        assert_eq!(live.block_entity_nbt(pos).and_then(|t| t.get_str("probe_a").map(str::to_string)), Some("staged".into()));
        let mut extra = mc_nbt::Compound::new();
        extra.put_str("probe_b", "merged");
        live.merge_block_entity_nbt(pos, &extra);
    }
    let tag = srv.server.overworld().world.live_block_entity(pos).expect("block entity").into_owned();
    assert_eq!(tag.get_str("probe_a"), Some("staged"), "the staged edit survives the merge");
    assert_eq!(tag.get_str("probe_b"), Some("merged"), "the merge survives the drop flush");
}
