//! `CrafterBlock.dispenseFrom` and `CrafterBlockEntity` (26.3): the 4-tick trigger delay,
//! the 3x3 recipe lookup (`CrafterBlock`), the six-tick crafting
//! animation (`CrafterBlockEntity.serverTick`), the ejection of the result and
//! the remainders (`CrafterBlock`), and the one-item shrink of every grid
//! slot.
//!
//! Layout: the platform floor is stone at y=200. The crafter sits at `(4,201,5)` facing
//! north (`orientation=north_up`), so its front is `(4,201,4)`. The recipe under test is
//! `minecraft:crafting_table` (`##/##` over `#minecraft:planks`), so four oak planks in
//! slots 0,1,3,4 craft one table.

use beichen_server::gameplay::advancements;
use beichen_server::server::Server;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CrafterBot";
const CRAFTER: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd(
        "setblock 4 201 5 minecraft:crafter[crafting=false,orientation=north_up,triggered=false]",
    );
    srv.tick_n(2);
    srv
}

fn boot_with_client() -> (TestServer, FakeClient) {
    let mut srv = boot();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 4.5, 201.0, 8.5);
    (srv, c)
}

fn put(srv: &mut TestServer, slot: usize, item: &str, count: i32) {
    srv.cmd(&format!(
        "item replace block 4 201 5 container.{slot} with {item} {count}"
    ));
}

fn grid_count(srv: &Server) -> i32 {
    let Some(be) = srv.overworld().world.block_entity(CRAFTER) else {
        return 0;
    };
    beichen_world::items_nbt::items_from_be(be, 9)
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.count)
        .sum()
}

fn slot_count(srv: &Server, slot: usize) -> i32 {
    let Some(be) = srv.overworld().world.block_entity(CRAFTER) else {
        return 0;
    };
    beichen_world::items_nbt::items_from_be(be, 9)
        .get(slot)
        .map_or(0, |s| s.count)
}

fn crafting(srv: &Server) -> Option<&'static str> {
    srv.overworld()
        .world
        .block_state(CRAFTER)
        .property("crafting")
}

fn ground_items(srv: &Server, name: &str) -> usize {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter(|e| matches!(&e.data, beichen_player::entity::store::EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

fn level_events(c: &FakeClient, event_type: i32) -> Vec<BlockPos> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .map(|e| e.pos)
        .collect()
}

fn fill_cake(srv: &mut TestServer) {
    // `recipe/cake.json`: `AAA / BEB / CCC`, with milk buckets, sugar, an egg and wheat.
    for (slot, item) in [
        (0, "minecraft:milk_bucket"),
        (1, "minecraft:milk_bucket"),
        (2, "minecraft:milk_bucket"),
        (3, "minecraft:sugar"),
        (4, "minecraft:egg"),
        (5, "minecraft:sugar"),
        (6, "minecraft:wheat"),
        (7, "minecraft:wheat"),
        (8, "minecraft:wheat"),
    ] {
        put(srv, slot, item, 1);
    }
}

fn container_count(srv: &Server, pos: BlockPos, name: &str) -> i32 {
    let Some(be) = srv.overworld().world.block_entity(pos) else {
        return 0;
    };
    beichen_world::items_nbt::items_from_be(be, 27)
        .iter()
        .filter(|stack| stack.item.name() == name)
        .map(|stack| stack.count)
        .sum()
}

fn crafter_dispense_events(c: &FakeClient) -> Vec<(i32, i32, bool)> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.pos == CRAFTER && matches!(e.event_type, 1049 | 2010))
        .map(|e| (e.event_type, e.data, e.global_event))
        .collect()
}

/// The rising edge schedules the 4-tick craft (`CrafterBlock`), the recipe
/// resolves, the result drops in front, every grid slot shrinks by one, and the six-tick
/// `serverTick` clears `CRAFTING` (`CrafterBlockEntity`).
#[test]
fn a_powered_crafter_crafts_and_ejects_the_result() {
    let mut srv = boot();
    for slot in [0, 1, 3, 4] {
        put(&mut srv, slot, "minecraft:oak_planks", 1);
    }
    srv.tick_n(2);
    assert_eq!(grid_count(&srv.server), 4, "four planks in the 2x2");

    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    srv.tick_n(3);
    assert_eq!(
        ground_items(&srv.server, "minecraft:crafting_table"),
        0,
        "the 4-tick delay has not elapsed"
    );
    srv.tick_n(2);
    assert_eq!(
        ground_items(&srv.server, "minecraft:crafting_table"),
        1,
        "the result drops in front of the crafter (north)"
    );
    assert_eq!(
        grid_count(&srv.server),
        0,
        "every non-empty grid slot shrank by one"
    );
    assert_eq!(
        crafting(&srv.server),
        Some("true"),
        "CRAFTING is set while the craft runs"
    );
    srv.tick_until("the crafting animation ends", 20, |s| {
        crafting(s) == Some("false")
    });
    assert_eq!(
        crafting(&srv.server),
        Some("false"),
        "serverTick clears CRAFTING after six ticks"
    );
}

