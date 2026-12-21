//! OWNER: block breaking/placement (`player_action` dig, `use_item_on`
//! placement). Minimal vanilla behavior lives here now; the Meetups module
//! will add scenario-specific rules through `GameMode::on_block_break/place`.
//!
//! Vanilla anchor: `ServerGamePacketListenerImpl.handlePlayerAction` +
//! `ServerPlayerGameMode` (survival break flow, `useItemOn` on UseOnContext).

use crate::host::WorldOps as _;
use beichen_world::LevelAccess as _;
use mc_data::math::BlockPos;
use mc_protocol::Encode as _;
use mc_protocol::packets::play_clientbound_world as wp;

use beichen_player::conn::ConnExt;
use beichen_state::misc_state::SoundSource;
use beichen_state::replay::actions::{self, BlockActionKind as Action};
use beichen_state::entity_util::InteractionResult;

/// `ServerboundPlayerActionPacket.Action` ordinals (26.1).
/// `ServerboundPlayerActionPacket.Action` ordinals (`ServerboundPlayerActionPacket`).
/// 26.3 inserted `CHANGE_DESTROY_DIRECTION` at ordinal 1, so every later action
/// shifted one place: a 26.2 client's ABORT (1) now means CHANGE_DESTROY_DIRECTION.
pub mod action {
    pub const START_DESTROY_BLOCK: i32 = 0;
    pub const CHANGE_DESTROY_DIRECTION: i32 = 1;
    pub const ABORT_DESTROY_BLOCK: i32 = 2;
    pub const STOP_DESTROY_BLOCK: i32 = 3;
    pub const DROP_ALL_ITEMS: i32 = 4;
    pub const DROP_ITEM: i32 = 5;
    pub const RELEASE_USE_ITEM: i32 = 6;
    pub const CANCEL_USE_ITEM: i32 = 7;
    pub const SWAP_ITEM_WITH_OFFHAND: i32 = 8;
    pub const STAB: i32 = 9;
}

/// `ServerGamePacketListenerImpl.ackBlockChangesUpTo`: record
/// the highest block-action sequence; the wire `block_changed_ack` is flushed
/// once per tick by [`crate::server::Server::flush_block_updates`] AFTER that
/// tick's block updates (vanilla `tick()`), so the client's prediction
/// handler sees the server's block change before it reverts.
pub fn ack_block_changes_up_to(server: &mut beichen_state::ServerState, eid: i32, sequence: i32) {
    if sequence < 0 {
        return;
    }
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.block_changed_ack_pending = p.block_changed_ack_pending.max(sequence);
    }
}

/// Handle `ServerboundPlayerActionPacket` (survival-mode subset): creative
/// insta-break on START; abort ignored; stop starts the tick-counted break.
pub fn handle_player_action(server: &mut beichen_state::ServerState, player_id: i32, act: i32, pos: BlockPos, face: i32, sequence: i32) {
    ack_block_changes_up_to(server, player_id, sequence);
    // `ServerPlayerGameMode.handleBlockBreakAction`
    // (`ServerPlayerGameMode`): its very
    // first gate is `!player.isWithinBlockInteractionRange(pos, 1.0)`. Out of
    // reach the four block actions do nothing — creative insta-break included —
    // except that an ABORT of a dig that was already running still finishes
    // the sequence was acked above (`ServerGamePacketListenerImpl
    // .handlePlayerAction`), as in vanilla.
    if matches!(
        act,
        action::CHANGE_DESTROY_DIRECTION | action::START_DESTROY_BLOCK | action::STOP_DESTROY_BLOCK | action::ABORT_DESTROY_BLOCK
    ) {
        let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return };
        if !reach.within_block(pos, beichen_combat::interaction_range::BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER) {
            if act == action::ABORT_DESTROY_BLOCK
                && server.players().players.get(&player_id).is_some_and(|p| p.destroying.is_some())
            {
                abort_destroy(server, player_id, pos);
            }
            return;
        }
    }
    // `PlayerInteractEvent` (LEFT_CLICK_BLOCK) on a dig start: an attack swing a plugin may cancel
    // (a selection wand does). A cancelled click leaves the block whole.
    if act == action::START_DESTROY_BLOCK && server.listens(beichen_state::hooks::EventKind::BlockLeftClick) {
        let mut g = server.take_game_slot();
        let allowed = g.as_mut().map(|g| g.on_block_left_click(server.as_host_ops_mut(), player_id, pos, face as u8)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allowed {
            let level = server.player_level(player_id);
            sync_block(server, level, pos);
            return;
        }
    }
    let Some((creative_gm, player_level)) = server.players().players.get(&player_id).map(|p| (p.gamemode, p.level)) else {
        return;
    };
    match act {
        // `ServerPlayerGameMode.handleBlockBreakAction`:
        // `CHANGE_DESTROY_DIRECTION` only records the face the player is
        // digging from, used by the break `levelEvent`.
        // It never starts, stops or aborts a dig.
        action::CHANGE_DESTROY_DIRECTION => {
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.destroy_direction = face;
            }
        }
        action::START_DESTROY_BLOCK => {
            // `ServerPlayerGameMode.handleBlockBreakAction` (`ServerPlayerGameMode`): `ServerLevel.mayInteract`
            // (`ServerLevel`) refuses a player's block outside the world border before the creative
            // insta-break and the survival attack. The block is sent back and nothing starts.
            if !server.level(player_level).border.is_within(pos) {
                sync_block(server, player_level, pos);
                return;
            }
            let creative = creative_gm == beichen_player::GAMEMODE_CREATIVE;
            if creative {
                let blocked_by_tool = server
                    .players()
                    .players
                    .get(&player_id)
                    .and_then(|p| p.inventory.main_hand().0.as_ref())
                    .is_some_and(|stack| !mc_loot::can_destroy_blocks_in_creative(stack));
                if blocked_by_tool {
                    sync_block(server, player_level, pos);
                    return;
                }
                // Clear any prior dig overlay before instant-breaking in Creative.
                if let Some(old_pos) = server.players().players.get(&player_id).and_then(|p| p.destroying) {
                    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                        p.destroying = None;
                        p.last_sent_destroy_state = -1;
                    }
                    server.services_mut().anticheat.engine.on_dig_abort(player_id as u64);
                    abort_stage(server, player_id, old_pos);
                }
                if !server.services.replay.runs.is_empty() {
                    let state = server.level(player_level).world.block_state(pos);
                    if !state.is_air() {
                        actions::block(server, player_id, pos, state.0, Action::Start { stage: 10, face });
                    }
                }
                // Creative = insta-break (vanilla `destroyAndAck` for `instabuild`, no attack).
                break_block(server, player_id, pos);
            } else {
                // `ServerPlayerGameMode.handleBlockBreakAction` refuses a restricted start (`blockActionRestricted`)
                // before `blockState.attack` and the crack progress: the block is sent back and nothing starts.
                if crate::adventure::block_action_restricted(server, player_id, player_level, pos) {
                    sync_block(server, player_level, pos);
                    return;
                }
                // Survival START_DESTROY_BLOCK: `blockState.attack(level, pos, player)`
                // runs before the dig (`ServerPlayerGameMode`).
                crate::note_block::attack(server, player_id, pos);
                // `RedStoneOreBlock.attack` (`RedStoneOreBlock`): `interact` lights the ore.
                let struck = server.level(player_level).world.block_state(pos);
                if struck.block().name() == "minecraft:dragon_egg" {
                    dragon_egg_teleport(server, player_level, pos);
                    return;
                }
                if beichen_world::blocks::redstone::is_redstone_ore(struck.block().name()) {
                    beichen_world::blocks::redstone::ore_interact(&mut server.level_ctx(player_level), pos, struck);
                }
                let state = server.level(player_level).world.block_state(pos);
                let progress = if state.is_air() { 1.0 } else { destroy_progress(server, player_id, pos, state) };
                if progress >= 1.0 {
                    if !server.ac_check_block_break( player_id, pos, true, 1.0, 0) {
                        sync_block(server, player_level, pos);
                        return;
                    }
                    // Clear any previous active dig crack overlay before instant-breaking.
                    if let Some(old_pos) = server.players().players.get(&player_id).and_then(|p| p.destroying) {
                        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                            p.destroying = None;
                            p.last_sent_destroy_state = -1;
                        }
                        server.services_mut().anticheat.engine.on_dig_abort(player_id as u64);
                        abort_stage(server, player_id, old_pos);
                    }
                    if !state.is_air() {
                        actions::block(server, player_id, pos, state.0, Action::Start { stage: 10, face });
                    }
                    break_block(server, player_id, pos);
                } else {
                    // Vanilla start: remember the position and tick, advise
                    // the client of stage `(int)(progress * 10)`
                    // (`ServerPlayerGameMode`).
                    let stage = (progress * 10.0) as i32;
                    let (now, eye) = server
                        .players()
                        .players
                        .get(&player_id)
                        .map(|p| {
                            let eye_h = beichen_player::pose_eye_height(p.pose);
                            (p.game_ticks, mc_data::math::Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z))
                        })
                        .unwrap_or((0, mc_data::math::Vec3::ZERO));
                    let old = server.players().players.get(&player_id).and_then(|p| p.destroying).filter(|o| *o != pos);
                    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                        p.destroying = Some(pos);
                        p.destroy_start_tick = now;
                        p.last_sent_destroy_state = stage;
                        // `ServerPlayerGameMode`: the actual start records the face too (the progress
                        // event's data value, and the break event's).
                        p.destroy_direction = face;
                    }
                    let server_tick = server.core().tick_count;
                    server.services_mut().anticheat.engine.on_dig_start(
                        player_id as u64,
                        pos,
                        now,
                        progress,
                        server_tick,
                        eye,
                    );
                    // A different block aborts the previous destroy
                    // (`ServerPlayerGameMode`).
                    if let Some(old) = old {
                        abort_stage(server, player_id, old);
                    }
                    actions::block(server, player_id, pos, state.0, Action::Start { stage, face });
                    send_destroy_stage(server, player_id, pos, stage);
                }
            }
        }
        action::STOP_DESTROY_BLOCK => {
            // `ServerPlayerGameMode.handleBlockBreakAction` STOP branch
            // (`ServerPlayerGameMode`): only the block the client
            // is really destroying counts, and the accumulated progress from
            // START is what decides — `destroyProgress * (ticks + 1) >= 0.7F`
            // destroys, otherwise vanilla arms `hasDelayedDestroy` and lets
            // `tick()` finish it.
            let current = server.players().players.get(&player_id).and_then(|p| p.destroying);
            if current == Some(pos) {
                let (start, now) = server
                    .players().players
                    .get(&player_id)
                    .map(|p| (p.destroy_start_tick, p.game_ticks))
                    .unwrap_or((0, 0));
                let state = server.level(server.player_level(player_id)).world.block_state(pos);
                if !state.is_air() {
                    let ticks = (now - start).max(0);
                    let per_tick = destroy_progress(server, player_id, pos, state);
                    let inst_expected = if per_tick > 0.0 { 1.0 / per_tick } else { 1000.0 };
                    let server_tick = server.core().tick_count;
                    let pid = player_id as u64;
                    let (best_expected, accum_progress) = server
                        .services()
                        .anticheat
                        .engine
                        .active_dig_snapshot(pid, pos, start, per_tick, server_tick);
                    let expected_ticks = inst_expected.min(best_expected);
                    let instant_break = per_tick >= 1.0 || expected_ticks <= 1.0;
                    let progress = (per_tick * (ticks + 1) as f32).max(accum_progress);
                    if progress >= 0.7 {
                        let ac_ok = server.ac_check_block_break(
                            player_id,
                            pos,
                            instant_break,
                            expected_ticks,
                            ticks as u64,
                        );
                        if !ac_ok {
                            let lvl = server.player_level(player_id);
                            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                                p.destroying = None;
                                p.last_sent_destroy_state = -1;
                            }
                            server.services_mut().anticheat.engine.on_dig_abort(pid);
                            abort_stage(server, player_id, pos);
                            sync_block(server, lvl, pos);
                            return;
                        }
                        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                            p.destroying = None;
                            p.last_sent_destroy_state = -1;
                        }
                        server.services_mut().anticheat.engine.on_dig_abort(pid);
                        send_destroy_stage(server, player_id, pos, -1);
                        break_block(server, player_id, pos);
                        return;
                    }
                    // Short: keep going for a few ticks (`hasDelayedDestroy`).
                    // Do not run `FastBreak` cancellation on an early STOP that is not
                    // breaking the block yet — vanilla arms `delayed_destroy` and waits
                    // for full server-side dig time, preventing both FastBreak exploits
                    // and false rollbacks on jittery/early releases.
                    let replaced_delayed = if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                        p.destroying = None;
                        p.last_sent_destroy_state = -1;
                        let prev = p.delayed_destroy.replace((pos, start));
                        prev.map(|(dp, _)| dp).filter(|dp| *dp != pos)
                    } else {
                        None
                    };
                    if let Some(old_dpos) = replaced_delayed {
                        abort_stage(server, player_id, old_dpos);
                    }
                    server.services_mut().anticheat.engine.on_dig_abort(pid);
                }
            }
        }
        action::ABORT_DESTROY_BLOCK => {
            // `ServerPlayerGameMode` (`abortDestroyBlock`): clear the
            // progress bar for the tracked position and forget it.
            abort_destroy(server, player_id, pos);
        }
        _ => {}
    }
}

/// `ServerPlayerGameMode.abortDestroyBlock` (`ServerPlayerGameMode`): the
/// tracked dig stops and both the tracked cell and the aborted cell lose their
/// break progress overlay. Called from the in-range ABORT arm and from the
/// out-of-reach gate above, exactly where vanilla calls it.
/// A pending delayed destroy (an early STOP) survives the abort: vanilla's `abortDestroyBlock` clears only
/// `isDestroyingBlock` (`ServerPlayerGameMode`), so the next tick still finishes it.
fn abort_destroy(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let current = server.players().players.get(&player_id).and_then(|p| p.destroying);
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.destroying = None;
        p.last_sent_destroy_state = -1;
    }
    server
        .services_mut()
        .anticheat
        .engine
        .on_dig_abort(player_id as u64);
    if let Some(old) = current {
        abort_stage(server, player_id, old);
    }
    send_destroy_stage(server, player_id, pos, -1);
}

fn abort_stage(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    actions::block(server, player_id, pos, 0, Action::Abort);
    send_destroy_stage(server, player_id, pos, -1);
}

/// `(float)Math.pow(0.3, amplifier + 1)` (`Player` at 26.3).
/// 26.2 used the literal table `{0.3, 0.09, 0.0027, 8.1E-4}`; 26.3 replaces
/// it, so amplifiers 2 and 3 are now 0.027 and 0.0081.
pub fn mining_fatigue_scale(amplifier: i32) -> f32 {
    0.3_f64.powf(f64::from(amplifier + 1)) as f32
}

/// The player-side inputs of `Player.getDestroySpeed` (`Player`) and
/// `BlockBehaviour.getDestroyProgress` (`BlockBehaviour`): the held stack, the attribute values
/// they read, the amplifiers of the effects present, and the two environment flags. The server fills it from
/// the live player ([`with_dig_inputs`]); the parity probe fills it from an offline player.
pub struct DigInputs<'a> {
    /// `inventory.getSelectedItem()`; the empty stack is the empty hand.
    pub tool: &'a mc_protocol::item::ItemStack,
    pub mining_efficiency: f64,
    pub block_break_speed: f64,
    pub submerged_mining_speed: f64,
    pub haste: Option<i32>,
    pub conduit_power: Option<i32>,
    pub mining_fatigue: Option<i32>,
    /// `isEyeInFluid(FluidTags.WATER)`.
    pub eye_in_water: bool,
    /// `onGround()`.
    pub on_ground: bool,
}

/// `Player.getDestroySpeed(state)` (`Player`), the numerator of every destroy-progress computation:
///
/// ```text
/// float speed = inventory.getSelectedItem().getDestroySpeed(state);
/// if (speed > 1.0F) speed += attributes.getValue(MINING_EFFICIENCY);
/// if (hasDigSpeed)  speed *= 1.0F + (digSpeedAmplification + 1) * 0.2F;
/// if (MINING_FATIGUE) speed *= (float)Math.pow(0.3, amplifier + 1);
/// speed *= attributes.getValue(BLOCK_BREAK_SPEED);
/// if (isEyeInFluid(WATER)) speed *= attributes.getValue(SUBMERGED_MINING_SPEED);
/// if (!onGround()) speed /= 5.0F;
/// ```
///
/// `SUBMERGED_MINING_SPEED`'s base is 0.2 (`Attributes`), so being in water under the eyes divides the
/// speed by five, which is exactly what Aqua Affinity's `add_multiplied_total` modifier (amount 4.0 at level 1,
/// `enchantment/aqua_affinity.json`) cancels back out to 1.0.
pub fn dig_speed(d: &DigInputs, state: mc_data::block::BlockState) -> f32 {
    let mut speed = mc_loot::tool_mining_speed(d.tool, state);
    if speed > 1.0 {
        speed += d.mining_efficiency as f32;
    }
    // `MobEffectUtil.hasDigSpeed`/`getDigSpeedAmplification` (`MobEffectUtil`): HASTE or CONDUIT_POWER.
    if d.haste.is_some() || d.conduit_power.is_some() {
        let amp = mc_rules::effects::dig_speed_amplifier(d.haste, d.conduit_power);
        speed *= 1.0 + (amp + 1) as f32 * 0.2;
    }
    if let Some(amp) = d.mining_fatigue {
        speed *= mining_fatigue_scale(amp);
    }
    speed *= d.block_break_speed as f32;
    if d.eye_in_water {
        speed *= d.submerged_mining_speed as f32;
    }
    if !d.on_ground {
        speed /= 5.0;
    }
    speed
}

/// `BlockBehaviour.getDestroyProgress` (`BlockBehaviour`): `hasCorrectToolForDrops ? 30 : 100` as the
/// divisor, and an unbreakable block (`destroySpeed == -1`, bedrock/barrier) never progresses.
pub fn dig_progress(d: &DigInputs, state: mc_data::block::BlockState) -> f32 {
    let hardness = state.physics().destroy_speed;
    if hardness == -1.0 {
        return 0.0;
    }
    let modifier = if mc_loot::has_correct_tool_for_drops(state, Some(d.tool)) { 30.0 } else { 100.0 };
    dig_speed(d, state) / hardness / modifier
}

/// Run `f` over the [`DigInputs`] of player `player_id` as it is now. A player that is not in the level mines
/// with the empty hand and the default attributes, which is speed 1.0 on every block.
fn with_dig_inputs<R>(server: &beichen_state::ServerState, player_id: i32, f: impl FnOnce(&DigInputs) -> R) -> R {
    let empty = mc_loot::EMPTY_STACK;
    let Some(p) = server.players().players.get(&player_id) else {
        return f(&DigInputs {
            tool: &empty,
            mining_efficiency: 0.0,
            block_break_speed: 1.0,
            submerged_mining_speed: 0.2,
            haste: None,
            conduit_power: None,
            mining_fatigue: None,
            eye_in_water: false,
            on_ground: true,
        });
    };
    let tool = p.inventory.main_hand().0.as_ref().unwrap_or(&empty);
    let attr = |name: &str| -> f64 {
        p.attributes
            .get(name)
            .map(|a| a.value_now())
            .unwrap_or_else(|| mc_rules::attributes::by_name(name).map(|d| d.default).unwrap_or(1.0))
    };
    // `MobEffectUtil.hasDigSpeed`/`getDigSpeedAmplification` and the mining fatigue amplifier read the live effects.
    let effect_amp = |name: &str| -> Option<i32> {
        let def = mc_rules::effects::MobEffect::from_name(name)?;
        p.effects.get(&def.id).map(|e| e.amplifier)
    };
    // `isEyeInFluid(FluidTags.WATER)` at the eye block: the water fluid
    // family (types 1|2, waterlogged blocks included), the same read
    // `health::tick_player`'s drowning pass uses.
    let eye_in_water = {
        let level = p.level;
        let eye = mc_data::math::BlockPos::new(
            p.pos.x.floor() as i32,
            (p.pos.y + beichen_player::pose_eye_height(p.pose)).floor() as i32,
            p.pos.z.floor() as i32,
        );
        let phys = server.level(level).world.block_state(eye).physics();
        phys.has_fluid && phys.fluid_type == beichen_world::fluid::FluidKind::WATER.id()
    };
    f(&DigInputs {
        tool,
        mining_efficiency: attr("minecraft:mining_efficiency"),
        block_break_speed: attr("minecraft:block_break_speed"),
        submerged_mining_speed: attr("minecraft:submerged_mining_speed"),
        haste: effect_amp("minecraft:haste"),
        conduit_power: effect_amp("minecraft:conduit_power"),
        mining_fatigue: effect_amp("minecraft:mining_fatigue"),
        eye_in_water,
        on_ground: p.on_ground,
    })
}

/// `BlockBehaviour.getDestroyProgress` for player `player_id`: [`dig_progress`] over its live state.
pub fn destroy_progress(server: &beichen_state::ServerState, player_id: i32, pos: BlockPos, state: mc_data::block::BlockState) -> f32 {
    let _ = pos;
    with_dig_inputs(server, player_id, |d| dig_progress(d, state))
}



