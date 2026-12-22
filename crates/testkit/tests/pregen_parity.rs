//! `/pregen` against pregeneration behaviour where the UHC reset script and the staff rely on it
//! (crates/server/src/command/pregen_cmds.rs): the UHC world names, the optional `[world]` on pause, continue and
//! cancel, the saved task file (written on pause, cancel and shutdown), resuming a saved task at its chunk count,
//! `beichen.pregen.resume-on-boot`, and the `beichen.pregen.<sub>` permission nodes.
//!
//! None of these generates terrain: a task is paused, cancelled or saved before its first tick. The chunk walk
//! itself is covered by `pregen_generation`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use beichen_net::{NetEvent, offline_uuid};
use beichen_player::PermSnapshot;
use beichen_server::command::pregen_cmds;
use beichen_testkit::{FakeClient, TestServer};
use mc_protocol::packets::play_clientbound_ui as up;

const NAME: &str = "PregenHost";

fn profiles_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("profiles")
}

/// The saved-task file of the overworld: `<world>/pregen/tasks/overworld.properties`.
fn overworld_task_file(srv: &TestServer) -> PathBuf {
    srv.server
        .overworld()
        .world
        .dir
        .join("pregen")
        .join("tasks")
        .join("overworld.properties")
}

/// Write an unfinished saved task of the overworld, the way Pregen lays its keys out, at `chunks` chunks done.
fn write_saved_task(srv: &TestServer, chunks: u64) {
    let path = overworld_task_file(srv);
    std::fs::create_dir_all(path.parent().expect("the task file has a folder"))
        .expect("create the tasks folder");
    let text = format!(
        "world=minecraft\\:overworld\ncancelled=false\ncenter-x=0\ncenter-z=0\nradius=48\nshape=square\n\
         pattern=region\nchunks={chunks}\ntime=1000\n"
    );
    std::fs::write(&path, text).expect("write the saved task");
}

/// The file's content once every queued save has landed: `write_saved` queues the write on the fs-writer,
/// so a direct read races it without the drain the server's own reader (`load_saved`) makes.
fn read_task_file(srv: &TestServer) -> String {
    assert!(beichen_world::fswriter::drain(), "the fs-writer is alive");
    std::fs::read_to_string(overworld_task_file(srv)).expect("the saved task file exists")
}

fn boot_test_generate() -> TestServer {
    TestServer::with_profile_empty_world("test-generate", profiles_dir())
        .expect("boot test-generate")
}

#[test]
fn the_uhc_world_names_resolve_to_the_vanilla_dimensions() {
    let mut srv = TestServer::new().expect("boot vanilla");
    // Match the deployed world's folder instead of relying on a game-name alias.
    srv.server.core.config.world_dir = srv
        .server
        .core.config
        .world_dir
        .parent()
        .unwrap()
        .join("uhcmundo");
    assert_eq!(
        srv.cmd("pregen world uhcmundo"),
        "Mundo cambiado a minecraft:overworld."
    );
    assert_eq!(
        srv.cmd("pregen world uhcmundo_nether"),
        "Mundo cambiado a minecraft:the_nether."
    );
    assert_eq!(
        srv.cmd("pregen world uhcmundo_the_end"),
        "Mundo cambiado a minecraft:the_end."
    );
    srv.server.core.config.world_dir = srv
        .server
        .core.config
        .world_dir
        .parent()
        .unwrap()
        .join("custom_arena");
    assert_eq!(
        srv.cmd("pregen world custom_arena_nether"),
        "Mundo cambiado a minecraft:the_nether."
    );
}

#[test]
fn a_paused_task_is_saved_in_pregen_layout_and_continue_resumes_it_after_a_reload() {
    let mut srv = boot_test_generate();
    srv.cmd("pregen radius 48");
    assert!(srv.cmd("pregen start overworld").contains("Tarea iniciada"));
    assert_eq!(
        srv.cmd("pregen pause"),
        "Tarea pausada para minecraft:overworld."
    );

    let saved = read_task_file(&srv);
    for line in [
        "world=minecraft\\:overworld",
        "cancelled=false",
        "center-x=0",
        "center-z=0",
        "radius=48",
        "shape=square",
        "pattern=region",
        "chunks=0",
        "time=0",
    ] {
        assert!(
            saved.lines().any(|l| l == line),
            "missing {line} in the saved task:\n{saved}"
        );
    }

    // A reload forgets the running task; `continue` resumes the saved one.
    srv.server.services.pregen = Default::default();
    assert_eq!(srv.cmd("pregen progress"), "No hay tareas en curso.");
    assert_eq!(
        srv.cmd("pregen continue"),
        "Continuando tarea para minecraft:overworld. Continuando pregeneración."
    );
    let progress = srv.cmd("pregen progress");
    assert!(
        progress.contains("Tarea en curso para minecraft:overworld. Procesados: 0 chunks"),
        "{progress}"
    );
}

