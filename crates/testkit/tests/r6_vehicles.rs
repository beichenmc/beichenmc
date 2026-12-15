//! Round-6 audit, minecarts and vehicles (R6-08, 20, 21, 30, 31, 32, 44, 85, 98).
//!
//! Every test pins the vanilla 26.3 rule named on it and fails on the B6.1
//! base (`713927efd`).

use beichen_player::entity::store::EntData;
use beichen_server::gameplay::vehicle::interact::vehicle_interact;
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::update::flags;
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::{BlockPos, Vec3};

const N: &str = "R6Veh";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 12.5, 201.0, 12.5);
    (srv, c)
}

fn feet(srv: &TestServer, eid: i32) -> Vec3 {
    srv.server.entity_of(eid).expect("entity").feet_pos()
}

fn fuse(srv: &TestServer, eid: i32) -> i32 {
    match &srv.server.entity_of(eid).expect("cart").data {
        EntData::MinecartTnt { fuse, .. } => *fuse,
        other => panic!("not a tnt cart: {}", other.minecart().is_some()),
    }
}

fn place(srv: &mut TestServer, pos: BlockPos, block: &str, props: &[(&str, &str)]) {
    let mut state = Block::from_name(block).expect(block).default_state();
    for (k, v) in props {
        state = beichen_world::blocks::set(state, k, v);
    }
    let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    ctx.set_block(pos, state, flags::UPDATE_ALL);
}

fn block_at(srv: &TestServer, x: i32, y: i32, z: i32) -> &'static str {
    srv.server.overworld().world.block_state(BlockPos::new(x, y, z)).block().name()
}

/// A powered activator rail at `(x, 201, z)` running north-south, held lit by a
/// redstone block under it (a bare `powered=true` rail re-derives to unpowered
/// on its first neighbour update).
fn powered_activator(srv: &mut TestServer, x: i32, z: i32) {
    place(srv, BlockPos::new(x, 200, z), "minecraft:redstone_block", &[]);
    place(srv, BlockPos::new(x, 201, z), "minecraft:activator_rail", &[("powered", "true"), ("shape", "north_south")]);
}

// ---------------------------------------------------------------------------
// R6-08: TNT minecarts tick as minecarts
// ---------------------------------------------------------------------------

/// `MinecartTNT extends AbstractMinecart` (`MinecartTNT`): `tick()` is
/// `super.tick()` (`AbstractMinecart.tick` → `OldMinecartBehavior.tick`) then
/// the fuse. A TNT cart on a rail snaps to it (`getPos`'s `+ 0.0625`) and
/// follows its axis.
#[test]
fn tnt_cart_follows_the_rail() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let cart = srv.summon("minecraft:tnt_minecart", 4.5, 201.1, 4.5, "{Motion:[0.0d,0.0d,-0.4d]}");
    srv.tick_n(8);
    let f = feet(&srv, cart);
    assert!((f.y - 201.0625).abs() < 1e-9, "rail snap: feet y {} (off-rail would rest at 201.0)", f.y);
    assert!((f.x - 4.5).abs() < 1e-9, "stays on the rail axis: x {}", f.x);
    assert!(f.z < 4.5 - 1.0, "rolled along the rail: z {}", f.z);
    assert_eq!(fuse(&srv, cart), -1, "a rolling cart is not primed");
}

/// `MinecartTNT.activateMinecart` (`MinecartTNT`): a powered
/// activator rail primes the fuse (`primeFuse`, fuse 80).
#[test]
fn a_powered_activator_rail_primes_a_tnt_cart() {
    let (mut srv, _c) = boot();
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    let cart = srv.summon("minecraft:tnt_minecart", 4.5, 201.1, 0.5, "{}");
    srv.tick_n(3);
    let f = fuse(&srv, cart);
    assert!((0..=80).contains(&f), "primed by the activator rail: fuse {f}");
}

/// Tick until `eid` is gone (removed), bounded so a cart that never
/// detonates fails the caller's assertions instead of hanging the suite.
fn tick_until_gone(srv: &mut TestServer, eid: i32, max_ticks: usize) {
    for _ in 0..max_ticks {
        if srv.server.entity_of(eid).is_none_or(|e| e.removed) {
            return;
        }
        srv.tick_n(1);
    }
}

