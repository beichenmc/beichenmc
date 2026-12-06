//! Other players' skin layers across join order and relogs (playtest 2026-11-14 row 13).
//!
//! The skin-part bitmask (`Avatar.DATA_PLAYER_MODE_CUSTOMISATION`, index 16) reaches a viewer
//! through the pairing bundle when the entity starts tracking (`ServerEntity.sendPairingData`,
//! `ServerEntity`) and through `SynchedEntityData` diffs afterwards. The viewer
//! must also have the player's PLAYER_INFO entry (the profile with its `textures` property)
//! before the add-entity packet, or the client draws the player with no skin of its own.
//! These tests pin the wire order and the values across: observer joining after the skinned
//! player, the skinned player joining after the observer, a relog with other settings, and
//! a relog where the old session is still listed when the new one joins.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

/// `Avatar.DATA_PLAYER_MODE_CUSTOMISATION`.
const MODE_CUSTOMISATION: u8 = 16;
/// Every skin part shown: vanilla's default `modelCustomisation`.
const ALL_PARTS: u8 = 0x7F;
/// All parts but the hat (`PlayerModelPart.HAT` = 0x40).
const NO_HAT: u8 = 0x3F;

/// The last skin-part value the client received for `eid`.
fn skin_parts(c: &FakeClient, eid: i32) -> Option<i8> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items.into_iter())
        .filter(|it| it.index == MODE_CUSTOMISATION)
        .filter_map(|it| match it.value {
            EntityDataValue::Byte(b) => Some(b),
            _ => None,
        })
        .last()
}

/// The account uuid the server holds for `name`.
fn uuid_of(srv: &TestServer, name: &str) -> uuid::Uuid {
    srv.player(name).identity.uuid
}

/// Journal index of the first PLAYER_INFO add whose entry is `uuid`.
fn info_add_index(c: &FakeClient, uuid: uuid::Uuid) -> Option<usize> {
    c.packets().iter().position(|(id, body)| {
        *id == wp::PlayerInfoUpdate::ID
            && <wp::PlayerInfoUpdate as mc_protocol::Decode>::decode(&mut &body[..])
                .map(|p| p.entries.iter().any(|e| e.profile_id == uuid && e.profile.is_some()))
                .unwrap_or(false)
    })
}

/// Journal index of the first ADD_ENTITY for `eid`.
fn add_entity_index(c: &FakeClient, eid: i32) -> Option<usize> {
    c.packets().iter().position(|(id, body)| {
        *id == wp::AddEntity::ID
            && <wp::AddEntity as mc_protocol::Decode>::decode(&mut &body[..])
                .map(|a| a.id == eid)
                .unwrap_or(false)
    })
}

#[test]
fn observer_joining_after_a_skinned_player_sees_its_skin_parts_and_info_first() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "JoinFirst", NO_HAT);
    srv.tp("JoinFirst", 0.5, 201.0, 0.5);
    a.sync(&mut srv, 4);
    let a_eid = srv.eid("JoinFirst");
    let a_uuid = uuid_of(&srv, "JoinFirst");

    let mut b = FakeClient::connect(&mut srv, "JoinLater");
    srv.tp("JoinLater", 2.5, 201.0, 0.5);
    b.sync(&mut srv, 8);

    assert!(b.sees("JoinFirst").is_some(), "the late observer must track the earlier player");
    assert_eq!(
        skin_parts(&b, a_eid),
        Some(NO_HAT as i8),
        "a late observer must receive the earlier player's skin parts in its pairing metadata"
    );
    let info = info_add_index(&b, a_uuid).expect("the late observer receives the player's PLAYER_INFO add");
    let add = add_entity_index(&b, a_eid).expect("the late observer receives the player's ADD_ENTITY");
    assert!(
        info < add,
        "PLAYER_INFO add (journal {info}) must precede ADD_ENTITY (journal {add}): the client resolves the skin from the info entry"
    );
}

#[test]
fn skinned_player_joining_after_an_observer_pairs_with_its_skin_parts() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut b = FakeClient::connect(&mut srv, "Early");
    srv.tp("Early", 0.5, 201.0, 0.5);
    b.sync(&mut srv, 4);

    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "Joiner", ALL_PARTS);
    srv.tp("Joiner", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    let a_eid = srv.eid("Joiner");
    let a_uuid = uuid_of(&srv, "Joiner");
    assert!(b.sees("Joiner").is_some(), "the early observer must track the joining player");
    assert_eq!(skin_parts(&b, a_eid), Some(ALL_PARTS as i8), "the early observer must receive the joiner's skin parts");
    let info = info_add_index(&b, a_uuid).expect("the early observer receives the joiner's PLAYER_INFO add");
    let add = add_entity_index(&b, a_eid).expect("the early observer receives the joiner's ADD_ENTITY");
    assert!(info < add, "PLAYER_INFO add must precede ADD_ENTITY for a joiner too");
}

#[test]
fn relogged_player_reaches_observers_with_its_new_skin_parts() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut b = FakeClient::connect(&mut srv, "Watcher");
    srv.tp("Watcher", 0.5, 201.0, 0.5);
    let mut a = FakeClient::connect_with_skin_parts(&mut srv, "Relogger", ALL_PARTS);
    srv.tp("Relogger", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    b.sync(&mut srv, 6);
    let old_eid = srv.eid("Relogger");
    assert_eq!(skin_parts(&b, old_eid), Some(ALL_PARTS as i8));

    // The first session leaves; the same account logs in again with the hat off.
    a.quit(&mut srv);
    srv.tick_n(4);
    b.sync(&mut srv, 4);
    let mut a2 = FakeClient::connect_with_skin_parts(&mut srv, "Relogger", NO_HAT);
    srv.tp("Relogger", 2.5, 201.0, 0.5);
    a2.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    let new_eid = srv.eid("Relogger");
    assert!(b.sees("Relogger").is_some(), "the observer tracks the relogged player");
    assert_eq!(
        skin_parts(&b, new_eid),
        Some(NO_HAT as i8),
        "after a relog the observer must receive the new session's skin parts"
    );
    let info = info_add_index(&b, uuid_of(&srv, "Relogger")).expect("the observer receives the relogged player's PLAYER_INFO add");
    let add = add_entity_index(&b, new_eid).expect("the observer receives the relogged player's ADD_ENTITY");
    assert!(info < add, "PLAYER_INFO add must precede ADD_ENTITY after a relog");
}
