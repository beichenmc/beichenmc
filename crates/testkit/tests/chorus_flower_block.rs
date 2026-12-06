//! `ChorusFlowerBlock` (`ChorusFlowerBlock`) — growth/branching/death
//! over the `age` 0..=5 ladder, `canSurvive` with the chorus plant, the
//! delay-1 destroy tick and the gated projectile break.
//!
//! Covers:
//!   - `randomTick` (`ChorusFlowerBlock`): upward growth keeps
//!     the age (`placeGrownFlower` + `levelEvent(1033)`) and the
//!     cell becomes a `ChorusPlantBlock.getStateWithConnections` stem
//!     (`ChorusPlantBlock`); the branch path lands
//!     `age + 1` flowers or `placeDeadFlower` (DEAD_AGE 5 +
//!     `levelEvent(1034)`); `isRandomlyTicking` (`age < 5`) is the
//!     per-state `physics().randomly_ticking` flag.
//!   - `canSurvive`: `#supports_chorus_flower` (end_stone) or
//!     the stem below, or air below with exactly one side stem.
//!   - `updateShape` + `tick`: a non-UP neighbour
//!     change that breaks survival schedules a delay-1 `destroyBlock(pos,
//!     true)`; UP-only changes never pop a floating flower.
//!   - `onProjectileHit`: `mayInteract` + `mayBreak`
//!     (`Projectile`, `#impact_projectiles` +
//!     `projectiles_can_break_blocks`) → `destroyBlock(pos, true, projectile)`.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "ChorusBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn set_raw(srv: &mut TestServer, pos: BlockPos, state: mc_data::block::BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn named(name: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn flower_at(srv: &mut TestServer, pos: BlockPos, age: u32) {
    set_raw(srv, pos, named("minecraft:chorus_flower").with_property("age", &age.to_string()).unwrap());
}

/// Drive the `BlockState.randomTick` dispatch once at `pos`.
fn random_tick(srv: &mut TestServer, pos: BlockPos) {
    let state = srv.server.overworld().world.block_state(pos);
    let level = srv.server.overworld().id;
    beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
}

/// `blocks/chorus_flower.json` drops (survives-explosion + `this` entity
/// always true) — count the chorus flower items on the ground.
fn count_drops(srv: &TestServer) -> usize {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:chorus_flower"))
        .count()
}

fn level_events(c: &FakeClient, event_type: i32) -> Vec<BlockPos> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .map(|e| e.pos)
        .collect()
}

/// A snowball spawned clear of the player, flying at `aim` (feet space) —
/// amethyst_block.rs's helper.
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3, owner: Option<i32>) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        owner,
    )
}

