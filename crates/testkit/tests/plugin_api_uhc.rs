//! The UHC API bridge slices, against the REAL server (not the host fake):
//! `world.get-world-border`, `server.spawn-particle`, `recipes.*` and
//! `world.create-level`/`unload-level`, driven through the `probe` guest.
//!
//! Each assertion is on observable server state after the guest call, so a
//! bridge that parses the arguments and then drops them fails here.

use beichen_testkit::{FakeClient, TestServer};
use beichen_world::LevelId;

const N: &str = "ApiBot";

/// Whether the `probe` guest was built. `xtask gate`'s `plugins` step builds
/// it; `xtask precheck` (and a bare `cargo test`) do not, and neither does a
/// fresh offload checkout — so these tests skip rather than fail there, and
/// the suite still runs in the gate. `BEICHEN_REQUIRE_PLUGIN_WASM=1` turns the
/// skip into a failure for a run that must not silently pass.
fn probe_wasm() -> Option<std::path::PathBuf> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = beichen_testkit::plugin_wasm_dir(&root);
    ["release", "debug"]
        .into_iter()
        .map(|p| target.join(p).join("probe.wasm"))
        .find(|p| p.is_file())
}

/// Boot the `probe` profile (it stages `plugins/probe` the way `xtask serve`
/// stages a guest) and connect a player. `None` when the guest is not built.
fn boot() -> Option<(TestServer, FakeClient)> {
    let wasm = match probe_wasm() {
        Some(p) => p,
        None => {
            assert!(
                std::env::var("BEICHEN_REQUIRE_PLUGIN_WASM").is_err(),
                "the probe guest is not built and BEICHEN_REQUIRE_PLUGIN_WASM is set: \
                 (cd plugins && cargo build --release -p probe)"
            );
            eprintln!("skipping: plugins/target/wasm32-wasip2/{{release,debug}}/probe.wasm absent");
            return None;
        }
    };
    let _ = wasm;
    let mut srv = TestServer::with_profile("probe").expect("boot the probe profile");
    // Load the staged guest: `TestServer` boots the server, the binary path
    // runs `plugins::install` itself.
    beichen_server::plugins::install(&mut srv.server);
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, N);
    srv.tp(N, 0.5, 201.0, 0.5);
    c.sync(&mut srv, 3);
    srv.player_mut(N).gamemode = beichen_player::GAMEMODE_SURVIVAL;
    c.sync(&mut srv, 2);
    Some((srv, c))
}

/// `world.get-world-border` returns what `set-world-border` wrote — the full
/// record, so the `BorderTp` service can compute a side.
#[test]
fn the_guest_reads_back_the_border_it_set() {
    let Some((mut srv, _c)) = boot() else { return };
    srv.cmd("worldborder center 100.5 -50.5");
    srv.cmd("worldborder set 800 0");
    srv.cmd("worldborder damage amount 0.9");
    srv.cmd("worldborder damage buffer 7");
    srv.cmd("worldborder warning distance 12");
    srv.cmd("worldborder warning time 400");
    srv.tick_n(2);
    let out = srv.cmd("probe border");
    assert!(
        out.contains("cx=100.5"),
        "the guest sees the centre x: {out}"
    );
    assert!(out.contains("cz=-50.5"), "centre z: {out}");
    assert!(out.contains("size=800"), "size: {out}");
    // f64 formatting of 0.9 is `0.8999999761581421` (the f32 default round
    // trip), so assert the value numerically rather than by substring.
    let dmg: f64 = out
        .split("dmg=")
        .nth(1)
        .and_then(|t| t.split_whitespace().next())
        .and_then(|t| t.parse().ok())
        .unwrap_or(f64::NAN);
    assert!((dmg - 0.9).abs() < 1e-6, "damage per block is 0.9 (got {dmg}) in {out}");
    assert!(out.contains("buf=7"), "safe zone: {out}");
    assert!(out.contains("warn=12"), "warning distance: {out}");
    assert!(out.contains("warnticks=400"), "warning time: {out}");
}