/// Test seam: [`destroy_progress`] without going through a packet.
pub fn destroy_progress_for_test(
    server: &beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> f32 {
    destroy_progress(server, player_id, pos, state)
}

/// `Level.destroyBlockProgress(breakerId, pos, stage)`
/// (`ServerLevel`) → `ClientboundBlockDestructionPacket`:
/// `stage` -1 clears the crack overlay.
///
/// Sent to every player in the level who is within 32 blocks (squared distance
/// < 1024) **except the breaker himself**:
///
/// ```java
/// for (ServerPlayer player : this.server.getPlayerList().getPlayers()) {
///    if (player.level() == this && player.getId() != id) { ... send ... }
/// }
/// ```
///
/// The breaker already draws the crack from his own client-side prediction, so
/// sending it to him is redundant traffic this port used to emit on every
/// progress stage (`wt/p1fixes`; the `blockbreak` packet_diff scenario caught it
/// as an extra `block_break_animation` in all three steps).
pub fn send_destroy_stage(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, stage: i32) {
    let mut body = Vec::with_capacity(16);
    wp::BlockDestruction {
        id: player_id,
        pos,
        progress: stage as u8,
    }
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    let level = server.player_level(player_id);
    let (bx, by, bz) = (pos.x as f64, pos.y as f64, pos.z as f64);
    for (&eid, p) in &server.players().players {
        if eid == player_id || p.level != level || p.hides_entity(player_id) {
            continue;
        }
        let (dx, dy, dz) = (bx - p.pos.x, by - p.pos.y, bz - p.pos.z);
        if dx * dx + dy * dy + dz * dz < 1024.0 {
            p.conn.send_shared(wp::BlockDestruction::ID, bytes.clone());
        }
    }
}

/// `ServerPlayerGameMode.tick` (`ServerPlayerGameMode`): bump
/// `gameTicks`, then advance the delayed destroy (break when it reaches 1.0)
/// or resend the progress stage when it changed. One call per player per
/// tick; cost is a read of two Options and at most one packet on a change.
pub fn tick_destroy(server: &mut beichen_state::ServerState, player_id: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.game_ticks += 1;
    // NOTE: `game_ticks` lives here so the packet-free common case (creative,
    // idle) costs one increment.
    if p.gamemode == beichen_player::GAMEMODE_CREATIVE || p.dead {
        return;
    }
    let delayed = p.delayed_destroy;
    let active = p.destroying;
    let mut delayed_only_return = true;
    if let Some((dpos, dstart)) = delayed {
        let same_as_active = active == Some(dpos);
        delayed_only_return = active.is_none() || same_as_active;
        let state = server.level(server.player_level(player_id)).world.block_state(dpos);
        if state.is_air() {
            if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                p.delayed_destroy = None;
                if delayed_only_return {
                    p.last_sent_destroy_state = -1;
                }
            }
            abort_stage(server, player_id, dpos);
        } else {
            // Elapsed ticks since the dig started, as the STOP check and the active path below use. Vanilla 26.1.2 and
            // 26.2 do this inside `ServerPlayerGameMode.incrementDestroyProgress` (`int ticksSpentDestroying =
            // this.gameTicks - destroyStartTick;`). Vanilla 26.3 (`.vanilla`) instead passes
            // `delayedTickStart` itself as `ticksSpentDestroying`, so its multiplier is the absolute start tick and an
            // early STOP breaks any block on the next tick once the session is long enough (MH-095). That 26.3 regression
            // is deliberately NOT reproduced: it is an instant-break exploit.
            let now = server.players().players.get(&player_id).map(|p| p.game_ticks).unwrap_or(dstart);
            let progress = destroy_progress(server, player_id, dpos, state) * (now - dstart + 1) as f32;
            if progress >= 1.0 {
                if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                    p.delayed_destroy = None;
                    if delayed_only_return {
                        p.last_sent_destroy_state = -1;
                    }
                }
                send_destroy_stage(server, player_id, dpos, -1);
                crate::host::with_acting(server, player_id, |server| break_block(server, player_id, dpos));
            } else if delayed_only_return {
                let stage = (progress * 10.0) as i32;
                let last = server.players().players.get(&player_id).map(|p| p.last_sent_destroy_state).unwrap_or(-1);
                if stage != last {
                    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
                        p.last_sent_destroy_state = stage;
                    }
                    actions::block(server, player_id, dpos, state.0, Action::Progress(stage));
                    send_destroy_stage(server, player_id, dpos, stage);
                }
            }
        }
        if delayed_only_return {
            return;
        }
    }
    let _ = delayed_only_return;
    let Some(pos) = active else { return };
    let state = server.level(server.player_level(player_id)).world.block_state(pos);
    if state.is_air() {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.destroying = None;
            p.last_sent_destroy_state = -1;
        }
        server
            .services_mut()
            .anticheat
            .engine
            .on_dig_abort(player_id as u64);
        abort_stage(server, player_id, pos);
        return;
    }
    let (start, ticks, eye) = server
        .players()
        .players
        .get(&player_id)
        .map(|p| {
            let eye_h = beichen_player::pose_eye_height(p.pose);
            (
                p.destroy_start_tick,
                p.game_ticks - p.destroy_start_tick,
                mc_data::math::Vec3::new(p.pos.x, p.pos.y + eye_h, p.pos.z),
            )
        })
        .unwrap_or((0, 0, mc_data::math::Vec3::ZERO));
    let per_tick = destroy_progress(server, player_id, pos, state);
    let server_tick = server.core().tick_count;
    server.services_mut().anticheat.engine.on_dig_tick(
        player_id as u64,
        pos,
        start,
        per_tick,
        server_tick,
        eye,
    );
    let progress = per_tick * (ticks + 1) as f32;
    let stage = (progress * 10.0) as i32;
    let last = server.players().players.get(&player_id).map(|p| p.last_sent_destroy_state).unwrap_or(-1);
    if stage != last {
        if let Some(p) = server.players_mut().players.get_mut(&player_id) {
            p.last_sent_destroy_state = stage;
        }
        // A held attack can count past 10 indefinitely; only record transitions of the visible overlay.
        if stage < 10 || last < 10 {
            actions::block(server, player_id, pos, state.0, Action::Progress(stage));
        }
        send_destroy_stage(server, player_id, pos, stage);
    }
    // `ServerPlayerGameMode.tick` (`ServerPlayerGameMode`): while a block is mined, every tick
    // `levelEvent(null, event, destroyPos, destroyDirection.ordinal())` with `event = 2020` (the hit sound and
    // particles, `PARTICLES_AND_SOUND_DESTROY_PROGRESS`) on every fourth tick of the dig and `2019`
    // (`PARTICLES_DESTROY_PROGRESS`) otherwise (`LevelEvent`). A null source reaches the digger
    // too (`PlayerList.broadcast(null, …)`, `PlayerList`), within 64 blocks.
    let face = server.players().players.get(&player_id).map(|p| p.destroy_direction).unwrap_or(0);
    let event = if ticks % 4 == 0 { 2020 } else { 2019 };
    let level = server.player_level(player_id);
    crate::host::with_acting(server, player_id, |server| server.broadcast_level_event_at(level, event, pos, face));
}

/// Break a block: air + `block_update` to neighbors. Runs the
/// `on_block_break` hook (cancellable), then the WASM `block-break` event.
/// Test seam: drive the block-menu dispatch without a client click.
pub fn try_open_block_menu_for_test(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    try_open_block_menu(server, player_id, pos, 0).consumes_action()
}

/// Test seam: drive a block break through the real path (anger hooks, loot
/// unpack, drops).
pub fn break_block_for_test(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    break_block(server, player_id, pos);
}

/// `state.is(BlockTags.GUARDED_BY_PIGLINS)` (`Block`) — the tag the
/// break-anger and the container-anger paths share.
fn beichen_world_data_block_guarded(block: mc_data::block::Block) -> bool {
    mc_data::tags::block_contains("minecraft:guarded_by_piglins", block.0)
}
/// `TripWireBlock.playerWillDestroy` (`TripWireBlock`): shears in the main hand
/// set `DISARMED` before the break (`setBlock(pos, state, 260)` = `UPDATE_NONE`: no neighbour
/// pulse, no client update) and post `SHEAR`. The break then sees the disarmed state through
/// `affectNeighborsAfterRemoval`. Returns the state the break continues with.
fn tripwire_player_will_destroy(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    tool: &mc_protocol::item::ItemStack,
    player_id: i32,
) -> mc_data::block::BlockState {
    if state.block().name() != "minecraft:tripwire" || tool.item.name() != "minecraft:shears" {
        return state;
    }
    let Some(disarmed) = state.with_property("disarmed", "true") else {
        return state;
    };
    // `Block.UPDATE_NONE` (`Block`) = 260.
    server.set_block(level, pos, disarmed, 260);
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::SHEAR,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
    );
    disarmed
}

pub fn break_block(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let level = server.player_level(player_id);
    let state = server.level(level).world.block_state(pos);
    if state.is_air() {
        actions::block(server, player_id, pos, 0, Action::Abort);
        return;
    }
    // `Player.blockActionRestricted`: adventure (and spectator) may break only what the held
    // `can_break` matches. A refused break sends the block back, as a rejected break does.
    if crate::adventure::block_action_restricted(server, player_id, level, pos) {
        sync_block(server, level, pos);
        actions::block(server, player_id, pos, state.0, Action::Abort);
        return;
    }
    // Game-master blocks (`command_block`, `repeating_command_block`,
    // `chain_command_block`, `structure_block`, `jigsaw`, `test_block`,
    // `test_instance_block`) may only be broken by Creative operators
    // (`op_level >= 2`). Non-OP Creative may still break other indestructible
    // blocks such as `barrier`, `bedrock`, and `end_portal*`.
    if beichen_world::blocks::place::is_game_master_block(state.block()) {
        let can_use_gm = server
            .players()
            .players
            .get(&player_id)
            .is_some_and(|p| p.op_level >= 2 && p.gamemode == beichen_player::GAMEMODE_CREATIVE);
        if !can_use_gm {
            sync_block(server, level, pos);
            actions::block(server, player_id, pos, state.0, Action::Abort);
            return;
        }
    }
    // Masked hook: `listen_mask` skips the borrow dance entirely when the
    // mode doesn't override `on_block_break` (default = allow).
    let allowed = if server.listens(beichen_state::hooks::EventKind::BlockBreak) {
        let mut g = server.take_game_slot();
        let a = g.as_mut().map(|g| g.on_block_break(server.as_host_ops_mut(), player_id, pos, state)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        a
    } else {
        true
    };
    if !allowed {
        // Send the block back (client predicted the break).
        sync_block(server, level, pos);
        actions::block(server, player_id, pos, state.0, Action::Abort);
        return;
    }
    // `Block.playerWillDestroy` (`Block`):
    // `if (state.is(BlockTags.GUARDED_BY_PIGLINS)) PiglinAi
    // .angerNearbyPiglins(serverLevel, player, false)` — mining a gold block
    // (or any guarded block) angers every piglin within 16 blocks regardless
    // of line of sight.
    if beichen_world_data_block_guarded(state.block()) {
        server.mob_block_event(crate::host::MobBlockEvent::PiglinAnger {
            player_id,
            opened_container: false,
        });
    }
    // `BaseFireBlock.playerWillDestroy`: fire and soul fire emit level event
    // `1009` (`SOUND_EXTINGUISH_FIRE`) with a `null` source so every nearby
    // player, including the breaker, hears the extinguish sound.
    if state.is_in_tag("minecraft:fire") {
        server.broadcast_level_event_at(level, 1009, pos, 0);
    }
    // `ShulkerBoxBlock`: survival's explicit loot unpack names
    // the player; the creative `isEmpty()` check unpacks without a player.
    // Other containers unpack lazily in the block entity's removal hook.
    let shulker = beichen_world::shulker::is_shulker_box(state.block().name());
    if shulker {
        let survival_breaker = server.players().players.get(&player_id)
            .filter(|p| p.gamemode != beichen_player::GAMEMODE_CREATIVE)
            .map(|_| player_id);
        crate::chest_loot::unpack_loot_table(server, level, pos, survival_breaker);
    }
    if state.block().name() == "minecraft:creaking_heart"
        && beichen_state::level::is_destroyable(server.level_knobs(level), state.block())
    {
        let mut source = beichen_combat::health::mk_simple_source("minecraft:player_attack");
        source.direct_eid = Some(player_id);
        source.causing_is_player = true;
        server.creaking_heart_on_damaged_removal( level, pos, state, &source, Some(player_id));
    }
    let (creative, tool) = server
        .players().players
        .get(&player_id)
        .map(|p| {
            (
                p.gamemode == beichen_player::GAMEMODE_CREATIVE,
                p.inventory.main_hand().0.clone().unwrap_or(mc_loot::EMPTY_STACK),
            )
        })
        .unwrap_or((false, mc_loot::EMPTY_STACK));
    // `DecoratedPotBlock.playerWillDestroy`: the crack lands before the drop, so a
    // cracked pot breaks into sherds. Creative breaks crack it too (`playerWillDestroy`
    // runs in every game mode).
    let state = crate::decorated_pot::player_will_destroy(server, level, pos, state, &tool);
    // `TripWireBlock.playerWillDestroy` (`TripWireBlock`): shears disarm the
    // string before the break, so the hooks see a disarmed wire.
    let state = tripwire_player_will_destroy(server, level, pos, state, &tool, player_id);
    // `PistonHeadBlock.playerWillDestroy` (`PistonHeadBlock`): a creative break
    // of a head destroys its extended base with no drops.
    if creative && state.block().name() == "minecraft:piston_head" {
        beichen_world::blocks::piston::head_player_will_destroy(&mut server.level_ctx(level), pos, state);
    }
    // `ShulkerBoxBlock.playerWillDestroy` (`ShulkerBoxBlock`): a
    // creative break of a non-empty box still drops it with its contents.
    if creative && shulker {
        let has_items = server.level(level).world.block_entity(pos)
            .and_then(|be| be.get_list("Items"))
            .is_some_and(|items| items.iter().any(|tag| beichen_world::items_nbt::stack_from_be(tag).is_some()));
        if has_items {
            let drops = {
                let mut ctx = server.level_ctx(level);
                beichen_world::update::block_drop_list(&mut ctx, pos, state, None, Some(&mc_loot::PRESENT_ENTITY))
            };
            let center = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
            for stack in drops {
                crate::entities::spawn_item_ctor(server, level, center, 10, stack);
            }
        }
    }
    let can_harvest = mc_loot::has_correct_tool_for_drops(state, Some(&tool));
    let harvest = !creative && can_harvest;
    // Breaking the upper half of a door or double plant in Creative (or an
    // unharvestable door in Survival) removes the lower half with drops
    // suppressed so neighbor shape updates never pop a free survival item.
    let double_half_family = state.block().name().ends_with("_door")
        || matches!(
            state.block().name(),
            "minecraft:sunflower"
                | "minecraft:lilac"
                | "minecraft:rose_bush"
                | "minecraft:peony"
                | "minecraft:tall_grass"
                | "minecraft:large_fern"
                | "minecraft:pitcher_plant"
                | "minecraft:tall_seagrass"
        );
    let is_upper_double =
        double_half_family && beichen_world::blocks::prop(state, "half") == Some("upper");
    if is_upper_double && (creative || !can_harvest) {
        let lower = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let lower_state = server.level(level).world.block_state(lower);
        if lower_state.block() == state.block()
            && beichen_world::blocks::prop(lower_state, "half") == Some("lower")
        {
            let suppress = beichen_world::update::flags::UPDATE_CLIENTS
                | beichen_world::update::flags::UPDATE_NEIGHBORS
                | beichen_world::update::flags::UPDATE_SUPPRESS_DROPS;
            let _ = server.set_block(level, lower, mc_data::block::BlockState::AIR, suppress);
        }
    }
    // The lower half pops via neighbor updates when the upper half breaks.
    // Keep that cascade (including fluids, game events and shape updates),
    // but send its loot through the same hook as the targeted half.
    let mut companion_loot = None;
    if harvest && is_upper_double && server.listens(beichen_state::hooks::EventKind::BlockDropItem) {
        let lower = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let other = server.level(level).world.block_state(lower);
        if other.block() == state.block() && beichen_world::blocks::prop(other, "half") == Some("lower") {
            companion_loot = Some((lower, Vec::new()));
        }
    }
    // `ServerPlayerGameMode` captures the BE reference before
    // `playerWillDestroy`; the snapshot here sees modifications to that old
    // entity (e.g. shulker unpack), but does not consume loot RNG yet.
    let drop_snapshot = if harvest {
        beichen_world::update::BlockDropSnapshot::capture(&server.level(level).world, pos, state)
    } else {
        None
    };
    // `BeehiveBlock.playerDestroy` needs the hive's stored occupants, but the
    // block write below drops the BE entry (`sync_be_lists`). Capture them first.
    let hive_stored = if harvest && matches!(state.block().name(), "minecraft:beehive" | "minecraft:bee_nest") {
        server.level(level).world.beehive(pos).cloned()
    } else {
        None
    };
    let silk_touch = mc_loot::enchantment_level(&tool, "minecraft:silk_touch") > 0;
    // `BlockBreakEvent.getExpToDrop()` (Paper `ServerPlayerGameMode`
    // #9): the event is built before the destroy with
    // `event.setExpToDrop(block.getExpDrop(state, level, pos, tool, true))`
    // only when `!isCreative() && hasCorrectToolForDrops(...)` — the same
    // conditions as `harvest` here. The XP seam is separate from the drop
    // seam: Java fires it for every player break (`event.callEvent()` at
    // ), not only when a drop listener exists.
    let exp_override = if harvest && server.listens(beichen_state::hooks::EventKind::BlockBreakExp) {
        let mut g = server.take_game_slot();
        let xp = g
            .as_mut()
            .and_then(|g| g.on_block_break_exp(server.as_host_ops_mut(), player_id, pos, state));
        let _ = server.swap_game_slot(g);
        xp
    } else {
        None
    };
    // `Block.playerWillDestroy` (`Block`): Java clients predict the 2001 break
    // sound+particles locally so vanilla leaves the breaker out; Bedrock clients
    // under server-authoritative block breaking rely on the server's 2001 event.
    let break_event_exclude = if server
        .players()
        .players
        .get(&player_id)
        .is_some_and(|p| p.conn.is_bedrock())
    {
        None
    } else {
        Some(player_id)
    };
    let broke = {
        let mut ctx = server.level_ctx(level);
        ctx.companion_loot = companion_loot.as_mut();
        ctx.destroy_block_with_drop_exp_bypass(
            pos, false, false, Some(player_id), None, None, break_event_exclude, creative,
        )
    };
    if !broke {
        // Paper's permanent block guard re-sends the predicted client state.
        sync_block(server, level, pos);
        actions::block(server, player_id, pos, state.0, Action::Abort);
        return;
    }
    actions::block(server, player_id, pos, state.0, Action::Break);
    // `LevelCtx::set_block` (the `LevelChunk.setBlockState` funnel, `LevelChunk`) has
    // already forgotten the removed block entity's opener counter, lid audience and recount.
    // `MovingPistonBlock.destroy` (`MovingPistonBlock`), run by
    // `ServerPlayerGameMode.destroyBlock` after the write (`ServerPlayerGameMode`).
    if state.block().name() == "minecraft:moving_piston" {
        beichen_world::blocks::piston::moving_piston_destroy(&mut server.level_ctx(level), pos, state);
    }
    if creative {
        return;
    }
    // `ItemStack.mineBlock` → `Item.mineBlock` (`Item`):
    // `hurtAndBreak(tool.damagePerBlock)` when the block's destroy speed is
    // non-zero, or when shears mine zero-hardness shearable blocks (tripwire,
    // grass, vines, glow lichen, hanging roots, dead bush, etc.).
    let shears_zero_hardness = tool.item.name() == "minecraft:shears"
        && matches!(
            state.block().name(),
            "minecraft:tripwire"
                | "minecraft:short_grass"
                | "minecraft:tall_grass"
                | "minecraft:fern"
                | "minecraft:large_fern"
                | "minecraft:dead_bush"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:hanging_roots"
                | "minecraft:nether_sprouts"
                | "minecraft:twisting_vines"
                | "minecraft:twisting_vines_plant"
                | "minecraft:weeping_vines"
                | "minecraft:weeping_vines_plant"
                | "minecraft:cave_vines"
                | "minecraft:cave_vines_plant"
                | "minecraft:pale_hanging_moss"
                | "minecraft:bush"
                | "minecraft:firefly_bush"
                | "minecraft:short_dry_grass"
                | "minecraft:tall_dry_grass"
                | "minecraft:leaf_litter"
        );
    if let Some(per_block) = mc_loot::tool_damage_per_block(&tool) {
        if per_block > 0 && (state.physics().destroy_speed != 0.0 || shears_zero_hardness) {
            crate::items::hurt_hand(server, player_id, 0, per_block);
        }
    }
    if !harvest {
        return;
    }
    // `Block.playerDestroy` (Block): statistics and exhaustion
    // precede dropResources, and Block spawns loot before XP.
    crate::statistics::award_block_mined(server, player_id, state.block().name());
    beichen_combat::health::cause_exhaustion(server, player_id, 0.005);
    let guest_loot = server.listens(beichen_state::hooks::EventKind::Loot);
    let drop_listener = server.listens(beichen_state::hooks::EventKind::BlockDropItem);
    let mut drops = {
        let mut ctx = server.level_ctx(level);
        drop_snapshot.map(|snapshot| {
            snapshot.drops(&mut ctx, Some(&tool), Some(&mc_loot::PRESENT_ENTITY))
        }).unwrap_or_default()
    };
    if let Some((_, companion)) = companion_loot {
        if drops.is_empty() {
            drops = companion;
        } else {
            drops.extend(companion);
        }
    }
    if guest_loot || drop_listener {
        if guest_loot {
            let table = format!("minecraft:blocks/{}", mc_loot::block_path(state));
            let mut info = beichen_state::hooks::LootInfo {
                table: &table,
                killer: None,
                tool: Some(&tool),
                killed_by_lightning: false,
                victim_is_baby: false,
                drops: &mut drops,
            };
            let mut game = server.take_game_slot();
            if let Some(g) = game.as_mut() {
                g.on_loot_with_host(server.as_host_ops_mut(), &mut info);
            }
            let _ = server.swap_game_slot(game);
        }
        if drop_listener {
            let mut game = server.take_game_slot();
            let allow = game.as_mut().is_none_or(|g| g.on_block_drop_item(server.as_host_ops_mut(), player_id, pos, state, &mut drops));
            let _ = server.swap_game_slot(game);
            if !allow {
                drops.clear();
            }
        }
    }
    {
        let block_drops = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::BLOCK_DROPS,
        );
        let center = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        for stack in drops {
            if block_drops {
                crate::entities::spawn_item_entity(server, level, center, stack);
            } else {
                // `Block.popResource` draws scatter before checking `BLOCK_DROPS`.
                let _ = crate::entities::pop_resource_scatter(&mut server.level_mut(level).world_ticks.random);
            }
        }
        let mut ctx = server.level_ctx(level);
        ctx.spawn_after_break(pos, state, Some(&tool), exp_override, true);
    }
    if hive_stored.is_some() {
        server.beehive_on_player_destroy( player_id, level, pos, state, &tool, silk_touch, hive_stored);
    }
    // The remaining ported `playerDestroy` overrides run after the base drop.
    match state.block().name() {
        "minecraft:turtle_egg" => beichen_world::blocks::turtle_egg::decrease_eggs(&mut server.level_ctx(level), pos, state),
        "minecraft:ice" => beichen_world::blocks::misc::ice_player_destroy(&mut server.level_ctx(level), pos, silk_touch),
        _ => {}
    }
    server.ac_on_block_broken( player_id, pos, state);
}

