//! `/msg`/`/tell`/`/w` and `/me` — vanilla `MsgCommand` and `EmoteCommands`.
//! Both travel as `ClientboundDisguisedChatPacket` on the chat-type registry ids the research
//! pinned (incoming 2 / outgoing 3 / emote 6) with the sender display name and, on the outgoing
//! whisper, the target's (`ChatType.Bound.withTargetName`). `MessageArgument`
//! (`MessageArgument`) resolves inline `@selectors` to joined display names for
//! sources holding `commands/entity_selectors` (op 2, or `minecraft.command.selector`) and caps the line at 256 characters.

use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::{ClickEvent, HoverEvent, Text};

use crate::{lang_msg, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;

/// `EntitySelector.joinNames` (`EntitySelector`) — `ComponentUtils.formatList` with
/// the default `", "` separator: the empty set is an empty component, one match its bare name.
fn join_names(names: Vec<Text>) -> Text {
    let mut out = Text::literal("");
    for (i, name) in names.into_iter().enumerate() {
        if i > 0 {
            out = out.then(Text::literal(", "));
        }
        out = out.then(name);
    }
    out
}

/// `MessageArgument.Message.parseText` + `toComponent` (`MessageArgument`): the line
/// with every `@selector` span replaced by `joinNames` of its matches. A selector type outside the
/// port's `@e`/`@a`/`@p` subset (`@r`/`@s` are vanilla's others) or one that is not a type at all
/// stays literal text (`ERROR_UNKNOWN_SELECTOR_TYPE`/`ERROR_MISSING_SELECTOR_TYPE` recovery at
/// `MessageArgument`); any other selector error propagates like vanilla.
fn resolve_message(ctx: &mut CommandCtx, raw: &str) -> Result<Text, String> {
    let len = raw.chars().count();
    // `MessageArgument.TOO_LONG` (`MessageArgument`).
    if len > 256 {
        return Err(lang_msg("argument.message.too_long", &[&len.to_string(), "256"]));
    }
    // `MessageArgument.resolveComponent` — `allowSelectors` = `EntitySelectorParser.allowSelectors` over the source's
    // `COMMANDS_ENTITY_SELECTORS` (`MessageArgument`): gamemasters, or a player holding `minecraft.command.selector`.
    if !ctx.may_use_selectors() {
        return Ok(Text::literal(raw));
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut out = Text::literal("");
    let mut literal = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '@' {
            match scan_selector(&chars, i) {
                Ok(Some((end, span))) => {
                    match crate::selectors::EntitySelector::parse(&span) {
                        Ok(sel) => {
                            let mut names = Vec::new();
                            for m in sel.resolve(ctx)? {
                                names.push(crate::entity_display_name(ctx.server, m.id));
                            }
                            out = out.then(Text::literal(std::mem::take(&mut literal)));
                            out = out.then(join_names(names));
                            i = end;
                            continue;
                        }
                        // The type is valid for vanilla but outside the port subset —
                        // the `@` stays literal and scanning restarts after it.
                        Err(e) if e.starts_with("Unknown selector") => {}
                        Err(e) => return Err(e),
                    }
                }
                // Missing selector type — literal `@`, rescan from the next char.
                Ok(None) => {}
                Err(e) => return Err(e),
            }
        }
        literal.push(chars[i]);
        i += 1;
    }
    out = out.then(Text::literal(literal));
    Ok(out)
}

/// The `@type`/`@type[...]` span starting at `at` (`EntitySelectorParser.parseSelector`): a type
/// char the vanilla set knows (`@e`/`@a`/`@p`/`@r`/`@s`) and its optional option block.
/// `Ok(None)` = missing/unknown selector type (literal `@`); an unclosed option block is an error
/// like vanilla's `ERROR_EXPECTED_END_OF_OPTIONS`.
fn scan_selector(chars: &[char], at: usize) -> Result<Option<(usize, String)>, String> {
    let Some(&type_char) = chars.get(at + 1) else {
        return Ok(None);
    };
    if !matches!(type_char, 'e' | 'a' | 'p' | 'r' | 's') {
        return Ok(None);
    }
    let mut end = at + 2;
    if chars.get(end) == Some(&'[') {
        let Some(close) = chars[end..].iter().position(|c| *c == ']') else {
            return Err(format!("Unclosed selector '{}'", chars[at..].iter().collect::<String>()));
        };
        end += close + 1;
    }
    Ok(Some((end, chars[at..end].iter().collect())))
}

/// The source's display name — `CommandSourceStack.getDisplayName`, which `withEntity` resets to
/// the acting entity's (`CommandSourceStack`); console/RCON carries its source name.
pub(crate) fn sender_display(ctx: &CommandCtx) -> Text {
    match ctx.source_entity().and_then(|eid| Some(crate::entity_display_name(ctx.server, eid))) {
        Some(name) => name,
        None => Text::literal(ctx.source_name.to_string()),
    }
}

/// Attach a `suggest_command` click event (`/msg <sender> `) and hover tooltip
/// to an incoming whisper component when the sender is a player, so clicking
/// either the sender name or the message text opens a pre-filled reply.
fn with_reply_click(text: Text, sender_name: Option<&str>) -> Text {
    let Some(name) = sender_name else {
        return text;
    };
    text.click(ClickEvent::SuggestCommand(format!("/msg {name} ")))
        .hover(HoverEvent::ShowText(Box::new(Text::literal("Click to reply"))))
}

/// `MsgCommand.sendMessage` (`MsgCommand`): per target the source gets the
/// `MSG_COMMAND_OUTGOING` whisper (the console its `commands.message.display.outgoing` line,
/// `ChatTypeDecoration.outgoingDirectMessage`) and the target the `MSG_COMMAND_INCOMING` one
/// (`incomingDirectMessage`). Chat filtering does not exist in the port, so nothing is filtered.
///
/// A target the source has hidden (a vanished player, `CommandCtx::source_hides`) is dropped from the resolved
/// set, so a name, UUID or selector that only reaches vanished players answers `argument.entity.notfound.player`,
/// the reply an offline name gets: no existence oracle. SuperVanish's Essentials hook does the same for `/msg`
/// (`Player not found`) unless the sender holds `essentials.vanish.interact`.
fn whisper(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw_targets = ctx.parsed.args[0].clone();
    let mut targets = crate::players_targets(ctx, &raw_targets)?;
    targets.retain(|eid| !ctx.source_hides(*eid));
    if targets.is_empty() {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    let count = targets.len() as i32;
    let raw = ctx.parsed.args[1].clone();
    let message = resolve_message(ctx, &raw)?;
    let sender = sender_display(ctx);
    let reply_target: Option<String> = ctx.player.and_then(|src_eid| {
        ctx.server
            .players()
            .players
            .get(&src_eid)
            .map(|p| p.identity.name.clone())
    });
    for eid in targets {
        let target = crate::entity_display_name(ctx.server, eid);
        let outgoing = up::DisguisedChat {
            message: message.clone(),
            chat_type: up::ChatBoundField {
                holder: up::ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_OUTGOING),
                name: sender.clone(),
                target_name: Some(target.clone()),
            },
        };
        match ctx.player {
            Some(src) => {
                crate::record_feedback(&Text::translatable_with("commands.message.display.outgoing", vec![target.clone(), message.clone()]));
                if let Some(p) = ctx.server.players().players.get(&src) {
                    p.conn.send(up::DisguisedChat::ID, &outgoing);
                }
            }
            // `CommandSourceStack.sendChatMessage` for a non-player source decorates the
            // chat type onto the command output (`ChatTypeDecoration`, gray italic).
            None => ctx
                .output
                .push(Text::translatable_with("commands.message.display.outgoing", vec![target, message.clone()]).to_plain()),
        }
        if let Some(p) = ctx.server.players().players.get(&eid) {
            let incoming = up::DisguisedChat {
                message: with_reply_click(message.clone(), reply_target.as_deref()),
                chat_type: up::ChatBoundField {
                    holder: up::ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_INCOMING),
                    name: with_reply_click(sender.clone(), reply_target.as_deref()),
                    target_name: None,
                },
            };
            if ctx.player == Some(eid) {
                crate::record_feedback(&Text::translatable_with("commands.message.display.incoming", vec![sender.clone(), message.clone()]));
            }
            p.conn.send(up::DisguisedChat::ID, &incoming);
        }
        // `MH-038`: record last whisper partner for both sides so `/r` / `/reply` works.
        if let Some(src_eid) = ctx.player {
            let src_uuid = ctx.server.players().players.get(&src_eid).map(|p| p.identity.uuid);
            let dst_uuid = ctx.server.players().players.get(&eid).map(|p| p.identity.uuid);
            if let (Some(su), Some(du)) = (src_uuid, dst_uuid) {
                if su != du {
                    ctx.server.players_mut().last_whisper_partner.insert(su, du);
                    ctx.server.players_mut().last_whisper_partner.insert(du, su);
                }
            }
        }
    }
    ctx.result = Some((true, count));
    Ok(())
}

