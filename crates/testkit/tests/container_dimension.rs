//! An open container across a dimension change, and the identity of a container.
//!
//! Vanilla (26.3): `ServerPlayer.teleport` removes the player from the old level before it moves him
//! (`oldLevel.removePlayerImmediately(this, CHANGED_DIMENSION)`, `ServerPlayer`), and
//! `Player.remove` closes an open menu on every removal (`doCloseContainer`, `Player`).
//! So the window closes in the level it was opened in: its `removed` runs `stopOpen` there (the chest's
//! lid event, the shulker's opener count), its cursor and inputs return to the inventory, and no
//! `ContainerClose` goes out, because the `Respawn` packet already resets the client's screen.
//!
//! A container is identified by its level and its position: a chest at the same coordinates in the Nether
//! is another container, and opening it closes the overworld chest (`ServerPlayer.openMenu`,
//! `ServerPlayer`).

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "DimMenu";
const NETHER: LevelId = LevelId(1);
const CHEST: BlockPos = BlockPos::new(2, 201, 0);

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

/// A survival player in the overworld, with a chest at [`CHEST`].
fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Load a Nether area around (`cx`, `cz`) and lay a stone floor at y=199 with air above it there.
fn prepare_nether(srv: &mut TestServer, cx: i32, cz: i32) {
    let chunk = ChunkPos::new(cx >> 4, cz >> 4);
    srv.cmd(&format!(
        "execute in minecraft:the_nether run forceload add {} {} {} {}",
        cx - 16,
        cz - 16,
        cx + 16,
        cz + 16
    ));
    srv.tick_until("nether chunk resident", beichen_testkit::IO_WAIT_TICKS, move |s| {
        s.level(NETHER).world.chunks.contains_key(&chunk)
    });
    for cmd in [
        format!("fill {} 199 {} {} 199 {} minecraft:stone", cx - 4, cz - 4, cx + 4, cz + 4),
        format!("fill {} 200 {} {} 203 {} minecraft:air", cx - 4, cz - 4, cx + 4, cz + 4),
    ] {
        let out = srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
        assert!(out.contains("filled"), "nether floor must land: {cmd} -> {out}");
    }
}

fn go_to_nether(srv: &mut TestServer, c: &mut FakeClient, at: Vec3) {
    let eid = srv.eid(N);
    srv.server.teleport_player(eid, NETHER, at, 0.0, 0.0);
    c.until_server(srv, "arrive in the nether", 400, |s| player(s, N).level == NETHER);
    c.sync(srv, 4);
}

#[test]
fn an_open_chest_closes_at_a_dimension_change_without_a_close_packet() {
    // `Player.remove` → `doCloseContainer` in the overworld: the chest's opener count drops with the close.
    let (mut srv, mut c) = boot();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest GUI must open");
    let chest = (LevelId::OVERWORLD, CHEST);
    assert_eq!(srv.server.worlds.chest_open_counts.get(&chest).copied(), Some(1), "one opener before the move");

    prepare_nether(&mut srv, 100, 100);
    c.clear_journal();
    go_to_nether(&mut srv, &mut c, Vec3::new(100.5, 200.0, 100.5));

    assert!(player(&srv.server, N).open_menu.is_none(), "the chest menu closes at the dimension change");
    assert!(!srv.server.worlds.chest_open_counts.contains_key(&chest), "the overworld chest loses its opener");
    assert!(c.all::<wp::ContainerClose>().is_empty(), "the dimension change sends no ContainerClose");
}

#[test]
fn a_chest_in_reach_of_its_coordinates_in_the_nether_is_closed_by_the_dimension_change_too() {
    // The close is the move itself (`Player.remove`), not `stillValid`: standing at the chest's coordinates
    // in the Nether does not keep the window open.
    let (mut srv, mut c) = boot();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the chest GUI must open");

    prepare_nether(&mut srv, 0, 0);
    c.clear_journal();
    go_to_nether(&mut srv, &mut c, Vec3::new(0.5, 200.0, 0.5));

    assert!(player(&srv.server, N).open_menu.is_none(), "the chest menu closes at the dimension change");
    assert!(c.all::<wp::ContainerClose>().is_empty(), "no ContainerClose for the dimension change");
}

