//! Vanilla `usercache.json`: the name ⇄ UUID cache behind offline player
//! lookups. Meetups `/stats <name>` resolves offline names through it
//! (`StatsCommand`: `Bukkit.getOfflinePlayer(name)`, then
//! `hasPlayedBefore()` and `getName()`).
//!
//! Java anchors, from the 26.2 source in `.vanilla`:
//! - `CachedUserNameToIdResolver`: entries
//!   are indexed by lowercased name and by UUID (`safeAdd`); a join adds the
//!   profile with a one-calendar-month expiry (`addInternal`, `c.add(2, 1)`);
//!   a name lookup drops an expired entry (`get(String)`); `save` keeps the
//!   1000 most recently used entries (`getTopMRUProfiles(1000)`); `load`
//!   reads the file newest first (`Lists.reverse(this.load())`).
//! - `NameAndId`: the `{uuid, name}` row,
//!   with `expiresOn` appended by `writeGameProfile`.
//! - `PlayerList`: a join adds the
//!   profile before the player is placed.
//!
//! Deliberate differences:
//! - Writes happen on a worker thread (`usercache-io`) and are coalesced, so a
//!   join never blocks the tick thread on a file write. [`UserCache::flush`]
//!   (shutdown) and `Drop` wait for the worker, so a clean stop persists
//!   everything.
//! - `expiresOn` is written in UTC with `+0000`. Vanilla reads any offset and
//!   the instant is the same.
//! - A lookup never creates an entry. Vanilla's `get(String)` adds an offline
//!   profile on a miss; `Server`'s Meetups host adds one only after the player
//!   is confirmed to have playerdata, so typed names never fill the file.
//! - Vanilla's offline fallback lowercases the name before hashing it
//!   (`lookupGameProfile(…, userName)`). That is not ported: the caller passes
//!   the typed name, the string the join path hashes into the offline UUID
//!   (`beichen_net::offline_uuid`).

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `usercache.json` under `Config.server_root` (`Services.USERID_CACHE_FILE`).
pub const FILE_NAME: &str = "usercache.json";
/// Rows written per save (`CachedUserNameToIdResolver.GAMEPROFILES_MRU_LIMIT`).
pub const MRU_LIMIT: usize = 1000;

const DAY: i64 = 86_400;

/// One cached profile (`GameProfileInfo` plus its `NameAndId`).
struct Entry {
    uuid: Uuid,
    name: String,
    /// Expiry, epoch seconds (`GameProfileInfo.expirationDate`).
    expires: i64,
    /// Recency stamp (`GameProfileInfo.lastAccess`), written under the state lock.
    last_access: AtomicU64,
}

/// One file row. Field order is vanilla's: `uuid`, `name`, then `expiresOn`.
#[derive(Serialize, Deserialize)]
struct Row {
    uuid: String,
    name: String,
    #[serde(rename = "expiresOn")]
    expires_on: String,
}

/// Maps guarded by one lock. Every edit is a single insert or remove, so a
/// poisoned lock still holds consistent maps.
#[derive(Default)]
struct State {
    /// Lowercased name → entry (`profilesByName`).
    by_name: HashMap<String, Arc<Entry>>,
    /// UUID → entry (`profilesByUUID`).
    by_uuid: HashMap<Uuid, Arc<Entry>>,
    /// Recency counter (`operationCount`).
    operations: u64,
}

impl State {
    /// `getNextOperation` + `setLastAccess`.
    fn touch(&mut self, entry: &Entry) {
        self.operations += 1;
        entry.last_access.store(self.operations, Ordering::Relaxed);
    }

    /// `safeAdd`: index the entry under its lowercased name and its UUID.
    fn insert(&mut self, entry: Arc<Entry>) {
        self.touch(&entry);
        self.by_name.insert(entry.name.to_lowercase(), entry.clone());
        self.by_uuid.insert(entry.uuid, entry);
    }

    /// The rows `save` writes: the `MRU_LIMIT` most recently used entries, newest first.
    fn rows(&self) -> Vec<Row> {
        let mut recent: Vec<&Arc<Entry>> = self.by_uuid.values().collect();
        recent.sort_by_key(|e| std::cmp::Reverse(e.last_access.load(Ordering::Relaxed)));
        recent
            .into_iter()
            .take(MRU_LIMIT)
            .map(|e| Row {
                uuid: e.uuid.hyphenated().to_string(),
                name: e.name.clone(),
                expires_on: format_expires(e.expires),
            })
            .collect()
    }
}

