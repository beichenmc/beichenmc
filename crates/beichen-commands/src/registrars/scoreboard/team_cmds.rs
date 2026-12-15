//! `/team` — vanilla `TeamCommand`. Every subcommand (`list`, `add`, `remove`,
//! `empty`, `join`, `leave`, `modify …`) with the model in `crate::scoreboard` (`ScoreTeam` is
//! `PlayerTeam`) and the `SetPlayerTeam` broadcasts of `ServerScoreboard`.
//!
//! Refusal messages come from the vanilla `SimpleCommandExceptionType`s (`TeamCommand`):
//! a duplicate team, an already-empty team, and each `modify` field that would not change.

use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::text::Text;

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};
use crate::response::{ElementType, ResponseTracker};
use beichen_state::scoreboard::{self as board, ScoreTeam};

/// `Commands.LEVEL_GAMEMASTERS` (`TeamCommand`).
const OP: u8 = 2;

fn tr(key: &str, args: Vec<Text>) -> Text {
    Text::translatable_with(key, args)
}

fn lit(s: impl Into<String>) -> Text {
    Text::literal(s)
}

fn int(v: usize) -> Text {
    Text::literal(v.to_string())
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

/// `CommandSourceStack.sendSuccess`: `broadcast` also reaches the operators
/// (`player_cmds::send_success`).
fn feedback(ctx: &mut CommandCtx, message: Text, broadcast: bool) {
    if broadcast {
        player_cmds::send_success(ctx, message);
    } else {
        player_cmds::send_feedback(ctx, message);
    }
}

/// `ComponentArgument.textComponent`: an SNBT value or a bare literal, like `/scoreboard`'s
/// component argument.
fn component(raw: &str) -> Result<Text, String> {
    match mc_nbt::snbt::parse(raw) {
        Ok(tag) => Text::from_nbt(&tag).map_err(|_| lang_msg("argument.component.invalid", &[raw])),
        Err(_) => Ok(lit(raw)),
    }
}

/// `TeamArgument.getTeam` (`TeamArgument`): `team.notFound` when the name is free.
fn team_at(ctx: &CommandCtx, at: usize) -> Result<String, String> {
    let name = ctx.parsed.args[at].clone();
    if ctx.server.players().scoreboard.team(&name).is_none() {
        return Err(lang_msg("team.notFound", &[&name]));
    }
    Ok(name)
}

/// The formatted display name of a team (`PlayerTeam.getFormattedDisplayName`).
fn formatted(ctx: &CommandCtx, name: &str) -> Text {
    ctx.server
        .players().scoreboard
        .team(name)
        .map(ScoreTeam::formatted_display_name)
        .unwrap_or_else(|| lit(name))
}

/// `TeamCommand.getFirstMemberName` (`TeamCommand`): the first member as the
/// server names it — a player's name, an entity's UUID (`Entity.getFeedbackDisplayName`).
fn first_member(ctx: &CommandCtx, name: &str) -> Text {
    let _ = ctx;
    lit(name)
}

/// `PlayerTeam.formatNameForTeam` (`PlayerTeam`): the member's name between its team's prefix and suffix.
fn member_in_team(ctx: &CommandCtx, name: &str, team: &str) -> Text {
    let (prefix, suffix) = ctx.server.players().scoreboard.team(team).map(|t| (t.prefix.clone(), t.suffix.clone())).unwrap_or_default();
    lit(format!("{prefix}{name}{suffix}"))
}

// ---------------------------------------------------------------------------
// handlers
// ---------------------------------------------------------------------------

/// `TeamCommand.listTeams` (`TeamCommand`).
fn list_teams(ctx: &mut CommandCtx) -> Result<(), String> {
    let names = ctx.server.players().scoreboard.team_names();
    let message = if names.is_empty() {
        tr("commands.team.list.teams.empty", vec![])
    } else {
        let items: Vec<Text> = names.iter().map(|n| formatted(ctx, n)).collect();
        tr("commands.team.list.teams.success", vec![int(names.len()), join(items)])
    };
    feedback(ctx, message, false);
    ctx.result = Some((true, names.len() as i32));
    Ok(())
}

/// `TeamCommand.listMembers` (`TeamCommand`).
fn list_members(ctx: &mut CommandCtx) -> Result<(), String> {
    let team = team_at(ctx, 0)?;
    let members = ctx.server.players().scoreboard.team_members(&team);
    let shown = formatted(ctx, &team);
    let message = if members.is_empty() {
        tr("commands.team.list.members.empty", vec![shown])
    } else {
        let items: Vec<Text> = members.iter().map(|m| lit(m.clone())).collect();
        tr("commands.team.list.members.success", vec![shown, int(members.len()), join(items)])
    };
    feedback(ctx, message, false);
    ctx.result = Some((true, members.len() as i32));
    Ok(())
}

/// `TeamCommand.createTeam` (`TeamCommand`): `commands.team.add.duplicate` on an
/// existing name; the default display name is the team name.
fn create_team(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    let display = match ctx.parsed.args.get(1).cloned() {
        Some(raw) => Some(component(&raw)?),
        None => None,
    };
    if ctx.server.players().scoreboard.team(&name).is_some() {
        return Err(lang_msg("commands.team.add.duplicate", &[]));
    }
    // `/team add` creates a saved team: `addPlayerTeam` → `onTeamAdded` (`Scoreboard`).
    ctx.server.players_mut().scoreboard.add_team(&name, true);
    if let Some(display) = display {
        if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&name) {
            t.display_name = display;
        }
    }
    board::team_added(ctx.server.players_mut(), &name);
    let count = ctx.server.players().scoreboard.team_names().len();
    feedback(ctx, tr("commands.team.add.success", vec![formatted(ctx, &name)]), true);
    // `return scoreboard.getPlayerTeams().size()` (`TeamCommand`).
    ctx.result = Some((true, count as i32));
    Ok(())
}

