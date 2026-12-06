//! `HangingEntity.createBoundingBox` geometry — shared by the server's
//! placement/survival rules (`gameplay::hanging`) and the entity loader,
//! which re-derives the stored position from the attached cell exactly
//! like `BlockAttachedEntity.setPos` (`BlockAttachedEntity`):
//! the world saves the attached cell, the store keeps the box CENTRE.

use mc_data::math::{Aabb, BlockPos, Vec3};
use mc_protocol::item::ItemStack;

use crate::entity::store::EntData;

/// `Painting.DEPTH` / the frame's `createBoundingBox` depth
/// (`ItemFrame`, `Painting`).
const DEPTH: f64 = 0.0625;
/// `shiftToBlockWall` (`ItemFrame`, `Painting`).
const SHIFT: f64 = 0.46875;

/// The attachment facts the box/survive/coexist rules need — a copy of
/// the few scalars `EntData` holds so the tick path never clones the
/// whole variant.
#[derive(Clone, Copy)]
pub struct HangingInfo {
    /// `BlockAttachedEntity.pos` — the attached cell.
    pub block_pos: BlockPos,
    /// `HangingEntity.getDirection()` 3D data value.
    pub facing: u8,
    /// Plaque size in cells (0.75 for a frame, the variant size for a
    /// painting).
    pub width: f64,
    pub height: f64,
    /// `ItemFrame.fixed`.
    pub fixed: bool,
    /// `true` for a painting (the `canCoexist` same-type test).
    pub painting: bool,
    /// `true` for a `GlowItemFrame` (`EntityType` differs from
    /// `ITEM_FRAME`, so a glow frame coexists with a plain one).
    pub glow: bool,
}

impl HangingInfo {
    pub fn of(data: &EntData) -> Option<HangingInfo> {
        match data {
            EntData::ItemFrame { glow, block_pos, facing, item, fixed, .. } => {
                // `ItemFrame.createBoundingBox` (`ItemFrame`):
                // 0.75x0.75, or a 1.0x1.0 plaque for a framed map.
                let size = if item.as_ref().is_some_and(is_map) { 1.0 } else { 0.75 };
                Some(HangingInfo {
                    block_pos: *block_pos,
                    facing: *facing,
                    width: size,
                    height: size,
                    fixed: *fixed,
                    painting: false,
                    glow: *glow,
                })
            }
            EntData::Painting { block_pos, facing, variant } => {
                let (w, h) = crate::entity::painting_variants::size(*variant);
                Some(HangingInfo {
                    block_pos: *block_pos,
                    facing: *facing,
                    width: w as f64,
                    height: h as f64,
                    fixed: false,
                    painting: true,
                    glow: false,
                })
            }
            _ => None,
        }
    }
}

/// `HangingEntity.calculateBoundingBox` per type:
/// `ItemFrame.createBoundingBox` (`ItemFrame`) — a
/// 0.75x0.75 (1.0x1.0 with a framed map) plaque 0.0625 deep — and
/// `Painting.calculateBoundingBox` (`Painting`) — a
/// `width * height` cell box with the same depth and the
/// `offsetForPaintingSize` centring.
pub fn box_of(data: &EntData) -> Aabb {
    match HangingInfo::of(data) {
        Some(info) => hanging_box(info.block_pos, info.facing, info.width, info.height),
        None => Aabb::UNIT,
    }
}

/// The `Aabb` of an attachment ([`box_of`] without an `EntData`).
pub fn box_of_info(info: &HangingInfo) -> Aabb {
    hanging_box(info.block_pos, info.facing, info.width, info.height)
}

/// `createBoundingBox` for a `width x height` plaque on `face`.
fn hanging_box(pos: BlockPos, face: u8, width: f64, height: f64) -> Aabb {
    // `Vec3.atCenterOf(pos).relative(direction, -0.46875)`.
    let (dx, dy, dz) = beichen_world::blocks::dir::step(face);
    let mut center = Vec3::new(
        pos.x as f64 + 0.5 - dx as f64 * SHIFT,
        pos.y as f64 + 0.5 - dy as f64 * SHIFT,
        pos.z as f64 + 0.5 - dz as f64 * SHIFT,
    );
    // `relative(left, horizontalOffset).relative(UP, verticalOffset)` —
    // `offsetForPaintingSize` = 0.5 for an even size, else 0.
    let left = beichen_world::blocks::dir::counter_clockwise(face);
    let (lx, ly, lz) = beichen_world::blocks::dir::step(left);
    let h_off = if width % 2.0 == 0.0 { 0.5 } else { 0.0 };
    let v_off = if height % 2.0 == 0.0 { 0.5 } else { 0.0 };
    center.x += lx as f64 * h_off;
    center.y += ly as f64 * h_off;
    center.z += lz as f64 * h_off;
    center.y += v_off;
    // `axis == X ? 0.0625 : width` / `axis == Z ? 0.0625 : width`.
    let axis = beichen_world::blocks::dir::axis(face);
    let (xs, ys, zs) = match axis {
        "x" => (DEPTH, height, width),
        "z" => (width, height, DEPTH),
        _ => (width, DEPTH, width),
    };
    Aabb::new(
        center.x - xs / 2.0,
        center.y - ys / 2.0,
        center.z - zs / 2.0,
        center.x + xs / 2.0,
        center.y + ys / 2.0,
        center.z + zs / 2.0,
    )
}

/// The `AddEntity` wire position of a hanging entity: `ItemFrame.getAddEntityPacket`
/// (`ItemFrame`) and `Painting.getAddEntityPacket` (`Painting`) pass
/// `this.getPos()`, the attached CELL, not the box centre. The client rebuilds its box from that
/// cell (`BlockAttachedEntity.setPos`, `BlockAttachedEntity`). The store keeps the
/// centre, so sending `feet_pos()` puts a floor-mounted frame (facing UP) into the block below.
/// `None` for every other entity kind.
pub fn wire_pos_of(data: &EntData) -> Option<Vec3> {
    match data {
        EntData::ItemFrame { block_pos, .. } | EntData::Painting { block_pos, .. } => {
            Some(Vec3::new(block_pos.x as f64, block_pos.y as f64, block_pos.z as f64))
        }
        _ => None,
    }
}

/// `AABB.getCenter()`.
pub fn center_of(b: &Aabb) -> Vec3 {
    Vec3::new(
        (b.min_x + b.max_x) / 2.0,
        (b.min_y + b.max_y) / 2.0,
        (b.min_z + b.max_z) / 2.0,
    )
}

/// `DataComponents.MAP_ID` presence — a framed map draws a full-block
/// plaque (`ItemFrame.hasFramedMap`).
fn is_map(stack: &ItemStack) -> bool {
    stack.patch.get(mc_data::components::MAP_ID).is_some()
}

