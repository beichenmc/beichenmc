//! `MagmaBlock` (`MagmaBlock`) — the hot floor and the drag-down bubble
//! column it enables.
//! - `stepOn` (`MagmaBlock`) over `applyEffectsFromBlocks`
//!   (`Entity`): a grounded `LivingEntity` on
//!   `getOnPosLegacy()` (feet - 0.2) that is not
//!   `isSteppingCarefully` (`Entity.isShiftKeyDown`) takes
//!   1.0 `hot_floor` damage; creative (`abilities.invulnerable`) and
//!   fire-immune entities (`Entity.isInvulnerableTo` — `hot_floor` is
//!   `#minecraft:is_fire`) are unharmed.
//! - the bubble column: `magma_block` is `#enables_bubble_column_drag_down`,
//!   so `BubbleColumnBlock.updateColumn` (`BubbleColumnBlock`,
//!   `fluid.rs`) rewrites source water above it to `bubble_column[drag=true]`
//!   (the down-draft; `BubbleColumnBlock` itself is S06).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "MagmaBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn set(srv: &mut TestServer, pos: BlockPos, name: &str) {
    let state = Block::from_name(name).expect(name).default_state();
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64) -> i32 {
    // `{}` skips `finalizeSpawn`: a plain magma cube rolls a size
    // (`cubemob/AbstractCubeMob`), which changes its health and box.
    srv.summon_plain(kind, x, y, z)
}

/// `(health, max_health)` of a live mob (honey_block.rs's helper).
fn mob_health(srv: &mut TestServer, eid: i32) -> (f32, f32) {
    let e = srv.server.entity_of_mut(eid).expect("mob");
    match &mut e.data {
        EntData::Mob(m) => (m.living.health, m.living.max_health()),
        _ => panic!("not a mob"),
    }
}