#[test]
fn continue_resumes_a_saved_task_at_its_chunk_count() {
    let mut srv = boot_test_generate();
    write_saved_task(&srv, 5);
    assert_eq!(
        srv.cmd("pregen continue"),
        "Continuando tarea para minecraft:overworld. Continuando pregeneración."
    );
    // A radius-48 square is 49 chunks: 5 done is 10.20%.
    let progress = srv.cmd("pregen progress");
    assert!(
        progress.contains("Procesados: 5 chunks (10.20%)"),
        "{progress}"
    );
}

#[test]
fn cancel_marks_the_saved_task_cancelled_so_continue_does_not_resume_it() {
    let mut srv = boot_test_generate();
    srv.cmd("pregen radius 48");
    srv.cmd("pregen start overworld");
    srv.cmd("pregen pause");
    assert_eq!(
        srv.cmd("pregen cancel"),
        "Tarea cancelada para minecraft:overworld."
    );

    let saved = read_task_file(&srv);
    assert!(
        saved.lines().any(|l| l == "cancelled=true"),
        "cancel keeps the file, marked:\n{saved}"
    );
    assert_eq!(srv.cmd("pregen continue"), "No hay tareas para continuar.");
    assert_eq!(srv.cmd("pregen progress"), "No hay tareas en curso.");
}

#[test]
fn pause_and_cancel_take_an_optional_world() {
    let mut srv = boot_test_generate();
    srv.cmd("pregen radius 48");
    srv.cmd("pregen start overworld");

    assert!(
        srv.cmd("pregen pause nowhere")
            .contains("Mundo nowhere no encontrado")
    );
    assert_eq!(
        srv.cmd("pregen pause world"),
        "Tarea pausada para minecraft:overworld."
    );
    assert!(
        srv.cmd("pregen progress")
            .contains("Tarea en curso para minecraft:overworld.")
    );

    assert_eq!(
        srv.cmd("pregen cancel world"),
        "Tarea cancelada para minecraft:overworld."
    );
    assert_eq!(srv.cmd("pregen progress"), "No hay tareas en curso.");
}

#[test]
fn a_shutdown_saves_the_running_task_unfinished() {
    let mut srv = boot_test_generate();
    srv.cmd("pregen radius 48");
    srv.cmd("pregen start overworld");

    pregen_cmds::on_shutdown(&srv.server);

    let saved = read_task_file(&srv);
    assert!(saved.lines().any(|l| l == "cancelled=false"), "{saved}");
    assert!(saved.lines().any(|l| l == "chunks=0"), "{saved}");
}

#[test]
fn resume_on_boot_resumes_the_saved_tasks_on_the_first_tick() {
    let mut srv = boot_test_generate();
    write_saved_task(&srv, 3);
    srv.server.core.knobs.beichen.pregen.resume_on_boot = true;
    srv.tick();
    let progress = srv.cmd("pregen progress");
    assert!(progress.contains("Procesados: 3 chunks"), "{progress}");
}

#[test]
fn without_resume_on_boot_a_saved_task_waits_for_continue() {
    let mut srv = boot_test_generate();
    write_saved_task(&srv, 3);
    srv.tick();
    assert_eq!(srv.cmd("pregen progress"), "No hay tareas en curso.");
    assert!(
        srv.cmd("pregen continue")
            .starts_with("Continuando tarea para minecraft:overworld.")
    );
}

/// The snapshot the permission guest would publish for these nodes (`default` group).
fn resolved(nodes: &[(&str, bool)]) -> Arc<PermSnapshot> {
    Arc::new(PermSnapshot::from_nodes(nodes.iter().copied()))
}

fn boot_player() -> (TestServer, FakeClient) {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    let mut c = FakeClient::connect(&mut srv, NAME);
    c.sync(&mut srv, 4);
    (srv, c)
}

fn grant(srv: &mut TestServer, perms: Arc<PermSnapshot>) {
    srv.server.set_player_perms(offline_uuid(NAME), Some(Arc::unwrap_or_clone(perms)));
    srv.tick();
}

