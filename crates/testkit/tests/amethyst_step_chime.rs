//! `Entity.walkingStepSound` (`Entity`) → `shouldPlayAmethystStepSound` / `playAmethystStepSound`
//! (`Entity`): a walking mob on a `crystal_sound_blocks` block also plays `block.amethyst_block.chime`,
//! at most once per 20 ticks. The chime comes from the mob's own `playSound` (`NEUTRAL`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "AmethystT";
const CHIME: &str = "minecraft:block.amethyst_block.chime";

/// A zombie walks toward the player for 120 ticks over a floor of `floor`; returns the chime sounds it put on the wire.
fn zombie_chimes_over(floor: &str) -> Vec<wp::Sound> {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd("time set 18000");
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("fill -20 200 -20 20 200 20 {floor}"));
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:zombie 10.5 201.0 0.5 {}");
    srv.tick_n(2);
    c.clear_journal();
    srv.tick_n(120);
    c.sync(&mut srv, 4);
    c.all::<wp::Sound>().into_iter().filter(|s| s.sound == SoundEvent::named(CHIME)).collect()
}

#[test]
fn a_zombie_walking_on_amethyst_plays_the_chime_no_more_than_once_per_twenty_ticks() {
    let chimes = zombie_chimes_over("minecraft:amethyst_block");
    assert!(!chimes.is_empty(), "a step on amethyst plays the chime (Entity)");
    assert!(chimes.len() <= 120 / 20 + 1, "the chime waits 20 ticks between plays (Entity), got {}", chimes.len());
    assert!(chimes.iter().all(|s| s.volume >= 0.1 - 1e-4), "the chime's volume is 0.1 + intensity * 1.2 (Entity)");
}

#[test]
fn a_zombie_walking_on_stone_plays_no_chime() {
    let chimes = zombie_chimes_over("minecraft:stone");
    assert!(chimes.is_empty(), "only crystal_sound_blocks chime (Entity), got {}", chimes.len());
}
