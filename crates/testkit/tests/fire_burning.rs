//! Burning players and entities: what sets them alight, how the burning
//! ticks down, and what puts them out.
//!
//! - Creative players are not fire-immune: `BaseFireBlock.entityInside` →
//!   `fireIgnite` and `LavaFluid` → `lavaIgnite` set them alight with no
//!   game-mode gate (`BaseFireBlock`, `Entity`).
//!   `Entity.baseTick` counts the fire down every tick in every mode
//!   (`Entity`); creative players take no burn damage because
//!   `hurtServer` refuses them (`Player.isInvulnerableTo`).
//! - Fire resistance is a damage immunity only: the victim still ignites and
//!   the on-fire shared-flag bit goes out (`Entity.fireImmune` is the type
//!   check, `Entity`).
//! - A layered cauldron with water or powder snow puts out a burning entity
//!   inside it and lowers its fill level by one (`LayeredCauldronBlock.entityInside`,
//!   `LayeredCauldronBlock`; the powder-snow cauldron
//!   converts to a water cauldron).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

/// The on-fire bit (bit 0) of the last index-0 byte `c` received for `eid`.
fn last_fire_bit(c: &FakeClient, eid: i32) -> Option<bool> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == 0)
        .filter_map(|it| match it.value {
            EntityDataValue::Byte(b) => Some(b as u8 & 0x01 != 0),
            _ => None,
        })
        .next_back()
}

/// A bare survival or creative player on the platform, standing over the
/// stone floor at `x = 8.5, z = 8.5`.
fn joined(srv: &mut TestServer, name: &str) -> FakeClient {
    let c = FakeClient::connect(srv, name);
    assert!(c.joined, "{:?}", c.kicked);
    srv.tp(name, 8.5, 201.0, 8.5);
    c
}

/// A creative player steps into a fire on stone: the ignition ramp of
/// `BaseFireBlock.fireIgnite` climbs the `-getFireImmuneTicks()` window by one
/// per contact tick, so the first ticks inside the flame only wear the window
/// down and standing inside ignites for `igniteForSeconds(8)` (160 ticks) once
/// it closes; the fire then counts down after the player leaves, one tick at a
/// time, with no damage. The fire must not go out on entry, and it must not be
/// left running after the count.
#[test]
fn a_creative_player_who_walks_through_fire_burns_for_the_vanilla_ticks() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "CreativeFire");
    srv.cmd("gamemode creative CreativeFire");
    c.sync(&mut srv, 8);
    srv.cmd("setblock 8 201 8 minecraft:fire");
    srv.tick_n(1);
    srv.tp("CreativeFire", 8.5, 201.0, 8.5);
    srv.tick_n(1);
    let graze = srv.player("CreativeFire").fire_ticks;
    assert!(graze <= 0, "one tick of fire contact never ignites (the fireIgnite ramp), got {graze}");
    srv.tick_n(20);
    let entered = srv.player("CreativeFire").fire_ticks;
    assert!(
        (150..=200).contains(&entered),
        "a creative player standing in fire is set alight for 8 s once the immunity window closes (fireIgnite, BaseFireBlock), got {entered}"
    );

    srv.tp("CreativeFire", 20.5, 201.0, 20.5);
    let mut ticks = 0;
    while srv.player("CreativeFire").fire_ticks > 0 {
        srv.tick_n(1);
        ticks += 1;
        assert!(ticks < 400, "the creative player's fire never goes out");
    }
    assert!(
        (ticks as i32 - entered).abs() <= 3,
        "the fire counts down one tick per tick (Entity.baseTick): {entered} ticks left, {ticks} to zero"
    );
    assert_eq!(srv.health("CreativeFire"), 20.0, "creative players take no burn damage");
}

/// Lava sets a creative player alight for 15 s (`Entity.lavaIgnite` →
/// `igniteForSeconds(15)`, `Entity`), the same as a survival
/// player; creative only refuses the damage.
#[test]
fn a_creative_player_in_lava_catches_fire_for_fifteen_seconds() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "CreativeLava");
    srv.cmd("gamemode creative CreativeLava");
    c.sync(&mut srv, 8);
    srv.cmd("setblock 8 201 8 minecraft:lava");
    srv.tp("CreativeLava", 8.5, 201.0, 8.5);
    srv.tick_n(2);
    let fire = srv.player("CreativeLava").fire_ticks;
    assert!(fire >= 280, "lava sets a creative player alight for 15 s (300 ticks), got {fire}");
    assert_eq!(srv.health("CreativeLava"), 20.0, "creative players take no lava damage");
}

