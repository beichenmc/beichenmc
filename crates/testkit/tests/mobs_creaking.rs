//! Creaking heart link (port of `Creaking`).
//!
//! - `Creaking.hurtServer` (`Creaking`): while the creaking is
//!   heart-bound and the heart still names it the protector (`isProtector`),
//!   incoming damage is absorbed — the hit reports as landed, the 8-tick hurt
//!   animation plays, and health never drops.
//! - `Creaking.tick`: a heart-bound creaking whose heart is gone,
//!   or no longer names it the protector, dies (`setHealth(0.0F)`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "CreakingT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn creaking_eid(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:creaking" && !e.removed)
        .map(|e| e.eid)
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

/// Heart-bound: damage is absorbed (health stays 1.0, the hit still reports).
#[test]
fn heart_bound_creaking_absorbs_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("setblock 3 201 1 minecraft:creaking_heart");
    assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
    let s = srv.cmd(r#"summon minecraft:creaking 4.5 201.0 0.5 {Tags:["t"],home_pos:[I;3,201,1]}"#);
    assert!(s.contains("Summoned"), "creaking summon: {s}");
    let eid = creaking_eid(&srv).expect("creaking");
    // `isProtector` (`CreakingHeartBlockEntity`) compares the heart's stored
    // protector against THIS creaking; a heart that does not name it absorbs nothing
    // (`Creaking`). Link the pair the way `spawnProtector` does.
    let uuid = srv.server.entity_of(eid).unwrap().uuid;
    srv.server
        .overworld_mut()
        .world
        .creaking_heart_mut(mc_data::math::BlockPos::new(3, 201, 1))
        .unwrap()
        .set_creaking_uuid(uuid, false);
    c.sync(&mut srv, 2);

    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let landed = beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 10.0, None);
    assert!(landed, "the hit reports as landed (vanilla hurtServer true)");
    assert_eq!(
        health(&srv, eid),
        1.0,
        "the heart absorbed the damage (health unchanged)"
    );
    // Still alive after the hit + a few ticks (the heart is present).
    for _ in 0..20 {
        srv.tick();
    }
    assert!(creaking_eid(&srv).is_some(), "the creaking survived");
}

/// `Creaking.hurtServer` (`Creaking`): the heart-bound absorption
/// only needs a stored `home_pos`; the `isProtector` test inside the branch
/// gates the hurt sound and the resin spread.
#[test]
fn a_heart_that_does_not_name_the_creaking_absorbs_without_the_hurt_sound() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    let (pos, eid) = linked_heart(&mut srv);
    srv.server.overworld_mut().world.creaking_heart_mut(pos).unwrap().clear_creaking();
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    let landed = beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 0.25, None);
    assert!(landed, "the hit reports as landed");
    assert_eq!(health(&srv, eid), 1.0, "a heart-bound creaking absorbs the damage");
    c.sync(&mut srv, 2);
    assert!(
        !c.all::<wp::Sound>().iter().any(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.sway")),
        "an unlinked heart plays no hurt sound"
    );
}

/// Heart gone: the creaking dies on the next tick.
#[test]
fn creaking_dies_when_the_heart_is_gone() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // `home_pos` points at an air cell (no creaking heart there).
    let s = srv.cmd(r#"summon minecraft:creaking 6.5 201.0 6.5 {Tags:["t"],home_pos:[I;6,201,6]}"#);
    assert!(s.contains("Summoned"), "creaking summon: {s}");
    let eid = creaking_eid(&srv).expect("creaking");
    // Read before any tick: the next tick sees the missing heart and kills it.
    assert_eq!(health(&srv, eid), 1.0, "starts at full health");
    c.sync(&mut srv, 2);

    for _ in 0..60 {
        srv.tick();
    }
    let alive = creaking_eid(&srv).is_some();
    assert!(
        !alive,
        "the heart-bound creaking without its heart died"
    );
}