#[test]
fn standing_on_magma_costs_hot_floor_damage_and_sneaking_does_not() {
    let (mut srv, mut c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    set(&mut srv, floor, "minecraft:magma_block");
    assert_eq!(name_at(&srv, floor), "minecraft:magma_block");

    let before = srv.health(N);
    c.sync(&mut srv, 2);
    // The boot `tp` used to leave a pending teleport, parking moves in
    // `update_awaiting_teleport` (`ServerGamePacketListenerImpl.handleMovePlayer`)
    // and dropping the first one under load; `TestServer::tp` now settles the
    // ACK, so the loop below normally succeeds on its first pass. It is kept as
    // a bounded retry because `move_to` is a client claim, not a teleport.
    let target = mc_data::math::Vec3::new(2.5, 201.0, 0.5);
    for _ in 0..20 {
        c.move_to(&mut srv, target.x, target.y, target.z, true);
        c.barrier(&mut srv);
        let p = srv.player(N).pos;
        if (p.x - target.x).abs() < 0.1 && (p.z - target.z).abs() < 0.1 {
            break;
        }
    }
    c.sync(&mut srv, 30);
    let pos = srv.player(N).pos;
    assert!(
        (pos.x - 2.5).abs() < 0.6 && (pos.z - 0.5).abs() < 0.6,
        "the bot stands over the magma (got {pos:?})"
    );
    assert!(srv.player(N).on_ground, "the bot is grounded");
    let after = srv.health(N);
    let damage = before - after;
    assert!(
        (1.0..=4.0).contains(&damage),
        "30 grounded ticks on magma cost 1.0 hot_floor damage per ~10-tick invulnerable window (got {damage})"
    );

    // `isSteppingCarefully` (`MagmaBlock`): sneaking skips the hit.
    srv.player_mut(N).input_shift = true;
    c.sync(&mut srv, 2);
    let sneaking_from = srv.health(N);
    c.sync(&mut srv, 30);
    assert_eq!(srv.health(N), sneaking_from, "a sneaking player is unharmed");
}

#[test]
fn fire_immune_mobs_ignore_the_hot_floor() {
    let (mut srv, mut c) = boot();
    // 5x5 magma platforms under both mobs so no wander path leaves them.
    for x in 3..=7 {
        for z in -2..=2 {
            set(&mut srv, BlockPos::new(x, 200, z), "minecraft:magma_block");
        }
    }
    for x in 9..=13 {
        for z in -2..=2 {
            set(&mut srv, BlockPos::new(x, 200, z), "minecraft:magma_block");
        }
    }
    // A pig (not fire immune) burns; a magma cube (`EntityType
    // .fireImmune()` + `isInvulnerableTo`'s `#is_fire` skip) does not. The
    // first grounded tick already costs the pig its 1.0 (the hurt throttle
    // only spaces the FOLLOW-UPS), so a short window proves it.
    let pig = summon(&mut srv, "pig", 5.5, 201.2, 0.5);
    let cube = summon(&mut srv, "magma_cube", 11.5, 201.2, 0.5);
    // `summon` places the STORE position, which is the box centre
    // (`snapTo`, `Entity`), so a fixed y only gives a small mob its feet
    // on the pad: a magma cube is `scale(size)` tall (1.04 at size 2, 2.08 at
    // size 4 — `AbstractCubeMob.getDefaultDimensions`), and at the same centre
    // its feet start INSIDE the magma block and `Entity.baseTick`'s
    // `in_wall` suffocation (`Entity`) costs it a heart — the
    // 22/30 flake this test had (`left: (3.0, 4.0)`, always the cube, never
    // the 0.9-tall pig). Seat both on the pad by their own height.
    for eid in [pig, cube] {
        let e = srv.server.entity_of_mut(eid).expect("mob");
        let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
        let h = f64::from(mob.dims().1);
        e.pos.y = 201.0 + h / 2.0;
        // The goals would walk/jump them off the 5×5 pad mid-window; the
        // assertion is about a *grounded* entity over magma
        // (`MagmaBlock.stepOn`, `MagmaBlock`), and travel itself
        // (gravity, collision) still runs, so the pad contact is real.
        mob.ai.goals.available.clear();
        mob.ai.targets.available.clear();
    }
    srv.tick_n(2);
    // Clear both goal selectors: the assertion is about a *grounded* living
    // entity over magma (`MagmaBlock.stepOn`, `MagmaBlock` inside
    // `Entity.applyEffectsFromBlocks`), and the mobs keep travelling (gravity,
    // collision, the step probe) while standing still. Without this a pig
    // wanders off the 5×5 pad and a magma cube jumps, so the sampled window
    // covered cells that were not magma and the pig lost nothing at all —
    // the 22/30 flake.
    for eid in [pig, cube] {
        let e = srv.server.entity_of_mut(eid).expect("mob");
        if let EntData::Mob(mob) = &mut e.data {
            mob.ai.goals.available.clear();
            mob.ai.targets.available.clear();
        }
    }
    srv.tick_n(2);
    let pig_before = mob_health(&mut srv, pig).0;
    let cube_before = mob_health(&mut srv, cube).0;
    c.sync(&mut srv, 10);
    let (pig_after, _) = mob_health(&mut srv, pig);
    let (cube_after, cube_max) = mob_health(&mut srv, cube);
    assert!(
        pig_after < pig_before,
        "the pig takes hot_floor damage ({} -> {})",
        pig_before,
        pig_after
    );
    assert_eq!(
        (cube_after, cube_max),
        (cube_before, cube_max),
        "the fire-immune magma cube is unharmed"
    );
}

#[test]
fn water_over_magma_becomes_a_drag_down_bubble_column() {
    let (mut srv, _c) = boot();
    let floor = BlockPos::new(2, 200, 0);
    let col = BlockPos::new(2, 201, 0);
    set(&mut srv, floor, "minecraft:magma_block");
    // Source water over the magma, then `BubbleColumnBlock.updateColumn`
    // (`BubbleColumnBlock` → `fluid.rs::bubble_column_tick`).
    let water: BlockState = mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")])
        .expect("water source");
    srv.server.overworld_mut().world.set_block(col, water);
    let level = srv.server.overworld().id;
    beichen_world::fluid::bubble_column_tick(&mut srv.server.level_ctx(level), col);
    let state = srv.server.overworld().world.block_state(col);
    assert_eq!(state.block().name(), "minecraft:bubble_column", "the cell becomes a column");
    assert_eq!(
        state.property("drag"),
        Some("true"),
        "magma_block enables the drag-down column"
    );
}
