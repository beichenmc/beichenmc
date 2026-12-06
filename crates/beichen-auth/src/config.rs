//! Configuration for `beichen-auth` (3-in-1 FastLogin + LimboAuth + AuthMe).
//!
//! Backward-compatible with existing `[auth]` sections in `beichenmc-proxy.toml`,
//! while exposing every production AuthMe, FastLogin, and LimboAuth knob.

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// High-level authentication mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// Disabled: obey top-level proxy `online-mode` (Velocity default).
    Disabled,
    /// Hybrid (FastLogin + LimboAuth + AuthMe): auto-detect/enforce Mojang premium
    /// accounts with zero password prompt and Mojang UUID, park cracked players in Auth Limbo.
    Hybrid,
    /// Offline auth only: every Java player registers/logs in via Auth Limbo (no Mojang online checks).
    Offline,
}

/// Which existing database schema `beichen-auth` reads and writes natively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthSchema {
    /// Auto-detect existing tables at startup (`authme`+`premium` -> `AuthmeFastlogin`,
    /// `AUTH` -> `Limboauth`, `authme` -> `Authme`, `premium` -> `Fastlogin`, `nlogin` -> `Nlogin`,
    /// otherwise `Limboauth` for SQLite/fresh DBs).
    Auto,
    /// Combined AuthMe (`authme`) + FastLogin (`premium`) schema (`authme_db`).
    #[serde(alias = "authme-fastlogin", alias = "authme_and_fastlogin")]
    AuthmeFastlogin,
    /// Standalone AuthMeReloaded (`authme` table only).
    Authme,
    /// LimboAuth / VeloAuth (`AUTH` table, e.g. `limboauth.AUTH` & `veloauth.AUTH`).
    #[serde(alias = "veloauth", alias = "limbo-auth")]
    Limboauth,
    /// Standalone FastLogin (`premium` table only — pairs with external auth or premium-only).
    Fastlogin,
    /// nLogin (`nlogin` table).
    Nlogin,
}

/// Password hashing algorithm used when writing new passwords or changing passwords.
/// (Verification ALWAYS auto-detects ALL supported formats regardless of this setting!)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteHashKind {
    /// Pick the native hash of the active DB schema so Java plugins sharing the same DB
    /// continue verifying newly-written passwords live:
    /// - `AuthmeFastlogin` / `Authme` -> `AuthmeSha256` (`$SHA$<salt>$<hex>`)
    /// - `Limboauth` / `Nlogin` -> `Bcrypt` (`$2a$10$...`)
    /// - `Memory` -> `Argon2id`
    Auto,
    /// AuthMeReloaded default: `$SHA$<16-hex-salt>$<sha256(sha256(pw)+salt)>`.
    #[serde(alias = "authme", alias = "sha256")]
    AuthmeSha256,
    /// BCrypt (`$2a$10$...`) — LimboAuth / VeloAuth / AuthMe BCrypt compatible.
    Bcrypt,
    /// Argon2id (`$argon2id$...`) — modern PHC memory-hard default.
    Argon2id,
    /// PBKDF2-HMAC-SHA256 (`pbkdf2_sha256$10000$<salt>$<b64>`).
    Pbkdf2Sha256,
}

/// Floodgate / Bedrock auto-login policy (mirrors FastLogin + LimboAuth).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloodgatePolicy {
    /// Bedrock players require normal `/register` + `/login` in Auth Limbo.
    RequireAuth,
    /// Bedrock players authenticated by Floodgate skip Auth Limbo automatically.
    AutoLogin,
    /// Auto-login Bedrock players only when their name does not conflict with a Mojang premium account.
    NoConflict,
}

/// Bossbar color for the Auth Limbo countdown bar (mirrors LimboAuth `bossbar-color`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LimboBossBarColor {
    Pink = 0,
    Blue = 1,
    Red = 2,
    Green = 3,
    Yellow = 4,
    Purple = 5,
    White = 6,
}

