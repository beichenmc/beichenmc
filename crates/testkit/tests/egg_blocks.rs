//! `TurtleEggBlock` (`TurtleEggBlock`) and `FrogspawnBlock`
//! (`FrogspawnBlock`):
//!
//! - turtle egg: `randomTick` needs the `TURTLE_EGG_HATCH_CHANCE` roll
//!   *and* a `#minecraft:sand` base — it cracks `HATCH` up to 2, then hatches
//!   one turtle per egg; `decreaseEggs` walks down `EGGS` and destroys
//!   the last one; `onPlace` fires the sand sparkle (2012);
//! - frogspawn: `onPlace` arms `3600..12000`, `tick` either
//!   destroys the support-less spawn or hatches 2..5 tadpoles at `y - 0.5`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{frogspawn, turtle_egg};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "EggBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn prop(state: BlockState, key: &str) -> Option<i32> {
    state.property(key).and_then(|v| v.parse().ok())
}

fn set(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let _ = srv.cmd(&format!(
        "setblock {} {} {} {name}",
        pos.x, pos.y, pos.z
    ));
}

/// `TurtleEggBlock.randomTick`: crack to `MAX_HATCH_LEVEL`, then
/// hatch one turtle per egg. Uses the hatch-chance override so the roll always
/// passes, and `moss_block`-free sand below.
#[test]
fn turtle_egg_cracks_then_hatches_on_sand() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(4, 201, 0);
    set(&mut srv, BlockPos::new(4, 200, 0), "minecraft:sand");
    set(&mut srv, pos, "minecraft:turtle_egg");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:turtle_egg");

    turtle_egg::set_hatch_chance_override(Some(1.0));
    let tick = |srv: &mut TestServer| {
        let st = state_at(srv, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    };
    // HATCH 0 -> 1 -> 2, no turtle yet.
    tick(&mut srv);
    assert_eq!(prop(state_at(&srv, pos), "hatch"), Some(1));
    tick(&mut srv);
    assert_eq!(prop(state_at(&srv, pos), "hatch"), Some(2));
    assert!(srv
        .server
        .overworld()
        .entities
        .iter()
        .all(|e| !matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:turtle")));

    // Third tick hatches: the egg is gone and one turtle per egg exists.
    // The spawn request drains on the server tick (the level's spawn pass).
    tick(&mut srv);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air");
    srv.tick();
    let turtles: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:turtle"))
        .map(|e| e.eid)
        .collect();
    assert_eq!(turtles.len(), 1, "one egg -> one baby turtle, got {turtles:?}");
    let young = srv
        .server
        .entity_of(turtles[0])
        .map(|e| match &e.data {
            EntData::Mob(m) => m.age,
            _ => 0,
        })
        .unwrap_or(0);
    // `setAge(-24000)` at spawn; the drained tick already ages it once.
    assert!(
        (-24000..=-23990).contains(&young),
        "hatchling age starts at -24000, got {young}"
    );
    turtle_egg::set_hatch_chance_override(None);
}

/// The hatch roll also needs a sand base (`onSand`): a stone base
/// never cracks, whatever the chance attribute says.
#[test]
fn turtle_egg_needs_a_sand_base() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(6, 201, 0);
    set(&mut srv, BlockPos::new(6, 200, 0), "minecraft:stone");
    set(&mut srv, pos, "minecraft:turtle_egg");
    turtle_egg::set_hatch_chance_override(Some(1.0));
    for _ in 0..4 {
        let st = state_at(&srv, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    }
    assert_eq!(prop(state_at(&srv, pos), "hatch"), Some(0), "no crack on stone");
    turtle_egg::set_hatch_chance_override(None);
}

/// `decreaseEggs`: a 2-egg block steps down to 1, then the last egg
/// destroys the block without drops.
#[test]
fn decreasing_eggs_walks_down_the_count() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let pos = BlockPos::new(8, 201, 0);
    set(&mut srv, BlockPos::new(8, 200, 0), "minecraft:sand");
    set(&mut srv, pos, "minecraft:turtle_egg");
    // Seed two eggs (`EGGS` is the placement-merge property).
    let base = state_at(&srv, pos);
    let two = base.with_property("eggs", "2").unwrap_or(base);
    srv.server.set_block(beichen_server::level::LevelId::OVERWORLD, pos, two, 3);
    assert_eq!(prop(state_at(&srv, pos), "eggs"), Some(2));

    let st = state_at(&srv, pos);
    turtle_egg::decrease_eggs(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(prop(state_at(&srv, pos), "eggs"), Some(1));
    let st = state_at(&srv, pos);
    turtle_egg::decrease_eggs(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air");
}

/// `FrogspawnBlock.tick` hatches 2..5 tadpoles at `y - 0.5` when the
/// support holds, and destroys the spawn when it does not.
#[test]
fn frogspawn_hatches_tadpoles_or_dies() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Water below, air above: `mayPlaceOn`.
    let pos = BlockPos::new(10, 201, 0);
    set(&mut srv, BlockPos::new(10, 200, 0), "minecraft:water");
    set(&mut srv, pos, "minecraft:frogspawn");
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:frogspawn");
    let survives = {
        let mut ctx = srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD);
        frogspawn::can_survive(&mut ctx, pos)
    };
    assert!(survives, "water below supports the spawn");

    let st = state_at(&srv, pos);
    frogspawn::tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), pos, st);
    assert_eq!(state_at(&srv, pos).block().name(), "minecraft:air");
    // The tadpole spawn requests drain on the server tick.
    srv.tick();
    let tadpoles: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:tadpole"))
        .map(|e| e.eid)
        .collect();
    assert!(
        (2..=5).contains(&tadpoles.len()),
        "2..5 tadpoles, got {}",
        tadpoles.len()
    );
    for eid in &tadpoles {
        // `snapTo(x, y - 0.5, z, …)` then the swim physics settles it in the
        // water cell; the spawn height is one half-block below the pad.
        let y = srv.server.entity_of(*eid).map(|e| e.pos.y).unwrap_or(0.0);
        assert!(
            (199.5..201.0).contains(&y),
            "spawned around y - 0.5, got {y}"
        );
        let persistent = srv.server.entity_of(*eid).map(|e| match &e.data {
            EntData::Mob(m) => m.persistence_required,
            _ => false,
        });
        assert_eq!(persistent, Some(true), "setPersistenceRequired");
    }

    // A spawn whose support is gone is destroyed by the tick.
    let orphan = BlockPos::new(12, 205, 0);
    set(&mut srv, orphan, "minecraft:frogspawn");
    let st = state_at(&srv, orphan);
    frogspawn::tick(&mut srv.server.level_ctx(beichen_server::level::LevelId::OVERWORLD), orphan, st);
    assert_eq!(state_at(&srv, orphan).block().name(), "minecraft:air");
}

