//! Regression tests for the 12-16 gameplay fall/heat repair wave.
//!
//! - `LivingEntity.handleOnClimbable` (`LivingEntity`) opens with
//!   `resetFallDistance`: a ladder descent of any length banks no fall, and
//!   stepping off the bottom lands harmless.
//! - `LivingEntity.causeFallDamage` (`LivingEntity`) measures an impulse fall
//!   against the impact point even after the 40-tick grace ran out — the
//!   packet listener's `tryResetCurrentImpulseContext` must not clear the
//!   impact before `tick_fall` reads it.
//! - `BreezeWindCharge` blasts arm the same impulse protection as
//!   `WindCharge` (`ServerPlayer.onExplosionHit`, `ServerPlayer`).
//! - `Entity.isInLava`/`lavaHurt` and `FIRE_IGNITE` run over the whole player
//!   box with the fluid surface height, not the feet centre block: lava an
//!   edge of the box dips into burns at once, a box above a low flow never
//!   does.
//! - `BaseFireBlock.fireIgnite` climbs the `-getFireImmuneTicks()` window by
//!   one per contact tick: a one-tick graze never ignites, sustained contact
//!   does once the window closes.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::packets::play_serverbound as sb;

/// A survival player on the platform.
fn joined(srv: &mut TestServer, name: &str) -> FakeClient {
    let c = FakeClient::connect(srv, name);
    assert!(c.joined, "{:?}", c.kicked);
    srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c
}

/// Send one position packet and run one server tick.
fn step(c: &mut FakeClient, srv: &mut TestServer, x: f64, y: f64, z: f64, on_ground: bool) {
    c.send(
        sb::MovePlayerPos::ID,
        &sb::MovePlayerPos { x, y, z, on_ground, horizontal_collision: false },
    );
    c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
    srv.tick();
    c.pump(srv);
}

/// Descending a ladder of more than four blocks and stepping off at the
/// bottom deals nothing: every tick on the climbable resets the fall
/// distance (`handleOnClimbable`, `LivingEntity`), so the final drop starts
/// from zero.
#[test]
fn descending_a_ladder_never_accumulates_fall_damage() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A stone pillar with a ladder on its side from y=201 to y=206.
    for y in 201..=206 {
        srv.cmd(&format!("setblock 10 {y} 8 minecraft:stone"));
        srv.cmd(&format!("setblock 10 {y} 9 minecraft:ladder[facing=south]"));
    }
    let mut c = joined(&mut srv, "LadderGirl");
    srv.tp("LadderGirl", 10.5, 207.0, 9.5);
    c.pos = Vec3::new(10.5, 207.0, 9.5);
    c.sync(&mut srv, 4);
    // Climb down inside the ladder column, well under the 0.5/tick slow
    // descent threshold, never touching the ground.
    let mut y = 207.0_f64;
    while y > 201.0 {
        y = (y - 0.15).max(201.0);
        let ground = y <= 201.0;
        step(&mut c, &mut srv, 10.5, y, 9.5, ground);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.player("LadderGirl").fall_distance, 0.0, "the climbable reset zeroes the fall every tick");
    assert_eq!(srv.health("LadderGirl"), 20.0, "a ladder descent deals no fall damage");
}

