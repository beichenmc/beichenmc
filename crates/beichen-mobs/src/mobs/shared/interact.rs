//! Mob interaction — the right-click-on-entity path (`Player.interactOn` →
//! `Entity.interact` → `Mob.mobInteract`) plus the shared animal helpers.
//!
//! Vanilla anchors (26.1.2):
//! - `ServerGamePacketListenerImpl.handleInteract`
//!   (`ServerGamePacketListenerImpl`): `hasClientLoaded`, the
//!   world-border gate, `Player.isWithinEntityInteractionRange(box, 3.0)`
//!   (`Player`), then `Player.interactOn`.
//! - `Player.interactOn` (`Player`): `entity.interact(...)`, then
//!   the held item's `ItemStack.interactLivingEntity` fallback.
//! - `Mob.interact` (`Mob`) → `mobInteract`.
//! - `Animal.mobInteract` (`Animal`) — the feeding/breeding
//!   flow; `AgeableMob.mobInteract` (`AgeableMob`) — the golden
//!   dandelion age lock.
//!   `Sheep.mobInteract`/`shear` (`Sheep`),
//!   `Bucketable.bucketMobPickup` (`Bucketable`),
//!   `NameTagItem.interactLivingEntity` (`NameTagItem`),
//!   `DyeItem.interactLivingEntity` (`DyeItem`),
//!   `TamableAnimal.tame`/`feed` (`TamableAnimal`),
//!   `Animal.spawnChildFromBreeding`/`finalizeSpawnChildFromBreeding`
//!   (`Animal`).
//!
//! The per-type `mobInteract` overrides live in the family modules; this
//! module owns the shared seam and the reusable helpers.

use uuid::Uuid;

use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

use beichen_player::entity::living::{MobData, MobVariant, SLOT_BODY};
use beichen_player::entity::store::EntData;
use crate::entities;
use beichen_gameplay_world::WorldOps as _;

pub use beichen_state::entity_util::InteractionResult;

/// `handleInteract` on a player target: the reach gate
/// (`isWithinEntityInteractionRange(target.getBoundingBox(), 3.0)`, `ServerGamePacketListenerImpl`)
/// and then only the `PlayerInteractEntityEvent` hook, since `interactOn` has nothing to do with a player.
fn interact_with_player(server: &mut beichen_state::ServerState, player_id: i32, target: i32, hand: u8) {
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return };
    let Some(target_box) = beichen_combat::interaction_range::entity_box(server, target) else { return };
    if !reach.within_entity(
        target_box,
        beichen_combat::interaction_range::ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER,
    ) {
        return;
    }
    if server.listens(beichen_state::hooks::EventKind::EntityInteract) {
        let mut g = server.take_game_slot();
        if let Some(m) = g.as_mut() {
            m.on_entity_interact(server.as_host_ops_mut(), player_id, target, hand);
        }
        let _ = server.swap_game_slot(g);
    }
}

/// `ServerGamePacketListenerImpl.handleInteract`.
pub fn handle_interact(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    entity_id: i32,
    hand: u8,
    using_secondary_action: bool,
    location: Vec3,
) {
    let (loaded, dead, spectator) = {
        let Some(p) = server.players_mut().players.get_mut(&player_id) else { return };
        (
            p.has_client_loaded(),
            p.dead,
            p.gamemode == beichen_player::GAMEMODE_SPECTATOR,
        )
    };
    if !loaded || dead || spectator {
        return;
    }
    // `player.setShiftKeyDown(packet.usingSecondaryAction())` writes the
    // synched SHIFT shared flag (`Entity.setShiftKeyDown`), not just the raw
    // key state: readers of `shared_flags::SHIFT` (sneak-gated interactions,
    // mob detection) and tracking clients must see the same value.
    if let Some(p) = server.players_mut().players.get_mut(&player_id) {
        p.input_shift = using_secondary_action;
        let sneaking = (p.shared_flag_bits & beichen_player::shared_flags::SHIFT) != 0;
        if sneaking != using_secondary_action {
            if using_secondary_action {
                p.shared_flag_bits |= beichen_player::shared_flags::SHIFT;
            } else {
                p.shared_flag_bits &= !beichen_player::shared_flags::SHIFT;
            }
            p.meta_dirty = true;
        }
    }

    // `level.getEntityOrPart(packet.entityId())` (`ServerGamePacketListenerImpl`)
    // resolves in the player's own level only: an id from another dimension is not found and
    // the packet does nothing.
    let player_level = server.players().players.get(&player_id).map(|p| p.level).unwrap_or(beichen_state::level::LevelId::OVERWORLD);
    // A player target (`getEntityOrPart` finds players too). `Player.interactOn` gets PASS from
    // `Entity.interact` (a player is not `Leashable`), and no vanilla item's
    // `interactLivingEntity` acts on a player, so vanilla does nothing more; Bukkit still fires
    // `PlayerInteractEntityEvent` (GSit's PlayerSit rides on it). A player cannot click itself.
    if entity_id != player_id && server.players().players.get(&entity_id).is_some_and(|t| t.level == player_level && !t.dead) {
        interact_with_player(server, player_id, entity_id, hand);
        return;
    }
    let Some(target) = server.entity_of(entity_id).filter(|e| e.level == player_level) else { return };
    if target.removed {
        return;
    }
    // `isWithinEntityInteractionRange(target.getBoundingBox(), 3.0)`
    // (`Player`, called at `ServerGamePacketListenerImpl`):
    // the `minecraft:entity_interaction_range` attribute (3.0, +2.0 in creative)
    // plus the 3.0 verification buffer, from the pose-aware eye to the target box.
    let Some(reach) = beichen_combat::interaction_range::reach(server, player_id) else { return };
    let Some(target_box) = beichen_combat::interaction_range::entity_box(server, entity_id) else { return };
    if !reach.within_entity(
        target_box,
        beichen_combat::interaction_range::ENTITY_INTERACTION_DISTANCE_VERIFICATION_BUFFER,
    ) {
        return;
    }
    // `PlayerInteractEntityEvent` — fired before the type-specific
    // `Entity.interact` (vanilla dispatches it from
    // `handleInteract`'s `player.interactOn`); a mode may cancel.
    if server.listens(beichen_state::hooks::EventKind::EntityInteract) {
        let mut g = server.take_game_slot();
        let allow = g
            .as_mut()
            .map(|m| m.on_entity_interact(server.as_host_ops_mut(), player_id, entity_id, hand))
            .unwrap_or(true);
        let _ = server.swap_game_slot(g);
        if !allow {
            return;
        }
    }

    // `ServerGamePacketListenerImpl.handleInteract`: `usedItemStack` is read
    // before `player.interactOn`, and a consuming result raises
    // `PLAYER_INTERACTED_WITH_ENTITY` with it (`ItemStack.EMPTY` when the success was not an item
    // interaction — `InteractionResult.Success.withoutItem`, used by item frames and vehicles).
    let listening = beichen_gameplay_world::advancements::listening(
        server,
        player_id,
        mc_advancements::TriggerKind::PlayerInteractedWithEntity,
    );
    let tool = listening.then(|| held_stack(server, player_id, hand));
    let no_item = matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(
            EntData::ItemFrame { .. }
                | EntData::Boat(_)
                | EntData::Minecart(_)
                | EntData::MinecartTnt { .. }
                | EntData::Interaction { .. }
        )
    );
    // `Player.interactOn` → `entity.interact(player, hand, location)`.
    let result = entity_interact(server, player_id, entity_id, hand, location);
    if result.consumes_action() {
        if let Some(tool) = &tool {
            let awarded = if no_item {
                ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() }
            } else {
                tool.clone()
            };
            beichen_gameplay_world::advancements::player_interacted_with_entity(
                server,
                player_id,
                &awarded,
                entity_id,
            );
        }
        // `ServerGamePacketListenerImpl.handleInteract`: after the advancement
        // trigger, `shouldSwing()` swings with `swingAndResetAttackStrength`. Only `Success`
        // and `SuccessServer` swing; `Consume` does not (`swing_for_use`).
        beichen_gameplay_world::items::swing_for_use(server, player_id, hand, result);
        return;
    }
    // `ItemStack.interactLivingEntity` fallback (buckets, dye, …).
    if item_interact_living_entity(server, player_id, entity_id, hand)
        && let Some(tool) = &tool
    {
        beichen_gameplay_world::advancements::player_interacted_with_entity(server, player_id, tool, entity_id);
    }
}

