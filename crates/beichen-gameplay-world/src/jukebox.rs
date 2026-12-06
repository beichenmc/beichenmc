//! Jukebox host — `JukeboxBlock` + `JukeboxBlockEntity` + `JukeboxSongPlayer`.
//!
//! The item slot, song timer and NBT shape live in `beichen_world::jukebox`.
//! This module owns the side effects those classes need from the host: the
//! `HAS_RECORD` block-state write, the 1010/1011 level events, the popped
//! `ItemEntity`, the neighbour pulse and the song timer's per-tick pass.
//!
//! Port-wide omissions (the beehive convention): the `Stats.PLAY_RECORD`
//! award, `setPlacedBy`'s `BLOCK_ENTITY_DATA` record restore
//! (`JukeboxBlock` — no BlockItem block-entity-data
//! placement seam) and every redstone output (`isSignalSource`/`ownSignal`,
//! `JukeboxBlock`, `hasAnalogOutputSignal`/
//! `getAnalogOutputSignal`, plus
//! `Containers.updateNeighboursAfterDestroy`) — the port has no
//! comparator or weak-power system.

use beichen_world::LevelAccess as _;
use crate::host::WorldOps as _;
use beichen_world::jukebox::{self as jb, Fx, SetItemFx};
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use beichen_state::level::LevelId;

fn is_jukebox(name: &str) -> bool {
    name == "minecraft:jukebox"
}

/// `JukeboxBlockEntity.onSongChanged`: the neighbour pulse
/// (`updateNeighborsAt` — comparators react in vanilla; unmodelled here)
/// plus `setChanged`.
fn on_song_changed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    let block = state.block();
    beichen_world::behavior::update_neighbors_at(ctx, pos, block);
}

/// The level-event half of a [`Fx`] (`JukeboxSongPlayer.play`,
/// and `.stop`): 1010 with the song's registry id, 1011 on stop,
/// plus the `JUKEBOX_STOP_PLAY` game event (`JukeboxSongPlayer`,
/// `Context.of(blockState)`).
fn apply_fx(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState, fx: Fx) {
    if let Some(song_id) = fx.play_event {
        // `level.levelEvent(null, 1010, blockPos, songId)`
        // (`JukeboxSongPlayer`).
        ctx.broadcast_level_event_at(1010, pos, song_id as i32);
    }
    if fx.stop_event {
        // `level.gameEvent(JUKEBOX_STOP_PLAY, blockPos, Context.of(state))`
        // (`JukeboxSongPlayer`).
        ctx.game_event_at(
            beichen_world::game_event::GameEvent::JUKEBOX_STOP_PLAY,
            pos,
            beichen_world::game_event::GameEventCtx::of_state(Some(state)),
        );
        // `level.levelEvent(1011, blockPos, 0)` (`JukeboxSongPlayer`).
        ctx.broadcast_level_event_at(1011, pos, 0);
    }
}

/// Apply a [`SetItemFx`] (`JukeboxBlockEntity.setTheItem`): the
/// `HAS_RECORD` write (`notifyItemChangedInJukebox`), the song
/// events and the `onSongChanged` pulse both song paths end with.
fn apply_set_item(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, mut state: BlockState, fx: SetItemFx) {
    // `JukeboxBlockEntity`:
    // do not rewrite the section or emit BLOCK_CHANGE when the cached
    // jukebox state has already been replaced.
    if ctx.get_block(pos) == state {
        state = beichen_world::blocks::set(state, "has_record", if fx.has_record { "true" } else { "false" });
        ctx.set_block(pos, state, beichen_world::update::flags::UPDATE_CLIENTS);
        ctx.game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_CHANGE,
            pos,
            beichen_world::game_event::GameEventCtx::of_state(Some(state)),
        );
    }
    apply_fx(ctx, pos, state, fx.play);
    apply_fx(ctx, pos, state, fx.stop);
    // `BlockEntity.setChanged` (`BlockEntity`) pulses
    // comparators using the block entity's cached state.
    beichen_world::behavior::update_neighbour_for_output_signal(ctx, pos, state.block());
    if fx.play.play_event.is_some() || fx.stop.stop_event {
        on_song_changed(ctx, pos, state);
    }
}

