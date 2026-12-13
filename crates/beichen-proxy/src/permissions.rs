//! Native LuckPerms permission resolver for `beichenmc-proxy`.
//!
//! Reads the exact LuckPerms MySQL OR SQLite schema (`luckperms_players`,
//! `luckperms_user_permissions`, `luckperms_groups`, `luckperms_group_permissions`,
//! `luckperms_messenger`) OR static TOML config, with:
//! - Recursive group inheritance resolved in **LuckPerms `weight.<N>` order** (higher weight wins!)
//! - Wildcard matching (`*`, `a.b.*`), explicit negation (`-node` / `value = 0`)
//! - **LuckPerms shorthand expansion** (`a.b.(c|d)`, `a.b.(1-3)`) and **`r=<regex>`** permission nodes
//! - Expiry checks, `server` + `contexts` JSON filtering, `luckperms_messenger` polling,
//!   Redis Pub/Sub instant reload, and live `SIGHUP` static-config hot-reload!

use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use parking_lot::{Mutex, RwLock, RwLockReadGuard};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::config::LuckPermsConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PermNode {
    permission: String,
    value: bool,
    expiry: i64,
    server: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct LpCache {
    /// `group_name -> nodes`
    groups: FxHashMap<String, Vec<PermNode>>,
    /// `uuid -> (primary_group, nodes)`
    users_by_uuid: FxHashMap<Uuid, (String, Vec<PermNode>)>,
    /// `lowercase_username -> uuid`
    name_to_uuid: FxHashMap<String, Uuid>,
    /// Static username/uuid overrides from TOML config
    static_users: FxHashMap<String, Vec<PermNode>>,
    /// Static group overrides from TOML config (preserved across DB syncs)
    static_groups: FxHashMap<String, Vec<PermNode>>,
}

pub struct PermissionService {
    cfg: RwLock<LuckPermsConfig>,
    cache: RwLock<LpCache>,
    mysql: Option<mysql_async::Pool>,
    sqlite: Option<Mutex<rusqlite::Connection>>,
    last_messenger_id: AtomicI32,
    last_revision: AtomicU64,
    last_refresh: AtomicI64,
    refresh_lock: tokio::sync::Mutex<()>,
    /// Bumped when the resolved permission cache actually changes
    /// (DB sync / SQLite reload / Redis reloads riding `sync_from_db`,
    /// explicit static hot-reload, or a temporary node's expiry
    /// boundary passing — see `next_expiry`), never for a no-change
    /// re-sync. Proxy sessions watch it to re-announce command roots
    /// when a mid-session LuckPerms change lands; an in-memory counter
    /// only, no polling.
    generation: AtomicU64,
    /// Epoch seconds of the earliest still-live expiry in the current
    /// cache that applies to this proxy's server context (`0` = none).
    /// Temporary nodes already stop applying at evaluation time once
    /// expired; this only drives the one `generation` bump at the
    /// boundary so sessions re-filter their announced command tree
    /// without a relog. Recomputed on every cache install.
    next_expiry: AtomicI64,
    /// Serializes expiry rollovers in `generation()` so concurrent
    /// session polls bump the generation exactly once per boundary.
    expiry_rollover: Mutex<()>,
    /// Players currently vanished on a backend, as reported over the
    /// backend→proxy `beichen:vanish` channel (see
    /// `crate::commands::can_see_hidden`). Proxy-global by uuid: roster
    /// listings filter these out for viewers without vanish-see. Each
    /// entry is tagged with the owning proxy session id so a replaced
    /// session's late cleanup can never clear a newer owner's state.
    hidden: RwLock<FxHashMap<Uuid, u64>>,
}

/// One coherent read snapshot of the permission cache plus the config
/// values resolution depends on. Holding the cache read guard for a
/// whole multi-check evaluation (e.g. a session's live-refresh pass:
/// bypass check + group list + announced roots) means every answer in
/// the pass comes from the same cache install, never a mix straddling
/// a mid-session sync. Lock order matches the rest of the service:
/// config is read (and released) before the cache guard is taken.
pub struct PermissionSnapshot<'a> {
    cache: RwLockReadGuard<'a, LpCache>,
    enabled: bool,
    ctx_srv: String,
    default_group: String,
}

impl PermissionSnapshot<'_> {
    pub fn check_permission(
        &self,
        uuid: Uuid,
        username: &str,
        permission: &str,
    ) -> Option<bool> {
        if !self.enabled {
            return None;
        }
        check_permission_in(
            &self.cache,
            uuid,
            username,
            permission,
            now_unix_secs(),
            &self.ctx_srv,
            &self.default_group,
        )
    }

    pub fn has_permission(&self, uuid: Uuid, username: &str, permission: &str) -> bool {
        self.check_permission(uuid, username, permission)
            .unwrap_or(false)
    }

    /// Explicit negations deny even if another alias is granted.
    pub fn has_any_permission(&self, uuid: Uuid, username: &str, perms: &[&str]) -> bool {
        let mut allowed = false;
        for perm in perms {
            match self.check_permission(uuid, username, perm) {
                Some(false) => return false,
                Some(true) => allowed = true,
                None => {}
            }
        }
        allowed
    }

    /// Inherited groups, highest `weight.<N>` first (mirrors
    /// `PermissionService::user_groups`, including its not gated on
    /// `enabled` behaviour for PlHide-style consumers).
    pub fn user_groups(&self, uuid: Uuid, username: &str) -> Vec<(i32, String)> {
        let mut sorted = resolve_weighted_groups(
            &self.cache,
            uuid,
            username,
            &self.default_group,
            now_unix_secs(),
            &self.ctx_srv,
        );
        sorted.reverse();
        sorted
    }
}

