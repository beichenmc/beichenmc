//! Paper Entity Activation Range 2.0 (`0005-Entity-Activation-Range-2.0.patch`)
//! in-process: a mob far outside its category range stops getting the full
//! tick (`inactiveTick` instead — gravity and `travel` stop, so an airborne
//! mob hangs and a grounded one freezes), while a mob in range keeps ticking.
//!
//! The fixture profile (`fixtures/profiles/test-ear.toml`) boots Purpur knobs
//! with the production ranges (`monsters = 16`; the testkit's
//! `simulation_distance = 2` caps the query at `2 << 4 - 8 = 24` blocks, which
//! does not bind) and a shortened wake-up
//! cadence, so one test crosses both the 200-tick spawn grace and the
//! inactivity boundary.
//!
//! Spiders are the subject: `Spider extends Monster` → MONSTER category, and
//! a spider neither burns in daylight nor chases a creative player.

use std::path::PathBuf;

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use beichen_server::gameplay::passengers;

const N: &str = "EarT";
/// Far test position: beyond the 16-block monster range (+0.3 box inflation)
/// and inside the loaded chunk radius. The `boot` fill commands lay the far
/// platform so the mob has ground.
const FAR_X: f64 = 40.5;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile_dir("test-ear", fixtures_dir()).expect("boot test-ear");
    let ear = &srv.server.core.knobs.spigot.entity_activation_range;
    assert_eq!(
        srv.server.core.knobs.base,
        beichen_paper::KnobBase::Purpur,
        "the test-ear fixture boots Purpur knobs"
    );
    assert_eq!(ear.monsters, 16, "test-ear fixture loaded (monsters)");
    srv.setup_platform();
    // A second platform at the far position (the base platform only covers
    // x/z -15..15; a far mob without ground falls into the void and dies
    // before the inactive path can be observed at all). `fill` silently
    // misses unloaded chunks, so load and pin chunks x 1..=3 first.
    srv.ensure_chunks(BlockPos::new(40, 200, 0), 1);
    srv.cmd("forceload add 16 -16 63 16");
    srv.cmd("fill 31 199 -15 49 199 15 minecraft:bedrock");
    srv.cmd("fill 31 200 -15 49 200 15 minecraft:stone");
    srv.cmd("fill 31 201 -15 49 215 15 minecraft:air");
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    (srv, c)
}

/// Replacing a dimension leaves its old ID reserved. Tick a populated level
/// each time: empty levels skip activation and would miss the old eight-slot limit.
#[test]
fn wakeup_budgets_follow_reloaded_levels() {
    let mut srv = TestServer::with_profile_dir("test-ear", fixtures_dir()).expect("boot test-ear");
    for _ in 0..12 {
        let id = srv.server.add_level("beichen:lobby", None).expect("load lobby");
        assert_eq!(srv.server.level(id).ear_wakeup.monsters, 0);
        srv.cmd("execute in beichen:lobby run summon pig 0 65 0 {NoAI:1b}");
        srv.tick();
        assert_eq!(srv.server.level(id).ear_wakeup.monsters, 1, "first activation in {id:?}");
        srv.tick_n(9);
        assert_eq!(srv.server.level(id).ear_wakeup.monsters, 8, "refill stops at the cap");
        assert!(srv.server.remove_level(id));
        assert_eq!(srv.server.level(id).ear_wakeup.monsters, 0, "unload clears the budget");
    }
}

/// `/summon <type> <pos> <nbt>` — the reply is vanilla's
/// `commands.summon.success` ("Summoned new <name>", `SummonCommand`),
/// which carries no id, so the eid comes from `TestServer::summon_eid` (the
/// newest store entry of that type that was not there before the command).
/// `{Fire:N s}` on the NBT branch sets the on-fire timer without a
/// `finalizeSpawn` burn roll.
fn summon_nbt(srv: &mut TestServer, kind: &str, x: f64, y: f64, z: f64, nbt: &str) -> i32 {
    // The reply is vanilla's `commands.summon.success`, which carries no id.
    let eid = srv.summon_eid(&format!("minecraft:{kind}"), x, y, z, nbt);
    // The summoned entity joins the store immediately (the tick's spawn drain
    // lands it before the next entity pass).
    srv.tick_n(2);
    assert!(
        srv.server.entity_of(eid).is_some(),
        "summoned {kind} eid {eid} missing from the store"
    );
    eid
}

