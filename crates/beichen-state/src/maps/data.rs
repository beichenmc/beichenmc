//! `MapItemSavedData` (`MapItemSavedData`):
//! one map's state — centre, scale, the 128x128 colour bytes, tracking flags,
//! the lock, and the decoration markers. Persistence (the file layout and the
//! `MapIndex` counter) is in `maps/mod.rs`.
//!
//! Banners and frames are persisted; their decorations are rebuilt from them
//! on load (`MapItemSavedData` constructor). Player decorations
//! are not persisted: the viewers' per-tick `tickCarriedBy` (`MapItemSavedData`) rebuilds them.

use std::collections::BTreeMap;
use std::sync::Arc;

use indexmap::IndexMap;
use mc_protocol::packets::map_item::{MapDecoration as WireDecoration, MapItemData, MapPatch as WirePatch};
use mc_data::math::BlockPos;
use mc_nbt::{Compound, List, Tag};

use super::decoration::{self, MapDecorationType};

/// `MapItemSavedData.MAP_SIZE` (`MapItemSavedData`).
pub const MAP_SIZE: i32 = 128;
/// `MapItemSavedData.MAX_SCALE`.
pub const MAX_SCALE: u8 = 4;
/// `MapItemSavedData.TRACKED_DECORATION_LIMIT`.
pub const TRACKED_DECORATION_LIMIT: i32 = 256;
/// `new byte[16384]`.
pub const COLOR_BYTES: usize = (MAP_SIZE * MAP_SIZE) as usize;
/// `Level.NETHER` (`Level`), the dimension whose decorations rotate with time.
const NETHER: &str = "minecraft:the_nether";

/// `MapDecoration` (`MapDecoration`): one icon on a map.
#[derive(Clone, Debug, PartialEq)]
pub struct MapDecoration {
    pub ty: &'static MapDecorationType,
    /// `clampMapCoordinate` output (`MapItemSavedData`).
    pub x: i8,
    pub y: i8,
    /// `rot & 15` (`MapDecoration`).
    pub rot: i8,
    pub name: Option<String>,
}

/// `MapBanner(pos, color, name)` (`MapBanner`).
#[derive(Clone, Debug, PartialEq)]
pub struct MapBanner {
    pub pos: BlockPos,
    /// `DyeColor` serialized name.
    pub color: String,
    pub name: Option<String>,
}

impl MapBanner {
    /// `MapBanner.getId` (`MapBanner`).
    pub fn id(&self) -> String {
        format!("banner-{},{},{}", self.pos.x, self.pos.y, self.pos.z)
    }

    fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        c.insert("pos", int_array(self.pos));
        c.insert("color", Tag::String(self.color.clone()));
        if let Some(name) = &self.name {
            c.insert("name", Tag::String(name.clone()));
        }
        c
    }

    fn from_nbt(c: &Compound) -> Option<Self> {
        Some(MapBanner {
            pos: block_pos(c.get_int_array("pos")?)?,
            // `lenientOptionalFieldOf("color", WHITE)` (`MapBanner`).
            color: decoration::normalize_dye(c.get_str("color").unwrap_or("white")).to_string(),
            name: c.get_str("name").map(str::to_string),
        })
    }
}

/// `MapFrame(pos, rotation, entityId)` (`MapFrame`).
#[derive(Clone, Debug, PartialEq)]
pub struct MapFrame {
    pub pos: BlockPos,
    pub rotation: i32,
    pub entity_id: i32,
}

impl MapFrame {
    /// `MapFrame.getId` → `MapFrame.frameId(pos)` (`MapFrame`).
    pub fn id(&self) -> String {
        frame_id(self.pos)
    }

    fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        c.insert("pos", int_array(self.pos));
        c.insert("rotation", Tag::Int(self.rotation));
        c.insert("entity_id", Tag::Int(self.entity_id));
        c
    }

    fn from_nbt(c: &Compound) -> Option<Self> {
        Some(MapFrame {
            pos: block_pos(c.get_int_array("pos")?)?,
            rotation: c.get_int("rotation")?,
            entity_id: c.get_int("entity_id")?,
        })
    }
}

/// `MapFrame.frameId(pos)` (`MapFrame`): the marker key by block position.
pub fn frame_id(pos: BlockPos) -> String {
    format!("frame-{},{},{}", pos.x, pos.y, pos.z)
}

/// `MapItemSavedData.getFrameKey` (`MapItemSavedData`): the
/// decoration key of a frame, by entity id.
fn frame_key(entity_id: i32) -> String {
    format!("frame-{entity_id}")
}

fn int_array(pos: BlockPos) -> Tag {
    Tag::IntArray(vec![pos.x, pos.y, pos.z])
}

