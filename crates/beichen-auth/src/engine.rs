//! 3-in-1 FastLogin + LimboAuth + AuthMe policy & lifecycle engine.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use uuid::Uuid;

use crate::config::{AuthConfig, AuthMode, AuthSchema, FloodgatePolicy};
use crate::hash::{
    generate_random_password, hash_matches_target, hash_password, verify_password,
};
use crate::mojang::{MojangLookup, MojangResolver};
use crate::store::{now_millis, offline_uuid, AuthAccount, AuthStore};
use crate::totp;

/// Outcome of deciding how to handle an incoming Login Start (`Hello`) packet.
#[derive(Debug, Clone)]
pub enum LoginDecision {
    /// Auth module disabled: follow proxy top-level `online-mode`.
    PassThrough { use_online_mode: bool },
    /// Reject immediately at Login phase (starting guard, `ForceSingleSession`, `preventOtherCase`,
    /// invalid nickname, `switchMode`, Mojang fail-closed, etc.).
    Reject(String),
    /// Enforce Mojang RSA-1024 + AES-128/CFB8 + `hasJoined` verification!
    RequireOnlineMode {
        /// If `false`, player still enters Auth Limbo for `/login` after Mojang verification (2FA mode).
        auto_login: bool,
        /// If `Some(old_lower)`, Mojang name-change detected — rename this DB account after `hasJoined` succeeds!
        pending_rename_from: Option<String>,
        /// Existing DB record if already known.
        known_account: Option<Box<AuthAccount>>,
    },
    /// Verified Floodgate/Bedrock or valid IP session auto-login: skip Auth Limbo straight to backend!
    OfflineAutoLogin {
        uuid: Uuid,
        username: String,
        floodgate: bool,
    },
    /// Cracked player must authenticate inside in-process Auth Limbo (`/register` or `/login` [+ `/2fa`]).
    RequireAuthLimbo {
        registered: bool,
        has_totp: bool,
        uuid: Uuid,
        username: String,
    },
}

/// Outcome of verifying a password in Auth Limbo.
#[derive(Debug, Clone)]
pub enum PasswordLoginOutcome {
    /// Authenticated completely (no TOTP required) — ready to leave Limbo!
    Authenticated(AuthAccount),
    /// Password matched, but account has TOTP 2FA enabled — require `/2fa <code>` before leaving Limbo!
    NeedsTotp(AuthAccount),
    /// Password incorrect or account not found.
    InvalidPassword,
}

/// Result of handling an in-game or admin auth command.
#[derive(Debug, Clone)]
pub enum AuthCmdResult {
    /// Reply lines to send to the invoking player.
    Reply(Vec<String>),
    /// Reply lines AND disconnect the player (e.g. after `/premium` or `/unregister`).
    ReplyAndKick { messages: Vec<String>, kick_reason: String },
    /// Reply lines AND move the player back into Auth Limbo (after `/logout`).
    ReplyAndLogout(Vec<String>),
    /// Admin `/beichenauth forcelogin <target>` — notify proxy to release a Limbo session if waiting.
    ForceLoginTarget { target: String, messages: Vec<String> },
}

pub struct BeichenAuth {
    cfg: RwLock<AuthConfig>,
    store: AuthStore,
    mojang: MojangResolver,
    ready: AtomicBool,
    /// `(lower_name, ip) -> failed_at` for FastLogin `secondAttemptCracked`.
    failed_online_attempts: Mutex<FxHashMap<(String, IpAddr), Instant>>,
    /// `lower_name -> (pending_b32_secret, created_at)` during `/2fa setup` -> `/2fa confirm`.
    pending_totp_setup: Mutex<FxHashMap<String, (String, Instant)>>,
    /// `lower_name -> confirmed_at` for FastLogin `premium-warning` two-step `/premium` confirmation.
    pending_premium_confirm: Mutex<FxHashMap<String, Instant>>,
    /// Rolling window of failed `/login` or `/2fa` timestamps per IP (`AuthMe.Security.tempban`).
    bruteforce_failures: Mutex<FxHashMap<IpAddr, Vec<Instant>>>,
    /// Active in-memory brute-force IP blocks (`ip -> unblock_at`).
    bruteforce_blocked_until: Mutex<FxHashMap<IpAddr, Instant>>,
    /// Highest accepted 30s TOTP step per lowercase username to prevent 90-second code replay.
    last_totp_step: Mutex<FxHashMap<String, u64>>,
    /// Rolling window of failed `/2fa confirm` or `/2fa remove` attempts per lowercase username.
    totp_cmd_failures: Mutex<FxHashMap<String, Vec<Instant>>>,
}

impl BeichenAuth {
    pub fn new(cfg: AuthConfig, http: reqwest::Client) -> Result<Self> {
        let store = AuthStore::open(&cfg)?;
        let mojang = MojangResolver::new(
            http,
            cfg.mojang_profile_url.clone(),
            cfg.mojang_fallback_profile_url.clone(),
            Duration::from_secs(cfg.mojang_cache_ttl_secs),
            Duration::from_secs(cfg.mojang_negative_cache_ttl_secs),
            cfg.mojang_request_limit_per_10m,
        );
        // Memory & SQLite are initialized synchronously in `AuthStore::open`, so mark them ready immediately;
        // MySQL starts `ready = false` until `initialize().await` verifies connectivity & detects schema (fail-closed!).
        let invalid_hybrid_authme =
            cfg.mode == AuthMode::Hybrid && store.resolved_schema() == AuthSchema::Authme;
        let sync_ready = !invalid_hybrid_authme
            && (cfg.mode == AuthMode::Disabled
                || (!cfg.database.starts_with("mysql://")
                    && !cfg.database.starts_with("mariadb://")));
        Ok(Self {
            cfg: RwLock::new(cfg),
            store,
            mojang,
            ready: AtomicBool::new(sync_ready),
            failed_online_attempts: Mutex::new(FxHashMap::default()),
            pending_totp_setup: Mutex::new(FxHashMap::default()),
            pending_premium_confirm: Mutex::new(FxHashMap::default()),
            bruteforce_failures: Mutex::new(FxHashMap::default()),
            bruteforce_blocked_until: Mutex::new(FxHashMap::default()),
            last_totp_step: Mutex::new(FxHashMap::default()),
            totp_cmd_failures: Mutex::new(FxHashMap::default()),
        })
    }

    /// Initialize database storage (auto-detect existing prod tables, optional DDL) and open the login gate.
    pub async fn initialize(&self) -> Result<AuthSchema> {
        let schema = self.store.initialize().await?;
        let cfg = self.cfg.read().clone();
        if cfg.mode == AuthMode::Hybrid && schema == AuthSchema::Authme {
            self.ready.store(false, Ordering::Release);
            return Err(anyhow!(
                "AuthMode::Hybrid cannot be used with standalone AuthSchema::Authme (no premium column); \
                 use authme_fastlogin, limboauth, or nlogin, or set auth.mode = \"offline\""
            ));
        }
        Self::warn_insecure_floodgate(&cfg);
        self.ready.store(true, Ordering::Release);
        tracing::info!(
            mode = ?cfg.mode,
            schema = ?schema,
            write_hash = ?crate::hash::resolve_write_hash(cfg.write_hash, schema),
            "beichen-auth ready"
        );
        Ok(schema)
    }

