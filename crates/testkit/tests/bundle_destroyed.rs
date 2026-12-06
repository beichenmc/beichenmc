//! `BundleItem.onDestroyed` (`BundleItem`) over
//! `ItemStack.onDestroyed` (`ItemStack`) and
//! `ItemUtils.onContainerDestroyed` (`ItemUtils`): an item entity
//! carrying a bundle whose contents are non-empty spills every entry as its
//! own `ItemEntity` when the entity is destroyed (`ItemEntity.hurtServer`),
//! and a timed-out despawn (`ItemEntity.tick`'s bare `discard()`) spills
//! nothing.

use beichen_player::entity::store::{EntData, ITEM_DEFAULT_HEALTH};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{DataComponent, ItemStack, ItemStackTemplate};

/// The bundle stack the dropped entity carries: 3 stone + 2 dirt entries.
fn bundle_stack() -> ItemStack {
    let item = mc_data::item::Item::from_name("minecraft:bundle").expect("bundle");
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    let entry = |name: &str, count: i32| ItemStackTemplate {
        item: mc_data::item::Item::from_name(name).expect("item").0 as i32,
        count,
        patch: Default::default(),
    };
    patch.set_named(
        "bundle_contents",
        DataComponent::ItemStackTemplates(vec![
            entry("minecraft:stone", 3),
            entry("minecraft:dirt", 2),
        ]),
    );
    ItemStack { item, count: 1, patch }
}

fn spawn_bundle(srv: &mut TestServer, pos: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Item {
            stack: bundle_stack(),
            pickup_delay: 0,
            age: 0,
            thrower: None,
            target: None,
            health: ITEM_DEFAULT_HEALTH,
        },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

/// Item entities whose carried stack names `item`.
fn entities_of(srv: &TestServer, item: &str) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| match &e.data {
            EntData::Item { stack, .. } => stack.item.name() == item,
            _ => false,
        })
        .map(|e| e.eid)
        .collect()
}

/// `ItemEntity.hurtServer` → `onDestroyed`: the bundle's entries become live
/// item entities and the dying stack is cleared.
#[test]
fn destroyed_bundle_spills_its_contents() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:lava");
    assert_eq!(srv.block_name(BlockPos::new(0, 201, 0)), "minecraft:lava");

    let eid = spawn_bundle(&mut srv, Vec3::new(0.5, 201.125, 0.5));
    assert!(entities_of(&srv, "minecraft:stone").is_empty());

    // Lava deals 4 per tick against the item's 5 health
    // (`Entity.lavaHurt`, `Entity`): two ticked ticks destroy it.
    for _ in 0..4 {
        srv.tick();
        if srv.server.entity_of(eid).is_none_or(|e| e.removed) {
            break;
        }
    }
    assert!(
        srv.server.entity_of(eid).is_none_or(|e| e.removed),
        "the bundle entity was destroyed"
    );

    let stone = entities_of(&srv, "minecraft:stone");
    let dirt = entities_of(&srv, "minecraft:dirt");
    assert_eq!(stone.len(), 1, "one stone entry spilled, got {stone:?}");
    assert_eq!(dirt.len(), 1, "one dirt entry spilled, got {dirt:?}");
    let count_of = |eid: i32| match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Item { stack, .. }) => stack.count,
        _ => 0,
    };
    assert_eq!(count_of(stone[0]), 3, "the entry keeps its stack size");
    assert_eq!(count_of(dirt[0]), 2);
}

/// A despawn (`age >= item-despawn-rate`) is a bare `discard()`
/// (`ItemEntity`): no spill.
#[test]
fn timed_out_bundle_keeps_its_contents() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let eid = spawn_bundle(&mut srv, Vec3::new(0.5, 201.125, 0.5));
    // Past the vanilla 6000-tick lifespan without lava/fire contact.
    if let Some(e) = srv.server.entity_of_mut(eid) {
        if let EntData::Item { age, .. } = &mut e.data {
            *age = 6000;
        }
    }
    srv.tick();
    assert!(
        srv.server.entity_of(eid).is_none_or(|e| e.removed),
        "the bundle despawned"
    );
    assert!(
        entities_of(&srv, "minecraft:stone").is_empty(),
        "a despawn spills nothing"
    );
}

// ---------------------------------------------------------------------------
// `BlockItem.onDestroyed` (`BlockItem`): a shulker box item entity
// spills its `minecraft:container` slots exactly like a bundle spills its entries.
// ---------------------------------------------------------------------------