fn block_pos(v: &[i32]) -> Option<BlockPos> {
    match v {
        [x, y, z] => Some(BlockPos { x: *x, y: *y, z: *z }),
        _ => None,
    }
}

/// `MapItemSavedData` minus the per-player tracking (`carriedBy`, `HoldingPlayer`).
#[derive(Clone, Debug)]
pub struct MapItemSavedData {
    /// `dimension` — the level's registry key.
    pub dimension: String,
    /// `centerX`.
    pub x_center: i32,
    /// `centerZ`.
    pub z_center: i32,
    /// `scale`, 0..=4.
    pub scale: u8,
    /// `colors`: row-major 128x128 packed map colour bytes.
    pub colors: Vec<u8>,
    /// `trackingPosition`.
    pub tracking_position: bool,
    /// `unlimitedTracking`.
    pub unlimited_tracking: bool,
    /// `locked`.
    pub locked: bool,
    /// `bannerMarkers`, keyed by `MapBanner.getId`.
    banner_markers: BTreeMap<String, MapBanner>,
    /// `frameMarkers`, keyed by `MapFrame.getId`.
    frame_markers: BTreeMap<String, MapFrame>,
    /// `decorations`: a `LinkedHashMap`, so insertion order is kept.
    decorations: IndexMap<String, MapDecoration>,
    /// `trackedDecorationCount`.
    tracked_decoration_count: i32,
    /// Set by every change that vanilla reports with `setDirty()`; the store
    /// clears it after writing the file.
    dirty: bool,
    /// The viewers (`carriedByPlayers`/`carriedBy`), one dirty state each. Not persisted.
    holders: Vec<HoldingPlayer>,
}

/// `MapItemSavedData.HoldingPlayer` (`MapItemSavedData`): one viewer's dirty
/// state. Vanilla keys it by `Player`; the port keys it by entity id. Not persisted: a map
/// reloaded from disk starts with no viewers.
#[derive(Clone, Debug)]
pub struct HoldingPlayer {
    /// The viewer's entity id.
    pub eid: i32,
    /// The viewer's plain name: the decoration key of its player marker (`getPlainTextName`).
    pub name: Arc<str>,
    /// `dirtyData`: the colour rectangle needs sending.
    dirty_data: bool,
    min_dirty_x: i32,
    min_dirty_y: i32,
    max_dirty_x: i32,
    max_dirty_y: i32,
    /// `dirtyDecorations`: the icon list needs sending (every fifth tick).
    dirty_decorations: bool,
    /// `tick`: counts icon sends while the icons are dirty.
    tick: i32,
    /// `step`: the column stripe this viewer's update samples (`imgX & 15`).
    pub step: i32,
}

impl HoldingPlayer {
    /// A new viewer sends the whole map first: `dirtyData = true` over `0..127`.
    fn new(eid: i32, name: &str) -> Self {
        HoldingPlayer {
            eid,
            name: Arc::from(name),
            dirty_data: true,
            min_dirty_x: 0,
            min_dirty_y: 0,
            max_dirty_x: MAP_SIZE - 1,
            max_dirty_y: MAP_SIZE - 1,
            dirty_decorations: true,
            tick: 0,
            step: 0,
        }
    }

    /// `HoldingPlayer.markColorsDirty` (`MapItemSavedData`).
    fn mark_colors_dirty(&mut self, x: i32, y: i32) {
        if self.dirty_data {
            self.min_dirty_x = self.min_dirty_x.min(x);
            self.min_dirty_y = self.min_dirty_y.min(y);
            self.max_dirty_x = self.max_dirty_x.max(x);
            self.max_dirty_y = self.max_dirty_y.max(y);
        } else {
            self.dirty_data = true;
            self.min_dirty_x = x;
            self.min_dirty_y = y;
            self.max_dirty_x = x;
            self.max_dirty_y = y;
        }
    }
}

/// `HoldingPlayer.createPatch` (`MapItemSavedData`): the `[min, max]` rectangle
/// of colour bytes, row-major (`patch[x + y * width]`).
fn rect_patch(colors: &[u8], min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> WirePatch {
    let width = max_x + 1 - min_x;
    let height = max_y + 1 - min_y;
    let mut out = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            out.push(colors[(min_x + x + (min_y + y) * MAP_SIZE) as usize]);
        }
    }
    WirePatch {
        start_x: min_x as u8,
        start_y: min_y as u8,
        width: width as u8,
        height: height as u8,
        colors: out,
    }
}

/// `MapDecoration` → its wire form (`MapDecoration.STREAM_CODEC`, `MapDecoration`).
fn wire_decoration(d: &MapDecoration) -> WireDecoration {
    WireDecoration {
        type_id: decoration::registry_id(d.ty),
        x: d.x,
        y: d.y,
        rot: d.rot,
        name: d.name.clone(),
    }
}