/// `/r <message>` / `/reply <message>` (`MH-038`) — reply to the last player
/// who whispered to (or received a whisper from) the sender.
fn reply_whisper(ctx: &mut CommandCtx) -> Result<(), String> {
    let Some(src_eid) = ctx.player else {
        return Err(lang_msg("permissions.requires.player", &[]));
    };
    let Some(src_uuid) = ctx.server.players().players.get(&src_eid).map(|p| p.identity.uuid) else {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    };
    let Some(partner_uuid) = ctx.server.players().last_whisper_partner.get(&src_uuid).copied() else {
        return Err("No tienes a nadie a quien responder.".to_string());
    };
    let Some(&partner_eid) = ctx.server.players().player_uuid_index.get(&partner_uuid) else {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    };
    if ctx.source_hides(partner_eid) {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    let raw = ctx.parsed.args[0].clone();
    let message = resolve_message(ctx, &raw)?;
    let sender = sender_display(ctx);
    let reply_target: Option<String> = ctx
        .server
        .players()
        .players
        .get(&src_eid)
        .map(|p| p.identity.name.clone());
    let target = crate::entity_display_name(ctx.server, partner_eid);
    let outgoing = up::DisguisedChat {
        message: message.clone(),
        chat_type: up::ChatBoundField {
            holder: up::ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_OUTGOING),
            name: sender.clone(),
            target_name: Some(target.clone()),
        },
    };
    crate::record_feedback(&Text::translatable_with(
        "commands.message.display.outgoing",
        vec![target, message.clone()],
    ));
    if let Some(p) = ctx.server.players().players.get(&src_eid) {
        p.conn.send(up::DisguisedChat::ID, &outgoing);
    }
    if let Some(p) = ctx.server.players().players.get(&partner_eid) {
        let incoming = up::DisguisedChat {
            message: with_reply_click(message, reply_target.as_deref()),
            chat_type: up::ChatBoundField {
                holder: up::ChatTypeBound::Reference(up::ChatBoundField::MSG_COMMAND_INCOMING),
                name: with_reply_click(sender, reply_target.as_deref()),
                target_name: None,
            },
        };
        p.conn.send(up::DisguisedChat::ID, &incoming);
    }
    ctx.server.players_mut().last_whisper_partner.insert(partner_uuid, src_uuid);
    ctx.result = Some((true, 1));
    Ok(())
}

