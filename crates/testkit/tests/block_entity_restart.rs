//! Per-level block-entity lists survive an autosave and a restart.
//!
//! Vanilla writes every block entity with its chunk on each save (`SerializableChunkData`
//! collects each chunk's `blockEntities`, `SerializableChunkData`), so an
//! autosave carries live block-entity state. The port keeps that state in
//! per-level lists (`World::shelves`, `chiseled_bookshelves`, `lecterns`, `jukeboxes`,
//! `brushables`, ...) that the gameplay hosts mutate in place; the chunk compound is
//! current only after a persist. `World::begin_autosave` and `World::save_dirty` must
//! therefore flush every list, not only the brewing stands.
//!
//! Both tests mutate one block entity per list through the same calls the gameplay
//! hosts make, with no persist call, then either run the autosave cadence and drop the
//! server without `save_all` (a crash: only the autosave can have written the chunk),
//! or run `save_all` (the shutdown save). The reboot reads the same directory.

use std::path::{Path, PathBuf};

use beichen_server::plugins::api::region_jobs::RegionOp;
use beichen_server::plugins::PluginState;
use beichen_testkit::TestServer;
use beichen_world::list_container::ListBackedContainer as _;
use mc_data::block::Block;
use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::Compound;
use mc_protocol::item::ItemStack;
use uuid::Uuid;

const SHELF: BlockPos = BlockPos::new(2, 201, 0);
const CHISELED: BlockPos = BlockPos::new(3, 201, 0);
const LECTERN: BlockPos = BlockPos::new(4, 201, 0);
const JUKEBOX: BlockPos = BlockPos::new(5, 201, 0);
const BRUSHABLE: BlockPos = BlockPos::new(6, 201, 0);
const POT: BlockPos = BlockPos::new(7, 201, 0);
const TABLE: &str = "minecraft:archaeology/desert_well";
/// `World::autosave_ticks` reload (`World::tick` / `tick_fast`, 6000 ticks).
const AUTOSAVE_PERIOD: u32 = 6000;

/// A dir under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "beichen-be-restart-{}-{}-{tag}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stack(name: &str, count: i32) -> ItemStack {
    ItemStack { item: Item::from_name(name).expect(name), count, patch: Default::default() }
}

fn place(srv: &mut TestServer, pos: BlockPos, block: &str) {
    let state = Block::from_name(block).expect(block).default_state();
    srv.server.overworld_mut().world.set_block(pos, state);
}

/// Place one block per list and mutate each block entity in place, with no persist.
fn mutate_every_list(srv: &mut TestServer) {
    srv.setup_platform();
    place(srv, SHELF, "minecraft:oak_shelf");
    place(srv, CHISELED, "minecraft:chiseled_bookshelf");
    place(srv, LECTERN, "minecraft:lectern");
    place(srv, JUKEBOX, "minecraft:jukebox");
    place(srv, BRUSHABLE, "minecraft:suspicious_sand");
    place(srv, POT, "minecraft:decorated_pot");
    let world = &mut srv.server.overworld_mut().world;
    world
        .shelf_entity_mut(SHELF)
        .expect("shelf BE")
        .swap_item_no_update(0, stack("minecraft:stick", 1));
    world.chiseled_bookshelf_mut(CHISELED).expect("chiseled BE").set_item(2, stack("minecraft:book", 1));
    world.lectern_mut(LECTERN).expect("lectern BE").set_book(stack("minecraft:writable_book", 1));
    world.jukebox_mut(JUKEBOX).expect("jukebox BE").set_the_item(stack("minecraft:music_disc_13", 1));
    world.brushable_mut(BRUSHABLE).expect("brushable BE").set_loot_table(TABLE, 7);
    world.decorated_pot_mut(POT).expect("pot BE").set_item(stack("minecraft:emerald", 2));
}

/// Reboot over `dir` and check every mutation came back.
fn assert_every_list_restored(dir: &Path) {
    let mut srv = TestServer::over_world(dir).expect("reboot");
    srv.ensure_chunks(SHELF, 0);
    let world = &mut srv.server.overworld_mut().world;
    let shelf = world
        .shelf_entity_mut(SHELF)
        .expect("the shelf BE survives the restart")
        .swap_item_no_update(0, stack("minecraft:air", 0));
    assert_eq!(shelf.item.name(), "minecraft:stick", "the shelf item survives");
    let chiseled = world.chiseled_bookshelf(CHISELED).expect("the chiseled bookshelf BE survives");
    assert_eq!(chiseled.get_item(2).item.name(), "minecraft:book", "the chiseled book survives");
    let lectern = world.lectern(LECTERN).expect("the lectern BE survives");
    assert_eq!(
        lectern.book.as_ref().map(|b| b.item.name()),
        Some("minecraft:writable_book"),
        "the lectern book survives"
    );
    let jukebox = world.jukebox(JUKEBOX).expect("the jukebox BE survives");
    assert_eq!(jukebox.item.item.name(), "minecraft:music_disc_13", "the record survives");
    let brushable = world.brushable(BRUSHABLE).expect("the brushable BE survives");
    assert_eq!(brushable.loot_table(), Some(TABLE), "the buried table survives");
    assert_eq!(brushable.loot_table_seed(), 7, "the table seed survives");
    let pot = world.decorated_pot(POT).expect("the pot BE survives the restart");
    assert_eq!(pot.item().item.name(), "minecraft:emerald", "the pot item survives");
    assert_eq!(pot.item().count, 2, "the pot count survives");
}

