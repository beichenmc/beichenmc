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

use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use parking_lot::{Mutex, RwLock};
use rustc_hash::{FxHashMap, FxHashSet};
use uuid::Uuid;

use crate::config::LuckPermsConfig;

#[derive(Debug, Clone)]
struct PermNode {
    permission: String,
    value: bool,
    expiry: i64,
    server: String,
}

#[derive(Debug, Default)]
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
        };
        if svc.sqlite.is_some() {
            let _ = svc.sync_from_sqlite();
        }
        Ok(svc)
    }

    /// Hot-reload static groups/users and context settings on `SIGHUP` / `/proxy reload`.
    pub fn reload_config(&self, new_cfg: LuckPermsConfig) {
        *self.cfg.write() = new_cfg.clone();
        let mut cache = self.cache.write();
        // Remove previous static entries and reload fresh ones while keeping live DB rows
        cache.static_users.clear();
        cache.static_groups.clear();
        load_static_into_cache(&new_cfg, &mut cache);
    }

    /// Refresh permissions from MySQL or SQLite (called at startup and whenever `luckperms_messenger` advances).
    pub async fn sync_from_db(&self) -> Result<()> {
        if self.sqlite.is_some() {
            return self.sync_from_sqlite();
        }
        let Some(ref pool) = self.mysql else {
            return Ok(());
        };
        let cfg = self.cfg.read().clone();
        let mut conn = pool.get_conn().await?;

        // Check latest messenger ID
        let max_msg: Option<i32> = conn
            .query_first("SELECT COALESCE(MAX(id), 0) FROM luckperms_messenger")
            .await
            .unwrap_or(None);
        if let Some(mid) = max_msg {
            self.last_messenger_id.store(mid, Ordering::Relaxed);
        }

        let mut next = LpCache::default();
        load_static_into_cache(&cfg, &mut next);

        let g_rows: Vec<(String, String, i8, String, i64, String)> = conn
            .query(
                "SELECT name, permission, value, server, expiry, COALESCE(contexts, '{}') \
                 FROM luckperms_group_permissions",
            )
            .await?;
        for (name, permission, value, server, expiry, contexts) in g_rows {
            let eff_server = resolve_effective_server(&server, &contexts);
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
                 FROM luckperms_user_permissions",
            )
            .await?;
        for (u_str, permission, value, server, expiry, contexts) in u_rows {
            if let Ok(uuid) = Uuid::parse_str(&u_str) {
                let eff_server = resolve_effective_server(&server, &contexts);
                let entry = next
                    .users_by_uuid
                    .entry(uuid)
                    .or_insert_with(|| (cfg.default_group.to_ascii_lowercase(), Vec::new()));
                push_expanded_node(&mut entry.1, &permission, value != 0, expiry, &eff_server);
            }
        }

        *self.cache.write() = next;
        Ok(())
    }

    fn sync_from_sqlite(&self) -> Result<()> {
        let Some(ref db) = self.sqlite else {
            return Ok(());
        };
        let cfg = self.cfg.read().clone();
        let conn = db.lock();
        let mut next = LpCache::default();
        load_static_into_cache(&cfg, &mut next);

        if let Ok(mut stmt) = conn.prepare(
            "SELECT name, permission, value, server, expiry, COALESCE(contexts, '{}') \
             FROM luckperms_group_permissions",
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
                let eff_server = resolve_effective_server(&server, &contexts);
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
             FROM luckperms_user_permissions",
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
                    let eff_server = resolve_effective_server(&server, &contexts);
                    let entry = next
                        .users_by_uuid
                        .entry(uuid)
                        .or_insert_with(|| (cfg.default_group.to_ascii_lowercase(), Vec::new()));
                    push_expanded_node(&mut entry.1, &permission, value != 0, expiry, &eff_server);
                }
            }
        }

        *self.cache.write() = next;
        Ok(())
    }

    /// Lightweight poll of `luckperms_messenger` for live `/lp` updates from backends.
    pub async fn poll_messenger(&self) -> Result<bool> {
        if self.sqlite.is_some() {
            self.sync_from_sqlite()?;
            return Ok(true);
        }
        let Some(ref pool) = self.mysql else {
            return Ok(false);
        };
        let mut conn = pool.get_conn().await?;
        let max_msg: Option<i32> = conn
            .query_first("SELECT COALESCE(MAX(id), 0) FROM luckperms_messenger")
            .await
            .unwrap_or(None);
        let prev = self.last_messenger_id.load(Ordering::Relaxed);
        if let Some(mid) = max_msg
            && mid > prev
        {
            self.sync_from_db().await?;
            return Ok(true);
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
    pub fn user_groups(&self, uuid: Uuid, username: &str) -> Vec<(i32, String)> {
        let (ctx_srv, default_group) = {
            let cfg = self.cfg.read();
            (
                cfg.server_context.to_ascii_lowercase(),
                cfg.default_group.to_ascii_lowercase(),
            )
        };
        let now = now_unix_secs();
        let cache = self.cache.read();
        let mut sorted = resolve_weighted_groups(&cache, uuid, username, &default_group, now, &ctx_srv);
        sorted.reverse(); // descending weight (highest first)
        sorted
    }

    /// Evaluate whether player `(uuid, username)` holds `permission` (e.g. `"beichen.proxy.send"`).
    /// Fails closed (`false`) when `luckperms.enabled = false` so disabling LP never grants admin perms.
    pub fn has_permission(&self, uuid: Uuid, username: &str, permission: &str) -> bool {
        if !self.cfg.read().enabled {
            return false;
        }
        self.check_permission(uuid, username, permission)
            .unwrap_or(false)
    }

    /// Evaluate whether player `(uuid, username)` holds ANY permission in `perms`,
    /// respecting explicit negations (`Some(false)` denies even if another alias is granted).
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

    /// Tristate permission evaluation (`Some(true)` = explicitly granted, `Some(false)` = explicitly
    /// negated via `-node` / `value = 0`, `None` = unset), honoring LuckPerms `weight.<N>` order,
    /// wildcard matching, shorthand expansion, and `r=<regex>` nodes!
    pub fn check_permission(&self, uuid: Uuid, username: &str, permission: &str) -> Option<bool> {
        let (enabled, ctx_srv, default_group) = {
            let cfg = self.cfg.read();
            (
                cfg.enabled,
                cfg.server_context.to_ascii_lowercase(),
                cfg.default_group.to_ascii_lowercase(),
            )
        };
        if !enabled {
            return None;
        }
        let target = permission.to_ascii_lowercase();
        let now = now_unix_secs();

        let cache = self.cache.read();
        let weighted_groups =
            resolve_weighted_groups(&cache, uuid, username, &default_group, now, &ctx_srv);

        let mut effective: FxHashMap<String, bool> = FxHashMap::default();
        let mut regex_nodes: Vec<(String, bool)> = Vec::new();

        // Apply groups in ASCENDING weight order so higher-weight groups always override lower ones!
        for (_, g) in &weighted_groups {
            for node_list in [cache.static_groups.get(g), cache.groups.get(g)]
                .into_iter()
                .flatten()
            {
                for n in node_list {
                    if !node_applies(n, now, &ctx_srv) || n.permission.starts_with("group.") {
                        continue;
                    }
                    if let Some(pat) = n.permission.strip_prefix("r=") {
                        regex_nodes.push((pat.to_owned(), n.value));
                    } else {
                        effective.insert(n.permission.clone(), n.value);
                    }
                }
            }
        }

        // User-specific nodes take highest priority
        let user_nodes = collect_user_nodes(&cache, uuid, username);
        for n in &user_nodes {
            if node_applies(n, now, &ctx_srv) && !n.permission.starts_with("group.") {
                if let Some(pat) = n.permission.strip_prefix("r=") {
                    regex_nodes.push((pat.to_owned(), n.value));
                } else {
                    effective.insert(n.permission.clone(), n.value);
                }
            }
        }

        // 1. Exact match
        if let Some(&v) = effective.get(&target) {
            return Some(v);
        }
        // 2. Prefix wildcard (`a.b.c.*` -> `a.b.*` -> `a.*`)
        let parts: Vec<&str> = target.split('.').collect();
        for len in (1..parts.len()).rev() {
            let mut pat = parts[..len].join(".");
            pat.push_str(".*");
            if let Some(&v) = effective.get(&pat) {
                return Some(v);
            }
        }
        // 3. LuckPerms regex nodes (`r=<pattern>`, last/highest-priority match wins!)
        for (pat, val) in regex_nodes.iter().rev() {
            if regex_node_matches(pat, &target) {
                return Some(*val);
            }
        }
        // 4. Global wildcard `*`
        effective.get("*").copied()
    }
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
    let mut queue: Vec<String> = vec![default_group.to_owned()];

    if let Some((primary, _)) = cache.users_by_uuid.get(&uuid)
        && !primary.is_empty()
    {
        queue.push(primary.clone());
    }
    for n in collect_user_nodes(cache, uuid, username) {
        if node_applies(&n, now, ctx_srv)
            && n.value
            && let Some(g) = n.permission.strip_prefix("group.")
        {
            queue.push(g.to_owned());
        }
    }

    while let Some(g) = queue.pop() {
        if !visited.insert(g.clone()) {
            continue;
        }
        for node_list in [cache.static_groups.get(&g), cache.groups.get(&g)]
            .into_iter()
            .flatten()
        {
            for n in node_list {
                if node_applies(n, now, ctx_srv)
                    && n.value
                    && let Some(parent) = n.permission.strip_prefix("group.")
                {
                    queue.push(parent.to_owned());
                }
            }
        }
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

fn resolve_effective_server(server_col: &str, contexts_json: &str) -> String {
    let s = server_col.trim().to_ascii_lowercase();
    if !s.is_empty() && s != "global" {
        return s;
    }
    if contexts_json.len() > 2
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(contexts_json)
        && let Some(v) = map.get("server")
    {
        if let Some(sv) = v.as_str() {
            return sv.to_ascii_lowercase();
        }
        if let Some(arr) = v.as_array()
            && let Some(sv) = arr.first().and_then(|x| x.as_str())
        {
            return sv.to_ascii_lowercase();
        }
    }
    s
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
}
