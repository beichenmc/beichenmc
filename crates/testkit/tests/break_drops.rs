//! Player block breaks — `ServerPlayerGameMode.destroyBlock`
//! (`ServerPlayerGameMode`): container contents spill on removal
//! in any game mode; creative (`preventsBlockDrops`) stops before loot; a
//! survival break mines the held tool (`Item.mineBlock`, `damage_per_block`)
//! and drops loot only with `hasCorrectToolForDrops`, evaluated with the tool
//! (`dropResources(..., destroyedWith)`), so silk touch applies.

use beichen_player::entity::store::EntData;
use beichen_testkit::{FakeClient, TestServer};
use mc_data::math::BlockPos;
use mc_protocol::packets::play_clientbound_world as wp;

const N: &str = "BrkT";

fn boot(gamemode: i32) -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    srv.player_mut(N).gamemode = gamemode;
    (srv, c)
}

/// Names of the ground item stacks.
fn drops(srv: &TestServer) -> Vec<String> {
    srv.item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some(stack.item.name().to_string()),
            _ => None,
        })
        .collect()
}

fn break_at(srv: &mut TestServer, c: &mut FakeClient, pos: BlockPos) {
    c.dig(srv, pos, 1);
    c.sync(srv, 4);
    assert_eq!(c.block_at(pos), Some("minecraft:air"), "block at {pos:?} must break");
}

fn held_damage(srv: &mut TestServer) -> i32 {
    let p = srv.player_mut(N);
    let stack = p.inventory.main_hand().0.clone().expect("held tool");
    match stack.patch.get_named("minecraft:damage") {
        Some(mc_protocol::item::DataComponent::Int(d)) => *d,
        _ => 0,
    }
}

#[test]
fn survival_breaks_need_the_right_tool_and_use_it() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.sync(&mut srv, 8);

    // Stone by hand: `requiresCorrectToolForDrops` → nothing drops.
    let stone = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    break_at(&mut srv, &mut c, stone);
    assert!(drops(&srv).is_empty(), "stone by hand drops nothing, got {:?}", drops(&srv));

    // Wooden pickaxe: cobblestone drops and the pickaxe takes 1 damage.
    srv.give(N, "wooden_pickaxe", 1);
    c.hold(&mut srv, "wooden_pickaxe");
    srv.cmd("setblock 2 201 0 minecraft:stone");
    c.sync(&mut srv, 2);
    break_at(&mut srv, &mut c, stone);
    assert_eq!(drops(&srv), vec!["minecraft:cobblestone".to_string()]);
    assert_eq!(held_damage(&mut srv), 1, "mineBlock: damage_per_block 1");
}

#[test]
fn silk_touch_reaches_the_loot_table() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.sync(&mut srv, 8);
    srv.cmd(&format!("give {N} minecraft:iron_pickaxe[enchantments={{silk_touch:1}}] 1"));
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 2 201 0 minecraft:diamond_ore");
    c.sync(&mut srv, 2);
    break_at(&mut srv, &mut c, BlockPos::new(2, 201, 0));
    assert_eq!(drops(&srv), vec!["minecraft:diamond_ore".to_string()], "silk touch keeps the ore");
}

fn dropped_stack<'a>(srv: &'a TestServer, name: &str) -> &'a mc_protocol::item::ItemStack {
    srv.server.overworld().entities.iter().find_map(|e| match &e.data {
        EntData::Item { stack, .. } if !e.removed && stack.item.name() == name => Some(stack),
        _ => None,
    }).unwrap_or_else(|| panic!("missing drop: {name}"))
}

