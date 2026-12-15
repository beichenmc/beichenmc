//! `TridentItem`/`ThrownTrident` in-process: the throw (`releaseUsing`),
//! the entity hit (`onHitEntity`), the loyalty return (`tick`'s top half),
//! the pickup of the thrown stack and channeling's thunderstorm lightning.
//!
//! Vanilla anchors:
//! - `TridentItem.releaseUsing` (`TridentItem`): the
//!   `timeHeld < 10` gate, `hurtWithoutBreaking(1)`,
//!   `consumeAndReturn(1)` and the thrown `ThrownTrident` at speed
//!   2.5 / inaccuracy 1.0.
//! - `ThrownTrident.onHitEntity` (`ThrownTrident`): 8.0 base
//!   damage (`BASE_DAMAGE`), `dealtDamage = true`, the post-attack
//!   effects ( — channeling's lightning), the REVERSE deflection
//!   .
//! - `ThrownTrident.tick`: the loyalty return, the pickup
//!   (`AbstractArrow.playerTouch`, `tryPickup`).
//! - `AbstractArrow.onHitBlock` (`AbstractArrow`): the stuck
//!   trident the walk-over pickup takes.

use beichen_player::entity::store::EntData;
use beichen_testkit::{coord, FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::DataComponent;

const N: &str = "TrdThrow";
const FEET_Y: f64 = 201.0;

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, FEET_Y, 0.5);
    c.sync(&mut srv, 8);
    (srv, c)
}

/// The trident facts a test asserts on (`EntData::Trident` is not `Clone`:
/// `MobData` holds boxed goals, `store.rs:366-368`).
#[derive(Debug, PartialEq)]
struct TridentView {
    owner: Option<i32>,
    pickup: u8,
    base_damage: f64,
    loyalty: u8,
    dealt: bool,
    in_ground: bool,
    no_physics: bool,
    item: String,
}

/// Every live trident entity (`EntData::Trident`) with its id.
fn live_tridents(srv: &TestServer) -> Vec<(i32, TridentView)> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            EntData::Trident { owner, pickup, base_damage, loyalty, dealt, in_ground, no_physics, stack, .. } => {
                Some((
                    e.eid,
                    TridentView {
                        owner: *owner,
                        pickup: *pickup,
                        base_damage: *base_damage,
                        loyalty: *loyalty,
                        dealt: *dealt,
                        in_ground: *in_ground,
                        no_physics: *no_physics,
                        item: stack.item.name().to_string(),
                    },
                ))
            }
            _ => None,
        })
        .collect()
}

/// The first live trident entity id.
fn first_trident(srv: &TestServer) -> i32 {
    live_tridents(srv).first().map(|(id, _)| *id).expect("thrown trident")
}

/// The number of live trident entities (the `tick_until` closures only
/// get the server).
fn live_trident_count(server: &beichen_server::Server) -> usize {
    server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Trident { .. }))
        .count()
}

/// The thrower's trident count (the `tick_until` closures only get the server).
fn trident_count(server: &beichen_server::Server) -> i32 {
    let Some(p) = server.players.players.get(&server.find_player(N).expect("thrower")) else { return 0 };
    p.inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .filter(|s| s.item.name() == "minecraft:trident")
        .map(|s| s.count)
        .sum()
}

fn mob_health(srv: &TestServer, eid: i32) -> f32 {
    srv.server.entity_of(eid).and_then(|e| match &e.data {
        EntData::Mob(m) => Some(m.living.health),
        _ => None,
    })
    .expect("mob health")
}

/// Give + hold a trident and (optionally) enchant the held stack.
fn held_trident(srv: &mut TestServer, c: &mut FakeClient, enchants: &[(&str, i32)]) {
    srv.give(N, "trident", 1);
    c.sync(srv, 4);
    c.hold(srv, "trident");
    c.sync(srv, 2);
    enchant_held(srv, enchants);
}

fn enchant_held(srv: &mut TestServer, enchants: &[(&str, i32)]) {
    let eid = srv.eid(N);
    let p = srv.server.players.players.get_mut(&eid).unwrap();
    let flat = 36 + p.inventory.selected as usize;
    let stack = p.inventory.slots[flat].0.as_mut().unwrap();
    let list: Vec<(i32, i32)> = enchants
        .iter()
        .map(|(name, lvl)| {
            (
                mc_data::synced::entry_id("minecraft:enchantment", &format!("minecraft:{name}"))
                    .expect("enchantment") as i32,
                *lvl,
            )
        })
        .collect();
    stack.patch.set_named("enchantments", DataComponent::Enchantments(list));
    p.inventory.dirty.insert(flat);
}