/// `use_item_on` — vanilla `ServerPlayerGameMode.useItemOn`
/// (`ServerPlayerGameMode`): sneak+filled-hands suppresses
/// `useItemOn`/`useWithoutItem`; otherwise block `useItemOn` (TNT/pumpkin)
/// then MAIN_HAND `useWithoutItem` (menus/doors), then `itemStack.useOn`.
/// Anything that PASSes ends here (vanilla `handleUseItemOn` has no `useItem`
/// tail); the client's following `ServerboundUseItemPacket` runs the item.
/// `ServerGamePacketListenerImpl.handleUseItemOn` (`ServerGamePacketListenerImpl`):
/// the packet's `useItemOn` result, then — when it consumed the action — `ANY_BLOCK_USE` with the
/// clicked cell and the hand's stack, which passes the live stack (placement has
/// already shrunk it).
/// All hit coordinates must pass the strict bound at
/// `ServerGamePacketListenerImpl`.
pub fn handle_use_item_on(server: &mut beichen_state::ServerState, player_id: i32, hit: mc_protocol::BlockHitResult, sequence: i32, hand: i32) {
    let _ = handle_use_item_on_consumed(server, player_id, hit, sequence, hand);
}

/// Same as [`handle_use_item_on`], returning whether the block/item-on-block interaction
/// was consumed (used by Bedrock `UseItemOn` to fall back to `items::handle_use_item`
/// when `false`).
pub fn handle_use_item_on_consumed(server: &mut beichen_state::ServerState, player_id: i32, hit: mc_protocol::BlockHitResult, sequence: i32, hand: i32) -> bool {
    // `ServerGamePacketListenerImpl.handleUseItemOn`
    // (`ServerGamePacketListenerImpl`):
    // the sequence ack comes FIRST, before every gate below.
    ack_block_changes_up_to(server, player_id, sequence);
    //  — `if (this.player.isWithinBlockInteractionRange(pos, 1.0))`.
    // An out-of-reach click does NOTHING: no `useItemOn`, no swing, no
    // `ANY_BLOCK_USE`, and neither of the two re-asserts; the
    // sequence above is still acked so the client's prediction settles. Reach is
    // the `minecraft:block_interaction_range` attribute (4.5, +0.5 in creative)
    // plus the 1.0 verification buffer — see `gameplay::interaction_range`.
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return false };
    if !reach.within_block(hit.pos, beichen_combat::interaction_range::BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER) {
        return false;
    }
    //  — the hit location must be within 1.0000001 of the block
    // centre on EVERY axis. A positive, strict comparison also rejects NaN.
    const HIT_LOCATION_LIMIT: f64 = 1.0000001;
    let valid_location = (hit.cursor.x - 0.5).abs() < HIT_LOCATION_LIMIT
        && (hit.cursor.y - 0.5).abs() < HIT_LOCATION_LIMIT
        && (hit.cursor.z - 0.5).abs() < HIT_LOCATION_LIMIT;
    if !valid_location {
        return false;
    }
    // `ServerGamePacketListenerImpl.handleUseItemOn`: `level.mayInteract(player, pos)` refuses a use whose
    // clicked block is outside the world border (`ServerLevel`). Nothing runs for it: no `useItemOn`, no
    // swing, no `ANY_BLOCK_USE`. The two block re-asserts below still go out.
    let player_level = server.player_level(player_id);
    let result = if server.level(player_level).border.is_within(hit.pos) {
        use_item_on_inner(server, player_id, hit, hand)
    } else {
        InteractionResult::Fail
    };
    let consumed = result.consumes_action();
    // `ServerGamePacketListenerImpl.handleUseItemOn` / : the swing
    // comes before the block-update re-asserts below. Only `Success`/`SuccessServer` swing;
    // the block arms return their own vanilla result (`use_item_on_block`,
    // `try_open_block_menu`, `use_without_item_blocks`), and placement returns `items::use_on`'s.
    match result {
        InteractionResult::Success => crate::items::interact_swing(
            server,
            player_id,
            hand as u8,
            crate::entities::Prediction::Predicted,
        ),
        InteractionResult::SuccessServer => crate::items::interact_swing(
            server,
            player_id,
            hand as u8,
            crate::entities::Prediction::ServerOnly,
        ),
        _ => {}
    }
    // `ServerGamePacketListenerImpl.handleUseItemOn` ends the handled branch with
    // two unconditional re-asserts (`ServerGamePacketListenerImpl`):
    //
    //   this.send(new ClientboundBlockUpdatePacket(level, pos));
    //   this.send(new ClientboundBlockUpdatePacket(level, pos.relative(direction)));
    //
    // i.e. the clicked cell and the cell on the clicked face, sent to the acting
    // player whether the interaction succeeded, PASSed or FAILed. They are the
    // client-prediction rollback: the client may have predicted a placement, and
    // these two cells are the only ones an `useItemOn` can change. Without them
    // the client keeps a predicted block the server refused, and packet_diff
    // `bucket` read 2 `block_change` where the oracle sends 4 (source + flow,
    // plus these two). Only handled packets reach here (`hasClientLoaded`).
    if server.players().players.get(&player_id).is_some_and(|p| p.has_client_loaded()) {
        for pos in [hit.pos, adjacent(hit.pos, hit.direction)] {
            send_block_update_to(server, player_id, pos);
        }
    }
    if consumed {
        let tool = held_in_hand(server, player_id, hand as u8).unwrap_or(mc_protocol::item::ItemStack {
            item: mc_data::item::Item::AIR,
            count: 0,
            patch: Default::default(),
        });
        crate::advancements::block_use(
            server,
            player_id,
            mc_advancements::TriggerKind::AnyBlockUse,
            hit.pos,
            Some(&tool),
        );
    }
    consumed
}

/// `Consume` on `true`, `TRY_WITH_EMPTY_HAND` on `false`: the `useItemOn` arms, whose miss
/// falls through to the empty-hand pass (`ServerPlayerGameMode`).
fn success_or_try(consumed: bool) -> InteractionResult {
    if consumed {
        InteractionResult::Success
    } else {
        InteractionResult::TryWithEmptyHand
    }
}

/// `SUCCESS` on `true`, `PASS` on `false`: the `useWithoutItem` arms, whose miss passes the
/// click on to the item (`ServerPlayerGameMode`).
fn success_or_pass(consumed: bool) -> InteractionResult {
    if consumed {
        InteractionResult::Success
    } else {
        InteractionResult::Pass
    }
}

fn use_item_on_inner(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hit: mc_protocol::BlockHitResult,
    hand: i32,
) -> InteractionResult {
    // (The `ackBlockChangesUpTo` that precedes this call lives in
    // [`handle_use_item_on`]: vanilla acks, before its reach gates.)
    // `PlayerInteractEvent`'s `getClickedBlock()` for the `use_item` packet
    // that follows this click (`ServerGamePacketListenerImpl`
    // then the client's `ServerboundUseItemPacket`). Vanilla reads
    // `getHitResult()`; the port keeps the cell so the same-tick `ItemUse`
    // hook sees the block the player right-clicked
    // (`GoatHornAbilityScen`). One `BlockPos` write per click.
    let click_tick = server.core().tick_count;
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.last_use_on = Some((hit.pos, click_tick));
    }
    // `PlayerInteractEvent` (RIGHT_CLICK_BLOCK) — Bukkit fires it before
    // `useItemOn`/`useWithoutItem`; a cancel leaves nothing to place or open
    // (`ServerPlayerGameMode.useItemOn` early-out). This is the single
    // interact gate for every block (the chest menu path used to carry its
    // own copy).
    if server.listens(beichen_state::hooks::EventKind::BlockInteract) {
        let mut g = server.take_game_slot();
        let allowed = g
            .as_mut()
            .map(|g| g.on_block_interact_faced(server.as_host_ops_mut(), player_id, hit.pos, hit.direction, hand))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allowed {
            return InteractionResult::Fail;
        }
    }
    let spectator = server
        .players().players
        .get(&player_id)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
        .unwrap_or(false);
    if spectator {
        // `ServerPlayerGameMode.useItemOn` (`ServerPlayerGameMode`): a spectator's
        // menu opens with CONSUME (so the packet's `ANY_BLOCK_USE` fires) but the empty-hand
        // trigger does not — that call sits in the non-spectator branch only.
        return if try_open_block_menu(server, player_id, hit.pos, hand).consumes_action() {
            InteractionResult::Consume
        } else {
            InteractionResult::Fail
        };
    }
    let (sneaking, hands_full, dead) = server
        .players().players
        .get(&player_id)
        .map(|p| {
            let full = p.inventory.main_hand().0.is_some() || p.inventory.offhand().0.is_some();
            (p.input_shift, full, p.dead)
        })
        .unwrap_or((false, false, true));
    if dead {
        return InteractionResult::Fail;
    }
    let suppress = sneaking && hands_full;
    let hand_u = hand as u8;
    if !suppress {
        let used = held_in_hand(server, player_id, hand_u);
        let on_block = use_item_on_block(server, player_id, hand_u, hit);
        if on_block.consumes_action() {
            // `ServerPlayerGameMode.useItemOn` (`ServerPlayerGameMode`): an accepted block
            // use fires `ITEM_USED_ON_BLOCK` with the stack as it was before the use.
            if let Some(used) = used.as_ref() {
                crate::advancements::used_on_block(
                    server,
                    player_id,
                    mc_advancements::TriggerKind::ItemUsedOnBlock,
                    hit.pos,
                    used,
                );
            }
            // Paper `ServerGamePacketListenerImpl` #45
            // (`handleUseItemOn`, after the accepted interaction — the same
            // spot the "too far away" warning was removed from): force the
            // equipment/attribute refresh when
            // `GlobalConfiguration.unsupportedSettings
            // .updateEquipmentOnPlayerActions` is on (Paper default; vanilla
            // has no hook). Repeated verbatim at every success exit below.
            if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
                beichen_combat::health::detect_equipment_updates(server, player_id);
            }
            return on_block;
        }
        // `TryEmptyHandInteraction` only on MAIN_HAND.
        if matches!(on_block, InteractionResult::TryWithEmptyHand) && hand == 0 {
            let without = try_open_block_menu(server, player_id, hit.pos, hand);
            if without.consumes_action() {
                // `ServerPlayerGameMode.useItemOn`: the block's `useWithoutItem` success
                // (a menu here) raises `DEFAULT_BLOCK_USE` before returning.
                crate::advancements::block_use(
                    server,
                    player_id,
                    mc_advancements::TriggerKind::DefaultBlockUse,
                    hit.pos,
                    None,
                );
                if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
                    beichen_combat::health::detect_equipment_updates(server, player_id);
                }
                return without;
            }
            let level = server.player_level(player_id);
            let st = server.level(level).world.block_state(hit.pos);
            // Bed / respawn-anchor `useWithoutItem` (BedBlock,
            // RespawnAnchorBlock) run before the door toggle.
            let without = use_without_item_blocks(server, player_id, hit, st);
            if without.consumes_action() {
                crate::advancements::block_use(
                    server,
                    player_id,
                    mc_advancements::TriggerKind::DefaultBlockUse,
                    hit.pos,
                    None,
                );
                if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
                    beichen_combat::health::detect_equipment_updates(server, player_id);
                }
                return without;
            }
            // Iron doors/trapdoors require redstone; skip the wooden-door toggle.
            let bn = st.block().name();
            if bn != "minecraft:iron_door" && bn != "minecraft:iron_trapdoor" {
                let was_open = st.property("open") == Some("true");
                let mut ctx = server.level_ctx(level);
                if beichen_world::blocks::on_use_without_item(&mut ctx, hit.pos, st) {
                    // `DoorBlock.useWithoutItem` (`DoorBlock`),
                    // `TrapDoorBlock.playSound` and
                    // `FenceGateBlock.useWithoutItem`
                    // (`FenceGateBlock`) post
                    // `player, isOpen(state) ? BLOCK_OPEN : BLOCK_CLOSE, pos`
                    // after the toggle and its sound.
                    // `RepeaterBlock.useWithoutItem` (`RepeaterBlock`) posts no
                    // door game event: only doors and gates announce the toggle.
                    if !beichen_world::blocks::diode::is_diode(st) {
                        let event = if was_open {
                            beichen_world::game_event::GameEvent::BLOCK_CLOSE
                        } else {
                            beichen_world::game_event::GameEvent::BLOCK_OPEN
                        };
                        ctx.game_event_at(
                            event,
                            hit.pos,
                            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
                        );
                    }
                    drop(ctx);
                    // `DoorBlock.toggle`/`TrapDoorBlock.toggle`/`FenceGateBlock`'s
                    // `playSound` (`DoorBlock`, `TrapDoorBlock`,
                    // `FenceGateBlock`) — the player path plays it too, not
                    // only the redstone-driven one.
                    play_toggle_sound(server, level, hit.pos, st, !was_open, Some(player_id));
                    // `ComparatorBlock.useWithoutItem` (`ComparatorBlock`):
                    // `COMPARATOR_CLICK` at volume 0.3, pitch 0.55 once cycled to subtract
                    // (else 0.5), `SoundSource.BLOCKS`, except the player.
                    if beichen_world::blocks::diode::is_comparator(st) {
                        let pitch = if st.property("mode") == Some("compare") { 0.55 } else { 0.5 };
                        let center = mc_data::math::Vec3::new(hit.pos.x as f64 + 0.5, hit.pos.y as f64 + 0.5, hit.pos.z as f64 + 0.5);
                        crate::entities::broadcast_sound_except(server, level, player_id, "minecraft:block.comparator.click", center, SoundSource::Blocks, 0.3, pitch);
                    }
                    crate::advancements::block_use(
                        server,
                        player_id,
                        mc_advancements::TriggerKind::DefaultBlockUse,
                        hit.pos,
                        None,
                    );
                    if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
                        beichen_combat::health::detect_equipment_updates(server, player_id);
                    }
                    return InteractionResult::Success;
                }
            }
        }
    }
    let Some(stack) = held_in_hand(server, player_id, hand_u) else { return InteractionResult::Fail };
    let on_cd = server
        .players().players
        .get(&player_id)
        .map(|p| stack_on_cooldown_hint(p, &stack))
        .unwrap_or(true);
    if on_cd {
        return InteractionResult::Fail;
    }
    // `ItemStack.useOn` (`ItemStack`): without `mayBuild` the stack must match the clicked
    // block's `can_place_on`, else the whole use PASSes, block placement included (`place_block_item`).
    if !crate::adventure::may_use_item_at(server, player_id, &stack, hit.pos) {
        return InteractionResult::Pass;
    }
    let item_use = crate::items::use_on(server, player_id, hand_u, hit, &stack);
    // ItemStack.useOn awards the original item on success, not on a
    // failed attempt or a use that merely starts a continuous action.
    if matches!(item_use, InteractionResult::Success | InteractionResult::SuccessServer) {
        crate::statistics::award_item_used(server, player_id, stack.item.name());
    }
    // `ServerPlayerGameMode.useItemOn`: an item `useOn` that consumes the action fires
    // `ITEM_USED_ON_BLOCK` at the clicked cell, with the stack as it was before the use.
    if item_use.consumes_action() {
        crate::advancements::used_on_block(
            server,
            player_id,
            mc_advancements::TriggerKind::ItemUsedOnBlock,
            hit.pos,
            &stack,
        );
    }
    // `PASS` / `TRY_WITH_EMPTY_HAND` continue to the placement path; every other result stops it.
    if !matches!(item_use, InteractionResult::Pass | InteractionResult::TryWithEmptyHand) {
        if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
            beichen_combat::health::detect_equipment_updates(server, player_id);
        }
        return item_use;
    }
    if beichen_world::blocks::place::is_place_on_water(stack.item.name()) {
        if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
            beichen_combat::health::detect_equipment_updates(server, player_id);
        }
        if beichen_menu::has_component_id(&stack, mc_data::components::CONSUMABLE) {
            crate::items::use_item(server, player_id, hand_u);
            return InteractionResult::Consume;
        }
        return InteractionResult::Pass;
    }
    // Non-block items PASS here (`Item.useOn` default, Item).
    // Vanilla `handleUseItemOn` (ServerGamePacketListenerImpl)
    // ends at `useItemOn` and never calls `useItem`: after a PASS the client
    // sends its own `ServerboundUseItemPacket` (Minecraft), which
    // `items::handle_use_item` serves. Running the item here too made every
    // bucket/throwable click act twice (a bucket placed by this packet was
    // picked back up by the UseItem that followed).
    if beichen_world::blocks::place::block_for_item(stack.item).is_none()
        && beichen_world::blocks::place::wall_variant(stack.item.name()).is_none()
        // `SolidBucketItem` is a `BlockItem` over `Blocks.POWDER_SNOW`
        // (`Items`) — its block click is a placement.
        && stack.item.name() != "minecraft:powder_snow_bucket"
    {
        return InteractionResult::Pass;
    }
    let placed = place_block_item(server, player_id, hand_u, hit, &stack);
    if placed {
        crate::statistics::award_item_used(server, player_id, stack.item.name());
        // `ServerPlayerGameMode.useItemOn` (`ServerPlayerGameMode`): the item's `useOn`
        // (`BlockItem.useOn`) succeeded, so `ITEM_USED_ON_BLOCK` fires at the clicked cell.
        crate::advancements::used_on_block(
            server,
            player_id,
            mc_advancements::TriggerKind::ItemUsedOnBlock,
            hit.pos,
            &stack,
        );
    }
    if server.core_mut().knobs.base != beichen_paper::KnobBase::Vanilla && server.core_mut().knobs.paper_global.update_equipment_on_player_actions {
        beichen_combat::health::detect_equipment_updates(server, player_id);
    }
    if placed {
        InteractionResult::Success
    } else if beichen_menu::has_component_id(&stack, mc_data::components::CONSUMABLE) {
        // Vanilla `BlockItem.useOn`: when placement fails on an edible/consumable
        // `BlockItem` (carrots, potatoes, sweet_berries, glow_berries, or custom
        // consumable blocks), start consuming directly so eating works while aiming
        // at non-plantable blocks.
        crate::items::use_item(server, player_id, hand_u);
        InteractionResult::Consume
    } else {
        InteractionResult::Fail
    }
}

fn held_in_hand(server: &beichen_state::ServerState, eid: i32, hand: u8) -> Option<mc_protocol::item::ItemStack> {
    let p = server.players().players.get(&eid)?;
    p.inventory.slots.get(crate::items::hand_slot(p, hand))?.0.clone()
}

fn stack_on_cooldown_hint(p: &beichen_player::Player, stack: &mc_protocol::item::ItemStack) -> bool {
    p.item_cooldowns.contains_key(stack.item.name())
}

