//! OWNER: item use (`use_item` — eat, drink, throw, shield raise, buckets).
//!
//! Vanilla anchors (26.1.2 reference):
//! - `ServerGamePacketListenerImpl.handleUseItem` + `ServerPlayerGameMode.useItem`
//!   (`ServerPlayerGameMode`): cooldown gate, `ItemStack.use`,
//!   creative count/damage restore elided (we mutate in place).
//! - `Item.use` (`Item` — default impl): `Consumable.startConsuming`
//!   → `startUsingItem`; `blocks_attacks` → block use (also `startUsingItem`).
//! - `ItemStack.use` + `applyAfterUseComponentSideEffects`
//!   (`ItemStack`): `use_remainder` + `use_cooldown` apply
//!   *after* the use result, for both instant and finished uses.
//! - `Item.finishUsingItem` → `Consumable.onConsume` (`Consumable`):
//!   listeners (Food → `eat`, PotionContents → effects) + `on_consume_effects`
//!   + `stack.consume(1)`.
//! - `ItemCooldowns.getCooldownGroup` (`ItemCooldowns`): group =
//!   `use_cooldown.cooldown_group` else the item id.

use crate::host::WorldOps as _;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, ItemStack};
use beichen_world::blocks::misc::WAXABLES;
use beichen_world::LevelAccess as _;
use mc_protocol::Encode;

use beichen_combat::{health, projectiles};
use crate::{buckets, entities};
use beichen_state::entity_util::InteractionResult;
use beichen_player::conn::ConnExt;
use beichen_state::misc_state::SoundSource;

/// Standing eye height (`Entity.getEyeHeight`).
pub const EYE_HEIGHT: f64 = 1.62;

/// Flat inventory slot for `hand` (0 = main/selected, 1 = offhand).
pub fn hand_slot(p: &beichen_player::Player, hand: u8) -> usize {
    if hand == 1 { 45 } else { 36 + p.inventory.selected as usize }
}

/// `ItemStack.consume(1)` on the used hand, skipped in creative
/// (`BlockItem.place` / `ItemStack.hurtAndBreak` infinite-materials gate).
pub fn consume_one(server: &mut beichen_state::ServerState, eid: i32, hand: u8) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    if p.gamemode == beichen_player::GAMEMODE_CREATIVE {
        return;
    }
    let slot = hand_slot(p, hand);
    if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
        s.count -= 1;
        if s.count <= 0 {
            p.inventory.slots[slot] = mc_protocol::item::Slot(None);
        }
        p.inventory.dirty.insert(slot);
    }
}

/// Whether the used hand's stack is empty (`ItemStack.isEmpty`).
pub fn held_stack_is_empty(server: &beichen_state::ServerState, eid: i32, hand: u8) -> bool {
    server
        .players().players
        .get(&eid)
        .map(|p| {
            let slot = hand_slot(p, hand);
            p.inventory.slots.get(slot).and_then(|s| s.0.as_ref()).is_none_or(|s| s.is_empty())
        })
        .unwrap_or(true)
}

/// `player.setItemInHand(hand, stack)` — replace the used hand's stack.
pub fn set_hand_stack(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: ItemStack) {
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    let slot = hand_slot(p, hand);
    p.inventory.slots[slot] = if stack.is_empty() {
        mc_protocol::item::Slot(None)
    } else {
        mc_protocol::item::Slot(Some(stack))
    };
    p.inventory.dirty.insert(slot);
}

/// `ItemStack.hurtAndBreak(n)` on the used hand (`AxeItem`/`ShovelItem`/…).
pub fn hurt_hand(server: &mut beichen_state::ServerState, eid: i32, hand: u8, n: i32) {
    let (slot, damageable, max, damage, comps, item_name, item_id) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        if p.gamemode == beichen_player::GAMEMODE_CREATIVE {
            return;
        }
        let slot = hand_slot(p, hand);
        let Some(s) = p.inventory.slots.get(slot).and_then(|s| s.0.as_ref()) else { return };
        let comps = beichen_combat::health::stack_components(&server.core().enchantments, s);
        (
            slot,
            beichen_menu::is_damageable(s),
            beichen_menu::max_damage(s),
            beichen_menu::damage(s),
            comps,
            s.item.name().to_string(),
            s.item.0 as u32,
        )
    };
    if !damageable || max <= 0 {
        return;
    }
    // `ItemStack.hurtAndBreak` (`ItemStack`) runs
    // `processDurabilityChange` first (`EnchantmentHelper`):
    // unbreaking rolls on the level's random source and can cancel the whole
    // point, so a block break only damages an Unbreaking tool sometimes.
    let n = {
        let mut rng = beichen_combat::health::McRand(server.game_rng());
        mc_rules::enchant::process_durability_change(
            &server.core().enchantments,
            &comps,
            n,
            Some(item_id),
            Some(&item_name),
            &mut rng,
        )
    };
    if n <= 0 {
        return;
    }
    // Paper `PlayerItemDamageEvent` on the processed amount
    // (`ItemStack.hurtAndBreak`, `ItemStack`): a cancelled write leaves
    // the stack untouched (the UHC `unbreakable` scenario cancels here).
    if server.listens(beichen_state::hooks::EventKind::ItemDamage) {
        let allowed = {
            let mut g = server.take_game_slot();
            let a = g
                .as_mut()
                .map(|g| g.on_item_damage(server.as_host_ops_mut(), eid, &item_name, n))
                .unwrap_or(true);
            let _ = server.swap_game_slot(g);
            a
        };
        if !allowed {
            return;
        }
    }
    // `ItemStack.hurtAndBreak` (`ItemStack`) → `applyDamage(getDamageValue() +
    // newAmount)`: `ITEM_DURABILITY_CHANGED` fires with the unclamped new damage
    // value before it is written; the break check reads the clamped value (`isBroken`).
    let d = damage + n;
    if crate::advancements::listening(server, eid, mc_advancements::TriggerKind::ItemDurabilityChanged)
        && let Some(stack) = server
            .players().players
            .get(&eid)
            .and_then(|p| p.inventory.slots.get(slot))
            .and_then(|s| s.0.clone())
    {
        crate::advancements::item_durability_changed(server, eid, &stack, d);
    }
    let broke = d >= max;
    {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if broke {
            p.inventory.slots[slot] = mc_protocol::item::Slot(None);
        } else if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
            s.patch
                .set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(d));
            p.inventory.dirty.insert(slot);
        }
    }
    if broke {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            p.equipment_dirty = true;
        }
        // `ItemStack.hurtAndBreak`'s `onBreak` callback →
        // `ServerPlayer.onEquippedItemBroken` → `awardStat(Stats.ITEM_BROKEN.get(item))`
        // (`ServerPlayer`), with the item that broke.
        crate::statistics::award_item_broken(server, eid, &item_name);
        crate::entities::broadcast_entity_event(server, eid, mc_data::entity_event::MAINHAND_BREAK + hand);
    }
}

/// Held stack in `hand` (cloned).
pub fn held_stack(server: &beichen_state::ServerState, eid: i32, hand: u8) -> Option<ItemStack> {
    let p = server.players().players.get(&eid)?;
    p.inventory.slots.get(hand_slot(p, hand))?.0.clone()
}

/// `use_cooldown.seconds` for `item` (patch wins, honoring explicit removal, then defaults).
fn use_cooldown_seconds(stack: &ItemStack) -> Option<f32> {
    if let Some(DataComponent::UseCooldown { seconds, .. }) =
        stack.patch.get(mc_data::components::USE_COOLDOWN)
    {
        return Some(*seconds);
    }
    if stack.patch.removed().contains(&mc_data::components::USE_COOLDOWN) {
        return None;
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:use_cooldown")
        .and_then(|t| t.as_compound()).and_then(|c| c.get("seconds"))
        .and_then(|t| t.as_f64())
        .map(|v| v as f32)
}

/// `ItemCooldowns.addCooldown(group, ticks)` + `ClientboundCooldownPacket`
/// (`ItemCooldowns.onCooldownStarted` — `ServerPlayer` sends the packet).
pub fn add_cooldown(server: &mut beichen_state::ServerState, eid: i32, group: String, ticks: i32) {
    use mc_protocol::packets::play_clientbound_world as wp;
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
    p.item_cooldowns.insert(group.clone(), ticks);
    p.conn.send_shared(wp::Cooldown::ID, cooldown_packet(&group, ticks));
}

/// `ClientboundCooldownPacket(group, ticks)` body: sent when a group starts (`ticks` > 0) and when it ends (`0`),
/// `ServerItemCooldowns.onCooldownStarted`/`onCooldownEnded`.
pub fn cooldown_packet(group: &str, ticks: i32) -> bytes::Bytes {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut body = Vec::with_capacity(16);
    wp::Cooldown {
        group: group.parse().unwrap_or_else(|_| "minecraft:bow".parse().unwrap()),
        duration_ticks: ticks,
    }
    .encode(&mut body);
    bytes::Bytes::from(body)
}

/// `ItemCooldowns.isOnCooldown` for the stack actually held in `hand`
/// (group lookup against that stack's components).
fn stack_on_cooldown(p: &beichen_player::Player, stack: &ItemStack) -> bool {
    let group = cooldown_group_for_stack(p, stack);
    p.item_cooldowns.contains_key(&group)
}

/// `ServerboundUseItemPacket` — right-click without a block hit, and the
/// follow-up the client sends after a `useItemOn` PASS. Vanilla `handleUseItem`:
/// apply the packet's rotation (done by the caller), then `ServerPlayerGameMode.useItem`.
pub fn handle_use_item(server: &mut beichen_state::ServerState, player_id: i32, hand: i32, sequence: i32) {
    crate::blocks::ack_block_changes_up_to(server, player_id, sequence);
    use_item(server, player_id, hand as u8);
}

/// `LivingEntity.swing(hand, …)` for an interaction result that `shouldSwing()`
/// (`ServerGamePacketListenerImpl`). `SUCCESS` is PREDICTED, so
/// the swinger's own client already showed it; `SUCCESS_SERVER` is SERVER_ONLY
/// and is echoed back to the swinger. The animation is
/// `ItemStack.getInteractAnimation()` (`ItemStack`), which is the
/// default `SwingAnimation.DEFAULT` for every branch wired here.
/// `swingAndResetAttackStrength` (`ServerPlayer`) resets the
/// attack-strength ticker only when the swing actually starts.
pub fn interact_swing(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, source: crate::entities::Prediction) {
    let started = beichen_combat::combat::swing_animate(
        server,
        player_id,
        hand,
        mc_rules::spear::AttackAnimation::DEFAULT,
        source != crate::entities::Prediction::Predicted,
    );
    if started && let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.attack_strength_ticks = 0;
    }
}

/// `ServerGamePacketListenerImpl.handleUseItem` swings for an
/// item-use result: `SUCCESS` (PREDICTED) and `SUCCESS_SERVER` (SERVER_ONLY).
/// `CONSUME`, `PASS` and `FAIL` do not swing.
pub fn swing_for_use(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, result: InteractionResult) {
    use crate::entities::Prediction;
    match result {
        InteractionResult::Success => interact_swing(server, player_id, hand, Prediction::Predicted),
        InteractionResult::SuccessServer => interact_swing(server, player_id, hand, Prediction::ServerOnly),
        _ => {}
    }
}