    fn warn_insecure_floodgate(cfg: &AuthConfig) {
        if cfg.mode != AuthMode::Disabled
            && matches!(
                cfg.floodgate_policy,
                FloodgatePolicy::AutoLogin | FloodgatePolicy::NoConflict
            )
        {
            tracing::warn!(
                policy = ?cfg.floodgate_policy,
                prefix = %cfg.floodgate_prefix,
                "INSECURE CONFIG: floodgate-policy trusts raw username prefixes without cryptographic \
                 Geyser/Floodgate verification; set floodgate-policy = \"require-auth\" on public proxies!"
            );
        }
    }

    async fn hash_password_async(
        password: String,
        write_hash: crate::config::WriteHashKind,
        schema: AuthSchema,
        bcrypt_cost: u32,
    ) -> Result<String> {
        tokio::task::spawn_blocking(move || hash_password(&password, write_hash, schema, bcrypt_cost))
            .await
            .map_err(|e| anyhow!("password hashing task panicked: {e}"))?
    }

    async fn verify_password_async(password: String, stored_hash: String) -> bool {
        tokio::task::spawn_blocking(move || verify_password(&password, &stored_hash))
            .await
            .unwrap_or(false)
    }

    fn verify_totp_no_replay(&self, lower_user: &str, secret: &str, code: &str) -> bool {
        let Some(step) = totp::verify_totp_now_step(secret, code) else {
            return false;
        };
        let mut steps = self.last_totp_step.lock();
        if let Some(&prev) = steps.get(lower_user)
            && step <= prev
        {
            return false;
        }
        if steps.len() > 50_000 {
            let cutoff = step.saturating_sub(120);
            steps.retain(|_, &mut s| s >= cutoff);
            if steps.len() > 50_000 {
                steps.clear();
            }
        }
        steps.insert(lower_user.to_owned(), step);
        true
    }

    fn is_totp_cmd_rate_limited(&self, lower_user: &str) -> bool {
        const MAX_TOTP_CMD_FAILS: usize = 5;
        const WINDOW: Duration = Duration::from_secs(300);
        let now = Instant::now();
        let mut map = self.totp_cmd_failures.lock();
        let Some(entry) = map.get_mut(lower_user) else {
            return false;
        };
        entry.retain(|t| now.duration_since(*t) <= WINDOW);
        if entry.is_empty() {
            map.remove(lower_user);
            return false;
        }
        entry.len() >= MAX_TOTP_CMD_FAILS
    }

    fn record_totp_cmd_failure(&self, lower_user: &str) {
        const WINDOW: Duration = Duration::from_secs(300);
        let now = Instant::now();
        let mut map = self.totp_cmd_failures.lock();
        if map.len() > 20_000 {
            map.retain(|_, v| {
                v.retain(|t| now.duration_since(*t) <= WINDOW);
                !v.is_empty()
            });
            if map.len() > 20_000 {
                map.clear();
            }
        }
        let entry = map.entry(lower_user.to_owned()).or_default();
        entry.retain(|t| now.duration_since(*t) <= WINDOW);
        entry.push(now);
    }

