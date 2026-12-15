//! `DecoratedPotBlock` (`DecoratedPotBlock`, 26.2) and `DecoratedPotBlockEntity`
//! (`DecoratedPotBlockEntity`):
//! - the block entity follows the block (`newBlockEntity`, `DecoratedPotBlock`);
//! - a fitting stack goes in: the wobble is `POSITIVE` (block event 1, data 0), one is
//!   consumed in survival, the pot count grows (`useItemOn`);
//! - a stack that does not fit is `TRY_WITH_EMPTY_HAND`, which runs `useWithoutItem`: a
//!   NEGATIVE wobble (block event 1, data 1) and nothing inserted;
//! - a tool in `#breaks_decorated_pots` cracks the pot unless it has silk touch
//!   (`playerWillDestroy`), and the cracked break drops each present sherd in
//!   `DecoratedPotBlock.getDrops` order (`DecoratedPotBlock`, the `cracked` branch of
//!   `decorated_pot.json`);
//! - an intact break drops the pot item carrying `pot_decorations`
//!   (`copy_components` with `source: block_entity`);
//! - the chunk compound keeps the sherds, the stored item and the pending loot table
//!   (`saveAdditional` `DecoratedPotBlockEntity`, `loadAdditional`).

use beichen_player::entity::store::EntData;
use beichen_player::GAMEMODE_SURVIVAL;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::UP;
use beichen_world::decorated_pot::{DecoratedPot, PotDecorations};
use beichen_world::World;
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PotBot";
const POS: BlockPos = BlockPos::new(2, 201, 0);
const ANGLER: &str = "minecraft:angler_pottery_sherd";
const ARCHER: &str = "minecraft:archer_pottery_sherd";
const TABLE: &str = "minecraft:archaeology/desert_well";

fn boot_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    (srv, c)
}

fn set(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let state = Block::from_name(name).expect(name).default_state();
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn pos_args() -> String {
    format!("{} {} {}", POS.x, POS.y, POS.z)
}

fn world(srv: &mut TestServer) -> &mut World {
    &mut srv.server.overworld_mut().world
}

fn pot(srv: &TestServer) -> Option<&DecoratedPot> {
    srv.server.overworld().world.decorated_pot(POS)
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

/// Names of the ground item stacks.
fn drops(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

/// The ground stack of the first dropped item named `name`.
fn dropped_stack(srv: &TestServer, name: &str) -> Option<ItemStack> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .find_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.clone()),
            _ => None,
        })
}

/// `(b0, b1)` of every block event at the pot, in order.
fn wobbles(c: &FakeClient) -> Vec<(u8, u8)> {
    c.all::<wp::BlockEvent>().into_iter().filter(|e| e.pos == POS).map(|e| (e.b0, e.b1)).collect()
}

/// Right-click the pot's top face with the held item (or the empty hand).
fn click_pot(srv: &mut TestServer, c: &mut FakeClient) {
    c.place_at(srv, POS, UP, Vec3 { x: 0.5, y: 1.0, z: 0.5 });
    c.sync(srv, 2);
}

#[test]
fn the_block_entity_follows_the_block() {
    let (mut srv, _c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    assert!(pot(&srv).is_some(), "placing the pot registers its block entity");
    set(&mut srv, POS, "minecraft:air");
    assert!(pot(&srv).is_none(), "removing the pot removes its block entity");
}

#[test]
fn a_fitting_stack_goes_in_one_at_a_time_with_a_positive_wobble() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    srv.give(N, "brick", 3);
    c.hold(&mut srv, "brick");
    click_pot(&mut srv, &mut c);
    c.barrier(&mut srv);
    let held = pot(&srv).expect("the pot").item();
    assert_eq!(held.item.name(), "minecraft:brick", "the brick goes in");
    assert_eq!(held.count, 1, "one brick per click");
    assert_eq!(srv.count_item(N, "brick"), 2, "survival consumes one from the hand");
    assert_eq!(wobbles(&c), vec![(1, 0)], "POSITIVE wobble: block event 1, data 0");

    click_pot(&mut srv, &mut c);
    assert_eq!(pot(&srv).expect("the pot").item().count, 2, "the next brick joins the stack");
    assert_eq!(srv.count_item(N, "brick"), 1);
}