/// `Entity.interact` → `Mob.interact` → the per-type `mobInteract`.
fn entity_interact(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32, hand: u8, location: Vec3) -> InteractionResult {
    // `Entity.interact`'s `Leashable` arm runs first (`Entity`)
    // — before the type interaction (`AbstractBoat.interact` calls
    // `super.interact` first too, `AbstractBoat`).
    let leash_result = beichen_gameplay_world::leash::leash_interact(server, player_id, entity_id, hand);
    if leash_result.consumes_action() {
        return leash_result;
    }
    // Vehicles (`AbstractBoat.interact`, `Minecart.interact`, chest menus).
    if matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Boat(_) | EntData::Minecart(_))
    ) {
        return beichen_gameplay_world::vehicle::interact::vehicle_interact(
            server, player_id, entity_id, hand,
        );
    }
    // `Interaction.interact` (`Interaction`): record the
    // interacting player and CONSUME.
    if matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Interaction { .. })
    ) {
        beichen_gameplay_world::interaction::record_interaction(server, entity_id, player_id);
        return InteractionResult::Consume;
    }
    // Block-attached decorations own their interaction before the
    // living gate: `ItemFrame.interact` (`ItemFrame`).
    if matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::ItemFrame { .. })
    ) {
        return match beichen_gameplay_world::hanging::frame_interact(
            server, player_id, entity_id, hand,
        ) {
            beichen_gameplay_world::hanging::FrameInteract::Success => InteractionResult::Success,
            beichen_gameplay_world::hanging::FrameInteract::Pass => InteractionResult::Pass,
        };
    }
    // `Cushion.interact` (`Cushion`): a block-attached seat, before the living gate.
    if matches!(server.entity_of(entity_id).map(|e| &e.data), Some(EntData::Cushion { .. })) {
        return beichen_gameplay_world::cushion::interact(server, player_id, entity_id);
    }
    // `ArmorStand.interact` (`ArmorStand`): a stand is a `LivingEntity` that is not a `Mob`, so it
    // has its own arm before the living gate below.
    if matches!(server.entity_of(entity_id).map(|e| &e.data), Some(EntData::ArmorStand { .. })) {
        return beichen_gameplay_world::armor_stand::interact(server, player_id, entity_id, hand, location);
    }
    let alive = matches!(
        server.entity_of(entity_id).map(|e| &e.data),
        Some(EntData::Mob(m)) if !m.living.dead && m.living.health > 0.0
    );
    if !alive {
        return InteractionResult::Pass;
    }
    // `Mob.interact` (`Mob`): `checkAndHandleImportantInteractions` runs before `super.interact`, so a
    // named name tag (`NameTagItem.interactLivingEntity`) and then a matching spawn egg are handled before the shears
    // arm and the type's `mobInteract` (a villager's trade menu, a tamed pet's sit toggle, a mount's boarding).
    if held_stack(server, player_id, hand).item.name() == "minecraft:name_tag"
        && try_name_tag(server, player_id, entity_id, hand)
    {
        return InteractionResult::Success;
    }
    if spawn_egg_offspring(server, player_id, entity_id, hand) {
        return InteractionResult::Success;
    }
    // `Entity.interact`'s shears arm (`Entity`): with shears in hand a mob's
    // shearable equipment comes off before its type's `mobInteract` runs.
    if held_stack(server, player_id, hand).item.name() == "minecraft:shears"
        && can_shear_equipment(server, player_id, entity_id)
        && !player_sneaking(server, player_id)
        && attempt_to_shear_equipment(server, player_id, entity_id, hand)
    {
        return InteractionResult::Success;
    }
    let Some(name) = mob_name(server, entity_id) else { return InteractionResult::Pass };
    let holding_shears =
        !player_sneaking(server, player_id) && held_stack(server, player_id, hand).item.name() == "minecraft:shears";
    let mob_has_body_shear = matches!(
        name,
        "minecraft:mooshroom"
            | "minecraft:sheep"
            | "minecraft:snow_golem"
            | "minecraft:bogged"
            | "minecraft:sulfur_cube"
    );
    if holding_shears
        && !mob_has_body_shear
        && beichen_gameplay_world::leash::try_shear_leash(server, player_id, entity_id, hand)
    {
        return InteractionResult::Success;
    }
    let result = match name {
        // `IronGolem.mobInteract`'s iron-ingot heal (`IronGolem`).
        "minecraft:iron_golem" => {
            let stack = crate::mobs::player_hand_stack(server, player_id, hand as i32);
            if stack.map(|s| s.item.name().to_string()).as_deref() != Some("minecraft:iron_ingot") {
                return InteractionResult::Pass;
            }
            if crate::mobs::golem::iron_ingot_heal(server, player_id, entity_id, hand) {
                return InteractionResult::Success;
            }
            InteractionResult::Pass
        }
        // `Allay.mobInteract` (`Allay`): the item give/take and the
        // amethyst-shard duplication.
        "minecraft:allay" => crate::mobs::allay::mob_interact(server, player_id, entity_id, hand),
        // `CopperGolem.mobInteract`'s wax/unwax (`CopperGolem`).
        "minecraft:copper_golem" => {
            if crate::mobs::copper_golem::mob_interact(
                server,
                player_id,
                entity_id,
                hand,
            ) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        // `Villager.mobInteract` (`Villager`): a villager that
        // is trading with someone or sleeping goes to `super` (nothing
        // happens), a baby gets `setUnhappy` + SUCCESS, and a main-hand
        // click runs `AbstractVillager.getOffers()` for either hand (the lazy
        // `updateTrades` fill, `AbstractVillager`) — with no
        // offers the click is CONSUME (after `setUnhappy` from the main hand),
        // otherwise `startTrading`.
        "minecraft:villager" => {
            let (baby, sleeping) = match server.entity_of(entity_id).map(|e| &e.data) {
                Some(EntData::Mob(m)) => match &m.variant {
                    MobVariant::Villager { sleeping, .. } => (m.age < 0, *sleeping),
                    _ => (m.age < 0, false),
                },
                _ => (false, false),
            };
            // `!itemStack.is(Items.VILLAGER_SPAWN_EGG) && …` (`Villager`): with the egg in hand the click falls
            // to `super.mobInteract`, which passes.
            if held_stack(server, player_id, hand).item.name() == "minecraft:villager_spawn_egg"
                || crate::merchant::is_trading(server, entity_id)
                || sleeping
            {
                InteractionResult::Pass
            } else if baby {
                // `setUnhappy()` (`Villager`).
                crate::mobs::villagers::set_unhappy(server, entity_id);
                InteractionResult::Success
            } else {
                // `getOffers()` runs for either hand (`Villager`);
                // only the main hand sets unhappy and awards the stat.
                crate::merchant::ensure_offers(server, entity_id);
                let has_offers = crate::merchant::has_offers(server, entity_id);
                if hand == 0 {
                    if !has_offers {
                        crate::mobs::villagers::set_unhappy(server, entity_id);
                    }
                    // `player.awardStat(Stats.TALKED_TO_VILLAGER)`
                    // (`Villager`).
                    beichen_gameplay_world::statistics::award_talked_to_villager(server, player_id);
                }
                if has_offers {
                    crate::merchant::open_trade_menu(server, player_id, entity_id);
                    InteractionResult::Success
                } else {
                    // `noOffers` → `CONSUME` (`Villager`).
                    InteractionResult::Consume
                }
            }
        }
        // `WanderingTrader.mobInteract` (`WanderingTrader`) —
        // the villager's shape without the unhappy reaction. An open trade
        // answers `SUCCESS_SERVER`: SERVER_ONLY swing, echoed to the
        // swinger (`ServerGamePacketListenerImpl`).
        "minecraft:wandering_trader" => {
            if held_stack(server, player_id, hand).item.name() == "minecraft:villager_spawn_egg"
                || crate::merchant::is_trading(server, entity_id)
            {
                InteractionResult::Pass
            } else {
                crate::merchant::ensure_offers(server, entity_id);
                let has_offers = crate::merchant::has_offers(server, entity_id);
                if hand == 0 {
                    // `player.awardStat(Stats.TALKED_TO_VILLAGER)`
                    // (`WanderingTrader`).
                    beichen_gameplay_world::statistics::award_talked_to_villager(server, player_id);
                }
                if has_offers {
                    crate::merchant::open_trade_menu(server, player_id, entity_id);
                    InteractionResult::SuccessServer
                } else {
                    InteractionResult::Consume
                }
            }
        }
        "minecraft:cow"
        | "minecraft:mooshroom"
        | "minecraft:pig"
        | "minecraft:sheep"
        | "minecraft:chicken"
        | "minecraft:rabbit"
        | "minecraft:hoglin" => crate::mobs::farm::mob_interact(server, player_id, entity_id, hand),
        // `ZombieVillager.mobInteract` (`ZombieVillager`) — the
        // golden-apple cure.
        "minecraft:zombie_villager" => crate::mobs::zombie::mob_interact(server, player_id, entity_id, hand),
        // `SnowGolem.mobInteract` (`SnowGolem`): shears on a
        // pumpkin-wearing golem → shear; anything else passes.
        "minecraft:snow_golem" => {
            if try_shear_snow_golem(server, player_id, entity_id, hand) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        // `Bogged.mobInteract` (`Bogged`): shears on a ready bogged shear it; anything else passes.
        "minecraft:bogged" => {
            if try_shear_bogged(server, player_id, entity_id, hand) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        "minecraft:wolf"
        | "minecraft:cat"
        | "minecraft:ocelot"
        | "minecraft:fox"
        | "minecraft:parrot" => crate::mobs::pets::mob_interact(server, player_id, entity_id, hand),
        "minecraft:bat"
        | "minecraft:goat"
        | "minecraft:frog"
        | "minecraft:axolotl"
        | "minecraft:armadillo"
        | "minecraft:turtle"
        | "minecraft:polar_bear"
        | "minecraft:panda" => crate::mobs::misc::mob_interact(server, player_id, entity_id, hand),
        // The equine rideable family (`AbstractHorse.mobInteract`,
        // `AbstractHorse`).
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:llama"
        | "minecraft:trader_llama" => crate::mobs::horse::mob_interact(server, player_id, entity_id, hand),
        // `Camel.mobInteract` (`Camel`); `CamelHusk` inherits it
        // (`CamelHusk`).
        "minecraft:camel" | "minecraft:camel_husk" => crate::mobs::horse::camel_mob_interact(server, player_id, entity_id, hand),
        // `AbstractNautilus.mobInteract` (`AbstractNautilus`).
        "minecraft:nautilus" => {
            if crate::mobs::nautilus::mob_interact(server, player_id, entity_id, hand) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        // `HappyGhast.mobInteract` (`HappyGhast`) — the harness
        // (body armour) gates the ride.
        "minecraft:happy_ghast" => {
            if crate::mobs::happy_ghast::mob_interact(server, player_id, entity_id, hand) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        "minecraft:squid"
        | "minecraft:glow_squid"
        | "minecraft:dolphin"
        | "minecraft:cod"
        | "minecraft:salmon"
        | "minecraft:tropical_fish"
        | "minecraft:pufferfish" => crate::mobs::water::mob_interact(server, player_id, entity_id, hand),
        // `Piglin.mobInteract` (`Piglin`) — the barter flow.
        "minecraft:piglin" => crate::mobs::piglin::mob_interact(server, player_id, entity_id, hand),
        // `Strider.mobInteract` (`Strider`) — ride gate,
        // saddle equip, eat sound.
        "minecraft:strider" => crate::mobs::strider::mob_interact(server, player_id, entity_id, hand),
        // `Creeper.mobInteract` (`Creeper`): flint and steel / fire charge ignition.
        "minecraft:creeper" => {
            if crate::mobs::creeper::mob_interact(server, entity_id, player_id, hand as i32) {
                InteractionResult::Success
            } else {
                InteractionResult::Pass
            }
        }
        // `SulfurCube.mobInteract` (`SulfurCube`) — baby
        // feeding, shears, swallowable equip; the bucket capture is the
        // `item_interact_living_entity` empty-bucket branch.
        "minecraft:sulfur_cube" => {
            crate::mobs::sulfur_cube::mob_interact(server, player_id, entity_id, hand)
        }
        _ => InteractionResult::Pass,
    };
    if result == InteractionResult::Pass
        && holding_shears
        && mob_has_body_shear
        && beichen_gameplay_world::leash::try_shear_leash(server, player_id, entity_id, hand)
    {
        return InteractionResult::Success;
    }
    result
}

/// `Mob.canShearEquipment` (`Mob`): a mob that is not a vehicle. `Wolf` overrides it
/// with `isOwnedBy(player)` (`Wolf`).
fn can_shear_equipment(server: &beichen_state::ServerState, player_id: i32, eid: i32) -> bool {
    let Some(e) = server.entity_of(eid) else { return false };
    match &e.data {
        EntData::Mob(m) if m.type_name() == "minecraft:wolf" => {
            crate::mobs::pets::is_tame_of_player(server, player_id, eid)
        }
        EntData::Mob(_) => e.passengers.is_empty(),
        _ => false,
    }
}

/// `Mob.attemptToShearEquipment` (`Mob`): the first worn piece, in `EquipmentSlot.VALUES`
/// order, whose `equippable.can_be_sheared` is set and that no curse binds (`PREVENT_ARMOR_CHANGE`;
/// creative ignores it) comes off. Returns whether a piece was sheared.
fn attempt_to_shear_equipment(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    use beichen_player::entity::living::{
        SLOT_BODY, SLOT_CHEST, SLOT_FEET, SLOT_HEAD, SLOT_LEGS, SLOT_MAINHAND, SLOT_OFFHAND, SLOT_SADDLE,
    };
    // `EquipmentSlot.VALUES` (`EquipmentSlot`): mainhand, offhand, feet, legs, chest,
    // head, body, saddle.
    const VALUES: [usize; 8] =
        [SLOT_MAINHAND, SLOT_OFFHAND, SLOT_FEET, SLOT_LEGS, SLOT_CHEST, SLOT_HEAD, SLOT_BODY, SLOT_SADDLE];
    let creative = server
        .players().players
        .get(&player_id)
        .is_some_and(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE);
    let Some(mob) = mob_ref(server, eid) else { return false };
    let Some(slot) = VALUES.into_iter().find(|&i| {
        let stack = &mob.living.equipment[i];
        !stack.is_empty()
            && beichen_menu::equippable_can_be_sheared(stack)
            && (creative || !beichen_menu::prevented_by_binding(stack))
    }) else {
        return false;
    };
    let stack = mob.living.equipment[slot].clone();
    let shearing_sound = beichen_menu::equippable_shearing_sound(&stack);
    shear_item(server, player_id, eid, hand, slot, stack);
    if let Some(sound) = shearing_sound {
        play_mob_sound_default(server, eid, &sound);
    }
    true
}

/// `Mob.shearItem` (`Mob`): the shears lose one durability on the used hand, the piece
/// leaves its slot, the `shear` game event fires at the mob's feet with the player as its source, the
/// piece drops at the passenger attachment (`spawnAtLocation`), and `PLAYER_SHEARED_EQUIPMENT` fires.
fn shear_item(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8, slot: usize, stack: ItemStack) {
    use beichen_world::LevelAccess as _;
    beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
    let Some(level) = server.entity_of(eid).map(|e| e.level) else { return };
    let Some(feet) = feet_pos(server, eid) else { return };
    let attachment_y = passenger_attachment_height(server, eid);
    if let Some(m) = mob_mut(server, eid) {
        m.living.equipment[slot] = beichen_player::entity::living::empty_stack();
    }
    crate::mobs::broadcast_mob_equipment(server, eid);
    server.level_ctx(level).game_event(
        beichen_world::game_event::GameEvent::SHEAR,
        feet,
        beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
    );
    // `Mob.shear` (`Mob`): `spawnAtLocation(serverLevel, stack, equipmentSpawnOffset)`, the
    // passenger attachment's average as the offset.
    entities::spawn_at_location_offset(server, eid, level, feet, attachment_y, stack.clone());
    beichen_gameplay_world::advancements::player_sheared_equipment(server, player_id, &stack, eid);
}

/// `EntityAttachment.PASSENGER`'s height above the feet: the wolf's `attach(PASSENGER, 0, 0.4375, 0)`
/// (`Wolf`), else the `AT_HEIGHT` fallback (`EntityAttachment`).
fn passenger_attachment_height(server: &beichen_state::ServerState, eid: i32) -> f64 {
    match mob_name(server, eid) {
        Some("minecraft:wolf") => 0.4375,
        _ => entity_dims(server, eid).1 as f64,
    }
}

/// `ItemStack.interactLivingEntity` (`ItemStack`) for the
/// ported hooks: `BucketItem`/`MobBucketItem` (bucketable mobs),
/// `NameTagItem` (rename + persistence) and `DyeItem` (sheep/collar
/// dyeing).
fn item_interact_living_entity(server: &mut beichen_state::ServerState, player_id: i32, entity_id: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    let name = stack.item.name();
    if name == "minecraft:water_bucket" && try_bucket(server, player_id, entity_id, hand) {
        return true;
    }
    // `SulfurCube.canBePickedUpWithBucket` (`SulfurCube`): an
    // EMPTY bucket takes the cube (`Bucketable.bucketMobPickup`,
    // `Bucketable`), producing `sulfur_cube_bucket`.
    if name == "minecraft:bucket"
        && mob_name(server, entity_id) == Some("minecraft:sulfur_cube")
        && try_bucket(server, player_id, entity_id, hand)
    {
        return true;
    }
    if name == "minecraft:bucket"
        && try_milk(server, player_id, entity_id, hand, "minecraft:milk_bucket", "minecraft:entity.cow.milk")
    {
        return true;
    }
    // `NameTagItem.interactLivingEntity` (`NameTagItem`).
    if name == "minecraft:name_tag" && try_name_tag(server, player_id, entity_id, hand) {
        return true;
    }
    if is_dye(name) {
        if try_dye_sheep(server, player_id, entity_id, hand) {
            return true;
        }
        return crate::mobs::pets::try_dye_collar(server, player_id, entity_id, hand);
    }
    false
}

/// `NameTagItem.interactLivingEntity` (`NameTagItem`): a
/// `custom_name` component on the stack renames the target and spends the
/// tag. The `target.getType().canSerialize()` gate and
/// `target.isAlive()` come first; a `Mob` additionally becomes
/// persistent (`mob.setPersistenceRequired()`).
///
/// `itemStack.shrink(1)` shrinks the live stack in survival, but
/// `Player.interactOn` swaps in a detached copy before the call when
/// `hasInfiniteMaterials()` (`Player`) — the creative shrink
/// lands on that copy and is discarded. `consume_one`'s creative skip is
/// the same net effect.
pub fn try_name_tag(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    let Some(mc_protocol::item::DataComponent::Component(custom_name)) =
        stack.patch.get(mc_data::components::CUSTOM_NAME)
    else {
        return false; // `customName == null` → PASS.
    };
    let custom_name = custom_name.clone();
    // `target.getType().canSerialize()` (`NameTagItem`).
    let serializable = mob_name(server, eid)
        .and_then(mc_data::entity::EntityType::from_name)
        .map(|t| t.record().can_serialize)
        .unwrap_or(false);
    if !serializable {
        return false;
    }
    // `target.isAlive()` (`NameTagItem`).
    let alive = mob_ref(server, eid).is_some_and(|m| !m.living.dead && m.living.health > 0.0);
    if !alive {
        return false;
    }
    // `target.setCustomName(customName)` — the name lands on the
    // entity record's `customName` (`Entity`) and its
    // synched metadata slot 2; `Mob.setPersistenceRequired()`.
    if let Some(e) = server.entity_of_mut(eid) {
        let name = *custom_name.clone();
        e.custom_name = Some(Box::new(name.clone()));
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            2,
            mc_protocol::metadata::EntityDataValue::OptionalComponent(Some(Box::new(name))),
        ));
        if let EntData::Mob(m) = &mut e.data {
            m.persistence_required = true;
        }
    }
    use_player_item(server, player_id, hand);
    true
}

// ---------------------------------------------------------------------------
// shared accessors
// ---------------------------------------------------------------------------

/// `(width, height)` of a store entity's box.
pub fn entity_dims(server: &beichen_state::ServerState, eid: i32) -> (f32, f32) {
    match server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.dims(),
        _ => (0.6, 1.8),
    }
}

/// `Mob.getEyePosition()`-ish center used for sound broadcasts.
pub fn mob_center(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    let e = server.entity_of(eid)?;
    let (_, h) = entity_dims(server, eid);
    Some(Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0 + h as f64 * 0.5, e.pos.z))
}

