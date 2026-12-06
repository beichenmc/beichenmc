//! `FollowOwnerGoal` (`FollowOwnerGoal`): a tamed pet at least 12 blocks from its owner
//! (`TamableAnimal.shouldTryTeleportToOwner`, `TamableAnimal`, `distSqr >= 144`) teleports to
//! a block around the owner (`TamableAnimal.teleportToAroundBlockPos`, `TamableAnimal`) on its
//! timed tick. The goal does not run while `unableToMoveToOwner()` (`TamableAnimal`), which
//! includes an owner who is a spectator.

use beichen_testkit::{FakeClient, TestServer};

const N: &str = "PetTeleportT";
/// A teleport lands within `xd, zd ∈ [-3, 3]` of the owner's block (`TamableAnimal`), so at most
/// about 4.3 blocks from its feet, plus up to a block of settling. A walk from 16 blocks in 10 ticks cannot get
/// this close, so 6 separates a teleport from a walk.
const TELEPORT_GAP: f64 = 6.0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    c.sync(&mut srv, 4);
    (srv, c)
}

/// The owner's uuid as the NBT int array a tamed animal stores.
fn owner_nbt(srv: &TestServer) -> String {
    let u = srv.player(N).identity.uuid.as_u128();
    format!("[I;{},{},{},{}]", (u >> 96) as u32 as i32, (u >> 64) as u32 as i32, (u >> 32) as u32 as i32, u as u32 as i32)
}

/// Summons a tamed wolf owned by the test player at `at`, found by its tag.
fn summon_pet_wolf(srv: &mut TestServer, at: &str, tag: &str) -> i32 {
    let owner = owner_nbt(srv);
    let out = srv.cmd(&format!(
        "summon minecraft:wolf {at} {{Tags:[\"{tag}\"],Tame:1b,Sitting:0b,Owner:{owner}}}"
    ));
    assert!(out.contains("Summoned"), "wolf summon: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:wolf" && e.tags.iter().any(|t| t == tag))
        .map(|e| e.eid)
        .expect("the wolf by tag")
}

/// Horizontal distance from the wolf to the test player.
fn gap_to_owner(srv: &TestServer, eid: i32) -> f64 {
    let w = srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("wolf").pos;
    let o = srv.player(N).pos;
    ((w.x - o.x).powi(2) + (w.z - o.z).powi(2)).sqrt()
}

#[test]
fn a_pet_twelve_blocks_away_teleports_next_to_its_owner() {
    let (mut srv, _c) = boot();
    // 16 blocks away on the platform, read before any tick: beyond the 12-block threshold (`distSqr >= 144`).
    let wolf = summon_pet_wolf(&mut srv, "0.5 201.0 16.5", "far");
    assert!(gap_to_owner(&srv, wolf) > 12.0, "the wolf starts far away");

    // The goal's first timed tick teleports it; walking 16 blocks would take far longer than 10 ticks.
    srv.tick_n(10);
    let gap = gap_to_owner(&srv, wolf);
    assert!(gap <= TELEPORT_GAP, "the wolf teleported next to its owner, {gap:.2} blocks away");
}

