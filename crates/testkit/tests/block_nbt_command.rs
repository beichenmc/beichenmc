//! `setblock` / `fill` / `execute if block` with block-entity NBT in the block argument.
//!
//! - The block argument is `BlockStateParser` (`commands/arguments/blocks/BlockStateParser`): `name`,
//!   `[k=v,…]`, then `{…}` through `TagParser.parseCompoundAsArgument` (`readNbt`). The NBT may hold spaces, so
//!   the whole `{…}` run is one argument on our side too (`item_predicate::token_extent`).
//! - Placement is `BlockInput.place` (`BlockInput`): the state is written, then the block entity
//!   loads the tag over its current save (`loadWithComponents`), and it counts as affected when its save changed.
//! - The predicate form is `BlockPredicateArgument.BlockPredicate.test` (`BlockPredicateArgument`),
//!   whose NBT test is `NbtUtils.compareNbt(expected, actual, partialListMatches = true)`.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const CHEST: BlockPos = BlockPos::new(1, 201, 1);
const SPAWNER: BlockPos = BlockPos::new(2, 201, 2);
const PLAIN: BlockPos = BlockPos::new(3, 201, 3);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn items(srv: &TestServer, pos: BlockPos) -> Vec<String> {
    let be = srv.server.overworld().world.block_entity(pos).expect("a block entity at the position");
    be.get_list("Items")
        .map(|list| {
            list.0
                .iter()
                .filter_map(|t| t.as_compound())
                .filter_map(|c| c.get_str("id").map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `setblock` with a chest's `Items` list: the chest holds the stack. The NBT has spaces, so it spans
/// several command tokens (`BlockStateParser.readNbt` reads the whole compound).
#[test]
fn setblock_with_chest_items_fills_the_chest() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:chest{Items:[{Slot:0b, id:\"minecraft:stone\", count:3}]}");
    assert_eq!(srv.block_name(CHEST), "minecraft:chest");
    assert_eq!(items(&srv, CHEST), vec!["minecraft:stone".to_string()]);
}

/// A trial spawner keeps the `spawn_data` its block-entity tag names.
#[test]
fn setblock_with_a_trial_spawner_keeps_its_spawn_data() {
    let mut srv = boot();
    srv.cmd("setblock 2 201 2 minecraft:trial_spawner{spawn_data:{entity:{id:\"minecraft:zombie\"}}}");
    assert_eq!(srv.block_name(SPAWNER), "minecraft:trial_spawner");
    let be = srv.server.overworld().world.block_entity(SPAWNER).expect("a block entity");
    let entity = be
        .get_compound("spawn_data")
        .and_then(|d| d.get_compound("entity"))
        .and_then(|e| e.get_str("id"));
    assert_eq!(entity, Some("minecraft:zombie"));
}

/// A block without a block entity takes the state and ignores the tag: `affected` is the state change alone.
#[test]
fn setblock_with_nbt_on_a_block_without_an_entity_places_the_state() {
    let mut srv = boot();
    srv.cmd("setblock 3 201 3 minecraft:stone{a:1}");
    assert_eq!(srv.block_name(PLAIN), "minecraft:stone");
}

/// A malformed block-entity tag is rejected and places nothing.
#[test]
fn setblock_with_malformed_nbt_places_nothing() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:chest{Items:[}");
    assert_eq!(srv.block_name(CHEST), "minecraft:air");
}

/// `fill` with a block-entity tag writes the chest into every cell and counts each one.
#[test]
fn fill_with_nbt_writes_every_cell() {
    let mut srv = boot();
    assert_eq!(
        srv.cmd("fill 0 201 0 2 201 2 minecraft:chest{Items:[{id:\"minecraft:dirt\",count:1}]}"),
        "Successfully filled 9 block(s)"
    );
    assert_eq!(srv.block_name(BlockPos::new(0, 201, 0)), "minecraft:chest");
    assert_eq!(items(&srv, BlockPos::new(2, 201, 2)), vec!["minecraft:dirt".to_string()]);
}

/// `execute if block` with an NBT predicate: a partial compound match on the chest's items.
#[test]
fn execute_if_block_matches_a_partial_nbt_predicate() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:chest{Items:[{Slot:0b, id:\"minecraft:stone\", count:3}]}");
    srv.cmd("execute if block 1 201 1 minecraft:chest{Items:[{id:\"minecraft:stone\"}]} run setblock 4 201 4 minecraft:gold_block");
    assert_eq!(srv.block_name(BlockPos::new(4, 201, 4)), "minecraft:gold_block", "a matching predicate runs the command");
    srv.cmd("execute if block 1 201 1 minecraft:chest{Items:[{id:\"minecraft:dirt\"}]} run setblock 5 201 5 minecraft:gold_block");
    assert_eq!(srv.block_name(BlockPos::new(5, 201, 5)), "minecraft:air", "a non-matching predicate does not run it");
}

/// `fill … replace <predicate>` with an NBT test writes only the chest that holds the item.
#[test]
fn fill_replace_with_an_nbt_predicate_narrows_the_fill() {
    let mut srv = boot();
    srv.cmd("setblock 1 201 1 minecraft:chest{Items:[{id:\"minecraft:stone\",count:1}]}");
    srv.cmd("setblock 2 201 2 minecraft:chest{Items:[{id:\"minecraft:dirt\",count:1}]}");
    assert_eq!(
        srv.cmd("fill 0 201 0 2 201 2 minecraft:gold_block replace minecraft:chest{Items:[{id:\"minecraft:stone\"}]}"),
        "Successfully filled 1 block(s)"
    );
    assert_eq!(srv.block_name(CHEST), "minecraft:gold_block");
    assert_eq!(srv.block_name(SPAWNER), "minecraft:chest", "the other chest was left alone");
}
