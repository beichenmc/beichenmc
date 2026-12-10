//! `feature/OreFeature`, `feature/ScatteredOreFeature` and
//! `configurations/OreConfiguration`.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{state_from_json, HeightmapType};
use crate::feature::rule_test::RuleTest;
use crate::feature::{FeatureLevel, FeaturePlaceContext, PosExt, Rng};

/// `OreConfiguration.TargetBlockState` (`OreConfiguration`).
#[derive(Clone, Debug)]
pub struct TargetBlockState {
    pub target: RuleTest,
    pub state: BlockState,
}

/// `OreConfiguration` (`OreConfiguration`).
#[derive(Clone, Debug)]
pub struct OreConfiguration {
    pub target_states: Vec<TargetBlockState>,
    pub size: i32,
    pub discard_chance_on_air_exposure: f32,
}

impl OreConfiguration {
    /// `OreConfiguration.CODEC` (`OreConfiguration`);
    /// `discard_chance_on_air_exposure` has no default in the codec but is
    /// always present in vanilla data.
    pub fn parse(v: &Value) -> OreConfiguration {
        OreConfiguration {
            target_states: v["targets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| TargetBlockState {
                    target: RuleTest::parse(&t["target"]),
                    state: state_from_json(&t["state"]),
                })
                .collect(),
            size: v["size"].as_i64().unwrap() as i32,
            discard_chance_on_air_exposure: v["discard_chance_on_air_exposure"]
                .as_f64()
                .unwrap_or(0.0) as f32,
        }
    }
}

/// `OreFeature.place`'s direction draw (`OreFeature`):
/// `float dir = random.nextFloat() * 3.1415927F` — both operands are `float`,
/// so the product must be computed in f32.  An f64 literal here shifted every
/// blob's centre line by an ulp (`Math.sin(dir)` then differs in its last
/// bits) and flipped boundary cells in the disc test.
pub(crate) fn ore_direction(random: &mut dyn Rng) -> f32 {
    random.next_float() * 3.1415927f32
}

/// `OreFeature.place` (`OreFeature`).
pub fn place_ore(ctx: &mut FeaturePlaceContext, config: &OreConfiguration) -> bool {
    let origin = ctx.origin;
    let dir = ore_direction(ctx.random);
    let spread_xy = config.size as f32 / 8.0;
    let max_radius = ceil_f32((config.size as f32 / 16.0 * 2.0 + 1.0) / 2.0);
    let x0 = origin.x as f64 + libm::sin(dir as f64) * spread_xy as f64;
    let x1 = origin.x as f64 - libm::sin(dir as f64) * spread_xy as f64;
    let z0 = origin.z as f64 + libm::cos(dir as f64) * spread_xy as f64;
    let z1 = origin.z as f64 - libm::cos(dir as f64) * spread_xy as f64;
    let y0 = origin.y as f64 + ctx.random.next_int_bound(3) as f64 - 2.0;
    let y1 = origin.y as f64 + ctx.random.next_int_bound(3) as f64 - 2.0;
    let x_start = origin.x - ceil_f32(spread_xy) - max_radius;
    let y_start = origin.y - 2 - max_radius;
    let z_start = origin.z - ceil_f32(spread_xy) - max_radius;
    let size_xz = 2 * (ceil_f32(spread_xy) + max_radius);
    let size_y = 2 * (2 + max_radius);
    // O(1) upper-bound reject before the up-to-27×27 probe scan (`EG3`).
    if let Some(max_of) =
        ctx.level
            .max_ocean_floor_wg_in_box(x_start, x_start + size_xz, z_start, z_start + size_xz)
    {
        if y_start > max_of {
            return false;
        }
    }
    for x_probe in x_start..=x_start + size_xz {
        for z_probe in z_start..=z_start + size_xz {
            if y_start <= ctx.level.get_height(HeightmapType::OceanFloorWg, x_probe, z_probe) {
                let level = &mut *ctx.level;
                let random = &mut *ctx.random;
                if let Some(res) = level.try_place_ore_fast(
                    random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start, size_xz,
                    size_y,
                ) {
                    return res;
                }
                return do_place(
                    level, random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start,
                    size_xz, size_y,
                );
            }
        }
    }
    false
}

