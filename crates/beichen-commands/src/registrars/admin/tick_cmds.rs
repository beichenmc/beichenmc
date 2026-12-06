//! `/tick` — vanilla `TickCommand`.
//!
//! `query`, `rate <rate>`, `freeze`/`unfreeze`, `step [<time>|stop]` and
//! `sprint [<time>|stop]`, all `LEVEL_ADMINS` (`TickCommand`). The
//! state lives on `Server.tickrate` ([`crate::tickrate::TickRateManager`]);
//! the pace loop reads it, so the default state is the loop's historical
//! 50 ms and the freeze/step/sprint branches only fire when a command asked
//! for them.

use mc_protocol::text::Text;

use crate::{float_in, lang_msg, time_at_min, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_state::tickrate::{self, NANOS_PER_MILLI};

/// `Commands.LEVEL_ADMINS` (`TickCommand`).
const OP: u8 = 3;

/// `TickCommand.MAX_TICKRATE` (`TickCommand`).
const MAX_TICKRATE: f32 = 10000.0;
/// `TickCommand.MIN_TICKRATE` = `TickRateManager.MIN_TICKRATE` (`FloatArgumentType.floatArg(1.0F, …)`).
const MIN_TICKRATE: f32 = 1.0;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// `TickCommand.register` (`TickCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("tick");
    d.require(root, OP);

    let query = d.child(root, literal("query"), OP);
    d.on(query, OP, |ctx| {
        let rate = tick_query(ctx);
        // `return (int)tickRate` (`TickCommand`).
        ctx.result = Some((true, rate));
        Ok(())
    });

    let rate = d.child(root, literal("rate"), OP);
    let rate_arg = d.child(rate, arg("rate", ArgumentKind::FloatBounded { min: MIN_TICKRATE, max: MAX_TICKRATE }), OP);
    // `TickCommand`: the provider suggests `DEFAULT_TICKRATE`.
    d.ask_server(rate_arg);
    d.suggests(rate_arg, crate::suggest::Values::TickRate);
    d.on(rate_arg, OP, set_ticking_rate);

    // `step` (one tick) / `step stop` / `step <time>`.
    let step = d.child(root, literal("step"), OP);
    d.on(step, OP, |ctx| step_game(ctx, 1));
    let step_stop = d.child(step, literal("stop"), OP);
    d.on(step_stop, OP, |ctx| stop_stepping(ctx));
    let step_time = d.child(step, arg("time", ArgumentKind::Time { min: 1 }), OP);
    // `TickCommand`: `"1t"`, `"1s"`.
    d.ask_server(step_time);
    d.suggests(step_time, crate::suggest::Values::TickStep);
    d.on(step_time, OP, |ctx| {
        // `TimeArgument.time(1)` (`TickCommand`): the argument's own
        // minimum check runs at parse time, so a round-down to 0 is an error.
        let ticks = time_at_min(ctx, 0, 1)?;
        step_game(ctx, ticks)
    });

    // `sprint` (suggestion default 60s) / `sprint stop` / `sprint <time>`.
    let sprint_node = d.child(root, literal("sprint"), OP);
    let sprint_stop = d.child(sprint_node, literal("stop"), OP);
    d.on(sprint_stop, OP, |ctx| stop_sprinting(ctx));
    let sprint_time = d.child(sprint_node, arg("time", ArgumentKind::Time { min: 1 }), OP);
    // `TickCommand`: `"60s"`, `"1d"`, `"3d"`.
    d.ask_server(sprint_time);
    d.suggests(sprint_time, crate::suggest::Values::TickSprint);
    d.on(sprint_time, OP, |ctx| {
        let ticks = time_at_min(ctx, 0, 1)?;
        sprint(ctx, ticks)
    });

    let unfreeze = d.child(root, literal("unfreeze"), OP);
    d.on(unfreeze, OP, |ctx| set_freeze(ctx, false));
    let freeze = d.child(root, literal("freeze"), OP);
    d.on(freeze, OP, |ctx| set_freeze(ctx, true));
}

/// `TickCommand.nanosToMilisString` (`TickCommand`): `%.1f` of the nanoseconds as
/// milliseconds, computed in float like vanilla's `(float)nanos / (float)NANOSECONDS_PER_MILLISECOND`.
fn nanos_to_millis(nanos: i64) -> String {
    one_decimal(nanos as f32 / NANOS_PER_MILLI as f32)
}

