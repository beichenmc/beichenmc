//! Multi-schema database storage layer supporting existing production databases
//! natively (AuthMe + FastLogin `authme_db`, LimboAuth/VeloAuth `AUTH`, nLogin `nlogin`,
//! standalone AuthMe, standalone FastLogin) over MySQL/MariaDB, SQLite, or Memory.

pub mod memory;
pub mod mysql;
pub mod sqlite;

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use md5::{Digest, Md5};
use uuid::Uuid;

use crate::config::{AuthConfig, AuthMode, AuthSchema};

/// Unified account record normalized across AuthMe, FastLogin, LimboAuth/VeloAuth, and nLogin.
#[derive(Debug, Clone)]
pub struct AuthAccount {
    /// Exact-case nickname (`authme.realname`, `AUTH.NICKNAME`, `premium.Name`, `nlogin.last_name`).
    pub nickname: String,
    /// Canonical lowercase key (`authme.username`, `AUTH.LOWERCASENICKNAME`).
    pub lowercase_nickname: String,
    /// Stored password hash (empty `""` for LimboAuth premium rows; random hash for FastLogin+AuthMe premium rows).
    pub hash: String,
    /// True if verified Mojang premium (`premium.Premium == 1`, or LimboAuth `HASH == ""` / `PREMIUMUUID` set, or nLogin `mojang_id` set).
    pub is_premium: bool,
    /// Effective player UUID forwarded to backends (Mojang UUID for premium if `premium_uuid=true`, else offline v3 UUID).
    pub uuid: Uuid,
    /// Verified Mojang premium UUID if known.
    pub premium_uuid: Option<Uuid>,
    /// True if account is marked as Bedrock / Floodgate.
    pub floodgate: bool,
    /// Registration IP (`authme.regip`, `AUTH.IP`).
    pub reg_ip: String,
    /// Registration timestamp (epoch milliseconds).
    pub reg_date: i64,
    /// Last authenticated login IP (`authme.ip`, `AUTH.LOGINIP`, `premium.LastIp`).
    pub login_ip: Option<String>,
    /// Last authenticated login timestamp (epoch milliseconds).
    pub login_date: Option<i64>,
    /// AuthMe `hasSession` flag (always true for LimboAuth/nLogin when `login_ip` + `login_date` exist).
    pub has_session: bool,
    /// AuthMe `isLogged` flag.
    pub is_logged: bool,
    /// Base32 RFC 6238 TOTP secret (`authme.totp` / `AUTH.TOTPTOKEN`), `None` if unset/empty.
    pub totp_secret: Option<String>,
    /// Optional recovery email (`authme.email` / `nlogin.email`).
    pub email: Option<String>,
    /// Which schema produced this record.
    pub source_schema: AuthSchema,
}

impl AuthAccount {
    pub fn has_totp(&self) -> bool {
        self.totp_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Exact Java `UUID.nameUUIDFromBytes(("OfflinePlayer:" + name).getBytes(UTF_8))` (MD5 v3, RFC 4122).
pub fn offline_uuid(username: &str) -> Uuid {
    let mut hasher = Md5::new();
    hasher.update(b"OfflinePlayer:");
    hasher.update(username.as_bytes());
    let mut bytes: [u8; 16] = hasher.finalize().into();
    bytes[6] = (bytes[6] & 0x0f) | 0x30; // version 3
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // IETF variant
    Uuid::from_bytes(bytes)
}

/// Parse a Minecraft UUID from either FastLogin's 32-char undashed hex OR standard 36-char dashed UUID.
pub fn parse_mc_uuid(raw: &str) -> Option<Uuid> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Uuid::parse_str(trimmed).ok()
}

/// Normalize optional string column (empty / whitespace / AuthMe default placeholder -> `None`).
pub fn non_empty_opt(s: Option<String>) -> Option<String> {
    s.and_then(|v| {
        let t = v.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("your@email.com") {
            None
        } else {
            Some(t.to_owned())
        }
    })
}

/// Sanitize a SQL table identifier from config so it cannot contain injection tokens.
pub fn sanitize_ident(raw: &str) -> Result<String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(anyhow!("invalid SQL table identifier `{raw}`"));
    }
    Ok(raw.to_owned())
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Active storage backend wrapping Memory, SQLite, or MySQL/MariaDB.
pub enum AuthStore {
    Memory(memory::MemoryStore),
    Sqlite(sqlite::SqliteStore),
    Mysql(mysql::MysqlStore),
}

