//! Command-block execution — `BaseCommandBlock.performCommand` and
//! `CommandBlock`'s tick/chain walk, host-side.
//!
//! Vanilla anchors:
//!  - `BaseCommandBlock` — `performCommand`:
//!    the `lastExecution` dedupe, the `Searge` easter egg, the
//!    `isCommandBlockEnabled()` gate, the `successCount` callback and the
//!    `updateLastExecution` stamp.
//!  - `CommandBlock` — `tick`:
//!    AUTO (repeating) re-schedules every tick, REDSTONE runs on the scheduled
//!    tick, and the conditional arm zeroes `successCount` when the condition
//!    fails.
//!  - `CommandBlock` — `executeChain`: the chain walk caps at
//!    `maxCommandChainLength` and requires a `SEQUENCE` chain block facing the
//!    walk direction.
//!  - `CommandBlockEntity` — `markConditionMet`: the conditional
//!    check reads the block BE at `facing.opposite`.
//!
//! Redstone is out of scope (the port has no redstone power yet), so the
//! `setPoweredAndUpdate` edge (`CommandBlock`) is not wired: the
//! AUTO path is driven by `auto`/the self-reschedule instead, which is what
//! `/gamerule command_blocks_work` and the packet tests exercise.

use crate::host::WorldOps as _;
use mc_data::math::BlockPos;
use beichen_world::command_block::{CommandBlock, Mode};

use beichen_state::level::LevelId;
use beichen_player::conn::ConnExt;

/// `GameRules.COMMAND_BLOCKS_WORK` (`GameRules`, default true). The
/// rule and its default live in `beichen-world`'s gamerule table (also
/// registered by `datacmd`); this is the name the tick gate reads.
pub const GAMERULE: &str = beichen_world::gamerules::rules::COMMAND_BLOCKS_WORK;
/// `GameRules.MAX_COMMAND_SEQUENCE_LENGTH` — the chain cap. Named here because
/// `executeChain` (`CommandBlock`) is its only live reader.
pub const MAX_COMMAND_SEQUENCE_LENGTH: &str = "max_command_sequence_length";

/// `Level.isCommandBlockEnabled` (`ServerLevel`):
/// `getGameRules().get(GameRules.COMMAND_BLOCKS_WORK)`. Absent rule = the
/// vanilla default (true).
pub fn command_blocks_work(server: &beichen_state::ServerState) -> bool {
    server.core().gamerules.get(GAMERULE).copied().unwrap_or(1) != 0
}

fn max_chain(server: &beichen_state::ServerState) -> i64 {
    // `get_int` falls back to the registered default (65536) when unset.
    beichen_world::gamerules::get_int(&server.core().gamerules, MAX_COMMAND_SEQUENCE_LENGTH)
}

/// `BaseCommandBlock.performCommand` on `level` at `pos`.
///
/// Returns `true` when the call was not deduped (`performCommand`'s return):
/// the chain walk uses that to stop. `successCount` is left holding the number
/// of successful commands, which is what the comparator and `conditionMet`
/// read.
pub fn perform_command(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let Some(cb) = server.level(level).world.command_block(pos).cloned() else {
        return false;
    };
    let game_time = server.core().tick_count as i64;
    // `if (level.getGameTime() == this.lastExecution) return false;`
    // (`BaseCommandBlock`).
    if game_time == cb.last_execution {
        return false;
    }
    // `if ("Searge".equalsIgnoreCase(this.command))`.
    if cb.command.eq_ignore_ascii_case("Searge") {
        if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
            c.last_output = Some("#itzlipofutzli".to_string());
            c.success_count = 1;
        }
        return true;
    }
    // `this.successCount = 0;`.
    let mut success = 0;
    let enabled = command_blocks_work(server);
    let runnable = enabled && !cb.command.is_empty();
    if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
        c.success_count = 0;
        // `this.lastOutput = null;` — only reachable inside the gate.
        if runnable {
            c.last_output = None;
        }
    }
    if runnable {
        // `level.getServer().getCommands().performPrefixedCommand(source, cmd)`
        // : the block runs with its own name at GAMEMASTER
        // (`LevelBasedPermissionSet.GAMEMASTER`, `CommandBlockEntity`), at
        // `Vec3.atCenterOf(worldPosition)` with rotation `(0, facing.toYRot())`, in its level, with no entity.
        // `Direction.toYRot` is `(data2d & 3) * 90` (`Direction`): south 0, west 90, north 180,
        // east 270, and 270 for the vertical faces (`data2d` = -1).
        let state = server.level(level).world.block_state(pos);
        let y_rot = match state.property("facing") {
            Some("south") => 0.0,
            Some("west") => 90.0,
            Some("north") => 180.0,
            _ => 270.0,
        };
        let name = "@".to_string();
        let out = server.run_command_at(
            &name,
            None,
            (f64::from(pos.x) + 0.5, f64::from(pos.y) + 0.5, f64::from(pos.z) + 0.5),
            (y_rot, 0.0),
            level,
            &cb.command,
            2,
        );
        // `withCallback((success, result) -> { if (success) successCount++ })`
        // : a command that produced no error line counted.
        if !out.is_empty() {
            success += 1;
        }
        // `CloseableCommandBlockSource.sendSystemMessage` stores
        // the line it was given, when tracking is on.
        if cb.track_output {
            if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
                c.last_output = Some(out.clone());
            }
        }
        if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
            c.success_count = success;
        }
    }
    // `if (this.updateLastExecution) this.lastExecution = gameTime; else -1`
    // .
    if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
        c.last_execution = if cb.update_last_execution { game_time } else { -1 };
    }
    true
}

