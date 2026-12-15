//! Cauldron interactions — port of
//! `CauldronInteraction` +
//! `CauldronInteractions` (26.1) and `BottleItem.use`'s water-source
//! path.
//!
//! `AbstractCauldronBlock.useItemOn` (`AbstractCauldronBlock`)
//! dispatches on the held stack: tags first, then the item, then DEFAULT
//! (TRY_WITH_EMPTY_HAND). Ported: the EMPTY/WATER/LAVA/POWDER_SNOW bucket
//! and bottle paths, filled-bucket topping/replacement across contents,
//! and the water-cauldron washes (dyed leather, patterned banners, dyed
//! shulker boxes).

use crate::host::WorldOps as _;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};

use beichen_world::LevelAccess as _;
use beichen_state::entity_util::InteractionResult;
use beichen_state::misc_state::SoundSource;

/// `minecraft:potion` with `potion_contents = water` — what a filled bottle
/// becomes (`PotionContents.createItemStack(Items.POTION, Potions.WATER)`).
pub fn water_potion() -> Option<ItemStack> {
    let item = mc_data::item::Item::from_name("minecraft:potion")?;
    let potion = mc_data::registry::protocol_id("minecraft:potion", "minecraft:water")?;
    let mut patch = DataComponentPatch::default();
    patch.set(mc_data::components::POTION_CONTENTS,
        DataComponent::PotionContents(PotionContents {
            potion: Some(potion),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
    );
    Some(ItemStack { item, count: 1, patch })
}

/// Is `stack` a potion of water (`potion.is(Potions.WATER)`)? `PotionContents.is(holder)` is
/// `isPotionWithoutCustomEffects() && potion.is(holder)` (`PotionContents`), so a
/// water potion with custom effects does not count.
pub fn is_water_potion(stack: &ItemStack) -> bool {
    if stack.item.name() != "minecraft:potion" {
        return false;
    }
    match stack.patch.get(mc_data::components::POTION_CONTENTS) {
        Some(DataComponent::PotionContents(pc)) => {
            pc.custom_effects.is_empty()
                && pc
                    .potion
                    .and_then(|id| mc_data::registry::entry_name("minecraft:potion", id))
                    .is_some_and(|n| n == "minecraft:water")
        }
        _ => false,
    }
}

/// `ItemUtils.createFilledResult(itemStack, player, newItemStack)`
/// (`ItemUtils` = the 4-arg form with `limitCreativeStackSize =
/// true`).
pub fn create_filled_result(server: &mut beichen_state::ServerState, eid: i32, hand: u8, new_stack: ItemStack) {
    create_filled_result_with(server, eid, hand, new_stack, true);
}

/// `ItemUtils.createFilledResult(itemStack, player, newItemStack,
/// limitCreativeStackSize)` (`ItemUtils`): with the limit, a
/// creative player keeps the held item and gains the new stack once (only
/// if the inventory lacks it). Otherwise consume one of the held stack
/// (a creative no-op, `ItemStack.consume`); replace the hand when it
/// emptied, else add the new stack to the inventory (drop on overflow).
pub fn create_filled_result_with(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    new_stack: ItemStack,
    limit_creative_stack_size: bool,
) {
    let creative = server
        .players().players
        .get(&eid)
        .map(|p| p.gamemode == beichen_player::GAMEMODE_CREATIVE)
        .unwrap_or(false);
    if limit_creative_stack_size && creative {
        let has = server
            .players().players
            .get(&eid)
            .map(|p| p.inventory.slots.iter().any(|s| s.0.as_ref().is_some_and(|s| beichen_menu::same_item_same_components(s, &new_stack))))
            .unwrap_or(false);
        if !has {
            // The creative-limited branch ignores an add failure; only the
            // survival branch drops overflow (`ItemUtils`).
            if let Some(p) = server.players_mut().players.get_mut(&eid) {
                let _ = p.inventory.add(new_stack);
            }
        }
        return;
    }
    crate::items::consume_one(server, eid, hand);
    let empty = crate::items::held_stack_is_empty(server, eid, hand);
    if empty {
        crate::items::set_hand_stack(server, eid, hand, new_stack);
    } else {
        let left = server.players_mut().players.get_mut(&eid).and_then(|p| p.inventory.add(new_stack));
        if let Some(left) = left {
            crate::entities::drop_item_from_player(
                server,
                eid,
                left,
                false,
                false,
                crate::entities::Prediction::Predicted,
            );
        }
    }
}

/// Swap the held stack in place (no consumption) — `player.setItemInHand`.
pub fn set_hand(server: &mut beichen_state::ServerState, eid: i32, hand: u8, stack: ItemStack) {
    crate::items::set_hand_stack(server, eid, hand, stack);
}

/// `AbstractCauldronBlock.useItemOn` — the arm's `InteractionResult`: `CONSUME`
/// for an under-water lava or powder-snow fill, `TRY_WITH_EMPTY_HAND` when
/// nothing applies (the empty-hand interaction runs next). Filled buckets
/// dispatch ahead of the per-content arms (`CauldronInteractions.emptyBucket`
/// is registered for every content); the water arm then handles bucket/
/// bottle extraction, water-potion topping and the dye washes.
pub fn use_cauldron(server: &mut beichen_state::ServerState, eid: i32, hand: u8, pos: BlockPos, stack: &ItemStack) -> InteractionResult {
    // The cauldron lives in the acting player's level (nether/end cauldrons
    // must not read or write the overworld).
    let lvl = server.player_level(eid);
    let state = server.level(lvl).world.block_state(pos);
    let name = state.block().name();
    let level = state.property("level").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
    let held = stack.item.name();
    // A filled bucket replaces any content, even the same fluid at maximum
    // level. Only lava and powder snow refuse to empty under water.
    let fill = match held {
        "minecraft:water_bucket" => Some(("minecraft:water_cauldron", "minecraft:item.bucket.empty")),
        "minecraft:lava_bucket" => Some(("minecraft:lava_cauldron", "minecraft:item.bucket.empty_lava")),
        "minecraft:powder_snow_bucket" => Some(("minecraft:powder_snow_cauldron", "minecraft:item.bucket.empty_powder_snow")),
        _ => None,
    };
    if let Some((target, sound)) = fill {
        if held != "minecraft:water_bucket"
            && server.level(lvl).world.block_state(BlockPos::new(pos.x, pos.y + 1, pos.z)).physics().waterlogged
        {
            return InteractionResult::Consume;
        }
        let props: &[(&str, &str)] = if target == "minecraft:lava_cauldron" { &[] } else { &[("level", "3")] };
        set_block_name(server, lvl, pos, target, props);
        create_filled_result(server, eid, hand, bucket());
        play_block_sound(server, lvl, pos, sound);
        cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PLACE, pos);
        crate::statistics::award(server, eid, "minecraft:fill_cauldron");
        crate::statistics::award_item_used(server, eid, held);
        return InteractionResult::Success;
    }
    if matches!(name, "minecraft:cauldron" | "minecraft:water_cauldron") && level < 3 && is_water_potion(stack) {
        let next = ["1", "2", "3"][level as usize];
        set_block_name(server, lvl, pos, "minecraft:water_cauldron", &[("level", next)]);
        create_filled_result(server, eid, hand, glass_bottle());
        play_block_sound(server, lvl, pos, "minecraft:item.bottle.empty");
        cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PLACE, pos);
        crate::statistics::award(server, eid, "minecraft:use_cauldron");
        // The water top-up arm reads the original stack *after* consumption.
        // On the last survival potion its item is now air. The empty-cauldron
        // arm, in contrast, captures the potion before exchanging it.
        let consumed_last = level > 0 && stack.count == 1
            && server.players().players.get(&eid).is_some_and(|p| p.gamemode != beichen_player::GAMEMODE_CREATIVE);
        crate::statistics::award_item_used(server, eid, if consumed_last { "minecraft:air" } else { held });
        return InteractionResult::Success;
    }
    match name {
        "minecraft:water_cauldron" => match held {
            "minecraft:bucket" => {
                if level != 3 {
                    return InteractionResult::TryWithEmptyHand; // `canFill` false → TRY_WITH_EMPTY_HAND
                }
                set_block_name(server, lvl, pos, "minecraft:cauldron", &[]);
                create_filled_result(server, eid, hand, named("minecraft:water_bucket"));
                play_block_sound(server, lvl, pos, "minecraft:item.bucket.fill");
                // `CauldronInteractions.fillBucket`.
                cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PICKUP, pos);
                crate::statistics::award(server, eid, "minecraft:use_cauldron");
                crate::statistics::award_item_used(server, eid, held);
                InteractionResult::Success
            }
            "minecraft:glass_bottle" => {
                lower_fill_level(server, lvl, pos, level);
                let bottle = water_potion().unwrap_or_else(empty_stack);
                create_filled_result(server, eid, hand, bottle);
                play_block_sound(server, lvl, pos, "minecraft:item.bottle.fill");
                // `CauldronInteractions` (the WATER/GLASS_BOTTLE arm).
                cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PICKUP, pos);
                crate::statistics::award(server, eid, "minecraft:use_cauldron");
                crate::statistics::award_item_used(server, eid, held);
                InteractionResult::Success
            }
            _ => wash(server, eid, hand, pos, level, stack),
        },
        "minecraft:lava_cauldron" => {
            if held == "minecraft:bucket" {
                set_block_name(server, lvl, pos, "minecraft:cauldron", &[]);
                create_filled_result(server, eid, hand, named("minecraft:lava_bucket"));
                play_block_sound(server, lvl, pos, "minecraft:item.bucket.fill_lava");
                // `CauldronInteractions.fillBucket`.
                cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PICKUP, pos);
                crate::statistics::award(server, eid, "minecraft:use_cauldron");
                crate::statistics::award_item_used(server, eid, held);
                InteractionResult::Success
            } else {
                InteractionResult::TryWithEmptyHand
            }
        }
        "minecraft:powder_snow_cauldron" => {
            if held == "minecraft:bucket" && level == 3 {
                set_block_name(server, lvl, pos, "minecraft:cauldron", &[]);
                create_filled_result(server, eid, hand, named("minecraft:powder_snow_bucket"));
                play_block_sound(server, lvl, pos, "minecraft:item.bucket.fill_powder_snow");
                // `CauldronInteractions.fillBucket`.
                cauldron_game_event(server, lvl, beichen_world::game_event::GameEvent::FLUID_PICKUP, pos);
                crate::statistics::award(server, eid, "minecraft:use_cauldron");
                crate::statistics::award_item_used(server, eid, held);
                InteractionResult::Success
            } else {
                InteractionResult::TryWithEmptyHand
            }
        }
        _ => InteractionResult::TryWithEmptyHand,
    }
}

