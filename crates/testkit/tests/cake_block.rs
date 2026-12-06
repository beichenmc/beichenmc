//! `CakeBlock` (`minecraft:cake`) — the S06 eat/candle/support port.
//!
//! Covers, against the vanilla anchors in `beichen_server::gameplay::blocks`:
//!   - `eat` (`CakeBlock`): the `canEat(false)` gate, the
//!     `foodData.eat(2, 0.1F)` +2-food/+saturation restore, and the
//!     `BITES` ladder (0..6) ending in `removeBlock(pos, false)`,
//!   - `useItemOn`: a `#candles` item on an untouched cake
//!     becomes the matching `candle_cake` and consumes one,
//!   - `updateShape`/`canSurvive`: the DOWN support pop.
//!   - The analog comparator output (`getAnalogOutputSignal`) is
//!     not implemented — no comparator system in the port.

use beichen_server::gameplay::blocks;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::BlockState;
use mc_data::math::BlockPos;

const N: &str = "CakeBot";
const CAKE: BlockPos = BlockPos::new(2, 201, 2);

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &'static str {
    state_at(srv, pos).block().name()
}

fn bites_at(srv: &TestServer, pos: BlockPos) -> i32 {
    state_at(srv, pos).property("bites").and_then(|b| b.parse().ok()).unwrap_or(-1)
}

fn food_level(srv: &TestServer) -> i32 {
    srv.player(N).food_data.food_level
}

fn place_cake(srv: &mut TestServer, bites: i32) {
    let out = srv.cmd(&format!(
        "setblock {} {} {} minecraft:cake[bites={bites}]",
        CAKE.x, CAKE.y, CAKE.z
    ));
    assert!(!out.contains("Failed"), "cake setblock: {out}");
}

/// Right-click the cake through the production `use_item_on` dispatch with
/// whatever the player holds (`beehive_block.rs` pattern).
fn use_on_cake(srv: &mut TestServer) {
    let eid = srv.eid(N);
    blocks::handle_use_item_on(
        &mut srv.server,
        eid,
        mc_protocol::BlockHitResult {
            pos: CAKE,
            direction: 1,
            cursor: mc_data::math::Vec3::new(0.5, 0.8, 0.5),
            inside: false,
            world_border_hit: false,
        },
        1,
        0,
    );
}

#[test]
fn eating_a_slice_restores_food_and_advances_bites() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place_cake(&mut srv, 0);
    srv.player_mut(N).food_data.food_level = 16;
    srv.player_mut(N).food = 16;

    use_on_cake(&mut srv);

    // `FoodData.eat(2, 0.1F)`.
    assert_eq!(food_level(&srv), 18, "one slice restores 2 food");
    assert_eq!(bites_at(&srv, CAKE), 1, "BITES advances by one");
}

#[test]
fn full_hunger_blocks_eating() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place_cake(&mut srv, 0);
    srv.player_mut(N).food_data.food_level = 20;
    srv.player_mut(N).food = 20;

    use_on_cake(&mut srv);

    // `player.canEat(false)` is false at food level 20 → `PASS`.
    assert_eq!(bites_at(&srv, CAKE), 0, "a full player cannot eat");
    assert_eq!(food_level(&srv), 20);
}

#[test]
fn six_slices_leave_a_six_bite_cake_then_the_next_click_removes_it() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    // Creative: `canEat` is always true (`abilities.invulnerable`), so the
    // whole ladder runs regardless of the food level.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    place_cake(&mut srv, 0);

    for want in 1..=6 {
        use_on_cake(&mut srv);
        assert_eq!(bites_at(&srv, CAKE), want, "slice {want}");
    }
    use_on_cake(&mut srv);
    assert_eq!(name_at(&srv, CAKE), "minecraft:air", "removeBlock at MAX_BITES (6)");
}

#[test]
fn a_candle_on_a_full_cake_makes_a_candle_cake() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place_cake(&mut srv, 0);
    srv.give(N, "candle", 1);
    c.sync(&mut srv, 2);
    srv.player_mut(N).inventory.selected = 0;

    use_on_cake(&mut srv);

    // `CandleCakeBlock.byCandle`: `minecraft:candle` → `minecraft:candle_cake`.
    assert_eq!(name_at(&srv, CAKE), "minecraft:candle_cake", "the cake takes the candle");
    assert!(
        srv.player(N).inventory.main_hand().0.is_none(),
        "itemStack.consume(1, player) empties the hand"
    );
}

#[test]
fn a_bitten_cake_refuses_the_candle_and_eats_instead() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    place_cake(&mut srv, 1);
    srv.give(N, "candle", 1);
    c.sync(&mut srv, 2);
    srv.player_mut(N).inventory.selected = 0;
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;

    use_on_cake(&mut srv);

    // `useItemOn` is `TRY_WITH_EMPTY_HAND` (bites != 0) → `useWithoutItem`
    // eats a slice instead.
    assert_eq!(name_at(&srv, CAKE), "minecraft:cake", "no candle on a bitten cake");
    assert_eq!(bites_at(&srv, CAKE), 2, "the click eats a slice");
}

#[test]
fn cake_pops_when_the_support_is_broken() {
    let (mut srv, mut c) = boot();
    c.sync(&mut srv, 2);
    // The stone platform at y=200 supports the cake at y=201.
    let out = srv.cmd(&format!("setblock {} {} {} minecraft:air", CAKE.x, CAKE.y - 1, CAKE.z));
    assert!(!out.contains("Failed"), "support removal: {out}");

    // `CakeBlock.updateShape` (DOWN, `!canSurvive`) → AIR.
    assert_eq!(name_at(&srv, CAKE), "minecraft:air", "the cake pops off");
}
