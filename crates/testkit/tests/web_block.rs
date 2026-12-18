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

#[test]
fn spiders_and_cave_spiders_are_immune_to_cobwebs() {
    let (mut srv, mut c) = boot();
    set(&mut srv, BlockPos::new(4, 200, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    set(&mut srv, BlockPos::new(4, 201, 0), Block::from_name("minecraft:cobweb").unwrap().default_state());
    set(&mut srv, BlockPos::new(6, 200, 0), Block::from_name("minecraft:stone").unwrap().default_state());
    set(&mut srv, BlockPos::new(6, 201, 0), Block::from_name("minecraft:cobweb").unwrap().default_state());
    c.sync(&mut srv, 2);

    let spider = srv.summon_eid("minecraft:spider", 4.5, 201.0, 0.5, "{NoAI:1b,PersistenceRequired:1b}");
    let cave_spider = srv.summon_eid("minecraft:cave_spider", 6.5, 201.0, 0.5, "{NoAI:1b,PersistenceRequired:1b}");
    for eid in [spider, cave_spider] {
        srv.server.entity_of_mut(eid).unwrap().fall_distance = 5.0;
    }

    srv.tick_n(2);

    for (label, eid) in [("spider", spider), ("cave_spider", cave_spider)] {
        let e = srv.server.entity_of(eid).expect("spider alive");
        assert_eq!(
            e.stuck_speed_multiplier,
            Vec3::ZERO,
            "{label} must be immune to cobweb slowdown"
        );
        assert!(
            e.fall_distance > 0.0,
            "{label} must not call makeStuckInBlock in cobweb (fall_distance={})",
            e.fall_distance
        );
    }
}

#[test]
fn thrown_trident_passes_through_cobweb_at_full_speed() {
    use beichen_player::entity::store::EntData;
    use beichen_server::level::LevelId;
    use mc_protocol::item::ItemStack;

    let (mut srv, mut c) = boot();
    for x in 2..=6 {
        set(&mut srv, BlockPos::new(x, 203, 0), Block::from_name("minecraft:cobweb").unwrap().default_state());
    }
    c.sync(&mut srv, 2);

    let trident = beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Trident {
            base_damage: 8.0,
            pickup: 1,
            life: 0,
            loyalty: 0,
            owner: None,
            dealt: false,
            in_ground: false,
            in_ground_time: 0,
            no_physics: false,
            return_ticks: 0,
            stack: ItemStack {
                item: mc_data::item::Item::from_name("minecraft:trident").expect("trident"),
                count: 1,
                patch: Default::default(),
            },
        },
        Vec3::new(1.5, 203.5, 0.5),
        Vec3::new(1.5, 0.0, 0.0),
        0.0,
        0.0,
        None,
    );

    srv.tick_n(4);

    let e = srv.server.entity_of(trident).expect("trident still exists");
    let in_ground = matches!(&e.data, EntData::Trident { in_ground: true, .. });
    assert!(!in_ground, "trident must not embed in cobweb");
    assert!(
        e.pos.x > 6.5,
        "trident should pass straight through cobwebs (x={})",
        e.pos.x
    );
    assert!(
        e.vel.x > 1.3,
        "trident should retain full flight speed through cobwebs (vx={})",
        e.vel.x
    );
    assert_eq!(
        e.stuck_speed_multiplier,
        Vec3::ZERO,
        "trident must not accumulate stuck_speed_multiplier in cobweb"
    );
}
