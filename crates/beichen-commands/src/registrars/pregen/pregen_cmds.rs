//! `/pregen` (alias `/pregenerate`) — built-in pregeneration to disk.
//! Commands: `world`, `center`, `radius`, `shape`, `start`,
//! `pause`, `continue`, `cancel` and `progress`.
//!
//! A task walks every chunk of its shape in one world and leaves each one stored on disk, fully generated,
//! then releases it. A request is a [`World::pregen_probe`]: a chunk the region file already holds is skipped
//! without being installed, a missing one goes through the generator like any fresh chunk. Once an installed
//! chunk is `Full` (its post-processing replayed, or it is ring support that never promotes) it is saved
//! ([`World::save_chunk`]) and its unviewed age is set, so the normal unload sweep evicts it. Several worlds may
//! run one task each. Task state lives in `<world>/pregen/tasks/<dimension path>.properties`
//! when it is paused, cancelled or the server stops, and the file is removed when the task finishes. `continue`
//! resumes at the saved chunk count. Defaults and load limits live under `beichen.pregen` in `beichenmc.yml`.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use beichen_world::state::{ChunkStatus, World};
use beichen_world::ticks::WorldTicks;
use mc_protocol::text::Text;
use mc_protocol::packets::play_clientbound_ui as up;
use rustc_hash::FxHashMap;

use crate::{double_at, int_min_at, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;
use beichen_player::Player;
use beichen_state::level::LevelId;
use crate::host::CommandHost;

/// `Commands.LEVEL_GAMEMASTERS`: pregeneration commands need operator level 2 here.
const OP: u8 = 2;


pub use beichen_state::pregen::*;

/// Initial occupied lane width. Fast mode expands to the actual pool width.
fn pool_threads(server: &dyn CommandHost) -> usize {
    (server.core().knobs.beichen.pregen.worker_threads as usize)
        .min(beichen_world::chunkgen::GenerateSpec::resolve_threads(server.core().profile.world.gen_threads))
        .max(1)
}



/// The saved-task file of a level: `<world>/pregen/tasks/<dimension path>.properties`.
fn saved_path(server: &dyn CommandHost, level: LevelId) -> PathBuf {
    let level = server.level(level);
    level
        .world
        .dir
        .join("pregen")
        .join("tasks")
        .join(format!("{}.properties", level.dimension.path))
}

/// Queue `saved` as the task file of `level` on the fs-writer: the write, its fsync and the directory sync run
/// off the tick thread, and a power loss never leaves a half-written or zero-length file. A failed write is
/// logged there, and the task keeps running. Reads that must see a queued save drain the writer first
/// ([`load_saved`]); shutdown drains it after `on_shutdown` saves every task (`main` calls `fswriter::drain`).
fn write_saved(server: &dyn CommandHost, level: LevelId, saved: &SavedTask) {
    beichen_world::fswriter::write_atomic(saved_path(server, level), saved.encode().into_bytes(), "pregen task");
}

/// Save a live task (pause, cancel, shutdown): its selection, its chunk count and its active time.
fn save_task(server: &dyn CommandHost, task: &Task, cancelled: bool) {
    let saved = SavedTask {
        world: task.world_name.clone(),
        cancelled,
        center_x: task.sel.center_x,
        center_z: task.sel.center_z,
        radius: task.sel.radius,
        shape: task.sel.shape,
        chunks: task.resume_point(),
        lanes: Some(task.saved_lanes()),
        time_ms: task.active.as_millis() as u64,
        owner: task.owner.clone(),
    };
    write_saved(server, task.level, &saved);
}

/// The saved task of `level`, when its file holds an unfinished one. A file that cannot be read or decoded, or that
/// names another world, is logged and skipped.
fn load_saved(server: &dyn CommandHost, level: LevelId) -> Option<SavedTask> {
    // The save of a paused or cancelled task is queued on the fs-writer; wait for it so the task just saved is
    // the one this read sees, as it was when the write ran on the tick thread.
    beichen_world::fswriter::drain();
    let path = saved_path(server, level);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!("[Pregen] could not read {}: {e}", path.display());
            return None;
        }
    };
    let saved = match SavedTask::decode(&text) {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!("[Pregen] {} is not a saved task: {e}", path.display());
            return None;
        }
    };
    if saved.world != server.level(level).dimension.to_string() {
        tracing::warn!(
            "[Pregen] {} names world {}, not this one",
            path.display(),
            saved.world
        );
        return None;
    }
    (!saved.cancelled).then_some(saved)
}

/// Delete the saved task of `level` once it has finished.
/// Queued on the FIFO fs-writer so any prior `write_atomic` lands before the delete
/// without blocking the tick thread on `fswriter::drain()` + synchronous unlink.
fn remove_saved(server: &dyn CommandHost, level: LevelId) {
    let path = saved_path(server, level);
    let dim = server.level(level).dimension.to_string();
    beichen_world::fswriter::submit(move || {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!("[Pregen] could not remove the saved task of {dim}: {e}");
            }
        }
    });
}

/// The task that `level`'s saved file holds, resumed at its saved chunk count, when the file holds an unfinished
/// task this server can walk.
fn resume_task(server: &dyn CommandHost, level: LevelId) -> Option<Task> {
    let saved = load_saved(server, level)?;
    let sel = Selection {
        level,
        shape: saved.shape,
        center_x: saved.center_x,
        center_z: saved.center_z,
        radius: saved.radius,
    };
    let checked = check_center(sel.center_x, sel.center_z)
        .and(check_radius(sel.radius))
        .and(if sel.radius < 1 {
            Err("El radio debe ser de al menos 1 bloque.".to_string())
        } else {
            Ok(())
        });
    if let Err(e) = checked {
        tracing::warn!(
            "[Pregen] the saved task for {} cannot be walked: {e}",
            saved.world
        );
        return None;
    }
    if server.level(level).world.generator.is_none() {
        tracing::warn!(
            "[Pregen] the saved task for {} has no terrain generator to resume with",
            saved.world
        );
        return None;
    }
    let window = worker_window(server);
    let threads = pool_threads(server);
    let active = Duration::from_millis(saved.time_ms);
    let mut task = saved
        .lanes
        .as_deref()
        .and_then(|lanes| Task::from_saved_lanes(sel, saved.world.clone(), window, threads, lanes, active))
        .unwrap_or_else(|| Task::new(sel, saved.world, window, threads, saved.chunks, active));
    task.owner = saved.owner;
    Some(task)
}

