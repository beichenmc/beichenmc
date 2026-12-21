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
    BedrockAuthInputEvent, BedrockBlockActionKind, BedrockContainerId, BedrockEmoteEvent,
    BedrockHotbarDropEvent, BedrockLecternUpdateEvent, BedrockOutboundEvent,
    BedrockSignUpdateEvent, BedrockStackAction, BedrockStackRequest, BedrockStackResponse,
    BedrockStackResponseContainer, BedrockStackResponseSlot, BedrockStackResponseStatus,
    BedrockStackSlotInfo,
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

/// Bedrock `LevelEvent` IDs for server-authoritative Java-paced mining cracks.
const LEVEL_EVENT_START_BLOCK_CRACKING: i32 = 3600;
const LEVEL_EVENT_STOP_BLOCK_CRACKING: i32 = 3601;
const LEVEL_EVENT_UPDATE_BLOCK_CRACKING: i32 = 3602;

/// Active Bedrock mining-crack state (zero cost for Java players).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BedrockDigState {
    pos: BlockPos,
    face: i32,
    last_crack_rate: i32,
    last_selected_slot: usize,
}

/// Active Bedrock item-use state for deduplicating overlapping `ClickBlock`/`ClickAir`
/// sequences and guaranteeing clean slot/metadata sync on every exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BedrockUseState {
    pub hand: i32,
    pub slot: usize,
    pub item_id: u16,
    pub started_tick: u64,
}

/// Per-Bedrock-player sidecar state for rewind suppression, Java-paced dig tracking,
/// authoritative item-use lifecycle, shield cooldown gating, latency-resilient
/// `ItemStackRequest` grace ring, and Bundle `DynamicContainer(63)` binding.
#[derive(Debug, Default)]
struct BedrockPlayState {
    last_auth_tick: u64,
    suppress_correct_until_tick: u64,
    dig: Option<BedrockDigState>,
    use_state: Option<BedrockUseState>,
    shield_cooldown_until_tick: u64,
    stack_session: bedrock_stack::BedrockStackSessionState,
}

static BEDROCK_PLAY_STATES: std::sync::LazyLock<
    std::sync::Mutex<rustc_hash::FxHashMap<i32, BedrockPlayState>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(rustc_hash::FxHashMap::default()));

#[inline]
fn lock_bedrock_states(
) -> std::sync::MutexGuard<'static, rustc_hash::FxHashMap<i32, BedrockPlayState>> {
    BEDROCK_PLAY_STATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Pure deduplication predicate: returns `true` when `use_state` already tracks the
/// exact active `(hand, slot, item_id)` cycle and Java item use is still live.
#[inline]
fn is_duplicate_bedrock_use(
    use_state: Option<BedrockUseState>,
    java_using: bool,
    hand: i32,
    slot: usize,
    item_id: u16,
) -> bool {
    java_using && use_state.is_some_and(|u| u.hand == hand && u.slot == slot && u.item_id == item_id)
}

/// Pure shield cooldown check combining Java `item_cooldowns` and Bedrock's sidecar tick gate.
#[inline]
fn shield_on_cooldown_for_bedrock(
    item_cooldowns: &std::collections::HashMap<String, i32>,
    shield_cooldown_until_tick: u64,
    server_tick: u64,
    shield_group: &str,
) -> bool {
    item_cooldowns.get(shield_group).is_some_and(|&t| t > 0)
        || item_cooldowns.get("minecraft:shield").is_some_and(|&t| t > 0)
        || shield_cooldown_until_tick > server_tick
}

/// Resolve `(bedrock_window_id, bedrock_slot, java_flat_slot)` for a hand (`0` = main, `1` = off).
#[inline]
fn sync_slot_target_for_hand(hand: i32, selected_slot: usize) -> (u8, u32, usize) {
    if hand == 1 {
        (119, 0, 45)
    } else {
        let sl = selected_slot.min(8);
        (0, sl as u32, 36 + sl)
    }
}

/// Whether an emote packet should trigger an offhand swap (Touch = 2, Gamepad = 3).
#[inline]
fn should_emote_swap_offhand(meta: Option<&beichen_net::BedrockSessionMeta>) -> bool {
    meta.is_some_and(|m| matches!(m.input_mode, 2 | 3))
}

/// Extract a 0-indexed Java Enchanting Table button (`0..=2`) from either
/// `CraftRecipe` or `CraftRecipeOptional` carrying `recipe_network_id` in `1..=3`.
#[inline]
fn extract_enchant_button(actions: &[BedrockStackAction]) -> Option<i32> {
    actions.iter().find_map(|a| match a {
        BedrockStackAction::CraftRecipe {
            recipe_network_id, ..
        }
        | BedrockStackAction::CraftRecipeOptional {
            recipe_network_id, ..
        } if (1..=3).contains(recipe_network_id) => Some((*recipe_network_id - 1) as i32),
        _ => None,
    })
}

/// Return `true` when an `ItemStackRequest` against an Anvil takes the crafted output.
fn request_takes_anvil_result(req: &BedrockStackRequest) -> bool {
    req.actions.iter().any(|a| match a {
        BedrockStackAction::CraftRecipe { .. } | BedrockStackAction::CraftRecipeOptional { .. } => {
            true
        }
        BedrockStackAction::Take { src, .. }
        | BedrockStackAction::Place { src, .. }
        | BedrockStackAction::Swap { src, .. }
        | BedrockStackAction::Drop { src, .. } => matches!(
            src.container,
            BedrockContainerId::AnvilResult | BedrockContainerId::CreatedOutput
        ),
        _ => false,
    })
}

/// Map a Bedrock `WindowIDUI (124)` slot index to its `(BedrockContainer, slot, live_item)`
/// for synchronizing `emitted_slot_ids` into `BedrockStackSessionState`.
fn map_ui_window_slot_for_player(
    p: &player::Player,
    slot_u8: u8,
) -> Option<(BedrockContainer, u8, Option<&mc_protocol::item::ItemStack>)> {
    match slot_u8 {
        // 2x2 inventory crafting grid (UI slots 28..=31)
        28..=31 => {
            let rel = usize::from(slot_u8 - 28);
            Some((
                BedrockContainer::CraftingInput,
                slot_u8,
                p.craft_grid.get(rel).and_then(|s| s.0.as_ref()),
            ))
        }
        // 3x3 crafting table grid (UI slots 32..=40)
        32..=40 => p.open_menu.as_ref().and_then(|m| {
            matches!(m.kind, beichen_menu::MenuKind::Crafting { .. }).then(|| {
                let rel = usize::from(slot_u8 - 32);
                (
                    BedrockContainer::CraftingInput,
                    slot_u8,
                    m.locals.get(1 + rel).and_then(|s| s.0.as_ref()),
                )
            })
        }),
        1 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::AnvilInput,
                1,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        2 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::AnvilMaterial,
                2,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        3 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::StonecutterInput,
                3,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        4 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::TradeIngredient1,
                4,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        5 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::TradeIngredient2,
                5,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        9 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::LoomInput,
                9,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        10 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::LoomDye,
                10,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        11 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::LoomMaterial,
                11,
                m.locals.get(2).and_then(|s| s.0.as_ref()),
            )
        }),
        12 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::CartographyInput,
                12,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        13 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::CartographyAdditional,
                13,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        14 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::EnchantingInput,
                14,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        15 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::EnchantingMaterial,
                15,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        16 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::GrindstoneInput,
                16,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        17 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::GrindstoneAdditional,
                17,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        27 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::BeaconPayment,
                27,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        51 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::SmithingTableInput,
                51,
                m.locals.get(1).and_then(|s| s.0.as_ref()),
            )
        }),
        52 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::SmithingTableMaterial,
                52,
                m.locals.get(2).and_then(|s| s.0.as_ref()),
            )
        }),
        53 => p.open_menu.as_ref().map(|m| {
            (
                BedrockContainer::SmithingTableTemplate,
                53,
                m.locals.first().and_then(|s| s.0.as_ref()),
            )
        }),
        _ => None,
    }
}

/// Remove any Bedrock sidecar state on player disconnect.
pub fn clear_bedrock_play_state(eid: i32) {
    lock_bedrock_states().remove(&eid);
}

/// Unconditionally clear Bedrock's active `BedrockUseState`, ensure Java's item-use
/// state and `DATA_FLAG_USING_ITEM` are cleared, and emit `SyncSlot` for the active hand
/// so eating, bow draws, crossbows, and shields never stick on the Bedrock client.
pub fn cancel_or_clear_bedrock_use(server: &mut Server, eid: i32, send_cancel_action: bool) {
    let Some((is_bedrock, was_java_using, java_hand, selected_slot, disconnected)) =
        server.0.players.players.get(&eid).map(|p| {
            (
                p.conn.is_bedrock(),
                p.use_item_stack.is_some(),
                p.use_item_hand,
                p.inventory.selected as usize,
                p.disconnected,
            )
        })
    else {
        return;
    };
    if !is_bedrock {
        return;
    }

    let prev_use = lock_bedrock_states()
        .get_mut(&eid)
        .and_then(|st| st.use_state.take());

    if send_cancel_action || was_java_using {
        crate::gameplay::health::stop_using_item(&mut server.0, eid);
    }

    if let Some(p) = server.0.players.players.get_mut(&eid) {
        if (p.living_flags & 1) != 0 {
            p.set_living_entity_flag(1, false);
        }
        if p.use_item_stack.is_some() {
            p.use_item_stack = None;
            p.use_item_remaining = 0;
            p.use_item_duration = 0;
            p.meta_dirty = true;
        }
    }

    if !disconnected && (prev_use.is_some() || was_java_using || !send_cancel_action) {
        let (hand, slot_idx) = match prev_use {
            Some(u) => (u.hand, u.slot),
            None => (i32::from(java_hand), selected_slot),
        };
        let (window_id, slot, flat) = sync_slot_target_for_hand(hand, slot_idx);
        if let Some(p) = server.0.players.players.get(&eid) {
            p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
                window_id,
                slot,
                item: p.inventory.slots[flat].clone(),
            });
        }
    }
}