/// The held trident stack (mainhand), if any (the throw consumes a
/// 1-stack entirely: `consumeAndReturn`, `ItemStack`).
fn held_stack(srv: &TestServer) -> Option<mc_protocol::item::ItemStack> {
    let p = srv.server.players.players.get(&srv.eid(N)).unwrap();
    p.inventory.slots[36 + p.inventory.selected as usize].0.clone()
}

/// A stationary, unequipped zombie `{NoAI:1b}` (vanilla summon-test
/// practice, `SummonCommand`) at `x`.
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

/// Aim the client at a feet-space point (`look_at` measures from the eye).
fn aim(srv: &mut TestServer, c: &mut FakeClient, target: Vec3) {
    c.look_at(srv, target);
}

/// Throw: `use` starts the 72000-tick charge, the release runs
/// `releaseUsing` (`TridentItem`). Every tick after the release
/// is a client sync so the `use`/`release` packets land before the ticks.
fn throw(srv: &mut TestServer, c: &mut FakeClient) {
    c.use_item(srv, 0);
    srv.tick_n(12);
    c.release_use(srv);
    c.sync(srv, 4);
}

/// The thrown trident carries the thrown stack and is owned by the thrower.
#[test]
fn throw_consumes_the_stack_and_spawns_an_owned_trident() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[]);
    let before = srv.count_item(N, "trident");
    assert_eq!(before, 1, "one trident after give");
    let damage_before = beichen_menu::damage(&held_stack(&srv).expect("held trident"));

    // Aim up-and-far: a ground-level target lands the trident inside the
    // throw helper's own ticks, and this test's subject is the throw
    // state, not the landing.
    aim(&mut srv, &mut c, Vec3::new(14.5, FEET_Y + 3.0, 0.5));
    throw(&mut srv, &mut c);
    srv.tick_n(2);

    let tridents = live_tridents(&srv);
    assert_eq!(tridents.len(), 1, "exactly one thrown trident");
    let owner_eid = srv.eid(N);
    let t = &tridents[0].1;
    assert_eq!(t.owner, Some(owner_eid), "the thrower owns the trident");
    assert_eq!(t.pickup, 1, "ALLOWED pickup for a survival thrower");
    assert!((t.base_damage - 8.0).abs() < 1e-6, "BASE_DAMAGE 8.0");
    assert_eq!(t.item, "minecraft:trident", "the thrown stack rides along");
    assert_eq!(t.loyalty, 0, "no loyalty");
    assert!(!t.dealt, "fresh trident has not dealt damage");
    assert!(!t.in_ground, "fresh trident is in flight");

    // `hurtWithoutBreaking(1)` then `consumeAndReturn(1)`
    // ( → `ItemStack`): the 1-stack is emptied from
    // the hand and the damaged copy rides in the thrown trident.
    assert_eq!(srv.count_item(N, "trident"), before - 1, "one trident consumed");
    assert!(held_stack(&srv).is_none(), "the hand stack is fully consumed");
    let thrown = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Trident { .. }))
        .expect("thrown trident");
    let EntData::Trident { stack, .. } = &thrown.data else {
        unreachable!("filtered to tridents")
    };
    assert_eq!(
        beichen_menu::damage(stack),
        damage_before + 1,
        "the used trident took 1 durability"
    );
}

/// Releasing before the 10-tick threshold throws nothing
/// (`TridentItem`).
#[test]
fn a_short_charge_throws_nothing() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[]);

    c.use_item(&mut srv, 0);
    srv.tick_n(4);
    c.release_use(&mut srv);
    c.barrier(&mut srv);
    srv.tick_n(2);
    assert!(live_tridents(&srv).is_empty(), "release before the threshold spawns no trident");
    assert_eq!(srv.count_item(N, "trident"), 1, "no trident consumed");
}