fn node_name(node: &up::CommandNode) -> String {
    match &node.stub {
        up::CommandNodeStub::Root => String::new(),
        up::CommandNodeStub::Literal { name } => name.clone(),
        up::CommandNodeStub::Argument { name, .. } => name.clone(),
    }
}

/// The names directly under the `pregen` root of the tree the client was sent.
fn pregen_children(tree: &up::Commands) -> Vec<String> {
    let root = &tree.entries[tree.root_index as usize];
    let pregen = root
        .children
        .iter()
        .map(|&c| &tree.entries[c as usize])
        .find(|n| node_name(n) == "pregen")
        .expect("the tree has a pregen root");
    pregen
        .children
        .iter()
        .map(|&c| node_name(&tree.entries[c as usize]))
        .collect()
}

#[test]
fn a_non_op_granted_one_pregen_subcommand_sees_and_runs_only_that_one() {
    let (mut srv, mut c) = boot_player();
    let eid = c.eid;
    grant(&mut srv, resolved(&[("beichen.pregen.progress", true)]));
    c.sync(&mut srv, 2);
    let tree = c
        .commands
        .clone()
        .expect("the grant resends ClientboundCommands");

    assert_eq!(
        pregen_children(&tree),
        vec!["progress".to_string()],
        "only the granted subcommand is in the tree"
    );

    let out = srv
        .server
        .run_command(Some(eid), NAME, "pregen progress", 0);
    assert!(
        !out.contains("Unknown"),
        "the granted subcommand runs: {out}"
    );

    // The grant opens the path down to `progress`, so `pregen` parses and the ungranted child is the token no
    // child took: Brigadier's `dispatcherUnknownArgument` at that token (`CommandDispatcher.execute`), as the
    // client reports it from the tree it was sent.
    for line in ["pregen start", "pregen cancel"] {
        let out = srv.server.run_command(Some(eid), NAME, line, 0);
        assert!(
            out.contains("Incorrect argument for command"),
            "an ungranted subcommand is refused: {out}"
        );
    }
}

#[test]
fn pregen_controls_alias_and_root_permission_use_the_same_command_tree() {
    let (mut srv, mut c) = boot_player();
    let denied = srv.server.run_command(Some(c.eid), NAME, "pregenerate progress", 0);
    assert!(denied.contains("Unknown or incomplete command"), "{denied}");
    grant(&mut srv, resolved(&[("beichen.pregen", true)]));
    c.sync(&mut srv, 2);
    let tree = c.commands.as_ref().expect("command tree after grant");
    let root = tree.entries.iter().position(|n| node_name(n) == "pregen").unwrap();
    let alias = tree.entries.iter().find(|n| node_name(n) == "pregenerate").unwrap();
    assert_eq!(alias.redirect, Some(root as i32));
    assert_eq!(pregen_children(tree).len(), 9);
    for command in ["pregen progress", "pregenerate progress"] {
        c.chat.clear();
        assert!(srv.server.run_command(Some(c.eid), NAME, command, 0).is_empty());
        c.sync(&mut srv, 2);
        assert!(c.chat.iter().any(|(_, text)| text == "No hay tareas en curso."), "{:?}", c.chat);
    }
    assert!(srv.cmd("chunky progress").contains("Unknown or incomplete command"));
}

#[test]
fn configured_selection_defaults_apply_before_the_first_command_and_alias_can_override_them() {
    let mut srv = boot_test_generate();
    srv.server.services.pregen = Default::default();
    let settings = &mut srv.server.core.knobs.beichen.pregen;
    settings.shape = "circle".into();
    settings.center_x = 128.5;
    settings.center_z = -64.25;
    settings.radius = 32;
    let start = srv.cmd("pregenerate start");
    assert!(start.contains("región circle con centro 128.5, -64.25 y radio 32"), "{start}");
    srv.cmd("pregen pause");
    let saved = read_task_file(&srv);
    assert!(saved.contains("shape=circle\n"));
    assert!(saved.contains("center-x=128.5\n"));
    srv.cmd("pregen cancel");
    srv.cmd("pregenerate radius 48");
    assert!(srv.cmd("pregen start").contains("y radio 48"));
}

