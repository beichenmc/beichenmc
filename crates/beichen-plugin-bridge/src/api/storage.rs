//! `storage` interface — per-plugin KV, one `serde_yaml::Mapping`
//! (`data.yml`) serving both `storage.get`/`set`/`delete` (opaque bytes)
//! and the `GameHost::data_get`/`data_set` dotted-key YAML values, so a
//! read after a write sees the write across both surfaces. The data-file
//! calls (`append-file`/`write-file`/`rename-file`) queue on the fs-writer thread, in FIFO order with the file's other
//! jobs, so no mutation waits for the disk on the tick thread; a renamed file reads at its new name from the moment the call
//! returns. `remove-file` queues the unlink in the same FIFO. A store with a commit file fences publication and
//! deletion on the outcomes of earlier writes, not just their submission order. `read-file` answers from the queue or the disk;
//! a read of a path whose queued appends are not in memory still waits until that path's last queued job has run. The writer is one
//! FIFO thread, so that wait also covers jobs queued earlier to other paths (a per-path chain would not); jobs queued after it never
//! delay the read.
//! Every call is under the [`valid_store_path`] rule.
//!
//! The bodies live on [`PluginState`] (they need no `Server`), so they also
//! run in the `on-disable` window where `ServerCtx::api` is unavailable —
//! "state storage/log calls that need no `Server` stay available there".

use super::super::ctx::PluginState;
use super::super::ctx::ServerCtx;
use super::{Api, ApiR};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use beichen_plugin_host::bindings::beichenmc::plugin as wit;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// The path rule every plugin data-file call shares with
/// `world.create-level-from-bundle`: `name` is a path relative to the
/// plugin's data directory, with `/` separators, that stays inside it — not
/// empty, not absolute, no backslash, and no component other than a plain
/// name or `.` (so no `..`). Written once here so the bundle path check in
/// `world.rs` can call it too.
pub fn valid_store_path(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && std::path::Path::new(name).components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
        && !is_kv_mirror_file(name)
}

/// `data.yml` and `data.yml.tmp` are the store's own KV mirror (`PluginState::flush_data`). A guest file of either name would be
/// replaced by the next flush, so the names are refused however they are spelled.
fn is_kv_mirror_file(name: &str) -> bool {
    let mut parts = std::path::Path::new(name).components().filter_map(|c| match c {
        std::path::Component::Normal(p) => Some(p),
        _ => None,
    });
    matches!((parts.next(), parts.next()), (Some(p), None) if p == "data.yml" || p == "data.yml.tmp")
}