/// Vanilla `chest.json` and `shulker_box.json` copy `custom_name`;
/// only the shulker's table also copies `lock`.
#[test]
fn named_chest_and_locked_named_shulker_keep_their_item_components() {
    use mc_protocol::{item::DataComponent, text::Text};

    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    srv.give(N, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    let pos = BlockPos::new(2, 201, 0);
    for (block, title) in [("chest", "Chest label"), ("purple_shulker_box", "Shulker label")] {
        let lock = if block == "chest" { "" } else { ",lock:{items:\"minecraft:stick\"}" };
        let out = srv.cmd(&format!("setblock 2 201 0 minecraft:{block}{{CustomName:{{text:\"{title}\"}}{lock}}}"));
        assert!(!out.contains("Failed"), "{out}");
        c.sync(&mut srv, 2);
        break_at(&mut srv, &mut c, pos);
        let dropped = dropped_stack(&srv, &format!("minecraft:{block}"));
        assert_eq!(
            dropped.patch.get_named("custom_name"),
            Some(&DataComponent::Component(Box::new(Text::literal(title)))),
            "{block} kept its name"
        );
        if block != "chest" {
            let lock = mc_nbt::snbt::parse_compound("{items:\"minecraft:stick\"}").unwrap();
            assert_eq!(dropped.patch.get_named("lock"), Some(&DataComponent::Lock(mc_nbt::Tag::Compound(lock))));
        }
    }
}

/// The shulker loot table copies the unopened container's loot key and seed.
/// A blast evaluates it without `ShulkerBoxBlock.playerWillDestroy` unpacking it first.
#[test]
fn an_exploded_unopened_shulker_keeps_its_loot_table_and_seed() {
    use beichen_server::{gameplay::entities, level::LevelId};
    use mc_data::math::Vec3;
    use mc_protocol::item::DataComponent;
    use mc_rules::explosion::BlockInteraction;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    srv.cmd("setblock 2 201 0 minecraft:shulker_box{LootTable:\"minecraft:chests/simple_dungeon\",LootTableSeed:42L}");
    entities::explode_at(&mut srv.server, LevelId::OVERWORLD, Vec3::new(2.5, 201.5, 0.5), 4.0, "minecraft:explosion", BlockInteraction::Destroy);
    assert_eq!(srv.block_name(BlockPos::new(2, 201, 0)), "minecraft:air");
    let dropped = dropped_stack(&srv, "minecraft:shulker_box");
    assert!(matches!(dropped.patch.get_named("container_loot"),
        Some(DataComponent::ContainerLoot { loot_table, seed: 42 }) if loot_table.to_string() == "minecraft:chests/simple_dungeon"
    ), "the dropped box must retain its pending table: {:?}", dropped.patch);
}

/// `SpawnerBlock`: the override ignores the tool and sums two
/// 0–14 draws with 15 when `dropExperience` is true.
#[test]
fn a_spawner_pays_mining_xp_with_or_without_silk_touch() {
    use mc_random::LegacyRandomSource;

    for silk in [false, true] {
        let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
        let components = if silk { "[enchantments={silk_touch:1}]" } else { "" };
        srv.cmd(&format!("give {N} minecraft:iron_pickaxe{components} 1"));
        c.hold(&mut srv, "iron_pickaxe");
        srv.cmd("setblock 2 201 0 minecraft:spawner");
        let pos = BlockPos::new(2, 201, 0);
        let mut random = LegacyRandomSource::new(17);
        srv.server.overworld_mut().world_ticks.random = random;
        let expected = 15 + random.next_int_bound(15) + random.next_int_bound(15);
        assert!((15..=43).contains(&expected));
        let eid = srv.eid(N);
        beichen_server::gameplay::blocks::break_block(&mut srv.server, eid, pos);
        assert_eq!(srv.block_name(pos), "minecraft:air");
        let xp: i32 = srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } if !e.removed => Some(value * count),
            _ => None,
        }).sum();
        assert_eq!(xp, expected, "silk touch = {silk}");
    }
}

/// `BlockBehaviour` passes `dropExperience` to the block's
/// spawn-after-break hook only for a player-attributed explosion.
#[test]
fn spawner_explosion_xp_requires_player_attribution() {
    use beichen_server::{gameplay::entities, level::LevelId};
    use mc_data::math::Vec3;
    use mc_rules::explosion::BlockInteraction;

    for by_player in [false, true] {
        let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
        srv.tp(N, -12.5, 201.0, 0.5);
        srv.cmd("setblock 2 201 0 minecraft:spawner");
        let source = by_player.then(|| srv.eid(N));
        entities::explode_at_owned(
            &mut srv.server, LevelId::OVERWORLD, Vec3::new(2.5, 201.5, 0.5),
            4.0, "minecraft:explosion", BlockInteraction::Destroy, source, source, false,
        );
        assert_eq!(srv.block_name(BlockPos::new(2, 201, 0)), "minecraft:air");
        let xp: i32 = srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
            EntData::Orb { value, count, .. } if !e.removed => Some(value * count),
            _ => None,
        }).sum();
        let expected = if by_player { 15..=43 } else { 0..=0 };
        assert!(expected.contains(&xp), "attributed = {by_player}, XP = {xp}");
    }
}

