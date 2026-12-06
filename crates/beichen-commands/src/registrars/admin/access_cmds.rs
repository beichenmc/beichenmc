//! `/ban`, `/ban-ip`, `/banlist`, `/pardon`, `/pardon-ip`, `/whitelist` — vanilla
//! `BanPlayerCommands`, `BanIpCommands`, `BanListCommands`,
//! `PardonCommand`, `PardonIpCommand`, `WhitelistCommand`.
//!
//! The stores are `beichen_net::access::AccessControl` (the vanilla JSON files);
//! the login gate that reads them is `run_login`. Targets must be online players:
//! vanilla also accepts offline names through the user cache, which the port does
//! not have.

use std::net::IpAddr;

use mc_protocol::text::Text;

use crate::{lang_msg, player_cmds, ArgumentKind, CommandCtx, Dispatcher, NodeKind};

/// `Commands.LEVEL_GAMEMASTERS` (BanPlayerCommands, WhitelistCommand).
const OP: u8 = 3;

fn arg(name: &str, arg: ArgumentKind) -> NodeKind {
    NodeKind::Argument { name: name.into(), arg }
}

fn literal(name: &str) -> NodeKind {
    NodeKind::Literal(name.into())
}

/// Register the ban, ban-ip, banlist, pardon, pardon-ip and whitelist trees.
pub fn register(d: &mut Dispatcher) {
    // `BanPlayerCommands.register`: ban <targets> [reason].
    let ban = d.literal("ban");
    d.require(ban, OP);
    let ban_t = d.child(ban, arg("targets", ArgumentKind::GameProfile), OP);
    d.on(ban_t, OP, |ctx| ban_cmd(ctx, None));
    let ban_r = d.child(ban_t, arg("reason", ArgumentKind::Message), OP);
    d.on(ban_r, OP, |ctx| {
        let reason = ctx.parsed.args[1].clone();
        ban_cmd(ctx, Some(&reason))
    });

    // `BanIpCommands.register`: ban-ip <target> [reason].
    let ban_ip = d.literal("ban-ip");
    d.require(ban_ip, OP);
    let ban_ip_t = d.child(ban_ip, arg("target", ArgumentKind::Word), OP);
    d.on(ban_ip_t, OP, |ctx| ban_ip_cmd(ctx, None));
    let ban_ip_r = d.child(ban_ip_t, arg("reason", ArgumentKind::Message), OP);
    d.on(ban_ip_r, OP, |ctx| {
        let reason = ctx.parsed.args[1].clone();
        ban_ip_cmd(ctx, Some(&reason))
    });

    // `BanListCommands.register`: banlist [players|ips].
    let banlist = d.literal("banlist");
    d.require(banlist, OP);
    d.on(banlist, OP, |ctx| banlist_cmd(ctx, Scope::Both));
    let bl_players = d.child(banlist, literal("players"), OP);
    d.on(bl_players, OP, |ctx| banlist_cmd(ctx, Scope::Players));
    let bl_ips = d.child(banlist, literal("ips"), OP);
    d.on(bl_ips, OP, |ctx| banlist_cmd(ctx, Scope::Ips));

    // `PardonCommand.register`: pardon <targets>.
    let pardon = d.literal("pardon");
    d.require(pardon, OP);
    let pardon_t = d.child(pardon, arg("targets", ArgumentKind::GameProfile), OP);
    // `GameProfileArgument` asks the server (`GameProfileArgument`).
    d.ask_server(pardon_t);
    d.on(pardon_t, OP, pardon_cmd);

    // `PardonIpCommand.register`: pardon-ip <target>.
    let pardon_ip = d.literal("pardon-ip");
    d.require(pardon_ip, OP);
    let pardon_ip_t = d.child(pardon_ip, arg("target", ArgumentKind::Word), OP);
    // `PardonIpCommand` suggests the banned addresses (`PardonIpCommand`).
    d.ask_server(pardon_ip_t);
    d.suggests(pardon_ip_t, crate::suggest::Values::BannedIps);
    d.on(pardon_ip_t, OP, pardon_ip_cmd);

    // `WhitelistCommand.register`: on | off | list | add | remove | reload.
    let wl = d.literal("whitelist");
    d.require(wl, OP);
    let wl_on = d.child(wl, literal("on"), OP);
    d.on(wl_on, OP, whitelist_on);
    let wl_off = d.child(wl, literal("off"), OP);
    d.on(wl_off, OP, whitelist_off);
    let wl_list = d.child(wl, literal("list"), OP);
    d.on(wl_list, OP, whitelist_list);
    let wl_add = d.child(wl, literal("add"), OP);
    let wl_add_t = d.child(wl_add, arg("targets", ArgumentKind::GameProfile), OP);
    d.ask_server(wl_add_t);
    d.on(wl_add_t, OP, whitelist_add);
    let wl_remove = d.child(wl, literal("remove"), OP);
    let wl_remove_t = d.child(wl_remove, arg("targets", ArgumentKind::GameProfile), OP);
    d.ask_server(wl_remove_t);
    d.on(wl_remove_t, OP, whitelist_remove);
    let wl_reload = d.child(wl, literal("reload"), OP);
    d.on(wl_reload, OP, whitelist_reload);
}

