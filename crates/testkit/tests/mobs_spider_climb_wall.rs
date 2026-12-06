//! A spider chasing a survival player climbs a 3-block wall that goes up between them. A spider only picks a target it can
//! see (`NearestAttackableTargetGoal`, `mustSee`; `Spider.SpiderTargetGoal`, `Spider`), so the wall goes up
//! after the spider has locked on. Its melee goal keeps the chase while the wall blocks its sight (`SpiderAttackGoal` is
//! `MeleeAttackGoal(..., true)`, `Spider`): no walk path reaches the player, so `WallClimberNavigation.tick`
//! steers it straight at the player's block (`WallClimberNavigation`). The wall's horizontal collision sets the
//! climb flag (`Spider.tick`, `Spider`, `DATA_FLAGS_ID` bit 0), and `Spider.onClimbable`
//! (`Spider`) lets `LivingEntity.travel` lift the mob over the wall.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "SpiderWall";
/// Platform stone top (`setup_platform`): the feet of a mob standing on it.
const FLOOR_Y: f64 = 201.0;
/// Wall top: three stone blocks at `y` 201..=203, so the top face is at 204.
const WALL_TOP: f64 = 204.0;

#[test]
fn spider_chasing_a_player_climbs_a_three_block_wall() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    // Night: a spider only picks targets where the light is below 0.5 (`Spider.SpiderTargetGoal`, `Spider`).
    srv.cmd("time set 18000");
    srv.cmd("weather clear");
    srv.tp(N, 12.5, FLOOR_Y, 0.5);
    c.sync(&mut srv, 4);
    let spider = srv.summon_plain("spider", 0.5, FLOOR_Y, 0.5);

    // Lock on across the open platform first.
    let locked = |srv: &TestServer| {
        let e = srv.server.entity_of(spider)?;
        let EntData::Mob(m) = &e.data else { return None };
        m.ai.state.target.is_some().then_some(e.pos.x)
    };
    let mut x_at_lock = None;
    for _ in 0..200 {
        srv.tick();
        if let Some(x) = locked(&srv) {
            x_at_lock = Some(x);
            break;
        }
    }
    let x_at_lock = x_at_lock.expect("the spider never locked on to the player in the open");
    assert!(x_at_lock < 2.5, "the spider reached x {x_at_lock:.2} before the wall went up");
    srv.cmd("fill 3 201 -15 3 203 15 minecraft:stone");

    let mut climbed = false;
    let mut flagged = false;
    for _ in 0..400 {
        srv.tick();
        let Some(e) = srv.server.entity_of(spider) else { break };
        let EntData::Mob(m) = &e.data else { break };
        if matches!(m.variant, MobVariant::Spider { climbing: true }) {
            flagged = true;
        }
        if e.feet_pos().y >= WALL_TOP - 0.01 {
            climbed = true;
            break;
        }
    }
    assert!(flagged, "the spider never set its climb flag against the wall");
    assert!(
        climbed,
        "the spider never climbed the 3-block wall (the player is at x 12.5, the wall at x 3)"
    );
}
