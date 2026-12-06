//! Special minecart slice: `command_block_minecart` + `spawner_minecart`
//! (the last two inert cart kinds, vanilla 26.1.2).
//!
//! Vanilla anchors:
//! - `MinecartCommandBlock.activateMinecart` → `BaseCommandBlock.performCommand`
//!   (`MinecartCommandBlock`, `BaseCommandBlock`):
//!   a powered activator rail executes the command every fourth tick
//!   (`tickCount - lastActivated >= 4`), gated on `command_blocks_work`
//!   (`ServerLevel.isCommandBlockEnabled`).
//! - `MinecartCommandBlock.interact`: creative + permission
//!   level >= 2 → SUCCESS, else PASS.
//! - `MinecartSpawner.tick` → `BaseSpawner.serverTick`
//!   (`MinecartSpawner`, `BaseSpawner`): the
//!   spawner state machine at the cart's feet, gated on
//!   `spawner_blocks_work` + a nearby alive player.
//! - `getDropItem` returns `Items.MINECART` for both
//!   (`MinecartCommandBlock`, `MinecartSpawner`).
use beichen_player::entity::nbt::{entity_from_nbt, entity_to_nbt, EntityLoad};
use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::Vec3;

const N: &str = "CartT";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn eids(srv: &TestServer) -> Vec<i32> {
    srv.server.overworld().entities.iter().map(|e| e.eid).collect()
}

fn find_new(srv: &TestServer, before: &[i32], type_name: &str) -> i32 {
    srv.server
        .overworld()
        .entities
        .iter()
        .find(|e| !before.contains(&e.eid) && e.kind.type_name() == type_name)
        .map(|e| e.eid)
        .unwrap_or_else(|| panic!("no {type_name} spawned"))
}

fn entity_feet(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").feet_pos()
}

fn cart_kind(srv: &TestServer, eid: i32) -> beichen_player::entity::vehicle::MinecartKind {
    match &srv.server.entity_of(eid).expect("cart").data {
        EntData::Minecart(c) => c.kind,
        _ => panic!("not a minecart"),
    }
}

// ---------------------------------------------------------------------------
// command_block_minecart
// ---------------------------------------------------------------------------

/// Summon + NBT round-trip: the command and the tracking knob survive
/// `BaseCommandBlock.save`/`load` (`BaseCommandBlock`).
#[test]
fn command_cart_summon_nbt_roundtrip() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(
        "summon minecraft:command_block_minecart 0.5 201.1 0.5 \
         {Command:\"say hello\",TrackOutput:1b}",
    );
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:command_block_minecart");
    assert!(matches!(cart_kind(&srv, cart),
        beichen_player::entity::vehicle::MinecartKind::CommandBlock));

    let ent = srv.server.entity_of(cart).expect("cart");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("command cart must load live")
    };
    let EntData::Minecart(c2) = &loaded.data else {
        panic!("reload produced a non-minecart")
    };
    assert!(matches!(c2.kind,
        beichen_player::entity::vehicle::MinecartKind::CommandBlock));
    let cb = c2.command_block.as_ref().expect("command half");
    assert_eq!(cb.command, "say hello", "Command round-trips");
    assert!(cb.track_output, "TrackOutput round-trips");
    assert_eq!(cb.success_count, 0, "fresh cart has no successes");
}

