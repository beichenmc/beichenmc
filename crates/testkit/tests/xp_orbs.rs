//! XP orbs: `ExperienceOrb`'s value split, the merge and pickup rules, and the
//! `takeXpDelay` cadence (`ExperienceOrb`).
//!
//! - `ExperienceOrb.award` splits a lump into orbs of at most
//!   `splitAmount(value)` (`ExperienceOrb`).
//! - `scanForMerges` every 20 ticks merges same-value orbs inside a 0.5
//!   inflation (`ExperienceOrb`).
//! - `playerTouch` respects `takeXpDelay = 2`, so a player
//!   absorbs at most one orb per two ticks.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};

const N: &str = "Orbs";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Live XP-orb values on the ground.
fn orb_values(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Orb { value, .. } => Some(*value),
            _ => None,
        })
        .collect()
}

/// `ExperienceOrb.award` splits a lump by `getExperienceValue`
/// (`ExperienceOrb`): the largest threshold not above the rest
/// wins, so 100 becomes 73 + 17 + 7 + 3 — four orbs, not one 100. Asserted
/// through the public spawn seam, which is what every drop path
/// (`Block.popExperience`, mob rewards) calls.
#[test]
fn a_lump_of_xp_splits_into_bounded_orbs() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 100);
    srv.tick_n(1);
    let mut values = orb_values(&srv);
    values.sort_unstable();
    assert_eq!(
        values,
        vec![3, 7, 17, 73],
        "100 splits as 73 + 17 + 7 + 3 (getExperienceValue's thresholds)"
    );
}

/// The thresholds themselves: `getExperienceValue` returns the largest of
/// 2477/1237/617/307/149/73/37/17/7/3/1 that fits.
#[test]
fn the_orb_value_thresholds_are_vanilla() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    // 37 is exactly one orb of 37; 36 splits into 17 + 17 + 1 + 1.
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 37);
    srv.tick_n(1);
    assert_eq!(orb_values(&srv), vec![37], "37 is a single orb");
}

/// `new ExperienceOrb(level, pos, ZERO, value)` (fishing `FishingHook`, breeding `Animal`, villager and
/// wandering-trader trades `Villager`, `WanderingTrader`) makes one orb of exactly that value; only
/// `ExperienceOrb.award` splits a lump.
#[test]
fn a_direct_orb_keeps_its_value() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    beichen_server::gameplay::entities::spawn_experience_orb_raw(&mut srv.server, level, pos, 5);
    srv.tick_n(1);
    assert_eq!(orb_values(&srv), vec![5], "a direct orb of 5 is one orb");
}

/// `ExperienceOrb.award` of 5 splits by `getExperienceValue`: 3, then 1 and 1 (`ExperienceOrb`). A piece may
/// merge into the other 1 (`tryMergeToExisting`, 1 in 40), so the check is the shape, not the count.
#[test]
fn an_award_of_five_is_split_not_one_orb_of_five() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 5);
    srv.tick_n(1);
    let values = orb_values(&srv);
    assert!(!values.contains(&5), "5 is split: {values:?}");
    assert!(values.contains(&3), "the 3 piece: {values:?}");
    assert!(values.iter().all(|v| *v == 1 || *v == 3), "only 1 and 3 pieces: {values:?}");
}

/// `ExperienceOrb.award` folds a piece into an orb of the same value whose id lane matches (`tryMergeToExisting`,
/// `ExperienceOrb`, 1 in 40 per piece). Two hundred awards of 1 at one spot must therefore leave fewer
/// than two hundred orbs; the orb constructor alone (no merge) leaves exactly two hundred.
#[test]
fn awards_at_one_spot_fold_into_same_value_orbs() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    for _ in 0..200 {
        beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 1);
    }
    let orbs = orb_values(&srv).len();
    assert!(orbs < 200, "same-value awards must merge: {orbs} orbs");
}

/// `playerTouch` (`ExperienceOrb`): `takeXpDelay` is 2, so one
/// orb is absorbed and the player's total rises; the orb is discarded.
#[test]
fn a_touched_orb_is_absorbed_and_removed() {
    let (mut srv, _c) = boot();
    // An orb on the player's own tile: it merges into the pickup radius and
    // the next ticks absorb it.
    let level = srv.server.player_level(srv.eid(N));
    let pos = srv.player(N).pos;
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos, 7);
    let before = srv.player(N).xp_total;
    srv.tick_n(60);
    let after = srv.player(N).xp_total;
    assert!(
        after > before,
        "the player absorbs the orbs it stands in ({before} -> {after})"
    );
    assert!(orb_values(&srv).is_empty(), "the absorbed orb is discarded");
}

