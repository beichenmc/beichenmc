//! blocks.js in-process: dig dirt → drop lands + pickup returns the item;
//! place cobblestone → `block_update` + server state show it.
//! Baseline: `dig_hand_removed_block=air`, `dig_hand_item_picked_up>=1`,
//! `place_cobble_present=cobblestone`.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

#[test]
fn dig_dirt_drop_and_pickup() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BlkA");
    srv.tp("BlkA", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    let pos = BlockPos::new(1, 200, 1);
    srv.cmd("setblock 1 200 1 minecraft:dirt");
    assert_eq!(srv.block_name(pos), "minecraft:dirt");

    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 5);
    assert_eq!(srv.block_name(pos), "minecraft:air", "dirt should be broken");
    assert_eq!(
        c.block_at(pos),
        Some("minecraft:air"),
        "client block_update mirror"
    );

    // Item drop entity must exist near the break.
    let drops = srv.item_entities();
    assert!(
        drops.iter().any(|(_, p)| {
            (p.x - 1.5).abs() < 2.0 && (p.y - 200.5).abs() < 2.0 && (p.z - 1.5).abs() < 2.0
        }),
        "no item drop near dig site: {drops:?}"
    );

    // Walk onto the drop → pickup into inventory (needs `on_ground`
    // moves; the pickup radius check runs in the entity tick).
    // The drop is `Block.popResource`'s scatter (`Block`): y = block centre
    // ± 0.25 from `Level.random`, so a player on the floor (feet 201, pickup box from
    // 200.5) only reaches it on some draws. Stand in the dug cell, where the drop always is.
    c.move_to(&mut srv, 1.5, 200.0, 1.5, true);
    let n0 = srv.count_item("BlkA", "dirt");
    // 40-tick owner pickup delay does not apply to a dig drop; still allow
    // the item entity's pick-up sweep a few ticks.
    let mut n = n0;
    for _ in 0..60 {
        if n >= 1 {
            break;
        }
        c.move_to(&mut srv, 1.5, 200.0, 1.5, true);
        n = srv.count_item("BlkA", "dirt");
    }
    assert!(n >= 1, "dirt drop never picked up (count={n})");
}

#[test]
fn place_cobblestone_roundtrip() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BlkB");
    srv.tp("BlkB", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);

    srv.give("BlkB", "cobblestone", 8);
    c.until(&mut srv, "cobblestone in the mirror", 3000, |c| c.inv_count("cobblestone") == 8);
    assert!(c.inv_count("cobblestone") == 8, "give didn't land: {:?}", c.inv_slot("cobblestone"));
    c.hold(&mut srv, "cobblestone");

    // Place on top of the stone floor at (2,200,0) → (2,201,0).
    let base = BlockPos::new(2, 200, 0);
    c.place(&mut srv, base, 1);
    c.sync(&mut srv, 5);
    let dst = BlockPos::new(2, 201, 0);
    assert_eq!(srv.block_name(dst), "minecraft:cobblestone", "server view");
    assert_eq!(
        c.block_at(dst),
        Some("minecraft:cobblestone"),
        "client block mirror"
    );
    // Placement consumed one item (server side is authoritative).
    assert_eq!(srv.count_item("BlkB", "cobblestone"), 7);
}

/// A cell changed twice before the tick's flush is ONE `block_update`:
/// `ChunkHolder.blockChanged` records the change in a per-section `ShortSet`
/// (`ChunkHolder`), and `broadcastChanges` sends a lone cell as
/// `ClientboundBlockUpdatePacket`. A list that kept both entries
/// sent a `section_blocks_update` naming the same cell twice.
#[test]
fn a_cell_changed_twice_in_a_tick_is_one_block_update() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, "BlkC");
    srv.tp("BlkC", 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    c.clear_journal();

    srv.cmd("setblock 3 203 3 minecraft:stone");
    srv.cmd("setblock 3 203 3 minecraft:dirt");
    c.sync(&mut srv, 3);
    let pos = BlockPos::new(3, 203, 3);
    assert!(
        c.all::<wp::SectionBlocksUpdate>().is_empty(),
        "one changed cell is never a section update"
    );
    let singles: Vec<wp::BlockUpdate> =
        c.all::<wp::BlockUpdate>().into_iter().filter(|b| b.pos == pos).collect();
    assert_eq!(singles.len(), 1, "exactly one block_update for the cell");
    assert_eq!(c.block_at(pos), Some("minecraft:dirt"), "carrying the final state");
}