/// Resume the saved, unfinished task of every level in `only` (every level when `None`) that has no task in memory:
/// `/pregen continue`, and the first tick after a boot with `beichen.pregen.resume-on-boot`.
fn load_saved_tasks(server: &mut dyn CommandHost, only: Option<LevelId>) {
    configure(server);
    let levels: Vec<LevelId> = server
        .worlds().levels
        .iter()
        .map(|l| l.id)
        .filter(|&id| only.is_none_or(|o| o == id))
        .collect();
    for level in levels {
        if server.services().pregen.tasks.iter().any(|t| t.level == level) {
            continue;
        }
        if let Some(task) = resume_task(server, level) {
            tracing::info!("[Pregen] Resumed the saved task for {}.", task.world_name);
            server.services_mut().pregen.tasks.push(task);
        }
    }
}



/// Install the configured selection once, before the first command can edit it.
fn configure(server: &mut dyn CommandHost) {
    if server.services().pregen.configured {
        return;
    }
    server.services_mut().pregen.configured = true;
    let settings = &server.core().knobs.beichen.pregen;
    server.services_mut().pregen.selection = Selection {
        level: LevelId::OVERWORLD,
        shape: Shape::parse(&settings.shape).expect("validated pregen shape"),
        center_x: settings.center_x,
        center_z: settings.center_z,
        radius: settings.radius as i32,
    };
    migrate_tasks(server);
}

/// Reuse the world's worker pool instead of allocating a second terrain cache or generator.
fn worker_window(server: &dyn CommandHost) -> usize {
    IN_FLIGHT_PER_THREAD * pool_threads(server)
}

/// Move old task state once before reading any saved tasks. Existing new files win,
/// so an old cancelled/unfinished task cannot resurrect over a newer task.
fn migrate_tasks(server: &dyn CommandHost) {
    for level in &server.worlds().levels {
        let old = level.world.dir.join("chunky").join("tasks");
        let new = level.world.dir.join("pregen").join("tasks");
        if !old.is_dir() {
            continue;
        }
        let result = (|| -> std::io::Result<()> {
            fs::create_dir_all(new.parent().expect("task parent"))?;
            if !new.exists() {
                return fs::rename(&old, &new);
            }
            for entry in fs::read_dir(&old)? {
                let entry = entry?;
                let target = new.join(entry.file_name());
                if !target.exists() {
                    fs::rename(entry.path(), target)?;
                }
            }
            // A nonempty source contains a conflicting older file: keep it untouched.
            match fs::remove_dir(&old) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
                Err(e) => Err(e),
            }
        })();
        if let Err(e) = result {
            tracing::warn!("[Pregen] could not migrate {}: {e}", old.display());
        }
    }
}

/// Register `/pregen` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("pregen");
    let alias = d.literal("pregenerate");
    d.require(alias, OP);
    d.permission(alias, "beichen.pregen");
    d.nodes[alias].redirect = Some(root);
    d.require(root, OP);
    d.permission(root, "beichen.pregen");

    // pregen — the bare form shows the current selection (Chunky's `/chunky` header).
    d.on(root, OP, pregen_cmd);

    // pregen world <world>
    let world = d.child(root, NodeKind::Literal("world".into()), OP);
    d.permission(world, "beichen.pregen.world");
    let world_arg = d.child(world, word("world"), OP);
    // The bare `world` literal selects the source's own world (Chunky's
    // `/chunky world` with no argument); the argument resolves like
    // `resolve_level`, so the server answers every accepted form.
    d.on(world, OP, world_default_cmd);
    d.ask_server(world_arg);
    d.suggests(world_arg, crate::suggest::Values::Worlds);

    d.on(world_arg, OP, world_cmd);

    // pregen center <x> <z>
    let center = d.child(root, NodeKind::Literal("center".into()), OP);
    d.permission(center, "beichen.pregen.center");
    let center_x = d.child(center, double("x"), OP);
    let center_z = d.child(center_x, double("z"), OP);
    d.on(center_z, OP, center_cmd);

    // pregen radius <blocks>
    let radius = d.child(root, NodeKind::Literal("radius".into()), OP);
    d.permission(radius, "beichen.pregen.radius");
    let radius_arg = d.child(radius, NodeKind::Argument { name: "blocks".into(), arg: ArgumentKind::Integer }, OP);
    d.on(radius_arg, OP, radius_cmd);

    // pregen shape <shape>
    let shape = d.child(root, NodeKind::Literal("shape".into()), OP);
    d.permission(shape, "beichen.pregen.shape");
    let shape_arg = d.child(shape, word("shape"), OP);
    // `square`/`circle` are the two shapes `Shape::parse` accepts.
    d.ask_server(shape_arg);
    d.suggests(shape_arg, crate::suggest::Values::Fixed(&["square", "circle"]));

    d.on(shape_arg, OP, shape_cmd);

    // pregen start [world] [shape] [centerX] [centerZ] [radius]
    let start = d.child(root, NodeKind::Literal("start".into()), OP);
    d.permission(start, "beichen.pregen.start");
    d.on(start, OP, start_cmd);
    let start_world = d.child(start, word("world"), OP);
    d.ask_server(start_world);
    d.suggests(start_world, crate::suggest::Values::Worlds);
    d.on(start_world, OP, start_cmd);
    let start_shape = d.child(start_world, word("shape"), OP);
    d.ask_server(start_shape);
    d.suggests(start_shape, crate::suggest::Values::Fixed(&["square", "circle"]));
    d.on(start_shape, OP, start_cmd);
    let start_x = d.child(start_shape, double("centerX"), OP);
    let start_z = d.child(start_x, double("centerZ"), OP);
    d.on(start_z, OP, start_cmd);
    let start_radius = d.child(start_z, NodeKind::Argument { name: "radius".into(), arg: ArgumentKind::Integer }, OP);
    d.on(start_radius, OP, start_cmd);

    // pregen pause [world] | continue [world] | cancel [world] | progress
    with_optional_world(d, root, "pause", pause_cmd);
    with_optional_world(d, root, "continue", continue_cmd);
    with_optional_world(d, root, "cancel", cancel_cmd);
    let progress = d.child(root, NodeKind::Literal("progress".into()), OP);
    d.permission(progress, "beichen.pregen.progress");
    d.on(progress, OP, progress_cmd);
}

/// `pregen <name> [world]`: the command acts on every task, or on the task of the named world.
fn with_optional_world(
    d: &mut Dispatcher,
    root: usize,
    name: &str,
    handler: fn(&mut CommandCtx) -> Result<(), String>,
) {
    let literal = d.child(root, NodeKind::Literal(name.into()), OP);
    d.permission(literal, format!("beichen.pregen.{name}"));
    d.on(literal, OP, handler);
    let arg_node = d.child(literal, word("world"), OP);
    d.on(arg_node, OP, handler);
    d.ask_server(arg_node);
    d.suggests(arg_node, crate::suggest::Values::Worlds);
}