/// The impulse protection of a wind charge must survive the flight however
/// long it takes: even with the 40-tick grace long gone, landing back at the
/// launch height deals nothing — `causeFallDamage` clamps the effective fall
/// at `impactY - entityY` before any damage is measured. The regression this
/// pins: the packet listener cleared `impulse_impact` the tick the grace hit
/// zero, so the landing fell back to full fall damage.
#[test]
fn a_wind_charge_landing_at_launch_height_after_the_grace_deals_nothing() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "ImpulseA");
    srv.tp("ImpulseA", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    // Arm the impulse exactly as a wind-charge blast would
    // (`setIgnoreFallDamageFromCurrentImpulse`, `LivingEntity`).
    {
        let p = srv.player_mut("ImpulseA");
        p.impulse_grace = 40;
        p.impulse_impact = Some(Vec3::new(8.5, 201.0, 8.5));
    }
    // Rise for a few ticks, hover past the end of the grace, then come back
    // down to the launch height — 55 airborne ticks in total.
    let mut y = 201.0_f64;
    for _ in 0..10 {
        y += 1.0;
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    for _ in 0..35 {
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    assert_eq!(srv.player("ImpulseA").impulse_grace, 0, "the 40-tick grace has run out mid-flight");
    assert!(
        srv.player("ImpulseA").impulse_impact.is_some(),
        "the impact point survives until the landing is measured"
    );
    while y > 201.0 {
        y = (y - 2.0).max(201.0);
        let ground = y <= 201.0;
        step(&mut c, &mut srv, 8.5, y, 8.5, ground);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.health("ImpulseA"), 20.0, "landing at the impact point deals nothing, however long the flight");
}

/// Landing BELOW the impact point once the grace ran out deals only the
/// drop measured from that point (`impactY - entityY`), not the full
/// fall the client accumulated.
#[test]
fn a_wind_charge_landing_below_launch_height_after_the_grace_is_reduced() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Carve a 4-deep pit at x=4 with a stone floor at y=196, so the landing
    // below the launch height is real ground.
    for x in 3..=5 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 196 {z} minecraft:stone"));
            for y in 197..=200 {
                srv.cmd(&format!("setblock {x} {y} {z} minecraft:air"));
            }
        }
    }
    let mut c = joined(&mut srv, "ImpulseB");
    srv.tp("ImpulseB", 4.5, 201.0, 8.5);
    c.pos = Vec3::new(4.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    {
        let p = srv.player_mut("ImpulseB");
        p.impulse_grace = 40;
        p.impulse_impact = Some(Vec3::new(4.5, 201.0, 8.5));
    }
    // Burn the grace in the air above the pit, then drop into it: a 4-block
    // effective fall deals floor(4 - 3) = 1, far below the ~7+ of the whole
    // descent.
    let mut y = 201.0_f64;
    for _ in 0..8 {
        y += 1.0;
        step(&mut c, &mut srv, 4.5, y, 8.5, false);
    }
    for _ in 0..35 {
        step(&mut c, &mut srv, 4.5, y, 8.5, false);
    }
    assert_eq!(srv.player("ImpulseB").impulse_grace, 0, "the grace has run out mid-flight");
    while y > 197.0 {
        y = (y - 2.0).max(197.0);
        let ground = y <= 197.0;
        step(&mut c, &mut srv, 4.5, y, 8.5, ground);
    }
    c.sync(&mut srv, 4);
    let hp = srv.health("ImpulseB");
    assert!(hp < 20.0, "landing below the impact point still hurts, got {hp}");
    assert!(hp >= 18.5, "but only the height below the impact point counts, got {hp}");
}

/// `minecraft:breeze_wind_charge` is the same impulse explosion as the
/// player's wind charge (`ServerPlayer.onExplosionHit`): its blast arms the
/// 40-tick grace and records the impact point instead of clearing them.
#[test]
fn a_breeze_wind_charge_blast_arms_the_impulse_protection() {
    use beichen_server::gameplay::entities;
    use beichen_server::level::LevelId;
    use mc_rules::explosion::BlockInteraction;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = joined(&mut srv, "BreezeVictim");
    srv.tp("BreezeVictim", 0.5, 201.0, 0.5);
    let pos = srv.player("BreezeVictim").pos;
    assert_eq!(srv.player("BreezeVictim").impulse_grace, 0, "no impulse before any blast");
    let charge = srv.summon_eid("minecraft:breeze_wind_charge", 0.5, 201.0, 0.5, "");
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(0.5, 201.0, 0.5),
        4.0,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(charge),
        None,
        false,
    );
    let p = srv.player("BreezeVictim");
    assert_eq!(p.impulse_grace, 40, "a breeze-wind-charge blast arms the 40-tick grace");
    assert!(p.impulse_impact.is_some(), "and records the impact point");
    let _ = pos;
}

