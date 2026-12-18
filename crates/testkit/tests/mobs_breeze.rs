//! Breeze behaviour (port of `Breeze` + `Shoot` +
//! `BreezeWindCharge`).
//!
//! - `Shoot` (`Shoot`): the breeze charges ~16 ticks and fires a
//!   `BreezeWindCharge` at the target within 16 blocks, then a 10-tick
//!   cooldown.
//! - `BreezeWindCharge.RADIUS` is 3.0 (`BreezeWindCharge`): the
//!   knockback-only burst covers three times the player wind charge's 1.2 and
//!   shoves nearby entities away.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_testkit::{FakeClient, TestServer};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world::SetEntityData;

const N: &str = "BreezeT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// The breeze fires a `BreezeWindCharge` at the player and the 3.0-radius
/// burst knocks the player (velocity change through the burst).
#[test]
fn breeze_fires_a_wind_charge_that_knocks_the_player() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "breeze summon: {out}");
    c.sync(&mut srv, 2);

    let mut saw_charge = false;
    let mut knocked = false;
    let mut lowest = 20.0f32;
    for _ in 0..120 {
        srv.tick();
        saw_charge |= srv
            .server
            .overworld()
            .entities
            .iter()
            .any(|e| matches!(
                &e.data,
                EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. }
            ) && !e.removed);
        let p = srv.player(N);
        if p.delta.x.abs() > 0.05 || p.delta.y.abs() > 0.05 || p.delta.z.abs() > 0.05 {
            knocked = true;
        }
        lowest = lowest.min(srv.health(N));
        if saw_charge && knocked {
            break;
        }
    }
    assert!(saw_charge, "the breeze never fired a breeze wind charge");
    assert!(
        knocked,
        "the breeze wind charge burst never knocked the player"
    );
    // The burst never damages (BREEZE_WIND_CHARGE_CALCULATOR,
    // AbstractWindCharge). The charge's 1.0 direct hit
    // (AbstractWindCharge) lands only when the launch spread does
    // (Projectile), so a miss leaves health at 20.
    assert!(lowest >= 19.0, "the burst damaged the player ({lowest})");
}

/// Breeze centre x, four blocks east of `spawn_arrow`'s start.
const BREEZE_X: f64 = 24.0;

/// An ownerless arrow (`AbstractArrow` full draw, 3.0 blocks/tick) flying east from `x`,
/// level with the breeze's box (feet 201.0, height 1.77): at 201.25 the arrow falls under its bottom face.
fn spawn_arrow(srv: &mut TestServer, x: f64) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 1,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: None,
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(x, 201.9, 0.5),
        Vec3::new(3.0, 0.0, 0.0),
        0.0,
        0.0,
        None,
    )
}

fn breeze_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("the breeze is tracked").data {
        EntData::Mob(m) => m.living.health,
        _ => panic!("entity {eid} is not a mob"),
    }
}

/// `Projectile.hitTargetOrDeflectSelf` (`Projectile`) with
/// `Breeze.PROJECTILE_DEFLECTION` (`Breeze`): an arrow flying into a breeze is
/// turned around by `ProjectileDeflection.REVERSE` (velocity scaled by -0.5,
/// `ProjectileDeflection`), the breeze takes no damage, and the arrow is not
/// discarded (`AbstractArrow`).
#[test]
fn breeze_deflects_an_arrow_without_taking_the_hit() {
    let (mut srv, _c) = boot();
    // `NoAI:1b` keeps the breeze at its spawn point, so the arrow's line is fixed.
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let arrow = spawn_arrow(&mut srv, 20.0);
    let health0 = breeze_health(&srv, breeze);
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
    let a = srv.server.entity_of(arrow).expect("the arrow is tracked");
    assert!(!a.removed, "a deflected arrow is not discarded");
    assert_eq!(a.last_deflected_by, Some(breeze), "the breeze is recorded as the deflector");
    assert!(
        a.vel.x < 0.0 && a.vel.x > -1.5,
        "REVERSE turns 3.0 into -1.5 before drag: got {}",
        a.vel.x
    );
}

