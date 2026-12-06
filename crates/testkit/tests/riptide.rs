//! `TridentItem` riptide + the spin attack: the `use` gate, the release
//! branch (push + `startAutoSpinAttack(20, 8.0F, …)` + the on-ground hop),
//! and the per-tick swept-box touch that runs `Player.attack`.
//!
//! Vanilla anchors:
//! - `TridentItem.use` (`TridentItem`): `nextDamageWillBreak`
//!   FAIL and the riptide-outside-water/rain FAIL.
//! - `TridentItem.releaseUsing`: the `timeHeld < 10` gate
//!   `getTridentSpinAttackStrength` (
//!   `EnchantmentHelper`), the water/rain + not-a-passenger
//!   gate (else `return false`),
//!   `hurtWithoutBreaking(1)` on both branches, and the riptide
//!   branch: the look-vector push + `startAutoSpinAttack(20, 8.0F, …)` +
//!   the on-ground 1.2 hop + the sound — no throw, no
//!   `consumeAndReturn` ( is the throw branch only).
//! - `Player.startAutoSpinAttack` (`Player`) — living-flag
//!   bit 4, `autoSpinAttackDmg`/`autoSpinAttackItemStack`.
//! - `LivingEntity.aiStep` + `checkAutoSpinAttack`
//!   (`LivingEntity`): the swept-box touch →
//!   `Player.doAutoAttackOnTouch` → `attack` (`Player`),
//!   the `scale(-0.2)` bounce, the empty-box `horizontalCollision` stop and
//!   the flag/damage/weapon clear at `ticks <= 0`.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_protocol::item::DataComponent;

const N: &str = "RipSpin";
const FEET_Y: f64 = 201.0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// Give + hold a trident enchanted `riptide 1` (the tridents.rs pattern).
fn held_riptide(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "trident", 1);
    c.sync(srv, 4);
    c.hold(srv, "trident");
    c.sync(srv, 2);
    let eid = srv.eid(N);
    let p = srv.server.players.players.get_mut(&eid).unwrap();
    let flat = 36 + p.inventory.selected as usize;
    let stack = p.inventory.slots[flat].0.as_mut().unwrap();
    let id = mc_data::synced::entry_id("minecraft:enchantment", "minecraft:riptide")
        .expect("riptide") as i32;
    stack
        .patch
        .set_named("enchantments", DataComponent::Enchantments(vec![(id, 1)]));
    p.inventory.dirty.insert(flat);
}

/// The held trident stack (mainhand) — the riptide release leaves it in
/// hand (no `consumeAndReturn`).
fn held_stack(srv: &TestServer) -> Option<mc_protocol::item::ItemStack> {
    let p = srv.server.players.players.get(&srv.eid(N))?;
    p.inventory.slots[36 + p.inventory.selected as usize].0.clone()
}

/// The spin state: `(autoSpinAttackTicks, autoSpinAttackDmg, armed stack)`.
fn spin_state(srv: &TestServer) -> (i32, f32, bool) {
    let p = srv.server.players.players.get(&srv.eid(N)).unwrap();
    (
        p.auto_spin_attack_ticks,
        p.auto_spin_attack_dmg,
        p.auto_spin_attack_stack.is_some(),
    )
}

/// The same spin state for `tick_until` closures (a `&Server`).
fn spin_ticks(server: &beichen_server::Server) -> i32 {
    let Some(id) = server.find_player(N) else { return 0 };
    server
        .players.players
        .get(&id)
        .map(|p| p.auto_spin_attack_ticks)
        .unwrap_or(0)
}

/// A stationary, unequipped zombie `{NoAI:1b}` at `x` (tridents.rs pattern).
fn summon_zombie(srv: &mut TestServer, x: f64) -> i32 {
    let x = coord(x);
    let out = srv.cmd(&format!("summon minecraft:zombie {x} {FEET_Y} 0.5 {{NoAI:1b}}"));
    assert!(out.contains("Summoned"), "summon zombie failed: {out}");
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:zombie")
        .map(|e| e.eid)
        .last()
        .expect("zombie missing after summon")
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    })
    .expect("mob health")
}

