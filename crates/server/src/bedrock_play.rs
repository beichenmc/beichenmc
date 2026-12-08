//! Native tick-thread handlers for divergent Bedrock Edition mechanics:
//! - `PlayerAuthInput` (movement, eye-height conversion, pose/sneak/sprint,
//!   shield-on-crouch, block actions, item use, anticheat + rollback
//!   `CorrectMovement`)
//! - Atomic `ItemStackRequest` execution directly on `beichen-menu`
//! - `ModalFormResponse` → `dialog-response` / command dispatch
//! - `RequestChunkRadius`
//! - `/offhand` command for Bedrock touch/controller players

use beichen_menu::bedrock_stack::{
    self, BedrockContainer, StackAction, StackNetworkIdGen, StackRequest, StackResponse,
    StackResponseStatus, StackSlotRef,
};
use beichen_net::{
    BedrockAuthInputEvent, BedrockBlockActionKind, BedrockContainerId, BedrockHotbarDropEvent,
    BedrockOutboundEvent, BedrockSignUpdateEvent, BedrockStackAction, BedrockStackRequest,
    BedrockStackResponse, BedrockStackResponseContainer, BedrockStackResponseSlot,
    BedrockStackResponseStatus, BedrockStackSlotInfo,
};
use mc_data::math::BlockPos;
#[cfg(feature = "wasm-plugins")]
use mc_protocol::packets::play_clientbound_ui as up;
#[cfg(feature = "wasm-plugins")]
use mc_protocol::text::Text;
use mc_protocol::BlockHitResult;

use crate::gameplay::{blocks, inventory, items};
use crate::player::{self, conn::ConnExt as _, pose, shared_flags};
use crate::server::Server;

/// Shared flag bit for elytra gliding (`Entity.FLAG_FALL_FLYING = 7` → `0x80`).
const FLAG_FALL_FLYING: u8 = 0x80;

/// Compute the Java feet-level position from Bedrock's eye-level `PlayerAuthInput.pos`
/// and active `pose`.
#[inline]
pub fn bedrock_eye_to_feet(eye_pos: [f32; 3], active_pose: i32) -> (f64, f64, f64) {
    let eye_h = player::pose_eye_height(active_pose);
    (eye_pos[0] as f64, eye_pos[1] as f64 - eye_h, eye_pos[2] as f64)
}

/// Compute Bedrock's eye-level position from Java feet-level coordinates and `pose`.
#[inline]
pub fn feet_to_bedrock_eye(feet_x: f64, feet_y: f64, feet_z: f64, active_pose: i32) -> [f32; 3] {
    let eye_h = player::pose_eye_height(active_pose);
    [feet_x as f32, (feet_y + eye_h) as f32, feet_z as f32]
}

/// Return which hand (`0` = mainhand, `1` = offhand) holds a shield for Bedrock
/// shield-on-crouch activation, prioritizing offhand if both hands hold shields.
pub fn shield_hand_for_player(inv: &beichen_menu::Inventory) -> Option<i32> {
    if let Some(off) = &inv.slots[45].0
        && off.item.name() == "minecraft:shield"
    {
        return Some(1);
    }
    let sel = inv.selected_flat();
    if let Some(main) = &inv.slots[sel].0
        && main.item.name() == "minecraft:shield"
    {
        return Some(0);
    }
    None
}

/// Format a lightweight actionbar attack-cooldown indicator for Bedrock players.
/// Returns `None` when the attack cooldown is fully charged.
pub fn format_attack_cooldown_cue(attack_ticks: i32, full_ticks: i32) -> Option<String> {
    if full_ticks <= 0 || attack_ticks >= full_ticks {
        return None;
    }
    let frac = (attack_ticks.max(0) as f32 / full_ticks as f32).clamp(0.0, 1.0);
    let filled = (frac * 8.0).round() as usize;
    let empty = 8usize.saturating_sub(filled);
    let mut bar = String::with_capacity(24);
    bar.push_str("§7[§f");
    for _ in 0..filled {
        bar.push('|');
    }
    bar.push_str("§8");
    for _ in 0..empty {
        bar.push('.');
    }
    bar.push_str("§7]");
    Some(bar)
}

