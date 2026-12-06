//! `/help` — vanilla `HelpCommand`.
//!
//! Both forms print brigadier's *smart usage* lines
//! (`CommandDispatcher.getSmartUsage`): every child of the node, with the
//! optional/required brackets and the `(a|b)` alternation the client shows in
//! its own help screen. `/help` lists the commands; `/help <command…>` resolves
//! the line to the node it reaches and lists that node's children.

use mc_protocol::text::Text;

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// Any source may run `/help` (no `requires` in `HelpCommand`).
const OP: u8 = 0;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

/// `dispatcher.getSmartUsage(node, source)` for this source, collected before
/// the reply loop (the loop mutably borrows the context).
fn lines_for(ctx: &CommandCtx, node: usize) -> Vec<String> {
    let op = ctx.op_level;
    match ctx.tree() {
        Some(t) => t.smart_usage_for(node, op, ctx.player.and_then(|eid| ctx.server.players().players.get(&eid))),
        None => Vec::new(),
    }
}

/// `HelpCommand.register` (`HelpCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("help");
    d.require(root, OP);
    // `Commands.literal("help").executes(...)`: the bare form lists the root's
    // children, which are the command names.
    d.on(root, OP, |ctx| {
        let lines = lines_for(ctx, 0);
        let count = lines.len() as i32;
        for line in lines {
            player_cmds::send_feedback(ctx, Text::literal(format!("/{line}")));
        }
        ctx.result = Some((true, count));
        Ok(())
    });
    // `argument("command", StringArgumentType.greedyString())`.
    let cmd = d.child(root, arg("command", ArgumentKind::Greedy), OP);
    d.on(cmd, OP, |ctx| {
        let line = ctx.parsed.args[0].clone();
        // `dispatcher.parse(input, source)` then
        // `last(command.getContext().getNodes()).getNode()`: a line whose path
        // is empty is `ERROR_FAILED` (`commands.help.failed`).
        let node = ctx
            .tree()
            .filter(|t| ctx.player.and_then(|eid| ctx.server.players().players.get(&eid))
                .is_none_or(|p| t.plugin_path_visible(&line, p)))
            .and_then(|t| t.parsed_tail(&line))
            .ok_or_else(|| lang_msg("commands.help.failed", &[]))?;
        let lines = lines_for(ctx, node);
        let count = lines.len() as i32;
        if lines.is_empty() {
            return Err(lang_msg("commands.help.failed", &[]));
        }
        for usage in lines {
            player_cmds::send_feedback(ctx, Text::literal(format!("/{line} {usage}")));
        }
        ctx.result = Some((true, count));
        Ok(())
    });
}
