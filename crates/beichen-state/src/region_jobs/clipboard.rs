//! The clipboard: a copied volume in Sponge cell order, its offset from the
//! copy origin, and its block entities.
//!
//! Paste maps cell `c` to `base + offset + c`, where `base` is the pasting
//! player's block and `offset = region.min - origin`. That is the same
//! convention as Sponge's `Offset` field.
//!
//! Rotation turns the whole volume about the Y axis through the origin. The
//! cell vectors (`offset + c`) are rotated, and the block states follow:
//! horizontal `facing`, `axis`, the 16-step `rotation` of signs/banners/skulls,
//! the four horizontal connection flags (walls, fences, panes, redstone wire)
//! and rail `shape`. Other properties are kept as they are.

use mc_data::block::{BlockState, state_count};
use mc_data::math::BlockPos;
use mc_nbt::Compound;

/// Horizontal directions in clockwise order (`Rotation.CLOCKWISE_90`).
const HORIZONTAL: [&str; 4] = ["north", "east", "south", "west"];

/// Canonical palette key: `minecraft:name[k=v,...]` with every property in
/// declaration order (the Sponge palette form the schematic guest writes).
pub fn state_key(state: BlockState) -> String {
    let name = state.block().name();
    let props = state.properties();
    if props.is_empty() {
        return name.to_string();
    }
    let body: Vec<String> = props.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{name}[{}]", body.join(","))
}

/// One block entity in the clipboard. `pos` is relative to the minimum
/// corner. `tag` holds `id` plus the entity's own data, without x/y/z.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipBe {
    pub pos: BlockPos,
    pub tag: Compound,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Clipboard {
    pub w: i32,
    pub h: i32,
    pub l: i32,
    /// Cell `(x, y, z)` at `x + z*w + y*w*l`.
    pub blocks: Vec<BlockState>,
    /// Vector from the copy origin to cell `(0, 0, 0)`.
    pub offset: BlockPos,
    pub be: Vec<ClipBe>,
}

impl Clipboard {
    pub fn volume(&self) -> u64 {
        // Saturating multiplication (audit BMC-09a): a wrapped small volume
        // slid under the `max_blocks` cap. Positive extents are validated at
        // intake, so a saturated value only ever reaches a comparison.
        u64::from(self.w as u32)
            .checked_mul(u64::from(self.h as u32))
            .and_then(|v| v.checked_mul(u64::from(self.l as u32)))
            .unwrap_or(u64::MAX)
    }

    /// Cell coordinates of Sponge index `idx`.
    pub fn coords(&self, idx: usize) -> (i32, i32, i32) {
        let w = self.w as usize;
        let wl = w * self.l as usize;
        ((idx % w) as i32, (idx / wl) as i32, ((idx / w) % self.l as usize) as i32)
    }

    /// Quarter turns clockwise about +Y through the copy origin (`turns` is
    /// taken mod 4). Returns the rotated clipboard. Cost is one pass over the
    /// volume plus one state lookup per distinct block state.
    pub fn rotated(&self, turns: u8) -> Clipboard {
        let turns = turns % 4;
        let rot = |p: (i32, i32)| -> (i32, i32) {
            let (mut x, mut z) = p;
            for _ in 0..turns {
                // North→east→south→west: (x, z) → (-z, x).
                (x, z) = (-z, x);
            }
            (x, z)
        };
        let (ox, oy, oz) = (self.offset.x, self.offset.y, self.offset.z);
        let (mut min_x, mut max_x, mut min_z, mut max_z) = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
        for cx in [0, self.w - 1] {
            for cz in [0, self.l - 1] {
                let (x, z) = rot((ox + cx, oz + cz));
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_z = min_z.min(z);
                max_z = max_z.max(z);
            }
        }
        let nw = max_x - min_x + 1;
        let nl = max_z - min_z + 1;
        let to_new = |c: (i32, i32, i32)| -> (i32, i32, i32) {
            let (x, z) = rot((ox + c.0, oz + c.2));
            (x - min_x, c.1, z - min_z)
        };

        let mut states_cache: Vec<u16> = vec![u16::MAX; state_count()];
        let mut blocks = vec![BlockState::AIR; nw as usize * self.h as usize * nl as usize];
        for (idx, &state) in self.blocks.iter().enumerate() {
            let (x, y, z) = self.coords(idx);
            let (nx, ny, nz) = to_new((x, y, z));
            let rotated = {
                let slot = &mut states_cache[state.0 as usize];
                if *slot == u16::MAX {
                    *slot = rotate_state(state, turns).0;
                }
                BlockState(*slot)
            };
            let new_idx = nx as usize + nz as usize * nw as usize + ny as usize * nw as usize * nl as usize;
            blocks[new_idx] = rotated;
        }
        let be = self
            .be
            .iter()
            .map(|b| {
                let (nx, ny, nz) = to_new((b.pos.x, b.pos.y, b.pos.z));
                ClipBe { pos: BlockPos::new(nx, ny, nz), tag: b.tag.clone() }
            })
            .collect();
        // The new minimum corner is the rotated box's minimum, so the new
        // offset is that corner's vector from the origin.
        Clipboard {
            w: nw,
            h: self.h,
            l: nl,
            blocks,
            offset: BlockPos::new(min_x, oy, min_z),
            be,
        }
    }
}

