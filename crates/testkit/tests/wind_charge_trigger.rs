//! `WindCharge.explode` (`WindCharge`): `Level.explode(…, 1.2F, false,
//! Level.ExplosionInteraction.TRIGGER, GUST_EMITTER_SMALL, GUST_EMITTER_LARGE,
//! WeightedList.of(), SoundEvents.WIND_CHARGE_BURST)` with the wind-charge
//! `SimpleExplosionDamageCalculator(true, false, Optional.of(1.22F),
//! #blocks_wind_charge_explosions)`.
//!
//! A `TRIGGER_BLOCK` blast destroys no block; every block the rays collect runs
//! `BlockState.onExplosionHit` (`ServerExplosion.interactWithBlocks`,
//! `ServerExplosion`), which only the interactable families override,
//! gated by `Explosion.canTriggerBlocks` (`ServerExplosion`):
//!
//! - a wooden door toggles, LOWER half only (`DoorBlock`);
//! - a button presses (`ButtonBlock`);
//! - a lever pulls (`LeverBlock`);
//! - a lit candle goes out (`AbstractCandleBlock`).
//!
//! The burst particle and sound ride on `ClientboundExplodePacket`
//! (`ServerLevel`): `Explosion.isSmall` picks the small particle
//! (`ParticleTypes.GUST_EMITTER_SMALL` at radius 1.2) and the packet's sound is
//! `SoundEvents.WIND_CHARGE_BURST` — not `entity.generic.explode`.

use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Decode, VarInt};

const N: &str = "WindBot";
const CENTER: Vec3 = Vec3 { x: 2.5, y: 201.5, z: 0.5 };

fn set(srv: &mut TestServer, pos: BlockPos, name: &str, props: &[(&str, &str)]) {
    let mut state = Block::from_name(name).expect(name).default_state();
    for (k, v) in props {
        state = state.with_property(k, v).expect("property");
    }
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn prop(srv: &TestServer, pos: BlockPos, key: &str) -> Option<String> {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property(key)
        .map(str::to_string)
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 6.5, 201.0, 6.5);
    (srv, c)
}

/// One decoded `ClientboundExplodePacket` (`ServerLevel.explode`'s `explode` packet). The
/// packet has no `Decode` in the protocol crate, so the fields are read in wire order here:
/// `center, radius, blockCount, playerKnockback, explosionParticle, explosionSound,
/// blockParticles, playSound`.
struct Burst {
    radius: f32,
    /// The `explosionParticle` registry id (`ParticleTypes`); the gust and explosion particles carry no payload.
    particle: i32,
    /// The `explosionSound` holder value: `registry id + 1` for a reference (`SoundEvent.STREAM_CODEC`).
    sound: i32,
    /// The `blockParticles` weighted list as (particle type id, scaling, speed, weight). A wind burst sends
    /// none; a default explosion sends `Level.DEFAULT_EXPLOSION_BLOCK_PARTICLES` (`Level`).
    block_particles: Vec<(i32, f32, f32, i32)>,
    play_sound: bool,
}

fn bursts(c: &FakeClient) -> Vec<Burst> {
    c.packets()
        .into_iter()
        .filter(|(id, _)| *id == wp::Explode::ID)
        .map(|(_, body)| {
            let mut input = &body[..];
            let _center = Vec3::decode(&mut input).expect("center");
            let radius = f32::decode(&mut input).expect("radius");
            // `ByteBufCodecs.INT`: a fixed 4-byte int, not a VarInt.
            let _block_count = i32::decode(&mut input).expect("block count");
            if bool::decode(&mut input).expect("knockback flag") {
                let _ = Vec3::decode(&mut input).expect("knockback");
            }
            let particle = VarInt::decode(&mut input).expect("particle type").0;
            let sound = VarInt::decode(&mut input).expect("sound holder").0;
            let count = VarInt::decode(&mut input).expect("block particle count").0;
            // Each entry: ParticleOptions (the poof/smoke types carry no payload), scaling, speed, weight.
            let block_particles = (0..count)
                .map(|_| {
                    let kind = VarInt::decode(&mut input).expect("block particle type").0;
                    let scaling = f32::decode(&mut input).expect("scaling");
                    let speed = f32::decode(&mut input).expect("speed");
                    let weight = VarInt::decode(&mut input).expect("weight").0;
                    (kind, scaling, speed, weight)
                })
                .collect();
            let play_sound = bool::decode(&mut input).expect("playSound");
            Burst { radius, particle, sound, block_particles, play_sound }
        })
        .collect()
}

/// Sync until the client has the explode packet. A fixed sync count was not enough under
/// gate load: the packet is written by the tick loop, and the stress run caught it still
/// in flight after two syncs.
fn await_explode(srv: &mut TestServer, c: &mut FakeClient) {
    for _ in 0..200 {
        if c.count(wp::Explode::ID) > 0 {
            return;
        }
        c.sync(srv, 1);
    }
    panic!("the explode packet never reached the client");
}

/// Detonate a wind-charge burst at the block centre the way `wind_charge_burst` does.
fn burst(srv: &mut TestServer) {
    let level = srv.server.overworld().id;
    entities::explode_at_owned_fx(
        &mut srv.server,
        level,
        CENTER,
        1.2,
        "minecraft:explosion",
        mc_rules::projectile::WIND_CHARGE_INTERACTION,
        None,
        None,
        false,
        mc_rules::explosion::WIND_CHARGE_CALCULATOR,
        entities::WIND_CHARGE_FX,
    );
}