/// `ThrownTrident.onHitEntity` (`ThrownTrident`): the mob
/// takes the hit (`dealtDamage`) and the trident deflects instead
/// of being discarded.
#[test]
fn a_hit_hurts_a_zombie_and_marks_the_trident_dealt() {
    let (mut srv, mut c) = boot();
    let zombie = summon_zombie(&mut srv, 4.5);
    let health_before = mob_health(&srv, zombie);
    held_trident(&mut srv, &mut c, &[]);

    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);

    let trident = first_trident(&srv);
    srv.tick_until("the trident hits the zombie", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { dealt: true, .. }))
    });

    let health_after = mob_health(&srv, zombie);
    assert!(
        health_after < health_before - 5.0,
        "the zombie took the trident hit: {health_before} -> {health_after}"
    );
    // The trident stays in flight after a hit and falls (`dealtDamage` keeps
    // `findHitEntity` from picking another target).
    assert!(
        srv.server.entity_of(trident).is_some_and(|e| !e.removed),
        "the trident deflects instead of being discarded"
    );
}

/// The loyalty return (`ThrownTrident.tick`) flies the trident back to
/// its thrower, who reclaims it (`AbstractArrow.playerTouch`).
#[test]
fn loyalty_returns_the_trident_to_its_thrower() {
    let (mut srv, mut c) = boot();
    let zombie = summon_zombie(&mut srv, 4.5);
    held_trident(&mut srv, &mut c, &[("loyalty", 3)]);

    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);
    let before = srv.count_item(N, "trident");

    let trident = first_trident(&srv);
    // Hit → return → owner touch. The reclaim is observed by the count
    // alone: `playerTouch` gives the stack and discards in the same tick
    // (`AbstractArrow`), so no between-tick state ever has
    // the entity present AND the stack returned.
    srv.tick_until("the trident returns and is reclaimed", 400, |s| trident_count(s) == before + 1);
    assert!(
        srv.server.entity_of(trident).is_none_or(|e| e.removed),
        "the reclaimed trident entity is gone"
    );
    // The zombie is alive: the trident hit it on the way.
    assert!(mob_health(&srv, zombie) < 20.0, "the trident hit the zombie first");
}

/// A trident loaded from NBT (`/summon` with `Owner`, or a chunk reload)
/// carries only the persisted owner UUID: its runtime owner id is `None`,
/// so the loyalty return must resolve the UUID to the online player
/// instead of leaving the trident in the world.
#[test]
fn loyalty_trident_with_only_a_persisted_owner_uuid_returns() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[("loyalty", 3)]);
    let stack = held_stack(&srv).expect("held trident");
    let before = srv.count_item(N, "trident");
    let owner_uuid = srv.player(N).identity.uuid;
    let reserved = srv.server.alloc_eid();
    let eid = beichen_server::gameplay::entities::spawn_entity_reserved(
        &mut srv.server,
        beichen_server::level::LevelId::OVERWORLD,
        reserved,
        EntData::new_trident(stack, None, 1),
        Vec3::new(4.5, FEET_Y + 1.0, 0.5),
        Vec3::ZERO,
        0.0,
        0.0,
        None,
    );
    {
        let e = srv.server.entity_of_mut(eid).expect("loaded trident");
        e.owner_uuid = Some(Box::new(owner_uuid));
        if let EntData::Trident { dealt, .. } = &mut e.data {
            *dealt = true;
        }
    }
    srv.tick_until(
        "the persisted-owner trident returns and is reclaimed",
        400,
        |s| trident_count(s) == before + 1,
    );
    assert!(
        srv.server.entity_of(eid).is_none_or(|e| e.removed),
        "the returned trident entity is gone"
    );
}

/// `ThrownTrident.tick` runs the loyalty return before `super.tick()` (`ThrownTrident`), so
/// the return sets `noPhysics` before this tick's move: the first return tick passes through the
/// wall the trident was flying into. The trident sits at x = 2.6, outside the thrower's walk-over scan
/// (`Player` inflates the player box by 1.0, reaching x ≤ 1.8), so no pickup ends the test early.
/// The throw's release sync ticks the flight first, so the state the test asserts on is reset here.
#[test]
fn a_returning_trident_passes_a_wall_on_its_first_tick() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[("loyalty", 3)]);
    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);
    let trident = first_trident(&srv);
    for y in 201..=203 {
        srv.cmd(&format!("setblock 3 {y} 0 minecraft:stone"));
    }
    {
        let e = srv.server.entity_of_mut(trident).expect("thrown trident");
        e.pos = Vec3::new(2.6, 202.0, 0.5);
        e.vel = Vec3::new(1.0, 0.0, 0.0);
        if let EntData::Trident { dealt, in_ground, in_ground_time, life, no_physics, .. } = &mut e.data {
            *dealt = true;
            *in_ground = false;
            *in_ground_time = 0;
            *life = 0;
            *no_physics = false;
        }
    }
    srv.tick();
    let e = srv.server.entity_of(trident).expect("trident after one tick");
    assert!(!e.removed, "the returning trident survives its first tick");
    assert!(
        matches!(&e.data, EntData::Trident { in_ground: false, .. }),
        "the trident did not stick in the wall on its first return tick"
    );
    assert!(e.pos.x > 3.0, "the first return tick carried the trident through the wall: x = {}", e.pos.x);
}