#[test]
fn a_stack_that_does_not_fit_wobbles_negative_and_stays_out() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    world(&mut srv).decorated_pot_mut(POS).expect("the pot").set_item(stack("minecraft:brick", 1));
    srv.give(N, "stick", 1);
    c.hold(&mut srv, "stick");
    click_pot(&mut srv, &mut c);
    c.barrier(&mut srv);
    assert_eq!(pot(&srv).expect("the pot").item().item.name(), "minecraft:brick", "the brick stays");
    assert_eq!(pot(&srv).expect("the pot").item().count, 1, "the stick is not inserted");
    assert_eq!(srv.count_item(N, "stick"), 1, "the stick is not consumed");
    assert_eq!(wobbles(&c), vec![(1, 1)], "NEGATIVE wobble: block event 1, data 1");
}

#[test]
fn an_intact_pot_breaks_into_the_pot_item_with_its_sherds() {
    let (mut srv, mut c) = boot_player();
    // Bare hand: `breaks_decorated_pots` lists swords, axes, pickaxes, shovels, hoes, the
    // trident and the mace, so only the empty hand leaves the pot whole.
    set(&mut srv, POS, "minecraft:decorated_pot");
    world(&mut srv)
        .decorated_pot_mut(POS)
        .expect("the pot")
        .set_decorations(PotDecorations { sides: [Some(stack(ANGLER, 1)), Some(stack(ARCHER, 1)), None, None] });
    c.sync(&mut srv, 2);
    c.dig(&mut srv, POS, UP);
    // A bounded wait for the drop, not a fixed 8 ticks: under gate load the drop entity can spawn a few ticks after the
    // STOP ack. The wait ends as soon as the item exists; 400 ticks is the bound.
    srv.tick_until("the intact pot's drop", 400, |s| {
        s.overworld().entities.iter().any(|e| matches!(e.data, EntData::Item { .. }))
    });
    assert_eq!(drops(&srv), vec!["minecraft:decorated_pot".to_string()], "the intact pot drops as its item");
    let pot_item = dropped_stack(&srv, "minecraft:decorated_pot").expect("the pot item");
    match pot_item.patch.get_named("pot_decorations") {
        Some(DataComponent::PotDecorations(sides)) => {
            assert_eq!(sides[0].as_ref().map(|t| t.item), Some(i32::from(item(ANGLER).0)), "the back sherd rides on the item");
            assert_eq!(sides[1].as_ref().map(|t| t.item), Some(i32::from(item(ARCHER).0)), "the left sherd rides on the item");
            assert_eq!(sides[2], None, "an absent side stays absent");
        }
        other => panic!("the pot item lost its pot_decorations: {other:?}"),
    }
}

#[test]
fn a_sword_cracks_the_pot_and_the_break_drops_only_its_present_sherds() {
    let (mut srv, mut c) = boot_player();
    srv.give(N, "wooden_sword", 1);
    c.hold(&mut srv, "wooden_sword");
    set(&mut srv, POS, "minecraft:decorated_pot");
    world(&mut srv)
        .decorated_pot_mut(POS)
        .expect("the pot")
        .set_decorations(PotDecorations { sides: [Some(stack(ANGLER, 1)), Some(stack(ARCHER, 1)), None, None] });
    c.sync(&mut srv, 2);
    c.dig(&mut srv, POS, UP);
    c.sync(&mut srv, 8);
    // The sherds leave with `popResource`'s scatter and throw (`Block`), and they drift
    // up to several blocks before they settle (horizontal drag 0.98 per tick). A sherd that drifts
    // into the player's pickup reach (`Player.pickUp`) is picked up, and that is a drop too: count
    // the ground stacks and the player's inventory together.
    let mut names = drops(&srv);
    for (sherd, short) in [(ANGLER, "angler_pottery_sherd"), (ARCHER, "archer_pottery_sherd")] {
        for _ in 0..srv.count_item(N, short) {
            names.push(sherd.to_string());
        }
    }
    names.sort();
    let mut want = vec![ANGLER.to_string(), ARCHER.to_string()];
    want.sort();
    assert_eq!(names, want, "a cracked pot breaks into its present sherds; absent sides drop nothing");
}

