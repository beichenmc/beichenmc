//! Redstone signal reads (26.3 `SignalGetter` defaults plus the per-block
//! `getSignal` / `getDirectSignal` / `ownSignal` overrides they consume), and
//! the `neighborChanged` arms that only read a signal (note block, dispenser,
//! door, trapdoor, fence gate).
//!
//! The redstone wire is ported in `redstone_wire.rs` (block state) and
//! `redstone_wire_power.rs` (evaluator and neighbour hooks). The repeater and
//! the comparator are ported in `diode.rs` and `comparator.rs`, the observer in
//! `observer.rs`, and the torches in `torch.rs`. The tripwire hook's
//! `getDirectSignal` override is the `tripwire_hook` arm of `direct_of`. The
//! daylight detector's toggle and `updateSignalStrength` are
//! `daylight_use_without_item` and `daylight_update_signal_strength`; its block
//! entity list and ticker are in `daylight_detector.rs`.

use super::connect::offset;
use super::redstone_wire;
use super::{dir, prop, set};
use crate::access::{LevelAccess, ShapeContext};
use crate::game_event::{GameEvent, GameEventCtx};
use crate::environment::day_float;
use crate::update::EntityId;
use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::Tag;
use mc_worldgen::mth;

/// `SignalGetter.getDirectSignalTo` (SignalGetter-...): the strongest
/// direct source touching `pos`, scanned DOWN, UP, NORTH, SOUTH, WEST, EAST.
fn direct_signal_to(world: &impl ShapeContext, pos: BlockPos, should_signal: bool) -> i32 {
    let mut result = 0;
    for d in dir::ALL {
        result = result.max(direct_signal(world, offset(pos, d), d, should_signal));
        if result >= 15 {
            return result;
        }
    }
    result
}

/// `SignalGetter.getDirectSignal` (SignalGetter).
pub(super) fn direct_signal(world: &impl ShapeContext, pos: BlockPos, d: u8, should_signal: bool) -> i32 {
    direct_of(world, pos, world.get_block(pos), d, should_signal)
}

/// `SignalGetter.getSignal` (SignalGetter): a redstone conductor
/// (`isRedstoneConductor`, SignalGetter) also takes the strongest
/// direct source touching it.
pub fn signal(world: &impl ShapeContext, pos: BlockPos, d: u8) -> i32 {
    signal_at(world, pos, d, true)
}

/// `SignalGetter.getSignal` with the wire's `shouldSignal` threaded explicitly.
fn signal_at(world: &impl ShapeContext, pos: BlockPos, d: u8, should_signal: bool) -> i32 {
    let state = world.get_block(pos);
    let s = signal_of(world, pos, state, d, should_signal);
    if state.physics().is_redstone_conductor {
        s.max(direct_signal_to(world, pos, should_signal))
    } else {
        s
    }
}

/// `SignalGetter.getBestNeighborSignal` (SignalGetter). `should_signal`
/// false is `RedstoneWireBlock.getBlockSignal` (RedstoneWireBlock), which
/// `RedstoneWireEvaluator.getBlockSignal` (`RedstoneWireEvaluator`) delegates to.
pub(super) fn best_neighbor_signal(world: &impl ShapeContext, pos: BlockPos, should_signal: bool) -> i32 {
    let mut best = 0;
    for d in dir::ALL {
        let s = signal_at(world, offset(pos, d), d, should_signal);
        if s >= 15 {
            return 15;
        }
        best = best.max(s);
    }
    best
}

/// `SignalGetter.hasNeighborSignal` (SignalGetter).
pub fn has_neighbor_signal(world: &impl ShapeContext, pos: BlockPos) -> bool {
    dir::ALL.iter().any(|&d| signal(world, offset(pos, d), d) > 0)
}