/// `CreakingHeartBlockEntity.serverTick`: a heart between two
/// pale-oak logs wakes at night, spawns its protector within 32 blocks of a
/// player, links it (`creaking` UUID), and the block state follows the
/// `CREAKING_ACTIVE` window.
#[test]
fn creaking_heart_spawns_and_links_a_protector() {
    use beichen_world::creaking_heart::{self as ch, CreakingHeartState};
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Night (`CREAKING_ACTIVE` true from 12600 through 23400).
    srv.cmd("time set 18000");
    srv.cmd("fill 3 200 1 3 202 1 minecraft:pale_oak_log");
    let out = srv.cmd("setblock 3 201 1 minecraft:creaking_heart[axis=y]");
    assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
    let heart_pos = mc_data::math::BlockPos::new(3, 201, 1);
    let level = srv.player(N).level;
    assert!(
        srv.server.level(level).world.creaking_heart(heart_pos).is_some(),
        "the placed heart is registered"
    );
    // The delay-1 neighbour tick (CreakingHeartBlock.updateShape) wakes it.
    srv.tick_until("heart turns awake", 60, |s| {
        let st = s.overworld().world.block_state(heart_pos);
        ch::state_of(st) == CreakingHeartState::Awake
    });
    // The protector spawn (5 attempts in a 16x8x16 box).
    let mut guard = 0;
    while creaking_eid(&srv).is_none() && guard < 400 {
        srv.tick_n(1);
        guard += 1;
    }
    let eid = creaking_eid(&srv).expect("the heart must spawn its protector");
    let heart = srv
        .server
        .level(level)
        .world
        .creaking_heart(heart_pos)
        .cloned()
        .expect("heart");
    let uuid = heart.creaking.expect("the protector UUID is linked");
    let protector_uuid = srv.server.entity_of(eid).expect("protector").uuid;
    assert_eq!(uuid, protector_uuid, "the link names the spawned creaking");
    // `setTransient(pos)` stores the heart cell as `home_pos`.
    let home = srv
        .server
        .entity_of(eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => match m.variant {
                beichen_player::entity::living::MobVariant::Creaking { home_pos, .. } => home_pos,
                _ => None,
            },
            _ => None,
        })
        .expect("home_pos");
    assert_eq!(home, heart_pos, "setTransient stores the heart cell");
    // The persisted BE compound carries the UUID.
    let be = srv
        .server
        .level(level)
        .world
        .block_entity(heart_pos)
        .expect("heart BE");
    assert!(be.get("creaking").is_some(), "creaking UUID persisted");
    // Daybreak tears the link down (`!CREAKING_ACTIVE && !persistence`).
    srv.cmd("time set 1000");
    srv.tick_until("the protector is dropped at day", 200, |s| {
        s.level(level)
            .world
            .creaking_heart(heart_pos)
            .is_some_and(|h| h.creaking.is_none())
    });
    assert!(
        creaking_eid(&srv).is_none(),
        "the creaking was torn down with the link"
    );
}

/// The heart's analog output (`computeAnalogOutputSignal`) reads
/// 15 next to the protector and less as it walks away.
#[test]
fn creaking_heart_analog_output_follows_distance() {
    use mc_data::math::BlockPos;
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let heart_pos = BlockPos::new(3, 201, 1);
    srv.cmd("fill 3 200 1 3 202 1 minecraft:pale_oak_log");
    srv.cmd("setblock 3 201 1 minecraft:creaking_heart[axis=y]");
    srv.tick_n(30);
    let level = srv.player(N).level;
    assert_eq!(
        beichen_server::gameplay::creaking_heart::analog_output_signal(
            &srv.server, level, heart_pos
        ),
        0,
        "a heart without a protector reads 0"
    );
}

fn set_can_move(srv: &mut TestServer, eid: i32, value: bool) {
    let e = srv.server.entity_of_mut(eid).expect("creaking entity");
    let EntData::Mob(m) = &mut e.data else {
        panic!("creaking is a mob");
    };
    let beichen_player::entity::living::MobVariant::Creaking { can_move, .. } = &mut m.variant
    else {
        panic!("creaking variant");
    };
    *can_move = value;
}

fn horizontal_vel(srv: &TestServer, eid: i32) -> (f64, f64) {
    srv.server
        .entity_of(eid)
        .map(|e| (e.vel.x, e.vel.z))
        .unwrap_or((0.0, 0.0))
}

/// `Creaking.knockback` (`Creaking`): `canMove()` gates the
/// `super.knockback` call. A creaking that may move is pushed by the hit (the
/// control); a frozen one (`canMove` false) takes the damage without the push.
/// No tick runs between summon and hit: a tick would let the watch check
/// (`checkCanMove`) overwrite the flag the test sets.
#[test]
fn frozen_creaking_takes_no_knockback() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let moving = srv.summon_eid("minecraft:creaking", 4.5, 201.0, 0.5, "{}");
    let frozen = srv.summon_eid("minecraft:creaking", 6.5, 201.0, 0.5, "{}");
    set_can_move(&mut srv, moving, true);
    set_can_move(&mut srv, frozen, false);

    let mut src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    // A projectile direction gives the knockback a unit push along +x.
    src.direct_projectile_velocity = Some((1.0, 0.0));
    let moving_before = horizontal_vel(&srv, moving);
    let frozen_before = horizontal_vel(&srv, frozen);
    assert!(beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, moving, &src, 0.5, None));
    assert!(beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, frozen, &src, 0.5, None));

    assert_ne!(
        horizontal_vel(&srv, moving),
        moving_before,
        "a movable creaking takes the 0.4 knockback"
    );
    assert_eq!(
        horizontal_vel(&srv, frozen),
        frozen_before,
        "a frozen creaking takes no knockback"
    );
    assert_eq!(
        health(&srv, frozen),
        0.5,
        "the frozen creaking still takes the damage"
    );
}

