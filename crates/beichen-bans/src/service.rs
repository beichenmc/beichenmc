//! Core AdvancedBan + LibertyBans service: login ban/IP-ban/CIDR-ban check, chat & command mute check,
//! staff notes (`/note`), warning escalation (`WarnActions`), `#TimeLayout` calculation, customizable
//! templates, multi-proxy Redis Pub/Sub live kick/broadcast sync, and hot-reloadable policies.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{anyhow, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::BansConfig;
use crate::libertybans::LibertyBansStore;
use crate::model::{
    format_duration_ms, ip_matches_cidr_or_exact, normalize_ab_uuid, now_millis, parse_duration_ms,
    Punishment, PunishmentType,
};
use crate::store::BanStore;

/// Result of checking a joining player against active bans, IP bans & CIDR range bans.
#[derive(Debug, Clone)]
pub enum BanCheckResult {
    Allowed,
    Banned(Punishment),
    /// DB unavailable and `lockdown_on_error = true`.
    Lockdown(String),
}

/// Side effects requested after issuing a punishment (kick online player, notify staff, broadcast, etc.).
#[derive(Debug, Clone)]
pub struct PunishmentOutcome {
    pub punishment: Punishment,
    pub silent: bool,
    pub broadcast_line: Option<String>,
    /// If `Some`, proxy should disconnect online player(s) matching `target_name` (or `target_ip` for IP bans).
    pub kick_message: Option<String>,
    /// Optional automatic escalation outcome triggered by `WarnActions`!
    pub escalated: Option<Box<PunishmentOutcome>>,
}

/// Real-time multi-proxy punishment event published over Redis Pub/Sub (`bans.redis-channel`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BanSyncEvent {
    pub origin_proxy: String,
    pub target_name: String,
    pub target_ip: Option<String>,
    pub kick_message: Option<String>,
    pub broadcast_line: Option<String>,
}

pub struct BanService {
    cfg: RwLock<BansConfig>,
    store: BanStore,
    libertybans: Option<LibertyBansStore>,
    ready: AtomicBool,
    instance_id: String,
}

