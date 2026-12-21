//! The `db` interface's host side: parameterized SQL against the operator's
//! `[db.<name>]` connections, run off the tick thread.
//!
//! A guest is untrusted and a database can be slow or down, so every bound
//! below is enforced here, not in the guest:
//!
//! - [`MAX_IN_FLIGHT`] queries per plugin, counting finished results the guest
//!   has not taken yet (`take-results` is what frees a slot);
//! - [`MAX_SQL_BYTES`] per statement and [`MAX_PARAMS`] / [`MAX_PARAM_BYTES`]
//!   per call;
//! - [`MAX_ROWS`] and [`MAX_RESULT_BYTES`] per result, enforced while the rows
//!   stream in, so an oversized result never sits in memory whole;
//! - [`QUERY_TIMEOUT`] per query, connection acquisition included.
//!
//! Security: a statement goes through the server-side prepared-statement
//! protocol, which takes exactly one statement (stacked statements are a
//! server error), and parameters are bound, never spliced into the text. The
//! connection URL is read from `url_file` at startup and never reaches a guest;
//! a driver error is logged here in full and the guest gets a generic text for
//! connection failures. Least privilege is the operator's job: the connection
//! user should hold only the grants the plugin needs (`SELECT` on the LuckPerms
//! tables for `plugins/luckperms`).
//!
//! The runtime is the service's own (`beichen-db`, two worker threads, started
//! on the first query), so the tick thread never blocks on the database and the
//! net runtime is not shared with query work.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use beichen_net::config::DbConnectionConfig;
use mysql_async::prelude::*;

/// Queries one plugin may have in flight, counting finished results not yet
/// taken with `take-results`.
pub const MAX_IN_FLIGHT: usize = 8;
/// Bytes of one statement's text.
pub const MAX_SQL_BYTES: usize = 64 * 1024;
/// Parameters one call may bind.
pub const MAX_PARAMS: usize = 256;
/// Bytes of one text or blob parameter.
pub const MAX_PARAM_BYTES: usize = 64 * 1024;
/// Rows one result may hold.
pub const MAX_ROWS: usize = 10_000;
/// Bytes one result may hold (text and blob cells by length, numbers as 8).
pub const MAX_RESULT_BYTES: usize = 4 * 1024 * 1024;
/// Wall-clock bound on one query, connection acquisition included.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
/// Idle connection eviction TTL (well below MariaDB/MySQL default `wait_timeout`).
pub const IDLE_CONNECTION_TTL: Duration = Duration::from_secs(300);
/// Interval between idle connection TTL sweeps in the MySQL pool.
pub const TTL_CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// One bound parameter or result cell (the WIT `db-value`).
#[derive(Clone, Debug, PartialEq)]
pub enum DbValue {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl DbValue {
    /// Bytes this cell counts against [`MAX_RESULT_BYTES`].
    fn size(&self) -> usize {
        match self {
            DbValue::Null => 1,
            DbValue::Int(_) | DbValue::Real(_) => 8,
            DbValue::Text(s) => s.len(),
            DbValue::Bytes(b) => b.len(),
        }
    }
}

/// One result row, cells in the SELECT's column order.
pub type Row = Vec<DbValue>;

/// Collects a result's rows under the [`MAX_ROWS`] / [`MAX_RESULT_BYTES`]
/// bounds. The first breach is kept and the rest of the rows are dropped, so
/// the sink never holds more than the bound.
#[derive(Default)]
pub struct RowSink {
    rows: Vec<Row>,
    bytes: usize,
    failure: Option<String>,
}

impl RowSink {
    pub fn push(&mut self, row: Row) {
        if self.failure.is_some() {
            return;
        }
        if self.rows.len() >= MAX_ROWS {
            self.failure = Some(format!("result has more than {MAX_ROWS} rows"));
            return;
        }
        let size: usize = row.iter().map(DbValue::size).sum();
        if self.bytes + size > MAX_RESULT_BYTES {
            self.failure = Some(format!("result is larger than {MAX_RESULT_BYTES} bytes"));
            return;
        }
        self.bytes += size;
        self.rows.push(row);
    }

    /// Record a failure that stops the result (an unsupported column type).
    pub fn fail(&mut self, message: impl Into<String>) {
        self.failure.get_or_insert_with(|| message.into());
    }

