//! `Player.updatePlayerPose` / `Entity.updateSwimming` against the packets the
//! real vanilla client sends.
//!
//! Playtest bug 7: sprinting underwater never entered the swimming pose (the
//! player stayed 2 blocks tall and rendered standing), and a crawl under a
//! trapdoor was animated by the client but rejected by the server, which
//! pushed the player back out of the 1-block gap.
//!
//! Vanilla anchors: `Entity.updateSwimming` (`Entity`),
//! `Player.updatePlayerPose` (`Player`), `getDesiredPose`
//! `canPlayerFitWithinBlocksAndEntitiesWhen`,
//! `Entity.isVisuallySwimming` (`Entity`), the shared flag
//! `DATA_SHARED_FLAGS` bit 4, and `getDimensions(pose)` via `Avatar`'s
//! `POSE_DIMENSIONS`.

use beichen_player::pose;
use beichen_player::shared_flags;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::metadata::EntityDataValue;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PoseBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

fn swimming_flag(srv: &TestServer) -> bool {
    srv.player(N).shared_flag_bits & shared_flags::SWIMMING != 0
}

/// A water column deep enough for the player's eyes to be submerged.
fn fill_water(srv: &mut TestServer, y0: i32, y1: i32) {
    srv.cmd(&format!("fill 0 {} 0 1 {} 1 minecraft:water", y0, y1));
    srv.tick_n(3);
}

/// `Entity.updateSwimming` (`Entity`): sprinting with the EYES
/// underwater sets `DATA_SHARED_FLAGS` bit 4 and the pose becomes SWIMMING —
/// the bug was that the pose never left STANDING, so the player kept the
/// 1.8-tall box.
#[test]
fn sprinting_underwater_enters_the_swimming_pose() {
    let (mut srv, mut c) = boot();
    // A 3-deep pool at y 201..=203 so the feet and the eyes are both wet.
    fill_water(&mut srv, 201, 203);
    // The player drops into the water.
    c.move_to(&mut srv, 0.5, 201.0, 0.5, false);
    c.sync(&mut srv, 4);
    // START_SPRINTING (player_command action 1), then the input packet the
    // client sends while sprinting.
    c.player_command(&mut srv, 1, 0);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);

    assert!(
        swimming_flag(&srv),
        "sprinting with the eyes underwater sets the swim shared flag"
    );
    assert_eq!(
        srv.player(N).pose,
        pose::SWIMMING,
        "the pose follows the swim flag (`getDesiredPose`, Player)"
    );
    // `getDimensions(SWIMMING)` is 0.6 x 0.6, not the standing 1.8.
    let box_ = beichen_player::movement::player_box(pose::SWIMMING, srv.player(N).pos);
    assert!(
        (box_.max_y - box_.min_y - 0.6).abs() < 1e-9,
        "the swimming box is 0.6 tall (got {})",
        box_.max_y - box_.min_y
    );
}

/// Leaving the water clears the flag and the pose returns to STANDING.
#[test]
fn leaving_the_water_ends_the_swim_pose() {
    let (mut srv, mut c) = boot();
    fill_water(&mut srv, 201, 203);
    c.move_to(&mut srv, 0.5, 201.0, 0.5, false);
    c.player_command(&mut srv, 1, 0);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    assert!(swimming_flag(&srv), "in the water first");

    // Out onto dry land. The server teleports (an accepted move out of the
    // pool needs the client to swim out first, which is a multi-second
    // sequence); the FLAG is what this test is about, and it must clear on the
    // next input refresh once the feet are dry.
    srv.tp(N, 8.5, 201.0, 8.5);
    c.sync(&mut srv, 3);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    assert!(
        !swimming_flag(&srv),
        "the flag clears out of the water (pos {:?})",
        srv.player(N).pos
    );
    assert_ne!(
        srv.player(N).pose,
        pose::SWIMMING,
        "and the pose is not swimming"
    );
}