fn is_dyed_leather(stack: &ItemStack) -> bool {
    matches!(stack.patch.get(mc_data::components::DYED_COLOR), Some(DataComponent::DyedColor(_)))
        && matches!(
            stack.item.name(),
            "minecraft:leather_helmet"
                | "minecraft:leather_chestplate"
                | "minecraft:leather_leggings"
                | "minecraft:leather_boots"
                | "minecraft:leather_horse_armor"
                | "minecraft:wolf_armor"
        )
}

/// Wash a single item without losing unrelated components such as a
/// shulker's inventory. Only banners can split into two different stacks.
fn wash(
    server: &mut beichen_state::ServerState,
    eid: i32,
    hand: u8,
    pos: BlockPos,
    level: i32,
    stack: &ItemStack,
) -> InteractionResult {
    use mc_data::components::{BANNER_PATTERNS, DYED_COLOR};
    let name = stack.item.name();
    let stat = if name.ends_with("_shulker_box") {
        let mut washed = stack.clone();
        washed.item = mc_data::item::Item::from_name("minecraft:shulker_box").expect("shulker box");
        set_hand(server, eid, hand, washed);
        "minecraft:clean_shulker_box"
    } else if is_dyed_leather(stack) {
        let mut washed = stack.clone();
        washed.patch.clear(DYED_COLOR);
        set_hand(server, eid, hand, washed);
        "minecraft:clean_armor"
    } else if name.ends_with("_banner") {
        let mut washed = stack.clone();
        let Some((_, DataComponent::BannerPatterns(layers))) =
            washed.patch.added_mut().iter_mut().find(|(id, _)| *id == BANNER_PATTERNS)
        else {
            return InteractionResult::TryWithEmptyHand;
        };
        if layers.pop().is_none() {
            return InteractionResult::TryWithEmptyHand;
        }
        if layers.is_empty() {
            washed.patch.clear(BANNER_PATTERNS);
        }
        washed.count = 1;
        create_filled_result(server, eid, hand, washed);
        "minecraft:clean_banner"
    } else {
        return InteractionResult::TryWithEmptyHand;
    };
    let lvl = server.player_level(eid);
    lower_fill_level(server, lvl, pos, level);
    crate::statistics::award(server, eid, stat);
    InteractionResult::Success
}

