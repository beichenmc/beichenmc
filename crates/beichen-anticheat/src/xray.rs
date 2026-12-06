//! Zero-copy inline Anti-Xray section obfuscator and UHC ore-tunnel behavioral scorer.
//!
//! - [`OreTable`]: precomputed `O(1)` lookup table indexed by `BlockState.0` for hidden ores,
//!   replacement host rock (`stone` / `deepslate` / `netherrack`), and transparency.
//! - [`obfuscate_section_in_place`] & [`write_obfuscated_section_network`]: skips sections with
//!   no hidden ores in `O(palette)` via `Section::maybe_has` (zero copies, zero allocations), and
//!   for ore-bearing sections hides only unexposed ores whose 6 neighbors are all solid/occluding.
//! - [`TunnelScorer`]: tracks mining heading turns and hidden-ore hits to catch X-ray tunneling.

use std::collections::VecDeque;

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_world::container::{ContainerKind, PalettedContainer};
use mc_world::section::{SECTION_SIZE, Section};

use crate::config::XrayConfig;
use crate::{CheckKind, Finding};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum HostKind {
    Stone = 1,
    Deepslate = 2,
    Netherrack = 3,
}

/// Precomputed O(1) lookup table for Anti-Xray obfuscation and tunnel scoring.
#[derive(Clone, Debug)]
pub struct OreTable {
    /// Indexed by `BlockState.0`: `0` = not a hidden ore, `1..=3` = [`HostKind`].
    hidden: Vec<u8>,
    /// Indexed by `BlockState.0`: `true` if block lets player see adjacent faces (air, fluids, glass, slabs...).
    transparent: Vec<bool>,
    pub stone: BlockState,
    pub deepslate: BlockState,
    pub netherrack: BlockState,
}

impl OreTable {
    /// Build lookup tables from [`XrayConfig`]. Allocate once at startup / config reload.
    pub fn from_config(cfg: &XrayConfig) -> Self {
        let count = BlockState::count();
        let mut hidden = vec![0u8; count];
        let mut transparent = vec![false; count];

        for (id, slot) in transparent.iter_mut().enumerate() {
            let st = BlockState(id as u16);
            let phys = st.physics();
            // A neighbor exposes an ore face if it is not a full opaque occluding block.
            *slot = phys.is_air || !phys.solid_render || !phys.can_occlude;
        }

        for name in &cfg.hidden_ores {
            if let Some(block) = Block::from_name(name) {
                let host = if name.contains("deepslate_") {
                    HostKind::Deepslate
                } else if name.contains("ancient_debris") || name.contains("nether_") {
                    HostKind::Netherrack
                } else {
                    HostKind::Stone
                };
                for state_id in block.states() {
                    if (state_id as usize) < count {
                        hidden[state_id as usize] = host as u8;
                    }
                }
            }
        }

        let stone = Block::from_name("minecraft:stone")
            .map(Block::default_state)
            .unwrap_or(BlockState::AIR);
        let deepslate = Block::from_name("minecraft:deepslate")
            .map(Block::default_state)
            .unwrap_or(stone);
        let netherrack = Block::from_name("minecraft:netherrack")
            .map(Block::default_state)
            .unwrap_or(stone);

        Self {
            hidden,
            transparent,
            stone,
            deepslate,
            netherrack,
        }
    }

    #[inline]
    pub fn is_hidden_id(&self, state_id: u16) -> bool {
        self.hidden.get(state_id as usize).copied().unwrap_or(0) != 0
    }

    #[inline]
    pub fn is_transparent(&self, state: BlockState) -> bool {
        self.transparent.get(state.0 as usize).copied().unwrap_or(true)
    }

    #[inline]
    pub fn replacement_for(&self, state: BlockState) -> Option<BlockState> {
        match self.hidden.get(state.0 as usize).copied().unwrap_or(0) {
            1 => Some(self.stone),
            2 => Some(self.deepslate),
            3 => Some(self.netherrack),
            _ => None,
        }
    }
}

