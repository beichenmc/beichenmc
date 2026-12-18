//! The shield's blocking geometry and timing, end to end:
//!
//! - `LivingEntity.applyItemBlocking` (`LivingEntity`) blocks
//!   only hits whose source position lies within
//!   `horizontal_blocking_angle` (90° by default, so a 180° frontal arc) of the
//!   victim's facing — a hit from behind goes straight through.
//! - `BlocksAttacks.block_delay_seconds` is 0.25 s, so the block only counts
//!   from the 5th tick after the raise
//!   (`block_delay_ticks(ba) = round(0.25*20)`, `damage.rs`; vanilla
//!   `ShieldItem`'s `BlockAttacks` component).
//! - a blocked hit costs the shield 1 durability and knocks the attacker back
//!   (`BlocksAttacks.onBlockedAttack`, `LivingEntity`).

use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

/// The shield goes into the OFF hand (`Player.getOffhandItem` is what a vanilla
/// player raises when the main hand holds nothing useful) — the raise is
/// `use_item(hand = 1)` and `LivingEntity.getUseItem` then reads slot 45.
fn put_shield_in_offhand(srv: &mut TestServer, v: &mut FakeClient) {
    srv.cmd(&format!("item replace entity {V} weapon.offhand with minecraft:shield"));
    v.sync(srv, 4);
}

const A: &str = "ArcA";
const V: &str = "ArcV";

fn setup() -> (TestServer, FakeClient, FakeClient) {
    setup_with_profile("test-shield-arc")
}

fn setup_with_profile(profile: &str) -> (TestServer, FakeClient, FakeClient) {
    let profiles = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles");
    let mut srv = TestServer::with_profile_dir(profile, profiles).expect("boot fixture");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    put_shield_in_offhand(&mut srv, &mut v);
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 2.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

fn victim_health(srv: &TestServer) -> f32 {
    srv.player(V).health
}

/// Face `v` at `dir` and raise the shield, then wait past the 5-tick delay.
fn raise(srv: &mut TestServer, v: &mut FakeClient, dir: Vec3) {
    v.look_at(srv, dir);
    v.use_item(srv, 1);
    // Off-hand (`hand: 1`), then 8 ticks clears the 5-tick block delay.
    v.sync(srv, 8);
}

/// A frontal hit is blocked: the victim takes no damage, and the shield pays
/// `BlocksAttacks.hurtBlockingItem` → `itemDamage.apply(damageBlocked)` =
/// `floor(base + factor * blocked)` with the shield's `item_damage`
/// `{threshold: 3, base: 1, factor: 1}` (`shield.json`, 26.3). A diamond sword
/// hit is 7 and the shield has no reduction besides its default `base 0,
/// factor 1`, so all 7 is blocked and the shield loses `floor(1 + 7) = 8`.
#[test]
fn a_shield_blocks_a_slash_from_the_front() {
    let (mut srv, mut a, mut v) = setup();
    // The victim faces WEST (towards the attacker at x=0.5).
    raise(&mut srv, &mut v, Vec3::new(-1.0, 201.0, 0.5));
    let before = victim_health(&srv);
    let durability_before = shield_damage(&srv);
    let vid = srv.eid(V);
    a.attack(&mut srv, vid);
    a.sync(&mut srv, 6);
    assert_eq!(
        victim_health(&srv),
        before,
        "a frontal hit on a raised shield deals nothing"
    );
    assert_eq!(
        shield_damage(&srv) - durability_before,
        8,
        "a blocked 7-damage hit costs the shield floor(1 + 7) = 8 durability"
    );
}

/// Damage component of the shield in the victim's off-hand (flat slot 45).
fn shield_damage(srv: &TestServer) -> i32 {
    let stack = srv.player(V).inventory.slots[45]
        .0
        .as_ref()
        .expect("the victim's off-hand holds the shield");
    beichen_menu::damage(stack)
}

/// An arrow the shield blocks costs it durability too. `BlocksAttacks.hurtBlockingItem`
/// (`BlocksAttacks`) runs from `LivingEntity.applyItemBlocking`
/// (`LivingEntity`) for every hit `getItemBlockingWith` accepted; only the
/// `blockUsingItem` disrupt is gated on `!IS_PROJECTILE`
/// (`LivingEntity`). A full-draw arrow (speed 3, base damage 2) hits for
/// `ceil(3 * 2) = 6` and the shield blocks all of it, so it pays `floor(1 + 6) = 7`.
#[test]
fn a_shield_pays_durability_for_an_arrow_it_blocks() {
    let (mut srv, mut a, mut v) = setup();
    raise(&mut srv, &mut v, Vec3::new(-1.0, 201.0, 0.5));
    let before = victim_health(&srv);
    let durability_before = shield_damage(&srv);
    let owner = srv.eid(A);
    spawn_arrow(&mut srv, owner, Vec3::new(0.5, 201.25, 0.5), Vec3::new(3.0, 0.0, 0.0));
    a.sync(&mut srv, 6);
    assert_eq!(victim_health(&srv), before, "a blocked arrow deals no damage");
    assert_eq!(
        shield_damage(&srv) - durability_before,
        7,
        "a blocked 6-damage arrow costs the shield floor(1 + 6) = 7 durability"
    );
}

/// A player-owned arrow flying at `vel` from `pos` (the store's physics centre).
fn spawn_arrow(srv: &mut TestServer, owner: i32, pos: Vec3, vel: Vec3) -> i32 {
    beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        beichen_player::entity::store::EntData::Arrow {
            base_damage: 2.0,
            crit: false,
            pickup: 0,
            life: 0,
            in_ground: false,
            in_ground_time: 0,
            in_block_state: None,
            pierce: 0,
            owner: Some(owner),
            spectral: false,
            potion: None,
            fired_from_weapon: None,
            potion_scale: 1.0,
            pierced_killed: Vec::new(),
            pickup_item: None,
        },
        pos,
        vel,
        0.0,
        0.0,
        Some(owner),
    )
}