/// `BottleItem.use` (`BottleItem`): a live `AreaEffectCloud`
/// owned by an `EnderDragon` within the player's box `inflate(2)` yields
/// dragon's breath (`SUCCESS`, `BottleItem`); otherwise clip
/// SOURCE_ONLY and a water hit fills the bottle with a water potion
/// (`SUCCESS`, `BottleItem`). A miss or a non-water hit PASSes.
pub fn use_bottle(server: &mut beichen_state::ServerState, eid: i32, hand: u8) -> InteractionResult {
    if collect_dragon_breath(server, eid, hand) {
        return InteractionResult::Success;
    }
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
    let eye = Vec3::new(pos.x, pos.y + eye_h, pos.z);
    // `getPlayerPOVHitResult` ray: `getViewVector(1.0F)` = `calculateViewVector` (`Entity`).
    let dir = mc_rules::projectile::calculate_view_vector(x_rot, y_rot);
    let to = Vec3::new(eye.x + dir.x * reach, eye.y + dir.y * reach, eye.z + dir.z * reach);
    let blk_level = server.player_level(eid);
    let getter = beichen_player::entity::store::PhysicsWorld { world: &server.level(blk_level).world };
    let Some(hit) = mc_physics::clip_blocks(eye, to, &getter, mc_physics::ShapeMode::Outline, mc_physics::FluidMode::SourceOnly)
    else {
        return InteractionResult::Pass; // MISS (BottleItem).
    };
    let state = server.level(blk_level).world.block_state(hit.pos);
    if !(state.physics().has_fluid && state.physics().fluid_type == mc_data::registry::protocol_id("minecraft:fluid", "minecraft:water").map(|v| v as u16).unwrap_or(u16::MAX)) {
        return InteractionResult::Pass; // BottleItem.
    }
    // `BottleItem.use` (BottleItem): `level.mayInteract` refuses the pickup of a block outside the world border.
    if !server.level(blk_level).border.is_within(hit.pos) {
        return InteractionResult::Pass;
    }
    let Some(potion) = water_potion() else { return InteractionResult::Pass };
    create_filled_result(server, eid, hand, potion);
    play_block_sound(server, blk_level, hit.pos, "minecraft:item.bottle.fill");
    // `BottleItem` — the water hit posts `FLUID_PICKUP` at the
    // clip position with the player as the source.
    cauldron_game_event(server, blk_level, beichen_world::game_event::GameEvent::FLUID_PICKUP, hit.pos);
    InteractionResult::Success
}