/// `Entity.position()` (feet) of a store entity.
pub fn feet_pos(server: &beichen_state::ServerState, eid: i32) -> Option<Vec3> {
    let e = server.entity_of(eid)?;
    let (_, h) = entity_dims(server, eid);
    Some(Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z))
}

/// `MobData.type_name()` of a live store mob.
pub fn mob_name(server: &beichen_state::ServerState, eid: i32) -> Option<&'static str> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(m) => Some(m.type_name()),
        _ => None,
    }
}

/// `Entity.isShiftKeyDown` — the sneak gate (`blocks.rs`
/// owns the item-place copy; this is the mob-interact
/// one).
pub fn player_sneaking(server: &beichen_state::ServerState, player_id: i32) -> bool {
    server.players().players.get(&player_id).map(|p| p.input_shift).unwrap_or(false)
}

/// Borrow a live mob mutably by entity id.
pub fn mob_mut<'a>(server: &'a mut beichen_state::ServerState, eid: i32) -> Option<&'a mut MobData> {
    match &mut server.entity_of_mut(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}

/// Borrow a live mob immutably by entity id.
pub fn mob_ref<'a>(server: &'a beichen_state::ServerState, eid: i32) -> Option<&'a MobData> {
    match &server.entity_of(eid)?.data {
        EntData::Mob(m) => Some(m),
        _ => None,
    }
}

