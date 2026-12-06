//! Gossip transfer between nearby villagers (`Villager.gossip`,
//! `Villager`, reached from `TradeWithVillager.tick`): a transfer
//! runs `GossipContainer.transferFrom(source, random, 10)` only when BOTH
//! villagers are past the 1200-tick `lastGossipTime` cooldown (or the clock
//! moved back); a transfer stamps both villagers.

use beichen_player::entity::gossip::GossipType;
use beichen_player::entity::living::MobVariant;
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use uuid::Uuid;

const N: &str = "Gossip";

/// A gossip target that is not a player: the container keys by UUID only.
fn stranger(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn villagers(srv: &TestServer) -> Vec<i32> {
    srv.server
        .overworld()
        .entities
        .iter()
        .filter(|e| matches!(&e.data, EntData::Mob(m) if m.type_name() == "minecraft:villager"))
        .map(|e| e.eid)
        .collect()
}

fn game_time(srv: &TestServer) -> i64 {
    srv.server.level(Default::default()).world_ticks.game_time()
}

/// Mutate one villager's variant in place (the server's entity store).
fn with_variant(srv: &mut TestServer, eid: i32, f: impl FnOnce(&mut MobVariant)) {
    let e = srv.server.overworld_mut().entities.get_mut(eid).expect("villager live");
    let EntData::Mob(mob) = &mut e.data else { panic!("not a mob") };
    f(&mut mob.variant);
}

/// `(gossip entries, lastGossipTime)` of one villager.
fn gossip_state(srv: &TestServer, eid: i32) -> (Vec<(Uuid, GossipType, i32)>, i64) {
    let e = srv.server.entity_of(eid).expect("villager live");
    let EntData::Mob(mob) = &e.data else { panic!("not a mob") };
    let MobVariant::Villager { gossips, last_gossip_time, .. } = &mob.variant else {
        panic!("not a villager")
    };
    (gossips.unpack(), *last_gossip_time)
}

#[test]
fn gossip_transfers_between_nearby_villagers_once_both_are_past_the_cooldown() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    // `villager_schedule` (`villagers.rs` ADULT_SCHEDULE): 11000-12000 is IDLE;
    // the setup's 6000 is WORK, where `TradeWithVillager` never runs.
    srv.cmd("time set 11500");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The handshake's tick count depends on host load; restart the IDLE window now so it cannot run past 12000.
    srv.cmd("time set 11500");
    for x in [2, 4] {
        let out = srv.cmd(&format!(
            "summon minecraft:villager {x} 201 2 {{VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}"
        ));
        assert!(out.contains("Summoned"), "summon failed: {out}");
    }
    srv.tick_n(4);
    c.sync(&mut srv, 2);
    let ids = villagers(&srv);
    assert_eq!(ids.len(), 2, "two villagers live");
    // Which villager ticks first follows entity-store order, and that order can change, so
    // the assertions below name the receiver from the outcome, not from the order.
    let (a, b) = (ids[0], ids[1]);

    // Each villager holds one major-negative gossip about its own stranger (25, decay 10).
    // Both timestamps are 2000 ticks old, so the cooldown does not block either one.
    let (x, y) = (stranger(77), stranger(78));
    let long_ago = game_time(&srv) - 2000;
    with_variant(&mut srv, a, |v| {
        if let MobVariant::Villager { gossips, last_gossip_time, .. } = v {
            gossips.add(x, GossipType::MajorNegative, 25);
            *last_gossip_time = long_ago;
        }
    });
    with_variant(&mut srv, b, |v| {
        if let MobVariant::Villager { gossips, last_gossip_time, .. } = v {
            gossips.add(y, GossipType::MajorNegative, 25);
            *last_gossip_time = long_ago;
        }
    });

    // `a` gossiped just now: its own cooldown fails the gate. The transfer needs BOTH villagers
    // past the cooldown (`Villager`), so nothing moves and `b` is not stamped.
    let now = game_time(&srv);
    with_variant(&mut srv, a, |v| {
        if let MobVariant::Villager { last_gossip_time, .. } = v {
            *last_gossip_time = now;
        }
    });
    srv.tick_n(60);
    let (ga, la) = gossip_state(&srv, a);
    let (gb, lb) = gossip_state(&srv, b);
    assert_eq!(ga, vec![(x, GossipType::MajorNegative, 25)], "a is on cooldown: no transfer");
    assert_eq!(gb, vec![(y, GossipType::MajorNegative, 25)], "b received nothing");
    assert_eq!(la, now, "a's stamp is unchanged");
    assert_eq!(lb, long_ago, "a blocked gate stamps neither villager");

    // Both past the cooldown: the first villager whose gate passes runs `Villager.gossip`
    // (`Villager`). It takes the other's entry at 25 - decayPerTransfer 10 = 15
    // and stamps BOTH villagers with the same timestamp, so the second one is then blocked.
    let now = game_time(&srv);
    with_variant(&mut srv, a, |v| {
        if let MobVariant::Villager { last_gossip_time, .. } = v {
            *last_gossip_time = long_ago;
        }
    });
    srv.tick_n(60);
    let (ga, la) = gossip_state(&srv, a);
    let (gb, lb) = gossip_state(&srv, b);
    let a_took_b = ga.contains(&(y, GossipType::MajorNegative, 15));
    let b_took_a = gb.contains(&(x, GossipType::MajorNegative, 15));
    assert!(a_took_b ^ b_took_a, "exactly one villager takes the other's entry: a={ga:?} b={gb:?}");
    if a_took_b {
        assert_eq!(ga.len(), 2, "a keeps its own entry and gains b's");
        assert!(ga.contains(&(x, GossipType::MajorNegative, 25)), "a keeps its own entry at 25");
        assert_eq!(gb, vec![(y, GossipType::MajorNegative, 25)], "the source keeps its entry");
    } else {
        assert_eq!(gb.len(), 2, "b keeps its own entry and gains a's");
        assert!(gb.contains(&(y, GossipType::MajorNegative, 25)), "b keeps its own entry at 25");
        assert_eq!(ga, vec![(x, GossipType::MajorNegative, 25)], "the source keeps its entry");
    }
    assert_eq!(la, lb, "the transfer stamps both villagers with the same timestamp");
    assert!(la > now, "the transfer stamps lastGossipTime after the phase started");
}

