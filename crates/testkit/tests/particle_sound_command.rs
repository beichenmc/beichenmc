//! `/particle`, `/playsound` and `/stopsound` on the live server (vanilla `ParticleCommand`,
//! `PlaySoundCommand`, `StopSoundCommand`, 26.2): the per-type particle options (the geyser payloads
//! included), the 32/512-block viewer range, the sound packet's fixed-point position, the audible range
//! and minVolume rules, and the stop packets with their feedback lines. Every command runs through
//! `TestServer::cmd`, the real dispatcher.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::metadata::ParticleData;
use mc_protocol::packets::play_clientbound_world as wp;

const A: &str = "PsA";
const B: &str = "PsB";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    a.sync(&mut srv, 3);
    let mut b = FakeClient::connect(&mut srv, B);
    b.sync(&mut srv, 3);
    a.sync(&mut srv, 3);
    (srv, a, b)
}

fn particle_id(name: &str) -> i32 {
    mc_data::registry::protocol_id("minecraft:particle_type", name).expect("particle registry entry")
}

/// True once the client has a sound event with this identifier.
fn has_sound(c: &FakeClient, name: &str) -> bool {
    c.all::<wp::Sound>().iter().any(|s| sound_name(s) == name)
}

fn sound_name(s: &wp::Sound) -> String {
    match &s.sound {
        SoundEvent::Direct { name, .. } => name.to_string(),
        SoundEvent::Reference(_) => String::new(),
    }
}

#[test]
fn particle_reaches_viewers_in_range_and_echoes_the_type() {
    let (mut srv, mut a, mut b) = boot();
    let (x, y, z) = (a.pos.x, a.pos.y + 1.0, a.pos.z);

    // `ParticleCommand.sendParticles` success echoes the registry key (ParticleCommand).
    assert_eq!(srv.cmd(&format!("particle flame {x} {y} {z}")), "Displaying particle minecraft:flame");
    a.until(&mut srv, "flame to A", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| p.particle.particle_type == particle_id("minecraft:flame"))
    });
    b.until(&mut srv, "flame to B", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| p.particle.particle_type == particle_id("minecraft:flame"))
    });

    // `delta`, `speed` and `count` are carried verbatim; a non-forced packet is not an override.
    assert_eq!(srv.cmd(&format!("particle flame {x} {y} {z} 0.5 0.25 0.5 0.1 7")), "Displaying particle minecraft:flame");
    a.until(&mut srv, "count 7", 60, |c| c.all::<wp::LevelParticles>().iter().any(|p| p.count == 7));
    let p = a.all::<wp::LevelParticles>().into_iter().find(|p| p.count == 7).expect("journaled");
    assert_eq!((p.x_dist, p.y_dist, p.z_dist), (0.5, 0.25, 0.5));
    // 26.3 splits the single speed into per-axis speeds; `/particle` fills all
    // three from the command's one speed argument
    // (`ClientboundLevelParticlesPacket` ctor, 11-arg form).
    assert!((p.x_max_speed - 0.1).abs() < 1e-6);
    assert!((p.y_max_speed - 0.1).abs() < 1e-6);
    assert!((p.z_max_speed - 0.1).abs() < 1e-6);
    assert_eq!(p.randomization, wp::PARTICLE_RANDOMIZATION_DEFAULT);
    assert!(!p.override_limiter);

    // 300 blocks away: nobody is within the 32-block range, so the command fails (ParticleCommand).
    let far = a.pos.x + 300.0;
    assert_eq!(srv.cmd(&format!("particle flame {far} {y} {z}")), "The particle was not visible for anybody");
    // `force` widens the range to 512 blocks and sets the override-limiter flag (ServerLevel).
    assert_eq!(srv.cmd(&format!("particle flame {far} {y} {z} 0 0 0 0 1 force")), "Displaying particle minecraft:flame");
    a.until(&mut srv, "forced far particle", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| p.override_limiter && p.x == far)
    });

    // `EntityArgument.getPlayers` (EntityArgument): a viewer selector that matches nobody is an error,
    // not an empty audience that prints "not visible for anybody".
    assert_eq!(
        srv.cmd(&format!("particle flame {x} {y} {z} 0 0 0 0 1 normal @a[tag=NoSuchTag]")),
        "No player was found"
    );
}