/// The mob's live fields the EAR arms touch.
struct MobView {
    pos: mc_data::math::Vec3,
    on_ground: bool,
    activated_tick: i64,
    fire_ticks: i32,
}

fn view(srv: &TestServer, eid: i32) -> MobView {
    let e = srv.server.entity_of(eid).expect("mob alive");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    MobView {
        pos: e.pos,
        on_ground: e.on_ground,
        activated_tick: mob.activated_tick,
        fire_ticks: e.remaining_fire_ticks,
    }
}

/// A mob far outside its category range keeps the full tick for the 200-tick
/// spawn grace (it falls), then goes inactive: the position stops changing
/// entirely (gravity and `travel` are both part of the skipped tick). The
/// wake-up cadence (`monsters-every = 400`) ejects it at most once inside the
/// sample window, so a long frozen run is the inactive arm working.
#[test]
fn far_mob_freezes_after_the_grace_period() {
    let (mut srv, _c) = boot();
    let far = summon_nbt(&mut srv, "spider", FAR_X, 205.0, 0.5, "{}");
    // The spawn grace: an airborne far mob falls while active.
    let early = view(&srv, far).pos;
    srv.tick_n(60);
    let v = view(&srv, far);
    assert!(
        v.pos.y < early.y,
        "inside the 200-tick grace a far mob still falls ({:.2} → {:.2})",
        early.y,
        v.pos.y
    );
    assert_eq!(
        v.activated_tick,
        i32::MIN as i64,
        "the activation pass only stamps an in-range mob: the query is 24 blocks"
    );

    // The grace and the landing are done by t≈120. Sample the longest frozen
    // run over the next 400 ticks.
    srv.tick_n(60);
    assert!(view(&srv, far).on_ground, "the far spider landed on the far platform");
    let mut frozen = 0;
    let mut longest = 0;
    let mut last = view(&srv, far).pos;
    for _ in 0..400 {
        srv.tick_n(1);
        let now = view(&srv, far).pos;
        if now == last {
            frozen += 1;
            longest = longest.max(frozen);
        } else {
            frozen = 0;
        }
        last = now;
    }
    assert!(
        longest >= 300,
        "a far, non-immune monster must stop moving once inactive \
         (longest frozen streak {longest} ticks of 400)"
    );
}

/// A mob inside its category range keeps the full tick: the activation pass
/// stamps its window every tick and it falls all the way to the platform.
#[test]
fn near_mob_keeps_ticking_normally() {
    let (mut srv, _c) = boot();
    let near = summon_nbt(&mut srv, "spider", 2.5, 230.0, 0.5, "{}");
    srv.tick_n(10);
    let v = view(&srv, near);
    assert!(
        v.activated_tick >= srv.server.core.tick_count as i64,
        "a monster within `monsters = 16` blocks is re-activated every tick \
         (activated_tick={}, now={})",
        v.activated_tick,
        srv.server.core.tick_count
    );
    srv.tick_until("near spider falls to the platform", 400, |s| {
        s.overworld()
            .entities
            .get(near)
            .map(|e| e.on_ground && e.pos.y < 230.0)
            .unwrap_or(false)
    });
    let v = view(&srv, near);
    assert!(
        v.pos.y < 230.0,
        "a near mob keeps gravity/travel (y={:.2})",
        v.pos.y
    );
}

