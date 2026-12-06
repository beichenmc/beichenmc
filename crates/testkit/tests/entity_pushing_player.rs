//! A mob pushing a ServerPlayer writes the impulse into the player's motion,
//! sends them `ClientboundSetEntityMotion`, and still leaves their position
//! client-authoritative.
//!
//! Vanilla: `LivingEntity.pushEntities` → `Entity.push(entity)` adds to the
//! target's deltaMovement through `Entity.push(double,double,double)`
//! (`Entity`). For a ServerPlayer the position and `onGround`
//! stay client-authoritative (`ServerPlayer` never travels with its
//! deltaMovement), but the WRITE happens, is observable through
//! `/data get entity <p> Motion`, and is what the tracker sends as
//! `ClientboundSetEntityMotion`.
//!
//! Dedicated-oracle measurement (vanilla 26.2, survival player standing still
//! at 0.5/201/0.5): with no mob nearby `Motion` is `[0.0, -0.0784, 0.0]`
//! (the `travelInAir` gravity tail) and `OnGround` stays `1b`; with a
//! `{NoAI:1b}` zombie summoned at 0.6/201/0.5 it becomes
//! `[-0.0655…, -0.0784, 0.0]` while `Pos` and `OnGround` do not change.
//!
//! The port used to suppress the write, because `p.delta` doubled as the
//! move-validation `expectedDist` (`play.rs`) and `server.rs` advanced it
//! through the `travelInAir` friction tail: charging a push there made a legal
//! client walk fail `moved too quickly` (`a_pressed_player_can_still_walk`).
//! The two roles are now separate fields — `Player::delta` (displayed Motion)
//! and `Player::expected_dist` (the validator's yardstick, cleared each tick) —
//! so the push is written per vanilla and a pressed player still walks.
//!
//! `Parrot.doPush` (`Parrot`) goes further and skips players
//! entirely, so a parrot contributes nothing at all — pinned below.

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "PushedBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    (srv, c)
}

/// Does the client ever receive `set_entity_motion` for the player?
fn motion_packets(c: &FakeClient, eid: i32) -> usize {
    c.all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|m| m.id == eid)
        .count()
}

/// A parrot standing on the player pushes neither its delta nor its position.
///
/// `Parrot.doPush` (`Parrot`) skips players outright: a parrot
/// reaches `Entity.push(Entity)` for every candidate EXCEPT a Player, so it
/// contributes no impulse and no motion packet. (A zombie in the same spot
/// does both — see the test below.)
#[test]
fn a_parrot_pushing_a_player_leaves_position_and_on_ground_alone() {
    let (mut srv, c) = boot();
    let before_pos = srv.player(N).pos;
    let before_ground = srv.player(N).on_ground;
    let eid = srv.player(N).eid;

    // Summon the parrot INSIDE the player's box so `pushEntities` sees it as a
    // neighbour and would push if it could.
    srv.cmd(&format!(
        "summon minecraft:parrot {} {} {} {{Tame:1b,Variant:0b}}",
        before_pos.x + 0.1,
        before_pos.y,
        before_pos.z + 0.1
    ));
    srv.tick_n(40);

    let after = srv.player(N);
    assert_eq!(after.pos, before_pos, "a parrot must not move the player");
    assert_eq!(
        after.on_ground, before_ground,
        "nor clear its onGround (the shoulder gate)"
    );
    // `Parrot.doPush` skips players, so the parrot adds no horizontal delta at
    // all. The bound is 1e-6 against a real impulse of 0.05..0.065
    // (`Entity.push`'s 0.05 scale, Entity) — five orders of
    // magnitude apart — because the per-tick horizontal friction leaves
    // ~1e-10 of float residue on an otherwise-zero delta.
    assert!(
        after.delta.x.abs() < 1.0e-6,
        "a parrot adds no push to x (delta = {:?})",
        after.delta
    );
    assert!(
        after.delta.z.abs() < 1.0e-6,
        "a parrot adds no push to z (delta = {:?})",
        after.delta
    );
    assert_eq!(
        motion_packets(&c, eid),
        0,
        "a parrot pushes nothing, so its client is told nothing"
    );
}

