//! Villager bed claiming + sleeping (`AcquirePoi(HOME)`,
//! `VillagerGoalPackages`; `SleepInBed`;
//! `WakeUp`) and the bell hiding reaction
//! (`ReactToBell` → `Activity.HIDE`, `SetHiddenState`,
//! `LocateHidingPlace`).

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_ai::brain::{Activity, MemoryModuleType, MemoryValue};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::TextContent;

const N: &str = "Vill";

fn villager_eid(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:villager"))
        .map(|e| e.eid)
        .expect("villager live")
}

fn villager_state(srv: &TestServer, eid: i32) -> (Option<(i32, i32, i32)>, bool, i64, i64) {
    let e = srv.server.entity_of(eid).expect("villager entity");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager {
        home,
        sleeping,
        last_slept,
        last_woken,
        ..
    } = &mob.variant
    else {
        panic!("not a villager")
    };
    (*home, *sleeping, *last_slept, *last_woken)
}

fn villager_activity(srv: &TestServer, eid: i32) -> Option<Activity> {
    let e = srv.server.entity_of(eid).expect("villager entity");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob.ai
        .brain
        .as_ref()
        .and_then(|b| b.get_active_non_core_activity())
}

fn villager_pois(
    srv: &TestServer,
    eid: i32,
) -> (Option<(i32, i32, i32)>, Option<(i32, i32, i32)>) {
    let e = srv.server.entity_of(eid).expect("villager entity");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager {
        home,
        meeting_point,
        ..
    } = &mob.variant
    else {
        panic!("not a villager")
    };
    (*home, *meeting_point)
}

fn villager_memory(srv: &TestServer, eid: i32, mem: MemoryModuleType) -> Option<MemoryValue> {
    let e = srv.server.entity_of(eid).expect("villager entity");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    mob.ai.brain.as_ref().and_then(|b| b.get(mem)).cloned()
}

/// Local `tick_until` over the `&TestServer` helpers above.
fn tick_until(
    srv: &mut TestServer,
    label: &str,
    max_ticks: u32,
    pred: impl Fn(&TestServer) -> bool,
) {
    for _ in 0..max_ticks {
        if pred(srv) {
            return;
        }
        srv.tick();
    }
    assert!(pred(srv), "timed out waiting for {label} ({max_ticks} ticks)");
}

fn distance_to(srv: &TestServer, eid: i32, pos: BlockPos) -> f64 {
    let e = srv.server.entity_of(eid).expect("entity");
    let dx = e.pos.x - (pos.x as f64 + 0.5);
    let dz = e.pos.z - (pos.z as f64 + 0.5);
    (dx * dx + dz * dz).sqrt()
}