/// `TeamCommand.deleteTeam` (`TeamCommand`): the reply is the removal message and the
/// command returns the number of teams **left** (`return scoreboard.getPlayerTeams().size()`).
fn delete_team(ctx: &mut CommandCtx) -> Result<(), String> {
    let team = team_at(ctx, 0)?;
    let shown = formatted(ctx, &team);
    ctx.server.players_mut().scoreboard.remove_team(&team);
    board::team_removed(ctx.server.players_mut(), &team);
    let count = ctx.server.players().scoreboard.team_names().len();
    feedback(ctx, tr("commands.team.remove.success", vec![shown]), true);
    ctx.result = Some((true, count as i32));
    Ok(())
}

/// `TeamCommand.emptyTeam` (`TeamCommand`).
fn empty_team(ctx: &mut CommandCtx) -> Result<(), String> {
    let team = team_at(ctx, 0)?;
    let members = ctx.server.players().scoreboard.team_members(&team);
    if members.is_empty() {
        return Err(lang_msg("commands.team.empty.unchanged", &[]));
    }
    for member in &members {
        ctx.server.players_mut().scoreboard.remove_member(member);
        board::team_player_left(ctx.server.players_mut(), &team, member);
    }
    let message = tr("commands.team.empty.success", vec![int(members.len()), formatted(ctx, &team)]);
    feedback(ctx, message, true);
    ctx.result = Some((true, members.len() as i32));
    Ok(())
}

