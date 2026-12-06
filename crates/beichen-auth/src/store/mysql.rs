//! MySQL / MariaDB / Galera multi-schema storage adapter matching exact production DDLs:
//! - `authme_db.authme` + `authme_db.premium` (AuthMe + FastLogin)
//! - `limboauth.AUTH` / `veloauth.AUTH` (LimboAuth / VeloAuth)
//! - `nlogin` (nLogin)
//!
//! All nullable production columns are scanned as `Option<...>` so existing rows with NULLs
//! never fail deserialization.

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Opts, Pool};
use parking_lot::RwLock;
use uuid::Uuid;

use crate::config::{AuthConfig, AuthSchema};
use crate::store::sqlite::{limbo_row_to_account, nlogin_row_to_account};
use crate::store::{non_empty_opt, offline_uuid, parse_mc_uuid, sanitize_ident, AuthAccount};

type AuthmeMysqlRow = (
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i16>,
    Option<i16>,
    Option<String>,
);

type FastLoginMysqlRow = (Option<String>, String, i8, Option<String>, Option<i32>);

type LimboMysqlRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

type NloginMysqlRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

pub struct MysqlStore {
    pool: Pool,
    fastlogin_pool: Option<Pool>,
    requested_schema: AuthSchema,
    resolved: RwLock<AuthSchema>,
    auto_create: bool,
    authme_table: String,
    fastlogin_table: String,
    limboauth_table: String,
    nlogin_table: String,
}

impl MysqlStore {
    pub fn open(cfg: &AuthConfig) -> Result<Self> {
        let url = cfg.database.replacen("mariadb://", "mysql://", 1);
        let opts = Opts::from_url(&url).context("invalid MySQL/MariaDB auth database URL")?;
        let pool = Pool::new(opts);

        let fastlogin_pool = if let Some(ref fl_url) = cfg.fastlogin_database {
            let norm = fl_url.replacen("mariadb://", "mysql://", 1);
            let fl_opts =
                Opts::from_url(&norm).context("invalid MySQL/MariaDB fastlogin database URL")?;
            Some(Pool::new(fl_opts))
        } else {
            None
        };

        let initial = match cfg.schema {
            AuthSchema::Auto => AuthSchema::AuthmeFastlogin,
            s => s,
        };

        Ok(Self {
            pool,
            fastlogin_pool,
            requested_schema: cfg.schema,
            resolved: RwLock::new(initial),
            auto_create: cfg.should_auto_create_tables(),
            authme_table: sanitize_ident(&cfg.authme_table)?,
            fastlogin_table: sanitize_ident(&cfg.fastlogin_table)?,
            limboauth_table: sanitize_ident(&cfg.limboauth_table)?,
            nlogin_table: sanitize_ident(&cfg.nlogin_table)?,
        })
    }

    fn fl_pool(&self) -> &Pool {
        self.fastlogin_pool.as_ref().unwrap_or(&self.pool)
    }

    async fn show_tables(pool: &Pool) -> Result<Vec<String>> {
        let mut conn = pool.get_conn().await?;
        let tables: Vec<String> = conn.query("SHOW TABLES").await?;
        Ok(tables)
    }

    /// Inspect existing tables on the live MariaDB/MySQL database and resolve `AuthSchema::Auto`.
    pub async fn initialize(&self) -> Result<AuthSchema> {
        let primary_tables = Self::show_tables(&self.pool).await?;
        let fl_tables = if let Some(ref fp) = self.fastlogin_pool {
            Self::show_tables(fp).await?
        } else {
            primary_tables.clone()
        };

        let has_in = |list: &[String], name: &str| list.iter().any(|t| t.eq_ignore_ascii_case(name));
        let has_authme = has_in(&primary_tables, &self.authme_table);
        let has_fastlogin = has_in(&fl_tables, &self.fastlogin_table);
        let has_limbo = has_in(&primary_tables, &self.limboauth_table);
        let has_nlogin = has_in(&primary_tables, &self.nlogin_table);

        let schema = match self.requested_schema {
            AuthSchema::Auto => {
                if has_authme && has_fastlogin {
                    AuthSchema::AuthmeFastlogin
                } else if has_limbo {
                    AuthSchema::Limboauth
                } else if has_authme {
                    AuthSchema::Authme
                } else if has_fastlogin {
                    AuthSchema::Fastlogin
                } else if has_nlogin {
                    AuthSchema::Nlogin
                } else {
                    AuthSchema::Limboauth
                }
            }
            explicit => explicit,
        };

        *self.resolved.write() = schema;

        if self.auto_create {
            self.create_tables_if_missing(schema).await?;
        }

        tracing::info!(
            schema = ?schema,
            has_authme,
            has_fastlogin,
            has_limbo,
            has_nlogin,
            "beichen-auth MySQL/MariaDB storage initialized"
        );
        Ok(schema)
    }

