//! Items whose `BlockItem` places a **differently named** block — `Item.BY_BLOCK`
//! (`BlockItem`'s constructor), which `Items`
//! `createBlockItemWithCustomItemName` fills for the seeds and plants:
//!
//! - `minecraft:glow_berries` → `minecraft:cave_vines` (`Items`);
//! - `minecraft:sweet_berries` → `minecraft:sweet_berry_bush`;
//! - `minecraft:string` → `minecraft:tripwire`;
//! - `minecraft:redstone` → `minecraft:redstone_wire`.
//!
//! The seeded family was covered by a hand-written alias table that listed only some
//! of them (`block_for_item`), so these four clicks found no block and vanished. The
//! placement state each one needs is vanilla's own: `GrowingPlantBlock.getStateForPlacement`
//! for the cave vine head/body and `TripWireBlock.getStateForPlacement` for the wire's
//! connection flags.

use beichen_player::GAMEMODE_SURVIVAL;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{dir, place};
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "PlaceBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    (srv, c)
}

fn set(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let state = Block::from_name(name).expect(name).default_state();
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

/// Click `face` of `pos` with the held item and settle the tick.
fn click(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos, face: u8, cursor_y: f64) {
    c.place_at(srv, pos, face, Vec3 { x: 0.5, y: cursor_y, z: 0.5 });
    c.sync(srv, 2);
}

/// `Items.GLOW_BERRIES` is a `BlockItem` over `Blocks.CAVE_VINES`
/// (`Items`), whose growth direction is DOWN
/// (`CaveVinesBlock`): clicking a ceiling hangs the head under it with
/// `AGE = random.nextInt(25)` (`GrowingPlantHeadBlock`) and `BERRIES`
/// false (placement never sets a berry, `CaveVinesBlock`).
#[test]
fn glow_berries_hang_a_cave_vine_under_the_clicked_ceiling() {
    let (mut srv, mut c) = boot();
    let ceiling = BlockPos::new(2, 202, 0);
    set(&mut srv, ceiling, "minecraft:stone");
    srv.give(N, "glow_berries", 4);
    c.hold(&mut srv, "glow_berries");
    click(&mut srv, &mut c, ceiling, dir::DOWN, 0.0);

    let hung = BlockPos::new(2, 201, 0);
    let state = at(&srv, hung);
    assert_eq!(state.block().name(), "minecraft:cave_vines", "glow berries place a cave vine head");
    assert_eq!(state.property("berries"), Some("false"), "a placed vine carries no berries");
    let age: u32 = state.property("age").and_then(|a| a.parse().ok()).expect("the head has an age");
    assert!(age < 25, "`GrowingPlantHeadBlock.getStateForPlacement` draws nextInt(25), got {age}");
    assert_eq!(srv.count_item(N, "glow_berries"), 3, "one berry is consumed");
}

/// `GrowingPlantBlock.getStateForPlacement` (`GrowingPlantBlock`): when the
/// cell in the growth direction already holds a cave vine, the click places the **body**
/// (`minecraft:cave_vines_plant`) instead of a second head.
#[test]
fn a_glow_berry_below_an_existing_vine_places_the_body() {
    let (mut srv, mut c) = boot();
    let ceiling = BlockPos::new(2, 202, 0);
    set(&mut srv, ceiling, "minecraft:stone");
    // The clicked ceiling at y=202 puts the plant at y=201; the cell in the growth
    // direction (DOWN) from it is y=200, so the vine goes there.
    set(&mut srv, BlockPos::new(2, 200, 0), "minecraft:cave_vines");
    srv.give(N, "glow_berries", 4);
    c.hold(&mut srv, "glow_berries");
    click(&mut srv, &mut c, ceiling, dir::DOWN, 0.0);

    assert_eq!(
        at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:cave_vines_plant",
        "the placed cell with a vine in its growth direction becomes the body"
    );
}

/// `Items.STRING` is `createBlockItemWithCustomItemName(Blocks.TRIPWIRE)`
/// (`Items`): the click lays string as a tripwire, with
/// `TripWireBlock.getStateForPlacement`'s connection flags from the four horizontal
/// neighbours.
#[test]
fn string_lays_a_tripwire() {
    let (mut srv, mut c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    set(&mut srv, floor, "minecraft:stone");
    srv.give(N, "string", 4);
    c.hold(&mut srv, "string");
    click(&mut srv, &mut c, floor, dir::UP, 1.0);

    let wire = at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(wire.block().name(), "minecraft:tripwire", "string places a tripwire");
    assert_eq!(wire.property("powered"), Some("false"));
    assert_eq!(wire.property("attached"), Some("false"));
    assert_eq!(srv.count_item(N, "string"), 3, "one string is consumed");
}

/// `Items.REDSTONE` is `createBlockItemWithCustomItemName(Blocks.REDSTONE_WIRE)`
/// (`Items`): the click places redstone dust on the floor.
#[test]
fn redstone_lays_a_redstone_wire() {
    let (mut srv, mut c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    set(&mut srv, floor, "minecraft:stone");
    srv.give(N, "redstone", 4);
    c.hold(&mut srv, "redstone");
    click(&mut srv, &mut c, floor, dir::UP, 1.0);

    assert_eq!(
        at(&srv, BlockPos::new(2, 201, 0)).block().name(),
        "minecraft:redstone_wire",
        "redstone places the wire block"
    );
    assert_eq!(srv.count_item(N, "redstone"), 3, "one dust is consumed");
}

/// `Items.SWEET_BERRIES` is `createBlockItemWithCustomItemName(Blocks.SWEET_BERRY_BUSH)`
/// (`Items`): the click plants a fresh bush (`AGE` 0).
#[test]
fn sweet_berries_plant_a_bush() {
    let (mut srv, mut c) = boot();
    let soil = BlockPos::new(2, 200, 0);
    set(&mut srv, soil, "minecraft:dirt");
    srv.give(N, "sweet_berries", 4);
    c.hold(&mut srv, "sweet_berries");
    click(&mut srv, &mut c, soil, dir::UP, 1.0);

    let bush = at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(bush.block().name(), "minecraft:sweet_berry_bush", "sweet berries plant the bush");
    assert_eq!(bush.property("age"), Some("0"), "a planted bush starts at age 0");
    assert_eq!(srv.count_item(N, "sweet_berries"), 3, "one berry is consumed");
}

/// The class guard: `block_for_item` is `BlockItem.getBlock()` (`BlockItem`),
/// i.e. the item's `Item.BY_BLOCK` entry, so **every** block that has an item form must
/// resolve back to a block, and it must be a block whose own item is that item. A name
/// table misses the `createBlockItemWithCustomItemName` rows; this pins the registry
/// answer for all of them.
#[test]
fn every_block_item_resolves_to_its_block() {
    let mut checked = 0;
    for id in 0..Block::count() {
        let block = Block(id as u16);
        let Some(item) = block.item() else { continue };
        checked += 1;
        let Some(placed) = place::block_for_item(item) else {
            panic!("{} places no block: block_for_item({}) is None", item.name(), block.name());
        };
        assert_eq!(
            placed.item(),
            Some(item),
            "{} must map to a block whose item is {} (got {})",
            item.name(),
            item.name(),
            placed.name()
        );
    }
    assert!(checked > 1000, "the block registry has {checked} block items");
    // The four rows the hand table dropped, named explicitly so a regression is legible.
    for (item, want) in [
        ("minecraft:glow_berries", "minecraft:cave_vines"),
        ("minecraft:sweet_berries", "minecraft:sweet_berry_bush"),
        ("minecraft:string", "minecraft:tripwire"),
        ("minecraft:redstone", "minecraft:redstone_wire"),
        ("minecraft:cocoa_beans", "minecraft:cocoa"),
        ("minecraft:carrot", "minecraft:carrots"),
    ] {
        let item = Item::from_name(item).expect(item);
        assert_eq!(
            place::block_for_item(item).map(|b| b.name()),
            Some(want),
            "{} places {}",
            item.name(),
            want
        );
    }
}