/// `server.spawn-particle` reaches `send_particles_at`, which is the same
/// loop `/particle` runs — so a viewer in range receives a
/// `LevelParticles` packet.
#[test]
fn a_guest_particle_reaches_the_viewer() {
    let Some((mut srv, mut c)) = boot() else { return };
    c.sync(&mut srv, 2);
    // Drop any packets the join produced so the assertion is about the call.
    let before = c.all::<mc_protocol::packets::play_clientbound_world::LevelParticles>().len();
    let out = srv.cmd("probe particle minecraft:flame 5");
    assert!(out.contains("particle=minecraft:flame"), "the probe echoed: {out}");
    c.until(&mut srv, "the LevelParticles from server.spawn-particle", 400, |c| {
        c.all::<mc_protocol::packets::play_clientbound_world::LevelParticles>().len() > before
    });
    let after = c.all::<mc_protocol::packets::play_clientbound_world::LevelParticles>();
    assert!(
        after.len() > before,
        "the viewer received a LevelParticles packet ({before} -> {})",
        after.len()
    );
    let last = after.last().expect("the packet");
    assert_eq!(last.count, 5, "the guest's count rides the packet");
    assert!(
        !last.override_limiter,
        "an unforced spawn keeps the 32-block radius"
    );
}

/// `recipes.add-shaped` + `remove` go through
/// `beichen_menu::recipes::{add_recipe, remove_recipe}` — the custom table
/// `find_crafting` consults before vanilla's.
#[test]
fn a_guest_recipe_lands_in_the_custom_table() {
    let Some((mut srv, mut c)) = boot() else { return };
    // The guest takes its output stack from the inventory; give it one.
    srv.cmd(&format!("give {N} minecraft:stone 1"));
    c.sync(&mut srv, 4);
    let before = beichen_menu::recipes::custom_recipes().len();
    // Run as the PLAYER: the probe takes its output stack from the sender's
    // inventory, and `srv.cmd` dispatches as the console.
    let eid = srv.eid(N);
    srv.server.run_command(Some(eid), N, "probe recipe beichen:probe_recipe", 0);
    // The probe replies to its sender, so the result lands in the player's
    // chat rather than the command output string.
    c.sync(&mut srv, 3);
    let out = c
        .chat
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        out.contains("added=true"),
        "the shaped recipe was accepted: {out}"
    );
    assert!(
        out.contains("removed=true"),
        "and then removed again: {out}"
    );
    assert_eq!(
        beichen_menu::recipes::custom_recipes().len(),
        before,
        "the custom table is back to its previous size (add then remove)"
    );
    assert!(
        !beichen_menu::recipes::custom_recipes()
            .iter()
            .any(|r| r.id() == "beichen:probe_recipe"),
        "the probe recipe is gone"
    );
}

/// `world.create-level` + `world.unload-level` reach
/// `Server::add_level`/`remove_level` — the guest sees the key back and the
/// level is gone afterwards.
#[test]
fn a_guest_creates_and_unloads_a_named_level() {
    let Some((mut srv, _c)) = boot() else { return };
    let before = srv.server.worlds.levels.len();
    let out = srv.cmd("probe level beichen:guest_level");
    assert!(
        out.contains("created=beichen:guest_level"),
        "the level was created and its key echoed: {out}"
    );
    assert!(
        out.contains("unloaded=true"),
        "and unloaded again: {out}"
    );
    assert_eq!(
        srv.server.level_by_dimension("beichen:guest_level"),
        None,
        "the key no longer resolves"
    );
    assert!(
        srv.server.worlds.levels.len() > before,
        "the slot is tombstoned rather than shifted out"
    );
    let _ = LevelId::OVERWORLD;
}

// ---------- uhcapi2: item helpers, attributes, event slices ---------------

/// S4 — `make-item` + `set-item-pdc` + `get-item-pdc` through the real host.
#[test]
fn item_helpers_round_trip_on_the_real_server() {
    let Some((mut srv, mut c)) = boot() else { return };
    let eid = srv.eid(N);
    srv.server
        .run_command(Some(eid), N, "probe item real_key real_value", 0);
    c.until(&mut srv, "the guest's item line in chat", 400, |c| {
        c.chat.iter().any(|(_, t)| t.contains("skull_len="))
    });
    let text = c
        .chat
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("pdc=real_value"),
        "the guest read back the PDC it wrote through the real registry: {text}"
    );
    assert!(
        text.contains("skull_len=") && !text.contains("skull_len=0"),
        "the patched skull stack is non-empty: {text}"
    );
}