/// Native `NetEvent::BedrockAuthInput` handler.
pub fn handle_auth_input(server: &mut Server, eid: i32, input: BedrockAuthInputEvent) {
    let (loaded, shift_changed, now_sneaking, active_pose, wants_shield_start, wants_shield_stop) = {
        let Some(p) = server.0.players.players.get_mut(&eid) else {
            return;
        };
        let loaded = p.has_client_loaded();
        // Bedrock sends one PlayerAuthInput per client tick (even before SetLocalPlayerAsInitialized),
        // and never sends Java ClientTickEnd, so clear the Java per-tick gate unconditionally.
        p.received_position_this_tick = false;
        p.input_forward = input.move_vec[1] > 0.1;
        p.input_backward = input.move_vec[1] < -0.1;
        p.input_left = input.move_vec[0] > 0.1;
        p.input_right = input.move_vec[0] < -0.1;
        p.input_jump = input.flags.jumping || input.flags.start_jumping;
        p.input_sprint = input.flags.sprinting || input.flags.start_sprinting;

        let mut shift_changed = false;
        let mut now_sneaking = p.input_shift;
        if loaded {
            p.last_action = std::time::Instant::now();

            let next_sneak = if input.flags.start_sneaking {
                true
            } else if input.flags.stop_sneaking {
                false
            } else {
                input.flags.sneaking
            };
            if p.input_shift != next_sneak {
                p.input_shift = next_sneak;
                shift_changed = true;
                if next_sneak {
                    p.shared_flag_bits |= shared_flags::SHIFT;
                } else {
                    p.shared_flag_bits &= !shared_flags::SHIFT;
                }
                p.meta_dirty = true;
            }
            now_sneaking = p.input_shift;

            let next_sprint = if input.flags.start_sprinting {
                true
            } else if input.flags.stop_sprinting {
                false
            } else {
                input.flags.sprinting
            };
            let was_sprinting = (p.shared_flag_bits & shared_flags::SPRINTING) != 0;
            if was_sprinting != next_sprint {
                if next_sprint {
                    p.shared_flag_bits |= shared_flags::SPRINTING;
                } else {
                    p.shared_flag_bits &= !shared_flags::SPRINTING;
                }
                p.meta_dirty = true;
            }

            let was_swimming = (p.shared_flag_bits & shared_flags::SWIMMING) != 0;
            let next_swim = if input.flags.start_swimming {
                true
            } else if input.flags.stop_swimming {
                false
            } else {
                was_swimming || input.flags.swimming
            };
            if was_swimming != next_swim {
                if next_swim {
                    p.shared_flag_bits |= shared_flags::SWIMMING;
                } else {
                    p.shared_flag_bits &= !shared_flags::SWIMMING;
                }
                p.meta_dirty = true;
            }

            let was_gliding = (p.shared_flag_bits & FLAG_FALL_FLYING) != 0;
            let next_glide = if input.flags.start_gliding {
                true
            } else if input.flags.stop_gliding {
                false
            } else {
                was_gliding || input.flags.gliding
            };
            if was_gliding != next_glide {
                if next_glide {
                    p.shared_flag_bits |= FLAG_FALL_FLYING;
                } else {
                    p.shared_flag_bits &= !FLAG_FALL_FLYING;
                }
                p.meta_dirty = true;
            }

            let desired_pose = if next_glide {
                pose::FALL_FLYING
            } else if next_swim {
                pose::SWIMMING
            } else if next_sneak {
                pose::CROUCHING
            } else {
                pose::STANDING
            };
            if p.pose != desired_pose {
                p.pose = desired_pose;
                p.meta_dirty = true;
            }
        }

        let using_shield = p
            .use_item_stack
            .as_ref()
            .is_some_and(|s| s.item.name() == "minecraft:shield");
        let shield_hand = shield_hand_for_player(&p.inventory);
        let wants_shield_start = loaded && now_sneaking && p.use_item_stack.is_none() && shield_hand.is_some();
        let wants_shield_stop = loaded && !now_sneaking && using_shield;

        (
            loaded,
            shift_changed,
            now_sneaking,
            p.pose,
            wants_shield_start.then_some(shield_hand).flatten(),
            wants_shield_stop,
        )
    };

    if shift_changed && server.listens(crate::gameplay::EventKind::Sneak) {
        let mut g = server.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_sneak(server, eid, now_sneaking);
        }
        server.0.services.game = g;
    }

    // Native Bedrock shield-on-crouch activation & release.
    if let Some(hand) = wants_shield_start {
        server.with_acting(eid, |server| items::handle_use_item(server, eid, hand, 0));
    } else if wants_shield_stop {
        server.with_acting(eid, |server| items::handle_release_use_item(server, eid));
    }

    if !loaded {
        return;
    }

    // Convert Bedrock eye-level position to Java feet-level and drive `move_player`
    // (which runs collision, anticheat `ClientPhysicsTier::Bedrock`, and telemetry).
    let (feet_x, feet_y, feet_z) = bedrock_eye_to_feet(input.pos, active_pose);
    let was_on_ground = server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.on_ground);
    let on_ground = (input.flags.vertical_collision && input.delta[1] <= 0.01)
        || (was_on_ground
            && input.delta[1].abs() < 0.002
            && !input.flags.jumping
            && !input.flags.start_jumping);
    crate::play::move_player(
        server,
        eid,
        Some((feet_x, feet_y, feet_z)),
        Some((input.yaw, input.pitch)),
        on_ground,
        input.flags.horizontal_collision,
    );

    // If movement or anticheat rolled the player back, send native `CorrectMovement`
    // (`CorrectPlayerMovePrediction`) in Bedrock eye-level coordinates.
    if let Some(p) = server.0.players.players.get(&eid) {
        let dx = p.pos.x - feet_x;
        let dy = p.pos.y - feet_y;
        let dz = p.pos.z - feet_z;
        if dx * dx + dy * dy + dz * dz > 0.04 {
            p.conn.send_bedrock(BedrockOutboundEvent::CorrectMovement {
                pos: feet_to_bedrock_eye(p.pos.x, p.pos.y, p.pos.z, p.pose),
                delta: [0.0, 0.0, 0.0],
                on_ground: p.on_ground,
                tick: input.tick,
            });
        }
    }

    // Block break / abort / stop actions bundled in PlayerAuthInput.
    // Bedrock routinely emits `AbortBreak(pos)` BEFORE `PredictDestroyBlock(pos)` in the same
    // tick when finishing a break, plus `StopBreak(0,0,0)` on release. Skip any same-tick
    // `AbortBreak` for a position that also has `PredictDestroyBlock`, and ignore `StopBreak`.
    let predicted_breaks: Vec<BlockPos> = input
        .block_actions
        .iter()
        .filter(|ba| ba.kind == BedrockBlockActionKind::PredictDestroyBlock)
        .map(|ba| BlockPos::new(ba.pos[0], ba.pos[1], ba.pos[2]))
        .collect();
    for ba in &input.block_actions {
        let pos = BlockPos::new(ba.pos[0], ba.pos[1], ba.pos[2]);
        let action = match ba.kind {
            BedrockBlockActionKind::StartBreak => blocks::action::START_DESTROY_BLOCK,
            BedrockBlockActionKind::AbortBreak => {
                if predicted_breaks.contains(&pos) {
                    continue;
                }
                blocks::action::ABORT_DESTROY_BLOCK
            }
            BedrockBlockActionKind::PredictDestroyBlock => blocks::action::STOP_DESTROY_BLOCK,
            BedrockBlockActionKind::StopBreak
            | BedrockBlockActionKind::CrackBreak
            | BedrockBlockActionKind::ContinueBreak => continue,
        };
        server.with_acting(eid, |server| {
            blocks::handle_player_action(server, eid, action, pos, ba.face, 0);
        });
        // If Bedrock predicted a break that the server didn't accept or arm for delayed
        // destroy (e.g. out of reach or missed StartBreak), resync the block immediately so
        // the client never sees an invisible solid ghost block.
        if ba.kind == BedrockBlockActionKind::PredictDestroyBlock {
            let (lvl, still_pending) = server
                .0
                .players
                .players
                .get(&eid)
                .map(|p| (p.level, p.destroying == Some(pos) || p.delayed_destroy.is_some_and(|(dp, _)| dp == pos)))
                .unwrap_or((beichen_state::level::LevelId::OVERWORLD, true));
            let now_state = server.0.worlds.levels[lvl.0 as usize].world.block_state(pos);
            if !now_state.is_air() && !still_pending {
                tracing::debug!(eid, ?pos, block = now_state.block().name(), "Bedrock PredictDestroyBlock rejected/desynced; resyncing block");
                if let Some(p) = server.0.players.players.get(&eid) {
                    p.conn.send(
                        mc_protocol::packets::play_clientbound_world::BlockUpdate::ID,
                        &mc_protocol::packets::play_clientbound_world::BlockUpdate {
                            pos,
                            state: now_state,
                        },
                    );
                }
            }
        }
    }

    // Item-use / block-interact / break-block action bundled in PlayerAuthInput.
    if let Some(use_act) = input.item_use {
        if (0..9).contains(&use_act.hotbar_slot)
            && server
                .0
                .players
                .players
                .get(&eid)
                .is_some_and(|p| p.inventory.selected != use_act.hotbar_slot)
        {
            inventory::handle_set_carried_item(&mut server.0, eid, use_act.hotbar_slot as i16);
        }
        if use_act.action_type == 1 {
            server.with_acting(eid, |server| items::handle_use_item(server, eid, 0, 0));
        } else if use_act.action_type == 0 {
            let hit = BlockHitResult {
                pos: BlockPos::new(
                    use_act.block_pos[0],
                    use_act.block_pos[1],
                    use_act.block_pos[2],
                ),
                direction: use_act.face.clamp(0, 5) as u8,
                cursor: mc_data::math::Vec3::new(
                    use_act.click_pos[0] as f64,
                    use_act.click_pos[1] as f64,
                    use_act.click_pos[2] as f64,
                ),
                inside: false,
                world_border_hit: false,
            };
            let consumed = server.with_acting(eid, |server| {
                blocks::handle_use_item_on_consumed(server, eid, hit, 0, 0)
            });
            // Bedrock does not send a follow-up UseItem(ClickAir) after a PASSing UseItemOn;
            // fall back to item use so food/potions/bows/shields/armor work while looking at blocks.
            if !consumed {
                server.with_acting(eid, |server| items::handle_use_item(server, eid, 0, 0));
            }
        } else if use_act.action_type == 2 {
            // UseItemActionBreakBlock (2): fallback finish-break if client didn't also send PredictDestroyBlock.
            let pos = BlockPos::new(
                use_act.block_pos[0],
                use_act.block_pos[1],
                use_act.block_pos[2],
            );
            if !predicted_breaks.contains(&pos) {
                server.with_acting(eid, |server| {
                    blocks::handle_player_action(
                        server,
                        eid,
                        blocks::action::STOP_DESTROY_BLOCK,
                        pos,
                        use_act.face,
                        0,
                    );
                });
            }
        }
    }

    // Lightweight Bedrock attack-cooldown actionbar cue (emitted every 4 ticks while charging).
    if server.0.core.tick_count % 4 == 0
        && let Some(p) = server.0.players.players.get(&eid)
        && p.conn.is_bedrock()
        && let Some(cue) = format_attack_cooldown_cue(p.attack_strength_ticks, 12)
    {
        p.conn.send_bedrock(BedrockOutboundEvent::ActionBar { text: cue });
    }
}