impl PermissionService {
    pub fn new(cfg: LuckPermsConfig) -> Result<Self> {
        let mysql = if cfg.database.starts_with("mysql://") || cfg.database.starts_with("mariadb://")
        {
            let url = cfg
                .database
                .strip_prefix("mariadb://")
                .map(|r| format!("mysql://{r}"))
                .unwrap_or_else(|| cfg.database.clone());
            let opts = mysql_async::Opts::from_url(&url).context("invalid LuckPerms MySQL URL")?;
            Some(mysql_async::Pool::new(opts))
        } else {
            None
        };

        let sqlite = if let Some(path) = cfg.database.strip_prefix("sqlite:") {
            let conn = rusqlite::Connection::open(path)
                .with_context(|| format!("failed to open LuckPerms SQLite db {path}"))?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS luckperms_players (
                    uuid VARCHAR(36) PRIMARY KEY,
                    username VARCHAR(16) NOT NULL,
                    primary_group VARCHAR(36) NOT NULL
                );
                CREATE TABLE IF NOT EXISTS luckperms_user_permissions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    uuid VARCHAR(36) NOT NULL,
                    permission VARCHAR(200) NOT NULL,
                    value INTEGER NOT NULL,
                    server VARCHAR(36) NOT NULL DEFAULT 'global',
                    world VARCHAR(64) NOT NULL DEFAULT 'global',
                    expiry INTEGER NOT NULL DEFAULT 0,
                    contexts VARCHAR(200) NOT NULL DEFAULT '{}'
                );
                CREATE TABLE IF NOT EXISTS luckperms_group_permissions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name VARCHAR(36) NOT NULL,
                    permission VARCHAR(200) NOT NULL,
                    value INTEGER NOT NULL,
                    server VARCHAR(36) NOT NULL DEFAULT 'global',
                    world VARCHAR(64) NOT NULL DEFAULT 'global',
                    expiry INTEGER NOT NULL DEFAULT 0,
                    contexts VARCHAR(200) NOT NULL DEFAULT '{}'
                );",
            )?;
            Some(Mutex::new(conn))
        } else {
            None
        };

        let mut cache = LpCache::default();
        load_static_into_cache(&cfg, &mut cache);

        let svc = Self {
            cfg: RwLock::new(cfg),
            cache: RwLock::new(cache),
            mysql,
            sqlite,
            last_messenger_id: AtomicI32::new(0),
            last_revision: AtomicU64::new(0),
            last_refresh: AtomicI64::new(0),
            refresh_lock: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            next_expiry: AtomicI64::new(0),
            expiry_rollover: Mutex::new(()),
            hidden: RwLock::new(FxHashMap::default()),
        };
        if svc.sqlite.is_some() {
            let _ = svc.sync_from_sqlite();
        }
        Ok(svc)
    }

    /// Hot-reload static groups/users and context settings on `SIGHUP` / `/proxy reload`.
    /// An explicit operator reload always bumps the generation (even
    /// when the static entries happen to be identical) so sessions
    /// re-check visibility against the new config/context.
    pub fn reload_config(&self, new_cfg: LuckPermsConfig) {
        let ctx_srv = new_cfg.server_context.to_ascii_lowercase();
        *self.cfg.write() = new_cfg.clone();
        let next_expiry = {
            let mut cache = self.cache.write();
            // Remove previous static entries and reload fresh ones while keeping live DB rows
            cache.static_users.clear();
            cache.static_groups.clear();
            load_static_into_cache(&new_cfg, &mut cache);
            compute_next_expiry(&cache, &ctx_srv, now_unix_secs())
        };
        self.next_expiry.store(next_expiry, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Take a coherent snapshot of the cache + resolution config.
    pub fn snapshot(&self) -> PermissionSnapshot<'_> {
        let (enabled, ctx_srv, default_group) = {
            let cfg = self.cfg.read();
            (
                cfg.enabled,
                cfg.server_context.to_ascii_lowercase(),
                cfg.default_group.to_ascii_lowercase(),
            )
        };
        PermissionSnapshot {
            cache: self.cache.read(),
            enabled,
            ctx_srv,
            default_group,
        }
    }

    /// Install a freshly built cache snapshot, bumping the generation
    /// only when the resolved content actually changed. DB polls that
    /// re-read unchanged tables (SQLite every poll tick, a Redis
    /// notification racing a messenger poll, …) therefore never make
    /// sessions re-filter their command trees. Returns whether the
    /// cache changed. `ctx_srv` is the (lowercased) server context the
    /// snapshot was built under, for the expiry-boundary tracking.
    fn install_cache(&self, mut next: LpCache, ctx_srv: &str) -> bool {
        canonicalize_cache(&mut next);
        let (changed, next_expiry) = {
            let mut cur = self.cache.write();
            let changed = *cur != next;
            if changed {
                *cur = next;
            }
            (changed, compute_next_expiry(&cur, ctx_srv, now_unix_secs()))
        };
        self.next_expiry.store(next_expiry, Ordering::Relaxed);
        if changed {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
        changed
    }

    /// Monotonic counter bumped whenever the resolved permission cache
    /// changes (see `install_cache`) or a temporary node's expiry
    /// boundary passes. Sessions compare it against their last-seen
    /// value to refresh announced command roots mid-session, so a
    /// temporary grant expiring is reflected without a relog: this
    /// getter performs the (serialised, once-per-boundary) rollover
    /// when the earliest live expiry in the cache has passed.
    pub fn generation(&self) -> u64 {
        self.rollover_expired_permissions();
        self.generation.load(Ordering::Relaxed)
    }

    fn rollover_expired_permissions(&self) {
        let due = self.next_expiry.load(Ordering::Relaxed);
        if due == 0 || due > now_unix_secs() {
            return;
        }
        let _guard = self.expiry_rollover.lock();
        let now = now_unix_secs();
        let due = self.next_expiry.load(Ordering::Relaxed);
        if due == 0 || due > now {
            return;
        }
        // Config first (released), then cache — the same lock order as
        // `snapshot()`/`reload_config`, and this path never holds the
        // cache guard while taking the config lock.
        let ctx_srv = self.cfg.read().server_context.to_ascii_lowercase();
        let next_expiry = compute_next_expiry(&self.cache.read(), &ctx_srv, now);
        self.next_expiry.store(next_expiry, Ordering::Relaxed);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a backend-reported vanish for `uuid`, owned by proxy
    /// session `session_id` (the session the report arrived on, which
    /// the caller binds to the subject's own session).
    pub fn set_hidden(&self, uuid: Uuid, session_id: u64) {
        self.hidden.write().insert(uuid, session_id);
    }

    /// Record a backend-reported unvanish for `uuid`. Only the owning
    /// session may clear its own entry — a stale session's late report
    /// is ignored.
    pub fn set_visible(&self, uuid: Uuid, session_id: u64) {
        let mut set = self.hidden.write();
        if set.get(&uuid) == Some(&session_id) {
            set.remove(&uuid);
        }
    }

    /// Whether `uuid` is currently reported vanished on its backend.
    pub fn is_hidden(&self, uuid: Uuid) -> bool {
        self.hidden.read().contains_key(&uuid)
    }

    /// Forget vanish state for `uuid` if `session_id` owns the entry
    /// (disconnect / backend switch; the backend re-reports on join if
    /// the player is still vanished). A replaced session unregistering
    /// late cannot clear the newer owner's entry.
    pub fn clear_hidden(&self, uuid: Uuid, session_id: u64) {
        self.set_visible(uuid, session_id);
    }

    /// Refresh permissions from MySQL or SQLite (called at startup and whenever `luckperms_messenger` advances).
    pub async fn sync_from_db(&self) -> Result<()> {
        self.sync_from_db_inner().await?;
        Ok(())
    }

    /// Inner sync returning whether the installed cache actually
    /// changed (expired nodes stay in the snapshot and are filtered
    /// at evaluation time; a pure expiry passage is signalled via
    /// the generation rollover instead of a cache change).
    async fn sync_from_db_inner(&self) -> Result<bool> {
        if self.sqlite.is_some() {
            return self.sync_from_sqlite();
        }
        let Some(pool) = &self.mysql else {
            return Ok(false);
        };
        let cfg = self.cfg.read().clone();
        let ctx_srv = cfg.server_context.to_ascii_lowercase();
        let mut conn = pool.get_conn().await?;

        // Do not install a slow Redis refresh over a newer poll result.
        let _guard = self.refresh_lock.lock().await;
        conn.query_drop("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY").await?;

        let mut next = LpCache::default();
        load_static_into_cache(&cfg, &mut next);
        // The messenger mark is only stored after a successful install
        // below, so a failed/aborted read can never swallow an update.
        let reads: Result<(Option<i32>, Option<u64>)> = async {
            let revision = mysql_revision(&mut conn).await?;
            let max_msg: Option<i32> = conn
                .query_first("SELECT COALESCE(MAX(id), 0) FROM luckperms_messenger")
                .await
                .unwrap_or(None);

            let g_rows: Vec<(String, String, i8, String, i64, String)> = conn
                .query(
                    "SELECT name, permission, value, server, expiry, COALESCE(contexts, '{}') \
                     FROM luckperms_group_permissions WHERE world IN ('global', '')",
                )
                .await?;
            for (name, permission, value, server, expiry, contexts) in g_rows {
                let Some(eff_server) = resolve_effective_server(&server, &contexts) else { continue };
                push_expanded_node(
                    next.groups.entry(name.to_ascii_lowercase()).or_default(),
                    &permission,
                    value != 0,
                    expiry,
                    &eff_server,
                );
            }

            let p_rows: Vec<(String, String, String)> = conn
                .query("SELECT uuid, username, primary_group FROM luckperms_players")
                .await?;
            for (u_str, uname, pgroup) in p_rows {
                if let Ok(uuid) = Uuid::parse_str(&u_str) {
                    next.name_to_uuid.insert(uname.to_ascii_lowercase(), uuid);
                    next.users_by_uuid
                        .entry(uuid)
                        .or_insert_with(|| (pgroup.to_ascii_lowercase(), Vec::new()));
                }
            }

            let u_rows: Vec<(String, String, i8, String, i64, String)> = conn
                .query(
                    "SELECT uuid, permission, value, server, expiry, COALESCE(contexts, '{}') \
                     FROM luckperms_user_permissions WHERE world IN ('global', '')",
                )
                .await?;
            for (u_str, permission, value, server, expiry, contexts) in u_rows {
                if let Ok(uuid) = Uuid::parse_str(&u_str) {
                    let Some(eff_server) = resolve_effective_server(&server, &contexts) else { continue };
                    let entry = next
                        .users_by_uuid
                        .entry(uuid)
                        .or_insert_with(|| (cfg.default_group.to_ascii_lowercase(), Vec::new()));
                    push_expanded_node(&mut entry.1, &permission, value != 0, expiry, &eff_server);
                }
            }
            Ok((max_msg, revision))
        }
        .await;

        match reads {
            Ok((captured_msg, revision)) => {
                conn.query_drop("COMMIT").await?;
                let changed = self.install_cache(next, &ctx_srv);
                self.last_refresh.store(now_unix_secs(), Ordering::Relaxed);
                if let Some(revision) = revision {
                    self.last_revision.store(revision, Ordering::Relaxed);
                }
                if let Some(mid) = captured_msg {
                    self.last_messenger_id.store(mid, Ordering::Relaxed);
                }
                Ok(changed)
            }
            Err(e) => {
                let _ = conn.query_drop("ROLLBACK").await;
                Err(e)
            }
        }
    }

    fn sync_from_sqlite(&self) -> Result<bool> {
        let Some(db) = &self.sqlite else {
            return Ok(false);
        };
        let cfg = self.cfg.read().clone();
        let ctx_srv = cfg.server_context.to_ascii_lowercase();
        let conn = db.lock();
        // One coherent snapshot across an external LuckPerms process
        // writing this file mid-sync: all three reads see the same
        // committed state. Best effort — if BEGIN fails we still read.
        let in_tx = conn.execute_batch("BEGIN DEFERRED").is_ok();
        let mut next = LpCache::default();
        load_static_into_cache(&cfg, &mut next);

        if let Ok(mut stmt) = conn.prepare(
            "SELECT name, permission, value, server, expiry, COALESCE(contexts, '{}') \
             FROM luckperms_group_permissions WHERE world IN ('global', '')",
        ) {
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row in rows.flatten() {
                let (name, permission, value, server, expiry, contexts) = row;
                let Some(eff_server) = resolve_effective_server(&server, &contexts) else { continue };
                push_expanded_node(
                    next.groups.entry(name.to_ascii_lowercase()).or_default(),
                    &permission,
                    value != 0,
                    expiry,
                    &eff_server,
                );
            }
        }

        if let Ok(mut stmt) =
            conn.prepare("SELECT uuid, username, primary_group FROM luckperms_players")
        {
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows.flatten() {
                let (u_str, uname, pgroup) = row;
                if let Ok(uuid) = Uuid::parse_str(&u_str) {
                    next.name_to_uuid.insert(uname.to_ascii_lowercase(), uuid);
                    next.users_by_uuid
                        .entry(uuid)
                        .or_insert_with(|| (pgroup.to_ascii_lowercase(), Vec::new()));
                }
            }
        }

        if let Ok(mut stmt) = conn.prepare(
            "SELECT uuid, permission, value, server, expiry, COALESCE(contexts, '{}') \
             FROM luckperms_user_permissions WHERE world IN ('global', '')",
        ) {
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row in rows.flatten() {
                let (u_str, permission, value, server, expiry, contexts) = row;
                if let Ok(uuid) = Uuid::parse_str(&u_str) {
                    let Some(eff_server) = resolve_effective_server(&server, &contexts) else { continue };
                    let entry = next
                        .users_by_uuid
                        .entry(uuid)
                        .or_insert_with(|| (cfg.default_group.to_ascii_lowercase(), Vec::new()));
                    push_expanded_node(&mut entry.1, &permission, value != 0, expiry, &eff_server);
                }
            }
        }

        if in_tx && conn.execute_batch("COMMIT").is_err() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        drop(conn);
        Ok(self.install_cache(next, &ctx_srv))
    }

    /// Lightweight poll for live `/lp` updates from backends. MySQL:
    /// syncs when the `luckperms_messenger` high-water mark moved in
    /// either direction (`!=`, so a truncated/reset messenger table
    /// also resyncs instead of wedging forever). SQLite: the backend
    /// shares this file and writes no messenger rows, so re-read it.
    /// Returns whether the installed cache actually changed.
    pub async fn poll_messenger(&self) -> Result<bool> {
        if self.sqlite.is_some() {
            return self.sync_from_sqlite();
        }
        let Some(pool) = &self.mysql else {
            return Ok(false);
        };
        let mut conn = pool.get_conn().await?;
        let max_msg: Option<i32> = conn
            .query_first("SELECT COALESCE(MAX(id), 0) FROM luckperms_messenger")
            .await
            .unwrap_or(None);
        let revision = mysql_revision(&mut conn).await?;
        drop(conn);
        // Paper publishes messenger rows; native prepared operations
        // advance a revision in the same transaction. An infrequent full
        // read also covers external writers without either channel.
        if max_msg.is_some_and(|mid| mid != self.last_messenger_id.load(Ordering::Relaxed))
            || revision.is_some_and(|r| r != self.last_revision.load(Ordering::Relaxed))
            || now_unix_secs().saturating_sub(self.last_refresh.load(Ordering::Relaxed)) >= 300
        {
            return self.sync_from_db_inner().await;
        }
        Ok(false)
    }

    /// Upsert `luckperms_players (uuid, username, primary_group)` on player join
    /// (matches LuckPerms-Velocity so usernames stay fresh in the shared DB!).
    pub async fn record_player_join(&self, uuid: Uuid, username: &str) {
        let (sync_on_join, default_group) = {
            let cfg = self.cfg.read();
            (cfg.sync_player_on_join, cfg.default_group.clone())
        };
        {
            let mut cache = self.cache.write();
            cache
                .name_to_uuid
                .insert(username.to_ascii_lowercase(), uuid);
            cache
                .users_by_uuid
                .entry(uuid)
                .or_insert_with(|| (default_group.to_ascii_lowercase(), Vec::new()));
        }
        if !sync_on_join {
            return;
        }
        let u_str = uuid.hyphenated().to_string();
        let lower = username.to_ascii_lowercase();
        if let Some(ref db) = self.sqlite {
            let _ = db.lock().execute(
                "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, ?2, ?3)
                 ON CONFLICT(uuid) DO UPDATE SET username = excluded.username",
                rusqlite::params![&u_str, &lower, &default_group],
            );
            return;
        }
        if let Some(ref pool) = self.mysql
            && let Ok(mut conn) = pool.get_conn().await
        {
            let _ = conn
                .exec_drop(
                    "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?, ?, ?) \
                     ON DUPLICATE KEY UPDATE username = VALUES(username)",
                    (&u_str, &lower, &default_group),
                )
                .await;
        }
    }

    /// Look up a cached UUID for an offline player username from `luckperms_players`.
    pub fn lookup_uuid_by_name(&self, username: &str) -> Option<Uuid> {
        self.cache
            .read()
            .name_to_uuid
            .get(&username.to_ascii_lowercase())
            .copied()
    }

    /// Run a lightweight pure-Tokio RESP2 Redis `SUBSCRIBE` loop that triggers `sync_from_db()`
    /// immediately whenever LuckPerms publishes an update over Redis!
    pub async fn run_redis_subscriber(
        &self,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) {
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
                tracing::error!(err = %e, "refusing insecure LuckPerms Redis subscriber");
                return;
            }
        };

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            match self
                .redis_subscribe_once(&addr, password.as_deref(), &channel, &mut shutdown_rx)
                .await
            {
                Ok(()) => break,
                Err(e) => {
                    tracing::warn!(addr = %addr, err = %e, "LuckPerms Redis subscriber disconnected; reconnecting in 5s");
                    tokio::select! {
                        _ = shutdown_rx.changed() => break,
                        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {}
                    }
                }
            }
        }
    }

    async fn redis_subscribe_once(
        &self,
        addr: &str,
        password: Option<&str>,
        channel: &str,
        shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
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
        tracing::info!(addr = %addr, channel = %channel, "LuckPerms Redis pub/sub subscribed");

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
                    if trimmed == "message" {
                        if let Err(e) = self.sync_from_db().await {
                            tracing::warn!(err = %e, "LuckPerms Redis-triggered DB sync failed");
                        } else {
                            tracing::debug!("LuckPerms permissions refreshed via Redis pub/sub");
                        }
                    }
                }
            }
        }
    }

    /// Return all inherited LuckPerms groups for `(uuid, username)`, sorted by **descending `weight.<N>`**
    /// (highest-priority group first — used by PlHide per-group rules!).
    /// Evaluated under one cache snapshot; see `PermissionSnapshot`.
    pub fn user_groups(&self, uuid: Uuid, username: &str) -> Vec<(i32, String)> {
        self.snapshot().user_groups(uuid, username)
    }

    /// Evaluate whether player `(uuid, username)` holds `permission` (e.g. `"beichen.proxy.send"`).
    /// Fails closed (`false`) when `luckperms.enabled = false` so disabling LP never grants admin perms.
    /// Temporary nodes stop applying the moment their expiry passes,
    /// even before the next DB sync.
    pub fn has_permission(&self, uuid: Uuid, username: &str, permission: &str) -> bool {
        self.snapshot().has_permission(uuid, username, permission)
    }

    /// Evaluate whether player `(uuid, username)` holds ANY permission in `perms`,
    /// respecting explicit negations (`Some(false)` denies even if another alias is granted).
    /// All aliases are checked against one cache snapshot.
    pub fn has_any_permission(&self, uuid: Uuid, username: &str, perms: &[&str]) -> bool {
        self.snapshot().has_any_permission(uuid, username, perms)
    }

    /// Tristate permission evaluation (`Some(true)` = explicitly granted, `Some(false)` = explicitly
    /// negated via `-node` / `value = 0`, `None` = unset), honoring LuckPerms `weight.<N>` order,
    /// wildcard matching, shorthand expansion, and `r=<regex>` nodes!
    pub fn check_permission(&self, uuid: Uuid, username: &str, permission: &str) -> Option<bool> {
        self.snapshot().check_permission(uuid, username, permission)
    }
}

