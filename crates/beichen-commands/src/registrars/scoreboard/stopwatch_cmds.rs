//! `/stopwatch` — `StopwatchCommand` over
//! the `Stopwatches` saved data (`Stopwatches`).
//!
//! `Stopwatches` is a `SavedData` whose codec is
//! `Codec.unboundedMap(Identifier.CODEC, Codec.LONG).fieldOf("stopwatches")`
//! (`Stopwatches`): every id maps to its accumulated elapsed
//! milliseconds, and unloading rebases each stopwatch on the load time
//! (`unpack`). The saved-data type id is
//! `minecraft:stopwatches`, which `SavedDataStorage` resolves to
//! `<world>/data/minecraft/stopwatches.dat` (`LevelDatToSavedDataFileFix`).
//!
//! `Util.getMillis()` (`Stopwatches`) is the wall clock; this port
//! reads it straight from `SystemTime`, so a stopwatch measures real time
//! between commands, not ticks.

use std::path::Path;

use mc_protocol::text::Text;
use mc_protocol::Identifier;

pub use beichen_state::stopwatches::{Stopwatch, Stopwatches, current_time};

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS`.
const GAMEMASTERS: u8 = 2;

/// `RangeArgument.floatRange` (`MinMaxBounds.Doubles.fromReader`): `N`, `N..`, `..N`, `N..M`. An exact number is both
/// bounds, an empty side is open, and both sides empty or a minimum above the maximum are refused
/// (`argument.range.empty`, `argument.range.swapped`). Returned as `(min, max)`.
pub(crate) fn parse_float_range(raw: &str) -> Result<(Option<f64>, Option<f64>), String> {
    let number = |s: &str| -> Result<Option<f64>, String> {
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<f64>().map(Some).map_err(|_| lang_msg("parsing.float.invalid", &[s]))
    };
    let (min, max) = match raw.split_once("..") {
        Some((lo, hi)) => (number(lo)?, number(hi)?),
        None => {
            let value = number(raw)?;
            (value, value)
        }
    };
    if min.is_none() && max.is_none() {
        return Err(lang_msg("argument.range.empty", &[]));
    }
    if let (Some(a), Some(b)) = (min, max) {
        if a > b {
            return Err(lang_msg("argument.range.swapped", &[]));
        }
    }
    Ok((min, max))
}

/// `/stopwatch` (`StopwatchCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("stopwatch");
    d.require(root, GAMEMASTERS);
    let create = d.child(root, NodeKind::Literal("create".into()), GAMEMASTERS);
    let create_id = d.child(
        create,
        NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
        GAMEMASTERS,
    );
    d.on(create_id, GAMEMASTERS, create_stopwatch);
    let query = d.child(root, NodeKind::Literal("query".into()), GAMEMASTERS);
    let query_id = d.child(
        query,
        NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
        GAMEMASTERS,
    );
    d.ask_server(query_id);
    d.on(query_id, GAMEMASTERS, |ctx| query_stopwatch(ctx, 1.0));
    let scale = d.child(
        query_id,
        NodeKind::Argument { name: "scale".into(), arg: ArgumentKind::Double },
        GAMEMASTERS,
    );
    d.on(scale, GAMEMASTERS, |ctx| {
        let scale: f64 = ctx.parsed.args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1.0);
        query_stopwatch(ctx, scale)
    });
    let restart = d.child(root, NodeKind::Literal("restart".into()), GAMEMASTERS);
    let restart_id = d.child(
        restart,
        NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
        GAMEMASTERS,
    );
    d.ask_server(restart_id);
    d.on(restart_id, GAMEMASTERS, restart_stopwatch);
    let remove = d.child(root, NodeKind::Literal("remove".into()), GAMEMASTERS);
    let remove_id = d.child(
        remove,
        NodeKind::Argument { name: "id".into(), arg: ArgumentKind::ResourceLocation },
        GAMEMASTERS,
    );
    d.ask_server(remove_id);
    d.on(remove_id, GAMEMASTERS, remove_stopwatch);
}

/// `StopwatchCommand.createStopwatch` (`StopwatchCommand`): `Stopwatches.add` (`putIfAbsent`) of a stopwatch
/// created now, then the success line.
fn create_stopwatch(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_at(ctx, 0)?;
    let now = current_time();
    if !ctx.server.core_mut().stopwatches.add(id.clone(), Stopwatch::new(now)) {
        return Err(lang_msg("commands.stopwatch.already_exists", &[&id.to_string()]));
    }
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.stopwatch.create.success", &[&id.to_string()])),
    );
    ctx.result = Some((true, 1));
    Ok(())
}

/// `StopwatchCommand.restartStopwatch` (`StopwatchCommand`): `Stopwatches.update` to a stopwatch created
/// now, so the elapsed time restarts from zero.
fn restart_stopwatch(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_at(ctx, 0)?;
    let now = current_time();
    if !ctx.server.core_mut().stopwatches.update(&id, |_| Stopwatch::new(now)) {
        return Err(lang_msg("commands.stopwatch.does_not_exist", &[&id.to_string()]));
    }
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.stopwatch.restart.success", &[&id.to_string()])),
    );
    ctx.result = Some((true, 1));
    Ok(())
}

/// `StopwatchCommand.removeStopwatch` (`StopwatchCommand`): `Stopwatches.remove`, then the success line.
fn remove_stopwatch(ctx: &mut CommandCtx) -> Result<(), String> {
    let id = id_at(ctx, 0)?;
    if !ctx.server.core_mut().stopwatches.remove(&id) {
        return Err(lang_msg("commands.stopwatch.does_not_exist", &[&id.to_string()]));
    }
    player_cmds::send_success(
        ctx,
        Text::literal(lang_msg("commands.stopwatch.remove.success", &[&id.to_string()])),
    );
    ctx.result = Some((true, 1));
    Ok(())
}

/// `IdentifierArgument.getId` (`StopwatchCommand`).
fn id_at(ctx: &CommandCtx, at: usize) -> Result<Identifier, String> {
    let raw = ctx.parsed.args.get(at).cloned().unwrap_or_default();
    raw.parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))
}

/// `StopwatchCommand.queryStopwatch` (`StopwatchCommand`): report the elapsed seconds
/// and return `(int)(elapsedSeconds * scale)`.
fn query_stopwatch(ctx: &mut CommandCtx, scale: f64) -> Result<(), String> {
    let id = id_at(ctx, 0)?;
    let Some(stopwatch) = ctx.server.core().stopwatches.get(&id).copied() else {
        return Err(lang_msg("commands.stopwatch.does_not_exist", &[&id.to_string()]));
    };
    let elapsed_seconds = stopwatch.elapsed_seconds(current_time());
    let line = lang_msg(
        "commands.stopwatch.query",
        &[&id.to_string(), &format_elapsed_seconds(elapsed_seconds)],
    );
    player_cmds::send_success(ctx, Text::literal(line));
    // `(int)(double)` truncates toward zero, like the Java cast.
    ctx.result = Some((true, (elapsed_seconds * scale) as i32));
    Ok(())
}

/// `Component.translationArg(double)` renders through `Double.toString`.
fn format_elapsed_seconds(seconds: f64) -> String {
    if !seconds.is_finite() {
        return format!("{seconds}");
    }
    let mut s = format!("{seconds}");
    if !s.contains('.') && !s.contains('e') {
        s.push_str(".0");
    }
    s
}

/// The world directory the store binds to (`Server::config.world_dir`).
pub fn store_for(dir: &Path) -> Stopwatches {
    let mut store = Stopwatches::new(dir);
    store.load();
    store
}
