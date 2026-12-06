//! `BigDripleafBlock` (`BigDripleafBlock`) — the tilt state machine and
//! its growth/placement rules.
//!
//! Covers:
//!   - `getStateForPlacement` (`BigDripleafBlock`): FACING
//!     inherits the dripleaf part below (leaf or stem), else
//!     `getHorizontalDirection().getOpposite()`.
//!   - `entityInside` + `tick` + `resetTilt`
//!     : the grounded entity starts UNSTABLE at
//!     `canEntityTilt` feet height, then real scheduled ticks
//!     walk UNSTABLE → PARTIAL → FULL → NONE with the exact
//!     `DELAY_UNTIL_NEXT_TILT_STATE` 10/10/100 delays and the
//!     `playTiltSound` TILT_DOWN/TILT_DOWN/TILT_UP sounds —
//!     both the item path (`entity_base_tick`'s AABB scan) and the player
//!     path (`health.rs` `tick_env`'s feet cell).
//!   - `onProjectileHit`: any projectile slams straight to FULL.
//!   - `performBonemeal`: the leaf becomes a stem (its own
//!     fluid kept) and a new leaf grows above with the above cell's fluid —
//!     gated by `isValidBonemealTarget` =
//!     `canGrowInto(pos.above())`.
//!   - `updateShape`: UP leaf → stem conversion
//!     (`BIG_DRIPLEAF_STEM.withPropertiesOf`) and the DOWN support pop.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::bonemeal;
use beichen_server::gameplay::entities;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::{state_for_placement, PlaceContext};
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::{ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "DripBot";

/// Item-walk leaf cell (x=8 keeps the dropped item out of the bot's
/// pickup radius — the bot sits at 0.5, 201, 0.5).
const WALK: BlockPos = BlockPos::new(8, 201, 0);
/// Projectile-slam leaf cell.
const SLAM: BlockPos = BlockPos::new(10, 201, 0);
/// Bonemeal-growth leaf cell.
const GROW: BlockPos = BlockPos::new(12, 201, 0);
/// Bonemeal-blocked leaf cell (stone above).
const BLOCKED: BlockPos = BlockPos::new(14, 201, 0);
/// UP-conversion leaf cell.
const UPCELL: BlockPos = BlockPos::new(16, 201, 0);
/// Support-break leaf cell.
const POP: BlockPos = BlockPos::new(18, 201, 0);
/// Player-stand leaf cell.
const STAND: BlockPos = BlockPos::new(6, 201, 0);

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

/// `supports_big_dripleaf` dirt support + a big dripleaf leaf at `pos`
/// (raw writes — the support chain is already valid).
fn leaf_on_dirt(srv: &mut TestServer, pos: BlockPos, facing: &str) {
    set_raw(srv, BlockPos::new(pos.x, pos.y - 1, pos.z), named("minecraft:dirt"));
    let leaf = named("minecraft:big_dripleaf").with_property("facing", facing).unwrap();
    set_raw(srv, pos, leaf);
}

fn tilt_at(srv: &TestServer, pos: BlockPos) -> Option<&'static str> {
    let s = state_at(srv, pos);
    if s.block().name() == "minecraft:big_dripleaf" {
        s.property("tilt")
    } else {
        None
    }
}

/// Count the tilt sounds seen by `c` so far (`Level.playSound(null, pos,
/// tiltSound, SoundSource.BLOCKS, 1.0F, pitch)`).
fn tilt_sounds(c: &FakeClient, name: &str) -> usize {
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

fn placement_ctx(pos: BlockPos, yaw: f32) -> PlaceContext {
    PlaceContext {
        pos,
        clicked_pos: pos,
        replacing_clicked: true,
        clicked_face: beichen_world::blocks::dir::UP,
        cursor: (0.5, 1.0, 0.5),
        yaw,
        x_rot: 0.0,
        item: Item::from_name("minecraft:big_dripleaf").expect("item"),
        block: Block::from_name("minecraft:big_dripleaf").expect("block"),
        secondary_use: false,
    }
}

#[test]
fn placement_facing_inherits_dripleaf_below_or_look_opposite() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);

    // Inherit from a stem below (`BigDripleafBlock`:
    // `belowState.is(BIG_DRIPLEAF) || belowState.is(BIG_DRIPLEAF_STEM)` →
    // `belowState.getValue(FACING)`), whatever the player's yaw is.
    set_raw(
        &mut srv,
        BlockPos::new(2, 200, 4),
        named("minecraft:big_dripleaf_stem").with_property("facing", "east").unwrap(),
    );
    // Inherit from a leaf below too.
    set_raw(
        &mut srv,
        BlockPos::new(3, 200, 4),
        named("minecraft:big_dripleaf").with_property("facing", "west").unwrap(),
    );

    let mut lc = srv.server.level_ctx(LevelId::OVERWORLD);
    let st = state_for_placement(&mut lc, &placement_ctx(BlockPos::new(2, 201, 4), 0.0)).expect("place");
    assert_eq!(st.property("facing"), Some("east"), "facing copied from the stem below");
    assert_eq!(st.property("waterlogged"), Some("false"), "dry platform cell");
    let st = state_for_placement(&mut lc, &placement_ctx(BlockPos::new(3, 201, 4), 0.0)).expect("place");
    assert_eq!(st.property("facing"), Some("west"), "facing copied from the leaf below");
    // Plain ground (stone platform): `getHorizontalDirection().getOpposite()`
    // — yaw 0 → south-look → NORTH, 90 → west-look → EAST, 270 → WEST.
    for (yaw, want) in [(0.0, "north"), (90.0, "east"), (270.0, "west")] {
        let st = state_for_placement(&mut lc, &placement_ctx(BlockPos::new(4, 201, 4), yaw)).expect("place");
        assert_eq!(st.property("facing"), Some(want), "look-opposite at yaw {yaw}");
    }
}

