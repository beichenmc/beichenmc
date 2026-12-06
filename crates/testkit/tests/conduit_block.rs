//! `ConduitBlock` / `ConduitBlockEntity` (`minecraft:conduit`) — the S09 block-entity
//! port.
//!
//! Covers, against the vanilla anchors in `beichen_world::conduit` and
//! `beichen_server::gameplay::conduit`:
//!   - `ConduitBlock` has no `canSurvive` (`ConduitBlock`): a conduit
//!     floating in air survives neighbour updates (it was wrongly classed as
//!     `BelowSturdy`).
//!   - `updateShape` (`ConduitBlockEntity`): the 3x3x3 water core
//!     plus the face-centre frame; the full frame is 42 blocks (the hunt size,
//!     `MIN_KILL_SIZE`), 16 activate (`MIN_ACTIVE_SIZE`), and losing core water
//!     deactivates on the next 40-tick scan.
//!   - `applyEffects`: a non-spectator player in water within
//!     `activeSize/7*16` blocks gets `conduit_power` for 260 ticks, amplifier 0.
//!   - `updateAndAttackTarget`: a hostile mob standing in water in
//!     range of a full frame takes 4 magic damage on the scan that selects it.

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::conduit::frame_count;
use mc_data::math::BlockPos;

const N: &str = "ConduitBot";

/// Conduit centre for the frame and effect tests (5x5x5 water box around it).
const C: BlockPos = BlockPos::new(20, 205, 20);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn block_name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn conduit_active(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.conduit(pos).is_some_and(|c| c.is_active)
}

fn frame_size(srv: &mut TestServer, pos: BlockPos) -> usize {
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    frame_count(&ctx, pos)
}

/// The cross-shaped frame cells of `ConduitBlockEntity.updateShape`
///  around `c`: the 5x5x5 shell restricted to the face-centre
/// cross. Exactly 42 cells.
fn frame_cells(c: BlockPos) -> Vec<BlockPos> {
    let mut out = Vec::new();
    for ox in -2..=2i32 {
        for oy in -2..=2i32 {
            for oz in -2..=2i32 {
                let (ax, ay, az) = (ox.abs(), oy.abs(), oz.abs());
                let shell = ax > 1 || ay > 1 || az > 1;
                let cross = (ox == 0 && (ay == 2 || az == 2))
                    || (oy == 0 && (ax == 2 || az == 2))
                    || (oz == 0 && (ax == 2 || ay == 2));
                if shell && cross {
                    out.push(BlockPos::new(c.x + ox, c.y + oy, c.z + oz));
                }
            }
        }
    }
    out
}

/// Stone floor under a 5x5x5 water box around `c`, with the conduit centre
/// waterlogged. The shell cells outside the frame stay water, so the core
/// water never spills.
fn build_ocean(srv: &mut TestServer, c: BlockPos) {
    let (x0, x1) = (c.x - 2, c.x + 2);
    let (z0, z1) = (c.z - 2, c.z + 2);
    let floor = c.y - 3;
    let ok = |out: String| assert!(!out.contains("Failed"), "{out}");
    ok(srv.cmd(&format!("fill {x0} {floor} {z0} {x1} {floor} {z1} minecraft:stone")));
    ok(srv.cmd(&format!("fill {x0} {} {z0} {x1} {} {z1} minecraft:water", c.y - 2, c.y + 2)));
    ok(srv.cmd(&format!("setblock {} {} {} minecraft:conduit[waterlogged=true]", c.x, c.y, c.z)));
}

fn place_frame(srv: &mut TestServer, cells: &[BlockPos]) {
    for p in cells {
        let out = srv.cmd(&format!("setblock {} {} {} minecraft:prismarine", p.x, p.y, p.z));
        assert!(!out.contains("Failed"), "frame {p:?}: {out}");
    }
}

/// Tick until the conduit's 40-tick scan has reported `want`.
fn wait_active(srv: &mut TestServer, c: BlockPos, want: bool) {
    for _ in 0..200 {
        if conduit_active(srv, c) == want {
            return;
        }
        srv.tick();
    }
    assert_eq!(conduit_active(srv, c), want, "conduit never reported active={want}");
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("not a mob"),
    }
}

fn conduit_power_id() -> u16 {
    mc_data::registry::protocol_id("minecraft:mob_effect", "minecraft:conduit_power").expect("conduit_power effect") as u16
}

