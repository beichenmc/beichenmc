//! Paper fires `EntityDamageEvent` only for a hit `LivingEntity.hurtServer`
//! will apply: the event is built inside the invulnerability-window branches,
//! after the window's `damage <= lastHurt` drop has already returned
//! (`paper-server/patches/sources/LivingEntity`,
//! "only call damage event when actuallyHurt will be called"; vanilla
//! `LivingEntity`).
//!
//! A continuous source (suffocation, the border, lava) calls `hurtServer` every
//! tick but lands once per 10-tick window. The port used to run the mode/plugin
//! hook on every call, so the meetups bench walk paid one guest crossing per
//! suffocating mob per tick (`EntityDamage` 14 058 → 1 286 events per run with
//! the gate alone). These tests pin the hook to the landed hits on both the
//! player and the non-player path.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::{DamageInfo, EventKind, EventMask, GameMode};
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};

/// Hook entries seen by the test body.
#[derive(Default)]
struct Counts {
    player: AtomicUsize,
    mob: AtomicUsize,
}

/// Allows every hit and counts each hook entry.
struct CountingMode {
    counts: Arc<Counts>,
}

impl GameMode for CountingMode {
    fn listens(&self) -> EventMask {
        EventMask::EMPTY.with(EventKind::DamageCtx).with(EventKind::EntityDamage)
    }

    fn on_damage_ctx(&mut self, _server: &mut Server, _info: &mut DamageInfo) -> bool {
        self.counts.player.fetch_add(1, Ordering::SeqCst);
        true
    }

    fn on_entity_damage(
        &mut self,
        _server: &mut Server,
        _eid: i32,
        _entity_type: &str,
        _damage_type: &str,
        _damager: Option<i32>,
        _direct: Option<i32>,
        _amount: &mut f32,
    ) -> bool {
        self.counts.mob.fetch_add(1, Ordering::SeqCst);
        true
    }
}

fn boot() -> (TestServer, Arc<Counts>) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    // Natural regeneration would refill health between hits and break the
    // "one hook entry per lost health point" bookkeeping below.
    srv.cmd("gamerule natural_health_regeneration false");
    let counts = Arc::new(Counts::default());
    srv.server.set_game(Box::new(CountingMode { counts: counts.clone() }));
    (srv, counts)
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    match srv.server.entity_of(eid).map(|e| &e.data) {
        Some(EntData::Mob(m)) => m.living.health,
        _ => panic!("not a mob"),
    }
}

/// A player standing outside the border is hurt by `LivingEntity.baseTick`
/// every tick (1 damage at 5.5 blocks out, 0.2/block), but only the hits the
/// window lets through reach the hook.
#[test]
fn border_damage_reaches_the_hook_once_per_window() {
    let (mut srv, counts) = boot();
    const N: &str = "WinBorder";
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("worldborder center 0 0");
    srv.cmd("worldborder set 32 0");
    srv.cmd("worldborder damage amount 0.2");
    srv.cmd("worldborder damage buffer 0");
    c.sync(&mut srv, 6);
    counts.player.store(0, Ordering::SeqCst);

    // Radius 16: x = 21.5 is 5.5 blocks out → max(1, floor(5.5 * 0.2)) = 1.
    srv.tp(N, 21.5, 201.0, 0.5);
    let before = srv.health(N);
    srv.tick_n(40);
    let lost = before - srv.health(N);
    let entries = counts.player.load(Ordering::SeqCst);
    assert!(lost >= 3.0, "the border must keep hurting the player: lost {lost} in 40 ticks");
    assert_eq!(
        entries as f32, lost,
        "one hook entry per landed 1-damage border hit (Paper fires EntityDamageEvent only past \
         the window's `damage <= lastHurt` drop); {entries} entries for {lost} health lost over 40 ticks",
    );
}

/// A mob whose eye is inside stone takes `in_wall` every tick
/// (`LivingEntity.baseTick`, `LivingEntity`); the hook sees only
/// the landed hits.
#[test]
fn suffocation_reaches_the_mob_hook_once_per_window() {
    let (mut srv, counts) = boot();
    // Cow: 1.4 tall, eye at 0.85 × 1.4 = 1.19 above the feet → inside y = 202.
    let cow = srv.summon("minecraft:cow", 4.5, 201.0, 4.5, "{NoAI:1b}");
    srv.cmd("setblock 4 202 4 minecraft:stone");
    counts.mob.store(0, Ordering::SeqCst);
    let before = mob_health(&srv, cow);
    srv.tick_n(40);
    let lost = before - mob_health(&srv, cow);
    let entries = counts.mob.load(Ordering::SeqCst);
    assert!(lost >= 3.0, "the cow must keep suffocating: lost {lost} in 40 ticks");
    assert_eq!(
        entries as f32, lost,
        "one hook entry per landed 1-damage `in_wall` hit, not one per tick; \
         {entries} entries for {lost} health lost over 40 ticks",
    );
}