    fn clear_totp_cmd_failures(&self, lower_user: &str) {
        self.totp_cmd_failures.lock().remove(lower_user);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn mode(&self) -> AuthMode {
        self.cfg.read().mode
    }

    /// Snapshot of the active runtime `AuthConfig` (hot-reloaded on `SIGHUP` / `/proxy reload`).
    pub fn config(&self) -> AuthConfig {
        self.cfg.read().clone()
    }

    /// Hot-reload runtime auth policies (registration lock, restricted IPs, brute-force limits,
    /// alt alerts, Limbo UX, password rules, etc.) without restarting the proxy.
    pub fn reload_config(&self, new_cfg: AuthConfig) {
        Self::warn_insecure_floodgate(&new_cfg);
        *self.cfg.write() = new_cfg;
    }

    pub fn resolved_schema(&self) -> AuthSchema {
        self.store.resolved_schema()
    }

    pub fn store(&self) -> &AuthStore {
        &self.store
    }

    /// Look up Mojang UUID for a username via our rate-limited cached FastLogin resolver.
    pub async fn lookup_mojang(&self, username: &str) -> MojangLookup {
        self.mojang.lookup_username(username).await
    }

    /// Convenience helper returning `Option<Uuid>`.
    pub async fn lookup_mojang_premium_uuid(&self, username: &str) -> Option<Uuid> {
        match self.mojang.lookup_username(username).await {
            MojangLookup::Premium { uuid, .. } => Some(uuid),
            _ => None,
        }
    }

    /// Record a failed Mojang online-mode handshake for `secondAttemptCracked` support.
    pub fn note_failed_online_attempt(&self, username: &str, ip: IpAddr) {
        let ip = ip.to_canonical();
        if self.cfg.read().second_attempt_cracked {
            let mut map = self.failed_online_attempts.lock();
            if map.len() > 10_000 {
                let now = Instant::now();
                map.retain(|_, &mut t| now.duration_since(t) <= Duration::from_secs(300));
                if map.len() > 10_000 {
                    map.clear();
                }
            }
            map.insert((username.to_ascii_lowercase(), ip), Instant::now());
        }
    }

    /// Check whether `ip` is allowed for `username` under `allow-restricted-users`.
    pub fn is_restricted_ip_allowed(&self, username: &str, ip: IpAddr) -> bool {
        self.cfg
            .read()
            .is_restricted_ip_allowed(username, ip.to_canonical())
    }

    /// Check if `ip` is currently blocked by the brute-force IP tempban guard.
    pub fn check_bruteforce_blocked(&self, ip: IpAddr) -> Option<Duration> {
        let ip = ip.to_canonical();
        let now = Instant::now();
        let mut map = self.bruteforce_blocked_until.lock();
        if let Some(&until) = map.get(&ip) {
            if until > now {
                return Some(until.duration_since(now));
            }
            map.remove(&ip);
        }
        None
    }

    /// Record a failed `/login` or `/2fa` attempt from `ip`.
    /// Returns `Some(tempban_duration)` when the IP hits `bruteforce-max-attempts`!
    pub fn record_auth_failure(&self, ip: IpAddr) -> Option<Duration> {
        let ip = ip.to_canonical();
        let (max_attempts, window_secs, tempban_secs) = {
            let cfg = self.cfg.read();
            (
                cfg.bruteforce_max_attempts,
                cfg.bruteforce_window_secs.max(10),
                cfg.bruteforce_tempban_secs.max(10),
            )
        };
        if max_attempts == 0 {
            return None;
        }
        let now = Instant::now();
        let window = Duration::from_secs(window_secs);
        let mut failures = self.bruteforce_failures.lock();
        if failures.len() > 50_000 {
            failures.retain(|_, v| {
                v.retain(|t| now.duration_since(*t) <= window);
                !v.is_empty()
            });
            if failures.len() > 50_000 {
                failures.clear();
            }
        }
        let entry = failures.entry(ip).or_default();
        entry.retain(|t| now.duration_since(*t) <= window);
        entry.push(now);
        if entry.len() as u32 >= max_attempts {
            entry.clear();
            drop(failures);
            let ban_dur = Duration::from_secs(tempban_secs);
            let mut blocked = self.bruteforce_blocked_until.lock();
            if blocked.len() > 50_000 {
                blocked.retain(|_, until| *until > now);
                if blocked.len() > 50_000 {
                    blocked.clear();
                }
            }
            blocked.insert(ip, now + ban_dur);
            return Some(ban_dur);
        }
        None
    }

    /// Clear recent brute-force failures for `ip` after a successful authentication.
    pub fn clear_auth_failures(&self, ip: IpAddr) {
        self.bruteforce_failures.lock().remove(&ip.to_canonical());
    }

    /// Manually clear an active in-memory brute-force block for `ip` (`/beichenauth unblock <ip>`).
    pub fn unblock_bruteforce_ip(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        let removed_block = self.bruteforce_blocked_until.lock().remove(&ip).is_some();
        let removed_fail = self.bruteforce_failures.lock().remove(&ip).is_some();
        removed_block || removed_fail
    }

    /// AuthMe `displayOtherAccounts`: returns all accounts sharing `ip` when the total count meets
    /// `display-other-accounts-threshold` (default `>= 2`).
    pub async fn check_alt_accounts(&self, ip: IpAddr) -> Option<Vec<String>> {
        let ip = ip.to_canonical();
        let (enabled, threshold) = {
            let cfg = self.cfg.read();
            (cfg.display_other_accounts, cfg.display_other_accounts_threshold.max(2))
        };
        if !enabled || !self.is_ready() {
            return None;
        }
        let Ok(raw) = self.store.list_accounts_by_ip(&ip.to_string()).await else {
            return None;
        };
        let mut seen = std::collections::HashSet::with_capacity(raw.len());
        let mut deduped = Vec::with_capacity(raw.len());
        for name in raw {
            if seen.insert(name.to_ascii_lowercase()) {
                deduped.push(name);
            }
        }
        if deduped.len() >= threshold {
            Some(deduped)
        } else {
            None
        }
    }

    fn is_floodgate_name(cfg: &AuthConfig, username: &str) -> bool {
        !cfg.floodgate_prefix.is_empty() && username.starts_with(&cfg.floodgate_prefix)
    }

    fn is_unrestricted(cfg: &AuthConfig, username: &str) -> bool {
        cfg.unrestricted_names
            .iter()
            .any(|n| n.eq_ignore_ascii_case(username))
    }

    /// Core 3-in-1 login decision engine called right after `Login Hello` (before encryption or Limbo).
    pub async fn decide_login(
        &self,
        username: &str,
        ip: IpAddr,
        global_online_mode: bool,
        already_online: bool,
        active_logins_from_ip: usize,
    ) -> LoginDecision {
        let ip = ip.to_canonical();
        let cfg = self.cfg.read().clone();
        if cfg.mode == AuthMode::Disabled {
            return LoginDecision::PassThrough {
                use_online_mode: global_online_mode,
            };
        }

        // 1. Fail-closed startup guard (prevents FastLogin's classic pre-init offline leak!)
        if !self.is_ready() {
            return LoginDecision::Reject(
                "El servidor aún está iniciando. Vuelve a entrar en unos segundos. (Server is still starting.)"
                    .to_owned(),
            );
        }

        // 1b. Brute-force IP tempban guard (`AuthMe.Security.tempban` + `LimboAuth.bruteforce-max-attempts`)
        if let Some(rem) = self.check_bruteforce_blocked(ip) {
            let secs = rem.as_secs().max(1);
            return LoginDecision::Reject(format!(
                "Tu IP está bloqueada temporalmente por demasiados intentos fallidos ({secs}s). (Temporarily blocked: {secs}s.)"
            ));
        }

        // 1c. Restricted Staff IP Lock (`AuthMe.AllowRestrictedUser`) — checked BEFORE bypasses & sessions!
        if !cfg.is_restricted_ip_allowed(username, ip) {
            tracing::warn!(
                player = %username,
                ip = %ip,
                "blocked login to restricted account from unauthorized IP"
            );
            return LoginDecision::Reject(
                "Acceso restringido: tu IP no está autorizada para esta cuenta. (Restricted account: IP not allowed.)"
                    .to_owned(),
            );
        }

        // 2. AuthMe `ForceSingleSession` + FastLogin `STILL_ONLINE` guard
        if cfg.force_single_session && already_online {
            return LoginDecision::Reject(
                "Tu conexión anterior sigue abierta en el servidor. Vuelve a entrar en unos segundos."
                    .to_owned(),
            );
        }

        // 3. AuthMe `maxLoginPerIp`
        if cfg.max_login_per_ip > 0 && active_logins_from_ip >= cfg.max_login_per_ip {
            return LoginDecision::Reject(format!(
                "Has alcanzado el límite máximo de sesiones simultáneas por IP ({}).",
                cfg.max_login_per_ip
            ));
        }

        // 4. Unrestricted bypass names (AuthMe `UnrestrictedName`)
        if Self::is_unrestricted(&cfg, username) {
            return LoginDecision::OfflineAutoLogin {
                uuid: offline_uuid(username),
                username: username.to_owned(),
                floodgate: false,
            };
        }

        // 5. Nickname length & character validation (AuthMe) — always enforced BEFORE Floodgate bypasses!
        let is_fg = Self::is_floodgate_name(&cfg, username);
        if is_fg {
            let stripped = username
                .strip_prefix(&cfg.floodgate_prefix)
                .unwrap_or(username);
            if username.len() > cfg.max_nickname_len
                || !MojangResolver::is_valid_mojang_username(stripped)
            {
                return LoginDecision::Reject(
                    "Nombre de usuario inválido (solo letras, números y guion bajo _).".to_owned(),
                );
            }
        } else {
            if username.len() < cfg.min_nickname_len
                || username.len() > cfg.max_nickname_len
            {
                return LoginDecision::Reject(format!(
                    "Nombre de usuario inválido (debe tener entre {} y {} caracteres).",
                    cfg.min_nickname_len, cfg.max_nickname_len
                ));
            }
            if !username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return LoginDecision::Reject(
                    "Nombre de usuario inválido (solo letras, números y guion bajo _).".to_owned(),
                );
            }
        }

        // 6. Floodgate / Bedrock player check (defaults to RequireAuth; AutoLogin/NoConflict opt-in only)
        if is_fg {
            match cfg.floodgate_policy {
                FloodgatePolicy::AutoLogin => {
                    return LoginDecision::OfflineAutoLogin {
                        uuid: offline_uuid(username),
                        username: username.to_owned(),
                        floodgate: true,
                    };
                }
                FloodgatePolicy::NoConflict => {
                    let stripped = username
                        .strip_prefix(&cfg.floodgate_prefix)
                        .unwrap_or(username);
                    if MojangResolver::is_valid_mojang_username(stripped)
                        && matches!(self.mojang.lookup_username(stripped).await, MojangLookup::Cracked)
                    {
                        return LoginDecision::OfflineAutoLogin {
                            uuid: offline_uuid(username),
                            username: username.to_owned(),
                            floodgate: true,
                        };
                    }
                }
                FloodgatePolicy::RequireAuth => {}
            }
        }

        // 7. Query existing DB account (fail-closed on DB errors!)
        let account = match self.store.get_by_name(username).await {
            Ok(acc) => acc,
            Err(e) => {
                tracing::error!(player = %username, err = %e, "auth database lookup failed (fail-closed)");
                return LoginDecision::Reject(
                    "Error temporal al consultar la base de datos de autenticación. Intenta de nuevo."
                        .to_owned(),
                );
            }
        };

        if let Some(acc) = account {
            // 7a. Known Premium account -> ALWAYS enforce Mojang online-mode in Hybrid mode!
            if acc.is_premium && cfg.mode == AuthMode::Hybrid {
                return LoginDecision::RequireOnlineMode {
                    auto_login: cfg.auto_login_premium,
                    pending_rename_from: None,
                    known_account: Some(Box::new(acc)),
                };
            }

            // 7b. AuthMe `preventOtherCase`: exact casing required for registered cracked accounts
            if cfg.prevent_other_case && acc.nickname != username {
                return LoginDecision::Reject(format!(
                    "Debes entrar con el nombre exacto: {} (EN: Please join with exact casing: {})",
                    acc.nickname, acc.nickname
                ));
            }

            // 7c. Check IP-bound session auto-login (AuthMe `sessions` / LimboAuth `purge-cache-millis`)
            if Self::is_session_valid(&cfg, &acc, ip) {
                return LoginDecision::OfflineAutoLogin {
                    uuid: acc.uuid,
                    username: acc.nickname,
                    floodgate: acc.floodgate,
                };
            }

            // 7d. Registered cracked account -> park in Auth Limbo for `/login` (+ `/2fa` if enabled)
            return LoginDecision::RequireAuthLimbo {
                registered: true,
                has_totp: acc.has_totp(),
                uuid: acc.uuid,
                username: acc.nickname,
            };
        }

        // 8. Unknown account (not yet in DB)
        if cfg.mode == AuthMode::Offline {
            if cfg.kick_non_registered || !cfg.registration_enabled {
                return LoginDecision::Reject(cfg.kick_non_registered_message);
            }
            return LoginDecision::RequireAuthLimbo {
                registered: false,
                has_totp: false,
                uuid: offline_uuid(username),
                username: username.to_owned(),
            };
        }

        // Hybrid mode unknown player: check `secondAttemptCracked` first
        if cfg.second_attempt_cracked {
            let mut failed = self.failed_online_attempts.lock();
            if let Some(&t) = failed.get(&(username.to_ascii_lowercase(), ip))
                && Instant::now().duration_since(t) <= Duration::from_secs(300)
            {
                failed.remove(&(username.to_ascii_lowercase(), ip));
                if cfg.kick_non_registered || !cfg.registration_enabled {
                    return LoginDecision::Reject(cfg.kick_non_registered_message);
                }
                return LoginDecision::RequireAuthLimbo {
                    registered: false,
                    has_totp: false,
                    uuid: offline_uuid(username),
                    username: username.to_owned(),
                };
            }
        }

        // FastLogin `nameChangeCheck` + `autoRegister` Mojang API check
        if cfg.name_change_check || cfg.auto_detect_mojang_premium {
            match self.mojang.lookup_username(username).await {
                MojangLookup::Premium { uuid, .. } => {
                    // Check if this Mojang UUID already exists under an old username (nameChangeCheck!)
                    // Already-registered renamed players are allowed even when registration is closed!
                    if cfg.name_change_check
                        && let Ok(Some(old_acc)) = self.store.get_by_premium_uuid(uuid).await
                    {
                        return LoginDecision::RequireOnlineMode {
                            auto_login: cfg.auto_login_premium,
                            pending_rename_from: Some(old_acc.lowercase_nickname.clone()),
                            known_account: Some(Box::new(old_acc)),
                        };
                    }
                    if cfg.kick_non_registered || !cfg.registration_enabled {
                        return LoginDecision::Reject(cfg.kick_non_registered_message);
                    }
                    if cfg.auto_detect_mojang_premium {
                        return LoginDecision::RequireOnlineMode {
                            auto_login: cfg.auto_login_premium,
                            pending_rename_from: None,
                            known_account: None,
                        };
                    }
                }
                MojangLookup::Cracked => {}
                MojangLookup::RateLimited => {
                    tracing::warn!(
                        player = %username,
                        "Mojang profile lookup rate-limited for unknown player"
                    );
                    if cfg.fail_closed_on_mojang_error {
                        return LoginDecision::Reject(
                            "No se pudo verificar tu cuenta con Mojang. Intenta de nuevo en unos segundos."
                                .to_owned(),
                        );
                    }
                }
                MojangLookup::Error(ref reason) => {
                    tracing::warn!(
                        player = %username,
                        reason = %reason,
                        "Mojang profile lookup failed for unknown player"
                    );
                    if cfg.fail_closed_on_mojang_error {
                        return LoginDecision::Reject(
                            "No se pudo verificar tu cuenta con Mojang. Intenta de nuevo en unos segundos."
                                .to_owned(),
                        );
                    }
                }
            }
        }

        // Registration lock (`AuthMe.kickNonRegistered` / `AuthMe.registration.enabled = false`)
        if cfg.kick_non_registered || !cfg.registration_enabled {
            return LoginDecision::Reject(cfg.kick_non_registered_message);
        }

        // FastLogin `switchMode`: block brand-new cracked accounts while allowing existing ones
        if cfg.switch_mode {
            return LoginDecision::Reject(
                "El servidor solo admite nuevas cuentas premium de Minecraft. (Premium accounts only.)"
                    .to_owned(),
            );
        }

        LoginDecision::RequireAuthLimbo {
            registered: false,
            has_totp: false,
            uuid: offline_uuid(username),
            username: username.to_owned(),
        }
    }

