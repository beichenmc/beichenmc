//! What a plain hurt puts on the wire. Three details the playtest's
//! `packet_diff` rows caught, all vanilla-corrected here:
//!
//! * Entity event 2 (`KINETIC_HIT`) is broadcast ONLY by
//!   `KineticWeapon.stabAttack` for spear hits (`KineticWeapon`).
//!   A plain hurt sets `hurtMarked` (`Entity`), which becomes a
//!   `set_entity_motion` at the next `ServerEntity.sendChanges`
//!   (`ServerEntity`) — never an entity event.
//! * The hurt sound goes to `level().playSound(this, …)`
//!   (`Player`): every OTHER player hears it, and the source is
//!   `SoundSource.PLAYERS` = 7 (`Player`), not WEATHER.
//! * `Entity.lavaHurt` (`Entity`) plays `GENERIC_BURN` at volume
//!   0.4 only when the hurt actually landed.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "HurtBot";
const OBS: &str = "HurtObs";

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    let mut obs = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 0.5, 201.0, 4.5);
    c.sync(&mut srv, 6);
    obs.sync(&mut srv, 4);
    (srv, c, obs)
}

/// A plain `/damage` must not broadcast entity event 2 (that is the spear's
/// `KINETIC_HIT`, `KineticWeapon`).
#[test]
fn a_plain_hurt_sends_no_entity_event() {
    let (mut srv, mut _c, mut obs) = boot();
    let eid = srv.eid(N);
    obs.clear_journal();
    srv.cmd(&format!("damage {N} 2 minecraft:generic"));
    obs.sync(&mut srv, 6);
    let events: Vec<i8> = obs
        .all::<wp::EntityEvent>()
        .into_iter()
        .filter(|e| e.entity_id == eid)
        .map(|e| e.event_id as i8)
        .collect();
    assert!(
        !events.contains(&2),
        "a plain hurt must not broadcast KINETIC_HIT (2); got {events:?}"
    );
}

/// The hurt sound reaches the OTHER player with `SoundSource.PLAYERS` (7) and
/// does not reach the hurt player's own connection (`playSound(this, …)`).
#[test]
fn the_hurt_sound_goes_to_observers_on_the_player_channel() {
    let (mut srv, mut c, mut obs) = boot();
    obs.clear_journal();
    c.clear_journal();
    srv.cmd(&format!("damage {N} 2 minecraft:generic"));
    obs.sync(&mut srv, 6);
    c.sync(&mut srv, 6);

    let heard: Vec<wp::Sound> = obs
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.player.hurt"))
        .collect();
    assert_eq!(heard.len(), 1, "the observer hears exactly one player.hurt");
    assert_eq!(
        heard[0].source, 7,
        "Player.getSoundSource() is PLAYERS (7), not WEATHER (3) \
         (Player)"
    );
    let own: Vec<wp::Sound> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.player.hurt"))
        .collect();
    assert!(
        own.is_empty(),
        "the hurt player's own client plays it locally (`playSound(this, …)`)"
    );
}

/// Standing in lava plays `GENERIC_BURN` on the player channel, volume
/// 0.4, but only while the damage lands (`Entity`).
#[test]
fn lava_plays_the_burn_sound_on_the_player_channel() {
    let (mut srv, mut _c, mut obs) = boot();
    // The lava fills the FEET cell: `Entity.isInLava` walks the entity's box
    // against the fluid, and the scenario's own `into-lava` step teleports to
    // y = 200.5 for exactly that reason (the box is 0.6 x 1.8 from the feet).
    srv.cmd("fill -1 199 -1 1 200 1 minecraft:lava");
    srv.cmd("fill -1 201 -1 1 201 1 minecraft:air");
    srv.tp(N, 0.5, 200.2, 0.5);
    srv.tick_n(2);
    obs.clear_journal();
    srv.tick_n(30);
    obs.sync(&mut srv, 6);
    let burns: Vec<wp::Sound> = obs
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:entity.generic.burn"))
        .collect();
    assert!(
        !burns.is_empty(),
        "lava plays entity.generic.burn when the 4.0 damage lands"
    );
    assert!(
        burns.iter().all(|b| b.source == 7),
        "the burn is on the PLAYERS channel (`getSoundSource`)"
    );
    assert!(
        burns.iter().all(|b| (b.volume - 0.4).abs() < 1e-6),
        "volume 0.4 (Entity)"
    );
}
