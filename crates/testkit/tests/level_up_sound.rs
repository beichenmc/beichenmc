//! `Player.giveExperienceLevels` level-up sound (`Player`) through `health::give_experience_points`: a level
//! that is a multiple of 5 plays `entity.player.levelup` once, and `lastLevelUpTime` holds the next one back for 100 ticks.

use beichen_server::gameplay::health::give_experience_points;
use mc_rules::experience::xp_needed;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "LevelUpAlex";
const LEVELUP: &str = "minecraft:entity.player.levelup";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Gain exactly one level at a time until the player is at `target`, so each call crosses one boundary.
fn level_up_to(srv: &mut TestServer, target: i32) {
    while srv.player(N).xp_level < target {
        let need = xp_needed(srv.player(N).xp_level);
        give_experience_points(srv.player_mut(N), need);
    }
}

/// The level-up sounds the client received since its journal was last cleared.
fn levelup_sounds(c: &mut FakeClient, srv: &mut TestServer) -> Vec<wp::Sound> {
    // The sound leaves on the `give_xp` call and crosses the socket on its own clock: the barrier waits for it.
    c.sync_settled(srv, 2);
    c.all::<wp::Sound>().into_iter().filter(|s| s.sound == SoundEvent::named(LEVELUP)).collect()
}

#[test]
fn reaching_level_five_plays_one_levelup_sound() {
    let (mut srv, mut c) = boot();
    // `lastLevelUpTime` starts at 0, so the first sound needs `tickCount > 100`.
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 5);
    let sounds = levelup_sounds(&mut c, &mut srv);
    assert_eq!(sounds.len(), 1, "level 5 plays one levelup sound, got {}", sounds.len());
    // `vol = level / 30`, played at `vol * 0.75` (Player).
    assert!((sounds[0].volume - 5.0 / 30.0 * 0.75).abs() < 1e-4, "volume {}", sounds[0].volume);
}

#[test]
fn reaching_level_six_plays_no_levelup_sound() {
    let (mut srv, mut c) = boot();
    srv.tick_n(120);
    level_up_to(&mut srv, 5);
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 6);
    let sounds = levelup_sounds(&mut c, &mut srv);
    assert!(sounds.is_empty(), "level 6 is not a multiple of 5 (Player), got {}", sounds.len());
}

#[test]
fn levelup_sound_is_throttled_to_once_per_hundred_ticks() {
    let (mut srv, mut c) = boot();
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 5);
    level_up_to(&mut srv, 10);
    let within = levelup_sounds(&mut c, &mut srv);
    assert_eq!(within.len(), 1, "level 10 is inside the 100-tick window of level 5, got {}", within.len());

    srv.tick_n(100);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 15);
    let after = levelup_sounds(&mut c, &mut srv);
    assert_eq!(after.len(), 1, "level 15 is past the window, got {}", after.len());
}

/// `ExperienceCommand` `LEVELS` → `ServerPlayer.giveExperienceLevels(amount)` (ExperienceCommand): the gate
/// checks the resulting level, so `/xp add N levels` landing on a multiple of 5 plays the sound like an orb gain.
#[test]
fn xp_add_levels_landing_on_five_plays_the_levelup_sound() {
    let (mut srv, mut c) = boot();
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    let out = srv.cmd(&format!("xp add {N} 5 levels"));
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(srv.player(N).xp_level, 5);
    let sounds = levelup_sounds(&mut c, &mut srv);
    assert_eq!(sounds.len(), 1, "a /xp add to level 5 plays one levelup sound, got {}", sounds.len());
    assert!((sounds[0].volume - 5.0 / 30.0 * 0.75).abs() < 1e-4, "volume {}", sounds[0].volume);
}

#[test]
fn xp_add_levels_landing_off_a_multiple_of_five_plays_no_sound() {
    let (mut srv, mut c) = boot();
    srv.tick_n(120);
    level_up_to(&mut srv, 5);
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    let out = srv.cmd(&format!("xp add {N} 1 levels"));
    assert!(!out.contains("Unknown"), "{out}");
    assert_eq!(srv.player(N).xp_level, 6);
    let sounds = levelup_sounds(&mut c, &mut srv);
    assert!(sounds.is_empty(), "level 6 is not a multiple of 5, got {}", sounds.len());
}

/// `Player.giveExperiencePoints` (Player): a gain that crosses levels keeps the rescaled remainder.
/// From level 0 (need 7), 21 points = 3.0 needs: level 1 carries (3-1)*7 = 14 points, rescaled by level 1's need 9
/// to 14/9; level 2 carries (14/9-1)*9 = 5 points, rescaled by level 2's need 11 to 5/11. The result is level 2 with
/// progress 5/11, not the flat `progress -= 1` walk that lands on level 3.
#[test]
fn a_gain_across_several_levels_keeps_the_vanilla_remainder() {
    let (mut srv, _c) = boot();
    assert_eq!(srv.player(N).xp_level, 0);
    give_experience_points(srv.player_mut(N), xp_needed(0) + xp_needed(1) + 5);
    let p = srv.player(N);
    assert_eq!(p.xp_level, 2, "21 points from level 0 end on level 2");
    assert!((p.xp_progress - 5.0 / 11.0).abs() < 1e-4, "progress {}", p.xp_progress);
}

/// `Player.giveExperienceLevels` (Player): every multiple of five plays the sound. Levels 10 and 15 each
/// play exactly one, at `level / 30 * 0.75`; each comes more than the 100-tick hold-back after the previous one.
#[test]
fn reaching_levels_ten_and_fifteen_each_play_one_levelup_sound() {
    let (mut srv, mut c) = boot();
    srv.tick_n(120);
    level_up_to(&mut srv, 9);
    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 10);
    let at_ten = levelup_sounds(&mut c, &mut srv);
    assert_eq!(at_ten.len(), 1, "level 10 plays one levelup sound, got {}", at_ten.len());
    assert!((at_ten[0].volume - 10.0 / 30.0 * 0.75).abs() < 1e-4, "volume {}", at_ten[0].volume);

    srv.tick_n(120);
    c.sync(&mut srv, 2);
    c.clear_journal();
    level_up_to(&mut srv, 15);
    let at_fifteen = levelup_sounds(&mut c, &mut srv);
    assert_eq!(at_fifteen.len(), 1, "level 15 plays one levelup sound, got {}", at_fifteen.len());
    assert!((at_fifteen[0].volume - 15.0 / 30.0 * 0.75).abs() < 1e-4, "volume {}", at_fifteen[0].volume);
}