/// `SignalGetter.getBestOwnOrNeighbourSignal` (SignalGetter): the
/// strongest of the neighbour signal and the block's own signal (only when the
/// block is a signal source, `Block.isSignalSource`).
pub fn best_own_or_neighbour_signal(world: &impl ShapeContext, pos: BlockPos) -> i32 {
    let state = world.get_block(pos);
    let own = if super::redstone_wire::is_signal_source(state) { own_signal(state) } else { 0 };
    best_neighbor_signal(world, pos, true).max(own)
}

/// `BlockState.getSignal(level, pos, direction)`: the per-block override, or
/// the `BlockBehaviour.getSignal` default (`ownSignal`, BlockBehaviour).
#[inline(always)]
fn signal_of(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    signal_of_dyn(world, pos, state, d, should_signal)
}

#[inline(never)]
fn signal_of_dyn(world: &dyn ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    let world = &crate::access::ReadShape::new(world);
    match state.block().name() {
        // RedstoneTorchBlock.getSignal (RedstoneTorchBlock).
        "minecraft:redstone_torch" => {
            if d != dir::UP {
                own_signal(state)
            } else {
                0
            }
        }
        // RedstoneWallTorchBlock.getSignal (RedstoneWallTorchBlock).
        "minecraft:redstone_wall_torch" => {
            if facing(state) != Some(d) {
                own_signal(state)
            } else {
                0
            }
        }
        // DiodeBlock.getSignal (DiodeBlock); ObserverBlock.getSignal
        // (ObserverBlock).
        "minecraft:repeater" | "minecraft:observer" => {
            if facing(state) == Some(d) {
                own_signal(state)
            } else {
                0
            }
        }
        // DiodeBlock.getSignal (DiodeBlock) over the comparator's stored
        // output (ComparatorBlock).
        "minecraft:comparator" => {
            if facing(state) == Some(d) {
                super::comparator::own_signal(world, pos, state)
            } else {
                0
            }
        }
        // RedstoneWireBlock.getSignal (RedstoneWireBlock).
        "minecraft:redstone_wire" => redstone_wire::get_signal(world, pos, state, d, should_signal),
        // CalibratedSculkSensorBlock.getSignal (CalibratedSculkSensorBlock): `direction != FACING ? ownSignal : 0`.
        "minecraft:calibrated_sculk_sensor" => {
            if facing(state) == Some(d) {
                0
            } else {
                own_signal(state)
            }
        }
        // TrappedChestBlock.ownSignal (TrappedChestBlock): the open count of the chest, clamped to 15.
        "minecraft:trapped_chest" => world.chest_open_count(pos).clamp(0, 15),
        // JukeboxBlock.ownSignal (JukeboxBlock): 15 while the jukebox's song player is playing, in every direction.
        "minecraft:jukebox" => {
            if world.jukebox_playing(pos) {
                15
            } else {
                0
            }
        }
        _ => own_signal(state),
    }
}

/// `BlockState.getDirectSignal` overrides (26.3). Defaults to 0
/// (BlockBehaviour).
#[inline(always)]
fn direct_of(world: &impl ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    direct_of_dyn(world, pos, state, d, should_signal)
}

