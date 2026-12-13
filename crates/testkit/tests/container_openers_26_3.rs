//! Container opener counters and lid observability (`ContainerOpenersCounter`, 26.3).
//!
//! Chest, barrel and ender chest recount their actual non-spectator openers every five ticks. A
//! player who becomes a spectator therefore disappears from the recount without closing its menu.
//! Shulker boxes intentionally keep vanilla's separate manual `openCount` and have no recount.

use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::items_nbt::{empty_stack, items_from_be, items_to_be};
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::Tag;
use mc_protocol::item::{DataComponentPatch, ItemStack, SoundEvent};
use mc_protocol::packets::play_clientbound_world as wp;

const OPENER: &str = "OpenOne";
const VIEWER: &str = "OpenWatch";
const POS: BlockPos = BlockPos::new(2, 201, 0);

fn boot(block: &str) -> (TestServer, FakeClient, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut opener = FakeClient::connect(&mut srv, OPENER);
    let mut viewer = FakeClient::connect(&mut srv, VIEWER);
    srv.tp(OPENER, 0.5, 201.0, 0.5);
    srv.tp(VIEWER, 5.5, 201.0, 0.5);
    srv.player_mut(OPENER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.player_mut(VIEWER).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.cmd("gamerule spawn_mobs false");
    opener.sync(&mut srv, 6);
    viewer.sync(&mut srv, 2);
    srv.cmd(&format!("setblock 2 201 0 {block}"));
    opener.sync(&mut srv, 2);
    viewer.sync(&mut srv, 2);
    opener.clear_journal();
    viewer.clear_journal();
    (srv, opener, viewer)
}

fn open(srv: &mut TestServer, opener: &mut FakeClient, viewer: &mut FakeClient) {
    opener.place(srv, POS, 1);
    opener.sync_settled(srv, 4);
    viewer.sync(srv, 2);
    assert!(
        srv.player(OPENER).open_menu.is_some(),
        "container menu opened"
    );
    opener.clear_journal();
    viewer.clear_journal();
}

fn count(srv: &TestServer) -> i32 {
    srv.server
        .worlds.chest_open_counts
        .get(&(LevelId::OVERWORLD, POS))
        .copied()
        .unwrap_or(0)
}

fn lid_events(viewer: &FakeClient) -> Vec<(u8, u8)> {
    viewer
        .all::<wp::BlockEvent>()
        .into_iter()
        .filter(|e| e.pos == POS)
        .map(|e| (e.b0, e.b1))
        .collect()
}

fn heard(viewer: &FakeClient, name: &str) -> bool {
    viewer
        .all::<wp::Sound>()
        .iter()
        .any(|s| s.sound == SoundEvent::named(name))
}

fn become_spectator(srv: &mut TestServer, viewer: &mut FakeClient) {
    srv.server
        .set_gamemode(srv.eid(OPENER), beichen_player::GAMEMODE_SPECTATOR);
    viewer.sync(srv, 5);
}

/// `ContainerOpenersCounter.recheckOpeners` excludes spectators and emits the corrected count.
#[test]
fn a_chest_viewer_becoming_spectator_recounts_to_zero() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:chest");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    become_spectator(&mut srv, &mut viewer);
    assert_eq!(count(&srv), 0, "the five-tick recount drops the spectator");
    assert_eq!(
        lid_events(&viewer),
        vec![(1, 0)],
        "the other client sees action 1 / count 0"
    );
    assert!(
        heard(&viewer, "minecraft:block.chest.close"),
        "last-opener close sound"
    );
}

/// `EnderChestBlockEntity` uses the same counter; its `isOwnContainer` is the player's active chest.
#[test]
fn an_ender_chest_viewer_becoming_spectator_recounts_to_zero() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:ender_chest");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    become_spectator(&mut srv, &mut viewer);
    assert_eq!(count(&srv), 0);
    assert_eq!(lid_events(&viewer), vec![(1, 0)]);
    assert!(
        heard(&viewer, "minecraft:block.ender_chest.close"),
        "last-opener close sound"
    );
}

