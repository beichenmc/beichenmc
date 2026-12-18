//! `MapItem.update` (`MapItem`) and
//! `MapItem.inventoryTick`: the per-tick colour sampling of the map a
//! player holds, and the send that ships its dirty rectangle
//! (`ServerPlayer.synchronizeSpecialItemUpdates`, `ServerPlayer`).
//!
//! Who ticks it, as in vanilla:
//! - `Inventory.tick` (`Inventory`) ticks the 36 main slots in index order;
//!   the selected hotbar slot gets `EquipmentSlot.MAINHAND`, the others `null`.
//! - `EntityEquipment.tick` (`EntityEquipment`, called from
//!   `LivingEntity.aiStep`, `LivingEntity`) ticks every equipped slot in
//!   `EquipmentSlot` order: offhand (`HAND`), then the armour slots.
//! - `MapItem.inventoryTick` runs `tickCarriedBy` for every map (`MapItem`),
//!   and `update` only for an unlocked map in a `HAND` slot.
//! - `ServerPlayer` sends every container map's pending update each tick, held or not
//!   (`ServerPlayer`).
//!
//! Per held map and tick the sampler reads one stripe of columns: `128 / 16 = 8` of
//! them on scale 0 (the `imgX & 15 == step & 15` rule), each covering `128 / radius`
//! rows. Each pixel reads `scale²` surface columns.
//!
//! Deviations from vanilla, all in the sampler:
//! - An unloaded chunk is skipped. Vanilla `level.getChunk` loads or generates it; a
//!   pixel there keeps its colour until the chunk loads.
//! - Banner validity compares the dye colour from the block name (vanilla also compares
//!   the custom name from the block entity).
//! - A fluid's legacy colour is water or lava only. Other fluids keep the block's colour.

use std::sync::LazyLock;

use beichen_world::state::World;
use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::{DataComponent, ItemStack};
use mc_protocol::packets::map_item::MapItemData;
use mc_world::Chunk;

use super::carried;
use super::data::{MapItemSavedData, MAP_SIZE};
use super::decoration;
use beichen_player::conn::ConnExt;
use beichen_player::Inventory;

/// `MapColor.NONE` (`MapColor`, id 0): air and anything that does not colour a map.
pub(super) const NONE: u8 = 0;
/// `MapColor.FIRE` (`MapColor`, id 4): the legacy colour of lava.
const FIRE: u8 = 4;
/// `MapColor.DIRT` (`MapColor`, id 10): the ceiling-dimension dirt patch.
const DIRT: u8 = 10;
/// `MapColor.STONE` (`MapColor`, id 11): bedrock (`Blocks.BEDROCK`), and the ceiling stone patch.
const STONE: u8 = 11;
/// `MapColor.WATER` (`MapColor`, id 12): the legacy colour of water.
const WATER: u8 = 12;
/// `MapColor.COLOR_ORANGE` (`MapColor`, id 15): the water outline of a biome preview.
pub(super) const COLOR_ORANGE: u8 = 15;
/// `MapColor.COLOR_BROWN` (`MapColor`, id 26): the shore of a biome preview.
pub(super) const COLOR_BROWN: u8 = 26;
/// `Heightmap.Types.WORLD_SURFACE` index in `mc_world::heightmap::HEIGHTMAP_KINDS`.
const WORLD_SURFACE: usize = 0;
/// `Direction.UP.ordinal()`, the bit `BlockState::is_face_sturdy` reads.
const UP: u8 = 1;
/// Flat inventory slots of the armour (head, chest, legs, feet) and the offhand, in the
/// `InventoryMenu` layout (`Inventory::armor`, `Inventory::offhand`).
pub(super) const HEAD_FLAT: usize = 5;
pub(super) const FEET_FLAT: usize = 8;
const OFFHAND_FLAT: usize = 45;

/// `MapColor.Brightness` (`MapColor`), with its packed-id ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Brightness {
    Low,
    Normal,
    High,
    Lowest,
}

impl Brightness {
    /// `MapColor.Brightness.id`: LOW 0, NORMAL 1, HIGH 2, LOWEST 3 (`MapColor`).
    fn id(self) -> u8 {
        match self {
            Brightness::Low => 0,
            Brightness::Normal => 1,
            Brightness::High => 2,
            Brightness::Lowest => 3,
        }
    }
}