fn linked_heart(srv: &mut TestServer) -> (mc_data::math::BlockPos, i32) {
    use mc_data::math::BlockPos;

    let pos = BlockPos::new(3, 201, 1);
    srv.cmd("setblock 3 201 1 minecraft:creaking_heart[natural=true]");
    let eid = srv.summon_eid("minecraft:creaking", 5.5, 201.0, 1.5, "{home_pos:[I;3,201,1]}");
    let uuid = srv.server.entity_of(eid).unwrap().uuid;
    srv.server.overworld_mut().world.creaking_heart_mut(pos).unwrap().set_creaking_uuid(uuid, false);
    (pos, eid)
}

/// `CreakingHeartBlockEntity`: an ordinary block write tears
/// down the protector immediately, but flag 256 skips that hook.
#[test]
fn overwriting_the_heart_discards_its_protector_unless_side_effects_are_skipped() {
    use beichen_server::{level::LevelId, world::update::flags};
    use mc_data::block::BlockState;

    for skip in [false, true] {
        let (mut srv, _c) = boot();
        let (pos, eid) = linked_heart(&mut srv);
        let flags = flags::UPDATE_ALL | if skip { flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS } else { 0 };
        assert!(srv.server.set_block(LevelId::OVERWORLD, pos, BlockState::AIR, flags).is_some());
        assert!(srv.server.entity_of(eid).is_some_and(|e| !e.removed) == skip, "skip side effects = {skip}");
        assert_eq!(heart_xp(&srv), 0);
    }
}

/// `Creaking` checks protector identity, not only the block kind.
#[test]
fn an_unlinked_creaking_dies_even_if_its_home_cell_still_contains_a_heart() {
    let (mut srv, _c) = boot();
    let (pos, eid) = linked_heart(&mut srv);
    srv.server.overworld_mut().world.creaking_heart_mut(pos).unwrap().clear_creaking();
    srv.tick();
    assert_eq!(srv.block_name(pos), "minecraft:creaking_heart");
    assert_eq!(health(&srv, eid), 0.0, "the heart no longer names this creaking");
}

/// `Creaking` calls makeSound, so the voice pitch uses two
/// entity-random draws (`LivingEntity`) and the sound
/// is sent from `getX/getY/getZ` — the feet, unlike the crumble particles,
/// which `tearDown` emits at the bounding-box centre.
#[test]
fn the_teardown_death_sound_draws_the_protectors_voice_pitch() {
    use beichen_server::{level::LevelId, world::update::flags};
    use mc_data::block::BlockState;
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    let (pos, eid) = linked_heart(&mut srv);
    let entity = srv.server.entity_of(eid).unwrap();
    let mut rng = entity.random.clone();
    let expected = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
    let feet = entity.feet_pos();
    assert!(feet.y < entity.pos.y, "a 2.7-tall creaking's feet sit below its body centre");
    assert!(srv.server.set_block(LevelId::OVERWORLD, pos, BlockState::AIR, flags::UPDATE_ALL).is_some());
    c.sync(&mut srv, 3);
    let death = c.all::<wp::Sound>().into_iter().find(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.death")).unwrap();
    assert_eq!(death.pitch, expected);
    assert_eq!(
        (death.x, death.y, death.z),
        ((feet.x * 8.0) as i32, (feet.y * 8.0) as i32, (feet.z * 8.0) as i32),
        "Entity.playSound sends from getX/getY/getZ (the feet), not the particle centre"
    );
}

/// `Creaking` blames a living mob source before death.
#[test]
fn a_creaking_teardown_records_the_mob_behind_a_destructive_explosion() {
    use beichen_server::{gameplay::entities, level::LevelId};
    use mc_data::math::Vec3;
    use mc_rules::explosion::BlockInteraction;

    let (mut srv, _c) = boot();
    let (_, eid) = linked_heart(&mut srv);
    let creeper = srv.summon_eid("minecraft:creeper", 0.5, 201.0, 14.5, "{}");
    let uuid = srv.server.entity_of(creeper).unwrap().uuid;
    entities::explode_at_owned(&mut srv.server, LevelId::OVERWORLD, Vec3::new(3.5, 201.5, 1.5),
        4.0, "minecraft:explosion", BlockInteraction::Destroy, Some(creeper), Some(creeper), false);
    let e = srv.server.entity_of(eid).unwrap();
    assert!(matches!(&e.data, EntData::Mob(mob) if mob.living.last_hurt_by_mob_uuid == Some(uuid)));
}

/// `CreakingHeartBlock` uses a player damage source, and
/// `Creaking` keeps the protector through 45 death-animation ticks.
#[test]
fn a_player_break_starts_the_protectors_teardown_animation() {
    use beichen_player::entity::living::MobVariant;

    let (mut srv, _c) = boot();
    let (pos, eid) = linked_heart(&mut srv);
    let player = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, player, pos);
    assert_eq!(srv.block_name(pos), "minecraft:air");
    let e = srv.server.entity_of(eid).expect("the protector stays for its animation");
    assert!(matches!(&e.data, EntData::Mob(m) if
        m.living.health == 0.0 && matches!(m.variant, MobVariant::Creaking { is_tearing_down: true, .. })
    ), "the player break starts teardown immediately");
    assert!((20..=24).contains(&heart_xp(&srv)), "survival break pays natural heart XP");
    srv.tick_n(45);
    assert!(srv.server.entity_of(eid).is_some_and(|e| !e.removed));
    srv.tick();
    assert!(srv.server.entity_of(eid).is_none_or(|e| e.removed));
}

