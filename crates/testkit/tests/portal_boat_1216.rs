//! Regression tests for the 2026-12-16 gameplay wave:
//! - Nether portal entity-inside shape (full block cell, not the thin outline)
//!   and cooldown recovery after stepping out of the cell.
//! - Boat placement entity collision (`Level.noCollision` against players and
//!   pushable store entities) without consuming the item.
//! - Boat melee attack sounds (`Player.attack` / `attackVisualEffects`).
//! - Read-only Nether destination warming while a portal listener is still
//!   untrusted, and residency holding of the deferred 5x5 portal square.
//!
//! Vanilla anchors (26.4): `NetherPortalBlock.entityInside` uses the default
//! `BlockBehaviour.getEntityInsideCollisionShape` full block shape;
//! `Entity.setAsInsidePortal` refreshes the cooldown while the entity still
//! touches a portal cell; `BoatItem.use` checks `Level.noCollision(boat,
//! boat.getBoundingBox())`; `Player.attack` plays the sprint knockback cue and
//! `attackVisualEffects`'s strong/weak sound for a non-living vehicle target.

use beichen_player::{PortalKind, PortalProcess};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer, IO_WAIT_TICKS};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const NETHER: LevelId = LevelId(1);

fn player<'a>(s: &'a beichen_server::Server, name: &str) -> &'a beichen_player::Player {
    s.players
        .players
        .values()
        .find(|p| p.identity.name == name)
        .unwrap_or_else(|| panic!("no player {name}"))
}

/// A 4x5 lit frame at `(x, y, z)` (the 2x3 opening starts at `base + (1,1,0)`),
/// written directly so the trip does not depend on the fire lighting path.
fn place_portal(srv: &mut TestServer, level: LevelId, base: BlockPos) {
    let obsidian = mc_data::block::Block::from_name("minecraft:obsidian")
        .expect("obsidian")
        .default_state();
    let portal = mc_data::block::Block::from_name("minecraft:nether_portal")
        .expect("nether_portal")
        .default_state();
    for dx in 0..4 {
        for dy in 0..5 {
            let edge = dx == 0 || dx == 3 || dy == 0 || dy == 4;
            if edge {
                srv.server
                    .set_block(level, BlockPos::new(base.x + dx, base.y + dy, base.z), obsidian, 3);
            }
        }
    }
    for dx in 1..3 {
        for dy in 1..4 {
            srv.server
                .set_block(level, BlockPos::new(base.x + dx, base.y + dy, base.z), portal, 3);
        }
    }
    assert_eq!(
        srv.server.level(level).world.block_state(BlockPos::new(base.x + 1, base.y + 1, base.z)).block().name(),
        "minecraft:nether_portal",
        "the frame must keep its portal cells"
    );
}

/// Load and prepare a stone-floored, clear-air Nether pocket around `at`.
fn nether_pocket(srv: &mut TestServer, at: BlockPos, radius: i32) {
    let (c0, c1) = (at.x - radius >> 4, at.x + radius >> 4);
    let (d0, d1) = (at.z - radius >> 4, at.z + radius >> 4);
    let pocket: Vec<ChunkPos> = (c0..=c1)
        .flat_map(|cx| (d0..=d1).map(move |cz| ChunkPos::new(cx, cz)))
        .collect();
    {
        let w = &mut srv.server.level_mut(NETHER).world;
        w.set_spawn_hold(pocket.iter().copied());
        for &cp in &pocket {
            w.request_load(cp);
        }
    }
    let wait_for = pocket.clone();
    srv.tick_until("nether pocket chunks resident", IO_WAIT_TICKS, move |s| {
        let w = &s.level(NETHER).world;
        wait_for.iter().all(|cp| w.chunks.contains_key(cp))
    });
    srv.server.level_mut(NETHER).world.clear_spawn_hold();
    let (x0, z0) = (c0 * 16, d0 * 16);
    let (x1, z1) = (c1 * 16 + 15, d1 * 16 + 15);
    for cmd in [
        format!("execute in minecraft:the_nether run fill {x0} 100 {z0} {x1} 100 {z1} minecraft:stone"),
        format!("execute in minecraft:the_nether run fill {x0} 101 {z0} {x1} 108 {z1} minecraft:air"),
        format!("execute in minecraft:the_nether run fill {x0} 109 {z0} {x1} 116 {z1} minecraft:air"),
    ] {
        let out = srv.cmd(&cmd);
        assert!(out.contains("filled"), "nether terrain fill must land: {cmd} -> {out}");
    }
}