fn ban_reason(reason: Option<&str>) -> String {
    match reason {
        Some(r) if !r.is_empty() => r.to_string(),
        _ => beichen_net::access::DEFAULT_BAN_REASON.to_string(),
    }
}

/// The online player behind `name` as `(eid, uuid, name, ip)`.
fn online(ctx: &CommandCtx, name: &str) -> Result<(i32, String, String, IpAddr), String> {
    let eid = ctx
        .server
        .find_player(name)
        .ok_or_else(|| lang_msg("argument.player.unknown", &[]))?;
    let p = ctx.server.players().players.get(&eid).ok_or_else(|| lang_msg("argument.player.unknown", &[]))?;
    Ok((eid, p.identity.uuid.to_string(), p.identity.name.clone(), p.identity.address.ip()))
}

/// `GameProfileArgument`'s plain-name branch (`GameProfileArgument`):
/// the name resolves through `services().nameToIdCache()` — the online player,
/// or an offline profile from `usercache.json`. A name the cache never saw is
/// `ERROR_UNKNOWN_PLAYER`.
fn profile(ctx: &CommandCtx, name: &str) -> Result<(String, String), String> {
    if let Some(eid) = ctx.server.find_player(name) {
        if let Some(p) = ctx.server.players().players.get(&eid) {
            return Ok((p.identity.uuid.to_string(), p.identity.name.clone()));
        }
    }
    ctx.server
        .core().usercache
        .get_by_name(name)
        .map(|(uuid, name)| (uuid.to_string(), name))
        .ok_or_else(|| lang_msg("argument.player.unknown", &[]))
}

/// `GameProfileArgument.getGameProfiles` (`GameProfileArgument`, `SelectorResult.getNames`): a selector
/// gives the players it resolves to, and none is `argument.entity.notfound.player` (`NO_PLAYERS_FOUND`). Any other token is
/// one profile, as `profile` resolves it.
fn game_profiles(ctx: &CommandCtx, raw: &str) -> Result<Vec<(String, String)>, String> {
    if !crate::selectors::EntitySelector::is_selector(raw) {
        return Ok(vec![profile(ctx, raw)?]);
    }
    let players: Vec<(String, String)> = crate::selectors::EntitySelector::parse(raw)?
        .resolve(ctx)?
        .into_iter()
        .filter_map(|m| ctx.server.players().players.get(&m.id).map(|p| (p.identity.uuid.to_string(), p.identity.name.clone())))
        .collect();
    if players.is_empty() {
        return Err(lang_msg("argument.entity.notfound.player", &[]));
    }
    Ok(players)
}

