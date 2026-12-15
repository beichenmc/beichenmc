//! `/plugin` admin command: list, hot-load, hot-reload, and unload WASM plugins
//! at runtime without restarting the server (OP level 4 / console / RCON).

use beichen_state::hooks::PluginAdminOp;

use crate::{ArgumentKind, Dispatcher, NodeKind};

const OP: u8 = 4;

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("plugin");
    d.require(root, OP);
    d.on(root, OP, |ctx| {
        let out = ctx.server.plugin_admin(PluginAdminOp::List)?;
        ctx.output.push(out);
        Ok(())
    });

    let list = d.child(root, NodeKind::Literal("list".into()), OP);
    d.on(list, OP, |ctx| {
        let out = ctx.server.plugin_admin(PluginAdminOp::List)?;
        ctx.output.push(out);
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
        ctx.output.push(out);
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
        ctx.output.push(out);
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
        ctx.output.push(out);
        Ok(())
    });
}