/// A far mob that is burning is immune (`getRemainingFireTicks > 0 → 2`): its
/// fire keeps counting down even though it is out of range — the earliest
/// immunity arm, end to end. (The airborne → 100, target → 20 and wake-up
/// budget arms are pinned by the server-lib unit tests.)
#[test]
fn burning_far_mob_is_immune() {
    let (mut srv, _c) = boot();
    let far = summon_nbt(&mut srv, "spider", FAR_X, 205.0, 0.5, "{Fire:2000s}");
    assert!(
        view(&srv, far).fire_ticks > 0,
        "the spider must be on fire for this arm to test the immunity"
    );
    let before = view(&srv, far).fire_ticks;
    srv.tick_n(300);
    let after = view(&srv, far).fire_ticks;
    assert!(
        after < before,
        "a burning far mob is immune (2-tick grants): fire burns down \
         ({before} → {after})"
    );
}

/// One tick's observable state for the inactive-path checks.
struct Snap {
    pos: Vec3,
    vel: Vec3,
    tick_count: i32,
    no_action: i32,
    hurt_time: i32,
    /// `checkIfActive` for the tick just run: stamped for it, or granted by the
    /// 1-in-20 probe's temporary grant.
    active: bool,
}

fn snap(srv: &TestServer, eid: i32) -> Snap {
    let e = srv.server.entity_of(eid).expect("mob alive");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let now = srv.server.core.tick_count as i64;
    Snap {
        pos: e.pos,
        vel: e.vel,
        tick_count: e.tick_count(),
        no_action: mob.no_action_time,
        hurt_time: mob.living.hurt_time,
        active: mob.activated_tick >= now || mob.is_temporarily_active,
    }
}

fn set_hurt_time(srv: &mut TestServer, eid: i32, ticks: i32) {
    let e = srv.server.entity_of_mut(eid).expect("mob alive");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    mob.living.hurt_time = ticks;
}

/// An inactive mob runs only its `inactiveTick` chain: no physics (position
/// and velocity hold, so no `travel`), no `baseTick` timers, but `tickCount`
/// still advances (`ServerLevel.tickNonPassenger`'s `tickCount++`) and
/// `LivingEntity.inactiveTick` counts `noActionTime` up.
#[test]
fn inactive_mob_runs_only_its_inactive_tick() {
    let (mut srv, _c) = boot();
    let far = summon_nbt(&mut srv, "spider", FAR_X, 205.0, 0.5, "{}");
    // Land, then pass the 200-tick spawn grace and the first wake-up grant, so
    // the measured window is the activation decision alone. The warmup is 300
    // (not 420) to keep `noActionTime` (≈ ticks since spawn) low enough that
    // the 300-tick window below ends under the 600 despawn-roll threshold.
    srv.tick_n(300);
    assert!(view(&srv, far).on_ground, "the far spider landed on the far platform");
    // A sideways push: an active mob would carry it through travel and friction.
    srv.server.entity_of_mut(far).expect("alive").vel = Vec3::new(0.3, 0.0, 0.0);
    // The inactive path only runs for a mob outside the simulation distance
    // (>32 blocks), which is inherently past the 32-block no-despawn radius —
    // so `Mob.checkDespawn`'s `noActionTime > 600 && random.nextInt(800) == 0`
    // roll is live here, and that roll draws from the shared `game_rng` stream
    // (which load-timed async chunk/entity IO slides under `cargo test`,
    // discarding the spider mid-window). The 300-tick warmup + 300-tick window
    // end at `noActionTime` ≈590, under the 600 threshold, so the roll never
    // fires; the window still observes ≥150 inactive ticks (the vel push grants
    // ~100 active ticks up front, the every-400 wake-up ≤20 more).
    let mut inactive = 0u32;
    for _ in 0..300 {
        let before = snap(&srv, far);
        srv.tick_n(1);
        let after = snap(&srv, far);
        assert_eq!(after.tick_count, before.tick_count + 1, "tickCount advances on both paths");
        if !after.active {
            inactive += 1;
            assert_eq!(after.pos, before.pos, "an inactive mob does not move");
            assert_eq!(after.vel, before.vel, "an inactive mob runs no travel (velocity held)");
            assert_eq!(
                after.no_action,
                before.no_action + 1,
                "LivingEntity.inactiveTick: ++noActionTime"
            );
        }
    }
    assert!(
        inactive >= 150,
        "the far spider stayed inactive for most of the window ({inactive}/300)"
    );
}

