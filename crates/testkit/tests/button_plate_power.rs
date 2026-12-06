//! The redstone output side of buttons and pressure plates, wired to a consumer:
//! - `ButtonBlock.press` (`ButtonBlock`) writes `POWERED` and calls `updateNeighbours`
//!   so a clicked stone button must light the lamp beside it; the release comes on the
//!   scheduled tick, `ticksToStayPressed` = 20 after the press for the stone set (`Blocks`,
//!   ), through `tick` → `checkPressed` (`ButtonBlock`).
//! - `BasePressurePlateBlock.entityInside` → `checkPressed` (`BasePressurePlateBlock`,
//!   ) with `PressurePlateBlock.getSignalStrength`: a dropped item presses a wooden
//!   plate (`Sensitivity.EVERYTHING`, `BlockSetType`) and reaches the wire beside it at 15
//!   (`BasePressurePlateBlock.ownSignal`), while the stone plate (`Sensitivity.MOBS`,
//!   `BlockSetType`) ignores the item and presses under a mob.
//!
//! Layout: the platform floor is stone at y=200, so a floor plate or button sits in cell `(x, 201, z)`
//! and its consumer in `(x + 1, 201, z)`.

use beichen_server::Server;
use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_serverbound as sb;

const N: &str = "PlatePower";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn prop(server: &Server, pos: BlockPos, key: &str) -> Option<&'static str> {
    server.overworld().world.block_state(pos).property(key)
}

fn powered(server: &Server, pos: BlockPos) -> bool {
    prop(server, pos, "powered") == Some("true")
}

fn lit(server: &Server, pos: BlockPos) -> bool {
    prop(server, pos, "lit") == Some("true")
}

fn name_at(server: &Server, pos: BlockPos) -> &'static str {
    server.overworld().world.block_state(pos).block().name()
}

/// `/summon minecraft:item` of one single-count stack that can never be picked up
/// (`PickupDelay:32767` is the "never" sentinel of `ItemEntity`), with no motion so it lands
/// in the plate cell and stays there.
fn summon_item(srv: &mut TestServer, x: f64, y: f64, z: f64, item: &str) -> i32 {
    let nbt = format!("{{Item:{{id:\"{item}\",count:1}},PickupDelay:32767s}}");
    srv.summon_eid("minecraft:item", x, y, z, &nbt)
}

/// Send one bare-hand floor-face click on `pos` and tick one tick at a time until the button reads
/// powered. Returns the server tick that handled the click, read right after that tick, so no tick
/// passes between the press and the observation.
fn click_and_observe_press(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) -> u64 {
    c.send(
        sb::UseItemOn::ID,
        &sb::UseItemOn {
            hand: 0,
            block_hit: mc_protocol::BlockHitResult {
                pos,
                direction: 1,
                cursor: Vec3 {
                    x: 0.5,
                    y: 0.0,
                    z: 0.5,
                },
                inside: false,
                world_border_hit: false,
            },
            sequence: 1,
        },
    );
    for _ in 0..2000 {
        srv.tick();
        if powered(&srv.server, pos) {
            return srv.server.core.tick_count;
        }
    }
    panic!("the bare-hand click never pressed the button at {pos:?}");
}

#[test]
fn a_player_pressed_stone_button_lights_the_lamp_for_20_ticks_then_releases_it() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, N);
    let button = BlockPos::new(3, 201, 0);
    let lamp = BlockPos::new(4, 201, 0);
    srv.cmd("setblock 3 201 0 minecraft:stone_button[face=floor,facing=north,powered=false]");
    srv.cmd("setblock 4 201 0 minecraft:redstone_lamp[lit=false]");
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    assert!(
        !powered(&srv.server, button),
        "no click yet: the button is up"
    );
    assert!(!lit(&srv.server, lamp), "no click yet: the lamp is dark");

    // `press` writes POWERED and `updateNeighbours` pulses the button cell and its attachment cell, and the
    // lamp beside it takes the button's own 15 (`ButtonBlock.ownSignal`).
    let pressed_at = click_and_observe_press(&mut srv, &mut c, button);
    assert!(
        powered(&srv.server, button),
        "a bare-hand click presses the stone button"
    );
    assert!(
        lit(&srv.server, lamp),
        "the pressed button lights the lamp beside it"
    );

    // `ButtonBlock` schedules the release `ticksToStayPressed` ticks after the press (20 for
    // `BlockSetType.STONE`, `Blocks`); the click is dispatched between two ticks, so the
    // scheduled tick runs in `pressed_at + 19` (see `sign_button_use.rs`).
    while srv.server.core.tick_count < pressed_at + 19 {
        assert!(
            powered(&srv.server, button),
            "still held before the release tick"
        );
        srv.tick();
    }
    assert!(
        !powered(&srv.server, button),
        "released on tick pressed_at + 19"
    );
    assert_eq!(
        name_at(&srv.server, button),
        "minecraft:stone_button",
        "the released button is still there"
    );

    // `RedstoneLampBlock.tick` turns the lamp off on its own 4-tick scheduled tick.
    srv.tick_until("the lamp goes dark after the button released", 10, |s| {
        !lit(s, lamp)
    });
    assert!(
        !lit(&srv.server, lamp),
        "the lamp is dark once the button is up"
    );
}

