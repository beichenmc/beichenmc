//! Native proxy, `beichen-auth`, and `beichen-bans` (AdvancedBan 1:1) commands.
//!
//! Works identically for in-game players (gated by LuckPerms permissions) and for the
//! interactive stdin / Pterodactyl console (`CommandSender::console()`).

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use beichen_auth::AuthCmdResult;
use beichen_bans::{
    format_duration_ms, ip_matches_cidr_or_exact, now_millis, BanSyncEvent, PunishmentOutcome,
    PunishmentType,
};
use mc_protocol::item::ProfileProperty;
use uuid::Uuid;

use crate::config::AuthMode;
use crate::crypto::offline_uuid;
use crate::state::{PlayerControl, ProxyState};

pub const PROXY_COMMANDS: &[&str] = &[
    // Core Velocity proxy commands
    "server",
    "hub",
    "lobby",
    "glist",
    "find",
    "send",
    "alert",
    "proxy",
    "skin",
    // 3-in-1 beichen-auth commands
    "changepassword",
    "logout",
    "unregister",
    "premium",
    "cracked",
    "2fa",
    "totp",
    "email",
    "beichenauth",
    "authme",
    "limboauth",
    "fastlogin",
    // AdvancedBan 1:1 moderation commands
    "ban",
    "tempban",
    "ipban",
    "banip",
    "tempipban",
    "mute",
    "tempmute",
    "warn",
    "tempwarn",
    "kick",
    "unban",
    "unipban",
    "unmute",
    "unwarn",
    "check",
    "baninfo",
    "history",
    "warns",
    "banlist",
    "alts",
    "note",
    "notes",
    "delnote",
    "change-reason",
    "changereason",
];

/// Return the hub backend name to switch to when `/hub` or `/lobby` should be
/// handled by the proxy, or `None` when the command must pass through to the
/// current backend (single-backend proxy deployments, or when the player is
/// already on the hub backend so the backend's own `/hub`/`/lobby` can run).
pub fn hub_switch_target(state: &ProxyState, current_server: &str) -> Option<String> {
    let cfg = state.config.read();
    if cfg.servers.backends.len() <= 1 {
        return None;
    }
    let first = cfg
        .servers
        .try_order
        .first()
        .cloned()
        .or_else(|| cfg.servers.backends.keys().next().cloned())?;
    if first.eq_ignore_ascii_case(current_server) {
        return None;
    }
    Some(first)
}

/// Proxy commands to announce in the client's Brigadier command tree for a
/// player connected to `current_server`. Omits `"hub"` and `"lobby"` whenever
/// [`hub_switch_target`] returns `None` so backend `/hub`/`/lobby` definitions
/// (and their tab-completions) are not shadowed.
pub fn announced_proxy_commands(state: &ProxyState, current_server: &str) -> Vec<&'static str> {
    if hub_switch_target(state, current_server).is_some() {
        PROXY_COMMANDS.to_vec()
    } else {
        PROXY_COMMANDS
            .iter()
            .copied()
            .filter(|c| !matches!(*c, "hub" | "lobby"))
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CommandSender<'a> {
    pub uuid: Option<Uuid>,
    pub name: &'a str,
    pub peer_ip: IpAddr,
    pub current_server: Option<&'a str>,
    pub is_console: bool,
}

impl<'a> CommandSender<'a> {
    pub fn player(uuid: Uuid, name: &'a str, peer_ip: IpAddr, current_server: &'a str) -> Self {
        Self {
            uuid: Some(uuid),
            name,
            peer_ip,
            current_server: Some(current_server),
            is_console: false,
        }
    }

    pub fn console() -> Self {
        Self {
            uuid: None,
            name: "Console",
            peer_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            current_server: None,
            is_console: true,
        }
    }
}

#[derive(Debug)]
pub enum CommandOutcome {
    /// Not a proxy command: forward verbatim to the backend.
    PassToBackend,
    /// Handled by proxy; send these system chat lines back to the player (or stdout for console).
    Handled(Vec<String>),
    /// Handled by proxy AND initiate a live server switch!
    SwitchServer { target: String, message: String },
    /// Handled by proxy AND perform an instant zero-disconnect skin refresh!
    RefreshSkin {
        properties: Vec<ProfileProperty>,
        messages: Vec<String>,
    },
    /// Handled by proxy AND disconnect the player (e.g. `/premium`, `/cracked`, `/unregister`).
    Kick { messages: Vec<String>, reason: String },
    /// Handled by proxy AND park player back into Auth Limbo (`/logout`).
    LogoutToLimbo { messages: Vec<String> },
}

fn has_any_perm(state: &ProxyState, sender: &CommandSender<'_>, perms: &[&str]) -> bool {
    if sender.is_console {
        return true;
    }
    let Some(uuid) = sender.uuid else {
        return false;
    };
    // Respect explicit negations (e.g. `-velocity.command.server`) over fallback defaults!
    let mut granted = false;
    for p in perms {
        match state.perms.check_permission(uuid, sender.name, p) {
            Some(false) => return false,
            Some(true) => granted = true,
            None => {}
        }
    }
    granted
}

/// Resolve a target player's `(canonical_name, uuid, last_known_ip)` across online sessions,
/// `beichen-auth` DB, `LuckPerms` username cache, and finally offline UUID fallback.
async fn resolve_target_player(
    state: &ProxyState,
    raw_target: &str,
) -> (String, Uuid, Option<IpAddr>) {
    if let Some(online) = state.find_player(raw_target) {
        return (online.username, online.uuid, Some(online.peer.ip()));
    }
    if state.auth.is_ready()
        && let Ok(Some(acc)) = state.auth.store().get_by_name(raw_target).await
    {
        let ip = acc
            .login_ip
            .as_deref()
            .or_else(|| (!acc.reg_ip.is_empty()).then_some(acc.reg_ip.as_str()))
            .and_then(|s| s.parse::<IpAddr>().ok());
        return (acc.nickname, acc.uuid, ip);
    }
    if let Some(u) = state.perms.lookup_uuid_by_name(raw_target) {
        return (raw_target.to_owned(), u, None);
    }
    (raw_target.to_owned(), offline_uuid(raw_target), None)
}

/// Parse optional `-s` (silent) flag appearing right after the command or right after the target.
fn extract_silent_flag<'a>(args: &[&'a str]) -> (bool, Vec<&'a str>) {
    let mut silent = false;
    let mut out = Vec::with_capacity(args.len());
    for (idx, &tok) in args.iter().enumerate() {
        if (idx == 0 || idx == 1) && tok.eq_ignore_ascii_case("-s") {
            silent = true;
        } else {
            out.push(tok);
        }
    }
    (silent, out)
}

fn is_valid_ip_or_cidr(raw: &str) -> bool {
    let s = raw.trim();
    if s.parse::<IpAddr>().is_ok() {
        return true;
    }
    if let Some((net_s, pref_s)) = s.split_once('/')
        && let (Ok(net), Ok(pref)) = (net_s.trim().parse::<IpAddr>(), pref_s.trim().parse::<u32>())
    {
        return match net {
            IpAddr::V4(_) => pref <= 32,
            IpAddr::V6(_) => pref <= 128,
        };
    }
    false
}

