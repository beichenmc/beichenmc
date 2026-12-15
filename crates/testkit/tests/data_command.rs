//! `/data get|merge|modify|remove` over `block`, `entity` and `storage`
//! (`DataCommands`), driven through the real command dispatcher.
//!
//! Storage values live in `<world>/data/<ns>/command_storage.dat`
//! (`CommandStorage`, `SavedDataStorage`), so the
//! cross-instance case reads the file back with a fresh `CommandStorage`.

use beichen_player::entity::store::EntData;
use beichen_server::command::command_storage::CommandStorage;
use beichen_server::gameplay::{command_block, creaking_heart};
use beichen_server::level::LevelId;
use beichen_testkit::{FakeClient, TestServer};
use beichen_world::blocks::dir::UP;
use beichen_world::brushable::BrushOutcome;
use mc_data::math::BlockPos;
use mc_protocol::Identifier;
use mc_protocol::item::ItemStack;
use mc_protocol::packets::play_clientbound_world as wp;
use uuid::Uuid;

const ALEX: &str = "DataAlex";

fn boot() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, ALEX);
    srv.tp(ALEX, 0.5, 201.0, 0.5);
    srv.player_mut(ALEX).op_level = 4;
    c.sync(&mut srv, 4);
    (srv, c)
}

#[test]
fn villager_home_edits_survive_an_unrelated_merge_and_can_be_removed() {
    let (mut srv, _c) = boot();
    srv.cmd("summon minecraft:villager 0 201 0 {NoAI:1b,Tags:[\"resident\"]}");
    let target = "@e[tag=resident,limit=1]";
    let path = "Brain.memories.\"minecraft:home\"";
    let home = r#"{value:{pos:[I;8,69,-7],dimension:"minecraft:the_nether"}}"#;
    srv.cmd(&format!("data modify entity {target} {path} set value {home}"));
    srv.cmd(&format!("data merge entity {target} {{Silent:1b}}"));
    let out = srv.cmd(&format!("data get entity {target} {path}.value.dimension"));
    assert!(out.contains("minecraft:the_nether"), "{out}");
    srv.cmd(&format!("data remove entity {target} {path}"));
    let out = srv.cmd(&format!("execute if data entity {target} {path}"));
    assert_eq!(out, "Test failed");
}

/// `data merge storage` + `data get storage <id>` (whole compound).
#[test]
fn storage_merge_and_get_round_trip() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("data merge storage minecraft:test {a:1,b:\"x\"}");
    assert!(out.contains("Modified storage minecraft:test"), "{out}");

    let out = srv.cmd("data get storage minecraft:test");
    assert!(out.contains("Storage minecraft:test has the following contents:"), "{out}");
    assert!(out.contains("a: 1") && out.contains("b: \"x\""), "{out}");

    // `data get … <path>` prints the printed tag (`getPrintSuccess(Tag)`).
    let out = srv.cmd("data get storage minecraft:test a");
    assert!(out.contains("has the following contents: 1"), "{out}");

    // `get <path> <scale>` (`getNumeric`, DataCommands).
    let out = srv.cmd("data get storage minecraft:test a 2.5");
    assert!(out.contains("a in storage minecraft:test after scale factor of 2.50 is 2"), "{out}");

    // A path with no match is the nbt-path error (nothing_found).
    let out = srv.cmd("data get storage minecraft:test nope");
    assert!(out.contains("Found no elements matching nope"), "{out}");
}

/// A missing Unicode path is a normal command error, not a UTF-8 boundary panic.
/// Vanilla 26.3 RCON: `Found no elements matching é` (`NbtPathArgument`).
#[test]
fn unicode_missing_nbt_path_reports_the_failing_prefix() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("data get storage minecraft:unicode é.nope");
    assert_eq!(out, "Found no elements matching é");
}

/// `data modify storage … set|append|prepend|insert|merge` and `remove`.
#[test]
fn storage_modify_ops_match_vanilla() {
    let (mut srv, _c) = boot();
    srv.cmd("data merge storage minecraft:m {list:[1,2],obj:{k:1}}");

    // `set` (`DataCommands`).
    let out = srv.cmd("data modify storage minecraft:m obj.k set value 5");
    assert!(out.contains("Modified storage minecraft:m"), "{out}");
    assert!(srv.cmd("data get storage minecraft:m obj.k").contains("5"));

    // `append` / `prepend`.
    srv.cmd("data modify storage minecraft:m list append value 3");
    srv.cmd("data modify storage minecraft:m list prepend value 0");
    let out = srv.cmd("data get storage minecraft:m list");
    assert!(out.contains("[0, 1, 2, 3]"), "{out}");

    // `insert <index>`.
    srv.cmd("data modify storage minecraft:m list insert 2 value 9");
    assert!(srv.cmd("data get storage minecraft:m list").contains("[0, 1, 9, 2, 3]"));

    // `merge` and the unchanged refusal.
    srv.cmd("data modify storage minecraft:m obj merge value {j:2}");
    let out = srv.cmd("data get storage minecraft:m obj");
    assert!(out.contains("k: 5") && out.contains("j: 2"), "{out}");
    let out = srv.cmd("data modify storage minecraft:m obj merge value {j:2}");
    assert!(out.contains("Nothing changed"), "{out}");

    // `remove` and the unchanged refusal.
    let out = srv.cmd("data remove storage minecraft:m obj.j");
    assert!(out.contains("Modified storage minecraft:m"), "{out}");
    let out = srv.cmd("data remove storage minecraft:m obj.j");
    assert!(out.contains("Nothing changed"), "{out}");
}

/// `string` sources: `string … <start> [<end>]`
/// (`DataCommands`).
#[test]
fn storage_string_source_slices_substrings() {
    let (mut srv, _c) = boot();
    srv.cmd("data merge storage minecraft:s {txt:\"abcdef\",out:\"\"}");
    srv.cmd("data modify storage minecraft:s out set string storage minecraft:s txt");
    let out = srv.cmd("data get storage minecraft:s out");
    assert!(out.contains("\"abcdef\""), "{out}");
    srv.cmd("data modify storage minecraft:s out set string storage minecraft:s txt 1 3");
    assert!(srv.cmd("data get storage minecraft:s out").contains("\"bc\""));
    srv.cmd("data modify storage minecraft:s out set string storage minecraft:s txt -2");
    assert!(srv.cmd("data get storage minecraft:s out").contains("\"ef\""));
    // Out-of-range indices are `commands.data.modify.invalid_substring`.
    let out = srv.cmd("data modify storage minecraft:s out set string storage minecraft:s txt 4 2");
    assert!(out.contains("Invalid substring indices"), "{out}");
}

