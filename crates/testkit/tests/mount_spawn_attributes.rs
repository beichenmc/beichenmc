//! Adversarial horse-family spawn-attribute edge case from the UHC mount
//! review: `randomizeAttributes`.
//!
//! Vanilla anchors:
//! - `Horse.randomizeAttributes` (`Horse`) sets health, speed and
//!   jump from `generateMaxHealth(random::nextInt)`,
//!   `generateSpeed(random::nextDouble)` and
//!   `generateJumpStrength(random::nextDouble)`, the generators at
//!   `AbstractHorse`:
//!   health `15 + nextInt(8) + nextInt(9)` → 15..=30,
//!   speed `(0.45 + 3 × nextDouble × 0.3) × 0.25` → 0.1125..=0.3375,
//!   jump `0.4 + 3 × nextDouble × 0.2` → 0.4..=1.0.
//! - `AbstractChestedHorse.randomizeAttributes`: the health pair only.
//! - `SkeletonHorse.randomizeAttributes` (`SkeletonHorse`): the jump
//!   roll only.
//! - `ZombieHorse.randomizeAttributes` (`ZombieHorse`): jump then
//!   speed, no health.
//!
//! Every summon here is NBT-FREE on purpose: the `/summon … {nbt}` path
//! deliberately skips `finalizeSpawn` (`command/entity_cmds.rs:12`), so an
//! NBT summon would keep the deterministic base attributes and prove nothing.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::equine_breed::{MAX_HEALTH, MAX_JUMP_STRENGTH, MAX_MOVEMENT_SPEED, MIN_HEALTH, MIN_JUMP_STRENGTH, MIN_MOVEMENT_SPEED};
use beichen_testkit::{coord, FakeClient, TestServer};

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, "SpawnA");
    srv.tp("SpawnA", 0.5, 201.0, 0.5);
    (srv, c)
}

fn attrs(srv: &TestServer, eid: i32) -> (f64, f64, f64, f32) {
    match &srv.server.entity_of(eid).expect("mob").data {
        EntData::Mob(m) => (
            m.living.attributes.value_now("max_health"),
            m.living.attributes.value_now("movement_speed"),
            m.living.attributes.value_now("jump_strength"),
            m.living.health,
        ),
        _ => panic!("not a mob"),
    }
}

/// A horse summoned the way the game spawns one draws all three attributes from
/// their vanilla bands, so two summons do not share the deterministic base
/// (`Horse`; the port used to pin 53 / 0.225 / 0.7).
#[test]
fn a_spawned_horse_randomizes_its_attributes() {
    let (mut srv, _c) = boot();
    let mut seen = Vec::new();
    for i in 0..12 {
        let x = coord(i as f64 * 3.0);
        let out = srv.cmd(&format!("summon minecraft:horse {x} 201.0 8.5"));
        assert!(out.contains("Summoned"), "summon: {out}");
        let eid = srv.eids_of("minecraft:horse").last().copied().expect("horse");
        let (health, speed, jump, live) = attrs(&srv, eid);
        assert!(
            (f64::from(MIN_HEALTH)..=f64::from(MAX_HEALTH)).contains(&health),
            "health {health} inside 15..=30 (generateMaxHealth, AbstractHorse)"
        );
        assert!(
            (MIN_MOVEMENT_SPEED..=MAX_MOVEMENT_SPEED).contains(&speed),
            "speed {speed} inside 0.1125..=0.3375"
        );
        assert!(
            (MIN_JUMP_STRENGTH..=MAX_JUMP_STRENGTH).contains(&jump),
            "jump {jump} inside 0.4..=1.0"
        );
        assert!(
            (live as f64 - health).abs() < 1e-3,
            "a newborn horse spawns at its new maximum: {live} vs {health}"
        );
        seen.push((health, speed, jump));
    }
    // The draws must actually vary: 12 summons landing on the same triple would
    // mean the randomization is still elided.
    let distinct = {
        let mut v = seen.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v.dedup();
        v.len()
    };
    assert!(
        distinct > 6,
        "12 spawned horses produce distinct attribute triples, got {distinct}: {seen:?}"
    );
}

/// `AbstractChestedHorse.randomizeAttributes`: a donkey randomizes
/// its HEALTH only — speed and jump keep the chested-horse base
/// (0.17499999701976776 and 0.5, `AbstractChestedHorse`).
#[test]
fn a_spawned_donkey_randomizes_only_its_health() {
    let (mut srv, _c) = boot();
    let mut healths = Vec::new();
    for i in 0..8 {
        let x = coord(i as f64 * 3.0);
        let out = srv.cmd(&format!("summon minecraft:donkey {x} 201.0 8.5"));
        assert!(out.contains("Summoned"), "summon: {out}");
        let eid = srv.eids_of("minecraft:donkey").last().copied().expect("donkey");
        let (health, speed, jump, _) = attrs(&srv, eid);
        assert!(
            (f64::from(MIN_HEALTH)..=f64::from(MAX_HEALTH)).contains(&health),
            "donkey health {health} inside 15..=30"
        );
        assert!(
            (speed - 0.174_999_997_019_767_76).abs() < 1e-9,
            "the donkey's speed keeps the chested-horse base, got {speed}"
        );
        assert!(
            (jump - 0.5).abs() < 1e-9,
            "the donkey's jump keeps the chested-horse base, got {jump}"
        );
        healths.push(health);
    }
    healths.dedup();
    assert!(
        healths.len() > 3,
        "donkey health varies across summons, got {healths:?}"
    );
}

/// `SkeletonHorse.randomizeAttributes` (`SkeletonHorse`) re-rolls
/// only the jump strength.
#[test]
fn a_spawned_skeleton_horse_randomizes_only_its_jump() {
    let (mut srv, _c) = boot();
    for i in 0..4 {
        let x = coord(i as f64 * 3.0);
        let out = srv.cmd(&format!(
            "summon minecraft:skeleton_horse {x} 201.0 8.5"
        ));
        assert!(out.contains("Summoned"), "summon: {out}");
        let eid = srv
            .eids_of("minecraft:skeleton_horse")
            .last()
            .copied()
            .expect("skeleton horse");
        let (health, speed, jump, _) = attrs(&srv, eid);
        assert_eq!(health, 53.0, "the skeleton horse keeps its health base");
        assert!(
            (speed - 0.224_999_994_039_535_52).abs() < 1e-9,
            "and its speed base, got {speed}"
        );
        assert!(
            (MIN_JUMP_STRENGTH..=MAX_JUMP_STRENGTH).contains(&jump),
            "the jump is rolled into 0.4..=1.0, got {jump}"
        );
    }
}

/// A llama is `AbstractChestedHorse`, so its health randomizes and its
/// speed/jump stay at the chested base (`AbstractChestedHorse`).
#[test]
fn a_spawned_llama_randomizes_only_its_health() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:llama 0.5 201.0 8.5");
    assert!(out.contains("Summoned"), "summon: {out}");
    let eid = srv.eids_of("minecraft:llama").last().copied().expect("llama");
    let (health, speed, jump, _) = attrs(&srv, eid);
    assert!(
        (f64::from(MIN_HEALTH)..=f64::from(MAX_HEALTH)).contains(&health),
        "llama health {health} inside 15..=30"
    );
    assert!((speed - 0.174_999_997_019_767_76).abs() < 1e-9, "speed base");
    assert!((jump - 0.5).abs() < 1e-9, "jump base");
}