/// `Projectile.hitTargetOrDeflectSelf` (`Projectile`): a projectile already
/// deflected by this breeze (`lastDeflectedBy`) is not reversed again, yet the breeze still
/// stops the hit, so the arrow keeps its eastward velocity and the breeze stays unhurt.
#[test]
fn breeze_does_not_reverse_a_projectile_it_already_deflected() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let arrow = spawn_arrow(&mut srv, 20.0);
    srv.server.entity_of_mut(arrow).expect("the arrow is tracked").last_deflected_by = Some(breeze);
    let health0 = breeze_health(&srv, breeze);
    for _ in 0..4 {
        srv.tick();
    }
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
    let a = srv.server.entity_of(arrow).expect("the arrow is tracked");
    assert!(a.vel.x > 0.0, "the gate skips REVERSE: got {}", a.vel.x);
    assert_eq!(a.last_deflected_by, Some(breeze));
}

/// Spawns a projectile at `(x, 201.9, 0.5)`, level with the breeze's box, with velocity `vel`.
fn spawn_projectile(srv: &mut TestServer, data: EntData, x: f64, vel: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        data,
        Vec3::new(x, 201.9, 0.5),
        vel,
        0.0,
        0.0,
        None,
    )
}

/// Ticks until `eid` records a breeze deflection (`lastDeflectedBy`), at most `max` ticks.
fn tick_until_deflected(srv: &mut TestServer, eid: i32, max: usize) {
    for _ in 0..max {
        srv.tick();
        if srv.server.entity_of(eid).is_some_and(|e| e.last_deflected_by.is_some()) {
            return;
        }
    }
}

fn item_stack(name: &str) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).expect("item exists"),
        count: 1,
        patch: Default::default(),
    }
}

/// `AbstractHurtingProjectile.onDeflection` (`AbstractHurtingProjectile`) with
/// `byAttack = false`: a breeze turns a small fireball around (`Breeze`) and halves
/// its push from 0.1 to 0.05 (`INITAL_ACCELERATION_POWER` times `DEFLECTION_SCALE`). The breeze
/// takes no hit and the fireball is not discarded.
#[test]
fn breeze_deflects_a_small_fireball_and_halves_its_push() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let fireball = spawn_projectile(
        &mut srv,
        EntData::SmallFireball { owner: None, life: 0 },
        20.5,
        Vec3::new(1.0, 0.0, 0.0),
    );
    let health0 = breeze_health(&srv, breeze);
    tick_until_deflected(&mut srv, fireball, 12);
    let f = srv.server.entity_of(fireball).expect("the fireball is tracked");
    assert_eq!(f.last_deflected_by, Some(breeze), "the breeze deflects the fireball");
    assert!(!f.removed, "a deflected fireball is not discarded");
    assert!(f.vel.x < 0.0, "the fireball flies back out: got {}", f.vel.x);
    assert!(
        (f.acceleration_power - 0.05).abs() < 1e-9,
        "onDeflection halves the push: got {}",
        f.acceleration_power
    );
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
}

/// `Projectile.hitTargetOrDeflectSelf` (`Projectile`) for a snowball: the breeze
/// turns it around instead of `Snowball.onHitEntity` (`Snowball`), and the snowball
/// is not discarded.
#[test]
fn breeze_deflects_a_snowball_and_it_keeps_flying() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let snowball = spawn_projectile(
        &mut srv,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: None,
            life: 0,
            stack: item_stack("minecraft:snowball"),
            accel: 0.0,
        },
        20.5,
        Vec3::new(1.0, 0.0, 0.0),
    );
    let health0 = breeze_health(&srv, breeze);
    tick_until_deflected(&mut srv, snowball, 12);
    let s = srv.server.entity_of(snowball).expect("the snowball is tracked");
    assert_eq!(s.last_deflected_by, Some(breeze), "the breeze deflects the snowball");
    assert!(!s.removed, "a deflected snowball is not discarded");
    assert!(s.vel.x < 0.0, "the snowball flies back out: got {}", s.vel.x);
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
}

/// `FireworkRocketEntity`: a breeze turns a flying rocket around instead of
/// exploding it on the breeze (`onHitEntity`, `FireworkRocketEntity`).
#[test]
fn breeze_deflects_a_firework_rocket_instead_of_exploding_it() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let rocket = entities::spawn_firework(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(20.5, 201.9, 0.5),
        None,
        None,
        &item_stack("minecraft:firework_rocket"),
    );
    srv.server.entity_of_mut(rocket).expect("the rocket is tracked").vel = Vec3::new(1.0, 0.0, 0.0);
    let health0 = breeze_health(&srv, breeze);
    tick_until_deflected(&mut srv, rocket, 12);
    let r = srv.server.entity_of(rocket).expect("the rocket is tracked");
    assert_eq!(r.last_deflected_by, Some(breeze), "the breeze deflects the rocket");
    assert!(!r.removed, "a deflected rocket does not explode on the breeze");
    assert!(r.vel.x < 0.0, "the rocket flies back out: got {}", r.vel.x);
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
}