/// `Equippable.equipOnTarget` (`Equippable`) / `Mob.setItemSlotAndDropWhenKilled`
/// (`Mob`): a piece a player puts on a mob goes into the slot as exactly ONE item
/// (`itemStack.split(1)`; `AbstractHorse.equipBodyArmor`, `AbstractHorse`, uses
/// `consumeAndReturn(1, player)`), and the slot's drop becomes guaranteed
/// (`Mob.setGuaranteedDrop`, `Mob` → `drop_chances[slot] = 2.0`,
/// `DropChances.withGuaranteedDrop`, `DropChances`). `Mob.dropCustomDeathLoot`
/// (`Mob`) reads a chance above 1.0 as preserved, so the piece drops even to a
/// non-player kill. Takes the owned held stack by value: the caller never reads it again, and a
/// clone would deep-copy the item's component patch.
pub fn equip_slot_one(m: &mut MobData, slot: usize, mut stack: ItemStack) {
    // `split(1)` of an empty stack stays empty; anything else keeps exactly one item.
    stack.count = stack.count.min(1);
    m.living.equipment[slot] = stack;
    m.living.drop_chances[slot] = 2.0;
}

/// `Player.getItemInHand(hand)`.
pub fn held_stack(server: &beichen_state::ServerState, player_id: i32, hand: u8) -> ItemStack {
    let Some(p) = server.players().players.get(&player_id) else {
        return ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() };
    };
    let slot = beichen_gameplay_world::items::hand_slot(p, hand);
    p.inventory
        .slots
        .get(slot)
        .and_then(|s| s.0.clone())
        .unwrap_or(ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: Default::default() })
}

/// Is the used hand's item in the named `minecraft:item` tag?
pub fn held_is_in_tag(server: &beichen_state::ServerState, player_id: i32, hand: u8, tag: &str) -> bool {
    let stack = held_stack(server, player_id, hand);
    !stack.is_empty() && mc_data::tags::item_contains(tag, stack.item.0)
}

/// `Mob.usePlayerItem` (`Mob`).
pub fn use_player_item(server: &mut beichen_state::ServerState, player_id: i32, hand: u8) {
    beichen_gameplay_world::items::consume_one(server, player_id, hand);
}

/// Replace the used hand's stack (`player.setItemInHand`) for bucket/remainder
/// swaps.
pub fn set_hand_stack(server: &mut beichen_state::ServerState, player_id: i32, hand: u8, stack: ItemStack) {
    beichen_gameplay_world::items::set_hand_stack(server, player_id, hand, stack);
}

/// `Entity.playSound(sound, volume, pitch)` (`Entity`): nothing while the entity is silent (`isSilent()`),
/// else the sound at its feet (`getX/getY/getZ`) on the entity's own `getSoundSource()`
/// [`entity_sound_source`] — NEUTRAL for an animal, HOSTILE for a monster.
pub fn play_mob_sound(server: &beichen_state::ServerState, eid: i32, sound: &str, volume: f32, pitch: f32) {
    if !server.entity_of(eid).is_some_and(|e| !e.silent) {
        return;
    }
    if let Some(pos) = feet_pos(server, eid) {
        let source = entities::entity_sound_source(server, eid);
        entities::broadcast_sound(server, server.entity_level(eid), sound, pos, source, volume, pitch);
    }
}

/// `Mob.playSound(sound)` with the default 1.0/1.0.
pub fn play_mob_sound_default(server: &beichen_state::ServerState, eid: i32, sound: &str) {
    play_mob_sound(server, eid, sound, 1.0, 1.0);
}

/// `Entity.discard()`.
pub fn discard(server: &mut beichen_state::ServerState, eid: i32) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.removed = true;
    }
}

/// Spawn a mob of `name` at `pos` (feet) — the `EntityType.create` + `finalizeSpawn` seam shared
/// with `/summon` (`SummonCommand.createEntity`). The offspring paths use [`spawn_offspring`]:
/// vanilla's `getBreedOffspring`/`spawnOffspringFromSpawnEgg` never run `finalizeSpawn`.
pub fn spawn_mob_at(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, name: &str, pos: Vec3) -> Option<i32> {
    crate::mobs::summon_mob(server, level, name, pos)
}

/// `EntityType.create` + the level insert — the offspring seam of `Animal.spawnChildFromBreeding`
/// (`Animal`) and `SpawnEggItem.spawnOffspringFromSpawnEgg` (`SpawnEggItem`).
///
/// Vanilla builds the child through `getBreedOffspring` (or `EntityType.create`) and adds it with
/// `addFreshEntityWithPassengers`; `finalizeSpawn` never runs, so a child gets no jockey, no group
/// data and no random equipment. `reason` is the Bukkit `SpawnReason` name for the
/// `CreatureSpawnEvent` seam: `"breeding"` for a `getBreedOffspring` child, `"spawn_egg"` for the
/// non-ageable `SPAWN_ITEM_USE` create.
pub fn spawn_offspring(
    server: &mut beichen_state::ServerState,
    level: beichen_state::level::LevelId,
    name: &str,
    pos: Vec3,
    reason: &str,
) -> Option<i32> {
    crate::mobs::spawn_mob_with_reason(server, level, name, pos, reason)
}

// ---------------------------------------------------------------------------
// Animal feeding / breeding
// ---------------------------------------------------------------------------

/// `Animal.mobInteract`'s feeding flow (`Animal`).
///
/// Returns `Some(result)` when the item was food for this animal (and was
/// consumed), `None` when `isFood` is false and the caller should keep going
/// (`super.mobInteract`).
/// `Mob.usePlayerItem` for feeding: fish buckets leave a `water_bucket`
/// (`Axolotl.usePlayerItem` / `AbstractNautilus`), everything else shrinks by 1.
pub fn consume_food_item(server: &mut beichen_state::ServerState, player_id: i32, hand: u8) {
    let stack = held_stack(server, player_id, hand);
    if matches!(
        stack.item.name(),
        "minecraft:cod_bucket"
            | "minecraft:salmon_bucket"
            | "minecraft:tropical_fish_bucket"
            | "minecraft:pufferfish_bucket"
            | "minecraft:tadpole_bucket"
    ) {
        if let Some(wb) = mc_data::item::Item::from_name("minecraft:water_bucket") {
            beichen_gameplay_world::cauldron::create_filled_result(
                server,
                player_id,
                hand,
                ItemStack {
                    item: wb,
                    count: 1,
                    patch: Default::default(),
                },
            );
            return;
        }
    }
    use_player_item(server, player_id, hand);
}

pub fn feed_animal(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
    eat_sound: Option<&str>,
) -> Option<InteractionResult> {
    let (age, can_fall_in_love) = {
        let mob = mob_ref(server, eid)?;
        (mob.age, mob.in_love <= 0)
    };
    if age == 0 && can_fall_in_love {
        let cause = server.players().players.get(&player_id).map(|p| p.identity.uuid);
        set_in_love(server, eid, 600, cause);
        entities::broadcast_entity_event(server, eid, mc_data::entity_event::IN_LOVE_HEARTS);
        consume_food_item(server, player_id, hand);
        if let Some(sound) = eat_sound {
            play_mob_sound_default(server, eid, sound);
        }
        return Some(InteractionResult::SuccessServer);
    }
    if face_can_age_up(server, eid) {
        // `ageUp(getSpeedUpSecondsWhenFeeding(-age), true)`.
        let seconds = (-age / 20) as f32 * 0.1;
        let seconds = seconds as i32;
        if let Some(m) = mob_mut(server, eid) {
            crate::mobs::age_up(m, seconds.max(0), true);
        }
        consume_food_item(server, player_id, hand);
        if let Some(sound) = eat_sound {
            play_mob_sound_default(server, eid, sound);
        }
        return Some(InteractionResult::Success);
    }
    None
}

fn face_can_age_up(server: &beichen_state::ServerState, eid: i32) -> bool {
    mob_ref(server, eid).is_some_and(|m| m.can_age_up())
}