#[test]
fn a_spawner_drop_listener_runs_and_spawns_its_item_before_break_xp() {
    use beichen_server::{gameplay::{EventKind, EventMask, GameMode}, server::Server};
    use mc_data::{block::BlockState, item::Item};
    use mc_protocol::item::ItemStack;

    struct AddDrop;
    impl GameMode for AddDrop {
        fn listens(&self) -> EventMask {
            EventMask::EMPTY.with(EventKind::BlockDropItem)
        }
        fn on_block_drop_item(&mut self, server: &mut Server, _: i32, pos: BlockPos, _: BlockState, drops: &mut Vec<ItemStack>) -> bool {
            assert!(server.overworld().world.block_state(pos).is_air());
            assert!(!server.overworld().entities.iter().any(|e| matches!(e.data, EntData::Orb { .. })), "XP ran before the drop listener");
            drops.push(ItemStack { item: Item::from_name("minecraft:apple").unwrap(), count: 1, patch: Default::default() });
            true
        }
    }
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    srv.give(N, "iron_pickaxe", 1);
    c.hold(&mut srv, "iron_pickaxe");
    srv.cmd("setblock 2 201 0 minecraft:spawner");
    srv.server.set_game(Box::new(AddDrop));
    let player = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, player, BlockPos::new(2, 201, 0));
    let mut ids = srv.server.overworld().entities.iter().filter_map(|e| match &e.data {
        EntData::Item { stack, .. } if stack.item.name() == "minecraft:apple" => Some((e.eid, true)),
        EntData::Orb { .. } => Some((e.eid, false)),
        _ => None,
    }).collect::<Vec<_>>();
    ids.sort_unstable();
    assert!(ids.len() > 1 && ids[0].1 && ids[1..].iter().all(|&(_, item)| !item));
}

/// `Containers`: every stack splits into pieces of
/// `nextInt(21) + 10` (10-30) from the slot's single offset draw, and the
/// spill never consults `doTileDrops` (`Containers.dropItemStack` has no
/// gamerule check, unlike `Block.popResource`, `Block`).
#[test]
fn a_broken_chest_splits_its_contents_even_with_block_drops_disabled() {
    let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    let pos = BlockPos::new(2, 201, 0);
    let pid = srv.eid(N);
    let mut observed = Vec::new();
    for rule in [true, false] {
        srv.cmd(&format!("gamerule minecraft:block_drops {rule}"));
        srv.cmd("setblock 2 201 0 minecraft:chest{Items:[{Slot:0b,id:\"minecraft:apple\",count:64}]}");
        let before = srv.server.overworld().entities.iter().map(|e| e.eid).max().unwrap_or(0);
        beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, pos);
        let apples = srv.server.overworld().entities.iter().filter_map(|e| {
            match &e.data {
                EntData::Item { stack, pickup_delay, .. } if e.eid > before && stack.item.name() == "minecraft:apple" => {
                    Some((stack.count, e.pos, *pickup_delay))
                }
                _ => None,
            }
        }).collect::<Vec<_>>();
        observed.push((rule, apples));
    }
    for (rule, apples) in &observed {
        assert_eq!(
            apples.iter().map(|(count, _, _)| count).sum::<i32>(),
            64,
            "container contents spill regardless of block_drops = {rule}: {observed:?}"
        );
        assert!(apples.len() >= 3, "64 apples split into 10-30 pieces (block_drops = {rule}): {observed:?}");
        assert!(
            apples.iter().all(|(n, at, delay)| *n <= 30 && *at == apples[0].1 && *delay == 0),
            "pieces share the slot offset and carry no pickup delay (block_drops = {rule}): {observed:?}"
        );
    }
}