/// `Breeze.deflection` (`Breeze`): a wind charge is never turned around. It hits
/// the breeze as a normal wind charge (`AbstractWindCharge.onHitEntity`) and bursts.
/// The burst only knocks back (`AbstractWindCharge`, `damagesEntities` false), so the
/// hit is the charge's 1.0. `NoGravity` keeps the knocked-back breeze in the air, so a landing's
/// ordinary fall damage (`Breeze.causeFallDamage`, `Breeze`) cannot count as it.
#[test]
fn breeze_does_not_deflect_a_wind_charge() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b,NoGravity:1b}");
    let health0 = breeze_health(&srv, breeze);
    let charge = spawn_projectile(
        &mut srv,
        EntData::Throwable {
            kind: ThrowableKind::WindCharge,
            owner: None,
            life: 0,
            stack: item_stack("minecraft:wind_charge"),
            accel: 0.0,
        },
        20.5,
        Vec3::new(1.0, 0.0, 0.0),
    );
    for _ in 0..12 {
        srv.tick();
    }
    let entity = srv.server.entity_of(charge);
    assert!(entity.map_or(true, |e| e.last_deflected_by.is_none()), "a wind charge is never turned around");
    assert!(entity.map_or(true, |e| e.removed), "the wind charge bursts on the breeze");
    assert_eq!(breeze_health(&srv, breeze), health0 - 1.0, "the wind charge hits for 1.0 (AbstractWindCharge)");
}

/// `ShulkerBullet.tick` (`ShulkerBullet`): a bullet homing on a breeze hits it,
/// so the breeze turns the bullet around (`hitTargetOrDeflectSelf`) without the 4.0 hit or the
/// levitation (`ShulkerBullet`), and the bullet keeps flying.
#[test]
fn breeze_deflects_a_shulker_bullet_homing_into_it() {
    let (mut srv, _c) = boot();
    let breeze = srv.summon_eid("minecraft:breeze", BREEZE_X, 201.0, 0.5, "{NoAI:1b}");
    let bullet = spawn_projectile(
        &mut srv,
        EntData::ShulkerBullet {
            owner: None,
            target: Some(breeze),
            move_dir: 0xFF,
            flight_steps: 0,
            td_x: 0.5,
            td_y: 0.0,
            td_z: 0.0,
        },
        20.5,
        Vec3::new(0.5, 0.0, 0.0),
    );
    let health0 = breeze_health(&srv, breeze);
    tick_until_deflected(&mut srv, bullet, 40);
    let b = srv.server.entity_of(bullet).expect("the bullet is tracked");
    assert_eq!(b.last_deflected_by, Some(breeze), "the breeze deflects the bullet");
    assert!(!b.removed, "a deflected bullet keeps flying");
    assert!(b.vel.x < 0.0, "the bullet flies back out: got {}", b.vel.x);
    assert_eq!(breeze_health(&srv, breeze), health0, "the breeze takes no hit");
}

/// The breeze's jump machine state (`BreezeAi` FIGHT, `LongJump`).
fn jump_of(srv: &TestServer, eid: i32) -> beichen_player::entity::living::BreezeJump {
    match &srv.server.entity_of(eid).expect("breeze").data {
        EntData::Mob(m) => match m.variant {
            beichen_player::entity::living::MobVariant::Breeze { jump, .. } => jump,
            _ => panic!("not a breeze"),
        },
        _ => panic!("breeze is not a mob"),
    }
}

fn breeze_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:breeze" && !e.removed)
        .map(|e| e.eid)
        .expect("a breeze")
}