/// Disconnect one online player with `reason` and drop it from the player list.
fn kick_with(ctx: &mut CommandCtx, eid: i32, reason: &str) {
    use beichen_player::conn::ConnExt;
    let Some((conn, conn_id)) = ctx.server.players().players.get(&eid).map(|p| (p.conn.clone(), p.conn_id)) else {
        return;
    };
    conn.disconnect(reason);
    ctx.server.remove_player(conn_id, eid);
}

/// Online players whose address is `ip`.
fn players_at(ctx: &CommandCtx, ip: IpAddr) -> Vec<(i32, String)> {
    ctx.server
        .players().players
        .iter()
        .filter(|(_, p)| p.identity.address.ip() == ip)
        .map(|(eid, p)| (*eid, p.identity.name.clone()))
        .collect()
}

/// `BanPlayerCommands.banPlayers` (BanPlayerCommands): add the ban, kick the
/// player with the banned message, and report `commands.ban.success`.
fn ban_cmd(ctx: &mut CommandCtx, reason: Option<&str>) -> Result<(), String> {
    let target = ctx.parsed.args[0].clone();
    let (eid, uuid, name, _) = online(ctx, &target)?;
    let reason = ban_reason(reason);
    // `BanPlayerCommands`: the ban source is `source.getTextName()`, the acting entity's plain name.
    let source = crate::message_cmds::sender_display(ctx).to_plain();
    if !ctx.server.access().ban_player(&uuid, &name, &source, &reason) {
        return Err(lang_msg("commands.ban.failed", &[]));
    }
    // `BanPlayerCommands.banPlayers` disconnects with
    // `multiplayer.disconnect.banned` (`BanPlayerCommands`: "You are
    // banned from this server", no reason) — not the login-refusal text.
    kick_with(ctx, eid, &lang_msg("multiplayer.disconnect.banned", &[]));
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.ban.success",
            vec![Text::literal(name), Text::literal(reason)],
        ),
    );
    Ok(())
}

/// `BanIpCommands.banIpOrName` (BanIpCommands): an IP literal, or the
/// address of an online player (who is then kicked along with everyone else on it).
fn ban_ip_cmd(ctx: &mut CommandCtx, reason: Option<&str>) -> Result<(), String> {
    let target = ctx.parsed.args[0].clone();
    let reason = ban_reason(reason);
    // `BanIpCommands`: the ban source is `source.getTextName()`, the acting entity's plain name.
    let source = crate::message_cmds::sender_display(ctx).to_plain();
    let (ip, named) = match target.parse::<IpAddr>() {
        Ok(ip) => (ip, None),
        Err(_) => {
            let (_, _, name, ip) = online(ctx, &target).map_err(|_| lang_msg("commands.banip.invalid", &[]))?;
            (ip, Some(name))
        }
    };
    let ip_text = ip.to_string();
    if !ctx.server.access().ban_ip(&ip_text, &source, &reason) {
        return Err(lang_msg("commands.banip.failed", &[]));
    }
    let affected = players_at(ctx, ip);
    // `BanIpCommands.banIp` kicks with `multiplayer.disconnect.ip_banned`
    // (`BanIpCommands`: "You have been IP banned from this server").
    let kick_msg = lang_msg("multiplayer.disconnect.ip_banned", &[]);
    for (eid, _) in &affected {
        kick_with(ctx, *eid, &kick_msg);
    }
    if named.is_some() {
        let names = affected.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(", ");
        player_cmds::send_success(
            ctx,
            Text::translatable_with(
                "commands.banip.info",
                vec![Text::literal(affected.len().to_string()), Text::literal(names)],
            ),
        );
    }
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.banip.success",
            vec![Text::literal(ip_text), Text::literal(reason)],
        ),
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum Scope {
    Both,
    Players,
    Ips,
}