/// Live XP orbs as `(value, count)`.
fn orb_stacks(srv: &TestServer) -> Vec<(i32, i32)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some((*value, *count)),
            _ => None,
        })
        .collect()
}

/// Merging: two orbs of the same value inside the 0.5 inflation become one
/// (`scanForMerges`, `ExperienceOrb`); orbs of different values
/// do not merge (`canMerge` requires equal `getValue()`).
///
/// Vanilla's `merge` adds `count`, NOT `value`: the survivor keeps
/// its `DATA_VALUE` and pays it once per pickup (`playerTouch`'s `count--`,
/// ). So two value-7 orbs become one orb of `value` 7 with `count` 2,
/// worth 14 to the player — never a single orb of value 14.
#[test]
fn orbs_of_equal_value_merge_into_one_counted_orb() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    // Far from the player so the pickup radius cannot eat them first.
    let pos = mc_data::math::Vec3::new(20.0, 210.0, 0.0);
    // `canMerge` (`ExperienceOrb`) also requires the id lane
    // `(orb.getId() - this.getId()) % 40 == 0`, so two orbs summoned back to
    // back (consecutive ids) never merge in vanilla. Two value-7 orbs 40 ids
    // apart do; the 39 filler orbs (value 5, consecutive ids) model exactly
    // that gap and must stay unmerged among themselves.
    beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, pos, 7,
    );
    for _ in 0..39 {
        beichen_server::gameplay::entities::spawn_experience_orb_raw(
            &mut srv.server, level, pos, 5,
        );
    }
    beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, pos, 7,
    );
    srv.tick_n(25);
    let stacks = orb_stacks(&srv);
    assert!(
        stacks.iter().any(|(v, c)| *v == 7 && *c == 2),
        "two value-7 orbs merge into one orb of value 7 with count 2 ({stacks:?})"
    );
    assert!(
        stacks.iter().all(|(v, _)| *v != 14),
        "a merge never sums values into DATA_VALUE ({stacks:?})"
    );
    assert!(
        stacks.iter().filter(|(v, _)| *v == 5).count() == 39,
        "a different value never merges ({stacks:?})"
    );
    assert_eq!(
        stacks.iter().map(|(v, c)| v * c).sum::<i32>(),
        7 + 7 + 39 * 5,
        "the merge conserves the total worth ({stacks:?})"
    );
}

/// `playerTouch` spends ONE count per pickup (`ExperienceOrb`):
/// a merged orb of `value` 7 `count` 2 pays 7 twice and only then disappears.
#[test]
fn a_merged_orb_pays_one_value_per_pickup() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = srv.player(N).pos;
    // A `count` 2 orb on the player's tile: pickup is gated by `takeXpDelay`
    // = 2, so the two payments are two ticks apart at least.
    let eid = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, pos, 7,
    );
    if let Some(e) = srv.server.entity_of_mut(eid)
        && let EntData::Orb { count, .. } = &mut e.data
    {
        *count = 2;
    }
    let before = srv.player(N).xp_total;
    srv.tick_n(10);
    let gained = srv.player(N).xp_total - before;
    assert_eq!(gained, 14, "value 7 x count 2 pays out 14 xp");
    assert!(
        srv.server
            .overworld()
            .entities
            .iter()
            .all(|e| !matches!(e.data, EntData::Orb { .. })),
        "the orb is gone once its count reaches 0"
    );
}

// Reset only kinematics so each frame starts at the given feet point; keep the follow cache.
fn orb_frame(srv: &mut TestServer, eid: i32, feet: mc_data::math::Vec3) -> mc_data::math::Vec3 {
    let orb = srv.server.entity_of_mut(eid).expect("orb");
    orb.pos = orb.feet_to_center(feet);
    orb.vel = mc_data::math::Vec3::ZERO;
    orb.no_gravity = true;
    srv.tick_n(1);
    srv.server.entity_of(eid).expect("orb after tick").vel
}

