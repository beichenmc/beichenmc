//! P10 (deadtint): a viewer sees the vanilla death→respawn packet shape.
//!
//! Root cause (vanilla `PlayerList.respawn`, PlayerList, +
//! `ChunkMap.removeEntity`/`addEntity`, ChunkMap): the viewer's
//! client keeps its entity snapshot until `remove_entities` arrives; on
//! respawn it must get a fresh `add_entity` + full metadata (health 20).
//! Without the remove+re-add the client keeps rendering the corpse in the
//! dying/red state (`deathTime` client-side) — the jittering red corpse and
//! the post-round red tint.
//!
//! This test pins the wire shape: on `/kill` the viewer sees `entity_event 3`
//! + a health-0 `set_entity_data` for the victim; on respawn it sees
//! `remove_entities(victim)`, then a fresh `add_entity(victim)` with health
//! metadata > 0.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

#[test]
fn viewer_sees_death_event_remove_and_fresh_readd_with_health() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, "DeadA");
    let mut b = FakeClient::connect(&mut srv, "DeadB");
    srv.tp("DeadA", 0.5, 201.0, 0.5);
    srv.tp("DeadB", 2.5, 201.0, 0.5);
    a.sync(&mut srv, 8);
    b.sync(&mut srv, 8);
    assert!(a.sees("DeadB").is_some(), "A must track B pre-death");

    // Kill B; the viewer (A) must see the death animation for B's entity.
    srv.cmd("kill DeadB");
    a.sync(&mut srv, 6);
    b.sync(&mut srv, 6);
    let victim_eid = srv.eid("DeadB");
    let death_events: Vec<wp::EntityEvent> = a.all::<wp::EntityEvent>();
    assert!(
        death_events.iter().any(|e| e.entity_id == victim_eid && e.event_id == 3),
        "viewer never saw entity_event 3 for the victim: {death_events:?}"
    );
    // Health-0 metadata reached the viewer (the dying/red overlay source).
    let zero_hp = a.all::<wp::SetEntityData>().into_iter().any(|m| {
        m.id == victim_eid
            && m.items.iter().any(|it| {
                it.index == 9
                    && matches!(
                        it.value,
                        mc_protocol::metadata::EntityDataValue::Float(h) if h <= 0.0
                    )
            })
    });
    assert!(zero_hp, "viewer never saw health-0 metadata for the victim");

    // Respawn (the death-screen click) → remove + fresh re-add.
    b.respawn(&mut srv);
    a.sync(&mut srv, 10);
    b.sync(&mut srv, 4);
    let removes: Vec<wp::RemoveEntities> = a.all::<wp::RemoveEntities>();
    assert!(
        removes.iter().any(|r| r.entity_ids.contains(&victim_eid)),
        "viewer never saw remove_entities for the victim"
    );
    let readds: Vec<wp::AddEntity> = a.all::<wp::AddEntity>();
    assert!(
        readds.iter().any(|e| e.id == victim_eid),
        "viewer never saw a fresh add_entity for the victim"
    );
    // Health metadata after the re-add must be > 0 (no stuck red overlay).
    let hp = a
        .sees("DeadB")
        .and_then(|e| e.health_meta)
        .expect("viewer must track the respawned victim");
    assert!(hp > 0.0, "respawned victim health metadata stuck at {hp}");
}