/// `BanListCommands.listBans` (BanListCommands): a count header, then one
/// line per ban, or `commands.banlist.none` when there are none.
fn banlist_cmd(ctx: &mut CommandCtx, scope: Scope) -> Result<(), String> {
    let access = ctx.server.access();
    let mut lines: Vec<String> = Vec::new();
    if matches!(scope, Scope::Both | Scope::Players) {
        for b in access.banned_players() {
            let who = if b.source.is_empty() { "(Unknown)".to_string() } else { b.source.clone() };
            lines.push(lang_msg(
                "commands.banlist.entry",
                &[&b.name, &who, &ban_reason(Some(&b.reason))],
            ));
        }
    }
    if matches!(scope, Scope::Both | Scope::Ips) {
        for b in access.banned_ips() {
            let who = if b.source.is_empty() { "(Unknown)".to_string() } else { b.source.clone() };
            lines.push(lang_msg(
                "commands.banlist.entry",
                &[&b.ip, &who, &ban_reason(Some(&b.reason))],
            ));
        }
    }
    if lines.is_empty() {
        player_cmds::send_success(ctx, Text::translatable("commands.banlist.none"));
        return Ok(());
    }
    player_cmds::send_success(
        ctx,
        Text::translatable_with(
            "commands.banlist.list",
            vec![Text::literal(lines.len().to_string())],
        ),
    );
    for line in lines {
        player_cmds::send_success(ctx, Text::literal(line));
    }
    Ok(())
}

/// `PardonCommand.pardonPlayers`: lift the player ban by name.
fn pardon_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let name = ctx.parsed.args[0].clone();
    if !ctx.server.access().pardon_player(&name) {
        return Err(lang_msg("commands.pardon.failed", &[]));
    }
    player_cmds::send_success(ctx, Text::translatable_with("commands.pardon.success", vec![Text::literal(name)]));
    Ok(())
}

/// `PardonIpCommand.pardonIp`: lift an IP ban.
fn pardon_ip_cmd(ctx: &mut CommandCtx) -> Result<(), String> {
    let raw = ctx.parsed.args[0].clone();
    let ip = raw.parse::<IpAddr>().map_err(|_| lang_msg("commands.pardonip.invalid", &[]))?;
    let ip_text = ip.to_string();
    if !ctx.server.access().pardon_ip(&ip_text) {
        return Err(lang_msg("commands.pardonip.failed", &[]));
    }
    player_cmds::send_success(ctx, Text::translatable_with("commands.pardonip.success", vec![Text::literal(ip_text)]));
    Ok(())
}

/// `MinecraftServer.kickUnlistedPlayers` (`MinecraftServer`):
/// only with `enforce-whitelist` AND the whitelist on, every online player that
/// `PlayerList.isWhiteListed` refuses (`PlayerList`: listed, or an
/// op) is disconnected with `multiplayer.disconnect.not_whitelisted`.
pub(crate) fn kick_unlisted_players(ctx: &mut CommandCtx) {
    if !ctx.server.core().config.enforce_whitelist {
        return;
    }
    let access = ctx.server.access();
    if !access.whitelist_enabled() {
        return;
    }
    let unlisted: Vec<i32> = ctx
        .server
        .players().players
        .iter()
        .filter(|(_, p)| {
            let is_op = ctx.server.core().ops.level_of(&p.identity.uuid, &p.identity.name) > 0;
            // Same identity rule as the login gate (`access::same_white`): UUID, never a name beside it.
            let listed = access.is_whitelisted(&p.identity.uuid.to_string(), &p.identity.name);
            !is_op && !listed
        })
        .map(|(eid, _)| *eid)
        .collect();
    for eid in unlisted {
        kick_with(ctx, eid, &lang_msg("multiplayer.disconnect.not_whitelisted", &[]));
    }
}