#[test]
fn silk_touch_keeps_the_pot_whole_when_it_breaks() {
    let (mut srv, mut c) = boot_player();
    srv.cmd(&format!("give {N} minecraft:wooden_sword[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "wooden_sword");
    set(&mut srv, POS, "minecraft:decorated_pot");
    c.sync(&mut srv, 2);
    c.dig(&mut srv, POS, UP);
    c.sync(&mut srv, 8);
    // As in the sherd test above: the dropped pot can land in the player's pickup reach, and a
    // picked-up pot is the same drop.
    let mut names = drops(&srv);
    for _ in 0..srv.count_item(N, "decorated_pot") {
        names.push("minecraft:decorated_pot".to_string());
    }
    assert_eq!(names, vec!["minecraft:decorated_pot".to_string()], "silk touch prevents the shattering");
}

#[test]
fn the_chunk_compound_keeps_the_sherds_the_stored_item_and_the_table() {
    let mut pot = DecoratedPot::empty();
    pot.set_decorations(PotDecorations { sides: [Some(stack(ANGLER, 1)), None, Some(stack(ARCHER, 2)), None] });
    pot.set_item(stack("minecraft:emerald", 3));
    let saved = pot.to_nbt();
    let sherds = saved.get_compound("sherds").unwrap();
    assert!(sherds.get_compound("back").unwrap().get("count").is_none());
    let back = DecoratedPot::from_nbt(&saved);
    assert_eq!(
        back.decorations(),
        pot.decorations(),
        "the sherds survive as their stacks, count and patch included"
    );
    assert_eq!(back.item().item.name(), "minecraft:emerald");
    assert_eq!(back.item().count, 3, "the stored stack survives");

    let mut tabled = DecoratedPot::empty();
    tabled.set_item(stack("minecraft:emerald", 3));
    tabled.set_loot_table(TABLE, 7);
    let back = DecoratedPot::from_nbt(&tabled.to_nbt());
    assert_eq!(back.loot_table_pending(), Some((TABLE, 7)), "the pending table survives");
    assert!(back.is_empty(), "a pending table replaces the stored item on save (trySaveLootTable)");
}

#[test]
fn the_pot_persists_its_state_into_the_chunk_compound() {
    let (mut srv, _c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    {
        let w = world(&mut srv);
        let mut stored = w.block_entity(POS).cloned().unwrap_or_default();
        let mut components = mc_nbt::Compound::new();
        components.put_str("minecraft:custom_name", "Heirloom");
        stored.insert("components", mc_nbt::Tag::Compound(components));
        stored.put_str("test:owner", "potter");
        stored.put_str("LootTable", TABLE);
        w.set_block_entity(POS, stored);
        w.decorated_pot_mut(POS).expect("the pot").set_decorations(PotDecorations {
            sides: [Some(stack(ANGLER, 1)), None, None, None],
        });
        w.persist_decorated_pot(POS);
    }
    let tag = srv.server.overworld().world.block_entity(POS).expect("the chunk compound");
    assert_eq!(tag.get_str("id"), Some("minecraft:decorated_pot"));
    assert_eq!(tag.get_str("test:owner"), Some("potter"));
    assert_eq!(tag.get_compound("components").unwrap().get_str("minecraft:custom_name"), Some("Heirloom"));
    assert!(tag.get("LootTable").is_none());
    assert!(
        tag.get_compound("sherds").and_then(|s| s.get_compound("back")).is_some(),
        "the sherds are stored as the 26.3 PotDecorations.CODEC compound"
    );
}

#[test]
fn splitting_takes_up_to_the_count_and_clears_an_emptied_stack() {
    let mut pot = DecoratedPot::empty();
    pot.set_item(stack("minecraft:brick", 3));
    assert_eq!(pot.split_item(2).count, 2, "two come out");
    assert_eq!(pot.item().count, 1, "one stays");
    assert_eq!(pot.split_item(5).count, 1, "the rest comes out, capped at the stack");
    assert!(pot.is_empty(), "an emptied pot holds nothing");
}

/// `BlockEntity.preRemoveSideEffects` → `Containers.dropContents`
/// (`BlockEntity`, `ContainerSingleItem.BlockContainerSingleItem`,
/// `ContainerSingleItem`): a pot that is broken with a stack inside drops
/// that stack as an item entity at the pot's cell, next to the pot item itself. The
/// oracle prints the same pair for `setblock … minecraft:decorated_pot{item:{id:"minecraft:emerald",count:3}}`
/// then `setblock … air destroy` (26.3): one `decorated_pot` and one `emerald x3`.
#[test]
fn the_stored_stack_drops_when_the_pot_breaks() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    world(&mut srv).decorated_pot_mut(POS).expect("the pot").set_item(stack("minecraft:emerald", 3));
    c.sync(&mut srv, 2);
    c.dig(&mut srv, POS, UP);
    srv.tick_until("the pot's drops", 400, |s| {
        s.overworld().entities.iter().filter(|e| matches!(e.data, EntData::Item { .. })).count() >= 2
    });
    // A stack that drifts into the player's reach is picked up, which is a drop too: count
    // the ground stack and the inventory together.
    let emerald = dropped_stack(&srv, "minecraft:emerald");
    let carried = srv.count_item(N, "minecraft:emerald");
    assert!(drops(&srv).contains(&"minecraft:decorated_pot".to_string()), "the pot item drops");
    match (emerald, carried) {
        (Some(stack), 0) => assert_eq!(stack.count, 3, "the whole stack comes out, not one item"),
        (None, 3) => {}
        other => panic!("the stored stack must drop whole (ground, inventory): {other:?}"),
    }
}

/// `DecoratedPotBlockEntity.getTheItem` → `unpackLootTable(null)`
/// (`DecoratedPotBlockEntity`) from the break path: an unopened pot with a
/// pending table rolls it as it spills, so a trial-chamber pot drops
/// `minecraft:pots/trial_chamber` loot instead of nothing. The table is seeded here, so
/// `RandomSource.create(seed)` (`LootContext`) makes the roll deterministic.
#[test]
fn an_unopened_pot_rolls_its_loot_table_when_it_breaks() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    world(&mut srv).decorated_pot_mut(POS).expect("the pot").set_loot_table(TABLE, 7);
    c.sync(&mut srv, 2);
    c.dig(&mut srv, POS, UP);
    srv.tick_until("the rolled drop", 400, |s| {
        s.overworld().entities.iter().any(|e| {
            matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() != "minecraft:decorated_pot")
        })
    });
    let rolled: Vec<String> = drops(&srv).into_iter().filter(|n| n != "minecraft:decorated_pot").collect();
    assert_eq!(rolled.len(), 1, "the table's first stack drops: {rolled:?}");
    assert!(
        pot(&srv).map(|p| p.loot_table_pending().is_none()).unwrap_or(true),
        "the pending table is consumed by the roll"
    );
}