/// Cancel any active Bedrock item use when a container/menu opens.
pub fn on_bedrock_container_open(server: &mut Server, eid: i32) {
    cancel_or_clear_bedrock_use(server, eid, true);
}

/// Record an authoritative shield-disable cooldown (e.g. axe hit) and immediately
/// cancel Bedrock's shield use state + flush slot sync.
pub fn on_shield_disabled(server: &mut Server, eid: i32, ticks: i32) {
    if !server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.conn.is_bedrock())
    {
        return;
    }
    let until = server
        .0
        .core
        .tick_count
        .saturating_add(ticks.max(0) as u64);
    {
        let mut states = lock_bedrock_states();
        let st = states.entry(eid).or_default();
        st.shield_cooldown_until_tick = st.shield_cooldown_until_tick.max(until);
    }
    cancel_or_clear_bedrock_use(server, eid, false);
}

/// Clean up Bedrock active item use and transient sidecar state on player death.
pub fn on_player_death(server: &mut Server, eid: i32) {
    cancel_or_clear_bedrock_use(server, eid, true);
    clear_bedrock_play_state(eid);
}

/// Check whether a Bedrock player's shield is currently on cooldown (Java cooldown map OR
/// Bedrock sidecar deadline).
fn player_shield_on_cooldown(server: &Server, eid: i32, shield_hand: Option<i32>) -> bool {
    let Some(p) = server.0.players.players.get(&eid) else {
        return false;
    };
    let shield_stack = p
        .use_item_stack
        .as_ref()
        .filter(|s| s.item.name() == "minecraft:shield")
        .or_else(|| {
            let hand = shield_hand?;
            let flat = if hand == 1 {
                45
            } else {
                p.inventory.selected_flat()
            };
            p.inventory.slots[flat].0.as_ref()
        });
    let group = shield_stack
        .map(|s| beichen_state::entity_util::cooldown_group_for_stack(p, s))
        .unwrap_or_else(|| "minecraft:shield".to_string());
    let until = lock_bedrock_states()
        .get(&eid)
        .map_or(0, |st| st.shield_cooldown_until_tick);
    shield_on_cooldown_for_bedrock(&p.item_cooldowns, until, server.0.core.tick_count, &group)
}

/// Start a Bedrock item use on `hand` (`0` = mainhand, `1` = offhand) while deduplicating
/// overlapping `ClickBlock` / `ClickAir` / `UseItem` sequences within the same active cycle.
/// Returns `true` if the item started an active use or mutated/consumed the hand stack.
pub fn start_bedrock_use_item(server: &mut Server, eid: i32, hand: i32, sequence: i32) -> bool {
    let server_tick = server.0.core.tick_count;
    let Some((slot, flat, before_slot, item_id, java_using, was_gliding, is_firework)) =
        server.0.players.players.get(&eid).and_then(|p| {
            let slot = if hand == 1 {
                0
            } else {
                (p.inventory.selected as usize).min(8)
            };
            let flat = if hand == 1 { 45 } else { 36 + slot };
            let st = p.inventory.slots[flat].0.as_ref()?;
            Some((
                slot,
                flat,
                p.inventory.slots[flat].clone(),
                st.item.0,
                p.use_item_stack.is_some(),
                (p.shared_flag_bits & FLAG_FALL_FLYING) != 0,
                st.item.name() == "minecraft:firework_rocket",
            ))
        })
    else {
        return false;
    };

    {
        let existing = lock_bedrock_states().get(&eid).and_then(|s| s.use_state);
        if is_duplicate_bedrock_use(existing, java_using, hand, slot, item_id) {
            return false;
        }
    }

    server.with_acting(eid, |server| items::handle_use_item(server, eid, hand, sequence));

    let (now_using_hand, after_slot) = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| {
            (
                p.use_item_stack.is_some() && i32::from(p.use_item_hand) == hand,
                p.inventory.slots[flat].clone(),
            )
        })
        .unwrap_or((false, mc_protocol::item::Slot(None)));

    if now_using_hand {
        lock_bedrock_states().entry(eid).or_default().use_state = Some(BedrockUseState {
            hand,
            slot,
            item_id,
            started_tick: server_tick,
        });
        return true;
    }

    if after_slot != before_slot {
        return true;
    }

    // If a gliding Bedrock player attempted a firework rocket boost that the server
    // rejected/canceled (stack unchanged), arm the 6-tick firework-cancel anticheat grace.
    if is_firework && was_gliding {
        crate::anticheat_bridge::on_firework_cancel(server, eid);
    }
    false
}

/// Resync both the clicked block and its adjacent placement cell on Layer 0 + Layer 1.
fn send_restorative_click_pair(server: &Server, eid: i32, hit: BlockHitResult) {
    send_restorative_block_update(server, eid, hit.pos);
    let (dx, dy, dz) = match hit.direction {
        0 => (0, -1, 0),
        1 => (0, 1, 0),
        2 => (0, 0, -1),
        3 => (0, 0, 1),
        4 => (-1, 0, 0),
        5 => (1, 0, 0),
        _ => (0, 0, 0),
    };
    if (dx, dy, dz) != (0, 0, 0) {
        send_restorative_block_update(
            server,
            eid,
            BlockPos::new(hit.pos.x + dx, hit.pos.y + dy, hit.pos.z + dz),
        );
    }
}

/// Bedrock fallback after an unconsumed `ClickBlock` / `UseItemOn`:
/// 1) Try deduplicated mainhand `handle_use_item`.
/// 2) If mainhand neither placed nor started use/consumed, try offhand `UseItemOn(hand=1)`
///    followed by offhand `handle_use_item(hand=1)`, resyncing `BlockUpdate` + offhand `SyncSlot`.
/// 3) Otherwise restore ghost-block predictions if mainhand holds a block.
pub fn handle_use_item_on_fallback(server: &mut Server, eid: i32, hit: BlockHitResult, hand: i32) {
    let off_before = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| p.inventory.slots[45].clone())
        .unwrap_or_default();

    let primary_acted = start_bedrock_use_item(server, eid, hand, 0);
    let primary_active = primary_acted
        || server
            .0
            .players
            .players
            .get(&eid)
            .is_some_and(|p| p.use_item_stack.is_some());

    if !primary_active && hand == 0 && off_before.0.is_some() {
        let off_block_consumed = server.with_acting(eid, |server| {
            blocks::handle_use_item_on_consumed(server, eid, hit, 0, 1)
        });
        if server
            .0
            .players
            .players
            .get(&eid)
            .is_some_and(|p| p.open_menu.is_some())
        {
            on_bedrock_container_open(server, eid);
            return;
        }
        let off_item_acted = if !off_block_consumed {
            start_bedrock_use_item(server, eid, 1, 0)
        } else {
            false
        };
        let (off_after, off_using) = server
            .0
            .players
            .players
            .get(&eid)
            .map(|p| {
                (
                    p.inventory.slots[45].clone(),
                    p.use_item_stack.is_some() && p.use_item_hand == 1,
                )
            })
            .unwrap_or_default();
        if off_block_consumed || off_item_acted || off_using || off_after != off_before {
            send_restorative_click_pair(server, eid, hit);
            if let Some(p) = server.0.players.players.get(&eid) {
                p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
                    window_id: 119,
                    slot: 0,
                    item: off_after,
                });
            }
            return;
        }
    }

    // If neither block placement nor item use took effect (e.g. spawn protection,
    // entity intersection, or out-of-reach placement), restore both the clicked block
    // and adjacent target cell on Layer 0 + Layer 1 so Bedrock never keeps a ghost block.
    let still_idle_with_block = server.0.players.players.get(&eid).is_some_and(|p| {
        p.use_item_stack.is_none()
            && p.inventory.slots[p.inventory.selected_flat()]
                .0
                .as_ref()
                .is_some_and(|st| mc_data::block::Block::from_name(st.item.name()).is_some())
    });
    if still_idle_with_block {
        send_restorative_click_pair(server, eid, hit);
    }
}

/// Invalidate open-container Bundle dynamic bindings when a Bedrock player closes a container.
pub fn on_bedrock_container_close(eid: i32) {
    if let Some(st) = lock_bedrock_states().get_mut(&eid) {
        st.stack_session.on_container_close();
    }
}

/// Items that Java forbids from breaking blocks in Creative mode (`canDestroyBlock = false`).
#[inline]
fn is_creative_non_breaking_weapon(item_name: &str) -> bool {
    item_name.ends_with("_sword")
        || item_name.ends_with("_spear")
        || matches!(item_name, "minecraft:trident" | "minecraft:mace")
}

/// Convert Java `destroy_progress` (`0.0..=1.0` per tick) into Bedrock `LevelEvent`
/// cracking speed (`floor(rate * 65535)` clamped to `1..=65535`).
#[inline]
fn java_rate_to_bedrock_crack_data(rate: f32) -> i32 {
    if !rate.is_finite() || rate <= 0.0 {
        return 1;
    }
    ((rate * 65535.0).floor() as i32).clamp(1, 65535)
}

#[inline]
fn send_stop_cracking(server: &Server, eid: i32, pos: BlockPos) {
    if let Some(p) = server.0.players.players.get(&eid) {
        p.conn.send_bedrock(BedrockOutboundEvent::LevelEvent {
            event_id: LEVEL_EVENT_STOP_BLOCK_CRACKING,
            pos: [pos.x as f32, pos.y as f32, pos.z as f32],
            data: 0,
        });
    }
}