    fn is_session_valid(cfg: &AuthConfig, acc: &AuthAccount, ip: IpAddr) -> bool {
        if !cfg.sessions_enabled || !acc.has_session || cfg.session_ttl_secs == 0 {
            return false;
        }
        let canon_ip = ip.to_canonical();
        let ip_matches = acc.login_ip.as_deref().is_some_and(|stored| {
            stored
                .parse::<IpAddr>()
                .map(|p| p.to_canonical() == canon_ip)
                .unwrap_or_else(|_| stored == canon_ip.to_string())
        });
        let ttl_ms = (cfg.session_ttl_secs as i64).saturating_mul(1000);
        let now = now_millis();
        ip_matches && acc.login_date.is_some_and(|t| now.saturating_sub(t) <= ttl_ms)
    }

    /// Finalize a verified Mojang premium login (after RSA/AES + `hasJoined` succeeded!).
    /// Handles `nameChangeCheck` atomic rename + `autoRegister` / `auto-register-unknown`!
    pub async fn complete_premium_login(
        &self,
        username: &str,
        mojang_uuid: Uuid,
        ip: IpAddr,
        pending_rename_from: Option<&str>,
    ) -> Result<AuthAccount> {
        let cfg = self.cfg.read().clone();
        let ip = ip.to_canonical();
        let ip_str = ip.to_string();
        let now = now_millis();
        self.mojang.insert_verified(username, mojang_uuid);

        if let Some(old_lower) = pending_rename_from {
            tracing::info!(
                old = %old_lower,
                new = %username,
                uuid = %mojang_uuid,
                "FastLogin nameChangeCheck: migrating renamed premium account"
            );
            self.store
                .rename_account(old_lower, username, mojang_uuid, &ip_str)
                .await?;
        }

        // Generate a strong random AuthMe hash for `authme_fastlogin` compatibility
        let schema = self.resolved_schema();
        let random_pw = generate_random_password();
        let random_hash =
            Self::hash_password_async(random_pw, cfg.write_hash, schema, cfg.bcrypt_cost).await?;

        self.store
            .upsert_premium(username, mojang_uuid, &ip_str, now, &random_hash, false)
            .await?;

        let effective_uuid = if cfg.premium_uuid {
            mojang_uuid
        } else {
            offline_uuid(username)
        };

        Ok(AuthAccount {
            nickname: username.to_owned(),
            lowercase_nickname: username.to_ascii_lowercase(),
            hash: String::new(),
            is_premium: true,
            uuid: effective_uuid,
            premium_uuid: Some(mojang_uuid),
            floodgate: false,
            reg_ip: ip_str.clone(),
            reg_date: now,
            login_ip: Some(ip_str),
            login_date: Some(now),
            has_session: true,
            is_logged: true,
            totp_secret: None,
            email: None,
            source_schema: schema,
        })
    }

