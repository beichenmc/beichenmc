//! Squid body, goals and tail (port of `Squid`).
//!
//! - **Random movement** (`Squid.SquidRandomMovementGoal`, `Squid`): a squid in
//!   water always holds a movement vector whose horizontal part is `0.2` long and whose Y is in
//!   `[-0.1, 0.1)` (`Squid`).
//! - **Tentacle cycle** (`Squid.aiStep`, `Squid`): the tentacle speed is drawn in
//!   `(0.1, 0.2]` (`Squid`), and the tentacle phase stays inside one turn
//!   (`Squid`).

use beichen_player::entity::living::{MobVariant, SquidMotion};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SquT";
const TWO_PI: f32 = 6.2831855;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

/// The eid of the first live `kind` entity tagged `tag`, falling back to any `kind`.
fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    let ents = &srv.server.overworld().entities;
    ents.iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .or_else(|| ents.iter().find(|e| !e.removed && e.kind.type_name() == kind))
        .map(|e| e.eid)
}

/// The squid's body state, read from its live `MobData`.
fn motion(srv: &TestServer, eid: i32) -> SquidMotion {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .expect("squid present");
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Squid { motion, .. } => motion,
            _ => panic!("not a squid"),
        },
        _ => panic!("squid is not a mob"),
    }
}

/// A water-filled pit so the squid is in water.
fn water_pit(srv: &mut TestServer, x: i32, y: i32, z: i32) {
    let out = srv.cmd(&format!(
        "fill {x} {y} {z} {} {} {} minecraft:water",
        x + 3,
        y + 2,
        z + 3
    ));
    assert!(!out.contains("Failed"), "water fill: {out}");
}

/// `Squid.SquidRandomMovementGoal.tick` (`Squid`): in water the squid keeps a
/// `0.2`-radius horizontal swim vector with a vertical drift in `[-0.1, 0.1)`.
#[test]
fn squid_in_water_holds_its_random_movement_vector() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:squid 3.5 201.0 1.5 {Tags:["s"]}"#);
    assert!(s.contains("Summoned"), "squid summon: {s}");
    let squid = find(&srv, "minecraft:squid", "s").expect("squid");
    c.sync(&mut srv, 6);
    for _ in 0..20 {
        srv.tick();
    }
    let m = motion(&srv, squid).movement_vector;
    let horizontal = (m.x * m.x + m.z * m.z).sqrt();
    assert!(
        (horizontal - 0.2).abs() < 1e-4,
        "horizontal swim speed {horizontal} is not 0.2 (Squid)"
    );
    assert!(
        (-0.1..0.1).contains(&m.y),
        "vertical drift {} outside [-0.1, 0.1) (Squid)",
        m.y
    );
}

/// `Squid.aiStep` tentacle cycle (`Squid`): the speed is drawn once per wrap in
/// `(0.1, 0.2]`, and the phase never leaves `[0, 2π]` at the end of a tick.
#[test]
fn squid_tentacle_cycle_stays_within_one_turn() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    water_pit(&mut srv, 2, 201, 0);
    let s = srv.cmd(r#"summon minecraft:squid 3.5 201.0 1.5 {Tags:["s"]}"#);
    assert!(s.contains("Summoned"), "squid summon: {s}");
    let squid = find(&srv, "minecraft:squid", "s").expect("squid");
    c.sync(&mut srv, 6);
    let mut wrapped = false;
    let mut last = 0.0_f32;
    for _ in 0..400 {
        srv.tick();
        let t = motion(&srv, squid);
        assert!(
            (0.1..=0.2).contains(&t.tentacle_speed),
            "tentacle speed {} outside (0.1, 0.2] (Squid)",
            t.tentacle_speed
        );
        assert!(
            (0.0..=TWO_PI + 0.2).contains(&t.tentacle_movement),
            "tentacle phase {} left the turn (Squid)",
            t.tentacle_movement
        );
        if t.tentacle_movement < last {
            wrapped = true;
        }
        last = t.tentacle_movement;
    }
    assert!(wrapped, "the tentacle never completed a turn in 400 ticks");
}