/// Semantic precedence of one node in an evaluation, strongest key
/// first (mirroring beichen-perms `cmp_nodes` within a holder):
/// holder priority (user > higher-weight group > lower-weight
/// group), then context specificity (a node scoped to this server
/// beats a global one), then temporary beats permanent with the
/// sooner expiry winning, then deny (`false`) beats grant (`true`).
/// This is computed at evaluation time and is deliberately
/// independent of the storage order `canonicalize_cache` imposes
/// for cache equality: that sort (by value, among other fields)
/// must never let a global grant override a context-specific deny.
#[derive(Clone, Copy, PartialEq, Eq)]
struct NodeRank {
    /// `(is_user, weight)`: user nodes (`(true, 0)`) always outrank groups
    /// (`(false, weight)`), higher-weight groups outrank lower-weight groups,
    /// and equal-weight groups tie here so `specific`/`temp`/`expiry`/`deny`
    /// decide instead of alphabetical group name.
    holder: (bool, i32),
    specific: bool,
    temp: bool,
    expiry: i64,
    deny: bool,
}

impl NodeRank {
    fn of(holder: (bool, i32), n: &PermNode) -> Self {
        Self {
            holder,
            specific: !n.server.is_empty() && n.server != "global",
            temp: n.expiry > 0,
            expiry: n.expiry,
            deny: !n.value,
        }
    }

