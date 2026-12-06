//! Wind burst (`data/minecraft/enchantment/wind_burst.json`) through a mace smash.
//!
//! Vanilla: the mace's `post_attack` effects run after the hit
//! (`EnchantmentHelper.doPostAttackEffectsWithItemSource`, reached from
//! `Player.itemAttackInteraction`, `Player`, before the
//! `postHurtEnemy` fall reset). Wind burst's requirement is an
//! `entity_properties` check on `direct_attacker`: `is_flying: false` and
//! `fall_distance: min 1.5` (`wind_burst.json`). The effect is a knockback-only
//! `explode` centred on the attacker (`affected: attacker`, no damage type, so
//! no `attribute_to_user` and no damage). The smash gate is `MaceItem.canSmashAttack`
//! (`MaceItem`): `fallDistance > 1.5 && !isFallFlying()`.
//!
//! The hit goes through `combat::handle_attack`, the call the Attack packet
//! handler makes, so the reads happen with no server tick in between.

use beichen_server::gameplay::combat;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;
use mc_protocol::packets::play_clientbound_world as wp;
use mc_protocol::Decode;

const A: &str = "WindA";
const FEET_Y: f64 = 201.0;

/// Survival attacker holding a `wind_burst:1` mace, a NoAI zombie one block
/// east of it (inside melee reach, outside the attacker's own box).
fn boot() -> (TestServer, FakeClient, i32, i32) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    srv.tp(A, 0.5, FEET_Y, 0.5);
    srv.player_mut(A).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd(&format!("give {A} minecraft:mace[enchantments={{wind_burst:1}}] 1"));
    a.hold(&mut srv, "mace");
    a.sync(&mut srv, 4);
    let out = srv.cmd(&format!("summon minecraft:zombie 1.5 {FEET_Y} 0.5 {{NoAI:1b}}"));
    assert!(out.contains("Summoned"), "summon zombie failed: {out}");
    let zombie = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .last()
        .expect("zombie missing after summon");
    let attacker = srv.eid(A);
    (srv, a, attacker, zombie)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(beichen_player::entity::store::EntData::Mob(m)) => m.living.health,
        _ => panic!("zombie {eid} is not a mob"),
    }
}

/// One melee hit from a clean slate: full attack strength, zero velocity, the
/// attacker's fall distance and flight pose as given. Returns the attacker's
/// velocity after the hit and the health the zombie lost.
fn smash(srv: &mut TestServer, aeid: i32, zeid: i32, fall_distance: f64, fall_flying: bool) -> (Vec3, f32) {
    let before = mob_health(srv, zeid);
    {
        let p = srv.server.players.players.get_mut(&aeid).expect("attacker");
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.x_rot = 0.0;
        p.delta = Vec3::default();
        p.fall_distance = fall_distance;
        p.pose = if fall_flying { beichen_player::pose::FALL_FLYING } else { 0 };
    }
    combat::handle_attack(&mut srv.server, aeid, zeid);
    let delta = srv.server.players.players.get(&aeid).expect("attacker").delta;
    (delta, before - mob_health(srv, zeid))
}

/// A 3-block fall smashes: the mace's bonus lands and the wind burst
/// explosion knocks the attacker upward (`explode` centred on the attacker,
/// `ExplosionDamageCalculator` knockback, `wind_burst.json`).
#[test]
fn wind_burst_knocks_the_attacker_up_on_a_mace_smash() {
    let (mut srv, _a, aeid, zeid) = boot();
    let (delta, lost) = smash(&mut srv, aeid, zeid, 3.0, false);
    assert!(lost > 5.0, "the mace smash hit the zombie: {lost}");
    assert!(
        delta.y > 0.1,
        "the knockback-only burst lifts the attacker: dy={}",
        delta.y
    );
}

/// `fall_distance min 1.5` is the requirement (`wind_burst.json`): a 1-block
/// fall is not a smash, so the mace does plain damage and no burst fires.
#[test]
fn wind_burst_needs_a_smash_fall_of_one_and_a_half_blocks() {
    let (mut srv, _a, aeid, zeid) = boot();
    let (delta, lost) = smash(&mut srv, aeid, zeid, 1.0, false);
    assert!(lost > 0.0, "the plain mace hit lands: {lost}");
    assert!(delta.y.abs() < 1e-9, "no burst below the smash threshold: dy={}", delta.y);
}

/// `is_flying: false` is part of the requirement, and `canSmashAttack` is
/// `!isFallFlying()` (`MaceItem`): an elytra glide neither
/// smashes nor bursts.
#[test]
fn wind_burst_does_not_fire_while_fall_flying() {
    let (mut srv, _a, aeid, zeid) = boot();
    let (delta, _lost) = smash(&mut srv, aeid, zeid, 3.0, true);
    assert!(delta.y.abs() < 1e-9, "no burst while gliding: dy={}", delta.y);
}

const V: &str = "WindVictim";

/// The knockback an explode packet body carries (`ClientboundExplodePacket`: centre, radius, block count, then the
/// optional knockback; the encode order is `Explode`'s in `play_clientbound_world.rs`).
fn explode_knockback(body: &[u8]) -> Option<Vec3> {
    let mut input = body;
    let _centre = Vec3::decode(&mut input).ok()?;
    let _radius = f32::decode(&mut input).ok()?;
    // `ByteBufCodecs.INT` (`ClientboundExplodePacket`): the block count is a plain big-endian int.
    let _blocks = i32::decode(&mut input).ok()?;
    if bool::decode(&mut input).ok()? {
        Vec3::decode(&mut input).ok()
    } else {
        None
    }
}

/// The smash's wind burst is a knockback-only `explode` (`wind_burst.json`), and the explode packet to every
/// player the blast reached carries the knockback it gave that player (`ServerExplosion.hitPlayers`,
/// `ServerExplosion`; `ServerLevel.explode` sends `getHitPlayers().get(player)`, `ServerLevel`).
#[test]
fn wind_burst_explode_packet_carries_the_knockback_it_gave_a_nearby_player() {
    let (mut srv, _a, aeid, zeid) = boot();
    let mut v = FakeClient::connect(&mut srv, V);
    // West of the attacker: 3.0 from it (inside the burst's 2 * radius 3.5 reach, `wind_burst.json:30`), 4.0 from the
    // zombie (outside `MaceItem.knockback`'s 3.5-block shove, `MaceItem`) and outside the sweep box, so the
    // push below is the burst's alone.
    srv.tp(V, -2.5, FEET_Y, 0.5);
    v.sync(&mut srv, 4);
    let before = srv.player(V).delta;
    v.clear_journal();
    let _ = smash(&mut srv, aeid, zeid, 3.0, false);
    let after = srv.player(V).delta;
    let pushed = Vec3 {
        x: after.x - before.x,
        y: after.y - before.y,
        z: after.z - before.z,
    };
    assert!(
        pushed.y.abs() + pushed.x.abs() + pushed.z.abs() > 0.01,
        "the burst pushed the nearby player: {pushed:?}"
    );
    v.sync(&mut srv, 1);
    let body = v
        .packets()
        .into_iter()
        .filter(|(id, _)| *id == wp::Explode::ID)
        .map(|(_, body)| body)
        .last()
        .expect("the burst sends an explode packet to the nearby player");
    let kb = explode_knockback(&body).expect("the explode packet carries the nearby player's knockback");
    assert!(
        (kb.x - pushed.x).abs() < 1e-6 && (kb.y - pushed.y).abs() < 1e-6 && (kb.z - pushed.z).abs() < 1e-6,
        "the explode packet's knockback {kb:?} is the push the burst gave {pushed:?}"
    );
}
