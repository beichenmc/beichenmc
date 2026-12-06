//! Server-wide map saved-data store (`MapStore`, `MapItemSavedData`, `ServerMaps`).

pub mod data;
pub mod decoration;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use beichen_menu::click::{MAP_POST_LOCK, MAP_POST_SCALE, MapFlags, MapSource};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, ItemStack};

pub use data::{MapBanner, MapDecoration, MapFrame, MapItemSavedData};

/// The server-wide map store (`MinecraftServer.getDataStorage`). Loaded
/// lazily from the overworld world dir on first use.
#[derive(Default)]
pub struct MapStore {
    inner: Option<Inner>,
}

struct Inner {
    dir: PathBuf,
    last_map_id: i32,
    index_dirty: bool,
    maps: BTreeMap<i32, MapItemSavedData>,
    failed: std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>>,
}

impl MapStore {
    #[allow(clippy::too_many_arguments)]
    pub fn create_fresh(
        &mut self,
        dir: &Path,
        origin_x: f64,
        origin_z: f64,
        scale: u8,
        tracking_position: bool,
        unlimited_tracking: bool,
        dimension: &str,
    ) -> i32 {
        let data = MapItemSavedData::create_fresh(
            origin_x,
            origin_z,
            scale,
            tracking_position,
            unlimited_tracking,
            dimension,
        );
        self.set_new(dir, data)
    }

    pub fn set_new(&mut self, dir: &Path, mut data: MapItemSavedData) -> i32 {
        let inner = self.inner(dir);
        inner.last_map_id += 1;
        inner.index_dirty = true;
        let id = inner.last_map_id;
        data.mark_dirty();
        inner.maps.insert(id, data);
        id
    }

    pub fn data(&mut self, dir: &Path, id: i32) -> Option<&MapItemSavedData> {
        self.load(dir, id).map(|m| &*m)
    }

    pub fn data_mut(&mut self, dir: &Path, id: i32) -> Option<&mut MapItemSavedData> {
        self.load(dir, id)
    }

    pub fn save_dirty(&mut self) {
        let Some(inner) = self.inner.as_mut() else { return };
        let dir = inner.dir.clone();
        let failed = std::mem::take(&mut *inner.failed.lock().unwrap_or_else(|e| e.into_inner()));
        for path in failed {
            match path.file_name().and_then(|n| n.to_str()) {
                Some("last_id.dat") => inner.index_dirty = true,
                Some(name) => {
                    if let Some(map) = name
                        .strip_suffix(".dat")
                        .and_then(|s| s.parse::<i32>().ok())
                        .and_then(|id| inner.maps.get_mut(&id))
                    {
                        map.mark_dirty();
                    }
                }
                None => {}
            }
        }
        if inner.index_dirty {
            write_saved_data(
                &data_file(&dir, "maps/last_id.dat"),
                &index_nbt(inner.last_map_id),
                &inner.failed,
            );
            inner.index_dirty = false;
        }
        for (id, map) in inner.maps.iter_mut() {
            if map.is_dirty() {
                write_saved_data(
                    &data_file(&dir, &format!("maps/{id}.dat")),
                    &map.to_nbt(),
                    &inner.failed,
                );
                map.clear_dirty();
            }
        }
    }

    fn load(&mut self, dir: &Path, id: i32) -> Option<&mut MapItemSavedData> {
        let inner = self.inner(dir);
        if !inner.maps.contains_key(&id) {
            let saved = read_saved_data(&data_file(&inner.dir, &format!("maps/{id}.dat")))?;
            inner.maps.insert(id, MapItemSavedData::from_nbt(&saved)?);
        }
        inner.maps.get_mut(&id)
    }

    fn inner(&mut self, dir: &Path) -> &mut Inner {
        if self.inner.is_none() {
            let mut inner = Inner {
                dir: dir.to_path_buf(),
                last_map_id: -1,
                index_dirty: false,
                failed: Default::default(),
                maps: BTreeMap::new(),
            };
            if let Some(data) = read_saved_data(&data_file(&inner.dir, "maps/last_id.dat")) {
                inner.last_map_id = data.get_int("map").unwrap_or(-1);
            }
            self.inner = Some(inner);
        }
        self.inner.as_mut().expect("initialised above")
    }
}

/// The cartography table's view of the map store.
pub struct ServerMaps<'a> {
    pub store: &'a mut MapStore,
    pub dir: &'a Path,
}

impl MapSource for ServerMaps<'_> {
    fn map_flags(&mut self, map_id: i32) -> Option<MapFlags> {
        let data = self.store.data(self.dir, map_id)?;
        Some(MapFlags { locked: data.locked, scale: data.scale })
    }

    fn crafted_post_process(&mut self, stack: &mut ItemStack) {
        let post = match stack.patch.get(mc_data::components::MAP_POST_PROCESSING) {
            Some(DataComponent::MapPostProcessing(post)) => *post,
            _ => return,
        };
        stack.patch.remove(mc_data::components::MAP_POST_PROCESSING);
        let old = match stack.patch.get(mc_data::components::MAP_ID) {
            Some(DataComponent::MapId(id)) => *id,
            _ => return,
        };
        let Some(original) = self.store.data(self.dir, old) else { return };
        let next = match post {
            MAP_POST_LOCK => original.locked(),
            MAP_POST_SCALE => original.scaled(),
            _ => return,
        };
        let id = self.store.set_new(self.dir, next);
        stack.patch.set(mc_data::components::MAP_ID, DataComponent::MapId(id));
    }
}

