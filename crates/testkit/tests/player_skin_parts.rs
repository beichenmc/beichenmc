//! Other players' outer skin layers (hat, jacket, sleeves, pants, cape) and main hand.
//!
//! Vanilla `Avatar.defineSynchedData` (Avatar) gives every player the
//! `DATA_PLAYER_MAIN_HAND` (15, `HumanoidArm`) and `DATA_PLAYER_MODE_CUSTOMISATION`
//! (16, the skin-part bitmask) entries. `ServerPlayer.updateOptions` sets both from
//! the client's own `ClientInformation`, and the tracker sends a changed value to the
//! viewers and to the player (`ServerEntity.sendChanges`). The server used to send a
//! constant 0 for the bitmask, which hid every overlay layer on other players' models,
//! and it ignored a later options change, so viewers kept the join-time value.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

/// `Avatar.DATA_PLAYER_MAIN_HAND`.
const MAIN_HAND: u8 = 15;
/// `Avatar.DATA_PLAYER_MODE_CUSTOMISATION`.
const MODE_CUSTOMISATION: u8 = 16;
/// Every skin part shown: vanilla's default `modelCustomisation`.
const ALL_PARTS: u8 = 0x7F;
/// All parts but the hat (`PlayerModelPart.HAT` = 0x40).
const NO_HAT: u8 = 0x3F;

/// The last value the client received for `eid`'s entry `index`, across every
/// `set_entity_data` (pairing packs and later diffs both carry it).
fn last_value(c: &FakeClient, eid: i32, index: u8) -> Option<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items.into_iter())
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .last()
}

/// The skin-part bitmask the client holds for `eid`, if it was sent.
fn skin_parts(c: &FakeClient, eid: i32) -> Option<i8> {
    match last_value(c, eid, MODE_CUSTOMISATION)? {
        EntityDataValue::Byte(b) => Some(b),
        _ => None,
    }
}

/// How many `set_entity_data` entries for `eid` carried the skin-part index.
fn skin_part_writes(c: &FakeClient, eid: i32) -> usize {
    c.all::<wp::SetEntityData>()
        .iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items.iter())
        .filter(|it| it.index == MODE_CUSTOMISATION)
        .count()
}

#[test]
fn viewer_sees_a_joining_players_skin_parts_and_later_options_change() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "SkinA");
    // B joins with the vanilla default (every part shown) in its configuration packet.
    let mut b = FakeClient::connect_with_skin_parts(&mut srv, "SkinB", ALL_PARTS);
    srv.tp("SkinA", 0.5, 201.0, 0.5);
    srv.tp("SkinB", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    assert!(a.sees("SkinB").is_some(), "A must track B before the options change");
    let b_eid = srv.eid("SkinB");

    // Pairing metadata: A's view of B carries B's bitmask, not a hard-coded 0.
    assert_eq!(
        skin_parts(&a, b_eid),
        Some(ALL_PARTS as i8),
        "viewer A must receive B's joined skin parts (vanilla 0x7F), not 0"
    );

    // B turns its hat off on the options screen and sets left-handed.
    b.send_client_information(&mut srv, NO_HAT, 0);
    a.sync(&mut srv, 4);
    assert_eq!(
        skin_parts(&a, b_eid),
        Some(NO_HAT as i8),
        "viewer A must receive a SetEntityData with the new skin parts"
    );
    assert!(
        matches!(last_value(&a, b_eid, MAIN_HAND), Some(EntityDataValue::HumanoidArm(0))),
        "viewer A must receive the new main hand (LEFT = 0)"
    );
    // The player itself gets the same diff (`sendToTrackingPlayersAndSelf`).
    assert_eq!(
        skin_parts(&b, b.eid),
        Some(NO_HAT as i8),
        "the player must receive its own changed skin parts"
    );

    // Resending the same settings sends nothing: only a changed value is written.
    let before = skin_part_writes(&a, b_eid);
    b.send_client_information(&mut srv, NO_HAT, 0);
    a.sync(&mut srv, 4);
    assert_eq!(
        skin_part_writes(&a, b_eid),
        before,
        "an unchanged ClientInformation must not resend the skin-part entry"
    );
}

#[test]
fn a_chosen_configuration_value_reaches_viewers_at_join() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "PartsA");
    let mut b = FakeClient::connect_with_skin_parts(&mut srv, "PartsB", NO_HAT);
    srv.tp("PartsA", 0.5, 201.0, 0.5);
    srv.tp("PartsB", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    let b_eid = srv.eid("PartsB");
    assert_eq!(
        skin_parts(&a, b_eid),
        Some(NO_HAT as i8),
        "the configuration-phase skin parts are what viewers see"
    );
}