/// `TntBlock.useItemOn` (flint/charge primes) + `PumpkinBlock.useItemOn`
/// (shears carve). Runs before `itemStack.useOn`.
fn use_item_on_block(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: mc_protocol::BlockHitResult) -> InteractionResult {
    let level = server.player_level(eid);
    let Some(stack) = held_in_hand(server, eid, hand) else {
        // `ServerPlayerGameMode` runs `useItemOn` with the empty hand too. Only a
        // shelf answers it (a stored item comes out of the clicked slot); every other block
        // keeps the `BlockBehaviour` default TRY_WITH_EMPTY_HAND, so `useWithoutItem` runs.
        let clicked = server.level(level).world.block_state(hit.pos);
        if beichen_world::blocks::copper_golem_statue::is_statue(clicked.block().name()) {
            // `CopperGolemStatueBlock.useItemOn` runs with the empty hand too (`ServerPlayerGameMode`).
            return success_or_try(crate::copper_golem_statue::use_item_on(server, eid, hand, hit.pos, None));
        }
        if beichen_world::shelf::is_shelf(clicked.block().name()) {
            return crate::shelf::use_item_on(server, eid, hand, &hit, &beichen_world::items_nbt::empty_stack());
        }
        // `RedStoneOreBlock.useItemOn` (`RedStoneOreBlock`) with the empty hand: `interact` lights the
        // ore, and an empty stack is no BlockItem, so the result is SUCCESS.
        if beichen_world::blocks::redstone::is_redstone_ore(clicked.block().name()) {
            beichen_world::blocks::redstone::ore_interact(&mut server.level_ctx(level), hit.pos, clicked);
            return InteractionResult::Success;
        }
        let empty = beichen_world::items_nbt::empty_stack();
        // `LecternBlock.useItemOn` and `RespawnAnchorBlock.useItemOn` run with the
        // empty hand too: a bookless lectern PASSes an empty main hand
        // (`LecternBlock`), and off-hand fuel PASSes an anchor
        // (`RespawnAnchorBlock`).
        if clicked.block().name() == "minecraft:lectern" {
            let lectern = crate::lectern::use_lectern(server, eid, hand, hit.pos, &empty);
            if !matches!(lectern, InteractionResult::TryWithEmptyHand) {
                return lectern;
            }
        }
        if clicked.block().name() == "minecraft:respawn_anchor" {
            let anchor = respawn_anchor_use_item_on(server, eid, hand, hit.pos, &empty);
            if !matches!(anchor, InteractionResult::TryWithEmptyHand) {
                return anchor;
            }
        }
        return InteractionResult::TryWithEmptyHand;
    };
    let name = stack.item.name();
    let clicked = server.level(level).world.block_state(hit.pos);
    let clicked_name = clicked.block().name();
    // `NoteBlock.useItemOn` (`NoteBlock`): a mob head (`#noteblock_top_instruments`)
    // on the UP face PASSes into the placement path, so the head lands on the note block instead
    // of tuning it; anything else keeps the `TRY_WITH_EMPTY_HAND` default.
    if clicked_name == "minecraft:note_block"
        && hit.direction == beichen_world::blocks::dir::UP
        && mc_data::tags::item_contains("noteblock_top_instruments", stack.item.0)
    {
        return InteractionResult::Pass;
    }
    // `RedStoneOreBlock.useItemOn` (`RedStoneOreBlock`): `interact` lights the ore, then a BlockItem
    // PASSes into the placement path (which refuses an unreplaceable target) and any other item is SUCCESS.
    if beichen_world::blocks::redstone::is_redstone_ore(clicked_name) {
        beichen_world::blocks::redstone::ore_interact(&mut server.level_ctx(level), hit.pos, clicked);
        return if beichen_world::blocks::place::block_for_item(stack.item).is_some() {
            InteractionResult::Pass
        } else {
            InteractionResult::Success
        };
    }
    if beichen_world::blocks::copper_golem_statue::is_statue(clicked_name)
        && crate::copper_golem_statue::use_item_on(server, eid, hand, hit.pos, Some(&stack))
    {
        return InteractionResult::Success;
    }
    // `AbstractCauldronBlock.useItemOn` — the cauldron interaction table
    // (bucket/bottle paths).
    if clicked_name.ends_with("cauldron") {
        return crate::cauldron::use_cauldron(server, eid, hand, hit.pos, &stack);
    }
    // `CampfireBlock.useItemOn` — food placement (non-inputs fall through to
    // the empty-hand pass, like `TRY_WITH_EMPTY_HAND`).
    if clicked_name.ends_with("campfire") {
        // This is a block interaction, not the shovel's own useOn. It
        // wears the tool but does not increment the shovel use counter.
        if let Some(result) = crate::items::douse_campfire_use_item_on(server, eid, hand, hit, &stack) {
            return result;
        }
        let campfire = crate::campfire::use_campfire(server, eid, hand, hit.pos, &stack);
        if campfire.consumes_action() {
            return campfire;
        }
    }
    if clicked_name == "minecraft:tnt"
        && matches!(name, "minecraft:flint_and_steel" | "minecraft:fire_charge")
    {
        let primed = beichen_world::blocks::misc::prime_tnt(&mut server.level_ctx(level), hit.pos, Some(eid));
        if primed {
            server.set_block(level, hit.pos, mc_data::block::BlockState::AIR, beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE);
            if name == "minecraft:flint_and_steel" {
                crate::items::hurt_hand(server, eid, hand, 1);
            } else {
                crate::items::consume_one(server, eid, hand);
            }
        }
        return if primed {
            InteractionResult::Success
        } else {
            InteractionResult::Pass
        };
    }
    // `RespawnAnchorBlock.useItemOn` (`RespawnAnchorBlock`):
    // glowstone charges the anchor; a non-fuel main hand with fuel in the
    // off hand PASSes (the main-hand item's `useOn` still runs).
    if clicked_name == "minecraft:respawn_anchor" {
        let anchor = respawn_anchor_use_item_on(server, eid, hand, hit.pos, &stack);
        if !matches!(anchor, InteractionResult::TryWithEmptyHand) {
            return anchor;
        }
    }
    // `SignBlock.useItemOn` (`SignBlock`) — `SignApplicator`
    // items (dye, glow ink, honeycomb) apply to the sign text.
    if clicked_name.contains("sign") && sign_use_item_on(server, eid, hand, hit.pos, &stack) {
        return InteractionResult::Success;
    }
    // `BeehiveBlock.useItemOn` (`BeehiveBlock`): shears or a glass
    // bottle at honey level 5 harvests the hive; anything else (or a hive
    // below level 5) falls through to `super.useItemOn`.
    if matches!(clicked_name, "minecraft:beehive" | "minecraft:bee_nest")
        && server.beehive_use( eid, hand, hit.pos, &stack)
    {
        crate::statistics::award_item_used(server, eid, name);
        return InteractionResult::Success;
    }
    // `VaultBlock.useItemOn` (`VaultBlock`): a non-empty stack on an
    // ACTIVE vault inserts the key (`VaultBlockEntity.Server.tryInsertKey`);
    // anything else is `TRY_WITH_EMPTY_HAND` and falls through.
    if clicked_name == "minecraft:vault"
        && crate::vault::use_item_on(server, eid, hand, hit.pos, &stack)
    {
        return InteractionResult::SuccessServer;
    }
    // `JukeboxBlock.useItemOn` (`JukeboxBlock`): a loaded jukebox
    // is `TRY_WITH_EMPTY_HAND` (collapsing into the `useWithoutItem` eject,
    // ); otherwise `JukeboxPlayable.tryInsertIntoJukebox`
    // (`JukeboxPlayable`) takes a `minecraft:jukebox_playable`
    // stack. Anything else falls through.
    if clicked_name == "minecraft:jukebox"
        && crate::jukebox::use_jukebox(server, eid, hand, hit.pos, &stack)
    {
        return InteractionResult::Success;
    }
    // `LecternBlock.useItemOn` (`LecternBlock`): a
    // `#lectern_books` stack on an empty lectern inserts
    // (`tryPlaceBook`); a loaded lectern consumes the click (the
    // `openScreen` menu has no port).
    if clicked_name == "minecraft:lectern" {
        let lectern = crate::lectern::use_lectern(server, eid, hand, hit.pos, &stack);
        if !matches!(lectern, InteractionResult::TryWithEmptyHand) {
            return lectern;
        }
    }
    // `ChiseledBookShelfBlock.useItemOn` (`ChiseledBookShelfBlock`): a
    // book on a free slot goes in; a non-book or a filled slot re-enters as
    // `useWithoutItem`; an off-face click passes.
    if clicked_name == "minecraft:chiseled_bookshelf" {
        let shelf = crate::chiseled_bookshelf::use_item_on(server, eid, hand, &hit, &stack);
        if !matches!(shelf, InteractionResult::TryWithEmptyHand) {
            return shelf;
        }
    }
    // `DecoratedPotBlock.useItemOn`: a fitting stack goes in; otherwise `TRY_WITH_EMPTY_HAND`.
    if clicked_name == "minecraft:decorated_pot"
        && crate::decorated_pot::use_item_on(server, eid, hand, hit.pos, &stack)
    {
        return InteractionResult::Success;
    }
    // `ShelfBlock.useItemOn` (`ShelfBlock`): the held stack swaps
    // with the clicked slot; an off-face click passes.
    if beichen_world::shelf::is_shelf(clicked_name) {
        return crate::shelf::use_item_on(server, eid, hand, &hit, &stack);
    }
    // `ComposterBlock.useItemOn` (`ComposterBlock`): a
    // compostable item on a composter below level 8 is consumed (the use
    // succeeds even at level 7 without taking the item); anything else
    // falls through to the empty-hand pass (`TRY_WITH_EMPTY_HAND`), which
    // extracts the bone meal at level 8.
    if clicked_name == "minecraft:composter" {
        if let Some(layers) = beichen_world::blocks::misc::compostable_layers(name) {
            let level = server.player_level(eid);
            let state = clicked;
            let fill = beichen_world::blocks::misc::composter_level(state);
            if fill < 8 {
                if fill < 7 {
                    // `level.levelEvent(1500, pos, state != newState ? 1 : 0)`
                    // after `addItem`.
                    let new_state = beichen_world::blocks::misc::composter_add_item(
                        &mut server.level_ctx(level),
                        hit.pos,
                        state,
                        &layers,
                        Some(eid),
                    );
                    server.broadcast_level_event_at(level, 1500, hit.pos, i32::from(new_state != state));
                    // `player.awardStat(ITEM_USED)` (`CompsterBlock`).
                    crate::statistics::award_item_used(server, eid, name);
                    // `itemStack.consume(1, player)`.
                    crate::items::consume_one(server, eid, hand);
                }
                return InteractionResult::Success;
            }
        }
    }
    // `FlowerPotBlock.useItemOn` (`FlowerPotBlock`): a pottable item
    // (`POTTED_BY_CONTENT`) fills the pot; any other item is `TRY_WITH_EMPTY_HAND`
    // and falls through to `use_without_item_blocks` in the main hand.
    if beichen_world::blocks::misc::is_flower_pot(clicked_name) {
        if let Some(potted) = beichen_world::blocks::misc::potted_for_content(name) {
            return flower_pot_fill(
                server,
                eid,
                hand,
                hit.pos,
                clicked_name == "minecraft:flower_pot",
                potted,
            );
        }
    }
    // `CakeBlock.useItemOn` (`CakeBlock`): a `#candles` item on
    // an untouched cake becomes the matching candle cake; anything else is
    // `TRY_WITH_EMPTY_HAND` (falls through to the empty-hand pass).
    if clicked_name == "minecraft:cake" && cake_add_candle(server, eid, hand, hit.pos, clicked, &stack) {
        return InteractionResult::Success;
    }
    if clicked_name == "minecraft:pumpkin" && name == "minecraft:shears" {
        let facing = if hit.direction == 0 || hit.direction == 1 {
            let yaw = server.players().players.get(&eid).map(|p| p.y_rot).unwrap_or(0.0);
            beichen_world::blocks::dir::from_yaw(yaw as f64 + 180.0)
        } else {
            hit.direction
        };
        if let Some(carved) = mc_data::block::Block::from_name("minecraft:carved_pumpkin") {
            let st = beichen_world::blocks::set(carved.default_state(), "facing", beichen_world::blocks::dir::name(facing));
            server.set_block(level, hit.pos, st, beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE);
            crate::entities::broadcast_sound(
                server,
                level,
                "minecraft:block.pumpkin.carve",
                mc_data::math::Vec3::new(hit.pos.x as f64 + 0.5, hit.pos.y as f64 + 0.5, hit.pos.z as f64 + 0.5),
                SoundSource::Blocks,
                1.0,
                1.0,
            );
            if beichen_world::gamerules::get_bool(
                &server.core().gamerules,
                beichen_world::gamerules::rules::BLOCK_DROPS,
            ) {
                let drops = roll_block_interact_loot(server, level, "minecraft:carve/pumpkin", hit.pos, clicked, Some(&stack), Some(eid));
                for seeds in drops {
                    // `dropFromBlockInteractLootTable` over `minecraft:carve/pumpkin` (`PumpkinBlock`): each stack
                    // spawns at the carve-direction offset `0.5 + step * 0.65` / `+0.1` with velocity
                    // `(0.05 * stepX + random * 0.02, 0.05, 0.05 * stepZ + random * 0.02)` (`level.getRandom()`).
                    let (dx, _, dz) = beichen_world::blocks::dir::step(facing);
                    let (r1, r2) = {
                        let mut ctx = server.level_ctx(level);
                        let rng = &mut beichen_world::LevelAccess::world_ticks_mut(&mut ctx).random;
                        (rng.next_double(), rng.next_double())
                    };
                    crate::entities::spawn_item_entity_exact(
                        server,
                        level,
                        mc_data::math::Vec3::new(
                            hit.pos.x as f64 + 0.5 + dx as f64 * 0.65,
                            hit.pos.y as f64 + 0.1,
                            hit.pos.z as f64 + 0.5 + dz as f64 * 0.65,
                        ),
                        mc_data::math::Vec3::new(
                            0.05 * dx as f64 + r1 * 0.02,
                            0.05,
                            0.05 * dz as f64 + r2 * 0.02,
                        ),
                        seeds,
                    );
                }
            }
            crate::items::hurt_hand(server, eid, hand, 1);
            crate::statistics::award_item_used(server, eid, name);
            // `level.gameEvent(player, SHEAR, pos)` (`PumpkinBlock`).
            server.level_ctx(level).game_event_at(
                beichen_world::game_event::GameEvent::SHEAR,
                hit.pos,
                beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
            );
        }
        return InteractionResult::Success;
    }
    InteractionResult::TryWithEmptyHand
}

/// `RespawnAnchorBlock.useItemOn` (`RespawnAnchorBlock`): glowstone
/// charges the anchor (`SUCCESS`). A non-fuel main hand with glowstone in the
/// off hand and room to charge PASSes: the main-hand item's `useOn`
/// still runs and `useWithoutItem` is never called. Anything else is
/// `TRY_WITH_EMPTY_HAND`.
fn respawn_anchor_use_item_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    pos: BlockPos,
    stack: &mc_protocol::item::ItemStack,
) -> InteractionResult {
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(pos);
    let charge = block_prop_int(state, "charges");
    if stack.item.name() == "minecraft:glowstone" && charge < 4 {
        charge_respawn_anchor(server, level, Some(eid), pos, state, charge);
        crate::items::consume_one(server, eid, hand);
        return InteractionResult::Success;
    }
    if hand == 0 && charge < 4 && offhand_is_glowstone(server, eid) {
        return InteractionResult::Pass;
    }
    InteractionResult::TryWithEmptyHand
}

/// Whether the player's off hand holds glowstone (the `offhand` check of
/// `RespawnAnchorBlock`).
fn offhand_is_glowstone(server: &beichen_state::ServerState, eid: i32) -> bool {
    server.players().players.get(&eid).is_some_and(|p| {
        p.inventory
            .offhand()
            .0
            .as_ref()
            .is_some_and(|s| s.item.name() == "minecraft:glowstone")
    })
}

/// `RespawnAnchorBlock.charge` (`RespawnAnchorBlock`):
/// `charges + 1` written with flags 3, the `gameEvent(BLOCK_CHANGE)`
///  and then the `charge` sound at the block centre.
pub fn charge_respawn_anchor(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    eid: Option<i32>,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    charge: i32,
) {
    let next = beichen_world::blocks::set(state, "charges", &(charge + 1).to_string());
    server.set_block(
        level,
        pos,
        next,
        beichen_world::update::flags::UPDATE_NEIGHBORS | beichen_world::update::flags::UPDATE_CLIENTS,
    );
    // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(sourceEntity, newState))`
    // (`RespawnAnchorBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of(eid, Some(next)),
    );
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.respawn_anchor.charge",
        block_center(pos),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
}

