//! Armadillo brain (port of `Armadillo` + `ArmadilloAi`).
//!
//! - **Ball up** (`ArmadilloAi.ArmadilloBallUp`): a hit that comes from an
//!   entity arms `DANGER_DETECTED_RECENTLY` (80 ticks) and `rollUp()` switches
//!   the state to `ROLLING` (`DATA_STATE` 18), then `SCARED` once the 10-tick
//!   roll animation elapses. While scared the incoming damage is
//!   `(damage - 1) / 2` (`Armadillo.hurtServer`).
//! - **Scute timer** (`Armadillo.customServerAiStep`): every 5..=10 minutes the
//!   armadillo drops one `armadillo_scute` and re-arms the timer.
//! - **Brush** (`Armadillo.brushOffScute`): a brush stroke on an adult drops a
//!   scute and wears the brush by 16.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::armadillo;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "ArmT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn find(srv: &TestServer, kind: &str, tag: &str) -> Option<i32> {
    // The TAG is the resolution key, and `kind` narrows it: one test may tag a
    // ravager AND a cow with the same word, so the tag alone can name the wrong
    // entity. Tag + type is exact, and it cannot pick up a foreign mob of the
    // same type the way a bare type scan does (a stored chunk, a natural spawn
    // — `spawn_monsters` now really allows it — or a second summon).
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == kind && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .or_else(|| {
            // Untagged callers (a subject spawned by the code under test) keep
            // the type scan.
            srv.server
                .overworld()
                .entities
                .iter()
                .find(|e| !e.removed && e.kind.type_name() == kind)
                .map(|e| e.eid)
        })
}

fn state_of(srv: &TestServer, eid: i32) -> Option<(i32, i64, i32)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Armadillo { state, in_state_ticks, scute_time, .. } => {
                Some((state, in_state_ticks, scute_time))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Scute stacks in the named player's inventory (a pickup of the brush's drop).
fn scutes_in_inventory(srv: &TestServer, player: &str) -> i32 {
    let Some(p) = srv.server.find_player(player).and_then(|eid| srv.server.players.players.get(&eid)) else { return 0 };
    p.inventory
        .slots
        .iter()
        .filter(|s| s.0.as_ref().is_some_and(|x| x.item.name() == "minecraft:armadillo_scute"))
        .count() as i32
}

fn scutes(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| match &e.data {
            EntData::Item { stack, .. } => stack.item.name() == "minecraft:armadillo_scute",
            _ => false,
        })
        .count() as i32
}

/// A hit from an entity rolls the armadillo up: `ROLLING`, then `SCARED`.
#[test]
fn armadillo_rolls_up_when_hit_and_halves_the_damage() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:armadillo 3.5 201.0 0.5 {Tags:["a"],NoAI:0b}"#);
    assert!(s.contains("Summoned"), "armadillo summon: {s}");
    let arm = find(&srv, "minecraft:armadillo", "a").expect("armadillo");
    c.sync(&mut srv, 2);
    assert_eq!(state_of(&srv, arm).map(|s| s.0), Some(armadillo::STATE_IDLE));

    // The player attacks it: `Armadillo.actuallyHurt` arms the danger memory
    // and `rollUp()` runs.
    c.attack(&mut srv, arm);
    c.sync(&mut srv, 2);
    let mut saw_rolling = false;
    for _ in 0..12 {
        srv.tick();
        if let Some((state, ticks, _)) = state_of(&srv, arm) {
            if state == armadillo::STATE_ROLLING {
                saw_rolling = true;
                assert!(ticks > 0, "the roll animation counts");
            }
            if state == armadillo::STATE_SCARED {
                break;
            }
        }
    }
    assert!(saw_rolling, "the armadillo never rolled up");
    let scared_state = state_of(&srv, arm).map(|s| s.0).unwrap_or(0);
    assert_eq!(scared_state, armadillo::STATE_SCARED, "the roll became SCARED");

    // `Armadillo.hurtServer`: `(damage - 1) / 2` while scared.
    assert_eq!(armadillo::scared_damage(armadillo::STATE_SCARED, 9.0), 4.0);
    assert_eq!(armadillo::scared_damage(armadillo::STATE_IDLE, 9.0), 9.0);
    // `shouldHideInShell` per state (`ArmadilloState`).
    assert!(!armadillo::should_hide_in_shell(armadillo::STATE_ROLLING, 5));
    assert!(armadillo::should_hide_in_shell(armadillo::STATE_ROLLING, 6));
    assert!(armadillo::should_hide_in_shell(armadillo::STATE_SCARED, 0));
    assert!(armadillo::should_hide_in_shell(armadillo::STATE_UNROLLING, 25));
    assert!(!armadillo::should_hide_in_shell(armadillo::STATE_UNROLLING, 26));
}