/// Optional borrowed references to the 6 adjacent 16x16x16 chunk sections for border face checks.
#[derive(Clone, Copy, Default)]
pub struct SectionNeighbors<'a> {
    pub neg_x: Option<&'a Section>,
    pub pos_x: Option<&'a Section>,
    pub neg_y: Option<&'a Section>,
    pub pos_y: Option<&'a Section>,
    pub neg_z: Option<&'a Section>,
    pub pos_z: Option<&'a Section>,
}

/// Obfuscate unexposed hidden ores in `section` in place. Returns the number of hidden blocks replaced.
///
/// Fast path: if `section.maybe_has(...)` reports zero hidden ores in the palette, returns `0`
/// immediately without unpacking or scanning blocks.
pub fn obfuscate_section_in_place(
    section: &mut Section,
    neighbors: SectionNeighbors<'_>,
    table: &OreTable,
) -> usize {
    if section.has_only_air() || !section.maybe_has(|id| table.is_hidden_id(id)) {
        return 0;
    }

    let mut replaced = 0usize;
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                let st = section.get_block(x, y, z);
                if let Some(mask) = table.replacement_for(st)
                    && !is_face_exposed(section, neighbors, table, x, y, z)
                {
                    section.set_block(x, y, z, mask);
                    replaced += 1;
                }
            }
        }
    }
    replaced
}

/// Zero-copy network encoder for `LevelChunkSection` with inline Anti-Xray obfuscation.
///
/// - If the section palette contains no hidden ores, delegates straight to `section.write_network(out)`
///   with **zero** extra copies or allocations.
/// - Otherwise builds a stack `[u16; 4096]` YZX buffer, masks unexposed ores, packs a temporary
///   `PalettedContainer`, and writes the exact wire bytes without mutating the authoritative `Section`.
pub fn write_obfuscated_section_network(
    section: &Section,
    neighbors: SectionNeighbors<'_>,
    table: &OreTable,
    out: &mut Vec<u8>,
) -> usize {
    if section.has_only_air() || !section.maybe_has(|id| table.is_hidden_id(id)) {
        section.write_network(out);
        return 0;
    }

    let mut yzx = [0u16; SECTION_SIZE];
    let mut non_empty = 0u16;
    let mut fluid_count = 0u16;
    let mut replaced = 0usize;

    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                let mut st = section.get_block(x, y, z);
                if let Some(mask) = table.replacement_for(st)
                    && !is_face_exposed(section, neighbors, table, x, y, z)
                {
                    st = mask;
                    replaced += 1;
                }
                let idx = (y << 8) | (z << 4) | x;
                yzx[idx] = st.0;
                if !st.is_air() {
                    non_empty += 1;
                    if st.physics().has_fluid {
                        fluid_count += 1;
                    }
                }
            }
        }
    }

    if replaced == 0 {
        section.write_network(out);
        return 0;
    }

    let masked_states = PalettedContainer::from_yzx_slice(ContainerKind::Blocks, BlockState::AIR.0, &yzx);
    out.extend_from_slice(&non_empty.to_be_bytes());
    out.extend_from_slice(&fluid_count.to_be_bytes());
    masked_states.write_network(out, |v| v as i32);
    section.biomes.write_network(out, |v| v as i32);
    replaced
}

/// Fast check on a raw `[BlockState; 4096]` YZX section buffer without touching a `PalettedContainer`.
pub fn obfuscate_yzx_slice(
    yzx: &mut [u16; SECTION_SIZE],
    table: &OreTable,
) -> usize {
    let mut replaced = 0usize;
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                let idx = (y << 8) | (z << 4) | x;
                let st = BlockState(yzx[idx]);
                if let Some(mask) = table.replacement_for(st) {
                    // Boundary cells remain untouched without neighbor slices.
                    if x == 0 || x == 15 || y == 0 || y == 15 || z == 0 || z == 15 {
                        continue;
                    }
                    let exposed = table.is_transparent(BlockState(yzx[idx - 1]))
                        || table.is_transparent(BlockState(yzx[idx + 1]))
                        || table.is_transparent(BlockState(yzx[idx - 16]))
                        || table.is_transparent(BlockState(yzx[idx + 16]))
                        || table.is_transparent(BlockState(yzx[idx - 256]))
                        || table.is_transparent(BlockState(yzx[idx + 256]));
                    if !exposed {
                        yzx[idx] = mask.0;
                        replaced += 1;
                    }
                }
            }
        }
    }
    replaced
}