/// `Animal.setInLove` (`Animal`): the cooldown plus, for a player, the
/// `loveCause` reference (`EntityReference.of(player)`) `finalizeSpawnChildFromBreeding` reads.
pub fn set_in_love(server: &mut beichen_state::ServerState, eid: i32, ticks: i32, cause: Option<uuid::Uuid>) {
    if let Some(m) = mob_mut(server, eid) {
        m.in_love = ticks;
        if cause.is_some() {
            m.love_cause = cause;
        }
    }
}

/// `AgeableMob.mobInteract`'s golden-dandelion age lock
/// (`AgeableMob`). Returns true when the item was consumed.
pub fn try_golden_dandelion(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    if stack.is_empty() || stack.item.name() != "minecraft:golden_dandelion" {
        return false;
    }
    let (is_baby, locked) = match mob_ref(server, eid) {
        Some(m) => (m.age < 0, m.age_locked),
        None => return false,
    };
    if !is_baby {
        return false;
    }
    if let Some(m) = mob_mut(server, eid) {
        m.age_locked = !locked;
        m.age = -24000;
        // `this.ageLockParticleTimer = 40` (`AgeableMob`, 26.3) —
        // the pause/reset mob-growth particle burst.
        m.age_lock_particle_timer = 40;
        if m.age_locked {
            m.persistence_required = true;
        }
    }
    use_player_item(server, player_id, hand);
    let snd = if locked {
        "minecraft:item.golden_dandelion.unuse"
    } else {
        "minecraft:item.golden_dandelion.use"
    };
    play_mob_sound_default(server, eid, snd);
    let locked_now = mob_ref(server, eid).is_some_and(|m| m.age_locked);
    push_age_meta(server, eid, locked_now);
    true
}

/// `AgeableMob.AGE_LOCKED` metadata 17 (the golden-dandelion toggle,
/// `AgeableMob`).
pub fn push_age_meta(server: &mut beichen_state::ServerState, eid: i32, _locked: bool) {
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            17,
            mc_protocol::metadata::EntityDataValue::Boolean(_locked),
        ));
    }
}

/// `Animal.spawnChildFromBreeding` (`Animal`) — the breed action.
pub fn spawn_child_from_breeding(server: &mut beichen_state::ServerState, parent_a: i32, parent_b: i32) {
    let Some(name) = mob_name(server, parent_a) else { return };
    let parent_b_name = mob_name(server, parent_b).unwrap_or("");
    // The equine family has its own `getBreedOffspring` overrides
    // (`Horse`, `Donkey`, `Llama`,
    // `Camel`): the child type depends on BOTH parents (horse x
    // donkey -> mule) and the baby inherits the averaged attributes, so it
    // takes the dedicated branch instead of the flat name->type tables.
    if crate::mobs::equine_breed::offspring_type(name, parent_b_name).is_some() {
        spawn_equine_child_from_breeding(server, parent_a, parent_b);
        return;
    }
    let Some(child_type) = crate::mobs::farm::offspring_type(name)
        .or_else(|| crate::mobs::pets::offspring_type(name))
        .or_else(|| crate::mobs::misc::offspring_type(name))
        .or_else(|| crate::mobs::water::offspring_type(name))
    else {
        return;
    };
    let level = server.entity_level(parent_a);
    let pos = {
        let Some(e) = server.entity_of(parent_a) else { return };
        let (_, h) = entity_dims(server, parent_a);
        Vec3::new(e.pos.x, e.pos.y - h as f64 / 2.0, e.pos.z)
    };
    // `getBreedOffspring` + `offspring.setBaby(true); offspring.snapTo(this.getX(), ...)`
    // (`Animal`): the child is created without `finalizeSpawn`.
    let Some(child) = spawn_offspring(server, level, child_type, pos, "breeding") else { return };
    // The child is paired by `spawn_offspring`; the baby age and inherited
    // variant below are written afterwards and resent as one diff.
    let child_before = crate::mobs::MobSyncSnapshot::capture(server, child);
    if let Some(m) = mob_mut(server, child) {
        m.age = -24000;
    }
    // `getBreedOffspring` (`Cow`, `Pig`, `Chicken`, `Wolf`, `Cat`): with a
    // partner of the same family, the baby takes this parent's variant or the partner's on `this.random.nextBoolean()` (the
    // parent's stream, drawn before the breeding XP roll). The sound variant is not inherited (`getBreedOffspring` sets only
    // the variant, and the sound variant comes from save data).
    if parent_b_name == name && matches!(name, "minecraft:cow" | "minecraft:pig" | "minecraft:chicken" | "minecraft:wolf" | "minecraft:cat") {
        let from_parent = server.entity_random(parent_a).map(|rng| rng.next_boolean()).unwrap_or(false);
        let source = if from_parent { parent_a } else { parent_b };
        let variant = crate::mobs::sounds::visual_variant(server, source);
        crate::mobs::sounds::set_visual_variant(server, child, variant);
    }
    // `Frog.spawnChildFromBreeding` (`Frog`): the frog parent is
    // marked pregnant instead of spawning a child (`Activity.LAY_SPAWN` then
    // places the frogspawn). The kid is still finalised by the call above so
    // the XP/cooldown flow is unchanged.
    if name == "minecraft:frog" {
        crate::mobs::frog::on_bred(server, parent_a);
    }
    // `Fox.breed` (`Fox`): the fox child trusts each parent's love cause (`addTrustedEntity`).
    if name == "minecraft:fox" {
        let animal = mob_ref(server, parent_a).and_then(|m| m.love_cause);
        let partner = mob_ref(server, parent_b).and_then(|m| m.love_cause);
        crate::mobs::fox::add_breeding_trust(server, child, animal, partner);
    }
    if let Some(before) = child_before {
        crate::mobs::sync_mob_since(server, child, &before);
    }
    // `finalizeSpawnChildFromBreeding` (`Animal`): the breeding cause — this
    // parent's first, then the partner's — gets `BRED_ANIMALS` before the parents reset.
    let cause = mob_ref(server, parent_a)
        .and_then(|m| m.love_cause)
        .or_else(|| mob_ref(server, parent_b).and_then(|m| m.love_cause));
    if let Some(cause) = cause
        && let Some(eid) = server.players().players.iter().find(|(_, p)| p.identity.uuid == cause).map(|(eid, _)| *eid)
        && let (Some(pa), Some(pb)) = (
            crate::mobs::mob_entity_info(server, parent_a),
            crate::mobs::mob_entity_info(server, parent_b),
        )
    {
        let ch = crate::mobs::mob_entity_info(server, child);
        beichen_gameplay_world::advancements::bred_animals(server, eid, &pa, &pb, ch.as_ref());
    }
    // `finalizeSpawnChildFromBreeding`: both parents to age 6000, love reset,
    // the heart entity event, then the XP orb under MOB_DROPS.
    for parent in [parent_a, parent_b] {
        if let Some(m) = mob_mut(server, parent) {
            m.age = 6000;
            m.in_love = 0;
        }
        entities::broadcast_entity_event(server, parent, mc_data::entity_event::IN_LOVE_HEARTS);
    }
    let mob_drops = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_DROPS,
    );
    if mob_drops {
        // `Animal.spawnChildFromBreeding` (`Animal`) —
        // `this.getRandom().nextInt(7) + 1`, the breeding parent's own
        // `Entity.random` stream.
        let xp = server
            .entity_random(parent_a)
            .map(|rng| rng.next_int(7) + 1)
            .unwrap_or(1);
        entities::spawn_experience_orb_raw(server, level, pos, xp);
    }
}

/// `Mob.checkAndHandleImportantInteractions`'s spawn-egg arm (`Mob`) over
/// `SpawnEggItem.spawnOffspringFromSpawnEgg` (`SpawnEggItem`): a held egg of this mob's type spawns a
/// baby, the egg is used up, and `onOffspringSpawnedFromEgg` runs on the baby. `true` when a baby was made. `false`
/// (no matching egg, or no baby) makes the caller fall through to `super.interact` and `mobInteract`, as vanilla does.
pub fn spawn_egg_offspring(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    let item = stack.item.name();
    if !beichen_gameplay_world::items::is_spawn_egg(item) {
        return false;
    }
    let Some(name) = mob_name(server, eid) else { return false };
    // `spawnsEntity(spawnEggStack, type)` (`SpawnEggItem`): the egg must name this mob's type.
    if beichen_gameplay_world::items::spawn_egg_entity_type(item).as_deref() != Some(name) {
        return false;
    }
    let level = server.entity_level(eid);
    let Some(pos) = feet_pos(server, eid) else { return false };
    let Some(child) = egg_offspring(server, eid, name, level, pos) else { return false };
    // `offspring.setBaby(true)` (`SpawnEggItem`): the child is a baby. For the
    // zombie family `setBaby` is the synched baby flag plus the `minecraft:baby`
    // speed modifier (`Zombie.setBaby`), not an age; ageable mobs take
    // `setAge(-24000)`.
    if let Some(m) = mob_mut(server, child) {
        crate::mobs::set_baby_on_conversion(m);
    }
    // `egg_offspring` paired the child before the baby flag and the inherited
    // variant were written: resend its synched state.
    crate::mobs::broadcast_full_mob_sync(server, child);
    // `spawnEggStack.consume(1, player)` (`SpawnEggItem`).
    use_player_item(server, player_id, hand);
    on_offspring_spawned_from_egg(server, eid, player_id, name, child, level, pos);
    true
}