/// `ServerPlayerGameMode.useItem` — the packet-less core behind
/// `handle_use_item`.
pub fn use_item(server: &mut beichen_state::ServerState, player_id: i32, hand: u8) {
    let allowed = server
        .players().players
        .get(&player_id)
        .map(|p| !(p.gamemode == beichen_player::GAMEMODE_SPECTATOR || p.dead))
        .unwrap_or(false);
    if !allowed {
        return;
    }
    let Some(stack) = held_stack(server, player_id, hand) else { return };
    // `PlayerInteractEvent` RIGHT_CLICK_AIR — mode gate (Meetups class
    // selectors / abilities) with the full stack for `custom_data` reads.
    if server.listens(beichen_state::hooks::EventKind::ItemUse) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_item_use(server.as_host_ops_mut(), player_id, &stack, hand))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return;
        }
    }
    let on_cd = server
        .players().players
        .get(&player_id)
        .map(|p| stack_on_cooldown(p, &stack))
        .unwrap_or(true);
    if on_cd {
        return;
    }
    let name = stack.item.name();

    // `FishingRodItem.use` (`FishingRodItem`) — cast when
    // `player.fishing` is null, retrieve (+ rod durability) otherwise.
    if beichen_combat::fishing::rod_use(server, player_id, hand, &stack) {
        // `FishingRodItem.use` returns `SUCCESS` on both the cast and the retrieve branch.
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }

    // `EnderEyeItem.use` (`EnderEyeItem`) — the throw toward the
    // located stronghold (returns CONSUME when nothing is within 100
    // chunks, leaving the eye in hand).
    if stack.item.name() == "minecraft:ender_eye" {
        let result = crate::eye_of_ender::throw_eye(server, player_id, hand, &stack);
        // `EnderEyeItem.use` returns `SUCCESS_SERVER` on the throw, CONSUME otherwise.
        if result == beichen_state::entity_util::InteractionResult::SuccessServer {
            interact_swing(server, player_id, hand, crate::entities::Prediction::ServerOnly);
        }
        return;
    }

    // `PlaceOnWaterBlockItem.use` (`PlaceOnWaterBlockItem`): clip
    // SOURCE_ONLY, then `BlockItem.place` on the cell above the hit.
    if beichen_world::blocks::place::is_place_on_water(name) {
        let result = place_on_water(server, player_id, hand, &stack);
        swing_for_use(server, player_id, hand, result);
        return;
    }
    // `SpawnEggItem.use` (`SpawnEggItem`): an egg on a water or lava source spawns its mob in the fluid.
    if is_spawn_egg(name) {
        let result = spawn_egg_use(server, player_id, hand, &stack);
        swing_for_use(server, player_id, hand, result);
        return;
    }
    // `BucketItem.use` / `SolidBucketItem` (water/lava/powder-snow/mob).
    if buckets::is_bucket_item(name) {
        let result = buckets::use_bucket(server, player_id, hand, stack);
        swing_for_use(server, player_id, hand, result);
        return;
    }

    // `BoatItem.use` (`BoatItem`).
    if is_boat_item(name) {
        if boat_use(server, player_id, hand, &stack) {
            interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        }
        return;
    }

    // `FoodOnAStickItem.use` (`FoodOnAStickItem`): a passenger on a
    // matching `ItemSteerable` (pig/strider) boosts it and damages the rod
    // (`SUCCESS_SERVER`); any other case PASSes.
    if matches!(
        name,
        "minecraft:carrot_on_a_stick" | "minecraft:warped_fungus_on_a_stick"
    ) {
        let result = server.food_on_a_stick_use(player_id, hand)
            .unwrap_or(InteractionResult::Pass);
        swing_for_use(server, player_id, hand, result);
        return;
    }

    // `BottleItem.use` (`BottleItem`): dragon's breath or a water
    // fill, both `SUCCESS`; a miss or a non-water hit PASSes.
    if name == "minecraft:glass_bottle" {
        let result = crate::cauldron::use_bottle(server, player_id, hand);
        swing_for_use(server, player_id, hand, result);
        return;
    }

    // `FireworkRocketItem.use` (`FireworkRocketItem`) — the
    // elytra-boost rocket while `player.isFallFlying()`; PASS otherwise.
    if name == "minecraft:firework_rocket" && firework_use_air(server, player_id, hand, &stack) {
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }

    // `EmptyMapItem.use` (`EmptyMapItem`) — one empty map
    // becomes a fresh `minecraft:filled_map` (`MapItem.create`).
    if name == "minecraft:map" {
        empty_map_use(server, player_id, hand);
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }
    // `FilledMapItem.use` (`MapItem`): SUCCESS — the client shows the held
    // map; the dedicated explorer/treasure map items share the class.
    if crate::maps::render::is_map_item(name) {
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }

    // `KnowledgeBookItem.use` (`KnowledgeBookItem`): consume one,
    // unlock every recipe in the `recipes` component, credit `ITEM_USED`. A
    // book with no recipes FAILs, and an unknown recipe id FAILs *after* the
    // book is consumed — vanilla logs `Invalid recipe: {id}` and returns FAIL,
    // which discards the stack (`ItemStack.consume` already ran on line 39).
    if name == "minecraft:knowledge_book" {
        if knowledge_book_use(server, player_id, hand, &stack) {
            interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        }
        return;
    }

    // `WritableBookItem.use` / `WrittenBookItem.use`
    // (`WritableBookItem`, `WrittenBookItem`) —
    // `player.openItemGui(itemStack, hand)` + `awardStat(ITEM_USED)` (no
    // stats port) → `InteractionResult.SUCCESS`.
    if matches!(name, "minecraft:writable_book" | "minecraft:written_book") {
        crate::book::book_use(server, player_id, hand, &stack);
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }

    // Instant-throw projectile items (`SnowballItem`/`EnderpearlItem`/
    // `ThrowablePotionItem`/`WindChargeItem`/`ExperienceBottleItem`/`Egg`…).
    if projectiles::instant_throw(server, player_id, hand, &stack) {
        // `ServerPlayerGameMode.useItem` (`ServerPlayerGameMode`): an instant use that leaves the player
        // not using an item sends the whole inventory menu (`sendAllDataToRemote`), not one `set_slot` for the hand.
        // `broadcast_full` also clears the dirty slots, so no `set_slot` follows it.
        crate::inventory::broadcast_full(server, player_id);
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }

    // `CrossbowItem.use` (`CrossbowItem`): a charged crossbow
    // fires its loaded projectiles, else the charge starts when ammo is
    // present (FAIL otherwise).
    if name == "minecraft:crossbow" {
        projectiles::crossbow_use(server, player_id, hand, &stack);
        return;
    }

    // Held-use weapons: bow / trident start `use` (72000-tick
    // duration via their `getUseDuration` overrides); completion is the
    // RELEASE_USE_ITEM packet → `projectiles::release_use`.
    if matches!(name, "minecraft:bow" | "minecraft:trident") {
        if name == "minecraft:bow" && !projectiles::has_arrow(server, player_id) {
            return; // `BowItem.use` FAIL without a projectile.
        }
        if name == "minecraft:trident"
            && !projectiles::trident_can_start_using(server, player_id, &stack)
        {
            // `TridentItem.use` FAIL (`TridentItem`): the
            // trident would break, or a riptide trident outside water/rain.
            return;
        }
        health::start_using_item(server, player_id, hand);
        return;
    }

    // `SpyglassItem.use` (`SpyglassItem`): `startUsingInstantly`, the 1200-tick zoom that
    // `USING_ITEM` (and `spyglass_at_*`) read every tick. The use sound and `ITEM_USED` stat have no
    // port system yet.
    if name == "minecraft:spyglass" {
        health::start_using_item(server, player_id, hand);
        return;
    }

    // `BundleItem.use` (`BundleItem`): `player.startUsingItem(hand)`
    // → `InteractionResult.SUCCESS`. The 200-tick use drops one item every
    // other tick past the first 10 (`onUseTick`).
    if beichen_menu::bundle::is_bundle_name(name) {
        health::start_using_item(server, player_id, hand);
        interact_swing(server, player_id, hand, crate::entities::Prediction::Predicted);
        return;
    }
    // `InstrumentItem.use` (`InstrumentItem`): start the toot-horn
    // use, play the instrument sound at `range/16` volume for everyone except
    // the player (their own client plays it), cooldown `use_duration*20`,
    // `ITEM_USED` stat and `GameEvent.INSTRUMENT_PLAY`. An item with no
    // `instrument` component FAILs.
    if name == "minecraft:goat_horn" {
        instrument_use(server, player_id, hand, &stack);
        return;
    }
    // `Item.use` (`Item`): consumable,
    // swappable equipment, blocking, then kinetic weapon. Component-bearing
    // items follow this ordering too; an armour override must not be hidden
    // behind an unrelated shield/weapon component.
    if beichen_menu::has_component_id(&stack, mc_data::components::CONSUMABLE) {
        let item_def = consumables_parse(&stack);
        let (is_creative, needs_food) = {
            let p = server.players().players.get(&player_id).unwrap();
            (p.gamemode == beichen_player::GAMEMODE_CREATIVE, p.food_data.needs_food())
        };
        if mc_rules::consumables::can_consume(&item_def, true, is_creative, needs_food) {
            health::start_using_item(server, player_id, hand);
        }
        return;
    }
    if let Some(result) = swap_with_equipment_slot(server, player_id, hand, &stack) {
        swing_for_use(server, player_id, hand, result);
        return;
    }
    if health::has_blocks_attacks(&stack) {
        health::start_using_item(server, player_id, hand);
        return;
    }
    if beichen_combat::spear::is_kinetic_weapon(&stack) {
        if health::start_using_item(server, player_id, hand) {
            beichen_combat::spear::play_charge_sound(server, player_id, &stack);
        }
    }
}
/// `Equippable.swapWithEquipmentSlot`
/// (`Equippable`).
/// One shared path for every player-wearable equippable, including component overrides.
fn swap_with_equipment_slot(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> Option<InteractionResult> {
    use mc_protocol::item::{DataComponent, Slot};
    let swappable = match beichen_menu::patched_id(stack, mc_data::components::EQUIPPABLE) {
        Some(DataComponent::Equippable(e)) => e.swappable,
        Some(_) => false,
        None => beichen_menu::defaults::equippable(stack.item)
            .and_then(|c| c.get("swappable")).is_none_or(|v| !matches!(v, mc_nbt::Tag::Byte(0))),
    };
    if !beichen_menu::has_component_id(stack, mc_data::components::EQUIPPABLE) || !swappable {
        return None;
    }
    let Some(target) = beichen_menu::equipment_slot_for(stack) else { return Some(InteractionResult::Pass) };
    if !beichen_menu::equippable_allowed_entities(stack) {
        return Some(InteractionResult::Pass);
    }
    let Some(p) = server.players_mut().players.get_mut(&eid) else { return Some(InteractionResult::Pass) };
    let flat = target.flat();
    let creative = p.gamemode == beichen_player::GAMEMODE_CREATIVE;
    let equipped = p.inventory.slots[flat].0.as_ref();
    if equipped.is_some_and(|old| (!creative && beichen_menu::prevented_by_binding(old))
        || beichen_menu::same_item_same_components(old, stack))
    {
        return Some(InteractionResult::Fail);
    }
    let old = p.inventory.slots[flat].0.take();
    let hand_flat = hand_slot(p, hand);
    let mut worn = stack.clone();
    let overflow = if stack.count <= 1 {
        p.inventory.slots[hand_flat] = if let Some(old) = old {
            Slot(Some(old))
        } else if creative {
            Slot(Some(stack.clone()))
        } else {
            Slot(None)
        };
        None
    } else {
        worn.count = 1;
        if !creative {
            if let Some(held) = p.inventory.slots[hand_flat].0.as_mut() {
                held.count -= 1;
            }
        }
        old.and_then(|old| p.inventory.add(old))
    };
    p.inventory.slots[flat] = Slot(Some(worn));
    p.inventory.dirty.insert(flat);
    p.inventory.dirty.insert(hand_flat);
    p.equipment_dirty = true;
    if let Some(overflow) = overflow {
        crate::entities::drop_item_from_player(
            server, eid, overflow, false, false, crate::entities::Prediction::Predicted,
        );
    }
    crate::statistics::award_item_used(server, eid, stack.item.name());
    // Instant item transformations use the same full-state synchronizer as
    // other uses (`ServerPlayerGameMode`), not hand-only packets.
    crate::inventory::broadcast_full(server, eid);
    Some(InteractionResult::Success)
}


/// Parse the *effective* consumable view of a stack: item defaults plus the
/// patch's `food`/`consumable`/`potion_contents`/`suspicious_stew_effects`/
/// `use_remainder` overrides and explicit component removals.
pub fn consumables_parse(stack: &ItemStack) -> mc_rules::consumables::ConsumableItem {
    let mut ci = mc_rules::consumables::item_components(stack.item).clone();
    let removed = stack.patch.removed();
    if let Some(DataComponent::Food { nutrition, saturation, can_always_eat }) =
        stack.patch.get(mc_data::components::FOOD)
    {
        ci.food = Some(mc_rules::consumables::FoodComponent {
            nutrition: *nutrition,
            saturation: *saturation,
            can_always_eat: *can_always_eat,
        });
    } else if removed.contains(&mc_data::components::FOOD) {
        ci.food = None;
    }
    if let Some(DataComponent::Consumable(c)) = stack.patch.get(mc_data::components::CONSUMABLE) {
        ci.consumable = Some(wire_consumable(c));
    } else if removed.contains(&mc_data::components::CONSUMABLE) {
        ci.consumable = None;
    }
    if let Some(DataComponent::PotionContents(pc)) = stack.patch.get(mc_data::components::POTION_CONTENTS) {
        ci.potion_contents = Some(wire_potion_contents(pc));
    } else if removed.contains(&mc_data::components::POTION_CONTENTS) {
        ci.potion_contents = None;
    }
    if let Some(DataComponent::Float(v)) = stack.patch.get(mc_data::components::POTION_DURATION_SCALE) {
        ci.potion_duration_scale = *v;
    } else if removed.contains(&mc_data::components::POTION_DURATION_SCALE) {
        ci.potion_duration_scale = 1.0;
    }
    if let Some(DataComponent::UseCooldown { seconds, cooldown_group }) =
        stack.patch.get(mc_data::components::USE_COOLDOWN)
    {
        ci.use_cooldown_seconds = Some(*seconds);
        let _ = cooldown_group;
    } else if removed.contains(&mc_data::components::USE_COOLDOWN) {
        ci.use_cooldown_seconds = None;
    }
    if let Some(DataComponent::UseRemainder(t)) = stack.patch.get(mc_data::components::USE_REMAINDER) {
        if (t.item as usize) < mc_data::item::Item::count() && t.item > 0 {
            let it = mc_data::item::Item(t.item as u16);
            ci.use_remainder = Some(it.name().to_string());
        }
    } else if removed.contains(&mc_data::components::USE_REMAINDER) {
        ci.use_remainder = None;
    }
    if let Some(DataComponent::Int(v)) = stack.patch.get(mc_data::components::OMINOUS_BOTTLE_AMPLIFIER) {
        ci.ominous_bottle_amplifier = Some(*v);
    } else if removed.contains(&mc_data::components::OMINOUS_BOTTLE_AMPLIFIER) {
        ci.ominous_bottle_amplifier = None;
    }
    if let Some(DataComponent::SuspiciousStewEffects(effects)) =
        stack.patch.get(mc_data::components::SUSPICIOUS_STEW_EFFECTS)
    {
        ci.suspicious_stew_effects = beichen_state::entity_util::wire_suspicious_stew_effects(effects);
    } else if removed.contains(&mc_data::components::SUSPICIOUS_STEW_EFFECTS) {
        ci.suspicious_stew_effects.clear();
    }
    ci
}

/// Wire `protocol::item::Consumable` → rules `Consumable`.
fn wire_consumable(c: &mc_protocol::item::Consumable) -> mc_rules::consumables::Consumable {
    mc_rules::consumables::Consumable {
        consume_seconds: c.consume_seconds,
        animation: use_animation_from_id(c.animation),
        sound: sound_name(&c.sound),
        has_consume_particles: c.has_consume_particles,
        on_consume_effects: c
            .effects
            .iter()
            .filter_map(|e| wire_consume_effect(e))
            .collect(),
    }
}

pub fn wire_consume_effect(e: &mc_protocol::item::ConsumeEffect) -> Option<mc_rules::consumables::ConsumeEffect> {
    use mc_protocol::item::ConsumeEffect as W;
    use mc_rules::consumables::ConsumeEffect as R;
    Some(match e {
        W::ApplyEffects { effects, probability } => R::ApplyEffects {
            effects: effects.iter().filter_map(wire_effect_instance).collect(),
            probability: *probability,
        },
        // `RemoveStatusEffectsConsumeEffect.apply` removes each holder in the set
        // (`RemoveStatusEffectsConsumeEffect`); an empty set removes nothing.
        W::RemoveEffects(set) => R::RemoveEffects { effects: holder_set_names(set) },
        W::ClearAll => R::ClearAllEffects,
        W::TeleportRandomly { diameter, directional_particles } => {
            R::TeleportRandomly { diameter: *diameter, directional_particles: *directional_particles }
        }
        W::PlaySound(s) => R::PlaySound { sound: sound_name(s) },
    })
}

/// Wire `MobEffectInstance` (`effect` = plain `minecraft:mob_effect` entry id
/// — `MobEffect.STREAM_CODEC` = holderRegistry, NO +1) → rules instance.
fn wire_effect_instance(w: &mc_protocol::item::MobEffectInstance) -> Option<mc_rules::effects::MobEffectInstance> {
    let id = w.effect as u16;
    let eff = mc_rules::effects::MobEffect::from_id(id)?;
    Some(mc_rules::effects::MobEffectInstance::with_details(
        eff,
        w.duration,
        w.amplifier,
        w.ambient,
        w.show_particles,
        w.show_icon,
    ))
}

/// Wire `PotionContents` → rules (`potion` = plain `minecraft:potion` entry
/// id). Public for `entities::arrow_hit_entity` (`Arrow.doPostHurtEffects`).
pub fn wire_potion_contents_public(
    pc: &mc_protocol::item::PotionContents,
) -> mc_rules::consumables::PotionContents {
    wire_potion_contents(pc)
}
fn wire_potion_contents(pc: &mc_protocol::item::PotionContents) -> mc_rules::consumables::PotionContents {
    mc_rules::consumables::PotionContents {
        potion: pc.potion.and_then(|id| {
            mc_data::registry::entry_name("minecraft:potion", id).map(|s| s.to_string())
        }),
        custom_color: pc.custom_color,
        custom_effects: pc.custom_effects.iter().filter_map(wire_effect_instance).collect(),
        custom_name: pc.custom_name.clone(),
    }
}

/// `HolderSet` → effect names (direct ids are plain `minecraft:mob_effect`
/// entry ids — `holderSet` wraps `holderRegistry`, no +1; a named tag resolves
/// through `mc_data::tags`).
fn holder_set_names(set: &mc_protocol::item::HolderSet) -> Vec<String> {
    match set {
        mc_protocol::item::HolderSet::Direct(ids) => ids
            .iter()
            .filter_map(|id| mc_data::registry::entry_name("minecraft:mob_effect", *id))
            .map(|s| s.to_string())
            .collect(),
        mc_protocol::item::HolderSet::NamedTag(tag) => {
            // `RegistryCodecs.homogeneousList` — the tag expands to its registry
            // contents; `mc_data::tags::sorted` treats a bare name as
            // `minecraft:<name>`, so both spellings resolve.
            let name = tag.to_string();
            mc_data::tags::sorted("minecraft:mob_effect", &name)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| mc_data::registry::entry_name("minecraft:mob_effect", *id as i32))
                        .map(|s| s.to_string())
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}

/// `ItemUseAnimation` idMapper → `UseAnimation` (id order matches the enum).
fn use_animation_from_id(id: i32) -> mc_rules::consumables::UseAnimation {
    use mc_rules::consumables::UseAnimation as A;
    match id {
        0 => A::None,
        2 => A::Drink,
        3 => A::Block,
        4 => A::Bow,
        5 => A::Trident,
        6 => A::Crossbow,
        7 => A::Spyglass,
        8 => A::TootHorn,
        9 => A::Brush,
        10 => A::Bundle,
        11 => A::Spear,
        _ => A::Eat,
    }
}

fn sound_name(s: &mc_protocol::item::SoundEvent) -> String {
    match s {
        mc_protocol::item::SoundEvent::Reference(id) => {
            mc_data::registry::entry_name("minecraft:sound_event", id - 1)
                .unwrap_or("minecraft:entity.generic.eat")
                .to_string()
        }
        mc_protocol::item::SoundEvent::Direct { name, .. } => name.to_string(),
    }
}

/// `ItemStack.applyAfterUseComponentSideEffects` — `use_remainder` convert +
/// `use_cooldown` apply. `slot` is the flat inventory slot of the just-used
/// stack; `stack` is the post-consume stack (may be empty).
pub fn after_use_side_effects(server: &mut beichen_state::ServerState, eid: i32, slot: usize, before: &ItemStack) {
    // `UseCooldown.apply` — seconds → ticks on the cooldown group.
    if let Some(secs) = use_cooldown_seconds(before) {
        let ticks = mc_rules::consumables::cooldown_ticks(secs);
        let group = {
            let p = server.players().players.get(&eid);
            p.map(|p| cooldown_group_for_stack(p, before))
                .unwrap_or_else(|| before.item.name().to_string())
        };
        add_cooldown(server, eid, group, ticks);
    }
    // `UseRemainder.convertIntoRemainder`: when the used stack ran out, put
    // the remainder item in the slot (or drop into the inventory when the
    // result slot is occupied — `handleExtraItemsCreatedOnUse`).
    let creative = server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false);
    if creative {
        return; // `hasInfiniteMaterials` → no remainder conversion.
    }
    if server.players().players.get(&eid).and_then(|p| p.inventory.slots[slot].0.as_ref())
        .is_some_and(|after| after.count >= before.count)
    {
        return;
    }
    let Some(remainder) = remainder_of(before) else { return };
    let overflow = if let Some(p) = server.players_mut().players.get_mut(&eid) {
        if p.inventory.slots[slot].0.is_none() {
            p.inventory.slots[slot] = mc_protocol::item::Slot(Some(remainder));
            p.inventory.dirty.insert(slot);
            None
        } else {
            p.inventory.add(remainder)
        }
    } else {
        None
    };
    if let Some(overflow) = overflow {
        crate::entities::drop_item_from_player(
            server, eid, overflow, false, false, crate::entities::Prediction::Predicted,
        );
    }
}

pub fn cooldown_group_for_stack(_p: &beichen_player::Player, stack: &ItemStack) -> String {
    if let Some(DataComponent::UseCooldown { cooldown_group, .. }) =
        stack.patch.get(mc_data::components::USE_COOLDOWN)
    {
        return cooldown_group
            .as_ref()
            .map(|g| g.to_string())
            .unwrap_or_else(|| stack.item.name().to_string());
    }
    if stack.patch.removed().contains(&mc_data::components::USE_COOLDOWN) {
        return stack.item.name().to_string();
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:use_cooldown")
        .and_then(|t| t.as_compound())
        .and_then(|c| c.get("cooldown_group"))
        .and_then(|t| t.as_str().map(|s| s.to_string()))
        .unwrap_or_else(|| stack.item.name().to_string())
}

/// `UseRemainder.convertIntoRemainder`
/// (`UseRemainder`): create the
/// complete template, including its count and component patch.
fn remainder_of(stack: &ItemStack) -> Option<ItemStack> {
    if !beichen_menu::has_component_id(stack, mc_data::components::USE_REMAINDER) {
        return None;
    }
    if let Some(DataComponent::UseRemainder(template)) = stack.patch.get(mc_data::components::USE_REMAINDER) {
        return Some(beichen_menu::bundle::template_to_stack(template));
    }
    let tag = beichen_menu::defaults::for_item(stack.item).patch.get("minecraft:use_remainder")?;
    match tag {
        mc_nbt::Tag::Compound(c) => beichen_world::items_nbt::stack_from_nbt(c),
        mc_nbt::Tag::String(id) => Some(ItemStack {
            item: mc_data::item::Item::from_name(id)?, count: 1, patch: Default::default(),
        }),
        _ => None,
    }
}

/// `LivingEntity.completeUsingItem` — `useItem.finishUsingItem` then clear
/// the use state. Consumes one item (survival), applies food/potion/
/// on_consume effects, then `use_remainder`/`use_cooldown` side effects.
pub fn complete_use(server: &mut beichen_state::ServerState, eid: i32) {
    let (stack, hand, slot) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let Some(s) = p.use_item_stack.clone() else { return };
        (s, p.use_item_hand, hand_slot(p, p.use_item_hand))
    };
    let item_def = consumables_parse(&stack);
    let creative = server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false);

    // `PlayerItemConsumeEvent` (`LivingEntity`, Paper
    // `LivingEntity` #35) — fires BEFORE `finishUsingItem`, i.e.
    // before any food/effect applies and before the stack decrements. The
    // stack variant gates custom heads on the custom item-id tag
    // id, not the item name (`stack` is the pre-decrement clone).
    // Cancelled → `cancelUsingItem` + `forceHeldSlot` + health update +
    // `stopUsingItem` (the item stays in hand, nothing is applied).
    if server.listens(beichen_state::hooks::EventKind::ItemConsume) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|g| g.on_item_consume_stack(server.as_host_ops_mut(), eid, &stack))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            beichen_combat::health::stop_using_item(server, eid);
            crate::inventory::force_held_slot(server, eid);
            if let Some(p) = server.players().players.get(&eid) {
                p.sync_health();
            }
            return;
        }
    }

    // `ServerPlayer.completeUsingItem` (`ServerPlayer`) sends
    // `ClientboundEntityEventPacket(this, 9)` over the player's OWN connection
    // only (`connection.send`, not a tracker broadcast — vanilla
    // `LivingEntity.completeUsingItem` sends no event 9 at all, and the
    // nearby-players path never emits one). A tracker broadcast would leak
    // the finisher's status byte to every viewer (e.g. attacker A finishing
    // beef mid-duel completes victim V's concurrent golden-apple `consume()`
    // the moment V's client relays that foreign entity-9). Send to self only.
    // It goes AFTER the `PlayerItemConsumeEvent` cancellation gate: a
    // cancelled consume must not end the client's use animation. Mineflayer's
    // `consume()` resolves on its own entity-status 9, so the ordering (event
    // 9 BEFORE the consume applies) matches vanilla's
    // `connection.send(9)`-then-`super.completeUsingItem` order.
    if let Some(p) = server.players().players.get(&eid) {
        use mc_protocol::packets::play_clientbound_world as wp;
        p.conn.send(wp::EntityEvent::ID, &wp::EntityEvent {
            entity_id: eid,
            event_id: mc_data::entity_event::USE_ITEM_COMPLETE,
        });
    }

    // `BrushItem` keeps `Item.finishUsingItem` (`Item`, returns the stack as it
    // is): a finished brush use neither consumes the brush nor runs the consume
    // effects. The 200-tick use only ends here (`LivingEntity.updateUsingItem`).
    if crate::brushable::is_brush(stack.item.name()) {
        beichen_combat::health::stop_using_item(server, eid);
        return;
    }
    // `Consumable.onConsume` → `CriteriaTriggers.CONSUME_ITEM` (Consumable), the stack as eaten.
    crate::advancements::consumed(server, eid, &stack);
    // `Item.finishUsingItem` (`Item`) returns the stack untouched
    // when the item has no `consumable` component, so EVERY listener below
    // (`FoodProperties`, `PotionContents`, `SuspiciousStewEffects`,
    // `OminousBottleAmplifier`) and the `on_consume_effects` list only run
    // inside this gate. Four 26.2 items ship `food` without `consumable`
    // (pufferfish/salmon/cod/tropical_fish buckets): they must not eat.
    if let Some(cons) = &item_def.consumable {
        beichen_state::replay::actions::item(server, eid, "v8.consume");
        // `Consumable.onConsume` opens with
        // `this.emitParticlesAndSounds(random, user, stack, 16)`
        // (`Consumable`): 16 item particles and the consume sound.
        beichen_combat::consume::emit_particles_and_sounds(
            server,
            eid,
            &stack,
            cons,
            beichen_combat::consume::COMPLETION_PARTICLE_COUNT,
        );
        // `stack.getAllOfType(ConsumableListener.class).forEach(...)`
        // (`Consumable`), in the components' own order: FoodProperties,
        // PotionContents, SuspiciousStewEffects, OminousBottleAmplifier.
        if let Some(food) = &item_def.food {
            // `FoodData.eat` under `FoodLevelChangeEvent` (`FoodData` #1),
            // then the listener's two sounds (`FoodProperties`).
            health::food_eat_event(server, eid, food.nutrition, food.saturation);
            beichen_combat::consume::food_consume_sounds(server, eid, cons);
        }
        if let Some(contents) = &item_def.potion_contents {
            for action in mc_rules::consumables::drink_actions(contents, item_def.potion_duration_scale, false) {
                apply_potion_action(server, eid, action, Some(eid));
            }
        }
        for inst in &item_def.suspicious_stew_effects {
            health::apply_effect(server, eid, inst.clone());
        }
        if let Some(amp) = item_def.ominous_bottle_amplifier {
            // `OminousBottleAmplifier.onConsume`
            // (`OminousBottleAmplifier`):
            // `new MobEffectInstance(BAD_OMEN, 120000, value, false, false, true)`
            // — ambient false, visible **false**, showIcon true. The
            // invisible flag hides the swirl particles and the HUD icon
            // tint's `ambient` bit is separate; only the inventory-icon
            // `showIcon` stays on.
            if let Some(eff) = mc_rules::effects::MobEffect::from_name("minecraft:bad_omen") {
                health::apply_effect(
                    server,
                    eid,
                    mc_rules::effects::MobEffectInstance::with_details(
                        eff, 120_000, amp, false, false, true,
                    ),
                );
            }
        }
        // `this.onConsumeEffects.forEach(action -> action.apply(level, stack, user))`
        // (`Consumable`), each in list order (`consume::PlayerConsumer`).
        let mut target = beichen_combat::consume::PlayerConsumer { server, eid };
        mc_rules::consumables::apply_consume_effects(&cons.on_consume_effects, &mut target);
        // `user.gameEvent(animation == DRINK ? DRINK : EAT)` (`Consumable`).
        let level = server.player_level(eid);
        use beichen_world::LevelAccess as _;
        let event = if cons.animation == mc_rules::consumables::UseAnimation::Drink {
            beichen_world::game_event::GameEvent::DRINK
        } else {
            beichen_world::game_event::GameEvent::EAT
        };
        let at = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
        server.level_ctx(level).game_event(
            event,
            at,
            beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
        );
        crate::statistics::award_item_used(server, eid, stack.item.name());
    }
    // `stack.consume(1, player)` — survival decrement.
    if !creative && item_def.consumable.is_some() {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            if let Some(s) = &mut p.inventory.slots[slot].0 {
                s.count -= 1;
                if s.count <= 0 {
                    p.inventory.slots[slot] = mc_protocol::item::Slot(None);
                }
                p.inventory.dirty.insert(slot);
            }
        }
    }
    let _ = hand;
    // `LivingEntity.completeUsingItem` → `ItemStack.finishUsingItem` →
    // `setItemInHand` (`LivingEntity`) dirties the held slot, and
    // the menu's `broadcastChanges` turns that into a `set_slot` for the client
    // (`AbstractContainerMenu.broadcastChanges`, `AbstractContainerMenu
    // ). Without the flush the eaten stack's new count never reaches the
    // client: the `eat` packet_diff scenario caught it as a missing `set_slot`,
    // and the client keeps drawing the ghost apple of playtest row 5.
    // `broadcast_inventory` diffs against the remotes, so a stack the client
    // already shows costs nothing.
    after_use_side_effects(server, eid, slot, &stack);
    crate::inventory::broadcast_current_menu(server, eid);
    // `LivingEntity.completeUsingItem` ends with `stopUsingItem()`
    // (LivingEntity) — clear the use state or every following
    // tick re-fires `complete_use` and consumes the whole stack.
    beichen_combat::health::stop_using_item(server, eid);
}

