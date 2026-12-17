//! Non-player entities travel through portals — the `Entity`-generic half of
//! `Entity.baseTick` → `handlePortal` (`Entity`):
//!
//! - `NetherPortalBlock.entityInside` / `EndPortalBlock
//!   .entityInside` / `EndGatewayBlock.entityInside`
//!   call `setAsInsidePortal` for ANY entity that `canUsePortal(false)`
//!   (`Entity`);
//! - `PortalProcessor.processPortalTeleportation` fires on the first inside
//!   tick because `getPortalTransitionTime` is 0 for a non-player
//!   (`NetherPortalBlock`, `Portal`);
//! - `Entity.teleport(TeleportTransition)` → `teleportCrossDimension`
//!   (`Entity`) carries `portalCooldown` + the portal process
//!   across (`restoreFrom`), re-creates the entity in the new
//!   level, re-seats its riders and fires `placePortalTicket`;
//! - the bosses opt out on the entity, not the block: `EnderDragon
//!   .canUsePortal` (`EnderDragon`) and `WitherBoss.canUsePortal`
//!   (`WitherBoss`) return false;
//! - `ServerLevel.isAllowedToEnterPortal` (`ServerLevel`) is
//!   the `allow_entering_nether_using_portals` gamerule
//!   (`GameRules`) for a nether destination.

use beichen_player::entity::store::EntData;
use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use mc_data::math::{BlockPos, ChunkPos, Vec3};

const NETHER: LevelId = LevelId(1);

/// A 4x5 lit frame at `(x, y, z)` in `level` (`base` = the bottom-left portal
/// cell; the frame is obsidian around a 2x3 opening whose bottom row is
/// `base` and `base.east()`). Writes the portal cells directly so the trip
/// does not depend on the fire → `updateShape` lighting path.
fn place_portal(srv: &mut TestServer, level: LevelId, base: BlockPos) {
    let obsidian = mc_data::block::Block::from_name("minecraft:obsidian")
        .expect("obsidian")
        .default_state();
    let portal = mc_data::block::Block::from_name("minecraft:nether_portal")
        .expect("nether_portal")
        .default_state();
    // Frame FIRST: `NetherPortalBlock.updateShape`
    // (`NetherPortalBlock`) turns a portal cell into air when
    // `PortalShape.findAnyShape` reports the frame incomplete, so writing the
    // interior before its obsidian ring deletes it on the spot.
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
    // The 2x3 interior is the minimum `PortalShape` accepts, so the cells
    // stay: assert it, so a fixture regression is not read as a code failure.
    assert_eq!(
        srv.server.level(level).world.block_state(BlockPos::new(base.x + 1, base.y + 1, base.z)).block().name(),
        "minecraft:nether_portal",
        "the frame must keep its portal cells"
    );
}

/// Floor + cleared pocket so a created portal (the fallback when the forcer
/// finds nothing) also has somewhere to land.
fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot vanilla");
    assert_eq!(srv.server.worlds.levels.len(), 3, "vanilla loads 3 dimensions");
    srv.setup_platform();
    // Buried stone around the platform so the forcer's rectangle scan and
    // `createPortal` both see solid ground (vanilla's forcer scans down).
    srv.cmd("fill -32 150 -32 32 198 32 minecraft:stone");
    srv.cmd("fill -32 201 -32 32 240 32 minecraft:air");
    srv
}

/// Load the nether pocket around `at` and give it a stone floor with a
/// cleared air pocket, so a destination portal can be found / built there.
/// Chunks are requested directly (the `/forceload` command does not reach a
/// level's residency set in this harness) and the fill stays inside them.
fn nether_pocket(srv: &mut TestServer, at: BlockPos, radius: i32) {
    let (c0, c1) = (at.x - radius >> 4, at.x + radius >> 4);
    let (d0, d1) = (at.z - radius >> 4, at.z + radius >> 4);
    for cx in c0..=c1 {
        for cz in d0..=d1 {
            srv.server
                .level_mut(NETHER)
                .world
                .request_load(ChunkPos::new(cx, cz));
        }
    }
    srv.tick_until("nether pocket chunks resident", beichen_testkit::IO_WAIT_TICKS, move |s| {
        let w = &s.level(NETHER).world;
        (c0..=c1)
            .all(|cx| (d0..=d1).all(|cz| w.chunks.contains_key(&ChunkPos::new(cx, cz))))
    });
    // The fill rectangle is the chunk-aligned square, inset by one so the
    // `/fill` cap (32768) holds per slab.
    let (x0, z0) = (c0 * 16, d0 * 16);
    let (x1, z1) = (c1 * 16 + 15, d1 * 16 + 15);
    for cmd in [
        format!(
            "execute in minecraft:the_nether run fill {x0} 100 {z0} {x1} 100 {z1} minecraft:stone"
        ),
        format!(
            "execute in minecraft:the_nether run fill {x0} 101 {z0} {x1} 108 {z1} minecraft:air"
        ),
        format!(
            "execute in minecraft:the_nether run fill {x0} 109 {z0} {x1} 116 {z1} minecraft:air"
        ),
        format!(
            "execute in minecraft:the_nether run fill {x0} 117 {z0} {x1} 124 {z1} minecraft:air"
        ),
    ] {
        let out = srv.cmd(&cmd);
        assert!(out.contains("filled"), "nether terrain fill must land: {cmd} -> {out}");
    }
}

/// Tick until the entity whose UUID is `uuid` appears in `to`; returns its
/// new eid there (the cross-dimension arm re-creates the entity under a fresh
/// eid, `Entity.teleportCrossDimension` `Entity`).
fn tick_until_level(srv: &mut TestServer, uuid: uuid::Uuid, to: LevelId, label: &str) -> i32 {
    srv.tick_until(label, 400, |s| find_by_uuid_server(s, to, uuid).is_some());
    find_by_uuid(srv, to, uuid).unwrap_or_else(|| panic!("{label}: entity never reached {to:?}"))
}

/// The entity's UUID while it is still in the store it was summoned into.
fn uuid_of(s: &beichen_server::Server, eid: i32) -> uuid::Uuid {
    for i in 0..s.worlds.levels.len() {
        if let Some(e) = s.worlds.levels[i].entities.iter().find(|e| e.eid == eid) {
            return e.uuid;
        }
    }
    panic!("no entity {eid}")
}

