//! `BrushableBlockEntity` (`BrushableBlockEntity`, 26.2) over the two suspicious
//! blocks (`BrushableBlock`) and the brush click path
//! (`BrushItem`):
//! - the counters: cooldown `BRUSH_COOLDOWN_TICKS`, the reset window
//!   `BRUSH_RESET_TICKS`, completion at `REQUIRED_BRUSHES_TO_BREAK`
//!    and the `DUSTED` stages (`getCompletionState`);
//! - the decay (`checkReset`): two brushes come off every four ticks once
//!   the window lapses, and the entity clears when the count reaches zero;
//! - NBT (`loadAdditional`, `saveAdditional`): a pending table
//!   or the buried item, never the hit direction;
//! - the drop (`dropContent`): `split(nextInt(21) + 10)`, the rest discarded;
//! - the falling landing (`FallingBlockEntity`, `BrushableBlock`):
//!   a cancelled fall discards the block, fires level event 2001 with its state id and
//!   drops nothing;
//! - the click path: a brush held at the block starts the 200-tick use and brushes on
//!   the beat `timeElapsed % 10 == 5` (`BrushItem`), ten beats in all.

use beichen_player::GAMEMODE_SURVIVAL;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::UP;
use beichen_world::brushable::{BrushOutcome, Brushable};
use beichen_world::World;
use mc_data::block::{Block, BlockState};
use mc_data::item::Item;
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::Tag;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "BrushBot";
const POS: BlockPos = BlockPos { x: 2, y: 201, z: 0 };
const TABLE: &str = "minecraft:archaeology/desert_well";

fn boot_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = GAMEMODE_SURVIVAL;
    (srv, c)
}

fn named(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

fn set(srv: &mut TestServer, pos: BlockPos, state: BlockState) {
    srv.server.overworld_mut().world.set_block(pos, state);
}

fn name_at(srv: &TestServer, pos: BlockPos) -> &str {
    srv.server.overworld().world.block_state(pos).block().name()
}

fn world(srv: &mut TestServer) -> &mut World {
    &mut srv.server.overworld_mut().world
}

fn brush_count(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server.overworld().world.brushable(pos).map_or(-1, |b| b.brush_count())
}

fn level_events(c: &FakeClient, event_type: i32) -> Vec<(BlockPos, i32)> {
    c.all::<wp::LevelEvent>()
        .into_iter()
        .filter(|e| e.event_type == event_type)
        .map(|e| (e.pos, e.data))
        .collect()
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

/// Step the server one tick at a time (pumping the client) until `done` holds.
fn run_until(srv: &mut TestServer, c: &mut FakeClient, limit: u32, done: impl Fn(&TestServer) -> bool) {
    for _ in 0..limit {
        if done(srv) {
            return;
        }
        c.sync(srv, 1);
    }
    assert!(done(srv), "the condition was not reached within {limit} ticks");
}

/// Look at the top face of the block and right-click it with the brush in hand:
/// `BrushItem.useOn` starts the use (`BrushItem`) when the ray hits the block.
/// The ray must enter through the top face: the drop lands on the brushed face
/// (`BrushableBlockEntity`), and a side hit would put it beside the brusher.
fn start_brushing(srv: &mut TestServer, c: &mut FakeClient) {
    // `handleMovePlayer` drops a rotation packet until the client reports `PlayerLoaded`
    // (`play.rs:447-449`); `connect` returns before that packet arrives.
    for _ in 0..200 {
        if srv.player(N).has_client_loaded() {
            break;
        }
        c.sync(srv, 1);
    }
    // `look_at` aims from the client's own position, which `srv.tp` left stale.
    c.move_to(srv, 0.5, 201.0, 0.5, true);
    c.look_at(srv, Vec3::new(2.5, 202.0, 0.5));
    c.barrier(srv);
    c.place_at(srv, POS, UP, Vec3::new(0.5, 1.0, 0.5));
}

// ---- the entity model (no server) -------------------------------------------------

#[test]
fn the_dusted_stage_follows_the_brush_count() {
    // `getCompletionState`: 0 → 0, 1-2 → 1, 3-5 → 2, 6+ → 3. A stage change
    // is the `DUSTED` write; the tenth brush completes.
    let mut be = Brushable::empty();
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 1);
    let expected = [Some(1), None, Some(2), None, None, Some(3), None, None, None];
    for (i, want) in expected.iter().enumerate() {
        let time = 10 * i as i64;
        assert_eq!(be.brush(time, UP, &mut unpack), BrushOutcome::Brushed { dusted: *want }, "brush {}", i + 1);
    }
    assert_eq!(be.brush_count(), 9);
    assert_eq!(be.completion_state(), 3);
    assert_eq!(be.brush(90, UP, &mut unpack), BrushOutcome::Completed, "the tenth brush completes");
    assert_eq!(be.brush_count(), 10);
}

#[test]
fn a_hit_inside_the_cooldown_is_refused_and_moves_the_reset_window() {
    // `brush`: the window moves to `gameTime + 40` even when the cooldown
    // refuses the hit, and the refused hit does not count.
    let mut be = Brushable::empty();
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 1);
    assert_eq!(be.brush(0, UP, &mut unpack), BrushOutcome::Brushed { dusted: Some(1) });
    assert_eq!(be.brush(9, UP, &mut unpack), BrushOutcome::Cooling, "nine ticks is inside the cooldown");
    assert_eq!(be.brush_count(), 1, "the refused hit does not count");
    assert_eq!(be.check_reset(40), (None, true), "the window moved to 49 with the refused hit");
    assert_eq!(be.check_reset(49), (Some(0), false), "the lapsed window clears the single brush");
    assert_eq!(be.hit_direction(), None, "a cleared entity forgets its hit direction");
}