    /// Validate password complexity against AuthMe security policies.
    pub fn validate_password(&self, username: &str, password: &str) -> Result<()> {
        let cfg = self.cfg.read();
        if password.len() < cfg.min_password_len {
            return Err(anyhow!(
                "La contraseña debe tener al menos {} caracteres. (Min {} chars.)",
                cfg.min_password_len,
                cfg.min_password_len
            ));
        }
        if password.len() > cfg.max_password_len {
            return Err(anyhow!(
                "La contraseña no puede superar {} caracteres. (Max {} chars.)",
                cfg.max_password_len,
                cfg.max_password_len
            ));
        }
        if password.eq_ignore_ascii_case(username) {
            return Err(anyhow!(
                "La contraseña no puede ser igual a tu nombre de usuario."
            ));
        }
        let lower_pw = password.to_ascii_lowercase();
        if cfg
            .unsafe_passwords
            .iter()
            .any(|bad| bad.eq_ignore_ascii_case(&lower_pw))
        {
            return Err(anyhow!(
                "Esa contraseña es demasiado insegura. Elige otra. (Password too weak.)"
            ));
        }
        Ok(())
    }

    /// Register a new cracked account (enforces `registration-enabled` & `maxRegPerIp` unless `bypass_ip_limit` is true).
    pub async fn register_cracked(
        &self,
        username: &str,
        password: &str,
        ip: IpAddr,
        bypass_ip_limit: bool,
    ) -> Result<AuthAccount> {
        let cfg = self.cfg.read().clone();
        if !bypass_ip_limit && !cfg.registration_enabled {
            return Err(anyhow!("{}", cfg.kick_non_registered_message));
        }
        self.validate_password(username, password)?;
        if self.store.get_by_name(username).await?.is_some() {
            return Err(anyhow!("Esta cuenta ya está registrada. Usa /login <contraseña>."));
        }
        let ip = ip.to_canonical();
        let ip_str = ip.to_string();
        if !bypass_ip_limit && cfg.max_reg_per_ip > 0 {
            let count = self.store.count_registrations_by_ip(&ip_str).await?;
            if count >= cfg.max_reg_per_ip {
                return Err(anyhow!(
                    "Has excedido el máximo de registros por IP ({}). (Max registrations per IP reached.)",
                    cfg.max_reg_per_ip
                ));
            }
        }
        let schema = self.resolved_schema();
        let hash = Self::hash_password_async(
            password.to_owned(),
            cfg.write_hash,
            schema,
            cfg.bcrypt_cost,
        )
        .await?;
        let now = now_millis();
        let acc = AuthAccount {
            nickname: username.to_owned(),
            lowercase_nickname: username.to_ascii_lowercase(),
            hash,
            is_premium: false,
            uuid: offline_uuid(username),
            premium_uuid: None,
            floodgate: false,
            reg_ip: ip_str.clone(),
            reg_date: now,
            login_ip: Some(ip_str),
            login_date: Some(now),
            has_session: true,
            is_logged: true,
            totp_secret: None,
            email: None,
            source_schema: schema,
        };
        self.store.create_cracked(&acc).await?;
        self.clear_auth_failures(ip);
        Ok(acc)
    }

    /// Verify a cracked player's password (supports ALL hash formats + optional rehash-on-login + TOTP gate!).
    pub async fn verify_password_login(
        &self,
        username: &str,
        password: &str,
        ip: IpAddr,
    ) -> Result<PasswordLoginOutcome> {
        let cfg = self.cfg.read().clone();
        let Some(mut acc) = self.store.get_by_name(username).await? else {
            return Ok(PasswordLoginOutcome::InvalidPassword);
        };
        if acc.is_premium && cfg.auto_login_premium {
            return Ok(PasswordLoginOutcome::InvalidPassword);
        }
        let ip = ip.to_canonical();
        if !Self::verify_password_async(password.to_owned(), acc.hash.clone()).await {
            return Ok(PasswordLoginOutcome::InvalidPassword);
        }

        // Optional transparent hash migration (e.g. AuthMe `$SHA$` -> BCrypt in LimboAuth mode)
        let schema = self.resolved_schema();
        if cfg.rehash_on_login
            && !hash_matches_target(&acc.hash, cfg.write_hash, schema)
            && let Ok(upgraded) = Self::hash_password_async(
                password.to_owned(),
                cfg.write_hash,
                schema,
                cfg.bcrypt_cost,
            )
            .await
        {
            let _ = self
                .store
                .update_password(&acc.lowercase_nickname, &upgraded)
                .await;
            acc.hash = upgraded;
        }

        // If 2FA TOTP is configured, hold player in Limbo until `/2fa <code>` passes!
        if acc.has_totp() {
            return Ok(PasswordLoginOutcome::NeedsTotp(acc));
        }

        let ip_str = ip.to_string();
        let now = now_millis();
        self.store
            .update_login_session(&acc.lowercase_nickname, Some(&ip_str), Some(now), true, true)
            .await?;
        self.clear_auth_failures(ip);
        acc.login_ip = Some(ip_str);
        acc.login_date = Some(now);
        acc.is_logged = true;
        acc.has_session = true;
        Ok(PasswordLoginOutcome::Authenticated(acc))
    }

    /// Verify second-factor TOTP code in Auth Limbo after password matched (single-use per 30s step).
    pub async fn verify_totp_login(
        &self,
        mut acc: AuthAccount,
        code: &str,
        ip: IpAddr,
    ) -> Result<Option<AuthAccount>> {
        let ip = ip.to_canonical();
        let Some(ref secret) = acc.totp_secret else {
            return Ok(Some(acc));
        };
        if !self.verify_totp_no_replay(&acc.lowercase_nickname, secret, code) {
            return Ok(None);
        }
        let ip_str = ip.to_string();
        let now = now_millis();
        self.store
            .update_login_session(&acc.lowercase_nickname, Some(&ip_str), Some(now), true, true)
            .await?;
        self.clear_auth_failures(ip);
        acc.login_ip = Some(ip_str);
        acc.login_date = Some(now);
        acc.is_logged = true;
        acc.has_session = true;
        Ok(Some(acc))
    }