#[test]
fn item_replace_persists_the_pot_and_consumes_its_loot_table() {
    let (mut srv, _c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    let out = srv.cmd(&format!("data merge block {} {{LootTable:\"{TABLE}\",LootTableSeed:7L}}", pos_args()));
    assert!(!out.contains("Failed"), "{out}");
    assert!(
        srv.server.overworld().world.block_entity(POS).and_then(|be| be.get_str("LootTable")).is_some(),
        "the pending table is in the chunk compound before the write"
    );

    let out = srv.cmd(&format!("item replace block {} container.0 with minecraft:diamond 5", pos_args()));
    assert!(out.contains("Replaced"), "{out}");
    let stored = srv.server.overworld().world.block_entity(POS).cloned().expect("the pot compound");
    assert_eq!(stored.get_str("LootTable"), None, "getTheItem rolled the table and the stored compound must not keep it");
    let item = stored.get_compound("item").expect("the stored held stack");
    assert_eq!(item.get_str("id"), Some("minecraft:diamond"));
    assert_eq!(item.get_int("count"), Some(5));
}

#[test]
fn inserting_by_hand_writes_the_pot_compound() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, "minecraft:decorated_pot");
    srv.give(N, "brick", 1);
    c.hold(&mut srv, "brick");
    click_pot(&mut srv, &mut c);
    let stored = srv.server.overworld().world.block_entity(POS).cloned().expect("the pot compound");
    let item = stored.get_compound("item").expect("the inserted stack is stored");
    assert_eq!(item.get_str("id"), Some("minecraft:brick"));
    assert_eq!(item.get_int("count"), Some(1));
}

fn item(name: &str) -> Item {
    Item::from_name(name).expect(name)
}
