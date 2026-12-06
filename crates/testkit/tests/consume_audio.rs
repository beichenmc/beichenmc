//! What OTHER players hear and see when someone eats or drinks
//! (`Consumable`, `ItemStack`,
//! `FoodProperties`, `ServerPlayer`).
//!
//! - During the hold: `ItemStack.onUseTick` calls
//!   `Consumable.shouldEmitParticlesAndSounds(remaining)` — true once more than
//!   `floor(consumeTicks * 0.21875)` ticks were used AND `remaining % 4 == 0`
//!   (`Consumable`) — which emits 5 `minecraft:item` particles and
//!   the eat/drink sound.
//! - On completion: `emitParticlesAndSounds(…, 16)` — 16 particles and one
//!   sound at the eat (`0.5|1.0`, `triangle(1.0, 0.2)`) or drink
//!   (`0.5`, `randomBetween(0.9, 1.0)`) parameters, then the `Food` listener's
//!   sound at NEUTRAL/1.0 and the player-only burp at PLAYERS/0.5.
//!
//! The consume sound is sent to everyone but the eater (`Player.playSound` excludes itself), which is what a second
//! client observes. The two food sounds are `level.playSound(null, …)` and reach the eater too.
//! No eating particle is sent by the server at all (see `eating_sends_no_item_particles_to_anyone`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "EatObs";
const OBS: &str = "EatWatch";

fn sound_name(s: &wp::Sound) -> String {
    match &s.sound {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1).unwrap_or("<unknown>").to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let mut o = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 2.5, 201.0, 0.5);
    c.sync(&mut srv, 6);
    o.sync(&mut srv, 6);
    (srv, c, o)
}

#[test]
fn eating_emits_the_use_tick_cadence_and_the_finish_sounds() {
    let (mut srv, mut c, mut o) = boot();
    srv.give(N, "golden_apple", 1);
    c.until(&mut srv, "apple in the mirror", 300, |c| c.inv_count("golden_apple") == 1);
    c.hold(&mut srv, "golden_apple");
    o.clear_journal();

    // One use = a 32-tick hold; the client consumes and ticks it out.
    c.consume(&mut srv);
    o.sync(&mut srv, 6);

    let sounds: Vec<wp::Sound> = o.all::<wp::Sound>();
    let horn_name = |s: &wp::Sound| sound_name(s);
    let eat: Vec<&wp::Sound> = sounds
        .iter()
        .filter(|s| horn_name(s) == "minecraft:entity.generic.eat")
        .collect();
    // `shouldEmitParticlesAndSounds`: wait = (int)(32*0.21875) = 7, so remaining
    // 32-7=25 down to 1, every 4th → remaining 24,20,16,12,8,4 (6 emissions),
    // each 1 sound; then the completion's own emitParticlesAndSounds sound and
    // the Food listener's.
    assert!(
        eat.len() >= 6,
        "the hold emits the eat sound every 4 ticks after the first quarter, plus \
         the completion: got {} ({:?})",
        eat.len(),
        sounds.iter().map(horn_name).collect::<Vec<_>>()
    );
    // `ItemStack.onUseTick` emits at volume 0.5|1.0 and `triangle(1.0, 0.2)`
    // pitch; the Food listener's completion sound is NEUTRAL at 1.0 and
    // `triangle(1.0, 0.4)` pitch.
    let neutral = eat
        .iter()
        .find(|s| s.source == 6)
        .expect("the Food listener plays the consumable sound on NEUTRAL");
    assert!((neutral.volume - 1.0).abs() < 1e-4, "NEUTRAL volume 1.0, got {}", neutral.volume);
    assert!(
        (0.6 - 1e-4..=1.4 + 1e-4).contains(&neutral.pitch),
        "triangle(1.0, 0.4) stays within [0.6, 1.4], got {}",
        neutral.pitch
    );
    let tick_sound = eat
        .iter()
        .find(|s| s.source == 7)
        .expect("the use-tick sound plays on PLAYERS");
    assert!(
        (tick_sound.volume - 0.5).abs() < 1e-4 || (tick_sound.volume - 1.0).abs() < 1e-4,
        "eat volume is 0.5 or 1.0, got {}",
        tick_sound.volume
    );

    // The player-only burp: PLAYERS source, volume 0.5, pitch in [0.9, 1.0).
    let burp = sounds
        .iter()
        .find(|s| horn_name(s) == "minecraft:entity.player.burp")
        .expect("a food plays the burp for the others");
    assert_eq!(burp.source, 7, "PLAYERS");
    assert!((burp.volume - 0.5).abs() < 1e-4, "burp volume 0.5");
    assert!(
        (0.9..1.0 + 1e-4).contains(&burp.pitch),
        "burp pitch randomBetween(0.9, 1.0), got {}",
        burp.pitch
    );

    // No item particles: the server never sends them (`eating_sends_no_item_particles_to_anyone`).

    // The eater's own client gets none of the use-tick or completion consume sounds (`Player.playSound` excludes it);
    // it hears only the Food listener's NEUTRAL copy (`the_eater_hears_the_food_sounds`).
    let own: Vec<(String, i32, f32)> = c
        .all::<wp::Sound>()
        .iter()
        .map(|s| (sound_name(s), s.source, s.volume))
        .collect();
    assert!(
        !own.iter().any(|(n, source, _)| n == "minecraft:entity.generic.eat" && *source == 7),
        "the PLAYERS consume sounds exclude the eater: {own:?}"
    );
}

