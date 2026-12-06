//! Melee knockback reaches the victim **exactly once**, on the hit tick, for
//! any client the server considers loaded.
//!
//! Two things are asserted here, both copied from `Player` /
//! `ServerGamePacketListenerImpl`:
//!
//! 1. `handleAttack` is gated on `hasClientLoaded()`, which vanilla defines as
//!    `!waitingForRespawn && clientLoadedTimeoutTimer <= 0`
//!    (`ServerGamePacketListenerImpl`) — a **derived predicate**.
//!    The 60-tick `tickClientLoadTimeout` decrement is itself the fallback: a
//!    client that never sends `player_loaded` becomes loaded when the timer
//!    reaches 0. Ours latched a separate `client_loaded` flag that only
//!    `player_loaded` could set, so such a client could never attack; the
//!    Azalea bot hit that (it sends `player_loaded` only once it considers its
//!    chunk loaded), and `kb_diff` saw it as a silently missing
//!    `entity_velocity` row: 3 of 10 runs, health 20 -> 20, no damage at all.
//! 2. A landed hit sends exactly one `SetEntityMotion` to the victim, even when
//!    the victim's `move_player` lands between the hit and the next tick
//!    (`Player.causeExtraKnockback`, `Player`).

use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_world as wp;
use mc_data::math::Vec3;

const A: &str = "KbA";
const V: &str = "KbV";

fn setup() -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, A);
    let mut v = FakeClient::connect(&mut srv, V);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 0.5, 201.0, 2.5);
    a.sync(&mut srv, 6);
    v.sync(&mut srv, 6);
    (srv, a, v)
}

/// Every `SetEntityMotion` for the victim seen by the victim's own client.
fn victim_motions(v: &FakeClient, eid: i32) -> Vec<(f64, f64, f64)> {
    v.all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|p| p.id == eid)
        .map(|p| (p.movement.x, p.movement.y, p.movement.z))
        .collect()
}

fn aim_at_victim(a: &mut FakeClient, srv: &mut TestServer) {
    a.look_at(srv, mc_data::math::Vec3 { x: 0.5, y: 202.2, z: 2.5 });
}

/// Baseline: a normal hit, no interleaved packet, sends exactly one motion.
#[test]
fn melee_sends_one_motion_without_a_move_packet() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    a.sync(&mut srv, 15); // full attack cooldown
    aim_at_victim(&mut a, &mut srv);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 6);

    let motions = victim_motions(&v, veid);
    assert_eq!(
        motions.len(),
        1,
        "vanilla sends exactly one SetEntityMotion per landed melee hit, got {motions:?}"
    );
    // `LivingEntity.knockback`: `y = min(0.4, deltaY/2 + power)`; on the ground
    // deltaY is the gravity residue -0.0784, so 0.4 + (-0.0784)/2 = 0.3608
    // (the number `kb_diff.js` prints too).
    let (_, y, _) = motions[0];
    assert!(
        (y - 0.3608).abs() < 1e-3,
        "knockback y should be 0.3608, got {y}"
    );
}

/// A `move_player` between the hit and the tick must not swallow the packet.
#[test]
fn melee_sends_one_motion_when_victim_moves_before_the_tick() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    a.sync(&mut srv, 15);
    aim_at_victim(&mut a, &mut srv);
    a.attack(&mut srv, veid);
    // The victim keeps moving while the shove is in flight — exactly what a
    // real client does (mineflayer/Azalea send a move packet every tick).
    v.move_to(&mut srv, 0.5, 201.0, 2.5, true);
    v.sync(&mut srv, 6);

    let motions = victim_motions(&v, veid);
    assert_eq!(
        motions.len(),
        1,
        "a move_player between the hit and the tick must not swallow the melee \
         knockback packet"
    );
}

