//! `Stopwatches` saved data (`Stopwatches`).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use mc_nbt::{Compound, Tag};
use mc_protocol::Identifier;

/// `<world>/data/minecraft/stopwatches.dat`.
const STOPWATCHES_FILE: &str = "data/minecraft/stopwatches.dat";

/// `Stopwatch`: creation time plus accumulated elapsed time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopwatch {
    pub creation_time: i64,
    pub accumulated_elapsed_time: i64,
}

impl Stopwatch {
    pub fn new(creation_time: i64) -> Self {
        Self { creation_time, accumulated_elapsed_time: 0 }
    }

    pub fn elapsed_milliseconds(&self, current_time: i64) -> i64 {
        let since_creation = current_time.wrapping_sub(self.creation_time);
        self.accumulated_elapsed_time.wrapping_add(since_creation)
    }

    pub fn elapsed_seconds(&self, current_time: i64) -> f64 {
        self.elapsed_milliseconds(current_time) as f64 / 1000.0
    }
}

/// `Stopwatches`: running stopwatches by id.
#[derive(Default)]
pub struct Stopwatches {
    entries: Vec<(Identifier, Stopwatch)>,
    dirty: bool,
    dir: PathBuf,
}

impl Stopwatches {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { entries: Vec::new(), dirty: false, dir: dir.into() }
    }

    pub fn load(&mut self) {
        self.dirty = true;
        let path = self.dir.join(STOPWATCHES_FILE);
        let Ok(bytes) = std::fs::read(&path) else { return };
        let Ok((_name, root)) = mc_nbt::read_gzip_named(&bytes) else { return };
        let Some(map) = root.get_compound("data").and_then(|d| d.get_compound("stopwatches")) else {
            return;
        };
        let now = current_time();
        for (key, value) in map.iter() {
            let Some(elapsed) = value.as_f64() else { continue };
            let Ok(id) = key.parse::<Identifier>() else { continue };
            let stopwatch = Stopwatch { creation_time: now, accumulated_elapsed_time: elapsed as i64 };
            self.entries.push((id, stopwatch));
        }
        self.dirty = true;
    }

    pub fn get(&self, id: &Identifier) -> Option<&Stopwatch> {
        self.entries.iter().find(|(i, _)| i == id).map(|(_, s)| s)
    }

    pub fn add(&mut self, id: Identifier, stopwatch: Stopwatch) -> bool {
        if self.get(&id).is_some() {
            return false;
        }
        self.entries.push((id, stopwatch));
        self.dirty = true;
        true
    }

    pub fn update(&mut self, id: &Identifier, update: impl FnOnce(&Stopwatch) -> Stopwatch) -> bool {
        let Some(slot) = self.entries.iter().position(|(i, _)| i == id) else {
            return false;
        };
        let next = update(&self.entries[slot].1);
        self.entries[slot].1 = next;
        self.dirty = true;
        true
    }

    pub fn remove(&mut self, id: &Identifier) -> bool {
        let Some(slot) = self.entries.iter().position(|(i, _)| i == id) else {
            return false;
        };
        self.entries.remove(slot);
        self.dirty = true;
        true
    }

    pub fn ids(&self) -> Vec<Identifier> {
        self.entries.iter().map(|(i, _)| i.clone()).collect()
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let path = self.dir.join(STOPWATCHES_FILE);
        let now = current_time();
        let mut sorted: Vec<(&Identifier, i64)> = self
            .entries
            .iter()
            .map(|(id, stopwatch)| (id, stopwatch.elapsed_milliseconds(now)))
            .collect();
        sorted.sort_by_key(|(id, _)| id.to_string());
        let mut map = Compound::new();
        for (id, elapsed) in sorted {
            map.put_long(id.to_string(), elapsed);
        }
        let mut data = Compound::new();
        data.insert("stopwatches", Tag::Compound(map));
        let mut root = Compound::new();
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        root.insert("data", Tag::Compound(data));
        let bytes = match mc_nbt::write_gzip_named("", &root) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("stopwatches: encode failed: {e}");
                return;
            }
        };
        beichen_world::fswriter::write_atomic(path, bytes, "stopwatches");
        self.dirty = false;
    }
}

/// `Stopwatches.currentTime()` — `Util.getMillis()`.
pub fn current_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
