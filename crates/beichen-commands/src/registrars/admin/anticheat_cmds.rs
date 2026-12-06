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
        ctx.server.services_mut().anticheat.set_mode(parsed);
        ctx.output.push(format!(
            "Anticheat mode set to {}.",
            ctx.server.services().anticheat.mode_name()
        ));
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
        let lower = name.to_ascii_lowercase();
        let eid = ctx
            .server
            .players().players
            .iter()
            .find(|(_, p)| p.identity.name.to_ascii_lowercase() == lower)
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

fn parse_toggle(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" => Ok(true),
        "off" | "false" | "0" | "disable" | "disabled" => Ok(false),
        _ => Err(format!("Unknown toggle '{raw}'. Expected: on | off")),
    }
}
