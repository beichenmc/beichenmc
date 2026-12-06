//! `/tellraw` — vanilla `TellRawCommand`. The message is one SNBT text component
//! (`ComponentArgument.textComponent`, strict like vanilla: a phrase that is not SNBT errors
//! `argument.component.invalid`), resolved per target like
//! `ComponentArgument.getResolvedComponent` (`ComponentArgument`) and delivered as a
//! system chat line (`ServerPlayer.sendSystemMessage`). Vanilla sends no success feedback.

use mc_protocol::text::Text;

use crate::{ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (TellRawCommand).
const OP: u8 = 2;

/// `ComponentArgument.parse` + `snbt_component`: the raw SNBT source line. The decode error is a
/// Brigadier parse failure at the argument's end cursor (`results` empty, the context line follows).
fn component_at(ctx: &CommandCtx, at: usize) -> Result<Text, String> {
    let raw = &ctx.parsed.args[at];
    let end = ctx.arg_end(at);
    let tag = mc_nbt::snbt::parse(raw)
        .map_err(|e| crate::parse_error(ctx, end, "argument.component.invalid", &[&e.to_string()]))?;
    crate::snbt_component(&tag).map_err(|e| crate::parse_error(ctx, end, "argument.component.invalid", &[&e]))
}

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("tellraw");
    d.require(root, OP);
    let targets = d.child(
        root,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        OP,
    );
    let message = d.child(
        targets,
        NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Component },
        OP,
    );
    d.on(message, OP, |ctx| {
        let raw_targets = ctx.parsed.args[0].clone();
        let targets = crate::players_targets(ctx, &raw_targets)?;
        let count = targets.len() as i32;
        let message = component_at(ctx, 1)?;
        for eid in targets {
            let resolved = crate::resolve_component(ctx.server, ctx.selector_source(), Some(eid), &message)?;
            crate::player_cmds::send_system(ctx.server, eid, resolved);
        }
        ctx.result = Some((true, count));
        Ok(())
    });
}
