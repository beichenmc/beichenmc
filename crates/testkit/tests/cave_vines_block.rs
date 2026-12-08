//! `CaveVinesBlock` (`CaveVinesBlock`) — the `GrowingPlantHeadBlock`
//! growth machine over `age` 0..=25 with the `berries` state.
//!
//! Covers:
//!   - `randomTick` (`GrowingPlantHeadBlock`, grow-per-tick 0.1
//!     from `CaveVinesBlock`): `age < 25` + `nextDouble() < 0.1`
//!     grows one cell DOWN into air (`canGrowInto`) with
//!     `getGrowIntoState` (`GrowingPlantHeadBlock` +
//!     `CaveVinesBlock`): `cycle(AGE)` and a fresh
//!     `BERRIES = nextFloat() < 0.11` roll. The old head converts to
//!     `cave_vines_plant` keeping its own berries
//!     (`updateBodyAfterConvertedFromHead`).
//!   - `useWithoutItem` → `CaveVines.use` (`CaveVines`):
//!     the `BERRIES` harvest (loot `minecraft:harvest/cave_vine`,
//!     `CAVE_VINES_PICK_BERRIES` at `Mth.randomBetween(0.8, 1.2)`,
//!     `BERRIES = false`).
//!   - `isValidBonemealTarget`/`performBonemeal`: `!BERRIES` →
//!     the meal grows berries, never vine length.
//!   - `GrowingPlantBlock.canSurvive`/`tick` (`GrowingPlantBlock`,
//!     ): ceiling attach, delay-1 destroy on detach.
//!   - `getCloneItemStack` → glow berries; light emission is the
//!     per-state `physics().light_emission` (14 with berries).

use beichen_server::gameplay::inventory;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::block::Block;
use mc_data::math::BlockPos;
use mc_protocol::item::SoundEvent;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "VineBot";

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

fn head(srv: &mut TestServer, pos: BlockPos, age: u32, berries: bool) {
    let st = named("minecraft:cave_vines")
        .with_property("age", &age.to_string())
        .unwrap()
        .with_property("berries", if berries { "true" } else { "false" })
        .unwrap();
    set_raw(srv, pos, st);
}

/// Stone ceiling over `pos` + a cave-vines head below it.
fn head_on_ceiling(srv: &mut TestServer, pos: BlockPos, age: u32, berries: bool) {
    set_raw(srv, BlockPos::new(pos.x, pos.y + 1, pos.z), named("minecraft:stone"));
    head(srv, pos, age, berries);
}