/// Chaining a second mid-air wind charge higher than the first must keep the
/// lower launch impact Y so landing back at the original launch height deals
/// zero fall damage.
#[test]
fn chained_midair_wind_charge_keeps_lower_impact_y() {
    use beichen_server::gameplay::entities;
    use beichen_server::level::LevelId;
    use mc_rules::explosion::BlockInteraction;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "DoubleWC");
    srv.tp("DoubleWC", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);

    let pid = srv.eid("DoubleWC");

    // First wind-charge blast at launch height y=201.
    let wc1 = srv.summon_eid("minecraft:wind_charge", 8.5, 200.5, 8.5, "");
    entities::explode_at_owned_fx(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(8.5, 200.5, 8.5),
        1.2,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(wc1),
        Some(pid),
        false,
        mc_rules::explosion::WIND_CHARGE_CALCULATOR,
        entities::WIND_CHARGE_FX,
    );
    assert_eq!(srv.player("DoubleWC").impulse_impact.map(|v| v.y), Some(201.0));

    // Rise mid-air to y=208 and get hit by a second wind charge.
    let mut y = 201.0_f64;
    for _ in 0..7 {
        y += 1.0;
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    let wc2 = srv.summon_eid("minecraft:wind_charge", 8.5, y - 0.5, 8.5, "");
    entities::explode_at_owned_fx(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(8.5, y - 0.5, 8.5),
        1.2,
        "minecraft:explosion",
        BlockInteraction::Keep,
        Some(wc2),
        Some(pid),
        false,
        mc_rules::explosion::WIND_CHARGE_CALCULATOR,
        entities::WIND_CHARGE_FX,
    );
    assert_eq!(
        srv.player("DoubleWC").impulse_impact.map(|v| v.y),
        Some(201.0),
        "second mid-air wind charge must not raise the fall-damage floor"
    );

    // Fall back down to launch height y=201: zero fall damage.
    while y > 201.0 {
        y = (y - 1.5).max(201.0);
        step(&mut c, &mut srv, 8.5, y, 8.5, y <= 201.0);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.health("DoubleWC"), 20.0, "chained mid-air wind charge deals no fall damage at launch Y");
}

/// A player's own thrown `WindCharge` hitting its owner after `left_owner` latches
/// must deal 0.0 direct self-damage while still bursting for knockback.
#[test]
fn player_wind_charge_direct_self_hit_deals_no_damage() {
    use beichen_player::entity::store::{EntData, ThrowableKind};
    use beichen_server::gameplay::entities;
    use beichen_server::level::LevelId;
    use mc_protocol::item::ItemStack;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = joined(&mut srv, "SelfWC");
    srv.tp("SelfWC", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    let pid = srv.eid("SelfWC");

    let wc = entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            owner: Some(pid),
            life: 1,
            stack: ItemStack {
                item: mc_data::item::Item::from_name("minecraft:wind_charge").expect("wc"),
                count: 1,
                patch: Default::default(),
            },
            accel: 0.0,
        },
        Vec3::new(7.5, 201.9, 8.5),
        Vec3::new(1.5, 0.0, 0.0),
        0.0,
        0.0,
        Some(pid),
    );
    if let Some(e) = srv.server.entity_of_mut(wc) {
        e.owner = Some(pid);
        e.left_owner = true;
    }

    srv.tick_n(3);

    assert_eq!(srv.health("SelfWC"), 20.0, "player's own wind charge must deal 0.0 direct self-damage");
    assert!(
        srv.server.entity_of(wc).is_none_or(|e| e.removed),
        "wind charge should still burst and remove itself on impact"
    );
    assert!(
        srv.player("SelfWC").impulse_grace > 0,
        "burst should still arm fall-damage grace (got {})",
        srv.player("SelfWC").impulse_grace
    );
}

/// Lava the player only dips the edge of its box into is lava contact
/// (`EntityFluidInteraction`'s surface scan, `Entity`): the ignite and the
/// per-tick lava damage apply immediately. The regression this pins: only
/// the feet centre block was scanned, so a player overlapping lava with the
/// side of its box never burned.
#[test]
fn lava_touching_the_edge_of_the_hitbox_burns_immediately() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A lava pool at 8,201,8; the player stands centred on 9.2 so only the
    // western 0.1 of its box (width 0.6) overlaps the lava cell.
    srv.cmd("setblock 8 201 8 minecraft:lava");
    let mut c = joined(&mut srv, "EdgeBurn");
    srv.tp("EdgeBurn", 9.2, 201.0, 8.5);
    c.pos = Vec3::new(9.2, 201.0, 8.5);
    c.sync(&mut srv, 4);
    assert!(
        srv.player("EdgeBurn").fire_ticks >= 280,
        "edge contact with lava ignites for the lava ticks, got {}",
        srv.player("EdgeBurn").fire_ticks
    );
    assert!(srv.health("EdgeBurn") < 20.0, "and the lava damage lands inside the hurt cooldown");
}

