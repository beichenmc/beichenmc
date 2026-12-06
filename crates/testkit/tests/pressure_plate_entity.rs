//! `BasePressurePlateBlock.entityInside` / `checkPressed` / `tick` (`BasePressurePlateBlock`),
//! `PressurePlateBlock.getSignalStrength` (wooden: any entity, stone: `LivingEntity` only) and
//! `WeightedPressurePlateBlock.getSignalStrength` (power = `ceil(min(count, maxWeight) / maxWeight * 15)`).
//!
//! A plate pressed by an entity overlapping its touch box powers itself and its neighbours, and
//! releases on the scheduled re-check (20 ticks for wood and stone, 10 for weighted) once the box is empty.
//!
//! Layout: the platform floor is stone at y=200, so a floor plate sits in cell `(x,201,z)`. Plates have
//! no collision shape, so an arrow or armor stand dropped over the plate comes to rest in its cell.

use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "PlateP";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn powered(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("powered") == Some("true")
}

fn power(srv: &TestServer, pos: BlockPos) -> Option<String> {
    srv.server.overworld().world.block_state(pos).property("power").map(str::to_owned)
}

/// Summon an arrow at `(x, y, z)` falling at 0.5 blocks/tick.
fn fall_arrow(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    let eid = srv.summon_eid("minecraft:arrow", x, y, z, "");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.vel = Vec3::new(0.0, -0.5, 0.0);
    }
    eid
}

#[test]
fn an_arrow_presses_a_wooden_plate_and_it_releases_after_the_arrow_leaves() {
    let mut srv = boot();
    let plate = BlockPos::new(2, 201, 2);
    srv.cmd("setblock 2 201 2 minecraft:oak_pressure_plate[powered=false]");
    srv.tick_n(2);
    assert!(!powered(&srv, plate), "no entity yet: the plate is up");

    let arrow = fall_arrow(&mut srv, 2.5, 203.0, 2.5);
    srv.tick_until("the arrow presses the plate", 40, |s| {
        s.overworld().world.block_state(plate).property("powered") == Some("true")
    });
    assert!(powered(&srv, plate), "an entity over a wooden plate powers it (BasePressurePlateBlock.entityInside)");

    // The arrow stays in the plate cell; stop it. The scheduled re-check (20 ticks) must release the plate.
    entities::remove_entity(&mut srv.server, arrow);
    srv.tick_until("the plate releases", 21, |s| {
        s.overworld().world.block_state(plate).property("powered") != Some("true")
    });
    assert!(!powered(&srv, plate), "released on the 20-tick re-check once nothing touches it");
}

#[test]
fn a_wooden_plate_can_be_pressed_again_after_it_releases() {
    let mut srv = boot();
    let plate = BlockPos::new(4, 201, 4);
    srv.cmd("setblock 4 201 4 minecraft:spruce_pressure_plate[powered=false]");
    srv.tick_n(2);

    let first = fall_arrow(&mut srv, 4.5, 203.0, 4.5);
    srv.tick_until("the first press", 40, |s| {
        s.overworld().world.block_state(plate).property("powered") == Some("true")
    });
    entities::remove_entity(&mut srv.server, first);
    srv.tick_until("the first release", 30, |s| {
        s.overworld().world.block_state(plate).property("powered") != Some("true")
    });
    assert!(!powered(&srv, plate), "the first release happened");

    fall_arrow(&mut srv, 4.5, 203.0, 4.5);
    srv.tick_until("the second press", 40, |s| {
        s.overworld().world.block_state(plate).property("powered") == Some("true")
    });
    assert!(powered(&srv, plate), "a released plate is pressed again by the next entity");
}

