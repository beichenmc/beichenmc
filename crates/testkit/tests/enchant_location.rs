//! `location_changed` and `tick` enchantment effects through worn boots.
//!
//! - Soul speed (`data/minecraft/enchantment/soul_speed.json`): a `location_changed`
//!   attribute pair (`movement_speed` add 0.0405 + 0.0105·(lvl-1), `movement_efficiency`
//!   add 1.0) that is active while the wearer is on `#minecraft:soul_speed_blocks`, and a
//!   `tick` spawn_particles (soul) every 5 ticks on the ground. Vanilla refs:
//!   `Enchantment.runLocationChangedEffects` (`Enchantment`),
//!   `EnchantmentAttributeEffect` (`onChangedBlock`/`onDeactivated`),
//!   `EnchantmentHelper.tickEffects` (`EnchantmentHelper`).
//! - Frost walker (`data/minecraft/enchantment/frost_walker.json`): a `location_changed`
//!   `replace_disk` (frosted ice over water, radius `3 + (lvl-1)`), gated on being on the
//!   ground (`ReplaceDisk`).
//!
//! Both fire on a block-position change (`LivingEntity.baseTick`,
//! `LivingEntity`), so each test moves the player onto the enchanted block
//! after equipping the boots.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LocW";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// Wear enchanted diamond boots (feet, flat 8) through the client.
fn wear_boots(srv: &mut TestServer, c: &mut FakeClient, enchant: &str) {
    srv.cmd(&format!("give {N} minecraft:diamond_boots[enchantments={{{enchant}}}] 1"));
    c.sync(srv, 4);
    c.equip_armor(srv, "diamond_boots", 8);
    c.sync(srv, 4);
}

fn eid(srv: &TestServer) -> i32 {
    srv.eid(N)
}

/// The live `AttributeInstance` value (`AttributeInstance.getValue`) of the player.
fn attribute_now(srv: &TestServer, name: &str) -> f64 {
    srv.server
        .players.players
        .get(&eid(srv))
        .and_then(|p| p.attributes.get(name))
        .map(|inst| inst.value_now())
        .unwrap_or_else(|| panic!("no {name} instance"))
}

fn movement_speed(srv: &TestServer) -> f64 {
    attribute_now(srv, "minecraft:movement_speed")
}

fn movement_efficiency(srv: &TestServer) -> f64 {
    attribute_now(srv, "minecraft:movement_efficiency")
}

fn block_name_at(srv: &TestServer, x: i32, y: i32, z: i32) -> &'static str {
    srv.server.overworld().world.block_state(BlockPos::new(x, y, z)).block().name()
}

