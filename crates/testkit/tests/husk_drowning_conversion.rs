//! Regression coverage for the independent zombie/husk conversion trackers:
//! the drowning tracker (`Zombie.drowningTracker`, 600 affliction ticks then
//! 300 conversion ticks) uses `InWaterTime`/`DrownedConversionTime`, while the
//! 26.4 powder-snow frostbite tracker (140 + 300) uses
//! `FreezingTime`/`FrostbiteConversionTime`. Crossing between water, powder
//! snow, and dry land must reset only the tracker whose affliction no longer
//! holds; neither tracker may starve or overwrite the other.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::{frostbite, zombie};
use beichen_testkit::TestServer;

fn boot() -> TestServer {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("gamerule spawn_mobs false");
    srv.tick_n(2);
    srv
}

/// Drowning `(affliction_time, converting, conversion_time)` of the mob at `eid`.
fn drowning_counters(srv: &TestServer, eid: i32) -> (i32, bool, i32) {
    let e = srv.server.entity_of(eid).expect("mob");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    (mob.affliction_time, mob.converting, mob.conversion_time)
}

/// Powder-snow `(affliction_time, converting, conversion_time)` of the mob at `eid`.
fn frostbite_counters(srv: &TestServer, eid: i32) -> (i32, bool, i32) {
    let e = srv.server.entity_of(eid).expect("mob");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    (
        mob.frostbite_affliction_time,
        mob.frostbite_converting,
        mob.frostbite_conversion_time,
    )
}

fn set_mixed_affliction(srv: &mut TestServer, eid: i32, drowning: i32, freezing: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.affliction_time = drowning;
        mob.converting = false;
        mob.conversion_time = -1;
        mob.frostbite_affliction_time = freezing;
        mob.frostbite_converting = false;
        mob.frostbite_conversion_time = -1;
    }
}

/// One tick in `post_travel` dispatch order (`core/tick.rs`): the drowning
/// tracker first, then the powder-snow freezing tracker.
fn tick_trackers(srv: &mut TestServer, eid: i32) {
    zombie::drowning_tick(&mut srv.server, eid);
    frostbite::freezing_conversion_tick(&mut srv.server, eid);
}

/// A husk submerged in water (the `hunt40/husk_equipment` tank) keeps its
/// drowning progress while any powder-snow progress is reset independently.
#[test]
fn husk_in_water_advances_drowning_and_clears_frostbite_progress() {
    let mut srv = boot();
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:stone");
    srv.cmd("fill -2 202 -2 2 205 2 minecraft:stone");
    srv.cmd("fill -1 202 -1 1 204 1 minecraft:water");
    // `{}` summon: no finalizeSpawn baby/equipment rolls to pin down.
    let husk = srv.summon_plain("minecraft:husk", 0.5, 202.0, 0.5);

    // Mixed pre-existing progress is the regression case: one submerged tick
    // advances only the drowning affliction counter.
    set_mixed_affliction(&mut srv, husk, 10, 10);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        drowning_counters(&srv, husk),
        (11, false, -1),
        "one submerged tick advances the drowning affliction counter"
    );
    assert_eq!(
        frostbite_counters(&srv, husk),
        (-1, false, -1),
        "the frostbite tracker resets without touching drowning progress"
    );

    // Crossing the threshold starts the conversion phase...
    set_mixed_affliction(&mut srv, husk, zombie::DROWNING_AFFLICTION_TICKS - 1, 10);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        drowning_counters(&srv, husk),
        (zombie::DROWNING_AFFLICTION_TICKS, true, zombie::DROWNING_CONVERSION_TICKS),
        "the tick that reaches 600 affliction ticks starts converting"
    );

    // ...and the countdown then runs down instead of being reset.
    tick_trackers(&mut srv, husk);
    assert_eq!(
        drowning_counters(&srv, husk),
        (zombie::DROWNING_AFFLICTION_TICKS, true, zombie::DROWNING_CONVERSION_TICKS - 1),
        "the conversion countdown survives the frostbite tracker"
    );
    assert_eq!(
        frostbite_counters(&srv, husk),
        (-1, false, -1),
        "the inactive tracker stays reset"
    );
}

/// The mirror image: a husk standing in powder snow keeps its frostbite
/// progress while the drowning tracker performs its dry-land reset.
#[test]
fn husk_in_powder_snow_advances_frostbite_and_clears_drowning_progress() {
    let mut srv = boot();
    srv.cmd("fill 8 201 -2 12 201 2 minecraft:stone");
    srv.cmd("fill 9 202 -1 11 204 1 minecraft:powder_snow");
    let husk = srv.summon_plain("minecraft:husk", 10.5, 202.0, 0.5);
    // `is_in_powder_snow` is written by `PowderSnowBlock.entityInside`
    // during travel; no server tick runs here, so set the flag the
    // travel pass would have written for a body inside the powder snow.
    if let Some(e) = srv.server.entity_of_mut(husk) {
        e.is_in_powder_snow = true;
    }

    set_mixed_affliction(&mut srv, husk, 10, 10);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        drowning_counters(&srv, husk),
        (-1, false, -1),
        "the eye leaving water resets only the drowning tracker"
    );
    assert_eq!(
        frostbite_counters(&srv, husk),
        (11, false, -1),
        "one powder-snow tick advances the frostbite affliction counter"
    );

    set_mixed_affliction(&mut srv, husk, 10, frostbite::FREEZING_AFFLICTION_TICKS - 1);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        frostbite_counters(&srv, husk),
        (frostbite::FREEZING_AFFLICTION_TICKS, true, frostbite::FREEZING_CONVERSION_TICKS),
        "the tick that reaches 140 affliction ticks starts converting"
    );
    tick_trackers(&mut srv, husk);
    assert_eq!(
        frostbite_counters(&srv, husk),
        (frostbite::FREEZING_AFFLICTION_TICKS, true, frostbite::FREEZING_CONVERSION_TICKS - 1),
        "the conversion countdown survives the drowning tracker"
    );
    assert_eq!(
        drowning_counters(&srv, husk),
        (-1, false, -1),
        "the inactive tracker stays reset"
    );
}

/// The inherited zombie-villager dry-land reset must not overwrite either
/// the independent frostbite tracker or the separate villager-curing timer.
#[test]
fn zombie_villager_dry_land_reset_preserves_curing_and_frostbite_state() {
    let mut srv = boot();
    let zv = srv.summon_plain("minecraft:zombie_villager", -5.5, 201.0, -5.5);
    if let Some(e) = srv.server.entity_of_mut(zv)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.affliction_time = 72;
        mob.converting = true;
        mob.conversion_time = 44;
        mob.frostbite_affliction_time = 33;
        if let MobVariant::ZombieVillager { conversion_time, .. } = &mut mob.variant {
            *conversion_time = 777;
        }
    }

    zombie::drowning_tick(&mut srv.server, zv);

    assert_eq!(
        drowning_counters(&srv, zv),
        (-1, false, -1),
        "the inherited dry-land reset still clears the drowning tracker"
    );
    assert_eq!(
        frostbite_counters(&srv, zv),
        (33, false, -1),
        "the drowning reset does not clobber independent frostbite progress"
    );
    let e = srv.server.entity_of(zv).expect("zombie villager");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::ZombieVillager { conversion_time, .. } = &mob.variant else {
        panic!("not a zombie villager")
    };
    assert_eq!(*conversion_time, 777, "the villager curing countdown is separate");
}
