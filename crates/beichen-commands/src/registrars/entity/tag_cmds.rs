//! `/tag` — vanilla `TagCommand`: `add`, `remove` and `list` over an entity argument's
//! `Entity.entityTags()` (`Entity`), a set capped at 1024 entries by `addTag`.
//!
//! The entity set is the selector's matches (`EntityArgument.entities()`): a player named by its
//! name or a selected entity. Player tags persist in the player data `Tags` list
//! (`Entity, 1918-1920`); a mob's live in `NonPlayerEntity.tags`.

use mc_protocol::text::Text;

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (`TagCommand`).
const OP: u8 = 2;

/// `Entity.addTag` refuses past this many tags (`Entity`).
const MAX_TAGS: usize = 1024;

fn tr(key: &str, args: Vec<Text>) -> Text {
    Text::translatable_with(key, args)
}

fn lit(s: impl Into<String>) -> Text {
    Text::literal(s)
}

/// `ComponentUtils.formatList`: the items joined with `, `.
fn join(items: Vec<Text>) -> Text {
    let mut out = lit("");
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out = out.then(lit(", "));
        }
        out = out.then(item);
    }
    out
}

/// `CommandSourceStack.sendSuccess`: `broadcast` also reaches the operators.
fn feedback(ctx: &mut CommandCtx, message: Text, broadcast: bool) {
    if broadcast {
        player_cmds::send_success(ctx, message);
    } else {
        player_cmds::send_feedback(ctx, message);
    }
}

/// One resolved target: the display name (`Entity.getDisplayName`) and whether it is a player.
struct Target {
    eid: i32,
    player: bool,
    display: Text,
}

/// `EntityArgument.getEntities` (`EntityArgument`): every match of the argument, a
/// selector or a bare player name.
fn targets(ctx: &mut CommandCtx, at: usize) -> Result<Vec<Target>, String> {
    let raw = ctx.parsed.args[at].clone();
    let ids = crate::entities_arg(ctx, &raw)?;
    let mut out = Vec::with_capacity(ids.len());
    for eid in ids {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            out.push(Target { eid, player: true, display: lit(p.identity.name.clone()) });
        } else if let Some(e) = ctx.server.entity_of(eid) {
            let display = e
                .custom_name
                .as_deref().cloned()
                .unwrap_or_else(|| tr(&format!("entity.{}", e.kind.type_name().replace(':', ".")), vec![]));
            out.push(Target { eid, player: false, display });
        }
    }
    if out.is_empty() {
        return Err(lang_msg("argument.entity.notfound.entity", &[]));
    }
    Ok(out)
}

/// `Entity.entityTags()` of one target.
fn tags_of(ctx: &CommandCtx, t: &Target) -> Vec<String> {
    if t.player {
        ctx.server.players().players.get(&t.eid).map(|p| p.tags.clone()).unwrap_or_default()
    } else {
        ctx.server.entity_of(t.eid).map(|e| e.tags.clone()).unwrap_or_default()
    }
}

/// `Entity.addTag` (`Entity`): `false` at the 1024 cap or when the tag is present.
fn add_tag(ctx: &mut CommandCtx, t: &Target, name: &str) -> bool {
    if t.player {
        let Some(p) = ctx.server.players_mut().players.get_mut(&t.eid) else { return false };
        if p.tags.len() >= MAX_TAGS || p.tags.iter().any(|x| x == name) {
            return false;
        }
        p.tags.push(name.to_string());
        true
    } else {
        let Some(e) = ctx.server.entity_of_mut(t.eid) else { return false };
        if e.tags.len() >= MAX_TAGS || e.tags.iter().any(|x| x == name) {
            return false;
        }
        e.tags.push(name.to_string());
        true
    }
}

/// `Entity.removeTag` (`Entity`).
fn remove_tag(ctx: &mut CommandCtx, t: &Target, name: &str) -> bool {
    if t.player {
        let Some(p) = ctx.server.players_mut().players.get_mut(&t.eid) else { return false };
        let before = p.tags.len();
        p.tags.retain(|x| x != name);
        p.tags.len() != before
    } else {
        let Some(e) = ctx.server.entity_of_mut(t.eid) else { return false };
        let before = e.tags.len();
        e.tags.retain(|x| x != name);
        e.tags.len() != before
    }
}