/// `CrafterBlock`: a grid with no matching recipe posts `levelEvent(1050)` and
/// dispenses nothing. One dirt matches no recipe (one stone would: `stone_button` is
/// shapeless from a single stone).
#[test]
fn a_crafter_with_no_matching_recipe_posts_the_fail_event() {
    let (mut srv, mut c) = boot_with_client();
    put(&mut srv, 0, "minecraft:dirt", 1);
    srv.tick_n(2);
    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    c.until(&mut srv, "the crafter's fail event", 40, |c| {
        level_events(c, 1050).contains(&CRAFTER)
    });
    assert_eq!(
        level_events(&c, 1050),
        vec![CRAFTER],
        "no recipe → levelEvent(1050)"
    );
    assert_eq!(
        ground_items(&srv.server, "minecraft:dirt"),
        0,
        "nothing is dispensed"
    );
    assert_eq!(grid_count(&srv.server), 1, "the grid is untouched");
}

/// `CrafterBlockEntity.canPlaceItem` (`CrafterBlockEntity`): a disabled slot
/// refuses a hopper insert, so the item lands in the next free slot.
#[test]
fn a_disabled_crafter_slot_refuses_a_hopper_insert() {
    let mut srv = boot();
    // Disable slot 0 through the block entity's `disabled_slots`.
    let level = srv.server.overworld().id;
    let mut be = srv
        .server
        .overworld()
        .world
        .block_entity(CRAFTER)
        .cloned()
        .expect("crafter BE");
    let mut disabled = [false; 9];
    disabled[0] = true;
    beichen_world::items_nbt::set_crafter_disabled_slots(&mut be, &disabled);
    srv.server
        .level_mut(level)
        .world
        .set_block_entity(CRAFTER, be);

    // A hopper above the crafter pushes down into it.
    srv.cmd("setblock 4 202 5 minecraft:hopper[facing=down,enabled=true]");
    srv.cmd("item replace block 4 202 5 container.0 with minecraft:stone 1");
    srv.tick_until("the hopper pushes the stone into the crafter", 40, |s| {
        slot_count(s, 1) == 1
    });
    assert_eq!(
        slot_count(&srv.server, 0),
        0,
        "the disabled slot stays empty"
    );
    assert_eq!(
        slot_count(&srv.server, 1),
        1,
        "the stone lands in the next free slot"
    );
}

/// `CrafterBlock.dispenseItem` (`CrafterBlock`): `CRAFTER_RECIPE_CRAFTED` for
/// every player whose box intersects the 17-block cube at the crafter's centre. The recipe
/// under test is `minecraft:crafter` itself (`###` / `#C#` / `RDR` over iron ingots, a
/// crafting table, a dropper and redstone), the one `adventure/crafters_crafting_crafters`
/// listens for.
#[test]
fn a_crafter_crafting_near_a_player_grants_crafters_crafting_crafters() {
    let (mut srv, _c) = boot_with_client();
    let pid = srv.eid(N);
    for (slot, item) in [
        (0, "minecraft:iron_ingot"),
        (1, "minecraft:iron_ingot"),
        (2, "minecraft:iron_ingot"),
        (3, "minecraft:iron_ingot"),
        (4, "minecraft:crafting_table"),
        (5, "minecraft:iron_ingot"),
        (6, "minecraft:redstone"),
        (7, "minecraft:dropper"),
        (8, "minecraft:redstone"),
    ] {
        put(&mut srv, slot, item, 1);
    }
    srv.tick_n(2);
    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    srv.tick_until("the crafter ejects the result", 60, |s| {
        ground_items(s, "minecraft:crafter") == 1
    });
    assert!(
        advancements::state_of(&srv.server, pid)
            .and_then(|s| s.progress("minecraft:adventure/crafters_crafting_crafters"))
            .is_some_and(|p| p.is_criterion_done("crafter_crafted_crafter")),
        "the nearby player earns the crafter_recipe_crafted criterion"
    );
}