#[test]
fn portal_process_does_not_advance_when_the_traveller_cannot_use_portals() {
    // `PortalProcessor.processPortalTeleportation`: the increment sits inside
    // the `allowed` branch; a passenger/dead traveller consumes the inside
    // tick but does not accumulate portal time.
    let mut p = PortalProcess::new(PortalKind::Nether, BlockPos::new(0, 64, 0));
    assert!(!p.process(false, 80));
    assert_eq!(p.time, 0, "disallowed inside tick must not advance portalTime");
    assert!(!p.inside_this_tick, "the inside flag is still consumed");
    assert!(!p.process(true, 80), "the following tick decays");
    assert_eq!(p.time, 0);

    // Vanilla compares the pre-increment portalTime and then advances it.
    let mut q = PortalProcess::new(PortalKind::Nether, BlockPos::new(0, 64, 0));
    assert!(q.process(true, 0), "a 0-tick portal fires on its first inside tick");
    assert_eq!(q.time, 1, "and counts that inside tick");
    assert!(!q.process(true, 0), "the next tick decays (the inside flag was consumed)");
    assert_eq!(q.time, 0);
}

#[test]
fn nether_portal_cell_edge_arms_and_cooldown_recovers_after_leaving() {
    const NAME: &str = "PortalEdge1216";
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    // Overworld frame at (4, 201, 0): interior cells x 5..=6, y 202..=204, z 0.
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    // Nether frame at (0, 101, 0): interior cells x 1..=2, y 102..=104, z 0.
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.cmd(&format!("gamemode survival {NAME}"));
    c.sync(&mut srv, 4);

    // Inside the portal block cell (z 0..1) but outside the thin outline plane
    // (z 0.375..0.625): box z is [-0.27, 0.33]. Vanilla's entity-inside shape is
    // the full cell, so the process must arm here.
    srv.tp(NAME, 5.5, 202.0, 0.03);
    c.sync(&mut srv, 3);
    assert_eq!(
        srv.player(NAME).portal_process.map(|p| p.kind),
        Some(PortalKind::Nether),
        "a box overlapping the portal cell outside the thin outline must arm the process"
    );
    c.until_server(&mut srv, "edge contact carries the player into the nether", 400, |s| {
        player(s, NAME).level == NETHER
    });
    assert_eq!(srv.player(NAME).level, NETHER);

    // Standing in the destination portal cell refreshes the 10-tick cooldown
    // (vanilla `Entity.setAsInsidePortal`), but the carried process decays and
    // clears: it must not stay stuck while the player waits.
    c.sync(&mut srv, 30);
    let p = srv.player(NAME);
    assert!(
        p.portal_process.is_none(),
        "the carried portal process must expire while standing on cooldown, got {:?}",
        p.portal_process
    );
    assert!(p.portal_cooldown > 0, "standing in the destination portal refreshes the cooldown");

    // Step out of the portal cell: the cooldown now decays to 0 within the
    // player delay (10 ticks) instead of being pinned at 10 by the overlap.
    srv.cmd(&format!("execute in minecraft:the_nether run tp {NAME} 1.5 102.0 3.5"));
    c.until_server(&mut srv, "portal cooldown reaches 0 outside the portal", 40, |s| {
        player(s, NAME).portal_cooldown == 0
    });
    assert_eq!(srv.player(NAME).portal_cooldown, 0);
    assert!(srv.player(NAME).portal_process.is_none());

    // Re-enter the same edge cell with the cooldown clear: a fresh process
    // arms and the return trip completes.
    srv.cmd(&format!("execute in minecraft:the_nether run tp {NAME} 1.5 102.0 0.03"));
    c.until_server(&mut srv, "re-entry at the cell edge returns to the overworld", 400, |s| {
        player(s, NAME).level == LevelId::OVERWORLD
    });
    assert_eq!(srv.player(NAME).level, LevelId::OVERWORLD);
}

fn hand_count(srv: &TestServer, name: &str) -> i32 {
    let p = srv.player(name);
    let slot = beichen_server::gameplay::items::hand_slot(p, 0);
    p.inventory.slots[slot].0.as_ref().map(|s| s.count).unwrap_or(0)
}

fn has_boat(srv: &TestServer, level: LevelId) -> bool {
    srv.server
        .level(level)
        .entities
        .iter()
        .any(|e| !e.removed && e.kind.type_name() == "minecraft:oak_boat")
}