#[test]
fn vanished_eating_and_burping_reach_the_eater_and_staff_but_not_hiding_viewers() {
    let (mut srv, mut c, mut o) = boot();
    let mut staff = FakeClient::connect(&mut srv, "EatStaff");
    srv.tp("EatStaff", 4.5, 201.0, 0.5);
    staff.barrier(&mut srv);
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    srv.player_mut(OBS).hidden_entities.insert(eid);
    let heard = |client: &FakeClient, name: &str| {
        client.all::<wp::Sound>().iter().any(|s| sound_name(s) == name)
    };
    let eat = "minecraft:entity.generic.eat";
    let burp = "minecraft:entity.player.burp";
    srv.give(N, "golden_apple", 2);
    c.until(&mut srv, "apples", 300, |c| c.inv_count("golden_apple") == 2);
    c.hold(&mut srv, "golden_apple");
    c.consume(&mut srv);
    staff.until(&mut srv, "staff hears the burp", 200, |c| heard(c, burp));
    c.barrier(&mut srv);
    o.barrier(&mut srv);
    assert!(heard(&c, eat) && heard(&c, burp), "the eater still hears the finish sounds");
    assert!(heard(&staff, eat), "staff still hears eating");
    assert!(!heard(&o, eat) && !heard(&o, burp), "a viewer hiding the eater hears neither sound");

    srv.server.set_hidden_by_default(uuid, false);
    srv.player_mut(OBS).hidden_entities.remove(&eid);
    c.consume(&mut srv);
    o.until(&mut srv, "observer hears the burp after unvanish", 200, |c| heard(c, burp));
    assert!(heard(&o, eat));
}