/// `LongJump.canRun` → `start` (INHALING, `LongJump`) → `tick`'s launch
/// (LONG_JUMPING) → the landing sets `BREEZE_JUMP_COOLDOWN` 10 and
/// `BREEZE_SHOOT` 100.
#[test]
fn breeze_long_jumps_toward_the_player_and_lands_with_its_memories() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let breeze = breeze_eid(&srv);

    let mut saw_inhaling = false;
    let mut saw_airborne = false;
    let mut launch_vy = 0.0f64;
    let mut landed = None;
    for _ in 0..400 {
        srv.tick();
        let j = jump_of(&srv, breeze);
        saw_inhaling |= j.pose == beichen_player::entity::living::BreezePose::Inhaling;
        if j.pose == beichen_player::entity::living::BreezePose::LongJumping {
            if !saw_airborne {
                // The launch vector is written as the velocity (`LongJump`).
                let e = srv.server.entity_of(breeze).expect("breeze");
                launch_vy = e.vel.y;
            }
            saw_airborne = true;
        }
        if saw_airborne && j.pose == beichen_player::entity::living::BreezePose::Standing {
            landed = Some(j);
            break;
        }
    }
    assert!(saw_inhaling, "the breeze never started inhaling for a jump");
    assert!(saw_airborne, "the breeze never left the ground in a long jump");
    let j = landed.expect("the breeze landed");
    assert!(launch_vy > 0.0, "the launch velocity lifts the breeze: {launch_vy}");
    assert_eq!(j.cooldown, 10, "a landing unhurt arms the 10-tick jump cooldown");
    assert!(j.shoot > 0 && j.shoot <= 100, "BREEZE_SHOOT armed for 100 ticks: {}", j.shoot);
}

/// `Slide.start` (`Slide`): the breeze stands, its navigation takes a
/// path to the chosen point, and the FIGHT pass is held until the walk completes.
/// `LongJump.tooCloseForJump` (`distanceTo - 4 <= 0`, a breeze 3 blocks from the
/// player) refuses the jump, so the priority-4 `Slide` is the behaviour that starts.
#[test]
fn breeze_slides_to_a_point_when_too_close_to_jump() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 3.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let breeze = breeze_eid(&srv);

    let mut slid = false;
    let mut returned_standing = false;
    for _ in 0..600 {
        srv.tick();
        let j = jump_of(&srv, breeze);
        let walking = match &srv.server.entity_of(breeze).expect("breeze").data {
            EntData::Mob(m) => !m.ai.navigation.is_done(),
            _ => false,
        };
        if walking && j.pose == beichen_player::entity::living::BreezePose::Sliding {
            slid = true;
        } else if slid && j.pose == beichen_player::entity::living::BreezePose::Standing {
            returned_standing = true;
            break;
        }
    }
    assert!(slid, "the breeze never started a slide walk");
    assert!(returned_standing, "the breeze never returned to Standing after the slide finished");
}

/// `LongJump.stop` erases `BREEZE_JUMP_TARGET` once the jump ends (`LongJump`), and the landing's cooldown
/// keeps the behaviour from starting again: its entry memories must be absent (`LongJump`).
#[test]
fn breeze_does_not_re_jump_on_the_landed_target() {
    use beichen_player::entity::living::BreezePose;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let breeze = breeze_eid(&srv);
    let mut airborne = false;
    let mut landed = None;
    for _ in 0..400 {
        srv.tick();
        let j = jump_of(&srv, breeze);
        airborne |= j.pose == BreezePose::LongJumping;
        if airborne && j.pose == BreezePose::Standing {
            landed = Some(j);
            break;
        }
    }
    let j = landed.expect("the breeze landed");
    assert_eq!(j.target, None, "the landing stops the jump and erases BREEZE_JUMP_TARGET (LongJump)");
    for _ in 0..5 {
        srv.tick();
        let j = jump_of(&srv, breeze);
        assert!(j.pose != BreezePose::Inhaling, "no new jump while BREEZE_JUMP_COOLDOWN is set: {j:?}");
    }
}

/// `LongJump.tick` with no launch vector that reaches the target (`LongJump`): the breeze stands, and the
/// `stop` that follows erases the target, so it does not inhale again on the same stale target.
#[test]
fn breeze_drops_a_target_it_cannot_launch_to() {
    use beichen_player::entity::living::{BreezePose, MobVariant};
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let breeze = breeze_eid(&srv);
    // A target 60 blocks away is out of reach for every allowed launch angle (`LongJump.calculateOptimalJumpVector`).
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == breeze).map(|e| &mut e.data) {
        if let MobVariant::Breeze { jump, .. } = &mut m.variant {
            jump.pose = BreezePose::Inhaling;
            jump.inhaling = 0;
            jump.target = Some(mc_data::math::BlockPos::new(60, 201, 60));
        }
    }
    srv.tick();
    let j = jump_of(&srv, breeze);
    assert_eq!(j.pose, BreezePose::Standing, "no launch vector: the breeze stands (LongJump)");
    assert_eq!(j.target, None, "the stop after a failed solve erases the target, so no re-inhale loop");
}