fn find_by_uuid(srv: &TestServer, level: LevelId, uuid: uuid::Uuid) -> Option<i32> {
    find_by_uuid_server(&srv.server, level, uuid)
}

fn find_by_uuid_server(s: &beichen_server::Server, level: LevelId, uuid: uuid::Uuid) -> Option<i32> {
    s.level(level)
        .entities
        .iter()
        .find(|e| !e.removed && e.uuid == uuid)
        .map(|e| e.eid)
}

/// Summon an item at the portal cell; it must travel to the nether, land on
/// vanilla's transformed position, place a PORTAL ticket and carry the
/// 300-tick `getDimensionChangingDelay` (`Entity`).
#[test]
fn a_dropped_item_crosses_a_nether_portal() {
    dropped_item_trip(5.5);
    dropped_item_trip(6.0); // Seam between the two cells of the X-axis frame.
}

fn dropped_item_trip(x: f64) {
    let mut srv = boot();
    // Overworld frame at (4, 201, 0): cells (5, 202..204, 0).
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    // Nether frame at the scaled position (4/8 → 0, so the forcer's POI scan
    // at x≈0.5 finds it).
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let eid = srv.summon("minecraft:item", x, 202.0, 0.5, "{Item:{id:\"minecraft:stone\",count:1}}");
    srv.tick_n(1);
    let uuid = uuid_of(&srv.server, eid);
    srv.tick_until("the item arms its portal process", 40, |s| {
        s.entity_of(eid).map(|e| e.portal_process.is_some()).unwrap_or(false)
    });
    assert_eq!(
        srv.server.entity_of(eid).and_then(|e| e.portal_process).map(|p| p.kind),
        Some(beichen_player::PortalKind::Nether),
        "NetherPortalBlock.entityInside armed a Nether process"
    );
    // `getPortalTransitionTime` is 0 for a non-player
    // (`NetherPortalBlock`), so the FIRST inside tick fires.
    let new_eid = tick_until_level(&mut srv, uuid, NETHER, "item arrives in the nether");
    let e = srv.server.level(NETHER).entities.get(new_eid).expect("item in the nether");
    let feet = e.feet_pos();
    assert!(
        (feet.x - 1.5).abs() <= 1.5 && (feet.z - 0.5).abs() <= 1.5,
        "arrival in the dest portal's cell range, got {feet:?}"
    );
    assert!(
        (feet.y - 102.0).abs() <= 3.0,
        "arrival near the destination portal's bottom (101), got {feet:?}"
    );
    // `Entity.restoreFrom` (`Entity`) carries the cooldown.
    assert_eq!(
        e.portal_cooldown, 300,
        "getDimensionChangingDelay for a non-player is 300 (Entity)"
    );
    // `placePortalTicket` ran on the NEW entity
    // (`TeleportTransition` via `Entity`): a live PORTAL
    // ticket covers the arrival chunk (level 30, radius 3).
    let arrival_cp = ChunkPos::new(feet.x.floor() as i32 >> 4, feet.z.floor() as i32 >> 4);
    let tickets = srv.server.level(NETHER).world.portal_tickets();
    assert!(
        tickets.covers(arrival_cp),
        "a PORTAL ticket covers the arrival {arrival_cp:?} (chunks: {:?})",
        tickets.chunks().collect::<Vec<_>>()
    );
    assert_eq!(
        uuid_of(&srv.server, new_eid),
        uuid,
        "restoreFrom keeps the entity's UUID across the change"
    );
}

#[test]
fn a_portal_veto_consumes_the_inside_tick_for_players_and_entities() {
    use beichen_player::{PortalKind, PortalProcess};
    use beichen_server::{Server, gameplay::{EventKind, EventMask, GameMode}};
    use beichen_testkit::FakeClient;

    struct VetoPortals;
    impl GameMode for VetoPortals {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::Portal).with(EventKind::EntityPortal)
        }

        fn on_portal(&mut self, _: &mut Server, _: i32, _: PortalKind) -> bool {
            false
        }

        fn on_entity_portal(&mut self, _: &mut Server, _: i32, _: PortalKind) -> bool {
            false
        }
    }

    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let mut client = FakeClient::connect(&mut srv, "VetoTraveller");
    srv.tp("VetoTraveller", 0.5, 201.0, 0.5);
    client.sync_settled(&mut srv, 2);
    srv.server.set_game(Box::new(VetoPortals));
    let item = srv.summon(
        "minecraft:item", 4.5, 201.0, 0.5,
        "{NoGravity:1b,PickupDelay:32767s,Item:{id:\"minecraft:stone\",count:1}}",
    );
    // Arm a process as `entityInside` does; there is no new overlap to re-arm
    // either traveller after the attempted trip.
    let armed = PortalProcess::new(PortalKind::End, BlockPos::new(8, 201, 0));
    srv.player_mut("VetoTraveller").portal_process = Some(armed);
    srv.server.entity_of_mut(item).expect("item present").portal_process = Some(armed);
    srv.tick();

    assert_eq!(srv.player("VetoTraveller").level, LevelId::OVERWORLD);
    assert_eq!(srv.server.entity_level(item), LevelId::OVERWORLD);
    let state = |p: Option<PortalProcess>| p.map(|p| (p.time, p.inside_this_tick));
    assert_eq!(
        [
            state(srv.player("VetoTraveller").portal_process),
            state(srv.server.entity_of(item).expect("item present").portal_process),
        ],
        [Some((1, false)); 2],
        "the denied trips must still advance and consume portal progress",
    );
    srv.tick();
    assert!(srv.player("VetoTraveller").portal_process.is_none());
    assert!(srv.server.entity_of(item).expect("item stayed").portal_process.is_none());
}

/// A zombie takes the same path (`Entity.baseTick` → `handlePortal` is
/// entity-generic; the only difference is `getPortalTransitionTime`).
#[test]
fn a_zombie_crosses_a_nether_portal() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let eid = srv.summon("minecraft:zombie", 5.5, 202.0, 0.5, "{NoAI:1b}");
    srv.tick_n(1);
    let uuid = uuid_of(&srv.server, eid);
    let new_eid = tick_until_level(&mut srv, uuid, NETHER, "zombie arrives in the nether");
    let e = srv.server.level(NETHER).entities.get(new_eid).expect("zombie in the nether");
    assert_eq!(e.kind.type_name(), "minecraft:zombie");
    assert_eq!(e.portal_cooldown, 300, "non-player dimension-changing delay");
    assert_eq!(uuid_of(&srv.server, new_eid), uuid);
}