/// `MapColor.getPackedId(brightness)` (`MapColor`): `id << 2 | brightness & 3`.
pub(super) fn packed(color: u8, brightness: Brightness) -> u8 {
    (color << 2) | brightness.id()
}

/// `colorCount`: a `LinkedHashMultiset` of map colours, in first-seen order
/// (`MapItem`). Fixed size (`scale²` samples of at most 256), so the
/// per-column loop never allocates.
struct Histogram {
    len: usize,
    entries: [(u8, u32); 256],
}

impl Histogram {
    fn new() -> Self {
        Histogram { len: 0, entries: [(0, 0); 256] }
    }

    fn clear(&mut self) {
        self.len = 0;
    }

    fn add(&mut self, color: u8, n: u32) {
        if let Some(e) = self.entries[..self.len].iter_mut().find(|e| e.0 == color) {
            e.1 += n;
        } else {
            self.entries[self.len] = (color, n);
            self.len += 1;
        }
    }

    /// `Iterables.getFirst(Multisets.copyHighestCountFirst(colorCount), NONE)`
    /// (`MapItem`): the colour with the greatest count, the first seen on a tie
    /// (`copyHighestCountFirst` is a stable sort).
    fn highest(&self) -> u8 {
        let mut best: Option<(u8, u32)> = None;
        for &(color, n) in &self.entries[..self.len] {
            if best.map_or(true, |(_, bn)| n > bn) {
                best = Some((color, n));
            }
        }
        best.map_or(NONE, |(c, _)| c)
    }
}

/// One sampled pixel column: the winning colour, the average surface height used for
/// shading, and the water depth.
struct Column {
    color: u8,
    avg_height: f64,
    water_depth: i32,
}

/// The `(water, lava)` fluid registry ids, looked up once.
static FLUID_IDS: LazyLock<(u16, u16)> = LazyLock::new(|| {
    let id = |name: &str| {
        mc_data::registry::protocol_id("minecraft:fluid", name).map(|v| v as u16).unwrap_or(u16::MAX)
    };
    (id("minecraft:water"), id("minecraft:lava"))
});

fn fluid_ids() -> (u16, u16) {
    *FLUID_IDS
}

/// Bit 7 of a [`SAMPLE_BY_STATE`] byte: the state holds a fluid (`BlockStatePhysics.has_fluid`).
const HAS_FLUID: u8 = 0x80;
/// The map colour id in a [`SAMPLE_BY_STATE`] byte (`MapColor.getId`, `0..=63`).
const COLOR_MASK: u8 = 0x7f;

/// One byte per block state, indexed by state id: the state's map colour id
/// (`BlockStatePhysics.map_color_id`, `BlockState.getMapColor(..).id`, `MapColor`) under
/// [`COLOR_MASK`], and [`HAS_FLUID`]. The column walk reads this table instead of the physics
/// rows, which are about 60 bytes each: the table is `BlockState::COUNT` bytes.
static SAMPLE_BY_STATE: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    (0..BlockState::count())
        .map(|id| {
            let phys = BlockState(id as u16).physics();
            assert!(phys.map_color_id <= COLOR_MASK, "map colour ids fit in seven bits");
            phys.map_color_id | if phys.has_fluid { HAS_FLUID } else { 0 }
        })
        .collect()
});

/// What one column reads: its loaded chunk, the world (the build height and the banner check),
/// and the per-state table of [`SAMPLE_BY_STATE`].
struct ColumnSource<'a> {
    world: &'a World,
    chunk: &'a Chunk,
    sample: &'a [u8],
}