/// Summons a plains villager with no profession at `(x, 201, z)`.
fn summon_villager(srv: &mut TestServer, x: f64, z: f64) -> i32 {
    srv.summon(
        "minecraft:villager",
        x,
        201.0,
        z,
        "{VillagerData:{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}",
    )
}

/// The partner scan walks the store's mob cell index over the 8-block sensor box, not the whole level: two villagers on
/// opposite sides of an index cell boundary still gossip, and one outside the 8 blocks does not take part.
#[test]
fn the_partner_scan_crosses_index_cells_and_stops_at_eight_blocks() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("time set 11500");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The handshake's tick count depends on host load; restart the IDLE window now so it cannot run past 12000.
    srv.cmd("time set 11500");
    // `a` and `b` straddle x = 0 (an index cell boundary) 2 blocks apart, close enough that wandering cannot part them
    // before the scan fires; `far` is 13 from `b` and 15 from `a`.
    let a = summon_villager(&mut srv, -0.5, 2.5);
    let b = summon_villager(&mut srv, 1.5, 2.5);
    let far = summon_villager(&mut srv, 14.5, 2.5);
    srv.tick_n(2);
    let long_ago = game_time(&srv) - 2000;
    let (x, y, z) = (stranger(81), stranger(82), stranger(83));
    for (eid, key) in [(a, x), (b, y), (far, z)] {
        with_variant(&mut srv, eid, |v| {
            if let MobVariant::Villager { gossips, last_gossip_time, .. } = v {
                gossips.add(key, GossipType::MajorNegative, 25);
                *last_gossip_time = long_ago;
            }
        });
    }
    // Each villager's partner search runs one tick in 20 (the sensor cadence), so allow a full period.
    for _ in 0..40 {
        srv.tick();
        let (ga, _) = gossip_state(&srv, a);
        if ga.contains(&(y, GossipType::MajorNegative, 15)) || gossip_state(&srv, b).0.contains(&(x, GossipType::MajorNegative, 15)) {
            break;
        }
    }
    let (ga, _) = gossip_state(&srv, a);
    let (gb, _) = gossip_state(&srv, b);
    let (gf, lf) = gossip_state(&srv, far);
    assert!(
        ga.contains(&(y, GossipType::MajorNegative, 15)) ^ gb.contains(&(x, GossipType::MajorNegative, 15)),
        "the pair across the cell boundary exchanged gossip: a={ga:?} b={gb:?}"
    );
    assert_eq!(gf, vec![(z, GossipType::MajorNegative, 25)], "the far villager is not a partner of anyone");
    assert_eq!(lf, long_ago, "the far villager was not stamped");
}