/// A player standing on a floor whose box only hovers over a low lava flow
/// — the surface never reaches the box bottom — neither ignites nor burns.
#[test]
fn hovering_above_a_low_lava_flow_does_not_burn() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Level-7 flowing lava one block below the platform surface: its surface
    // is 7/9 above the cell floor, far under the player's feet.
    for x in 7..=9 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:air"));
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:lava[level=7]"));
        }
    }
    let mut c = joined(&mut srv, "LowLava");
    // Feet exactly on the rim of the pit: the box bottom is at 201.0, the
    // lava surface at 200 + 7/9 ≈ 200.78 — no contact.
    srv.tp("LowLava", 8.5, 201.0, 6.9);
    c.pos = Vec3::new(8.5, 201.0, 6.9);
    c.sync(&mut srv, 6);
    assert!(
        srv.player("LowLava").fire_ticks <= 0,
        "a box hovering above the low flow never ignites, got {}",
        srv.player("LowLava").fire_ticks
    );
    assert_eq!(srv.health("LowLava"), 20.0, "and takes no lava damage");
}

/// The `fireIgnite` immunity window: stepping into fire for a single tick
/// and back out never ignites — the window only ticks up by one — while
/// standing in the flame ignites once the window has closed.
#[test]
fn a_one_tick_fire_graze_never_ignites_but_sustained_contact_does() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 8 201 8 minecraft:fire");
    let mut c = joined(&mut srv, "Grazing");
    srv.tp("Grazing", 8.5, 201.0, 8.5);
    c.pos = Vec3::new(8.5, 201.0, 8.5);
    c.sync(&mut srv, 4);
    // One tick inside the flame, then back out: no ignition, and the window
    // re-arms on the following tick.
    srv.tick_n(1);
    assert!(
        srv.player("Grazing").fire_ticks <= 0,
        "a single tick in fire never ignites, got {}",
        srv.player("Grazing").fire_ticks
    );
    srv.tp("Grazing", 4.5, 201.0, 4.5);
    srv.tick_n(2);
    assert!(srv.player("Grazing").fire_ticks <= 0, "the player never caught fire");
    // Back in for the full window: the ramp closes after 20 contact ticks
    // and `igniteForSeconds(8)` lands.
    srv.tp("Grazing", 8.5, 201.0, 8.5);
    srv.tick_n(21);
    assert!(
        srv.player("Grazing").fire_ticks > 0,
        "sustained contact ignites once the immunity window closes, got {}",
        srv.player("Grazing").fire_ticks
    );
}

/// Powder snow is scanned over the whole player box (`PowderSnowBlock.entityInside`
/// runs for every block the box overlaps), not only the feet/above-feet centre
/// columns: a box whose side alone clips the cell registers as in powder snow.
#[test]
fn powder_snow_touching_the_edge_of_the_hitbox_freezes() {
    const NAME: &str = "EdgeSnow1216";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Powder snow at x 7..8, y 201..202, z 8..9. A player at x = 8.2 has box
    // x 7.9..8.5: only the western 0.1 clips the cell (feet block is x = 8).
    srv.cmd("setblock 7 201 8 minecraft:powder_snow");
    let _c = joined(&mut srv, NAME);
    srv.player_mut(NAME).pos = Vec3::new(8.2, 201.0, 8.5);
    srv.tick_n(2);
    assert!(
        srv.player(NAME).ticks_frozen > 0,
        "side overlap with powder snow must register as inside powder snow, ticks_frozen={}",
        srv.player(NAME).ticks_frozen
    );
}