/// The child `SpawnEggItem.spawnOffspringFromSpawnEgg` makes for `parent`: `getBreedOffspring(level, self)` for an
/// `AgeableMob` (the family tables name the child type of a self-pair, and the equine child keeps the averaged
/// attributes of a self-pair), or `type.create` for a baby-capable non-ageable mob (the zombie family, `Zombie`).
/// `None` where the port has no such child.
fn egg_offspring(server: &mut beichen_state::ServerState, parent: i32, name: &'static str, level: beichen_state::level::LevelId, pos: Vec3) -> Option<i32> {
    if name == "minecraft:villager" {
        return crate::mobs::villagers::egg_offspring(server, parent, level, pos);
    }
    if crate::mobs::equine_breed::offspring_type(name, name).is_some() {
        return crate::mobs::equine_breed::breed_equine(server, parent, parent);
    }
    let ageable = crate::mobs::farm::offspring_type(name)
        .or_else(|| crate::mobs::pets::offspring_type(name))
        .or_else(|| crate::mobs::misc::offspring_type(name))
        .or_else(|| crate::mobs::water::offspring_type(name));
    if let Some(child_type) = ageable {
        // `getBreedOffspring(level, this)` (`SpawnEggItem`) — BREEDING.
        let child = spawn_offspring(server, level, child_type, pos, "breeding")?;
        inherit_single_parent_variant(server, parent, child, name);
        return Some(child);
    }
    // The zombie family: `type.create(level, SPAWN_ITEM_USE)` (`SpawnEggItem`).
    if matches!(
        name,
        "minecraft:zombie"
            | "minecraft:husk"
            | "minecraft:drowned"
            | "minecraft:zombie_villager"
            | "minecraft:zombified_piglin"
    ) {
        return spawn_offspring(server, level, name, pos, "spawn_egg");
    }
    None
}

/// Copy the parent's inheritable variant fields onto a spawn-egg baby for
/// non-equine variant species (`getBreedOffspring(level, this)`).
fn inherit_single_parent_variant(
    server: &mut beichen_state::ServerState,
    parent: i32,
    child: i32,
    name: &str,
) {
    if matches!(
        name,
        "minecraft:cow" | "minecraft:pig" | "minecraft:chicken" | "minecraft:wolf" | "minecraft:cat"
    ) {
        let variant = crate::mobs::sounds::visual_variant(server, parent);
        crate::mobs::sounds::set_visual_variant(server, child, variant);
        return;
    }
    #[derive(Clone, Copy)]
    enum Inherited {
        Sheep(u8),
        Mooshroom(u8),
        Rabbit(i32),
        Fox(i32),
        Axolotl(i32),
        Panda(u8, u8),
        Goat(bool),
        Frog(i32),
    }
    let inherited = mob_ref(server, parent).and_then(|m| match &m.variant {
        MobVariant::Sheep { color, .. } => Some(Inherited::Sheep(*color)),
        MobVariant::Mooshroom { variant, .. } => Some(Inherited::Mooshroom(*variant)),
        MobVariant::Rabbit { variant, .. } => Some(Inherited::Rabbit(*variant)),
        MobVariant::Fox { kind, .. } => Some(Inherited::Fox(*kind)),
        MobVariant::Axolotl { variant, .. } => Some(Inherited::Axolotl(*variant)),
        MobVariant::Panda { main_gene, hidden_gene, .. } => Some(Inherited::Panda(*main_gene, *hidden_gene)),
        MobVariant::Goat { screaming, .. } => Some(Inherited::Goat(*screaming)),
        MobVariant::Frog { variant, .. } => Some(Inherited::Frog(*variant)),
        _ => None,
    });
    let Some(inherited) = inherited else { return };
    if let Some(cm) = mob_mut(server, child) {
        match (inherited, &mut cm.variant) {
            (Inherited::Sheep(pc), MobVariant::Sheep { color, .. }) => *color = pc,
            (Inherited::Mooshroom(pv), MobVariant::Mooshroom { variant, .. }) => *variant = pv,
            (Inherited::Rabbit(pv), MobVariant::Rabbit { variant, .. }) => *variant = pv,
            (Inherited::Fox(pk), MobVariant::Fox { kind, .. }) => *kind = pk,
            (Inherited::Axolotl(pv), MobVariant::Axolotl { variant, .. }) => *variant = pv,
            (Inherited::Panda(pm, ph), MobVariant::Panda { main_gene, hidden_gene, .. }) => {
                *main_gene = pm;
                *hidden_gene = ph;
            }
            (Inherited::Goat(ps), MobVariant::Goat { screaming, .. }) => *screaming = ps,
            (Inherited::Frog(pv), MobVariant::Frog { variant, .. }) => *variant = pv,
            _ => {}
        }
    }
}

/// `Fox.onOffspringSpawnedFromEgg` (`Fox`): `offspring.addTrustedEntity(spawner)`. `Zombie.onOffspringSpawnedFromEgg`
/// (`Zombie`): `setCanPickUpLoot(random.nextFloat() < 0.55F * difficultyModifier)`, the parent's own random and the
/// difficulty at the baby's block. The base `Mob.onOffspringSpawnedFromEgg` (`Mob`) is empty.
fn on_offspring_spawned_from_egg(
    server: &mut beichen_state::ServerState,
    parent: i32,
    player_id: i32,
    name: &str,
    child: i32,
    level: beichen_state::level::LevelId,
    pos: Vec3,
) {
    match name {
        "minecraft:fox" => {
            let Some(spawner) = server.players().players.get(&player_id).map(|p| p.identity.uuid) else { return };
            crate::mobs::fox::trust_spawner(server, child, spawner);
        }
        "minecraft:zombie" | "minecraft:husk" | "minecraft:drowned" | "minecraft:zombie_villager" | "minecraft:zombified_piglin" => {
            let roll = server.entity_random(parent).map(|r| r.next_f32()).unwrap_or(0.0);
            let block = mc_data::math::BlockPos::new(pos.x.floor() as i32, pos.y.floor() as i32, pos.z.floor() as i32);
            let modifier = crate::spawning::difficulty_instance(server, level, block).special_multiplier();
            if let Some(m) = mob_mut(server, child) {
                m.can_pick_up_loot = roll < 0.55 * modifier;
            }
        }
        _ => {}
    }
}

/// The equine half of `Animal.spawnChildFromBreeding` (`Animal`):
/// `spawn_equine_child` spawns the child with the inherited attributes, then the
/// shared `finalizeSpawnChildFromBreeding` tail runs (`BRED_ANIMALS`, the
/// parents' age reset, the heart event, the XP orb).
fn spawn_equine_child_from_breeding(server: &mut beichen_state::ServerState, parent_a: i32, parent_b: i32) {
    let Some(child) = crate::mobs::equine_breed::breed_equine(server, parent_a, parent_b)
    else {
        return;
    };
    // The foal was paired before its baby age and inherited coat/markings were
    // written by `breed_equine`.
    crate::mobs::broadcast_full_mob_sync(server, child);
    let level = server.entity_level(parent_a);
    let pos = server
        .entity_of(child)
        .map(|e| e.feet_pos())
        .unwrap_or(Vec3::ZERO);
    // `finalizeSpawnChildFromBreeding` (`Animal`): the breeding
    // cause — this parent's first, then the partner's — gets `BRED_ANIMALS`.
    let cause = mob_ref(server, parent_a)
        .and_then(|m| m.love_cause)
        .or_else(|| mob_ref(server, parent_b).and_then(|m| m.love_cause));
    if let Some(cause) = cause
        && let Some(eid) = server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.uuid == cause)
            .map(|(eid, _)| *eid)
        && let (Some(pa), Some(pb)) = (
            crate::mobs::mob_entity_info(server, parent_a),
            crate::mobs::mob_entity_info(server, parent_b),
        )
    {
        let ch = crate::mobs::mob_entity_info(server, child);
        beichen_gameplay_world::advancements::bred_animals(server, eid, &pa, &pb, ch.as_ref());
    }
    for parent in [parent_a, parent_b] {
        if let Some(m) = mob_mut(server, parent) {
            m.age = 6000;
            m.in_love = 0;
        }
        entities::broadcast_entity_event(server, parent, mc_data::entity_event::IN_LOVE_HEARTS);
    }
    let mob_drops = beichen_world::gamerules::get_bool(
        &server.core().gamerules,
        beichen_world::gamerules::rules::MOB_DROPS,
    );
    if mob_drops {
        // `Animal.spawnChildFromBreeding` (`Animal`) —
        // `this.getRandom().nextInt(7) + 1`.
        let xp = server
            .entity_random(parent_a)
            .map(|rng| rng.next_int(7) + 1)
            .unwrap_or(1);
        entities::spawn_experience_orb_raw(server, level, pos, xp);
    }
}

// ---------------------------------------------------------------------------
// shearing / dyeing / bucketing
// ---------------------------------------------------------------------------

/// `Sheep.mobInteract` shears branch (`Sheep`) +
/// `Sheep.shear`.
pub fn try_shear_sheep(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:shears" {
        return false;
    }
    shear_sheep(server, eid, Some((player_id, hand)), &stack)
}

