//! `/plugin` admin command: list, hot-load, hot-reload, and unload WASM plugins
//! at runtime without restarting the server (OP level 4 / console / RCON).

use beichen_state::hooks::PluginAdminOp;
use mc_protocol::text::Text;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

const OP: u8 = 4;

fn prefix() -> Text {
    Text::literal("[Plugins] ").named("gold")
}

fn emit_plugin_reply(ctx: &mut CommandCtx, raw: &str) {
    let lines: Vec<&str> = raw.split('\n').filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return;
    }
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let body = if trimmed.starts_with("Loaded ")
            || trimmed.starts_with("Reloaded ")
            || trimmed.contains("loaded successfully")
        {
            Text::literal(*line).named("green")
        } else if trimmed.starts_with("Unloaded ") {
            Text::literal(*line).named("yellow")
        } else if trimmed.starts_with("No plugins") || trimmed.starts_with("None") {
            Text::literal(*line).named("gray")
        } else if trimmed.starts_with('-') || trimmed.starts_with('•') {
            Text::literal(*line).named("aqua")
        } else if idx == 0 {
            Text::literal(*line).named("aqua")
        } else {
            Text::literal(*line).named("gray")
        };
        let msg = if idx == 0 { prefix().then(body) } else { body };
        crate::player_cmds::send_feedback(ctx, msg);
    }
}

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("plugin");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        let out = ctx.server.plugin_admin(PluginAdminOp::List)?;
        emit_plugin_reply(ctx, &out);
        Ok(())
    });

    let list = d.child(root, NodeKind::Literal("list".into()), OP);
    d.on(list, OP, |ctx| {
        let out = ctx.server.plugin_admin(PluginAdminOp::List)?;
        emit_plugin_reply(ctx, &out);
        Ok(())
    });

    let load = d.child(root, NodeKind::Literal("load".into()), OP);
    let load_name = d.child(
        load,
        NodeKind::Argument {
            name: "name".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(load_name);
    d.suggests(load_name, crate::suggest::Values::PluginNames);
    d.on(load_name, OP, |ctx| {
        let name = ctx.parsed.args.first().cloned().unwrap_or_default();
        let out = ctx.server.plugin_admin(PluginAdminOp::Load(name))?;
        emit_plugin_reply(ctx, &out);
        Ok(())
    });

    let reload = d.child(root, NodeKind::Literal("reload".into()), OP);
    let reload_name = d.child(
        reload,
        NodeKind::Argument {
            name: "name".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(reload_name);
    d.suggests(reload_name, crate::suggest::Values::PluginNames);
    d.on(reload_name, OP, |ctx| {
        let name = ctx.parsed.args.first().cloned().unwrap_or_default();
        let out = ctx.server.plugin_admin(PluginAdminOp::Reload(name))?;
        emit_plugin_reply(ctx, &out);
        Ok(())
    });

    let unload = d.child(root, NodeKind::Literal("unload".into()), OP);
    let unload_name = d.child(
        unload,
        NodeKind::Argument {
            name: "name".into(),
            arg: ArgumentKind::Word,
        },
        OP,
    );
    d.ask_server(unload_name);
    d.suggests(unload_name, crate::suggest::Values::PluginNames);
    d.on(unload_name, OP, |ctx| {
        let name = ctx.parsed.args.first().cloned().unwrap_or_default();
        let out = ctx.server.plugin_admin(PluginAdminOp::Unload(name))?;
        emit_plugin_reply(ctx, &out);
        Ok(())
    });
}
