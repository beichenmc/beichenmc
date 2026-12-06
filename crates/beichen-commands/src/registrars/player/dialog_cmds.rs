//! `/dialog show|clear` (`DialogCommand`). The root requires gamemasters (`DialogCommand`).
//!
//! `show` opens the datapack dialog on each target (`ServerPlayer.openDialog`, `DialogCommand`).
//! The server sends no dialog registry ids, so the dialog's NBT goes inline (`ClientboundShowDialogPacket`,
//! the `Inline` holder form). The registry is read with the other datapack registries
//! (`enchantment_packs::collect_registry_json`, `dialog` directory). `clear` sends
//! `ClientboundClearDialogPacket` (`DialogCommand`).
//!
//! Not ported: the inline `{…}` dialog argument, and the per-player open-dialog state that the
//! dialog's custom-click answers consult.

use mc_protocol::packets::play_clientbound_ui::{ClearDialog, ShowDialog};
use mc_protocol::text::Text;

use crate::{lang_msg, players_targets, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use beichen_player::conn::ConnExt;

const OP_GAMEMASTER: u8 = 2;

pub fn register(d: &mut Dispatcher) {
    let dialog = d.literal("dialog");
    d.require(dialog, OP_GAMEMASTER);

    let show = d.child(dialog, NodeKind::Literal("show".into()), OP_GAMEMASTER);
    let show_targets = d.child(show, players_arg(), OP_GAMEMASTER);
    let show_dialog = d.child(
        show_targets,
        NodeKind::Argument { name: "dialog".into(), arg: ArgumentKind::Dialog },
        OP_GAMEMASTER,
    );
    d.on(show_dialog, OP_GAMEMASTER, show_cmd);

    let clear = d.child(dialog, NodeKind::Literal("clear".into()), OP_GAMEMASTER);
    let clear_targets = d.child(clear, players_arg(), OP_GAMEMASTER);
    d.on(clear_targets, OP_GAMEMASTER, clear_cmd);
}

/// `EntityArgument.players()` (the report's `minecraft:entity`, `players`, `multiple`).
fn players_arg() -> NodeKind {
    NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } }
}

/// `DialogCommand.showDialog` (`DialogCommand`): every target opens the dialog, then one reply.
fn show_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = players_targets(ctx, &raw)?;
    let raw_dialog = ctx.parsed.args[1].clone();
    // `ResourceOrIdArgument.createGrammar` (`ResourceOrIdArgument`): an inline `{…}` is an SNBT value
    // parsed as the dialog; anything else is a registry id, which must be in the registry.
    let dialog = if raw_dialog.starts_with('{') {
        inline_dialog(&raw_dialog)?
    } else {
        let id = namespaced(&raw_dialog);
        // `ResourceOrIdArgument.DialogArgument`: an id outside the registry is `argument.resource_or_id.no_such_element`.
        ctx.server.core().dialogs.get(&id).cloned().ok_or_else(|| {
            lang_msg("argument.resource_or_id.no_such_element", &[&id, "minecraft:dialog"])
        })?
    };
    for &eid in &targets {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            p.conn.send(ShowDialog::ID, &ShowDialog::Inline(dialog.clone()));
        }
    }
    feedback(ctx, &targets, "commands.dialog.show");
    Ok(())
}

/// `DialogCommand.clearDialog` (`DialogCommand`).
fn clear_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let targets = players_targets(ctx, &raw)?;
    for &eid in &targets {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            p.conn.send(ClearDialog::ID, &ClearDialog);
        }
    }
    feedback(ctx, &targets, "commands.dialog.clear");
    Ok(())
}

/// `CommandResponseTracker.sendFeedback` for the dialog replies (`DialogCommand`): one player is
/// named, several are counted, and the command returns the tracked total.
fn feedback(ctx: &mut CommandCtx, targets: &[i32], key: &str) {
    let message = match targets {
        [one] => Text::translatable_with(
            format!("{key}.single"),
            vec![crate::entity_display_name(ctx.server, *one)],
        ),
        many => Text::translatable_with(
            format!("{key}.multiple"),
            vec![Text::literal(many.len().to_string())],
        ),
    };
    player_cmds::send_success(ctx, message);
    ctx.result = Some((true, targets.len() as i32));
}

/// `ResourceLocation.parse`: a bare name is in the `minecraft` namespace.
fn namespaced(raw: &str) -> String {
    if raw.contains(':') {
        raw.to_string()
    } else {
        format!("minecraft:{raw}")
    }
}

/// The inline `{…}` dialog (`ResourceOrIdArgument.createGrammar`, `ResourceOrIdArgument`): the SNBT
/// value, parsed as the `Dialog.DIRECT_CODEC` map. Checked here: the `type`, one of the `DialogTypes` registry
/// (`DialogTypes`; `minecraft:` may be left off), and the `title` every dialog requires
/// (`CommonDialogData`, `fieldOf("title")`). The rest of the codec is not validated.
fn inline_dialog(raw: &str) -> Result<mc_nbt::Compound, String> {
    let parse_error = |detail: &str| lang_msg("argument.resource_or_id.failed_to_parse", &[detail]);
    let dialog = mc_nbt::snbt::parse_compound(raw).map_err(|e| parse_error(&e.to_string()))?;
    let ty = match dialog.get("type") {
        Some(mc_nbt::Tag::String(s)) => s.strip_prefix("minecraft:").unwrap_or(s).to_string(),
        _ => return Err(parse_error("missing field 'type'")),
    };
    if !matches!(ty.as_str(), "notice" | "server_links" | "dialog_list" | "multi_action" | "confirmation") {
        return Err(parse_error(&format!("unknown dialog type '{ty}'")));
    }
    if dialog.get("title").is_none() {
        return Err(parse_error("missing field 'title'"));
    }
    Ok(dialog)
}