/// Rotate one block state `turns` quarter turns clockwise about +Y.
pub fn rotate_state(state: BlockState, turns: u8) -> BlockState {
    let turns = turns % 4;
    if turns == 0 {
        return state;
    }
    let name = state.block().name();
    let mut out = state;
    let set = |out: &mut BlockState, key: &str, value: &str| {
        if let Some(next) = out.with_property(key, value) {
            *out = next;
        }
    };
    let props = state.properties();
    let value_of = |key: &str| props.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);

    if let Some(facing) = value_of("facing") {
        if let Some(i) = HORIZONTAL.iter().position(|d| *d == facing) {
            set(&mut out, "facing", HORIZONTAL[(i + turns as usize) % 4]);
        }
    }
    if turns % 2 == 1 {
        match value_of("axis") {
            Some("x") => set(&mut out, "axis", "z"),
            Some("z") => set(&mut out, "axis", "x"),
            _ => {}
        }
    }
    if let Some(r) = value_of("rotation").and_then(|v| v.parse::<u8>().ok()) {
        set(&mut out, "rotation", &((r + 4 * turns) % 16).to_string());
    }
    if name.contains("rail") {
        if let Some(shape) = value_of("shape") {
            let mut s = shape;
            for _ in 0..turns {
                s = rail_cw(s);
            }
            set(&mut out, "shape", s);
        }
    }
    // Horizontal connection flags move as a ring: the north flag becomes the
    // east flag, and so on. Blocks without them keep `None` for every side.
    let flags: [Option<&str>; 4] = [
        value_of("north"),
        value_of("east"),
        value_of("south"),
        value_of("west"),
    ];
    if flags.iter().any(|f| f.is_some()) {
        for (i, flag) in flags.iter().enumerate() {
            if let Some(v) = flag {
                set(&mut out, HORIZONTAL[(i + turns as usize) % 4], v);
            }
        }
    }
    out
}

/// One clockwise quarter turn of a rail `shape` value (vanilla
/// `RailShape` rotation). Unknown values are returned unchanged.
fn rail_cw(shape: &str) -> &'static str {
    match shape {
        "north_south" => "east_west",
        "east_west" => "north_south",
        "ascending_north" => "ascending_east",
        "ascending_east" => "ascending_south",
        "ascending_south" => "ascending_west",
        "ascending_west" => "ascending_north",
        "south_east" => "south_west",
        "south_west" => "north_west",
        "north_west" => "north_east",
        "north_east" => "south_east",
        _ => "north_south",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_state_parse::parse_block_state;

    fn st(s: &str) -> BlockState {
        parse_block_state(s).expect("state")
    }

    #[test]
    fn facing_and_axis_rotate_clockwise() {
        assert_eq!(rotate_state(st("oak_stairs[facing=north]"), 1), st("oak_stairs[facing=east]"));
        assert_eq!(rotate_state(st("oak_stairs[facing=west]"), 1), st("oak_stairs[facing=north]"));
        assert_eq!(rotate_state(st("oak_stairs[facing=south]"), 2), st("oak_stairs[facing=north]"));
        assert_eq!(rotate_state(st("oak_log[axis=x]"), 1), st("oak_log[axis=z]"));
        assert_eq!(rotate_state(st("oak_log[axis=y]"), 1), st("oak_log[axis=y]"));
    }

    #[test]
    fn connection_flags_and_rotation_follow() {
        let fence = st("oak_fence[north=true,east=false,south=false,west=false]");
        assert_eq!(rotate_state(fence, 1), st("oak_fence[north=false,east=true,south=false,west=false]"));
        assert_eq!(rotate_state(st("oak_sign[rotation=0]"), 1), st("oak_sign[rotation=4]"));
        assert_eq!(rotate_state(st("rail[shape=north_south]"), 1), st("rail[shape=east_west]"));
    }

    #[test]
    fn rotating_a_volume_moves_cells_about_the_origin() {
        // Two cells east of the origin, offset (1, 0, 0) from it.
        let clip = Clipboard {
            w: 2,
            h: 1,
            l: 1,
            blocks: vec![st("stone"), st("dirt")],
            offset: BlockPos::new(1, 0, 0),
            be: Vec::new(),
        };
        let r = clip.rotated(1);
        // (1,0,0) → (0,0,1) and (2,0,0) → (0,0,2) after one clockwise turn.
        assert_eq!((r.w, r.l, r.offset), (1, 2, BlockPos::new(0, 0, 1)));
        assert_eq!(r.blocks, vec![st("stone"), st("dirt")]);
        let back = r.rotated(3);
        assert_eq!(back, clip);
    }
}