#[test]
fn a_big_dripleaf_does_not_tilt_until_the_player_unvanishes() {
    let (mut srv, _c) = boot();
    leaf_on_dirt(&mut srv, WALK, "east");
    let eid = srv.eid(N);
    let uuid = srv.player(N).identity.uuid;
    srv.tp(N, WALK.x as f64 + 0.5, WALK.y as f64 + 0.9375, WALK.z as f64 + 0.5);

    for (hidden, tilt) in [(true, "none"), (false, "unstable")] {
        srv.server.set_hidden_by_default(uuid, hidden);
        srv.player_mut(N).on_ground = true;
        beichen_server::gameplay::health::tick_player(&mut srv.server, eid);
        assert_eq!(tilt_at(&srv, WALK), Some(tilt));
    }
}

#[test]
fn entity_walk_runs_the_tilt_machine_on_real_tick_delays() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    leaf_on_dirt(&mut srv, WALK, "east");

    // An item dropped just over the leaf lands on its 15/16 top
    // (`SHAPE_LEAF`) and starts the machine at UNSTABLE
    // (`entityInside` + `canEntityTilt`).
    let stack = ItemStack {
        item: Item::from_name("minecraft:stone").expect("stone"),
        count: 1,
        patch: Default::default(),
    };
    entities::spawn_item_entity_exact(
        &mut srv.server,
        LevelId::OVERWORLD,
        Vec3::new(WALK.x as f64 + 0.5, 201.96, 0.5),
        Vec3::default(),
        stack,
    )
    .expect("spawn item");
    srv.tick_until("tilt unstable", 20, |s| {
        s.overworld().world.block_state(WALK).property("tilt") == Some("unstable")
    });

    // `DELAY_UNTIL_NEXT_TILT_STATE` on the real scheduled-tick
    // queue: UNSTABLE → PARTIAL after exactly 10 game ticks.
    srv.tick_n(9);
    assert_eq!(tilt_at(&srv, WALK), Some("unstable"), "still UNSTABLE after 9 ticks");
    srv.tick();
    assert_eq!(tilt_at(&srv, WALK), Some("partial"), "PARTIAL after 10 ticks");
    // PARTIAL → FULL after exactly 10 more.
    srv.tick_n(9);
    assert_eq!(tilt_at(&srv, WALK), Some("partial"), "still PARTIAL after 9 ticks");
    srv.tick();
    assert_eq!(tilt_at(&srv, WALK), Some("full"), "FULL after 10 more ticks");
    // FULL → reset (`resetTilt`) after exactly 100 more.
    srv.tick_n(99);
    assert_eq!(tilt_at(&srv, WALK), Some("full"), "still FULL after 99 ticks");
    srv.tick();
    assert_eq!(tilt_at(&srv, WALK), Some("none"), "NONE after 100 more ticks");

    // `playTiltSound`: TILT_DOWN on PARTIAL and FULL, TILT_UP on
    // the reset (the UNSTABLE step plays no sound —).
    c.sync(&mut srv, 2);
    assert_eq!(tilt_sounds(&c, "minecraft:block.big_dripleaf.tilt_down"), 2, "two TILT_DOWN");
    assert_eq!(tilt_sounds(&c, "minecraft:block.big_dripleaf.tilt_up"), 1, "one TILT_UP");

    // The player feet-cell path (`health.rs` `tick_env`): standing on the
    // leaf top keeps the feet cell inside the leaf cell (`SHAPE_LEAF`'s
    // 15/16 top), so the same `canEntityTilt` check starts the machine.
    leaf_on_dirt(&mut srv, STAND, "east");
    srv.tp(N, STAND.x as f64 + 0.5, 201.9375, 0.5);
    c.move_to(&mut srv, STAND.x as f64 + 0.5, 201.9375, 0.5, true);
    assert_eq!(tilt_at(&srv, STAND), Some("unstable"), "player on the leaf starts the machine");
}