/// Native `NetEvent::BedrockItemStackRequest` handler — executes every request
/// atomically directly on the player's real `Inventory` and open `Menu`.
pub fn handle_item_stack_request(
    server: &mut Server,
    eid: i32,
    requests: Vec<BedrockStackRequest>,
) {
    if requests.is_empty() {
        return;
    }
    let Some(level) = server.0.players.players.get(&eid).map(|p| p.level) else {
        return;
    };

    let mut responses = Vec::with_capacity(requests.len());
    // Temporary local IDs inside `execute_request` are remapped to the single global
    // `beichen_bedrock::proto::inventory::alloc_stack_network_id()` counter inside
    // `from_menu_response` so InventoryContent, InventorySlot, and ItemStackResponse
    // never collide.
    let mut id_gen = StackNetworkIdGen::new(1);
    let mut all_drops = Vec::new();
    let mut total_xp_drain = 0i32;
    let mut total_xp_award = 0i32;
    let mut equip_dirty = false;
    let mut any_ok = false;

    let (mount_equip_before, enchant_data_before) = server
        .0
        .players
        .players
        .get(&eid)
        .and_then(|p| p.open_menu.as_ref())
        .map(|m| {
            let mount = if matches!(m.kind, beichen_menu::MenuKind::MountInventory { .. })
                && m.locals.len() >= 2
            {
                Some((m.locals[0].clone(), m.locals[1].clone()))
            } else {
                None
            };
            let ench = if matches!(m.kind, beichen_menu::MenuKind::Enchant { .. }) {
                Some(m.data.clone())
            } else {
                None
            };
            (mount, ench)
        })
        .unwrap_or((None, None));

    for req in &requests {
        // 1. Virtual plugin GUI (`Gui` / `FreeGui`) click hook before touching slots.
        let gui_info = server
            .0
            .players
            .players
            .get(&eid)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| match m.kind {
                beichen_menu::MenuKind::Gui { .. } | beichen_menu::MenuKind::FreeGui { .. } => {
                    Some((m.id, m.locals.len()))
                }
                _ => None,
            });
        if let Some((cid, local_len)) = gui_info {
            let (clicked_slot, is_quick_move) = extract_gui_click_target(req, local_len);
            if !inventory::handle_bedrock_gui_click(
                &mut server.0,
                eid,
                cid,
                clicked_slot,
                is_quick_move,
            ) {
                responses.push(BedrockStackResponse {
                    status: BedrockStackResponseStatus::Error,
                    request_id: req.request_id,
                    containers: Vec::new(),
                });
                continue;
            }
        }

        // 2. Enchanting table option selection: Bedrock sends `CraftRecipe { recipe_network_id: 1..=3 }`.
        let enchant_click = server
            .0
            .players
            .players
            .get(&eid)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| {
                if matches!(m.kind, beichen_menu::MenuKind::Enchant { .. }) {
                    req.actions.iter().find_map(|a| match a {
                        BedrockStackAction::CraftRecipe {
                            recipe_network_id, ..
                        } if (1..=3).contains(recipe_network_id) => {
                            Some((m.id, (*recipe_network_id - 1) as i32))
                        }
                        _ => None,
                    })
                } else {
                    None
                }
            });
        if let Some((cid, button)) = enchant_click {
            inventory::handle_container_button(&mut server.0, eid, cid, button);
            let mut ench_containers = Vec::new();
            if let Some(p) = server.0.players.players.get(&eid)
                && let Some(menu) = p.open_menu.as_ref()
                && menu.locals.len() >= 2
            {
                for (cid_br, slot_br, local_idx) in [
                    (BedrockContainerId::EnchantingInput, 14u8, 0usize),
                    (BedrockContainerId::EnchantingMaterial, 15u8, 1usize),
                ] {
                    let (count, net_id, item_opt) = match &menu.locals[local_idx].0 {
                        Some(st) if !st.is_empty() => (
                            st.count.clamp(0, u8::MAX as i32) as u8,
                            beichen_bedrock::proto::inventory::alloc_stack_network_id(),
                            Some(st.clone()),
                        ),
                        _ => (0, 0, None),
                    };
                    ench_containers.push(BedrockStackResponseContainer {
                        container: cid_br,
                        dynamic_container_id: None,
                        slots: vec![BedrockStackResponseSlot {
                            slot: slot_br,
                            hotbar_slot: slot_br,
                            count,
                            stack_network_id: net_id,
                            custom_name: String::new(),
                            durability_correction: 0,
                            item: item_opt,
                        }],
                    });
                }
            }
            any_ok = true;
            responses.push(BedrockStackResponse {
                status: BedrockStackResponseStatus::Ok,
                request_id: req.request_id,
                containers: ench_containers,
            });
            continue;
        }

        // 3. Standard atomic ItemStackRequest execution on `beichen-menu`.
        let world = &server.0.worlds.levels[level.0 as usize].world;
        let Some(p) = server.0.players.players.get_mut(&eid) else {
            return;
        };
        let creative = p.gamemode == player::GAMEMODE_CREATIVE;
        let spectator = p.gamemode == player::GAMEMODE_SPECTATOR;
        let xp_level = p.xp_level;

        let had_open = p.open_menu.is_some();
        let mut menu = p.open_menu.take().unwrap_or_else(|| {
            let mut m = beichen_menu::Menu::inventory();
            m.carried = p.inventory.carried.clone();
            m.locals[0] = p.craft_result.clone();
            for (i, slot) in p.craft_grid.iter().enumerate().take(4) {
                m.locals[i + 1] = slot.clone();
            }
            m
        });

        let menu_req = to_menu_request(req);
        let mut ctx = beichen_menu::click::MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative,
            enchantments: mc_rules::enchant::registry(),
            spectator,
            xp_level,
            xp_drain: 0,
            xp_award: 0,
            drops: Vec::new(),
            equipment_dirty: false,
            crafted: Vec::new(),
            crafted_items: Vec::new(),
            potions_taken: Vec::new(),
            bundle_sounds: Vec::new(),
        };
        let resp = bedrock_stack::execute_request(&mut ctx, &mut menu, &menu_req, &mut id_gen);
        if resp.status == StackResponseStatus::Ok {
            any_ok = true;
        }
        total_xp_drain += ctx.xp_drain;
        total_xp_award += ctx.xp_award;
        equip_dirty |= ctx.equipment_dirty;
        all_drops.extend(ctx.drops);
        responses.push(from_menu_response(resp));

        if had_open {
            p.open_menu = Some(menu);
        } else {
            p.inventory.carried = menu.carried.clone();
            p.craft_result = menu.locals[0].clone();
            for (i, slot) in p.craft_grid.iter_mut().enumerate().take(4) {
                *slot = menu.locals[i + 1].clone();
            }
        }
    }

    if (total_xp_drain > 0 || total_xp_award > 0)
        && let Some(p) = server.0.players.players.get_mut(&eid)
    {
        if total_xp_drain > 0 && p.gamemode != player::GAMEMODE_CREATIVE {
            beichen_combat::health::give_experience_levels(p, -total_xp_drain);
            p.xp_dirty = true;
        }
        if total_xp_award > 0 {
            beichen_combat::health::give_experience_points(p, total_xp_award);
            p.xp_dirty = true;
        }
    }
    for (stack, thrown) in all_drops {
        crate::gameplay::entities::drop_item_from_player(
            &mut server.0,
            eid,
            stack,
            false,
            thrown,
            crate::gameplay::entities::Prediction::Predicted,
        );
    }
    if equip_dirty
        && let Some(p) = server.0.players.players.get_mut(&eid)
    {
        p.equipment_dirty = true;
    }

    // Flush ALL open block/entity/team menus back to world/entities/team store.
    if server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.open_menu.is_some())
    {
        inventory::flush_bedrock_open_menu(&mut server.0, eid, mount_equip_before);
    }

    // Emit updated `PlayerEnchantOptions` if enchanting table offers changed.
    if let Some(before) = enchant_data_before
        && let Some(p) = server.0.players.players.get_mut(&eid)
        && let Some(menu) = p.open_menu.as_mut()
        && matches!(menu.kind, beichen_menu::MenuKind::Enchant { .. })
        && menu.data != before
    {
        menu.remote_data.clone_from(&menu.data);
        inventory::send_bedrock_enchant_options(&server.0, eid);
    }

    // Sync Java remote slot mirrors after Ok responses so end-of-tick broadcasts do not
    // re-send modified slots and clobber Bedrock's fresh stack_network_ids.
    if any_ok
        && let Some(p) = server.0.players.players.get_mut(&eid)
    {
        inventory::sync_bedrock_remote_after_stack_request(p);
    }

    if let Some(p) = server.0.players.players.get(&eid) {
        p.conn
            .send_bedrock(BedrockOutboundEvent::ItemStackResponse { responses });
    }
}

