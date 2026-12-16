//! Datapack functions: `data/<ns>/function/**/*.mcfunction` loaded from the
//! world's `datapacks/` folder (`ServerFunctionLibrary`, which reads each
//! `CommandFunction` and its `StringTemplate` macro lines), `/function` and
//! `/return` (`FunctionCommand`, `ReturnCommand`), `#minecraft:load` and
//! `#minecraft:tick` (`ServerFunctionManager`), `/reload`, and
//! `/schedule` (`ScheduleCommand`, `TimerQueue`), plus the
//! `execute store` callback (`CommandResultCallback`).

use std::fs;
use std::path::Path;
use beichen_net::offline_uuid;
use beichen_player::PermSnapshot;
use beichen_testkit::{FakeClient, TestServer};

/// Write a `<world>/datapacks/<name>` pack: a `pack.mcmeta` plus `files`
/// (path relative to the pack root, contents).
fn write_pack(world: &Path, name: &str, files: &[(&str, &str)]) {
    let root = world.join("datapacks").join(name);
    fs::create_dir_all(&root).expect("pack dir");
    fs::write(
        root.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"functions test"}}"#,
    )
    .expect("pack.mcmeta");
    for (rel, body) in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("file parent")).expect("file dirs");
        fs::write(path, body).expect("function file");
    }
}

/// `data get storage test:out` (the whole compound).
fn out_storage(srv: &mut TestServer) -> String {
    srv.cmd("data get storage test:out")
}

#[test]
fn debug_profiles_the_requested_ticks_and_traces_the_executed_function_path() {
    let root = beichen_testkit::stage_empty_world().expect("isolated server root");
    let world = root.path().join("world");
    let mut srv = TestServer::over_world(&world).expect("boot");
    write_pack(&world, "trace", &[
        ("data/test/function/outer.mcfunction", "function test:inner\nreturn 3\nsay unreachable\n"),
        ("data/test/function/inner.mcfunction", "data modify storage test:out count set value 7\n"),
    ]);
    srv.cmd("reload");
    assert!(srv.cmd("debug stop").contains("hasn't started"));
    assert!(srv.cmd("debug start").contains("Started tick profiling"));
    assert!(srv.cmd("debug start").contains("already started"));
    srv.tick_n(3);
    let stop = srv.cmd("debug stop");
    assert!(stop.contains("3 tick(s)"), "{stop}");
    let profile = fs::read_dir(root.path().join("debug")).unwrap().next().unwrap().unwrap().path();
    assert!(fs::read_to_string(profile).unwrap().contains("Tick span: 3 ticks"));
    let reply = srv.cmd("debug function test:outer");
    assert!(reply.contains("Traced 3 command(s)"), "{reply}");
    let file = world.parent().unwrap().join("debug").join(reply.split_whitespace().last().unwrap());
    let trace = fs::read_to_string(&file).expect("read trace");
    assert!(trace.contains("[F] test:inner") && trace.contains("[R] 3"), "{trace}");
    assert!(!trace.contains("unreachable"));
    assert!(out_storage(&mut srv).contains("count: 7"));
}

#[test]
fn functions_load_from_world_datapacks_and_run_with_function_command() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "fns",
        &[
            (
                "data/test/function/hello.mcfunction",
                "# a comment line\ndata modify storage test:out a set value 1\n",
            ),
            (
                "data/test/function/cont.mcfunction",
                "data modify storage test:out b set value \\\n  2\n",
            ),
        ],
    );
    srv.cmd("reload");
    assert!(srv.server.core.functions.has(&"test:hello".parse().expect("id")), "test:hello not loaded");

    let out = srv.cmd("function test:hello");
    assert!(out.contains("test:hello"), "function announcement missing: {out}");
    assert!(out_storage(&mut srv).contains("a: 1"), "hello did not run");

    srv.cmd("function test:cont");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("b: 2"), "line continuation not joined: {storage}");
}

