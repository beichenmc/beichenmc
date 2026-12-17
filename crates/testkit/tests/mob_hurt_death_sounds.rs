//! `LivingEntity.hurtServer` (`LivingEntity`) plays the type's `getHurtSound` when a hit lands and the mob lives,
//! and its `getDeathSound` on the killing hit. The per-type ids are the class overrides (`Cow`/`AbstractCow`,
//! `Zombie`, `Creeper`, `Wolf`) with the classic variant sets (`cow_sound_variant`, `wolf_sound_variant`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "MobSoundsT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Night, so a zombie does not burn in daylight (its fire damage blocks the hit).
    srv.cmd("time set 18000");
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Summons `kind` at the player's side with `NoAI` (it does not retaliate) and returns the eid of the one nearest that point:
/// a natural mob of the same type can spawn at night, so the first match is not necessarily this one.
fn summon(srv: &mut TestServer, kind: &str) -> i32 {
    summon_with_nbt(srv, kind, "{NoAI:1b}")
}

fn summon_with_nbt(srv: &mut TestServer, kind: &str, nbt: &str) -> i32 {
    srv.cmd(&format!("summon minecraft:{kind} 2.5 201.0 0.5 {nbt}"));
    srv.tick_n(20);
    let want = (2.5f64, 201.0f64, 0.5f64);
    let dist = |p: mc_data::math::Vec3| (p.x - want.0).powi(2) + (p.y - want.1).powi(2) + (p.z - want.2).powi(2);
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == format!("minecraft:{kind}"))
        .min_by(|a, b| dist(a.pos).partial_cmp(&dist(b.pos)).unwrap_or(std::cmp::Ordering::Equal))
        .map(|e| e.eid)
        .expect("mob summoned")
}

/// Ticks until the mob's `hurtTime` is zero, so the next hit is not blocked by the hurt immunity.
fn wait_hurt_immunity(srv: &mut TestServer, eid: i32) {
    for _ in 0..60 {
        let hurt_time = match srv.server.entity_of(eid).map(|e| &e.data) {
            Some(EntData::Mob(m)) => m.living.hurt_time,
            _ => 0,
        };
        if hurt_time <= 0 {
            return;
        }
        srv.tick_n(1);
    }
}

/// Hits the mob with the player and returns the sound ids received for the hit. An attack sometimes does no damage in this
/// rig (the health stays put), so the hit is retried after the hurt immunity, up to five times, until `expect` arrives.
/// `before_each` runs before every attempt (a kill drops the health there).
fn hit_until_sounds(
    srv: &mut TestServer,
    c: &mut FakeClient,
    eid: i32,
    expect: &str,
    before_each: impl Fn(&mut TestServer, i32),
) -> Vec<wp::Sound> {
    let mut last = Vec::new();
    for _ in 0..5 {
        wait_hurt_immunity(srv, eid);
        before_each(srv, eid);
        c.clear_journal();
        c.attack(srv, eid);
        c.sync(srv, 4);
        last = c.all::<wp::Sound>();
        if last.iter().any(|s| format!("{:?}", s.sound) == expect) {
            break;
        }
    }
    last
}

fn hit_until(
    srv: &mut TestServer,
    c: &mut FakeClient,
    eid: i32,
    expect: &str,
    before_each: impl Fn(&mut TestServer, i32),
) -> Vec<String> {
    hit_until_sounds(srv, c, eid, expect, before_each)
        .into_iter()
        .map(|s| format!("{:?}", s.sound))
        .collect()
}

fn no_change(_: &mut TestServer, _: i32) {}

/// Drops the mob to half a health point before the hit: the killing hit (`LivingEntity.hurtServer`'s dead branch).
fn to_half_health(srv: &mut TestServer, eid: i32) {
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("mob").data {
        m.living.health = 0.5;
    }
}

fn named(id: &str) -> String {
    format!("{:?}", SoundEvent::named(id))
}

#[test]
fn a_cow_hurt_and_death_are_the_classic_cow_sounds() {
    let (mut srv, mut c) = boot();
    let cow = summon(&mut srv, "cow");
    let got = hit_until(&mut srv, &mut c, cow, &named("minecraft:entity.cow.hurt"), no_change);
    assert!(got.contains(&named("minecraft:entity.cow.hurt")), "a cow's hurt is entity.cow.hurt: {got:?}");
    assert!(!got.contains(&named("minecraft:entity.generic.hurt")), "no generic hurt for a cow");
    let died = hit_until(&mut srv, &mut c, cow, &named("minecraft:entity.cow.death"), to_half_health);
    assert!(died.contains(&named("minecraft:entity.cow.death")), "a cow's death is entity.cow.death: {died:?}");
}

