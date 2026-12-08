//! `CaveVinesPlantBlock` (`CaveVinesPlantBlock`) — the
//! `GrowingPlantBodyBlock` half of the cave-vine pair: ceiling attach,
//! head conversion on cuts, the shared `CaveVines` berry surface.

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "VineBodyBot";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    (srv, c)
}

fn state_at(srv: &TestServer, pos: BlockPos) -> mc_data::block::BlockState {
    srv.server.overworld().world.block_state(pos)
}

fn set_raw(srv: &mut TestServer, pos: BlockPos, state: mc_data::block::BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn named(name: &str) -> mc_data::block::BlockState {
    Block::from_name(name).expect(name).default_state()
}

/// A two-cell vine: stone ceiling, body at `pos`, head below it.
fn vine_column(srv: &mut TestServer, pos: BlockPos, berries: bool) {
    set_raw(srv, BlockPos::new(pos.x, pos.y + 1, pos.z), named("minecraft:stone"));
    set_raw(
        srv,
        pos,
        named("minecraft:cave_vines_plant")
            .with_property("berries", if berries { "true" } else { "false" })
            .unwrap(),
    );
    set_raw(
        srv,
        BlockPos::new(pos.x, pos.y - 1, pos.z),
        named("minecraft:cave_vines").with_property("age", "7").unwrap(),
    );
}

fn count_drops(srv: &TestServer, name: &str) -> usize {
    use beichen_player::entity::store::EntData;
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter(|e| matches!(&e.data, EntData::Item { stack, .. } if stack.item.name() == name))
        .count()
}

#[test]
fn body_attaches_to_the_ceiling_and_dies_with_it() {
    let (mut srv, mut c) = boot();
    vine_column(&mut srv, BlockPos::new(2, 204, 0), true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `GrowingPlantBlock.canSurvive` — the cell above must be a vine
    // or present a sturdy DOWN face.
    let level = srv.server.overworld().id;
    let survives = |srv: &mut TestServer, pos: BlockPos| {
        let state = srv.server.overworld().world.block_state(pos);
        beichen_world::behavior::can_survive(&srv.server.level_ctx(level), state, pos)
    };
    assert!(survives(&mut srv, BlockPos::new(2, 204, 0)), "stone ceiling holds the body");
    // A body under a bare air cell (the vine chain was cut above).
    set_raw(&mut srv, BlockPos::new(4, 205, 0), named("minecraft:stone"));
    set_raw(
        &mut srv,
        BlockPos::new(4, 204, 0),
        named("minecraft:cave_vines_plant").with_property("berries", "false").unwrap(),
    );
    assert!(survives(&mut srv, BlockPos::new(4, 204, 0)), "still attached");
    srv.cmd("setblock 4 205 0 minecraft:air");
    assert!(!survives(&mut srv, BlockPos::new(4, 204, 0)), "detached body cannot survive");

    // The detach schedules the delay-1 `GrowingPlantBlock.tick`
    // destroy with drops (`blocks/cave_vines_plant.json`).
    let before = count_drops(&srv, "minecraft:glow_berries");
    srv.cmd("setblock 2 205 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 204, 0)).block().name(),
        "minecraft:air",
        "the body is destroyed with its ceiling"
    );
    assert_eq!(count_drops(&srv, "minecraft:glow_berries") - before, 1, "the berries drop");
}

#[test]
fn body_harvest_and_bonemeal_share_the_cave_vines_surface() {
    let (mut srv, mut c) = boot();
    vine_column(&mut srv, BlockPos::new(6, 204, 0), true);
    vine_column(&mut srv, BlockPos::new(8, 204, 0), false);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `CaveVinesPlantBlock.useWithoutItem` → `CaveVines.use`.
    let before = count_drops(&srv, "minecraft:glow_berries");
    c.place(&mut srv, BlockPos::new(6, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(count_drops(&srv, "minecraft:glow_berries") - before, 1, "body harvest drops");
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 204, 0)).property("berries"),
        Some("false"),
        "body clears BERRIES"
    );
    assert_eq!(
        c.all::<wp::Sound>()
            .into_iter()
            .filter(|s| s.sound == SoundEvent::named("minecraft:block.cave_vines.pick_berries"))
            .count(),
        1,
        "one pick-berries sound"
    );

    // `CaveVinesPlantBlock.isValidBonemealTarget` /
    // `performBonemeal`.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 4);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before_meal = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(8, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(
        state_at(&srv, BlockPos::new(8, 204, 0)).property("berries"),
        Some("true"),
        "bonemeal grows body berries"
    );
    assert_eq!(srv.count_item(N, "bone_meal"), before_meal - 1, "target consumes one");
    // The now-berried body is no target — and `useWithoutItem` runs before
    // `Item.useOn` (`ServerPlayerGameMode.useItemOn`), so the
    // meal-click harvests it instead.
    let before_meal = srv.count_item(N, "bone_meal");
    let before_drops = count_drops(&srv, "minecraft:glow_berries");
    c.place(&mut srv, BlockPos::new(8, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(
        state_at(&srv, BlockPos::new(8, 204, 0)).property("berries"),
        Some("false"),
        "the meal-click harvests the berried body"
    );
    assert_eq!(count_drops(&srv, "minecraft:glow_berries") - before_drops, 1, "harvest drops");
    assert_eq!(srv.count_item(N, "bone_meal"), before_meal, "the meal is untouched");
}

#[test]
fn body_light_and_pick_block() {
    let (mut srv, mut c) = boot();
    vine_column(&mut srv, BlockPos::new(2, 204, 0), true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    // `CaveVines.emission(14)` on the body states too.
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 204, 0)).physics().light_emission,
        14,
        "berried body emits 14"
    );
    assert_eq!(
        named("minecraft:cave_vines_plant").with_property("berries", "false").unwrap().physics().light_emission,
        0,
        "berryless body emits 0"
    );

    // `CaveVinesPlantBlock.getCloneItemStack` (in pick reach of the
    // bot — `block_interaction_range` plus the 1.0 gate buffer).
    let eid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(2, 204, 0), false);
    assert!(
        srv.find_slot(N, "glow_berries").is_some(),
        "pick block gives glow berries"
    );
}