/// Apply one `PotionAction` from `drink_actions`/`splash_effect` to a player. Instant damage is credited to `attacker`:
/// a drinker is the attacker of his own potion (`PotionContents.applyToLivingEntity`, `PotionContents`).
pub fn apply_potion_action(server: &mut beichen_state::ServerState, eid: i32, action: mc_rules::consumables::PotionAction, attacker: Option<i32>) {
    use mc_rules::consumables::PotionAction;
    match action {
        PotionAction::Apply(inst) => {
            health::apply_effect(server, eid, inst);
        }
        PotionAction::Instant(outcome) => apply_instant(server, eid, outcome, attacker),
    }
}

/// `InstantOutcome` executor — `heal`/`hurtServer(magic|indirectMagic)`/
/// `foodData.eat`. `attacker` = potion thrower for indirect magic.
pub fn apply_instant(
    server: &mut beichen_state::ServerState,
    eid: i32,
    outcome: mc_rules::effects::InstantOutcome,
    attacker: Option<i32>,
) {
    use mc_rules::effects::InstantOutcome;
    match outcome {
        InstantOutcome::Heal(n) => health::heal_player(server, eid, n as f32),
        InstantOutcome::Damage(n) => {
            health::hurt_player(server, eid, health::mk_simple_source("minecraft:magic"), n as f32, None)
        }
        InstantOutcome::DamageIndirect(n) => {
            let mut src = health::mk_simple_source("minecraft:indirect_magic");
            src.is_direct = Some(false);
            // `damageSources().indirectMagic(source, owner)` (`HealOrHarmMobEffect`): the owner is the causing
            // entity, so a player thrower/drinker makes the source player-caused and `ServerPlayer.hurtServer`'s
            // `canHarmPlayer` gate (`gamerule pvp`, team `friendlyFire`, `health.rs`) applies to the hit.
            src.causing_is_player = attacker.is_some_and(|a| server.players().players.contains_key(&a));
            health::hurt_player_with_attacker(server, eid, src, n as f32, None, attacker);
        }
        InstantOutcome::Eat(n) => {
            // Instant saturation under `FoodLevelChangeEvent` (modifier form:
            // `eat_modifier(n, 1.0)`).
            let sat = mc_rules::food::consts::saturation_by_modifier(n, 1.0);
            health::food_eat_event(server, eid, n, sat);
        }
        InstantOutcome::Nothing => {}
    }
}

/// The effective `instrument` component of a stack: the stack patch's id,
/// honoring explicit removal, else the item default's SNBT name
/// (`minecraft:goat_horn` ships `instrument:"minecraft:ponder_goat_horn"`).
pub fn instrument_of(stack: &ItemStack) -> Option<&'static mc_rules::consumables::Instrument> {
    if let Some(DataComponent::Instrument(id)) = stack.patch.get(mc_data::components::INSTRUMENT) {
        return mc_rules::consumables::instrument_by_id(*id);
    }
    if stack.patch.removed().contains(&mc_data::components::INSTRUMENT) {
        return None;
    }
    beichen_menu::defaults::for_item(stack.item)
        .patch
        .get("minecraft:instrument")
        .and_then(|t| t.as_str())
        .and_then(mc_rules::consumables::instrument_by_name)
}

/// `InstrumentItem.use` (`InstrumentItem`) + `play`.
fn instrument_use(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) {
    let Some(instrument) = instrument_of(stack) else { return };
    // `player.startUsingItem(hand)` — the use duration is the instrument's own
    // `floor(useDuration*20)` (`InstrumentItem.getUseDuration`), which
    // `health::use_duration_ticks` must read; its return value does not gate the
    // sound, cooldown or game event below.
    health::start_using_item(server, eid, hand);
    // `level.playSound(player, player, sound, SoundSource.RECORDS, range/16, 1.0F)` (`InstrumentItem`):
    // the player is both the source entity and the excluded listener (`SoundSource.RECORDS` = 2), so vanilla
    // sends an entity-sourced `ClientboundSoundEntityPacket` that follows the player.
    let pos = server.players().players.get(&eid).map(|p| p.pos).unwrap_or_default();
    entities::broadcast_entity_sound_except(server, eid, eid, instrument.sound_event, SoundSource::Records, instrument.volume(), 1.0);
    // `int durabilityDamage = instrument.durabilityDamage(); if (> 0)
    // itemStack.hurtAndBreak(durabilityDamage, player, hand.asEquipmentSlot())`
    // (`InstrumentItem`). 26.3 added the `durability_damage` field
    // to the `Instrument` record (`Instrument`,
    // `NON_NEGATIVE_INT.optionalFieldOf("durability_damage", 0)`), and no
    // vanilla entry sets it (`data/minecraft/instrument/*.json`), so the wear
    // is a no-op for the vanilla registry; a pack that sets it wears the horn
    // by that amount before the cooldown starts.
    let durability_damage = instrument.durability_damage;
    if durability_damage > 0 {
        hurt_hand(server, eid, hand, durability_damage);
    }
    // `float instrumentCooldown = instrument.useDuration(); if (> 0.0F)
    // player.getCooldowns().addCooldown(itemStack, floor(instrumentCooldown *
    // 20.0F))` (`InstrumentItem`) — 26.3 gates the cooldown on a
    // positive duration where 26.2 always applied it.
    if instrument.use_duration > 0.0 {
        add_cooldown(server, eid, stack.item.name().to_string(), instrument.use_ticks());
    }
    // `player.awardStat(Stats.ITEM_USED)` (`InstrumentItem`): the
    // registry-typed `used` counter (`StatCategory::USED`).
    crate::statistics::award_item_used(server, eid, &stack.item.name().to_string());
    crate::advancements::consumed(server, eid, stack);
    // `level.gameEvent(INSTRUMENT_PLAY, player.position(), Context.of(player))`.
    let level = server.player_level(eid);
    use beichen_world::LevelAccess as _;
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::INSTRUMENT_PLAY,
        pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
}

/// `RELEASE_USE_ITEM` (`ServerboundPlayerActionPacket` action 5) →
/// `Item.releaseUsing` on the using stack; default is `stopUsingItem`.
pub fn handle_release_use_item(server: &mut beichen_state::ServerState, player_id: i32) {
    beichen_state::replay::actions::item(server, player_id, "v8.release");
    let name = server
        .players().players
        .get(&player_id)
        .and_then(|p| p.use_item_stack.as_ref().map(|s| s.item.name().to_string()));
    match name.as_deref() {
        Some("minecraft:bow" | "minecraft:trident") => {
            projectiles::release_use(server, player_id);
        }
        Some("minecraft:crossbow") => {
            // `CrossbowItem.releaseUsing` (`CrossbowItem`) — the
            // charge-release gate; 26.2 shoots on the NEXT `use`.
            projectiles::crossbow_release(server, player_id);
        }
        _ => health::stop_using_item(server, player_id),
    }
}

/// `Item.useOn` dispatch for non-block items (`FlintAndSteelItem`,
/// `AxeItem`, `ShovelItem`, `HoeItem`, `BoneMealItem`, `ShearsItem`,
/// `FireChargeItem`, `HoneycombItem`, `FireworkRocketItem`). Returns the item's `useOn` result
/// unchanged (`ItemStack.useOn`, `ServerPlayerGameMode`). The caller fires
/// `ITEM_USED_ON_BLOCK` on `consumes_action()` results (`ServerPlayerGameMode`) and
/// stops placement on anything but `PASS` / `TRY_WITH_EMPTY_HAND`.
pub fn use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let name = stack.item.name();
    if beichen_world::blocks::place::is_place_on_water(name) {
        // `PlaceOnWaterBlockItem.useOn` PASSes (`PlaceOnWaterBlockItem`).
        return InteractionResult::Pass;
    }
    if name == "minecraft:flint_and_steel" {
        return flint_and_steel_use_on(server, eid, hand, hit, false, stack);
    }
    if name == "minecraft:fire_charge" {
        return flint_and_steel_use_on(server, eid, hand, hit, true, stack);
    }
    if name == "minecraft:ender_eye" {
        return ender_eye_use_on(server, eid, hand, hit);
    }
    // `Item.useOn` (`Item`): the stack's `block_transformer`
    // component is what makes an axe strip/scrape/unwax, a shovel flatten and a
    // hoe till — the tables live in
    // `data/minecraft/block_transformer/{axe,shovel,hoe}.json` since 26.3
    // (`AxeItem`/`ShovelItem`/`HoeItem` are gone; §4 of
    // `docs/26.3-upgrade-diff.md`). Items without the component fall through.
    if mc_data::block_transformer::of_item(stack.item).is_some() {
        return transformer_use_on(server, eid, hand, hit, stack);
    }
    if name == "minecraft:bone_meal" {
        return bone_meal_use_on(server, eid, hand, hit);
    }
    if name == "minecraft:shears" {
        return shears_use_on(server, eid, hand, hit, stack);
    }
    // `BrushItem.useOn` (`BrushItem`): a block hit starts the use;
    // the click is always `CONSUME`.
    if crate::brushable::is_brush(name) {
        crate::brushable::use_on(server, eid, hand);
        return InteractionResult::Consume;
    }
    // `HoneycombItem.useOn` (`HoneycombItem`) — wax the clicked
    // copper block in place; anything else PASSes.
    if name == "minecraft:honeycomb" {
        return honeycomb_use_on(server, eid, hand, hit, stack);
    }
    // `FireworkRocketItem.useOn` (`FireworkRocketItem`) — the
    // rocket spawns at the click location; PASS while fall flying (the
    // follow-up `use` boosts instead).
    if name == "minecraft:firework_rocket" {
        return firework_use_on(server, eid, hand, hit, stack);
    }
    if name == "minecraft:compass" {
        return compass_use_on(server, eid, hand, hit, stack);
    }
    if name == "minecraft:end_crystal" {
        return end_crystal_use_on(server, eid, hand, hit);
    }
    // `ArmorStandItem.useOn` (`ArmorStandItem`).
    if name == "minecraft:armor_stand" {
        return armor_stand_use_on(server, eid, hand, hit, stack);
    }
    if is_spawn_egg(name) {
        return spawn_egg_use_on(server, eid, hand, hit, stack);
    }
    // `MinecartItem.useOn` (`MinecartItem`).
    if is_minecart_item(name) {
        return minecart_use_on(server, eid, hand, hit, stack);
    }
    // `LeadItem.useOn` (`LeadItem`): a clicked fence binds every
    // mob leashed to the player onto a knot at the fence cell.
    // `HangingEntityItem.useOn` — item frames / glow item frames /
    // paintings (`gameplay::hanging`).
    if crate::hanging::FRAME_KINDS.contains(&name) {
        return crate::hanging::hanging_use_on(server, eid, hand, hit, stack);
    }
    // `CushionItem.useOn` (`CushionItem`): the 16 dye-coloured cushions.
    if crate::cushion::cushion_item_color(name).is_some() {
        return crate::cushion::cushion_use_on(server, eid, hand, hit, stack);
    }
    if name == "minecraft:lead" {
        let level = server.player_level(eid);
        return crate::leash::on_lead_use_on(server, eid, level, hit.pos, hand);
    }
    InteractionResult::Pass // `Item.useOn` default PASS (`Item`)
}

/// Spawn-egg item name test — `<entity>_spawn_egg`
/// (`minecraft:zombie_spawn_egg`).
pub fn is_spawn_egg(name: &str) -> bool {
    name.ends_with("_spawn_egg")
}

