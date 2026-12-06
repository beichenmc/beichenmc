//! A tamed cat's owner-bed goals (`Cat`, with the `CatVariants`
//! selectors choosing which cats exist). `CatSitOnBlockGoal` (priority 7) sits on a bed's foot,
//! `CatRelaxOnOwnerGoal` (priority 3) relaxes beside a sleeping owner and lies down after 8 ticks on the
//! bed, and the morning gift (`Cat.giveMorningGift`) drops one `gameplay/cat_morning_gift` roll.
//!
//! Not covered here: `CatLieOnBedGoal` (priority 5), whose target sits above the cat's row and whose
//! search from `verticalSearchStart` -2 skips that row (vanilla's own quirk, see the cat module).
//! `CatSitOnBlockGoal` on a chest IS covered: it needed the `is_pathfindable` fix (a chest is solid
//! but not a full block, so it used to be classified walk-through and the cat never jumped on).

use beichen_player::entity::leash::LeashData;
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_server::gameplay::mobs::cat;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::BlockPos;

const N: &str = "CatOwner";
/// The bed: the foot at (3, 201, 0), the head at (4, 201, 0), facing east (`Cat`).
const FOOT: BlockPos = BlockPos { x: 3, y: 201, z: 0 };
const HEAD: BlockPos = BlockPos { x: 4, y: 201, z: 0 };

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    srv.cmd(&format!("setblock {} {} {} minecraft:red_bed[part=foot,facing=east]", FOOT.x, FOOT.y, FOOT.z));
    srv.cmd(&format!("setblock {} {} {} minecraft:red_bed[part=head,facing=east]", HEAD.x, HEAD.y, HEAD.z));
    (srv, c)
}

/// Boot without the beds: the chest test needs no nearer sit target. `boot` places a bed at (3, 201, 0)
/// and (4, 201, 0), which `CatSitOnBlockGoal` would reach before the chest at (6, 201, 0).
fn boot_no_beds() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// The `Owner` int array of the connected player's UUID: a tame cat owned by this client.
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    let w = [(u >> 96) as u32, (u >> 64) as u32, (u >> 32) as u32, u as u32];
    format!("[I;{},{},{},{}]", w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32)
}

/// Summons a tame cat at `(x, 201, z)` owned by the connected player, returning its entity id.
fn summon_tame_cat(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    let before: std::collections::HashSet<i32> = srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let owner = owner_nbt(srv);
    let (x, z) = (coord(x), coord(z));
    let out = srv.cmd(&format!("summon minecraft:cat {x} 201.0 {z} {{Owner:{owner}}}"));
    assert!(out.contains("Summoned"), "summon cat: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == "minecraft:cat")
        .map(|e| e.eid)
        .expect("cat missing after summon")
}

/// `(lying, relaxed, sitting_pose)` of the cat, from its variant.
fn cat_state(srv: &TestServer, eid: i32) -> Option<(bool, bool, bool)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| match &e.data {
        EntData::Mob(m) => match &m.variant {
            MobVariant::Cat { lying, relaxed, sitting_pose, .. } => Some((*lying, *relaxed, *sitting_pose)),
            _ => None,
        },
        _ => None,
    })
}

/// On-failure diagnostic for the cat goals: which goals are RUNNING, the
/// navigation path the cat is following, and the nearby-entity census.
///
/// Without this a red run only says "the cat did not lie down", which cannot
/// distinguish a broken `CatRelaxOnOwnerGoal` from a mob standing on the bed
/// (the goal needs a free spot beside the sleeping owner), from a pathfinder
/// that gave up (`is_stuck`). Everything here is read-only state.
fn cat_goals(srv: &TestServer, eid: i32) -> String {
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.eid == eid) else {
        return format!("cat eid {eid} is GONE from the store");
    };
    let EntData::Mob(m) = &e.data else {
        return format!("cat eid {eid} is not a mob");
    };
    let mut running: Vec<String> = Vec::new();
    for w in m.ai.goals.available.iter().filter(|w| w.running) {
        running.push(format!("goal(p{})", w.priority));
    }
    for w in m.ai.targets.available.iter().filter(|w| w.running) {
        running.push(format!("target(p{})", w.priority));
    }
    let nav = &m.ai.navigation;
    format!(
        "cat eid={eid} pos=({:.2},{:.2},{:.2}) no_ai={} state=(lying={},relaxed={},sitting={}) \n  \
         running=[{}] nav: path={} target_pos={:?} is_stuck={} tick={}\n  \
         owner_sleeping={:?}\n  {}\n{}",
        e.pos.x,
        e.pos.y,
        e.pos.z,
        m.no_ai,
        matches!(&m.variant, MobVariant::Cat { lying: true, .. }),
        matches!(&m.variant, MobVariant::Cat { relaxed: true, .. }),
        matches!(&m.variant, MobVariant::Cat { sitting_pose: true, .. }),
        if running.is_empty() { "none".to_string() } else { running.join(",") },
        if nav.path.is_some() { "some" } else { "none" },
        nav.target_pos,
        nav.is_stuck,
        nav.tick,
        srv.player(N).sleeping_pos,
        cat_relax_gates(srv, eid),
        srv.mob_census(e.pos, 8.0),
    )
}

