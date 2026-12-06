//! Storage backends (Memory, SQLite, MySQL/MariaDB) matching exact production
//! `advancedban_db.Punishments` and `advancedban_db.PunishmentHistory` DDLs.

use anyhow::{anyhow, Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Opts, Pool};
use parking_lot::Mutex;
use rusqlite::{params, Connection};

use crate::config::BansConfig;
use crate::model::{normalize_ab_uuid, Punishment, PunishmentType};

type MysqlPunRow = (
    i32,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

fn sanitize_ident(raw: &str) -> Result<String> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(anyhow!("invalid SQL table identifier `{raw}`"));
    }
    Ok(raw.to_owned())
}

fn trunc(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub enum BanStore {
    Memory(MemoryBanStore),
    Sqlite(SqliteBanStore),
    Mysql(MysqlBanStore),
}

impl BanStore {
    pub fn open(cfg: &BansConfig) -> Result<Self> {
        let p_tbl = sanitize_ident(&cfg.punishments_table)?;
        let h_tbl = sanitize_ident(&cfg.history_table)?;
        if !cfg.enabled || cfg.database.is_empty() || cfg.database.eq_ignore_ascii_case("memory") {
            return Ok(Self::Memory(MemoryBanStore::new()));
        }
        if let Some(path) = cfg.database.strip_prefix("sqlite:") {
            return Ok(Self::Sqlite(SqliteBanStore::open(
                path,
                p_tbl,
                h_tbl,
                cfg.should_auto_create_tables(),
            )?));
        }
        if cfg.database.starts_with("mysql://") || cfg.database.starts_with("mariadb://") {
            return Ok(Self::Mysql(MysqlBanStore::open(
                &cfg.database,
                p_tbl,
                h_tbl,
                cfg.should_auto_create_tables(),
            )?));
        }
        Err(anyhow!("unsupported bans database URL `{}`", cfg.database))
    }

    pub async fn initialize(&self) -> Result<()> {
        match self {
            Self::Memory(_) | Self::Sqlite(_) => Ok(()),
            Self::Mysql(m) => m.initialize().await,
        }
    }

    /// Insert punishment into `PunishmentHistory` (always) and `Punishments` (if active type).
    /// Returns the assigned punishment ID.
    pub async fn insert_punishment(&self, mut p: Punishment) -> Result<Punishment> {
        p.name = trunc(&p.name, 16);
        p.uuid = normalize_ab_uuid(&p.uuid);
        p.reason = trunc(&p.reason, 255);
        p.operator = trunc(&p.operator, 16);
        p.calculation = p.calculation.map(|c| trunc(&c, 50));

        match self {
            Self::Memory(m) => Ok(m.insert(p)),
            Self::Sqlite(s) => s.insert(p),
            Self::Mysql(m) => m.insert(p).await,
        }
    }

    /// Query active punishments in `Punishments` matching ANY of `keys` (case-insensitive against `uuid` or `name`).
    pub async fn find_active_for_keys(&self, keys: &[String]) -> Result<Vec<Punishment>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let norm: Vec<String> = keys.iter().map(|k| normalize_ab_uuid(k)).collect();
        match self {
            Self::Memory(m) => Ok(m.find_active(&norm)),
            Self::Sqlite(s) => s.find_active(&norm),
            Self::Mysql(m) => m.find_active(&norm).await,
        }
    }

    /// Remove an expired or revoked punishment from the active `Punishments` table by `id`.
    pub async fn delete_active_by_id(&self, id: i32) -> Result<bool> {
        match self {
            Self::Memory(m) => Ok(m.delete_active_by_id(id)),
            Self::Sqlite(s) => s.delete_active_by_id(id),
            Self::Mysql(m) => m.delete_active_by_id(id).await,
        }
    }

    /// Remove an active punishment by `id` ONLY if its `punishmentType` is in `allowed`.
    pub async fn delete_active_by_id_and_types(
        &self,
        id: i32,
        allowed: &[PunishmentType],
    ) -> Result<bool> {
        if allowed.is_empty() {
            return Ok(false);
        }
        match self {
            Self::Memory(m) => Ok(m.delete_active_by_id_and_types(id, allowed)),
            Self::Sqlite(s) => s.delete_active_by_id_and_types(id, allowed),
            Self::Mysql(m) => m.delete_active_by_id_and_types(id, allowed).await,
        }
    }

    /// Delete active punishments of matching category (`is_ban` / `is_mute` / `is_warning`) for target keys.
    pub async fn delete_active_matching<F>(&self, keys: &[String], pred: F) -> Result<usize>
    where
        F: Fn(PunishmentType) -> bool,
    {
        let active = self.find_active_for_keys(keys).await?;
        let mut removed = 0usize;
        for p in active {
            if pred(p.punishment_type) && self.delete_active_by_id(p.id).await? {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Update reason on an existing punishment ID (in both `Punishments` and `PunishmentHistory`).
    pub async fn update_reason(&self, id: i32, new_reason: &str) -> Result<bool> {
        let r = trunc(new_reason, 255);
        match self {
            Self::Memory(m) => Ok(m.update_reason(id, &r)),
            Self::Sqlite(s) => s.update_reason(id, &r),
            Self::Mysql(m) => m.update_reason(id, &r).await,
        }
    }

    /// Fetch punishment history for a player (newest first, up to `limit`).
    pub async fn get_history(&self, keys: &[String], limit: usize) -> Result<Vec<Punishment>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let norm: Vec<String> = keys.iter().map(|k| normalize_ab_uuid(k)).collect();
        match self {
            Self::Memory(m) => Ok(m.get_history(&norm, limit)),
            Self::Sqlite(s) => s.get_history(&norm, limit),
            Self::Mysql(m) => m.get_history(&norm, limit).await,
        }
    }

    /// List currently active bans/mutes (`Punishments` table, newest first).
    pub async fn list_active(&self, limit: usize) -> Result<Vec<Punishment>> {
        match self {
            Self::Memory(m) => Ok(m.list_active(limit)),
            Self::Sqlite(s) => s.list_active(limit),
            Self::Mysql(m) => m.list_active(limit).await,
        }
    }

    /// Fetch active CIDR IP-range bans (`uuid` containing `'/'` and `IP_BAN`/`TEMP_IP_BAN`).
    pub async fn find_active_cidr_bans(&self) -> Result<Vec<Punishment>> {
        match self {
            Self::Memory(m) => Ok(m.find_active_cidr_bans()),
            Self::Sqlite(s) => s.find_active_cidr_bans(),
            Self::Mysql(m) => m.find_active_cidr_bans().await,
        }
    }

    /// Count historical punishments for `keys` matching a given `calculation` layout name.
    pub async fn count_calculation(&self, keys: &[String], layout: &str) -> Result<usize> {
        let hist = self.get_history(keys, 500).await?;
        Ok(hist
            .iter()
            .filter(|p| {
                p.calculation
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(layout))
            })
            .count())
    }
}

// ---- Memory Store ----

struct MemInner {
    next_id: i32,
    active: Vec<Punishment>,
    history: Vec<Punishment>,
}

pub struct MemoryBanStore {
    inner: Mutex<MemInner>,
}

impl Default for MemoryBanStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryBanStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemInner {
                next_id: 1,
                active: Vec::new(),
                history: Vec::new(),
            }),
        }
    }

    fn insert(&self, mut p: Punishment) -> Punishment {
        let mut g = self.inner.lock();
        p.id = g.next_id;
        g.next_id += 1;
        g.history.push(p.clone());
        if p.punishment_type.persists_in_active_table() {
            g.active.push(p.clone());
        }
        p
    }

    fn matches_keys(p: &Punishment, norm_keys: &[String]) -> bool {
        let pu = p.uuid.to_ascii_lowercase();
        if norm_keys.iter().any(|k| k == &pu) {
            return true;
        }
        if p.punishment_type.is_ip_ban() {
            return false;
        }
        let pn = p.name.to_ascii_lowercase();
        norm_keys.iter().any(|k| k == &pn)
    }

    fn find_active(&self, norm_keys: &[String]) -> Vec<Punishment> {
        self.inner
            .lock()
            .active
            .iter()
            .filter(|p| Self::matches_keys(p, norm_keys))
            .cloned()
            .collect()
    }

    fn find_active_cidr_bans(&self) -> Vec<Punishment> {
        self.inner
            .lock()
            .active
            .iter()
            .filter(|p| p.punishment_type.is_ip_ban() && p.uuid.contains('/'))
            .cloned()
            .collect()
    }

    fn delete_active_by_id(&self, id: i32) -> bool {
        let mut g = self.inner.lock();
        let before = g.active.len();
        g.active.retain(|p| p.id != id);
        g.active.len() < before
    }

    fn delete_active_by_id_and_types(&self, id: i32, allowed: &[PunishmentType]) -> bool {
        let mut g = self.inner.lock();
        let before = g.active.len();
        g.active
            .retain(|p| !(p.id == id && allowed.contains(&p.punishment_type)));
        g.active.len() < before
    }

    fn update_reason(&self, id: i32, reason: &str) -> bool {
        let mut g = self.inner.lock();
        let mut hit = false;
        for p in &mut g.active {
            if p.id == id {
                p.reason = reason.to_owned();
                hit = true;
            }
        }
        for p in &mut g.history {
            if p.id == id {
                p.reason = reason.to_owned();
                hit = true;
            }
        }
        hit
    }

    fn get_history(&self, norm_keys: &[String], limit: usize) -> Vec<Punishment> {
        self.inner
            .lock()
            .history
            .iter()
            .rev()
            .filter(|p| Self::matches_keys(p, norm_keys))
            .take(limit)
            .cloned()
            .collect()
    }

    fn list_active(&self, limit: usize) -> Vec<Punishment> {
        self.inner
            .lock()
            .active
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }
}