#[test]
fn boat_placement_rejects_an_overlapping_player_and_succeeds_in_clear_space() {
    const NAME: &str = "BoatPlace1216";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.cmd(&format!("gamemode survival {NAME}"));
    srv.tp(NAME, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 4);
    srv.give(NAME, "oak_boat", 1);
    c.hold(&mut srv, "oak_boat");

    // Look straight down at the block under the player's feet: the boat box
    // centred at the hit point overlaps the placing player's own box.
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.0, z: 0.5 });
    c.sync(&mut srv, 2);
    c.clear_journal();
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        !has_boat(&srv, LevelId::OVERWORLD),
        "placing a boat inside the player must fail"
    );
    assert_eq!(
        hand_count(&srv, NAME),
        1,
        "a failed boat placement must not consume the boat item"
    );
    assert_eq!(srv.player(NAME).vehicle, None, "the player is not seated or trapped");

    // Move away and aim at open ground: the boat places and consumes one item.
    srv.tp(NAME, 5.0, 201.0, 5.0);
    c.sync(&mut srv, 4);
    c.look_at(&mut srv, Vec3 { x: 6.5, y: 201.0, z: 5.5 });
    c.sync(&mut srv, 2);
    c.use_item(&mut srv, 0);
    c.sync(&mut srv, 2);
    assert!(
        has_boat(&srv, LevelId::OVERWORLD),
        "placing a boat in clear space must spawn it"
    );
    assert_eq!(
        hand_count(&srv, NAME),
        0,
        "a successful boat placement consumes one item"
    );
}

fn attack_sounds(c: &FakeClient) -> Vec<SoundEvent> {
    let known: Vec<SoundEvent> = ["knockback", "crit", "strong", "weak", "sweep", "nodamage"]
        .iter()
        .map(|n| SoundEvent::named(&format!("minecraft:entity.player.attack.{n}")))
        .collect();
    c.all::<wp::Sound>()
        .into_iter()
        .map(|s| s.sound)
        .filter(|s| known.contains(s))
        .collect()
}

#[test]
fn hitting_a_boat_plays_the_player_attack_sounds() {
    const NAME: &str = "BoatAtk1216";
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.cmd(&format!("gamemode survival {NAME}"));
    srv.tp(NAME, 0.5, 201.0, 2.5);
    c.sync(&mut srv, 6);
    let boat = srv.summon("minecraft:oak_boat", 0.5, 201.0, 0.5, "{}");
    c.sync(&mut srv, 2);
    c.look_at(&mut srv, Vec3 { x: 0.5, y: 201.3, z: 0.5 });
    c.sync(&mut srv, 15);

    // Full-charge hit: `attackVisualEffects` plays strong (a boat is never a crit).
    c.clear_journal();
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 3);
    let sounds = attack_sounds(&c);
    assert!(
        sounds.contains(&SoundEvent::named("minecraft:entity.player.attack.strong")),
        "a full-charge boat hit must play attack.strong: {sounds:?}"
    );
    assert!(
        !sounds.contains(&SoundEvent::named("minecraft:entity.player.attack.crit")),
        "a boat is not a LivingEntity and can never crit: {sounds:?}"
    );
    assert!(!srv.server.entity_of(boat).is_none_or(|e| e.removed), "the boat survives one bare-hand hit");

    // The hit reset the attack-strength ticker. Pin it at 0 before the next
    // swing because `FakeClient::attack`'s barrier advances two ticks, which
    // would otherwise reach full strength for the 4.0-speed bare hand.
    srv.player_mut(NAME).attack_strength_ticks = 0;
    c.clear_journal();
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 2);
    let sounds = attack_sounds(&c);
    assert!(
        sounds.contains(&SoundEvent::named("minecraft:entity.player.attack.weak")),
        "an early boat hit must play attack.weak: {sounds:?}"
    );

    // A sprinting full-strength hit plays the knockback cue before the hit and
    // strong after it, exactly like a living target. `Player.is_sprinting` is
    // the authoritative `SPRINTING` shared flag (`START_SPRINTING`), set here
    // directly as the other melee tests do.
    let eid = srv.eid(NAME);
    beichen_server::gameplay::health::set_sprinting(&mut srv.server, eid, true);
    c.sync(&mut srv, 15);
    c.clear_journal();
    c.attack(&mut srv, boat);
    c.sync(&mut srv, 2);
    assert_eq!(
        attack_sounds(&c),
        vec![
            SoundEvent::named("minecraft:entity.player.attack.knockback"),
            SoundEvent::named("minecraft:entity.player.attack.strong"),
        ],
        "a sprint full-strength boat hit must play knockback then strong"
    );
}