/// A barrel has no action-1 event (`BarrelBlockEntity`): its lid is the `open` block
/// property, and only the 0↔1 edges play sounds.
#[test]
fn a_barrel_viewer_becoming_spectator_recounts_closed_without_action_one() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:barrel");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    become_spectator(&mut srv, &mut viewer);
    assert_eq!(count(&srv), 0);
    assert!(
        lid_events(&viewer).is_empty(),
        "vanilla barrels send no block event"
    );
    assert!(
        heard(&viewer, "minecraft:block.barrel.close"),
        "last-opener close sound"
    );
    let updates: Vec<_> = viewer
        .all::<wp::BlockUpdate>()
        .into_iter()
        .filter(|u| u.pos == POS)
        .collect();
    assert_eq!(
        updates.len(),
        1,
        "one open=false block update reaches the other client"
    );
    assert_eq!(updates[0].state.property("open"), Some("false"));
}

/// The first of two real viewers closing must decrement 2→1, not close the barrel.
#[test]
fn the_first_of_two_barrel_viewers_closing_keeps_the_lid_open() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:barrel");
    open(&mut srv, &mut opener, &mut viewer);
    let mut second = FakeClient::connect(&mut srv, "OpenTwo");
    srv.tp("OpenTwo", 0.5, 201.0, 2.5);
    srv.player_mut("OpenTwo").gamemode = beichen_player::GAMEMODE_SURVIVAL;
    second.sync(&mut srv, 4);
    second.place(&mut srv, POS, 1);
    second.sync_settled(&mut srv, 4);
    assert_eq!(count(&srv), 2, "both non-spectator viewers count");
    viewer.clear_journal();

    opener.close_menu(&mut srv);
    viewer.sync(&mut srv, 2);
    assert_eq!(count(&srv), 1, "one viewer remains");
    assert_eq!(
        srv.server
            .get_block(LevelId::OVERWORLD, POS)
            .property("open"),
        Some("true")
    );
    assert!(
        !heard(&viewer, "minecraft:block.barrel.close"),
        "no close sound on 2→1"
    );
    assert!(
        !heard(&viewer, "minecraft:block.barrel.open"),
        "no repeated open sound on 2→1"
    );

    second.close_menu(&mut srv);
    viewer.sync(&mut srv, 2);
    assert_eq!(count(&srv), 0);
    assert_eq!(
        srv.server
            .get_block(LevelId::OVERWORLD, POS)
            .property("open"),
        Some("false")
    );
    assert!(
        heard(&viewer, "minecraft:block.barrel.close"),
        "close sound on 1→0"
    );
}

/// Replacing the block removes its block entity and therefore its transient opener counter.
#[test]
fn set_block_replacing_a_container_clears_its_opener_counter() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:chest");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    let stone = mc_data::block::Block::from_name("minecraft:stone")
        .unwrap()
        .default_state();
    assert!(
        srv.server
            .set_block(
                LevelId::OVERWORLD,
                POS,
                stone,
                beichen_world::update::flags::UPDATE_ALL
            )
            .is_some()
    );
    assert_eq!(
        count(&srv),
        0,
        "set_block drops the old block entity's counter"
    );
}

/// A same-block property write is not a block-entity replacement and must preserve the counter.
#[test]
fn set_block_changing_only_barrel_open_property_preserves_its_counter() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:barrel");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    let state = srv.server.get_block(LevelId::OVERWORLD, POS);
    let closed = beichen_world::blocks::set(state, "open", "false");
    srv.server.set_block(
        LevelId::OVERWORLD,
        POS,
        closed,
        beichen_world::update::flags::UPDATE_ALL,
    );
    assert_eq!(
        count(&srv),
        1,
        "the barrel block entity survives a property update"
    );
}

/// Shulker boxes do not use `ContainerOpenersCounter` in 26.3. Their manual count deliberately keeps
/// vanilla's spectator-transition behaviour (`ShulkerBoxBlockEntity`).
#[test]
fn shulker_manual_count_keeps_vanilla_spectator_transition_behaviour() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:shulker_box");
    open(&mut srv, &mut opener, &mut viewer);
    fn open_count(srv: &TestServer) -> i32 {
        srv.server
            .overworld()
            .world
            .shulker_box(POS)
            .unwrap()
            .open_count
    }
    assert_eq!(open_count(&srv), 1);
    become_spectator(&mut srv, &mut viewer);
    assert_eq!(open_count(&srv), 1, "no shulker recount exists in vanilla");
    assert!(
        lid_events(&viewer).is_empty(),
        "no periodic shulker block event"
    );
    opener.close_menu(&mut srv);
    viewer.sync(&mut srv, 2);
    assert_eq!(
        open_count(&srv),
        1,
        "spectator stopOpen is also a no-op in vanilla"
    );
}

