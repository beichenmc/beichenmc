//! The two timed `addTicketWithRadius` ticket kinds and their keep-active
//! effect on the level, plus the spawn-preparation tickets the level places while
//! a player waits (`PlayerSpawnFinder`, `SimulationChunkTracker`,
//! `PrepareSpawnTask`):
//!
//! - `TicketType.PORTAL` (`TicketType`) — level 30 (`FULL` − 3),
//!   radius 3 (`Entity.placePortalTicket`, `Entity`), timeout
//!   300, `FLAG_KEEP_DIMENSION_ACTIVE`. A level with only a portal ticket and
//!   no players keeps `emptyTime` at 1 (simulated) for exactly the ticket's
//!   lifetime, then decays to the 300-tick gate (`ServerLevel`).
//! - `TicketType.ENDER_PEARL` (`TicketType`) — level 31, radius 2,
//!   timeout 40 (`ServerPlayer.placeEnderPearlTicket`,
//!   `ServerPlayer`), placed from `ThrownEnderpearl.tick`
//!    while the pearl flies. The ticket loads the pearl's chunk,
//!   so a pearl leaving the thrower's simulation square keeps flying over
//!   terrain nothing else loads.
//!
//! `TicketStorage.purgeStaleTickets` counts a ticket down once per
//! tick and drops it at `ticksLeft < 0` (`Ticket`), so a fresh
//! ticket is live for `timeout + 1` ticks.

use beichen_player::entity::store::{EntData, ThrowableKind};
use beichen_server::gameplay::entities;
use beichen_server::level::{LevelId, EMPTY_TIME_LIMIT};
use beichen_testkit::{FakeClient, TestServer, IO_WAIT_TICKS};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;

/// A stone floor at y=200 (x, z in ±32), with the platform chunks pinned
/// through `force_loaded_mode` residency pins only. Those pins are Paper
/// `PLUGIN_TICKET`s: they keep chunks resident but carry no keep-active flag
/// (`TicketType`), so the level is inactive until a real ticket
/// says otherwise.
fn boot_pinned_floor() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.ensure_chunks(BlockPos::new(0, 200, 0), 1);
    for cx in -1..=1 {
        for cz in -1..=1 {
            srv.server.overworld_mut().world.force_loaded_mode.insert(ChunkPos::new(cx, cz));
        }
    }
    srv.cmd("fill -32 199 -32 32 199 32 minecraft:bedrock");
    srv.cmd("fill -32 200 -32 32 200 32 minecraft:stone");
    srv.cmd("fill -32 201 -32 32 215 32 minecraft:air");
    srv
}

fn item_age(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("item alive").data {
        EntData::Item { age, .. } => *age,
        _ => panic!("not an item"),
    }
}