/// `ShulkerBoxBlock` unpacks the loot using the survival breaker.
#[test]
fn a_shulker_player_break_credits_the_pending_loot_advancement() {
    use beichen_server::gameplay::{advancements, blocks};
    let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    let pid = srv.eid(N);
    srv.cmd("setblock 2 201 0 minecraft:shulker_box{LootTable:\"minecraft:chests/bastion_bridge\",LootTableSeed:42L}");
    blocks::break_block(&mut srv.server, pid, BlockPos::new(2, 201, 0));
    assert!(advancements::state_of(&srv.server, pid)
        .and_then(|s| s.progress("minecraft:nether/loot_bastion"))
        .is_some_and(|p| p.is_criterion_done("loot_bastion_bridge")));
    assert!(dropped_stack(&srv, "minecraft:shulker_box").patch.get_named("container").is_some());
}

#[test]
fn creative_breaks_drop_no_loot_but_spill_containers() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_CREATIVE);
    c.sync(&mut srv, 8);

    srv.cmd("setblock 2 201 0 minecraft:dirt");
    c.sync(&mut srv, 2);
    break_at(&mut srv, &mut c, BlockPos::new(2, 201, 0));
    assert!(drops(&srv).is_empty(), "creative breaks drop no loot, got {:?}", drops(&srv));

    // `preRemoveSideEffects` → `Containers.dropContents` in any game mode;
    // the chest block itself does not drop. (`/setblock` here ignores
    // block-entity NBT, so the contents go in through the world API.)
    let chest = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:chest");
    let be = mc_nbt::snbt::parse_compound(
        "{id:\"minecraft:chest\",x:2,y:201,z:0,Items:[{Slot:0b,id:\"minecraft:apple\",count:3}]}",
    )
    .expect("chest nbt");
    srv.server
        .level_mut(beichen_server::level::LevelId::OVERWORLD)
        .world
        .set_block_entity(chest, be);
    // `Containers.dropItemStack` spawns a bare `ItemEntity`: pickup delay 0
    // (`Containers`), so a player standing in reach collects the
    // pieces on the next tick (vanilla too). Step away and break without
    // ticking — the assertion is about the ground items, not the inventory.
    srv.tp(N, -12.5, 201.0, 0.5);
    let pid = srv.eid(N);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, chest);
    assert_eq!(
        drops(&srv),
        vec!["minecraft:apple".to_string()],
        "contents spill, no chest item; player at {:?}",
        srv.player(N).pos
    );
}

/// `LevelChunk.setBlockState` calls the old block entity's removal hook even
/// for a plain setBlock. Command replacement uses flag 256 and skips it.
#[test]
fn replacing_a_container_spills_only_when_removal_side_effects_are_enabled() {
    use beichen_server::level::LevelId;
    use beichen_server::world::update::flags;
    use mc_data::block::Block;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let pos = BlockPos::new(2, 201, 0);
    let level = LevelId::OVERWORLD;
    let stone = Block::from_name("minecraft:stone").unwrap().default_state();

    for (replacement_flags, expected) in [
        (flags::UPDATE_ALL, 1),
        (flags::UPDATE_ALL | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS, 0),
    ] {
        srv.cmd("setblock 2 201 0 minecraft:chest{Items:[{Slot:0b,id:\"minecraft:apple\",count:3}]}");
        assert!(srv.server.level(level).world.block_entity(pos).is_some());
        let before = drops(&srv).into_iter().filter(|name| name == "minecraft:apple").count();
        assert!(srv.server.set_block(level, pos, stone, replacement_flags).is_some());
        srv.tick_n(1);
        let after = drops(&srv).into_iter().filter(|name| name == "minecraft:apple").count();
        assert!(srv.server.level(level).world.block_entity(pos).is_none());
        assert_eq!(after - before, expected, "replacement flags {replacement_flags}");
    }
}