/// Extract the clicked local slot index and shift-move intent from a Bedrock `ItemStackRequest`
/// targeting a virtual `MenuKind::Gui` / `FreeGui`.
fn extract_gui_click_target(req: &BedrockStackRequest, local_len: usize) -> (i32, bool) {
    let is_gui_container = |c: BedrockContainerId| {
        matches!(c, BedrockContainerId::Container | BedrockContainerId::Barrel)
    };
    let is_player_container = |c: BedrockContainerId| {
        matches!(
            c,
            BedrockContainerId::Hotbar
                | BedrockContainerId::Inventory
                | BedrockContainerId::HotbarAndInventory
        )
    };
    for act in &req.actions {
        match act {
            BedrockStackAction::Take { src, dst, .. }
            | BedrockStackAction::Place { src, dst, .. } => {
                if is_gui_container(src.container) {
                    return (i32::from(src.slot), is_player_container(dst.container));
                }
                if is_gui_container(dst.container) {
                    return (i32::from(dst.slot), is_player_container(src.container));
                }
            }
            BedrockStackAction::Swap { src, dst } => {
                if is_gui_container(src.container) {
                    return (i32::from(src.slot), false);
                }
                if is_gui_container(dst.container) {
                    return (i32::from(dst.slot), false);
                }
            }
            BedrockStackAction::Drop { src, .. } | BedrockStackAction::Destroy { src, .. } => {
                if is_gui_container(src.container) {
                    return (i32::from(src.slot), false);
                }
            }
            _ => {}
        }
    }
    let _ = local_len;
    (-999, false)
}