struct Shared {
    path: PathBuf,
    state: Mutex<State>,
}

enum Job {
    /// The state changed; write it.
    Save,
    /// Write now, then acknowledge.
    Flush(mpsc::Sender<()>),
    /// Write if needed, then exit.
    Stop,
}

/// The name cache. Every method takes `&self`; the lock is held only for map edits.
pub struct UserCache {
    shared: Arc<Shared>,
    jobs: mpsc::Sender<Job>,
    worker: Option<JoinHandle<()>>,
    save_on_stop_only: std::sync::atomic::AtomicBool,
}

impl UserCache {
    /// Load `path` (a missing file is an empty cache) and start the writer.
    pub fn load(path: &Path) -> Self {
        let mut state = State::default();
        // The file lists the most recently used entries first; insert the
        // oldest first so each file row keeps its place in the recency order.
        for entry in read_file(path).into_iter().rev() {
            state.insert(Arc::new(entry));
        }
        let shared = Arc::new(Shared { path: path.to_path_buf(), state: Mutex::new(state) });
        let (jobs, rx) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("usercache-io".into())
            .spawn(move || io_loop(&worker_shared, rx))
            .expect("spawn usercache-io thread");
        Self {
            shared,
            jobs,
            worker: Some(worker),
            save_on_stop_only: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Spigot `settings.save-user-cache-on-stop-only`: when `true`, suppress
    /// eager background writes on add/expiry and persist only on [`Self::flush`].
    pub fn set_save_on_stop_only(&self, on_stop_only: bool) {
        self.save_on_stop_only
            .store(on_stop_only, std::sync::atomic::Ordering::Relaxed);
    }

    /// `CachedUserNameToIdResolver.add` on join (`PlayerList`): the
    /// profile gets a fresh one-month expiry, and the file is rewritten in the background.
    pub fn add(&self, uuid: Uuid, name: &str) {
        let entry = Arc::new(Entry {
            uuid,
            name: name.to_string(),
            expires: add_one_month(now_secs()),
            last_access: AtomicU64::new(0),
        });
        lock(&self.shared).insert(entry);
        self.request_save();
    }

    /// `get(String)`: the cached `(uuid, name)` for `name`, matched
    /// case-insensitively. An expired entry is dropped (the file is rewritten)
    /// and the lookup reports a miss.
    pub fn get_by_name(&self, name: &str) -> Option<(Uuid, String)> {
        let key = name.to_lowercase();
        let mut state = lock(&self.shared);
        let entry = state.by_name.get(&key).cloned()?;
        if now_secs() >= entry.expires {
            state.by_uuid.remove(&entry.uuid);
            state.by_name.remove(&entry.name.to_lowercase());
            drop(state);
            self.request_save();
            return None;
        }
        state.touch(&entry);
        Some((entry.uuid, entry.name.clone()))
    }

    /// `get(UUID)`: the cached `(uuid, name)` for `uuid`, with the same expiry rule as [`Self::get_by_name`].
    pub fn get_by_uuid(&self, uuid: Uuid) -> Option<(Uuid, String)> {
        let mut state = lock(&self.shared);
        let entry = state.by_uuid.get(&uuid).cloned()?;
        if now_secs() >= entry.expires {
            state.by_uuid.remove(&entry.uuid);
            state.by_name.remove(&entry.name.to_lowercase());
            drop(state);
            self.request_save();
            return None;
        }
        state.touch(&entry);
        Some((entry.uuid, entry.name.clone()))
    }

    /// Write the file now and wait for the write. Called on shutdown (`save_all`).
    pub fn flush(&self) {
        let (ack, done) = mpsc::channel();
        if self.jobs.send(Job::Flush(ack)).is_ok() {
            let _ = done.recv();
        }
    }

    fn request_save(&self) {
        if !self.save_on_stop_only.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = self.jobs.send(Job::Save);
        }
    }
}

impl Drop for UserCache {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Writer thread. One write covers every job queued when it wakes, so a burst
/// of joins costs one file rewrite.
fn io_loop(shared: &Shared, jobs: mpsc::Receiver<Job>) {
    let mut acks: Vec<mpsc::Sender<()>> = Vec::new();
    while let Ok(first) = jobs.recv() {
        let mut stop = false;
        let mut dirty = false;
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            match job {
                Job::Save => dirty = true,
                Job::Flush(ack) => {
                    dirty = true;
                    acks.push(ack);
                }
                Job::Stop => stop = true,
            }
        }
        if dirty {
            // Rows are copied under the lock; serialising and writing happen outside it.
            let rows = lock(shared).rows();
            let body = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string());
            if let Err(e) = write_atomic(&shared.path, &body) {
                tracing::error!("usercache.json write failed ({}): {e}", shared.path.display());
            }
        }
        for ack in acks.drain(..) {
            let _ = ack.send(());
        }
        if stop {
            return;
        }
    }
}