fn wind_charge_y(srv: &TestServer) -> Option<f64> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(&e.data, EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. }))
        .map(|e| e.pos.y)
}

/// `Shoot.tick` launches from `Breeze.getFiringYPosition()` (`Breeze`: feet + bbHeight/2 + 0.3, with the
/// 1.77 box of `EntityTypes`), and `BreezeWindCharge` starts there (`BreezeWindCharge`). The store keeps
/// the physics centre, so the 0.3125 box adds half its height.
#[test]
fn breeze_fires_its_charge_from_the_firing_point() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    // Pin the jump's cooldown and arm `BREEZE_SHOOT` so the breeze stays put and only the shot is measured.
    let breeze = breeze_eid(&srv);
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == breeze).map(|e| &mut e.data) {
        if let beichen_player::entity::living::MobVariant::Breeze { jump, .. } = &mut m.variant {
            jump.cooldown = 10_000;
            jump.shoot = 10_000;
        }
    }
    let mut y = None;
    for _ in 0..80 {
        srv.tick();
        if let Some(v) = wind_charge_y(&srv) {
            y = Some(v);
            break;
        }
    }
    let y = y.expect("the breeze fires a wind charge at the player");
    // 201.0 + 1.77 / 2 + 0.30000001192092896 = 202.185; the centre sits half of 0.3125 above it.
    assert!((y - 202.341).abs() < 0.2, "the charge starts at the firing point (about 202.34): {y}");
}

/// `Sensor`'s `forCombat().range(16)` (`Sensor`): a player 20 blocks away is no attack target, so the breeze neither
/// charges nor long-jumps at it.
#[test]
fn breeze_ignores_a_player_beyond_sixteen_blocks() {
    use beichen_player::entity::living::BreezePose;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    // The platform is x, z in -15..=15 (`setup_platform`): the player stands 23 blocks from the breeze, out of range.
    srv.tp(N, -14.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let breeze = breeze_eid(&srv);
    let mut fired = false;
    let mut jumped = false;
    for _ in 0..80 {
        srv.tick();
        fired |= wind_charge_y(&srv).is_some();
        let pose = jump_of(&srv, breeze).pose;
        jumped |= pose == BreezePose::Inhaling || pose == BreezePose::LongJumping;
    }
    assert!(!fired, "no charge at a player 20 blocks away");
    assert!(!jumped, "no long jump at a player 20 blocks away");
}

/// `Sensing.hasLineOfSight` (`TargetingConditions.test`, `checkLineOfSight`): a stone wall between the breeze and the
/// player keeps the player out of `ATTACK_TARGET`, so the breeze does not fire.
#[test]
fn breeze_does_not_fire_at_a_player_behind_a_wall() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    for y in 201..=203 {
        srv.cmd(&format!("setblock 4 {y} 0 minecraft:stone"));
    }
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let mut fired = false;
    for _ in 0..80 {
        srv.tick();
        fired |= wind_charge_y(&srv).is_some();
    }
    assert!(!fired, "the wall blocks the line of sight, so the breeze never fires");
}

/// Summons a breeze at x 8.5 and an iron golem three blocks east of it. The player is a spectator, so no player is a target.
fn breeze_and_golem(srv: &mut TestServer) {
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let out = srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "breeze summon: {out}");
    let out = srv.cmd(r#"summon minecraft:iron_golem 11.5 201.0 0.5 {Tags:["g"],NoAI:1b}"#);
    assert!(out.contains("Summoned"), "golem summon: {out}");
}

/// `Breeze.canAttack` (`Breeze`) accepts an iron golem as well as a player, so a breeze with no player in
/// reach fires at the golem in range.
#[test]
fn breeze_fires_at_an_iron_golem_with_no_player_in_reach() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    breeze_and_golem(&mut srv);
    c.sync(&mut srv, 2);
    let mut fired = false;
    for _ in 0..120 {
        srv.tick();
        fired |= wind_charge_y(&srv).is_some();
    }
    assert!(fired, "the breeze never fired at the iron golem in reach");
}

