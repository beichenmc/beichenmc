//! C1 acceptance: an entity with a nonzero `bounciness` attribute bounces
//! (`Entity`, `LivingEntity`). The mob lands on a
//! plain stone platform (`getBounceRestitution` 0.0), so every bounce is the
//! attribute's — the floor contributes nothing.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};

#[test]
fn nonzero_bounciness_makes_a_mob_bounce() {
    let mut srv = TestServer::new().expect("boot");
    // A joined player keeps the platform's chunks loaded — `set_block` on an
    // unloaded chunk is dropped.
    let _c = FakeClient::connect(&mut srv, "BounceBot");
    srv.tp("BounceBot", 0.5, 206.0, 0.5);
    // 9x9 stone platform at y=201 (top surface y=202), well above anything
    // the flat test world generates; wide enough that wandering stays on it.
    let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap();
    for x in -4..=4 {
        for z in -4..=4 {
            srv.server
                .overworld_mut()
                .world
                .set_block(BlockPos::new(x, 201, z), stone.default_state());
        }
    }
    // Drop a zombie onto it and give it `bounciness` 1.0
    // (`Attributes`, default 0.0).
    let eid = mobs::summon_mob_raw(
        &mut srv.server,
        LevelId::OVERWORLD,
        "minecraft:zombie",
        Vec3::new(0.5, 204.0, 0.5),
    )
    .expect("zombie spawns");
    let (_world, e) = srv.server.entity_and_world_mut(eid).expect("zombie entity");
    let EntData::Mob(m) = &mut e.data else {
        panic!("summon_mob_raw returned a non-mob entity");
    };
    for inst in m.living.attributes.instances_mut() {
        if inst.def.name == "minecraft:bounciness" {
            inst.set_base_value(1.0);
        }
    }

    // Tick until the landing/bounce happens. The drop is ~2 blocks
    // (impact speed ~0.6), so the bounce pushes `vel.y` positive for
    // several ticks (`(gravity - vy) * air_drag * restitution`).
    let mut bounced = false;
    let mut min_y = f64::INFINITY;
    for _ in 0..60 {
        srv.tick_n(1);
        let Some(e) = srv.server.entity_of(eid) else {
            break;
        };
        if e.vel.y > 1e-3 {
            bounced = true;
        }
        min_y = min_y.min(e.pos.y);
    }
    // It must come down to the platform top (y=202): the store keeps the mob
    // centre (`step_living` derives feet as `pos.y - half.y`), so a resting
    // zombie (half-height 0.975, `EntityType` 0.6x1.95) sits at 202.975.
    assert!(
        (202.5..=203.2).contains(&min_y),
        "the mob must land on the platform (min y = {min_y})"
    );
    assert!(
        bounced,
        "a mob with bounciness 1.0 must gain upward velocity when landing"
    );
}