/// `FunctionCommand.modifySenderForExecution` caps the source at GAMEMASTERS
/// (`FunctionCommand`,
/// `CommandSourceStack.withMaximumPermission`). `/save-off` needs
/// OWNERS (4), so an op-4 console must not run it from a function body.
#[test]
fn function_execution_caps_console_at_gamemasters() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "fncap",
        &[("data/test/function/cap.mcfunction", "save-off\n")],
    );
    srv.cmd("reload");

    let out = srv.cmd("function test:cap");
    assert!(out.contains("test:cap"), "the function did not run: {out}");
    assert!(
        srv.server.worlds.levels.iter().all(|level| !level.world.no_save),
        "an op-4 function source ran the OWNERS-only /save-off command: {out}",
    );
}

/// Paper's `minecraft.command.function` grant lets a non-op invoke `/function`,
/// but the function source keeps that caller's level instead of raising it to
/// GAMEMASTERS. The body's op-0 `/list` still runs; its op-2 `/data modify` does not.
#[test]
fn function_permission_grant_does_not_raise_the_callers_op_level() {
    const NAME: &str = "FnGrant";
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "fngrant",
        &[(
            "data/test/function/noesc.mcfunction",
            "list\ndata modify storage test:out ran set value 1\n",
        )],
    );
    srv.cmd("reload");
    srv.cmd("data modify storage test:out ran set value 0");
    let client = FakeClient::connect(&mut srv, NAME);
    assert!(srv.server.set_player_perms(
        offline_uuid(NAME),
        Some(PermSnapshot::from_nodes([("minecraft.command.function", true)])),
    ));

    let run = srv.server.run_command_detailed(Some(client.eid), NAME, "function test:noesc", 0);
    assert!(
        run.text.contains("test:noesc")
            || run.feedback.iter().any(|l| l.to_plain().contains("test:noesc")),
        "the function grant did not admit /function: text={:?} feedback={:?}",
        run.text,
        run.feedback,
    );
    assert!(
        !run.text.contains("There are 1 of a max of 20 players online")
            && !run
                .feedback
                .iter()
                .any(|l| l.to_plain().contains("There are 1 of a max of 20 players online")),
        "body output must be suppressed by FunctionCommand.modifySenderForExecution: text={:?} feedback={:?}",
        run.text,
        run.feedback,
    );
    assert!(
        out_storage(&mut srv).contains("ran: 0"),
        "the granted function escalated its op-0 caller to GAMEMASTERS: {:?}",
        run.text,
    );
}

#[test]
fn return_ends_the_frame_and_skips_the_rest_of_the_body() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "ret",
        &[(
            "data/test/function/early.mcfunction",
            "data modify storage test:out c set value 1\nreturn 7\ndata modify storage test:out d set value 1\n",
        )],
    );
    srv.cmd("reload");
    srv.cmd("function test:early");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("c: 1"), "line before return did not run: {storage}");
    assert!(!storage.contains("d: 1"), "line after return ran: {storage}");
}

#[test]
fn load_tag_runs_once_after_reload_and_tick_tag_every_tick() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "lt",
        &[
            ("data/minecraft/tags/function/load.json", r#"{"values":["test:loaded"]}"#),
            ("data/minecraft/tags/function/tick.json", r#"{"values":["test:ticked"]}"#),
            ("data/test/function/loaded.mcfunction", "data modify storage test:out loaded set value 1\n"),
            ("data/test/function/ticked.mcfunction", "data modify storage test:out ticked set value 1\n"),
        ],
    );
    srv.cmd("reload");
    srv.tick_n(1);
    let storage = out_storage(&mut srv);
    assert!(storage.contains("loaded: 1"), "#minecraft:load did not run after reload: {storage}");
    assert!(storage.contains("ticked: 1"), "#minecraft:tick did not run: {storage}");
}