/// An arrow (`Projectile`) travels too — nothing in the path is LivingEntity
/// specific.
#[test]
fn an_arrow_crosses_a_nether_portal() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let eid = srv.summon("minecraft:arrow", 5.5, 202.0, 0.5, "{Motion:[0.0,0.0,0.0]}");
    srv.tick_n(1);
    let uuid = uuid_of(&srv.server, eid);
    let new_eid = tick_until_level(&mut srv, uuid, NETHER, "arrow arrives in the nether");
    let e = srv.server.level(NETHER).entities.get(new_eid).expect("arrow in the nether");
    assert_eq!(e.kind.type_name(), "minecraft:arrow");
    assert_eq!(e.portal_cooldown, 300);
}

/// A minecart with a rider goes through together: `teleportCrossDimension`
/// ejects the passenger, sends it through its own transition, re-creates the
/// cart and re-seats the rider on the NEW entity
/// (`Entity`).
#[test]
fn a_minecart_carries_its_passenger_through() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    // `NoGravityb` keeps the cart parked in the portal cell: a cart under
    // gravity falls out of the frame in the first tick and its process
    // expires (`PortalProcessor.decayTick`, `PortalProcessor`)
    // before the transition time — a fixture effect, not a portal rule.
    // The reply is vanilla's `commands.summon.success` ("Summoned new
    // Minecart", `SummonCommand`): no id, so it comes from the store.
    let cart = srv.summon_eid("minecraft:minecart", 5.5, 202.0, 0.5, "{NoGravity:1b}");
    let rider = srv.summon("minecraft:pig", 5.5, 202.0, 0.5, "{NoAI:1b,Saddle:1b,Silent:1b}");
    srv.tick_n(1);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, rider, cart),
        "the pig mounted the cart"
    );
    let cart_uuid = uuid_of(&srv.server, cart);
    let rider_uuid = uuid_of(&srv.server, rider);
    // `Entity.canUsePortal(false)` = `(!isPassenger() || ignorePassenger) &&
    // isAlive()` (`Entity`): once mounted, the rider is a
    // passenger, so its own portal tick refuses and only the cart travels
    // (which then re-seats it).
    assert!(
        !srv.server.can_use_portal(rider),
        "a mounted rider cannot use a portal on its own (Entity)"
    );

    let new_cart = tick_until_level(&mut srv, cart_uuid, NETHER, "cart arrives in the nether");
    // The rider is re-seated on the new cart, so it must be in the nether and
    // riding it.
    let new_rider = find_by_uuid(&srv, NETHER, rider_uuid)
        .unwrap_or_else(|| panic!("the rider crossed with the cart"));
    let e = srv.server.level(NETHER).entities.get(new_cart).expect("cart");
    assert!(
        e.passengers.contains(&new_rider),
        "the cart's passenger list carries the re-seated rider, got {:?}",
        e.passengers
    );
    let r = srv.server.level(NETHER).entities.get(new_rider).expect("rider");
    assert_eq!(r.vehicle, Some(new_cart), "and the rider points back at the new cart");
    // `VehicleEntity.getDimensionChangingDelay` (`VehicleEntity`): a
    // flat 10 for a cart, whatever its riders.
    assert_eq!(srv.server.level(NETHER).entities.get(new_cart).unwrap().portal_cooldown, 10);
    assert!(
        find_by_uuid(&srv, LevelId::OVERWORLD, cart_uuid).is_none(),
        "the old cart left the overworld"
    );
}

/// The eid of the connected player `name`.
fn player_eid(s: &beichen_server::Server, name: &str) -> i32 {
    *s.players.players
        .iter()
        .find(|(_, p)| p.identity.name == name)
        .map(|(eid, _)| eid)
        .expect("the player is connected")
}

/// A player who rides a vehicle never starts a portal process of its own:
/// `Entity.canUsePortal(false)` = `(!isPassenger() || ignorePassenger) && isAlive()`
/// (`Entity`) gates `NetherPortalBlock.entityInside`
/// (`NetherPortalBlock`), and a player is a passenger while it
/// sits in a boat or minecart. The root vehicle owns the process
/// (`Entity.handlePortal`, `Entity`), carries its riders through
/// `teleportCrossDimension` (`Entity`) and re-seats them on the
/// new vehicle (`Entity`). The vehicle keeps the flat
/// `VehicleEntity` delay of 10 (`VehicleEntity`).
fn a_rider_travels_with_its_vehicle(kind: &str, name: &str) {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, name);
    // Creative with a zero transition delay: a player that armed its own
    // process would leave on the first inside tick, so a fault shows at once.
    srv.cmd(&format!("gamemode creative {name}"));
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);
    let pid = player_eid(&srv.server, name);
    assert!(
        srv.server.can_use_portal(pid),
        "a player on its own (not a passenger, alive) can use a portal (Entity)"
    );

    // `NoGravityb` keeps the vehicle parked in the portal cell (see
    // `a_minecart_carries_its_passenger_through`).
    let vehicle = srv.summon(kind, 5.5, 202.0, 0.5, "{NoGravity:1b}");
    srv.tick_n(1);
    assert!(
        beichen_server::gameplay::passengers::mount(&mut srv.server, pid, vehicle),
        "the player mounted the {kind}"
    );
    let vehicle_uuid = uuid_of(&srv.server, vehicle);
    srv.tick_n(1);
    assert!(!srv.server.can_use_portal(pid), "a mounted player is a passenger and cannot use a portal");
    let p = srv.server.players.players.get(&pid).expect("player");
    assert!(
        p.portal_process.is_none(),
        "a rider inside the portal starts no portal process of its own (NetherPortalBlock)"
    );

    // The vehicle, not the rider, carries both through.
    let new_vehicle = tick_until_level(&mut srv, vehicle_uuid, NETHER, "vehicle arrives in the nether");
    assert_eq!(
        srv.server.level(NETHER).entities.get(new_vehicle).unwrap().portal_cooldown,
        10,
        "a vehicle with a player rider takes the flat VehicleEntity delay (VehicleEntity)"
    );
    // The rider is re-seated on the new vehicle in the nether.
    srv.tick_n(200);
    let p = srv.server.players.players.get(&pid).expect("the rider stays connected");
    assert_eq!(p.level, NETHER, "the rider arrives in the nether with the vehicle");
    assert_eq!(p.vehicle, Some(new_vehicle), "the rider still rides the vehicle");
    assert!(
        srv.server.level(NETHER).entities.get(new_vehicle).unwrap().passengers.contains(&pid),
        "the vehicle's passenger list carries the rider"
    );
    assert!(
        p.portal_process.is_none() && p.portal_cooldown == 0,
        "the rider never armed a portal of its own (process {:?}, cooldown {})",
        p.portal_process,
        p.portal_cooldown
    );
    assert!(
        find_by_uuid(&srv, LevelId::OVERWORLD, vehicle_uuid).is_none(),
        "the old vehicle left the overworld"
    );
}