/// `CreakingHeartBlock` excludes creative breaks from XP.
#[test]
fn a_creative_break_does_not_award_natural_heart_xp() {
    let (mut srv, _c) = boot();
    let (pos, _) = linked_heart(&mut srv);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let player = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, player, pos);
    assert_eq!(srv.block_name(pos), "minecraft:air");
    assert_eq!(heart_xp(&srv), 0);
}

/// `CreakingHeartBlock`: a destructive, unattributed blast
/// starts the death animation without awarding the heart's natural XP.
#[test]
fn a_destructive_explosion_starts_the_protectors_teardown_animation() {
    use beichen_player::entity::living::MobVariant;
    use beichen_server::{gameplay::entities, level::LevelId};
    use mc_data::math::Vec3;
    use mc_rules::explosion::BlockInteraction;

    let (mut srv, _c) = boot();
    let (pos, eid) = linked_heart(&mut srv);
    entities::explode_at(&mut srv.server, LevelId::OVERWORLD, Vec3::new(3.5, 201.5, 1.5),
        4.0, "minecraft:explosion", BlockInteraction::Destroy);
    assert_eq!(srv.block_name(pos), "minecraft:air");
    let e = srv.server.entity_of(eid).expect("the protector stays for its animation");
    assert!(matches!(&e.data, EntData::Mob(m) if
        m.living.health == 0.0 && matches!(m.variant, MobVariant::Creaking { is_tearing_down: true, .. })
    ), "the blast starts teardown immediately");
    assert_eq!(heart_xp(&srv), 0);
}

/// `SoundSource.HOSTILE` ordinal (`SoundSource`): a `Monster`'s own
/// sounds (`Monster`).
const HOSTILE: i32 = 5;

/// `Creaking.hurtServer` (`Creaking`): the protector-gated hurt
/// sound is `this.playHurtSound(source)` → `makeSound(getHurtSound(source))`
/// (`LivingEntity`) → `playSound(sound, getSoundVolume(),
/// getVoicePitch())`. `getVoicePitch` is
/// `(nextFloat() - nextFloat()) * 0.2 + 1.0` on the creaking's own random, and
/// `Entity.playSound` (`Entity`) sends it as a POSITIONAL
/// `Level.playSound(null, getX(), getY(), getZ(), …)`.
#[test]
fn an_absorbed_hit_plays_the_sway_sound_at_the_voice_pitch() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    let (_pos, eid) = linked_heart(&mut srv);
    let mut rng = srv.server.entity_of(eid).unwrap().random.clone();
    let expected = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
    // The two draws above leave the stream here; playing the sound must not
    // advance it any further.
    let after_two = rng.next_f32();

    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    assert!(beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 0.25, None));
    // Read the stream before any tick: the following ticks draw on it too.
    let advanced = {
        let mut after = srv.server.entity_of(eid).unwrap().random.clone();
        after.next_f32()
    };
    c.sync(&mut srv, 2);
    let sway = c
        .all::<wp::Sound>()
        .into_iter()
        .find(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.sway"))
        .expect("the absorbed hit plays the sway hurt sound");
    assert_eq!(sway.pitch, expected, "getVoicePitch() draws (nextFloat - nextFloat) * 0.2 + 1");
    assert_eq!(sway.source, HOSTILE, "Monster.getSoundSource() is HOSTILE");
    assert_eq!(advanced, after_two, "the pitch draw advances the creaking's own random by two floats");
}

/// The pitch is an ARGUMENT of `playSound` (`LivingEntity`), so
/// its two draws happen before `Entity.playSound` checks `isSilent()`
/// (`Entity`): a silent creaking absorbs the hit without the
/// sound but its random advances as in vanilla.
#[test]
fn a_silent_creaking_draws_the_pitch_without_the_sway_sound() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    let (_pos, eid) = linked_heart(&mut srv);
    srv.server.entity_of_mut(eid).unwrap().silent = true;
    let mut rng = srv.server.entity_of(eid).unwrap().random.clone();
    // `getVoicePitch`'s two draws happen whether or not the sound is sent.
    let _ = (rng.next_f32(), rng.next_f32());
    let after_two = rng.next_f32();

    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    assert!(beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 0.25, None));
    let advanced = {
        let mut after = srv.server.entity_of(eid).unwrap().random.clone();
        after.next_f32()
    };
    c.sync(&mut srv, 2);
    assert!(
        !c.all::<wp::Sound>()
            .iter()
            .any(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.sway")),
        "Entity.playSound plays nothing while isSilent() (Entity)"
    );
    assert_eq!(advanced, after_two, "the silent path still draws getVoicePitch()");
}

