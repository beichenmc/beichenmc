//! Note block gameplay (`NoteBlock`): a click cycles the note (0→24→0) and plays
//! it; a survival left-click plays it without cycling; the instrument is taken from
//! the block below (`setInstrument`); every play is a `ClientboundBlockEventPacket`
//! plus a RECORDS-source sound at the tuned pitch.
//!
//! Vanilla: `NoteBlock.useWithoutItem` (`NoteBlock`), `attack`
//! `playNote`, `triggerEvent`,
//! `setInstrument`, `getPitchFromNote`.

use beichen_server::gameplay::blocks::{self, action};
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "NoteT";
const NOTE: BlockPos = BlockPos::new(2, 201, 0);
/// `SoundSource.RECORDS` ordinal.
const RECORDS: i32 = 2;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv.wait_client_loaded(N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn note_at(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("note")
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no note property at {pos:?}"))
}

fn instrument_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server
        .overworld()
        .world
        .block_state(pos)
        .property("instrument")
        .unwrap_or_else(|| panic!("no instrument property at {pos:?}"))
        .to_string()
}

/// `NoteBlock.getPitchFromNote`: `2^((note-12)/12)`, as the `f32` the sound carries.
fn pitch(note: i32) -> f32 {
    (2.0f64).powf((note as f64 - 12.0) / 12.0) as f32
}

/// Right-click `pos` with whatever the player holds (`NoteBlock.useWithoutItem` via the
/// production `use_item_on` dispatch; the cake and beehive tests use the same path).
fn use_at(srv: &mut TestServer, pos: BlockPos) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos,
            direction: 1,
            cursor: Vec3::new(0.5, 1.0, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
}

/// The note sounds the client received for this click, as `(pitch, source)` pairs.
fn note_sounds(c: &FakeClient) -> Vec<(f32, i32)> {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.source == RECORDS)
        .map(|s| (s.pitch, s.source))
        .collect()
}

#[test]
fn clicking_cycles_the_note_and_plays_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:note_block");
    c.sync(&mut srv, 2);
    assert_eq!(note_at(&srv, NOTE), 0, "a fresh note block starts at note 0");

    use_at(&mut srv, NOTE);
    assert_eq!(note_at(&srv, NOTE), 1, "the first click cycles to note 1");
    c.barrier(&mut srv);
    let sounds = note_sounds(&c);
    assert_eq!(sounds.len(), 1, "one click, one note sound: {sounds:?}");
    assert!(
        (sounds[0].0 - pitch(1)).abs() < 1e-6,
        "the note plays at pitch(1) = {}: got {}",
        pitch(1),
        sounds[0].0
    );
    let events = c.all::<wp::BlockEvent>();
    assert!(
        events.iter().any(|e| e.pos == NOTE && e.b0 == 0 && e.b1 == 0),
        "the note sends block event (0, 0) at its cell"
    );
}

#[test]
fn a_vanished_note_block_click_hides_both_the_sound_and_the_client_trigger() {
    let (mut srv, mut player) = boot();
    let mut watcher = FakeClient::connect(&mut srv, "NoteWatcher");
    srv.tp("NoteWatcher", 4.5, 201.0, 0.5);
    srv.cmd("setblock 2 201 0 minecraft:note_block");
    watcher.barrier(&mut srv);
    watcher.clear_journal();
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.server.set_hidden_by_default(uuid, true);
    srv.player_mut("NoteWatcher").hidden_entities.insert(eid);

    let note_event = |c: &FakeClient| c.all::<wp::BlockEvent>().iter().any(|e| e.pos == NOTE);
    player.place(&mut srv, NOTE, 1);
    player.until(&mut srv, "the player sees the note trigger", 100, note_event);
    watcher.barrier(&mut srv);
    assert!(note_sounds(&watcher).is_empty() && !note_event(&watcher));

    srv.server.set_hidden_by_default(uuid, false);
    srv.player_mut("NoteWatcher").hidden_entities.remove(&eid);
    player.place(&mut srv, NOTE, 1);
    watcher.until(&mut srv, "both note signals after unvanish", 100, |c| note_event(c) && !note_sounds(c).is_empty());
}