/// `WhitelistCommand.enableWhitelist` (`WhitelistCommand`): set
/// `white-list` and sweep (`kickUnlistedPlayers`). The flag is persisted into
/// `server.properties` by the access store (`set_whitelist_enabled`), which
/// replaces vanilla's `setUsingWhitelist` write.
fn whitelist_on(ctx: &mut CommandCtx) -> Result<(), String> {
    let access = ctx.server.access();
    if access.whitelist_enabled() {
        return Err(lang_msg("commands.whitelist.alreadyOn", &[]));
    }
    access.set_whitelist_enabled(true);
    // The store also writes `white-list=true` into `server.properties`; the
    // port keeps the runtime flag on the store and mirrors it into the config.
    ctx.server.core_mut().config.white_list = true;
    player_cmds::send_success(ctx, Text::translatable("commands.whitelist.enabled"));
    kick_unlisted_players(ctx);
    // `return 1` (`WhitelistCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

fn whitelist_off(ctx: &mut CommandCtx) -> Result<(), String> {
    let access = ctx.server.access();
    if !access.whitelist_enabled() {
        return Err(lang_msg("commands.whitelist.alreadyOff", &[]));
    }
    access.set_whitelist_enabled(false);
    ctx.server.core_mut().config.white_list = false;
    player_cmds::send_success(ctx, Text::translatable("commands.whitelist.disabled"));
    // `return 1` (`WhitelistCommand`).
    ctx.result = Some((true, 1));
    Ok(())
}

fn whitelist_list(ctx: &mut CommandCtx) -> Result<(), String> {
    let names: Vec<String> = ctx.server.access().whitelist().into_iter().map(|w| w.name).collect();
    // `showList` answers `sendSuccess(..., false)` and returns the list length
    // (`WhitelistCommand`).
    let message = if names.is_empty() {
        Text::translatable("commands.whitelist.none")
    } else {
        Text::translatable_with(
            "commands.whitelist.list",
            vec![Text::literal(names.len().to_string()), Text::literal(names.join(", "))],
        )
    };
    player_cmds::send_feedback(ctx, message);
    ctx.result = Some((true, names.len() as i32));
    Ok(())
}

fn whitelist_add(ctx: &mut CommandCtx) -> Result<(), String> {
    // `WhitelistCommand.addPlayers` (`WhitelistCommand`): every target not yet listed is added with its own
    // success line; when none is new, the reply is `commands.whitelist.add.failed`.
    let target = ctx.parsed.args[0].clone();
    let mut added: i32 = 0;
    for (uuid, name) in game_profiles(ctx, &target)? {
        if ctx.server.access().whitelist_add(&uuid, &name) {
            player_cmds::send_success(ctx, Text::translatable_with("commands.whitelist.add.success", vec![Text::literal(name)]));
            added += 1;
        }
    }
    if added == 0 {
        return Err(lang_msg("commands.whitelist.add.failed", &[]));
    }
    ctx.result = Some((true, added));
    Ok(())
}

fn whitelist_remove(ctx: &mut CommandCtx) -> Result<(), String> {
    // `WhitelistCommand.removePlayers` (`WhitelistCommand`): every listed target is removed with its own
    // success line, none removed is `commands.whitelist.remove.failed`, and the unlisted players are swept after
    // (`WhitelistCommand`).
    let target = ctx.parsed.args[0].clone();
    let mut removed: i32 = 0;
    for (uuid, name) in game_profiles(ctx, &target)? {
        if ctx.server.access().whitelist_remove(&uuid, &name) {
            player_cmds::send_success(ctx, Text::translatable_with("commands.whitelist.remove.success", vec![Text::literal(name)]));
            removed += 1;
        }
    }
    if removed == 0 {
        return Err(lang_msg("commands.whitelist.remove.failed", &[]));
    }
    kick_unlisted_players(ctx);
    ctx.result = Some((true, removed));
    Ok(())
}

fn whitelist_reload(ctx: &mut CommandCtx) -> Result<(), String> {
    ctx.server.access().reload_whitelist();
    player_cmds::send_success(ctx, Text::translatable("commands.whitelist.reloaded"));
    // `WhitelistCommand.reload` sweeps too (`WhitelistCommand`) and returns 1.
    kick_unlisted_players(ctx);
    ctx.result = Some((true, 1));
    Ok(())
}
