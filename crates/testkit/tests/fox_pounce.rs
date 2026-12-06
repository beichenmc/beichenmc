//! Fox stalk and pounce (`Fox.StalkPreyGoal`, `Fox`; `Fox.FoxPounceGoal`, `Fox`): a red
//! fox that is more than 6 blocks from a chicken creeps up, crouches within 6 blocks, and once fully crouched pounces
//! and hits it.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PounceBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // Creative: never alertable, so the fox is not frightened off.
    srv.tp(N, -8.5, 201.0, -8.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd("time set 1000");
    (srv, c)
}

/// The fox's `(crouching, fully crouched)` flags, from its variant.
fn fox_crouch(srv: &TestServer) -> (bool, bool) {
    let e = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:fox")
        .expect("a fox");
    let EntData::Mob(m) = &e.data else { panic!("mob") };
    let MobVariant::Fox { crouching, crouch_amount, .. } = m.variant else { panic!("fox") };
    (crouching, crouch_amount >= 5.0)
}

/// The chicken's health, or `None` once it is gone.
fn chicken_health(srv: &TestServer, eid: i32) -> Option<f32> {
    let e = srv.server.entity_of(eid)?;
    match &e.data {
        EntData::Mob(m) if !m.living.dead => Some(m.living.health),
        _ => None,
    }
}

#[test]
fn a_fox_stalks_a_chicken_and_crouches_within_six_blocks() {
    let (mut srv, _c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.summon_eid("minecraft:chicken", 9.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(2);
    let _ = fox;
    // `StalkPreyGoal.tick` (`Fox`): within 6 blocks of the prey the fox crouches.
    let mut crouched = false;
    for _ in 0..600 {
        srv.tick();
        if fox_crouch(&srv).0 {
            crouched = true;
            break;
        }
    }
    assert!(crouched, "the fox crouches to stalk the chicken within 600 ticks");
}

#[test]
fn a_fully_crouched_fox_pounces_and_hits_the_chicken() {
    let (mut srv, _c) = boot();
    srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    let chicken = srv.summon_eid("minecraft:chicken", 9.5, 201.0, 0.5, "{NoAI:1b}");
    srv.tick_n(2);
    // The chicken starts at 4 health (`Chicken` max health). The pounce's `doHurtTarget` (`Fox`) hits it
    // once within 2 blocks; the fox's attack damage is 2.
    let start = chicken_health(&srv, chicken).expect("the chicken");
    let mut hit = false;
    for _ in 0..600 {
        srv.tick();
        match chicken_health(&srv, chicken) {
            Some(h) if h < start => {
                hit = true;
                break;
            }
            None => {
                hit = true;
                break;
            }
            _ => {}
        }
    }
    assert!(hit, "the pounce hits the chicken (health {start}) within 600 ticks");
}

/// `FaceplantGoal` (`Fox`): a faceplanted fox lies for `adjustedTickDelay(40)` ticks, then stands up.
/// Vanilla does not save the faceplant, so the state is set here directly, as a pounce onto snow sets it
/// (`Fox`).
#[test]
fn a_faceplanted_fox_stands_up_after_forty_ticks() {
    let (mut srv, _c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.tick_n(2);
    if let Some(e) = srv.server.entity_of_mut(fox) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Fox { faceplanted, .. } = &mut m.variant {
                *faceplanted = true;
            }
        }
    }
    let faceplanted = |srv: &TestServer| {
        let e = srv.server.entity_of(fox).expect("fox");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        let MobVariant::Fox { faceplanted, .. } = m.variant else { panic!("fox") };
        faceplanted
    };
    srv.tick_n(10);
    assert!(faceplanted(&srv), "the fox lies still during its countdown");
    srv.tick_n(70);
    assert!(!faceplanted(&srv), "the fox stands up after the 40-tick countdown");
}

/// `FoxSearchForItemsGoal` (`Fox`): a fox with an empty hand walks to a dropped item within 8 blocks
/// and picks it up, so the stone ends up in its main hand.
#[test]
fn a_fox_walks_to_a_dropped_item_and_takes_it() {
    let (mut srv, _c) = boot();
    let fox = srv.summon_eid("minecraft:fox", 0.5, 201.0, 0.5, "{}");
    srv.cmd("summon minecraft:item 4.5 201.5 0.5 {Item:{id:\"minecraft:stone\",count:1},PickupDelay:0s}");
    srv.tick_n(2);
    let in_hand = |srv: &TestServer| {
        let e = srv.server.entity_of(fox).expect("fox");
        let EntData::Mob(m) = &e.data else { panic!("mob") };
        m.living.equipment[beichen_player::entity::living::SLOT_MAINHAND].item.name() == "minecraft:stone"
    };
    let mut took = false;
    for _ in 0..400 {
        srv.tick();
        if in_hand(&srv) {
            took = true;
            break;
        }
    }
    assert!(took, "the fox takes the dropped stone into its main hand within 400 ticks");
}
