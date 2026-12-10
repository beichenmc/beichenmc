//! Off-thread `events.jsonl` writer for plugin observability (the Java
//! plugin's `agent/EventLog`, written from its async scheduler). The
//! tick thread only formats a line and hands it over; all disk I/O happens
//! on a dedicated thread.
//! Moved verbatim from the game SDK's `sinks` module (which keeps the
//! shared `event_line` format, `EVENT_QUEUE_CAP`, `atomic_write` and
//! `LatestWriter`); the server hosts the sink so a guest's event stream is
//! written by the host, not the game crate. `event_line`/`EVENT_QUEUE_CAP`
//! are copied privately: the JSONL envelope must stay byte-identical to the
//! SDK's `event_line` (`EventLog.log` parity).
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, LazyLock};

use rustc_hash::FxHashMap;
use serde_json::{Value, json};

/// Queue bound for the shared event-writer channel. At one 1 Hz sample per
/// player plus round traffic this is minutes of backlog; a full queue drops
/// the line and counts it rather than stalling the tick thread.
const EVENT_QUEUE_CAP: usize = 65_536;

enum SinkMsg {
    Open {
        id: u64,
        path: PathBuf,
        max_bytes: u64,
    },
    Line {
        id: u64,
        line: String,
    },
    Close {
        id: u64,
        ack: Option<SyncSender<()>>,
    },
}

static NEXT_SINK_ID: AtomicU64 = AtomicU64::new(1);

/// Single shared background `events.jsonl` writer thread serving all plugins.
static SHARED_EVENT_TX: LazyLock<Option<SyncSender<SinkMsg>>> = LazyLock::new(|| {
    let (tx, rx) = sync_channel::<SinkMsg>(EVENT_QUEUE_CAP);
    match std::thread::Builder::new()
        .name("events-writer".into())
        .spawn(move || {
            let mut files: FxHashMap<u64, EventFile> = FxHashMap::default();
            while let Ok(msg) = rx.recv() {
                match msg {
                    SinkMsg::Open {
                        id,
                        path,
                        max_bytes,
                    } => {
                        files.insert(id, EventFile::open(path, max_bytes));
                    }
                    SinkMsg::Line { id, line } => {
                        if let Some(writer) = files.get_mut(&id) {
                            writer.append(&line);
                        }
                    }
                    SinkMsg::Close { id, ack } => {
                        files.remove(&id);
                        if let Some(ack) = ack {
                            let _ = ack.send(());
                        }
                    }
                }
            }
        }) {
        Ok(_) => Some(tx),
        Err(e) => {
            tracing::error!("failed to spawn shared events writer thread: {e}");
            None
        }
    }
});

/// `EventLog.log` line: `{"ts_epoch":<s>,"type":…,"payload":{…}}` + `\n`.
/// Key order matches Gson's emission of the Java `JsonObject`.
fn event_line(ts_epoch: i64, kind: &str, payload: &Value) -> String {
    let mut line = json!({
        "ts_epoch": ts_epoch,
        "type": kind,
        "payload": payload,
    })
    .to_string();
    line.push('\n');
    line
}

/// Fast-path `EventLog.log` line from an already-serialized JSON payload string,
/// avoiding a `String -> serde_json::Value -> String` round-trip.
fn event_line_raw_json(ts_epoch: i64, kind: &str, raw_payload: &str) -> String {
    let trimmed = raw_payload.trim();
    if !trimmed.is_empty()
        && !trimmed.contains('\n')
        && !trimmed.contains('\r')
        && serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_ok()
    {
        use std::fmt::Write as _;
        let mut line = String::with_capacity(trimmed.len() + kind.len() + 48);
        let _ = write!(line, "{{\"ts_epoch\":{ts_epoch},\"type\":");
        if let Ok(escaped_kind) = serde_json::to_string(kind) {
            line.push_str(&escaped_kind);
            line.push_str(",\"payload\":");
            line.push_str(trimmed);
            line.push_str("}\n");
            return line;
        }
    }
    let payload = serde_json::from_str::<Value>(raw_payload)
        .unwrap_or_else(|_| Value::String(raw_payload.to_owned()));
    event_line(ts_epoch, kind, &payload)
}

/// `events.jsonl` writer handle backed by the single shared writer thread.
/// Lines are appended in submission order; when the live file exceeds
/// `max_bytes` it is moved aside to `events-1.jsonl` (replacing the previous
/// sibling), exactly like `EventLog.appendOne` (`agent.events-max-bytes`,
/// default 5 MiB).
pub struct EventSink {
    id: u64,
    dropped: Arc<AtomicU64>,
    closed: bool,
}

impl EventSink {
    /// Register a sink for `path` (`<world>/meetups/events.jsonl`) on the shared writer thread.
    pub fn start(path: PathBuf, max_bytes: u64) -> Self {
        let id = NEXT_SINK_ID.fetch_add(1, Ordering::Relaxed);
        if let Some(tx) = SHARED_EVENT_TX.as_ref() {
            let _ = tx.send(SinkMsg::Open {
                id,
                path,
                max_bytes,
            });
        }
        EventSink {
            id,
            dropped: Arc::new(AtomicU64::new(0)),
            closed: false,
        }
    }