/// The 60-tick client-load fallback (`tickClientLoadTimeout`) makes a client
/// that never sent `player_loaded` loaded, so its attack must land.
///
/// `FakeClient::connect` sends `player_loaded`; `connect_with(.., false)` does
/// not, which is what the Azalea bot looked like to the server.
#[test]
fn attack_lands_after_the_client_load_timeout_without_player_loaded() {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect_with(&mut srv, A, false);
    let mut v = FakeClient::connect_with(&mut srv, V, false);
    srv.give(A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(A, 0.5, 201.0, 0.5);
    srv.tp(V, 0.5, 201.0, 2.5);
    // Past the 60-tick fallback and the attack cooldown.
    a.sync(&mut srv, 70);
    v.sync(&mut srv, 70);
    let veid = srv.eid(V);
    let hp0 = srv.health(V);
    aim_at_victim(&mut a, &mut srv);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 8);

    let hp1 = srv.health(V);
    assert!(
        hp1 < hp0,
        "vanilla's hasClientLoaded() is `timer <= 0`, so a client that never \
         sent player_loaded can attack after 60 ticks; damage was {hp0} -> {hp1}"
    );
    assert_eq!(
        victim_motions(&v, veid).len(),
        1,
        "the landed hit must also send its knockback packet"
    );
}

/// TPS gate: a sustained melee loop must not stretch the tick.
///
/// The knockback path runs the full `hurtServer` tail (invulnerability
/// window, armour, enchant hooks, motion packet) on every landed hit; this
/// drives it for 200 ticks with two clients and asserts the server's own tick
/// percentiles stay under the 50 ms budget.
#[test]
fn sustained_melee_keeps_the_tick_within_budget() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    for _ in 0..200 {
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        srv.tp(V, 0.5, 201.0, 2.5);
        a.sync(&mut srv, 2);
        aim_at_victim(&mut a, &mut srv);
        a.attack(&mut srv, veid);
        a.sync(&mut srv, 1);
        v.move_to(&mut srv, 0.5, 201.0, 2.5, true);
        v.sync(&mut srv, 1);
    }
    let out = srv.cmd("tick query");
    let p95 = out
        .split("P95: ")
        .nth(1)
        .and_then(|s| s.split("ms").next())
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or_else(|| panic!("no P95 in `tick query`: {out}"));
    assert!(
        p95 < 50.0,
        "tick P95 {p95} ms exceeds the 50 ms budget under a sustained melee loop: {out}"
    );
}

/// Repeated hits: one motion per landed hit, never zero, never doubled.
#[test]
fn repeated_melee_hits_send_one_motion_each() {
    let (mut srv, mut a, mut v) = setup();
    let veid = srv.eid(V);
    for hit in 1..=3 {
        srv.player_mut(V).health = 20.0;
        srv.player(V).sync_health();
        srv.tp(V, 0.5, 201.0, 2.5); // the shove pushes the victim out of range
        a.sync(&mut srv, 15);
        aim_at_victim(&mut a, &mut srv);
        v.clear_journal();
        a.attack(&mut srv, veid);
        v.move_to(&mut srv, 0.5, 201.0, 2.5, true);
        v.sync(&mut srv, 10);
        let n = victim_motions(&v, veid).len();
        assert_eq!(n, 1, "hit {hit}: expected one motion packet, got {n}");
    }
}

