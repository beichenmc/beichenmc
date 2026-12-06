//! World-border model against vanilla `WorldBorder` (`WorldBorder`, 26.3).
//!
//! Expected values come from `tools/parity/java/dev/beichen/parity/VanillaBorderOracle.java` run on the pinned
//! server (`tools/parity/test_border_parity.py`, the pinned cases of this change). Each test quotes the oracle lines
//! it reproduces. The model is `beichen_world::border::WorldBorderState`; no server is booted.

use beichen_world::border::{BorderStatus, BorderSettings, WorldBorderState};
use mc_data::math::BlockPos;

/// A border centred at `(cx, 0)` with the given size and no lerp: `applyInitialSettings` (WorldBorder).
fn border(cx: f64, size: f64) -> WorldBorderState {
    WorldBorderState::from_settings(&BorderSettings { center_x: cx, size, ..BorderSettings::default() })
}

/// `WorldBorder.isWithinBounds(BlockPos)` (WorldBorder) reads the block's integer coordinates, so the
/// block at x = 2 is inside a border whose east wall is at 2.5, and the block at x = -2 inside its west wall
/// at -2.5. The probe case `case 0` (`size 5`, centre 0): `q 0 1`, `q 1 0`, `q 2 1`, `q 3 0`, and the Vec3 pair
/// `q 4 1` (x = 2.4), `q 5 0` (x = 2.5).
#[test]
fn block_inside_uses_the_block_coordinate_not_its_centre() {
    let b = border(0.0, 5.0);
    assert!(b.is_within(BlockPos::new(2, 0, 0)));
    assert!(!b.is_within(BlockPos::new(3, 0, 0)));
    assert!(b.is_within(BlockPos::new(-2, 0, 0)));
    assert!(!b.is_within(BlockPos::new(-3, 0, 0)));
    assert!(b.is_within_xz(2.4, 0.0));
    assert!(!b.is_within_xz(2.5, 0.0));
}

/// A moving extent's walls read `previousSize` (`MovingBorderExtent.getMinX`, WorldBorder), so one tick
/// into a 100 → 50 lerp over 40 ticks the size is 98.75 while the walls still sit at ±50. Oracle `case 1`:
/// `st 1 … 4049000000000000 4049000000000000 4058b00000000000 … 39 SHRINKING` (minX -50, maxX 50, size 98.75,
/// lerp time 39); `q 0 1` (x = 49.5 inside), `q 1 0` (x = 50 outside), `q 2 50` (distance to the wall).
#[test]
fn moving_walls_trail_the_size_by_one_tick() {
    let mut b = border(0.0, 100.0);
    b.lerp_size_between(100.0, 50.0, 40);
    b.tick();
    let w = b.bounds();
    assert_eq!((w.min_x, w.max_x), (-50.0, 50.0));
    assert_eq!(b.size, 98.75);
    assert_eq!(b.lerp_time(), 39);
    assert_eq!(b.status(), BorderStatus::Shrinking);
    assert!(b.is_within_xz(49.5, 0.0));
    assert!(!b.is_within_xz(50.0, 0.0));
    assert_eq!(b.distance_to(0.0, 0.0), 50.0);
}

/// `lerpSizeBetween` with a zero duration is a `MovingBorderExtent` whose size is `to` at once (progress `0/0`
/// reads as complete, WorldBorder), SHRINKING with an infinite lerp speed until its first
/// tick turns it static. Oracle `case 2`: after the op `st 0 … c039… 4039… 4049000000000000 7ff0000000000000 … 0
/// SHRINKING` (walls ±25, size 50, speed +inf, lerp time 0); after the tick `… 0000000000000000 … STATIONARY`.
#[test]
fn zero_tick_lerp_is_shrinking_until_its_first_tick() {
    let mut b = border(0.0, 100.0);
    b.lerp_size_between(100.0, 50.0, 0);
    assert_eq!(b.size, 50.0);
    assert_eq!(b.bounds().max_x, 25.0);
    assert_eq!(b.status(), BorderStatus::Shrinking);
    assert_eq!(b.lerp_speed(), f64::INFINITY);
    assert_eq!(b.lerp_time(), 0);
    b.tick();
    assert_eq!(b.status(), BorderStatus::Stationary);
    assert_eq!(b.lerp_speed(), 0.0);
    assert_eq!(b.size, 50.0);
}