/// A rider takes its root vehicle's activation decision
/// (`ServerLevel.tickPassenger(…, isActive)`): under an inactive chicken the
/// spider's own tick is skipped, so its hurt timer does not run down.
#[test]
fn rider_of_an_inactive_vehicle_skips_its_own_tick() {
    let (mut srv, _c) = boot();
    // `NoAI`: the chicken never wanders, so a moving or airborne immunity
    // (`checkEntityImmunities` → 100) cannot re-activate it mid-window. It
    // starts on the far platform, and the wake-up grant has passed by tick 420.
    //
    // `NoAI` is set AFTER the chicken lands, on purpose. Vanilla gates
    // `travel` on `isEffectiveAi()` (`LivingEntity`), and `Mob`
    // narrows that to `!isNoAi()` (`Mob`), so a `{NoAI:1b}`
    // body never falls at all (oracle-verified by the `mob_fall_noai` lockstep
    // scenario). A NoAI chicken summoned in the air therefore hangs airborne,
    // and `checkEntityImmunities`'s `!entity.onGround() … → 100` arm
    // (`0005-Entity-Activation-Range-2.0.patch`) re-activates it forever — a
    // fixture that cannot go inactive in vanilla either. Landing first and
    // then switching the AI off leaves it grounded and inert, which is what
    // this test is about.
    let chicken = summon_nbt(&mut srv, "chicken", FAR_X, 201.0, 0.5, "{}");
    srv.tick_until("the far chicken lands on the far platform", 100, |s| {
        s.entity_of(chicken).map(|e| e.on_ground).unwrap_or(false)
    });
    assert!(
        srv.server.entity_of(chicken).map(|e| e.on_ground).unwrap_or(false),
        "the far chicken landed on the far platform"
    );
    let out = srv.cmd(&format!("data merge entity {chicken} {{NoAI:1b}}"));
    assert!(!out.contains("error"), "NoAI merge: {out}");
    {
        let e = srv.server.entity_of(chicken).expect("chicken alive");
        let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
        assert!(mob.no_ai, "the merge set NoAI on the chicken");
    }
    let rider = summon_nbt(&mut srv, "spider", FAR_X, 201.0, 0.5, "{}");
    assert!(passengers::mount(&mut srv.server, rider, chicken), "the spider mounts the chicken");
    srv.tick_n(420);
    set_hurt_time(&mut srv, rider, 9);
    let mut inactive = 0u32;
    for _ in 0..200 {
        let before = snap(&srv, rider);
        srv.tick_n(1);
        let after = snap(&srv, rider);
        let root_active = snap(&srv, chicken).active;
        assert_eq!(after.tick_count, before.tick_count + 1, "a rider's tickCount still advances");
        if !root_active {
            inactive += 1;
            assert_eq!(
                after.hurt_time, before.hurt_time,
                "a rider of an inactive vehicle runs no baseTick timers"
            );
        }
    }
    assert!(
        inactive >= 100,
        "the chicken stayed inactive for most of the window ({inactive}/200)"
    );
}

/// The same rider under an active vehicle runs its own tick: the hurt timer
/// counts down.
#[test]
fn rider_of_an_active_vehicle_keeps_its_tick() {
    let (mut srv, _c) = boot();
    let chicken = summon_nbt(&mut srv, "chicken", 2.5, 201.0, 2.5, "{}");
    let rider = summon_nbt(&mut srv, "spider", 2.5, 201.0, 2.5, "{}");
    assert!(passengers::mount(&mut srv.server, rider, chicken), "the spider mounts the chicken");
    srv.tick_n(220);
    set_hurt_time(&mut srv, rider, 9);
    srv.tick_n(5);
    assert!(
        snap(&srv, rider).hurt_time < 9,
        "a rider of an active (in-range) vehicle runs its own tick"
    );
}