/// The proxy path can lose the client's settings packet completely: Velocity writes a
/// snapshot of them right after the backend's `LoginAcknowledged`
/// (`LoginSessionHandler`) and swallows the client's own configuration-phase packet
/// (`ClientConfigSessionHandler.handle` → `ConnectedPlayer.setClientSettings`), so on a
/// cold join the backend never sees them. Vanilla then joins with
/// `ClientInformation.createDefault()` — `modelCustomisation = 0`, no outer layer and no
/// cape (`ClientInformation`; measured against the 26.3 oracle behind the same
/// front on 2026-11-16, whose `Avatar` customisation entry was absent for a 63-sender).
/// This port keeps 0x7F on purpose (`ClientInfo::default`: a proxy deployment shows the
/// full skin instead of none); this test pins that choice and the order that produces it.
#[test]
fn a_client_that_never_sends_client_information_joins_with_every_part_shown() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "NoInfoA");
    let mut b = FakeClient::connect_no_client_information(&mut srv, "NoInfoB");
    srv.tp("NoInfoA", 0.5, 201.0, 0.5);
    srv.tp("NoInfoB", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    let b_eid = srv.eid("NoInfoB");
    assert_eq!(
        skin_parts(&a, b_eid),
        Some(ALL_PARTS as i8),
        "a lost ClientInformation falls back to every part shown (NOT vanilla's 0)"
    );
}

/// How many `set_entity_data` entries for `eid` carried `index`.
fn entry_writes(c: &FakeClient, eid: i32, index: u8) -> usize {
    c.all::<wp::SetEntityData>()
        .iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items.iter())
        .filter(|it| it.index == index)
        .count()
}

/// The owner's own copy of its skin parts. Vanilla never pairs a player with itself
/// (`ChunkMap.TrackedEntity.updatePlayer`, `ChunkMap`): the player learns its `Avatar`
/// entries from its own dirty diff (`ServerEntity.sendDirtyEntityData`, `ServerEntity`),
/// and the constructor's `updateOptions` (`ServerPlayer`) dirties them from the join.
#[test]
fn owner_receives_its_configuration_skin_parts_at_join() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "OwnJoin", NO_HAT);
    srv.tp("OwnJoin", 0.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    let a_eid = srv.eid("OwnJoin");
    assert_eq!(
        skin_parts(&a, a_eid),
        Some(NO_HAT as i8),
        "the player must receive its own configuration-phase skin parts, not the client default 0"
    );
}

#[test]
fn owner_receives_a_play_phase_skin_part_and_main_hand_change() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "OwnPlay", ALL_PARTS);
    srv.tp("OwnPlay", 0.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    let a_eid = srv.eid("OwnPlay");
    assert_eq!(skin_parts(&a, a_eid), Some(ALL_PARTS as i8), "the join value reaches the owner first");
    a.send_client_information(&mut srv, NO_HAT, 0);
    a.sync(&mut srv, 4);
    assert_eq!(
        skin_parts(&a, a_eid),
        Some(NO_HAT as i8),
        "the owner must receive its play-phase skin parts"
    );
    assert!(
        matches!(last_value(&a, a_eid, MAIN_HAND), Some(EntityDataValue::HumanoidArm(0))),
        "the owner must receive its play-phase main hand (LEFT = 0)"
    );
}

/// A death respawn is a new `ServerPlayer` (`PlayerList.respawn`, `PlayerList`), whose
/// `updateOptions` dirties the `Avatar` entries again, and the Respawn packet drops the client's
/// entity data (`dataToKeep` is 0 or 1, `PlayerList`). The owner must receive them again.
#[test]
fn owner_receives_its_skin_parts_again_after_a_death_respawn() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "OwnRespawn", ALL_PARTS);
    srv.tp("OwnRespawn", 0.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    let a_eid = srv.eid("OwnRespawn");
    a.send_client_information(&mut srv, NO_HAT, 0);
    a.sync(&mut srv, 4);
    let parts_before = entry_writes(&a, a_eid, MODE_CUSTOMISATION);
    let hand_before = entry_writes(&a, a_eid, MAIN_HAND);

    srv.cmd("kill OwnRespawn");
    a.sync(&mut srv, 2);
    assert!(srv.player("OwnRespawn").dead, "the kill must leave the player dead");
    a.respawn(&mut srv);
    // The respawn frame and the flush it triggers ride the socket, so wait for the owner's
    // re-sent entries instead of a fixed tick count (`FakeClient::barrier` doc: wait on the
    // client view when the condition can depend on later ticks).
    a.until(&mut srv, "owner's skin parts re-sent after respawn", 200, |c| {
        entry_writes(c, a_eid, MODE_CUSTOMISATION) > parts_before
    });
    assert!(!srv.player("OwnRespawn").dead, "the respawn must revive the player");

    assert!(
        entry_writes(&a, a_eid, MODE_CUSTOMISATION) > parts_before,
        "the respawned owner must receive its skin parts again"
    );
    assert_eq!(
        skin_parts(&a, a_eid),
        Some(NO_HAT as i8),
        "after respawn the owner's skin parts are the ones it sent in play"
    );
    assert!(
        entry_writes(&a, a_eid, MAIN_HAND) > hand_before,
        "the respawned owner must receive its main hand again"
    );
    assert!(
        matches!(last_value(&a, a_eid, MAIN_HAND), Some(EntityDataValue::HumanoidArm(0))),
        "after respawn the owner's main hand is LEFT (0)"
    );
}
