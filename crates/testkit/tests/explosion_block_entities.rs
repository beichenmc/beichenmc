//! A blast's block drops keep the block entity (`BlockBehaviour.onExplosionHit`, `BlockBehaviour`):
//! the loot params carry `LootContextParams.BLOCK_ENTITY` and `state.getDrops(params)` runs,
//! BEFORE `setBlockAndUpdate(pos, Blocks.AIR.defaultBlockState())`. Blocks whose loot table copies
//! components off that block entity therefore drop with them: a shulker box copies `container`
//! (`white_shulker_box.json`) and its `preRemoveSideEffects` is a no-op (`ShulkerBoxBlockEntity`), so a
//! blasted box drops WITH its items; a chest's slots spill once through `BlockEntity.preRemoveSideEffects`
//! (`BlockEntity`) and the chest item drops empty; a banner copies `banner_patterns` and `custom_name`
//! (`white_banner.json`); a cracked decorated pot's `minecraft:sherds` dynamic drop needs the live pot
//! (`DecoratedPotBlock`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::decorated_pot::PotDecorations;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::Text;
use mc_protocol::item::{DataComponent, ItemStack};
use mc_rules::explosion::BlockInteraction;

const BOX: BlockPos = BlockPos::new(0, 201, 0);
const CHEST: BlockPos = BlockPos::new(3, 201, 0);
const BANNER: BlockPos = BlockPos::new(-3, 201, 0);
const POT: BlockPos = BlockPos::new(-3, 201, 3);
/// A blast with no player source: the infested arm ignores the `dropExperience` flag.
const INFESTED: BlockPos = BlockPos::new(-3, 201, -3);
/// A diamond ore (3..=7 xp): the XP arm reads the flag.
const ORE: BlockPos = BlockPos::new(3, 201, -3);
const N: &str = "BlastBot";
/// `minecraft:stripe_top` (a `BannerPattern`) and `minecraft:red` (`DyeColor.RED`, ordinal 14).
const PATTERN: &str = "minecraft:stripe_top";
const RED: i32 = 14;

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn centre(pos: BlockPos) -> Vec3 {
    Vec3::new(pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5)
}

/// `entities::explode_at` with the plain block-destroy interaction (`DESTROY`, no decay) and no source entity.
fn blast(srv: &mut TestServer, pos: BlockPos) {
    entities::explode_at(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(pos),
        1.5,
        "minecraft:explosion",
        BlockInteraction::Destroy,
    );
}

/// The ground stacks, in entity order.
fn dropped_stacks(srv: &TestServer) -> Vec<ItemStack> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.clone()),
            _ => None,
        })
        .collect()
}

/// The first ground stack whose item is `name`.
fn dropped(srv: &TestServer, name: &str) -> Option<ItemStack> {
    dropped_stacks(srv)
        .into_iter()
        .find(|s| s.item.name() == name)
}

/// The total ground count of `name` summed over its stacks.
fn dropped_count(srv: &TestServer, name: &str) -> i32 {
    dropped_stacks(srv)
        .iter()
        .filter(|s| s.item.name() == name)
        .map(|s| s.count)
        .sum()
}

fn item_id(name: &str) -> i32 {
    Item::from_name(name).expect("a known item").0 as i32
}

fn pattern_id() -> i32 {
    mc_data::synced::entry_id("minecraft:banner_pattern", PATTERN)
        .map(i32::from)
        .expect("banner pattern id")
}

/// A box with three diamonds in slot 0 drops as a box carrying them: the loot table's `copy_components`
/// (`container`, `source: block_entity`) reads the block entity that is still there when `getDrops` runs.
#[test]
fn a_blasted_shulker_box_drops_with_its_items() {
    let mut srv = boot();
    srv.cmd("setblock 0 201 0 minecraft:shulker_box");
    srv.cmd("data merge block 0 201 0 {Items:[{Slot:0b, id:\"minecraft:diamond\", count:3}]}");
    assert_eq!(
        srv.block_name(BOX),
        "minecraft:shulker_box",
        "the box is placed"
    );
    blast(&mut srv, BOX);
    assert_eq!(
        srv.block_name(BOX),
        "minecraft:air",
        "the blast removes the box"
    );
    let stack = dropped(&srv, "minecraft:shulker_box").expect("the blast drops the box itself");
    let Some(DataComponent::ContainerContents(slots)) = stack.patch.get_named("container") else {
        panic!("the blasted box dropped empty: it lost its `container` (`copy_components`)");
    };
    assert_eq!(slots.len(), 1, "one side of the container is set");
    let slot0 = slots[0].as_ref().expect("slot 0 carries the diamonds");
    assert_eq!(
        slot0.item,
        item_id("minecraft:diamond"),
        "the box carries the diamonds"
    );
    assert_eq!(slot0.count, 3, "all three diamonds ride the box");
    assert_eq!(
        dropped_count(&srv, "minecraft:diamond"),
        0,
        "a shulker box does not spill: the contents ride the dropped item"
    );
}

