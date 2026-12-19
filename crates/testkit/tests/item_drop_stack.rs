//! Item drops that vanilla makes without `Block.popResource`'s scatter: `Containers.dropItemStack` (`Containers`),
//! `Entity.spawnAtLocation` (`Entity`, the path `Mob.pickUpItem` takes at `Mob`), and the thrown
//! death drop of `createItemStackToDrop(stack, true, _)` (`LivingEntity`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::entities;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::item::ItemStack;

const N: &str = "DropT";

fn stone(count: i32) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:stone").unwrap(),
        count,
        patch: Default::default(),
    }
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick();
    (srv, c)
}

#[test]
fn container_drop_splits_the_stack_into_bare_items_in_the_floor_cell() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let level = srv.server.overworld().id;
    // `Containers.dropItemStack(level, 4, 201, 5, 64 stone)`: the spot is a random point in the cell (x and z inside
    // [4.125, 4.875), feet y in [201, 201.75)), and the stack is split into parts of 10 to 30.
    entities::drop_item_stack_ctx(&mut srv.server.level_ctx(level), 4, 201, 5, stone(64));
    let items = srv.item_entities();
    assert!(items.len() >= 3, "64 items split into parts of at most 30 ({} entities)", items.len());
    let mut total = 0;
    for (eid, _) in &items {
        let e = srv.server.entity_of(*eid).expect("item entity");
        let EntData::Item { stack, pickup_delay, .. } = &e.data else {
            panic!("a dropped item is an item entity");
        };
        total += stack.count;
        assert!(stack.count <= 30, "a part is at most split(nextInt(21) + 10) = 30: {}", stack.count);
        assert_eq!(*pickup_delay, 0, "Containers.dropItemStack uses the bare constructor: no pickup delay");
        // `ItemEntity.pos` is the box centre: the feet sit 0.125 below it.
        assert!((4.125..4.875).contains(&e.pos.x), "x is inside the floor cell: {}", e.pos.x);
        assert!((5.125..5.875).contains(&e.pos.z), "z is inside the floor cell: {}", e.pos.z);
        assert!((201.0..201.75).contains(&(e.pos.y - 0.125)), "feet y is inside the floor cell: {}", e.pos.y - 0.125);
    }
    assert_eq!(total, 64, "every item of the stack is dropped");
}

#[test]
fn spawn_at_location_drop_sits_at_the_feet_with_pickup_delay_ten() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let level = srv.server.overworld().id;
    // `Mob.pickUpItem` → `spawnAtLocation(level, current)`: `new ItemEntity(level, getX(), getY(), getZ(), stack)` then
    // `setDefaultPickUpDelay()`; no scatter, so the item's x and z are the mob's feet exactly.
    let feet = Vec3::new(4.5, 201.0, 5.5);
    let eid = entities::spawn_item_ctor(&mut srv.server, level, feet, 10, stone(1)).expect("item");
    let e = srv.server.entity_of(eid).expect("item entity");
    assert_eq!(e.pos.x, feet.x, "no scatter on x");
    assert_eq!(e.pos.z, feet.z, "no scatter on z");
    assert_eq!(e.pos.y, feet.y + 0.125, "the constructor takes the feet; the box centre is half an item height above");
    let EntData::Item { pickup_delay, .. } = &e.data else {
        panic!("a dropped item is an item entity");
    };
    assert_eq!(*pickup_delay, 10, "setDefaultPickUpDelay");
}

#[test]
fn a_random_player_throw_draws_its_velocity_from_the_thrower() {
    let (mut srv, _c) = boot();
    let eid = srv.eid(N);
    // `createItemStackToDrop(stack, true, _)`: `pow = nextFloat * 0.5F`, then `dir = nextFloat * 2pi`, both from the
    // thrower's `Entity.random`; the velocity is `(-Mth.sin(dir) * pow, 0.2, Mth.cos(dir) * pow)` in float, with the
    // sine table (`LivingEntity`).
    let mut expected = srv.server.entity_random(eid).expect("player random").clone();
    let pow = expected.next_f32() * 0.5;
    let dir = expected.next_f32() * 6.2831855;
    let drop = entities::drop_item(&mut srv.server, eid, stone(1), true, 40).expect("item");
    let e = srv.server.entity_of(drop).expect("item entity");
    assert_eq!(e.vel.x, f64::from(-mc_rules::mth::sin(f64::from(dir)) * pow), "x from the thrower's dir and pow");
    assert_eq!(e.vel.y, 0.200_000_002_980_232_24, "the fixed upward speed");
    assert_eq!(e.vel.z, f64::from(mc_rules::mth::cos(f64::from(dir)) * pow), "z from the thrower's dir and pow");
}

fn item_stack(name: &str, count: i32) -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name(name).unwrap(),
        count,
        patch: Default::default(),
    }
}

struct CobwebPinMode {
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, i32)>>>,
}

impl beichen_server::gameplay::GameMode for CobwebPinMode {
    fn listens(&self) -> beichen_server::gameplay::EventMask {
        beichen_server::gameplay::EventMask::EMPTY.with(beichen_server::gameplay::EventKind::ItemSpawn)
    }

    fn on_item_spawn(
        &mut self,
        _server: &mut beichen_server::server::Server,
        _level: beichen_server::level::LevelId,
        _pos: Vec3,
        stack: &mut ItemStack,
    ) {
        let name = stack.item.name().to_string();
        self.seen.lock().unwrap().push((name.clone(), stack.count));
        if name == "minecraft:cobweb" {
            stack
                .patch
                .set(mc_data::components::MAX_STACK_SIZE, mc_protocol::item::DataComponent::Int(16));
        } else if name == "minecraft:barrier" {
            stack.count = 0;
        }
    }
}

