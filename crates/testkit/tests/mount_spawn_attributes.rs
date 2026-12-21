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

/// Natural / NBT-free horse spawns must roll both coat (`0..7`) and markings
/// (`0..5`) into `MobVariant::Horse.variant` (`(coat & 0xFF) | (markings << 8)`),
/// sharing the pack coat via `GroupData` while still varying markings.
#[test]
fn a_spawned_horse_rolls_coat_and_markings_variant() {
    let (mut srv, _c) = boot();
    let mut coats = std::collections::BTreeSet::new();
    let mut markings = std::collections::BTreeSet::new();
    for i in 0..20 {
        let x = coord(i as f64 * 2.5);
        let out = srv.cmd(&format!("summon minecraft:horse {x} 201.0 8.5"));
        assert!(out.contains("Summoned"), "summon: {out}");
        let eid = srv.eids_of("minecraft:horse").last().copied().expect("horse");
        let v = match &srv.server.entity_of(eid).expect("horse").data {
            EntData::Mob(m) => match m.variant {
                beichen_player::entity::living::MobVariant::Horse { variant, .. } => variant,
                _ => panic!("not horse"),
            },
            _ => panic!("not mob"),
        };
        let coat = v & 0xFF;
        let marking = (v >> 8) & 0xFF;
        assert!((0..7).contains(&coat), "coat out of range: {coat}");
        assert!((0..5).contains(&marking), "marking out of range: {marking}");
        coats.insert(coat);
        markings.insert(marking);
    }
    assert!(coats.len() > 1, "expected varied coats across 20 summons, got {coats:?}");
    assert!(markings.len() > 1, "expected varied markings across 20 summons, got {markings:?}");

    // Pack spawns sharing `GroupData` share the coat while rolling markings independently.
    let diff = beichen_server::gameplay::spawning::difficulty_instance(&srv.server, beichen_server::level::LevelId::OVERWORLD, mc_data::math::BlockPos::new(0, 201, 0));
    let mut group = None;
    let mut pack_coats = std::collections::BTreeSet::new();
    for i in 0..6 {
        let eid = srv.summon("minecraft:horse", i as f64 * 2.0, 201.0, 14.5, "{}");
        group = beichen_server::gameplay::spawning::finalize_spawn(&mut srv.server, eid, &diff, group);
        let v = match &srv.server.entity_of(eid).expect("horse").data {
            EntData::Mob(m) => match m.variant {
                beichen_player::entity::living::MobVariant::Horse { variant, .. } => variant,
                _ => panic!("not horse"),
            },
            _ => panic!("not mob"),
        };
        pack_coats.insert(v & 0xFF);
    }
    assert_eq!(pack_coats.len(), 1, "pack horses sharing GroupData must share one coat: {pack_coats:?}");
}

/// Non-food interaction on an untamed horse invokes `make_mad`: it must rear
/// (`standing = true`, `stand_counter = 20`), emit metadata 18 with bit 32,
/// play `minecraft:entity.horse.angry`, and clear bit 32 after 20 ticks.
#[test]
fn horse_make_mad_rears_emits_meta_18_angry_sound_and_clears_after_20_ticks() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let (mut srv, mut c) = boot();
    srv.give("SpawnA", "stick", 1);
    c.hold(&mut srv, "stick");
    let out = srv.cmd("summon minecraft:horse 2.5 201.0 0.5");
    assert!(out.contains("Summoned"), "summon: {out}");
    let eid = srv.eids_of("minecraft:horse").last().copied().expect("horse");
    c.sync(&mut srv, 4);
    c.clear_journal();

    c.interact_entity(&mut srv, eid, 0);
    c.sync(&mut srv, 1);

    let (standing, stand_counter) = match &srv.server.entity_of(eid).expect("horse").data {
        EntData::Mob(m) => match m.variant {
            beichen_player::entity::living::MobVariant::Horse { standing, stand_counter, .. } => (standing, stand_counter),
            _ => panic!("not horse"),
        },
        _ => panic!("not mob"),
    };
    assert!(standing, "make_mad must set standing = true");
    assert!((1..=20).contains(&stand_counter), "make_mad must arm stand_counter = 20 (got {stand_counter} after sync)");

    let meta_bit32 = |client: &FakeClient| -> Option<bool> {
        let mut last = None;
        for pkt in client.all::<wp::SetEntityData>() {
            if pkt.id != eid {
                continue;
            }
            for item in pkt.items {
                if item.index == 18 {
                    if let mc_protocol::metadata::EntityDataValue::Byte(b) = item.value {
                        last = Some((b & 32) != 0);
                    }
                }
            }
        }
        last
    };
    assert_eq!(meta_bit32(&c), Some(true), "make_mad must emit metadata 18 with bit 32 set");

    let heard_angry = c.all::<wp::Sound>().iter().any(|s| {
        let name = match &s.sound {
            mc_protocol::item::SoundEvent::Reference(id) => {
                mc_data::registry::entry_name("minecraft:sound_event", id - 1).unwrap_or("")
            }
            mc_protocol::item::SoundEvent::Direct { name, .. } => return name.to_string() == "minecraft:entity.horse.angry",
        };
        name == "minecraft:entity.horse.angry"
    });
    assert!(heard_angry, "make_mad must play minecraft:entity.horse.angry");

    c.clear_journal();
    c.sync(&mut srv, 22);
    let (standing_after, counter_after) = match &srv.server.entity_of(eid).expect("horse").data {
        EntData::Mob(m) => match m.variant {
            beichen_player::entity::living::MobVariant::Horse { standing, stand_counter, .. } => (standing, stand_counter),
            _ => panic!("not horse"),
        },
        _ => panic!("not mob"),
    };
    assert!(!standing_after, "standing must clear after 20 ticks");
    assert_eq!(counter_after, 0, "stand_counter must reach 0");
    assert_eq!(meta_bit32(&c), Some(false), "clearing standing must emit metadata 18 with bit 32 cleared");
}
