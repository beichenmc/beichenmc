//! Vanilla `net.minecraft.util.Mth` helpers used by AI / pathfinding.
//! `Mth`

use mc_data::math::Vec3;

pub const DEG_TO_RAD: f32 = 0.017453292;
pub const RAD_TO_DEG: f32 = 57.295776;
pub const EPSILON: f32 = 1.0e-5;
pub const MIN_SPEED_SQR: f64 = 2.500000277905201e-7;

/// `Mth.sqrt` — `Mth`.
#[inline]
pub fn sqrt(x: f32) -> f32 {
    x.sqrt()
}

/// `Mth.floor(float)` — `(int)Math.floor(v)` (`Mth`). The cast saturates and maps NaN to 0 exactly as the
/// Java `(int)` does, so only the step below a truncated value needs care: at `i32::MIN` a saturated cast has
/// nothing below it (`i - 1` wrapped to `i32::MAX`, and panics in a debug build). Kept as a cast plus a compare
/// rather than `f32::floor`, which is a libm call on the baseline x86-64 target (no SSE4.1 `roundss`).
#[inline]
pub fn floor_f32(v: f32) -> i32 {
    let i = v as i32;
    if v < i as f32 && i != i32::MIN { i - 1 } else { i }
}

/// `Mth.floor(double)` — `(int)Math.floor(v)` (`Mth`); the same guarded cast as [`floor_f32`].
#[inline]
pub fn floor_f64(v: f64) -> i32 {
    let i = v as i32;
    if v < i as f64 && i != i32::MIN { i - 1 } else { i }
}

/// `Mth.ceil` for double — `(int)Math.ceil(v)` (`Mth`); saturates at `i32::MAX`.
#[inline]
pub fn ceil_f64(v: f64) -> i32 {
    let i = v as i32;
    if v > i as f64 && i != i32::MAX { i + 1 } else { i }
}

/// `Mth.positiveCeilDiv` — `Mth`.
#[inline]
pub fn positive_ceil_div(input: i32, divisor: i32) -> i32 {
    // Java `-Math.floorDiv(-input, divisor)`.
    let a = -(input as i64);
    let b = divisor as i64;
    let q = a / b;
    let r = a % b;
    let floor_div = if (r != 0) && ((a < 0) != (b < 0)) { q - 1 } else { q };
    (-floor_div) as i32
}

/// `Mth.wrapDegrees(float)` — `Mth`.
#[inline]
pub fn wrap_degrees(angle: f32) -> f32 {
    let mut n = angle % 360.0;
    if n >= 180.0 {
        n -= 360.0;
    }
    if n < -180.0 {
        n += 360.0;
    }
    n
}

/// `Mth.degreesDifference` — `Mth`.
#[inline]
pub fn degrees_difference(from: f32, to: f32) -> f32 {
    wrap_degrees(to - from)
}

/// `Mth.wrapDegrees90(float)` — `Mth`: folds `angle` into `[-45, 45)`.
#[inline]
pub fn wrap_degrees_90(angle: f32) -> f32 {
    let mut n = angle % 90.0;
    if n >= 45.0 {
        n -= 90.0;
    }
    if n < -45.0 {
        n += 90.0;
    }
    n
}

/// `Mth.clamp(float)`.
#[inline]
pub fn clamp_f32(v: f32, min: f32, max: f32) -> f32 {
    v.max(min).min(max)
}

/// `Mth.rotateIfNecessary` — `Mth`.
#[inline]
pub fn rotate_if_necessary(base: f32, target: f32, max_diff: f32) -> f32 {
    let delta = degrees_difference(base, target);
    let clamped = clamp_f32(delta, -max_diff, max_diff);
    target - clamped
}

/// `Control.rotateTowards` — `Control`.
#[inline]
pub fn rotate_towards(from: f32, to: f32, max_rot: f32) -> f32 {
    let diff = degrees_difference(from, to);
    let clamped = clamp_f32(diff, -max_rot, max_rot);
    from + clamped
}

/// `Mth.atan2(double, double)` (`Mth`): the table port in `mc_rules::mth`, the one implementation every mob,
/// projectile and command yaw reads. Call sites that mirror `Math.atan2` (`LongJumpUtil`, `DolphinJumpGoal`,
/// `SulfurCube`) keep `f64::atan2`.
pub use mc_rules::mth::atan2;

