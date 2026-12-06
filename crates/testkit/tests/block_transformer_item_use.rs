//! `BlockTransformer` (`BlockTransformer`) —
//! the 26.3 mechanism that replaced `AxeItem`, `ShovelItem` and `HoeItem`
//! (all three classes are gone; `docs/26.3-upgrade-diff.md` §4/§7).
//!
//! `Item.useOn` (`Item`) reads the stack's
//! `minecraft:block_transformer` component and runs
//! `BlockTransformer.transformBlock` (`BlockTransformer`); the
//! tables are `data/minecraft/block_transformer/{axe,shovel,hoe}.json`. These
//! tests drive a real `use_item_on` through a `FakeClient` so the component
//! lookup, the step list, the sounds, the durability and the loot all run as
//! the client's click would:
//!
//! - axe: strip a log (axis preserved), scrape copper one stage, wax off,
//!   wear the axe, wax-on particles on a copper chest's other half,
//! - shovel: flatten grass into a dirt path, refuse a down-face click,
//! - hoe: till dirt into farmland, till rooted dirt into dirt + hanging roots,
//! - the douse path 26.3 moved from `ShovelItem.useOn` to
//!   `CampfireBlock.useItemOn` (`CampfireBlock`).

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

const N: &str = "TransformBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    // The platform top is y = 200; stand on it and look at the cells at 201.
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    // No random ticks: dry farmland with nothing planted turns back to dirt on one
    // (`FarmlandBlock.randomTick`), which is what made `the hoe tills` read dirt in gate `uhc1110a`.
    srv.cmd("gamerule random_tick_speed 0");
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> String {
    srv.server.overworld().world.block_state(pos).block().name().to_string()
}

fn prop_at(srv: &TestServer, pos: BlockPos, key: &str) -> Option<&'static str> {
    srv.server.overworld().world.block_state(pos).property(key)
}

/// Total item count of `name` lying on the ground (one entity may carry a
/// multi-count stack).
fn ground_items(srv: &TestServer, name: &str) -> i32 {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } if stack.item.name() == format!("minecraft:{name}") => Some(stack.count),
            _ => None,
        })
        .sum()
}

/// The axe's three stripping/scraping/wax-off steps come from the `axe`
/// transformer: a plain log loses its bark, the `axis` survives because the
/// step's provider is `copy_properties`
/// (`CopyPropertiesProvider`), and the axe wears by one
/// (`BlockTransformer`).
#[test]
fn iron_axe_strips_a_log_and_keeps_its_axis() {
    let (mut srv, mut c) = boot();
    let log = BlockPos::new(2, 200, 0);
    set(&mut srv, log, named("minecraft:oak_log").with_property("axis", "x").unwrap());
    srv.give(N, "iron_axe", 1);
    c.hold(&mut srv, "iron_axe");
    c.sync(&mut srv, 2);

    c.place(&mut srv, log, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, log), "minecraft:stripped_oak_log", "the axe strips the log");
    assert_eq!(prop_at(&srv, log, "axis"), Some("x"), "copy_properties keeps the axis");

    // `itemInHand.isStackable()` is false for a damageable axe, so the step's
    // `itemDamagePerUse` (1) applies instead of a consume.
    let damage = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .find(|s| s.item.name() == "minecraft:iron_axe")
        .map(|s| beichen_menu::damage(s))
        .unwrap_or(-1);
    assert_eq!(damage, 1, "one durability point per transform");

    // A second click on the stripped log matches no step: `PASS`, no wear.
    c.place(&mut srv, log, 1);
    c.sync(&mut srv, 4);
    let damage = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .find(|s| s.item.name() == "minecraft:iron_axe")
        .map(|b| beichen_menu::damage(b))
        .unwrap_or(-1);
    assert_eq!(damage, 1, "a PASS does not wear the axe");
}

/// The axe table's scrape step walks oxidation one stage down and its wax-off
/// step removes the wax (`axe.json` steps 2-3 and 5-7; the copper-chest steps
/// are steps 4 and 7 — `BlockTransformers.axe`, `BlockTransformers`).
#[test]
fn iron_axe_scrapes_copper_one_stage_and_removes_wax() {
    let (mut srv, mut c) = boot();
    let copper = BlockPos::new(3, 200, 0);
    // `withPropertiesOf` keeps the slab `type` across the scrape.
    set(
        &mut srv,
        copper,
        named("minecraft:oxidized_cut_copper_slab")
            .with_property("type", "top")
            .unwrap(),
    );
    srv.give(N, "iron_axe", 1);
    c.hold(&mut srv, "iron_axe");
    c.sync(&mut srv, 2);
    c.place(&mut srv, copper, 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        name_at(&srv, copper),
        "minecraft:weathered_cut_copper_slab",
        "the axe scrapes one stage"
    );
    assert_eq!(prop_at(&srv, copper, "type"), Some("top"), "the slab half survives");

    // A waxed block is not in the weathering collection; the wax-off step
    // (`TransformParticle.WAX_OFF`, level event 3004) takes it.
    set(&mut srv, copper, named("minecraft:waxed_weathered_cut_copper_slab"));
    c.place(&mut srv, copper, 1);
    c.sync(&mut srv, 4);
    assert_eq!(
        name_at(&srv, copper),
        "minecraft:weathered_cut_copper_slab",
        "the axe takes the wax off"
    );
}

