//! Analog outputs read by a comparator at `(5,201,5)` facing west.
//! - `SculkSensorBlock.getAnalogOutputSignal` (`SculkSensorBlock`): the last vibration frequency
//!   while the sensor is ACTIVE. A `BLOCK_PLACE` has frequency 13 (`VibrationSystem`).
//! - `LecternBlock.getAnalogOutputSignal` (`LecternBlock`) → `LecternBlockEntity.getRedstoneSignal`
//!   (`LecternBlockEntity`): `floor(page / (pages - 1) * 14) + 1` with a book in.

use beichen_server::level::LevelId;
use beichen_testkit::TestServer;
use beichen_world::game_event::{GameEvent, GameEventCtx};
use beichen_world::LevelAccess as _;
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_protocol::item::{DataComponent, Filterable, ItemStack, WrittenBookContent};
use mc_protocol::text::Text;

const COMPARATOR: BlockPos = BlockPos::new(5, 201, 5);
const SENSOR: BlockPos = BlockPos::new(4, 201, 5);
const LECTERN: BlockPos = BlockPos::new(4, 201, 5);

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 5 201 5 minecraft:comparator[facing=west,mode=compare,powered=false]");
    srv.tick_n(2);
    srv
}

fn output(srv: &TestServer) -> i32 {
    output_of(&srv.server)
}

fn output_of(s: &beichen_server::server::Server) -> i32 {
    s.overworld()
        .world
        .block_entity(COMPARATOR)
        .and_then(|t| t.get_int("OutputSignal"))
        .unwrap_or(0)
}

/// A written book with `pages` pages (`WrittenBookContent`, the `written_book_content` component).
fn book(pages: usize) -> ItemStack {
    let mut stack = ItemStack { item: mc_data::item::Item::from_name("minecraft:written_book").expect("book"), count: 1, patch: Default::default() };
    let pages = (0..pages).map(|i| Filterable { raw: Text::literal(format!("page {i}")), filtered: None }).collect();
    stack.patch.set_named(
        "written_book_content",
        DataComponent::WrittenBookContent(WrittenBookContent {
            title: Filterable { raw: "T".into(), filtered: None },
            author: "analog".into(),
            generation: 0,
            pages,
            resolved: false,
        }),
    );
    stack
}

#[test]
fn a_sculk_sensor_reads_the_frequency_of_the_vibration_it_just_felt() {
    let mut srv = boot();
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        let sensor = Block::from_name("minecraft:sculk_sensor").expect("sensor").default_state();
        ctx.set_block(SENSOR, sensor, beichen_world::update::flags::UPDATE_ALL);
    }
    srv.tick_n(2);
    assert_eq!(output(&srv), 0, "an idle sensor reads 0 (not ACTIVE)");
    {
        // A block placed 4 cells from the sensor is a BLOCK_PLACE vibration (frequency 13).
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        ctx.game_event_at(GameEvent::BLOCK_PLACE, BlockPos::new(4, 201, 9), GameEventCtx::default());
    }
    srv.tick_until("the sensor reads the frequency", 40, |s| output_of(s) == 13);
    assert_eq!(output(&srv), 13, "BLOCK_PLACE is frequency 13 (VibrationSystem)");
}

#[test]
fn a_lectern_reads_its_page_progress_over_a_three_page_book() {
    let mut srv = boot();
    srv.cmd("setblock 4 201 5 minecraft:lectern[facing=east,has_book=true,powered=false]");
    srv.tick_n(2);
    {
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        world.ensure_lectern(LECTERN);
        if let Some(l) = world.lectern_mut(LECTERN) {
            l.set_book(book(3));
            l.set_page(0);
        }
    }
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        beichen_world::behavior::block_entity_changed(&mut ctx, LECTERN);
    }
    srv.tick_n(4);
    assert_eq!(output(&srv), 1, "page 0 of 3: floor(0) + 1 (book in), LecternBlockEntity");

    {
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        if let Some(l) = world.lectern_mut(LECTERN) {
            l.set_page(1);
        }
    }
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        beichen_world::behavior::block_entity_changed(&mut ctx, LECTERN);
    }
    srv.tick_n(4);
    assert_eq!(output(&srv), 8, "page 1 of 3: floor(0.5 * 14) + 1 = 8");

    {
        let world = &mut srv.server.level_mut(LevelId::OVERWORLD).world;
        if let Some(l) = world.lectern_mut(LECTERN) {
            l.set_page(2);
        }
    }
    {
        let mut ctx = srv.server.level_ctx(LevelId::OVERWORLD);
        beichen_world::behavior::block_entity_changed(&mut ctx, LECTERN);
    }
    srv.tick_n(4);
    assert_eq!(output(&srv), 15, "the last page reads full: floor(14) + 1 = 15");
}
