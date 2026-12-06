//! `/posteffect add|clear|list|remove` — vanilla `PostEffectCommand` (26.3).
//! The per-player list and its packet live in `gameplay::post_effects`.

use std::fmt::Display;

use mc_protocol::text::Text;
use mc_protocol::Identifier;

use crate::response::{ElementType, ResponseTracker};
use crate::{entity_display_name, lang_msg, player_cmds, players_targets, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`PostEffectCommand`).
const OP: u8 = 2;

/// Register `posteffect add|clear|list|remove` (called once from `Dispatcher::register_builtins`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("posteffect");
    d.require(root, OP);

    // `add <targets> <posteffect>` (`PostEffectCommand`).
    let add = d.child(root, NodeKind::Literal("add".into()), OP);
    let add_targets = d.child(add, players_arg("targets"), OP);
    let add_id = d.child(add_targets, id_arg(), OP);
    post_effect_hint(d, add_id);
    d.on(add_id, OP, |ctx| add_cmd(ctx));

    // `clear <targets>` (`PostEffectCommand`).
    let clear = d.child(root, NodeKind::Literal("clear".into()), OP);
    let clear_targets = d.child(clear, players_arg("targets"), OP);
    d.on(clear_targets, OP, |ctx| clear_cmd(ctx));

    // `list <target>` (`PostEffectCommand`).
    let list = d.child(root, NodeKind::Literal("list".into()), OP);
    let list_target = d.child(list, players_arg("target"), OP);
    d.on(list_target, OP, |ctx| list_cmd(ctx));

    // `remove <targets> <posteffect>` (`PostEffectCommand`).
    let remove = d.child(root, NodeKind::Literal("remove".into()), OP);
    let remove_targets = d.child(remove, players_arg("targets"), OP);
    let remove_id = d.child(remove_targets, id_arg(), OP);
    post_effect_hint(d, remove_id);
    d.on(remove_id, OP, |ctx| remove_cmd(ctx));
}

/// `EntityArgument.players()` (`targets`) or `EntityArgument.player()` (`target`,
/// `PostEffectCommand`).
fn players_arg(name: &str) -> NodeKind {
    let single = name == "target";
    NodeKind::Argument { name: name.into(), arg: ArgumentKind::Entity { single, players_only: true } }
}

/// `IdentifierArgument.id()` (`minecraft:resource_location`). Its suggestions come from
/// `SuggestionProviders.POST_EFFECTS` (`SuggestionProviders`), which on the server yields the
/// `post_effect` registry's ids (`CommandSourceStack`).
fn id_arg() -> NodeKind {
    NodeKind::Argument { name: "posteffect".into(), arg: ArgumentKind::ResourceLocation }
}

/// `SuggestionProviders.POST_EFFECTS`: the wire id plus the `post_effect` registry.
fn post_effect_hint(d: &mut Dispatcher, node: usize) {
    d.nodes[node].suggestion = Some("minecraft:post_effects".parse().expect("static id"));
    d.suggests(node, crate::suggest::Values::PostEffects);
}

fn num(n: impl Display) -> Text {
    Text::literal(n.to_string())
}

/// `IdentifierArgument.parse` → `Identifier.read` (`IdentifierArgument`).
fn id_at(ctx: &CommandCtx, at: usize) -> Result<Identifier, String> {
    ctx.parsed.args[at].parse::<Identifier>().map_err(|_| lang_msg("argument.id.invalid", &[]))
}

/// `PostEffectCommand.addPostEffect` (`PostEffectCommand`): one track per target
/// (`addPostEffect` returns a boolean), then the NON_ZERO reply (`RESPONSE_ADD`).
fn add_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let players = players_targets(ctx, &raw)?;
    let id = id_at(ctx, 1)?;
    let mut response = ResponseTracker::new();
    for &eid in &players {
        response.track(eid, i32::from(ctx.server.post_effect_add(eid, id.clone())));
    }
    // `ERROR_ADD_FAILED` (`PostEffectCommand`) when no target counted.
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.posteffect.add.failed", &[]));
    }
    let shown = id.to_string();
    let message = response.dispatch(
        ElementType::NonZero,
        |&eid, _| {
            Text::translatable_with(
                "commands.posteffect.add.success.single",
                vec![Text::literal(shown.clone()), entity_display_name(ctx.server, eid)],
            )
        },
        |count, _| {
            Text::translatable_with(
                "commands.posteffect.add.success.multiple",
                vec![Text::literal(shown.clone()), num(count)],
            )
        },
    );
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// `PostEffectCommand.clearPostEffect` (`PostEffectCommand`).
fn clear_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let players = players_targets(ctx, &raw)?;
    let mut response = ResponseTracker::new();
    for &eid in &players {
        response.track(eid, i32::from(ctx.server.post_effect_clear(eid)));
    }
    // `ERROR_CLEAR_FAILED` (`PostEffectCommand`) when no target counted.
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.posteffect.clear.failed", &[]));
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |&eid, _| {
            Text::translatable_with("commands.posteffect.clear.success.single", vec![entity_display_name(ctx.server, eid)])
        },
        |count, _| Text::translatable_with("commands.posteffect.clear.success.multiple", vec![num(count)]),
    );
    player_cmds::send_success(ctx, message);
    Ok(())
}

/// `PostEffectCommand.listPostEffects` (`PostEffectCommand`): a non-broadcast
/// reply (`sendSuccess(…, false)`), naming the effects in list order.
fn list_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    // `EntityArgument.player()` matches one player, so the first resolved target is it.
    let eid = players_targets(ctx, &raw)?[0];
    let effects: Vec<Identifier> =
        ctx.server.players().players.get(&eid).map(|p| p.post_effects.clone()).unwrap_or_default();
    let name = entity_display_name(ctx.server, eid);
    let message = if effects.is_empty() {
        Text::translatable_with("commands.posteffect.list.empty", vec![name])
    } else {
        let names = effects.iter().map(Identifier::to_string).collect::<Vec<_>>().join(", ");
        Text::translatable_with(
            "commands.posteffect.list.success",
            vec![name, num(effects.len()), Text::literal(names)],
        )
    };
    player_cmds::send_feedback(ctx, message);
    Ok(())
}

/// `PostEffectCommand.removePostEffect` (`PostEffectCommand`).
fn remove_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let players = players_targets(ctx, &raw)?;
    let id = id_at(ctx, 1)?;
    let mut response = ResponseTracker::new();
    for &eid in &players {
        response.track(eid, i32::from(ctx.server.post_effect_remove(eid, &id)));
    }
    // `ERROR_REMOVE_FAILED` (`PostEffectCommand`) when no target counted.
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.posteffect.remove.failed", &[]));
    }
    let shown = id.to_string();
    let message = response.dispatch(
        ElementType::NonZero,
        |&eid, _| {
            Text::translatable_with(
                "commands.posteffect.remove.success.single",
                vec![Text::literal(shown.clone()), entity_display_name(ctx.server, eid)],
            )
        },
        |count, _| {
            Text::translatable_with(
                "commands.posteffect.remove.success.multiple",
                vec![Text::literal(shown.clone()), num(count)],
            )
        },
    );
    player_cmds::send_success(ctx, message);
    Ok(())
}