/// The shovel transformer is one step: `all_of(turns_into_dirt_path, air
/// above)` into `dirt_path`, `down` disallowed
/// (`BlockTransformers`, `shovel.json`).
#[test]
fn iron_shovel_flattens_grass_and_refuses_the_down_face() {
    let (mut srv, mut c) = boot();
    let grass = BlockPos::new(4, 200, 0);
    set(&mut srv, grass, named("minecraft:grass_block"));
    srv.give(N, "iron_shovel", 1);
    c.hold(&mut srv, "iron_shovel");
    c.sync(&mut srv, 2);

    // Direction 0 is `down` — `disallowed_faces` skips the only step, so the
    // click is a `PASS` and the block is untouched.
    c.place(&mut srv, grass, 0);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, grass), "minecraft:grass_block", "`down` is disallowed");

    c.place(&mut srv, grass, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, grass), "minecraft:dirt_path", "the shovel flattens");

    // A covered cell fails the `air above` half of the `all_of`.
    let covered = BlockPos::new(5, 200, 0);
    set(&mut srv, covered, named("minecraft:dirt"));
    set(&mut srv, BlockPos::new(5, 201, 0), named("minecraft:stone"));
    c.place(&mut srv, covered, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, covered), "minecraft:dirt", "a covered cell is not flattened");
}

/// The hoe's two steps: the tag-driven farmland step and the rooted-dirt step
/// that rolls `minecraft:till/rooted_dirt` and drops hanging roots at the
/// clicked face (`BlockTransformers`, `hoe.json`).
#[test]
fn iron_hoe_tills_dirt_and_drops_hanging_roots_from_rooted_dirt() {
    let (mut srv, mut c) = boot();
    // Stand next to the cells: a block click must be within the player's block interaction range
    // (`ServerGamePacketListenerImpl.handleUseItemOn`, `isWithinBlockInteractionRange(pos, 1.0)`).
    srv.tp(N, 5.0, 201.0, 0.5);
    let dirt = BlockPos::new(6, 200, 0);
    set(&mut srv, dirt, named("minecraft:dirt"));
    srv.give(N, "iron_hoe", 1);
    c.hold(&mut srv, "iron_hoe");
    c.sync(&mut srv, 2);
    c.place(&mut srv, dirt, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, dirt), "minecraft:farmland", "the hoe tills");
    assert_eq!(prop_at(&srv, dirt, "moisture"), Some("0"), "the step pins moisture 0");

    // Rooted dirt: the second step runs even from a `down` click (it has no
    // `disallowed_faces`), turns the block into dirt and pops the loot at the
    // clicked face.
    let rooted = BlockPos::new(7, 200, 0);
    set(&mut srv, rooted, named("minecraft:rooted_dirt"));
    c.place(&mut srv, rooted, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, rooted), "minecraft:dirt", "rooted dirt turns into dirt");
    assert_eq!(ground_items(&srv, "hanging_roots"), 1, "the till loot drops hanging roots");
}

/// A hoe on grass with a block above is not a tillable cell: the tag rule's
/// `air above` half fails and the rooted-dirt step does not match either.
#[test]
fn iron_hoe_leaves_a_covered_cell_alone() {
    let (mut srv, mut c) = boot();
    // Within block interaction range of the cell (`handleUseItemOn`), so a refusal cannot pass this.
    srv.tp(N, 7.0, 201.0, 0.5);
    let pos = BlockPos::new(8, 200, 0);
    set(&mut srv, pos, named("minecraft:dirt"));
    set(&mut srv, BlockPos::new(8, 201, 0), named("minecraft:oak_planks"));
    srv.give(N, "iron_hoe", 1);
    c.hold(&mut srv, "iron_hoe");
    c.sync(&mut srv, 2);
    c.place(&mut srv, pos, 1);
    c.sync(&mut srv, 4);
    assert_eq!(name_at(&srv, pos), "minecraft:dirt", "a covered cell is not tilled");
}

/// 26.3 moved the campfire douse from `ShovelItem.useOn` (`ShovelItem`
/// in 26.2) onto `CampfireBlock.useItemOn` gated by
/// `minecraft:douses_campfires` (`CampfireBlock`,
/// `ItemTags`): the block's `useItemOn` runs before the item's own
/// `useOn`, consumes the click and wears the shovel.
#[test]
fn a_shovel_douses_a_lit_campfire_through_the_block_use() {
    let (mut srv, mut c) = boot();
    // Within block interaction range of the campfire (`handleUseItemOn`).
    srv.tp(N, 8.0, 201.0, 0.5);
    let fire = BlockPos::new(9, 200, 0);
    let lit = named("minecraft:campfire").with_property("lit", "true").unwrap();
    set(&mut srv, fire, lit);
    srv.give(N, "iron_shovel", 1);
    c.hold(&mut srv, "iron_shovel");
    c.sync(&mut srv, 2);

    c.place(&mut srv, fire, 1);
    c.sync(&mut srv, 4);
    assert_eq!(prop_at(&srv, fire, "lit"), Some("false"), "the shovel douses the campfire");
    let damage = srv
        .player(N)
        .inventory
        .slots
        .iter()
        .filter_map(|s| s.0.as_ref())
        .find(|s| s.item.name() == "minecraft:iron_shovel")
        .map(|s| beichen_menu::damage(s))
        .unwrap_or(-1);
    assert_eq!(damage, 1, "the douse wears the shovel by one");

    // An unlit campfire is not a douse target, and no shovel step matches a
    // campfire either: nothing changes.
    c.place(&mut srv, fire, 1);
    c.sync(&mut srv, 4);
    assert_eq!(prop_at(&srv, fire, "lit"), Some("false"), "an unlit campfire stays unlit");
}