// ---- SQLite Store ----

pub struct SqliteBanStore {
    conn: Mutex<Connection>,
    p_tbl: String,
    h_tbl: String,
}

impl SqliteBanStore {
    pub fn open(path: &str, p_tbl: String, h_tbl: String, auto_create: bool) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            Connection::open(path).with_context(|| format!("failed to open bans sqlite `{path}`"))?
        };
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        let _ = conn.pragma_update(None, "busy_timeout", 5000);

        if auto_create {
            for tbl in [&p_tbl, &h_tbl] {
                conn.execute_batch(&format!(
                    "CREATE TABLE IF NOT EXISTS `{tbl}` (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        name TEXT NOT NULL,
                        uuid TEXT DEFAULT NULL,
                        reason TEXT DEFAULT 'none',
                        operator TEXT DEFAULT NULL,
                        punishmentType TEXT NOT NULL,
                        start INTEGER DEFAULT NULL,
                        end INTEGER DEFAULT NULL,
                        calculation TEXT DEFAULT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_{tbl}_uuid ON `{tbl}` (uuid);
                    CREATE INDEX IF NOT EXISTS idx_{tbl}_name ON `{tbl}` (name);"
                ))?;
            }
        }
        Ok(Self {
            conn: Mutex::new(conn),
            p_tbl,
            h_tbl,
        })
    }

    fn row_to_punishment(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Punishment>> {
        let id: i32 = r.get(0)?;
        let name: String = r.get(1)?;
        let uuid: Option<String> = r.get(2)?;
        let reason: Option<String> = r.get(3)?;
        let operator: Option<String> = r.get(4)?;
        let ptype_str: String = r.get(5)?;
        let start: Option<i64> = r.get(6)?;
        let end: Option<i64> = r.get(7)?;
        let calc: Option<String> = r.get(8)?;
        let Some(ptype) = PunishmentType::from_db_str(&ptype_str) else {
            return Ok(None);
        };
        Ok(Some(Punishment {
            id,
            name,
            uuid: uuid.unwrap_or_default(),
            reason: reason.unwrap_or_else(|| "none".to_owned()),
            operator: operator.unwrap_or_else(|| "Console".to_owned()),
            punishment_type: ptype,
            start: start.unwrap_or(0),
            end: end.unwrap_or(-1),
            calculation: calc,
        }))
    }

    fn insert(&self, mut p: Punishment) -> Result<Punishment> {
        let conn = self.conn.lock();
        let ptype = p.punishment_type.as_db_str();
        conn.execute(
            &format!(
                "INSERT INTO `{}` (name, uuid, reason, operator, punishmentType, start, end, calculation)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                self.h_tbl
            ),
            params![
                p.name,
                p.uuid,
                p.reason,
                p.operator,
                ptype,
                p.start,
                p.end,
                p.calculation
            ],
        )?;
        let hist_id = conn.last_insert_rowid() as i32;
        if p.punishment_type.persists_in_active_table() {
            conn.execute(
                &format!(
                    "INSERT INTO `{}` (name, uuid, reason, operator, punishmentType, start, end, calculation)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    self.p_tbl
                ),
                params![
                    p.name,
                    p.uuid,
                    p.reason,
                    p.operator,
                    ptype,
                    p.start,
                    p.end,
                    p.calculation
                ],
            )?;
            p.id = conn.last_insert_rowid() as i32;
        } else {
            p.id = hist_id;
        }
        Ok(p)
    }

    fn query_by_keys(
        &self,
        tbl: &str,
        norm_keys: &[String],
        limit: usize,
        prioritize_bans: bool,
    ) -> Result<Vec<Punishment>> {
        let conn = self.conn.lock();
        let placeholders: Vec<String> = (0..norm_keys.len()).map(|i| format!("?{}", i + 1)).collect();
        let in_clause = placeholders.join(", ");
        let order_clause = if prioritize_bans {
            "CASE WHEN punishmentType IN ('BAN','TEMP_BAN','IP_BAN','TEMP_IP_BAN','MUTE','TEMP_MUTE') THEN 0 ELSE 1 END, id DESC"
        } else {
            "id DESC"
        };
        let sql = format!(
            "SELECT id, name, uuid, reason, operator, punishmentType, start, end, calculation
             FROM `{tbl}`
             WHERE LOWER(uuid) IN ({in_clause})
                OR (LOWER(name) IN ({in_clause}) AND punishmentType NOT IN ('IP_BAN', 'TEMP_IP_BAN'))
             ORDER BY {order_clause} LIMIT {limit}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn rusqlite::ToSql> =
            norm_keys.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let rows = stmt.query_map(param_refs.as_slice(), Self::row_to_punishment)?;
        let mut out = Vec::new();
        for r in rows {
            if let Some(p) = r? {
                out.push(p);
            }
        }
        Ok(out)
    }

    fn find_active(&self, norm_keys: &[String]) -> Result<Vec<Punishment>> {
        self.query_by_keys(&self.p_tbl, norm_keys, 1000, true)
    }

    fn get_history(&self, norm_keys: &[String], limit: usize) -> Result<Vec<Punishment>> {
        self.query_by_keys(&self.h_tbl, norm_keys, limit, false)
    }

    fn delete_active_by_id(&self, id: i32) -> Result<bool> {
        let n = self.conn.lock().execute(
            &format!("DELETE FROM `{}` WHERE id = ?1", self.p_tbl),
            [id],
        )?;
        Ok(n > 0)
    }

    fn delete_active_by_id_and_types(&self, id: i32, allowed: &[PunishmentType]) -> Result<bool> {
        let ph: Vec<String> = (0..allowed.len()).map(|i| format!("?{}", i + 2)).collect();
        let sql = format!(
            "DELETE FROM `{}` WHERE id = ?1 AND punishmentType IN ({})",
            self.p_tbl,
            ph.join(", ")
        );
        let type_strs: Vec<&str> = allowed.iter().map(|t| t.as_db_str()).collect();
        let mut param_refs: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(1 + type_strs.len());
        param_refs.push(&id);
        for s in &type_strs {
            param_refs.push(s);
        }
        let n = self.conn.lock().execute(&sql, param_refs.as_slice())?;
        Ok(n > 0)
    }

    fn update_reason(&self, id: i32, reason: &str) -> Result<bool> {
        let conn = self.conn.lock();
        let active_meta: Option<(Option<String>, Option<i64>, String)> = conn
            .query_row(
                &format!("SELECT uuid, start, punishmentType FROM `{}` WHERE id = ?1", self.p_tbl),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let a = conn.execute(
            &format!("UPDATE `{}` SET reason = ?1 WHERE id = ?2", self.p_tbl),
            params![reason, id],
        )?;
        let b = if let Some((uuid, start, ptype)) = active_meta {
            conn.execute(
                &format!(
                    "UPDATE `{}` SET reason = ?1 WHERE uuid = ?2 AND start = ?3 AND punishmentType = ?4",
                    self.h_tbl
                ),
                params![reason, uuid, start, ptype],
            )?
        } else {
            conn.execute(
                &format!("UPDATE `{}` SET reason = ?1 WHERE id = ?2", self.h_tbl),
                params![reason, id],
            )?
        };
        Ok(a + b > 0)
    }

    fn list_active(&self, limit: usize) -> Result<Vec<Punishment>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, uuid, reason, operator, punishmentType, start, end, calculation
             FROM `{}` ORDER BY id DESC LIMIT {limit}",
            self.p_tbl
        ))?;
        let rows = stmt.query_map([], Self::row_to_punishment)?;
        let mut out = Vec::new();
        for r in rows {
            if let Some(p) = r? {
                out.push(p);
            }
        }
        Ok(out)
    }

    fn find_active_cidr_bans(&self) -> Result<Vec<Punishment>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, name, uuid, reason, operator, punishmentType, start, end, calculation
             FROM `{}` WHERE uuid LIKE '%/%' AND punishmentType IN ('IP_BAN', 'TEMP_IP_BAN')
             ORDER BY id DESC LIMIT 500",
            self.p_tbl
        ))?;
        let rows = stmt.query_map([], Self::row_to_punishment)?;
        let mut out = Vec::new();
        for r in rows {
            if let Some(p) = r? {
                out.push(p);
            }
        }
        Ok(out)
    }
}