/// Load the ±2-chunk square around the far test Nether portal at `(125, 101, 124)`,
/// optionally leaving one chunk out. Returns every position of the 5x5 square.
fn load_nether_portal_square(srv: &mut TestServer, skip: Option<ChunkPos>) -> Vec<ChunkPos> {
    let centre = ChunkPos::new(125 >> 4, 124 >> 4);
    let square: Vec<ChunkPos> = (-2..=2)
        .flat_map(|dx| (-2..=2).map(move |dz| ChunkPos::new(centre.x + dx, centre.z + dz)))
        .collect();
    let requested: Vec<ChunkPos> = square.iter().copied().filter(|cp| Some(*cp) != skip).collect();
    {
        let world = &mut srv.server.level_mut(NETHER).world;
        world.set_spawn_hold(requested.iter().copied());
        for &cp in &requested {
            world.request_load(cp);
        }
    }
    let wait_for = requested.clone();
    srv.tick_until("nether portal square resident", IO_WAIT_TICKS, move |s| {
        let world = &s.level(NETHER).world;
        wait_for.iter().all(|cp| world.chunks.contains_key(cp))
    });
    // Post-processing can still have ring-support generation in flight after the square itself
    // lands. Let it settle before the test clears the hold or starts measuring loads.
    srv.tick_until("nether portal square io settled", IO_WAIT_TICKS, |s| {
        s.level(NETHER).world.loading.is_empty()
    });
    srv.server.level_mut(NETHER).world.clear_spawn_hold();
    square
}

/// Build the paired far test frames: overworld at `(1000,201,1000)` and Nether at
/// `(124,100,124)`, whose portal cell is inside the ±2-chunk square returned by
/// [`load_nether_portal_square`].
fn place_far_portal_pair(srv: &mut TestServer) {
    srv.ensure_chunks(BlockPos::new(1000, 200, 1000), 1);
    place_portal(srv, LevelId::OVERWORLD, BlockPos::new(1000, 201, 1000));
    place_portal(srv, NETHER, BlockPos::new(124, 100, 124));
    assert_eq!(
        srv.server
            .level(NETHER)
            .world
            .block_state(BlockPos::new(125, 101, 124))
            .block()
            .name(),
        "minecraft:nether_portal",
        "the stored-exit frame must keep its portal cells"
    );
}

/// While one chunk of the 5x5 exit-residency square is still in flight, every deferred pass
/// must refresh the unload grace of the chunks that already landed. The in-flight state here is
/// inserted directly, which is the deterministic equivalent of a slow generation worker.
#[test]
fn deferred_nether_exit_square_holds_loaded_chunks_until_the_last_one_lands() {
    const NAME: &str = "PortalHold1216";
    let mut srv = TestServer::with_profile("vanilla").expect("boot vanilla");
    srv.setup_platform();
    let centre = ChunkPos::new(125 >> 4, 124 >> 4);
    let missing = ChunkPos::new(centre.x + 2, centre.z + 2);
    let square = load_nether_portal_square(&mut srv, Some(missing));
    place_far_portal_pair(&mut srv);

    let mut c = FakeClient::connect(&mut srv, NAME);
    srv.cmd(&format!("gamemode survival {NAME}"));
    c.sync(&mut srv, 4);
    // Keep the corner load permanently in flight. `request_load` sees the `loading` entry and
    // therefore follows exactly the deferred-residency path a slow generation would take.
    assert!(srv.server.level_mut(NETHER).world.loading.insert(missing));

    srv.tp(NAME, 1001.5, 202.0, 1000.5);
    c.sync(&mut srv, 2);
    c.until_server(&mut srv, "portal reaches its first deferred destination pass", 140, |s| {
        player(s, NAME).portal_process.is_some_and(|p| p.time == 80)
    });
    assert!(
        srv.server.level(NETHER).world.loading.contains(&missing),
        "the simulated slow corner chunk is still in flight"
    );

    // Age every resident square chunk to the eviction threshold AFTER the first deferred pass.
    // The next pass must reset them before housekeeping; without the hold they become 201 and
    // enter the unviewed eviction sweep.
    let mut aged = Vec::new();
    {
        let world = &mut srv.server.level_mut(NETHER).world;
        for &cp in &square {
            if cp != missing
                && let Some(lc) = world.chunks.get_mut(&cp)
            {
                lc.unviewed_ticks = 200;
                aged.push(cp);
            }
        }
    }
    assert!(aged.len() >= 20, "most of the 5x5 square must be resident for this regression: {}", aged.len());

    srv.tick();

    let world = &srv.server.level(NETHER).world;
    let mut ages = Vec::new();
    for &cp in &aged {
        let Some(lc) = world.chunks.get(&cp) else {
            panic!("deferred pass let {cp:?} be evicted while {missing:?} was still loading");
        };
        ages.push((cp, lc.unviewed_ticks));
    }
    // `hold_unviewed` resets `unviewed_ticks` to 0 before the 20-tick
    // housekeeping sweep runs; if that tick lands on a sweep boundary,
    // `housekeeping_age_accum` (up to 20) is added to 0 (never 200 + 20).
    assert!(
        ages.iter().all(|(_, age)| *age <= 20),
        "each deferred pass must restart the unload grace: {ages:?}"
    );
    assert!(world.loading.contains(&missing), "the test's slow corner load remains in flight");
}