/// Summon one item on the floor and return its eid once it is in the store.
fn summon_item(srv: &mut TestServer) -> i32 {
    // An item with no `Item` is discarded on load (`ItemEntity`), so the summon names a stack.
    let out = srv.cmd(r#"summon item 2 201 2 {Item:{id:"minecraft:stone",count:1}}"#);
    assert!(out.contains("Summoned"), "item summon failed: {out}");
    srv.tick_n(1);
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .expect("item in the store")
}

/// `Entity.placePortalTicket` → `PORTAL` ticket → `shouldKeepDimensionActive`
/// (`TicketStorage`): with no player in the level, the ticket is
/// the only keep-active source, so the entity loop runs while it lives and the
/// `emptyTime` gate closes again once it expires.
#[test]
fn a_portal_ticket_keeps_the_dimension_active_then_expires() {
    let mut srv = boot_pinned_floor();
    let eid = summon_item(&mut srv);
    assert!(
        !srv.server.overworld().keeps_dimension_active(false),
        "residency pins alone do not keep the dimension active"
    );

    // Let the `emptyTime` gate close with no players and no real ticket: the
    // entity loop stops at 300 (`ServerLevel`).
    srv.tick_until("the emptyTime gate closes", (EMPTY_TIME_LIMIT as u32) + 20, |s| {
        !s.overworld().entities_tick()
    });
    let frozen = item_age(&srv, eid);
    srv.tick_n(5);
    assert_eq!(item_age(&srv, eid), frozen, "no ticket: the item does not age");

    // `Entity.placePortalTicket` at the item's own chunk.
    srv.server.overworld_mut().world.place_portal_ticket(ChunkPos::new(0, 0));
    assert_eq!(srv.server.overworld().world.portal_tickets().len(), 1);
    assert!(
        srv.server.overworld().keeps_dimension_active(false),
        "a PORTAL ticket keeps the level active with no players"
    );
    // Level 30 = FULL − radius 3, so the ticket's own chunk ticks entities.
    assert!(
        srv.server.overworld().world.is_entity_ticking(ChunkPos::new(0, 0)),
        "PORTAL level 30 is below ENTITY_TICKING_LEVEL"
    );

    // `TicketType.PORTAL` timeout 300: fresh `ticksLeft` 300, dropped at −1, so
    // the ticket is live across the next 300 ticks (`Ticket`).
    for i in 0..300 {
        let before = item_age(&srv, eid);
        srv.tick_n(1);
        assert_eq!(item_age(&srv, eid), before + 1, "the item ages at tick {i}");
        assert_eq!(
            srv.server.overworld().empty_time,
            1,
            "the keep-active term holds emptyTime at 1 (tick {i})"
        );
    }
    assert_eq!(
        srv.server.overworld().world.portal_tickets().len(),
        1,
        "ticksLeft 0 is still a live ticket"
    );

    // The 301st purge pass brings `ticksLeft` to −1 → `isTimedOut`.
    srv.tick_n(1);
    assert!(
        srv.server.overworld().world.portal_tickets().is_empty(),
        "the PORTAL ticket expires after 301 passes"
    );
    assert!(
        !srv.server.overworld().keeps_dimension_active(false),
        "an expired ticket no longer keeps the dimension active"
    );

    // The gate then counts up to 300 again and the item freezes for good.
    let frozen = item_age(&srv, eid);
    srv.tick_until("the emptyTime gate closes again", (EMPTY_TIME_LIMIT as u32) + 20, |s| {
        !s.overworld().entities_tick()
    });
    let stopped = item_age(&srv, eid);
    assert!(stopped >= frozen, "the item aged while the gate was still open");
    srv.tick_n(5);
    assert_eq!(item_age(&srv, eid), stopped, "after expiry the item stays frozen");
    assert!(srv.server.overworld().empty_time >= EMPTY_TIME_LIMIT);
}

/// A `PORTAL` ticket's level falls off one per chunk: level 30 at its chunk,
/// so entity-ticking within 1 chunk and block-ticking within 2 — the radius is
/// a *loading* radius (3, `TicketStorage.addTicketWithRadius`), and
/// the simulation square is derived from the level, not from the radius.
#[test]
fn a_portal_ticket_ticks_within_one_chunk_of_its_level() {
    let mut srv = boot_pinned_floor();
    srv.server.overworld_mut().world.place_portal_ticket(ChunkPos::new(8, 8));
    srv.tick_n(1);
    let w = &srv.server.overworld().world;
    assert!(w.is_entity_ticking(ChunkPos::new(8, 8)), "the ticket chunk (level 30)");
    assert!(w.is_entity_ticking(ChunkPos::new(9, 9)), "one chunk out is level 31 — entity-ticking");
    assert!(!w.is_entity_ticking(ChunkPos::new(10, 8)), "two chunks out is level 32");
    assert!(w.should_tick_blocks_at(ChunkPos::new(10, 10)), "level 32 still block-ticks");
    assert!(
        !w.should_tick_blocks_at(ChunkPos::new(11, 8)),
        "three chunks out (level 33) is FULL again"
    );
    // The loading radius is 3 chunks: all nine chunks of the ticket's own
    // square are requested.
    assert!(w.portal_tickets().covers(ChunkPos::new(11, 11)), "radius 3 loads");
    assert!(!w.portal_tickets().covers(ChunkPos::new(12, 8)), "four chunks out is not loaded");
}

// ---------------------------------------------------------------------------
// Ender pearl
// ---------------------------------------------------------------------------

const N: &str = "PearlT";

fn boot_with_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn pearl_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:ender_pearl").expect("ender pearl"),
        count: 1,
        patch: Default::default(),
    }
}

fn snowball_stack() -> ItemStack {
    ItemStack {
        item: mc_data::item::Item::from_name("minecraft:snowball").expect("snowball"),
        count: 1,
        patch: Default::default(),
    }
}

/// Throw a throwable east at 2 blocks/tick from high above the platform: the
/// initial upward velocity keeps it airborne well past the assertion window.
fn throw_east(srv: &mut TestServer, kind: ThrowableKind, stack: ItemStack) -> i32 {
    let pid = srv.eid(N);
    entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable { kind, owner: Some(pid), life: 0, stack, accel: 0.0 },
        Vec3::new(1.5, 300.0, 0.5),
        Vec3::new(2.0, 1.0, 0.0),
        0.0,
        0.0,
        Some(pid),
    )
}