/// A held sword that changes in place re-applies its attribute modifiers, and the viewers hear the attribute
/// even though its value did not move.
///
/// Vanilla `LivingEntity.collectEquipmentChanges` (`LivingEntity`) runs `removeModifier` and then
/// `addTransientModifier` for every modifier of a changed, unbroken stack. Both mark the instance dirty, so the
/// attribute is in the next `sendDirtyEntityData` pack. A durability tick on the sword (every hit) is such a change:
/// the oracle sends `update_attributes` with `minecraft:attack_speed` (base 4, modifier `base_attack_speed` -2.4) to
/// the observer after each sword hit, and the value never moves (`tools/bots/PACKET-DIFF.md`, `uhc-crit-sprint`).
#[test]
fn a_held_sword_that_changes_in_place_resends_its_attack_speed_to_viewers() {
    let (mut srv, mut a, mut v) = setup();
    let eid = srv.eid(A);
    let attack_speed = mc_data::registry::protocol_id("minecraft:attribute", "minecraft:attack_speed")
        .expect("attack_speed registered");
    let sent = |v: &FakeClient| {
        v.all::<wp::UpdateAttributes>()
            .into_iter()
            .filter(|p| p.entity_id == eid && p.attributes.iter().any(|x| x.attribute == attack_speed))
            .count()
    };
    v.sync(&mut srv, 4);
    let before = sent(&v);

    // One point of durability on the held sword: the stack changes, the modifier list does not.
    {
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let flat = p.inventory.selected_flat();
        let stack = p.inventory.slots[flat].0.as_mut().expect("held sword");
        stack.patch.set_named("damage", mc_protocol::item::DataComponent::Int(1));
    }
    a.sync(&mut srv, 2);
    v.sync(&mut srv, 4);

    assert!(
        sent(&v) > before,
        "a changed held stack re-applies its attribute modifiers (LivingEntity), so the viewer is sent attack_speed"
    );
}

/// The same durability change, timed. `LivingEntity.tick` runs `detectEquipmentUpdates` (`LivingEntity`) in the
/// connection tick, after `ServerLevel.tick` has run `ServerEntity.sendChanges` (`ServerLevel`) and so after the
/// tracker has drained the dirty set. The pass that sees the change only marks the attribute; the tracker ships it on the
/// NEXT tick. Measured against the oracle (`uhc-crit-sprint`): `sweeping_damage_ratio` in the sprint-reset tick, then
/// `player.block_break_speed` (attack speed) one tick later.
#[test]
fn a_changed_held_stack_ships_its_attack_speed_one_tick_after_the_change() {
    let (mut srv, _a, mut v) = setup();
    let eid = srv.eid(A);
    let attack_speed = mc_data::registry::protocol_id("minecraft:attribute", "minecraft:attack_speed")
        .expect("attack_speed registered");
    let sent = |v: &FakeClient| {
        v.all::<wp::UpdateAttributes>()
            .into_iter()
            .filter(|p| p.entity_id == eid && p.attributes.iter().any(|x| x.attribute == attack_speed))
            .count()
    };
    v.sync(&mut srv, 4);
    v.clear_journal();

    {
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let flat = p.inventory.selected_flat();
        let stack = p.inventory.slots[flat].0.as_mut().expect("held sword");
        stack.patch.set_named("damage", mc_protocol::item::DataComponent::Int(1));
    }
    v.sync(&mut srv, 1);
    assert_eq!(sent(&v), 0, "the change's own tick only marks attack_speed dirty (LivingEntity); nothing ships yet");
    v.sync(&mut srv, 1);
    assert_eq!(sent(&v), 1, "the next tick's tracker pass ships attack_speed once (ServerEntity)");
}

/// A landed melee hit's knockback reaches the attacker and the watchers as well as the victim, one `SetEntityMotion`
/// each. The victim's tracker pass runs on `needsSync` (set by `knockback`, LivingEntity) and sends the diff
/// between its delta and `lastSentMovement` to the tracking players (ServerEntity). A new player's tracker
/// starts with that baseline at its current delta (ServerEntity), so the victim is still at rest when the fight
/// starts and the diff is the post-hit delta. Before the fix the tracker started with `needs_sync` set and a zero
/// baseline, so the victim's gravity residue went out before the fight and the hit's diff came out empty: no watcher
/// got the victim's motion.
#[test]
fn melee_motion_reaches_each_watcher_once() {
    let (mut srv, mut a, mut v) = setup();
    const W: &str = "KbW";
    let mut w = FakeClient::connect(&mut srv, W);
    srv.tp(W, 0.5, 201.0, 4.5);
    let veid = srv.eid(V);
    a.sync(&mut srv, 15); // full attack cooldown
    w.sync(&mut srv, 6);
    aim_at_victim(&mut a, &mut srv);
    a.attack(&mut srv, veid);
    v.sync(&mut srv, 6);
    w.sync(&mut srv, 6);
    a.sync(&mut srv, 6);

    assert_eq!(victim_motions(&v, veid).len(), 1, "the victim gets its one melee motion");
    assert_eq!(victim_motions(&w, veid).len(), 1, "a watcher gets the victim's motion once");
    assert_eq!(victim_motions(&a, veid).len(), 1, "the attacker gets the victim's motion once");
}

