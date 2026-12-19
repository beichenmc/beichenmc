//! Attribute sync: ONE source for every attribute list a client is given.
//!
//! Vanilla keeps one `AttributeMap` per entity and derives both lists from it:
//! the pairing list (`ServerEntity.sendPairingData` → `getSyncableAttributes`,
//! `ServerEntity` + `AttributeMap`) and the per-tick dirty
//! pack (`ServerEntity.sendDirtyEntityData` → `getAttributesToSync` + `clear()`,
//! `ServerEntity`). Which instances the map holds is vanilla's own
//! bookkeeping: `getInstance` creates one on first touch (`AttributeMap`).
//!
//! Measured on the 26.3 oracle (dedicated oracle, 2026-11-16; a probe client with
//! `BEICHEN_BOT_PROTOCOL=26.3`):
//!
//! - a joining player receives its own `update_attributes` with bases
//!   `0.1`, `3.0`, `4.5` — `movement_speed`, `entity_interaction_range`,
//!   `block_interaction_range`, the instances the player tick materializes
//!   (`ServerPlayer.updatePlayerAttributes`, `ServerPlayer`;
//!   `Player.onUpdateAbilities`, `Player`);
//! - `/attribute <p> minecraft:max_health base set 30` ships ONE `update_attributes`
//!   with `max_health` 30 (the write materializes it);
//! - death ships none; the respawn ships, one tick after the respawn packet, the whole
//!   materialized set (`0.1`, `3`, `4.5`, `30`) — `PlayerList.respawn` →
//!   `restoreFrom` → `AttributeMap.assignBaseValues` (`ServerPlayer`,
//!   `AttributeMap`) marks every instance the old map held dirty, and the
//!   next `sendDirtyEntityData` drains it.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

const SUBJECT: &str = "AttrSub";
const VIEWER: &str = "AttrView";

/// The subject alone on the platform, with its join traffic drained.
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut subject = FakeClient::connect(&mut srv, SUBJECT);
    srv.tp(SUBJECT, 0.5, 201.0, 0.5);
    subject.sync(&mut srv, 4);
    (srv, subject)
}

fn attr_id(name: &str) -> i32 {
    mc_data::registry::protocol_id("minecraft:attribute", &format!("minecraft:{name}"))
        .unwrap_or_else(|| panic!("attribute {name} registered"))
}

/// Attribute protocol ids of the LAST `update_attributes` the client saw for `eid`.
fn last_attr_ids(c: &FakeClient, eid: i32) -> Option<Vec<i32>> {
    c.all::<wp::UpdateAttributes>()
        .into_iter()
        .filter(|p| p.entity_id == eid)
        .last()
        .map(|p| p.attributes.iter().map(|a| a.attribute).collect())
}

/// Gear the subject through the two write paths that materialize an attribute without
/// gameplay: `/attribute … base set` (a `setBaseValue` on `getInstance`) and
/// `/attribute … modifier add` (`addPermanentModifier`).
fn gear(srv: &mut TestServer) {
    srv.cmd(&format!("attribute {SUBJECT} minecraft:max_health base set 30"));
    srv.cmd(&format!(
        "attribute {SUBJECT} minecraft:armor modifier add minecraft:probe_armor 5 add_value"
    ));
}

/// `ServerEntity.sendPairingData` reports the attributes the map HOLDS
/// (`getSyncableAttributes`), so a viewer that starts tracking a geared player must
/// learn every attribute that player materialized — not only the three the tick path
/// creates. A fixed three-name pairing list shipped the wrong set here.
#[test]
fn pairing_reports_the_materialized_attribute_set() {
    let (mut srv, mut subject) = boot();
    gear(&mut srv);
    subject.sync(&mut srv, 4);
    let subject_eid = srv.eid(SUBJECT);

    // The bookkeeping the pairing list is built from: the command- and tick-touched
    // instances are held, an untouched one is not.
    let map = &srv.player(SUBJECT).attributes;
    for name in ["max_health", "armor", "movement_speed"] {
        assert!(
            map.get(name).is_some_and(|i| i.is_materialized()),
            "{name} must be materialized after the tick path / the command"
        );
    }
    assert!(
        !map.get("scale").is_some_and(|i| i.is_materialized()),
        "scale was never read through getAttribute, so the map must not hold it"
    );

    // A viewer that joins now pairs with the subject: its attribute branch is the
    // whole list the subject's map holds, syncable only.
    let mut viewer = FakeClient::connect(&mut srv, VIEWER);
    srv.tp(VIEWER, 2.5, 201.0, 0.5);
    viewer.sync(&mut srv, 8);
    assert!(viewer.sees(SUBJECT).is_some(), "viewer must track the subject");

    let mut got = last_attr_ids(&viewer, subject_eid).expect("pairing must carry an attribute pack");
    got.sort_unstable();
    let mut want = vec![
        attr_id("block_interaction_range"),
        attr_id("entity_interaction_range"),
        attr_id("movement_speed"),
        attr_id("max_health"),
        attr_id("armor"),
    ];
    want.sort_unstable();
    assert_eq!(got, want, "pairing carries the materialized syncable set");
}

