//! `CandleBlock` (`CandleBlock`) + `AbstractCandleBlock`
//! (`AbstractCandleBlock`) — candle stacking, lighting and
//! extinguishing.
//!
//! Covers:
//!   - `canBeReplaced` (`CandleBlock`) + `getStateForPlacement`
//!     : the same candle item stacks onto its own state,
//!     cycling `CANDLES` 1→2→3→4 (never under secondary use); at 4 the
//!     next candle places above.
//!   - `useItemOn` → `AbstractCandleBlock.extinguish`
//!     (`AbstractCandleBlock`): empty hand + `mayBuild` +
//!     LIT → `setLit(false)` (flag 11), smoke at each `getParticleOffsets`
//!     cell and `block.candle.extinguish`.
//!   - `onProjectileHit` (`AbstractCandleBlock`): an on-fire
//!     projectile lights an unlit, unwaterlogged candle (`canBeLit`,
//!     `CandleBlock`).
//!   - `canSurvive` (`CandleBlock`):
//!     `canSupportCenter(pos.below(), UP)` — placement-time only: vanilla
//!     `updateShape` never pops a candle whose support broke
//!     (the candle floats).
//!   - `FlintAndSteelItem.useOn` lighting (already generic in
//!     `items.rs flint_and_steel_use_on`) stays lit through the PASS chain.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::PlaceContext;
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CandleBot";
/// Stacking cell.
const STACK: BlockPos = BlockPos::new(2, 201, 0);
/// Sneak-stacking cell.
const SNEAK: BlockPos = BlockPos::new(4, 201, 0);
/// Light + extinguish cell.
const LIGHT: BlockPos = BlockPos::new(6, 201, 0);
/// Projectile cell.
const PROJ: BlockPos = BlockPos::new(10, 201, 0);
/// Support-break cell.
const FLOAT: BlockPos = BlockPos::new(14, 201, 0);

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

fn candles_at(srv: &TestServer, pos: BlockPos) -> u32 {
    state_at(srv, pos)
        .property("candles")
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

fn sounds(c: &FakeClient, name: &str) -> usize {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named(name))
        .count()
}

/// A snowball spawned clear of the player, flying at `aim` (feet space) —
/// amethyst_block.rs's helper.
fn throw_snowball(srv: &mut TestServer, from: Vec3, aim: Vec3) -> i32 {
    let d = Vec3::new(aim.x - from.x, aim.y - from.y, aim.z - from.z);
    let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
    let speed = 1.5;
    let item = Item::from_name("minecraft:snowball").expect("snowball");
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: ThrowableKind::Snowball,
            owner: None,
            life: 0,
            stack: ItemStack { item, count: 1, patch: Default::default() },
            accel: 0.0,
        },
        from,
        Vec3::new(d.x / len * speed, d.y / len * speed, d.z / len * speed),
        0.0,
        0.0,
        None,
    )
}

/// Place one candle at `pos` by clicking the top face of the cell below.
fn place_candle(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    c.place(srv, BlockPos::new(pos.x, pos.y - 1, pos.z), 1);
}

#[test]
fn candle_stacking_cycles_one_to_four() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "candle", 8);
    c.hold(&mut srv, "candle");
    c.sync(&mut srv, 2);

    place_candle(&mut srv, &mut c, STACK);
    assert_eq!(candles_at(&srv, STACK), 1, "fresh candle");
    // `canBeReplaced` (`CandleBlock`) + `getStateForPlacement`
    // (`state.cycle(CANDLES)`): the same item stacks 2, 3, 4.
    for want in 2..=4 {
        c.place(&mut srv, STACK, 1);
        assert_eq!(candles_at(&srv, STACK), want, "stack cycles to {want}");
    }
    // At 4 `canBeReplaced` stops merging, so the fifth candle targets the top
    // cell. A candle cannot stand on a candle: `CandleBlock.canSurvive`
    // (`CandleBlock`) needs `canSupportCenter(UP)` on the block
    // below, and every candle shape tops out at y=6 (`CandleBlock`),
    // so `getFaceShape(UP)` is empty (`VoxelShape`).
    c.place(&mut srv, STACK, 1);
    assert_eq!(candles_at(&srv, STACK), 4, "stack stops at 4");
    let top = BlockPos::new(STACK.x, STACK.y + 1, STACK.z);
    assert_eq!(state_at(&srv, top).block().name(), "minecraft:air", "fifth candle refused");

    // Secondary use (`!context.isSecondaryUseActive()`): sneaking
    // with a candle in hand never merges.
    place_candle(&mut srv, &mut c, SNEAK);
    c.input_move(&mut srv, false, false, false, false, false, true, false);
    c.place(&mut srv, SNEAK, 1);
    c.input_move(&mut srv, false, false, false, false, false, false, false);
    assert_eq!(candles_at(&srv, SNEAK), 1, "sneak does not merge");
    assert_eq!(
        state_at(&srv, BlockPos::new(SNEAK.x, SNEAK.y + 1, SNEAK.z)).block().name(),
        "minecraft:air",
        "no candle stands on a candle"
    );
}

