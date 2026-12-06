//! Throw sounds. Snowball, wind charge, experience bottle, splash and lingering potion each play one positional
//! `level.playSound(null, player.getX()…)` on use (`SnowballItem`, `WindChargeItem`,
//! `ExperienceBottleItem`, `SplashPotionItem`, `LingeringPotionItem`): volume 0.5, pitch
//! `0.4 / (random * 0.4 + 0.8)`, so in (1/3, 1/2], and the source the item names. The trident throw is entity-sourced
//! (`TridentItem`, `level.playSound(null, trident, …, SoundSource.PLAYERS, 1.0F, 1.0F)`): it arrives as
//! `entity_sound_effect` (`ClientboundSoundEntityPacket`) keyed by the spawned trident, not as a positional sound.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::{Decode, VarInt};

const N: &str = "ThrowSnd";
/// `SoundSource` ordinals (`SoundSource`): NEUTRAL 6, PLAYERS 7.
const NEUTRAL: i32 = 6;
const PLAYERS: i32 = 7;

fn boot(item: &str) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, item, 4);
    c.hold(&mut srv, item);
    c.sync(&mut srv, 6);
    c.clear_journal();
    (srv, c)
}

fn assert_throw(item: &str, sound: &str, source: i32) {
    let (mut srv, mut c) = boot(item);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    let got: Vec<wp::Sound> = c.all::<wp::Sound>();
    assert_eq!(got.len(), 1, "one positional throw sound: {got:?}");
    let s = &got[0];
    assert_eq!(s.sound, SoundEvent::named(sound), "sound id");
    assert_eq!(s.source, source, "SoundSource ordinal");
    assert!((s.volume - 0.5).abs() < 1e-6, "throw volume is 0.5, got {}", s.volume);
    assert!(
        s.pitch > 1.0 / 3.0 - 1e-4 && s.pitch <= 0.5 + 1e-4,
        "throw pitch 0.4/(rand*0.4+0.8) lies in (1/3, 1/2], got {}",
        s.pitch
    );
}

#[test]
fn a_snowball_throw_plays_the_neutral_snowball_sound_at_half_volume() {
    assert_throw("snowball", "minecraft:entity.snowball.throw", NEUTRAL);
}

#[test]
fn a_wind_charge_throw_plays_the_neutral_wind_charge_sound_at_half_volume() {
    assert_throw("wind_charge", "minecraft:entity.wind_charge.throw", NEUTRAL);
}

#[test]
fn an_experience_bottle_throw_plays_the_neutral_bottle_sound_at_half_volume() {
    assert_throw("experience_bottle", "minecraft:entity.experience_bottle.throw", NEUTRAL);
}

#[test]
fn a_splash_potion_throw_plays_the_players_sound_at_half_volume() {
    assert_throw("splash_potion", "minecraft:entity.splash_potion.throw", PLAYERS);
}

#[test]
fn a_lingering_potion_throw_plays_the_neutral_sound_at_half_volume() {
    assert_throw("lingering_potion", "minecraft:entity.lingering_potion.throw", NEUTRAL);
}

/// `TridentItem.releaseUsing` (`TridentItem`) throws after a charge of 10+ ticks; the throw sound is
/// `level.playSound(null, trident, …)` (`TridentItem`), an entity source, so the client gets
/// `ClientboundSoundEntityPacket` with the thrown trident's id and no positional sound.
#[test]
fn a_trident_throw_is_entity_sourced_and_not_positional() {
    let (mut srv, mut c) = boot("trident");
    let player = srv.eid(N);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    c.release_use(&mut srv);
    c.sync(&mut srv, 2);
    let trident = SoundEvent::named("minecraft:item.trident.throw");
    assert!(
        !c.all::<wp::Sound>().iter().any(|s| s.sound == trident),
        "the trident throw must not be a positional sound"
    );
    // `ClientboundSoundEntityPacket` has no testkit journal decoder, so its body is read here: holder sound, VarInt
    // source, VarInt entity id, volume, pitch, seed.
    let bodies: Vec<_> = c
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == wp::SoundEntity::ID)
        .map(|(_, body)| body)
        .collect();
    let throw = bodies
        .iter()
        .map(|body| {
            let mut input = &body[..];
            let sound = SoundEvent::decode(&mut input).expect("sound");
            let source = VarInt::decode(&mut input).expect("source").0;
            let entity_id = VarInt::decode(&mut input).expect("entity").0;
            let volume = f32::decode(&mut input).expect("volume");
            let pitch = f32::decode(&mut input).expect("pitch");
            (sound, source, entity_id, volume, pitch)
        })
        .find(|(sound, ..)| *sound == trident)
        .unwrap_or_else(|| panic!("entity_sound_effect for the trident throw, {} sent", bodies.len()));
    let (_, source, entity_id, volume, pitch) = throw;
    assert_eq!(source, PLAYERS, "PLAYERS source (TridentItem)");
    assert_ne!(entity_id, player, "keyed by the spawned trident, not the thrower");
    assert!((volume - 1.0).abs() < 1e-6 && (pitch - 1.0).abs() < 1e-6, "volume 1, pitch 1");
}