/// `String.format(Locale.ROOT, "%.1f", value)` (`java.util.Formatter`) for a float. Java widens the float to a double and
/// rounds that double's shortest decimal form HALF_UP to one place, so `12.25` reads `12.3` where Rust's `{:.1}` (round
/// half to even on the binary value) reads `12.2`.
fn one_decimal(value: f32) -> String {
    let text = format!("{}", f64::from(value));
    let (sign, body) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.as_str()),
    };
    let (whole, frac) = body.split_once('.').unwrap_or((body, ""));
    let mut whole: u64 = whole.parse().unwrap_or(0);
    let mut tenth = frac.bytes().next().map_or(0, |b| u64::from(b - b'0'));
    if frac.as_bytes().get(1).is_some_and(|b| *b >= b'5') {
        tenth += 1;
        if tenth == 10 {
            tenth = 0;
            whole += 1;
        }
    }
    format!("{sign}{whole}.{tenth}")
}

/// `TickCommand.setTickingRate` (`TickCommand`): the reply is the rate with `%.1f`,
/// and the command returns `(int)rate`.
fn set_ticking_rate(ctx: &mut CommandCtx) -> Result<(), String> {
    // `FloatArgumentType.floatArg(1.0F, 10000.0F)` (`TickCommand`).
    let rate = float_in(ctx, 0, MIN_TICKRATE, MAX_TICKRATE)?;
    ctx.server.core_mut().tickrate.set_tick_rate(rate);
    {
        let (core, worlds, players, _) = ctx.server.state_split_mut();
        tickrate::on_tick_rate_changed(core, worlds);
        tickrate::broadcast_state(players, &core.tickrate);
    }
    crate::player_cmds::send_success(
        ctx,
        Text::translatable_with("commands.tick.rate.success", vec![Text::literal(one_decimal(rate))]),
    );
    ctx.result = Some((true, rate as i32));
    Ok(())
}

/// `TickCommand.tickQuery` (`TickCommand`). Returns `(int)tickRate`,
/// the command's result.
fn tick_query(ctx: &mut CommandCtx) -> i32 {
    use crate::player_cmds::send_feedback;
    let manager = ctx.server.core().tickrate;
    let busy_time = nanos_to_millis(ctx.server.core().stats.average_tick_nanos() as i64);
    let tick_rate = one_decimal(manager.tickrate);
    if manager.is_sprinting() {
        send_feedback(ctx, Text::translatable("commands.tick.status.sprinting"));
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.tick.query.rate.sprinting",
                vec![Text::literal(tick_rate), Text::literal(busy_time)],
            ),
        );
    } else {
        let status = if manager.is_frozen {
            "commands.tick.status.frozen"
        } else if manager.nanoseconds_per_tick < ctx.server.core().stats.average_tick_nanos() as i64 {
            "commands.tick.status.lagging"
        } else {
            "commands.tick.status.running"
        };
        send_feedback(ctx, Text::translatable(status));
        let target = nanos_to_millis(manager.nanoseconds_per_tick);
        send_feedback(
            ctx,
            Text::translatable_with(
                "commands.tick.query.rate.running",
                vec![Text::literal(tick_rate), Text::literal(busy_time), Text::literal(target)],
            ),
        );
    }
    // `Arrays.sort` then the `length / 2`, `* 0.95`, `* 0.99` indices (`TickCommand`);
    // `%s` prints the Integer as-is.
    let mut samples = ctx.server.core().stats.tick_samples();
    samples.sort_unstable();
    if samples.is_empty() {
        samples.push(0);
    }
    let n = samples.len();
    let p50 = nanos_to_millis(samples[n / 2] as i64);
    let p95 = nanos_to_millis(samples[(n as f64 * 0.95) as usize] as i64);
    let p99 = nanos_to_millis(samples[(n as f64 * 0.99) as usize] as i64);
    send_feedback(
        ctx,
        Text::translatable_with(
            "commands.tick.query.percentiles",
            vec![
                Text::literal(p50),
                Text::literal(p95),
                Text::literal(p99),
                Text::literal(n.to_string()),
            ],
        ),
    );
    // `return (int)tickRate` (`TickCommand`).
    manager.tickrate as i32
}