/// Landing on powder snow from >= 7 blocks plays `PowderSnowBlock.fallOn`'s
/// big fall sound and deals no damage: `last_fall_distance` must survive
/// `tick_env`'s inside-block pass so `tick_fall` observes the banked landing.
#[test]
fn landing_on_powder_snow_plays_the_fall_sound() {
    const NAME: &str = "SnowFall1216";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Powder snow at (8,201,8); once fallDistance > 2.5 its collision shape is
    // the 0.9-high box with its top at 201.9 (`PowderSnowBlock`).
    srv.cmd("setblock 8 201 8 minecraft:powder_snow");
    let mut c = joined(&mut srv, NAME);
    srv.tp(NAME, 8.5, 211.9, 8.5);
    c.pos = Vec3::new(8.5, 211.9, 8.5);
    c.sync(&mut srv, 8);
    c.clear_journal();
    // Free-fall like `tests/fall.rs`: gravity 0.08, drag 0.98 per tick, land
    // on the powder snow collision top at y = 201.9.
    const LAND_Y: f64 = 201.9;
    let mut vy = 0.0_f64;
    let mut y = 211.9_f64;
    while y > LAND_Y {
        vy = (vy - 0.08) * 0.98;
        let next = y + vy;
        let (y_next, ground) = if next <= LAND_Y { (LAND_Y, true) } else { (next, false) };
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos {
                x: 8.5,
                y: y_next,
                z: 8.5,
                on_ground: ground,
                horizontal_collision: false,
            },
        );
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        srv.tick();
        c.pump(&mut srv);
        y = y_next;
    }
    c.pos = Vec3::new(8.5, LAND_Y, 8.5);
    c.sync(&mut srv, 4);
    let sounds: Vec<mc_protocol::item::SoundEvent> = c
        .all::<wp::Sound>()
        .into_iter()
        .map(|s| s.sound)
        .collect();
    let big = mc_protocol::item::SoundEvent::named("minecraft:entity.player.big_fall");
    assert!(
        sounds.contains(&big),
        "a >=7 block landing in powder snow must play PowderSnowBlock.fallOn's fall sound, got {sounds:?}"
    );
    assert_eq!(srv.health(NAME), 20.0, "PowderSnowBlock.fallOn deals no fall damage");
}

/// A box bottom exactly tangent to the lava surface (`surface == box.min_y`)
/// is above the fluid: lava contact requires the surface to reach past the
/// box bottom (`surface > min_y`), not `>=`.
#[test]
fn a_box_tangent_above_the_lava_surface_does_not_burn() {
    const NAME: &str = "LavaTangent1216";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 8 200 8 minecraft:lava[level=0]");
    let _c = joined(&mut srv, NAME);
    // `FlowingFluid.getOwnHeight`: a lava source is `8.0f / 9.0f` above the
    // block floor; `200 + 8/9` is the exact surface height.
    let surface = 200.0 + (8.0_f32 / 9.0_f32) as f64;
    srv.player_mut(NAME).pos = Vec3::new(8.5, surface, 8.5);
    srv.tick_n(2);
    assert!(
        srv.player(NAME).fire_ticks <= 0,
        "exact tangent contact above the lava surface must not ignite, fire_ticks={}",
        srv.player(NAME).fire_ticks
    );
    assert_eq!(srv.health(NAME), 20.0, "exact tangent contact above the lava surface must not burn");
}

