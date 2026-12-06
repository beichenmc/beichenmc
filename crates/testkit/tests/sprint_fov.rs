//! Sprint state over the wire: `LivingEntity.setSprinting`
//! (`LivingEntity`) adds/removes `SPEED_MODIFIER_SPRINTING`
//! (`minecraft:sprinting`, +30% `ADD_MULTIPLIED_TOTAL`) on
//! `minecraft:movement_speed`, and `ServerEntity.sendDirtyEntityData`
//!  ships the changed attribute to the player AND its trackers.
//!
//! The client's FOV reads that attribute, so a stop that clears the sprint flag
//! but leaves the modifier behind is exactly playtest row 6 — the FOV stays on
//! after sprinting. These tests drive the real `player_command`
//! START/STOP_SPRINTING packets and assert the `update_attributes` vanilla sends.
//!
//! Also here: `ClientboundRespawnPacket`'s `lastDeathLocation`
//! (`Player`, `ServerPlayer`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SprintBot";
const OBS: &str = "SprintObs";

/// `minecraft:attribute` protocol id of `minecraft:movement_speed`
/// (`registries.json`).
const MOVEMENT_SPEED: i32 = 26;
/// `AttributeModifier.Operation.ADD_MULTIPLIED_TOTAL` (`AttributeModifier`
/// ordinal; wire value 2).
const ADD_MULTIPLIED_TOTAL: i32 = 2;

fn boot() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut subject = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let mut observer = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 0.5, 201.0, 3.5);
    subject.sync(&mut srv, 8);
    observer.sync(&mut srv, 4);
    (srv, subject, observer)
}

/// The `minecraft:sprinting` modifier on a `movement_speed` snapshot, if present.
fn sprint_modifier(snapshot: &wp::AttributeSnapshot) -> Option<&wp::AttributeModifier> {
    snapshot
        .modifiers
        .iter()
        .find(|m| m.id.to_string() == "minecraft:sprinting")
}

/// The latest `movement_speed` snapshot a client received for `entity_id`.
fn movement_speed(client: &FakeClient, entity_id: i32) -> Option<wp::AttributeSnapshot> {
    client
        .all::<wp::UpdateAttributes>()
        .into_iter()
        .filter(|p| p.entity_id == entity_id)
        .flat_map(|p| p.attributes)
        .filter(|a| a.attribute == MOVEMENT_SPEED)
        .next_back()
}

/// START_SPRINTING adds `minecraft:sprinting` to `movement_speed` and BOTH the
/// player and an observer get the `update_attributes` for it
/// (`ServerEntity.sendDirtyEntityData`, `ServerEntity`).
#[test]
fn start_sprinting_sends_the_speed_modifier_to_self_and_trackers() {
    let (mut srv, mut subject, mut observer) = boot();
    let eid = srv.eid(N);

    subject.player_command(&mut srv, 1, 0);
    subject.sync(&mut srv, 4);
    observer.sync(&mut srv, 4);

    let own = movement_speed(&subject, eid)
        .expect("the player is told its own movement_speed (sendToTrackingPlayersAndSelf)");
    let m = sprint_modifier(&own).unwrap_or_else(|| {
        panic!("START_SPRINTING must add minecraft:sprinting, got {:?}", own.modifiers)
    });
    assert_eq!(m.operation, ADD_MULTIPLIED_TOTAL, "ADD_MULTIPLIED_TOTAL");
    assert!(
        (m.amount - 0.3).abs() < 1e-6,
        "SPEED_MODIFIER_SPRINTING amount is 0.30 (+30%), got {}",
        m.amount
    );

    let seen = movement_speed(&observer, eid)
        .expect("an observer is told the sprinting player's movement_speed");
    assert!(
        sprint_modifier(&seen).is_some(),
        "the tracker copy carries minecraft:sprinting too, got {:?}",
        seen.modifiers
    );
}