/// `LevelChunk`: the old entity is accessible after the
/// section write. Its live inventory spills, not its stale saved compound.
#[test]
fn replacing_a_furnace_spills_its_live_inventory_and_rebuilds_the_entity() {
    use beichen_server::level::LevelId;
    use beichen_server::world::update::flags;
    use mc_data::block::Block;
    use mc_data::item::Item;
    use mc_protocol::item::ItemStack;

    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let pos = BlockPos::new(2, 201, 0);
    let level = LevelId::OVERWORLD;
    srv.cmd("setblock 2 201 0 minecraft:furnace");
    let world = &mut srv.server.level_mut(level).world;
    world.furnace_mut(pos).unwrap().items[0] = ItemStack {
        item: Item::from_name("minecraft:apple").unwrap(),
        count: 1,
        patch: Default::default(),
    };
    assert!(world.block_entity(pos).unwrap().get_list("Items").is_none());

    let smoker = Block::from_name("minecraft:smoker").unwrap().default_state();
    assert!(srv.server.set_block(level, pos, smoker, flags::UPDATE_ALL).is_some());
    srv.tick_n(1);
    let world = &srv.server.level(level).world;
    assert_eq!(world.block_entity(pos).unwrap().get_str("id"), Some("minecraft:smoker"));
    assert!(world.furnace(pos).unwrap().items.iter().all(ItemStack::is_empty));
    assert_eq!(drops(&srv), vec!["minecraft:apple".to_string()]);
}

// ---------------------------------------------------------------------------
// What a break puts on the wire (packet_diff `blockbreak`)
// ---------------------------------------------------------------------------
//
// `ServerPlayerGameMode.destroyBlock` (`ServerPlayerGameMode`) calls
// `Level.destroyBlock(pos, false, player, 512)` → `level.setBlock(pos,
// fluidOrAir, 3)` — flag 3 = `UPDATE_NEIGHBORS | UPDATE_CLIENTS`, so the client
// gets ONE `block_update` for the destroyed cell and a `block_update` more for
// every neighbour whose SHAPE changed (`Level.setBlock` →
// `markAndNotifyBlock` → `updateNeighbourShapes`, `Level`). Dirt, stone and
// a log on a stone platform have no shape-changing neighbours: exactly one
// update per break.
//
// Oracle check (packet_diff `blockbreak`, dedicated 26.3 oracle on 25570): each
// of the three steps carried one `block_change` for the dug cell, its `type`
// being the target's AIR state (0) — the count and the state id are what the
// `blockbreak` DIFF measured. A whole-list regression here also pins the
// cross-scenario contamination that made that scenario flap: a flowing fluid
// left behind by an earlier step turns a neighbour update into a lava/water
// state id (observed: `type 107` = lava level 2 on the oracle side).

/// The `block_update`s a break of `pos` produced, in order.
fn updates_for(c: &FakeClient, pos: BlockPos) -> Vec<i32> {
    c.all::<wp::BlockUpdate>()
        .into_iter()
        .filter(|u| u.pos == pos)
        .map(|u| u.state.0 as i32)
        .collect()
}

