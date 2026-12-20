#[allow(unused_imports)]
use bytes::Bytes;
#[allow(unused_imports)]
use mc_data::math::{Aabb, BlockPos, ChunkPos, Vec3};
#[allow(unused_imports)]
use mc_nbt::{Compound, Tag};
#[allow(unused_imports)]
use mc_protocol::item::{DataComponent, ItemStack, Slot};
#[allow(unused_imports)]
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};
#[allow(unused_imports)]
use mc_protocol::packets::play_clientbound_world as wp;
#[allow(unused_imports)]
use mc_protocol::{Encode, Identifier};
#[allow(unused_imports)]
use mc_rules::attributes::{self, AttributeMap, EquipmentSlot};
#[allow(unused_imports)]
use mc_rules::damage::{self, ArmorPiece, DamageSource, HurtInput, HurtResult};
#[allow(unused_imports)]
use mc_rules::durability;
#[allow(unused_imports)]
use mc_rules::effects::{self, EffectTickCtx, MobEffectInstance, TickAction, TickOutcome};
#[allow(unused_imports)]
use mc_rules::enchant::Rand;
#[allow(unused_imports)]
use mc_rules::food::{self, FoodData, FoodTickAction, FoodTickCtx};

#[allow(unused_imports)]
use beichen_player::ConnExt;
#[allow(unused_imports)]
use beichen_player::entity::store::EntData;
#[allow(unused_imports)]
use beichen_state::misc_state::SoundSource;
#[allow(unused_imports)]
use beichen_world::gamerules;

#[allow(unused_imports)]
use beichen_state::ServerState;
use crate::host::CombatOps as _;
#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// Item-use lifecycle (`LivingEntity.startUsingItem`/`updateUsingItem`/
// `releaseUsingItem`/`stopUsingItem`) — driven from `tick_player`.
// ---------------------------------------------------------------------------

/// `LivingEntity.stopUsingItem` (`LivingEntity`) — clear the
/// use state and living-flags bit 1 (bit 2 keeps the hand of the last use).
/// Vanilla: `releaseUsingItem` calls `useItem.releaseUsing`
/// *then* `stopUsingItem` clears the flags; abort paths (item swap, death)
/// call `stopUsingItem` alone.
pub fn stop_using_item(server: &mut ServerState, eid: i32) {
    beichen_state::replay::actions::item(server, eid, "v8.stop");
    let finished;
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if p.use_item_stack.is_none() {
            return;
        }
        finished = p.use_item_stack.clone();
        // `setLivingEntityFlag(1, false)` (`LivingEntity`) clears
        // ONLY the using bit; `useItem` is reset after it.
        p.set_living_entity_flag(1, false);
        p.use_item_stack = None;
        p.use_item_remaining = 0;
        p.use_item_duration = 0;
    }
    // `useItem.causeUseVibration(this, ITEM_INTERACT_FINISH)`
    // (`LivingEntity`, the `wasUsingItem` arm) —
    // `Entity.gameEvent(event)` posts at the entity position with the
    // player as source (`Entity`).
    if let Some(stack) = finished
        && cause_use_vibration(&stack)
    {
        let level = server.player_level(eid);
        let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
            server.emit_game_event(
            level,
            beichen_world::game_event::GameEvent::ITEM_INTERACT_FINISH,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
    }
}

/// `LivingEntity.updatePlayersWithNewEquipment` (`LivingEntity`) for
/// `startUsingItem`'s `(hand.asEquipmentSlot(), useItem)` entry (`LivingEntity`):
/// one `SetEquipment` to the tracking players, never to the user itself.
pub(super) fn broadcast_use_equipment(server: &mut ServerState, eid: i32, hand: u8, stack: &mc_protocol::item::ItemStack) {
    let slot = if hand == 1 {
        mc_protocol::item::EquipmentSlot::OffHand
    } else {
        mc_protocol::item::EquipmentSlot::MainHand
    };
    let mut body = Vec::with_capacity(64);
    wp::SetEquipment {
        entity: eid,
        slots: vec![wp::EquipmentEntry { slot, stack: mc_protocol::item::Slot(Some(stack.clone())) }],
    }
    .encode(&mut body);
    let body = Bytes::from(body);
    let Some(tr) = server.players().tracker.tracked.get(&eid) else { return };
    let is_offhand = hand == 1;
    let seen: Vec<i32> = tr.seen_by.iter().copied().filter(|&cid| cid != eid).collect();
    for cid in seen {
        if is_offhand && server.ac_viewer_gets_redacted(cid, eid).1 {
            continue;
        }
        if let Some(o) = server.players().players.get(&cid) {
            o.conn.send_shared(wp::SetEquipment::ID, body.clone());
        }
    }
}