/// A player in a boat crosses a lit nether portal with the boat.
#[test]
fn a_player_in_a_boat_crosses_with_the_boat() {
    a_rider_travels_with_its_vehicle("minecraft:oak_boat", "RiderBoat");
}

/// A player on a minecart crosses a lit nether portal with the cart.
#[test]
fn a_player_on_a_minecart_crosses_with_the_cart() {
    a_rider_travels_with_its_vehicle("minecraft:minecart", "RiderCart");
}

/// `Entity.placePortalTicket` at an end-portal arrival: an item through an
/// end portal lands on the End spawn platform
/// (`EndPlatformFeature.createEndPlatform` at `ServerLevel.END_SPAWN_POINT`,
/// `EndPortalBlock`).
#[test]
fn an_item_through_an_end_portal_lands_on_the_platform() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 0 minecraft:end_portal");
    assert_eq!(srv.block_name(BlockPos::new(4, 201, 0)), "minecraft:end_portal");
    // The platform write spans x 98..102 / z -2..2
    // (`createEndPlatform(…, END_SPAWN_POINT.below())` ±2), i.e. chunks
    // (6, -1) and (6, 0) — both must be resident or the destination defers
    // forever.
    srv.cmd("execute in minecraft:the_end run forceload add 96 -16 112 16");
    srv.tick_until("the end spawn chunks are resident", beichen_testkit::IO_WAIT_TICKS, |s| {
        let w = &s.level(LevelId(2)).world;
        w.chunks.contains_key(&ChunkPos::new(6, -1)) && w.chunks.contains_key(&ChunkPos::new(6, 0))
    });
    // Feet at 201.5 — dead centre of the portal slab (y 201 + 6/16 ..
    // 201 + 12/16, `EndPortalBlock.SHAPE`), so the item's 0.25 box is inside
    // it on the summon tick.
    let eid = srv.summon("minecraft:item", 4.5, 201.5, 0.5, "{Item:{id:\"minecraft:stone\",count:1}}");
    // The summon reply carries the eid and the store entry exists right
    // away, so the UUID is read BEFORE the first tick can consume the trip.
    let uuid = uuid_of(&srv.server, eid);
    srv.tick_n(1);
    let new_eid = tick_until_level(&mut srv, uuid, LevelId(2), "item arrives in the end");
    let e = srv.server.level(LevelId(2)).entities.get(new_eid).expect("item in the end");
    let feet = e.feet_pos();
    // `EndPortalBlock.getPortalDestination`:
    // `Vec3.atBottomCenterOf(END_SPAWN_POINT)` = (100.5, 50, 0.5), and the
    // one-block drop is Player-only.
    assert!(
        (feet.x - 100.5).abs() < 0.01 && (feet.z - 0.5).abs() < 0.01,
        "atBottomCenterOf(END_SPAWN_POINT), got {feet:?}"
    );
    assert!(
        (feet.y - 50.0).abs() < 0.01,
        "a non-player arrives at y 50 (the player's -1 is `instanceof ServerPlayer`), got {feet:?}"
    );
    // `EndPlatformFeature.createEndPlatform(newLevel, origin.below(), true)`
    // (`EndPortalBlock`): the origin is (100, 49, 0), and within
    // `createEndPlatform` the `dy == -1` layer is obsidian
    // (`EndPlatformFeature`) — so the floor is y 48 and y 49..51
    // are cleared to air.
    for (y, want) in [(48, "minecraft:obsidian"), (49, "minecraft:air")] {
        assert_eq!(
            srv.server
                .level(LevelId(2))
                .world
                .block_state(BlockPos::new(100, y, 0))
                .block()
                .name(),
            want,
            "createEndPlatform's dy layer at y {y}"
        );
    }
}

