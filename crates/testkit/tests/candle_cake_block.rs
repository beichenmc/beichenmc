//! `CandleCakeBlock` (`CandleCakeBlock`) — the candle-on-cake block.
//!
//! Covers:
//!   - `useItemOn` (`CandleCakeBlock`): flint and steel / fire
//!     charge PASS ( — the item's `useOn` lights the cake candle);
//!     an empty hand on the candle half (`candleHit`, hit y
//!     fraction > 0.5) extinguishes a lit cake
//!     (`AbstractCandleBlock.extinguish`).
//!   - `useWithoutItem` → `CakeBlock.eat`
//!     (`CakeBlock`) with `CAKE.defaultBlockState()`: the
//!     first bite rewrites the cell as `cake[bites=1]` and
//!     `dropResources(state, …)` drops the candle (the candle-cake loot
//!     table is the candle alone — the cake is consumed).
//!   - `canSurvive` (`below.isSolid()`) and the `updateShape`
//!     DOWN pop — unlike the floating plain candle.
//!   - `getCloneItemStack` picks a plain cake.

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::{BlockPos, Vec3};
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "CakeCandleBot";
/// The candle cake cell (the platform's stone is its solid support).
const CELL: BlockPos = BlockPos::new(4, 201, 0);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:candle_cake",
        CELL.x, CELL.y, CELL.z
    ));
    assert!(!out.contains("Failed"), "setblock candle_cake: {out}");
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn sounds(c: &FakeClient, name: &str) -> usize {
    c.all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named(name))
        .count()
}

/// Count the `name` item entities on the ground (break_drops.rs pattern).
fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

/// `use_item_on` with an explicit hit cursor — `c.place` always sends
/// cursor y 0.0 (the cake half) and the candle half needs y > 0.5
/// (`candleHit`, `CandleCakeBlock`).
fn place_with_cursor(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos, cursor_y: f64) {
    // The vanilla click: a sequenced `UseItemOn`, answered by the block-change ack
    // the server sends from its connection tick, after the click is applied and its
    // sound queued (`ServerGamePacketListenerImpl.ackBlockChangesUpTo`).
    // Waiting for that ack, not a fixed tick count: the click crosses the socket and
    // under load it is dispatched on the third tick, past a two-tick sync.
    c.place_at(srv, pos, 1, Vec3 { x: 0.5, y: cursor_y, z: 0.5 });
}

/// Light the cake's candle with the held flint and steel (the
/// `CandleCakeBlock.useItemOn` PASS → `FlintAndSteelItem.useOn`).
fn light(srv: &mut TestServer, c: &mut FakeClient) {
    srv.give(N, "flint_and_steel", 1);
    c.hold(srv, "flint_and_steel");
    c.sync(srv, 2);
    c.place(srv, CELL, 1);
    c.sync(srv, 2);
    srv.cmd(&format!("clear {N}"));
    c.sync(srv, 2);
}

#[test]
fn candle_half_extinguishes_and_cake_half_eats() {
    let (mut srv, mut c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);

    // Flint and steel lights the candle without eating ( PASS).
    light(&mut srv, &mut c);
    assert_eq!(state_at(&srv, CELL).property("lit"), Some("true"), "flint and steel lights");
    assert_eq!(
        state_at(&srv, CELL).block().name(),
        "minecraft:candle_cake",
        "the PASS arm never eats"
    );

    // Empty hand on the candle half (`cursor.y > 0.5`) + LIT →
    // `extinguish` (`AbstractCandleBlock`).
    place_with_cursor(&mut srv, &mut c, CELL, 0.75);
    assert_eq!(state_at(&srv, CELL).property("lit"), Some("false"), "candle half extinguishes");
    assert_eq!(state_at(&srv, CELL).block().name(), "minecraft:candle_cake", "still a candle cake");
    assert_eq!(sounds(&c, "minecraft:block.candle.extinguish"), 1, "extinguish sound");

    // `CandleCakeBlock.useWithoutItem`: the cake half (or any
    // non-extinguish click) eats — `CakeBlock.eat` with the plain CAKE
    // state rewrites the cell as `cake[bites=1]` and `dropResources` of
    // the candle-cake state drops its candle.
    light(&mut srv, &mut c);
    assert_eq!(state_at(&srv, CELL).property("lit"), Some("true"), "relit");
    srv.player_mut(N).food_data.food_level = 10;
    let food0 = srv.player(N).food_data.food_level;
    let candles0 = count_drops(&srv, "minecraft:candle");
    c.place(&mut srv, CELL, 1); // cursor y 0.0 — the cake half
    c.sync(&mut srv, 4);

    let after = state_at(&srv, CELL);
    assert_eq!(after.block().name(), "minecraft:cake", "first bite rewrites to a plain cake");
    assert_eq!(after.property("bites"), Some("1"), "the bite ladder restarts at 0");
    assert_eq!(srv.player(N).food_data.food_level, food0 + 2, "`foodData.eat(2, 0.1F)`");
    assert_eq!(count_drops(&srv, "minecraft:candle") - candles0, 1, "the candle drops");
}

#[test]
fn support_break_pops_the_candle_cake() {
    let (mut srv, _c) = boot();

    // `CandleCakeBlock.updateShape` (`CandleCakeBlock`):
    // DOWN + `!canSurvive` (`below.isSolid()`) → AIR — unlike
    // the floating plain candle.
    srv.cmd(&format!("setblock {} {} {} minecraft:air", CELL.x, CELL.y - 1, CELL.z));
    srv.tick_n(2);
    assert_eq!(state_at(&srv, CELL).block().name(), "minecraft:air", "unsupported candle cake pops");
}

#[test]
fn pick_block_gives_a_cake() {
    let (mut srv, _c) = boot();
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    let eid = srv.eid(N);

    // `CandleCakeBlock.getCloneItemStack` (`CandleCakeBlock`).
    inventory::handle_pick_item_block(&mut srv.server, eid, CELL, false);
    assert!(srv.find_slot(N, "cake").is_some(), "pick block gives a cake");
}