#[test]
fn a_break_sends_exactly_one_block_update_and_drops_the_block() {
    let (mut srv, mut c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    c.sync(&mut srv, 8);
    let pos = BlockPos::new(2, 201, 0);
    srv.cmd("setblock 2 201 0 minecraft:dirt");
    // Wait for the placement's own `block_update` to reach the client before the
    // window opens: `/setblock` is a world task whose update lands on some later
    // tick, and under load a fixed tick count reads the window with it open
    // (observed as a leading dirt state 10 in front of the break's air 0).
    c.until(&mut srv, "the client sees the placed dirt", 200, |c| {
        c.block_at(pos) == Some("minecraft:dirt")
    });

    let air = mc_data::block::state_from_name_and_props("minecraft:air", &[]).unwrap().0 as i32;
    let before = c.all::<wp::BlockUpdate>().len();
    c.dig(&mut srv, pos, 1);
    c.sync(&mut srv, 8);

    let all: Vec<wp::BlockUpdate> = c.all::<wp::BlockUpdate>().into_iter().skip(before).collect();
    let mine: Vec<i32> = all.iter().filter(|u| u.pos == pos).map(|u| u.state.0 as i32).collect();
    assert_eq!(
        mine,
        vec![air],
        "one block_update for the destroyed cell, carrying its air state \
         (Level.setBlock(..., 3), ServerPlayerGameMode); got all updates: {:?}",
        all.iter().map(|u| (u.pos.x, u.pos.y, u.pos.z, u.state.0 as i32)).collect::<Vec<_>>()
    );
    // Nothing else in the PLATFORM is disturbed: a shape update would show as a
    // `block_update` on a neighbouring platform cell. (Cells outside it are the
    // live world ticking — a crop stage or a fluid somewhere in view — and are
    // not this break's traffic, so the check is scoped to the platform.)
    let on_platform: Vec<(i32, i32, i32, i32)> = all
        .iter()
        .filter(|u| {
            let p = u.pos;
            (p.x.abs() <= 15 && p.z.abs() <= 15 && (199..=215).contains(&p.y)) && p != pos
        })
        .map(|u| (u.pos.x, u.pos.y, u.pos.z, u.state.0 as i32))
        .collect();
    assert!(
        on_platform.is_empty(),
        "an isolated dirt break leaves every other platform cell alone, got {on_platform:?}"
    );
    assert_eq!(drops(&srv), vec!["minecraft:dirt".to_string()], "and drops the block");
    assert_eq!(
        updates_for(&c, pos).last().copied(),
        Some(air),
        "the client's mirror reads air after the break"
    );
}

// ---------------------------------------------------------- double halves
//
// Breaking one half of a door / double plant removes the other through the
// neighbour-shape cascade, whose own `destroy_block` drops used to bypass
// the break's `BlockDropItem` hook entirely: the lower half carries the
// two-cell loot, so an upper-half break leaked the vanilla drop beside
// whatever a drop-rewriting listener produced from the empty upper list.

#[derive(Clone, Copy, PartialEq)]
enum DropBehavior {
    /// Clear the list and drop an apple (the Flower-Power shape).
    Replace,
    /// Leave the list untouched.
    Keep,
    /// Veto the drop (`false`).
    Cancel,
}

struct DropMode {
    behavior: DropBehavior,
    seen: std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>>,
}

impl beichen_server::gameplay::GameMode for DropMode {
    fn listens(&self) -> beichen_server::gameplay::EventMask {
        beichen_server::gameplay::EventMask::EMPTY
            .with(beichen_server::gameplay::EventKind::BlockDropItem)
    }

    fn on_block_drop_item(
        &mut self,
        _: &mut beichen_server::server::Server,
        _: i32,
        _: BlockPos,
        _: mc_data::block::BlockState,
        drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) -> bool {
        self.seen.lock().unwrap().push(
            drops.iter().map(|s| s.item.name().to_string()).collect(),
        );
        match self.behavior {
            DropBehavior::Replace => {
                drops.clear();
                drops.push(mc_protocol::item::ItemStack {
                    item: mc_data::item::Item::from_name("minecraft:apple").unwrap(),
                    count: 1,
                    patch: Default::default(),
                });
                true
            }
            DropBehavior::Keep => true,
            DropBehavior::Cancel => false,
        }
    }
}

fn install_drop_mode(
    srv: &mut TestServer,
    behavior: DropBehavior,
) -> std::sync::Arc<std::sync::Mutex<Vec<Vec<String>>>> {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    srv.server.set_game(Box::new(DropMode { behavior, seen: seen.clone() }));
    seen
}

/// Place a two-cell block (`block`) lower at y=201, upper at y=202, x=2,z=0.
fn place_pair(srv: &mut TestServer, block: &str) {
    srv.cmd("setblock 2 200 0 minecraft:grass_block");
    for (y, half) in [(201, "lower"), (202, "upper")] {
        let out = srv.cmd(&format!(
            "setblock 2 {y} 0 minecraft:{block}[half={half}]"
        ));
        assert!(!out.contains("Failed"), "{out}");
    }
    for y in [201, 202] {
        assert_eq!(srv.block_name(BlockPos::new(2, y, 0)), format!("minecraft:{block}"));
    }
}

/// Break `pos` through the real player-break path; returns the item names
/// that break spawned, in spawn order.
fn break_and_drops(srv: &mut TestServer, pos: BlockPos) -> Vec<String> {
    let pid = srv.eid(N);
    let before = srv
        .server
        .overworld()
        .entities
        .iter()
        .map(|e| e.eid)
        .max()
        .unwrap_or(0);
    beichen_server::gameplay::blocks::break_block(&mut srv.server, pid, pos);
    let mut got: Vec<(i32, String)> = srv
        .server
        .overworld()
        .entities
        .iter()
        .filter(|e| e.eid > before)
        .filter_map(|e| match &e.data {
            EntData::Item { stack, .. } => Some((e.eid, stack.item.name().to_string())),
            _ => None,
        })
        .collect();
    got.sort_unstable();
    got.into_iter().map(|(_, name)| name).collect()
}

fn pair_is_air(srv: &TestServer) -> bool {
    [201, 202]
        .iter()
        .all(|&y| srv.server.overworld().world.block_state(BlockPos::new(2, y, 0)).is_air())
}

#[test]
fn upper_double_plant_drops_reach_the_hook_with_the_companion_merged() {
    for (target_y, label) in [(202, "upper"), (201, "lower")] {
        let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
        let seen = install_drop_mode(&mut srv, DropBehavior::Replace);
        place_pair(&mut srv, "sunflower");
        let got = break_and_drops(&mut srv, BlockPos::new(2, target_y, 0));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![vec!["minecraft:sunflower".to_string()]],
            "{label} break: the hook sees the whole plant's drop exactly once"
        );
        assert_eq!(
            got,
            vec!["minecraft:apple".to_string()],
            "{label} break: only the listener's replacement drops (no original flower)"
        );
        assert!(pair_is_air(&srv), "{label} break: both halves are gone");
    }
}