/// Bossbar segmentation style for the Auth Limbo countdown bar (mirrors LimboAuth `bossbar-overlay`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimboBossBarOverlay {
    #[serde(alias = "PROGRESS")]
    Progress = 0,
    #[serde(alias = "notched_6", alias = "notched-6", alias = "NOTCHED_6")]
    Notched6 = 1,
    #[serde(alias = "notched_10", alias = "notched-10", alias = "NOTCHED_10")]
    Notched10 = 2,
    #[serde(alias = "notched_12", alias = "notched-12", alias = "NOTCHED_12")]
    Notched12 = 3,
    #[serde(alias = "notched_20", alias = "notched-20", alias = "NOTCHED_20")]
    Notched20 = 4,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct AuthConfig {
    pub mode: AuthMode,

    /// Primary database URL:
    /// - `"memory"` (in-memory, ephemeral)
    /// - `"sqlite:path/to/auth.db"` (bundled SQLite)
    /// - `"mysql://user:pass@host:3306/authme_db"` (MariaDB / MySQL / Galera)
    pub database: String,

    /// Optional second database URL for FastLogin's `premium` table when it lives in a
    /// different database than AuthMe (`authme`). When `None`, uses `database`.
    pub fastlogin_database: Option<String>,

    /// Database schema adapter (default `"auto"` detects existing prod tables automatically!).
    pub schema: AuthSchema,

    /// Create missing tables automatically (safe `CREATE TABLE IF NOT EXISTS`).
    /// Recommended `false` when pointing directly at an existing prod MySQL/MariaDB database,
    /// and `true` for fresh SQLite / staging setups. Default: `auto` behavior is `true` for
    /// SQLite, `false` for MySQL unless explicitly set.
    pub auto_create_tables: Option<bool>,

    /// Customizable table names for existing databases.
    pub authme_table: String,
    pub fastlogin_table: String,
    pub limboauth_table: String,
    pub nlogin_table: String,

    /// Hash algorithm for newly written passwords (verification always accepts ALL algorithms).
    pub write_hash: WriteHashKind,
    /// BCrypt cost factor (default 10, matching AuthMe/LimboAuth).
    pub bcrypt_cost: u32,
    /// Re-hash legacy passwords to `write_hash` after a successful login (LimboAuth `migration-hash` style).
    /// Keep `false` when sharing `authme_db` live with Java AuthMe!
    pub rehash_on_login: bool,

    // --- FastLogin settings ---
    /// Automatically detect unknown Mojang premium players on join (`FastLogin.autoRegister`).
    #[serde(alias = "auto-register-premium")]
    pub auto_detect_mojang_premium: bool,
    /// Auto-register premium players found in FastLogin `premium` even if missing in `authme` (`auto-register-unknown`).
    pub auto_register_unknown: bool,
    /// Auto-login verified Mojang premium players without prompting for a password (`FastLogin.autoLogin`).
    /// Set `false` to require Mojang + AuthMe password as 2FA!
    pub auto_login_premium: bool,
    /// Forward the Mojang UUID to backends for premium players (`FastLogin.premiumUuid` / `LimboAuth.save-uuid`).
    pub premium_uuid: bool,
    /// Detect Mojang username changes by UUID lookup and migrate account name automatically (`FastLogin.nameChangeCheck`).
    pub name_change_check: bool,
    /// If a cracked client fails Mojang encryption on an auto-detected name, allow cracked fallback on next join (`secondAttemptCracked`).
    pub second_attempt_cracked: bool,
    /// Refuse new cracked players while allowing existing cracked + premium accounts (`FastLogin.switchMode`).
    pub switch_mode: bool,
    /// Show warning requiring a second `/premium` to confirm (`FastLogin.premium-warning`).
    pub premium_command_require_confirm: bool,
    /// Fail-closed when Mojang API is rate-limited (`429`) or unreachable for unknown players
    /// (prevents a premium player from accidentally falling through to cracked!).
    pub fail_closed_on_mojang_error: bool,
    /// Mojang API lookup rate limit per 10-minute window (FastLogin default: 600).
    pub mojang_request_limit_per_10m: u32,
    /// Positive Mojang profile cache TTL in seconds.
    pub mojang_cache_ttl_secs: u64,
    /// Negative (cracked/404) Mojang profile cache TTL in seconds.
    pub mojang_negative_cache_ttl_secs: u64,
    /// Mojang sessionserver `hasJoined` endpoint.
    pub mojang_session_url: String,
    /// Mojang profile lookup endpoint (`<url>/<username>`).
    pub mojang_profile_url: String,
    /// Optional fallback Mojang profile endpoint (e.g. `api.minecraftservices.com`).
    pub mojang_fallback_profile_url: Option<String>,

    // --- AuthMe + LimboAuth session & security settings ---
    /// Enable IP-bound auto-login sessions (AuthMe `sessions.enabled` / LimboAuth `purge-cache-millis`).
    pub sessions_enabled: bool,
    /// Session validity window in seconds (default 3600 = 1h like LimboAuth; AuthMe prod uses 600 = 10m).
    pub session_ttl_secs: u64,
    /// Auth Limbo timeout in seconds before disconnecting unauthenticated players.
    pub auth_timeout_secs: u64,
    /// Reminder interval in seconds inside Auth Limbo (`AuthMe.messageInterval`).
    pub reminder_interval_secs: u64,
    /// Maximum wrong password attempts before kick (set `1` + `kick_on_wrong_password = true` for AuthMe behavior).
    pub max_login_attempts: u32,
    /// Kick immediately on wrong password (AuthMe `kickOnWrongPassword`).
    pub kick_on_wrong_password: bool,
    /// Prevent a second connection from kicking an already-online player (`AuthMe.ForceSingleSession` + FastLogin `STILL_ONLINE` guard).
    pub force_single_session: bool,
    /// Reject logins whose username casing differs from the registered `realname` (`AuthMe.preventOtherCase`).
    pub prevent_other_case: bool,
    /// Maximum accounts registered from the same IP (`0` = unlimited; AuthMe prod = 5, staging LimboAuth = 50).
    pub max_reg_per_ip: usize,
    /// Maximum simultaneous logged-in players from the same IP (`0` = unlimited).
    pub max_login_per_ip: usize,
    /// Minimum & maximum nickname length (AuthMe: 3..=16).
    pub min_nickname_len: usize,
    pub max_nickname_len: usize,
    /// Minimum & maximum password length (AuthMe: 5..=30).
    pub min_password_len: usize,
    pub max_password_len: usize,
    /// Require password confirmation `/register <pw> <pw>` (AuthMe `secondArg: CONFIRMATION`).
    pub register_require_confirm: bool,
    /// Reject weak/unsafe passwords (AuthMe `unsafePasswords`).
    pub unsafe_passwords: Vec<String>,
    /// Delay in milliseconds after joining Auth Limbo before accepting `/login` or `/register`
    /// (AuthMe `denyCommandsBeforeMilliseconds`; 0 = disabled).
    pub quick_commands_delay_ms: u64,
    /// Allow players to run `/unregister <password>` themselves.
    pub allow_self_unregister: bool,
    /// Issuer label displayed in TOTP authenticator apps (`otpauth://totp/<issuer>:<player>`).
    pub totp_issuer: String,

    // --- Floodgate / Bedrock ---
    pub floodgate_policy: FloodgatePolicy,
    /// Username prefix used by Floodgate (e.g. `"B_"` or `"."`).
    pub floodgate_prefix: String,
    /// Allowlist of usernames allowed to bypass registration/login restrictions (`AuthMe.UnrestrictedName`).
    pub unrestricted_names: Vec<String>,

    // --- Welcome messages (AuthMe `welcome.txt` parity) ---
    /// Inline welcome message lines sent right after the player joins their initial backend
    /// (supports `&`/`§` legacy color codes, MiniMessage tags, and AuthMe placeholders:
    /// `{PLAYER}`, `{DISPLAYNAME}`, `{ONLINE}`, `{MAXPLAYERS}`, `{SERVER}`, `{IP}`, `{VERSION}`, `{NEWLINE}`).
    pub welcome_messages: Vec<String>,
    /// Optional path to an AuthMe-style `welcome.txt` file (resolved relative to config dir).
    /// Loaded on startup and refreshed on `SIGHUP` / `/velocity reload`. When set and readable,
    /// overrides `welcome-messages`.
    pub welcome_file: Option<String>,
    /// Broadcast welcome lines to all online players instead of only the joining player
    /// (AuthMe `broadcastWelcomeMessage`).
    pub broadcast_welcome_message: bool,
    /// Delay in milliseconds after backend `Login` before delivering welcome lines
    /// (e.g. `250` so welcome lines appear cleanly below backend join messages). `0` = immediate.
    pub welcome_delay_ms: u64,

    // --- Alt-account staff alert (`AuthMe.displayOtherAccounts`) ---
    /// Notify online staff on join when a player's IP matches multiple accounts in the auth DB.
    pub display_other_accounts: bool,
    /// Minimum total accounts sharing an IP before staff are notified (default `2` = player + >=1 alt).
    pub display_other_accounts_threshold: usize,

    // --- Brute-force IP tempban (`AuthMe.Security.tempban` + `LimboAuth.bruteforce-max-attempts`) ---
    /// Maximum failed `/login` or `/2fa` attempts from one IP within `bruteforce-window-secs`
    /// before auto-blocking the IP (`0` = disabled, default `10`).
    pub bruteforce_max_attempts: u32,
    /// Rolling window in seconds for counting brute-force failures per IP (default `600` = 10 min).
    pub bruteforce_window_secs: u64,
    /// Duration in seconds of the automatic IP tempban/cooldown (default `900` = 15 min).
    pub bruteforce_tempban_secs: u64,
    /// When `true` and `beichen-bans` is enabled, also persist the brute-force block as a real
    /// `TempIpBan` in `Punishments` so it survives restarts and appears in `/check` & `/banlist`.
    pub bruteforce_persist_to_bans: bool,

    // --- Staff IP lock (`AuthMe.AllowRestrictedUser`) & mandatory staff 2FA ---
    /// Enforce `restricted-users` IP/CIDR allowlists on matching usernames (case-insensitive).
    pub allow_restricted_users: bool,
    /// Map of `username -> ["ip", "cidr/prefix", ...]` allowed to authenticate as that account.
    pub restricted_users: BTreeMap<String, Vec<String>>,
    /// Optional LuckPerms permission node requiring TOTP 2FA (e.g. `"beichen.auth.require_totp"`).
    /// Players holding this permission without TOTP configured must complete `/2fa setup` + `/2fa confirm`
    /// inside Auth Limbo before reaching any backend.
    pub require_totp_for_permission: Option<String>,
    /// Also enforce `require-totp-for-permission` on verified Mojang premium accounts (default `false`).
    pub require_totp_for_premium: bool,

    // --- Registration lock / maintenance (`AuthMe.registration.enabled` + `kickNonRegistered`) ---
    /// Allow new accounts to register (set `false` to freeze new signups while existing players log in).
    pub registration_enabled: bool,
    /// Immediately kick unregistered/unknown players at Login phase (maintenance / closed event mode).
    pub kick_non_registered: bool,
    /// Disconnect reason shown when `kick-non-registered = true` or `registration-enabled = false`.
    pub kick_non_registered_message: String,

    // --- Auth Limbo UX (`LimboAuth.enable-bossbar` + `AuthMe.applyBlindEffect`) ---
    /// Display a ticking countdown bossbar inside Auth Limbo showing remaining seconds.
    pub limbo_bossbar_enabled: bool,
    /// Bossbar color (`pink` | `blue` | `red` | `green` | `yellow` | `purple` | `white`).
    pub limbo_bossbar_color: LimboBossBarColor,
    /// Bossbar overlay (`progress` | `notched_6` | `notched_10` | `notched_12` | `notched_20`).
    pub limbo_bossbar_overlay: LimboBossBarOverlay,
    /// Apply infinite Blindness effect while unauthenticated in Auth Limbo (cleared automatically on join).
    pub limbo_blindness: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            mode: AuthMode::Disabled,
            database: "memory".to_owned(),
            fastlogin_database: None,
            schema: AuthSchema::Auto,
            auto_create_tables: None,
            authme_table: "authme".to_owned(),
            fastlogin_table: "premium".to_owned(),
            limboauth_table: "AUTH".to_owned(),
            nlogin_table: "nlogin".to_owned(),
            write_hash: WriteHashKind::Auto,
            bcrypt_cost: 10,
            rehash_on_login: false,

            auto_detect_mojang_premium: true,
            auto_register_unknown: true,
            auto_login_premium: true,
            premium_uuid: true,
            name_change_check: true,
            second_attempt_cracked: false,
            switch_mode: false,
            premium_command_require_confirm: false,
            fail_closed_on_mojang_error: true,
            mojang_request_limit_per_10m: 600,
            mojang_cache_ttl_secs: 600,
            mojang_negative_cache_ttl_secs: 300,
            mojang_session_url: "https://sessionserver.mojang.com/session/minecraft/hasJoined"
                .to_owned(),
            mojang_profile_url: "https://api.mojang.com/users/profiles/minecraft".to_owned(),
            mojang_fallback_profile_url: Some(
                "https://api.minecraftservices.com/minecraft/profile/lookup/name".to_owned(),
            ),

            sessions_enabled: true,
            session_ttl_secs: 3600,
            auth_timeout_secs: 60,
            reminder_interval_secs: 5,
            max_login_attempts: 5,
            kick_on_wrong_password: false,
            force_single_session: true,
            prevent_other_case: true,
            max_reg_per_ip: 5,
            max_login_per_ip: 0,
            min_nickname_len: 3,
            max_nickname_len: 16,
            min_password_len: 5,
            max_password_len: 30,
            register_require_confirm: true,
            unsafe_passwords: vec![
                "123456".into(),
                "password".into(),
                "qwerty".into(),
                "12345".into(),
                "54321".into(),
                "123456789".into(),
                "help".into(),
            ],
            quick_commands_delay_ms: 0,
            allow_self_unregister: true,
            totp_issuer: "BeichenMC".to_owned(),

            floodgate_policy: FloodgatePolicy::RequireAuth,
            floodgate_prefix: "B_".to_owned(),
            unrestricted_names: Vec::new(),

            welcome_messages: Vec::new(),
            welcome_file: None,
            broadcast_welcome_message: false,
            welcome_delay_ms: 0,

            display_other_accounts: true,
            display_other_accounts_threshold: 2,

            bruteforce_max_attempts: 10,
            bruteforce_window_secs: 600,
            bruteforce_tempban_secs: 900,
            bruteforce_persist_to_bans: true,

            allow_restricted_users: false,
            restricted_users: BTreeMap::new(),
            require_totp_for_permission: None,
            require_totp_for_premium: false,

            registration_enabled: true,
            kick_non_registered: false,
            kick_non_registered_message:
                "El registro está cerrado actualmente. Solo cuentas registradas pueden entrar. (Registration is closed.)"
                    .to_owned(),

            limbo_bossbar_enabled: true,
            limbo_bossbar_color: LimboBossBarColor::Red,
            limbo_bossbar_overlay: LimboBossBarOverlay::Notched20,
            limbo_blindness: false,
        }
    }
}