/// `entity` accessors: a player's NBT is readable, never writable
/// (`EntityDataAccessor`).
#[test]
fn entity_data_reads_players_and_refuses_writes() {
    let (mut srv, _c) = boot();
    let out = srv.cmd(&format!("data get entity {ALEX} Health"));
    assert!(out.contains(&format!("{ALEX} has the following entity data: 20.0f")), "{out}");

    let out = srv.cmd(&format!("data get entity {ALEX} Pos"));
    assert!(out.contains("has the following entity data: [0.5d, 201.0d, 0.5d]"), "{out}");

    let out = srv.cmd(&format!("data get entity {ALEX} foodLevel"));
    assert!(out.contains("has the following entity data: 20"), "{out}");

    let out = srv.cmd(&format!("data get entity {ALEX} nope"));
    assert!(out.contains("Found no elements matching nope"), "{out}");

    let out = srv.cmd(&format!("data merge entity {ALEX} {{Health:5.0f}}"));
    assert!(out.contains("Unable to modify player data"), "{out}");
}

/// A summoned mob's NBT is writable through the persistence codec, and the
/// live entity picks the write up (`EntityDataAccessor.setData`).
#[test]
fn entity_data_writes_mobs() {
    let (mut srv, _c) = boot();
    let out = srv.cmd("summon minecraft:pig 2.5 201.0 2.5 {NoAI:1b}");
    assert!(out.contains("Summoned"), "{out}");
    let pig = srv
        .server
        .worlds.levels
        .iter()
        .flat_map(|l| l.entities.iter())
        .find(|e| e.kind.type_name() == "minecraft:pig")
        .map(|e| e.eid)
        .expect("pig summoned");

    let out = srv.cmd(&format!("data modify entity {pig} Health set value 3.0f"));
    assert!(out.contains("Modified entity data"), "{out}");
    let live = srv.server.entity_of(pig).expect("still alive");
    match &live.data {
        beichen_player::entity::store::EntData::Mob(mob) => {
            assert_eq!(mob.living.health, 3.0, "the live mob must see the write");
        }
        _ => panic!("expected a mob"),
    }
    let out = srv.cmd(&format!("data get entity {pig} Health"));
    assert!(out.contains("3.0f"), "{out}");
}

/// `block` accessors: a block entity's NBT round-trips, and a non-BE block
/// is `commands.data.block.invalid` (vanilla's own rule for `data get block`).
#[test]
fn block_data_round_trips_a_block_entity() {
    let (mut srv, _c) = boot();
    srv.cmd("setblock 4 201 4 minecraft:chest");
    let out = srv.cmd("data merge block 4 201 4 {CustomName:'{\"text\":\"Box\"}'}");
    assert!(out.contains("Modified block data of 4, 201, 4"), "{out}");

    let out = srv.cmd("data get block 4 201 4");
    assert!(out.contains("4, 201, 4 has the following block data:"), "{out}");
    assert!(out.contains("id: \"minecraft:chest\""), "{out}");

    let out = srv.cmd("data get block 4 201 4 x");
    assert!(out.contains("has the following block data: 4"), "{out}");

    // A plain solid block has no block entity.
    srv.cmd("setblock 4 201 5 minecraft:stone");
    let out = srv.cmd("data get block 4 201 5");
    assert!(out.contains("The target block is not a block entity"), "{out}");
}

fn pos_args(pos: BlockPos) -> String {
    format!("{} {} {}", pos.x, pos.y, pos.z)
}

fn merge_block(srv: &mut TestServer, pos: BlockPos, nbt: &str) -> String {
    let out = srv.cmd(&format!("data merge block {} {nbt}", pos_args(pos)));
    assert!(out.contains("Modified block data"), "{out}");
    out
}

fn set_comparator(srv: &mut TestServer, pos: BlockPos, facing: &str) {
    srv.cmd(&format!(
        "setblock {} minecraft:comparator[facing={facing},mode=compare,powered=false]",
        pos_args(pos)
    ));
}

fn comparator_output(srv: &TestServer, pos: BlockPos) -> i32 {
    srv.server
        .overworld()
        .world
        .block_entity(pos)
        .and_then(|tag| tag.get_int("OutputSignal"))
        .unwrap_or(0)
}

fn uuid_snbt(uuid: Uuid) -> String {
    let value = uuid.as_u128();
    let parts = [
        (value >> 96) as u32 as i32,
        (value >> 64) as u32 as i32,
        (value >> 32) as u32 as i32,
        value as u32 as i32,
    ];
    format!(
        "[I;{}]",
        parts
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// `BlockDataAccessor.setData` loads the live decorated pot, including its held item,
/// sherds and pending table (`DecoratedPotBlockEntity.loadAdditional`).
#[test]
fn data_merge_refreshes_decorated_pot() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 4);
    srv.cmd(&format!(
        "setblock {} minecraft:decorated_pot",
        pos_args(pos)
    ));
    set_comparator(&mut srv, BlockPos::new(5, 201, 4), "west");
    c.clear_journal();
    merge_block(
        &mut srv,
        pos,
        "{item:{id:\"minecraft:emerald\",count:3},sherds:{back:{id:\"minecraft:archer_pottery_sherd\",count:1}}}",
    );
    {
        let world = &srv.server.overworld().world;
        let pot = world.decorated_pot(pos).expect("live decorated pot");
        assert_eq!(
            pot.item().item.name(),
            "minecraft:emerald",
            "the live pot sees the merged item"
        );
        assert_eq!(pot.item().count, 3);
        assert_eq!(
            pot.decorations().sides[0]
                .as_ref()
                .map(|stack| stack.item.name()),
            Some("minecraft:archer_pottery_sherd"),
            "the live pot sees the merged sherd"
        );
    }
    c.barrier(&mut srv);
    let packet = c
        .all::<wp::BlockEntityData>()
        .into_iter()
        .rev()
        .find(|packet| packet.pos == pos)
        .expect("sendBlockUpdated broadcasts the pot update tag");
    assert_eq!(
        packet
            .tag
            .get_compound("item")
            .and_then(|item| item.get_str("id")),
        Some("minecraft:emerald")
    );
    srv.tick_n(4);
    assert_eq!(
        comparator_output(&srv, BlockPos::new(5, 201, 4)),
        1,
        "setChanged pulses the pot comparator (3/64 emeralds = signal 1)"
    );
    assert!(
        srv.cmd(&format!("data get block {} item.count", pos_args(pos)))
            .contains("3")
    );

    merge_block(
        &mut srv,
        pos,
        "{LootTable:\"minecraft:archaeology/desert_well\",LootTableSeed:7L,item:{id:\"minecraft:diamond\",count:1}}",
    );
    assert_eq!(
        srv.server
            .overworld()
            .world
            .decorated_pot(pos)
            .and_then(|pot| pot.loot_table_pending()),
        Some(("minecraft:archaeology/desert_well", 7)),
        "the merged table replaces the held item until its first read"
    );
    assert!(
        srv.cmd(&format!("data get block {} LootTableSeed", pos_args(pos)))
            .contains("7L")
    );
    c.sync(&mut srv, 2);
    c.dig(&mut srv, pos, UP);
    srv.tick_until("the merged pot loot table rolls on break", 400, |server| {
        server.overworld().entities.iter().any(|entity| {
            matches!(&entity.data, EntData::Item { stack, .. } if stack.item.name() != "minecraft:decorated_pot")
        })
    });
}