#[test]
fn a_chest_at_the_same_coordinates_in_the_nether_is_a_different_container() {
    let (mut srv, mut c) = boot();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);
    let overworld_cid = c.open_id;
    assert!(overworld_cid != 0, "the overworld chest GUI must open");

    prepare_nether(&mut srv, 0, 0);
    go_to_nether(&mut srv, &mut c, Vec3::new(0.5, 200.0, 0.5));
    srv.cmd("execute in minecraft:the_nether run setblock 2 201 0 minecraft:chest[facing=north,type=single,waterlogged=false]");
    c.sync(&mut srv, 2);

    c.clear_journal();
    c.place(&mut srv, CHEST, 1);
    c.sync(&mut srv, 4);

    assert!(
        !c.all::<wp::OpenScreen>().is_empty(),
        "right-clicking the nether chest opens its own window",
    );
    assert_ne!(c.open_id, overworld_cid, "the nether chest has a new window id");
    let lids: Vec<u8> = c
        .all::<wp::BlockEvent>()
        .iter()
        .filter(|e| e.pos == CHEST && e.b0 == 1)
        .map(|e| e.b1)
        .collect();
    // `ContainerOpenersCounter.recheckOpeners` sends `openerCountChanged` every five ticks even
    // when the count is unchanged, so the window may hold the opening event and a recount.
    assert!(!lids.is_empty(), "the nether chest's lid opens, with count 1");
    assert!(lids.iter().all(|count| *count == 1), "every lid event carries count 1: {lids:?}");
    assert!(player(&srv.server, N).open_menu.is_some(), "the nether chest menu is open");
}

/// The overworld shulker box at [`BOX`], holding one stone in its first slot (set in its block entity, so the
/// window's first open reads it). Its window is closed.
fn boot_shulker_with_stone() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 2 201 0 minecraft:shulker_box[facing=up]");
    srv.cmd("data merge block 2 201 0 {Items:[{id:\"minecraft:stone\",count:1,Slot:0b}]}");
    c.sync(&mut srv, 8);
    (srv, c)
}

const BOX: BlockPos = BlockPos::new(2, 201, 0);

/// The stone count in the overworld box's first slot (0 before the box is first opened).
fn box_stone(srv: &TestServer) -> i32 {
    srv.server.overworld().world.shulker_box(BOX).map(|s| s.items[0].count).unwrap_or(0)
}

fn box_openers(srv: &TestServer) -> i32 {
    srv.server.overworld().world.shulker_box(BOX).map(|s| s.open_count).unwrap_or(-1)
}

#[test]
fn a_shulker_left_open_across_a_dimension_change_closes_in_its_own_level() {
    // The box is in the overworld; the player changes dimension with its window open. `Player.remove` closes the
    // window in the overworld (no packet), the box's opener count drops back, and its contents are not flushed
    // from the Nether side or lost.
    let (mut srv, mut c) = boot_shulker_with_stone();
    c.place(&mut srv, BOX, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the shulker window must open");
    assert_eq!(box_stone(&srv), 1, "the box's stone is read from its block entity on open");

    prepare_nether(&mut srv, 100, 100);
    c.clear_journal();
    go_to_nether(&mut srv, &mut c, Vec3::new(100.5, 200.0, 100.5));

    assert!(player(&srv.server, N).open_menu.is_none(), "the shulker window closes at the dimension change");
    assert!(c.all::<wp::ContainerClose>().is_empty(), "no ContainerClose for the dimension change");
    assert_eq!(box_openers(&srv), 0, "the overworld box's lid closes with its last viewer");
    assert_eq!(box_stone(&srv), 1, "the overworld box keeps its stone");
}

#[test]
fn a_shulker_window_does_not_follow_the_player_into_the_nether() {
    // The window is gone before the Nether arrival, so nothing is written to a shulker there.
    let (mut srv, mut c) = boot_shulker_with_stone();
    c.place(&mut srv, BOX, 1);
    c.sync(&mut srv, 4);
    assert_eq!(box_stone(&srv), 1, "the box's stone is read from its block entity on open");

    prepare_nether(&mut srv, 0, 0);
    go_to_nether(&mut srv, &mut c, Vec3::new(0.5, 200.0, 0.5));
    assert!(player(&srv.server, N).open_menu.is_none(), "the window closes at the dimension change");
    assert_eq!(box_stone(&srv), 1, "the overworld box keeps its stone");
    assert_eq!(box_openers(&srv), 0, "the overworld box's lid closes with its last viewer");
    assert!(
        srv.server.level(NETHER).world.shulker_box(BOX).is_none(),
        "nothing is written to a shulker in the Nether",
    );
}