/// The state of `pos` rebuilt as another block with the same properties (`withPropertiesOf`,
/// `HoneycombItem.useOn`).
fn reblock(srv: &TestServer, pos: BlockPos, name: &str) -> mc_data::block::BlockState {
    beichen_world::blocks::place::with_properties_of(srv.server.get_block(LevelId::OVERWORLD, pos), mc_data::block::Block::from_name(name).unwrap_or_else(|| panic!("{name}")))
}

/// `CopperChestBlock.shouldChangedStateKeepBlockEntity` (`CopperChestBlock` with
/// `LevelChunk`): waxing a copper chest keeps its block entity, so an open menu's
/// opener counter survives the state change. The eventual close is a real 1→0 edge — close sound,
/// `CONTAINER_CLOSE` and a count 0 lid event — not a decrement from zero that wraps to 255.
#[test]
fn waxing_an_open_copper_chest_keeps_its_counter_and_close_edge() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:copper_chest");
    put_stack(&mut srv, POS, stack("minecraft:diamond", 5));
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    let waxed = reblock(&srv, POS, "minecraft:waxed_copper_chest");
    assert!(
        srv.server.set_block(LevelId::OVERWORLD, POS, waxed, beichen_world::update::flags::UPDATE_ALL).is_some(),
        "waxing the chest writes the waxed state"
    );
    assert_eq!(count(&srv), 1, "the waxed copper chest keeps its block entity and opener counter");
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "waxing an open chest keeps its contents");
    assert!(srv.player(OPENER).open_menu.is_some(), "the open menu outlives the wax (`menus::still_valid` accepts any chest)");

    viewer.clear_journal();
    opener.close_menu(&mut srv);
    viewer.sync(&mut srv, 6);
    let lids = lid_events(&viewer);
    assert!(lids.contains(&(1, 0)), "the close is a 1→0 edge with count 0, got {lids:?}");
    assert!(lids.iter().all(|(b0, b1)| *b0 != 1 || *b1 != 255), "the close never broadcasts a wrapped count 255, got {lids:?}");
    assert!(heard(&viewer, "minecraft:block.copper_chest.close"), "the 1→0 close sound plays");
    assert_eq!(count(&srv), 0);
}

/// `Container.stillValidBlockEntity` (`Container`) is the *same block-entity object*:
/// a chest replaced by a trapped chest creates a fresh block entity, so `ServerPlayer.tick` closes
/// the old menu on its next `stillValid` pass (`ServerPlayer`) and the stale menu's
/// close never decrements the replacement.
#[test]
fn a_chest_replaced_by_a_trapped_chest_closes_the_old_menu() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:chest");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    let trapped = reblock(&srv, POS, "minecraft:trapped_chest");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, trapped, beichen_world::update::flags::UPDATE_ALL).is_some());
    assert_eq!(count(&srv), 0, "the replaced block entity's opener counter is gone");

    viewer.clear_journal();
    opener.sync(&mut srv, 2);
    assert!(srv.player(OPENER).open_menu.is_none(), "the replaced block entity invalidates the old menu");
    assert_eq!(lid_events(&viewer), Vec::new(), "the stale menu's close sends no lid count");
    assert!(!heard(&viewer, "minecraft:block.chest.close"), "and plays no close sound");
    assert_eq!(count(&srv), 0, "the stale menu never touches the replacement's counter");
}

/// One stack for a container slot (`ContainerHelper.saveAllItems` shape).
fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).unwrap_or_else(|| panic!("{name}")), count, patch: DataComponentPatch::default() }
}

/// Seed slot 0 of the container's block entity (`ContainerHelper.loadAllItems`/`saveAllItems`).
fn put_stack(srv: &mut TestServer, pos: BlockPos, stack: ItemStack) {
    let world = &mut srv.server.overworld_mut().world;
    let mut be = world.block_entity(pos).cloned().expect("container block entity");
    be.insert("Items", Tag::List(items_to_be(&[stack])));
    world.set_block_entity(pos, be);
}

