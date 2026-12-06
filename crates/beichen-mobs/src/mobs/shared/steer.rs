//! Item-steerable ride control — `pig` (`Pig`) and
//! `strider` (`Strider`), both driven by
//! `ItemBasedSteering` (`ItemBasedSteering`) through the
//! sharing-rod items (`FoodOnAStickItem`).
//!
//! Vanilla anchors (26.1.2):
//! - `Pig.getControllingPassenger` (`Pig`): saddled
//!   + first passenger is a player holding a
//!   `CARROT_ON_A_STICK`; `Strider.getControllingPassenger`
//!   (`Strider`): the same with
//!   `WARPED_FUNGUS_ON_A_STICK`.
//! - `Pig.tickRidden` (`Pig`)/`Strider.tickRidden`
//!   (`Strider`): `setRot(controller.getYRot(),
//!   controller.getXRot() * 0.5F)` then `steering.tickBoost()`.
//! - `ItemBasedSteering` (`ItemBasedSteering`):
//!   `boost()` → `boosting = true; boostTime = 0;
//!   data = random.nextInt(841) + 140`; `tickBoost()` clears
//!   `boosting` once `boostTime++ > boostTimeTotal()`;
//!   `boostFactor()` = `boosting ? 1 + 1.15 * sin(boostTime /
//!   total * PI) : 1`.
//! - `FoodOnAStickItem.use` (`FoodOnAStickItem`):
//!   a passenger holding the matching rod boosts the
//!   `ItemSteerable` vehicle and damages the rod
//!   (`hurtAndConvertOnBreak`).
//!
//! The ride motion itself is client-authoritative
//! ([`travel_rodden`] mirrors `LivingEntity.travelRidden`'s
//! `!isLocalInstanceAuthoritative()` branch,
//! `LivingEntity`): rotation + boost tick only,
//! velocity zeroed; the movement arrives via
//! `ServerboundMoveVehicle`.

use mc_ai::RandomSource;
use mc_protocol::metadata::{EntityDataItem, EntityDataValue};

use beichen_player::entity::living::MobVariant;
use crate::mobs::interact::{self, InteractionResult};
use beichen_gameplay_world::passengers;

/// `ItemBasedSteering.MIN_BOOST_TIME` = 140
/// (`ItemBasedSteering`).
const MIN_BOOST_TIME: i32 = 140;
/// `random.nextInt(841)` in `ItemBasedSteering.boost`.
const BOOST_RANDOM_BOUND: u32 = 841;

/// `Pig.getControllingPassenger`/`Strider.getControllingPassenger`:
/// saddled + first passenger is a player holding the type's
/// rod.
pub fn controlling_player_rider(server: &beichen_state::ServerState, eid: i32) -> Option<i32> {
    let e = server.entity_of(eid)?;
    let first = e.passengers.first().copied()?;
    server.players().players.get(&first)?;
    let name = match &e.data {
        beichen_player::entity::store::EntData::Mob(m) => m.type_name(),
        _ => return None,
    };
    let rod = match name {
        "minecraft:pig" => "minecraft:carrot_on_a_stick",
        "minecraft:strider" => "minecraft:warped_fungus_on_a_stick",
        _ => return None,
    };
    let saddled = match &e.data {
        beichen_player::entity::store::EntData::Mob(m) => {
            !m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty()
        }
        _ => false,
    };
    if !saddled {
        return None;
    }
    // `player.isHolding(Items.CARROT_ON_A_STICK)` — either hand.
    let holding = [0u8, 1u8]
        .iter()
        .any(|&h| interact::held_stack(server, first, h).item.name() == rod);
    holding.then_some(first)
}

/// `Player.isSecondaryUseActive()` (sneaking) + `isVehicle()`
/// + `isSaddled()` gate shared by the pig/strider
/// `mobInteract` ride branch (`Pig`,
/// `Strider`).
pub fn try_mount(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    has_food: bool,
) -> Option<InteractionResult> {
    if has_food {
        return None;
    }
    let saddled = is_saddled(server, eid);
    let vehicle = passengers::is_riding(server, eid);
    let sneaking = interact::player_sneaking(server, player_id);
    if saddled && !vehicle && !sneaking {
        if passengers::mount(server, player_id, eid) {
            return Some(InteractionResult::SuccessServer);
        }
    }
    None
}

/// `Mob.isSaddled` — the SADDLE equipment slot.
pub fn is_saddled(server: &beichen_state::ServerState, eid: i32) -> bool {
    interact::mob_ref(server, eid)
        .map(|m| !m.living.equipment[beichen_player::entity::living::SLOT_SADDLE].is_empty())
        .unwrap_or(false)
}