/// Like [`valid_store_path`], and also requires at least one normal path
/// component so canonical `"."` spellings (`"."`, `"./."`, `"./"`, …) are
/// rejected as a commit file.
pub fn valid_commit_file_path(name: &str) -> bool {
    valid_store_path(name)
        && std::path::Path::new(name)
            .components()
            .any(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Most one plugin data file may hold (S14): the file API runs on the tick
/// thread, so a guest must not grow one file without bound. Sized above the
/// first-party telemetry and fingerprint logs (`plugins/uhc`), which append
/// over a whole server session.
pub const MAX_STORE_FILE_BYTES: u64 = 256 << 20;
/// Most the whole plugin data directory may hold (S14, see `store_total`).
pub const MAX_STORE_TOTAL_BYTES: u64 = 2 << 30;

/// An opted-in store publishes a snapshot by replacing one commit file.
/// The writer owns the ordering: an error remains a dependency even after
/// the tick thread has consumed its one-shot error report. Only a complete
/// replacement repairs a missing file; an append cannot restore a lost prefix.
pub(crate) struct CommitFence {
    marker: PathBuf,
    failed: Mutex<std::collections::HashSet<PathBuf>>,
}

impl CommitFence {
    fn record(&self, path: &Path, landed: bool, replacement: bool) {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if !landed {
            failed.insert(path.to_owned());
        } else if replacement {
            failed.remove(path);
        }
    }

    fn can_publish(&self) -> bool {
        let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        failed.is_empty() || (failed.len() == 1 && failed.contains(&self.marker))
    }

    /// Retiring a healthy file requires zero outstanding write/append failures;
    /// removing a failed/superseded non-marker file itself is always allowed so
    /// a plugin that recovers into a new generation (`wal2` / `seg2`) and
    /// unlinks the failed file can clear the fence cleanly.
    fn can_retire(&self, path: &Path) -> bool {
        let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        failed.is_empty() || (path != self.marker && failed.contains(path))
    }

    fn is_failed_non_marker(&self, path: &Path) -> bool {
        path != self.marker
            && self.failed.lock().unwrap_or_else(|e| e.into_inner()).contains(path)
    }

    fn clear_removed(&self, path: &Path) {
        if path != self.marker {
            self.failed.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
        }
    }
}

/// Bytes of the regular file at `path`; 0 when absent.
fn file_len(path: &std::path::Path) -> u64 {
    std::fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// `path`'s bytes when it is a regular file that fits [`MAX_STORE_FILE_BYTES`].
fn read_capped(path: &std::path::Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STORE_FILE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Wait for the last queued write to `path` to land, so a synchronous file operation on it sees the bytes the guest already wrote.
/// Only that write is waited for: a write queued after it, to this path or another, does not hold the call.
fn settle(path: &std::path::Path) {
    beichen_world::fswriter::settle_queued(path);
}

/// Total bytes of the regular files under `dir`, not following symlinks.
pub(crate) fn dir_bytes(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

impl PluginState {
    pub(crate) fn set_commit_file(&mut self, name: Option<String>) {
        self.commit_fence = name.and_then(|name| {
            if !valid_commit_file_path(&name) {
                return None;
            }
            let mut marker = self.store_dir.clone();
            for c in std::path::Path::new(&name).components() {
                if let std::path::Component::Normal(p) = c {
                    marker.push(p);
                }
            }
            // During hot reload never open a queued (possibly rejected)
            // snapshot from the previous instance as a committed generation.
            settle(&marker);
            Some(Arc::new(CommitFence { marker, failed: Mutex::default() }))
        });
    }

    /// `DataStore` read — dotted-key navigation into `data.yml`.
    pub fn data_get(&self, key: &str) -> Option<serde_yaml::Value> {
        // Walk `self.data` by reference and clone only the matched leaf —
        // the old clone-then-walk deep-copied the whole `data.yml` tree on
        // every call (tick-thread heap churn; audit §5.3).
        let mut cur: &serde_yaml::Mapping = &self.data;
        let mut parts = key.split('.').peekable();
        loop {
            let part = parts.next()?;
            let next = cur.get(part)?;
            if parts.peek().is_none() {
                return Some(next.clone());
            }
            cur = next.as_mapping()?;
        }
    }

    /// `storage.get` — the bytes the plugin stored (YAML text for
    /// `data_get` values; string values round-trip byte-exact).
    pub fn storage_get(&self, key: &str) -> Option<Vec<u8>> {
        let value = self.data_get(key)?;
        Some(match value {
            serde_yaml::Value::String(s) => s.into_bytes(),
            // Scalars written through `storage.set` are stored typed now,
            // so their `get` is the YAML text without the document
            // terminator: a guest that wrote `b"1"` reads `b"1"` back
            // (`plugins/chatfilter` compares the bytes).
            other => serde_yaml::to_string(&other)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .as_bytes()
                .to_vec(),
        })
    }

    /// `config_text` — read a config/data file from the plugin's data
    /// directory (`<plugins_dir>/<plugin>/<name>`); none = absent. The
    /// name is confined to one directory level (no path separators, no
    /// `..` — the guest is untrusted).
    pub fn config_text(&self, name: &str) -> Option<String> {
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
            || name.starts_with('.')
        {
            return None;
        }
        let path = self.resolve_store_path(name).ok()?;
        String::from_utf8(read_capped(&path)?).ok()
    }

    /// The plugin data file `name` under its store directory.
    pub fn store_file(&self, name: &str) -> std::path::PathBuf {
        self.store_dir.join(name)
    }

    /// Validate `self.store_dir` itself once per plugin (refusing a symlink root
    /// without repeating `lstat`/`symlink_metadata` on every storage call).
    fn store_root_checked(&self) -> Result<&std::path::PathBuf, String> {
        self.validated_store_root
            .get_or_init(|| {
                if std::fs::symlink_metadata(&self.store_dir)
                    .is_ok_and(|m| m.file_type().is_symlink())
                {
                    return Err(format!(
                        "symlink plugin data root refused: {}",
                        self.store_dir.display()
                    ));
                }
                Ok(self.store_dir.clone())
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The checked data-file path for `name` (S14): [`valid_store_path`] must
    /// accept it, and no existing component on the way may be a symlink. The
    /// guest's API never creates a link, so a link there was planted from
    /// outside, and following it could write outside the data directory.
    /// Both validated parent directories and validated relative paths are cached
    /// per plugin to avoid per-component `lstat`/`symlink_metadata` syscalls on
    /// the tick thread.
    fn resolve_store_path(&self, name: &str) -> Result<std::path::PathBuf, String> {
        if let Some(cached) = self.resolved_paths.borrow().get(name) {
            return Ok(cached.clone());
        }
        if !valid_store_path(name) {
            return Err(format!("invalid plugin data file name: {name:?}"));
        }
        let root = self.store_root_checked()?;
        let mut at = root.clone();
        let components: Vec<&std::ffi::OsStr> = std::path::Path::new(name)
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(p) => Some(p),
                _ => None,
            })
            .collect();
        let last_idx = components.len().saturating_sub(1);
        for (idx, part) in components.into_iter().enumerate() {
            at.push(part);
            let is_parent = idx < last_idx;
            if is_parent && self.validated_dirs.borrow().contains(&at) {
                continue;
            }
            if let Ok(meta) = std::fs::symlink_metadata(&at) {
                if meta.file_type().is_symlink() {
                    return Err(format!("symlink in plugin data path refused: {name:?}"));
                }
                if is_parent && meta.is_dir() {
                    let mut dirs = self.validated_dirs.borrow_mut();
                    if dirs.len() < 256 {
                        dirs.insert(at.clone());
                    }
                }
            }
        }
        let mut cache = self.resolved_paths.borrow_mut();
        if cache.len() >= 512 {
            let mut keep = false;
            cache.retain(|_, _| {
                keep = !keep;
                keep
            });
        }
        cache.insert(name.to_owned(), at.clone());
        Ok(at)
    }

    fn invalidate_resolved_path(&self, name: &str) {
        self.resolved_paths.borrow_mut().remove(name);
    }

    #[inline]
    fn is_pending_remove(&self, path: &std::path::Path) -> bool {
        if self.pending_removes.is_empty() {
            return false;
        }
        let completed = self
            .remove_completed
            .load(std::sync::atomic::Ordering::Acquire);
        self.pending_removes
            .get(path)
            .is_some_and(|&seq| seq > completed)
    }

    fn prune_completed_removes(&mut self) {
        if self.pending_removes.len() <= 16 {
            return;
        }
        let completed = self
            .remove_completed
            .load(std::sync::atomic::Ordering::Acquire);
        self.pending_removes.retain(|_, seq| *seq > completed);
    }

    #[inline]
    fn ensure_store_bytes(&mut self) -> u64 {
        *self
            .store_bytes
            .get_or_insert_with(|| dir_bytes(&self.store_dir))
    }

    /// Bytes the data directory holds: lazily counted on first store write/total query, then kept current by the guest's own writes.
    /// Host-written files (`data.yml`) are not tracked, so this bounds the directory rather than accounting for every byte.
    fn store_total(&mut self) -> u64 {
        self.ensure_store_bytes();
        self.reconcile_failed();
        self.store_bytes.unwrap_or(0)
    }

    /// The bytes `path` is booked at: its last booked length, which already counts the writes queued for it, else the file on disk (a
    /// file this store never wrote keeps the length the directory count saw).
    fn booked_len(&self, path: &std::path::Path) -> u64 {
        if self.is_pending_remove(path) {
            return 0;
        }
        if let Some(&len) = self.store_booked.get(path) {
            return len;
        }
        if matches!(
            beichen_world::fswriter::pending(path),
            Some(beichen_world::fswriter::Pending::Removed)
        ) {
            return 0;
        }
        file_len(path)
    }

    /// Take in the failed queued writes the writer reported (`failure_reporter`). Each path is refused once: the store's next call on it
    /// answers `Err` (`take_refusal`), so the guest keeps its save pending and retries. The books move to what the disk holds: a booking
    /// waits while a write or append to the path is still queued, and the disk then holds the file's length.
    fn reconcile_failed(&mut self) {
        let failed = std::mem::take(&mut *self.store_failed.lock().unwrap_or_else(|e| e.into_inner()));
        for path in failed {
            self.store_refused.insert(path.clone());
            self.store_unbooked.push(path);
        }
        let mut waiting = Vec::new();
        for path in std::mem::take(&mut self.store_unbooked) {
            if beichen_world::fswriter::is_queued(&path) {
                waiting.push(path);
                continue;
            }
            let disk = file_len(&path);
            let total = self.ensure_store_bytes();
            let booked = if disk == 0 {
                self.store_booked.remove(&path).unwrap_or(0)
            } else {
                self.store_booked.insert(path, disk).unwrap_or(disk)
            };
            self.store_bytes = Some(total.saturating_sub(booked) + disk);
        }
        self.store_unbooked = waiting;
    }

    /// The refusal of a path's earlier write (`reconcile_failed`), taken once: the call that finds it returns `Err` and does nothing, and
    /// the next call on the path proceeds.
    fn take_refusal(&mut self, name: &str, path: &std::path::Path) -> Result<(), String> {
        if self.store_refused.remove(path) {
            return Err(format!("an earlier write to {name:?} did not reach the disk; retry"));
        }
        Ok(())
    }

    /// Admit a write that leaves `path` at `new_len` bytes: the file cap and the directory cap (with the file's booked bytes replaced, not
    /// added).
    fn admit(&mut self, path: &std::path::Path, new_len: u64) -> Result<(), String> {
        if new_len > MAX_STORE_FILE_BYTES {
            return Err(format!("plugin data file over {MAX_STORE_FILE_BYTES} bytes"));
        }
        let total = self.store_total();
        if total.saturating_sub(self.booked_len(path)) + new_len > MAX_STORE_TOTAL_BYTES {
            return Err(format!(
                "plugin data directory over {MAX_STORE_TOTAL_BYTES} bytes"
            ));
        }
        Ok(())
    }

    /// Record that `path` went from `old` to `new` bytes: the total moves by the difference, and `path` is booked at `new`
    /// (pruning zero-byte entries so deleted/renamed files do not accumulate in `store_booked`).
    fn account(&mut self, path: &std::path::Path, old: u64, new: u64) {
        let total = self.ensure_store_bytes();
        self.store_bytes = Some(total.saturating_sub(old) + new);
        if new == 0 {
            self.store_booked.remove(path);
        } else {
            self.store_booked.insert(path.to_path_buf(), new);
        }
    }

    /// The outcome callback of a queued write or append to `path`: a write the disk refused goes on the failed list, so a later store
    /// operation takes its booking back (`reconcile_failed`).
    fn failure_reporter(&self, path: &Path, replacement: bool) -> impl FnOnce(bool) + Send + 'static {
        let failed = Arc::clone(&self.store_failed);
        let fence = self.commit_fence.clone();
        let path = path.to_path_buf();
        move |landed| {
            if let Some(fence) = fence {
                fence.record(&path, landed, replacement);
            }
            if !landed {
                failed.lock().unwrap_or_else(|e| e.into_inner()).push(path);
            }
        }
    }

    /// `storage.append-file` — append `data` to the plugin data file `name`, creating the file and any missing parent directories; `Err`
    /// when the name escapes the data directory, a size cap refuses it, or the append runs on the caller and fails. The append is queued
    /// on the fs-writer, in order with the file's other writes; a queued append the disk refuses is logged by the writer and its booking
    /// is taken back. Over the queue bound (`fswriter::queue_full`) it runs on the caller, after the file's queued writes.
    pub fn storage_append(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let path = self.resolve_store_path(name)?;
        let len = data.len() as u64;
        let on_caller = beichen_world::fswriter::queue_full(len, self.queue_limit);
        if let Some(fence) = &self.commit_fence {
            if path == fence.marker {
                return Err("a commit file requires a whole-file replacement".into());
            }
            if on_caller {
                return Err("ordered storage queue full; retry".into());
            }
        }
        let had_pending_remove = self.is_pending_remove(&path);
        if on_caller {
            settle(&path);
            if had_pending_remove {
                beichen_world::fswriter::drain();
            }
        }
        self.reconcile_failed();
        self.take_refusal(name, &path)?;
        let old = self.booked_len(&path);
        let new = old + len;
        self.admit(&path, new)?;
        self.pending_removes.remove(&path);
        if on_caller {
            beichen_world::fswriter::append_file(&path, data).map_err(|e| e.to_string())?;
        } else {
            let report = self.failure_reporter(&path, false);
            beichen_world::fswriter::append_queued_with_sync(
                path.clone(), data.to_vec(), "plugin storage", self.commit_fence.is_some(), report,
            );
        }
        self.account(&path, old, new);
        Ok(())
    }

    /// `storage.write-file` — replace the plugin data file `name` with `data`, creating any missing parent directories; `Err` when the name
    /// escapes the data directory, a size cap refuses it, or the write runs on the caller and fails. The write is write-fsync-rename,
    /// never a truncate in place, so a kill mid-write leaves the old file, not a torn one (the UHC `saves.yml` resume reads it on the next
    /// boot; `YamlSaveGameRepository` writes a `.tmp` and moves it with `ATOMIC_MOVE`). Queued on the fs-writer like an
    /// append; over the queue bound it runs on the caller, after this file's own queued jobs (`settle`). It does not wait for jobs
    /// queued to other files: no reader depends on that order. A reader settles only its own file, `saves.yml` is replaced whole,
    /// and the telemetry and fingerprint logs are append-only, which `finalize_orphans` accepts at any prefix.
    pub fn storage_write(&mut self, name: &str, data: Vec<u8>) -> Result<(), String> {
        let path = self.resolve_store_path(name)?;
        let new = data.len() as u64;
        let on_caller = beichen_world::fswriter::queue_full(new, self.queue_limit);
        if on_caller && self.commit_fence.is_some() {
            // The caller must not overtake queued writes to other paths.
            return Err("ordered storage queue full; retry".into());
        }
        let had_pending_remove = self.is_pending_remove(&path);
        if on_caller {
            settle(&path);
            if had_pending_remove {
                beichen_world::fswriter::drain();
            }
        }
        self.reconcile_failed();
        self.take_refusal(name, &path)?;
        self.admit(&path, new)?;
        let old = self.booked_len(&path);
        self.pending_removes.remove(&path);
        if on_caller {
            beichen_world::fswriter::replace_file(&path, None, &data).map_err(|e| e.to_string())?;
        } else {
            let report = self.failure_reporter(&path, true);
            if let Some(fence) = self.commit_fence.as_ref().filter(|f| f.marker == path) {
                let fence = Arc::clone(fence);
                beichen_world::fswriter::write_queued_if_then(
                    path.clone(), data, "plugin storage",
                    move || {
                        if fence.can_publish() {
                            return true;
                        }
                        tracing::error!("plugin storage: retaining {} after a failed dependency", fence.marker.display());
                        false
                    },
                    report,
                );
            } else {
                beichen_world::fswriter::write_queued_then(path.clone(), data, "plugin storage", report);
            }
        }
        self.account(&path, old, new);
        Ok(())
    }

    /// `storage.read-file` — the plugin data file `name`'s bytes; none when the file is absent, larger than the file cap, or the name
    /// escapes the data directory. A write or append still queued for `name` is what it reads: from memory while the queued bytes hold
    /// the whole file, else after the file's queued writes have landed.
    pub fn storage_read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.resolve_store_path(name).ok()?;
        if self.is_pending_remove(&path) {
            return None;
        }
        match beichen_world::fswriter::pending(&path) {
            None => read_capped(&path),
            Some(beichen_world::fswriter::Pending::Removed) => None,
            Some(queued) => match queued.bytes() {
                Some(bytes) => (bytes.len() as u64 <= MAX_STORE_FILE_BYTES).then_some(bytes),
                None => {
                    settle(&path);
                    read_capped(&path)
                }
            },
        }
    }

    /// `storage.rename-file` — move the plugin data file `from` to `to`,
    /// replacing an existing target; `Err` when either name escapes the
    /// data directory or there is nothing to move. The rename is queued on
    /// the fs-writer in FIFO order with both files' jobs: writes and appends
    /// queued to `from` land first, so the moved file holds them. The call
    /// returns before the disk moves: `to` reads the moved content (from
    /// memory while it is in memory) and `from` reads absent at once. A
    /// rename the disk refuses is logged by the writer, and both files'
    /// bookings are taken back (`reconcile_failed`).
    pub fn storage_rename(&mut self, from_name: &str, to_name: &str) -> Result<(), String> {
        let from = self.resolve_store_path(from_name)?;
        let to = self.resolve_store_path(to_name)?;
        if from == to {
            return Ok(());
        }
        if self.commit_fence.is_some() {
            return Err("ordered storage requires whole-file replacements instead of rename".into());
        }
        self.reconcile_failed();
        let refused_from = self.store_refused.remove(&from);
        let refused_to = self.store_refused.remove(&to);
        if refused_from || refused_to {
            return Err("an earlier write to one of these files did not reach the disk; retry".into());
        }
        // Whether the source exists, in the guest-visible view: a queued write or append counts (it lands before the rename),
        // a queued rename-away or async remove does not. Nothing queued means the disk answers.
        let present = if self.is_pending_remove(&from) {
            false
        } else {
            match beichen_world::fswriter::pending(&from) {
                None => std::fs::symlink_metadata(&from).is_ok(),
                Some(beichen_world::fswriter::Pending::Removed) => false,
                Some(_) => true,
            }
        };
        if !present {
            return Err(format!("nothing to rename: {from:?} is absent"));
        }
        let moved = self.booked_len(&from);
        let replaced = self.booked_len(&to);
        self.pending_removes.remove(&to);
        let failed = std::sync::Arc::clone(&self.store_failed);
        let (f, t) = (from.clone(), to.clone());
        beichen_world::fswriter::rename_queued_then(from.clone(), to.clone(), "plugin storage", move |landed| {
            if !landed {
                let mut list = failed.lock().unwrap_or_else(|e| e.into_inner());
                list.push(f);
                list.push(t);
            }
        });
        self.invalidate_resolved_path(from_name);
        self.invalidate_resolved_path(to_name);
        self.account(&to, replaced, moved);
        self.account(&from, moved, 0);
        Ok(())
    }

    /// `storage.remove-file` — delete the plugin data file `name`; true when
    /// it existed in the guest-visible view (a queued write counts), false
    /// for an absent file or a name that escapes the data directory. The
    /// unlink + directory sync runs asynchronously on the FIFO `fswriter`
    /// thread in submission order after any queued writes/appends to `name`,
    /// avoiding tick-thread `settle`/`fsync` stalls while keeping guest-visible
    /// reads/lists/removes immediately consistent via `pending_removes`.
    pub fn storage_remove(&mut self, name: &str) -> bool {
        let Ok(path) = self.resolve_store_path(name) else {
            return false;
        };
        self.reconcile_failed();
        let present = if self.is_pending_remove(&path) {
            false
        } else {
            match beichen_world::fswriter::pending(&path) {
                None => std::fs::symlink_metadata(&path).is_ok(),
                Some(beichen_world::fswriter::Pending::Removed) => false,
                Some(_) => true,
            }
        };
        if !present {
            // Even when a failed write/append never materialized on disk
            // (e.g. `<file>.tmp` failed before rename), an explicit
            // `storage_remove` on that failed non-marker path still cleans up
            // any residue (`NotFound` is Ok) and clears it from the commit
            // fence in FIFO order so recovery into a new generation never
            // wedges the fence.
            if !self.is_pending_remove(&path)
                && let Some(fence) = self.commit_fence.clone()
                && fence.is_failed_non_marker(&path)
            {
                let remove_path = path.clone();
                let failed = Arc::clone(&self.store_failed);
                beichen_world::fswriter::submit(move || {
                    if fence.can_retire(&remove_path) {
                        match beichen_world::fswriter::remove_file_durable(&remove_path) {
                            Ok(()) => fence.clear_removed(&remove_path),
                            Err(e) => {
                                tracing::error!("plugin storage: removing {} failed: {e}", remove_path.display());
                                failed
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push(remove_path);
                            }
                        }
                    }
                });
                self.store_refused.remove(&path);
            }
            return false;
        }
        let old = self.booked_len(&path);
        self.remove_seq = self.remove_seq.wrapping_add(1);
        let seq = self.remove_seq;
        self.pending_removes.insert(path.clone(), seq);
        self.prune_completed_removes();
        let remove_path = path.clone();
        let done = Arc::clone(&self.remove_completed);
        let failed = Arc::clone(&self.store_failed);
        let fence = self.commit_fence.clone();
        beichen_world::fswriter::submit(move || {
            if fence.as_ref().is_some_and(|f| !f.can_retire(&remove_path)) {
                tracing::error!("plugin storage: retaining {} after an incomplete commit", remove_path.display());
                failed.lock().unwrap_or_else(|e| e.into_inner()).push(remove_path);
            } else if let Err(e) = beichen_world::fswriter::remove_file_durable(&remove_path) {
                tracing::error!("plugin storage: removing {} failed: {e}", remove_path.display());
                failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(remove_path);
            } else if let Some(fence) = fence {
                fence.clear_removed(&remove_path);
            }
            done.fetch_max(seq, std::sync::atomic::Ordering::Release);
        });
        self.invalidate_resolved_path(name);
        self.account(&path, old, 0);
        self.store_refused.remove(&path);
        true
    }

    /// `DataStore` write — dotted-key insert + dirty flag (batched save).
    pub fn data_set(&mut self, key: &str, value: serde_yaml::Value) {
        let mut parts = key.split('.').peekable();
        let mut cur = &mut self.data;
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                if let Some(slot) = cur.get_mut(part) {
                    *slot = value;
                } else {
                    cur.insert(serde_yaml::Value::String(part.to_string()), value);
                }
                self.mark_data_dirty();
                return;
            }
            if !matches!(cur.get(part), Some(serde_yaml::Value::Mapping(_))) {
                cur.insert(
                    serde_yaml::Value::String(part.to_string()),
                    serde_yaml::Value::Mapping(Default::default()),
                );
            }
            cur = match cur.get_mut(part) {
                Some(serde_yaml::Value::Mapping(m)) => m,
                _ => return,
            };
        }
    }

    /// `storage.set` — opaque bytes (stored as the YAML string value).
    ///
    /// Parsed back as one YAML scalar first: `GameHost::data_set` reaches
    /// this surface as serialized YAML text (`plugins/host/src/host.rs`,
    /// `beichen-guest-host`'s `data_set`),
    /// and storing that text as a string would type every persisted number
    /// as a string — `data_get(..).as_i64()` then returned `None` for the
    /// guest where the compiled mode saw an integer, and `data.yml` grew
    /// `'5'` where the deployed files have `5`. A non-YAML write (or a
    /// multi-document one) stays the literal string.
    pub fn storage_set(&mut self, key: &str, value: &[u8]) {
        let text = String::from_utf8_lossy(value).into_owned();
        // B11: preserve YAML Mappings (e.g. `MatchStats` tables written via
        // `GameHost::data_set`) AND typed scalars (`Number | Bool | Null`),
        // while keeping JSON-in-string blobs (`{...}`) and arbitrary text as
        // `Value::String`.
        let trimmed = text.trim();
        let is_json_string = trimmed.starts_with('{') && trimmed.ends_with('}') && !trimmed.contains('\n');
        let parsed = if is_json_string {
            None
        } else if Self::has_top_level_mapping_entry(&text) {
            serde_yaml::from_str::<serde_yaml::Value>(&text)
                .ok()
                .filter(|v| matches!(v, serde_yaml::Value::Mapping(_)))
        } else {
            serde_yaml::from_str::<serde_yaml::Value>(&text)
                .ok()
                .filter(|v| {
                    matches!(
                        v,
                        serde_yaml::Value::Number(_)
                            | serde_yaml::Value::Bool(_)
                            | serde_yaml::Value::Null
                    )
                })
        };
        self.data_set(key, parsed.unwrap_or(serde_yaml::Value::String(text)));
    }

    /// Whether a line of `text` opens with a block-mapping entry: `key:` followed by a space or
    /// the line's end, at column 0, with no comment mark before the colon. Such a document is a
    /// mapping or fails to parse, so it is never the scalar `storage_set` keeps typed.
    fn has_top_level_mapping_entry(text: &str) -> bool {
        text.lines().any(|line| {
            if line.starts_with([' ', '\t', '#', '\r']) {
                return false;
            }
            let bytes = line.as_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                match b {
                    b'#' => return false,
                    b':' => match bytes.get(i + 1) {
                        None => return true,
                        Some(next) if next.is_ascii_whitespace() => return true,
                        Some(_) => {}
                    },
                    _ => {}
                }
            }
            false
        })
    }

    /// `storage.list-files` (R-NEW-GuestIntegrations) — the regular-file names
    /// one level under the data-directory folder `prefix` (`""` = the root),
    /// sorted; a missing folder or a name that escapes the data directory
    /// answers an empty list. The guest's own replacement for the directory
    /// scan of `UhcTelemetryFileStore.finalizeOrphans`.
    pub fn storage_list_files(&self, prefix: &str) -> Vec<String> {
        let dir = if prefix.is_empty() {
            let Ok(root) = self.store_root_checked() else {
                return Vec::new();
            };
            root.clone()
        } else {
            let Ok(resolved) = self.resolve_store_path(prefix) else {
                return Vec::new();
            };
            resolved
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
            .filter(|e| !self.is_pending_remove(&e.path()))
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    /// `storage.keys` — the child names one level under the dotted `prefix`,
    /// sorted (`R89`; `HostConfigStore.file_names` / `HostConfigService`
    /// list `host-configs/<name>.yml`). The store is a YAML mapping, not the file
    /// system, so the answer is that mapping's children: an empty or unknown
    /// prefix, or one naming a non-mapping value, answers an empty list.
    pub fn data_keys(&self, prefix: &str) -> Vec<String> {
        let mut cur = &self.data;
        for part in prefix.split('.').filter(|p| !p.is_empty()) {
            let Some(value) = cur.get(part) else {
                return Vec::new();
            };
            let Some(next) = value.as_mapping() else {
                return Vec::new();
            };
            cur = next;
        }
        let mut keys: Vec<String> = cur
            .keys()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect();
        keys.sort();
        keys
    }

    /// `storage.delete` — remove the leaf at the dotted key; true when it
    /// existed.
    pub fn storage_delete(&mut self, key: &str) -> bool {
        let mut parts = key.split('.').peekable();
        let mut cur = &mut self.data;
        let last = loop {
            let Some(part) = parts.next() else {
                return false;
            };
            if parts.peek().is_none() {
                break part;
            }
            cur = match cur.get_mut(part) {
                Some(serde_yaml::Value::Mapping(m)) => m,
                _ => return false,
            };
        };
        let removed = cur.remove(last).is_some();
        if removed {
            // Queue the `data.yml` replacement on the background `fswriter`
            // thread immediately (rather than waiting 400 ticks OR blocking the
            // tick thread with synchronous `settle` + `replace_file` + `fsync`).
            self.mark_data_dirty();
            self.flush_data_queued();
        }
        removed
    }
}

impl ApiR<'_> {
    /// `DataStore` read — dotted-key navigation into `data.yml`.
    pub fn data_get(&self, key: &str) -> Option<serde_yaml::Value> {
        self.shared.data_get(key)
    }

    /// `storage.get` — the bytes the plugin stored.
    pub fn storage_get(&self, key: &str) -> Option<Vec<u8>> {
        self.shared.storage_get(key)
    }

    /// `config_text` — a config/data file from the plugin's data directory.
    pub fn config_text(&self, name: &str) -> Option<String> {
        self.shared.config_text(name)
    }

    /// The plugin data file `name` under its store directory.
    pub fn store_file(&self, name: &str) -> std::path::PathBuf {
        self.shared.store_file(name)
    }
}

impl Api<'_> {
    /// `DataStore` write — dotted-key insert + dirty flag (batched save).
    pub fn data_set(&mut self, key: &str, value: serde_yaml::Value) {
        self.shared.data_set(key, value);
    }

    /// `storage.set` — opaque bytes (stored as the YAML string value).
    pub fn storage_set(&mut self, key: &str, value: &[u8]) {
        self.shared.storage_set(key, value);
    }

    /// `storage.delete` — remove the leaf at the dotted key.
    pub fn storage_delete(&mut self, key: &str) -> bool {
        self.shared.storage_delete(key)
    }
}

impl wit::storage::Host for ServerCtx {
    fn get(&mut self, key: String) -> R<Option<Vec<u8>>> {
        beichen_plugin_host::stats::name_host_call("storage.get");
        Ok(self.state.storage_get(&key))
    }

    fn set(&mut self, key: String, value: Vec<u8>) -> R<()> {
        beichen_plugin_host::stats::name_host_call("storage.set");
        self.state.storage_set(&key, &value);
        Ok(())
    }

    fn delete(&mut self, key: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("storage.delete");
        Ok(self.state.storage_delete(&key))
    }

    fn read_config(&mut self, name: String) -> R<Option<String>> {
        beichen_plugin_host::stats::name_host_call("storage.read-config");
        Ok(self.state.config_text(&name))
    }

    fn append_file(&mut self, name: String, data: Vec<u8>) -> R<Result<(), String>> {
        beichen_plugin_host::stats::name_host_call("storage.append-file");
        Ok(self.state.storage_append(&name, &data))
    }

    fn write_file(&mut self, name: String, data: Vec<u8>) -> R<Result<(), String>> {
        beichen_plugin_host::stats::name_host_call("storage.write-file");
        Ok(self.state.storage_write(&name, data))
    }

    fn read_file(&mut self, name: String) -> R<Option<Vec<u8>>> {
        beichen_plugin_host::stats::name_host_call("storage.read-file");
        Ok(self.state.storage_read(&name))
    }

    fn rename_file(&mut self, from: String, to: String) -> R<Result<(), String>> {
        beichen_plugin_host::stats::name_host_call("storage.rename-file");
        Ok(self.state.storage_rename(&from, &to))
    }

    fn remove_file(&mut self, name: String) -> R<bool> {
        beichen_plugin_host::stats::name_host_call("storage.remove-file");
        Ok(self.state.storage_remove(&name))
    }

    /// `storage.keys` (R89) — the child names one level under the dotted prefix,
    /// sorted (`HostConfigService.list`, `HostConfigService`).
    fn keys(&mut self, prefix: String) -> R<Vec<String>> {
        beichen_plugin_host::stats::name_host_call("storage.keys");
        Ok(self.state.data_keys(&prefix))
    }

    /// R-NEW-GuestIntegrations — the data-directory file listing a guest uses
    /// to finalize the shards a previous process left open.
    fn list_files(&mut self, prefix: String) -> R<Vec<String>> {
        beichen_plugin_host::stats::name_host_call("storage.list-files");
        Ok(self.state.storage_list_files(&prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::PluginState;

    /// The pre-optimization `data_get`: clone the whole `data.yml` mapping,
    /// then walk it. Kept here as the oracle the reference-walk `data_get`
    /// must match for every key shape.
    fn old_data_get(data: &serde_yaml::Mapping, key: &str) -> Option<serde_yaml::Value> {
        let mut cur = serde_yaml::Value::Mapping(data.clone());
        for part in key.split('.') {
            cur = cur
                .as_mapping()?
                .get(serde_yaml::Value::String(part.to_string()))?
                .clone();
        }
        Some(cur)
    }

    fn test_state(yaml: &str) -> PluginState {
        let mut state = PluginState::load(
            std::env::temp_dir().join(format!("beichen-storage-test-{}", std::process::id())),
            Some(1),
        );
        state.data = serde_yaml::from_str(yaml).unwrap();
        state
    }

    /// Every key shape resolves identically to the old clone-then-walk:
    /// hits, missing keys, non-mapping intermediates, empty segments and
    /// scalar leaves.
    #[test]
    fn data_get_reference_walk_matches_old_semantics() {
        let yaml = "a:\n  b:\n    c: 5\n  d: [1, 2]\nscalar: true\n\"\": 7\nnum: 3\n";
        let state = test_state(yaml);
        let keys = [
            // hits: scalar, sequence and mapping leaves
            "a.b.c",
            "a.d",
            "a",
            "scalar",
            "num",
            // empty-string leaf exists in the fixture
            "",
            // misses: unknown keys at every depth, walk through a scalar,
            // walk through a sequence, trailing/leading/double dots
            "zzz",
            "a.zzz",
            "a.b.c.d",
            "a.d.e",
            "scalar.deeper",
            "a.b.c.d.e",
            "a.b.c.",
            ".a",
            "a..b",
            "..",
            // keys that never existed (the old walk could not return them
            // either: `get` on a non-mapping is not reached through `?`)
            "scalar.",
            ".scalar",
        ];
        for key in keys {
            assert_eq!(
                state.data_get(key),
                old_data_get(&state.data, key),
                "key {key:?} diverged"
            );
        }
    }

    /// A `data_get` miss leaves the store untouched; a hit returns a clone
    /// (mutating it does not write back — `data_set` is the write path).
    #[test]
    fn data_get_returns_independent_leaf() {
        let state = test_state("a:\n  b: 1\n");
        assert_eq!(
            state.data_get("a.b"),
            Some(serde_yaml::Value::Number(1.into()))
        );
        assert!(!state.data_dirty);
    }

    /// A scratch data directory unique to one test.
    fn store_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("beichen-storage-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// C1/M2: a KV delete queues an immediate `data.yml` flush, and `storage_remove`
    /// queues an async removal on `fswriter` (without blocking the tick thread);
    /// immediately visible as absent to reads, and durable on disk once `fswriter`
    /// drains.
    #[test]
    fn a_cleared_save_does_not_come_back_after_a_crash() {
        let dir = store_dir("cleared-save");
        let mut state = PluginState::load(dir.clone(), Some(1));
        state.storage_set("uhc.saves-yml", b"finished: true");
        assert!(state.storage_write("saves.yml", b"finished: true".to_vec()).is_ok());
        state.flush_data();
        beichen_world::fswriter::drain();
        assert!(state.storage_remove("saves.yml"));
        assert_eq!(state.storage_read("saves.yml"), None, "removed file reads absent immediately");
        assert!(state.storage_delete("uhc.saves-yml"));
        assert_eq!(state.storage_get("uhc.saves-yml"), None);
        drop(state);
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::metadata(dir.join("saves.yml")).err().map(|e| e.kind()), Some(std::io::ErrorKind::NotFound));
        let reloaded = PluginState::load(dir.clone(), Some(1));
        assert_eq!(reloaded.storage_get("uhc.saves-yml"), None, "the cleared key came back after the crash");
        assert_eq!(reloaded.storage_read("saves.yml"), None, "the cleared file came back after the crash");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// data.yml goes through the atomic replace: a write the disk refuses (the temp file's path is a directory) leaves the previous
    /// file whole. A truncating write would have replaced it, and every plugin's KV store with it.
    #[test]
    fn a_refused_data_yml_write_keeps_the_previous_file() {
        let dir = store_dir("datayml-refused");
        std::fs::create_dir_all(dir.join("data.yml.tmp")).unwrap();
        std::fs::write(dir.join("data.yml"), "old: 1\n").unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        state.data_set("new", serde_yaml::Value::Number(2.into()));
        state.flush_data_queued();
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read_to_string(dir.join("data.yml")).unwrap(), "old: 1\n");
        state.data_set("later", serde_yaml::Value::Number(3.into()));
        state.flush_data();
        assert!(state.data_dirty, "a refused synchronous flush must leave the store dirty");
        assert_eq!(std::fs::read_to_string(dir.join("data.yml")).unwrap(), "old: 1\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A plugin write returns before the disk holds it: the writer is held here, so the file on disk is still the old one when
    /// `storage_write` returns, while `storage_read` already answers the new bytes. After the writer runs, the file is the new one
    /// and no temp file is left. The writer is released before any assertion, so a failure cannot leave it blocked.
    #[test]
    fn a_plugin_write_returns_before_the_disk_holds_it() {
        let dir = store_dir("queued");
        let mut state = PluginState::load(dir.clone(), Some(1));
        let path = dir.join("saves.yml");
        assert!(state.storage_write("saves.yml", b"old".to_vec()).is_ok());
        beichen_world::fswriter::drain();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv();
        });
        assert!(state.storage_write("saves.yml", b"new".to_vec()).is_ok());
        let read_before = state.storage_read("saves.yml");
        let on_disk = std::fs::read(&path).ok();
        release.send(()).unwrap();
        beichen_world::fswriter::drain();
        assert_eq!(read_before, Some(b"new".to_vec()), "a read sees the queued bytes");
        assert_eq!(on_disk, Some(b"old".to_vec()), "the write had not reached the disk when the tick thread returned");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(!dir.join("saves.yml.tmp").exists());
    }

    /// Writes to one file land in submission order, and an append to it waits for them, so the appended bytes follow the last
    /// write instead of being overwritten by it.
    #[test]
    fn writes_and_an_append_to_one_file_keep_their_order() {
        let dir = store_dir("order");
        let mut state = PluginState::load(dir.clone(), Some(1));
        for i in 0..20u8 {
            assert!(state.storage_write("log.txt", vec![i]).is_ok());
        }
        assert!(state.storage_append("log.txt", b"+tail").is_ok());
        let mut want = vec![19u8];
        want.extend_from_slice(b"+tail");
        assert_eq!(state.storage_read("log.txt"), Some(want.clone()));
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("log.txt")).unwrap(), want);
    }

    #[test]
    fn failed_dependency_or_commit_keeps_previous_snapshot_and_recovery_files() {
        for failure in ["segment", "index", "dictionary"] {
            let dir = store_dir(&format!("journal-{failure}"));
            std::fs::create_dir_all(dir.join(format!("{failure}.tmp"))).unwrap();
            std::fs::write(dir.join("index"), b"previous").unwrap();
            std::fs::write(dir.join("journal"), b"uncommitted").unwrap();
            let mut state = PluginState::load(dir.clone(), Some(1));
            state.set_commit_file(Some("index".into()));
            let (release, gate) = std::sync::mpsc::channel::<()>();
            beichen_world::fswriter::submit(move || { let _ = gate.recv(); });
            for file in ["dictionary", "segment", "index"] {
                state.storage_write(file, b"new".to_vec()).unwrap();
            }
            assert!(state.storage_remove("journal"));
            release.send(()).unwrap();
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("index")).unwrap(), b"previous");
            assert_eq!(state.storage_read("journal").unwrap(), b"uncommitted");
            // Consuming the one-shot failure on the tick thread cannot
            // allow an unrelated purge to unlink the last recovery copy.
            assert!(state.storage_write(failure, b"retry".to_vec()).is_err());
            assert!(state.storage_remove("journal"));
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("journal")).unwrap(), b"uncommitted");
            std::fs::remove_dir(dir.join(format!("{failure}.tmp"))).unwrap();
            if failure != "index" {
                state.storage_write(failure, b"repaired".to_vec()).unwrap();
                assert!(state.storage_write("index", b"new".to_vec()).is_err());
            }
            state.storage_write("index", b"new".to_vec()).unwrap();
            assert!(state.storage_remove("journal"));
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("index")).unwrap(), b"new");
            assert!(!dir.join("journal").exists());
        }
    }

    #[test]
    fn ordered_store_does_not_publish_on_the_caller_under_pressure() {
        let dir = store_dir("ordered-bound");
        let mut state = PluginState::load(dir.clone(), Some(1));
        state.set_commit_file(Some("index".into()));
        state.queue_limit = 1;
        assert!(state.storage_write("index", vec![1, 2]).is_err());
        assert!(state.storage_append("journal", &[1, 2]).is_err());
        assert!(state.storage_append("index", &[1]).is_err());
        assert!(!dir.join("index").exists());
    }

    #[test]
    fn commit_file_rejects_canonical_dot_spellings() {
        for bad in [".", "./", "./.", "././", ""] {
            assert!(
                !super::valid_commit_file_path(bad),
                "{bad:?} must be rejected as commit-file"
            );
        }
        assert!(super::valid_commit_file_path("manifest.bin"));
        assert!(super::valid_commit_file_path("./manifest.bin"));
        assert!(super::valid_commit_file_path("meta/manifest.bin"));
    }

    /// Recovery after a failed WAL append:
    /// (a) A failed `storage_append(wal1)` blocks `manifest.bin` AND blocks
    ///     retiring a healthy `wal0`.
    /// (b) After writing replacement `wal2` and calling `storage_remove(wal1)`,
    ///     `wal1` is unlinked and cleared from `CommitFence::failed`, allowing
    ///     `manifest.bin` to publish and `wal0` to retire.
    #[test]
    fn commit_fence_recovers_when_failed_wal_is_rewritten_and_removed() {
        let dir = store_dir("fence-wal-recover");
        std::fs::create_dir_all(dir.join("w/0")).unwrap();
        std::fs::write(dir.join("manifest.bin"), b"v1").unwrap();
        std::fs::write(dir.join("w/0/wal-0.bcp"), b"healthy-old").unwrap();
        // Make `wal-1.bcp` a directory first so `storage_append` fails on disk
        // (then replace it with a regular file to represent an existing WAL
        // whose append failed, e.g. ENOSPC/I/O error).
        std::fs::create_dir_all(dir.join("w/0/wal-1.bcp")).unwrap();

        let mut state = PluginState::load(dir.clone(), Some(1));
        state.set_commit_file(Some("manifest.bin".into()));

        // (a) Append to wal-1 fails -> blocks manifest.bin and healthy wal-0 retirement.
        state.storage_append("w/0/wal-1.bcp", b"frame").unwrap();
        assert!(beichen_world::fswriter::drain());

        // Replace blocker dir with a regular file so a real unlink happens on cleanup.
        std::fs::remove_dir(dir.join("w/0/wal-1.bcp")).unwrap();
        std::fs::write(dir.join("w/0/wal-1.bcp"), b"partial-wal1").unwrap();

        state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
        assert!(state.storage_remove("w/0/wal-0.bcp"));
        assert!(beichen_world::fswriter::drain());
        assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v1", "manifest must not publish while wal-1 failed");
        assert_eq!(std::fs::read(dir.join("w/0/wal-0.bcp")).unwrap(), b"healthy-old", "healthy wal-0 must not retire while wal-1 failed");

        // (b) Plugin recovers by writing replacement wal-2 and removing failed wal-1.
        state.storage_write("w/0/wal-2.bcp", b"rewritten".to_vec()).unwrap();
        assert!(state.storage_remove("w/0/wal-1.bcp"));
        assert!(beichen_world::fswriter::drain());
        assert!(!dir.join("w/0/wal-1.bcp").exists(), "failed wal-1 must be unlinked");
        assert_eq!(std::fs::read(dir.join("w/0/wal-2.bcp")).unwrap(), b"rewritten");

        // Consume one-shot refusal on manifest.bin from the blocked attempt, then publish.
        assert!(state.storage_write("manifest.bin", b"v2".to_vec()).is_err());
        state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
        assert!(state.storage_remove("w/0/wal-0.bcp"));
        assert!(beichen_world::fswriter::drain());
        assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v2", "manifest must publish after wal-1 cleanup");
        assert!(!dir.join("w/0/wal-0.bcp").exists(), "healthy wal-0 must retire after manifest publishes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (c) A failed `storage_write(seg1)` blocks `manifest.bin` until `seg1` is
    /// either replaced (`storage_write(seg1)`) or explicitly cleaned up
    /// (`storage_remove(seg1)`), even when `seg1` never materialized on disk.
    #[test]
    fn commit_fence_failed_segment_unblocks_on_replace_or_remove() {
        // Case 1: unblocked by explicit `storage_remove(seg1)` after switching to `seg2`.
        {
            let dir = store_dir("fence-seg-remove");
            std::fs::create_dir_all(dir.join("s/0/seg-1.bcp.tmp")).unwrap();
            std::fs::write(dir.join("manifest.bin"), b"v1").unwrap();
            let mut state = PluginState::load(dir.clone(), Some(1));
            state.set_commit_file(Some("manifest.bin".into()));

            state.storage_write("s/0/seg-1.bcp", b"bad".to_vec()).unwrap();
            state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v1", "manifest blocked by failed seg-1");
            assert!(!dir.join("s/0/seg-1.bcp").exists());

            // Recover by writing seg-2 and cleaning up failed seg-1 (even though absent on disk).
            state.storage_write("s/0/seg-2.bcp", b"good".to_vec()).unwrap();
            let _ = state.storage_remove("s/0/seg-1.bcp");
            assert!(beichen_world::fswriter::drain());

            // Consume one-shot manifest refusal, then publish v2.
            assert!(state.storage_write("manifest.bin", b"v2".to_vec()).is_err());
            state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v2");
            let _ = std::fs::remove_dir_all(&dir);
        }

        // Case 2: unblocked by whole-file replacement `storage_write(seg1)`.
        {
            let dir = store_dir("fence-seg-replace");
            std::fs::create_dir_all(dir.join("s/0/seg-1.bcp.tmp")).unwrap();
            std::fs::write(dir.join("manifest.bin"), b"v1").unwrap();
            let mut state = PluginState::load(dir.clone(), Some(1));
            state.set_commit_file(Some("manifest.bin".into()));

            state.storage_write("s/0/seg-1.bcp", b"bad".to_vec()).unwrap();
            state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v1");

            std::fs::remove_dir(dir.join("s/0/seg-1.bcp.tmp")).unwrap();
            assert!(state.storage_write("s/0/seg-1.bcp", b"retry".to_vec()).is_err());
            state.storage_write("s/0/seg-1.bcp", b"repaired".to_vec()).unwrap();
            assert!(state.storage_write("manifest.bin", b"v2".to_vec()).is_err());
            state.storage_write("manifest.bin", b"v2".to_vec()).unwrap();
            assert!(beichen_world::fswriter::drain());
            assert_eq!(std::fs::read(dir.join("s/0/seg-1.bcp")).unwrap(), b"repaired");
            assert_eq!(std::fs::read(dir.join("manifest.bin")).unwrap(), b"v2");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// M1: a queued write the disk refuses leaves the queue: a read answers the disk's file, and the store books the bytes the
    /// disk holds, not the bytes that never landed. The write is refused because its temp file's path is a directory.
    #[test]
    fn a_refused_plugin_write_reads_the_disk_and_books_nothing() {
        let dir = store_dir("refused");
        std::fs::create_dir_all(dir.join("saves.yml.tmp")).unwrap();
        std::fs::write(dir.join("saves.yml"), b"disk").unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert_eq!(state.store_total(), 4);
        assert!(state.storage_write("saves.yml", b"new contents".to_vec()).is_ok());
        beichen_world::fswriter::drain();
        assert_eq!(state.storage_read("saves.yml"), Some(b"disk".to_vec()), "a read after the refused write answers the disk");
        assert_eq!(state.store_total(), 4, "the refused write books nothing");
        assert!(state.storage_append("saves.yml", b"+x").is_err(), "the refused write is reported to the next call, which writes nothing");
        assert_eq!(state.store_total(), 4, "the reported call books nothing");
        assert!(state.storage_append("saves.yml", b"+x").is_ok());
        assert_eq!(state.store_total(), 6);
        assert_eq!(state.storage_read("saves.yml"), Some(b"disk+x".to_vec()), "a read sees the queued append");
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("saves.yml")).unwrap(), b"disk+x");
    }

    /// M3, queued appends: an append never waits for the writer, not even for its own file's queued write. The gate job holds the writer
    /// until the test releases it, so the append returns only because it does not wait; a wait would sit out the gate's timeout.
    #[test]
    fn an_append_does_not_wait_for_the_writer() {
        let dir = store_dir("settle");
        let mut state = PluginState::load(dir.clone(), Some(1));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        assert!(state.storage_write("log.txt", b"head".to_vec()).is_ok());
        let t0 = std::time::Instant::now();
        assert!(state.storage_append("log.txt", b"+tail").is_ok());
        let waited = t0.elapsed();
        let _ = release.send(());
        beichen_world::fswriter::drain();
        assert!(waited < std::time::Duration::from_secs(5), "the append waited {waited:?} for the writer");
        assert_eq!(std::fs::read(dir.join("log.txt")).unwrap(), b"head+tail");
    }

    /// Writes, appends and a rename to one path land in the order they were queued: the renamed file holds them all, in order, the old
    /// name is gone, and the books follow the rename.
    #[test]
    fn queued_writes_appends_and_a_rename_keep_their_order() {
        let dir = store_dir("ordering");
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_write("f.txt", b"a".to_vec()).is_ok());
        assert!(state.storage_append("f.txt", b"b").is_ok());
        assert!(state.storage_append("f.txt", b"c").is_ok());
        assert!(state.storage_rename("f.txt", "g.txt").is_ok());
        assert_eq!(state.storage_read("g.txt"), Some(b"abc".to_vec()));
        assert_eq!(state.storage_read("f.txt"), None, "the name renamed away is gone");
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("g.txt")).unwrap(), b"abc");
        assert!(!dir.join("f.txt").exists());
        assert_eq!(state.store_total(), 3, "the booking follows the rename");
    }

    /// A read answers from memory while the writer still holds a write and the appends after it: nothing has landed on the disk yet,
    /// and the read does not wait for the writer.
    #[test]
    fn a_read_during_the_queue_sees_the_queued_appends() {
        let dir = store_dir("memread");
        let mut state = PluginState::load(dir.clone(), Some(1));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        assert!(state.storage_write("log.txt", b"w".to_vec()).is_ok());
        assert!(state.storage_append("log.txt", b"+a").is_ok());
        assert!(state.storage_append("log.txt", b"+b").is_ok());
        let t0 = std::time::Instant::now();
        let read = state.storage_read("log.txt");
        let waited = t0.elapsed();
        let on_disk = dir.join("log.txt").exists();
        let _ = release.send(());
        beichen_world::fswriter::drain();
        assert_eq!(read, Some(b"w+a+b".to_vec()));
        assert!(!on_disk, "nothing had landed when the read answered");
        assert!(waited < std::time::Duration::from_secs(5), "the read waited {waited:?} for the writer");
        assert_eq!(std::fs::read(dir.join("log.txt")).unwrap(), b"w+a+b");
    }

    /// A file the disk holds, with an append queued to it that memory does not hold, is read only after that append lands: the read
    /// waits for the path's queued writes and no further.
    #[test]
    fn a_read_waits_for_queued_appends_to_a_file_on_disk() {
        let dir = store_dir("diskread");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log.txt"), b"disk").unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        assert!(state.storage_append("log.txt", b"+x").is_ok());
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let _ = release.send(());
        });
        let read = state.storage_read("log.txt");
        releaser.join().unwrap();
        assert_eq!(read, Some(b"disk+x".to_vec()));
    }

    /// A queued append the disk refuses (its parent is a regular file) books nothing: the read answers the disk, which has no such
    /// file, and the directory total is what it was.
    #[test]
    fn a_refused_append_books_nothing_and_reads_the_disk() {
        let dir = store_dir("refusedappend");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blocker"), b"file").unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert_eq!(state.store_total(), 4);
        assert!(state.storage_append("blocker/log.txt", b"lost").is_ok());
        beichen_world::fswriter::drain();
        assert_eq!(state.storage_read("blocker/log.txt"), None, "the refused append is not visible");
        assert_eq!(state.store_total(), 4, "the refused append books nothing");
    }

    /// Over the queue bound a plugin write or append runs on the caller: its bytes are on disk when the call returns while the writer is
    /// still held, and the queued write under the bound has not landed.
    #[test]
    fn a_write_over_the_queue_bound_runs_on_the_caller() {
        let dir = store_dir("bound");
        let mut state = PluginState::load(dir.clone(), Some(1));
        beichen_world::fswriter::drain();
        state.queue_limit = beichen_world::fswriter::queued_bytes() + 4096;
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        assert!(state.storage_write("queued.bin", vec![b'q'; 1000]).is_ok());
        assert!(state.storage_write("direct.bin", vec![b'd'; 5000]).is_ok());
        let direct_on_disk = std::fs::metadata(dir.join("direct.bin")).map(|m| m.len()).ok();
        let queued_on_disk = dir.join("queued.bin").exists();
        assert!(state.storage_append("direct.bin", &[b'a'; 4000]).is_ok());
        let appended_on_disk = std::fs::metadata(dir.join("direct.bin")).map(|m| m.len()).ok();
        let _ = release.send(());
        beichen_world::fswriter::drain();
        assert_eq!(direct_on_disk, Some(5000), "the over-bound write is on disk when the call returns");
        assert_eq!(appended_on_disk, Some(9000), "the over-bound append is on disk when the call returns");
        assert!(!queued_on_disk, "the write under the bound has not landed while the writer is held");
        assert_eq!(std::fs::read(dir.join("queued.bin")).unwrap(), vec![b'q'; 1000]);
    }

    /// `storage.set` types a scalar as the YAML it parses to and stores anything else as the
    /// literal text. The fast path that skips the parse must not change what a read returns.
    #[test]
    fn storage_set_types_scalars_and_keeps_documents_as_text() {
        // B11 contract: single-line JSON `{...}` stays a string; top-level YAML
        // mappings parse as `Mapping`; typed scalars parse as `Number | Bool | Null`;
        // everything else stays the literal text.
        fn reference(text: &str) -> serde_yaml::Value {
            let trimmed = text.trim();
            if trimmed.starts_with('{') && trimmed.ends_with('}') && !trimmed.contains('\n') {
                return serde_yaml::Value::String(text.to_string());
            }
            let parsed = serde_yaml::from_str::<serde_yaml::Value>(text).ok();
            if PluginState::has_top_level_mapping_entry(text) {
                parsed
                    .filter(|v| matches!(v, serde_yaml::Value::Mapping(_)))
                    .unwrap_or_else(|| serde_yaml::Value::String(text.to_string()))
            } else {
                parsed
                    .filter(|v| {
                        matches!(
                            v,
                            serde_yaml::Value::Number(_)
                                | serde_yaml::Value::Bool(_)
                                | serde_yaml::Value::Null
                        )
                    })
                    .unwrap_or_else(|| serde_yaml::Value::String(text.to_string()))
            }
        }
        let cases = [
            "5", "5\n", "-5", "1.50", "0x1F", "~", "null", "true", "False", ".inf", "'5'", "\"5\"",
            "!!int 5", "!!str 5", "&x 5", "5 # a: b", "5 #x", "5 foo#bar: x", "# c: d\n7",
            "7\n# c: d", "hello", "a\nb", "---\n5", "5\n---\n6", "%YAML 1.2\n---\n5", "a: 1",
            "a:b", "a: 1\nb: 2\n", "\na: b", "  a: 1", "k: |\n  x\n", "5\na: 1", "!!int 5\nx: 1",
            "hello world: x", "a:", ": x", "a: \"q\"\r\nb: 2\r\n", "{\"a\": 1}",
        ];
        for text in cases {
            let mut state = test_state("{}");
            state.storage_set("k", text.as_bytes());
            assert_eq!(state.data_get("k"), Some(reference(text)), "storage.set of {text:?}");
        }
    }

    #[test]
    fn a_column_zero_mapping_entry_counts_only_before_a_comment() {
        assert!(PluginState::has_top_level_mapping_entry("a: 1"));
        assert!(PluginState::has_top_level_mapping_entry("5\na: 1\n"));
        assert!(PluginState::has_top_level_mapping_entry("x:"));
        assert!(!PluginState::has_top_level_mapping_entry("5 # a: b"));
        assert!(!PluginState::has_top_level_mapping_entry("  a: 1"));
        assert!(!PluginState::has_top_level_mapping_entry("a:b"));
        assert!(!PluginState::has_top_level_mapping_entry("5"));
    }

    /// M3/J5: `storage_rename` and `storage_remove` both return immediately while the writer
    /// is held by a slow job (zero tick-thread `settle`/`fsync` stalls), and the guest-visible
    /// view is immediately right: the removed file reads absent and disappears from `list_files`,
    /// the renamed file reads its queued content at the new name and absent at the old one, and
    /// when the writer runs, the disk matches.
    #[test]
    fn rename_returns_while_the_writer_is_held_and_a_settled_remove_does_not_wait() {
        let dir = store_dir("asyncmut");
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_write("gone.txt", b"temp".to_vec()).is_ok());
        beichen_world::fswriter::drain();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        // Everything else is queued behind the held writer, so its content is in memory and nothing new is on the disk yet.
        assert!(state.storage_write("keep.txt", b"keep".to_vec()).is_ok());
        assert!(state.storage_append("keep.txt", b"+more").is_ok());
        let t0 = std::time::Instant::now();
        assert!(state.storage_remove("gone.txt"), "the file exists on disk");
        let remove_waited = t0.elapsed();
        let gone_on_disk_before_drain = dir.join("gone.txt").exists();
        let listed_before_drain = state.storage_list_files("");
        let t0 = std::time::Instant::now();
        assert!(state.storage_rename("keep.txt", "final.txt").is_ok());
        let rename_waited = t0.elapsed();
        // The view is right before anything else lands.
        let gone_read = state.storage_read("gone.txt");
        let final_read = state.storage_read("final.txt");
        let old_read = state.storage_read("keep.txt");
        let on_disk_final = dir.join("final.txt").exists();
        let second_remove = state.storage_remove("gone.txt");
        let _ = release.send(());
        beichen_world::fswriter::drain();
        assert!(remove_waited < std::time::Duration::from_secs(5), "the remove waited {remove_waited:?} for the writer");
        assert!(rename_waited < std::time::Duration::from_secs(5), "the rename waited {rename_waited:?} for the writer");
        assert!(gone_on_disk_before_drain, "async remove queued on fswriter instead of unlinking on tick thread");
        assert!(!listed_before_drain.contains(&"gone.txt".to_string()), "removed file is hidden from list_files immediately");
        assert_eq!(gone_read, None, "the removed file reads absent");
        assert_eq!(final_read, Some(b"keep+more".to_vec()), "the renamed file reads its queued content at the new name");
        assert_eq!(old_read, None, "the old name reads absent");
        assert!(!on_disk_final, "nothing had landed while the writer was held");
        assert!(!second_remove, "a second remove finds nothing");
        assert!(!dir.join("gone.txt").exists(), "async remove unlinked the file once fswriter ran");
        assert!(!dir.join("keep.txt").exists());
        assert_eq!(std::fs::read(dir.join("final.txt")).unwrap(), b"keep+more");
        assert_eq!(state.store_total(), 9, "the removed bytes leave the books; the rename moves the rest (keep+more)");
    }

    /// M3: write → append → remove → write on one path land in order: the remove wins over the write and append before it, the
    /// second write recreates the file, and the disk and the books agree.
    #[test]
    fn write_append_remove_write_on_one_path_land_in_order() {
        let dir = store_dir("ordering2");
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_write("f.txt", b"one".to_vec()).is_ok());
        assert!(state.storage_append("f.txt", b"+two").is_ok());
        assert!(state.storage_remove("f.txt"));
        assert!(state.storage_write("f.txt", b"three".to_vec()).is_ok());
        assert_eq!(state.storage_read("f.txt"), Some(b"three".to_vec()));
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("f.txt")).unwrap(), b"three");
        assert_eq!(state.store_total(), 5);
    }

    /// M3/J5: a remove of a file whose write is still queued queues the unlink after that
    /// write in FIFO order on `fswriter` without blocking the tick thread: immediate reads
    /// return `None`, nothing remains on disk after drain, and books return to zero.
    #[test]
    fn a_remove_over_a_queued_write_leaves_nothing() {
        let dir = store_dir("rmwrite");
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_write("x.txt", b"x".to_vec()).is_ok());
        assert!(state.storage_remove("x.txt"), "the queued write counts as existing");
        assert_eq!(state.storage_read("x.txt"), None);
        beichen_world::fswriter::drain();
        assert!(!dir.join("x.txt").exists());
        assert_eq!(state.store_total(), 0);
    }

    /// M3: a rename of an absent file is refused and queues nothing, so a later write to the target is unaffected.
    #[test]
    fn a_rename_of_an_absent_file_is_refused() {
        let dir = store_dir("rmabsent");
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_rename("nope.txt", "target.txt").is_err());
        assert!(state.storage_write("target.txt", b"t".to_vec()).is_ok());
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("target.txt")).unwrap(), b"t");
        assert!(!dir.join("nope.txt").exists());
    }

    /// J5: `storage_remove` and `storage_delete` both return immediately without blocking on
    /// `fswriter` when a slow job holds the writer, and both land durably once the writer drains.
    #[test]
    fn a_removed_save_is_gone_from_disk_when_the_remove_returns() {
        let dir = store_dir("removed-async");
        let mut state = PluginState::load(dir.clone(), Some(1));
        state.storage_set("uhc.saves-yml", b"finished");
        assert!(state.storage_write("saves.yml", b"finished".to_vec()).is_ok());
        state.flush_data();
        beichen_world::fswriter::drain();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        beichen_world::fswriter::submit(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(10));
        });
        let t0 = std::time::Instant::now();
        let removed = state.storage_remove("saves.yml");
        let deleted = state.storage_delete("uhc.saves-yml");
        let waited = t0.elapsed();
        let read_while_held = state.storage_read("saves.yml");
        let kv_while_held = state.storage_get("uhc.saves-yml");
        let _ = release.send(());
        beichen_world::fswriter::drain();
        let on_disk = std::fs::metadata(dir.join("saves.yml")).err().map(|e| e.kind());
        assert!(removed, "the file existed");
        assert!(deleted, "the key existed");
        assert!(waited < std::time::Duration::from_secs(5), "async remove/delete waited {waited:?} for the writer");
        assert_eq!(read_while_held, None, "file reads absent immediately before writer drains");
        assert_eq!(kv_while_held, None, "key reads absent immediately before writer drains");
        assert_eq!(on_disk, Some(std::io::ErrorKind::NotFound), "the file is gone from disk after fswriter drains");
        let reloaded = PluginState::load(dir.clone(), Some(1));
        assert_eq!(reloaded.storage_get("uhc.saves-yml"), None, "the deleted key persisted asynchronously");
        assert_eq!(state.store_total(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// J5: `resolve_store_path` caches validated root and intermediate parent directories
    /// so repeated paths under the same subtree avoid repeated `symlink_metadata` lookups.
    #[test]
    fn resolve_store_path_caches_root_and_parent_dirs() {
        let dir = store_dir("path-cache");
        std::fs::create_dir_all(dir.join("telemetry/shards")).unwrap();
        let state = PluginState::load(dir.clone(), Some(1));
        assert!(state.validated_store_root.get().is_none());
        let p1 = state.resolve_store_path("telemetry/shards/a.jsonl").unwrap();
        let p2 = state.resolve_store_path("telemetry/shards/b.jsonl").unwrap();
        assert_eq!(p1, dir.join("telemetry/shards/a.jsonl"));
        assert_eq!(p2, dir.join("telemetry/shards/b.jsonl"));
        assert!(state.validated_store_root.get().is_some());
        assert!(state.validated_dirs.borrow().contains(&dir.join("telemetry")));
        assert!(state.validated_dirs.borrow().contains(&dir.join("telemetry/shards")));
        assert!(state.resolved_paths.borrow().contains_key("telemetry/shards/a.jsonl"));
        assert!(state.resolved_paths.borrow().contains_key("telemetry/shards/b.jsonl"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M1: a queued write the disk refuses is reported to the guest's next storage call on that path, once. That call writes nothing and
    /// returns `Err`, so the guest keeps its save pending and retries; the retry queues normally. Here the refused path's parent is a
    /// regular file.
    #[test]
    fn a_refused_write_is_reported_to_the_next_call_once() {
        let dir = store_dir("reported");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("blocker"), b"file").unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        assert!(state.storage_write("blocker/saves.yml", b"first".to_vec()).is_ok(), "the first write is only queued");
        beichen_world::fswriter::drain();
        assert!(state.storage_write("blocker/saves.yml", b"second".to_vec()).is_err(), "the refused write reaches the next call");
        assert_eq!(state.store_total(), 4, "the refused write books nothing: only the 4-byte blocker file counts");
        std::fs::remove_file(dir.join("blocker")).unwrap();
        assert!(state.storage_write("blocker/saves.yml", b"third".to_vec()).is_ok(), "the report is taken once: the retry queues");
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(dir.join("blocker/saves.yml")).unwrap(), b"third");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// M4: a periodic `data.yml` flush the disk refuses leaves the store dirty, so a later tick flushes it again. The flush's temp file
    /// cannot be created here: its path is a directory.
    #[test]
    fn a_refused_periodic_data_yml_flush_marks_the_store_dirty_again() {
        let dir = store_dir("datayml-periodic");
        std::fs::create_dir_all(dir.join("data.yml.tmp")).unwrap();
        let mut state = PluginState::load(dir.clone(), Some(1));
        state.data_set("k", serde_yaml::Value::Number(1.into()));
        state.flush_data_queued();
        assert!(!state.data_dirty, "the periodic flush clears the flag once it is queued");
        beichen_world::fswriter::drain();
        state.tick_persistence();
        assert!(state.data_dirty, "the refused flush marks the store dirty again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// m5: `data.yml` and `data.yml.tmp` are the store's KV mirror, so no guest name reaches them, under any spelling. Only the store's
    /// top-level names are reserved.
    #[test]
    fn data_yml_names_are_reserved_in_every_spelling() {
        for name in ["data.yml", "data.yml.tmp", "./data.yml", "./data.yml.tmp", "data.yml/"] {
            assert!(!super::valid_store_path(name), "{name:?} is reserved");
        }
        assert!(super::valid_store_path("sub/data.yml"));
        assert!(super::valid_store_path("data.yml.bak"));
    }
}