/// On-failure diagnostic: each gate of `CatRelaxOnOwnerGoal.canUse` (`Cat`)
/// re-evaluated from live state, so a red run says WHICH gate refused.
///
/// The goal needs, in order: tame; not ordered to sit; an owner that is
/// sleeping; `distanceToSqr <= 100`; and the owner's block being a bed
/// (`BlockTags.BEDS`) whose beside-head spot is free of other resting cats.
fn cat_relax_gates(srv: &TestServer, eid: i32) -> String {
    let Some(e) = srv.server.overworld().entities.iter().find(|e| e.eid == eid) else {
        return "gates: cat gone".to_string();
    };
    let EntData::Mob(m) = &e.data else {
        return "gates: not a mob".to_string();
    };
    let (ordered, tame) = match &m.variant {
        MobVariant::Cat { .. } => {
            let t = m.ai.state.species.tamable.clone();
            (t.as_ref().is_some_and(|t| t.ordered_to_sit), t.as_ref().is_some_and(|t| t.tame))
        }
        _ => (false, false),
    };
    let p = srv.player(N);
    let dist_sqr = (e.pos.x - p.pos.x).powi(2) + (e.pos.y - p.pos.y).powi(2) + (e.pos.z - p.pos.z).powi(2);
    let owner_block = BlockPos::new(p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32);
    let owner_block_state = srv.server.overworld().world.block_state(owner_block);
    let is_bed = owner_block_state.is_in_tag("minecraft:beds");
    let sleeping_block = p.sleeping_pos;
    let sleeping_block_is_bed = sleeping_block
        .map(|b| srv.server.overworld().world.block_state(b).is_in_tag("minecraft:beds"))
        .unwrap_or(false);
    let owner_sleeping = p.sleeping_pos.is_some();
    let owner_block_name = owner_block_state.block().name();
    format!(
        "relax gates: tame={tame} ordered_to_sit={ordered} owner_sleeping={owner_sleeping} \
         dist_sqr={dist_sqr:.2} (needs <=100) owner_block={owner_block:?} ({owner_block_name}) \
         sleeping_pos={sleeping_block:?} (is_bed={sleeping_block_is_bed}) owner_block_is_bed={is_bed}"
    )
}

fn item_count(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:item")
        .count()
}

/// Ticks up to `budget` ticks, returning the first tick at which `done` holds.
fn tick_until(srv: &mut TestServer, budget: u32, mut done: impl FnMut(&TestServer) -> bool) -> Option<u32> {
    for t in 1..=budget {
        srv.tick();
        if done(srv) {
            return Some(t);
        }
    }
    None
}

/// A tame cat with an empty bed and no owner asleep sits on the bed's foot (`CatSitOnBlockGoal`,
/// `Cat`): the sitting pose is set on arrival.
#[test]
fn a_tame_cat_sits_on_the_foot_of_an_empty_bed() {
    let (mut srv, _c) = boot();
    let eid = summon_tame_cat(&mut srv, 1.5, 0.5);
    let sit = tick_until(&mut srv, 800, |s| cat_state(s, eid).is_some_and(|(_, _, sitting)| sitting));
    assert!(sit.is_some(), "the cat sat on the bed's foot within 800 ticks");
}