/// `Entity.setAsInsidePortal` on a positive cooldown refreshes it instead of
/// arming: a traveller that lands inside the destination portal must not
/// bounce straight back (`Entity`).
#[test]
fn the_cooldown_prevents_bouncing_straight_back() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let _ = srv.summon("minecraft:item", 5.5, 202.5, 0.5, "{Item:{id:\"minecraft:stone\",count:1}}");
    // `/summon` queues the spawn, the SPAWN_DRAIN at the top of the next tick
    // inserts it, and the same tick's `handlePortal` fires (transition time 0
    // for a non-player), so the item is in the nether within a tick or two.
    srv.tick_until("an item arrives in the nether", 60, |s| {
        s.level(NETHER).entities.iter().any(|e| matches!(e.data, EntData::Item { .. }))
    });
    let new_eid = srv
        .server
        .level(NETHER)
        .entities
        .iter()
        .find(|e| matches!(e.data, EntData::Item { .. }))
        .map(|e| e.eid)
        .expect("item in the nether");
    // It lands on the arrival side of a lit destination portal, so the next
    // tick is INSIDE a nether portal again. The 300-tick cooldown must
    // refresh, not arm a new process.
    // The process the item carried over (`restoreFrom`, `Entity`)
    // holds one transport's worth of portal time. Vanilla's destination lookup is
    // synchronous, so the trip fires once and `portalTime` is 1. Our destination
    // chunks may be loading, and each deferred retry must not add to that count,
    // or the process would survive into the window below.
    let carried = srv.server.level(NETHER).entities.get(new_eid).and_then(|e| e.portal_process);
    assert!(
        carried.is_none_or(|p| p.time <= 1),
        "the trip carries portalTime 1 whatever the destination's load latency, got {carried:?}"
    );
    srv.tick_n(3);
    let e = srv.server.level(NETHER).entities.get(new_eid).expect("still in the nether");
    assert!(
        e.portal_cooldown > 250,
        "the inside-portal refresh kept the cooldown high, got {}",
        e.portal_cooldown
    );
    assert!(
        e.portal_process.is_none() || e.portal_process.map(|p| p.kind) != Some(beichen_player::PortalKind::Nether),
        "a cooldown must not arm a process (Entity)"
    );
    // The cooldown window itself is bounce-free: with ~300 ticks left the
    // item cannot be transported again. Measure the whole window while the
    // item is inside the frame, where `setAsInsidePortal`'s cooldown-refresh
    // arm (`Entity`) keeps re-arming the full 300 without ever
    // arming a process.
    for tick in 0..150 {
        let e = srv
            .server
            .level(NETHER)
            .entities
            .get(new_eid)
            .unwrap_or_else(|| panic!("the item left the nether at tick {tick}"));
        assert!(
            e.portal_cooldown > 0,
            "the cooldown never reaches 0 inside the frame (tick {tick})"
        );
        assert!(
            e.portal_process.is_none(),
            "no process is armed while the cooldown holds (tick {tick})"
        );
        assert!(
            !srv.server.overworld().entities.iter().any(|x| matches!(x.data, EntData::Item { .. })),
            "nothing came back to the overworld (tick {tick})"
        );
        srv.tick_n(1);
    }
}

/// `EnderDragon.canUsePortal` returns false (`EnderDragon`): the
/// block's `entityInside` never arms a process.
#[test]
fn an_ender_dragon_never_transports() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    srv.tick_n(2);
    // `/summon` has no `ender_dragon` (the fight owns the only one), so the
    // dragon is spawned through the same helper `EnderDragonFight` uses and
    // parked in the portal cell.
    let eid = beichen_server::gameplay::mobs::dragon::spawn_dragon(
        &mut srv.server,
        LevelId::OVERWORLD,
        false,
        0.0,
    )
    .expect("dragon spawned");
    if let Some(e) = srv.server.entity_of_mut(eid) {
        e.pos = Vec3::new(5.5, 202.0, 0.5);
    }
    srv.tick_n(1);
    assert!(
        !srv.server.can_use_portal(eid),
        "EnderDragon.canUsePortal returns false (EnderDragon)"
    );
    srv.tick_n(60);
    let e = srv.server.entity_of(eid).expect("dragon still in the overworld");
    assert!(
        e.portal_process.is_none(),
        "no portal process was armed for a dragon, got {:?}",
        e.portal_process
    );
    assert_eq!(srv.server.entity_level(eid), LevelId::OVERWORLD);
}

/// `WitherBoss.canUsePortal` returns false (`WitherBoss`).
#[test]
fn a_wither_never_transports() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    srv.tick_n(2);
    let eid = srv.summon("minecraft:wither", 5.5, 202.0, 0.5, "{NoAI:1b}");
    srv.tick_n(1);
    assert!(
        !srv.server.can_use_portal(eid),
        "WitherBoss.canUsePortal returns false (WitherBoss)"
    );
    srv.tick_n(60);
    let e = srv.server.entity_of(eid).expect("wither still in the overworld");
    assert!(e.portal_process.is_none(), "no process armed, got {:?}", e.portal_process);
    assert_eq!(srv.server.entity_level(eid), LevelId::OVERWORLD);
}

/// `ServerLevel.isAllowedToEnterPortal` (`ServerLevel`): with
/// `allow_entering_nether_using_portals` false
/// (`GameRules`) the nether trip is cancelled — the process is
/// spent, the entity stays put.
#[test]
fn the_gamerule_disables_nether_entry() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);
    let out = srv.cmd("gamerule allow_entering_nether_using_portals false");
    assert!(
        out.contains("allow_entering_nether_using_portals"),
        "the gamerule exists and reports its new value: {out}"
    );

    let eid = srv.summon("minecraft:item", 5.5, 202.0, 0.5, "{Item:{id:\"minecraft:stone\",count:1}}");
    srv.tick_n(1);
    let uuid = uuid_of(&srv.server, eid);
    srv.tick_n(80);
    assert!(
        find_by_uuid(&srv, NETHER, uuid).is_none(),
        "the item must not enter the nether while the gamerule is false"
    );
    assert!(
        find_by_uuid(&srv, LevelId::OVERWORLD, uuid).is_some(),
        "it stays in the overworld"
    );

    // Turning the rule back on restores the trip. A fresh item is used
    // because the first one is STILL standing in the source portal: a positive
    // cooldown is refreshed, never armed (`Entity.setAsInsidePortal`,
    // `Entity`), so it cannot retry without leaving the frame.
    srv.cmd("gamerule allow_entering_nether_using_portals true");
    assert!(
        srv.server.is_allowed_to_enter_portal(NETHER),
        "isAllowedToEnterPortal is true again (ServerLevel)"
    );
    let second = srv.summon("minecraft:item", 5.5, 202.0, 0.5, "{Item:{id:\"minecraft:dirt\",count:1}}");
    let second_uuid = uuid_of(&srv.server, second);
    let new_eid = tick_until_level(&mut srv, second_uuid, NETHER, "item arrives once the rule is back on");
    assert_eq!(
        srv.server.level(NETHER).entities.get(new_eid).map(|e| e.kind.type_name()),
        Some("minecraft:item")
    );
}