/// `MinecartTNT.explode` (`MinecartTNT`) while primed: the entity-based
/// calculator spares rails and the blocks under them, while ordinary stone
/// in the same blast still breaks (hunt40 `tnt_tracks`).
#[test]
fn a_primed_tnt_cart_spares_its_rails_and_their_supports() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -2 4 201 2 minecraft:rail");
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    place(&mut srv, BlockPos::new(6, 201, 0), "minecraft:stone", &[]);
    place(&mut srv, BlockPos::new(2, 201, 0), "minecraft:stone", &[]);
    let cart = srv.summon("minecraft:tnt_minecart", 4.5, 201.1, 0.5, "{}");
    tick_until_gone(&mut srv, cart, 150);
    assert!(
        srv.server.entity_of(cart).is_none_or(|e| e.removed),
        "the primed cart detonated"
    );
    assert_eq!(block_at(&srv, 4, 201, 0), "minecraft:activator_rail", "activator rail survives");
    assert_eq!(block_at(&srv, 4, 201, 1), "minecraft:rail", "plain rail survives");
    assert_eq!(block_at(&srv, 4, 201, -1), "minecraft:rail", "plain rail survives");
    assert_eq!(block_at(&srv, 4, 200, 1), "minecraft:stone", "support under a rail survives");
    assert_eq!(block_at(&srv, 4, 200, 0), "minecraft:redstone_block", "block under the activator rail survives");
    assert_eq!(block_at(&srv, 6, 201, 0), "minecraft:air", "ordinary nearby stone is destroyed");
    assert_eq!(block_at(&srv, 2, 201, 0), "minecraft:air", "ordinary nearby stone is destroyed");
}

/// Negative control: an ordinary primed TNT block explosion uses the plain
/// TNT calculator, so the same track is destroyed — rail preservation is
/// specific to the primed minecart, not a global rail immunity.
#[test]
fn a_primed_tnt_block_still_destroys_rails() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -2 4 201 2 minecraft:rail");
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    let tnt = srv.summon("minecraft:tnt", 4.5, 201.2, 0.5, "{fuse:1s,Motion:[0.0d,0.0d,0.0d]}");
    tick_until_gone(&mut srv, tnt, 30);
    assert!(
        srv.server.entity_of(tnt).is_none_or(|e| e.removed),
        "the primed TNT detonated"
    );
    assert_eq!(block_at(&srv, 4, 201, 0), "minecraft:air", "ordinary TNT destroys the activator rail");
    assert_eq!(block_at(&srv, 4, 201, 1), "minecraft:air", "ordinary TNT destroys the rail");
}

// ---------------------------------------------------------------------------
// R6-20: only pushable entities board a rideable cart
// ---------------------------------------------------------------------------

/// `OldMinecartBehavior.pushAndPickupEntities` (`OldMinecartBehavior`)
/// takes `getEntities(minecart, hitbox, EntitySelector.pushableBy(minecart))`:
/// an item, an orb, a primed TNT and a painting are not `isPushable`, so none
/// of them boards. A cow does.
#[test]
fn a_moving_cart_seats_only_pushable_entities() {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let item = srv.summon("minecraft:item", 4.5, 201.2, 1.5, "{Item:{id:\"minecraft:stone\",count:1},PickupDelay:32767s}");
    let orb = srv.summon("minecraft:experience_orb", 4.5, 201.2, 1.0, "{Value:1s}");
    let tnt = srv.summon("minecraft:tnt", 4.5, 201.2, 0.5, "{fuse:200s,Motion:[0.0d,0.0d,0.0d]}");
    let cow = srv.summon("minecraft:cow", 4.5, 201.0, -0.5, "{NoAI:1b}");
    let cart = srv.summon("minecraft:minecart", 4.5, 201.1, 4.5, "{Motion:[0.0d,0.0d,-0.4d]}");
    srv.tick_n(20);
    for (name, eid) in [("item", item), ("experience orb", orb), ("primed tnt", tnt)] {
        let riding = srv.server.entity_of(eid).and_then(|e| e.vehicle);
        assert_eq!(riding, None, "a {name} is not pushable and must not board the cart");
    }
    let cart_riders = srv.server.entity_of(cart).map(|e| e.passengers.clone()).unwrap_or_default();
    assert_eq!(cart_riders, vec![cow], "the cow (pushable) boards: {cart_riders:?}");
}

// ---------------------------------------------------------------------------
// R6-21: teleports dismount
// ---------------------------------------------------------------------------

/// `Entity.teleport` (`Entity`): `if (!transition.asPassenger())
/// this.stopRiding()` — a `/tp`'d rider leaves the cart and stays where it was
/// sent; the cart does not re-seat it.
#[test]
fn tp_dismounts_a_riding_player() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let cart = srv.summon("minecraft:minecart", 0.5, 201.1, 0.5, "{}");
    let peid = srv.eid(N);
    assert_eq!(
        vehicle_interact(&mut srv.server, peid, cart, 0),
        beichen_server::gameplay::mobs::interact::InteractionResult::SuccessServer
    );
    assert_eq!(srv.player(N).vehicle, Some(cart));
    let out = srv.cmd(&format!("tp {N} 8.5 201.0 8.5"));
    assert!(!out.contains("rror"), "{out}");
    srv.tick_n(3);
    assert_eq!(srv.player(N).vehicle, None, "the teleport stopped the ride");
    let p = srv.player(N).pos;
    assert!((p.x - 8.5).abs() < 0.5 && (p.z - 8.5).abs() < 0.5, "stays at the destination: {p:?}");
    assert!(srv.server.entity_of(cart).unwrap().passengers.is_empty(), "the cart lost its rider");
}

