//! Vanilla installs `FlyingMoveControl` (`FlyingMoveControl`) as the move
//! control of every flying mob that steers with `FlyingPathNavigation`. The port
//! had it on the parrot only, so a bee, an allay, a happy ghast and the wither
//! all fell back to the generic `MoveControl` — steering `xxa`/`zza` like a
//! walking mob instead of setting `yya` and `speed`, which a `travelFlying`
//! (`LivingEntity`) body ignores.
//!
//! Constructor arguments per vanilla:
//!
//! | mob | `new FlyingMoveControl(this, maxTurn, hoversInPlace)` | citation |
//! |---|---|---|
//! | Allay | `(20, true)` | `Allay` |
//! | Bee | `(20, true)` | `Bee` |
//! | HappyGhast (baby) | `(180, true)` | `HappyGhast` |
//! | Parrot | `(10, false)` | `Parrot` |
//! | WitherBoss | `(10, false)` | `WitherBoss` |
//!
//! `hoversInPlace` is the one behavioural knob: `true` keeps `noGravity` set
//! while the control is idle (the mob hovers), `false` clears it so gravity
//! resumes (`FlyingMoveControl`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "FlyBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The `(max_turn, hovers_in_place)` the mob of `kind` installed, if it uses a
/// `FlyingMoveControl` at all.
fn flying_control(srv: &TestServer, kind: &str) -> Option<(i32, bool)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => m
                .ai
                .controls
                .flying_move_control
                .as_ref()
                .map(|c| (c.max_turn, c.hovers_in_place)),
            _ => None,
        })
}

fn assert_control(kind: &str, max_turn: i32, hovers: bool) {
    let (mut srv, mut c) = boot();
    srv.summon_eid(kind, 2.0, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    assert_eq!(
        flying_control(&srv, kind),
        Some((max_turn, hovers)),
        "{kind} installs `new FlyingMoveControl(this, {max_turn}, {hovers})`"
    );
}

/// `Allay` ctor (`Allay`).
#[test]
fn an_allay_steers_with_vanillas_flying_move_control() {
    assert_control("minecraft:allay", 20, true);
}

/// `Bee` ctor (`Bee`) — the common UHC case.
#[test]
fn a_bee_steers_with_vanillas_flying_move_control() {
    assert_control("minecraft:bee", 20, true);
}

/// `HappyGhast` baby (`babyGhastSetup`, `HappyGhast`) — the 180 max
/// turn is distinctive. An adult steers with `GhastMoveControl` instead
/// (`HappyGhast`), so this summons a baby.
#[test]
fn a_baby_happy_ghast_steers_with_vanillas_flying_move_control() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:happy_ghast 2.0 201.0 0.5 {Age:-24000}");
    c.sync(&mut srv, 2);
    assert_eq!(
        flying_control(&srv, "minecraft:happy_ghast"),
        Some((180, true)),
        "a baby happy ghast installs `new FlyingMoveControl(this, 180, true)`"
    );
}

/// `WitherBoss` ctor (`WitherBoss`) — `hoversInPlace = false` so the
/// control re-enables gravity when it stops steering.
#[test]
fn the_wither_steers_with_vanillas_flying_move_control() {
    assert_control("minecraft:wither", 10, false);
}

/// The parrot, as the reference the rest were ported from
/// (`Parrot`), and the negative control for `hoversInPlace`.
#[test]
fn the_parrot_keeps_its_flying_move_control() {
    assert_control("minecraft:parrot", 10, false);
}

/// A ground mob must NOT have one: the generic `MoveControl` is what steers a
/// walker, and installing a flying control on it would break its movement.
#[test]
fn a_ground_mob_does_not_get_a_flying_move_control() {
    let (mut srv, mut c) = boot();
    srv.summon_eid("minecraft:zombie", 2.0, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    assert_eq!(
        flying_control(&srv, "minecraft:zombie"),
        None,
        "a zombie keeps the walking move control"
    );
}

/// The behavioural half, exactly as vanilla writes it: `noGravity` is set in
/// the `MOVE_TO` branch (`FlyingMoveControl`) and only CLEARED in the
/// idle branch when `hoversInPlace` is false. So the flag is sticky
/// for a hovering mob after one move, and released for a wither.
///
/// (An idle mob that never received a `MOVE_TO` keeps vanilla's default `false`
/// too — the hover is "stop falling once I have flown", not "never fall".)
#[test]
fn a_hovering_bee_keeps_no_gravity_and_a_wither_releases_it() {
    for (kind, nbt, hovers, want) in [
        ("minecraft:bee", "", true, true),
        ("minecraft:wither", "{Invul:0}", false, false),
    ] {
        let (mut srv, mut c) = boot();
        // Pin both RNG halves before the summon. The wither registers its real
        // `WaterAvoidingRandomFlyingGoal` (`WitherBoss`), whose
        // `can_use` rolls `next_int(reduced_tick_delay(120) == 60) != 0` on the
        // mob's own stream (`RandomStrollGoal`) every tick — vanilla
        // wanders on the same 1/60 roll. With the game-rng counter and the
        // per-entity stream counter restarted here
        // (`Server::reset_game_rng` / `entities::pin_entity_streams`), the three
        // measured ticks replay the same rolls on every run, so a wander cannot
        // land its `MOVE_TO` inside the window by luck.
        srv.server.reset_game_rng();
        let eid = srv.summon_eid(kind, 2.0, 203.0, 0.5, nbt);
        c.sync(&mut srv, 4);

        // One `MOVE_TO` through the control the mob installed — exactly what a
        // navigation goal does (`MoveControl.setWantedPosition`). ONE tick: the
        // control consumes the operation immediately (`this.operation =
        // MoveControl.Operation.WAIT`, FlyingMoveControl), so the very
        // next tick takes the idle branch and a non-hovering mob has already
        // released gravity by then.
        move_control_to(&mut srv, eid, 3.0, 205.0, 0.5);
        assert_eq!(
            no_gravity(&srv, kind),
            Some(true),
            "{kind} sets noGravity while it has a MOVE_TO (FlyingMoveControl)"
        );

        // Then the idle branch decides: the hovering control never clears it,
        // the non-hovering one clears it on its next tick. Kept short on
        // purpose — a loose mob can despawn, and the flag is what this test is
        // about, not the mob.
        srv.tick_n(2);
        assert_eq!(
            no_gravity(&srv, kind),
            Some(want),
            "{kind}: hoversInPlace = {hovers} decides the idle branch \
             (`if (!this.hoversInPlace)`, FlyingMoveControl)"
        );
    }
}

/// The live `noGravity` of the mob of `kind`.
fn no_gravity(srv: &TestServer, kind: &str) -> Option<bool> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == kind && !e.removed)
        .map(|e| e.no_gravity)
}

/// `MoveControl.setWantedPosition` on whatever control the mob installed.
fn move_control_to(srv: &mut TestServer, eid: i32, x: f64, y: f64, z: f64) {
    let Some(e) = srv.server.entity_of_mut(eid) else { panic!("mob {eid}") };
    let EntData::Mob(m) = &mut e.data else { panic!("not a mob") };
    let speed = 1.0;
    m.ai.controls.move_control_mut().set_wanted_position(x, y, z, speed);
    srv.tick_n(1);
}