/// `JukeboxBlockEntity.setTheItem` at the host: swap the record
/// slot and apply the state write + song events.
pub fn set_the_item(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, item: ItemStack) {
    let state = ctx.get_block(pos);
    let Some(j) = ctx.world_mut().jukebox_mut(pos) else {
        return;
    };
    let fx = j.set_the_item(item);
    apply_set_item(ctx, pos, state, fx);
}

/// `JukeboxBlockEntity.popOutTheItem`: take the record out of the
/// slot, drop it as an `ItemEntity` at `pos + (0.5, 1.01, 0.5)` jittered by
/// `offsetRandomXZ(random, 0.7F)` (`Vec3`) with the default
/// pickup delay, and pulse the neighbours. Returns true when a record was
/// popped.
fn pop_out_the_item(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) -> bool {
    let popped = {
        let Some(j) = ctx.world_mut().jukebox_mut(pos) else {
            return false;
        };
        j.pop_out_the_item()
    };
    let Some((stack, fx)) = popped else {
        return false;
    };
    apply_set_item(ctx, pos, state, fx);
    let (jx, jz) = {
        let mut rng = ctx.game_rng();
        ((rng.next_f32() - 0.5) * 0.7, (rng.next_f32() - 0.5) * 0.7)
    };
    beichen_world::spawn::request_item_entity(
        ctx,
        Vec3::new(pos.x as f64 + 0.5 + jx as f64, pos.y as f64 + 1.01, pos.z as f64 + 0.5 + jz as f64),
        Vec3::ZERO,
        stack,
    );
    // `popOutTheItem`'s closing `onSongChanged`.
    on_song_changed(ctx, pos, state);
    true
}