/// `Entity.teleportCrossDimension` (`Entity`): the riders are
/// ejected, sent through, and re-seated on the re-created vehicle
/// (`startRiding(newEntity, true, false)`), so a cross-dimension `/tp` of a
/// cart never strands its rider.
#[test]
fn a_cross_dimension_tp_of_a_cart_carries_its_rider() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let cart = srv.summon("minecraft:minecart", 0.5, 201.1, 0.5, "{Tags:[\"r6x\"]}");
    let peid = srv.eid(N);
    vehicle_interact(&mut srv.server, peid, cart, 0);
    assert_eq!(srv.player(N).vehicle, Some(cart));
    let out = srv.cmd("execute in minecraft:the_nether run tp @e[tag=r6x] 8.5 100.0 8.5");
    assert!(!out.contains("rror"), "{out}");
    srv.tick_n(6);
    let nether = LevelId(1);
    let new_cart = srv
        .server
        .level(nether)
        .entities
        .iter()
        .find(|e| !e.removed && e.kind.type_name() == "minecraft:minecart")
        .map(|e| e.eid)
        .expect("the cart arrived in the nether");
    assert_eq!(srv.server.player_level(peid), nether, "the rider followed the cart");
    assert_eq!(srv.player(N).vehicle, Some(new_cart), "and is seated on the new cart");
}

// ---------------------------------------------------------------------------
// R6-30 / R6-31: command block minecarts
// ---------------------------------------------------------------------------

fn score(srv: &mut TestServer, holder: &str) -> i32 {
    let out = srv.cmd(&format!("scoreboard players get {holder} r6n"));
    out.split_whitespace()
        .find_map(|w| w.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("no score in `{out}`"))
}

/// `MinecartCommandBlock.activateMinecart` (`MinecartCommandBlock`):
/// `tickCount - lastActivated >= 4`, so a powered activator rail runs the
/// command every fourth tick, not every tick.
#[test]
fn a_command_block_cart_runs_every_fourth_tick() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add r6n dummy");
    srv.cmd("scoreboard players set c r6n 0");
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    let cart = srv.summon("minecraft:command_block_minecart", 4.5, 201.1, 0.5, "{Command:\"scoreboard players add c r6n 1\"}");
    srv.tick_n(40);
    let n = score(&mut srv, "c");
    let cb = srv.server.entity_of(cart).and_then(|e| e.data.minecart()).and_then(|c| c.command_block.clone());
    let rail = srv.server.overworld().world.block_state(BlockPos::new(4, 201, 0)).property("powered").map(str::to_string);
    assert!((9..=11).contains(&n), "40 ticks on a powered activator rail = 10 runs, ran {n}: {cb:?} rail powered {rail:?} feet {:?}", feet(&srv, cart));
}

/// `MinecartCommandBlock.MinecartCommandBase.createCommandSourceStack`
/// (`MinecartCommandBlock`): position = the cart's, rotation =
/// the cart's, entity = the cart. `~ ~2 ~` resolves above the cart and `@s` is
/// the cart.
#[test]
fn a_command_block_cart_runs_as_itself_at_its_position() {
    let (mut srv, _c) = boot();
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    let cart = srv.summon(
        "minecraft:command_block_minecart",
        4.5,
        201.1,
        0.5,
        "{Command:\"setblock ~ ~2 ~ minecraft:gold_block\"}",
    );
    let tagger = srv.summon(
        "minecraft:command_block_minecart",
        4.5,
        201.1,
        6.5,
        "{Command:\"tag @s add r6ran\"}",
    );
    place(&mut srv, BlockPos::new(4, 201, 6), "minecraft:activator_rail", &[("powered", "true"), ("shape", "north_south")]);
    place(&mut srv, BlockPos::new(4, 200, 6), "minecraft:redstone_block", &[]);
    srv.tick_n(10);
    assert_eq!(block_at(&srv, 4, 203, 0), "minecraft:gold_block", "`~ ~2 ~` is relative to the cart");
    assert!(srv.server.entity_of(cart).is_some());
    assert_eq!(srv.tag_eid("r6ran"), Some(tagger), "`@s` is the cart that ran the command");
}