/// Every live trident entity (riptide must never spawn one).
fn live_tridents(srv: &TestServer) -> usize {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Trident { .. }))
        .count()
}

/// `TridentItem.use` (`TridentItem`): a riptide trident FAILs
/// the use outside water/rain and only starts charging once wet.
#[test]
fn riptide_refuses_to_charge_out_of_the_rain() {
    let (mut srv, mut c) = boot();
    held_riptide(&mut srv, &mut c);
    assert!(!srv.server.core.weather_rain, "no rain by default");

    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);
    assert!(
        srv.server
            .players.players
            .get(&eid)
            .is_some_and(|p| p.use_item_stack.is_none()),
        "riptide outside water/rain FAILs the use (TridentItem)"
    );

    // A real thunderstorm (`weather_rain` is a mirror the weather tick
    // refreshes from `WeatherData`; writing it directly no longer sticks).
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .players.players
            .get(&eid)
            .is_some_and(|p| p.use_item_stack.is_some()),
        "in rain the riptide trident starts charging"
    );
}

/// The release gate (`TridentItem`): once the rain stops,
/// the release does nothing at all — no push, no spin, no durability, no
/// throw.
#[test]
fn a_riptide_release_outside_water_does_nothing() {
    let (mut srv, mut c) = boot();
    held_riptide(&mut srv, &mut c);
    // A real thunderstorm (`weather_rain` is a mirror the weather tick
    // refreshes from `WeatherData`; writing it directly no longer sticks).
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    c.sync(&mut srv, 2);
    let damage_before = beichen_menu::damage(&held_stack(&srv).expect("held trident"));

    // Stop the rain through the real state, then let the level tick mirror it.
    srv.cmd("weather clear 3000");
    c.sync(&mut srv, 3);
    assert!(!srv.server.core.weather_rain, "the storm has stopped");
    c.release_use(&mut srv);
    c.sync_settled(&mut srv, 3);

    let (ticks, dmg, armed) = spin_state(&srv);
    assert_eq!(ticks, 0, "no spin armed out of water/rain (TridentItem)");
    assert_eq!(dmg, 0.0, "no precomputed spin damage");
    assert!(!armed, "no spin weapon stack");
    assert_eq!(
        beichen_menu::damage(&held_stack(&srv).expect("held trident")),
        damage_before,
        "no durability out of water/rain (the whole branch is skipped)"
    );
    assert_eq!(live_tridents(&srv), 0, "riptide never throws (no consumeAndReturn)");
    let p = srv.server.players.players.get(&eid_of(&srv)).unwrap();
    assert!(p.delta.z.abs() < 0.01, "no push: delta.z={}", p.delta.z);
}

/// The riptide branch (`TridentItem`): the release pushes the
/// player along its look, arms `startAutoSpinAttack(20, 8.0F, …)` and hops
/// 1.2 blocks when on ground — with no throw and no stack consumption.
#[test]
fn a_riptide_release_pushes_spins_and_hops() {
    let (mut srv, mut c) = boot();
    held_riptide(&mut srv, &mut c);
    // A real thunderstorm (`weather_rain` is a mirror the weather tick
    // refreshes from `WeatherData`; writing it directly no longer sticks).
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    let damage_before = beichen_menu::damage(&held_stack(&srv).expect("held trident"));
    // The hop gate (`TridentItem`).
    c.set_on_ground(&mut srv, true);
    // y_rot 0 → the look vector is +Z (`TridentItem`).
    c.release_use(&mut srv);

    srv.tick_until("the spin arms", 40, |s| {
        spin_ticks(s) > 0
    });
    let (ticks, dmg, armed) = spin_state(&srv);
    assert!((1..=20).contains(&ticks), "armed with the 20-tick countdown, got {ticks}");
    assert_eq!(dmg, 8.0, "startAutoSpinAttack(20, 8.0F, …)");
    assert!(armed, "the spin weapon stack is stored");
    let p = srv.server.players.players.get(&srv.eid(N)).unwrap();
    assert!(p.delta.z > 0.01, "the push launched +Z: delta.z={}", p.delta.z);
    assert!(
        p.pos.y > FEET_Y + 1.1,
        "the on-ground hop lifted ~1.2 blocks: y={}",
        p.pos.y
    );
    assert_eq!(
        beichen_menu::damage(&held_stack(&srv).expect("held trident")),
        damage_before + 1,
        "the release pays 1 durability (both branches, TridentItem)"
    );
    assert_eq!(srv.count_item(N, "trident"), 1, "the stack is not consumed");
    assert_eq!(live_tridents(&srv), 0, "riptide does not throw a trident");
}

