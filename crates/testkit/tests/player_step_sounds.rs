//! `Entity.playStepSound` → `Player.playSound` (`Player`) → `Level.playSound(this, …)` →
//! `ServerLevel.playSeededSound` → `PlayerList.broadcast(except)`: a walking player's step reaches the other players and not
//! the walker, whose own client plays its step.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

#[test]
fn a_walking_players_step_reaches_the_others_and_not_itself() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut walker = FakeClient::connect(&mut srv, "StepWalk");
    let mut other = FakeClient::connect(&mut srv, "StepOther");
    srv.tp("StepWalk", 0.5, 201.0, 0.5);
    srv.tp("StepOther", -4.5, 201.0, 0.5);
    walker.sync(&mut srv, 4);
    other.sync(&mut srv, 4);
    walker.clear_journal();
    other.clear_journal();
    // Six blocks east on the stone (`setup_platform`): the step distance (`moveDist > nextStep`) is passed several times.
    for i in 1..=12 {
        walker.move_to(&mut srv, 0.5 + f64::from(i) * 0.5, 201.0, 0.5, true);
        srv.tick();
    }
    walker.sync(&mut srv, 4);
    other.sync(&mut srv, 4);
    let stone_steps = |c: &FakeClient| {
        c.all::<wp::Sound>()
            .iter()
            .filter(|s| s.sound == SoundEvent::named("minecraft:block.stone.step"))
            .count()
    };
    assert!(stone_steps(&other) > 0, "the other player hears the walker's stone step");
    assert_eq!(stone_steps(&walker), 0, "the walker does not hear its own step (Player.playSound excludes the source)");
}