// ---------------------------------------------------------------------------
// Sweep attack: a victim hit by the sweep takes the default knockback from its own `hurtServer`, then
// `Player.doSweepAttack` (`Player`) adds `nearby.knockback(0.4, sin(yRot), -cos(yRot))`.
// ---------------------------------------------------------------------------

const SWEEP_A: &str = "SwA";
const SWEEP_T: &str = "SwT";
const SWEEP_S: &str = "SwS";

/// `LivingEntity.knockback` (`LivingEntity`) on a victim with no knockback resistance, as the
/// `(x, y, z)` delta it leaves: `d/2 - dir * power` horizontally, and `y = min(0.4, dy/2 + power)` on the ground.
fn vanilla_knockback(delta: (f64, f64, f64), on_ground: bool, power: f64, xd: f64, zd: f64) -> (f64, f64, f64) {
    let len = (xd * xd + zd * zd).sqrt();
    let (dx, dz) = (xd / len * power, zd / len * power);
    let y = if on_ground { (delta.1 / 2.0 + power).min(0.4) } else { delta.1 };
    (delta.0 / 2.0 - dx, y, delta.2 / 2.0 - dz)
}

/// The sweep direction `(sin(yRot), -cos(yRot))` at `yaw_deg` (`Player`, `Player`).
fn sweep_dir(yaw_deg: f64) -> (f64, f64) {
    let yaw = yaw_deg.to_radians();
    (yaw.sin(), -yaw.cos())
}

fn close3(got: (f64, f64, f64), want: (f64, f64, f64), what: &str) {
    let ok = (got.0 - want.0).abs() < 1e-6 && (got.1 - want.1).abs() < 1e-6 && (got.2 - want.2).abs() < 1e-6;
    assert!(ok, "{what}: got {got:?}, vanilla gives {want:?}");
}

/// A landed sword hit on a player target with a second player inside the sweep box: the swept player takes its
/// hurt knockback away from the attacker and then the sweep's 0.4 knockback along the attacker's facing, and its
/// client gets the resulting motion.
#[test]
fn sweep_knocks_a_player_victim_twice_like_vanilla() {
    use beichen_server::gameplay::combat;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, SWEEP_A);
    let mut t = FakeClient::connect(&mut srv, SWEEP_T);
    let mut s = FakeClient::connect(&mut srv, SWEEP_S);
    srv.give(SWEEP_A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(SWEEP_A, 0.5, 201.0, 0.5);
    srv.tp(SWEEP_T, 1.5, 201.0, 2.5);
    srv.tp(SWEEP_S, 0.5, 201.0, 2.5);
    a.sync(&mut srv, 6);
    t.sync(&mut srv, 6);
    s.sync(&mut srv, 6);
    let (aeid, teid, seid) = (srv.eid(SWEEP_A), srv.eid(SWEEP_T), srv.eid(SWEEP_S));
    {
        let p = srv.player_mut(SWEEP_A);
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.on_ground = true;
        p.delta = Vec3::default();
    }
    for name in [SWEEP_T, SWEEP_S] {
        let p = srv.player_mut(name);
        p.delta = Vec3::default();
        p.on_ground = true;
    }
    let (a_pos, s_pos) = (srv.player(SWEEP_A).pos, srv.player(SWEEP_S).pos);
    let hurt = vanilla_knockback((0.0, 0.0, 0.0), true, 0.4, a_pos.x - s_pos.x, a_pos.z - s_pos.z);
    let (dx, dz) = sweep_dir(-90.0);
    let want = vanilla_knockback(hurt, true, 0.4, dx, dz);

    combat::handle_attack(&mut srv.server, aeid, teid);
    let d = srv.player(SWEEP_S).delta;
    close3((d.x, d.y, d.z), want, "the swept player's delta after the hit and the sweep");

    s.sync(&mut srv, 2);
    // The motion leaves after the tick's physics (ground friction scales x and z), so the packet is checked for the
    // sweep's push: the sweep runs along -x here, so the victim's x is pushed positive, which the hurt alone never does.
    let motions: Vec<(f64, f64, f64)> = s
        .all::<wp::SetEntityMotion>()
        .into_iter()
        .filter(|p| p.id == seid)
        .map(|p| (p.movement.x, p.movement.y, p.movement.z))
        .collect();
    assert!(
        motions.iter().any(|m| m.0 > 0.1 && m.2 > 0.0),
        "the swept player's client got no motion carrying the sweep's push (x > 0, from the 0.4 along -x); got {motions:?}"
    );
}