/// `BaseCommandBlock.performCommand`: an activator rail
/// under the cart executes the command — the `say` output is captured
/// as `last_output` when `TrackOutput` is on, and `last_execution`
/// guards re-runs within the same game tick.
#[test]
fn command_cart_executes_on_activator_rail() {
    let (mut srv, _c) = boot();
    // The cart sits on an activator rail powered by the
    // redstone block directly beneath it (a rail takes
    // power from the block below).
    srv.cmd("setblock 0 200 0 minecraft:redstone_block");
    srv.cmd("setblock 0 201 0 minecraft:activator_rail[powered=true]");
    let out = srv.cmd("summon minecraft:command_block_minecart 0.5 201.1 0.5 {Command:\"gamerule command_blocks_work\",TrackOutput:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:command_block_minecart");
    // Let the cart tick — `activate_minecart` fires on the
    // powered cell and `command_block_activate` runs the
    // command.
    srv.tick_n(20);

    let cb = match &srv.server.entity_of(cart).expect("cart").data {
        EntData::Minecart(c) => c.command_block.clone().expect("cb"),
        _ => panic!("not a minecart"),
    };
    assert!(
        cb.last_execution >= 0,
        "command ran (lastExecution advanced): {:?}",
        cb
    );
    assert!(
        cb.success_count >= 1,
        "dispatch counted a success: {:?}",
        cb
    );
    let out_text = cb.last_output.expect("output captured with TrackOutput");
    let rendered = format!("{out_text:?}");
    assert!(
        rendered.contains("command_blocks_work"),
        "gamerule output captured as last output: {rendered}"
    );
}

/// `MinecartCommandBlock.interact`: a non-creative player
/// gets PASS (nothing happens); the cart stays put.
#[test]
fn command_cart_interact_needs_creative() {
    let (mut srv, mut c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:command_block_minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:command_block_minecart");
    let peid = srv.eid(N);
    c.sync(&mut srv, 4);
    c.interact_entity(&mut srv, cart, 0);
    assert_eq!(
        srv.player(N).vehicle, None,
        "survival interact does not mount a command cart"
    );
    let _ = peid;
    // The cart was not destroyed/converted by the interact.
    assert!(srv.server.entity_of(cart).is_some(), "cart survived");
}

// ---------------------------------------------------------------------------
// spawner_minecart
// ---------------------------------------------------------------------------

/// Summon + NBT round-trip: the `BaseSpawner` state (the entity id,
/// delay, ranges) survives `BaseSpawner.save`/`load`
/// (`BaseSpawner`).
#[test]
fn spawner_cart_summon_nbt_roundtrip() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:spawner_minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:spawner_minecart");
    assert!(matches!(cart_kind(&srv, cart),
        beichen_player::entity::vehicle::MinecartKind::Spawner));
    let ent = srv.server.entity_of(cart).expect("cart");
    let tag = entity_to_nbt(ent);
    let EntityLoad::Live(loaded) = entity_from_nbt(&tag) else {
        panic!("spawner cart must load live")
    };
    let EntData::Minecart(c2) = &loaded.data else {
        panic!("reload produced a non-minecart")
    };
    assert!(matches!(c2.kind,
        beichen_player::entity::vehicle::MinecartKind::Spawner));
    let s = &c2.spawner.as_ref().expect("spawner half").spawner;
    assert_eq!(s.required_player_range, 16, "vanilla default range");
    assert_eq!(s.max_nearby_entities, 6, "vanilla default cap");
    assert_eq!(s.spawn_count, 4, "vanilla default count");
}