/// How many of 200 ticks a far cow ran active, standing still on the floor either in a water pool or on dry land,
/// after the spawn grace and warm-up. `NoAI` keeps the cow where it is (no wander, no target, no speed), and
/// `on_ground` is set as a settled mob would have it (NoAI skips physics, so nothing else sets it). The only immunity
/// source left to the activation pass is then the fluid state, which is what the test measures.
fn far_cow_active_ticks(wet: bool) -> u32 {
    let (mut srv, _c) = boot();
    if wet {
        // The water fills the cow's feet cell and the cell above (the cow stands on the stone at y 200).
        srv.cmd("fill 39 201 -1 41 203 1 minecraft:water");
    }
    let cow = summon_nbt(&mut srv, "cow", FAR_X, 201.0, 0.5, "{NoAI:1b}");
    if let Some(e) = srv.server.entity_of_mut(cow) {
        e.on_ground = true;
    }
    srv.tick_n(300);
    let mut active = 0;
    for _ in 0..200 {
        srv.tick_n(1);
        if snap(&srv, cow).active {
            active += 1;
        }
    }
    active
}

/// `checkEntityImmunities`' water arm (Paper entity activation range): a far mob standing in
/// water is immune (100 ticks), so it is active on every tick. The same mob on land is only probed on the 1-in-20
/// cadence (`checkIfActive`, `(currentTick - activatedTick - 1) % 20 == 0`) and never immune, so it is active on only a
/// small fraction of ticks. The exact count depends on where the cadence falls against the tick count at boot, so only
/// the fraction is asserted.
#[test]
fn a_far_mob_in_water_is_immune_from_deactivation() {
    let wet = far_cow_active_ticks(true);
    let dry = far_cow_active_ticks(false);
    assert_eq!(wet, 200, "a far cow standing in water is active on every tick (the water arm grants 100 ticks)");
    assert!(dry < 100, "a far cow standing still on land gets no immunity, so it is inactive on most ticks, got {dry} of 200");
}