/// `Sheep.shear` with the `mobInteract` hurt when a player shears. `user` is `None` for a dispenser,
/// which hurts the shears itself (`ShearsDispenseItemBehavior.execute`).
pub fn shear_sheep(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>, tool: &ItemStack) -> bool {
    let Some(mob) = mob_ref(server, eid) else { return false };
    let MobVariant::Sheep { sheared, color } = mob.variant else { return false };
    if sheared || mob.age < 0 || mob.living.dead || mob.living.health <= 0.0 {
        return false;
    }
    play_mob_sound_default(server, eid, "minecraft:entity.sheep.shear");
    // `dropFromShearingLootTable(level, SHEAR_SHEEP, tool, …)`.
    for stack in shear_drops(server, eid, &color, tool) {
        let n = stack.count.max(1);
        for _ in 0..n {
            let mut one = stack.clone();
            one.count = 1;
            // `Sheep.shear` (`Sheep`): `spawnAtLocation(l, drop.copyWithCount(1), 1.0F)` at the
            // sheep's FEET + 1.0, then the sheep's own random nudges the item's velocity.
            let Some(feet) = feet_pos(server, eid) else { continue };
            let level = server.entity_level(eid);
            let Some(item) = entities::spawn_at_location_offset(server, eid, level, feet, 1.0, one) else { continue };
            let (dx, dy, dz) = match server.entity_random(eid) {
                Some(r) => {
                    let dx = (r.next_f32() - r.next_f32()) * 0.1;
                    let dy = r.next_f32() * 0.05;
                    let dz = (r.next_f32() - r.next_f32()) * 0.1;
                    (f64::from(dx), f64::from(dy), f64::from(dz))
                }
                None => (0.0, 0.0, 0.0),
            };
            if let Some(e) = server.entity_of_mut(item) {
                e.vel = Vec3::new(e.vel.x + dx, e.vel.y + dy, e.vel.z + dz);
            }
        }
    }
    if let Some(MobData { variant: MobVariant::Sheep { sheared, .. }, .. }) = mob_mut(server, eid) {
        *sheared = true;
    }
    push_sheep_wool_meta(server, eid);
    if let Some((player_id, hand)) = user {
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
    }
    true
}

/// `SnowGolem.mobInteract` shears branch (`SnowGolem`) +
/// `SnowGolem.shear`: the pumpkin comes off, the shear loot drops
/// at eye height, and the shears lose one durability. `readyForShearing` is
/// `hasPumpkin`.
pub fn try_shear_snow_golem(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let stack = held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:shears" {
        return false;
    }
    shear_snow_golem(server, eid, Some((player_id, hand)), &stack)
}

/// `SnowGolem.shear` with the `mobInteract` hurt when a player shears (`user`).
pub fn shear_snow_golem(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>, tool: &ItemStack) -> bool {
    let Some(mob) = mob_ref(server, eid) else { return false };
    if !crate::mobs::snowgolem::has_pumpkin(mob) {
        return false;
    }
    play_mob_sound_default(server, eid, "minecraft:entity.snow_golem.shear");
    if let Some(MobData { variant: MobVariant::SnowGolem { pumpkin }, .. }) = mob_mut(server, eid) {
        *pumpkin = false;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        // `DATA_PUMPKIN_ID` (`SnowGolem`) with bit 16 cleared.
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Byte(0),
        ));
    }
    let info = mc_loot::EntityInfo {
        type_name: Some("minecraft:snow_golem"),
        is_living: true,
        ..Default::default()
    };
    let drops = shearing_drops(server, eid, "minecraft:shearing/snow_golem", &info, tool);
    if let Some(feet) = feet_pos(server, eid) {
        let level = server.entity_level(eid);
        // `SnowGolem.shear` → `spawnAtLocation(l, drop, this.getEyeHeight())` (`SnowGolem`).
        for drop in drops {
            entities::spawn_at_location_offset(server, eid, level, feet, crate::mobs::snowgolem::EYE_HEIGHT, drop);
        }
    }
    if let Some((player_id, hand)) = user {
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
    }
    true
}

/// `Bogged.mobInteract`'s shears branch (`Bogged`): a held shears on a ready bogged shears it
/// (`shear(level, PLAYERS, tool)`), then `gameEvent(SHEAR, player)` at the bogged's feet with the player as source.
/// The shears' durability loss is the core's `hurt_hand` (`hurtAndBreak(1, player, hand)`).
pub fn try_shear_bogged(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    use beichen_world::LevelAccess as _;
    let stack = held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:shears" {
        return false;
    }
    if !shear_bogged(server, eid, Some((player_id, hand)), &stack) {
        return false;
    }
    if let (Some(feet), Some(level)) = (feet_pos(server, eid), server.entity_of(eid).map(|e| e.level)) {
        server.level_ctx(level).game_event(
            beichen_world::game_event::GameEvent::SHEAR,
            feet,
            beichen_world::game_event::GameEventCtx::of_source(Some(player_id)),
        );
    }
    true
}

/// `Bogged.shear` (`Bogged`) and `readyForShearing` = `!isSheared()`: the shear sound, the
/// `BOGGED_SHEAR` loot dropped `bbHeight` up (`spawnAtLocation(l, drop, getBbHeight())`), and the sheared flag
/// (`DATA_SHEARED`, metadata 16). `user` as for the sheep.
pub fn shear_bogged(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>, tool: &ItemStack) -> bool {
    let Some(mob) = mob_ref(server, eid) else { return false };
    let sheared = match mob.variant {
        MobVariant::Bogged { sheared } => sheared,
        _ => return false,
    };
    if sheared || mob.living.dead || mob.living.health <= 0.0 {
        return false;
    }
    let (_, height) = mob.dims();
    play_mob_sound_default(server, eid, "minecraft:entity.bogged.shear");
    let info = mc_loot::EntityInfo {
        type_name: Some("minecraft:bogged"),
        is_living: true,
        ..Default::default()
    };
    let drops = shearing_drops(server, eid, "minecraft:shearing/bogged", &info, tool);
    if let Some(feet) = feet_pos(server, eid) {
        let level = server.entity_level(eid);
        // `Bogged.shear` → `spawnAtLocation(l, drop, this.getBbHeight())` (`Bogged`).
        for drop in drops {
            entities::spawn_at_location_offset(server, eid, level, feet, height as f64, drop);
        }
    }
    if let Some(MobData { variant: MobVariant::Bogged { sheared }, .. }) = mob_mut(server, eid) {
        *sheared = true;
    }
    if let Some(e) = server.entity_of_mut(eid) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            16,
            mc_protocol::metadata::EntityDataValue::Boolean(true),
        ));
    }
    if let Some((player_id, hand)) = user {
        beichen_gameplay_world::items::hurt_hand(server, player_id, hand, 1);
    }
    true
}

/// Shear one mob with the `Shearable` contract (`Shearable.shear` + `readyForShearing`): sheep, snow golem,
/// mooshroom and bogged. Returns false for a mob that is not shearable or not ready. `user` as for the sheep.
pub fn shear_mob(server: &mut beichen_state::ServerState, eid: i32, user: Option<(i32, u8)>, tool: &ItemStack) -> bool {
    let variant = match mob_ref(server, eid) {
        Some(m) => match m.variant {
            MobVariant::Sheep { .. } => 0,
            MobVariant::SnowGolem { .. } => 1,
            MobVariant::Mooshroom { .. } => 2,
            MobVariant::Bogged { .. } => 3,
            _ => return false,
        },
        None => return false,
    };
    match variant {
        0 => shear_sheep(server, eid, user, tool),
        1 => shear_snow_golem(server, eid, user, tool),
        2 => crate::mobs::farm::shear_mooshroom(server, eid, user, tool),
        _ => shear_bogged(server, eid, user, tool),
    }
}

/// `ShearsDispenseItemBehavior.tryShearEntity` (`ShearsDispenseItemBehavior:…`): the first shearable mob in the
/// cell that is ready is sheared with no user, and `SHEAR` fires at the cell. Returns whether one was sheared.
pub fn shear_mob_in_cell(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, cell: mc_data::math::BlockPos, tool: &ItemStack) -> bool {
    let area = mc_data::math::Aabb::new(cell.x as f64, cell.y as f64, cell.z as f64, cell.x as f64 + 1.0, cell.y as f64 + 1.0, cell.z as f64 + 1.0);
    let candidates: Vec<i32> = server
        .level(level)
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, beichen_player::entity::store::EntData::Mob(_)))
        .filter(|e| beichen_gameplay_world::piston_entities::store_box(e).intersects(&area))
        .map(|e| e.eid)
        .collect();
    for eid in candidates {
        if shear_mob(server, eid, None, tool) {
            beichen_world::LevelAccess::game_event_at(&mut server.level_ctx(level), 
                beichen_world::game_event::GameEvent::SHEAR,
                cell,
                beichen_world::game_event::GameEventCtx::default(),
            );
            return true;
        }
    }
    false
}

/// `minecraft:shearing/sheep` with the colour component (`Sheep.getLootTable`).
fn shear_drops(server: &mut beichen_state::ServerState, eid: i32, color: &u8, tool: &ItemStack) -> Vec<ItemStack> {
    let components = |name: &str| -> Option<serde_json::Value> {
        if name == "minecraft:sheep/color" {
            Some(serde_json::Value::String(dye_name(*color).to_string()))
        } else {
            None
        }
    };
    let info = mc_loot::EntityInfo {
        type_name: Some("minecraft:sheep"),
        is_living: true,
        sheared: Some(false),
        components: Some(&components),
        ..Default::default()
    };
    shearing_drops(server, eid, "minecraft:shearing/sheep", &info, tool)
}

/// `LivingEntity.dropFromShearingLootTable`: the loot of `table_name` for the
/// sheared entity described by `info`.
pub fn shearing_drops(server: &mut beichen_state::ServerState, eid: i32, table_name: &str, info: &mc_loot::EntityInfo, tool: &ItemStack) -> Vec<ItemStack> {
    let tables = server.core().loot_tables.clone();
    let Some(table) = tables.get(table_name) else { return Vec::new() };
    let modifiers = server.core().item_modifiers.clone();
    let predicates = server.core().predicates.clone();
    let enchantments = server.core().enchantments.clone();
    let level = server.entity_level(eid);
    let raining = server.core().weather_rain;
    let thundering = server.core().weather_thunder;
    let day_time = server.level(level).world.level_dat.time_of_day;
    let ctx = mc_loot::LootContext {
        item_modifiers: Some(&modifiers),
        predicates: Some(&predicates),
        this_entity: Some(info),
        origin: feet_pos(server, eid).map(|p| [p.x, p.y, p.z]),
        tool: Some(tool),
        raining: Some(raining),
        thundering: Some(thundering),
        day_time: Some(day_time),
        ..Default::default()
    };
    let sequence = tables.named_random_sequence(table_name);
    let mut stream = server.take_loot_stream(level, sequence.as_deref());
    let drops = mc_loot::eval_table_with_tables_and_enchantments(
        table,
        &ctx,
        Some(&tables),
        &enchantments,
        &mut stream.rng(),
    );
    server.put_loot_stream(level, stream);
    drops
}