#[test]
fn a_spectating_owner_is_not_teleported_to_but_a_survival_owner_is() {
    let (mut srv, _c) = boot();

    // `unableToMoveToOwner` covers a spectator owner (`TamableAnimal`): set before the wolf exists,
    // so no teleport can have happened yet.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    let wolf = summon_pet_wolf(&mut srv, "0.5 201.0 16.5", "spec");
    srv.tick_n(20);
    assert!(gap_to_owner(&srv, wolf) > 10.0, "a spectating owner gets no teleport");

    // The wolf may have wandered inside the 10-block start distance (`FollowOwnerGoal.canUse`), so put it
    // back 16 blocks out; the survival check then starts from the same place as the first test.
    srv.server.entity_of_mut(wolf).expect("wolf").pos = mc_data::math::Vec3::new(0.5, 201.0, 16.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tick_n(10);
    assert!(gap_to_owner(&srv, wolf) <= TELEPORT_GAP, "the survival owner is teleported to");
}

/// The wolf's feet position (`Entity.position()`), not the store's box centre.
fn feet_y(srv: &TestServer, eid: i32) -> f64 {
    srv.server.overworld().entities.iter().find(|e| e.eid == eid).expect("wolf").feet_pos().y
}

/// `TamableAnimal.canTeleportTo` (`TamableAnimal`) accepts a cell only when its path type is
/// `WALKABLE`: an open cell over a solid floor. The pet is snapped to `y` as its FEET, so it lands on
/// the owner's floor, not one block above it, and not sunk into it.
#[test]
fn a_teleported_pet_lands_with_its_feet_on_the_floor() {
    let (mut srv, _c) = boot();
    // 14 blocks away inside the stone platform (floor at y = 200, feet at 201): past the 12-block threshold.
    let wolf = summon_pet_wolf(&mut srv, "0.5 201.0 14.5", "land");
    assert!(gap_to_owner(&srv, wolf) > 12.0, "the wolf starts far away");
    let mut landed = None;
    for _ in 0..10 {
        srv.tick();
        if gap_to_owner(&srv, wolf) <= TELEPORT_GAP {
            landed = Some(feet_y(&srv, wolf));
            break;
        }
    }
    let y = landed.expect("the wolf teleported next to its owner");
    assert!((y - 201.0).abs() < 0.05, "the wolf's feet are on the floor at 201.0, not {y}");
}

/// The same check refuses every cell whose floor is air (`WalkNodeEvaluator.getPathTypeStatic` reads `OPEN` there,
/// `WalkNodeEvaluator`): an owner on a one-block pad over a void has no cell around it to teleport to, so
/// the pet stays where it is instead of landing in mid-air.
#[test]
fn a_pet_is_not_teleported_over_a_void() {
    let (mut srv, _c) = boot();
    // Remove the bedrock and stone floor within 8 blocks of the owner, leaving only the pad under their feet.
    srv.cmd("fill -8 199 -8 8 200 8 minecraft:air");
    srv.cmd("setblock 0 200 0 minecraft:stone");
    let wolf = summon_pet_wolf(&mut srv, "0.5 201.0 14.5", "void");
    assert!(gap_to_owner(&srv, wolf) > 12.0, "the wolf starts far away");
    srv.tick_n(20);
    let gap = gap_to_owner(&srv, wolf);
    assert!(gap > 10.0, "no walkable cell around the owner, so the wolf stays out, {gap:.2} blocks away");
}

/// Summons a pet wolf at each of `at`, ticks 12 times and returns the feet of every wolf that teleported next to the owner.
fn landings(srv: &mut TestServer, at: &[String]) -> Vec<mc_data::math::Vec3> {
    let wolves: Vec<i32> = at.iter().enumerate().map(|(i, p)| summon_pet_wolf(srv, p, &format!("b{i}"))).collect();
    let mut landed: Vec<Option<mc_data::math::Vec3>> = vec![None; wolves.len()];
    for _ in 0..12 {
        srv.tick();
        for (i, &w) in wolves.iter().enumerate() {
            if landed[i].is_none() && gap_to_owner(srv, w) <= TELEPORT_GAP {
                landed[i] = srv.server.overworld().entities.iter().find(|e| e.eid == w).map(|e| e.feet_pos());
            }
        }
    }
    landed.into_iter().flatten().collect()
}

/// `CollisionGetter.noCollision(entity, box)` also rejects a box that meets the world border's collision shape
/// (`CollisionGetter`), which `TamableAnimal.canTeleportTo` goes through (`TamableAnimal`).
/// The shape counts only when `WorldBorder.isInsideCloseToBorder(source, box)` holds (`WorldBorder`), read at
/// the PET's position: inside the border and within twice the box's larger half-extent (at least 1) of a wall. Here the
/// border is 15 wide, the owner stands 2.5 blocks from its west wall and each pet 0.3 from its east wall, so the shape
/// is on and the cells 3 blocks west of the owner (box centre 0.5 beyond the wall) are refused. No pet may land across it.
#[test]
fn a_pet_inside_the_border_near_a_wall_never_lands_across_it() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 5.5 5.5");
    srv.cmd("worldborder set 15");
    let at: Vec<String> = (0..12).map(|i| format!("12.7 201.0 {:.1}", 0.5 + f64::from(i) * 0.8)).collect();
    let teleported = landings(&mut srv, &at);
    assert!(teleported.len() >= 6, "most of the pets teleported ({} of 12)", teleported.len());
    // The border spans x, z in [-2, 13]; a wolf's box is 0.6 wide.
    for p in teleported {
        let inside = |v: f64| v - 0.3 >= -2.0 - 1.0e-6 && v + 0.3 <= 13.0 + 1.0e-6;
        assert!(inside(p.x) && inside(p.z), "a pet landed with its box across the border at ({:.2}, {:.2})", p.x, p.z);
    }
}

/// The same shape is off for a pet far outside the wall (its position fails the `isWithinBounds(x, z, bbMax)` half of
/// `isInsideCloseToBorder`), so vanilla lets it land across the wall: a 5-wide border around the owner and pets 12+ blocks
/// beyond it. Some of the cells 3 blocks to the side of the owner straddle the wall, and some pets must land there.
#[test]
fn a_pet_far_outside_the_border_is_not_border_blocked() {
    let (mut srv, _c) = boot();
    srv.cmd("worldborder center 0.5 0.5");
    srv.cmd("worldborder set 5");
    let at: Vec<String> = (0..22).map(|i| format!("{:.1} 201.0 14.5", -5.0 + f64::from(i) * 0.9)).collect();
    let teleported = landings(&mut srv, &at);
    assert!(teleported.len() >= 11, "most of the pets teleported ({} of 22)", teleported.len());
    let across = |v: f64| v - 0.3 < -2.0 - 1.0e-6 || v + 0.3 > 3.0 + 1.0e-6;
    assert!(
        teleported.iter().any(|p| across(p.x) || across(p.z)),
        "some pet should land across the wall, where vanilla's border shape is off for it: {teleported:?}"
    );
}