/// Paper advances both independent selector clocks on every inactive tick,
/// but builds/runs their goal view only once per three calls.
#[test]
fn inactive_selectors_keep_independent_cadence_without_body_sync_between_passes() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    struct Probe(Arc<AtomicUsize>);
    impl mc_ai::goal::Goal for Probe {
        fn can_use(&mut self, _ctx: &mut mc_ai::GoalCtx<'_>) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
    let (mut srv, _c) = boot();
    let far = summon_nbt(&mut srv, "spider", FAR_X, 205.0, 0.5, "{}");
    srv.tick_n(300);
    let goals = Arc::new(AtomicUsize::new(0));
    let targets = Arc::new(AtomicUsize::new(0));
    {
        let EntData::Mob(mob) = &mut srv.server.entity_of_mut(far).unwrap().data else { panic!("mob") };
        mob.ai.goals = mc_ai::goal::GoalSelector::new();
        mob.ai.targets = mc_ai::goal::GoalSelector::new();
        mob.ai.goals.add_goal(0, Box::new(Probe(goals.clone())));
        mob.ai.targets.add_goal(0, Box::new(Probe(targets.clone())));
        // Deliberately offset the target clock to pin independent gates, not
        // just the common case where both happen to start at the same rate.
        assert!(!mob.ai.targets.inactive_tick());
    }
    let mut inactive = 0;
    for _ in 0..90 {
        let old_goals = goals.load(Ordering::Relaxed);
        let old_targets = targets.load(Ordering::Relaxed);
        let old_body_tick = match &srv.server.entity_of(far).unwrap().data {
            EntData::Mob(mob) => mob.ai.state.tick_count,
            _ => unreachable!(),
        };
        srv.tick_n(1);
        // Read the memoized decision itself, not an approximation from the
        // activation window (immunity/wake-up probes can also grant a tick).
        let EntData::Mob(mob) = &srv.server.entity_of(far).unwrap().data else { panic!("mob") };
        if !mob.ear_checked_active {
            inactive += 1;
            let goal_pass = inactive % 3 == 0;
            let target_pass = (inactive + 1) % 3 == 0;
            assert_eq!(goals.load(Ordering::Relaxed) - old_goals, usize::from(goal_pass));
            assert_eq!(targets.load(Ordering::Relaxed) - old_targets, usize::from(target_pass));
            if !goal_pass && !target_pass {
                let EntData::Mob(mob) = &srv.server.entity_of(far).unwrap().data else { panic!("mob") };
                assert_eq!(mob.ai.state.tick_count, old_body_tick, "no unused body/world sync");
            }
        }
    }
    assert!(inactive > 30, "the scenario exercises the inactive path");
}

/// Regression test for idle mobs freezing under Paper/Purpur Entity Activation Range:
/// outside their EAR range (but inside the 32-block no-despawn radius), cows, skeletons,
/// piglins, and wardens must still run their 1-in-20 temporary active tick after the
/// 200-tick spawn grace and wander naturally without player interaction or targeting.
#[test]
fn idle_mobs_outside_ear_range_still_wander_without_player_interaction() {
    let (mut srv, _c) = boot();
    // Tighten animal activation range to match aggressive UHC profiles (animals = 6, monsters = 16).
    srv.server.core.knobs.spigot.entity_activation_range.animals = 6;
    srv.server.core.knobs.spigot.entity_activation_range.monsters = 16;
    // Nighttime so the skeleton does not burn in daylight (fire would grant EAR immunity).
    srv.cmd("gamerule advance_time false");
    srv.cmd("time set 18000");
    // Bridge the gap between the base platform (-15..=15) and the far platform (31..=49)
    // so mobs placed at x=10.5 and x=22.5 stand on a continuous flat floor inside loaded chunks,
    // with perimeter walls so wandering mobs cannot walk off into the void.
    srv.ensure_chunks(BlockPos::new(22, 200, 0), 1);
    srv.cmd("forceload add 0 -16 31 16");
    srv.cmd("fill 15 199 -15 31 199 15 minecraft:bedrock");
    srv.cmd("fill 15 200 -15 31 200 15 minecraft:stone");
    srv.cmd("fill 15 201 -15 31 215 15 minecraft:air");
    srv.cmd("fill 6 201 -14 30 203 -14 minecraft:stone");
    srv.cmd("fill 6 201 14 30 203 14 minecraft:stone");
    srv.cmd("fill 30 201 -14 30 203 14 minecraft:stone");
    srv.cmd("fill 6 201 -14 6 203 14 minecraft:stone");

    // Player stays in Creative at (0.5, 201.0, 0.5) so none of the mobs target or interact with them.
    // Cow at x=10.5 (> animals=6, < 32); Skeleton and Piglin at x=22.5 (> monsters=16, < 32).
    // (Warden is tested separately below so it does not hear and kill nearby mobs or hit its 1200-tick dig timeout.)
    let cow = summon_nbt(&mut srv, "cow", 10.5, 201.0, 0.5, "{}");
    let skeleton = summon_nbt(&mut srv, "skeleton", 22.5, 201.0, -4.5, "{}");
    let piglin = summon_nbt(
        &mut srv,
        "piglin",
        22.5,
        201.0,
        4.5,
        "{IsImmuneToZombification:1b}",
    );

    // Pass the 200-tick spawn grace completely so every mob is governed by EAR.
    srv.tick_n(220);

    let subjects = [
        ("cow", cow),
        ("skeleton", skeleton),
        ("piglin", piglin),
    ];
    let start: Vec<(&str, i32, Vec3)> = subjects
        .iter()
        .map(|&(name, eid)| {
            assert!(
                srv.server.entity_of(eid).is_some(),
                "{name} (eid {eid}) disappeared during 220-tick grace"
            );
            (name, eid, view(&srv, eid).pos)
        })
        .collect();
    let mut max_disp = [0.0f64; 3];

    // Tick 1600 ticks (~80 temporary active ticks at 1-in-20 cadence, plus wake-up grants).
    for step in 0..1600 {
        srv.tick_n(1);
        for (idx, &(name, eid, origin)) in start.iter().enumerate() {
            assert!(
                srv.server.entity_of(eid).is_some(),
                "{name} (eid {eid}) disappeared at step {step} (max_disp={:.2})",
                max_disp[idx]
            );
            let p = view(&srv, eid).pos;
            let dx = p.x - origin.x;
            let dz = p.z - origin.z;
            let d = (dx * dx + dz * dz).sqrt();
            if d > max_disp[idx] {
                max_disp[idx] = d;
            }
        }
    }

    for (idx, &(name, _eid, _origin)) in start.iter().enumerate() {
        assert!(
            max_disp[idx] > 0.5,
            "idle {name} outside EAR range must still wander without player interaction (max horizontal displacement {:.3} blocks)",
            max_disp[idx]
        );
    }

    // Isolated Warden check: past 200-tick EAR grace and inside its 1200-tick vanilla dig window,
    // an idle Warden outside EAR range still strolls naturally without vibrations or player interaction.
    let (mut srv_w, _c_w) = boot();
    srv_w.server.core.knobs.spigot.entity_activation_range.monsters = 16;
    srv_w.cmd("gamerule advance_time false");
    srv_w.cmd("time set 18000");
    srv_w.ensure_chunks(BlockPos::new(22, 200, 0), 1);
    srv_w.cmd("forceload add 0 -16 31 16");
    srv_w.cmd("fill 15 199 -15 31 199 15 minecraft:bedrock");
    srv_w.cmd("fill 15 200 -15 31 200 15 minecraft:stone");
    srv_w.cmd("fill 15 201 -15 31 215 15 minecraft:air");
    srv_w.cmd("fill 15 201 -14 30 204 -14 minecraft:stone");
    srv_w.cmd("fill 15 201 14 30 204 14 minecraft:stone");
    srv_w.cmd("fill 30 201 -14 30 204 14 minecraft:stone");
    srv_w.cmd("fill 15 201 -14 15 204 14 minecraft:stone");
    // Summon without explicit NBT so `finalize_spawn` arms `DigCooldown` (1200 ticks), matching natural spawns.
    let out = srv_w.cmd("summon minecraft:warden 22.5 201.0 0.5");
    assert!(out.contains("Summoned"), "warden summon failed: {out}");
    let warden = srv_w
        .server
        .overworld()
        .entities
        .eids()
        .into_iter()
        .find(|&eid| {
            matches!(
                srv_w.server.entity_of(eid).map(|e| &e.data),
                Some(EntData::Mob(m)) if m.type_name() == "minecraft:warden"
            )
        })
        .expect("summoned warden");
    srv_w.tick_n(220);
    assert!(
        srv_w.server.entity_of(warden).is_some(),
        "warden disappeared during 220-tick grace"
    );
    let w_origin = view(&srv_w, warden).pos;
    let mut w_max_disp = 0.0f64;
    for step in 0..900 {
        srv_w.tick_n(1);
        assert!(
            srv_w.server.entity_of(warden).is_some(),
            "warden disappeared at step {step} (max_disp={w_max_disp:.2})"
        );
        let p = view(&srv_w, warden).pos;
        let d = ((p.x - w_origin.x).powi(2) + (p.z - w_origin.z).powi(2)).sqrt();
        if d > w_max_disp {
            w_max_disp = d;
        }
    }
    assert!(
        w_max_disp > 0.5,
        "idle warden outside EAR range must still wander without player interaction (max horizontal displacement {w_max_disp:.3} blocks)"
    );
}