/// An ender pearl crossing a portal with a non-player owner drags the owner
/// along: `ThrownEnderpearl.onHit`'s `else` arm
/// (`ThrownEnderpearl`) teleports the owner into the pearl's
/// level with its own look, at rest (`Vec3.ZERO` motion).
#[test]
fn a_pearl_drags_its_non_player_owner_through() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);

    let owner = srv.summon("minecraft:zombie", 20.5, 202.0, 0.5, "{NoAI:1b}");
    srv.tick_n(1);
    let owner_uuid = uuid_of(&srv.server, owner);
    // A pearl owned by the zombie, thrown into the portal cell so the
    // portal trip moves the pearl to the nether.
    let stack = mc_protocol::item::ItemStack {
        item: mc_data::item::Item::from_name("minecraft:ender_pearl").expect("pearl"),
        count: 1,
        patch: Default::default(),
    };
    beichen_server::gameplay::entities::spawn_entity(
        &mut srv.server,
        LevelId::OVERWORLD,
        EntData::Throwable {
            kind: beichen_player::entity::store::ThrowableKind::EnderPearl,
            owner: Some(owner),
            life: 0,
            stack,
            accel: 0.0,
        },
        Vec3::new(5.5, 202.0, 0.5),
        Vec3::new(0.0, -0.1, 0.0),
        0.0,
        0.0,
        Some(owner),
    );
    let owner_nether = tick_until_level(&mut srv, owner_uuid, NETHER, "the pearl drags its owner");
    let e = srv.server.level(NETHER).entities.get(owner_nether).expect("owner");
    assert_eq!(e.kind.type_name(), "minecraft:zombie");
    assert!(
        find_by_uuid(&srv, LevelId::OVERWORLD, owner_uuid).is_none(),
        "the owner left the overworld"
    );
}

/// Cross the seam of an X frame, then return through a Z frame without
/// changing mode. A full-block contact box would also trigger at the edges.
#[test]
fn survival_crosses_both_frame_seams_but_not_the_outer_margins() {
    use beichen_world::portal::shape::{Axis, portal_state};

    const NAME: &str = "Seam";
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(-3, 45, 0), 20);
    for cmd in [
        "fill -5 43 -2 -1 49 3 minecraft:stone",
        "fill -4 45 -1 -2 48 2 minecraft:air",
        "fill -3 44 -1 -3 48 2 minecraft:obsidian",
        "fill -3 45 0 -3 47 1 minecraft:air",
        "setblock -3 45 0 minecraft:fire",
    ] {
        srv.cmd(&format!("execute in minecraft:the_nether run {cmd}"));
    }
    srv.tick_n(4);
    for z in 0..=1 {
        assert_eq!(srv.server.level(NETHER).world.block_state(BlockPos::new(-3, 45, z)), portal_state(Axis::Z));
    }

    let mut c = beichen_testkit::FakeClient::connect(&mut srv, NAME);
    srv.cmd("gamemode survival Seam");
    c.sync(&mut srv, 4);
    let id = player_eid(&srv.server, NAME);
    // Outside the full 1x1x1 portal block cell (z in [0, 1], player half-width 0.3).
    srv.tp(NAME, 6.0, 202.0, -0.35);
    c.sync(&mut srv, 4);
    assert!(srv.player(NAME).portal_process.is_none(), "outside the X portal cell");
    // Touching the portal block cell near its outer edge (z=0.03) arms travel.
    srv.tp(NAME, 6.0, 202.0, 0.03);
    c.sync(&mut srv, 4);
    assert!(srv.player(NAME).portal_process.is_some(), "edge of the X portal cell arms");
    srv.tp(NAME, 6.0, 202.0, 0.5);
    c.until_server(&mut srv, "cross the X seam", 400, |s| s.players.players[&id].level == NETHER);
    assert_eq!(srv.player(NAME).level, NETHER);
    assert!((srv.player(NAME).pos.y - 45.0).abs() < 2.0, "linked to the Z frame");

    // Leave the arrival block cell (x in [-3, -2], player half-width 0.3) long enough for cooldown to expire.
    srv.cmd("execute in minecraft:the_nether run tp Seam -1.6 45.0 1.0");
    c.sync(&mut srv, 32);
    assert_eq!(srv.player(NAME).portal_cooldown, 0, "outside the Z portal cell");
    assert!(srv.player(NAME).portal_process.is_none());
    // The return leg's POI gate covers the 128-block square around the scaled exit (~289 chunks;
    // ~227 need a stored-chunk probe whose completion is wall-clock IO, draining only a few chunks
    // per game tick under load). Settle that square deterministically here — the established
    // tick+sleep IO wait used by the portal-forcer gate tests — so the timed legs below measure the
    // seam and the strict 80-tick Survival delay, not probe throughput. The ring residency the
    // fired trip needs is made explicit the same way `nether_pocket` makes the outbound side.
    srv.ensure_chunks(BlockPos::new(5, 202, 0), 2);
    let approx = beichen_world::portal::exit::approximate_exit(
        &srv.server.overworld().border,
        srv.server.level(NETHER).spec,
        srv.server.overworld().spec,
        Vec3::new(-2.28125, 45.0, 1.03125),
    );
    let mut poi_ready = false;
    for _ in 0..beichen_testkit::IO_WAIT_TICKS {
        srv.tick();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let l = srv.server.overworld_mut();
        if l.poi.ensure_loaded_and_valid(&mut l.world, approx, 128) {
            poi_ready = true;
            break;
        }
    }
    assert!(poi_ready, "return-leg overworld POI square settles before the timed crossing");
    srv.cmd("execute in minecraft:the_nether run tp Seam -2.28125 45.0 1.03125");
    c.sync(&mut srv, 80);
    assert_eq!(srv.player(NAME).level, NETHER, "must not bypass the Survival delay");
    assert_eq!(srv.player(NAME).portal_process.map(|p| p.time), Some(80));
    c.until_server_diag(
        &mut srv,
        "return through the Z seam",
        150,
        |s| s.players.players[&id].level == LevelId::OVERWORLD,
        |s| {
            let p = s.player(NAME);
            let overworld = s.server.level(LevelId::OVERWORLD);
            let (mut resident, mut loading) = (0, 0);
            for dx in -2..=2 {
                for dz in -2..=2 {
                    let cp = ChunkPos::new(dx, dz);
                    if overworld.world.chunks.contains_key(&cp) {
                        resident += 1;
                    }
                    if overworld.world.is_loading(cp) {
                        loading += 1;
                    }
                }
            }
            let portal_records = overworld
                .poi
                .dump()
                .iter()
                .filter(|(_, ty, _)| *ty == "minecraft:nether_portal")
                .count();
            format!(
                "level={:?} pos={:?} portal_cooldown={} portal_process={:?} \
                 exit ring resident={resident}/25 loading={loading} \
                 portal chunk poi_resident={} overworld portal poi records={portal_records}",
                p.level,
                p.pos,
                p.portal_cooldown,
                p.portal_process,
                overworld.poi.is_resident(ChunkPos::new(0, 0)),
            )
        },
    );
    let p = srv.player(NAME);
    assert_eq!(p.level, LevelId::OVERWORLD);
    assert!((p.pos.x - 6.0).abs() < 2.0 && (p.pos.y - 202.0).abs() < 2.0, "linked back to the X frame");
}