/// `CommandBlockEntity.setAutomatic`: the false→true edge on a
/// non-SEQUENCE block schedules the first tick (`scheduleTick`).
///
/// Vanilla reaches `setAutomatic` from the set-command packet and from
/// `CommandBlock.newBlockEntity`; the redstone edge that starts a REDSTONE
/// block is out of scope, so this is also what makes an `auto` block run.
pub fn set_auto(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, auto: bool) {
    let Some(cb) = server.level(level).world.command_block(pos).cloned() else { return };
    let previous = cb.auto;
    if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
        c.auto = auto;
    }
    let mode = CommandBlock::mode(&block_name(server, level, pos));
    if !previous && auto && !cb.powered && mode != Mode::Sequence {
        mark_condition_met(server, level, pos);
        let block = server.level(level).world.block_state(pos).block();
        beichen_world::access::LevelAccess::schedule_block_tick(&mut server.level_ctx(level), pos, block, 1, 0);
    }
}

/// `CommandBlockEntity.markConditionMet`: conditional blocks look
/// at the BE behind `facing.opposite` and require `successCount > 0`.
pub fn mark_condition_met(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    let conditional = server.level(level).world.block_state(pos).property("conditional") == Some("true");
    let mut met = true;
    if conditional {
        let facing = server.level(level).world.block_state(pos).property("facing").unwrap_or("north").to_string();
        let behind = opposite(pos, &facing);
        let is_cb = is_command_block(server, level, behind);
        met = if is_cb {
            server
                .level(level)
                .world
                .command_block(behind)
                .map(|c| c.success_count > 0)
                .unwrap_or(false)
        } else {
            false
        };
    }
    if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
        c.condition_met = met;
    }
    met
}

fn opposite(pos: BlockPos, facing: &str) -> BlockPos {
    match facing {
        "north" => BlockPos::new(pos.x, pos.y, pos.z + 1),
        "south" => BlockPos::new(pos.x, pos.y, pos.z - 1),
        "west" => BlockPos::new(pos.x + 1, pos.y, pos.z),
        "east" => BlockPos::new(pos.x - 1, pos.y, pos.z),
        "up" => BlockPos::new(pos.x, pos.y - 1, pos.z),
        _ => BlockPos::new(pos.x, pos.y + 1, pos.z),
    }
}

fn step(pos: BlockPos, facing: &str) -> BlockPos {
    match facing {
        "north" => BlockPos::new(pos.x, pos.y, pos.z - 1),
        "south" => BlockPos::new(pos.x, pos.y, pos.z + 1),
        "west" => BlockPos::new(pos.x - 1, pos.y, pos.z),
        "east" => BlockPos::new(pos.x + 1, pos.y, pos.z),
        "up" => BlockPos::new(pos.x, pos.y + 1, pos.z),
        _ => BlockPos::new(pos.x, pos.y - 1, pos.z),
    }
}

