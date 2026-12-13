//! `/anticheat` admin command: inspect status/logs/player VLs and live-switch
//! mode (`off` | `shadow` | `alert` | `mitigate`) with zero restart.

use beichen_anticheat::{CheckKind, PlayerId};

use crate::{ArgumentKind, Dispatcher, NodeKind};

const OP: u8 = 2;

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("anticheat");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        ctx.output.push(ctx.server.anticheat_format_status());
        Ok(())
    });

    let status = d.child(root, NodeKind::Literal("status".into()), OP);
    d.on(status, OP, |ctx| {
        ctx.output.push(ctx.server.anticheat_format_status());
        Ok(())
    });

    let log = d.child(root, NodeKind::Literal("log".into()), OP);
    d.on(log, OP, |ctx| {
        if ctx.server.services().anticheat.recent_alerts.is_empty() {
            ctx.output.push("Anticheat log is empty.".into());
        } else {
            for line in ctx.server.services_mut().anticheat.recent_alerts.iter().rev().take(15) {
                ctx.output.push(line.clone());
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
        ctx.output.push(format!("Anticheat mode set to {}.", ac.mode_name()));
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
        let name = ctx.parsed.args.first().map(String::as_str).unwrap_or("");
        let eid = ctx
            .server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.name.eq_ignore_ascii_case(name))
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
            ctx.output
                .push(format!("Anticheat VLs for {name}: clean (0.0)."));
        } else {
            ctx.output
                .push(format!("Anticheat VLs for {name}: {}", active.join(", ")));
        }
        if let Some(player) = ctx.server.services().anticheat.engine.player(pid) {
            let history = player.movement_history();
            // Show the lead-in to the latest burst, not just its final symptom.
            let end = history.iter().rposition(|s| s.finding.is_some()).map_or(history.len(), |i| {
                let first = history.range(..i).rposition(|s| s.finding.is_none()).map_or(0, |j| j + 1);
                (first + 4).min(history.len())
            });
            if end != 0 {
                let profile = player.version_profile;
                ctx.output.push(format!(
                    "Movement {:?}/{}: server/client tick, ms, keys, ground (prior/claimed/support), collisions (H/V), velocity, predicted, actual",
                    profile.tier, profile.protocol_version,
                ));
                for sample in history.range(end.saturating_sub(8)..end) {
                    ctx.output.push(format_sample(sample));
                }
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
        ctx.output.push(format!("Anticheat Anti-ESP set to {on}."));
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
        ctx.output.push(format!("Anticheat Anti-Xray set to {on}."));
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
