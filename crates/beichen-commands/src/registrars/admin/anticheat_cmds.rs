//! `/anticheat` admin command: inspect status/logs/player VLs and live-switch
//! mode (`off` | `shadow` | `alert` | `mitigate`) with zero restart.

use beichen_anticheat::{CheckKind, PlayerId};
use mc_protocol::text::Text;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

const OP: u8 = 2;

fn ac_prefix() -> Text {
    Text::literal("[Anticheat] ").named("gold")
}

fn mode_color(mode: &str) -> &'static str {
    match mode {
        "off" => "gray",
        "shadow" => "yellow",
        "alert" => "gold",
        "mitigate" => "green",
        _ => "aqua",
    }
}

fn bool_badge(on: bool) -> Text {
    Text::literal(if on { "true" } else { "false" }).named(if on { "green" } else { "red" })
}

fn emit_status(ctx: &mut CommandCtx) {
    let raw = ctx.server.anticheat_format_status();
    let body = raw.strip_prefix("Anticheat: ").unwrap_or(&raw);
    let mut msg = ac_prefix();
    for (idx, part) in body.split(" | ").enumerate() {
        if idx > 0 {
            msg = msg.then(Text::literal(" | ").named("dark_gray"));
        }
        if let Some((k, v)) = part.split_once('=') {
            let val_text = match (k, v) {
                ("mode", m) => Text::literal(m).named(mode_color(m)),
                ("antiesp" | "xray" | "guest", "true") => Text::literal("true").named("green"),
                ("antiesp" | "xray" | "guest", "false") => Text::literal("false").named("red"),
                _ => Text::literal(v).named("aqua"),
            };
            msg = msg
                .then(Text::literal(format!("{k}=")).named("gray"))
                .then(val_text);
        } else {
            msg = msg.then(Text::literal(part).named("gray"));
        }
    }
    crate::player_cmds::send_feedback(ctx, msg);
}

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("anticheat");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        emit_status(ctx);
        Ok(())
    });

    let status = d.child(root, NodeKind::Literal("status".into()), OP);
    d.on(status, OP, |ctx| {
        emit_status(ctx);
        Ok(())
    });

    let log = d.child(root, NodeKind::Literal("log".into()), OP);
    d.on(log, OP, |ctx| {
        let lines: Vec<String> = ctx
            .server
            .services()
            .anticheat
            .recent_alerts
            .iter()
            .rev()
            .take(15)
            .cloned()
            .collect();
        if lines.is_empty() {
            crate::player_cmds::send_feedback(
                ctx,
                ac_prefix().then(Text::literal("Anticheat log is empty.").named("gray")),
            );
        } else {
            for line in lines {
                crate::player_cmds::send_feedback(ctx, Text::literal(line).named("yellow"));
            }
        }
        Ok(())
    });

    let mode = d.child(root, NodeKind::Literal("mode".into()), OP);
    let mode_arg = d.child(
        mode,
        NodeKind::Argument {
            name: "mode".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(mode_arg);
    d.suggests(mode_arg, crate::suggest::Values::Fixed(&["off", "shadow", "alert", "mitigate"]));
    d.on(mode_arg, OP, |ctx| {
        let raw = ctx.parsed.args.first().map(String::as_str).unwrap_or("");
        let Some(parsed) = beichen_state::anticheat::parse_mode(raw) else {
            return Err(format!(
                "Unknown anticheat mode '{raw}'. Expected: off | shadow | alert | mitigate"
            ));
        };
        let (_, _, players, _, services) = ctx.server.split_all_mut();
        let ac = &mut services.anticheat;
        let was_enabled = ac.engine.config.enabled;
        ac.set_mode(parsed);
        if ac.engine.config.enabled != was_enabled {
            // Off intervals contain no observations: never score their displacement.
            for (&eid, player) in &mut players.players {
                player.ac_pending_move = None;
                ac.engine.reset_player(PlayerId(eid as u64), player.pos, player.on_ground);
            }
        }
        let mode_name = ac.mode_name();
        crate::player_cmds::send_feedback(
            ctx,
            ac_prefix()
                .then(Text::literal("mode set to ").named("gray"))
                .then(Text::literal(mode_name).named(mode_color(mode_name)))
                .then(Text::literal(".").named("gray")),
        );
        Ok(())
    });

    let player = d.child(root, NodeKind::Literal("player".into()), OP);
    let player_arg = d.child(
        player,
        NodeKind::Argument {
            name: "target".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(player_arg);
    d.suggests(player_arg, crate::suggest::Values::Players);
    d.on(player_arg, OP, |ctx| {
        let name = ctx.parsed.args.first().map(String::as_str).unwrap_or("").to_string();
        let eid = ctx
            .server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.name.eq_ignore_ascii_case(&name))
            .map(|(&eid, _)| eid);
        let Some(eid) = eid else {
            return Err(format!("Player '{name}' is not online."));
        };
        let now_us = ctx.server.services().anticheat.now_us();
        let pid = PlayerId(eid as u64);
        let mut active = Vec::new();
        for &c in CheckKind::ALL {
            let vl = ctx.server.services_mut().anticheat.engine.vl_of(pid, c, now_us);
            if vl > 0.05 {
                active.push(format!("{}={:.2}", c.name(), vl));
            }
        }
        if active.is_empty() {
            crate::player_cmds::send_feedback(
                ctx,
                ac_prefix()
                    .then(Text::literal("VLs for ").named("gray"))
                    .then(Text::literal(&name).named("aqua"))
                    .then(Text::literal(": ").named("gray"))
                    .then(Text::literal("clean (0.0)").named("green"))
                    .then(Text::literal(".").named("gray")),
            );
        } else {
            crate::player_cmds::send_feedback(
                ctx,
                ac_prefix()
                    .then(Text::literal("VLs for ").named("gray"))
                    .then(Text::literal(&name).named("aqua"))
                    .then(Text::literal(": ").named("gray"))
                    .then(Text::literal(active.join(", ")).named("yellow")),
            );
        }
        let history_lines: Option<(String, Vec<String>)> = ctx
            .server
            .services()
            .anticheat
            .engine
            .player(pid)
            .and_then(|player| {
                let history = player.movement_history();
                // Show the lead-in to the latest burst, not just its final symptom.
                let end = history.iter().rposition(|s| s.finding.is_some()).map_or(history.len(), |i| {
                    let first = history.range(..i).rposition(|s| s.finding.is_none()).map_or(0, |j| j + 1);
                    (first + 4).min(history.len())
                });
                if end == 0 {
                    return None;
                }
                let profile = player.version_profile;
                let header = format!(
                    "Movement {:?}/{}: server/client tick, ms, keys, ground (prior/claimed/support), collisions (H/V), velocity, predicted, actual",
                    profile.tier, profile.protocol_version,
                );
                let samples = history
                    .range(end.saturating_sub(8)..end)
                    .map(format_sample)
                    .collect();
                Some((header, samples))
            });
        if let Some((header, samples)) = history_lines {
            crate::player_cmds::send_feedback(ctx, Text::literal(header).named("aqua"));
            for line in samples {
                let color = if line.contains('[') { "red" } else { "gray" };
                crate::player_cmds::send_feedback(ctx, Text::literal(line).named(color));
            }
        }
        Ok(())
    });

    let antiesp = d.child(root, NodeKind::Literal("antiesp".into()), OP);
    let antiesp_arg = d.child(
        antiesp,
        NodeKind::Argument {
            name: "state".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(antiesp_arg);
    d.suggests(antiesp_arg, crate::suggest::Values::Fixed(&["on", "off"]));
    d.on(antiesp_arg, OP, |ctx| {
        let on = parse_toggle(ctx.parsed.args.first().map(String::as_str).unwrap_or(""))?;
        ctx.server.services_mut().anticheat.engine.config.antiesp.enabled = on;
        crate::player_cmds::send_feedback(
            ctx,
            ac_prefix()
                .then(Text::literal("Anti-ESP set to ").named("gray"))
                .then(bool_badge(on))
                .then(Text::literal(".").named("gray")),
        );
        Ok(())
    });

    let xray = d.child(root, NodeKind::Literal("xray".into()), OP);
    let xray_arg = d.child(
        xray,
        NodeKind::Argument {
            name: "state".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(xray_arg);
    d.suggests(xray_arg, crate::suggest::Values::Fixed(&["on", "off"]));
    d.on(xray_arg, OP, |ctx| {
        let on = parse_toggle(ctx.parsed.args.first().map(String::as_str).unwrap_or(""))?;
        ctx.server.services_mut().anticheat.engine.config.xray.obfuscate = on;
        ctx.server.anticheat_sync_world_xray_encoders();
        crate::player_cmds::send_feedback(
            ctx,
            ac_prefix()
                .then(Text::literal("Anti-Xray set to ").named("gray"))
                .then(bool_badge(on))
                .then(Text::literal(".").named("gray")),
        );
        Ok(())
    });
}

fn format_sample(s: &beichen_anticheat::engine::MovementSample) -> String {
    use std::fmt::Write;
    let mut line = format!("{}/{} {}ms ", s.tick, s.client_tick, s.timestamp_us / 1000);
    match s.keys {
        Some(keys) => write!(line, "keys={keys:02x}"),
        None => write!(line, "keys=?"),
    }.unwrap();
    write!(
        line,
        " g={}{}{} hit={}{} yaw={:.1} sprint={} sneak={} use={} speed={} slow={} jump={} rtt={}t",
        s.was_grounded as u8, s.claimed_ground as u8, s.supported as u8,
        s.collision.0 as u8, s.collision.1 as u8, s.yaw, s.sprinting as u8, s.sneaking as u8,
        s.using_item as u8, s.speed_level, s.slowness_level, s.jump_boost_level, s.rtt_ticks,
    ).unwrap();
    for (label, value) in [
        ("v", Some(s.velocity)), ("pred", s.predicted), ("act", Some(s.actual)), ("impulse", s.impulse),
    ] {
        if let Some(v) = value {
            write!(line, " {label}=({:.4},{:.4},{:.4})", v.x, v.y, v.z).unwrap();
        }
    }
    if let Some(check) = s.finding {
        write!(line, " [{}]", check.name()).unwrap();
    }
    line
}

fn parse_toggle(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => Ok(true),
        "off" | "false" | "0" | "disable" | "disabled" => Ok(false),
        _ => Err(format!("Unknown toggle '{raw}'. Expected: on | off")),
    }
}