/// A trident stuck in a block is walk-over pickup
/// (`AbstractArrow.playerTouch` → `tryPickup`).
#[test]
fn a_stuck_trident_is_pickable() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[]);

    // Down-and-forward: it sticks in the stone top a few blocks from the
    // thrower — outside the walk-over scan (`Player.aiStep`
    // inflates the player box by 1.0) — so the pickup below is the
    // walk-over itself, not an instant self-reclaim at the throw spot.
    c.look_at(&mut srv, Vec3::new(10.5, FEET_Y - 2.0, 0.5));
    throw(&mut srv, &mut c);
    // Bounded waits everywhere: the release packet lands a tick into the
    // sync, and the stick follows the flight.
    srv.tick_until("a thrown trident exists", 40, |s| live_trident_count(s) > 0);
    let trident = first_trident(&srv);
    srv.tick_until("the trident sticks", 100, |s| {
        s.entity_of(trident).is_some_and(|e| {
            matches!(&e.data, EntData::Trident { in_ground: true, .. })
        })
    });
    let pos = srv.server.entity_of(trident).expect("trident").pos;
    let before = srv.count_item(N, "trident");

    for _ in 0..60 {
        srv.tp(N, pos.x, FEET_Y, pos.z);
        c.sync(&mut srv, 4);
        if srv.count_item(N, "trident") == before + 1 {
            break;
        }
    }
    assert_eq!(
        srv.count_item(N, "trident"),
        before + 1,
        "the stuck trident was never picked up"
    );
}

/// Channeling's `post_attack` lightning
/// (`data/minecraft/enchantment/channeling.json`): a thunderstorm hit
/// summons a `lightning_bolt` that charges a creeper
/// (`Creeper.thunderHit`, `Creeper`).
#[test]
fn channeling_summons_lightning_on_a_thunderstorm_hit() {
    let (mut srv, mut c) = boot();
    let creeper = {
        let out = srv.cmd("summon minecraft:creeper 4.5 201.0 0.5 {NoAI:1b}");
        assert!(out.contains("Summoned"), "summon creeper: {out}");
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == "minecraft:creeper")
            .map(|e| e.eid)
            .last()
            .expect("creeper missing")
    };
    let health_before = mob_health(&srv, creeper);
    held_trident(&mut srv, &mut c, &[("channeling", 1)]);
    // A thunderstorm with the victim under the open sky
    // (`weather_check thundering: true`, `location_check can_see_sky`).
    // A real storm: `/weather` writes `WeatherData`, which the level tick
    // mirrors onto `server.weather_rain`.
    srv.cmd("weather thunder 3000");
    srv.tick_n(2);


    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);

    let trident = first_trident(&srv);
    srv.tick_until("the trident hits the creeper", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { dealt: true, .. }))
    });

    // Only the bolt that channeling summons counts. A thunderstorm also rolls
    // a natural strike on a random column every chunk tick
    // (`ServerLevel`), which this hit does not cause, so count bolts
    // on the victim's column only.
    let victim = srv.server.entity_of(creeper).expect("creeper").pos;
    let bolts: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| {
            !e.removed
                && matches!(e.data, EntData::Lightning { .. })
                && (e.pos.x - victim.x).abs() < 1.0
                && (e.pos.z - victim.z).abs() < 1.0
        })
        .map(|e| e.eid)
        .collect();
    assert_eq!(bolts.len(), 1, "channeling summoned one lightning bolt");

    // The trident's 8.0 opens the victim's i-frame (`LivingEntity:
    // 1217-1221`: inside the window a hurt at most `lastHurt` is dropped, so
    // the bolt's 5.0 is swallowed), while `Creeper.thunderHit` charges
    // unconditionally (`Creeper`) and every `life >= 0` tick
    // re-runs the pass over the box (`LightningBolt`). Whether a
    // later pass lands outside the window depends on the bolt's own
    // `flashes = random.nextInt(3) + 1` draw against the
    // 20-tick i-frame: with one flash the bolt is gone before the window
    // decays, so vanilla leaves the creeper charged but not bolt-damaged.
    // Pin the deterministic facts (one bolt, charged, the trident's 8.0) and
    // bound the bolt's damage to the at most one 5.0 a landed pass adds.
    srv.tick_until("the bolt charges the creeper", 60, |s| {
        s.entity_of(creeper).is_some_and(|e| match &e.data {
            EntData::Mob(m) => matches!(
                &m.variant,
                beichen_player::entity::living::MobVariant::Creeper { powered: true, .. }
            ),
            _ => false,
        })
    });
    let health_after = mob_health(&srv, creeper);
    assert!(
        health_after <= health_before - 8.0,
        "the creeper took the trident hit: {health_before} -> {health_after}"
    );
    assert!(
        health_after >= health_before - 13.0,
        "at most one lightning pass lands past the i-frame: {health_before} -> {health_after}"
    );
}