#[inline(never)]
fn direct_of_dyn(world: &dyn ShapeContext, pos: BlockPos, state: BlockState, d: u8, should_signal: bool) -> i32 {
    let world = &crate::access::ReadShape::new(world);
    let name = state.block().name();
    // SculkSensorBlock.getDirectSignal (SculkSensorBlock): the state's own signal, upward only. The calibrated
    // sensor inherits it and its getSignal applies, so the facing face gives nothing (signal_of).
    if matches!(name, "minecraft:sculk_sensor" | "minecraft:calibrated_sculk_sensor") {
        return if d == dir::UP { signal_of(world, pos, state, dir::UP, should_signal) } else { 0 };
    }
    // TrappedChestBlock.getDirectSignal (TrappedChestBlock): the own signal, upward only.
    if name == "minecraft:trapped_chest" {
        return if d == dir::UP { world.chest_open_count(pos).clamp(0, 15) } else { 0 };
    }
    // LightningRodBlock.getDirectSignal (LightningRodBlock): 15 while powered, toward the rod's FACING only.
    if name.ends_with("lightning_rod") {
        return if prop(state, "powered") == Some("true") && facing(state) == Some(d) { 15 } else { 0 };
    }
    // LecternBlock.getDirectSignal (LecternBlock): the POWERED signal, upward only.
    if name == "minecraft:lectern" {
        return if d == dir::UP && prop(state, "powered") == Some("true") { 15 } else { 0 };
    }
    // DetectorRailBlock.getDirectSignal (DetectorRailBlock): 15 toward UP while powered, so the block below a
    // powered rail conducts the signal (SignalGetter.getDirectSignalTo reads the cell above with UP, SignalGetter).
    if name == "minecraft:detector_rail" {
        return if prop(state, "powered") == Some("true") && d == dir::UP { 15 } else { 0 };
    }
    // LeverBlock.getDirectSignal (LeverBlock); ButtonBlock.getDirectSignal
    // (ButtonBlock): powered and pointing at the reader.
    if name == "minecraft:lever" || name.ends_with("_button") {
        return if prop(state, "powered") == Some("true") && connected_dir(state) == d {
            15
        } else {
            0
        };
    }
    // BasePressurePlateBlock.getDirectSignal (BasePressurePlateBlock):
    // only the UP face. Weighted plates end in `_pressure_plate` too.
    if name.ends_with("_pressure_plate") {
        return if d == dir::UP { own_signal(state) } else { 0 };
    }
    match name {
        // RedstoneTorchBlock.getDirectSignal (RedstoneTorchBlock): DOWN only.
        "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" => {
            if d == dir::DOWN {
                signal_of(world, pos, state, d, should_signal)
            } else {
                0
            }
        }
        // DiodeBlock.getDirectSignal (DiodeBlock); ObserverBlock.getDirectSignal
        // (ObserverBlock).
        "minecraft:repeater" | "minecraft:comparator" | "minecraft:observer" => {
            signal_of(world, pos, state, d, should_signal)
        }
        // RedstoneWireBlock.getDirectSignal (RedstoneWireBlock).
        "minecraft:redstone_wire" => redstone_wire::get_signal(world, pos, state, d, should_signal),
        // TripWireHookBlock.getDirectSignal (TripWireHookBlock): 15 on the
        // facing side only, and only while powered.
        "minecraft:tripwire_hook" => {
            if prop(state, "powered") == Some("true") && facing(state) == Some(d) {
                15
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// `BlockBehaviour.ownSignal` overrides (26.3). Lever and button power comes from
/// `direct_of`; the comparator's output is `comparator::own_signal`.
pub fn own_signal(state: BlockState) -> i32 {
    let powered = prop(state, "powered") == Some("true");
    let on = |b: bool| if b { 15 } else { 0 };
    let power = || prop(state, "power").and_then(|v| v.parse().ok()).unwrap_or(0);
    match state.block().name() {
        // PoweredBlock.ownSignal (PoweredBlock).
        "minecraft:redstone_block" => 15,
        // RedstoneTorchBlock.ownSignal (RedstoneTorchBlock).
        "minecraft:redstone_torch" | "minecraft:redstone_wall_torch" => {
            on(prop(state, "lit") == Some("true"))
        }
        // DiodeBlock.ownSignal (DiodeBlock) with the repeater's 15 output
        // (DiodeBlock.getOutputSignal, DiodeBlock).
        "minecraft:repeater" => on(powered),
        // ObserverBlock.ownSignal (ObserverBlock).
        "minecraft:observer" => on(powered),
        // TripWireHookBlock.ownSignal (TripWireHookBlock).
        "minecraft:tripwire_hook" => on(powered),
        // TargetBlock.ownSignal (TargetBlock); DaylightDetectorBlock.ownSignal
        // (DaylightDetectorBlock); RedstoneWireBlock.ownSignal (RedstoneWireBlock).
        // SculkSensorBlock.ownSignal (SculkSensorBlock) and the calibrated subclass: the POWER property,
        // in every direction (the default getSignal is ownSignal, BlockBehaviour).
        "minecraft:target"
        | "minecraft:daylight_detector"
        | "minecraft:redstone_wire"
        | "minecraft:sculk_sensor"
        | "minecraft:calibrated_sculk_sensor" => power(),
        // WeightedPressurePlateBlock.getSignalForState (WeightedPressurePlateBlock).
        n if n.ends_with("_weighted_pressure_plate") => power(),
        // LeverBlock.ownSignal (LeverBlock) and ButtonBlock.ownSignal (ButtonBlock): 15 while
        // powered, in every direction (the default getSignal is ownSignal, BlockBehaviour).
        "minecraft:lever" => on(powered),
        // LecternBlock.ownSignal (LecternBlock): 15 while powered, in every direction.
        "minecraft:lectern" => on(powered),
        // LightningRodBlock.ownSignal (LightningRodBlock): 15 while powered, in every direction. The weathering
        // variants (`WeatheringLightningRodBlock extends LightningRodBlock`) and the waxed ones share it.
        n if n.ends_with("lightning_rod") => on(powered),
        // DetectorRailBlock.ownSignal (DetectorRailBlock): 15 while powered.
        "minecraft:detector_rail" => on(powered),
        n if n.ends_with("_button") => on(powered),
        // PressurePlateBlock.getSignalForState (PressurePlateBlock).
        n if n.ends_with("_pressure_plate") => on(powered),
        _ => 0,
    }
}

/// `FaceAttachedHorizontalDirectionalBlock.getConnectedDirection` (lines 69-75).
fn connected_dir(state: BlockState) -> u8 {
    match prop(state, "face") {
        Some("ceiling") => dir::DOWN,
        Some("floor") => dir::UP,
        _ => facing(state).unwrap_or(dir::NORTH),
    }
}

fn facing(state: BlockState) -> Option<u8> {
    prop(state, "facing").and_then(dir::from_name)
}

/// `LeverBlock.pull` (`LeverBlock`) with a null player, as
/// `LeverBlock.useWithoutItem` calls it on the server (`LeverBlock`): `POWERED` cycles and the state is
/// written (`setBlockAndUpdate`, flags 3), `LeverBlock.updateNeighbours` (`LeverBlock`) notifies the
/// lever's cell and the cell it is attached to, `LeverBlock.playSound` (`LeverBlock`) plays the click to
/// every player (volume 0.3, pitch 0.6 on or 0.5 off), and the game event has no source entity.
pub fn lever_pull(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let powered = prop(state, "powered") != Some("true");
    let after = set(state, "powered", if powered { "true" } else { "false" });
    server.set_block(pos, after, 3);
    let front = dir::opposite(connected_dir(after));
    crate::neighbor::update_neighbors_at(server, pos, state.block());
    crate::neighbor::update_neighbors_at(server, offset(pos, front), state.block());
    server.broadcast_sound_at(pos, "minecraft:block.lever.click", 0.3, if powered { 0.6 } else { 0.5 });
    let event = if powered { GameEvent::BLOCK_ACTIVATE } else { GameEvent::BLOCK_DEACTIVATE };
    server.game_event_at(event, pos, GameEventCtx::of_source(None));
}

/// `RedStoneOreBlock` (`minecraft:redstone_ore`, `minecraft:deepslate_redstone_ore`).
pub fn is_redstone_ore(name: &str) -> bool {
    matches!(name, "minecraft:redstone_ore" | "minecraft:deepslate_redstone_ore")
}

/// `RedStoneOreBlock.interact` (`RedStoneOreBlock`): an unlit ore is
/// written lit (`setBlockAndUpdate`, flags 3). Its particles are client-side and not sent from here. Called from
/// the attack path (`RedStoneOreBlock.attack`), the item-use path (`useItemOn`) and the empty-hand
/// use, which is `useItemOn` with an empty stack.
pub fn ore_interact(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "lit") != Some("true") {
        server.set_block(pos, set(state, "lit", "true"), 3);
    }
}

/// `RedStoneOreBlock.randomTick` (`RedStoneOreBlock`): a lit ore is
/// written unlit (`setBlockAndUpdate`, flags 3).
pub fn ore_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "lit") == Some("true") {
        server.set_block(pos, set(state, "lit", "false"), 3);
    }
}

/// `DaylightDetectorBlock.useWithoutItem` (`DaylightDetectorBlock`) past its `mayBuild` gate, which the server
/// dispatch applies first (the gate's `super.useWithoutItem` is PASS). `INVERTED` cycles and the state is written with
/// flags 2, so no neighbour update runs. `BLOCK_CHANGE` is posted with the clicking player as the source and the
/// new state as the affected state, and the signal is recomputed from the new state.
pub fn daylight_use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, player: EntityId) {
    let next = set(state, "inverted", bool_str(prop(state, "inverted") != Some("true")));
    server.set_block(pos, next, 2);
    server.game_event_at(GameEvent::BLOCK_CHANGE, pos, GameEventCtx::of(Some(player), Some(next)));
    daylight_update_signal_strength(server, pos, next);
}