#[test]
fn floating_conduit_survives_neighbour_updates() {
    // `ConduitBlock` overrides neither `canSurvive` nor `updateShape` beyond the
    // waterlog schedule (`ConduitBlock`), so no support is needed.
    let (mut srv, _c) = boot();
    let p = BlockPos::new(40, 210, 40);
    // `BlockPosArgument.getLoadedBlockPos` refuses an unresident chunk (`BlockPosArgument`),
    // and the chunk's residency depends on the world spawn's tracking view: load it first instead of
    // assuming the spawn-centred view already covers (40, 210, 40).
    srv.ensure_chunks(p, 0);
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:conduit[waterlogged=false]", p.x, p.y, p.z));
    assert!(!out.contains("not loaded"), "{out}");
    srv.tick_n(2);
    // A neighbour change fires `updateShape` on the conduit.
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", p.x + 1, p.y, p.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:air", p.x + 1, p.y, p.z));
    srv.tick_n(3);
    assert_eq!(block_name_at(&srv, p), "minecraft:conduit", "air below does not pop the conduit");
}

#[test]
fn frame_counts_and_activation_thresholds() {
    let (mut srv, _c) = boot();
    build_ocean(&mut srv, C);
    let cells = frame_cells(C);
    assert_eq!(cells.len(), 42, "the cross frame has 42 cells");

    // The x == centre plane is the 16-cell face of the cross: exactly MIN_ACTIVE_SIZE.
    let face: Vec<BlockPos> = cells.iter().copied().filter(|p| p.x == C.x).collect();
    assert_eq!(face.len(), 16, "the x == centre plane holds 16 frame cells");
    place_frame(&mut srv, &face);
    assert_eq!(frame_size(&mut srv, C), 16, "16 frame cells counted");
    wait_active(&mut srv, C, true);

    // The rest of the cross brings the count to 42 (the hunt size) and stays active.
    let rest: Vec<BlockPos> = cells.iter().copied().filter(|p| p.x != C.x).collect();
    place_frame(&mut srv, &rest);
    assert_eq!(frame_size(&mut srv, C), 42, "the full cross is 42");
    srv.tick_n(40);
    assert!(conduit_active(&srv, C), "still active at 42");

    // Replacing one core water block with stone empties the core (stone, not
    // air: adjacent water would flow back in): inactive on the next scan
    // (`updateShape` returns 0 before the frame loop).
    srv.cmd(&format!("setblock {} {} {} minecraft:stone", C.x + 1, C.y, C.z));
    wait_active(&mut srv, C, false);
}

#[test]
fn player_in_water_in_range_gets_conduit_power() {
    let (mut srv, _c) = boot();
    build_ocean(&mut srv, C);
    place_frame(&mut srv, &frame_cells(C));
    // A water pit around the player's feet, beside the ocean box.
    srv.cmd("fill 22 201 18 26 202 22 minecraft:water");
    srv.tp(N, 24.5, 201.0, 20.5);
    srv.tick_n(2);

    wait_active(&mut srv, C, true);
    srv.tick_n(2);
    let inst = srv
        .player(N)
        .effects
        .get(&conduit_power_id())
        .expect("conduit_power applied to a player standing in water in range");
    assert_eq!(inst.amplifier, 0, "amplifier 0");
    // 260 ticks at the scan, minus the few ticks the test ran since.
    assert!((250..=260).contains(&inst.duration), "260-tick duration, got {}", inst.duration);
}

#[test]
fn player_out_of_water_gets_nothing() {
    let (mut srv, _c) = boot();
    build_ocean(&mut srv, C);
    place_frame(&mut srv, &frame_cells(C));
    // The player stands on dry platform: no water at the feet or head.
    srv.tp(N, 24.5, 201.0, 20.5);
    srv.tick_n(2);
    wait_active(&mut srv, C, true);
    srv.tick_n(2);
    assert!(!srv.player(N).effects.contains_key(&conduit_power_id()), "dry player is not affected");
}

#[test]
fn hostile_mob_in_water_takes_four_magic_damage() {
    let (mut srv, _c) = boot();
    // Keep the test player well outside the zombie's aggro range.
    srv.tp(N, -40.5, 201.0, -40.5);
    build_ocean(&mut srv, C);
    // A water pit on a stone floor holding a stationary zombie within 8 blocks of
    // the conduit, west of the ocean box (x <= 16 keeps it off the frame cells).
    srv.cmd("fill 11 200 17 16 200 23 minecraft:stone");
    srv.cmd("fill 11 201 17 16 203 23 minecraft:water");
    place_frame(&mut srv, &frame_cells(C));
    let out = srv.cmd("summon zombie 14.5 202.0 20.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "summon zombie: {out}");
    let zombie = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .last()
        .expect("zombie spawned");
    let before = mob_health(&srv, zombie);

    // The first scan that finds the full frame also selects the zombie
    // (`selectNewTarget`) and hits it for 4.
    wait_active(&mut srv, C, true);
    srv.tick_n(2);
    let after = mob_health(&srv, zombie);
    assert!(
        (before - after - 4.0).abs() < 1e-3,
        "one 4-point magic hit: {before} -> {after}"
    );
}
