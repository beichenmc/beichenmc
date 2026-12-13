//! Anonymized 20 Hz Java pose excerpts from two independent v4 BCRP recordings
//! (data version 5023). Relative positions in 1/32 blocks, yaw in 1/256 turns.
//! No account, world, chat, timestamps or block data. These are observations,
//! NOT packet captures: the recorder samples poses, not key states. In particular
//! the isolated ground bit at sample 10 is present in both recordings.

use beichen_anticheat::movement::{ClientMove, PlayerContext};
use beichen_anticheat::{AnticheatConfig, AnticheatEngine, Category, CheckKind, ClientVersionProfile, PlayerId};
use mc_data::block::{BlockState, state_from_name_and_props};
use mc_data::math::{BlockPos, Vec3};
use mc_physics::BlockGetter;

struct Platform(BlockState);
impl BlockGetter for Platform {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        if pos.y < 64 { self.0 } else { BlockState::AIR }
    }
}

// (x, y, z, yaw, grounded, sprinting) from the last grounded sample through landing.
type Pose = (i16, i16, i16, u8, bool, bool);
const STANDING: [Pose; 13] = [
    (0, 0, 0, 213, true, false),
    (0, 13, 0, 214, false, false),
    (0, 24, 0, 215, false, false),
    (0, 32, 0, 215, false, false),
    (0, 37, 0, 214, false, false),
    (0, 40, 0, 214, false, false),
    (0, 40, 0, 213, false, false),
    (0, 38, 0, 213, false, false),
    (0, 33, 0, 213, false, false),
    (0, 25, 0, 213, false, false),
    (0, 16, 0, 215, true, false),
    (0, 4, 0, 215, false, false),
    (0, 0, 0, 215, true, false),
];
const SPRINT_TURN: [Pose; 13] = [
    (0, 0, 0, 200, true, false),
    (11, 13, 2, 200, false, true),
    (18, 24, 4, 200, false, true),
    (25, 32, 5, 200, false, true),
    (32, 37, 7, 200, false, true),
    (39, 40, 8, 201, false, true),
    (46, 40, 10, 203, false, false),
    (52, 38, 11, 206, false, false),
    (57, 33, 12, 212, false, false),
    (61, 25, 13, 215, false, false),
    (65, 16, 13, 217, true, false),
    (68, 4, 13, 218, false, false),
    (70, 0, 12, 221, true, false),
];

fn replay(poses: &[Pose]) -> Vec<(u64, CheckKind)> {
    let mut engine = AnticheatEngine::new(AnticheatConfig::default());
    let world = Platform(state_from_name_and_props("minecraft:stone", &[]).unwrap());
    let pid = PlayerId(1);
    let origin = Vec3::new(0.5, 64.0, 0.5);
    engine.add_player(pid, origin, poses[0].4);
    // Replay as a 26.3 client on 26.4, with the unmodified translated Java profile.
    engine.set_player_version(pid, ClientVersionProfile::from_client(777, 778, false));
    let mut failures = Vec::new();
    for (tick, &(x, y, z, yaw, on_ground, sprinting)) in (1_u64..).zip(&poses[1..]) {
        let step = ClientMove {
            pos: Vec3::new(
                origin.x + f64::from(x) / 32.0,
                origin.y + f64::from(y) / 32.0,
                origin.z + f64::from(z) / 32.0,
            ),
            y_rot: f32::from(yaw) * (360.0 / 256.0),
            x_rot: 0.0,
            on_ground,
            sprinting,
            sneaking: false,
            tick,
        };
        for event in engine.on_move(pid, &world, &step, &PlayerContext::default(), tick * 50_000, None) {
            if event.category == Category::Movement {
                failures.push((tick, event.check));
            }
        }
        engine.note_client_tick_end(pid);
    }
    failures
}

#[test]
fn recorded_stationary_jump_and_turning_sprint_jump_are_clean() {
    for clip in [&STANDING, &SPRINT_TURN] {
        assert_eq!(replay(clip), vec![]);
    }
}

#[test]
fn recorded_arcs_do_not_hide_sustained_hover_or_acceleration() {
    let mut hover = STANDING;
    let mut accelerated = SPRINT_TURN;
    for i in 6..hover.len() {
        hover[i].1 = 40;
        hover[i].4 = false;
        accelerated[i].0 += 12 * (i as i16 - 5);
    }
    assert!(replay(&hover).iter().any(|&(_, k)| k == CheckKind::Fly));
    assert!(replay(&accelerated).iter().any(|&(_, k)| k == CheckKind::Speed));
}