/// A hit from BEHIND passes the 90° arc and lands.
#[test]
fn a_shield_does_not_block_a_hit_from_behind() {
    let (mut srv, mut a, mut v) = setup();
    // The victim faces EAST — away from the attacker, so the hit is 180° off.
    raise(&mut srv, &mut v, Vec3::new(9.0, 201.0, 0.5));
    let before = victim_health(&srv);
    let vid = srv.eid(V);
    a.attack(&mut srv, vid);
    a.sync(&mut srv, 6);
    assert!(
        victim_health(&srv) < before,
        "a hit from behind is outside the blocking arc ({before} -> {})",
        victim_health(&srv)
    );
}

/// The shield's 5-tick block delay (`block_delay_ticks` = round(0.25 s * 20) = 5): a hit dispatched fewer than five
/// ticks after the raise is not blocked, and one dispatched at the fifth tick or later is. The dispatch tick is measured,
/// not assumed: the attack packet can reach the server a variable number of ticks after it is sent, so the test
/// reads the tick the attacker's attack-strength ticker resets (`Player.attack`, `resetOnlyAttackStrengthTicker`) and
/// the victim's remaining use time at that tick, and checks the rule against that elapsed time.
#[test]
fn a_hit_inside_the_raise_delay_lands() {
    use mc_protocol::packets::play_serverbound as sb;
    let (mut srv, mut a, mut v) = setup();
    v.look_at(&mut srv, Vec3::new(-1.0, 201.0, 0.5));
    v.use_item(&mut srv, 1);
    v.sync(&mut srv, 2);
    let before = victim_health(&srv);
    let vid = srv.eid(V);
    let ticker = |srv: &beichen_testkit::TestServer| srv.server.players.players.get(&srv.eid(A)).map(|p| p.attack_strength_ticks);
    let use_left = |srv: &beichen_testkit::TestServer| srv.server.players.players.get(&srv.eid(V)).map(|p| p.use_item_remaining);
    let dur = srv.server.players.players.get(&srv.eid(V)).map(|p| p.use_item_duration).expect("the victim");
    a.send(sb::Attack::ID, &sb::Attack { entity_id: vid });
    a.send(sb::Punch::ID, &sb::Punch);
    let mut use_at_hit = None;
    for _ in 0..200 {
        let (t_prev, u_prev) = (ticker(&srv), use_left(&srv));
        a.sync(&mut srv, 1);
        let t_now = ticker(&srv);
        if t_now < t_prev {
            use_at_hit = u_prev;
            break;
        }
    }
    let use_at_hit = use_at_hit.expect("the attack is dispatched");
    let elapsed = dur - use_at_hit;
    let damaged = victim_health(&srv) < before;
    assert_eq!(
        damaged,
        elapsed < 5,
        "a hit dispatched {elapsed} ticks after the raise is {} (block delay 5 ticks)",
        if elapsed < 5 { "not blocked" } else { "blocked" }
    );
}

