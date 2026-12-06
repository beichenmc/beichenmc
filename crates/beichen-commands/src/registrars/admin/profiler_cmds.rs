//! `/profiler` — the built-in sampling profiler (`crate::profiler`), a
//! spark-style surface: `start` samples until `stop`/`report`/`open` writes
//! `<server_root>/profiler/<id>/{profile.html,profile.json,report.md}` and
//! refreshes `profiler/latest.*`. Op level 4 (the command writes files and
//! can sample every registered thread); console and RCON run it like any
//! other op command.
//!
//! `start`'s options ride one greedy `flags` argument (spark's `--name
//! value` convention) instead of a deep literal tree: `--timeout <s>`,
//! `--interval <ms>`, `--thread tick|all`, `--only-ticks-over <ms>` and
//! `--comment <text>`.

use beichen_profiler::ThreadFilter;

use beichen_state::profiler;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// Op level 4 — same gate as `/stop` and the other destructive/admin roots.
const OP: u8 = 4;

/// `/profiler` (`profiler start|stop|open|cancel|info|spikes|report`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("profiler");
    d.require(root, OP);

    let start = d.child(root, NodeKind::Literal("start".into()), OP);
    d.on(start, OP, |ctx| start_session(ctx, ""));
    let start_flags = d.child(
        start,
        NodeKind::Argument {
            name: "flags".into(),
            arg: ArgumentKind::Greedy,
        },
        OP,
    );
    d.on(start_flags, OP, |ctx| {
        let flags = ctx.parsed.args.first().cloned().unwrap_or_default();
        start_session(ctx, &flags)
    });

    let stop = d.child(root, NodeKind::Literal("stop".into()), OP);
    d.on(stop, OP, |ctx| {
        let (core, worlds, players, _, services) = ctx.server.split_all_mut();
        let r = profiler::stop_on(core, worlds, players, services);
        out(ctx, r)
    });

    let open = d.child(root, NodeKind::Literal("open".into()), OP);
    d.on(open, OP, |ctx| {
        let (core, worlds, players, _, services) = ctx.server.split_all_mut();
        let r = profiler::open_on(core, worlds, players, services);
        out(ctx, r)
    });

    let cancel = d.child(root, NodeKind::Literal("cancel".into()), OP);
    d.on(cancel, OP, |ctx| {
        let r = profiler::cancel_on(ctx.server.services_mut());
        out(ctx, r)
    });

    let info = d.child(root, NodeKind::Literal("info".into()), OP);
    d.on(info, OP, |ctx| {
        ctx.output.push(profiler::info_on(ctx.server.services()));
        Ok(())
    });

    let spikes = d.child(root, NodeKind::Literal("spikes".into()), OP);
    d.on(spikes, OP, |ctx| {
        ctx.output.push(profiler::spikes_on(ctx.server.services()));
        Ok(())
    });

    let report = d.child(root, NodeKind::Literal("report".into()), OP);
    d.on(report, OP, |ctx| {
        let (core, worlds, players, _, services) = ctx.server.split_all_mut();
        let r = profiler::report_on(core, worlds, players, services);
        out(ctx, r)
    });
}

/// Push a handler's reply string (multi-line summaries stay one reply
/// block — console/RCON print each line).
fn out(ctx: &mut CommandCtx, r: Result<String, String>) -> Result<(), String> {
    ctx.output.push(r?);
    Ok(())
}

/// `profiler start [flags…]`: parse the greedy tail and start the session.
fn start_session(ctx: &mut CommandCtx, flags: &str) -> Result<(), String> {
    let mut timeout: Option<u64> = None;
    let mut interval: Option<u32> = None;
    let mut threads = ThreadFilter::Tick;
    let mut only_over: Option<u32> = None;
    let mut comment = String::new();

    // `--comment` consumes every following word (spaces included), so it is
    // parsed as a trailing string and the value-flags are read off the
    // words before it.
    let mut words: Vec<&str> = flags.split_whitespace().collect();
    if let Some(i) = words.iter().position(|w| *w == "--comment") {
        let rest = words.split_off(i);
        if rest.len() < 2 {
            return Err("--comment needs a text".into());
        }
        comment = rest[1..].join(" ");
    }
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let value = |i: usize, flag: &str| -> Result<&str, String> {
            words
                .get(i + 1)
                .copied()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match w {
            "--timeout" => {
                timeout = Some(
                    value(i, "--timeout")?
                        .parse()
                        .map_err(|_| "--timeout needs seconds (integer)".to_string())?,
                );
                i += 1;
            }
            "--interval" => {
                let v: u32 = value(i, "--interval")?
                    .parse()
                    .map_err(|_| "--interval needs milliseconds (integer)".to_string())?;
                if v == 0 {
                    return Err("--interval must be at least 1 ms".into());
                }
                interval = Some(v);
                i += 1;
            }
            "--thread" => {
                threads = match value(i, "--thread")? {
                    "tick" => ThreadFilter::Tick,
                    "all" => ThreadFilter::All,
                    other => return Err(format!("--thread must be tick or all (got {other:?})")),
                };
                i += 1;
            }
            "--only-ticks-over" => {
                only_over = Some(
                    value(i, "--only-ticks-over")?
                        .parse()
                        .map_err(|_| "--only-ticks-over needs milliseconds (integer)".to_string())?,
                );
                i += 1;
            }
            other => return Err(format!("unknown profiler flag {other:?}")),
        }
        i += 1;
    }

    let interval_ms = interval.unwrap_or(ctx.server.core().knobs.beichen.profiler.default_interval_ms);
    let (core, _, _, _, services) = ctx.server.split_all_mut();
    let id = profiler::start_on(
        core,
        services,
        interval_ms,
        threads,
        only_over,
        timeout.map(std::time::Duration::from_secs),
        comment,
    )?;
    ctx.output.push(format!(
        "profiling session {id} started (interval {interval_ms} ms, threads {})",
        if threads == ThreadFilter::All { "all" } else { "tick" }
    ));
    Ok(())
}