#[test]
fn the_cooldown_ends_exactly_ten_ticks_after_a_hit() {
    let mut be = Brushable::empty();
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 1);
    assert!(matches!(be.brush(0, UP, &mut unpack), BrushOutcome::Brushed { .. }));
    assert_eq!(be.brush(10, UP, &mut unpack), BrushOutcome::Brushed { dusted: None }, "tick 10 is outside the cooldown");
    assert_eq!(be.brush_count(), 2);
}

#[test]
fn a_half_brushed_block_decays_two_brushes_every_four_ticks() {
    // `checkReset`: six brushes at 0..50 leave the window at 90; each lapse
    // takes two brushes off and reschedules the window four ticks on.
    let mut be = Brushable::empty();
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 1);
    for i in 0..6 {
        be.brush(10 * i, UP, &mut unpack);
    }
    assert_eq!(be.brush_count(), 6);
    assert_eq!(be.check_reset(89), (None, true), "the window is still open at 89");
    assert_eq!(be.check_reset(90), (Some(2), true), "six to four: stage 3 to 2");
    assert_eq!(be.check_reset(93), (None, true), "the retraction waits four ticks");
    assert_eq!(be.check_reset(94), (Some(1), true), "four to two: stage 2 to 1");
    assert_eq!(be.check_reset(98), (Some(0), false), "two to zero clears the entity");
    assert_eq!(be.brush_count(), 0);
}

#[test]
fn the_pending_table_is_rolled_once_with_its_seed() {
    // `unpackLootTable`: the roll reads `lootTable` and `lootTableSeed`
    // once, then clears the table; the later hits do not roll again.
    let mut be = Brushable::empty();
    be.set_loot_table(TABLE, 7);
    let mut calls: Vec<(String, i64)> = Vec::new();
    {
        let mut unpack = |table: &str, seed: i64| {
            calls.push((table.to_string(), seed));
            stack("minecraft:emerald", 1)
        };
        be.brush(0, UP, &mut unpack);
        be.brush(10, UP, &mut unpack);
    }
    assert_eq!(calls, vec![(TABLE.to_string(), 7)]);
    assert_eq!(be.loot_table(), None);
    assert_eq!(be.item().item.name(), "minecraft:emerald");
}

#[test]
fn the_nbt_round_trip_keeps_the_pending_table_and_the_buried_item() {
    // `trySaveLootTable` writes the table instead of the item, and
    // `loadAdditional` reads it back.
    let mut pending = Brushable::empty();
    pending.set_loot_table(TABLE, 42);
    let back = Brushable::from_nbt(&pending.to_nbt());
    assert_eq!(back.loot_table(), Some(TABLE));
    assert_eq!(back.loot_table_seed(), 42);

    let mut buried = Brushable::empty();
    buried.set_loot_table(TABLE, 0);
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 3);
    buried.brush(0, UP, &mut unpack);
    buried.brush(10, UP, &mut unpack);
    let back = Brushable::from_nbt(&buried.to_nbt());
    assert_eq!(back.loot_table(), None);
    assert_eq!(back.item().item.name(), "minecraft:emerald");
    assert_eq!(back.item().count, 3);
    // `saveAdditional` never writes `hit_direction` (it lives in `getUpdateTag`).
    assert_eq!(back.hit_direction(), None, "the hit direction is not persisted");
}

