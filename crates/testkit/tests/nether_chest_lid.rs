//! A chest's lid animates in the dimension the chest is in: opening it sends the
//! clientbound `block_event` (type 1) with the opener count, closing it sends the
//! same event with count 0.
//!
//! Vanilla: `ChestBlockEntity.startOpen`/`stopOpen` (`ChestBlockEntity`)
//! → `ContainerOpenersCounter.incrementOpeners`/`decrementOpeners` →
//! `openerCountChanged` → `signalOpenCount` → `level.blockEvent(pos, block, 1,
//! count)` (`ChestBlockEntity`), delivered to the players tracking
//! the chunk. The opening player's `ChestBlock.useWithoutItem` runs on the level
//! the player stands in.
//!
//! Our `on_chest_opened` and the chest close path read the chest in the OVERWORLD
//! whatever dimension the player was in. A Nether chest then found no chest
//! there, so the whole half returned early: no counter, no lid event, no sound.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LidWatch";
const NETHER: LevelId = LevelId(1);

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

/// The opener counts the client received for the lid event at `pos`, in order.
fn lid_counts(c: &FakeClient, pos: BlockPos) -> Vec<u8> {
    c.all::<wp::BlockEvent>()
        .iter()
        .filter(|e| e.pos == pos && e.b0 == 1)
        .map(|e| e.b1)
        .collect()
}

/// A survival player in the Nether, standing on a stone floor at `(0, 199, 0)`.
fn boot_nether() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 8);

    srv.cmd("execute in minecraft:the_nether run forceload add -16 -16 16 16");
    srv.tick_until("nether spawn chunks resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.chunks.contains_key(&ChunkPos::new(0, 0))
    });
    let eid = srv.eid(N);
    srv.server.teleport_player(eid, NETHER, Vec3::new(0.5, 200.0, 0.5), 0.0, 0.0);
    c.until_server(&mut srv, "arrive in the nether", 400, |s| player(s, N).level == NETHER);
    for cmd in ["fill -4 199 -4 4 199 4 minecraft:stone", "fill -4 200 -4 4 203 4 minecraft:air"] {
        let out = srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
        assert!(out.contains("filled"), "nether floor must land: {cmd} -> {out}");
    }
    c.sync(&mut srv, 2);
    (srv, c)
}

/// Right-click `chest` with an empty hand (opens it), then close the menu.
/// Returns the lid counts the client received for the open and for the close.
fn open_and_close(srv: &mut TestServer, c: &mut FakeClient, chest: BlockPos) -> (Vec<u8>, Vec<u8>) {
    c.clear_journal();
    c.place(srv, chest, 1);
    c.sync(srv, 4);
    assert!(c.open_id != 0, "the chest GUI must open");
    let opened = lid_counts(c, chest);

    c.clear_journal();
    c.close_menu(srv);
    c.sync(srv, 4);
    (opened, lid_counts(c, chest))
}

#[test]
fn a_placed_chest_in_the_nether_animates_its_lid() {
    let (mut srv, mut c) = boot_nether();
    srv.give(N, "chest", 1);
    c.hold(&mut srv, "chest");
    c.sync(&mut srv, 2);
    // Click the stone floor's top face: the chest is placed on `(3, 200, 0)`.
    let chest = BlockPos::new(3, 200, 0);
    c.place(&mut srv, BlockPos::new(3, 199, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.server.level(NETHER).world.block_state(chest).block().name(),
        "minecraft:chest",
        "the placed chest must exist in the nether",
    );

    let (opened, closed) = open_and_close(&mut srv, &mut c, chest);
    assert!(!opened.is_empty(), "opening sends a lid event with count 1");
    assert!(opened.iter().all(|n| *n == 1), "every opening lid event carries 1: {opened:?}");
    assert_eq!(closed, vec![0], "closing sends one lid event with count 0");
}

#[test]
fn a_worldgen_loot_chest_in_the_nether_animates_its_lid() {
    let (mut srv, mut c) = boot_nether();
    let chest = BlockPos::new(-2, 200, 0);
    srv.cmd("execute in minecraft:the_nether run setblock -2 200 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    srv.cmd(
        "execute in minecraft:the_nether run data merge block -2 200 0 {LootTable:\"minecraft:chests/simple_dungeon\",LootTableSeed:7L}",
    );
    c.sync(&mut srv, 4);
    let be = srv
        .server
        .level(NETHER)
        .world
        .block_entity(chest)
        .expect("the chest has a block entity");
    assert!(
        beichen_world::items_nbt::pending_loot_table(be).is_some(),
        "the chest still holds its pending loot table before the first open",
    );

    let (opened, closed) = open_and_close(&mut srv, &mut c, chest);
    assert!(!opened.is_empty(), "opening a loot chest sends a lid event with count 1");
    assert!(opened.iter().all(|n| *n == 1), "every opening lid event carries 1: {opened:?}");
    assert_eq!(closed, vec![0], "closing it sends one lid event with count 0");
}

/// The control: the same lid exchange in the overworld, which already worked.
#[test]
fn an_overworld_chest_animates_its_lid() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 8);

    let chest = BlockPos::new(2, 201, 0);
    let (opened, closed) = open_and_close(&mut srv, &mut c, chest);
    assert!(!opened.is_empty(), "opening sends a lid event with count 1");
    assert!(opened.iter().all(|n| *n == 1), "every opening lid event carries 1: {opened:?}");
    assert_eq!(closed, vec![0], "closing sends one lid event with count 0");
}