/// Debug probe for the bolt's strike pass (kept out of the suite: run with
/// `--nocapture` when the channeling path regresses).
#[test]
#[ignore]
fn debug_bolt_strike() {
    let (mut srv, mut c) = boot();
    let creeper = {
        let out = srv.cmd("summon minecraft:creeper 4.5 201.0 0.5 {NoAI:1b}");
        assert!(out.contains("Summoned"), "summon creeper: {out}");
        srv.server
            .overworld()
            .entities
            .iter()
            .filter(|e| !e.removed && e.kind.type_name() == "minecraft:creeper")
            .map(|e| e.eid)
            .last()
            .expect("creeper missing")
    };
    held_trident(&mut srv, &mut c, &[("channeling", 1)]);
    // A real storm: `/weather` writes `WeatherData`, which the level tick
    // mirrors onto `server.weather_rain`.
    srv.cmd("weather thunder 3000");
    srv.tick_n(2);

    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);
    let trident = first_trident(&srv);
    srv.tick_until("hit", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { dealt: true, .. }))
    });
    let bolt = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Lightning { .. }))
        .map(|e| e.eid)
        .expect("bolt");
    for i in 0..10 {
        let b = srv.server.entity_of(bolt);
        let (life, hits) = match b.map(|e| &e.data) {
            Some(EntData::Lightning { life, hit_entities, .. }) => (*life, hit_entities.clone()),
            _ => (-99, Vec::new()),
        };
        let cpos = srv.server.entity_of(creeper).map(|e| e.pos);
        println!("creeper_eid={creeper} bolt_eid={bolt}");
        let bpos = b.map(|e| e.pos);
        let hp = srv.server.entity_of(creeper).map(|e| match &e.data {
            EntData::Mob(m) => m.living.health,
            _ => -1.0,
        });
        let inv = srv.server.entity_of(creeper).map(|e| match &e.data {
            EntData::Mob(m) => (m.living.damage_cooldown_time, m.living.last_hurt),
            _ => (-1, -1.0),
        });
        println!("t={i} bolt={bpos:?} life={life} hits={hits:?} creeper={cpos:?} hp={hp:?} inv={inv:?}");
        srv.tick();
    }
}

/// The same hit WITHOUT a thunderstorm summons no lightning
/// (`weather_check thundering: true` fails).
#[test]
fn channeling_stays_silent_without_a_thunderstorm() {
    let (mut srv, mut c) = boot();
    let zombie = summon_zombie(&mut srv, 4.5);
    held_trident(&mut srv, &mut c, &[("channeling", 1)]);
    assert!(!srv.server.core.weather_thunder, "no thunderstorm by default");

    aim(&mut srv, &mut c, Vec3::new(4.5, FEET_Y + 0.9, 0.5));
    throw(&mut srv, &mut c);

    let trident = first_trident(&srv);
    srv.tick_until("the trident hits the zombie", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { dealt: true, .. }))
    });
    // The hit lands…
    assert!(mob_health(&srv, zombie) < 20.0, "the trident hit");
    // …but no bolt appears.
    let bolts = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Lightning { .. }))
        .count();
    assert_eq!(bolts, 0, "no lightning without a thunderstorm");
}