/// `state.getValue(charges)` — a missing property reads 0 (the vanilla
/// `IntegerProperty` default for the anchor).
fn block_prop_int(state: mc_data::block::BlockState, key: &str) -> i32 {
    beichen_world::blocks::prop(state, key).and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn block_center(pos: BlockPos) -> mc_data::math::Vec3 {
    mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `useWithoutItem` dispatch for beds, respawn anchors and the candle
/// family — the empty-hand arm of `ServerPlayerGameMode.useItemOn`
/// (`ServerPlayerGameMode`). Returns the arm's result: `SUCCESS`,
/// `SUCCESS_SERVER` or `CONSUME` when the block consumed the click, `PASS` otherwise.
fn use_without_item_blocks(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hit: mc_protocol::BlockHitResult,
    state: mc_data::block::BlockState,
) -> InteractionResult {
    let pos = hit.pos;
    let name = state.block().name();
    if name == "minecraft:respawn_anchor" {
        return respawn_anchor_use_without_item(server, player_id, pos, state);
    }
    // `JukeboxBlock.useWithoutItem` (`JukeboxBlock`): a loaded
    // jukebox pops its record out.
    if name == "minecraft:jukebox" {
        return success_or_pass(crate::jukebox::eject_record(server, player_id, pos));
    }
    // `LecternBlock.useWithoutItem` (`LecternBlock`): a loaded
    // lectern opens (no menu port, still consumed); an empty one is CONSUME.
    if name == "minecraft:lectern" {
        return crate::lectern::use_lectern_empty(server, player_id, pos);
    }
    // `NoteBlock.useWithoutItem` (`NoteBlock`): cycle the note and play it.
    if crate::note_block::is_note_block(name) {
        return success_or_pass(crate::note_block::use_without_item(server, player_id, pos));
    }
    // `ChiseledBookShelfBlock.useWithoutItem` (`ChiseledBookShelfBlock`):
    // a filled slot gives its book back, an empty one is consumed.
    if crate::chiseled_bookshelf::is_chiseled(name) {
        return crate::chiseled_bookshelf::use_without_item(server, player_id, &hit);
    }
    // `DecoratedPotBlock.useWithoutItem`: the failed-insert sound and a NEGATIVE wobble.
    if name == "minecraft:decorated_pot" {
        return success_or_pass(crate::decorated_pot::use_without_item(server, player_id, pos));
    }
    // `FlowerPotBlock.useWithoutItem` (`FlowerPotBlock`).
    if beichen_world::blocks::misc::is_flower_pot(name) {
        return flower_pot_use_without_item(server, player_id, pos, state);
    }
    if name.ends_with("_bed") {
        return bed_use_without_item(server, player_id, pos);
    }
    // `SignBlock.useWithoutItem` (`SignBlock`); wall and hanging signs share it.
    if name.ends_with("_sign") {
        return sign_use_without_item(server, player_id, pos);
    }
    // `ButtonBlock.useWithoutItem` (`ButtonBlock`).
    if state.block().is_in_tag("minecraft:buttons") {
        return button_use_without_item(server, player_id, pos, state);
    }
    // `LeverBlock.useWithoutItem` (`LeverBlock`): the server pulls the lever (no player).
    if name == "minecraft:lever" {
        let level = server.player_level(player_id);
        beichen_world::blocks::redstone::lever_pull(&mut server.level_ctx(level), pos, state);
        return InteractionResult::Success;
    }
    // `DaylightDetectorBlock.useWithoutItem` (`DaylightDetectorBlock`): `mayBuild` gates the toggle (else
    // `super.useWithoutItem`, PASS); a click flips `INVERTED` and is a SUCCESS.
    if name == "minecraft:daylight_detector" {
        if !may_build(server, player_id) {
            return InteractionResult::Pass;
        }
        let level = server.player_level(player_id);
        beichen_world::blocks::redstone::daylight_use_without_item(&mut server.level_ctx(level), pos, state, player_id);
        return InteractionResult::Success;
    }
    // `RedstoneWireBlock.useWithoutItem` (`RedstoneWireBlock`): the `mayBuild` gate, then the
    // dot/cross toggle, which is a SUCCESS only when the wire changes.
    if beichen_world::blocks::redstone_wire::is_wire(state) {
        if !may_build(server, player_id) {
            return InteractionResult::Pass;
        }
        let level = server.player_level(player_id);
        return success_or_pass(beichen_world::blocks::redstone_wire::use_without_item(
            &mut server.level_ctx(level),
            pos,
            state,
        ));
    }
    // `BellBlock.useWithoutItem` → `onHit`: only a click
    // under the bell body on its proper side rings it (`isProperHit`,
    // ): the click's y within the cell must be <= 0.8124 and the
    // clicked axis must match the attachment rule (floor along FACING, walls
    // across it, ceiling any side).
    if name == "minecraft:bell" {
        let click_y = hit.cursor.y;
        if !beichen_world::blocks::bell::is_proper_hit(state, hit.direction, click_y) {
            return InteractionResult::Pass;
        }
        let level = server.player_level(player_id);
        server.mob_block_event(crate::host::MobBlockEvent::VillagerRingBell { level, pos });
        return InteractionResult::Success;
    }
    // `DragonEggBlock.useWithoutItem` (`DragonEggBlock`) & `attack`.
    if name == "minecraft:dragon_egg" {
        let level = server.player_level(player_id);
        dragon_egg_teleport(server, level, pos);
        return InteractionResult::Success;
    }
    // `CakeBlock.useWithoutItem` (`CakeBlock`) → `eat`
    // (`CakeBlock`).
    if name == "minecraft:cake" {
        return success_or_pass(cake_eat(server, player_id, pos, state));
    }
    // `CandleBlock.useItemOn` (`CandleBlock`): empty hand +
    // `mayBuild` + LIT → `AbstractCandleBlock.extinguish`
    // (`AbstractCandleBlock`). The vanilla call runs with the
    // empty hand's `useItemOn` stack; this pass is the main-hand
    // empty-hand arm (`itemStack.isEmpty()` gate).
    if beichen_world::blocks::misc::is_candle_block(state.block()) {
        if may_build(server, player_id)
            && held_in_hand(server, player_id, 0).is_none()
            && state.property("lit") == Some("true")
        {
            let level = server.player_level(player_id);
            candle_extinguish(server, level, pos, state, Some(player_id));
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    // `CandleCakeBlock.useItemOn` (`CandleCakeBlock`): flint
    // and steel / fire charge PASS ( — the item's own `useOn`
    // lights it); an empty hand on the candle half
    // (`candleHit`: hit y fraction > 0.5) extinguishes a lit cake.
    // `CandleCakeBlock.useWithoutItem` eats:
    // `CakeBlock.eat(level, pos, CAKE.defaultBlockState(), player)` — the
    // first bite rewrites the cell as `cake[bites=1]` — then
    // `dropResources(state, ...)`: the candle-cake loot is its candle.
    if beichen_world::blocks::misc::is_candle_cake(state.block()) {
        let held = held_in_hand(server, player_id, 0);
        let igniter = matches!(
            held.as_ref().map(|s| s.item.name()).unwrap_or(""),
            "minecraft:flint_and_steel" | "minecraft:fire_charge"
        );
        if igniter {
            return InteractionResult::Pass;
        }
        if may_build(server, player_id)
            && held.is_none()
            && hit.cursor.y > 0.5
            && state.property("lit") == Some("true")
        {
            let level = server.player_level(player_id);
            candle_extinguish(server, level, pos, state, Some(player_id));
            return InteractionResult::Success;
        }
        // `Blocks.CAKE.defaultBlockState()` — the bites ladder restarts at 0.
        if cake_eat(server, player_id, pos, named_state("minecraft:cake")) {
            let level = server.player_level(player_id);
            beichen_world::update::drop_block_resources(&mut server.level_ctx(level), pos, state, Some(&mc_loot::PRESENT_ENTITY));
            return InteractionResult::Success;
        }
        return InteractionResult::Pass;
    }
    // `CaveVines.use` (`CaveVines`) behind the head's
    // `useWithoutItem` (`CaveVinesBlock`) and the body's
    // (`CaveVinesPlantBlock`): a `BERRIES` cell harvests one
    // glow-berries stack from `minecraft:harvest/cave_vine` and flips
    // `BERRIES` off; `InteractionResult.PASS` keeps the click
    // flowing into the item's own use when there are no berries.
    if matches!(name, "minecraft:cave_vines" | "minecraft:cave_vines_plant") {
        return success_or_pass(cave_vines_harvest(server, player_id, pos, state));
    }
    // `SweetBerryBushBlock.useWithoutItem`
    // (`SweetBerryBushBlock`): `AGE > 1` harvests
    // `minecraft:harvest/sweet_berry_bush` and resets to `AGE = 1`
    // (flag 2); younger bushes PASS.
    if name == "minecraft:sweet_berry_bush" {
        return success_or_pass(sweet_berry_harvest(server, player_id, pos, state));
    }
    // `ComposterBlock.useWithoutItem` (`ComposterBlock`): a full
    // composter (level 8) extracts its bone meal (`extractProduce`,
    // ): the pop at the offset position, then the empty write and
    // `COMPOSTER_EMPTY`; any other level PASSes.
    if name == "minecraft:composter" && beichen_world::blocks::misc::composter_level(state) == 8 {
        let level = server.player_level(player_id);
        let at = beichen_world::blocks::misc::composter_produce_pos(&mut server.level_ctx(level), pos);
        crate::entities::spawn_item_entity(
            server,
            level,
            at,
            mc_protocol::item::ItemStack {
                item: mc_data::item::Item::from_name("minecraft:bone_meal").expect("bone_meal"),
                count: 1,
                patch: Default::default(),
            },
        );
        beichen_world::blocks::misc::composter_extract_produce(&mut server.level_ctx(level), pos, state, Some(player_id));
        return InteractionResult::Success;
    }
    InteractionResult::Pass
}

/// `player.getAbilities().mayBuild` (`PlayerAbilities` — false for
/// adventure/spectator; the sign applicator gate at `SignBlock`).
pub fn may_build(server: &beichen_state::ServerState, player_id: i32) -> bool {
    server
        .players().players
        .get(&player_id)
        .map(|p| {
            p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && p.gamemode != beichen_player::GAMEMODE_ADVENTURE
        })
        .unwrap_or(false)
}

/// `AbstractCandleBlock.extinguish` (`AbstractCandleBlock`):
/// `setLit(false)` (flag 11), one smoke puff at each
/// `getParticleOffsets` cell, `block.candle.extinguish` at
/// the block centre and `gameEvent(BLOCK_CHANGE)`.
pub fn candle_extinguish(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    source: Option<i32>,
) {
    beichen_world::blocks::misc::candle_set_lit(&mut server.level_ctx(level), pos, state, false);
    for &(ox, oy, oz) in beichen_world::blocks::misc::candle_smoke_offsets(state) {
        beichen_combat::fishing::send_particles(
            server,
            level,
            "minecraft:smoke",
            mc_data::math::Vec3::new(pos.x as f64 + ox, pos.y as f64 + oy, pos.z as f64 + oz),
            1,
            mc_data::math::Vec3::new(0.0, 0.10000000149011612, 0.0),
            0.0,
        );
    }
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.candle.extinguish",
        block_center(pos),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        1.0,
    );
    // `level.gameEvent(player, BLOCK_CHANGE, pos)`
    // (`AbstractCandleBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(source),
    );
}

/// `DoorBlock.toggle` / `TrapDoorBlock.toggle` / `FenceGateBlock`'s toggle sound
/// (`DoorBlock`, `TrapDoorBlock`,
/// `FenceGateBlock`): the block-set family's open/close sound at
/// `SoundSource.BLOCKS`, volume 1, pitch `random.nextFloat() * 0.1 + 0.9`.
fn play_toggle_sound(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    open: bool,
    except: Option<i32>,
) {
    use beichen_world::blocks::redstone;
    let name = state.block().name();
    let sound = if name.ends_with("_door") {
        redstone::door_sound(name, open)
    } else if name.ends_with("_trapdoor") {
        redstone::trapdoor_sound(name, open)
    } else if name.ends_with("_fence_gate") {
        redstone::fence_gate_sound(name, open)
    } else {
        return;
    };
    let mut random = server.take_level_random(level);
    let pitch = random.next_float() * 0.1 + 0.9;
    server.put_level_random(level, random);
    if let Some(player_id) = except {
        let center = mc_data::math::Vec3::new(
            pos.x as f64 + 0.5,
            pos.y as f64 + 0.5,
            pos.z as f64 + 0.5,
        );
        crate::entities::broadcast_sound_except(
            server,
            level,
            player_id,
            sound,
            center,
            SoundSource::Blocks,
            1.0,
            pitch,
        );
    } else {
        server.level_ctx(level).broadcast_sound_at(pos, sound, 1.0, pitch);
    }
}

/// The `TRIGGER_BLOCK` half of a block explosion (`BlockState.onExplosionHit`,
/// `ServerExplosion.interactWithBlocks` `ServerExplosion`): the blast
/// destroys nothing, but every interactable block in the radius runs its own override,
/// which this dispatches by family:
///
/// - a wooden door toggles, LOWER half only (`DoorBlock`;
///   `DoorBlock.Type.canOpenByWindCharge()` is false for iron and copper);
/// - a wooden trapdoor toggles (`TrapDoorBlock`);
/// - a fence gate opens/closes (`FenceGateBlock`);
/// - a button presses (`ButtonBlock`);
/// - a lever pulls (`LeverBlock`);
/// - a bell rings (`BellBlock`);
/// - a lit candle or candle cake goes out (`AbstractCandleBlock`).
///
/// Each override first checks `!POWERED` (doors, trapdoors, gates, buttons) or the
/// already-on state (candles), and `Explosion.canTriggerBlocks` gates the family as a
/// whole (the caller passes it, `ServerExplosion`).
pub fn explosion_trigger(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    if state.is_air() {
        return;
    }
    let name = state.block().name();
    let powered = state.property("powered") == Some("true");
    if name.ends_with("_door") {
        // `DoorBlock.Type.canOpenByWindCharge()`: iron and copper doors are
        // redstone-only, and only the lower half carries the toggle.
        if !powered && state.property("half") != Some("upper") && !name.contains("iron") && !name.contains("copper") {
            beichen_world::blocks::attach::door_toggle(&mut server.level_ctx(level), pos, state);
            play_toggle_sound(server, level, pos, state, state.property("open") != Some("true"), None);
        }
        return;
    }
    if name.ends_with("_trapdoor") {
        if !powered && !name.contains("iron") && !name.contains("copper") {
            let open = state.property("open") != Some("true");
            if let Some(next) = state.with_property("open", if open { "true" } else { "false" }) {
                beichen_world::blocks::place(&mut server.level_ctx(level), pos, next);
                play_toggle_sound(server, level, pos, state, open, None);
            }
        }
        return;
    }
    if name.ends_with("_fence_gate") {
        if !powered {
            let open = state.property("open") != Some("true");
            if let Some(next) = state.with_property("open", if open { "true" } else { "false" }) {
                beichen_world::blocks::place(&mut server.level_ctx(level), pos, next);
                play_toggle_sound(server, level, pos, state, open, None);
            }
        }
        return;
    }
    if name.ends_with("_button") {
        if !powered {
            beichen_world::blocks::misc::button_press(&mut server.level_ctx(level), pos, state);
        }
        return;
    }
    if name == "minecraft:lever" {
        beichen_world::blocks::redstone::lever_pull(&mut server.level_ctx(level), pos, state);
        return;
    }
    if name == "minecraft:bell" {
        server.mob_block_event(crate::host::MobBlockEvent::VillagerRingBell { level, pos });
        return;
    }
    if beichen_world::blocks::misc::is_candle_block(state.block())
        || beichen_world::blocks::misc::is_candle_cake(state.block())
    {
        if state.property("lit") == Some("true") {
            // `AbstractCandleBlock.onExplosionHit` passes a null entity to
            // `extinguish`, so the `BLOCK_CHANGE` game event has no source.
            candle_extinguish(server, level, pos, state, None);
        }
    }
}

fn named_state(name: &str) -> mc_data::block::BlockState {
    mc_data::block::Block::from_name(name).expect(name).default_state()
}

/// `DragonEggBlock.teleport` (`DragonEggBlock`): up to 1000 random
/// probes within `dx,dz ∈ [-15, 15], dy ∈ [-7, 7]` inside world bounds and
/// world border; moves the egg to the first air cell found.
fn dragon_egg_teleport(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:dragon_egg" {
        return;
    }
    let spec = server.level_ctx(level).dimension_spec();
    let mut rng = server.game_rng();
    for _ in 0..1000 {
        let target = BlockPos::new(
            pos.x + rng.next_int(16) - rng.next_int(16),
            pos.y + rng.next_int(8) - rng.next_int(8),
            pos.z + rng.next_int(16) - rng.next_int(16),
        );
        if target.y < spec.min_y || target.y >= spec.max_y {
            continue;
        }
        if !server.level(level).border.is_within(target) {
            continue;
        }
        if server.level(level).world.block_state(target).is_air() {
            server.set_block(level, target, state, beichen_world::update::flags::UPDATE_CLIENTS);
            server.set_block(
                level,
                pos,
                mc_data::block::BlockState::AIR,
                beichen_world::update::flags::UPDATE_ALL,
            );
            return;
        }
    }
}

/// `CaveVines.use` (`CaveVines`) — the `BERRIES` harvest:
/// `Block.dropFromBlockInteractLootTable(serverLevel, HARVEST_CAVE_VINE,
/// state, blockEntity, null, sourceEntity, popResource)` (
/// `BuiltInLootTables` = `minecraft:harvest/cave_vine`), then
/// `CAVE_VINES_PICK_BERRIES` at `Mth.randomBetween(random, 0.8F, 1.2F)`
/// (`SoundSource.BLOCKS` = 4), `BERRIES = false` with flag 2
///  and `gameEvent(BLOCK_CHANGE)`.
fn cave_vines_harvest(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> bool {
    if state.property("berries") != Some("true") {
        return false;
    }
    let level = server.player_level(player_id);
    cave_vines_pick(server, level, player_id, pos, state);
    true
}

/// `Block.dropFromBlockInteractLootTable` (`Block`): `table` (a `block_interact` table) with `BLOCK_STATE`
/// `state`, `ORIGIN` at the block centre, `TOOL` = `tool` (`None` is vanilla's `null`), and `INTERACTING_ENTITY` = the
/// player or mob `entity`. Every roll reaches the caller (`named_table_drops_keep_empty`).
pub fn roll_block_interact_loot(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    table: &str,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    tool: Option<&mc_protocol::item::ItemStack>,
    entity: Option<i32>,
) -> Vec<mc_protocol::item::ItemStack> {
    let interacting = entity.and_then(|e| {
        server.player_entity_info(e).or_else(|| server.mob_entity_info(e))
    });
    let tables = server.core().loot_tables.clone();
    let enchantments = server.core().enchantments.clone();
    let sequence = tables.named_random_sequence(table);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&server.core().item_modifiers),
        predicates: Some(&server.core().predicates),
        block_state: Some(state),
        tool,
        interacting_entity: interacting.as_ref(),
        origin: Some([pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5]),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let drops = tables.named_table_drops_keep_empty_with_enchantments(
        table,
        &ctx,
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    drops
}

/// `CaveVines.use` (`CaveVines`) for `source`, a player or a fox (`FoxEatBerriesGoal.pickGlowBerry`):
/// the `HARVEST_CAVE_VINE` loot with no tool (`CaveVines` passes `null`), the pick sound, `BERRIES = false`
/// (flag 2), and `BLOCK_CHANGE` from the source.
pub fn cave_vines_pick(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    source: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) {
    let drops = roll_block_interact_loot(server, level, "minecraft:harvest/cave_vine", pos, state, None, Some(source));
    for stack in drops {
        crate::entities::spawn_item_entity(
            server,
            level,
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            stack,
        );
    }
    let pitch = 0.8 + server.level_mut(level).world_ticks.random.next_float() * 0.4;
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.cave_vines.pick_berries",
        block_center(pos),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        pitch,
    );
    let new = beichen_world::blocks::set(state, "berries", "false");
    server.set_block(level, pos, new, 2);
    // `serverLevel.gameEvent(BLOCK_CHANGE, pos, Context.of(sourceEntity, newState))` (`CaveVines`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(source), Some(new)),
    );
}

/// `SweetBerryBushBlock.useWithoutItem`
/// (`SweetBerryBushBlock`): `AGE > 1` drops
/// `Block.dropFromBlockInteractLootTable(..., HARVEST_SWEET_BERRY_BUSH, ...)`
/// (`BuiltInLootTables` = `minecraft:harvest/sweet_berry_bush`),
/// plays `SWEET_BERRY_BUSH_PICK_BERRIES` at `SoundSource.BLOCKS` with
/// `0.8F + random.nextFloat() * 0.4F` and resets to `AGE = 1`
/// with flag 2. Younger bushes return false (PASS).
fn sweet_berry_harvest(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> bool {
    let age = state.property("age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    if age <= 1 {
        return false;
    }
    let level = server.player_level(player_id);
    let drops = roll_block_interact_loot(server, level, "minecraft:harvest/sweet_berry_bush", pos, state, None, Some(player_id));
    for stack in drops {
        crate::entities::spawn_item_entity(
            server,
            level,
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            stack,
        );
    }
    let pitch = 0.8 + server.level_mut(level).world_ticks.random.next_float() * 0.4;
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.sweet_berry_bush.pick_berries",
        block_center(pos),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        pitch,
    );
    server.set_block(level, pos, beichen_world::blocks::set(state, "age", "1"), 2);
    true
}

/// `CakeBlock.eat` (`CakeBlock`): the `canEat(false)` gate,
/// `foodData.eat(2, 0.1F)`, the `gameEvent(EAT)`, then one
/// `BITES` step (flag 3) or removal at `MAX_BITES` (6,
/// `removeBlock(pos, false)` — no drops) with `gameEvent(BLOCK_DESTROY)`
/// .
fn cake_eat(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, state: mc_data::block::BlockState) -> bool {
    // `player.canEat(false)` (`Player.canEat`, Player:
    // `abilities.invulnerable || canAlwaysEat || needsFood()`).
    let can = server
        .players().players
        .get(&player_id)
        .map(|p| p.food_data.can_eat(false, p.gamemode == beichen_player::GAMEMODE_CREATIVE))
        .unwrap_or(false);
    if !can {
        return false;
    }
    // `player.getFoodData().eat(2, 0.1F)` under `FoodLevelChangeEvent`.
    crate::statistics::award(server, player_id, "minecraft:eat_cake_slice");
    let sat = mc_rules::food::consts::saturation_by_modifier(2, 0.1);
    beichen_combat::health::food_eat_event(server, player_id, 2, sat);
    let level = server.player_level(player_id);
    // `level.gameEvent(player, EAT, pos)` (`CakeBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::EAT,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
    );
    let bites = beichen_world::blocks::prop(state, "bites")
        .and_then(|b| b.parse::<i32>().ok())
        .unwrap_or(0);
    if bites < 6 {
        // `level.setBlock(pos, state.setValue(BITES, bites + 1), 3)`.
        let next = beichen_world::blocks::set(state, "bites", &(bites + 1).to_string());
        server.set_block(level, pos, next, beichen_world::update::flags::UPDATE_ALL);
    } else {
        // `level.removeBlock(pos, false)` — flag 3, no drops.
        server.set_block(level, pos, mc_data::block::BlockState::AIR, beichen_world::update::flags::UPDATE_ALL);
        // `level.gameEvent(player, BLOCK_DESTROY, pos)`.
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_DESTROY,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
    }
    true
}

/// `CakeBlock.useItemOn` (`CakeBlock`): `#candles` +
/// `BITES == 0` + `Block.byItem(item) instanceof CandleBlock` → consume
/// one (`itemStack.consume(1, player)`), play `block.cake.add_candle`, and
/// swap in the `CandleCakeBlock.byCandle` state. Anything else is
/// `TRY_WITH_EMPTY_HAND`.
fn cake_add_candle(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    stack: &mc_protocol::item::ItemStack,
) -> bool {
    if beichen_world::blocks::prop(state, "bites") != Some("0") {
        return false;
    }
    if !mc_data::tags::item_contains("candles", stack.item.0) {
        return false;
    }
    // `Block.byItem(item) instanceof CandleBlock` — the `#candles` items
    // are exactly `minecraft:candle` and the 16 `minecraft:*_candle`s.
    let candle_name = stack.item.name();
    let is_candle = candle_name == "minecraft:candle" || candle_name.ends_with("_candle");
    if !is_candle {
        return false;
    }
    // `CandleCakeBlock.byCandle`: `minecraft:candle_cake` /
    // `minecraft:*_candle_cake`.
    let cake_name = format!("{candle_name}_cake");
    let Some(cake) = mc_data::block::Block::from_name(&cake_name) else { return false };
    crate::statistics::award_item_used(server, eid, candle_name);
    crate::items::consume_one(server, eid, hand);
    crate::entities::broadcast_sound(
        server,
        server.player_level(eid),
        "minecraft:block.cake.add_candle",
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks, // `SoundSource.BLOCKS`
        1.0,
        1.0,
    );
    let level = server.player_level(eid);
    // `level.setBlockAndUpdate(pos, CandleCakeBlock.byCandle(...))` = flag 3.
    server.set_block(level, pos, cake.default_state(), beichen_world::update::flags::UPDATE_ALL);
    // `level.gameEvent(player, BLOCK_CHANGE, pos)` (`CakeBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    true
}

/// `FlowerPotBlock.useItemOn` fill arm (`FlowerPotBlock`): an empty
/// pot takes the plant (`setBlock(pos, newContents, 3)`) and the stack loses one;
/// a pot that already holds a plant CONSUMEs the click without awarding a stat.
fn flower_pot_fill(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, empty: bool, potted: &'static str) -> InteractionResult {
    if !empty {
        return InteractionResult::Consume;
    }
    let level = server.player_level(eid);
    server.set_block(level, pos, named_state(potted), beichen_world::update::flags::UPDATE_ALL);
    crate::statistics::award(server, eid, "minecraft:pot_flower");
    // `level.gameEvent(player, BLOCK_CHANGE, pos)` (`FlowerPotBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    crate::items::consume_one(server, eid, hand);
    InteractionResult::Success
}

/// `FlowerPotBlock.useWithoutItem` (`FlowerPotBlock`): an empty pot
/// CONSUMEs the click; a potted plant goes to the player (`addItem`, else
/// `drop`) and the pot resets to `Blocks.FLOWER_POT` (flag 3).
fn flower_pot_use_without_item(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> InteractionResult {
    let Some(plant) = beichen_world::blocks::misc::pot_content(state.block().name()) else {
        return InteractionResult::Consume;
    };
    let level = server.player_level(player_id);
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name(plant).expect(plant),
        count: 1,
        patch: Default::default(),
    };
    let left = server.players_mut().players.get_mut(&player_id).and_then(|p| p.inventory.add(stack));
    if let Some(left) = left {
        crate::entities::drop_item_from_player(
            server,
            player_id,
            left,
            false,
            false,
            crate::entities::Prediction::Predicted,
        );
    }
    server.set_block(level, pos, named_state("minecraft:flower_pot"), beichen_world::update::flags::UPDATE_ALL);
    // `level.gameEvent(player, BLOCK_CHANGE, pos)` (`FlowerPotBlock`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
    );
    InteractionResult::Success
}

/// `AbstractBedBlock.useWithoutItem` (`AbstractBedBlock`): a bed or
/// straw bed whose block's `BedRule` has `destroy_on_use` is removed (a straw bed
/// with no explosion; a bed with both halves detonated, `minecraft:bad_respawn_point`
/// 5.0F, fire). Otherwise an occupied bed overlays `block.minecraft.bed.occupied`,
/// and a free one starts the sleep (`crate::sleep::start_sleep_in_bed`),
/// whose refusal overlay is sent here. The click is consumed (`SUCCESS_SERVER`),
/// or `CONSUME` on a broken half.
fn bed_use_without_item(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> InteractionResult {
    let level = server.player_level(player_id);
    let bed_block = server.level(level).world.block_state(pos).block();
    let mut pos = pos;
    let mut state = server.level(level).world.block_state(pos);
    if beichen_world::blocks::prop(state, "part") != Some("head") {
        // The foot half resolves to the head (`pos.relative(facing)`).
        let Some(facing) = beichen_world::blocks::prop(state, "facing")
            .and_then(beichen_world::blocks::dir::from_name)
        else {
            return InteractionResult::Consume;
        };
        let (sx, _, sz) = beichen_world::blocks::dir::step(facing);
        pos = BlockPos::new(pos.x + sx, pos.y, pos.z + sz);
        state = server.level(level).world.block_state(pos);
        if state.block() != bed_block {
            // `!state.is(this)` → CONSUME (a broken half never detonates).
            return InteractionResult::Consume;
        }
    }
    // `AbstractBedBlock.useWithoutItem`: the resolved head's `getBedRule`
    // (`AbstractBedBlock`). Straw beds resolve the same way: the base
    // class handles the click and `StrawBedBlock` overrides neither method.
    let rule = crate::sleep::bed_rule_of(server, level, state);
    if rule.destroy_on_use {
        // `bedRule.errorMessage().ifPresent(player::sendOverlayMessage)`.
        if let Some(key) = rule.error_message {
            send_overlay_message(server, player_id, mc_protocol::text::Text::translatable(key.to_string()));
        }
        if crate::sleep::is_straw_bed(state) {
            // `StrawBedBlock.destroyOnUse` → `destroyBed(level, pos)` (`StrawBedBlock`):
            // the resolved cell only, no explosion.
            crate::sleep::destroy_straw_bed(server, level, pos);
            return InteractionResult::SuccessServer;
        }
        // `BedBlock.destroyOnUse` (`BedBlock`): `level.removeBlock(pos, false)`
        // for the head, then the foot when it is still a bed.
        server.destroy_block(level, pos, false, None);
        let Some(facing) = beichen_world::blocks::prop(state, "facing")
            .and_then(beichen_world::blocks::dir::from_name)
        else {
            return InteractionResult::SuccessServer;
        };
        let (ox, _, oz) = beichen_world::blocks::dir::step(beichen_world::blocks::dir::opposite(facing));
        let partner = BlockPos::new(pos.x + ox, pos.y, pos.z + oz);
        if server.level(level).world.block_state(partner).block() == bed_block {
            server.destroy_block(level, partner, false, None);
        }
        // `level.explode(null, badRespawnPointExplosion(boomPos), null,
        // boomPos, 5.0F, true, ExplosionInteraction.BLOCK)`
        // (`BedBlock`). `BLOCK` → DESTROY(-WITH_DECAY per
        // `GameRules.BLOCK_EXPLOSION_DROP_DECAY`, ServerLevel).
        let drop_decay = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
        );
        let interaction = mc_rules::explosion::block_interaction(
            mc_rules::explosion::ExplosionInteraction::Block,
            drop_decay,
        );
        crate::entities::explode_at_owned(
            server,
            level,
            block_center(pos),
            5.0,
            "minecraft:bad_respawn_point",
            interaction,
            None,
            None,
            true,
        );
        return InteractionResult::SuccessServer;
    }
    if beichen_world::blocks::prop(state, "occupied") == Some("true") {
        // `BedBlock`: a sleeping villager is kicked out; the occupied
        // overlay fires only when no villager sleeps in this bed.
        if !server.mob_block_event(crate::host::MobBlockEvent::VillagerKickOutOfBed { level, pos }) {
            send_overlay_message(
                server,
                player_id,
                mc_protocol::text::Text::translatable("block.minecraft.bed.occupied".to_string()),
            );
        }
        return InteractionResult::SuccessServer;
    }
    // `player.startSleepInBed(pos).ifLeft(problem -> …)` (BedBlock).
    if let Err(problem) = crate::sleep::start_sleep_in_bed(server, player_id, pos) {
        if let Some(key) = problem.message {
            send_overlay_message(server, player_id, mc_protocol::text::Text::translatable(key.to_string()));
        }
    }
    InteractionResult::SuccessServer
}

