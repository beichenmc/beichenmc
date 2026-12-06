//! The shared tamable goals on the species channel: `SitWhenOrderedToGoal`, `FollowOwnerGoal` and
//! `BegGoal` (`SitWhenOrderedToGoal`, `FollowOwnerGoal`, `BegGoal`). Each reads the
//! generic `TamableView` that `pets::fill_tamable` fills for wolf, cat and parrot, so one
//! implementation serves all three.
//!
//! What is asserted: a wolf and a parrot ordered to sit keep their pose and do not move; a pet that
//! is not ordered to sit follows its owner when the owner walks away; a wolf looks at a player
//! holding a bone and stops when the bone is put away.

use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};

const N: &str = "PetGoals";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.cmd("gamerule spawn_mobs false");
    (srv, c)
}

/// The `Owner` int array of the connected player's UUID.
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    let w = [(u >> 96) as u32, (u >> 64) as u32, (u >> 32) as u32, u as u32];
    format!("[I;{},{},{},{}]", w[0] as i32, w[1] as i32, w[2] as i32, w[3] as i32)
}

fn summon(srv: &mut TestServer, kind: &str, x: f64, z: f64, nbt: &str) -> i32 {
    let before: std::collections::HashSet<i32> =
        srv.server.overworld().entities.iter().map(|e| e.eid).collect();
    let (x, z) = (coord(x), coord(z));
    let out = srv.cmd(&format!("summon {kind} {x} 201.0 {z} {{{nbt}}}"));
    assert!(out.contains("Summoned"), "summon {kind}: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == kind)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("{kind} missing after summon"))
}

/// `(pos, sitting_pose_or_order, interested)` for the pet at `eid`.
fn pet_state(srv: &TestServer, eid: i32) -> Option<((f64, f64, f64), bool, bool)> {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid && !e.removed).and_then(|e| {
        let EntData::Mob(m) = &e.data else { return None };
        let pos = (m.ai.state.pos.x, m.ai.state.pos.y, m.ai.state.pos.z);
        let (pose, interested) = match &m.variant {
            MobVariant::Wolf { sitting, interested, .. } => (*sitting, *interested),
            MobVariant::Parrot { sitting, .. } => (*sitting, false),
            MobVariant::Cat { sitting, sitting_pose, .. } => (*sitting || *sitting_pose, false),
            _ => return None,
        };
        Some((pos, pose, interested))
    })
}

/// A tamed wolf ordered to sit keeps the ordered flag and does not wander off.
#[test]
fn a_sitting_wolf_keeps_its_order_and_stays() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:wolf", 2.5, 0.5, &format!("Tame:1b,Sitting:1b,Owner:{owner}"));
    srv.tick_n(4);
    let start = pet_state(&srv, eid).expect("wolf").0;
    srv.tick_n(120);
    let (pos, pose, _) = pet_state(&srv, eid).expect("wolf");
    assert!(pose, "the ordered-to-sit flag stays on (`SitWhenOrderedToGoal.canContinueToUse`)");
    let moved = (pos.0 - start.0).abs() + (pos.2 - start.2).abs();
    assert!(moved < 0.6, "a sitting wolf does not walk away (moved {moved:.2})");
}

/// A tamed parrot ordered to sit behaves the same, through the same generic goal.
#[test]
fn a_sitting_parrot_keeps_its_order() {
    let (mut srv, _c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:parrot", 2.5, 0.5, &format!("Tame:1b,Sitting:1b,Owner:{owner}"));
    srv.tick_n(60);
    let (_, pose, _) = pet_state(&srv, eid).expect("parrot");
    assert!(pose, "the parrot stays ordered to sit");
}

/// A tamed wolf that is not sitting follows its owner: the owner walks past the 10-block start
/// distance and the wolf closes the gap to the 2-block stop distance.
#[test]
fn a_free_wolf_follows_its_owner() {
    let (mut srv, mut c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:wolf", 1.5, 0.5, &format!("Tame:1b,Owner:{owner}"));
    srv.tick_n(4);
    // The wolf starts beside the owner, so `FollowOwnerGoal.canUse` correctly refuses; move the
    // owner 10.4 blocks from the wolf (1.5 -> 11.9): past the 10-block start distance (`canUse` refuses
    // while `distanceToSqr < 10²`, `FollowOwnerGoal`), under the 12-block teleport distance
    // (`TamableAnimal.shouldTryTeleportToOwner`, 144 = 12²).
    srv.tp(N, 11.9, 201.0, 0.5);
    c.sync(&mut srv, 2);
    let mut closest = f64::MAX;
    let mut followed = false;
    for _ in 1..=400u32 {
        srv.tick();
        let (p, _, _) = pet_state(&srv, eid).expect("wolf");
        let o = srv.player(N).pos;
        let gap = ((p.0 - o.x).powi(2) + (p.2 - o.z).powi(2)).sqrt();
        closest = closest.min(gap);
        if gap <= 2.5 {
            followed = true;
            break;
        }
    }
    assert!(followed, "the wolf walked to within the 2-block stop distance (closest {closest:.2})");
}

/// A wolf looks at a player holding a bone: `BegGoal` raises `isInterested` and lowers it when the
/// bone is put away.
#[test]
fn a_wolf_begs_at_a_bone_and_stops_when_it_is_gone() {
    let (mut srv, mut c) = boot();
    let owner = owner_nbt(&srv);
    let eid = summon(&mut srv, "minecraft:wolf", 2.5, 0.5, &format!("Tame:1b,Owner:{owner}"));
    srv.cmd(&format!("give {N} minecraft:bone 1"));
    c.sync(&mut srv, 2);
    srv.tick_n(10);
    let (_, _, interested) = pet_state(&srv, eid).expect("wolf");
    assert!(interested, "the wolf is interested while the player holds a bone");

    srv.cmd(&format!("clear {N}"));
    c.sync(&mut srv, 2);
    srv.tick_n(120);
    let (_, _, interested) = pet_state(&srv, eid).expect("wolf");
    assert!(!interested, "the interest drops once the bone is gone");
}
