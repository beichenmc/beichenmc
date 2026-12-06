//! Where a thrown wind charge bursts (`AbstractWindCharge`). A charge that hits an entity explodes at the hit
//! location (`onHitEntity`, `AbstractWindCharge`: `this.explode(this.position())` after the hit, which is
//! the entry point on the target's box). A charge that hits a block explodes at the clip location pushed 0.25 blocks
//! off the face along its normal (`onHitBlock`, `AbstractWindCharge`, `scaledNormal`). The burst centre is
//! the `ClientboundExplodePacket` centre.

use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

const N: &str = "WindPos";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.give(N, "wind_charge", 4);
    c.hold(&mut srv, "wind_charge");
    c.sync(&mut srv, 6);
    (srv, c)
}

/// Throws one charge from the player's eye at `target` and returns the centre of the burst it explodes.
fn burst_centre(srv: &mut TestServer, c: &mut FakeClient, target: Vec3) -> Vec3 {
    c.look_at(srv, target);
    c.clear_journal();
    c.use_item(srv, 0);
    for _ in 0..200 {
        if c.count(wp::Explode::ID) > 0 {
            break;
        }
        c.sync(srv, 1);
    }
    let (_, body) = c
        .packets()
        .into_iter()
        .find(|(id, _)| *id == wp::Explode::ID)
        .expect("the charge bursts");
    let mut input = &body[..];
    Vec3::decode(&mut input).expect("burst centre")
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.02
}

#[test]
fn a_charge_that_hits_a_mob_bursts_at_the_entry_point_on_its_box() {
    let (mut srv, mut c) = boot();
    // A NoAI zombie at x 2.5 has its box at x 2.2..2.8, so a charge flying +x enters it at x 2.2 (`onHitEntity`).
    srv.summon("minecraft:zombie", 2.5, 201.0, 0.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    c.sync(&mut srv, 2);
    let centre = burst_centre(&mut srv, &mut c, Vec3::new(2.5, 201.9, 0.5));
    assert!(
        close(centre.x, 2.2),
        "the burst is at the hit location on the zombie's near face (x 2.2), not the charge's pre-move point: {centre:?}"
    );
}

#[test]
fn a_charge_that_hits_a_block_bursts_a_quarter_block_off_the_face() {
    let (mut srv, mut c) = boot();
    // A stone wall at x 4: the clip hits its west face (normal -x) at x 4.0, so the burst is at x 3.75 (`scaledNormal`).
    for y in [202, 203] {
        let state = Block::from_name("minecraft:stone").expect("stone").default_state();
        srv.server.overworld_mut().world.set_block(BlockPos::new(4, y, 0), state);
    }
    c.sync(&mut srv, 2);
    let centre = burst_centre(&mut srv, &mut c, Vec3::new(4.5, 202.5, 0.5));
    assert!(
        close(centre.x, 3.75),
        "the burst is 0.25 off the west face of the block at x 4 (onHitBlock, AbstractWindCharge): {centre:?}"
    );
    // The aim is sent as a yaw byte (1/256 turn, about 1.4 degrees): over the 4-block throw the line drifts up to about
    // 0.06 blocks off z 0.5, so the clip point's z is checked to 0.1, not to the exact plane.
    assert!((centre.z - 0.5).abs() < 0.1, "the clip point stays on the throw's line across the face: {centre:?}");
}