/// The `travelRidden` half for a rod-steered pig/strider with a
/// controlling player rider, run from `mobs/mod.rs::travel`
/// before the shared movement body:
///
/// ```java
/// // Pig.tickRidden (Pig)
/// this.setRot(controller.getYRot(), controller.getXRot() * 0.5F);
/// this.yRotO = this.yBodyRot = this.yHeadRot = this.getYRot();
/// this.steering.tickBoost();
/// // LivingEntity.travelRidden (LivingEntity)
/// if (this.canSimulateMovement()) this.travel(input);
/// else this.setDeltaMovement(Vec3.ZERO);
/// // LivingEntity.aiStep (LivingEntity) — the
/// // ridden branch REPLACES the AI travel.
/// ```
///
/// Returns true when a controlling player rider exists (the
/// caller must skip the shared travel body); the rotation is
/// applied and the velocity zeroed, and the movement arrives via
/// `ServerboundMoveVehicle`.
pub fn travel_rodden(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let Some(player) = controlling_player_rider(server, eid) else {
        return false;
    };
    let (y_rot, x_rot) = server
        .players().players
        .get(&player)
        .map(|p| (p.y_rot, p.x_rot * 0.5))
        .unwrap_or((0.0, 0.0));
    let pending_impulse = server
        .players()
        .tracker
        .tracked
        .get(&eid)
        .is_some_and(|t| t.needs_sync);
    {
        // Also runs when no rider input arrived this tick — the
        // rotation/velocity half is unconditional in vanilla.
        // Preserve any pending server-side impulse (`needs_sync`) until the
        // tracker broadcasts `SetEntityMotion` to the client rider.
        let Some(e) = server.entity_of_mut(eid) else { return true };
        e.y_rot = y_rot;
        e.x_rot = x_rot;
        if !pending_impulse {
            e.vel = mc_data::math::Vec3::ZERO;
        }
    }
    tick_boost(server, eid);
    true
}

/// `ItemBasedSteering.tickBoost` (`ItemBasedSteering`):
/// `if (boosting && boostTime++ > boostTimeTotal())
/// boosting = false`.
pub fn tick_boost(server: &mut beichen_state::ServerState, eid: i32) {
    let Some(m) = interact::mob_mut(server, eid) else { return };
    let (boosting, boost_time, boost_total) = match &mut m.variant {
        MobVariant::Pig { boosting, boost_time, boost_total, .. }
        | MobVariant::Strider { boosting, boost_time, boost_total, .. } => {
            (boosting, boost_time, boost_total)
        }
        _ => return,
    };
    if *boosting {
        let old = *boost_time;
        *boost_time += 1;
        if old > *boost_total {
            *boosting = false;
        }
    }
    // `tickBoost` never writes the synched accessor: the synched value is
    // the boost TOTAL, not the local elapsed counter
    // (`ItemBasedSteering`).
}

/// `ItemBasedSteering.boost` (`ItemBasedSteering`):
/// `if (boosting) return false; boosting = true; boostTime = 0;
/// data = random.nextInt(841) + 140; return true`.
pub fn boost(server: &mut beichen_state::ServerState, eid: i32, rng: &mut impl RandomSource) -> bool {
    let total = MIN_BOOST_TIME + rng.next_int(BOOST_RANDOM_BOUND as i32);
    let mut ok = false;
    if let Some(m) = interact::mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Pig { boosting, boost_time, boost_total, .. }
            | MobVariant::Strider { boosting, boost_time, boost_total, .. } => {
                if *boosting {
                    return false;
                }
                *boosting = true;
                *boost_time = 0;
                *boost_total = total;
                ok = true;
            }
            _ => {}
        }
    }
    if ok {
        // `this.entityData.set(this.boostTimeAccessor, …)` — the
        // synched DATA_BOOST_TIME write.
        if let Some(e) = server.entity_of_mut(eid) {
            e.push_meta(EntityDataItem::new(18, EntityDataValue::Int(total)));
        }
    }
    ok
}

/// `ItemBasedSteering.boostFactor` (`ItemBasedSteering`):
/// `boosting ? 1 + 1.15 * sin(boostTime / total * PI) : 1`.
pub fn boost_factor(server: &beichen_state::ServerState, eid: i32) -> f64 {
    let (boosting, boost_time, boost_total) = match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Pig { boosting, boost_time, boost_total, .. }
            | MobVariant::Strider { boosting, boost_time, boost_total, .. }) => {
            (*boosting, *boost_time, *boost_total)
        }
        _ => return 1.0,
    };
    if !boosting || boost_total <= 0 {
        return 1.0;
    }
    // `ItemBasedSteering.boostFactor` (`ItemBasedSteering`): all float, `Mth.sin` on the float quotient.
    let factor = 1.0_f32 + 1.15_f32 * mc_rules::mth::sin(f64::from(boost_time as f32 / boost_total as f32 * 3.1415927_f32));
    f64::from(factor)
}