/// `ChiseledBookShelfBlockEntity.loadAdditional` restores books and the last slot, but
/// does not call `updateState`; `slot_N_occupied` therefore stays as it was.
#[test]
fn data_merge_refreshes_chiseled_bookshelf() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(6, 201, 4);
    srv.cmd(&format!(
        "setblock {} minecraft:chiseled_bookshelf",
        pos_args(pos)
    ));
    set_comparator(&mut srv, BlockPos::new(7, 201, 4), "west");
    merge_block(
        &mut srv,
        pos,
        "{Items:[{Slot:0b,id:\"minecraft:book\",count:1},{Slot:3b,id:\"minecraft:written_book\",count:1}],last_interacted_slot:3}",
    );
    {
        let world = &srv.server.overworld().world;
        let shelf = world
            .chiseled_bookshelf(pos)
            .expect("live chiseled bookshelf");
        assert_eq!(shelf.slot_items()[0].item.name(), "minecraft:book");
        assert_eq!(shelf.slot_items()[3].item.name(), "minecraft:written_book");
        assert_eq!(shelf.last_interacted_slot(), 3);
        assert_eq!(
            beichen_world::blocks::prop(world.block_state(pos), "slot_0_occupied"),
            Some("false"),
            "loadAdditional does not recompute occupancy blockstate"
        );
    }
    srv.tick_n(4);
    assert_eq!(
        comparator_output(&srv, BlockPos::new(7, 201, 4)),
        4,
        "last_interacted_slot + 1"
    );
    let out = srv.cmd(&format!(
        "data get block {} last_interacted_slot",
        pos_args(pos)
    ));
    assert!(out.contains("3"), "{out}");
}

/// `ShelfBlockEntity.loadAdditional` restores all three slots and alignment, and
/// `BlockDataAccessor.setData` sends its `getUpdateTag` to chunk trackers.
#[test]
fn data_merge_refreshes_shelf_and_broadcasts_update() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(8, 201, 4);
    srv.cmd(&format!("setblock {} minecraft:oak_shelf", pos_args(pos)));
    set_comparator(&mut srv, BlockPos::new(8, 201, 5), "north");
    c.clear_journal();
    merge_block(
        &mut srv,
        pos,
        "{Items:[{Slot:0b,id:\"minecraft:book\",count:1},{Slot:2b,id:\"minecraft:emerald\",count:2}],align_items_to_bottom:1b}",
    );
    {
        let shelf = srv
            .server
            .overworld()
            .world
            .shelf_entity(pos)
            .expect("live shelf");
        assert!(shelf.slot_filled(0));
        assert!(!shelf.slot_filled(1));
        assert!(shelf.slot_filled(2));
        assert!(shelf.align_items_to_bottom());
    }
    c.barrier(&mut srv);
    let packet = c
        .all::<wp::BlockEntityData>()
        .into_iter()
        .rev()
        .find(|packet| packet.pos == pos)
        .expect("sendBlockUpdated broadcasts the shelf update tag");
    assert_eq!(
        packet.tag.get_list("Items").map(|items| items.len()),
        Some(2)
    );
    assert_eq!(packet.tag.get_byte("align_items_to_bottom"), Some(1));
    srv.tick_n(4);
    assert_eq!(
        comparator_output(&srv, BlockPos::new(8, 201, 5)),
        5,
        "slots 0 and 2 set bits 1 and 4"
    );
    assert!(
        srv.cmd(&format!(
            "data get block {} align_items_to_bottom",
            pos_args(pos)
        ))
        .contains("1b")
    );
}

#[test]
fn data_merge_refreshes_brushable() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:suspicious_sand",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{item:{id:\"minecraft:diamond\",count:1}}");
    assert_eq!(
        srv.server
            .overworld()
            .world
            .brushable(pos)
            .expect("live brushable")
            .item()
            .item
            .name(),
        "minecraft:diamond"
    );
    c.clear_journal();
    merge_block(
        &mut srv,
        pos,
        "{LootTable:\"minecraft:archaeology/desert_well\",LootTableSeed:9L}",
    );
    let brushable = srv
        .server
        .overworld()
        .world
        .brushable(pos)
        .expect("live brushable");
    assert_eq!(
        brushable.loot_table(),
        Some("minecraft:archaeology/desert_well")
    );
    assert_eq!(brushable.loot_table_seed(), 9);
    assert!(
        brushable.item().is_empty(),
        "a pending table replaces the buried item on load"
    );
    c.barrier(&mut srv);
    let packet = c
        .all::<wp::BlockEntityData>()
        .into_iter()
        .rev()
        .find(|packet| packet.pos == pos)
        .expect("brushable update packet");
    assert!(
        packet.tag.get("item").is_none(),
        "a pending table clears the live item in the update tag"
    );
    assert!(
        srv.cmd(&format!("data get block {} LootTable", pos_args(pos)))
            .contains("desert_well")
    );
}

