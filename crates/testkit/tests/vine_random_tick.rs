//! `VineBlock.randomTick` (`VineBlock`) under `spread_vines`: the one-in-four roll (`nextInt(4)`) comes first,
//! and a miss consumes nothing else; a hit draws a direction (`Direction.getRandom`, `nextInt(6)`) and a horizontal face
//! the vine lacks grows onto the air beside it. The seeds are searched so the draws are known in advance.

use beichen_testkit::TestServer;
use beichen_world::access::LevelAccess;
use beichen_world::blocks::set;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_random::LegacyRandomSource;

fn state(name: &str) -> BlockState {
    Block::from_name(name)
        .map(|b| b.default_state())
        .unwrap_or_else(|| panic!("block {name}"))
}

/// The first seed whose level-RNG calls return `want` (`(bound, value)` per `nextInt(bound)`, in order).
fn seed_drawing(want: &[(i32, i32)]) -> i64 {
    (0i64..)
        .find(|&seed| {
            let mut random = LegacyRandomSource::new(seed);
            want.iter().all(|&(bound, value)| random.next_int_bound(bound) == value)
        })
        .expect("a seed with those draws")
}

/// Drive `BlockState.randomTick` at `pos` once, with the level RNG seeded `seed`.
fn random_tick_seeded(srv: &mut TestServer, pos: BlockPos, seed: i64) {
    let level = srv.server.overworld().id;
    let state = srv.server.overworld().world.block_state(pos);
    let mut ctx = srv.server.level_ctx(level);
    ctx.world_ticks_mut().random = LegacyRandomSource::new(seed);
    beichen_world::behavior::random_tick(&mut ctx, pos, state);
}

#[test]
fn a_missed_roll_consumes_exactly_one_nextint_four() {
    // VineBlock: `random.nextInt(4) == 0` is the tick's first draw, and a miss returns with nothing else drawn.
    let seed = seed_drawing(&[(4, 1)]);
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let vine = BlockPos::new(0, 201, 0);
    assert!(srv.server.overworld_mut().world.set_block(vine, set(state("minecraft:vine"), "north", "true")));

    random_tick_seeded(&mut srv, vine, seed);

    let level = srv.server.overworld().id;
    let mut ctx = srv.server.level_ctx(level);
    let mut expected = LegacyRandomSource::new(seed);
    expected.next_int_bound(4);
    assert_eq!(
        ctx.world_ticks_mut().random.next_long(),
        expected.next_long(),
        "the level RNG has advanced by the one roll and nothing more (VineBlock)"
    );
    assert_eq!(
        srv.server.overworld().world.block_state(vine).property("north"),
        Some("true"),
        "a missed roll leaves the vine as it was"
    );
}

#[test]
fn a_north_roll_grows_a_vine_east_onto_the_air_north_of_it() {
    // VineBlock: the roll picks NORTH (`Direction.values()[2]`), the vine has no north face, the air north
    // of it is free, and the face clockwise of NORTH (EAST) is held by the vine and backed by stone, so the new piece takes
    // the EAST face (VineBlock).
    let seed = seed_drawing(&[(4, 0), (6, 2)]);
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let vine = BlockPos::new(0, 201, 0);
    let grown = BlockPos::new(0, 201, -1);
    assert!(srv.server.overworld_mut().world.set_block(vine, set(state("minecraft:vine"), "east", "true")));
    assert!(srv.server.overworld_mut().world.set_block(BlockPos::new(1, 201, 0), state("minecraft:stone")));
    assert!(srv.server.overworld_mut().world.set_block(BlockPos::new(1, 201, -1), state("minecraft:stone")));
    assert!(srv.server.overworld().world.block_state(grown).is_air(), "the cell the vine grows into is air");

    random_tick_seeded(&mut srv, vine, seed);

    let placed = srv.server.overworld().world.block_state(grown);
    assert_eq!(placed.block().name(), "minecraft:vine", "the vine grows onto the air to its north");
    assert_eq!(placed.property("east"), Some("true"), "the new piece holds the EAST face (VineBlock)");
}