/// A shulker box whose slot 0 holds 3 stone and slot 2 holds 2 dirt (slot 1 is a hole).
fn shulker_stack() -> ItemStack {
    let item = mc_data::item::Item::from_name("minecraft:shulker_box").expect("shulker box");
    let mut patch = mc_protocol::item::DataComponentPatch::default();
    let entry = |name: &str, count: i32| ItemStackTemplate {
        item: mc_data::item::Item::from_name(name).expect("item").0 as i32,
        count,
        patch: Default::default(),
    };
    patch.set_named(
        "container",
        DataComponent::ContainerContents(vec![
            Some(entry("minecraft:stone", 3)),
            None,
            Some(entry("minecraft:dirt", 2)),
        ]),
    );
    ItemStack { item, count: 1, patch }
}

fn spawn_stack(srv: &mut TestServer, stack: ItemStack, pos: Vec3) -> i32 {
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Item { stack, pickup_delay: 0, age: 0, thrower: None, target: None, health: ITEM_DEFAULT_HEALTH },
        pos,
        Vec3::default(),
        0.0,
        0.0,
        None,
    )
}

fn count_of(srv: &TestServer, eid: i32) -> i32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Item { stack, .. }) => stack.count,
        _ => 0,
    }
}

/// Ticks until entity `eid` is gone (at most `max` ticks); true when it was destroyed.
fn tick_until_gone(srv: &mut TestServer, eid: i32, max: usize) -> bool {
    for _ in 0..max {
        srv.tick();
        if srv.server.entity_of(eid).is_none_or(|e| e.removed) {
            return true;
        }
    }
    false
}

fn assert_spilled_container(srv: &TestServer) {
    let stone = entities_of(srv, "minecraft:stone");
    let dirt = entities_of(srv, "minecraft:dirt");
    assert_eq!(stone.len(), 1, "one stone entry spilled, got {stone:?}");
    assert_eq!(dirt.len(), 1, "one dirt entry spilled, got {dirt:?}");
    assert_eq!(count_of(srv, stone[0]), 3, "the entry keeps its stack size");
    assert_eq!(count_of(srv, dirt[0]), 2);
}

/// Lava destroys the item (`ItemEntity.hurtServer` → `onDestroyed`): the box's entries
/// become live item entities instead of vanishing with it.
#[test]
fn destroyed_shulker_box_spills_its_contents() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:lava");
    let eid = spawn_stack(&mut srv, shulker_stack(), Vec3::new(0.5, 201.125, 0.5));
    assert!(entities_of(&srv, "minecraft:stone").is_empty());
    assert!(tick_until_gone(&mut srv, eid, 4), "the shulker box entity was destroyed");
    assert_spilled_container(&srv);
}

/// An explosion reaches the item through `hurt_item_entity` too.
#[test]
fn shulker_box_destroyed_by_tnt_spills_its_contents() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let eid = spawn_stack(&mut srv, shulker_stack(), Vec3::new(8.5, 201.0, 8.5));
    srv.cmd("summon minecraft:tnt 8.5 201.0 8.5 {fuse:1}");
    assert!(tick_until_gone(&mut srv, eid, 6), "the shulker box entity was blown up");
    assert_spilled_container(&srv);
}

/// `Entity.thunderHit` → `hurtServer(lightningBolt, 5.0)` → `ItemEntity.hurtServer`: the bolt
/// destroys a struck bundle or shulker box through `onDestroyed`, so it spills first.
#[test]
fn lightning_struck_containers_spill_their_contents() {
    for (label, stack) in [("shulker box", shulker_stack()), ("bundle", bundle_stack())] {
        let mut srv = TestServer::new().expect("boot");
        srv.setup_platform();
        let eid = spawn_stack(&mut srv, stack, Vec3::new(8.5, 201.0, 8.5));
        srv.cmd("summon minecraft:lightning_bolt 8.5 201 8.5");
        assert!(tick_until_gone(&mut srv, eid, 4), "the struck {label} entity was destroyed");
        assert_spilled_container(&srv);
    }
}

/// A non-block item that merely carries a `container` component is no `BlockItem`
/// (`Item.onDestroyed` is a no-op): nothing spills.
#[test]
fn destroyed_non_block_item_with_container_spills_nothing() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 0 201 0 minecraft:lava");
    let mut stack = shulker_stack();
    stack.item = mc_data::item::Item::from_name("minecraft:stick").expect("stick");
    let eid = spawn_stack(&mut srv, stack, Vec3::new(0.5, 201.125, 0.5));
    assert!(tick_until_gone(&mut srv, eid, 4), "the stick entity was destroyed");
    assert!(entities_of(&srv, "minecraft:stone").is_empty(), "a non-block item spills nothing");
}