/// The owner sleeps in the bed: the cat relaxes beside the owner, and lies down after 8 ticks there.
#[test]
fn a_cat_relaxes_by_its_sleeping_owner_and_lies_down() {
    let (mut srv, mut c) = boot();
    // The owner must stay asleep for the whole walk. With the default `players_sleeping_percentage`
    // of 100 the one sleeper is deep enough at 100 ticks and `night_skip_tick` wakes them
    // (`ServerLevel`), which races the cat's walk. A rule above 100 needs two sleepers,
    // so vanilla never skips the night (`ServerLevel.canSleepThroughNights`, `ServerLevel`)
    // and the sleeper stays in bed — the state `CatRelaxOnOwnerGoal.canContinueToUse` reads.
    srv.cmd("gamerule players_sleeping_percentage 101");
    // A real bed click, as the sleep suite does: night, then the foot.
    srv.cmd("time set 13000");
    srv.tick_n(2);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "fixture: the owner sleeps in the bed");
    let eid = summon_tame_cat(&mut srv, 2.9, 0.5);
    let mut relaxed_seen = false;
    let lay = tick_until(&mut srv, 800, |s| {
        let state = cat_state(s, eid);
        relaxed_seen |= state.is_some_and(|(_, relaxed, _)| relaxed);
        state.is_some_and(|(lying, _, _)| lying)
    });
    assert!(
        lay.is_some(),
        "the cat lay down beside its sleeping owner within 800 ticks\n{}",
        cat_goals(&srv, eid)
    );
    assert!(relaxed_seen, "the cat relaxed on the way (RELAX_STATE_ONE)\n{}", cat_goals(&srv, eid));
    assert_eq!(
        srv.player(N).sleeping_pos,
        Some(HEAD),
        "the owner was still asleep when the cat lay down\n{}",
        cat_goals(&srv, eid)
    );
}

/// The morning gift: one roll of `cat_morning_gift` drops as one item entity. The chance is forced to 1.0
/// so the level roll always pays (`Cat.giveMorningGift`).
#[test]
fn a_morning_gift_drops_one_item() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    let eid = summon_tame_cat(&mut srv, 1.5, 0.5);
    let before = item_count(&srv);
    cat::morning_gift(&mut srv.server, eid, 1.0);
    assert_eq!(item_count(&srv), before + 1, "one morning-gift roll drops one item");
}

/// `Cat.giveMorningGift` (`Cat`, 26.3): a leashed cat's teleport is centred on its leash
/// holder's block. The holder is the player at block (9, 201, -10), far from the cat's own block
/// (-9, 201, 8), so a cat-centred teleport can never land inside the holder's box.
#[test]
fn a_leashed_cats_morning_gift_teleports_around_its_holder() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 9.5, 201.0, -9.5);
    c.sync(&mut srv, 6);
    let eid = summon_tame_cat(&mut srv, -8.5, 8.5);
    let peid = srv.eid(N);
    match &mut srv.server.entity_of_mut(eid).expect("cat").data {
        EntData::Mob(m) => m.leash = Some(LeashData::to_entity(peid)),
        _ => panic!("the cat is a mob"),
    }
    let block = |srv: &TestServer| {
        let p = srv.server.entity_of(eid).expect("cat").pos;
        (p.x.floor() as i32, p.y.floor() as i32, p.z.floor() as i32)
    };
    let mut moved = false;
    for _ in 0..20 {
        let before = block(&srv);
        cat::morning_gift(&mut srv.server, eid, 1.0);
        let after = block(&srv);
        if after != before {
            moved = true;
            // Holder block (9, 201, -10): x and z lie within `nextInt(11) - 5` of it. The y draw
            // (`nextInt(5) - 2`) is only a start height: `randomTeleport` walks down to the ground
            // (`LivingEntity`), so y is not checked.
            assert!(
                (4..=14).contains(&after.0) && (-15..=-5).contains(&after.2),
                "the teleport landed around the holder, not the cat: {after:?}"
            );
        }
    }
    assert!(moved, "one of 20 morning-gift teleports moved the cat");
}

/// `CatSitOnBlockGoal` on a chest (`CatSitOnBlockGoal`): the cat walks to the chest, jumps onto
/// it (0.875 tall) and sets the sitting pose. This is the case the `is_pathfindable` fix unblocked:
/// with `ChestBlock.isPathfindable` false the chest is BLOCKED, so the pathfinder takes the jump-on
/// branch and the goal's arrival check passes.
#[test]
fn a_tame_cat_sits_on_a_closed_chest() {
    let (mut srv, _c) = boot_no_beds();
    srv.cmd("setblock 6 201 0 minecraft:chest");
    srv.tick();
    let eid = summon_tame_cat(&mut srv, 2.5, 0.5);
    // Wait for the pose AND for the cat to be standing on the chest: `isReachedTarget` can flip
    // while the cat is still rising, so the y check is what proves it climbed.
    let y_of = |s: &TestServer| -> f64 {
        s.server
            .overworld()
            .entities
            .iter()
            .find(|e| e.eid == eid)
            .and_then(|e| match &e.data {
                EntData::Mob(m) => Some(m.ai.state.pos.y),
                _ => None,
            })
            .unwrap_or(0.0)
    };
    let sat = tick_until(&mut srv, 400, |s| {
        cat_state(s, eid).is_some_and(|(_, _, sitting)| sitting) && y_of(s) > 201.9
    });
    assert!(sat.is_some(), "the cat climbed the chest and sat on it");
    let y = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| e.eid == eid)
        .and_then(|e| match &e.data {
            EntData::Mob(m) => Some(m.ai.state.pos.y),
            _ => None,
        })
        .expect("cat");
    assert!(y > 201.9, "the cat is on the chest, not beside it (y = {y:.2})");
}