/// `LivingEntity.startUsingItem` (`LivingEntity`) — snapshot
/// the stack, set remaining from the consumable/`use_duration` component,
/// then write the stored living-flags byte: bit 1 (`isHandActive`) true and
/// bit 2 (`isActiveItemStackUsingOffHand`) from the hand.
/// `hand` 0 = main, 1 = off. Returns false only when no stack is held in `hand`.
/// A zero-duration item (`getUseDuration` 0, e.g. the eye of ender) starts a use
/// that never completes on its own (`updateUsingItem` ends only at a remaining count
/// of exactly 0, `LivingEntity`), as `startUsingItem` does.
pub fn start_using_item(server: &mut ServerState, eid: i32, hand: u8) -> bool {
    // `!isUsingItem()` (`LivingEntity`): a running use is left alone, so a
    // repeated press neither restarts the duration nor re-sends the flags. Returns true
    // so a kinetic weapon's charge sound still plays (`Item`).
    if server.players().players.get(&eid).is_some_and(|p| p.use_item_stack.is_some()) {
        return true;
    }
    let (stack, dur) = {
        let Some(p) = server.players().players.get(&eid) else { return false };
        let flat = if hand == 1 { 45 } else { 36 + p.inventory.selected as usize };
        let Some(s) = p.inventory.slots.get(flat).and_then(|s| s.0.clone()) else {
            return false;
        };
        let dur = use_duration_ticks(&s);
        (s, dur)
    };
    // `Consumable.startConsuming` (`Consumable`): a consumable whose
    // `consume_seconds` rounds to zero ticks (`!consumesOverTime`) is consumed
    // at once. Starting a use with `use_item_remaining = 0` would decrement
    // to -1 on the first tick (`updateUsingItem` completes only at exactly 0)
    // and never finish.
    if beichen_state::entity_util::consumables_parse(&stack)
        .consumable
        .is_some_and(|c| !mc_rules::consumables::consumes_over_time(&c))
    {
        {
            let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
            p.use_item_stack = Some(stack);
            p.use_item_hand = hand;
            p.use_item_remaining = 0;
            p.use_item_duration = 0;
        }
        beichen_state::replay::actions::item(server, eid, "v8.use");
        crate::host::with_acting(server, eid, |server| server.complete_item_use(eid));
        return true;
    }
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
        // `LivingEntity.startUsingItem` (`LivingEntity`): a
        // kinetic weapon's use opens a fresh contact-cooldown map.
        if crate::spear::is_kinetic_weapon(&stack) {
            p.recent_kinetic_enemies.clear();
        }
        p.use_item_stack = Some(stack.clone());
        p.use_item_hand = hand;
        p.use_item_remaining = dur;
        p.use_item_duration = dur;
    }
    beichen_state::replay::actions::item(server, eid, "v8.use");
    // `LivingEntity`: the equipment flush precedes the flags and the vibration.
    broadcast_use_equipment(server, eid, hand, &stack);
    // `setLivingEntityFlag(1, true)` then `setLivingEntityFlag(2, hand ==
    // OFF_HAND)` (`LivingEntity`): a main-hand use CLEARS
    // bit 2, the off-hand residue an earlier off-hand use left behind.
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        p.set_living_entity_flag(1, true);
        p.set_living_entity_flag(2, hand == 1);
    }
    // `useItem.causeUseVibration(this, ITEM_INTERACT_START)`
    // (`LivingEntity`).
    if cause_use_vibration(&stack) {
        let level = server.player_level(eid);
        let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
            server.emit_game_event(
            level,
            beichen_world::game_event::GameEvent::ITEM_INTERACT_START,
            pos,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
    }
    true
}