/// `Shoot`: `breeze.playSound(BREEZE_SHOOT, 1.5F, 1.0F)`, the shot sound at volume 1.5 from the HOSTILE source.
#[test]
fn breeze_fires_every_thirty_ticks_with_the_shooting_pose() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    let breeze = breeze_eid(&srv);
    // Keep the jump machine idle and arm `BREEZE_SHOOT` so only the `Shoot` cycle runs
    // and the pose/metadata sequence is clean.
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == breeze).map(|e| &mut e.data) {
        if let beichen_player::entity::living::MobVariant::Breeze { jump, .. } = &mut m.variant {
            jump.cooldown = 100_000;
            jump.shoot = 100_000;
        }
    }
    c.clear_journal();

    let last_pose = |c: &FakeClient, eid: i32| -> Option<i32> {
        c.all::<SetEntityData>()
            .into_iter()
            .filter(|p| p.id == eid)
            .flat_map(|p| p.items)
            .filter(|it| it.index == 6)
            .filter_map(|it| match it.value {
                EntityDataValue::Pose(p) => Some(p),
                _ => None,
            })
            .next_back()
    };

    let mut seen_charges = std::collections::HashSet::new();
    let mut shot_ticks = Vec::new();
    let mut pose_before_shot = None;
    let mut pose_after_shot = None;
    let mut pose_after_recovery = None;
    let mut pose_next_charge = None;
    for tick in 1..=90 {
        c.sync(&mut srv, 1);
        for e in srv.server.overworld().entities.iter() {
            if matches!(
                &e.data,
                EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. }
            ) && !e.removed
                && seen_charges.insert(e.eid)
            {
                shot_ticks.push(tick);
            }
        }
        // The tracker flushes a metadata write on the following tick's
        // sendChanges pass, so a pose written at tick N arrives in the
        // journal after `c.sync(1)` for tick N + 1.
        match tick {
            15 => pose_before_shot = last_pose(&c, breeze),
            16 => pose_after_shot = last_pose(&c, breeze),
            21 => pose_after_recovery = last_pose(&c, breeze),
            32 => pose_next_charge = last_pose(&c, breeze),
            _ => {}
        }
    }
    assert!(shot_ticks.len() >= 3, "breeze should fire three times in 90 ticks, got {shot_ticks:?}");
    assert_eq!(shot_ticks[0], 16, "the fire tick is the 16th tick of the 20-tick shooting window (15 charge + 1 fire)");
    for w in shot_ticks.windows(2) {
        assert_eq!(
            w[1] - w[0],
            30,
            "the Shoot cycle is 15 charge + 1 fire + 4 recovery + 10 cooldown = 30 ticks, got {shot_ticks:?}"
        );
    }
    assert_eq!(pose_before_shot, Some(beichen_player::pose::SHOOTING), "Pose.SHOOTING while charging");
    assert_eq!(pose_after_shot, Some(beichen_player::pose::SHOOTING), "Pose.SHOOTING on the fire tick");
    assert_eq!(pose_after_recovery, Some(beichen_player::pose::STANDING), "Pose.STANDING after the 4 recovery ticks");
    assert_eq!(pose_next_charge, Some(beichen_player::pose::SHOOTING), "Pose.SHOOTING when the next charge starts");
}
#[test]
fn the_breeze_shot_sound_is_at_volume_1_5() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    breeze_and_golem(&mut srv);
    c.sync(&mut srv, 2);
    c.clear_journal();
    for _ in 0..120 {
        srv.tick();
    }
    c.sync(&mut srv, 4);
    let shots: Vec<_> = c
        .all::<mc_protocol::packets::play_clientbound_world::Sound>()
        .into_iter()
        .filter(|s| s.sound == mc_protocol::item::SoundEvent::named("minecraft:entity.breeze.shoot"))
        .collect();
    assert!(!shots.is_empty(), "the breeze shot is heard");
    for s in &shots {
        assert!((s.volume - 1.5).abs() < 1e-4, "the shot is at volume 1.5, got {}", s.volume);
        assert_eq!(s.source, 5, "a breeze is a Monster: HOSTILE source (Monster)");
    }
}