/// `SpawnEggItem.useOn` (`SpawnEggItem`), the spawner half: a
/// clicked `SpawnerBlockEntity` is retargeted to the egg's entity type
/// (`SpawnerBlockEntity.setEntityId` → `BaseSpawner.setEntityId`,
/// `BaseSpawner`), `level.sendBlockUpdated(pos, state, state,
/// 260)` ships the new `ClientboundBlockEntityDataPacket` so the client's
/// rotating display swaps entity, and one egg is consumed.
///
/// A click on any other block PASSes (vanilla's `else` spawns the mob at
/// the clicked face — not part of M5; the egg is left unconsumed).
fn spawn_egg_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let level = server.player_level(eid);
    let pos = hit.pos;
    // `useOn`'s hoisted type gate (`SpawnEggItem`, 26.2):
    // `type == null || !type.canSpawn(level)` → `InteractionResult.FAIL`
    // (the click is consumed, the egg untouched) before any block branch.
    let Some(entity_type) = spawn_egg_entity_type(stack.item.name()) else {
        return InteractionResult::Fail; // `SpawnEggItem` (type null)
    };
    if !beichen_state::entity_util::entity_can_spawn(
        &entity_type,
        server.difficulty_is_peaceful(),
    ) {
        return InteractionResult::Fail; // `SpawnEggItem` (`canSpawn` false)
    }
    let clicked = server.level(level).world.block_state(pos).block().name();
    if clicked == "minecraft:trial_spawner" {
        // `TrialSpawnerBlockEntity.setEntityId` (`TrialSpawnerBlockEntity`)
        // → `TrialSpawner.overrideEntityToSpawn` (`TrialSpawner`):
        // both configs are replaced by `config.overrideEntity(type)`, the state
        // data resets and the state returns to INACTIVE. 26.3 added the twin
        // `setEntityData` (`TrialSpawnerBlockEntity`,
        // `TrialSpawner.overrideEntityToSpawn(typedData, level)`), which is the
        // creative-op `entity_data` path; the trial spawner's config carries no
        // extra entity keys the port models (only the type filter), so both
        // paths end in the same override here and the op split below covers the
        // plain spawner.
        {
            let world = &mut server.level_mut(level).world;
            world.ensure_trial_spawner(pos);
            if let Some(ts) = world.trial_spawner_mut(pos) {
                ts.override_entity_to_spawn(&entity_type);
            }
        }
        let old = server.level(level).world.block_state(pos);
        let st = beichen_world::blocks::set(old, "trial_spawner_state", "inactive");
        server.set_block(
            level,
            pos,
            st,
            beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
        );
        if let Some(ts) = server.level(level).world.trial_spawner(pos).cloned() {
            server.send_trial_spawner_update_packet( level, pos, &ts);
        }
        consume_one(server, eid, hand);
        return InteractionResult::Success; // `SpawnEggItem` (trial spawner)
    }
    if clicked != "minecraft:spawner" {
        // `BlockPos spawnPos = blockState.getCollisionShape(level, pos).isEmpty() ? pos : pos.relative(clickedFace)`
        // and `spawnMob(type, player, stack, level, spawnPos, true, !pos.equals(spawnPos) && clickedFace == UP)`
        // (`SpawnEggItem`).
        let shape_empty = server.level(level).world.block_state(pos).collision_shape().is_empty();
        let spawn_pos = if shape_empty { pos } else { relative(pos, hit.direction) };
        let moved_up = spawn_pos != pos && hit.direction == 1;
        return spawn_egg_spawn_mob(server, eid, hand, stack, &entity_type, spawn_pos, true, moved_up);
    }
    // `Player player = context.getPlayer(); TypedEntityData<EntityType<?>>
    // entityData = itemStack.get(DataComponents.ENTITY_DATA); if (player != null
    // && entityData != null && level.getServer().getPlayerList().isOp(
    // player.nameAndId())) spawnerHolder.setEntityData(entityData, random); else
    // spawnerHolder.setEntityId(type, random)` (`SpawnEggItem`): a
    // creative op's `entity_data` egg configures the spawner with the whole tag
    // (a charged creeper, a named zombie), everyone else's retargets the type
    // only.
    let entity_data = match stack.patch.get(mc_data::components::ENTITY_DATA) {
        Some(DataComponent::EntityData { tag, .. }) => Some(tag.clone()),
        _ => None,
    };
    let is_op = server
        .players().players
        .get(&eid)
        .map(|p| server.core().ops.level_of(&p.identity.uuid, &p.identity.name) > 0)
        .unwrap_or(false);
    let mut random = server.level(level).world_ticks.random;
    {
        let world = &mut server.level_mut(level).world;
        world.ensure_spawner(pos);
        let Some(s) = world.spawner_mut(pos) else { return InteractionResult::Pass };
        match entity_data.filter(|_| is_op) {
            Some(tag) => s.set_entity_data(&entity_type, &tag, &mut random),
            None => s.set_entity_id(&entity_type, &mut random),
        }
    }
    server.level_mut(level).world_ticks.random = random;
    // `level.sendBlockUpdated(blockpos, blockstate, blockstate, 260)` — the
    // block itself did not change, so only the BE data packet goes out.
    server.send_spawner_update_packet( level, pos);
    // `itemstack.shrink(1)`.
    consume_one(server, eid, hand);
    InteractionResult::Success // `SpawnEggItem`
}

/// The entity type an egg item targets — the item path minus `_spawn_egg`
/// (the vanilla data generator keeps item and entity names in sync; the
/// registry lookup guards against a name that has no entity).
pub fn spawn_egg_entity_type(item_name: &str) -> Option<String> {
    let path = item_name.trim_start_matches("minecraft:").strip_suffix("_spawn_egg")?;
    let full = format!("minecraft:{path}");
    mc_data::registry::protocol_id("minecraft:entity_type", &full).map(|_| full)
}

/// The cell one step from `pos` across the face `direction` (`BlockPos.relative`; `Direction` 3D data values).
fn relative(pos: BlockPos, direction: u8) -> BlockPos {
    match direction {
        0 => BlockPos::new(pos.x, pos.y - 1, pos.z),
        1 => BlockPos::new(pos.x, pos.y + 1, pos.z),
        2 => BlockPos::new(pos.x, pos.y, pos.z - 1),
        3 => BlockPos::new(pos.x, pos.y, pos.z + 1),
        4 => BlockPos::new(pos.x - 1, pos.y, pos.z),
        _ => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

/// `SpawnEggItem.spawnMob` (`SpawnEggItem`): `EntityType.spawn(level, stack, user, spawnPos,
/// SPAWN_ITEM_USE, tryMoveDown, movedUp)`; on success one egg is consumed (not in creative) and `ENTITY_PLACE` is raised
/// at `spawnPos`. The mob is created where `EntityType.create` puts it (`EntityType`): one block up, dropped
/// by `getYOffset` against the block shapes, with a random yaw; then `finalizeSpawn` (reason `SPAWN_ITEM_USE`), the
/// stack's custom name and `entity_data` (`updateCustomEntityTag`, `EntityType`), and `playAmbientSound`.
fn spawn_egg_spawn_mob(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    stack: &ItemStack,
    entity_type: &str,
    spawn_pos: BlockPos,
    try_move_down: bool,
    moved_up: bool,
) -> InteractionResult {
    use beichen_world::LevelAccess as _;
    let level = server.player_level(eid);
    let Some(mut mob) = beichen_player::entity::living::MobData::new(entity_type) else {
        return InteractionResult::Fail; // `type.create` gave null (`SpawnEggItem`)
    };
    server.register_mob_goals( &mut mob);
    let (w, h) = mob.dims();
    let (w, h) = (f64::from(w), f64::from(h));
    let (x, z) = (f64::from(spawn_pos.x) + 0.5, f64::from(spawn_pos.z) + 0.5);
    let feet_y = if try_move_down {
        // `entity.setPos(x + 0.5, y + 1, z + 0.5)`, then `yOff = getYOffset(...)` = `1 + Shapes.collide(Y, box, shapes,
        // movedUp ? -2 : -1)` (`EntityType`): the allowed fall of the box.
        let start_y = f64::from(spawn_pos.y) + 1.0;
        let body = mc_data::math::Aabb::new(x - w / 2.0, start_y, z - w / 2.0, x + w / 2.0, start_y + h, z + w / 2.0);
        let dist = if moved_up { -2.0 } else { -1.0 };
        let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
        let (allowed, _) =
            mc_physics::collide(body, mc_data::math::Vec3::new(0.0, dist, 0.0), 0.0, false, &getter, &[], None);
        start_y + allowed.y
    } else {
        f64::from(spawn_pos.y)
    };
    let yaw = {
        let deg = server.game_rng().next_f32() * 360.0;
        let wrapped = deg.rem_euclid(360.0);
        if wrapped >= 180.0 { wrapped - 360.0 } else { wrapped }
    };
    let center = mc_data::math::Vec3::new(x, feet_y + h / 2.0, z);
    let new_eid = entities::spawn_entity(
        server,
        level,
        beichen_player::entity::store::EntData::Mob(Box::new(mob)),
        center,
        mc_data::math::Vec3::default(),
        yaw,
        0.0,
        None,
    );
    let feet_block = BlockPos::new(x.floor() as i32, feet_y.floor() as i32, z.floor() as i32);
    server.finalize_mob_spawn_at(level, new_eid, feet_block, "spawn_item_use");
    // `applyComponentsFromItemStack` (`EntityType`): the custom name.
    if let Some(DataComponent::Component(name)) = stack.patch.get(mc_data::components::CUSTOM_NAME)
        && let Some(e) = server.entity_of_mut(new_eid)
    {
        e.custom_name = Some(Box::new((**name).clone()));
    }
    // `updateCustomEntityTag` (`EntityType`): the egg's `entity_data` is loaded on the new mob.
    if let Some(DataComponent::EntityData { tag, .. }) = stack.patch.get(mc_data::components::ENTITY_DATA) {
        let tag = tag.clone();
        let _ = server.load_nbt_into_entity( new_eid, &tag);
    }
    // `Entity.spawn` → `mob.playAmbientSound()` (`EntityType`): the same entry point
    // `Mob.baseTick` runs, with every type override (`Breeze`, `Fox`, `Shulker`, `Axolotl`,
    // `AbstractPiglin`) and the `getAmbientSound` state gates — not a stateless table lookup.
    server.play_mob_ambient_sound( new_eid);
    consume_one(server, eid, hand);
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::ENTITY_PLACE,
        spawn_pos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    InteractionResult::Success
}

/// `SpawnEggItem.use` (`SpawnEggItem`): a SOURCE_ONLY ray from the eye; a miss, or a hit on a block that is
/// not water or lava, PASSes. An egg on a source fluid spawns the mob in that fluid cell (`tryMoveDown` false).
fn spawn_egg_use(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> InteractionResult {
    let name = stack.item.name();
    let (pos, y_rot, x_rot, reach, eye_h) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return InteractionResult::Pass };
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.attributes.value("block_interaction_range"),
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let eye = mc_data::math::Vec3::new(pos.x, pos.y + eye_h, pos.z);
    let (dx, dy, dz) = buckets::view_vector(x_rot, y_rot);
    let to = mc_data::math::Vec3::new(eye.x + dx * reach, eye.y + dy * reach, eye.z + dz * reach);
    let level = server.player_level(eid);
    let hit = {
        let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
        mc_physics::clip_blocks(eye, to, &getter, mc_physics::ShapeMode::Outline, mc_physics::FluidMode::SourceOnly)
    };
    let Some(hit) = hit else { return InteractionResult::Pass };
    let Some(entity_type) = spawn_egg_entity_type(name) else { return InteractionResult::Fail };
    if !beichen_state::entity_util::entity_can_spawn(&entity_type, server.difficulty_is_peaceful()) {
        return InteractionResult::Fail;
    }
    let clicked = server.level(level).world.block_state(hit.pos).block().name();
    if clicked != "minecraft:water" && clicked != "minecraft:lava" {
        return InteractionResult::Pass; // `!(level.getBlockState(pos).getBlock() instanceof LiquidBlock)`
    }
    if !crate::adventure::may_use_item_at(server, eid, stack, hit.pos) {
        return InteractionResult::Fail;
    }
    // `SpawnEggItem.use` (SpawnEggItem): `level.mayInteract` refuses a liquid outside the world border.
    if !server.level(level).border.is_within(hit.pos) {
        return InteractionResult::Fail;
    }
    spawn_egg_spawn_mob(server, eid, hand, stack, &entity_type, hit.pos, false, false)
}

/// `EndCrystalItem.useOn` (`EndCrystalItem`): place the crystal on
/// obsidian/bedrock with an empty block above and no entity in the 1x1x2 box,
/// then let the level's fight try to start a respawn
/// (`EnderDragonFight.tryRespawn`, the only `tryRespawn` caller).
fn end_crystal_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
) -> InteractionResult {
    let level = server.player_level(eid);
    let pos = hit.pos;
    let clicked = server.level(level).world.block_state(pos);
    let cn = clicked.block().name();
    if cn != "minecraft:obsidian" && cn != "minecraft:bedrock" {
        // `InteractionResult.FAIL` — the click is still consumed (no block
        // placement of the crystal item).
        return InteractionResult::Fail; // `EndCrystalItem`
    }
    let above = mc_data::math::BlockPos::new(pos.x, pos.y + 1, pos.z);
    if !server.level(level).world.block_state(above).is_air() {
        return InteractionResult::Fail; // `EndCrystalItem`
    }
    let (x, y, z) = (above.x as f64, above.y as f64, above.z as f64);
    // `level.getEntities(null, new AABB(x, y, z, x + 1, y + 2, z + 1))` —
    // any non-player entity or player in the 1x1x2 box blocks the placement.
    let blocked_entity = server.level(level).entities.iter().any(|e| {
        if e.removed {
            return false;
        }
        let (w, h) = e.kind.dims();
        let f = e.feet_pos();
        let (hw, hh) = (w as f64 / 2.0, h as f64);
        f.x + hw > x && f.x - hw < x + 1.0 && f.y + hh > y && f.y < y + 2.0
            && f.z + hw > z && f.z - hw < z + 1.0
    });
    let blocked_player = server.players().players.values().any(|p| {
        p.level == level
            && p.pos.x + 0.3 > x && p.pos.x - 0.3 < x + 1.0
            && p.pos.y + 1.8 > y && p.pos.y < y + 2.0
            && p.pos.z + 0.3 > z && p.pos.z - 0.3 < z + 1.0
    });
    if blocked_entity || blocked_player {
        return InteractionResult::Fail; // `EndCrystalItem`
    }
    // Store `pos` is the physics CENTER: the crystal's feet sit at `above`,
    // and `EntityType.END_CRYSTAL` is 2 tall.
    let center = mc_data::math::Vec3::new(x + 0.5, y + 1.0, z + 0.5);
    let crystal = server.spawn_crystal( level, center, false, None);
    if crystal >= 0 {
        // `crystal.setShowBottom(false)` (`EndCrystalItem`).
        server.crystal_set_show_bottom( crystal, false);
    }
    server.mob_block_event(crate::host::MobBlockEvent::EndFightTryRespawn { level });
    consume_one(server, eid, hand);
    InteractionResult::Success // `EndCrystalItem`
}

/// `EntityType.createDefaultStackConfig` for an armor stand (`EntityType`). The stack's
/// implicit `custom_name` goes onto the entity (`applyComponentsFromItemStack` → `Entity.applyImplicitComponents`),
/// then its `entity_data` (`ENTITY_DATA`) is overlaid by `updateCustomEntityTag` when the tag names the
/// armor stand type (`EntityType`). The overlay covers the armor stand fields the port models
/// (`Invisible`, `Marker`, `NoGravity`, `Small`, `ShowArms`, `NoBasePlate`, `DisabledSlots`, `Health`;
/// `ArmorStand.readAdditionalSaveData`); absent keys keep the entity's value, as the merge does.
/// `ArmorStand` entity data for a fresh stand (`LivingEntity()` health = max, `ArmorStand`): the
/// defaults `ArmorStandItem.useOn` and the armour stand dispense behaviour both start from.
pub fn fresh_armor_stand() -> beichen_player::entity::store::EntData {
    beichen_player::entity::store::EntData::ArmorStand {
            invisible: false,
            marker: false,
            no_gravity: false,
            small: false,
            show_arms: false,
            no_base_plate: false,
            disabled_slots: 0,
            // `LivingEntity()` → `setHealth(getMaxHealth())` (`LivingEntity`).
            health: beichen_player::entity::store::ARMOR_STAND_MAX_HEALTH,
            last_hit: 0,
            equipment: Box::new(std::array::from_fn(|_| beichen_world::items_nbt::empty_stack())),
            // `ArmorStand()` → `ArmorStandPose.DEFAULT` (`ArmorStand`).
            pose: beichen_player::entity::store::ARMOR_STAND_DEFAULT_POSE,
            saved_extras: None,
    }
}

pub fn apply_armor_stand_components(server: &mut beichen_state::ServerState, eid: i32, stack: &ItemStack) {
    use beichen_player::entity::nbt::{get_bool, get_num};
    use beichen_player::entity::store::EntData;
    let custom_name = match stack.patch.get(mc_data::components::CUSTOM_NAME) {
        Some(DataComponent::Component(name)) => Some((**name).clone()),
        _ => None,
    };
    let stand_id = mc_data::registry::protocol_id("minecraft:entity_type", "minecraft:armor_stand");
    let overlay = match stack.patch.get(mc_data::components::ENTITY_DATA) {
        Some(DataComponent::EntityData { entity_type, tag }) if Some(*entity_type) == stand_id => Some(tag.clone()),
        _ => None,
    };
    let Some(e) = server.entity_of_mut(eid) else { return };
    e.custom_name = custom_name.map(Box::new);
    if let (Some(tag), EntData::ArmorStand { invisible, marker, no_gravity, small, show_arms, no_base_plate, disabled_slots, health, .. }) = (overlay, &mut e.data) {
        // `ArmorStand.readAdditionalSaveData` (`ArmorStand`): each key overrides its field when present.
        if let Some(v) = get_bool(&tag, "Invisible") {
            *invisible = v;
        }
        if let Some(v) = get_bool(&tag, "Marker") {
            *marker = v;
        }
        if let Some(v) = get_bool(&tag, "NoGravity") {
            *no_gravity = v;
        }
        if let Some(v) = get_bool(&tag, "Small") {
            *small = v;
        }
        if let Some(v) = get_bool(&tag, "ShowArms") {
            *show_arms = v;
        }
        if let Some(v) = get_bool(&tag, "NoBasePlate") {
            *no_base_plate = v;
        }
        if let Some(v) = get_num(&tag, "DisabledSlots") {
            *disabled_slots = v as i32;
        }
        if let Some(v) = get_num(&tag, "Health") {
            // `LivingEntity.readAdditionalSaveData` clamps to `[0, max]` (`LivingEntity`).
            *health = v.clamp(0.0, beichen_player::entity::store::ARMOR_STAND_MAX_HEALTH as f64) as f32;
        }
    }
}

/// `ArmorStandItem.useOn` (`ArmorStandItem`): place a stand in
/// the placement cell (the clicked cell when replaceable, else the neighbor
/// on the clicked face) when its 0.5 x 1.975 box is free, settled down onto
/// the ground and snapped to the player-facing 45° yaw step. Both `FAIL`
/// branches consume the click without placing
/// anything. The stack's components transfer onto the new stand (`EntityType.createDefaultStackConfig`,
/// `EntityType`) in [`apply_armor_stand_components`].
fn armor_stand_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    use mc_data::math::{Aabb, Vec3};
    let level = server.player_level(eid);
    // `context.getClickedFace() == Direction.DOWN` → `FAIL`.
    if hit.direction == 0 {
        return InteractionResult::Fail; // `ArmorStandItem`
    }
    // `new BlockPlaceContext(context).getClickedPos()` — the replaceable
    // clicked cell, else the neighbor on the clicked face
    // (`BlockPlaceContext.getClickedPos`, same rule as
    // `place::resolve_place_pos`).
    let secondary_use = server.players().players.get(&eid).map(|p| p.input_shift).unwrap_or(false);
    let (cell, _) = beichen_world::blocks::place::resolve_place_pos(
        &mut server.level_ctx(level),
        hit.pos,
        hit.direction,
        stack.item,
        hit.cursor.y,
        secondary_use,
    );
    let (x, y, z) = (cell.x as f64, cell.y as f64, cell.z as f64);
    // `Vec3.atBottomCenterOf(blockPos)` + `EntityTypes.ARMOR_STAND
    // .getDimensions().makeBoundingBox(...)` (`ArmorStandItem`)
    // — the stand's 0.5 x 1.975 box, bottom at the cell floor.
    let box_ = Aabb::new(x + 0.25, y, z + 0.25, x + 0.75, y + 1.975, z + 0.75);
    // `level.noCollision(null, box) && level.getEntities(null, box).isEmpty()`
    // (`ArmorStandItem`).
    if !server.no_collision( level, box_)
        || box_has_entities(server, level, box_)
    {
        return InteractionResult::Fail; // `ArmorStandItem` — the click is consumed
    }
    let player_yaw = server.players().players.get(&eid).map(|p| p.y_rot).unwrap_or(0.0);
    // `EntityTypes.ARMOR_STAND.create(serverLevel, config, blockPos,
    // SPAWN_ITEM_USE, true, true)` (`EntityType`): starts at
    // the cell top (`setPos(x + 0.5, y + 1, z + 0.5)`) and settles via
    // `getYOffset` = `1 + Shapes.collide(Y, box, collisions,
    // -2.0)` — a 2-block downward sweep of the stand's box.
    let standing = Aabb::new(x + 0.25, y + 1.0, z + 0.25, x + 0.75, y + 1.0 + 1.975, z + 0.75);
    let (moved, _) = mc_physics::collide(
        standing,
        Vec3::new(0.0, -2.0, 0.0),
        0.0,
        false,
        &beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world },
        &[],
        None,
    );
    let bottom = y + 1.0 + moved.y;
    // `yRot = Mth.floor((Mth.wrapDegrees(context.getRotation() - 180.0F) +
    // 22.5F) / 45.0F) * 45.0F` (`ArmorStandItem`) — the stand faces
    // the placing player in 45° steps (`snapTo` keeps the settled position,
    // ).
    let mut wrapped = (player_yaw - 180.0) % 360.0;
    if wrapped >= 180.0 {
        wrapped -= 360.0;
    }
    if wrapped < -180.0 {
        wrapped += 360.0;
    }
    let y_rot = ((wrapped + 22.5) / 45.0).floor() * 45.0;
    // The store keeps the CENTER (bottom + 1.975/2).
    let center = Vec3::new(x + 0.5, bottom + 0.9875, z + 0.5);
    let stand = entities::spawn_entity(
        server,
        level,
        fresh_armor_stand(),
        center,
        Vec3::default(),
        y_rot,
        0.0,
        None,
    );
    // `EntityType.createDefaultStackConfig(level, stack, player).accept(entity)` (`ArmorStandItem`,
    // `EntityType`): the stack's implicit components, then its `ENTITY_DATA` overlay.
    apply_armor_stand_components(server, stand, stack);
    // `level.playSound(null, entity.getX(), …, ARMOR_STAND_PLACE, BLOCKS,
    // 0.75F, 0.8F)` (`ArmorStandItem`).
    entities::broadcast_sound(server, level, "minecraft:entity.armor_stand.place", center, SoundSource::Blocks, 0.75, 0.8);
    // `entity.gameEvent(ENTITY_PLACE, context.getPlayer())`
    // (`ArmorStandItem`) — `Entity.gameEvent(event, sourceEntity)`
    // posts at the entity's position with the player as source
    // (`Entity`).
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::ENTITY_PLACE,
        Vec3::new(x + 0.5, bottom, z + 0.5),
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    // `itemStack.shrink(1)` (`ArmorStandItem`) — `shrink`, not
    // `consume`: unconditional (creative pays the stand too).
    if let Some(p) = server.players_mut().players.get_mut(&eid) {
        let slot = hand_slot(p, hand);
        if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
            s.count -= 1;
            if s.count <= 0 {
                p.inventory.slots[slot] = mc_protocol::item::Slot(None);
            }
            p.inventory.dirty.insert(slot);
        }
    }
    InteractionResult::Success // `ArmorStandItem`
}

