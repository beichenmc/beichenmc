//! `CommandStorage` — the `/data … storage` global tag store.
//!
//! Port of `CommandStorage`: one
//! container per namespace, each a `SavedData` whose codec is
//! `{"contents": {<path>: <compound>}}` (`CommandStorage`).
//! `SavedDataStorage.getDataFile` (`SavedDataStorage`) resolves the
//! type id `<ns>:command_storage` against the world's `data/` folder, i.e.
//! `<world>/data/<namespace>/command_storage.dat`. Vanilla's one-time file fix
//! moves the pre-1.21 flat layout (`data/command_storage_<namespace>.dat`)
//! into that path (`DimensionStorageFileFix`); this port reads the
//! flat file only as a fallback and retires it after the first durable save,
//! so an old snapshot can never overwrite newer tags on the next boot.
//!
//! An id whose compound becomes empty is dropped from the container, so the
//! file only ever stores non-empty ids (`Container.put`).

use std::path::{Path, PathBuf};

use mc_nbt::{Compound, Tag};

/// `CommandStorage` — namespace → container, loaded lazily per namespace.
#[derive(Default)]
pub struct CommandStorage {
    /// `namespaces` — only namespaces whose file exists are loaded
    /// (`getContainer` returns null for a namespace with no file,
    /// `CommandStorage`).
    namespaces: Vec<(String, Container)>,
    /// `SavedData.setDirty` — a namespace changed since its last write.
    dirty: Vec<String>,
    /// The world directory the containers resolve against.
    dir: PathBuf,
}

/// `CommandStorage.Container` — the `contents` map of one namespace.
#[derive(Default, Clone)]
struct Container {
    /// Path → compound, insertion ordered for deterministic writes.
    storage: Vec<(String, Compound)>,
}

