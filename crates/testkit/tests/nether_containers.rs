//! Barrel, shulker box and ender chest opened in the Nether: the client gets the
//! same open/close effects as in the overworld.
//!
//! Vanilla anchors: `ShulkerBoxBlockEntity.startOpen`/`stopOpen`
//! (`ShulkerBoxBlockEntity`): the open-count `block_event` (type 1)
//! and the `shulker_box.open`/`close` sound; `EnderChestBlockEntity.startOpen`/
//! `stopOpen`: the `block_event` (type 1, count 1 open / 0 close) and the
//! `ender_chest.open`/`close` sound; `BarrelBlockEntity.onOpen`/`onClose`
//! (`BarrelBlockEntity`): the `open` blockstate write (a block update
//! to the viewers) and the `barrel.open`/`close` sound. The opening player's
//! `useWithoutItem` runs on the level the player stands in.
//!
//! The overworld's copies of these paths read the overworld for the block, the
//! block entity, the lid event and the sound, so a Nether container was not
//! animated and its loot/contents came from the wrong level.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "NetherBox";
const NETHER: LevelId = LevelId(1);

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players.players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

fn sound_name(s: &wp::Sound) -> String {
    match &s.sound {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1).unwrap_or("<unknown>").to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

/// The lid/open-count `block_event` counts (type 1) the client got at `pos`.
fn lid_counts(c: &FakeClient, pos: BlockPos) -> Vec<u8> {
    c.all::<wp::BlockEvent>()
        .iter()
        .filter(|e| e.pos == pos && e.b0 == 1)
        .map(|e| e.b1)
        .collect()
}

/// The sound names the client got, in order.
fn sounds(c: &FakeClient) -> Vec<String> {
    c.all::<wp::Sound>().iter().map(sound_name).collect()
}

/// A survival player in the Nether, standing on a stone floor, empty hand.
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

/// Place `block` at `pos` in the Nether, then right-click it with an empty hand.
fn place_block(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos, block: &str) {
    srv.cmd(&format!(
        "execute in minecraft:the_nether run setblock {} {} {} {block}",
        pos.x, pos.y, pos.z
    ));
    c.sync(srv, 2);
}

#[test]
fn a_nether_barrel_opens_and_closes_with_its_sounds() {
    let (mut srv, mut c) = boot_nether();
    let pos = BlockPos::new(2, 200, 0);
    place_block(&mut srv, &mut c, pos, "minecraft:barrel[facing=up,open=false]");

    c.clear_journal();
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the barrel GUI must open in the nether");
    assert_eq!(
        srv.server.level(NETHER).world.block_state(pos).property("open"),
        Some("true"),
        "the barrel's open blockstate is written in the nether",
    );
    assert!(
        sounds(&c).iter().any(|s| s.contains("barrel.open")),
        "opening sends the barrel open sound, got {:?}",
        sounds(&c),
    );

    c.clear_journal();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    assert_eq!(
        srv.server.level(NETHER).world.block_state(pos).property("open"),
        Some("false"),
        "closing writes the barrel back to closed in the nether",
    );
    assert!(
        sounds(&c).iter().any(|s| s.contains("barrel.close")),
        "closing sends the barrel close sound, got {:?}",
        sounds(&c),
    );
}

#[test]
fn a_nether_shulker_box_animates_its_lid_and_plays_its_sounds() {
    let (mut srv, mut c) = boot_nether();
    let pos = BlockPos::new(2, 200, 0);
    place_block(&mut srv, &mut c, pos, "minecraft:shulker_box[facing=up]");

    c.clear_journal();
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the shulker GUI must open in the nether");
    assert_eq!(lid_counts(&c, pos), vec![1], "opening sends block_event type 1 count 1");
    assert!(
        sounds(&c).iter().any(|s| s.contains("shulker_box.open")),
        "opening sends the shulker open sound, got {:?}",
        sounds(&c),
    );

    c.clear_journal();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    assert_eq!(lid_counts(&c, pos), vec![0], "closing sends block_event type 1 count 0");
    assert!(
        sounds(&c).iter().any(|s| s.contains("shulker_box.close")),
        "closing sends the shulker close sound, got {:?}",
        sounds(&c),
    );
}

#[test]
fn a_nether_ender_chest_animates_its_lid_and_plays_its_sounds() {
    let (mut srv, mut c) = boot_nether();
    let pos = BlockPos::new(2, 200, 0);
    place_block(&mut srv, &mut c, pos, "minecraft:ender_chest[facing=north,waterlogged=false]");

    c.clear_journal();
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the ender chest GUI must open in the nether");
    // The five-tick `recheckOpeners` repeats `openerCountChanged` with the unchanged count.
    let opened = lid_counts(&c, pos);
    assert!(!opened.is_empty(), "opening sends block_event type 1 count 1");
    assert!(opened.iter().all(|n| *n == 1), "every opening lid event carries 1: {opened:?}");
    assert!(
        sounds(&c).iter().any(|s| s.contains("ender_chest.open")),
        "opening sends the ender chest open sound, got {:?}",
        sounds(&c),
    );

    c.clear_journal();
    c.close_menu(&mut srv);
    c.sync(&mut srv, 4);
    assert_eq!(lid_counts(&c, pos), vec![0], "closing sends block_event type 1 count 0");
    assert!(
        sounds(&c).iter().any(|s| s.contains("ender_chest.close")),
        "closing sends the ender chest close sound, got {:?}",
        sounds(&c),
    );
}

#[test]
fn a_nether_loom_opens_its_menu() {
    // `open_simple_workstation` checked the block in the overworld, so a loom
    // placed in the Nether never opened.
    let (mut srv, mut c) = boot_nether();
    let pos = BlockPos::new(2, 200, 0);
    place_block(&mut srv, &mut c, pos, "minecraft:loom[facing=north]");
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert!(c.open_id != 0, "the loom GUI must open in the nether");
}