fn pos_of(srv: &TestServer, eid: i32) -> Option<Vec3> {
    srv.server.entity_of(eid).map(|e| e.pos)
}

fn chunk_of(p: Vec3) -> ChunkPos {
    ChunkPos::new(p.x.floor() as i32 >> 4, p.z.floor() as i32 >> 4)
}

/// `ThrownEnderpearl.tick`'s ticket arm →
/// `ServerPlayer.placeEnderPearlTicket` (`ServerPlayer`): the
/// pearl's own chunk stays loaded and entity-ticking after the pearl leaves
/// the thrower's simulation square, so it keeps flying over terrain nothing
/// else loads.
#[test]
fn a_flying_pearl_keeps_its_chunk_loaded_past_the_simulation_distance() {
    let (mut srv, _c) = boot_with_player();
    // The harness boots simulation distance 2: entity-ticking ends at chunk
    // `player + 2`.
    assert_eq!(srv.server.core.config.simulation_distance, 2);
    let player_chunk = srv.player(N).chunk_pos();
    let pearl = throw_east(&mut srv, ThrowableKind::EnderPearl, pearl_stack());

    // Paced ticks: chunk loads are asynchronous, and a pearl only ticks in a
    // chunk that is resident at `Full`.
    srv.tick_until("the pearl leaves the simulation square", 300, |s| {
        s
            .entity_of(pearl)
            .map(|e| (chunk_of(e.pos).x - player_chunk.x).abs() > 2)
            .unwrap_or(false)
    });
    let p = pos_of(&srv, pearl).expect("the pearl is still alive");
    let cp = chunk_of(p);
    assert!(
        (cp.x - player_chunk.x).abs() > 2,
        "the pearl is outside the thrower's simulation square (chunk {} vs {})",
        cp.x, player_chunk.x
    );
    // Park the pearl so the chunk under test stops changing, then wait (paced)
    // for the ticket to load and promote it: the ticket is placed at the start
    // of the tick that moved the pearl there and the snapshot is published
    // earlier in the tick (`refresh_ticket_levels` in `PLAYER_TICK`), and the
    // chunk read itself is asynchronous.
    if let Some(e) = srv.server.entity_of_mut(pearl) {
        e.vel = Vec3::default();
    }
    srv.tick_until("the pearl's chunk is loaded and entity-ticking", IO_WAIT_TICKS, |s| {
        s
            .entity_of(pearl)
            .map(|e| {
                let cp = chunk_of(e.pos);
                let w = &s.overworld().world;
                w.chunk(cp).is_some() && w.is_ticking(cp) && w.is_entity_ticking(cp)
            })
            .unwrap_or(false)
    });
    let p = pos_of(&srv, pearl).expect("the pearl is still alive");
    let cp = chunk_of(p);
    let w = &srv.server.overworld().world;
    assert!(w.chunk(cp).is_some(), "the ENDER_PEARL ticket loaded the pearl's chunk");
    assert!(w.is_ticking(cp), "and promoted it to Full");
    assert!(w.is_entity_ticking(cp), "level 31 ticks the pearl's own chunk");
    assert!(
        !w.ender_pearl_tickets().is_empty(),
        "a live ENDER_PEARL ticket backs the flight"
    );

    // Still moving: the ticket keeps the physics step running over the
    // chunk it just loaded. Give the pearl its velocity back.
    if let Some(e) = srv.server.entity_of_mut(pearl) {
        e.vel = Vec3::new(2.0, 0.5, 0.0);
    }
    let before = pos_of(&srv, pearl).expect("alive").x;
    srv.tick_until("the pearl advances", 20, |s| {
        s.entity_of(pearl).map(|e| e.pos.x > before + 1.0).unwrap_or(false)
    });
    assert!(
        pos_of(&srv, pearl).expect("alive").x > before,
        "the pearl keeps flying over terrain nobody else loads"
    );
}