/// The test/debug accessors for the boost state
/// (`ItemBasedSteering` fields).
pub fn boost_state(server: &beichen_state::ServerState, eid: i32) -> Option<(i32, i32, bool)> {
    match interact::mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Pig { boosting, boost_time, boost_total, .. }
            | MobVariant::Strider { boosting, boost_time, boost_total, .. }) => {
            Some((*boost_time, *boost_total, *boosting))
        }
        _ => None,
    }
}

/// `FoodOnAStickItem.use` (`FoodOnAStickItem`):
/// a passenger holding the matching rod `boost()`s the
/// `ItemSteerable` vehicle; on success the rod takes one use
/// (`hurtAndConvertOnBreak(consumeItemDamage, FISHING_ROD, …)`).
/// Returns `None` when the held item is not a sharing rod.
pub fn food_on_a_stick_use(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    hand: u8,
) -> Option<InteractionResult> {
    let stack = interact::held_stack(server, player_id, hand);
    // `FoodOnAStickItem(EntityType.PIG, 7)` / `FoodOnAStickItem(EntityType.STRIDER, 1)` (`Items`).
    let consume = match stack.item.name() {
        "minecraft:carrot_on_a_stick" => 7,
        "minecraft:warped_fungus_on_a_stick" => 1,
        _ => return None,
    };
    // `player.isPassenger()` on an `ItemSteerable`.
    let Some(vehicle) = passengers::vehicle_of(server, player_id) else {
        return Some(InteractionResult::Pass);
    };
    let name = match server.entity_of(vehicle).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(m)) => m.type_name(),
        _ => return Some(InteractionResult::Pass),
    };
    // `vehicle.is(canInteractWith)` — the rod↔type pairing.
    let matches = matches!(
        (stack.item.name(), name),
        ("minecraft:carrot_on_a_stick", "minecraft:pig")
            | ("minecraft:warped_fungus_on_a_stick", "minecraft:strider")
    );
    if !matches {
        return Some(InteractionResult::Pass);
    }
    let seed = server
        .level(beichen_world::LevelId::OVERWORLD)
        .world_ticks
        .game_time() as u64
        ^ ((player_id as u64) << 32);
    let mut rng = mc_ai::SimpleRng::new(seed);
    if boost(server, vehicle, &mut rng) {
        // `hurtAndConvertOnBreak(consumeItemDamage, Items.FISHING_ROD, player, slot)`
        // (`FoodOnAStickItem`); at 0 the rod becomes a fishing rod.
        hurt_rod(server, player_id, hand, consume);
        Some(InteractionResult::SuccessServer)
    } else {
        Some(InteractionResult::Pass)
    }
}

/// `ItemStack.hurtAndConvertOnBreak(consumeItemDamage, FISHING_ROD, …)` for the sharing rods
/// (`FoodOnAStickItem`): damage the rod by `amount` (the item's `consumeItemDamage`, 7 for
/// the carrot stick `Items`, 1 for the warped fungus stick `Items`); when it would
/// break it converts into a `FISHING_ROD` instead.
fn hurt_rod(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, amount: i32) {
    // `ItemStack.processDurabilityChange` (`ItemStack`): a player with infinite materials takes no wear,
    // and so never converts the broken rod either.
    if server.players().players.get(&player_id).is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE) {
        return;
    }
    let stack = interact::held_stack(server, player_id, hand);
    let max = beichen_menu::max_damage(&stack);
    let new_damage = beichen_menu::damage(&stack) + amount;
    if !beichen_menu::is_damageable(&stack) {
        return;
    }
    // `ItemStack.hurtAndConvertOnBreak` → `hurtAndBreak` → `applyDamage(getDamageValue() + n)`
    // (`ItemStack`): `ITEM_DURABILITY_CHANGED` fires with the unclamped damage
    // value before the write, exactly as `items::hurt_hand` does for the other tool paths.
    if beichen_gameplay_world::advancements::listening(
        server,
        player_id,
        mc_advancements::TriggerKind::ItemDurabilityChanged,
    ) {
        beichen_gameplay_world::advancements::item_durability_changed(server, player_id, &stack, new_damage);
    }
    if new_damage >= max {
        let rod = stack.item.name().replace("carrot_on_a_stick", "fishing_rod");
        let rod = rod.replace("warped_fungus_on_a_stick", "fishing_rod");
        let name = if rod.contains("fishing_rod") { "minecraft:fishing_rod" } else { rod.as_str() };
        if let Some(item) = mc_data::item::Item::from_name(name) {
            interact::set_hand_stack(
                server,
                player_id,
                hand,
                mc_protocol::item::ItemStack { item, count: 1, patch: Default::default() },
            );
        }
    } else {
        let mut s = stack;
        s.patch
            .set(mc_data::components::DAMAGE, mc_protocol::item::DataComponent::Int(new_damage));
        interact::set_hand_stack(server, player_id, hand, s);
    }
}