impl MapItemSavedData {
    fn new(
        x_center: i32,
        z_center: i32,
        scale: u8,
        tracking_position: bool,
        unlimited_tracking: bool,
        locked: bool,
        dimension: &str,
    ) -> Self {
        MapItemSavedData {
            dimension: dimension.to_string(),
            x_center,
            z_center,
            scale,
            colors: vec![0; COLOR_BYTES],
            tracking_position,
            unlimited_tracking,
            locked,
            banner_markers: BTreeMap::new(),
            frame_markers: BTreeMap::new(),
            decorations: IndexMap::new(),
            tracked_decoration_count: 0,
            dirty: false,
            holders: Vec::new(),
        }
    }

    /// `MapItemSavedData.createFresh(originX, originY, scale, …)`
    /// (`MapItemSavedData`): the centre snaps to the middle of the
    /// `128 << scale` grid cell that holds the origin, so nearby origins share one map.
    pub fn create_fresh(
        origin_x: f64,
        origin_z: f64,
        scale: u8,
        tracking_position: bool,
        unlimited_tracking: bool,
        dimension: &str,
    ) -> Self {
        let size = MAP_SIZE * (1 << scale);
        let area_x = ((origin_x + 64.0) / size as f64).floor() as i32;
        let area_z = ((origin_z + 64.0) / size as f64).floor() as i32;
        let x = area_x * size + size / 2 - 64;
        let z = area_z * size + size / 2 - 64;
        Self::new(x, z, scale, tracking_position, unlimited_tracking, false, dimension)
    }

    /// `MapItemSavedData.locked()`: a locked copy that keeps the
    /// colours, banners and decorations, but not the frame markers.
    pub fn locked(&self) -> Self {
        let mut result = Self::new(
            self.x_center,
            self.z_center,
            self.scale,
            self.tracking_position,
            self.unlimited_tracking,
            true,
            &self.dimension,
        );
        result.banner_markers = self.banner_markers.clone();
        result.decorations = self.decorations.clone();
        result.tracked_decoration_count = self.tracked_decoration_count;
        result.colors.copy_from_slice(&self.colors);
        result
    }

    /// `MapItemSavedData.scaled()`: a fresh map one zoom level out,
    /// centred by `createFresh` on this map's centre (colours are not copied).
    pub fn scaled(&self) -> Self {
        Self::create_fresh(
            self.x_center as f64,
            self.z_center as f64,
            (self.scale + 1).min(MAX_SCALE),
            self.tracking_position,
            self.unlimited_tracking,
            &self.dimension,
        )
    }

    /// `MapItemSavedData.CODEC` read side (`MapItemSavedData`,
    /// constructor): required `dimension`, `xCenter`, `zCenter` and
    /// `colors`; optional `scale` (0), `trackingPosition` (true),
    /// `unlimitedTracking` (false), `locked` (false), `banners`, `frames`.
    /// A `colors` array that is not 16384 bytes is ignored.
    pub fn from_nbt(data: &Compound) -> Option<Self> {
        let dimension = data.get_str("dimension")?;
        let scale = data.get_byte("scale").unwrap_or(0).clamp(0, MAX_SCALE as i8) as u8;
        let mut map = Self::new(
            data.get_int("xCenter")?,
            data.get_int("zCenter")?,
            scale,
            data.get_byte("trackingPosition").map_or(true, |v| v != 0),
            data.get_byte("unlimitedTracking").is_some_and(|v| v != 0),
            data.get_byte("locked").is_some_and(|v| v != 0),
            dimension,
        );
        if let Some(colors) = data.get_byte_array("colors") {
            if colors.len() == COLOR_BYTES {
                map.colors = colors.iter().map(|b| *b as u8).collect();
            }
        }
        for banner in list_of(data, "banners", |c| MapBanner::from_nbt(c))? {
            let id = banner.id();
            let ty = decoration::banner(&banner.color);
            map.banner_markers.insert(id.clone(), banner.clone());
            map.add_decoration(
                ty,
                &id,
                banner.pos.x as f64,
                banner.pos.z as f64,
                180.0,
                banner.name.clone(),
                None,
            );
        }
        for frame in list_of(data, "frames", |c| MapFrame::from_nbt(c))? {
            let id = frame.id();
            map.frame_markers.insert(id, frame.clone());
            map.add_decoration(
                &decoration::FRAME,
                &frame_key(frame.entity_id),
                frame.pos.x as f64,
                frame.pos.z as f64,
                frame.rotation as f64,
                None,
                None,
            );
        }
        Some(map)
    }