/// The same sweep when the victim is a mob: `LivingEntity.hurtServer`'s default knockback, then the sweep's 0.4.
#[test]
fn sweep_knocks_a_mob_victim_twice_like_vanilla() {
    use beichen_server::gameplay::combat;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut a = FakeClient::connect(&mut srv, SWEEP_A);
    srv.give(SWEEP_A, "diamond_sword", 1);
    a.hold(&mut srv, "diamond_sword");
    srv.tp(SWEEP_A, 0.5, 201.0, 0.5);
    a.sync(&mut srv, 6);
    let target = srv.summon("minecraft:zombie", 1.5, 201.0, 2.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    let swept = srv.summon("minecraft:zombie", 0.5, 201.0, 2.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    for eid in [target, swept] {
        let e = srv.server.entity_of_mut(eid).expect("zombie");
        e.vel = Vec3::default();
        e.on_ground = true;
    }
    let aeid = srv.eid(SWEEP_A);
    {
        let p = srv.player_mut(SWEEP_A);
        p.attack_strength_ticks = 100;
        p.y_rot = -90.0;
        p.on_ground = true;
        p.delta = Vec3::default();
    }
    let (a_pos, s_pos) = (srv.player(SWEEP_A).pos, srv.server.entity_of(swept).expect("zombie").feet_pos());
    let hurt = vanilla_knockback((0.0, 0.0, 0.0), true, 0.4, a_pos.x - s_pos.x, a_pos.z - s_pos.z);
    let (dx, dz) = sweep_dir(-90.0);
    let want = vanilla_knockback(hurt, true, 0.4, dx, dz);

    combat::handle_attack(&mut srv.server, aeid, target);
    let v = srv.server.entity_of(swept).expect("zombie").vel;
    close3((v.x, v.y, v.z), want, "the swept mob's velocity after the hit and the sweep");
}

/// A mob's health, read from its store entry.
fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match &srv.server.entity_of(eid).expect("the mob is tracked").data {
        beichen_player::entity::store::EntData::Mob(m) => m.living.health,
        _ => panic!("not a mob"),
    }
}

/// Four survival players for the sweep tests, the attacker holding a diamond sword and ready to swing.
fn sweep_scene(names: &[&str]) -> (TestServer, Vec<FakeClient>) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // `setup_platform` sets noon (`time set 6000`), inside the burn window of `monsters_burn` (`day.json`, true outside
    // [12542, 23460)). A summoned zombie then ignites (`Mob.isSunBurnTick`, `Mob`), and its fire tick
    // (`Entity`, `onFire()` for 1 damage) starts the 20-tick damage cooldown, so the 1-damage sweep hit fails
    // `damage <= lastHurt` (`LivingEntity`) and the sweep reports no hit. Midnight keeps the zombies out
    // of the sun, so the test measures the sweep.
    srv.cmd("time set 18000");
    let clients = names
        .iter()
        .map(|name| {
            let c = FakeClient::connect(&mut srv, name);
            srv.player_mut(name).gamemode = beichen_player::GAMEMODE_SURVIVAL;
            c
        })
        .collect();
    (srv, clients)
}