#[test]
fn legacy_task_folder_moves_once_and_resumes_without_losing_progress() {
    let mut srv = boot_test_generate();
    write_saved_task(&srv, 7);
    let new = overworld_task_file(&srv).parent().unwrap().to_path_buf();
    let old = srv.server.overworld().world.dir.join("chunky").join("tasks");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::rename(&new, &old).unwrap();
    srv.server.services.pregen = Default::default();
    srv.server.core.knobs.beichen.pregen.resume_on_boot = true;
    pregen_cmds::tick(&mut srv.server);
    assert!(!old.exists());
    assert!(new.is_dir());
    assert!(srv.cmd("pregen progress").contains("Procesados: 7 chunks"));
    srv.cmd("pregen pause");
    assert!(read_task_file(&srv).contains("chunks=7\n"));
}

#[test]
fn pregen_controls_online_threshold_resumes_below_it_and_preserves_manual_pause() {
    // Join on the region fixture before attaching the real player snapshot to the
    // generated world. Only scheduler ticks run below: no terrain or socket timing.
    let (mut lobby, _client) = boot_player();
    let mut srv = boot_test_generate();
    srv.server.players.players = std::mem::take(&mut lobby.server.players.players);
    assert_eq!(srv.server.players.players.len(), 1);
    srv.server.core.knobs.beichen.pregen.pause_at_players = 1;
    srv.server.core.knobs.beichen.pregen.fast_when_empty = false;
    srv.server.core.knobs.beichen.pregen.chunks_per_tick = 1;
    srv.cmd("pregen center 10000 10000");
    srv.cmd("pregen radius 48");
    srv.cmd("pregen start");
    let before = srv.server.overworld().world.loading.len();
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before, "at N: no requests");
    let players = std::mem::take(&mut srv.server.players.players);
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + 1, "below N: resume, one request per tick");
    srv.server.players.players = players;
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + 1, "at N: pause again");
    srv.cmd("pregen pause");
    srv.server.core.knobs.beichen.pregen.pause_at_players = 0;
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + 1, "manual pause survives disabling auto-pause");
    srv.cmd("pregenerate continue");
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + 2, "0 never auto-pauses with players online");
}

#[test]
fn worker_budget_is_capped_by_the_shared_generator_pool() {
    // The outstanding window is `IN_FLIGHT_PER_THREAD` per generator thread the task may use, and
    // `worker_threads` only selects how many of the pool's threads that is: it can never raise the window
    // above `gen_threads`, and a second tick never grows it past the window either.
    let gen_threads = 1;
    let window = pregen_cmds::IN_FLIGHT_PER_THREAD * gen_threads;
    let mut windows = Vec::new();
    for workers in [1, 8] {
        let mut srv = boot_test_generate();
        srv.server.core.knobs.beichen.pregen.fast_when_empty = false;
        assert_eq!(srv.server.core.profile.world.gen_threads, gen_threads);
        srv.server.core.knobs.beichen.pregen.worker_threads = workers;
        srv.server.core.knobs.beichen.pregen.chunks_per_tick = (pregen_cmds::IN_FLIGHT_PER_THREAD * 4) as u32;
        srv.cmd("pregen center 10000 10000");
        srv.cmd("pregen radius 48");
        srv.cmd("pregen start");
        let before = srv.server.overworld().world.loading.len();
        pregen_cmds::tick(&mut srv.server);
        assert_eq!(srv.server.overworld().world.loading.len(), before + window, "worker_threads={workers}");
        pregen_cmds::tick(&mut srv.server);
        assert_eq!(
            srv.server.overworld().world.loading.len(),
            before + window,
            "the outstanding window is bounded (worker_threads={workers})"
        );
        windows.push(srv.server.overworld().world.loading.len() - before);
    }
    assert_eq!(windows[0], windows[1], "worker_threads raised the window past the generator pool's");
}

#[test]
fn migration_never_overwrites_a_newer_saved_task() {
    let mut srv = boot_test_generate();
    write_saved_task(&srv, 7);
    let legacy = srv.server.overworld().world.dir.join("chunky").join("tasks");
    std::fs::create_dir_all(&legacy).unwrap();
    let path = legacy.join("overworld.properties");
    std::fs::write(&path, read_task_file(&srv).replace("chunks=7", "chunks=2")).unwrap();
    srv.server.services.pregen = Default::default();
    srv.cmd("pregenerate continue");
    assert!(srv.cmd("pregen progress").contains("Procesados: 7 chunks"));
    assert!(std::fs::read_to_string(path).unwrap().contains("chunks=2"));
}