/// Start (or transition into) a Bedrock survival/creative block dig at `pos`.
///
/// Always clears and aborts any previously tracked block at a different position first so
/// sweeping the crosshair across blocks or holding left-click while digging straight down
/// never leaves stuck dual crack overlays or desynchronizes Java's `p.destroying`.
fn start_bedrock_dig_at(
    server: &mut Server,
    eid: i32,
    pos: BlockPos,
    face: i32,
    selected_slot: usize,
    is_creative: bool,
    held_non_breaking_weapon: bool,
) {
    if is_creative && held_non_breaking_weapon {
        if let Some(old) = lock_bedrock_states()
            .get_mut(&eid)
            .and_then(|s| s.dig.take())
        {
            send_stop_cracking(server, eid, old.pos);
            server.with_acting(eid, |server| {
                blocks::handle_player_action(
                    server,
                    eid,
                    blocks::action::ABORT_DESTROY_BLOCK,
                    old.pos,
                    old.face,
                    0,
                );
            });
        }
        send_restorative_block_update(server, eid, pos);
        return;
    }

    if let Some(old) = lock_bedrock_states()
        .get_mut(&eid)
        .and_then(|s| s.dig.take())
        && old.pos != pos
    {
        send_stop_cracking(server, eid, old.pos);
        server.with_acting(eid, |server| {
            blocks::handle_player_action(
                server,
                eid,
                blocks::action::ABORT_DESTROY_BLOCK,
                old.pos,
                old.face,
                0,
            );
        });
    }

    server.with_acting(eid, |server| {
        blocks::handle_player_action(
            server,
            eid,
            blocks::action::START_DESTROY_BLOCK,
            pos,
            face,
            0,
        );
    });

    if let Some(p) = server.0.players.players.get(&eid) {
        let state = server.0.worlds.levels[p.level.0 as usize]
            .world
            .block_state(pos);
        if !state.is_air() && p.destroying == Some(pos) {
            let rate = blocks::destroy_progress(&server.0, eid, pos, state);
            let crack = java_rate_to_bedrock_crack_data(rate);
            lock_bedrock_states().entry(eid).or_default().dig = Some(BedrockDigState {
                pos,
                face,
                last_crack_rate: crack,
                last_selected_slot: selected_slot,
            });
            p.conn.send_bedrock(BedrockOutboundEvent::LevelEvent {
                event_id: LEVEL_EVENT_START_BLOCK_CRACKING,
                pos: [pos.x as f32, pos.y as f32, pos.z as f32],
                data: crack,
            });
        }
    }
}

#[inline]
fn send_restorative_block_update(server: &Server, eid: i32, pos: BlockPos) {
    if let Some(p) = server.0.players.players.get(&eid) {
        let now_state = server.0.worlds.levels[p.level.0 as usize]
            .world
            .block_state(pos);
        // `bridge/mod.rs` translates `BlockUpdate` into BOTH Layer 0 and Layer 1 (water/air),
        // preventing invisible ghost blocks AND phantom Layer-1 water.
        p.conn.send(
            mc_protocol::packets::play_clientbound_world::BlockUpdate::ID,
            &mc_protocol::packets::play_clientbound_world::BlockUpdate {
                pos,
                state: now_state,
            },
        );
    }
}

/// Compute the Java feet-level position from Bedrock's eye-level `PlayerAuthInput.pos`
/// and active `pose`.
/// Constant vertical offset from Java feet coordinates to Bedrock's actor position
/// (`PlayerAuthInput.Position.Y`, `MovePlayer.Position.Y`, `CorrectPlayerMovePrediction.Position.Y`).
///
/// Bedrock always transmits `feet_y + 1.62` regardless of sneak/swim/glide pose (unlike
/// Java's pose-dependent eye height). Subtracting pose eye heights (`1.27` crouch, `0.40`
/// swim) creates false `+0.35` / `+1.22` vertical jumps and rubber-banding.
pub const BEDROCK_PLAYER_Y_OFFSET: f64 = 1.62;

/// Convert Bedrock's `PlayerAuthInput` position (`feet_y + 1.62` in `f32`) to Java feet-level
/// `f64` coordinates, snapping `f32` quantization error (`~5e-6` when `y + 1.62` rounds down,
/// e.g. `64.62f32 - 1.62 = 62.999995`) back onto exact `1/16`-block surfaces so walking on
/// flat floors, slabs, stairs, or soul sand never dips inside the supporting block AABB.
#[inline]
pub fn bedrock_eye_to_feet(eye_pos: [f32; 3], _active_pose: i32) -> (f64, f64, f64) {
    let raw_y = eye_pos[1] as f64 - BEDROCK_PLAYER_Y_OFFSET;
    let snapped_16 = (raw_y * 16.0).round() / 16.0;
    let feet_y = if (raw_y - snapped_16).abs() < 2.0e-4 {
        snapped_16
    } else {
        raw_y
    };
    (eye_pos[0] as f64, feet_y, eye_pos[2] as f64)
}

