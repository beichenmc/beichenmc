//! `Squid.spawnInk` (`Squid`) through `GlowSquid`'s overrides: `getSquirtSound` is `GLOW_SQUID_SQUIRT`
//! (`GlowSquid`) and `getInkParticle` is `GLOW_SQUID_INK` (`GlowSquid`). A squid keeps
//! `SQUID_SQUIRT` and `SQUID_INK`.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "GlowSquidInk";

struct Ink {
    glow_squirt: bool,
    squid_squirt: bool,
    particle_types: Vec<i32>,
}

/// Hit a squid of `kind` in a water pool and report the squirt sounds and ink particle types the client received.
fn hit(kind: &str) -> Ink {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("fill 0 201 -3 6 201 3 minecraft:water");
    c.sync(&mut srv, 4);
    srv.cmd(&format!("summon minecraft:{kind} 3.5 201.0 0.5 {{NoAI:1b}}"));
    srv.tick_n(2);
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == format!("minecraft:{kind}"))
        .map(|e| e.eid)
        .expect("squid");
    c.clear_journal();
    c.attack(&mut srv, eid);
    // The attack barrier can take a variable number of server ticks.
    let before = beichen_player::entity::nbt::entity_to_nbt(srv.server.entity_of(eid).expect("hit squid"));
    c.sync(&mut srv, 4);
    let saved = beichen_player::entity::nbt::entity_to_nbt(srv.server.entity_of(eid).expect("live squid"));
    if kind == "glow_squid" {
        let remaining = saved.get_int("DarkTicksRemaining").expect("glow countdown");
        let hit = before.get_int("DarkTicksRemaining").expect("hit glow countdown");
        assert!((5..=100).contains(&hit), "hit glow squid must dim: {hit}");
        assert_eq!(remaining, hit - 4, "glow countdown must decrement once per tick");
    } else {
        assert!(saved.get("DarkTicksRemaining").is_none());
    }
    let sounds: Vec<wp::Sound> = c.all::<wp::Sound>();
    let glow_squirt = SoundEvent::named("minecraft:entity.glow_squid.squirt");
    let squid_squirt = SoundEvent::named("minecraft:entity.squid.squirt");
    Ink {
        glow_squirt: sounds.iter().any(|s| s.sound == glow_squirt),
        squid_squirt: sounds.iter().any(|s| s.sound == squid_squirt),
        particle_types: c.all::<wp::LevelParticles>().iter().map(|p| p.particle.particle_type).collect(),
    }
}

fn particle_id(name: &str) -> i32 {
    mc_data::registry::protocol_id("minecraft:particle_type", name).expect(name)
}

/// A glow squid's ink is `glow_squid.squirt` and `glow_squid_ink` particles; it does not play the squid's squirt.
#[test]
fn a_glow_squid_squirts_its_own_sound_and_ink() {
    let ink = hit("glow_squid");
    assert!(ink.glow_squirt, "the glow squid plays entity.glow_squid.squirt");
    assert!(!ink.squid_squirt, "a glow squid does not play entity.squid.squirt");
    assert!(ink.particle_types.contains(&particle_id("minecraft:glow_squid_ink")), "glow_squid_ink particles");
    assert!(!ink.particle_types.contains(&particle_id("minecraft:squid_ink")), "no squid_ink from a glow squid");
}

/// A plain squid keeps its squirt sound and `squid_ink` particles (the control).
#[test]
fn a_squid_keeps_its_squid_squirt_and_ink() {
    let ink = hit("squid");
    assert!(ink.squid_squirt, "the squid plays entity.squid.squirt");
    assert!(!ink.glow_squirt, "a squid does not play the glow squid squirt");
    assert!(ink.particle_types.contains(&particle_id("minecraft:squid_ink")), "squid_ink particles");
}