/// Drive `BlockState.randomTick` at `pos` until the block changes (the
/// head grows one cell down) — `growPerTickProbability` = 0.1 makes any
/// single roll unlikely, so the cap is generous. Returns the ticks used.
fn random_tick_until_grown(srv: &mut TestServer, pos: BlockPos, cap: u32) -> u32 {
    let before = state_at(srv, pos);
    for i in 1..=cap {
        let state = srv.server.overworld().world.block_state(pos);
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), pos, state);
        if srv.server.overworld().world.block_state(pos) != before {
            return i;
        }
    }
    panic!("no growth in {cap} random ticks at {pos:?}");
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
fn growth_moves_the_head_down_and_bodies_keep_their_berries() {
    let (mut srv, mut c) = boot();
    // Head age 5 with berries on a stone ceiling; everything below free.
    head_on_ceiling(&mut srv, BlockPos::new(2, 204, 0), 5, true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `GrowingPlantHeadBlock.isRandomlyTicking` — `age < 25`.
    assert!(
        state_at(&srv, BlockPos::new(2, 204, 0)).physics().randomly_ticking,
        "age 5 head ticks"
    );
    assert!(
        !named("minecraft:cave_vines").with_property("age", "25").unwrap().physics().randomly_ticking,
        "age 25 head never ticks"
    );

    // Light: `CaveVines.emission(14)` — the per-state emission flips with
    // `BERRIES`.
    assert_eq!(
        state_at(&srv, BlockPos::new(2, 204, 0)).physics().light_emission,
        14,
        "berries emit 14"
    );
    assert_eq!(
        named("minecraft:cave_vines").with_property("berries", "false").unwrap().physics().light_emission,
        0,
        "no berries, no light"
    );

    // `randomTick` — the head grows one cell down at `age + 1` and
    // the grown-out cell becomes the body KEEPING its berries
    // (`updateBodyAfterConvertedFromHead`).
    random_tick_until_grown(&mut srv, BlockPos::new(2, 204, 0), 300);
    let body = state_at(&srv, BlockPos::new(2, 204, 0));
    assert_eq!(body.block().name(), "minecraft:cave_vines_plant", "old head became the body");
    assert_eq!(body.property("berries"), Some("true"), "the body keeps its berries");
    let grown = state_at(&srv, BlockPos::new(2, 203, 0));
    assert_eq!(grown.block().name(), "minecraft:cave_vines", "the head moved down");
    assert_eq!(grown.property("age"), Some("6"), "cycle(AGE) grows one age");
    let berries = grown.property("berries").expect("berries prop");
    assert!(matches!(berries, "true" | "false"), "fresh 0.11 roll");
    assert_eq!(
        grown.physics().light_emission,
        if berries == "true" { 14 } else { 0 },
        "light follows the rolled berries"
    );
}

#[test]
fn max_age_head_never_grows() {
    let (mut srv, mut c) = boot();
    head_on_ceiling(&mut srv, BlockPos::new(4, 204, 0), 25, false);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    for _ in 0..50 {
        let state = srv.server.overworld().world.block_state(BlockPos::new(4, 204, 0));
        let level = srv.server.overworld().id;
        beichen_world::behavior::random_tick(&mut srv.server.level_ctx(level), BlockPos::new(4, 204, 0), state);
    }
    assert_eq!(
        state_at(&srv, BlockPos::new(4, 204, 0)).property("age"),
        Some("25"),
        "MAX_AGE 25 never grows"
    );
    assert!(state_at(&srv, BlockPos::new(4, 203, 0)).is_air(), "nothing grew below");
}

#[test]
fn harvest_drops_berries_and_flips_the_state() {
    let (mut srv, mut c) = boot();
    head_on_ceiling(&mut srv, BlockPos::new(6, 204, 0), 3, true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `CaveVines.use` — one `minecraft:harvest/cave_vine` stack, the
    // pick-berries sound at `SoundSource.BLOCKS` = 4 and `BERRIES = false`.
    let before = count_drops(&srv, "minecraft:glow_berries");
    c.place(&mut srv, BlockPos::new(6, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(
        count_drops(&srv, "minecraft:glow_berries") - before,
        1,
        "one glow berries stack per harvest"
    );
    let st = state_at(&srv, BlockPos::new(6, 204, 0));
    assert_eq!(st.property("berries"), Some("false"), "harvest clears BERRIES");
    assert_eq!(st.property("age"), Some("3"), "harvest keeps AGE");
    let sounds: Vec<_> = c
        .all::<wp::Sound>()
        .into_iter()
        .filter(|s| s.sound == SoundEvent::named("minecraft:block.cave_vines.pick_berries"))
        .collect();
    assert_eq!(sounds.len(), 1, "one pick-berries sound");
    assert_eq!(sounds[0].source, 4, "SoundSource.BLOCKS");
    assert!(
        (0.8..=1.2).contains(&sounds[0].pitch),
        "pitch {} outside [0.8, 1.2)",
        sounds[0].pitch
    );

    // `CaveVines.use` — no berries is a PASS: no drop, no sound.
    let before = count_drops(&srv, "minecraft:glow_berries");
    c.place(&mut srv, BlockPos::new(6, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(count_drops(&srv, "minecraft:glow_berries") - before, 0, "PASS without berries");
    assert_eq!(
        state_at(&srv, BlockPos::new(6, 204, 0)).property("berries"),
        Some("false"),
        "still berryless"
    );
}

#[test]
fn bonemeal_grows_berries_and_never_length() {
    let (mut srv, mut c) = boot();
    head_on_ceiling(&mut srv, BlockPos::new(8, 204, 0), 3, false);
    head_on_ceiling(&mut srv, BlockPos::new(10, 204, 0), 3, true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // `isValidBonemealTarget` = `!BERRIES` → the meal flips berries
    // on (`performBonemeal`) and never grows the vine.
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    srv.give(N, "bone_meal", 8);
    c.hold(&mut srv, "bone_meal");
    c.sync(&mut srv, 2);
    let before = srv.count_item(N, "bone_meal");
    c.place(&mut srv, BlockPos::new(8, 204, 0), 1);
    c.sync(&mut srv, 3);
    let st = state_at(&srv, BlockPos::new(8, 204, 0));
    assert_eq!(st.property("berries"), Some("true"), "bonemeal grows berries");
    assert_eq!(st.property("age"), Some("3"), "bonemeal never grows length");
    assert!(state_at(&srv, BlockPos::new(8, 203, 0)).is_air(), "no new cell");
    assert_eq!(srv.count_item(N, "bone_meal"), before - 1, "target consumes one");

    // A berried head is no `isValidBonemealTarget` — and vanilla's
    // `useWithoutItem` runs before `Item.useOn`
    // (`ServerPlayerGameMode.useItemOn`), so the click HARVESTS
    // (`CaveVines.use`) instead of spending the meal.
    let before = srv.count_item(N, "bone_meal");
    let before_drops = count_drops(&srv, "minecraft:glow_berries");
    c.place(&mut srv, BlockPos::new(10, 204, 0), 1);
    c.sync(&mut srv, 3);
    assert_eq!(
        state_at(&srv, BlockPos::new(10, 204, 0)).property("berries"),
        Some("false"),
        "the click harvests the berried head"
    );
    assert_eq!(
        count_drops(&srv, "minecraft:glow_berries") - before_drops,
        1,
        "harvest drops the berries"
    );
    assert_eq!(srv.count_item(N, "bone_meal"), before, "the meal is untouched");
}

#[test]
fn ceiling_attach_detach_and_cut_becomes_the_new_head() {
    let (mut srv, mut c) = boot();
    // (12, 204, 0) hangs from stone; (14, 203, 0) is a body with a head
    // below it.
    head_on_ceiling(&mut srv, BlockPos::new(12, 204, 0), 2, true);
    set_raw(&mut srv, BlockPos::new(14, 205, 0), named("minecraft:stone"));
    set_raw(
        &mut srv,
        BlockPos::new(14, 204, 0),
        named("minecraft:cave_vines_plant").with_property("berries", "true").unwrap(),
    );
    head(&mut srv, BlockPos::new(14, 203, 0), 7, false);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);
    srv.cmd("gamerule random_tick_speed 0");

    // Detach: breaking the ceiling schedules the delay-1
    // `GrowingPlantBlock.tick` destroy.
    let before = count_drops(&srv, "minecraft:glow_berries");
    srv.cmd("setblock 12 205 0 minecraft:air");
    srv.tick_n(3);
    assert_eq!(
        state_at(&srv, BlockPos::new(12, 204, 0)).block().name(),
        "minecraft:air",
        "detached head is destroyed"
    );
    // The block loot (`blocks/cave_vines.json`) pays the berries out.
    assert_eq!(count_drops(&srv, "minecraft:glow_berries") - before, 1, "the berries drop");

    // Cutting the head off the bottom converts the body above into the new
    // head (`GrowingPlantBodyBlock.updateShape` +
    // `CaveVinesPlantBlock.updateHeadAfterConvertedFromBody`):
    // `AGE = random.nextInt(25)` and the body's berries carried over.
    srv.cmd("setblock 14 203 0 minecraft:air");
    srv.tick_n(2);
    let st = state_at(&srv, BlockPos::new(14, 204, 0));
    assert_eq!(st.block().name(), "minecraft:cave_vines", "the body became the head");
    let age: u32 = st.property("age").unwrap().parse().unwrap();
    assert!(age < 25, "fresh head age is random.nextInt(25), got {age}");
    assert_eq!(st.property("berries"), Some("true"), "the new head keeps the body's berries");
}

#[test]
fn pick_block_gives_glow_berries() {
    let (mut srv, mut c) = boot();
    // In pick reach of the bot (`block_interaction_range` 4.5 plus the 1.0 gate buffer).
    head_on_ceiling(&mut srv, BlockPos::new(2, 204, 0), 3, true);
    srv.server.overworld_mut().world.tick_light();
    srv.tick_n(2);
    c.sync(&mut srv, 2);

    let eid = srv.eid(N);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_CREATIVE;
    inventory::handle_pick_item_block(&mut srv.server, eid, BlockPos::new(2, 204, 0), false);
    assert!(
        srv.find_slot(N, "glow_berries").is_some(),
        "getCloneItemStack picks glow berries"
    );
}