/// The walls clamp to ±`absoluteMaxSize` (`WorldBorder`, `MovingBorderExtent.getMaxX`). Oracle `case 3`
/// (size 6e7, centre 0): `q 0 1` (x = 29999983.9 inside), `q 1 0` (x = 29999984 outside).
#[test]
fn walls_clamp_to_the_absolute_max_size() {
    let b = border(0.0, 6.0e7);
    let w = b.bounds();
    assert_eq!((w.min_x, w.max_x), (-29_999_984.0, 29_999_984.0));
    assert!(b.is_within_xz(29_999_983.9, 0.0));
    assert!(!b.is_within_xz(29_999_984.0, 0.0));
}

/// `getCollisionShape` is everything outside the walls' footprint `floor(min)`..`ceil(max)`
/// (WorldBorder). Oracle `case 4` (centre 0.5, size 10, walls -4.5..5.5): `q 0 0` (x = -5.0 is inside
/// the footprint), `q 1 1` (x = -5.5 collides), `q 2 1` (x = 6.0 collides), `q 3 0` (x = 5.9 does not).
#[test]
fn collision_shape_is_the_floor_ceil_footprint() {
    let b = border(0.5, 10.0);
    assert_eq!(b.collision_box(), (-5.0, -5.0, 6.0, 5.0));
    assert!(!b.collides_xz(-5.0, 0.0));
    assert!(b.collides_xz(-5.5, 0.0));
    assert!(b.collides_xz(6.0, 0.0));
    assert!(!b.collides_xz(5.9, 0.0));
}

/// `LivingEntity.baseTick` (LivingEntity): a player whose box is outside takes
/// `max(1, floor(-(distance + safeZone) * damagePerBlock))` once that is negative. Oracle `case 5` (size 10, safe 5,
/// 0.2 per block): `q 0 1` and `q 1 2` for players at x = 12 and x = 20, `q 2 none` for x = 5 (the box still crosses
/// the wall, distance 0 + 5 ≥ 0) and `q 3 none` for x = 0.
#[test]
fn player_damage_matches_living_entity_base_tick() {
    let b = border(0.0, 10.0);
    assert_eq!(b.player_outside_damage(12.0, 0.0), Some(1));
    assert_eq!(b.player_outside_damage(20.0, 0.0), Some(2));
    assert_eq!(b.player_outside_damage(5.0, 0.0), None);
    assert_eq!(b.player_outside_damage(0.0, 0.0), None);
}

/// `WorldBorder.isWithinBounds(ChunkPos)` (WorldBorder) checks the chunk's first and last block column.
/// Oracle `case 6` (size 32): chunk (-1, -1) and (0, 0) are inside (`q 0 1`, `q 1 1`), chunk (1, 0) is not (`q 2 0`).
#[test]
fn chunk_inside_checks_its_first_and_last_column() {
    let b = border(0.0, 32.0);
    assert!(b.is_within_chunk(-1, -1));
    assert!(b.is_within_chunk(0, 0));
    assert!(!b.is_within_chunk(1, 0));
}

/// `WorldBorder.isInsideCloseToBorder` (WorldBorder) with a 0.6-wide source box: a source 0.5 blocks
/// from the east wall is close (`case 7`, `q 0 1`), one at the centre is not (`q 1 0`).
#[test]
fn inside_close_to_border_matches_vanilla() {
    let b = border(0.0, 10.0);
    assert!(b.is_inside_close_to_border(4.5, 0.0, 0.6, 0.6));
    assert!(!b.is_inside_close_to_border(0.0, 0.0, 0.6, 0.6));
}