/// Native `NetEvent::BedrockHotbarDrop` handler (Q / Ctrl+Q drop).
pub fn handle_hotbar_drop(server: &mut Server, eid: i32, ev: BedrockHotbarDropEvent) {
    server.with_acting(eid, |server| {
        inventory::handle_bedrock_hotbar_drop(server, eid, ev.slot, ev.count);
    });
}

/// Native `NetEvent::BedrockLeaveVehicle` handler (`Interact` action 3).
pub fn handle_leave_vehicle(server: &mut Server, eid: i32) {
    server.with_acting(eid, |server| {
        crate::gameplay::passengers::dismount(server, eid);
    });
}

/// Native `NetEvent::BedrockSignUpdate` handler (C2S `BlockEntityData` `0x38` on signs).
pub fn handle_sign_update(server: &mut Server, eid: i32, ev: BedrockSignUpdateEvent) {
    let pos = BlockPos::new(ev.pos[0], ev.pos[1], ev.pos[2]);
    let split_lines = |text: &str| -> [String; 4] {
        let mut out = [String::new(), String::new(), String::new(), String::new()];
        for (i, line) in text.split('\n').take(4).enumerate() {
            out[i] = line.trim_end_matches('\r').to_string();
        }
        out
    };
    let front_lines = split_lines(&ev.front_text);
    server.with_acting(eid, |server| {
        blocks::handle_sign_update(server, eid, pos, true, front_lines);
    });
    if !ev.back_text.is_empty() {
        let back_lines = split_lines(&ev.back_text);
        server.with_acting(eid, |server| {
            blocks::handle_sign_update(server, eid, pos, false, back_lines);
        });
    }
}

/// Native `NetEvent::BedrockModalFormResponse` handler — parses the Bedrock
/// Form JSON response against the stored `dialogs.wit` correlation entry and
/// dispatches the EXACT same `on_custom_click` → `dialog-response` event as Java!
#[cfg(not(feature = "wasm-plugins"))]
pub fn handle_modal_form_response(
    _server: &mut Server,
    _eid: i32,
    _form_id: u32,
    _response_json: Option<String>,
) {
}

#[cfg(feature = "wasm-plugins")]
pub fn handle_modal_form_response(
    server: &mut Server,
    eid: i32,
    form_id: u32,
    response_json: Option<String>,
) {
    let Some(uuid) = server.0.players.players.get(&eid).map(|p| p.identity.uuid) else {
        return;
    };
    let Some(outcome) = beichen_plugin_bridge::bedrock_forms::take_and_parse_form_response(
        uuid,
        form_id,
        response_json.as_deref(),
    ) else {
        return;
    };

    match outcome {
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::Dismissed
        | beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::NoOp => {}
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::CustomClick { id, payload } => {
            if server.listens(crate::gameplay::EventKind::CustomClick) {
                let mut g = server.0.services.game.take();
                if let Some(g) = g.as_mut() {
                    g.on_custom_click(server, eid, &id, payload.as_ref());
                }
                server.0.services.game = g;
            }
        }
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::RunCommand(cmd) => {
            let clean = cmd.strip_prefix('/').unwrap_or(&cmd);
            crate::play::chat_command(server, eid, clean);
        }
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::OpenUrl(url) => {
            if let Some(p) = server.0.players.players.get(&eid) {
                p.conn.send(
                    up::SystemChat::ID,
                    &up::SystemChat {
                        content: Text::literal(format!("URL: {url}")),
                        overlay: false,
                    },
                );
            }
        }
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::SuggestCommand(cmd) => {
            if let Some(p) = server.0.players.players.get(&eid) {
                p.conn.send(
                    up::SystemChat::ID,
                    &up::SystemChat {
                        content: Text::literal(format!("Command: {cmd}")),
                        overlay: false,
                    },
                );
            }
        }
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::CopyToClipboard(val) => {
            if let Some(p) = server.0.players.players.get(&eid) {
                p.conn.send(
                    up::SystemChat::ID,
                    &up::SystemChat {
                        content: Text::literal(val),
                        overlay: false,
                    },
                );
            }
        }
    }
}

/// Native `NetEvent::BedrockChunkRadius` handler.
pub fn handle_chunk_radius(server: &mut Server, eid: i32, radius: i32) {
    let max_vd = server.0.core.config.bedrock.view_distance.clamp(2, 64);
    let clamped = radius.clamp(2, max_vd);
    if let Some(p) = server.0.players.players.get_mut(&eid) {
        p.client_options.view_distance = clamped.min(i8::MAX as i32) as i8;
        p.requested_view_distance = clamped;
        p.conn
            .send_bedrock(BedrockOutboundEvent::ChunkRadiusUpdated { radius: clamped });
    }
}

/// Zero-size `mc_world::BedrockWorldMapper` backed by `BedrockMappings::global()`.
pub struct GlobalBedrockMapper;

impl mc_world::BedrockWorldMapper for GlobalBedrockMapper {
    fn map_block_state(&self, java_state: mc_data::block::BlockState) -> (u32, bool) {
        beichen_bedrock::mapping::BedrockMappings::global()
            .java_block_state_to_bedrock_full(i32::from(java_state.0))
    }

    fn map_biome(&self, java_biome_id: u32) -> u32 {
        beichen_bedrock::mapping::BedrockMappings::global().java_biome_id_to_bedrock(java_biome_id)
    }

    fn air_runtime_id(&self) -> u32 {
        beichen_bedrock::mapping::BedrockMappings::global().air_runtime_id
    }

    fn water_runtime_id(&self) -> u32 {
        beichen_bedrock::mapping::BedrockMappings::global().water_runtime_id
    }
}

/// Shared `Arc<dyn BedrockWorldMapper>` singleton for `ChunkIo` Bedrock encoding.
pub fn global_bedrock_mapper() -> std::sync::Arc<dyn mc_world::BedrockWorldMapper> {
    static MAPPER: std::sync::OnceLock<std::sync::Arc<dyn mc_world::BedrockWorldMapper>> =
        std::sync::OnceLock::new();
    std::sync::Arc::clone(MAPPER.get_or_init(|| std::sync::Arc::new(GlobalBedrockMapper)))
}