impl CommandStorage {
    /// A store bound to a world directory (`<world>/data/…`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { namespaces: Vec::new(), dirty: Vec::new(), dir: dir.into() }
    }

    /// `CommandStorage.get`: the compound for `id`, or an empty
    /// one — reading never creates the namespace.
    pub fn get(&mut self, id: &mc_protocol::Identifier) -> Compound {
        self.container(id.namespace.as_str())
            .and_then(|c| c.storage.iter().find(|(p, _)| p == &id.path).map(|(_, t)| t.clone()))
            .unwrap_or_default()
    }

    /// `CommandStorage.set`: store the compound, dropping the id
    /// when it is empty.
    pub fn set(&mut self, id: &mc_protocol::Identifier, contents: Compound) {
        let ns = id.namespace.clone();
        if self.container(&ns).is_none() {
            let c = self.load_container(&ns);
            self.namespaces.push((ns.clone(), c));
        }
        let container = self
            .namespaces
            .iter_mut()
            .find(|(n, _)| *n == ns)
            .map(|(_, c)| c)
            .expect("container pushed above");
        // `Container.put`.
        match container.storage.iter_mut().find(|(p, _)| *p == id.path) {
            Some((_, t)) => {
                if contents.is_empty() {
                    let path = id.path.clone();
                    container.storage.retain(|(p, _)| *p != path);
                } else {
                    *t = contents;
                }
            }
            None => {
                if !contents.is_empty() {
                    container.storage.push((id.path.clone(), contents));
                }
            }
        }
        if !self.dirty.contains(&ns) {
            self.dirty.push(ns);
        }
    }

    /// `CommandStorage.keys`: every stored id.
    pub fn keys(&self) -> Vec<mc_protocol::Identifier> {
        let mut out = Vec::new();
        for (ns, c) in &self.namespaces {
            for (path, _) in &c.storage {
                out.push(mc_protocol::Identifier::new(ns.clone(), path.clone()));
            }
        }
        out
    }

    /// The world directory this store resolves against.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn container(&mut self, ns: &str) -> Option<&mut Container> {
        if self.namespaces.iter().any(|(n, _)| n == ns) {
            return self.namespaces.iter_mut().find(|(n, _)| n == ns).map(|(_, c)| c);
        }
        // `getContainer`: a namespace with no saved data has no container.
        let path = self.file_for(ns)?;
        let legacy = self.legacy_file(ns)?;
        if !path.exists() && !legacy.exists() {
            return None;
        }
        let c = self.load_container(ns);
        self.namespaces.push((ns.to_string(), c));
        self.namespaces.iter_mut().find(|(n, _)| n == ns).map(|(_, c)| c)
    }

    /// Validate that a storage namespace cannot traverse out of `data/`.
    fn safe_ns(ns: &str) -> bool {
        if ns.is_empty() || ns == "." || ns == ".." || ns.contains('/') || ns.contains('\\') {
            return false;
        }
        let mut comps = Path::new(ns).components();
        matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
    }

    /// `SavedDataStorage.getDataFile`.
    fn file_for(&self, ns: &str) -> Option<PathBuf> {
        if !Self::safe_ns(ns) {
            return None;
        }
        Some(self.dir.join("data").join(ns).join("command_storage.dat"))
    }

    /// The pre-`<ns>/` layout (`DimensionStorageFileFix`).
    fn legacy_file(&self, ns: &str) -> Option<PathBuf> {
        if !Self::safe_ns(ns) {
            return None;
        }
        Some(self.dir.join("data").join(format!("command_storage_{ns}.dat")))
    }

    fn load_container(&self, ns: &str) -> Container {
        // The migrated/saved file is authoritative; the flat file only keeps
        // a world that has not been saved yet readable.
        for path in [self.file_for(ns), self.legacy_file(ns)].into_iter().flatten() {
            let Some(container) = read_container(&path) else { continue };
            return container;
        }
        Container::default()
    }

    /// `SavedDataStorage.save` for the dirty namespaces only.
    pub fn save(&mut self) {
        let dirty = std::mem::take(&mut self.dirty);
        for ns in dirty {
            let Some(c) = self.namespaces.iter().find(|(n, _)| *n == ns).map(|(_, c)| c) else { continue };
            let Some(path) = self.file_for(&ns) else { continue };
            let Some(legacy) = self.legacy_file(&ns) else { continue };
            if c.storage.is_empty() {
                // An emptied namespace leaves no file behind (the codec
                // round-trips an empty `contents` map, but vanilla only
                // writes a namespace that has a container; dropping the
                // file matches `/data remove` emptying the last id).
                match std::fs::remove_file(&path) {
                    Ok(()) => retire_legacy(&legacy),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => retire_legacy(&legacy),
                    Err(e) => tracing::warn!("command storage {ns}: remove {} failed: {e}", path.display()),
                }
                continue;
            }
            if let Some(parent) = path.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    tracing::warn!("command storage {ns}: create dir failed: {e}");
                    continue;
                }
            }
            let mut contents = Compound::new();
            for (id, tag) in &c.storage {
                contents.insert(id.as_str(), Tag::Compound(tag.clone()));
            }
            let mut data = Compound::new();
            data.insert("contents", Tag::Compound(contents));
            let mut root = Compound::new();
            root.put_int("DataVersion", mc_data::DATA_VERSION);
            root.insert("data", Tag::Compound(data));
            let bytes = match mc_nbt::write_gzip_named("", &root) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("command storage {ns}: encode failed: {e}");
                    continue;
                }
            };
            beichen_world::fswriter::write_atomic_then(path, bytes, "command storage", move |written| {
                if written {
                    retire_legacy(&legacy);
                }
            });
        }
    }

    /// Load every namespace file under the world's `data/` folder, so
    /// `/data … storage` can address a namespace nobody touched yet.
    pub fn load_all(&mut self) {
        let data = self.dir.join("data");
        let Ok(entries) = std::fs::read_dir(&data) else { return };
        let mut names: Vec<String> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.join("command_storage.dat").is_file() {
                    if let Some(ns) = entry.file_name().to_str() {
                        names.push(ns.to_string());
                    }
                }
            } else if let Some(name) = entry.file_name().to_str() {
                // Legacy flat file (`command_storage_<ns>.dat`).
                if let Some(ns) = name
                    .strip_prefix("command_storage_")
                    .and_then(|s| s.strip_suffix(".dat"))
                {
                    names.push(ns.to_string());
                }
            }
        }
        names.sort();
        for ns in names {
            if self.namespaces.iter().any(|(n, _)| *n == ns) {
                continue;
            }
            let c = self.load_container(&ns);
            if !c.storage.is_empty() {
                self.namespaces.push((ns, c));
            }
        }
    }
}

/// Finish vanilla's one-time move (`DimensionStorageFileFix`,
/// `FileFixUtil.moveFile`) by deleting the flat source. Called only after the
/// modern file is durable (or proven absent after emptying), so a failed save
/// keeps the only copy it had.
fn retire_legacy(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("command storage: remove legacy {} failed: {e}", path.display());
    }
}