#[test]
fn empty_hand_extinguishes_a_lit_candle() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "candle", 1);
    c.hold(&mut srv, "candle");
    c.sync(&mut srv, 2);
    place_candle(&mut srv, &mut c, LIGHT);
    assert_eq!(state_at(&srv, LIGHT).property("lit"), Some("false"), "starts unlit");

    // Flint and steel lights it (`FlintAndSteelItem.useOn` — the generic
    // `items.rs flint_and_steel_use_on` name table).
    srv.give(N, "flint_and_steel", 1);
    c.hold(&mut srv, "flint_and_steel");
    c.sync(&mut srv, 2);
    c.place(&mut srv, LIGHT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, LIGHT).property("lit"), Some("true"), "flint and steel lights");
    // `level.playSound(player, …)` (`FlintAndSteelItem`) skips the lighter itself: the sound goes to
    // everyone else nearby, so this client hears nothing.
    assert_eq!(sounds(&c, "minecraft:item.flintandsteel.use"), 0, "the lighter does not hear its own flint");

    // `CandleBlock.useItemOn` (`CandleBlock`) with an empty
    // hand + `mayBuild` + LIT → `extinguish` (`AbstractCandleBlock`).
    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 2);
    c.place(&mut srv, LIGHT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, LIGHT).property("lit"), Some("false"), "empty hand extinguishes");
    assert_eq!(sounds(&c, "minecraft:block.candle.extinguish"), 1, "extinguish sound");
    // One smoke puff per `getParticleOffsets` cell (1 candle = 1 puff) —
    // `LevelParticles` is encode-only, so assert on the raw frame ids.
    let puffs = c
        .seen_ids()
        .into_iter()
        .filter(|id| *id == wp::LevelParticles::ID)
        .count();
    assert_eq!(puffs, 1, "one smoke puff");

    // An unlit candle is not an extinguish target — the click PASSes.
    c.place(&mut srv, LIGHT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(sounds(&c, "minecraft:block.candle.extinguish"), 1, "no second extinguish");
}

#[test]
fn fire_projectile_lights_the_candle() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "candle", 1);
    c.hold(&mut srv, "candle");
    c.sync(&mut srv, 2);
    place_candle(&mut srv, &mut c, PROJ);
    c.sync(&mut srv, 2);

    // A cold snowball is a no-op (`onProjectileHit` gates on `isOnFire`,
    // `AbstractCandleBlock`).
    throw_snowball(
        &mut srv,
        Vec3::new(PROJ.x as f64 + 0.5, 201.25, PROJ.z as f64 - 1.5),
        Vec3::new(PROJ.x as f64 + 0.5, 201.25, PROJ.z as f64 + 0.5),
    );
    srv.tick_n(6);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, PROJ).property("lit"), Some("false"), "cold projectile no-op");

    // An on-fire projectile lights it (`canBeLit`).
    let eid = throw_snowball(
        &mut srv,
        Vec3::new(PROJ.x as f64 + 0.5, 201.25, PROJ.z as f64 - 1.5),
        Vec3::new(PROJ.x as f64 + 0.5, 201.25, PROJ.z as f64 + 0.5),
    );
    srv.server.entity_of_mut(eid).expect("snowball").remaining_fire_ticks = 40;
    srv.tick_n(6);
    c.sync(&mut srv, 2);
    assert_eq!(state_at(&srv, PROJ).property("lit"), Some("true"), "fire projectile lights");
}

#[test]
fn candle_floats_when_the_support_breaks() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "candle", 1);
    c.hold(&mut srv, "candle");
    c.sync(&mut srv, 2);
    place_candle(&mut srv, &mut c, FLOAT);
    assert_eq!(state_at(&srv, FLOAT).block().name(), "minecraft:candle", "candle placed");

    // `CandleBlock.updateShape` (`CandleBlock`) has no
    // support pop (`canSurvive` is placement-time only) — the
    // vanilla candle floats after its support is gone.
    srv.cmd(&format!("setblock {} {} {} minecraft:air", FLOAT.x, FLOAT.y - 1, FLOAT.z));
    srv.tick_n(2);
    assert_eq!(
        state_at(&srv, FLOAT).block().name(),
        "minecraft:candle",
        "the vanilla candle floats"
    );

    // But `canSurvive` gates placement: a cell above air refuses the
    // candle (`BlockItem.canPlace`, `get_placement_state` → None). The
    // platform's air column runs to y=215, so (…, 216, …) has air below.
    let candle = Block::from_name("minecraft:candle").expect("candle");
    let cell = BlockPos::new(FLOAT.x, 216, FLOAT.z);
    let ctx = PlaceContext {
        pos: cell,
        clicked_pos: cell,
        replacing_clicked: true,
        clicked_face: beichen_world::blocks::dir::UP,
        cursor: (0.5, 1.0, 0.5),
        yaw: 0.0,
        x_rot: 0.0,
        item: Item::from_name("minecraft:candle").expect("item"),
        block: candle,
        secondary_use: false,
    };
    let mut lc = srv.server.level_ctx(LevelId::OVERWORLD);
    assert!(
        beichen_world::blocks::place::get_placement_state(&mut lc, &ctx).is_none(),
        "no center support below refuses placement"
    );
}