/// The dragon's-breath branch of `BottleItem.use` (`BottleItem`):
/// `getEntitiesOfClass(AreaEffectCloud.class, player.getBoundingBox()
/// .inflate(2.0), cloud -> cloud.isAlive() && cloud.getOwner() instanceof
/// EnderDragon)`, first match → `setRadius(radius - 0.5)` (clamped
/// `[0, 32]`, `AreaEffectCloud`), `BOTTLE_FILL_DRAGONBREATH`
/// (`SoundSource.NEUTRAL`) at the player, and the bottle turns into
/// `dragon_breath`.
fn collect_dragon_breath(server: &mut beichen_state::ServerState, eid: i32, hand: u8) -> bool {
    use beichen_player::entity::store::EntData;
    let Some((ppos, lvl)) = server.players().players.get(&eid).map(|p| (p.pos, p.level)) else { return false };
    let pb = beichen_combat::health::player_hitbox(ppos);
    let search = mc_data::math::Aabb::new(
        pb.min_x - 2.0, pb.min_y - 2.0, pb.min_z - 2.0,
        pb.max_x + 2.0, pb.max_y + 2.0, pb.max_z + 2.0,
    );
    let level = server.level(lvl);
    let cloud = level.entities.iter().find_map(|e| {
        if e.removed {
            return None;
        }
        let EntData::AreaCloud { radius, owner, .. } = &e.data else { return None };
        let dragon_owned = owner
            .and_then(|o| level.entities.iter().find(|d| d.eid == o))
            .is_some_and(|d| matches!(d.data, EntData::Dragon(_)));
        let r = *radius as f64;
        let cloud_box = mc_data::math::Aabb::new(
            e.pos.x - r, e.pos.y - 0.25, e.pos.z - r,
            e.pos.x + r, e.pos.y + 0.25, e.pos.z + r,
        );
        (dragon_owned && search.intersects(&cloud_box)).then_some(e.eid)
    });
    let Some(cloud) = cloud else { return false };
    if let Some(e) = server.entity_of_mut(cloud) {
        if let EntData::AreaCloud { radius, .. } = &mut e.data {
            *radius = (*radius - 0.5).clamp(0.0, 32.0);
            let r = *radius;
            e.push_meta(mc_protocol::metadata::EntityDataItem::new(
                8,
                mc_protocol::metadata::EntityDataValue::Float(r),
            ));
            e.meta_rev += 1;
        }
    }
    // `SoundSource.NEUTRAL` (`BottleItem`), then
    // `level.gameEvent(player, FLUID_PICKUP, player.position())`
    //  — the player's own position, not the cloud's.
    crate::entities::broadcast_sound(server, lvl, "minecraft:item.bottle.fill_dragonbreath", ppos, SoundSource::Neutral, 1.0, 1.0);
    server.level_ctx(lvl).game_event(
        beichen_world::game_event::GameEvent::FLUID_PICKUP,
        ppos,
        beichen_world::game_event::GameEventCtx::of_source(Some(eid)),
    );
    create_filled_result(server, eid, hand, named("minecraft:dragon_breath"));
    true
}