/// Atomic replace: temp file, fsync, rename (the fs-writer save pattern).
fn write_atomic(path: &Path, body: &str) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Entries in file order. A missing file is an empty cache. A bad file, or a
/// row missing a field or with an unparseable UUID or date, is logged and
/// skipped (`CachedUserNameToIdResolver.load` and `readGameProfile`).
fn read_file(path: &Path) -> Vec<Entry> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!("Failed to load profile cache {}: {e}", path.display());
            return Vec::new();
        }
    };
    let items: Vec<serde_json::Value> = match serde_json::from_str(&text) {
        Ok(items) => items,
        Err(e) => {
            tracing::warn!("Failed to load profile cache {}: {e}", path.display());
            return Vec::new();
        }
    };
    items
        .into_iter()
        .filter_map(|item| {
            let row: Row = serde_json::from_value(item).ok()?;
            let uuid = Uuid::parse_str(&row.uuid).ok()?;
            match parse_expires(&row.expires_on) {
                Some(expires) => {
                    Some(Entry { uuid, name: row.name, expires, last_access: AtomicU64::new(0) })
                }
                None => {
                    tracing::warn!("Failed to parse date {}", row.expires_on);
                    None
                }
            }
        })
        .collect()
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `Calendar.add(MONTH, 1)` in UTC: the same time of day one month later, the
/// day clamped to the length of the new month.
fn add_one_month(secs: i64) -> i64 {
    let (y, m, d) = civil_from_days(secs.div_euclid(DAY));
    let (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let d = d.min(days_in_month(y, m));
    days_from_civil(y, m, d) * DAY + secs.rem_euclid(DAY)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

/// `yyyy-MM-dd HH:mm:ss +0000` (`createDateFormat`, written in UTC).
fn format_expires(secs: i64) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(DAY));
    let sod = secs.rem_euclid(DAY);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} +0000", sod / 3600, sod % 3600 / 60, sod % 60)
}

/// Parses `yyyy-MM-dd HH:mm:ss ±HHMM` to epoch seconds. Any other shape is `None`.
fn parse_expires(text: &str) -> Option<i64> {
    let mut parts = text.split(' ');
    let (date, time, zone) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: u32 = dp.next()?.parse().ok()?;
    let da: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&mo) || !(1..=days_in_month(y, mo)).contains(&da) {
        return None;
    }
    let mut tp = time.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let s: i64 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits = &zone[1..];
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let oh: i64 = digits[..2].parse().ok()?;
    let om: i64 = digits[2..].parse().ok()?;
    let local = days_from_civil(y, mo, da) * DAY + h * 3600 + mi * 60 + s;
    Some(local - sign * (oh * 3600 + om * 60))
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d)
}