fn block_name(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> String {
    server.level(level).world.block_state(pos).block().name().to_string()
}

pub fn is_command_block(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    matches!(
        block_name(server, level, pos).as_str(),
        "minecraft:command_block" | "minecraft:chain_command_block" | "minecraft:repeating_command_block"
    )
}

/// `CommandBlock.tick` for the AUTO/SEQUENCE arms reached through
/// the scheduled tick (redstone edges are out of scope).
pub fn scheduled_tick(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    let name = block_name(server, level, pos);
    let Some(cb) = server.level(level).world.command_block(pos).cloned() else { return };
    let mode = CommandBlock::mode(&name);
    let command_set = !cb.command.is_empty();
    let was_condition_met = cb.condition_met;
    match mode {
        Mode::Auto => {
            // `commandBlock.markConditionMet()` then execute when it was met
            // .
            let met = mark_condition_met(server, level, pos);
            if was_condition_met || met {
                if met || !conditional(server, level, pos) {
                    execute(server, level, pos, command_set);
                } else {
                    zero_success(server, level, pos);
                }
            } else if conditional(server, level, pos) {
                zero_success(server, level, pos);
            }
            // `if (isPowered() || isAutomatic()) scheduleTick(pos, this, 1)`
            // : the repeating block keeps itself alive every tick.
            if cb.powered || cb.auto {
                let block = server.level(level).world.block_state(pos).block();
                beichen_world::access::LevelAccess::schedule_block_tick(&mut server.level_ctx(level), pos, block, 1, 0);
            }
        }
        Mode::Redstone => {
            if was_condition_met || mark_condition_met(server, level, pos) {
                execute(server, level, pos, command_set);
            } else if conditional(server, level, pos) {
                zero_success(server, level, pos);
            }
        }
        // Chain blocks only run from `executeChain`.
        Mode::Sequence => {}
    }
    // `level.updateNeighbourForOutputSignal(pos, this)` (`CommandBlock`), after either mode:
    // the success count is the comparator's reading, so a comparator must hear each tick's result.
    let block = server.level(level).world.block_state(pos).block();
    beichen_world::behavior::update_neighbour_for_output_signal(&mut server.level_ctx(level), pos, block);
}

fn conditional(server: &beichen_state::ServerState, level: LevelId, pos: BlockPos) -> bool {
    server.level(level).world.block_state(pos).property("conditional") == Some("true")
}

fn zero_success(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    if let Some(c) = server.level_mut(level).world.command_block_mut(pos) {
        c.success_count = 0;
    }
}

/// `CommandBlock.execute`: run the command, then walk the chain.
fn execute(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos, command_set: bool) {
    if command_set {
        perform_command(server, level, pos);
    } else {
        zero_success(server, level, pos);
    }
    let facing = server.level(level).world.block_state(pos).property("facing").unwrap_or("north").to_string();
    execute_chain(server, level, pos, &facing);
}

/// `CommandBlock.executeChain`.
pub fn execute_chain(server: &mut beichen_state::ServerState, level: LevelId, start: BlockPos, facing: &str) {
    let mut pos = start;
    let mut dir = facing.to_string();
    let mut max = max_chain(server);
    while max > 0 {
        max -= 1;
        pos = step(pos, &dir);
        let name = block_name(server, level, pos);
        // `!state.is(Blocks.CHAIN_COMMAND_BLOCK) || mode != SEQUENCE`.
        if name != "minecraft:chain_command_block" {
            break;
        }
        let Some(cb) = server.level(level).world.command_block(pos).cloned() else { break };
        if CommandBlock::mode(&name) != Mode::Sequence {
            break;
        }
        // `if (isPowered() || isAutomatic())`.
        if cb.powered || cb.auto {
            if mark_condition_met(server, level, pos) {
                // `if (!performCommand(level)) break;`.
                if !perform_command(server, level, pos) {
                    break;
                }
                // `level.updateNeighbourForOutputSignal(pos, block)` (`CommandBlock`).
                let block = server.level(level).world.block_state(pos).block();
                beichen_world::behavior::update_neighbour_for_output_signal(&mut server.level_ctx(level), pos, block);
            } else if conditional(server, level, pos) {
                zero_success(server, level, pos);
            }
        }
        dir = server.level(level).world.block_state(pos).property("facing").unwrap_or("north").to_string();
    }
}

// ---------------------------------------------------------------------------
// The set-command packet (`ServerboundSetCommandBlockPacket`)
// ---------------------------------------------------------------------------

/// `ServerGamePacketListenerImpl.handleSetCommandBlock` (`ServerGamePacketListenerImpl`).
///
/// OP gating is `player.canUseGameMasterBlocks()` (`Player`): OP level 2 AND
/// creative (`abilities.instabuild`), checked below. The client is told the outcome with the
/// vanilla `advMode.*` system messages.
pub fn handle_set_command(
    server: &mut beichen_state::ServerState,
    eid: i32,
    packet: &mc_protocol::packets::play_serverbound::SetCommandBlock,
) {
    // `if (!this.player.canUseGameMasterBlocks())` (`ServerGamePacketListenerImpl`):
    // the vanilla "Must be an opped player in creative mode" line, and nothing changes.
    // `canUseGameMasterBlocks` is creative (`abilities.instabuild`) AND the gamemaster
    // permission, OP level 2 (`Player`, `PermissionLevel`). Vanilla has
    // no reach check on this packet: a position out of build height or in a cold chunk reads
    // as air, which `is_command_block` refuses (`Level.getBlockEntity` returns null out of
    // bounds, `Level`).
    if !server.players().players.get(&eid).is_some_and(|p| p.op_level >= 2 && p.gamemode == beichen_player::GAMEMODE_CREATIVE) {
        send_system(server, eid, "advMode.notAllowed", None);
        return;
    }
    let level = server.players().players.get(&eid).map(|p| p.level).unwrap_or(LevelId::OVERWORLD);
    let pos = packet.pos;
    if !is_command_block(server, level, pos) {
        return;
    }
    server.level_mut(level).world.ensure_command_block(pos);
    let current = server.level(level).world.block_state(pos);
    let facing = current.property("facing").unwrap_or("north").to_string();
    // `switch (packet.getMode())`: the mode picks the block type.
    let base = match packet.mode {
        0 => "minecraft:chain_command_block",
        1 => "minecraft:repeating_command_block",
        _ => "minecraft:command_block",
    };
    let old_block = current.block().name().to_string();
    let mut next = current;
    if let Some(b) = mc_data::block::Block::from_name(base) {
        next = b.default_state();
        if let Some(s) = next.with_property("facing", &facing) {
            next = s;
        }
        if let Some(s) = next.with_property("conditional", if packet.conditional { "true" } else { "false" }) {
            next = s;
        }
    }
    if next != current {
        // `level.setBlock(blockPos, blockState, 2)`.
        server.set_block(level, pos, next, 2);
        // Re-register: the block identity changed, so the BE is new.
        server.level_mut(level).world.remove_command_block(pos);
        server.level_mut(level).world.ensure_command_block(pos);
    }
    let old_mode = CommandBlock::mode(&old_block);
    {
        let Some(cb) = server.level_mut(level).world.command_block_mut(pos) else { return };
        // `commandBlock.setCommand(command)` — resets successCount.
        cb.set_command(packet.command.clone());
        cb.track_output = packet.track_output;
        // `if (!trackOutput) commandBlock.setLastOutput(null);`.
        if !packet.track_output {
            cb.last_output = None;
        }
    }
    // `autoCommandBlock.setAutomatic(packet.isAutomatic())` — the
    // false→true edge on a non-SEQUENCE block schedules the first tick
    // (`setAutomatic`).
    set_auto(server, level, pos, packet.automatic);
    // `if (oldMode != packet.getMode()) autoCommandBlock.onModeSwitch();`
    // : the AUTO switch re-schedules too (`onModeSwitch`).
    let new_mode = CommandBlock::mode(base);
    if old_mode != new_mode && new_mode == Mode::Auto {
        mark_condition_met(server, level, pos);
        let block = server.level(level).world.block_state(pos).block();
        beichen_world::access::LevelAccess::schedule_block_tick(&mut server.level_ctx(level), pos, block, 1, 0);
    }
    // `commandBlock.onUpdated(level)` when command blocks are enabled:
    // `level.sendBlockUpdated(pos, state, state, 3)`.
    if command_blocks_work(server) {
        send_block_entity(server, level, pos);
    }
    if !packet.command.is_empty() {
        let key = if command_blocks_work(server) { "advMode.setCommand.success" } else { "advMode.setCommand.disabled" };
        send_system(server, eid, key, Some(&packet.command));
    }
}

/// `player.sendSystemMessage(...)` — a vanilla translatable line, with the
/// command appended when the key takes one.
fn send_system(server: &mut beichen_state::ServerState, eid: i32, key: &str, arg: Option<&str>) {
    use mc_protocol::text::Text;
    let content = match arg {
        Some(a) => Text::translatable_with(key, vec![Text::literal(a)]),
        None => Text::translatable(key),
    };
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::SystemChat::ID,
            &mc_protocol::packets::play_clientbound_ui::SystemChat { content, overlay: false },
        );
    }
}

/// `BaseCommandBlock.onUpdated(level)` (`CommandBlockEntity`):
/// `level.sendBlockUpdated(worldPosition, state, state, 3)`.
fn send_block_entity(server: &mut beichen_state::ServerState, level: LevelId, pos: BlockPos) {
    if let Some(cb) = server.level(level).world.command_block(pos).cloned() {
        let id = "minecraft:command_block".to_string();
        server.level_mut(level).world.persist_command_block(pos, &cb, &id);
    }
    let tag = server.level(level).world.block_entity(pos).cloned().unwrap_or_default();
    crate::blocks::broadcast_block_entity(server, level, pos, tag);
}