#[test]
fn the_drop_splits_off_the_drawn_amount_and_discards_the_rest() {
    // `dropContent`: `item.split(nextInt(21) + 10)` (`ItemStack`)
    // and then `this.item = ItemStack.EMPTY`.
    let mut be = Brushable::empty();
    be.set_loot_table(TABLE, 0);
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 40);
    be.brush(0, UP, &mut unpack);
    let drop = be.take_drop(&mut unpack, &mut || 12).expect("something is buried");
    assert_eq!(drop.item.name(), "minecraft:emerald");
    assert_eq!(drop.count, 12, "the drawn amount leaves the block");
    assert!(be.item().is_empty(), "the other 28 are discarded with the entity");
    assert_eq!(be.take_drop(&mut unpack, &mut || 12), None, "nothing is left to drop");
}

#[test]
fn the_drop_never_exceeds_the_buried_stack() {
    let mut be = Brushable::empty();
    be.set_loot_table(TABLE, 0);
    let mut unpack = |_: &str, _: i64| stack("minecraft:emerald", 5);
    be.brush(0, UP, &mut unpack);
    let drop = be.take_drop(&mut unpack, &mut || 30).expect("something is buried");
    assert_eq!(drop.count, 5, "`split` caps the amount at the stack size");
}

#[test]
fn an_empty_entity_drops_nothing() {
    assert_eq!(Brushable::empty().take_drop(&mut |_: &str, _: i64| stack("minecraft:emerald", 1), &mut || 10), None);
}

// ---- the block entity in the world ------------------------------------------------

#[test]
fn the_block_entity_follows_the_block_name() {
    let (mut srv, _c) = boot_player();
    set(&mut srv, POS, named("minecraft:suspicious_gravel"));
    assert!(srv.server.overworld().world.brushable(POS).is_some(), "placing the block registers its entity");
    set(&mut srv, POS, named("minecraft:air"));
    assert!(srv.server.overworld().world.brushable(POS).is_none(), "removing the block removes its entity");
}

#[test]
fn the_chunk_compound_keeps_the_pending_table() {
    // `saveWithoutMetadata` (`BlockEntity`): `id` and the position, then the
    // `saveAdditional` output.
    let (mut srv, _c) = boot_player();
    set(&mut srv, POS, named("minecraft:suspicious_sand"));
    {
        let w = world(&mut srv);
        let mut stored = w.block_entity(POS).cloned().unwrap_or_default();
        stored.put_str("test:owner", "ruins");
        stored.put_int("hit_direction", 3);
        stored.insert("item", Tag::Compound(mc_nbt::Compound::new()));
        w.set_block_entity(POS, stored);
        w.brushable_mut(POS).expect("the block entity").set_loot_table(TABLE, 7);
        w.persist_brushable(POS);
    }
    let tag = srv.server.overworld().world.block_entity(POS).expect("the chunk compound");
    assert_eq!(tag.get_str("id"), Some("minecraft:brushable_block"));
    assert_eq!(tag.get_str("test:owner"), Some("ruins"));
    assert!(tag.get("hit_direction").is_none() && tag.get("item").is_none());
    assert_eq!(tag.get_str("LootTable"), Some(TABLE));
    assert!(matches!(tag.get("LootTableSeed"), Some(Tag::Long(7))), "the seed is stored");
}

// ---- the brush click path and the falling landing ---------------------------------

#[test]
fn the_brush_brushes_on_the_beat_and_the_tenth_beat_uncovers_the_block() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, named("minecraft:suspicious_sand"));
    world(&mut srv).brushable_mut(POS).expect("the block entity").set_loot_table(TABLE, 7);
    srv.give(N, "brush", 1);
    start_brushing(&mut srv, &mut c);

    // The first beat is `timeElapsed % 10 == 5` (`BrushItem`); the next is
    // ten ticks later, the cooldown (`BrushableBlockEntity`) exactly.
    run_until(&mut srv, &mut c, 40, |s| brush_count(s, POS) == 1);
    let buried = srv.server.overworld().world.brushable(POS).expect("the block entity").item();
    assert!(!buried.is_empty(), "the first brush rolls the table into the block");
    eprintln!("DBG buried after brush 1: {} x{}", buried.item.name(), buried.count);
    let first = srv.server.core.tick_count;
    for _ in 0..9 {
        c.sync(&mut srv, 1);
    }
    assert_eq!(brush_count(&srv, POS), 1, "nothing lands inside the cooldown");
    c.sync(&mut srv, 1);
    assert_eq!(brush_count(&srv, POS), 2, "the second beat lands ten ticks after the first");
    assert_eq!(srv.server.core.tick_count - first, 10);

    run_until(&mut srv, &mut c, 400, |s| name_at(s, POS) == "minecraft:sand");
    // `brushingCompleted`: `levelEvent(3008, pos, getId(state))` with the
    // state the tenth brush saw (`DUSTED` 3), then the block turns into its `turnsInto`.
    let dusted_three = named("minecraft:suspicious_sand").with_property("dusted", "3").expect("dusted").0;
    c.barrier(&mut srv);
    assert_eq!(level_events(&c, 3008), vec![(POS, i32::from(dusted_three))]);
    assert!(srv.server.overworld().world.brushable(POS).is_none(), "the entity is gone with the block");

    // `dropContent`: one stack at the cell in front of the hit face (`UP`), at rest.
    let drops: Vec<_> = srv
        .item_entities()
        .into_iter()
        .filter(|(_, p)| p.x >= 2.0 && p.x < 3.0 && p.z >= 0.0 && p.z < 1.0 && p.y >= 202.0 && p.y < 203.0)
        .collect();
    assert_eq!(drops.len(), 1, "exactly one stack drops above the block: {:?} emerald_in_hand={}", srv.item_entities(), srv.count_item(N, "emerald"));
}

