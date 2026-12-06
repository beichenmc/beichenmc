//! `Entity.playSound` (`Entity`) plays nothing while the entity `isSilent()`. A chicken that lays an egg
//! plays `CHICKEN_EGG` through `playSound` (`Chicken`); a silent chicken plays no sound. A zombie's hurt and death
//! sounds go through `makeSound` / `playHurtSound` → `playSound` (`LivingEntity`), so a
//! silent zombie takes its hits and dies without them.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::farm;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SilentSound";
/// `SoundSource.HOSTILE` ordinal (`SoundSource`): a zombie's own sounds.
const HOSTILE: i32 = 5;

/// The number of `minecraft:entity.chicken.egg` sound packets the client received after a chicken lays an egg.
fn egg_sounds(silent: bool) -> usize {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:chicken 2.5 201.0 2.5 {NoAI:1b}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:chicken")
        .map(|e| e.eid)
        .expect("chicken");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.silent = silent;
        assert!(matches!(e.data, EntData::Mob(_)));
    }
    farm::lay_egg(&mut srv.server, eid);
    c.sync(&mut srv, 2);
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.chicken.egg"))
        .count()
}

#[test]
fn a_silent_chicken_lays_its_egg_without_the_sound() {
    assert_eq!(egg_sounds(false), 1, "a chicken that is not silent plays CHICKEN_EGG once");
    assert_eq!(egg_sounds(true), 0, "Entity.playSound does nothing while isSilent() (Entity)");
}

/// The zombie's health, or `None` once it is gone.
fn zombie_health(srv: &TestServer, eid: i32) -> Option<f32> {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => Some(m.living.health),
        _ => None,
    }
}

/// Sword-hits a zombie up to four times and returns whether a hit landed, and the HOSTILE and `entity.zombie.death` sound
/// packets the client got over the attempts. A hit plays the hurt and death sounds only when it `tookFullDamage`
/// (`LivingEntity`): inside the 20-tick damage cooldown only the excess over `lastHurt`
/// lands and nothing plays, so each attempt waits the cooldown out. `kill` drops the zombie to half a point first, so the
/// hit is the killing one.
fn sword_hits(silent: bool, kill: bool) -> (bool, usize, usize) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // Night, so the zombie does not burn in daylight.
    srv.cmd("time set 18000");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "diamond_sword", 1);
    c.hold(&mut srv, "diamond_sword");
    let nbt = if silent {
        "{NoAI:1b,Silent:1b,PersistenceRequired:1b}"
    } else {
        "{NoAI:1b,PersistenceRequired:1b}"
    };
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, nbt);
    c.sync(&mut srv, 15);
    let (mut landed, mut hostile, mut death) = (false, 0, 0);
    for _ in 0..4 {
        if kill {
            if let Some(EntData::Mob(m)) = srv.server.entity_of_mut(zombie).map(|e| &mut e.data) {
                m.living.health = 0.5;
            }
        }
        let before = zombie_health(&srv, zombie);
        c.clear_journal();
        c.attack(&mut srv, zombie);
        c.sync(&mut srv, 6);
        landed |= zombie_health(&srv, zombie).map_or(true, |h| before.is_some_and(|b| h < b));
        let sounds = c.all::<wp::Sound>();
        hostile += sounds.iter().filter(|s| s.source == HOSTILE).count();
        death += sounds.iter().filter(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.death")).count();
        if hostile > 0 || death > 0 {
            break;
        }
        srv.tick_n(25);
    }
    (landed, hostile, death)
}

#[test]
fn a_silent_zombie_takes_a_hit_without_the_hurt_sound() {
    let (_, hostile, _) = sword_hits(false, false);
    assert!(hostile >= 1, "a zombie that is not silent plays its own (HOSTILE) hurt sound on a hit, got {hostile}");
    let (landed, hostile, _) = sword_hits(true, false);
    assert!(landed, "the silent zombie takes the hit, so silence is the only difference");
    assert_eq!(hostile, 0, "Entity.playSound does nothing while isSilent() (Entity)");
}

#[test]
fn a_silent_zombie_dies_without_the_death_sound() {
    let (_, _, death) = sword_hits(false, true);
    assert!(death >= 1, "a zombie that is not silent plays entity.zombie.death on its killing hit, got {death}");
    let (landed, hostile, death) = sword_hits(true, true);
    assert!(landed, "the silent zombie is killed by the hit");
    assert_eq!(death, 0, "Entity.playSound does nothing while isSilent() (Entity)");
    assert_eq!(hostile, 0, "a silent zombie's death plays no HOSTILE sound");
}

/// `Mob.baseTick`'s ambient roll (`Mob`) ends in `playAmbientSound` →
/// `makeSound` → `Entity.playSound` (`Entity`), so the same
/// `isSilent()` gate that swallows the hurt sound swallows the ambient one.
/// The counter is forced positive so the roll fires on the first tick; a live
/// run showed this path broadcasting `entity.zombie.ambient` for a `Silent:1b`
/// zombie because it skipped `play_mob_sound`'s gate.
#[test]
fn a_silent_zombie_never_plays_its_ambient() {
    fn ambient_sounds(silent: bool) -> usize {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        srv.cmd("time set 18000");
        let mut c = FakeClient::connect(&mut srv, N);
        srv.tp(N, 0.5, 201.0, 0.5);
        let nbt = if silent {
            "{NoAI:1b,Silent:1b,PersistenceRequired:1b}"
        } else {
            "{NoAI:1b,PersistenceRequired:1b}"
        };
        let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, nbt);
        if let Some(EntData::Mob(m)) = srv.server.entity_of_mut(zombie).map(|e| &mut e.data) {
            // `ambientSoundTime` — forcing it positive makes the first
            // `nextInt(1000) < ambientSoundTime++` roll land (Mob).
            m.ambient_sound_time = 1000;
        }
        c.clear_journal();
        srv.tick();
        c.sync(&mut srv, 2);
        c.all::<wp::Sound>()
            .into_iter()
            .filter(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.ambient"))
            .count()
    }
    assert_eq!(ambient_sounds(false), 1, "a live zombie with a ripe counter plays entity.zombie.ambient");
    assert_eq!(ambient_sounds(true), 0, "Entity.playSound does nothing while isSilent() (Entity)");
}