    pub fn finish(self) -> Result<Vec<Row>, String> {
        match self.failure {
            Some(message) => Err(message),
            None => Ok(self.rows),
        }
    }
}

/// The result of one statement: rows, or the text of the refusal or failure.
pub type RunFuture = Pin<Box<dyn Future<Output = Result<Vec<Row>, String>> + Send>>;

/// One configured connection. [`MysqlConnection`] is the production
/// implementation; tests and embedders supply their own.
pub trait DbConnection: Send + Sync {
    /// Run one statement with its bound parameters. The caller applies the
    /// timeout; the implementation applies the row and byte bounds.
    fn run(&self, sql: String, params: Vec<DbValue>) -> RunFuture;
}

/// Build `mysql_async::Opts` with idle-connection eviction configured below
/// MariaDB's `wait_timeout` so idle sockets are recycled instead of lingering
/// until the database server closes them.
pub(crate) fn build_mysql_opts(url: &str) -> Result<mysql_async::Opts, mysql_async::UrlError> {
    let parsed = mysql_async::Opts::from_url(url)?;
    let mut pool_opts = parsed.pool_opts().clone();
    // `inactive_connection_ttl` only evicts connections above `constraints.min`,
    // and `mysql_async`'s default `min` is 10; drop `min` to 0 so idle sockets
    // actually close when quiet, while preserving `max`.
    let max_conns = pool_opts.constraints().max().max(1);
    if let Some(constraints) = mysql_async::PoolConstraints::new(0, max_conns) {
        pool_opts = pool_opts.with_constraints(constraints);
    }
    if pool_opts.inactive_connection_ttl().is_zero() {
        pool_opts = pool_opts
            .with_inactive_connection_ttl(IDLE_CONNECTION_TTL)
            .with_ttl_check_interval(TTL_CHECK_INTERVAL);
    }
    let conn_ttl = parsed.conn_ttl().or(Some(IDLE_CONNECTION_TTL));
    let builder = mysql_async::OptsBuilder::from_opts(parsed)
        .pool_opts(pool_opts)
        .conn_ttl(conn_ttl);
    Ok(mysql_async::Opts::from(builder))
}

/// True when `err` indicates a pooled socket went stale or was closed by the
/// peer before the statement could execute, making a single retry on a fresh
/// pooled connection safe and useful.
fn is_stale_connection_error(err: &mysql_async::Error) -> bool {
    matches!(
        err,
        mysql_async::Error::Io(_)
            | mysql_async::Error::Driver(mysql_async::DriverError::ConnectionClosed)
    )
}

/// Outcome of one pooled query attempt, separating connect/exec/stream/sink
/// failures so only stale-socket failures during `exec_iter` trigger a single
/// retry on a fresh pooled connection.
enum QueryAttemptError {
    Connect(mysql_async::Error),
    Exec(mysql_async::Error),
    Stream(mysql_async::Error),
    Sink(String),
}

impl QueryAttemptError {
    fn into_guest_error(self) -> String {
        match self {
            Self::Connect(e) => {
                tracing::warn!("db: connect failed: {e}");
                "database unavailable".to_string()
            }
            Self::Exec(e) | Self::Stream(e) => statement_error(e),
            Self::Sink(msg) => msg,
        }
    }
}

/// Run an async query attempt with at most one retry when the first attempt's
/// `exec_iter` fails with a stale/closed socket (`is_stale_connection_error`).
async fn run_with_stale_retry<T, F, Fut>(mut attempt: F) -> Result<T, QueryAttemptError>
where
    F: FnMut(bool) -> Fut,
    Fut: Future<Output = Result<T, QueryAttemptError>>,
{
    match attempt(false).await {
        Ok(val) => Ok(val),
        Err(QueryAttemptError::Connect(err)) if is_stale_connection_error(&err) => {
            tracing::debug!(
                "db: stale pooled socket on get_conn ({err}); retrying once on fresh connection"
            );
            attempt(true).await
        }
        Err(QueryAttemptError::Exec(err)) if is_stale_connection_error(&err) => {
            tracing::debug!(
                "db: stale pooled socket on exec_iter ({err}); retrying once on fresh connection"
            );
            attempt(true).await
        }
        Err(err) => Err(err),
    }
}

/// A `mysql_async` pool over one `mysql://` URL.
pub struct MysqlConnection {
    pool: mysql_async::Pool,
}

impl MysqlConnection {
    pub fn new(url: &str) -> anyhow::Result<Self> {
        let opts = build_mysql_opts(url).map_err(|_| anyhow::anyhow!("not a valid mysql:// URL"))?;
        let pool = mysql_async::Pool::new(opts);
        Ok(Self { pool })
    }
}

impl DbConnection for MysqlConnection {
    fn run(&self, sql: String, params: Vec<DbValue>) -> RunFuture {
        let pool = self.pool.clone();
        Box::pin(async move {
            let sql_ref = sql.as_str();
            let params_ref = params.as_slice();
            run_with_stale_retry(|_is_retry| {
                let pool = pool.clone();
                async move {
                    let mut conn = pool.get_conn().await.map_err(QueryAttemptError::Connect)?;
                    let bound = mysql_async::Params::Positional(
                        params_ref.iter().cloned().map(to_mysql).collect(),
                    );
                    let mut result = conn
                        .exec_iter(sql_ref, bound)
                        .await
                        .map_err(QueryAttemptError::Exec)?;
                    let mut sink = RowSink::default();
                    result
                        .for_each(|row| match from_mysql(row) {
                            Ok(row) => sink.push(row),
                            Err(message) => sink.fail(message),
                        })
                        .await
                        .map_err(QueryAttemptError::Stream)?;
                    drop(result);
                    sink.finish().map_err(QueryAttemptError::Sink)
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        })
    }
}

fn to_mysql(value: DbValue) -> mysql_async::Value {
    match value {
        DbValue::Null => mysql_async::Value::NULL,
        DbValue::Int(i) => mysql_async::Value::Int(i),
        DbValue::Real(f) => mysql_async::Value::Double(f),
        DbValue::Text(s) => mysql_async::Value::Bytes(s.into_bytes()),
        DbValue::Bytes(b) => mysql_async::Value::Bytes(b),
    }
}

/// One row's cells. Text comes back as `Text` when the bytes are valid UTF-8,
/// else as `Bytes`; date and time columns are refused (LuckPerms does not use them).
fn from_mysql(row: mysql_async::Row) -> Result<Row, String> {
    row.unwrap()
        .into_iter()
        .map(|value| {
            Ok(match value {
                mysql_async::Value::NULL => DbValue::Null,
                mysql_async::Value::Int(i) => DbValue::Int(i),
                mysql_async::Value::UInt(u) => match i64::try_from(u) {
                    Ok(i) => DbValue::Int(i),
                    Err(_) => DbValue::Text(u.to_string()),
                },
                mysql_async::Value::Float(f) => DbValue::Real(f64::from(f)),
                mysql_async::Value::Double(d) => DbValue::Real(d),
                mysql_async::Value::Bytes(b) => match String::from_utf8(b) {
                    Ok(s) => DbValue::Text(s),
                    Err(e) => DbValue::Bytes(e.into_bytes()),
                },
                mysql_async::Value::Date(..) | mysql_async::Value::Time(..) => {
                    return Err("unsupported column type (date or time)".to_string());
                }
            })
        })
        .collect()
}

/// The guest's view of a driver error: a server error keeps its code and
/// message (they name the SQL problem and carry no credentials); anything else
/// is logged in full and reported generically.
fn statement_error(e: mysql_async::Error) -> String {
    match e {
        mysql_async::Error::Server(server) => format!("server error: {server}"),
        other => {
            tracing::warn!("db: statement failed: {other}");
            "statement failed".to_string()
        }
    }
}

/// Refusals checked before anything is queued (the same text the guest gets).
pub fn validate(sql: &str, params: &[DbValue]) -> Result<(), String> {
    if sql.trim().is_empty() {
        return Err("empty statement".to_string());
    }
    if sql.len() > MAX_SQL_BYTES {
        return Err(format!("statement is longer than {MAX_SQL_BYTES} bytes"));
    }
    if params.len() > MAX_PARAMS {
        return Err(format!("more than {MAX_PARAMS} parameters"));
    }
    for (i, param) in params.iter().enumerate() {
        let size = match param {
            DbValue::Text(s) => s.len(),
            DbValue::Bytes(b) => b.len(),
            _ => 0,
        };
        if size > MAX_PARAM_BYTES {
            return Err(format!("parameter {i} is larger than {MAX_PARAM_BYTES} bytes"));
        }
    }
    Ok(())
}

/// The named connections and the runtime their queries run on.
pub struct DbService {
    connections: BTreeMap<String, Arc<dyn DbConnection>>,
    writers: BTreeMap<String, StatementPool>,
    runtime: LazyLock<tokio::runtime::Runtime, fn() -> tokio::runtime::Runtime>,
    /// Per-query bound; [`QUERY_TIMEOUT`] unless a test shortens it.
    pub timeout: Duration,
}

struct StatementPool {
    owner: String,
    connection: Arc<dyn DbConnection>,
    statements: BTreeMap<String, String>,
}

impl Default for DbService {
    fn default() -> Self {
        Self {
            connections: BTreeMap::new(),
            writers: BTreeMap::new(),
            runtime: LazyLock::new(build_runtime),
            timeout: QUERY_TIMEOUT,
        }
    }
}

impl DbService {
    /// Open a pool per `[db.<name>]` section. Each `url_file` must hold one
    /// `mysql://` URL; the error names the file, never the URL.
    pub fn from_config(config: &BTreeMap<String, DbConnectionConfig>) -> anyhow::Result<Self> {
        let mut svc = Self::default();
        for (name, cfg) in config {
            let text = std::fs::read_to_string(&cfg.url_file)
                .map_err(|e| anyhow::anyhow!("db.{name}: cannot read url_file {}: {e}", cfg.url_file.display()))?;
            let url = text.trim();
            if !url.starts_with("mysql://") {
                anyhow::bail!("db.{name}: url_file {} must contain one mysql:// URL", cfg.url_file.display());
            }
            let conn = MysqlConnection::new(url).map_err(|e| anyhow::anyhow!("db.{name}: {e}"))?;
            if cfg.write_plugin.is_some() || !cfg.statements.is_empty() {
                let owner = cfg.write_plugin.as_deref().unwrap_or("").trim();
                if owner.is_empty() || cfg.statements.is_empty() {
                    anyhow::bail!("db.{name}: a writer requires write_plugin and named statements");
                }
                for (key, sql) in &cfg.statements {
                    if key.trim().is_empty() || validate(sql, &[]).is_err() {
                        anyhow::bail!("db.{name}: invalid prepared statement {key:?}");
                    }
                }
                svc.writers.insert(name.clone(), StatementPool {
                    owner: owner.to_owned(),
                    connection: Arc::new(conn),
                    statements: cfg.statements.clone(),
                });
            } else {
                svc.insert(name, Arc::new(conn));
            }
        }
        Ok(svc)
    }

    /// Register `conn` under `name`, replacing any earlier connection of that name.
    pub fn insert(&mut self, name: &str, conn: Arc<dyn DbConnection>) {
        self.connections.insert(name.to_string(), conn);
    }

    pub fn connection(&self, name: &str) -> Option<Arc<dyn DbConnection>> {
        self.connections.get(name).cloned()
    }

    pub(crate) fn execute_named(
        &self,
        client: &mut DbClient,
        plugin: &str,
        connection: &str,
        statement: &str,
        params: Vec<String>,
    ) -> Result<u64, String> {
        let pool = self.writers.get(connection)
            .filter(|pool| pool.owner == plugin)
            .ok_or_else(|| "no named-statement connection granted".to_owned())?;
        let sql = pool.statements.get(statement)
            .ok_or_else(|| "unknown prepared statement".to_owned())?;
        if params.len() > MAX_PARAMS {
            return Err("too many parameters".to_owned());
        }
        let params: Vec<_> = params.into_iter().map(DbValue::Text).collect();
        validate(sql, &params)?;
        client.submit(self, Arc::clone(&pool.connection), sql.clone(), params)
    }

    fn runtime(&self) -> &tokio::runtime::Runtime {
        &self.runtime
    }
}

fn build_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("beichen-db")
        .enable_all()
        .build()
        .expect("start the beichen-db runtime")
}


/// One finished query: the id `query` returned and the rows or the error text.
#[derive(Debug)]
pub struct DbResult {
    pub request_id: u64,
    pub outcome: Result<Vec<Row>, String>,
}

/// One plugin's queries: its request ids, its in-flight count, and the channel
/// finished results return on. Created on the plugin's first `query`.
pub struct DbClient {
    next_id: u64,
    in_flight: usize,
    done_tx: Sender<DbResult>,
    done_rx: Receiver<DbResult>,
}

/// Completes a submitted request even when its Tokio task unwinds or is
/// cancelled. Without this guard, a panic before `tx.send` leaves the client's
/// in-flight count pinned forever because `take` only sees finished results.
struct DbResultGuard {
    tx: Sender<DbResult>,
    request_id: u64,
    sent: bool,
}

impl DbResultGuard {
    fn send(mut self, outcome: Result<Vec<Row>, String>) {
        let _ = self.tx.send(DbResult { request_id: self.request_id, outcome });
        self.sent = true;
    }
}

impl Drop for DbResultGuard {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send(DbResult {
                request_id: self.request_id,
                outcome: Err("query task ended unexpectedly".to_string()),
            });
        }
    }
}

impl Default for DbClient {
    fn default() -> Self {
        let (done_tx, done_rx) = channel();
        Self { next_id: 0, in_flight: 0, done_tx, done_rx }
    }
}

impl DbClient {
    /// Queue one statement on `svc`'s runtime and return its request id. The
    /// statement must already be [`validate`]d. A refusal runs nothing.
    pub fn submit(
        &mut self,
        svc: &DbService,
        conn: Arc<dyn DbConnection>,
        sql: String,
        params: Vec<DbValue>,
    ) -> Result<u64, String> {
        if self.in_flight >= MAX_IN_FLIGHT {
            return Err("too many queries in flight".to_string());
        }
        self.next_id += 1;
        let id = self.next_id;
        self.in_flight += 1;
        let tx = self.done_tx.clone();
        let timeout = svc.timeout;
        svc.runtime().spawn(async move {
            let result = DbResultGuard { tx, request_id: id, sent: false };
            let outcome = match tokio::time::timeout(timeout, conn.run(sql, params)).await {
                Ok(outcome) => outcome,
                Err(_) => Err("query timed out".to_string()),
            };
            // The receiver lives in the same plugin state; a send after the
            // plugin unloads has nobody left to tell, so the error is ignored.
            result.send(outcome);
        });
        Ok(id)
    }