#[test]
fn data_merge_refreshes_creaking_heart() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 12);
    srv.cmd(&format!(
        "setblock {} minecraft:creaking_heart[axis=y,creaking_heart_state=dormant,natural=false]",
        pos_args(pos)
    ));
    srv.cmd("summon minecraft:creaking 4.5 201.0 12.5 {NoAI:1b}");
    let uuid = srv
        .server
        .overworld()
        .entities
        .iter()
        .find(|entity| entity.kind.type_name() == "minecraft:creaking")
        .map(|entity| entity.uuid)
        .expect("live creaking protector");
    merge_block(&mut srv, pos, &format!("{{creaking:{}}}", uuid_snbt(uuid)));
    let heart = srv
        .server
        .overworld()
        .world
        .creaking_heart(pos)
        .expect("live creaking heart");
    assert_eq!(heart.creaking, Some(uuid));
    assert_eq!(
        creaking_heart::analog_output_signal(&srv.server, LevelId::OVERWORLD, pos),
        15,
        "the same-level Creaking UUID resolves as the protector"
    );
    assert!(
        srv.cmd(&format!("data get block {} creaking", pos_args(pos)))
            .contains("[I;")
    );
}

/// `BlockDataAccessor.getData` saves the live command block before an unrelated merge.
#[test]
fn data_merge_preserves_live_command_block_result() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:command_block",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{Command:\"time set 1000\",SuccessCount:0,TrackOutput:1b}",
    );
    assert!(command_block::perform_command(
        &mut srv.server,
        LevelId::OVERWORLD,
        pos
    ));
    let before = srv
        .server
        .overworld()
        .world
        .command_block(pos)
        .expect("command block")
        .clone();
    assert_eq!(before.success_count, 1);
    assert!(before.last_output.is_some());

    merge_block(&mut srv, pos, "{CustomName:'{\"text\":\"kept\"}'}");
    let after = srv
        .server
        .overworld()
        .world
        .command_block(pos)
        .expect("command block");
    assert_eq!(
        after.success_count, before.success_count,
        "an unrelated merge keeps the live result"
    );
    assert_eq!(
        after.last_output, before.last_output,
        "an unrelated merge keeps the live output"
    );
    assert!(
        srv.cmd(&format!("data get block {} SuccessCount", pos_args(pos)))
            .contains("1")
    );
}

/// `CommandBlockEntity.loadAdditional` calls `setAutomatic`, whose false→true edge schedules the first run.
#[test]
fn data_merge_schedules_command_block_auto() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:command_block",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{Command:\"time set 2000\",auto:1b}");
    srv.tick_n(3);
    let block = srv
        .server
        .overworld()
        .world
        .command_block(pos)
        .expect("command block");
    assert!(block.auto);
    assert_eq!(
        block.success_count, 1,
        "enabling auto through data schedules the first execution"
    );
    assert!(block.last_execution >= 0);
}

/// `BrushableBlockEntity.loadAdditional` leaves brush progress and cooldown untouched.
#[test]
fn data_merge_preserves_transient_brushable_state() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:suspicious_sand",
        pos_args(pos)
    ));
    {
        let brushable = srv
            .server
            .overworld_mut()
            .world
            .brushable_mut(pos)
            .expect("brushable");
        for game_time in [0, 20, 40] {
            brushable.brush(game_time, 0, &mut |_, _| {
                beichen_world::items_nbt::empty_stack()
            });
        }
    }
    merge_block(&mut srv, pos, "{hit_direction:1b}");
    let brushable = srv
        .server
        .overworld_mut()
        .world
        .brushable_mut(pos)
        .expect("brushable");
    assert_eq!(
        brushable.brush_count(),
        3,
        "loadAdditional does not reset brushCount"
    );
    assert!(
        matches!(
            brushable.brush(41, 0, &mut |_, _| beichen_world::items_nbt::empty_stack()),
            BrushOutcome::Cooling
        ),
        "loadAdditional does not reset coolDownEndsAtTick"
    );
}

/// Gateway cooldown and heart runtime counters are not fields read by `loadAdditional`.
#[test]
fn data_merge_preserves_transient_gateway_and_heart_state() {
    let (mut srv, _c) = boot();
    let gateway_pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:end_gateway",
        pos_args(gateway_pos)
    ));
    srv.server
        .overworld_mut()
        .world
        .end_gateway_mut(gateway_pos)
        .expect("gateway")
        .teleport_cooldown = 7;
    merge_block(&mut srv, gateway_pos, "{CustomName:'{\"text\":\"kept\"}'}");
    assert_eq!(
        srv.server
            .overworld()
            .world
            .end_gateway(gateway_pos)
            .expect("gateway")
            .teleport_cooldown,
        7,
        "loadAdditional leaves teleportCooldown untouched"
    );

    let heart_pos = BlockPos::new(4, 201, 12);
    srv.cmd(&format!(
        "setblock {} minecraft:creaking_heart[axis=y,creaking_heart_state=dormant,natural=false]",
        pos_args(heart_pos)
    ));
    {
        let heart = srv
            .server
            .overworld_mut()
            .world
            .creaking_heart_mut(heart_pos)
            .expect("heart");
        heart.ticks_existed = 9;
        heart.ticker = 11;
        heart.emitter = 13;
        heart.emitter_target = Some(mc_data::math::Vec3::new(4.5, 201.0, 12.5));
        heart.output_signal = 5;
    }
    merge_block(&mut srv, heart_pos, "{CustomName:'{\"text\":\"kept\"}'}");
    {
        let heart = srv
            .server
            .overworld()
            .world
            .creaking_heart(heart_pos)
            .expect("heart");
        assert_eq!(heart.ticks_existed, 9);
        assert_eq!(heart.ticker, 11);
        assert_eq!(heart.emitter, 13);
        assert_eq!(heart.output_signal, 5);
    }

    let uuid = srv
        .server
        .players.players
        .values()
        .next()
        .expect("player")
        .identity
        .uuid;
    merge_block(
        &mut srv,
        heart_pos,
        &format!("{{creaking:{}}}", uuid_snbt(uuid)),
    );
    let heart = srv
        .server
        .overworld()
        .world
        .creaking_heart(heart_pos)
        .expect("heart");
    assert_eq!(heart.creaking, Some(uuid));
    assert_eq!(
        heart.ticks_existed, 0,
        "setCreakingInfo(UUID) resets only the grace counter"
    );
    assert_eq!(heart.ticker, 11);
    assert_eq!(heart.emitter, 13);
    assert_eq!(heart.output_signal, 5);
}