/// The generic case: any mob (here a zombie) standing on the player writes the
/// push into the player's Motion and sends them the motion packet, while never
/// moving them — the `add_delta` player path, independent of the parrot
/// override.
#[test]
fn a_zombie_pushing_a_player_writes_its_motion() {
    let (mut srv, mut c) = boot();
    let before_pos = srv.player(N).pos;
    let before_ground = srv.player(N).on_ground;
    let eid = srv.player(N).eid;

    srv.cmd(&format!(
        "summon minecraft:zombie {} {} {} {{NoAI:1b}}",
        before_pos.x + 0.1,
        before_pos.y,
        before_pos.z + 0.1
    ));
    c.sync(&mut srv, 40);

    let after = srv.player(N);
    assert_eq!(after.pos, before_pos, "a mob must not move the player");
    assert_eq!(after.on_ground, before_ground, "nor clear its onGround");
    // Vanilla writes this push into the player's `Motion`: oracle, a zombie at
    // +0.1 x/z turns `[0, -0.0784, 0]` into `[-0.0655…, -0.0784, 0]` while
    // `Pos` stays put. The impulse points AWAY from the zombie, so x is
    // negative here.
    assert!(
        after.delta.x < -1.0e-3,
        "the push lands in the player's Motion, away from the zombie (delta = {:?})",
        after.delta
    );
    assert!(
        after.delta.x.abs() < 0.2,
        "and it is the vanilla impulse, not a teleport-sized one (delta = {:?})",
        after.delta
    );
    // `Entity.push` sets `needsSync`, not `hurtMarked` (`Entity`),
    // so `ServerEntity.sendChanges` sends the motion with
    // `sendToTrackingPlayers` — to everyone EXCEPT the entity itself
    // (`ServerEntity`). Measured on the dedicated oracle: with a
    // zombie overlapping the player, every `entity_velocity` on the wire is
    // addressed to the ZOMBIE and the player receives none. So the pushed
    // player must NOT be sent motion; a packet here would be the divergence the
    // `crowd` packet_diff scenario catches.
    assert_eq!(
        motion_packets(&c, eid),
        0,
        "Entity.push does not set hurtMarked, so the pushed player is not sent its own motion"
    );
}

/// The player's own legal moves keep working with a mob pressed against them —
/// the symptom of the bug was exactly that they did not.
///
/// The push is applied server-side between the client's packets, so charging it
/// to the validator's `expectedDist` made the next legal walk look like a speed
/// hack and the correction teleport snapped it back. With the split
/// (`Player::delta` vs `Player::expected_dist`) the walk lands AND no
/// `ClientboundPlayerPosition` correction is sent.
#[test]
fn a_pressed_player_can_still_walk() {
    let (mut srv, mut c) = boot();
    srv.cmd("summon minecraft:zombie 0.6 201.0 0.5 {NoAI:1b}");
    srv.tick_n(10);
    // The zombie really is pressing: the push is in the player's motion.
    assert!(
        srv.player(N).delta.x.abs() > 1.0e-3,
        "the zombie pushes the player (delta = {:?})",
        srv.player(N).delta
    );
    // The join's own position packet crosses the socket on its own clock: settle it before counting corrections.
    c.barrier(&mut srv);
    let corrections_before = c.all::<wp::PlayerPosition>().len();
    c.move_to(&mut srv, 2.5, 201.0, 0.5, false);
    // The move crosses the socket on its own clock: the barrier returns once the server has dispatched it.
    c.barrier(&mut srv);
    c.sync(&mut srv, 4);
    assert!(
        (srv.player(N).pos.x - 2.5).abs() < 0.6,
        "the walk is accepted (x = {})",
        srv.player(N).pos.x
    );
    // A rejected move answers with a position correction; a legal one does not.
    let corrections = c.all::<wp::PlayerPosition>().len() - corrections_before;
    assert_eq!(
        corrections, 0,
        "no movement-correction teleport during the push ({corrections} PlayerPosition packets)"
    );
}

