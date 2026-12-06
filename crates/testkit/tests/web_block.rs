//! `WebBlock` (`WebBlock`) — the
//! cobweb's `entityInside` (`WebBlock`): `makeStuckInBlock` with
//! `(0.25, 0.05, 0.25)`, or `(0.5, 0.25, 0.5)` for a living entity under
//! the `WEAVING` effect (`MobEffects.WEAVING`) — plus the
//! `resetFallDistance` every `makeStuckInBlock` performs
//! (`Entity`). The multiplier is consumed by the next
//! `Entity.move` (`Entity`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};

const N: &str = "WebBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    beichen_world::gamerules::parse_set(&mut srv.server.core.gamerules, "random_tick_speed", "0");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

#[test]
fn cobweb_sticks_living_entities_and_weaving_lightens_the_web() {
    let (mut srv, mut c) = boot();
    // A cobweb at (2, 201, 0); the player stands inside it.
    set(&mut srv, BlockPos::new(2, 200, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    set(&mut srv, BlockPos::new(2, 201, 0), Block::from_name("minecraft:cobweb").unwrap().default_state());
    srv.tp(N, 2.5, 201.2, 0.5);
    srv.player_mut(N).fall_distance = 5.0;
    c.sync(&mut srv, 2);
    srv.tick_n(1);

    // `(0.25, 0.05, 0.25)` (`WebBlock`) + the fall reset
    // (`Entity`).
    let p = srv.player(N);
    let m = p.stuck_speed_multiplier;
    assert!(
        (m.x - 0.25).abs() < 1e-6 && (m.y - 0.05000000074505806).abs() < 1e-6 && (m.z - 0.25).abs() < 1e-6,
        "the plain web multiplier, got {m:?}"
    );
    assert_eq!(p.fall_distance, 0.0, "makeStuckInBlock resets the fall");

    // `WEAVING` (`WebBlock`) swaps in `(0.5, 0.25, 0.5)`.
    let weaving = beichen_server::gameplay::health::effect_id("minecraft:weaving");
    let effect = mc_rules::effects::MobEffect::from_name("minecraft:weaving").expect("weaving");
    srv.player_mut(N).effects.insert(weaving, mc_rules::effects::MobEffectInstance::new(effect, 200));
    srv.tick_n(1);
    let m = srv.player(N).stuck_speed_multiplier;
    assert!(
        (m.x - 0.5).abs() < 1e-6 && (m.y - 0.25).abs() < 1e-6 && (m.z - 0.5).abs() < 1e-6,
        "the weaving web multiplier, got {m:?}"
    );

    // Outside the web nothing sets the multiplier again (the move consumes
    // it, so the stale value is cleared at the next claim).
    srv.tp(N, 8.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 8.7, 201.0, 0.5, true);
    c.sync(&mut srv, 2);
    assert_eq!(
        srv.player(N).stuck_speed_multiplier,
        Vec3::ZERO,
        "the multiplier is consumed by the move"
    );
}
