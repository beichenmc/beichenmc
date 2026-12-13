//! `db` interface: `db.query` and `db.take-results` over the operator's
//! `[db.<name>]` connections (`plugins/db.rs` holds the bounds and the workers).
//! Only the query connection accepts guest SQL. The separate optional writer
//! accepts operator-defined names and bound text values, never SQL from guests.

use super::super::ctx::ServerCtx;
use super::super::db::{DbClient, DbResult, DbValue, validate};
use super::Api;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

impl Api<'_> {
    /// `db.query`: validate, then queue on this plugin's client (created on its
    /// first query). A refusal returns the text the guest gets and runs nothing.
    pub fn db_query(&mut self, sql: String, params: Vec<DbValue>) -> Result<u64, String> {
        let Some(name) = self.shared.db_connection.clone() else {
            return Err(
                "no database connection granted: the manifest needs [db] allow = true and connection = \"<name>\""
                    .to_string(),
            );
        };
        let Some(db_service) = self.server.db_slot().get::<crate::db::DbService>() else {
            return Err(format!("database connection {name:?} is not configured ([db.{name}] in server.toml)"));
        };
        let Some(conn) = db_service.connection(&name) else {
            return Err(format!("database connection {name:?} is not configured ([db.{name}] in server.toml)"));
        };
        validate(&sql, &params)?;
        let client = self.shared.db.get_or_insert_with(DbClient::default);
        client.submit(db_service, conn, sql, params)
    }

    /// `db.take-results`: this plugin's finished queries, each exactly once.
    pub fn db_take_results(&mut self) -> Vec<DbResult> {
        self.shared.db.as_mut().map(DbClient::take).unwrap_or_default()
    }
}

impl beichen_plugin_host::db_write::beichenmc::db_write::db_write::Host for ServerCtx {
    fn execute(&mut self, statement: String, params: Vec<String>) -> R<Result<u64, String>> {
        beichen_plugin_host::stats::name_host_call("db_write.execute");
        let api = self.api()?;
        let Some(name) = api.shared.db_write_connection.as_deref() else {
            return Ok(Err("no named-statement connection granted".into()));
        };
        let Some(svc) = api.server.db_slot().get::<crate::db::DbService>() else {
            return Ok(Err("database not configured".into()));
        };
        let client = api.shared.db.get_or_insert_with(DbClient::default);
        Ok(svc.execute_named(client, api.plugin, name, &statement, params))
    }
}

impl wit::db::Host for ServerCtx {
    fn query(&mut self, sql: String, params: Vec<wit::db::DbValue>) -> R<Result<u64, String>> {
        let mut api = self.api()?;
        Ok(api.db_query(sql, params.into_iter().map(from_wit).collect()))
    }

    fn take_results(&mut self) -> R<Vec<wit::db::DbResult>> {
        let mut api = self.api()?;
        Ok(api.db_take_results().into_iter().map(to_wit_result).collect())
    }
}

fn from_wit(value: wit::db::DbValue) -> DbValue {
    match value {
        wit::db::DbValue::Null => DbValue::Null,
        wit::db::DbValue::Int(i) => DbValue::Int(i),
        wit::db::DbValue::Real(f) => DbValue::Real(f),
        wit::db::DbValue::Text(s) => DbValue::Text(s),
        wit::db::DbValue::Bytes(b) => DbValue::Bytes(b),
    }
}

fn to_wit_value(value: DbValue) -> wit::db::DbValue {
    match value {
        DbValue::Null => wit::db::DbValue::Null,
        DbValue::Int(i) => wit::db::DbValue::Int(i),
        DbValue::Real(f) => wit::db::DbValue::Real(f),
        DbValue::Text(s) => wit::db::DbValue::Text(s),
        DbValue::Bytes(b) => wit::db::DbValue::Bytes(b),
    }
}

fn to_wit_result(result: DbResult) -> wit::db::DbResult {
    let outcome = match result.outcome {
        Ok(rows) => wit::db::DbOutcome::Rows(
            rows.into_iter().map(|row| row.into_iter().map(to_wit_value).collect()).collect(),
        ),
        Err(message) => wit::db::DbOutcome::Error(message),
    };
    wit::db::DbResult { request_id: result.request_id, outcome }
}
