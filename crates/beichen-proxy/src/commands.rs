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
            // Optional server scope (`/glist [servidor]`), matching tab-completion.
            let scope: Option<String> = match parts.get(1) {
                Some(raw) if !raw.eq_ignore_ascii_case("all") => {
                    match servers.iter().find(|s| s.eq_ignore_ascii_case(raw)) {
                        Some(found) => Some(found.clone()),
                        None => {
                            return CommandOutcome::Handled(vec![format!(
                                "[北辰] El servidor `{raw}` no existe."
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
            let mut lines = vec![format!("[北辰] Jugadores en línea: {}", shown.len())];
            for s in servers {
                if scope.as_ref().is_some_and(|sc| !sc.eq_ignore_ascii_case(&s)) {
                    continue;
                }
                let names: Vec<String> = shown
                    .iter()
                    .filter(|p| p.current_server.eq_ignore_ascii_case(&s))
                    .map(|p| format!("{}({})", p.username, p.protocol.name()))
                    .collect();
                lines.push(format!("  [{s}] ({}): {}", names.len(), names.join(", ")));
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
                return CommandOutcome::Handled(vec!["[北辰] No tienes permiso para /viaver.".into()]);
            }
            let usage = || {
                vec![
                    "[北辰] Uso: /viaver list [servidor]".to_owned(),
                    "[北辰] Muestra los jugadores en línea agrupados por su versión real de cliente.".to_owned(),
                ]
            };
            let Some(&sub) = parts.get(1) else {
                let mut lines = usage();
                if !sender.is_console
                    && let Some(me) = state.find_player(sender.name)
                {
                    lines.push(format!(
                        "[北辰] Tu versión de cliente: {} (protocolo {}).",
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
                                "[北辰] El servidor `{raw}` no existe."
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
                    Some(s) => format!("[北辰] No hay jugadores conectados en `{s}`."),
                    None => "[北辰] No hay jugadores conectados.".to_owned(),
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
                    "[北辰] Versiones de cliente en `{s}` ({} jugador(es)):",
                    players.len()
                ),
                None => format!(
                    "[北辰] Versiones de cliente en toda la red ({} jugador(es)):",
                    players.len()
                ),
            }];
            for (ver, mut names) in groups {
                names.sort_by_key(|n| n.to_ascii_lowercase());
                lines.push(format!(
                    "  {} (protocolo {}): {}",
                    ver.name(),
                    ver.protocol(),
                    names.join(", ")
                ));
            }
            CommandOutcome::Handled(lines)
        }

        "find" => {
            if !has_any_perm(state, &sender, &["beichen.proxy.find", "velocity.command.find"]) {
                return CommandOutcome::Handled(vec!["[北辰] Sin permiso para /find.".into()]);
            }
            let Some(&who) = parts.get(1) else {
                return CommandOutcome::Handled(vec!["[北辰] Uso: /find <jugador>".into()]);
            };
            match state.find_player(who) {
                // A vanished player reads as offline to a viewer
                // without vanish-see — never leak server or IP.
                Some(p) if state.perms.is_hidden(p.uuid) && !can_see_hidden(state, &sender, p.uuid) => {
                    CommandOutcome::Handled(vec![format!("[北辰] `{who}` no está conectado.")])
                }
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
            let is_ip_query = raw_target.parse::<IpAddr>().is_ok();
            let (name, u_opt, ip_opt) = if let Ok(ip) = raw_target.parse::<IpAddr>() {
                (ip.to_string(), None, Some(ip))
            } else {
                let (n, u, ip) = resolve_target_player(state, raw_target).await;
                (n, Some(u), ip)
            };
            let active = match state.bans.active_for(&name, u_opt, ip_opt).await {
                Ok(rows) => rows,
                Err(e) => return CommandOutcome::Handled(vec![format!("[北辰] Error: {e}")]),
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
                    let status = if banned {
                        "[BANEADO]"
                    } else if online {
                        "[ONLINE]"
                    } else {
                        "[OFFLINE]"
                    };
                    alts.push(format!("{acc_name} {status}"));
                }
            }
            let lines = format_check_report(
                &name,
                u_opt,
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

#[allow(clippy::too_many_arguments)]
fn format_check_report(
    name: &str,
    uuid: Option<Uuid>,
    is_ip_query: bool,
    online_info: Option<(&str, &str)>,
    is_premium: Option<bool>,
    active: &[beichen_bans::Punishment],
    notes: &[beichen_bans::Punishment],
    history: &[beichen_bans::Punishment],
    alts: &[String],
    now_ms: i64,
) -> Vec<String> {
    let mut lines = Vec::with_capacity(8 + active.len() + notes.len());
    if is_ip_query {
        lines.push(format!("[北辰] Check de IP `{name}`:"));
    } else {
        let mut header = format!("[北辰] Check de `{name}`");
        if let Some(u) = uuid {
            header.push_str(&format!(" | UUID: {u}"));
        }
        match online_info {
            Some((srv, proto)) => header.push_str(&format!(" | ONLINE en `{srv}` ({proto})")),
            None => header.push_str(" | OFFLINE"),
        }
        if let Some(prem) = is_premium {
            header.push_str(if prem { " | Premium" } else { " | No-Premium" });
        }
        lines.push(header);
    }

    if active.is_empty() {
        lines.push("  Sanciones activas: Ninguna".to_owned());
    } else {
        lines.push(format!("  Sanciones activas ({}):", active.len()));
        for p in active {
            let rem = p
                .remaining_ms(now_ms)
                .map(format_duration_ms)
                .unwrap_or_else(|| "Permanente".to_owned());
            lines.push(format!(
                "    #{} {} ({}) — {} [por {}]",
                p.id, p.punishment_type, rem, p.reason, p.operator
            ));
        }
    }

    if !notes.is_empty() {
        lines.push(format!("  Notas de staff ({}):", notes.len()));
        for n in notes.iter().take(5) {
            lines.push(format!("    #{} {} [por {}]", n.id, n.reason, n.operator));
        }
        if notes.len() > 5 {
            lines.push(format!("    ... (+{} más, usa /notes {name})", notes.len() - 5));
        }
    }

    if history.is_empty() {
        lines.push("  Historial reciente: Sin registros".to_owned());
    } else {
        let shown = history.len().min(5);
        lines.push(format!(
            "  Historial reciente ({} mostrados de {}, usa /history {name}):",
            shown,
            history.len()
        ));
        for h in history.iter().take(5) {
            lines.push(format!(
                "    #{} {} — {} [por {}]",
                h.id, h.punishment_type, h.reason, h.operator
            ));
        }
    }

    if !alts.is_empty() {
        let shown = alts.len().min(12);
        let mut alt_line = format!(
            "  Cuentas en misma IP ({}): {}",
            alts.len(),
            alts[..shown].join(", ")
        );
        if alts.len() > shown {
            alt_line.push_str(&format!(" (+{} más)", alts.len() - shown));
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
        let joined = lines.join("\n");
        assert!(joined.contains("1.21.4 (protocolo 769): Old"), "{joined}");
        assert!(joined.contains("1.21.11 (protocolo 774): Mid"), "{joined}");
        assert!(joined.contains("26.4 (protocolo 778): Native"), "{joined}");
        assert!(!joined.contains("127.0.0.1"), "address leaked: {joined}");

        // Server scope: only that backend's players; alias root works too.
        let lines = handled_lines(
            try_handle_proxy_command(&state, staff, "Staff", ip, "lobby", "vvbukkit list uhc").await,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("`uhc`"), "{joined}");
        assert!(joined.contains("Old") && joined.contains("Mid"), "{joined}");
        assert!(!joined.contains("Native"), "{joined}");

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
        let joined = lines.join("\n");
        assert!(joined.contains("Jugadores en línea: 1"), "{joined}");
        assert!(joined.contains("Visible"), "{joined}");
        assert!(!joined.contains("Ghost"), "{joined}");

        // /viaver list as staff without sv.see: same filtering.
        let lines = handled_lines(
            try_handle_proxy_command(&state, Uuid::new_v4(), "Staff", ip, "lobby", "viaver list").await,
        );
        let joined = lines.join("\n");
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
        let joined = lines.join("\n");
        assert!(joined.contains("Jugadores en línea: 2"), "{joined}");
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
        let alts = vec!["Yoshu [ONLINE]".to_owned(), "AltAcc [BANEADO]".to_owned()];
        let lines = format_check_report(
            "Yoshu",
            Some(uid),
            false,
            Some(("main", "26.4")),
            Some(true),
            &active,
            &notes,
            &history,
            &alts,
            1_700_000_100_000,
        );
        let joined = lines.join("\n");
        assert!(joined.contains("Check de `Yoshu`"));
        assert!(joined.contains("ONLINE en `main` (26.4)"));
        assert!(joined.contains("Premium"));
        assert!(joined.contains("Sanciones activas (1):"));
        assert!(joined.contains("#946 WARNING (Permanente) — Flood [por ModOne]"));
        assert!(joined.contains("Notas de staff (1):"));
        assert!(joined.contains("Revisar alts"));
        assert!(joined.contains("Historial reciente (2 mostrados de 2"));
        assert!(joined.contains("#500 TEMP_MUTE — Spam [por ModTwo]"));
        assert!(joined.contains("Cuentas en misma IP (2): Yoshu [ONLINE], AltAcc [BANEADO]"));

        // Clean offline player still gets full profile + empty active/history summary
        let clean = format_check_report(
            "CleanPlayer",
            Some(uid),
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
        assert!(clean.contains("OFFLINE"));
        assert!(clean.contains("No-Premium"));
        assert!(clean.contains("Sanciones activas: Ninguna"));
        assert!(clean.contains("Historial reciente: Sin registros"));
    }
}