/// Cost probe for the partner scans (`gossip_step`, `breed_step`) with many lone idle villagers and many other entities
/// loaded: run with `--ignored --nocapture` and read `ms/tick`. Before the cell index each lone villager walked the whole
/// entity store twice per tick.
#[test]
#[ignore = "measurement, not a regression gate"]
fn partner_scan_cost_with_many_villagers_and_entities() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    srv.cmd("forceload add -64 -64 64 64");
    for cx in [-64, -32, 0, 32] {
        for cz in [-64, -32, 0, 32] {
            srv.cmd(&format!("fill {cx} 200 {cz} {} 200 {} minecraft:stone", cx + 31, cz + 31));
        }
    }
    srv.cmd("time set 11500");
    srv.cmd("gamerule spawn_mobs false");
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    let villager_count = std::env::var("PROBE_VILLAGERS").ok().and_then(|v| v.parse().ok()).unwrap_or(169);
    let item_count = std::env::var("PROBE_ITEMS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    // `PROBE_INTERVAL=1` refreshes every villager's partner list every tick (the query cost, undiluted); the default is
    // the shipped 20-tick cadence.
    if let Some(v) = std::env::var("PROBE_INTERVAL").ok().and_then(|v| v.parse().ok()) {
        beichen_server::gameplay::mobs::villagers::set_partner_list_interval(v);
    }
    let mut ids = Vec::new();
    for i in 0..villager_count {
        // One villager per 10x10 block cell, so none has a partner.
        let (gx, gz) = (i % 13, i / 13);
        ids.push(summon_villager(&mut srv, -59.5 + gx as f64 * 10.0, -59.5 + gz as f64 * 10.0));
    }
    for i in 0..item_count {
        // Items two blocks apart do not merge.
        let (gx, gz) = (i % 60, i / 60);
        srv.cmd(&format!(
            "summon minecraft:item {} 201.0 {} {{Item:{{id:\"minecraft:stone\",count:1}},NoGravity:1b,PickupDelay:32767s}}",
            -59.0 + gx as f64 * 2.0,
            -59.0 + gz as f64 * 2.0
        ));
    }
    // Past the 1200-tick transfer cooldown (a fresh villager's `lastGossipTime` 0 only passes it once the world is 1200
    // ticks old), so the partner search really runs every tick.
    for &eid in &ids {
        with_variant(&mut srv, eid, |v| {
            if let MobVariant::Villager { food_level, last_gossip_time, .. } = v {
                *food_level = 12;
                *last_gossip_time = -5000;
            }
        });
    }
    srv.tick_n(20);
    // On-CPU time of this thread (`/proc/thread-self/schedstat`, first field in ns), so a loaded host does not
    // move the number; wall time is printed beside it.
    let cpu_ns = || {
        std::fs::read_to_string("/proc/thread-self/schedstat")
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()))
            .unwrap_or(0)
    };
    let (start, cpu_start) = (std::time::Instant::now(), cpu_ns());
    let ticks = 60;
    srv.tick_n(ticks);
    let wall = start.elapsed().as_secs_f64() * 1000.0 / f64::from(ticks);
    let cpu = (cpu_ns() - cpu_start) as f64 / 1.0e6 / f64::from(ticks);
    eprintln!("PARTNER_SCAN_PROBE villagers={villager_count} items={item_count} cpu_ms/tick={cpu:.3} wall_ms/tick={wall:.3}");

    // The scan alone: `inactive_tick(.., false)` is `unhappy_step` + `gossip_step`, the same villager pass an inactive
    // villager runs every tick. Every villager is idle and alone, so each call is a full partner search that finds nobody.
    // Far villagers are never activity-updated by the tick, so one active pass first moves each into its scheduled IDLE
    // activity (`gossip_step` only searches in IDLE or MEET).
    for &eid in &ids {
        beichen_server::gameplay::mobs::villagers::post_travel(&mut srv.server, eid);
    }
    // One tick between rounds advances game time over several 20-tick refresh periods; only the call loops are timed, in
    // wall time (the loop is a few tens of microseconds, below `schedstat`'s resolution), the thread being on-CPU
    // throughout.
    let rounds = 100;
    let mut spent = std::time::Duration::ZERO;
    for _ in 0..rounds {
        srv.tick();
        let t0 = std::time::Instant::now();
        for &eid in &ids {
            beichen_server::gameplay::mobs::villagers::inactive_tick(&mut srv.server, eid, false);
        }
        spent += t0.elapsed();
    }
    let per_call_ns = spent.as_nanos() as f64 / f64::from(rounds * villager_count as u32);
    eprintln!("PARTNER_SCAN_PROBE_CALL villagers={villager_count} items={item_count} ns/call={per_call_ns:.0}");
}