#[test]
fn orb_keeps_its_player_when_another_moves_closer() {
    use mc_data::math::Vec3;
    let (mut srv, _first) = boot();
    let mut second = FakeClient::connect(&mut srv, "Second");
    second.sync(&mut srv, 8);
    srv.tp(N, -5.0, 201.0, 0.0);
    srv.tp("Second", 7.0, 201.0, 0.0);
    let level = srv.server.player_level(srv.eid(N));
    let feet = Vec3::new(0.0, 201.0, 0.0);
    let eid = beichen_server::gameplay::entities::spawn_experience_orb_raw(&mut srv.server, level, feet, 1);
    assert!(orb_frame(&mut srv, eid, feet).x < 0.0);
    srv.tp("Second", 3.0, 201.0, 0.0);
    assert!(orb_frame(&mut srv, eid, feet).x < 0.0, "a nearer player does not replace a valid cache");
    srv.tp(N, -8.0, 201.0, 0.0);
    assert!(orb_frame(&mut srv, eid, feet).x < 0.0, "the cache keeps a player at exactly 8 blocks");
    srv.tp(N, -8.125, 201.0, 0.0);
    assert!(orb_frame(&mut srv, eid, feet).x > 0.0, "an out-of-range cache is refreshed on the next tick");
}

#[test]
fn orb_tie_goes_to_first_player_in_level_order() {
    use mc_data::math::Vec3;
    let (mut srv, _first) = boot();
    let mut second = FakeClient::connect(&mut srv, "Second");
    second.sync(&mut srv, 8);
    let level = srv.server.player_level(srv.eid(N));
    let feet = Vec3::new(0.0, 201.0, 0.0);
    // Both feet are five blocks away, across the spatial cell boundary at x=0. Measuring the
    // midpoint (the old port) would instead prefer Second, regardless of player-map ordering.
    srv.tp(N, -3.0, 205.0, 0.0);
    srv.tp("Second", 5.0, 201.0, 0.0);
    let eid = beichen_server::gameplay::entities::spawn_experience_orb_raw(&mut srv.server, level, feet, 1);
    assert!(orb_frame(&mut srv, eid, feet).x < 0.0);
}

#[test]
fn orb_cannot_acquire_a_player_at_exactly_eight_blocks() {
    use mc_data::math::Vec3;
    let (mut srv, _client) = boot();
    srv.tp(N, 0.0, 201.0, 0.0);
    let level = srv.server.player_level(srv.eid(N));
    let feet = Vec3::new(0.0, 209.0, 0.0);
    let eid = beichen_server::gameplay::entities::spawn_experience_orb_raw(&mut srv.server, level, feet, 1);
    assert_eq!(orb_frame(&mut srv, eid, feet).y, 0.0);
    srv.tp(N, 0.0, 201.125, 0.0);
    assert!(orb_frame(&mut srv, eid, feet).y < 0.0, "just inside the radius acquires immediately");
}

#[test]
fn orb_rejects_the_nearest_dead_player_but_skips_spectators() {
    use mc_data::math::Vec3;
    let (mut srv, _first) = boot();
    let mut second = FakeClient::connect(&mut srv, "Second");
    second.sync(&mut srv, 8);
    let level = srv.server.player_level(srv.eid(N));
    let feet = Vec3::new(0.0, 201.0, 0.0);
    srv.tp(N, -3.0, 201.0, 0.0);
    srv.tp("Second", 5.0, 201.0, 0.0);
    srv.player_mut(N).dead = true;
    let eid = beichen_server::gameplay::entities::spawn_experience_orb_raw(&mut srv.server, level, feet, 1);
    // EntityGetter skips spectators, not the dead. ExperienceOrb rejects the selected dead
    // player, so it doesn't fall through to the farther live player on this frame.
    assert_eq!(orb_frame(&mut srv, eid, feet).x, 0.0);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    assert!(orb_frame(&mut srv, eid, feet).x > 0.0);
}

// ---------------------------------------------------------------------------
// `scanForMerges` pass shape and the `Player.aiStep` pickup box
// ---------------------------------------------------------------------------