    /// Update AuthMe `isLogged = 0` on disconnect (preserves `hasSession = 1` for IP session resume!).
    pub async fn on_player_disconnect(&self, username: &str, ip: IpAddr) {
        if self.cfg.read().mode == AuthMode::Disabled {
            return;
        }
        let ip = ip.to_canonical();
        if let Ok(Some(acc)) = self.store.get_by_name(username).await {
            let ip_s = ip.to_string();
            let _ = self
                .store
                .update_login_session(
                    &acc.lowercase_nickname,
                    acc.login_ip.as_deref().or(Some(&ip_s)),
                    acc.login_date,
                    false,
                    acc.has_session,
                )
                .await;
        }
    }

    /// Change password for an authenticated player.
    pub async fn change_password(
        &self,
        username: &str,
        old_pw: &str,
        new_pw: &str,
    ) -> Result<()> {
        let cfg = self.cfg.read().clone();
        self.validate_password(username, new_pw)?;
        let Some(acc) = self.store.get_by_name(username).await? else {
            return Err(anyhow!("Cuenta no encontrada."));
        };
        if acc.is_premium && cfg.auto_login_premium {
            return Err(anyhow!("Las cuentas premium no usan contraseña."));
        }
        if !Self::verify_password_async(old_pw.to_owned(), acc.hash.clone()).await {
            return Err(anyhow!("La contraseña actual es incorrecta."));
        }
        let schema = self.resolved_schema();
        let hash = Self::hash_password_async(
            new_pw.to_owned(),
            cfg.write_hash,
            schema,
            cfg.bcrypt_cost,
        )
        .await?;
        self.store
            .update_password(&acc.lowercase_nickname, &hash)
            .await
    }

    /// Invalidate a player's IP session (`/logout`).
    pub async fn logout(&self, username: &str) -> Result<()> {
        let lower = username.to_ascii_lowercase();
        self.store
            .update_login_session(&lower, None, None, false, false)
            .await
    }

    /// Self-unregister (`/unregister <password>`).
    pub async fn unregister_self(&self, username: &str, password: &str) -> Result<()> {
        if !self.cfg.read().allow_self_unregister {
            return Err(anyhow!("El comando /unregister está desactivado."));
        }
        let Some(acc) = self.store.get_by_name(username).await? else {
            return Err(anyhow!("Cuenta no encontrada."));
        };
        if !acc.is_premium
            && !Self::verify_password_async(password.to_owned(), acc.hash.clone()).await
        {
            return Err(anyhow!("Contraseña incorrecta."));
        }
        self.store.delete_account(&acc.lowercase_nickname).await?;
        Ok(())
    }

    /// Enable FastLogin premium mode (`/premium`).
    pub async fn handle_premium_command(&self, username: &str, ip: IpAddr) -> Result<AuthCmdResult> {
        let lower = username.to_ascii_lowercase();
        if self.cfg.read().premium_command_require_confirm {
            let mut pending = self.pending_premium_confirm.lock();
            let confirmed = pending
                .get(&lower)
                .is_some_and(|t| Instant::now().duration_since(*t) <= Duration::from_secs(60));
            if !confirmed {
                if pending.len() > 10_000 {
                    let now = Instant::now();
                    pending.retain(|_, &mut t| now.duration_since(t) <= Duration::from_secs(60));
                    if pending.len() > 10_000 {
                        pending.clear();
                    }
                }
                pending.insert(lower, Instant::now());
                return Ok(AuthCmdResult::Reply(vec![
                    "&e[北辰] &c¡ADVERTENCIA! &7Usa &e/premium &7solo si eres dueño de una cuenta oficial de Minecraft.".into(),
                    "&e[北辰] &7Escribe &e/premium &7de nuevo en los próximos &e60s &7para confirmar.".into(),
                ]));
            }
            pending.remove(&lower);
        }

        let mojang_uuid = match self.mojang.lookup_username(username).await {
            MojangLookup::Premium { uuid, .. } => uuid,
            MojangLookup::Cracked => {
                return Ok(AuthCmdResult::Reply(vec![
                    "&c[北辰] &7Tu nombre no corresponde a una cuenta Mojang premium.".into(),
                ]));
            }
            MojangLookup::RateLimited | MojangLookup::Error(_) => {
                return Ok(AuthCmdResult::Reply(vec![
                    "&c[北辰] &7No se pudo consultar Mojang ahora. Intenta de nuevo en unos segundos.".into(),
                ]));
            }
        };

        let ip_str = ip.to_string();
        self.store
            .set_premium_status(&lower, username, Some(mojang_uuid), &ip_str, None)
            .await?;
        Ok(AuthCmdResult::ReplyAndKick {
            messages: vec![
                "&a[北辰] &7Modo &aPREMIUM &7activado. Reconecta con tu launcher oficial.".into(),
            ],
            kick_reason: "&a&l北辰 &8» &aModo premium activado\n&7Reconecta con tu launcher oficial. / Reconnect with your official launcher.".into(),
        })
    }

    /// Switch back from premium to cracked (`/cracked [new_password]`).
    pub async fn handle_cracked_command(
        &self,
        username: &str,
        new_password: Option<&str>,
        ip: IpAddr,
    ) -> Result<AuthCmdResult> {
        let cfg = self.cfg.read().clone();
        let lower = username.to_ascii_lowercase();
        let Some(acc) = self.store.get_by_name(username).await? else {
            return Err(anyhow!("Cuenta no encontrada."));
        };
        if !acc.is_premium {
            return Ok(AuthCmdResult::Reply(vec![
                "&e[北辰] &7Tu cuenta ya está en modo &eno-premium &7(cracked).".into(),
            ]));
        }
        let pw_hash = if let Some(pw) = new_password {
            self.validate_password(username, pw)?;
            Some(
                Self::hash_password_async(
                    pw.to_owned(),
                    cfg.write_hash,
                    self.resolved_schema(),
                    cfg.bcrypt_cost,
                )
                .await?,
            )
        } else if acc.hash.is_empty() {
            return Err(anyhow!(
                "Debes indicar una nueva contraseña al cambiar a modo no-premium: /cracked <contraseña>"
            ));
        } else {
            None
        };
        self.store
            .set_premium_status(&lower, username, None, &ip.to_string(), pw_hash.as_deref())
            .await?;
        self.mojang.invalidate(username);
        Ok(AuthCmdResult::ReplyAndKick {
            messages: vec!["&a[北辰] &7Modo &eno-premium &7activado. Reconecta para iniciar sesión.".into()],
            kick_reason: "&e&l北辰 &8» &eModo no-premium activado\n&7Reconecta para iniciar sesión. / Please reconnect.".into(),
        })
    }