/// The player path is unchanged: a creative player still crosses on the
/// gamerule's 0-tick creative delay and lands at the linked exit portal.
#[test]
fn the_player_path_still_works() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, "PortalP");
    srv.cmd("gamemode creative PortalP");
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);
    srv.tp("PortalP", 5.5, 202.0, 0.5);
    c.until_server(&mut srv, "the player arrives in the nether", 400, |s| {
        s.players.players
            .values()
            .find(|p| p.identity.name == "PortalP")
            .map(|p| p.level == NETHER)
            .unwrap_or(false)
    });
}

/// The overworld-to-nether transition is `Relative.DELTA|ROTATION` with yRot `outputRotation` (0, or 90 when the
/// portal axis differs from the entity's) and xRot 0 (`NetherPortalBlock`). The rotation is a delta
/// on the traveller's current look, so the look turns by 0 or 90 degrees; it is not set to 0 or 90 (a 37 degree
/// look arrives at 37 or 127).
#[test]
fn the_nether_arrival_turns_the_look_by_a_delta() {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);
    let mut c = beichen_testkit::FakeClient::connect(&mut srv, "PortalL");
    srv.cmd("gamemode creative PortalL");
    srv.cmd("gamerule players_nether_portal_creative_delay 0");
    c.sync(&mut srv, 4);
    srv.player_mut("PortalL").y_rot = 37.0;
    srv.tp("PortalL", 5.5, 202.0, 0.5);
    c.until_server(&mut srv, "the player arrives in the nether", 400, |s| {
        s.players.players
            .values()
            .find(|p| p.identity.name == "PortalL")
            .map(|p| p.level == NETHER)
            .unwrap_or(false)
    });
    let turned = (srv.player("PortalL").y_rot - 37.0).rem_euclid(360.0);
    assert!(
        turned == 0.0 || turned == 90.0,
        "the nether arrival turns the look by outputRotation (0 or 90): turned {turned}",
    );
}

/// One inside-portal tick with a non-player already on cooldown. `kind` is
/// summoned in the overworld portal; a pig mounts it first when `rider`.
/// Returns the cooldown after that single tick.
fn cooldown_after_one_inside_tick(kind: &str, rider: bool) -> i32 {
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    let vehicle = srv.summon(kind, 5.5, 202.0, 0.5, "{NoGravity:1b}");
    srv.tick_n(1);
    if rider {
        // Mount in the summon's tick: a free pig standing in the portal can be carried off before a later mount.
        let pig = srv.summon("minecraft:pig", 5.5, 202.0, 0.5, "{NoAI:1b,Saddle:1b,Silent:1b}");
        assert!(beichen_server::gameplay::passengers::mount(&mut srv.server, pig, vehicle), "the pig mounted the {kind}");
    }
    srv.server
        .level_mut(LevelId::OVERWORLD)
        .entities
        .get_mut(vehicle)
        .expect("vehicle")
        .portal_cooldown = 300;
    srv.tick_n(1);
    srv.server.level(LevelId::OVERWORLD).entities.get(vehicle).expect("vehicle").portal_cooldown
}

/// `Entity.setAsInsidePortal` on cooldown calls `setPortalCooldown()`
/// (`Entity`), which takes `getDimensionChangingDelay()`: a
/// `VehicleEntity` answers a flat 10 (`VehicleEntity`). The refresh
/// then decays one tick in `handlePortal`, so 10 becomes 9. Before the fix the
/// cart got the non-player 300 (→ 299).
#[test]
fn an_empty_minecart_refreshes_to_the_vehicle_delay() {
    assert_eq!(cooldown_after_one_inside_tick("minecraft:minecart", false), 9);
}

/// The vehicle delay ignores the riders: a pig aboard still refreshes to 10.
#[test]
fn a_minecart_with_a_rider_refreshes_to_the_vehicle_delay() {
    assert_eq!(cooldown_after_one_inside_tick("minecraft:minecart", true), 9);
}

/// Control: a non-vehicle, non-player entity refreshes to 300 and decays to 299.
#[test]
fn an_empty_non_player_refreshes_to_the_non_player_delay() {
    assert_eq!(cooldown_after_one_inside_tick("minecraft:zombie", false), 299);
}

/// A non-player entity that changes dimension is re-created in its new level with the `ServerEntity` constructor
/// baseline (`ServerEntity`: the position base, rotations, `wasOnGround` and `lastSentMovement` = the
/// entity's delta). A portal crossing carries the entity's delta (`Entity.teleportCrossDimension`, `Entity`),
/// so a zombie that keeps its motion (NoGravity, Motion x 0.25) reaches the nether still moving at 0.25 and vanilla sends
/// no motion for it on the first pass: its delta equals `lastSentMovement`. The re-track used a zero baseline and sent the
/// motion once to every watcher.
#[test]
fn a_re_tracked_entity_starts_from_its_serverentity_baseline() {
    use mc_protocol::packets::play_clientbound_world as wp;
    let mut srv = boot();
    place_portal(&mut srv, LevelId::OVERWORLD, BlockPos::new(4, 201, 0));
    nether_pocket(&mut srv, BlockPos::new(0, 101, 0), 20);
    place_portal(&mut srv, NETHER, BlockPos::new(0, 101, 0));
    srv.tick_n(4);
    let mut w = beichen_testkit::FakeClient::connect(&mut srv, "RetrackW");
    srv.cmd("execute in minecraft:the_nether run tp RetrackW 0.5 101 2.5");
    w.sync(&mut srv, 6);

    let eid = srv.summon_tagged("minecraft:zombie", 5.5, 202.0, 0.5, "retrack", "{NoAI:1b,NoGravity:1b,Motion:[0.25d,0.0d,0.0d]}");
    let uuid = uuid_of(&srv.server, eid);
    let new_eid = tick_until_level(&mut srv, uuid, NETHER, "zombie arrives in the nether");
    w.sync(&mut srv, 4);
    let all: Vec<_> = w.all::<wp::SetEntityMotion>().into_iter().filter(|p| p.id == new_eid).collect();
    let added = w.all::<wp::AddEntity>().iter().filter(|p| p.id == new_eid).count();
    assert_eq!(added, 1, "the watcher pairs the re-created zombie once");
    assert!(all.is_empty(), "no motion for the re-tracked zombie: {all:?}");
}