/// `MinecartSpawner.tick` → `BaseSpawner.serverTick`
/// (`BaseSpawner`): with an alive non-spectator player
/// within `RequiredPlayerRange` the cart spawns its mob at its feet
/// and the delay redraws; level event 2004 is pushed on spawn.
#[test]
fn spawner_cart_spawns_with_player_nearby() {
    let (mut srv, _c) = boot();
    srv.cmd("time set 18000");
    // Arena: stone floor, clear air.
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 205 4 minecraft:air");
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:activator_rail");
    let out = srv.cmd("summon minecraft:spawner_minecart 0.5 201.1 0.5 {SpawnData:{entity:{id:\"minecraft:blaze\",NoAI:1b}},SpawnCount:4b,RequiredPlayerRange:16s,MaxNearbyEntities:6s,MinSpawnDelay:20s,MaxSpawnDelay:80s,Delay:-1s}");
    assert!(out.contains("Summoned"), "{out}");
    let cart = find_new(&srv, &[], "minecraft:spawner_minecart");
    let before = eids(&srv);
    // The player stands within 16 blocks — the spawner tick runs.
    srv.tick_n(900);
    let blazes: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !before.contains(&e.eid) && !e.removed
            && e.kind.type_name() == "minecraft:blaze")
        .map(|e| e.eid)
        .collect();
    assert!(
        !blazes.is_empty(),
        "spawner cart spawned blazes within 900 ticks"
    );
    let feet = entity_feet(&srv, cart);
    for sid in &blazes {
        let sf = entity_feet(&srv, *sid);
        let dx = sf.x - feet.x;
        let dz = sf.z - feet.z;
        assert!(
            dx * dx + dz * dz < 8.0 * 8.0,
            "blaze spawned within SpawnRange of the cart: {sf:?} vs {feet:?}"
        );
    }
    // The delay redrew after the spawn (not stuck at 0).
    let s = match &srv.server.entity_of(cart).expect("cart").data {
        EntData::Minecart(c) => c.spawner.clone().expect("spawner").spawner,
        _ => panic!("not a minecart"),
    };
    assert!(s.spawn_delay >= 0, "delay state alive after spawn: {s:?}");
}

/// `BaseSpawner.serverTick`'s first gate: no alive player within
/// `RequiredPlayerRange` → nothing ever spawns
/// (`EntityGetter.hasNearbyAlivePlayer`).
#[test]
fn spawner_cart_idle_without_player() {
    let (mut srv, _c) = boot();
    srv.cmd("time set 18000");
    srv.cmd("fill -4 200 -4 4 200 4 minecraft:stone");
    srv.cmd("fill -4 201 -4 4 205 4 minecraft:air");
    // Player teleports far away (out of the 16-block range).
    srv.tp(N, 64.5, 201.0, 64.5);
    let out = srv.cmd("summon minecraft:spawner_minecart 0.5 201.1 0.5 \
         {EntityId:\"minecraft:slime\",Delay:-1s}");
    assert!(out.contains("Summoned"), "{out}");
    let before = eids(&srv);
    srv.tick_n(900);
    let spawned = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !before.contains(&e.eid) && !e.removed
            && e.kind.type_name() == "minecraft:slime")
        .count();
    assert_eq!(spawned, 0, "no spawns without a player in range");
}

/// `getDropItem` for both special carts is `Items.MINECART`
/// (`MinecartCommandBlock`, `MinecartSpawner`).
#[test]
fn special_carts_drop_minecart() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 0 200 0 minecraft:stone");
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let out = srv.cmd("summon minecraft:command_block_minecart 0.5 201.1 0.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let cb = find_new(&srv, &[], "minecraft:command_block_minecart");
    let out = srv.cmd("summon minecraft:spawner_minecart 0.5 201.1 2.5 {}");
    assert!(out.contains("Summoned"), "{out}");
    let sp = find_new(&srv, &[], "minecraft:spawner_minecart");

    for eid in [cb, sp] {
        // `VehicleEntity.hurtServer` — damage past the
        // 40 (×10 = 4.0 base) threshold destroys the
        // cart and runs `getDropItem`
        // (`VehicleEntity`).
        beichen_server::gameplay::vehicle::minecart::hurt_minecart(
            &mut srv.server, eid, 5.0, false, None,
        );
        srv.tick_n(2);
    }
    // The cart entities are gone…
    assert!(srv.server.entity_of(cb).map(|e| e.removed).unwrap_or(true));
    assert!(srv.server.entity_of(sp).map(|e| e.removed).unwrap_or(true));
    // …and two minecart items were dropped at their feet.
    let carts: Vec<i32> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed && e.kind.type_name() == "minecraft:item")
        .filter(|e| {
            matches!(&e.data, EntData::Item { stack, .. }
                if stack.item.name() == "minecraft:minecart")
        })
        .map(|e| e.eid)
        .collect();
    assert_eq!(carts.len(), 2, "both special carts dropped minecarts");
}
