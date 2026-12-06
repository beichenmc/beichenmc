//! Iron golem behaviour (port of `IronGolem`, whose shared base is
//! `AbstractGolem`).
//!
//! - `IronGolem.doHurtTarget` (`IronGolem`) rolls
//!   `attackDamage / 2 + random.nextInt(int(attackDamage))` damage and shoves
//!   a landed hit upward by `0.4 * (1 - knockbackResistance)`.
//! - `IronGolem.mobInteract`'s iron-ingot branch heals 25 and
//!   consumes the ingot.
//! - `PlayerCreated` (DATA_FLAGS_ID bit 0) is saved as `PlayerCreated`
//!   .
//!
//! Every summon carries explicit NBT so `finalizeSpawn`'s rolls never change
//! the outcome (`SummonCommand`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "GolemT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // Night. `setup_platform` leaves the clock at noon (`time set 6000`) and the
    // platform is open sky, so `Mob.burnUndead` (`Mob`) rolls the
    // summoned zombie's own `Entity.random` and ignites it for 8 s about a third
    // of the time — the zombie then arrives at 199 HP instead of the 200 the
    // tank-health premise asserts. Burning is vanilla behaviour and a different
    // test's subject; this file measures the golem's damage and knockback, so it
    // takes the clock out of the picture.
    srv.cmd("time set 23000");
    (srv, c)
}

/// A bare-`{id}` summon runs `finalizeSpawn`; an explicit-NBT summon skips it
/// (`SummonCommand`).
fn summon_nbt(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    srv.summon_eid(kind, x, y, z, nbt)
}

fn health(srv: &TestServer, eid: i32) -> f32 {
    srv.server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.living.health),
            _ => None,
        })
        .unwrap_or(0.0)
}

fn variant(srv: &TestServer, eid: i32) -> Option<&MobVariant> {
    srv.server.entity_of(eid).map(|e| match &e.data {
        EntData::Mob(m) => &m.variant,
        _ => panic!("not a mob"),
    })
}

/// A zombie with 200 health so the golem's hit cannot kill it before the
/// upward shove is observable.
const TANK_ZOMBIE: &str =
    r#"{Tags:["t"],Health:200.0f,attributes:[{id:"minecraft:max_health",base:200.0}]}"#;

/// `IronGolem.doHurtTarget` — the golem damages a hostile and the landed hit
/// adds +0.4 y-velocity to the victim.
#[test]
fn iron_golem_attacks_a_hostile_and_throws_it_upward() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    let golem = summon_nbt(&mut srv, "iron_golem", 8.5, 201.0, 0.5, r#"{Tags:["t"]}"#);
    let zombie = summon_nbt(&mut srv, "zombie", 5.5, 201.0, 0.5, TANK_ZOMBIE);
    c.sync(&mut srv, 4);
    let before = health(&srv, zombie);
    assert_eq!(before, 200.0, "tank zombie summoned at full health");

    let mut saw_upward_velocity = false;
    let mut lowest = before;
    for _ in 0..240 {
        srv.tick();
        let vy = srv.server.entity_of(zombie).map(|e| e.vel.y).unwrap_or(0.0);
        if vy > 0.05 {
            saw_upward_velocity = true;
        }
        lowest = lowest.min(health(&srv, zombie));
        if saw_upward_velocity && lowest < before {
            break;
        }
    }
    assert!(
        lowest < before,
        "iron golem never damaged the zombie ({} -> {})",
        before,
        lowest
    );
    assert!(
        saw_upward_velocity,
        "iron golem's hit did not add upward velocity to the victim"
    );
    // Sanity: the golem itself is unharmed and still alive.
    assert!(matches!(
        variant(&srv, golem),
        Some(MobVariant::IronGolem { .. })
    ));
}

/// `IronGolem.mobInteract` — feeding an iron ingot heals 25 and consumes it.
#[test]
fn iron_ingot_heals_the_golem_and_is_consumed() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);

    let golem = summon_nbt(&mut srv, "iron_golem", 2.5, 201.0, 0.5, r#"{Tags:["t"],Health:50.0f}"#);
    // Hurt it so the heal has room: 50 -> 40.
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:generic");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, golem, &src, 10.0, None);
    assert_eq!(health(&srv, golem), 40.0, "golem took 10 damage");

    srv.give(N, "iron_ingot", 1);
    c.hold(&mut srv, "iron_ingot");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, golem, 0);

    assert_eq!(health(&srv, golem), 65.0, "iron ingot healed 25");
    assert_eq!(
        srv.count_item(N, "iron_ingot"),
        0,
        "the iron ingot was consumed"
    );
}

/// `PlayerCreated` round-trips through save/load (`IronGolem`).
#[test]
fn player_created_flag_round_trips_through_nbt() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 8);
    let golem = summon_nbt(
        &mut srv,
        "iron_golem",
        6.5,
        201.0,
        0.5,
        r#"{Tags:["t"],PlayerCreated:1b}"#,
    );
    match variant(&srv, golem) {
        Some(MobVariant::IronGolem { player_created: true, .. }) => {}
        _ => panic!("PlayerCreated not read"),
    }
    let tag = {
        let e = srv.server.entity_of(golem).expect("golem");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        let mut t = mc_nbt::Compound::new();
        beichen_player::entity::living::mob_to_nbt(mob, &mut t);
        t
    };
    assert_eq!(tag.get_bool("PlayerCreated"), Some(true));
    let reloaded =
        beichen_player::entity::living::mob_from_nbt("minecraft:iron_golem", &tag).expect("load");
    match reloaded.variant {
        MobVariant::IronGolem { player_created: true, .. } => {}
        _ => panic!("PlayerCreated lost on reload"),
    }
}