/// STOP_SPRINTING removes it, again to both. This is the row-6 regression: a
/// cleared flag with the modifier still on would leave the FOV at +30%.
#[test]
fn stop_sprinting_removes_the_speed_modifier_for_self_and_trackers() {
    let (mut srv, mut subject, mut observer) = boot();
    let eid = srv.eid(N);

    subject.player_command(&mut srv, 1, 0);
    subject.sync(&mut srv, 4);
    assert!(
        sprint_modifier(&movement_speed(&subject, eid).expect("sprinting snapshot")).is_some(),
        "precondition: sprinting adds the modifier"
    );

    subject.player_command(&mut srv, 2, 0);
    subject.sync(&mut srv, 4);
    observer.sync(&mut srv, 4);

    let own = movement_speed(&subject, eid).expect("the stop is sent to the player");
    assert!(
        sprint_modifier(&own).is_none(),
        "STOP_SPRINTING must remove minecraft:sprinting, got {:?}",
        own.modifiers
    );
    let seen = movement_speed(&observer, eid).expect("the stop reaches trackers");
    assert!(
        sprint_modifier(&seen).is_none(),
        "the tracker copy loses it too, got {:?}",
        seen.modifiers
    );
}

/// `Player.attack` ends a sprint on a landed hit (`Player` calls
/// `setSprinting(false)`), so the modifier goes with it — not just the flag.
#[test]
fn a_landed_attack_stops_the_sprint_and_drops_the_modifier() {
    let (mut srv, mut subject, _observer) = boot();
    let eid = srv.eid(N);
    // The reply is vanilla's `commands.summon.success` ("Summoned new
    // Zombie", `SummonCommand`): no id, so it comes from the store.
    let zombie = srv.summon_eid("minecraft:zombie", 0.5, 201.0, 2.5, "{}");
    srv.give(N, "diamond_sword", 1);
    subject.hold(&mut srv, "diamond_sword");
    subject.sync(&mut srv, 4);

    subject.player_command(&mut srv, 1, 0);
    subject.sync(&mut srv, 4);
    assert!(
        sprint_modifier(&movement_speed(&subject, eid).expect("sprint snapshot")).is_some(),
        "precondition: sprinting adds the modifier"
    );

    subject.look_at(&mut srv, mc_data::math::Vec3::new(0.5, 202.0, 2.5));
    subject.attack(&mut srv, zombie);
    subject.sync(&mut srv, 4);

    let own = movement_speed(&subject, eid).expect("the attack's stop is sent");
    assert!(
        sprint_modifier(&own).is_none(),
        "an attack drops the sprint modifier (`Player`), got {:?}",
        own.modifiers
    );
    assert!(!srv.player(N).input_sprint, "the sprint input flag is cleared too");
}

/// `ClientboundRespawnPacket`'s `lastDeathLocation` carries the death position
/// (`Player`, `ServerPlayer`) so the client's death screen and
/// recovery compass have somewhere to point.
#[test]
fn the_respawn_packet_carries_the_death_location() {
    let (mut srv, mut subject, _observer) = boot();
    subject.sync(&mut srv, 4);
    srv.tp(N, 4.5, 201.0, 6.5);
    subject.sync(&mut srv, 4);

    // Kill the player outright: `/kill` is `generic_kill`, which bypasses
    // invulnerability.
    srv.cmd(&format!("kill {N}"));
    subject.sync(&mut srv, 4);
    assert!(srv.player(N).dead, "the player died");

    let death = srv
        .player(N)
        .last_death_location
        .clone()
        .expect("Player.setLastDeathLocation ran on death");
    assert_eq!(
        (death.pos.x, death.pos.y, death.pos.z),
        (4, 201, 6),
        "the recorded block position is where the player died"
    );
    assert_eq!(death.dimension.to_string(), "minecraft:overworld");

    // Respawn and read what the client was told (`client_command`
    // PERFORM_RESPAWN, the death-screen click).
    subject.respawn(&mut srv);
    subject.sync(&mut srv, 8);
    let packet = subject.last::<wp::Respawn>().expect("a respawn packet");
    let carried = packet
        .common
        .last_death_location
        .as_ref()
        .expect("the respawn packet carries lastDeathLocation (`Player`)");
    assert_eq!(
        (carried.pos.x, carried.pos.y, carried.pos.z),
        (4, 201, 6),
        "the packet's GlobalPos is the death position"
    );
    assert_eq!(carried.dimension.to_string(), "minecraft:overworld");
}