/// `level.getEntities(null, box)` (`ArmorStandItem`) — some
/// non-removed entity or player overlaps `box_`.
fn box_has_entities(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, box_: mc_data::math::Aabb) -> bool {
    use mc_data::math::Aabb;
    for p in server.players().players.values() {
        if p.level != level || p.dead {
            continue;
        }
        let bb = beichen_player::movement::player_box(p.pose, p.pos);
        if box_.intersects(&bb) {
            return true;
        }
    }
    server.level(level).entities.iter().any(|e| {
        if e.removed {
            return false;
        }
        let (w, h) = e.kind.dims();
        let hw = w as f64 / 2.0;
        let f = e.feet_pos();
        let bb = Aabb::new(f.x - hw, f.y, f.z - hw, f.x + hw, f.y + h as f64, f.z + hw);
        box_.intersects(&bb)
    })
}

/// `CompassItem.useOn` (`CompassItem`): a compass used on a
/// lodestone binds (or re-binds) the `lodestone_tracker` component. A
/// PASS (not a lodestone) falls through to the caller's placement path.
fn compass_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let level = server.player_level(eid);
    let clicked = server.level(level).world.block_state(hit.pos);
    if clicked.block().name() != "minecraft:lodestone" {
        // `super.useOn(context)` — `Item.useOn` PASSes.
        return InteractionResult::Pass; // `Item.useOn` PASS (`CompassItem`)
    }
    // `level.playSound(null, blockPos, LODESTONE_COMPASS_LOCK, PLAYERS, 1, 1)`
    // (`CompassItem`).
    entities::broadcast_sound(
        server,
        level,
        "minecraft:item.lodestone_compass.lock",
        mc_data::math::Vec3::new(
            hit.pos.x as f64 + 0.5,
            hit.pos.y as f64 + 0.5,
            hit.pos.z as f64 + 0.5,
        ),
        SoundSource::Players,
        1.0,
        1.0,
    );
    // `replaceExistingStack = !player.hasInfiniteMaterials() && count == 1`
    // (`CompassItem`): a single compass is re-bound in place, a
    // stack converts one unit into a fresh compass.
    let creative = server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false);
    let dimension = server.level(level).dimension.clone();
    let target = mc_protocol::item::LodestoneTracker {
        target: Some(mc_protocol::item::GlobalPos { dimension, pos: hit.pos }),
        tracked: true,
    };
    if !creative && stack.count == 1 {
        if let Some(p) = server.players_mut().players.get_mut(&eid) {
            let slot = hand_slot(p, hand);
            if let Some(s) = p.inventory.slots.get_mut(slot).and_then(|s| s.0.as_mut()) {
                s.patch
                    .set(mc_data::components::LODESTONE_TRACKER, DataComponent::LodestoneTracker(target));
                p.inventory.dirty.insert(slot);
            }
        }
    } else {
        // `itemStack.transmuteCopy(Items.COMPASS, 1)` keeps the patch
        // (`ItemStack.transmuteCopy`, ItemStack), then
        // `itemStack.consume(1, player)`.
        let Some(compass_item) = mc_data::item::Item::from_name("minecraft:compass") else {
            // Unreachable: the registry always has `minecraft:compass`; refused like the other FAIL exits.
            return InteractionResult::Fail;
        };
        let mut lodestone_compass = ItemStack {
            item: compass_item,
            count: 1,
            patch: stack.patch.clone(),
        };
        lodestone_compass
            .patch
            .set(mc_data::components::LODESTONE_TRACKER, DataComponent::LodestoneTracker(target));
        consume_one(server, eid, hand);
        // `if (!player.getInventory().add(lodestoneCompass)) player.drop(lodestoneCompass, false)`
        // (`CompassItem`).
        let leftover = server
            .players_mut().players
            .get_mut(&eid)
            .and_then(|p| p.inventory.add(lodestone_compass));
        if let Some(leftover) = leftover {
            entities::drop_item_from_player(
                server,
                eid,
                leftover,
                false,
                false,
                entities::Prediction::Predicted,
            );
        }
    }
    InteractionResult::Success // `CompassItem`
}

/// `BundleItem.getUseDuration` (`BundleItem`).
pub const BUNDLE_USE_DURATION: i32 = 200;
/// `BundleItem.TICKS_AFTER_FIRST_THROW` (`BundleItem`).
const BUNDLE_TICKS_AFTER_FIRST_THROW: i32 = 10;
/// `BundleItem.TICKS_BETWEEN_THROWS` (`BundleItem`).
const BUNDLE_TICKS_BETWEEN_THROWS: i32 = 2;

/// Play one bundle sound at the player (`BundleItem`):
/// `Entity.playSound` → `SoundSource.PLAYERS` (`Player.getSoundSource`,
/// `Player`) at the entity position, pitch
/// `0.8F + level.getRandom().nextFloat() * 0.4F` for the insert/remove/drop
/// forms and a flat 1.0 for the failure.
pub fn play_bundle_sound(server: &mut beichen_state::ServerState, eid: i32, sound: beichen_menu::bundle::Sound) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let pos = p.pos;
    let pitch = match sound.pitch() {
        Some(fixed) => fixed,
        None => 0.8 + server.game_rng().next_f32() * 0.4,
    };
    entities::broadcast_sound(server, server.player_level(eid), sound.name(), pos, SoundSource::Players, sound.volume(), pitch);
}

/// `BundleItem.onUseTick` (`BundleItem`): with `ticks_remaining`
/// equal to the 200-tick duration the first item drops at once, then one more
/// every 2 ticks after the first 10.
pub fn bundle_use_tick(server: &mut beichen_state::ServerState, eid: i32, ticks_remaining: i32, duration: i32) {
    let first = ticks_remaining == duration;
    if first || (ticks_remaining < duration - BUNDLE_TICKS_AFTER_FIRST_THROW
        && ticks_remaining % BUNDLE_TICKS_BETWEEN_THROWS == 0)
    {
        drop_bundle_content(server, eid);
    }
}

/// `BundleItem.dropContent` (`BundleItem`): one item out of the
/// hand-held bundle, thrown (`player.drop(stack, true)`), with the bundle
/// drop sound and the `ITEM_USED` stat.
fn drop_bundle_content(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let (hand, stack, hand_flat) = {
        let Some(p) = server.players().players.get(&eid) else { return false };
        let Some(stack) = p.use_item_stack.clone() else { return false };
        (p.use_item_hand, stack, hand_slot(p, p.use_item_hand))
    };
    let Some(contents) = beichen_menu::bundle::contents_of(&stack) else { return false };
    if contents.is_empty() {
        return false;
    }
    // `BundleItem.removeOneItemFromBundle`: remove one, play the
    // remove sound, write the contents back.
    let mut mutable = beichen_menu::bundle::Mutable::new(&contents);
    // `Mutable(contents)` copies the contents' selected index; the port keeps
    // it per flat slot, so seed it here — otherwise the throw always ejects
    // the first entry no matter which one the user scrolled to.
    if let Some(sel) = server
        .players()
        .players
        .get(&eid)
        .and_then(|p| p.inventory.bundle_selected.get(&hand_flat).copied())
    {
        mutable.selected_item = sel;
    }
    let Some(removed) = mutable.remove_one() else { return false };
    play_bundle_sound(server, eid, beichen_menu::bundle::Sound::RemoveOne);
    write_bundle_contents(server, eid, hand, &stack, &mutable);
    // `BundleItem.dropContent` (`BundleItem`): `player.drop(removed,
    // true, Prediction.PREDICTED)` sets `thrownFromHand` (the thrower) and
    // keeps the aimed velocity (`createItemStackToDrop(stack, false, true)`,
    // `LivingEntity`). The bundle stays in hand, so it
    // is not dropped.
    entities::drop_item_from_player(
        server,
        eid,
        removed,
        false,
        true,
        entities::Prediction::Predicted,
    );
    // `playDropContentsSound` + `awardStat(ITEM_USED)`.
    play_bundle_sound(server, eid, beichen_menu::bundle::Sound::DropContents);
    crate::statistics::award(server, eid, "minecraft:used/minecraft:bundle");
    true
}

/// Write a [`beichen_menu::bundle::Mutable`] back onto the use stack and onto
/// the held inventory slot. The bundle stays in hand with the new contents
/// (`BundleItem`); nothing is dropped here.
fn write_bundle_contents(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    _before: &ItemStack,
    contents: &beichen_menu::bundle::Mutable,
) -> Option<()> {
    let items = contents.to_immutable();
    let slot = {
        let p = server.players().players.get(&eid)?;
        hand_slot(p, hand)
    };
    let p = server.players_mut().players.get_mut(&eid)?;
    let stack = p.inventory.slots.get_mut(slot)?.0.as_mut()?;
    beichen_menu::bundle::set_contents(stack, &items);
    let updated = stack.clone();
    let key = slot;
    if contents.selected_item == beichen_menu::bundle::NO_SELECTED_ITEM_INDEX {
        p.inventory.bundle_selected.remove(&key);
    } else {
        p.inventory.bundle_selected.insert(key, contents.selected_item);
    }
    p.inventory.dirty.insert(slot);
    if let Some(s) = p.use_item_stack.as_mut() {
        *s = updated;
    }
    Some(())
}

/// `ServerboundSelectBundleItem` (`ServerGamePacketListenerImpl`)
/// → `AbstractContainerMenu.setSelectedBundleItemIndex` →
/// `BundleItem.toggleSelectedItem`.
pub fn handle_select_bundle_item(server: &mut beichen_state::ServerState, player_id: i32, slot_id: i32, selected: i32) {
    let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
    // Menu-local selection keys name one open menu's local slot (the key
    // mixes the container identity), so a local entry left over from a closed
    // menu can never be read again. Prune those before a fresh selection could
    // collide with a recycled container id.
    let current_local_keys: Vec<usize> = match p.open_menu.as_ref() {
        Some(menu) => menu
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.backing, beichen_menu::Backing::Local(_)))
            .filter_map(|(idx, _)| beichen_menu::click::bundle_key(menu, idx))
            .collect(),
        // Container 0's `InventoryMenu`: result + 2x2 craft grid are locals.
        None => (0..5).map(beichen_menu::click::player_local_bundle_key).collect(),
    };
    p.inventory.bundle_selected.retain(|k, _| {
        !beichen_menu::click::is_local_bundle_key(*k) || current_local_keys.contains(k)
    });
    p.inventory.bundle_pending.retain(|k, _| {
        !beichen_menu::click::is_local_bundle_key(*k) || current_local_keys.contains(k)
    });
    let (key, stack) = if slot_id < 0 {
        (
            beichen_menu::click::CARRIED_KEY,
            p.open_menu
                .as_ref()
                .and_then(|m| m.carried.0.clone())
                .or_else(|| p.inventory.carried.0.clone()),
        )
    } else {
        let idx = slot_id as usize;
        if let Some(menu) = p.open_menu.as_ref() {
            let Some(key) = beichen_menu::click::bundle_key(menu, idx) else { return };
            let stack = match menu.slots[idx].backing {
                beichen_menu::Backing::Inv(flat) => {
                    p.inventory.slots.get(flat).and_then(|s| s.0.clone())
                }
                beichen_menu::Backing::Local(local) => {
                    menu.locals.get(local).and_then(|s| s.0.clone())
                }
            };
            (key, stack)
        } else if idx < 5 {
            // Container 0's `InventoryMenu`: wire slots 0..5 are the result
            // and 2x2 craft grid (`player_menu_with_grid` copies them from
            // `craft_result`/`craft_grid` into the menu's locals).
            let key = beichen_menu::click::player_local_bundle_key(idx);
            let stack = if idx == 0 {
                p.craft_result.0.clone()
            } else {
                p.craft_grid.get(idx - 1).and_then(|s| s.0.clone())
            };
            (key, stack)
        } else {
            (idx, p.inventory.slots.get(idx).and_then(|s| s.0.clone()))
        }
    };
    let Some(stack) = stack else { return };
    let Some(contents) = beichen_menu::bundle::contents_of(&stack) else { return };
    let len = contents.len();
    let next = beichen_menu::bundle::toggle_selected(p.inventory.bundle_selected.get(&key).copied(), len, selected);
    match next {
        Some(sel) => {
            p.inventory.bundle_selected.insert(key, sel);
            p.inventory.bundle_pending.remove(&key);
        }
        None if selected < 0 => {
            // The extraction gesture's deselect: the client sends this `-1`
            // immediately before the extraction click, so the index bridges
            // into `bundle_pending` for that one click instead of being wiped
            // (which made every extraction take the first entry). A deselect
            // no click follows is spent unused at the next click.
            if let Some(sel) = p.inventory.bundle_selected.remove(&key) {
                p.inventory.bundle_pending.insert(key, sel);
            }
        }
        None => {
            p.inventory.bundle_selected.remove(&key);
            p.inventory.bundle_pending.remove(&key);
        }
    }
}

/// `Player.aiStep` → `inventory.tick()` (`Player`) →
/// `Inventory.tick` (`Inventory`): every non-empty main-inventory
/// stack runs `Item.inventoryTick`. `CompassItem.inventoryTick`
/// (`CompassItem`) is the only ported item with an inventory tick.
pub fn tick_inventory_items(server: &mut beichen_state::ServerState, eid: i32) {
    static COMPASS_ITEM: std::sync::LazyLock<Option<mc_data::item::Item>> =
        std::sync::LazyLock::new(|| mc_data::item::Item::from_name("minecraft:compass"));
    let Some(compass) = *COMPASS_ITEM else { return };
    let mut updates: Vec<(usize, mc_protocol::item::LodestoneTracker)> = Vec::new();
    {
        let Some(p) = server.players().players.get(&eid) else { return };
        let lv = server.level(p.level);
        for flat in (0..36)
            .map(beichen_player::Inventory::items_slot)
            .chain(std::iter::once(45))
        {
            let Some(stack) = p.inventory.slots.get(flat).and_then(|s| s.0.as_ref()) else {
                continue;
            };
            if stack.item != compass {
                continue;
            }
            let Some(DataComponent::LodestoneTracker(t)) =
                stack.patch.get(mc_data::components::LODESTONE_TRACKER)
            else {
                continue;
            };
            let ticked = lodestone_tracker_tick(t, &lv.dimension, &lv.world, lv.spec);
            if &ticked != t {
                updates.push((flat, ticked));
            }
        }
    }
    if updates.is_empty() {
        return;
    }
    for (flat, tracker) in updates {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return };
        if let Some(s) = p.inventory.slots.get_mut(flat).and_then(|s| s.0.as_mut()) {
            s.patch
                .set(mc_data::components::LODESTONE_TRACKER, DataComponent::LodestoneTracker(tracker));
            p.inventory.dirty.insert(flat);
        }
    }
}