/// `ButtonBlock.useWithoutItem` (`ButtonBlock`). A powered button
/// consumes the click. Otherwise `press` runs: the click sound goes
/// to every player except the clicker (`playSound(player, …)`,
/// ) and `BLOCK_ACTIVATE` carries the clicker as source.
/// Both paths return `SUCCESS`, so the swing is client-side only.
fn button_use_without_item(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> InteractionResult {
    if state.property("powered") == Some("true") {
        return InteractionResult::Consume;
    }
    let level = server.player_level(player_id);
    let name = state.block().name();
    beichen_world::blocks::misc::button_press(&mut server.level_ctx(level), pos, state);
    crate::entities::broadcast_sound_except(
        server,
        level,
        player_id,
        beichen_world::blocks::misc::button_click_sound(name, true),
        block_center(pos),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_ACTIVATE,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
    );
    InteractionResult::Success
}

/// `RespawnAnchorBlock.isWaterThatWouldFlow` (`RespawnAnchorBlock`): a water source, or
/// flowing water of amount 2 or more whose cell below is not water. `inWater` is this for any of the four
/// horizontal neighbours, or water above the anchor.
fn water_would_flow_into(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> bool {
    let cell_at = |p: BlockPos| {
        beichen_world::fluid::fluid_cell(server.level(level).world.block_state(p))
    };
    let would_flow = |p: BlockPos| {
        let Some(cell) = cell_at(p) else { return false };
        if !cell.kind.is_water() {
            return false;
        }
        if cell.amount == 8 && !cell.falling {
            return true;
        }
        if cell.amount < 2 {
            return false;
        }
        !cell_at(BlockPos::new(p.x, p.y - 1, p.z)).is_some_and(|below| below.kind.is_water())
    };
    let neighbours = [(1, 0), (-1, 0), (0, 1), (0, -1)]
        .into_iter()
        .any(|(dx, dz)| would_flow(BlockPos::new(pos.x + dx, pos.y, pos.z + dz)));
    let above_is_water = cell_at(BlockPos::new(pos.x, pos.y + 1, pos.z))
        .is_some_and(|c| c.kind.is_water());
    neighbours || above_is_water
}

/// `RespawnAnchorBlock.useWithoutItem` (`RespawnAnchorBlock`).
fn respawn_anchor_use_without_item(
    server: &mut beichen_state::ServerState,
    eid: i32,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> InteractionResult {
    let level = server.player_level(eid);
    let charge = block_prop_int(state, "charges");
    if charge == 0 {
        return InteractionResult::Pass;
    }
    if !server.level(level).spec.respawn_anchor_works {
        // `this.explode(state, serverLevel, pos)` (`RespawnAnchorBlock`,
        // body): `removeBlock(pos, false)` first, then the anchor cell resists
        // as WATER when water would flow into it from a side or sits above it
        // (`inWater`), then the 5.0F fire blast.
        server.destroy_block(level, pos, false, None);
        let in_water = water_would_flow_into(server, level, pos);
        let drop_decay = beichen_world::gamerules::get_bool(
            &server.core().gamerules,
            beichen_world::gamerules::rules::BLOCK_EXPLOSION_DROP_DECAY,
        );
        let interaction = mc_rules::explosion::block_interaction(
            mc_rules::explosion::ExplosionInteraction::Block,
            drop_decay,
        );
        // `getBlockExplosionResistance` override: `testPos.equals(pos) && inWater ? Blocks.WATER
        // .getExplosionResistance() : super`. `Blocks.WATER` is `strength(100.0F)`
        // (Blocks), the same 100 the fluid column carries.
        let calc = mc_rules::explosion::ExplosionDamageCalculator {
            position_resistance: in_water.then_some((pos, 100.0)),
            ..mc_rules::explosion::TNT_CALCULATOR
        };
        crate::entities::explode_at_owned_with(
            server,
            level,
            block_center(pos),
            5.0,
            "minecraft:bad_respawn_point",
            interaction,
            None,
            None,
            true,
            calc,
        );
        return InteractionResult::SuccessServer;
    }
    // `LevelData.RespawnData.of(serverLevel.dimension(), pos, 0.0F, 0.0F)`,
    // `forced = false` (`RespawnAnchorBlock`); written only when
    // the dimension/pos differ from the current config (`isSamePosition`).
    let cfg = beichen_player::RespawnConfig {
        pos,
        dimension: server.level(level).dimension.to_string(),
        angle: 0.0,
        pitch: 0.0,
        forced: false,
    };
    let same = server
        .players().players
        .get(&eid)
        .and_then(|p| p.respawn_point.as_ref())
        .is_some_and(|old| old.pos == cfg.pos && old.dimension == cfg.dimension);
    if same {
        // `RespawnAnchorBlock`: the anchor already holds this spawn point.
        return InteractionResult::Consume;
    }
    // `setRespawnPosition(config, true)` → `SPAWN_SET_MESSAGE`
    // (`ServerPlayer`).
    crate::sleep::set_respawn_position(server, eid, cfg, true);
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:block.respawn_anchor.set_spawn",
        block_center(pos),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    InteractionResult::SuccessServer
}

/// `player.sendOverlayMessage` — `ClientboundSetActionBarTextPacket`.
fn send_overlay_message(server: &beichen_state::ServerState, player_id: i32, text: mc_protocol::text::Text) {
    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send(
            mc_protocol::packets::play_clientbound_ui::SetActionBarText::ID,
            &mc_protocol::packets::play_clientbound_ui::SetActionBarText { text },
        );
    }
}

/// The placement tail of `BlockItem.place` (`BlockItem`), shared by the player (`placer = Some`) and the
/// dispenser (`placer = None`, `ShulkerBoxDispenseBehavior`): the bed and double-high pre-place, `setBlock`,
/// the pumpkin golem and wither checks, `setPlacedBy`, the stack's block-entity components, the `PLACED_BLOCK`
/// trigger for a player, falling-block support, and `BLOCK_PLACE` with the placer as its source. The place sound
/// and the consume stay with the caller.
pub fn place_block_tail(
    server: &mut beichen_state::ServerState,
    placer: Option<i32>,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
    standing: mc_data::block::Block,
    stack: &mc_protocol::item::ItemStack,
) -> bool {
    use beichen_world::blocks::{self, place};
    let flags = place::placed_block_flags();
    if place::is_double_high(standing) {
        place::double_high_pre_place(&mut server.level_ctx(level), pos);
    }
    let old_state = server.get_block(level, pos);
    let placed = server.set_block(level, pos, state, flags).is_some();
    // `CarvedPumpkinBlock.onPlace` (`CarvedPumpkinBlock`) — the
    // placement completes a golem pattern → `trySpawnGolem` (the `onPlace`
    // hook runs inside vanilla's `setBlock`, before `setPlacedBy`).
    if matches!(
        state.block().name(),
        "minecraft:carved_pumpkin" | "minecraft:jack_o_lantern"
    ) && old_state.block() != state.block()
    {
        crate::carved_pumpkin::try_spawn_golem(server, level, pos);
    }
    place::set_placed_by(&mut server.level_ctx(level), pos, state);
    // `WitherSkullBlock.setPlacedBy` → `WitherSkullBlock.checkSpawn`
    // (`WitherSkullBlock`): a placed wither-skeleton skull that
    // completes the `^^^/###/~#~` pattern spawns the wither.
    if state.block().name() == "minecraft:wither_skeleton_skull"
        || state.block().name() == "minecraft:wither_skeleton_wall_skull"
    {
        server.mob_block_event(crate::host::MobBlockEvent::WitherCheckSpawn { level, pos });
    }
    // `BlockItem.updateBlockEntityComponents` (`BlockItem`):
    // the placed stack's components seed the new block entity (shulker-box
    // `container`).
    crate::containers::apply_item_components_to_be(server, level, pos, stack);
    // `BlockItem.updateBlockEntityComponents` → `setChanged()` (`BlockItem`): the shelf's `BLOCK_ACTIVATE`.
    place::block_entity_changed_on_place(&mut server.level_ctx(level), pos, state);
    // `BlockItem.place` → `PLACED_BLOCK.trigger(serverPlayer, pos, itemStack)` (`BlockItem`):
    // after `setPlacedBy` and the component seed, before the `BLOCK_PLACE` game event.
    if let Some(player_id) = placer {
        crate::advancements::used_on_block(server, player_id, mc_advancements::TriggerKind::PlacedBlock, pos, stack);
    }
    blocks::try_fall(&mut server.level_ctx(level), pos, state);
    // `level.gameEvent(BLOCK_PLACE, pos, Context.of(player, placedState))`
    // (`BlockItem`) — `placedState` is the block state in the world
    // after placement. `SolidBucketItem` places through the same
    // `BlockItem.place`, so the powder-snow bucket emits it too.
    let placed_state = server.level(level).world.block_state(pos);
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_PLACE,
        pos,
        beichen_world::game_event::GameEventCtx::of(placer, Some(placed_state)),
    );
    placed
}

/// `BlockItem.place` (`BlockItem`). The clicked cell's replace rule is
/// the `BlockPlaceContext` one (`BlockPlaceContext`), which also covers
/// the cell above water that `PlaceOnWaterBlockItem` passes in (`PlaceOnWaterBlockItem`).
pub fn place_block_item(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &mc_protocol::item::ItemStack,
) -> bool {
    use beichen_world::blocks::{self, place};
    // `SolidBucketItem` (`SolidBucketItem`) is a `BlockItem` over
    // `Blocks.POWDER_SNOW` (`Items`): the powder snow bucket
    // places the powder snow block.
    let standing = if stack.item.name() == "minecraft:powder_snow_bucket" {
        match mc_data::block::Block::from_name("minecraft:powder_snow") {
            Some(b) => b,
            None => return false,
        }
    } else {
        // `BlockItem`s whose item name differs from the block name (seeds and
        // other custom-named items, `Items`).
        match blocks::place::block_for_item(stack.item) {
            Some(b) => b,
            None => return false,
        }
    };
    let level = server.player_level(player_id);
    let (yaw, x_rot, sneak, inside, can_use_gm) = server
        .players().players
        .get(&player_id)
        .map(|p| {
            (
                p.y_rot,
                p.x_rot,
                p.input_shift,
                hit.inside,
                // `Player.canUseGameMasterBlocks` (`Player`): creative and
                // the gamemaster permission (op level 2).
                p.op_level >= 2 && p.gamemode == beichen_player::GAMEMODE_CREATIVE,
            )
        })
        .unwrap_or((0.0, 0.0, false, false, false));
    let click = place::ItemClick {
        clicked_pos: hit.pos,
        face: hit.direction,
        cursor: (hit.cursor.x, hit.cursor.y, hit.cursor.z),
        inside,
        yaw,
        x_rot,
        sneak,
        item: stack.item,
        standing,
        can_use_game_master_blocks: can_use_gm,
    };
    let Some(place::ItemPlan { pos, state, .. }) = place::plan_item_placement(&mut server.level_ctx(level), &click) else {
        return false;
    };
    // Build height bounds check: never place or consume survival items outside [min_y, max_y).
    let range = server.level(level).world.range;
    let double_upper_y = (state.block().name().ends_with("_door")
        || matches!(
            state.block().name(),
            "minecraft:sunflower"
                | "minecraft:lilac"
                | "minecraft:rose_bush"
                | "minecraft:peony"
                | "minecraft:tall_grass"
                | "minecraft:large_fern"
                | "minecraft:pitcher_plant"
                | "minecraft:tall_seagrass"
        ))
    .then_some(pos.y + 1);
    if !range.contains_y(pos.y) || double_upper_y.is_some_and(|y| !range.contains_y(y)) {
        sync_block(server, level, pos);
        return false;
    }
    // `BlockItem.place` / `WorldBorder.isWithinBounds(pos)`: clicking the inside face of a
    // border-edge block must not place the destination cell (or a bed's head cell) outside the border.
    let bed_head = blocks::place::is_bed(standing)
        .then(|| state.property("facing").and_then(blocks::dir::from_name).map(|f| adjacent(pos, f)))
        .flatten();
    if !server.level(level).border.is_within(pos)
        || bed_head.is_some_and(|head| !server.level(level).border.is_within(head))
    {
        sync_block(server, level, pos);
        if let Some(head) = bed_head {
            sync_block(server, level, head);
        }
        return false;
    }
    if !is_unobstructed(server, level, state, pos) {
        return false;
    }
    let allowed = if server.listens(beichen_state::hooks::EventKind::BlockPlace) {
        let mut g = server.take_game_slot();
        let a = g.as_mut().map(|g| g.on_block_place(server.as_host_ops_mut(), player_id, pos, state)).unwrap_or(true);
        let _ = server.swap_game_slot(g);
        a
    } else {
        true
    };
    if !allowed {
        sync_block(server, level, pos);
        return false;
    }
    if !server.ac_check_block_place(
        player_id,
        hit.pos,
        pos,
        hit.direction as u8,
    ) {
        sync_block(server, level, pos);
        return false;
    }
    let placed = place_block_tail(server, Some(player_id), level, pos, state, standing, stack);
    if placed && !server.services.replay.runs.is_empty() {
        let sound = if stack.item.name() == "minecraft:powder_snow_bucket" {
            "minecraft:item.bucket.empty_powder_snow"
        } else {
            place_sound_name(mc_data::block::sound_types().get(state.physics().sound_type as usize).copied().unwrap_or("stone"))
        };
        actions::block(server, player_id, pos, state.0, Action::Place { face: hit.direction as i32, hand, sound });
    }
    if stack.item.name() == "minecraft:powder_snow_bucket" {
        // `SolidBucketItem.emptyContents` (`SolidBucketItem`) —
        // `level.gameEvent(user, GameEvent.FLUID_PLACE, pos)` before the
        // place sound.
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::FLUID_PLACE,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
        // `SolidBucketItem.getPlaceSound` (`SolidBucketItem`):
        // `BUCKET_EMPTY_POWDER_SNOW` at `SoundSource.BLOCKS` (4).
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:item.bucket.empty_powder_snow",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
        // `SolidBucketItem.useOn` (`SolidBucketItem`) hands back
        // `BucketItem.getEmptySuccessItem` (`BucketItem`): an
        // empty bucket in survival, the same stack in creative.
        let creative = server
            .players().players
            .get(&player_id)
            .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
            .unwrap_or(false);
        crate::buckets::replace_bucket(
            server,
            player_id,
            hand,
            "minecraft:bucket",
            creative,
        );
    } else {
        play_place_sound(server, level, player_id, pos, state);
        crate::items::consume_one(server, player_id, hand);
    }
    if place::is_sign_item(stack.item.name()) {
        open_sign_editor(server, player_id, pos, true);
    }
    true
}

/// `Level.isUnobstructed(state, pos, CollisionContext.placementContext)`
/// (`CollisionGetter` + `EntityGetter`): empty
/// collision shape always fits; otherwise test player/entity AABBs.
pub fn is_unobstructed(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, state: mc_data::block::BlockState, pos: BlockPos) -> bool {
    use mc_data::math::Aabb;
    let mut boxes: Vec<Aabb> = Vec::new();
    for p in server.players().players.values() {
        // `EntityGetter` sees only this level's entities — players in
        // other dimensions cannot obstruct a placement.
        if p.level != level || p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.dead {
            continue;
        }
        boxes.push(beichen_player::movement::player_box(p.pose, p.pos));
    }
    for e in server.level(level).entities.iter() {
        if e.removed {
            continue;
        }
        let dims = match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => {
                if m.living.dead {
                    continue;
                }
                m.dims()
            }
            beichen_player::entity::store::EntData::ArmorStand { marker, small, .. } => {
                if *marker {
                    continue;
                }
                if *small { (0.25, 0.9875) } else { (0.5, 1.975) }
            }
            beichen_player::entity::store::EntData::Boat(_)
            | beichen_player::entity::store::EntData::Minecart(_)
            | beichen_player::entity::store::EntData::Tnt { .. }
            | beichen_player::entity::store::EntData::FallingBlock { .. }
            | beichen_player::entity::store::EntData::Crystal(_)
            | beichen_player::entity::store::EntData::Dragon(_) => e.kind.dims(),
            _ => continue,
        };
        let (w, h) = dims;
        let hw = w as f64 / 2.0;
        boxes.push(Aabb::new(
            e.pos.x - hw,
            e.pos.y - h as f64 / 2.0,
            e.pos.z - hw,
            e.pos.x + hw,
            e.pos.y + h as f64 / 2.0,
            e.pos.z + hw,
        ));
    }
    beichen_world::blocks::place::placement_fits(state, pos, &boxes)
}

pub fn play_place_sound(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, placer: i32, pos: BlockPos, state: mc_data::block::BlockState) {
    let ty = mc_data::block::sound_types()
        .get(state.physics().sound_type as usize)
        .copied()
        .unwrap_or("stone");
    let sound = place_sound_name(ty);
    let posv = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
    let mut body = Vec::with_capacity(32);
    use mc_protocol::Encode;
    wp::Sound {
        sound: mc_protocol::item::SoundEvent::named(sound),
        source: 4,
        x: (posv.x * 8.0) as i32,
        y: (posv.y * 8.0) as i32,
        z: (posv.z * 8.0) as i32,
        volume: 1.0,
        pitch: 0.8,
        seed: server.next_sound_seed(),
    }
    .encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    // `level.playSound` reaches only players in this level.
    for p in server.players().players.values() {
        if p.level != level || p.eid == placer {
            continue;
        }
        let dx = p.pos.x - posv.x;
        let dy = p.pos.y - posv.y;
        let dz = p.pos.z - posv.z;
        if dx * dx + dy * dy + dz * dz <= 16.0 * 16.0 {
            p.conn.send_shared(wp::Sound::ID, bytes.clone());
        }
    }
}

fn place_sound_name(sound_type: &str) -> &'static str {
    match sound_type {
        "lily_pad" => "minecraft:block.lily_pad.place",
        "frogspawn" => "minecraft:block.frogspawn.place",
        "wood" => "minecraft:block.wood.place",
        "gravel" => "minecraft:block.gravel.place",
        "grass" => "minecraft:block.grass.place",
        "stone" => "minecraft:block.stone.place",
        "metal" | "iron" => "minecraft:block.metal.place",
        "glass" => "minecraft:block.glass.place",
        "wool" => "minecraft:block.wool.place",
        "sand" => "minecraft:block.sand.place",
        "snow" => "minecraft:block.snow.place",
        "ladder" => "minecraft:block.ladder.place",
        "anvil" => "minecraft:block.anvil.place",
        "scaffolding" => "minecraft:block.scaffolding.place",
        "lantern" => "minecraft:block.lantern.place",
        "copper" => "minecraft:block.copper.place",
        "nether_wood" => "minecraft:block.nether_wood.place",
        "bamboo_wood" => "minecraft:block.bamboo_wood.place",
        "cherry_wood" => "minecraft:block.cherry_wood.place",
        _ => "minecraft:block.stone.place",
    }
}

/// `SignBlock.openTextEdit` (`SignBlock`): the sign's allowed editor becomes this player
/// (`setAllowedPlayerEditor(player.getUUID())`, `SignBlockEntity`), then the editor opens.
fn open_sign_editor(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, is_front: bool) {
    let level = server.player_level(player_id);
    let Some(p) = server.players().players.get(&player_id) else { return };
    let uuid = p.identity.uuid;
    let slot = if is_front { wp::SIGN_TEXT_SLOT_FRONT } else { wp::SIGN_TEXT_SLOT_BACK };
    p.conn.send(wp::OpenSignEditor::ID, &wp::OpenSignEditor { pos, slot });
    server.worlds_mut().sign_editors.insert((level, pos), uuid);
}

