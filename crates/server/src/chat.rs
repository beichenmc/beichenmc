//! Vanilla team messages: `/teammsg` and `/tm` (`TeamMsgCommand`).
//! The receivers, the not-on-team error, the `[team]` target and the sender
//! name are vanilla. LuckPerms Chat, FreedomChat-style delivery, the `@` route
//! and AutoTeamChat are the `chat` guest's (`plugins/chat`); the guest sends
//! team lines through this same `/teammsg` command, as AutoTeamChat does.
//!
//! Vanilla anchors: `TeamMsgCommand` (receivers, the not-on-team
//! error, the `[team]` target and sender name), the chat types
//! `team_msg_command_{incoming,outgoing}` (`ChatType`:
//! `chat.type.team.text` / `chat.type.team.sent`, parameters target, sender,
//! content), `StringUtil` (`§` is never chat text).

use std::borrow::Cow;

use beichen_plugin_types::legacy::{Line, TRUSTED};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::{ClickEvent, HoverEvent, Style, Text, TextColor, TextContent, LEGACY_COLORS};

use crate::player::conn::ConnExt;
use crate::scoreboard::ScoreTeam;
use crate::server::Server;

/// `isAllowedChatCharacter` (`StringUtil`): `§` never reaches a
/// line, so a message cannot inject a colour past the permission gate.
fn sanitize(message: &str) -> Cow<'_, str> {
    if message.contains('§') {
        Cow::Owned(message.replace('§', ""))
    } else {
        Cow::Borrowed(message)
    }
}

/// Why a team message did not go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamMsgError {
    /// `commands.teammsg.failed.noteam`: the sender has no scoreboard team.
    NotOnTeam,
    /// The sender is not a connected player (RCON or console).
    NotAPlayer,
}

impl TeamMsgError {
    /// The vanilla error line (`TeamMsgCommand.ERROR_NOT_ON_TEAM`).
    pub fn text(self) -> &'static str {
        match self {
            TeamMsgError::NotOnTeam => "You are not on a team",
            TeamMsgError::NotAPlayer => "Only players can use this command",
        }
    }
}

/// `TeamMsgCommand.sendMessage` (`TeamMsgCommand`): the sender and
/// every player on the sender's team receive the team line; the sender gets
/// `chat.type.team.sent`, teammates `chat.type.team.text`. Returns the number
/// of receivers.
pub fn team_message(server: &Server, sender: i32, message: &str) -> Result<usize, TeamMsgError> {
    let sp = server.players.players.get(&sender).ok_or(TeamMsgError::NotAPlayer)?;
    let (team_name, team) = server
        .players.scoreboard
        .team_of(&sp.identity.name)
        .ok_or(TeamMsgError::NotOnTeam)?;
    let message = sanitize(message);
    let target = team_target(team_name, team.color.and_then(colour_of));
    let sender_display = sender_display(&sp.identity.name, team);
    let content = Text::literal(message.as_ref());
    let mut receivers = 0;
    for (&eid, p) in &server.players.players {
        let on_team = server.players.scoreboard.team_of(&p.identity.name).map(|(name, _)| name) == Some(team_name);
        if eid != sender && !on_team {
            continue;
        }
        let key = if eid == sender { "chat.type.team.sent" } else { "chat.type.team.text" };
        let line = Text::translatable_with(
            key,
            vec![target.clone(), sender_display.clone(), content.clone()],
        );
        p.conn.send(up::SystemChat::ID, &up::SystemChat { content: line, overlay: false });
        receivers += 1;
    }
    tracing::info!("[Team {team_name}] <{}> {message}", sp.identity.name);
    Ok(receivers)
}

/// `team.getFormattedDisplayName().withStyle(SUGGEST_STYLE)`
/// (`TeamMsgCommand, 64`): `[name]` in the team colour, hover
/// `chat.type.team.hover`, click suggests `/teammsg `.
fn team_target(name: &str, colour: Option<TextColor>) -> Text {
    Text {
        content: TextContent::Text(format!("[{name}]")),
        style: Style {
            color: colour,
            hover_event: Some(HoverEvent::ShowText(Box::new(Text::translatable("chat.type.team.hover")))),
            click_event: Some(ClickEvent::SuggestCommand("/teammsg ".into())),
            ..Style::default()
        },
        extra: Vec::new(),
    }
}

/// `PlayerTeam.getFormattedName` (`PlayerTeam`): the team prefix, the name and the
/// suffix, all in the team colour.
fn sender_display(name: &str, team: &ScoreTeam) -> Text {
    let mut line = Line::default();
    line.coded(&team.prefix, TRUSTED);
    line.plain(name);
    line.coded(&team.suffix, TRUSTED);
    let mut root = line.finish();
    root.style.color = team.color.and_then(colour_of);
    root
}

fn colour_of(code: char) -> Option<TextColor> {
    let (name, value) = LEGACY_COLORS[code.to_digit(16)? as usize];
    Some(TextColor::Named(name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_target_is_bracketed_and_suggests_teammsg() {
        let t = team_target("red", colour_of('c'));
        assert!(matches!(&t.content, TextContent::Text(s) if s == "[red]"));
        assert_eq!(t.style.color, TextColor::named("red"));
        assert_eq!(t.style.click_event, Some(ClickEvent::SuggestCommand("/teammsg ".into())));
    }

    #[test]
    fn section_signs_are_stripped_from_chat_text() {
        assert_eq!(sanitize("a§cb"), "acb");
        assert!(matches!(sanitize("plain"), Cow::Borrowed(_)));
    }
}