/// Pin one spawned orb at `centre` (store positions are box centres) with no
/// velocity and no gravity, and re-pin it for `ticks` ticks so the follow
/// acceleration and the step cannot scatter it. The pin is rewritten per tick
/// because `setDeltaMovement` keeps pulling the orb toward the player.
fn pin_orb(srv: &mut TestServer, eid: i32, centre: mc_data::math::Vec3, ticks: i32) {
    for _ in 0..ticks {
        {
            let orb = srv.server.entity_of_mut(eid).expect("orb");
            orb.pos = centre;
            orb.vel = mc_data::math::Vec3::ZERO;
            orb.no_gravity = true;
        }
        srv.tick_n(1);
        if srv.server.entity_of(eid).is_none() {
            return;
        }
    }
}

/// `scanForMerges` merges EVERY candidate `canMerge` accepts in one pass
/// (`ExperienceOrb`: the `for` over `getEntities`, one `merge`
/// per candidate) — not just the first. Four value-7 orbs in the same id lane
/// (40 apart) inside the merge inflation collapse into ONE orb of count 4 in
/// the 20-tick scans of the first 25 ticks.
#[test]
fn one_scan_merges_every_candidate_not_just_the_first() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    // Far from the player: no pickup, no follow.
    let centre = mc_data::math::Vec3::new(20.25, 210.25, 0.25);
    // Four value-7 orbs in one id lane: spawn a 7, 39 fillers of distinct
    // values (they can never merge with anything, `canMerge` requires equal
    // values), another 7, and so on. The lane check is on the
    // spawned ids, so assert the 40 spacing instead of assuming it.
    let mut sevens = Vec::new();
    for k in 0..4 {
        sevens.push(beichen_server::gameplay::entities::spawn_experience_orb_raw(
            &mut srv.server, level, centre, 7,
        ));
        if k < 3 {
            for f in 0..39 {
                beichen_server::gameplay::entities::spawn_experience_orb_raw(
                    &mut srv.server, level, centre, 100 + k * 39 + f,
                );
            }
        }
    }
    for w in sevens.windows(2) {
        assert_eq!(w[1] - w[0], 40, "the value-7 orbs share one merge lane");
    }
    // Pin everything at one centre for 25 ticks: two scan ticks (1 and 21)
    // pass inside the window whichever phase the orbs spawned with.
    let all: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(e.data, EntData::Orb { .. }))
        .map(|e| e.eid)
        .collect();
    for t in 0..25 {
        for &eid in &all {
            if let Some(orb) = srv.server.entity_of_mut(eid) {
                orb.pos = centre;
                orb.vel = mc_data::math::Vec3::ZERO;
                orb.no_gravity = true;
            }
        }
        srv.tick_n(1);
        let _ = t;
    }
    let stacks = orb_stacks(&srv);
    let sevens_count: i32 = stacks.iter().filter(|(v, _)| *v == 7).map(|(_, c)| *c).sum();
    assert_eq!(sevens_count, 4, "the total count of value-7 orbs is conserved ({stacks:?})");
    assert_eq!(
        stacks.iter().filter(|(v, _)| *v == 7).count(),
        1,
        "one scan merges every candidate: a single value-7 orb survives ({stacks:?})"
    );
    // The discriminating bit: vanilla's scan absorbs EVERY candidate into the scanning orb, so
    // the first orb to scan — the first spawned, since the store ticks in insertion order — is
    // the survivor. A scan that merges only the FIRST candidate cascades instead (B absorbed,
    // then the next scanner absorbs the first one, and so on) and the LAST scanner survives.
    assert!(
        srv.server.entity_of(sevens[0]).is_some_and(|e| !e.removed),
        "the first scanner absorbs every candidate in one pass and survives (eid {})",
        sevens[0]
    );
    assert_eq!(
        stacks.iter().filter(|(v, _)| *v >= 100).count(),
        3 * 39,
        "the distinct-value fillers never merge ({stacks:?})"
    );
}

