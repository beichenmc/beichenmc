//! Mace smash consequences (`MaceItem`) through the melee path: the
//! fall-scaled damage (`getAttackDamageBonus`, `MaceItem`), the
//! attacker's Y impulse and impact-point fall grace (`hurtEnemy`,
//! `MaceItem`), the knockback ring around the victim
//! (`MaceItem`) and the fall-distance reset (`postHurtEnemy`,
//! `MaceItem`).
//!
//! The hits go through `combat::handle_attack`, the call the Attack packet
//! handler makes, so the reads happen with no server tick in between. The
//! landing test drives a real free-fall with movement packets, like `fall.rs`.

use beichen_player::entity::store::EntData;
use beichen_plugin_types::host::TeamOp;
use beichen_server::gameplay::combat;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_serverbound as sb;

const A: &str = "MaceA";
const FEET_Y: f64 = 201.0;
/// `MaceItem.hurtEnemy`'s `setDeltaMovement(... with(Y, 0.009999999776482582))`
/// (`MaceItem`).
const SMASH_Y: f64 = 0.009999999776482582;
/// `MaceItem.knockback`'s upward kick (`MaceItem`).
const KICK_Y: f64 = 0.699999988079071;
/// The zombie's armor 2 (`Zombie.createAttributes`, `ARMOR` 2.0) against these hits:
/// `realArmor = clamp(2 - d/2, 0.4, 20) = 0.4`, damage `· (1 - realArmor / 25)`
/// (`CombatRules.getDamageAfterAbsorb`, `CombatRules`).
const ZOMBIE_ARMOR_FACTOR: f32 = 0.984;

/// A survival attacker holding a mace, and NoAI zombies at the given x
/// positions (feet on the platform, z = 0.5), in the order given.
fn boot(zombie_xs: &[f64]) -> (TestServer, FakeClient, i32, Vec<i32>) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, FEET_Y, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(A, "mace", 1);
    a.hold(&mut srv, "mace");
    a.sync(&mut srv, 4);
    // Take the eid from each summon instead of re-scanning the store by type:
    // the world copy carries its own cave population (bats, and the odd
    // zombie/skeleton at y ≈ 24), so "every zombie in the store" is not the
    // set this test summoned and its size varies per boot.
    let zombies: Vec<i32> = zombie_xs
        .iter()
        .map(|&x| srv.summon("minecraft:zombie", x, FEET_Y, 0.5, "{NoAI:1b}"))
        .collect();
    assert_eq!(zombies.len(), zombie_xs.len(), "every zombie summoned");
    let attacker = srv.eid(A);
    (srv, a, attacker, zombies)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("zombie {eid} is not a mob"),
    }
}

/// The mob's velocity (`Entity.vel`).
fn mob_vel(srv: &TestServer, eid: i32) -> (f64, f64, f64) {
    let v = srv.server.entity_of(eid).expect("zombie").vel;
    (v.x, v.y, v.z)
}

/// One full-strength, grounded (so not a critical) hit on zombie `zeid` from a
/// clean slate with the given fall distance. Returns the attacker's velocity after
/// the hit and the health the zombie lost.
fn hit(srv: &mut TestServer, aeid: i32, zeid: i32, fall_distance: f64) -> (Vec3, f32) {
    let before = mob_health(srv, zeid);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.on_ground = true;
        p.delta = Vec3::default();
        p.fall_distance = fall_distance;
    }
    combat::handle_attack(&mut srv.server, aeid, zeid);
    let delta = srv.server.players.players.get(&aeid).expect("attacker").delta;
    (delta, before - mob_health(srv, zeid))
}

/// `getAttackDamageBonus` adds `4 · fall` for a 3-block smash (`MaceItem`):
/// `(1 + 5) + 12` = 18 before the zombie's armor (`Zombie.createAttributes`, ARMOR 2.0). The
/// smash sets the attacker's Y velocity (`hurtEnemy`) and the fall
/// resets (`postHurtEnemy`).
#[test]
fn smash_adds_the_fall_bonus_sets_the_impulse_and_resets_the_fall() {
    let (mut srv, _a, aeid, zs) = boot(&[1.5]);
    let (delta, lost) = hit(&mut srv, aeid, zs[0], 3.0);
    assert!(
        (lost - ZOMBIE_ARMOR_FACTOR * 18.0).abs() < 1e-3,
        "(1 + 5 + 12) through armor 2: lost {lost}"
    );
    assert!(
        (delta.y - SMASH_Y).abs() < 1e-9,
        "hurtEnemy sets the attacker's Y to 0.01: dy={}",
        delta.y
    );
    let fall = srv
        .server
        .players.players
        .get(&aeid)
        .expect("attacker")
        .fall_distance;
    assert_eq!(fall, 0.0, "postHurtEnemy resets the fall distance");
}