    /// The codec write side: the compound `MapItemSavedData.CODEC` encodes.
    pub fn to_nbt(&self) -> Compound {
        let mut data = Compound::new();
        data.insert("dimension", Tag::String(self.dimension.clone()));
        data.insert("xCenter", Tag::Int(self.x_center));
        data.insert("zCenter", Tag::Int(self.z_center));
        data.insert("scale", Tag::Byte(self.scale as i8));
        data.insert("colors", Tag::ByteArray(self.colors.iter().map(|b| *b as i8).collect()));
        data.insert("trackingPosition", Tag::Byte(self.tracking_position as i8));
        data.insert("unlimitedTracking", Tag::Byte(self.unlimited_tracking as i8));
        data.insert("locked", Tag::Byte(self.locked as i8));
        let mut banners = List::new();
        for b in self.banner_markers.values() {
            banners.push(Tag::Compound(b.to_nbt()));
        }
        data.insert("banners", Tag::List(banners));
        let mut frames = List::new();
        for f in self.frame_markers.values() {
            frames.push(Tag::Compound(f.to_nbt()));
        }
        data.insert("frames", Tag::List(frames));
        data
    }

    /// `MapItemSavedData.updateColor`: writes a pixel only when it
    /// changes; `true` when it did.
    pub fn update_color(&mut self, x: i32, y: i32, new_color: u8) -> bool {
        if self.color(x, y) != new_color {
            self.set_color(x, y, new_color);
            true
        } else {
            false
        }
    }

    /// `MapItemSavedData.setColor` → `setColorsDirty`: every viewer's
    /// dirty rectangle grows to include the pixel.
    pub fn set_color(&mut self, x: i32, y: i32, new_color: u8) {
        self.colors[(x + y * MAP_SIZE) as usize] = new_color;
        self.dirty = true;
        for h in &mut self.holders {
            h.mark_colors_dirty(x, y);
        }
    }

    /// The packed colour at `(x, y)`.
    pub fn color(&self, x: i32, y: i32) -> u8 {
        self.colors[(x + y * MAP_SIZE) as usize]
    }

    /// `MapItemSavedData.getDecorations`, in insertion order.
    pub fn decorations(&self) -> impl Iterator<Item = &MapDecoration> {
        self.decorations.values()
    }

    /// `MapItemSavedData.isTrackedCountOverLimit`.
    pub fn is_tracked_count_over_limit(&self, limit: i32) -> bool {
        self.tracked_decoration_count > limit
    }

    /// The banner markers, in key order (`MapItemSavedData.getBanners`).
    pub fn banners(&self) -> impl Iterator<Item = &MapBanner> {
        self.banner_markers.values()
    }

    /// The frame markers, in key order.
    pub fn frames(&self) -> impl Iterator<Item = &MapFrame> {
        self.frame_markers.values()
    }

    /// `MapItemSavedData.setDirty` — the store writes this map on the next save.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// `MapItemSavedData.getHoldingPlayer` (`MapItemSavedData`): the viewer's
    /// dirty state, created on first use with the viewer's name.
    pub fn holding_player(&mut self, eid: i32, name: &str) -> &mut HoldingPlayer {
        let idx = match self.holders.iter().position(|h| h.eid == eid) {
            Some(i) => i,
            None => {
                self.holders.push(HoldingPlayer::new(eid, name));
                self.holders.len() - 1
            }
        };
        &mut self.holders[idx]
    }

    /// `carriedBy.size()` (`MapItemSavedData`).
    pub fn carried_by_len(&self) -> usize {
        self.holders.len()
    }

    /// `carriedBy.get(i)`: the viewer's entity id and name.
    pub fn carried_by_at(&self, i: usize) -> Option<(i32, Arc<str>)> {
        self.holders.get(i).map(|h| (h.eid, Arc::clone(&h.name)))
    }

    /// `carriedBy.remove` + `carriedByPlayers.remove` (`MapItemSavedData`).
    pub fn remove_holder(&mut self, eid: i32) {
        self.holders.retain(|h| h.eid != eid);
    }

    /// `decorations.containsKey(key)` (`MapItemSavedData`).
    pub fn has_decoration(&self, key: &str) -> bool {
        self.decorations.contains_key(key)
    }