/// Falling into a deep lava pool and bobbing/sinking while burning must halve
/// `fallDistance` every tick inside lava (`LavaFluid.entityInside`) so touching
/// the floor never triggers lethal accumulated fall damage.
#[test]
fn falling_and_bobbing_in_deep_lava_never_accumulates_lethal_fall_damage() {
    const NAME: &str = "LavaBob1219";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Disable fire damage so this assertion isolates fall damage exclusively.
    srv.cmd("gamerule fire_damage false");
    // Build a 6-deep lava column (stone floor at y=200, lava y=201..=206).
    for x in 7..=9 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:stone"));
            for y in 201..=206 {
                srv.cmd(&format!("setblock {x} {y} {z} minecraft:lava[level=0]"));
            }
        }
    }
    let mut c = joined(&mut srv, NAME);
    srv.tp(NAME, 8.5, 222.0, 8.5);
    c.pos = Vec3::new(8.5, 222.0, 8.5);
    c.sync(&mut srv, 4);

    // Free-fall 16 blocks to lava surface (y=206.0), then bob/sink downward
    // through 6 blocks of lava over 20 ticks before touching stone at y=201.0.
    let mut vy = 0.0_f64;
    let mut y = 222.0_f64;
    while y > 206.0 {
        vy = (vy - 0.08) * 0.98;
        y = (y + vy).max(206.0);
        step(&mut c, &mut srv, 8.5, y, 8.5, false);
    }
    for _ in 0..20 {
        y = (y - 0.25).max(201.0);
        step(&mut c, &mut srv, 8.5, y, 8.5, y <= 201.0);
    }
    // Land on the floor inside the lava pool.
    step(&mut c, &mut srv, 8.5, 201.0, 8.5, true);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.health(NAME),
        20.0,
        "bobbing/sinking inside deep lava must halve fall_distance each tick and deal no fall damage"
    );
}

/// Falling 20 blocks into 1-block-deep lava onto stone deals the full
/// landing fall damage: the banked landing snapshot is not halved again by
/// the same tick's lava reduction (`20 -> 17` damage, ~3 HP).
#[test]
fn falling_20_blocks_into_one_block_lava_deals_full_fall_damage() {
    const NAME: &str = "LavaShallow1219";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule fire_damage false");
    for x in 7..=9 {
        for z in 7..=9 {
            srv.cmd(&format!("setblock {x} 200 {z} minecraft:stone"));
            srv.cmd(&format!("setblock {x} 201 {z} minecraft:lava[level=0]"));
        }
    }
    let mut c = joined(&mut srv, NAME);
    srv.tp(NAME, 8.5, 221.0, 8.5);
    c.pos = Vec3::new(8.5, 221.0, 8.5);
    c.sync(&mut srv, 4);

    let mut vy = 0.0_f64;
    let mut y = 221.0_f64;
    while y > 201.0 {
        vy = (vy - 0.08) * 0.98;
        let next = y + vy;
        let (y_next, ground) = if next <= 201.0 { (201.0, true) } else { (next, false) };
        step(&mut c, &mut srv, 8.5, y_next, 8.5, ground);
        y = y_next;
    }
    c.sync(&mut srv, 4);
    let hp = srv.health(NAME);
    assert!(
        (hp - 3.0).abs() < 0.01,
        "20-block fall into 1-block lava must deal full fall damage (~17 dmg -> ~3 HP), got {hp}"
    );
}

/// Walking and sprinting down a 25-block staircase of `oak_stairs` and full
/// blocks must reset `fall_distance` on each step and never accumulate lethal
/// fall damage.
#[test]
fn descending_stairs_never_accumulates_lethal_fall_damage() {
    const NAME: &str = "StairWalk1219";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Build a 25-step oak_stairs staircase descending east from (0, 225) to (24, 201).
    for i in 0..25 {
        let x = i;
        let y = 225 - i;
        srv.cmd(&format!(
            "setblock {x} {y} 0 minecraft:oak_stairs[facing=west,half=bottom,shape=straight]"
        ));
    }
    let mut c = joined(&mut srv, NAME);
    // Start standing on the top stair (y=226.0, top face of the full back half).
    srv.tp(NAME, 0.5, 226.0, 0.5);
    c.pos = Vec3::new(0.5, 226.0, 0.5);
    c.sync(&mut srv, 4);

    for i in 1..25 {
        let x = i as f64 + 0.5;
        let y_top = (225 - i) as f64 + 1.0;
        // Brief airborne step-down tick followed by landing on the next stair.
        step(&mut c, &mut srv, x - 0.25, y_top + 0.5, 0.5, false);
        step(&mut c, &mut srv, x, y_top, 0.5, true);
    }
    c.sync(&mut srv, 4);
    assert_eq!(srv.player(NAME).fall_distance, 0.0);
    assert_eq!(srv.player(NAME).last_fall_distance, 0.0);
    assert_eq!(
        srv.health(NAME),
        20.0,
        "walking down a 25-step staircase must deal no fall damage"
    );
}
