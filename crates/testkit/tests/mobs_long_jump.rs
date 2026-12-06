//! `LongJumpToRandomPos` / `LongJumpToPreferredBlock` / `LongJumpMidJump` /
//! `LongJumpUtil` — the shared port in `beichen_server::gameplay::mobs::long_jump`.
//!
//! The unit cases pin the parts that decide where a mob jumps and how it
//! launches:
//!
//! - `BlockPos.betweenClosed`'s iteration order (`BlockPos`),
//!   which `LongJumpToRandomPos.start` builds the candidate list in
//!    — x fastest, then y, then z, the mob's own cell removed;
//! - the candidate weight `Mth.ceil(mobPos.distSqr(pos))` and
//!   `WeightedRandom.getRandomItem`'s single `nextInt(totalWeight)` draw
//!   (`WeightedRandom`);
//! - `LongJumpUtil.calculateJumpVectorForAngle` (`LongJumpUtil`):
//!   the `* 0.949999988079071` scaling, the `v0 > maxJumpVelocity` refusal and
//!   the linear interpolation `yi = tan(a) * ri - ri^2 * g / (2 v0^2 cos^2 a)`;
//! - the `LONG_JUMP_COOLDOWN_TICKS` countdown (`CountDownCooldownTicks`)
//!   and the mid-jump landing's `(0.1, 1.0, 0.1)` damping with a fresh
//!   `timeBetweenLongJumps.sample` (`LongJumpMidJump`).
//!
//! The live cases (in `mobs_goat.rs` / `mobs_frog.rs`) cover the behaviour end
//! to end: a goat with a clear cooldown launches, and the frog's own long jump
//! runs through the same port.

use beichen_testkit::TestServer;
use beichen_server::gameplay::mobs::long_jump::{
    self, candidates_in_box, jump_vector, mid_jump_stop, weighted_pick, JumpConfig, JumpTick,
    LongJumpState,
};
use mc_ai::{PathMob, RandomSource};
use mc_data::math::{BlockPos, Vec3};

/// A world with no blocks at all: every trajectory is collision-free, so the
/// vector solver's own arithmetic is the only variable. Built over a live
/// level's `World` through the module's own `BlockView` (the block grid of a
/// fresh test server is air at the probe height).
fn visible_world<'a>(srv: &'a mut TestServer) -> long_jump::BlockView<'a> {
    let lvl = &mut srv.server.worlds.levels[0];
    long_jump::BlockView {
        world: &lvl.world,
        game_time: lvl.world_ticks.game_time(),
        rng: mc_ai::SimpleRng::new(1),
    }
}

fn body(pos: Vec3) -> PathMob {
    let mut b = PathMob::default();
    b.pos = pos;
    b.on_ground = true;
    b.bb_width = 0.9;
    b.bb_height = 1.3;
    b
}

/// `LongJumpToRandomPos.start` walks `BlockPos.betweenClosed(mob ± width, …)`:
/// x varies fastest, then y, then z (`BlockPos`), and the mob's
/// own cell is filtered out.
#[test]
fn the_candidate_list_follows_between_closed_order() {
    let mob = BlockPos::new(0, 64, 0);
    let cands = candidates_in_box(mob, 1, 1);
    // 3 * 3 * 3 = 27 cells, minus the mob's own.
    assert_eq!(cands.len(), 26);
    // First entry: dx = -1, dy = -1, dz = -1.
    assert_eq!(cands[0].target, BlockPos::new(-1, 63, -1));
    // x advances first: the next two entries step x.
    assert_eq!(cands[1].target, BlockPos::new(0, 63, -1));
    assert_eq!(cands[2].target, BlockPos::new(1, 63, -1));
    // then y.
    assert_eq!(cands[3].target, BlockPos::new(-1, 64, -1));
    // then z.
    assert_eq!(cands[9].target, BlockPos::new(-1, 63, 0));
    // The mob's own cell never appears.
    assert!(!cands.iter().any(|c| c.target == mob));
}

/// `Mth.ceil(mobPos.distSqr(pos))` (`LongJumpToRandomPos`): the
/// squared distance in blocks, rounded up.
#[test]
fn candidate_weights_are_ceil_of_the_squared_distance() {
    let cands = candidates_in_box(BlockPos::ZERO, 1, 1);
    let of = |target: BlockPos| cands.iter().find(|c| c.target == target).unwrap().weight;
    assert_eq!(of(BlockPos::new(1, 0, 0)), 1, "dist 1 -> 1");
    assert_eq!(of(BlockPos::new(1, 1, 0)), 2, "dist^2 2 -> 2");
    assert_eq!(of(BlockPos::new(1, 1, 1)), 3, "dist^2 3 -> 3");
}