#[test]
fn a_keeping_drop_listener_drops_a_double_plant_flower_once() {
    for target_y in [202, 201] {
        let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
        install_drop_mode(&mut srv, DropBehavior::Keep);
        place_pair(&mut srv, "sunflower");
        let got = break_and_drops(&mut srv, BlockPos::new(2, target_y, 0));
        assert_eq!(
            got,
            vec!["minecraft:sunflower".to_string()],
            "y={target_y}: an unchanged listener must not duplicate the flower"
        );
        assert!(pair_is_air(&srv), "y={target_y}: both halves are gone");
    }
}

#[test]
fn a_cancelling_drop_listener_suppresses_the_companion_drop_too() {
    let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
    let seen = install_drop_mode(&mut srv, DropBehavior::Cancel);
    place_pair(&mut srv, "sunflower");
    let got = break_and_drops(&mut srv, BlockPos::new(2, 202, 0));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![vec!["minecraft:sunflower".to_string()]],
        "the vetoed hook still saw the merged companion drop"
    );
    assert!(got.is_empty(), "a cancelled drop leaves the ground empty, got {got:?}");
    assert!(pair_is_air(&srv), "both halves are gone");
}

#[test]
fn double_plant_drops_stay_vanilla_without_a_drop_listener() {
    for target_y in [202, 201] {
        let (mut srv, _c) = boot(beichen_player::GAMEMODE_SURVIVAL);
        place_pair(&mut srv, "sunflower");
        let got = break_and_drops(&mut srv, BlockPos::new(2, target_y, 0));
        assert_eq!(
            got,
            vec!["minecraft:sunflower".to_string()],
            "y={target_y}: no listener, the cascade drops the flower as before"
        );
        assert!(pair_is_air(&srv), "y={target_y}: both halves are gone");
    }
}

#[test]
fn creative_upper_half_breaks_never_reach_the_drop_hook() {
    let (mut srv, _c) = boot(beichen_player::GAMEMODE_CREATIVE);
    let seen = install_drop_mode(&mut srv, DropBehavior::Keep);
    for block in ["iron_door", "sunflower"] {
        place_pair(&mut srv, block);
        let got = break_and_drops(&mut srv, BlockPos::new(2, 202, 0));
        assert!(seen.lock().unwrap().is_empty(), "{block}: no creative drop hook");
        assert!(got.is_empty(), "{block}: no creative drops, got {got:?}");
        assert!(pair_is_air(&srv), "{block}: both halves are gone");
    }
}
