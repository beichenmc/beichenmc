//! TNT: the fuse, the explosion's block-drop chance, and the chain reaction.
//!
//! - `PrimedTnt`'s fuse is 80 ticks (`PrimedTnt` constructor via
//!   `TntBlock.prime` → `setFuse(80)`, `TntBlock`); `PrimedTnt.tick`
//!   (`PrimedTnt`) decrements one per tick and explodes at `<= 0`.
//! - `Explosion.getBlockDroppingChance`: a survival (non-player, no fire)
//!   explosion drops a block with chance `1 / radius`
//!   (`Explosion`), so a radius-4 TNT destroys ~25% of its blocks
//!   into items and obliterates the rest.
//! - A primed TNT caught in another explosion is primed with a short fuse
//!   (`Explosion`'s `TntBlock.wasExploded` arm → fuse
//!   `random.nextInt(20) + 10`), which is what makes chains cascade.

use beichen_player::entity::store::EntData;
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const FUSE: i32 = 80;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

/// `/summon tnt` with no Fuse tag gets `PrimedTnt`'s default 80
/// (`PrimedTnt` reads `Fuse` with `getIntOr("Fuse", 80)`).
#[test]
fn a_primed_tnt_carries_the_eighty_tick_fuse() {
    let mut srv = boot();
    srv.cmd("summon minecraft:tnt 4 202 4");
    srv.tick_n(1);
    let fuse = srv
        .server
        .overworld()
        .entities
        .iter()
        .find_map(|e| match &e.data {
            EntData::Tnt { fuse, .. } => Some(*fuse),
            _ => None,
        })
        .expect("a primed TNT entity exists");
    assert!(
        (FUSE - 1..=FUSE).contains(&fuse),
        "a fresh TNT has an 80-tick fuse (got {fuse})"
    );
}

/// The fuse runs out at 80 and the entity is gone (exploded). A TNT given a
/// short fuse explodes sooner, which proves the countdown is the driver and not
/// a fixed delay.
#[test]
fn the_fuse_counts_down_and_explodes_on_time() {
    let mut srv = boot();
    // Open air well above the platform so the explosion has nothing to eat.
    srv.cmd("summon minecraft:tnt 4 240 4 {fuse:20}");
    let alive = |srv: &TestServer| -> bool {
        srv.server.overworld().entities.iter().any(|e| {
            matches!(e.data, EntData::Tnt { .. }) && !e.removed
        })
    };
    srv.tick_n(5);
    assert!(alive(&srv), "a 20-tick fuse is still burning after 5 ticks");
    srv.tick_n(30);
    assert!(!alive(&srv), "the entity is gone once the fuse runs out");
}

/// The block-drop chance: `Explosion.finalizeExplosion` drops each destroyed
/// block with probability `1 / radius` when no player caused the blast
/// (`Explosion`). A radius-4 TNT leaves strictly more air than
/// drops, and drops something.
#[test]
fn a_tnt_blast_drops_a_fraction_of_its_blocks() {
    // Two identical blasts in sealed rooms: the drop count is a fraction of
    // the destroyed count, and over two runs at least one block survives as an
    // item (1/4 per block per blast, so a 9x9x9 cube has to produce some).
    let mut total_destroyed = 0;
    let mut total_dropped = 0;
    for run in 0..2 {
        let mut srv = boot();
        // The testkit only loads chunks near the platform, so the room is
        // built on TOP of it, where `ensure_loaded` already holds the chunk.
        // The TNT cell itself must stay air — a summon inside a solid block
        // fails, which is what made an earlier version of this test measure
        // nothing at all.
        srv.ensure_chunks(BlockPos::new(0, 205, 0), 4);
        srv.cmd("fill -3 201 -3 3 209 3 minecraft:stone");
        srv.cmd("fill 0 205 0 0 205 0 minecraft:air");
        let before = srv.item_entities().len();
        srv.cmd("summon minecraft:tnt 0.5 205 0.5 {fuse:1}");
        srv.tick_n(10);

        let destroyed = (-3..=3)
            .flat_map(|x| (201..=209).map(move |y| (x, y)))
            .flat_map(|(x, y)| (-3..=3).map(move |z| (x, y, z)))
            .filter(|(x, y, z)| srv.block_name(BlockPos::new(*x, *y, *z)) != "minecraft:stone")
            .count();
        let dropped = srv.item_entities().len().saturating_sub(before);
        assert!(destroyed > 0, "run {run}: the blast removed stone ({destroyed})");
        total_destroyed += destroyed;
        total_dropped += dropped;
    }
    assert!(total_dropped > 0, "a survival blast drops some blocks ({total_dropped})");
    assert!(
        total_dropped < total_destroyed,
        "the drop chance is 1/radius, so most blocks vanish ({total_dropped} drops of {total_destroyed} destroyed)"
    );
}