    /// The results finished since the last call. Each one frees its in-flight slot.
    pub fn take(&mut self) -> Vec<DbResult> {
        let done: Vec<DbResult> = self.done_rx.try_iter().collect();
        self.in_flight -= done.len();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A connection that answers from a closure, counting how often it ran.
    struct Fake<F: Fn(&str, &[DbValue]) -> Result<Vec<Row>, String> + Send + Sync + 'static> {
        runs: AtomicUsize,
        answer: F,
    }

    impl<F: Fn(&str, &[DbValue]) -> Result<Vec<Row>, String> + Send + Sync + 'static> DbConnection for Fake<F> {
        fn run(&self, sql: String, params: Vec<DbValue>) -> RunFuture {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let outcome = (self.answer)(&sql, &params);
            Box::pin(async move { outcome })
        }
    }

    fn fake<F>(answer: F) -> Arc<Fake<F>>
    where
        F: Fn(&str, &[DbValue]) -> Result<Vec<Row>, String> + Send + Sync + 'static,
    {
        Arc::new(Fake { runs: AtomicUsize::new(0), answer })
    }

    /// Poll `client` until `n` results arrived, or give up after a few seconds.
    fn collect(client: &mut DbClient, n: usize) -> Vec<DbResult> {
        let mut out = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while out.len() < n && std::time::Instant::now() < deadline {
            out.extend(client.take());
            std::thread::sleep(Duration::from_millis(2));
        }
        out
    }