// ---------------------------------------------------------------------------
// Pairing ships the SYNCABLE attributes the player has MATERIALIZED
// ---------------------------------------------------------------------------
//
// Two different vanilla sets, easy to conflate:
//
// * `AttributeMap.getSyncableAttributes()` (`AttributeMap`) filters
//   `this.attributes.values()` by `isClientSyncable()`. `this.attributes` is a
//   `computeIfAbsent` map, so it holds only the instances something
//   actually asked for — not the whole registry. `ServerEntity.sendPairingData`
//   broadcasts exactly that to a newly paired viewer
//   (`ServerEntity`).
// * `AttributeMap.getAttributesToSync()` (` Java`) holds only instances
//   that went through `onAttributeModified` (` Java`), and
//   `sendDirtyEntityData` CLEARS it after each send
//   (`ServerEntity`). A player DOES receive its own attributes, but
//   only through that dirty set: the first tick materializes the instances and
//   the same tick's `sendChanges` ships them (measured on the 26.3 oracle,
//   2026-11-16: a joining client reads one self `update_attributes` with bases
//   0.1 / 3.0 / 4.5 — `movement_speed`, `entity_interaction_range`,
//   `block_interaction_range`; see `crates/testkit/tests/attribute_sync.rs`).
//
// For a `ServerPlayer` the materialized set is fixed by its tick path:
// `ServerPlayer.tick` → `updatePlayerAttributes` reads `BLOCK_INTERACTION_RANGE`
// and `ENTITY_INTERACTION_RANGE` through `getAttribute` (`ServerPlayer`),
// and `Player.onUpdateAbilities` reads `MOVEMENT_SPEED` the same way
// (`Player`). `getAttributeValue` (what `Player.tick`'s `setSpeed` uses,
// `Player`) does NOT materialize, so it is not a source.
//
// Oracle measurement (26.3 dedicated oracle on 25570, probe run 2026-10-31 —
// every pairing `entity_update_attributes` it sent for a player):
//
//   A:          eid=269 n=3 [movement_speed, entity_interaction_range, block_interaction_range]
//   pair-fresh: eid=268 n=3 [block_interaction_range, entity_interaction_range, movement_speed]
//   pair-after-hurt: eid=268 n=3 [block_interaction_range, entity_interaction_range, movement_speed]
//
// three properties, whatever the player's damage/effect state. Sending the
// whole map (30 entries) made packet_diff `sprint` flap: whenever the re-pair
// landed inside a step window the packet read 30 against the oracle's 3.
//
/// A newly paired observer receives exactly vanilla's three materialized
/// syncable attributes, with vanilla's values.
#[test]
fn pairing_sends_the_materialized_syncable_attributes() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut subject = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    subject.sync(&mut srv, 6);
    let eid = srv.eid(N);

    // The observer joins AFTER the subject is fully in the world, so it pairs
    // with an entity whose join-time sync is long gone.
    let mut observer = FakeClient::connect(&mut srv, OBS);
    srv.tp(OBS, 0.5, 201.0, 3.5);
    observer.sync(&mut srv, 6);

    let seen: Vec<(String, f64)> = observer
        .all::<wp::UpdateAttributes>()
        .into_iter()
        .filter(|p| p.entity_id == eid)
        .flat_map(|p| p.attributes)
        .map(|a| {
            (
                mc_data::registry::entry_name("minecraft:attribute", a.attribute)
                    .unwrap_or("<unknown>")
                    .to_string(),
                a.base,
            )
        })
        .collect();
    let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names.len(),
        3,
        "pairing sends the three attributes a player's tick path materialized \
         (`getSyncableAttributes` over `computeIfAbsent`, AttributeMap), got {seen:?}"
    );
    for (want, value) in [
        ("minecraft:block_interaction_range", 4.5),
        ("minecraft:entity_interaction_range", 3.0),
        ("minecraft:movement_speed", 0.10000000149011612),
    ] {
        let got = seen
            .iter()
            .find(|(n, _)| n == want)
            .unwrap_or_else(|| panic!("pairing must carry {want}, got {seen:?}"));
        assert!(
            (got.1 - value).abs() < 1e-9,
            "{want} must be {value} (Attributes defaults), got {}",
            got.1
        );
    }
}