/// A respawn ships its attribute pack from the NEXT dirty sync, not from the respawn
/// handler, and the pack is the whole materialized set with bases kept and transient
/// modifiers gone (`assignBaseValues`, `AttributeMap`). Death itself ships
/// no attribute packet (`LivingEntity.die` does not touch the map).
#[test]
fn respawn_ships_the_materialized_set_after_the_respawn_packet() {
    let (mut srv, mut subject) = boot();
    let eid = srv.eid(SUBJECT);
    gear(&mut srv);
    subject.sync(&mut srv, 6);

    // Death: nothing. (`LivingEntity.die` removes no effects and writes no attribute.)
    subject.clear_journal();
    srv.cmd(&format!("kill {SUBJECT}"));
    subject.sync(&mut srv, 8);
    assert!(
        subject.all::<wp::UpdateAttributes>().iter().all(|p| p.entity_id != eid),
        "the death must not ship an attribute pack"
    );

    // Respawn: ONE pack, after the `respawn` packet, carrying the materialized set.
    subject.clear_journal();
    subject.respawn(&mut srv);
    // The packets cross the socket on their own clock: the barrier waits until the journal holds every packet sent.
    subject.sync_settled(&mut srv, 6);
    let journal = subject.packets();
    let respawn_at = journal
        .iter()
        .position(|(id, _)| *id == wp::Respawn::ID)
        .expect("respawn packet");
    let attrs_at = journal
        .iter()
        .position(|(id, body)| {
            *id == wp::UpdateAttributes::ID
                && wp::UpdateAttributes::decode(&mut &body[..]).is_ok_and(|p| p.entity_id == eid)
        })
        .expect("the respawn must ship the attribute pack");
    assert!(
        attrs_at > respawn_at,
        "the pack belongs to the dirty sync after the respawn packet, not to the respawn handler"
    );

    // The subject's own pack: another entity's pack may follow it in the same window.
    let pack = subject
        .all::<wp::UpdateAttributes>()
        .into_iter()
        .rev()
        .find(|p| p.entity_id == eid)
        .expect("the pack is the subject's own");
    let mut got: Vec<i32> = pack.attributes.iter().map(|a| a.attribute).collect();
    got.sort_unstable();
    let mut want = vec![
        attr_id("block_interaction_range"),
        attr_id("entity_interaction_range"),
        attr_id("movement_speed"),
        attr_id("max_health"),
        attr_id("armor"),
    ];
    want.sort_unstable();
    assert_eq!(got, want, "the respawn pack is the whole materialized set");
    // Bases survive the respawn (`assignBaseValues`), transient/permanent modifiers do
    // not without `keepAllPlayerData` (`assignPermanentModifiers`).
    let max_health = pack
        .attributes
        .iter()
        .find(|a| a.attribute == attr_id("max_health"))
        .expect("max_health in the pack");
    assert_eq!(max_health.base, 30.0, "the base carries over the respawn");
    let armor = pack
        .attributes
        .iter()
        .find(|a| a.attribute == attr_id("armor"))
        .expect("armor in the pack");
    assert!(armor.modifiers.is_empty(), "the permanent modifier does not survive");
}