/// S6 — `set-attribute` then `get-attribute` on a real summoned mob.
#[test]
fn mob_attributes_round_trip_on_the_real_server() {
    let Some((mut srv, mut c)) = boot() else { return };
    let out = srv.cmd("summon minecraft:zombie 3.5 201 3.5 {}");
    assert!(out.contains("Summoned"), "zombie summoned: {out}");
    let zombie = *srv.eids_of("minecraft:zombie").last().expect("the zombie");
    let eid = srv.eid(N);
    srv.server
        .run_command(Some(eid), N, &format!("probe attr {zombie} 24.5"), 0);
    c.sync(&mut srv, 3);
    let text = c.chat.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(
        text.contains("attr set=true value=24.5"),
        "the attribute write and read agree: {text}"
    );
    // And it really landed on the entity's own attribute map.
    let actual = srv
        .server
        .entity_of(zombie)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => {
                let mut a = m.living.attributes.clone();
                Some(a.value("minecraft:follow_range"))
            }
            _ => None,
        })
        .unwrap_or(-1.0);
    assert!(
        (actual - 24.5).abs() < 1e-6,
        "the mob's own attribute map carries 24.5 (got {actual})"
    );
}

/// S6 — `set-equipment` writes the head slot and its drop chance.
#[test]
fn mob_equipment_round_trips_on_the_real_server() {
    let Some((mut srv, mut c)) = boot() else { return };
    let out = srv.cmd("summon minecraft:zombie 3.5 201 3.5 {}");
    assert!(out.contains("Summoned"), "zombie summoned: {out}");
    let zombie = *srv.eids_of("minecraft:zombie").last().expect("the zombie");
    let eid = srv.eid(N);
    srv.server
        .run_command(Some(eid), N, &format!("probe equip {zombie}"), 0);
    c.sync(&mut srv, 3);
    let text = c.chat.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(
        text.contains("equip set=true got=true"),
        "the equipment write and read agree: {text}"
    );
    let (item, chance) = srv
        .server
        .entity_of(zombie)
        .and_then(|e| match &e.data {
            beichen_player::entity::store::EntData::Mob(m) => Some((
                m.living.equipment[beichen_player::entity::living::SLOT_HEAD]
                    .item
                    .name()
                    .to_string(),
                m.living.drop_chances[beichen_player::entity::living::SLOT_HEAD],
            )),
            _ => None,
        })
        .unwrap_or_default();
    assert_eq!(item, "minecraft:iron_helmet", "the head slot holds the stack");
    assert!((chance - 2.0).abs() < 1e-6, "the drop chance landed (got {chance})");
}

/// S12 control — with no guest `loot-generate` handler staged, a real mob
/// death still produces the vanilla drops. The guest REWRITE itself is covered
/// by the host-fake test `loot_generate_replaces_the_drop_list` (the
/// `handlers` fixture registers those kinds but ships no manifest, so it
/// cannot be staged as a command-owning guest).
#[test]
fn a_mob_death_still_drops_without_a_loot_handler() {
    let Some((mut srv, _c)) = boot() else { return };
    let out = srv.cmd("summon minecraft:cow 3.5 201 3.5 {}");
    assert!(out.contains("Summoned"), "cow summoned: {out}");
    let cow = *srv.eids_of("minecraft:cow").last().expect("the cow");
    let player = srv.eid(N);
    let src = beichen_server::gameplay::health::mk_simple_source("minecraft:player_attack");
    beichen_server::gameplay::mobs::hurt_mob(&mut srv.server, cow, &src, 1000.0, Some(player));
    srv.tick_n(3);
    let drops: Vec<&'static str> = srv
        .item_entities()
        .iter()
        .filter_map(|(eid, _)| srv.server.entity_of(*eid))
        .filter_map(|e| match &e.data {
            beichen_player::entity::store::EntData::Item { stack, .. } => Some(stack.item.name()),
            _ => None,
        })
        .collect();
    // `entities/cow` rolls beef 1..3 + leather 0..2 and the port's descent
    // drops every rolled stack, so the vanilla list is never empty.
    assert!(
        !drops.is_empty(),
        "the vanilla cow table still produces drops with no guest handler"
    );
}

// ---------- uhcapi3: dialogs, typed commands, interaction fidelity ----------