/// `OreFeature.doPlace` (`OreFeature`).
#[allow(clippy::too_many_arguments)]
fn do_place(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    x0: f64,
    x1: f64,
    z0: f64,
    z1: f64,
    y0: f64,
    y1: f64,
    x_start: i32,
    y_start: i32,
    z_start: i32,
    size_xz: i32,
    size_y: i32,
) -> bool {
    let mut placed = 0;
    let bit_count = (size_xz * size_y * size_xz) as usize;
    let word_count = (bit_count + 63) >> 6;
    let mut tested_stack = [0u64; 128];
    let mut tested_heap: Vec<u64>;
    let tested: &mut [u64] = if word_count <= tested_stack.len() {
        &mut tested_stack[..word_count]
    } else {
        tested_heap = vec![0u64; word_count];
        &mut tested_heap
    };
    let size = config.size;
    let mut data_stack = [0.0f64; 256];
    let mut data_heap: Vec<f64>;
    let data_len = (size * 4) as usize;
    let data: &mut [f64] = if data_len <= data_stack.len() {
        &mut data_stack[..data_len]
    } else {
        data_heap = vec![0.0f64; data_len];
        &mut data_heap
    };
    for i in 0..size {
        let step = i as f32 / size as f32;
        let xx = crate::mth::lerp(step as f64, x0, x1);
        let yy = crate::mth::lerp(step as f64, y0, y1);
        let zz = crate::mth::lerp(step as f64, z0, z1);
        let ss = random.next_double() * size as f64 / 16.0;
        let sin_arg = 3.1415927f32 * step;
        let sin_value = crate::mth::sin(sin_arg as f64);
        let r = ((sin_value + 1.0f32) as f64 * ss + 1.0) / 2.0;
        let base = (i * 4) as usize;
        data[base] = xx;
        data[base + 1] = yy;
        data[base + 2] = zz;
        data[base + 3] = r;
    }
    for i1 in 0..size - 1 {
        let base1 = (i1 * 4) as usize;
        let r1 = data[base1 + 3];
        if r1 <= 0.0 { continue; }
        let (x1s, y1s, z1s) = (data[base1], data[base1 + 1], data[base1 + 2]);
        for i2 in i1 + 1..size {
            let base2 = (i2 * 4) as usize;
            let r2 = data[base2 + 3];
            if r2 <= 0.0 { continue; }
            let dx = x1s - data[base2];
            let dy = y1s - data[base2 + 1];
            let dz = z1s - data[base2 + 2];
            let dr = r1 - r2;
            if dr * dr > dx * dx + dy * dy + dz * dz {
                if dr > 0.0 {
                    data[base2 + 3] = -1.0;
                } else {
                    data[base1 + 3] = -1.0;
                    break;
                }
            }
        }
    }
    let stride_z = (size_xz * size_y) as usize;
    for i in 0..size {
        let base = (i * 4) as usize;
        let r = data[base + 3];
        if r < 0.0 { continue; }
        let (xx, yy, zz) = (data[base], data[base + 1], data[base + 2]);
        let x_min = crate::mth::floor(xx - r).max(x_start);
        let y_min = crate::mth::floor(yy - r).max(y_start);
        let z_min = crate::mth::floor(zz - r).max(z_start);
        let x_max = crate::mth::floor(xx + r).max(x_min);
        let y_max = crate::mth::floor(yy + r).max(y_min);
        let z_max = crate::mth::floor(zz + r).max(z_min);
        for x in x_min..=x_max {
            let xd = (x as f64 + 0.5 - xx) / r;
            let xd2 = xd * xd;
            if xd2 >= 1.0 { continue; }
            let x_off = (x - x_start) as usize;
            for y in y_min..=y_max {
                let yd = (y as f64 + 0.5 - yy) / r;
                let xy2 = xd2 + yd * yd;
                if xy2 >= 1.0 { continue; }
                if level.is_outside_build_height(y) { continue; }
                let xy_off = x_off + ((y - y_start) * size_xz) as usize;
                let mut index = xy_off + (z_min - z_start) as usize * stride_z;
                for z in z_min..=z_max {
                    let zd = (z as f64 + 0.5 - zz) / r;
                    if xy2 + zd * zd < 1.0 {
                        let word = index >> 6;
                        let bit = 1u64 << (index & 63);
                        if (tested[word] & bit) == 0 {
                            tested[word] |= bit;
                            let ore_pos = BlockPos::new(x, y, z);
                            if level.ensure_can_write(ore_pos) {
                                let block_state = level.get_block_state(ore_pos);
                                for target_state in &config.target_states {
                                    if can_place_ore(level, block_state, random, config, target_state, ore_pos) {
                                        level.set_block(ore_pos, target_state.state, 2);
                                        placed += 1;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    index += stride_z;
                }
            }
        }
    }
    placed > 0
}

/// `OreFeature.canPlaceOre` (`OreFeature`).
#[inline]
pub fn can_place_ore(
    level: &dyn FeatureLevel,
    ore_pos_state: BlockState,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    target_state: &TargetBlockState,
    ore_pos: BlockPos,
) -> bool {
    // `AbstractOreFeature.canPlaceOre` (`AbstractOreFeature`): `target().test(state, orePos, random)`.
    // The position matters: `height_match` reads `pos.getY()`.
    if !target_state.target.test_at(ore_pos_state, ore_pos, random) {
        return false;
    }
    if should_skip_air_check(random, config.discard_chance_on_air_exposure) {
        return true;
    }
    !is_adjacent_to_air(level, ore_pos)
}

/// `OreFeature.shouldSkipAirCheck` (`OreFeature`).
#[inline(always)]
pub fn should_skip_air_check(random: &mut dyn Rng, discard_chance_on_air_exposure: f32) -> bool {
    if discard_chance_on_air_exposure <= 0.0 {
        true
    } else if discard_chance_on_air_exposure >= 1.0 {
        false
    } else {
        random.next_float() >= discard_chance_on_air_exposure
    }
}

/// `Feature.isAdjacentToAir` (`Feature`).
#[inline]
fn is_adjacent_to_air(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    crate::feature::Direction::VALUES
        .iter()
        .any(|dir| level.get_block_state(pos.relative(*dir)).is_air())
}

/// `ScatteredOreFeature.place` (`ScatteredOreFeature`).
pub fn place_scattered_ore(ctx: &mut FeaturePlaceContext, config: &OreConfiguration) -> bool {
    let origin = ctx.origin;
    let number_of_tries = ctx.random.next_int_bound(config.size + 1);
    for i in 0..number_of_tries {
        let max_dist = i.min(7);
        let xd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let yd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let zd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let target_pos = origin.offset(xd, yd, zd);
        let block_state = ctx.get_block_state(target_pos);
        for target_state in &config.target_states {
            if can_place_ore(ctx.level, block_state, ctx.random, config, target_state, target_pos) {
                ctx.level.set_block(target_pos, target_state.state, 2);
                break;
            }
        }
    }
    true
}

/// `Mth.ceil(float)` (`Mth` = `(int)Math.ceil(value)`).
/// `v as i32` truncates toward zero, saturates, NaN→0 like Java's cast, so
/// ceil is `v > i` → `i + 1` (skipped at `i32::MAX`, where `ceil(v)` casts to
/// `i32::MAX` anyway). `ceil`/`floor` are correctly-rounded IEEE ops — exempt
/// from the `libm` rule (see `mth.rs`).
fn ceil_f32(value: f32) -> i32 {
    let i = value as i32;
    if i != i32::MAX && (i as f32) < value {
        i + 1
    } else {
        i
    }
}

/// `Math.round(float)` (`Math.round(float)` = `floor(x + 0.5)`).
fn round_half_up(value: f32) -> i32 {
    crate::mth::floor_f32(value + 0.5)
}

#[cfg(test)]
mod ore_direction_tests {
    use super::*;
    use mc_random::RandomSource;

    /// `OreFeature` multiplies two floats, so the direction is an f32
    /// product; the f64 product differs and shifted every blob's centre line
    /// by an ulp (boundary cells then flipped in the disc test).
    #[test]
    fn ore_direction_is_computed_in_f32() {
        let mut random = RandomSource::create(20260930);
        let mut control = RandomSource::create(20260930);
        let raw = control.next_float();
        assert_eq!(ore_direction(&mut random), raw * 3.1415927f32);
        // The guard itself: for this draw the two precisions do differ, so a
        // lost f32 suffix cannot silently pass.
        assert_ne!(
            (raw * 3.1415927f32) as f64,
            raw as f64 * 3.1415927f64,
            "the test draw must distinguish the f32 and f64 products"
        );
    }
}

/// Direct-section specialization of `OreFeature.doPlace` for `FeatureRegion`:
/// eliminates per-voxel `&mut dyn FeatureLevel` vtable dispatch, pre-clamps sphere
/// bounds to the 3×3 writable region and build height, and reads raw section arrays
/// directly before falling back to `set_block` only on actual replacements.
#[allow(clippy::too_many_arguments)]
pub(crate) fn do_place_region(
    region: &mut crate::feature::region::FeatureRegion<'_, '_, '_>,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    x0: f64,
    x1: f64,
    z0: f64,
    z1: f64,
    y0: f64,
    y1: f64,
    x_start: i32,
    y_start: i32,
    z_start: i32,
    size_xz: i32,
    size_y: i32,
) -> bool {
    let mut placed = 0;
    let bit_count = (size_xz * size_y * size_xz) as usize;
    let word_count = (bit_count + 63) >> 6;
    let mut tested_stack = [0u64; 128];
    let mut tested_heap: Vec<u64>;
    let tested: &mut [u64] = if word_count <= tested_stack.len() {
        &mut tested_stack[..word_count]
    } else {
        tested_heap = vec![0u64; word_count];
        &mut tested_heap
    };
    let size = config.size;
    let mut data_stack = [0.0f64; 256];
    let mut data_heap: Vec<f64>;
    let data_len = (size * 4) as usize;
    let data: &mut [f64] = if data_len <= data_stack.len() {
        &mut data_stack[..data_len]
    } else {
        data_heap = vec![0.0f64; data_len];
        &mut data_heap
    };
    for i in 0..size {
        let step = i as f32 / size as f32;
        let xx = crate::mth::lerp(step as f64, x0, x1);
        let yy = crate::mth::lerp(step as f64, y0, y1);
        let zz = crate::mth::lerp(step as f64, z0, z1);
        let ss = random.next_double() * size as f64 / 16.0;
        let sin_arg = 3.1415927f32 * step;
        let sin_value = crate::mth::sin(sin_arg as f64);
        let r = ((sin_value + 1.0f32) as f64 * ss + 1.0) / 2.0;
        let base = (i * 4) as usize;
        data[base] = xx;
        data[base + 1] = yy;
        data[base + 2] = zz;
        data[base + 3] = r;
    }
    for i1 in 0..size - 1 {
        let base1 = (i1 * 4) as usize;
        let r1 = data[base1 + 3];
        if r1 <= 0.0 {
            continue;
        }
        let (x1s, y1s, z1s) = (data[base1], data[base1 + 1], data[base1 + 2]);
        for i2 in i1 + 1..size {
            let base2 = (i2 * 4) as usize;
            let r2 = data[base2 + 3];
            if r2 <= 0.0 {
                continue;
            }
            let dx = x1s - data[base2];
            let dy = y1s - data[base2 + 1];
            let dz = z1s - data[base2 + 2];
            let dr = r1 - r2;
            if dr * dr > dx * dx + dy * dy + dz * dz {
                if dr > 0.0 {
                    data[base2 + 3] = -1.0;
                } else {
                    data[base1 + 3] = -1.0;
                    break;
                }
            }
        }
    }
    let (min_wx, max_wx, min_wy, max_wy, min_wz, max_wz) = region.writable_block_bounds();
    let stride_z = (size_xz * size_y) as usize;
    let discard_chance = config.discard_chance_on_air_exposure;
    // Precompute per-target fast-write eligibility (no block entity, no post-processing, no deep trace).
    let no_trace = !crate::feature::trace::deep();
    let can_inplace = no_trace
        && config.target_states.len() <= 8
        && config.target_states.iter().all(|t| {
            !t.state.physics().has_block_entity
                && crate::feature::blocks::post_process_pos(t.state, BlockPos::new(0, 0, 0)).is_none()
        });
    let target_masks: [u8; 8] = {
        let mut m = [0u8; 8];
        for (k, t) in config.target_states.iter().take(8).enumerate() {
            m[k] = HeightmapType::opaque_mask(t.state);
        }
        m
    };
    let all_deterministic = config.target_states.iter().all(|t| t.target.is_deterministic());
    let all_reject_air = config
        .target_states
        .iter()
        .all(|t| t.target.is_deterministic_false_for_air());

    for i in 0..size {
        let base = (i * 4) as usize;
        let r = data[base + 3];
        if r < 0.0 {
            continue;
        }
        let (xx, yy, zz) = (data[base], data[base + 1], data[base + 2]);
        let x_min_raw = crate::mth::floor(xx - r).max(x_start);
        let y_min_raw = crate::mth::floor(yy - r).max(y_start);
        let z_min_raw = crate::mth::floor(zz - r).max(z_start);
        let x_min = x_min_raw.max(min_wx);
        let y_min = y_min_raw.max(min_wy);
        let z_min = z_min_raw.max(min_wz);
        let x_max = crate::mth::floor(xx + r).max(x_min_raw).min(max_wx);
        let y_max = crate::mth::floor(yy + r).max(y_min_raw).min(max_wy);
        let z_max = crate::mth::floor(zz + r).max(z_min_raw).min(max_wz);
        if x_min > x_max || y_min > y_max || z_min > z_max {
            continue;
        }
        for x in x_min..=x_max {
            let xd = (x as f64 + 0.5 - xx) / r;
            let xd2 = xd * xd;
            if xd2 >= 1.0 {
                continue;
            }
            let x_off = (x - x_start) as usize;
            let cx = x >> 4;
            let lx = (x & 15) as usize;
            let interior_x = lx > 0 && lx < 15;
            for y in y_min..=y_max {
                let yd = (y as f64 + 0.5 - yy) / r;
                let xy2 = xd2 + yd * yd;
                if xy2 >= 1.0 {
                    continue;
                }
                // Conservative Z-span tightening (`EG3`): widen by 1.0 block so rounding
                // can never drop a valid `xy2 + zd*zd < 1.0` voxel, verified by exact inner check.
                let half_z = (1.0 - xy2).sqrt() * r + 1.0;
                let z_lo = crate::mth::floor(zz - half_z).max(z_min);
                let z_hi = crate::mth::floor(zz + half_z).min(z_max);
                if z_lo > z_hi {
                    continue;
                }
                let xy_off = x_off + ((y - y_start) * size_xz) as usize;
                let sec_idx = ((y - min_wy) >> 4) as usize;
                let ly = (y as usize) & 15;
                let yx_off = (ly << 8) | lx;
                let interior_xy = interior_x && ly > 0 && ly < 15;
                let mut index = xy_off + (z_lo - z_start) as usize * stride_z;
                let mut z = z_lo;
                // 1-entry `(last_raw, target_idx)` cache valid for fixed `y` when targets are deterministic.
                let mut cached_raw = u16::MAX;
                let mut cached_ti = u8::MAX;
                let mut cached_inplace_ok = false;

                if can_inplace && discard_chance <= 0.0 {
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        // Lazy unallocated all-air section skip (`EG3` + `FG8`): zero allocation!
                        if all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none() {
                            let skip = (chunk_z_end - z + 1) as usize;
                            z = chunk_z_end + 1;
                            index += skip * stride_z;
                            continue;
                        }
                        let mut slow_write: Option<(BlockPos, BlockState)> = None;
                        {
                            let sec = region.section_in_region_mut(cx, cz, sec_idx);
                            while z <= chunk_z_end {
                                let word = index >> 6;
                                let bit = 1u64 << (index & 63);
                                if (tested[word] & bit) == 0 {
                                    let zd = (z as f64 + 0.5 - zz) / r;
                                    if xy2 + zd * zd < 1.0 {
                                        tested[word] |= bit;
                                        let slot = yx_off | (((z & 15) as usize) << 4);
                                        let raw = sec[slot];
                                        if all_reject_air && raw == 0 {
                                            z += 1;
                                            index += stride_z;
                                            continue;
                                        }
                                        if all_deterministic && raw == cached_raw {
                                            if cached_ti != u8::MAX {
                                                let state = config.target_states[cached_ti as usize].state;
                                                if cached_inplace_ok {
                                                    sec[slot] = state.0;
                                                    placed += 1;
                                                } else {
                                                    slow_write = Some((BlockPos::new(x, y, z), state));
                                                    z += 1;
                                                    index += stride_z;
                                                    break;
                                                }
                                            }
                                            z += 1;
                                            index += stride_z;
                                            continue;
                                        }
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        let mut matched_ti = u8::MAX;
                                        for (ti, target_state) in config.target_states.iter().enumerate() {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                matched_ti = ti as u8;
                                                break;
                                            }
                                        }
                                        let inplace_ok = if matched_ti != u8::MAX {
                                            HeightmapType::opaque_mask(block_state) == target_masks[matched_ti as usize]
                                                && !block_state.physics().has_block_entity
                                        } else {
                                            false
                                        };
                                        if all_deterministic {
                                            cached_raw = raw;
                                            cached_ti = matched_ti;
                                            cached_inplace_ok = inplace_ok;
                                        }
                                        if matched_ti != u8::MAX {
                                            let state = config.target_states[matched_ti as usize].state;
                                            if inplace_ok {
                                                sec[slot] = state.0;
                                                placed += 1;
                                            } else {
                                                slow_write = Some((ore_pos, state));
                                                z += 1;
                                                index += stride_z;
                                                break;
                                            }
                                        }
                                    }
                                }
                                z += 1;
                                index += stride_z;
                            }
                        }
                        if let Some((ore_pos, state)) = slow_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        }
                    }
                } else if can_inplace {
                    // `discard_chance > 0.0` in-place fast path (`EG3`): interior voxels check
                    // the 6 neighbors directly in `sec` and write in-place; boundary voxels
                    // drop `&mut sec` briefly to query `is_adjacent_to_air_direct`.
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        if all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none() {
                            let skip = (chunk_z_end - z + 1) as usize;
                            z = chunk_z_end + 1;
                            index += skip * stride_z;
                            continue;
                        }
                        let mut boundary_check: Option<(BlockPos, usize, BlockState, usize, bool)> = None;
                        let mut slow_write: Option<(BlockPos, BlockState)> = None;
                        {
                            let sec = region.section_in_region_mut(cx, cz, sec_idx);
                            while z <= chunk_z_end {
                                let word = index >> 6;
                                let bit = 1u64 << (index & 63);
                                if (tested[word] & bit) == 0 {
                                    let zd = (z as f64 + 0.5 - zz) / r;
                                    if xy2 + zd * zd < 1.0 {
                                        tested[word] |= bit;
                                        let lz = (z & 15) as usize;
                                        let slot = yx_off | (lz << 4);
                                        let raw = sec[slot];
                                        if all_reject_air && raw == 0 {
                                            z += 1;
                                            index += stride_z;
                                            continue;
                                        }
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        let interior = interior_xy && lz > 0 && lz < 15;
                                        for (ti, target_state) in config.target_states.iter().enumerate() {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                if should_skip_air_check(random, discard_chance) {
                                                    if HeightmapType::opaque_mask(block_state) == target_masks[ti]
                                                        && !block_state.physics().has_block_entity
                                                    {
                                                        sec[slot] = target_state.state.0;
                                                        placed += 1;
                                                    } else {
                                                        slow_write = Some((ore_pos, target_state.state));
                                                    }
                                                    break;
                                                } else if interior {
                                                    let adj_air = BlockState(sec[slot - 256]).is_air()
                                                        || BlockState(sec[slot + 256]).is_air()
                                                        || BlockState(sec[slot - 16]).is_air()
                                                        || BlockState(sec[slot + 16]).is_air()
                                                        || BlockState(sec[slot - 1]).is_air()
                                                        || BlockState(sec[slot + 1]).is_air();
                                                    if !adj_air {
                                                        if HeightmapType::opaque_mask(block_state) == target_masks[ti]
                                                            && !block_state.physics().has_block_entity
                                                        {
                                                            sec[slot] = target_state.state.0;
                                                            placed += 1;
                                                        } else {
                                                            slow_write = Some((ore_pos, target_state.state));
                                                        }
                                                        break;
                                                    }
                                                } else {
                                                    let inplace_ok = HeightmapType::opaque_mask(block_state)
                                                        == target_masks[ti]
                                                        && !block_state.physics().has_block_entity;
                                                    boundary_check = Some((ore_pos, ti, block_state, slot, inplace_ok));
                                                    break;
                                                }
                                            }
                                        }
                                        if slow_write.is_some() || boundary_check.is_some() {
                                            z += 1;
                                            index += stride_z;
                                            break;
                                        }
                                    }
                                }
                                z += 1;
                                index += stride_z;
                            }
                        }
                        if let Some((ore_pos, state)) = slow_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        } else if let Some((ore_pos, start_ti, block_state, slot, inplace_ok)) = boundary_check {
                            if !region.is_adjacent_to_air_direct(ore_pos) {
                                let state = config.target_states[start_ti].state;
                                if inplace_ok {
                                    region.section_in_region_mut(cx, cz, sec_idx)[slot] = state.0;
                                } else {
                                    region.set_block(ore_pos, state, 2);
                                }
                                placed += 1;
                            } else {
                                // Match vanilla loop: if discarded on `start_ti`, continue testing
                                // remaining target entries at the same voxel.
                                for target_state in &config.target_states[start_ti + 1..] {
                                    if target_state.target.test_at(block_state, ore_pos, random)
                                        && (should_skip_air_check(random, discard_chance)
                                            || !region.is_adjacent_to_air_direct(ore_pos))
                                    {
                                        region.set_block(ore_pos, target_state.state, 2);
                                        placed += 1;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        if all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none() {
                            let skip = (chunk_z_end - z + 1) as usize;
                            z = chunk_z_end + 1;
                            index += skip * stride_z;
                            continue;
                        }
                        let mut pending_write: Option<(BlockPos, BlockState)> = None;
                        {
                            let sec = region.section_in_region(cx, cz, sec_idx);
                            while z <= chunk_z_end {
                                let word = index >> 6;
                                let bit = 1u64 << (index & 63);
                                if (tested[word] & bit) == 0 {
                                    let zd = (z as f64 + 0.5 - zz) / r;
                                    if xy2 + zd * zd < 1.0 {
                                        tested[word] |= bit;
                                        let lz = (z & 15) as usize;
                                        let raw = sec[yx_off | (lz << 4)];
                                        if all_reject_air && raw == 0 {
                                            z += 1;
                                            index += stride_z;
                                            continue;
                                        }
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        for target_state in &config.target_states {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                if should_skip_air_check(random, discard_chance)
                                                    || !region.is_adjacent_to_air_direct(ore_pos)
                                                {
                                                    pending_write = Some((ore_pos, target_state.state));
                                                    break;
                                                }
                                            }
                                        }
                                        if pending_write.is_some() {
                                            z += 1;
                                            index += stride_z;
                                            break;
                                        }
                                    }
                                }
                                z += 1;
                                index += stride_z;
                            }
                        }
                        if let Some((ore_pos, state)) = pending_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        }
                    }
                }
            }
        }
    }
    placed > 0
}