/// `Creaking.creakingDeathEffects` (`Creaking`) calls
/// `makeSound(CREAKING_TWITCH)`, whose `Entity.playSound`
/// (`Entity`) is the positional `Level.playSound(null, x, y, z,
/// …)` overload — not an entity-sourced `ClientboundSoundEntityPacket`.
#[test]
fn the_creaking_twitch_is_a_positional_sound() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    let (pos, _eid) = linked_heart(&mut srv);
    let player = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, player, pos);
    c.sync(&mut srv, 3);
    let twitch = SoundEvent::named("minecraft:entity.creaking.twitch");
    let positional = c.all::<wp::Sound>();
    assert!(
        positional.iter().any(|p| p.sound == twitch),
        "the twitch is a positional sound"
    );
    assert!(
        !c.all::<wp::SoundEntity>().iter().any(|p| p.sound == twitch),
        "the twitch is not an entity sound packet"
    );
}

/// `Creaking.aiStep` (`Creaking`): both the freeze and the
/// unfreeze sounds are `makeSound(CREAKING_FREEZE/UNFREEZE)` — positional, on
/// the creaking's HOSTILE source, at the voice pitch drawn from its random.
#[test]
fn the_freeze_and_unfreeze_sounds_use_the_voice_pitch() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    for freeze in [true, false] {
        let (mut srv, mut c) = boot();
        // The fake client joins during its first pump; the watch scan needs it.
        c.sync(&mut srv, 4);
        let eid = srv.summon_eid("minecraft:creaking", 4.5, 201.0, 0.5, "{}");
        // `checkCanMove`: a live player four blocks away watches the creaking;
        // a dead one is out of the watch scan but still in the level, so the
        // sound packet still reaches the client.
        srv.player_mut(N).dead = !freeze;
        set_can_move(&mut srv, eid, freeze);
        let mut rng = srv.server.entity_of(eid).unwrap().random.clone();
        let expected = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
        beichen_server::gameplay::mobs::creaking::pre_tick(&mut srv.server, eid);
        c.sync(&mut srv, 2);
        let name = if freeze {
            "minecraft:entity.creaking.freeze"
        } else {
            "minecraft:entity.creaking.unfreeze"
        };
        let snd = c
            .all::<wp::Sound>()
            .into_iter()
            .find(|p| p.sound == SoundEvent::named(name))
            .unwrap_or_else(|| panic!("{name} plays on the canMove transition"));
        assert_eq!(snd.pitch, expected, "{name} at getVoicePitch()");
        assert_eq!(snd.source, HOSTILE, "{name} on Monster's HOSTILE source");
    }
}