#[test]
fn the_note_wraps_from_24_back_to_0() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:note_block[note=24]");
    c.sync(&mut srv, 2);
    use_at(&mut srv, NOTE);
    assert_eq!(note_at(&srv, NOTE), 0, "note 24 cycles back to 0");
    c.barrier(&mut srv);
    let sounds = note_sounds(&c);
    assert_eq!(sounds.len(), 1, "the wrapped note still plays: {sounds:?}");
    assert!((sounds[0].0 - pitch(0)).abs() < 1e-6, "pitch(0) = {}: got {}", pitch(0), sounds[0].0);
}

#[test]
fn a_survival_left_click_plays_the_note_without_cycling_it() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:note_block[note=5]");
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    blocks::handle_player_action(&mut srv.server, eid, action::START_DESTROY_BLOCK, NOTE, 1, 1);
    assert_eq!(note_at(&srv, NOTE), 5, "attack does not cycle the note");
    c.barrier(&mut srv);
    let sounds = note_sounds(&c);
    assert_eq!(sounds.len(), 1, "the left-click plays once: {sounds:?}");
    assert!((sounds[0].0 - pitch(5)).abs() < 1e-6, "pitch(5) = {}: got {}", pitch(5), sounds[0].0);
}

#[test]
fn the_instrument_comes_from_the_block_below() {
    let (mut srv, mut c) = boot();
    // Gold block: `Blocks.GOLD_BLOCK` uses `NoteBlockInstrument.BELL` (`Blocks`).
    srv.cmd("setblock 2 201 0 minecraft:gold_block");
    c.sync(&mut srv, 2);
    srv.give(N, "note_block", 1);
    c.hold(&mut srv, "note_block");
    c.place_at(&mut srv, BlockPos::new(2, 201, 0), 1, Vec3::new(0.5, 1.0, 0.5));
    c.sync(&mut srv, 3);
    let placed = BlockPos::new(2, 202, 0);
    assert_eq!(
        srv.server.overworld().world.block_state(placed).block().name(),
        "minecraft:note_block",
        "the note block is placed on the gold block"
    );
    assert_eq!(instrument_at(&srv, placed), "bell", "the note takes the bell from the block below");
}

#[test]
fn a_mob_head_above_the_note_block_sets_its_instrument() {
    let (mut srv, mut c) = boot();
    // `NoteBlock.setInstrument` (`NoteBlock`): an instrument that works above the
    // block wins over the block below. A zombie head is `NoteBlockInstrument.ZOMBIE`.
    srv.cmd("setblock 2 202 0 minecraft:zombie_head");
    c.sync(&mut srv, 2);
    srv.give(N, "note_block", 1);
    c.hold(&mut srv, "note_block");
    // Click the top face of the floor cell below the note's cell.
    c.place_at(&mut srv, BlockPos::new(2, 200, 0), 1, Vec3::new(0.5, 1.0, 0.5));
    c.sync(&mut srv, 3);
    assert_eq!(
        srv.server.overworld().world.block_state(NOTE).block().name(),
        "minecraft:note_block",
        "the note block is placed on the floor below the head"
    );
    assert_eq!(instrument_at(&srv, NOTE), "zombie", "the head above sets the instrument");
}

#[test]
fn a_mob_head_right_clicked_on_a_note_block_lands_on_top() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 2 201 0 minecraft:note_block");
    c.sync(&mut srv, 2);
    srv.give(N, "zombie_head", 1);
    c.hold(&mut srv, "zombie_head");
    // Click the note block's UP face: `NoteBlock.useItemOn` (`NoteBlock`) PASSes a
    // `#noteblock_top_instruments` stack into the placement path instead of tuning the note.
    c.place_at(&mut srv, NOTE, 1, Vec3::new(0.5, 1.0, 0.5));
    c.sync(&mut srv, 3);
    assert_eq!(
        srv.server
            .overworld()
            .world
            .block_state(BlockPos::new(2, 202, 0))
            .block()
            .name(),
        "minecraft:zombie_head",
        "the head is placed on top of the note block"
    );
    assert_eq!(note_at(&srv, NOTE), 0, "the click placed the head instead of tuning the note");
}