    /// `MapItemSavedData.getUpdatePacket` with `HoldingPlayer.nextUpdatePacket`
    /// : the colour patch when the viewer's rectangle is dirty, and the icon list
    /// on every fifth tick while the icons are dirty. `None` when there is nothing to send
    /// or the viewer is not holding the map.
    pub fn update_for(&mut self, eid: i32, map_id: i32) -> Option<MapItemData> {
        let idx = self.holders.iter().position(|h| h.eid == eid)?;
        let h = &mut self.holders[idx];
        let patch: Option<WirePatch> = if h.dirty_data {
            h.dirty_data = false;
            Some(rect_patch(&self.colors, h.min_dirty_x, h.min_dirty_y, h.max_dirty_x, h.max_dirty_y))
        } else {
            None
        };
        // `this.dirtyDecorations && this.tick++ % 5 == 0`: the counter moves only while dirty.
        let decorations: Option<Vec<WireDecoration>> = if h.dirty_decorations && {
            let t = h.tick;
            h.tick = t.wrapping_add(1);
            t % 5 == 0
        } {
            h.dirty_decorations = false;
            Some(self.decorations.values().map(wire_decoration).collect())
        } else {
            None
        };
        if patch.is_none() && decorations.is_none() {
            return None;
        }
        Some(MapItemData {
            map_id,
            scale: self.scale as i8,
            locked: self.locked,
            decorations,
            color_patch: patch,
        })
    }

    /// `MapItemSavedData.checkBanners`: drops the banner marker, and its icon,
    /// at `(x, z)` when `current` no longer reports the same banner colour there. Vanilla
    /// also compares the custom name; the port compares the colour only.
    pub fn check_banners(
        &mut self,
        x: i32,
        z: i32,
        mut current: impl FnMut(BlockPos) -> Option<&'static str>,
    ) {
        // Most columns are checked with no banner on the map: nothing to scan.
        if self.banner_markers.is_empty() {
            return;
        }
        let mut stale = Vec::new();
        for (key, banner) in &self.banner_markers {
            if banner.pos.x == x && banner.pos.z == z && current(banner.pos) != Some(banner.color.as_str()) {
                stale.push(key.clone());
            }
        }
        for key in stale {
            self.banner_markers.remove(&key);
            self.remove_decoration(&key);
            self.dirty = true;
        }
    }

    /// Replaces the map centre, clears stale colour bytes, marks the datum
    /// dirty for persistence, and forces every current holder to resend the
    /// full colour patch and decoration list with its column stripe reset.
    /// Used when an async explorer map moves from its provisional chest centre
    /// to the located structure centre.
    pub fn recenter_and_clear(&mut self, x_center: i32, z_center: i32) {
        self.x_center = x_center;
        self.z_center = z_center;
        self.colors.fill(0);
        self.dirty = true;
        for h in &mut self.holders {
            h.step = 0;
            h.tick = 0;
            h.dirty_data = true;
            h.min_dirty_x = 0;
            h.min_dirty_y = 0;
            h.max_dirty_x = MAP_SIZE - 1;
            h.max_dirty_y = MAP_SIZE - 1;
            h.dirty_decorations = true;
        }
    }

    /// `MapItemSavedData.setDecorationsDirty`: every viewer resends its icons.
    pub fn set_decorations_dirty(&mut self) {
        for h in &mut self.holders {
            h.dirty_decorations = true;
        }
    }

    /// `MapItemSavedData.addDecoration`. `game_time` is the level's
    /// game time when a level is at hand (`LevelAccessor level` in vanilla; only
    /// the nether rotation reads it), `None` on load.
    pub fn add_decoration(
        &mut self,
        ty: &'static MapDecorationType,
        key: &str,
        x_pos: f64,
        z_pos: f64,
        y_rot: f64,
        name: Option<String>,
        game_time: Option<i64>,
    ) {
        let scaling = (1i32 << self.scale) as f32;
        let x_delta = (x_pos - self.x_center as f64) as f32 / scaling;
        let y_delta = (z_pos - self.z_center as f64) as f32 / scaling;
        match self.decoration_location(ty, game_time, y_rot, x_delta, y_delta) {
            None => self.remove_decoration(key),
            Some((ty, x, y, rot)) => {
                let new = MapDecoration { ty, x, y, rot, name };
                let previous = self.decorations.insert(key.to_string(), new.clone());
                if previous.as_ref() != Some(&new) {
                    if previous.as_ref().is_some_and(|p| p.ty.track_count) {
                        self.tracked_decoration_count -= 1;
                    }
                    if ty.track_count {
                        self.tracked_decoration_count += 1;
                    }
                    self.set_decorations_dirty();
                }
            }
        }
    }

    /// `MapItemSavedData.removeDecoration`.
    pub fn remove_decoration(&mut self, key: &str) {
        if let Some(removed) = self.decorations.shift_remove(key) {
            if removed.ty.track_count {
                self.tracked_decoration_count -= 1;
            }
        }
        // `setDecorationsDirty()` runs even when nothing was removed.
        self.set_decorations_dirty();
    }

    /// `MapItemSavedData.removedFromFrame` (`MapItemSavedData`):
    /// the frame's decoration and its marker go, then the data is dirty.
    pub fn removed_from_frame(&mut self, pos: BlockPos, entity_id: i32) {
        self.remove_decoration(&frame_key(entity_id));
        self.frame_markers.remove(&frame_id(pos));
        self.mark_dirty();
    }