impl AuthConfig {
    /// Whether missing tables should be auto-created for this database URL.
    pub fn should_auto_create_tables(&self) -> bool {
        self.auto_create_tables
            .unwrap_or_else(|| self.database.starts_with("sqlite:"))
    }

    /// Check whether `ip` is permitted for `username` under `allow-restricted-users` / `restricted-users`.
    pub fn is_restricted_ip_allowed(&self, username: &str, ip: IpAddr) -> bool {
        if !self.allow_restricted_users || self.restricted_users.is_empty() {
            return true;
        }
        let Some((_, patterns)) = self
            .restricted_users
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(username))
        else {
            return true;
        };
        patterns.iter().any(|p| ip_matches_pattern(ip, p))
    }
}

/// Match an `IpAddr` against an exact IP, `"*"` wildcard, or IPv4/IPv6 CIDR prefix (`"1.2.3.0/24"`),
/// canonicalizing IPv4-mapped IPv6 (`::ffff:a.b.c.d`) on both sides.
pub fn ip_matches_pattern(ip: IpAddr, raw_pattern: &str) -> bool {
    let ip = ip.to_canonical();
    let pat = raw_pattern.trim();
    if pat == "*" {
        return true;
    }
    if let Ok(exact) = pat.parse::<IpAddr>() {
        return exact.to_canonical() == ip;
    }
    let Some((net_str, prefix_str)) = pat.split_once('/') else {
        return false;
    };
    let Ok(net_raw) = net_str.trim().parse::<IpAddr>() else {
        return false;
    };
    let Ok(prefix_raw) = prefix_str.trim().parse::<u32>() else {
        return false;
    };
    let (net, prefix) = match net_raw {
        IpAddr::V6(v6) if (96..=128).contains(&prefix_raw) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                (IpAddr::V4(v4), prefix_raw - 96)
            } else {
                (IpAddr::V6(v6), prefix_raw)
            }
        }
        other => (other, prefix_raw),
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
            if prefix == 0 {
                true
            } else {
                let mask = u32::MAX << (32 - prefix);
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            if prefix == 0 {
                true
            } else {
                let mask = u128::MAX << (128 - prefix);
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
        }
        _ => false,
    }
}