/// Deterministic form of the intermittent `a_cat_relaxes_by_its_sleeping_owner...`
/// failure: a cat ALREADY sitting on the bed's foot (`CatSitOnBlockGoal`, p7)
/// when its owner falls asleep must still start `CatRelaxOnOwnerGoal` (p3).
///
/// Vanilla arbitration (`GoalSelector`): a goal that is not running
/// may start when `goalCanBeReplacedForAllFlags` holds for every flag it needs.
/// `CatRelaxOnOwnerGoal` sets NO flags (`Cat` — its constructor
/// only stores the cat), so the loop over `getFlags()` is empty and the
/// locked-flag test is vacuously true even while p7 owns `MOVE`/`JUMP`
/// (`MoveToBlockGoal`). p3 therefore starts CONCURRENTLY with p7 —
/// priority never enters into it, because `canBeReplacedBy` is only consulted
/// for flags the candidate actually claims.
///
/// A port that made the relax goal claim MOVE/JUMP would make this test fail
/// (p7 at priority 7 is not interruptible-by-priority from p3 at 3 in the
/// wrong direction, and more importantly p3 would then have to preempt a
/// running goal, which vanilla never asks it to do).
#[test]
fn a_sitting_cat_still_relaxes_when_its_owner_falls_asleep() {
    let (mut srv, mut c) = boot();
    srv.cmd("gamerule players_sleeping_percentage 101");
    // Day, owner awake: the cat walks onto the bed's foot and sits (p7).
    let eid = summon_tame_cat(&mut srv, 2.9, 0.5);
    let sat = tick_until(&mut srv, 800, |s| {
        cat_state(s, eid).is_some_and(|(_, _, sitting)| sitting)
    });
    assert!(sat.is_some(), "fixture: the cat sits on the bed foot while the owner is awake\n{}", cat_goals(&srv, eid));

    // Now the owner goes to bed. The sit goal keeps running (the bed is still a
    // valid target), and the relax goal must start anyway — it claims no flags.
    srv.cmd("time set 13000");
    srv.tick_n(2);
    c.place(&mut srv, FOOT, 1);
    c.sync(&mut srv, 2);
    assert_eq!(srv.player(N).sleeping_pos, Some(HEAD), "fixture: the owner sleeps");
    // The body must BE on the bed, not merely flagged asleep: vanilla's
    // `startSleeping` ends with `setPosToBed(bedPosition)`
    // (`LivingEntity`), so `blockPosition()` is the bed and
    // `CatRelaxOnOwnerGoal.canUse` reads the bed block there
    // (`Cat`). A sleeper left standing at its pre-sleep spot makes
    // that lookup read air and the goal never starts.
    let owner_pos = srv.player(N).pos;
    assert_eq!(
        (owner_pos.x.floor() as i32, owner_pos.y.floor() as i32, owner_pos.z.floor() as i32),
        (HEAD.x, HEAD.y, HEAD.z),
        "the sleeper's body is on the bed (setPosToBed)\n{}",
        cat_goals(&srv, eid)
    );

    // Track when (if ever) the owner's body leaves the bed: that is the state
    // `CatRelaxOnOwnerGoal.canUse` reads as `blockPosition()`
    // (`Cat`), independent of `sleeping_pos`.
    let mut left_at: Option<u32> = None;
    let mut t = 0u32;
    let lay = loop {
        if t >= 800 {
            break None;
        }
        srv.tick();
        t += 1;
        let p = srv.player(N);
        let on_bed = (p.pos.x.floor() as i32, p.pos.y.floor() as i32, p.pos.z.floor() as i32)
            == (HEAD.x, HEAD.y, HEAD.z);
        if !on_bed && left_at.is_none() {
            left_at = Some(t);
        }
        if cat_state(&srv, eid).is_some_and(|(lying, _, _)| lying) {
            break Some(t);
        }
    };
    assert!(
        lay.is_some(),
        "a cat already sitting on the bed must still relax and lie down beside its sleeping owner \
         (CatRelaxOnOwnerGoal claims no flags, so it runs concurrently with CatSitOnBlockGoal)\n\
         owner left the bed at tick {left_at:?} of 800; owner pos={:?} sleeping_pos={:?}\n{}",
        srv.player(N).pos,
        srv.player(N).sleeping_pos,
        cat_goals(&srv, eid)
    );
}