/// Compute Bedrock's actor position (`feet_y + 1.62`) from Java feet-level coordinates.
#[inline]
pub fn feet_to_bedrock_eye(feet_x: f64, feet_y: f64, feet_z: f64, _active_pose: i32) -> [f32; 3] {
    [
        feet_x as f32,
        (feet_y + BEDROCK_PLAYER_Y_OFFSET) as f32,
        feet_z as f32,
    ]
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
    // Reconcile server-cleared item use (e.g. finished eating, shield disabled by axe,
    // item broken, or menu opened) so Bedrock never retains a stale eating/bow/shield animation.
    let stale_use_state = {
        let tracked = lock_bedrock_states().get(&eid).is_some_and(|s| s.use_state.is_some());
        if tracked {
            server.0.players.players.get(&eid).and_then(|p| {
                if p.open_menu.is_some() {
                    Some(true)
                } else if p.use_item_stack.is_none() {
                    Some(false)
                } else {
                    None
                }
            })
        } else {
            None
        }
    };
    if let Some(send_cancel) = stale_use_state {
        cancel_or_clear_bedrock_use(server, eid, send_cancel);
    }

    let (
        loaded,
        shift_changed,
        now_sneaking,
        active_pose,
        glide_stopped,
        using_shield,
        shield_hand,
        wants_shield_start,
        wants_shield_stop,
    ) = {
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
        let mut glide_stopped = false;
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
            let next_swim = if p.gamemode == crate::player::GAMEMODE_SPECTATOR {
                false
            } else if input.flags.start_swimming {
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
                    glide_stopped = true;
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
        let wants_shield_start = loaded
            && now_sneaking
            && p.use_item_stack.is_none()
            && p.open_menu.is_none()
            && shield_hand.is_some();
        let wants_shield_stop = loaded && !now_sneaking && using_shield;

        (
            loaded,
            shift_changed,
            now_sneaking,
            p.pose,
            glide_stopped,
            using_shield,
            shield_hand,
            wants_shield_start.then_some(shield_hand).flatten(),
            wants_shield_stop,
        )
    };

    if glide_stopped {
        crate::anticheat_bridge::on_firework_cancel(server, eid);
    }

    if shift_changed && server.listens(crate::gameplay::EventKind::Sneak) {
        let mut g = server.0.services.game.take();
        if let Some(g) = g.as_mut() {
            g.on_sneak(server, eid, now_sneaking);
        }
        server.0.services.game = g;
    }

    // Native Bedrock shield-on-crouch activation & release with strict cooldown enforcement.
    let shield_on_cd = player_shield_on_cooldown(server, eid, shield_hand);
    if using_shield && shield_on_cd {
        server.with_acting(eid, |server| items::handle_release_use_item(server, eid));
        cancel_or_clear_bedrock_use(server, eid, true);
    } else if let Some(hand) = wants_shield_start
        && !shield_on_cd
    {
        let _ = start_bedrock_use_item(server, eid, hand, 0);
    } else if wants_shield_stop {
        server.with_acting(eid, |server| items::handle_release_use_item(server, eid));
        cancel_or_clear_bedrock_use(server, eid, false);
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
    // (`CorrectPlayerMovePrediction`) in Bedrock eye-level coordinates with real velocity
    // (`p.delta`, never hardcoded zero) and an in-flight suppression window (`T + max(4, rtt + 2)`)
    // so sprinting/falling clients never enter a correction feedback loop.
    if let Some(p) = server.0.players.players.get(&eid) {
        let dx = p.pos.x - feet_x;
        let dy = p.pos.y - feet_y;
        let dz = p.pos.z - feet_z;
        let dist_sq = dx * dx + dy * dy + dz * dz;
        let mut states = lock_bedrock_states();
        let st = states.entry(eid).or_default();
        st.last_auth_tick = input.tick;
        let suppressed = input.tick <= st.suppress_correct_until_tick && dist_sq < 4.0;
        if p.awaiting_pos.is_none() && dist_sq > 0.04 && !suppressed {
            tracing::debug!(
                eid,
                tick = input.tick,
                dist_sq,
                client_pos = ?(feet_x, feet_y, feet_z),
                server_pos = ?(p.pos.x, p.pos.y, p.pos.z),
                pose = p.pose,
                "sending Bedrock CorrectMovement setback"
            );
            let server_vel = [p.delta.x as f32, p.delta.y as f32, p.delta.z as f32];
            let vel_mag_sq = server_vel[0] * server_vel[0]
                + server_vel[1] * server_vel[1]
                + server_vel[2] * server_vel[2];
            let corr_delta = if vel_mag_sq > 1e-6 {
                server_vel
            } else {
                input.delta
            };
            let rtt_ticks = (p.keepalive.latency.max(0) as u64).div_ceil(50);
            st.suppress_correct_until_tick = input.tick.saturating_add(4u64.max(rtt_ticks + 2));
            p.conn.send_bedrock(BedrockOutboundEvent::CorrectMovement {
                pos: feet_to_bedrock_eye(p.pos.x, p.pos.y, p.pos.z, p.pose),
                delta: corr_delta,
                on_ground: p.on_ground,
                tick: input.tick,
            });
        }
    }

    // Block break / crack / continue / abort / stop actions bundled in PlayerAuthInput.
    // Drives Java-paced Bedrock `LevelEvent(3600/3601/3602)` mining cracks (defending against
    // Bedrock's divergent Haste/Mining-Fatigue/waterlogged formulas), rejects Creative sword/
    // trident/mace breaks, deduplicates `ContinueBreak`, clears on `StopBreak`, and restores
    // Layer 0 + Layer 1 on every rejected break prediction.
    let predicted_breaks: Vec<BlockPos> = input
        .block_actions
        .iter()
        .filter(|ba| ba.kind == BedrockBlockActionKind::PredictDestroyBlock)
        .map(|ba| BlockPos::new(ba.pos[0], ba.pos[1], ba.pos[2]))
        .collect();
    let (is_creative, held_non_breaking_weapon, selected_slot) = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| {
            let sel = p.inventory.selected as usize;
            let held = p.inventory.slots[p.inventory.selected_flat()]
                .0
                .as_ref()
                .map(|s| s.item.name())
                .unwrap_or("");
            (
                p.gamemode == player::GAMEMODE_CREATIVE,
                is_creative_non_breaking_weapon(held),
                sel,
            )
        })
        .unwrap_or((false, false, 0));

    // If the player switched hotbar slot mid-dig without an explicit StopBreak, update crack rate.
    {
        let active_dig = lock_bedrock_states().get(&eid).and_then(|s| s.dig);
        if let Some(dig) = active_dig
            && dig.last_selected_slot != selected_slot
            && input.block_actions.is_empty()
        {
            if let Some(p) = server.0.players.players.get(&eid) {
                let state = server.0.worlds.levels[p.level.0 as usize]
                    .world
                    .block_state(dig.pos);
                if state.is_air() {
                    send_stop_cracking(server, eid, dig.pos);
                    if let Some(st) = lock_bedrock_states().get_mut(&eid) {
                        st.dig = None;
                    }
                } else {
                    let rate = blocks::destroy_progress(&server.0, eid, dig.pos, state);
                    let crack = java_rate_to_bedrock_crack_data(rate);
                    if let Some(st) = lock_bedrock_states().get_mut(&eid)
                        && let Some(d) = st.dig.as_mut()
                    {
                        d.last_selected_slot = selected_slot;
                        if d.last_crack_rate != crack {
                            d.last_crack_rate = crack;
                            p.conn.send_bedrock(BedrockOutboundEvent::LevelEvent {
                                event_id: LEVEL_EVENT_UPDATE_BLOCK_CRACKING,
                                pos: [dig.pos.x as f32, dig.pos.y as f32, dig.pos.z as f32],
                                data: crack,
                            });
                        }
                    }
                }
            }
        }
    }

    for ba in &input.block_actions {
        let pos = BlockPos::new(ba.pos[0], ba.pos[1], ba.pos[2]);
        match ba.kind {
            BedrockBlockActionKind::StartBreak => {
                start_bedrock_dig_at(
                    server,
                    eid,
                    pos,
                    ba.face,
                    selected_slot,
                    is_creative,
                    held_non_breaking_weapon,
                );
            }
            BedrockBlockActionKind::ContinueBreak | BedrockBlockActionKind::CrackBreak => {
                // When the player holds left-click after breaking the previous block (e.g.
                // digging straight down) or sweeps their crosshair onto a new block, Bedrock
                // sends `ContinueBreak` / `CrackBreak` directly for the new target without a
                // fresh `StartBreak`. Transition cleanly so the old block stops cracking and
                // Java starts destroying the new block.
                let (same_active_target, is_delayed_same) = {
                    let tracked_same = lock_bedrock_states()
                        .get(&eid)
                        .and_then(|st| st.dig)
                        .is_some_and(|d| d.pos == pos);
                    let (java_same, delayed_same) = server
                        .0
                        .players
                        .players
                        .get(&eid)
                        .map(|p| {
                            (
                                p.destroying == Some(pos),
                                p.delayed_destroy.is_some_and(|(dp, _)| dp == pos),
                            )
                        })
                        .unwrap_or((false, false));
                    (tracked_same && java_same, delayed_same)
                };
                if is_delayed_same {
                    continue;
                }
                if !same_active_target {
                    if predicted_breaks.contains(&pos) {
                        continue;
                    }
                    start_bedrock_dig_at(
                        server,
                        eid,
                        pos,
                        ba.face,
                        selected_slot,
                        is_creative,
                        held_non_breaking_weapon,
                    );
                } else if let Some(p) = server.0.players.players.get(&eid) {
                    let state = server.0.worlds.levels[p.level.0 as usize]
                        .world
                        .block_state(pos);
                    if !state.is_air() {
                        let rate = blocks::destroy_progress(&server.0, eid, pos, state);
                        let crack = java_rate_to_bedrock_crack_data(rate);
                        let mut states = lock_bedrock_states();
                        let st = states.entry(eid).or_default();
                        if let Some(d) = st.dig.as_mut() {
                            d.face = ba.face;
                            d.last_selected_slot = selected_slot;
                            if d.last_crack_rate != crack {
                                d.last_crack_rate = crack;
                                p.conn.send_bedrock(BedrockOutboundEvent::LevelEvent {
                                    event_id: LEVEL_EVENT_UPDATE_BLOCK_CRACKING,
                                    pos: [pos.x as f32, pos.y as f32, pos.z as f32],
                                    data: crack,
                                });
                            }
                        }
                    } else {
                        send_stop_cracking(server, eid, pos);
                        if let Some(st) = lock_bedrock_states().get_mut(&eid) {
                            st.dig = None;
                        }
                    }
                }
            }
            BedrockBlockActionKind::AbortBreak => {
                if predicted_breaks.contains(&pos) {
                    continue;
                }
                if let Some(old) = lock_bedrock_states()
                    .get_mut(&eid)
                    .and_then(|s| s.dig.take())
                {
                    send_stop_cracking(server, eid, old.pos);
                    if old.pos != pos {
                        send_stop_cracking(server, eid, pos);
                    }
                } else {
                    send_stop_cracking(server, eid, pos);
                }
                server.with_acting(eid, |server| {
                    blocks::handle_player_action(
                        server,
                        eid,
                        blocks::action::ABORT_DESTROY_BLOCK,
                        pos,
                        ba.face,
                        0,
                    );
                });
            }
            BedrockBlockActionKind::StopBreak => {
                // Bedrock sends `StopBreak(0,0,0)` on release; clear any active cracking overlay
                // and abort stale server dig state so break progress never leaks.
                if let Some(old) = lock_bedrock_states()
                    .get_mut(&eid)
                    .and_then(|s| s.dig.take())
                {
                    send_stop_cracking(server, eid, old.pos);
                    if !predicted_breaks.contains(&old.pos) {
                        server.with_acting(eid, |server| {
                            blocks::handle_player_action(
                                server,
                                eid,
                                blocks::action::ABORT_DESTROY_BLOCK,
                                old.pos,
                                old.face,
                                0,
                            );
                        });
                    }
                }
            }
            BedrockBlockActionKind::PredictDestroyBlock => {
                if is_creative && held_non_breaking_weapon {
                    if let Some(old) = lock_bedrock_states()
                        .get_mut(&eid)
                        .and_then(|s| s.dig.take())
                    {
                        send_stop_cracking(server, eid, old.pos);
                    }
                    send_restorative_block_update(server, eid, pos);
                    continue;
                }
                if let Some(old) = lock_bedrock_states()
                    .get_mut(&eid)
                    .and_then(|s| s.dig.take())
                {
                    send_stop_cracking(server, eid, old.pos);
                    if old.pos != pos {
                        send_stop_cracking(server, eid, pos);
                    }
                } else {
                    send_stop_cracking(server, eid, pos);
                }
                // For instant-break blocks (leaves with shears, grass, leaf_litter, creative, etc.)
                // where Bedrock may send `PredictDestroyBlock` directly without a prior `StartBreak`,
                // invoke `START_DESTROY_BLOCK` so vanilla's instant-break path accepts it cleanly.
                let needs_instant_start = server.0.players.players.get(&eid).is_some_and(|p| {
                    if p.destroying == Some(pos)
                        || p.delayed_destroy.is_some_and(|(dp, _)| dp == pos)
                    {
                        return false;
                    }
                    let state = server.0.worlds.levels[p.level.0 as usize]
                        .world
                        .block_state(pos);
                    !state.is_air()
                        && (is_creative
                            || blocks::destroy_progress(&server.0, eid, pos, state) >= 1.0)
                });
                if needs_instant_start {
                    server.with_acting(eid, |server| {
                        blocks::handle_player_action(
                            server,
                            eid,
                            blocks::action::START_DESTROY_BLOCK,
                            pos,
                            ba.face,
                            0,
                        );
                    });
                } else {
                    server.with_acting(eid, |server| {
                        blocks::handle_player_action(
                            server,
                            eid,
                            blocks::action::STOP_DESTROY_BLOCK,
                            pos,
                            ba.face,
                            0,
                        );
                    });
                }
                // If Bedrock predicted a break that the server didn't accept or arm for delayed
                // destroy (e.g. out of reach, Haste/Fatigue mismatch, or missed StartBreak),
                // resync BOTH Layer 0 and Layer 1 immediately so the client never sees an
                // invisible solid ghost block or phantom water.
                let (lvl, still_pending) = server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .map(|p| {
                        (
                            p.level,
                            p.destroying == Some(pos)
                                || p.delayed_destroy.is_some_and(|(dp, _)| dp == pos),
                        )
                    })
                    .unwrap_or((beichen_state::level::LevelId::OVERWORLD, true));
                let now_state = server.0.worlds.levels[lvl.0 as usize].world.block_state(pos);
                if !now_state.is_air() && !still_pending {
                    tracing::debug!(
                        eid,
                        ?pos,
                        block = now_state.block().name(),
                        "Bedrock PredictDestroyBlock rejected/desynced; resyncing Layer 0+1"
                    );
                    send_restorative_block_update(server, eid, pos);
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
            cancel_or_clear_bedrock_use(server, eid, true);
            inventory::handle_set_carried_item(&mut server.0, eid, use_act.hotbar_slot as i16);
        }
        if use_act.action_type == 1 {
            let main_acted = start_bedrock_use_item(server, eid, 0, 0);
            let main_active = main_acted
                || server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .is_some_and(|p| p.use_item_stack.is_some());
            if !main_active
                && server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .is_some_and(|p| p.inventory.slots[45].0.is_some())
            {
                if start_bedrock_use_item(server, eid, 1, 0)
                    && let Some(p) = server.0.players.players.get(&eid)
                {
                    p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
                        window_id: 119,
                        slot: 0,
                        item: p.inventory.slots[45].clone(),
                    });
                }
            }
        } else if use_act.action_type == 0 {
            let duplicate_main_use = server
                .0
                .players
                .players
                .get(&eid)
                .and_then(|p| {
                    let slot = (p.inventory.selected as usize).min(8);
                    let item_id = p.inventory.slots[36 + slot].0.as_ref()?.item.0;
                    Some((slot, item_id, p.use_item_stack.is_some()))
                })
                .is_some_and(|(slot, item_id, java_using)| {
                    let existing = lock_bedrock_states().get(&eid).and_then(|s| s.use_state);
                    is_duplicate_bedrock_use(existing, java_using, 0, slot, item_id)
                });
            if !duplicate_main_use {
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
                if server
                    .0
                    .players
                    .players
                    .get(&eid)
                    .is_some_and(|p| p.open_menu.is_some())
                {
                    on_bedrock_container_open(server, eid);
                } else if !consumed {
                    handle_use_item_on_fallback(server, eid, hit, 0);
                }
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

    // Bedrock eating/drinking animation cue: emit `ActorEvent::FEED(57)` with packed
    // `(item_net_id << 16) | meta` on vanilla consume cadence so Bedrock renders eating crumbs,
    // mouth movement, and chewing audio for both the eater and nearby Bedrock viewers.
    if let Some(eat_stack) = server.0.players.players.get(&eid).and_then(|p| {
        let stack = p.use_item_stack.as_ref()?;
        if p.use_item_remaining <= 0 {
            return None;
        }
        let item_def = beichen_state::entity_util::consumables_parse(stack);
        let consumable = item_def.consumable?;
        mc_rules::consumables::should_emit_particles_and_sounds(&consumable, p.use_item_remaining)
            .then(|| stack.clone())
    }) {
        let slot = mc_protocol::item::Slot(Some(eat_stack));
        if let Some(p) = server.0.players.players.get(&eid) {
            p.conn.send_bedrock(BedrockOutboundEvent::EatingItem {
                runtime_id: eid as u64,
                item: slot.clone(),
            });
        }
        if let Some(tr) = server.0.players.tracker.tracked.get(&eid) {
            for &viewer_id in &tr.seen_by {
                if viewer_id != eid
                    && let Some(viewer) = server.0.players.players.get(&viewer_id)
                    && viewer.conn.is_bedrock()
                {
                    viewer.conn.send_bedrock(BedrockOutboundEvent::EatingItem {
                        runtime_id: eid as u64,
                        item: slot.clone(),
                    });
                }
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
    let Some((level, conn_id)) = server
        .0
        .players
        .players
        .get(&eid)
        .map(|p| (p.level, p.conn_id))
    else {
        return;
    };

    let server_tick = server.0.core.tick_count;
    // Drain exact `(window_id, slot, stack_network_id)` updates emitted by `bridge/mod.rs`
    // (`InventoryContent` / `InventorySlot`) into the session's latency grace ring so
    // server-pushed rotations (e.g. `/give`, container open, pickup) stay 100% synchronized.
    let emitted = beichen_net::bedrock::drain_emitted_slot_ids(conn_id);
    if !emitted.is_empty()
        && let Some(p) = server.0.players.players.get(&eid)
    {
        let mut states = lock_bedrock_states();
        let st = states.entry(eid).or_default();
        for (wid, sl, net_id) in emitted {
            let Ok(slot_u8) = u8::try_from(sl) else {
                continue;
            };
            let mapped: Option<(BedrockContainer, u8, Option<&mc_protocol::item::ItemStack>)> =
                match wid {
                    0 => {
                        let flat = if slot_u8 < 9 {
                            36 + usize::from(slot_u8)
                        } else if slot_u8 < 36 {
                            usize::from(slot_u8)
                        } else {
                            continue;
                        };
                        Some((
                            BedrockContainer::HotbarAndInventory,
                            slot_u8,
                            p.inventory.slots[flat].0.as_ref(),
                        ))
                    }
                    119 if slot_u8 == 0 => Some((
                        BedrockContainer::Offhand,
                        0,
                        p.inventory.slots[45].0.as_ref(),
                    )),
                    120 if slot_u8 < 4 => {
                        let flat = 5 + usize::from(slot_u8);
                        Some((
                            BedrockContainer::Armor,
                            slot_u8,
                            p.inventory.slots[flat].0.as_ref(),
                        ))
                    }
                    124 if slot_u8 == 0 => {
                        let carried = p
                            .open_menu
                            .as_ref()
                            .map(|m| m.carried.0.as_ref())
                            .unwrap_or_else(|| p.inventory.carried.0.as_ref());
                        Some((BedrockContainer::Cursor, 0, carried))
                    }
                    124 => map_ui_window_slot_for_player(p, slot_u8),
                    open_wid if open_wid > 0 => p.open_menu.as_ref().and_then(|m| {
                        (m.id as u32 == open_wid).then(|| {
                            let st_opt = m
                                .locals
                                .get(usize::from(slot_u8))
                                .and_then(|s| s.0.as_ref());
                            (BedrockContainer::Container, slot_u8, st_opt)
                        })
                    }),
                    _ => None,
                };
            if let Some((bc, slot_k, item_opt)) = mapped {
                let key = (bc, slot_k);
                let prev_id = st.stack_session.current_slot_network_id(key).unwrap_or(0);
                if let Some(item) = item_opt
                    && prev_id != 0
                    && prev_id != net_id
                {
                    st.stack_session
                        .record_slot_id_rotation(key, prev_id, net_id, item, server_tick);
                } else {
                    st.stack_session.set_slot_network_id(key, net_id);
                }
            }
        }
    }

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
    let mut anvil_take_pos: Option<BlockPos> = None;

    if server
        .0
        .players
        .players
        .get(&eid)
        .is_some_and(|p| p.open_menu.is_some())
        && lock_bedrock_states()
            .get(&eid)
            .is_some_and(|st| st.use_state.is_some())
    {
        cancel_or_clear_bedrock_use(server, eid, true);
    }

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

    let mut error_touched_slots: Vec<(BedrockContainer, u8)> = Vec::new();
    let server_tick = server.0.core.tick_count;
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

        // 2. Enchanting table option selection: Bedrock sends either `CraftRecipe` or
        // `CraftRecipeOptional` carrying `recipe_network_id` in `1..=3`.
        let enchant_click = server
            .0
            .players
            .players
            .get(&eid)
            .and_then(|p| p.open_menu.as_ref())
            .and_then(|m| {
                matches!(m.kind, beichen_menu::MenuKind::Enchant { .. })
                    .then(|| extract_enchant_button(&req.actions).map(|btn| (m.id, btn)))
                    .flatten()
            });
        if let Some((cid, button)) = enchant_click {
            let before_snapshot = server
                .0
                .players
                .players
                .get(&eid)
                .and_then(|p| p.open_menu.as_ref())
                .map(|m| (m.locals.first().cloned(), m.data.clone()));
            inventory::handle_container_button(&mut server.0, eid, cid, button);
            let after_snapshot = server
                .0
                .players
                .players
                .get(&eid)
                .and_then(|p| p.open_menu.as_ref())
                .map(|m| (m.locals.first().cloned(), m.data.clone()));
            let accepted = before_snapshot.is_some() && after_snapshot != before_snapshot;
            if !accepted {
                error_touched_slots.push((BedrockContainer::EnchantingInput, 14));
                error_touched_slots.push((BedrockContainer::EnchantingMaterial, 15));
                responses.push(BedrockStackResponse {
                    status: BedrockStackResponseStatus::Error,
                    request_id: req.request_id,
                    containers: Vec::new(),
                });
                continue;
            }
            // If the client bundled a `Take`/`Place` from `CreatedOutput` to a non-input
            // destination (e.g. Cursor or Hotbar), move the newly enchanted stack there cleanly.
            let moved_dst: Option<(BedrockStackSlotInfo, mc_protocol::item::ItemStack)> = req
                .actions
                .iter()
                .find_map(|a| match a {
                    BedrockStackAction::Take { src, dst, .. }
                    | BedrockStackAction::Place { src, dst, .. }
                        if src.container == BedrockContainerId::CreatedOutput
                            && dst.container != BedrockContainerId::EnchantingInput =>
                    {
                        Some(*dst)
                    }
                    _ => None,
                })
                .and_then(|dst| {
                    let p = server.0.players.players.get_mut(&eid)?;
                    let menu = p.open_menu.as_mut()?;
                    let enchanted = menu.locals.first()?.0.clone()?;
                    let placed = match dst.container {
                        BedrockContainerId::Cursor if dst.slot == 0 && p.inventory.carried.0.is_none() => {
                            menu.carried = mc_protocol::item::Slot(Some(enchanted.clone()));
                            p.inventory.carried = mc_protocol::item::Slot(Some(enchanted.clone()));
                            true
                        }
                        BedrockContainerId::Hotbar
                        | BedrockContainerId::Inventory
                        | BedrockContainerId::HotbarAndInventory => {
                            let s = usize::from(dst.slot);
                            let flat = if s < 9 {
                                Some(36 + s)
                            } else if s < 36 {
                                Some(s)
                            } else {
                                None
                            };
                            if let Some(flat) = flat
                                && p.inventory.slots[flat].0.is_none()
                            {
                                p.inventory.slots[flat] =
                                    mc_protocol::item::Slot(Some(enchanted.clone()));
                                p.inventory.dirty.insert(flat);
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if placed {
                        menu.locals[0] = mc_protocol::item::Slot(None);
                        Some((dst, enchanted))
                    } else {
                        None
                    }
                });

            let mut ench_containers = Vec::new();
            if let Some(p) = server.0.players.players.get(&eid)
                && let Some(menu) = p.open_menu.as_ref()
                && menu.locals.len() >= 2
            {
                let mut states = lock_bedrock_states();
                let st_sess = states.entry(eid).or_default();
                for (cid_br, bc, slot_br, local_idx) in [
                    (
                        BedrockContainerId::EnchantingInput,
                        BedrockContainer::EnchantingInput,
                        14u8,
                        0usize,
                    ),
                    (
                        BedrockContainerId::EnchantingMaterial,
                        BedrockContainer::EnchantingMaterial,
                        15u8,
                        1usize,
                    ),
                ] {
                    let (count, net_id, item_opt) = match &menu.locals[local_idx].0 {
                        Some(st) if !st.is_empty() => (
                            st.count.clamp(0, u8::MAX as i32) as u8,
                            beichen_bedrock::proto::inventory::alloc_stack_network_id(),
                            Some(st.clone()),
                        ),
                        _ => (0, 0, None),
                    };
                    st_sess.stack_session.set_slot_network_id((bc, slot_br), net_id);
                    st_sess
                        .stack_session
                        .record_request_slot(req.request_id, (bc, slot_br), net_id);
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
                if let Some((dst, item)) = moved_dst {
                    let net_id = beichen_bedrock::proto::inventory::alloc_stack_network_id();
                    if let Some(bc) = BedrockContainer::from_u8(dst.container as u8) {
                        st_sess
                            .stack_session
                            .set_slot_network_id((bc, dst.slot), net_id);
                        st_sess.stack_session.record_request_slot(
                            req.request_id,
                            (bc, dst.slot),
                            net_id,
                        );
                    }
                    ench_containers.push(BedrockStackResponseContainer {
                        container: dst.container,
                        dynamic_container_id: dst.dynamic_container_id,
                        slots: vec![BedrockStackResponseSlot {
                            slot: dst.slot,
                            hotbar_slot: dst.slot,
                            count: item.count.clamp(0, u8::MAX as i32) as u8,
                            stack_network_id: net_id,
                            custom_name: String::new(),
                            durability_correction: 0,
                            item: Some(item),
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
        // Refresh live Crafter disabled-slot flags before executing Bedrock slot actions so
        // disabled slots toggled by another viewer can never accept items or desync.
        if let beichen_menu::MenuKind::Crafter { pos } = menu.kind
            && let Some(be) = world.block_entity(pos)
            && menu.data.len() >= 10
        {
            for (i, disabled) in beichen_world::items_nbt::crafter_disabled_slots(be)
                .into_iter()
                .enumerate()
            {
                menu.data[i] = i32::from(disabled);
            }
            menu.data[9] = beichen_world::items_nbt::crafter_triggered(be);
        }
        let open_anvil_pos = match menu.kind {
            beichen_menu::MenuKind::Anvil { pos } => Some(pos),
            _ => None,
        };

        let menu_req = to_menu_request(req);
        let mut ctx = beichen_menu::click::MenuCtx {
            inv: &mut p.inventory,
            world,
            maps: None,
            creative,
            enchantments: mc_rules::enchant::active_registry(),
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
        let resp = {
            let mut states = lock_bedrock_states();
            let st = states.entry(eid).or_default();
            bedrock_stack::execute_request_with_session(
                &mut ctx,
                &mut menu,
                &menu_req,
                &mut id_gen,
                &mut st.stack_session,
                server_tick,
            )
        };
        if resp.status == StackResponseStatus::Ok {
            any_ok = true;
            if let Some(pos) = open_anvil_pos
                && request_takes_anvil_result(req)
            {
                anvil_take_pos = Some(pos);
            }
        } else {
            tracing::debug!(
                eid,
                request_id = req.request_id,
                had_open,
                actions = ?req.actions,
                "Bedrock ItemStackRequest rejected with Error"
            );
            error_touched_slots.extend(resp.touched_slots.iter().copied());
        }
        total_xp_drain += ctx.xp_drain;
        total_xp_award += ctx.xp_award;
        equip_dirty |= ctx.equipment_dirty;
        all_drops.extend(ctx.drops);
        let mapped_resp = from_menu_response(resp);
        if mapped_resp.status == BedrockStackResponseStatus::Ok {
            // Keep the session's latency grace ring synchronized with the global
            // `alloc_stack_network_id()` values actually emitted on the wire.
            let mut states = lock_bedrock_states();
            let st = states.entry(eid).or_default();
            for cont in &mapped_resp.containers {
                if let Some(bc) = BedrockContainer::from_u8(cont.container as u8) {
                    for sl in &cont.slots {
                        let key = (bc, sl.slot);
                        let prev_id = st.stack_session.current_slot_network_id(key).unwrap_or(0);
                        if let Some(ref item) = sl.item
                            && prev_id != 0
                            && prev_id != sl.stack_network_id
                        {
                            st.stack_session.record_slot_id_rotation(
                                key,
                                prev_id,
                                sl.stack_network_id,
                                item,
                                server_tick,
                            );
                        } else {
                            st.stack_session
                                .set_slot_network_id(key, sl.stack_network_id);
                        }
                        st.stack_session.record_request_slot(
                            req.request_id,
                            key,
                            sl.stack_network_id,
                        );
                    }
                }
            }
        }
        responses.push(mapped_resp);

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
        p.sync_xp();
    }
    if let Some(pos) = anvil_take_pos {
        inventory::damage_anvil_on_take(&mut server.0, eid, pos);
        let still_valid = server
            .0
            .players
            .players
            .get(&eid)
            .and_then(|p| p.open_menu.as_ref())
            .is_some_and(|m| crate::gameplay::containers::menu_still_valid(&server.0, eid, m));
        if !still_valid {
            inventory::close_open_menu_for_replace(&mut server.0, eid);
            on_bedrock_container_close(eid);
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

    let any_error = responses
        .iter()
        .any(|r| r.status == BedrockStackResponseStatus::Error);

    if let Some(p) = server.0.players.players.get(&eid) {
        p.conn
            .send_bedrock(BedrockOutboundEvent::ItemStackResponse { responses: responses.clone() });

        // On any `ItemStackResponse::Error`, unconditionally emit targeted `InventorySlot`
        // resync packets for `WindowIDUI (124)` cursor slot 0 plus every touched source/dest
        // slot so neither Classic UI nor Pocket touch UI ever locks a slot/cursor permanently.
        if any_error {
            p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
                window_id: 124,
                slot: 0,
                item: p.inventory.carried.clone(),
            });
            let mut synced: Vec<(u8, u32)> = Vec::new();
            let mut flush_slot_ref = |sref: BedrockStackSlotInfo| {
                let target: Option<(u8, u32, mc_protocol::item::Slot)> = match sref.container {
                    BedrockContainerId::Hotbar
                    | BedrockContainerId::Inventory
                    | BedrockContainerId::HotbarAndInventory => {
                        let slot_idx = usize::from(sref.slot);
                        let flat = if slot_idx < 9 {
                            36 + slot_idx
                        } else if slot_idx < 36 {
                            slot_idx
                        } else {
                            return;
                        };
                        Some((0, u32::from(sref.slot), p.inventory.slots[flat].clone()))
                    }
                    BedrockContainerId::Armor => {
                        let flat = match sref.slot {
                            0 => 5, // helmet
                            1 => 6, // chestplate
                            2 => 7, // leggings
                            3 => 8, // boots
                            _ => return,
                        };
                        Some((120, u32::from(sref.slot), p.inventory.slots[flat].clone()))
                    }
                    BedrockContainerId::Offhand => Some((119, 0, p.inventory.slots[45].clone())),
                    BedrockContainerId::Cursor => Some((124, 0, p.inventory.carried.clone())),
                    BedrockContainerId::Container
                    | BedrockContainerId::Barrel
                    | BedrockContainerId::ShulkerBox
                    | BedrockContainerId::Crafter
                    | BedrockContainerId::HorseEquip => p.open_menu.as_ref().and_then(|m| {
                        m.locals
                            .get(usize::from(sref.slot))
                            .map(|st| (m.id as u8, u32::from(sref.slot), st.clone()))
                    }),
                    BedrockContainerId::EnchantingInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals
                            .first()
                            .map(|st| (124u8, 14u32, st.clone()))
                    }),
                    BedrockContainerId::EnchantingMaterial => p.open_menu.as_ref().and_then(|m| {
                        m.locals
                            .get(1)
                            .map(|st| (124u8, 15u32, st.clone()))
                    }),
                    BedrockContainerId::CraftingInput => match p.open_menu.as_ref() {
                        Some(m) if matches!(m.kind, beichen_menu::MenuKind::Crafting { .. }) => {
                            let rel = if (32..=40).contains(&sref.slot) {
                                usize::from(sref.slot - 32)
                            } else if sref.slot < 9 {
                                usize::from(sref.slot)
                            } else {
                                return;
                            };
                            m.locals
                                .get(1 + rel)
                                .map(|st| (124u8, (32 + rel) as u32, st.clone()))
                        }
                        None => {
                            let rel = if (28..=31).contains(&sref.slot) {
                                usize::from(sref.slot - 28)
                            } else if sref.slot < 4 {
                                usize::from(sref.slot)
                            } else {
                                return;
                            };
                            Some((124u8, (28 + rel) as u32, p.craft_grid[rel].clone()))
                        }
                        _ => None,
                    },
                    BedrockContainerId::AnvilInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 1u32, st.clone()))
                    }),
                    BedrockContainerId::AnvilMaterial => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 2u32, st.clone()))
                    }),
                    BedrockContainerId::StonecutterInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 3u32, st.clone()))
                    }),
                    BedrockContainerId::TradeIngredient1
                    | BedrockContainerId::Trade2Ingredient1 => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 4u32, st.clone()))
                    }),
                    BedrockContainerId::TradeIngredient2
                    | BedrockContainerId::Trade2Ingredient2 => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 5u32, st.clone()))
                    }),
                    BedrockContainerId::LoomInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 9u32, st.clone()))
                    }),
                    BedrockContainerId::LoomDye => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 10u32, st.clone()))
                    }),
                    BedrockContainerId::LoomMaterial => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(2).map(|st| (124u8, 11u32, st.clone()))
                    }),
                    BedrockContainerId::CartographyInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 12u32, st.clone()))
                    }),
                    BedrockContainerId::CartographyAdditional => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 13u32, st.clone()))
                    }),
                    BedrockContainerId::GrindstoneInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 16u32, st.clone()))
                    }),
                    BedrockContainerId::GrindstoneAdditional => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 17u32, st.clone()))
                    }),
                    BedrockContainerId::BeaconPayment => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 27u32, st.clone()))
                    }),
                    BedrockContainerId::SmithingTableInput => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(1).map(|st| (124u8, 51u32, st.clone()))
                    }),
                    BedrockContainerId::SmithingTableMaterial => p.open_menu.as_ref().and_then(|m| {
                        m.locals.get(2).map(|st| (124u8, 52u32, st.clone()))
                    }),
                    BedrockContainerId::SmithingTableTemplate => p.open_menu.as_ref().and_then(|m| {
                        m.locals.first().map(|st| (124u8, 53u32, st.clone()))
                    }),
                    _ => None,
                };
                if let Some((wid, sl, item)) = target
                    && !synced.contains(&(wid, sl))
                {
                    synced.push((wid, sl));
                    p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
                        window_id: wid,
                        slot: sl,
                        item,
                    });
                }
            };
            for (req, resp) in requests.iter().zip(responses.iter()) {
                if resp.status != BedrockStackResponseStatus::Error {
                    continue;
                }
                for act in &req.actions {
                    match act {
                        BedrockStackAction::Take { src, dst, .. }
                        | BedrockStackAction::Place { src, dst, .. }
                        | BedrockStackAction::Swap { src, dst } => {
                            flush_slot_ref(*src);
                            flush_slot_ref(*dst);
                        }
                        BedrockStackAction::Drop { src, .. }
                        | BedrockStackAction::Destroy { src, .. }
                        | BedrockStackAction::Consume { src, .. } => {
                            flush_slot_ref(*src);
                        }
                        _ => {}
                    }
                }
            }
            for (bc, sl) in error_touched_slots {
                if let Some(cid) = BedrockContainerId::from_u8(bc as u8) {
                    flush_slot_ref(BedrockStackSlotInfo {
                        container: cid,
                        slot: sl,
                        stack_network_id: 0,
                        dynamic_container_id: None,
                    });
                }
            }
            // Re-sync disabled Crafter grid slots on error so disabled indicators never drift.
            if let Some(menu) = p.open_menu.as_ref()
                && matches!(menu.kind, beichen_menu::MenuKind::Crafter { .. })
                && menu.data.len() >= 9
            {
                for prop in 0..9 {
                    p.conn.send(
                        mc_protocol::packets::play_clientbound_world::ContainerSetData::ID,
                        &mc_protocol::packets::play_clientbound_world::ContainerSetData {
                            container_id: menu.id,
                            id: prop as i16,
                            value: menu.data[prop] as i16,
                        },
                    );
                }
            }
        }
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
    cancel_or_clear_bedrock_use(server, eid, true);
    server.with_acting(eid, |server| {
        inventory::handle_bedrock_hotbar_drop(server, eid, ev.slot, ev.count);
    });
}