/// C7 regression: a Breeze must NOT act as a nonstop 30-tick turret. Without
/// `BREEZE_SHOOT` (`jump.shoot > 0`) or while in a non-standing pose (`Inhaling`,
/// `LongJumping`, `Sliding`), it must not fire — following the vanilla jump/slide
/// → shoot window → jump/slide rhythm.
#[test]
fn breeze_gates_shooting_on_shoot_memory_and_standing_pose() {
    use beichen_player::entity::living::BreezePose;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:breeze 8.5 201.0 0.5 {Tags:["t"]}"#);
    c.sync(&mut srv, 2);
    let breeze = breeze_eid(&srv);

    // 1. While `jump.shoot == 0` and jumping is disabled (`cooldown` pinned),
    // the breeze must NEVER fire.
    if let Some(EntData::Mob(m)) = srv
        .server
        .overworld_mut()
        .entities
        .iter_mut()
        .find(|e| e.eid == breeze)
        .map(|e| &mut e.data)
    {
        if let beichen_player::entity::living::MobVariant::Breeze { jump, .. } = &mut m.variant {
            jump.cooldown = 10_000;
            jump.shoot = 0;
        }
    }
    for _ in 0..60 {
        srv.tick();
        assert!(
            wind_charge_y(&srv).is_none(),
            "breeze must not shoot when BREEZE_SHOOT memory is 0"
        );
    }

    // 2. Release jump cooldown: breeze must LongJump first, NEVER fire mid-jump
    // or while inhaling, then fire only after landing arms `BREEZE_SHOOT`.
    if let Some(EntData::Mob(m)) = srv
        .server
        .overworld_mut()
        .entities
        .iter_mut()
        .find(|e| e.eid == breeze)
        .map(|e| &mut e.data)
    {
        if let beichen_player::entity::living::MobVariant::Breeze { jump, .. } = &mut m.variant {
            jump.cooldown = 0;
        }
    }
    let mut saw_jump = false;
    let mut saw_shot_after_land = false;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..160 {
        srv.tick();
        let j = jump_of(&srv, breeze);
        if matches!(j.pose, BreezePose::Inhaling | BreezePose::LongJumping) {
            saw_jump = true;
        }
        for e in srv.server.overworld().entities.iter() {
            if !e.removed
                && matches!(
                    &e.data,
                    EntData::Throwable { kind: ThrowableKind::BreezeWindCharge, .. }
                )
                && seen.insert(e.eid)
            {
                assert_eq!(
                    j.pose,
                    BreezePose::Standing,
                    "breeze must never fire mid-jump/inhale/slide (pose={:?})",
                    j.pose
                );
                assert!(saw_jump, "breeze must complete a jump before firing");
                saw_shot_after_land = true;
            }
        }
        if saw_shot_after_land {
            break;
        }
    }
    assert!(saw_jump, "breeze should long-jump first");
    assert!(saw_shot_after_land, "breeze should fire during BREEZE_SHOOT window after landing");
}

#[test]
fn dying_breeze_cancels_charged_shot_and_never_fires() {
    use beichen_player::entity::living::BreezePose;
    use beichen_server::gameplay::mobs as server_mobs;

    let (mut srv, mut c) = boot();
    let breeze = srv.summon_eid(
        "minecraft:breeze",
        8.5,
        201.0,
        0.5,
        "{PersistenceRequired:1b,Silent:1b}",
    );
    c.sync(&mut srv, 2);

    // Arm a shot mid-windup (just before the fire tick).
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(breeze).map(|e| &mut e.data) {
        if let beichen_player::entity::living::MobVariant::Breeze { charge_ticks, jump, .. } = &mut mob.variant {
            *charge_ticks = 6;
            jump.shoot = 100;
            jump.pose = BreezePose::Standing;
        }
    }

    // Kill the breeze so it enters its 20-tick death animation (`death_time > 0`).
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, breeze, &src, 100.0, None);

    // Dead/dying breeze must not deflect projectiles either.
    let arrow = spawn_arrow(&mut srv, 8.5);
    assert!(
        !server_mobs::breeze::deflects_projectile(&srv.server, breeze, arrow),
        "dead/dying breeze must not deflect projectiles"
    );

    // Even direct `shoot()` must refuse a dead/dying breeze.
    server_mobs::breeze::shoot(&mut srv.server, breeze, Vec3::new(0.5, 202.0, 0.5));

    for _ in 0..20 {
        srv.tick();
        assert!(
            wind_charge_y(&srv).is_none(),
            "dead/dying breeze must never fire a wind charge after dying"
        );
    }

    if let Some(e) = srv.server.entity_of(breeze) {
        if let EntData::Mob(mob) = &e.data {
            if let beichen_player::entity::living::MobVariant::Breeze { charge_ticks, .. } = mob.variant {
                assert_eq!(charge_ticks, 0, "pending breeze shot must be cancelled on death");
            }
        }
    }
}