/// `SavedDataStorage.readTagFromDisk` + the container codec
/// (`CommandStorage`): `{"data": {"contents": {<path>: <tag>}}}`.
fn read_container(path: &Path) -> Option<Container> {
    let bytes = std::fs::read(path).ok()?;
    let (_name, root) = mc_nbt::read_gzip_named(&bytes).ok()?;
    let contents = root.get_compound("data")?.get_compound("contents")?;
    let mut storage = Vec::new();
    for (k, v) in contents.iter() {
        if let Tag::Compound(c) = v {
            storage.push((k.to_string(), c.clone()));
        }
    }
    Some(Container { storage })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beichen-cmdstorage-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_container(path: &Path, value: &str) {
        let mut demo = Compound::new();
        demo.put_str("k", value);
        let mut contents = Compound::new();
        contents.insert("demo", Tag::Compound(demo));
        let mut data = Compound::new();
        data.insert("contents", Tag::Compound(contents));
        let mut root = Compound::new();
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        root.insert("data", Tag::Compound(data));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();
    }

    #[test]
    fn modern_file_wins_over_a_legacy_snapshot() {
        let dir = temp_dir("modern-precedence");
        let id = mc_protocol::Identifier::new("beichen", "demo");
        write_container(&dir.join("data/command_storage_beichen.dat"), "legacy");
        write_container(&dir.join("data/beichen/command_storage.dat"), "modern");
        let mut s = CommandStorage::new(&dir);
        s.load_all();
        assert_eq!(s.get(&id).get_str("k"), Some("modern"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_snapshot_is_retired_after_a_successful_save() {
        let dir = temp_dir("legacy-retire");
        let id = mc_protocol::Identifier::new("beichen", "demo");
        let legacy = dir.join("data/command_storage_beichen.dat");
        let modern = dir.join("data/beichen/command_storage.dat");
        write_container(&legacy, "legacy");
        let mut s = CommandStorage::new(&dir);
        s.load_all();
        assert_eq!(s.get(&id).get_str("k"), Some("legacy"));

        let mut updated = Compound::new();
        updated.put_str("k", "updated");
        s.set(&id, updated);
        s.save();
        beichen_world::fswriter::drain();
        assert!(!legacy.exists(), "the migrated source must be retired after the new file is durable");

        let mut reloaded = CommandStorage::new(&dir);
        reloaded.load_all();
        assert_eq!(reloaded.get(&id).get_str("k"), Some("updated"));

        // Emptying the last id removes the modern file; the retired legacy
        // snapshot must not resurrect it on the next boot.
        reloaded.set(&id, Compound::new());
        reloaded.save();
        beichen_world::fswriter::drain();
        assert!(!modern.exists());
        let mut empty = CommandStorage::new(&dir);
        empty.load_all();
        assert!(empty.get(&id).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `set`/`get` round-trip, the empty-compound drop and the on-disk file
    /// shape (`<world>/data/<ns>/command_storage.dat`).
    #[test]
    fn set_get_and_persist_round_trip() {
        let dir = temp_dir("roundtrip");
        let id = mc_protocol::Identifier::new("minecraft", "demo");
        {
            let mut s = CommandStorage::new(&dir);
            assert!(s.get(&id).is_empty());
            let mut c = Compound::new();
            c.put_int("n", 7);
            s.set(&id, c);
            s.save();
            beichen_world::fswriter::drain();
        }
        let path = dir.join("data").join("minecraft").join("command_storage.dat");
        assert!(path.is_file(), "storage file must be written");
        let mut s = CommandStorage::new(&dir);
        s.load_all();
        assert_eq!(s.get(&id).get_int("n"), Some(7));
        assert_eq!(s.keys(), vec![id.clone()]);
        // An emptied id disappears (`Container.put`).
        s.set(&id, Compound::new());
        assert!(s.get(&id).is_empty());
        assert!(s.keys().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The legacy flat file is still read (`DimensionStorageFileFix`).
    #[test]
    fn reads_the_legacy_flat_file() {
        let dir = temp_dir("legacy");
        let mut contents = Compound::new();
        let mut demo = Compound::new();
        demo.put_str("k", "v");
        contents.insert("demo", Tag::Compound(demo));
        let mut data = Compound::new();
        data.insert("contents", Tag::Compound(contents));
        let mut root = Compound::new();
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        root.insert("data", Tag::Compound(data));
        let bytes = mc_nbt::write_gzip_named("", &root).unwrap();
        let path = dir.join("data").join("command_storage_beichen.dat");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let id = mc_protocol::Identifier::new("beichen", "demo");
        let mut s = CommandStorage::new(&dir);
        s.load_all();
        assert_eq!(s.get(&id).get_str("k"), Some("v"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