/// `ItemStack.getUseDuration` — `use_duration` component (ticks) else the
/// `consumable` seconds (`(int)(seconds*20)`); shields block until the
/// item is swapped, which vanilla encodes as a huge `use_duration`
/// (`itemUseDuration` default for `blocks_attacks` items is 72000 via
/// `Item.Properties.useDuration` — 26.1 shield defaults carry
/// `minecraft:use_duration: 72000`).
pub fn use_duration_ticks(stack: &ItemStack) -> i32 {
    let defaults = beichen_menu::defaults::for_item(stack.item);
    if let Some(t) = defaults.patch.get("minecraft:use_duration") {
        if let Some(v) = t.as_f64() {
            return v as i32;
        }
    }
    // `Item.getUseDuration` (`Item`): `consumable.consumeTicks()`
    // — the EFFECTIVE consumable (item defaults merged with the stack patch;
    // plain golden apples/apples/carrots carry `consumable` in defaults with
    // NO patch, so a patch-only read misses them and the eat never starts
    // server-side: no living-flags, no 32-tick countdown, no entity-status 9).
    // `consumables::parse_item_components` handles the CODEC default
    // (consume_seconds 1.6 when the compound omits it); patch overrides win
    // via `consumables_parse` below (golden heads = player_head + patch).
    // `BrushItem.getUseDuration` (`BrushItem`): a constant 200.
    if beichen_state::entity_util::is_brush(stack.item.name()) {
        return beichen_state::entity_util::BRUSH_USE_DURATION;
    }
    // `InstrumentItem.getUseDuration` (`InstrumentItem`):
    // `floor(instrument.useDuration() * 20.0F)`, 0 without an instrument.
    if stack.item.name() == "minecraft:goat_horn" {
        return beichen_state::entity_util::instrument_of(stack)
            .map(|i| i.use_ticks())
            .unwrap_or(0);
    }
    // `SpyglassItem.getUseDuration` (`SpyglassItem`): a constant 1200, a class override with
    // no `use_duration` component, so the item data has no value to read.
    if stack.item.name() == "minecraft:spyglass" {
        return 1200;
    }
    // `BundleItem.getUseDuration` (`BundleItem`): a constant 200
    // (the drop-contents spree, `onUseTick`).
    if beichen_menu::bundle::is_bundle_name(stack.item.name()) {
        return beichen_state::entity_util::BUNDLE_USE_DURATION;
    }
    let item_def = beichen_state::entity_util::consumables_parse(stack);
    if let Some(c) = &item_def.consumable {
        return mc_rules::consumables::consume_ticks(c);
    }
    // `Item.getUseDuration` (`Item`): a `kinetic_weapon` stack
    // with no consumable uses forever (72000), like `blocks_attacks`.
    if crate::spear::is_kinetic_weapon(stack) {
        return mc_rules::spear::KINETIC_USE_DURATION;
    }
    if item_def.food.is_some() {
        // `consumable` missing but food present → vanilla CODEC default 1.6 s.
        return (mc_rules::consumables::DEFAULT_CONSUME_SECONDS * 20.0) as i32;
    }
    // `Item.getUseDuration` tail (`Item`): `blocks_attacks`
    // (shield) → 72000; `BowItem`/`TridentItem`/`CrossbowItem` override to
    // 72000 (charge-draw weapons).
    if has_blocks_attacks(stack)
        || matches!(
            stack.item.name(),
            "minecraft:bow" | "minecraft:trident" | "minecraft:crossbow"
        )
    {
        return 72000;
    }
    0
}