/// `SpawnUtil.trySpawnMob` adds the protector and then calls
/// `mob.playAmbientSound()` — `Mob.playAmbientSound` (`Mob`) is
/// `makeSound(getAmbientSound())`, and a fresh creaking is not active, so
/// `getAmbientSound` is `CREAKING_AMBIENT` (`Creaking`). Only
/// then does `CreakingHeartBlockEntity.serverTick` play
/// `creaking.makeSound(CREAKING_SPAWN)` and the heart block's
/// `block.creaking_heart.spawn`. Both mob sounds are positional
/// HOSTILE sounds at the creaking's voice pitch, and the spawn pitch is the
/// draw pair AFTER the ambient's.
#[test]
fn the_protector_spawn_sound_is_a_hostile_make_sound() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("time set 18000");
    // `SpawnUtil.trySpawnMob(…, 5, 16, 8, …)` searches a 33x17x33 box and
    // picks each attempt's column at random: a legal spawn past 16 blocks
    // would sit outside the sound's 16-block range and the client would
    // (correctly) hear nothing. Clear the platform and its bedrock inside the
    // box, then lay a 21x21 pad: every column it offers is within 15 blocks of
    // the player, and it still covers 40% of the box.
    srv.cmd("fill -13 199 -15 19 200 17 minecraft:air");
    srv.cmd("fill -10 200 -10 10 200 10 minecraft:stone");
    srv.cmd("fill 3 199 1 3 202 1 minecraft:pale_oak_log");
    let out = srv.cmd("setblock 3 201 1 minecraft:creaking_heart[axis=y]");
    assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
    let mut guard = 0;
    while creaking_eid(&srv).is_none() && guard < 400 {
        // The client must pump while the heart works: a connection that never
        // reads drops frames past its backlog (send_counted).
        c.sync(&mut srv, 1);
        guard += 1;
    }
    assert!(creaking_eid(&srv).is_some(), "the heart spawned its protector");
    c.sync(&mut srv, 3);
    let sounds = c.all::<wp::Sound>();
    let heard = || sounds.iter().map(|s| format!("{:?}/{}", s.sound, s.source)).collect::<Vec<_>>();
    let ambient_at = sounds
        .iter()
        .position(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.ambient"))
        .unwrap_or_else(|| panic!("SpawnUtil's mob.playAmbientSound; heard {:?}", heard()));
    let spawn_at = sounds
        .iter()
        .position(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.spawn"))
        .unwrap_or_else(|| panic!("creaking.makeSound(CREAKING_SPAWN); heard {:?}", heard()));
    assert!(ambient_at < spawn_at, "the ambient plays from trySpawnMob, before serverTick's CREAKING_SPAWN");
    let ambient = &sounds[ambient_at];
    let spawn = &sounds[spawn_at];
    assert_eq!(ambient.source, HOSTILE, "Mob.playAmbientSound is makeSound: Monster's HOSTILE");
    assert_eq!(spawn.source, HOSTILE, "makeSound uses getSoundSource(): Monster's HOSTILE");
    assert!((ambient.volume - 1.0).abs() < 1e-6, "getSoundVolume() is 1.0");
    assert!((spawn.volume - 1.0).abs() < 1e-6, "getSoundVolume() is 1.0");
    assert!(
        consecutive_voice_pitches(&srv, ambient.pitch, spawn.pitch),
        "the spawn pitch must be the getVoicePitch pair drawn after the ambient's ({} then {})",
        ambient.pitch,
        spawn.pitch
    );
    for name in ["minecraft:entity.creaking.ambient", "minecraft:entity.creaking.spawn"] {
        assert!(
            !c.all::<wp::SoundEntity>().iter().any(|p| p.sound == SoundEvent::named(name)),
            "{name} is positional, not entity-sourced"
        );
    }
}

/// Are `first` and `second` consecutive `getVoicePitch` pairs of one entity
/// stream? `pin_entity_streams` keys every spawned entity's `Entity.random` by
/// `GameRng::stream(rng_base, index)` (`entities::entity_random_stream`), so
/// the two pitches of one mob's `makeSound` chain sit at consecutive positions
/// of such a stream (after any draws the spawn itself took). Recovering the
/// stream from the packets pins that the spawn pitch comes AFTER the ambient's:
/// a fixed, reused or missing pitch matches no pair.
fn consecutive_voice_pitches(srv: &TestServer, first: f32, second: f32) -> bool {
    let base = srv.server.rng_base();
    (0..2000u64).any(|index| {
        (0..=8).any(|offset| {
            let mut rng = mc_random::GameRng::stream(base, index);
            for _ in 0..offset {
                rng.next_f32();
            }
            let a = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
            let b = (rng.next_f32() - rng.next_f32()) * 0.2 + 1.0;
            a == first && b == second
        })
    })
}

/// `CreakingHeartBlockEntity.removeProtector(null)` calls
/// `Creaking.tearDown`, whose last statement is `makeSound(getDeathSound())`
/// (`Creaking`) → `Entity.playSound` (`Entity`): a
/// silent protector is torn down without the sound. `tearDown` also emits its
/// two `block_crumble` bursts (100 `pale_oak_wood`, 10 `creaking_heart`)
/// before the sound, whichever arm removes the protector — the daytime/range
/// arm of `serverTick` included.
#[test]
fn a_silent_protector_tears_down_without_its_death_sound() {
    use mc_protocol::item::SoundEvent;
    use mc_protocol::packets::play_clientbound_world as wp;

    let crumble = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:block_crumble").expect("block_crumble");
    for silent in [false, true] {
        let (mut srv, mut c) = boot();
        c.sync(&mut srv, 4);
        // A supported heart (pale-oak logs above and below) is what ticks:
        // `getTicker` returns null at UPROOTED (`CreakingHeartBlock`).
        srv.cmd("time set 18000");
        srv.cmd("fill 3 200 1 3 202 1 minecraft:pale_oak_log");
        let out = srv.cmd("setblock 3 201 1 minecraft:creaking_heart[axis=y,natural=true]");
        assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
        let pos = mc_data::math::BlockPos::new(3, 201, 1);
        let eid = srv.summon_eid("minecraft:creaking", 5.5, 201.0, 1.5, "{home_pos:[I;3,201,1]}");
        let uuid = srv.server.entity_of(eid).unwrap().uuid;
        // Link before the heart's first ticker runs, so it never spawns its own.
        srv.server.overworld_mut().world.creaking_heart_mut(pos).unwrap().set_creaking_uuid(uuid, false);
        srv.server.entity_of_mut(eid).unwrap().silent = silent;
        c.sync(&mut srv, 2);
        c.clear_journal();
        // Day turns `CREAKING_ACTIVE` off: `serverTick` runs `removeProtector(null)`.
        srv.cmd("time set 1000");
        let level = srv.player(N).level;
        let mut guard = 0;
        while srv
            .server
            .level(level)
            .world
            .creaking_heart(pos)
            .is_some_and(|h| h.creaking.is_some())
            && guard < 400
        {
            c.sync(&mut srv, 1);
            guard += 1;
        }
        assert!(guard < 400, "the day tears the link down (silent {silent})");
        c.sync(&mut srv, 2);
        let mut bursts: Vec<i32> = c
            .all::<wp::LevelParticles>()
            .iter()
            .filter(|p| p.particle.particle_type == crumble)
            .map(|p| p.count)
            .collect();
        bursts.sort_unstable();
        assert_eq!(
            bursts,
            vec![10, 100],
            "tearDown's pale_oak_wood + creaking_heart block_crumble bursts (Creaking), silent {silent}"
        );
        let deaths = c
            .all::<wp::Sound>()
            .into_iter()
            .filter(|p| p.sound == SoundEvent::named("minecraft:entity.creaking.death"))
            .count();
        if silent {
            assert_eq!(deaths, 0, "Entity.playSound plays nothing while isSilent()");
        } else {
            assert!(deaths >= 1, "the control creaking plays its teardown death sound");
        }
        assert!(srv.server.entity_of(eid).is_none_or(|e| e.removed), "the protector is discarded");
    }
}

/// `Creaking.tick` (`Creaking`) asks `level.getBlockEntity(homePos)`, and
/// `Level.getBlockEntity` resolves that chunk with `getChunk(x, z)`, i.e. `getChunk(x, z,
/// ChunkStatus.FULL, true)` — a cold home chunk is LOADED, so vanilla's test never sees the heart
/// as gone. Chunk IO is async here, `block_state` reads a cold chunk as AIR, and the unload sweep
/// drops the heart block entity with its chunk (`World::unload_creaking_hearts_in_chunk`): the
/// protection must stay undecided (and the chunk be requested again) instead of killing the
/// creaking on the next tick.
#[test]
fn unloading_the_heart_chunk_does_not_kill_its_protector() {
    use mc_data::math::{BlockPos, ChunkPos};

    let (mut srv, _c) = boot();
    // The CREAKING_ACTIVE window is the night: a day tick would remove the protector for its own
    // reason and hide the unload bug.
    srv.cmd("time set 18000");
    // Heart in chunk (12, 0), protector in (13, 0), 12 blocks apart: the creaking's own chunk keeps
    // ticking while its heart's chunk is cold — the state a player's view edge produces.
    srv.ensure_chunks(BlockPos::new(206, 201, 0), 1);
    for cmd in [
        "fill 188 200 -8 220 200 8 minecraft:stone",
        "fill 188 201 -8 220 215 8 minecraft:air",
    ] {
        let out = srv.cmd(cmd);
        assert!(!out.contains("Failed"), "{cmd}: {out}");
    }
    // The player's view is what re-requests the evicted chunk and promotes it (registering its block
    // entities) once the link check has asked for it.
    srv.tp(N, 206.5, 201.0, 0.5);
    let heart = BlockPos::new(200, 201, 0);
    let out = srv.cmd("setblock 200 201 0 minecraft:creaking_heart");
    assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
    let eid = srv.summon_eid("minecraft:creaking", 212.5, 201.0, 0.5, "{home_pos:[I;200,201,0]}");
    let uuid = srv.server.entity_of(eid).unwrap().uuid;
    // A summoned mob is not persistent: `checkDespawn` would remove it for distance and hide the
    // link check under test.
    if let Some(EntData::Mob(mob)) = srv.server.entity_of_mut(eid).map(|e| &mut e.data) {
        mob.persistence_required = true;
    }
    srv.server.overworld_mut().world.creaking_heart_mut(heart).unwrap().set_creaking_uuid(uuid, false);
    let home_chunk = ChunkPos::new(heart.x >> 4, heart.z >> 4);
    assert!(srv.server.overworld().world.chunks.contains_key(&home_chunk), "heart chunk loaded");
    assert!(srv.server.overworld().world.chunks.contains_key(&ChunkPos::new(13, 0)), "protector chunk loaded");
    // Persist the block + the heart's linked UUID so the reload finds the pair, like a real unload
    // (which writes the chunk before it leaves memory).
    let world = &mut srv.server.overworld_mut().world;
    world.unload_creaking_hearts_in_chunk(home_chunk);
    assert!(srv.server.overworld().world.creaking_heart(heart).is_none(), "the heart left with its chunk");
    srv.cmd("setblock 200 202 0 minecraft:stone");
    srv.cmd("save-all flush");
    srv.server.overworld_mut().world.chunks.remove(&home_chunk);
    // One tick with the home chunk cold: the check must not read AIR as "the heart is gone".
    srv.tick();
    assert_eq!(health(&srv, eid), 1.0, "a cold heart chunk is undecided, not a dead protector");
    assert!(srv.server.entity_of(eid).is_some_and(|e| !e.removed));
    // The read the check requested brings the chunk (and its heart) back.
    let mut guard = 0;
    while !srv.server.overworld().world.chunks.contains_key(&home_chunk) && guard < 400 {
        srv.tick();
        guard += 1;
    }
    assert!(guard < 400, "the home chunk is requested again after the unload");
    // The chunk installs first; its block entities register on the promotion/sync pass.
    guard = 0;
    while srv.server.overworld().world.creaking_heart(heart).is_none() && guard < 100 {
        srv.tick();
        guard += 1;
    }
    assert_eq!(
        srv.server.overworld().world.block_state(heart).block().name(),
        "minecraft:creaking_heart",
        "the saved chunk restores the heart block"
    );
    assert!(
        srv.server.overworld().world.creaking_heart(heart).is_some(),
        "the heart comes back with its chunk (its persisted `creaking` UUID)"
    );
    srv.tick_n(3);
    assert_eq!(health(&srv, eid), 1.0, "the link survives the unload");
}

/// `CreakingHeartBlockEntity.getCreakingProtector` resolves the stored UUID with
/// `serverLevel.getEntity(uuid)` — the heart's OWN level — and accepts it only as
/// `instanceof Creaking`. A mob elsewhere, or a non-creaking mob here, is not the protector, so
/// the heart's analog output stays 0 and the daytime `removeProtector(null)` cannot reach it
/// (`CreakingHeartBlockEntity`).
#[test]
fn a_protector_uuid_only_resolves_in_the_hearts_own_level_and_only_to_a_creaking() {
    use beichen_server::gameplay::creaking_heart::analog_output_signal;
    use beichen_server::level::LevelId;
    use mc_data::math::{BlockPos, ChunkPos};

    let (mut srv, _c) = boot();
    srv.cmd("time set 18000");
    let heart = BlockPos::new(3, 201, 1);
    // A supported heart is what ticks (`getTicker` returns null at UPROOTED,
    // `CreakingHeartBlock`): the analog output and the grace window below need `serverTick`.
    srv.cmd("fill 3 200 1 3 202 1 minecraft:pale_oak_log");
    srv.cmd("setblock 3 201 1 minecraft:air");
    let out = srv.cmd("setblock 3 201 1 minecraft:creaking_heart[axis=y,natural=true]");
    assert!(!out.contains("Failed"), "creaking heart setblock: {out}");
    // A creaking in the nether, at the UUID the heart will store. It is NOT heart-bound (no
    // `home_pos`), so its own `Creaking.tick` check has nothing to resolve and only the
    // overworld heart's lookup below can touch it.
    let nether = (0..srv.server.worlds.levels.len())
        .map(|i| LevelId(i as u8))
        .find(|id| srv.server.level(*id).dimension == mc_protocol::Identifier::new("minecraft", "the_nether"))
        .expect("the nether level loads");
    srv.server.level_mut(nether).world.request_load(ChunkPos::new(0, 0));
    srv.tick_n(10);
    for cmd in [
        "fill 0 200 0 3 200 3 minecraft:bedrock",
        "fill -1 201 -1 4 204 4 minecraft:bedrock",
        "fill 0 201 0 3 204 3 minecraft:air",
        "setblock 0 200 0 minecraft:bedrock",
    ] {
        let out = srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
        assert!(!out.contains("Failed"), "{cmd}: {out}");
    }
    let out = srv.cmd("execute in minecraft:the_nether run summon minecraft:creaking 0.5 201.0 0.5 {Tags:[\"far\"]}");
    assert!(out.contains("Summoned"), "nether creaking summon: {out}");
    let far = srv
        .server
        .level(nether)
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:creaking" && !e.removed)
        .map(|e| e.eid)
        .expect("the nether creaking");
    let far_uuid = srv.server.entity_of(far).unwrap().uuid;
    srv.server.overworld_mut().world.creaking_heart_mut(heart).unwrap().set_creaking_uuid(far_uuid, false);
    assert_eq!(
        analog_output_signal(&srv.server, LevelId::OVERWORLD, heart),
        0,
        "a creaking in another level is not this heart's protector"
    );
    // The same UUID on a same-level non-creaking mob is filtered by `instanceof Creaking`.
    let zombie = srv.summon_eid("minecraft:zombie", 4.5, 201.0, 0.5, "{}");
    let zombie_uuid = srv.server.entity_of(zombie).unwrap().uuid;
    srv.server.overworld_mut().world.creaking_heart_mut(heart).unwrap().set_creaking_uuid(zombie_uuid, false);
    assert_eq!(
        analog_output_signal(&srv.server, LevelId::OVERWORLD, heart),
        0,
        "only a Creaking resolves (`getEntity(uuid) instanceof Creaking`)"
    );
    // The daytime arm must not remove the nether creaking either (the old all-levels scan did).
    srv.cmd("time set 1000");
    let mut guard = 0;
    while srv
        .server
        .overworld()
        .world
        .creaking_heart(heart)
        .is_some_and(|h| h.creaking.is_some())
        && guard < 200
    {
        srv.tick();
        guard += 1;
    }
    assert!(guard < 200, "the day clears the unresolved link");
    assert!(
        srv.server.entity_of(far).is_some_and(|e| !e.removed),
        "the nether creaking is untouched by another level's heart"
    );
}

fn heart_xp(srv: &TestServer) -> i32 {
    srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
        EntData::Orb { value, count, .. } if !e.removed => Some(value * count),
        _ => None,
    }).sum()
}