#[test]
fn a_pressed_wooden_plate_powers_the_redstone_lamp_beside_it() {
    let mut srv = boot();
    let plate = BlockPos::new(6, 201, 6);
    let lamp = BlockPos::new(7, 201, 6);
    srv.cmd("setblock 6 201 6 minecraft:oak_pressure_plate[powered=false]");
    srv.cmd("setblock 7 201 6 minecraft:redstone_lamp[lit=false]");
    srv.tick_n(2);

    fall_arrow(&mut srv, 6.5, 203.0, 6.5);
    srv.tick_until("the plate powers the lamp", 40, |s| {
        s.overworld().world.block_state(lamp).property("lit") == Some("true")
    });
    assert!(powered(&srv, plate), "the plate itself is powered");
    assert_eq!(srv.server.overworld().world.block_state(lamp).property("lit"), Some("true"), "the lamp beside it is lit");
}

#[test]
fn a_stone_plate_ignores_an_arrow_but_presses_for_a_living_armor_stand() {
    let mut srv = boot();
    let plate = BlockPos::new(8, 201, 8);
    srv.cmd("setblock 8 201 8 minecraft:stone_pressure_plate[powered=false]");
    srv.tick_n(2);

    fall_arrow(&mut srv, 8.5, 203.0, 8.5);
    srv.tick_n(40);
    assert!(!powered(&srv, plate), "PressurePlateBlock.Sensitivity.MOBS: an arrow is not a LivingEntity");

    srv.summon_eid("minecraft:armor_stand", 8.5, 201.0, 8.5, "");
    srv.tick_until("the armor stand presses the stone plate", 40, |s| {
        s.overworld().world.block_state(plate).property("powered") == Some("true")
    });
    assert!(powered(&srv, plate), "a living armor stand presses a stone plate");
}

#[test]
fn a_weighted_plate_powers_by_entity_count_up_to_its_max_weight() {
    let mut srv = boot();
    let plate = BlockPos::new(12, 201, 12);
    srv.cmd("setblock 12 201 12 minecraft:light_weighted_pressure_plate[power=0]");
    srv.tick_n(2);

    let a = fall_arrow(&mut srv, 12.5, 203.0, 12.5);
    srv.tick_until("one entity gives power 1", 40, |s| {
        s.overworld().world.block_state(plate).property("power") == Some("1")
    });
    assert_eq!(power(&srv, plate).as_deref(), Some("1"), "ceil(1 / 15 * 15) = 1");

    let b = fall_arrow(&mut srv, 12.5, 203.0, 12.5);
    let c = fall_arrow(&mut srv, 12.5, 203.0, 12.5);
    srv.tick_until("three entities give power 3", 60, |s| {
        s.overworld().world.block_state(plate).property("power") == Some("3")
    });
    assert_eq!(power(&srv, plate).as_deref(), Some("3"), "ceil(3 / 15 * 15) = 3");

    for e in [a, b, c] {
        entities::remove_entity(&mut srv.server, e);
    }
    srv.tick_until("the weighted plate releases", 20, |s| {
        s.overworld().world.block_state(plate).property("power") == Some("0")
    });
    assert_eq!(power(&srv, plate).as_deref(), Some("0"), "released on its 10-tick re-check");
}

#[test]
fn a_player_standing_on_a_wooden_plate_presses_it_and_stepping_off_releases_it() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, N);
    let plate = BlockPos::new(14, 201, 14);
    srv.cmd("setblock 14 201 14 minecraft:oak_pressure_plate[powered=false]");
    srv.tp(N, 14.5, 201.0, 14.5);
    c.sync(&mut srv, 4);
    srv.tick_until("the player presses the plate", 40, |s| {
        s.overworld().world.block_state(plate).property("powered") == Some("true")
    });
    assert!(powered(&srv, plate), "a player's box over the plate presses it (Entity.checkInsideBlocks)");

    srv.tp(N, 20.5, 201.0, 20.5);
    srv.tick_until("the plate releases after the player steps off", 25, |s| {
        s.overworld().world.block_state(plate).property("powered") != Some("true")
    });
    assert!(!powered(&srv, plate), "released on the re-check after the player left");
}