/// Whether the item carries `minecraft:blocks_attacks` (shield & kin).
pub fn has_blocks_attacks(stack: &ItemStack) -> bool {
    if stack.patch.get(mc_data::components::BLOCKS_ATTACKS).is_some() {
        return true;
    }
    if stack.patch.removed().contains(&mc_data::components::BLOCKS_ATTACKS) {
        return false;
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:blocks_attacks")
        .is_some()
}

/// `ItemStack.causeUseVibration` (`ItemStack`): the effective
/// `minecraft:use_effects` component gates the event — `interactVibrations`
/// (`UseEffects`; `DEFAULT.interactVibrations = true`, and
/// every 26.2 item carries `use_effects` in its defaults). The typed
/// `DataComponentPatch` has no `use_effects` variant, so per-stack overrides
/// of the component are not read (the `jukebox_playable` convention) — the
/// only items setting `interact_vibrations: 0b` in the 26.2 data are the
/// seven spears.
pub fn cause_use_vibration(stack: &ItemStack) -> bool {
    let Some(tag) = beichen_menu::defaults::for_item(stack.item).patch.get("minecraft:use_effects") else {
        return false;
    };
    match tag {
        mc_nbt::Tag::Compound(c) => match c.get("interact_vibrations") {
            Some(mc_nbt::Tag::Byte(b)) => *b != 0,
            Some(mc_nbt::Tag::Int(i)) => *i != 0,
            // `optionalFieldOf("interact_vibrations", true)`.
            _ => true,
        },
        // An unparseable `use_effects` reads as the CODEC defaults.
        _ => true,
    }
}

/// Damage the stack in `use_item_hand` (mainhand 36+selected / offhand 45)
/// by `n` — `LivingEntity.hurtCurrentlyUsedShield` for blocking items and
/// `ItemStack.hurtAndBreak` for weapons. Broadcasts `entity_event`
/// `47 + slot` on break (`item.broken` animation).
pub fn hurt_used_item(server: &mut ServerState, eid: i32, n: i32) {
    hurt_item_slot(server, eid, true, n);
}

/// Damage the *held* (mainhand) stack — `postHurtEnemy` weapon wear.
pub fn hurt_held_item(server: &mut ServerState, eid: i32, n: i32) {
    hurt_item_slot(server, eid, false, n);
}

/// Damage the stack in a specific `EquipmentSlot` (e.g., data-driven
/// `ChangeItemDamage` enchantment effects on armor, offhand, or mainhand).
pub fn hurt_equipment_slot(
    server: &mut ServerState,
    eid: i32,
    slot: mc_rules::attributes::EquipmentSlot,
    n: i32,
) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let flat = match slot {
        mc_rules::attributes::EquipmentSlot::Head => 5,
        mc_rules::attributes::EquipmentSlot::Chest => 6,
        mc_rules::attributes::EquipmentSlot::Legs => 7,
        mc_rules::attributes::EquipmentSlot::Feet => 8,
        mc_rules::attributes::EquipmentSlot::Offhand => 45,
        mc_rules::attributes::EquipmentSlot::Mainhand
        | mc_rules::attributes::EquipmentSlot::Body
        | mc_rules::attributes::EquipmentSlot::Saddle => {
            36 + p.inventory.selected as usize
        }
    };
    hurt_flat_slot(server, eid, flat, n);
}

/// `ItemStack.hurtAndBreak(int, LivingEntity, EquipmentSlot)` (`ItemStack`
/// →) on the used-vs-held slot. `use_slot` picks `use_item_hand`'s stack,
/// else the main hand.
pub(super) fn hurt_item_slot(server: &mut ServerState, eid: i32, use_slot: bool, n: i32) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let flat = if use_slot { used_flat_slot(p) } else { 36 + p.inventory.selected as usize };
    hurt_flat_slot(server, eid, flat, n);
}