/// An idle server with the player at the origin and the IDLE window of the villager schedule open.
fn boot_idle() -> (TestServer, FakeClient) {
    let mut srv = TestServer::with_profile("vanilla").expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    // The handshake's tick count depends on host load; restart the IDLE window now so it cannot run past 12000.
    srv.cmd("time set 11500");
    (srv, c)
}

/// Makes `eid` past the gossip cooldown (so its partner search runs) or inside it (so it never starts one).
fn set_gossip_ready(srv: &mut TestServer, eid: i32, ready: bool) {
    let stamp = if ready { game_time(srv) - 2000 } else { game_time(srv) };
    with_variant(srv, eid, |v| {
        if let MobVariant::Villager { last_gossip_time, .. } = v {
            *last_gossip_time = stamp;
        }
    });
}

fn partner_ids(srv: &TestServer, eid: i32) -> Vec<i32> {
    beichen_server::gameplay::mobs::villagers::cached_partner_list(&srv.server, eid).map(|(_, ids)| ids).unwrap_or_default()
}

/// Sets this thread's partner-list interval for one test and puts the shipped one back afterwards.
struct IntervalGuard;

impl IntervalGuard {
    fn set(ticks: i64) -> Self {
        beichen_server::gameplay::mobs::villagers::set_partner_list_interval(ticks);
        Self
    }
}

impl Drop for IntervalGuard {
    fn drop(&mut self) {
        beichen_server::gameplay::mobs::villagers::set_partner_list_interval(20);
    }
}

/// Ticks until `eid` has made a partner search (the villager must be in its IDLE activity and past the cooldown).
fn tick_until_searched(srv: &mut TestServer, eid: i32) {
    for _ in 0..80 {
        if beichen_server::gameplay::mobs::villagers::cached_partner_list(&srv.server, eid).is_some() {
            return;
        }
        srv.tick();
    }
    panic!("villager {eid} made no partner search in 80 ticks");
}

/// The villager's `NearestLivingEntitySensor` list is sorted by `distanceToSqr` (`NearestLivingEntitySensor`), so
/// the partner searches take the nearest villager first, whatever the store order.
#[test]
fn the_partner_list_is_nearest_first() {
    let _g = IntervalGuard::set(1);
    let (mut srv, _c) = boot_idle();
    // Spawned far to near, so store order is the reverse of distance order.
    let far = summon_villager(&mut srv, 7.5, 2.5);
    let mid = summon_villager(&mut srv, 5.0, 2.5);
    let near = summon_villager(&mut srv, 2.5, 2.5);
    let me = summon_villager(&mut srv, 0.5, 2.5);
    srv.tick_n(2);
    for eid in [far, mid, near, me] {
        set_gossip_ready(&mut srv, eid, eid == me);
    }
    tick_until_searched(&mut srv, me);
    srv.tick_n(2);
    assert_eq!(partner_ids(&srv, me), vec![near, mid, far], "nearest first");
}

/// `Sensor.isEntityTargetable` requires line of sight (`TargetingConditions`, `Mob.getSensing().hasLineOfSight`): a
/// villager behind a solid wall is not in the list, and enters it at the first refresh after the wall is gone.
#[test]
fn a_villager_behind_a_wall_is_not_a_partner() {
    let _g = IntervalGuard::set(1);
    let (mut srv, _c) = boot_idle();
    srv.cmd("fill 2 201 0 2 204 6 minecraft:stone");
    let me = summon_villager(&mut srv, 0.5, 2.5);
    let behind = summon_villager(&mut srv, 4.5, 2.5);
    let beside = summon_villager(&mut srv, 0.5, 5.5);
    srv.tick_n(2);
    set_gossip_ready(&mut srv, me, true);
    set_gossip_ready(&mut srv, behind, false);
    set_gossip_ready(&mut srv, beside, false);
    tick_until_searched(&mut srv, me);
    srv.tick_n(2);
    let list = partner_ids(&srv, me);
    assert!(list.contains(&beside), "the villager in the open is a candidate: {list:?}");
    assert!(!list.contains(&behind), "a villager behind the wall is not: {list:?}");
    srv.cmd("fill 2 201 0 2 204 6 minecraft:air");
    srv.tick_n(3);
    assert!(partner_ids(&srv, me).contains(&behind), "with the wall gone it is");
}