/// Apply live side-effects of a punishment (broadcast, kick target or all matching IPs/CIDRs,
/// notify muted/warned target, publish multi-proxy Redis sync event, and apply `WarnActions` escalation).
fn apply_punishment_side_effects(
    state: &Arc<ProxyState>,
    outcome: &PunishmentOutcome,
    target_ip: Option<IpAddr>,
) {
    if let Some(ref line) = outcome.broadcast_line {
        tracing::info!(
            punishment_id = outcome.punishment.id,
            ptype = %outcome.punishment.punishment_type,
            target = %outcome.punishment.name,
            operator = %outcome.punishment.operator,
            reason = %outcome.punishment.reason,
            "punishment issued"
        );
        state.broadcast_chat(line);
    }

    let mut sync_target_ip: Option<String> = None;
    if let Some(ref kick_msg) = outcome.kick_message {
        if outcome.punishment.punishment_type.is_ip_ban() {
            let pattern = if is_valid_ip_or_cidr(&outcome.punishment.uuid) {
                Some(outcome.punishment.uuid.clone())
            } else {
                target_ip.map(|ip| ip.to_string())
            };
            if let Some(pat) = pattern {
                sync_target_ip = Some(pat.clone());
                for p in state.all_players() {
                    if !state.bans.is_exempt_name(&p.username)
                        && ip_matches_cidr_or_exact(p.peer.ip(), &pat)
                    {
                        let _ = p.control_tx.send(PlayerControl::Kick(kick_msg.clone()));
                    }
                }
            }
        } else if let Some(p) = state.find_player(&outcome.punishment.name) {
            let _ = p.control_tx.send(PlayerControl::Kick(kick_msg.clone()));
        }
    } else if outcome.punishment.punishment_type.is_mute() {
        if let Some(p) = state.find_player(&outcome.punishment.name) {
            let notice = state.bans.format_mute_notice(&outcome.punishment, now_millis());
            let _ = p.control_tx.send(PlayerControl::SendSystemChat(notice));
        }
    } else if outcome.punishment.punishment_type.is_warning()
        && let Some(p) = state.find_player(&outcome.punishment.name)
    {
        let _ = p.control_tx.send(PlayerControl::SendSystemChat(format!(
            "[北辰] Has recibido una advertencia de {}: {} (ID #{})",
            outcome.punishment.operator, outcome.punishment.reason, outcome.punishment.id
        )));
    }

    // Publish multi-proxy live kick/broadcast event over Redis (no-op if `bans.redis-url` unset)
    if state.bans.config().redis_url.is_some()
        && (outcome.kick_message.is_some() || outcome.broadcast_line.is_some())
    {
        let st_pub = Arc::clone(state);
        let ev = BanSyncEvent {
            origin_proxy: state.bans.instance_id().to_owned(),
            target_name: outcome.punishment.name.clone(),
            target_ip: sync_target_ip,
            kick_message: outcome.kick_message.clone(),
            broadcast_line: outcome.broadcast_line.clone(),
        };
        tokio::spawn(async move {
            st_pub.bans.publish_sync_event(ev).await;
        });
    }

    if let Some(ref esc) = outcome.escalated {
        apply_punishment_side_effects(state, esc, target_ip);
    }
}

/// Entrypoint for in-game player commands.
pub async fn try_handle_proxy_command(
    state: &Arc<ProxyState>,
    uuid: Uuid,
    username: &str,
    peer_ip: IpAddr,
    current_server: &str,
    cmd_line: &str,
) -> CommandOutcome {
    let sender = CommandSender::player(uuid, username, peer_ip, current_server);
    execute_command(state, sender, cmd_line).await
}

/// Shared executor for BOTH in-game players and the interactive stdin console.
pub async fn execute_command(
    state: &Arc<ProxyState>,
    sender: CommandSender<'_>,
    cmd_line: &str,
) -> CommandOutcome {
    let raw = execute_command_inner(state, sender, cmd_line).await;
    match raw {
        CommandOutcome::PassToBackend => CommandOutcome::PassToBackend,
        CommandOutcome::Handled(lines) => {
            CommandOutcome::Handled(lines.into_iter().map(|l| state.brand_text(&l)).collect())
        }
        CommandOutcome::SwitchServer { target, message } => CommandOutcome::SwitchServer {
            target,
            message: state.brand_text(&message),
        },
        CommandOutcome::RefreshSkin {
            properties,
            messages,
        } => CommandOutcome::RefreshSkin {
            properties,
            messages: messages.into_iter().map(|l| state.brand_text(&l)).collect(),
        },
        CommandOutcome::Kick { messages, reason } => CommandOutcome::Kick {
            messages: messages.into_iter().map(|l| state.brand_text(&l)).collect(),
            reason: state.brand_text(&reason),
        },
        CommandOutcome::LogoutToLimbo { messages } => CommandOutcome::LogoutToLimbo {
            messages: messages.into_iter().map(|l| state.brand_text(&l)).collect(),
        },
    }
}