/// Native `NetEvent::BedrockLeaveVehicle` handler (`Interact` action 3).
pub fn handle_leave_vehicle(server: &mut Server, eid: i32) {
    server.with_acting(eid, |server| {
        crate::gameplay::passengers::dismount(server, eid);
    });
    crate::anticheat_bridge::on_mount_change(server, eid);
}

/// Native `NetEvent::BedrockEmote` handler (`Emote` `0x8A`): on Touch (`input_mode == 2`)
/// and Gamepad (`input_mode == 3`) Bedrock clients, triggers Java `SWAP_ITEM_WITH_OFFHAND`
/// and immediately resyncs both hotbar and offhand slots.
pub fn handle_emote(server: &mut Server, eid: i32, _ev: BedrockEmoteEvent) {
    let eligible = server.0.players.players.get(&eid).is_some_and(|p| {
        p.conn.is_bedrock()
            && p.has_client_loaded()
            && !p.dead
            && p.gamemode != player::GAMEMODE_SPECTATOR
            && should_emote_swap_offhand(p.conn.bedrock_meta())
    });
    if !eligible {
        return;
    }
    server.with_acting(eid, |server| inventory::handle_swap_offhand(server, eid));
    cancel_or_clear_bedrock_use(server, eid, false);
    if let Some(p) = server.0.players.players.get(&eid) {
        let sel = (p.inventory.selected as usize).min(8);
        p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
            window_id: 0,
            slot: sel as u32,
            item: p.inventory.slots[36 + sel].clone(),
        });
        p.conn.send_bedrock(BedrockOutboundEvent::SyncSlot {
            window_id: 119,
            slot: 0,
            item: p.inventory.slots[45].clone(),
        });
    }
}