/// A player falling on the server is not sent to its viewers as `set_entity_motion` every tick.
///
/// `EntityTypes.PLAYER` is `dontTrackDeltas()` (`EntityTypes`), so the player's `ServerEntity` has
/// `trackDelta` false and `sendChanges` sends the motion only when `needsSync` is set or the player is fall-flying
/// (`ServerEntity`). A client-authoritative player's server-side delta moves every tick of a fall, and a
/// tracker that tracked it would flood the observer with `entity_velocity` (the 30-block water landing,
/// `tools/bots/PACKET-DIFF.md` "UHC PvP part 4").
#[test]
fn a_falling_player_sends_its_viewers_no_motion_packets() {
    const SUBJECT: &str = "FallSub";
    const VIEWER: &str = "FallView";
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut subject = FakeClient::connect(&mut srv, SUBJECT);
    let mut viewer = FakeClient::connect(&mut srv, VIEWER);
    srv.tp(SUBJECT, 0.5, 201.0, 0.5);
    srv.tp(VIEWER, 2.5, 201.0, 0.5);
    srv.player_mut(SUBJECT).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    subject.sync(&mut srv, 4);
    viewer.sync(&mut srv, 4);
    let eid = srv.player(SUBJECT).eid;
    let before = motion_packets(&viewer, eid);

    srv.tp(SUBJECT, 0.5, 215.0, 0.5);
    viewer.sync(&mut srv, 12);

    assert!(srv.player(SUBJECT).delta.y < -0.5, "the fall moved the server-side delta (delta = {:?})", srv.player(SUBJECT).delta);
    assert_eq!(
        motion_packets(&viewer, eid) - before,
        0,
        "a falling player's delta is not sent to viewers (dontTrackDeltas), only needsSync pushes are"
    );
}

/// `n` invulnerable, AI-less pigs stacked on the player: the crowd that `maxEntityCramming` counts.
/// (Invulnerable so the pigs' own cramming rolls cannot thin the crowd while the test waits.)
fn crowd_the_player(srv: &mut TestServer, n: usize) {
    for _ in 0..n {
        srv.summon("minecraft:pig", 0.5, 201.0, 0.5, "{NoAI:1b,Invulnerable:1b}");
    }
}

/// Ticks until the survival player loses health, up to `max` ticks. Returns the health afterwards.
fn health_after(srv: &mut TestServer, max: u32) -> f32 {
    for _ in 0..max {
        if srv.player(N).health < 20.0 {
            break;
        }
        srv.tick();
    }
    srv.player(N).health
}

/// `LivingEntity.pushEntities` (`LivingEntity`) runs on a player like on any `LivingEntity`
/// (`ServerPlayer.doTick` → `aiStep`): with more than `maxEntityCramming - 1` pushable entities in the
/// box, a 1-in-4 roll per tick deals 6.0 `cramming` damage. Players used to be immune (only mobs were
/// hurt); 30 pigs against the default 24 must hurt a survival player.
#[test]
fn a_crowd_over_the_cramming_limit_hurts_a_player() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule max_entity_cramming 24");
    crowd_the_player(&mut srv, 30);
    // P(no 1-in-4 roll lands in 400 ticks) = 0.75^400, about 1e-50.
    let health = health_after(&mut srv, 400);
    assert_eq!(health, 14.0, "cramming deals 6.0 to a player in a 30-pig crowd");
}

/// The count is `size > max - 1` over the pushable entities, so a crowd under the limit is harmless, and
/// `maxEntityCramming <= 0` turns the rule off even for a huge crowd.
#[test]
fn a_crowd_below_the_cramming_limit_spares_a_player() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule max_entity_cramming 24");
    crowd_the_player(&mut srv, 20);
    assert_eq!(health_after(&mut srv, 300), 20.0, "20 pigs are under the limit of 24");

    srv.cmd("gamerule max_entity_cramming 0");
    crowd_the_player(&mut srv, 20);
    assert_eq!(health_after(&mut srv, 300), 20.0, "a limit of 0 disables cramming");
}

/// Minecarts and boats are pushable non-mob entities (`AbstractMinecart.isPushable`), so a 1x1 pit
/// of 28 chest minecarts crams a survival player the same as 30 mobs do.
#[test]
fn a_minecart_stack_over_the_cramming_limit_hurts_a_player() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule max_entity_cramming 24");
    srv.cmd("setblock 0 201 0 minecraft:rail");
    for _ in 0..28 {
        srv.summon("minecraft:chest_minecart", 0.5, 201.1, 0.5, "");
    }
    let health = health_after(&mut srv, 400);
    assert_eq!(health, 14.0, "cramming deals 6.0 to a player standing in 28 chest minecarts");
}