/// Whether the lightning rod at `(6, 201, 0)` is powered.
fn rod_powered(server: &beichen_server::Server) -> bool {
    server
        .overworld()
        .world
        .block_state(BlockPos::new(6, FEET_Y as i32, 0))
        .property("powered")
        .map(|p| p.to_string())
        .as_deref()
        == Some("true")
}

/// Channeling's `hit_block` strike (`channeling.json` `minecraft:hit_block`,
/// `ThrownTrident.hitBlockEnchantmentEffects`, `ThrownTrident`): a thunderstorm
/// trident that sticks in an open-sky lightning rod summons a bolt on the rod, which powers it
/// (`LightningRodBlock.onLightningStrike`). A block hit does not set `dealtDamage`.
#[test]
fn channeling_strikes_the_lightning_rod_a_trident_sticks_in() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 6 201 0 minecraft:lightning_rod");
    held_trident(&mut srv, &mut c, &[("channeling", 1)]);
    // A real storm: `/weather` writes `WeatherData`, which the level tick
    // mirrors onto `server.weather_rain`.
    srv.cmd("weather thunder 3000");
    srv.tick_n(2);


    aim(&mut srv, &mut c, Vec3::new(6.5, FEET_Y + 0.5, 0.5));
    throw(&mut srv, &mut c);

    let trident = first_trident(&srv);
    srv.tick_until("the trident sticks in the rod", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { in_ground: true, .. }))
    });
    assert!(!live_tridents(&srv)[0].1.dealt, "a block hit leaves dealtDamage clear");
    srv.tick_until("the strike powers the rod", 60, |s| rod_powered(s));
}

/// The same stick without a thunderstorm: `weather_check thundering` fails, so no bolt
/// strikes the rod (`channeling.json` `hit_block` requirements).
#[test]
fn channeling_leaves_the_rod_alone_without_a_thunderstorm() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 6 201 0 minecraft:lightning_rod");
    held_trident(&mut srv, &mut c, &[("channeling", 1)]);
    assert!(!srv.server.core.weather_thunder, "no thunderstorm by default");

    aim(&mut srv, &mut c, Vec3::new(6.5, FEET_Y + 0.5, 0.5));
    throw(&mut srv, &mut c);

    let trident = first_trident(&srv);
    srv.tick_until("the trident sticks in the rod", 200, |s| {
        s.entity_of(trident).is_some_and(|e| matches!(&e.data, EntData::Trident { in_ground: true, .. }))
    });
    srv.tick_n(20);
    assert!(!rod_powered(&srv.server), "no bolt, so the rod stays unpowered");
    let bolts = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && matches!(e.data, EntData::Lightning { .. }))
        .count();
    assert_eq!(bolts, 0, "no lightning without a thunderstorm");
}

/// `TridentItem.releaseUsing` and `use` refuse only `nextDamageWillBreak()` (`TridentItem`), which
/// needs `isDamageableItem` (`ItemStack`), and `hurtWithoutBreaking` skips a stack that is not damageable
/// (`ItemStack`): an unbreakable trident at `max_damage - 1` still throws and takes no wear.
#[test]
fn an_unbreakable_trident_one_point_from_breaking_still_throws_without_wear() {
    let (mut srv, mut c) = boot();
    held_trident(&mut srv, &mut c, &[]);
    let worn = {
        let eid = srv.eid(N);
        let p = srv.server.players.players.get_mut(&eid).unwrap();
        let flat = 36 + p.inventory.selected as usize;
        let stack = p.inventory.slots[flat].0.as_mut().unwrap();
        let max = beichen_menu::max_damage(stack);
        stack.patch.set_named("unbreakable", DataComponent::Unit);
        stack.patch.set_named("damage", DataComponent::Int(max - 1));
        p.inventory.dirty.insert(flat);
        max - 1
    };
    aim(&mut srv, &mut c, Vec3::new(14.5, FEET_Y + 3.0, 0.5));
    throw(&mut srv, &mut c);
    srv.tick_n(2);
    let tridents = live_tridents(&srv);
    assert_eq!(tridents.len(), 1, "the unbreakable trident is thrown");
    let thrown = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|e| !e.removed && matches!(e.data, EntData::Trident { .. }))
        .expect("thrown trident");
    let EntData::Trident { stack, .. } = &thrown.data else { unreachable!("filtered to tridents") };
    assert_eq!(beichen_menu::damage(stack), worn, "the throw wears an unbreakable trident by nothing");
}