/// `#minecraft:tick` holds the dispatcher out of server state while its body
/// runs. A plugin-style command handler that re-enters dispatch in that window
/// must use the active tree instead of parsing the empty swap-out.
#[test]
fn tick_function_reentrant_command_uses_the_active_dispatcher() {
    let mut srv = TestServer::new().expect("boot");
    let outer = srv.server.commands_mut().literal("reentryouter");
    srv.server.commands_mut().mark_executable(outer);
    srv.server.commands_mut().on(outer, 0, move |ctx| {
        ctx.server.run_command_as(
            None,
            "Server",
            "data modify storage test:out reentered set value 1",
            2,
        );
        Ok(())
    });
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "reentry",
        &[
            ("data/minecraft/tags/function/tick.json", r#"{"values":["test:ticked"]}"#),
            ("data/test/function/ticked.mcfunction", "reentryouter\n"),
        ],
    );
    srv.cmd("reload");
    srv.tick_n(1);
    let storage = out_storage(&mut srv);
    assert!(storage.contains("reentered: 1"), "reentrant command did not run from #minecraft:tick: {storage}");
}

#[test]
fn schedule_function_fires_after_its_delay_and_clear_cancels_it() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "sch",
        &[
            ("data/test/function/late.mcfunction", "data modify storage test:out late set value 1\n"),
            ("data/test/function/gone.mcfunction", "data modify storage test:out gone set value 1\n"),
        ],
    );
    srv.cmd("reload");

    let out = srv.cmd("schedule function test:late 2t");
    assert!(out.contains("test:late"), "schedule reply missing the function: {out}");
    srv.tick_n(1);
    assert!(!out_storage(&mut srv).contains("late: 1"), "scheduled function ran early");
    srv.tick_n(3);
    assert!(out_storage(&mut srv).contains("late: 1"), "scheduled function did not run");

    srv.cmd("schedule function test:gone 2t");
    let cleared = srv.cmd("schedule clear test:gone");
    // The reply must be the cleared-success message, not merely echo the id:
    // a parse failure that never reaches the handler still echoes the input
    // (`Invalid syntax ... test:gone`), which a bare `contains` cannot tell
    // apart from success while the event stays queued and fires below.
    assert!(
        cleared.contains("Removed") || cleared.contains("cleared.success"),
        "clear did not succeed: {cleared}"
    );
    srv.tick_n(4);
    assert!(!out_storage(&mut srv).contains("gone: 1"), "cleared schedule still ran");
}

#[test]
fn scheduled_events_are_saved_to_the_world_and_read_back() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "persist",
        &[("data/test/function/later.mcfunction", "data modify storage test:out later set value 1\n")],
    );
    srv.cmd("reload");
    srv.cmd("schedule function test:later 1000t");
    srv.server.save_all();
    let reloaded = beichen_server::command::functions::TimerQueue::load(&world);
    assert_eq!(reloaded.ids(), vec!["test:later".to_string()]);
}

#[test]
fn run_function_enchantment_effect_runs_the_function_as_the_enchanted_entity() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "enchfx",
        &[("data/test/function/fx.mcfunction", "data modify storage test:out fx set value 1\n")],
    );
    srv.cmd("reload");
    let _client = beichen_testkit::FakeClient::connect(&mut srv, "EnchFx");
    let eid = srv.eid("EnchFx");
    let effect = mc_rules::enchant::AppliedEffect::RunFunction { function: "test:fx".into() };
    beichen_server::gameplay::enchant_effects::apply(
        &mut srv.server,
        eid,
        None,
        &effect,
        mc_data::math::Vec3::new(0.5, 64.0, 0.5),
    );
    assert!(out_storage(&mut srv).contains("fx: 1"), "run_function effect did not run");
}

#[test]
fn macro_lines_take_their_arguments_from_function_with_storage() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "macro",
        &[("data/test/function/m.mcfunction", "$data modify storage test:out m set value $(v)\n")],
    );
    srv.cmd("reload");
    srv.cmd("data modify storage test:args v set value 7");
    srv.cmd("function test:m with storage test:args");
    assert!(out_storage(&mut srv).contains("m: 7"), "macro argument was not substituted");
}

