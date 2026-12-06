//! `AbstractFurnaceBlockEntity.setItem` (`AbstractFurnaceBlockEntity`) sets
//! `cookingTotalTime` from the recipe when the input slot changes, and `serverTick` finishes the
//! cook when `cookingTimer >= cookingTotalTime`. A write that skips `setItem` leaves
//! the total at 0, so the first tick finishes the cook. These tests pin the first output to the
//! recipe's own time, through the paths a player or a hopper uses.
//!
//! Times: a furnace takes `cookingtime` 200 (`iron_ingot_from_smelting_raw_iron`). A blast furnace
//! and a smoker take the same 200 at `speed_default` 2.0 (`context_float_provider/cooking/speed_default`,
//! `fast_cooking`), so 100 ticks. The hopper case is measured from the tick the raw iron lands.

use beichen_testkit::TestServer;
use mc_data::math::BlockPos;
use beichen_server::plugins::api::region_jobs::RegionOp;

const FURNACE: BlockPos = BlockPos { x: 2, y: 201, z: 0 };

fn boot() -> TestServer {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv
}

fn at(p: BlockPos) -> String {
    format!("{} {} {}", p.x, p.y, p.z)
}

/// Clear `pos`, place `block`, load `input` into slot 0 and two coal into slot 1 through the
/// `item replace` command, and return the tick (counted from the load) on which slot 2 first holds output.
fn ticks_to_first_output(srv: &mut TestServer, pos: BlockPos, block: &str, input: &str, input_count: i32) -> u32 {
    srv.cmd(&format!("setblock {} minecraft:air", at(pos)));
    srv.cmd(&format!("setblock {} {block}", at(pos)));
    srv.cmd(&format!("item replace block {} container.0 with {input} {input_count}", at(pos)));
    srv.cmd(&format!("item replace block {} container.1 with minecraft:coal 2", at(pos)));
    for t in 1..=400u32 {
        srv.tick();
        let f = srv.server.overworld().world.furnace(pos).expect("the furnace entry");
        if !f.items[2].is_empty() {
            return t;
        }
    }
    panic!("no output after 400 ticks");
}

#[test]
fn furnace_first_ingot_at_exactly_200_ticks() {
    let mut srv = boot();
    let t = ticks_to_first_output(&mut srv, FURNACE, "minecraft:furnace[facing=north]", "minecraft:raw_iron", 3);
    assert_eq!(t, 200, "the first ingot must appear on tick 200 (the recipe's cookingtime), not {t}");
}

#[test]
fn blast_furnace_first_ingot_at_exactly_100_ticks() {
    let mut srv = boot();
    let t = ticks_to_first_output(&mut srv, FURNACE, "minecraft:blast_furnace[facing=north]", "minecraft:raw_iron", 3);
    assert_eq!(t, 100, "blasting raw iron: 200 at speed 2.0 is 100 ticks, not {t}");
}

#[test]
fn smoker_first_food_at_exactly_100_ticks() {
    let mut srv = boot();
    let t = ticks_to_first_output(&mut srv, FURNACE, "minecraft:smoker[facing=north]", "minecraft:porkchop", 3);
    assert_eq!(t, 100, "smoking porkchop: 200 at speed 2.0 is 100 ticks, not {t}");
}

/// A chest of raw iron feeds a hopper that points down into the furnace. The hopper's insert is another
/// write path into the furnace (`Kind::Furnace` in `gameplay/hopper.rs`). A hopper above the furnace is the
/// UP face, which exposes only the input slot (`AbstractFurnaceBlockEntity.SLOTS_FOR_UP`), so the fuel
/// goes in by command and the hopper carries only the raw iron.
#[test]
fn hopper_fed_furnace_cooks_for_200_ticks() {
    let mut srv = boot();
    let chest = BlockPos { x: 2, y: 203, z: 0 };
    let hopper = BlockPos { x: 2, y: 202, z: 0 };
    srv.cmd(&format!("setblock {} minecraft:furnace[facing=north]", at(FURNACE)));
    srv.cmd(&format!("item replace block {} container.1 with minecraft:coal 2", at(FURNACE)));
    srv.cmd(&format!("setblock {} minecraft:hopper[facing=down]", at(hopper)));
    srv.cmd(&format!("setblock {} minecraft:chest[facing=north]", at(chest)));
    srv.cmd(&format!("item replace block {} container.0 with minecraft:raw_iron 3", at(chest)));
    // The hopper inserts during the game tick the furnace also ticks, so the furnace may count the landing tick
    // itself: count the ticks that advance the cook, from the first tick the timer reads 1 to the output.
    let mut first_advance = None;
    for t in 1..=600u32 {
        srv.tick();
        let f = srv.server.overworld().world.furnace(FURNACE).expect("the furnace entry");
        if first_advance.is_none() && f.cooking_timer == 1 {
            first_advance = Some(t);
        }
        if let Some(start) = first_advance {
            if !f.items[2].is_empty() {
                let counted = t - start + 1;
                assert_eq!(counted, 200, "the hopper-fed cook must advance 200 times (landed at tick {start}, output at {t}), not {counted}");
                return;
            }
        }
    }
    panic!("the hopper never delivered a finished ingot (first advance at {first_advance:?})");
}

/// WorldEdit undo writes a changed block's saved block entity back (`region_jobs/job.rs`, `Kind::Restore`).
/// A ticking furnace's saved compound lags its live items, so the capture must read the live contents
/// (`World::live_block_entity`), and the restore must reload the furnace it puts back.
#[test]
fn undo_puts_back_a_ticking_furnaces_live_items() {
    let mut srv = boot();
    srv.cmd(&format!("setblock {} minecraft:furnace[facing=north]", at(FURNACE)));
    srv.cmd(&format!("item replace block {} container.0 with minecraft:raw_iron 3", at(FURNACE)));
    // The live furnace holds 64 raw iron now (a cook tick's view); the saved compound still says 3.
    srv.server.overworld_mut().world.furnace_mut(FURNACE).expect("the furnace entry").items[0].count = 64;
    let mut state = beichen_server::plugins::PluginState::load(std::env::temp_dir().join("furnace-undo-test"), Some(7));
    let owner = uuid::Uuid::from_u128(7);
    let stone = mc_data::block::Block::from_name("minecraft:stone").expect("stone").default_state();
    submit(&mut srv, &mut state, owner, RegionOp::SetBlocks(vec![(FURNACE, stone)]));
    srv.tick_n(3);
    assert_eq!(srv.block_name(FURNACE), "minecraft:stone", "the edit replaced the furnace");
    submit(&mut srv, &mut state, owner, RegionOp::Undo);
    srv.tick_n(3);
    assert_eq!(srv.block_name(FURNACE), "minecraft:furnace", "undo put the furnace back");
    let f = srv.server.overworld().world.furnace(FURNACE).expect("the furnace entry");
    assert_eq!(f.items[0].count, 64, "undo restores the live items (64), not the saved compound's (3)");
}

fn submit(srv: &mut beichen_testkit::TestServer, state: &mut beichen_server::plugins::PluginState, owner: uuid::Uuid, op: RegionOp) {
    let mut api = beichen_server::plugins::api::Api::new(&mut srv.server, state, "furnace-cook-time-test");
    api.region_submit(owner, "minecraft:overworld", op).expect("the region job queues");
}