    /// Handle `/2fa <setup|confirm <code>|remove <code>>` for an authenticated player (or mandatory Limbo enrollment).
    pub async fn handle_totp_command(&self, username: &str, args: &[&str]) -> Result<Vec<String>> {
        let totp_issuer = self.cfg.read().totp_issuer.clone();
        let lower = username.to_ascii_lowercase();
        let sub = args.first().copied().unwrap_or("help").to_ascii_lowercase();
        match sub.as_str() {
            "setup" | "add" | "enable" => {
                if let Some(acc) = self.store.get_by_name(username).await?
                    && acc.has_totp()
                {
                    return Ok(vec![
                        "&e[北辰] &7Ya tienes &a2FA &7activado. Usa &e/2fa remove <código> &7primero.".into(),
                    ]);
                }
                let secret = totp::generate_secret();
                let uri = totp::otpauth_uri(&totp_issuer, username, &secret);
                {
                    let mut map = self.pending_totp_setup.lock();
                    if map.len() > 10_000 {
                        let now = Instant::now();
                        map.retain(|_, (_, ts)| now.duration_since(*ts) <= Duration::from_secs(300));
                        if map.len() > 10_000 {
                            map.clear();
                        }
                    }
                    map.insert(lower, (secret.clone(), Instant::now()));
                }
                Ok(vec![
                    format!("&6[北辰] &cClave secreta 2FA &8» &e{secret}"),
                    format!("&6[北辰] &cURI Authenticator &8» &7{uri}"),
                    "&6[北辰] &7Escanea o pega la clave en tu app y confirma con &e/2fa confirm <código 6 dígitos>&7.".into(),
                ])
            }
            "confirm" | "verify" => {
                if self.is_totp_cmd_rate_limited(&lower) {
                    return Ok(vec![
                        "&c[北辰] &7Demasiados intentos 2FA fallidos. Espera unos minutos antes de reintentar.".into(),
                    ]);
                }
                let Some(&code) = args.get(1) else {
                    return Ok(vec!["&cUso &8» &7&o/2fa confirm <código>".into()]);
                };
                let pending = {
                    let map = self.pending_totp_setup.lock();
                    map.get(&lower).cloned()
                };
                let Some((secret, ts)) = pending else {
                    return Ok(vec![
                        "&c[北辰] &7No hay configuración 2FA pendiente. Ejecuta &e/2fa setup &7primero.".into(),
                    ]);
                };
                if Instant::now().duration_since(ts) > Duration::from_secs(300) {
                    self.pending_totp_setup.lock().remove(&lower);
                    return Ok(vec!["&c[北辰] &7La solicitud 2FA expiró. Ejecuta &e/2fa setup &7de nuevo.".into()]);
                }
                if !self.verify_totp_no_replay(&lower, &secret, code) {
                    self.record_totp_cmd_failure(&lower);
                    return Ok(vec!["&c[北辰] &7Código 2FA inválido o ya utilizado. Intenta con el código actual de tu app.".into()]);
                }
                self.clear_totp_cmd_failures(&lower);
                self.store.update_totp(&lower, Some(&secret)).await?;
                self.pending_totp_setup.lock().remove(&lower);
                Ok(vec!["&a[北辰] &7¡Autenticación en dos pasos (&a2FA/TOTP&7) activada!".into()])
            }
            "remove" | "disable" => {
                if self.is_totp_cmd_rate_limited(&lower) {
                    return Ok(vec![
                        "&c[北辰] &7Demasiados intentos 2FA fallidos. Espera unos minutos antes de reintentar.".into(),
                    ]);
                }
                let Some(&code) = args.get(1) else {
                    return Ok(vec!["&cUso &8» &7&o/2fa remove <código> [contraseña]".into()]);
                };
                let Some(acc) = self.store.get_by_name(username).await? else {
                    return Ok(vec!["&c[北辰] &7Cuenta no encontrada.".into()]);
                };
                let Some(ref secret) = acc.totp_secret else {
                    return Ok(vec!["&e[北辰] &7No tienes 2FA activado.".into()]);
                };
                if !acc.is_premium {
                    let Some(&pw) = args.get(2) else {
                        return Ok(vec![
                            "&cUso &8» &7&o/2fa remove <código> <contraseña actual>".into(),
                        ]);
                    };
                    if !Self::verify_password_async(pw.to_owned(), acc.hash.clone()).await {
                        self.record_totp_cmd_failure(&lower);
                        return Ok(vec!["&c[北辰] &7Contraseña actual incorrecta.".into()]);
                    }
                }
                if !self.verify_totp_no_replay(&lower, secret, code) {
                    self.record_totp_cmd_failure(&lower);
                    return Ok(vec!["&c[北辰] &7Código 2FA incorrecto o ya utilizado.".into()]);
                }
                self.clear_totp_cmd_failures(&lower);
                self.store.update_totp(&lower, None).await?;
                Ok(vec!["&a[北辰] &72FA/TOTP desactivado correctamente.".into()])
            }
            _ => Ok(vec![
                "&cUso &8» &7&o/2fa <setup | confirm <código> | remove <código>>".into(),
            ]),
        }
    }

    /// Handle `/email <show|add <email> <confirm>>`.
    pub async fn handle_email_command(&self, username: &str, args: &[&str]) -> Result<Vec<String>> {
        let lower = username.to_ascii_lowercase();
        let sub = args.first().copied().unwrap_or("show").to_ascii_lowercase();
        match sub.as_str() {
            "show" => {
                let email = self
                    .store
                    .get_by_name(username)
                    .await?
                    .and_then(|a| a.email)
                    .unwrap_or_else(|| "ninguno".to_owned());
                Ok(vec![format!("&6[北辰] &cCorreo registrado &8» &e{email}")])
            }
            "add" | "set" => {
                if args.len() < 3 || args[1] != args[2] {
                    return Ok(vec!["&cUso &8» &7&o/email add <correo> <correo>".into()]);
                }
                let email = args[1];
                if !email.contains('@') || !email.contains('.') || email.len() > 250 {
                    return Ok(vec!["&c[北辰] &7Dirección de correo inválida.".into()]);
                }
                self.store.update_email(&lower, Some(email)).await?;
                Ok(vec![format!("&a[北辰] &7Correo actualizado a &e{email}&7.")])
            }
            _ => Ok(vec!["&cUso &8» &7&o/email <show | add <correo> <correo>>".into()]),
        }
    }