#[test]
fn execute_store_reads_the_function_return_value_and_success() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "store",
        &[
            ("data/test/function/ret5.mcfunction", "return 5\n"),
            ("data/test/function/fall.mcfunction", "data modify storage test:out f set value 1\n"),
            ("data/test/function/failret.mcfunction", "return fail\n"),
        ],
    );
    srv.cmd("reload");
    srv.cmd("execute store result storage test:out r int 1 run function test:ret5");
    srv.cmd("execute store result storage test:out n int 1 run function test:fall");
    srv.cmd("execute store success storage test:out s int 1 run function test:failret");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("r: 5"), "store result did not read the return value: {storage}");
    assert!(!storage.contains("n:"), "a fall-through body reports nothing, so store leaves n unset: {storage}");
    assert!(storage.contains("s: 0"), "return fail must store success 0: {storage}");
}

#[test]
fn function_results_sum_returns_and_return_run_takes_the_first() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "sums",
        &[
            ("data/test/function/ret5.mcfunction", "return 5\n"),
            ("data/test/function/ret2.mcfunction", "return 2\n"),
            ("data/test/function/fall.mcfunction", "data modify storage test:out f set value 1\n"),
            ("data/test/function/failret.mcfunction", "return fail\n"),
            // `return run function` over a tag: a fall-through first, then ret5, then ret2 (never reached).
            ("data/test/function/caller_mixed.mcfunction", "return run function #test:mixed\n"),
            ("data/test/function/caller_failfirst.mcfunction", "return run function #test:failfirst\n"),
            ("data/test/function/caller_fallonly.mcfunction", "return run function #test:fallonly\n"),
            ("data/test/tags/function/sums.json", r#"{"values":["test:ret5","test:ret2"]}"#),
            ("data/test/tags/function/fallonly.json", r#"{"values":["test:fall","test:fall"]}"#),
            ("data/test/tags/function/mixed.json", r#"{"values":["test:fall","test:ret5","test:ret2"]}"#),
            ("data/test/tags/function/failfirst.json", r#"{"values":["test:failret","test:ret5"]}"#),
        ],
    );
    srv.cmd("reload");
    // Several functions: the sum of their returns (5 + 2).
    srv.cmd("execute store result storage test:out sum int 1 run function #test:sums");
    // Every body falls through: no report at all, so the store is not written.
    srv.cmd("execute store result storage test:out none int 1 run function #test:fallonly");
    // `return run function`: the first explicit return (5) is the caller's value.
    srv.cmd("execute store result storage test:out mixed int 1 run function test:caller_mixed");
    // The first return is `return fail` (0): it is the value, and the later ret5 never runs.
    srv.cmd("execute store result storage test:out failfirst int 1 run function test:caller_failfirst");
    // `return run` over fall-through-only bodies: the parent gets (false, 0).
    srv.cmd("execute store result storage test:out fallonly int 1 run function test:caller_fallonly");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("sum: 7"), "several returns are summed: {storage}");
    assert!(!storage.contains("none:"), "no return reports nothing: {storage}");
    assert!(storage.contains("mixed: 5"), "return run takes the first return: {storage}");
    assert!(storage.contains("failfirst: 0"), "a return fail is the first return: {storage}");
    assert!(storage.contains("fallonly: 0"), "return run with no return is (false, 0): {storage}");
}


#[test]
fn return_run_sets_the_frame_value_and_ends_the_frame() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "rr",
        &[(
            "data/test/function/rr.mcfunction",
            "return run data modify storage test:out q set value 9\ndata modify storage test:out after set value 1\n",
        )],
    );
    srv.cmd("reload");
    srv.cmd("function test:rr");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("q: 9"), "return run did not run its tail: {storage}");
    assert!(!storage.contains("after: 1"), "return run did not end the frame: {storage}");
}