#[test]
fn particle_options_follow_each_codec_and_geyser_payloads_are_exact() {
    let (mut srv, mut a, _b) = boot();
    let (x, y, z) = (a.pos.x, a.pos.y + 1.0, a.pos.z);

    // GeyserBaseParticleOptions: `water_blocks` (int) then `burst_impulse_base` (float), both 4 bytes.
    assert_eq!(
        srv.cmd(&format!("particle geyser_base{{water_blocks:3,burst_impulse_base:1.5f}} {x} {y} {z}")),
        "Displaying particle minecraft:geyser_base"
    );
    a.until(&mut srv, "geyser_base", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| {
            matches!(p.particle.data, ParticleData::GeyserBase { water_blocks: 3, burst_impulse_base } if burst_impulse_base == 1.5)
        })
    });
    // GeyserParticleOptions (`geyser_plume`): one int.
    assert_eq!(
        srv.cmd(&format!("particle geyser_plume{{water_blocks:9}} {x} {y} {z}")),
        "Displaying particle minecraft:geyser_plume"
    );
    a.until(&mut srv, "geyser_plume", 60, |c| {
        c.all::<wp::LevelParticles>()
            .iter()
            .any(|p| p.particle.particle_type == particle_id("minecraft:geyser_plume") && p.particle.data == ParticleData::Geyser { water_blocks: 9 })
    });

    // `dust` with spaces inside the options: the braces span three tokens, then the position follows.
    assert_eq!(
        srv.cmd(&format!("particle dust{{color: [1f, 0f, 0f], scale: 2f}} {x} {y} {z}")),
        "Displaying particle minecraft:dust"
    );
    a.until(&mut srv, "dust", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| {
            p.particle.data == ParticleData::Dust { color: 0xFFFF_0000u32 as i32, scale: 2.0 }
        })
    });

    // `minecraft:effect` takes an optional RGB color (default -1) and power (default 1).
    assert_eq!(srv.cmd(&format!("particle effect {x} {y} {z}")), "Displaying particle minecraft:effect");
    a.until(&mut srv, "effect defaults", 60, |c| {
        c.all::<wp::LevelParticles>()
            .iter()
            .any(|p| p.particle.data == ParticleData::Spell { color: -1, power: 1.0 })
    });

    // TrailParticleOption (`target` Vec3, `color`, `duration`), VibrationParticleOption (block source,
    // `arrival_in_ticks`) and ItemParticleOption (ItemStackTemplate): each decodes back to its fields,
    // which only holds when the body consumed exactly what was written.
    assert_eq!(
        srv.cmd(&format!("particle trail{{target:[1d,2d,3d],color:[1f,0f,0f],duration:5}} {x} {y} {z}")),
        "Displaying particle minecraft:trail"
    );
    a.until(&mut srv, "trail", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| {
            p.particle.data
                == ParticleData::Trail {
                    target: mc_data::math::Vec3::new(1.0, 2.0, 3.0),
                    color: 0xFFFF_0000u32 as i32,
                    duration: 5,
                }
        })
    });
    assert_eq!(
        srv.cmd(&format!("particle vibration{{destination:{{type:\"minecraft:block\",pos:[I;1,2,3]}},arrival_in_ticks:20}} {x} {y} {z}")),
        "Displaying particle minecraft:vibration"
    );
    a.until(&mut srv, "vibration", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| {
            p.particle.data
                == ParticleData::Vibration {
                    source: mc_protocol::metadata::PositionSource::Block(mc_data::math::BlockPos::new(1, 2, 3)),
                    arrival_in_ticks: 20,
                }
        })
    });
    assert_eq!(
        srv.cmd(&format!("particle item{{item:{{id:\"minecraft:stone\",count:2}}}} {x} {y} {z}")),
        "Displaying particle minecraft:item"
    );
    a.until(&mut srv, "item", 60, |c| {
        c.all::<wp::LevelParticles>().iter().any(|p| matches!(&p.particle.data, ParticleData::Item(t) if t.count == 2))
    });

    // Codec failures are `particle.invalidOptions` and nothing is sent; a bad id is `particle.notFound`.
    let err = srv.cmd(&format!("particle geyser{{water_blocks:0}} {x} {y} {z}"));
    assert!(err.starts_with("Can't parse particle options: "), "not particle.invalidOptions: {err}");
    assert_eq!(srv.cmd(&format!("particle nope {x} {y} {z}")), "Unknown particle: minecraft:nope");
}