/// S13 — `dialogs.show` reaches the client as a `ShowDialog` packet and
/// `dialogs.clear` as a `ClearDialog`.
#[test]
fn a_guest_dialog_reaches_the_client() {
    let Some((mut srv, mut c)) = boot() else { return };
    let before = c
        .all::<mc_protocol::packets::play_clientbound_ui::ShowDialog>()
        .len();
    let eid = srv.eid(N);
    srv.server.run_command(Some(eid), N, "probe dialog", 0);
    // The packet reaches the viewer a few ticks after the command (the client-view ferry: observed 1-6 ticks), so wait on
    // the client view, bounded, rather than a fixed sync (the `barrier` doc: wait on the view when the condition can depend on
    // later ticks).
    c.until(&mut srv, "the ShowDialog from dialogs.show", 400, |c| {
        c.all::<mc_protocol::packets::play_clientbound_ui::ShowDialog>().len() > before
    });
    let after = c
        .all::<mc_protocol::packets::play_clientbound_ui::ShowDialog>();
    assert!(
        after.len() > before,
        "the viewer received a ShowDialog ({before} -> {})",
        after.len()
    );
    // The inline dialog's NBT names the multi_action type.
    let last = after.last().expect("the packet");
    let text = format!("{last:?}");
    assert!(
        text.contains("multi_action"),
        "the dialog is the multi-action shape: {text}"
    );
    assert!(
        c.all::<mc_protocol::packets::play_clientbound_ui::ClearDialog>()
            .len()
            >= 1,
        "and a ClearDialog followed it"
    );
}

/// S10 — a container click now carries slot, click type and shift through the
/// guest event. The probe does not register `inventory-click`, so this asserts
/// the real server's own path is unchanged for a plain click (the fidelity
/// contract itself is the host-fake `click_type_of` mapping plus the record).
#[test]
fn a_plain_container_click_still_works() {
    let Some((mut srv, mut c)) = boot() else { return };
    srv.cmd(&format!("give {N} minecraft:stone 5"));
    c.sync(&mut srv, 3);
    // Pick up and put down in the player inventory menu (container 0).
    c.click(&mut srv, 36);
    c.sync(&mut srv, 2);
    assert_eq!(
        srv.player(N).inventory.carried.0.as_ref().map(|s| s.item.name()),
        Some("minecraft:stone"),
        "a left click still picks the stack up onto the cursor"
    );
}