/// Chain reaction: TNT primed by another blast gets a short fuse
/// (`random.nextInt(20) + 10`), so a line of TNT cascades without a second
/// ignition source. Asserted as "the far end is a crater too".
#[test]
fn a_tnt_blast_primes_neighbouring_tnt() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 12 199 12 minecraft:stone");
    // Three TNT in a row on the floor, only the middle one primed.
    srv.cmd("setblock 4 200 6 minecraft:tnt");
    srv.cmd("setblock 6 200 6 minecraft:tnt");
    srv.cmd("setblock 8 200 6 minecraft:tnt");
    srv.cmd("summon minecraft:tnt 6 201 6 {fuse:1}");
    srv.tick_n(60);
    assert_eq!(
        srv.block_name(BlockPos::new(4, 200, 6)),
        "minecraft:air",
        "the west TNT was consumed by the chain"
    );
    assert_eq!(
        srv.block_name(BlockPos::new(8, 200, 6)),
        "minecraft:air",
        "the east TNT was consumed by the chain"
    );
}

/// `TntBlock.wasExploded` (`TntBlock`): a TNT block a blast destroys is not dropped as an item
/// (`TntBlock.dropFromExplosion` is false, `TntBlock`); it becomes a `PrimedTnt` with a short fuse,
/// `PrimedTnt.getRandomShortFuse(80)` = `nextInt(20) + 10` (`PrimedTnt`), so 10..=29, minus one
/// tick if the spawn ticks in the frame it lands.
#[test]
fn a_tnt_block_destroyed_by_a_blast_is_primed_with_a_short_fuse() {
    let mut srv = boot();
    srv.cmd("fill 0 199 0 12 199 12 minecraft:stone");
    srv.cmd("setblock 6 200 6 minecraft:tnt");
    srv.cmd("summon minecraft:tnt 6 201 6 {fuse:1}");
    let tnt_items = |srv: &TestServer| {
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:tnt"))
            .count()
    };
    srv.tick_n(2);
    assert_eq!(
        srv.block_name(BlockPos::new(6, 200, 6)),
        "minecraft:air",
        "the blast removed the TNT block"
    );
    assert_eq!(tnt_items(&srv), 0, "a TNT block drops no TNT item when a blast destroys it");
    let fuses: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter_map(|e| match &e.data {
            EntData::Tnt { fuse, .. } => Some(*fuse),
            _ => None,
        })
        .collect();
    assert_eq!(fuses.len(), 1, "the destroyed TNT is replaced by one primer: {fuses:?}");
    assert!((9..=29).contains(&fuses[0]), "a short fuse for a chain-primed TNT: {fuses:?}");
}

/// A primed TNT is built at its FEET (`TntBlock.prime` → `new PrimedTnt(level, x+0.5, y, z+0.5)`,
/// `TntBlock`; `/summon` the same). It lands on the stone at y 200 and rests with its feet on
/// its top face. Oracle (dedicated 26.3, `summon minecraft:tnt 0.5 201.0 0.5`, `data get entity … Pos`
/// after 1.5 s): `[0.5d, 201.0d, 0.5d]`; a start at 201.5 lands at the same 201.0.
/// Before the fix the feet were stored as the entity centre, so the TNT sank through the stone to y 200.0.
#[test]
fn a_summoned_tnt_rests_on_the_block_below_its_feet() {
    let mut srv = boot();
    srv.cmd("kill @e[type=minecraft:tnt]");
    srv.cmd("summon minecraft:tnt 0.5 201.0 0.5");
    srv.tick_n(40);
    let pos = srv.cmd("data get entity @e[type=minecraft:tnt,limit=1] Pos");
    assert_eq!(pos, "Primed TNT has the following entity data: [0.5d, 201.0d, 0.5d]");
}

/// The redstone prime path (`TntBlock.neighborChanged` → `prime` → the `PrimedTnt` spawn request) builds
/// the TNT at the block's feet too, so it lands on the same top face: feet y 201.0 for a TNT at y 201.
/// The oracle's `redstone-tnt-prime` explosion is centred at y 201.06125 (feet 201.0 + 0.98 × 0.0625,
/// `PrimedTnt`), which is the same rest height.
#[test]
fn a_tnt_primed_by_redstone_rests_on_the_block_below_its_feet() {
    let mut srv = boot();
    srv.cmd("kill @e[type=minecraft:tnt]");
    srv.cmd("setblock 4 201 4 minecraft:tnt");
    srv.cmd("setblock 4 202 4 minecraft:redstone_block");
    srv.tick_n(40);
    let pos = srv.cmd("data get entity @e[type=minecraft:tnt,limit=1] Pos");
    // `TntBlock.prime` draws a random horizontal kick (`PrimedTnt` constructor), so only the rest height is fixed.
    assert!(pos.contains(", 201.0d, "), "{pos}");
}
