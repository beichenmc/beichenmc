//! `Enderman.setTarget` (`Enderman`) through the central
//! `set_mob_target`: a target stamps `targetChangeTime` with the current tick and
//! adds the transient `minecraft:attacking` speed modifier (+0.15); clearing the
//! target resets the stamp to 0 and removes the modifier. The bright-day teleport
//! reads that stamp (`Enderman`), so this is its input.
//!
//! The second half covers `EndermanLookForPlayerGoal`'s clear paths
//! (`Enderman`): `TargetGoal.stop` calls `mob.setTarget(null)`
//! (`TargetGoal`), which clears `DATA_STARED_AT` and `DATA_CREEPY`
//! even while the pending player never became the target. The selector pass and
//! `enderman::post_tick` run by hand, the way `parity-probe mob_combat`'s `stare`
//! op drives them.

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::{self, enderman};
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "EndT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn stamp(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => m.ai.state.target_change_tick,
        _ => panic!("not a mob"),
    }
}

fn speed(srv: &TestServer, eid: i32) -> f64 {
    match &srv.server.entity_of(eid).expect("enderman").data {
        EntData::Mob(m) => m.living.attributes.value_now("movement_speed"),
        _ => panic!("not a mob"),
    }
}

#[test]
fn enderman_set_target_stamps_the_change_time_and_the_attacking_speed() {
    let (mut srv, _c) = boot();
    let ender = srv.summon("minecraft:enderman", 3.5, 201.0, 3.5, "");
    let zombie = srv.summon("minecraft:zombie", 9.5, 201.0, 3.5, "{}");
    srv.tick_n(3);
    // Start from a cleared target so the baseline carries no attacking modifier.
    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, ender, None);
    let base = speed(&srv, ender);
    let now = srv.server.entity_of(ender).expect("enderman").tick_count();

    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, ender, Some(zombie));
    assert_eq!(stamp(&srv, ender), now, "a target stamps targetChangeTime with the current tick");
    assert!(
        (speed(&srv, ender) - base - 0.15).abs() < 1e-6,
        "the transient minecraft:attacking modifier adds +0.15 (Enderman)"
    );

    beichen_server::gameplay::mobs::set_mob_target(&mut srv.server, ender, None);
    assert_eq!(stamp(&srv, ender), 0, "clearing the target resets targetChangeTime to 0");
    assert!(
        (speed(&srv, ender) - base).abs() < 1e-9,
        "clearing the target removes the attacking modifier (Enderman)"
    );
}

// --- EndermanLookForPlayerGoal clear paths ------------------------------------

/// A staring player 8 blocks north of the enderman: yaw 180 faces -z, the pitch
/// looks up at the enderman's eye (201 + 2.55) from the player's (201 + 1.62).
fn staring_srv() -> TestServer {
    let (mut srv, _c) = boot();
    srv.cmd("difficulty normal");
    srv.tp(N, 0.5, 201.0, 8.5);
    {
        let p = srv.player_mut(N);
        p.y_rot = 180.0;
        p.x_rot = -6.65;
    }
    srv
}

/// `(DATA_CREEPY, DATA_STARED_AT, target)` as `enderman::probe_flags` reports them.
fn flags(srv: &TestServer, ender: i32) -> (bool, bool, Option<i32>) {
    enderman::probe_flags(&srv.server, ender).expect("enderman")
}

/// One selector pass on `Mob.serverAiStep`'s cadence (the oracle's mob id is 1)
/// plus the enderman's post-tick — the same drive the parity probe uses.
fn stare_tick(srv: &mut TestServer, ender: i32, t: i32) {
    srv.server.entity_of_mut(ender).expect("enderman").tick_count = t;
    mobs::targets_probe_tick(&mut srv.server, ender, 1);
    enderman::post_tick(&mut srv.server, ender);
}