/// `DaylightDetectorBlock.updateSignalStrength` (`DaylightDetectorBlock`). The brightness is
/// `Level.getEffectiveSkyBrightness` (`LevelReader`): the sky light at the cell minus the weather-aware sky
/// darken, floored at 0. An inverted detector reads `15 - brightness`. Otherwise the brightness is scaled by the
/// cosine of the sun angle (`EnvironmentAttributes.SUN_ANGLE`, degrees), with the angle pulled toward the nearer
/// horizon by 20%, and rounded. `POWER` is written with flags 3 only when it changes.
pub fn daylight_update_signal_strength(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let darken = server.sky_darken();
    let mut target = (server.sky_light_at(pos) - darken).max(0);
    let mut sun_angle = day_float("visual/sun_angle", server.day_time(), 0.0) * 0.017453292;
    if prop(state, "inverted") == Some("true") {
        target = 15 - target;
    } else if target > 0 {
        let offset = if sun_angle < 3.1415927 { 0.0 } else { 6.2831855 };
        sun_angle += (offset - sun_angle) * 0.2;
        target = (target as f32 * mth::cos(f64::from(sun_angle)) + 0.5).floor() as i32;
    }
    let target = target.clamp(0, 15);
    let power = prop(state, "power").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    if power != target {
        server.set_block(pos, set(state, "power", &target.to_string()), 3);
    }
}