#[test]
fn upward_growth_keeps_age_and_writes_a_connected_stem() {
    let (mut srv, mut c) = boot();
    // Random ticks off BEFORE the flower exists: each of the setup ticks below picks random positions in the
    // flower's subchunk (default speed 3), and a pick on the flower grows it upward ahead of the test's own
    // `random_tick` call — the age-3 cell becomes a `chorus_plant` stem and `age 3 ticks` fails. The natural pick
    // count depends on how many ticks the syncs spend, which the host load moves. The assertions are unchanged.
    srv.cmd("gamerule random_tick_speed 0");
    // Flower age 3 on end_stone (`#supports_chorus_flower` =
    // `minecraft:end_stone`), sky-clear above and two cells up.
    set_raw(&mut srv, BlockPos::new(2, 200, 0), named("minecraft:end_stone"));
    flower_at(&mut srv, BlockPos::new(2, 201, 0), 3);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `isRandomlyTicking` — `age < 5` only.
    assert!(
        state_at(&srv, BlockPos::new(2, 201, 0)).physics().randomly_ticking,
        "age 3 ticks"
    );
    let dead = named("minecraft:chorus_flower").with_property("age", "5").unwrap();
    assert!(!dead.physics().randomly_ticking, "DEAD_AGE 5 never ticks");

    // `randomTick` — the below-is-`#supports_chorus_flower` arm always
    // grows upward: the cell becomes the stem and the flower lands above
    // KEEPING its age (`placeGrownFlower`).
    random_tick(&mut srv, BlockPos::new(2, 201, 0));
    let stem = state_at(&srv, BlockPos::new(2, 201, 0));
    assert_eq!(stem.block().name(), "minecraft:chorus_plant", "cell becomes the stem");
    assert_eq!(stem.property("down"), Some("true"), "stem DOWN = #supports_chorus_plant below");
    assert_eq!(stem.property("up"), Some("true"), "stem UP connects to the grown flower");
    assert_eq!(
        (stem.property("north"), stem.property("south"), stem.property("west"), stem.property("east")),
        (Some("false"), Some("false"), Some("false"), Some("false")),
        "no side connections in the open"
    );
    let top = state_at(&srv, BlockPos::new(2, 202, 0));
    assert_eq!(top.block().name(), "minecraft:chorus_flower", "flower landed above");
    assert_eq!(top.property("age"), Some("3"), "upward growth keeps the age");
    // The server queues level events and flushes them at the end of a tick, so wait for the packet itself rather than
    // a fixed number of syncs (a fixed count races the flush under load).
    c.until(&mut srv, "grow levelEvent 1033", 40, |c| level_events(c, 1033).contains(&BlockPos::new(2, 202, 0)));
    assert_eq!(level_events(&c, 1033), vec![BlockPos::new(2, 202, 0)], "grow levelEvent 1033");
}

#[test]
fn age_four_flower_dies_when_growth_is_blocked() {
    let (mut srv, mut c) = boot();
    // The flower floats with air below and one side stem (the `canSurvive`
    // side attachment); dirt at (7, 203, 0) blocks
    // `allNeighborsEmpty(above, null)` so growth can never go
    // up, and `currentAge < 4` is false at age 4 →
    // `placeDeadFlower` unconditionally. Random ticks off before the
    // scene exists, as in the upward-growth test: a natural pick on the age-4
    // flower dies or grows it ahead of the test's own `random_tick` call.
    srv.cmd("gamerule random_tick_speed 0");
    set_raw(&mut srv, BlockPos::new(6, 201, 0), named("minecraft:air"));
    flower_at(&mut srv, BlockPos::new(6, 202, 0), 4);
    set_raw(&mut srv, BlockPos::new(7, 201, 0), named("minecraft:end_stone"));
    set_raw(&mut srv, BlockPos::new(7, 202, 0), named("minecraft:chorus_plant"));
    set_raw(&mut srv, BlockPos::new(7, 203, 0), named("minecraft:dirt"));
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    random_tick(&mut srv, BlockPos::new(6, 202, 0));
    let st = state_at(&srv, BlockPos::new(6, 202, 0));
    assert_eq!(st.block().name(), "minecraft:chorus_flower", "stays a flower");
    assert_eq!(st.property("age"), Some("5"), "DEAD_AGE 5");
    assert_eq!(state_at(&srv, BlockPos::new(6, 203, 0)).is_air(), true, "no growth above");
    c.until(&mut srv, "death levelEvent 1034", 40, |c| level_events(c, 1034).contains(&BlockPos::new(6, 202, 0)));
    assert_eq!(level_events(&c, 1034), vec![BlockPos::new(6, 202, 0)], "death levelEvent 1034");
}

