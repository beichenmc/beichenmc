//! The result-row contract shared with `tools/bots/lib/harness.js`.
//!
//! A scenario writes exactly the object `H.finish()` writes, so
//! `tools/bots/diff-results.js` compares an Azalea run against a mineflayer run
//! with no changes on the JS side. Field-for-field:
//!
//! ```json
//! { "scenario", "target", "version", "timestamp", "pass",
//!   "summary": { "total", "passed", "failed" },
//!   "checks":  [ { "name", "pass", "actual", "expected", ["tolerance"] } ],
//!   "metrics": { ... },
//!   "decodeErrors": [], "chunkViolations": [], "chatGaps": [] }
//! ```
//!
//! `decodeErrors` is the one field that matters more on this side. Azalea logs a
//! packet it cannot decode and drops it, so `decode_gate` collects those ERROR
//! events and `finish()` fails the run on any of them: the Rust counterpart of
//! the `attachDecodeGuard` gate in the Node harness.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Serialize, Clone, Debug)]
pub struct Check {
    pub name: String,
    pub pass: bool,
    pub actual: Value,
    pub expected: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tolerance: Option<f64>,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Summary {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
}

#[derive(Serialize, Clone, Debug)]
pub struct DecodeError {
    pub bot: String,
    pub state: String,
    pub packet: String,
    pub error: String,
}

#[derive(Clone, Debug)]
pub struct Result {
    pub scenario: String,
    pub target: String,
    pub version: String,
    pub rows: Vec<Check>,
    pub metrics: Map<String, Value>,
    pub decode_errors: Vec<DecodeError>,
}

impl Result {
    #[must_use]
    pub fn new(scenario: &str, host: &str, port: u16) -> Self {
        Self {
            scenario: scenario.to_owned(),
            target: format!("{host}:{port}"),
            version: crate::MC_VERSION.to_owned(),
            rows: Vec::new(),
            metrics: Map::new(),
            decode_errors: Vec::new(),
        }
    }

    /// `H.checks().check(name, ok, actual, expected)`.
    pub fn check(
        &mut self,
        name: &str,
        ok: bool,
        actual: impl Into<Value>,
        expected: impl Into<Value>,
    ) {
        self.rows.push(Check {
            name: name.to_owned(),
            pass: ok,
            actual: actual.into(),
            expected: expected.into(),
            tolerance: None,
        });
    }

    /// `H.checks().approx(name, actual, expected, tol)`.
    pub fn approx(&mut self, name: &str, actual: f64, expected: f64, tol: f64) {
        let ok = actual.is_finite() && expected.is_finite() && (actual - expected).abs() <= tol;
        self.rows.push(Check {
            name: name.to_owned(),
            pass: ok,
            actual: json_num(actual),
            expected: json_num(expected),
            tolerance: Some(tol),
        });
    }

    pub fn metric(&mut self, key: &str, v: impl Into<Value>) {
        self.metrics.insert(key.to_owned(), v.into());
    }

    /// Round to `places` decimals, like the JS scripts do before writing a
    /// metric (`Math.round(v * 100) / 100`).
    pub fn metric_rounded(&mut self, key: &str, v: f64, places: u32) {
        self.metric(key, json_num(round(v, places)));
    }

    /// `H.finish()`: fold the decode gate into `checks`, print the PASS/FAIL
    /// table, write `<scenario>-<host>-<port>.json`, return overall pass.
    pub fn finish(&mut self, out_dir: &Path) -> eyre::Result<bool> {
        self.decode_errors.extend(crate::decode_gate::take_errors());
        if !self.decode_errors.is_empty() {
            let sample: Vec<&DecodeError> = self.decode_errors.iter().take(20).collect();
            self.check(
                "client_decode_errors",
                false,
                serde_json::to_value(&sample)?,
                serde_json::json!({ "count": 0 }),
            );
            for e in self.decode_errors.iter().take(20) {
                println!(
                    "DECODE-ERROR  bot={} state={} packet={}  {}",
                    e.bot, e.state, e.packet, e.error
                );
            }
        }

        let failed = self.rows.iter().filter(|r| !r.pass).count();
        let summary = Summary {
            total: self.rows.len(),
            passed: self.rows.len() - failed,
            failed,
        };
        let pass = summary.failed == 0;

        for r in &self.rows {
            let mut line = format!(
                "{}  {}{}{}",
                if r.pass { "PASS" } else { "FAIL" },
                r.name,
                if r.actual.is_null() {
                    String::new()
                } else {
                    format!("  actual={}", r.actual)
                },
                if r.expected.is_null() {
                    String::new()
                } else {
                    format!("  expected={}", r.expected)
                },
            );
            if let Some(t) = r.tolerance {
                line.push_str(&format!("  tol={t}"));
            }
            println!("{line}");
        }

        std::fs::create_dir_all(out_dir)?;
        let file: PathBuf = out_dir.join(format!(
            "{}-{}.json",
            self.scenario,
            self.target.replace(':', "-")
        ));
        let doc = serde_json::json!({
            "scenario": self.scenario,
            "target": self.target,
            "version": self.version,
            "timestamp": utc_now(),
            "pass": pass,
            "summary": summary,
            "checks": self.rows,
            "metrics": Value::Object(self.metrics.clone()),
            "decodeErrors": self.decode_errors,
            "chunkViolations": [],
            "chatGaps": [],
        });
        std::fs::write(&file, serde_json::to_string_pretty(&doc)?)?;
        println!(
            "{} {} {}/{} -> {}",
            if pass { "PASS" } else { "FAIL" },
            self.scenario,
            summary.passed,
            summary.total,
            file.display()
        );
        Ok(pass)
    }
}

#[must_use]
pub fn round(v: f64, places: u32) -> f64 {
    let f = 10f64.powi(places as i32);
    (v * f).round() / f
}

/// Numbers in the JS results are plain JSON numbers; NaN/inf must not produce
/// invalid JSON, so they serialize as `null` (the JS side's `?? null`).
#[must_use]
pub fn json_num(v: f64) -> Value {
    if v.is_finite() {
        Value::from(v)
    } else {
        Value::Null
    }
}

#[must_use]
pub fn vec3_json(v: [f64; 3]) -> Value {
    Value::Array(v.iter().map(|n| json_num(*n)).collect())
}

#[must_use]
pub fn utc_now() -> String {
    // RFC3339 without pulling chrono in: the harness only needs
    // `new Date().toISOString()`-shaped text for eyeballing.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    let (h, m, s) = ((secs % 86_400) / 3_600, (secs % 3_600) / 60, secs % 60);
    let (y, mo, d) = civil_from_days(days as i64);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}.000Z")
}

// Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