fn word(name: &str) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg: ArgumentKind::Word }
}

fn double(name: &str) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg: ArgumentKind::Double }
}

/// The argument captured at `at`, or `""` when the command path did not capture it.
fn arg<'a>(ctx: &'a CommandCtx<'_>, at: usize) -> &'a str {
    ctx.parsed.args.get(at).map_or("", String::as_str)
}

fn pregen_prefix() -> Text {
    Text::literal("[Pregen] ").named("gold")
}

/// One reply line to the source (`send_feedback`: the source's own line, no admin copy).
fn reply(ctx: &mut CommandCtx, line: String) {
    crate::player_cmds::send_feedback(ctx, style_pregen_line(&line));
}

fn style_pregen_line(line: &str) -> Text {
    let color = if line.starts_with("No hay ") {
        "gray"
    } else if line.starts_with("Tarea pausada") || line.starts_with("Tarea cancelada") {
        "yellow"
    } else if line.starts_with("Tarea iniciada") || line.starts_with("Continuando") {
        "green"
    } else {
        "aqua"
    };
    pregen_prefix().then(Text::literal(line.to_string()).named(color))
}

/// Resolve loaded dimensions by key, Bukkit name or on-disk folder name.
fn resolve_level(server: &dyn CommandHost, name: &str) -> Option<LevelId> {
    let (namespace, path) = name.split_once(':').unwrap_or(("minecraft", name));
    let vanilla_path = match path {
        "world" => "overworld",
        "world_nether" | "nether" => "the_nether",
        "world_the_end" | "end" => "the_end",
        other => other,
    };
    let world_folder = server.core().config.world_dir.file_name().and_then(|s| s.to_str());
    server
        .worlds().levels
        .iter()
        .find(|level| {
            if level.dimension.namespace == namespace && level.dimension.path == vanilla_path {
                return true;
            }
            if name == beichen_state::world_names::world_name_of(&level.dimension)
                || level.world.dir.file_name().and_then(|s| s.to_str()) == Some(name)
            {
                return true;
            }
            // Bukkit's vanilla dimension folders derive from the world root name.
            if namespace == "minecraft" && level.dimension.namespace == "minecraft" {
                let suffix = world_folder.and_then(|folder| path.strip_prefix(folder));
                return matches!(
                    (level.dimension.path.as_str(), suffix),
                    ("overworld", Some(""))
                        | ("the_nether", Some("_nether"))
                        | ("the_end", Some("_the_end"))
                );
            }
            false
        })
        .map(|level| level.id)
}

fn world_not_found(server: &dyn CommandHost, name: &str) -> String {
    let available: Vec<String> = server.worlds().levels.iter().map(|l| l.dimension.to_string()).collect();
    format!("Mundo {name} no encontrado. Mundos disponibles: {}", available.join(", "))
}

fn shape_not_found(name: &str) -> String {
    format!("Forma {name} no encontrada. Formas disponibles: circle, square")
}

/// The centre must lie within the world limit (`Input.isPastWorldLimit`, the world border's own bound). The chunk
/// coordinates of a walk then stay well inside `i32`.
fn check_center(x: f64, z: f64) -> Result<(), String> {
    if !x.is_finite() || !z.is_finite() || x.abs() > MAX_CENTER || z.abs() > MAX_CENTER {
        return Err(format!("El centro debe estar a menos de {} bloques del origen.", MAX_CENTER as i64));
    }
    Ok(())
}

/// The radius is capped at [`MAX_RADIUS`] blocks: a walk over a larger shape could not finish anyway, and its one-time
/// chunk count would stall the command.
fn check_radius(blocks: i32) -> Result<(), String> {
    if blocks > MAX_RADIUS {
        return Err(format!("El radio no puede superar {MAX_RADIUS} bloques."));
    }
    Ok(())
}

/// Bare `/pregen` (Chunky's `/chunky` with no subcommand): the current selection.
fn pregen_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let sel = ctx.server.services().pregen.selection;
    reply(
        ctx,
        format!(
            "Pregeneración: mundo {}, forma {}, centro {}, {}, radio {}.",
            ctx.server.level(sel.level).dimension,
            sel.shape.name(),
            sel.center_x + 0.0,
            sel.center_z + 0.0,
            sel.radius,
        ),
    );
    Ok(())
}

/// Bare `pregen world` (Chunky's `/chunky world` with no argument): the world
/// the source stands in — the console's source level is the overworld.
fn world_default_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let level = ctx.source_level();
    ctx.server.services_mut().pregen.selection.level = level;
    let line = format!("Mundo cambiado a {}.", ctx.server.level(level).dimension);
    reply(ctx, line);
    Ok(())
}

fn world_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let name = arg(ctx, 0).to_string();
    let level = resolve_level(&*ctx.server, &name).ok_or_else(|| world_not_found(&*ctx.server, &name))?;
    ctx.server.services_mut().pregen.selection.level = level;
    let line = format!("Mundo cambiado a {}.", ctx.server.level(level).dimension);
    reply(ctx, line);
    Ok(())
}

fn center_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let x = double_at(ctx, 0, -f64::MAX, f64::MAX)?;
    let z = double_at(ctx, 1, -f64::MAX, f64::MAX)?;
    check_center(x, z)?;
    ctx.server.services_mut().pregen.selection.center_x = x;
    ctx.server.services_mut().pregen.selection.center_z = z;
    reply(ctx, format!("Centro cambiado a {}, {}.", x + 0.0, z + 0.0));
    Ok(())
}

fn radius_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let blocks = int_min_at(ctx, 0, 1)?;
    check_radius(blocks)?;
    ctx.server.services_mut().pregen.selection.radius = blocks;
    reply(ctx, format!("Radio cambiado a {blocks}."));
    Ok(())
}

fn shape_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let name = arg(ctx, 0).to_string();
    let shape = Shape::parse(&name).ok_or_else(|| shape_not_found(&name))?;
    ctx.server.services_mut().pregen.selection.shape = shape;
    reply(ctx, format!("Forma cambiada a {}.", shape.name()));
    Ok(())
}