/// An entity-sourced sound (`entity_sound_effect`) is not heard by a viewer that hides its source (`hide-entity`, as a
/// vanished player is hidden from viewers without `sv.see`): a hidden player's eating, hurt or other entity sounds would
/// otherwise reveal it. The viewer that does not hide it hears the same sound. Before the fix both viewers heard it.
#[test]
fn an_entity_sound_does_not_reach_a_viewer_that_hides_its_source() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut ana = FakeClient::connect(&mut srv, "SndAna");
    let mut bob = FakeClient::connect(&mut srv, "SndBob");
    let mut cara = FakeClient::connect(&mut srv, "SndCara");
    srv.tp("SndAna", 0.5, 201.0, 0.5);
    srv.tp("SndBob", 1.5, 201.0, 0.5);
    srv.tp("SndCara", 2.5, 201.0, 0.5);
    ana.sync(&mut srv, 4);
    bob.sync(&mut srv, 4);
    cara.sync(&mut srv, 4);
    let (ana_eid, bob_eid) = (srv.eid("SndAna"), srv.eid("SndBob"));
    srv.server.players.players.get_mut(&bob_eid).expect("bob").hidden_entities.insert(ana_eid);

    bob.clear_journal();
    cara.clear_journal();
    beichen_server::gameplay::entities::broadcast_entity_sound(
        &srv.server,
        ana_eid,
        "minecraft:entity.player.burp",
        beichen_server::gameplay::entities::SoundSource::Players,
        1.0,
        1.0,
    );
    bob.sync(&mut srv, 2);
    cara.sync(&mut srv, 2);
    assert!(bob.all::<wp::SoundEntity>().is_empty(), "Bob hides Ana and still heard her sound");
    assert_eq!(cara.all::<wp::SoundEntity>().len(), 1, "a viewer that does not hide Ana hears her sound");
}

/// A positional sound and a level event a player's own action queues (`Server::with_acting`: the way a door, a note
/// block or a pressure plate that player steps on is processed) reach the actor and a viewer that does not hide it, but
/// not a viewer that hides the actor (a vanished player). Before the fix the queued sound and event carried no actor,
/// so the hiding viewer heard and saw them.
#[test]
fn a_block_sound_a_hidden_player_causes_does_not_reach_a_viewer_that_hides_it() {
    use beichen_world::LevelAccess as _;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut ana = FakeClient::connect(&mut srv, "SndAna");
    let mut bob = FakeClient::connect(&mut srv, "SndBob");
    let mut cara = FakeClient::connect(&mut srv, "SndCara");
    srv.tp("SndAna", 0.5, 201.0, 0.5);
    srv.tp("SndBob", 1.5, 201.0, 0.5);
    srv.tp("SndCara", 2.5, 201.0, 0.5);
    ana.sync(&mut srv, 4);
    bob.sync(&mut srv, 4);
    cara.sync(&mut srv, 4);
    let (ana_eid, bob_eid) = (srv.eid("SndAna"), srv.eid("SndBob"));
    srv.server.players.players.get_mut(&bob_eid).expect("bob").hidden_entities.insert(ana_eid);
    let level = srv.server.players.players.get(&ana_eid).expect("ana").level;
    let pos = mc_data::math::BlockPos::new(1, 201, 1);

    ana.clear_journal();
    bob.clear_journal();
    cara.clear_journal();
    srv.server.with_acting(ana_eid, |s| {
        let mut ctx = s.level_ctx(level);
        ctx.broadcast_level_event_at(1008, pos, 0);
        ctx.broadcast_sound_at(pos, "minecraft:block.note_block.harp", 3.0, 1.0);
    });
    ana.sync(&mut srv, 2);
    bob.sync(&mut srv, 2);
    cara.sync(&mut srv, 2);
    assert!(bob.all::<wp::LevelEvent>().is_empty(), "Bob hides Ana and still saw her action's level event");
    assert!(bob.all::<wp::Sound>().is_empty(), "Bob hides Ana and still heard her action's sound");
    assert_eq!(cara.all::<wp::LevelEvent>().len(), 1, "a viewer that does not hide Ana sees the level event");
    assert_eq!(cara.all::<wp::Sound>().len(), 1, "a viewer that does not hide Ana hears the sound");
    assert_eq!(ana.all::<wp::LevelEvent>().len(), 1, "the actor is not excluded from its own level event");
    assert_eq!(ana.all::<wp::Sound>().len(), 1, "the actor is not excluded from its own sound");
}