/// A pot whose pending table already rolled must merge from its live held item, not the stored table.
#[test]
fn data_merge_preserves_rolled_pot_loot() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 4);
    srv.cmd(&format!(
        "setblock {} minecraft:decorated_pot",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{LootTable:\"minecraft:archaeology/desert_well\",LootTableSeed:7L}",
    );
    let rolled = ItemStack {
        item: mc_data::item::Item::from_name("minecraft:emerald").expect("emerald"),
        count: 2,
        patch: Default::default(),
    };
    srv.server
        .overworld_mut()
        .world
        .decorated_pot_mut(pos)
        .expect("pot")
        .finish_loot_table(rolled);
    merge_block(&mut srv, pos, "{CustomName:'{\"text\":\"kept\"}'}");
    let pot = srv
        .server
        .overworld()
        .world
        .decorated_pot(pos)
        .expect("pot");
    assert_eq!(
        pot.loot_table_pending(),
        None,
        "the live roll cleared the pending table"
    );
    assert_eq!(pot.item().item.name(), "minecraft:emerald");
    assert_eq!(pot.item().count, 2);
}

/// Sensor listener countdowns are live state and must be the merge base.
#[test]
fn data_merge_preserves_live_sensor_state() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_sensor[sculk_sensor_phase=active]",
        pos_args(pos)
    ));
    srv.server
        .overworld_mut()
        .world
        .sculk_sensor_mut(pos)
        .expect("sensor")
        .vibration
        .travel_time_in_ticks = 9;
    merge_block(&mut srv, pos, "{CustomName:'{\"text\":\"kept\"}'}");
    assert_eq!(
        srv.server
            .overworld()
            .world
            .sculk_sensor(pos)
            .expect("sensor")
            .vibration
            .travel_time_in_ticks,
        9
    );
}

/// Catalyst cursor charges are live state and must be the merge base.
#[test]
fn data_merge_preserves_live_catalyst_state() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{cursors:[{pos:[I;1,2,3],charge:1}]}");
    srv.server
        .overworld_mut()
        .world
        .sculk_catalyst_mut(pos)
        .expect("catalyst")
        .cursors[0]
        .charge = 99;
    merge_block(&mut srv, pos, "{CustomName:'{\"text\":\"kept\"}'}");
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("catalyst");
    assert_eq!(catalyst.cursors[0].charge, 99);
}

/// `SculkSpreader.load` rejects a cursor list above vanilla's 32-entry limit.
#[test]
fn data_merge_rejects_oversized_catalyst_cursor_list() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    let cursors = (0..33)
        .map(|i| format!("{{pos:{{x:{i},y:2,z:3}},charge:1}}"))
        .collect::<Vec<_>>()
        .join(",");
    merge_block(&mut srv, pos, &format!("{{cursors:[{cursors}]}}"));
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("catalyst");
    assert!(
        catalyst.cursors.is_empty(),
        "a 33-entry list is rejected as a whole"
    );
}

/// A protector UUID resolves only in the heart's own level and only for a Creaking.
#[test]
fn data_merge_creaking_protector_uuid_is_level_local() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 12);
    srv.cmd(&format!(
        "setblock {} minecraft:creaking_heart[axis=y,creaking_heart_state=dormant,natural=false]",
        pos_args(pos)
    ));
    srv.cmd(
        "execute in minecraft:the_nether run summon minecraft:creaking 4.5 201.0 12.5 {NoAI:1b}",
    );
    let uuid = srv
        .server
        .level(LevelId(1))
        .entities
        .iter()
        .find(|entity| entity.kind.type_name() == "minecraft:creaking")
        .map(|entity| entity.uuid)
        .expect("nether creaking");
    merge_block(&mut srv, pos, &format!("{{creaking:{}}}", uuid_snbt(uuid)));
    assert_eq!(
        creaking_heart::analog_output_signal(&srv.server, LevelId::OVERWORLD, pos),
        0,
        "a Creaking in another dimension is not this heart's protector"
    );
}

#[test]
fn data_merge_refreshes_command_block() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:command_block",
        pos_args(pos)
    ));
    set_comparator(&mut srv, BlockPos::new(5, 201, 8), "west");
    merge_block(
        &mut srv,
        pos,
        "{Command:\"say refreshed\",SuccessCount:9,TrackOutput:0b}",
    );
    {
        let block = srv
            .server
            .overworld()
            .world
            .command_block(pos)
            .expect("live command block");
        assert_eq!(block.command, "say refreshed");
        assert_eq!(block.success_count, 9);
        assert!(!block.track_output);
    }
    srv.tick_n(12);
    assert_eq!(comparator_output(&srv, BlockPos::new(5, 201, 8)), 9);
    assert!(
        srv.cmd(&format!("data get block {} Command", pos_args(pos)))
            .contains("say refreshed")
    );
}

#[test]
fn data_merge_refreshes_end_gateway() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:end_gateway", pos_args(pos)));
    merge_block(
        &mut srv,
        pos,
        "{Age:250L,exit_portal:[I;12,70,13],ExactTeleport:1b}",
    );
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("live end gateway");
    assert_eq!(gateway.age, 250);
    assert!(!gateway.is_spawning(), "the restored Age has elapsed");
    assert_eq!(gateway.exit_portal, Some(BlockPos::new(12, 70, 13)));
    assert!(gateway.exact_teleport);
    assert!(
        srv.cmd(&format!("data get block {} Age", pos_args(pos)))
            .contains("250")
    );
}

#[test]
fn data_merge_refreshes_potent_sulfur() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:potent_sulfur",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{countdown:17}");
    assert_eq!(
        srv.server
            .overworld()
            .world
            .potent_sulfur(pos)
            .expect("live potent sulfur")
            .waiting_countdown,
        17
    );
    assert!(
        srv.cmd(&format!("data get block {} countdown", pos_args(pos)))
            .contains("17")
    );
}

#[test]
fn data_merge_refreshes_sculk_sensor() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_sensor[sculk_sensor_phase=active]",
        pos_args(pos)
    ));
    set_comparator(&mut srv, BlockPos::new(5, 201, 8), "west");
    merge_block(
        &mut srv,
        pos,
        "{listener:{event_delay:5},last_vibration_frequency:7}",
    );
    {
        let sensor = srv
            .server
            .overworld()
            .world
            .sculk_sensor(pos)
            .expect("live sculk sensor");
        assert_eq!(sensor.last_vibration_frequency, 7);
        assert_eq!(sensor.vibration.travel_time_in_ticks, 5);
    }
    srv.tick_n(12);
    assert_eq!(comparator_output(&srv, BlockPos::new(5, 201, 8)), 7);
    assert!(
        srv.cmd(&format!(
            "data get block {} last_vibration_frequency",
            pos_args(pos)
        ))
        .contains("7")
    );
}