#[test]
fn schedule_append_keeps_every_event_and_replace_keeps_one() {
    for (mode, expected) in [("append", 2usize), ("replace", 1usize)] {
        let mut srv = TestServer::new().expect("boot");
        let world = srv.server.core.config.world_dir.clone();
        write_pack(
            &world,
            mode,
            &[("data/test/function/log.mcfunction", "data modify storage test:out log append value 1\n")],
        );
        srv.cmd("reload");
        srv.cmd("data modify storage test:out log set value []");
        srv.cmd("schedule function test:log 2t append");
        srv.cmd(&format!("schedule function test:log 3t {mode}"));
        srv.tick_n(4);
        let storage = out_storage(&mut srv);
        assert_eq!(storage.matches('1').count(), expected, "{mode}: {storage}");
    }
}

#[test]
fn function_with_entity_form_runs_the_function_for_a_player() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "wentity",
        &[("data/test/function/ext.mcfunction", "data modify storage test:out ext set value 1\n")],
    );
    srv.cmd("reload");
    let _client = beichen_testkit::FakeClient::connect(&mut srv, "WithEnt");
    let out = srv.cmd("function test:ext with entity WithEnt");
    assert!(out_storage(&mut srv).contains("ext: 1"), "with entity form did not run: {out}");
}

#[test]
fn function_with_block_form_reads_the_block_entity() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "wblock",
        &[("data/test/function/blk.mcfunction", "data modify storage test:out blk set value 1\n")],
    );
    srv.cmd("reload");
    let _near = beichen_testkit::FakeClient::connect(&mut srv, "BlockNear");
    srv.tp("BlockNear", 0.5, 201.0, 0.5);
    srv.tick_n(3);
    let placed = srv.cmd("setblock 0 201 0 minecraft:chest");
    let out = srv.cmd("function test:blk with block 0 201 0");
    assert!(out_storage(&mut srv).contains("blk: 1"), "with block form did not run: {placed} / {out}");
}

/// `execute run return run <command>`: the tail is a separate command, not another
/// `execute` segment, and its own `run` gives it return mode (`ReturnCommand`).
/// A function tag queued this way stops at the first member that returns
/// (`queueFunctionsAsReturn`, `FunctionCommand`), so the later member's
/// side effect never lands and the first return is the value. Shape from the
/// pre-release review; it must behave as on `f1267ae97`.
#[test]
fn execute_run_return_run_keeps_the_return_mode() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "retrun",
        &[
            ("data/test/function/ret5.mcfunction", "return 5\n"),
            (
                "data/test/function/side.mcfunction",
                "data modify storage test:out side set value 1\n",
            ),
            (
                "data/test/tags/function/ordered.json",
                r#"{"values":["test:ret5","test:side"]}"#,
            ),
        ],
    );
    srv.cmd("reload");
    srv.cmd("execute store result storage test:out v int 1 run execute run return run function #test:ordered");
    let storage = out_storage(&mut srv);
    assert!(storage.contains("v: 5"), "the first return is the value: {storage}");
    assert!(!storage.contains("side:"), "return mode stops before the second member: {storage}");
}

/// With a sequence limit of two and a one-line body, the line still runs: the
/// `/function` call is charged once (`functions::call_function`) and the body line
/// once (`functions::run_body`), like vanilla's queued `CallFunction` + leaf
/// (`tasks/CallFunction`, `tasks/ExecuteCommand`). Shape from
/// the pre-release review; it must behave as on `f1267ae97`.
#[test]
fn sequence_limit_two_runs_a_one_line_function() {
    let mut srv = TestServer::new().expect("boot");
    let world = srv.server.core.config.world_dir.clone();
    write_pack(
        &world,
        "quota",
        &[(
            "data/test/function/one.mcfunction",
            "data modify storage test:out ran set value 1\n",
        )],
    );
    srv.cmd("reload");
    srv.cmd("gamerule max_command_sequence_length 2");
    let out = srv.cmd("function test:one");
    assert!(
        out_storage(&mut srv).contains("ran: 1"),
        "the one body line fits the quota: {out}"
    );
}
