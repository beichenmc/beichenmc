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
    "viaver",
    "viaversion",
    "vvbukkit",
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

/// Permission nodes accepted for the staff-only client-version listing
/// (`/viaver list`). The `velocity.`/`viaversion.` spellings cover grants
/// carried over from a ViaVersion-style setup; the `beichen.` node is ours.
pub const VIAVER_PERMS: &[&str] = &[
    "beichen.proxy.viaver",
    "velocity.command.viaversion",
    "viaversion.admin",
    "beichen.proxy.admin",
];

/// Permission nodes for one AdvancedBan-style moderation root. Single source
/// of truth shared by execution-adjacent visibility (command announcement)
/// and tab-completion so the three lists cannot drift apart (C06); the
/// execution arms in [`execute_command_inner`] gate on these same nodes.
pub fn ban_command_perms(root: &str) -> &'static [&'static str] {
    match root {
        "ban" => &[
            "ab.ban.perma", "ab.ban.*", "ab.all",
            "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
            "beichen.bans.ban", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "tempban" => &[
            "ab.ban.temp", "ab.ban.*", "ab.all",
            "libertybans.ban.do.target.uuid", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
            "beichen.bans.tempban", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "ipban" | "banip" => &[
            "ab.ipban.perma", "ab.ipban.*", "ab.ban.*", "ab.all",
            "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
            "beichen.bans.ipban", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "tempipban" => &[
            "ab.ipban.temp", "ab.ipban.*", "ab.ban.*", "ab.all",
            "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
            "beichen.bans.tempipban", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "mute" => &[
            "ab.mute.perma", "ab.mute.*", "ab.all",
            "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*",
            "beichen.bans.mute", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "tempmute" => &[
            "ab.mute.temp", "ab.mute.*", "ab.all",
            "libertybans.mute.do.target.uuid", "libertybans.mute.do.*", "libertybans.mute.*", "libertybans.*",
            "beichen.bans.tempmute", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "warn" => &[
            "ab.warn.perma", "ab.warn.*", "ab.all",
            "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*",
            "beichen.bans.warn", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "tempwarn" => &[
            "ab.warn.temp", "ab.warn.*", "ab.all",
            "libertybans.warn.do.*", "libertybans.warn.*", "libertybans.*",
            "beichen.bans.tempwarn", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "kick" => &[
            "ab.kick.use", "ab.kick.*", "ab.all",
            "libertybans.kick.do.*", "libertybans.kick.*", "libertybans.*",
            "beichen.bans.kick", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "unban" | "unipban" => &[
            "ab.ban.undo", "ab.ipban.undo", "ab.undo.*", "ab.all",
            "libertybans.unban.*", "libertybans.ban.undo.*", "libertybans.ban.*", "libertybans.*",
            "beichen.bans.unban", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "unmute" => &[
            "ab.mute.undo", "ab.undo.*", "ab.all",
            "libertybans.unmute.*", "libertybans.mute.*", "libertybans.*",
            "beichen.bans.unmute", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "unwarn" => &[
            "ab.warn.undo", "ab.undo.*", "ab.all",
            "libertybans.unwarn.*", "libertybans.warn.*", "libertybans.*",
            "beichen.bans.unwarn", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "check" | "baninfo" => &[
            "ab.check", "ab.all",
            "libertybans.list.*", "libertybans.alts.*", "libertybans.*",
            "beichen.bans.check", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "history" => &[
            "ab.history", "ab.all",
            "libertybans.list.*", "libertybans.*",
            "beichen.bans.history", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "warns" => &[
            "ab.warns.own", "ab.warns.other", "ab.all",
            "libertybans.list.*", "libertybans.*",
            "beichen.bans.warns", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "banlist" => &[
            "ab.banlist", "ab.all",
            "libertybans.list.*", "libertybans.*",
            "beichen.bans.banlist", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "change-reason" | "changereason" => &[
            "ab.changeReason", "ab.all",
            "libertybans.ban.*", "libertybans.mute.*", "libertybans.*",
            "beichen.bans.changereason", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "note" => &[
            "ab.note.use", "ab.all",
            "libertybans.note", "libertybans.*",
            "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "notes" => &[
            "ab.note.view", "ab.check", "ab.all",
            "libertybans.note", "libertybans.*",
            "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "delnote" => &[
            "ab.note.delete", "ab.all",
            "libertybans.note", "libertybans.*",
            "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin",
        ],
        "alts" => &[
            "beichen.auth.accounts", "authme.admin.accounts", "authme.admin",
            "libertybans.alts.view", "libertybans.*",
            "ab.check", "ab.all", "beichen.proxy.admin",
        ],
        _ => &[],
    }
}

/// Whether `root` may be announced to (and would be accepted from) this
/// viewer. Mirrors the execution gates in [`execute_command_inner`]: staff
/// roots need their permission, feature roots need the feature enabled, and
/// self-service roots (`/skin`, auth account commands) stay announced for
/// every player because execution applies its own per-subcommand checks.
fn proxy_command_visible(state: &ProxyState, sender: &CommandSender<'_>, root: &str) -> bool {
    let auth_active = state.auth.mode() != AuthMode::Disabled;
    let bans_active = state.bans.enabled();
    match root {
        "server" => has_any_perm(state, sender, &["velocity.command.server", "beichen.proxy.server"]),
        "hub" | "lobby" => has_any_perm(state, sender, &["beichen.proxy.hub"]),
        "glist" => has_any_perm(state, sender, &["velocity.command.glist", "beichen.proxy.glist"]),
        "viaver" | "viaversion" | "vvbukkit" => has_any_perm(state, sender, VIAVER_PERMS),
        "find" => has_any_perm(state, sender, &["beichen.proxy.find", "velocity.command.find"]),
        "send" => has_any_perm(state, sender, &["velocity.command.send", "beichen.proxy.send"]),
        "alert" => has_any_perm(state, sender, &["beichen.proxy.alert"]),
        "proxy" => has_any_perm(
            state,
            sender,
            &["velocity.command.plugins", "velocity.command.reload", "beichen.proxy.admin"],
        ),
        "skin" => true,
        "changepassword" | "logout" | "unregister" | "premium" | "cracked" | "2fa" | "totp"
        | "email" => auth_active,
        "beichenauth" | "authme" | "limboauth" | "fastlogin" => {
            auth_active
                && has_any_perm(
                    state,
                    sender,
                    &["beichen.auth.admin", "authme.admin", "limboauth.admin", "beichen.proxy.admin"],
                )
        }
        "alts" => has_any_perm(state, sender, ban_command_perms("alts")),
        _ if ban_command_perms(root).is_empty() => false,
        _ => bans_active && has_any_perm(state, sender, ban_command_perms(root)),
    }
}

/// Proxy commands to announce in the client's Brigadier command tree for the
/// viewer `(uuid, username)` connected to `current_server`. Viewer-aware
/// (C06): a root is announced only when [`proxy_command_visible`] accepts it
/// for this viewer, so staff tools (`/alert`, `/viaver`, moderation, …) are
/// never advertised to players who cannot run them. `"hub"`/`"lobby"` are
/// additionally omitted whenever [`hub_switch_target`] returns `None` so
/// backend `/hub`/`/lobby` definitions (and their tab-completions) are not
/// shadowed.
pub fn announced_proxy_commands(
    state: &ProxyState,
    current_server: &str,
    uuid: Uuid,
    username: &str,
) -> Vec<&'static str> {
    let sender = CommandSender::player(uuid, username, IpAddr::V4(Ipv4Addr::LOCALHOST), current_server);
    let hub_switchable = hub_switch_target(state, current_server).is_some();
    PROXY_COMMANDS
        .iter()
        .copied()
        .filter(|c| {
            (!matches!(*c, "hub" | "lobby") || hub_switchable)
                && proxy_command_visible(state, &sender, c)
        })
        .collect()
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
    // Delegated so every alias in one gate is evaluated against a
    // single coherent permission snapshot (see `PermissionSnapshot`).
    state.perms.has_any_permission(uuid, sender.name, perms)
}

/// Permission nodes that let a viewer see vanished players in proxy
/// listings. Exactly the backend vanish plugin's (`beichen-vanish`)
/// `sv.see` — no additional bypass nodes, so the same LuckPerms grants
/// drive both sides.
const VANISH_SEE_PERMS: &[&str] = &["sv.see"];

/// Whether `sender` may see roster entries for `target` even when the
/// target is currently vanished on its backend (`PermissionService`
/// hidden set, fed by the `beichen:vanish` channel). Console and the
/// player themself always may; everyone else needs vanish-see.
pub(crate) fn can_see_hidden(state: &ProxyState, sender: &CommandSender<'_>, target: Uuid) -> bool {
    if sender.is_console || sender.uuid == Some(target) {
        return true;
    }
    has_any_perm(state, sender, VANISH_SEE_PERMS)
}

/// Drop vanished players `sender` may not see from a roster listing.
/// Counts derived from the filtered list never leak hidden players.
fn retain_visible(
    state: &ProxyState,
    sender: &CommandSender<'_>,
    players: &mut Vec<crate::state::ConnectedPlayerInfo>,
) {
    players.retain(|p| !state.perms.is_hidden(p.uuid) || can_see_hidden(state, sender, p.uuid));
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
            let notice = state.brand_text(&state.bans.format_mute_notice(&outcome.punishment, now_millis()));
            let _ = p.control_tx.send(PlayerControl::SendFormattedChat(notice));
        }
    } else if outcome.punishment.punishment_type.is_warning()
        && let Some(p) = state.find_player(&outcome.punishment.name)
    {
        let notice = state.brand_text(&format!(
            "&e[北辰] &7Has recibido una advertencia de &e{}&8: &f{} &8(&7ID &f#{}&8)",
            outcome.punishment.operator, outcome.punishment.reason, outcome.punishment.id
        ));
        let _ = p.control_tx.send(PlayerControl::SendFormattedChat(notice));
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
                    .map(|(k, v)| format!("&e{k} &8(&7{v}&8)"))
                    .collect();
                return CommandOutcome::Handled(vec![format!(
                    "&6[北辰] &cBackends &8» {}",
                    servers.join("&7, ")
                )]);
            }
            if !has_any_perm(state, &sender, &["velocity.command.server", "beichen.proxy.server"]) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7No tienes permiso para &e/server&7.".into()]);
            }
            let current_server = sender.current_server.unwrap_or("");
            if parts.len() < 2 {
                let servers: Vec<String> = state
                    .config
                    .read()
                    .servers
                    .backends
                    .keys()
                    .map(|s| {
                        if s.eq_ignore_ascii_case(current_server) {
                            format!("&a{s}")
                        } else {
                            format!("&e{s}")
                        }
                    })
                    .collect();
                return CommandOutcome::Handled(vec![
                    format!("&6[北辰] &cServidor actual &8» &a{current_server}"),
                    format!("&6[北辰] &cDisponibles &8» {}", servers.join("&7, ")),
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
                    "&c[北辰] &7El servidor &e{target} &7no existe."
                )]);
            };
            if resolved_target.eq_ignore_ascii_case(current_server) {
                return CommandOutcome::Handled(vec![format!(
                    "&e[北辰] &7Ya estás conectado a &a{resolved_target}&7."
                )]);
            }
            CommandOutcome::SwitchServer {
                message: format!("&a[北辰] &7Conectando a &e{resolved_target}&7..."),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7No tienes permiso para &e/hub&7.".into()]);
            }
            CommandOutcome::SwitchServer {
                target: target.clone(),
                message: format!("&a[北辰] &7Volviendo a &e{target}&7..."),
            }
        }

        "glist" => {
            if !has_any_perm(state, &sender, &["velocity.command.glist", "beichen.proxy.glist"]) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7No tienes permiso para &e/glist&7.".into()]);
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
            // Optional server scope (`/glist [servidor]`), matching tab-completion.
            let scope: Option<String> = match parts.get(1) {
                Some(raw) if !raw.eq_ignore_ascii_case("all") => {
                    match servers.iter().find(|s| s.eq_ignore_ascii_case(raw)) {
                        Some(found) => Some(found.clone()),
                        None => {
                            return CommandOutcome::Handled(vec![format!(
                                "&c[北辰] &7El servidor &e{raw} &7no existe."
                            )]);
                        }
                    }
                }
                _ => None,
            };
            let mut shown: Vec<_> = match &scope {
                Some(s) => all
                    .iter()
                    .filter(|p| p.current_server.eq_ignore_ascii_case(s))
                    .collect(),
                None => all.iter().collect(),
            };
            // Vanished players are invisible here (names and counts)
            // unless the viewer holds vanish-see.
            shown.retain(|p| !state.perms.is_hidden(p.uuid) || can_see_hidden(state, &sender, p.uuid));
            let mut lines = vec![format!("&6[北辰] &cJugadores en línea &8» &e{}", shown.len())];
            for s in servers {
                if scope.as_ref().is_some_and(|sc| !sc.eq_ignore_ascii_case(&s)) {
                    continue;
                }
                let names: Vec<String> = shown
                    .iter()
                    .filter(|p| p.current_server.eq_ignore_ascii_case(&s))
                    .map(|p| format!("&f{}&8(&7{}&8)", p.username, p.protocol.name()))
                    .collect();
                lines.push(format!(
                    "  &8[&a{s}&8] &8(&e{}&8)&8: {}",
                    names.len(),
                    if names.is_empty() {
                        "&7ninguno".to_owned()
                    } else {
                        names.join("&7, ")
                    }
                ));
            }
            CommandOutcome::Handled(lines)
        }

        // Staff-only client-version listing. Versions come from each player's
        // edge handshake (`ConnectedPlayerInfo::protocol`, the protocol the
        // client actually connected with) — never from the backend handshake,
        // which is a common proxy->backend protocol for every player (C04).
        // No addresses or connection details are ever shown here.
        "viaver" | "viaversion" | "vvbukkit" => {
            if !has_any_perm(state, &sender, VIAVER_PERMS) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7No tienes permiso para &e/viaver&7.".into()]);
            }
            let usage = || {
                vec![
                    "&cUso &8» &7&o/viaver list [servidor]".to_owned(),
                    "&6[北辰] &7Muestra los jugadores en línea agrupados por su versión real de cliente.".to_owned(),
                ]
            };
            let Some(&sub) = parts.get(1) else {
                let mut lines = usage();
                if !sender.is_console
                    && let Some(me) = state.find_player(sender.name)
                {
                    lines.push(format!(
                        "&6[北辰] &cTu versión &8» &e{} &8(&7protocolo &f{}&8)",
                        me.protocol.name(),
                        me.protocol.protocol()
                    ));
                }
                return CommandOutcome::Handled(lines);
            };
            if !sub.eq_ignore_ascii_case("list") {
                return CommandOutcome::Handled(usage());
            }
            let scope: Option<String> = match parts.get(2) {
                Some(raw) if !raw.eq_ignore_ascii_case("all") => {
                    let found = state
                        .config
                        .read()
                        .servers
                        .backends
                        .keys()
                        .find(|k| k.eq_ignore_ascii_case(raw))
                        .cloned();
                    match found {
                        Some(found) => Some(found),
                        None => {
                            return CommandOutcome::Handled(vec![format!(
                                "&c[北辰] &7El servidor &e{raw} &7no existe."
                            )]);
                        }
                    }
                }
                _ => None,
            };
            let mut players = match &scope {
                Some(s) => state.players_on_server(s),
                None => state.all_players(),
            };
            retain_visible(state, &sender, &mut players);
            if players.is_empty() {
                let where_msg = match &scope {
                    Some(s) => format!("&e[北辰] &7No hay jugadores conectados en &e{s}&7."),
                    None => "&e[北辰] &7No hay jugadores conectados.".to_owned(),
                };
                return CommandOutcome::Handled(vec![where_msg]);
            }
            // Group by real client protocol, newest first; names sorted inside
            // each group so output is stable regardless of join order.
            let mut groups: Vec<(beichen_via::ProtocolVersion, Vec<String>)> = Vec::new();
            for p in &players {
                match groups.iter_mut().find(|(v, _)| *v == p.protocol) {
                    Some((_, names)) => names.push(p.username.clone()),
                    None => groups.push((p.protocol, vec![p.username.clone()])),
                }
            }
            groups.sort_by(|a, b| b.0.protocol().cmp(&a.0.protocol()));
            let mut lines = vec![match &scope {
                Some(s) => format!(
                    "&6[北辰] &cVersiones en &e{s} &8(&e{} &7jugador(es)&8):",
                    players.len()
                ),
                None => format!(
                    "&6[北辰] &cVersiones en toda la red &8(&e{} &7jugador(es)&8):",
                    players.len()
                ),
            }];
            for (ver, mut names) in groups {
                names.sort_by_key(|n| n.to_ascii_lowercase());
                lines.push(format!(
                    "  &e{} &8(&7protocolo &f{}&8)&8: &f{}",
                    ver.name(),
                    ver.protocol(),
                    names.join("&7, &f")
                ));
            }
            CommandOutcome::Handled(lines)
        }

        "find" => {
            if !has_any_perm(state, &sender, &["beichen.proxy.find", "velocity.command.find"]) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/find&7.".into()]);
            }
            let Some(&who) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/find <jugador>".into()]);
            };
            match state.find_player(who) {
                // A vanished player reads as offline to a viewer
                // without vanish-see — never leak server or IP.
                Some(p) if state.perms.is_hidden(p.uuid) && !can_see_hidden(state, &sender, p.uuid) => {
                    CommandOutcome::Handled(vec![format!("&c[北辰] &e{who} &7no está conectado.")])
                }
                Some(p) => CommandOutcome::Handled(vec![format!(
                    "&6[北辰] &a{} &7está en &e{} &8(&7MC &e{}&8, &7proto &f{}&8, &7IP &f{}&8).",
                    p.username,
                    p.current_server,
                    p.protocol.name(),
                    p.protocol.protocol(),
                    p.peer.ip(),
                )]),
                None => CommandOutcome::Handled(vec![format!("&c[北辰] &e{who} &7no está conectado.")]),
            }
        }

        "send" => {
            if !has_any_perm(state, &sender, &["velocity.command.send", "beichen.proxy.send"]) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/send&7.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/send <jugador|all|current> <servidor>".into(),
                ]);
            }
            let who = parts[1];
            let target_srv = parts[2];
            if !state.config.read().servers.backends.contains_key(target_srv) {
                return CommandOutcome::Handled(vec![format!(
                    "&c[北辰] &7Servidor &e{target_srv} &7no encontrado."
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
                "&a[北辰] &7Enviando &e{n} &7jugador(es) a &e{target_srv}&7."
            )])
        }

        "alert" => {
            if !has_any_perm(state, &sender, &["beichen.proxy.alert"]) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/alert&7.".into()]);
            }
            if parts.len() < 2 {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/alert <mensaje>".into()]);
            }
            let msg = format!("&8[&c&lAlerta 北辰&8] &f{}", parts[1..].join(" "));
            state.broadcast_chat(&msg);
            CommandOutcome::Handled(vec!["&a[北辰] &7Alerta enviada.".into()])
        }

        "skin" => {
            let Some(&sub) = parts.get(1) else {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/skin <jugador|clear|update|url <https://...> [slim|classic]|set <jugador> <skin|clear|url>>".into(),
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
                    return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/skin set&7.".into()]);
                }
                if parts.len() < 4 {
                    return CommandOutcome::Handled(vec![
                        "&cUso &8» &7&o/skin set <jugador> <skin|clear|url <https://...> [slim|classic]>".into(),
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
                    (refreshed, format!("&a[北辰] &7Skin de &e{target_name} &7restablecida."))
                } else if skin_arg.eq_ignore_ascii_case("url") {
                    let Some(&raw_url) = parts.get(4) else {
                        return CommandOutcome::Handled(vec![
                            "&cUso &8» &7&o/skin set <jugador> url <https://...> [slim|classic]".into(),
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
                                format!("&a[北辰] &7Skin URL &8(&e{variant}&8) &7aplicada a &e{target_name}&7."),
                            )
                        }
                        Err(e) => {
                            return CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]);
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
                        format!("&a[北辰] &7Skin de &e{target_name} &7cambiada a &e{skin_arg}&7."),
                    )
                };

                if let Some(online) = state.find_player(&target_name) {
                    if !new_props.is_empty() && !state.skins.should_defer_refresh(&online.current_server) {
                        let _ = online.control_tx.send(PlayerControl::RefreshSkin(new_props));
                    } else {
                        let note = state.brand_text(
                            "&6[北辰] &7Un administrador actualizó tu skin &8(&7se aplicará al cambiar de servidor o reconectar&8).",
                        );
                        let _ = online.control_tx.send(PlayerControl::SendFormattedChat(note));
                    }
                }
                return CommandOutcome::Handled(vec![summary]);
            }

            if sender.is_console {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/skin set <jugador> <skin|clear|url <url>>".into(),
                ]);
            }

            if !has_any_perm(
                state,
                &sender,
                &["skinsrestorer.command.skin", "skinsrestorer.player", "beichen.proxy.skin"],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/skin&7.".into()]);
            }

            let bypass_cd = has_any_perm(
                state,
                &sender,
                &["skinsrestorer.bypasscooldown", "beichen.proxy.skin.bypass", "beichen.proxy.admin"],
            );
            if let Some(rem) = state.skins.check_cooldown(sender.name, bypass_cd) {
                return CommandOutcome::Handled(vec![format!(
                    "&c[北辰] &7Espera &e{rem}s &7antes de cambiar tu skin de nuevo. &8(&7Wait &e{rem}s&8)"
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
                        "&a[北辰] &7Skin restablecida. Se aplicará al cambiar de servidor o reconectar.".into(),
                    ]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: refreshed,
                    messages: vec!["&a[北辰] &7Skin restablecida. Aplicando al instante...".into()],
                };
            }

            if sub.eq_ignore_ascii_case("update") {
                let fresh = state.skins.fetch_signed_skin_fresh(sender.name).await;
                let Some(prop) = fresh else {
                    return CommandOutcome::Handled(vec![
                        "&c[北辰] &7No se encontró una textura oficial de Mojang para actualizar.".into(),
                    ]);
                };
                if !bypass_cd {
                    state.skins.record_cooldown(sender.name);
                }
                if defer {
                    return CommandOutcome::Handled(vec![
                        "&a[北辰] &7Skin actualizada en caché. Se aplicará al cambiar de servidor o reconectar.".into(),
                    ]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: vec![prop],
                    messages: vec!["&a[北辰] &7Skin actualizada desde Mojang. Aplicando...".into()],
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
                    return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/skin url&7.".into()]);
                }
                let Some(&raw_url) = parts.get(2) else {
                    return CommandOutcome::Handled(vec![
                        "&cUso &8» &7&o/skin url <https://...> [slim|classic]".into(),
                    ]);
                };
                if let Err(e) = crate::skins::SkinService::validate_public_skin_url(raw_url) {
                    return CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]);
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
                                "&a[北辰] &7Skin URL &8(&e{variant}&8) &7guardada. Se aplicará al cambiar de servidor o reconectar."
                            )]);
                        }
                        return CommandOutcome::RefreshSkin {
                            properties: vec![prop],
                            messages: vec![format!(
                                "&a[北辰] &7Skin URL &8(&e{variant}&8) &7generada con MineSkin. Aplicando al instante..."
                            )],
                        };
                    }
                    Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
                }
            }

            if !crate::skins::SkinService::is_valid_skin_name(sub) {
                return CommandOutcome::Handled(vec![
                    "&c[北辰] &7Nombre de skin inválido &8(&7solo letras, números y _, 1–16 caracteres&8)."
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
                        "&a[北辰] &7Skin cambiada a &e{sub}&7. Se aplicará al cambiar de servidor o reconectar."
                    )]);
                }
                return CommandOutcome::RefreshSkin {
                    properties: vec![prop],
                    messages: vec![format!(
                        "&a[北辰] &7Skin cambiada a &e{sub}&7. Aplicando al instante..."
                    )],
                };
            }
            CommandOutcome::Handled(vec![format!(
                "&e[北辰] &7Skin &e{sub} &7guardada &8(&7no se pudo obtener textura firmada de Mojang ahora&8)."
            )])
        }

        // ==================== 3-in-1 beichen-auth Player Commands ====================
        "changepassword" | "cpw" | "cp" if auth_active && !sender.is_console => {
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/changepassword <actual> <nueva>".into(),
                ]);
            }
            match state.auth.change_password(sender.name, parts[1], parts[2]).await {
                Ok(()) => CommandOutcome::Handled(vec!["&a[北辰] &7Contraseña actualizada.".into()]),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
            }
        }

        "logout" if auth_active && !sender.is_console => {
            if let Err(e) = state.auth.logout(sender.name).await {
                return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]);
            }
            CommandOutcome::LogoutToLimbo {
                messages: vec!["&e[北辰] &7Sesión cerrada. Volviendo a la pantalla de inicio de sesión...".into()],
            }
        }

        "unregister" if auth_active && !sender.is_console => {
            let pw = parts.get(1).copied().unwrap_or("");
            match state.auth.unregister_self(sender.name, pw).await {
                Ok(()) => CommandOutcome::Kick {
                    messages: vec!["&a[北辰] &7Tu cuenta ha sido eliminada.".into()],
                    reason: "&e&l北辰 &8» &7Cuenta eliminada / Account unregistered.".into(),
                },
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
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
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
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
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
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
                            "&c[北辰] &7Tu rango requiere &62FA obligatorio&7; no puedes desactivarlo.".into(),
                        ]);
                    }
                }
            }
            match state.auth.handle_totp_command(sender.name, &parts[1..]).await {
                Ok(lines) => CommandOutcome::Handled(lines),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
            }
        }

        "email" if auth_active && !sender.is_console => {
            match state.auth.handle_email_command(sender.name, &parts[1..]).await {
                Ok(lines) => CommandOutcome::Handled(lines),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7{e}")]),
            }
        }

        // ==================== 3-in-1 beichen-auth Admin Commands ====================
        // The proxy's own administrative root is reserved even when auth
        // is off: never pass credentials or its completion queries upstream.
        "beichenauth" if !auth_active => CommandOutcome::Handled(Vec::new()),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso de administrador de auth.".into()]);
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
                            "&a[北辰] &7Revocado(s) &e{removed} &7IP-ban(s) persistido(s) para &e{ip}&7."
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Ok(AuthCmdResult::ForceLoginTarget { target, mut messages }) => {
                    if state.trigger_limbo_forcelogin(&target) {
                        messages.push(format!("&a[北辰] &e{target} &7liberado del Auth Limbo."));
                    } else {
                        messages.push(format!("&e[北辰] &e{target} &7no estaba esperando en Auth Limbo."));
                    }
                    CommandOutcome::Handled(messages)
                }
                Ok(AuthCmdResult::ReplyAndKick { messages, kick_reason }) => CommandOutcome::Kick {
                    messages,
                    reason: kick_reason,
                },
                Ok(AuthCmdResult::ReplyAndLogout(messages)) => CommandOutcome::LogoutToLimbo { messages },
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/ban&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/ban [-s] <jugador> [razón]".into()]);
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
                        "&c[北辰] &e{target_name} &7baneado permanentemente &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/tempban&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/tempban [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                        "&c[北辰] &e{target_name} &7baneado por &e{dur_label} &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            }
        }

        "ipban" | "banip" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ipban.perma", "ab.ipban.*", "ab.ban.*", "ab.all",
                    "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.ipban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/ipban&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/ipban [-s] <jugador|IP|CIDR> [razón]".into()]);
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
                        "&c[北辰] &7No se conoce la IP de &e{raw_target}&7. Especifica una IP o rango CIDR."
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
                        "&c[北辰] &7IP/rango &e{ip_or_cidr} &8(&f{target_name}&8) &7baneado permanentemente &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            }
        }

        "tempipban" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &[
                    "ab.ipban.temp", "ab.ipban.*", "ab.ban.*", "ab.all",
                    "libertybans.ban.do.target.ip", "libertybans.ban.do.*", "libertybans.ban.*", "libertybans.*",
                    "beichen.bans.tempipban", "beichen.bans.*", "beichen.proxy.admin",
                ],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/tempipban&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/tempipban [-s] <jugador|IP|CIDR> <duración|#layout> [razón]".into(),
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
                        "&c[北辰] &7No se conoce la IP de &e{}&7. Especifica una IP o rango CIDR.",
                        args[0]
                    )]);
                };
                (name, found_ip.to_string(), Some(found_ip))
            };
            let keys = vec![target_name.to_ascii_lowercase(), ip_or_cidr.to_ascii_lowercase()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                        "&c[北辰] &7IP/rango &e{ip_or_cidr} &8(&f{target_name}&8) &7baneado por &e{dur_label} &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/mute&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/mute [-s] <jugador> [razón]".into()]);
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
                        "&6[北辰] &e{target_name} &7silenciado permanentemente &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/tempmute&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/tempmute [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                        "&6[北辰] &e{target_name} &7silenciado por &e{dur_label} &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/warn&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/warn [-s] <jugador> [razón]".into()]);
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
                        "&e[北辰] &7Advertencia emitida a &e{target_name} &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )];
                    if let Some(ref esc) = out.escalated {
                        lines.push(format!(
                            "&c[北辰] &7AutoWarn escaló a &c{} &8(&f#{}&8)",
                            esc.punishment.punishment_type, esc.punishment.id
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/tempwarn&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            if args.len() < 2 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/tempwarn [-s] <jugador> <duración|#layout> [razón]".into(),
                ]);
            }
            let (target_name, target_uuid, target_ip) = resolve_target_player(state, args[0]).await;
            let keys = vec![target_name.to_ascii_lowercase(), target_uuid.simple().to_string()];
            let (dur_ms, calc) = match state.bans.resolve_duration(&keys, args[1]).await {
                Ok(v) => v,
                Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                        "&e[北辰] &7Advertencia temporal emitida a &e{target_name} &8(&f#{}&8)&8: &f{}",
                        out.punishment.id, out.punishment.reason
                    )];
                    if let Some(ref esc) = out.escalated {
                        lines.push(format!(
                            "&c[北辰] &7AutoWarn escaló a &c{} &8(&f#{}&8)",
                            esc.punishment.punishment_type, esc.punishment.id
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/kick&7.".into()]);
            }
            let (silent, args) = extract_silent_flag(&parts[1..]);
            let Some(&raw_target) = args.first() else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/kick [-s] <jugador> [razón]".into()]);
            };
            let Some(online) = state.find_player(raw_target) else {
                return CommandOutcome::Handled(vec![format!("&c[北辰] &e{raw_target} &7no está conectado.")]);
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
                        "&c[北辰] &e{} &7expulsado &8(&f#{}&8)&8: &f{}",
                        online.username, out.punishment.id, out.punishment.reason
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/unban&7.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/unban <jugador|IP>".into()]);
            };
            let uuid_opt = if raw_target.parse::<IpAddr>().is_ok() {
                None
            } else {
                let (_name, u, _ip) = resolve_target_player(state, raw_target).await;
                Some(u)
            };
            match state.bans.unban(raw_target, uuid_opt).await {
                Ok(0) => CommandOutcome::Handled(vec![format!(
                    "&e[北辰] &e{raw_target} &7no tiene ningún ban activo."
                )]),
                Ok(n) => CommandOutcome::Handled(vec![format!(
                    "&a[北辰] &7Se eliminaron &e{n} &7ban(s) activo(s) de &e{raw_target}&7."
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/unmute&7.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/unmute <jugador>".into()]);
            };
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.unmute(&name, Some(u)).await {
                Ok(0) => CommandOutcome::Handled(vec![format!(
                    "&e[北辰] &e{name} &7no está silenciado."
                )]),
                Ok(n) => {
                    if let Some(p) = state.find_player(&name) {
                        let note = state.brand_text("&a[北辰] &7Tu silencio ha sido levantado.");
                        let _ = p.control_tx.send(PlayerControl::SendFormattedChat(note));
                    }
                    CommandOutcome::Handled(vec![format!(
                        "&a[北辰] &7Se eliminaron &e{n} &7mute(s) activo(s) de &e{name}&7."
                    )])
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/unwarn&7.".into()]);
            }
            let Some(&arg) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/unwarn <id|jugador>".into()]);
            };
            if let Ok(id) = arg.trim_start_matches('#').parse::<i32>() {
                match state.bans.unwarn_by_id(id).await {
                    Ok(true) => CommandOutcome::Handled(vec![format!(
                        "&a[北辰] &7Advertencia &f#{id} &7eliminada."
                    )]),
                    Ok(false) => CommandOutcome::Handled(vec![format!(
                        "&c[北辰] &7No existe sanción activa con ID &f#{id}&7."
                    )]),
                    Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
                }
            } else {
                let (name, u, _ip) = resolve_target_player(state, arg).await;
                match state.bans.unwarn_all(&name, Some(u)).await {
                    Ok(n) => CommandOutcome::Handled(vec![format!(
                        "&a[北辰] &7Se eliminaron &e{n} &7advertencia(s) activa(s) de &e{name}&7."
                    )]),
                    Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/check&7.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/check <jugador|IP>".into()]);
            };
            let is_ip_query = raw_target.parse::<IpAddr>().is_ok();
            let (name, u_opt, ip_opt) = if let Ok(ip) = raw_target.parse::<IpAddr>() {
                (ip.to_string(), None, Some(ip))
            } else {
                let (n, u, ip) = resolve_target_player(state, raw_target).await;
                (n, Some(u), ip)
            };
            let active = match state.bans.active_for(&name, u_opt, ip_opt).await {
                Ok(rows) => rows,
                Err(e) => return CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            };
            let notes = if let Some(u) = u_opt {
                state.bans.active_notes(&name, Some(u)).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            let history = state.bans.history(&name, u_opt, 10).await.unwrap_or_default();
            let online_info = if !is_ip_query {
                state
                    .find_player(&name)
                    .map(|p| (p.current_server, p.protocol.name().to_owned()))
            } else {
                None
            };
            let is_premium = if !is_ip_query && state.auth.is_ready() {
                state
                    .auth
                    .store()
                    .get_by_name(&name)
                    .await
                    .ok()
                    .flatten()
                    .map(|a| a.is_premium)
            } else {
                None
            };
            let mut alts = Vec::new();
            if state.auth.is_ready()
                && let Some(ip) = ip_opt
                && let Ok(list) = state.auth.store().list_accounts_by_ip(&ip.to_string()).await
            {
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
                    alts.push(format_alt_entry(&acc_name, banned, online));
                }
            }
            let lines = format_check_report(
                &name,
                u_opt,
                ip_opt,
                is_ip_query,
                online_info.as_ref().map(|(s, v)| (s.as_str(), v.as_str())),
                is_premium,
                &active,
                &notes,
                &history,
                &alts,
                now_millis(),
            );
            CommandOutcome::Handled(lines)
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/history&7.".into()]);
            }
            let Some(&raw_target) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/history <jugador> [límite]".into()]);
            };
            let limit = parts
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, 50);
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.history(&name, Some(u), limit).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![format!(
                    "&6[北辰] &e{name} &7no tiene historial de sanciones."
                )]),
                Ok(rows) => {
                    let mut lines = vec![format!(
                        "&6[北辰] &cHistorial de &e{name} &8(&7últimas &e{}&8):",
                        rows.len()
                    )];
                    for p in rows {
                        let dur = if p.end < 0 {
                            "Permanente".to_owned()
                        } else {
                            format_duration_ms((p.end - p.start).max(0))
                        };
                        let col = punishment_type_color(p.punishment_type);
                        lines.push(format!(
                            "  &8#&f{} {}{} &8(&e{dur}&8) &8| &7{} &8(&7Por &e{}&8)",
                            p.id, col, p.punishment_type, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/warns&7.".into()]);
            }
            let raw_target = match target_arg {
                Some(t) => t,
                None if !sender.is_console => sender.name,
                None => return CommandOutcome::Handled(vec!["&cUso &8» &7&o/warns <jugador>".into()]),
            };
            let (name, u, _ip) = resolve_target_player(state, raw_target).await;
            match state.bans.active_warnings(&name, Some(u)).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![format!(
                    "&a[北辰] &e{name} &7tiene &a0 &7advertencias activas."
                )]),
                Ok(rows) => {
                    let mut lines = vec![format!(
                        "&e[北辰] &cAdvertencias activas de &e{name} &8(&e{}&8):",
                        rows.len()
                    )];
                    for p in rows {
                        lines.push(format!(
                            "  &8#&f{} &8| &7{} &8(&7Por &e{}&8)",
                            p.id, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/banlist&7.".into()]);
            }
            let limit = parts
                .get(1)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(15)
                .clamp(1, 50);
            match state.bans.banlist(limit).await {
                Ok(rows) if rows.is_empty() => CommandOutcome::Handled(vec![
                    "&a[北辰] &7No hay sanciones activas.".into(),
                ]),
                Ok(rows) => {
                    let now = now_millis();
                    let mut lines = vec![format!("&6[北辰] &cSanciones activas &8(&e{}&8):", rows.len())];
                    for p in rows {
                        let rem = p
                            .remaining_ms(now)
                            .map(format_duration_ms)
                            .unwrap_or_else(|| "Permanente".to_owned());
                        let col = punishment_type_color(p.punishment_type);
                        lines.push(format!(
                            "  &8#&f{} {}{} &f{} &8(&e{rem}&8) &8| &7{} &8(&7Por &e{}&8)",
                            p.id, col, p.punishment_type, p.name, p.reason, p.operator
                        ));
                    }
                    CommandOutcome::Handled(lines)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/change-reason&7.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec![
                    "&cUso &8» &7&o/change-reason <id> <nueva razón>".into(),
                ]);
            }
            let Ok(id) = parts[1].trim_start_matches('#').parse::<i32>() else {
                return CommandOutcome::Handled(vec!["&c[北辰] &7ID inválido.".into()]);
            };
            let new_reason = parts[2..].join(" ");
            match state.bans.change_reason(id, &new_reason).await {
                Ok(true) => CommandOutcome::Handled(vec![format!(
                    "&a[北辰] &7Razón de la sanción &f#{id} &7actualizada a &8» &f{new_reason}"
                )]),
                Ok(false) => CommandOutcome::Handled(vec![format!(
                    "&c[北辰] &7No se encontró ninguna sanción con ID &f#{id}&7."
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            }
        }

        "note" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.use", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/note&7.".into()]);
            }
            if parts.len() < 3 {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/note <jugador> <texto>".into()]);
            }
            let (target_name, target_uuid, _) = resolve_target_player(state, parts[1]).await;
            let text = parts[2..].join(" ");
            match state
                .bans
                .add_note(&target_name, &target_uuid.simple().to_string(), sender.name, &text)
                .await
            {
                Ok(p) => CommandOutcome::Handled(vec![format!(
                    "&a[北辰] &7Nota &f#{} &7añadida a &e{target_name}&8: &f{}",
                    p.id, p.reason
                )]),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            }
        }

        "notes" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.view", "ab.check", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/notes&7.".into()]);
            }
            let Some(&raw) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/notes <jugador>".into()]);
            };
            let (target_name, target_uuid, _) = resolve_target_player(state, raw).await;
            match state.bans.active_notes(&target_name, Some(target_uuid)).await {
                Ok(notes) if notes.is_empty() => CommandOutcome::Handled(vec![format!(
                    "&6[北辰] &e{target_name} &7no tiene notas de moderación."
                )]),
                Ok(notes) => {
                    let mut out = vec![format!("&6[北辰] &cNotas de &e{target_name} &8(&e{}&8):", notes.len())];
                    for n in notes {
                        out.push(format!("  &8#&f{} &8(&e{}&8)&8: &7{}", n.id, n.operator, n.reason));
                    }
                    CommandOutcome::Handled(out)
                }
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
            }
        }

        "delnote" if bans_active => {
            if !has_any_perm(
                state,
                &sender,
                &["ab.note.delete", "ab.all", "libertybans.note", "libertybans.*", "beichen.bans.note", "beichen.bans.*", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/delnote&7.".into()]);
            }
            let Some(&raw_id) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/delnote <id>".into()]);
            };
            let Ok(id) = raw_id.trim_start_matches('#').parse::<i32>() else {
                return CommandOutcome::Handled(vec!["&c[北辰] &7ID inválido.".into()]);
            };
            match state.bans.delete_note_by_id(id).await {
                Ok(true) => CommandOutcome::Handled(vec![format!("&a[北辰] &7Nota &f#{id} &7eliminada.")]),
                Ok(false) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Nota &f#{id} &7no encontrada.")]),
                Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error &8» &c{e}")]),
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
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/alts&7.".into()]);
            }
            let Some(&query) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["&cUso &8» &7&o/alts <jugador|ip>".into()]);
            };
            let target_ip = if query.parse::<IpAddr>().is_ok() {
                query.to_owned()
            } else {
                let (_, _, ip_opt) = resolve_target_player(state, query).await;
                let Some(found) = ip_opt else {
                    return CommandOutcome::Handled(vec![format!(
                        "&c[北辰] &7No se conoce la IP de &e{query}&7."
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
                    "&e[北辰] &7No hay cuentas registradas en &e{target_ip}&7."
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
                entries.push(format_alt_entry(&acc_name, banned, online));
            }
            CommandOutcome::Handled(vec![format!(
                "&6[北辰] &cAlts en IP &8(&e{}&8) &8» {}",
                entries.len(),
                entries.join("&7, ")
            )])
        }

        // ==================== Proxy Administration ====================
        "reload" if sender.is_console => match state.reload_config() {
            Ok(()) => {
                let _ = state.perms.sync_from_db().await;
                CommandOutcome::Handled(vec!["&a[北辰] &7Configuración y permisos recargados.".into()])
            }
            Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error al recargar &8» &c{e}")]),
        },

        "proxy" => {
            if !has_any_perm(
                state,
                &sender,
                &["velocity.command.plugins", "velocity.command.reload", "beichen.proxy.admin"],
            ) {
                return CommandOutcome::Handled(vec!["&c[北辰] &7Sin permiso para &e/proxy&7.".into()]);
            }
            match parts.get(1).copied().unwrap_or("status") {
                "reload" => match state.reload_config() {
                    Ok(()) => {
                        let _ = state.perms.sync_from_db().await;
                        CommandOutcome::Handled(vec!["&a[北辰] &7Configuración recargada.".into()])
                    }
                    Err(e) => CommandOutcome::Handled(vec![format!("&c[北辰] &7Error al recargar &8» &c{e}")]),
                },
                _ => {
                    use std::sync::atomic::Ordering::Relaxed;
                    let up = state.started_at.elapsed().as_secs();
                    CommandOutcome::Handled(vec![format!(
                        "&6[北辰] &ebeichenmc-proxy &8| &7uptime=&f{up}s &8| &7players=&a{} &8| &7conns=&f{} &8| &7auth=&e{:?} &8| &7bans={} &8| &7passthrough=&f{} &8| &7via=&f{} &8| &7switches=&f{} &8| &7bans_blk=&c{} &8| &7mutes_blk=&6{} &8| &7tcp_info=&f{}",
                        state.player_count(),
                        state.firewall.active_connections(),
                        state.auth.resolved_schema(),
                        if state.bans.is_ready() { "&atrue" } else { "&cfalse" },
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
/// For a proxy-owned root the result is always `Some` — possibly with zero
/// candidates — so a denied/over-limit viewer never leaks the request to the
/// backend (C06). Ownership mirrors execution: `/hub`/`/lobby` only when the
/// proxy would switch servers, auth aliases only when auth is enabled
/// (the proxy's own administrative root is reserved), and moderation
/// roots only when bans are enabled.
pub fn complete_proxy_command(
    state: &ProxyState,
    uuid: Uuid,
    username: &str,
    current_server: &str,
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
    let auth_active = state.auth.mode() != AuthMode::Disabled;
    let bans_active = state.bans.enabled();
    let is_proxy_root = match root.as_str() {
        "server" | "send" | "glist" | "viaver" | "viaversion" | "vvbukkit" | "find" | "alert"
        | "skin" | "proxy" => true,
        // /hub and /lobby belong to the backend unless the proxy would switch.
        "hub" | "lobby" => hub_switch_target(state, current_server).is_some(),
        "alts" => true,
        "beichenauth" => true,
        "changepassword" | "cpw" | "cp" | "logout" | "unregister" | "premium" | "cracked" | "2fa" | "totp"
        | "email" | "authme" | "limboauth" | "fastlogin" => auth_active,
        _ => bans_active && !ban_command_perms(&root).is_empty(),
    };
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
    // Completion names never expose vanished players to a viewer
    // without vanish-see (find/send/skin targets alike).
    let online_players = || -> Vec<String> {
        state
            .all_players()
            .into_iter()
            .filter(|p| !state.perms.is_hidden(p.uuid) || can_see_hidden(state, &sender, p.uuid))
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
        "viaver" | "viaversion" | "vvbukkit" => {
            if has_any_perm(state, &sender, VIAVER_PERMS) {
                if arg_index == 1 {
                    candidates.push("list".into());
                } else if arg_index == 2
                    && words.get(1).is_some_and(|w| w.eq_ignore_ascii_case("list"))
                {
                    candidates.push("all".into());
                    candidates.extend(backend_servers());
                }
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
        "beichenauth" | "authme" | "limboauth" | "fastlogin" if auth_active => {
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
            if has_any_perm(state, &sender, ban_command_perms(&root)) {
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
            if has_any_perm(state, &sender, ban_command_perms(&root)) {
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
            if has_any_perm(state, &sender, ban_command_perms(&root)) {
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

fn punishment_type_color(ptype: PunishmentType) -> &'static str {
    match ptype {
        PunishmentType::Ban
        | PunishmentType::TempBan
        | PunishmentType::IpBan
        | PunishmentType::TempIpBan
        | PunishmentType::Kick => "&c",
        PunishmentType::Mute | PunishmentType::TempMute => "&6",
        PunishmentType::Warning | PunishmentType::TempWarning => "&e",
        PunishmentType::Note => "&b",
    }
}

fn format_alt_entry(name: &str, banned: bool, online: bool) -> String {
    if banned {
        format!("&f{name} &c[BANEADO]")
    } else if online {
        format!("&f{name} &a[ONLINE]")
    } else {
        format!("&7{name} &8[OFFLINE]")
    }
}

#[allow(clippy::too_many_arguments)]
fn format_check_report(
    name: &str,
    uuid: Option<Uuid>,
    ip: Option<IpAddr>,
    is_ip_query: bool,
    online_info: Option<(&str, &str)>,
    is_premium: Option<bool>,
    active: &[beichen_bans::Punishment],
    notes: &[beichen_bans::Punishment],
    history: &[beichen_bans::Punishment],
    alts: &[String],
    now_ms: i64,
) -> Vec<String> {
    let mut lines = Vec::with_capacity(10 + active.len() * 2 + notes.len());
    if is_ip_query {
        lines.push(format!("&7Consultando IP &e&o{name}"));
    } else {
        let state_badge = if online_info.is_some() {
            "&8(&a&oONLINE&8)"
        } else {
            "&8(&c&oOFFLINE&8)"
        };
        lines.push(format!("&7Consultando a &e&o{name} {state_badge}"));
        if let Some((srv, proto)) = online_info {
            lines.push(format!("&cServidor &8» &a{srv} &8(&7MC &e{proto}&8)"));
        }
        if let Some(u) = uuid {
            lines.push(format!("&cUUID &8» &7{u}"));
        }
        if let Some(addr) = ip {
            lines.push(format!("&cIP &8» &7{addr}"));
        }
        if let Some(prem) = is_premium {
            lines.push(format!(
                "&cCuenta &8» {}",
                if prem { "&aPremium" } else { "&7No-Premium" }
            ));
        }
    }

    if active.is_empty() {
        lines.push("&cSanciones activas &8» &aNinguna".to_owned());
    } else {
        lines.push(format!("&cSanciones activas &8» &e{}", active.len()));
        for p in active {
            let rem = p
                .remaining_ms(now_ms)
                .map(format_duration_ms)
                .unwrap_or_else(|| "Permanente".to_owned());
            let col = punishment_type_color(p.punishment_type);
            lines.push(format!(
                "  &8#&f{} {}{} &8(&e{rem}&8) &8| &7Por &e{}",
                p.id, col, p.punishment_type, p.operator
            ));
            lines.push(format!("    &cRazón &8» &7{}", p.reason));
        }
    }

    if !notes.is_empty() {
        lines.push(format!("&cNotas de staff &8» &e{}", notes.len()));
        for n in notes.iter().take(5) {
            lines.push(format!("  &8#&f{} &7{} &8(&e{}&8)", n.id, n.reason, n.operator));
        }
        if notes.len() > 5 {
            lines.push(format!(
                "  &7... &8(&e+{} más&8, &7usa &e/notes {name}&8)",
                notes.len() - 5
            ));
        }
    }

    if history.is_empty() {
        lines.push("&cHistorial reciente &8» &7Sin registros".to_owned());
    } else {
        let shown = history.len().min(5);
        lines.push(format!(
            "&cHistorial reciente &8» &7{shown}/{} &8(&7usa &e/history {name}&8)",
            history.len()
        ));
        for h in history.iter().take(5) {
            let col = punishment_type_color(h.punishment_type);
            lines.push(format!(
                "  &8#&f{} {}{} &8| &7{} &8(&e{}&8)",
                h.id, col, h.punishment_type, h.reason, h.operator
            ));
        }
    }

    if !alts.is_empty() {
        let shown = alts.len().min(12);
        let mut alt_line = format!(
            "&cCuentas en misma IP &8» &e{}&8: {}",
            alts.len(),
            alts[..shown].join("&7, ")
        );
        if alts.len() > shown {
            alt_line.push_str(&format!(" &8(&e+{} más&8)", alts.len() - shown));
        }
        lines.push(alt_line);
    }

    lines
}

#[cfg(test)]
mod hub_passthrough_tests {
    use super::*;
    use crate::config::ProxyConfig;
    use crate::state::ConnectedPlayerInfo;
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
        let announced = announced_proxy_commands(&state, "meetups", id, "Player1");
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
        assert!(!announced_proxy_commands(&state, "lobby", id, "Player1").contains(&"hub"));

        assert!(matches!(
            try_handle_proxy_command(&state, id, "Player1", ip, "uhc", "hub").await,
            CommandOutcome::SwitchServer { target, .. } if target == "lobby"
        ));
        assert!(announced_proxy_commands(&state, "uhc", id, "Player1").contains(&"hub"));
    }

    fn staff_state(backends: &[(&str, &str)], try_order: &[&str]) -> Arc<ProxyState> {
        let mut cfg = ProxyConfig::default();
        cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
        cfg.forwarding_secret_file = None;
        cfg.servers.backends.clear();
        for (k, v) in backends {
            cfg.servers.backends.insert((*k).to_owned(), (*v).to_owned());
        }
        cfg.servers.try_order = try_order.iter().map(|s| (*s).to_owned()).collect();
        cfg.luckperms.users.insert(
            "Staff".to_owned(),
            vec!["beichen.proxy.viaver".to_owned(), "beichen.proxy.alert".to_owned()],
        );
        ProxyState::new(cfg, None).expect("state")
    }

    fn register_fake(
        state: &ProxyState,
        name: &str,
        protocol: beichen_via::ProtocolVersion,
        server: &str,
    ) -> Uuid {
        let uuid = Uuid::new_v4();
        let (control_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        state.register_player(ConnectedPlayerInfo {
            session_id: 1,
            uuid,
            username: name.to_owned(),
            protocol,
            peer: "127.0.0.1:1234".parse().unwrap(),
            current_server: server.to_owned(),
            control_tx,
        });
        uuid
    }

    fn handled_lines(outcome: CommandOutcome) -> Vec<String> {
        match outcome {
            CommandOutcome::Handled(lines) => lines,
            other => panic!("expected Handled, got {other:?}"),
        }
    }

    #[test]
    fn announcement_is_viewer_aware() {
        let state = staff_state(
            &[("lobby", "127.0.0.1:25600"), ("uhc", "127.0.0.1:25610")],
            &["lobby", "uhc"],
        );
        // Default-group viewer: server/glist/skin (granted by default group),
        // never staff roots.
        let plain = announced_proxy_commands(&state, "uhc", Uuid::new_v4(), "Player1");
        assert!(plain.contains(&"server"));
        assert!(plain.contains(&"glist"));
        for staff_root in ["alert", "viaver", "viaversion", "vvbukkit", "ban", "send", "proxy"] {
            assert!(!plain.contains(&staff_root), "{staff_root} leaked to plain viewer");
        }
        // Staff viewer sees viaver roots + alert.
        let staff = announced_proxy_commands(&state, "uhc", Uuid::new_v4(), "Staff");
        for root in ["viaver", "viaversion", "vvbukkit", "alert"] {
            assert!(staff.contains(&root), "{root} missing for staff viewer");
        }
    }

    #[tokio::test]
    async fn viaver_list_groups_by_real_client_protocol_and_scopes_by_server() {
        use beichen_via::ProtocolVersion;
        let state = staff_state(
            &[("lobby", "127.0.0.1:25600"), ("uhc", "127.0.0.1:25610")],
            &["lobby", "uhc"],
        );
        register_fake(&state, "Native", ProtocolVersion::V26_4, "lobby");
        register_fake(&state, "Old", ProtocolVersion::V1_21_4, "uhc");
        register_fake(&state, "Mid", ProtocolVersion::V1_21_11, "uhc");
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let staff = Uuid::new_v4();

        // Unscoped: everyone, grouped by real edge protocol (769/774/778).
        let lines = handled_lines(
            try_handle_proxy_command(&state, staff, "Staff", ip, "lobby", "viaver list").await,
        );
        let raw_joined = lines.join("\n");
        assert!(raw_joined.contains("&e1.21.4"), "expected colorized version: {raw_joined}");
        let joined = crate::status::strip_formatting(&raw_joined);
        assert!(joined.contains("1.21.4 (protocolo 769): Old"), "{joined}");
        assert!(joined.contains("1.21.11 (protocolo 774): Mid"), "{joined}");
        assert!(joined.contains("26.4 (protocolo 778): Native"), "{joined}");
        assert!(!joined.contains("127.0.0.1"), "address leaked: {joined}");
        assert!(!raw_joined.contains('`'), "literal backtick leaked: {raw_joined}");

        // Server scope: only that backend's players; alias root works too.
        let lines = handled_lines(
            try_handle_proxy_command(&state, staff, "Staff", ip, "lobby", "vvbukkit list uhc").await,
        );
        let raw_joined = lines.join("\n");
        let joined = crate::status::strip_formatting(&raw_joined);
        assert!(joined.contains("Versiones en uhc"), "{joined}");
        assert!(joined.contains("Old") && joined.contains("Mid"), "{joined}");
        assert!(!joined.contains("Native"), "{joined}");
        assert!(!raw_joined.contains('`'), "literal backtick leaked: {raw_joined}");

        // Unknown scope is an explicit error, not a silent empty list.
        let lines = handled_lines(
            try_handle_proxy_command(&state, staff, "Staff", ip, "lobby", "viaver list nope").await,
        );
        assert!(lines.join("\n").contains("no existe"), "{lines:?}");

        // Bare root shows usage (and completes immediately for staff).
        let lines = handled_lines(
            try_handle_proxy_command(&state, staff, "Staff", ip, "lobby", "viaversion").await,
        );
        assert!(lines.join("\n").contains("/viaver list"), "{lines:?}");
    }

    #[tokio::test]
    async fn viaver_list_denies_non_staff() {
        let state = staff_state(&[("lobby", "127.0.0.1:25600")], &["lobby"]);
        register_fake(&state, "Old", beichen_via::ProtocolVersion::V1_21_4, "lobby");
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Player1", ip, "lobby", "viaver list").await,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("No tienes permiso"), "{joined}");
        assert!(!joined.contains("Old"), "roster leaked to non-staff: {joined}");
    }

    #[tokio::test]
    async fn glist_scope_filters_and_rejects_unknown_server() {
        use beichen_via::ProtocolVersion;
        let state = test_state(
            &[("lobby", "127.0.0.1:25600"), ("uhc", "127.0.0.1:25610")],
            &["lobby", "uhc"],
        );
        register_fake(&state, "LobbyPlayer", ProtocolVersion::V26_4, "lobby");
        register_fake(&state, "UhcPlayer", ProtocolVersion::V26_4, "uhc");
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let id = Uuid::new_v4();

        let lines = handled_lines(
            try_handle_proxy_command(&state, id, "Player1", ip, "lobby", "glist uhc").await,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("UhcPlayer"), "{joined}");
        assert!(!joined.contains("LobbyPlayer"), "{joined}");

        let lines = handled_lines(
            try_handle_proxy_command(&state, id, "Player1", ip, "lobby", "glist nope").await,
        );
        assert!(lines.join("\n").contains("no existe"), "{lines:?}");
    }

    #[test]
    fn completion_is_proxy_owned_for_staff_roots_and_empty_for_denied() {
        let state = staff_state(
            &[("lobby", "127.0.0.1:25600"), ("uhc", "127.0.0.1:25610")],
            &["lobby", "uhc"],
        );
        let staff = Uuid::new_v4();
        let plain = Uuid::new_v4();

        // Staff: /viaver completes `list`, then server scope.
        let (_, _, sugg) = complete_proxy_command(&state, staff, "Staff", "lobby", "/viaver ")
            .expect("proxy-owned");
        assert_eq!(sugg, vec!["list".to_owned()]);
        let (_, _, sugg) =
            complete_proxy_command(&state, staff, "Staff", "lobby", "/viaver list u")
                .expect("proxy-owned");
        assert_eq!(sugg, vec!["uhc".to_owned()]);

        // Denied viewers still get an (empty) proxy answer, never a backend
        // forward that would probe backend commands (C06).
        let (_, _, sugg) = complete_proxy_command(&state, plain, "Player1", "lobby", "/viaver ")
            .expect("proxy-owned empty");
        assert!(sugg.is_empty());
        let (_, _, sugg) =
            complete_proxy_command(&state, plain, "Player1", "lobby", "/alert hola ")
                .expect("proxy-owned empty");
        assert!(sugg.is_empty());

        // /hub completion stays backend-owned on the hub backend itself, and
        // proxy-owned (empty: no arguments) from a game server.
        assert!(complete_proxy_command(&state, plain, "Player1", "lobby", "/hub ").is_none());
        let (_, _, sugg) =
            complete_proxy_command(&state, plain, "Player1", "uhc", "/hub ")
                .expect("proxy-owned empty");
        assert!(sugg.is_empty());
    }

    /// State with per-user static grants: Staff (viaver, no vanish-see),
    /// Seer (viaver + sv.see), Finder (find only).
    fn visibility_state() -> Arc<ProxyState> {
        let mut cfg = ProxyConfig::default();
        cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
        cfg.forwarding_secret_file = None;
        cfg.servers.backends.clear();
        cfg.servers.backends.insert("lobby".to_owned(), "127.0.0.1:25600".to_owned());
        cfg.servers.backends.insert("uhc".to_owned(), "127.0.0.1:25610".to_owned());
        cfg.servers.try_order = vec!["lobby".to_owned(), "uhc".to_owned()];
        cfg.luckperms.users.insert(
            "Staff".to_owned(),
            vec!["beichen.proxy.viaver".to_owned()],
        );
        cfg.luckperms.users.insert(
            "Seer".to_owned(),
            vec!["beichen.proxy.viaver".to_owned(), "sv.see".to_owned()],
        );
        cfg.luckperms.users.insert(
            "Finder".to_owned(),
            vec!["beichen.proxy.find".to_owned()],
        );
        ProxyState::new(cfg, None).expect("state")
    }

    #[tokio::test]
    async fn listings_hide_vanished_from_non_seers_in_names_and_counts() {
        use beichen_via::ProtocolVersion;
        let state = visibility_state();
        register_fake(&state, "Visible", ProtocolVersion::V26_4, "lobby");
        let ghost = register_fake(&state, "Ghost", ProtocolVersion::V26_4, "uhc");
        state.perms.set_hidden(ghost, 1);
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);

        // /glist as a plain default-group player: no name, no count leak.
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Player1", ip, "lobby", "glist").await,
        );
        let joined = crate::status::strip_formatting(&lines.join("\n"));
        assert!(joined.contains("Jugadores en línea » 1"), "{joined}");
        assert!(joined.contains("Visible"), "{joined}");
        assert!(!joined.contains("Ghost"), "{joined}");

        // /viaver list as staff without sv.see: same filtering.
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Staff", ip, "lobby", "viaver list").await,
        );
        let joined = crate::status::strip_formatting(&lines.join("\n"));
        assert!(joined.contains("(1 jugador(es))"), "{joined}");
        assert!(joined.contains("Visible"), "{joined}");
        assert!(!joined.contains("Ghost"), "{joined}");

        // /find on the hidden player reads as offline (no server/IP leak).
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Finder", ip, "lobby", "find Ghost").await,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("no está conectado"), "{joined}");
        assert!(!joined.contains("127.0.0.1"), "{joined}");
        // ...while a visible player still resolves fully.
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Finder", ip, "lobby", "find Visible").await,
        );
        assert!(lines.join("\n").contains("Visible"), "{lines:?}");

        // Tab-completion names likewise exclude the hidden player.
        let (_, _, sugg) =
            complete_proxy_command(&state, Uuid::new_v4(), "Finder", "lobby", "/find ")
                .expect("proxy-owned");
        assert!(sugg.iter().any(|s| s == "Visible"), "{sugg:?}");
        assert!(!sugg.iter().any(|s| s == "Ghost"), "{sugg:?}");
    }

    #[tokio::test]
    async fn listings_show_vanished_to_sv_see() {
        use beichen_via::ProtocolVersion;
        let state = visibility_state();
        register_fake(&state, "Visible", ProtocolVersion::V26_4, "lobby");
        let ghost = register_fake(&state, "Ghost", ProtocolVersion::V26_4, "uhc");
        state.perms.set_hidden(ghost, 1);
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);

        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Seer", ip, "lobby", "viaver list").await,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("Ghost"), "{joined}");

        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Seer", ip, "lobby", "glist").await,
        );
        let joined = crate::status::strip_formatting(&lines.join("\n"));
        assert!(joined.contains("Jugadores en línea » 2"), "{joined}");
        assert!(joined.contains("Ghost"), "{joined}");
    }

    #[test]
    fn hidden_owner_guard_and_generation_counter() {
        let state = visibility_state();
        let ghost = Uuid::new_v4();
        assert!(!state.perms.is_hidden(ghost));
        state.perms.set_hidden(ghost, 1);
        assert!(state.perms.is_hidden(ghost));
        // A replaced session's late cleanup cannot clear the new owner.
        state.perms.set_visible(ghost, 2);
        assert!(state.perms.is_hidden(ghost), "non-owner unvanish ignored");
        state.perms.clear_hidden(ghost, 2);
        assert!(state.perms.is_hidden(ghost), "non-owner clear ignored");
        state.perms.clear_hidden(ghost, 1);
        assert!(!state.perms.is_hidden(ghost), "owner clear applies");

        // Cache replacement bumps the generation sessions watch.
        let before = state.perms.generation();
        state.perms.reload_config(state.config.read().luckperms.clone());
        assert_eq!(state.perms.generation(), before + 1);

        // can_see_hidden branches: console and self always, sv.see holder
        // yes, plain player no.
        let target = Uuid::new_v4();
        let console = CommandSender::console();
        assert!(can_see_hidden(&state, &console, target));
        let plain = CommandSender::player(Uuid::new_v4(), "Player1", IpAddr::V4(Ipv4Addr::LOCALHOST), "lobby");
        assert!(!can_see_hidden(&state, &plain, target));
        let self_sender = CommandSender::player(target, "Ghost", IpAddr::V4(Ipv4Addr::LOCALHOST), "uhc");
        assert!(can_see_hidden(&state, &self_sender, target));
        let seer = CommandSender::player(Uuid::new_v4(), "Seer", IpAddr::V4(Ipv4Addr::LOCALHOST), "lobby");
        assert!(can_see_hidden(&state, &seer, target));
    }

    /// Every `/viaver` alias (`viaversion`, `vvbukkit`) and every
    /// accepted permission spelling must behave identically across
    /// announcement, execution and tab-completion — and an explicit
    /// deny must hide/deny/silence all of them without leaking the
    /// roster to the backend via suggestions.
    #[tokio::test]
    async fn viaver_aliases_consistent_across_announcement_execution_suggestions() {
        let mut cfg = ProxyConfig::default();
        cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
        cfg.forwarding_secret_file = None;
        cfg.servers.backends.clear();
        cfg.servers.backends.insert("lobby".to_owned(), "127.0.0.1:25600".to_owned());
        cfg.servers.backends.insert("uhc".to_owned(), "127.0.0.1:25610".to_owned());
        cfg.servers.try_order = vec!["lobby".to_owned(), "uhc".to_owned()];
        let staff_users = [
            ("NativeViaver", "beichen.proxy.viaver"),
            ("LegacyVelocity", "velocity.command.viaversion"),
            ("LegacyVia", "viaversion.admin"),
            ("ProxyAdmin", "beichen.proxy.admin"),
        ];
        for (user, node) in &staff_users {
            cfg.luckperms
                .users
                .insert((*user).to_owned(), vec![(*node).to_owned()]);
        }
        cfg.luckperms
            .users
            .insert("DeniedViaver".to_owned(), vec!["-beichen.proxy.viaver".to_owned()]);
        let state = ProxyState::new(cfg, None).expect("state");
        register_fake(&state, "OldClient", beichen_via::ProtocolVersion::V1_21_4, "lobby");
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let aliases = ["viaver", "viaversion", "vvbukkit"];

        for &(staff, _) in &staff_users {
            for alias in aliases {
                let announced = announced_proxy_commands(&state, "lobby", Uuid::new_v4(), staff);
                assert!(announced.contains(&alias), "{alias} not announced for {staff}");

                let lines = handled_lines(
                    try_handle_proxy_command(&state, Uuid::new_v4(), staff, ip, "lobby", &format!("{alias} list"))
                        .await,
                );
                let joined = lines.join("\n");
                assert!(joined.contains("OldClient"), "{alias} list for {staff}: {joined}");
                assert!(!joined.contains("127.0.0.1"), "address leaked via {alias}: {joined}");

                let (_, _, sugg) =
                    complete_proxy_command(&state, Uuid::new_v4(), staff, "lobby", &format!("/{alias} "))
                        .expect("proxy-owned");
                assert_eq!(sugg, vec!["list".to_owned()], "{alias} subcommand for {staff}");
                let (_, _, sugg) = complete_proxy_command(
                    &state,
                    Uuid::new_v4(),
                    staff,
                    "lobby",
                    &format!("/{alias} list "),
                )
                .expect("proxy-owned");
                assert!(sugg.contains(&"all".to_owned()) && sugg.contains(&"lobby".to_owned()), "{alias} scope for {staff}: {sugg:?}");
            }
            // Root casing is normalised the same way for every alias.
            let lines = handled_lines(
                try_handle_proxy_command(&state, Uuid::new_v4(), staff, ip, "lobby", "ViAvErSiOn list").await,
            );
            assert!(lines.join("\n").contains("OldClient"), "mixed-case alias for {staff}: {lines:?}");
        }

        // Plain player and explicit-deny player: no announcement, denied
        // execution with no roster leak, empty (but proxy-owned) completion.
        for viewer in ["Player1", "DeniedViaver"] {
            let announced = announced_proxy_commands(&state, "lobby", Uuid::new_v4(), viewer);
            for alias in aliases {
                assert!(!announced.contains(&alias), "{alias} announced to {viewer}");
                let lines = handled_lines(
                    try_handle_proxy_command(&state, Uuid::new_v4(), viewer, ip, "lobby", &format!("{alias} list"))
                        .await,
                );
                let joined = lines.join("\n");
                assert!(joined.contains("No tienes permiso"), "{alias} for {viewer}: {joined}");
                assert!(!joined.contains("OldClient"), "roster leaked to {viewer} via {alias}: {joined}");
                let (_, _, sugg) =
                    complete_proxy_command(&state, Uuid::new_v4(), viewer, "lobby", &format!("/{alias} "))
                        .expect("proxy-owned empty");
                assert!(sugg.is_empty(), "{alias} suggestions leaked to {viewer}: {sugg:?}");
            }
        }
    }

    #[test]
    fn check_report_includes_profile_active_notes_history_and_alts() {
        let uid = Uuid::nil();
        let active = vec![beichen_bans::Punishment {
            id: 946,
            name: "Yoshu".to_owned(),
            uuid: uid.simple().to_string(),
            reason: "Flood".to_owned(),
            operator: "ModOne".to_owned(),
            punishment_type: beichen_bans::PunishmentType::Warning,
            start: 1_700_000_000_000,
            end: -1,
            calculation: None,
        }];
        let notes = vec![beichen_bans::Punishment {
            id: 12,
            name: "Yoshu".to_owned(),
            uuid: uid.simple().to_string(),
            reason: "Revisar alts".to_owned(),
            operator: "Admin".to_owned(),
            punishment_type: beichen_bans::PunishmentType::Note,
            start: 1_700_000_000_000,
            end: -1,
            calculation: None,
        }];
        let history = vec![
            active[0].clone(),
            beichen_bans::Punishment {
                id: 500,
                name: "Yoshu".to_owned(),
                uuid: uid.simple().to_string(),
                reason: "Spam".to_owned(),
                operator: "ModTwo".to_owned(),
                punishment_type: beichen_bans::PunishmentType::TempMute,
                start: 1_699_000_000_000,
                end: 1_699_003_600_000,
                calculation: None,
            },
        ];
        let alts = vec![
            format_alt_entry("Yoshu", false, true),
            format_alt_entry("AltAcc", true, false),
            format_alt_entry("QuietAlt", false, false),
        ];
        let ip: IpAddr = "198.51.100.42".parse().unwrap();
        let lines = format_check_report(
            "Yoshu",
            Some(uid),
            Some(ip),
            false,
            Some(("main", "26.4")),
            Some(true),
            &active,
            &notes,
            &history,
            &alts,
            1_700_000_100_000,
        );
        let raw = lines.join("\n");
        assert!(!raw.contains('`'), "literal backtick leaked in /check: {raw}");
        assert!(raw.contains("&7Consultando a &e&oYoshu &8(&a&oONLINE&8)"), "{raw}");
        assert!(raw.contains("&cServidor &8» &amain &8(&7MC &e26.4&8)"), "{raw}");
        assert!(raw.contains("&cUUID &8» &7"), "{raw}");
        assert!(raw.contains("&cIP &8» &7198.51.100.42"), "{raw}");
        assert!(raw.contains("&cCuenta &8» &aPremium"), "{raw}");
        assert!(raw.contains("    &cRazón &8» &7Flood"), "{raw}");
        assert!(raw.contains("&a[ONLINE]"), "{raw}");
        assert!(raw.contains("&c[BANEADO]"), "{raw}");
        assert!(raw.contains("&8[OFFLINE]"), "{raw}");

        let plain = crate::status::strip_formatting(&raw);
        assert!(plain.contains("Consultando a Yoshu (ONLINE)"), "{plain}");
        assert!(plain.contains("Servidor » main (MC 26.4)"), "{plain}");
        assert!(plain.contains("Sanciones activas » 1"), "{plain}");
        assert!(plain.contains("#946 WARNING (Permanente) | Por ModOne"), "{plain}");
        assert!(plain.contains("Razón » Flood"), "{plain}");
        assert!(plain.contains("Notas de staff » 1"), "{plain}");
        assert!(plain.contains("Revisar alts"), "{plain}");
        assert!(plain.contains("Historial reciente » 2/2 (usa /history Yoshu)"), "{plain}");
        assert!(plain.contains("#500 TEMP_MUTE | Spam (ModTwo)"), "{plain}");
        assert!(plain.contains("Yoshu [ONLINE], AltAcc [BANEADO], QuietAlt [OFFLINE]"), "{plain}");

        // Clean offline player still gets full profile + empty active/history summary
        let clean_raw = format_check_report(
            "CleanPlayer",
            Some(uid),
            None,
            false,
            None,
            Some(false),
            &[],
            &[],
            &[],
            &[],
            1_700_000_100_000,
        )
        .join("\n");
        let clean = crate::status::strip_formatting(&clean_raw);
        assert!(clean.contains("OFFLINE"), "{clean}");
        assert!(clean.contains("No-Premium"), "{clean}");
        assert!(clean.contains("Sanciones activas » Ninguna"), "{clean}");
        assert!(clean.contains("Historial reciente » Sin registros"), "{clean}");
    }

    #[test]
    fn brand_text_strips_formatting_and_avoids_double_brackets_on_alerts() {
        for (prefix, expected_alert, expected_cmd) in [
            ("[MyNet]", "&8[&c&lAlerta MyNet&8] &fHi", "&6[MyNet] &7Test"),
            ("&8[&6MyNet&8]", "&8[&c&lAlerta MyNet&8] &fHi", "&6&8[&6MyNet&8] &7Test"),
            ("&c&lMyNet &8&l»", "&8[&c&lAlerta MyNet&8] &fHi", "&6&c&lMyNet &8&l» &7Test"),
            (
                "<gold>[MyNet]</gold>",
                "&8[&c&lAlerta MyNet&8] &fHi",
                "&6<gold>[MyNet]</gold> &7Test",
            ),
            (
                "<b><dark_gray>[<gradient:#ffaa00:#ffff55>MyNet</gradient><dark_gray>]</b>",
                "&8[&c&lAlerta MyNet&8] &fHi",
                "&6<b><dark_gray>[<gradient:#ffaa00:#ffff55>MyNet</gradient><dark_gray>]</b> &7Test",
            ),
        ] {
            let mut cfg = ProxyConfig::default();
            cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
            cfg.forwarding_secret_file = None;
            cfg.brand_prefix = prefix.to_owned();
            let state = ProxyState::new(cfg, None).expect("state");

            assert_eq!(
                state.brand_text("&8[&c&lAlerta 北辰&8] &fHi"),
                expected_alert,
                "prefix={prefix}"
            );
            assert_eq!(
                state.brand_text("&6[北辰] &7Test"),
                expected_cmd,
                "prefix={prefix}"
            );
            assert_eq!(
                crate::status::strip_formatting(&state.brand_text("&8[&c&lAlerta 北辰&8] &fHi")),
                "[Alerta MyNet] Hi",
                "prefix={prefix}"
            );
        }
    }

    #[test]
    fn formatted_chat_and_ban_screen_produce_colored_nbt_and_json() {
        let mut cfg = ProxyConfig::default();
        cfg.forwarding_secret = Some("test-forwarding-secret".to_owned());
        cfg.forwarding_secret_file = None;
        cfg.brand_prefix = "&c&lTestNet &8&l»".to_owned();
        let state = ProxyState::new(cfg, None).expect("state");

        // Brand BEFORE formatting in encode_formatted_system_chat_packet
        let branded = state.brand_text("&6[北辰] &aListo");
        let nbt = crate::status::formatted_text_to_nbt(&branded);
        let text = mc_protocol::text::Text::from_nbt(&nbt).expect("valid NBT text");
        assert_eq!(text.to_plain(), "TestNet » Listo");
        assert!(!text.extra.is_empty(), "expected colored spans: {text:?}");

        // Default ban screen renders with colors in JSON (for Login Disconnect)
        let ban = beichen_bans::Punishment {
            id: 42,
            name: "Player".to_owned(),
            uuid: Uuid::nil().simple().to_string(),
            reason: "Testing".to_owned(),
            operator: "Mod".to_owned(),
            punishment_type: beichen_bans::PunishmentType::Ban,
            start: 1_700_000_000_000,
            end: -1,
            calculation: None,
        };
        let screen = state.brand_text(&ban.format_ban_screen(1_700_000_100_000));
        let json = crate::status::minimessage_to_component_json(&screen);
        let extra = json["extra"].as_array().expect("colored ban screen spans");
        assert!(
            extra.iter().any(|p| p["color"] == "red"),
            "expected red label in ban screen: {json}"
        );
        assert!(
            !json.to_string().contains("&c"),
            "raw legacy code leaked in JSON: {json}"
        );
    }

    #[test]
    fn commands_rs_contains_no_literal_backticks_in_user_strings() {
        let src = include_str!("commands.rs");
        // Verify none of the command return strings emit Markdown backticks.
        for (idx, line) in src.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || trimmed.starts_with("assert") {
                continue;
            }
            if trimmed.contains("[北辰]") || trimmed.contains("&cUso") {
                assert!(
                    !trimmed.contains('`'),
                    "commands.rs line {} contains literal backtick in user message: {}",
                    idx + 1,
                    trimmed
                );
            }
        }
    }
}