/// `CrafterBlock` calls `dispenseItem` for the cake and each of its three bucket
/// remainders. Lines 212-223 put the advancement and the 1049/2010 packets inside the non-empty
/// remainder branch, so a chest that accepts the entire craft sends neither level event. North's 3D
/// direction value is 2 (`Direction`); both events are ordinary, non-global level events.
#[test]
fn crafter_dispense_into_a_chest_sends_no_drop_events_like_vanilla() {
    const CHEST: BlockPos = BlockPos::new(4, 201, 4);
    let (mut srv, mut c) = boot_with_client();
    srv.cmd("setblock 4 201 4 minecraft:chest[facing=north,type=single,waterlogged=false]");
    fill_cake(&mut srv);
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();

    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    c.sync(&mut srv, 12);

    assert_eq!(
        grid_count(&srv.server),
        0,
        "all nine ingredients were spent"
    );
    assert_eq!(container_count(&srv.server, CHEST, "minecraft:cake"), 1);
    assert_eq!(container_count(&srv.server, CHEST, "minecraft:bucket"), 3);
    assert_eq!(ground_count(&srv.server, "minecraft:cake"), 0);
    assert_eq!(ground_count(&srv.server, "minecraft:bucket"), 0);
    assert!(
        crafter_dispense_events(&c).is_empty(),
        "container insertion does not enter the drop branch"
    );
}

/// `CrafterBlock`: each non-empty result/remainder that cannot enter the faced
/// container is spawned separately, and each such call raises the recipe trigger and then sends
/// `1049, data=0` followed by `2010, data=direction.get3DDataValue()`. Cake has three bucket
/// remainders, so four drops produce four ordered pairs, not one pair for the whole craft.
#[test]
fn crafter_dispense_drops_send_one_event_pair_per_stack_like_vanilla() {
    let (mut srv, mut c) = boot_with_client();
    fill_cake(&mut srv);
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    c.clear_journal();

    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    c.sync(&mut srv, 12);

    assert_eq!(
        grid_count(&srv.server),
        0,
        "all nine ingredients were spent"
    );
    assert_eq!(ground_count(&srv.server, "minecraft:cake"), 1);
    assert_eq!(ground_count(&srv.server, "minecraft:bucket"), 3);
    let want = [(1049, 0, false), (2010, 2, false)].repeat(4);
    assert_eq!(crafter_dispense_events(&c), want);
}

/// `CrafterBlock.dispenseItem` resolves the destination ONCE per dispense
/// (`CrafterBlock`) and the composter's input takes exactly ONE item: the insert spends it
/// into `addLayer` from `setChanged`, which also sets `changed`, and every further insert through
/// that same handle is rejected (`ComposterBlock`). The eight cookies
/// `recipe/cookie.json` crafts therefore compost one and drop the other seven as item entities,
/// instead of re-opening the composter per cookie and deleting the rest (`BMC-41`).
///
/// The first layer is deterministic: at `level=0` the `compostable/medium_high` provider dispatches
/// to `exactly(1)` (`ContextIntProviders`), so waiting on the level is not an RNG wait.
#[test]
fn a_crafter_feeding_a_composter_composts_one_cookie_and_drops_the_rest() {
    const COMPOSTER: BlockPos = BlockPos::new(4, 200, 5);
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    // `down_north` = front DOWN (`FrontAndTop.front()`), so the composter sits directly below and the
    // item flows through the composter's UP face (`ComposterBlock.getSlotsForFace`).
    srv.cmd(
        "setblock 4 201 5 minecraft:crafter[crafting=false,orientation=down_north,triggered=false]",
    );
    srv.cmd("setblock 4 200 5 minecraft:composter[level=0]");
    srv.tick_n(2);
    // `minecraft:cookie` (`recipe/cookie.json`): the shaped row `#X#` = wheat, cocoa beans, wheat.
    put(&mut srv, 0, "minecraft:wheat", 1);
    put(&mut srv, 1, "minecraft:cocoa_beans", 1);
    put(&mut srv, 2, "minecraft:wheat", 1);
    srv.tick_n(2);
    assert_eq!(grid_count(&srv.server), 3, "the cookie grid is loaded");

    srv.cmd("setblock 5 201 5 minecraft:redstone_block");
    // The 4-tick delay, the recipe lookup, the dispense and the one-item shrink of every grid slot
    // (`CrafterBlock`): an empty grid means the eight cookies have been handed over.
    srv.tick_until("the craft drains the crafter's grid", 40, |s| {
        grid_count(s) == 0
    });
    srv.tick_n(2);
    assert_eq!(
        beichen_world::blocks::misc::composter_level(
            srv.server.overworld().world.block_state(COMPOSTER)
        ),
        1,
        "one cookie composts exactly one layer, and the rest never re-open the composter"
    );
    assert_eq!(
        ground_count(&srv.server, "minecraft:cookie"),
        7,
        "the other seven cookies drop in front of the crafter"
    );
}

/// Total item count of `name` lying on the ground of the overworld.
fn ground_count(srv: &Server, name: &str) -> i32 {
    srv.overworld()
        .entities
        .iter()
        .filter(|e| !e.removed)
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. }
                if stack.item.name() == name =>
            {
                Some(stack.count)
            }
            _ => None,
        })
        .sum()
}
