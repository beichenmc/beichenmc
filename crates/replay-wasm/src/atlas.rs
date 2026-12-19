//! Procedural CC0 16×16 fallback texture atlas (`1024 × 512` RGBA, 64×32 = 2,048 tiles).
//!
//! Deterministic, zero external copyright dependencies, generated once on WASM
//! init and painted with per-tile `map_color` fallbacks after `load_blocks_json`
//! runs. The browser viewer overlays all official Minecraft 26.4 textures from
//! Mojang's `client.jar` client-side onto the exact same `64×32` grid.

pub const TILE_SIZE: usize = 16;
pub const ATLAS_COLS: usize = 64;
pub const ATLAS_ROWS: usize = 32;
pub const ATLAS_MAX_TILES: usize = ATLAS_COLS * ATLAS_ROWS; // 2048
pub const ATLAS_W: usize = ATLAS_COLS * TILE_SIZE; // 1024
pub const ATLAS_H: usize = ATLAS_ROWS * TILE_SIZE; // 512

#[inline]
fn hash2(x: u32, y: u32, seed: u32) -> u32 {
    let mut h = x
        .wrapping_mul(374761393)
        .wrapping_add(y.wrapping_mul(668265263))
        .wrapping_add(seed.wrapping_mul(1442695041));
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^ (h >> 16)
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn fill_tile(buf: &mut [u8], tile: usize, mut f: impl FnMut(usize, usize) -> [u8; 4]) {
    if tile >= ATLAS_MAX_TILES {
        return;
    }
    let tx = (tile % ATLAS_COLS) * TILE_SIZE;
    let ty = (tile / ATLAS_COLS) * TILE_SIZE;
    for y in 0..TILE_SIZE {
        for x in 0..TILE_SIZE {
            let c = f(x, y);
            let idx = ((ty + y) * ATLAS_W + (tx + x)) * 4;
            buf[idx..idx + 4].copy_from_slice(&c);
        }
    }
}

fn noise_rgb(base: [i32; 3], x: usize, y: usize, seed: u32, amp: i32, alpha: u8) -> [u8; 4] {
    let n = (hash2(x as u32, y as u32, seed) & 255) as i32 - 128;
    let d = (n * amp) / 128;
    [
        clamp_u8(base[0] + d),
        clamp_u8(base[1] + d),
        clamp_u8(base[2] + d),
        alpha,
    ]
}

/// Build the initial `1024×512` RGBA fallback atlas before `load_blocks_json` /
/// client-side Mojang 26.4 texture extraction completes.
pub fn build_atlas_rgba() -> Vec<u8> {
    let mut buf = vec![0u8; ATLAS_W * ATLAS_H * 4];
    // Pre-fill all slots with subtle neutral noise so any unpopulated slot is still valid
    for t in 0..ATLAS_MAX_TILES {
        fill_tile(&mut buf, t, |x, y| {
            noise_rgb([214, 214, 214], x, y, (t as u32).wrapping_add(17), 16, 255)
        });
    }
    // Tile 0: grass_block_top (grayscale for biome tinting)
    fill_tile(&mut buf, 0, |x, y| noise_rgb([188, 188, 188], x, y, 1, 22, 255));
    // Tile 1: grass_block_side (dirt with green top fringe)
    fill_tile(&mut buf, 1, |x, y| {
        let fringe = 3 + (hash2(x as u32, 0, 2) % 3) as usize;
        if y < fringe {
            noise_rgb([116, 178, 72], x, y, 3, 20, 255)
        } else {
            noise_rgb([134, 96, 67], x, y, 4, 20, 255)
        }
    });
    // Tile 2: water_still (translucent ripple)
    fill_tile(&mut buf, 2, |x, y| {
        let wave = if (x + y * 2) % 6 == 0 { 16 } else { -6 };
        [
            clamp_u8(206 + wave),
            clamp_u8(220 + wave),
            clamp_u8(248 + wave),
            170,
        ]
    });
    // Tile 3: neutral fallback noise
    fill_tile(&mut buf, 3, |x, y| noise_rgb([224, 224, 224], x, y, 99, 14, 255));
    buf
}

/// Paint procedural CC0 fallback tiles for dynamically registered `blocks.json` tiles
/// using each tile's representative RGB so even before the Mojang 26.4 JAR slice
/// finishes downloading, every block has its true color and crisp pixel texture.
pub fn paint_dynamic_fallbacks(buf: &mut [u8], tile_rgbs: &[[u8; 3]]) {
    if buf.len() < ATLAS_W * ATLAS_H * 4 {
        return;
    }
    for (idx, rgb) in tile_rgbs.iter().enumerate().skip(4) {
        if idx >= ATLAS_MAX_TILES {
            break;
        }
        let base = [rgb[0] as i32, rgb[1] as i32, rgb[2] as i32];
        fill_tile(buf, idx, |x, y| {
            noise_rgb(base, x, y, (idx as u32).wrapping_mul(31) ^ 0x5A17, 18, 255)
        });
    }
}
