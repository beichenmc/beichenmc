//! SQLite multi-schema storage adapter supporting AuthMe + FastLogin (`authme` + `premium`),
//! LimboAuth / VeloAuth (`AUTH`), standalone AuthMe, standalone FastLogin, and nLogin (`nlogin`).

use anyhow::{Context, Result};
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection, OptionalExtension};
use uuid::Uuid;

use crate::config::{AuthConfig, AuthSchema};
use crate::store::{non_empty_opt, offline_uuid, parse_mc_uuid, sanitize_ident, AuthAccount};

pub struct SqliteStore {
    conn: Mutex<Connection>,
    fastlogin_conn: Option<Mutex<Connection>>,
    requested_schema: AuthSchema,
    resolved: RwLock<AuthSchema>,
    auto_create: bool,
    authme_table: String,
    fastlogin_table: String,
    limboauth_table: String,
    nlogin_table: String,
}

impl SqliteStore {
    pub fn open(path: &str, cfg: &AuthConfig) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            Connection::open(path).with_context(|| format!("failed to open auth sqlite db `{path}`"))?
        };
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "busy_timeout", 5000);

        let fastlogin_conn = if let Some(ref fl_url) = cfg.fastlogin_database {
            if let Some(fl_path) = fl_url.strip_prefix("sqlite:") {
                let c = if fl_path == ":memory:" {
                    Connection::open_in_memory()?
                } else {
                    Connection::open(fl_path)
                        .with_context(|| format!("failed to open fastlogin sqlite db `{fl_path}`"))?
                };
                let _ = c.pragma_update(None, "journal_mode", "WAL");
                Some(Mutex::new(c))
            } else {
                None
            }
        } else {
            None
        };

        let initial = match cfg.schema {
            AuthSchema::Auto => AuthSchema::Limboauth,
            s => s,
        };

        let store = Self {
            conn: Mutex::new(conn),
            fastlogin_conn,
            requested_schema: cfg.schema,
            resolved: RwLock::new(initial),
            auto_create: cfg.should_auto_create_tables(),
            authme_table: sanitize_ident(&cfg.authme_table)?,
            fastlogin_table: sanitize_ident(&cfg.fastlogin_table)?,
            limboauth_table: sanitize_ident(&cfg.limboauth_table)?,
            nlogin_table: sanitize_ident(&cfg.nlogin_table)?,
        };
        // Eagerly initialize SQLite right at open so sync callers work immediately!
        store.initialize()?;
        Ok(store)
    }

    fn table_exists(conn: &Connection, table: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND LOWER(name)=LOWER(?1) LIMIT 1",
            [table],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    pub fn initialize(&self) -> Result<AuthSchema> {
        let conn = self.conn.lock();
        let has_authme = Self::table_exists(&conn, &self.authme_table);
        let has_fastlogin = match &self.fastlogin_conn {
            Some(fc) => Self::table_exists(&fc.lock(), &self.fastlogin_table),
            None => Self::table_exists(&conn, &self.fastlogin_table),
        };
        let has_limbo = Self::table_exists(&conn, &self.limboauth_table);
        let has_nlogin = Self::table_exists(&conn, &self.nlogin_table);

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
            match schema {
                AuthSchema::Limboauth | AuthSchema::Auto => {
                    conn.execute_batch(&format!(
                        "CREATE TABLE IF NOT EXISTS `{t}` (
                            NICKNAME TEXT NOT NULL,
                            LOWERCASENICKNAME TEXT PRIMARY KEY,
                            HASH TEXT NOT NULL,
                            IP TEXT,
                            TOTPTOKEN TEXT,
                            REGDATE INTEGER,
                            UUID TEXT,
                            PREMIUMUUID TEXT,
                            LOGINIP TEXT,
                            LOGINDATE INTEGER,
                            ISSUEDTIME INTEGER
                        );
                        CREATE INDEX IF NOT EXISTS idx_{t}_puuid ON `{t}` (PREMIUMUUID);
                        CREATE INDEX IF NOT EXISTS idx_{t}_ip ON `{t}` (IP);",
                        t = self.limboauth_table
                    ))?;
                }
                AuthSchema::AuthmeFastlogin => {
                    self.create_authme_table(&conn)?;
                    match &self.fastlogin_conn {
                        Some(fc) => self.create_fastlogin_table(&fc.lock())?,
                        None => self.create_fastlogin_table(&conn)?,
                    }
                }
                AuthSchema::Authme => {
                    self.create_authme_table(&conn)?;
                }
                AuthSchema::Fastlogin => match &self.fastlogin_conn {
                    Some(fc) => self.create_fastlogin_table(&fc.lock())?,
                    None => self.create_fastlogin_table(&conn)?,
                },
                AuthSchema::Nlogin => {
                    conn.execute_batch(&format!(
                        "CREATE TABLE IF NOT EXISTS `{t}` (
                            last_name TEXT NOT NULL,
                            unique_id TEXT PRIMARY KEY,
                            mojang_id TEXT,
                            bedrock_id TEXT,
                            password TEXT,
                            last_ip TEXT,
                            last_seen INTEGER,
                            creation_date INTEGER,
                            email TEXT
                        );
                        CREATE INDEX IF NOT EXISTS idx_{t}_name ON `{t}` (last_name);
                        CREATE INDEX IF NOT EXISTS idx_{t}_mojang ON `{t}` (mojang_id);",
                        t = self.nlogin_table
                    ))?;
                }
            }
        }

        Ok(schema)
    }

    fn create_authme_table(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS `{t}` (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                username TEXT NOT NULL UNIQUE,
                realname TEXT NOT NULL,
                password TEXT NOT NULL,
                ip TEXT,
                lastlogin INTEGER,
                x REAL NOT NULL DEFAULT 0,
                y REAL NOT NULL DEFAULT 0,
                z REAL NOT NULL DEFAULT 0,
                world TEXT NOT NULL DEFAULT 'world',
                regdate INTEGER NOT NULL DEFAULT 0,
                regip TEXT,
                yaw REAL,
                pitch REAL,
                email TEXT,
                isLogged INTEGER NOT NULL DEFAULT 0,
                hasSession INTEGER NOT NULL DEFAULT 0,
                totp TEXT
            );",
            t = self.authme_table
        ))?;
        Ok(())
    }

    fn create_fastlogin_table(&self, conn: &Connection) -> Result<()> {
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS `{t}` (
                UserID INTEGER PRIMARY KEY AUTOINCREMENT,
                UUID TEXT,
                Name TEXT NOT NULL UNIQUE COLLATE NOCASE,
                Premium INTEGER NOT NULL DEFAULT 0,
                LastIp TEXT NOT NULL DEFAULT '',
                LastLogin TEXT DEFAULT CURRENT_TIMESTAMP,
                Floodgate INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_{t}_uuid ON `{t}` (UUID);",
            t = self.fastlogin_table
        ))?;
        Ok(())
    }

    pub fn resolved_schema(&self) -> AuthSchema {
        *self.resolved.read()
    }

    // ---- Internal row readers ----

    fn read_authme_row(&self, conn: &Connection, lower: &str) -> Result<Option<AuthmeRow>> {
        let sql = format!(
            "SELECT username, realname, password, ip, lastlogin, regdate, regip, email, isLogged, hasSession, totp
             FROM `{}` WHERE LOWER(username) = ?1 LIMIT 1",
            self.authme_table
        );
        let row = conn
            .query_row(&sql, [lower], |r| {
                Ok(AuthmeRow {
                    username: r.get(0)?,
                    realname: r.get(1)?,
                    password: r.get(2)?,
                    ip: r.get(3)?,
                    lastlogin: r.get(4)?,
                    regdate: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    regip: r.get(6)?,
                    email: r.get(7)?,
                    is_logged: r.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
                    has_session: r.get::<_, Option<i64>>(9)?.unwrap_or(0) != 0,
                    totp: r.get(10)?,
                })
            })
            .optional()?;
        Ok(row)
    }

    fn read_fastlogin_by_name(&self, conn: &Connection, lower: &str) -> Result<Option<FastLoginRow>> {
        let sql = format!(
            "SELECT UUID, Name, Premium, LastIp, Floodgate
             FROM `{}` WHERE LOWER(Name) = ?1 LIMIT 1",
            self.fastlogin_table
        );
        let row = conn
            .query_row(&sql, [lower], |r| {
                Ok(FastLoginRow {
                    uuid: r.get(0)?,
                    name: r.get(1)?,
                    premium: r.get::<_, i64>(2)? != 0,
                    last_ip: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    floodgate: r.get::<_, Option<i64>>(4)?.unwrap_or(0) != 0,
                })
            })
            .optional()?;
        Ok(row)
    }

    fn read_fastlogin_by_uuid(&self, conn: &Connection, mojang_uuid: Uuid) -> Result<Option<FastLoginRow>> {
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();
        let sql = format!(
            "SELECT UUID, Name, Premium, LastIp, Floodgate
             FROM `{}` WHERE (LOWER(UUID) = ?1 OR LOWER(UUID) = ?2) AND Premium = 1 LIMIT 1",
            self.fastlogin_table
        );
        let row = conn
            .query_row(&sql, params![simple, dashed], |r| {
                Ok(FastLoginRow {
                    uuid: r.get(0)?,
                    name: r.get(1)?,
                    premium: r.get::<_, i64>(2)? != 0,
                    last_ip: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    floodgate: r.get::<_, Option<i64>>(4)?.unwrap_or(0) != 0,
                })
            })
            .optional()?;
        Ok(row)
    }

    fn merge_authme_fastlogin(
        authme: Option<AuthmeRow>,
        fl: Option<FastLoginRow>,
        schema: AuthSchema,
    ) -> Option<AuthAccount> {
        match (authme, fl) {
            (Some(a), fl_opt) => {
                let is_premium = fl_opt.as_ref().is_some_and(|f| f.premium);
                let premium_uuid = fl_opt
                    .as_ref()
                    .and_then(|f| f.uuid.as_deref())
                    .and_then(parse_mc_uuid);
                let floodgate = fl_opt.as_ref().is_some_and(|f| f.floodgate);
                let uuid = if is_premium {
                    premium_uuid.unwrap_or_else(|| offline_uuid(&a.realname))
                } else {
                    offline_uuid(&a.realname)
                };
                let login_ip = non_empty_opt(a.ip)
                    .or_else(|| fl_opt.as_ref().and_then(|f| non_empty_opt(Some(f.last_ip.clone()))));
                Some(AuthAccount {
                    nickname: a.realname,
                    lowercase_nickname: a.username.to_ascii_lowercase(),
                    hash: a.password,
                    is_premium,
                    uuid,
                    premium_uuid,
                    floodgate,
                    reg_ip: a.regip.unwrap_or_default(),
                    reg_date: a.regdate,
                    login_ip,
                    login_date: a.lastlogin,
                    has_session: a.has_session,
                    is_logged: a.is_logged,
                    totp_secret: non_empty_opt(a.totp),
                    email: non_empty_opt(a.email),
                    source_schema: schema,
                })
            }
            (None, Some(f)) if f.premium => {
                let premium_uuid = f.uuid.as_deref().and_then(parse_mc_uuid);
                let uuid = premium_uuid.unwrap_or_else(|| offline_uuid(&f.name));
                Some(AuthAccount {
                    nickname: f.name.clone(),
                    lowercase_nickname: f.name.to_ascii_lowercase(),
                    hash: String::new(),
                    is_premium: true,
                    uuid,
                    premium_uuid,
                    floodgate: f.floodgate,
                    reg_ip: f.last_ip.clone(),
                    reg_date: 0,
                    login_ip: non_empty_opt(Some(f.last_ip)),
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

    // ---- Public CRUD operations ----

    pub fn get_by_name(&self, username: &str) -> Result<Option<AuthAccount>> {
        let lower = username.to_ascii_lowercase();
        let schema = self.resolved_schema();
        let conn = self.conn.lock();

        match schema {
            AuthSchema::AuthmeFastlogin => {
                let a = self.read_authme_row(&conn, &lower)?;
                let fl = match &self.fastlogin_conn {
                    Some(fc) => self.read_fastlogin_by_name(&fc.lock(), &lower)?,
                    None => self.read_fastlogin_by_name(&conn, &lower)?,
                };
                Ok(Self::merge_authme_fastlogin(a, fl, schema))
            }
            AuthSchema::Authme => {
                let a = self.read_authme_row(&conn, &lower)?;
                Ok(Self::merge_authme_fastlogin(a, None, schema))
            }
            AuthSchema::Fastlogin => {
                let fl = match &self.fastlogin_conn {
                    Some(fc) => self.read_fastlogin_by_name(&fc.lock(), &lower)?,
                    None => self.read_fastlogin_by_name(&conn, &lower)?,
                };
                Ok(Self::merge_authme_fastlogin(None, fl, schema))
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE
                     FROM `{}` WHERE LOWERCASENICKNAME = ?1 LIMIT 1",
                    self.limboauth_table
                );
                let row = conn
                    .query_row(&sql, [&lower], |r| {
                        let nick: String = r.get(0)?;
                        let lnick: String = r.get(1)?;
                        let hash: String = r.get(2)?;
                        let ip: Option<String> = r.get(3)?;
                        let totp: Option<String> = r.get(4)?;
                        let regdate: Option<i64> = r.get(5)?;
                        let uuid_s: Option<String> = r.get(6)?;
                        let puuid_s: Option<String> = r.get(7)?;
                        let login_ip: Option<String> = r.get(8)?;
                        let login_date: Option<i64> = r.get(9)?;
                        Ok(limbo_row_to_account(
                            nick, lnick, hash, ip, totp, regdate, uuid_s, puuid_s, login_ip, login_date,
                        ))
                    })
                    .optional()?;
                Ok(row)
            }
            AuthSchema::Nlogin => {
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email
                     FROM `{}` WHERE LOWER(last_name) = ?1 LIMIT 1",
                    self.nlogin_table
                );
                let row = conn
                    .query_row(&sql, [&lower], |r| {
                        Ok(nlogin_row_to_account(
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    })
                    .optional()?;
                Ok(row)
            }
        }
    }

    pub fn get_by_premium_uuid(&self, mojang_uuid: Uuid) -> Result<Option<AuthAccount>> {
        let schema = self.resolved_schema();
        let conn = self.conn.lock();
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();

        match schema {
            AuthSchema::AuthmeFastlogin | AuthSchema::Fastlogin => {
                let fl = match &self.fastlogin_conn {
                    Some(fc) => self.read_fastlogin_by_uuid(&fc.lock(), mojang_uuid)?,
                    None => self.read_fastlogin_by_uuid(&conn, mojang_uuid)?,
                };
                let Some(fl) = fl else {
                    return Ok(None);
                };
                let a = if schema == AuthSchema::AuthmeFastlogin {
                    self.read_authme_row(&conn, &fl.name.to_ascii_lowercase())?
                } else {
                    None
                };
                Ok(Self::merge_authme_fastlogin(a, Some(fl), schema))
            }
            AuthSchema::Authme => Ok(None),
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE
                     FROM `{}` WHERE LOWER(PREMIUMUUID) = ?1 OR LOWER(PREMIUMUUID) = ?2 LIMIT 1",
                    self.limboauth_table
                );
                let row = conn
                    .query_row(&sql, params![dashed, simple], |r| {
                        Ok(limbo_row_to_account(
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                            r.get(9)?,
                        ))
                    })
                    .optional()?;
                Ok(row)
            }
            AuthSchema::Nlogin => {
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email
                     FROM `{}` WHERE LOWER(mojang_id) = ?1 OR LOWER(mojang_id) = ?2 LIMIT 1",
                    self.nlogin_table
                );
                let row = conn
                    .query_row(&sql, params![simple, dashed], |r| {
                        Ok(nlogin_row_to_account(
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                            r.get(8)?,
                        ))
                    })
                    .optional()?;
                Ok(row)
            }
        }
    }

    pub fn count_registrations_by_ip(&self, ip: &str) -> Result<usize> {
        let conn = self.conn.lock();
        let sql = match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                format!("SELECT COUNT(*) FROM `{}` WHERE regip = ?1 OR (regip IS NULL AND ip = ?1)", self.authme_table)
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                format!("SELECT COUNT(*) FROM `{}` WHERE IP = ?1", self.limboauth_table)
            }
            AuthSchema::Fastlogin => {
                format!("SELECT COUNT(*) FROM `{}` WHERE LastIp = ?1", self.fastlogin_table)
            }
            AuthSchema::Nlogin => {
                format!("SELECT COUNT(*) FROM `{}` WHERE last_ip = ?1", self.nlogin_table)
            }
        };
        let n: i64 = conn.query_row(&sql, [ip], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }

    pub fn list_accounts_by_ip(&self, ip: &str) -> Result<Vec<String>> {
        let conn = self.conn.lock();
        let sql = match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                format!("SELECT realname FROM `{}` WHERE ip = ?1 OR regip = ?1 ORDER BY realname", self.authme_table)
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                format!("SELECT NICKNAME FROM `{}` WHERE IP = ?1 OR LOGINIP = ?1 ORDER BY NICKNAME", self.limboauth_table)
            }
            AuthSchema::Fastlogin => {
                format!("SELECT Name FROM `{}` WHERE LastIp = ?1 ORDER BY Name", self.fastlogin_table)
            }
            AuthSchema::Nlogin => {
                format!("SELECT last_name FROM `{}` WHERE last_ip = ?1 ORDER BY last_name", self.nlogin_table)
            }
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([ip], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for name in rows {
            out.push(name?);
        }
        Ok(out)
    }

    pub fn create_cracked(&self, acc: &AuthAccount) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.execute(
                    &format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 'world', ?6, ?7, ?8, ?9)",
                        self.authme_table
                    ),
                    params![
                        acc.lowercase_nickname,
                        acc.nickname,
                        acc.hash,
                        acc.login_ip,
                        acc.login_date,
                        acc.reg_date,
                        acc.reg_ip,
                        i64::from(acc.is_logged),
                        i64::from(acc.has_session),
                    ],
                )?;
                if self.resolved_schema() == AuthSchema::AuthmeFastlogin {
                    let fl_sql = format!(
                        "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                         VALUES (NULL, ?1, 0, ?2, 0)
                         ON CONFLICT(Name) DO UPDATE SET Premium = 0, LastIp = excluded.LastIp",
                        self.fastlogin_table
                    );
                    match &self.fastlogin_conn {
                        Some(fc) => {
                            fc.lock().execute(&fl_sql, params![acc.nickname, acc.reg_ip])?;
                        }
                        None => {
                            conn.execute(&fl_sql, params![acc.nickname, acc.reg_ip])?;
                        }
                    }
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.execute(
                    &format!(
                        "INSERT OR REPLACE INTO `{}`
                         (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, ?9, ?9)",
                        self.limboauth_table
                    ),
                    params![
                        acc.nickname,
                        acc.lowercase_nickname,
                        acc.hash,
                        acc.reg_ip,
                        acc.totp_secret.as_deref().unwrap_or(""),
                        acc.reg_date,
                        acc.uuid.hyphenated().to_string(),
                        acc.login_ip,
                        acc.login_date,
                    ],
                )?;
            }
            AuthSchema::Fastlogin => {
                let fl_sql = format!(
                    "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                     VALUES (NULL, ?1, 0, ?2, 0)
                     ON CONFLICT(Name) DO UPDATE SET Premium = 0, LastIp = excluded.LastIp",
                    self.fastlogin_table
                );
                conn.execute(&fl_sql, params![acc.nickname, acc.reg_ip])?;
            }
            AuthSchema::Nlogin => {
                conn.execute(
                    &format!(
                        "INSERT OR REPLACE INTO `{}`
                         (last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email)
                         VALUES (?1, ?2, NULL, NULL, ?3, ?4, ?5, ?6, ?7)",
                        self.nlogin_table
                    ),
                    params![
                        acc.nickname,
                        acc.uuid.simple().to_string(),
                        acc.hash,
                        acc.login_ip.as_deref().unwrap_or(&acc.reg_ip),
                        acc.login_date.unwrap_or(acc.reg_date),
                        acc.reg_date,
                        acc.email,
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub fn upsert_premium(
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
        let conn = self.conn.lock();

        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                let fl_sql = format!(
                    "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                     VALUES (?1, ?2, 1, ?3, ?4)
                     ON CONFLICT(Name) DO UPDATE SET UUID = excluded.UUID, Premium = 1, LastIp = excluded.LastIp, Floodgate = excluded.Floodgate",
                    self.fastlogin_table
                );
                match &self.fastlogin_conn {
                    Some(fc) => {
                        fc.lock()
                            .execute(&fl_sql, params![simple, nickname, ip, i64::from(floodgate)])?;
                    }
                    None => {
                        conn.execute(&fl_sql, params![simple, nickname, ip, i64::from(floodgate)])?;
                    }
                }
                // Match FastLogin autoRegister: create a matching AuthMe row with a strong random hash
                // if absent, and mark ip/lastlogin/isLogged/hasSession!
                conn.execute(
                    &format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 'world', ?5, ?4, 1, 1)
                         ON CONFLICT(username) DO UPDATE SET realname = excluded.realname, ip = excluded.ip, lastlogin = excluded.lastlogin, isLogged = 1, hasSession = 1",
                        self.authme_table
                    ),
                    params![lower, nickname, fallback_random_hash, ip, now_ms],
                )?;
            }
            AuthSchema::Fastlogin => {
                let fl_sql = format!(
                    "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                     VALUES (?1, ?2, 1, ?3, ?4)
                     ON CONFLICT(Name) DO UPDATE SET UUID = excluded.UUID, Premium = 1, LastIp = excluded.LastIp, Floodgate = excluded.Floodgate",
                    self.fastlogin_table
                );
                conn.execute(&fl_sql, params![simple, nickname, ip, i64::from(floodgate)])?;
            }
            AuthSchema::Authme => {
                conn.execute(
                    &format!(
                        "INSERT INTO `{}` (username, realname, password, ip, lastlogin, x, y, z, world, regdate, regip, isLogged, hasSession)
                         VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, 0, 'world', ?5, ?4, 1, 1)
                         ON CONFLICT(username) DO UPDATE SET ip = excluded.ip, lastlogin = excluded.lastlogin, isLogged = 1, hasSession = 1",
                        self.authme_table
                    ),
                    params![lower, nickname, fallback_random_hash, ip, now_ms],
                )?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.execute(
                    &format!(
                        "INSERT INTO `{}` (NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE, ISSUEDTIME)
                         VALUES (?1, ?2, '', ?3, '', ?4, ?5, ?5, ?3, ?4, ?4)
                         ON CONFLICT(LOWERCASENICKNAME) DO UPDATE SET
                           NICKNAME = excluded.NICKNAME, HASH = '', UUID = excluded.UUID, PREMIUMUUID = excluded.PREMIUMUUID,
                           LOGINIP = excluded.LOGINIP, LOGINDATE = excluded.LOGINDATE, ISSUEDTIME = excluded.ISSUEDTIME",
                        self.limboauth_table
                    ),
                    params![nickname, lower, ip, now_ms, dashed],
                )?;
            }
            AuthSchema::Nlogin => {
                // Avoid duplicate LOWER(last_name) rows when upgrading a cracked nLogin account.
                let updated = conn.execute(
                    &format!(
                        "UPDATE `{}` SET last_name = ?1, unique_id = ?2, mojang_id = ?2, last_ip = ?3, last_seen = ?4
                         WHERE LOWER(last_name) = ?5 AND unique_id != ?2",
                        self.nlogin_table
                    ),
                    params![nickname, simple, ip, now_ms, lower],
                )?;
                if updated == 0 {
                    conn.execute(
                        &format!(
                            "INSERT INTO `{}` (last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date)
                             VALUES (?1, ?2, ?2, NULL, NULL, ?3, ?4, ?4)
                             ON CONFLICT(unique_id) DO UPDATE SET last_name = excluded.last_name, mojang_id = excluded.mojang_id, last_ip = excluded.last_ip, last_seen = excluded.last_seen",
                            self.nlogin_table
                        ),
                        params![nickname, simple, ip, now_ms],
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn update_login_session(
        &self,
        lowercase_name: &str,
        ip: Option<&str>,
        login_date: Option<i64>,
        is_logged: bool,
        has_session: bool,
    ) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET ip = ?1, lastlogin = ?2, isLogged = ?3, hasSession = ?4 WHERE LOWER(username) = ?5",
                        self.authme_table
                    ),
                    params![
                        ip,
                        login_date,
                        i64::from(is_logged),
                        i64::from(has_session),
                        lowercase_name
                    ],
                )?;
                if self.resolved_schema() == AuthSchema::AuthmeFastlogin
                    && let Some(ip_s) = ip
                {
                    let fl_sql = format!(
                        "UPDATE `{}` SET LastIp = ?1, LastLogin = CURRENT_TIMESTAMP WHERE LOWER(Name) = ?2",
                        self.fastlogin_table
                    );
                    match &self.fastlogin_conn {
                        Some(fc) => {
                            let _ = fc.lock().execute(&fl_sql, params![ip_s, lowercase_name]);
                        }
                        None => {
                            let _ = conn.execute(&fl_sql, params![ip_s, lowercase_name]);
                        }
                    }
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let effective_ip = if has_session { ip } else { None };
                let effective_date = if has_session { login_date } else { None };
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET LOGINIP = ?1, LOGINDATE = ?2 WHERE LOWERCASENICKNAME = ?3",
                        self.limboauth_table
                    ),
                    params![effective_ip, effective_date, lowercase_name],
                )?;
            }
            AuthSchema::Fastlogin => {
                if let Some(ip_s) = ip {
                    conn.execute(
                        &format!("UPDATE `{}` SET LastIp = ?1, LastLogin = CURRENT_TIMESTAMP WHERE LOWER(Name) = ?2", self.fastlogin_table),
                        params![ip_s, lowercase_name],
                    )?;
                }
            }
            AuthSchema::Nlogin => {
                conn.execute(
                    &format!("UPDATE `{}` SET last_ip = ?1, last_seen = ?2 WHERE LOWER(last_name) = ?3", self.nlogin_table),
                    params![ip, login_date, lowercase_name],
                )?;
            }
        }
        Ok(())
    }

    pub fn update_password(&self, lowercase_name: &str, new_hash: &str) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.execute(
                    &format!("UPDATE `{}` SET password = ?1 WHERE LOWER(username) = ?2", self.authme_table),
                    params![new_hash, lowercase_name],
                )?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.execute(
                    &format!("UPDATE `{}` SET HASH = ?1 WHERE LOWERCASENICKNAME = ?2", self.limboauth_table),
                    params![new_hash, lowercase_name],
                )?;
            }
            AuthSchema::Nlogin => {
                conn.execute(
                    &format!("UPDATE `{}` SET password = ?1 WHERE LOWER(last_name) = ?2", self.nlogin_table),
                    params![new_hash, lowercase_name],
                )?;
            }
            AuthSchema::Fastlogin => {}
        }
        Ok(())
    }

    pub fn update_totp(&self, lowercase_name: &str, secret: Option<&str>) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.execute(
                    &format!("UPDATE `{}` SET totp = ?1 WHERE LOWER(username) = ?2", self.authme_table),
                    params![secret, lowercase_name],
                )?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.execute(
                    &format!("UPDATE `{}` SET TOTPTOKEN = ?1 WHERE LOWERCASENICKNAME = ?2", self.limboauth_table),
                    params![secret.unwrap_or(""), lowercase_name],
                )?;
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

    pub fn update_email(&self, lowercase_name: &str, email: Option<&str>) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                conn.execute(
                    &format!("UPDATE `{}` SET email = ?1 WHERE LOWER(username) = ?2", self.authme_table),
                    params![email, lowercase_name],
                )?;
            }
            AuthSchema::Nlogin => {
                conn.execute(
                    &format!("UPDATE `{}` SET email = ?1 WHERE LOWER(last_name) = ?2", self.nlogin_table),
                    params![email, lowercase_name],
                )?;
            }
            AuthSchema::Limboauth | AuthSchema::Fastlogin | AuthSchema::Auto => {}
        }
        Ok(())
    }

    pub fn set_premium_status(
        &self,
        lowercase_name: &str,
        nickname: &str,
        mojang_uuid: Option<Uuid>,
        ip: &str,
        cracked_hash_if_clearing: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock();
        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin | AuthSchema::Fastlogin => {
                let (prem_flag, uuid_str) = match mojang_uuid {
                    Some(u) => (1i64, Some(u.simple().to_string())),
                    None => (0i64, None),
                };
                let fl_sql = format!(
                    "INSERT INTO `{}` (UUID, Name, Premium, LastIp, Floodgate)
                     VALUES (?1, ?2, ?3, ?4, 0)
                     ON CONFLICT(Name) DO UPDATE SET UUID = excluded.UUID, Premium = excluded.Premium, LastIp = excluded.LastIp",
                    self.fastlogin_table
                );
                match &self.fastlogin_conn {
                    Some(fc) => {
                        fc.lock()
                            .execute(&fl_sql, params![uuid_str, nickname, prem_flag, ip])?;
                    }
                    None => {
                        conn.execute(&fl_sql, params![uuid_str, nickname, prem_flag, ip])?;
                    }
                }
                if mojang_uuid.is_none()
                    && self.resolved_schema() == AuthSchema::AuthmeFastlogin
                    && let Some(h) = cracked_hash_if_clearing
                {
                    conn.execute(
                        &format!("UPDATE `{}` SET password = ?1 WHERE LOWER(username) = ?2", self.authme_table),
                        params![h, lowercase_name],
                    )?;
                }
            }
            AuthSchema::Limboauth | AuthSchema::Auto => match mojang_uuid {
                Some(u) => {
                    let d = u.hyphenated().to_string();
                    conn.execute(
                        &format!(
                            "UPDATE `{}` SET HASH = '', UUID = ?1, PREMIUMUUID = ?1 WHERE LOWERCASENICKNAME = ?2",
                            self.limboauth_table
                        ),
                        params![d, lowercase_name],
                    )?;
                }
                None => {
                    let off = offline_uuid(nickname).hyphenated().to_string();
                    // Never write an empty HASH when clearing premium (Limboauth treats empty HASH as premium),
                    // and always invalidate cached LOGINIP/LOGINDATE to block passwordless OfflineAutoLogin.
                    let h = cracked_hash_if_clearing
                        .filter(|s| !s.is_empty())
                        .unwrap_or("!");
                    conn.execute(
                        &format!(
                            "UPDATE `{}` SET HASH = ?1, UUID = ?2, PREMIUMUUID = '', LOGINIP = NULL, LOGINDATE = NULL WHERE LOWERCASENICKNAME = ?3",
                            self.limboauth_table
                        ),
                        params![h, off, lowercase_name],
                    )?;
                }
            },
            AuthSchema::Nlogin => {
                let mid = mojang_uuid.map(|u| u.simple().to_string());
                conn.execute(
                    &format!("UPDATE `{}` SET mojang_id = ?1 WHERE LOWER(last_name) = ?2", self.nlogin_table),
                    params![mid, lowercase_name],
                )?;
            }
            AuthSchema::Authme => {}
        }
        Ok(())
    }

    pub fn rename_account(
        &self,
        old_lower: &str,
        new_nickname: &str,
        mojang_uuid: Uuid,
        ip: &str,
    ) -> Result<()> {
        let new_lower = new_nickname.to_ascii_lowercase();
        let simple = mojang_uuid.simple().to_string();
        let dashed = mojang_uuid.hyphenated().to_string();
        let conn = self.conn.lock();

        match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                let fl_sql = format!(
                    "UPDATE `{}` SET Name = ?1, LastIp = ?2 WHERE LOWER(UUID) = ?3 OR LOWER(UUID) = ?4",
                    self.fastlogin_table
                );
                match &self.fastlogin_conn {
                    Some(fc) => {
                        fc.lock().execute(&fl_sql, params![new_nickname, ip, simple, dashed])?;
                    }
                    None => {
                        conn.execute(&fl_sql, params![new_nickname, ip, simple, dashed])?;
                    }
                }
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET username = ?1, realname = ?2, ip = ?3 WHERE LOWER(username) = ?4",
                        self.authme_table
                    ),
                    params![new_lower, new_nickname, ip, old_lower],
                )?;
            }
            AuthSchema::Fastlogin => {
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET Name = ?1, LastIp = ?2 WHERE LOWER(UUID) = ?3 OR LOWER(UUID) = ?4",
                        self.fastlogin_table
                    ),
                    params![new_nickname, ip, simple, dashed],
                )?;
            }
            AuthSchema::Limboauth | AuthSchema::Auto => {
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET NICKNAME = ?1, LOWERCASENICKNAME = ?2, LOGINIP = ?3 WHERE LOWERCASENICKNAME = ?4",
                        self.limboauth_table
                    ),
                    params![new_nickname, new_lower, ip, old_lower],
                )?;
            }
            AuthSchema::Nlogin => {
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET last_name = ?1, last_ip = ?2 WHERE LOWER(last_name) = ?3",
                        self.nlogin_table
                    ),
                    params![new_nickname, ip, old_lower],
                )?;
            }
            AuthSchema::Authme => {
                conn.execute(
                    &format!(
                        "UPDATE `{}` SET username = ?1, realname = ?2 WHERE LOWER(username) = ?3",
                        self.authme_table
                    ),
                    params![new_lower, new_nickname, old_lower],
                )?;
            }
        }
        Ok(())
    }

    pub fn delete_account(&self, lowercase_name: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let n = match self.resolved_schema() {
            AuthSchema::AuthmeFastlogin => {
                let a = conn.execute(
                    &format!("DELETE FROM `{}` WHERE LOWER(username) = ?1", self.authme_table),
                    [lowercase_name],
                )?;
                let fl_sql = format!("DELETE FROM `{}` WHERE LOWER(Name) = ?1", self.fastlogin_table);
                let f = match &self.fastlogin_conn {
                    Some(fc) => fc.lock().execute(&fl_sql, [lowercase_name])?,
                    None => conn.execute(&fl_sql, [lowercase_name])?,
                };
                a + f
            }
            AuthSchema::Authme => conn.execute(
                &format!("DELETE FROM `{}` WHERE LOWER(username) = ?1", self.authme_table),
                [lowercase_name],
            )?,
            AuthSchema::Fastlogin => conn.execute(
                &format!("DELETE FROM `{}` WHERE LOWER(Name) = ?1", self.fastlogin_table),
                [lowercase_name],
            )?,
            AuthSchema::Limboauth | AuthSchema::Auto => conn.execute(
                &format!("DELETE FROM `{}` WHERE LOWERCASENICKNAME = ?1", self.limboauth_table),
                [lowercase_name],
            )?,
            AuthSchema::Nlogin => conn.execute(
                &format!("DELETE FROM `{}` WHERE LOWER(last_name) = ?1", self.nlogin_table),
                [lowercase_name],
            )?,
        };
        Ok(n > 0)
    }

    pub fn list_all(&self) -> Result<Vec<AuthAccount>> {
        let schema = self.resolved_schema();
        let conn = self.conn.lock();
        let mut out = Vec::new();
        match schema {
            AuthSchema::Limboauth | AuthSchema::Auto => {
                let sql = format!(
                    "SELECT NICKNAME, LOWERCASENICKNAME, HASH, IP, TOTPTOKEN, REGDATE, UUID, PREMIUMUUID, LOGINIP, LOGINDATE FROM `{}`",
                    self.limboauth_table
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |r| {
                    Ok(limbo_row_to_account(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                    ))
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
            AuthSchema::AuthmeFastlogin | AuthSchema::Authme => {
                let mut seen = rustc_hash::FxHashSet::default();
                let mut names = Vec::new();
                {
                    let sql = format!("SELECT username FROM `{}`", self.authme_table);
                    let mut stmt = conn.prepare(&sql)?;
                    for r in stmt.query_map([], |r| r.get::<_, String>(0))? {
                        let n = r?;
                        if seen.insert(n.to_ascii_lowercase()) {
                            names.push(n);
                        }
                    }
                }
                if schema == AuthSchema::AuthmeFastlogin {
                    let fl_sql = format!("SELECT Name FROM `{}` WHERE Premium = 1", self.fastlogin_table);
                    let mut collect_fl = |c: &Connection| -> Result<()> {
                        let mut stmt = c.prepare(&fl_sql)?;
                        for r in stmt.query_map([], |r| r.get::<_, String>(0))? {
                            let n = r?;
                            if seen.insert(n.to_ascii_lowercase()) {
                                names.push(n);
                            }
                        }
                        Ok(())
                    };
                    match &self.fastlogin_conn {
                        Some(fc) => collect_fl(&fc.lock())?,
                        None => collect_fl(&conn)?,
                    }
                }
                drop(conn);
                for n in names {
                    if let Some(acc) = self.get_by_name(&n)? {
                        out.push(acc);
                    }
                }
            }
            AuthSchema::Fastlogin => {
                let sql = format!("SELECT Name FROM `{}`", self.fastlogin_table);
                let mut stmt = conn.prepare(&sql)?;
                let names: Vec<String> = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);
                drop(conn);
                for n in names {
                    if let Some(acc) = self.get_by_name(&n)? {
                        out.push(acc);
                    }
                }
            }
            AuthSchema::Nlogin => {
                let sql = format!(
                    "SELECT last_name, unique_id, mojang_id, bedrock_id, password, last_ip, last_seen, creation_date, email FROM `{}`",
                    self.nlogin_table
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |r| {
                    Ok(nlogin_row_to_account(
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                })?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }
}

struct AuthmeRow {
    username: String,
    realname: String,
    password: String,
    ip: Option<String>,
    lastlogin: Option<i64>,
    regdate: i64,
    regip: Option<String>,
    email: Option<String>,
    is_logged: bool,
    has_session: bool,
    totp: Option<String>,
}

struct FastLoginRow {
    uuid: Option<String>,
    name: String,
    premium: bool,
    last_ip: String,
    floodgate: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn limbo_row_to_account(
    nick: String,
    lnick: String,
    hash: String,
    ip: Option<String>,
    totp: Option<String>,
    regdate: Option<i64>,
    uuid_s: Option<String>,
    puuid_s: Option<String>,
    login_ip: Option<String>,
    login_date: Option<i64>,
) -> AuthAccount {
    let premium_uuid = puuid_s.as_deref().and_then(parse_mc_uuid);
    let is_premium = hash.is_empty() || premium_uuid.is_some();
    let uuid = uuid_s
        .as_deref()
        .and_then(parse_mc_uuid)
        .or(premium_uuid)
        .unwrap_or_else(|| offline_uuid(&nick));
    let login_ip_norm = non_empty_opt(login_ip);
    let has_session = login_ip_norm.is_some() && login_date.is_some();
    AuthAccount {
        nickname: nick,
        lowercase_nickname: lnick.to_ascii_lowercase(),
        hash,
        is_premium,
        uuid,
        premium_uuid,
        floodgate: false,
        reg_ip: ip.unwrap_or_default(),
        reg_date: regdate.unwrap_or(0),
        login_ip: login_ip_norm,
        login_date,
        has_session,
        is_logged: has_session,
        totp_secret: non_empty_opt(totp),
        email: None,
        source_schema: AuthSchema::Limboauth,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn nlogin_row_to_account(
    last_name: String,
    unique_id: String,
    mojang_id: Option<String>,
    bedrock_id: Option<String>,
    password: Option<String>,
    last_ip: Option<String>,
    last_seen: Option<i64>,
    creation_date: Option<i64>,
    email: Option<String>,
) -> AuthAccount {
    let premium_uuid = mojang_id.as_deref().and_then(parse_mc_uuid);
    let floodgate = bedrock_id.as_deref().is_some_and(|s| !s.trim().is_empty());
    let is_premium = premium_uuid.is_some();
    let uuid = premium_uuid
        .or_else(|| parse_mc_uuid(&unique_id))
        .unwrap_or_else(|| offline_uuid(&last_name));
    let login_ip_norm = non_empty_opt(last_ip);
    AuthAccount {
        nickname: last_name.clone(),
        lowercase_nickname: last_name.to_ascii_lowercase(),
        hash: password.unwrap_or_default(),
        is_premium,
        uuid,
        premium_uuid,
        floodgate,
        reg_ip: login_ip_norm.clone().unwrap_or_default(),
        reg_date: creation_date.unwrap_or(0),
        login_ip: login_ip_norm,
        login_date: last_seen,
        has_session: last_seen.is_some(),
        is_logged: false,
        totp_secret: None,
        email: non_empty_opt(email),
        source_schema: AuthSchema::Nlogin,
    }
}