#[test]
fn a_dropped_item_presses_a_wooden_plate_and_the_wire_beside_it_reads_15() {
    let mut srv = boot();
    let plate = BlockPos::new(6, 201, 6);
    let wire = BlockPos::new(7, 201, 6);
    srv.cmd("setblock 6 201 6 minecraft:oak_pressure_plate[powered=false]");
    srv.cmd("setblock 7 201 6 minecraft:redstone_wire[east=none,north=none,power=0,south=none,west=none]");
    srv.tick_n(2);
    assert!(
        !powered(&srv.server, plate),
        "no entity yet: the plate is up"
    );

    // `PressurePlateBlock.getSignalStrength` counts `Entity.class` for `EVERYTHING`, which the whole
    // wooden set uses, so a dropped item presses the plate.
    let item = summon_item(&mut srv, 6.5, 201.05, 6.5, "minecraft:stone");
    srv.tick_until("the dropped item presses the wooden plate", 40, |s| {
        powered(s, plate)
    });
    assert!(
        powered(&srv.server, plate),
        "an item resting on a wooden plate presses it"
    );

    // The plate's own signal is 15 and a wire beside a signal source takes it
    // (`SignalGetter.getBestNeighborSignal`, `SignalGetter`).
    srv.tick_until("the wire takes the plate's 15", 10, |s| {
        prop(s, wire, "power") == Some("15")
    });
    assert_eq!(
        prop(&srv.server, wire, "power"),
        Some("15"),
        "the plate's 15 reaches the adjacent wire"
    );

    // `BasePressurePlateBlock.tick` re-checks the touch box after `getPressedTime` = 20 ticks.
    entities::remove_entity(&mut srv.server, item);
    srv.tick_until("the plate releases once the item is gone", 25, |s| {
        !powered(s, plate)
    });
    assert!(
        !powered(&srv.server, plate),
        "released on the 20-tick re-check"
    );
    srv.tick_until("the wire loses the signal", 10, |s| {
        prop(s, wire, "power") == Some("0")
    });
    assert_eq!(
        prop(&srv.server, wire, "power"),
        Some("0"),
        "the wire drops back to 0 with the plate"
    );
}

#[test]
fn a_stone_plate_ignores_a_dropped_item_and_presses_under_a_mob() {
    let mut srv = boot();
    // A connected player within the despawn distance (`Mob.checkDespawn` only removes a monster when a
    // player is close enough, `Mob:checkDespawn`), parked far from the plate cell.
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let plate = BlockPos::new(10, 201, 10);
    srv.cmd("setblock 10 201 10 minecraft:stone_pressure_plate[powered=false]");
    srv.tick_n(2);

    summon_item(&mut srv, 10.5, 201.05, 10.5, "minecraft:stone");
    srv.tick_n(40);
    assert!(
        !powered(&srv.server, plate),
        "BlockSetType.STONE is MOBS: an item is not a LivingEntity (BlockSetType)"
    );

    // `Mob.tick` turns the box scan into `BasePressurePlateBlock.entityInside` (`BasePressurePlateBlock`).
    srv.summon_eid("minecraft:zombie", 10.5, 201.0, 10.5, "{NoAI:1b}");
    srv.tick_until("the zombie presses the stone plate", 40, |s| {
        powered(s, plate)
    });
    assert!(
        powered(&srv.server, plate),
        "a living mob presses a stone plate"
    );
}

#[test]
fn a_light_weighted_plate_reads_ceil_of_the_count_over_15_items() {
    let mut srv = boot();
    // A player keeps the chunk's entities alive (`Mob.checkDespawn` only acts with a player nearby) and
    // stands clear of the plate.
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let plate = BlockPos::new(12, 201, 12);
    srv.cmd("setblock 12 201 12 minecraft:light_weighted_pressure_plate[power=0]");
    srv.tick_n(2);
    assert_eq!(
        prop(&srv.server, plate, "power"),
        Some("0"),
        "no entity yet: power 0"
    );

    // Three DIFFERENT items, so `ItemEntity.tryToMerge` has nothing to merge with: one entity
    // per stack. `WeightedPressurePlateBlock.getSignalStrength` caps the count at `maxWeight` 15
    // (`Blocks`) and returns `Mth.ceil(count / 15f * 15F)`, so three entities give 3.
    let items: Vec<i32> = ["minecraft:stone", "minecraft:dirt", "minecraft:sand"]
        .into_iter()
        .map(|item| summon_item(&mut srv, 12.5, 201.5, 12.5, item))
        .collect();
    srv.tick_until("three entities give power 3", 60, |s| {
        prop(s, plate, "power") == Some("3")
    });
    assert_eq!(
        prop(&srv.server, plate, "power"),
        Some("3"),
        "ceil(3 / 15 * 15) = 3"
    );

    // `WeightedPressurePlateBlock.getPressedTime` is 10 ticks, so the plate releases once the
    // items are gone.
    for eid in items {
        entities::remove_entity(&mut srv.server, eid);
    }
    srv.tick_until("the weighted plate releases", 20, |s| {
        prop(s, plate, "power") == Some("0")
    });
    assert_eq!(
        prop(&srv.server, plate, "power"),
        Some("0"),
        "released on its 10-tick re-check"
    );
}
