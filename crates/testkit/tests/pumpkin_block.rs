//! `PumpkinBlock` (`minecraft:pumpkin`) — the shear carve
//! (`PumpkinBlock`):
//! - `useItemOn` with shears on a server level computes the
//!   carve direction: the clicked face, or
//!   `player.getDirection().getOpposite()` when the face is up/down;
//! - `dropFromBlockInteractLootTable` rolls the
//!   `minecraft:carve/pumpkin` table (`VanillaBlockInteractLoot`:
//!   one `pumpkin_seeds` stack of exactly 4) and the consumer spawns each
//!   stack at `pos + (0.5 + stepX * 0.65, 0.1, 0.5 + stepZ * 0.65)` with
//!   velocity `(0.05 * stepX + rand * 0.02, 0.05, 0.05 * stepZ + rand * 0.02)`;
//! - `playSound` `block.pumpkin.carve`, `setBlock(carved_pumpkin[FACING =
//!   direction], 11)`, `itemStack.hurtAndBreak(1, player, hand)`
//!   `gameEvent(SHEAR)` + `awardStat` ( — no vibration or
//!   stats system in this port).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "PumpBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn carved_facing(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property("facing")
}

/// The one pumpkin-seeds drop (count 4) and its spawn position.
fn seeds_drop(srv: &TestServer) -> Option<(i32, mc_data::math::Vec3)> {
    use beichen_server::entity::store::EntData;
    for e in srv.server.overworld().entities.iter() {
        if let EntData::Item { stack, .. } = &e.data {
            if stack.item.name() == "minecraft:pumpkin_seeds" {
                return Some((stack.count as i32, e.pos));
            }
        }
    }
    None
}

#[test]
fn shears_carve_a_side_face_pumpkin_and_fling_the_seeds() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    let out = srv.cmd("setblock 2 201 0 minecraft:pumpkin");
    assert!(!out.contains("Failed"), "setblock pumpkin: {out}");
    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 2);

    // Click the SOUTH face (`face = 3`): `useItemOn` keeps the clicked
    // direction (`PumpkinBlock`) as the carve FACING.
    c.place(&mut srv, pos, 3);
    c.sync(&mut srv, 4);

    assert_eq!(name_at(&srv, pos), "minecraft:carved_pumpkin", "the carve replaces the pumpkin (flag 11)");
    assert_eq!(carved_facing(&srv, pos), Some("south"), "the clicked face becomes the FACING");

    // The `carve/pumpkin` roll: one pumpkin_seeds stack of exactly 4
    // (`VanillaBlockInteractLoot`), spawned at the
    // carve-direction offset (`PumpkinBlock`) — south is +z, so
    // the drop lands past `pos.z + 0.5 + 0.65`.
    let (count, at) = seeds_drop(&srv).expect("the carve drops pumpkin_seeds");
    assert_eq!(count, 4, "the carve/pumpkin table is 4 seeds exactly");
    // Spawn z = `pos.z + 0.5 + 0.65` = 1.15 (`pos.z` is 0 here), then the
    // ~0.05-0.07 southward velocity carries it further.
    assert!(
        at.z > pos.z as f64 + 1.0,
        "the drop is flung along the carve direction: {at:?}"
    );
    assert!(
        (at.x - (pos.x as f64 + 0.5)).abs() < 0.2,
        "no sideways offset for a south carve: {at:?}"
    );
}

#[test]
fn shears_on_a_vertical_face_carve_away_from_the_player() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(3, 201, 2);
    let out = srv.cmd("setblock 3 201 2 minecraft:pumpkin");
    assert!(!out.contains("Failed"), "setblock pumpkin: {out}");
    srv.give(N, "shears", 1);
    c.hold(&mut srv, "shears");
    c.sync(&mut srv, 2);

    // Click the UP face (`face = 1`): `PumpkinBlock` falls back
    // to `player.getDirection().getOpposite()` — the bot's y_rot is 0.0
    // (`fromYRot(0)` = SOUTH), so the carve faces north and the seeds fly
    // towards -z.
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);

    assert_eq!(name_at(&srv, pos), "minecraft:carved_pumpkin");
    assert_eq!(carved_facing(&srv, pos), Some("north"), "opposite of the player's facing");
    let (_, at) = seeds_drop(&srv).expect("the carve drops pumpkin_seeds");
    assert!(at.z < pos.z as f64 + 0.5, "the drop is flung north: {at:?}");
}

#[test]
fn other_items_do_not_carve() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 3);
    let out = srv.cmd("setblock 4 201 3 minecraft:pumpkin");
    assert!(!out.contains("Failed"), "setblock pumpkin: {out}");
    srv.give(N, "stick", 1);
    c.hold(&mut srv, "stick");
    c.sync(&mut srv, 2);
    c.place(&mut srv, pos, 3);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, pos), "minecraft:pumpkin", "only shears carve");
}