/// Without a smash (`fallDistance <= 1.5`) the hit does the mace's base damage, leaves
/// the fall alone and pushes nothing (`canSmashAttack` gates every smash effect).
#[test]
fn a_plain_hit_is_not_a_smash() {
    let (mut srv, _a, aeid, zs) = boot(&[1.5, 3.5]);
    let (delta, lost) = hit(&mut srv, aeid, zs[0], 1.0);
    assert!(
        (lost - ZOMBIE_ARMOR_FACTOR * 6.0).abs() < 1e-3,
        "(1 + 5) through armor 2: lost {lost}"
    );
    assert!(delta.y.abs() < 1e-9, "no smash impulse: dy={}", delta.y);
    let fall = srv
        .server
        .players.players
        .get(&aeid)
        .expect("attacker")
        .fall_distance;
    assert_eq!(fall, 1.0, "a non-smash keeps the fall");
    assert_eq!(
        mob_vel(&srv, zs[1]).1,
        0.0,
        "no knockback ring without a smash"
    );
}

/// The knockback ring (`MaceItem`): a mob 2 blocks from the victim is
/// pushed `(3.5 - 2) · 0.7 = 1.05` straight away from it with a 0.7 kick; a mob 5 blocks
/// away is outside the 3.5-block ring.
#[test]
fn smash_pushes_the_mobs_within_three_and_a_half_blocks_of_the_victim() {
    let (mut srv, _a, aeid, zs) = boot(&[1.5, 3.5, 6.5]);
    hit(&mut srv, aeid, zs[0], 3.0);
    let (vx, vy, vz) = mob_vel(&srv, zs[1]);
    assert!(
        (vx - 1.05).abs() < 1e-6,
        "push away from the victim along +X: vx={vx}"
    );
    assert!((vy - KICK_Y).abs() < 1e-9, "0.7 upward kick: vy={vy}");
    assert!(vz.abs() < 1e-9, "no lateral push on the axis: vz={vz}");
    assert_eq!(
        mob_vel(&srv, zs[2]),
        (0.0, 0.0, 0.0),
        "outside the ring: untouched"
    );
}

/// The smash's impulse context (`setIgnoreFallDamageFromCurrentImpulse`,
/// `MaceItem`): the fall that ends back on the smash point is measured
/// from that point (`causeFallDamage`, `LivingEntity`), so a 10-block
/// drop back onto it costs nothing, and the landing clears the context. (Without the
/// context the same 10-block fall costs 7 HP, `fall.rs`.)
#[test]
fn smash_impulse_measures_the_landing_fall_from_the_smash_point() {
    let (mut srv, mut a, aeid, zs) = boot(&[1.5]);
    hit(&mut srv, aeid, zs[0], 3.0);
    let impact = srv
        .server
        .players.players
        .get(&aeid)
        .and_then(|p| p.impulse_impact)
        .expect("the smash sets the impulse context");
    assert!(
        (impact.y - FEET_Y).abs() < 1e-9,
        "impact point is the smash point: {}",
        impact.y
    );

    let hp0 = srv.health(A);
    // Lift 10 blocks (a teleport resets the fall), then free-fall back onto the smash point.
    srv.tp(A, 0.5, FEET_Y + 10.0, 0.5);
    a.sync(&mut srv, 8);
    fall_to(&mut a, &mut srv, FEET_Y);

    assert!(
        (srv.health(A) - hp0).abs() < 0.01,
        "the landing is measured from the smash point: health {hp0} -> {}",
        srv.health(A)
    );
    let p = srv.server.players.players.get(&aeid).expect("attacker");
    assert!(
        p.impulse_impact.is_none(),
        "a landing above the impact point clears the context"
    );
}

