//! `/ride` (RideCommand), `/rotate` (RotateCommand) and `/random`
//! (RandomCommand) through the server: mount and dismount with vanilla's refusals,
//! `Entity.forceSetRotation` for absolute and relative (`~`) rotations, `Entity.lookAt` for
//! `facing`, and the range, error and reset rules of `random`.

use beichen_testkit::{FakeClient, TestServer};

const MATE: &str = "RideMate";

/// The entity id of the first cow in the overworld.
fn cow_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| e.kind.type_name() == "minecraft:cow")
        .expect("a cow")
        .eid
}

#[test]
fn ride_mounts_and_dismounts_with_vanilla_refusals() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, MATE);
    srv.tp(MATE, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("summon minecraft:cow 3 201 0 {}");
    srv.cmd("summon minecraft:pig 5 201 0 {}");
    srv.tick_n(2);

    // `startRiding`: the pig is put on the cow.
    let out = srv.cmd("ride @e[type=pig,limit=1] mount @e[type=cow,limit=1]");
    assert!(out.contains("Pig started riding Cow"), "{out}");
    // `target.getVehicle() != null`: already riding.
    let out = srv.cmd("ride @e[type=pig,limit=1] mount @e[type=cow,limit=1]");
    assert!(out.contains("Pig is already riding Cow"), "{out}");
    // `vehicle.is(EntityTypes.PLAYER)`: players cannot be ridden.
    let out = srv.cmd("ride @e[type=cow,limit=1] mount RideMate");
    assert!(out.contains("Players can't be ridden"), "{out}");
    // `target.getSelfAndPassengers()` contains the vehicle: the pig is the cow's passenger.
    let out = srv.cmd("ride @e[type=cow,limit=1] mount @e[type=pig,limit=1]");
    assert!(out.contains("Can't mount entity on itself or any of its passengers"), "{out}");

    // `stopRiding`.
    let out = srv.cmd("ride @e[type=pig,limit=1] dismount");
    assert!(out.contains("Pig stopped riding Cow"), "{out}");
    let out = srv.cmd("ride @e[type=pig,limit=1] dismount");
    assert!(out.contains("Pig is not riding any vehicle"), "{out}");
}

#[test]
fn rotate_sets_absolute_and_relative_rotations_and_faces_a_position() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // `NoAI:1b` pins the cow: a live one walks between the feet read and the command, and the
    // facing assertions compute their expectation from the position they read.
    srv.cmd("summon minecraft:cow 3 201 0 {NoAI:1b}");
    srv.tick_n(2);
    let cow = cow_eid(&srv);

    // `rotate <target> <yRot> <xRot>`: absolute values.
    let out = srv.cmd("rotate @e[type=cow,limit=1] 90 10");
    assert!(out.contains("Rotated Cow"), "{out}");
    {
        let e = srv.server.entity_of(cow).expect("cow");
        assert_eq!((e.y_rot, e.x_rot), (90.0, 10.0));
    }

    // `~15 ~`: the source is the console (rotation 0, 0). A relative component is added to the
    // current rotation (`forceSetRotation` → `calculateAbsolute`): yaw 90 + ((0 + 15) − 90) = 15,
    // pitch 10 + (0 − 10) = 0.
    srv.cmd("rotate @e[type=cow,limit=1] ~15 ~");
    let e = srv.server.entity_of(cow).expect("cow");
    assert_eq!((e.y_rot, e.x_rot), (15.0, 0.0));

    // `rotate <target> facing <location>` (`LookAt.LookAtPosition`, RotateCommand) →
    // `Entity.lookAt(anchor, pos)` (Entity). The look-from point is
    // `anchor.apply(this)`, and `CommandSourceStack.getAnchor` is FEET for a console source
    // (CommandSourceStack), so the origin is the cow's `position()` — its FEET, not its
    // eyes. `Vec3Argument.vec3()` centre-corrects an absolute integer x/z by +0.5
    // (`WorldCoordinate`), so `3 202 5` is the point (3.5, 202, 5.5).
    let feet = srv.server.entity_of(cow).expect("cow").feet_pos();
    // The cow was summoned at the integer `3 201 0`; `/summon` takes
    // `Vec3Argument.vec3()`, so its feet are the centre-corrected
    // (3.5, 201, 0.5) (`WorldCoordinate`).
    assert_eq!((feet.x, feet.y, feet.z), (3.5, 201.0, 0.5), "the cow's feet are its position()");
    let pitch_to = |origin_y: f64, ty: f64| {
        let (xd, yd, zd) = (3.5 - feet.x, ty - origin_y, 5.5 - feet.z);
        let sd = (xd * xd + zd * zd).sqrt();
        (-(mc_ai::mth::atan2(yd, sd) * 57.2957763671875)) as f32
    };
    // Level with the feet: xRot = 0 exactly.
    srv.cmd("rotate @e[type=cow,limit=1] facing 3 201 5");
    let e = srv.server.entity_of(cow).expect("cow");
    assert!((e.x_rot - pitch_to(201.0, 201.0)).abs() < 0.01, "pitch to a level point: {}", e.x_rot);
    // One block above the feet. Measuring from the EYES (`anchored eyes`) instead would make the
    // pitch -2.86 rather than -10.26, so this separates the two origins.
    srv.cmd("rotate @e[type=cow,limit=1] facing 3 202 5");
    let e = srv.server.entity_of(cow).expect("cow");
    let want = pitch_to(201.0, 202.0);
    let eye_want = pitch_to(201.0 + 1.3, 202.0);
    assert!((e.x_rot - want).abs() < 0.01, "pitch from the feet: {} want {want}", e.x_rot);
    assert!((want - eye_want).abs() > 1.0, "the two origins must differ ({want} vs {eye_want})");
    // `execute anchored eyes` switches the origin to the eyes (`withAnchor`,
    // ExecuteCommand).
    srv.cmd("execute anchored eyes run rotate @e[type=cow,limit=1] facing 3 202 5");
    let e = srv.server.entity_of(cow).expect("cow");
    assert!((e.x_rot - eye_want).abs() < 0.01, "pitch from the eyes: {} want {eye_want}", e.x_rot);
}

