//! `Ravager.blockedByItem` (`Ravager`): a stun roll below `0.5` runs
//! `defender.push(this)` (`Ravager`), which is `Entity.push(Entity)`
//! (`Entity`). The defender and the ravager move apart along the
//! normalised separation with a `0.05` impulse, and the ravager's velocity is
//! the observable. Only the stun branch moves the ravager: the other branch
//! calls `strong_knockback`, which pushes the victim.

use beichen_server::gameplay::mobs::ravager;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "RavagerBot";

fn summon_ravager(srv: &mut TestServer, x: f64, y: f64, z: f64) -> i32 {
    srv.summon("ravager", x, y, z, "")
}

#[test]
fn a_stun_pushes_the_ravager_away_from_the_defender() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let _c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let ravager_eid = summon_ravager(&mut srv, 2.5, 201.0, 0.5);
    let defender = srv.eid(N);

    // The stun is a 50% roll on the ravager's own RNG. Each try clears the
    // velocity first, so any velocity left afterwards came from that try's stun
    // branch.
    let mut stunned_vel = None;
    for _ in 0..200 {
        srv.server.entity_of_mut(ravager_eid).expect("ravager").vel = Vec3::default();
        ravager::blocked_by_item(&mut srv.server, ravager_eid, defender);
        let v = srv.server.entity_of(ravager_eid).expect("ravager").vel;
        if v.x != 0.0 || v.z != 0.0 {
            stunned_vel = Some(v);
            break;
        }
    }
    let vel = stunned_vel.expect("a stun roll lands within 200 tries");

    // Defender at x = 0.5, ravager at x = 2.5, equal z: the separation is
    // (xa, za) = (2, 0). `Entity.push` normalises by sqrt(max(|xa|, |za|)) = sqrt(2)
    // and scales by 0.05, so the ravager gets +0.05 on x, away from the defender.
    assert!(
        (vel.x - 0.05).abs() < 1e-9,
        "the ravager should be pushed away from the defender: vel.x = {}",
        vel.x
    );
    assert!(vel.z.abs() < 1e-9, "no z separation, so no z push: vel.z = {}", vel.z);
}