/// `TickCommand.sprint` (`TickCommand`).
fn sprint(ctx: &mut CommandCtx, ticks: i32) -> Result<(), String> {
    let interrupted = ctx.server.core_mut().tickrate.request_game_to_sprint(ticks);
    if interrupted {
        crate::player_cmds::send_success(ctx, Text::translatable("commands.tick.sprint.stop.success"));
    }
    crate::player_cmds::send_success(ctx, Text::translatable("commands.tick.status.sprinting"));
    // `return 1` (`TickCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

/// `TickCommand.setFreeze` (`TickCommand`).
fn set_freeze(ctx: &mut CommandCtx, freeze: bool) -> Result<(), String> {
    if freeze {
        // `stopSprinting` / `stopStepping` before the freeze;
        // each restores its packet as vanilla does.
        if ctx.server.core().tickrate.is_sprinting() {
            ctx.server.core_mut().tickrate.clear_sprint();
            let frozen = ctx.server.core().tickrate.previous_is_frozen;
            ctx.server.core_mut().tickrate.is_frozen = frozen;
        }
        if ctx.server.core_mut().tickrate.stop_stepping() {
            let (core, _, players, _) = ctx.server.state_split_mut();
            tickrate::broadcast_step(players, &core.tickrate);
        }
    }
    ctx.server.core_mut().tickrate.is_frozen = freeze;
    {
        let (core, _, players, _) = ctx.server.state_split_mut();
        tickrate::broadcast_state(players, &core.tickrate);
    }
    let key = if freeze { "commands.tick.status.frozen" } else { "commands.tick.status.running" };
    crate::player_cmds::send_success(ctx, Text::translatable(key));
    // `return freeze ? 1 : 0` (`TickCommand`).
    ctx.result = Some((true, i32::from(freeze)));
    Ok(())
}

/// `TickCommand.step` (`TickCommand`): the command returns 1 when it steps.
fn step_game(ctx: &mut CommandCtx, ticks: i32) -> Result<(), String> {
    if ctx.server.core_mut().tickrate.step_game_if_paused(ticks) {
        let (core, _, players, _) = ctx.server.state_split_mut();
        tickrate::broadcast_step(players, &core.tickrate);
        crate::player_cmds::send_success(
            ctx,
            Text::translatable_with("commands.tick.step.success", vec![Text::literal(ticks.to_string())]),
        );
    } else {
        return Err(lang_msg("commands.tick.step.fail", &[]));
    }
    ctx.result = Some((true, 1));
    Ok(())
}

/// `TickCommand.stopStepping` (`TickCommand`).
fn stop_stepping(ctx: &mut CommandCtx) -> Result<(), String> {
    if ctx.server.core_mut().tickrate.stop_stepping() {
        let (core, _, players, _) = ctx.server.state_split_mut();
        tickrate::broadcast_step(players, &core.tickrate);
        crate::player_cmds::send_success(ctx, Text::translatable("commands.tick.step.stop.success"));
    } else {
        return Err(lang_msg("commands.tick.step.stop.fail", &[]));
    }
    // `return 1` (`TickCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

/// `TickCommand.stopSprinting` (`TickCommand`).
fn stop_sprinting(ctx: &mut CommandCtx) -> Result<(), String> {
    if ctx.server.core().tickrate.is_sprinting() {
        // `ServerTickRateManager.stopSprinting` → `finishTickSprint`
        // (`ServerTickRateManager`): the report line is the same
        // one the loop prints when the schedule runs out.
        let (ticks_per_second, ms_per_tick) = ctx.server.core().tickrate.sprint_report();
        ctx.server.core_mut().tickrate.clear_sprint();
        let frozen = ctx.server.core().tickrate.previous_is_frozen;
        ctx.server.core_mut().tickrate.is_frozen = frozen;
        {
            let (core, worlds, players, _) = ctx.server.state_split_mut();
            tickrate::on_tick_rate_changed(core, worlds);
            tickrate::broadcast_state(players, &core.tickrate);
        }
        let report = Text::translatable_with(
            "commands.tick.sprint.report",
            vec![
                Text::literal(ticks_per_second.to_string()),
                Text::literal(format!("{ms_per_tick:.2}")),
            ],
        );
        ctx.server.broadcast_system_chat(report);
        crate::player_cmds::send_success(ctx, Text::translatable("commands.tick.sprint.stop.success"));
    } else {
        return Err(lang_msg("commands.tick.sprint.stop.fail", &[]));
    }
    // `return 1` (`TickCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}