fn set_block_name(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, name: &str, props: &[(&str, &str)]) {
    let Some(mut state) = mc_data::block::Block::from_name(name).map(|b| b.default_state()) else { return };
    for (k, v) in props {
        if let Some(ns) = state.with_property(k, v) {
            state = ns;
        }
    }
    server.set_block(
        level,
        pos,
        state,
        beichen_world::update::flags::UPDATE_ALL | beichen_world::update::flags::UPDATE_IMMEDIATE,
    );
}

/// `LayeredCauldronBlock.entityInside` (`LayeredCauldronBlock`) over the water and powder-snow cauldron cells
/// that the entity box `aabb` reaches. The entity-inside shape is `FILLED_SHAPES[level - 1]`, a column
/// `6 + 3 * level` sixteenths tall (`getPixelContentHeight`). A burning entity (`burning`) lowers each cell it is
/// in by one level before the extinguish (`handleEntityOnFireInside`). Returns whether any cauldron cell is
/// touched: the caller's `EXTINGUISH` (`clearFire`) applies then.
pub fn layered_cauldron_inside(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, aabb: mc_data::math::Aabb, burning: bool) -> bool {
    let mut touched = false;
    for x in aabb.min_x.floor() as i32..aabb.max_x.ceil() as i32 {
        for y in aabb.min_y.floor() as i32..aabb.max_y.ceil() as i32 {
            for z in aabb.min_z.floor() as i32..aabb.max_z.ceil() as i32 {
                let pos = BlockPos::new(x, y, z);
                let state = server.level(level).world.block_state(pos);
                let name = state.block().name();
                if name != "minecraft:water_cauldron" && name != "minecraft:powder_snow_cauldron" {
                    continue;
                }
                let Some(fill) = state.property("level").and_then(|l| l.parse::<i32>().ok()) else {
                    continue;
                };
                let top = (6.0 + 3.0 * f64::from(fill)) / 16.0;
                if aabb.min_y >= f64::from(y) + top || aabb.max_y <= f64::from(y) {
                    continue;
                }
                touched = true;
                if burning {
                    lower_fill_level(server, level, pos, fill);
                }
            }
        }
    }
    touched
}

/// `LayeredCauldronBlock.lowerFillLevel` (`LayeredCauldronBlock`) as `handleEntityOnFireInside` calls it
/// : a powder-snow cauldron (`Biome.Precipitation.SNOW`) becomes a water cauldron of the same level first. The
/// level-0 result is the empty cauldron.
fn lower_fill_level(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, fill: i32) {
    let next = fill - 1;
    if next == 0 {
        set_block_name(server, level, pos, "minecraft:cauldron", &[]);
    } else {
        set_block_name(server, level, pos, "minecraft:water_cauldron", &[("level", &next.to_string())]);
    }
    cauldron_game_event(server, level, beichen_world::game_event::GameEvent::BLOCK_CHANGE, pos);
}

/// `level.gameEvent(null, FLUID_PICKUP|FLUID_PLACE, pos)` after a cauldron's
/// sound (`CauldronInteractions`) — the cauldron
/// interactions always pass a `null` source entity, so the vibration carries
/// no subject.
fn cauldron_game_event(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, event: beichen_world::game_event::GameEvent, pos: BlockPos) {
    server.level_ctx(level).game_event_at(
        event,
        pos,
        beichen_world::game_event::GameEventCtx::default(),
    );
}

fn play_block_sound(server: &mut beichen_state::ServerState, level: beichen_state::level::LevelId, pos: BlockPos, sound: &str) {
    crate::entities::broadcast_sound(
        server,
        level,
        sound,
        Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5),
        SoundSource::Blocks,
        1.0,
        1.0,
    );
}

fn named(name: &str) -> ItemStack {
    mc_data::item::Item::from_name(name)
        .map(|item| ItemStack { item, count: 1, patch: DataComponentPatch::default() })
        .unwrap_or_else(empty_stack)
}

fn bucket() -> ItemStack {
    named("minecraft:bucket")
}

fn glass_bottle() -> ItemStack {
    named("minecraft:glass_bottle")
}

fn empty_stack() -> ItemStack {
    ItemStack { item: mc_data::item::Item::AIR, count: 0, patch: DataComponentPatch::default() }
}