/// `TargetBlock.onPlace` (`TargetBlock`): a target placed (block changed) with a
/// stored output and no queued reset tick drops its POWER at flags 18
/// (`UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`).
pub fn target_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let power = prop(state, "power").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    if power <= 0 || server.has_scheduled_block_tick(pos, state.block()) {
        return;
    }
    if let Some(cleared) = state.with_property("power", "0") {
        server.set_block(
            pos,
            cleared,
            crate::update::flags::UPDATE_CLIENTS | crate::update::flags::UPDATE_KNOWN_SHAPE,
        );
    }
}

/// `NoteBlock.neighborChanged` (NoteBlock).
/// `AbstractSkullBlock.neighborChanged` (AbstractSkullBlock): `POWERED` follows the signal at the skull, written
/// with flags 2. Covers the standing and wall heads and skulls (`SkullBlock`, `WallSkullBlock`).
pub fn skull_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal != (prop(state, "powered") == Some("true")) {
        server.set_block(pos, set(state, "powered", bool_str(signal)), 2);
    }
}

pub fn note_block_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    if signal {
        play_note(server, pos, state);
    }
    server.set_block(pos, set(state, "powered", if signal { "true" } else { "false" }), 3);
}

/// `NoteBlock.playNote` (NoteBlock): `blockEvent(pos, this, 0, 0)`
/// when the instrument works above the block or the cell above is air.
fn play_note(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let instrument = prop(state, "instrument").unwrap_or("harp");
    if crate::note_block::works_above_note_block(instrument)
        || server.get_block(offset(pos, dir::UP)).is_air()
    {
        server.queue_block_event(pos, 0, 0, state.block());
        // `level.gameEvent(source, NOTE_BLOCK_PLAY, pos)` (`NoteBlock`);
        // the neighbour path has no source entity.
        server.game_event_at(
            crate::game_event::GameEvent::NOTE_BLOCK_PLAY,
            pos,
            crate::game_event::GameEventCtx::of_source(None),
        );
    }
}