#[test]
fn random_draws_in_range_and_named_sequences_reset_deterministically() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");

    // `Mth.randomBetweenInclusive` over the bounds, and the sample line.
    for _ in 0..20 {
        let out = srv.cmd("random value 1..6");
        let v: i64 = out.strip_prefix("Randomized value: ").expect(&out).trim().parse().expect(&out);
        assert!((1..=6).contains(&v), "{out}");
    }
    // `span == 0` and `span >= Integer.MAX_VALUE` are refused (RandomCommand).
    let out = srv.cmd("random value 5");
    assert!(out.contains("The range of the random value must be at least 1"), "{out}");
    // An open max is `Integer.MAX_VALUE` (span 2^31 - 1). A bare `..` is no range at all: it fails to parse with
    // `argument.range.empty` (`MinMaxBounds.Bounds.fromReader`, MinMaxBounds).
    let out = srv.cmd("random value 0..");
    assert!(out.contains("The range of the random value must be at most 2147483647"), "{out}");
    let out = srv.cmd("random value ..");
    assert!(out.contains("Expected value or range of values"), "{out}");
    // `roll` takes the same range and announces to the players (the console gets no line back).
    let out = srv.cmd("random roll 1..6");
    assert!(!out.contains("must be"), "{out}");

    // A named sequence: `reset` re-seeds it, so the same draw repeats (RandomSequences.reset).
    srv.cmd("random reset minecraft:dice 7");
    let first = srv.cmd("random value 1..1000000 minecraft:dice");
    srv.cmd("random reset minecraft:dice 7");
    let second = srv.cmd("random value 1..1000000 minecraft:dice");
    assert_eq!(first, second, "a reset sequence repeats its draws");

    // `reset *` clears every sequence and reports how many (RandomCommand).
    let out = srv.cmd("random reset *");
    assert!(out.contains("Reset 1 random sequence(s)"), "{out}");
}

#[test]
fn ride_mount_forces_second_passenger_on_horse_and_pig() {
    let mut srv = TestServer::with_profile_empty_world("vanilla", beichen_testkit::repo_profiles_dir()).expect("boot");
    srv.setup_platform();
    srv.tick_n(2);

    let camel = srv.summon_eid("minecraft:camel", 0.5, 201.0, 0.5, "{NoAI:1b}");
    let horse = srv.summon_eid("minecraft:horse", 4.5, 201.0, 0.5, "{NoAI:1b}");
    let pig = srv.summon_eid("minecraft:pig", 8.5, 201.0, 0.5, "{NoAI:1b}");

    let riders: Vec<i32> = (0..7)
        .map(|i| srv.summon_eid("minecraft:chicken", 12.5 + i as f64, 201.0, 0.5, "{NoAI:1b}"))
        .collect();
    let rider_uuid = |srv: &TestServer, eid: i32| {
        srv.server.entity_of(eid).expect("rider").uuid.to_string()
    };
    let vehicle_uuid = |srv: &TestServer, eid: i32| {
        srv.server.entity_of(eid).expect("vehicle").uuid.to_string()
    };

    for &r in &riders[0..3] {
        let out = srv.cmd(&format!("ride {} mount {}", rider_uuid(&srv, r), vehicle_uuid(&srv, camel)));
        assert!(out.contains("started riding"), "camel mount failed: {out}");
    }
    for &r in &riders[3..5] {
        let out = srv.cmd(&format!("ride {} mount {}", rider_uuid(&srv, r), vehicle_uuid(&srv, horse)));
        assert!(out.contains("started riding"), "horse mount failed: {out}");
    }
    for &r in &riders[5..7] {
        let out = srv.cmd(&format!("ride {} mount {}", rider_uuid(&srv, r), vehicle_uuid(&srv, pig)));
        assert!(out.contains("started riding"), "pig mount failed: {out}");
    }

    assert_eq!(srv.server.entity_of(camel).unwrap().passengers.len(), 3, "camel passengers");
    assert_eq!(srv.server.entity_of(horse).unwrap().passengers.len(), 2, "horse passengers");
    assert_eq!(srv.server.entity_of(pig).unwrap().passengers.len(), 2, "pig passengers");
}
