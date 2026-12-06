//! Sniffer brain (port of `Sniffer` + `SnifferAi`).
//!
//! - `calculateDigPosition` (`Sniffer`): the dig cell is a
//!   `#sniffer_diggable_block` the sniffer can path to, and the explored memory
//!   (`storeExploredPosition`) keeps it from being dug twice.
//! - The cycle: `SNIFFING` → `SEARCHING` (walks to the cell) → `DIGGING`
//!   (the gift table drops at the head block on tick 120) → `RISING` →
//!   `FEELING_HAPPY` → idle, with `SNIFF_COOLDOWN` armed after the dig.
//! - `DIGGING_DIMENSIONS` (`Sniffer`): 1.9 x 1.35 with a 0.81 eye
//!   height while digging.
//!
//! The floor is dirt, so every cell the sniffer can reach is diggable.

use beichen_player::entity::living::{MobVariant, SNIFFER_DIGGING_STATE};
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::sniffer;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "SnifferT";
const SNIFFING: i32 = 3;
const SEARCHING: i32 = 4;
const DIGGING: i32 = 5;
const RISING: i32 = 6;
const FEELING_HAPPY: i32 = 1;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // A dirt floor across the platform: every landing cell is diggable.
    srv.cmd("fill -15 200 -15 15 200 15 minecraft:dirt");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn summon(srv: &mut TestServer) -> i32 {
    let out = srv.cmd(r#"summon minecraft:sniffer 0.5 201.0 0.5 {Tags:["t"]}"#);
    assert!(out.contains("Summoned"), "sniffer summon: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:sniffer" && !e.removed)
        .map(|e| e.eid)
        .expect("sniffer")
}

/// `(state, sniffing_target, explored)` of the sniffer.
fn brain(srv: &TestServer, eid: i32) -> (i32, Option<BlockPos>, Vec<BlockPos>) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("sniffer entity");
    match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Sniffer { state, sniffing_target, explored, .. } => {
                (*state, *sniffing_target, explored.clone())
            }
            _ => panic!("wrong variant"),
        },
        _ => panic!("not a mob"),
    }
}

fn feet(srv: &TestServer, eid: i32) -> (f64, f64, f64) {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("sniffer entity");
    let f = e.feet_pos();
    (f.x, f.y, f.z)
}

/// Whether the client heard `name` (`SoundEvent::named` matches the wire id).
fn heard(c: &FakeClient, name: &str) -> bool {
    let want = mc_protocol::item::SoundEvent::named(name);
    c.all::<wp::Sound>().iter().any(|s| s.sound == want)
}

/// `calculateDigPosition` returns a diggable cell, and the explored memory
/// excludes a cell that has already been dug.
#[test]
fn dig_position_is_diggable_and_skips_explored_cells() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv);
    c.sync(&mut srv, 2);

    let first = sniffer::calculate_dig_position(&mut srv.server, eid).expect("a dig cell on the dirt floor");
    let block = srv.server.overworld().world.block_state(first);
    assert!(block.is_in_tag("minecraft:sniffer_diggable_block"), "dig cell is diggable: {block:?}");
    assert!(sniffer::can_dig_at(&mut srv.server, eid, first), "the fresh cell passes canDig(BlockPos)");

    // Record the cell as explored: `canDig(BlockPos)` now rejects it.
    if let Some(e) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Sniffer { explored, .. } = &mut m.variant {
                explored.insert(0, first);
            }
        }
    }
    assert!(!sniffer::can_dig_at(&mut srv.server, eid, first), "an explored cell is not dug again");

    // A later search picks some other diggable cell.
    for _ in 0..20 {
        if let Some(next) = sniffer::calculate_dig_position(&mut srv.server, eid) {
            assert_ne!(next, first, "the explored cell is never chosen");
        }
    }
}