/// `DispenserBlock.neighborChanged` (DispenserBlock). The dropper
/// inherits it.
pub fn dispenser_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let should = has_neighbor_signal(&*server, pos) || has_neighbor_signal(&*server, offset(pos, dir::UP));
    let triggered = prop(state, "triggered") == Some("true");
    if should && !triggered {
        super::schedule_tick(server, pos, state.block(), 4);
        server.set_block(pos, set(state, "triggered", "true"), 2);
    } else if !should && triggered {
        server.set_block(pos, set(state, "triggered", "false"), 2);
    }
}

/// `CrafterBlock.neighborChanged` (`CrafterBlock`): the crafter reads only
/// the signal at its own position (the dispenser also checks UP). A rising edge
/// schedules the 4-tick crafting tick and sets `TRIGGERED`; a falling edge clears
/// `TRIGGERED` and `CRAFTING`. `CrafterBlockEntity.setTriggered` writes the
/// block entity's `triggered` data slot.
pub fn crafter_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let should = has_neighbor_signal(&*server, pos);
    let triggered = prop(state, "triggered") == Some("true");
    if should && !triggered {
        super::schedule_tick(server, pos, state.block(), 4);
        server.set_block(pos, set(state, "triggered", "true"), 2);
        set_crafter_triggered(server, pos, 1);
    } else if !should && triggered {
        server.set_block(pos, set(set(state, "triggered", "false"), "crafting", "false"), 2);
        set_crafter_triggered(server, pos, 0);
    }
}

/// `CrafterBlockEntity.setTriggered` (`CrafterBlockEntity`): the block
/// entity's `triggered` data slot (`CrafterBlockEntity`).
fn set_crafter_triggered(server: &mut impl LevelAccess, pos: BlockPos, value: i32) {
    let mut be = server.world().block_entity(pos).cloned().unwrap_or_default();
    be.insert("triggered", Tag::Int(value));
    server.world_mut().set_block_entity(pos, be);
}

/// `CrafterBlock.tick` → `dispenseFrom` (`CrafterBlock`) for a crafter
/// whose 3x3 grid is empty: `getPotentialResults` returns nothing, so `levelEvent(1050,
/// pos, 0)`. Returns `false` when a slot holds an item, which needs the recipe table and
/// item spawns and therefore goes to the host.
pub fn crafter_tick_empty(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    let items = server.world().block_entity(pos).map(|be| crate::items_nbt::items_from_be(be, 9)).unwrap_or_default();
    if items.iter().any(|s| !s.is_empty()) {
        return false;
    }
    server.broadcast_level_event_at(1050, pos, 0);
    true
}


/// `DispenserBlock.tick` → `dispenseFrom` (`DispenserBlock`) for a dispenser or dropper whose 9 slots are
/// empty: `getRandomSlot` is -1, so `levelEvent(1001, pos, 0)`. Only the dispenser then posts `gameEvent(BLOCK_ACTIVATE,
/// pos, of(blockState))` (`DispenserBlock`); the dropper's branch has no game event (`DropperBlock`).
/// A missing block entity is an empty one here (vanilla's `setBlock` creates it). Returns `false` when a slot holds an
/// item, which dispenses through the host (`DispenseItemBehavior` spawns entities).
pub fn dispenser_tick_empty(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let items = server.world().block_entity(pos).map(|be| crate::items_nbt::items_from_be(be, 9)).unwrap_or_default();
    if items.iter().any(|s| !s.is_empty()) {
        return false;
    }
    server.broadcast_level_event_at(1001, pos, 0);
    if state.block().name() == "minecraft:dispenser" {
        server.game_event_at(GameEvent::BLOCK_ACTIVATE, pos, GameEventCtx::of_state(Some(state)));
    }
    true
}