#[test]
fn every_block_entity_list_survives_an_autosave_and_a_crash() {
    let dir = TempDir::new("autosave");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        mutate_every_list(&mut srv);
        // The autosave cadence: `tick_fast` counts the countdown down and fires
        // `begin_autosave`, which must persist every list before it queues the dirty
        // chunks. Then drain the queue (a few chunks per tick).
        let level = srv.server.overworld_mut();
        let world = &mut level.world;
        let mut fired = false;
        for _ in 0..AUTOSAVE_PERIOD {
            world.tick_fast(&level.world_ticks);
            if world.take_autosave_due() {
                fired = true;
                break;
            }
        }
        assert!(fired, "the autosave fires within {AUTOSAVE_PERIOD} ticks");
        for _ in 0..100 {
            world.tick_fast(&level.world_ticks);
        }
        // No `save_all`: dropping the server here is a crash, so only the autosave
        // could have written these lists.
    }
    assert_every_list_restored(dir.path());
}

#[test]
fn every_block_entity_list_survives_the_shutdown_save() {
    let dir = TempDir::new("shutdown");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        mutate_every_list(&mut srv);
        srv.server.save_all();
    }
    assert_every_list_restored(dir.path());
}

// ---------------------------------------------------------------------------
// Bulk writers: region paste/undo/redo, Meetups journal restore, /data and /clone
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct BulkBeCase {
    block: &'static str,
    merge: &'static str,
    modify: &'static str,
    check: fn(&Compound) -> bool,
}

fn item_id<'a>(tag: &'a Compound, key: &str) -> Option<&'a str> {
    tag.get_compound(key).and_then(|item| item.get_str("id"))
}

fn numeric(tag: &Compound, key: &str) -> Option<i64> {
    tag.get_int(key)
        .map(i64::from)
        .or_else(|| tag.get_short(key).map(i64::from))
        .or_else(|| tag.get_long(key))
        .or_else(|| tag.get_byte(key).map(i64::from))
}

