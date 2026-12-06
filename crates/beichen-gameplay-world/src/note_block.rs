//! Note block host — `NoteBlock.useWithoutItem` (`NoteBlock`),
//! `NoteBlock.attack`, `playNote` and `triggerEvent`
//! . The instrument model lives in `beichen_world::note_block`.
//!
//! The block event runs its BE-less `triggerEvent` half here (the note sound at the
//! block centre, `SoundSource.RECORDS`, volume 3, the tuned pitch) and the
//! `ClientboundBlockEventPacket` goes to the chunk's trackers, the same split the
//! containers use. `NOTE_BLOCK_PLAY` is posted with the player as the source
//! (`level.gameEvent(source, …)`), which is what the allay's and the sculk
//! sensors' listeners hear.
//!
//! Documented omission: `Stats.TUNE_NOTEBLOCK` / `Stats.PLAY_NOTEBLOCK` — the port
//! has no statistics store.

use crate::host::WorldOps as _;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::note_block as nb;
use beichen_state::misc_state::SoundSource;
use beichen_world::LevelAccess as _;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};

use beichen_state::level::LevelId;

const NOTE_BLOCK: &str = "minecraft:note_block";
/// `NoteBlock.NOTE` is `IntegerProperty.create("note", 0, 24)`.
const NOTE_COUNT: i32 = 25;
/// `NoteBlock.NOTE_VOLUME` (`NoteBlock`).
const NOTE_VOLUME: f32 = 3.0;
/// `SoundSource.RECORDS` ordinal (`SoundSource`).
const SOUND_SOURCE_RECORDS: SoundSource = SoundSource::Records;

/// Whether `name` is the note block.
pub fn is_note_block(name: &str) -> bool {
    name == NOTE_BLOCK
}

/// `NoteBlock.useWithoutItem` (`NoteBlock`): the note cycles 0→24→0
/// (`state.cycle(NOTE)`, `setBlock` flags 3), the note plays, and the click is
/// consumed. Returns false when `pos` is not a note block.
pub fn use_without_item(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    let level = server.player_level(player_id);
    let state = server.level(level).world.block_state(pos);
    if !is_note_block(state.block().name()) {
        return false;
    }
    let note = note_of(state);
    let next = beichen_world::blocks::set(state, "note", &((note + 1) % NOTE_COUNT).to_string());
    let flags = beichen_world::update::flags::UPDATE_NEIGHBORS | beichen_world::update::flags::UPDATE_CLIENTS;
    server.level_ctx(level).set_block(pos, next, flags);
    play_note(server, level, Some(player_id), next, pos);
    true
}

/// `NoteBlock.attack` (`NoteBlock`): a survival left-click plays the
/// note without cycling it. The caller has already ruled out creative.
pub fn attack(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let level = server.player_level(player_id);
    let state = server.level(level).world.block_state(pos);
    if is_note_block(state.block().name()) {
        play_note(server, level, Some(player_id), state, pos);
    }
}

/// `NoteBlock.playNote` (`NoteBlock`): only an instrument that works
/// above the block, or an empty cell above it, plays. Then `blockEvent(pos, this,
/// 0, 0)` and `gameEvent(source, NOTE_BLOCK_PLAY, pos)`.
fn play_note(server: &mut beichen_state::ServerState, level: LevelId, source: Option<i32>, state: BlockState, pos: BlockPos) {
    let above = server.level(level).world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z));
    if !(nb::works_above_note_block(nb::note_instrument(state)) || above.is_air()) {
        return;
    }
    trigger_event(server, level, state, pos);
    crate::containers::broadcast_block_event(server, level, pos, 0, 0, state.block());
    server
        .level_ctx(level)
        .game_event_at(GameEvent::NOTE_BLOCK_PLAY, pos, GameEventCtx::of_source(source));
}

/// `NoteBlock.triggerEvent` (`NoteBlock`): the tuned pitch for
/// `BASE_BLOCK` instruments (`pitch = 1` otherwise), the instrument's sound at
/// `SoundSource.RECORDS` volume 3. A custom-head sound is `None` (module docs).
fn trigger_event(server: &beichen_state::ServerState, level: LevelId, state: BlockState, pos: BlockPos) {
    let instrument = nb::note_instrument(state);
    let Some(sound) = nb::sound_event(instrument) else { return };
    let pitch = if nb::is_tunable(instrument) { nb::pitch_from_note(note_of(state)) } else { 1.0 };
    crate::entities::broadcast_sound(
        server,
        level,
        sound,
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SOUND_SOURCE_RECORDS,
        NOTE_VOLUME,
        pitch,
    );
}

/// The `NOTE` property (`0..=24`).
fn note_of(state: BlockState) -> i32 {
    state.property("note").and_then(|n| n.parse::<i32>().ok()).unwrap_or(0)
}