/// `CopperBulbBlock.checkAndFlip` (`CopperBulbBlock`): when the signal
/// differs from `POWERED`, an unpowered bulb cycles `LIT` and plays its turn-on or
/// turn-off sound (`Level.playSound`, volume and pitch 1.0). `POWERED` takes the signal.
pub fn copper_bulb_check_and_flip(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    let powered = prop(state, "powered") == Some("true");
    if signal == powered {
        return;
    }
    let mut next = state;
    if !powered {
        let lit = prop(state, "lit") != Some("true");
        next = set(state, "lit", bool_str(lit));
        let sound = if lit { "minecraft:block.copper_bulb.turn_on" } else { "minecraft:block.copper_bulb.turn_off" };
        server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    }
    server.set_block(pos, set(next, "powered", bool_str(signal)), 3);
}

/// `DoorBlock.neighborChanged` (DoorBlock): the signal at this half
/// or at the other half drives `POWERED` and `OPEN` together. A notifying door of
/// the same type is ignored (`!defaultBlockState().is(block)`).
pub fn door_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: &str) {
    if source == state.block().name() {
        return;
    }
    let other = if prop(state, "half") == Some("upper") {
        offset(pos, dir::DOWN)
    } else {
        offset(pos, dir::UP)
    };
    let signal = has_neighbor_signal(&*server, pos) || has_neighbor_signal(&*server, other);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    if signal != (prop(state, "open") == Some("true")) {
        let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
        server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).door(signal), 1.0, pitch);
        server.game_event_at(open_close_event(signal), pos, GameEventCtx::of_source(None));
    }
    let next = set(set(state, "powered", bool_str(signal)), "open", bool_str(signal));
    server.set_block(pos, next, 2);
}

/// `TrapDoorBlock.neighborChanged` (TrapDoorBlock). `OPEN` follows the
/// signal; the sound and game event of `playSound` run only when `OPEN`
/// changes. The block is then set with flags 2 and a waterlogged trapdoor reschedules
/// its water tick.
pub fn trapdoor_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = has_neighbor_signal(&*server, pos);
    if signal == (prop(state, "powered") == Some("true")) {
        return;
    }
    let mut next = state;
    if signal != (prop(state, "open") == Some("true")) {
        next = set(state, "open", bool_str(signal));
        let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
        server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).trapdoor(signal), 1.0, pitch);
        server.game_event_at(open_close_event(signal), pos, GameEventCtx::of_source(None));
    }
    server.set_block(pos, set(next, "powered", bool_str(signal)), 2);
    super::waterlogged_retick(server, pos, next);
}

/// `FenceGateBlock.neighborChanged` (FenceGateBlock): `POWERED` and
/// `OPEN` both follow the signal; the sound and game event run only when the old
/// `OPEN` differs from the signal.
pub fn fence_gate_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let power = has_neighbor_signal(&*server, pos);
    if power == (prop(state, "powered") == Some("true")) {
        return;
    }
    let value = bool_str(power);
    server.set_block(pos, set(set(state, "powered", value), "open", value), 2);
    if power != (prop(state, "open") == Some("true")) {
        let pitch = server.world_ticks_mut().random.next_float() * 0.1 + 0.9;
        server.broadcast_sound_at(pos, SoundFamily::of(state.block().name()).fence_gate(power), 1.0, pitch);
        server.game_event_at(open_close_event(power), pos, GameEventCtx::of_source(None));
    }
}

fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn open_close_event(open: bool) -> GameEvent {
    if open { GameEvent::BLOCK_OPEN } else { GameEvent::BLOCK_CLOSE }
}