impl BanService {
    pub fn new(cfg: BansConfig) -> Result<Self> {
        let store = BanStore::open(&cfg)?;
        let libertybans = match cfg.libertybans_database.as_deref() {
            Some(url) if cfg.enabled && (url.starts_with("mysql://") || url.starts_with("mariadb://")) => {
                Some(LibertyBansStore::open(url, &cfg.libertybans_table_prefix)?)
            }
            _ => None,
        };
        let sync_ready = !cfg.enabled
            || (!cfg.database.starts_with("mysql://")
                && !cfg.database.starts_with("mariadb://")
                && libertybans.is_none());
        Ok(Self {
            cfg: RwLock::new(cfg),
            store,
            libertybans,
            ready: AtomicBool::new(sync_ready),
            instance_id: Uuid::new_v4().simple().to_string(),
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        if !self.cfg.read().enabled {
            return Ok(());
        }
        self.store.initialize().await?;
        if let Some(ref lb) = self.libertybans
            && let Err(e) = lb.initialize().await
        {
            if self.cfg.read().lockdown_on_error {
                tracing::error!(err = %e, "LibertyBans secondary MySQL connection failed during init (lockdown-on-error active)");
                return Err(e);
            }
            tracing::warn!(err = %e, "LibertyBans secondary MySQL connection failed during init");
        }
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    pub fn enabled(&self) -> bool {
        self.cfg.read().enabled
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Snapshot of runtime `BansConfig` (hot-reloaded on `SIGHUP` / `/proxy reload`).
    pub fn config(&self) -> BansConfig {
        self.cfg.read().clone()
    }

    /// Hot-reload runtime moderation policies (templates, exempt players, mute commands, warn actions,
    /// time layouts, ban-evasion toggle) without restarting the proxy.
    pub fn reload_config(&self, new_cfg: BansConfig) {
        *self.cfg.write() = new_cfg;
    }

    pub fn is_exempt_name(&self, name: &str) -> bool {
        self.cfg
            .read()
            .exempt_players
            .iter()
            .any(|e| e.eq_ignore_ascii_case(name))
    }

    /// Format a ban screen respecting configured `ban-screen-template` & `prefix`.
    pub fn format_ban_screen(&self, p: &Punishment, now_ms: i64) -> String {
        let cfg = self.cfg.read();
        p.format_ban_screen_with(now_ms, &cfg.prefix, cfg.ban_screen_template.as_deref())
    }

    /// Format a mute refusal message respecting configured `mute-notice-template` & `prefix`.
    pub fn format_mute_notice(&self, p: &Punishment, now_ms: i64) -> String {
        let cfg = self.cfg.read();
        p.format_mute_notice_with(now_ms, &cfg.prefix, cfg.mute_notice_template.as_deref())
    }

    fn keys_for(username: &str, uuid: Option<Uuid>, ip: Option<IpAddr>) -> Vec<String> {
        let mut keys = Vec::with_capacity(3);
        if !username.is_empty() {
            keys.push(normalize_ab_uuid(username));
        }
        if let Some(u) = uuid {
            keys.push(u.simple().to_string());
        }
        if let Some(addr) = ip {
            keys.push(addr.to_canonical().to_string().to_ascii_lowercase());
        }
        keys
    }

    /// Check at Login whether a player (by UUID, username, exact IP, OR CIDR IP-range ban) has an
    /// active BAN / TEMP_BAN / IP_BAN / TEMP_IP_BAN in AdvancedBan AND optional LibertyBans DB!
    pub async fn check_login_ban(&self, username: &str, uuid: Uuid, ip: IpAddr) -> BanCheckResult {
        let ip = ip.to_canonical();
        let (enabled, lockdown) = {
            let cfg = self.cfg.read();
            (cfg.enabled, cfg.lockdown_on_error)
        };
        if !enabled || self.is_exempt_name(username) {
            return BanCheckResult::Allowed;
        }
        if !self.is_ready() {
            return if lockdown {
                BanCheckResult::Lockdown(
                    "El servidor de sanciones aún está iniciando. Intenta en unos segundos."
                        .to_owned(),
                )
            } else {
                BanCheckResult::Allowed
            };
        }

        let keys = Self::keys_for(username, Some(uuid), Some(ip));
        let rows = match self.store.find_active_for_keys(&keys).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!(player = %username, err = %e, "beichen-bans login DB lookup failed");
                return if lockdown {
                    BanCheckResult::Lockdown(
                        "Error al consultar el sistema de sanciones. Intenta en unos segundos."
                            .to_owned(),
                    )
                } else {
                    BanCheckResult::Allowed
                };
            }
        };

        let now = now_millis();
        for p in rows {
            if !p.punishment_type.is_ban() {
                continue;
            }
            if p.is_expired(now) {
                let _ = self.store.delete_active_by_id(p.id).await;
                continue;
            }
            // Defense in depth: IP bans MUST only match the client's actual IP/CIDR, never a username.
            if p.punishment_type.is_ip_ban() && !ip_matches_cidr_or_exact(ip, &p.uuid) {
                continue;
            }
            return BanCheckResult::Banned(p);
        }

        // Check active CIDR IP-range bans (e.g. `198.51.100.0/24`)
        match self.store.find_active_cidr_bans().await {
            Ok(cidr_rows) => {
                for p in cidr_rows {
                    if p.is_expired(now) {
                        let _ = self.store.delete_active_by_id(p.id).await;
                        continue;
                    }
                    if ip_matches_cidr_or_exact(ip, &p.uuid) {
                        return BanCheckResult::Banned(p);
                    }
                }
            }
            Err(e) => {
                tracing::error!(player = %username, err = %e, "beichen-bans CIDR lookup failed");
                if lockdown {
                    return BanCheckResult::Lockdown(
                        "Error al consultar el sistema de sanciones. Intenta en unos segundos."
                            .to_owned(),
                    );
                }
            }
        }

        // Check secondary LibertyBans MySQL DB if configured!
        if let Some(ref lb) = self.libertybans {
            match lb.find_active_ban(username, uuid, ip, now / 1000).await {
                Ok(Some(p)) => return BanCheckResult::Banned(p),
                Ok(None) => {}
                Err(e) => {
                    tracing::error!(player = %username, err = %e, "LibertyBans secondary ban lookup failed");
                    if lockdown {
                        return BanCheckResult::Lockdown(
                            "Error al consultar el sistema de sanciones. Intenta en unos segundos."
                                .to_owned(),
                        );
                    }
                }
            }
        }

        BanCheckResult::Allowed
    }

    /// Check whether a specific account (by username/UUID, ignoring IP) currently has an active ban.
    /// Used by `ban-evasion-block` and colored `/alts`!
    pub async fn check_account_banned(&self, username: &str, uuid: Option<Uuid>) -> Option<Punishment> {
        if !self.enabled() || !self.is_ready() || self.is_exempt_name(username) {
            return None;
        }
        let keys = Self::keys_for(username, uuid, None);
        let now = now_millis();
        if let Ok(rows) = self.store.find_active_for_keys(&keys).await {
            for p in rows {
                if p.punishment_type.is_ban()
                    && !p.punishment_type.is_ip_ban()
                    && !p.is_expired(now)
                {
                    return Some(p);
                }
            }
        }
        if let Some(ref lb) = self.libertybans
            && let Ok(Some(p)) = lb
                .find_active_ban(
                    username,
                    uuid.unwrap_or_else(Uuid::nil),
                    IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
                    now / 1000,
                )
                .await
        {
            return Some(p);
        }
        None
    }

    /// Check whether a player has an active MUTE / TEMP_MUTE (auto-pruning expired mutes) across
    /// primary AdvancedBan DB and optional LibertyBans DB!
    pub async fn check_active_mute(&self, username: &str, uuid: Uuid) -> Result<Option<Punishment>> {
        if !self.enabled() || self.is_exempt_name(username) {
            return Ok(None);
        }
        let keys = Self::keys_for(username, Some(uuid), None);
        let rows = self.store.find_active_for_keys(&keys).await?;
        let now = now_millis();
        for p in rows {
            if !p.punishment_type.is_mute() {
                continue;
            }
            if p.is_expired(now) {
                let _ = self.store.delete_active_by_id(p.id).await;
                continue;
            }
            return Ok(Some(p));
        }
        if let Some(ref lb) = self.libertybans
            && let Ok(Some(p)) = lb.find_active_mute(username, uuid, now / 1000).await
        {
            return Ok(Some(p));
        }
        Ok(None)
    }

    /// Check whether a slash command line is blocked while muted (`MuteCommands`),
    /// stripping namespace prefixes like `/minecraft:me` or `/essentials:msg` so players cannot bypass!
    pub fn is_command_blocked_when_muted(&self, cmd_line: &str) -> bool {
        let trimmed = cmd_line.trim().trim_start_matches('/').to_ascii_lowercase();
        let mut parts = trimmed.split_whitespace();
        let Some(first_raw) = parts.next() else {
            return false;
        };
        let root = first_raw.rsplit(':').next().unwrap_or(first_raw);
        let second = parts.next();

        let cfg = self.cfg.read();
        for blocked in &cfg.mute_commands {
            let b = blocked.trim().trim_start_matches('/').to_ascii_lowercase();
            if let Some((b1, b2)) = b.split_once(' ') {
                if root == b1 && second == Some(b2) {
                    return true;
                }
            } else if root == b {
                return true;
            }
        }
        false
    }

    /// Count active (unexpired) warnings for a player (deduplicated across primary + LibertyBans).
    pub async fn active_warnings(&self, username: &str, uuid: Option<Uuid>) -> Result<Vec<Punishment>> {
        let keys = Self::keys_for(username, uuid, None);
        let rows = self.store.find_active_for_keys(&keys).await?;
        let now = now_millis();
        let mut active = Vec::new();
        for p in rows {
            if !p.punishment_type.is_warning() {
                continue;
            }
            if p.is_expired(now) {
                let _ = self.store.delete_active_by_id(p.id).await;
                continue;
            }
            active.push(p);
        }
        if let Some(ref lb) = self.libertybans
            && let Ok(lb_rows) = lb.find_active_for(username, uuid, None, now / 1000).await
        {
            let lb_warns: Vec<Punishment> = lb_rows
                .into_iter()
                .filter(|p| p.punishment_type.is_warning() && !p.is_expired(now))
                .collect();
            active = merge_dedup_punishments(active, lb_warns, false);
        }
        Ok(active)
    }

    /// List staff notes (`/notes <player>`) for a player.
    pub async fn active_notes(&self, username: &str, uuid: Option<Uuid>) -> Result<Vec<Punishment>> {
        let keys = Self::keys_for(username, uuid, None);
        let rows = self.store.find_active_for_keys(&keys).await?;
        Ok(rows
            .into_iter()
            .filter(|p| p.punishment_type.is_note())
            .collect())
    }

    /// Add a staff moderation note (`/note <player> <text>`).
    pub async fn add_note(
        &self,
        target_name: &str,
        target_uuid: &str,
        operator: &str,
        text: &str,
    ) -> Result<Punishment> {
        let now = now_millis();
        let p = Punishment {
            id: 0,
            name: target_name.to_owned(),
            uuid: normalize_ab_uuid(target_uuid),
            reason: text.trim().to_owned(),
            operator: operator.to_owned(),
            punishment_type: PunishmentType::Note,
            start: now,
            end: -1,
            calculation: None,
        };
        self.store.insert_punishment(p).await
    }

    /// Delete a staff note by ID (`/delnote <id>`), constrained strictly to `NOTE` rows.
    pub async fn delete_note_by_id(&self, id: i32) -> Result<bool> {
        self.store
            .delete_active_by_id_and_types(id, &[PunishmentType::Note])
            .await
    }

    /// Resolve a duration token: either a literal duration (`10m`, `7d`, `perma`) or a `#LayoutName`
    /// time layout that escalates based on prior punishments with that layout!
    pub async fn resolve_duration(
        &self,
        keys: &[String],
        duration_arg: &str,
    ) -> Result<(Option<i64>, Option<String>)> {
        if let Some(layout_name) = duration_arg.strip_prefix('#') {
            let steps = {
                let cfg = self.cfg.read();
                cfg.time_layouts
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(layout_name))
                    .map(|(_, v)| v.clone())
            };
            let Some(steps) = steps else {
                return Err(anyhow!("TimeLayout #{layout_name} no encontrado."));
            };
            if steps.is_empty() {
                return Err(anyhow!("TimeLayout #{layout_name} está vacío."));
            }
            let prev = self.store.count_calculation(keys, layout_name).await?;
            let step = &steps[prev.min(steps.len() - 1)];
            let dur = parse_duration_ms(step)?;
            return Ok((dur, Some(layout_name.to_owned())));
        }
        Ok((parse_duration_ms(duration_arg)?, None))
    }

    /// Issue a punishment (Ban, TempBan, IpBan, TempIpBan, Mute, TempMute, Warning, TempWarning, Kick),
    /// handling automatic `WarnActions` escalation for warnings and custom screen templates!
    #[allow(clippy::too_many_arguments)]
    pub async fn punish(
        &self,
        target_name: &str,
        target_uuid_or_ip: &str,
        operator: &str,
        ptype: PunishmentType,
        duration_ms: Option<i64>,
        reason: &str,
        calculation: Option<String>,
        silent: bool,
    ) -> Result<PunishmentOutcome> {
        let cfg = self.cfg.read().clone();
        if cfg
            .exempt_players
            .iter()
            .any(|e| e.eq_ignore_ascii_case(target_name))
        {
            return Err(anyhow!(
                "{target_name} está protegido contra sanciones (exempt)."
            ));
        }

        let clean_reason = if reason.trim().is_empty() {
            cfg.default_reason.clone()
        } else {
            reason.trim().to_owned()
        };
        let now = now_millis();
        let (eff_type, end) = match duration_ms {
            Some(ms) => (ptype, now.saturating_add(ms)),
            None => {
                let perm_type = match ptype {
                    PunishmentType::TempBan => PunishmentType::Ban,
                    PunishmentType::TempIpBan => PunishmentType::IpBan,
                    PunishmentType::TempMute => PunishmentType::Mute,
                    PunishmentType::TempWarning => PunishmentType::Warning,
                    other => other,
                };
                (perm_type, -1)
            }
        };

        let p = Punishment {
            id: 0,
            name: target_name.to_owned(),
            uuid: normalize_ab_uuid(target_uuid_or_ip),
            reason: clean_reason.clone(),
            operator: operator.to_owned(),
            punishment_type: eff_type,
            start: now,
            end,
            calculation,
        };
        let saved = self.store.insert_punishment(p).await?;

        let dur_label = match saved.remaining_ms(now) {
            None => "Permanente".to_owned(),
            Some(ms) => format_duration_ms(ms),
        };
        let broadcast_line = if cfg.broadcast_punishments && !silent && !saved.punishment_type.is_note()
        {
            Some(format!(
                "&c{} &e{} &7recibió &c{} &8(&e{}&8) &7por &e{}&8: &f{}",
                cfg.prefix, saved.name, saved.punishment_type, dur_label, saved.operator, saved.reason
            ))
        } else {
            None
        };

        let kick_message = if saved.punishment_type.is_ban() {
            Some(saved.format_ban_screen_with(now, &cfg.prefix, cfg.ban_screen_template.as_deref()))
        } else if saved.punishment_type == PunishmentType::Kick {
            if let Some(ref tpl) = cfg.kick_screen_template {
                Some(
                    tpl.replace("{PREFIX}", &cfg.prefix)
                        .replace("{REASON}", &saved.reason)
                        .replace("{OPERATOR}", &saved.operator)
                        .replace("{ID}", &saved.id.to_string())
                        .replace("{PLAYER}", &saved.name),
                )
            } else {
                Some(format!(
                    "&c&l北辰 &8» &cExpulsado / Kicked\n\n&cRazón / Reason &8» &7{}\n&cPor / By &8» &e{}",
                    saved.reason, saved.operator
                ))
            }
        } else {
            None
        };

        // Trigger AdvancedBan `WarnActions` escalation if this was a warning!
        let mut escalated = None;
        if saved.punishment_type.is_warning() {
            let active_warns = self
                .active_warnings(target_name, Uuid::parse_str(target_uuid_or_ip).ok())
                .await?
                .len();
            if let Some(cmd_tmpl) = cfg.warn_actions.get(&active_warns).cloned() {
                let expanded = cmd_tmpl
                    .replace("%PLAYER%", target_name)
                    .replace("%REASON%", &clean_reason)
                    .replace("%COUNT%", &active_warns.to_string());
                if let Some(esc) = self
                    .execute_warn_action(target_name, target_uuid_or_ip, &expanded, silent)
                    .await
                {
                    escalated = Some(Box::new(esc));
                }
            }
        }

        Ok(PunishmentOutcome {
            punishment: saved,
            silent,
            broadcast_line,
            kick_message,
            escalated,
        })
    }

    async fn execute_warn_action(
        &self,
        target_name: &str,
        target_uuid: &str,
        action_cmd: &str,
        silent: bool,
    ) -> Option<PunishmentOutcome> {
        let parts: Vec<&str> = action_cmd
            .trim()
            .trim_start_matches('/')
            .split_whitespace()
            .collect();
        let root = parts.first()?.to_ascii_lowercase();
        let (ptype, dur, reason) = match root.as_str() {
            "kick" => (
                PunishmentType::Kick,
                None,
                parts.get(2..).map(|s| s.join(" ")).unwrap_or_default(),
            ),
            "ban" => (
                PunishmentType::Ban,
                None,
                parts.get(2..).map(|s| s.join(" ")).unwrap_or_default(),
            ),
            "tempban" => {
                let d = parse_duration_ms(parts.get(2)?).ok()?;
                (
                    PunishmentType::TempBan,
                    d,
                    parts.get(3..).map(|s| s.join(" ")).unwrap_or_default(),
                )
            }
            "mute" => (
                PunishmentType::Mute,
                None,
                parts.get(2..).map(|s| s.join(" ")).unwrap_or_default(),
            ),
            "tempmute" => {
                let d = parse_duration_ms(parts.get(2)?).ok()?;
                (
                    PunishmentType::TempMute,
                    d,
                    parts.get(3..).map(|s| s.join(" ")).unwrap_or_default(),
                )
            }
            _ => return None,
        };
        Box::pin(self.punish(
            target_name,
            target_uuid,
            "AutoWarn",
            ptype,
            dur,
            &reason,
            None,
            silent,
        ))
        .await
        .ok()
    }

    pub async fn unban(&self, target: &str, uuid: Option<Uuid>) -> Result<usize> {
        let keys = Self::keys_for(target, uuid, None);
        let mut count = self
            .store
            .delete_active_matching(&keys, |t| t.is_ban())
            .await?;
        if let Some(ref lb) = self.libertybans
            && let Ok(n) = lb.unban(target, uuid).await
        {
            count += n;
        }
        Ok(count)
    }

    pub async fn unmute(&self, target: &str, uuid: Option<Uuid>) -> Result<usize> {
        let keys = Self::keys_for(target, uuid, None);
        let mut count = self
            .store
            .delete_active_matching(&keys, |t| t.is_mute())
            .await?;
        if let Some(ref lb) = self.libertybans
            && let Ok(n) = lb.unmute(target, uuid).await
        {
            count += n;
        }
        Ok(count)
    }

    pub async fn unwarn_by_id(&self, id: i32) -> Result<bool> {
        self.store
            .delete_active_by_id_and_types(
                id,
                &[PunishmentType::Warning, PunishmentType::TempWarning],
            )
            .await
    }

    pub async fn unwarn_all(&self, target: &str, uuid: Option<Uuid>) -> Result<usize> {
        let keys = Self::keys_for(target, uuid, None);
        self.store
            .delete_active_matching(&keys, |t| t.is_warning())
            .await
    }

    pub async fn change_reason(&self, id: i32, new_reason: &str) -> Result<bool> {
        self.store.update_reason(id, new_reason).await
    }

    pub async fn history(
        &self,
        target: &str,
        uuid: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<Punishment>> {
        let keys = Self::keys_for(target, uuid, None);
        let mut list = self.store.get_history(&keys, limit).await?;
        if let Some(ref lb) = self.libertybans
            && let Ok(lb_hist) = lb.history(target, uuid, limit).await
        {
            list = merge_dedup_punishments(list, lb_hist, false);
            list.sort_by_key(|a| std::cmp::Reverse(a.start));
            list.truncate(limit);
        }
        Ok(list)
    }

    pub async fn active_for(
        &self,
        target: &str,
        uuid: Option<Uuid>,
        ip: Option<IpAddr>,
    ) -> Result<Vec<Punishment>> {
        let keys = Self::keys_for(target, uuid, ip);
        let rows = self.store.find_active_for_keys(&keys).await?;
        let now = now_millis();
        let mut active = Vec::new();
        for p in rows {
            if p.punishment_type.is_note() {
                continue;
            }
            if p.is_expired(now) {
                let _ = self.store.delete_active_by_id(p.id).await;
            } else {
                active.push(p);
            }
        }
        if let Some(addr) = ip
            && let Ok(cidrs) = self.store.find_active_cidr_bans().await
        {
            for p in cidrs {
                if !p.punishment_type.is_note()
                    && !p.is_expired(now)
                    && ip_matches_cidr_or_exact(addr, &p.uuid)
                    && !active.iter().any(|x| x.id == p.id)
                {
                    active.push(p);
                }
            }
        }
        if let Some(ref lb) = self.libertybans
            && let Ok(lb_rows) = lb.find_active_for(target, uuid, ip, now / 1000).await
        {
            let lb_sanctions: Vec<Punishment> = lb_rows
                .into_iter()
                .filter(|p| !p.punishment_type.is_note() && !p.is_expired(now))
                .collect();
            active = merge_dedup_punishments(active, lb_sanctions, false);
        }
        Ok(active)
    }

    pub async fn banlist(&self, limit: usize) -> Result<Vec<Punishment>> {
        let rows = self.store.list_active(limit).await?;
        let now = now_millis();
        let mut out: Vec<Punishment> = rows
            .into_iter()
            .filter(|p| !p.is_expired(now) && !p.punishment_type.is_note())
            .collect();
        if let Some(ref lb) = self.libertybans
            && let Ok(lb_bans) = lb.list_active_bans(limit, now / 1000).await
        {
            out = merge_dedup_punishments(out, lb_bans, true);
            out.sort_by_key(|a| std::cmp::Reverse(a.start));
            out.truncate(limit);
        }
        Ok(out)
    }

    /// Publish a multi-proxy punishment event over Redis Pub/Sub (no-op if `bans.redis-url` is unset).
    pub async fn publish_sync_event(&self, event: BanSyncEvent) {
        let (redis_url, channel) = {
            let cfg = self.cfg.read();
            (cfg.redis_url.clone(), cfg.redis_channel.clone())
        };
        let Some(raw_url) = redis_url else {
            return;
        };
        let Ok(payload) = serde_json::to_string(&event) else {
            return;
        };
        let (addr, password) = match parse_redis_url(&raw_url) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(err = %e, "refusing insecure beichen-bans Redis publish");
                return;
            }
        };
        let Ok(Ok(mut stream)) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::net::TcpStream::connect(&addr),
        )
        .await
        else {
            return;
        };
        use tokio::io::AsyncWriteExt;
        let mut buf = String::new();
        if let Some(pw) = password {
            buf.push_str(&format!("*2\r\n$4\r\nAUTH\r\n${}\r\n{pw}\r\n", pw.len()));
        }
        buf.push_str(&format!(
            "*3\r\n$7\r\nPUBLISH\r\n${}\r\n{channel}\r\n${}\r\n{payload}\r\n",
            channel.len(),
            payload.len()
        ));
        let _ = stream.write_all(buf.as_bytes()).await;
        let _ = stream.flush().await;
    }

    /// Subscribe to `bans.redis-channel` and invoke `on_event` for every remote proxy's punishment event!
    pub async fn run_redis_subscriber<F>(
        &self,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
        on_event: F,
    ) where
        F: Fn(BanSyncEvent) + Send + Sync,
    {
        let (raw_url, channel) = {
            let cfg = self.cfg.read();
            (cfg.redis_url.clone(), cfg.redis_channel.clone())
        };
        let Some(raw_url) = raw_url else {
            return;
        };
        let (addr, password) = match parse_redis_url(&raw_url) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!(err = %e, "refusing insecure beichen-bans Redis subscriber");
                return;
            }
        };

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            match self
                .redis_subscribe_once(&addr, password.as_deref(), &channel, &mut shutdown_rx, &on_event)
                .await
            {
                Ok(()) => break,
                Err(e) => {
                    tracing::warn!(addr = %addr, err = %e, "beichen-bans Redis subscriber disconnected; reconnecting in 5s");
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                    }
                }
            }
        }
    }

    async fn redis_subscribe_once<F>(
        &self,
        addr: &str,
        password: Option<&str>,
        channel: &str,
        shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
        on_event: &F,
    ) -> Result<()>
    where
        F: Fn(BanSyncEvent) + Send + Sync,
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let stream = tokio::net::TcpStream::connect(addr).await?;
        let (read_half, mut write_half) = stream.into_split();
        let mut init_buf = String::new();
        if let Some(pw) = password {
            init_buf.push_str(&format!("*2\r\n$4\r\nAUTH\r\n${}\r\n{pw}\r\n", pw.len()));
        }
        init_buf.push_str(&format!(
            "*2\r\n$9\r\nSUBSCRIBE\r\n${}\r\n{channel}\r\n",
            channel.len()
        ));
        write_half.write_all(init_buf.as_bytes()).await?;
        write_half.flush().await?;
        tracing::info!(addr = %addr, channel = %channel, "beichen-bans Redis pub/sub subscribed");

        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        loop {
            line.clear();
            tokio::select! {
                _ = shutdown_rx.changed() => return Ok(()),
                res = reader.read_line(&mut line) => {
                    let n = res?;
                    if n == 0 {
                        anyhow::bail!("redis EOF");
                    }
                    let trimmed = line.trim();
                    if let Some(err_msg) = trimmed.strip_prefix('-') {
                        anyhow::bail!("redis protocol error: {err_msg}");
                    }
                    if trimmed.starts_with('{')
                        && let Ok(ev) = serde_json::from_str::<BanSyncEvent>(trimmed)
                        && ev.origin_proxy != self.instance_id
                    {
                        on_event(ev);
                    }
                }
            }
        }
    }
}

