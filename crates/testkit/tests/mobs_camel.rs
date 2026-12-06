//! Camel pose + dash machine (port of `Camel` + `CamelAi`).
//!
//! - **Sit / stand** (`Camel.sitDown`/`standUp`):
//!   `LAST_POSE_CHANGE_TICK` (metadata 20) is negative while sitting,
//!   `getPoseTime()` is `gameTime - |tick|`, and a pose is in transition for
//!   40 ticks sitting / 52 standing. The `SIT`/`STAND` sounds accompany the
//!   switch, and `CamelAi.RandomSitting` toggles the pose after 20 seconds.
//! - **Dash** (`Camel.executeRidersJump`): the ridden jump sets
//!   `dashCooldown = 55` and `DASH` (metadata 19); `Camel.tick` clears the flag
//!   once the cooldown drops under 50 on the ground and plays
//!   `entity.camel.dash_ready` at zero.
//! - `refuseToMove`: sitting or mid-transition.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::camel;
use beichen_testkit::{FakeClient, TestServer, IO_WAIT_TICKS};

const N: &str = "CamelT";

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

fn pose_state(srv: &TestServer, eid: i32) -> Option<(bool, i64, i32)> {
    let e = srv.server.overworld().entities.iter().find(|e| e.eid == eid)?;
    match &e.data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Camel { dashing, last_pose_change_tick, dash_cooldown, .. } => {
                Some((dashing, last_pose_change_tick, dash_cooldown))
            }
            _ => None,
        },
        _ => None,
    }
}

/// Sitting writes the negative pose tick (metadata 20) and standing writes it
/// back positive; `refuseToMove` follows the pose.
#[test]
fn camel_sits_and_stands_with_the_pose_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:camel 3.5 201.0 0.5 {Tags:["cm"]}"#);
    assert!(s.contains("Summoned"), "camel summon: {s}");
    let camel_eid = find(&srv, "minecraft:camel", "cm").expect("camel");
    let game_time = |srv: &TestServer| srv.server.overworld().world_ticks.game_time();

    // No tick runs between the summon and this call: a tick would run
    // `camel::pre_tick`'s RandomSitting (`CamelAi`), which toggles
    // the pose once it has lasted 400 game ticks. The game time since boot
    // depends on how many ticks the boot's IO waits took, so under load a
    // standing camel sat on its first grounded tick and this call found it
    // already sitting.
    assert!(camel::sit_down(&mut srv.server, camel_eid), "sitDown ran");
    let (_, tick, _) = pose_state(&srv, camel_eid).expect("camel");
    assert!(tick < 0, "LAST_POSE_CHANGE_TICK is negative while sitting");
    assert!(camel::is_sitting(tick));
    assert!(camel::refuse_to_move(game_time(&srv), tick));
    // The pose metadata (index 6) is SITTING (10).
    let pose_sitting = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == camel_eid)
        .map(|e| {
            e.meta_dirty.iter().any(|m| {
                m.index == 6
                    && matches!(
                        m.value,
                        mc_protocol::metadata::EntityDataValue::Pose(p) if p == beichen_player::pose::SITTING
                    )
            })
        })
        .unwrap_or(false);
    assert!(pose_sitting, "the camel's pose metadata became SITTING");

    // Sitting twice is a no-op (`if (!isCamelSitting())`).
    assert!(!camel::sit_down(&mut srv.server, camel_eid), "already sitting");

    assert!(camel::stand_up(&mut srv.server, camel_eid), "standUp ran");
    let (_, tick, _) = pose_state(&srv, camel_eid).expect("camel");
    assert!(tick >= 0, "the pose tick is positive after standing");
    assert!(!camel::is_sitting(tick));
    // Standing is in transition for 52 ticks.
    assert!(camel::in_pose_transition(game_time(&srv), tick));
    assert!(camel::refuse_to_move(game_time(&srv), tick));
}