/// `TagCommand.addTag` (`TagCommand`): one `track` per target, then the NON_ZERO reply, so
/// the single or multiple form counts only the targets that took the tag (`CommandResponseTracker`).
fn add_tags(ctx: &mut CommandCtx) -> Result<(), String> {
    let list = targets(ctx, 0)?;
    let name = ctx.parsed.args[1].clone();
    let mut response = ResponseTracker::new();
    for (i, t) in list.iter().enumerate() {
        response.track(i, i32::from(add_tag(ctx, t, &name)));
    }
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.tag.add.failed", &[]));
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |&i, _| tr("commands.tag.add.success.single", vec![lit(&name), list[i].display.clone()]),
        |count, _| tr("commands.tag.add.success.multiple", vec![lit(&name), lit(count.to_string())]),
    );
    feedback(ctx, message, true);
    // `return response.sendFeedback(...)` (`TagCommand`): the tracked total.
    ctx.result = Some((true, response.total_value()));
    Ok(())
}

/// `TagCommand.removeTag` (`TagCommand`): the remove counterpart of `add_tags`.
fn remove_tags(ctx: &mut CommandCtx) -> Result<(), String> {
    let list = targets(ctx, 0)?;
    let name = ctx.parsed.args[1].clone();
    let mut response = ResponseTracker::new();
    for (i, t) in list.iter().enumerate() {
        response.track(i, i32::from(remove_tag(ctx, t, &name)));
    }
    if response.count(ElementType::NonZero) == 0 {
        return Err(lang_msg("commands.tag.remove.failed", &[]));
    }
    let message = response.dispatch(
        ElementType::NonZero,
        |&i, _| tr("commands.tag.remove.success.single", vec![lit(&name), list[i].display.clone()]),
        |count, _| tr("commands.tag.remove.success.multiple", vec![lit(&name), lit(count.to_string())]),
    );
    feedback(ctx, message, true);
    // `return response.sendFeedback(...)` (`TagCommand`): the tracked total.
    ctx.result = Some((true, response.total_value()));
    Ok(())
}

/// `TagCommand.listTags` (`TagCommand`): the union of tags over every target, name order
/// (`Sets.newHashSet` has no order; the reply sorts for a stable line). Each target is tracked with its
/// own tag count, so the reply names only targets that have tags. An empty union takes `RESPONSE_NO_TAGS`
/// (no `onZero`, so no error): with no counting target it is the multiple form with count 0, as vanilla does.
fn list_tags(ctx: &mut CommandCtx) -> Result<(), String> {
    let list = targets(ctx, 0)?;
    let mut response = ResponseTracker::new();
    let mut tags: Vec<String> = Vec::new();
    for (i, t) in list.iter().enumerate() {
        let own = tags_of(ctx, t);
        response.track(i, own.len() as i32);
        for tag in own {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
    }
    tags.sort();
    let message = if tags.is_empty() {
        response.dispatch(
            ElementType::NonZero,
            |&i, _| tr("commands.tag.list.single.empty", vec![list[i].display.clone()]),
            |count, _| tr("commands.tag.list.multiple.empty", vec![lit(count.to_string())]),
        )
    } else {
        let total = lit(tags.len().to_string());
        let names = join(tags.iter().map(|t| lit(t.clone())).collect());
        response.dispatch(
            ElementType::NonZero,
            |&i, _| tr("commands.tag.list.single.success", vec![list[i].display.clone(), total.clone(), names.clone()]),
            |count, _| tr("commands.tag.list.multiple.success", vec![lit(count.to_string()), total.clone(), names.clone()]),
        )
    };
    feedback(ctx, message, false);
    // `return tags.size()` (`TagCommand`): the size of the union, not the tracked count.
    ctx.result = Some((true, tags.len() as i32));
    Ok(())
}

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/tag` (`TagCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("tag");
    d.require(root, OP);
    let targets_node = d.child(
        root,
        arg("targets", ArgumentKind::Entity { single: false, players_only: false }),
        OP,
    );

    let add_node = d.child(targets_node, literal("add"), OP);
    let add_name = d.child(add_node, arg("name", ArgumentKind::Word), OP);
    d.on(add_name, OP, add_tags);

    let remove_node = d.child(targets_node, literal("remove"), OP);
    let remove_name = d.child(remove_node, arg("name", ArgumentKind::Word), OP);
    // `TagCommand.getTags` (`TagCommand`): the parsed targets' entity tags.
    d.ask_server(remove_name);
    d.suggests(remove_name, crate::suggest::Values::EntityTags);
    d.on(remove_name, OP, remove_tags);

    let list_node = d.child(targets_node, literal("list"), OP);
    d.on(list_node, OP, list_tags);
}
