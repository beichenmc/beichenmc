//! The warden brain's activities (`WardenAi`), one scenario per
//! activity: Emerge, Dig, Roar, Sniff (with `TryToSniff`) and Idle.
//!
//! Determinism: a triggered spawn (`SculkShriekerBlockEntity.trySummonWarden`)
//! lands at a random cell within 5 blocks of the shriek. The scenarios that
//! depend on the sensors' 24-block range (sniffing) or on the DIG cooldown
//! (sniffing refreshes it) use a command summon at a fixed cell instead.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_player::pose;
use beichen_server::gameplay::mobs::warden;
use beichen_server::level::LevelId;
use beichen_testkit::{coord, FakeClient, TestServer};
use beichen_world::sculk_shrieker::ShriekerResponse;
use mc_ai::brain::{Activity, Brain, MemoryModuleType, MemoryValue};
use mc_data::math::BlockPos;

const N: &str = "WardenBrainT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // The platform chunks carry wandering mobs from the oracle world; one that
    // drifts within the warden's 24-block sensor range would become its
    // NEAREST_ATTACKABLE and start a sniff. Clear them: the scenarios are the
    // warden and the player only.
    for eid in srv.server.overworld().entities.eids() {
        srv.server.remove_entity(eid);
    }
    let c = FakeClient::connect(&mut srv, N);
    // Every warden cell below is at least 19 blocks away: beyond the 16-block
    // hearing and the 4-block melee reach of the pre-brain stand-in.
    srv.tp(N, -12.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.server.core.config.difficulty = "normal".to_string();
    // Ambient spawns (bats over the platform) would be sensor targets too.
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

fn warden_of(srv: &TestServer) -> Option<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:warden" && !e.removed)
        .map(|e| e.eid)
}

fn brain(srv: &TestServer, eid: i32) -> &Brain {
    match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => m.ai.brain.as_ref().expect("warden brain"),
        _ => panic!("warden is not a mob"),
    }
}

fn pose_of(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("warden").data {
        EntData::Mob(m) => match m.variant {
            MobVariant::Warden { pose, .. } => pose,
            _ => -1,
        },
        _ => -1,
    }
}

/// `SculkShriekerBlockEntity.trySummonWarden`: the level-4
/// response spawns a TRIGGERED warden near the shriek.
fn summon_triggered(srv: &mut TestServer) -> i32 {
    warden::shrieker_response(
        &mut srv.server,
        LevelId(0),
        ShriekerResponse {
            pos: BlockPos::new(12, 201, 0),
            can_summon: true,
            warning_level: 4,
        },
    );
    warden_of(srv).expect("the level-4 response spawns a warden")
}

/// `/summon minecraft:warden` at a fixed cell on the platform (no emerge).
fn summon_at(srv: &mut TestServer, x: f64) -> i32 {
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:warden {x} 201.0 0.5"));
    assert!(out.contains("Summoned"), "warden summon: {out}");
    warden_of(srv).expect("the summoned warden")
}

/// Arms a brain memory the way its owning behaviour would (a testkit seam).
fn set_memory(srv: &mut TestServer, eid: i32, ty: MemoryModuleType, value: MemoryValue) {
    let e = srv.server.entity_of_mut(eid).expect("warden");
    if let EntData::Mob(m) = &mut e.data {
        m.ai.brain.as_mut().expect("warden brain").set(ty, value);
    }
}

// ---- Emerge (`WardenAi`, `Emerging`) ------------------------

#[test]
fn triggered_warden_emerges_for_the_emerge_window_then_stands() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_triggered(&mut srv);
    // `Warden.finalizeSpawn` TRIGGERED arm: EMERGING now, IS_EMERGING armed.
    assert_eq!(pose_of(&srv, eid), pose::EMERGING);
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::IsEmerging));
    // The next brain/updateActivity pass selects `Activity.EMERGE`.
    srv.tick_n(2);
    assert!(brain(&srv, eid).is_active(Activity::Emerge), "EMERGE is active");
    // EMERGE_DURATION is 134 ticks: still emerging at 122, done by 152.
    srv.tick_n(120);
    assert_eq!(pose_of(&srv, eid), pose::EMERGING, "still emerging");
    srv.tick_n(30);
    // `Emerging.stop` clears EMERGING; IDLE may already have begun a sniff.
    assert_ne!(pose_of(&srv, eid), pose::EMERGING, "Emerging.stop clears EMERGING");
    assert!(!brain(&srv, eid).has_memory(MemoryModuleType::IsEmerging));
}

#[test]
fn emerging_warden_takes_no_damage_until_it_stands() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_triggered(&mut srv);
    srv.tick_n(2);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:mob_attack");
    assert!(
        !beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 10.0, None),
        "Warden.isInvulnerableTo: no damage while EMERGING"
    );
    srv.tick_n(150);
    assert_ne!(pose_of(&srv, eid), pose::EMERGING);
    assert!(
        beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, eid, &src, 10.0, None),
        "a standing warden takes the hit"
    );
}

// ---- Roar (`WardenAi`, `Roar`) ----------------------------