/// Walk, dig and drop: the sniffer walks to its dig cell, the gift table
/// drops at the head block, the on-position is explored, then it is happy.
#[test]
fn sniffer_walks_to_the_cell_digs_drops_and_is_happy_after() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv);
    c.sync(&mut srv, 2);

    // Start a sniff: SNIFFING with its timer about to run out. The state is
    // written directly, so the `transitionTo` sniffing sound is not part of
    // this test; the RISING and FEELING_HAPPY sounds below are real transitions.
    if let Some(e) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Sniffer { state, state_timer, state_duration, .. } = &mut m.variant {
                *state = SNIFFING;
                *state_timer = 0;
                *state_duration = 1;
            }
        }
    }

    let start = feet(&srv, eid);
    let mut saw_searching = false;
    let mut saw_digging = false;
    let mut saw_rising = false;
    let mut saw_happy = false;
    let mut target: Option<BlockPos> = None;
    let mut seed_pos: Option<(f64, f64, f64)> = None;
    for _ in 0..3000 {
        srv.tick();
        let (state, t, _) = brain(&srv, eid);
        if state == SEARCHING {
            saw_searching = true;
            if target.is_none() {
                target = t;
            }
        }
        if state == DIGGING {
            saw_digging = true;
        }
        if state == RISING {
            saw_rising = true;
        }
        if state == FEELING_HAPPY {
            saw_happy = true;
        }
        if seed_pos.is_none() {
            if let Some(e) = srv
                .server
                .overworld()
                .entities
                .iter()
                .find(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:torchflower_seeds" || stack.item.name() == "minecraft:pitcher_pod"))
            {
                seed_pos = Some((e.pos.x, e.pos.y, e.pos.z));
            }
        }
        if saw_happy && seed_pos.is_some() {
            break;
        }
    }
    c.sync(&mut srv, 2);

    assert!(saw_searching, "the sniff walked to a dig cell (SEARCHING)");
    assert!(saw_digging, "the sniffer reached DIGGING");
    assert!(saw_rising, "the dig finished into RISING");
    assert!(saw_happy, "FinishedDigging set SNIFFER_HAPPY and FEELING_HAPPY ran");

    let target = target.expect("a sniffing target was chosen");
    let (_, _, explored) = brain(&srv, eid);
    assert!(!explored.is_empty(), "the completed dig stored an explored position");
    let now = feet(&srv, eid);
    let moved = ((now.0 - start.0).powi(2) + (now.2 - start.2).powi(2)).sqrt();
    assert!(moved > 0.5, "the sniffer walked from its spawn ({moved:.2} blocks)");
    let dist_to_target = ((target.x as f64 + 0.5 - now.0).powi(2) + (target.z as f64 + 0.5 - now.2).powi(2)).sqrt();
    assert!(dist_to_target < 4.0, "the sniffer ended near its dig cell ({dist_to_target:.2} blocks)");

    let seed = seed_pos.expect("the gift table dropped a seed");
    let dist_seed = ((seed.0 - now.0).powi(2) + (seed.2 - now.2).powi(2)).sqrt();
    assert!(dist_seed < 4.0, "the seed dropped at the head block, near the sniffer ({dist_seed:.2})");

    assert!(heard(&c, "minecraft:entity.sniffer.digging_stop"), "RISING plays digging_stop");
    assert!(heard(&c, "minecraft:entity.sniffer.happy"), "FEELING_HAPPY plays the happy sound");
}

/// `DIGGING_DIMENSIONS` (`Sniffer`): the box is 1.9 x 1.35 with a
/// 0.81 eye height while the sniffer is digging.
#[test]
fn digging_dimensions_lower_the_box_and_eye() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon(&mut srv);
    c.sync(&mut srv, 2);

    let (w, h, eye) = {
        let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("sniffer");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        (m.dims().0, m.dims().1, m.eye_height())
    };
    assert!((w - 1.9).abs() < 1e-4 && (h - 1.75).abs() < 1e-4, "standing box {w} x {h}");
    // `EntityTypes.SNIFFER` `.eyeHeight(1.05F)` (EntityTypes); only DIGGING_DIMENSIONS overrides it.
    assert!((eye - 1.05).abs() < 1e-4, "standing eye height {eye}");

    if let Some(e) = srv.server.overworld_mut().entities.iter_mut().find(|e| e.eid == eid) {
        if let EntData::Mob(m) = &mut e.data {
            if let MobVariant::Sniffer { state, .. } = &mut m.variant {
                *state = SNIFFER_DIGGING_STATE;
            }
        }
    }
    let (w, h, eye) = {
        let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("sniffer");
        let EntData::Mob(m) = &e.data else { panic!("not a mob") };
        (m.dims().0, m.dims().1, m.eye_height())
    };
    assert!((w - 1.9).abs() < 1e-4 && (h - 1.35).abs() < 1e-4, "digging box {w} x {h}");
    assert!((eye - 0.81).abs() < 1e-4, "digging eye height {eye}");
    c.sync(&mut srv, 2);
}