fn bulk_be_cases() -> [BulkBeCase; 19] {
    [
        BulkBeCase {
            block: "minecraft:lectern",
            merge: r#"{Book:{id:"minecraft:writable_book",count:1b},Page:0}"#,
            modify: r#"Book set value {id:"minecraft:writable_book",count:1b}"#,
            check: |tag| item_id(tag, "Book") == Some("minecraft:writable_book"),
        },
        BulkBeCase {
            block: "minecraft:jukebox",
            merge: r#"{RecordItem:{id:"minecraft:music_disc_13",count:1b},ticks_since_song_started:7L}"#,
            modify: r#"RecordItem set value {id:"minecraft:music_disc_13",count:1b}"#,
            check: |tag| item_id(tag, "RecordItem") == Some("minecraft:music_disc_13"),
        },
        BulkBeCase {
            block: "minecraft:chiseled_bookshelf",
            merge: r#"{Items:[{id:"minecraft:book",count:1b,Slot:2b}],last_interacted_slot:2}"#,
            modify: r#"Items set value [{id:"minecraft:book",count:1b,Slot:2b}]"#,
            check: |tag| tag.get_list("Items").is_some_and(|items| items.len() == 1),
        },
        BulkBeCase {
            block: "minecraft:oak_shelf",
            merge: r#"{Items:[{id:"minecraft:stick",count:2b,Slot:1b}],align_items_to_bottom:1b}"#,
            modify: r#"Items set value [{id:"minecraft:stick",count:2b,Slot:1b}]"#,
            check: |tag| tag.get_list("Items").is_some_and(|items| items.len() == 1),
        },
        BulkBeCase {
            block: "minecraft:beehive",
            merge: r#"{bees:[{entity_data:{id:"minecraft:bee"},ticks_in_hive:17,min_ticks_in_hive:2400000}],flower_pos:[1,2,3]}"#,
            modify: r#"bees set value [{entity_data:{id:"minecraft:bee"},ticks_in_hive:17,min_ticks_in_hive:2400000}]"#,
            check: |tag| tag.get_list("bees").is_some_and(|bees| bees.len() == 1),
        },
        BulkBeCase {
            block: "minecraft:brewing_stand",
            merge: r#"{Fuel:9b,total_fuel:30,speed_multiplier:1.5f}"#,
            modify: "Fuel set value 9b",
            check: |tag| numeric(tag, "Fuel") == Some(9),
        },
        BulkBeCase {
            block: "minecraft:end_gateway",
            merge: r#"{Age:100000L,exit_portal:[I;10,70,20],ExactTeleport:1b}"#,
            modify: "exit_portal set value [I;10,70,20]",
            check: |tag| tag.get_int_array("exit_portal") == Some([10, 70, 20].as_slice()),
        },
        BulkBeCase {
            block: "minecraft:potent_sulfur",
            merge: "{countdown:123456}",
            modify: "countdown set value 123456",
            check: |tag| tag.get_int("countdown") == Some(123456),
        },
        BulkBeCase {
            block: "minecraft:sculk_sensor",
            merge: r#"{last_vibration_frequency:7,listener:{event_delay:0,selector:{tick:-1L}}}"#,
            modify: "last_vibration_frequency set value 7",
            check: |tag| tag.get_int("last_vibration_frequency") == Some(7),
        },
        BulkBeCase {
            block: "minecraft:calibrated_sculk_sensor",
            merge: r#"{last_vibration_frequency:8,listener:{event_delay:0,selector:{tick:-1L}}}"#,
            modify: "last_vibration_frequency set value 8",
            check: |tag| tag.get_int("last_vibration_frequency") == Some(8),
        },
        BulkBeCase {
            block: "minecraft:sculk_shrieker",
            merge: r#"{warning_level:4,listener:{event_delay:0,selector:{tick:-1L}}}"#,
            modify: "warning_level set value 4",
            check: |tag| tag.get_int("warning_level") == Some(4),
        },
        BulkBeCase {
            block: "minecraft:sculk_catalyst",
            merge: "{cursors:[{pos:[I;1,2,3],charge:1000,update_delay:100000}]}",
            modify: "cursors set value [{pos:[I;1,2,3],charge:1000,update_delay:100000}]",
            check: |tag| tag.get_list("cursors").is_some_and(|cursors| !cursors.is_empty()),
        },
        BulkBeCase {
            block: "minecraft:command_block",
            merge: r#"{Command:"say bulk",SuccessCount:9,TrackOutput:1b,UpdateLastExecution:0b}"#,
            modify: r#"Command set value "say bulk""#,
            check: |tag| tag.get_str("Command") == Some("say bulk"),
        },
        BulkBeCase {
            block: "minecraft:suspicious_sand",
            merge: r#"{item:{id:"minecraft:emerald",count:1b}}"#,
            modify: r#"item set value {id:"minecraft:emerald",count:1b}"#,
            check: |tag| item_id(tag, "item") == Some("minecraft:emerald"),
        },
        BulkBeCase {
            block: "minecraft:decorated_pot",
            merge: r#"{item:{id:"minecraft:stick",count:3b}}"#,
            modify: r#"item set value {id:"minecraft:stick",count:3b}"#,
            check: |tag| item_id(tag, "item") == Some("minecraft:stick"),
        },
        BulkBeCase {
            block: "minecraft:vault",
            merge: "{config:{activation_range:2.0d,deactivation_range:3.0d}}",
            modify: "config.activation_range set value 2.0d",
            check: |tag| {
                tag.get_compound("config")
                    .and_then(|config| config.get("activation_range"))
                    .and_then(mc_nbt::Tag::as_f64)
                    == Some(2.0)
            },
        },
        BulkBeCase {
            block: "minecraft:trial_spawner",
            merge: "{required_player_range:20,target_cooldown_length:99}",
            modify: "required_player_range set value 20",
            check: |tag| tag.get_int("required_player_range") == Some(20),
        },
        BulkBeCase {
            block: "minecraft:conduit",
            merge: "{Target:[I;1,2,3,4]}",
            modify: "Target set value [I;1,2,3,4]",
            check: |tag| tag.get_int_array("Target") == Some([1, 2, 3, 4].as_slice()),
        },
        BulkBeCase {
            block: "minecraft:daylight_detector",
            merge: "{bulk:7b}",
            modify: "bulk set value 7b",
            check: |tag| tag.get_byte("bulk") == Some(7),
        },
    ]
}

fn bulk_positions(index: usize) -> [BlockPos; 4] {
    let x = -12 + (index % 3) as i32 * 4;
    let z = -12 + (index / 3) as i32 * 4;
    std::array::from_fn(|offset| BlockPos::new(x + offset as i32, 201, z))
}

fn at(pos: BlockPos) -> String {
    format!("{} {} {}", pos.x, pos.y, pos.z)
}

fn place_and_merge(srv: &mut TestServer, pos: BlockPos, case: &BulkBeCase) {
    srv.cmd(&format!("setblock {} {}", at(pos), case.block));
    let out = srv.cmd(&format!("data merge block {} {}", at(pos), case.merge));
    assert!(out.contains("Modified block data"), "{}: {out}", case.block);
}

