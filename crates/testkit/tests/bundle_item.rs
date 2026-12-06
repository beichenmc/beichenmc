//! `BundleItem` + `BundleContents` (`BundleItem`, `BundleContents`):
//!
//! - insert (`overrideOtherStackedOnMe` PRIMARY with a filled cursor over a
//!   bundle slot): the weight budget caps the insert at `floor(1 /
//!   itemWeight)`, `bundle_contents` on the slot reflects it, and the cursor
//!   keeps the remainder (`BundleItem`);
//! - a full bundle refuses the insert (weight already 1);
//! - extract (`overrideOtherStackedOnMe` SECONDARY with an empty cursor) is
//!   covered at the click-engine level (`click::bundle_click_tests`): the
//!   wire path re-syncs the slot from the client's changed-slot claim, which
//!   the harness predicts as the pre-click stack, so the mirror hides it;
//! - use: the 200-tick `onUseTick` drop spree throws items out of the hand
//!   bundle (`BundleItem`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::{DataComponent, ItemStack};

const N: &str = "BundleBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

/// `(item, count)` pairs of a stack's `bundle_contents`.
fn contents_of(stack: &Option<ItemStack>) -> Vec<(String, i32)> {
    let Some(stack) = stack else { return Vec::new() };
    match stack.patch.get_named("bundle_contents") {
        Some(DataComponent::ItemStackTemplates(items)) => items
            .iter()
            .map(|t| (mc_data::item::Item(t.item as u16).name().to_string(), t.count))
            .collect(),
        _ => Vec::new(),
    }
}

fn cursor(srv: &TestServer) -> Option<ItemStack> {
    srv.player(N).inventory.carried.0.clone()
}

fn slot(srv: &TestServer, flat: i16) -> Option<ItemStack> {
    srv.player(N).inventory.slots[flat as usize].0.clone()
}

fn give(srv: &mut TestServer, c: &mut FakeClient, item: &str, count: i32) -> i16 {
    srv.give(N, item, count);
    c.wait_inv_slot(srv, item)
}

/// PRIMARY with 64 stone on the cursor over a bundle slot: all 64 fit
/// (`64 * 1/64 == 1`), the cursor empties.
#[test]
fn primary_insert_caps_at_the_weight_budget() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let stone = give(&mut srv, &mut c, "stone", 64);
    let bundle = give(&mut srv, &mut c, "bundle", 1);

    c.click(&mut srv, stone); // pick the stone up
    assert_eq!(c.carried_name(), Some("minecraft:stone"));
    c.click(&mut srv, bundle); // insert into the bundle slot
    assert!(cursor(&srv).is_none(), "cursor drained, got {:?}", cursor(&srv));
    assert!(
        slot(&srv, stone).is_none(),
        "the stone left its slot, got {:?}",
        slot(&srv, stone)
    );
    assert_eq!(
        contents_of(&slot(&srv, bundle)),
        vec![("minecraft:stone".to_string(), 64)]
    );

    // A full bundle refuses more: 10 dirt weigh 10/64, no room left.
    let dirt = give(&mut srv, &mut c, "dirt", 10);
    c.click(&mut srv, dirt);
    assert_eq!(c.carried_name(), Some("minecraft:dirt"));
    c.click(&mut srv, bundle);
    assert_eq!(
        cursor(&srv).and_then(|s| s.patch.get_named("bundle_contents").cloned()),
        None,
        "the dirt stays on the cursor"
    );
    assert_eq!(contents_of(&slot(&srv, bundle)), vec![("minecraft:stone".to_string(), 64)]);
    assert_eq!(
        slot(&srv, dirt).map(|s| s.count),
        None,
        "dirt is on the cursor, not the slot"
    );
}

/// `BundleItem.use` starts a 200-tick use; `onUseTick` drops the contents one
/// item at a time (`TICKS_AFTER_FIRST_THROW = 10`,
/// `TICKS_BETWEEN_THROWS = 2`, `BundleItem`).
#[test]
fn use_drops_the_contents_over_the_use() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "bundle", 1);
    let bundle = c.wait_inv_slot(&mut srv, "bundle");
    srv.set_bundle_contents(N, bundle as usize, &[("minecraft:stone", 5)]);
    c.barrier(&mut srv);
    assert_eq!(c.hold(&mut srv, "bundle"), 36);

    let before = srv.item_entities().len();
    c.use_item(&mut srv, 0);
    // The first drop lands on the first use tick, the rest every other tick
    // after the first 10 — 30 ticks covers the whole 5-item spree.
    c.sync(&mut srv, 30);
    let after = srv.item_entities().len();
    c.release_use(&mut srv);
    assert!(
        after > before,
        "dropped item entities appear during the use ({before} -> {after})"
    );
    let left = contents_of(&slot(&srv, 36));
    assert!(left.len() < 5, "the use emptied bundle entries, got {left:?}");
    // The drops are the bundle's stone, not a spilled bundle: the bundle is
    // still in the hand slot.
    let names: Vec<String> = srv
        .item_entities()
        .iter()
        .filter(|(_, p)| {
            let d = Vec3::new(p.x - 0.5, p.y - 201.0, p.z - 0.5);
            d.x * d.x + d.y * d.y + d.z * d.z < 64.0
        })
        .flat_map(|(eid, _)| srv.item_entity_name(*eid))
        .collect();
    assert!(
        names.iter().any(|n| n == "minecraft:stone"),
        "the dropped entities are stone, got {names:?}"
    );
    assert!(
        !names.iter().any(|n| n == "minecraft:bundle"),
        "no bundle is spilled, got {names:?}"
    );
}

/// `BundleItem.dropContent` throws each item with `player.drop(removed, true,
/// PREDICTED)` (`BundleItem`): `thrownFromHand` keeps the aimed
/// velocity (`createItemStackToDrop(stack, false, true)`), so the stone flies
/// along the look direction and is not thrown at random.
#[test]
fn dropped_contents_are_thrown_along_the_look_direction() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.give(N, "bundle", 1);
    let bundle = c.wait_inv_slot(&mut srv, "bundle");
    srv.set_bundle_contents(N, bundle as usize, &[("minecraft:stone", 5)]);
    c.barrier(&mut srv);
    assert_eq!(c.hold(&mut srv, "bundle"), 36);

    let yaw = f64::from(srv.player(N).y_rot).to_radians();
    let (look_x, look_z) = (-yaw.sin(), yaw.cos());
    c.use_item(&mut srv, 0);
    let mut seen = std::collections::HashSet::new();
    let mut checked = 0;
    for _ in 0..30 {
        c.sync(&mut srv, 1);
        for (eid, v) in srv.item_entity_velocities() {
            if seen.contains(&eid) || srv.item_entity_name(eid).as_deref() != Some("minecraft:stone") {
                continue;
            }
            let horizontal = (v.x * v.x + v.z * v.z).sqrt();
            if horizontal < 1e-3 {
                continue;
            }
            seen.insert(eid);
            checked += 1;
            let along = (v.x * look_x + v.z * look_z) / horizontal;
            assert!(
                along > 0.99,
                "stone {eid} flies along the look direction, got {v:?} (look {look_x:.3},{look_z:.3})"
            );
        }
    }
    c.release_use(&mut srv);
    assert!(checked > 0, "some dropped stone was thrown with horizontal velocity");
}