/// Drive a free-fall from the current position until `y <= floor_y`, then land
/// (the same movement packets `fall.rs` sends).
fn fall_to(c: &mut FakeClient, srv: &mut TestServer, floor_y: f64) {
    let mut vy = 0.0f64;
    let mut y = c.pos.y;
    let mut guard = 0;
    while y > floor_y {
        vy = (vy - 0.08) * 0.98;
        let next = y + vy;
        let (y_next, ground) = if next <= floor_y {
            (floor_y, true)
        } else {
            (next, false)
        };
        c.send(
            sb::MovePlayerPos::ID,
            &sb::MovePlayerPos {
                x: c.pos.x,
                y: y_next,
                z: c.pos.z,
                on_ground: ground,
                horizontal_collision: false,
            },
        );
        y = y_next;
        c.send(sb::ClientTickEnd::ID, &sb::ClientTickEnd);
        srv.tick();
        c.pump(srv);
        guard += 1;
        assert!(
            guard < 600,
            "fall from {} never reached {}",
            c.pos.y,
            floor_y
        );
    }
    c.pos.y = floor_y;
    c.on_ground = true;
    c.sync(srv, 10);
}

/// `knockbackPredicate`'s `!attacker.isAlliedTo(nearby)` (`MaceItem`): a mob on the
/// attacker's scoreboard team is spared the ring, while a rival inside the same ring is pushed.
#[test]
fn smash_spares_the_attackers_team_mates() {
    // Victim at x 1.5; the team-mate at 3.5 (+X) and the rival at -0.5 (-X) are both 2 blocks off.
    let (mut srv, _a, aeid, zs) = boot(&[1.5, 3.5, -0.5]);
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: "smash_team".into(),
        prefix: String::new(),
        color: "white".into(),
        friendly_fire: false,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "smash_team".into(),
        entry: A.into(),
    });
    // A mob's scoreboard name is its UUID (`Entity.getScoreboardName`).
    let mate = srv
        .server
        .entity_of(zs[1])
        .expect("team-mate")
        .uuid
        .to_string();
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "smash_team".into(),
        entry: mate,
    });
    hit(&mut srv, aeid, zs[0], 3.0);
    assert_eq!(
        mob_vel(&srv, zs[1]),
        (0.0, 0.0, 0.0),
        "a team-mate inside the ring is untouched"
    );
    let (vx, vy, _) = mob_vel(&srv, zs[2]);
    assert!(
        (vx + 1.05).abs() < 1e-6,
        "the rival is pushed away along -X: vx={vx}"
    );
    assert!(
        (vy - KICK_Y).abs() < 1e-9,
        "the rival gets the 0.7 kick: vy={vy}"
    );
}

/// `knockbackPredicate`'s `!attacker.isAlliedTo(nearby)` (`MaceItem`) for a player: a
/// team-mate player is spared the ring (its scoreboard name is its player name,
/// `Entity.getScoreboardName`), while a rival zombie inside the same ring is pushed.
#[test]
fn smash_spares_a_player_team_mate() {
    const MATE: &str = "MaceMate";
    // Victim at x 1.5; the rival at -0.5 (-X) is 2 blocks off.
    let (mut srv, _a, aeid, zs) = boot(&[1.5, -0.5]);
    let mut mate = FakeClient::connect(&mut srv, MATE);
    srv.tp(MATE, 3.5, FEET_Y, 0.5);
    srv.player_mut(MATE).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    mate.sync(&mut srv, 4);
    srv.server.players.scoreboard.apply(&TeamOp::Upsert {
        name: "smash_team".into(),
        prefix: String::new(),
        color: "white".into(),
        friendly_fire: false,
        nametag: Default::default(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "smash_team".into(),
        entry: A.into(),
    });
    srv.server.players.scoreboard.apply(&TeamOp::AddMember {
        team: "smash_team".into(),
        entry: MATE.into(),
    });
    // The mate's delta can hold gravity from the join ticks; the smash must leave it exactly as it was.
    let mate_eid = srv.eid(MATE);
    let mate_before = srv.server.players.players.get(&mate_eid).expect("team-mate").delta;
    // The rival can carry gravity from the join ticks too: the smash adds to its velocity.
    let (bx, by, _) = mob_vel(&srv, zs[1]);
    hit(&mut srv, aeid, zs[0], 3.0);
    let d = srv.server.players.players.get(&mate_eid).expect("team-mate").delta;
    assert_eq!(
        (d.x, d.y, d.z),
        (mate_before.x, mate_before.y, mate_before.z),
        "a player team-mate inside the ring is untouched"
    );
    let (vx, vy, _) = mob_vel(&srv, zs[1]);
    assert!(
        (vx - bx + 1.05).abs() < 1e-6,
        "the rival is pushed away along -X: dvx={}",
        vx - bx
    );
    assert!(
        (vy - by - KICK_Y).abs() < 1e-9,
        "the rival gets the 0.7 kick: dvy={}",
        vy - by
    );
}