/// `TurtleEggBlock` extra cases from the parallel branch that the original
/// suite did not pin: the `day.json` chance curve, the `2012` sand sparkle on
/// place and the `step_on`/`fall_on` rolls behind `EggBreaker`.
#[test]
fn turtle_egg_hatch_chance_sand_sparkle_and_trample_rolls() {
    use beichen_world::blocks::turtle_egg::{self, EggBreaker};

    // `environmentAttributes().getValue(TURTLE_EGG_HATCH_CHANCE)`: 1.0 in the
    // 21062..21905 window, the 0.002 default elsewhere (`day.json`).
    assert_eq!(turtle_egg::turtle_egg_hatch_chance(21_062), 1.0);
    assert_eq!(turtle_egg::turtle_egg_hatch_chance(21_904), 1.0);
    assert_eq!(turtle_egg::turtle_egg_hatch_chance(21_905), 0.002);
    assert_eq!(turtle_egg::turtle_egg_hatch_chance(0), 0.002);
    assert_eq!(turtle_egg::turtle_egg_hatch_chance(24_000 + 21_062), 1.0, "the track repeats daily");

    let (mut srv, _c) = boot();
    // `onPlace`: the sparkle fires once on a sand base.
    set(&mut srv, BlockPos::new(8, 200, 0), "minecraft:sand");
    set(&mut srv, BlockPos::new(8, 201, 0), "minecraft:turtle_egg");
    let level = srv.server.overworld().id;
    let events = &srv.server.effects.level_events;
    assert!(
        events.iter().any(|ev| {
            ev.level == level
                && matches!(
                    ev.kind,
                    beichen_server::effects::LevelEventKind::Plain { event: 2012, pos, data: 15 }
                        if pos == BlockPos::new(8, 201, 0)
                )
        }),
        "the sand placement fires level event 2012: {events:?}"
    );

    // `canDestroyEgg`: turtles/bats and non-living entities never break an egg.
    assert!(!turtle_egg::can_destroy_egg(EggBreaker::Immune, true));
    assert!(!turtle_egg::can_destroy_egg(EggBreaker::NotLiving, true));
    assert!(turtle_egg::can_destroy_egg(EggBreaker::Player, false));
    assert!(turtle_egg::can_destroy_egg(EggBreaker::Living { zombie: false }, true));
    assert!(!turtle_egg::can_destroy_egg(EggBreaker::Living { zombie: false }, false));

    // `fall_on` exempts zombies before the roll.
    let pos = BlockPos::new(9, 201, 0);
    set(&mut srv, pos, "minecraft:turtle_egg");
    let before = state_at(&srv, pos);
    for _ in 0..40 {
        turtle_egg::fall_on(
            &mut srv.server.level_ctx(level),
            pos,
            before,
            EggBreaker::Living { zombie: true },
        );
    }
    assert_eq!(state_at(&srv, pos), before, "a zombie never tramples by falling");
    // A non-player only tramples with `mob_griefing` on (`canDestroyEgg`);
    // gamerules default it to true in vanilla.
    let mut lost = false;
    for _ in 0..400 {
        turtle_egg::fall_on(
            &mut srv.server.level_ctx(level),
            pos,
            before,
            EggBreaker::Player,
        );
        if state_at(&srv, pos) != before {
            lost = true;
            break;
        }
    }
    assert!(lost, "the 1/3 fall roll breaks an egg within 400 tries");
}