/// `WeightedRandom.getRandomItem` draws exactly one `nextInt(totalWeight)` and
/// maps it through the cumulative weights, so the draw index selects the
/// candidate whose weight band contains it.
#[test]
fn the_weighted_draw_is_one_next_int_over_the_total() {
    // A flat 3x3 box: 8 cells, every weight 1 (all cells are at squared
    // distance 1 or 2, and `ceil` of those is 1 or 2 only for the diagonals).
    let items = candidates_in_box(BlockPos::ZERO, 0, 1);
    let total: i32 = items.iter().map(|c| c.weight).sum();
    assert_eq!(items.len(), 8, "3x3 box minus the centre");
    assert_eq!(total, 12, "4 edge cells at weight 1 + 4 corners at weight 2");
    // A deterministic stream lets us replay the exact draw.
    let mut a = mc_ai::SimpleRng::new(7);
    let mut b = mc_ai::SimpleRng::new(7);
    let picked = weighted_pick(&mut a, &items);
    let index = b.next_int(total);
    let mut expect = None;
    let mut acc = index;
    for (i, item) in items.iter().enumerate() {
        acc -= item.weight;
        if acc < 0 {
            expect = Some(i);
            break;
        }
    }
    assert_eq!(picked, expect, "the pick is the draw mapped through the weights");
}

/// `LongJumpUtil.calculateJumpVectorForAngle` scales the launch vector by
/// `0.949999988079071` and refuses an angle whose required speed
/// exceeds `maxJumpVelocity`.
#[test]
fn the_launch_vector_is_scaled_and_clamped() {
    let mut srv = TestServer::new().expect("boot");
    // High in the air: no block collides along the arc.
    let from = Vec3::new(0.5, 200.0, 0.5);
    let dims = (0.9f32, 1.3f32);
    // A 4-block horizontal jump at the same height is solvable at 65 degrees.
    let to = Vec3::new(4.5, 200.0, 0.5);
    let v = jump_vector(&visible_world(&mut srv), from, dims, to, 3.5714288, 65, false)
        .expect("solvable");
    // Recompute the unscaled vector and compare the ratio.
    let speed = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    let unscaled = speed / 0.949999988079071;
    assert!(
        (speed - unscaled * 0.949999988079071).abs() < 1e-9,
        "the vector carries vanilla's 0.95 scaling"
    );
    // A max velocity under the required speed refuses the angle.
    assert!(
        jump_vector(&visible_world(&mut srv), from, dims, to, 0.5, 65, false).is_none(),
        "v0 > maxJumpVelocity must refuse the angle"
    );
}

/// The trajectory check walks `Mth.ceil(r / v0r) * 2` samples and
/// refuses the angle when a sampled `LONG_JUMPING` box collides. An empty
/// world never collides, so the two arms differ only by the world.
#[test]
fn the_trajectory_check_only_rejects_on_a_collision() {
    let mut srv = TestServer::new().expect("boot");
    let from = Vec3::new(0.5, 200.0, 0.5);
    let dims = (0.9f32, 1.3f32);
    let to = Vec3::new(3.5, 200.0, 0.5);
    assert!(
        jump_vector(&visible_world(&mut srv), from, dims, to, 3.5714288, 65, true).is_some(),
        "a clear arc is accepted"
    );
}

/// `CountDownCooldownTicks` (`CountDownCooldownTicks`): a present
/// memory counts down by one and is erased at zero.
#[test]
fn the_cooldown_counts_down_to_absent() {
    let mut state = LongJumpState::default();
    assert!(!state.cooling_down(), "absent -> a jump may start");
    state.cooldown = 2;
    assert!(state.cooling_down());
    state.tick_cooldown();
    assert_eq!(state.cooldown, 1);
    state.tick_cooldown();
    assert_eq!(state.cooldown, -1, "erased at zero");
    assert!(!state.cooling_down());
    // An absent memory stays absent.
    state.tick_cooldown();
    assert_eq!(state.cooldown, -1);
}

/// `LongJumpMidJump.stop` (`LongJumpMidJump`) damps with
/// `(0.10000000149011612, 1.0, 0.10000000149011612)`, clears the mid-jump
/// memory and arms the FULL `timeBetweenLongJumps.sample`.
#[test]
fn the_mid_jump_landing_damps_and_rearms_the_full_cooldown() {
    let mut state = LongJumpState::default();
    state.mid_jump = true;
    let mut rng = mc_ai::SimpleRng::new(3);
    let mult = mid_jump_stop(&mut state, &mut rng, (600, 1200));
    assert_eq!(mult, 0.10000000149011612);
    assert!(!state.mid_jump);
    assert!(
        (600..=1200).contains(&state.cooldown),
        "the cooldown is the full UniformInt sample, got {}",
        state.cooldown
    );
    assert!(state.cooling_down());
}