/// The dye colour a banner block shows (`MapBanner.fromWorld` → `BannerBlockEntity.getBaseColor`).
/// `None` for anything that is not a banner block.
fn banner_color(name: &'static str) -> Option<&'static str> {
    let base = name.strip_prefix("minecraft:")?;
    let color = base.strip_suffix("_wall_banner").or_else(|| base.strip_suffix("_banner"))?;
    decoration::DYE_COLORS.iter().copied().find(|c| *c == color)
}

/// `MapItem.getCorrectStateForFluidBlock` (`MapItem`): a fluid that is not
/// supported from above shows as its legacy block (water or lava), otherwise the
/// block's own colour.
fn fluid_corrected_color(state: BlockState, block_color: u8) -> u8 {
    let (water, lava) = fluid_ids();
    let phys = state.physics();
    if !phys.has_fluid || state.is_face_sturdy(UP) {
        return block_color;
    }
    if phys.fluid_type == water {
        WATER
    } else if phys.fluid_type == lava {
        FIRE
    } else {
        block_color
    }
}

/// The per-column body of `MapItem.update` for one `(imgX, imgY)` pixel
/// (`MapItem`): the top surface and the water below it, the banner
/// check, and the average height. The caller resolves the column's loaded chunk
/// (`level.getChunk`, `MapItem`) and skips an unloaded one, the
/// `!chunk.isEmpty()` gate of `MapItem` (`LevelChunk.isEmpty` is always
/// `false`, `LevelChunk`, so only the load differs).
///
/// The walk reads blocks from that chunk, as vanilla's `chunk.getBlockState` does
/// (`MapItem`), and takes each block's colour from the dense table.
fn sample_column(
    src: &ColumnSource,
    data: &mut MapItemSavedData,
    area_min_x: i32,
    area_min_z: i32,
    scale: i32,
    ceiling: bool,
    hist: &mut Histogram,
) -> Column {
    hist.clear();
    let mut water_depth = 0i32;
    let mut avg_height = 0.0f64;
    if ceiling {
        // `ceilingNoise` (`MapItem`): int arithmetic wraps, as Java's does.
        let mut noise = area_min_x.wrapping_add(area_min_z.wrapping_mul(231871));
        noise = noise
            .wrapping_mul(noise)
            .wrapping_mul(31287121)
            .wrapping_add(noise.wrapping_mul(11));
        // `(ceilingNoise >> 20 & 1) == 0` → dirt, else stone (`MapItem`).
        if (noise >> 20) & 1 == 0 {
            hist.add(DIRT, 10);
        } else {
            hist.add(STONE, 100);
        }
        avg_height = 100.0;
    } else {
        let min_y = src.world.range.min_y;
        let samples = (scale * scale) as f64;
        for dx in 0..scale {
            for dz in 0..scale {
                let x = area_min_x + dx;
                let z = area_min_z + dz;
                // `chunk.getHeight(WORLD_SURFACE, x, z) + 1` (`MapItem`;
                // `ChunkAccess.getHeight` is `getFirstAvailable - 1`, `ChunkAccess`),
                // so this is `first_available`.
                let mut column_y =
                    src.chunk.heightmaps[WORLD_SURFACE].first_available((x & 15) as usize, (z & 15) as usize);
                let color = if column_y <= min_y {
                    // `columnY <= level.getMinY()` → `Blocks.BEDROCK` (`MapItem`):
                    // its map colour is STONE.
                    STONE
                } else {
                    // The `do … while` walk down to the first block with a map colour
                    // (`MapItem`).
                    let (s, sample) = loop {
                        column_y -= 1;
                        let s = src.chunk.get_block(BlockPos { x, y: column_y, z });
                        let sample = src.sample[s.0 as usize];
                        if (sample & COLOR_MASK) != NONE || column_y <= min_y {
                            break (s, sample);
                        }
                    };
                    let mut color = sample & COLOR_MASK;
                    if column_y > min_y && (sample & HAS_FLUID) != 0 {
                        // The water below the surface, down to the first solid block
                        // (`MapItem`).
                        let mut solid_y = column_y - 1;
                        loop {
                            let below = src.chunk.get_block(BlockPos { x, y: solid_y, z });
                            solid_y -= 1;
                            water_depth += 1;
                            if !(solid_y > min_y && (src.sample[below.0 as usize] & HAS_FLUID) != 0) {
                                break;
                            }
                        }
                        // `state = getCorrectStateForFluidBlock(…)` (`MapItem`).
                        color = fluid_corrected_color(s, color);
                    }
                    color
                };
                // `data.checkBanners(level, x, z)` (`MapItem`). Only a banner marker
                // at `(x, z)` reads the world, so the common column reads nothing here.
                data.check_banners(x, z, |p| banner_color(src.world.block_state(p).block().name()));
                // `averageAreaHeight += columnY / (scale * scale)` and
                // `colorCount.add(state.getMapColor(…))` (`MapItem`).
                avg_height += column_y as f64 / samples;
                hist.add(color, 1);
            }
        }
        // `waterDepth /= scale * scale` (`MapItem`).
        water_depth /= scale * scale;
    }
    Column { color: hist.highest(), avg_height, water_depth }
}

/// `MapItem.update` (`MapItem`) for one viewer: advance the viewer's stripe
/// (`holdingPlayer.step++`), then resample the stripe's pixels that fall inside
/// the player's radius, writing only the ones that changed.
fn sample_stripe(
    data: &mut MapItemSavedData,
    world: &World,
    px: f64,
    pz: f64,
    step: i32,
    ceiling: bool,
) {
    let scale = 1i32 << data.scale;
    let center_x = data.x_center;
    let center_z = data.z_center;
    // `Mth.floor(player.getX() - centerX) / scale + 64` (`MapItem`): floor, then
    // Java's truncating int division.
    let player_img_x = ((px - center_x as f64).floor() as i32) / scale + 64;
    let player_img_y = ((pz - center_z as f64).floor() as i32) / scale + 64;
    // `int radius = 128 / scale; if (hasCeiling) radius /= 2;` (`MapItem`).
    let mut radius = 128 / scale;
    if ceiling {
        radius /= 2;
    }
    // `foundConsecutiveChanges` (`MapItem`).
    let mut found = false;
    let mut hist = Histogram::new();
    // The chunk the last column read from, with its load result (`level.getChunk`,
    // `MapItem`). A column's chunk changes once per `16 / scale` rows, so the chunk
    // map is probed once per run of rows, not once per column.
    let mut loaded: Option<((i32, i32), Option<&Chunk>)> = None;
    let sample: &[u8] = &SAMPLE_BY_STATE;
    // `centerX / scale` and `centerZ / scale` (`MapItem`): the same for every
    // column, so computed once.
    let (cx, cz) = (center_x / scale, center_z / scale);
    // `for (imgX = playerImgX - radius + 1; imgX < playerImgX + radius; imgX++)`.
    for img_x in (player_img_x - radius + 1)..(player_img_x + radius) {
        // `if ((imgX & 15) == (holdingPlayer.step & 15) || foundConsecutiveChanges)`.
        if (img_x & 15) == (step & 15) || found {
            found = false;
            // `double previousAverageAreaHeight = 0.0;`.
            let mut prev_avg = 0.0f64;
            // `for (imgY = playerImgY - radius - 1; imgY < playerImgY + radius; imgY++)`.
            for img_y in (player_img_y - radius - 1)..(player_img_y + radius) {
                // `if (imgX >= 0 && imgY >= -1 && imgX < 128 && imgY < 128)`.
                if !(img_x >= 0 && img_y >= -1 && img_x < MAP_SIZE && img_y < MAP_SIZE) {
                    continue;
                }
                // `distanceToPlayerSqr` and `ditherBlack`.
                let dx = img_x - player_img_x;
                let dy = img_y - player_img_y;
                let dist_sqr = dx * dx + dy * dy;
                let dither_black = dist_sqr > (radius - 2) * (radius - 2);
                // `averagingAreaMinX/Z`.
                let area_min_x = (cx + img_x - 64) * scale;
                let area_min_z = (cz + img_y - 64) * scale;
                let chunk_at = (area_min_x >> 4, area_min_z >> 4);
                let chunk = match loaded {
                    Some((at, chunk)) if at == chunk_at => chunk,
                    _ => {
                        let chunk = world.chunk(ChunkPos::new(chunk_at.0, chunk_at.1)).map(|lc| &lc.chunk);
                        loaded = Some((chunk_at, chunk));
                        chunk
                    }
                };
                // The `!chunk.isEmpty()` gate (`MapItem`): an unloaded chunk is skipped
                // before `previousAverageAreaHeight` is set ( is inside that gate).
                let Some(chunk) = chunk else {
                    continue;
                };
                let src = ColumnSource { world, chunk, sample };
                let col = sample_column(&src, data, area_min_x, area_min_z, scale, ceiling, &mut hist);
                // `(imgX + imgY & 1)`: `+` binds tighter than `&` in Java.
                let parity = (img_x + img_y) & 1;
                // Water shades by depth (`MapItem`), other colours by the height
                // step.
                let brightness = if col.color == WATER {
                    let diff = col.water_depth as f64 * 0.1 + parity as f64 * 0.2;
                    if diff < 0.5 {
                        Brightness::High
                    } else if diff > 0.9 {
                        Brightness::Low
                    } else {
                        Brightness::Normal
                    }
                } else {
                    let diff = (col.avg_height - prev_avg) * 4.0 / (scale + 4) as f64
                        + (parity as f64 - 0.5) * 0.4;
                    if diff > 0.6 {
                        Brightness::High
                    } else if diff < -0.6 {
                        Brightness::Low
                    } else {
                        Brightness::Normal
                    }
                };
                // `previousAverageAreaHeight = averageAreaHeight;`.
                prev_avg = col.avg_height;
                // `if (imgY >= 0 && distanceToPlayerSqr < radius * radius && (!ditherBlack || parity != 0))
                //  foundConsecutiveChanges |= data.updateColor(imgX, imgY, color.getPackedId(brightness))`
                // (`MapItem`). `|=` on a `bool` never short-circuits in Java or Rust.
                if img_y >= 0
                    && dist_sqr < radius * radius
                    && (!dither_black || parity != 0)
                {
                    found |= data.update_color(img_x, img_y, packed(col.color, brightness));
                }
            }
        }
    }
}

/// `MapItem.update` for the map `map_id` that entity `eid` holds (`MapItem`):
/// the holder's level must be the map's dimension.
fn update(server: &mut beichen_state::ServerState, eid: i32, map_id: i32) {
    let (core, worlds, players, _) = server.state_split_mut();
    let Some(p) = players.players.get(&eid) else { return };
    let (li, px, pz) = (p.level.0 as usize, p.pos.x, p.pos.z);
    let name = p.identity.name.as_str();
    let level = &worlds.levels[li];
    let ceiling = level.spec.has_ceiling;
    let dir = &worlds.levels[0].world.dir;
    let Some(data) = core.maps.data_mut(dir, map_id) else { return };
    if !same_dimension(&data.dimension, &level.dimension) {
        return;
    }
    let step = {
        let h = data.holding_player(eid, name);
        h.step = h.step.wrapping_add(1);
        h.step
    };
    sample_stripe(data, &level.world, px, pz, step, ceiling);
}

/// `level.dimension() == data.dimension` (`MapItem`), without building the
/// identifier's string: the registry key is `namespace:path`.
pub(super) fn same_dimension(name: &str, id: &mc_protocol::Identifier) -> bool {
    name.split_once(':') == Some((id.namespace.as_str(), id.path.as_str()))
}

/// `MapItem.inventoryTick` (`MapItem`) for the map in flat slot `flat`:
/// `tickCarriedBy` for every map, then `update` for an unlocked map in a
/// `HAND` slot. `hand` is true for the selected hotbar slot
/// (`EquipmentSlot.MAINHAND`) and for the offhand.
fn inventory_tick(server: &mut beichen_state::ServerState, eid: i32, flat: usize, hand: bool) {
    let Some(p) = server.players().players.get(&eid) else { return };
    let Some(map_id) = map_id_at(&p.inventory, flat) else { return };
    carried::tick_carried_by(server, eid, map_id);
    let locked = {
        let (core, worlds, _, _) = server.state_split_mut();
        let dir = &worlds.levels[0].world.dir;
        match core.maps.data_mut(dir, map_id) {
            Some(data) => data.locked,
            None => return,
        }
    };
    if !locked && hand {
        update(server, eid, map_id);
    }
}

/// Whether `name` is a filled/explorer map item (MC 26.3: `minecraft:filled_map`
/// plus the 16 dedicated explorer/treasure map items such as
/// `minecraft:buried_treasure_map`, `minecraft:ocean_monument_map`,
/// `minecraft:woodland_mansion_map`, etc.; excludes empty `minecraft:map`).
#[inline]
pub(crate) fn is_map_item(name: &str) -> bool {
    name == "minecraft:filled_map" || (name != "minecraft:map" && name.ends_with("_map"))
}

/// O(1) per-`Item.0` LUT for [`is_map_item`] (filled/explorer maps).
static MAP_ITEM_LUT: LazyLock<Box<[bool]>> = LazyLock::new(|| {
    (0..mc_data::item::Item::count())
        .map(|id| is_map_item(mc_data::item::Item(id as u16).name()))
        .collect::<Vec<_>>()
        .into_boxed_slice()
});

#[inline]
fn is_map_item_fast(item: mc_data::item::Item) -> bool {
    MAP_ITEM_LUT.get(item.0 as usize).copied().unwrap_or(false)
}

/// The map id in an inventory slot, when the slot holds a filled/explorer map
/// with a `map_id` component (`MapItem.getSavedData(ItemStack, Level)`, `MapItem`).
pub(super) fn map_id_at(inv: &Inventory, flat: usize) -> Option<i32> {
    let stack = inv.slots.get(flat)?.0.as_ref()?;
    if !is_map_item_fast(stack.item) {
        return None;
    }
    match stack.patch.get(mc_data::components::MAP_ID)? {
        DataComponent::MapId(id) => Some(*id),
        _ => None,
    }
}

/// The stacks `Inventory` iterates (`Inventory.contains`, `Inventory`): the 36
/// main slots and the equipped armour and offhand. The crafting grid is not part of it.
pub(super) fn inventory_stacks(inv: &Inventory) -> impl Iterator<Item = &ItemStack> {
    (0..36)
        .map(Inventory::items_slot)
        .chain(HEAD_FLAT..=FEET_FLAT)
        .chain(std::iter::once(OFFHAND_FLAT))
        .filter_map(move |flat| inv.slots.get(flat)?.0.as_ref())
}

/// Every container slot a map can sit in, in `ServerPlayer` order (`ServerPlayer`):
/// the 36 main slots, then feet, legs, chest, head (`Inventory.EQUIPMENT_SLOT_MAPPING`
/// 36..39) and the offhand (40).
fn container_slots() -> impl Iterator<Item = usize> {
    (0..36)
        .map(Inventory::items_slot)
        .chain([8, 7, 6, 5, OFFHAND_FLAT])
}

/// `ServerPlayer.synchronizeSpecialItemUpdates` (`ServerPlayer`) for one map:
/// build the viewer's pending update and send it, if there is one.
fn send_update(server: &mut beichen_state::ServerState, eid: i32, map_id: i32) {
    let (core, worlds, players, _) = server.state_split_mut();
    let dir = &worlds.levels[0].world.dir;
    let Some(data) = core.maps.data_mut(dir, map_id) else { return };
    let Some(packet) = data.update_for(eid, map_id) else { return };
    if let Some(p) = players.players.get(&eid) {
        p.conn.send(MapItemData::ID, &packet);
    }
}

/// The per-tick map work of one player, in vanilla order: the main inventory
/// (`Inventory.tick`), the equipped slots (`EntityEquipment.tick`), then every container
/// map's pending update (`ServerPlayer.synchronizeSpecialItemUpdates`,
/// `ServerPlayer`).
pub fn tick_player(server: &mut beichen_state::ServerState, eid: i32) {
    // O(1) atomic check: drain completed off-thread explorer/treasure map jobs
    // before syncing maps to players so newly finished maps deliver immediately.
    super::explorer::drain_completed(server);
    // Fast single-pass scan over the 41 container slots: 0 HashMap lookups and
    // 0 allocations when the player holds no filled/explorer maps (99%+ of ticks).
    let (selected, has_any_map) = {
        let Some(p) = server.players().players.get(&eid) else { return };
        let lut = &*MAP_ITEM_LUT;
        let slots = &p.inventory.slots;
        let has_any = (0..36)
            .map(Inventory::items_slot)
            .chain([OFFHAND_FLAT, 8, 7, 6, 5])
            .any(|flat| {
                slots
                    .get(flat)
                    .and_then(|s| s.0.as_ref())
                    .is_some_and(|st| lut.get(st.item.0 as usize).copied().unwrap_or(false))
            });
        (p.inventory.selected as usize, has_any)
    };
    if !has_any_map {
        return;
    }
    // `Inventory.tick` (`Inventory`): `i == this.selected ? MAINHAND : null`.
    for i in 0..36 {
        inventory_tick(server, eid, Inventory::items_slot(i), i == selected);
    }
    // `EntityEquipment.tick` (`EntityEquipment`) in `EquipmentSlot` order
    // (`EnumMap`): OFFHAND (`HAND`), FEET, LEGS, CHEST, HEAD.
    inventory_tick(server, eid, OFFHAND_FLAT, true);
    for flat in [8, 7, 6, 5] {
        inventory_tick(server, eid, flat, false);
    }
    for flat in container_slots() {
        send_pending(server, eid, flat);
    }
}

/// `synchronizeSpecialItemUpdates` for the map in flat slot `flat`, if any.
fn send_pending(server: &mut beichen_state::ServerState, eid: i32, flat: usize) {
    let Some(p) = server.players().players.get(&eid) else { return };
    if let Some(id) = map_id_at(&p.inventory, flat) {
        send_update(server, eid, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_id_is_colour_shifted_with_brightness_low_bits() {
        // `MapColor.getPackedId`: `id << 2 | brightness.id`.
        assert_eq!(packed(WATER, Brightness::Low), 48);
        assert_eq!(packed(STONE, Brightness::Normal), 45);
        assert_eq!(packed(10, Brightness::High), 42);
        assert_eq!(packed(COLOR_BROWN, Brightness::Lowest), 107, "LOWEST is id 3");
    }

    #[test]
    fn histogram_takes_the_first_seen_colour_on_a_tie() {
        let mut h = Histogram::new();
        h.add(7, 3);
        h.add(9, 3);
        assert_eq!(h.highest(), 7, "tie: first seen wins (stable copyHighestCountFirst)");
        h.add(9, 1);
        assert_eq!(h.highest(), 9, "a larger count wins");
        h.clear();
        assert_eq!(h.highest(), NONE, "empty: NONE");
    }

    #[test]
    fn dedicated_explorer_maps_are_map_items() {
        for name in [
            "minecraft:filled_map",
            "minecraft:ocean_monument_map",
            "minecraft:woodland_mansion_map",
            "minecraft:buried_trial_chambers_map",
            "minecraft:jungle_pyramid_map",
            "minecraft:swamp_hut_map",
            "minecraft:desert_village_map",
            "minecraft:plains_village_map",
            "minecraft:savanna_village_map",
            "minecraft:snowy_village_map",
            "minecraft:taiga_village_map",
            "minecraft:buried_treasure_map",
            "minecraft:buried_ancient_city_map",
            "minecraft:buried_mineshaft_map",
            "minecraft:desert_pyramid_map",
            "minecraft:abandoned_camp_map",
            "minecraft:warm_ocean_ruins_map",
        ] {
            assert!(is_map_item(name), "{name} must be a map item");
        }
        assert!(!is_map_item("minecraft:map"), "the empty map creates a filled map instead");
        assert!(!is_map_item("minecraft:paper"));
    }

    #[test]
    fn banner_blocks_map_to_their_dye_colour() {
        assert_eq!(banner_color("minecraft:light_blue_banner"), Some("light_blue"));
        assert_eq!(banner_color("minecraft:red_wall_banner"), Some("red"));
        assert_eq!(banner_color("minecraft:stone"), None);
        assert_eq!(banner_color("minecraft:chartreuse_banner"), None);
    }

    #[test]
    fn dimension_match_splits_the_registry_key() {
        let id = mc_protocol::Identifier {
            namespace: "minecraft".into(),
            path: "overworld".into(),
        };
        assert!(same_dimension("minecraft:overworld", &id));
        assert!(!same_dimension("minecraft:the_nether", &id));
        assert!(!same_dimension("overworld", &id), "a key without a namespace never matches");
    }
}