/// `Player.aiStep` picks up orbs touching the player box inflated by
/// (1.0, 0.5, 1.0) (`Player`) — the VERTICAL inflation is 0.5,
/// not 1.0. A standing player at feet y 201 reaches orb box bottoms up to
/// `201 + 1.8 + 0.5 = 203.3` (strict `AABB.intersects`). An orb pinned 0.5
/// higher than that touches nothing and must stay on the ground.
#[test]
fn the_pickup_box_is_only_half_a_block_tall_above_the_player() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = srv.player(N).pos;
    assert!((pos.y - 201.0).abs() < 0.01, "the player stands on the platform");
    // Orb bottom at 203.6: inside the discriminating band. Vanilla's box top is
    // player top 202.8 + 0.5 = 203.3 < 203.6 (no touch, 0.3 of margin); the old
    // orb-side scan inflated the player box by a full block (reaching 203.8 > 203.6,
    // 0.2 of margin) and ate this orb. 203.8 itself is the strict-inequality boundary
    // BOTH scans reject, so it discriminates nothing.
    let orb = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(pos.x, 203.6 + 0.25, pos.z),
        1,
    );
    // The pin must run through the measurement: an unpinned orb accelerates toward the
    // player (`followNearbyPlayer`) and drifts down into the box on its own.
    pin_orb(&mut srv, orb, mc_data::math::Vec3::new(pos.x, 203.6 + 0.25, pos.z), 20);
    let before = srv.player(N).xp_total;
    pin_orb(&mut srv, orb, mc_data::math::Vec3::new(pos.x, 203.6 + 0.25, pos.z), 10);
    assert_eq!(
        srv.player(N).xp_total,
        before,
        "an orb above the vanilla box is not picked up"
    );
    assert!(
        srv.server.entity_of(orb).is_some(),
        "the orb is still there"
    );
    // Control: an orb inside the box (bottom 202.5 < 203.3) IS taken.
    let near = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server,
        level,
        mc_data::math::Vec3::new(pos.x, 202.5 + 0.25, pos.z),
        1,
    );
    pin_orb(&mut srv, near, mc_data::math::Vec3::new(pos.x, 202.5 + 0.25, pos.z), 6);
    assert!(
        srv.player(N).xp_total > before || srv.server.entity_of(near).is_none(),
        "the control orb inside the box is picked up"
    );
}

/// `Player.aiStep` touches ONE random orb per tick (`Util.getRandom`,
/// `Player`) and `playerTouch` sets `takeXpDelay = 2`
/// (`ExperienceOrb`): with two orbs touching, 9 ticks absorb at
/// most 5 orbs total. An orb-side scan that walks every orb per tick absorbs
/// all of them (one per orb per 2 ticks, 10 orbs in 9 ticks).
#[test]
fn only_one_orb_is_touched_per_player_tick() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = srv.player(N).pos;
    let centre = mc_data::math::Vec3::new(pos.x, pos.y + 0.25, pos.z);
    // Ten value-1 orbs pinned inside the pickup box. Different id lanes on
    // purpose is impossible to control — but merging is no threat: they all
    // share the box only until the first scan tick, and a merge only
    // concentrates count into one orb, which `playerTouch` still drains one
    // unit per touch. The assertion is on UNITS taken, so merging cannot
    // inflate it.
    let mut orbs = Vec::new();
    for _ in 0..10 {
        orbs.push(beichen_server::gameplay::entities::spawn_experience_orb_raw(
            &mut srv.server, level, centre, 1,
        ));
    }
    let before = srv.player(N).xp_total;
    for _ in 0..9 {
        for &eid in &orbs {
            if let Some(orb) = srv.server.entity_of_mut(eid) {
                orb.pos = centre;
                orb.vel = mc_data::math::Vec3::ZERO;
                orb.no_gravity = true;
            }
        }
        srv.tick_n(1);
    }
    let gained = srv.player(N).xp_total - before;
    assert!(
        gained <= 5,
        "one orb unit per tick cadence: at most 5 units in 9 ticks, gained {gained}"
    );
    assert!(gained >= 1, "pickups did happen ({gained})");
}