/// `Sheep.DATA_WOOL_ID` metadata 18 after a shear/colour change.
pub fn push_sheep_wool_meta(server: &mut beichen_state::ServerState, eid: i32) {
    let value = match mob_ref(server, eid).map(|m| &m.variant) {
        Some(MobVariant::Sheep { color, sheared }) => {
            Some((color & 15 | if *sheared { 16 } else { 0 }) as i8)
        }
        _ => None,
    };
    if let (Some(v), Some(e)) = (value, server.entity_of_mut(eid)) {
        e.push_meta(mc_protocol::metadata::EntityDataItem::new(
            18,
            mc_protocol::metadata::EntityDataValue::Byte(v),
        ));
    }
}

/// `DyeItem.interactLivingEntity` (`DyeItem`) for sheep.
pub fn try_dye_sheep(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let Some(stack) = (if held_stack(server, player_id, hand).count > 0 {
        Some(held_stack(server, player_id, hand))
    } else {
        None
    }) else {
        return false;
    };
    let Some(dye) = dye_index(stack.item.name()) else { return false };
    let Some(mob) = mob_ref(server, eid) else { return false };
    let MobVariant::Sheep { sheared, color } = mob.variant else { return false };
    if sheared || mob.living.dead || color == dye {
        return false;
    }
    play_mob_sound_default(server, eid, "minecraft:item.dye.use");
    if let Some(MobData { variant: MobVariant::Sheep { color, .. }, .. }) = mob_mut(server, eid) {
        *color = dye;
    }
    push_sheep_wool_meta(server, eid);
    use_player_item(server, player_id, hand);
    true
}

/// `Bucketable.bucketMobPickup` (`Bucketable`): a water bucket in
/// hand (`canBePickedUpWithBucket`, checked by the caller) takes a
/// live bucketable mob — `pickupSound`, `saveToBucketTag` into the stack's
/// `BUCKET_ENTITY_DATA` + `CUSTOM_NAME` (`Bucketable.saveDefaultDataToBucketTag`,
/// ), then `ItemUtils.createFilledResult(..., false)` (`ItemUtils`):
/// survival swaps the hand for the bucket, a creative player keeps the water
/// bucket and gains the mob bucket once. The mob is discarded last.
/// Vanilla has no `fromBucket` refusal here: a bucketed fish can be taken
/// again. `CriteriaTriggers.FILLED_BUCKET` has no port seam and
/// `Leashable.dropLeash` never runs for the six bucketable types
/// (none is `Leashable`).
pub fn try_bucket(server: &mut beichen_state::ServerState, player_id: i32, eid: i32, hand: u8) -> bool {
    let Some(name) = mob_name(server, eid) else { return false };
    let Some(bucket_item) = crate::mobs::water::bucket_item_for(name) else {
        return false;
    };
    let alive = mob_ref(server, eid).is_some_and(|m| !m.living.dead && m.living.health > 0.0);
    if !alive {
        return false;
    }
    play_mob_sound_default(server, eid, crate::mobs::water::pickup_sound(name));
    let Some(tag) = crate::mobs::water::save_to_bucket_tag(server, eid) else {
        return false;
    };
    let custom_name = server.entity_of(eid).and_then(|e| e.custom_name.clone());
    let Some(item) = mc_data::item::Item::from_name(bucket_item) else { return false };
    let mut bucket = ItemStack { item, count: 1, patch: Default::default() };
    bucket
        .patch
        .set(mc_data::components::BUCKET_ENTITY_DATA, mc_protocol::item::DataComponent::Nbt(mc_nbt::Tag::Compound(tag)));
    // `SulfurCube.saveToBucketTag`'s `bucket.copyFrom(SULFUR_CUBE_CONTENT,
    // this)` (`SulfurCube`) — the swallowed item's template
    // (`SulfurCubeContent.ofNonEmpty`, `SulfurCubeContent`).
    let body = mob_ref(server, eid).map(|m| m.living.equipment[SLOT_BODY].clone());
    if let Some(body) = body.filter(|b| !b.is_empty()) {
        bucket.patch.set(mc_data::components::SULFUR_CUBE_CONTENT,
            mc_protocol::item::DataComponent::SulfurCubeContent(Box::new(
                mc_protocol::item::ItemStackTemplate {
                    item: body.item.0 as i32,
                    count: body.count,
                    patch: body.patch.clone(),
                },
            )),
        );
    }
    // `Axolotl/Salmon/TropicalFish.saveToBucketTag`'s `bucket.copyFrom(<variant component>, this)`.
    if let Some(m) = mob_ref(server, eid) {
        crate::mobs::water::save_variant_components(m, &mut bucket);
    }
    if let Some(name) = custom_name {
        bucket.patch.set(mc_data::components::CUSTOM_NAME, mc_protocol::item::DataComponent::Component(name));
    }
    // `Bucketable.pickupEntity` → `FILLED_BUCKET.trigger(serverPlayer, bucket)` (`Bucketable`).
    beichen_gameplay_world::advancements::filled_bucket(server, player_id, &bucket);
    beichen_gameplay_world::cauldron::create_filled_result_with(server, player_id, hand, bucket, false);
    beichen_gameplay_world::leash::drop_leash(server, eid, true);
    discard(server, eid);
    true
}

/// `AbstractCow.mobInteract` (`AbstractCow`).
pub fn try_milk(
    server: &mut beichen_state::ServerState,
    player_id: i32,
    eid: i32,
    hand: u8,
    result_item: &str,
    sound: &str,
) -> bool {
    let stack = held_stack(server, player_id, hand);
    if stack.item.name() != "minecraft:bucket" {
        return false;
    }
    let is_cow_family = matches!(
        mob_ref(server, eid).map(|m| &m.variant),
        Some(MobVariant::Cow { .. }) | Some(MobVariant::Mooshroom { .. })
    );
    if !is_cow_family || mob_ref(server, eid).is_some_and(|m| m.age < 0) {
        return false;
    }
    play_mob_sound_default(server, eid, sound);
    if let Some(item) = mc_data::item::Item::from_name(result_item) {
        beichen_gameplay_world::cauldron::create_filled_result(server, player_id, hand, ItemStack { item, count: 1, patch: Default::default() });
    }
    true
}

// ---------------------------------------------------------------------------
// taming (TamableAnimal)
// ---------------------------------------------------------------------------

/// `TamableAnimal.isTame()`/`setTame` — the `DATA_FLAGS_ID` bit 2.
pub fn is_tame(mob: &MobData) -> bool {
    matches!(
        &mob.variant,
        MobVariant::Wolf { tame, .. } | MobVariant::Cat { tame, .. } | MobVariant::Parrot { tame, .. } if *tame
    )
}

/// `TamableAnimal.tame` side effects: the tame flag + owner reference.
pub fn set_owner(server: &mut beichen_state::ServerState, eid: i32, owner: Option<Uuid>) {
    if let Some(m) = mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Wolf { tame, owner: o, sitting, .. }
            | MobVariant::Cat { tame, owner: o, sitting, .. }
            | MobVariant::Parrot { tame, owner: o, sitting, .. } => {
                *tame = owner.is_some();
                *o = owner;
                if owner.is_none() {
                    *sitting = false;
                }
            }
            _ => {}
        }
    }
}

/// `TamableAnimal.isOrderedToSit()` toggle (`Wolf.mobInteract`'s sit branch).
pub fn toggle_sitting(server: &mut beichen_state::ServerState, eid: i32) -> bool {
    let mut now = false;
    if let Some(m) = mob_mut(server, eid) {
        match &mut m.variant {
            MobVariant::Wolf { sitting, .. }
            | MobVariant::Cat { sitting, .. }
            | MobVariant::Parrot { sitting, .. }
            | MobVariant::Ocelot { sitting, .. } => {
                *sitting = !*sitting;
                now = *sitting;
            }
            _ => {}
        }
    }
    now
}

// ---------------------------------------------------------------------------
// dye colours
// ---------------------------------------------------------------------------

/// `DyeColor.getId()` → registry name (`sheep/color` component codec).
pub fn dye_name(id: u8) -> &'static str {
    const NAMES: [&str; 16] = [
        "white",
        "orange",
        "magenta",
        "light_blue",
        "yellow",
        "lime",
        "pink",
        "gray",
        "light_gray",
        "cyan",
        "purple",
        "blue",
        "brown",
        "green",
        "red",
        "black",
    ];
    NAMES[(id & 15) as usize]
}

/// `DyeColor` item name (`minecraft:red_dye`) → id.
pub fn dye_index(item: &str) -> Option<u8> {
    const NAMES: [&str; 16] = [
        "white",
        "orange",
        "magenta",
        "light_blue",
        "yellow",
        "lime",
        "pink",
        "gray",
        "light_gray",
        "cyan",
        "purple",
        "blue",
        "brown",
        "green",
        "red",
        "black",
    ];
    let short = item.strip_prefix("minecraft:")?.strip_suffix("_dye")?;
    NAMES.iter().position(|n| *n == short).map(|i| i as u8)
}

fn is_dye(item: &str) -> bool {
    dye_index(item).is_some()
}