/// The crawl fix: in a gap too short for the standing box (but tall enough for
/// the crouching one) the client's move must be ACCEPTED and the pose must
/// become CROUCHING.
///
/// This is the "invisible wall": before the fix `handleMovePlayer`'s
/// `isEntityCollidingWithAnythingNew` saw the 1.8 box hit the ceiling and
/// rejected the move, while the client had already animated the crawl.
///
/// Vanilla falls to `SWIMMING` when even `CROUCHING` does not fit
/// (`Player`). This is the REAL bug case: a gap too short for
/// the 1.5 crouching box, so the pose must become SWIMMING (0.6 tall). The
/// old code only ever wrote CROUCHING/STANDING from the shift key, so it kept
/// the 1.5 crouching box — and in a 1-block gap even that collides, which is
/// what rejected the move.
#[test]
fn a_crawl_under_a_trapdoor_is_accepted() {
    let (mut srv, mut c) = boot();
    // A 1-block gap: neither the standing 1.8 nor the crouching 1.5 fits, so
    // vanilla's ladder lands on SWIMMING (0.6). The old shift-only code kept
    // CROUCHING and the move was rejected.
    srv.cmd("fill -3 202 -3 3 202 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:air");
    srv.tick_n(3);
    let start = Vec3::new(0.5, 201.0, 0.5);
    srv.tp(N, start.x, start.y, start.z);
    c.sync(&mut srv, 4);

    // The client holds shift (START_SPRINTING not needed; shift is the
    // crouch input) and moves along the gap, exactly as the real client does.
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 2);
    c.move_to(&mut srv, 2.5, 201.0, 0.5, true);
    c.sync(&mut srv, 4);

    let p = srv.player(N);
    assert!(
        (p.pos.x - 2.5).abs() < 0.6,
        "the server accepted the crawl move (x = {}, wanted ~2.5 — a rejection \
         teleports back to 0.5)",
        p.pos.x
    );
    assert_eq!(
        p.pose,
        pose::SWIMMING,
        "a 1-block gap forces SWIMMING (0.6x0.6): neither STANDING nor CROUCHING fits"
    );
    // The 0.6 box is what makes the move legal.
    let b = beichen_player::movement::player_box(p.pose, p.pos);
    assert!(
        (b.max_y - b.min_y - 0.6).abs() < 1e-9,
        "the swimming box is 0.6 tall (got {})",
        b.max_y - b.min_y
    );
}

// ---------------------------------------------------------------------------
// The observer's view: what vanilla puts on the wire for OTHER players
// ---------------------------------------------------------------------------
//
// The two tests above assert server state through the subject's own client.
// A player is never told its OWN pose (`ClientboundSetEntityDataPacket` goes
// to `sendToTrackingPlayersAndSelf` — `ServerEntity` — but the
// live client drives its own pose locally, so the wire evidence for row 7 is
// what an OBSERVER receives). That is the packet the playtest bug was about:
// the other 26.2 clients in the water never saw the swim pose, so the player
// rendered standing.

/// The last `SetEntityData` entry at `index` this client saw for player `eid`.
fn last_entry(c: &FakeClient, eid: i32, index: u8) -> Option<EntityDataValue> {
    c.all::<wp::SetEntityData>()
        .into_iter()
        .filter(|m| m.id == eid)
        .flat_map(|m| m.items)
        .filter(|it| it.index == index)
        .map(|it| it.value)
        .next_back()
}

/// The last `SetEntityData` index `index` this client saw for `eid`, as a pose.
fn last_pose(c: &FakeClient, eid: i32) -> Option<i32> {
    match last_entry(c, eid, beichen_player::meta::POSE) {
        Some(EntityDataValue::Pose(p)) => Some(p),
        _ => None,
    }
}

/// The last shared-flags byte this client saw for `eid`.
fn last_flags(c: &FakeClient, eid: i32) -> Option<u8> {
    match last_entry(c, eid, beichen_player::meta::SHARED_FLAGS) {
        Some(EntityDataValue::Byte(b)) => Some(b as u8),
        _ => None,
    }
}