    /// `calculateDecorationLocationAndType`: where a decoration
    /// lands, or `None` when it is dropped (outside the map and not unlimited).
    fn decoration_location(
        &self,
        ty: &'static MapDecorationType,
        game_time: Option<i64>,
        y_rot: f64,
        x_delta: f32,
        y_delta: f32,
    ) -> Option<(&'static MapDecorationType, i8, i8, i8)> {
        let x = clamp_map_coordinate(x_delta);
        let y = clamp_map_coordinate(y_delta);
        if ty.name == decoration::PLAYER.name {
            // `playerDecorationTypeAndRotation`.
            if is_inside_map(x_delta, y_delta) {
                return Some((ty, x, y, self.calculate_rotation(game_time, y_rot)));
            }
            let outside = self.decoration_type_for_player_outside_map(x_delta, y_delta)?;
            // Off-map and off-limits player markers intentionally carry rotation 0 on the wire.
            return Some((outside, x, y, 0));
        }
        if !is_inside_map(x_delta, y_delta) && !self.unlimited_tracking {
            return None;
        }
        Some((ty, x, y, self.calculate_rotation(game_time, y_rot)))
    }

    /// `decorationTypeForPlayerOutsideMap`.
    fn decoration_type_for_player_outside_map(
        &self,
        x_delta: f32,
        y_delta: f32,
    ) -> Option<&'static MapDecorationType> {
        let within_limits = x_delta.abs() < 320.0 && y_delta.abs() < 320.0;
        if within_limits {
            Some(&decoration::PLAYER_OFF_MAP)
        } else if self.unlimited_tracking {
            Some(&decoration::PLAYER_OFF_LIMITS)
        } else {
            None
        }
    }

    /// `calculateRotation`: nether icons spin with game time,
    /// elsewhere the yaw maps onto 16 steps.
    fn calculate_rotation(&self, game_time: Option<i64>, y_rot: f64) -> i8 {
        match (self.dimension == NETHER, game_time) {
            (true, Some(t)) => {
                let s = (t / 10) as i32;
                let v = s
                    .wrapping_mul(s)
                    .wrapping_mul(34187121)
                    .wrapping_add(s.wrapping_mul(121));
                ((v >> 15) & 15) as i8
            }
            _ => {
                let adjusted = if y_rot < 0.0 { y_rot - 8.0 } else { y_rot + 8.0 };
                ((adjusted * 16.0 / 360.0) as i32 & 15) as i8
            }
        }
    }

    /// Marks the map as needing a write (`MapItemSavedData.setDirty`). The store
    /// calls this for a datum it has just created, so the first save writes it.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }
}

/// `isInsideMap`: the marker is within the 128-pixel frame.
fn is_inside_map(xd: f32, yd: f32) -> bool {
    let half = 63.0;
    xd >= -half && yd >= -half && xd <= half && yd <= half
}

/// `clampMapCoordinate`: half-pixel coordinates in `i8`.
fn clamp_map_coordinate(delta: f32) -> i8 {
    if delta <= -63.0 {
        -128
    } else if delta >= 63.0 {
        127
    } else {
        (delta * 2.0 + 0.5) as i32 as i8
    }
}