/// The attacker is ready for a full-strength, non-sprinting swing (the sweep's gates, `Player`).
fn ready_swing(srv: &mut TestServer, attacker: &str) {
    let p = srv.player_mut(attacker);
    p.attack_strength_ticks = 100;
    p.y_rot = -90.0;
    p.on_ground = true;
    p.delta = Vec3::default();
}

/// `Player.doSweepAttack` (`Player`) on a PLAYER primary target sweeps every `LivingEntity` in the box
/// around the target (`getEntitiesOfClass(LivingEntity.class, …inflate(1.0, 0.25, 1.0))`), not only other players:
/// the zombie and the second player are hit, and the attacker's teammate is spared (`isAlliedTo`).
#[test]
fn a_sweep_on_a_player_target_hits_the_mob_and_the_other_player_but_spares_a_teammate() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpT", "SwpQ", "SwpM"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpT", 1.5, 201.0, 0.5);
    srv.tp("SwpQ", 2.5, 201.0, 1.5);
    srv.tp("SwpM", 0.5, 201.0, -0.5);
    srv.cmd("team add red");
    srv.cmd("team join red SwpA");
    srv.cmd("team join red SwpM");
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, -0.2, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let (aeid, teid) = (srv.eid("SwpA"), srv.eid("SwpT"));
    ready_swing(&mut srv, "SwpA");
    let (t_hp, q_hp, m_hp, z_hp) = (srv.health("SwpT"), srv.health("SwpQ"), srv.health("SwpM"), mob_health(&srv, zombie));

    combat::handle_attack(&mut srv.server, aeid, teid);

    assert!(srv.health("SwpT") < t_hp, "the primary player target is hit");
    assert!(mob_health(&srv, zombie) < z_hp, "the zombie in the sweep box is hit (Player.doSweepAttack, Player)");
    assert!(srv.health("SwpQ") < q_hp, "the second player in the sweep box is hit");
    assert_eq!(srv.health("SwpM"), m_hp, "the attacker's teammate is spared (Player, isAlliedTo)");
}

/// The sweep reaches only `distanceToSqr(nearby) < 9.0` from the attacker (`Player`): a zombie whose box is
/// inside the sweep box but whose feet are 3.4 blocks away takes nothing, while a zombie 2.1 blocks away is hit. The
/// zombies stand clear of the sweep box's edge: a box that only touches it turns on a rounding margin (the zombie's
/// 0.6 width is an `f32`), so the test would flake.
#[test]
fn a_sweep_on_a_player_target_skips_a_mob_three_blocks_from_the_attacker() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpT"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpT", 2.5, 201.0, 0.5);
    let near = srv.summon("minecraft:zombie", 2.5, 201.0, -0.2, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    let far = srv.summon("minecraft:zombie", 3.9, 201.0, 0.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let (aeid, teid) = (srv.eid("SwpA"), srv.eid("SwpT"));
    ready_swing(&mut srv, "SwpA");
    let (near_hp, far_hp) = (mob_health(&srv, near), mob_health(&srv, far));

    combat::handle_attack(&mut srv.server, aeid, teid);

    assert!(mob_health(&srv, near) < near_hp, "a zombie 2.1 blocks from the attacker is swept");
    assert_eq!(mob_health(&srv, far), far_hp, "a zombie 3.4 blocks from the attacker is out of the sweep (distanceToSqr < 9.0)");
}

/// The mob-target branch sweeps players too (`Player.doSweepAttack`, `Player`): a second player in the
/// box beside a zombie primary target is hit.
#[test]
fn a_sweep_on_a_mob_target_hits_a_player_in_the_box() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpQ"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpQ", 2.5, 201.0, 1.5);
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, "{NoAI:1b,Silent:1b,PersistenceRequired:1b}");
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let aeid = srv.eid("SwpA");
    ready_swing(&mut srv, "SwpA");
    let (q_hp, z_hp) = (srv.health("SwpQ"), mob_health(&srv, zombie));

    combat::handle_attack(&mut srv.server, aeid, zombie);

    assert!(mob_health(&srv, zombie) < z_hp, "the zombie primary target is hit");
    assert!(srv.health("SwpQ") < q_hp, "a player in the sweep box is hit by a mob-target sweep");
}

