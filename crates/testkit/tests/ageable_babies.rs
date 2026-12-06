//! `AgeableMob.finalizeSpawn` (`AgeableMob`): a natural pack's
//! later members roll `nextFloat() <= babySpawnChance` and become babies
//! (`setAge(BABY_START_AGE)`), and the group counter grows by one either way.
//!
//! The draw is `level.getRandom()` — the shared level random — and only fires
//! once the group already has a member (`getGroupSize() > 0`), so the first
//! spawn of a pack is always an adult. Each AgeableMob subclass that installs
//! its own `AgeableMobGroupData` changes the chance; the ones that pass
//! `shouldSpawnBaby = false` never roll at all.

use beichen_server::gameplay::spawning::{finalize_spawn_for_reason, GroupData};
use beichen_testkit::TestServer;
use mc_data::math::BlockPos;

const N: &str = "AgeBot";

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, N);
    c.sync(&mut srv, 3);
    srv
}

/// Summon `kind` and finalize it as the Nth member of a pack (`group_size`),
/// returning its `age` afterwards.
fn finalize_with_group(srv: &mut TestServer, kind: &str, group_size: i32) -> i32 {
    let eid = srv.summon(kind, 3.5, 201.0, 3.5, "");
    let difficulty = beichen_server::gameplay::spawning::difficulty_instance(
        &srv.server,
        beichen_world::LevelId::OVERWORLD,
        BlockPos::new(3, 201, 3),
    );
    let group = GroupData {
        ageable_group_size: group_size,
        ..Default::default()
    };
    finalize_spawn_for_reason(&mut srv.server, eid, &difficulty, Some(group), "natural");
    match &srv.server.entity_of(eid).expect("the mob").data {
        beichen_player::entity::store::EntData::Mob(m) => m.age,
        _ => panic!("not a mob"),
    }
}

/// A standalone spawn (group size 0) never rolls, so it is always an adult —
/// vanilla's `getGroupSize() > 0` gate.
#[test]
fn the_first_member_of_a_pack_is_never_a_baby() {
    let mut srv = boot();
    for _ in 0..40 {
        let age = finalize_with_group(&mut srv, "minecraft:cow", 0);
        assert_eq!(age, 0, "group size 0 cannot roll a baby");
    }
}

/// A later member of a cow pack DOES roll. The chance is 5%, so across many
/// draws some must come out as babies (`age == -24000`) and some as adults.
#[test]
fn a_cow_pack_rolls_babies_at_five_percent() {
    let mut srv = boot();
    let mut babies = 0;
    let trials = 400;
    for _ in 0..trials {
        let age = finalize_with_group(&mut srv, "minecraft:cow", 1);
        assert!(
            age == 0 || age == -24000,
            "an ageable spawn is an adult or BABY_START_AGE (got {age})"
        );
        if age == -24000 {
            babies += 1;
        }
    }
    // 5% of 400 is 20; allow a wide band so the test is not flaky.
    assert!(
        (5..=45).contains(&babies),
        "about 5% of the pack should be babies (got {babies}/{trials})"
    );
}

/// `PolarBear` uses `new AgeableMobGroupData(1.0F)` (`PolarBear`), so
/// every later member of the pack is a baby.
#[test]
fn a_polar_bear_pack_is_all_babies() {
    let mut srv = boot();
    for _ in 0..12 {
        assert_eq!(
            finalize_with_group(&mut srv, "minecraft:polar_bear", 1),
            -24000,
            "chance 1.0 makes every pack member a baby"
        );
    }
}

/// `Parrot` passes `AgeableMobGroupData(false)` (`Parrot`), so the
/// roll never happens — every later member stays an adult.
#[test]
fn a_parrot_pack_never_rolls_a_baby() {
    let mut srv = boot();
    for _ in 0..40 {
        assert_eq!(
            finalize_with_group(&mut srv, "minecraft:parrot", 1),
            0,
            "shouldSpawnBaby = false means no roll"
        );
    }
}

/// The group counter grows by one per finalized spawn, baby or not
/// (`increaseGroupSizeByOne`, `AgeableMob`).
#[test]
fn the_group_counter_grows_either_way() {
    let mut srv = boot();
    let eid = srv.summon("minecraft:pig", 3.5, 201.0, 3.5, "");
    let difficulty = beichen_server::gameplay::spawning::difficulty_instance(
        &srv.server,
        beichen_world::LevelId::OVERWORLD,
        BlockPos::new(3, 201, 3),
    );
    let group = GroupData {
        ageable_group_size: 4,
        ..Default::default()
    };
    let out = finalize_spawn_for_reason(&mut srv.server, eid, &difficulty, Some(group), "natural")
        .expect("group data comes back");
    assert_eq!(
        out.ageable_group_size, 5,
        "the group grew from 4 to 5 whichever way the roll went"
    );
}