#[test]
fn data_merge_refreshes_sculk_shrieker() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_shrieker",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{listener:{event_delay:6},warning_level:4}");
    let shrieker = srv
        .server
        .overworld()
        .world
        .sculk_shriekers
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, shrieker)| shrieker)
        .expect("live sculk shrieker");
    assert_eq!(shrieker.warning_level, 4);
    assert_eq!(shrieker.vibration.travel_time_in_ticks, 6);
    assert!(
        srv.cmd(&format!("data get block {} warning_level", pos_args(pos)))
            .contains("4")
    );
}

#[test]
fn data_merge_refreshes_sculk_catalyst() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{cursors:[{pos:[I;1,2,3],charge:42,decay_delay:1,update_delay:2,facings:[\"north\",\"south\"]},{pos:[I;4,5,6]}]}",
    );
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("live sculk catalyst");
    assert_eq!(catalyst.cursors.len(), 2);
    let cursor = catalyst.cursors[0];
    assert_eq!(cursor.pos, BlockPos::new(1, 2, 3));
    assert_eq!(cursor.charge, 42);
    assert_eq!(cursor.update_delay, 2);
    assert_eq!(cursor.facings, Some((1 << 2) | (1 << 3)));
    let out = srv.cmd(&format!("data get block {} cursors", pos_args(pos)));
    assert!(out.contains("pos: [I; 1, 2, 3]"), "{out}");
    assert!(out.contains("facings: [\"north\", \"south\"]"), "{out}");
    assert!(!out.contains("charge: 0"), "{out}");
    assert!(!out.contains("decay_delay: 1"), "{out}");
    assert!(!out.contains("update_delay: 0"), "{out}");
    assert!(!out.contains("facings: -1"), "{out}");
}

/// `SculkSpreader.load` discards the whole cursor list when any entry fails its codec.
#[test]
fn data_merge_rejects_any_invalid_catalyst_cursor() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{cursors:[{pos:[I;1,2,3],charge:1},{bogus:1}]}",
    );
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("catalyst");
    assert!(
        catalyst.cursors.is_empty(),
        "one invalid cursor rejects the whole list"
    );
}

/// B5's legacy gateway tag and vanilla's current tag both reload without losing age or exit.
#[test]
fn data_merge_gateway_loads_legacy_and_vanilla_saves() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:end_gateway", pos_args(pos)));
    let reload = |srv: &mut TestServer, tag: mc_nbt::Compound| {
        let world = &mut srv.server.overworld_mut().world;
        world.remove_end_gateway(pos);
        world.set_block_entity(pos, tag);
        world.ensure_end_gateway(pos);
    };

    let mut legacy = mc_nbt::Compound::new();
    legacy.put_str("id", "minecraft:end_gateway");
    legacy.put_int("x", pos.x);
    legacy.put_int("y", pos.y);
    legacy.put_int("z", pos.z);
    legacy.put_int("Age", 250);
    let mut exit = mc_nbt::Compound::new();
    exit.put_int("X", 12);
    exit.put_int("Y", 70);
    exit.put_int("Z", 13);
    legacy.insert("exit_portal", mc_nbt::Tag::Compound(exit));
    reload(&mut srv, legacy);
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("legacy gateway");
    assert_eq!(gateway.age, 250);
    assert_eq!(gateway.exit_portal, Some(BlockPos::new(12, 70, 13)));

    let mut vanilla = mc_nbt::Compound::new();
    vanilla.put_str("id", "minecraft:end_gateway");
    vanilla.put_int("x", pos.x);
    vanilla.put_int("y", pos.y);
    vanilla.put_int("z", pos.z);
    vanilla.put_long("Age", 5_000_000_000);
    vanilla.insert("exit_portal", mc_nbt::Tag::IntArray(vec![20, 80, 24]));
    reload(&mut srv, vanilla);
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("vanilla gateway");
    assert_eq!(gateway.age, 5_000_000_000);
    assert_eq!(gateway.exit_portal, Some(BlockPos::new(20, 80, 24)));
}

/// B5's legacy catalyst cursor shape loads every cursor instead of clearing the list.
#[test]
fn data_merge_loads_legacy_catalyst_cursors() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{cursors:[{pos:{x:1,y:2,z:3},charge:7,facings:12},{pos:{x:4,y:5,z:6},charge:8,facings:-1}]}",
    );
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("catalyst");
    assert_eq!(catalyst.cursors.len(), 2);
    assert_eq!(catalyst.cursors[0].pos, BlockPos::new(1, 2, 3));
    assert_eq!(catalyst.cursors[0].facings, Some(12));
    assert_eq!(catalyst.cursors[1].pos, BlockPos::new(4, 5, 6));
    assert_eq!(catalyst.cursors[1].facings, None);
}

/// An empty facing set survives save/reload and is distinct from an absent facing set.
#[test]
fn data_merge_preserves_empty_catalyst_facings() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:sculk_catalyst",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{cursors:[{pos:[I;1,2,3],facings:[]},{pos:[I;4,5,6]}]}",
    );
    let catalyst = srv
        .server
        .overworld()
        .world
        .sculk_catalysts
        .iter()
        .find(|(at, _)| *at == pos)
        .map(|(_, catalyst)| catalyst)
        .expect("catalyst");
    assert_eq!(catalyst.cursors.len(), 2);
    assert_eq!(catalyst.cursors[0].facings, Some(0));
    assert_eq!(catalyst.cursors[1].facings, None);
    let out = srv.cmd(&format!("data get block {} cursors", pos_args(pos)));
    assert!(out.contains("facings: []"), "{out}");
}

/// Gateway `Age` is a long and `exit_portal` uses `BlockPos.CODEC`'s int-array shape.
#[test]
fn data_merge_gateway_uses_vanilla_nbt_shapes() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:end_gateway", pos_args(pos)));
    merge_block(&mut srv, pos, "{Age:5000000000L,exit_portal:[I;12,70,13]}");
    let gateway = srv
        .server
        .overworld()
        .world
        .end_gateway(pos)
        .expect("gateway");
    assert_eq!(gateway.age, 5_000_000_000);
    assert_eq!(gateway.exit_portal, Some(BlockPos::new(12, 70, 13)));
    let out = srv.cmd(&format!("data get block {}", pos_args(pos)));
    assert!(out.contains("Age: 5000000000L"), "{out}");
    assert!(out.contains("exit_portal: [I; 12, 70, 13]"), "{out}");
}