/// `TeamCommand.joinTeam` (`TeamCommand`): an entry already on another team leaves
/// it first (`Scoreboard.addPlayerToTeam`).
fn join_team(ctx: &mut CommandCtx) -> Result<(), String> {
    let team = team_at(ctx, 0)?;
    let raw = match ctx.parsed.args.get(1).cloned() {
        Some(raw) => raw,
        None => {
            // `Collections.singleton(source.getEntityOrException())`: the executor itself.
            match ctx.player.and_then(|eid| ctx.server.players().players.get(&eid)).map(|p| p.identity.name.clone()) {
                Some(name) => name,
                None => return Err(lang_msg("permissions.requires.player", &[])),
            }
        }
    };
    // `ScoreHolderArgument.getNamesWithDefaultWildcard`: `*` is every tracked holder.
    let entries = holders_of(ctx, &raw)?;
    let mut response = ResponseTracker::new();
    for (i, entry) in entries.iter().enumerate() {
        // The entry leaves whatever team it was on (`Scoreboard`).
        if let Some(previous) = ctx.server.players_mut().scoreboard.remove_member(entry) {
            board::team_player_left(ctx.server.players_mut(), &previous, entry);
        }
        ctx.server.players_mut().scoreboard.add_member(entry, &team);
        board::team_player_joined(ctx.server.players_mut(), &team, entry);
        // `addPlayerToTeam` returns `team.getPlayers().add(player)` (`Scoreboard`), which is
        // true here: the entry has just left its team above, so it always counts.
        response.track(i, 1);
    }
    let total = response.total_value();
    // `RESPONSE_JOIN` (`TeamCommand`), NON_ZERO (`CommandResponseTracker`).
    let message = response.dispatch(
        ElementType::NonZero,
        |&i, _| tr("commands.team.join.success.single", vec![member_in_team(ctx, &entries[i], &team), formatted(ctx, &team)]),
        |count, _| tr("commands.team.join.success.multiple", vec![int(count), formatted(ctx, &team)]),
    );
    feedback(ctx, message, true);
    ctx.result = Some((true, total));
    Ok(())
}

/// `TeamCommand.leaveTeam` (`TeamCommand`): every entry leaves its team.
fn leave_team(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let entries = holders_of(ctx, &raw)?;
    let mut response = ResponseTracker::new();
    for (i, entry) in entries.iter().enumerate() {
        // `Scoreboard.removePlayerFromTeam` is true only for an entry that was on a team (`Scoreboard`).
        let left = ctx.server.players_mut().scoreboard.remove_member(entry);
        response.track(i, i32::from(left.is_some()));
        if let Some(team) = left {
            board::team_player_left(ctx.server.players_mut(), &team, entry);
        }
    }
    let total = response.total_value();
    // `RESPONSE_LEAVE` (`TeamCommand`), NON_ZERO: entries that were on no team are not named or counted.
    let message = response.dispatch(
        ElementType::NonZero,
        |&i, _| tr("commands.team.leave.success.single", vec![first_member(ctx, &entries[i])]),
        |count, _| tr("commands.team.leave.success.multiple", vec![int(count)]),
    );
    feedback(ctx, message, true);
    ctx.result = Some((true, total));
    Ok(())
}

/// `ScoreHolderArgument.getNamesWithDefaultWildcard` (`ScoreHolderArgument`): a
/// selector's resolved holders (players by name, entities by UUID), `*` = every tracked holder,
/// a bare word = itself.
fn holders_of(ctx: &mut CommandCtx, raw: &str) -> Result<Vec<String>, String> {
    if raw == "*" {
        let names = ctx.server.players().scoreboard.tracked_holders();
        if names.is_empty() {
            return Err(lang_msg("argument.scoreHolder.empty", &[]));
        }
        return Ok(names);
    }
    if raw.starts_with('@') {
        return crate::scoreboard_cmds::holder_keys(ctx, raw);
    }
    Ok(vec![raw.to_string()])
}

