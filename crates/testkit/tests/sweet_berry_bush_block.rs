//! `SweetBerryBushBlock`
//! (`SweetBerryBushBlock`):
//! - `randomTick` (`SweetBerryBushBlock`): `age < 3` and a 1/5
//!   roll under light 9 grows one age (flag 2).
//! - `useWithoutItem`: `AGE > 1` harvests
//!   `minecraft:harvest/sweet_berry_bush` (age 3 adds +1 to the 1-2 base)
//!   and resets to `AGE = 1`; bone meal bumps one age
//!   (`performBonemeal`).
//! - `entityInside`: living non-fox/non-bee entities stick
//!   (`makeStuckInBlock(0.8, 0.75, 0.8)`) and take 1.0 `sweet_berry_bush`
//!   damage while moving through a bush of `AGE != 0`.
//! - `VegetationBlock.canSurvive/updateShape`
//!   (`VegetationBlock`): `supports_vegetation` below.

use beichen_server::gameplay::bonemeal;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "BerryBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // `random_tick_speed = 0` — world random ticks off; each test drives the
    // `randomTick` bodies explicitly, so growth cannot race the assertions.
    beichen_world::gamerules::parse_set(&mut srv.server.core.gamerules, "random_tick_speed", "0");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = state_at(srv, pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

fn age_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos).property("age").unwrap_or("0").parse().unwrap()
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            // Sum the stack COUNTS: dropped berries merge into shared
            // item entities, so counting entities under-counts.
            EntData::Item { stack, .. } if stack.item.name() == name => Some(stack.count as usize),
            _ => None,
        })
        .sum()
}

#[test]
fn growth_bonemeal_and_the_harvest_reset() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:dirt"));
    set(&mut srv, pos, named("minecraft:sweet_berry_bush"));

    // `randomTick`: the 1/5 roll steps the age one at a time
    // (p(no step in 500) ~ 1.4e-49) up to `MAX_AGE = 3`.
    for age in 0..3u32 {
        for _ in 0..500 {
            random_tick(&mut srv, pos);
            if age_at(&srv, pos) != age {
                break;
            }
        }
        assert_eq!(age_at(&srv, pos), age + 1, "age {age} grows one step");
    }
    // `isRandomlyTicking` — the age-3 bush never grows further.
    for _ in 0..50 {
        random_tick(&mut srv, pos);
    }
    assert_eq!(age_at(&srv, pos), 3, "3 is the cap");

    // Bonemeal: `performBonemeal` bumps one age. The bush
    // sits in a sealed stone shell so random ticks cannot grow it past the
    // young stage (the `randomTick` growth needs light 9).
    for x in 3..=5 {
        for y in 200..=202 {
            for z in -1..=1 {
                set(&mut srv, BlockPos::new(x, y, z), named("minecraft:stone"));
            }
        }
    }
    set(&mut srv, BlockPos::new(4, 200, 0), named("minecraft:dirt"));
    set(&mut srv, BlockPos::new(4, 201, 0), named("minecraft:sweet_berry_bush"));
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, BlockPos::new(4, 201, 0)));
    assert_eq!(age_at(&srv, BlockPos::new(4, 201, 0)), 1, "one meal, one age");

    // Harvest: an age-3 bush drops 2..=3 sweet berries
    // (the age-3 pool adds +1 to the 1-2 base) and resets to `AGE = 1`.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 2.5, 202.0, 0.5);
    c.sync(&mut srv, 2);
    c.place(&mut srv, BlockPos::new(2, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(age_at(&srv, pos), 1, "harvest resets the bush");
    // Ground + inventory: the player picks drops up during the syncs.
    let berries = count_drops(&srv, "minecraft:sweet_berries") + srv.count_item(N, "sweet_berries") as usize;
    assert!((2..=3).contains(&berries), "age 3 harvest drops 2..=3, got {berries}");

    // A young bush (`AGE <= 1`) PASSes — no reset, no drops (ground +
    // inventory counted together: the player picks the earlier drops up).
    let total = |srv: &TestServer| count_drops(srv, "minecraft:sweet_berries") as i32 + srv.count_item(N, "sweet_berries");
    let before = total(&srv);
    c.place(&mut srv, BlockPos::new(4, 201, 0), 1);
    c.sync(&mut srv, 4);
    assert_eq!(age_at(&srv, BlockPos::new(4, 201, 0)), 1, "age 1 is not harvestable");
    assert_eq!(total(&srv), before, "no drops from a young bush");
}

#[test]
fn thorns_hurt_moving_entities_and_the_bush_pops_off_dirt() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(2, 201, 0);
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:dirt"));
    set(&mut srv, pos, named("minecraft:sweet_berry_bush").with_property("age", "2").unwrap());
    srv.set_food(N, 6, 0.0);
    srv.tp(N, 2.5, 201.3, 0.5);
    c.sync(&mut srv, 2);

    // Standing still costs nothing (`movement.horizontalDistanceSqr() > 0`).
    let before = srv.health(N);
    srv.tick_n(5);
    assert_eq!(srv.health(N), before, "a still entity takes no thorns");

    // Moving inside a `AGE != 0` bush costs 1.0 `sweet_berry_bush`.
    for i in 0..20 {
        c.move_to(&mut srv, 2.5 + (i % 2) as f64 * 0.2, 201.3, 0.5, true);
        c.sync(&mut srv, 1);
    }
    assert!(srv.health(N) < before, "thorns draw blood when moving ({before} -> {})", srv.health(N));

    // `AGE == 0` bushes never hurt.
    let young = BlockPos::new(8, 201, 0);
    set(&mut srv, BlockPos::new(8, 200, 0), named("minecraft:dirt"));
    set(&mut srv, young, named("minecraft:sweet_berry_bush"));
    srv.player_mut(N).health = 20.0;
    srv.tp(N, 8.5, 201.7, 0.5);
    c.sync(&mut srv, 2);
    let before = srv.health(N);
    for i in 0..20 {
        c.move_to(&mut srv, 8.5 + (i % 2) as f64 * 0.2, 201.7, 0.5, true);
        c.sync(&mut srv, 1);
    }
    assert_eq!(srv.health(N), before, "an age-0 bush is harmless");

    // `VegetationBlock.updateShape` (`VegetationBlock`): the
    // bush pops as soon as its `supports_vegetation` soil is gone.
    set(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:stone"));
    let floor = BlockPos::new(2, 200, 0);
    let level = srv.server.overworld().id;
    let cell_state = state_at(&srv, pos);
    let floor_state = state_at(&srv, floor);
    {
        let ctx = srv.server.level_ctx(level);
        assert!(
            !beichen_world::blocks::can_survive_state(&ctx, cell_state, pos),
            "stone does not hold a bush"
        );
        let out = beichen_world::blocks::update_shape(
            &mut srv.server.level_ctx(level),
            pos,
            cell_state,
            0,
            floor,
            floor_state,
        );
        assert_eq!(out.block().name(), "minecraft:air", "the bush pops");
    }
}