/// Native `NetEvent::BedrockLecternUpdate` handler (`LecternUpdate` `0x7D`): updates the
/// lectern page (`100 + page`) or takes the book (`button = 3`) through Java's authoritative
/// lectern menu/block handlers.
pub fn handle_lectern_update(server: &mut Server, eid: i32, ev: BedrockLecternUpdateEvent) {
    let eligible = server.0.players.players.get(&eid).is_some_and(|p| {
        p.conn.is_bedrock()
            && p.has_client_loaded()
            && !p.dead
            && p.gamemode != player::GAMEMODE_SPECTATOR
    });
    if !eligible {
        return;
    }
    let pos = BlockPos::new(ev.pos[0], ev.pos[1], ev.pos[2]);
    let button = if ev.drop_book {
        beichen_menu::lectern::BUTTON_TAKE_BOOK
    } else {
        beichen_menu::lectern::BUTTON_PAGE_JUMP_RANGE_START + i32::from(ev.page)
    };
    let open_cid = server
        .0
        .players
        .players
        .get(&eid)
        .and_then(|p| p.open_menu.as_ref())
        .and_then(|m| match m.kind {
            beichen_menu::MenuKind::Lectern { pos: mp } if mp == pos => Some(m.id),
            _ => None,
        });
    if let Some(cid) = open_cid {
        server.with_acting(eid, |server| {
            inventory::handle_container_button(server, eid, cid, button);
        });
        if ev.drop_book {
            inventory::broadcast_inventory(&mut server.0, eid);
        }
    } else {
        server.with_acting(eid, |server| {
            inventory::handle_bedrock_lectern_direct(server, eid, pos, button);
        });
    }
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
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::ShowDialog(target) => {
            match target {
                beichen_plugin_bridge::bedrock_forms::BedrockDialogTarget::Inline(dialog) => {
                    let spec =
                        beichen_plugin_bridge::bedrock_forms::dialog_to_bedrock_form(&dialog);
                    let next_form_id =
                        beichen_plugin_bridge::bedrock_forms::register_pending_form(
                            uuid,
                            spec.pending,
                        );
                    if let Some(p) = server.0.players.players.get(&eid) {
                        p.conn.send_bedrock(
                            beichen_net::BedrockOutboundEvent::ModalFormRequest {
                                form_id: next_form_id,
                                form_json: spec.form_json,
                            },
                        );
                    }
                }
                beichen_plugin_bridge::bedrock_forms::BedrockDialogTarget::Id(id) => {
                    if server.listens(crate::gameplay::EventKind::CustomClick) {
                        let mut g = server.0.services.game.take();
                        if let Some(g) = g.as_mut() {
                            g.on_custom_click(server, eid, &id, None);
                        }
                        server.0.services.game = g;
                    } else if let Some(p) = server.0.players.players.get(&eid) {
                        p.conn.send(
                            up::SystemChat::ID,
                            &up::SystemChat {
                                content: Text::literal(format!("Dialog: {id}")),
                                overlay: false,
                            },
                        );
                    }
                }
            }
        }
        beichen_plugin_bridge::bedrock_forms::BedrockFormOutcome::ChangePage(page) => {
            if let Some(p) = server.0.players.players.get(&eid) {
                p.conn.send(
                    up::SystemChat::ID,
                    &up::SystemChat {
                        content: Text::literal(format!("Page: {page}")),
                        overlay: false,
                    },
                );
            }
        }
    }
}