impl AuthStore {
    /// Open storage connection(s) synchronously (for SQLite/Memory/MySQL pool creation).
    /// Call `initialize().await` right after startup to run schema auto-detection & optional DDL!
    pub fn open(cfg: &AuthConfig) -> Result<Self> {
        if cfg.mode == AuthMode::Disabled
            || cfg.database.is_empty()
            || cfg.database.eq_ignore_ascii_case("memory")
        {
            return Ok(Self::Memory(memory::MemoryStore::new()));
        }
        if let Some(path) = cfg.database.strip_prefix("sqlite:") {
            return Ok(Self::Sqlite(sqlite::SqliteStore::open(path, cfg)?));
        }
        if cfg.database.starts_with("mysql://") || cfg.database.starts_with("mariadb://") {
            return Ok(Self::Mysql(mysql::MysqlStore::open(cfg)?));
        }
        Err(anyhow!(
            "unsupported auth database URL `{}` (expected memory, sqlite:..., or mysql://...)",
            cfg.database
        ))
    }

    /// Detect schema (when `schema = Auto`), verify DB reachability, and create tables if configured.
    pub async fn initialize(&self) -> Result<AuthSchema> {
        match self {
            Self::Memory(_) => Ok(AuthSchema::Limboauth),
            Self::Sqlite(s) => s.initialize(),
            Self::Mysql(m) => m.initialize().await,
        }
    }

    pub fn resolved_schema(&self) -> AuthSchema {
        match self {
            Self::Memory(_) => AuthSchema::Limboauth,
            Self::Sqlite(s) => s.resolved_schema(),
            Self::Mysql(m) => m.resolved_schema(),
        }
    }

    pub async fn get_by_name(&self, username: &str) -> Result<Option<AuthAccount>> {
        match self {
            Self::Memory(m) => Ok(m.get_by_name(username)),
            Self::Sqlite(s) => s.get_by_name(username),
            Self::Mysql(m) => m.get_by_name(username).await,
        }
    }

    pub async fn get_by_premium_uuid(&self, mojang_uuid: Uuid) -> Result<Option<AuthAccount>> {
        match self {
            Self::Memory(m) => Ok(m.get_by_premium_uuid(mojang_uuid)),
            Self::Sqlite(s) => s.get_by_premium_uuid(mojang_uuid),
            Self::Mysql(m) => m.get_by_premium_uuid(mojang_uuid).await,
        }
    }

    pub async fn count_registrations_by_ip(&self, ip: &str) -> Result<usize> {
        match self {
            Self::Memory(m) => Ok(m.count_registrations_by_ip(ip)),
            Self::Sqlite(s) => s.count_registrations_by_ip(ip),
            Self::Mysql(m) => m.count_registrations_by_ip(ip).await,
        }
    }

    pub async fn list_accounts_by_ip(&self, ip: &str) -> Result<Vec<String>> {
        match self {
            Self::Memory(m) => Ok(m.list_accounts_by_ip(ip)),
            Self::Sqlite(s) => s.list_accounts_by_ip(ip),
            Self::Mysql(m) => m.list_accounts_by_ip(ip).await,
        }
    }