#[inline]
fn is_face_exposed(
    section: &Section,
    neighbors: SectionNeighbors<'_>,
    table: &OreTable,
    x: usize,
    y: usize,
    z: usize,
) -> bool {
    let check = |sec: Option<&Section>, sx: usize, sy: usize, sz: usize| -> bool {
        match sec {
            // Missing neighbor (unloaded chunk edge / world border) stays conservative: treat as exposed.
            None => true,
            Some(s) => table.is_transparent(s.get_block(sx, sy, sz)),
        }
    };

    (if x > 0 { table.is_transparent(section.get_block(x - 1, y, z)) } else { check(neighbors.neg_x, 15, y, z) })
        || (if x < 15 { table.is_transparent(section.get_block(x + 1, y, z)) } else { check(neighbors.pos_x, 0, y, z) })
        || (if y > 0 { table.is_transparent(section.get_block(x, y - 1, z)) } else { check(neighbors.neg_y, x, 15, z) })
        || (if y < 15 { table.is_transparent(section.get_block(x, y + 1, z)) } else { check(neighbors.pos_y, x, 0, z) })
        || (if z > 0 { table.is_transparent(section.get_block(x, y, z - 1)) } else { check(neighbors.neg_z, x, y, 15) })
        || (if z < 15 { table.is_transparent(section.get_block(x, y, z + 1)) } else { check(neighbors.pos_z, x, y, 0) })
}

// ---- Behavioral UHC Ore-Tunnel Scorer ----

#[derive(Clone, Copy, Debug)]
struct MinedSample {
    pos: BlockPos,
    is_hidden_ore: bool,
    was_exposed: bool,
    direct_turn: bool,
}

/// Lightweight per-player behavioral UHC ore-tunnel scorer.
///
/// Flags players who repeatedly turn mid-tunnel and dig straight into unexposed valuable ores
/// (`direct_ratio >= cfg.tunnel_direct_ratio` or extreme hidden-ore-per-block density).
#[derive(Clone, Debug)]
pub struct TunnelScorer {
    history: VecDeque<MinedSample>,
    last_pos: Option<BlockPos>,
    last_dir: Option<[f64; 3]>,
    last_turn_pos: Option<BlockPos>,
    last_turn_dir: Option<[f64; 3]>,
}

impl Default for TunnelScorer {
    fn default() -> Self {
        Self::new()
    }
}

impl TunnelScorer {
    pub fn new() -> Self {
        Self {
            history: VecDeque::with_capacity(64),
            last_pos: None,
            last_dir: None,
            last_turn_pos: None,
            last_turn_dir: None,
        }
    }