/// The control: a snowball thrown the same way has the same physics but no
/// ticket — `ThrownEnderpearl.tick` is the only place that places one — so it
/// stops where the player's simulation square ends.
#[test]
fn a_snowball_without_a_ticket_stops_past_the_simulation_distance() {
    let (mut srv, _c) = boot_with_player();
    let player_chunk = srv.player(N).chunk_pos();
    let snowball = throw_east(&mut srv, ThrowableKind::Snowball, snowball_stack());

    srv.tick_until("the snowball reaches the square edge", 300, |s| {
        s
            .entity_of(snowball)
            .map(|e| (chunk_of(e.pos).x - player_chunk.x).abs() >= 2)
            .unwrap_or(false)
    });
    // Give the physics a while to try to carry it on.
    srv.tick_n(40);
    let p = pos_of(&srv, snowball).expect("the snowball is still alive");
    let cp = chunk_of(p);
    assert!(
        (cp.x - player_chunk.x).abs() <= 3,
        "the snowball stops near the simulation square edge (chunk {} vs {})",
        cp.x, player_chunk.x
    );
    assert!(
        srv.server.overworld().world.ender_pearl_tickets().is_empty(),
        "a snowball never places an ENDER_PEARL ticket"
    );
    let before = pos_of(&srv, snowball).expect("alive");
    srv.tick_n(10);
    let after = pos_of(&srv, snowball).expect("alive");
    assert_eq!(
        (before.x, before.y, before.z),
        (after.x, after.y, after.z),
        "no ticket: the snowball stays frozen where it left the square"
    );
}

/// `ServerPlayer.registerAndUpdateEnderPearlTicket` (`ServerPlayer`)
/// places a ticket with timeout 40 and resets the level's `emptyTime`; once the
/// pearl is gone the ticket lives out its countdown (41 passes,
/// `Ticket`) and the level decays again.
#[test]
fn a_pearl_ticket_outlives_its_pearl_by_its_timeout() {
    let (mut srv, _c) = boot_with_player();
    let pearl = throw_east(&mut srv, ThrowableKind::EnderPearl, pearl_stack());
    srv.tick_until("the pearl places its ticket", 20, |s| {
        !s.overworld().world.ender_pearl_tickets().is_empty()
    });
    let cp = chunk_of(pos_of(&srv, pearl).expect("alive"));
    let left = srv
        .server
        .overworld()
        .world
        .ender_pearl_tickets()
        .ticks_left(cp)
        .expect("the pearl's own chunk carries the ticket");
    // Placed this tick after the purge pass, so a full 40; the countdown has
    // not run on it yet.
    assert_eq!(left, beichen_world::tickets::ENDER_PEARL_TICKET_TIMEOUT);

    // Remove the pearl the way a hit does; the ticket survives it.
    srv.server.entity_of_mut(pearl).expect("pearl alive").removed = true;
    srv.tick_n(1);
    assert!(srv.server.entity_of(pearl).is_none(), "the pearl is gone");
    assert!(
        !srv.server.overworld().world.ender_pearl_tickets().is_empty(),
        "the ticket outlives the pearl (`isTimedOut` is ticksLeft < 0)"
    );
    for _ in 0..(beichen_world::tickets::ENDER_PEARL_TICKET_TIMEOUT + 2) {
        srv.tick_n(1);
    }
    assert!(
        srv.server.overworld().world.ender_pearl_tickets().is_empty(),
        "the ENDER_PEARL ticket expires once its countdown runs out"
    );
}

// ---------------------------------------------------------------------------
// Portal arrival (the player path)
// ---------------------------------------------------------------------------

const NETHER: LevelId = LevelId(1);

fn block_at(srv: &TestServer, level: LevelId, x: i32, y: i32, z: i32) -> &'static str {
    srv.server
        .level(level)
        .world
        .block_state(BlockPos::new(x, y, z))
        .block()
        .name()
}