/// `EmoteCommands.register` (`EmoteCommands`) → `PlayerList.broadcastChatMessage`
/// (`PlayerList`): every online player gets the `EMOTE_COMMAND` line (sender name +
/// action); vanilla logs the emote and replies nothing, so the command output stays empty.
fn emote(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let raw = ctx.parsed.args[0].clone();
    let message = resolve_message(ctx, &raw)?;
    let sender = sender_display(ctx);
    let packet = up::DisguisedChat {
        message: message.clone(),
        chat_type: up::ChatBoundField::reference(up::ChatBoundField::EMOTE_COMMAND, sender.clone()),
    };
    for p in ctx.server.players().players.values() {
        p.conn.send(up::DisguisedChat::ID, &packet);
    }
    // `PlayerList.broadcastChatMessage` logs the decorated content (`chat.type.emote`, `* %s %s`), and the source
    // player is one of its recipients.
    let decorated = Text::translatable_with("chat.type.emote", vec![sender, message]);
    tracing::info!("{}", decorated.to_plain());
    if ctx.player.is_some() {
        crate::record_feedback(&decorated);
    }
    Ok(())
}

pub fn register(d: &mut Dispatcher) {
    // msg <targets> <message> — any source (`MsgCommand`, no `requires`).
    let msg = d.literal("msg");
    let targets = d.child(
        msg,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        0,
    );
    let message = d.child(targets, NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Message }, 0);
    d.on(message, 0, whisper);
    // tell/w — redirect onto msg (`MsgCommand`).
    for alias in ["tell", "w"] {
        let node = d.literal(alias);
        d.nodes[node].redirect = Some(msg);
        d.nodes[node].executable = false;
    }

    // r / reply <message> (`MH-038`) — reply to the last whisper partner.
    let reply = d.literal("reply");
    let reply_msg = d.child(
        reply,
        NodeKind::Argument { name: "message".into(), arg: ArgumentKind::Message },
        0,
    );
    d.on(reply_msg, 0, reply_whisper);
    let r_alias = d.literal("r");
    d.nodes[r_alias].redirect = Some(reply);
    d.nodes[r_alias].executable = false;

    // me <action>
    let me = d.literal("me");
    let action = d.child(me, NodeKind::Argument { name: "action".into(), arg: ArgumentKind::Message }, 0);
    d.on(action, 0, emote);
}
