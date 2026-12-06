//! `LivingEntity.setLastHurtMob` (`LivingEntity`) on the attack and projectile paths: the attacker keeps the
//! living target it last hit, stamped with its own tick count. Sites: `Player.attack` (`Player`),
//! `Mob.doHurtTarget` (`Mob`), and `AbstractArrow.onHitEntity` (`AbstractArrow`, before the
//! hurt, so the owner records the victim whether or not the hit lands).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const SHOOTER: &str = "LhmShoot";
const FEET_Y: f64 = 201.0;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 13000");
    srv
}

/// A mob's `last_hurt_mob` as `(target eid, stamp)`.
fn mob_last_hurt(srv: &TestServer, eid: i32) -> Option<(i32, i32)> {
    let e = srv.server.entity_of(eid).expect("mob");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    m.living.last_hurt_mob
}

/// A player-owned arrow flying along the x axis at height `aim_y`, from six blocks west of `victim_x` toward it.
fn fire_at(srv: &mut TestServer, owner: i32, victim_x: f64, aim_y: f64) -> i32 {
    let feet = Vec3::new(victim_x - 6.0, aim_y, 0.5);
    let aim = Vec3::new(victim_x, aim_y, 0.5);
    let d = Vec3::new(aim.x - feet.x, aim.y - feet.y, aim.z - feet.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 3.0;
    let vel = Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed);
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
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        Vec3::new(feet.x, feet.y + 0.25, feet.z),
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// A landed arrow hit records the cow as the shooter's last hurt mob, stamped with the shooter's own tick count.
#[test]
fn an_arrow_hit_records_the_living_victim_on_the_shooter() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, SHOOTER);
    srv.tp(SHOOTER, -6.5, FEET_Y, 0.5);
    srv.player_mut(SHOOTER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 8);
    let cow = srv.summon_eid("minecraft:cow", 0.5, FEET_Y, 0.5, "{}");
    let owner = srv.eid(SHOOTER);
    fire_at(&mut srv, owner, 0.5, FEET_Y + 0.9);
    for _ in 0..30 {
        srv.tick();
    }
    let (target, stamp) = srv.player(SHOOTER).last_hurt_mob.expect("the shot records a last hurt mob");
    assert_eq!(target, cow, "the cow is the shooter's last hurt mob");
    assert!(stamp <= srv.player(SHOOTER).tick_count, "the stamp is the shooter's own tick count");
}

/// `Player.attack` (`Player`): a landed melee hit on a cow records the cow.
#[test]
fn a_player_melee_hit_records_the_target() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, SHOOTER);
    srv.tp(SHOOTER, 0.5, FEET_Y, 0.5);
    srv.player_mut(SHOOTER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {SHOOTER}"));
    c.sync(&mut srv, 8);
    let cow = srv.summon_eid("minecraft:cow", 1.5, FEET_Y, 0.5, "{}");
    srv.tick_n(2);
    c.attack(&mut srv, cow);
    srv.tick_n(2);
    let (target, _) = srv.player(SHOOTER).last_hurt_mob.expect("the landed hit records a last hurt mob");
    assert_eq!(target, cow, "the cow is the player's last hurt mob");
}

/// `Mob.doHurtTarget` (`Mob`): a zombie's landed melee hit on the player records the player on the zombie.
#[test]
fn a_zombie_melee_hit_records_the_player_on_the_zombie() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, SHOOTER);
    srv.tp(SHOOTER, 0.5, FEET_Y, 0.5);
    srv.player_mut(SHOOTER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 8);
    let zombie = srv.summon_eid("minecraft:zombie", 1.5, FEET_Y, 0.5, "{}");
    let player_eid = srv.eid(SHOOTER);
    let mut hit = false;
    for _ in 0..200 {
        srv.tick();
        if srv.health(SHOOTER) < 20.0 {
            hit = true;
            break;
        }
    }
    assert!(hit, "the zombie lands a melee hit on the player");
    let (target, stamp) = mob_last_hurt(&srv, zombie).expect("the zombie's landed hit records its target");
    assert_eq!(target, player_eid, "the player is the zombie's last hurt mob");
    let e = srv.server.entity_of(zombie).expect("zombie");
    assert!(stamp <= e.tick_count, "the stamp is the zombie's own tick count");
}