#[test]
fn playsound_addresses_targets_and_applies_the_audible_range() {
    let (mut srv, mut a, mut b) = boot();
    let (x, y, z) = (a.pos.x, a.pos.y, a.pos.z);

    // A single target quotes its display name (PlaySoundCommand); MASTER is ordinal 0.
    assert_eq!(
        srv.cmd(&format!("playsound minecraft:block.note_block.pling master PsA {x} {y} {z}")),
        "Played sound minecraft:block.note_block.pling to PsA"
    );
    let sound = a.expect::<wp::Sound>(&mut srv, 60);
    assert_eq!(sound_name(&sound), "minecraft:block.note_block.pling");
    assert_eq!((sound.source, sound.volume, sound.pitch), (0, 1.0, 1.0));
    b.sync(&mut srv, 3);
    assert!(!has_sound(&b, "minecraft:block.note_block.pling"), "only the named target is addressed");
    // `EntityArgument.getPlayers` on a selector that matches nobody is an error (EntityArgument).
    assert_eq!(
        srv.cmd(&format!("playsound minecraft:x block @a[tag=NoSuchTag] {x} {y} {z}")),
        "No player was found"
    );

    // B is 100 blocks away: outside the 16-block range of a volume-1 sound, so `@a` reaches only A.
    srv.tp(B, x + 100.0, y, z);
    b.sync(&mut srv, 3);
    assert_eq!(srv.cmd(&format!("playsound minecraft:x block @a {x} {y} {z}")), "Played sound minecraft:x to PsA");
    a.until(&mut srv, "x to A", 60, |c| has_sound(c, "minecraft:x"));
    b.sync(&mut srv, 3);
    assert!(!has_sound(&b, "minecraft:x"), "a target outside the audible range hears nothing");

    // The sole target out of range is `commands.playsound.failed` (PlaySoundCommand).
    assert_eq!(
        srv.cmd(&format!("playsound minecraft:x master PsB {x} {y} {z} 1 1 0")),
        "The sound is too far away to be heard"
    );
    // A volume above 1 widens the range to 16*volume (SoundEvent): 3 is 48 blocks, still short of 100.
    assert_eq!(
        srv.cmd(&format!("playsound minecraft:y master PsB {x} {y} {z} 3")),
        "The sound is too far away to be heard"
    );
    // Volume 7 is a 112-block range: B hears it at the given volume, position unchanged.
    assert_eq!(srv.cmd(&format!("playsound minecraft:y master PsB {x} {y} {z} 7")), "Played sound minecraft:y to PsB");
    b.until(&mut srv, "y to B", 60, |c| has_sound(c, "minecraft:y"));
    let loud = b.all::<wp::Sound>().into_iter().find(|s| sound_name(s) == "minecraft:y").expect("journaled");
    assert_eq!(loud.volume, 7.0);
    assert_eq!(loud.x, (x * 8.0) as i32);

    // minVolume > 0 plays a far target at minVolume, two blocks toward the source (PlaySoundCommand).
    assert_eq!(
        srv.cmd(&format!("playsound minecraft:z master PsB {x} {y} {z} 1 1 0.5")),
        "Played sound minecraft:z to PsB"
    );
    b.until(&mut srv, "z to B", 60, |c| has_sound(c, "minecraft:z"));
    let near = b.all::<wp::Sound>().into_iter().find(|s| sound_name(s) == "minecraft:z").expect("journaled");
    assert_eq!(near.volume, 0.5);
    let placed_x = near.x as f64 / 8.0;
    assert!((placed_x - (x + 98.0)).abs() < 0.2, "expected x near {}, got {placed_x}", x + 98.0);

    // Out-of-bound pitch is the parse error `argument.float.big`, with Brigadier's context
    // (the cursor at the start of the pitch).
    let cmd = format!("playsound minecraft:x master PsA {x} {y} {z} 1 3");
    let err = srv.cmd(&cmd);
    let tail = &cmd[cmd.len() - 11..];
    assert_eq!(err, format!("Float must not be more than 2.0: found 3.0...{tail}<--[HERE]"));
}

#[test]
fn stopsound_targets_source_and_sound_with_feedback() {
    let (mut srv, mut a, mut b) = boot();

    // `<source> <sound>`: the packet carries the SoundSource ordinal (MUSIC = 1) and the name.
    assert_eq!(srv.cmd("stopsound PsA music minecraft:x"), "Stopped sound 'minecraft:x' on source 'music'");
    let stop = a.expect::<wp::StopSound>(&mut srv, 60);
    assert_eq!(stop.source, Some(1));
    assert_eq!(stop.name.as_ref().map(|n| n.to_string()), Some("minecraft:x".to_string()));
    b.sync(&mut srv, 3);
    assert!(b.all::<wp::StopSound>().is_empty(), "only the named target is addressed");

    assert_eq!(srv.cmd("stopsound @a block"), "Stopped all 'block' sounds");
    assert_eq!(srv.cmd("stopsound @a * minecraft:y"), "Stopped sound 'minecraft:y'");
    assert_eq!(srv.cmd("stopsound @a"), "Stopped all sounds");
    a.until(&mut srv, "sourceless stop", 60, |c| {
        c.all::<wp::StopSound>().iter().any(|s| s.source.is_none() && s.name.is_none())
    });
    assert_eq!(srv.cmd("stopsound Nobody"), "No player was found");
    // `EntityArgument.getPlayers` on a selector that matches nobody is an error, not an empty target list.
    assert_eq!(srv.cmd("stopsound @a[tag=NoSuchTag] block"), "No player was found");
}