async fn execute_command_inner(
    state: &Arc<ProxyState>,
    sender: CommandSender<'_>,
    cmd_line: &str,
) -> CommandOutcome {
    let trimmed = cmd_line.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&root_raw) = parts.first() else {
        return CommandOutcome::PassToBackend;
    };
    // Strip optional namespace prefix (e.g. `advancedban:ban`, `beichen:glist`)
    let root_lower = root_raw.to_ascii_lowercase();
    let root = root_lower.rsplit(':').next().unwrap_or(&root_lower);

    let auth_active = state.auth.mode() != AuthMode::Disabled;
    let bans_active = state.bans.enabled();

    match root {
        // ==================== Core Velocity Proxy Commands ====================
        "server" => {
            if sender.is_console {
                let servers: Vec<String> = state
                    .config
                    .read()
                    .servers
                    .backends
                    .iter()
                    .map(|(k, v)| format!("{k} ({v})"))
                    .collect();
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] Backends: {}",
                    servers.join(", ")
                )]);
            }
            if !has_any_perm(state, &sender, &["velocity.command.server", "beichen.proxy.server"]) {
                return CommandOutcome::Handled(vec!["[北辰] No tienes permiso para /server.".into()]);
            }
            let current_server = sender.current_server.unwrap_or("");
            if parts.len() < 2 {
                let servers: Vec<String> = state
                    .config
                    .read()
                    .servers
                    .backends
                    .keys()
                    .cloned()
                    .collect();
                return CommandOutcome::Handled(vec![
                    format!("[北辰] Servidor actual: {current_server}"),
                    format!("[北辰] Disponibles: {}", servers.join(", ")),
                ]);
            }
            let target = parts[1];
            let resolved_target = state
                .config
                .read()
                .servers
                .backends
                .keys()
                .find(|k| k.eq_ignore_ascii_case(target))
                .cloned();
            let Some(resolved_target) = resolved_target else {
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] El servidor `{target}` no existe."
                )]);
            };
            if resolved_target.eq_ignore_ascii_case(current_server) {
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] Ya estás conectado a `{resolved_target}`."
                )]);
            }
            CommandOutcome::SwitchServer {
                message: format!("[北辰] Conectando a `{resolved_target}`..."),
                target: resolved_target,
            }
        }

        "hub" | "lobby" if !sender.is_console => {
            let current_server = sender.current_server.unwrap_or("");
            let Some(target) = hub_switch_target(state, current_server) else {
                // Single-backend proxy or player is already on the hub backend:
                // forward /hub and /lobby to the backend instead of shadowing it.
                return CommandOutcome::PassToBackend;
            };
            if !has_any_perm(state, &sender, &["beichen.proxy.hub"]) {
                return CommandOutcome::Handled(vec!["[北辰] No tienes permiso para /hub.".into()]);
            }
            CommandOutcome::SwitchServer {
                target: target.clone(),
                message: format!("[北辰] Volviendo a `{target}`..."),
            }
        }

        "glist" => {
            if !has_any_perm(state, &sender, &["velocity.command.glist", "beichen.proxy.glist"]) {
                return CommandOutcome::Handled(vec!["[北辰] No tienes permiso para /glist.".into()]);
            }
            let all = state.all_players();
            let servers: Vec<String> = state
                .config
                .read()
                .servers
                .backends
                .keys()
                .cloned()
                .collect();
            let mut lines = vec![format!("[北辰] Jugadores en línea: {}", all.len())];
            for s in servers {
                let names: Vec<String> = all
                    .iter()
                    .filter(|p| p.current_server.eq_ignore_ascii_case(&s))
                    .map(|p| format!("{}({})", p.username, p.protocol.name()))
                    .collect();
                lines.push(format!("  [{s}] ({}): {}", names.len(), names.join(", ")));
            }
            CommandOutcome::Handled(lines)
        }

        "find" => {
            if !has_any_perm(state, &sender, &["beichen.proxy.find"]) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /find.".into()]);
            }
            let Some(&who) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /find <jugador>".into()]);
            };
            match state.find_player(who) {
                Some(p) => CommandOutcome::Handled(vec![format!(
                    "[北辰] {} está en `{}` (MC {}, proto {}, IP {}).",
                    p.username,
                    p.current_server,
                    p.protocol.name(),
                    p.protocol.protocol(),
                    p.peer.ip(),
                )]),
                None => CommandOutcome::Handled(vec![format!("[北辰] `{who}` no está conectado.")]),
            }
        }

        "send" => {
            if !has_any_perm(state, &sender, &["velocity.command.send", "beichen.proxy.send"]) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /send.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /send <jugador|all|current> <servidor>".into(),
                ]);
            }
            let who = parts[1];
            let target_srv = parts[2];
            if !state.config.read().servers.backends.contains_key(target_srv) {
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] Servidor `{target_srv}` no encontrado."
                )]);
            }
            let targets = if who.eq_ignore_ascii_case("all") {
                state.all_players()
            } else if who.eq_ignore_ascii_case("current") {
                match sender.current_server {
                    Some(cs) => state.players_on_server(cs),
                    None => Vec::new(),
                }
            } else {
                state.find_player(who).into_iter().collect()
            };
            let n = targets.len();
            for p in targets {
                let _ = p
                    .control_tx
                    .send(PlayerControl::SwitchServer(target_srv.to_owned()));
            }
            CommandOutcome::Handled(vec![format!(
                "[北辰] Enviando {n} jugador(es) a `{target_srv}`."
            )])
        }

        "alert" => {
            if !has_any_perm(state, &sender, &["beichen.proxy.alert"]) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /alert.".into()]);
            }
            if parts.len() < 2 {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /alert <mensaje>".into()]);
            }
            let msg = format!("[Alerta 北辰] {}", parts[1..].join(" "));
            state.broadcast_chat(&msg);
            CommandOutcome::Handled(vec!["[北辰] Alerta enviada.".into()])
        }

        "skin" => {
            let Some(&sub) = parts.get(1) else {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /skin <jugador|clear|update|url <https://...> [slim|classic]|set <jugador> <skin|clear|url>>".into(),
                ]);
            };

            // Admin `/skin set <target> <skin|clear|url <url> [slim|classic]>` (works from console too!)
            if sub.eq_ignore_ascii_case("set") {
                if !has_any_perm(
                    state,
                    &sender,
                    &[
                        "skinsrestorer.admincommand.set",
                        "skinsrestorer.admin",
                        "beichen.proxy.skin.admin",
                        "beichen.proxy.admin",
                    ],
                ) {
                    return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /skin set.".into()]);
                }
                if parts.len() < 4 {
                    return CommandOutcome::Handled(vec![
                        "[北辰] Uso: /skin set <jugador> <skin|clear|url <https://...> [slim|classic]>".into(),
                    ]);
                }
                let target_raw = parts[2];
                let (target_name, target_uuid, _) = resolve_target_player(state, target_raw).await;
                let skin_arg = parts[3];

                let (new_props, summary) = if skin_arg.eq_ignore_ascii_case("clear")
                    || skin_arg.eq_ignore_ascii_case("reset")
                {
                    state.skins.set_player_skin(&target_name, Some(target_uuid), None).await;
                    let refreshed = state
                        .skins
                        .resolve_properties(&target_name, Some(target_uuid), Vec::new())
                        .await;
                    (refreshed, format!("[北辰] Skin de `{target_name}` restablecida."))
                } else if skin_arg.eq_ignore_ascii_case("url") {
                    let Some(&raw_url) = parts.get(4) else {
                        return CommandOutcome::Handled(vec![
                            "[北辰] Uso: /skin set <jugador> url <https://...> [slim|classic]".into(),
                        ]);
                    };
                    let slim = parts
                        .get(5)
                        .is_some_and(|v| v.eq_ignore_ascii_case("slim"));
                    let variant = if slim { "slim" } else { "classic" };
                    match state.skins.fetch_url_skin(raw_url, slim).await {
                        Ok(prop) => {
                            state
                                .skins
                                .set_player_url_skin(&target_name, Some(target_uuid), raw_url, variant, prop.clone())
                                .await;
                            (
                                vec![prop],
                                format!("[北辰] Skin URL ({variant}) aplicada a `{target_name}`."),
                            )
                        }
                        Err(e) => {
                            return CommandOutcome::Handled(vec![format!("[北辰] {e}")]);
                        }
                    }
                } else {
                    state
                        .skins
                        .set_player_skin(&target_name, Some(target_uuid), Some(skin_arg))
                        .await;
                    let props = state
                        .skins
                        .fetch_signed_skin(skin_arg)
                        .await
                        .into_iter()
                        .collect();
                    (
                        props,
                        format!("[北辰] Skin de `{target_name}` cambiada a `{skin_arg}`."),
                    )
                };

                if let Some(online) = state.find_player(&target_name) {
                    if !new_props.is_empty() && !state.skins.should_defer_refresh(&online.current_server) {
                        let _ = online.control_tx.send(PlayerControl::RefreshSkin(new_props));
                    } else {
                        let _ = online.control_tx.send(PlayerControl::SendSystemChat(
                            "[北辰] Un administrador actualizó tu skin (se aplicará al cambiar de servidor o reconectar).".into(),
                        ));
                    }
                }
                return CommandOutcome::Handled(vec![summary]);
            }

            if sender.is_console {
                return CommandOutcome::Handled(vec![
                    "[北辰] Desde consola usa: /skin set <jugador> <skin|clear|url <url>>".into(),
                ]);
            }

            if !has_any_perm(
                state,
                &sender,
                &["skinsrestorer.command.skin", "skinsrestorer.player", "beichen.proxy.skin"],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /skin.".into()]);
            }

            let bypass_cd = has_any_perm(
                state,
                &sender,
                &["skinsrestorer.bypasscooldown", "beichen.proxy.skin.bypass", "beichen.proxy.admin"],
            );
            if let Some(rem) = state.skins.check_cooldown(sender.name, bypass_cd) {
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] Espera {rem}s antes de cambiar tu skin de nuevo. (Wait {rem}s.)"
                )]);
            }

            let defer = sender
                .current_server
                .is_some_and(|s| state.skins.should_defer_refresh(s));

            if sub.eq_ignore_ascii_case("clear") || sub.eq_ignore_ascii_case("reset") {
                state.skins.set_player_skin(sender.name, sender.uuid, None).await;
                if !bypass_cd {
                    state.skins.record_cooldown(sender.name);
                }
                let refreshed = state
                    .skins
                    .resolve_properties(sender.name, sender.uuid, Vec::new())
                    .await;
                if defer {
                    return CommandOutcome::Handled(vec![
                        "[北辰] Skin restablecida. Se aplicará al cambiar de servidor o reconectar.".into(),
                    ]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: refreshed,
                    messages: vec!["[北辰] Skin restablecida. Aplicando al instante...".into()],
                };
            }

            if sub.eq_ignore_ascii_case("update") {
                let fresh = state.skins.fetch_signed_skin_fresh(sender.name).await;
                let Some(prop) = fresh else {
                    return CommandOutcome::Handled(vec![
                        "[北辰] No se encontró una textura oficial de Mojang para actualizar.".into(),
                    ]);
                };
                if !bypass_cd {
                    state.skins.record_cooldown(sender.name);
                }
                if defer {
                    return CommandOutcome::Handled(vec![
                        "[北辰] Skin actualizada en caché. Se aplicará al cambiar de servidor o reconectar.".into(),
                    ]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: vec![prop],
                    messages: vec!["[北辰] Skin actualizada desde Mojang. Aplicando...".into()],
                };
            }

            if sub.eq_ignore_ascii_case("url") {
                if !has_any_perm(
                    state,
                    &sender,
                    &[
                        "skinsrestorer.command.url",
                        "skinsrestorer.command.skin",
                        "beichen.proxy.skin.url",
                        "beichen.proxy.skin",
                    ],
                ) {
                    return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /skin url.".into()]);
                }
                let Some(&raw_url) = parts.get(2) else {
                    return CommandOutcome::Handled(vec![
                        "[北辰] Uso: /skin url <https://...> [slim|classic]".into(),
                    ]);
                };
                if let Err(e) = crate::skins::SkinService::validate_public_skin_url(raw_url) {
                    return CommandOutcome::Handled(vec![format!("[北辰] {e}")]);
                }
                let slim = parts
                    .get(3)
                    .is_some_and(|v| v.eq_ignore_ascii_case("slim"));
                let variant = if slim { "slim" } else { "classic" };
                if !bypass_cd {
                    state.skins.record_cooldown(sender.name);
                }
                match state.skins.fetch_url_skin(raw_url, slim).await {
                    Ok(prop) => {
                        state
                            .skins
                            .set_player_url_skin(sender.name, sender.uuid, raw_url, variant, prop.clone())
                            .await;
                        if defer {
                            return CommandOutcome::Handled(vec![format!(
                                "[北辰] Skin URL ({variant}) guardada. Se aplicará al cambiar de servidor o reconectar."
                            )]);
                        }
                        return CommandOutcome::RefreshSkin {
                            properties: vec![prop],
                            messages: vec![format!(
                                "[北辰] Skin URL ({variant}) generada con MineSkin. Aplicando al instante..."
                            )],
                        };
                    }
                    Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
                }
            }

            if !crate::skins::SkinService::is_valid_skin_name(sub) {
                return CommandOutcome::Handled(vec![
                    "[北辰] Nombre de skin inválido (solo letras, números y guion bajo _, 1–16 caracteres)."
                        .into(),
                ]);
            }
            if !bypass_cd {
                state.skins.record_cooldown(sender.name);
            }
            state.skins.set_player_skin(sender.name, sender.uuid, Some(sub)).await;
            if let Some(prop) = state.skins.fetch_signed_skin(sub).await {
                if defer {
                    return CommandOutcome::Handled(vec![format!(
                        "[北辰] Skin cambiada a `{sub}`. Se aplicará al cambiar de servidor o reconectar."
                    )]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: vec![prop],
                    messages: vec![format!(
                        "[北辰] Skin cambiada a `{sub}`. Aplicando al instante..."
                    )],
                };
            }
            CommandOutcome::Handled(vec![format!(
                "[北辰] Skin `{sub}` guardada (no se pudo obtener textura firmada de Mojang ahora)."
            )])
        }

        // ==================== 3-in-1 beichen-auth Player Commands ====================
        "changepassword" | "cpw" | "cp" if auth_active && !sender.is_console => {
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /changepassword <actual> <nueva>".into(),
                ]);
            }
            match state.auth.change_password(sender.name, parts[1], parts[2]).await {
                Ok(()) => CommandOutcome::Handled(vec!["[北辰] Contraseña actualizada.".into()]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        "logout" if auth_active && !sender.is_console => {
            if let Err(e) = state.auth.logout(sender.name).await {
                return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]);
            }
            CommandOutcome::LogoutToLimbo {
                messages: vec!["[北辰] Sesión cerrada. Volviendo a la pantalla de inicio de sesión...".into()],
            }
        }

        "unregister" if auth_active && !sender.is_console => {
            let pw = parts.get(1).copied().unwrap_or("");
            match state.auth.unregister_self(sender.name, pw).await {
                Ok(()) => CommandOutcome::Kick {
                    messages: vec!["[北辰] Tu cuenta ha sido eliminada.".into()],
                    reason: "Cuenta eliminada / Account unregistered.".into(),
                },
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        "premium" if auth_active && !sender.is_console => {
            match state.auth.handle_premium_command(sender.name, sender.peer_ip).await {
                Ok(AuthCmdResult::Reply(lines)) => CommandOutcome::Handled(lines),
                Ok(AuthCmdResult::ReplyAndKick { messages, kick_reason }) => CommandOutcome::Kick {
                    messages,
                    reason: kick_reason,
                },
                Ok(AuthCmdResult::ReplyAndLogout(messages)) => CommandOutcome::LogoutToLimbo { messages },
                Ok(AuthCmdResult::ForceLoginTarget { messages, .. }) => CommandOutcome::Handled(messages),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        "cracked" if auth_active && !sender.is_console => {
            let new_pw = parts.get(1).copied();
            match state
                .auth
                .handle_cracked_command(sender.name, new_pw, sender.peer_ip)
                .await
            {
                Ok(AuthCmdResult::Reply(lines)) => CommandOutcome::Handled(lines),
                Ok(AuthCmdResult::ReplyAndKick { messages, kick_reason }) => CommandOutcome::Kick {
                    messages,
                    reason: kick_reason,
                },
                Ok(_) => CommandOutcome::Handled(vec![]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        "2fa" | "totp" if auth_active && !sender.is_console => {
            let sub = parts.get(1).copied().unwrap_or("").to_ascii_lowercase();
            if matches!(sub.as_str(), "remove" | "disable") {
                let auth_cfg = state.auth.config();
                if let Some(ref req_perm) = auth_cfg.require_totp_for_permission
                    && has_any_perm(state, &sender, &[req_perm.as_str()])
                {
                    let is_premium = state
                        .auth
                        .store()
                        .get_by_name(sender.name)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|a| a.is_premium);
                    if !is_premium || auth_cfg.require_totp_for_premium {
                        return CommandOutcome::Handled(vec![
                            "[北辰] Tu rango requiere 2FA obligatorio; no puedes desactivarlo.".into(),
                        ]);
                    }
                }
            }
            match state.auth.handle_totp_command(sender.name, &parts[1..]).await {
                Ok(lines) => CommandOutcome::Handled(lines),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        "email" if auth_active && !sender.is_console => {
            match state.auth.handle_email_command(sender.name, &parts[1..]).await {
                Ok(lines) => CommandOutcome::Handled(lines),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] {e}")]),
            }
        }

        // ==================== 3-in-1 beichen-auth Admin Commands ====================
        "beichenauth" | "authme" | "limboauth" | "fastlogin" if auth_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "beichen.auth.admin",
                    "authme.admin",
                    "limboauth.admin",
                    "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso de administrador de auth.".into()]);
            }
            let unblock_ip = if parts
                .get(1)
                .is_some_and(|s| s.eq_ignore_ascii_case("unblock") || s.eq_ignore_ascii_case("clearbruteforce"))
            {
                parts
                    .get(2)
                    .and_then(|raw| raw.parse::<IpAddr>().ok())
                    .map(|ip| ip.to_canonical())
            } else {
                None
            };
            match state.auth.handle_admin_command(&parts[1..], sender.peer_ip).await {
                Ok(AuthCmdResult::Reply(mut lines)) => {
                    if let Some(ip) = unblock_ip
                        && state.bans.enabled()
                        && state.bans.is_ready()
                        && let Ok(removed) = state.bans.unban(&ip.to_string(), None).await
                        && removed > 0
                    {
                        lines.push(format!(
                            "[北辰] Revocado(s) {removed} IP-ban(s) persistido(s) para `{ip}`."
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Ok(AuthCmdResult::ForceLoginTarget { target, mut messages }) => {
                    if state.trigger_limbo_forcelogin(&target) {
                        messages.push(format!("[北辰] `{target}` liberado del Auth Limbo."));
                    } else {
                        messages.push(format!("[北辰] `{target}` no estaba esperando en Auth Limbo."));
                    }
                    CommandOutcome::Handled(messages)
                }
                Ok(AuthCmdResult::ReplyAndKick { messages, kick_reason }) => CommandOutcome::Kick {
                    messages,
                    reason: kick_reason,
                },
                Ok(AuthCmdResult::ReplyAndLogout(messages)) => CommandOutcome::LogoutToLimbo { messages },
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        // ==================== AdvancedBan 1:1 Moderation Commands ====================
        "ban" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ban.perma", "ab.ban.*", "ab.all",
                    "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.ban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /ban.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /ban [-s] <jugador> [razón]".into()]);
            };
            let reason = args[1..].join(" ");
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, raw_target).await;
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::Ban,
                    None,
                    &reason,
                    None,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] `{target_name}` baneado permanentemente (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "tempban" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ban.temp", "ab.ban.*", "ab.all",
                    "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.tempban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /tempban.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /tempban [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            };
            let reason = args[2..].join(" ");
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::TempBan,
                    dur_ms,
                    &reason,
                    calc,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    let dur_label = dur_ms
                        .map(format_duration_ms)
                        .unwrap_or_else(|| "Permanente".to_owned());
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] `{target_name}` baneado por {dur_label} (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "ipban" | "banip" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ipban.perma", "ab.ipban.*", "ab.all",
                    "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.ipban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /ipban.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /ipban [-s] <jugador|IP|CIDR> [razón]".into()]);
            };
            let reason = args[1..].join(" ");
            let (target_name, ip_or_cidr, parsed_ip) = if is_valid_ip_or_cidr(raw_target) {
                let norm = raw_target.trim().to_owned();
                let single = norm.parse::<IpAddr>().ok();
                (norm.clone(), norm, single)
            } else {
                let (name, _uuid, ip_opt) = resolve_target_player(state, raw_target).await;
                let Some(found_ip) = ip_opt else {
                    return CommandOutcome::Handled(vec![format!(
                        "[北辰] No se conoce la IP de `{raw_target}`. Especifica una IP o rango CIDR."
                    )]);
                };
                (name, found_ip.to_string(), Some(found_ip))
            };
            match state
                .bans
                .punish(
                    &target_name,
                    &ip_or_cidr,
                    sender.name,
                    PunishmentType::IpBan,
                    None,
                    &reason,
                    None,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, parsed_ip);
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] IP/rango `{ip_or_cidr}` ({target_name}) baneado permanentemente (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "tempipban" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ipban.temp", "ab.ipban.*", "ab.all",
                    "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.tempipban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /tempipban.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /tempipban [-s] <jugador|IP|CIDR> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, ip_or_cidr, parsed_ip) = if is_valid_ip_or_cidr(args[0]) {
                let norm = args[0].trim().to_owned();
                let single = norm.parse::<IpAddr>().ok();
                (norm.clone(), norm, single)
            } else {
                let (name, _uuid, ip_opt) = resolve_target_player(state, args[0]).await;
                let Some(found_ip) = ip_opt else {
                    return CommandOutcome::Handled(vec![format!(
                        "[北辰] No se conoce la IP de `{}`. Especifica una IP o rango CIDR.",
                        args[0]
                    )]);
                };
                (name, found_ip.to_string(), Some(found_ip))
            };
            let keys = vec![target_name.to_ascii_lowercase(), ip_or_cidr.to_ascii_lowercase()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            };
            let reason = args[2..].join(" ");
            match state
                .bans
                .punish(
                    &target_name,
                    &ip_or_cidr,
                    sender.name,
                    PunishmentType::TempIpBan,
                    dur_ms,
                    &reason,
                    calc,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, parsed_ip);
                    let dur_label = dur_ms
                        .map(format_duration_ms)
                        .unwrap_or_else(|| "Permanente".to_owned());
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] IP/rango `{ip_or_cidr}` ({target_name}) baneado por {dur_label} (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "mute" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.mute.perma", "ab.mute.*", "ab.all",
                    "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*",
                    "beichen.bans.mute", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /mute.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /mute [-s] <jugador> [razón]".into()]);
            };
            let reason = args[1..].join(" ");
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, raw_target).await;
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::Mute,
                    None,
                    &reason,
                    None,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] `{target_name}` silenciado permanentemente (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "tempmute" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.mute.temp", "ab.mute.*", "ab.all",
                    "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*",
                    "beichen.bans.tempmute", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /tempmute.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /tempmute [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            };
            let reason = args[2..].join(" ");
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::TempMute,
                    dur_ms,
                    &reason,
                    calc,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    let dur_label = dur_ms
                        .map(format_duration_ms)
                        .unwrap_or_else(|| "Permanente".to_owned());
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] `{target_name}` silenciado por {dur_label} (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "warn" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.warn.perma", "ab.warn.*", "ab.all",
                    "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*",
                    "beichen.bans.warn", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /warn.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /warn [-s] <jugador> [razón]".into()]);
            };
            let reason = args[1..].join(" ");
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, raw_target).await;
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::Warning,
                    None,
                    &reason,
                    None,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    let mut lines = vec![format!(
                        "[北辰] Advertencia emitida a `{target_name}` (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )];
                    if let Some(ref esc) = out.escalated {
                        lines.push(format!(
                            "[北辰] AutoWarn escaló a {} (ID #{})",
                            esc.punishment.punishment_type, esc.punishment.id
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "tempwarn" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.warn.temp", "ab.warn.*", "ab.all",
                    "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*",
                    "beichen.bans.tempwarn", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /tempwarn.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /tempwarn [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            };
            let reason = args[2..].join(" ");
            match state
                .bans
                .punish(
                    &target_name,
                    &target_uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::TempWarning,
                    dur_ms,
                    &reason,
                    calc,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, target_ip);
                    let mut lines = vec![format!(
                        "[北辰] Advertencia temporal emitida a `{target_name}` (ID #{}): {}",
                        out.punishment.id, out.punishment.reason
                    )];
                    if let Some(ref esc) = out.escalated {
                        lines.push(format!(
                            "[北辰] AutoWarn escaló a {} (ID #{})",
                            esc.punishment.punishment_type, esc.punishment.id
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "kick" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.kick.use", "ab.kick.*", "ab.all",
                    "libertybans.kick.do.*", "libertybans.kick.*", "libertybans.*",
                    "beichen.bans.kick", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /kick.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /kick [-s] <jugador> [razón]".into()]);
            };
            let Some(online) = state.find_player(raw_target) else {
                return CommandOutcome::Handled(vec![format!("[北辰] `{raw_target}` no está conectado.")]);
            };
            let reason = args[1..].join(" ");
            match state
                .bans
                .punish(
                    &online.username,
                    &online.uuid.simple().to_string(),
                    sender.name,
                    PunishmentType::Kick,
                    None,
                    &reason,
                    None,
                    silent,
                )
                .await
            {
                Ok(out) => {
                    apply_punishment_side_effects(state, &out, Some(online.peer.ip()));
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] `{}` expulsado (ID #{}): {}",
                        online.username, out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "unban" | "unipban" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ban.undo",
                    "ab.ipban.undo",
                    "ab.undo.*",
                    "ab.all",
                    "libertybans.unban.*",
                    "libertybans.ban.undo.*",
                    "libertybans.ban.*",
                    "libertybans.*",
                    "beichen.bans.unban",
                    "beichen.bans.*",
                    "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /unban.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /unban <jugador|IP>".into()]);
            };
            let uuid_opt = if raw_target.parse::<IpAddr>().is_ok() {
                None
            } else {
                let (_name, u, _ip) = resolve_target_player(state, raw_target).await;
                Some(u)
            };
            match state.bans.unban(raw_target, uuid_opt).await {
                Ok(0) => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{raw_target}` no tiene ningún ban activo."
                )]),
                Ok(n) => CommandOutcome::Handled(vec![format!(
                    "[北辰] Se eliminaron {n} ban(s) activo(s) de `{raw_target}`."
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "unmute" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.mute.undo", "ab.undo.*", "ab.all",
                    "libertybans.unmute.*", "libertybans.mute.*", "libertybans.*",
                    "beichen.bans.unmute", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /unmute.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /unmute <jugador>".into()]);
            };
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.unmute(&name, Some(u)).await {
                Ok(0) => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{name}` no está silenciado."
                )]),
                Ok(n) => {
                    if let Some(p) = state.find_player(&name) {
                        let _ = p.control_tx.send(PlayerControl::SendSystemChat(
                            "[北辰] Tu silencio ha sido levantado.".to_owned(),
                        ));
                    }
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] Se eliminaron {n} mute(s) activo(s) de `{name}`."
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "unwarn" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.warn.undo", "ab.undo.*", "ab.all",
                    "libertybans.unwarn.*", "libertybans.warn.*", "libertybans.*",
                    "beichen.bans.unwarn", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /unwarn.".into()]);
            }
            let Some(&arg) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /unwarn <id|jugador>".into()]);
            };
            if let Ok(id) = arg.trim_start_matches('#').parse::<i32>() {
                match state.bans.unwarn_by_id(id).await {
                    Ok(true) => CommandOutcome::Handled(vec![format!(
                        "[北辰] Advertencia #{id} eliminada."
                    )]),
                    Ok(false) => CommandOutcome::Handled(vec![format!(
                        "[北辰] No existe sanción activa con ID #{id}."
                    )]),
                    Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
                }
            } else {
                let (name, u, _ip) = resolve_target_player(state, arg).await;
                match state.bans.unwarn_all(&name, Some(u)).await {
                    Ok(n) => CommandOutcome::Handled(vec![format!(
                        "[北辰] Se eliminaron {n} advertencia(s) activa(s) de `{name}`."
                    )]),
                    Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
                }
            }
        }

        "check" | "baninfo" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.check", "ab.all",
                    "libertybans.list.*", "libertybans.alts.*", "libertybans.*",
                    "beichen.bans.check", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /check.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /check <jugador|IP>".into()]);
            };
            let (name, u_opt, ip_opt) = if let Ok(ip) = raw_target.parse::<IpAddr>() {
                (ip.to_string(), None, Some(ip))
            } else {
                let (n, u, ip) = resolve_target_player(state, raw_target).await;
                (n, Some(u), ip)
            };
            match state.bans.active_for(&name, u_opt, ip_opt).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{name}` no tiene sanciones activas."
                )]),
                Ok(rows) => {
                    let now = now_millis();
                    let mut lines = vec![format!("[北辰] Sanciones activas de `{name}` ({}):", rows.len())];
                    for p in rows {
                        let rem = p
                            .remaining_ms(now)
                            .map(format_duration_ms)
                            .unwrap_or_else(|| "Permanente".to_owned());
                        lines.push(format!(
                            "  #{} {} ({}) — {} [por {}]",
                            p.id, p.punishment_type, rem, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "history" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.history", "ab.all",
                    "libertybans.list.*", "libertybans.*",
                    "beichen.bans.history", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /history.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /history <jugador> [límite]".into()]);
            };
            let limit = parts
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, 50);
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.history(&name, Some(u), limit).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{name}` no tiene historial de sanciones."
                )]),
                Ok(rows) => {
                    let mut lines = vec![format!(
                        "[北辰] Historial de `{name}` (últimas {}):",
                        rows.len()
                    )];
                    for p in rows {
                        let dur = if p.end < 0 {
                            "Permanente".to_owned()
                        } else {
                            format_duration_ms((p.end - p.start).max(0))
                        };
                        lines.push(format!(
                            "  #{} {} ({}) — {} [por {}]",
                            p.id, p.punishment_type, dur, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "warns" if bans_active => {
            let target_arg = parts.get(1).copied();
            let checking_self = !sender.is_console
                && (target_arg.is_none()
                    || target_arg.is_some_and(|t| t.eq_ignore_ascii_case(sender.name)));
            let allowed = if checking_self {
                has_any_perm(
                    state,
                    &sender,
                    &["ab.warns.own", "ab.warns.other", "ab.all", "beichen.bans.warns", "beichen.proxy.admin"],
                )
            } else {
                has_any_perm(
                    state,
                    &sender,
                    &[
                        "ab.warns.other", "ab.all",
                        "libertybans.list.*", "libertybans.*",
                        "beichen.bans.warns", "beichen.bans.*", "beichen.proxy.admin",
                    ],
                )
            };
            if !allowed {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /warns.".into()]);
            }
            let raw_target = match target_arg {
                Some(t) => t,
                None if !sender.is_console => sender.name,
                None => return CommandOutcome::Handled(vec!["[北辰] Uso: /warns <jugador>".into()]),
            };
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.active_warnings(&name, Some(u)).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{name}` tiene 0 advertencias activas."
                )]),
                Ok(rows) => {
                    let mut lines = vec![format!(
                        "[北辰] Advertencias activas de `{name}` ({}):",
                        rows.len()
                    )];
                    for p in rows {
                        lines.push(format!("  #{} — {} [por {}]", p.id, p.reason, p.operator));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "banlist" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.banlist", "ab.all",
                    "libertybans.list.*", "libertybans.*",
                    "beichen.bans.banlist", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /banlist.".into()]);
            }
            let limit = parts
                .get(1)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(15)
                .clamp(1, 50);
            match state.bans.banlist(limit).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![
                    "[北辰] No hay sanciones activas.".into(),
                ]),
                Ok(rows) => {
                    let now = now_millis();
                    let mut lines = vec![format!("[北辰] Sanciones activas ({}):", rows.len())];
                    for p in rows {
                        let rem = p
                            .remaining_ms(now)
                            .map(format_duration_ms)
                            .unwrap_or_else(|| "Permanente".to_owned());
                        lines.push(format!(
                            "  #{} {} {} ({}) — {} [por {}]",
                            p.id, p.punishment_type, p.name, rem, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "change-reason" | "changereason" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.changeReason", "ab.all",
                    "libertybans.ban.*", "libertybans.mute.*", "libertybans.*",
                    "beichen.bans.changereason", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /change-reason.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "[北辰] Uso: /change-reason <id> <nueva razón>".into(),
                ]);
            }
            let Ok(id) = parts[1].trim_start_matches('#').parse::<i32>() else {
                return CommandOutcome::Handled(vec!["[北辰] ID inválido.".into()]);
            };
            let new_reason = parts[2..].join(" ");
            match state.bans.change_reason(id, &new_reason).await {
                Ok(true) => CommandOutcome::Handled(vec![format!(
                    "[北辰] Razón de la sanción #{id} actualizada a: {new_reason}"
                )]),
                Ok(false) => CommandOutcome::Handled(vec![format!(
                    "[北辰] No se encontró ninguna sanción con ID #{id}."
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "note" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.use", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /note.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /note <jugador> <texto>".into()]);
            }
            let (target_name, target_uuid, _) = resolve_target_player(state, parts[1]).await;
            let text = parts[2..].join(" ");
            match state
                .bans
                .add_note(&target_name, &target_uuid.simple().to_string(), sender.name, &text)
                .await
            {
                Ok(p) => CommandOutcome::Handled(vec![format!(
                    "[北辰] Nota #{} añadida a `{target_name}`: {}",
                    p.id, p.reason
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "notes" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.view", "ab.check", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /notes.".into()]);
            }
            let Some(&raw) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /notes <jugador>".into()]);
            };
            let (target_name, target_uuid, _) = resolve_target_player(state, raw).await;
            match state.bans.active_notes(&target_name, Some(target_uuid)).await {
                Ok(notes) if notes.is_empty() => CommandOutcome::Handled(vec![format!(
                    "[北辰] `{target_name}` no tiene notas de moderación."
                )]),
                Ok(notes) => {
                    let mut out = vec![format!("[北辰] Notas de `{target_name}` ({}):", notes.len())];
                    for n in notes {
                        out.push(format!("  #{} ({}): {}", n.id, n.operator, n.reason));
                    }
                    CommandOutcome::Handled(out)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "delnote" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.delete", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /delnote.".into()]);
            }
            let Some(&raw_id) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /delnote <id>".into()]);
            };
            let Ok(id) = raw_id.trim_start_matches('#').parse::<i32>() else {
                return CommandOutcome::Handled(vec!["[北辰] ID inválido.".into()]);
            };
            match state.bans.delete_note_by_id(id).await {
                Ok(true) => CommandOutcome::Handled(vec![format!("[北辰] Nota #{id} eliminada.")]),
                Ok(false) => CommandOutcome::Handled(vec![format!("[北辰] Nota #{id} no encontrada.")]),
                Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
            }
        }

        "alts" => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "beichen.auth.accounts",
                    "authme.admin.accounts",
                    "authme.admin",
                    "libertybans.alts.view",
                    "libertybans.*",
                    "ab.check",
                    "ab.all",
                    "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /alts.".into()]);
            }
            let Some(&query) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /alts <jugador|ip>".into()]);
            };
            let target_ip = if query.parse::<IpAddr>().is_ok() {
                query.to_owned()
            } else {
                let (_, _, ip_opt) = resolve_target_player(state, query).await;
                let Some(found) = ip_opt else {
                    return CommandOutcome::Handled(vec![format!(
                        "[北辰] No se conoce la IP de `{query}`."
                    )]);
                };
                found.to_string()
            };
            let list = if state.auth.is_ready() {
                state
                    .auth
                    .store()
                    .list_accounts_by_ip(&target_ip)
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            if list.is_empty() {
                return CommandOutcome::Handled(vec![format!(
                    "[北辰] No hay cuentas registradas en `{target_ip}`."
                )]);
            }
            let mut entries = Vec::with_capacity(list.len());
            for acc_name in list {
                let acc_uuid = state
                    .auth
                    .store()
                    .get_by_name(&acc_name)
                    .await
                    .ok()
                    .flatten()
                    .map(|a| a.uuid);
                let banned = state.bans.check_account_banned(&acc_name, acc_uuid).await.is_some();
                let online = state.find_player(&acc_name).is_some();
                let status = if banned {
                    "[BANEADO]"
                } else if online {
                    "[ONLINE]"
                } else {
                    "[OFFLINE]"
                };
                entries.push(format!("{acc_name} {status}"));
            }
            CommandOutcome::Handled(vec![format!(
                "[北辰] Alts en IP ({}): {}",
                entries.len(),
                entries.join(", ")
            )])
        }

        // ==================== Proxy Administration ====================
        "reload" if sender.is_console => match state.reload_config() {
            Ok(()) => {
                let _ = state.perms.sync_from_db().await;
                CommandOutcome::Handled(vec!["[北辰] Configuración y permisos recargados.".into()])
            }
            Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error al recargar: {e}")]),
        },

        "proxy" => {
            if !has_any_perm(
                state,
                &sender,
                &["velocity.command.plugins", "velocity.command.reload", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /proxy.".into()]);
            }
            match parts.get(1).copied().unwrap_or("status") {
                "reload" => match state.reload_config() {
                    Ok(()) => {
                        let _ = state.perms.sync_from_db().await;
                        CommandOutcome::Handled(vec!["[北辰] Configuración recargada.".into()])
                    }
                    Err(e) => CommandOutcome::Handled(vec![format!("[北辰] Error al recargar: {e}")]),
                },
                _ => {
                    use std::sync::atomic::Ordering::Relaxed;
                    let up = state.started_at.elapsed().as_secs();
                    CommandOutcome::Handled(vec![format!(
                        "[北辰] beichenmc-proxy uptime={up}s players={} conns={} auth_schema={:?} bans_ready={} passthrough={} via={} switches={} bans_blocked={} mutes_blocked={} tcp_info={}",
                        state.player_count(),
                        state.firewall.active_connections(),
                        state.auth.resolved_schema(),
                        state.bans.is_ready(),
                        state.metrics.packets_passthrough.load(Relaxed),
                        state.metrics.packets_translated.load(Relaxed),
                        state.metrics.server_switches.load(Relaxed),
                        state.metrics.bans_login_blocked.load(Relaxed),
                        state.metrics.mutes_messages_blocked.load(Relaxed),
                        state.metrics.tcp_info_frames_sent.load(Relaxed),
                    )])
                }
            }
        }

        _ => CommandOutcome::PassToBackend,
    }
}

/// Compute live argument tab-completions (`(start_utf16, length_utf16, suggestions)`) for any
/// proxy, auth, ban, or skin command in response to `ServerboundCommandSuggestionPacket` (`<TAB>`).
/// Returns `None` if the root command is NOT handled by the proxy (so backend commands still tab-complete!).
pub fn complete_proxy_command(
    state: &ProxyState,
    uuid: Uuid,
    username: &str,
    raw_input: &str,
) -> Option<(i32, i32, Vec<String>)> {
    let trimmed_start = raw_input.strip_prefix('/').unwrap_or(raw_input);
    let ends_with_space = raw_input.ends_with(char::is_whitespace);
    let words: Vec<&str> = trimmed_start.split_whitespace().collect();
    let first = *words.first()?;

    // If still typing root command with no trailing space, let vanilla client complete root literals locally!
    if words.len() == 1 && !ends_with_space {
        return None;
    }

    let root = first
        .rsplit_once(':')
        .map(|(_, r)| r)
        .unwrap_or(first)
        .to_ascii_lowercase();
    let is_proxy_root = matches!(
        root.as_str(),
        "server"
            | "send"
            | "glist"
            | "find"
            | "skin"
            | "2fa"
            | "totp"
            | "email"
            | "beichenauth"
            | "authme"
            | "limboauth"
            | "fastlogin"
            | "proxy"
            | "ban"
            | "tempban"
            | "ipban"
            | "banip"
            | "tempipban"
            | "mute"
            | "tempmute"
            | "warn"
            | "tempwarn"
            | "kick"
            | "unban"
            | "unipban"
            | "unmute"
            | "unwarn"
            | "check"
            | "baninfo"
            | "history"
            | "warns"
            | "banlist"
            | "alts"
            | "note"
            | "notes"
            | "delnote"
            | "change-reason"
            | "changereason"
    );
    if !is_proxy_root {
        return None;
    }

    let (arg_index, prefix, token_byte_start) = if ends_with_space {
        (words.len(), "", raw_input.len())
    } else {
        let last = *words.last().unwrap_or(&"");
        let start = raw_input.len().saturating_sub(last.len());
        (words.len().saturating_sub(1), last, start)
    };

    let sender = CommandSender {
        uuid: Some(uuid),
        name: username,
        peer_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        current_server: None,
        is_console: false,
    };

    let backend_servers = || -> Vec<String> {
        state.config.read().servers.backends.keys().cloned().collect()
    };
    let online_players = || -> Vec<String> {
        state
            .all_players()
            .into_iter()
            .map(|p| p.username)
            .collect()
    };
    let durations = || -> Vec<String> {
        let mut out: Vec<String> = vec![
            "10m", "30m", "1h", "6h", "1d", "7d", "30d", "perma",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
        for name in state.bans.config().time_layouts.keys() {
            out.push(format!("#{name}"));
        }
        out
    };

    let mut candidates: Vec<String> = Vec::new();
    match root.as_str() {
        "server" if arg_index == 1 => {
            if has_any_perm(state, &sender, &["velocity.command.server", "beichen.proxy.server"]) {
                candidates = backend_servers();
            }
        }
        "glist" if arg_index == 1 => {
            if has_any_perm(state, &sender, &["velocity.command.glist", "beichen.proxy.glist"]) {
                candidates.push("all".into());
                candidates.extend(backend_servers());
            }
        }
        "send" => {
            if has_any_perm(state, &sender, &["velocity.command.send", "beichen.proxy.send"]) {
                if arg_index == 1 {
                    candidates.push("all".into());
                    candidates.push("current".into());
                    candidates.extend(online_players());
                } else if arg_index == 2 {
                    candidates = backend_servers();
                }
            }
        }
        "find" if arg_index == 1 => {
            if has_any_perm(state, &sender, &["beichen.proxy.find", "velocity.command.find"]) {
                candidates = online_players();
            }
        }
        "proxy" if arg_index == 1 => {
            if has_any_perm(
                state,
                &sender,
                &["velocity.command.plugins", "velocity.command.reload", "beichen.proxy.admin"],
            ) {
                candidates = vec!["status".into(), "reload".into()];
            }
        }
        "skin" => {
            let is_skin_admin = has_any_perm(
                state,
                &sender,
                &[
                    "skinsrestorer.admincommand.set",
                    "skinsrestorer.admin",
                    "beichen.proxy.skin.admin",
                    "beichen.proxy.admin",
                ],
            );
            if arg_index == 1 {
                candidates.extend(["clear".into(), "update".into(), "url".into()]);
                if is_skin_admin {
                    candidates.push("set".into());
                }
                candidates.extend(online_players());
            } else if arg_index == 2 && is_skin_admin && words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("set")) {
                candidates = online_players();
            } else if arg_index == 3 && words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("url")) {
                candidates = vec!["classic".into(), "slim".into()];
            } else if arg_index == 3 && is_skin_admin && words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("set")) {
                candidates.extend(["clear".into(), "url".into()]);
                candidates.extend(online_players());
            }
        }
        "2fa" | "totp" if arg_index == 1 => {
            candidates = vec!["setup".into(), "confirm".into(), "remove".into()];
        }
        "email" if arg_index == 1 => {
            candidates = vec!["show".into(), "add".into()];
        }
        "beichenauth" | "authme" | "limboauth" | "fastlogin" => {
            if has_any_perm(
                state,
                &sender,
                &["beichen.auth.admin", "authme.admin", "limboauth.admin", "beichen.proxy.admin"],
            ) {
                if arg_index == 1 {
                    candidates = [
                        "register",
                        "password",
                        "unregister",
                        "premium",
                        "cracked",
                        "removetotp",
                        "forcelogin",
                        "unblock",
                        "accounts",
                        "info",
                    ]
                    .into_iter()
                    .map(ToOwned::to_owned)
                    .collect();
                } else if arg_index == 2 {
                    candidates = online_players();
                }
            }
        }
        "tempban" | "tempipban" | "tempmute" | "tempwarn" => {
            let perms: &[&str] = match root.as_str() {
                "tempban" => &["ab.ban.temp", "ab.ban.*", "ab.all", "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*", "beichen.bans.tempban", "beichen.bans.*", "beichen.proxy.admin"],
                "tempipban" => &["ab.ipban.temp", "ab.ipban.*", "ab.ban.*", "ab.all", "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*", "beichen.bans.tempipban", "beichen.bans.*", "beichen.proxy.admin"],
                "tempmute" => &["ab.mute.temp", "ab.mute.*", "ab.all", "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*", "beichen.bans.tempmute", "beichen.bans.*", "beichen.proxy.admin"],
                _ => &["ab.warn.temp", "ab.warn.*", "ab.all", "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*", "beichen.bans.tempwarn", "beichen.bans.*", "beichen.proxy.admin"],
            };
            if has_any_perm(state, &sender, perms) {
                let has_silent = words.get(1).is_some_and(|w| *w == "-s");
                let player_idx = if has_silent { 2 } else { 1 };
                let dur_idx = player_idx + 1;
                if arg_index == 1 {
                    candidates.push("-s".into());
                    candidates.extend(online_players());
                } else if arg_index == player_idx {
                    candidates = online_players();
                } else if arg_index == dur_idx {
                    candidates = durations();
                }
            }
        }
        "ban" | "ipban" | "banip" | "mute" | "warn" | "kick" => {
            let perms: &[&str] = match root.as_str() {
                "ban" => &["ab.ban.perma", "ab.ban.*", "ab.all", "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*", "beichen.bans.ban", "beichen.bans.*", "beichen.proxy.admin"],
                "ipban" | "banip" => &["ab.ipban.perma", "ab.ipban.*", "ab.ban.*", "ab.all", "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*", "beichen.bans.ipban", "beichen.bans.*", "beichen.proxy.admin"],
                "mute" => &["ab.mute.perma", "ab.mute.*", "ab.all", "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*", "beichen.bans.mute", "beichen.bans.*", "beichen.proxy.admin"],
                "warn" => &["ab.warn.perma", "ab.warn.*", "ab.all", "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*", "beichen.bans.warn", "beichen.bans.*", "beichen.proxy.admin"],
                _ => &["ab.kick.use", "ab.kick.*", "ab.all", "libertybans.kick.do.*", "libertybans.kick.*", "libertybans.*", "beichen.bans.kick", "beichen.bans.*", "beichen.proxy.admin"],
            };
            if has_any_perm(state, &sender, perms) {
                let has_silent = words.get(1).is_some_and(|w| *w == "-s");
                if arg_index == 1 {
                    candidates.push("-s".into());
                    candidates.extend(online_players());
                } else if has_silent && arg_index == 2 {
                    candidates = online_players();
                }
            }
        }
        "unban" | "unipban" | "unmute" | "unwarn" | "check" | "baninfo" | "history" | "warns"
        | "alts" | "note" | "notes"
            if arg_index == 1 =>
        {
            let perms: &[&str] = match root.as_str() {
                "unban" | "unipban" => &["ab.ban.undo", "ab.ban.*", "ab.all", "libertybans.unban.*", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "unmute" => &["ab.mute.undo", "ab.mute.*", "ab.all", "libertybans.unmute.*", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "unwarn" => &["ab.warn.undo", "ab.warn.*", "ab.all", "libertybans.unwarn.*", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "check" | "baninfo" => &["ab.check", "ab.all", "libertybans.history", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "history" => &["ab.history", "ab.all", "libertybans.history", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "warns" => &["ab.warns.other", "ab.all", "libertybans.*", "beichen.bans.*", "beichen.proxy.admin"],
                "alts" => &["ab.check", "ab.all", "libertybans.alts.view", "libertybans.*", "beichen.auth.accounts", "beichen.bans.*", "beichen.proxy.admin"],
                _ => &["ab.note.add", "ab.note.view", "ab.note.*", "ab.all", "beichen.bans.*", "beichen.proxy.admin"],
            };
            if has_any_perm(state, &sender, perms) {
                candidates = online_players();
            }
        }
        _ => {}
    }

    let prefix_lc = prefix.to_ascii_lowercase();
    candidates.retain(|c| c.to_ascii_lowercase().starts_with(&prefix_lc));
    candidates.sort_by_key(|a| a.to_ascii_lowercase());
    candidates.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    candidates.truncate(50);

    let start = raw_input[..token_byte_start].encode_utf16().count() as i32;
    let length = raw_input[token_byte_start..].encode_utf16().count() as i32;
    Some((start, length, candidates))
}

#[cfg(test)]
mod hub_passthrough_tests {
    use super::*;
    use crate::config::ProxyConfig;
    use std::net::{IpAddr, Ipv4Addr};

    fn test_state(backends: &[(&str, &str)], try_order: &[&str]) -> Arc<ProxyState> {
        let mut cfg = ProxyConfig::default();
        cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
        cfg.forwarding_secret_file = None;
        cfg.servers.backends.clear();
        for (k, v) in backends {
            cfg.servers.backends.insert((*k).to_owned(), (*v).to_owned());
        }
        cfg.servers.try_order = try_order.iter().map(|s| (*s).to_owned()).collect();
        ProxyState::new(cfg, None).expect("state")
    }

    #[tokio::test]
    async fn single_backend_passes_hub_and_lobby_to_backend() {
        let state = test_state(&[("meetups", "127.0.0.1:25570")], &["meetups"]);
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let id = Uuid::new_v4();
        assert!(matches!(
            try_handle_proxy_command(&state, id, "Player1", ip, "meetups", "hub").await,
            CommandOutcome::PassToBackend
        ));
        assert!(matches!(
            try_handle_proxy_command(&state, id, "Player1", ip, "meetups", "lobby").await,
            CommandOutcome::PassToBackend
        ));
        let announced = announced_proxy_commands(&state, "meetups");
        assert!(!announced.contains(&"hub"));
        assert!(!announced.contains(&"lobby"));
    }

    #[tokio::test]
    async fn multi_backend_switches_from_game_server_and_passes_through_on_hub() {
        let state = test_state(
            &[("lobby", "127.0.0.1:25600"), ("uhc", "127.0.0.1:25610")],
            &["lobby", "uhc"],
        );
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let id = Uuid::new_v4();
        assert!(matches!(
            try_handle_proxy_command(&state, id, "Player1", ip, "lobby", "hub").await,
            CommandOutcome::PassToBackend
        ));
        assert!(!announced_proxy_commands(&state, "lobby").contains(&"hub"));

        assert!(matches!(
            try_handle_proxy_command(&state, id, "Player1", ip, "uhc", "hub").await,
            CommandOutcome::SwitchServer { target, .. } if target == "lobby"
        ));
        assert!(announced_proxy_commands(&state, "uhc").contains(&"hub"));
    }
}