/// `checkAutoSpinAttack` (`LivingEntity`): a living entity
/// in the swept box takes `Player.attack` — the zombie takes the 8.0 spin
/// damage (`Player`), and the touch stops the spin in the same
/// tick with the damage and weapon cleared.
#[test]
fn the_spin_attack_touches_a_living_target_once() {
    let (mut srv, mut c) = boot();
    held_riptide(&mut srv, &mut c);
    // A real thunderstorm (`weather_rain` is a mirror the weather tick
    // refreshes from `WeatherData`; writing it directly no longer sticks).
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    c.set_on_ground(&mut srv, true);
    let zombie = summon_zombie(&mut srv, 4.5);
    let health_before = mob_health(&srv, zombie);

    c.release_use(&mut srv);
    srv.tick_until("the spin arms", 40, |s| spin_ticks(s) > 0);

    // Sweep the player across the zombie: the next spin tick unions the
    // previous box with the teleported one (`LivingEntity`).
    srv.tp(N, 4.5, FEET_Y, 0.5);
    srv.tick_until("the spin touch lands", 20, |s| {
        s.entity_of(zombie).is_some_and(|e| match &e.data {
            EntData::Mob(m) => m.living.health <= health_before - 7.0,
            _ => false,
        })
    });

    let health_after = mob_health(&srv, zombie);
    assert!(
        health_after <= health_before - 7.0,
        "the spin attack hit with autoSpinAttackDmg 8.0: {health_before} -> {health_after}"
    );
    let (ticks, dmg, armed) = spin_state(&srv);
    assert_eq!(ticks, 0, "the touch stops the spin (LivingEntity)");
    assert_eq!(dmg, 0.0, "autoSpinAttackDmg drops (LivingEntity)");
    assert!(!armed, "the spin weapon drops (LivingEntity)");
    assert_eq!(live_tridents(&srv), 0, "the spin never throws a trident");
}

fn eid_of(srv: &TestServer) -> i32 {
    srv.eid(N)
}

/// The riptide gate is precisely `isInWaterOrRain()` — not "some weather
/// happened earlier". A dry, clear world refuses to charge the throw
/// (`TridentItem`) and refuses the release
/// starting a REAL storm turns both on.
#[test]
fn riptide_charges_only_while_the_rain_is_actually_falling() {
    let (mut srv, mut c) = boot();
    held_riptide(&mut srv, &mut c);
    srv.cmd("weather clear 3000");
    c.sync(&mut srv, 2);
    let eid = srv.eid(N);

    // Clear sky: the use FAILs, no charge.
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        srv.server
            .players.players
            .get(&eid)
            .is_some_and(|p| p.use_item_stack.is_none()),
        "no charge in clear weather (TridentItem)"
    );

    // Now the rain really starts and the same use charges.
    srv.cmd("weather rain 3000");
    c.sync(&mut srv, 2);
    assert!(srv.server.core.weather_rain, "the storm is up");
    c.use_item(&mut srv, 0);
    srv.tick_n(12);
    assert!(
        srv.server
            .players.players
            .get(&eid)
            .is_some_and(|p| p.use_item_stack.is_some()),
        "in the rain the riptide charges (TridentItem)"
    );
    // And the release actually spins (the hop gate needs a grounded player,
    // `TridentItem`).
    c.set_on_ground(&mut srv, true);
    c.release_use(&mut srv);
    srv.tick_until("the rain riptide spins", 40, |s| spin_ticks(s) > 0);
    assert!(spin_ticks(&srv.server) > 0, "the spin armed in the rain");
}