/// The list is a snapshot refreshed every `interval` ticks (`Sensor.tick`, `Sensor`): a villager that arrives
/// just after a refresh is not a candidate until the next one, and a removed villager stays in the list until the next
/// refresh drops it.
#[test]
fn the_partner_list_changes_only_on_a_refresh() {
    let _g = IntervalGuard::set(30);
    let (mut srv, _c) = boot_idle();
    let me = summon_villager(&mut srv, 0.5, 2.5);
    srv.tick_n(2);
    set_gossip_ready(&mut srv, me, true);
    // `refresh_at` of the villager's list: it moves on exactly when the list is rebuilt.
    let refresh_at = |srv: &TestServer| {
        beichen_server::gameplay::mobs::villagers::cached_partner_list(&srv.server, me).map(|(at, _)| at)
    };
    let tick_until_refresh = |srv: &mut TestServer| {
        let before = refresh_at(srv);
        for _ in 0..=30 {
            srv.tick();
            if refresh_at(srv) != before && before.is_some() {
                return;
            }
        }
        panic!("the list was not refreshed within one interval");
    };
    tick_until_searched(&mut srv, me);
    assert!(refresh_at(&srv).is_some(), "the villager has searched");
    tick_until_refresh(&mut srv);
    // A refresh has just happened: a villager spawned now is missed until the next one.
    let newcomer = summon_villager(&mut srv, 3.5, 2.5);
    set_gossip_ready(&mut srv, newcomer, false);
    let next = refresh_at(&srv).expect("list");
    while game_time(&srv) + 1 < next {
        srv.tick();
        assert!(!partner_ids(&srv, me).contains(&newcomer), "the newcomer is not in the list before the next refresh");
    }
    tick_until_refresh(&mut srv);
    assert!(partner_ids(&srv, me).contains(&newcomer), "the next refresh picks the newcomer up");
    // Removing it leaves the stale list alone until the refresh after.
    srv.server.entity_of_mut(newcomer).expect("newcomer").removed = true;
    srv.tick();
    assert!(partner_ids(&srv, me).contains(&newcomer), "the list is stale between refreshes");
    tick_until_refresh(&mut srv);
    assert!(!partner_ids(&srv, me).contains(&newcomer), "the refresh after the removal drops it");
}

/// `TargetingConditions.test` (`TargetingConditions`) sees a target from `max(range * visibilityPercent, 2.0)`
/// blocks, and `LivingEntity.getVisibilityPercent` (`LivingEntity`) is `0.7 * max(armorCover, 0.1)` for an
/// invisible one: with a villager's follow range of 32 an unarmoured invisible villager is seen from about 2.2 blocks.
#[test]
fn an_invisible_villager_is_a_partner_only_up_close() {
    let _g = IntervalGuard::set(1);
    let (mut srv, _c) = boot_idle();
    let nbt = |tag: &str| {
        format!("{{Tags:[\"{tag}\"],VillagerData:{{type:\"minecraft:plains\",profession:\"minecraft:none\",level:1}}}}")
    };
    let me = summon_villager(&mut srv, 0.5, 2.5);
    let visible = srv.summon("minecraft:villager", 3.5, 201.0, 2.5, &nbt("vis"));
    let far = srv.summon("minecraft:villager", 0.5, 201.0, 7.5, &nbt("far"));
    let near = srv.summon("minecraft:villager", 0.5, 201.0, 4.0, &nbt("near"));
    srv.cmd("effect give @e[tag=far] minecraft:invisibility 1000 0 true");
    srv.cmd("effect give @e[tag=near] minecraft:invisibility 1000 0 true");
    srv.tick_n(2);
    set_gossip_ready(&mut srv, me, true);
    for eid in [visible, far, near] {
        set_gossip_ready(&mut srv, eid, false);
    }
    tick_until_searched(&mut srv, me);
    srv.tick_n(2);
    let list = partner_ids(&srv, me);
    assert!(list.contains(&visible), "a visible villager 3 blocks away is a candidate: {list:?}");
    assert!(list.contains(&near), "an invisible villager 1.5 blocks away is: {list:?}");
    assert!(!list.contains(&far), "an invisible villager 5 blocks away is not: {list:?}");
}
