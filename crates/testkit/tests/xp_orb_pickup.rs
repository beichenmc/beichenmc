//! `ExperienceOrb.playerTouch` (`ExperienceOrb`) sends NO sound packet in 26.3: the pickup
//! sound is the CLIENT's (`ClientPacketListener.handleTakeItemEntity` plays `EXPERIENCE_ORB_PICKUP`),
//! which is the only reason the orb overrides `getSoundSource()` to `AMBIENT`
//! (`ExperienceOrb`). The 26.3 oracle sends no `sound` packet on a pickup — the
//! `soundsrc` packet_diff scenario compares it against vanilla — so the port must send none either,
//! and must not draw the orb's `Entity.random` for a cosmetic pitch vanilla never rolls.
//!
//! The previous version of this test pinned the opposite: a `Sound` with volume 0.1 and a rolled
//! pitch. That encoded the port's own reading (and the wrong source, `WEATHER`); both went away with
//! the 2026-11-16 sound-source sweep.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "OrbPickup";
const PICKUP: &str = "minecraft:entity.experience_orb.pickup";

#[test]
fn the_orb_pickup_takes_the_orb_and_sends_no_sound_packet() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let xp_before = srv.player(N).xp_total;
    c.clear_journal();
    for _ in 0..12 {
        // One value-1 orb on the player's tile; `takeXpDelay` (2 ticks) paces the pickups.
        let level = srv.server.player_level(srv.eid(N));
        let pos = srv.player(N).pos;
        beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 1);
        srv.tick_n(3);
    }
    srv.tick_n(4);
    c.sync(&mut srv, 4);

    // The pickups actually happened (the XP landed), so an absent sound packet is the contract,
    // not a pickup that never ran. `take_item_entity` is not the witness here: it goes to the
    // orb's TRACKERS (`LivingEntity.take`, `LivingEntity`) and an orb spawned
    // in-process is tracked for only a tick or two, while vanilla's client plays the sound from
    // the packet it did receive — the sound is what this test is about.
    let xp_after = srv.player(N).xp_total;
    assert!(
        xp_after >= xp_before + 6,
        "the orbs were picked up (xp {xp_before} -> {xp_after})"
    );

    let sounds: Vec<wp::Sound> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named(PICKUP))
        .collect();
    assert!(
        sounds.is_empty(),
        "vanilla sends no server-side orb pickup sound (the client plays it); got {} packet(s)",
        sounds.len()
    );
}

/// `ExperienceOrb.playerTouch` (`ExperienceOrb`) calls `player.take(this, 1)`, which sends
/// `take_item_entity` to the orb's trackers (`LivingEntity.take`, `LivingEntity`). The picker tracks the
/// orb it was sent the spawn of, so it receives the take: a pickup without that packet is a client-visible gap (the
/// oracle's `uhc-xp-pickup` row records `collect` for every orb). The orb is spawned two blocks out, so the client has
/// it tracked before the pickup.
#[test]
fn an_xp_orb_pickup_sends_take_item_entity_to_the_picker() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let level = srv.server.player_level(srv.eid(N));
    let orb = beichen_server::gameplay::entities::spawn_experience_orb(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(2.5, 201.0, 0.5),
        1,
    );
    c.clear_journal();
    let xp_before = srv.player(N).xp_total;
    for _ in 0..80 {
        srv.tick_n(1);
        if srv.player(N).xp_total > xp_before {
            break;
        }
    }
    c.sync(&mut srv, 4);
    assert!(srv.player(N).xp_total > xp_before, "the orb was picked up");

    let spawned = c.all::<wp::AddEntity>().iter().any(|a| a.id == orb);
    assert!(spawned, "the client tracked the orb (its spawn was sent)");
    let takes: Vec<wp::TakeItemEntity> = c
        .all::<wp::TakeItemEntity>()
        .into_iter()
        .filter(|t| t.item_id == orb)
        .collect();
    assert_eq!(takes.len(), 1, "one take_item_entity for the orb pickup");
    assert_eq!(takes[0].player_id, srv.eid(N), "the picker is the collector");
    assert_eq!(takes[0].amount, 1, "an orb take is one unit (player.take(this, 1))");
}