#[test]
fn a_zombie_hurts_with_its_own_sound_and_dies_with_its_own_sound() {
    let (mut srv, mut c) = boot();
    let zombie = summon(&mut srv, "zombie");
    let got = hit_until(&mut srv, &mut c, zombie, &named("minecraft:entity.zombie.hurt"), no_change);
    assert!(got.contains(&named("minecraft:entity.zombie.hurt")), "a zombie's hurt is entity.zombie.hurt: {got:?}");
    let died = hit_until(&mut srv, &mut c, zombie, &named("minecraft:entity.zombie.death"), to_half_health);
    assert!(died.contains(&named("minecraft:entity.zombie.death")), "a zombie's death is entity.zombie.death: {died:?}");
}

#[test]
fn a_creeper_hurts_with_its_own_sound() {
    let (mut srv, mut c) = boot();
    let creeper = summon(&mut srv, "creeper");
    let got = hit_until(&mut srv, &mut c, creeper, &named("minecraft:entity.creeper.hurt"), no_change);
    assert!(got.contains(&named("minecraft:entity.creeper.hurt")), "a creeper's hurt is entity.creeper.hurt: {got:?}");
}

#[test]
fn a_wolf_hurts_and_dies_with_its_classic_sound_set() {
    let (mut srv, mut c) = boot();
    let wolf = summon(&mut srv, "wolf");
    assert!(matches!(
        srv.server.entity_of(wolf).map(|e| &e.data),
        Some(EntData::Mob(m)) if matches!(m.variant, MobVariant::Wolf { .. })
    ));
    let got = hit_until(&mut srv, &mut c, wolf, &named("minecraft:entity.wolf.hurt"), no_change);
    assert!(got.contains(&named("minecraft:entity.wolf.hurt")), "a classic wolf's hurt is entity.wolf.hurt: {got:?}");
    let died = hit_until(&mut srv, &mut c, wolf, &named("minecraft:entity.wolf.death"), to_half_health);
    assert!(died.contains(&named("minecraft:entity.wolf.death")), "a classic wolf's death is entity.wolf.death: {died:?}");
}

#[test]
fn a_baby_zombie_hurts_and_dies_with_baby_voice_pitch_while_adult_uses_adult_pitch() {
    let (mut srv, mut c) = boot();
    let adult = summon_with_nbt(&mut srv, "zombie", "{NoAI:1b}");
    let adult_sounds = hit_until_sounds(&mut srv, &mut c, adult, &named("minecraft:entity.zombie.hurt"), no_change);
    let adult_hurt = adult_sounds
        .iter()
        .find(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.hurt"))
        .expect("adult zombie hurt sound");
    assert!(
        (adult_hurt.pitch - 1.0).abs() <= 0.2 + 1e-6,
        "adult zombie hurt pitch must be around 1.0 (0.8..=1.2), got {}",
        adult_hurt.pitch
    );

    let baby = {
        let (mut srv, mut c) = boot();
        let baby = summon_with_nbt(&mut srv, "zombie", "{NoAI:1b,IsBaby:1b}");
        assert!(
            matches!(
                srv.server.entity_of(baby).map(|e| &e.data),
                Some(EntData::Mob(m)) if m.variant.is_baby()
            ),
            "summoned zombie must have IsBaby:1b"
        );
        let baby_sounds = hit_until_sounds(&mut srv, &mut c, baby, &named("minecraft:entity.zombie.hurt"), no_change);
        let baby_hurt = baby_sounds
            .iter()
            .find(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.hurt"))
            .expect("baby zombie hurt sound");
        assert!(
            (baby_hurt.pitch - 1.5).abs() <= 0.2 + 1e-6,
            "baby zombie hurt pitch must be around 1.5 (1.3..=1.7), got {}",
            baby_hurt.pitch
        );

        let baby_death_sounds = hit_until_sounds(&mut srv, &mut c, baby, &named("minecraft:entity.zombie.death"), to_half_health);
        let baby_death = baby_death_sounds
            .iter()
            .find(|s| s.sound == SoundEvent::named("minecraft:entity.zombie.death"))
            .expect("baby zombie death sound");
        assert!(
            (baby_death.pitch - 1.5).abs() <= 0.2 + 1e-6,
            "baby zombie death pitch must be around 1.5 (1.3..=1.7), got {}",
            baby_death.pitch
        );
        baby
    };
    let _ = baby;
}