    pub async fn create_cracked(&self, acc: &AuthAccount) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.upsert(acc);
                Ok(())
            }
            Self::Sqlite(s) => s.create_cracked(acc),
            Self::Mysql(m) => m.create_cracked(acc).await,
        }
    }

    pub async fn upsert_premium(
        &self,
        nickname: &str,
        mojang_uuid: Uuid,
        ip: &str,
        now_ms: i64,
        fallback_random_hash: &str,
        floodgate: bool,
    ) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.upsert_premium(nickname, mojang_uuid, ip, now_ms, floodgate);
                Ok(())
            }
            Self::Sqlite(s) => s.upsert_premium(
                nickname,
                mojang_uuid,
                ip,
                now_ms,
                fallback_random_hash,
                floodgate,
            ),
            Self::Mysql(m) => {
                m.upsert_premium(
                    nickname,
                    mojang_uuid,
                    ip,
                    now_ms,
                    fallback_random_hash,
                    floodgate,
                )
                .await
            }
        }
    }

    pub async fn update_login_session(
        &self,
        lowercase_name: &str,
        ip: Option<&str>,
        login_date: Option<i64>,
        is_logged: bool,
        has_session: bool,
    ) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.update_login_session(lowercase_name, ip, login_date, is_logged, has_session);
                Ok(())
            }
            Self::Sqlite(s) => {
                s.update_login_session(lowercase_name, ip, login_date, is_logged, has_session)
            }
            Self::Mysql(m) => {
                m.update_login_session(lowercase_name, ip, login_date, is_logged, has_session)
                    .await
            }
        }
    }

    pub async fn update_password(&self, lowercase_name: &str, new_hash: &str) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.update_password(lowercase_name, new_hash);
                Ok(())
            }
            Self::Sqlite(s) => s.update_password(lowercase_name, new_hash),
            Self::Mysql(m) => m.update_password(lowercase_name, new_hash).await,
        }
    }

    pub async fn update_totp(&self, lowercase_name: &str, secret: Option<&str>) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.update_totp(lowercase_name, secret);
                Ok(())
            }
            Self::Sqlite(s) => s.update_totp(lowercase_name, secret),
            Self::Mysql(m) => m.update_totp(lowercase_name, secret).await,
        }
    }

    pub async fn update_email(&self, lowercase_name: &str, email: Option<&str>) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.update_email(lowercase_name, email);
                Ok(())
            }
            Self::Sqlite(s) => s.update_email(lowercase_name, email),
            Self::Mysql(m) => m.update_email(lowercase_name, email).await,
        }
    }

    pub async fn set_premium_status(
        &self,
        lowercase_name: &str,
        nickname: &str,
        mojang_uuid: Option<Uuid>,
        ip: &str,
        cracked_hash_if_clearing: Option<&str>,
    ) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.set_premium_status(
                    lowercase_name,
                    nickname,
                    mojang_uuid,
                    cracked_hash_if_clearing,
                );
                Ok(())
            }
            Self::Sqlite(s) => s.set_premium_status(
                lowercase_name,
                nickname,
                mojang_uuid,
                ip,
                cracked_hash_if_clearing,
            ),
            Self::Mysql(m) => {
                m.set_premium_status(
                    lowercase_name,
                    nickname,
                    mojang_uuid,
                    ip,
                    cracked_hash_if_clearing,
                )
                .await
            }
        }
    }

    pub async fn rename_account(
        &self,
        old_lower: &str,
        new_nickname: &str,
        mojang_uuid: Uuid,
        ip: &str,
    ) -> Result<()> {
        match self {
            Self::Memory(m) => {
                m.rename_account(old_lower, new_nickname, mojang_uuid, ip);
                Ok(())
            }
            Self::Sqlite(s) => s.rename_account(old_lower, new_nickname, mojang_uuid, ip),
            Self::Mysql(m) => m.rename_account(old_lower, new_nickname, mojang_uuid, ip).await,
        }
    }

    pub async fn delete_account(&self, lowercase_name: &str) -> Result<bool> {
        match self {
            Self::Memory(m) => Ok(m.delete_account(lowercase_name)),
            Self::Sqlite(s) => s.delete_account(lowercase_name),
            Self::Mysql(m) => m.delete_account(lowercase_name).await,
        }
    }

    pub async fn list_all_accounts(&self) -> Result<Vec<AuthAccount>> {
        match self {
            Self::Memory(m) => Ok(m.list_all()),
            Self::Sqlite(s) => s.list_all(),
            Self::Mysql(m) => m.list_all().await,
        }
    }
}