/// A chest with two filled slots spills them once through the removal side effects and drops the empty chest.
#[test]
fn a_blasted_chest_spills_its_slots_once_and_drops_empty() {
    let mut srv = boot();
    srv.cmd("setblock 3 201 0 minecraft:chest");
    srv.cmd(
        "data merge block 3 201 0 {Items:[{Slot:0b, id:\"minecraft:stone\", count:3}, \
         {Slot:1b, id:\"minecraft:dirt\", count:1}]}",
    );
    assert_eq!(
        srv.block_name(CHEST),
        "minecraft:chest",
        "the chest is placed"
    );
    blast(&mut srv, CHEST);
    assert_eq!(
        srv.block_name(CHEST),
        "minecraft:air",
        "the blast removes the chest"
    );
    let chest = dropped(&srv, "minecraft:chest").expect("the blast drops the chest itself");
    assert!(
        chest.patch.get_named("container").is_none(),
        "a chest drops empty: its slots spill instead of riding the item"
    );
    assert_eq!(
        dropped_count(&srv, "minecraft:stone"),
        3,
        "the slots spill exactly once"
    );
    assert_eq!(
        dropped_count(&srv, "minecraft:dirt"),
        1,
        "the second slot spills exactly once"
    );
}

/// A banner with a pattern and a custom name keeps both on the item the blast drops.
#[test]
fn a_blasted_banner_keeps_its_patterns_and_name() {
    let mut srv = boot();
    srv.cmd(
        "setblock -3 201 0 minecraft:white_banner{patterns:[{pattern:'minecraft:stripe_top',color:'red'}], \
         CustomName:'{\"text\":\"Boom\"}'}",
    );
    assert_eq!(
        srv.block_name(BANNER),
        "minecraft:white_banner",
        "the banner is placed"
    );
    blast(&mut srv, BANNER);
    assert_eq!(
        srv.block_name(BANNER),
        "minecraft:air",
        "the blast removes the banner"
    );
    let banner =
        dropped(&srv, "minecraft:white_banner").expect("the blast drops the banner itself");
    let Some(DataComponent::BannerPatterns(layers)) = banner.patch.get_named("banner_patterns")
    else {
        panic!("the blasted banner lost its patterns (`banner_patterns` copy_components)");
    };
    assert_eq!(
        *layers,
        vec![(pattern_id(), RED)],
        "the pattern layer rides the dropped banner"
    );
    let Some(DataComponent::Component(name)) = banner.patch.get_named("custom_name") else {
        panic!("the blasted banner lost its custom name (`custom_name` copy_components)");
    };
    assert_eq!(
        **name,
        Text::literal("Boom"),
        "the name rides the dropped banner"
    );
}