fn assert_pinned_16(srv: &TestServer, eid: i32, expected_item: &str) {
    let e = srv.server.entity_of(eid).expect("spawned item entity");
    let EntData::Item { stack, .. } = &e.data else {
        panic!("expected item entity");
    };
    assert_eq!(stack.item.name(), expected_item);
    assert_eq!(
        stack.patch.get(mc_data::components::MAX_STACK_SIZE),
        Some(&mc_protocol::item::DataComponent::Int(16)),
        "ItemSpawn mutation must persist on spawned ItemEntity"
    );
}

#[test]
fn item_spawn_fires_on_all_player_and_inventory_drop_paths() {
    let (mut srv, _c) = boot();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    srv.server.set_game(Box::new(CobwebPinMode { seen: seen.clone() }));
    let pid = srv.eid(N);
    let level = srv.server.overworld().id;

    // 1. drop_item_from_player
    let e1 = entities::drop_item_from_player(
        &mut srv.server,
        pid,
        item_stack("minecraft:cobweb", 3),
        false,
        true,
        entities::Prediction::Predicted,
    )
    .expect("cobweb drop_item_from_player");
    assert_pinned_16(&srv, e1, "minecraft:cobweb");
    assert!(
        entities::drop_item_from_player(
            &mut srv.server,
            pid,
            item_stack("minecraft:barrier", 1),
            false,
            true,
            entities::Prediction::Predicted,
        )
        .is_none(),
        "cancelling ItemSpawn must suppress drop_item_from_player"
    );

    // 2. drop_item
    let e2 = entities::drop_item(&mut srv.server, pid, item_stack("minecraft:cobweb", 2), true, 40)
        .expect("cobweb drop_item");
    assert_pinned_16(&srv, e2, "minecraft:cobweb");
    assert!(
        entities::drop_item(&mut srv.server, pid, item_stack("minecraft:barrier", 1), true, 40).is_none(),
        "cancelling ItemSpawn must suppress drop_item"
    );

    // 3. drop_inventory_stack
    let drop = entities::inventory_drop(srv.server.players_mut().players.get_mut(&pid).unwrap());
    let e3 = entities::drop_inventory_stack(&mut srv.server, level, drop, item_stack("minecraft:cobweb", 4));
    assert_ne!(e3, 0);
    assert_pinned_16(&srv, e3, "minecraft:cobweb");
    assert_eq!(
        entities::drop_inventory_stack(&mut srv.server, level, drop, item_stack("minecraft:barrier", 1)),
        0,
        "cancelling ItemSpawn must suppress drop_inventory_stack"
    );

    assert_eq!(seen.lock().unwrap().len(), 6);
}

#[test]
fn item_spawn_fires_on_level_ctx_drops_and_cobweb_break() {
    let (mut srv, _c) = boot();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    srv.server.set_game(Box::new(CobwebPinMode { seen: seen.clone() }));
    let level = srv.server.overworld().id;

    // 1. spawn_item_entity_ctx (deferred via EffectQueue when ItemSpawn is listened)
    assert!(entities::spawn_item_entity_ctx(
        &mut srv.server.level_ctx(level),
        Vec3::new(2.5, 201.5, 2.5),
        item_stack("minecraft:cobweb", 1),
    )
    .is_none());
    // 2. spawn_item_at_location_ctx
    assert!(entities::spawn_item_at_location_ctx(
        &mut srv.server.level_ctx(level),
        Vec3::new(3.5, 201.0, 2.5),
        item_stack("minecraft:cobweb", 2),
    )
    .is_none());
    // 3. drop_item_stack_ctx (container drop) + cancelled barrier
    entities::drop_item_stack_ctx(&mut srv.server.level_ctx(level), 4, 201, 5, item_stack("minecraft:cobweb", 5));
    entities::drop_item_stack_ctx(&mut srv.server.level_ctx(level), 4, 201, 5, item_stack("minecraft:barrier", 5));

    beichen_server::world::spawn::drain_spawn_requests(&mut srv.server);
    let items = srv.item_entities();
    assert_eq!(items.len(), 3, "cancelled barrier must not spawn; 3 cobweb drops must spawn");
    let mut total_count = 0;
    for (eid, _) in &items {
        assert_pinned_16(&srv, *eid, "minecraft:cobweb");
        if let EntData::Item { stack, .. } = &srv.server.entity_of(*eid).unwrap().data {
            total_count += stack.count;
        }
    }
    assert_eq!(total_count, 8);

    // 4. Breaking a cobweb block fires ItemSpawn synchronously and pins max_stack_size=16.
    let before = items.len();
    let web_pos = mc_data::math::BlockPos::new(1, 201, 0);
    let cobweb = mc_data::block::Block::from_name("minecraft:cobweb").unwrap().default_state();
    srv.server.level_mut(level).world.write_block_state(web_pos, cobweb);
    let p = srv.player_mut(N);
    p.inventory.selected = 0;
    p.inventory.slots[36] = mc_protocol::item::Slot(Some(item_stack("minecraft:shears", 1)));
    let pid = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, web_pos);

    let after = srv.item_entities();
    assert_eq!(after.len(), before + 1, "breaking cobweb with shears must spawn a cobweb drop immediately");
    let new_eid = after
        .iter()
        .map(|(eid, _)| *eid)
        .find(|eid| items.iter().all(|(old, _)| old != eid))
        .expect("new cobweb entity");
    assert_pinned_16(&srv, new_eid, "minecraft:cobweb");
    assert!(seen.lock().unwrap().len() >= 5);
}