/// `BeaconBlockEntity.saveAdditional` always writes `Levels`.
#[test]
fn data_get_beacon_includes_levels() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:beacon", pos_args(pos)));
    srv.server
        .overworld_mut()
        .world
        .beacon_mut(pos)
        .expect("beacon")
        .levels = 4;
    let out = srv.cmd(&format!("data get block {} Levels", pos_args(pos)));
    assert!(out.contains("has the following block data: 4"), "{out}");
}

/// `hit_direction` belongs to the brushable update tag, not its saved/cloned data.
#[test]
fn data_merge_brushable_hit_direction_is_packet_only() {
    let (mut srv, mut c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:suspicious_sand",
        pos_args(pos)
    ));
    c.clear_journal();
    merge_block(
        &mut srv,
        pos,
        "{hit_direction:1b,item:{id:\"minecraft:diamond\",count:1}}",
    );
    let out = srv.cmd(&format!("data get block {} hit_direction", pos_args(pos)));
    assert!(
        out.contains("Found no elements matching hit_direction"),
        "{out}"
    );
    c.barrier(&mut srv);
    let packet = c
        .all::<wp::BlockEntityData>()
        .into_iter()
        .rev()
        .find(|packet| packet.pos == pos)
        .expect("brushable update packet");
    assert_eq!(packet.tag.get_byte("hit_direction"), Some(1));
    assert_eq!(
        packet
            .tag
            .get_compound("item")
            .and_then(|item| item.get_str("id")),
        Some("minecraft:diamond")
    );
}

/// `PotentSulfurBlockEntity.loadAdditional` leaves the live countdown alone when the key is absent.
#[test]
fn data_remove_sulfur_countdown_keeps_live_value() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:potent_sulfur",
        pos_args(pos)
    ));
    merge_block(&mut srv, pos, "{countdown:17}");
    let out = srv.cmd(&format!("data remove block {} countdown", pos_args(pos)));
    assert!(out.contains("Modified block data"), "{out}");
    assert_eq!(
        srv.server
            .overworld()
            .world
            .potent_sulfur(pos)
            .expect("sulfur")
            .waiting_countdown,
        17
    );
}

/// `ContainerHelper.saveAllItems(..., false)` omits an empty shulker's `Items`.
#[test]
fn data_get_empty_shulker_omits_items() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:shulker_box", pos_args(pos)));
    let out = srv.cmd(&format!("data get block {}", pos_args(pos)));
    assert!(!out.contains("Items:"), "{out}");
}

/// `RandomizableContainer.trySaveLootTable` omits a zero `LootTableSeed`.
#[test]
fn data_get_pot_omits_zero_loot_table_seed() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:decorated_pot",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{LootTable:\"minecraft:archaeology/desert_well\",LootTableSeed:0L}",
    );
    let out = srv.cmd(&format!("data get block {}", pos_args(pos)));
    assert!(out.contains("LootTable:"), "{out}");
    assert!(!out.contains("LootTableSeed:"), "{out}");
}

/// Vault `key_item` and `display_item` are lenient optional fields and disappear when empty.
#[test]
fn data_get_vault_omits_empty_items() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:vault", pos_args(pos)));
    {
        let vault = srv
            .server
            .overworld_mut()
            .world
            .vault_mut(pos)
            .expect("vault");
        vault.config.key_item = beichen_world::items_nbt::empty_stack();
        vault.shared.display_item = beichen_world::items_nbt::empty_stack();
    }
    let out = srv.cmd(&format!("data get block {}", pos_args(pos)));
    assert!(!out.contains("key_item:"), "{out}");
    assert!(!out.contains("display_item:"), "{out}");
    assert!(!out.contains("loot_table:"), "{out}");
    assert!(!out.contains("activation_range:"), "{out}");
    assert!(!out.contains("deactivation_range:"), "{out}");
    assert!(!out.contains("connected_players:"), "{out}");
    assert!(!out.contains("connected_particles_range:"), "{out}");
    assert!(!out.contains("rewarded_players:"), "{out}");
    assert!(!out.contains("state_updating_resumes_at:"), "{out}");
    assert!(!out.contains("items_to_eject:"), "{out}");
    assert!(!out.contains("total_ejections_needed:"), "{out}");
}

/// `TrialSpawner.FullConfig` uses defaulted optional fields; a default spawner omits them.
#[test]
fn data_get_default_trial_spawner_omits_config_defaults() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:trial_spawner",
        pos_args(pos)
    ));
    let out = srv.cmd(&format!("data get block {}", pos_args(pos)));
    assert!(!out.contains("normal_config:"), "{out}");
    assert!(!out.contains("ominous_config:"), "{out}");
    assert!(!out.contains("target_cooldown_length:"), "{out}");
    assert!(!out.contains("required_player_range:"), "{out}");
    assert!(!out.contains("registered_players:"), "{out}");
    assert!(!out.contains("current_mobs:"), "{out}");
    assert!(!out.contains("cooldown_ends_at:"), "{out}");
    assert!(!out.contains("next_mob_spawns_at:"), "{out}");
    assert!(!out.contains("total_mobs_spawned:"), "{out}");
}

/// Trial spawners reload through `World::replace_block_entity`, the shared
/// runtime refresh behind `/data`.
#[test]
fn data_merge_refreshes_trial_spawner_via_generic_reload() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!(
        "setblock {} minecraft:trial_spawner",
        pos_args(pos)
    ));
    merge_block(
        &mut srv,
        pos,
        "{required_player_range:3,target_cooldown_length:99}",
    );
    let spawner = srv
        .server
        .overworld()
        .world
        .trial_spawner(pos)
        .expect("live trial spawner");
    assert_eq!(spawner.required_player_range, 3);
    assert_eq!(spawner.target_cooldown_length, 99);
    assert!(
        srv.cmd(&format!(
            "data get block {} required_player_range",
            pos_args(pos)
        ))
        .contains("3")
    );
}

/// Vaults reload through `World::replace_block_entity`, the shared runtime
/// refresh behind `/data`.
#[test]
fn data_merge_refreshes_vault_via_generic_reload() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:vault", pos_args(pos)));
    merge_block(
        &mut srv,
        pos,
        "{config:{activation_range:2.0d,deactivation_range:3.0d}}",
    );
    let vault = srv.server.overworld().world.vault(pos).expect("live vault");
    assert_eq!(vault.config.activation_range, 2.0);
    assert_eq!(vault.config.deactivation_range, 3.0);
    assert!(
        srv.cmd(&format!(
            "data get block {} config.activation_range",
            pos_args(pos)
        ))
        .contains("2.0d")
    );
}