#[test]
fn projectile_slams_the_leaf_to_full() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    leaf_on_dirt(&mut srv, SLAM, "east");

    // A snowball clipping the leaf's collision box (y 11..15/16,
    // `SHAPE_LEAF`) — `onProjectileHit` slams straight to FULL
    // with TILT_DOWN, no intermediate states. The store keeps the box
    // centre while the hit clip runs from the feet (`position()`), so the
    // centre sits half the snowball's 0.25 height above the 201.8 feet line.
    throw_snowball(
        &mut srv,
        Vec3::new(SLAM.x as f64 + 0.5, 201.925, -1.6),
        Vec3::new(SLAM.x as f64 + 0.5, 201.975, 0.5),
    );
    srv.tick_until("tilt full", 10, |s| {
        s.overworld().world.block_state(SLAM).property("tilt") == Some("full")
    });

    c.sync(&mut srv, 2);
    assert_eq!(tilt_sounds(&c, "minecraft:block.big_dripleaf.tilt_down"), 1, "one TILT_DOWN slam");
    assert_eq!(tilt_sounds(&c, "minecraft:block.big_dripleaf.tilt_up"), 0, "no TILT_UP yet");
}

#[test]
fn bonemeal_grows_a_stem_and_a_leaf_above() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    leaf_on_dirt(&mut srv, GROW, "east");

    // `performBonemeal`: the leaf becomes a stem keeping its own
    // fluid (`state.getFluidState()` → waterlogged false here) and a new
    // leaf grows at `pos.above()` with that cell's fluid.
    assert!(bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, GROW), "leaf is a target");
    let stem = state_at(&srv, GROW);
    assert_eq!(stem.block().name(), "minecraft:big_dripleaf_stem", "leaf became a stem");
    assert_eq!(stem.property("facing"), Some("east"), "stem keeps the facing");
    assert_eq!(stem.property("waterlogged"), Some("false"), "stem keeps the leaf's fluid");
    let leaf = state_at(&srv, BlockPos::new(GROW.x, GROW.y + 1, GROW.z));
    assert_eq!(leaf.block().name(), "minecraft:big_dripleaf", "leaf grew above");
    assert_eq!(leaf.property("facing"), Some("east"), "new leaf keeps the facing");
    assert_eq!(leaf.property("waterlogged"), Some("false"), "dry cell above");

    // `isValidBonemealTarget` = `canGrowInto(pos.above())` — a
    // blocked cell above is no target and the meal is not consumed.
    leaf_on_dirt(&mut srv, BLOCKED, "east");
    set_raw(&mut srv, BlockPos::new(BLOCKED.x, BLOCKED.y + 1, BLOCKED.z), named("minecraft:stone"));
    assert!(!bonemeal::grow_crop(&mut srv.server, LevelId::OVERWORLD, BLOCKED), "blocked above");
    assert_eq!(state_at(&srv, BLOCKED).block().name(), "minecraft:big_dripleaf", "leaf unchanged");
}

#[test]
fn upper_leaf_converts_the_lower_leaf_to_a_stem() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    leaf_on_dirt(&mut srv, UPCELL, "east");

    // `updateShape`: UP + neighbour `BIG_DRIPLEAF` →
    // `BIG_DRIPLEAF_STEM.withPropertiesOf(state)` (facing copied, tilt
    // dropped).
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:big_dripleaf",
        UPCELL.x,
        UPCELL.y + 1,
        UPCELL.z
    ));
    assert!(!out.contains("Failed"), "setblock above: {out}");
    srv.tick_n(2);

    let lower = state_at(&srv, UPCELL);
    assert_eq!(lower.block().name(), "minecraft:big_dripleaf_stem", "lower cell became a stem");
    assert_eq!(lower.property("facing"), Some("east"), "stem keeps the leaf's facing");
    assert_eq!(
        state_at(&srv, BlockPos::new(UPCELL.x, UPCELL.y + 1, UPCELL.z)).block().name(),
        "minecraft:big_dripleaf",
        "upper leaf stands on the new stem"
    );
}

#[test]
fn support_break_pops_the_leaf() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    leaf_on_dirt(&mut srv, POP, "east");

    // `updateShape`: DOWN + `!canSurvive` (the cell
    // below must be a leaf, a stem or `#supports_big_dripleaf`) → AIR.
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:air", POP.x, POP.y - 1, POP.z));
    assert!(!out.contains("Failed"), "dig support: {out}");
    srv.tick_n(2);
    assert_eq!(state_at(&srv, POP).block().name(), "minecraft:air", "unsupported leaf pops");
}