    async fn create_tables_if_missing(&self, schema: AuthSchema) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match schema {
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.query_drop(format!(
                    "CREATE TABLE IF NOT EXISTS `{}` (
                        `NICKNAME` varchar(255) NOT NULL,
                        `LOWERCASENICKNAME` varchar(255) NOT NULL,
                        `HASH` varchar(255) NOT NULL,
                        `IP` varchar(255) DEFAULT NULL,
                        `TOTPTOKEN` varchar(255) DEFAULT NULL,
                        `REGDATE` bigint(20) DEFAULT NULL,
                        `UUID` varchar(255) DEFAULT NULL,
                        `PREMIUMUUID` varchar(255) DEFAULT NULL,
                        `LOGINIP` varchar(255) DEFAULT NULL,
                        `LOGINDATE` bigint(20) DEFAULT NULL,
                        `ISSUEDTIME` bigint(20) DEFAULT NULL,
                        PRIMARY KEY (`LOWERCASENICKNAME`),
                        KEY `AUTH_PREMIUMUUID_idx` (`PREMIUMUUID`),
                        KEY `AUTH_IP_idx` (`IP`)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci",
                    self.limboauth_table
                ))
                .await?;
            }
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.query_drop(format!(
                    "CREATE TABLE IF NOT EXISTS `{}` (
                        `id` mediumint(8) unsigned NOT NULL AUTO_INCREMENT,
                        `username` varchar(255) NOT NULL,
                        `realname` varchar(255) NOT NULL,
                        `password` varchar(255) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
                        `ip` varchar(40) CHARACTER SET ascii COLLATE ascii_bin DEFAULT NULL,
                        `lastlogin` bigint(20) DEFAULT NULL,
                        `x` double NOT NULL DEFAULT 0,
                        `y` double NOT NULL DEFAULT 0,
                        `z` double NOT NULL DEFAULT 0,
                        `world` varchar(255) NOT NULL DEFAULT 'world',
                        `regdate` bigint(20) NOT NULL DEFAULT 0,
                        `regip` varchar(40) CHARACTER SET ascii COLLATE ascii_bin DEFAULT NULL,
                        `yaw` float DEFAULT NULL,
                        `pitch` float DEFAULT NULL,
                        `email` varchar(255) DEFAULT NULL,
                        `isLogged` smallint(6) NOT NULL DEFAULT 0,
                        `hasSession` smallint(6) NOT NULL DEFAULT 0,
                        `totp` varchar(32) DEFAULT NULL,
                        PRIMARY KEY (`id`),
                        UNIQUE KEY `username` (`username`)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci",
                    self.authme_table
                ))
                .await?;
                if schema == AuthSchema::AuthmeFastlogin {
                    self.create_fastlogin_mysql().await?;
                }
            }
            AuthSchema::Fastlogin => {
                self.create_fastlogin_mysql().await?;
            }
            AuthSchema::Nlogin => {
                conn.query_drop(format!(
                    "CREATE TABLE IF NOT EXISTS `{}` (
                        `last_name` varchar(16) NOT NULL,
                        `unique_id` varchar(36) NOT NULL,
                        `mojang_id` varchar(36) DEFAULT NULL,
                        `bedrock_id` varchar(36) DEFAULT NULL,
                        `password` varchar(255) DEFAULT NULL,
                        `last_ip` varchar(45) DEFAULT NULL,
                        `last_seen` bigint(20) DEFAULT NULL,
                        `creation_date` bigint(20) DEFAULT NULL,
                        `email` varchar(255) DEFAULT NULL,
                        PRIMARY KEY (`unique_id`),
                        KEY `idx_nlogin_name` (`last_name`),
                        KEY `idx_nlogin_mojang` (`mojang_id`)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci",
                    self.nlogin_table
                ))
                .await?;
            }
        }
        Ok(())
    }

    async fn create_fastlogin_mysql(&self) -> Result<()> {
        let mut conn = self.fl_pool().get_conn().await?;
        conn.query_drop(format!(
            "CREATE TABLE IF NOT EXISTS `{}` (
                `UserID` int(11) NOT NULL AUTO_INCREMENT,
                `UUID` char(36) DEFAULT NULL,
                `Name` varchar(16) NOT NULL,
                `Premium` tinyint(1) NOT NULL,
                `LastIp` varchar(255) NOT NULL,
                `LastLogin` timestamp NOT NULL DEFAULT current_timestamp(),
                `Floodgate` int(3) DEFAULT NULL,
                PRIMARY KEY (`UserID`),
                UNIQUE KEY `Name` (`Name`)
            ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci",
            self.fastlogin_table
        ))
        .await?;
        Ok(())
    }

    pub fn resolved_schema(&self) -> AuthSchema {
        *self.resolved.read()
    }

    async fn read_authme(&self, lower: &str) -> Result<Option<AuthmeMysqlRow>> {
        let mut conn = self.pool.get_conn().await?;
        let sql = format!(
            "SELECT username, realname, password, ip, lastlogin, regdate, regip, email, isLogged, hasSession, totp
             FROM `{}` WHERE username = ? LIMIT 1",
            self.authme_table
        );
        let row: Option<AuthmeMysqlRow> = conn.exec_first(sql, (lower,)).await?;
        Ok(row)
    }

    async fn read_fastlogin_by_name(&self, lower: &str) -> Result<Option<FastLoginMysqlRow>> {
        let mut conn = self.fl_pool().get_conn().await?;
        let sql = format!(
            "SELECT UUID, Name, Premium, LastIp, Floodgate
             FROM `{}` WHERE LOWER(Name) = ? LIMIT 1",
            self.fastlogin_table
        );
        let row: Option<FastLoginMysqlRow> = conn.exec_first(sql, (lower,)).await?;
        Ok(row)
    }

    async fn read_fastlogin_by_uuid(&self, mojang_uuid: Uuid) -> Result<Option<FastLoginMysqlRow>> {
        let mut conn = self.fl_pool().get_conn().await?;
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();
        let sql = format!(
            "SELECT UUID, Name, Premium, LastIp, Floodgate
             FROM `{}` WHERE (UUID = ? OR UUID = ?) AND Premium = 1 LIMIT 1",
            self.fastlogin_table
        );
        let row: Option<FastLoginMysqlRow> = conn.exec_first(sql, (simple, dashed)).await?;
        Ok(row)
    }

    fn merge_authme_fl(
        authme: Option<AuthmeMysqlRow>,
        fl: Option<FastLoginMysqlRow>,
        schema: AuthSchema,
    ) -> Option<AuthAccount> {
        match (authme, fl) {
            (
                Some((username, realname, password, ip, lastlogin, regdate, regip, email, is_logged, has_session, totp)),
                fl_opt,
            ) => {
                let is_premium = fl_opt.as_ref().is_some_and(|f| f.2 != 0);
                let premium_uuid = fl_opt
                    .as_ref()
                    .and_then(|f| f.0.as_deref())
                    .and_then(parse_mc_uuid);
                let floodgate = fl_opt
                    .as_ref()
                    .and_then(|f| f.4)
                    .is_some_and(|v| v != 0);
                let uuid = if is_premium {
                    premium_uuid.unwrap_or_else(|| offline_uuid(&realname))
                } else {
                    offline_uuid(&realname)
                };
                let login_ip = non_empty_opt(ip)
                    .or_else(|| fl_opt.as_ref().and_then(|f| non_empty_opt(f.3.clone())));
                Some(AuthAccount {
                    nickname: realname,
                    lowercase_nickname: username.to_ascii_lowercase(),
                    hash: password,
                    is_premium,
                    uuid,
                    premium_uuid,
                    floodgate,
                    reg_ip: regip.unwrap_or_default(),
                    reg_date: regdate.unwrap_or(0),
                    login_ip,
                    login_date: lastlogin,
                    has_session: has_session.unwrap_or(0) != 0,
                    is_logged: is_logged.unwrap_or(0) != 0,
                    totp_secret: non_empty_opt(totp),
                    email: non_empty_opt(email),
                    source_schema: schema,
                })
            }
            (None, Some((uuid_opt, name, prem, last_ip, fg))) if prem != 0 => {
                let premium_uuid = uuid_opt.as_deref().and_then(parse_mc_uuid);
                let uuid = premium_uuid.unwrap_or_else(|| offline_uuid(&name));
                Some(AuthAccount {
                    nickname: name.clone(),
                    lowercase_nickname: name.to_ascii_lowercase(),
                    hash: String::new(),
                    is_premium: true,
                    uuid,
                    premium_uuid,
                    floodgate: fg.unwrap_or(0) != 0,
                    reg_ip: last_ip.clone().unwrap_or_default(),
                    reg_date: 0,
                    login_ip: non_empty_opt(last_ip),
                    login_date: None,
                    has_session: false,
                    is_logged: false,
                    totp_secret: None,
                    email: None,
                    source_schema: schema,
                })
            }
            _ => None,
        }
    }

    pub async fn get_by_name(&self, username: &str) -> Result<Option<AuthAccount>> {
        let lower = username.to_ascii_lowercase();
        let schema = self.resolved_schema();
        match schema {
            AuthSchema::AuthmeFastlogin => {
                let a = self.read_authme(&lower).await?;
                let fl = self.read_fastlogin_by_name(&lower).await?;
                Ok(Self::merge_authme_fl(a, fl, schema))
            }
            AuthSchema::Authme => {
                let a = self.read_authme(&lower).await?;
                Ok(Self::merge_authme_fl(a, None, schema))
            }
            AuthSchema::Fastlogin => {
                let fl = self.read_fastlogin_by_name(&lower).await?;
                Ok(Self::merge_authme_fl(None, fl, schema))
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let mut conn = self.pool.get_conn().await?;
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE
                     FROM `{}` WHERE LOWERCASENICKNAME = ? LIMIT 1",
                    self.limboauth_table
                );
                let row: Option<LimboMysqlRow> = conn.exec_first(sql, (lower,)).await?;
                Ok(row.map(|(n, l, h, ip, totp, rd, u, pu, lip, ld)| {
                    limbo_row_to_account(n, l, h, ip, totp, rd, u, pu, lip, ld)
                }))
            }
            AuthSchema::Nlogin => {
                let mut conn = self.pool.get_conn().await?;
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email
                     FROM `{}` WHERE LOWER(last_name) = ? LIMIT 1",
                    self.nlogin_table
                );
                let row: Option<NloginMysqlRow> = conn.exec_first(sql, (lower,)).await?;
                Ok(row.map(|(ln, uid, mid, bid, pw, ip, ls, cd, em)| {
                    nlogin_row_to_account(ln, uid, mid, bid, pw, ip, ls, cd, em)
                }))
            }
        }
    }

    pub async fn get_by_premium_uuid(&self, mojang_uuid: Uuid) -> Result<Option<AuthAccount>> {
        let schema = self.resolved_schema();
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();
        match schema {
            AuthSchema::AuthmeFastlogin | AuthSchema::Fastlogin => {
                let Some(fl) = self.read_fastlogin_by_uuid(mojang_uuid).await? else {
                    return Ok(None);
                };
                let a = if schema == AuthSchema::AuthmeFastlogin {
                    self.read_authme(&fl.1.to_ascii_lowercase()).await?
                } else {
                    None
                };
                Ok(Self::merge_authme_fl(a, Some(fl), schema))
            }
            AuthSchema::Authme => Ok(None),
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let mut conn = self.pool.get_conn().await?;
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE
                     FROM `{}` WHERE PREMIUMUUID = ? OR PREMIUMUUID = ? LIMIT 1",
                    self.limboauth_table
                );
                let row: Option<LimboMysqlRow> = conn.exec_first(sql, (dashed, simple)).await?;
                Ok(row.map(|(n, l, h, ip, totp, rd, u, pu, lip, ld)| {
                    limbo_row_to_account(n, l, h, ip, totp, rd, u, pu, lip, ld)
                }))
            }
            AuthSchema::Nlogin => {
                let mut conn = self.pool.get_conn().await?;
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email
                     FROM `{}` WHERE mojang_id = ? OR mojang_id = ? LIMIT 1",
                    self.nlogin_table
                );
                let row: Option<NloginMysqlRow> = conn.exec_first(sql, (simple, dashed)).await?;
                Ok(row.map(|(ln, uid, mid, bid, pw, ip, ls, cd, em)| {
                    nlogin_row_to_account(ln, uid, mid, bid, pw, ip, ls, cd, em)
                }))
            }
        }
    }

    pub async fn count_registrations_by_ip(&self, ip: &str) -> Result<usize> {
        let mut conn = self.pool.get_conn().await?;
        let n: Option<i64> = match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                let sql = format!(
                    "SELECT COUNT(*) FROM `{}` WHERE regip = ? OR (regip IS NULL AND ip = ?)",
                    self.authme_table
                );
                conn.exec_first(sql, (ip, ip)).await?
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!("SELECT COUNT(*) FROM `{}` WHERE IP = ?", self.limboauth_table);
                conn.exec_first(sql, (ip,)).await?
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                let sql = format!("SELECT COUNT(*) FROM `{}` WHERE LastIp = ?", self.fastlogin_table);
                fc.exec_first(sql, (ip,)).await?
            }
            AuthSchema::Nlogin => {
                let sql = format!("SELECT COUNT(*) FROM `{}` WHERE last_ip = ?", self.nlogin_table);
                conn.exec_first(sql, (ip,)).await?
            }
        };
        Ok(n.unwrap_or(0).max(0) as usize)
    }

    pub async fn list_accounts_by_ip(&self, ip: &str) -> Result<Vec<String>> {
        let mut conn = self.pool.get_conn().await?;
        let names: Vec<String> = match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                let sql = format!(
                    "SELECT realname FROM `{}` WHERE ip = ? OR regip = ? ORDER BY realname",
                    self.authme_table
                );
                conn.exec(sql, (ip, ip)).await?
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!(
                    "SELECT NICKNAME FROM `{}` WHERE IP = ? OR LOGINIP = ? ORDER BY NICKNAME",
                    self.limboauth_table
                );
                conn.exec(sql, (ip, ip)).await?
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                let sql = format!(
                    "SELECT Name FROM `{}` WHERE LastIp = ? ORDER BY Name",
                    self.fastlogin_table
                );
                fc.exec(sql, (ip,)).await?
            }
            AuthSchema::Nlogin => {
                let sql = format!(
                    "SELECT last_name FROM `{}` WHERE last_ip = ? ORDER BY last_name",
                    self.nlogin_table
                );
                conn.exec(sql, (ip,)).await?
            }
        };
        Ok(names)
    }

    pub async fn create_cracked(&self, acc: &AuthAccount) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?, ?, ?, ?, ?, 0, 0, 0, 'world', ?, ?, ?, ?)",
                        self.authme_table
                    ),
                    (
                        &acc.lowercase_nickname,
                        &acc.nickname,
                        &acc.hash,
                        &acc.login_ip,
                        acc.login_date,
                        acc.reg_date,
                        &acc.reg_ip,
                        i16::from(acc.is_logged),
                        i16::from(acc.has_session),
                    ),
                )
                .await?;
                if self.resolved_schema() == AuthSchema::AuthmeFastlogin {
                    let mut fc = self.fl_pool().get_conn().await?;
                    fc.exec_drop(
                        format!(
                            "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                             VALUES (NULL, ?, 0, ?, 0)
                             ON DUPLICATE KEY UPDATE Premium = 0, LastIp = VALUES(LastIp), LastLogin = CURRENT_TIMESTAMP",
                            self.fastlogin_table
                        ),
                        (&acc.nickname, &acc.reg_ip),
                    )
                    .await?;
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}`
                         (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
                         VALUES (?, ?, ?, ?, ?, ?, ?, '', ?, ?, ?)
                         ON DUPLICATE KEY UPDATE
                           NICKNAME = VALUES(NICKNAME), HASH = VALUES(HASH), IP = VALUES(IP),
                           TOTPTOKEN = VALUES(TOTPTOKEN), UUID = VALUES(UUID), PREMIUMUUID = '',
                           LOGINIP = VALUES(LOGINIP), LOGINDATE = VALUES(LOGINDATE), ISSUEDTIME = VALUES(ISSUEDTIME)",
                        self.limboauth_table
                    ),
                    (
                        &acc.nickname,
                        &acc.lowercase_nickname,
                        &acc.hash,
                        &acc.reg_ip,
                        acc.totp_secret.as_deref().unwrap_or(""),
                        acc.reg_date,
                        acc.uuid.hyphenated().to_string(),
                        &acc.login_ip,
                        acc.login_date,
                        acc.login_date.unwrap_or(0),
                    ),
                )
                .await?;
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                         VALUES (NULL, ?, 0, ?, 0)
                         ON DUPLICATE KEY UPDATE Premium = 0, LastIp = VALUES(LastIp), LastLogin = CURRENT_TIMESTAMP",
                        self.fastlogin_table
                    ),
                    (&acc.nickname, &acc.reg_ip),
                )
                .await?;
            }
            AuthSchema::Nlogin => {
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}`
                         (last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email)
                         VALUES (?, ?, NULL, NULL, ?, ?, ?, ?, ?)
                         ON DUPLICATE KEY UPDATE password = VALUES(password), last_ip = VALUES(last_ip), last_seen = VALUES(last_seen)",
                        self.nlogin_table
                    ),
                    (
                        &acc.nickname,
                        acc.uuid.simple().to_string(),
                        &acc.hash,
                        acc.login_ip.as_deref().unwrap_or(&acc.reg_ip),
                        acc.login_date.unwrap_or(acc.reg_date),
                        acc.reg_date,
                        &acc.email,
                    ),
                )
                .await?;
            }
        }
        Ok(())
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
        let lower = nickname.to_ascii_lowercase();
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();

        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                         VALUES (?, ?, 1, ?, ?)
                         ON DUPLICATE KEY UPDATE UUID = VALUES(UUID), Premium = 1, LastIp = VALUES(LastIp), LastLogin = CURRENT_TIMESTAMP, Floodgate = VALUES(Floodgate)",
                        self.fastlogin_table
                    ),
                    (&simple, nickname, ip, i32::from(floodgate)),
                )
                .await?;

                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?, ?, ?, ?, ?, 0, 0, 0, 'world', ?, ?, 1, 1)
                         ON DUPLICATE KEY UPDATE realname = VALUES(realname), ip = VALUES(ip), lastlogin = VALUES(lastlogin), isLogged = 1, hasSession = 1",
                        self.authme_table
                    ),
                    (&lower, nickname, fallback_random_hash, ip, now_ms, now_ms, ip),
                )
                .await?;
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                         VALUES (?, ?, 1, ?, ?)
                         ON DUPLICATE KEY UPDATE UUID = VALUES(UUID), Premium = 1, LastIp = VALUES(LastIp), LastLogin = CURRENT_TIMESTAMP, Floodgate = VALUES(Floodgate)",
                        self.fastlogin_table
                    ),
                    (&simple, nickname, ip, i32::from(floodgate)),
                )
                .await?;
            }
            AuthSchema::Authme => {
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?, ?, ?, ?, ?, 0, 0, 0, 'world', ?, ?, 1, 1)
                         ON DUPLICATE KEY UPDATE ip = VALUES(ip), lastlogin = VALUES(lastlogin), isLogged = 1, hasSession = 1",
                        self.authme_table
                    ),
                    (&lower, nickname, fallback_random_hash, ip, now_ms, now_ms, ip),
                )
                .await?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "INSERT INTO `{}` (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
                         VALUES (?, ?, '', ?, '', ?, ?, ?, ?, ?, ?)
                         ON DUPLICATE KEY UPDATE
                           NICKNAME = VALUES(NICKNAME), HASH = '', UUID = VALUES(UUID), PREMIUMUUID = VALUES(PREMIUMUUID),
                           LOGINIP = VALUES(LOGINIP), LOGINDATE = VALUES(LOGINDATE), ISSUEDTIME = VALUES(ISSUEDTIME)",
                        self.limboauth_table
                    ),
                    (nickname, &lower, ip, now_ms, &dashed, &dashed, ip, now_ms, now_ms),
                )
                .await?;
            }
            AuthSchema::Nlogin => {
                let mut conn = self.pool.get_conn().await?;
                let updated: u64 = {
                    conn.exec_drop(
                        format!(
                            "UPDATE `{}` SET last_name = ?, unique_id = ?, mojang_id = ?, last_ip = ?, last_seen = ? WHERE LOWER(last_name) = ? AND unique_id != ?",
                            self.nlogin_table
                        ),
                        (nickname, &simple, &simple, ip, now_ms, &lower, &simple),
                    )
                    .await?;
                    conn.affected_rows()
                };
                if updated == 0 {
                    conn.exec_drop(
                        format!(
                            "INSERT INTO `{}` (last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date)
                             VALUES (?, ?, ?, NULL, NULL, ?, ?, ?)
                             ON DUPLICATE KEY UPDATE last_name = VALUES(last_name), mojang_id = VALUES(mojang_id), last_ip = VALUES(last_ip), last_seen = VALUES(last_seen)",
                            self.nlogin_table
                        ),
                        (nickname, &simple, &simple, ip, now_ms, now_ms),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    pub async fn update_login_session(
        &self,
        lowercase_name: &str,
        ip: Option<&str>,
        login_date: Option<i64>,
        is_logged: bool,
        has_session: bool,
    ) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET ip = ?, lastlogin = ?, isLogged = ?, hasSession = ? WHERE username = ?",
                        self.authme_table
                    ),
                    (ip, login_date, i16::from(is_logged), i16::from(has_session), lowercase_name),
                )
                .await?;
                if self.resolved_schema() == AuthSchema::AuthmeFastlogin
                    && let Some(ip_s) = ip
                {
                    let mut fc = self.fl_pool().get_conn().await?;
                    let _ = fc
                        .exec_drop(
                            format!(
                                "UPDATE `{}` SET LastIp = ?, LastLogin = CURRENT_TIMESTAMP WHERE LOWER(Name) = ?",
                                self.fastlogin_table
                            ),
                            (ip_s, lowercase_name),
                        )
                        .await;
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let eff_ip = if has_session { ip } else { None };
                let eff_date = if has_session { login_date } else { None };
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET LOGINIP = ?, LOGINDATE = ? WHERE LOWERCASENICKNAME = ?",
                        self.limboauth_table
                    ),
                    (eff_ip, eff_date, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Fastlogin => {
                if let Some(ip_s) = ip {
                    let mut fc = self.fl_pool().get_conn().await?;
                    fc.exec_drop(
                        format!(
                            "UPDATE `{}` SET LastIp = ?, LastLogin = CURRENT_TIMESTAMP WHERE LOWER(Name) = ?",
                            self.fastlogin_table
                        ),
                        (ip_s, lowercase_name),
                    )
                    .await?;
                }
            }
            AuthSchema::Nlogin => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET last_ip = ?, last_seen = ? WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (ip, login_date, lowercase_name),
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn update_password(&self, lowercase_name: &str, new_hash: &str) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.exec_drop(
                    format!("UPDATE `{}` SET password = ? WHERE username = ?", self.authme_table),
                    (new_hash, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET HASH = ? WHERE LOWERCASENICKNAME = ?",
                        self.limboauth_table
                    ),
                    (new_hash, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Nlogin => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET password = ? WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (new_hash, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Fastlogin => {}
        }
        Ok(())
    }

    pub async fn update_totp(&self, lowercase_name: &str, secret: Option<&str>) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.exec_drop(
                    format!("UPDATE `{}` SET totp = ? WHERE username = ?", self.authme_table),
                    (secret, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET TOTPTOKEN = ? WHERE LOWERCASENICKNAME = ?",
                        self.limboauth_table
                    ),
                    (secret.unwrap_or(""), lowercase_name),
                )
                .await?;
            }
            AuthSchema::Fastlogin | AuthSchema::Nlogin => {
                return Err(anyhow::anyhow!(
                    "TOTP persistence is not supported by schema {:?}",
                    self.resolved_schema()
                ));
            }
        }
        Ok(())
    }

    pub async fn update_email(&self, lowercase_name: &str, email: Option<&str>) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.exec_drop(
                    format!("UPDATE `{}` SET email = ? WHERE username = ?", self.authme_table),
                    (email, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Nlogin => {
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET email = ? WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (email, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Limboauth | AuthSchema::Fastlogin | AuthSchema::Auto => {}
        }
        Ok(())
    }

    pub async fn set_premium_status(
        &self,
        lowercase_name: &str,
        nickname: &str,
        mojang_uuid: Option<Uuid>,
        ip: &str,
        cracked_hash_if_clearing: Option<&str>,
    ) -> Result<()> {
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Fastlogin => {
                let (prem_flag, uuid_opt) = match mojang_uuid {
                    Some(u) => (1i8, Some(u.simple().to_string())),
                    None => (0i8, None),
                };
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                         VALUES (?, ?, ?, ?, 0)
                         ON DUPLICATE KEY UPDATE UUID = VALUES(UUID), Premium = VALUES(Premium), LastIp = VALUES(LastIp), LastLogin = CURRENT_TIMESTAMP",
                        self.fastlogin_table
                    ),
                    (&uuid_opt, nickname, prem_flag, ip),
                )
                .await?;
                if mojang_uuid.is_none()
                    && self.resolved_schema() == AuthSchema::AuthmeFastlogin
                    && let Some(h) = cracked_hash_if_clearing
                {
                    let mut conn = self.pool.get_conn().await?;
                    conn.exec_drop(
                        format!("UPDATE `{}` SET password = ? WHERE username = ?", self.authme_table),
                        (h, lowercase_name),
                    )
                    .await?;
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let mut conn = self.pool.get_conn().await?;
                match mojang_uuid {
                    Some(u) => {
                        let d = u.hyphenated().to_string();
                        conn.exec_drop(
                            format!(
                                "UPDATE `{}` SET HASH = '', UUID = ?, PREMIUMUUID = ? WHERE LOWERCASENICKNAME = ?",
                                self.limboauth_table
                            ),
                            (&d, &d, lowercase_name),
                        )
                        .await?;
                    }
                    None => {
                        let off = offline_uuid(nickname).hyphenated().to_string();
                        let h = cracked_hash_if_clearing
                            .filter(|s| !s.is_empty())
                            .unwrap_or("!");
                        conn.exec_drop(
                            format!(
                                "UPDATE `{}` SET HASH = ?, UUID = ?, PREMIUMUUID = '', LOGINIP = NULL, LOGINDATE = NULL WHERE LOWERCASENICKNAME = ?",
                                self.limboauth_table
                            ),
                            (h, off, lowercase_name),
                        )
                        .await?;
                    }
                }
            }
            AuthSchema::Nlogin => {
                let mut conn = self.pool.get_conn().await?;
                let mid = mojang_uuid.map(|u| u.simple().to_string());
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET mojang_id = ? WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (mid, lowercase_name),
                )
                .await?;
            }
            AuthSchema::Authme => {}
        }
        Ok(())
    }

    pub async fn rename_account(
        &self,
        old_lower: &str,
        new_nickname: &str,
        mojang_uuid: Uuid,
        ip: &str,
    ) -> Result<()> {
        let new_lower = new_nickname.to_ascii_lowercase();
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();

        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "UPDATE `{}` SET Name = ?, LastIp = ? WHERE UUID = ? OR UUID = ?",
                        self.fastlogin_table
                    ),
                    (new_nickname, ip, &simple, &dashed),
                )
                .await?;
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET username = ?, realname = ?, ip = ? WHERE username = ?",
                        self.authme_table
                    ),
                    (&new_lower, new_nickname, ip, old_lower),
                )
                .await?;
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!(
                        "UPDATE `{}` SET Name = ?, LastIp = ? WHERE UUID = ? OR UUID = ?",
                        self.fastlogin_table
                    ),
                    (new_nickname, ip, &simple, &dashed),
                )
                .await?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET NICKNAME = ?, LOWERCASENICKNAME = ?, LOGINIP = ? WHERE LOWERCASENICKNAME = ?",
                        self.limboauth_table
                    ),
                    (new_nickname, &new_lower, ip, old_lower),
                )
                .await?;
            }
            AuthSchema::Nlogin => {
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET last_name = ?, last_ip = ? WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (new_nickname, ip, old_lower),
                )
                .await?;
            }
            AuthSchema::Authme => {
                let mut conn = self.pool.get_conn().await?;
                conn.exec_drop(
                    format!(
                        "UPDATE `{}` SET username = ?, realname = ? WHERE username = ?",
                        self.authme_table
                    ),
                    (&new_lower, new_nickname, old_lower),
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn delete_account(&self, lowercase_name: &str) -> Result<bool> {
        let mut conn = self.pool.get_conn().await?;
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                conn.exec_drop(
                    format!("DELETE FROM `{}` WHERE username = ?", self.authme_table),
                    (lowercase_name,),
                )
                .await?;
                let a = conn.affected_rows();
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!("DELETE FROM `{}` WHERE LOWER(Name) = ?", self.fastlogin_table),
                    (lowercase_name,),
                )
                .await?;
                let f = fc.affected_rows();
                Ok(a + f > 0)
            }
            AuthSchema::Authme => {
                conn.exec_drop(
                    format!("DELETE FROM `{}` WHERE username = ?", self.authme_table),
                    (lowercase_name,),
                )
                .await?;
                Ok(conn.affected_rows() > 0)
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                fc.exec_drop(
                    format!("DELETE FROM `{}` WHERE LOWER(Name) = ?", self.fastlogin_table),
                    (lowercase_name,),
                )
                .await?;
                Ok(fc.affected_rows() > 0)
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.exec_drop(
                    format!(
                        "DELETE FROM `{}` WHERE LOWERCASENICKNAME = ?",
                        self.limboauth_table
                    ),
                    (lowercase_name,),
                )
                .await?;
                Ok(conn.affected_rows() > 0)
            }
            AuthSchema::Nlogin => {
                conn.exec_drop(
                    format!(
                        "DELETE FROM `{}` WHERE LOWER(last_name) = ?",
                        self.nlogin_table
                    ),
                    (lowercase_name,),
                )
                .await?;
                Ok(conn.affected_rows() > 0)
            }
        }
    }

    pub async fn list_all(&self) -> Result<Vec<AuthAccount>> {
        let schema = self.resolved_schema();
        let mut conn = self.pool.get_conn().await?;
        let mut out = Vec::new();
        match schema {
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE FROM `{}`",
                    self.limboauth_table
                );
                let rows: Vec<LimboMysqlRow> = conn.query(sql).await?;
                for (n, l, h, ip, totp, rd, u, pu, lip, ld) in rows {
                    out.push(limbo_row_to_account(n, l, h, ip, totp, rd, u, pu, lip, ld));
                }
            }
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                let mut seen = rustc_hash::FxHashSet::default();
                let mut names = Vec::new();
                let sql = format!("SELECT username FROM `{}`", self.authme_table);
                let authme_names: Vec<String> = conn.query(sql).await?;
                drop(conn);
                for n in authme_names {
                    if seen.insert(n.to_ascii_lowercase()) {
                        names.push(n);
                    }
                }
                if schema == AuthSchema::AuthmeFastlogin {
                    let mut fc = self.fl_pool().get_conn().await?;
                    let fl_sql = format!("SELECT Name FROM `{}` WHERE Premium = 1", self.fastlogin_table);
                    let fl_names: Vec<String> = fc.query(fl_sql).await?;
                    drop(fc);
                    for n in fl_names {
                        if seen.insert(n.to_ascii_lowercase()) {
                            names.push(n);
                        }
                    }
                }
                for n in names {
                    if let Some(acc) = self.get_by_name(&n).await? {
                        out.push(acc);
                    }
                }
            }
            AuthSchema::Fastlogin => {
                let mut fc = self.fl_pool().get_conn().await?;
                let sql = format!("SELECT Name FROM `{}`", self.fastlogin_table);
                let names: Vec<String> = fc.query(sql).await?;
                drop(fc);
                for n in names {
                    if let Some(acc) = self.get_by_name(&n).await? {
                        out.push(acc);
                    }
                }
            }
            AuthSchema::Nlogin => {
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email FROM `{}`",
                    self.nlogin_table
                );
                let rows: Vec<NloginMysqlRow> = conn.query(sql).await?;
                for (ln, uid, mid, bid, pw, ip, ls, cd, em) in rows {
                    out.push(nlogin_row_to_account(ln, uid, mid, bid, pw, ip, ls, cd, em));
                }
            }
        }
        Ok(out)
    }
}