/// Raw-compound containers have no typed copy, but `BlockEntity.setChanged` must
/// still notify the comparator (`BlockEntity`).
#[test]
fn data_merge_notifies_comparator_for_raw_hopper() {
    let (mut srv, _c) = boot();
    let pos = BlockPos::new(4, 201, 8);
    srv.cmd(&format!("setblock {} minecraft:hopper", pos_args(pos)));
    set_comparator(&mut srv, BlockPos::new(5, 201, 8), "west");
    srv.tick_n(2);
    merge_block(
        &mut srv,
        pos,
        "{Items:[{Slot:0b,id:\"minecraft:stone\",count:1}]}",
    );
    srv.tick_n(12);
    assert_eq!(comparator_output(&srv, BlockPos::new(5, 201, 8)), 1);
    assert!(
        srv.cmd(&format!("data get block {} Items", pos_args(pos)))
            .contains("minecraft:stone")
    );
}


/// `storage` values survive a server restart: the file
/// `<world>/data/minecraft/command_storage.dat` is re-read.
#[test]
fn storage_persists_to_the_world_data_folder() {
    let (mut srv, _c) = boot();
    srv.cmd("data merge storage minecraft:persist {n:7}");
    let dir = srv.server.overworld().world.dir.clone();
    srv.server.core.command_storage.save();
    // The save is queued on the fs-writer; drain it before reading the file.
    beichen_world::fswriter::drain();
    let file = dir.join("data").join("minecraft").join("command_storage.dat");
    assert!(file.is_file(), "command_storage.dat must exist at {file:?}");

    let mut fresh = CommandStorage::new(dir);
    fresh.load_all();
    let id = Identifier::new("minecraft", "persist");
    assert_eq!(fresh.get(&id).get_int("n"), Some(7));
}


/// `execute if data … <path>` — the `checkMatchingData` count
/// (`ExecuteCommand`).
#[test]
fn execute_if_data_gates_on_the_path() {
    let (mut srv, _c) = boot();
    srv.cmd("data merge storage minecraft:probe {flag:1b,list:[1,2]}");
    let out = srv.cmd("execute if data storage minecraft:probe flag run data get storage minecraft:probe flag");
    assert!(!out.contains("Test failed"), "{out}");

    // With a `run` tail a failing condition forks the chain away: vanilla
    // prints nothing (`ExecuteCommand.expect`), so the `say` must not run.
    let out = srv.cmd("execute if data storage minecraft:probe missing run say yes");
    assert!(!out.contains("yes"), "{out}");
    let out = srv.cmd("execute unless data storage minecraft:probe missing run say yes");
    assert!(!out.contains("Test failed"), "{out}");
}

/// `execute store result|success … score|storage|block`
/// (`ExecuteCommand`).
#[test]
fn execute_store_result_and_success() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add storeobj dummy");
    srv.cmd("data merge storage minecraft:store {v:0}");

    // `store result` writes the inner command's count.
    srv.cmd("execute store result score DataAlex storeobj run data get storage minecraft:store");
    let score = srv.server.players.scoreboard.score("DataAlex", "storeobj").map(|s| s.value);
    assert_eq!(score, Some(1), "store result must write the result count");

    // A failing tail stores 0 for `success`.
    srv.cmd("scoreboard players set DataAlex storeobj 7");
    let out = srv.cmd("execute store success score DataAlex storeobj run data get storage minecraft:store missing_path");
    assert!(out.contains("Found no elements matching"), "{out}");
    assert_eq!(srv.server.players.scoreboard.score("DataAlex", "storeobj").map(|s| s.value), Some(0));

    // Into storage NBT with a numeric type and scale.
    srv.cmd("execute store result storage minecraft:store v int 10 run data get storage minecraft:store");
    let out = srv.cmd("data get storage minecraft:store v");
    assert!(out.contains("has the following contents: 10"), "{out}");

    // Into a block entity path.
    srv.cmd("setblock 6 201 6 minecraft:chest");
    srv.cmd("execute store result block 6 201 6 custom_metric int 1 run data get storage minecraft:store");
    let out = srv.cmd("data get block 6 201 6 custom_metric");
    assert!(out.contains("has the following block data: 1"), "{out}");
}

/// `DataCommands.getData` / `getNumeric` / `removeData` / `mergeData` return their results to `execute store`
/// (`DataCommands`). `getNumeric` multiplies in
/// double precision, so 16777217 stays exact (a float product would round it to 16777216).
#[test]
fn data_command_results_reach_execute_store() {
    let (mut srv, _c) = boot();
    srv.cmd("scoreboard objectives add resobj dummy");
    srv.cmd("data merge storage minecraft:results {d:2.7d,big:16777217,arr:[1,2,3]}");
    let score = |srv: &TestServer| srv.server.players.scoreboard.score(ALEX, "resobj").map(|s| s.value);

    // `getData` floors a numeric value: `Mth.floor(2.7)`.
    srv.cmd(&format!("execute store result score {ALEX} resobj run data get storage minecraft:results d"));
    assert_eq!(score(&srv), Some(2));

    // `getNumeric` with a scale: `Mth.floor(16777217.0 * 1.0)`.
    srv.cmd(&format!("execute store result score {ALEX} resobj run data get storage minecraft:results big 1"));
    assert_eq!(score(&srv), Some(16_777_217));

    // `removeData` returns the number of tags it removed: `arr[]` holds three elements.
    srv.cmd(&format!("execute store result score {ALEX} resobj run data remove storage minecraft:results arr[]"));
    assert_eq!(score(&srv), Some(3));

    // `mergeData` returns 1.
    srv.cmd(&format!("execute store result score {ALEX} resobj run data merge storage minecraft:results {{extra:1}}"));
    assert_eq!(score(&srv), Some(1));
}

/// `ExecuteCommand.storeData` narrows `(int)(v * scale)` to a `short` through `int` (`ExecuteCommand`, the
/// `short` literal): 40000 wraps to -25536, it does not saturate to 32767.
#[test]
fn execute_store_short_wraps_like_the_java_cast() {
    let (mut srv, _c) = boot();
    srv.cmd("data merge storage minecraft:shortstore {q:0}");
    srv.cmd("execute store result storage minecraft:shortstore s short 40000 run data get storage minecraft:shortstore");
    let out = srv.cmd("data get storage minecraft:shortstore s");
    assert!(out.contains("has the following contents: -25536"), "{out}");
}