/// `JukeboxBlock.useItemOn` (`JukeboxBlock`) +
/// `JukeboxPlayable.tryInsertIntoJukebox` (`JukeboxPlayable`):
/// a loaded jukebox is `TRY_WITH_EMPTY_HAND`, which re-enters as
/// `useWithoutItem` and pops the record; otherwise a
/// `minecraft:jukebox_playable` stack is consumed one deep
/// (`consumeAndReturn(1, player)`, — the creative-gated shrink) and
/// inserted. Anything else falls through (`TRY_WITH_EMPTY_HAND`).
pub fn use_jukebox(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> bool {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    if !is_jukebox(state.block().name()) {
        return false;
    }
    if state.property("has_record") == Some("true") {
        // `useItemOn` → `TRY_WITH_EMPTY_HAND` collapses into the
        // `useWithoutItem` eject.
        return pop_out_the_item(&mut server.level_ctx(level), pos, state);
    }
    // The typed `DataComponent` patch has no `jukebox_playable` variant, so
    // the song check reads the item's default components
    // (`JukeboxSong.fromStack`, `JukeboxSong`).
    if jb::song_of_item(stack.item).is_none() {
        return false;
    }
    let inserted = ItemStack {
        item: stack.item,
        count: 1,
        patch: stack.patch.clone(),
    };
    // `toInsert.consumeAndReturn(1, player)` (`JukeboxPlayable`).
    crate::items::consume_one(server, eid, hand);
    set_the_item(&mut server.level_ctx(level), pos, inserted);
    // `awardStat(PLAY_RECORD)` (`JukeboxPlayable`) has no system in
    // this port (the `gameEvent(BLOCK_CHANGE)` rides `set_the_item`
    // → `notifyItemChangedInJukebox`).
    true
}

/// `JukeboxBlock.useWithoutItem` (`JukeboxBlock`) — the empty-hand
/// eject.
pub fn eject_record(server: &mut beichen_state::ServerState, eid: i32, pos: BlockPos) -> bool {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    if !is_jukebox(state.block().name()) || state.property("has_record") != Some("true") {
        return false;
    }
    pop_out_the_item(&mut server.level_ctx(level), pos, state)
}

/// `JukeboxBlockEntity`:
/// eject the record while the old block entity is still accessible.
pub fn pre_remove_side_effects(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    if is_jukebox(state.block().name()) {
        pop_out_the_item(ctx, pos, state);
    }
}

/// `JukeboxBlockEntity`:
/// broadcast the stop when the block entity is removed, even if ejection was skipped.
pub fn on_removed(ctx: &mut crate::level_ctx::LevelCtx<'_>, pos: BlockPos, state: BlockState) {
    ctx.game_event_at(
        beichen_world::game_event::GameEvent::JUKEBOX_STOP_PLAY,
        pos,
        beichen_world::game_event::GameEventCtx::of_state(Some(state)),
    );
    ctx.broadcast_level_event_at(1011, pos, 0);
}

/// `Level.tickBlockEntities` for jukeboxes — the `BLOCK_ENTITIES` phase
/// (`JukeboxBlock.getTicker`, `JukeboxBlock`, arms
/// `JukeboxBlockEntity.tick`, while `HAS_RECORD`; here the song
/// timer's `isPlaying` gate covers it). `JukeboxSongPlayer.tick`
/// : a finished song (`JukeboxSong.hasFinished`,
/// `JukeboxSong`) stops with 1011; every
/// `PLAY_EVENT_INTERVAL_TICKS` (20) the NOTE particles pulse; the timer
/// advances one per tick.
pub fn tick(server: &mut beichen_state::ServerState) {
    for i in 0..server.worlds().levels.len() {
        let id = server.worlds().levels[i].id;
        // `ServerLevel.tick`'s `emptyTime < 300` gate, as the other BE hosts.
        if !server.worlds().levels[i].entities_tick() {
            continue;
        }
        let mut jukeboxes = std::mem::take(&mut server.worlds_mut().levels[i].world.jukeboxes);
        for (pos, j) in jukeboxes.iter_mut() {
            if !server.worlds().levels[i].world.should_tick_block_entity_at(*pos) {
                continue;
            }
            if !j.player.is_playing() {
                continue;
            }
            let fx = j.player.tick();
            if let Some(song_id) = fx.play_event {
                server.broadcast_level_event_at(id, 1010, *pos, song_id as i32);
            }
            if fx.stop_event {
                server.broadcast_level_event_at(id, 1011, *pos, 0);
                server.mob_block_event(crate::host::MobBlockEvent::AllayJukeboxEvent {
                    level: id,
                    pos: *pos,
                    playing: false,
                });
            }
            if fx.music_particles {
                // `JukeboxSongPlayer.tick`'s 20-tick pulse
                // (`shouldEmitJukeboxPlayingEvent`) fires
                // `gameEvent(JUKEBOX_PLAY, blockPos, Context.of(state))`
                //  alongside the NOTE particles.
                let state = server.worlds().levels[i].world.block_state(*pos);
                use beichen_world::LevelAccess as _;
                server.level_ctx(id).game_event_at(
                    beichen_world::game_event::GameEvent::JUKEBOX_PLAY,
                    *pos,
                    beichen_world::game_event::GameEventCtx::of_state(Some(state)),
                );
                server.mob_block_event(crate::host::MobBlockEvent::AllayJukeboxEvent {
                    level: id,
                    pos: *pos,
                    playing: true,
                });
                spawn_music_particles(server, id, *pos);
            }
            if fx.stop_event {
                // `stop` ends with `notifyChange`.
                let state = server.worlds().levels[i].world.block_state(*pos);
                on_song_changed(&mut server.level_ctx(id), *pos, state);
            }
        }
        server.worlds_mut().levels[i].world.jukeboxes = jukeboxes;
    }
}

/// `JukeboxSongPlayer.spawnMusicParticles`: one NOTE particle at
/// the block's bottom centre plus `(0, 1.2, 0)`, its "colour" drawn from
/// `random.nextInt(4) / 24.0F` through the vanilla argument order
/// (`sendParticles(NOTE, x, y, z, 0, randomColor, 0.0, 0.0, 1.0)`).
fn spawn_music_particles(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let color = server.game_rng().next_int(4) as f64 / 24.0;
    beichen_combat::fishing::send_particles(
        server,
        level,
        "minecraft:note",
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 1.2000000476837158, pos.z as f64 + 0.5),
        0,
        Vec3::new(color, 0.0, 0.0),
        1.0,
    );
}