#[test]
fn a_vanished_player_neither_presses_nor_adds_weight_to_a_plate() {
    let mut srv = boot();
    let _client = FakeClient::connect(&mut srv, N);
    let uuid = srv.player(N).identity.uuid;
    let plate = BlockPos::new(12, 201, 12);
    srv.cmd("setblock 12 201 12 minecraft:light_weighted_pressure_plate[power=0]");
    srv.server.set_hidden_by_default(uuid, true);
    srv.tp(N, 12.25, 201.0, 12.25);
    srv.tick_n(12);
    assert_eq!(power(&srv, plate).as_deref(), Some("0"));

    // The opposite corner lets the arrow reach the plate without hitting the player.
    let arrow = fall_arrow(&mut srv, 12.82, 203.0, 12.82);
    srv.tick_until("an arrow still presses the plate", 40, |s| {
        s.overworld().world.block_state(plate).property("power") == Some("1")
    });
    srv.tick_n(12);
    assert_eq!(power(&srv, plate).as_deref(), Some("1"), "only the arrow contributes");
    entities::remove_entity(&mut srv.server, arrow);
    srv.tick_n(12);
    assert_eq!(power(&srv, plate).as_deref(), Some("0"), "a vanished occupant cannot keep it pressed");

    srv.server.set_hidden_by_default(uuid, false);
    srv.tick_n(3);
    assert_eq!(power(&srv, plate).as_deref(), Some("1"));
}

/// The release click of a plate a player pressed is that player's action: the press keeps the player against the plate
/// (`LevelAccess::keep_plate_actor`) and the release, a scheduled tick with no entity, carries it back. A viewer that
/// hides that player hears neither click; a viewer that does not hide it hears both. Before the fix the release had no
/// actor, so the hiding viewer heard it.
#[test]
fn a_plate_release_click_is_not_heard_by_a_viewer_that_hides_the_player_who_pressed_it() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let mut srv = boot();
    srv.cmd("setblock 2 201 2 minecraft:oak_pressure_plate[powered=false]");
    let mut ana = FakeClient::connect(&mut srv, "PlateAna");
    let mut bob = FakeClient::connect(&mut srv, "PlateBob");
    let mut cara = FakeClient::connect(&mut srv, "PlateCara");
    srv.tp("PlateAna", 6.5, 201.0, 6.5);
    srv.tp("PlateBob", 0.5, 201.0, 0.5);
    srv.tp("PlateCara", 1.5, 201.0, 0.5);
    ana.sync(&mut srv, 4);
    bob.sync(&mut srv, 4);
    cara.sync(&mut srv, 4);
    let (ana_eid, bob_eid) = (srv.eid("PlateAna"), srv.eid("PlateBob"));
    srv.server.players.players.get_mut(&bob_eid).expect("bob").hidden_entities.insert(ana_eid);
    let plate = BlockPos::new(2, 201, 2);
    let click_on = SoundEvent::named("minecraft:block.wooden_pressure_plate.click_on");
    let click_off = SoundEvent::named("minecraft:block.wooden_pressure_plate.click_off");

    ana.clear_journal();
    bob.clear_journal();
    cara.clear_journal();
    srv.tp("PlateAna", 2.5, 201.0, 2.5);
    srv.tick_until("Ana presses the plate", 40, |s| s.overworld().world.block_state(plate).property("powered") == Some("true"));
    ana.sync(&mut srv, 2);
    bob.sync(&mut srv, 2);
    cara.sync(&mut srv, 2);
    assert!(!bob.all::<wp::Sound>().iter().any(|s| s.sound == click_on), "Bob hides Ana and still heard the press");
    assert!(cara.all::<wp::Sound>().iter().any(|s| s.sound == click_on), "a viewer that does not hide Ana hears the press");

    bob.clear_journal();
    cara.clear_journal();
    srv.tp("PlateAna", 6.5, 201.0, 6.5);
    srv.tick_until("the plate releases", 40, |s| s.overworld().world.block_state(plate).property("powered") != Some("true"));
    bob.sync(&mut srv, 2);
    cara.sync(&mut srv, 2);
    assert!(!bob.all::<wp::Sound>().iter().any(|s| s.sound == click_off), "Bob hides Ana and still heard the release click");
    assert!(cara.all::<wp::Sound>().iter().any(|s| s.sound == click_off), "a viewer that does not hide Ana hears the release");
}