/// `LodestoneTracker.tick` (`LodestoneTracker`): a tracked
/// target is kept in other dimensions and cleared in the tracked dimension
/// when the position is outside the world or the POI is gone. The port keeps no
/// lodestone POI index, so `existsAtPosition(PoiTypes.LODESTONE, pos)` reads
/// the block — the POI is created/removed with it.
fn lodestone_tracker_tick(
    t: &mc_protocol::item::LodestoneTracker,
    dimension: &mc_protocol::Identifier,
    world: &beichen_world::World,
    spec: beichen_world::dimension::DimensionSpec,
) -> mc_protocol::item::LodestoneTracker {
    if !t.tracked {
        return t.clone();
    }
    let Some(target) = &t.target else {
        return t.clone();
    };
    if &target.dimension != dimension {
        return t.clone();
    }
    // `Level.isInWorldBounds`: build height + the ±30M horizontal border
    // (`Level`).
    let p = target.pos;
    let in_bounds = p.y >= spec.min_y
        && p.y < spec.max_y
        && (-30_000_000..30_000_000).contains(&p.x)
        && (-30_000_000..30_000_000).contains(&p.z);
    if !in_bounds {
        return mc_protocol::item::LodestoneTracker { target: None, tracked: t.tracked };
    }
    let cp = mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4);
    if world.chunk(cp).is_none() {
        return t.clone();
    }
    let is_lodestone = world.block_state(p).block().name() == "minecraft:lodestone";
    if is_lodestone {
        t.clone()
    } else {
        // `new LodestoneTracker(Optional.empty(), true)`.
        mc_protocol::item::LodestoneTracker { target: None, tracked: true }
    }
}

/// `PlaceOnWaterBlockItem.use` (`PlaceOnWaterBlockItem`): clip
/// SOURCE_ONLY, then `useOn` the cell above the hit. `BlockItem.useOn`
/// (`BlockItem`) returns SUCCESS or FAIL. A clip miss still places
/// at the ray's end (`BlockGetter`).
fn place_on_water(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> InteractionResult {
    let (pos, y_rot, x_rot, reach, eye_h) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return InteractionResult::Pass };
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.attributes.value("block_interaction_range"),
            // `getPlayerPOVHitResult` ray origin — pose-aware eye.
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let eye = mc_data::math::Vec3::new(pos.x, pos.y + eye_h, pos.z);
    // `getPlayerPOVHitResult` ray: `getViewVector(1.0F)` = `calculateViewVector` (`Entity`).
    let dir = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
    let to = mc_data::math::Vec3::new(eye.x + dir.x * reach, eye.y + dir.y * reach, eye.z + dir.z * reach);
    let lvl = server.player_level(eid);
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(lvl).world };
    // A hit keeps its cell, face and location. A miss (`BlockGetter`) uses
    // `BlockPos.containing(to)`, `Direction.getApproximateNearest(from - to)` and the
    // ray end as its location.
    let (anchor, face, location, inside) = match mc_physics::clip_blocks(
        eye,
        to,
        &getter,
        mc_physics::ShapeMode::Outline,
        mc_physics::FluidMode::SourceOnly,
    ) {
        Some(hit) => (hit.pos, hit.face, hit.location, hit.inside),
        None => (
            mc_data::math::BlockPos::new(to.x.floor() as i32, to.y.floor() as i32, to.z.floor() as i32),
            mc_physics::Face::approximate_nearest(mc_data::math::Vec3::new(
                eye.x - to.x,
                eye.y - to.y,
                eye.z - to.z,
            )),
            to,
            false,
        ),
    };
    let above = mc_data::math::BlockPos::new(anchor.x, anchor.y + 1, anchor.z);
    // `hitResult.withPosition(above)` (`PlaceOnWaterBlockItem`) keeps the clip's
    // location and face. The cursor is relative to the clicked cell, as on the wire
    // (`BlockPlaceContext.getClickLocation`, `BlockPlaceContext`).
    let cursor = mc_data::math::Vec3::new(
        location.x - above.x as f64,
        location.y - above.y as f64,
        location.z - above.z as f64,
    );
    let placed = crate::blocks::place_block_item(
        server,
        eid,
        hand,
        mc_protocol::BlockHitResult {
            pos: above,
            direction: face.ordinal(),
            cursor,
            inside,
            world_border_hit: false,
        },
        stack,
    );
    if placed {
        InteractionResult::Success
    } else {
        InteractionResult::Fail
    }
}

/// `Item.useOn` → `BlockTransformer.transformBlock`
/// (`Item`, `core/component/BlockTransformer`): the
/// stack's `minecraft:block_transformer` component drives axe strip/scrape/
/// wax-off, shovel flattening and hoe tilling. The tables are data since 26.3
/// (`data/minecraft/block_transformer/{axe,shovel,hoe}.json`, decoded by
/// `mc_data::block_transformer`); `AxeItem`, `ShovelItem` and `HoeItem` are
/// removed classes.
fn transformer_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let Some(transformer) = mc_data::block_transformer::of_item(stack.item) else {
        return InteractionResult::Pass;
    };
    // `playerHasBlockingItemUseIntent` (`BlockTransformer`): main
    // hand + a `blocks_attacks` offhand + not sneaking ⇒ the click guards with
    // the shield, it does not transform.
    if hand == 0 {
        let blocking = server
            .players().players
            .get(&eid)
            .and_then(|p| p.inventory.offhand().0.as_ref())
            .is_some_and(health::has_blocks_attacks);
        let sneaking = server.players().players.get(&eid).map(|p| p.input_shift).unwrap_or(false);
        if blocking && !sneaking {
            return InteractionResult::Pass; // `BlockTransformer`
        }
    }
    let level = server.player_level(eid);
    let pos = hit.pos;
    for data in &transformer.transforms {
        // `!transformData.disallowedFaces().contains(clickedFace)`.
        if data.disallowed_faces.contains(&hit.direction) {
            continue;
        }
        // `blockStateProvider.value().getOptionalState(level, level.getRandom(), pos)`
        //  — `None` means no rule matched, so the next step tries.
        let Some(new_state) = provider_state(server, level, pos, &data.provider) else {
            continue;
        };
        // `updateFromNeighbors ? Block.updateFromNeighbourShapes(...) : newState`
        // .
        let updated = if data.update_from_neighbors {
            update_from_neighbour_shapes(server, level, pos, new_state)
        } else {
            new_state
        };
        // `CriteriaTriggers.ITEM_USED_ON_BLOCK.trigger(serverPlayer, pos, itemInHand)`
        // before the write so the block is still the old one.
        crate::advancements::used_on_block(
            server,
            eid,
            mc_advancements::TriggerKind::ItemUsedOnBlock,
            pos,
            stack,
        );
        let old_state = server.level(level).world.block_state(pos);
        // `transformData.loot.ifPresent(lt -> Block.dropFromBlockInteractLootTable(...))`
        //  — the hoe's rooted-dirt hanging roots.
        if let Some(loot) = &data.loot {
            drop_block_interact_loot(server, level, pos, old_state, hit.direction, stack, eid, loot, data.drop_strategy);
        }
        // `itemInHand.isStackable()` → `consume(consumeOnUse ? 1 : 0, player)`,
        // else `hurtAndBreak(itemDamagePerUse, player, hand.asEquipmentSlot())`
        // .
        if beichen_menu::is_stackable(stack) {
            if data.consume_on_use {
                consume_one(server, eid, hand);
            }
        } else {
            hurt_hand(server, eid, hand, data.item_damage_per_use);
        }
        // `level.setBlock(pos, updatedShape, 11)` — 11 =
        // `UPDATE_ALL | UPDATE_IMMEDIATE`.
        server.set_block(
            level,
            pos,
            updated,
            beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
        );
        // `level.playSound(player, pos, transformData.sound.value(),
        // SoundSource.BLOCKS, 1.0F, 1.0F)`: `Level.playSound` passes the
        // player as the excluded listener.
        let center = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        crate::entities::broadcast_sound_except(server, level, eid, &data.sound, center, SoundSource::Blocks, 1.0, 1.0);
        // `transformData.particle.send(level, player, pos)`.
        send_transform_particle(server, level, eid, data.particle, pos);
        // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(player, updatedShape))`
        // .
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_CHANGE,
            pos,
            beichen_world::game_event::GameEventCtx::of(Some(eid), Some(updated)),
        );
        // `transformType == COPPER_CHEST && old is a copper chest with a
        // non-single TYPE` → the connected half gets the event pair
        // .
        if data.transform_type == mc_data::block_transformer::TransformType::CopperChest
            && old_state.block().name().contains("copper_chest")
            && old_state.property("type").is_some_and(|t| t != "single")
        {
            if let Some(neighbour) = connected_chest_pos(old_state, pos) {
                let neighbour_state = server.level(level).world.block_state(neighbour);
                server.level_ctx(level).game_event_at(
                    beichen_world::game_event::GameEvent::BLOCK_CHANGE,
                    neighbour,
                    beichen_world::game_event::GameEventCtx::of(Some(eid), Some(neighbour_state)),
                );
                send_transform_particle(server, level, eid, data.particle, neighbour);
            }
        }
        return InteractionResult::Success; // `BlockTransformer`
    }
    InteractionResult::Pass // `BlockTransformer`
}

/// `TransformParticle.send` (`BlockTransformer`):
/// `level.levelEvent(player, levelEvent, pos, 0)` — nothing for `none`.
fn send_transform_particle(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    player: i32,
    particle: mc_data::block_transformer::TransformParticle,
    pos: BlockPos,
) {
    if particle == mc_data::block_transformer::TransformParticle::None {
        return;
    }
    server.broadcast_player_level_event_at(level, player, particle.level_event(), pos, 0);
}

/// `BlockStateProvider.getOptionalState` for the provider shapes the
/// transformer data uses (`RuleBasedStateProvider`,
/// `CopyPropertiesProvider`, `SimpleStateProvider`).
fn provider_state(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    p: &mc_data::block_transformer::StateProvider,
) -> Option<mc_data::block::BlockState> {
    use mc_data::block_transformer::StateProvider;
    match p {
        StateProvider::Simple { block, props } => state_of(block, props),
        // `this.source.value().getState(...).withPropertiesOf(level.getBlockState(pos))`
        // (`CopyPropertiesProvider`).
        StateProvider::CopyProperties { block, props } => {
            let base = state_of(block, props)?;
            Some(with_properties_of(server.level(level).world.block_state(pos), base))
        }
        StateProvider::RuleBased { rules, fallback } => {
            for rule in rules {
                if !predicate_test(server, level, pos, &rule.if_true) {
                    continue;
                }
                // `rule.then().value().getOptionalState(level, random, pos)`
                // (`RuleBasedStateProvider`): a nested provider
                // that yields nothing lets the next rule run.
                if let Some(s) = provider_state(server, level, pos, &rule.then) {
                    return Some(s);
                }
            }
            //  — `fallback == null` yields nothing.
            fallback.as_ref().and_then(|f| provider_state(server, level, pos, f))
        }
    }
}

/// A `Simple`/`CopyProperties` source state: the block's default state with the
/// JSON property overrides applied (`BlockState.FULL_CODEC`).
fn state_of(block: &str, props: &[(String, String)]) -> Option<mc_data::block::BlockState> {
    let b = mc_data::block::Block::from_name(block)?;
    let mut state = b.default_state();
    for (k, v) in props {
        state = state.with_property(k, v)?;
    }
    Some(state)
}

/// `Block.withPropertiesOf` (`BlockBehaviour`): copy every
/// property the source block has onto `to`.
fn with_properties_of(from: mc_data::block::BlockState, to: mc_data::block::BlockState) -> mc_data::block::BlockState {
    let mut s = to;
    for key in from.block().record().property_keys {
        if let Some(v) = from.property(key) {
            s = s.with_property(key, v).unwrap_or(s);
        }
    }
    s
}

/// `BlockPredicate.test(level, pos)` for the predicate kinds the transformer
/// data uses (`BlockPredicate`, `StateTestingPredicate`).
fn predicate_test(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    p: &mc_data::block_transformer::BlockPredicate,
) -> bool {
    use mc_data::block_transformer::BlockPredicate;
    match p {
        // `state.is(HolderSet)` (`MatchingBlocksPredicate`).
        BlockPredicate::MatchingBlocks { offset, blocks } => {
            let at = BlockPos::new(pos.x + offset[0], pos.y + offset[1], pos.z + offset[2]);
            let name = server.level(level).world.block_state(at).block().name();
            blocks.iter().any(|b| b == name)
        }
        // `state.is(TagKey)` (`MatchingBlockTagPredicate`).
        BlockPredicate::MatchingBlockTag { offset, tag } => {
            let at = BlockPos::new(pos.x + offset[0], pos.y + offset[1], pos.z + offset[2]);
            server.level(level).world.block_state(at).block().is_in_tag(tag)
        }
        BlockPredicate::AllOf(list) => list.iter().all(|p| predicate_test(server, level, pos, p)),
        BlockPredicate::AnyOf(list) => list.iter().any(|p| predicate_test(server, level, pos, p)),
        BlockPredicate::Not(inner) => !predicate_test(server, level, pos, inner),
    }
}

/// `Block.updateFromNeighbourShapes` (`Block`): `updateShape` for
/// every face in `BlockBehaviour.UPDATE_SHAPE_ORDER`, the cell itself
/// written by the caller. Routed through the world crate's per-block dispatch so
/// the transformer obeys the same shape rules as every other write.
pub fn update_from_neighbour_shapes(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    state: mc_data::block::BlockState,
) -> mc_data::block::BlockState {
    if state.is_air() {
        return state;
    }
    let mut next = state;
    let mut ctx = server.level_ctx(level);
    for d in beichen_world::blocks::dir::UPDATE_SHAPE_ORDER {
        let (dx, dy, dz) = beichen_world::blocks::dir::step(d);
        let neighbour = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let neighbour_state = beichen_world::LevelAccess::get_block(&ctx, neighbour);
        next = beichen_world::blocks::update_shape(&mut ctx, pos, next, d, neighbour, neighbour_state);
    }
    next
}

/// `Block.dropFromBlockInteractLootTable` (`Block`) with the
/// transformer's `dropStrategy` (`BlockTransformer`): the context is
/// `LootContextParamSets.BLOCK_INTERACT` — `BLOCK_STATE` of the *old* state,
/// `ORIGIN` at the block centre, `TOOL` the item used, `INTERACTING_ENTITY` the player.
#[allow(clippy::too_many_arguments)]
fn drop_block_interact_loot(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    pos: BlockPos,
    old_state: mc_data::block::BlockState,
    face: u8,
    tool: &ItemStack,
    player: i32,
    table: &str,
    strategy: mc_data::block_transformer::DropStrategy,
) {
    let drops = crate::blocks::roll_block_interact_loot(server, level, table, pos, old_state, Some(tool), Some(player));
    for stack in drops {
        match strategy {
            // `BlockTransformer.DropStrategy.FROM_MIDDLE` —
            // `Block.popResource(level, pos, stack)`.
            mc_data::block_transformer::DropStrategy::FromMiddle => {
                server.spawn_item_entity_at(level, pos, stack);
            }
            // `BlockTransformer.DropStrategy.CLICKED_FACE` —
            // `Block.popResourceFromFace(level, pos, face, stack)`
            // (`Block`): the stack leaves the clicked face with the
            // same jitter and throw as `popResource`.
            mc_data::block_transformer::DropStrategy::ClickedFace => {
                if !beichen_world::gamerules::get_bool(
                    &server.core().gamerules,
                    beichen_world::gamerules::rules::BLOCK_DROPS,
                ) {
                    continue;
                }
                let (dx, dy, dz) = beichen_world::blocks::dir::step(face);
                let half_width = 0.125; // `EntityTypes.ITEM.getWidth() / 2`
                let half_height = 0.125; // `EntityTypes.ITEM.getHeight() / 2`
                // `popResourceFromFace` (Block) draws its six values from `level.getRandom()` before its
                // empty check, so a count-0 stack spends them too; only a non-empty stack spawns.
                let mut r = server.take_level_random(level);
                let x = pos.x as f64
                    + 0.5
                    + if dx == 0 { r.next_double() * 0.5 - 0.25 } else { dx as f64 * (0.5 + half_width) };
                let y = pos.y as f64
                    + 0.5
                    + if dy == 0 { r.next_double() * 0.5 - 0.25 } else { dy as f64 * (0.5 + half_height) }
                    - half_height;
                let z = pos.z as f64
                    + 0.5
                    + if dz == 0 { r.next_double() * 0.5 - 0.25 } else { dz as f64 * (0.5 + half_width) };
                let vx = if dx == 0 { r.next_double() * 0.2 - 0.1 } else { dx as f64 * 0.1 };
                let vy = if dy == 0 { r.next_double() * 0.1 } else { dy as f64 * 0.1 + 0.1 };
                let vz = if dz == 0 { r.next_double() * 0.2 - 0.1 } else { dz as f64 * 0.1 };
                server.put_level_random(level, r);
                if stack.count > 0 {
                    crate::entities::spawn_item_entity_exact(
                        server,
                        level,
                        mc_data::math::Vec3::new(x, y, z),
                        mc_data::math::Vec3::new(vx, vy, vz),
                        stack,
                    );
                }
            }
        }
    }
}

/// `CampfireBlock.useItemOn`'s douse branch (`CampfireBlock`, 26.3):
/// an item in `minecraft:douses_campfires` (`ItemTags` — the shovels)
/// clicking a LIT campfire fires level event 1009, `douse` (the `BLOCK_CHANGE`
/// game event), writes `lit=false` and wears the item by one. It is the
/// block's `useItemOn`, so it runs before the item's own `useOn`
/// (`ServerPlayerGameMode`) and its `SUCCESS` consumes the click.
/// 26.2 had this inside `ShovelItem.useOn` (`ShovelItem`); 26.3
/// moved it onto the block and restricted it to the tag.
pub(crate) fn douse_campfire_use_item_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> Option<InteractionResult> {
    // `itemStack.is(ItemTags.DOUSES_CAMPFIRES)` (`CampfireBlock`) — the
    // tag lists the shovels (`ItemTags`,
    // `VanillaItemTagsProvider` adds `#minecraft:shovels`), read from
    // the extracted `minecraft:item` tags rather than a name suffix, so a pack
    // that edits the tag is honoured.
    if !mc_data::tags::item_contains("minecraft:douses_campfires", stack.item.0) {
        return None;
    }
    let level = server.player_level(eid);
    let state = server.level(level).world.block_state(hit.pos);
    if state.property("lit") != Some("true") {
        return None;
    }
    // `if (!level.isClientSide()) level.levelEvent(null, 1009, pos, 0)`
    //  — `null` source, so every viewer hears/plays it.
    server.broadcast_level_event_at(level, 1009, hit.pos, 0);
    // `CampfireBlock.douse(player, level, pos, state)` (
    // `CampfireBlock`): the `BLOCK_CHANGE` game event (the
    // client-side particle loop is a client render path).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        hit.pos,
        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(state)),
    );
    // `level.setBlockAndUpdate(pos, state.setValue(LIT, false))` —
    // `setBlockAndUpdate` is flag 3 (`UPDATE_ALL`).
    let doused = beichen_world::blocks::set(state, "lit", "false");
    server.set_block(level, hit.pos, doused, beichen_world::update::flags::UPDATE_ALL);
    // `itemStack.hurtAndBreak(1, player, hand.asEquipmentSlot())`.
    hurt_hand(server, eid, hand, 1);
    Some(InteractionResult::Success) // `CampfireBlock`
}