/// The cancellable `PlayerItemDamageEvent` gate shared by every wear path
/// (`ItemStack.hurtAndBreak`): held/shield wear asks after
/// `processDurabilityChange` (the processed amount), armour and thorns wear
/// ask in `write_worn_piece` with the amount their outcome already carries.
/// Masked out (no listener) it is one bit test and always allows.
pub(crate) fn item_damage_allowed(
    server: &mut ServerState,
    eid: i32,
    item_name: &str,
    processed: i32,
) -> bool {
    if !server.listens(beichen_state::hooks::EventKind::ItemDamage) {
        return true;
    }
    let mut g = server.take_game_slot();
    let allowed = g
        .as_mut()
        .map(|g| g.on_item_damage(server.as_host_ops_mut(), eid, item_name, processed))
        .unwrap_or(true);
    let _ = server.swap_game_slot(g);
    allowed
}

fn hurt_flat_slot(server: &mut ServerState, eid: i32, flat: usize, n: i32) {
    use mc_rules::durability::{self, Wearer};
    let Some(p) = server.players().players.get(&eid) else { return };
    let Some(before) = p.inventory.slots[flat].0.clone() else { return };
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let comps = stack_components(&server.core().enchantments, &before);
    let item_name = before.item.name().to_string();
    let stack = durability::Durability {
        damage: beichen_menu::damage(&before),
        max_damage: beichen_menu::max_damage(&before),
        count: before.count,
    };
    let wearer = Wearer {
        item_id: before.item.0 as u32,
        item_name: &item_name,
        enchantments: &comps,
        damageable: beichen_menu::is_damageable(&before),
        infinite_materials: creative,
    };
    // `processDurabilityChange` runs first; the Paper `PlayerItemDamageEvent` then sees the processed amount.
    let mut rng = McRand(server.game_rng());
    let processed = durability::process_amount(&server.core().enchantments, wearer, n, &mut rng);
    if processed == 0 {
        return;
    }
    // Paper `PlayerItemDamageEvent` (`ItemStack.hurtAndBreak`, `ItemStack`).
    if !item_damage_allowed(server, eid, &item_name, processed) {
        return;
    }
    let out = durability::apply_damage(stack, processed);
    if let Some(trigger) = out.trigger_damage
        && server.adv_listening(eid, mc_advancements::TriggerKind::ItemDurabilityChanged)
    {
        server.adv_item_durability_changed(eid, &before, trigger);
    }
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if out.broke {
            // `shrink(1)`: a stack of one leaves the slot empty; a larger stack keeps its remainder.
            p.inventory.slots[flat] = if out.stack.count > 0 {
                let mut s = before.clone();
                s.count = out.stack.count;
                s.patch.set(mc_data::components::DAMAGE, DataComponent::Int(out.stack.damage));
                mc_protocol::item::Slot(Some(s))
            } else {
                mc_protocol::item::Slot(None)
            };
            p.equipment_dirty = true;
        } else if let Some(s) = p.inventory.slots[flat].0.as_mut() {
            s.patch.set(mc_data::components::DAMAGE, DataComponent::Int(out.stack.damage));
        }
        p.inventory.dirty.insert(flat);
    }
    if out.broke {
        let slot = match flat {
            45 => EquipmentSlot::Offhand,
            5 => EquipmentSlot::Head,
            6 => EquipmentSlot::Chest,
            7 => EquipmentSlot::Legs,
            8 => EquipmentSlot::Feet,
            _ => EquipmentSlot::Mainhand,
        };
        server.broadcast_entity_event(eid, durability::equipment_break_event(slot));
        server.award_item_broken(eid, &item_name);
    }
}

/// The inventory slot a player's used stack lives in (`LivingEntity.getUsedItemHand`): the
/// offhand when it is the used hand, else the selected mainhand slot.
pub fn used_flat_slot(p: &beichen_player::Player) -> usize {
    if p.use_item_hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
}