/// `start` with 0, 1, 2 (`world`, `shape`) or 4 (`centerX centerZ`) or 5 (`radius`) arguments: each argument
/// the path captured overwrites the selection, then the selection starts a task.
fn start_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    configure(ctx.server);
    let captured = ctx.parsed.args.len();
    if captured >= 1 {
        let name = arg(ctx, 0).to_string();
        let level = resolve_level(&*ctx.server, &name).ok_or_else(|| world_not_found(&*ctx.server, &name))?;
        ctx.server.services_mut().pregen.selection.level = level;
    }
    if captured >= 2 {
        let name = arg(ctx, 1).to_string();
        ctx.server.services_mut().pregen.selection.shape = Shape::parse(&name).ok_or_else(|| shape_not_found(&name))?;
    }
    if captured >= 4 {
        let x = double_at(ctx, 2, -f64::MAX, f64::MAX)?;
        let z = double_at(ctx, 3, -f64::MAX, f64::MAX)?;
        ctx.server.services_mut().pregen.selection.center_x = x;
        ctx.server.services_mut().pregen.selection.center_z = z;
    }
    if captured >= 5 {
        ctx.server.services_mut().pregen.selection.radius = int_min_at(ctx, 4, 1)?;
    }
    begin(ctx)
}

/// Start a task from the selection (`StartCommand`'s `startAction`), refusing a second task on one world.
fn begin(ctx: &mut CommandCtx) -> Result<(), String> {
    let sel = ctx.server.services().pregen.selection;
    check_center(sel.center_x, sel.center_z)?;
    check_radius(sel.radius)?;
    let world_name = ctx.server.level(sel.level).dimension.to_string();
    if ctx.server.services().pregen.tasks.iter().any(|t| t.level == sel.level) {
        return Err(format!("Ya existe una tarea para {world_name}!"));
    }
    if sel.radius < 1 {
        return Err("El radio debe ser de al menos 1 bloque.".to_string());
    }
    if ctx.server.level(sel.level).world.generator.is_none() {
        return Err(format!("El mundo {world_name} no tiene generador de terreno; no se puede pregenerar."));
    }
    let window = worker_window(ctx.server);
    let mut task = Task::new(
        sel,
        world_name.clone(),
        window,
        pool_threads(ctx.server),
        0,
        Duration::ZERO,
    );
    // `StartCommand`'s `sender.isPlayer()` → `setOwner(sender.getName())`
    // (Chunky `StartCommand`): a player start gets the interval
    // progress line in chat; a console/RCON start gets only the console line.
    task.owner = ctx
        .player
        .and_then(|eid| ctx.server.players().players.get(&eid))
        .map(|p| p.identity.name.clone());
    ctx.server.services_mut().pregen.tasks.push(task);
    reply(
        ctx,
        format!(
            "Tarea iniciada en {world_name}: región {} con centro {}, {} y radio {}. Iniciando pregeneración.",
            sel.shape.name(),
            sel.center_x + 0.0,
            sel.center_z + 0.0,
            sel.radius,
        ),
    );
    Ok(())
}

/// The `[world]` argument of `pause`, `continue` and `cancel`: the level it names, or `None` for every task.
fn target_world(ctx: &CommandCtx<'_>) -> Result<Option<LevelId>, String> {
    match ctx.parsed.args.first() {
        None => Ok(None),
        Some(name) => resolve_level(&*ctx.server, name)
            .map(Some)
            .ok_or_else(|| world_not_found(&*ctx.server, name)),
    }
}

/// Whether `task` is one the `[world]` argument of the command selects.
fn in_scope(task: &Task, only: Option<LevelId>) -> bool {
    only.is_none_or(|level| task.level == level)
}

/// `pause`: each selected task stops issuing requests, and its saved file records where it stands.
fn pause_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let only = target_world(ctx)?;
    let server = &mut *ctx.server;
    let mut names = Vec::new();
    for i in 0..server.services().pregen.tasks.len() {
        if !in_scope(&server.services().pregen.tasks[i], only) {
            continue;
        }
        server.services_mut().pregen.tasks[i].paused = true;
        let lvl = server.services().pregen.tasks[i].level;
        if let Some(generator) = &server.level(lvl).world.generator {
            generator.set_pregen_mode(false);
        }
        save_task(server, &server.services().pregen.tasks[i], false);
        names.push(server.services().pregen.tasks[i].world_name.clone());
    }
    if names.is_empty() {
        reply(ctx, "No hay tareas para pausar.".to_string());
    }
    for name in names {
        reply(ctx, format!("Tarea pausada para {name}."));
    }
    Ok(())
}

/// `continue`: the selected tasks issue requests again. A level with no task in memory resumes its saved task.
fn continue_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let only = target_world(ctx)?;
    let server = &mut *ctx.server;
    load_saved_tasks(server, only);
    let mut names = Vec::new();
    for task in server.services_mut().pregen.tasks.iter_mut() {
        if in_scope(task, only) {
            task.paused = false;
            names.push(task.world_name.clone());
        }
    }
    if names.is_empty() {
        reply(ctx, "No hay tareas para continuar.".to_string());
    }
    for name in names {
        reply(ctx, format!("Continuando tarea para {name}. Continuando pregeneración."));
    }
    Ok(())
}

/// `cancel`: the selected tasks are dropped and their saved files marked cancelled, so `continue` does not resume
/// them. A level with no task in memory has its unfinished saved task cancelled the same way.
fn cancel_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let only = target_world(ctx)?;
    let server = &mut *ctx.server;
    let (cancelled, kept): (Vec<Task>, Vec<Task>) = std::mem::take(&mut server.services_mut().pregen.tasks)
        .into_iter()
        .partition(|t| in_scope(t, only));
    server.services_mut().pregen.tasks = kept;
    let mut names = Vec::new();
    for task in &cancelled {
        if let Some(generator) = &server.level(task.level).world.generator {
            generator.set_pregen_mode(false);
        }
        save_task(server, task, true);
        names.push(task.world_name.clone());
    }
    let levels: Vec<LevelId> = server
        .worlds().levels
        .iter()
        .map(|l| l.id)
        .filter(|&id| only.is_none_or(|o| o == id))
        .collect();
    for level in levels {
        if cancelled.iter().any(|t| t.level == level) {
            continue;
        }
        if let Some(mut saved) = load_saved(server, level) {
            saved.cancelled = true;
            write_saved(server, level, &saved);
            names.push(saved.world);
        }
    }
    if names.is_empty() {
        reply(ctx, "No hay tareas para cancelar.".to_string());
    }
    for name in names {
        reply(ctx, format!("Tarea cancelada para {name}."));
    }
    Ok(())
}

fn progress_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let lines: Vec<String> = ctx.server.services().pregen.tasks.iter().map(Task::update_line).collect();
    if lines.is_empty() {
        reply(ctx, "No hay tareas en curso.".to_string());
    }
    for line in lines {
        reply(ctx, line);
    }
    Ok(())
}