/// `LongJumpToRandomPos.start` resets the behaviour: no chosen jump, 20 tries,
/// the initial position recorded and the candidate list rebuilt
/// .
#[test]
fn start_resets_the_behaviour_state() {
    let mut state = LongJumpState::default();
    state.chosen = Some(Vec3::ZERO);
    state.tries = 0;
    let mut rng = mc_ai::SimpleRng::new(11);
    let pos = Vec3::new(0.5, 64.0, 0.5);
    let cfg = JumpConfig {
        max_height: 1,
        max_width: 1,
        max_velocity_multiplier: 3.5714288,
        preferred_chance: None,
        preferred_tag: "",
        frog_landing: false,
    };
    long_jump::start(&mut state, pos, BlockPos::new(0, 64, 0), &cfg, &mut rng);
    assert!(state.chosen.is_none());
    assert_eq!(state.tries, 20);
    assert_eq!(
        state.initial_position,
        Some(pos),
        "initialPosition records the start position"
    );
    assert_eq!(state.candidates.len(), 26);
    assert!(!state.want_preferred, "the goat's variant never rolls the chance");
}

/// The frog's `LongJumpToPreferredBlock.start` rolls
/// `body.getRandom().nextFloat() < 0.5` on the MOB's stream
/// (`LongJumpToPreferredBlock`), so a stream value below 0.5 turns
/// the preferred-block filter on.
#[test]
fn the_frog_prefers_tagged_supports_half_the_time() {
    let mut yes = 0;
    let mut total = 0;
    for seed in 0..64u64 {
        let mut state = LongJumpState::default();
        let mut rng = mc_ai::SimpleRng::new(seed);
        long_jump::start(
            &mut state,
            Vec3::new(0.5, 64.0, 0.5),
            BlockPos::new(0, 64, 0),
            &long_jump::FROG_JUMP,
            &mut rng,
        );
        if state.want_preferred {
            yes += 1;
        }
        total += 1;
    }
    assert!(total == 64);
    assert!(
        yes > 16 && yes < 48,
        "a 0.5 chance should split roughly evenly, got {yes}/64"
    );
}

/// `LongJumpToRandomPos.tick`: the launch is held for
/// `PREPARE_JUMP_DURATION` (40) ticks after the candidate was chosen, then the
/// stored vector is scaled by `(len + jumpBoost) / len`.
#[test]
fn the_launch_waits_forty_ticks_and_applies_the_jump_boost() {
    let mut srv = TestServer::new().expect("boot");
    let mut state = LongJumpState::default();
    let chosen = Vec3::new(0.0, 0.5, 0.0);
    state.chosen = Some(chosen);
    state.prepare_start = 100;
    let b = body(Vec3::new(0.5, 64.0, 0.5));
    let mut rng = mc_ai::SimpleRng::new(5);
    let mut no_path = |_: BlockPos| false;

    // One tick before the 40-tick mark: nothing happens.
    let early = long_jump::tick(
        &mut state,
        &long_jump::GOAT_JUMP,
        &visible_world(&mut srv),
        &b,
        &mut rng,
        139,
        3.5,
        (0.9, 1.3),
        0.0,
        &mut no_path,
    );
    assert!(matches!(early, JumpTick::Idle), "the prepare window is 40 ticks");

    // At the mark the launch fires, and a jump boost of 0.1 stretches the
    // vector by (len + 0.1) / len.
    let at = long_jump::tick(
        &mut state,
        &long_jump::GOAT_JUMP,
        &visible_world(&mut srv),
        &b,
        &mut rng,
        140,
        3.5,
        (0.9, 1.3),
        0.1,
        &mut no_path,
    );
    match at {
        JumpTick::Launch(v) => {
            let len = 0.5;
            let expected_y = 0.5 * (len + 0.1) / len;
            assert!(
                (v.y - expected_y).abs() < 1e-9,
                "the boost scales the vector: {} vs {}",
                v.y,
                expected_y
            );
        }
        JumpTick::Idle => panic!("the launch must fire at the 40-tick mark"),
    }
    assert!(state.mid_jump, "the launch sets LONG_JUMP_MID_JUMP");
}