/// Slot 0 of the container's block entity.
fn slot0(srv: &TestServer, pos: BlockPos) -> ItemStack {
    let be = srv.server.overworld().world.block_entity(pos).expect("container block entity");
    items_from_be(be, 27).into_iter().next().unwrap_or_else(empty_stack)
}

/// Drive `BlockState.randomTick` at `pos` until the block name changes; returns the new name.
fn oxidise_one_stage(srv: &mut TestServer, pos: BlockPos) -> String {
    let level = srv.server.overworld().id;
    let before = srv.server.get_block(level, pos).block().name().to_string();
    for _ in 0..4_000 {
        let state = srv.server.get_block(level, pos);
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
        let now = srv.server.get_block(level, pos).block().name().to_string();
        if now != before {
            return now;
        }
    }
    panic!("no oxidation in 4000 random ticks at {pos:?}");
}

/// Copper chests keep their block entity — and therefore their `Items` — across waxing and
/// oxidation (`CopperChestBlock.shouldChangedStateKeepBlockEntity`, `CopperChestBlock`;
/// `LevelChunk.setBlockState`'s block-entity half, `LevelChunk`), with and without an
/// open menu. A removed block entity would silently empty the chest.
#[test]
fn waxing_and_oxidising_a_copper_chest_keep_its_contents() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:copper_chest");
    put_stack(&mut srv, POS, stack("minecraft:diamond", 5));

    // No menu open: wax, unwax, then oxidise one stage; the stack survives every write.
    let waxed = reblock(&srv, POS, "minecraft:waxed_copper_chest");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, waxed, beichen_world::update::flags::UPDATE_ALL).is_some());
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "waxing keeps the chest contents");
    let unwaxed = reblock(&srv, POS, "minecraft:copper_chest");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, unwaxed, beichen_world::update::flags::UPDATE_ALL).is_some());
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "unwaxing keeps the chest contents");
    assert_eq!(oxidise_one_stage(&mut srv, POS), "minecraft:exposed_copper_chest", "the chest oxidises one stage");
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "oxidation keeps the chest contents");

    // With an open menu: the waxed state keeps the block entity the menu's container reads from.
    let fresh = reblock(&srv, POS, "minecraft:copper_chest");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, fresh, beichen_world::update::flags::UPDATE_ALL).is_some());
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "the menu opens against the live block entity");
    let waxed = reblock(&srv, POS, "minecraft:waxed_copper_chest");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, waxed, beichen_world::update::flags::UPDATE_ALL).is_some());
    assert_eq!(slot0(&srv, POS), stack("minecraft:diamond", 5), "waxing an open chest keeps its contents");
    assert!(srv.player(OPENER).open_menu.is_some(), "the open menu survives the wax");
}

/// `ShulkerBoxBlockEntity.openCount` of the box at [`POS`].
fn shulker_open_count(srv: &TestServer) -> i32 {
    srv.server
        .overworld()
        .world
        .shulker_box(POS)
        .expect("shulker box block entity")
        .open_count
}

/// Replace the block under a live menu without ticking in between: `air`, then the same block
/// again. `still_valid` only checks the block kind, so the menu survives, while the block entity —
/// and with it vanilla's `ContainerOpenersCounter` — is a fresh one
/// (`LevelChunk.setBlockState`'s block-entity half, `LevelChunk`).
fn replace_container_under_menu(srv: &mut TestServer, pos: BlockPos, block: &str) {
    use beichen_world::update::flags;
    let air = mc_data::block::Block::from_name("minecraft:air")
        .expect("air")
        .default_state();
    let state = srv.server.get_block(LevelId::OVERWORLD, pos);
    assert!(
        srv.server.set_block(LevelId::OVERWORLD, pos, air, flags::UPDATE_ALL).is_some(),
        "the first half of the swap removes {block}"
    );
    let again = beichen_world::blocks::place::with_properties_of(
        state,
        mc_data::block::Block::from_name(block).unwrap_or_else(|| panic!("{block}")),
    );
    assert!(
        srv.server.set_block(LevelId::OVERWORLD, pos, again, flags::UPDATE_ALL).is_some(),
        "the second half of the swap reinstates {block}"
    );
}