/// The stall dump of one task: its walk cursors, the requests in flight with each one's state and 3×3 ring
/// ([`World::pregen_stall_report`]), and the generator's dispatch queue and active chunks.
fn stall_report(task: &Task, world: &World) -> String {
    let lanes: Vec<(usize, usize, usize)> = task.lanes.iter().map(|l| (l.start, l.next, l.end)).collect();
    let mut out = format!(
        "processed={} in_flight={} retry={:?} exhausted={} lanes(start,next,end)={lanes:?}",
        task.processed,
        task.in_flight.len(),
        task.retry,
        task.exhausted,
    );
    for pos in task.in_flight.iter().take(16) {
        out.push_str("\n  ");
        out.push_str(&world.pregen_stall_report(*pos));
    }
    if let Some(generator) = &world.generator {
        out.push_str("\n  dispatch: ");
        out.push_str(&generator.pregen_dispatch_report());
    }
    out
}

/// [`stall_report`] for every running task, for tests and debugging hooks.
#[doc(hidden)]
pub fn stall_reports(server: &dyn CommandHost) -> Vec<String> {
    server
        .services().pregen
        .tasks
        .iter()
        .map(|task| stall_report(task, &server.worlds().levels[task.level.0 as usize].world))
        .collect()
}

/// Drain completions and issue at most the remaining global request budget.
/// Returns the interval progress line when this tick crossed
/// `beichen.pregen.progress-interval-seconds`: `tick` prints it to the
/// console and sends it to the task's owner (`GenerationTask.update`,
/// `GenerationTask`).
fn advance(task: &mut Task, world: &mut World, ticks: &WorldTicks, now: Instant, blocked: bool, fast: bool, budget: &mut u32, report_every: Duration) -> Option<String> {
    let elapsed = now.duration_since(task.last_tick);
    task.last_tick = now;
    let paused = task.paused || blocked;
    if !paused {
        task.active += elapsed;
    }

    // Completions. A chunk the region file held was reported by its probe; an installed chunk is stored once it
    // is `Full` — its post-processing marks replayed (`LevelChunk.postProcessGeneration`, gated on its 3×3,
    // `ChunkMap.prepareTickingChunk`). A chunk that is neither resident, stored nor loading
    // lost its request, so the request is made again.
    let stored = world.take_pregen_stored();
    let mut done = 0u64;
    task.in_flight.retain(|&pos| {
        if world.terrain_quarantined(pos) {
            tracing::warn!(world = %task.world_name, ?pos, "[Pregen] skipping quarantined chunk");
            done += 1;
            return false;
        }
        if stored.contains(&pos) {
            done += 1;
            return false;
        }
        if world.chunk(pos).is_some() {
            // Settled = replayed to `Full`: the walk chunk's 3×3 finished
            // its decoration passes (the generator only delivers a chunk
            // after every pass that can write into it has run — the
            // FEATURES step's ±1 neighbourhood, `blockStateWriteRadius`)
            // and its post-processing marks have replayed. Anything else
            // (a marked chunk still pending, ring support) is not saved
            // yet; it keeps resident below.
            let settled = world.chunk(pos).is_some_and(|lc| lc.status == ChunkStatus::Full);
            if !settled {
                // Still waiting for its neighbourhood: keep it resident and its claim held. The sweep would otherwise
                // evict it after 200 unviewed ticks, which drops the claim, and the next request would read it back.
                world.pregen_keep(pos, fast);
                return true;
            }
            world.save_chunk(pos, ticks);
            if let Some(lc) = world.chunk_mut(pos) {
                lc.unviewed_ticks = RELEASED_UNVIEWED_TICKS;
            }
            done += 1;
            return false;
        }
        if world.loading.contains(&pos) {
            return true;
        }
        task.retry.push(pos);
        false
    });
    task.processed += done;
    if done > 0 {
        task.progress_at = (task.processed, now);
        task.stall_reported = false;
    } else if !paused
        && !task.in_flight.is_empty()
        && !task.stall_reported
        && now.duration_since(task.progress_at.1) >= STALL_REPORT_AFTER
    {
        task.stall_reported = true;
        tracing::warn!(world = %task.world_name, "[Pregen] stalled: {}", stall_report(task, world));
    }

    // Requests: the window refills while the task runs; retries go first.
    // Backpressure: cap new walk probes while storage writes or unpinned resident chunks
    // are backed up so empty-server fast pregen cannot outrun disk/unload and OOM small
    // containers. In-flight chunks and retries always drain unhindered.
    const PREGEN_MAX_PENDING_SAVES: usize = 512;
    const PREGEN_MAX_RESIDENT_CHUNKS: usize = 1536;
    let backpressured = world.pending_chunk_saves() >= PREGEN_MAX_PENDING_SAVES
        || world.chunks.len() >= world.pinned_chunks_approx() + PREGEN_MAX_RESIDENT_CHUNKS;
    let window = if fast { FAST_IN_FLIGHT.max(task.lanes.len()) } else { task.window };
    let first_new = task.in_flight.len();
    while !paused && *budget > 0 && task.in_flight.len() < window {
        let next = match task.retry.pop() {
            Some(pos) => pos,
            None if backpressured => break,
            None if !task.exhausted => match task.next_pos(fast) {
                Some(pos) => pos,
                None => {
                    // Every lane busy is not the end of the walk: only the last cell marks it exhausted.
                    task.exhausted = task.walk_done();
                    break;
                }
            },
            None => break,
        };
        // A `false` answer means the chunk is resident or already loading; it is tracked either way.
        *budget -= 1;
        task.in_flight.push(next);
        task.current = next;
    }
    world.pregen_batch(&task.in_flight[first_new..], fast);

    if !paused && !report_every.is_zero() && now.duration_since(task.last_report) >= report_every {
        task.last_report = now;
        if let Some(generator) = &world.generator {
            let bodies: [u64; 12] = std::array::from_fn(|i|
                generator.cache.stats.status_bodies_by_status[i].load(std::sync::atomic::Ordering::Relaxed));
            tracing::debug!(
                world = %task.world_name, fast, in_flight = task.in_flight.len(),
                loading = world.loading.len(), pending = generator.pending(),
                gen_backlog = world.gen_backlog_len(), io_backlog = world.io_backlog_len(),
                status_bodies = ?bodies, memory = ?generator.memory_report(),
                "[Pregen] pipeline"
            );
        }
        return Some(task.update_line());
    }
    None
}

/// One server tick of every running task (a `Server::systems` entry, after the chunk installs). The first tick after
/// boot resumes the saved tasks when `beichen.pregen.resume-on-boot` is set.
pub fn tick(server: &mut dyn CommandHost) {
    tick_dyn(server);
}