#[test]
fn villager_claims_a_bed_and_sleeps_at_night() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A bed three blocks away (head half = the `minecraft:home` POI,
    // `PoiTypes` bed mapping).
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 3 201 -1 minecraft:red_bed[part=foot,facing=south]");
    srv.cmd("summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    // Daytime first: the villager claims the bed (AcquirePoi(HOME) is a CORE
    // activity, always running) but must not sleep.
    srv.cmd("time set 6000");
    srv.tick_n(40);
    let eid = villager_eid(&srv);
    let (home, sleeping, ..) = villager_state(&srv, eid);
    assert_eq!(home, Some((3, 201, 0)), "the bed head is claimed as HOME");
    assert!(!sleeping, "a villager must not sleep during the work hours");

    // Night: the schedule switches to REST (`villager_schedule.json` rest at
    // 12000) and `SleepInBed` starts.
    srv.cmd("time set 13000");
    srv.tick_n(200);
    let (home, sleeping, last_slept, _) = villager_state(&srv, eid);
    assert_eq!(home, Some((3, 201, 0)));
    assert!(sleeping, "the villager must sleep in its claimed bed at night");
    assert!(last_slept > 0, "LAST_SLEPT is stamped on startSleeping");
    let bed = srv.block_name(BlockPos::new(3, 201, 0));
    assert_eq!(bed, "minecraft:red_bed");
    let state = srv.server.overworld().world.block_state(BlockPos::new(3, 201, 0));
    assert_eq!(
        beichen_world::blocks::prop(state, "occupied"),
        Some("true"),
        "startSleeping marks the bed occupied"
    );

    // Morning: the schedule leaves REST, `WakeUp` stops the sleep and the bed
    // is released.
    srv.cmd("time set 6000");
    srv.tick_n(60);
    let (_, sleeping, _, last_woken) = villager_state(&srv, eid);
    assert!(!sleeping, "the villager wakes when REST is no longer active");
    assert!(last_woken > 0, "stopSleeping stamps LAST_WOKEN");
    let state = srv.server.overworld().world.block_state(BlockPos::new(3, 201, 0));
    assert_ne!(
        beichen_world::blocks::prop(state, "occupied"),
        Some("true"),
        "stopSleeping releases the bed"
    );
}

/// `ReactToBell` (`ReactToBell`): a bell ring with no raid nearby
/// activates `Activity.HIDE`; `SetHiddenState`/`LocateHidingPlace` then take
/// the villager to its claimed bed (the HOME POI).
#[test]
fn villagers_hide_when_a_bell_rings() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // A bell (the `minecraft:meeting` POI) and a bed ten blocks off (the
    // `minecraft:home` POI): far enough that the hiding walk is visible.
    let bell = BlockPos::new(6, 201, 0);
    let bed = BlockPos::new(8, 201, 6);
    srv.cmd("setblock 6 201 0 minecraft:bell");
    srv.cmd("setblock 8 201 6 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 8 201 5 minecraft:red_bed[part=foot,facing=south]");
    srv.cmd("summon minecraft:villager -8 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    srv.cmd("time set 1000");
    srv.tick_n(5);
    let eid = villager_eid(&srv);
    // `AcquirePoi` claims the bell and the bed on its throttled scans.
    tick_until(&mut srv, "the bed and bell claims", 200, |s| {
        villager_pois(s, eid) == (Some((bed.x, bed.y, bed.z)), Some((bell.x, bell.y, bell.z)))
    });
    assert_ne!(
        villager_activity(&srv, eid),
        Some(Activity::Hide),
        "the villager does not hide before a bell rings"
    );

    // Ring it: the player right-clicks the bell's north side with an empty hand.
    // `BellBlock.onHit` rings only on a proper hit (`BellBlock`): a
    // floor bell facing north takes a horizontal Z-axis hit with cursor y <= 0.8124,
    // so a click from above does not ring. The player stands by the bell; the
    // villager hears it from fourteen blocks away (32-block radius).
    srv.tp(N, 4.5, 201.0, 0.5);
    c.sync(&mut srv, 2);
    c.place_at(&mut srv, bell, beichen_world::blocks::dir::NORTH, mc_data::math::Vec3 { x: 0.5, y: 0.5, z: 0.0 });
    tick_until(&mut srv, "the HIDE activity", 60, |s| {
        villager_activity(s, eid) == Some(Activity::Hide)
    });

    // `LocateHidingPlace(32, 0.625, 2)`: the claimed bed becomes the hiding
    // place and the villager walks to it.
    tick_until(&mut srv, "the hiding place", 200, |s| {
        matches!(
            villager_memory(s, eid, MemoryModuleType::HidingPlace),
            Some(MemoryValue::BlockPos(p)) if p == bed
        )
    });
    let start = distance_to(&srv, eid, bed);
    srv.tick_n(120);
    let end = distance_to(&srv, eid, bed);
    assert!(
        end < start - 2.0,
        "the villager walks to its hiding place ({start:.1} -> {end:.1})"
    );
}

/// Bed-occupied overlays the client received (`block.minecraft.bed.occupied`).
fn occupied_overlays(c: &FakeClient) -> usize {
    c.all::<up::SetActionBarText>()
        .iter()
        .filter(|p| matches!(&p.text.content, TextContent::Translatable { key, .. } if key.as_str() == "block.minecraft.bed.occupied"))
        .count()
}

/// `BedBlock.kickVillagerOutOfBed` (`BedBlock`): a click on a bed a
/// villager sleeps in wakes that villager (`Villager.stopSleeping`, `LAST_WOKEN`) and
/// releases the bed. The player is not put in it and no "occupied" overlay fires.
/// The freed bed then takes the next click; the wake cooldown keeps the villager off it.
#[test]
fn clicking_an_occupied_bed_kicks_the_sleeping_villager_out() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 3 201 -1 minecraft:red_bed[part=foot,facing=south]");
    srv.cmd("summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    srv.cmd("time set 6000");
    srv.tick_n(40);
    let eid = villager_eid(&srv);
    srv.cmd("time set 13000");
    srv.tick_n(200);
    assert!(villager_state(&srv, eid).1, "fixture: the villager sleeps in its bed");

    let head = BlockPos::new(3, 201, 0);
    c.place(&mut srv, head, 1);
    c.sync(&mut srv, 2);
    let (_, sleeping, _, last_woken) = villager_state(&srv, eid);
    assert!(!sleeping, "the click kicks the sleeping villager out");
    assert!(last_woken > 0, "Villager.stopSleeping stamps LAST_WOKEN");
    let state = srv.server.overworld().world.block_state(head);
    assert_eq!(beichen_world::blocks::prop(state, "occupied"), Some("false"), "stopSleeping releases the bed");
    assert_eq!(srv.player(N).sleeping_pos, None, "the kick does not put the player in the bed");
    assert_eq!(occupied_overlays(&c), 0, "no occupied overlay when a villager was kicked");

    // The freed bed takes the next click; the wake cooldown keeps the villager off it.
    c.place(&mut srv, head, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(head), "the released bed is free for the player");
}

/// `BedBlock`: an occupied bed with no sleeping villager to kick
/// overlays `block.minecraft.bed.occupied` and starts no sleep.
#[test]
fn an_occupied_bed_with_no_sleeper_overlays_occupied() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=head,facing=south,occupied=true]");
    // Both halves carry OCCUPIED: placing the foot updates the head's shape from its partner side, and
    // `AbstractBedBlock.updateShape` (`AbstractBedBlock`) copies the foot's OCCUPIED onto the head.
    srv.cmd("setblock 3 201 -1 minecraft:red_bed[part=foot,facing=south,occupied=true]");
    srv.cmd("time set 13000");
    srv.tick_n(2);
    c.place(&mut srv, BlockPos::new(3, 201, 0), 1);
    c.sync(&mut srv, 2);
    assert_eq!(occupied_overlays(&c), 1, "an empty occupied bed overlays occupied");
    assert_eq!(srv.player(N).sleeping_pos, None, "no sleep starts in an occupied bed");
}