/// `TrappedChestBlock.ownSignal` reads the opener count of *this* block entity
/// (`TrappedChestBlock` → `ChestBlockEntity.getOpenCount`,
/// `ChestBlockEntity`), and opening a double chest runs `startOpen` on both halves
/// (`CompoundContainer`). The half the menu did not name as its first cell must
/// therefore emit the same count.
#[test]
fn a_double_trapped_chest_powers_both_halves() {
    const RIGHT: BlockPos = BlockPos::new(3, 201, 0);
    let (mut srv, mut opener, mut viewer) = boot("minecraft:air");
    srv.cmd("setblock 2 201 0 minecraft:trapped_chest[facing=north,type=left]");
    srv.cmd("setblock 3 201 0 minecraft:trapped_chest[facing=north,type=right]");
    opener.sync(&mut srv, 2);
    viewer.sync(&mut srv, 2);
    opener.place(&mut srv, POS, 1);
    opener.sync_settled(&mut srv, 4);
    let menu = srv.player(OPENER).open_menu.clone().expect("the double chest menu opens");
    assert!(
        matches!(menu.kind, beichen_server::menu::MenuKind::Chest { pos, pos2: Some(_), .. } if pos == POS),
        "the menu names both halves, got {:?}",
        menu.kind
    );
    assert_eq!(count(&srv), 1, "the menu's first cell carries the count");
    let ctx = srv.server.level_ctx(LevelId::OVERWORLD);
    assert_eq!(
        beichen_world::LevelAccess::chest_open_count(&ctx, RIGHT),
        1,
        "`ChestBlockEntity.getOpenCount` reads the partner half's own counter"
    );
    assert_eq!(
        beichen_world::blocks::redstone::signal(&ctx, RIGHT, beichen_world::blocks::dir::UP),
        1,
        "the partner half of a double trapped chest emits 1"
    );
}

/// A close against a counter that is already zero must not fire `onClose`. Vanilla guards
/// `decrementOpeners` behind `!blockEntity.remove` (`ChestBlockEntity`,
/// `BarrelBlockEntity`, `EnderChestBlockEntity`), so the block entity a
/// menu outlived is never decremented: no close sound, no `CONTAINER_CLOSE`, and no barrel
/// `open=false` write. The count event `openerCountChanged` still goes out
/// (`ContainerOpenersCounter`).
#[test]
fn a_close_against_a_zero_counter_plays_no_close_edge() {
    for (block, close_sound) in [
        ("minecraft:chest", "minecraft:block.chest.close"),
        ("minecraft:ender_chest", "minecraft:block.ender_chest.close"),
        ("minecraft:barrel", "minecraft:block.barrel.close"),
    ] {
        let (mut srv, mut opener, mut viewer) = boot(block);
        open(&mut srv, &mut opener, &mut viewer);
        assert_eq!(count(&srv), 1, "{block}: one opener before the swap");
        replace_container_under_menu(&mut srv, POS, block);
        assert_eq!(count(&srv), 0, "{block}: the fresh block entity starts at zero openers");
        viewer.clear_journal();
        opener.close_menu(&mut srv);
        viewer.sync(&mut srv, 2);
        assert!(
            !heard(&viewer, close_sound),
            "{block}: a 0→0 close plays no close sound, journal {:?}",
            viewer.all::<wp::Sound>().iter().map(|s| s.sound.clone()).collect::<Vec<_>>()
        );
        let lids = lid_events(&viewer);
        assert!(
            lids.is_empty(),
            "{block}: a close that starts at zero sends no count event (vanilla never reaches \
             decrementOpeners, ChestBlockEntity), got {lids:?}"
        );
        assert_eq!(count(&srv), 0, "{block}: the counter never goes negative");
    }
}