fn assert_bulk_payload(srv: &TestServer, pos: BlockPos, case: &BulkBeCase) {
    let world = &srv.server.overworld().world;
    let stored = world.block_entity(pos).unwrap_or_else(|| panic!("{}: no saved BE", case.block));
    assert!((case.check)(stored), "{}: saved payload was overwritten: {stored:?}", case.block);
    let live = world.live_block_entity(pos).expect("live BE");
    assert!((case.check)(&live), "{}: runtime payload is stale: {live:?}", case.block);
}

fn submit_region(
    srv: &mut TestServer,
    state: &mut PluginState,
    owner: Uuid,
    op: RegionOp,
) {
    let mut api = beichen_server::plugins::api::Api::new(&mut srv.server, state, "bulk-be-refresh-test");
    api.region_submit(owner, "minecraft:overworld", op).expect("region job queues");
}

fn finish_region_jobs(srv: &mut TestServer, owner: Uuid) {
    for _ in 0..1000 {
        if !srv.server.services.region_jobs.busy(owner) {
            return;
        }
        srv.tick();
    }
    panic!("region jobs did not finish");
}

#[test]
fn region_and_journal_bulk_writes_survive_save_and_reload() {
    let dir = TempDir::new("bulk-region");
    let owner = Uuid::from_u128(0x1207);
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        let mut plugins = PluginState::load(dir.path().join("plugin-state"), Some(7));
        let stone = Block::from_name("minecraft:stone").expect("stone").default_state();

        for (index, case) in bulk_be_cases().iter().enumerate() {
            let [source, journal, paste, redo] = bulk_positions(index);
            place_and_merge(&mut srv, source, case);
            place_and_merge(&mut srv, journal, case);

            let world = &mut srv.server.overworld_mut().world;
            world.journal_begin(beichen_world::journal::JournalRegion::from_corners(journal, journal));
            world.set_block(journal, stone);
            world.journal_restore(beichen_world::journal::JournalRegion::default());

            submit_region(
                &mut srv,
                &mut plugins,
                owner,
                RegionOp::Copy { min: source, max: source, origin: source, cut: false },
            );
            finish_region_jobs(&mut srv, owner);
            submit_region(&mut srv, &mut plugins, owner, RegionOp::Paste { at: paste, skip_air: false });
            finish_region_jobs(&mut srv, owner);
            submit_region(&mut srv, &mut plugins, owner, RegionOp::Paste { at: redo, skip_air: false });
            finish_region_jobs(&mut srv, owner);
            submit_region(&mut srv, &mut plugins, owner, RegionOp::Undo);
            finish_region_jobs(&mut srv, owner);
            assert_eq!(srv.block_name(redo), "minecraft:air", "{}: undo removes the pasted BE", case.block);
            submit_region(&mut srv, &mut plugins, owner, RegionOp::Redo);
            finish_region_jobs(&mut srv, owner);
            assert_eq!(srv.block_name(redo), case.block, "{}: redo restores the block", case.block);
        }
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    for (index, case) in bulk_be_cases().iter().enumerate() {
        for pos in bulk_positions(index) {
            assert_bulk_payload(&srv, pos, case);
        }
    }
}

#[test]
fn data_and_clone_bulk_writes_survive_save_and_reload() {
    let dir = TempDir::new("bulk-commands");
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        for (index, case) in bulk_be_cases().iter().enumerate() {
            let [source, data, clone, _] = bulk_positions(index);
            place_and_merge(&mut srv, source, case);
            srv.cmd(&format!("setblock {} {}", at(data), case.block));
            let write = if index % 2 == 0 {
                format!("data merge block {} {}", at(data), case.merge)
            } else {
                format!("data modify block {} {}", at(data), case.modify)
            };
            let out = srv.cmd(&write);
            assert!(out.contains("Modified block data"), "{}: {out}", case.block);
            let out = srv.cmd(&format!("clone {s} {s} {d} replace", s = at(source), d = at(clone)));
            assert!(out.contains("Successfully cloned 1 block"), "{}: {out}", case.block);
        }
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    for (index, case) in bulk_be_cases().iter().enumerate() {
        let [_, data, clone, _] = bulk_positions(index);
        assert_bulk_payload(&srv, data, case);
        assert_bulk_payload(&srv, clone, case);
    }
}

