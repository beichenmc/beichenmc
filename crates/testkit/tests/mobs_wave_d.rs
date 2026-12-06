//! Wave-D mobs whose AI rides existing families: camel husk, parched, giant.
//!
//! - `CamelHusk extends Camel` (`CamelHusk`): the camel ride path is
//!   reused; the husk only pins `PersistenceRequired` on interact and swaps the
//!   food tag. The mount test drives the saddle + `interact` ride like the
//!   equine suite.
//! - `Parched.getArrow` (`Parched`): every arrow carries Weakness
//!   600 — the port models the effect through the arrow's potion contents
//!   (the same path stray/bogged use).
//! - `Giant` (`Giant`): a plain `Monster` with no goal set; the
//!   signature is the registry box + the 100 HP / 50 damage attributes.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "WaveDT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    // TAG + type — see the `Option` variant above.
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed && e.tags.iter().any(|t| t == tag))
        .or_else(|| {
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| e.kind.type_name() == kind && !e.removed)
        })
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} (tag {tag:?}) missing"))
}

/// The camel husk is a camel: own the saddle and mount it.
#[test]
fn camel_husk_is_rideable() {
    let (mut srv, mut c) = boot();
    let out = srv.cmd(
        "summon minecraft:camel_husk 2.5 201.0 0.5 \
         {NoAI:1b,Tame:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "camel husk summon: {out}");
    let husk = find(&srv, "minecraft:camel_husk", "t");
    c.sync(&mut srv, 4);
    {
        let e = srv.server.entity_of(husk).expect("husk");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        assert!(matches!(m.variant, MobVariant::CamelHusk { .. }));
        assert!(
            !m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty(),
            "saddle loaded"
        );
    }
    c.interact_entity(&mut srv, husk, 0);
    assert_eq!(srv.player(N).vehicle, Some(husk), "the player rides the husk");
}

/// A parched's arrow carries the Weakness 600 attached effect.
#[test]
fn parched_arrows_carry_weakness() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:parched 8.5 201.0 0.5 \
         {Tags:[\"t\"],equipment:{mainhand:{id:\"minecraft:bow\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "parched summon: {out}");
    c.sync(&mut srv, 2);
    let weakness = mc_rules::effects::MobEffect::from_name("minecraft:weakness").map(|e| e.id);

    let mut found = false;
    for _ in 0..200 {
        srv.tick();
        for e in srv.server.overworld().entities.iter() {
            if let EntData::Arrow { potion, .. } = &e.data {
                if let Some(p) = potion {
                    if p.custom_effects.iter().any(|eff| {
                        u16::try_from(eff.effect).ok() == weakness && eff.duration == 600
                    }) {
                        found = true;
                    }
                }
            }
        }
        if found {
            break;
        }
    }
    assert!(found, "the parched's arrow carries Weakness 600");
}

/// A tamed nautilus can be ridden (`AbstractNautilus.mobInteract` →
/// `doPlayerRide`); the `Owner` NBT key is the tame flag.
#[test]
fn nautilus_tames_and_rides() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:nautilus 2.5 201.0 0.5 {Tags:["t"],Owner:[I;1,2,3,4]}"#);
    assert!(out.contains("Summoned"), "nautilus summon: {out}");
    let nautilus = find(&srv, "minecraft:nautilus", "t");
    c.sync(&mut srv, 2);
    {
        let e = srv.server.entity_of(nautilus).expect("nautilus");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        match m.variant {
            MobVariant::Nautilus { tame: true, .. } => {}
            _ => panic!("the Owner key must tame the nautilus"),
        }
    }
    // Empty hand + tamed → ride (`doPlayerRide`).
    c.interact_entity(&mut srv, nautilus, 0);
    assert_eq!(
        srv.player(N).vehicle,
        Some(nautilus),
        "the player rides the tamed nautilus"
    );
}

/// The zombie nautilus is the hostile variant of the family (no taming/riding).
#[test]
fn zombie_nautilus_is_the_hostile_variant() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:zombie_nautilus 3.5 201.0 0.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "zombie nautilus summon: {out}");
    let eid = find(&srv, "minecraft:zombie_nautilus", "t");
    let e = srv.server.entity_of(eid).expect("zombie nautilus");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    assert!(matches!(m.variant, MobVariant::ZombieNautilus { .. }));
    assert_eq!(m.dims(), (0.875, 0.95), "registry box");
    // Interacting does not mount the zombie variant.
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, eid, 0);
    assert_eq!(srv.player(N).vehicle, None, "not rideable");
}

/// A harnessed happy ghast accepts a rider (`HappyGhast.mobInteract`).
#[test]
fn happy_ghast_mounts_with_a_harness() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(
        "summon minecraft:happy_ghast 4.5 201.0 0.5 \
         {Tags:[\"t\"],NoAI:1b,equipment:{body:{id:\"minecraft:white_harness\",count:1}}}",
    );
    assert!(out.contains("Summoned"), "happy ghast summon: {out}");
    let ghast = find(&srv, "minecraft:happy_ghast", "t");
    c.sync(&mut srv, 2);
    {
        let e = srv.server.entity_of(ghast).expect("happy ghast");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        assert!(
            !m.living.equipment[beichen_player::entity::living::SLOT_BODY].is_empty(),
            "the harness equipped into the body slot"
        );
    }
    c.interact_entity(&mut srv, ghast, 0);
    assert_eq!(
        srv.player(N).vehicle,
        Some(ghast),
        "the player rides the harnessed happy ghast"
    );
}
/// The giant is a 3.6x12 monster with 100 HP and 50 attack damage, no goals.
#[test]
fn giant_has_the_registry_box_and_attributes() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd(r#"summon minecraft:giant 4.5 201.0 0.5 {Tags:["t"],NoAI:1b}"#);
    assert!(out.contains("Summoned"), "giant summon: {out}");
    let giant = find(&srv, "minecraft:giant", "t");
    c.sync(&mut srv, 2);
    let e = srv.server.entity_of(giant).expect("giant");
    let EntData::Mob(m) = &e.data else { panic!("not a mob") };
    assert_eq!(m.dims(), (3.6, 12.0), "registry box");
    assert_eq!(m.living.health, 100.0, "MAX_HEALTH 100");
    assert_eq!(
        m.living.attributes.value_now("attack_damage"),
        50.0,
        "ATTACK_DAMAGE 50"
    );
    assert_eq!(
        m.living.attributes.value_now("camera_distance"),
        16.0,
        "CAMERA_DISTANCE 16"
    );
    // Vanilla `Giant` registers no goals (`Giant` has no `registerGoals`).
    assert!(m.ai.goals.available.is_empty(), "no goals registered");
}
