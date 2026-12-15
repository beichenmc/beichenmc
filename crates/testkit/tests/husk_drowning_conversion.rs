//! Regression for the shared `ConversionTracker` counters on zombie/husk:
//! the drowning tracker (`Zombie.drowningTracker`, 600 affliction ticks then
//! 300 conversion ticks) and the powder-snow freezing tracker
//! (`Frostbite` conversion, 140 + 300) share the plain
//! `affliction_time`/`converting`/`conversion_time` counters in this port.
//! Each tracker must defer to the other while its own affliction holds:
//! `zombie::drowning_tick` skips its reset in powder snow, and
//! `frostbite::freezing_conversion_tick` must skip its reset while the
//! zombie's eye is in water. Before the reciprocal guard, the freezing
//! tick (dispatched right after the drowning tick in `post_travel`)
//! reset the counters to `-1` every tick, so a submerged husk's
//! affliction never accumulated and it never converted to a zombie
//! (`hunt40/husk_equipment`).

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

/// `(affliction_time, converting, conversion_time)` of the mob at `eid`.
fn counters(srv: &TestServer, eid: i32) -> (i32, bool, i32) {
    let e = srv.server.entity_of(eid).expect("mob");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    (mob.affliction_time, mob.converting, mob.conversion_time)
}

fn set_affliction(srv: &mut TestServer, eid: i32, affliction: i32) {
    if let Some(e) = srv.server.entity_of_mut(eid)
        && let EntData::Mob(mob) = &mut e.data
    {
        mob.affliction_time = affliction;
        mob.converting = false;
        mob.conversion_time = -1;
    }
}

/// One tick in `post_travel` dispatch order (`core/tick.rs`): the drowning
/// tracker first, then the powder-snow freezing tracker.
fn tick_trackers(srv: &mut TestServer, eid: i32) {
    zombie::drowning_tick(&mut srv.server, eid);
    frostbite::freezing_conversion_tick(&mut srv.server, eid);
}

/// A husk submerged in water (the `hunt40/husk_equipment` tank) keeps its
/// drowning progress: the freezing tracker must not reset the shared
/// counters while the eye is in water.
#[test]
fn husk_in_water_keeps_drowning_progress_past_the_freezing_tracker() {
    let mut srv = boot();
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:stone");
    srv.cmd("fill -2 202 -2 2 205 2 minecraft:stone");
    srv.cmd("fill -1 202 -1 1 204 1 minecraft:water");
    // `{}` summon: no finalizeSpawn baby/equipment rolls to pin down.
    let husk = srv.summon_plain("minecraft:husk", 0.5, 202.0, 0.5);

    // Below the 600-tick affliction threshold the counter advances by one
    // per tick instead of being reset to -1 by the freezing tracker.
    set_affliction(&mut srv, husk, 10);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        counters(&srv, husk),
        (11, false, -1),
        "one submerged tick advances the drowning affliction counter"
    );

    // Crossing the threshold starts the conversion phase...
    set_affliction(&mut srv, husk, zombie::DROWNING_AFFLICTION_TICKS - 1);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        counters(&srv, husk),
        (zombie::DROWNING_AFFLICTION_TICKS, true, zombie::DROWNING_CONVERSION_TICKS),
        "the tick that reaches 600 affliction ticks starts converting"
    );

    // ...and the countdown then runs down instead of being reset.
    tick_trackers(&mut srv, husk);
    assert_eq!(
        counters(&srv, husk),
        (zombie::DROWNING_AFFLICTION_TICKS, true, zombie::DROWNING_CONVERSION_TICKS - 1),
        "the conversion countdown survives the freezing tracker"
    );
}

/// The mirror image: a husk standing in powder snow keeps its freezing
/// progress — the drowning tick skips its reset there (the pre-existing
/// guard), so the pair of trackers never starve each other.
#[test]
fn husk_in_powder_snow_keeps_freezing_progress_past_the_drowning_tracker() {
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

    set_affliction(&mut srv, husk, 10);
    tick_trackers(&mut srv, husk);
    assert_eq!(
        counters(&srv, husk),
        (11, false, -1),
        "one powder-snow tick advances the freezing affliction counter"
    );
}