    fn send_line(&self, line: String) {
        let Some(tx) = SHARED_EVENT_TX.as_ref() else {
            return;
        };
        match tx.try_send(SinkMsg::Line { id: self.id, line }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Queue one event. Never blocks; a full queue drops the line.
    pub fn log(&self, ts_epoch: i64, kind: &str, payload: &Value) {
        self.send_line(event_line(ts_epoch, kind, payload));
    }

    /// Queue one event whose payload is already a JSON string (avoids Value DOM round-trip).
    pub fn log_raw_json(&self, ts_epoch: i64, kind: &str, raw_payload: &str) {
        self.send_line(event_line_raw_json(ts_epoch, kind, raw_payload));
    }

    /// Lines dropped because the writer fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Drain every queued line for this sink, then release its file handle (explicit shutdown).
    pub fn close(mut self) {
        self.closed = true;
        if let Some(tx) = SHARED_EVENT_TX.as_ref() {
            let (ack_tx, ack_rx) = sync_channel(1);
            if tx
                .send(SinkMsg::Close {
                    id: self.id,
                    ack: Some(ack_tx),
                })
                .is_ok()
            {
                let _ = ack_rx.recv();
            }
        }
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        if !self.closed {
            if let Some(tx) = SHARED_EVENT_TX.as_ref() {
                let _ = tx.try_send(SinkMsg::Close {
                    id: self.id,
                    ack: None,
                });
            }
        }
    }
}

struct EventFile {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    size: u64,
}

impl EventFile {
    fn open(path: PathBuf, max_bytes: u64) -> Self {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        EventFile {
            path,
            max_bytes,
            file: None,
            size,
        }
    }

    fn append(&mut self, line: &str) {
        if self.size > self.max_bytes {
            self.rotate();
        }
        if self.file.is_none() {
            if let Some(parent) = self.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                Ok(f) => self.file = Some(f),
                Err(e) => {
                    tracing::warn!(
                        "[Agent] could not append event to {}: {e}",
                        self.path.display()
                    );
                    return;
                }
            }
        }
        if let Some(f) = self.file.as_mut() {
            if let Err(e) = f.write_all(line.as_bytes()) {
                tracing::warn!(
                    "[Agent] could not append event to {}: {e}",
                    self.path.display()
                );
                self.file = None;
                return;
            }
            self.size += line.len() as u64;
        }
    }

    /// `events.jsonl` → `events-1.jsonl` (the `.jsonl` → `-1.jsonl` rename
    /// of `EventLog.appendOne`).
    fn rotate(&mut self) {
        self.file = None;
        let stem = self
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "events".into());
        let backup = self.path.with_file_name(format!("{stem}-1.jsonl"));
        let _ = std::fs::remove_file(&backup);
        if let Err(e) = std::fs::rename(&self.path, &backup) {
            tracing::warn!("[Agent] could not rotate {}: {e}", self.path.display());
        }
        self.size = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beichen-sinks-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rotates_live_file_to_sibling_when_over_limit() {
        let dir = tmp_dir("rotate");
        let path = dir.join("events.jsonl");
        let sink = EventSink::start(path.clone(), 200);
        for i in 0..40 {
            sink.log(i, "items_cleared", &json!({"round": i, "count": 1}));
        }
        // Each rotation replaces the sibling, so only the newest sealed file survives.
        for _ in 0..200 {
            let live_has_last = std::fs::read_to_string(&path)
                .map(|s| s.contains("\"round\":39"))
                .unwrap_or(false);
            if live_has_last && dir.join("events-1.jsonl").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            dir.join("events-1.jsonl").exists(),
            "rotation sibling written"
        );
        let live = std::fs::read_to_string(&path).unwrap();
        let sealed = std::fs::read_to_string(dir.join("events-1.jsonl")).unwrap();
        assert!(
            live.contains("\"round\":39"),
            "newest line lands in the live file"
        );
        assert!(
            live.len() as u64 <= 200 + 80,
            "live file bounded by cap: {}",
            live.len()
        );
        assert!(!sealed.is_empty());
        for line in live.lines().chain(sealed.lines()) {
            let v: Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["type"], "items_cleared");
        }
        drop(sink);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_raw_json_matches_log_and_escapes_invalid() {
        let dir = tmp_dir("raw-json");
        let path = dir.join("events.jsonl");
        let sink = EventSink::start(path.clone(), 1024 * 1024);
        sink.log_raw_json(10, "ok_obj", r#"{"a":1,"b":"two"}"#);
        sink.log_raw_json(11, "multiline_obj", "{\n  \"x\": true\n}");
        sink.log_raw_json(12, "plain_str", "not-json\nline2");
        sink.close();
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<Value> = content
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["ts_epoch"], 10);
        assert_eq!(lines[0]["type"], "ok_obj");
        assert_eq!(lines[0]["payload"], json!({"a": 1, "b": "two"}));
        assert_eq!(lines[1]["ts_epoch"], 11);
        assert_eq!(lines[1]["payload"], json!({"x": true}));
        assert_eq!(lines[2]["ts_epoch"], 12);
        assert_eq!(lines[2]["payload"], json!("not-json\nline2"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