    /// Handle admin commands (`/beichenauth`, `/authme`, `/limboauth`, `/fastlogin`).
    pub async fn handle_admin_command(&self, args: &[&str], admin_ip: IpAddr) -> Result<AuthCmdResult> {
        let cfg = self.cfg.read().clone();
        let sub = args.first().copied().unwrap_or("help").to_ascii_lowercase();
        match sub.as_str() {
            "register" | "reg" => {
                if args.len() < 3 {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth register <jugador> <contraseña>".into(),
                    ]));
                }
                match self.register_cracked(args[1], args[2], admin_ip, true).await {
                    Ok(acc) => Ok(AuthCmdResult::Reply(vec![format!(
                        "&a[北辰] &7Cuenta &e{} &7registrada &8(&7UUID &f{}&8, &7schema &e{:?}&8).",
                        acc.nickname, acc.uuid, acc.source_schema
                    )])),
                    Err(e) => Ok(AuthCmdResult::Reply(vec![format!("&c[北辰] &7Error &8» &c{e}")])),
                }
            }
            "password" | "changepassword" | "cpw" => {
                if args.len() < 3 {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth password <jugador> <nueva_contraseña>".into(),
                    ]));
                }
                let target = args[1];
                self.validate_password(target, args[2])?;
                let hash = Self::hash_password_async(
                    args[2].to_owned(),
                    cfg.write_hash,
                    self.resolved_schema(),
                    cfg.bcrypt_cost,
                )
                .await?;
                self.store
                    .update_password(&target.to_ascii_lowercase(), &hash)
                    .await?;
                Ok(AuthCmdResult::Reply(vec![format!(
                    "&a[北辰] &7Contraseña actualizada para &e{target}&7."
                )]))
            }
            "unregister" | "unreg" | "delete" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth unregister <jugador>".into(),
                    ]));
                };
                let deleted = self.store.delete_account(&target.to_ascii_lowercase()).await?;
                Ok(AuthCmdResult::Reply(vec![if deleted {
                    format!("&a[北辰] &7Cuenta &e{target} &7eliminada.")
                } else {
                    format!("&c[北辰] &7Cuenta &e{target} &7no encontrada.")
                }]))
            }
            "premium" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth premium <jugador>".into(),
                    ]));
                };
                let Some(uuid) = self.lookup_mojang_premium_uuid(target).await else {
                    return Ok(AuthCmdResult::Reply(vec![format!(
                        "&c[北辰] &e{target} &7no existe como cuenta Mojang premium."
                    )]));
                };
                self.store
                    .set_premium_status(
                        &target.to_ascii_lowercase(),
                        target,
                        Some(uuid),
                        &admin_ip.to_string(),
                        None,
                    )
                    .await?;
                Ok(AuthCmdResult::Reply(vec![format!(
                    "&a[北辰] &e{target} &7marcado como &aPREMIUM &8(&7UUID &f{uuid}&8)."
                )]))
            }
            "cracked" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth cracked <jugador> [contraseña]".into(),
                    ]));
                };
                let hash = if let Some(&pw) = args.get(2) {
                    Some(
                        Self::hash_password_async(
                            pw.to_owned(),
                            cfg.write_hash,
                            self.resolved_schema(),
                            cfg.bcrypt_cost,
                        )
                        .await?,
                    )
                } else {
                    None
                };
                self.store
                    .set_premium_status(
                        &target.to_ascii_lowercase(),
                        target,
                        None,
                        &admin_ip.to_string(),
                        hash.as_deref(),
                    )
                    .await?;
                self.mojang.invalidate(target);
                Ok(AuthCmdResult::Reply(vec![format!(
                    "&a[北辰] &e{target} &7marcado como &eNO-PREMIUM &7(cracked)."
                )]))
            }
            "removetotp" | "cleartotp" | "unset2fa" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth removetotp <jugador>".into(),
                    ]));
                };
                self.store
                    .update_totp(&target.to_ascii_lowercase(), None)
                    .await?;
                Ok(AuthCmdResult::Reply(vec![format!(
                    "&a[北辰] &72FA/TOTP eliminado para &e{target}&7."
                )]))
            }
            "forcelogin" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth forcelogin <jugador>".into(),
                    ]));
                };
                Ok(AuthCmdResult::ForceLoginTarget {
                    target: target.to_owned(),
                    messages: vec![format!("&6[北辰] &7Enviando forcelogin a &e{target}&7.")],
                })
            }
            "unblock" | "clearbruteforce" => {
                let Some(&raw_ip) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth unblock <ip>".into(),
                    ]));
                };
                let Ok(ip) = raw_ip.parse::<IpAddr>().map(|a| a.to_canonical()) else {
                    return Ok(AuthCmdResult::Reply(vec![format!(
                        "&c[北辰] &7IP inválida &8» &e{raw_ip}"
                    )]));
                };
                let cleared = self.unblock_bruteforce_ip(ip);
                Ok(AuthCmdResult::Reply(vec![if cleared {
                    format!("&a[北辰] &7Bloqueo brute-force eliminado para &e{ip}&7.")
                } else {
                    format!("&e[北辰] &e{ip} &7no tenía un bloqueo brute-force activo.")
                }]))
            }
            "accounts" | "alts" => {
                let Some(&query) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&cUso &8» &7&o/beichenauth accounts <jugador|ip>".into(),
                    ]));
                };
                let target_ip = if query.parse::<IpAddr>().is_ok() {
                    query.to_owned()
                } else {
                    match self.store.get_by_name(query).await? {
                        Some(acc) => acc
                            .login_ip
                            .filter(|s| !s.is_empty())
                            .unwrap_or(acc.reg_ip),
                        None => {
                            return Ok(AuthCmdResult::Reply(vec![format!(
                                "&c[北辰] &7Jugador &e{query} &7no encontrado."
                            )]));
                        }
                    }
                };
                if target_ip.is_empty() {
                    return Ok(AuthCmdResult::Reply(vec![
                        "&c[北辰] &7No hay IP registrada para esa cuenta.".into(),
                    ]));
                }
                let list = self.store.list_accounts_by_ip(&target_ip).await?;
                Ok(AuthCmdResult::Reply(vec![format!(
                    "&6[北辰] &cCuentas en IP &8(&e{}&8) &8» &f{}",
                    list.len(),
                    if list.is_empty() {
                        "&7ninguna".into()
                    } else {
                        list.join("&7, &f")
                    }
                )]))
            }
            "info" | "status" => {
                let Some(&target) = args.get(1) else {
                    return Ok(AuthCmdResult::Reply(vec![format!(
                        "&6[北辰] &cAuth &8» &7mode=&e{:?} &8| &7schema=&e{:?} &8| &7ready={} &8| &7hash=&e{:?} &8| &7reg={} &8| &7kick_unreg={}",
                        cfg.mode,
                        self.resolved_schema(),
                        if self.is_ready() { "&atrue" } else { "&cfalse" },
                        crate::hash::resolve_write_hash(cfg.write_hash, self.resolved_schema()),
                        if cfg.registration_enabled { "&atrue" } else { "&cfalse" },
                        if cfg.kick_non_registered { "&etrue" } else { "&7false" },
                    )]));
                };
                match self.store.get_by_name(target).await? {
                    Some(acc) => Ok(AuthCmdResult::Reply(vec![
                        format!(
                            "&7Consultando cuenta &e&o{} &8(&7schema &e{:?}&8)",
                            acc.nickname, acc.source_schema,
                        ),
                        format!(
                            "&cTipo &8» {} &8| &cUUID &8» &7{}",
                            if acc.is_premium { "&aPREMIUM" } else { "&eNO-PREMIUM" },
                            acc.uuid,
                        ),
                        format!(
                            "&c2FA &8» {} &8| &cSesión &8» {} &8| &cCorreo &8» &7{}",
                            if acc.has_totp() { "&aON" } else { "&7OFF" },
                            if acc.has_session { "&aactiva" } else { "&7ninguna" },
                            acc.email.as_deref().unwrap_or("ninguno"),
                        ),
                        format!(
                            "&cRegistro &8» &7{} &8| &cÚltimo login &8» &7{:?}",
                            acc.reg_date, acc.login_date,
                        ),
                    ])),
                    None => Ok(AuthCmdResult::Reply(vec![format!(
                        "&c[北辰] &7Cuenta &e{target} &7no encontrada."
                    )])),
                }
            }
            _ => Ok(AuthCmdResult::Reply(vec![
                "&cUso &8» &7&o/beichenauth <register|password|unregister|premium|cracked|removetotp|forcelogin|unblock|accounts|info> ...".into(),
            ])),
        }
    }
}