/// `SignBlockEntity.getPlayerWhoMayEdit()` (`SignBlockEntity`): the sign's allowed editor, or
/// `None`. A stale editor stays until the sign's next tick clears it (`clear_invalid_sign_editors`), as in
/// vanilla, so a read sees the state as of the last tick.
pub fn sign_editor(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Option<uuid::Uuid> {
    server.worlds().sign_editors.get(&(level, pos)).copied()
}

/// The `SignBlockEntity.playerIsTooFarAwayToEdit` buffer (`SignBlockEntity`): the
/// editor must be within `block_interaction_range + 4.0` of the sign.
const SIGN_EDITOR_DISTANCE_BUFFER: f64 = 4.0;

/// `SignBlockEntity.playerIsTooFarAwayToEdit` (`SignBlockEntity`):
/// the editor is not a player in this level, or `!isWithinBlockInteractionRange(pos, 4.0)`
/// (`Player`).
fn editor_too_far(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, editor: uuid::Uuid) -> bool {
    let Some(eid) = server
        .players().players
        .iter()
        .find(|(_, p)| p.identity.uuid == editor && p.level == level)
        .map(|(id, _)| *id)
    else {
        return true;
    };
    let Some(reach) = beichen_combat::interaction_range::reach(server, eid) else { return true };
    !reach.within_block(pos, SIGN_EDITOR_DISTANCE_BUFFER)
}

/// `SignBlockEntity.tick` (`SignBlockEntity`) with `clearInvalidPlayerWhoMayEdit`:
/// each tick a sign drops an allowed editor who is too far away. A position that no longer holds a sign has no
/// block entity left to tick, so its editor goes as well (a new sign there starts unlocked).
pub fn clear_invalid_sign_editors(server: &mut beichen_state::ServerState) {
    let entries: Vec<((beichen_state::level::LevelId, BlockPos), uuid::Uuid)> =
        server.worlds().sign_editors.iter().map(|(k, v)| (*k, *v)).collect();
    for ((level, pos), editor) in entries {
        // `Level.tickBlockEntities` runs `SignBlockEntity.tick` only while the sign's chunk is ticking
        // inside block-ticking range (`Level`).
        if !server.level(level).world.should_tick_block_entity_at(pos) {
            continue;
        }
        let name = server.level(level).world.block_state(pos).block().name();
        // Hanging signs tick their `SignBlockEntity` too (`CeilingHangingSignBlock`,
        // `WallHangingSignBlock`), so the name test is `_sign`, not "a standing sign".
        let is_sign = name.ends_with("_sign");
        if !is_sign || editor_too_far(server, level, pos, editor) {
            server.worlds_mut().sign_editors.remove(&(level, pos));
        }
    }
}

/// `SignBlock.otherPlayerIsEditingSign` (`SignBlock`): the sign's allowed editor is set and is not
/// this player.
fn other_player_is_editing(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, player: uuid::Uuid) -> bool {
    sign_editor(server, level, pos).is_some_and(|editor| editor != player)
}


/// `SignBlock.useWithoutItem` (`SignBlock`) on a sign block
/// entity. The face's click actions run first (`SignBlock`,
/// `SignBlockEntity.executeClickCommandsIfPresent`). Waxed:
/// `WAXED_SIGN_INTERACT_FAIL` to every player and `SUCCESS_SERVER`
/// (`SignBlock`). An executed click action is `SUCCESS_SERVER`.
/// Otherwise, if the player may build, the text is editable (always true for
/// plain-text lines, `SignText`) and the sign is open to the
/// caller, `openTextEdit` on the face the player is looking at
/// (`SignBlock`), unless another player's editor is open on the sign
/// (`otherPlayerIsEditingSign`, `SignBlock`). Anything else is `PASS`.
fn sign_use_without_item(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> InteractionResult {
    let level = server.player_level(player_id);
    let Some(player_pos) = server.players().players.get(&player_id).map(|p| p.pos) else {
        return InteractionResult::Pass;
    };
    let Some(be) = server.level(level).world.block_entity(pos).cloned() else {
        return InteractionResult::Pass;
    };
    let is_front = sign_is_facing_front(server, level, pos, player_pos);
    let executed = sign_click_actions(server, player_id, &be, is_front);
    if be.get_byte("is_waxed") == Some(1) {
        crate::entities::broadcast_sound(server, level, "minecraft:block.sign.waxed_interact_fail", block_center(pos), SoundSource::Blocks, 1.0, 1.0);
        return InteractionResult::SuccessServer;
    }
    if executed {
        return InteractionResult::SuccessServer;
    }
    // `!otherPlayerIsEditingSign(player, sign) && player.mayBuild() && hasEditableText` (`SignBlock`).
    let uuid = server.players().players.get(&player_id).map(|p| p.identity.uuid);
    let other_editing = uuid.is_some_and(|u| other_player_is_editing(server, level, pos, u));
    if !may_build(server, player_id) || other_editing {
        return InteractionResult::Pass;
    }
    open_sign_editor(server, player_id, pos, is_front);
    InteractionResult::SuccessServer
}

/// `SignBlockEntity.executeClickCommandsIfPresent` (`SignBlockEntity`)
/// over one face's messages (unfiltered: the port has no text-filtering setting).
/// Returns whether any message carried a click action that vanilla counts
/// : `run_command`, `show_dialog` and `custom`
/// other actions are no-ops. Without
/// `allow_op_features` the clicking player gets `sign.click_actions_disabled`
/// on the overlay.
/// Not performed: `show_dialog` (`player.openDialog`) and `custom`
/// (`handleCustomClickAction`). The port has no dialog-from-NBT or sign
/// custom-action dispatch, so with `allow_op_features` set they are counted
/// but not run.
fn sign_click_actions(server: &mut beichen_state::ServerState, player_id: i32, be: &mc_nbt::Compound, is_front: bool) -> bool {
    let key = if is_front { "front_text" } else { "back_text" };
    let Some(messages) = be.get_compound(key).and_then(|t| t.get_list("messages")) else {
        return false;
    };
    let allow_op = be.get_byte("allow_op_features") == Some(1);
    let mut any = false;
    for tag in messages.iter() {
        let Ok(message) = mc_protocol::text::Text::from_nbt(tag) else { continue };
        match message.style.click_event {
            Some(mc_protocol::text::ClickEvent::RunCommand(command)) => {
                any = true;
                if allow_op {
                    run_sign_command(server, player_id, &command);
                }
            }
            Some(mc_protocol::text::ClickEvent::ShowDialog(_)) | Some(mc_protocol::text::ClickEvent::Custom { .. }) => any = true,
            _ => {}
        }
    }
    if !allow_op && any {
        let red = mc_protocol::text::TextColor::Named("red", 0xff5555);
        send_overlay_message(server, player_id, mc_protocol::text::Text::translatable("sign.click_actions_disabled").color(red));
    }
    any
}

/// `Commands.performPrefixedCommand` (`Commands`, leading `/`
/// trimmed by `trimOptionalPrefix`) for a sign's `run_command` click,
/// with the clicking player as the source (`SignBlockEntity`). Output
/// goes to the player's chat, as `play::chat_command` does.
fn run_sign_command(server: &mut beichen_state::ServerState, player_id: i32, command: &str) {
    let (name, op) = match server.players().players.get(&player_id) {
        Some(p) => (p.identity.name.clone(), p.op_level),
        None => return,
    };
    let line = command.strip_prefix('/').unwrap_or(command);
    let lines = server.run_command_for_player(player_id, &name, line, op);
    if let Some(p) = server.players().players.get(&player_id) {
        for content in lines {
            p.conn.send(
                mc_protocol::packets::play_clientbound_ui::SystemChat::ID,
                &mc_protocol::packets::play_clientbound_ui::SystemChat { content, overlay: false },
            );
        }
    }
}

/// `ServerboundSignUpdatePacket` — filter-less text write
/// (`ServerGamePacketListenerImpl.handleSignUpdate`).
pub fn handle_sign_update(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, is_front: bool, lines: [String; 4]) {
    let level = server.player_level(player_id);
    let st = server.level(level).world.block_state(pos);
    if !st.block().name().contains("sign") {
        return;
    }
    let Some(p) = server.players().players.get(&player_id) else { return };
    let uuid = p.identity.uuid;
    // `SignBlockEntity.updateSignText` (`SignBlockEntity`): only the
    // player the sign let in (`getPlayerWhoMayEdit`, set by `openTextEdit`) may
    // write, and a waxed sign never takes text; vanilla logs the refusal and
    // writes nothing. The reach half is `playerIsTooFarAwayToEdit`
    // applied per tick by [`clear_invalid_sign_editors`] — the
    // handler's own reach check used to be a homebrew 6-block sphere, which is
    // neither rule.
    if sign_editor(server, level, pos) != Some(uuid) {
        return;
    }
    let key = if is_front { "front_text" } else { "back_text" };
    let mut tag = server
        .level(level)
        .world
        .block_entity(pos)
        .cloned()
        .unwrap_or_else(mc_nbt::Compound::new);
    if tag.get("is_waxed").and_then(|t| match t {
        mc_nbt::Tag::Byte(b) => Some(*b),
        _ => None,
    }) == Some(1)
    {
        return;
    }
    let (prev_color, prev_glowing) = match tag.get(key) {
        Some(mc_nbt::Tag::Compound(prev)) => (
            prev.get_str("color").unwrap_or("black").to_string(),
            prev.get_byte("has_glowing_text").unwrap_or(0),
        ),
        _ => ("black".to_string(), 0),
    };
    tag.insert(key, sign_text_tag(&lines, &prev_color, prev_glowing));
    if tag.get("is_waxed").is_none() {
        tag.insert("is_waxed", mc_nbt::Tag::Byte(0));
    }
    server.level_mut(level).world.set_block_entity(pos, tag.clone());
    // `setAllowedPlayerEditor(null)` after `updateText` (`SignBlockEntity`).
    server.worlds_mut().sign_editors.remove(&(level, pos));
    broadcast_block_entity(server, level, pos, tag);
}

/// The `ClientboundBlockEntityDataPacket` for the block entity at `pos` with stored compound `tag`, as
/// `ChunkHolder.broadcastBlockEntity` sends it (`ChunkHolder`): the type's `getUpdatePacket`
/// payload, which is `getUpdateTag` (`ClientboundBlockEntityDataPacket`). `None` when the type
/// overrides no `getUpdatePacket` (containers, command blocks), so vanilla sends nothing for it.
pub fn block_entity_update(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    tag: &mc_nbt::Compound,
) -> Option<(i32, mc_nbt::Compound)> {
    let state = server.level(level).world.block_state(pos);
    let ty = state.block().block_entity_type()?;
    let trial_active = beichen_world::blocks::prop(state, "trial_spawner_state") == Some("active");
    let body = mc_world::block_entity_update::update_packet_tag(ty, trial_active, tag)?;
    let entity_type = mc_data::registry::protocol_id("minecraft:block_entity_type", ty).unwrap_or(0);
    Some((entity_type, body))
}

/// `Level.sendBlockUpdated(pos, state, state, 3)` for a changed block
/// entity: the `ClientboundBlockEntityDataPacket` half to every tracker of
/// the chunk (`SignBlockEntity.markUpdated`).
pub fn broadcast_block_entity(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, tag: mc_nbt::Compound) {
    let Some((entity_type, tag)) = block_entity_update(server, level, pos, &tag) else {
        return;
    };
    let mut body = Vec::new();
    use mc_protocol::Encode;
    wp::BlockEntityData { pos, entity_type, tag }.encode(&mut body);
    let bytes = bytes::Bytes::from(body);
    let chunk = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    for pl in server.players().players.values() {
        // Block-entity data is level-scoped — viewers in other
        // dimensions tracking the same chunk coords must not see it.
        if pl.level == level && pl.is_chunk_tracked(chunk) {
            pl.conn.send_shared(wp::BlockEntityData::ID, bytes.clone());
        }
    }
}

/// `SignBlock.useItemOn` (`SignBlock`) — a `SignApplicator`
/// item applies to the sign text. The applicator arms: `DyeItem`
/// (`DyeItem`, B5 S01) recolours the facing side,
/// `GlowInkSacItem` (`GlowInkSacItem`, B5 S02) lights it,
/// `InkSacItem` (`InkSacItem`, B5 S03) un-lights it and
/// `HoneycombItem` (`HoneycombItem`, B5 S02) waxes the sign.
/// Not modelled (all after a successful apply, `SignBlock`):
/// `executeClickCommandsIfPresent` (sign click commands) and `awardStat`
/// (no stats). `gameEvent(BLOCK_CHANGE)` is.
fn sign_use_item_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    pos: BlockPos,
    stack: &mc_protocol::item::ItemStack,
) -> bool {
    let level = server.player_level(eid);
    // `itemStack.getItem() instanceof SignApplicator` (`SignBlock`).
    let dye = beichen_state::entity_util::dye_index(stack.item.name());
    let glow = stack.item.name() == "minecraft:glow_ink_sac";
    let ink = stack.item.name() == "minecraft:ink_sac";
    let honeycomb = stack.item.name() == "minecraft:honeycomb";
    if dye.is_none() && !glow && !ink && !honeycomb {
        return false;
    }
    // `hasApplicatorToUse = signApplicator != null && player.mayBuild()`
    // (`SignBlock`) — `mayBuild` is false for adventure/spectator.
    let p_pos = match server.players().players.get(&eid) {
        Some(p)
            if p.gamemode != beichen_player::GAMEMODE_SPECTATOR
                && p.gamemode != beichen_player::GAMEMODE_ADVENTURE =>
        {
            p.pos
        }
        _ => return false,
    };
    let mut be = server
        .level(level)
        .world
        .block_entity(pos)
        .cloned()
        .unwrap_or_else(mc_nbt::Compound::new);
    // `sign.isWaxed()` (`SignBlock`).
    if be.get_byte("is_waxed") == Some(1) {
        return false;
    }
    // `hasApplicatorToUse && !sign.isWaxed() && !otherPlayerIsEditingSign(player, sign)` (`SignBlock`).
    let uuid = server.players().players.get(&eid).map(|p| p.identity.uuid);
    if uuid.is_some_and(|u| other_player_is_editing(server, level, pos, u)) {
        return false;
    }
    let is_front = sign_is_facing_front(server, level, pos, p_pos);
    let key = if is_front { "front_text" } else { "back_text" };
    if honeycomb {
        // `HoneycombItem.canApplyToSign` overrides the `hasMessage` gate
        // with `true` (`HoneycombItem`) — a blank sign still
        // takes the wax, and `tryApplyToSign` never reads the text.
        // `sign.setWaxed(true)` (`HoneycombItem`,
        // `SignBlockEntity`); the outer `!sign.isWaxed()`
        // gate makes the "already waxed" false answer unreachable here.
        be.insert("is_waxed", mc_nbt::Tag::Byte(1));
    } else {
        let Some(text) = be.get_compound(key) else {
            return false;
        };
        // `SignApplicator.canApplyToSign` = `SignText.hasMessage(player)`
        // (`SignApplicator`, `SignText`): some line
        // has non-empty text. A never-written side is the default
        // `SignText` — no message.
        let has_message = text
            .get_list("messages")
            .map(|l| {
                l.iter().any(|t| match t {
                    mc_nbt::Tag::String(s) => !plain_text(s).is_empty(),
                    _ => false,
                })
            })
            .unwrap_or(false);
        if !has_message {
            return false;
        }
        let mut text = text.clone();
        if let Some(dye) = dye {
            // `DyeItem.tryApplyToSign` (`DyeItem`): the dye
            // colour comes from `DataComponents.DYE` — code-set per item
            // (`Items`), so the patch override first, then the
            // item-name default (the dumped `items.json` carries no `dye`
            // component). `sign.updateText(text -> text.setColor(dye),
            // isFrontText)` — `SignText.setColor` returns `this` when
            // unchanged and `SignBlockEntity.setText`
            // (`SignBlockEntity`) then reports false (no
            // write, no sound, no consume).
            let dye_color = match stack.patch.get(mc_data::components::DYE) {
                Some(mc_protocol::item::DataComponent::Dye(id)) => {
                    beichen_state::entity_util::dye_name(*id as u8).to_string()
                }
                _ => beichen_state::entity_util::dye_name(dye).to_string(),
            };
            if text.get_str("color").unwrap_or("black") == dye_color {
                return false;
            }
            text.insert("color", mc_nbt::Tag::String(dye_color));
        } else {
            // `GlowInkSacItem.tryApplyToSign` (`GlowInkSacItem`)
            // writes `setHasGlowingText(true)`, `InkSacItem.tryApplyToSign`
            // (`InkSacItem`) its mirror `setHasGlowingText(false)`:
            // `SignText.setHasGlowingText` returns `this` when unchanged
            // (`SignText`) and `SignBlockEntity.setText`'s
            // identity compare then reports false: no write, no sound, no
            // consume.
            let was_glowing = text.get_byte("has_glowing_text").unwrap_or(0) == 1;
            if was_glowing == glow {
                return false;
            }
            text.insert("has_glowing_text", mc_nbt::Tag::Byte(glow as i8));
        }
        be.insert(key, mc_nbt::Tag::Compound(text));
    }
    server.level_mut(level).world.set_block_entity(pos, be.clone());
    // `markUpdated` (`SignBlockEntity`) — BE resync.
    broadcast_block_entity(server, level, pos, be);
    if honeycomb {
        // `level.levelEvent(null, 3003, sign.getBlockPos(), 0)`
        // (`HoneycombItem`) — wax-on particles.
        server.broadcast_level_event_at(level, 3003, pos, 0);
    } else {
        // `level.playSound(null, sign.getBlockPos(), <APPLICATOR>_USE,
        // BLOCKS, 1.0, 1.0)` (`DyeItem`, `GlowInkSacItem`,
        // `InkSacItem`).
        crate::entities::broadcast_sound(
            server,
            level,
            if glow {
                "minecraft:item.glow_ink_sac.use"
            } else if ink {
                "minecraft:item.ink_sac.use"
            } else {
                "minecraft:item.dye.use"
            },
            mc_data::math::Vec3::new(pos.x as f64, pos.y as f64, pos.z as f64),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
    }
    // `serverLevel.gameEvent(BLOCK_CHANGE, sign.getBlockPos(),
    // Context.of(player, sign.getBlockState()))` (`SignBlock`)
    // — before the consume.
    let sign_state = server.level(level).world.block_state(pos);
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(sign_state)),
    );
    // `itemStack.consume(1, player)` (`SignBlock`).
    crate::items::consume_one(server, eid, hand);
    true
}

/// `SignBlockEntity.isFacingFrontText` (`SignBlockEntity`): the
/// player stands on the sign's front half when
/// `Mth.degreesDifferenceAbs(signYRot, playerYRot) <= 90` with
/// `playerYRot = atan2(dz, dx) * 57.2957763671875 - 90` taken from the
/// sign's hitbox center.
fn sign_is_facing_front(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    player: mc_data::math::Vec3,
) -> bool {
    let st = server.level(level).world.block_state(pos);
    let name = st.block().name();
    // `getYRotationDegrees`: wall (hanging) signs use `facing.toYRot()`
    // (`WallSignBlock`, `WallHangingSignBlock`),
    // standing/ceiling signs `RotationSegment.convertToDegrees(rotation)` =
    // `rotation * 22.5` (`StandingSignBlock`,
    // `CeilingHangingSignBlock`).
    let (sign_yaw, center) = if name.ends_with("_wall_sign") || name.ends_with("_wall_hanging_sign") {
        let facing = beichen_world::blocks::prop(st, "facing").unwrap_or("north");
        // `SHAPES.get(facing).bounds().getCenter()` (`WallSignBlock`)
        // — the 2px-thick wall-sign shape centers 0.375 off the block center
        // toward the facing.
        let off = match facing {
            "north" => (0.0, -0.375),
            "south" => (0.0, 0.375),
            "west" => (-0.375, 0.0),
            _ => (0.375, 0.0),
        };
        let yaw = match facing {
            "north" => 180.0_f32,
            "south" => 0.0,
            "west" => 90.0,
            _ => 270.0,
        };
        (yaw, off)
    } else {
        let rot: f32 = beichen_world::blocks::prop(st, "rotation")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        // `RotationSegment.convertToDegrees` (`RotationSegment`)
        // → `SegmentedAnglePrecision.toDegrees` (`SegmentedAnglePrecision
        //  Java`): `segment * 22.5`, folded to (-180, 180].
        let deg = rot * 22.5;
        (if deg >= 180.0 { deg - 360.0 } else { deg }, (0.0, 0.0))
    };
    // `getSignHitboxCenterPosition` default is (0.5, 0.5, 0.5)
    // (`SignBlock`); wall signs add their shape offset above.
    let xd = player.x - (pos.x as f64 + 0.5 + center.0);
    let zd = player.z - (pos.z as f64 + 0.5 + center.1);
    let player_yaw = ((mc_rules::mth::atan2(zd, xd) * 57.2957763671875) as f32) - 90.0;
    // `Mth.degreesDifferenceAbs(a, b)` (`Mth`) =
    // `|wrapDegrees(a - b)|` (`Mth`).
    let mut diff = (sign_yaw - player_yaw) % 360.0;
    if diff > 180.0 {
        diff -= 360.0;
    } else if diff < -180.0 {
        diff += 360.0;
    }
    diff.abs() <= 90.0
}

fn sign_text_tag(lines: &[String; 4], color: &str, has_glowing_text: i8) -> mc_nbt::Tag {
    let mut c = mc_nbt::Compound::new();
    // Vanilla parses each line as a text component and stores the plain
    // form; the wire carries JSON (`"Hello"`), so unwrap simple strings and
    // filter disallowed characters (`§`, control chars, newlines).
    let msgs: Vec<mc_nbt::Tag> = lines
        .iter()
        .map(|s| {
            let filtered: String = plain_text(s)
                .chars()
                .filter(|&ch| ch != '\u{a7}' && ch >= ' ' && ch != '\u{7f}')
                .collect();
            mc_nbt::Tag::String(filtered)
        })
        .collect();
    c.insert("messages", mc_nbt::Tag::List(mc_nbt::List(msgs)));
    c.insert("color", mc_nbt::Tag::String(color.into()));
    c.insert("has_glowing_text", mc_nbt::Tag::Byte(has_glowing_text));
    mc_nbt::Tag::Compound(c)
}

/// A simple text component on the wire is JSON: `"Hello"` (or
/// `{"text":"Hello"}`). Store the plain string like vanilla's component →
/// NBT codec does for unstyled text.
fn plain_text(line: &str) -> String {
    let t = line.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        return inner
            .replace("\\\"", "\"")
            .replace("\\n", "\n")
            .replace("\\\\", "\\");
    }
    if let Some(rest) = t.strip_prefix('{') {
        if let Some(idx) = rest.find("\"text\"") {
            let after = &rest[idx + 6..];
            let after = after.trim_start().trim_start_matches(':').trim_start();
            if let Some(after) = after.strip_prefix('"') {
                if let Some(end) = after.find('"') {
                    return after[..end].to_string();
                }
            }
        }
    }
    t.to_string()
}

