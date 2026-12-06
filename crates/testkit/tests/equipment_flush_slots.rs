//! Equipment flush sends only the slots that changed.
//!
//! Vanilla `LivingEntity.collectEquipmentChanges` (LivingEntity) returns
//! only the slots whose stack differs from the last tick's copy, and
//! `handleEquipmentChanges` sends that map to the trackers. A viewer's
//! `SetEquipment` therefore names just the changed ordinals, and the client applies each
//! entry with `setItemSlot`, so the slots it did not receive keep their last value.
//! The viewer mirror in `FakeClient` upserts per slot to match.
use beichen_testkit::{FakeClient, TestServer};

/// Wire ordinals (`EquipmentSlot::to_ordinal`): mainhand 0, head 5.
const MAINHAND: i32 = 0;
const HEAD: i32 = 5;

fn equip_name(equip: &[(i32, mc_protocol::item::Slot)], ord: i32) -> Option<String> {
    equip
        .iter()
        .find(|(o, _)| *o == ord)
        .and_then(|(_, s)| s.0.as_ref())
        .map(|s| s.item.name().to_string())
}

/// Two players in one chunk view; B tracks A. Returns (A, B).
fn pair(srv: &mut TestServer, a_name: &str, b_name: &str) -> (FakeClient, FakeClient) {
    srv.setup_platform();
    let mut a = FakeClient::connect(srv, a_name);
    let mut b = FakeClient::connect(srv, b_name);
    srv.tp(a_name, 0.5, 201.0, 0.5);
    srv.tp(b_name, 2.5, 201.0, 0.5);
    a.sync(srv, 10);
    b.sync(srv, 10);
    let a_eid = srv.eid(a_name);
    b.until(srv, "viewer tracks A", 3000, move |c| c.entities.contains_key(&a_eid));
    (a, b)
}

/// A held-slot change after the head is already equipped: the flush names only the
/// mainhand, and the viewer keeps its head entry.
#[test]
fn changed_mainhand_sends_only_mainhand_and_keeps_head() {
    let mut srv = TestServer::new().expect("boot");
    let (mut a, mut b) = pair(&mut srv, "SlotA", "SlotB");
    let a_eid = srv.eid("SlotA");

    // Setup: the helmet lands in the hotbar first (flat 36 = mainhand), then moves to
    // the head. Those intermediate flushes may name mainhand too, so they are not
    // asserted here; only the settled state is.
    srv.give("SlotA", "diamond_helmet", 1);
    a.until(&mut srv, "helmet in A's mirror", 3000, |c| c.inv_slot("diamond_helmet").is_some());
    let helm_flat = a.inv_slot("diamond_helmet").expect("helmet in A's inv") as i16;
    a.click(&mut srv, helm_flat);
    a.click(&mut srv, 5);
    b.until(&mut srv, "viewer sees A's helmet on head", 3000, move |c| {
        c.entities
            .get(&a_eid)
            .is_some_and(|e| equip_name(&e.equipment, HEAD).as_deref() == Some("minecraft:diamond_helmet"))
    });
    b.sync(&mut srv, 10);

    // Measured: only the mainhand changes from here.
    b.equipment_packets.clear();
    srv.give("SlotA", "diamond_pickaxe", 1);
    b.until(&mut srv, "viewer sees pickaxe in mainhand", 3000, move |c| {
        c.entities
            .get(&a_eid)
            .is_some_and(|e| equip_name(&e.equipment, MAINHAND).as_deref() == Some("minecraft:diamond_pickaxe"))
    });
    b.sync(&mut srv, 10);

    let sent: Vec<&Vec<i32>> = b.equipment_packets.iter().filter(|(e, _)| *e == a_eid).map(|(_, o)| o).collect();
    assert!(!sent.is_empty(), "no SetEquipment for A after the held change");
    for ords in &sent {
        assert_eq!(
            ords.as_slice(),
            [MAINHAND].as_slice(),
            "a held change must name only the mainhand entry, got {ords:?}"
        );
    }
    let equip = &b.entities[&a_eid].equipment;
    assert_eq!(
        equip_name(equip, HEAD).as_deref(),
        Some("minecraft:diamond_helmet"),
        "viewer lost its head entry after a one-slot packet: {equip:?}"
    );
}

/// Nothing changed, so the flush sends no `SetEquipment` for the player.
#[test]
fn unchanged_equipment_sends_no_packet() {
    let mut srv = TestServer::new().expect("boot");
    let (_a, mut b) = pair(&mut srv, "QuietA", "QuietB");
    let a_eid = srv.eid("QuietA");

    srv.give("QuietA", "diamond_pickaxe", 1);
    b.until(&mut srv, "viewer sees pickaxe in mainhand", 3000, move |c| {
        c.entities
            .get(&a_eid)
            .is_some_and(|e| equip_name(&e.equipment, MAINHAND).as_deref() == Some("minecraft:diamond_pickaxe"))
    });
    b.sync(&mut srv, 10);

    b.equipment_packets.clear();
    srv.tick_n(40);
    b.sync(&mut srv, 10);
    let sent = b.equipment_packets.iter().filter(|(e, _)| *e == a_eid).count();
    assert_eq!(sent, 0, "quiet player sent {sent} SetEquipment packets");
}