#[test]
fn drinking_honey_uses_the_drink_parameters_and_no_particles() {
    let (mut srv, mut c, mut o) = boot();
    // Honey has `has_consume_particles: 0b` and animation "drink".
    srv.give(N, "honey_bottle", 1);
    c.until(&mut srv, "honey in the mirror", 300, |c| c.inv_count("honey_bottle") == 1);
    c.hold(&mut srv, "honey_bottle");
    o.clear_journal();
    c.consume(&mut srv);
    o.sync(&mut srv, 6);

    let sounds: Vec<wp::Sound> = o.all::<wp::Sound>();
    let drink: Vec<&wp::Sound> = sounds
        .iter()
        .filter(|s| sound_name(s) == "minecraft:item.honey_bottle.drink")
        .collect();
    assert!(!drink.is_empty(), "the drink sound reaches the observer: {:?}", sounds.iter().map(sound_name).collect::<Vec<_>>());
    // Drink: 0.5 volume and `randomBetween(0.9, 1.0)` pitch on the use ticks.
    let tick = drink.iter().find(|s| s.source == 7).expect("use-tick drink sound");
    assert!((tick.volume - 0.5).abs() < 1e-4, "drink volume 0.5, got {}", tick.volume);
    assert!(
        (0.9..1.0 + 1e-4).contains(&tick.pitch),
        "drink pitch randomBetween(0.9, 1.0), got {}",
        tick.pitch
    );
    // `has_consume_particles: 0b` — no item particles at all.
    let particles: Vec<wp::LevelParticles> = o.all::<wp::LevelParticles>();
    let item_particles: Vec<_> = particles
        .iter()
        .filter(|p| p.particle.particle_type
            == mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:item").unwrap())
        .collect();
    assert!(
        item_particles.is_empty(),
        "honey sets has_consume_particles false: {item_particles:?}"
    );
}

#[test]
fn a_shoulder_parrot_makes_its_ambient_sound_eventually() {
    let (mut srv, mut c, mut o) = boot();
    // Land a parrot on the shoulder without waiting for the goal: drive the
    // player-side API through a summons at the player's feet, which the
    // 100-tick ride cooldown gates; instead, run long enough for the goal.
    let owner = {
        let u = srv.player(N).identity.uuid.as_u128();
        format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
    };
    srv.cmd(&format!(
        "summon minecraft:parrot 0.6 201.0 0.5 {{Tame:1b,Variant:0,Owner:{owner}}}"
    ));
    // The landing is gated by `canSitOnShoulder` (rideCooldownCounter > 100)
    // and then by the parrot's own wander. On the dedicated oracle vanilla's
    // six-run spread for this setup was 274, 535, 671, 813, 857 ticks plus one
    // run still roaming at 1200, so 3000 leaves the same ~3.5x headroom the
    // parrot_shoulder tests use. The assertion below is about the ambient
    // sound, not the landing latency.
    c.until_server(&mut srv, "the parrot lands", 3000, |s| {
        let p = s.players.players.values().find(|p| p.identity.name == N).unwrap();
        p.shoulder_entity_left.is_some() || p.shoulder_entity_right.is_some()
    });
    // The observer's socket still holds the parrot's walking steps from before the landing (it was not synced during the
    // wait). Drain them so the sounds below are only the shoulder parrot's own.
    o.sync(&mut srv, 2);
    o.clear_journal();

    // `playShoulderEntityAmbientSound`: 1 in 200 per tick, and `getAmbient`
    // plays `entity.parrot.ambient` 999 times in 1000 (otherwise an imitation).
    // 4000 ticks makes a miss overwhelmingly unlikely (1 - 199/200^4000).
    let mut saw = false;
    for _ in 0..40 {
        srv.tick_n(100);
        o.sync(&mut srv, 1);
        if o.all::<wp::Sound>()
            .iter()
            .map(sound_name)
            .any(|n| n == "minecraft:entity.parrot.ambient" || n.starts_with("minecraft:entity.parrot.imitate."))
        {
            saw = true;
            break;
        }
    }
    let heard: Vec<String> = o
        .all::<wp::Sound>()
        .iter()
        .map(sound_name)
        .filter(|n| n.starts_with("minecraft:entity.parrot."))
        .collect();
    assert!(saw, "a shoulder parrot eventually makes a sound; heard {heard:?}");
    assert!(
        heard.iter().any(|n| n == "minecraft:entity.parrot.ambient" || n.starts_with("minecraft:entity.parrot.imitate.")),
        "the ambient roll is parrot.ambient or an imitation: {heard:?}"
    );
}

/// `FoodProperties.onConsume` (`FoodProperties`) plays the consumable's sound and the player's burp with
/// `level.playSound(null, …)`, which reaches every player in range, the eater included. The packet-diff oracle sends
/// both to the eater (`uhc-gapple`, `sound_effect` NEUTRAL and PLAYERS).
#[test]
fn the_eater_hears_the_food_sounds() {
    let (mut srv, mut c, _o) = boot();
    srv.give(N, "golden_apple", 1);
    c.until(&mut srv, "apple in the mirror", 300, |c| c.inv_count("golden_apple") == 1);
    c.hold(&mut srv, "golden_apple");
    c.clear_journal();
    c.consume(&mut srv);
    c.sync(&mut srv, 6);
    let sounds: Vec<wp::Sound> = c.all::<wp::Sound>();
    let heard = |source: i32, name: &str| sounds.iter().any(|s| s.source == source && sound_name(s) == name);
    assert!(
        heard(6, "minecraft:entity.generic.eat"),
        "the eater hears the consumable's sound on NEUTRAL: {:?}",
        sounds.iter().map(|s| (s.source, sound_name(s))).collect::<Vec<_>>()
    );
    assert!(
        heard(7, "minecraft:entity.player.burp"),
        "the eater hears the burp on PLAYERS: {:?}",
        sounds.iter().map(|s| (s.source, sound_name(s))).collect::<Vec<_>>()
    );
}

/// `Consumable.emitParticlesAndSounds` (`Consumable`) calls `LivingEntity.spawnItemParticles`, which calls
/// `Level.addParticle`. That is an empty body on the server (`Level`, not overridden by `ServerLevel`), so
/// no packet carries the eating particles, to the eater or to anyone else; each client draws them itself.
#[test]
fn eating_sends_no_item_particles_to_anyone() {
    let (mut srv, mut c, mut o) = boot();
    srv.give(N, "golden_apple", 1);
    c.until(&mut srv, "apple in the mirror", 300, |c| c.inv_count("golden_apple") == 1);
    c.hold(&mut srv, "golden_apple");
    c.clear_journal();
    o.clear_journal();
    c.consume(&mut srv);
    c.sync(&mut srv, 6);
    o.sync(&mut srv, 6);
    let item = mc_data::registry::protocol_id("minecraft:particle_type", "minecraft:item").expect("the item particle type");
    for (who, particles) in [("the eater", c.all::<wp::LevelParticles>()), ("an observer", o.all::<wp::LevelParticles>())] {
        let n = particles.iter().filter(|p| p.particle.particle_type == item).count();
        assert_eq!(n, 0, "{who} received {n} item particles; vanilla sends none from the eating path");
    }
}