/// `CommandBlockEntity.commandBlock.createCommandSourceStack`
/// (`CommandBlockEntity`): `Vec3.atCenterOf(worldPosition)`, level =
/// the block's, rotation `(0, facing.toYRot())`. A block command's `~ ~ ~` is
/// the block's centre, not the world spawn.
#[test]
fn a_command_block_runs_at_its_own_position() {
    use beichen_server::gameplay::command_block;
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(6, 201, -4);
    srv.cmd("setblock 6 201 -4 minecraft:repeating_command_block[facing=north,conditional=false]");
    {
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        world.ensure_command_block(pos);
        if let Some(cb) = world.command_block_mut(pos) {
            cb.set_command("setblock ~ ~3 ~ minecraft:gold_block".to_string());
        }
    }
    command_block::set_auto(&mut srv.server, LevelId::OVERWORLD, pos, true);
    srv.tick_n(4);
    assert_eq!(block_at(&srv, 6, 204, -4), "minecraft:gold_block", "`~ ~3 ~` is relative to the command block");
}

// ---------------------------------------------------------------------------
// R6-32: chest cart slowdown reads the real comparator signal
// ---------------------------------------------------------------------------

/// `AbstractMinecartContainer.applyNaturalSlowdown`
/// (`AbstractMinecartContainer`): `keep = 0.98F + (15 -
/// getRedstoneSignalFromContainer) * 0.001F`; the signal is
/// `Mth.lerpDiscrete(sum(count / maxStack) / size, 0, 15)`
/// (`AbstractContainerMenu`). A full chest is 15, so `keep` is
/// exactly `0.98F`.
fn chest_cart_speed_after_one_tick(full_slots: usize) -> f64 {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    let mut items = String::new();
    for slot in 0..full_slots {
        if !items.is_empty() {
            items.push(',');
        }
        items.push_str(&format!("{{Slot:{slot}b,id:\"minecraft:stone\",count:64}}"));
    }
    let cart = srv.summon(
        "minecraft:chest_minecart",
        4.5,
        201.1,
        4.5,
        &format!("{{Items:[{items}],Motion:[0.0d,0.0d,-0.3d]}}"),
    );
    srv.tick_n(1);
    srv.server.entity_of(cart).unwrap().vel.z.abs()
}

#[test]
fn a_full_chest_cart_slows_by_the_signal_fifteen_factor() {
    let v = chest_cart_speed_after_one_tick(27);
    let want = 0.3 * f64::from(0.98f32);
    assert!((v - want).abs() < 1e-6, "full chest: speed {v}, want {want}");
}

#[test]
fn a_half_full_chest_cart_uses_lerp_discrete_not_integer_division() {
    // 13 of 27 slots full: total = 13/27 = 0.4815, lerpDiscrete = floor(0.4815 * 14) + 1 = 7.
    let v = chest_cart_speed_after_one_tick(13);
    let keep = 0.98f32 + (15 - 7) as f32 * 0.001f32;
    let want = 0.3 * f64::from(keep);
    assert!((v - want).abs() < 1e-6, "13/27 chest: speed {v}, want {want}");
}

// ---------------------------------------------------------------------------
// R6-44: furnace cart fuel consumes the item
// ---------------------------------------------------------------------------

/// `MinecartFurnace.interact` (`MinecartFurnace`): `if
/// (addFuel(player.position(), itemStack)) itemStack.consume(1, player)`.
#[test]
fn feeding_a_furnace_cart_consumes_the_fuel_item() {
    let (mut srv, mut c) = boot();
    srv.tp(N, 0.5, 201.0, 1.5);
    c.sync(&mut srv, 6);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("setblock 0 201 0 minecraft:rail");
    let cart = srv.summon("minecraft:furnace_minecart", 0.5, 201.1, 0.5, "{}");
    srv.give(N, "coal", 3);
    c.sync(&mut srv, 4);
    c.hold(&mut srv, "coal");
    let peid = srv.eid(N);
    vehicle_interact(&mut srv.server, peid, cart, 0);
    let fuel = match &srv.server.entity_of(cart).unwrap().data {
        EntData::Minecart(m) => m.fuel,
        _ => panic!("not a cart"),
    };
    assert_eq!(fuel, 3600, "coal adds 3600 fuel ticks");
    assert_eq!(srv.count_item(N, "coal"), 2, "the click consumed one coal");
}

// ---------------------------------------------------------------------------
// R6-85: entity_drops
// ---------------------------------------------------------------------------

fn item_entities_total(srv: &TestServer) -> usize {
    srv.server.overworld().entities.iter().filter(|e| !e.removed && matches!(e.data, EntData::Item { .. })).count()
}

/// `VehicleEntity.destroy(level, dropItem)` gates only the ITEM on `GameRules.ENTITY_DROPS`
/// (`VehicleEntity`); `kill` removes with `KILLED`, so `AbstractMinecartContainer.remove` still runs
/// `Containers.dropContents` (`AbstractMinecartContainer`).
#[test]
fn a_destroyed_chest_minecart_spills_its_contents_with_entity_drops_off() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule entity_drops false");
    let cart = srv.summon(
        "minecraft:chest_minecart",
        4.5,
        201.1,
        4.5,
        "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}",
    );
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::minecart::hurt_minecart(&mut srv.server, cart, 5.0, false, None);
    srv.tick_n(1);
    assert!(srv.server.entity_of(cart).is_none_or(|e| e.removed), "the cart is destroyed");
    assert_eq!(item_entities_total(&srv), before + 1, "the contents spill, the cart item does not");
}

