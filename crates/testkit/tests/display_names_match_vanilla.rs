//! Lockstep-derived (tools/lockstep vs the vanilla oracle). Expected strings are
//! the oracle's `data get entity` output; before the fix ours differed as noted.
use beichen_testkit::TestServer;

/// `FallingBlockEntity.getName` = `entity.minecraft.falling_block_type` with the block's name
/// (`FallingBlockEntity`): oracle prints "Falling Sand". Before the fix ours said "Falling Block".
#[test]
fn falling_block_is_named_after_its_block() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:falling_block 0.5 206.0 0.5 {Tags:[\"ls\"],BlockState:{Name:\"minecraft:sand\"}}");
    assert!(out.contains("Summoned"), "{out}");
    let out = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert!(out.starts_with("Falling Sand has the following entity data: "), "{out}");
}

/// `ItemEntity.getName` = the item's name (`ItemEntity`): oracle prints "Snowball".
/// Before the fix ours said "Item".
#[test]
fn item_entity_is_named_after_its_item() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:item 0.5 206.0 0.5 {Tags:[\"ls\"],Item:{id:\"minecraft:snowball\",count:1}}");
    assert!(out.contains("Summoned"), "{out}");
    let out = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert!(out.starts_with("Snowball has the following entity data: "), "{out}");
}

/// `BlockItem.getDescriptionId` is the block's name key: an item entity of cobblestone is
/// "Cobblestone" (oracle). Before the fix ours printed the raw key `item.minecraft.cobblestone`.
#[test]
fn block_item_entity_is_named_after_its_block() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("kill @e[tag=ls]");
    let out = srv.cmd("summon minecraft:item 3.5 206.0 3.5 {Tags:[\"ls\"],Item:{id:\"minecraft:cobblestone\",count:1}}");
    assert!(out.contains("Summoned"), "{out}");
    let out = srv.cmd("data get entity @e[tag=ls,limit=1] Pos");
    assert!(out.starts_with("Cobblestone has the following entity data: "), "{out}");
}