/// Convert a server `LevelId` to Bedrock's dimension integer (`0=overworld, 1=nether, 2=end`).
#[inline]
pub fn bedrock_dimension_id(level: crate::level::LevelId) -> i32 {
    match level.0 {
        1 => 1,
        2 => 2,
        _ => 0,
    }
}

/// Stream pending chunks directly from `World::get_or_request_bedrock_chunk_frame`
/// to a Bedrock connection — zero Java `LevelChunkWithLight` encoding!
pub fn stream_bedrock_chunks(
    sender: &mut beichen_player::chunk_stream::ChunkSender,
    world: &mut beichen_world::World,
    player_chunk: mc_data::math::ChunkPos,
    player_y: i32,
    dimension: i32,
    conn: &beichen_net::ConnHandle,
) -> usize {
    let mapper = global_bedrock_mapper();
    let sent = sender.drain_bedrock_chunks(
        player_chunk,
        8,
        &mut |pos| {
            use beichen_player::chunk_stream::Probe;
            match world.get_or_request_bedrock_chunk_frame(pos, dimension, &mapper) {
                beichen_world::state::FrameProbe::Ready(body) => Probe::Send(body),
                beichen_world::state::FrameProbe::InFlight => Probe::Wait,
                beichen_world::state::FrameProbe::Unsendable => Probe::Gone,
            }
        },
        &mut |_pos, body| {
            conn.send_bedrock(BedrockOutboundEvent::LevelChunkRaw(body));
        },
    );
    if sent > 0 {
        conn.send_bedrock(BedrockOutboundEvent::PublisherUpdate {
            center_x: player_chunk.x * 16,
            center_y: player_y,
            center_z: player_chunk.z * 16,
            radius_blocks: 128,
        });
    }
    sent
}

/// Native `NetEvent::BedrockSubChunkRequest` (`0xAF`) handler — encodes requested
/// v9 subchunks directly via `World::encode_bedrock_subchunk` and emits `SubChunk` (`0xAE`).
pub fn handle_subchunk_request(
    server: &mut Server,
    eid: i32,
    dimension: i32,
    base_pos: [i32; 3],
    offsets: Vec<[i8; 3]>,
) {
    let Some((level, conn)) = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| (p.level, p.conn.clone()))
    else {
        return;
    };
    let world = &server.0.worlds.levels[level.0 as usize].world;
    let mapper = GlobalBedrockMapper;
    let mut entries = Vec::with_capacity(offsets.len());
    for off in offsets {
        let cx = base_pos[0].saturating_add(i32::from(off[0]));
        let sy = base_pos[1].saturating_add(i32::from(off[1])).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
        let cz = base_pos[2].saturating_add(i32::from(off[2]));
        entries.push(world.encode_bedrock_subchunk(
            mc_data::math::ChunkPos::new(cx, cz),
            sy,
            off,
            &mapper,
        ));
    }
    let body = mc_world::encode_bedrock_subchunk_packet_body(dimension, base_pos, &entries);
    conn.send_bedrock(BedrockOutboundEvent::SubChunkRaw(body));
}

/// Native `/offhand` command action for Bedrock touch/controller players (and Java).
pub fn handle_offhand_command(server: &mut Server, eid: i32) {
    inventory::handle_swap_offhand(server, eid);
}

fn to_menu_container(c: BedrockContainerId) -> BedrockContainer {
    match c {
        BedrockContainerId::AnvilInput => BedrockContainer::AnvilInput,
        BedrockContainerId::AnvilMaterial => BedrockContainer::AnvilMaterial,
        BedrockContainerId::AnvilResult => BedrockContainer::AnvilResult,
        BedrockContainerId::SmithingTableInput => BedrockContainer::SmithingTableInput,
        BedrockContainerId::SmithingTableMaterial => BedrockContainer::SmithingTableMaterial,
        BedrockContainerId::SmithingTableResult => BedrockContainer::SmithingTableResult,
        BedrockContainerId::Armor => BedrockContainer::Armor,
        BedrockContainerId::Container => BedrockContainer::Container,
        BedrockContainerId::BeaconPayment => BedrockContainer::BeaconPayment,
        BedrockContainerId::BrewingInput => BedrockContainer::BrewingInput,
        BedrockContainerId::BrewingResult => BedrockContainer::BrewingResult,
        BedrockContainerId::BrewingFuel => BedrockContainer::BrewingFuel,
        BedrockContainerId::HotbarAndInventory => BedrockContainer::HotbarAndInventory,
        BedrockContainerId::CraftingInput => BedrockContainer::CraftingInput,
        BedrockContainerId::CraftingOutput => BedrockContainer::CraftingOutput,
        BedrockContainerId::EnchantingInput => BedrockContainer::EnchantingInput,
        BedrockContainerId::EnchantingMaterial => BedrockContainer::EnchantingMaterial,
        BedrockContainerId::FurnaceFuel => BedrockContainer::FurnaceFuel,
        BedrockContainerId::FurnaceIngredient => BedrockContainer::FurnaceIngredient,
        BedrockContainerId::FurnaceResult => BedrockContainer::FurnaceResult,
        BedrockContainerId::HorseEquip => BedrockContainer::HorseEquip,
        BedrockContainerId::Hotbar => BedrockContainer::Hotbar,
        BedrockContainerId::Inventory => BedrockContainer::Inventory,
        BedrockContainerId::ShulkerBox => BedrockContainer::ShulkerBox,
        BedrockContainerId::TradeIngredient1 => BedrockContainer::TradeIngredient1,
        BedrockContainerId::TradeIngredient2 => BedrockContainer::TradeIngredient2,
        BedrockContainerId::TradeResult => BedrockContainer::TradeResult,
        BedrockContainerId::Offhand => BedrockContainer::Offhand,
        BedrockContainerId::LoomInput => BedrockContainer::LoomInput,
        BedrockContainerId::LoomDye => BedrockContainer::LoomDye,
        BedrockContainerId::LoomMaterial => BedrockContainer::LoomMaterial,
        BedrockContainerId::LoomResult => BedrockContainer::LoomResult,
        BedrockContainerId::BlastFurnaceIngredient => BedrockContainer::BlastFurnaceIngredient,
        BedrockContainerId::SmokerIngredient => BedrockContainer::SmokerIngredient,
        BedrockContainerId::Trade2Ingredient1 => BedrockContainer::Trade2Ingredient1,
        BedrockContainerId::Trade2Ingredient2 => BedrockContainer::Trade2Ingredient2,
        BedrockContainerId::Trade2Result => BedrockContainer::Trade2Result,
        BedrockContainerId::GrindstoneInput => BedrockContainer::GrindstoneInput,
        BedrockContainerId::GrindstoneAdditional => BedrockContainer::GrindstoneAdditional,
        BedrockContainerId::GrindstoneResult => BedrockContainer::GrindstoneResult,
        BedrockContainerId::StonecutterInput => BedrockContainer::StonecutterInput,
        BedrockContainerId::StonecutterResult => BedrockContainer::StonecutterResult,
        BedrockContainerId::CartographyInput => BedrockContainer::CartographyInput,
        BedrockContainerId::CartographyAdditional => BedrockContainer::CartographyAdditional,
        BedrockContainerId::CartographyResult => BedrockContainer::CartographyResult,
        BedrockContainerId::Barrel => BedrockContainer::Barrel,
        BedrockContainerId::Cursor => BedrockContainer::Cursor,
        BedrockContainerId::CreatedOutput => BedrockContainer::CreatedOutput,
        BedrockContainerId::SmithingTableTemplate => BedrockContainer::SmithingTableTemplate,
        BedrockContainerId::Crafter => BedrockContainer::Crafter,
        BedrockContainerId::Dynamic => BedrockContainer::Dynamic,
    }
}