/// `HoneycombItem.getWaxed` (`HoneycombItem`) — the
/// [`WAXABLES`] lookup; the caller rebuilds the state with
/// `withPropertiesOf`.
pub fn wax_on_name(name: &str) -> Option<&'static str> {
    WAXABLES.iter().find(|(unwaxed, _)| *unwaxed == name).map(|(_, waxed)| *waxed)
}

/// `HoneycombItem.useOn` (`HoneycombItem`): wax the clicked
/// copper block in place — `getWaxed`, `itemInHand.shrink(1)` (the direct
/// shrink, which does NOT skip creative), `setBlock(pos, waxedState, 11)`,
/// `gameEvent(BLOCK_CHANGE)` and the wax-on level event 3003. A
/// `type=left|right` chest also fires the event pair at its connected half
/// . Anything not in [`WAXABLES`] is `InteractionResult.PASS`.
fn honeycomb_use_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: mc_protocol::BlockHitResult, stack: &ItemStack) -> InteractionResult {
    let level = server.player_level(eid);
    let pos = hit.pos;
    let old = server.level(level).world.block_state(pos);
    let Some(waxed) = wax_on_name(old.block().name()) else {
        return InteractionResult::Pass; // `HoneycombItem`
    };
    let Some(nb) = mc_data::block::Block::from_name(waxed) else {
        return InteractionResult::Pass; // `HoneycombItem`
    };
    let partner = connected_chest_pos(old, pos);
    // `HoneycombItem.useOn` → `ITEM_USED_ON_BLOCK.trigger(serverPlayer, pos, itemInHand)` (`HoneycombItem`),
    // before `shrink(1)` and `setBlock`, so the block is still the unwaxed one.
    crate::advancements::used_on_block(server, eid, mc_advancements::TriggerKind::ItemUsedOnBlock, pos, stack);
    // `itemInHand.shrink(1)` (`HoneycombItem`).
    server.shrink_hand( eid, hand as i32, 1);
    // `withPropertiesOf(oldState)` (`HoneycombItem`) then
    // `level.setBlock(pos, waxedState, 11)` (`HoneycombItem`) —
    // 11 = UPDATE_ALL | UPDATE_IMMEDIATE.
    let placed = beichen_world::blocks::place::with_properties_of(old, nb);
    server.set_block(
        level,
        pos,
        placed,
        beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
    );
    // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(player, waxedState))`
    // (`HoneycombItem`).
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(placed)),
    );
    // `level.levelEvent(player, 3003, pos, 0)` (`HoneycombItem`) —
    // wax-on particles.
    server.broadcast_player_level_event_at(level, eid, 3003, pos, 0);
    // `level.playSound(player, pos, HONEYCOMB_WAX_ON, SoundSource.BLOCKS,
    // 1.0F, 1.0F)` (`HoneycombItem`) — new in 26.3; `player` is the
    // excluded listener, so the actor's own client plays it locally.
    crate::entities::broadcast_sound_except(
        server,
        level,
        eid,
        "minecraft:item.honeycomb.wax_on",
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
    if let Some(partner) = partner {
        // `level.gameEvent(BLOCK_CHANGE, neighborPos, Context.of(player,
        // level.getBlockState(neighborPos)))` (`HoneycombItem`).
        let partner_state = server.level(level).world.block_state(partner);
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_CHANGE,
            partner,
            beichen_world::game_event::GameEventCtx::of(Some(eid), Some(partner_state)),
        );
        server.broadcast_player_level_event_at(level, eid, 3003, partner, 0);
        // `level.playSound(player, pos, HONEYCOMB_WAX_ON, SoundSource.BLOCKS,
        // 1.0F, 1.0F)` (`HoneycombItem`) — vanilla plays it at `pos`,
        // not at the partner cell; ported as written.
        crate::entities::broadcast_sound_except(
            server,
            level,
            eid,
            "minecraft:item.honeycomb.wax_on",
            mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
    }
    InteractionResult::Success // `HoneycombItem`
}

/// `ChestBlock.getConnectedDirection` + `getConnectedBlockPos`
/// (`ChestBlock`) — the other half of a `type=left|right`
/// chest (`left` = `facing.getClockWise()`, `right` =
/// `getCounterClockWise()`); `single` and non-chest states have none.
fn connected_chest_pos(state: mc_data::block::BlockState, pos: BlockPos) -> Option<BlockPos> {
    let ty = state.property("type")?;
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
    Some(BlockPos::new(pos.x + dx, pos.y, pos.z + dz))
}

/// `FireworkRocketItem.useOn` (`FireworkRocketItem`): a
/// fall-flying player PASSes ( — the click falls through to `use`,
/// which boosts); otherwise spawn the rocket at the click location offset
/// `clickedFace * 0.15` (`ROCKET_PLACEMENT_OFFSET`) and
/// `itemStack.shrink(1)` (the direct shrink — no creative skip).
fn firework_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    let level = server.player_level(eid);
    let flying = server
        .players().players
        .get(&eid)
        .map(|p| p.pose == beichen_player::pose::FALL_FLYING)
        .unwrap_or(true);
    if flying {
        return InteractionResult::Pass; // `FireworkRocketItem`
    }
    // `context.getClickLocation()` = the precise hit vector
    // (`BlockHitResult.getLocation` = blockPos + cursor) offset by
    // `direction.step * 0.15` (`FireworkRocketItem`).
    let (dx, dy, dz) = beichen_world::blocks::dir::step(hit.direction);
    let pos = mc_data::math::Vec3::new(
        hit.pos.x as f64 + hit.cursor.x + dx as f64 * 0.15,
        hit.pos.y as f64 + hit.cursor.y + dy as f64 * 0.15,
        hit.pos.z as f64 + hit.cursor.z + dz as f64 * 0.15,
    );
    crate::entities::spawn_firework(server, level, pos, Some(eid), None, stack);
    server.shrink_hand( eid, hand as i32, 1);
    InteractionResult::Success // `FireworkRocketItem`
}

/// `FireworkRocketItem.use` (`FireworkRocketItem`): while
/// `player.isFallFlying()`, `player.dropAllLeashConnections(null)`
/// (`Entity`) + the LEAD_BREAK sound, the
/// attached boost rocket (`new FireworkRocketEntity(level, itemStack,
/// player)`) and `itemStack.consume(1, player)`.
/// Otherwise `InteractionResult.PASS` — the caller keeps
/// dispatching.
fn firework_use_air(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> bool {
    let level = server.player_level(eid);
    let (flying, pos) = match server.players().players.get(&eid) {
        Some(p) => (p.pose == beichen_player::pose::FALL_FLYING, p.pos),
        None => return true,
    };
    if !flying {
        return false;
    }
    // `Entity.dropAllLeashConnections(null)`: every mob leashed to the
    // player lets go (`Leashable.dropLeash()` drops the lead).
    let leashed = crate::leash::leashable_leashed_to(server, eid);
    let dropped = !leashed.is_empty();
    for e in leashed {
        crate::leash::drop_leash(server, e, true);
    }
    if dropped {
        // `level.playSound(null, player, LEAD_BREAK, NEUTRAL, 1.0F, 1.0F)`
        // (`FireworkRocketItem`).
        crate::entities::broadcast_sound(server, level, "minecraft:item.lead.break", pos, SoundSource::Neutral, 1.0, 1.0);
    }
    crate::entities::spawn_firework(server, level, pos, Some(eid), Some(eid), stack);
    // `itemStack.consume(1, player)` — skips creative.
    consume_one(server, eid, hand);
    true
}

/// `EmptyMapItem.use` (`EmptyMapItem`):
/// `itemStack.consume(1, player)` (creative-skip), the
/// cartography-take result sound (
/// `SoundEvents.UI_CARTOGRAPHY_TABLE_TAKE_RESULT`), then
/// `MapItem.create(serverLevel, player.getBlockX(), player.getBlockZ(),
/// (byte)0, true, false)` (`MapItem`) — the fresh
/// `filled_map` replaces the emptied hand
/// (`SUCCESS.heldItemTransformedTo`) or goes to the inventory
/// and drops on overflow (`Player.drop`'s pickup delay 40).
/// `awardStat` is not modelled (no stats).
/// `KnowledgeBookItem.use` (`KnowledgeBookItem`). Returns true on
/// `SUCCESS`, the only result that swings; FAIL returns false.
fn knowledge_book_use(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> bool {
    // `List<ResourceKey<Recipe<?>>> recipeIds = itemStack.getOrDefault(
    // DataComponents.RECIPES, List.of()); itemStack.consume(1, player);`
    //  — the consume happens BEFORE the empty check, so a bare
    // knowledge book is eaten and reports FAIL.
    let recipes: Vec<String> = match stack.patch.get(mc_data::components::RECIPES) {
        Some(DataComponent::Recipes(ids)) => ids.clone(),
        _ => Vec::new(),
    };
    consume_one(server, eid, hand);
    if recipes.is_empty() {
        return false;
    }
    // `recipeManager.byKey(recipeId)` for every id; the first unknown one logs
    // and returns FAIL. Vanilla resolves recipes from its own
    // manager, so "known" here is the port's recipe table
    // (`beichen_menu::recipebook::recipe_by_id`).
    let mut known: Vec<String> = Vec::with_capacity(recipes.len());
    for id in &recipes {
        if beichen_menu::recipebook::recipe_by_id(id).is_none() {
            // `LOGGER.error("Invalid recipe: {}", recipeId)`.
            tracing::warn!("knowledge_book: invalid recipe {id}");
            return false;
        }
        known.push(id.clone());
    }
    // `player.awardRecipes(recipes)` — the `ServerRecipeBook` unlock
    // path (`unlock_recipes`), which also raises `recipe_unlocked`.
    crate::advancements::award_recipes(server, eid, &known);
    // `player.awardStat(Stats.ITEM_USED.get(this))`.
    crate::statistics::award_item_used(server, eid, "minecraft:knowledge_book");
    true
}

fn empty_map_use(server: &mut beichen_state::ServerState, eid: i32, hand: u8) {
    let level = server.player_level(eid);
    let (x, z, pos) = match server.players().players.get(&eid) {
        Some(p) => (p.pos.x.floor() as i32, p.pos.z.floor() as i32, p.pos),
        None => return,
    };
    // `itemStack.consume(1, player)` (`EmptyMapItem`).
    consume_one(server, eid, hand);
    // `serverLevel.playSound(null, player, UI_CARTOGRAPHY_TABLE_TAKE_RESULT,
    // player.getSoundSource(), 1.0F, 1.0F)` — PLAYERS source.
    crate::entities::broadcast_sound(
        server,
        level,
        "minecraft:ui.cartography_table.take_result",
        pos,
        SoundSource::Players,
        1.0,
        1.0,
    );
    let id = crate::maps::create(server, level, x as f64, z as f64, 0, true, false);
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    patch.set(mc_data::components::MAP_ID, mc_protocol::item::DataComponent::MapId(id));
    let map = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:filled_map")
            .unwrap_or(mc_data::item::Item::AIR),
        count: 1,
        patch,
    };
    if held_stack_is_empty(server, eid, hand) {
        // `if (itemStack.isEmpty()) SUCCESS.heldItemTransformedTo(map)`
        //  — the hand slot becomes the map.
        set_hand_stack(server, eid, hand, map);
        return;
    }
    // `if (!player.getInventory().add(map.copy())) player.drop(map, false)`
    // .
    let leftover = server
        .players_mut().players
        .get_mut(&eid)
        .and_then(|p| p.inventory.add(map.clone()));
    if leftover.is_some() {
        crate::entities::drop_item(server, eid, map, false, 40);
    }
}

/// `BoneMealItem.useOn` (`BoneMealItem`): `growCrop` on the
/// clicked cell first, else `growWaterPlant` on the cell before a sturdy
/// clicked face. Either success consumes one and fires `levelEvent(1505,
/// …, 15)` (`ITEM_INTERACT_FINISH` vibrations have no pipeline).
fn bone_meal_use_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: mc_protocol::BlockHitResult) -> InteractionResult {
    let level = server.player_level(eid);
    if crate::bonemeal::grow_crop(server, level, hit.pos) {
        server.broadcast_level_event_at(level, 1505, hit.pos, 15);
        consume_one(server, eid, hand);
        return InteractionResult::SuccessServer; // `BoneMealItem`
    }
    // `growWaterPlant(stack, level, pos.relative(face), face)` — only when
    // the clicked face is sturdy (`BoneMealItem`).
    if beichen_world::blocks::sturdy(&server.level_ctx(level), hit.pos, hit.direction) {
        let (dx, dy, dz) = match hit.direction {
            0 => (0, -1, 0),
            1 => (0, 1, 0),
            2 => (0, 0, -1),
            3 => (0, 0, 1),
            4 => (-1, 0, 0),
            _ => (1, 0, 0),
        };
        let rel = BlockPos::new(hit.pos.x + dx, hit.pos.y + dy, hit.pos.z + dz);
        if crate::bonemeal::grow_water_plant(server, level, rel, Some(hit.direction)) {
            server.broadcast_level_event_at(level, 1505, rel, 15);
            consume_one(server, eid, hand);
            return InteractionResult::Success; // `BoneMealItem`
        }
    }
    InteractionResult::Pass // `BoneMealItem`
}

fn shears_use_on(server: &mut beichen_state::ServerState, eid: i32, hand: u8, hit: mc_protocol::BlockHitResult, stack: &ItemStack) -> InteractionResult {
    let level = server.player_level(eid);
    // `ShearsItem.useOn` (`ShearsItem`): growing-plant heads.
    // Pumpkin carve is `PumpkinBlock.useItemOn` (block pass). Shears on a full beehive are the
    // block pass (`BeehiveBlock.useItemOn`, `blocks.rs` → `beehive::use_beehive`), which runs before
    // this item `useOn`, so the hive harvest never reaches here.
    let state = server.level(level).world.block_state(hit.pos);
    let name = state.block().name();
    let age: Option<u32> = state.property("age").and_then(|v| v.parse().ok());
    let is_head = matches!(
        name,
        "minecraft:kelp"
            | "minecraft:twisting_vines"
            | "minecraft:weeping_vines"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
    );
    if !is_head {
        return InteractionResult::Pass; // not a growing-plant head: `super.useOn` PASS (`ShearsItem`)
    }
    if age == Some(25) {
        return InteractionResult::Pass; // not a max-age head: `super.useOn` PASS (`ShearsItem`)
    }
    if let Some(maxed) = state.with_property("age", "25") {
        // `ShearsItem.useOn` → `ITEM_USED_ON_BLOCK.trigger(serverPlayer, pos, itemInHand)` (`ShearsItem`),
        // before `setBlockAndUpdate`.
        crate::advancements::used_on_block(server, eid, mc_advancements::TriggerKind::ItemUsedOnBlock, hit.pos, stack);
        server.set_block(level, hit.pos, maxed, beichen_world::update::flags::UPDATE_ALL);
        crate::entities::broadcast_sound(
            server,
            level,
            "minecraft:block.growing_plant.crop",
            mc_data::math::Vec3::new(hit.pos.x as f64 + 0.5, hit.pos.y as f64 + 0.5, hit.pos.z as f64 + 0.5),
            SoundSource::Blocks,
            1.0,
            1.0,
        );
        // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(context.getPlayer(),
        // newState))` (`ShearsItem`).
        server.level_ctx(level).game_event_at(
            beichen_world::game_event::GameEvent::BLOCK_CHANGE,
            hit.pos,
            beichen_world::game_event::GameEventCtx::of(Some(eid), Some(maxed)),
        );
        hurt_hand(server, eid, hand, 1);
        return InteractionResult::Success; // `ShearsItem`
    }
    InteractionResult::Pass
}

/// `EnderEyeItem.useOn` (`EnderEyeItem`): insert an eye into an
/// `end_portal_frame`, then — when the 5x5 frame pattern completes — fill the
/// 3x3 interior with `end_portal` blocks and fire the global level event.
pub fn ender_eye_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
) -> InteractionResult {
    let level = server.player_level(eid);
    let pos = hit.pos;
    let state = server.level(level).world.block_state(pos);
    if state.block().name() != "minecraft:end_portal_frame"
        || state.property("eye") == Some("true")
    {
        return InteractionResult::Pass; // block placement still runs
    }
    let with_eye = beichen_world::blocks::set(state, "eye", "true");
    // `Block.pushEntitiesUp` — the frame's collision shape does not change
    // with `eye`, so there is nothing to push.
    server.set_block(level, pos, with_eye, beichen_world::update::flags::UPDATE_CLIENTS);
    server.broadcast_level_event_at(level, 1503, pos, 0);
    consume_one(server, eid, hand);
    // `EndPortalFrameBlock.getOrCreatePortalShape().find(level, pos)`.
    if let Some(origin) = end_portal_pattern_find(server, level, pos) {
        // `match.getFrontTopLeft().offset(-3, 0, -3)` — the 3x3 interior.
        let corner = BlockPos::new(origin.x - 3, origin.y, origin.z - 3);
        let end_portal = mc_data::block::Block::from_name("minecraft:end_portal")
            .expect("end_portal registered")
            .default_state();
        for dx in 0..3 {
            for dz in 0..3 {
                let p = BlockPos::new(corner.x + dx, corner.y, corner.z + dz);
                server.destroy_block(level, p, true, None);
                server.set_block(level, p, end_portal, beichen_world::update::flags::UPDATE_CLIENTS);
            }
        }
        // `level.globalLevelEvent(1038, blockPos.offset(1, 0, 1), 0)`.
        server.broadcast_global_level_event_at(
            level,
            1038,
            BlockPos::new(corner.x + 1, corner.y, corner.z + 1),
            0,
        );
    }
    InteractionResult::Success
}

/// The `EndPortalFrameBlock` 5x5 eye-frame pattern
/// (`EndPortalFrameBlock`): `?vvv?` / `>???<` x3 / `?^^^?`, with
/// `v`=frame+facing NORTH+eye, `>`=WEST, `<`=EAST, `^`=SOUTH, `?`=any state.
const END_PORTAL_ROWS: [&str; 5] = ["?vvv?", ">???<", ">???<", ">???<", "?^^^?"];

/// `BlockPattern.find(level, pos)` (`BlockPattern`) for the end
/// portal frame pattern: try every `testPos` in the 5x5x5 cube at `pos`, in
/// every valid `(forwards, up)` orientation, and return the matched
/// `frontTopLeft` origin (the pattern cell (0,0)).
fn end_portal_pattern_find(server: &beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos) -> Option<BlockPos> {
    let dirs = beichen_world::blocks::dir::ALL;
    for dx in 0..5 {
        for dy in 0..5 {
            for dz in 0..5 {
                let test = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                for &forwards in &dirs {
                    for &up in &dirs {
                        if up == forwards || up == beichen_world::blocks::dir::opposite(forwards) {
                            continue;
                        }
                        if end_portal_pattern_matches(server, level, test, forwards, up) {
                            return Some(test);
                        }
                    }
                }
            }
        }
    }
    None
}