/// The ridden jump arms the dash: `DASH` metadata, the 55-tick cooldown and the
/// `dash_ready` sound at zero.
#[test]
fn camel_dash_arms_on_the_ridden_jump_and_clears() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(
        r#"summon minecraft:camel 3.5 201.0 0.5 {Tags:["cm"],equipment:{saddle:{id:"minecraft:saddle",count:1}}}"#,
    );
    assert!(s.contains("Summoned"), "camel summon: {s}");
    let camel_eid = find(&srv, "minecraft:camel", "cm").expect("camel");
    // Pin the pose clock to this call before the camel lands: RandomSitting
    // (`CamelAi`) would otherwise sit it on its landing tick under
    // load (see the sit test). `Camel.onPlayerJump` (`Camel`) has no
    // pose gate, so the sitting camel still takes the ridden jump.
    assert!(camel::sit_down(&mut srv.server, camel_eid), "sitDown pins the pose clock");
    srv.tick_until("the camel lands", IO_WAIT_TICKS, move |s| {
        s.overworld().entities.iter().any(|e| e.eid == camel_eid && e.on_ground)
    });
    assert!(camel::on_player_jump(&mut srv.server, camel_eid, 1.0), "the jump ran");
    let (dashing, _, cooldown) = pose_state(&srv, camel_eid).expect("camel");
    assert!(dashing, "DASH is set");
    assert_eq!(cooldown, camel::DASH_COOLDOWN, "the cooldown is 55");
    // The metadata write for DASH (19).
    let dash_meta = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == camel_eid)
        .map(|e| {
            e.meta_dirty.iter().any(|m| {
                m.index == 19
                    && matches!(
                        m.value,
                        mc_protocol::metadata::EntityDataValue::Boolean(true)
                    )
            })
        })
        .unwrap_or(false);
    assert!(dash_meta, "DASH metadata was written");

    // `onPlayerJump` refuses a second jump while the cooldown runs.
    assert!(!camel::on_player_jump(&mut srv.server, camel_eid, 1.0), "cooldown gate");
    // `Camel.tick` clears DASH once the cooldown passes under 50.
    let mut cleared = false;
    // The flag clears only once the camel is back on the ground with the
    // cooldown under 50 (`Camel.tick`), so the wait spans the arc.
    for _ in 0..120 {
        srv.tick();
        if let Some((dashing, _, cd)) = pose_state(&srv, camel_eid) {
            if !dashing && cd < 50 {
                cleared = true;
                break;
            }
        }
    }
    assert!(cleared, "the dash flag never cleared");
}

/// An unsaddled camel refuses the ridden jump (`Camel.onPlayerJump`).
#[test]
fn camel_without_a_saddle_refuses_the_jump() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:camel 3.5 201.0 0.5 {Tags:["cm"],NoAI:1b}"#);
    assert!(s.contains("Summoned"), "camel summon: {s}");
    let camel_eid = find(&srv, "minecraft:camel", "cm").expect("camel");
    c.sync(&mut srv, 2);
    assert!(!camel::on_player_jump(&mut srv.server, camel_eid, 1.0), "no saddle, no dash");
}

/// `Camel.standUpInstantly` writes the full-stand tick
/// `max(0, gameTime - 52 - 1)`.
#[test]
fn camel_stands_up_instantly_with_the_full_stand_tick() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let s = srv.cmd(r#"summon minecraft:camel 3.5 201.0 0.5 {Tags:["cm"],NoAI:1b}"#);
    assert!(s.contains("Summoned"), "camel summon: {s}");
    let camel_eid = find(&srv, "minecraft:camel", "cm").expect("camel");
    c.sync(&mut srv, 2);
    assert!(camel::sit_down(&mut srv.server, camel_eid));
    camel::stand_up_instantly(&mut srv.server, camel_eid);
    let (_, tick, _) = pose_state(&srv, camel_eid).expect("camel");
    assert!(!camel::is_sitting(tick));
    // The instant stand is past the transition window.
    let game_time = srv.server.overworld().world_ticks.game_time();
    assert!(
        !camel::in_pose_transition(game_time, tick),
        "the instant stand is past the 52-tick transition"
    );
}