fn tick_dyn(server: &mut dyn CommandHost) {
    configure(server);
    if !server.services().pregen.booted {
        server.services_mut().pregen.booted = true;
        if server.core().knobs.beichen.pregen.resume_on_boot {
            load_saved_tasks(server, None);
        }
    }
    let count = server.services().pregen.tasks.len();
    if count == 0 {
        return;
    }
    let fast = server.pregen_fast_mode();
    let (pause_at_players, chunks_per_tick, progress_interval_seconds) = {
        let settings = &server.core().knobs.beichen.pregen;
        (settings.pause_at_players, settings.chunks_per_tick, settings.progress_interval_seconds)
    };
    let blocked = pause_at_players != 0
        && server.players().players.len() >= pause_at_players as usize;
    let mut budget = if fast { u32::MAX } else { chunks_per_tick };
    let report_every = Duration::from_secs(progress_interval_seconds as u64);
    let now = Instant::now();
    // Rotate the first task so a world cannot monopolize the global request budget.
    let first = server.services().pregen.next_task % count;
    for offset in 0..count {
        let i = (first + offset) % count;
        let (_, worlds, players, _, services) = server.split_all_mut();
        let task = &mut services.pregen.tasks[i];
        let level = &mut worlds.levels[task.level.0 as usize];
        let world = &mut level.world;
        if let Some(generator) = &world.generator {
            generator.set_pregen_mode(!blocked && !task.paused);
        }
        if fast {
            task.expand_lanes(world.generator.as_ref().map_or(1, |generator| generator.threads()));
        }
        if let Some(line) = advance(task, world, &level.world_ticks, now, blocked, fast, &mut budget, report_every) {
            tracing::info!("[Pregen] {line}");
            notify_owner(&players.players, &players.player_name_index, task, line);
        }
    }
    server.services_mut().pregen.next_task = (first + 1) % count;
    let mut i = 0;
    while i < server.services().pregen.tasks.len() {
        let task = &server.services().pregen.tasks[i];
        if task.exhausted && task.in_flight.is_empty() && task.retry.is_empty() {
            let task = server.services_mut().pregen.tasks.remove(i);
            remove_saved(server, task.level);
            let line = task.done_line();
            tracing::info!("[Pregen] {line}");
            // The generator's footprint counters, read the way the export's `generator:` line reads them. They are
            // cumulative since the generator started: a walk's own share is the difference between two lines.
            if let Some(generator) = &server.level(task.level).world.generator {
                generator.set_pregen_mode(false);
                let stats = &generator.cache.stats;
                let load = |c: &std::sync::atomic::AtomicU64| c.load(std::sync::atomic::Ordering::Relaxed);
                let passes = load(&stats.decoration_passes);
                let wait_s = load(&stats.footprint_wait_ns) as f64 / 1e9;
                tracing::info!(
                    "[Pregen] generator: {passes} decoration passes, {} reads outside the footprint, footprint wait {wait_s:.1} s ({:.3} ms per pass)",
                    load(&stats.outer_reads_outside_footprint),
                    if passes > 0 { wait_s * 1e3 / passes as f64 } else { 0.0 },
                );
            }
            // The owner gets the completion too (Chunky `GenerationTask`).
            notify_owner(&server.players().players, &server.players().player_name_index, &task, line);
            beichen_state::trim_allocator();
        } else {
            i += 1;
        }
    }
}

/// Echo a progress/completion line to the task's owner while they are online
/// (Chunky `getServer().getPlayer(owner).ifPresent(progress::sendUpdate)`,
/// `GenerationTask` — `silent` in Chunky mutes only the console
/// copy, the owner still gets theirs, `GenerationTask`).
/// Field borrows: `tick` calls this while `task` borrows `server.pregen`,
/// so it takes the player maps, not `server`.
fn notify_owner(
    players: &FxHashMap<i32, Player>,
    name_index: &FxHashMap<String, Vec<i32>>,
    task: &Task,
    line: String,
) {
    let Some(owner) = task.owner.as_deref() else { return };
    let Some(eid) = crate::host::name_index_eid(name_index, owner) else { return };
    if let Some(p) = players.get(&eid) {
        p.conn.send(up::SystemChat::ID, &up::SystemChat { content: style_pregen_line(&line), overlay: false });
    }
}