fn data_file(dir: &Path, path: &str) -> PathBuf {
    dir.join("data").join("minecraft").join(path)
}

fn index_nbt(last_map_id: i32) -> Compound {
    let mut data = Compound::new();
    data.insert("map", Tag::Int(last_map_id));
    data
}

fn read_saved_data(path: &Path) -> Option<Compound> {
    let bytes = std::fs::read(path).ok()?;
    let raw = decompress_gzip(&bytes).ok()?;
    let (_name, root) = mc_nbt::read_named(&raw).ok()?;
    root.get_compound("data").cloned()
}

fn write_saved_data(
    path: &Path,
    data: &Compound,
    failed: &std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>>,
) {
    let mut root = Compound::new();
    root.insert("DataVersion", Tag::Int(mc_data::DATA_VERSION));
    root.insert("data", Tag::Compound(data.clone()));
    let mut raw = Vec::new();
    if mc_nbt::write_named("", &root, &mut raw).is_err() {
        tracing::warn!(path = %path.display(), "map saved data: NBT encode failed");
        return;
    }
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    if enc.write_all(&raw).is_err() {
        return;
    }
    let Ok(gz) = enc.finish() else { return };
    let failed = failed.clone();
    let recorded = path.to_path_buf();
    beichen_world::fswriter::write_file_then(path.to_path_buf(), gz, "map saved data", move |ok| {
        if !ok {
            failed.lock().unwrap_or_else(|e| e.into_inner()).push(recorded);
        }
    });
}

fn decompress_gzip(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut d = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    d.read_to_end(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "beichen-maps-{}-{}-{name}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn marker_map(color: u8) -> MapItemSavedData {
        let mut banner = Compound::new();
        banner.insert("pos", Tag::IntArray(vec![258, 70, 254]));
        banner.insert("color", Tag::String("red".into()));
        let mut banners = mc_nbt::List::new();
        banners.push(Tag::Compound(banner));
        let mut data = Compound::new();
        data.insert("dimension", Tag::String("minecraft:overworld".into()));
        data.insert("xCenter", Tag::Int(256));
        data.insert("zCenter", Tag::Int(256));
        data.insert("colors", Tag::ByteArray(vec![0; data::COLOR_BYTES]));
        data.insert("banners", Tag::List(banners));
        let mut m = MapItemSavedData::from_nbt(&data).expect("valid");
        m.set_color(7, 7, color);
        m
    }

    #[test]
    fn store_persists_index_maps_colors_and_markers_across_a_reload() {
        let scratch = Scratch::new("reload");
        let dir = scratch.0.as_path();
        let mut store = MapStore::default();
        let a = store.create_fresh(dir, 200.0, 201.0, 0, true, false, "minecraft:overworld");
        let b = store.set_new(dir, marker_map(33));
        assert_eq!((a, b), (0, 1));
        store.data_mut(dir, a).expect("map 0").set_color(1, 2, 9);
        store.save_dirty();
        beichen_world::fswriter::drain();

        assert!(dir.join("data/minecraft/maps/last_id.dat").is_file());
        assert!(dir.join("data/minecraft/maps/0.dat").is_file());
        assert!(dir.join("data/minecraft/maps/1.dat").is_file());

        let mut reloaded = MapStore::default();
        let m0 = reloaded.data(dir, 0).expect("map 0 reloads");
        assert_eq!((m0.x_center, m0.z_center), (256, 256));
        assert_eq!(m0.color(1, 2), 9);
        let m1 = reloaded.data(dir, 1).expect("map 1 reloads");
        assert_eq!(m1.color(7, 7), 33);
        assert_eq!(m1.banners().count(), 1);
        assert_eq!(m1.decorations().count(), 1);
        assert_eq!(
            reloaded.create_fresh(dir, 0.0, 0.0, 0, true, false, "minecraft:overworld"),
            2
        );
    }

    #[test]
    fn a_clean_map_is_not_rewritten_on_save() {
        let scratch = Scratch::new("clean");
        let dir = scratch.0.as_path();
        let mut store = MapStore::default();
        let id = store.set_new(dir, marker_map(1));
        store.save_dirty();
        beichen_world::fswriter::drain();
        let file = dir.join(format!("data/minecraft/maps/{id}.dat"));
        std::fs::write(&file, b"sentinel").expect("overwrite");

        store.save_dirty();
        beichen_world::fswriter::drain();
        assert_eq!(std::fs::read(&file).expect("read"), b"sentinel");

        store.data_mut(dir, id).expect("loaded").set_color(0, 0, 5);
        store.save_dirty();
        beichen_world::fswriter::drain();
        assert_ne!(std::fs::read(&file).expect("read"), b"sentinel");
    }

    #[test]
    fn a_failed_map_write_is_retried_by_the_next_save() {
        let scratch = Scratch::new("retry");
        let dir = scratch.0.as_path();
        let mut store = MapStore::default();
        let id = store.set_new(dir, marker_map(7));
        std::fs::create_dir_all(dir.join("data/minecraft")).expect("data dir");
        std::fs::write(dir.join("data/minecraft/maps"), b"blocker").expect("blocker");
        store.save_dirty();
        beichen_world::fswriter::drain();
        assert!(!dir.join(format!("data/minecraft/maps/{id}.dat")).exists());

        std::fs::remove_file(dir.join("data/minecraft/maps")).expect("clear blocker");
        store.save_dirty();
        beichen_world::fswriter::drain();
        assert!(dir.join(format!("data/minecraft/maps/{id}.dat")).is_file());
    }
}