/// `Player.doSweepAttack` (`Player`) takes a victim whose BOX meets the target's box inflated by
/// `(1.0, 0.25, 1.0)` (`getEntitiesOfClass` over `getBoundingBox().inflate(...)`), not one whose centre is within 1.3
/// blocks. The zombie at z -1.0 has its centre 1.5 from the player's and its box across the player's z edge, so it is
/// swept; the zombie at z -1.7 reaches neither the inflated box nor the player's own edge and is not.
#[test]
fn a_sweep_reaches_a_mob_whose_box_meets_the_inflated_target_box() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpT"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpT", 2.5, 201.0, 0.5);
    let edge = srv.summon("minecraft:zombie", 2.5, 201.0, -1.0, NOAI);
    let outside = srv.summon("minecraft:zombie", 2.5, 201.0, -1.7, NOAI);
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let aeid = srv.eid("SwpA");
    let teid = srv.eid("SwpT");
    ready_swing(&mut srv, "SwpA");
    let (edge_hp, outside_hp) = (mob_health(&srv, edge), mob_health(&srv, outside));

    combat::handle_attack(&mut srv.server, aeid, teid);

    assert!(mob_health(&srv, edge) < edge_hp, "a zombie whose box meets the inflated target box is swept");
    assert_eq!(mob_health(&srv, outside), outside_hp, "a zombie whose box misses the inflated target box is not swept");
}

/// The mob-target branch knocks a swept PLAYER back the way the player-target branch does: the hurt, then the 0.4
/// sweep knockback along the attacker's facing (`Player`). The mob branch once dropped the hurt result
/// and never pushed the swept player.
#[test]
fn a_sweep_on_a_mob_target_knocks_back_the_swept_player() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpQ"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpQ", 2.5, 201.0, 1.5);
    let zombie = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, NOAI);
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let aeid = srv.eid("SwpA");
    ready_swing(&mut srv, "SwpA");
    {
        let q = srv.player_mut("SwpQ");
        q.delta = Vec3::default();
        q.on_ground = true;
    }
    let (a_pos, q_pos) = (srv.player("SwpA").pos, srv.player("SwpQ").pos);
    let hurt = vanilla_knockback((0.0, 0.0, 0.0), true, 0.4, a_pos.x - q_pos.x, a_pos.z - q_pos.z);
    let (dx, dz) = sweep_dir(-90.0);
    let want = vanilla_knockback(hurt, true, 0.4, dx, dz);

    combat::handle_attack(&mut srv.server, aeid, zombie);

    let d = srv.player("SwpQ").delta;
    close3((d.x, d.y, d.z), want, "the swept player's delta after the mob-target hit and the sweep");
}