#[test]
fn soul_speed_boots_speed_up_on_soul_sand_and_emit_particles() {
    let (mut srv, mut c) = boot();
    // The platform's top layer is stone at y=200. Soul sand under the player's feet.
    srv.cmd("setblock 0 200 0 minecraft:soul_sand");
    c.sync(&mut srv, 4);
    wear_boots(&mut srv, &mut c, "soul_speed:3");
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tick_n(2);

    // Level 3: 0.0405 + 0.0105·2 = 0.0615 on the 0.1 base; efficiency +1.0.
    let base = 0.1;
    assert!(
        (movement_speed(&srv) - (base + 0.0615)).abs() < 1e-4,
        "soul speed 3 on soul sand: movement_speed {}",
        movement_speed(&srv)
    );
    assert!(
        (movement_efficiency(&srv) - 1.0).abs() < 1e-4,
        "soul speed adds 1.0 movement_efficiency: {}",
        movement_efficiency(&srv)
    );

    // The `tick` spawn_particles (`soul_speed.json` tick entry) needs periodic_tick 5, the
    // ground, soul sand below and `minecraft:movement.horizontal_speed` above 1e-5. The
    // server derives the walker's delta from its move packets, so the walker oscillates
    // between x 0.2 and 0.8 on the soul sand block (no block change, so no location pass):
    // each tick is a real 0.6-block horizontal delta. Ten ticks emit a soul batch.
    for i in 0..10 {
        let x = if i % 2 == 0 { 0.2 } else { 0.8 };
        c.move_to(&mut srv, x, 201.0, 0.5, true);
        srv.tick();
    }
    c.sync(&mut srv, 4);
    assert!(
        c.seen_ids().contains(&wp::LevelParticles::ID),
        "soul speed tick particles: no LevelParticles seen"
    );

    // Off the soul block (onto stone, on the ground): the location pass deactivates the
    // pair and removes both modifiers.
    srv.tp(N, -0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tick_n(2);
    assert!(
        (movement_speed(&srv) - base).abs() < 1e-4,
        "leaving soul sand removes the speed modifier: {}",
        movement_speed(&srv)
    );
    assert!(
        movement_efficiency(&srv).abs() < 1e-4,
        "leaving soul sand removes the efficiency modifier: {}",
        movement_efficiency(&srv)
    );
}

#[test]
fn frost_walker_freezes_water_in_its_disk() {
    let (mut srv, mut c) = boot();
    // Water in the stone layer east of the player: x 1..=6, z -3..=3 at y=200, air above.
    srv.cmd("fill 1 200 -3 6 200 3 minecraft:water");
    c.sync(&mut srv, 4);
    wear_boots(&mut srv, &mut c, "frost_walker:2");

    // Step off the stone onto the block-changed pass: the player must be on the
    // ground at (0,200,0) when `replace_disk` runs.
    srv.tp(N, -0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tick_n(2);

    // Lvl 2: radius 3 + 1 = 4 around the feet (0.5, 0.5). Block centers at x+0.5.
    assert_eq!(block_name_at(&srv, 2, 200, 0), "minecraft:frosted_ice", "inside the disk");
    assert_eq!(block_name_at(&srv, 3, 200, 2), "minecraft:frosted_ice", "inside the disk, off-axis");
    assert_eq!(block_name_at(&srv, 6, 200, 0), "minecraft:water", "outside radius 4");
    assert_eq!(block_name_at(&srv, 5, 200, 3), "minecraft:water", "outside radius 4, diagonal");
    // Stone under the feet is not water; the disk never touches it.
    assert_eq!(block_name_at(&srv, 0, 200, 0), "minecraft:stone", "stone under the walker");
}

#[test]
fn frost_walker_boots_make_the_wearer_immune_to_the_hot_floor() {
    // `frost_walker`'s `damage_immunity` (`Enchantments`) ignores a
    // `burn_from_stepping` source that does not bypass invulnerability. `MagmaBlock.stepOn`
    // deals `hot_floor` (`MagmaBlock`), which `LivingEntity.isInvulnerableTo`
    // (`LivingEntity`) turns away while the boots are worn.
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 200 0 minecraft:magma_block");
    c.sync(&mut srv, 4);
    // Food below 18 with no saturation: natural regeneration cannot mask the damage.
    srv.set_food(N, 6, 0.0);

    // Control, bare feet: standing on the magma costs `hot_floor` damage.
    let start = srv.health(N);
    srv.tp(N, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 30);
    assert!(srv.player(N).on_ground, "the walker stands on the magma");
    assert!(srv.health(N) < start, "control: bare feet on magma take hot_floor damage");

    // Frost walker boots: the same grounded ticks on the magma cost nothing.
    wear_boots(&mut srv, &mut c, "frost_walker:2");
    c.sync(&mut srv, 4);
    let worn = srv.health(N);
    c.sync(&mut srv, 30);
    assert!(srv.player(N).on_ground, "the walker still stands on the magma");
    assert_eq!(srv.health(N), worn, "frost walker immunity: no hot_floor damage");
}

/// `frost_walker.json`'s `matching_fluids: minecraft:water` is the still fluid (`Fluids.WATER`); flowing water is
/// `Fluids.FLOWING_WATER`, so the disk leaves a `water[level=3]` stream alone (frosted ice would melt back into a full
/// source: infinite water). Its `unobstructed` predicate is `Level.isUnobstructed`, which a player standing in the
/// water block fails, exactly like a mob.
#[test]
fn frost_walker_skips_flowing_water_and_water_with_a_player_in_it() {
    let (mut srv, mut c) = boot();
    let mut cb = FakeClient::connect(&mut srv, "LocWB");
    srv.cmd("fill 1 200 -3 6 200 3 minecraft:water");
    srv.cmd("setblock -3 200 2 minecraft:water");
    srv.cmd("setblock -2 200 2 minecraft:water[level=1]");
    c.sync(&mut srv, 4);
    // A second player waits in the source block (3, 200, 2).
    srv.tp("LocWB", 3.5, 200.0, 2.5);
    cb.sync(&mut srv, 6);
    wear_boots(&mut srv, &mut c, "frost_walker:2");

    srv.tp(N, -0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    srv.tick_n(2);

    assert_eq!(block_name_at(&srv, 2, 200, 0), "minecraft:frosted_ice", "control: still water inside the disk freezes");
    assert_eq!(block_name_at(&srv, -3, 200, 2), "minecraft:frosted_ice", "control: the still source beside it freezes");
    assert_ne!(block_name_at(&srv, -2, 200, 2), "minecraft:frosted_ice", "flowing water must not freeze");
    assert_eq!(block_name_at(&srv, 3, 200, 2), "minecraft:water", "water holding another player must not freeze");
}