/// The block-entity write funnel is `LevelAccess::set_block` (`LevelChunk.setBlockState`,
/// `LevelChunk`): a fluid, piston or falling-block write replaces the container's
/// block entity without passing `Server::set_block`, and the replacement must take the transient
/// opener counter, its recorded lid audience and its pending recount with it. Otherwise the next
/// container at the cell inherits them: its first open sees `previous == 1`, so it plays no open
/// edge for the clients whose lid is shut.
#[test]
fn a_world_write_that_replaces_a_container_forgets_its_opener_counter() {
    use beichen_world::update::flags;
    let (mut srv, mut opener, mut viewer) = boot("minecraft:chest");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);
    let stone = mc_data::block::Block::from_name("minecraft:stone")
        .expect("stone")
        .default_state();
    // The piston/fluid funnel: the world crate holds a `LevelCtx` and writes through it.
    assert!(
        beichen_world::LevelAccess::set_block(&mut srv.server.level_ctx(LevelId::OVERWORLD), POS, stone, flags::UPDATE_ALL)
            .is_some(),
        "the world write replaces the chest"
    );
    assert_eq!(count(&srv), 0, "the replaced block entity's opener counter is gone");
    let chest = mc_data::block::Block::from_name("minecraft:chest")
        .expect("chest")
        .default_state();
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, chest, flags::UPDATE_ALL).is_some());
    viewer.clear_journal();
    viewer.place(&mut srv, POS, 1);
    viewer.sync_settled(&mut srv, 4);
    assert_eq!(count(&srv), 1, "only the new opener counts");
    assert!(
        heard(&viewer, "minecraft:block.chest.open"),
        "the fresh chest posts its own 0→1 open sound"
    );
    assert!(
        lid_events(&viewer).contains(&(1, 1)),
        "the fresh chest broadcasts its own 0→1 count, got {:?}",
        lid_events(&viewer)
    );
}

/// `ShulkerBoxMenu.stillValid` is `Container.stillValidBlockEntity` (`Container`):
/// recolouring the box replaces its block entity, so the menu closes instead of binding to the
/// replacement, and the old close never drives the fresh box's `openCount` to `-1`/`255`.
#[test]
fn replacing_an_open_shulker_box_closes_the_old_menu() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:shulker_box");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(shulker_open_count(&srv), 1);
    let red = reblock(&srv, POS, "minecraft:red_shulker_box");
    assert!(srv.server.set_block(LevelId::OVERWORLD, POS, red, beichen_world::update::flags::UPDATE_ALL).is_some());
    assert_eq!(shulker_open_count(&srv), 0, "the replacement block entity starts closed");

    viewer.clear_journal();
    opener.sync(&mut srv, 2);
    assert!(srv.player(OPENER).open_menu.is_none(), "the recolour closes the old menu");
    assert_eq!(shulker_open_count(&srv), 0, "the stale close is never applied to the fresh box");
    let lids = lid_events(&viewer);
    assert!(lids.iter().all(|(_, b1)| *b1 != 255), "the count never wraps to 255, got {lids:?}");
    assert!(lids.is_empty(), "no lid count reaches the client, got {lids:?}");
    assert!(
        !heard(&viewer, "minecraft:block.shulker_box.close"),
        "a box that never opened plays no close sound"
    );

    // The next opener must see a clean 0→1: count 1, one lid event, the open sound.
    viewer.clear_journal();
    viewer.place(&mut srv, POS, 1);
    viewer.sync_settled(&mut srv, 4);
    assert_eq!(shulker_open_count(&srv), 1, "the next open starts from zero, not from -1");
    assert_eq!(lid_events(&viewer), vec![(1, 1)], "one clean 0→1 lid event");
    assert!(heard(&viewer, "minecraft:block.shulker_box.open"), "the open sound plays");
}

/// A stale menu — opened against a block entity that a later write replaced — must never drive the
/// replacement's `ContainerOpenersCounter`. Vanilla never reaches `stopOpen` on the removed entity
/// (`!blockEntity.remove`, `ChestBlockEntity`) and closes the old menu at the next
/// `stillValidBlockEntity` pass (`Container`).
#[test]
fn a_stale_close_never_decrements_the_replacement() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:chest");
    open(&mut srv, &mut opener, &mut viewer);
    let old_menu = srv.player(OPENER).open_menu.clone().expect("the first menu");
    assert_eq!(count(&srv), 1);

    replace_container_under_menu(&mut srv, POS, "minecraft:chest");
    assert_eq!(count(&srv), 0, "the replacement starts at zero openers");

    viewer.place(&mut srv, POS, 1);
    viewer.sync_settled(&mut srv, 4);
    assert_eq!(count(&srv), 1, "the new viewer owns the replacement");
    viewer.clear_journal();

    let opener_eid = srv.eid(OPENER);
    beichen_server::gameplay::containers::on_menu_closed(&mut srv.server, opener_eid, &old_menu);
    viewer.sync(&mut srv, 2);
    assert_eq!(count(&srv), 1, "the stale close leaves the replacement's counter alone");
    assert!(
        lid_events(&viewer).is_empty(),
        "the stale close sends no lid count, got {:?}",
        lid_events(&viewer)
    );
    assert!(!heard(&viewer, "minecraft:block.chest.close"), "and no close sound");
}