    #[test]
    fn result_runs_and_returns_rows_with_its_request_id() {
        let mut svc = DbService::default();
        svc.insert("lp", fake(|sql, params| {
            assert_eq!(sql, "SELECT ?");
            assert_eq!(params, [DbValue::Text("x".into())]);
            Ok(vec![vec![DbValue::Int(7), DbValue::Null]])
        }));
        let mut client = DbClient::default();
        let conn = svc.connection("lp").expect("registered");
        let id = client
            .submit(&svc, conn, "SELECT ?".into(), vec![DbValue::Text("x".into())])
            .expect("submitted");
        let done = collect(&mut client, 1);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].request_id, id);
        assert_eq!(done[0].outcome, Ok(vec![vec![DbValue::Int(7), DbValue::Null]]));
    }

    #[test]
    fn named_operations_are_owner_scoped_bound_and_share_query_ids() {
        let mut svc = DbService::default();
        svc.insert("read", fake(|_, _| Ok(vec![])));
        svc.writers.insert("edit".into(), StatementPool {
            owner: "roles".into(),
            connection: fake(|sql, params| {
                assert_eq!(sql, "UPDATE members SET tag = ? WHERE id = ?");
                assert_eq!(params, [DbValue::Text("guest's tag".into()), DbValue::Text("1".into())]);
                Ok(vec![])
            }),
            statements: BTreeMap::from([("set-tag".into(), "UPDATE members SET tag = ? WHERE id = ?".into())]),
        });
        let mut client = DbClient::default();
        assert!(svc.connection("edit").is_none());
        assert!(svc.execute_named(&mut client, "other", "edit", "set-tag", vec![]).is_err());
        assert!(svc.execute_named(&mut client, "roles", "edit", "SELECT 1", vec![]).is_err());
        assert!(svc.execute_named(&mut client, "roles", "read", "set-tag", vec![]).is_err());
        assert!(svc.execute_named(&mut client, "roles", "edit", "set-tag", vec!["x".repeat(MAX_PARAM_BYTES + 1)]).is_err());
        let read = client.submit(&svc, svc.connection("read").unwrap(), "SELECT 1".into(), vec![]).unwrap();
        let write = svc.execute_named(&mut client, "roles", "edit", "set-tag", vec!["guest's tag".into(), "1".into()]).unwrap();
        assert_ne!(read, write);
        let done = collect(&mut client, 2);
        for id in [read, write] {
            assert!(done.iter().any(|r| r.request_id == id && r.outcome.is_ok()));
        }
    }

    #[test]
    fn in_flight_bound_refuses_until_results_are_taken() {
        let mut svc = DbService::default();
        svc.insert("lp", fake(|_, _| Ok(Vec::new())));
        let mut client = DbClient::default();
        for _ in 0..MAX_IN_FLIGHT {
            let conn = svc.connection("lp").unwrap();
            client.submit(&svc, conn, "SELECT 1".into(), Vec::new()).expect("within the bound");
        }
        let conn = svc.connection("lp").unwrap();
        assert_eq!(
            client.submit(&svc, conn.clone(), "SELECT 1".into(), Vec::new()),
            Err("too many queries in flight".to_string()),
        );
        // Finished but untaken results still hold their slots.
        let done = collect(&mut client, MAX_IN_FLIGHT);
        assert_eq!(done.len(), MAX_IN_FLIGHT);
        assert!(client.submit(&svc, conn, "SELECT 1".into(), Vec::new()).is_ok());
    }

    #[test]
    fn a_panicking_query_releases_its_in_flight_slot() {
        struct Panic;
        impl DbConnection for Panic {
            fn run(&self, _sql: String, _params: Vec<DbValue>) -> RunFuture {
                panic!("query connection panic");
            }
        }

        let mut svc = DbService::default();
        svc.insert("lp", Arc::new(Panic));
        let mut client = DbClient::default();
        let conn = svc.connection("lp").expect("registered");
        let id = client.submit(&svc, conn.clone(), "SELECT 1".into(), Vec::new()).expect("submitted");
        let done = collect(&mut client, 1);
        assert_eq!(done.len(), 1, "a panicking task must still complete its request");
        assert_eq!(done[0].request_id, id);
        assert_eq!(done[0].outcome, Err("query task ended unexpectedly".to_string()));
        assert_eq!(client.in_flight, 0, "taking the panic result frees the slot");
        client.submit(&svc, conn, "SELECT 1".into(), Vec::new()).expect("the released slot accepts another query");
    }

    #[test]
    fn a_slow_query_times_out_with_its_own_error() {
        let mut svc = DbService::default();
        svc.timeout = Duration::from_millis(50);
        svc.insert("lp", Arc::new(Slow));
        let mut client = DbClient::default();
        let conn = svc.connection("lp").unwrap();
        client.submit(&svc, conn, "SELECT SLEEP(60)".into(), Vec::new()).unwrap();
        let done = collect(&mut client, 1);
        assert_eq!(done[0].outcome, Err("query timed out".to_string()));
    }

    /// A statement that never finishes on its own.
    struct Slow;
    impl DbConnection for Slow {
        fn run(&self, _sql: String, _params: Vec<DbValue>) -> RunFuture {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(Vec::new())
            })
        }
    }

    #[test]
    fn row_sink_enforces_row_and_byte_bounds() {
        let mut sink = RowSink::default();
        for _ in 0..MAX_ROWS {
            sink.push(vec![DbValue::Int(1)]);
        }
        assert!(sink.finish().is_ok());

        let mut sink = RowSink::default();
        for _ in 0..=MAX_ROWS {
            sink.push(vec![DbValue::Int(1)]);
        }
        assert_eq!(sink.finish(), Err(format!("result has more than {MAX_ROWS} rows")));

        let mut sink = RowSink::default();
        sink.push(vec![DbValue::Bytes(vec![0; MAX_RESULT_BYTES])]);
        sink.push(vec![DbValue::Int(1)]);
        assert_eq!(sink.finish(), Err(format!("result is larger than {MAX_RESULT_BYTES} bytes")));
    }

    #[test]
    fn validate_refuses_oversized_and_empty_input() {
        assert_eq!(validate("   ", &[]), Err("empty statement".to_string()));
        let long = "x".repeat(MAX_SQL_BYTES + 1);
        assert!(validate(&long, &[]).is_err());
        let many = vec![DbValue::Null; MAX_PARAMS + 1];
        assert!(validate("SELECT 1", &many).is_err());
        let big = [DbValue::Text("y".repeat(MAX_PARAM_BYTES + 1))];
        assert_eq!(validate("SELECT ?", &big), Err(format!("parameter 0 is larger than {MAX_PARAM_BYTES} bytes")));
        assert!(validate("SELECT ?", &[DbValue::Text("ok".into())]).is_ok());
    }

    #[test]
    fn from_config_refuses_a_missing_or_non_mysql_url_file() {
        let dir = std::env::temp_dir().join(format!("beichen-db-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.url");
        std::fs::write(&bad, "postgres://nope\n").unwrap();
        let mut cfg = BTreeMap::new();
        cfg.insert("lp".to_string(), DbConnectionConfig { url_file: bad.clone(), ..Default::default() });
        let err = DbService::from_config(&cfg).err().expect("refused").to_string();
        assert!(err.contains("must contain one mysql:// URL"), "{err}");
        assert!(!err.contains("postgres"), "the URL must not leak into the error: {err}");

        cfg.insert("lp".to_string(), DbConnectionConfig { url_file: dir.join("missing.url"), ..Default::default() });
        assert!(DbService::from_config(&cfg).err().expect("refused").to_string().contains("cannot read url_file"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mysql_pool_opts_configure_idle_ttl_eviction_and_zero_min_idle() {
        let opts = build_mysql_opts("mysql://user:pass@127.0.0.1:3306/lp_db").expect("valid URL");
        assert_eq!(opts.pool_opts().inactive_connection_ttl(), IDLE_CONNECTION_TTL);
        assert_eq!(opts.pool_opts().ttl_check_interval(), TTL_CHECK_INTERVAL);
        assert_eq!(opts.pool_opts().constraints().min(), 0);
        assert_eq!(opts.conn_ttl(), Some(IDLE_CONNECTION_TTL));

        // Explicit URL overrides are respected while still keeping min idle = 0.
        let custom = build_mysql_opts(
            "mysql://user:pass@127.0.0.1:3306/lp_db?inactive_connection_ttl=120&ttl_check_interval=30&conn_ttl=180",
        )
        .expect("custom URL");
        assert_eq!(custom.pool_opts().inactive_connection_ttl(), Duration::from_secs(120));
        assert_eq!(custom.pool_opts().ttl_check_interval(), Duration::from_secs(30));
        assert_eq!(custom.pool_opts().constraints().min(), 0);
        assert_eq!(custom.conn_ttl(), Some(Duration::from_secs(180)));
    }

    #[test]
    fn stale_connection_retry_retries_once_on_io_or_closed_socket_and_never_on_server_error() {
        assert!(is_stale_connection_error(&mysql_async::Error::Io(
            mysql_async::IoError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed",
            ))
        )));
        assert!(is_stale_connection_error(&mysql_async::Error::Driver(
            mysql_async::DriverError::ConnectionClosed
        )));
        assert!(!is_stale_connection_error(&mysql_async::Error::Server(
            mysql_async::ServerError {
                code: 1064,
                message: "syntax error".into(),
                state: "42000".into(),
            }
        )));

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();

        // 1. Stale socket on attempt 1 succeeds on retry attempt 2.
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|is_retry| {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        assert!(!is_retry);
                        Err(QueryAttemptError::Exec(mysql_async::Error::Driver(
                            mysql_async::DriverError::ConnectionClosed,
                        )))
                    } else {
                        assert!(is_retry);
                        Ok(vec![vec![DbValue::Int(42)]])
                    }
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(res, Ok(vec![vec![DbValue::Int(42)]]));

        // 2. Server SQL error does NOT retry.
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|_| {
                attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    Err(QueryAttemptError::Exec(mysql_async::Error::Server(
                        mysql_async::ServerError {
                            code: 1146,
                            message: "table missing".into(),
                            state: "42S02".into(),
                        },
                    )))
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(res.unwrap_err().contains("server error"));

        // 3. Two consecutive stale-socket Io errors stop after one retry and surface error.
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|_| {
                attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    Err(QueryAttemptError::Exec(mysql_async::Error::Io(
                        mysql_async::IoError::Io(std::io::Error::new(
                            std::io::ErrorKind::BrokenPipe,
                            "broken pipe",
                        )),
                    )))
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(res, Err("statement failed".to_string()));
    }

    #[test]
    fn stale_connect_retries_once_without_retrying_stream() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // 1. Stale EOF during Connect retries once and succeeds.
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|is_retry| {
                let n = attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        assert!(!is_retry);
                        Err(QueryAttemptError::Connect(mysql_async::Error::Io(
                            mysql_async::IoError::Io(std::io::Error::new(
                                std::io::ErrorKind::UnexpectedEof,
                                "connection closed",
                            )),
                        )))
                    } else {
                        assert!(is_retry);
                        Ok(vec![vec![DbValue::Int(7)]])
                    }
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(res, Ok(vec![vec![DbValue::Int(7)]]));

        // 2. Two consecutive stale Connect errors stop after one retry.
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|_| {
                attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    Err(QueryAttemptError::Connect(mysql_async::Error::Io(
                        mysql_async::IoError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "connection closed",
                        )),
                    )))
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(res, Err("database unavailable".to_string()));

        // 3. Stream errors do NOT retry (statement may already have mutated state).
        let attempts = AtomicUsize::new(0);
        let res: Result<Vec<Row>, String> = rt.block_on(async {
            run_with_stale_retry(|_| {
                attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    Err(QueryAttemptError::Stream(mysql_async::Error::Io(
                        mysql_async::IoError::Io(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "bytes remaining on stream",
                        )),
                    )))
                }
            })
            .await
            .map_err(QueryAttemptError::into_guest_error)
        });
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(res, Err("statement failed".to_string()));
    }

    /// Run against a disposable loopback database with the permission procedures installed.
    /// Use the same binary prepared calls and text parameters as the guest, including
    /// the trailing status result; a subsequent query must still see the committed row.
    #[test]
    #[ignore = "requires an isolated MariaDB permission fixture"]
    fn mysql_prepared_permission_calls() {
        let url = std::env::var("BEICHEN_DB_FIXTURE_URL").expect("BEICHEN_DB_FIXTURE_URL");
        let opts = mysql_async::Opts::from_url(&url).unwrap();
        assert_eq!(opts.ip_or_hostname(), "127.0.0.1");
        assert_eq!(opts.db_name(), Some("beichen_perms_test"));
        let conn = MysqlConnection::new(&url).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let uuid = "00000000-0000-4000-8000-000000000123";
        let run = |sql: &str, values: &[&str]| {
            let params = values.iter().map(|s| DbValue::Text((*s).into())).collect();
            rt.block_on(conn.run(sql.into(), params)).expect("prepared statement")
        };
        let read = "SELECT permission FROM luckperms_user_permissions WHERE uuid = ? AND permission = ?";
        for value in ["1", "0"] {
            run("CALL beichen_perms_set_user_permission(?,?,?,?,?,?,?)",
                &[uuid, "fixture.node", value, "global", "global", "0", "{}"]);
            assert_eq!(run(read, &[uuid, "fixture.node"]), vec![vec![DbValue::Text("fixture.node".into())]]);
        }
        run("CALL beichen_perms_unset_user_permission(?,?,?,?,?)",
            &[uuid, "fixture.node", "global", "global", "{}"]);
        assert!(run(read, &[uuid, "fixture.node"]).is_empty());
    }

    /// Against a real MariaDB. `BEICHEN_DB_SMOKE_URL=mysql://beichen_lp:<pw>@127.0.0.1:25881/luckperms_db
    /// cargo test -p beichen-server --lib -- --ignored mysql_smoke`. Covers a bound SELECT, a stacked
    /// statement the server refuses, a placeholder without a value, and the row bound on a 20 000-row result.
    #[test]
    #[ignore = "needs BEICHEN_DB_SMOKE_URL pointing at a MariaDB with the luckperms tables"]
    fn mysql_smoke() {
        let url = std::env::var("BEICHEN_DB_SMOKE_URL").expect("BEICHEN_DB_SMOKE_URL");
        let conn = MysqlConnection::new(&url).expect("a mysql:// URL");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let rows = rt
            .block_on(conn.run(
                "SELECT permission FROM luckperms_user_permissions WHERE uuid = ? ORDER BY id".into(),
                vec![DbValue::Text("11111111-2222-3333-4444-555555555555".into())],
            ))
            .expect("bound select");
        assert_eq!(rows, vec![vec![DbValue::Text("a.b".into())]]);
        let stacked = rt.block_on(conn.run("SELECT 1; SELECT 2".into(), Vec::new()));
        assert!(stacked.is_err(), "stacked statements are refused by the server: {stacked:?}");
        let missing = rt.block_on(conn.run("SELECT ? AS x".into(), Vec::new()));
        assert!(missing.is_err(), "a placeholder without a value is refused: {missing:?}");
        let big = rt.block_on(conn.run("SELECT seq FROM seq_1_to_20000".into(), Vec::new()));
        assert_eq!(big, Err(format!("result has more than {MAX_ROWS} rows")));
    }
}
