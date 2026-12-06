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