/// The scute timer drops an `armadillo_scute` when it expires (`scute_time`
/// is saved, so a `-1` start arms the first draw).
#[test]
fn armadillo_drops_a_scute_when_the_timer_expires() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:armadillo 3.5 201.0 0.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "armadillo summon: {s}");
    let arm = find(&srv, "minecraft:armadillo", "a").expect("armadillo");
    c.sync(&mut srv, 2);
    // The timer is 6000..=12000 ticks; pin it to the last tick so the drop is
    // observable without waiting out the real window.
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(arm).map(|e| &mut e.data) {
        if let MobVariant::Armadillo { scute_time, .. } = &mut m.variant {
            *scute_time = 1;
        }
    }
    let mut dropped = 0;
    for _ in 0..5 {
        srv.tick();
        dropped = dropped.max(scutes(&srv));
    }
    assert!(dropped >= 1, "no scute was dropped");
    // The timer re-armed (`pickNextScuteDropTime`).
    let armed = state_of(&srv, arm).map(|s| s.2).unwrap_or(0);
    assert!(
        armed > armadillo::SCUTE_MIN_TICKS && armed <= armadillo::SCUTE_MAX_TICKS,
        "the timer re-armed to {armed}"
    );
}

/// A brush in hand on an adult drops a scute and wears the brush by 16.
#[test]
fn brushing_an_armadillo_yields_a_scute() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:armadillo 1.5 201.0 0.5 {Tags:["a"]}"#);
    assert!(s.contains("Summoned"), "armadillo summon: {s}");
    let arm = find(&srv, "minecraft:armadillo", "a").expect("armadillo");
    srv.give(N, "brush", 1);
    c.sync(&mut srv, 4);
    c.set_held(&mut srv, 0);
    c.barrier(&mut srv);
    c.interact_entity(&mut srv, arm, 0);
    c.barrier(&mut srv);
    // The drop is on the ground or already in the brusher's inventory: its pickup delay is 10 ticks, and the barrier above
    // ticks the server for as long as the socket takes, so the player can collect the scute before the loop looks.
    let mut got = scutes(&srv) + scutes_in_inventory(&srv, N);
    for _ in 0..10 {
        srv.tick();
        got = got.max(scutes(&srv) + scutes_in_inventory(&srv, N));
    }
    assert!(got >= 1, "the brush produced no scute");
}

/// `Armadillo.isScared` is false for IDLE only, and the state metadata id is 18.
#[test]
fn armadillo_state_helpers_match_the_vanilla_flag() {
    assert!(!armadillo::is_scared(armadillo::STATE_IDLE));
    assert!(armadillo::is_scared(armadillo::STATE_ROLLING));
    assert!(armadillo::is_scared(armadillo::STATE_SCARED));
    assert!(armadillo::is_scared(armadillo::STATE_UNROLLING));
    assert!(!armadillo::is_threatened(armadillo::STATE_IDLE));
    assert!(armadillo::is_threatened(armadillo::STATE_UNROLLING));
}

/// Pins the armadillo's scute timer to its last tick, ticks `ticks` times and returns the most scute item entities seen.
fn expire_timer_and_count_scutes(srv: &mut TestServer, arm: i32, ticks: u32) -> i32 {
    if let Some(EntData::Mob(m)) = srv.server.overworld_mut().entities.get_mut(arm).map(|e| &mut e.data) {
        if let MobVariant::Armadillo { scute_time, .. } = &mut m.variant {
            *scute_time = 1;
        }
    }
    let mut most = 0;
    for _ in 0..ticks {
        srv.tick();
        most = most.max(scutes(srv));
    }
    most
}

/// `Armadillo.customServerAiStep` (`Armadillo`) drops a scute only when `shouldDropLoot(level)`
/// (`LivingEntity`: `!isBaby() && MOB_DROPS`) holds, and picks the next drop time only inside that branch,
/// so a baby keeps an expired timer and never sheds.
#[test]
fn a_baby_armadillo_does_not_shed_scutes() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:armadillo 3.5 201.0 0.5 {Tags:["baby"],Age:-24000}"#);
    assert!(s.contains("Summoned"), "armadillo summon: {s}");
    let arm = find(&srv, "minecraft:armadillo", "baby").expect("armadillo");
    c.sync(&mut srv, 2);
    let dropped = expire_timer_and_count_scutes(&mut srv, arm, 8);
    assert_eq!(dropped, 0, "a baby armadillo shed a scute");
    let timer = state_of(&srv, arm).map(|s| s.2).expect("state");
    assert_eq!(timer, 0, "the expired timer is held, not re-armed to a fresh 5..10 minutes");
}

/// The same gate for `MOB_DROPS`: with the rule off nothing sheds and the timer stays expired, so the scute drops the
/// tick the rule comes back on.
#[test]
fn an_armadillo_sheds_no_scute_while_mob_drops_is_off() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:armadillo 3.5 201.0 0.5 {Tags:["rule"]}"#);
    assert!(s.contains("Summoned"), "armadillo summon: {s}");
    let arm = find(&srv, "minecraft:armadillo", "rule").expect("armadillo");
    c.sync(&mut srv, 2);
    srv.cmd("gamerule mob_drops false");
    let dropped = expire_timer_and_count_scutes(&mut srv, arm, 8);
    assert_eq!(dropped, 0, "an armadillo shed a scute with mob_drops off");

    srv.cmd("gamerule mob_drops true");
    let mut after = 0;
    for _ in 0..4 {
        srv.tick();
        after = after.max(scutes(&srv));
    }
    assert!(after >= 1, "the scute drops once mob_drops is back on");
}