#[test]
fn blocked_growth_branches_at_age_plus_one_or_dies() {
    let (mut srv, mut c) = boot();
    // Same blocked-growth scene at age 2: the branch loop draws
    // `nextInt(4)` attempts (+1 is not in play — no supported pillar), each
    // a random horizontal step. East lands on the side stem (fails
    // `isEmptyBlock(target)`); N/S/W are free. So one random tick always
    // ends in `createdBranch` (stem + `age + 1` flowers) or the dead flower.
    // Random ticks off before the scene exists, as in the upward-growth test.
    srv.cmd("gamerule random_tick_speed 0");
    set_raw(&mut srv, BlockPos::new(6, 201, 0), named("minecraft:air"));
    flower_at(&mut srv, BlockPos::new(6, 202, 0), 2);
    set_raw(&mut srv, BlockPos::new(7, 201, 0), named("minecraft:end_stone"));
    set_raw(&mut srv, BlockPos::new(7, 202, 0), named("minecraft:chorus_plant"));
    set_raw(&mut srv, BlockPos::new(7, 203, 0), named("minecraft:dirt"));
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    random_tick(&mut srv, BlockPos::new(6, 202, 0));
    let st = state_at(&srv, BlockPos::new(6, 202, 0));
    let branches = [
        BlockPos::new(6, 202, -1),
        BlockPos::new(6, 202, 1),
        BlockPos::new(5, 202, 0),
    ];
    if st.block().name() == "minecraft:chorus_plant" {
        // `createdBranch` → the cell becomes the stem and every landed
        // attempt grew an `age + 1` flower (`placeGrownFlower`).
        let landed = branches
            .iter()
            .filter(|p| state_at(&srv, **p).block().name() == "minecraft:chorus_flower")
            .count();
        assert!(landed >= 1, "at least one branch landed: {:?}", branches);
        for p in branches {
            let b = state_at(&srv, p);
            if b.block().name() == "minecraft:chorus_flower" {
                assert_eq!(b.property("age"), Some("3"), "branches grow at age + 1");
            }
        }
        // The east target is the pre-existing stem — never overwritten.
        assert_eq!(
            state_at(&srv, BlockPos::new(7, 202, 0)).block().name(),
            "minecraft:chorus_plant",
            "branch targets must be empty"
        );
    } else {
        //  — no attempt landed → `placeDeadFlower`.
        assert_eq!(st.block().name(), "minecraft:chorus_flower", "stays a flower");
        assert_eq!(st.property("age"), Some("5"), "DEAD_AGE 5");
        assert!(
            branches.iter().all(|p| state_at(&srv, *p).is_air()),
            "no branches landed"
        );
    }
}

#[test]
fn survival_matrix_matches_can_survive() {
    let (mut srv, _c) = boot();
    // Random ticks off before the tick below: a random tick destroys a flower that cannot survive
    // (`ChorusFlowerBlock.randomTick`), and this matrix reads the cells as placed.
    srv.cmd("gamerule random_tick_speed 0");
    let air = named("minecraft:air");

    // `#supports_chorus_flower` below (`end_stone`).
    set_raw(&mut srv, BlockPos::new(12, 200, 0), named("minecraft:end_stone"));
    flower_at(&mut srv, BlockPos::new(12, 201, 0), 0);
    // Plain dirt below — neither stem, support nor air.
    set_raw(&mut srv, BlockPos::new(14, 200, 0), named("minecraft:dirt"));
    flower_at(&mut srv, BlockPos::new(14, 201, 0), 0);
    // Air below + exactly one side stem (shared stem at (17, 202, 0)).
    flower_at(&mut srv, BlockPos::new(16, 202, 0), 0);
    set_raw(&mut srv, BlockPos::new(17, 201, 0), named("minecraft:end_stone"));
    set_raw(&mut srv, BlockPos::new(17, 202, 0), named("minecraft:chorus_plant"));
    // Air below + two side stems — rejects.
    flower_at(&mut srv, BlockPos::new(18, 202, 0), 0);
    set_raw(&mut srv, BlockPos::new(19, 201, 0), named("minecraft:end_stone"));
    set_raw(&mut srv, BlockPos::new(19, 202, 0), named("minecraft:chorus_plant"));
    // Air below + no side stem at all (far from every stem above).
    flower_at(&mut srv, BlockPos::new(26, 202, 0), 0);
    // Air below + a non-stem side block.
    flower_at(&mut srv, BlockPos::new(22, 202, 0), 0);
    set_raw(&mut srv, BlockPos::new(23, 202, 0), named("minecraft:dirt"));
    // Stem below (floating chain).
    set_raw(&mut srv, BlockPos::new(24, 200, 0), named("minecraft:chorus_plant"));
    flower_at(&mut srv, BlockPos::new(24, 201, 0), 0);
    // Clear the platform stone under the floating cells.
    for (x, y) in [(16, 201), (18, 201), (22, 201), (26, 201)] {
        set_raw(&mut srv, BlockPos::new(x, y, 0), air);
    }
    srv.tick_n(1);

    fn survives(srv: &mut TestServer, pos: BlockPos) -> bool {
        let level = srv.server.overworld().id;
        let state = srv.server.overworld().world.block_state(pos);
        beichen_world::behavior::can_survive(&srv.server.level_ctx(level), state, pos)
    }
    assert!(survives(&mut srv, BlockPos::new(12, 201, 0)), "end_stone support");
    assert!(!survives(&mut srv, BlockPos::new(14, 201, 0)), "dirt below is not support");
    assert!(survives(&mut srv, BlockPos::new(16, 202, 0)), "one side stem holds it");
    assert!(!survives(&mut srv, BlockPos::new(18, 202, 0)), "two side stems are invalid");
    assert!(!survives(&mut srv, BlockPos::new(26, 202, 0)), "floating alone is invalid");
    assert!(!survives(&mut srv, BlockPos::new(22, 202, 0)), "a dirt side block is not a stem");
    assert!(survives(&mut srv, BlockPos::new(24, 201, 0)), "stem below supports it");
}

