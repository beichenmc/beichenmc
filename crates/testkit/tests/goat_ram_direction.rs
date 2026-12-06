//! `RamTarget.start` (`RamTarget`): the charge direction is `new Vec3(curPos.x - ramTarget.x, 0, curPos.z -
//! ramTarget.z).normalize()`, where `curPos` is the goat's block and `ramTarget` the RAM_TARGET edge
//! (`PrepareRamNearestTarget.getEdgeOfBlock`, the target block's bottom centre pushed half a block toward the goat
//! along each axis). It is fixed for the whole charge.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::goat;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "GoatDir";

fn sign(v: i32) -> f64 {
    if v > 0 {
        1.0
    } else if v < 0 {
        -1.0
    } else {
        0.0
    }
}

#[test]
fn the_charge_direction_is_fixed_from_the_goat_block_and_the_ram_edge() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    srv.cmd(r#"summon minecraft:goat 6.5 201.0 2.5 {Tags:["g"]}"#);
    let goat = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:goat")
        .map(|e| e.eid)
        .expect("goat");
    goat::arm_cooldowns(&mut srv.server, goat, None, Some(10_000));
    c.sync(&mut srv, 2);
    let mut checked = false;
    for _ in 0..400 {
        srv.tick();
        let Some(e) = srv.server.overworld().entities.iter().find(|e| e.eid == goat) else { continue };
        let EntData::Mob(m) = &e.data else { continue };
        let MobVariant::Goat { ram_phase, ram_target: Some(target), ram_dir, .. } = m.variant else { continue };
        if ram_phase != 2 {
            continue;
        }
        let feet = e.feet_pos();
        let here = BlockPos::new(feet.x.floor() as i32, feet.y.floor() as i32, feet.z.floor() as i32);
        // getEdgeOfBlock(startRamPos, targetPos): the target's bottom centre, half a block toward the start on x and z.
        let edge_x = f64::from(target.x) + 0.5 + 0.5 * sign(target.x - here.x);
        let edge_z = f64::from(target.z) + 0.5 + 0.5 * sign(target.z - here.z);
        let (dx, dz) = (f64::from(here.x) - edge_x, f64::from(here.z) - edge_z);
        let len = (dx * dx + dz * dz).sqrt();
        let (ex, ez) = (dx / len, dz / len);
        assert!(
            (ram_dir[0] - ex).abs() < 1e-6 && (ram_dir[1] - ez).abs() < 1e-6,
            "the charge direction is (curPos - edge).normalize() = ({ex}, {ez}), got {ram_dir:?}"
        );
        checked = true;
        break;
    }
    assert!(checked, "the goat reached a charge and its direction was checked");
}