/// The blast toggles the interactable blocks and destroys nothing: the door cell is the
/// blast centre (every ray collects it at step 0), the button, lever and candle sit in the
/// six face neighbours the 0.3-step rays sample next.
#[test]
fn a_wind_charge_burst_triggers_blocks_without_breaking_them() {
    let (mut srv, _c) = boot();
    let door = BlockPos::new(2, 201, 0);
    set(&mut srv, door, "minecraft:oak_door", &[("half", "lower"), ("open", "false"), ("powered", "false")]);
    set(&mut srv, BlockPos::new(2, 202, 0), "minecraft:oak_door", &[("half", "upper"), ("open", "false")]);
    let button = BlockPos::new(2, 201, 1);
    set(&mut srv, button, "minecraft:oak_button", &[("face", "floor"), ("powered", "false")]);
    let lever = BlockPos::new(1, 201, 0);
    set(&mut srv, lever, "minecraft:lever", &[("face", "floor"), ("powered", "false")]);
    let candle = BlockPos::new(3, 201, 0);
    set(&mut srv, candle, "minecraft:candle", &[("lit", "true"), ("candles", "1")]);

    burst(&mut srv);
    srv.tick_n(3);

    assert_eq!(prop(&srv, door, "open").as_deref(), Some("true"), "the door toggles open (DoorBlock.onExplosionHit)");
    assert_eq!(
        prop(&srv, BlockPos::new(2, 202, 0), "open").as_deref(),
        Some("true"),
        "both halves of the door follow"
    );
    assert_eq!(prop(&srv, button, "powered").as_deref(), Some("true"), "the button presses (ButtonBlock.onExplosionHit)");
    assert_eq!(prop(&srv, lever, "powered").as_deref(), Some("true"), "the lever pulls (LeverBlock.onExplosionHit)");
    assert_eq!(prop(&srv, candle, "lit").as_deref(), Some("false"), "the candle goes out (AbstractCandleBlock.onExplosionHit)");
    assert_eq!(
        srv.server.overworld().world.block_state(door).block().name(),
        "minecraft:oak_door",
        "a TRIGGER_BLOCK explosion destroys nothing"
    );
}

/// The `explode` packet carries the burst's own particle and sound
/// (`ServerLevel`): the small gust particle at radius 1.2
/// (`Explosion.isSmall`) and `entity.wind_charge.wind_burst`
/// (`SoundEvents`) — the sound the reporter heard was `entity.generic.explode`.
#[test]
fn the_explode_packet_carries_the_gust_particle_and_burst_sound() {
    let (mut srv, mut c) = boot();
    burst(&mut srv);
    await_explode(&mut srv, &mut c);

    let packets = bursts(&c);
    assert_eq!(packets.len(), 1, "one explode packet");
    let packet = &packets[0];
    let gust = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:gust_emitter_small")
        .expect("the vanilla particle registry holds gust_emitter_small");
    assert_eq!(packet.particle, gust, "the burst renders as the small gust emitter");
    let wind = mc_data::registry::protocol_id("minecraft:sound_event", "minecraft:entity.wind_charge.wind_burst")
        .expect("the vanilla sound registry holds the wind-charge burst");
    assert_eq!(packet.sound, wind + 1, "the client plays the wind-charge burst, not a generic explosion");
    assert_eq!(packet.radius, 1.2, "WindCharge.RADIUS");
    assert!(packet.play_sound, "the burst is not silent");
    assert!(packet.block_particles.is_empty(), "a wind burst carries no block particles");
}

/// A large blast keeps the generic explosion pair — and picks the **large** particle,
/// which a radius-4 TNT explosion does (`Explosion.isSmall` is radius < 2).
#[test]
fn a_tnt_sized_blast_uses_the_large_explosion_particle() {
    let (mut srv, mut c) = boot();
    let level = srv.server.overworld().id;
    entities::explode_at_owned(
        &mut srv.server,
        level,
        Vec3 { x: 8.5, y: 202.0, z: 8.5 },
        4.0,
        "minecraft:explosion",
        mc_rules::explosion::BlockInteraction::Destroy,
        None,
        None,
        false,
    );
    await_explode(&mut srv, &mut c);
    let packets = bursts(&c);
    let packet = packets.last().expect("one explode packet");
    let large = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:explosion_emitter")
        .expect("the vanilla particle registry holds explosion_emitter");
    assert_eq!(packet.particle, large, "a radius-4 blast is not small: ParticleTypes.EXPLOSION_EMITTER");
    let generic = mc_data::registry::protocol_id("minecraft:sound_event", "minecraft:entity.generic.explode")
        .expect("the vanilla sound registry holds the generic explosion");
    assert_eq!(packet.sound, generic + 1, "a generic blast keeps SoundEvents.GENERIC_EXPLODE");
    // `Level.DEFAULT_EXPLOSION_BLOCK_PARTICLES` (`Level`): POOF at 0.5 and SMOKE at 1.0, speed 1, weight 1 each.
    let id = |name| mc_data::registry::protocol_id("minecraft:particle_type", name).expect("vanilla particle id");
    assert_eq!(
        packet.block_particles,
        vec![(id("minecraft:poof"), 0.5, 1.0, 1), (id("minecraft:smoke"), 1.0, 1.0, 1)],
        "a default explosion sends the default block-particle list"
    );
}