#[test]
fn support_loss_schedules_the_destroy_tick_but_up_changes_never_do() {
    let (mut srv, mut c) = boot();
    // (26, 202, 0) floats on one side stem; (30, 202, 0) sits on stone
    // (already unsalvageable) — far enough that the scenes do not touch.
    // Random ticks off before the scene exists, as in the upward-growth test.
    srv.cmd("gamerule random_tick_speed 0");
    flower_at(&mut srv, BlockPos::new(26, 202, 0), 1);
    set_raw(&mut srv, BlockPos::new(27, 201, 0), named("minecraft:end_stone"));
    set_raw(&mut srv, BlockPos::new(27, 202, 0), named("minecraft:chorus_plant"));
    set_raw(&mut srv, BlockPos::new(30, 201, 0), named("minecraft:stone"));
    flower_at(&mut srv, BlockPos::new(30, 202, 0), 1);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `updateShape` skips the schedule for UP-only changes — the
    // unattached flower survives a neighbour change above.
    srv.cmd("setblock 30 203 0 minecraft:dirt");
    srv.tick_n(3);
    assert_eq!(
        state_at(&srv, BlockPos::new(30, 202, 0)).block().name(),
        "minecraft:chorus_flower",
        "an UP neighbour change never pops it"
    );

    // Breaking the side stem is a non-UP change → delay-1 tick →
    // `ChorusFlowerBlock.tick` (ChorusFlowerBlock) `destroyBlock(pos, true)`, which passes no entity, so
    // `chorus_flower.json`'s `entity_properties` on `this` fails and nothing drops.
    let before = count_drops(&srv);
    srv.cmd("setblock 27 202 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(
        state_at(&srv, BlockPos::new(26, 202, 0)).block().name(),
        "minecraft:air",
        "the scheduled tick destroys the flower"
    );
    assert_eq!(count_drops(&srv) - before, 0, "destroyBlock(pos, true) has no entity: no chorus flower item");

    // The stone-supported flower breaks on its non-UP support change too.
    let before = count_drops(&srv);
    srv.cmd("setblock 30 201 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(
        state_at(&srv, BlockPos::new(30, 202, 0)).block().name(),
        "minecraft:air",
        "support loss destroys it after the delay"
    );
    assert_eq!(count_drops(&srv) - before, 0, "the scheduled destroy has no entity: no drop");
}