/// `Player.aiStep` on a passenger uses the union of the player and vehicle
/// boxes inflated by (1.0, 0.0, 1.0) (`Player`): an orb beside
/// the boat is taken while the same orb is out of the rider's own reach. The
/// boat is 1.375 wide (`EntityTypes.BOAT`), so its edge sits ~0.9 past the
/// player's 0.3 half-width: an orb at 1.3 blocks from the player axis is
/// inside the union's 1.0 inflation (~2.19) but outside the player-only box
/// (~1.3 + orb half-width).
#[test]
fn a_rider_picks_up_orbs_touching_the_vehicle_box() {
    let (mut srv, _c) = boot();
    let level = srv.server.player_level(srv.eid(N));
    let pos = srv.player(N).pos;
    // Boat directly under the player, then mount. `tick_riders` seats the
    // player on the boat; the player's own box stays roughly centred on the
    // boat axis.
    let boat = srv.summon_eid("minecraft:oak_boat", pos.x, 201.0, pos.z, "{}");
    let rider = srv.eid(N);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, rider, boat),
        "the player mounts the boat"
    );
    srv.tick_n(2);
    let boat_pos = srv.server.entity_of(boat).expect("boat").pos;
    // Orb centre at boat centre + 1.8 in x, at the boat's height. The player-only box
    // inflated (1.0, 0.5, 1.0) reaches 0.3 + 1.0 = 1.3 past the axis and the orb's own half
    // width closes 0.25 of that, so an orb whose near edge sits at 1.8 - 0.25 = 1.55 never
    // touches it — the OLD orb-side scan inflated the same player box by (1, 1, 1) and cannot
    // reach it either. The vehicle union reaches 0.6875 + 1.0 = 1.6875 past the axis, inside
    // which the orb's near edge (1.55) falls: vanilla takes this orb.
    let orb_centre = mc_data::math::Vec3::new(boat_pos.x + 1.8, boat_pos.y, boat_pos.z);
    let orb = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, orb_centre, 1,
    );
    pin_orb(&mut srv, orb, orb_centre, 3);
    let before = srv.player(N).xp_total;
    for _ in 0..6 {
        if let Some(o) = srv.server.entity_of_mut(orb) {
            o.pos = orb_centre;
            o.vel = mc_data::math::Vec3::ZERO;
            o.no_gravity = true;
        }
        srv.tick_n(1);
    }
    assert!(
        srv.player(N).xp_total > before || srv.server.entity_of(orb).is_none(),
        "the rider takes the orb the vehicle box reaches (xp {before} -> {})",
        srv.player(N).xp_total
    );
}

/// P7 regression: with Spigot `exp_merge_radius > 0` (e.g. 4.0), XP orbs of
/// different denominations and consecutive entity IDs clump into one
/// concentrated orb instead of scattering separately, while preserving exact
/// total XP on pickup.
#[test]
fn spigot_exp_merge_radius_clumps_nearby_orbs_into_one() {
    let (mut srv, _c) = boot();
    srv.server.core.knobs.spigot.exp_merge_radius = 4.0;
    let level = srv.server.player_level(srv.eid(N));
    // Far from the player so pickup does not interfere.
    let pos_a = mc_data::math::Vec3::new(20.5, 205.0, 0.5);
    let pos_b = mc_data::math::Vec3::new(22.5, 205.0, 0.5);

    // 100 XP splits into 73 + 17 + 7 + 3, plus two nearby drops of 5 and 12:
    // all within 4.0 blocks must fold into a single orb worth 117 XP.
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos_a, 100);
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos_b, 5);
    beichen_server::gameplay::entities::spawn_experience_orb(&mut srv.server, level, pos_b, 12);
    srv.tick_n(2);

    let stacks = orb_stacks(&srv);
    assert_eq!(
        stacks,
        vec![(117, 1)],
        "all nearby orbs within exp_merge_radius must clump into one orb of 117 XP: {stacks:?}"
    );

    // Two pre-existing raw orbs of different values & consecutive IDs within
    // merge_radius must also clump on the 20-tick scan pass.
    let raw_pos = mc_data::math::Vec3::new(40.5, 205.0, 0.5);
    let o1 = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, raw_pos, 7,
    );
    let o2 = beichen_server::gameplay::entities::spawn_experience_orb_raw(
        &mut srv.server, level, mc_data::math::Vec3::new(42.0, 205.0, 0.5), 13,
    );
    for _ in 0..25 {
        for &eid in &[o1, o2] {
            if let Some(o) = srv.server.entity_of_mut(eid) {
                o.vel = mc_data::math::Vec3::ZERO;
                o.no_gravity = true;
            }
        }
        srv.tick_n(1);
    }
    let far_orbs: Vec<(i32, i32)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.pos.x > 35.0)
        .filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } => Some((*value, *count)),
            _ => None,
        })
        .collect();
    assert_eq!(
        far_orbs,
        vec![(20, 1)],
        "20-tick scan under exp_merge_radius must merge consecutive-ID different-value orbs: {far_orbs:?}"
    );
}