/// `ItemStack.hurtWithoutBreaking(amount, player)` (`ItemStack`) on the stack the
/// player uses: `processDurabilityChange` first (unbreaking, `EnchantmentHelper`),
/// then the damage clamps one short of breaking, so the stack is never removed here.
pub fn hurt_used_without_breaking(server: &mut ServerState, eid: i32, amount: i32) {
    use mc_rules::durability::{self, Wearer};
    let Some(p) = server.players().players.get(&eid) else { return };
    let flat = used_flat_slot(p);
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let Some((before, comps, item_id, item_name)) = p
        .inventory
        .slots[flat]
        .0
        .as_ref()
        .map(|s| (s.clone(), stack_components(&server.core().enchantments, s), s.item.0 as u32, s.item.name().to_string()))
    else {
        return;
    };
    let stack = durability::Durability {
        damage: beichen_menu::damage(&before),
        max_damage: beichen_menu::max_damage(&before),
        count: before.count,
    };
    let wearer = Wearer {
        item_id,
        item_name: &item_name,
        enchantments: &comps,
        damageable: beichen_menu::is_damageable(&before),
        infinite_materials: creative,
    };
    let mut rng = McRand(server.game_rng());
    let out = durability::hurt_without_breaking(&server.core().enchantments, stack, wearer, amount, &mut rng);
    let Some(trigger) = out.trigger_damage else { return };
    if server.adv_listening(eid, mc_advancements::TriggerKind::ItemDurabilityChanged) {
        server.adv_item_durability_changed(eid, &before, trigger);
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let Some(s) = p.inventory.slots[flat].0.as_mut() else { return };
    s.patch.set(mc_data::components::DAMAGE, DataComponent::Int(out.stack.damage));
    p.inventory.dirty.insert(flat);
}

/// `LivingEntity.tick` use-item + `Player.tick` cooldown/attack-strength
/// bookkeeping (runs inside `tick_player` each tick):
///  - `attackStrengthTicker++`, `ItemCooldowns.tick()`
///    (`ItemCooldowns`), item-swap →
///    `resetAttackStrengthTicker` (vanilla `Player.tick` calls
///    `updatePlayerAutoSpinAttack`/`itemSwapReset` per stack change). A use ends on a
///    stale hand (`updatingUsingItem` below), not on a swap.
///  - `useItemRemaining--`; at 0 → `completeUsingItem` (consumables finish,
///    shields never reach 0 — their `use_duration` is 72000).
///  - The stored `living_flags` byte is NOT re-derived here: it only changes
///    at `startUsingItem`/`stopUsingItem`/the spin edges
///    (`LivingEntity.setLivingEntityFlag`, `LivingEntity`).
pub fn tick_use_item(server: &mut ServerState, eid: i32) {
    // `LivingEntity.updatingUsingItem`
    // (`LivingEntity`): retain the
    // ongoing use only for the same item, then refresh its LIVE hand stack.
    // A same-item replacement can change potion/food components mid-use.
    let stale = server.players_mut().players.get_mut(&eid).is_some_and(|p| {
        let flat = used_flat_slot(p);
        let actual = p.inventory.slots[flat].0.as_ref();
        let Some(using) = p.use_item_stack.as_mut() else { return false };
        match actual {
            Some(actual) if actual.item == using.item => {
                if actual != using {
                    *using = actual.clone();
                }
                false
            }
            _ => true,
        }
    });
    if stale {
        stop_using_item(server, eid);
    }
    let main_item = {
        let Some(p) = server.players().players.get(&eid) else { return };
        p.inventory.slots[36 + p.inventory.selected as usize].0.as_ref().map(|s| s.item)
    };
    let mut finish = false;
    // `CrossbowItem.onUseTick` input: the use count before this tick's decrement (see `crossbow_remaining` below).
    let mut crossbow_remaining: Option<i32> = None;
    let mut brush_remaining: Option<i32> = None;
    let mut kinetic_remaining: Option<i32> = None;
    // `(remaining, duration)` for `BundleItem.onUseTick` (`BundleItem`).
    let mut bundle_remaining: Option<(i32, i32)> = None;
    // Pre-decrement `(remaining, stack)` for `ItemStack.onUseTick`'s consumable
    // arm (`ItemStack`).
    let mut use_tick_remaining: Option<i32> = None;
    let mut use_tick_emit: Option<mc_protocol::item::ItemStack> = None;
    // `ServerPlayer.updateUsingItem` (`ServerPlayer`): `USING_ITEM` fires with the
    // use stack while a use is active. Cloned only when a criterion is open.
    let using_stack = if server.adv_listening(eid, mc_advancements::TriggerKind::UsingItem) {
        server.players().players.get(&eid).and_then(|p| p.use_item_stack.clone())
    } else {
        None
    };
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        // `ItemCooldowns.tick` — decrement, drop expired. A group that ends sends `ClientboundCooldownPacket(group, 0)`
        // (`ServerItemCooldowns.onCooldownEnded`, `ItemCooldowns`).
        p.item_cooldowns.retain(|group, t| {
            *t = t.saturating_sub(1).max(0);
            if *t > 0 {
                return true;
            }
            if group == crate::combat::LUNGE_COOLDOWN_GROUP {
                for spear_id in crate::combat::LUNGE_SPEAR_IDS {
                    p.conn.send_shared(
                        wp::Cooldown::ID,
                        beichen_state::entity_util::cooldown_packet(spear_id, 0),
                    );
                }
            }
            p.conn.send_shared(wp::Cooldown::ID, beichen_state::entity_util::cooldown_packet(group, 0));
            false
        });
        // `Player.tick` item-swap: different *stack* → attack-strength reset. A held-slot
        // change stops a main-hand use in `handle_set_carried_item`
        // (`ServerGamePacketListenerImpl`), not here.
        if p.last_mainhand_item != main_item {
            p.last_mainhand_item = main_item;
            p.attack_strength_ticks = 0;
        }
        p.attack_strength_ticks = p.attack_strength_ticks.saturating_add(1);
        p.swing_state.tick();

        if let Some(s) = &p.use_item_stack {
            if s.item.name() == "minecraft:crossbow" {
                crossbow_remaining = Some(p.use_item_remaining);
            }
            use_tick_remaining = Some(p.use_item_remaining);
            if beichen_state::entity_util::is_brush(s.item.name()) {
                brush_remaining = Some(p.use_item_remaining);
            }
            if crate::spear::is_kinetic_weapon(s) {
                kinetic_remaining = Some(p.use_item_remaining);
            }
            if beichen_menu::bundle::is_bundle_name(s.item.name()) {
                bundle_remaining = Some((p.use_item_remaining, p.use_item_duration));
            }
            // `ItemStack.onUseTick`'s consumable arm (`ItemStack`)
            // runs BEFORE the decrement with the pre-decrement remaining count
            // (`LivingEntity.updateUsingItem`, `LivingEntity`).
            use_tick_emit = Some(s.clone());
            // Java `useItemRemaining--` wraps; a hostile duration must never
            // panic the tick thread (`LivingEntity`).
            p.use_item_remaining = p.use_item_remaining.wrapping_sub(1);
            // `updateUsingItem` completes only at a remaining count of exactly 0
            // (`LivingEntity`): a zero-duration use runs past 0 and never ends.
            if p.use_item_remaining == 0 {
                finish = true;
            }
        }
    }
    // Fired before the tick's completion (vanilla triggers at the top of `updateUsingItem`), and
    // not on the tick a swap already aborted the use.
    if let Some(stack) = using_stack
        && server.players().players.get(&eid).is_some_and(|p| p.use_item_stack.is_some())
    {
        server.adv_using_item(eid, &stack);
    }
    let (Some(remaining), Some(stack)) = (use_tick_remaining, use_tick_emit) else { return };
    crate::host::with_acting(server, eid, |server| {
        // Each item's onUseTick sees the pre-decrement count (`LivingEntity`).
        if let Some(rem) = crossbow_remaining {
            crate::projectiles::crossbow_use_tick(server, eid, rem);
        }
        if let Some(rem) = brush_remaining {
            server.brushable_use_tick(eid, rem);
        }
        if let Some(rem) = kinetic_remaining {
            crate::spear::charge_tick(server, eid, rem);
        }
        if let Some((rem, duration)) = bundle_remaining {
            server.bundle_use_tick(eid, rem, duration);
        }
        crate::consume::use_tick(server, eid, remaining, &stack);
        if finish {
            server.complete_item_use(eid);
        }
    });
}