#[test]
fn impact_projectile_breaks_the_flower_behind_may_break() {
    let (mut srv, mut c) = boot();
    // Two flowers on end_stone along the amethyst test's firing lines.
    set_raw(&mut srv, BlockPos::new(0, 200, 3), named("minecraft:end_stone"));
    flower_at(&mut srv, BlockPos::new(0, 201, 3), 2);
    set_raw(&mut srv, BlockPos::new(0, 200, -3), named("minecraft:end_stone"));
    flower_at(&mut srv, BlockPos::new(0, 201, -3), 2);
    // Random ticks off before the first tick: `ChorusFlowerBlock.randomTick` grows the age-2 flower into a plant.
    srv.cmd("gamerule random_tick_speed 0");
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `mayBreak` (`Projectile`): the snowball is in
    // `#impact_projectiles` (26.2 includes arrows/tridents too) and the
    // gamerule defaults on (`GameRules`).
    let snowball = mc_data::entity::EntityType::from_name("minecraft:snowball").expect("type");
    assert!(
        mc_data::tags::contains("minecraft:entity_type", "impact_projectiles", snowball.0),
        "snowballs are impact projectiles"
    );
    let before = count_drops(&srv);
    throw_snowball(&mut srv, Vec3::new(0.5, 201.5, 1.6), Vec3::new(0.5, 201.58, 3.5), None);
    c.sync(&mut srv, 8);
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, 3)).block().name(),
        "minecraft:air",
        "the snowball destroys the flower"
    );
    assert_eq!(count_drops(&srv) - before, 1, "destroyBlock(pos, true, projectile) drops it");

    // Gamerule off (`GameRules.PROJECTILES_CAN_BREAK_BLOCKS`) — `mayBreak`
    // is false and the flower stands.
    srv.cmd("gamerule projectiles_can_break_blocks false");
    throw_snowball(&mut srv, Vec3::new(0.5, 201.5, -1.6), Vec3::new(0.5, 201.58, -3.5), None);
    c.sync(&mut srv, 8);
    assert_eq!(
        state_at(&srv, BlockPos::new(0, 201, -3)).block().name(),
        "minecraft:chorus_flower",
        "projectiles_can_break_blocks false keeps the flower"
    );
    srv.cmd("gamerule projectiles_can_break_blocks true");
}

/// `Projectile.canBreakBlockInAdventureMode` (`Projectile`, 26.3):
/// with an owner set, the `canBreak` branch is taken and its null predicate
/// refuses the break, unless the owner is a player in survival or creative
/// . A survival player's shot breaks the flower; an adventure player's
/// shot and a mob's shot leave it standing.
#[test]
fn owned_impact_projectile_breaks_only_for_a_survival_or_creative_owner() {
    let (mut srv, mut c) = boot();
    set_raw(&mut srv, BlockPos::new(0, 200, 3), named("minecraft:end_stone"));
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");
    let flower = BlockPos::new(0, 201, 3);
    let player = srv.eid(N);
    let zombie = srv.summon_eid("minecraft:zombie", 40.5, 201.0, 40.5, "{}");
    let from = Vec3::new(0.5, 201.5, 1.6);
    let aim = Vec3::new(0.5, 201.58, 3.5);

    srv.cmd(&format!("gamemode survival {}", N));
    flower_at(&mut srv, flower, 2);
    let before = count_drops(&srv);
    throw_snowball(&mut srv, from, aim, Some(player));
    c.sync(&mut srv, 8);
    assert_eq!(state_at(&srv, flower).block().name(), "minecraft:air", "a survival owner breaks the flower");
    assert_eq!(count_drops(&srv) - before, 1, "destroyBlock(pos, true, projectile) drops it");

    srv.cmd(&format!("gamemode adventure {}", N));
    flower_at(&mut srv, flower, 2);
    throw_snowball(&mut srv, from, aim, Some(player));
    c.sync(&mut srv, 8);
    assert_eq!(
        state_at(&srv, flower).block().name(),
        "minecraft:chorus_flower",
        "an adventure-mode owner's shot stands the flower"
    );

    flower_at(&mut srv, flower, 2);
    throw_snowball(&mut srv, from, aim, Some(zombie));
    c.sync(&mut srv, 8);
    assert_eq!(
        state_at(&srv, flower).block().name(),
        "minecraft:chorus_flower",
        "a mob owner's shot stands the flower"
    );
    srv.cmd(&format!("gamemode survival {}", N));
}
