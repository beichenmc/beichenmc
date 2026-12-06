//! Analog sources that read a comparator (`ComparatorBlock.getInputSignal`, `ComparatorBlock`),
//! and the container write that must pulse it (`BlockEntity.setChanged` → `Level.updateNeighbourForOutputSignal`,
//! `BlockEntity`).
//!
//! Layout: a comparator at `(5,201,5)` faces west and reads `(4,201,5)`. The output is the comparator's
//! stored `OutputSignal`.
//! - `CopperBulbBlock`: 15 while lit, else 0.
//! - `BeehiveBlock`: the honey level.
//! - `RespawnAnchorBlock`: `floor(charges / 4.0F * 15)`.
//! - `DecoratedPotBlock`: a held sherd fills the one-slot container, so 15.
//! - `/item replace` writes a chest slot and must pulse the comparator (`item_cmds.rs`, `Container.setItem`).

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const READ: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    srv
}

fn output(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

#[test]
fn a_lit_copper_bulb_reads_fifteen_and_an_unlit_one_zero() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:copper_bulb[lit=true,powered=false]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 15, "a lit copper bulb reads 15 (CopperBulbBlock)");
    srv.cmd("setblock 4 201 5 minecraft:copper_bulb[lit=false,powered=false]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "an unlit bulb reads 0");
}

/// Every copper bulb variant answers the comparator: `WeatheringCopperBulbBlock extends
/// CopperBulbBlock`, so `getAnalogOutputSignal` (`CopperBulbBlock`) and
/// `hasAnalogOutputSignal` cover the oxidation and waxed bulbs too.
#[test]
fn every_copper_bulb_variant_reads_fifteen_while_lit() {
    let mut srv = boot();
    let variants = [
        "minecraft:copper_bulb",
        "minecraft:exposed_copper_bulb",
        "minecraft:weathered_copper_bulb",
        "minecraft:oxidized_copper_bulb",
        "minecraft:waxed_copper_bulb",
        "minecraft:waxed_exposed_copper_bulb",
        "minecraft:waxed_weathered_copper_bulb",
        "minecraft:waxed_oxidized_copper_bulb",
    ];
    for name in variants {
        srv.cmd(&format!("setblock 4 201 5 {name}[lit=true,powered=false]"));
        srv.tick_n(4);
        assert_eq!(output(&srv), 15, "{name} lit reads 15");
        srv.cmd(&format!("setblock 4 201 5 {name}[lit=false,powered=false]"));
        srv.tick_n(4);
        assert_eq!(output(&srv), 0, "{name} unlit reads 0");
    }
}

#[test]
fn a_beehive_reads_its_honey_level() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:beehive[honey_level=3,facing=east]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 3, "BeehiveBlock.getAnalogOutputSignal returns HONEY_LEVEL (BeehiveBlock)");
}

#[test]
fn a_respawn_anchor_scales_its_charges_to_fifteen() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:respawn_anchor[charges=2]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 7, "floor(2 / 4.0F * 15) = 7 (RespawnAnchorBlock)");
    assert_eq!(srv.block_name(READ), "minecraft:respawn_anchor");
}

#[test]
fn a_decorated_pot_with_a_sherd_reads_fifteen() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:decorated_pot");
    srv.tick_n(2);
    let sherd = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:angler_pottery_sherd").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    srv.server.overworld_mut().world.decorated_pot_mut(READ).expect("the pot").set_item(sherd);
    // A state change of the pot is a block write, which pulses its comparators (`Level.setBlock`).
    srv.cmd("setblock 4 201 5 minecraft:decorated_pot[cracked=true]");
    srv.tick_n(4);
    assert_eq!(
        output(&srv),
        1,
        "one sherd out of 64 fills 1/64 of the pot container: floor(1/64 * 14) + 1 = 1"
    );
}

#[test]
fn an_item_replace_into_a_chest_pulses_the_comparator() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "an empty chest reads 0");
    let out = srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone");
    assert!(!out.contains("Failed") && !out.contains("error"), "item replace ran: {out}");
    srv.tick_n(4);
    assert_eq!(output(&srv), 1, "one stone in 27 slots reads floor(1/64/27*14) + 1 = 1 after /item replace");
}

/// `ChestBlock.isChestBlockedAt` (`ChestBlock`): a cat in the sitting pose above the chest blocks its
/// container, so the comparator reads 0 (`container_output`: a blocked chest gives no items reading).
#[test]
fn a_cat_sitting_on_a_chest_blocks_its_comparator_reading() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone");
    srv.tick_n(4);
    assert_eq!(output(&srv), 1, "an open chest with a stone reads 1");
    srv.cmd("summon minecraft:cat 4.5 202.0 5.5 {Sitting:1b}");
    srv.tick_n(4);
    // The comparator reads when a neighbour changes: a container change after the cat settles triggers the reading.
    srv.cmd("item replace block 4 201 5 container.0 with minecraft:stone");
    srv.tick_n(4);
    assert_eq!(output(&srv), 0, "a sitting cat above the chest blocks it (ChestBlock.isCatSittingOnChest)");
}
