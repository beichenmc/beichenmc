//! `CustomBossEvents` saved data (`server/bossevents/CustomBossEvent`).

use mc_nbt::{Compound, Tag};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;
use mc_protocol::Identifier;

use crate::boss_bar::BossBar;

/// One custom boss bar (`CustomBossEvent`).
pub struct CustomBossBar {
    pub id: Identifier,
    pub bar: BossBar,
    pub value: i32,
    pub max: i32,
}

impl CustomBossBar {
    pub fn new(id: Identifier, name: Text, uuid: uuid::Uuid) -> Self {
        let mut bar = BossBar::new(
            name,
            up::BossBarColor::White,
            up::BossBarOverlay::Progress,
            up::BossBarProperties::default(),
        );
        bar.id = uuid;
        bar.progress = 0.0;
        Self { id, bar, value: 0, max: 100 }
    }

    pub fn set_value(&mut self, value: i32) {
        self.value = value;
        self.bar.progress = progress(value, self.max);
    }

    pub fn set_max(&mut self, max: i32) {
        self.max = max;
        self.bar.progress = progress(self.value, max);
    }

    pub fn display_name(&self) -> String {
        format!("[{}]", self.bar.name.to_plain())
    }
}

fn progress(value: i32, max: i32) -> f32 {
    (value as f32 / max as f32).clamp(0.0, 1.0)
}

/// `CustomBossEvents` — server-wide store, insertion ordered.
#[derive(Default)]
pub struct CustomBossEvents {
    pub bars: Vec<CustomBossBar>,
    pub dirty: bool,
}

impl CustomBossEvents {
    pub fn get(&self, id: &Identifier) -> Option<&CustomBossBar> {
        self.bars.iter().find(|b| &b.id == id)
    }

    pub fn get_mut(&mut self, id: &Identifier) -> Option<&mut CustomBossBar> {
        self.bars.iter_mut().find(|b| &b.id == id)
    }

    pub fn create(&mut self, id: Identifier, name: Text, uuid: uuid::Uuid) -> &mut CustomBossBar {
        self.bars.push(CustomBossBar::new(id, name, uuid));
        self.dirty = true;
        self.bars.last_mut().expect("just pushed")
    }

    pub fn remove(&mut self, id: &Identifier) {
        self.bars.retain(|b| &b.id != id);
        self.dirty = true;
    }

    pub fn take(&mut self, id: &Identifier) -> Option<CustomBossBar> {
        let at = self.bars.iter().position(|b| &b.id == id)?;
        self.dirty = true;
        Some(self.bars.remove(at))
    }

    pub fn to_nbt(&self) -> Compound {
        let mut map = Compound::new();
        for b in &self.bars {
            let mut c = Compound::new();
            c.insert("Name", b.bar.name.to_nbt());
            c.put_bool("Visible", b.bar.visible);
            c.put_int("Value", b.value);
            c.put_int("Max", b.max);
            c.put_str("Color", color_name(b.bar.color));
            c.put_str("Overlay", overlay_name(b.bar.overlay));
            c.put_bool("DarkenScreen", b.bar.properties.darken_screen);
            c.put_bool("PlayBossMusic", b.bar.properties.play_music);
            c.put_bool("CreateWorldFog", b.bar.properties.create_world_fog);
            map.insert(b.id.to_string(), Tag::Compound(c));
        }
        map
    }

    pub fn from_nbt(&mut self, data: &Compound) {
        for (key, value) in data.iter() {
            let Ok(id) = key.parse::<Identifier>() else { continue };
            let Some(c) = value.as_compound() else { continue };
            let name = c
                .get("Name")
                .and_then(|t| Text::from_nbt(t).ok())
                .unwrap_or_else(|| Text::literal(key));
            let mut bar = CustomBossBar::new(id.clone(), name, uuid::Uuid::new_v4());
            bar.bar.visible = c.get_bool("Visible").unwrap_or(false);
            bar.value = c.get_int("Value").unwrap_or(0);
            bar.max = c.get_int("Max").unwrap_or(100);
            bar.bar.color = c
                .get_str("Color")
                .and_then(color_by_name)
                .unwrap_or(up::BossBarColor::White);
            bar.bar.overlay = c
                .get_str("Overlay")
                .and_then(overlay_by_name)
                .unwrap_or(up::BossBarOverlay::Progress);
            bar.bar.properties = up::BossBarProperties {
                darken_screen: c.get_bool("DarkenScreen").unwrap_or(false),
                play_music: c.get_bool("PlayBossMusic").unwrap_or(false),
                create_world_fog: c.get_bool("CreateWorldFog").unwrap_or(false),
            };
            bar.bar.progress = progress(bar.value, bar.max);
            self.bars.push(bar);
        }
    }
}

pub const BOSS_EVENTS_FILE: &str = "data/minecraft/custom_boss_events.dat";

pub fn color_name(c: up::BossBarColor) -> &'static str {
    match c {
        up::BossBarColor::Pink => "pink",
        up::BossBarColor::Blue => "blue",
        up::BossBarColor::Red => "red",
        up::BossBarColor::Green => "green",
        up::BossBarColor::Yellow => "yellow",
        up::BossBarColor::Purple => "purple",
        up::BossBarColor::White => "white",
    }
}

pub fn color_by_name(n: &str) -> Option<up::BossBarColor> {
    Some(match n {
        "pink" => up::BossBarColor::Pink,
        "blue" => up::BossBarColor::Blue,
        "red" => up::BossBarColor::Red,
        "green" => up::BossBarColor::Green,
        "yellow" => up::BossBarColor::Yellow,
        "purple" => up::BossBarColor::Purple,
        "white" => up::BossBarColor::White,
        _ => return None,
    })
}

pub fn overlay_name(o: up::BossBarOverlay) -> &'static str {
    match o {
        up::BossBarOverlay::Progress => "progress",
        up::BossBarOverlay::Notched6 => "notched_6",
        up::BossBarOverlay::Notched10 => "notched_10",
        up::BossBarOverlay::Notched12 => "notched_12",
        up::BossBarOverlay::Notched20 => "notched_20",
    }
}

pub fn overlay_by_name(n: &str) -> Option<up::BossBarOverlay> {
    Some(match n {
        "progress" => up::BossBarOverlay::Progress,
        "notched_6" => up::BossBarOverlay::Notched6,
        "notched_10" => up::BossBarOverlay::Notched10,
        "notched_12" => up::BossBarOverlay::Notched12,
        "notched_20" => up::BossBarOverlay::Notched20,
        _ => return None,
    })
}

pub fn load(world_dir: &std::path::Path, store: &mut CustomBossEvents) {
    let path = world_dir.join(BOSS_EVENTS_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        store.dirty = true;
        return;
    };
    let Ok((_n, root)) = mc_nbt::read_gzip_named(&bytes) else {
        tracing::warn!("custom_boss_events: {} unreadable", path.display());
        store.dirty = true;
        return;
    };
    if let Some(data) = root.get_compound("data") {
        store.from_nbt(data);
    }
    store.dirty = true;
}

pub fn save(world_dir: &std::path::Path, store: &mut CustomBossEvents) {
    if !store.dirty {
        return;
    }
    let path = world_dir.join(BOSS_EVENTS_FILE);
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(store.to_nbt()));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("custom_boss_events: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "custom_boss_events");
    store.dirty = false;
}