/// Dynamic values substituted into AuthMe-style `welcome-messages` / `welcome.txt` templates.
#[derive(Debug, Clone, Copy)]
pub struct WelcomeContext<'a> {
    pub player: &'a str,
    pub online: usize,
    pub max_players: i32,
    pub server: &'a str,
    pub ip: &'a str,
    pub version: &'a str,
}

/// Load raw welcome templates from `cfg.welcome_file` (if configured and readable) or
/// fall back to `cfg.welcome_messages`.
pub fn load_welcome_templates(
    cfg: &AuthConfig,
    config_dir: Option<&std::path::Path>,
) -> Vec<String> {
    if let Some(ref file) = cfg.welcome_file {
        let raw_path = std::path::Path::new(file);
        let resolved = if raw_path.is_absolute() {
            raw_path.to_path_buf()
        } else if let Some(dir) = config_dir {
            dir.join(raw_path)
        } else {
            raw_path.to_path_buf()
        };
        match std::fs::read_to_string(&resolved) {
            Ok(content) => {
                let lines: Vec<String> = content
                    .lines()
                    .map(|l| l.trim_end_matches('\r').to_owned())
                    .collect();
                if !lines.is_empty() {
                    tracing::info!(
                        path = %resolved.display(),
                        lines = lines.len(),
                        "loaded auth welcome-file"
                    );
                    return lines;
                }
            }
            Err(e) => {
                tracing::warn!(
                    path = %resolved.display(),
                    err = %e,
                    "failed to read auth.welcome-file; falling back to auth.welcome-messages"
                );
            }
        }
    }
    cfg.welcome_messages.clone()
}