/// Server shutdown (`tick::close_world`): every running task is saved unfinished, so `/pregen continue` (or
/// `resume_on_boot`) resumes it after the next boot. Chunks already stored stay stored.
pub fn on_shutdown(server: &dyn CommandHost) {
    let server = server.as_command_host();
    for task in &server.services().pregen.tasks {
        save_task(server, task, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::math::ChunkPos;

    /// The lane (issue frontier) that owns `pos`.
    fn lane_of(task: &Task, pos: ChunkPos) -> usize {
        let slot = task.walk.slot_of(pos);
        task.lanes.iter().position(|lane| slot >= lane.start && slot < lane.end)
            .expect("issued chunk belongs to a lane")
    }

    fn walk(shape: Shape, cx: f64, cz: f64, radius: i32) -> Walk {
        Walk::new(Selection { level: LevelId::OVERWORLD, shape, center_x: cx, center_z: cz, radius })
    }

    /// Every chunk the walk yields, in order.
    fn order(mut w: Walk) -> Vec<ChunkPos> {
        let mut out = Vec::new();
        while let Some(p) = w.advance() {
            out.push(p);
        }
        out
    }

    #[test]
    fn square_radius_48_covers_seven_chunks_a_side() {
        let w = walk(Shape::Square, 0.0, 0.0, 48);
        assert_eq!(w.total(), 49);
        let got = order(walk(Shape::Square, 0.0, 0.0, 48));
        for cx in -3..=3 {
            for cz in -3..=3 {
                assert!(got.contains(&ChunkPos::new(cx, cz)), "chunk {cx},{cz} missing");
            }
        }
        assert_eq!(got.len(), 49);
    }

    #[test]
    fn walk_is_region_by_region() {
        // A radius that spans two regions along x: every chunk of region 0 comes before any of region 1.
        let got = order(walk(Shape::Square, 0.0, 0.0, 600));
        let region_of = |p: &ChunkPos| (p.x.div_euclid(32), p.z.div_euclid(32));
        let mut seen = Vec::new();
        for p in &got {
            let r = region_of(p);
            if seen.last() != Some(&r) {
                assert!(!seen.contains(&r), "region {r:?} was left and entered again");
                seen.push(r);
            }
        }
        assert!(seen.len() > 1);
    }

    #[test]
    fn circle_leaves_the_corners_out() {
        let square = walk(Shape::Square, 0.0, 0.0, 48).total();
        let circle = walk(Shape::Circle, 0.0, 0.0, 48).total();
        assert!(circle < square);
        assert!(order(walk(Shape::Circle, 0.0, 0.0, 48)).contains(&ChunkPos::new(0, 0)));
        assert!(!order(walk(Shape::Circle, 0.0, 0.0, 48)).contains(&ChunkPos::new(3, 3)));
    }

    #[test]
    fn hms_pads_minutes_and_seconds() {
        assert_eq!(hms(0), "0:00:00");
        assert_eq!(hms(3725), "1:02:05");
    }

    /// Every chunk a task issues, in issue order, with `threads` lanes and `done` chunks of its walk
    /// already finished.
    fn task_order(threads: usize, done: u64) -> Vec<ChunkPos> {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 8, threads, done, Duration::ZERO);
        let mut out = Vec::new();
        while let Some(p) = task.next_pos(false) {
            out.push(p);
        }
        out
    }

    #[test]
    fn one_lane_is_the_sequential_walk() {
        // Lane count equals the generator thread count; with one thread the issue order is the walk's.
        assert_eq!(task_order(1, 0), order(walk(Shape::Square, 0.0, 0.0, 300)));
    }

    #[test]
    fn lanes_issue_every_chunk_exactly_once() {
        let mut got = task_order(4, 0);
        let mut want = order(walk(Shape::Square, 0.0, 0.0, 300));
        got.sort_by_key(|p| (p.x, p.z));
        want.sort_by_key(|p| (p.x, p.z));
        assert_eq!(got, want);
    }

    #[test]
    fn resumed_task_issues_only_the_unfinished_chunks() {
        // The saved `chunks` key is a chunk count: resuming at `k` issues the walk's k-th chunk and every
        // chunk after it, none of the finished ones and none twice.
        let k = 1000u64;
        let all = order(walk(Shape::Square, 0.0, 0.0, 300));
        assert!(all.len() as u64 > k, "the fixture walk has {} chunks", all.len());
        let mut want = all[k as usize..].to_vec();
        let mut got = task_order(3, k);
        assert_eq!(got.len(), want.len(), "the resumed walk issued a finished chunk or skipped one");
        got.sort_by_key(|p| (p.x, p.z));
        want.sort_by_key(|p| (p.x, p.z));
        assert_eq!(got, want);
    }

    #[test]
    fn a_task_saves_the_chunk_count_it_resumes_from() {
        // `chunks` is a count of chunks, not a grid cell: `/pregen radius 48` spans four region cells
        // (4096 cells) for 49 chunks, so the 8th chunk's cell is far past 7. A paused task must save the
        // count, before its window fills and while requests are still in flight.
        for (threads, done) in [(1usize, 7u64), (2, 7), (1, 40), (4, 48)] {
            let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 48 };
            let mut task = Task::new(sel, String::new(), 32, threads, done, Duration::ZERO);
            assert_eq!(task.resume_point(), done, "a freshly resumed task saves its own count ({threads} lanes)");
            for _ in 0..32 {
                let Some(pos) = task.next_pos(false) else { break };
                task.in_flight.push(pos);
            }
            assert!(!task.in_flight.is_empty(), "the window issued a request ({threads} lanes)");
            assert_eq!(task.resume_point(), done, "in-flight requests do not move the saved count ({threads} lanes)");
        }
    }

    #[test]
    fn occupied_multi_lane_pipelines_up_to_fair_per_lane_cap() {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 8, 2, 0, Duration::ZERO);
        assert_eq!(task.occupied_lane_cap(), 4);
        let mut lane0 = Vec::new();
        let mut lane1 = Vec::new();
        for _ in 0..8 {
            let pos = task.next_pos(false).expect("occupied multi-lane fills window evenly");
            if lane_of(&task, pos) == 0 {
                lane0.push(pos);
            } else {
                lane1.push(pos);
            }
            task.in_flight.push(pos);
        }
        assert_eq!(lane0.len(), 4, "lane 0 pipelines up to its fair share");
        assert_eq!(lane1.len(), 4, "lane 1 pipelines up to its fair share");
        // Both lanes hit their per-lane cap (4): nothing issues and the walk is not finished.
        assert!(task.next_pos(false).is_none());
        assert!(!task.walk_done());
        // Completing one chunk in lane 0 frees a slot in lane 0 immediately.
        let done = lane0[0];
        task.in_flight.retain(|p| *p != done);
        let next = task.next_pos(false).expect("lane 0 issues again once below cap");
        assert_eq!(lane_of(&task, next), 0);
        assert!(!lane1.contains(&next));
    }

    #[test]
    fn fast_mode_exit_keeps_multi_lane_pipelined_after_draining_to_occupied_cap() {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 32, 1, 0, Duration::ZERO);
        task.expand_lanes(2);
        assert_eq!(task.occupied_lane_cap(), 16);
        let mut issued = 0;
        while let Some(pos) = task.next_pos(false) {
            task.in_flight.push(pos);
            issued += 1;
            if issued >= 32 {
                break;
            }
        }
        assert_eq!(issued, 32, "a fast-expanded 2-lane task must not stall at 2 chunks in occupied mode");
        assert_eq!(task.lane_in_flight(0), 16);
        assert_eq!(task.lane_in_flight(1), 16);
    }

    #[test]
    fn entering_fast_mode_splits_only_unissued_cells() {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 32, 1, 0, Duration::ZERO);
        let first = task.next_pos(false).unwrap();
        task.in_flight.push(first);
        task.expand_lanes(4);
        assert_eq!(task.lanes.len(), 4);
        assert_eq!(lane_of(&task, first), 0, "outstanding work keeps its original lane");
        assert_eq!(task.resume_point(), 0);
        let mut got = vec![first];
        while let Some(pos) = task.next_pos(true) {
            got.push(pos);
        }
        let mut want = order(Walk::new(sel));
        got.sort_by_key(|pos| (pos.x, pos.z));
        want.sort_by_key(|pos| (pos.x, pos.z));
        assert_eq!(got, want, "lane expansion neither revisits nor loses a chunk");
    }

    #[test]
    fn fast_frontiers_pipeline_and_exit_waits_for_lane_to_drain_below_occupied_cap() {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Square, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 128, 4, 0, Duration::ZERO);
        let mut issued = vec![Vec::new(); 4];
        let per_lane = FAST_IN_FLIGHT / 4;
        for _ in 0..FAST_IN_FLIGHT {
            let pos = task.next_pos(true).expect("fast lane can issue despite unfinished work");
            issued[lane_of(&task, pos)].push(pos);
            task.in_flight.push(pos);
        }
        assert!(issued.iter().all(|lane| lane.len() == per_lane), "the full window spans all workers");
        assert!(task.next_pos(false).is_none(), "occupied mode waits while every lane exceeds its occupied cap");
        let lane = &issued[0];
        let cap = task.occupied_lane_cap();
        // Draining just one chunk still leaves `per_lane - 1 >= cap` in flight.
        task.in_flight.retain(|pos| *pos != *lane.last().unwrap());
        assert!(task.next_pos(false).is_none(), "lane still above occupied cap ({cap})");
        // Draining the lane completely resumes tick-safe operation on lane 0.
        task.in_flight.retain(|pos| !lane.contains(pos));
        let next = task.next_pos(false).expect("the drained lane resumes tick-safe operation");
        assert_eq!(lane_of(&task, next), 0);
        task.in_flight.push(next);
        assert_eq!(task.resume_point(), per_lane as u64, "resume skips only the finished chunks of the first lane");
    }

    #[test]
    fn fast_walk_finishes_each_chunk_once_in_lane_order() {
        let sel = Selection { level: LevelId::OVERWORLD, shape: Shape::Circle, center_x: 0.0, center_z: 0.0, radius: 300 };
        let mut task = Task::new(sel, String::new(), 128, 4, 0, Duration::ZERO);
        let mut got = Vec::new();
        let mut last_slot = [None; 4];
        while let Some(pos) = task.next_pos(true) {
            let lane = lane_of(&task, pos);
            let slot = task.walk.slot_of(pos);
            assert!(last_slot[lane].is_none_or(|previous| slot > previous));
            last_slot[lane] = Some(slot);
            got.push(pos);
        }
        assert!(task.walk_done());
        let mut want = order(Walk::new(sel));
        got.sort_by_key(|pos| (pos.x, pos.z));
        want.sort_by_key(|pos| (pos.x, pos.z));
        assert_eq!(got, want);
    }
    #[test]
    fn saved_task_keeps_the_start_owner() {
        // `owner` is the `/pregen start` player (Chunky `GenerationTask.owner`);
        // a file without the key is a console-started task.
        for owner in [Some("Steve".to_string()), None] {
            let saved = SavedTask {
                world: "minecraft:overworld".to_string(),
                cancelled: false,
                center_x: 0.0,
                center_z: 0.0,
                radius: 48,
                shape: Shape::Square,
                chunks: 7,
                lanes: None,
                time_ms: 42,
                owner: owner.clone(),
            };
            let decoded = SavedTask::decode(&saved.encode()).expect("encode is decodable");
            assert_eq!(decoded.owner, owner, "the owner key round-trips");
        }
    }

    /// The same write a live save makes (`fswriter::write_atomic` of `SavedTask::encode`), then the read a boot
    /// makes (`drain`, then `decode` on the file's bytes): the saved task comes back identical, so a task saved
    /// through the off-thread writer still resumes after a restart.
    #[test]
    fn saved_task_written_by_the_fswriter_reads_back_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("beichen-pregen-saved-{}", std::process::id()));
        let path = dir.join("tasks").join("overworld.properties");
        let saved = SavedTask {
            world: "minecraft:overworld".to_string(),
            cancelled: false,
            center_x: 1234.5,
            center_z: -987.25,
            radius: 2048,
            shape: Shape::Circle,
            chunks: 123_456,
            lanes: None,
            time_ms: 987_654,
            owner: Some("Steve".to_string()),
        };
        beichen_world::fswriter::write_atomic(path.clone(), saved.encode().into_bytes(), "pregen task");
        // The next boot's `load_saved` drains the writer first; after it the file must be complete.
        assert!(beichen_world::fswriter::drain(), "the fs-writer is alive");
        let text = fs::read_to_string(&path).expect("the saved task file exists after the write landed");
        assert_eq!(SavedTask::decode(&text), Ok(saved), "the task file round-trips through the disk");
        assert!(!path.with_extension("properties.tmp").exists(), "no temp file is left behind");
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn multi_lane_save_and_resume_preserves_progress_without_halving() {
        let sel = Selection {
            level: LevelId::OVERWORLD,
            shape: Shape::Square,
            center_x: 0.0,
            center_z: 0.0,
            radius: 160,
        };
        let mut task = Task::new(sel, "minecraft:overworld".into(), 16, 4, 0, Duration::from_secs(30));
        let total = task.total;
        assert!(total > 200, "need a multi-lane walk, got {total}");

        // Simulate 4 lanes advancing in parallel to ~60% complete, plus 4 still in flight.
        let target_done = (total * 60) / 100;
        let mut completed = std::collections::HashSet::new();
        while (completed.len() as u64) < target_done {
            let pos = task.next_pos(true).expect("chunk available");
            assert!(completed.insert(pos), "duplicate chunk issued before pause");
            task.processed += 1;
        }
        // Leave 4 chunks in flight (one per lane).
        for _ in 0..4 {
            if let Some(pos) = task.next_pos(true) {
                task.in_flight.push(pos);
            }
        }
        let pre_save_processed = task.processed;

        let saved = SavedTask {
            world: task.world_name.clone(),
            cancelled: false,
            center_x: sel.center_x,
            center_z: sel.center_z,
            radius: sel.radius,
            shape: sel.shape,
            chunks: task.resume_point(),
            lanes: Some(task.saved_lanes()),
            time_ms: task.active.as_millis() as u64,
            owner: None,
        };
        // Old single-cursor resume_point would have rolled back to ~1/4 of pre_save_processed!
        assert!(
            saved.chunks < pre_save_processed / 2,
            "sanity: resume_point ({}) should lag far behind multi-lane processed ({pre_save_processed})",
            saved.chunks
        );

        let decoded = SavedTask::decode(&saved.encode()).expect("decode saved multi-lane task");
        assert_eq!(decoded, saved);

        let mut resumed = Task::from_saved_lanes(
            sel,
            decoded.world,
            16,
            4,
            decoded.lanes.as_deref().expect("saved lanes present"),
            Duration::from_millis(decoded.time_ms),
        )
        .expect("resumed task");

        // Resumed progress must match pre-save progress exactly (zero halving!).
        assert_eq!(
            resumed.processed, pre_save_processed,
            "resumed processed {} must equal pre-save {} (not {})",
            resumed.processed, pre_save_processed, saved.chunks
        );

        // Drain the rest of the resumed walk and verify EVERY chunk of the selection is covered
        // exactly once across pre-pause + post-resume (zero skips, zero duplicates!).
        while let Some(pos) = resumed.next_pos(true) {
            assert!(
                completed.insert(pos),
                "resumed walk re-issued already-completed chunk {pos:?}"
            );
            resumed.processed += 1;
        }
        assert_eq!(resumed.processed, total);
        assert_eq!(completed.len() as u64, total);
    }
}