/// Sleeping and waking a villager pushes `DATA_POSE` (`SLEEPING` -> `STANDING`) and
/// `DATA_SLEEPING_POS_ID` (`Some(bed)` -> `None`) so tracking clients never keep a woken
/// villager lying flat on the ground.
#[test]
fn villager_sleep_and_wake_pushes_pose_and_sleeping_pos_metadata() {
    use mc_protocol::metadata::EntityDataValue;
    use mc_protocol::packets::play_clientbound_world as wp;

    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("setblock 3 201 0 minecraft:red_bed[part=head,facing=south]");
    srv.cmd("setblock 3 201 -1 minecraft:red_bed[part=foot,facing=south]");
    srv.cmd("summon minecraft:villager 2 201 0 {VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}");
    srv.cmd("time set 6000");
    srv.tick_n(40);
    c.sync(&mut srv, 2);
    let eid = villager_eid(&srv);
    c.clear_journal();

    // Nightfall: villager enters the bed -> client must receive SLEEPING pose and bed pos.
    srv.cmd("time set 13000");
    srv.tick_n(200);
    c.sync(&mut srv, 4);
    assert!(villager_state(&srv, eid).1, "fixture: villager is sleeping");

    let head = BlockPos::new(3, 201, 0);
    let sleep_packets: Vec<_> = c
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|p| p.id == eid)
        .collect();
    assert!(
        sleep_packets.iter().any(|p| p.items.iter().any(|it| it.index == 6 && matches!(it.value, EntityDataValue::Pose(beichen_player::pose::SLEEPING)))),
        "entering bed must push Pose::SLEEPING"
    );
    assert!(
        sleep_packets.iter().any(|p| p.items.iter().any(|it| it.index == beichen_player::meta::SLEEPING_POS && matches!(it.value, EntityDataValue::OptionalBlockPos(Some(bp)) if bp == head))),
        "entering bed must push SLEEPING_POS = Some(bed)"
    );

    // Kicking the villager out of bed must push STANDING pose and clear SLEEPING_POS.
    c.clear_journal();
    c.place(&mut srv, head, 1);
    c.sync(&mut srv, 4);
    assert!(!villager_state(&srv, eid).1, "villager woke up");
    let wake_packets: Vec<_> = c
        .all::<wp::SetEntityData>()
        .into_iter()
        .filter(|p| p.id == eid)
        .collect();
    assert!(
        wake_packets.iter().any(|p| p.items.iter().any(|it| it.index == 6 && matches!(it.value, EntityDataValue::Pose(beichen_player::pose::STANDING)))),
        "waking villager must push Pose::STANDING"
    );
    assert!(
        wake_packets.iter().any(|p| p.items.iter().any(|it| it.index == beichen_player::meta::SLEEPING_POS && matches!(it.value, EntityDataValue::OptionalBlockPos(None)))),
        "waking villager must push SLEEPING_POS = None"
    );
}