/// `BlockPos.relative(direction)` — `Direction.from3DDataValue` step.
fn adjacent(pos: BlockPos, face: u8) -> BlockPos {
    match face {
        0 => BlockPos::new(pos.x, pos.y - 1, pos.z),
        1 => BlockPos::new(pos.x, pos.y + 1, pos.z),
        2 => BlockPos::new(pos.x, pos.y, pos.z - 1),
        3 => BlockPos::new(pos.x, pos.y, pos.z + 1),
        4 => BlockPos::new(pos.x - 1, pos.y, pos.z),
        _ => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

/// `connection.send(new ClientboundBlockUpdatePacket(level, pos))` — one
/// player, one cell, the state the server now holds. Vanilla's `handleUseItemOn`
/// tail sends exactly this twice as the prediction rollback.
fn send_block_update_to(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
    let state = server.level(server.player_level(player_id)).world.block_state(pos);
    if let Some(p) = server.players().players.get(&player_id) {
        p.conn.send(wp::BlockUpdate::ID, &wp::BlockUpdate { pos, state });
    }
}

/// Re-send a block state (and any synced block-entity tag) to viewers in
/// `level` so reverted client predictions keep sign/banner/skull/etc. visuals.
pub fn sync_block(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) {
    let state = server.level(level).world.block_state(pos);
    let chunk = mc_data::math::ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let mut body = Vec::with_capacity(24);
    mc_protocol::Encode::encode(&wp::BlockUpdate { pos, state }, &mut body);
    let bytes = bytes::Bytes::from(body);
    for p in server.players().players.values() {
        if p.level == level && p.is_chunk_tracked(chunk) {
            p.conn.send_shared(wp::BlockUpdate::ID, bytes.clone());
        }
    }
    if let Some(tag) = server.level(level).world.block_entity(pos).cloned() {
        broadcast_block_entity(server, level, pos, tag);
    }
}

/// `ChestBlock.useWithoutItem` → `getMenuProvider`
/// (`ChestBlock`):
/// resolve an unobstructed chest provider before replacing the current menu.
fn open_chest_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    let level = server.player_level(player_id);
    crate::containers::forget_replaced_container_counters(server, level);
    // The `PlayerInteractEvent` gate already ran at the top of
    // `handle_use_item_on` (locked grave chests deny non-owners there).
    let world = &server.level(level).world;
    let block = world.block_state(pos).block();
    let Some(entity_type) = block.block_entity_type() else { return false };
    if !beichen_world::blocks::misc::is_chest_family(block.name())
        || world.block_entity(pos).and_then(|be| be.get_str("id")) != Some(entity_type)
    {
        return false;
    }
    // `DoubleBlockCombiner` — merge `type=left|right` partners; `type=single`
    // never merges (`chestsConnected` gate off).
    let pair = chest_partner(server, level, pos);
    // `DoubleBlockCombiner.combineWithNeigbour` (`DoubleBlockCombiner`) with `ChestBlock.isChestBlockedAt`:
    // a blocked clicked half, or a blocked partner, gives `acceptNone` — no menu, and no locked notice (that comes only
    // from `canOpen`, `ChestBlock`). Blocked: a conductor above the cell, or a cat sitting in the cell above.
    let partner = match pair {
        Some((a, b)) => Some(if a == pos { b } else { a }),
        None => None,
    };
    if server.mob_block_event(crate::host::MobBlockEvent::CopperGolemChestBlocked { level, pos })
        || partner.is_some_and(|p| {
            server.mob_block_event(crate::host::MobBlockEvent::CopperGolemChestBlocked { level, pos: p })
        })
    {
        return false;
    }
    // The combiner falls back to a single chest if the matching neighbor has no
    // block entity, but still rejects a blocked neighbor before that fallback.
    let pair = pair.filter(|_| {
        partner
            .and_then(|p| server.level(level).world.block_entity(p))
            .and_then(|be| be.get_str("id"))
            == Some(entity_type)
    });
    // `ServerPlayer.openMenu` closes only after finding a provider, but before
    // calling `createMenu` (`ServerPlayer`).
    crate::inventory::close_open_menu_for_replace(server, player_id);
    let rows = if pair.is_some() { 6 } else { 3 };
    let size = (rows as usize) * 9;
    // `ChestBlock`'s menu provider (`ChestBlock`) /
    // `RandomizableContainerBlockEntity.createMenu`: `canOpen`
    // first (a spectator may not open a container that still has a loot
    // table), then `unpackLootTable(inventory.player)` per half — the roll
    // happens before the menu snapshots `Items`.
    let (unpack_left, unpack_right) = match pair {
        Some((a, b)) => (a.min(b), a.max(b)),
        None => (pos, pos),
    };
    if !crate::chest_loot::can_open_container(server, level, unpack_left, player_id)
        || !crate::chest_loot::can_open_container(server, level, unpack_right, player_id)
    {
        return false;
    }
    crate::chest_loot::unpack_loot_table(server, level, unpack_left, Some(player_id));
    if unpack_right != unpack_left {
        crate::chest_loot::unpack_loot_table(server, level, unpack_right, Some(player_id));
    }
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return false };
    // `ServerPlayer.nextContainerCounter` — 1..100 rolling.
    p.container_counter = p.container_counter % 100 + 1;
    let cid = p.container_counter;
    // Merged `Items` snapshot — CompoundContainer order (`left ++ right`).
    let mut contents = vec![beichen_menu::empty_stack(); size];
    let (left_pos, right_pos) = (unpack_left, unpack_right);
    for (half_idx, be_pos) in [left_pos, right_pos].into_iter().enumerate() {
        if half_idx == 1 && be_pos == left_pos && pair.is_none() {
            continue;
        }
        if let Some(be) = server.level(level).world.block_entity(be_pos) {
            let stacks = beichen_world::items_nbt::items_from_be(be, 27);
            for (i, s) in stacks.into_iter().enumerate() {
                let target = half_idx * 27 + i;
                if target < size {
                    contents[target] = s;
                }
            }
        }
    }
    let menu_type = mc_data::registry::protocol_id(
        "minecraft:menu",
        &format!("minecraft:generic_9x{rows}"),
    )
    .unwrap_or(if rows == 3 { 4 } else { 5 });
    let title_key = if rows == 6 { "container.chestDouble" } else { "container.chest" };
    let mut menu = beichen_menu::menus::chest_menu(left_pos, if pair.is_some() { Some(right_pos) } else { None }, cid, rows, contents);
    menu.id = cid;
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let p = server.players_mut().players.get_mut(&player_id).unwrap();
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: cid,
        menu_type,
        title: mc_protocol::text::Text::translatable(title_key),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
    // `ChestBlock`'s menu provider opens the `CompoundContainer`, whose
    // `startOpen` forwards to both halves (`CompoundContainer`);
    // the right half's `type=left` partner is silent for the sound but still
    // raises its own `CONTAINER_OPEN` and lid event.
    crate::containers::on_chest_opened(
        server,
        player_id,
        left_pos,
        pair.is_some().then_some(right_pos),
    );
    true
}

/// `DoubleBlockCombiner` partner — the adjacent chest with a complementary
/// `type` along this chest's facing-relative side.
fn chest_partner(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Option<(BlockPos, BlockPos)> {
    let state = server.level(level).world.block_state(pos);
    if !beichen_world::blocks::misc::is_chest_family(state.block().name()) {
        return None;
    }
    let ty = state.property("type").unwrap_or("single");
    if ty == "single" {
        return None;
    }
    let facing = state.property("facing").unwrap_or("north");
    let (dx, dz) = match (ty, facing) {
        ("left", "north") | ("right", "south") => (1, 0),
        ("right", "north") | ("left", "south") => (-1, 0),
        ("left", "east") | ("right", "west") => (0, 1),
        ("right", "east") | ("left", "west") => (0, -1),
        _ => return None,
    };
    let partner = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
    let other = server.level(level).world.block_state(partner);
    if other.block() != state.block() {
        return None;
    }
    let oty = other.property("type").unwrap_or("single");
    let ofacing = other.property("facing").unwrap_or("north");
    if oty == "single" || oty == ty || ofacing != facing {
        return None;
    }
    if ty == "left" {
        Some((pos, partner))
    } else {
        Some((partner, pos))
    }
}
/// `try_open_block_menu` — the single dispatch for block-menu opens
/// (`ServerPlayerGameMode.useItemOn` → `useWithoutItem` pass). Chests route
/// to P5b's `open_chest_menu`; the crafting table opens a `CraftingMenu`
/// (`CraftingTableBlock.useWithoutItem`, CraftingTableBlock), the
/// anvil family (anvil/chipped/damaged) routes to `AnvilBlock.useWithoutItem`
/// (AnvilBlock), and the remaining vanilla workstation blocks
/// follow the same `player.openMenu` shape:
/// `EnchantingTableBlock.useWithoutItem` (EnchantingTableBlock),
/// `SmithingTableBlock.useWithoutItem` (SmithingTableBlock),
/// `GrindstoneBlock.useWithoutItem` (GrindstoneBlock).
/// Sneaking with a filled hand suppresses the menu
/// (`ServerPlayerGameMode.useItemOn`); spectators always get it.
/// Returns `SUCCESS` when a container arm runs (vanilla returns it even when the open is
/// blocked) and `TRY_WITH_EMPTY_HAND` when no arm applies or the reach gate rejects.
fn try_open_block_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos, hand: i32) -> InteractionResult {
    let name = server.level(server.player_level(player_id)).world.block_state(pos).block().name().to_string();
    if beichen_world::blocks::misc::is_chest_family(name.as_str()) {
        // `ChestBlock.useWithoutItem` (`ChestBlock`):
        // `PiglinAi.angerNearbyPiglins(serverLevel, player, true)` on the
        // successful open.
        let opened = open_chest_menu(server, player_id, pos);
        if opened {
            server.mob_block_event(crate::host::MobBlockEvent::PiglinAnger { player_id, opened_container: true });
        }
        return InteractionResult::Success;
    }
    // Containers with their own open/close side effects (barrel `open`
    // state, shulker animation, ender-chest events).
    if name == "minecraft:barrel" {
        // `BarrelBlock.useWithoutItem` (`BarrelBlock`).
        let opened = crate::containers::open_barrel_menu(server, player_id, pos);
        if opened {
            server.mob_block_event(crate::host::MobBlockEvent::PiglinAnger { player_id, opened_container: true });
        }
        return InteractionResult::Success;
    }
    if beichen_world::shulker::is_shulker_box(&name) {
        // `ShulkerBoxBlock.useWithoutItem` (`ShulkerBoxBlock`).
        let opened = crate::containers::open_shulker_menu(server, player_id, pos);
        if opened {
            server.mob_block_event(crate::host::MobBlockEvent::PiglinAnger { player_id, opened_container: true });
        }
        return InteractionResult::Success;
    }
    if name == "minecraft:ender_chest" {
        // `EnderChestBlock.useWithoutItem` (`EnderChestBlock`).
        let opened = crate::containers::open_ender_chest_menu(server, player_id, pos);
        if opened {
            server.mob_block_event(crate::host::MobBlockEvent::PiglinAnger { player_id, opened_container: true });
        }
        return InteractionResult::Success;
    }
    if let Some(kind) = crate::furnace::furnace_kind_of(&name) {
        if !menu_use_allowed(server, player_id, pos) {
            return InteractionResult::TryWithEmptyHand;
        }
        crate::furnace::open_furnace_menu(server, player_id, pos, kind);
        return InteractionResult::Success;
    }
    #[derive(Clone, Copy)]
    enum SimpleOpener {
        Crafting,
        Anvil,
        Enchant,
        Smithing,
        Grindstone,
        Stonecutter,
        Loom,
        Cartography,
        Beacon,
        Hopper,
        Dispenser,
        Crafter,
        Brewing,
    }
    let opener = match name.as_str() {
        "minecraft:crafting_table" => Some(SimpleOpener::Crafting),
        "minecraft:anvil" | "minecraft:chipped_anvil" | "minecraft:damaged_anvil" => {
            Some(SimpleOpener::Anvil)
        }
        "minecraft:enchanting_table" => Some(SimpleOpener::Enchant),
        "minecraft:smithing_table" => Some(SimpleOpener::Smithing),
        "minecraft:grindstone" => Some(SimpleOpener::Grindstone),
        "minecraft:stonecutter" => Some(SimpleOpener::Stonecutter),
        "minecraft:loom" => Some(SimpleOpener::Loom),
        "minecraft:cartography_table" => Some(SimpleOpener::Cartography),
        // `BeaconBlock.useWithoutItem` (`BeaconBlock`).
        "minecraft:beacon" => Some(SimpleOpener::Beacon),
        // `HopperBlock.useWithoutItem` (`HopperBlock`).
        "minecraft:hopper" => Some(SimpleOpener::Hopper),
        // `DispenserBlock.useWithoutItem` (`DispenserBlock`); the
        // dropper shares the block-entity menu.
        "minecraft:dispenser" | "minecraft:dropper" => Some(SimpleOpener::Dispenser),
        // `CrafterBlock.useWithoutItem` (`CrafterBlock`).
        "minecraft:crafter" => Some(SimpleOpener::Crafter),
        "minecraft:brewing_stand" => {
            if server.core().features.contains(beichen_state::features::Feature::Brewing) {
                Some(SimpleOpener::Brewing)
            } else {
                None
            }
        }
        _ => None,
    };
    let Some(open) = opener else {
        return InteractionResult::TryWithEmptyHand;
    };
    if !menu_use_allowed(server, player_id, pos) {
        return InteractionResult::TryWithEmptyHand;
    }
    let _ = hand;
    // `ServerPlayer.openMenu` closes the open menu first (`ServerPlayer`), for every opener below.
    crate::inventory::close_open_menu_for_replace(server, player_id);
    match open {
        SimpleOpener::Crafting => open_crafting_menu(server, player_id, pos),
        SimpleOpener::Anvil => open_anvil_menu(server, player_id, pos),
        SimpleOpener::Enchant => open_enchant_menu(server, player_id, pos),
        SimpleOpener::Smithing => open_smithing_menu(server, player_id, pos),
        SimpleOpener::Grindstone => open_grindstone_menu(server, player_id, pos),
        SimpleOpener::Stonecutter => crate::containers::open_stonecutter_menu(server, player_id, pos),
        SimpleOpener::Loom => crate::containers::open_loom_menu(server, player_id, pos),
        SimpleOpener::Cartography => crate::containers::open_cartography_menu(server, player_id, pos),
        SimpleOpener::Beacon => crate::beacon::open_menu(server, player_id, pos),
        SimpleOpener::Hopper => crate::containers::open_hopper_menu(server, player_id, pos),
        SimpleOpener::Dispenser => crate::containers::open_dispenser_menu(server, player_id, pos),
        SimpleOpener::Crafter => crate::containers::open_crafter_menu(server, player_id, pos),
        SimpleOpener::Brewing => open_brewing_menu(server, player_id, pos),
    }
    InteractionResult::Success
}

/// `ServerPlayerGameMode.useItemOn` sneak gate plus
/// `Player.isWithinBlockInteractionRange` (Player): sneak
/// with a filled hand suppresses the menu (spectators always get it);
/// eye (1.62 above feet) must be within 4.5 + 1.0 of the block AABB.
fn menu_use_allowed(server: &beichen_state::ServerState, player_id: i32, pos: BlockPos) -> bool {
    let (sneaking, hands_full, spectator) = server
        .players().players
        .get(&player_id)
        .map(|p| {
            let full = p.inventory.main_hand().0.is_some() || p.inventory.offhand().0.is_some();
            (p.input_shift, full, p.gamemode == beichen_player::GAMEMODE_SPECTATOR)
        })
        .unwrap_or((false, false, false));
    if sneaking && hands_full && !spectator {
        return false;
    }
    server
        .players().players
        .get(&player_id)
        .map(|p| {
            let eye = p.eye_pos();
            let (ex, ey, ez) = (eye.x, eye.y, eye.z);
            let dx = (pos.x as f64 - ex).max(0.0).max(ex - (pos.x as f64 + 1.0));
            let dy = (pos.y as f64 - ey).max(0.0).max(ey - (pos.y as f64 + 1.0));
            let dz = (pos.z as f64 - ez).max(0.0).max(ez - (pos.z as f64 + 1.0));
            dx * dx + dy * dy + dz * dz < 5.5 * 5.5
        })
        .unwrap_or(false)
}

/// `player.openMenu(anvilProvider)` — `ServerPlayer.openMenu`
/// (ServerPlayer): close the current menu, bump
/// `containerCounter` (`% 100 + 1`), build the `AnvilMenu`, send
/// `OpenScreen(minecraft:anvil, container.repair)` + `ContainerSetContent`
/// + cost `ContainerSetData` (the data slots ride `broadcast_open_menu_full`,
/// `sendAllDataToRemote` parity), then store `open_menu`.
pub fn open_anvil_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    // Close-then-open: drop the old menu's inputs back into the inventory
    // (`ItemCombinerMenu.removed` → `clearContainer`, ItemCombinerMenu).
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:anvil").unwrap_or(8);
    let menu = beichen_menu::menus::anvil_menu(pos, id);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.repair"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}
/// `player.openMenu(craftingProvider)` — `ServerPlayer.openMenu`
/// (ServerPlayer): close the current menu, bump
/// `containerCounter` (`% 100 + 1`), build the `CraftingMenu`, send
/// `OpenScreen(minecraft:crafting, container.crafting)`
/// (`CraftingTableBlock.getMenuProvider`, CraftingTableBlock)
/// + `ContainerSetContent`, then store `open_menu`.
pub fn open_crafting_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    // Close-then-open: drop the old menu's inputs back into the inventory
    // (`CraftingMenu.removed` → `clearContainer`, CraftingMenu).
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:crafting").unwrap_or(12);
    let menu = beichen_menu::menus::crafting_menu(pos, id);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.crafting"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `player.openMenu(enchantProvider)` — `ServerPlayer.openMenu`
/// (ServerPlayer): close the current menu, bump
/// `containerCounter` (`% 100 + 1`), build the `EnchantmentMenu`, send
/// `OpenScreen(minecraft:enchantment, container.enchant)`
/// (`EnchantingTableBlock.getMenuProvider`, EnchantingTableBlock;
/// default title `EnchantingTableBlockEntity.DEFAULT_NAME`,
/// EnchantingTableBlockEntity) + `ContainerSetContent` + the 10
/// data slots (`EnchantmentMenu` costs/seed/clues, EnchantmentMenu).
/// Data slot 3 is `player.getEnchantmentSeed()` (EnchantmentMenu);
/// `stillValid` + close-return of slots 0-1 live in `menus.rs`.
pub fn open_enchant_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let (id, seed) = server
        .players().players
        .get(&player_id)
        .map(|p| (p.container_counter % 100 + 1, p.enchantment_seed))
        .unwrap_or((1, 0));
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:enchantment").unwrap_or(13);
    let mut menu = beichen_menu::menus::enchant_menu(pos, id);
    // `this.addDataSlot(this.enchantmentSeed).set(inventory.player.getEnchantmentSeed())`
    // (EnchantmentMenu). `slotsChanged` reseeds `random` from this
    // slot (EnchantmentMenu) together with the bookshelf scan
    // (`EnchantingTableBlock.BOOKSHELF_OFFSETS`, EnchantingTableBlock).
    if let Some(slot) = menu.data.get_mut(3) {
        *slot = seed;
    }
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.enchant"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `player.openMenu(smithingProvider)` — `ServerPlayer.openMenu`
/// (ServerPlayer). Title `container.upgrade`
/// (`SmithingTableBlock.CONTAINER_TITLE`, SmithingTableBlock, 32-36).
/// Close-return of template/base/addition (slots 0-2) is `ItemCombinerMenu.removed`.
pub fn open_smithing_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:smithing").unwrap_or(21);
    let menu = beichen_menu::menus::smithing_menu(pos, id);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.upgrade"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `player.openMenu(grindstoneProvider)` — `ServerPlayer.openMenu`
/// (ServerPlayer). Title `container.grindstone_title`
/// (`GrindstoneBlock.CONTAINER_TITLE`, GrindstoneBlock, 86-89).
/// Close-return of inputs 0-1 is `GrindstoneMenu.removed` (GrindstoneMenu).
pub fn open_grindstone_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:grindstone").unwrap_or(15);
    let menu = beichen_menu::menus::grindstone_menu(pos, id);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.grindstone_title"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

/// `player.openMenu(brewingStand)` — `BrewingStandBlock.useWithoutItem`
/// (`BrewingStandBlock`). Title `container.brewing`
/// (`BrewingStandBlockEntity.DEFAULT_NAME`, BrewingStandBlockEntity).
/// Locals 0-4 are the stand's items (close-return leaves them there);
/// data slots 0/1 are brew time and fuel (`ContainerData`).
pub fn open_brewing_menu(server: &mut beichen_state::ServerState, player_id: i32, pos: BlockPos) {
use mc_protocol::packets::play_clientbound_world as wp;
    if server.players().players.get(&player_id).and_then(|p| p.open_menu.as_ref()).is_some() {
        crate::inventory::close_open_menu_for_replace(server, player_id);
    }
    let level = server.player_level(player_id);
    server.level_mut(level).world.ensure_brewing_stand(pos);
    let id = server.players().players.get(&player_id).map(|p| p.container_counter % 100 + 1).unwrap_or(1);
    let menu_type = mc_data::registry::protocol_id("minecraft:menu", "minecraft:brewing_stand").unwrap_or(11);
    let mut menu = beichen_menu::brewing::brewing_menu(pos, id);
    crate::brewing::fill_menu(&mut menu, &server.level(level).world, pos);
    menu.bind_block_entities(&server.level(level).world);
    crate::inventory::send_bedrock_open_container(server, player_id, &menu, menu_type, "");
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    p.container_counter = id;
    p.conn.send(wp::OpenScreen::ID, &wp::OpenScreen {
        container_id: id,
        menu_type,
        title: mc_protocol::text::Text::translatable("container.brewing"),
    });
    p.open_menu = Some(menu);
    crate::inventory::broadcast_open_menu_full(server, player_id);
}

#[cfg(test)]
mod mining_fatigue_tests {
    use super::{mining_fatigue_scale, sign_text_tag};

    #[test]
    fn scale_is_pow_0_3_per_amplifier_at_26_3() {
        // `(float)Math.pow(0.3, amplifier + 1)`, `Player` at 26.3.
        for (amp, want) in [(0, 0.3_f32), (1, 0.09), (2, 0.027), (3, 0.0081)] {
            let got = mining_fatigue_scale(amp);
            assert!((got - want).abs() < 1e-7, "amp {amp}: got {got}, want {want}");
        }
    }

    #[test]
    fn sign_text_tag_preserves_color_and_glowing() {
        let lines = [
            "\"hello\"".to_string(),
            String::new(),
            String::new(),
            String::new(),
        ];
        let mc_nbt::Tag::Compound(c) = sign_text_tag(&lines, "red", 1) else {
            panic!("expected compound");
        };
        assert_eq!(c.get("color"), Some(&mc_nbt::Tag::String("red".to_string())));
        assert_eq!(c.get("has_glowing_text"), Some(&mc_nbt::Tag::Byte(1)));
    }
}
