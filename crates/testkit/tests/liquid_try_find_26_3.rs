//! Out-of-fluid searches (`TryFindLiquid`, `TryFindLandNearLiquid`):
//!
//! - an axolotl on land walks to water within 6 blocks (`AxolotlAi`, speed 0.15);
//! - a pregnant frog next to no water walks to land beside water and lays its spawn there
//!   (`FrogAi`, `TryFindLandNearLiquid(8, 1.0, ...)`), `TryLaySpawnOnFluidNearLand`
//!   needing a walk target (`TryLaySpawnOnFluidNearLand`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::frog;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "TryFindT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("mob by tag")
}

fn feet(srv: &TestServer, eid: i32) -> (f64, f64, f64) {
    let f = srv.server.entity_of(eid).expect("mob").feet_pos();
    (f.x, f.y, f.z)
}

/// The axolotl's feet cell is water once it has walked into the pool.
fn in_water_cell(srv: &TestServer, eid: i32) -> bool {
    let (x, y, z) = feet(srv, eid);
    let cell = BlockPos::new(x.floor() as i32, y.floor() as i32, z.floor() as i32);
    srv.block_name(cell) == "minecraft:water"
}

/// An axolotl on land 5 blocks from a water source walks into it.
#[test]
fn an_axolotl_on_land_walks_to_water_within_six_blocks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let out = srv.cmd("setblock 7 201 0 minecraft:water");
    assert!(!out.contains("Failed"), "water setblock: {out}");
    srv.cmd(r#"summon minecraft:axolotl 2.5 201.0 0.5 {Tags:["a"]}"#);
    let axo = find(&srv, "minecraft:axolotl", "a");
    let mut reached = false;
    for _ in 0..600 {
        srv.tick();
        if in_water_cell(&srv, axo) {
            reached = true;
            break;
        }
    }
    assert!(reached, "the axolotl reaches the water source 5 blocks away ({:?})", feet(&srv, axo));
}

/// Water 10 blocks away is outside `TryFindLiquid`'s Manhattan range of 6: the axolotl stays put.
#[test]
fn an_axolotl_does_not_search_beyond_six_blocks() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    srv.cmd("setblock 12 201 0 minecraft:water");
    srv.cmd(r#"summon minecraft:axolotl 2.5 201.0 0.5 {Tags:["a"]}"#);
    let axo = find(&srv, "minecraft:axolotl", "a");
    for _ in 0..300 {
        srv.tick();
    }
    let (x, _, _) = feet(&srv, axo);
    assert!(x < 4.0, "the axolotl does not walk to water 10 blocks away (x = {x})");
}

/// A pregnant frog with the pool 4 blocks away walks to the land cell beside the water and lays
/// its frogspawn on the water's edge.
#[test]
fn a_pregnant_frog_walks_to_land_beside_water_and_lays_there() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // Water in the platform layer at (6,200,0): the frogspawn lands on (6,201,0).
    let out = srv.cmd("setblock 6 200 0 minecraft:water");
    assert!(!out.contains("Failed"), "water setblock: {out}");
    srv.cmd(r#"summon minecraft:frog 1.5 201.0 0.5 {Tags:["f"]}"#);
    let frog_eid = find(&srv, "minecraft:frog", "f");
    frog::on_bred(&mut srv.server, frog_eid);
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(frog_eid).map(|e| &mut e.data) {
        if let MobVariant::Frog { long_jump_cooldown, .. } = &mut m.variant {
            *long_jump_cooldown = 10_000;
        }
    }
    let mut laid = false;
    for _ in 0..300 {
        srv.tick();
        if srv.block_name(BlockPos::new(6, 201, 0)) == "minecraft:frogspawn" {
            laid = true;
            break;
        }
    }
    assert!(laid, "the pregnant frog lays frogspawn on the water's edge");
    assert!(feet(&srv, frog_eid).0 > 3.0, "the frog walked to the land cell next to the water");
}