#[test]
fn the_seeded_roll_ignores_the_game_stream() {
    // `LootContext.Builder.withOptionalRandomSeed` (`LootContext`) rolls on
    // `RandomSource.create(seed)`, so the game stream drawn before the brush changes
    // nothing about the buried stack.
    fn buried(game_draws: u32) -> (String, i32) {
        let (mut srv, mut c) = boot_player();
        set(&mut srv, POS, named("minecraft:suspicious_sand"));
        world(&mut srv).brushable_mut(POS).expect("the block entity").set_loot_table(TABLE, 7);
        for _ in 0..game_draws {
            let _ = srv.server.game_rng();
        }
        srv.give(N, "brush", 1);
        start_brushing(&mut srv, &mut c);
        run_until(&mut srv, &mut c, 40, |s| brush_count(s, POS) == 1);
        let stack = srv.server.overworld().world.brushable(POS).expect("the block entity").item();
        assert!(!stack.is_empty(), "the seeded table rolls a stack");
        (stack.item.name().to_string(), stack.count)
    }
    assert_eq!(buried(0), buried(5));
}

#[test]
fn a_falling_suspicious_gravel_breaks_on_landing_and_drops_nothing() {
    // `FallingBlockEntity.tick`: a cancelled fall is discarded with
    // `callOnBrokenAfterFall` (`BrushableBlock`): level event 2001 carries the
    // falling block's state id, and nothing is placed or dropped.
    let (mut srv, mut c) = boot_player();
    srv.cmd("setblock 5 204 0 minecraft:suspicious_gravel");
    let land = BlockPos::new(5, 201, 0);
    for _ in 0..120 {
        c.sync(&mut srv, 1);
    }
    assert_eq!(name_at(&srv, BlockPos::new(5, 204, 0)), "minecraft:air", "the block left its cell");
    assert_eq!(name_at(&srv, land), "minecraft:air", "a broken fall places nothing");
    let gravel = i32::from(named("minecraft:suspicious_gravel").0);
    assert_eq!(level_events(&c, 2001), vec![(land, gravel)], "the break event carries the falling state id");
    let drops = srv
        .item_entities()
        .into_iter()
        .filter(|(_, p)| p.x >= 5.0 && p.x < 6.0 && p.z >= 0.0 && p.z < 1.0 && p.y >= 200.0 && p.y < 203.0)
        .count();
    assert_eq!(drops, 0, "a cancelled fall drops nothing");
}

/// `BrushItem.useOn` starts only on a BLOCK hit (`BrushItem`), and `calculateHitResult` is
/// `ProjectileUtil.getHitResultOnViewVector(player, CAN_BE_PICKED, reach)` (`BrushItem`): a
/// pickable entity on the view ray nearer than the block is the hit, so no brushing starts.
#[test]
fn a_mob_on_the_view_ray_stops_the_brush_from_starting() {
    let (mut srv, mut c) = boot_player();
    set(&mut srv, POS, named("minecraft:suspicious_sand"));
    world(&mut srv).brushable_mut(POS).expect("the block entity").set_loot_table(TABLE, 7);
    // Between the eye (x 0.5) and the block (x 2.5), on the aim line of `start_brushing`.
    srv.summon("minecraft:zombie", 1.5, 201.0, 0.5, "{NoAI:1b}");
    srv.give(N, "brush", 1);
    start_brushing(&mut srv, &mut c);
    c.sync(&mut srv, 30);
    assert_eq!(brush_count(&srv, POS), 0, "the entity is the hit, so the brush never starts");
}