/// Fire resistance does not stop the ignition: the player burns and the
/// on-fire bit reaches the other clients, and only the damage is negated
/// (`Entity.fireImmune` is type-based, `Entity`).
#[test]
fn a_fire_resistant_player_who_walks_into_fire_is_set_alight_and_shows_flames() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "FireRes");
    let mut obs = FakeClient::connect(&mut srv, "FireResObs");
    srv.tp("FireResObs", 3.5, 201.0, 8.5);
    srv.cmd("effect give FireRes minecraft:fire_resistance 60 0 true");
    srv.cmd("setblock 8 201 8 minecraft:fire");
    srv.tick_n(1);
    srv.tp("FireRes", 8.5, 201.0, 8.5);
    // The `fireIgnite` immunity window closes after 20 contact ticks before
    // `igniteForSeconds(8)` lands.
    c.sync(&mut srv, 24);
    obs.sync(&mut srv, 4);
    let eid = srv.eid("FireRes");
    assert!(srv.player("FireRes").fire_ticks > 0, "fire resistance does not stop the ignition");
    obs.until(&mut srv, "the burning bit reaches the observer", 10, |o| last_fire_bit(o, eid) == Some(true));
    assert_eq!(srv.health("FireRes"), 20.0, "fire resistance negates the fire damage");
}

/// A burning player who stands in a water cauldron (level 3): the cauldron
/// puts the fire out and drops its fill level to 2 (`lowerFillLevel`).
#[test]
fn a_burning_player_in_a_water_cauldron_puts_the_fire_out_and_lowers_it() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "CauldronWater");
    srv.cmd("setblock 8 201 8 minecraft:water_cauldron[level=3]");
    c.sync(&mut srv, 8);
    srv.player_mut("CauldronWater").fire_ticks = 200;
    srv.tick_n(1);
    assert!(srv.player("CauldronWater").fire_ticks <= 0, "the water cauldron puts the burning player out");
    let pos = mc_data::math::BlockPos::new(8, 201, 8);
    assert_eq!(srv.block_name(pos), "minecraft:water_cauldron", "the cauldron stays a water cauldron at level 2");
    assert_eq!(
        srv.server.overworld().world.block_state(pos).property("level"),
        Some("2"),
        "a burning entity inside lowers the fill level by one"
    );
}

/// A powder-snow cauldron (level 3) puts out a burning player and lowers
/// its fill level, and since the powder-snow cauldron's precipitation is
/// SNOW it converts to a water cauldron of level 2 (`LayeredCauldronBlock`).
#[test]
fn a_burning_player_in_a_powder_snow_cauldron_converts_it_to_water() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "CauldronSnow");
    srv.cmd("setblock 8 201 8 minecraft:powder_snow_cauldron[level=3]");
    c.sync(&mut srv, 8);
    srv.player_mut("CauldronSnow").fire_ticks = 200;
    srv.tick_n(1);
    assert!(srv.player("CauldronSnow").fire_ticks <= 0, "the powder-snow cauldron puts the burning player out");
    let pos = mc_data::math::BlockPos::new(8, 201, 8);
    assert_eq!(srv.block_name(pos), "minecraft:water_cauldron", "a snow cauldron that is lit lowers into a water cauldron");
    assert_eq!(srv.server.overworld().world.block_state(pos).property("level"), Some("2"));
}

/// The cauldron touches only a burning entity: a player who is not burning
/// stands in a level-3 water cauldron and the fill level does not change.
#[test]
fn a_cauldron_does_not_lower_for_an_entity_that_is_not_burning() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "CauldronDry");
    srv.cmd("setblock 8 201 8 minecraft:water_cauldron[level=3]");
    c.sync(&mut srv, 8);
    srv.tick_n(3);
    let pos = mc_data::math::BlockPos::new(8, 201, 8);
    assert_eq!(
        srv.server.overworld().world.block_state(pos).property("level"),
        Some("3"),
        "a player who is not burning leaves the cauldron alone"
    );
}