/// The guest `world.set-block` write (`plugins/api/world.rs`) is a direct `World::set_block`, not
/// the `LevelCtx` funnel, but it replaces the block entity all the same: the replacement must not
/// inherit the old barrel's opener count, or its first open skips the `open=true` edge and sound.
#[test]
fn a_guest_set_block_replacement_forgets_the_opener_counter() {
    use beichen_server::plugins::api::Api;
    use beichen_server::plugins::ctx::PluginState;
    let (mut srv, mut opener, mut viewer) = boot("minecraft:barrel");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);

    let store = srv.server.core.config.world_dir.join("testkit");
    let mut plugin = PluginState::load(store, srv.server.core.config.rng_seed);
    let air = mc_data::block::Block::from_name("minecraft:air").expect("air").default_state();
    let barrel = mc_data::block::Block::from_name("minecraft:barrel").expect("barrel").default_state();
    {
        let mut api = Api::new(&mut srv.server, &mut plugin, "testkit");
        assert!(api.set_block("minecraft:overworld", POS, air), "the guest clears the barrel");
        assert!(api.set_block("minecraft:overworld", POS, barrel), "the guest places a new barrel");
    }
    assert_eq!(count(&srv), 0, "the guest write forgot the old block entity's counter");

    viewer.clear_journal();
    viewer.place(&mut srv, POS, 1);
    viewer.sync_settled(&mut srv, 4);
    assert_eq!(count(&srv), 1, "the new barrel counts its own opener");
    assert!(
        srv.server.get_block(LevelId::OVERWORLD, POS).property("open") == Some("true"),
        "the replacement's first open writes open=true"
    );
    assert!(heard(&viewer, "minecraft:block.barrel.open"), "and plays the open sound");
}

#[test]
fn direct_world_replacement_forgets_counter_even_when_step_on_skips_level_ctx() {
    let (mut srv, mut opener, mut viewer) = boot("minecraft:barrel");
    open(&mut srv, &mut opener, &mut viewer);
    assert_eq!(count(&srv), 1);

    // Replace the barrel directly via `World::set_block` (bypassing `LevelCtx::set_block`).
    let air = mc_data::block::Block::from_name("minecraft:air").expect("air").default_state();
    let barrel = mc_data::block::Block::from_name("minecraft:barrel").expect("barrel").default_state();
    assert!(srv.server.level_mut(LevelId::OVERWORLD).world.set_block(POS, air));
    assert!(srv.server.level_mut(LevelId::OVERWORLD).world.set_block(POS, barrel));
    assert!(
        srv.server.level(LevelId::OVERWORLD).world.has_replaced_block_entities(),
        "direct World::set_block records the replaced block entity"
    );

    // Player tick over ordinary terrain skips `level_ctx` in `tick_step_on`,
    // and the normal server tick + container ops still drain replaced counters cleanly.
    let opener_eid = srv.eid(OPENER);
    srv.player_mut(OPENER).on_ground = true;
    beichen_server::gameplay::health::tick_player(&mut srv.server, opener_eid);
    srv.tick();
    assert!(
        !srv.server.level(LevelId::OVERWORLD).world.has_replaced_block_entities(),
        "server level tick drains replaced block entities"
    );
    assert_eq!(count(&srv), 0, "the old barrel's opener counter was forgotten");

    viewer.clear_journal();
    viewer.place(&mut srv, POS, 1);
    viewer.sync_settled(&mut srv, 4);
    assert_eq!(count(&srv), 1);
    assert_eq!(
        srv.server.get_block(LevelId::OVERWORLD, POS).property("open"),
        Some("true")
    );
    assert!(heard(&viewer, "minecraft:block.barrel.open"));
}