/// `WardenAi.initRoarActivity` + `Roar`: with `ROAR_TARGET` armed the warden
/// roars (`ROARING`) for `ROAR_DURATION` ticks, then hands the roar target
/// over as its attack target (`Roar.stop`).
#[test]
fn roar_target_is_roared_at_then_becomes_the_attack_target() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    srv.tick_n(2);
    let player = srv.eid(N);
    // `SetRoarTarget` only ever arms an ANGRY suspect (`getEntityAngryAt`,
    // `Warden`): arm the player to ANGRY (80) first, as the sensors
    // would have. The roar's +20 then keeps it angry until `Roar.stop` hands it over.
    warden::increase_anger_at(&mut srv.server, eid, Some(player), 80, false);
    // `SetRoarTarget` (`SetRoarTarget`) arms `ROAR_TARGET`; the test
    // arms it directly, as the warden is out of every sensor's range here.
    set_memory(&mut srv, eid, MemoryModuleType::RoarTarget, MemoryValue::Entity(player));
    srv.tick_n(2);
    assert!(brain(&srv, eid).is_active(Activity::Roar), "ROAR is active while ROAR_TARGET is set");
    assert_eq!(pose_of(&srv, eid), pose::ROARING, "Roar.start sets ROARING");
    srv.tick_n(90);
    assert_eq!(pose_of(&srv, eid), pose::STANDING, "Roar.stop returns to STANDING");
    assert_eq!(
        brain(&srv, eid).get_entity(MemoryModuleType::AttackTarget),
        Some(player),
        "the roar target becomes the attack target"
    );
}

// ---- Dig (`WardenAi`, `Digging`) ----------------------------

/// `WardenAi.initDiggingActivity` + `Digging`: the spawn's `DIG_COOLDOWN`
/// (1200 ticks) runs out, the idle warden digs in (`DIGGING`) and is
/// discarded 100 ticks later.
#[test]
fn warden_digs_in_once_dig_cooldown_expires_and_despawns() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    let eid = summon_at(&mut srv, 14.5);
    // A creative player is no sensor target (`EntitySelector.NO_CREATIVE_OR_SPECTATOR`),
    // so the idle warden's wandering cannot sniff it: a sniff's disturbance would
    // re-arm `DIG_COOLDOWN` (`WardenAi.setDisturbanceLocation`, `WardenAi`).
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    // t = 2 after the summon; t = 1190: DIG_COOLDOWN still armed, DIG idle.
    srv.tick_n(2);
    srv.tick_n(1188);
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::DigCooldown));
    assert!(!brain(&srv, eid).is_active(Activity::Dig));
    // `Digging` only starts once `WALK_TARGET` is `VALUE_ABSENT`
    // (`Digging`), and the idle activity keeps the warden strolling
    // (`RandomStroll.stroll(0.5F)`, `WardenAi`): entering DIG with a
    // stroll still armed leaves the activity active with the behavior
    // `try_start`ing on a later tick, so the pose lands some ticks after the
    // cooldown, not on the first one. Tick until the behavior actually starts
    // rather than pinning a window that assumes the warden was idle.
    let mut dug_at = None;
    // The stroll's `WALK_TARGET` has to clear first, and `MoveToTargetSink`
    // holds one for 150-250 ticks (`WardenAi`): measured delays range
    // 11-176 ticks, so the wait is bounded by the stroll's worst case, not by
    // the cooldown.
    for t in 0..400 {
        srv.tick_n(1);
        assert!(
            warden_of(&srv).is_some(),
            "the warden despawned before digging (t={t})"
        );
        if pose_of(&srv, eid) == pose::DIGGING {
            dug_at = Some(t);
            break;
        }
    }
    assert!(
        dug_at.is_some(),
        "Digging sets DIGGING once DIG_COOLDOWN expires and the stroll ends"
    );
    assert!(brain(&srv, eid).is_active(Activity::Dig), "DIG stays active while digging");
    // `Digging.stop` discards the warden `DIGGING_DURATION` ticks after the
    // start (`Digging`, = `Mth.ceil(100.0F)`): still there
    // near the end of the window, gone just after it.
    srv.tick_n(90);
    assert!(warden_of(&srv).is_some(), "the warden is still digging at 90 ticks");
    srv.tick_n(20);
    assert!(warden_of(&srv).is_none(), "the dug-in warden despawns");
}

// ---- Sniff + TryToSniff (`WardenAi`, `TryToSniff`) --------

/// An idle warden sniffs a player in its sensor range (`SNIFFING`,
/// `IS_SNIFFING`, SNIFF active). The sniff's end marks a disturbance on the
/// player's cell, and with the player beyond 6 blocks it adds no anger.
#[test]
fn idle_warden_sniffs_a_player_then_marks_a_disturbance_without_anger() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 4);
    // 20 blocks from the player: inside the 24-block sensor range, beyond the
    // 16-block hearing of the stand-in.
    let eid = summon_at(&mut srv, 7.5);
    // IDLE is the fallback from the first brain pass; TryToSniff waits for
    // NEAREST_ATTACKABLE from the 20-tick sensor.
    srv.tick_n(2);
    let mut waited = 0;
    while pose_of(&srv, eid) != pose::SNIFFING && waited < 200 {
        srv.tick();
        waited += 1;
    }
    assert_eq!(pose_of(&srv, eid), pose::SNIFFING, "TryToSniff sets SNIFFING");
    assert!(brain(&srv, eid).is_active(Activity::Sniff), "SNIFF is active while IS_SNIFFING");
    assert!(brain(&srv, eid).has_memory(MemoryModuleType::SniffCooldown));
    // SNIFFING_DURATION is 84 ticks; stop comes after that.
    srv.tick_n(90);
    assert_eq!(pose_of(&srv, eid), pose::STANDING, "Sniffing.stop clears SNIFFING");
    assert!(!brain(&srv, eid).has_memory(MemoryModuleType::IsSniffing));
    // The player's feet are at (-12.5, 201, 0.5): block cell (-13, 201, 0).
    let cell = BlockPos::new(-13, 201, 0);
    assert!(
        matches!(
            brain(&srv, eid).get(MemoryModuleType::DisturbanceLocation),
            Some(MemoryValue::BlockPos(p)) if *p == cell
        ),
        "the disturbance lands on the sniffed player's cell"
    );
    assert_eq!(
        warden::active_anger(&srv.server, eid),
        0,
        "beyond 6 blocks the sniff adds no anger"
    );
}
