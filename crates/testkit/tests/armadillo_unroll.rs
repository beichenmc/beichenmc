//! `ArmadilloAi.ArmadilloBallUp.tick` (`ArmadilloAi`): a SCARED armadillo whose danger memory is running out
//! (`dangerTickCounter < UNROLLING.animationDuration()`, 30 ticks) starts to unroll while the danger is still present.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::armadillo;
use beichen_testkit::TestServer;

#[test]
fn a_scared_armadillo_unrolls_as_its_danger_runs_out() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("summon minecraft:armadillo 2.5 201.0 2.5 {NoAI:1b}");
    let eid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:armadillo")
        .map(|e| e.eid)
        .expect("armadillo");
    if let EntData::Mob(m) = &mut srv.server.entity_of_mut(eid).expect("armadillo").data {
        if let MobVariant::Armadillo { state, danger_ticks, .. } = &mut m.variant {
            *state = armadillo::STATE_SCARED;
            // 25 ticks of danger left, under the 30-tick unroll animation.
            *danger_ticks = 26;
        }
    }
    armadillo::pre_tick(&mut srv.server, eid);
    let state = match &srv.server.entity_of(eid).expect("armadillo").data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Armadillo { state, .. } => *state,
            _ => -1,
        },
        _ => -1,
    };
    assert_eq!(
        state,
        armadillo::STATE_UNROLLING,
        "SCARED switches to UNROLLING while danger remains (ArmadilloAi)"
    );
}