/// Build an unlit 4x5 obsidian Nether portal frame at `base` (interior is
/// `base.x + 1..=base.x + 2`, `base.y + 1..=base.y + 3`, `base.z`).
fn place_unlit_frame(srv: &mut TestServer, level: LevelId, base: BlockPos) {
    let obsidian = mc_data::block::Block::from_name("minecraft:obsidian")
        .expect("obsidian")
        .default_state();
    for dx in 0..4 {
        for dy in 0..5 {
            let edge = dx == 0 || dx == 3 || dy == 0 || dy == 4;
            let state = if edge { obsidian } else { mc_data::block::BlockState::AIR };
            srv.server
                .set_block(level, BlockPos::new(base.x + dx, base.y + dy, base.z), state, 3);
        }
    }
}

/// Custom overworld-typed levels (e.g. `pve_overworld`) must allow lighting Nether
/// portals with flint and steel — both on the bottom obsidian top face and on an
/// inner vertical obsidian pillar face where fire cannot survive on its own.
#[test]
fn flint_and_steel_lights_nether_portal_in_custom_overworld_and_from_inner_wall() {
    let mut srv = boot();
    let custom_ow = srv
        .server
        .add_level_typed("pve_overworld", "minecraft:overworld", None)
        .expect("create custom overworld level");
    srv.server.level_mut(custom_ow).world.request_load(ChunkPos::new(0, 0));
    srv.tick_until("pve_overworld chunk resident", beichen_testkit::IO_WAIT_TICKS, move |s| {
        s.level(custom_ow).world.chunks.contains_key(&ChunkPos::new(0, 0))
    });

    // Floor + two unlit frames inside chunk (0, 0).
    let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
    for x in 0..15 {
        for z in 0..15 {
            srv.server.set_block(custom_ow, BlockPos::new(x, 60, z), stone, 3);
        }
    }
    let frame1 = BlockPos::new(2, 61, 4);
    let frame2 = BlockPos::new(8, 61, 4);
    place_unlit_frame(&mut srv, custom_ow, frame1);
    place_unlit_frame(&mut srv, custom_ow, frame2);

    let mut c = beichen_testkit::FakeClient::connect(&mut srv, "PortalLighter");
    srv.cmd("execute in minecraft:pve_overworld run tp PortalLighter 5.5 61 6.5");
    srv.give("PortalLighter", "flint_and_steel", 1);
    c.hold(&mut srv, "flint_and_steel");
    c.sync(&mut srv, 4);

    // 1. Light frame1 by clicking TOP (dir 1) of bottom obsidian.
    c.place(&mut srv, BlockPos::new(frame1.x + 1, frame1.y, frame1.z), 1);
    c.sync(&mut srv, 3);
    for dx in 1..3 {
        for dy in 1..4 {
            let got = srv
                .server
                .level(custom_ow)
                .world
                .block_state(BlockPos::new(frame1.x + dx, frame1.y + dy, frame1.z))
                .block()
                .name();
            assert_eq!(got, "minecraft:nether_portal", "frame1 ({dx},{dy}) must light in custom overworld");
        }
    }

    // 2. Light frame2 by clicking EAST (dir 5) inner side face of west obsidian pillar
    //    one block above the bottom obsidian (air below -> normal fire cannot survive).
    c.place(&mut srv, BlockPos::new(frame2.x, frame2.y + 2, frame2.z), 5);
    c.sync(&mut srv, 3);
    for dx in 1..3 {
        for dy in 1..4 {
            let got = srv
                .server
                .level(custom_ow)
                .world
                .block_state(BlockPos::new(frame2.x + dx, frame2.y + dy, frame2.z))
                .block()
                .name();
            assert_eq!(got, "minecraft:nether_portal", "frame2 ({dx},{dy}) must light from inner pillar wall");
        }
    }
}

/// Custom end-typed levels (`minecraft:the_end` dimension type) must still refuse
/// Nether portal ignition, leaving only normal fire.
#[test]
fn flint_and_steel_does_not_light_nether_portal_in_custom_end_world() {
    let mut srv = boot();
    let custom_end = srv
        .server
        .add_level_typed("pve_end", "minecraft:the_end", None)
        .expect("create custom end level");
    srv.server.level_mut(custom_end).world.request_load(ChunkPos::new(0, 0));
    srv.tick_until("pve_end chunk resident", beichen_testkit::IO_WAIT_TICKS, move |s| {
        s.level(custom_end).world.chunks.contains_key(&ChunkPos::new(0, 0))
    });

    let stone = mc_data::block::Block::from_name("minecraft:stone").unwrap().default_state();
    for x in 0..10 {
        for z in 0..10 {
            srv.server.set_block(custom_end, BlockPos::new(x, 60, z), stone, 3);
        }
    }
    let frame = BlockPos::new(2, 61, 4);
    place_unlit_frame(&mut srv, custom_end, frame);

    let mut c = beichen_testkit::FakeClient::connect(&mut srv, "EndLighter");
    srv.cmd("execute in minecraft:pve_end run tp EndLighter 3.5 61 6.5");
    srv.give("EndLighter", "flint_and_steel", 1);
    c.hold(&mut srv, "flint_and_steel");
    c.sync(&mut srv, 4);

    c.place(&mut srv, BlockPos::new(frame.x + 1, frame.y, frame.z), 1);
    c.sync(&mut srv, 3);
    let got = srv
        .server
        .level(custom_end)
        .world
        .block_state(BlockPos::new(frame.x + 1, frame.y + 1, frame.z))
        .block()
        .name();
    assert_eq!(got, "minecraft:fire", "end-typed custom world must place fire, not ignite a nether portal");
}