    /// Record one broken block. `was_exposed` should be `true` if the block touched air/fluid
    /// before being mined (e.g. cave wall ores), `false` for buried underground ores.
    pub fn record_break(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        was_exposed: bool,
        table: &OreTable,
        cfg: &XrayConfig,
    ) -> Option<Finding> {
        let is_hidden_ore = table.is_hidden_id(state.0);

        if let Some(prev) = self.last_pos {
            let dx = (pos.x - prev.x) as f64;
            let dy = (pos.y - prev.y) as f64;
            let dz = (pos.z - prev.z) as f64;
            let len = (dx * dx + dy * dy + dz * dz).sqrt();
            if (0.5..=6.0).contains(&len) {
                let dir = [dx / len, dy / len, dz / len];
                if let Some(pdir) = self.last_dir {
                    let dot = dir[0] * pdir[0] + dir[1] * pdir[1] + dir[2] * pdir[2];
                    // Heading change > ~25 deg marks a new branch/turn.
                    if dot < 0.90 {
                        self.last_turn_pos = Some(prev);
                        self.last_turn_dir = Some(dir);
                    }
                }
                self.last_dir = Some(dir);
            }
        }
        self.last_pos = Some(pos);

        let mut direct_turn = false;
        if is_hidden_ore
            && !was_exposed
            && let (Some(tp), Some(td)) = (self.last_turn_pos, self.last_turn_dir)
        {
                let vx = (pos.x - tp.x) as f64;
                let vy = (pos.y - tp.y) as f64;
                let vz = (pos.z - tp.z) as f64;
                let dist = (vx * vx + vy * vy + vz * vz).sqrt();
                if dist >= cfg.tunnel_min_turn_dist {
                    let cos_ang = ((vx * td[0] + vy * td[1] + vz * td[2]) / dist).clamp(-1.0, 1.0);
                    let ang_deg = cos_ang.acos().to_degrees();
                    if ang_deg <= cfg.tunnel_direct_angle_deg {
                        direct_turn = true;
                    }
                }
        }

        let cap = cfg.tunnel_window.max(12);
        if self.history.len() >= cap {
            self.history.pop_front();
        }
        self.history.push_back(MinedSample {
            pos,
            is_hidden_ore,
            was_exposed,
            direct_turn,
        });

        if !is_hidden_ore || was_exposed {
            return None;
        }

        // Only count distinct ore veins (ignore adjacent blocks of the same vein within 2 blocks).
        let mut hidden_veins = 0u32;
        let mut direct_veins = 0u32;
        let mut last_ore: Option<BlockPos> = None;

        for s in &self.history {
            if s.is_hidden_ore && !s.was_exposed {
                let same_vein = last_ore.is_some_and(|lo| {
                    (s.pos.x - lo.x).abs() <= 2
                        && (s.pos.y - lo.y).abs() <= 2
                        && (s.pos.z - lo.z).abs() <= 2
                });
                if !same_vein {
                    hidden_veins += 1;
                    if s.direct_turn {
                        direct_veins += 1;
                    }
                    last_ore = Some(s.pos);
                }
            }
        }

        if hidden_veins < cfg.tunnel_min_hits {
            return None;
        }

        let direct_ratio = direct_veins as f64 / hidden_veins as f64;
        let hits_per_block = hidden_veins as f64 / self.history.len() as f64;

        if direct_ratio >= cfg.tunnel_direct_ratio || (hits_per_block >= cfg.tunnel_hits_per_block * 2.0 && direct_ratio >= 0.5) {
            return Some(Finding {
                check: CheckKind::XrayTunnel,
                severity: ((direct_ratio / cfg.tunnel_direct_ratio) * 2.0).clamp(1.0, 10.0),
                expected: cfg.tunnel_hits_per_block,
                actual: hits_per_block,
                note: "unnatural branch-turn to buried ore angular efficiency",
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::state_from_name_and_props;

    fn solid_stone_section() -> Section {
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let states = PalettedContainer::new(ContainerKind::Blocks, stone.0);
        let biomes = PalettedContainer::new(ContainerKind::Biomes, mc_world::biome_plains());
        Section::new(states, biomes)
    }

    #[test]
    fn buried_vs_exposed_diamond_anti_xray() {
        let cfg = XrayConfig::default();
        let table = OreTable::from_config(&cfg);
        let diamond = state_from_name_and_props("minecraft:diamond_ore", &[]).unwrap();
        let deepslate_diamond = state_from_name_and_props("minecraft:deepslate_diamond_ore", &[]).unwrap();
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let deepslate = state_from_name_and_props("minecraft:deepslate", &[]).unwrap();

        let mut sec = solid_stone_section();
        let neighbor = solid_stone_section();
        let neighbors = SectionNeighbors {
            neg_x: Some(&neighbor),
            pos_x: Some(&neighbor),
            neg_y: Some(&neighbor),
            pos_y: Some(&neighbor),
            neg_z: Some(&neighbor),
            pos_z: Some(&neighbor),
        };

        // Buried diamond at (5,5,5) and buried deepslate diamond at (8,8,8)
        sec.set_block(5, 5, 5, diamond);
        sec.set_block(8, 8, 8, deepslate_diamond);

        // Exposed diamond at (2,5,5) next to air at (1,5,5) (far from buried (5,5,5))
        sec.set_block(2, 5, 5, diamond);
        sec.set_block(1, 5, 5, BlockState::AIR);

        // Wire check does not mutate authoritative section.
        let mut wire = Vec::new();
        let masked_wire = write_obfuscated_section_network(&sec, neighbors, &table, &mut wire);
        assert_eq!(masked_wire, 2);
        assert_eq!(sec.get_block(5, 5, 5), diamond);
        assert!(!wire.is_empty());

        // In-place check replaces the 2 buried ores with stone/deepslate and preserves the exposed ore.
        let replaced = obfuscate_section_in_place(&mut sec, neighbors, &table);
        assert_eq!(replaced, 2);
        assert_eq!(sec.get_block(5, 5, 5), stone);
        assert_eq!(sec.get_block(8, 8, 8), deepslate);
        assert_eq!(sec.get_block(2, 5, 5), diamond);

        // Nether ores mask behind netherrack; raw YZX slice pass masks buried debris.
        let netherrack = state_from_name_and_props("minecraft:netherrack", &[]).unwrap();
        let debris = state_from_name_and_props("minecraft:ancient_debris", &[]).unwrap();
        let mut yzx = [netherrack.0; SECTION_SIZE];
        yzx[(4 << 8) | (4 << 4) | 4] = debris.0;
        assert_eq!(obfuscate_yzx_slice(&mut yzx, &table), 1);
        assert_eq!(yzx[(4 << 8) | (4 << 4) | 4], netherrack.0);
    }

    #[test]
    fn tunnel_scorer_allows_straight_strip_mine_and_flags_xray_turns() {
        let cfg = XrayConfig::default();
        let table = OreTable::from_config(&cfg);
        let stone = state_from_name_and_props("minecraft:stone", &[]).unwrap();
        let diamond = state_from_name_and_props("minecraft:diamond_ore", &[]).unwrap();

        // Legit straight 1x2 strip mine along +X encountering 3 incidental ores (no turn toward ore).
        let mut legit = TunnelScorer::new();
        for x in 0..40 {
            let st = if x == 10 || x == 25 || x == 38 { diamond } else { stone };
            assert!(legit.record_break(BlockPos::new(x, 11, 0), st, false, &table, &cfg).is_none());
        }

        // X-ray miner: turns sharply 3 separate times and tunnels 6 blocks straight into buried diamond.
        let mut xray = TunnelScorer::new();
        let mut flagged = false;
        // Turn 1: head +X, turn +Z toward (5, 11, 6)
        for x in 0..=5 {
            xray.record_break(BlockPos::new(x, 11, 0), stone, false, &table, &cfg);
        }
        for z in 1..=6 {
            let st = if z == 6 { diamond } else { stone };
            if let Some(f) = xray.record_break(BlockPos::new(5, 11, z), st, false, &table, &cfg) {
                assert_eq!(f.check, CheckKind::XrayTunnel);
                flagged = true;
            }
        }
        // Turn 2: turn +X toward (12, 11, 6)
        for x in 6..=12 {
            let st = if x == 12 { diamond } else { stone };
            if let Some(f) = xray.record_break(BlockPos::new(x, 11, 6), st, false, &table, &cfg) {
                assert_eq!(f.check, CheckKind::XrayTunnel);
                flagged = true;
            }
        }
        // Turn 3: turn -Z toward (12, 11, 0)
        for z in (0..=5).rev() {
            let st = if z == 0 { diamond } else { stone };
            if let Some(f) = xray.record_break(BlockPos::new(12, 11, z), st, false, &table, &cfg) {
                assert_eq!(f.check, CheckKind::XrayTunnel);
                flagged = true;
            }
        }
        assert!(flagged, "X-ray branch-turn tunneling not detected");
    }
}