/// `TrialSpawner.load` (`TrialSpawner`): `normal_config` / `ominous_config` are
/// `optionalFieldOf(..., DEFAULT)` and the load `.orElse(FullConfig.DEFAULT)`, so a compound that drops
/// them resets the live spawner. `/data remove` loads in place; `/clone` of a default spawner over a custom
/// one loads a new block entity. Either way the custom config must not stay live and write itself back.
#[test]
fn trial_spawner_config_resets_when_the_compound_drops_it() {
    let dir = TempDir::new("bulk-trial-reset");
    let custom = BlockPos::new(0, 201, 24);
    let plain = BlockPos::new(2, 201, 24);
    let target = BlockPos::new(4, 201, 24);
    let custom_cfg = "{normal_config:{simultaneous_mobs:9.0f},target_cooldown_length:99,required_player_range:20}";
    {
        let mut srv = TestServer::over_world(dir.path()).expect("boot");
        srv.setup_platform();
        for pos in [custom, plain, target] {
            srv.cmd(&format!("setblock {} minecraft:trial_spawner", at(pos)));
        }
        for pos in [custom, target] {
            let out = srv.cmd(&format!("data merge block {} {custom_cfg}", at(pos)));
            assert!(out.contains("Modified block data"), "{out}");
            let live = srv.server.overworld().world.trial_spawner(pos).expect("live trial spawner");
            assert_eq!(live.normal_config().simultaneous_mobs, 9.0);
        }

        for key in ["normal_config", "target_cooldown_length", "required_player_range"] {
            let out = srv.cmd(&format!("data remove block {} {key}", at(custom)));
            assert!(out.contains("Modified block data"), "{key}: {out}");
        }
        let live = srv.server.overworld().world.trial_spawner(custom).expect("live trial spawner");
        assert_eq!(live.normal_config().simultaneous_mobs, 2.0, "/data remove resets normal_config");
        assert_eq!(live.target_cooldown_length, 36000, "/data remove resets target_cooldown_length");
        assert_eq!(live.required_player_range, 14, "/data remove resets required_player_range");

        let out = srv.cmd(&format!("clone {p} {p} {t} replace", p = at(plain), t = at(target)));
        assert!(out.contains("Successfully cloned 1 block"), "{out}");
        let live = srv.server.overworld().world.trial_spawner(target).expect("live trial spawner");
        assert_eq!(live.normal_config().simultaneous_mobs, 2.0, "/clone resets normal_config");
        assert_eq!(live.target_cooldown_length, 36000, "/clone resets target_cooldown_length");
        assert_eq!(live.required_player_range, 14, "/clone resets required_player_range");
        srv.server.save_all();
    }

    let mut srv = TestServer::over_world(dir.path()).expect("reboot");
    srv.ensure_chunks(BlockPos::new(0, 201, 0), 2);
    for pos in [custom, target] {
        let stored = srv.server.overworld().world.block_entity(pos).expect("saved trial spawner");
        for key in ["normal_config", "target_cooldown_length", "required_player_range"] {
            assert!(stored.get(key).is_none(), "{key} written back at {pos:?}: {stored:?}");
        }
    }
}