fn age_locked(srv: &TestServer, eid: i32) -> bool {
    match &srv.server.entity_of(eid).expect("camel").data {
        EntData::Mob(m) => m.age_locked,
        _ => panic!("camel is a mob"),
    }
}

/// `Camel.mobInteract` for a baby (26.3 `Camel`): a bare click
/// refuses the mount (FAIL), and a golden dandelion in the clicked hand
/// toggles the age lock through `AgeableMob.mobInteract`
/// (`AgeableMob`) instead of mounting.
#[test]
fn baby_camel_refuses_a_rider_and_toggles_the_golden_dandelion_age_lock() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    let out = srv.cmd(r#"summon minecraft:camel 0.5 201.0 0.5 {Tags:["cm"],NoAI:1b,Age:-24000}"#);
    assert!(out.contains("Summoned"), "{out}");
    let camel = find(&srv, "minecraft:camel", "cm").expect("summoned camel");

    c.interact_entity(&mut srv, camel, 0);
    assert_eq!(srv.player(N).vehicle, None, "a baby camel takes no rider");
    assert!(!age_locked(&srv, camel), "a bare click leaves the age lock off");

    srv.give(N, "golden_dandelion", 2);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "golden_dandelion");
    c.sync(&mut srv, 2);
    c.interact_entity(&mut srv, camel, 0);
    assert!(age_locked(&srv, camel), "the dandelion locks the baby's age");
    assert_eq!(srv.player(N).vehicle, None, "the dandelion click does not mount");

    c.interact_entity(&mut srv, camel, 0);
    assert!(!age_locked(&srv, camel), "a second dandelion click unlocks it");
    assert_eq!(srv.player(N).vehicle, None, "still no rider");
}

/// `CamelAi.RandomSitting` is a brain behaviour and a NoAI mob runs no brain
/// (`Mob.isEffectiveAi`, `Mob`): a grounded NoAI camel whose pose has
/// lasted past the 400-tick minimum keeps standing.
#[test]
fn a_noai_camel_never_sits_on_its_own() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // A NoAI mob does not move, so it would never land: summon it with AI, let it
    // land, then switch NoAI on and restart the pose clock standing.
    let s = srv.cmd(r#"summon minecraft:camel 3.5 201.0 0.5 {Tags:["cm"]}"#);
    assert!(s.contains("Summoned"), "camel summon: {s}");
    let camel_eid = find(&srv, "minecraft:camel", "cm").expect("camel");
    srv.tick_until("the camel lands", IO_WAIT_TICKS, |s| s.entity_of(camel_eid).is_some_and(|e| e.on_ground));
    match srv.server.entity_of_mut(camel_eid).map(|e| &mut e.data) {
        Some(EntData::Mob(m)) => m.no_ai = true,
        _ => panic!("camel is a mob"),
    }
    let (_, tick, _) = pose_state(&srv, camel_eid).expect("camel");
    if camel::is_sitting(tick) {
        assert!(camel::stand_up(&mut srv.server, camel_eid), "standUp ran");
    }
    srv.tick_n(camel::MINIMAL_POSE_TICKS as u32 + 80);

    let (_, tick, _) = pose_state(&srv, camel_eid).expect("camel");
    assert!(!camel::is_sitting(tick), "a NoAI camel does not sit on its own");
    let game_time = srv.server.overworld().world_ticks.game_time();
    assert!(
        camel::pose_time(game_time, tick) >= camel::MINIMAL_POSE_TICKS,
        "the pose outlasted RandomSitting's minimum, so only NoAI keeps it standing"
    );
    assert!(srv.server.entity_of(camel_eid).is_some_and(|e| e.on_ground), "still grounded");
}