    fn cmp_precedence(self, other: Self) -> std::cmp::Ordering {
        self.holder
            .cmp(&other.holder)
            .then_with(|| self.specific.cmp(&other.specific))
            .then_with(|| self.temp.cmp(&other.temp))
            .then_with(|| {
                if self.temp && other.temp {
                    other.expiry.cmp(&self.expiry)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| self.deny.cmp(&other.deny))
    }

    fn beats(self, other: Self) -> bool {
        self.cmp_precedence(other) == std::cmp::Ordering::Greater
    }
}

/// Offer one applying non-`group.` node to the exact/wildcard map or
/// the regex candidate list, keeping only the highest-precedence
/// verdict per literal permission string.
fn offer_scored_node(
    rank: NodeRank,
    n: &PermNode,
    effective: &mut FxHashMap<String, (NodeRank, bool)>,
    regex_nodes: &mut Vec<(NodeRank, String, bool)>,
) {
    if let Some(pat) = n.permission.strip_prefix("r=") {
        regex_nodes.push((rank, pat.to_owned(), n.value));
    } else {
        match effective.get(&n.permission) {
            Some((cur, _)) if !rank.beats(*cur) => {}
            _ => {
                effective.insert(n.permission.clone(), (rank, n.value));
            }
        }
    }
}

/// The winning `group.<name>` parents of ONE holder (a user, or one
/// group): nodes are filtered to live/context-applying first, then
/// per group name the highest-precedence node wins (context
/// specificity, temporary/soonest expiry, deny-before-grant — all
/// within this holder), and only a winning `true` inherits. A
/// context-scoped `group.vip = false` therefore cancels a global
/// `group.vip = true` from the same holder, and a revoked parent
/// (no surviving true node) inherits nothing.
fn winning_group_parents<'a>(
    nodes: impl Iterator<Item = &'a PermNode>,
    now: i64,
    ctx_srv: &str,
) -> Vec<String> {
    let mut best: FxHashMap<String, (NodeRank, bool)> = FxHashMap::default();
    for n in nodes {
        if !node_applies(n, now, ctx_srv) {
            continue;
        }
        let Some(g) = n.permission.strip_prefix("group.") else {
            continue;
        };
        if g.is_empty() {
            continue;
        }
        let rank = NodeRank::of((false, 0), n);
        match best.get(g) {
            Some((cur, _)) if !rank.beats(*cur) => {}
            _ => {
                best.insert(g.to_owned(), (rank, n.value));
            }
        }
    }
    best.into_iter()
        .filter(|(_, (_, v))| *v)
        .map(|(g, _)| g)
        .collect()
}

/// Tristate evaluation against an already-acquired cache snapshot.
/// `now` is taken once so one evaluation cannot straddle an expiry
/// boundary between its group and user passes.
#[allow(clippy::too_many_arguments)]
fn check_permission_in(
    cache: &LpCache,
    uuid: Uuid,
    username: &str,
    permission: &str,
    now: i64,
    ctx_srv: &str,
    default_group: &str,
) -> Option<bool> {
        let target = permission.to_ascii_lowercase();
        let weighted_groups =
            resolve_weighted_groups(cache, uuid, username, default_group, now, ctx_srv);

        let mut effective: FxHashMap<String, (NodeRank, bool)> = FxHashMap::default();
        let mut regex_nodes: Vec<(NodeRank, String, bool)> = Vec::new();

        // Groups rank by `(false, weight)` so higher-weight groups outrank
        // lower-weight groups while equal-weight groups tie on `holder` and
        // defer to context specificity, temporary/soonest expiry, and
        // deny-before-grant instead of alphabetical group name. User nodes
        // rank at `(true, 0)`, above every group.
        for &(weight, ref g) in &weighted_groups {
            for node_list in [cache.static_groups.get(g), cache.groups.get(g)]
                .into_iter()
                .flatten()
            {
                for n in node_list {
                    if !node_applies(n, now, ctx_srv) || n.permission.starts_with("group.") {
                        continue;
                    }
                    offer_scored_node(
                        NodeRank::of((false, weight), n),
                        n,
                        &mut effective,
                        &mut regex_nodes,
                    );
                }
            }
        }

        // User-specific nodes take highest priority
        let user_nodes = collect_user_nodes(cache, uuid, username);
        for n in &user_nodes {
            if node_applies(n, now, ctx_srv) && !n.permission.starts_with("group.") {
                offer_scored_node(
                    NodeRank::of((true, 0), n),
                    n,
                    &mut effective,
                    &mut regex_nodes,
                );
            }
        }

        // 1. Exact match
        if let Some(&(_, v)) = effective.get(&target) {
            return Some(v);
        }
        // 2. Prefix wildcard (`a.b.c.*` -> `a.b.*` -> `a.*`)
        let parts: Vec<&str> = target.split('.').collect();
        for len in (1..parts.len()).rev() {
            let mut pat = parts[..len].join(".");
            pat.push_str(".*");
            if let Some(&(_, v)) = effective.get(&pat) {
                return Some(v);
            }
        }
        // 3. LuckPerms regex nodes (`r=<pattern>`): holder priority
        // first (user, then higher-weight groups — the historical
        // reverse-scan order), then the same within-holder
        // specificity/expiry/deny precedence, then the
        // lexicographically smallest pattern, so the winner never
        // depends on storage order.
        let mut best_regex: Option<(NodeRank, &str, bool)> = None;
        for (rank, pat, val) in &regex_nodes {
            if !regex_node_matches(pat, &target) {
                continue;
            }
            let better = match best_regex {
                None => true,
                Some((best_rank, best_pat, _)) => {
                    rank.beats(best_rank)
                        || (rank.cmp_precedence(best_rank) == std::cmp::Ordering::Equal
                            && pat.as_str() < best_pat)
                }
            };
            if better {
                best_regex = Some((*rank, pat.as_str(), *val));
            }
        }
        if let Some((_, _, v)) = best_regex {
            return Some(v);
        }
        // 4. Global wildcard `*`
        effective.get("*").map(|&(_, v)| v)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn collect_user_nodes(cache: &LpCache, uuid: Uuid, username: &str) -> Vec<PermNode> {
    let mut user_nodes = Vec::new();
    if let Some((_, nodes)) = cache.users_by_uuid.get(&uuid) {
        user_nodes.extend(nodes.iter().cloned());
    }
    let lower_name = username.to_ascii_lowercase();
    if let Some(nodes) = cache.static_users.get(&lower_name) {
        user_nodes.extend(nodes.iter().cloned());
    }
    if let Some(nodes) = cache.static_users.get(&uuid.to_string()) {
        user_nodes.extend(nodes.iter().cloned());
    }
    user_nodes
}

fn group_weight(cache: &LpCache, group: &str, now: i64, ctx_srv: &str) -> i32 {
    let mut best: Option<i32> = None;
    for node_list in [cache.static_groups.get(group), cache.groups.get(group)]
        .into_iter()
        .flatten()
    {
        for n in node_list {
            if n.value
                && node_applies(n, now, ctx_srv)
                && let Some(w_str) = n.permission.strip_prefix("weight.")
                && let Ok(w) = w_str.parse::<i32>()
            {
                best = Some(best.map_or(w, |cur| cur.max(w)));
            }
        }
    }
    best.unwrap_or(0)
}

/// Resolve all inherited groups for a player, returning `(weight, group_name)` sorted in
/// **ascending weight order** (so iterating applies lowest-weight first and highest-weight last!).
fn resolve_weighted_groups(
    cache: &LpCache,
    uuid: Uuid,
    username: &str,
    default_group: &str,
    now: i64,
    ctx_srv: &str,
) -> Vec<(i32, String)> {
    let mut visited: FxHashSet<String> = FxHashSet::default();
    // The proxy's configured default group is always inherited (its
    // intended static/default base, preserved across DB syncs).
    let mut queue: Vec<String> = vec![default_group.to_owned()];

    // The stored `luckperms_players.primary_group` is NOT queued:
    // like beichen-perms' `settle_primary`, the primary group itself
    // is not an inheritance node. Queuing it unconditionally kept
    // granting the group after its `group.<name>` parent row was
    // revoked (stale primary), and even after an explicit
    // `group.<name> = false`. Membership comes only from winning
    // `group.*` nodes (DB user rows and static TOML user entries,
    // with the same-holder precedence of `winning_group_parents`).
    let user_nodes = collect_user_nodes(cache, uuid, username);
    queue.extend(winning_group_parents(user_nodes.iter(), now, ctx_srv));

    while let Some(g) = queue.pop() {
        if !visited.insert(g.clone()) {
            continue;
        }
        queue.extend(winning_group_parents(
            cache
                .static_groups
                .get(&g)
                .into_iter()
                .flatten()
                .chain(cache.groups.get(&g).into_iter().flatten()),
            now,
            ctx_srv,
        ));
    }

    let mut weighted: Vec<(i32, String)> = visited
        .into_iter()
        .map(|g| {
            let w = group_weight(cache, &g, now, ctx_srv);
            (w, g)
        })
        .collect();
    weighted.sort_by(|(wa, ga), (wb, gb)| wa.cmp(wb).then_with(|| ga.cmp(gb)));
    weighted
}

async fn mysql_revision(conn: &mut mysql_async::Conn) -> Result<Option<u64>> {
    match conn.query_first("SELECT revision FROM beichen_permission_revision WHERE id=1").await {
        Ok(revision) => Ok(revision),
        // Optional table, not installed on a read-only or Paper-only setup.
        Err(mysql_async::Error::Server(e)) if matches!(e.code, 1146 | 1142) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn resolve_effective_server(server_col: &str, contexts_json: &str) -> Option<String> {
    let server = server_col.trim().to_ascii_lowercase();
    if matches!(contexts_json.trim(), "{}" | "") {
        return Some(server);
    }
    // A proxy cannot substantiate world/gamemode-specific grants. Never
    // broaden an unknown or malformed restriction into a global grant.
    let map = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(contexts_json).ok()?;
    if map.is_empty() {
        return Some(server);
    }
    if map.len() != 1 {
        return None;
    }
    let value = map.get("server")?;
    let ctx = match value {
        serde_json::Value::Array(a) if a.len() == 1 => a[0].as_str()?,
        _ => value.as_str()?,
    };
    if ctx.is_empty() || (!server.is_empty() && server != "global" && !server.eq_ignore_ascii_case(ctx)) {
        return None;
    }
    Some(ctx.to_ascii_lowercase())
}

/// Expand LuckPerms shorthand nodes (`a.b.(c|d)` and numeric ranges `a.b.(1-3)`), capped at 256 expansions.
fn expand_shorthand(raw: &str) -> Vec<String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("r=") || !lower.contains('(') {
        return vec![lower];
    }
    let mut results = vec![lower];
    for _ in 0..8 {
        let mut next = Vec::new();
        let mut expanded_any = false;
        for item in results {
            if let Some(open) = item.find('(')
                && let Some(rel_close) = item[open + 1..].find(')')
            {
                let close = open + 1 + rel_close;
                let inner = &item[open + 1..close];
                let prefix = &item[..open];
                let suffix = &item[close + 1..];
                let mut alts: Vec<String> = Vec::new();
                for part in inner.split('|') {
                    if let Some((a, b)) = part.split_once('-')
                        && let (Ok(start), Ok(end)) = (a.parse::<i32>(), b.parse::<i32>())
                        && start <= end
                        && (end - start) <= 64
                    {
                        for n in start..=end {
                            alts.push(n.to_string());
                        }
                    } else {
                        alts.push(part.to_owned());
                    }
                }
                expanded_any = true;
                for alt in alts {
                    if next.len() >= 256 {
                        break;
                    }
                    next.push(format!("{prefix}{alt}{suffix}"));
                }
            } else {
                next.push(item);
            }
        }
        results = next;
        if !expanded_any {
            break;
        }
    }
    results
}

fn push_expanded_node(
    dest: &mut Vec<PermNode>,
    raw_perm: &str,
    value: bool,
    expiry: i64,
    server: &str,
) {
    for perm in expand_shorthand(raw_perm) {
        dest.push(PermNode {
            permission: perm,
            value,
            expiry,
            server: server.to_owned(),
        });
    }
}

/// Safe, linear-backtracking-capped matcher for LuckPerms `r=<pattern>` regex nodes.
/// Supports `^`, `$`, `.`, `.*`, `.+`, `?`, `\d`, `\w`, `\.`, `[abc]`/`[^a-z]`, and `(a|b)` alternation.
pub fn regex_node_matches(pattern: &str, text: &str) -> bool {
    let anchored_start = pattern.starts_with('^');
    let anchored_end = pattern.ends_with('$');
    let core = pattern.strip_prefix('^').unwrap_or(pattern);
    let core = core.strip_suffix('$').unwrap_or(core);
    let p_chars: Vec<char> = core.chars().collect();
    let t_chars: Vec<char> = text.chars().collect();

    if anchored_start {
        let mut budget = 4096usize;
        match_here(&p_chars, 0, &t_chars, 0, anchored_end, &mut budget)
    } else {
        for start in 0..=t_chars.len() {
            let mut budget = 4096usize;
            if match_here(&p_chars, 0, &t_chars, start, anchored_end, &mut budget) {
                return true;
            }
        }
        false
    }
}

fn match_here(
    pat: &[char],
    pi: usize,
    txt: &[char],
    ti: usize,
    anchored_end: bool,
    budget: &mut usize,
) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;

    if pi >= pat.len() {
        return !anchored_end || ti == txt.len();
    }

    // Group alternation `(a|b|c)`
    if pat[pi] == '('
        && let Some(close) = find_matching_paren(pat, pi)
    {
        let inner = &pat[pi + 1..close];
        let rest_pi = close + 1;
        for alt in split_top_level_alts(inner) {
            let mut combined = Vec::with_capacity(alt.len() + pat.len() - rest_pi);
            combined.extend_from_slice(alt);
            combined.extend_from_slice(&pat[rest_pi..]);
            if match_here(&combined, 0, txt, ti, anchored_end, budget) {
                return true;
            }
        }
        return false;
    }

    let (atom_end, matcher) = parse_atom(pat, pi);
    let quant = pat.get(atom_end).copied();
    match quant {
        Some('*') => {
            let next_pi = atom_end + 1;
            let mut cur = ti;
            loop {
                if match_here(pat, next_pi, txt, cur, anchored_end, budget) {
                    return true;
                }
                if cur < txt.len() && atom_matches(&matcher, txt[cur]) {
                    cur += 1;
                } else {
                    return false;
                }
            }
        }
        Some('+') => {
            let next_pi = atom_end + 1;
            if ti >= txt.len() || !atom_matches(&matcher, txt[ti]) {
                return false;
            }
            let mut cur = ti + 1;
            loop {
                if match_here(pat, next_pi, txt, cur, anchored_end, budget) {
                    return true;
                }
                if cur < txt.len() && atom_matches(&matcher, txt[cur]) {
                    cur += 1;
                } else {
                    return false;
                }
            }
        }
        Some('?') => {
            let next_pi = atom_end + 1;
            if ti < txt.len()
                && atom_matches(&matcher, txt[ti])
                && match_here(pat, next_pi, txt, ti + 1, anchored_end, budget)
            {
                return true;
            }
            match_here(pat, next_pi, txt, ti, anchored_end, budget)
        }
        _ => {
            if ti < txt.len() && atom_matches(&matcher, txt[ti]) {
                match_here(pat, atom_end, txt, ti + 1, anchored_end, budget)
            } else {
                false
            }
        }
    }
}

enum Atom<'a> {
    Any,
    Literal(char),
    Digit,
    Word,
    Class { neg: bool, body: &'a [char] },
}

fn parse_atom(pat: &[char], pi: usize) -> (usize, Atom<'_>) {
    match pat[pi] {
        '.' => (pi + 1, Atom::Any),
        '\\' if pi + 1 < pat.len() => match pat[pi + 1] {
            'd' => (pi + 2, Atom::Digit),
            'w' => (pi + 2, Atom::Word),
            other => (pi + 2, Atom::Literal(other)),
        },
        '[' => {
            let mut end = pi + 1;
            if end < pat.len() && pat[end] == '^' {
                end += 1;
            }
            while end < pat.len() && pat[end] != ']' {
                end += 1;
            }
            if end < pat.len() {
                let neg = pat.get(pi + 1) == Some(&'^');
                let start = if neg { pi + 2 } else { pi + 1 };
                (end + 1, Atom::Class { neg, body: &pat[start..end] })
            } else {
                (pi + 1, Atom::Literal('['))
            }
        }
        c => (pi + 1, Atom::Literal(c)),
    }
}

fn atom_matches(atom: &Atom<'_>, ch: char) -> bool {
    match atom {
        Atom::Any => true,
        Atom::Literal(c) => *c == ch,
        Atom::Digit => ch.is_ascii_digit(),
        Atom::Word => ch.is_ascii_alphanumeric() || ch == '_',
        Atom::Class { neg, body } => {
            let mut hit = false;
            let mut i = 0;
            while i < body.len() {
                if i + 2 < body.len() && body[i + 1] == '-' {
                    if ch >= body[i] && ch <= body[i + 2] {
                        hit = true;
                        break;
                    }
                    i += 3;
                } else {
                    if ch == body[i] {
                        hit = true;
                        break;
                    }
                    i += 1;
                }
            }
            if *neg { !hit } else { hit }
        }
    }
}

fn find_matching_paren(pat: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, &c) in pat.iter().enumerate().skip(open) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_alts(slice: &[char]) -> Vec<&[char]> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, &c) in slice.iter().enumerate() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                out.push(&slice[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&slice[start..]);
    out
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

fn node_applies(n: &PermNode, now_secs: i64, ctx_srv: &str) -> bool {
    if n.expiry > 0 && n.expiry <= now_secs {
        return false;
    }
    n.server.is_empty() || n.server == "global" || n.server == ctx_srv
}

fn push_static_node(dest: &mut Vec<PermNode>, raw: &str) {
    let trimmed = raw.trim();
    if let Some(neg) = trimmed.strip_prefix('-') {
        push_expanded_node(dest, neg, false, 0, "global");
    } else {
        push_expanded_node(dest, trimmed, true, 0, "global");
    }
}

/// Sort every node list into a canonical order so two syncs of the
/// same database content compare equal regardless of row return
/// order — that equality is what suppresses pointless generation
/// bumps (and session command-tree re-filters) on no-change polls.
///
/// This order is for cache equality ONLY and carries no semantic
/// precedence: evaluation (`check_permission_in`,
/// `winning_group_parents`) selects winners explicitly via
/// `NodeRank` (holder priority, then context specificity, then
/// temporary/soonest expiry, then deny-before-grant), so the
/// `value` sort key here can never make a global grant override a
/// context-specific deny.
fn canonicalize_cache(cache: &mut LpCache) {
    fn sort_nodes(nodes: &mut [PermNode]) {
        nodes.sort_by(|a, b| {
            a.permission
                .cmp(&b.permission)
                .then_with(|| a.value.cmp(&b.value))
                .then_with(|| a.expiry.cmp(&b.expiry))
                .then_with(|| a.server.cmp(&b.server))
        });
    }
    for nodes in cache.groups.values_mut() {
        sort_nodes(nodes);
    }
    for (_, nodes) in cache.users_by_uuid.values_mut() {
        sort_nodes(nodes);
    }
    for nodes in cache.static_groups.values_mut() {
        sort_nodes(nodes);
    }
    for nodes in cache.static_users.values_mut() {
        sort_nodes(nodes);
    }
}

/// Earliest expiry (`> now`) among nodes applying to `ctx_srv`, or
/// `0` when none. Grants and denies both count: a temporary deny
/// lapsing changes effective permissions just like a grant lapsing.
fn compute_next_expiry(cache: &LpCache, ctx_srv: &str, now: i64) -> i64 {
    let mut best: i64 = 0;
    let mut consider = |n: &PermNode| {
        if n.expiry > now
            && (n.server.is_empty() || n.server == "global" || n.server == ctx_srv)
            && (best == 0 || n.expiry < best)
        {
            best = n.expiry;
        }
    };
    for nodes in cache
        .groups
        .values()
        .chain(cache.static_groups.values())
        .chain(cache.static_users.values())
    {
        for n in nodes {
            consider(n);
        }
    }
    for (_, nodes) in cache.users_by_uuid.values() {
        for n in nodes {
            consider(n);
        }
    }
    best
}

fn load_static_into_cache(cfg: &LuckPermsConfig, cache: &mut LpCache) {
    for (g, list) in &cfg.groups {
        let entry = cache
            .static_groups
            .entry(g.to_ascii_lowercase())
            .or_default();
        for raw in list {
            push_static_node(entry, raw);
        }
    }
    for (u, list) in &cfg.users {
        let entry = cache
            .static_users
            .entry(u.to_ascii_lowercase())
            .or_default();
        for raw in list {
            push_static_node(entry, raw);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_nodes_do_not_escape_to_unrelated_proxy_commands() {
        assert_eq!(resolve_effective_server("global", r#"{"server":["Lobby"]}"#).as_deref(), Some("lobby"));
        assert_eq!(resolve_effective_server("lobby", r#"{"server":"games"}"#), None);
        assert_eq!(resolve_effective_server("global", r#"{"world":"nether"}"#), None);
        assert_eq!(resolve_effective_server("lobby", r#"{"gamemode":"creative"}"#), None);
        assert_eq!(resolve_effective_server("global", "{"), None);
    }

    #[test]
    fn resolves_inheritance_weights_wildcards_shorthand_regex_and_negations() {
        let mut cfg = LuckPermsConfig::default();
        // Low-weight group denies `ab.ban`, high-weight group grants `ab.ban` -> higher weight MUST win!
        cfg.groups.insert(
            "trial".into(),
            vec![
                "weight.10".into(),
                "-ab.ban".into(),
                "beichen.proxy.(server|hub|glist)".into(),
            ],
        );
        cfg.groups.insert(
            "senior".into(),
            vec![
                "weight.50".into(),
                "ab.ban".into(),
                "r=^uhc\\.arena\\.[0-9]+$".into(),
            ],
        );
        cfg.groups.insert(
            "staff".into(),
            vec![
                "weight.20".into(),
                "group.default".into(),
                "beichen.proxy.*".into(),
                "-beichen.proxy.reload".into(),
            ],
        );
        cfg.users.insert(
            "WeightedMod".into(),
            vec!["group.trial".into(), "group.senior".into()],
        );
        cfg.users.insert("ModUser".into(), vec!["group.staff".into()]);
        cfg.users.insert("AdminUser".into(), vec!["group.admin".into()]);

        let svc = PermissionService::new(cfg).unwrap();
        let u = Uuid::new_v4();
        // [BP-M1] Disabled LuckPerms MUST fail closed (never grant admin/moderation perms!)
        let disabled_svc = PermissionService::new(LuckPermsConfig {
            enabled: false,
            ..Default::default()
        })
        .unwrap();
        assert!(!disabled_svc.has_permission(u, "NormalPlayer", "beichen.proxy.admin"));
        assert!(!disabled_svc.has_permission(u, "NormalPlayer", "ab.all"));
        assert_eq!(
            disabled_svc.check_permission(u, "NormalPlayer", "beichen.proxy.admin"),
            None
        );

        // [LOW-03] Anchored regex with `^` but no `$` must strip `^` properly
        assert!(regex_node_matches(r"^ab\.ban", "ab.ban.perma"));
        assert!(!regex_node_matches(r"^ab\.ban", "other.ab.ban"));

        // [LOW-01] rediss:// must be rejected rather than downgraded to plaintext TCP
        assert!(parse_redis_url("rediss://:pw@127.0.0.1:6379").is_err());

        assert!(svc.has_permission(u, "NormalPlayer", "beichen.proxy.server"));
        assert!(!svc.has_permission(u, "NormalPlayer", "beichen.proxy.send"));
        assert!(svc.has_permission(u, "ModUser", "beichen.proxy.send"));
        assert!(!svc.has_permission(u, "ModUser", "beichen.proxy.reload"));
        assert!(svc.has_permission(u, "AdminUser", "beichen.proxy.reload"));

        // Higher-weight `senior` (50) beats lower-weight `trial` (10)!
        assert!(svc.has_permission(u, "WeightedMod", "ab.ban"));
        // Shorthand `(server|hub|glist)` expanded
        assert!(svc.has_permission(u, "WeightedMod", "beichen.proxy.hub"));
        // Regex node `r=^uhc\.arena\.[0-9]+$`
        assert!(svc.has_permission(u, "WeightedMod", "uhc.arena.42"));
        assert!(!svc.has_permission(u, "WeightedMod", "uhc.arena.lobby"));
        // `user_groups` returns highest weight first
        let groups = svc.user_groups(u, "WeightedMod");
        assert_eq!(groups[0].1, "senior");
    }

    #[tokio::test]
    async fn sqlite_luckperms_loads_and_upserts_players() {
        let dir = std::env::temp_dir().join(format!("beichen_lp_sqlite_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("lp.db");
        let cfg = LuckPermsConfig {
            enabled: true,
            database: format!("sqlite:{}", db.display()),
            server_context: "proxy".into(),
            default_group: "default".into(),
            ..Default::default()
        };
        let svc = PermissionService::new(cfg).unwrap();
        let u = Uuid::new_v4();
        svc.record_player_join(u, "SqlitePlayer").await;

        // Insert a SQLite permission directly and sync!
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "INSERT INTO luckperms_user_permissions (uuid, permission, value, server, expiry)
                 VALUES (?1, 'beichen.proxy.alert', 1, 'proxy', 0)",
                [u.hyphenated().to_string()],
            )
            .unwrap();
        }
        svc.sync_from_db().await.unwrap();
        assert!(svc.has_permission(u, "SqlitePlayer", "beichen.proxy.alert"));
        assert_eq!(svc.lookup_uuid_by_name("sqliteplayer"), Some(u));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Disposable SQLite service (unique temp dir per test, no network):
    /// returns `(service, temp_dir, db_path, user_uuid)`. Tables start
    /// empty; tests seed them through a second connection, exactly as
    /// an external LuckPerms backend process would, then poll.
    fn live_sqlite_service() -> (PermissionService, std::path::PathBuf, std::path::PathBuf, Uuid)
    {
        let dir = std::env::temp_dir().join(format!("beichen_lp_live_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("lp.db");
        let cfg = LuckPermsConfig {
            enabled: true,
            database: format!("sqlite:{}", db.display()),
            server_context: "proxy".into(),
            default_group: "default".into(),
            ..Default::default()
        };
        let svc = PermissionService::new(cfg).unwrap();
        (svc, dir, db, Uuid::new_v4())
    }

    fn seed_group(conn: &rusqlite::Connection, group: &str, perm: &str, value: i64, server: &str, expiry: i64) {
        conn.execute(
            "INSERT INTO luckperms_group_permissions (name, permission, value, server, expiry) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![group, perm, value, server, expiry],
        )
        .unwrap();
    }

    fn seed_user(conn: &rusqlite::Connection, uuid: Uuid, perm: &str, value: i64, server: &str, expiry: i64) {
        conn.execute(
            "INSERT INTO luckperms_user_permissions (uuid, permission, value, server, expiry) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![uuid.hyphenated().to_string(), perm, value, server, expiry],
        )
        .unwrap();
    }

    /// A backend `/lp` mutation (user/group inheritance, a higher-weight
    /// deny, a server-context move) reaches the proxy via the SQLite
    /// poll with no relog, and a no-change poll bumps no generation.
    #[tokio::test]
    async fn sqlite_live_backend_mutations_propagate_and_nochange_poll_is_quiet() {
        let (svc, dir, db, u) = live_sqlite_service();
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'LiveLp', 'member')",
                [u.hyphenated().to_string()],
            )
            .unwrap();
            seed_group(&conn, "default", "beichen.proxy.server", 1, "global", 0);
            // member (w10) grants glist and inherits donor (w5); vip (w50) not held yet.
            seed_group(&conn, "member", "weight.10", 1, "global", 0);
            seed_group(&conn, "member", "beichen.proxy.glist", 1, "global", 0);
            seed_group(&conn, "member", "group.donor", 1, "global", 0);
            seed_group(&conn, "donor", "weight.5", 1, "global", 0);
            seed_group(&conn, "donor", "beichen.proxy.viaver", 1, "global", 0);
            seed_group(&conn, "vip", "weight.50", 1, "global", 0);
            seed_group(&conn, "vip", "beichen.proxy.alert", 1, "global", 0);
            seed_group(&conn, "vip", "beichen.proxy.glist", 0, "global", 0);
            seed_user(&conn, u, "group.member", 1, "global", 0);
            // Context-scoped to another server: must not apply on this proxy.
            seed_user(&conn, u, "beichen.proxy.send", 1, "uhc", 0);
        }

        assert!(svc.poll_messenger().await.unwrap(), "first poll installs");
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.server"));
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.viaver"), "member -> donor inheritance");
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.glist"));
        assert!(!svc.has_permission(u, "LiveLp", "beichen.proxy.alert"));
        assert!(!svc.has_permission(u, "LiveLp", "beichen.proxy.send"), "uhc-scoped node must not leak to proxy context");

        // No backend change: poll reports no change and the generation
        // (what sessions watch for command-tree refreshes) is unmoved.
        let generation_before = svc.generation();
        assert!(!svc.poll_messenger().await.unwrap());
        assert_eq!(svc.generation(), generation_before, "no-change poll must not bump generation");

        // Backend grants group.vip: alert arrives, and vip's w50 DENY
        // of glist overrides member's w10 grant.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            seed_user(&conn, u, "group.vip", 1, "global", 0);
        }
        assert!(svc.poll_messenger().await.unwrap());
        assert_eq!(svc.generation(), generation_before + 1, "real change bumps exactly once");
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.alert"));
        assert!(!svc.has_permission(u, "LiveLp", "beichen.proxy.glist"), "higher-weight deny wins");
        let snap_groups = svc.snapshot().user_groups(u, "LiveLp");
        assert_eq!(snap_groups[0].1, "vip", "snapshot sees descending weights: {snap_groups:?}");

        // Backend removes the deny: glist returns without a relog.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "DELETE FROM luckperms_group_permissions WHERE name = 'vip' AND permission = 'beichen.proxy.glist'",
                [],
            )
            .unwrap();
        }
        assert!(svc.poll_messenger().await.unwrap());
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.glist"));

        // Backend re-scopes the send node onto this proxy's context.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "UPDATE luckperms_user_permissions SET server = 'proxy' WHERE permission = 'beichen.proxy.send'",
                [],
            )
            .unwrap();
        }
        assert!(svc.poll_messenger().await.unwrap());
        assert!(svc.has_permission(u, "LiveLp", "beichen.proxy.send"));

        // Explicit sync of unchanged tables is quiet too.
        let generation_before = svc.generation();
        svc.sync_from_db().await.unwrap();
        assert_eq!(svc.generation(), generation_before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A temporary grant lapsing AND a temporary deny lapsing both take
    /// effect with no DB write and no relog: evaluation stops applying
    /// them immediately, and `generation()` rolls over exactly once at
    /// the expiry boundary so sessions re-filter announced commands.
    #[tokio::test]
    async fn sqlite_temp_expiry_applies_without_relog_and_bumps_once() {
        let (svc, dir, db, u) = live_sqlite_service();
        let exp_soon = now_unix_secs() + 2;
        let exp_far = now_unix_secs() + 3600;
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'TempLp', 'member')",
                [u.hyphenated().to_string()],
            )
            .unwrap();
            seed_group(&conn, "default", "beichen.proxy.send", 1, "global", 0);
            seed_group(&conn, "vip", "weight.50", 1, "global", 0);
            // Temporary deny of send (w50) and far-future temporary grant.
            seed_group(&conn, "vip", "beichen.proxy.send", 0, "global", exp_soon);
            seed_group(&conn, "vip", "beichen.proxy.viaver", 1, "global", exp_far);
            seed_user(&conn, u, "group.vip", 1, "global", 0);
            // Temporary user grant lapsing at the same boundary.
            seed_user(&conn, u, "beichen.proxy.alert", 1, "global", exp_soon);
        }

        assert!(svc.poll_messenger().await.unwrap());
        assert!(svc.has_permission(u, "TempLp", "beichen.proxy.alert"));
        assert!(!svc.has_permission(u, "TempLp", "beichen.proxy.send"), "temp deny active");
        assert!(svc.has_permission(u, "TempLp", "beichen.proxy.viaver"));

        let gen_before = svc.generation();
        // No DB writes from here on: only the clock crosses exp_soon.
        let mut rolled = false;
        for _ in 0..60 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if svc.generation() != gen_before {
                rolled = true;
                break;
            }
        }
        assert!(rolled, "generation must roll over at the expiry boundary");
        assert_eq!(svc.generation(), gen_before + 1, "exactly one bump per boundary");
        assert!(!svc.has_permission(u, "TempLp", "beichen.proxy.alert"), "expired grant gone without relog");
        assert!(svc.has_permission(u, "TempLp", "beichen.proxy.send"), "expired deny lapses without relog");
        assert!(svc.has_permission(u, "TempLp", "beichen.proxy.viaver"), "far-future grant survives");

        // Settled: further polls/generation reads stay quiet.
        assert!(!svc.poll_messenger().await.unwrap());
        assert_eq!(svc.generation(), gen_before + 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pnode(permission: &str, value: bool, expiry: i64, server: &str) -> PermNode {
        PermNode {
            permission: permission.to_string(),
            value,
            expiry,
            server: server.to_string(),
        }
    }

    fn check_at(cache: &LpCache, uuid: Uuid, user: &str, perm: &str, now: i64) -> Option<bool> {
        check_permission_in(cache, uuid, user, perm, now, "proxy", "default")
    }

    /// Same literal key in one holder: context specificity beats
    /// global regardless of grant/deny or storage order, temporary
    /// beats permanent (sooner expiry first), deny beats grant at
    /// equal rank, and expired/other-context nodes never apply.
    /// Holder priority (user > higher-weight group) and the
    /// exact > wildcard > regex > `*` category order are retained.
    #[test]
    fn semantic_precedence_same_key_context_temp_expiry_user_group_regex() {
        let now = 1_000_000;
        let user_cache = |nodes: Vec<PermNode>| {
            let u = Uuid::new_v4();
            let mut c = LpCache::default();
            c.users_by_uuid.insert(u, ("default".into(), nodes));
            (c, u)
        };
        let check_user = |nodes: Vec<PermNode>| {
            let (c, u) = user_cache(nodes);
            check_at(&c, u, "PrecUser", "app.perm", now)
        };

        // Global grant + proxy-context deny (deny seeded first).
        assert_eq!(
            check_user(vec![
                pnode("app.perm", false, 0, "proxy"),
                pnode("app.perm", true, 0, "global"),
            ]),
            Some(false),
            "context-specific deny beats global grant"
        );
        // Global deny + proxy-context grant.
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, 0, "proxy"),
                pnode("app.perm", false, 0, "global"),
            ]),
            Some(true),
        );
        // A deny scoped to another server does not apply here.
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, 0, "global"),
                pnode("app.perm", false, 0, "uhc"),
            ]),
            Some(true),
        );
        // Temporary beats permanent, both directions; sooner expiry wins.
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, 0, "global"),
                pnode("app.perm", false, now + 100, "global"),
            ]),
            Some(false),
        );
        assert_eq!(
            check_user(vec![
                pnode("app.perm", false, 0, "global"),
                pnode("app.perm", true, now + 100, "global"),
            ]),
            Some(true),
        );
        assert_eq!(
            check_user(vec![
                pnode("app.perm", false, now + 100, "global"),
                pnode("app.perm", true, now + 10, "global"),
            ]),
            Some(true),
            "sooner temporary grant beats later temporary deny"
        );
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, now + 100, "global"),
                pnode("app.perm", false, now + 10, "global"),
            ]),
            Some(false),
        );
        // Expired temporary deny lapses; equal-rank grant+deny denies.
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, 0, "global"),
                pnode("app.perm", false, now - 5, "global"),
            ]),
            Some(true),
        );
        assert_eq!(
            check_user(vec![
                pnode("app.perm", true, 0, "global"),
                pnode("app.perm", false, 0, "global"),
            ]),
            Some(false),
            "deny beats grant at equal rank, independent of row order"
        );

        // User holder beats group; higher-weight group beats lower.
        let weighted = |low_val: bool, high_val: bool, user_nodes: Vec<PermNode>| {
            let u = Uuid::new_v4();
            let mut c = LpCache::default();
            c.groups.insert(
                "low".into(),
                vec![
                    pnode("weight.1", true, 0, "global"),
                    pnode("app.perm", low_val, 0, "global"),
                ],
            );
            c.groups.insert(
                "high".into(),
                vec![
                    pnode("weight.9", true, 0, "global"),
                    pnode("app.perm", high_val, 0, "global"),
                ],
            );
            c.groups.insert(
                "default".into(),
                vec![pnode("app.perm", true, 0, "global")],
            );
            let mut nodes = vec![
                pnode("group.low", true, 0, "global"),
                pnode("group.high", true, 0, "global"),
            ];
            nodes.extend(user_nodes);
            c.users_by_uuid.insert(u, ("default".into(), nodes));
            (c, u)
        };
        let (c, u) = weighted(true, false, vec![]);
        assert_eq!(check_at(&c, u, "W", "app.perm", now), Some(false), "w9 deny beats w1 grant");
        let (c, u) = weighted(false, true, vec![]);
        assert_eq!(check_at(&c, u, "W", "app.perm", now), Some(true), "w9 grant beats w1 deny");
        let (c, u) = weighted(false, true, vec![pnode("app.perm", false, 0, "global")]);
        assert_eq!(check_at(&c, u, "W", "app.perm", now), Some(false), "user deny beats high-weight grant");

        // Regex: holder priority first, then specificity/temp; the
        // exact > prefix-wildcard > regex category order is retained.
        let u = Uuid::new_v4();
        let mut c = LpCache::default();
        c.groups.insert(
            "low".into(),
            vec![
                pnode("weight.1", true, 0, "global"),
                pnode(r"r=^app\.perm$", true, 0, "global"),
            ],
        );
        c.groups.insert(
            "high".into(),
            vec![
                pnode("weight.9", true, 0, "global"),
                pnode(r"r=^app\.perm$", false, 0, "global"),
            ],
        );
        c.users_by_uuid.insert(
            u,
            (
                "default".into(),
                vec![
                    pnode("group.low", true, 0, "global"),
                    pnode("group.high", true, 0, "global"),
                ],
            ),
        );
        assert_eq!(check_at(&c, u, "W", "app.perm", now), Some(false), "high-weight regex deny beats low-weight regex grant");

        assert_eq!(
            check_user(vec![
                pnode(r"r=^app\.perm$", true, 0, "global"),
                pnode(r"r=^app\.perm$", false, 0, "proxy"),
            ]),
            Some(false),
            "context-specific regex deny beats global regex grant"
        );
        assert_eq!(
            check_user(vec![
                pnode(r"r=^app\.perm$", true, 0, "global"),
                pnode(r"r=^app\.perm$", false, now + 10, "global"),
            ]),
            Some(false),
            "temporary regex deny beats permanent regex grant"
        );
        // User regex deny beats a group regex grant (holder priority).
        let u = Uuid::new_v4();
        let mut c = LpCache::default();
        c.groups.insert("default".into(), vec![pnode(r"r=^app\.perm$", true, 0, "global")]);
        c.users_by_uuid.insert(
            u,
            ("default".into(), vec![pnode(r"r=^app\.perm$", false, 0, "global")]),
        );
        assert_eq!(check_at(&c, u, "R", "app.perm", now), Some(false));
        // But a prefix wildcard still answers before any regex.
        let u = Uuid::new_v4();
        let mut c = LpCache::default();
        c.groups.insert("default".into(), vec![pnode("app.*", true, 0, "global")]);
        c.users_by_uuid.insert(
            u,
            ("default".into(), vec![pnode(r"r=^app\.perm$", false, 0, "global")]),
        );
        assert_eq!(check_at(&c, u, "R", "app.perm", now), Some(true), "wildcard category precedes regex");

        // Regex vs scoped deny on the exact key: exact category wins.
        let u = Uuid::new_v4();
        let mut c = LpCache::default();
        c.groups.insert("default".into(), vec![pnode("app.perm", true, 0, "global")]);
        c.users_by_uuid.insert(
            u,
            ("default".into(), vec![pnode(r"r=^app\.perm$", false, 0, "proxy")]),
        );
        assert_eq!(check_at(&c, u, "R", "app.perm", now), Some(true), "exact category precedes regex");
    }

    /// Revoked primary: the stored `primary_group` alone grants
    /// nothing (even with an explicit `group.<name> = false`), the
    /// configured default group is preserved, and same-holder
    /// group-edge precedence (global/ctx, temp/expiry) decides
    /// membership — including group-to-group edges.
    #[test]
    fn stored_primary_alone_grants_nothing_and_group_edge_precedence_decides() {
        let now = 1_000_000;
        let base_cache = |user_nodes: Vec<PermNode>, vip_extra: Vec<PermNode>| {
            let u = Uuid::new_v4();
            let mut c = LpCache::default();
            c.groups.insert("default".into(), vec![pnode("default.only", true, 0, "global")]);
            let mut vip = vec![
                pnode("weight.50", true, 0, "global"),
                pnode("vip.only", true, 0, "global"),
            ];
            vip.extend(vip_extra);
            c.groups.insert("vip".into(), vip);
            c.groups.insert("base".into(), vec![pnode("base.only", true, 0, "global")]);
            // Stored primary stays "vip" in every case (stale after revocation).
            c.users_by_uuid.insert(u, ("vip".into(), user_nodes));
            (c, u)
        };

        // No group.* node at all: primary alone inherits nothing, default remains.
        let (c, u) = base_cache(vec![], vec![]);
        assert_eq!(check_at(&c, u, "P", "vip.only", now), None);
        assert_eq!(check_at(&c, u, "P", "default.only", now), Some(true));

        // A surviving true parent node inherits; a false one does not.
        let (c, u) = base_cache(vec![pnode("group.vip", true, 0, "global")], vec![]);
        assert_eq!(check_at(&c, u, "P", "vip.only", now), Some(true));
        let (c, u) = base_cache(vec![pnode("group.vip", false, 0, "global")], vec![]);
        assert_eq!(check_at(&c, u, "P", "vip.only", now), None, "denied parent is not rescued by stale primary");

        // Same-key global/ctx and temp/permanent edge precedence.
        let (c, u) = base_cache(
            vec![
                pnode("group.vip", true, 0, "global"),
                pnode("group.vip", false, 0, "proxy"),
            ],
            vec![],
        );
        assert_eq!(check_at(&c, u, "P", "vip.only", now), None, "ctx deny cancels global parent");
        let (c, u) = base_cache(
            vec![
                pnode("group.vip", false, 0, "global"),
                pnode("group.vip", true, 0, "proxy"),
            ],
            vec![],
        );
        assert_eq!(check_at(&c, u, "P", "vip.only", now), Some(true));
        let (c, u) = base_cache(
            vec![
                pnode("group.vip", true, 0, "global"),
                pnode("group.vip", false, now + 100, "global"),
            ],
            vec![],
        );
        assert_eq!(check_at(&c, u, "P", "vip.only", now), None, "temporary deny cancels permanent parent");
        let (c, u) = base_cache(
            vec![
                pnode("group.vip", true, 0, "global"),
                pnode("group.vip", false, now - 5, "global"),
            ],
            vec![],
        );
        assert_eq!(check_at(&c, u, "P", "vip.only", now), Some(true), "expired deny lapses");

        // Group-to-group edge inside vip follows the same winner rule.
        let (c, u) = base_cache(
            vec![pnode("group.vip", true, 0, "global")],
            vec![
                pnode("group.base", true, 0, "global"),
                pnode("group.base", false, 0, "proxy"),
            ],
        );
        assert_eq!(check_at(&c, u, "P", "vip.only", now), Some(true));
        assert_eq!(check_at(&c, u, "P", "base.only", now), None, "ctx deny cancels inherited base");
    }

    /// Static TOML groups/users still inherit through their
    /// `group.*` nodes, and unknown users keep the static default.
    #[test]
    fn static_groups_and_users_are_preserved_without_primary_inheritance() {
        let mut cfg = LuckPermsConfig::default();
        cfg.groups.insert(
            "vip".into(),
            vec!["weight.50".into(), "app.vip".into()],
        );
        cfg.users.insert("Alice".into(), vec!["group.vip".into()]);
        cfg.users.insert("Carol".into(), vec!["-group.vip".into()]);
        let svc = PermissionService::new(cfg).unwrap();
        let u = Uuid::new_v4();
        assert!(svc.has_permission(u, "Alice", "app.vip"), "static group.vip node inherits");
        assert!(
            svc.user_groups(u, "Alice").iter().any(|(_, g)| g == "vip"),
            "static membership is listed"
        );
        assert!(!svc.has_permission(u, "Carol", "app.vip"), "negated static parent does not inherit");
        assert!(
            svc.has_permission(u, "Stranger", "beichen.proxy.server"),
            "configured static default group is preserved"
        );
    }

    /// Canonical (equality) order is row-order independent — a
    /// re-imported cache with reversed node lists is a no-change
    /// install — while evaluation still applies semantic
    /// precedence to that canonicalized storage.
    #[test]
    fn canonical_install_is_order_independent_but_semantics_are_preserved() {
        let (svc, dir, _db, _seed) = live_sqlite_service();
        let u = Uuid::new_v4();
        let sample = |u: Uuid| {
            let mut c = LpCache::default();
            c.groups.insert(
                "default".into(),
                vec![pnode("beichen.proxy.server", true, 0, "global")],
            );
            c.users_by_uuid.insert(
                u,
                (
                    "vip".into(),
                    vec![
                        pnode("app.perm", true, 0, "global"),
                        pnode("app.perm", false, 0, "proxy"),
                    ],
                ),
            );
            c
        };
        assert!(svc.install_cache(sample(u), "proxy"), "first install changes the cache");
        let generation = svc.generation();
        let mut shuffled = sample(u);
        for nodes in shuffled
            .groups
            .values_mut()
            .chain(shuffled.users_by_uuid.values_mut().map(|(_, n)| n))
        {
            nodes.reverse();
        }
        assert!(
            !svc.install_cache(shuffled, "proxy"),
            "same content in different row order must be a no-change install"
        );
        assert_eq!(svc.generation(), generation, "no-change install must not bump generation");
        assert_eq!(
            svc.check_permission(u, "CanonUser", "app.perm"),
            Some(false),
            "ctx deny still beats global grant after canonicalization"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End-to-end revocation through the SQLite refresh path: the
    /// backend deletes the `group.vip` parent row while the stale
    /// `primary_group = 'vip'` column remains; the next poll drops
    /// vip's grants (generation bumps once), the default group
    /// survives, and a quiet re-poll bumps nothing.
    #[tokio::test]
    async fn sqlite_revoked_parent_row_drops_primary_grants_on_refresh() {
        let (svc, dir, db, u) = live_sqlite_service();
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "INSERT INTO luckperms_players (uuid, username, primary_group) VALUES (?1, 'RevokedLp', 'vip')",
                [u.hyphenated().to_string()],
            )
            .unwrap();
            seed_group(&conn, "default", "beichen.proxy.server", 1, "global", 0);
            seed_group(&conn, "vip", "weight.50", 1, "global", 0);
            seed_group(&conn, "vip", "beichen.proxy.alert", 1, "global", 0);
            seed_user(&conn, u, "group.vip", 1, "global", 0);
        }
        assert!(svc.poll_messenger().await.unwrap(), "first poll installs");
        assert!(svc.has_permission(u, "RevokedLp", "beichen.proxy.alert"));
        assert!(
            svc.user_groups(u, "RevokedLp").iter().any(|(_, g)| g == "vip"),
            "member while the parent row lives"
        );

        // Backend revokes membership: parent row deleted, stale
        // primary_group column deliberately left untouched.
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute(
                "DELETE FROM luckperms_user_permissions WHERE uuid = ?1 AND permission = 'group.vip'",
                [u.hyphenated().to_string()],
            )
            .unwrap();
        }
        let generation = svc.generation();
        assert!(svc.poll_messenger().await.unwrap(), "revocation is a real change");
        assert_eq!(svc.generation(), generation + 1, "exactly one bump for the revocation");
        assert!(!svc.has_permission(u, "RevokedLp", "beichen.proxy.alert"), "stale primary must not keep granting vip");
        assert!(svc.has_permission(u, "RevokedLp", "beichen.proxy.server"), "default group survives revocation");
        assert!(
            !svc.user_groups(u, "RevokedLp").iter().any(|(_, g)| g == "vip"),
            "revoked group leaves the group list"
        );

        // Quiet re-poll: no change, no bump.
        assert!(!svc.poll_messenger().await.unwrap());
        assert_eq!(svc.generation(), generation + 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Equal-weight groups must tie on `NodeRank.holder` so context
    /// specificity, temporary/soonest expiry, and deny-before-grant decide
    /// rather than alphabetical group name (`zeta` vs `alpha`). Also a
    /// negative `expiry` must not be treated as a temporary node (`expiry > 0`).
    #[test]
    fn equal_weight_groups_defer_to_specificity_temp_deny_and_ignore_negative_expiry() {
        let now = 1_700_000_000i64;
        let u = Uuid::new_v4();
        let mut c = LpCache::default();
        c.groups.insert(
            "alpha".into(),
            vec![
                pnode("weight.50", true, 0, "global"),
                pnode("perm.ctx", false, 0, "proxy"),
                pnode("perm.temp", false, now + 60, "global"),
                pnode("perm.deny", false, 0, "global"),
                pnode("perm.neg", true, -1, "global"),
            ],
        );
        c.groups.insert(
            "zeta".into(),
            vec![
                pnode("weight.50", true, 0, "global"),
                pnode("perm.ctx", true, 0, "global"),
                pnode("perm.temp", true, 0, "global"),
                pnode("perm.deny", true, 0, "global"),
                pnode("perm.neg", false, now + 120, "global"),
            ],
        );
        c.users_by_uuid.insert(
            u,
            (
                "EqWeight".into(),
                vec![
                    pnode("group.alpha", true, 0, "global"),
                    pnode("group.zeta", true, 0, "global"),
                ],
            ),
        );

        // Even though "zeta" sorts after "alpha", equal weight (50) ties on
        // holder so alpha's context-specific, temporary, and deny nodes win.
        assert_eq!(
            check_permission_in(&c, u, "EqWeight", "perm.ctx", now, "proxy", "default"),
            Some(false),
            "context-specific deny in alpha must beat global grant in equal-weight zeta"
        );
        assert_eq!(
            check_permission_in(&c, u, "EqWeight", "perm.temp", now, "proxy", "default"),
            Some(false),
            "temporary deny in alpha must beat permanent grant in equal-weight zeta"
        );
        assert_eq!(
            check_permission_in(&c, u, "EqWeight", "perm.deny", now, "proxy", "default"),
            Some(false),
            "deny in alpha must beat grant in equal-weight zeta"
        );
        // `expiry = -1` must have `temp == false` (`n.expiry > 0`), so a real
        // temporary node (`expiry = now + 120`) beats it.
        let neg_node = pnode("perm.neg", true, -1, "global");
        let pos_node = pnode("perm.neg", false, now + 120, "global");
        assert!(!NodeRank::of((false, 50), &neg_node).temp);
        assert!(NodeRank::of((false, 50), &pos_node).temp);
        assert!(NodeRank::of((false, 50), &pos_node).beats(NodeRank::of((false, 50), &neg_node)));
        assert_eq!(
            check_permission_in(&c, u, "EqWeight", "perm.neg", now, "proxy", "default"),
            Some(false),
            "positive-expiry temporary node must beat negative-expiry node"
        );
    }
}