/// A cracked pot drops its present sherds (the `minecraft:sherds` dynamic drop), not the pot item.
#[test]
fn a_blasted_cracked_pot_drops_its_sherds() {
    let mut srv = boot();
    srv.cmd("setblock -3 201 3 minecraft:decorated_pot[cracked=true]");
    let sides = [
        "minecraft:angler_pottery_sherd",
        "minecraft:archer_pottery_sherd",
        "minecraft:arms_up_pottery_sherd",
        "minecraft:blade_pottery_sherd",
    ];
    let stacks: Vec<Option<ItemStack>> = sides
        .iter()
        .map(|name| {
            Some(ItemStack {
                item: Item::from_name(name).expect("a sherd"),
                count: 1,
                patch: Default::default(),
            })
        })
        .collect();
    let [back, left, right, front] =
        <[Option<ItemStack>; 4]>::try_from(stacks).expect("four sides");
    {
        let world = &mut srv.server.overworld_mut().world;
        world.ensure_decorated_pot(POT);
        world
            .decorated_pot_mut(POT)
            .expect("the live pot")
            .set_decorations(PotDecorations {
                sides: [back, left, right, front],
            });
        assert!(
            world.decorated_pot(POT).is_some(),
            "the pot's block entity is live"
        );
    }
    blast(&mut srv, POT);
    assert_eq!(
        srv.block_name(POT),
        "minecraft:air",
        "the blast removes the pot"
    );
    let sherds: i32 = dropped_stacks(&srv)
        .iter()
        .filter(|s| s.item.name().ends_with("_pottery_sherd"))
        .map(|s| s.count)
        .sum();
    assert_eq!(
        sherds, 4,
        "a cracked pot drops its four present sherds (`minecraft:sherds` dynamic drop)"
    );
    assert!(
        dropped(&srv, "minecraft:decorated_pot").is_none(),
        "a cracked pot does not drop the pot item"
    );
}

/// `BlockBehaviour.onExplosionHit` calls `state.spawnAfterBreak(level, pos, ItemStack.EMPTY,
/// indirectSourceEntity instanceof Player)` for every block it destroys (`BlockBehaviour`), and only the
/// XP arm reads that flag (`DropExperienceBlock`): a blast with no player source still leaves an infested
/// block's silverfish behind (`InfestedBlock`) and drops no block experience.
#[test]
fn a_blast_with_no_player_source_still_spawns_the_infested_silverfish() {
    let mut srv = boot();
    srv.cmd("setblock -3 201 -3 minecraft:infested_stone");
    srv.cmd("setblock 3 201 -3 minecraft:diamond_ore");
    assert_eq!(srv.block_name(INFESTED), "minecraft:infested_stone", "the infested block is placed");
    assert_eq!(srv.block_name(ORE), "minecraft:diamond_ore", "the ore is placed");
    blast(&mut srv, INFESTED);
    blast(&mut srv, ORE);
    assert_eq!(srv.block_name(INFESTED), "minecraft:air", "the blast removes the infested block");
    assert_eq!(srv.block_name(ORE), "minecraft:air", "the blast removes the ore");
    srv.tick_n(2);
    assert_eq!(srv.eids_of("minecraft:silverfish").len(), 1, "a player-less blast still spawns the silverfish");
    assert_eq!(srv.eids_of("minecraft:experience_orb").len(), 0, "the XP arm stays off without a player source");
}

/// A player-caused blast passes `dropExperience = true` and keeps the ore's experience (`doDropExperienceHack`).
/// The amount is sampled from the level RNG only when the flag is set, so this also pins the gate's position before
/// the sample.
#[test]
fn a_player_caused_blast_drops_the_block_experience() {
    let mut srv = boot();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, -12.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 3 201 -3 minecraft:diamond_ore");
    assert_eq!(srv.block_name(ORE), "minecraft:diamond_ore", "the ore is placed");
    let player = srv.eid(N);
    entities::explode_at_owned(
        &mut srv.server,
        LevelId::OVERWORLD,
        centre(ORE),
        1.5,
        "minecraft:explosion",
        BlockInteraction::Destroy,
        Some(player),
        None,
        false,
    );
    assert_eq!(srv.block_name(ORE), "minecraft:air", "the blast removes the ore");
    // `ExperienceOrb.award` splits the amount into orbs (`award_orbs` → `experience_value`) and merges same-value
    // pieces (`count`), so the total is value × count across every orb.
    let orbs: Vec<(i32, i32)> = srv
        .eids_of("minecraft:experience_orb")
        .into_iter()
        .filter_map(|eid| srv.server.entity_of(eid))
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some((*value, *count)),
            _ => None,
        })
        .collect();
    assert!(!orbs.is_empty(), "a player-caused blast drops the ore's experience");
    let total: i32 = orbs.iter().map(|(value, count)| value * count).sum();
    assert!((3..=7).contains(&total), "diamond ore drops 3..=7 xp in total, saw {total} ({orbs:?})");
}