#[test]
fn a_destroyed_minecart_still_drops_with_entity_drops_on() {
    let (mut srv, _c) = boot();
    let cart = srv.summon(
        "minecraft:chest_minecart",
        4.5,
        201.1,
        4.5,
        "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}",
    );
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::minecart::hurt_minecart(&mut srv.server, cart, 5.0, false, None);
    srv.tick_n(1);
    assert_eq!(item_entities_total(&srv), before + 2, "cart item + the diamonds");
}

/// The boat twin of the minecart test: item gated, contents spill (`AbstractChestBoat.remove`).
#[test]
fn a_destroyed_chest_boat_spills_its_contents_with_entity_drops_off() {
    let (mut srv, _c) = boot();
    srv.cmd("gamerule entity_drops false");
    let boat = srv.summon("minecraft:oak_chest_boat", 4.5, 201.1, 4.5, "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}");
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::boat::hurt_boat(&mut srv.server, boat, 5.0, false);
    srv.tick_n(1);
    assert!(srv.server.entity_of(boat).is_none_or(|e| e.removed), "the boat is destroyed");
    assert_eq!(item_entities_total(&srv), before + 1, "the contents spill, the boat item does not");
}

// ---------------------------------------------------------------------------
// Round 2: `/execute` keeps the block / cart source, pearls keep seats, pushable players
// ---------------------------------------------------------------------------

/// `CommandBlockEntity` builds the stack once and `ExecuteCommand` forks it: a Nether command block's
/// `execute positioned ~ ~1 ~ run setblock ~ ~ ~ stone` lands one block above the block, in the Nether.
#[test]
fn an_execute_chain_keeps_a_nether_command_blocks_source() {
    use beichen_server::gameplay::command_block;
    let (mut srv, mut c) = boot();
    let nether = LevelId(1);
    // A player in the Nether keeps its chunks loaded and ticking.
    let peid = srv.eid(N);
    srv.server.teleport_player(peid, nether, Vec3::new(6.5, 200.0, 6.5), 0.0, 0.0);
    c.until_server(&mut srv, "arrive in the nether", 400, |s| s.player_level(peid) == nether);
    c.sync(&mut srv, 6);
    // The block is placed only once its Nether chunk is resident, or the `set_block` would silently miss.
    srv.tick_until("the Nether chunk loads", 400, |s| {
        s.level(nether).world.chunks.contains_key(&mc_data::math::ChunkPos::new(0, 0))
    });
    let pos = BlockPos::new(8, 100, 8);
    {
        let mut ctx = srv.server.level_ctx(nether);
        let state = Block::from_name("minecraft:repeating_command_block").unwrap().default_state();
        ctx.set_block(pos, state, flags::UPDATE_ALL);
    }
    {
        let world = &mut srv.server.level_mut(nether).world;
        world.ensure_command_block(pos);
        if let Some(cb) = world.command_block_mut(pos) {
            cb.set_command("execute positioned ~ ~1 ~ run setblock ~ ~ ~ minecraft:stone".to_string());
        }
    }
    command_block::set_auto(&mut srv.server, nether, pos, true);
    let target = BlockPos::new(8, 101, 8);
    srv.tick_until("the Nether command block runs", 200, |s| {
        s.level(nether).world.block_state(target).block().name() == "minecraft:stone"
    });
    let at = |srv: &TestServer, level: LevelId, p: BlockPos| srv.server.level(level).world.block_state(p).block().name();
    assert_eq!(at(&srv, nether, BlockPos::new(8, 101, 8)), "minecraft:stone", "set one above the block, in the Nether");
    assert_ne!(at(&srv, LevelId::OVERWORLD, BlockPos::new(8, 101, 8)), "minecraft:stone", "not in the overworld");
}

/// A command block cart's `execute if block ~ ~-1 ~ minecraft:rail` sees the rail under the cart.
#[test]
fn an_execute_chain_keeps_a_command_block_carts_source() {
    let (mut srv, _c) = boot();
    powered_activator(&mut srv, 4, 0);
    srv.tick_n(2);
    srv.summon(
        "minecraft:command_block_minecart",
        4.5,
        201.1,
        0.5,
        "{Command:\"execute if block ~ ~ ~ minecraft:activator_rail run setblock ~ ~3 ~ minecraft:gold_block\"}",
    );
    srv.tick_n(10);
    assert_eq!(block_at(&srv, 4, 204, 0), "minecraft:gold_block", "the chain sees the rail at the cart");
}