fn parse_redis_url(raw: &str) -> Result<(String, Option<String>)> {
    let raw_trimmed = raw.trim();
    if raw_trimmed.starts_with("rediss://") {
        anyhow::bail!(
            "rediss:// TLS Redis URLs are not supported yet; refusing silent plaintext TCP downgrade"
        );
    }
    let trimmed = raw_trimmed.strip_prefix("redis://").unwrap_or(raw_trimmed);
    let (auth, host_part) = match trimmed.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, trimmed),
    };
    let host_only = host_part.split('/').next().unwrap_or(host_part);
    let addr = if host_only.contains(':') {
        host_only.to_owned()
    } else {
        format!("{host_only}:6379")
    };
    let password = auth.and_then(|a| {
        let pw = a.split_once(':').map(|(_, p)| p).unwrap_or(a);
        if pw.is_empty() {
            None
        } else {
            Some(pw.to_owned())
        }
    });
    Ok((addr, password))
}


/// Normalize a punishment text field for cross-store deduplication (trim, collapse whitespace, lowercase).
fn norm_punishment_field(s: &str) -> String {
    s.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// True when `sec` (secondary LibertyBans store) mirrors `pri` (primary AdvancedBan store).
/// Accounts for LibertyBans storing whole-second timestamps (`start_s * 1000`) vs AdvancedBan's
/// millisecond timestamps, plus case/whitespace normalization in reason/operator/target.
fn punishments_mirror(pri: &Punishment, sec: &Punishment, include_target_identity: bool) -> bool {
    if pri.punishment_type != sec.punishment_type || pri.is_permanent() != sec.is_permanent() {
        return false;
    }
    if include_target_identity {
        let same_name = !pri.name.is_empty() && pri.name.eq_ignore_ascii_case(&sec.name);
        let same_uuid = !pri.uuid.is_empty() && pri.uuid.eq_ignore_ascii_case(&sec.uuid);
        if !same_name && !same_uuid {
            return false;
        }
    }
    if norm_punishment_field(&pri.reason) != norm_punishment_field(&sec.reason) {
        return false;
    }
    let pri_op = norm_punishment_field(&pri.operator);
    let sec_op = norm_punishment_field(&sec.operator);
    if pri_op != sec_op && pri_op != "staff" && sec_op != "staff" {
        return false;
    }
    let start_close = pri.start == 0
        || sec.start == 0
        || pri.start.saturating_sub(sec.start).abs() <= 60_000;
    if !start_close {
        return false;
    }
    if !pri.is_permanent() {
        let end_close = pri.end <= 0
            || sec.end <= 0
            || pri.end.saturating_sub(sec.end).abs() <= 60_000;
        if !end_close {
            return false;
        }
    }
    true
}

/// Merge primary (AdvancedBan) and secondary (LibertyBans) punishments, keeping all primary rows
/// and skipping secondary rows that mirror a primary row (1-to-1 matching so legitimate repeated
/// sanctions at distinct times are preserved).
pub fn merge_dedup_punishments(
    primary: Vec<Punishment>,
    secondary: Vec<Punishment>,
    include_target_identity: bool,
) -> Vec<Punishment> {
    let mut matched_primary = vec![false; primary.len()];
    let mut out = primary;
    for sec in secondary {
        let mut is_mirror = false;
        for (i, used) in matched_primary.iter_mut().enumerate() {
            if !*used && punishments_mirror(&out[i], &sec, include_target_identity) {
                *used = true;
                is_mirror = true;
                break;
            }
        }
        if !is_mirror {
            out.push(sec);
        }
    }
    out
}

#[cfg(test)]
mod security_tests {
    use super::*;

    fn mk_pun(
        id: i32,
        name: &str,
        ptype: PunishmentType,
        reason: &str,
        operator: &str,
        start: i64,
        end: i64,
    ) -> Punishment {
        Punishment {
            id,
            name: name.to_owned(),
            uuid: "00112233445566778899aabbccddeeff".to_owned(),
            reason: reason.to_owned(),
            operator: operator.to_owned(),
            punishment_type: ptype,
            start,
            end,
            calculation: None,
        }
    }

    #[test]
    fn rejects_rediss_plaintext_downgrade() {
        assert!(parse_redis_url("rediss://:secret@127.0.0.1:6379").is_err());
        let (addr, pw) = parse_redis_url("redis://:secret@127.0.0.1:6379").unwrap();
        assert_eq!(addr, "127.0.0.1:6379");
        assert_eq!(pw.as_deref(), Some("secret"));
    }

    #[test]
    fn merge_dedup_removes_mirrored_libertybans_warnings_and_preserves_distinct_ones() {
        // Primary AdvancedBan has 2 warnings (ms timestamps); secondary LibertyBans mirrors
        // both (second-aligned timestamps, different IDs) plus has 1 unique LibertyBans-only mute.
        let primary = vec![
            mk_pun(946, "PlayerA", PunishmentType::Warning, "Flood", "ModOne", 1_700_000_123_456, -1),
            mk_pun(944, "PlayerA", PunishmentType::Warning, "Flood", "ModOne", 1_700_000_000_789, -1),
        ];
        let secondary = vec![
            mk_pun(3221, "PlayerA", PunishmentType::Warning, "  flood ", "modone", 1_700_000_123_000, -1),
            mk_pun(3220, "PlayerA", PunishmentType::Warning, "Flood", "Staff", 1_700_000_000_000, -1),
            mk_pun(3250, "PlayerA", PunishmentType::TempMute, "Insultos", "ModTwo", 1_700_005_000_000, 1_700_008_600_000),
        ];
        let merged = merge_dedup_punishments(primary, secondary, false);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, 946);
        assert_eq!(merged[1].id, 944);
        assert_eq!(merged[2].id, 3250);
    }

    #[test]
    fn merge_dedup_respects_target_identity_for_banlist() {
        let primary = vec![mk_pun(
            10,
            "Alice",
            PunishmentType::Ban,
            "Hacks",
            "Admin",
            1_700_000_000_100,
            -1,
        )];
        let mut bob_ban = mk_pun(
            20,
            "Bob",
            PunishmentType::Ban,
            "Hacks",
            "Admin",
            1_700_000_000_000,
            -1,
        );
        bob_ban.uuid = "ffeeddccbbaa99887766554433221100".to_owned();
        let alice_mirror = mk_pun(
            21,
            "alice",
            PunishmentType::Ban,
            "Hacks",
            "Admin",
            1_700_000_000_000,
            -1,
        );
        let merged = merge_dedup_punishments(primary, vec![bob_ban, alice_mirror], true);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].name, "Alice");
        assert_eq!(merged[1].name, "Bob");
    }
}