/// Reads a `listOf` codec field: a missing list is empty; any malformed
/// element fails the whole read, as a codec does.
fn list_of<T>(
    data: &Compound,
    key: &str,
    parse: impl Fn(&Compound) -> Option<T>,
) -> Option<Vec<T>> {
    let Some(list) = data.get_list(key) else {
        return Some(Vec::new());
    };
    list.iter()
        .map(|t| t.as_compound().and_then(&parse))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner(x: i32, y: i32, z: i32, color: &str, name: Option<&str>) -> Compound {
        let mut c = Compound::new();
        c.insert("pos", Tag::IntArray(vec![x, y, z]));
        c.insert("color", Tag::String(color.to_string()));
        if let Some(n) = name {
            c.insert("name", Tag::String(n.to_string()));
        }
        c
    }

    fn frame(x: i32, y: i32, z: i32, rotation: i32, entity: i32) -> Compound {
        let mut c = Compound::new();
        c.insert("pos", Tag::IntArray(vec![x, y, z]));
        c.insert("rotation", Tag::Int(rotation));
        c.insert("entity_id", Tag::Int(entity));
        c
    }

    fn saved(banners: Vec<Compound>, frames: Vec<Compound>) -> Compound {
        let mut data = Compound::new();
        data.insert("dimension", Tag::String("minecraft:overworld".into()));
        data.insert("xCenter", Tag::Int(0));
        data.insert("zCenter", Tag::Int(0));
        data.insert("colors", Tag::ByteArray(vec![0; COLOR_BYTES]));
        let mut b = List::new();
        for c in banners {
            b.push(Tag::Compound(c));
        }
        data.insert("banners", Tag::List(b));
        let mut f = List::new();
        for c in frames {
            f.push(Tag::Compound(c));
        }
        data.insert("frames", Tag::List(f));
        data
    }

    #[test]
    fn create_fresh_snaps_the_centre_to_the_scale_grid() {
        // `MapItemSavedData`: `areaX = floor((x + 64) / (128 << scale))`,
        // centre `= areaX * size + size/2 - 64`.
        let c = |x, z, s| {
            let m = MapItemSavedData::create_fresh(x, z, s, true, false, "minecraft:overworld");
            (m.x_center, m.z_center)
        };
        assert_eq!(c(2.5, -2.5, 0), (0, 0), "the player's block XZ is inside cell 0");
        assert_eq!(c(200.0, 201.0, 0), (256, 256));
        assert_eq!(c(200.0, 201.0, 1), (320, 320), "scale 1 cells are 256 wide");
        assert_eq!(c(-200.0, -200.0, 0), (-256, -256), "floor, not truncation");
    }

    #[test]
    fn scaled_and_locked_copy_the_vanilla_fields() {
        let mut m = MapItemSavedData::create_fresh(200.0, 201.0, 0, true, false, "minecraft:overworld");
        m.set_color(3, 4, 77);
        m.add_decoration(&decoration::TARGET_X, "+", 260.0, 260.0, 180.0, None, None);
        let l = m.locked();
        assert!(l.locked);
        assert_eq!(l.color(3, 4), 77, "locked keeps the colours");
        assert_eq!(l.decorations().count(), 1, "locked keeps the decorations");
        assert_eq!(l.scale, 0);

        let s = m.scaled();
        assert_eq!(s.scale, 1, "scaled zooms out one level");
        assert_eq!((s.x_center, s.z_center), (320, 320), "re-centred on the 256-wide grid");
        assert_eq!(s.color(3, 4), 0, "scaled is a fresh map: no colours");
        assert_eq!(s.decorations().count(), 0);
        let top = MapItemSavedData { scale: 4, ..m.clone() }.scaled();
        assert_eq!(top.scale, 4, "scale clamps at MAX_SCALE");
    }

    #[test]
    fn codec_round_trip_rebuilds_banner_and_frame_decorations() {
        let data = saved(
            vec![banner(10, 64, -5, "light_blue", Some("Base"))],
            vec![frame(3, 70, 3, 90, 42)],
        );
        let mut m = MapItemSavedData::from_nbt(&data).expect("valid compound");
        m.set_color(5, 6, 9);

        let decos: Vec<(String, &str)> = m
            .decorations()
            .map(|d| (d.name.clone().unwrap_or_default(), d.ty.name))
            .collect();
        assert_eq!(decos, vec![("Base".to_string(), "banner_light_blue"), (String::new(), "frame")]);
        assert!(m.is_tracked_count_over_limit(1), "banner and frame both track: count 2");
        assert!(!m.is_tracked_count_over_limit(2));

        // Writing and re-reading keeps the markers and the pixels.
        let again = MapItemSavedData::from_nbt(&m.to_nbt()).expect("round trip");
        assert_eq!(again.color(5, 6), 9);
        assert_eq!(again.banners().count(), 1);
        assert_eq!(again.frames().count(), 1);
        assert_eq!(again.decorations().count(), 2);
        assert_eq!(again.banners().next().unwrap().color, "light_blue");
    }

    #[test]
    fn lenient_fields_default_like_the_codec() {
        let mut data = saved(vec![banner(0, 0, 0, "chartreuse", None)], vec![]);
        data.insert("colors", Tag::ByteArray(vec![1; 10]));
        let m = MapItemSavedData::from_nbt(&data).expect("valid");
        assert_eq!(m.colors.len(), COLOR_BYTES, "a short colour array is ignored");
        assert_eq!(m.color(0, 0), 0);
        assert_eq!(m.banners().next().unwrap().color, "white", "unknown dye reads as white");
        assert!(m.tracking_position, "trackingPosition defaults to true");
        assert!(!m.unlimited_tracking && !m.locked);
        assert_eq!(m.scale, 0);

        let mut bad = Compound::new();
        bad.insert("dimension", Tag::String("minecraft:overworld".into()));
        assert!(MapItemSavedData::from_nbt(&bad).is_none(), "xCenter/zCenter/colors are required");
    }

    #[test]
    fn update_color_writes_and_reports_only_changes() {
        let mut m = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, false, "minecraft:overworld");
        assert!(!m.is_dirty());
        assert!(m.update_color(1, 2, 40), "first write changes the pixel");
        assert!(m.is_dirty(), "a colour change is a saved-data change");
        assert!(!m.update_color(1, 2, 40), "same value: nothing to send");
        assert_eq!(m.color(1, 2), 40);
    }

    #[test]
    fn decoration_placement_clamps_or_drops_like_vanilla() {
        let mut m = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, false, "minecraft:overworld");
        // A structure 40 blocks east is inside the 128-pixel frame.
        m.add_decoration(&decoration::WOODLAND_MANSION, "+", 40.0, 0.0, 0.0, None, None);
        let d = m.decorations().next().expect("inside: kept");
        assert_eq!((d.x, d.y), (80, 0), "x = 40*2 + 0.5, truncated; y = 0.5, truncated");
        // Outside the frame and not unlimited: dropped.
        m.add_decoration(&decoration::WOODLAND_MANSION, "+", 500.0, 0.0, 0.0, None, None);
        assert!(m.decorations().next().is_none(), "dropped, not clamped");

        // Unlimited tracking keeps far markers, clamped to the i8 extremes.
        let mut far = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, true, "minecraft:overworld");
        far.add_decoration(&decoration::RED_X, "x", 500.0, -500.0, 0.0, None, None);
        let d = far.decorations().next().unwrap();
        assert_eq!((d.x, d.y), (127, -128));
    }

    #[test]
    fn player_decorations_leave_the_frame_as_off_map_icons() {
        let mut m = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, false, "minecraft:overworld");
        m.add_decoration(&decoration::PLAYER, "p", 200.0, 0.0, 0.0, None, None);
        assert_eq!(m.decorations().next().unwrap().ty.name, "player_off_map");
        m.add_decoration(&decoration::PLAYER, "p", 900.0, 0.0, 0.0, None, None);
        assert!(m.decorations().next().is_none(), "beyond 320 blocks and not unlimited: dropped");
    }

    #[test]
    fn tracked_count_follows_insert_replace_and_remove() {
        let mut m = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, false, "minecraft:overworld");
        m.add_decoration(&decoration::RED_BANNER, "a", 0.0, 0.0, 0.0, None, None);
        assert!(m.is_tracked_count_over_limit(0), "one tracked decoration is over a limit of 0");
        assert!(!m.is_tracked_count_over_limit(1));
        m.add_decoration(&decoration::RED_BANNER, "a", 1.0, 0.0, 0.0, None, None);
        assert!(!m.is_tracked_count_over_limit(1), "replacing a key does not double-count");
        m.remove_decoration("a");
        assert!(!m.is_tracked_count_over_limit(0), "removal decrements");
    }

    #[test]
    fn recenter_and_clear_resets_colors_dirty_flags_and_holder_step() {
        let mut m = MapItemSavedData::create_fresh(0.0, 0.0, 1, true, true, "minecraft:overworld");
        m.set_color(10, 20, 42);
        let h = m.holding_player(7, "Alice");
        h.step = 9;
        let _ = m.update_for(7, 1);
        m.clear_dirty();
        assert!(!m.is_dirty());

        m.recenter_and_clear(1024, -512);
        assert_eq!((m.x_center, m.z_center), (1024, -512));
        assert_eq!(m.color(10, 20), 0, "stale terrain colors are cleared");
        assert!(m.is_dirty(), "recenter marks saved data dirty");
        assert_eq!(m.holding_player(7, "Alice").step, 0, "holder stripe step resets");

        let pkt = m.update_for(7, 1).expect("holder must receive full patch and decorations");
        let patch = pkt.color_patch.expect("color patch required");
        assert_eq!((patch.start_x, patch.start_y, patch.width, patch.height), (0, 0, 128, 128));
        assert!(pkt.decorations.is_some(), "decorations must be resent");
    }

    #[test]
    fn calculate_rotation_wraps_to_four_bits() {
        let m = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, true, "minecraft:overworld");
        for yaw in [-720.0, -370.0, -180.0, -10.0, 0.0, 179.0, 180.0, 359.0, 540.0, 1080.0] {
            let rot = m.calculate_rotation(None, yaw);
            assert!((0..16).contains(&rot), "yaw {yaw} produced out-of-range rot {rot}");
        }
        let mut off = MapItemSavedData::create_fresh(0.0, 0.0, 0, true, true, "minecraft:overworld");
        off.add_decoration(&decoration::PLAYER, "p", 500.0, 0.0, 180.0, None, None);
        let d = off.decorations().next().expect("unlimited tracking keeps off-limits player");
        assert_eq!(d.ty.name, "player_off_limits");
        assert_eq!(d.rot, 0, "off-limits player keeps wire rotation 0");
    }
}