/// `Entity.teleportSameDimension` moves passengers as passengers (`Entity`): a pearl owned by a
/// ridden horse leaves its player rider seated.
#[test]
fn a_pearl_owned_by_a_ridden_horse_keeps_the_rider_seated() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 203.0, 0.5);
    c.sync(&mut srv, 4);
    let horse = srv.summon("minecraft:horse", 0.5, 201.5, 0.5, "{NoAI:1b,Tame:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}");
    let out = srv.cmd(&format!("ride {N} mount @e[type=minecraft:horse,limit=1]"));
    assert_eq!(srv.player(N).vehicle, Some(horse), "{out}");
    let pearl = srv.summon("minecraft:ender_pearl", 9.5, 202.0, 9.5, "{}");
    srv.server.entity_of_mut(pearl).unwrap().owner = Some(horse);
    beichen_server::gameplay::entities::pearl_teleport(&mut srv.server, pearl, Vec3::new(9.5, 201.0, 9.5));
    srv.tick_n(2);
    let new_horse = srv.eids_of("minecraft:horse");
    let vehicle = srv.player(N).vehicle;
    assert!(vehicle.is_some() && new_horse.contains(&vehicle.unwrap()), "the rider is still seated on the horse: {vehicle:?} horses {new_horse:?}");
    let p = srv.player(N).pos;
    assert!((p.x - 9.5).abs() < 1.5 && (p.z - 9.5).abs() < 1.5, "and travelled with it: {p:?}");
}

/// `EntitySelector.pushableBy` (`EntitySelector`) requires `isPushable`, which is false for a player on a
/// climbable (`LivingEntity`): a moving cart does not push a player standing in a ladder cell.
fn player_delta_after_cart_pass(ladder: bool) -> Vec3 {
    let (mut srv, _c) = boot();
    srv.cmd("fill 4 201 -8 4 201 8 minecraft:rail");
    srv.tick_n(2);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 4.8, 201.0, 1.5);
    if ladder {
        // A ladder cell beside the rail, holding the player's feet cell.
        srv.cmd("setblock 5 201 1 minecraft:ladder[facing=west]");
        srv.tp(N, 5.3, 201.0, 1.5);
    }
    srv.tick_n(2);
    srv.player_mut(N).delta = Vec3::ZERO;
    srv.summon("minecraft:minecart", 4.5, 201.1, 4.5, "{Motion:[0.0d,0.0d,-0.4d]}");
    srv.tick_n(8);
    srv.player(N).delta
}

#[test]
fn a_cart_pushes_a_player_that_is_not_on_a_ladder() {
    let d = player_delta_after_cart_pass(false);
    assert!(d.x != 0.0 || d.z != 0.0, "control: the player is pushed ({d:?})");
}

#[test]
fn a_cart_does_not_push_a_player_on_a_ladder() {
    let d = player_delta_after_cart_pass(true);
    assert!(d.x == 0.0 && d.z == 0.0, "a climbing player is not pushable ({d:?})");
}

// ---------------------------------------------------------------------------
// R6-98: the shrieker's player gate
// ---------------------------------------------------------------------------

fn shrieking(srv: &TestServer, pos: BlockPos) -> bool {
    srv.server.overworld().world.block_state(pos).property("shrieking") == Some("true")
}