// ---- MySQL / MariaDB Store (Exact `advancedban_db` DDL) ----

pub struct MysqlBanStore {
    pool: Pool,
    p_tbl: String,
    h_tbl: String,
    auto_create: bool,
}

impl MysqlBanStore {
    pub fn open(url: &str, p_tbl: String, h_tbl: String, auto_create: bool) -> Result<Self> {
        let norm = url.replacen("mariadb://", "mysql://", 1);
        let opts = Opts::from_url(&norm).context("invalid MySQL/MariaDB bans database URL")?;
        Ok(Self {
            pool: Pool::new(opts),
            p_tbl,
            h_tbl,
            auto_create,
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        let _: Option<i32> = conn.query_first("SELECT 1").await?;
        if self.auto_create {
            for tbl in [&self.p_tbl, &self.h_tbl] {
                conn.query_drop(format!(
                    "CREATE TABLE IF NOT EXISTS `{tbl}` (
                        `id` int(11) NOT NULL AUTO_INCREMENT,
                        `name` varchar(16) NOT NULL,
                        `uuid` varchar(45) DEFAULT NULL,
                        `reason` varchar(255) DEFAULT 'none',
                        `operator` varchar(16) DEFAULT NULL,
                        `punishmentType` varchar(16) NOT NULL,
                        `start` bigint(20) DEFAULT NULL,
                        `end` bigint(20) DEFAULT NULL,
                        `calculation` varchar(50) DEFAULT NULL,
                        PRIMARY KEY (`id`)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_general_ci"
                ))
                .await?;
            }
        }
        tracing::info!(
            punishments = %self.p_tbl,
            history = %self.h_tbl,
            "beichen-bans MySQL/MariaDB storage connected"
        );
        Ok(())
    }

    fn tuple_to_punishment(row: MysqlPunRow) -> Option<Punishment> {
        let (id, name, uuid, reason, operator, ptype_str, start, end, calc) = row;
        let ptype = PunishmentType::from_db_str(&ptype_str)?;
        Some(Punishment {
            id,
            name,
            uuid: uuid.unwrap_or_default(),
            reason: reason.unwrap_or_else(|| "none".to_owned()),
            operator: operator.unwrap_or_else(|| "Console".to_owned()),
            punishment_type: ptype,
            start: start.unwrap_or(0),
            end: end.unwrap_or(-1),
            calculation: calc,
        })
    }

    async fn insert(&self, mut p: Punishment) -> Result<Punishment> {
        let mut conn = self.pool.get_conn().await?;
        let ptype = p.punishment_type.as_db_str();
        conn.exec_drop(
            format!(
                "INSERT INTO `{}` (`name`, `uuid`, `reason`, `operator`, `punishmentType`, `start`, `end`, `calculation`)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                self.h_tbl
            ),
            (
                &p.name,
                &p.uuid,
                &p.reason,
                &p.operator,
                ptype,
                p.start,
                p.end,
                &p.calculation,
            ),
        )
        .await?;
        let hist_id = conn.last_insert_id().unwrap_or(0) as i32;

        if p.punishment_type.persists_in_active_table() {
            conn.exec_drop(
                format!(
                    "INSERT INTO `{}` (`name`, `uuid`, `reason`, `operator`, `punishmentType`, `start`, `end`, `calculation`)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    self.p_tbl
                ),
                (
                    &p.name,
                    &p.uuid,
                    &p.reason,
                    &p.operator,
                    ptype,
                    p.start,
                    p.end,
                    &p.calculation,
                ),
            )
            .await?;
            p.id = conn.last_insert_id().unwrap_or(hist_id as u64) as i32;
        } else {
            p.id = hist_id;
        }
        Ok(p)
    }

    async fn query_by_keys(
        &self,
        tbl: &str,
        norm_keys: &[String],
        limit: usize,
        prioritize_bans: bool,
    ) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let ph = vec!["?"; norm_keys.len()].join(", ");
        let order_clause = if prioritize_bans {
            "CASE WHEN `punishmentType` IN ('BAN','TEMP_BAN','IP_BAN','TEMP_IP_BAN','MUTE','TEMP_MUTE') THEN 0 ELSE 1 END, `id` DESC"
        } else {
            "`id` DESC"
        };
        let sql = format!(
            "SELECT `id`, `name`, `uuid`, `reason`, `operator`, `punishmentType`, `start`, `end`, `calculation`
             FROM `{tbl}`
             WHERE LOWER(`uuid`) IN ({ph})
                OR (LOWER(`name`) IN ({ph}) AND `punishmentType` NOT IN ('IP_BAN', 'TEMP_IP_BAN'))
             ORDER BY {order_clause} LIMIT {limit}"
        );
        let mut args: Vec<mysql_async::Value> = Vec::with_capacity(norm_keys.len() * 2);
        for k in norm_keys {
            args.push(mysql_async::Value::from(k.as_str()));
        }
        for k in norm_keys {
            args.push(mysql_async::Value::from(k.as_str()));
        }
        let rows: Vec<MysqlPunRow> = conn.exec(sql, mysql_async::Params::Positional(args)).await?;
        Ok(rows.into_iter().filter_map(Self::tuple_to_punishment).collect())
    }

    async fn find_active(&self, norm_keys: &[String]) -> Result<Vec<Punishment>> {
        self.query_by_keys(&self.p_tbl, norm_keys, 1000, true).await
    }

    async fn get_history(&self, norm_keys: &[String], limit: usize) -> Result<Vec<Punishment>> {
        self.query_by_keys(&self.h_tbl, norm_keys, limit, false).await
    }

    async fn delete_active_by_id(&self, id: i32) -> Result<bool> {
        let mut conn = self.pool.get_conn().await?;
        conn.exec_drop(format!("DELETE FROM `{}` WHERE `id` = ?", self.p_tbl), (id,))
            .await?;
        Ok(conn.affected_rows() > 0)
    }

    async fn delete_active_by_id_and_types(
        &self,
        id: i32,
        allowed: &[PunishmentType],
    ) -> Result<bool> {
        let mut conn = self.pool.get_conn().await?;
        let ph = vec!["?"; allowed.len()].join(", ");
        let sql = format!(
            "DELETE FROM `{}` WHERE `id` = ? AND `punishmentType` IN ({ph})",
            self.p_tbl
        );
        let mut args: Vec<mysql_async::Value> = Vec::with_capacity(1 + allowed.len());
        args.push(mysql_async::Value::from(id));
        for t in allowed {
            args.push(mysql_async::Value::from(t.as_db_str()));
        }
        conn.exec_drop(sql, mysql_async::Params::Positional(args))
            .await?;
        Ok(conn.affected_rows() > 0)
    }

    async fn update_reason(&self, id: i32, reason: &str) -> Result<bool> {
        let mut conn = self.pool.get_conn().await?;
        let active_meta: Option<(Option<String>, Option<i64>, String)> = conn
            .exec_first(
                format!(
                    "SELECT `uuid`, `start`, `punishmentType` FROM `{}` WHERE `id` = ?",
                    self.p_tbl
                ),
                (id,),
            )
            .await?;
        conn.exec_drop(
            format!("UPDATE `{}` SET `reason` = ? WHERE `id` = ?", self.p_tbl),
            (reason, id),
        )
        .await?;
        let a = conn.affected_rows();
        if let Some((uuid, start, ptype)) = active_meta {
            conn.exec_drop(
                format!(
                    "UPDATE `{}` SET `reason` = ? WHERE `uuid` = ? AND `start` = ? AND `punishmentType` = ?",
                    self.h_tbl
                ),
                (reason, uuid, start, ptype),
            )
            .await?;
        } else {
            conn.exec_drop(
                format!("UPDATE `{}` SET `reason` = ? WHERE `id` = ?", self.h_tbl),
                (reason, id),
            )
            .await?;
        }
        let b = conn.affected_rows();
        Ok(a + b > 0)
    }

    async fn list_active(&self, limit: usize) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let rows: Vec<MysqlPunRow> = conn
            .query(format!(
                "SELECT `id`, `name`, `uuid`, `reason`, `operator`, `punishmentType`, `start`, `end`, `calculation`
                 FROM `{}` ORDER BY `id` DESC LIMIT {limit}",
                self.p_tbl
            ))
            .await?;
        Ok(rows.into_iter().filter_map(Self::tuple_to_punishment).collect())
    }

    async fn find_active_cidr_bans(&self) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let rows: Vec<MysqlPunRow> = conn
            .query(format!(
                "SELECT `id`, `name`, `uuid`, `reason`, `operator`, `punishmentType`, `start`, `end`, `calculation`
                 FROM `{}` WHERE `uuid` LIKE '%/%' AND `punishmentType` IN ('IP_BAN', 'TEMP_IP_BAN')
                 ORDER BY `id` DESC LIMIT 500",
                self.p_tbl
            ))
            .await?;
        Ok(rows.into_iter().filter_map(Self::tuple_to_punishment).collect())
    }
}