fn from_menu_container(c: BedrockContainer) -> BedrockContainerId {
    match c {
        BedrockContainer::AnvilInput => BedrockContainerId::AnvilInput,
        BedrockContainer::AnvilMaterial => BedrockContainerId::AnvilMaterial,
        BedrockContainer::AnvilResult => BedrockContainerId::AnvilResult,
        BedrockContainer::SmithingTableInput => BedrockContainerId::SmithingTableInput,
        BedrockContainer::SmithingTableMaterial => BedrockContainerId::SmithingTableMaterial,
        BedrockContainer::SmithingTableResult => BedrockContainerId::SmithingTableResult,
        BedrockContainer::Armor => BedrockContainerId::Armor,
        BedrockContainer::Container => BedrockContainerId::Container,
        BedrockContainer::BeaconPayment => BedrockContainerId::BeaconPayment,
        BedrockContainer::BrewingInput => BedrockContainerId::BrewingInput,
        BedrockContainer::BrewingResult => BedrockContainerId::BrewingResult,
        BedrockContainer::BrewingFuel => BedrockContainerId::BrewingFuel,
        BedrockContainer::HotbarAndInventory => BedrockContainerId::HotbarAndInventory,
        BedrockContainer::CraftingInput => BedrockContainerId::CraftingInput,
        BedrockContainer::CraftingOutput => BedrockContainerId::CraftingOutput,
        BedrockContainer::EnchantingInput => BedrockContainerId::EnchantingInput,
        BedrockContainer::EnchantingMaterial => BedrockContainerId::EnchantingMaterial,
        BedrockContainer::FurnaceFuel => BedrockContainerId::FurnaceFuel,
        BedrockContainer::FurnaceIngredient => BedrockContainerId::FurnaceIngredient,
        BedrockContainer::FurnaceResult => BedrockContainerId::FurnaceResult,
        BedrockContainer::HorseEquip => BedrockContainerId::HorseEquip,
        BedrockContainer::Hotbar => BedrockContainerId::Hotbar,
        BedrockContainer::Inventory => BedrockContainerId::Inventory,
        BedrockContainer::ShulkerBox => BedrockContainerId::ShulkerBox,
        BedrockContainer::TradeIngredient1 => BedrockContainerId::TradeIngredient1,
        BedrockContainer::TradeIngredient2 => BedrockContainerId::TradeIngredient2,
        BedrockContainer::TradeResult => BedrockContainerId::TradeResult,
        BedrockContainer::Offhand => BedrockContainerId::Offhand,
        BedrockContainer::LoomInput => BedrockContainerId::LoomInput,
        BedrockContainer::LoomDye => BedrockContainerId::LoomDye,
        BedrockContainer::LoomMaterial => BedrockContainerId::LoomMaterial,
        BedrockContainer::LoomResult => BedrockContainerId::LoomResult,
        BedrockContainer::BlastFurnaceIngredient => BedrockContainerId::BlastFurnaceIngredient,
        BedrockContainer::SmokerIngredient => BedrockContainerId::SmokerIngredient,
        BedrockContainer::Trade2Ingredient1 => BedrockContainerId::Trade2Ingredient1,
        BedrockContainer::Trade2Ingredient2 => BedrockContainerId::Trade2Ingredient2,
        BedrockContainer::Trade2Result => BedrockContainerId::Trade2Result,
        BedrockContainer::GrindstoneInput => BedrockContainerId::GrindstoneInput,
        BedrockContainer::GrindstoneAdditional => BedrockContainerId::GrindstoneAdditional,
        BedrockContainer::GrindstoneResult => BedrockContainerId::GrindstoneResult,
        BedrockContainer::StonecutterInput => BedrockContainerId::StonecutterInput,
        BedrockContainer::StonecutterResult => BedrockContainerId::StonecutterResult,
        BedrockContainer::CartographyInput => BedrockContainerId::CartographyInput,
        BedrockContainer::CartographyAdditional => BedrockContainerId::CartographyAdditional,
        BedrockContainer::CartographyResult => BedrockContainerId::CartographyResult,
        BedrockContainer::Barrel => BedrockContainerId::Barrel,
        BedrockContainer::Cursor => BedrockContainerId::Cursor,
        BedrockContainer::CreatedOutput => BedrockContainerId::CreatedOutput,
        BedrockContainer::SmithingTableTemplate => BedrockContainerId::SmithingTableTemplate,
        BedrockContainer::Crafter => BedrockContainerId::Crafter,
        BedrockContainer::Dynamic => BedrockContainerId::Dynamic,
    }
}

fn to_menu_slot(s: BedrockStackSlotInfo) -> StackSlotRef {
    StackSlotRef {
        container: to_menu_container(s.container),
        slot: s.slot,
        stack_network_id: s.stack_network_id,
        dynamic_container_id: s.dynamic_container_id,
    }
}