/// `AttributeMap.onAttributeModified` fires on the `setDirty` edge, not on a value
/// difference: the FIRST write materializes an instance (`createInstance` →
/// `replaceFrom` → `setDirty`) and therefore ships, even when it writes the value the
/// attribute already reported; a second identical write changes nothing and ships
/// nothing.
#[test]
fn a_no_op_attribute_write_ships_only_while_it_materializes() {
    let (mut srv, mut subject) = boot();
    let eid = srv.eid(SUBJECT);
    let line = format!("attribute {SUBJECT} minecraft:max_health base set 20");

    subject.clear_journal();
    srv.cmd(&line);
    subject.sync(&mut srv, 4);
    let first: Vec<i32> = subject
        .all::<wp::UpdateAttributes>()
        .into_iter()
        .filter(|p| p.entity_id == eid)
        .flat_map(|p| p.attributes.into_iter().map(|a| a.attribute))
        .collect();
    assert_eq!(
        first,
        vec![attr_id("max_health")],
        "the write that materializes max_health ships it once"
    );

    subject.clear_journal();
    srv.cmd(&line);
    subject.sync(&mut srv, 4);
    assert!(
        subject.all::<wp::UpdateAttributes>().iter().all(|p| p.entity_id != eid),
        "an identical write on a materialized instance changes nothing"
    );
}

/// Double Health reconnect regression: when a player with persisted non-default
/// `max_health = 40.0` and `health = 40.0` reconnects (under either `vanilla` or
/// `paper` profiles), the server must materialize `max_health` and send
/// `UpdateAttributes` (carrying `max_health = 40.0`) strictly BEFORE `SetHealth`
/// so the reconnecting client renders 20 hearts immediately, and pairing viewers
/// also receive `max_health = 40.0`.
#[test]
fn reconnect_with_double_health_sends_max_health_before_set_health() {
    for profile in ["vanilla", "paper"] {
        let mut srv = TestServer::with_profile(profile).expect("boot");
        srv.setup_platform();
        let mut subject = FakeClient::connect(&mut srv, SUBJECT);
        srv.tp(SUBJECT, 0.5, 201.0, 0.5);
        subject.sync(&mut srv, 4);

        srv.cmd(&format!("attribute {SUBJECT} minecraft:max_health base set 40"));
        srv.player_mut(SUBJECT).health = 40.0;
        subject.sync(&mut srv, 4);
        assert_eq!(srv.player(SUBJECT).attributes.value_now("max_health"), 40.0);
        assert_eq!(srv.health(SUBJECT), 40.0);

        subject.quit(&mut srv);
        srv.tick_n(2);

        let mut rejoined = FakeClient::connect(&mut srv, SUBJECT);
        rejoined.sync_settled(&mut srv, 6);
        let eid = srv.eid(SUBJECT);
        let max_health_id = attr_id("max_health");

        assert_eq!(
            srv.player(SUBJECT).attributes.value_now("max_health"),
            40.0,
            "{profile}: persisted max_health must restore to 40.0"
        );
        assert_eq!(
            srv.health(SUBJECT),
            40.0,
            "{profile}: persisted health must stay 40.0"
        );

        let journal = rejoined.packets();
        let attrs_at = journal
            .iter()
            .position(|(id, body)| {
                *id == wp::UpdateAttributes::ID
                    && wp::UpdateAttributes::decode(&mut &body[..]).is_ok_and(|p| {
                        p.entity_id == eid
                            && p.attributes
                                .iter()
                                .any(|a| a.attribute == max_health_id && a.base == 40.0)
                    })
            })
            .unwrap_or_else(|| panic!("{profile}: reconnect must send UpdateAttributes(max_health=40.0)"));
        let set_health_at = journal
            .iter()
            .position(|(id, body)| {
                *id == wp::SetHealth::ID
                    && wp::SetHealth::decode(&mut &body[..]).is_ok_and(|p| p.health == 40.0)
            })
            .unwrap_or_else(|| panic!("{profile}: reconnect must send SetHealth(40.0)"));
        assert!(
            attrs_at < set_health_at,
            "{profile}: UpdateAttributes(max_health=40.0) (idx {attrs_at}) must precede SetHealth(40.0) (idx {set_health_at})"
        );

        let mut viewer = FakeClient::connect(&mut srv, VIEWER);
        srv.tp(VIEWER, 2.5, 201.0, 0.5);
        viewer.sync(&mut srv, 8);
        let viewer_pack = viewer
            .all::<wp::UpdateAttributes>()
            .into_iter()
            .rev()
            .find(|p| p.entity_id == eid)
            .unwrap_or_else(|| panic!("{profile}: viewer pairing must carry UpdateAttributes"));
        assert!(
            viewer_pack
                .attributes
                .iter()
                .any(|a| a.attribute == max_health_id && a.base == 40.0),
            "{profile}: viewer pairing must include max_health=40.0"
        );
    }
}
