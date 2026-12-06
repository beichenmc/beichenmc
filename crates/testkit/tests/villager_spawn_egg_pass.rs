//! `Villager.mobInteract` (`Villager`): a click with a villager spawn egg in hand is not a trade click; it
//! falls to `super.mobInteract`, which passes, so no trade menu opens.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "EggPassBot";

#[test]
fn a_villager_spawn_egg_in_hand_passes_the_villager_click() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("clear {N}"));
    let villager = srv.summon_eid("minecraft:villager", 2.5, 201.0, 0.5, "{}");
    srv.give(N, "villager_spawn_egg", 1);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "villager_spawn_egg");
    c.sync(&mut srv, 2);
    c.interact_entity_at(&mut srv, villager, 0, Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    let player = srv.server.players.players.get(&srv.eid(N)).expect("player");
    assert!(player.open_menu.is_none(), "the spawn-egg click passes: no trade menu (Villager)");
}