#[test]
fn empty_server_fast_mode_stops_on_spawn_prepare_before_the_first_chunk_send() {
    let mut srv = boot_test_generate();
    assert!(srv.server.pregen_fast_mode());
    srv.server.core.knobs.beichen.pregen.fast_when_empty = false;
    assert!(!srv.server.pregen_fast_mode(), "the config switch retains tick-safe operation");
    srv.server.core.knobs.beichen.pregen.fast_when_empty = true;
    let (reply, _received) = tokio::sync::oneshot::channel();
    srv.inject(NetEvent::SpawnPrepare { conn: 1, reply });
    // EVENTS runs before CHUNK_IO. No chunk drain/send has run yet.
    srv.server.pump_events();
    assert!(!srv.server.pregen_fast_mode(), "configuration's spawn waiter disables fast budgets before Join");
}

#[test]
fn joining_player_returns_pregeneration_to_tick_safe_mode() {
    let (mut lobby, _client) = boot_player();
    let (mut lobby2, _client2) = boot_player();
    let mut srv = boot_test_generate();
    srv.cmd("pregen radius 48");
    srv.cmd("pregen start");
    assert!(srv.server.pregen_fast_mode());
    srv.server.players.players = std::mem::take(&mut lobby.server.players.players);
    assert!(srv.server.pregen_fast_mode(), "default fast_max_players=1 keeps full speed for a lone player");
    srv.server.core.knobs.beichen.pregen.fast_max_players = 0;
    assert!(!srv.server.pregen_fast_mode(), "fast_max_players=0 drops to occupied budgets at 1 player");
    srv.server.core.knobs.beichen.pregen.fast_max_players = 1;
    let next_eid = srv.server.players.players.keys().max().copied().unwrap_or(0) + 1;
    let (_, mut second) = lobby2.server.players.players.drain().next().unwrap();
    second.eid = next_eid;
    srv.server.players.players.insert(next_eid, second);
    assert!(!srv.server.pregen_fast_mode(), "2+ online players always use the occupied budgets");
    srv.server.players.players.clear();
    assert!(srv.server.pregen_fast_mode(), "empty-server operation resumes after players leave");
}

#[test]
fn fast_request_window_is_bounded_and_player_join_stops_refilling_it() {
    let (mut lobby, _client) = boot_player();
    let (mut lobby2, _client2) = boot_player();
    let mut srv = boot_test_generate();
    srv.server.core.knobs.beichen.pregen.chunks_per_tick = 1;
    srv.cmd("pregen center 10000 10000");
    srv.cmd("pregen radius 300");
    srv.cmd("pregen start");
    let before = srv.server.overworld().world.loading.len();
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + pregen_cmds::FAST_IN_FLIGHT);
    pregen_cmds::tick(&mut srv.server);
    assert_eq!(srv.server.overworld().world.loading.len(), before + pregen_cmds::FAST_IN_FLIGHT,
        "a second tick must not grow the full window");
    srv.server.players.players = std::mem::take(&mut lobby.server.players.players);
    pregen_cmds::tick(&mut srv.server);
    assert!(srv.server.pregen_fast_mode(), "a lone player stays in fast mode by default");
    let next_eid = srv.server.players.players.keys().max().copied().unwrap_or(0) + 1;
    let (_, mut second) = lobby2.server.players.players.drain().next().unwrap();
    second.eid = next_eid;
    srv.server.players.players.insert(next_eid, second);
    pregen_cmds::tick(&mut srv.server);
    assert!(!srv.server.pregen_fast_mode());
    assert_eq!(srv.server.overworld().world.loading.len(), before + pregen_cmds::FAST_IN_FLIGHT,
        "joining restores the smaller occupied window; already-issued work only drains");
}

#[test]
fn fast_mode_stays_off_between_spawn_ready_and_configuration_ack() {
    let mut srv = TestServer::new().expect("boot vanilla");
    srv.setup_platform();
    assert!(srv.server.pregen_fast_mode());
    let mut client = FakeClient::connect_without_finish(&mut srv, NAME);
    client.until(&mut srv, "finish_configuration", 30_000, |client|
        client.seen_ids().contains(&mc_protocol::packets::configuration::FinishConfiguration::ID));
    assert!(srv.server.players.players.is_empty(), "the client has not acknowledged configuration");
    assert!(!srv.server.pregen_fast_mode(), "spawn-ready must not reopen the fast window before Join");
    srv.tick_n(4);
    assert!(!srv.server.pregen_fast_mode(), "the configuration gap remains tick-safe");
    client.quit(&mut srv);
    srv.tick_until("configuring client disconnect", 600, |server| server.pregen_fast_mode());
}