/// S8 — a manifest `args` list becomes a real Brigadier tree: the client's
/// command graph carries the root, and the typed argument chain parses a
/// player + bounded integer + greedy tail, which the guest then receives as
/// tokens (the same shape the greedy catch-all produced, so a guest needs no
/// change).
#[test]
fn a_typed_manifest_command_parses_its_arguments() {
    let Some((mut srv, mut c)) = boot() else { return };
    // Refresh the command graph so the newly staged typed root is in it.
    c.sync(&mut srv, 3);
    let tree = c.commands.as_ref().expect("the command tree");
    let names: Vec<String> = tree
        .entries
        .get(tree.root_index as usize)
        .map(|root| {
            root.children
                .iter()
                .filter_map(|&i| match &tree.entries.get(i as usize)?.stub {
                    mc_protocol::packets::play_clientbound_ui::CommandNodeStub::Literal { name } => {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        names.iter().any(|n| n == "probetyped"),
        "the typed root is in the graph (got {names:?})"
    );

    // The server parses the typed chain and the guest sees the tokens.
    let eid = srv.eid(N);
    srv.server.run_command(Some(eid), N, "probetyped ApiBot 5 hello there", 0);
    c.until(&mut srv, "the typed command's guest line in chat", 400, |c| {
        c.chat.iter().any(|(_, t)| t.contains("typed nargs="))
    });
    let text = c.chat.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(
        text.contains("typed nargs=3") && text.contains("ApiBot") && text.contains("hello there"),
        "the typed command reached the guest with its tokens: {text}"
    );

    // A non-integer where the tree declares `integer_range` is refused before
    // the guest (the port's parse-time check is the token SHAPE — bounds are
    // the argument decoder's job, a pre-existing property of the dispatcher).
    c.chat.clear();
    srv.server.run_command(Some(eid), N, "probetyped ApiBot notanumber x", 0);
    // A negative check: the window must outlast the client-view latency (observed 1-6 ticks), or a late guest line is missed.
    c.sync(&mut srv, 12);
    let text = c.chat.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
    assert!(
        !text.contains("typed nargs=3"),
        "a non-integer is refused by the typed tree before the guest: {text}"
    );
}

// ---------- R1: `world.create-level-typed` (WIT 0.5.0) ---------------------

/// The synced `minecraft:dimension_type` id of a vanilla type: the value
/// `CommonPlayerSpawnInfo.dimension_type` carries (`DimensionSpec::for_dimension_type`).
fn synced_type_id(name: &str) -> i32 {
    mc_data::synced::entry_id("minecraft:dimension_type", name).expect("a synced dimension type") as i32
}

/// `world.create-level-typed(key, the_end, void)`: the level is created under
/// the key, reports the End dimension type, and is kept loaded.
#[test]
fn a_typed_level_reports_the_named_dimension_type() {
    let Some((mut srv, _c)) = boot() else { return };
    let out = srv.cmd("probe typed uhcmundo:lobby minecraft:the_end");
    assert!(out.contains("typed created=uhcmundo:lobby"), "the guest got the key back: {out}");
    let id = srv
        .server
        .level_by_dimension("uhcmundo:lobby")
        .expect("the typed level is loaded under its key");
    let level = srv.server.level(id);
    assert_eq!(
        level.dimension_type,
        synced_type_id("minecraft:the_end"),
        "the level reports the End dimension type id"
    );
    assert_eq!(level.spec.sea_level, 0, "the End type's sea level (noise settings)");
    // `generated/data/minecraft/dimension_type/the_end.json` (26.3): ambient light 0.25, where
    // the overworld type has 0.0 — the value a client's sky and light read.
    assert!(
        (level.spec.ambient_light - 0.25).abs() < 1e-6,
        "the End type's ambient light is 0.25 (got {})",
        level.spec.ambient_light
    );
    assert!(level.spec.has_ender_dragon_fight, "the End type carries the dragon fight flag");

    // An unknown type is refused: no level, and the guest sees none.
    let unknown = srv.cmd("probe typed uhcmundo:nope minecraft:not_a_type");
    assert!(unknown.contains("typed=none"), "an unknown type returns none: {unknown}");
    assert!(
        srv.server.level_by_dimension("uhcmundo:nope").is_none(),
        "no level is created for an unknown type"
    );
}

/// A player moved into the typed lobby gets a `Respawn` whose
/// `common.dimension_type` is the End id and whose `common.dimension` is the key.
#[test]
fn a_typed_level_respawn_carries_the_type_id() {
    let Some((mut srv, mut c)) = boot() else { return };
    srv.cmd("probe typed uhcmundo:lobby minecraft:the_end");
    let id = srv.server.level_by_dimension("uhcmundo:lobby").expect("the typed level");
    let before = c.count_id(&srv, mc_protocol::packets::play_clientbound_world::Respawn::ID);
    let eid = srv.eid(N);
    srv.server
        .teleport_player(eid, id, mc_data::math::Vec3::new(0.5, 70.0, 0.5), 0.0, 0.0);
    c.sync(&mut srv, 10);
    assert!(
        c.count_id(&srv, mc_protocol::packets::play_clientbound_world::Respawn::ID) > before,
        "the move into the lobby sent a Respawn"
    );
    let respawn = c
        .last::<mc_protocol::packets::play_clientbound_world::Respawn>()
        .expect("the Respawn packet");
    assert_eq!(
        respawn.common.dimension_type,
        synced_type_id("minecraft:the_end"),
        "the Respawn carries the End type id"
    );
    assert_eq!(
        respawn.common.dimension,
        mc_protocol::Identifier::new("uhcmundo", "lobby"),
        "and the lobby's key"
    );
}

/// Region files already under `<world>/dimensions/<ns>/<path>` load into a typed
/// level: a block written into the lobby is saved by `remove_level`, and the level
/// re-created under the same key reads it back from those files.
#[test]
fn pre_placed_region_data_loads_into_a_typed_level() {
    let Some((mut srv, _c)) = boot() else { return };
    srv.cmd("probe typed uhcmundo:region_probe minecraft:the_end");
    let id = srv
        .server
        .level_by_dimension("uhcmundo:region_probe")
        .expect("the typed level");
    // `World::set_block` writes only into a chunk in memory: force-load the
    // chunk holding (1, 70, 1) and wait for the io to install it.
    let cp = mc_data::math::ChunkPos::new(0, 0);
    srv.server.level_mut(id).world.force_loaded.insert(cp);
    srv.server.level_mut(id).world.request_load(cp);
    srv.tick_until("the lobby chunk loads", 400, |s| s.level(id).world.chunks.get(&cp).is_some());
    let pos = mc_data::math::BlockPos::new(1, 70, 1);
    let gold = mc_data::block::Block::from_name("minecraft:gold_block")
        .expect("gold_block is a block")
        .default_state();
    srv.server.set_block(id, pos, gold, beichen_world::update::flags::UPDATE_ALL);
    srv.tick_n(4);
    assert_eq!(
        srv.server.level(id).world.block_state(pos).block().name(),
        "minecraft:gold_block",
        "the setblock landed in the typed level before the unload"
    );
    srv.cmd("save-all flush");
    assert!(srv.server.remove_level(id), "the level unloads (saving its region files)");
    // Saves are queued to the file writer; the region files are read only after it drains.
    beichen_world::fswriter::drain();
    // `<world>/dimensions/<namespace>/<path>/region`: the overworld's `world.dir` is the world root.
    let region_dir = srv
        .server
        .overworld()
        .world
        .dir
        .join("dimensions")
        .join("uhcmundo")
        .join("region_probe")
        .join("region");
    let has_region = std::fs::read_dir(&region_dir)
        .map(|mut d| d.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|x| x == "mca"))))
        .unwrap_or(false);
    assert!(has_region, "a region file was written under {}", region_dir.display());

    // Pre-placed data: copy the saved region file into a key this server never wrote, and
    // create that level (typed End) over it. The gold block must load from the copy.
    let copy_dir = srv
        .server
        .overworld()
        .world
        .dir
        .join("dimensions")
        .join("uhcmundo")
        .join("region_copy")
        .join("region");
    std::fs::create_dir_all(&copy_dir).expect("the copy folder");
    for entry in std::fs::read_dir(&region_dir).expect("the saved region folder").flatten() {
        if entry.path().extension().is_some_and(|x| x == "mca") {
            std::fs::copy(entry.path(), copy_dir.join(entry.file_name())).expect("copy the region file");
        }
    }
    let out = srv.cmd("probe typed uhcmundo:region_copy minecraft:the_end");
    assert!(out.contains("typed created=uhcmundo:region_copy"), "created over the copy: {out}");
    let id2 = srv
        .server
        .level_by_dimension("uhcmundo:region_copy")
        .expect("the level over the pre-placed files");
    let cp2 = mc_data::math::ChunkPos::new(0, 0);
    srv.server.level_mut(id2).world.force_loaded.insert(cp2);
    srv.server.level_mut(id2).world.request_load(cp2);
    let pos = mc_data::math::BlockPos::new(1, 70, 1);
    srv.tick_until("the pre-placed block loads from the region file", 400, |s| {
        s.level(id2).world.block_state(pos).block().name() == "minecraft:gold_block"
    });
}

/// R2 (`entity.spawn-in`): a TNT minecart lands in the named level and in no
/// other; an unknown world spawns nothing and returns false.
#[test]
fn spawn_in_puts_the_minecart_in_the_named_level() {
    let Some((mut srv, _c)) = boot() else { return };
    let out = srv.cmd("probe typed beichen:nether minecraft:the_nether");
    assert!(out.contains("created=beichen:nether"), "the Nether-typed level is created: {out}");
    srv.tick_n(2);
    let nether = srv.server.level_by_dimension("beichen:nether").expect("the created level is loaded");
    let count = |srv: &TestServer, id: LevelId| srv.server.level(id).entities.iter().count();
    let nether_before = count(&srv, nether);
    let overworld_before = count(&srv, LevelId::OVERWORLD);

    let out = srv.cmd("probe spawnin beichen:nether");
    assert!(out.contains("spawnin=true"), "spawn-in into the Nether returns true: {out}");
    assert_eq!(count(&srv, nether), nether_before + 1, "the minecart is in the Nether level");
    assert_eq!(count(&srv, LevelId::OVERWORLD), overworld_before, "and not in the overworld");

    let out = srv.cmd("probe spawnin no-such:world");
    assert!(out.contains("spawnin=false"), "an unknown world returns false: {out}");
    assert_eq!(count(&srv, nether), nether_before + 1, "an unknown world spawns nothing");
}