/// Inverse of [`civil_from_days`].
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let m = i64::from(m);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beichen-usercache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn expires_text_round_trips_and_reads_any_offset() {
        let secs = parse_expires("2026-10-11 20:25:08 +0200").expect("parse +0200");
        assert_eq!(secs, parse_expires("2026-10-11 18:25:08 +0000").expect("parse +0000"));
        assert_eq!(parse_expires("2026-10-11 18:25:08 -0030"), parse_expires("2026-10-11 18:55:08 +0000"));
        assert_eq!(format_expires(secs), "2026-10-11 18:25:08 +0000");
        assert_eq!(parse_expires(&format_expires(secs)), Some(secs));
        assert_eq!(parse_expires("2026-13-01 00:00:00 +0000"), None, "month out of range");
        assert_eq!(parse_expires("2026-02-30 00:00:00 +0000"), None, "day out of range");
        assert_eq!(parse_expires("2026-10-11 20:25:08 CEST"), None, "named zone rejected");
    }

    #[test]
    fn one_month_clamps_the_day_like_calendar_add() {
        let at = |y, m, d| days_from_civil(y, m, d) * DAY + 12 * 3600;
        assert_eq!(add_one_month(at(2026, 1, 31)), at(2026, 2, 28));
        assert_eq!(add_one_month(at(2028, 1, 31)), at(2028, 2, 29));
        assert_eq!(add_one_month(at(2026, 12, 15)), at(2027, 1, 15));
        assert_eq!(add_one_month(at(2026, 3, 31)), at(2026, 4, 30));
    }

    #[test]
    fn lookup_is_case_insensitive_and_survives_a_flush_and_reload() {
        let dir = scratch("roundtrip");
        let path = dir.join(FILE_NAME);
        let alice = Uuid::from_u128(0xa11c_e000_0000_0000_0000_0000_0000_0001);
        let cache = UserCache::load(&path);
        cache.add(alice, "Alice");
        assert_eq!(cache.get_by_name("aLiCe"), Some((alice, "Alice".to_string())));
        assert_eq!(cache.get_by_name("nobody"), None);
        cache.flush();

        let text = std::fs::read_to_string(&path).expect("usercache written");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&text).expect("json array");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["uuid"], alice.hyphenated().to_string());
        assert_eq!(rows[0]["name"], "Alice");
        assert!(text.find("\"uuid\"") < text.find("\"name\"") && text.find("\"name\"") < text.find("\"expiresOn\""),
            "vanilla field order: {text}");

        drop(cache);
        let reloaded = UserCache::load(&path);
        assert_eq!(reloaded.get_by_name("ALICE"), Some((alice, "Alice".to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_entry_is_dropped_by_a_name_lookup() {
        let dir = scratch("expiry");
        let path = dir.join(FILE_NAME);
        let old = Uuid::from_u128(7);
        let fresh = Uuid::from_u128(8);
        std::fs::write(
            &path,
            format!(
                r#"[{{"uuid":"{old}","name":"Old","expiresOn":"2001-01-01 00:00:00 +0000"}},{{"uuid":"{fresh}","name":"Fresh","expiresOn":"2999-01-01 00:00:00 +0000"}}]"#
            ),
        )
        .expect("seed file");
        let cache = UserCache::load(&path);
        assert_eq!(cache.get_by_name("old"), None, "expired entry is a miss");
        assert_eq!(cache.get_by_name("fresh"), Some((fresh, "Fresh".to_string())));
        cache.flush();
        let text = std::fs::read_to_string(&path).expect("file rewritten");
        assert!(!text.contains("\"Old\""), "expired row removed from the file: {text}");
        assert!(text.contains("\"Fresh\""), "live row kept: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_rows_are_skipped_and_the_rest_load() {
        let dir = scratch("malformed");
        let path = dir.join(FILE_NAME);
        let good = Uuid::from_u128(9);
        std::fs::write(
            &path,
            format!(
                r#"[{{"uuid":"{good}","name":"Good","expiresOn":"2999-01-01 00:00:00 +0000"}},
                   {{"uuid":"not-a-uuid","name":"Bad1","expiresOn":"2999-01-01 00:00:00 +0000"}},
                   {{"uuid":"{good}","name":"NoDate"}},
                   {{"uuid":"{good}","name":"BadDate","expiresOn":"yesterday"}},
                   42]"#
            ),
        )
        .expect("seed file");
        let cache = UserCache::load(&path);
        assert_eq!(cache.get_by_name("good"), Some((good, "Good".to_string())));
        assert_eq!(cache.get_by_name("bad1"), None);
        assert_eq!(cache.get_by_name("nodate"), None);
        assert_eq!(cache.get_by_name("baddate"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_keeps_the_most_recently_used_thousand() {
        let dir = scratch("mru");
        let path = dir.join(FILE_NAME);
        let cache = UserCache::load(&path);
        for i in 0..(MRU_LIMIT + 5) {
            cache.add(Uuid::from_u128(1_000 + i as u128), &format!("p{i:04}"));
        }
        cache.flush();
        let text = std::fs::read_to_string(&path).expect("usercache written");
        let rows: Vec<serde_json::Value> = serde_json::from_str(&text).expect("json array");
        assert_eq!(rows.len(), MRU_LIMIT);
        assert_eq!(rows[0]["name"], format!("p{:04}", MRU_LIMIT + 4), "newest first");
        assert!(!text.contains("\"p0000\""), "least recently used dropped");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