/// Sound family of a door, trapdoor or fence gate: `BlockSetType` (doors and
/// trapdoors, `BlockSetType`) and `WoodType` (fence gates,
/// `WoodType`) pick the `SoundEvents` id from the wood or metal.
#[derive(Clone, Copy)]
enum SoundFamily {
    Wooden,
    Cherry,
    Bamboo,
    Nether,
    Iron,
    Copper,
}

/// `BlockSetType.doorOpen`/`doorClose` for `block` (`DoorBlock.playSound`,
/// `DoorBlock`) — the same rows the redstone door path plays.
pub fn door_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).door(open)
}

/// `BlockSetType.trapdoorOpen`/`trapdoorClose` (`TrapDoorBlock`).
pub fn trapdoor_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).trapdoor(open)
}

/// `WoodType.fenceGateOpen`/`fenceGateClose` (`FenceGateBlock`).
pub fn fence_gate_sound(block: &str, open: bool) -> &'static str {
    SoundFamily::of(block).fence_gate(open)
}

impl SoundFamily {
    fn of(block: &str) -> Self {
        let name = block.strip_prefix("minecraft:").unwrap_or(block);
        if name.starts_with("iron_") {
            Self::Iron
        } else if name.contains("copper_") {
            Self::Copper
        } else if name.starts_with("cherry_") {
            Self::Cherry
        } else if name.starts_with("bamboo_") {
            Self::Bamboo
        } else if name.starts_with("crimson_") || name.starts_with("warped_") {
            Self::Nether
        } else {
            Self::Wooden
        }
    }

    /// `BlockSetType.doorOpen` / `doorClose`.
    fn door(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden => ("minecraft:block.wooden_door.open", "minecraft:block.wooden_door.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_door.open", "minecraft:block.cherry_wood_door.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_door.open", "minecraft:block.bamboo_wood_door.close"),
            Self::Nether => ("minecraft:block.nether_wood_door.open", "minecraft:block.nether_wood_door.close"),
            Self::Iron => ("minecraft:block.iron_door.open", "minecraft:block.iron_door.close"),
            Self::Copper => ("minecraft:block.copper_door.open", "minecraft:block.copper_door.close"),
        };
        if open { opened } else { closed }
    }

    /// `BlockSetType.trapdoorOpen` / `trapdoorClose`.
    fn trapdoor(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden => ("minecraft:block.wooden_trapdoor.open", "minecraft:block.wooden_trapdoor.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_trapdoor.open", "minecraft:block.cherry_wood_trapdoor.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_trapdoor.open", "minecraft:block.bamboo_wood_trapdoor.close"),
            Self::Nether => ("minecraft:block.nether_wood_trapdoor.open", "minecraft:block.nether_wood_trapdoor.close"),
            Self::Iron => ("minecraft:block.iron_trapdoor.open", "minecraft:block.iron_trapdoor.close"),
            Self::Copper => ("minecraft:block.copper_trapdoor.open", "minecraft:block.copper_trapdoor.close"),
        };
        if open { opened } else { closed }
    }

    /// `WoodType.fenceGateOpen` / `fenceGateClose`. No iron or copper fence gate
    /// exists, so only the wood families reach the gate rows.
    fn fence_gate(self, open: bool) -> &'static str {
        let (opened, closed) = match self {
            Self::Wooden | Self::Iron | Self::Copper => ("minecraft:block.fence_gate.open", "minecraft:block.fence_gate.close"),
            Self::Cherry => ("minecraft:block.cherry_wood_fence_gate.open", "minecraft:block.cherry_wood_fence_gate.close"),
            Self::Bamboo => ("minecraft:block.bamboo_wood_fence_gate.open", "minecraft:block.bamboo_wood_fence_gate.close"),
            Self::Nether => ("minecraft:block.nether_wood_fence_gate.open", "minecraft:block.nether_wood_fence_gate.close"),
        };
        if open { opened } else { closed }
    }
}