/// A real nether trip through a lit frame
/// (`NetherPortalBlock.getPortalDestination` → `Entity.changeDimension` →
/// `postTeleportTransition.onTransition(newEntity)` → `placePortalTicket`,
/// `TeleportTransition`, `Entity`) places a `PORTAL`
/// ticket in the destination level at the exit portal
/// (`NetherPortalBlock`). The destination then keeps itself active
/// with no player standing in it: `emptyTime` stays at 1 for the ticket's 300
/// ticks and only then climbs again.
#[test]
fn a_nether_arrival_places_a_portal_ticket_that_keeps_the_nether_active() {
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    assert_eq!(srv.server.worlds.levels.len(), 3, "vanilla loads 3 dimensions");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.cmd(&format!("gamemode creative {N}"));
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);

    // The lit 4x5 frame from `tools/bots/portal_diff.js`.
    srv.ensure_chunks(BlockPos::new(1000, 200, 1000), 1);
    for cmd in [
        "fill 997 200 997 1006 200 1006 minecraft:stone",
        "fill 997 201 997 1006 215 1006 minecraft:air",
        "fill 1000 201 1000 1003 201 1000 minecraft:obsidian",
        "fill 1000 205 1000 1003 205 1000 minecraft:obsidian",
        "fill 1000 202 1000 1000 204 1000 minecraft:obsidian",
        "fill 1003 202 1000 1003 204 1000 minecraft:obsidian",
        "fill 1001 202 1000 1002 204 1000 minecraft:air",
        "setblock 1001 202 1000 minecraft:fire",
    ] {
        srv.cmd(&format!("execute in minecraft:overworld run {cmd}"));
    }
    srv.tick_n(5);
    assert_eq!(
        block_at(&srv, LevelId::OVERWORLD, 1001, 202, 1000),
        "minecraft:nether_portal",
        "the frame must light"
    );

    // Nether landing pocket: solid stone around a cleared room so the forcer
    // has somewhere to build (the `portal_diff.js` normalization).
    srv.cmd("execute in minecraft:the_nether run forceload add 85 85 165 165");
    srv.tick_until("nether pocket chunks resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        let w = &s.level(NETHER).world;
        (100..=140)
            .step_by(16)
            .all(|x| (100..=140).step_by(16).all(|z| w.chunks.contains_key(&ChunkPos::new(x >> 4, z >> 4))))
    });
    for cmd in [
        // Same normalization as `portal_forcer.rs`; each call stays under the
        // 32768-block `/fill` limit (33×33×29 at most).
        "fill 109 1 109 141 29 141 minecraft:stone",
        "fill 109 30 109 141 54 141 minecraft:stone",
        "fill 109 55 109 141 79 141 minecraft:stone",
        "fill 109 80 109 141 98 141 minecraft:stone",
        "fill 109 99 109 141 99 141 minecraft:stone",
        "fill 109 100 109 141 113 141 minecraft:air",
        "fill 109 114 109 141 126 141 minecraft:air",
        "fill 109 127 109 141 127 141 minecraft:bedrock",
    ] {
        let out = srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
        assert!(out.contains("filled"), "terrain fill must land: {cmd} -> {out}");
    }

    srv.cmd(&format!("tp {N} 1001.5 202.0 1000.5"));
    c.until_server(&mut srv, "arrive in the nether", 400, |s| {
        s.players.players.values().any(|p| p.identity.name == N && p.level == NETHER)
    });

    // The destination carries the `PORTAL` ticket at the exit portal
    // (`NetherPortalBlock` → `placePortalTicket`).
    let p = srv.player(N).pos;
    let arrival_cp = ChunkPos::new(p.x.floor() as i32 >> 4, p.z.floor() as i32 >> 4);
    assert!(
        !srv.server.level(NETHER).world.portal_tickets().is_empty(),
        "the nether arrival places a PORTAL ticket"
    );
    assert!(
        srv.server.level(NETHER).world.portal_tickets().covers(arrival_cp),
        "the ticket covers the arrival chunk"
    );
    assert!(
        srv.server.level(NETHER).world.is_entity_ticking(arrival_cp),
        "level 30 makes the arrival chunk entity-ticking"
    );

    // Send the player back to the overworld; the nether now has no player and
    // the ticket is its only keep-active source.
    srv.cmd(&format!("execute in minecraft:overworld run tp {N} 0.5 201.0 0.5"));
    c.until_server(&mut srv, "back in the overworld", 200, |s| {
        s.players.players.values().all(|p| p.identity.name != N || p.level == LevelId::OVERWORLD)
    });
    assert!(
        srv.server.level(NETHER).keeps_dimension_active(false),
        "the nether stays active on its PORTAL ticket alone"
    );
    let ticks_left = srv
        .server
        .level(NETHER)
        .world
        .portal_tickets()
        .ticks_left(arrival_cp)
        .expect("the arrival chunk still carries the ticket");
    assert!(
        (1..=beichen_world::tickets::PORTAL_TICKET_TIMEOUT).contains(&ticks_left),
        "the countdown is running: {ticks_left}"
    );
    // A few ticks in, `emptyTime` stays at 1 (reset by the ticket, then
    // counted) instead of climbing.
    srv.tick_n(5);
    assert_eq!(
        srv.server.level(NETHER).empty_time,
        1,
        "the ticket keeps the nether's emptyTime reset"
    );
}