/// `Vec3.directionFromRotation(xRot, yRot)` (`Vec3`): the unit view
/// vector of a rotation pair (`Entity.getViewVector` at partial tick 0).
pub fn direction_from_rotation(x_rot: f32, y_rot: f32) -> mc_data::math::Vec3 {
    use std::f32::consts::PI;
    const DEG: f32 = 0.017453292;
    let y_cos = mc_rules::mth::cos(f64::from(-y_rot * DEG - PI));
    let y_sin = mc_rules::mth::sin(f64::from(-y_rot * DEG - PI));
    let x_cos = -mc_rules::mth::cos(f64::from(-x_rot * DEG));
    let x_sin = mc_rules::mth::sin(f64::from(-x_rot * DEG));
    mc_data::math::Vec3::new((y_sin * x_cos) as f64, x_sin as f64, (y_cos * x_cos) as f64)
}

/// `BlockPos.asLong` packing for 26.1.2.
/// `BlockPos` — X 26 bits @ 38, Y 12 bits @ 0, Z 26 bits @ 12.
#[inline]
pub fn block_pos_as_long(x: i32, y: i32, z: i32) -> i64 {
    let x = x as i64;
    let y = y as i64;
    let z = z as i64;
    ((x & 0x3FF_FFFF) << 38) | (y & 0xFFF) | ((z & 0x3FF_FFFF) << 12)
}

/// FastUtil `HashCommon.mix(long)` used by `PathTypeCache.index`.
/// `it.unimi.dsi.fastutil.HashCommon`.
#[inline]
pub fn mix_long(x: i64) -> i64 {
    let mut h = (x as u64).wrapping_mul(0x9E3779B97F4A7C15);
    h ^= h >> 32;
    (h ^ (h >> 16)) as i64
}

#[inline]
pub fn path_type_cache_index(pos_long: i64) -> usize {
    ((mix_long(pos_long) as i32) as usize) & 4095
}

/// `Vec3.atBottomCenterOf`.
#[inline]
pub fn at_bottom_center(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::new(x as f64 + 0.5, y as f64, z as f64 + 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Mth.wrapDegrees90` (`Mth`): the 90° remainder in `[-45, 45)`.
    #[test]
    fn wrap_degrees_90_folds_into_half_open_45() {
        assert!((wrap_degrees_90(100.0) - 10.0).abs() < 1e-5);
        assert!((wrap_degrees_90(60.0) + 30.0).abs() < 1e-5);
        assert!((wrap_degrees_90(-60.0) - 30.0).abs() < 1e-5);
        assert!(wrap_degrees_90(0.0).abs() < 1e-6);
    }

    #[test]
    fn positive_ceil_div_halves_tick_delay() {
        // Goal.reducedTickDelay — Goal — Mth.positiveCeilDiv(ticks, 2).
        assert_eq!(positive_ceil_div(1, 2), 1);
        assert_eq!(positive_ceil_div(2, 2), 1);
        assert_eq!(positive_ceil_div(20, 2), 10);
        assert_eq!(positive_ceil_div(21, 2), 11);
    }

    #[test]
    fn wrap_degrees_range() {
        assert!((wrap_degrees(270.0) + 90.0).abs() < 1e-4);
        assert!((wrap_degrees(-270.0) - 90.0).abs() < 1e-4);
    }

    /// R6-74: `Mth.floor(double)` is `(int)Math.floor(v)` (`Mth`), which saturates at the int range
    /// (`Math.floor(-2^31 - 1)` -> `Integer.MIN_VALUE`); `i - 1` on a saturated cast wrapped to `i32::MAX`
    /// (and panics in a debug build). `Mth.ceil` (`Mth`) is the same shape upward.
    #[test]
    fn floor_and_ceil_saturate_like_the_java_casts() {
        assert_eq!(floor_f64(-2_147_483_649.0), i32::MIN);
        assert_eq!(floor_f64(-2_147_483_648.5), i32::MIN);
        assert_eq!(floor_f64(-1e30), i32::MIN);
        assert_eq!(floor_f64(1e30), i32::MAX);
        assert_eq!(floor_f64(f64::NAN), 0);
        assert_eq!(floor_f64(-3.7), -4);
        assert_eq!(floor_f64(3.7), 3);
        assert_eq!(floor_f64(-3.0), -3);
        assert_eq!(floor_f32(-3_000_000_000.0), i32::MIN);
        assert_eq!(floor_f32(-3.5), -4);
        assert_eq!(ceil_f64(2_147_483_647.5), i32::MAX);
        assert_eq!(ceil_f64(1e30), i32::MAX);
        assert_eq!(ceil_f64(-1e30), i32::MIN);
        assert_eq!(ceil_f64(3.2), 4);
        assert_eq!(ceil_f64(-3.2), -3);
    }
}