/// Expand AuthMe-style placeholders (`{PLAYER}`, `{DISPLAYNAME}`, `{ONLINE}`, `{MAXPLAYERS}`,
/// `{SERVER}`, `{IP}`, `{VERSION}`, `{NEWLINE}`) into final chat lines.
pub fn render_welcome_lines(templates: &[String], ctx: &WelcomeContext<'_>) -> Vec<String> {
    let online = ctx.online.to_string();
    let max_players = ctx.max_players.to_string();
    let mut out = Vec::with_capacity(templates.len());
    for line in templates {
        let replaced = line
            .replace("{PLAYER}", ctx.player)
            .replace("{DISPLAYNAME}", ctx.player)
            .replace("{ONLINE}", &online)
            .replace("{MAXPLAYERS}", &max_players)
            .replace("{SERVER}", ctx.server)
            .replace("{IP}", ctx.ip)
            .replace("{VERSION}", ctx.version);
        for sub in replaced.split("{NEWLINE}") {
            out.push(sub.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_authme_welcome_placeholders_and_newlines() {
        let templates = vec![
            "&e&l¡Bienvenido a &6&lBEICHENMC&e&l, &f{PLAYER}&e&l!".to_owned(),
            "&7➤ Web: &bplay.example.com  &8|  &7Discord: &9discord.example.com".to_owned(),
            "Srv={SERVER} Online={ONLINE}/{MAXPLAYERS} Ver={VERSION} IP={IP}{NEWLINE}Hi {DISPLAYNAME}".to_owned(),
        ];
        let ctx = WelcomeContext {
            player: "PlayerOne",
            online: 14,
            max_players: 500,
            server: "24h",
            ip: "127.0.0.1",
            version: "26.3",
        };
        let rendered = render_welcome_lines(&templates, &ctx);
        assert_eq!(rendered.len(), 4);
        assert_eq!(
            rendered[0],
            "&e&l¡Bienvenido a &6&lBEICHENMC&e&l, &fPlayerOne&e&l!"
        );
        assert_eq!(
            rendered[1],
            "&7➤ Web: &bplay.example.com  &8|  &7Discord: &9discord.example.com"
        );
        assert_eq!(
            rendered[2],
            "Srv=24h Online=14/500 Ver=26.3 IP=127.0.0.1"
        );
        assert_eq!(rendered[3], "Hi PlayerOne");
    }

    #[test]
    fn loads_welcome_file_with_fallback() {
        let dir = std::env::temp_dir().join(format!("beichen_welcome_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("welcome.txt");
        std::fs::write(&file, "Line 1 {PLAYER}\r\nLine 2\r\n").unwrap();

        let cfg = AuthConfig {
            welcome_file: Some("welcome.txt".to_owned()),
            welcome_messages: vec!["fallback".to_owned()],
            ..Default::default()
        };
        let loaded = load_welcome_templates(&cfg, Some(&dir));
        assert_eq!(loaded, vec!["Line 1 {PLAYER}", "Line 2"]);

        let missing_cfg = AuthConfig {
            welcome_file: Some("does-not-exist.txt".to_owned()),
            welcome_messages: vec!["fallback".to_owned()],
            ..Default::default()
        };
        let fallback = load_welcome_templates(&missing_cfg, Some(&dir));
        assert_eq!(fallback, vec!["fallback"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn matches_restricted_ips_and_cidrs() {
        let v4: IpAddr = "198.51.100.60".parse().unwrap();
        let v4_other: IpAddr = "198.51.101.1".parse().unwrap();
        let v6: IpAddr = "2001:db8:abcd::42".parse().unwrap();

        assert!(ip_matches_pattern(v4, "198.51.100.60"));
        assert!(ip_matches_pattern(v4, "198.51.100.0/24"));
        assert!(!ip_matches_pattern(v4_other, "198.51.100.0/24"));
        assert!(ip_matches_pattern(v4, "0.0.0.0/0"));
        assert!(ip_matches_pattern(v4, "*"));
        assert!(ip_matches_pattern(v6, "2001:db8:abcd::/48"));
        assert!(!ip_matches_pattern(v4, "2001:db8:abcd::/48"));
        assert!(!ip_matches_pattern(v4, "not-an-ip/24"));

        let mut cfg = AuthConfig {
            allow_restricted_users: true,
            ..Default::default()
        };
        cfg.restricted_users
            .insert("AdminUser".to_owned(), vec!["198.51.100.0/24".to_owned()]);
        assert!(cfg.is_restricted_ip_allowed("adminuser", v4));
        assert!(!cfg.is_restricted_ip_allowed("ADMINUSER", v4_other));
        assert!(cfg.is_restricted_ip_allowed("RegularPlayer", v4_other));
        assert!(ip_matches_pattern("::ffff:198.51.100.60".parse().unwrap(), "198.51.100.0/24"));
        assert!(ip_matches_pattern("::ffff:198.51.100.60".parse().unwrap(), "198.51.100.60"));
        assert!(ip_matches_pattern(v4, "::ffff:198.51.100.0/120"));
        assert_eq!(AuthConfig::default().floodgate_policy, FloodgatePolicy::RequireAuth);
    }
}