/// `SculkShriekerBlockEntity.tryGetPlayer` (`SculkShriekerBlockEntity`):
/// `sourceEntity.getControllingPassenger() instanceof ServerPlayer` — a saddled
/// horse ridden by a player that steps onto a shrieker shrieks it.
#[test]
fn a_horse_ridden_by_a_player_shrieks_a_shrieker() {
    let (mut srv, mut c) = boot();
    let shrieker = BlockPos::new(0, 201, 0);
    place(&mut srv, shrieker, "minecraft:sculk_shrieker", &[("can_summon", "true")]);
    srv.server.core.config.difficulty = "normal".to_string();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.tp(N, 0.5, 203.0, 0.5);
    c.sync(&mut srv, 4);
    let horse = srv.summon(
        "minecraft:horse",
        0.5,
        201.5,
        0.5,
        "{NoAI:1b,Tame:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    let out = srv.cmd(&format!("ride {N} mount @e[type=minecraft:horse,limit=1]"));
    assert!(!out.contains("rror"), "{out}");
    assert_eq!(srv.player(N).vehicle, Some(horse), "{out}");
    // A player-steered mount is not simulated server-side: its `onGround` is the client's `MoveVehicle` claim.
    srv.server.entity_of_mut(horse).unwrap().on_ground = true;
    let mut shrieked = false;
    for _ in 0..20 {
        srv.tick();
        if shrieking(&srv, shrieker) {
            shrieked = true;
            break;
        }
    }
    assert!(shrieked, "the controlling player passenger counts as the stepping player");
}

/// `Entity.applyEffectsFromBlocks` (`Entity`) runs `stepOn` for
/// every entity: a boat grounded over a sculk sensor triggers it.
#[test]
fn a_boat_on_land_runs_step_on() {
    let (mut srv, _c) = boot();
    let sensor = BlockPos::new(0, 201, 0);
    place(&mut srv, sensor, "minecraft:sculk_sensor", &[]);
    srv.tick_n(2);
    srv.summon("minecraft:oak_boat", 0.5, 202.0, 0.5, "{}");
    let mut activated = false;
    for _ in 0..20 {
        srv.tick();
        if srv.server.overworld().world.block_state(sensor).property("sculk_sensor_phase") == Some("active") {
            activated = true;
            break;
        }
    }
    assert!(activated, "a grounded boat steps on the sensor (STEP vibration)");
}

// ---------------------------------------------------------------------------
// Round 3
// ---------------------------------------------------------------------------

/// A creative hit `discard()`s the vehicle (`VehicleEntity`), `RemovalReason.DISCARDED.shouldDestroy()` is true
/// (`Entity`), so `AbstractMinecartContainer.remove` / `AbstractChestBoat.remove` still run
/// `Containers.dropContents`: the contents spill and no vehicle item drops.
#[test]
fn a_creative_break_of_a_chest_minecart_spills_the_contents_but_not_the_cart() {
    let (mut srv, _c) = boot();
    let cart = srv.summon("minecraft:chest_minecart", 4.5, 201.1, 4.5, "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}");
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::minecart::hurt_minecart(&mut srv.server, cart, 1.0, true, None);
    srv.tick_n(1);
    assert!(srv.server.entity_of(cart).is_none_or(|e| e.removed), "the cart is discarded");
    let diamonds = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:diamond"))
        .count();
    assert_eq!(item_entities_total(&srv), before + 1, "exactly the contents spill");
    assert_eq!(diamonds, 1, "and they are the diamonds, not a minecart item");
}

#[test]
fn a_creative_break_of_a_chest_boat_spills_the_contents_but_not_the_boat() {
    let (mut srv, _c) = boot();
    let boat = srv.summon("minecraft:oak_chest_boat", 4.5, 201.1, 4.5, "{Items:[{Slot:0b,id:\"minecraft:diamond\",count:3}]}");
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::boat::hurt_boat(&mut srv.server, boat, 1.0, true);
    srv.tick_n(1);
    assert!(srv.server.entity_of(boat).is_none_or(|e| e.removed), "the boat is discarded");
    let boats = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name().ends_with("_chest_boat")))
        .count();
    assert_eq!(item_entities_total(&srv), before + 1, "exactly the contents spill");
    assert_eq!(boats, 0, "no boat item");
}

/// `ExecuteCommand` forks the function's `CommandSourceStack` (`FunctionCommand` runs the body under the caller's source):
/// `execute at <e> run function ns:f` resolves the body's `~` from that entity, not from the world spawn.
#[test]
fn a_function_inherits_the_execute_source() {
    let (mut srv, _c) = boot();
    let world = srv.server.core.config.world_dir.clone();
    let root = world.join("datapacks").join("r6fn");
    std::fs::create_dir_all(root.join("data/r6/function")).unwrap();
    std::fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"r6 function source"}}"#,
    )
    .unwrap();
    std::fs::write(
        root.join("data/r6/function/f.mcfunction"),
        "execute positioned ~ ~1 ~ run setblock ~ ~ ~ minecraft:gold_block\n",
    )
    .unwrap();
    srv.cmd("reload");
    assert!(srv.server.core.functions.has(&"r6:f".parse().expect("id")), "r6:f not loaded");
    srv.summon_tagged("minecraft:armor_stand", 10.5, 201.0, 10.5, "r6src", "{NoGravity:1b}");
    srv.tick_n(2);
    // `execute at <e> run function`: the body's `~ ~1 ~` starts from the `at` entity's position.
    let out = srv.cmd("execute at @e[tag=r6src] run function r6:f");
    assert!(!out.contains("rror"), "{out}");
    assert_eq!(block_at(&srv, 10, 202, 10), "minecraft:gold_block", "`~ ~1 ~` resolves from the armor stand: {out}");
    let spawn = srv.server.overworld().world.level_dat.spawn;
    assert_ne!(block_at(&srv, spawn.x, spawn.y + 1, spawn.z), "minecraft:gold_block", "and not from the world spawn");
}

/// The creative discard rolls the pending loot table before it spills (`AbstractMinecartContainer.remove` →
/// `Containers.dropContents` → `unpackChestVehicleLootTable` with no player): a vehicle that was never opened
/// still yields its loot, and no vehicle item.
#[test]
fn a_creative_break_of_a_loot_chest_minecart_rolls_the_table() {
    let (mut srv, _c) = boot();
    let cart = srv.summon("minecraft:chest_minecart", 4.5, 201.1, 4.5, "{LootTable:\"minecraft:chests/simple_dungeon\",LootTableSeed:9L}");
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::minecart::hurt_minecart(&mut srv.server, cart, 1.0, true, None);
    srv.tick_n(1);
    assert!(srv.server.entity_of(cart).is_none_or(|e| e.removed), "the cart is discarded");
    assert!(item_entities_total(&srv) > before, "the unopened loot table rolled into the spill");
    let carts = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:chest_minecart"))
        .count();
    assert_eq!(carts, 0, "no cart item");
}