/// Item 4: a mob victim allied with the attacker is spared (`Entity.isAlliedTo`, `Player`), and a marker
/// armour stand is never a victim (`Player`), while a plain armour stand in the box takes the hurt. The
/// ally is a zombie on the attacker's team; the marker and the plain stand are both inside the sweep box.
#[test]
fn a_sweep_spares_a_teammate_mob_and_a_marker_stand_but_hits_a_plain_stand() {
    use beichen_server::gameplay::combat;
    use beichen_player::entity::store::EntData;

    let (mut srv, mut clients) = sweep_scene(&["SwpA"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.cmd("team add red");
    srv.cmd("team join red SwpA");
    let target = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, NOAI);
    let ally = srv.summon("minecraft:zombie", 2.5, 201.0, -0.2, NOAI);
    let ally_uuid = srv.server.entity_of(ally).expect("the ally zombie").uuid.to_string();
    assert!(srv.server.players.scoreboard.add_member(&ally_uuid, "red"), "the ally zombie joins red");
    let marker = srv.summon("minecraft:armor_stand", 2.5, 201.0, 1.5, "{Marker:1b,NoGravity:1b}");
    let plain = srv.summon("minecraft:armor_stand", 1.5, 201.0, -0.6, "{NoGravity:1b}");
    for c in clients.iter_mut() {
        c.sync(&mut srv, 6);
    }
    let aeid = srv.eid("SwpA");
    ready_swing(&mut srv, "SwpA");
    let stand_health = |srv: &TestServer, eid: i32| match &srv.server.entity_of(eid).expect("the stand").data {
        EntData::ArmorStand { health, .. } => *health,
        _ => panic!("not an armor stand"),
    };
    let stand_last_hit = |srv: &TestServer, eid: i32| match &srv.server.entity_of(eid).expect("the stand").data {
        EntData::ArmorStand { last_hit, .. } => *last_hit,
        _ => panic!("not an armor stand"),
    };
    let (t_hp, ally_hp, marker_hp) = (mob_health(&srv, target), mob_health(&srv, ally), stand_health(&srv, marker));
    assert_eq!(stand_last_hit(&srv, plain), 0, "the plain stand starts unstruck");

    combat::handle_attack(&mut srv.server, aeid, target);

    assert!(mob_health(&srv, target) < t_hp, "the zombie primary target is hit");
    assert_eq!(mob_health(&srv, ally), ally_hp, "the teammate zombie is spared (Player, isAlliedTo)");
    assert_eq!(stand_health(&srv, marker), marker_hp, "a marker armor stand is never swept (Player)");
    // `ArmorStand.hurtServer` (`ArmorStand`): a player's first hit only stamps `lastHit` with the game time
    // and reports no hurt, so the sweep's hit on a plain stand shows as the stamp.
    assert!(stand_last_hit(&srv, plain) != 0, "a plain armor stand in the box is struck (ArmorStand lastHit)");
}

/// `Player.doSweepAttack` excludes allies (`Player`); a tame wolf
/// considers its owner's teammate an ally (`TamableAnimal`),
/// even though the wolf's own scoreboard name is not on the team.
#[test]
fn sweep_spares_the_attackers_teammates_tamed_wolf() {
    use beichen_server::gameplay::combat;

    let (mut srv, mut clients) = sweep_scene(&["SwpA", "SwpOwner"]);
    srv.give("SwpA", "diamond_sword", 1);
    clients[0].hold(&mut srv, "diamond_sword");
    srv.tp("SwpA", 0.5, 201.0, 0.5);
    srv.tp("SwpOwner", -4.5, 201.0, 0.5);
    srv.cmd("team add red");
    srv.cmd("team join red SwpA");
    srv.cmd("team join red SwpOwner");

    let owner = srv.player("SwpOwner").identity.uuid.as_u128();
    let [a, b, c, d] = [96, 64, 32, 0].map(|shift| (owner >> shift) as i32);
    let wolf = srv.summon(
        "minecraft:wolf",
        1.5,
        201.0,
        -0.4,
        &format!("{{NoAI:1b,Tame:1b,Sitting:1b,Owner:[I;{a},{b},{c},{d}]}}"),
    );
    let other_wolf = srv.summon("minecraft:wolf", 1.5, 201.0, 1.4, NOAI);
    let target = srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, NOAI);
    ready_swing(&mut srv, "SwpA");
    let (pet_hp, other_hp) = (mob_health(&srv, wolf), mob_health(&srv, other_wolf));
    let attacker = srv.eid("SwpA");

    combat::handle_attack(&mut srv.server, attacker, target);

    assert!(mob_health(&srv, other_wolf) < other_hp, "the untamed wolf in the sweep box is hit");
    assert_eq!(mob_health(&srv, wolf), pet_hp, "the teammate's tamed wolf is spared");
}

/// `Mob`-free fixture constant: a zombie with no AI, silent, persistent, so its health is the sweep's only signal.
const NOAI: &str = "{NoAI:1b,Silent:1b,PersistenceRequired:1b}";