/// `BlockEntity.loadWithComponents` on the existing block entity (`/data`) leaves runtime state that
/// `loadAdditional` does not read (`ShulkerBoxBlockEntity`, `BeaconBlockEntity`,
/// `TheEndGatewayBlockEntity`, `PistonMovingBlockEntity`); `/clone` and the region
/// paste create a new block entity, which starts fresh.
#[test]
fn in_place_data_load_keeps_runtime_state_and_fresh_loads_reset_it() {
    let dir = TempDir::new("bulk-keep-fresh");
    let mut srv = TestServer::over_world(dir.path()).expect("boot");
    srv.setup_platform();
    let owner = Uuid::from_u128(0x1208);
    let mut plugins = PluginState::load(dir.path().join("plugin-state"), Some(7));
    let shulker = BlockPos::new(0, 201, 28);
    let beacon = BlockPos::new(2, 201, 28);
    let gateway = BlockPos::new(4, 201, 28);
    let piston = BlockPos::new(6, 201, 28);
    let sources = [BlockPos::new(0, 201, 30), BlockPos::new(2, 201, 30), BlockPos::new(4, 201, 30)];
    for (pos, block) in [
        (shulker, "minecraft:shulker_box"),
        (beacon, "minecraft:beacon"),
        (gateway, "minecraft:end_gateway"),
        (piston, "minecraft:moving_piston"),
        (sources[0], "minecraft:shulker_box"),
        (sources[1], "minecraft:beacon"),
        (sources[2], "minecraft:end_gateway"),
    ] {
        srv.cmd(&format!("setblock {} {block}", at(pos)));
    }

    let set_runtime = |srv: &mut TestServer| {
        let world = &mut srv.server.overworld_mut().world;
        world.shulker_box_mut(shulker).expect("live shulker").open_count = 2;
        world.beacon_mut(beacon).expect("live beacon").levels = 4;
        world.end_gateway_mut(gateway).expect("live gateway").teleport_cooldown = 1000;
        let stone = Block::from_name("minecraft:stone").expect("stone").default_state();
        world.set_moving_piston(piston, beichen_world::piston_moving::MovingPiston::new(stone, 1, true, false));
        world.moving_piston_mut(piston).expect("live moving piston").last_ticked = 77;
    };
    let assert_runtime = |srv: &TestServer, kept: bool, what: &str| {
        let world = &srv.server.overworld().world;
        let want = |kept_value: i64, fresh_value: i64| if kept { kept_value } else { fresh_value };
        assert_eq!(i64::from(world.shulker_box(shulker).expect("shulker").open_count), want(2, 0), "{what}: shulker lid");
        assert_eq!(i64::from(world.beacon(beacon).expect("beacon").levels), want(4, 0), "{what}: beacon levels");
        assert_eq!(
            i64::from(world.end_gateway(gateway).expect("gateway").teleport_cooldown),
            want(1000, 0),
            "{what}: gateway cooldown"
        );
        assert_eq!(world.moving_piston(piston).expect("piston").last_ticked, want(77, 0), "{what}: piston stamp");
    };

    set_runtime(&mut srv);
    for (pos, nbt) in [
        (shulker, r#"{Items:[{Slot:0b,id:"minecraft:stick",count:1b}]}"#),
        (beacon, r#"{primary_effect:"minecraft:speed"}"#),
        (gateway, "{Age:5L}"),
    ] {
        let out = srv.cmd(&format!("data merge block {} {nbt}", at(pos)));
        assert!(out.contains("Modified block data"), "{pos:?}: {out}");
    }
    {
        // A moving piston has no stored compound until a writer gives it one: load one in place.
        let world = &mut srv.server.overworld_mut().world;
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:piston");
        tag.put_int("x", piston.x);
        tag.put_int("y", piston.y);
        tag.put_int("z", piston.z);
        tag.put_float("progress", 0.5);
        world.replace_block_entity(piston, tag, beichen_world::state::BlockEntityLoad::InPlace);
    }
    assert_runtime(&srv, true, "/data merge");
    {
        let world = &srv.server.overworld().world;
        assert_eq!(world.shulker_box(shulker).expect("shulker").items[0].item.name(), "minecraft:stick");
        assert_eq!(world.beacon(beacon).expect("beacon").primary, Some("minecraft:speed"));
        assert_eq!(world.end_gateway(gateway).expect("gateway").age, 5);
        assert_eq!(world.moving_piston(piston).expect("piston").progress, 0.5);
    }

    // `/clone` of a default block over each: a new block entity, nothing carries over.
    set_runtime(&mut srv);
    for (source, dest) in [(sources[0], shulker), (sources[1], beacon), (sources[2], gateway)] {
        let out = srv.cmd(&format!("clone {s} {s} {d} replace", s = at(source), d = at(dest)));
        assert!(out.contains("Successfully cloned 1 block"), "{out}");
    }
    {
        let world = &srv.server.overworld().world;
        assert_eq!(world.shulker_box(shulker).expect("shulker").open_count, 0, "/clone: shulker lid");
        assert_eq!(world.beacon(beacon).expect("beacon").levels, 0, "/clone: beacon levels");
        assert_eq!(world.end_gateway(gateway).expect("gateway").teleport_cooldown, 0, "/clone: gateway cooldown");
    }

    // A fresh load of a moving piston's compound starts a new stamp; the in-place load above kept it.
    set_runtime(&mut srv);
    {
        let world = &mut srv.server.overworld_mut().world;
        let mut tag = Compound::new();
        tag.put_str("id", "minecraft:piston");
        tag.put_int("x", piston.x);
        tag.put_int("y", piston.y);
        tag.put_int("z", piston.z);
        world.replace_block_entity(piston, tag, beichen_world::state::BlockEntityLoad::Fresh);
        assert_eq!(world.moving_piston(piston).expect("piston").last_ticked, 0, "fresh load: piston stamp");
    }

    // The region paste (and so undo/redo, the journal restore) is a fresh placement as well.
    set_runtime(&mut srv);
    submit_region(
        &mut srv,
        &mut plugins,
        owner,
        RegionOp::Copy { min: sources[0], max: sources[0], origin: sources[0], cut: false },
    );
    finish_region_jobs(&mut srv, owner);
    submit_region(&mut srv, &mut plugins, owner, RegionOp::Paste { at: shulker, skip_air: false });
    finish_region_jobs(&mut srv, owner);
    {
        let world = &srv.server.overworld().world;
        assert_eq!(world.shulker_box(shulker).expect("shulker").open_count, 0, "paste: shulker lid");
    }
}

// ---------------------------------------------------------------------------
// Fresh vs in-place loads: paste, undo, /setblock
// ---------------------------------------------------------------------------

/// One block-entity family with a runtime field its `loadAdditional` does not read.
struct RuntimeFamily {
    block: &'static str,
    /// Put the runtime field into its non-default state.
    dirty: fn(&mut beichen_world::state::World, BlockPos),
    /// Read the runtime field.
    read: fn(&beichen_world::state::World, BlockPos) -> i64,
    fresh: i64,
    kept: i64,
}

fn runtime_families() -> [RuntimeFamily; 5] {
    [
        RuntimeFamily {
            block: "minecraft:shulker_box",
            dirty: |w, p| w.shulker_box_mut(p).expect("live shulker").open_count = 2,
            read: |w, p| i64::from(w.shulker_box(p).expect("live shulker").open_count),
            fresh: 0,
            kept: 2,
        },
        RuntimeFamily {
            block: "minecraft:beacon",
            dirty: |w, p| w.beacon_mut(p).expect("live beacon").levels = 4,
            read: |w, p| i64::from(w.beacon(p).expect("live beacon").levels),
            fresh: 0,
            kept: 4,
        },
        RuntimeFamily {
            block: "minecraft:end_gateway",
            dirty: |w, p| w.end_gateway_mut(p).expect("live gateway").teleport_cooldown = 1000,
            read: |w, p| i64::from(w.end_gateway(p).expect("live gateway").teleport_cooldown),
            fresh: 0,
            kept: 1000,
        },
        RuntimeFamily {
            block: "minecraft:conduit",
            dirty: |w, p| w.conduit_mut(p).expect("live conduit").is_active = true,
            read: |w, p| i64::from(w.conduit(p).expect("live conduit").is_active),
            fresh: 0,
            kept: 1,
        },
        RuntimeFamily {
            block: "minecraft:creaking_heart",
            dirty: |w, p| w.creaking_heart_mut(p).expect("live heart").ticks_existed = 7,
            read: |w, p| w.creaking_heart(p).expect("live heart").ticks_existed,
            fresh: 0,
            kept: 7,
        },
    ]
}

/// A region paste and its undo create new block entities (`LevelChunk.setBlockEntity` →
/// `BlockEntity.loadStatic`, `LevelChunk`): runtime state the compound does not carry starts
/// fresh. Red when the region jobs load in place.
#[test]
fn region_paste_and_undo_start_runtime_state_fresh() {
    let dir = TempDir::new("bulk-fresh-region");
    let mut srv = TestServer::over_world(dir.path()).expect("boot");
    srv.setup_platform();
    let owner = Uuid::from_u128(0x1209);
    let mut plugins = PluginState::load(dir.path().join("plugin-state"), Some(7));
    for (index, family) in runtime_families().iter().enumerate() {
        let source = BlockPos::new(-12 + index as i32 * 4, 201, 40);
        let dest = BlockPos::new(source.x, 201, 42);
        // The second cell (stone over air) is a real block change, so the paste has a history entry:
        // an undo restores the first cell's block entity (unchanged block) from the recorded original.
        let next = BlockPos::new(source.x + 1, 201, 40);
        srv.cmd(&format!("setblock {} {}", at(source), family.block));
        srv.cmd(&format!("setblock {} minecraft:stone", at(next)));
        srv.cmd(&format!("setblock {} {}", at(dest), family.block));

        (family.dirty)(&mut srv.server.overworld_mut().world, dest);
        assert_eq!((family.read)(&srv.server.overworld().world, dest), family.kept, "{}: setup", family.block);
        submit_region(
            &mut srv,
            &mut plugins,
            owner,
            RegionOp::Copy { min: source, max: next, origin: source, cut: false },
        );
        finish_region_jobs(&mut srv, owner);
        submit_region(&mut srv, &mut plugins, owner, RegionOp::Paste { at: dest, skip_air: false });
        finish_region_jobs(&mut srv, owner);
        assert_eq!(
            (family.read)(&srv.server.overworld().world, dest),
            family.fresh,
            "{}: paste starts a new block entity",
            family.block
        );

        (family.dirty)(&mut srv.server.overworld_mut().world, dest);
        submit_region(&mut srv, &mut plugins, owner, RegionOp::Undo);
        finish_region_jobs(&mut srv, owner);
        assert_eq!(
            (family.read)(&srv.server.overworld().world, dest),
            family.fresh,
            "{}: undo restores into a new block entity",
            family.block
        );
    }
}

/// `/setblock` over the SAME block loads the tag into the block entity that already lives there
/// (`BlockInput.place` → `loadWithComponents`, `BlockInput`; `ShulkerBoxBlockEntity.loadFromTag`
/// replaces only `itemStacks`): the lid state survives. Over a DIFFERENT block `setBlockState`
/// creates a new block entity first, so it starts fresh.
#[test]
fn setblock_same_block_keeps_runtime_state_and_a_different_block_starts_fresh() {
    let dir = TempDir::new("bulk-setblock");
    let mut srv = TestServer::over_world(dir.path()).expect("boot");
    srv.setup_platform();
    let pos = BlockPos::new(0, 201, 46);
    let items = r#"{Items:[{Slot:0b,id:"minecraft:stick",count:1b}]}"#;
    srv.cmd(&format!("setblock {} minecraft:shulker_box", at(pos)));

    srv.server.overworld_mut().world.shulker_box_mut(pos).expect("live shulker").open_count = 2;
    srv.cmd(&format!("setblock {} minecraft:shulker_box{items}", at(pos)));
    let shulker = srv.server.overworld().world.shulker_box(pos).expect("live shulker");
    assert_eq!(shulker.open_count, 2, "same block: the lid state is kept");
    assert_eq!(shulker.items[0].item.name(), "minecraft:stick", "same block: the tag loads");

    srv.cmd(&format!("setblock {} minecraft:red_shulker_box{items}", at(pos)));
    let shulker = srv.server.overworld().world.shulker_box(pos).expect("live shulker");
    assert_eq!(shulker.open_count, 0, "different block: a new block entity");
    assert_eq!(shulker.items[0].item.name(), "minecraft:stick", "different block: the tag loads");
}

/// A multi-block-entity paste, its undo and its redo end in identical block entities: the stored compounds
/// and the live runtime state after the redo equal those after the paste. The history keeps its block-entity
/// lists in cell order, whatever order the paste walked them in.
#[test]
fn paste_undo_redo_round_trips_many_block_entities() {
    let dir = TempDir::new("bulk-redo");
    let mut srv = TestServer::over_world(dir.path()).expect("boot");
    srv.setup_platform();
    let owner = Uuid::from_u128(0x120b);
    let mut plugins = PluginState::load(dir.path().join("plugin-state"), Some(7));
    let book = r#"{Book:{id:"minecraft:writable_book",count:1b},Page:0}"#;
    let source: Vec<BlockPos> = (0..6).map(|i| BlockPos::new(i, 201, 50)).collect();
    for (i, pos) in source.iter().enumerate() {
        match i % 3 {
            0 => {
                srv.cmd(&format!("setblock {} minecraft:lectern", at(*pos)));
                let out = srv.cmd(&format!("data merge block {} {book}", at(*pos)));
                assert!(out.contains("Modified block data"), "{out}");
            }
            1 => {
                srv.cmd(&format!("setblock {} minecraft:jukebox", at(*pos)));
                srv.cmd(&format!(
                    "data merge block {} {{RecordItem:{{id:\"minecraft:music_disc_13\",count:1b}}}}",
                    at(*pos)
                ));
            }
            _ => {
                srv.cmd(&format!("setblock {} minecraft:command_block", at(*pos)));
                srv.cmd(&format!("data merge block {} {{Command:\"say {i}\"}}", at(*pos)));
            }
        }
    }
    let (min, max) = (source[0], source[5]);
    let dest = BlockPos::new(0, 201, 54);
    let dest_cells: Vec<BlockPos> = (0..6).map(|i| BlockPos::new(dest.x + i, 201, dest.z)).collect();
    let snapshot = |srv: &TestServer| -> Vec<Option<Compound>> {
        let world = &srv.server.overworld().world;
        dest_cells.iter().map(|p| world.live_block_entity(*p).map(|be| be.into_owned())).collect()
    };

    submit_region(&mut srv, &mut plugins, owner, RegionOp::Copy { min, max, origin: min, cut: false });
    finish_region_jobs(&mut srv, owner);
    submit_region(&mut srv, &mut plugins, owner, RegionOp::Paste { at: dest, skip_air: false });
    finish_region_jobs(&mut srv, owner);
    let pasted = snapshot(&srv);
    assert!(pasted.iter().all(Option::is_some), "every pasted cell has a block entity: {pasted:?}");
    assert_eq!(item_id(pasted[0].as_ref().unwrap(), "Book"), Some("minecraft:writable_book"));
    assert_eq!(item_id(pasted[1].as_ref().unwrap(), "RecordItem"), Some("minecraft:music_disc_13"));
    assert_eq!(pasted[5].as_ref().unwrap().get_str("Command"), Some("say 5"));

    submit_region(&mut srv, &mut plugins, owner, RegionOp::Undo);
    finish_region_jobs(&mut srv, owner);
    assert!(dest_cells.iter().all(|p| srv.block_name(*p) == "minecraft:air"), "undo clears the paste");
    submit_region(&mut srv, &mut plugins, owner, RegionOp::Redo);
    finish_region_jobs(&mut srv, owner);
    assert_eq!(snapshot(&srv), pasted, "redo restores the same block entities");

    let world = &srv.server.overworld().world;
    assert_eq!(world.lecterns.iter().filter(|(p, _)| dest_cells.contains(p)).count(), 2, "one live lectern per cell");
    assert_eq!(world.jukeboxes.iter().filter(|(p, _)| dest_cells.contains(p)).count(), 2, "one live jukebox per cell");
    assert!(world.lectern(dest_cells[0]).expect("live lectern").book.is_some(), "the redone lectern keeps its book");
}