fn to_menu_request(req: &BedrockStackRequest) -> StackRequest {
    let actions = req
        .actions
        .iter()
        .filter_map(|a| match a {
            BedrockStackAction::Take { count, src, dst } => Some(StackAction::Take {
                count: *count,
                src: to_menu_slot(*src),
                dst: to_menu_slot(*dst),
            }),
            BedrockStackAction::Place { count, src, dst } => Some(StackAction::Place {
                count: *count,
                src: to_menu_slot(*src),
                dst: to_menu_slot(*dst),
            }),
            BedrockStackAction::Swap { src, dst } => Some(StackAction::Swap {
                src: to_menu_slot(*src),
                dst: to_menu_slot(*dst),
            }),
            BedrockStackAction::Drop {
                count,
                src,
                randomly,
            } => Some(StackAction::Drop {
                count: *count,
                src: to_menu_slot(*src),
                randomly: *randomly,
            }),
            BedrockStackAction::Destroy { count, src } => Some(StackAction::Destroy {
                count: *count,
                src: to_menu_slot(*src),
            }),
            BedrockStackAction::Consume { count, src } => Some(StackAction::Consume {
                count: *count,
                src: to_menu_slot(*src),
            }),
            BedrockStackAction::CraftRecipe {
                recipe_network_id,
                times_crafted,
            } => Some(StackAction::CraftRecipe {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
            }),
            BedrockStackAction::CraftRecipeAuto {
                recipe_network_id,
                times_crafted,
                resolved_output,
                required_ingredients,
            } => Some(StackAction::CraftRecipeAuto {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
                resolved_output: resolved_output.clone(),
                required_ingredients: required_ingredients.clone(),
            }),
            BedrockStackAction::CraftRecipeAutoTagged {
                recipe_network_id,
                times_crafted,
                requires_3x3,
                resolved_output,
                required_ingredient_groups,
            } => Some(StackAction::CraftRecipeAutoTagged {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
                requires_3x3: *requires_3x3,
                resolved_output: resolved_output.clone(),
                required_ingredient_groups: required_ingredient_groups.clone(),
            }),
            BedrockStackAction::CraftCreative {
                creative_item_network_id,
                times_crafted,
                resolved_item,
            } => Some(StackAction::CraftCreative {
                creative_item_network_id: *creative_item_network_id,
                times_crafted: *times_crafted,
                resolved_item: resolved_item.clone(),
            }),
            BedrockStackAction::CraftResultsDeprecated {
                results,
                times_crafted,
            } => Some(StackAction::CraftResultsDeprecated {
                results: results.clone(),
                times_crafted: *times_crafted,
            }),
            BedrockStackAction::Create { results_slot } => Some(StackAction::Create {
                results_slot: *results_slot,
            }),
            BedrockStackAction::CraftRecipeOptional {
                recipe_network_id,
                filter_string_index,
            } => Some(StackAction::CraftRecipeOptional {
                recipe_network_id: *recipe_network_id,
                filter_string_index: *filter_string_index,
            }),
            BedrockStackAction::CraftGrindstone {
                recipe_network_id,
                times_crafted,
                cost,
            } => Some(StackAction::CraftGrindstone {
                recipe_network_id: *recipe_network_id,
                times_crafted: *times_crafted,
                cost: *cost,
            }),
            BedrockStackAction::CraftLoom {
                pattern_id,
                times_crafted,
            } => Some(StackAction::CraftLoom {
                pattern_id: pattern_id.clone(),
                times_crafted: *times_crafted,
            }),
            BedrockStackAction::BeaconPayment {
                primary_effect,
                secondary_effect,
            } => Some(StackAction::BeaconPayment {
                primary_effect: *primary_effect,
                secondary_effect: *secondary_effect,
            }),
            BedrockStackAction::MineBlock { .. } => None,
        })
        .collect();
    StackRequest {
        request_id: req.request_id,
        actions,
        filter_strings: req.filter_strings.clone(),
    }
}

fn from_menu_response(resp: StackResponse) -> BedrockStackResponse {
    BedrockStackResponse {
        status: match resp.status {
            StackResponseStatus::Ok => BedrockStackResponseStatus::Ok,
            StackResponseStatus::Error => BedrockStackResponseStatus::Error,
        },
        request_id: resp.request_id,
        containers: resp
            .containers
            .into_iter()
            .map(|c| BedrockStackResponseContainer {
                container: from_menu_container(c.container),
                dynamic_container_id: c.dynamic_container_id,
                slots: c
                    .slots
                    .into_iter()
                    .map(|s| BedrockStackResponseSlot {
                        slot: s.slot,
                        hotbar_slot: s.hotbar_slot,
                        count: s.count,
                        stack_network_id: if s.stack_network_id != 0 {
                            beichen_bedrock::proto::inventory::alloc_stack_network_id()
                        } else {
                            0
                        },
                        custom_name: s.custom_name,
                        durability_correction: s.durability_correction,
                        item: s.item,
                    })
                    .collect(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::ItemStack;

    #[test]
    fn bedrock_eye_height_conversion_matches_java_poses() {
        let (x, y, z) = bedrock_eye_to_feet([10.0, 65.62, -4.0], pose::STANDING);
        assert!((x - 10.0).abs() < 1e-4);
        assert!((y - 64.0).abs() < 1e-4);
        assert!((z + 4.0).abs() < 1e-4);

        let (_, crouch_y, _) = bedrock_eye_to_feet([0.0, 65.27, 0.0], pose::CROUCHING);
        assert!((crouch_y - 64.0).abs() < 1e-4);

        let (_, swim_y, _) = bedrock_eye_to_feet([0.0, 64.4, 0.0], pose::SWIMMING);
        assert!((swim_y - 64.0).abs() < 1e-4);

        let eye = feet_to_bedrock_eye(10.0, 64.0, -4.0, pose::STANDING);
        assert!((eye[1] - 65.62).abs() < 1e-4);
    }

    #[test]
    fn shield_on_crouch_detects_offhand_then_mainhand() {
        let mut inv = beichen_menu::Inventory::default();
        assert_eq!(shield_hand_for_player(&inv), None);

        let shield = ItemStack {
            item: Item::from_name("minecraft:shield").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        inv.slots[36] = beichen_menu::to_slot(shield.clone());
        assert_eq!(shield_hand_for_player(&inv), Some(0));

        inv.slots[45] = beichen_menu::to_slot(shield);
        assert_eq!(shield_hand_for_player(&inv), Some(1));
    }

    #[test]
    fn attack_cooldown_cue_formats_progress_and_hides_when_ready() {
        assert_eq!(format_attack_cooldown_cue(12, 12), None);
        let mid = format_attack_cooldown_cue(6, 12).expect("charging bar");
        assert!(mid.contains("||||"));
        assert!(mid.contains("...."));
    }
}