/// `TeamCommand.setDisplayName` (`TeamCommand`).
fn set_display_name(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    let display = component(&ctx.parsed.args[1].clone())?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.display_name == display) {
        return Err(lang_msg("commands.team.option.name.unchanged", &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.display_name = display;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    feedback(ctx, tr("commands.team.option.name.success", vec![formatted(ctx, &team)]), true);
    Ok(())
}

/// `TeamCommand.setColor` (`TeamCommand`) and `clearColor` (`TeamCommand`).
fn set_color(ctx: &mut CommandCtx, clear: bool) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    let current = ctx.server.players().scoreboard.team(&team).and_then(|t| t.color);
    if clear {
        if current.is_none() {
            return Err(lang_msg("commands.team.option.color.unchanged", &[]));
        }
        if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
            t.color = None;
        }
        board::team_changed(ctx.server.players_mut(), &team);
        feedback(ctx, tr("commands.team.option.color.clear.success", vec![formatted(ctx, &team)]), true);
        return Ok(());
    }
    let name = ctx.parsed.args[1].clone();
    let Some(idx) = board::TEAM_COLOR_NAMES.iter().position(|c| *c == name.as_str()) else {
        // `ColorArgument` raises `argument.color.invalid` while the color is read: a parse error at the end of the token.
        return Err(crate::parse_error(ctx, ctx.arg_start(1) + name.len(), "argument.color.invalid", &[&name]));
    };
    let code = char::from_digit(idx as u32, 16).expect("0..16 is a hex digit");
    if current == Some(code) {
        return Err(lang_msg("commands.team.option.color.unchanged", &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.color = Some(code);
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let message = tr(
        "commands.team.option.color.success",
        vec![formatted(ctx, &team), lit(board::TEAM_COLOR_NAMES[idx])],
    );
    feedback(ctx, message, true);
    Ok(())
}

/// `TeamCommand.setFriendlyFire` (`TeamCommand`).
fn set_friendly_fire(ctx: &mut CommandCtx, allowed: bool) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.friendly_fire == allowed) {
        let key = if allowed {
            "commands.team.option.friendlyfire.alreadyEnabled"
        } else {
            "commands.team.option.friendlyfire.alreadyDisabled"
        };
        return Err(lang_msg(key, &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.friendly_fire = allowed;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let key = if allowed {
        "commands.team.option.friendlyfire.enabled"
    } else {
        "commands.team.option.friendlyfire.disabled"
    };
    feedback(ctx, tr(key, vec![formatted(ctx, &team)]), true);
    Ok(())
}

/// `TeamCommand.setFriendlySight` (`TeamCommand`).
fn set_see_friendly_invisibles(ctx: &mut CommandCtx, allowed: bool) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.see_friendly_invisibles == allowed) {
        let key = if allowed {
            "commands.team.option.seeFriendlyInvisibles.alreadyEnabled"
        } else {
            "commands.team.option.seeFriendlyInvisibles.alreadyDisabled"
        };
        return Err(lang_msg(key, &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.see_friendly_invisibles = allowed;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let key = if allowed {
        "commands.team.option.seeFriendlyInvisibles.enabled"
    } else {
        "commands.team.option.seeFriendlyInvisibles.disabled"
    };
    feedback(ctx, tr(key, vec![formatted(ctx, &team)]), true);
    Ok(())
}

/// `TeamCommand.setNameTagVisibility` (`TeamCommand`).
fn set_nametag_visibility(ctx: &mut CommandCtx, v: cbui::TeamVisibility) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.nametag_visibility == v) {
        return Err(lang_msg("commands.team.option.nametagVisibility.unchanged", &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.nametag_visibility = v;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let message = tr(
        "commands.team.option.nametagVisibility.success",
        vec![formatted(ctx, &team), visibility_display(v)],
    );
    feedback(ctx, message, true);
    Ok(())
}

/// `TeamCommand.setDeathMessageVisibility` (`TeamCommand`).
fn set_death_message_visibility(ctx: &mut CommandCtx, v: cbui::TeamVisibility) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.death_message_visibility == v) {
        return Err(lang_msg("commands.team.option.deathMessageVisibility.unchanged", &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.death_message_visibility = v;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let message = tr(
        "commands.team.option.deathMessageVisibility.success",
        vec![formatted(ctx, &team), visibility_display(v)],
    );
    feedback(ctx, message, true);
    Ok(())
}

/// `TeamCommand.setCollision` (`TeamCommand`).
fn set_collision(ctx: &mut CommandCtx, rule: cbui::TeamCollisionRule) -> Result<(), String> {
    ctx.result = Some((true, 0));
    let team = team_at(ctx, 0)?;
    if ctx.server.players().scoreboard.team(&team).is_some_and(|t| t.collision_rule == rule) {
        return Err(lang_msg("commands.team.option.collisionRule.unchanged", &[]));
    }
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.collision_rule = rule;
    }
    board::team_changed(ctx.server.players_mut(), &team);
    let message = tr(
        "commands.team.option.collisionRule.success",
        vec![formatted(ctx, &team), collision_display(rule)],
    );
    feedback(ctx, message, true);
    Ok(())
}

/// `Team.Visibility.getDisplayName` (`Team`): `team.visibility.<name>`.
fn visibility_display(v: cbui::TeamVisibility) -> Text {
    tr(&format!("team.visibility.{}", board::visibility_name(v)), vec![])
}

/// `Team.CollisionRule.getDisplayName` (`Team`): `team.collision.<name>`.
fn collision_display(r: cbui::TeamCollisionRule) -> Text {
    tr(&format!("team.collision.{}", board::collision_name(r)), vec![])
}

/// `TeamCommand.setPrefix` (`TeamCommand`): a literal component, the source's line only (`false`).
fn set_prefix(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let team = team_at(ctx, 0)?;
    let prefix = component(&ctx.parsed.args[1].clone())?;
    let plain = prefix.to_plain();
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.prefix = plain;
        t.prefix_text = Some(prefix.clone());
    }
    board::team_changed(ctx.server.players_mut(), &team);
    feedback(ctx, tr("commands.team.option.prefix.success", vec![prefix]), false);
    Ok(())
}

/// `TeamCommand.setSuffix` (`TeamCommand`).
fn set_suffix(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.result = Some((true, 1));
    let team = team_at(ctx, 0)?;
    let suffix = component(&ctx.parsed.args[1].clone())?;
    let plain = suffix.to_plain();
    if let Some(t) = ctx.server.players_mut().scoreboard.team_mut(&team) {
        t.suffix = plain;
        t.suffix_text = Some(suffix.clone());
    }
    board::team_changed(ctx.server.players_mut(), &team);
    feedback(ctx, tr("commands.team.option.suffix.success", vec![suffix]), false);
    Ok(())
}

// ---------------------------------------------------------------------------
// tree
// ---------------------------------------------------------------------------

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register `/team` (`TeamCommand`).
pub fn register(d: &mut Dispatcher) {
    let root = d.literal("team");
    d.require(root, OP);

    let list = d.child(root, literal("list"), OP);
    d.on(list, OP, list_teams);
    let list_team = d.child(list, arg("team", ArgumentKind::Team), OP);
    d.on(list_team, OP, list_members);

    let add = d.child(root, literal("add"), OP);
    let add_name = d.child(add, arg("team", ArgumentKind::Word), OP);
    d.on(add_name, OP, create_team);
    let add_display = d.child(add_name, arg("displayName", ArgumentKind::Component), OP);
    d.on(add_display, OP, create_team);

    let remove = d.child(root, literal("remove"), OP);
    let remove_team = d.child(remove, arg("team", ArgumentKind::Team), OP);
    d.on(remove_team, OP, delete_team);

    let empty = d.child(root, literal("empty"), OP);
    let empty_team_n = d.child(empty, arg("team", ArgumentKind::Team), OP);
    d.on(empty_team_n, OP, empty_team);

    let join = d.child(root, literal("join"), OP);
    let join_team_n = d.child(join, arg("team", ArgumentKind::Team), OP);
    d.on(join_team_n, OP, join_team);
    let join_members = d.child(join_team_n, arg("members", ArgumentKind::ScoreHolder), OP);
    d.ask_server(join_members);
    d.on(join_members, OP, join_team);

    let leave = d.child(root, literal("leave"), OP);
    let leave_members = d.child(leave, arg("members", ArgumentKind::ScoreHolder), OP);
    d.ask_server(leave_members);
    d.on(leave_members, OP, leave_team);

    let modify = d.child(root, literal("modify"), OP);
    let modify_team = d.child(modify, arg("team", ArgumentKind::Team), OP);

    let displayname = d.child(modify_team, literal("displayName"), OP);
    let displayname_v = d.child(displayname, arg("displayName", ArgumentKind::Component), OP);
    d.on(displayname_v, OP, set_display_name);

    let color = d.child(modify_team, literal("color"), OP);
    let color_reset = d.child(color, literal("reset"), OP);
    d.on(color_reset, OP, |ctx| set_color(ctx, true));
    let color_v = d.child(color, arg("value", ArgumentKind::TeamColor), OP);
    d.on(color_v, OP, |ctx| set_color(ctx, false));

    let ff = d.child(modify_team, literal("friendlyFire"), OP);
    let ff_v = d.child(ff, arg("allowed", ArgumentKind::Bool), OP);
    d.on(ff_v, OP, |ctx| set_friendly_fire(ctx, ctx.parsed.args[1] == "true"));

    let sfi = d.child(modify_team, literal("seeFriendlyInvisibles"), OP);
    let sfi_v = d.child(sfi, arg("allowed", ArgumentKind::Bool), OP);
    d.on(sfi_v, OP, |ctx| set_see_friendly_invisibles(ctx, ctx.parsed.args[1] == "true"));

    for (literal_name, setter) in [
        ("nametagVisibility", 0u8),
        ("deathMessageVisibility", 1),
    ] {
        let node = d.child(modify_team, literal(literal_name), OP);
        for (v, name) in [
            (cbui::TeamVisibility::Never, "never"),
            (cbui::TeamVisibility::HideForOtherTeams, "hideForOtherTeams"),
            (cbui::TeamVisibility::HideForOwnTeam, "hideForOwnTeam"),
            (cbui::TeamVisibility::Always, "always"),
        ] {
            let leaf = d.child(node, literal(name), OP);
            d.on(leaf, OP, move |ctx| {
                if setter == 0 { set_nametag_visibility(ctx, v) } else { set_death_message_visibility(ctx, v) }
            });
        }
    }

    let collision = d.child(modify_team, literal("collisionRule"), OP);
    for (rule, name) in [
        (cbui::TeamCollisionRule::Never, "never"),
        (cbui::TeamCollisionRule::PushOwnTeam, "pushOwnTeam"),
        (cbui::TeamCollisionRule::PushOtherTeams, "pushOtherTeams"),
        (cbui::TeamCollisionRule::Always, "always"),
    ] {
        let leaf = d.child(collision, literal(name), OP);
        d.on(leaf, OP, move |ctx| set_collision(ctx, rule));
    }

    let prefix = d.child(modify_team, literal("prefix"), OP);
    let prefix_v = d.child(prefix, arg("prefix", ArgumentKind::Component), OP);
    d.on(prefix_v, OP, set_prefix);

    let suffix = d.child(modify_team, literal("suffix"), OP);
    let suffix_v = d.child(suffix, arg("suffix", ArgumentKind::Component), OP);
    d.on(suffix_v, OP, set_suffix);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_use_the_vanilla_keys() {
        assert_eq!(visibility_display(cbui::TeamVisibility::HideForOwnTeam).to_plain(), "Hide for own team");
        assert_eq!(collision_display(cbui::TeamCollisionRule::PushOwnTeam).to_plain(), "Push own team");
    }
}