/// `BlockPattern.matches(origin, forwards, up)` restricted to the end portal
/// frame pattern (`width` 5, `height` 5, `depth` 1).
fn end_portal_pattern_matches(
    server: &beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    origin: BlockPos,
    forwards: u8,
    up: u8,
) -> bool {
    let f = beichen_world::blocks::dir::step(forwards);
    let u = beichen_world::blocks::dir::step(up);
    // `Vec3i.cross(forwards, up)` — `BlockPattern.translateAndRotate`.
    let right = (
        f.1 * u.2 - f.2 * u.1,
        f.2 * u.0 - f.0 * u.2,
        f.0 * u.1 - f.1 * u.0,
    );
    for x in 0..5 {
        for y in 0..5 {
            // depth = 1 → the `forwards` index is always 0.
            let p = BlockPos::new(
                origin.x + u.0 * -y + right.0 * x,
                origin.y + u.1 * -y + right.1 * x,
                origin.z + u.2 * -y + right.2 * x,
            );
            let expect = END_PORTAL_ROWS[y as usize].as_bytes()[x as usize] as char;
            let state = server.level(level).world.block_state(p);
            let ok = match expect {
                '?' => true,
                'v' | '^' | '<' | '>' => {
                    let want = match expect {
                        'v' => "north",
                        '^' => "south",
                        '<' => "east",
                        _ => "west",
                    };
                    state.block().name() == "minecraft:end_portal_frame"
                        && state.property("eye") == Some("true")
                        && state.property("facing") == Some(want)
                }
                _ => false,
            };
            if !ok {
                return false;
            }
        }
    }
    true
}

/// `FlintAndSteelItem.useOn` / `FireChargeItem.useOn`: light campfire/candle
/// or place fire on the adjacent cell (`FlintAndSteelItem`).
pub fn flint_and_steel_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    fire_charge: bool,
    stack: &ItemStack,
) -> InteractionResult {
    let level = server.player_level(eid);
    let pos = hit.pos;
    let state = server.level(level).world.block_state(pos);
    let name = state.block().name();
    let can_light = (name.contains("campfire") || name.contains("candle"))
        && state.property("lit") == Some("false")
        && state.property("waterlogged") != Some("true");
    if can_light {
        server.set_block(
            level,
            pos,
            beichen_world::blocks::set(state, "lit", "true"),
            beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
        );
        let snd = if fire_charge { "minecraft:item.firecharge.use" } else { "minecraft:item.flintandsteel.use" };
        let at = mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5);
        if fire_charge {
            crate::entities::broadcast_sound(server, level, snd, at, SoundSource::Blocks, 1.0, 1.0);
        } else {
            crate::entities::broadcast_sound_except(server, level, eid, snd, at, SoundSource::Blocks, 1.0, 1.0);
        }
        if fire_charge {
            consume_one(server, eid, hand);
        } else {
            hurt_hand(server, eid, hand, 1);
        }
        return InteractionResult::Success; // `FlintAndSteelItem`
    }
    let rel = beichen_world::blocks::connect::offset(pos, hit.direction);
    if !server.level(level).world.block_state(rel).is_air() {
        return InteractionResult::Fail; // `FlintAndSteelItem` FAIL (still consumes the click)
    }
    let fire = beichen_world::fire::state_for_position(&mut server.level_ctx(level), rel);
    let can_place_fire = !fire.is_air()
        && (beichen_world::blocks::can_survive_state(&mut server.level_ctx(level), fire, rel)
            || beichen_world::portal::can_light_portal(&server.level_ctx(level), rel));
    if !can_place_fire {
        return InteractionResult::Fail;
    }
    let snd = if fire_charge { "minecraft:item.firecharge.use" } else { "minecraft:item.flintandsteel.use" };
    let at = mc_data::math::Vec3::new(rel.x as f64 + 0.5, rel.y as f64 + 0.5, rel.z as f64 + 0.5);
    // `FlintAndSteelItem`: `level.playSound(player, …)` — the lighter does not hear its own
    // flint. A fire charge (`FireChargeItem`) plays to everyone.
    if fire_charge {
        crate::entities::broadcast_sound(server, level, snd, at, SoundSource::Blocks, 1.0, 1.0);
    } else {
        crate::entities::broadcast_sound_except(server, level, eid, snd, at, SoundSource::Blocks, 1.0, 1.0);
    }
    server.set_block(level, rel, fire, beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE);
    // `FlintAndSteelItem.useOn` → `PLACED_BLOCK.trigger(serverPlayer, relativePos, itemStack)` (`FlintAndSteelItem`);
    // The SUCCESS (`FlintAndSteelItem`/) fires `ITEM_USED_ON_BLOCK` at the clicked cell from `blocks.rs` (`ServerPlayerGameMode`).
    if !fire_charge {
        crate::advancements::used_on_block(server, eid, mc_advancements::TriggerKind::PlacedBlock, rel, stack);
    }
    if fire_charge {
        consume_one(server, eid, hand);
    } else {
        hurt_hand(server, eid, hand, 1);
    }
    InteractionResult::Success
}

// ---------------------------------------------------------------------------
// Vehicles: `BoatItem.use` + `MinecartItem.useOn`
// ---------------------------------------------------------------------------

/// `BoatItem` item-name test (`<wood>_boat`, `<wood>_chest_boat`,
/// `bamboo_raft`, `bamboo_chest_raft`) — the item name equals the boat
/// entity type name for every wood variant.
pub fn is_boat_item(name: &str) -> bool {
    let p = name.strip_prefix("minecraft:").unwrap_or(name);
    (p.ends_with("_boat") || p.ends_with("_raft"))
        && mc_data::registry::protocol_id("minecraft:entity_type", name).is_some()
}

/// `MinecartItem` item-name test — every cart item `Items` registers
/// as `new MinecartItem(...)` (`MINECART`…`HOPPER_MINECART` at
/// `Items`, `COMMAND_BLOCK_MINECART`);
/// `spawner_minecart` has no item.
pub fn is_minecart_item(name: &str) -> bool {
    matches!(
        name,
        "minecraft:minecart"
            | "minecraft:chest_minecart"
            | "minecraft:furnace_minecart"
            | "minecraft:hopper_minecart"
            | "minecraft:tnt_minecart"
            | "minecraft:command_block_minecart"
    )
}

/// `BoatItem.use` (`BoatItem`): POV clip including fluids,
/// place the boat at the hit location when nothing else occupies the box.
/// Returns true only when the boat is placed (`InteractionResult.SUCCESS`,
/// `BoatItem`); MISS, FAIL and PASS return false.
fn boat_use(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: &ItemStack) -> bool {
    use mc_data::math::Vec3;
    let (pos, y_rot, x_rot, reach, eye_h) = {
        let Some(p) = server.players_mut().players.get_mut(&eid) else { return false };
        (
            p.pos,
            p.y_rot,
            p.x_rot,
            p.attributes.value("block_interaction_range"),
            // `getPlayerPOVHitResult` ray origin — pose-aware eye.
            beichen_player::pose_eye_height(p.pose),
        )
    };
    let eye = Vec3::new(pos.x, pos.y + eye_h, pos.z);
    // `getPlayerPOVHitResult` ray: `getViewVector(1.0F)` = `calculateViewVector` (`Entity`).
    let dir = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
    let to = Vec3::new(eye.x + dir.x * reach, eye.y + dir.y * reach, eye.z + dir.z * reach);
    let level = server.player_level(eid);
    let name = stack.item.name();
    let Some(boat) = beichen_player::entity::vehicle::BoatData::new(name) else {
        return false;
    };
    let hit = {
        let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(level).world };
        mc_physics::clip_blocks(eye, to, &getter, mc_physics::ShapeMode::Outline, mc_physics::FluidMode::Any)
    };
    let Some(hit) = hit else {
        return false; // `HitResult.Type.MISS` → PASS.
    };
    // The clip's fluid hits also carry a block result (`ClipContext.Fluid.ANY`
    // keeps the block hit when the ray crosses fluid); the location is the
    // entity spawn point either way.
    let half = mc_physics::Kinematics::default_half_extents(name).y;
    let center = Vec3::new(hit.location.x, hit.location.y + half, hit.location.z);
    let box_ = crate::vehicle::entity_aabb_of(
        beichen_player::entity::store::EntityKind::Boat(boat.type_id),
        center,
    );
    // `!level.noCollision(boat, boat.getBoundingBox())` → FAIL. `Level.noCollision`
    // covers block shapes, then entity collisions (`getEntityCollisions(boat, box)`:
    // `NO_SPECTATORS` + `boat.canCollideWith` = `canVehicleCollide`), and the world
    // border's collision shape (`CollisionGetter.noBorderCollision`).
    {
        let world = &server.level(level).world;
        let getter = beichen_player::entity::store::PhysicsWorld { world };
        if mc_physics::box_collides(box_, &getter, &[], None)
            || mc_physics::collide::box_hits_border(box_, &getter)
        {
            return false; // `InteractionResult.FAIL` (`BoatItem`): not consumed, no swing.
        }
    }
    if boat_box_hits_entity(server, level, box_) {
        return false; // entity in the box: FAIL, item not consumed.
    }
    let boat_eid = crate::entities::spawn_entity(
        server,
        level,
        beichen_player::entity::store::EntData::Boat(Box::new(boat)),
        center,
        Vec3::ZERO,
        y_rot,
        0.0,
        None,
    );
    if let Some(mc_protocol::item::DataComponent::Component(name)) =
        stack.patch.get(mc_data::components::CUSTOM_NAME)
        && let Some(e) = server.entity_of_mut(boat_eid)
    {
        e.custom_name = Some(Box::new((**name).clone()));
    }
    consume_one(server, eid, hand);
    true
}

/// `CollisionGetter.noEntityCollision(boat, box)` (`EntityGetter.getEntityCollisions`):
/// whether a player or store entity the new boat can collide with intersects `box`.
/// The predicate is `NO_SPECTATORS` and `canVehicleCollide` — the other entity is a
/// boat/cart (`canBeCollidedWith`) or pushable (players, living mobs, boats, carts),
/// and never shares the boat's vehicle (the new boat has no riders yet).
fn boat_box_hits_entity(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    box_: mc_data::math::Aabb,
) -> bool {
    use mc_physics::AabbExt;
    let area = box_.inflated(1.0e-7, 1.0e-7, 1.0e-7);
    for (&pid, p) in server.players().players.iter() {
        if p.level != level {
            continue;
        }
        let player_box = beichen_player::movement::player_box(p.pose, p.pos);
        if player_box.intersects(&area) && crate::vehicle::is_pushable(server, pid) {
            return true;
        }
    }
    for other_eid in crate::vehicle::nearby_store_eids(server, level, area) {
        let Some(e) = server.level(level).entities.get(other_eid) else { continue };
        if e.removed {
            continue;
        }
        let other_box = crate::piston_entities::store_box(e);
        if !other_box.intersects(&area) {
            continue;
        }
        // A new boat has no passengers, so `isPassengerOfSameVehicle` is false
        // for every candidate; the source id `-1` is never a real entity.
        if crate::vehicle::can_vehicle_collide(server, -1, e) {
            return true;
        }
    }
    false
}

/// `MinecartItem.useOn` (`MinecartItem`): place the cart on the
/// clicked rail (slopes offset the spawn 0.5 up).
///
/// Two vanilla arms stay open: `AbstractMinecart.createMinecart`'s
/// `EntityType.createDefaultStackConfig(...).apply(entity)`
/// (`AbstractMinecart`) copies the stack's `custom_name`
/// onto the cart (not modelled), and the experimental-movement overlap
/// refusal (`MinecartItem`) only exists under the
/// `MINECART_IMPROVEMENTS` flag (`AbstractMinecart`) — this
/// port models `OldMinecartBehavior` (`gameplay/vehicle/minecart.rs`),
/// so `useExperimentalMovement` is false here.
fn minecart_use_on(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    hit: mc_protocol::BlockHitResult,
    stack: &ItemStack,
) -> InteractionResult {
    use mc_data::math::Vec3;
    let level = server.player_level(eid);
    let pos = hit.pos;
    let name = stack.item.name();
    let state = server.level(level).world.block_state(pos);
    if !state.is_in_tag("minecraft:rails") {
        // `InteractionResult.FAIL` (`MinecartItem`) — no spawn, no shrink.
        // (Not a rail.)
        return InteractionResult::Fail;
    }
    // `RailShape.isSlope()` over the block's `shape` property
    // (`MinecartItem`).
    let mut offset = 0.0;
    if let Some(shape) = state.property("shape")
        && shape.starts_with("ascending")
    {
        offset = 0.5;
    }
    let feet = Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.0625 + offset, pos.z as f64 + 0.5);
    let data = if name == "minecraft:tnt_minecart" {
        beichen_player::entity::store::EntData::MinecartTnt {
            cart: Box::new(beichen_player::entity::vehicle::MinecartData::tnt()),
            fuse: -1,
            owner: None,
        }
    } else {
        let Some(cart) = beichen_player::entity::vehicle::MinecartData::new(name) else {
            // `MinecartItem`: `cart == null` → FAIL.
            return InteractionResult::Fail;
        };
        beichen_player::entity::store::EntData::Minecart(Box::new(cart))
    };
    let half = mc_physics::Kinematics::default_half_extents(name).y;
    let center = Vec3::new(feet.x, feet.y + half, feet.z);
    crate::entities::spawn_entity(
        server,
        level,
        data,
        center,
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    );
    // `serverLevel.gameEvent(ENTITY_PLACE, pos, Context.of(player,
    // serverLevel.getBlockState(pos.below())))` (`MinecartItem`).
    let below = server.level(level).world.block_state(mc_data::math::BlockPos::new(pos.x, pos.y - 1, pos.z));
    server.level_ctx(level).game_event_at(
        beichen_world::game_event::GameEvent::ENTITY_PLACE,
        pos,
        beichen_world::game_event::GameEventCtx::of(Some(eid), Some(below)),
    );
    // `itemStack.shrink(1)` (`MinecartItem`) — the direct
    // `shrink`, unconditional (creative included).
    server.shrink_hand( eid, hand as i32, 1);
    InteractionResult::Success
}

#[cfg(test)]
mod lodestone_tests {
    use super::lodestone_tracker_tick;
    use mc_protocol::Identifier;
    use mc_protocol::item::{GlobalPos, LodestoneTracker};

    #[test]
    fn lodestone_tracker_tick_preserves_target_when_chunk_unloaded() {
        let dim = Identifier::new("minecraft", "overworld");
        let target = GlobalPos {
            dimension: dim.clone(),
            pos: mc_data::math::BlockPos::new(1000, 64, 1000),
        };
        let tracker = LodestoneTracker {
            target: Some(target.clone()),
            tracked: true,
        };
        let dir = std::env::temp_dir().join(format!("beichen-lodestone-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let world = beichen_world::World::open_at(
            dir.clone(),
            false,
            None,
            1,
            mc_world::chunk::HeightRange::OVERWORLD,
            true,
        )
        .unwrap();
        let spec = beichen_world::dimension::DimensionSpec::for_dimension("minecraft:overworld");
        let updated = lodestone_tracker_tick(&tracker, &dim, &world, spec);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(updated.target, Some(target));
        assert!(updated.tracked);
    }

    #[test]
    fn component_removals_clear_default_consumable_cooldown_and_instrument() {
        use super::{consumables_parse, instrument_of, use_cooldown_seconds};
        use mc_protocol::item::{DataComponentPatch, ItemStack};

        // Golden apple with removed `food` and `consumable` components.
        let mut apple = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:golden_apple").expect("golden_apple"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        let base = consumables_parse(&apple);
        assert!(base.food.is_some());
        assert!(base.consumable.is_some());
        apple.patch.removed_mut().push(mc_data::components::FOOD);
        apple.patch.removed_mut().push(mc_data::components::CONSUMABLE);
        let stripped = consumables_parse(&apple);
        assert!(stripped.food.is_none(), "removed food component must clear default");
        assert!(stripped.consumable.is_none(), "removed consumable component must clear default");

        // Chorus fruit with removed `use_cooldown` component.
        let mut chorus = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:chorus_fruit").expect("chorus_fruit"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        assert!(use_cooldown_seconds(&chorus).is_some());
        chorus.patch.removed_mut().push(mc_data::components::USE_COOLDOWN);
        assert!(use_cooldown_seconds(&chorus).is_none(), "removed use_cooldown must clear default");
        assert!(consumables_parse(&chorus).use_cooldown_seconds.is_none());

        // Mushroom stew with removed `use_remainder` component.
        let mut stew = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:mushroom_stew").expect("mushroom_stew"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        assert!(consumables_parse(&stew).use_remainder.is_some());
        stew.patch.removed_mut().push(mc_data::components::USE_REMAINDER);
        assert!(consumables_parse(&stew).use_remainder.is_none());

        // Goat horn with removed `instrument` component.
        let mut horn = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:goat_horn").expect("goat_horn"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        assert!(instrument_of(&horn).is_some());
        horn.patch.removed_mut().push(mc_data::components::INSTRUMENT);
        assert!(instrument_of(&horn).is_none(), "removed instrument must clear default");

        // Suspicious stew with typed `SuspiciousStewEffects` patch override and removal.
        let regen_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:regeneration")
            .expect("regeneration") as i32;
        let fire_res_id = mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:fire_resistance")
            .expect("fire_resistance") as i32;
        let mut sus = ItemStack {
            item: mc_data::item::Item::from_name("minecraft:suspicious_stew").expect("suspicious_stew"),
            count: 1,
            patch: DataComponentPatch::default(),
        };
        assert!(consumables_parse(&sus).suspicious_stew_effects.is_empty());
        sus.patch.set(
            mc_data::components::SUSPICIOUS_STEW_EFFECTS,
            mc_protocol::item::DataComponent::SuspiciousStewEffects(vec![(regen_id, 160), (fire_res_id, 80)]),
        );
        let parsed = consumables_parse(&sus);
        assert_eq!(parsed.suspicious_stew_effects.len(), 2);
        assert_eq!(parsed.suspicious_stew_effects[0].effect_data().name, "minecraft:regeneration");
        assert_eq!(parsed.suspicious_stew_effects[0].duration, 160);
        assert_eq!(parsed.suspicious_stew_effects[0].amplifier, 0);
        assert_eq!(parsed.suspicious_stew_effects[1].effect_data().name, "minecraft:fire_resistance");
        assert_eq!(parsed.suspicious_stew_effects[1].duration, 80);
        assert_eq!(parsed.suspicious_stew_effects[1].amplifier, 0);
        let parsed_util = beichen_state::entity_util::consumables_parse(&sus);
        assert_eq!(parsed_util.suspicious_stew_effects.len(), 2);
        sus.patch.remove(mc_data::components::SUSPICIOUS_STEW_EFFECTS);
        assert!(consumables_parse(&sus).suspicious_stew_effects.is_empty());
    }
}
