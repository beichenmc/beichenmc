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
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};

use serde_json::{Value, json};

/// Queue bound for event lines. At one 1 Hz sample per player plus round
/// traffic this is minutes of backlog; a full queue drops the line and
/// counts it rather than stalling the tick thread.
const EVENT_QUEUE_CAP: usize = 65_536;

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

/// `events.jsonl` writer. Lines are appended in submission order by one
/// thread; when the live file exceeds `max_bytes` it is moved aside to
/// `events-1.jsonl` (replacing the previous sibling), exactly like
/// `EventLog.appendOne` (`agent.events-max-bytes`, default 5 MiB).
pub struct EventSink {
    tx: SyncSender<String>,
    dropped: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl EventSink {
    /// Spawn the writer for `path` (`<world>/meetups/events.jsonl`).
    pub fn start(path: PathBuf, max_bytes: u64) -> Self {
        let (tx, rx) = sync_channel::<String>(EVENT_QUEUE_CAP);
        let handle = match std::thread::Builder::new()
            .name("events-writer".into())
            .spawn(move || {
                let mut writer = EventFile::open(path, max_bytes);
                while let Ok(line) = rx.recv() {
                    writer.append(&line);
                }
            }) {
            Ok(h) => Some(h),
            Err(e) => {
                tracing::error!("failed to spawn events writer thread: {e}");
                None
            }
        };
        EventSink {
            tx,
            dropped: Arc::new(AtomicU64::new(0)),
            handle,
        }
    }

    /// Queue one event. Never blocks; a full queue drops the line.
    pub fn log(&self, ts_epoch: i64, kind: &str, payload: &Value) {
        match self.tx.try_send(event_line(ts_epoch, kind, payload)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Lines dropped because the writer fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Drain every queued line, then stop the writer thread (explicit shutdown).
    pub fn close(self) {
        let EventSink { tx, handle, .. } = self;
        drop(tx);
        if let Some(handle) = handle {
            let _ = handle.join();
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
}