/// Exercise both player melee's VictimInput and the generic hurt-player path
/// at an exact use duration, without socket scheduling shifting the hit tick.
fn assert_timed_hit(profile: &str, elapsed: i32, blocked: bool) {
    for melee in [true, false] {
        let (mut srv, _a, mut v) = setup_with_profile(profile);
        v.look_at(&mut srv, Vec3::new(-1.0, 201.0, 0.5));
        v.use_item(&mut srv, 1);
        for _ in 0..200 {
            if srv.player(V).use_item_stack.is_some() {
                break;
            }
            v.sync(&mut srv, 1);
        }
        assert!(srv.player(V).use_item_stack.is_some(), "shield was raised");
        // The keepalive exchange overwrites the pinned latency with a measured one (`play.rs`, `KeepAlive`): the server sends
        // one on every 300th tick and the client's answer crosses the socket on its own clock. Move the epoch to a tick
        // whose window (the pin, the advance and the hit) holds no keepalive send, and whose keepalive answers are
        // already dispatched: the barrier waits for them. How many ticks the raise took depends on socket delivery.
        loop {
            while {
                let r = srv.server.core.tick_count % 300;
                r < 20 || r + elapsed as u64 + 10 >= 300
            } {
                srv.tick();
            }
            v.barrier(&mut srv);
            let r = srv.server.core.tick_count % 300;
            if r >= 20 && r + elapsed as u64 + 10 < 300 {
                break;
            }
        }
        // Pin the raise epoch after packet dispatch, then advance real gameplay
        // ticks. The subsequent hit is dispatched synchronously on this tick.
        let p = srv.player_mut(V);
        p.use_item_remaining = p.use_item_duration;
        p.keepalive.latency = 200;
        srv.tick_n(elapsed as u32);
        let p = srv.player(V);
        assert_eq!(p.use_item_duration - p.use_item_remaining, elapsed);
        assert_eq!(p.keepalive.latency, 200);
        let before = victim_health(&srv);
        let attacker = srv.eid(A);
        let victim = srv.eid(V);
        if melee {
            beichen_server::gameplay::combat::handle_attack(&mut srv.server, attacker, victim);
        } else {
            let mut source =
                beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
            let pos = srv.player(A).pos;
            source.source_position = Some((pos.x, pos.y, pos.z));
            beichen_server::gameplay::health::hurt_player_with_attacker(
                &mut srv.server,
                victim,
                source,
                6.0,
                None,
                Some(attacker),
            );
        }
        assert_eq!(
            victim_health(&srv) == before,
            blocked,
            "{profile}: {} hit at elapsed tick {elapsed}, RTT 200 ms",
            if melee { "melee" } else { "hurt-player" },
        );
    }
}

#[test]
fn compensated_shield_blocks_three_ticks_after_raise() {
    assert_timed_hit("test-shield-lag", 3, true);
}

#[test]
fn compensated_shield_does_not_block_two_ticks_after_raise() {
    assert_timed_hit("test-shield-lag", 2, false);
}

#[test]
fn zero_compensation_keeps_the_full_five_tick_delay_despite_latency() {
    assert_timed_hit("test-shield-arc", 3, false);
    assert_timed_hit("test-shield-arc", 5, true);
}

#[test]
fn paper_zero_delay_blocks_on_the_raise_tick() {
    assert_timed_hit("test-shield-instant", 0, true);
}

/// P6 regression: an arrow descending from in front of a shield-blocking player
/// that clips the top-back half of the player's head box (a "headshot" arc)
/// must still be 100% blocked, must not bypass the frontal shield, and must
/// bounce cleanly away so the shield loses durability ONLY ONCE (not on
/// repeated ticks).
#[test]
fn descending_headshot_arrow_from_front_is_blocked_once_by_shield() {
    let (mut srv, mut a, mut v) = setup();
    // Victim at (2.5, 201.0, 0.5) facing WEST (-X) with shield raised.
    raise(&mut srv, &mut v, Vec3::new(-5.0, 201.0, 0.5));
    let before_hp = victim_health(&srv);
    let before_dur = shield_damage(&srv);
    let owner = srv.eid(A);

    // Fire an arrow from in front (WEST, x = 1.1) descending in a steep arc
    // so the ray enters the TOP of the victim's head box (y = 202.8) at x = 2.65
    // (past victim's x = 2.5 centre!).
    spawn_arrow(
        &mut srv,
        owner,
        Vec3::new(1.1, 203.15 + 0.25, 0.5),
        Vec3::new(1.8, -0.4, 0.0),
    );
    a.sync(&mut srv, 12);

    assert_eq!(
        victim_health(&srv),
        before_hp,
        "descending frontal headshot arrow must be blocked by raised shield"
    );
    let dur_loss = shield_damage(&srv) - before_dur;
    assert!(
        dur_loss > 0 && dur_loss <= 6,
        "single blocked arrow must cost shield durability once (got {dur_loss})"
    );
}

/// P6 control: an arrow flying from BEHIND a shield-blocking player still
/// bypasses the frontal shield and deals damage.
#[test]
fn arrow_from_behind_bypasses_frontal_shield() {
    let (mut srv, mut a, mut v) = setup();
    // Victim at (2.5, 201.0, 0.5) facing WEST (-X).
    raise(&mut srv, &mut v, Vec3::new(-5.0, 201.0, 0.5));
    let before_hp = victim_health(&srv);
    let owner = srv.eid(A);

    // Arrow approaches from EAST (x = 4.5, behind the victim) flying WEST (-X).
    spawn_arrow(
        &mut srv,
        owner,
        Vec3::new(4.5, 201.9 + 0.25, 0.5),
        Vec3::new(-2.5, 0.0, 0.0),
    );
    a.sync(&mut srv, 8);

    assert!(
        victim_health(&srv) < before_hp,
        "an arrow from behind must bypass the frontal shield"
    );
}