/// A pending player who turns away ends the goal: `canContinueToUse`'s pending
/// arm fails `isAngerInducing` (`Enderman`), `stop` runs
/// `mob.setTarget(null)` (`TargetGoal`) and `Enderman.setTarget`
/// clears `DATA_STARED_AT` (`Enderman`) — a mob target was never
/// set, so the clear cannot ride on a target change.
#[test]
fn a_pending_player_turning_away_clears_the_stare_flag() {
    let mut srv = staring_srv();
    let ender = srv.summon("minecraft:enderman", 0.5, 201.0, 0.5, "");
    for t in 0..3 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, _) = flags(&srv, ender);
    assert!(stared, "the stare goal's start sets DATA_STARED_AT (Enderman)");
    assert!(!creepy, "DATA_CREEPY follows the target, which the countdown has not set yet (Enderman)");
    srv.player_mut(N).y_rot = 0.0;
    for t in 3..6 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(!stared, "stop() -> setTarget(null) clears DATA_STARED_AT (Enderman, TargetGoal)");
    assert!(!creepy && target.is_none(), "no target is kept after the pending player turns away");
}

/// Donning a carved pumpkin mid-countdown is the same stop: the disguise fails
/// `isBeingStaredBy` (`LivingEntity`).
#[test]
fn a_pending_player_donning_a_pumpkin_clears_the_stare_flag() {
    let mut srv = staring_srv();
    let ender = srv.summon("minecraft:enderman", 0.5, 201.0, 0.5, "");
    for t in 0..3 {
        stare_tick(&mut srv, ender, t);
    }
    assert!(flags(&srv, ender).1, "DATA_STARED_AT is set while the countdown runs");
    srv.give(N, "carved_pumpkin", 1);
    let slot = srv.find_slot(N, "carved_pumpkin").expect("pumpkin");
    srv.player_mut(N).inventory.slots.swap(5, slot);
    for t in 3..6 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(!stared && !creepy && target.is_none(), "the pumpkin drops the stare and the goal stops");
}

/// Once the target is set, `canContinueToUse`'s `continueAggroTargetConditions`
/// (`forCombat().ignoreLineOfSight`, `Enderman`) gates on
/// `canBeSeenAsEnemy`: a creative target is invulnerable (`Player`),
/// so the goal stops and the flags clear.
#[test]
fn a_target_going_creative_clears_the_stare_flags() {
    let mut srv = staring_srv();
    let ender = srv.summon("minecraft:enderman", 0.5, 201.0, 0.5, "");
    for t in 0..6 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(target.is_some() && creepy && stared, "the countdown set the target (Enderman)");
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    for t in 6..9 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(target.is_none(), "a creative target fails canBeSeenAsEnemy and the goal stops");
    assert!(!stared && !creepy, "setTarget(null) clears DATA_STARED_AT and DATA_CREEPY (Enderman)");
}

/// A dead target fails `canBeSeenByAnyone` (`LivingEntity`), the
/// first gate of `continueAggroTargetConditions`: the goal stops and the flags
/// clear.
#[test]
fn a_target_dying_clears_the_stare_flags() {
    let mut srv = staring_srv();
    let ender = srv.summon("minecraft:enderman", 0.5, 201.0, 0.5, "");
    for t in 0..6 {
        stare_tick(&mut srv, ender, t);
    }
    assert!(flags(&srv, ender).2.is_some(), "the countdown set the target");
    {
        let p = srv.player_mut(N);
        p.dead = true;
        p.health = 0.0;
    }
    for t in 6..9 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(target.is_none(), "a dead target fails canBeSeenByAnyone and the goal stops");
    assert!(!stared && !creepy, "setTarget(null) clears both stare flags");
}

/// `continueAggroTargetConditions` has no `isAngerInducing` selector and no line
/// of sight (`Enderman`): a target that turns away stays
/// targeted — the goal only ends when the combat conditions fail.
#[test]
fn a_target_turning_away_keeps_the_aggro() {
    let mut srv = staring_srv();
    let ender = srv.summon("minecraft:enderman", 0.5, 201.0, 0.5, "");
    for t in 0..6 {
        stare_tick(&mut srv, ender, t);
    }
    assert!(flags(&srv, ender).2.is_some(), "the countdown set the target");
    srv.player_mut(N).y_rot = 0.0;
    for t in 6..10 {
        stare_tick(&mut srv, ender, t);
    }
    let (creepy, stared, target) = flags(&srv, ender);
    assert!(target.is_some() && creepy && stared, "a staring-then-turned target stays targeted");
}