/// Row 7, the wire half: an OBSERVER must receive `DATA_SHARED_FLAGS` bit 4 and
/// `DATA_POSE = SWIMMING` for a sprint-swimming player.
///
/// Vanilla's chain: `Entity.baseTick` → `updateSwimming`
/// (`Entity`) sets the shared flag via `setSwimming`
/// `Player.tick` → `updatePlayerPose`
/// (`Player`) sets `DATA_POSE` through `setPose`
/// (`Entity`), and `ServerEntity.sendChanges` ships the dirty
/// entries to trackers (`ServerEntity`). The client renders the
/// swim animation from `DATA_POSE` and the 0.6 box from `getDimensions(pose)`,
/// so a server that never sends it leaves the player visibly standing.
#[test]
fn an_observer_sees_the_swimming_pose_and_flag() {
    let (mut srv, mut c) = boot();
    let mut obs = FakeClient::connect(&mut srv, "PoseObs");
    srv.tp("PoseObs", 0.5, 201.0, 3.5);
    obs.sync(&mut srv, 4);
    let eid = srv.eid(N);

    fill_water(&mut srv, 201, 203);
    c.move_to(&mut srv, 0.5, 201.0, 0.5, false);
    c.player_command(&mut srv, 1, 0);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);

    assert_eq!(
        srv.player(N).pose,
        pose::SWIMMING,
        "precondition: the server entered the swim pose"
    );
    let flags = last_flags(&obs, eid).expect("the observer is sent the player's shared flags");
    assert!(
        flags & shared_flags::SWIMMING != 0,
        "an observer receives shared-flag bit 4 while the player swims (flags={flags:#04x})"
    );
    assert_eq!(
        last_pose(&obs, eid),
        Some(pose::SWIMMING),
        "an observer receives DATA_POSE = SWIMMING (3); the client renders the \
         swim animation and the 0.6-tall box from exactly this entry"
    );

    // And the exit: out of the water the flag and the pose go back.
    srv.tp(N, 8.5, 201.0, 8.5);
    c.sync(&mut srv, 3);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);
    let flags = last_flags(&obs, eid).expect("flags");
    assert!(
        flags & shared_flags::SWIMMING == 0,
        "the observer sees the swim flag clear out of the water (flags={flags:#04x})"
    );
    assert_ne!(
        last_pose(&obs, eid),
        Some(pose::SWIMMING),
        "and the observed pose leaves SWIMMING"
    );
}