/// Native `NetEvent::BedrockChunkRadius` handler.
pub fn handle_chunk_radius(server: &mut Server, eid: i32, radius: i32) {
    let raw = radius.clamp(2, i8::MAX as i32);
    let cap = server
        .0
        .core
        .config
        .view_distance
        .min(server.0.core.config.bedrock.view_distance)
        .clamp(2, 32);
    let clamped = crate::play::requested_view_distance(raw, cap);
    {
        let Some(p) = server.0.players.players.get_mut(&eid) else {
            return;
        };
        p.client_options.view_distance = raw as i8;
        p.conn
            .send_bedrock(BedrockOutboundEvent::ChunkRadiusUpdated { radius: clamped });
    }
    crate::play::apply_player_view_resize(server, eid, clamped);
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
        // Bedrock always reports `feet_y + 1.62` regardless of crouch/swim/glide pose,
        // and snaps IEEE-754 f32 quantization error (e.g. `64.62f32 - 1.62 = 62.999995`)
        // cleanly back onto exact 1/16-block surfaces.
        let (x, y, z) = bedrock_eye_to_feet([10.0, 65.62, -4.0], pose::STANDING);
        assert!((x - 10.0).abs() < 1e-4);
        assert_eq!(y, 64.0);
        assert!((z + 4.0).abs() < 1e-4);

        let (_, y63, _) = bedrock_eye_to_feet([0.0, 64.62, 0.0], pose::STANDING);
        assert_eq!(y63, 63.0, "64.62f32 - 1.62 must snap cleanly to y=63.0, not 62.999995");

        let (_, crouch_y, _) = bedrock_eye_to_feet([0.0, 65.62, 0.0], pose::CROUCHING);
        assert_eq!(crouch_y, 64.0);

        let (_, swim_y, _) = bedrock_eye_to_feet([0.0, 65.62, 0.0], pose::SWIMMING);
        assert_eq!(swim_y, 64.0);

        let eye = feet_to_bedrock_eye(10.0, 64.0, -4.0, pose::STANDING);
        assert!((eye[1] - 65.62).abs() < 1e-4);
        let swim_eye = feet_to_bedrock_eye(10.0, 64.0, -4.0, pose::SWIMMING);
        assert!((swim_eye[1] - 65.62).abs() < 1e-4);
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

    #[test]
    fn bedrock_use_state_deduplicates_active_cycle_and_resolves_exit_sync_targets() {
        let active = Some(BedrockUseState {
            hand: 0,
            slot: 2,
            item_id: 42,
            started_tick: 100,
        });
        // Same (hand, slot, item_id) while Java use is still active -> deduplicated.
        assert!(is_duplicate_bedrock_use(active, true, 0, 2, 42));
        // Different hand, slot, or item_id -> NOT a duplicate.
        assert!(!is_duplicate_bedrock_use(active, true, 1, 2, 42));
        assert!(!is_duplicate_bedrock_use(active, true, 0, 3, 42));
        assert!(!is_duplicate_bedrock_use(active, true, 0, 2, 99));
        // Java use already ended (e.g. finished eating / damaged cancel) -> NOT a duplicate.
        assert!(!is_duplicate_bedrock_use(active, false, 0, 2, 42));
        assert!(!is_duplicate_bedrock_use(None, true, 0, 2, 42));

        // Exit SyncSlot targets: mainhand maps to window 0 / slot 0..=8 / flat 36..=44;
        // offhand maps to window 119 / slot 0 / flat 45.
        assert_eq!(sync_slot_target_for_hand(0, 4), (0, 4, 40));
        assert_eq!(sync_slot_target_for_hand(0, 99), (0, 8, 44));
        assert_eq!(sync_slot_target_for_hand(1, 4), (119, 0, 45));

        // Sidecar use_state clears cleanly on state teardown.
        let test_eid = 900_001;
        lock_bedrock_states().entry(test_eid).or_default().use_state = active;
        assert!(lock_bedrock_states().get(&test_eid).and_then(|s| s.use_state).is_some());
        clear_bedrock_play_state(test_eid);
        assert!(lock_bedrock_states().get(&test_eid).is_none());
    }

    #[test]
    fn shield_cooldown_blocks_crouch_activation_from_java_or_sidecar_gate() {
        let mut cooldowns = std::collections::HashMap::new();
        assert!(!shield_on_cooldown_for_bedrock(
            &cooldowns,
            0,
            50,
            "minecraft:shield"
        ));

        // Java axe shield-disable sets item_cooldowns["minecraft:shield"] = 100 ticks.
        cooldowns.insert("minecraft:shield".to_string(), 100);
        assert!(shield_on_cooldown_for_bedrock(
            &cooldowns,
            0,
            50,
            "minecraft:shield"
        ));

        // Custom cooldown group also blocks shield activation.
        cooldowns.clear();
        cooldowns.insert("custom:tower_shield".to_string(), 20);
        assert!(shield_on_cooldown_for_bedrock(
            &cooldowns,
            0,
            50,
            "custom:tower_shield"
        ));

        // Zero-tick expired Java entry does not block unless sidecar deadline is still active.
        cooldowns.clear();
        cooldowns.insert("minecraft:shield".to_string(), 0);
        assert!(!shield_on_cooldown_for_bedrock(
            &cooldowns,
            50,
            50,
            "minecraft:shield"
        ));
        assert!(shield_on_cooldown_for_bedrock(
            &cooldowns,
            51,
            50,
            "minecraft:shield"
        ));
    }

    #[test]
    fn virtual_double_chest_never_straddles_chunk_boundary() {
        for bx in -64..=64 {
            let (west, east) = inventory::virtual_double_chest_positions(bx, 70, -17);
            assert_eq!(
                west.x + 1,
                east.x,
                "west/east halves must stay adjacent for facing=north pairing (bx={bx})"
            );
            assert_eq!(west.y, 70);
            assert_eq!(east.y, 70);
            assert_eq!(west.z, -17);
            assert_eq!(east.z, -17);
            assert_eq!(
                west.x >> 4,
                east.x >> 4,
                "double chest halves must share the same X chunk (bx={bx}, west={west:?}, east={east:?})"
            );
            assert_eq!(
                west.x >> 4,
                bx >> 4,
                "double chest must remain in the player's chunk (bx={bx})"
            );
        }
        // Explicit eastern-edge chunk boundary spot checks (positive and negative).
        let (w_pos, e_pos) = inventory::virtual_double_chest_positions(15, 64, 0);
        assert_eq!((w_pos.x, e_pos.x), (14, 15));
        let (w_neg, e_neg) = inventory::virtual_double_chest_positions(-1, 64, 0);
        assert_eq!((w_neg.x, e_neg.x), (-2, -1));
    }

    #[test]
    fn enchanting_extracts_button_from_craft_recipe_and_craft_recipe_optional() {
        assert_eq!(
            extract_enchant_button(&[BedrockStackAction::CraftRecipe {
                recipe_network_id: 1,
                times_crafted: 1,
            }]),
            Some(0)
        );
        assert_eq!(
            extract_enchant_button(&[BedrockStackAction::CraftRecipe {
                recipe_network_id: 3,
                times_crafted: 1,
            }]),
            Some(2)
        );
        assert_eq!(
            extract_enchant_button(&[BedrockStackAction::CraftRecipeOptional {
                recipe_network_id: 2,
                filter_string_index: -1,
            }]),
            Some(1)
        );
        assert_eq!(
            extract_enchant_button(&[BedrockStackAction::CraftRecipeOptional {
                recipe_network_id: 0,
                filter_string_index: -1,
            }]),
            None
        );
        assert_eq!(
            extract_enchant_button(&[BedrockStackAction::CraftRecipeOptional {
                recipe_network_id: 4,
                filter_string_index: -1,
            }]),
            None
        );
    }

    #[test]
    fn emote_offhand_swap_only_triggers_for_touch_and_gamepad() {
        let mk = |mode| beichen_net::BedrockSessionMeta {
            input_mode: mode,
            ..Default::default()
        };
        assert!(!should_emote_swap_offhand(None));
        assert!(!should_emote_swap_offhand(Some(&mk(1)))); // Mouse/KB
        assert!(should_emote_swap_offhand(Some(&mk(2))));  // Touch
        assert!(should_emote_swap_offhand(Some(&mk(3))));  // Gamepad
        assert!(!should_emote_swap_offhand(Some(&mk(4)))); // MotionController
    }

    #[test]
    fn anvil_take_result_detection_covers_optional_recipe_and_result_slots() {
        let opt_req = BedrockStackRequest {
            request_id: 1,
            actions: vec![BedrockStackAction::CraftRecipeOptional {
                recipe_network_id: 0,
                filter_string_index: 0,
            }],
            filter_strings: vec!["Excalibur".to_string()],
        };
        assert!(request_takes_anvil_result(&opt_req));

        let take_req = BedrockStackRequest {
            request_id: 2,
            actions: vec![BedrockStackAction::Take {
                count: 1,
                src: BedrockStackSlotInfo {
                    container: BedrockContainerId::AnvilResult,
                    slot: 2,
                    stack_network_id: 0,
                    dynamic_container_id: None,
                },
                dst: BedrockStackSlotInfo {
                    container: BedrockContainerId::Cursor,
                    slot: 0,
                    stack_network_id: 0,
                    dynamic_container_id: None,
                },
            }],
            filter_strings: Vec::new(),
        };
        assert!(request_takes_anvil_result(&take_req));

        let input_place_req = BedrockStackRequest {
            request_id: 3,
            actions: vec![BedrockStackAction::Place {
                count: 1,
                src: BedrockStackSlotInfo {
                    container: BedrockContainerId::Hotbar,
                    slot: 0,
                    stack_network_id: 1,
                    dynamic_container_id: None,
                },
                dst: BedrockStackSlotInfo {
                    container: BedrockContainerId::AnvilInput,
                    slot: 0,
                    stack_network_id: 0,
                    dynamic_container_id: None,
                },
            }],
            filter_strings: Vec::new(),
        };
        assert!(!request_takes_anvil_result(&input_place_req));
    }
}