#[test]
fn a_creative_break_of_a_loot_chest_boat_rolls_the_table() {
    let (mut srv, _c) = boot();
    let boat = srv.summon("minecraft:oak_chest_boat", 4.5, 201.1, 4.5, "{LootTable:\"minecraft:chests/simple_dungeon\",LootTableSeed:9L}");
    let before = item_entities_total(&srv);
    beichen_server::gameplay::vehicle::boat::hurt_boat(&mut srv.server, boat, 1.0, true);
    srv.tick_n(1);
    assert!(srv.server.entity_of(boat).is_none_or(|e| e.removed), "the boat is discarded");
    assert!(item_entities_total(&srv) > before, "the unopened loot table rolled into the spill");
    let boats = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == "minecraft:oak_chest_boat"))
        .count();
    assert_eq!(boats, 0, "no boat item");
}

/// BUG #23: `handleMoveVehicle` drives the root vehicle only when `vehicle.getControllingPassenger() == player`
/// (`ServerGamePacketListenerImpl`). A minecart and an untamed, unsaddled mount have no controlling
/// passenger (`Entity.getControllingPassenger` is `null`; `AbstractHorse` needs a saddle), so their rider's
/// `MoveVehicle` claims are ignored: the port accepted any FIRST passenger and let a survival player fly a cart.
#[test]
fn a_minecart_rider_cannot_drive_it_with_move_vehicle() {
    use beichen_server::gameplay::passengers;
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let cart = srv.summon("minecraft:minecart", 12.5, 201.0, 12.5, "{}");
    assert!(passengers::mount(&mut srv.server, pid, cart), "the player boards the cart");
    c.sync(&mut srv, 4);
    let before = feet(&srv, cart);
    for i in 1..=3 {
        let k = i as f64;
        c.move_vehicle(&mut srv, before.x + 6.0 * k, before.y + 1.5 * k, before.z, 0.0, 0.0);
    }
    let after = feet(&srv, cart);
    assert!(
        (after.x - before.x).abs() < 1.0 && (after.y - before.y).abs() < 1.0,
        "a minecart has no controlling passenger: {before:?} -> {after:?}"
    );
}

/// An untamed, unsaddled donkey has no controlling passenger and no inventory for its rider:
/// `AbstractHorse.openCustomInventoryScreen` needs `isTamed()` (`AbstractHorse`).
#[test]
fn a_wild_donkey_rider_cannot_drive_it_or_open_its_inventory() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let wild = srv.summon_tagged("minecraft:donkey", 12.5, 201.0, 12.5, "wild", "{Tame:0b,NoAI:1b}");
    // `/ride` seats the player on a mount a normal interaction would refuse (the repro's way in).
    let ride = srv.cmd(&format!("ride {N} mount @e[tag=wild,limit=1]"));
    assert_eq!(srv.player(N).vehicle, Some(wild), "the player sits on the wild donkey: {ride}");
    c.sync(&mut srv, 4);
    let before = feet(&srv, wild);
    c.move_vehicle(&mut srv, before.x + 1.0, before.y, before.z, 0.0, 0.0);
    assert!((feet(&srv, wild).x - before.x).abs() < 0.5, "a wild donkey is not driven by its rider");
    c.player_command(&mut srv, 5, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_none(), "an untamed mount opens no inventory");
}

/// The control for the two above: a tamed, saddled donkey is driven by its rider and opens its inventory.
#[test]
fn a_saddled_tame_donkey_is_driven_and_opens_its_inventory() {
    use beichen_server::gameplay::passengers;
    let (mut srv, mut c) = boot();
    let pid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 4);
    let tame = srv.summon(
        "minecraft:donkey",
        12.5,
        201.0,
        12.5,
        "{Tame:1b,NoAI:1b,equipment:{saddle:{id:\"minecraft:saddle\",count:1}}}",
    );
    assert!(passengers::mount(&mut srv.server, pid, tame), "the player boards the tame donkey");
    c.sync(&mut srv, 4);
    let before = feet(&srv, tame);
    c.move_vehicle(&mut srv, before.x + 1.0, before.y, before.z, 0.0, 0.0);
    assert!(feet(&srv, tame).x - before.x > 0.5, "the saddled donkey follows its rider's claim");
    c.player_command(&mut srv, 5, 0);
    c.sync(&mut srv, 2);
    assert!(srv.player(N).open_menu.is_some(), "a tamed mount opens its inventory");
}
