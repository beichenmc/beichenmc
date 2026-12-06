//! `/title` — vanilla `TitleCommand`. `clear`/`reset` push
//! `ClientboundClearTitlesPacket` (`resetTimes` false/true), `title`/`subtitle`/`actionbar`
//! resolve the component per target like `showTitle` (`TitleCommand`) and push
//! `ClientboundSetTitleTextPacket`/`ClientboundSetSubtitleTextPacket`/
//! `ClientboundSetActionBarTextPacket`, `times` pushes `ClientboundSetTitlesAnimationPacket`.
//! Every subcommand reports `commands.title.*` to the source and the admins
//! (`sendSuccess(..., true)`).

use beichen_player::conn::ConnExt;
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;

use crate::response::{ElementType, ResponseTracker};
use crate::{lang_msg, time_at, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (TitleCommand).
const OP: u8 = 2;

/// `ComponentArgument.parse` + `snbt_component`: the raw SNBT source line.
fn component_at(ctx: &CommandCtx, at: usize) -> Result<Text, String> {
    let raw = &ctx.parsed.args[at];
    let tag = mc_nbt::snbt::parse(raw).map_err(|e| lang_msg("argument.component.invalid", &[&e.to_string()]))?;
    crate::snbt_component(&tag).map_err(|e| lang_msg("argument.component.invalid", &[&e]))
}

/// `CommandResponseTracker<ServerPlayer>` over the targets (TitleCommand): every
/// target is tracked once (`tracker.track(player)`), and the reply is NON_ZERO over them: the lone
/// target by its display name, else the count (`commands.title.*.single` / `.multiple`).
fn feedback(ctx: &mut CommandCtx, key: &str, targets: &[i32]) {
    let mut tracker: ResponseTracker<i32> = ResponseTracker::new();
    for &eid in targets {
        tracker.track(eid, 1);
    }
    let message = tracker.dispatch(
        ElementType::NonZero,
        |&eid, _| Text::translatable_with(format!("{key}.single"), vec![crate::entity_display_name(ctx.server, eid)]),
        |n, _| Text::translatable_with(format!("{key}.multiple"), vec![Text::literal(n.to_string())]),
    );
    ctx.result = Some((true, tracker.total_value()));
    crate::player_cmds::send_success(ctx, message);
}

/// `TitleCommand.clearTitle`/`resetTitle` (`TitleCommand`).
fn clear(ctx: &mut CommandCtx, reset_times: bool) -> Result<(), String> {
    let raw_targets = ctx.parsed.args[0].clone();
    let targets = crate::players_targets(ctx, &raw_targets)?;
    for &eid in &targets {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            p.conn.send(up::ClearTitles::ID, &up::ClearTitles { reset_times });
        }
    }
    feedback(ctx, if reset_times { "commands.title.reset" } else { "commands.title.cleared" }, &targets);
    Ok(())
}

/// `TitleCommand.showTitle` (`TitleCommand`): resolve the raw component per target
/// (`ComponentUtils.resolve` with that target as entity override) and send its packet.
fn show(ctx: &mut CommandCtx, type_key: &str) -> Result<(), String> {
    let raw_targets = ctx.parsed.args[0].clone();
    let targets = crate::players_targets(ctx, &raw_targets)?;
    let message = component_at(ctx, 1)?;
    for &eid in &targets {
        let resolved = crate::resolve_component(ctx.server, ctx.selector_source(), Some(eid), &message)?;
        if let Some(p) = ctx.server.players().players.get(&eid) {
            match type_key {
                "title" => p.conn.send(up::SetTitleText::ID, &up::SetTitleText { text: resolved }),
                "subtitle" => p.conn.send(up::SetSubtitleText::ID, &up::SetSubtitleText { text: resolved }),
                _ => p.conn.send(up::SetActionBarText::ID, &up::SetActionBarText { text: resolved }),
            }
        }
    }
    feedback(ctx, &format!("commands.title.show.{type_key}"), &targets);
    Ok(())
}

/// `TitleCommand.setTimes` (TitleCommand): `sendPacketToPlayers` with `ClientboundSetTitlesAnimationPacket(fadeIn, stay,
/// fadeOut)` to each target, then `commands.title.times.single|multiple` over the tracked targets (`RESPONSE_SET_TIMES`, TitleCommand).
fn set_times(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw_targets = ctx.parsed.args[0].clone();
    let targets = crate::players_targets(ctx, &raw_targets)?;
    let packet = up::SetTitlesAnimation {
        fade_in: time_at(ctx, 1)?,
        stay: time_at(ctx, 2)?,
        fade_out: time_at(ctx, 3)?,
    };
    for &eid in &targets {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            p.conn.send(up::SetTitlesAnimation::ID, &packet);
        }
    }
    feedback(ctx, "commands.title.times", &targets);
    Ok(())
}

pub fn register(d: &mut Dispatcher) {
    let root = d.literal("title");
    d.require(root, OP);
    let targets = d.child(
        root,
        NodeKind::Argument { name: "targets".into(), arg: ArgumentKind::Entity { single: false, players_only: true } },
        OP,
    );

    // title <targets> clear|reset
    let clear_node = d.child(targets, NodeKind::Literal("clear".into()), OP);
    d.on(clear_node, OP, |ctx| clear(ctx, false));
    let reset_node = d.child(targets, NodeKind::Literal("reset".into()), OP);
    d.on(reset_node, OP, |ctx| clear(ctx, true));

    // title <targets> title|subtitle|actionbar <title:Component>
    for kind in ["title", "subtitle", "actionbar"] {
        let literal = d.child(targets, NodeKind::Literal(kind.into()), OP);
        let arg = d.child(
            literal,
            NodeKind::Argument { name: "title".into(), arg: ArgumentKind::Component },
            OP,
        );
        d.on(arg, OP, move |ctx| show(ctx, kind));
    }

    // title <targets> times <fadeIn:Time> <stay:Time> <fadeOut:Time>
    let times = d.child(targets, NodeKind::Literal("times".into()), OP);
    let mut node = times;
    for name in ["fadeIn", "stay", "fadeOut"] {
        node = d.child(node, NodeKind::Argument { name: name.into(), arg: ArgumentKind::Time { min: 0 } }, OP);
    }
    d.on(node, OP, set_times);
}