/// Row 7's other half: a crawling player moving through a 1-block gap must be
/// accepted WITHOUT a correction teleport.
///
/// `a_crawl_under_a_trapdoor_is_accepted` asserts the server's position; this
/// asserts the WIRE, which is what the player experiences: a rejected move
/// sends `ClientboundPlayerPositionPacket` (the `teleport(...)` on the failure
/// branch of `ServerGamePacketListenerImpl.handleMovePlayer`), and
/// the client snaps back — "the server pushes the player back out".
///
/// The move is validated against the CURRENT pose's box:
/// `isEntityCollidingWithAnythingNew` reads `entity.getBoundingBox()`
///  and `noBlocksAround` the same, both of which are
/// the pose dimensions after `Entity.onSyncedDataUpdated(DATA_POSE)` →
/// `refreshDimensions` (`Entity`). With the standing 1.8 box the
/// gap collides and every crawl packet is answered with a teleport.
#[test]
fn a_crawl_through_a_gap_is_not_corrected() {
    let (mut srv, mut c) = boot();
    let mut obs = FakeClient::connect(&mut srv, "CrawlObs");
    srv.tp("CrawlObs", 3.5, 201.0, 4.5);
    obs.sync(&mut srv, 4);
    let eid = srv.eid(N);

    // A 1-block gap (the ceiling at y=202, the floor at y=200), and the player
    // at the entrance.
    srv.cmd("fill -3 202 -3 3 202 3 minecraft:stone");
    srv.cmd("fill -3 201 -3 3 201 3 minecraft:air");
    srv.cmd("fill -3 200 -3 3 200 3 minecraft:stone");
    srv.tick_n(3);
    let start = Vec3::new(0.5, 201.0, 0.5);
    srv.tp(N, start.x, start.y, start.z);
    c.sync(&mut srv, 4);
    obs.sync(&mut srv, 4);

    // Hold shift (the crawl input) and walk along the gap in half-block steps,
    // as a real client does — one big claim would be a speed-check teleport,
    // not the collision rejection under test.
    c.input(&mut srv, false, true);
    c.sync(&mut srv, 2);
    c.clear_journal();
    let mut x = start.x;
    for _ in 0..8 {
        x += 0.25;
        c.move_to(&mut srv, x, 201.0, 0.5, true);
        c.sync(&mut srv, 2);
    }
    obs.sync(&mut srv, 4);

    // 1. No correction teleport came back to the moving client: every
    //    `PlayerPosition` inside the crawl window would snap it to the server's
    //    authoritative box, i.e. push it back out of the gap.
    let corrections = c.all::<wp::PlayerPosition>();
    assert!(
        corrections.is_empty(),
        "a crawling player must not be teleported back: {} correction(s), first at {:?}",
        corrections.len(),
        corrections.first().map(|p| p.change.pos)
    );
    // 2. And the server really moved it (a "no teleport because nothing was
    //    accepted" pass would be vacuous).
    let p = srv.player(N);
    assert!(
        p.pos.x > 1.5,
        "the crawl was accepted (x = {}, wanted > 1.5)",
        p.pos.x
    );
    assert_eq!(
        p.pose,
        pose::SWIMMING,
        "a 1-block gap forces SWIMMING: neither the 1.8 standing nor the 1.5 \
         crouching box fits"
    );
    // 3. The observer is told the pose (same packet as above, now from the
    //    crawl path) — otherwise the other players still see a standing player
    //    gliding through a 1-block gap.
    assert_eq!(
        last_pose(&obs, eid),
        Some(pose::SWIMMING),
        "the observer sees the crawl pose"
    );

    // 4. Standing back up outside the gap works: the pose must be able to grow
    //    again, or the player would be stuck 0.6 tall forever.
    srv.tp(N, 8.5, 201.0, 8.5);
    c.sync(&mut srv, 3);
    c.input(&mut srv, false, false);
    c.sync(&mut srv, 4);
    assert_either_standing_or_crouching(srv.player(N).pose);
}

/// Out of the gap, with no shift and no water, the pose is STANDING (a client
/// that held shift would be CROUCHING; both prove the low pose is left).
fn assert_either_standing_or_crouching(p: i32) {
    assert!(
        p == pose::STANDING || p == pose::CROUCHING,
        "out of the gap the pose grows back (got {p})"
    );
}

/// `Entity.updateSwimming` / `Player.updateSwimming`: a spectator never enters
/// or retains the swimming shared flag in water (otherwise sprinting underwater
/// triggers the swim flag and a speed stumble).
#[test]
fn spectator_cannot_enter_or_keep_swimming_in_water() {
    let (mut srv, mut c) = boot();
    fill_water(&mut srv, 201, 203);
    c.move_to(&mut srv, 0.5, 201.0, 0.5, false);
    c.sync(&mut srv, 4);

    // First verify switching into spectator clears an already-active swim flag.
    c.player_command(&mut srv, 1, 0);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    assert!(swimming_flag(&srv), "precondition: survival sprint underwater swims");

    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SPECTATOR;
    c.sync(&mut srv, 4);
    assert!(
        !swimming_flag(&srv),
        "switching to spectator in water must clear the swimming flag"
    );
    assert_ne!(
        srv.player(N).pose,
        pose::SWIMMING,
        "spectator must not keep the SWIMMING pose"
    );

    // Sprinting underwater while already in spectator must not re-enable swimming.
    c.player_command(&mut srv, 1, 0);
    c.input(&mut srv, true, false);
    c.sync(&mut srv, 4);
    assert!(
        !swimming_flag(&srv),
        "spectator sprinting underwater must never enter the swimming state"
    );
}
