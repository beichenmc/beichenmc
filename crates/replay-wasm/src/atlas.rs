//! Procedural CC0 16×16 pixel-art texture atlas (`256 × 128` RGBA, 16×8 tiles).
//!
//! Deterministic, zero external copyright dependencies, generated once on WASM
//! init and uploaded straight into a WebGL 2 `RGBA8` texture with `GL_NEAREST`
//! filtering for crisp Minecraft-style pixel art.

pub const TILE_SIZE: usize = 16;
pub const ATLAS_COLS: usize = 16;
pub const ATLAS_ROWS: usize = 8;
pub const ATLAS_W: usize = ATLAS_COLS * TILE_SIZE; // 256
pub const ATLAS_H: usize = ATLAS_ROWS * TILE_SIZE; // 128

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

fn noise_rgb(base: [i32; 3], x: usize, y: usize, seed: u32, amp: i32) -> [u8; 4] {
    let n = (hash2(x as u32, y as u32, seed) & 255) as i32 - 128;
    let d = (n * amp) / 128;
    [
        clamp_u8(base[0] + d),
        clamp_u8(base[1] + d),
        clamp_u8(base[2] + d),
        255,
    ]
}

fn planks_tile(base: [i32; 3], x: usize, y: usize, seed: u32) -> [u8; 4] {
    let seam_y = y % 4 == 0;
    let board = y / 4;
    let seam_x = (x + board * 5) % 16 == 0;
    let grain = ((hash2((x / 2) as u32, y as u32, seed) & 31) as i32) - 16;
    let dark = if seam_y || seam_x { -38 } else if y % 4 == 1 { 10 } else { 0 };
    [
        clamp_u8(base[0] + grain + dark),
        clamp_u8(base[1] + grain + dark),
        clamp_u8(base[2] + grain + dark),
        255,
    ]
}

fn ore_tile(stone_base: [i32; 3], ore_col: [u8; 3], x: usize, y: usize, seed: u32) -> [u8; 4] {
    let h = hash2((x / 2) as u32, (y / 2) as u32, seed);
    let edge = x == 0 || y == 0 || x == 15 || y == 15;
    if !edge && (h % 9 == 0 || (h % 13 == 1 && ((x + y) & 1) == 0)) {
        let j = ((hash2(x as u32, y as u32, seed + 7) & 31) as i32) - 12;
        return [
            clamp_u8(ore_col[0] as i32 + j),
            clamp_u8(ore_col[1] as i32 + j),
            clamp_u8(ore_col[2] as i32 + j),
            255,
        ];
    }
    noise_rgb(stone_base, x, y, 3, 14)
}

/// Generate the full `256 × 128 × 4` RGBA pixel-art texture atlas.
pub fn build_atlas_rgba() -> Vec<u8> {
    let mut buf = vec![0u8; ATLAS_W * ATLAS_H * 4];

    // 0: Grass Top (bright greyscale for vibrant biome tint)
    fill_tile(&mut buf, 0, |x, y| {
        let n = (hash2(x as u32, y as u32, 10) & 63) as i32 - 32;
        let v = clamp_u8(236 + n / 2);
        [v, v, v, 255]
    });

    // 1: Grass Side (dirt + lush grass overhang along top 3-5 px)
    fill_tile(&mut buf, 1, |x, y| {
        let drop = 3 + (hash2(x as u32, 0, 11) % 3) as usize;
        if y < drop {
            noise_rgb([102, 166, 68], x, y, 12, 22)
        } else {
            let mut c = noise_rgb([134, 96, 67], x, y, 13, 20);
            if hash2(x as u32, y as u32, 14) % 11 == 0 {
                c = [154, 150, 144, 255]; // tiny pebble
            }
            c
        }
    });

    // 2: Dirt
    fill_tile(&mut buf, 2, |x, y| {
        if hash2(x as u32, y as u32, 15) % 12 == 0 {
            [150, 146, 140, 255]
        } else {
            noise_rgb([134, 96, 67], x, y, 16, 22)
        }
    });

    // 3: Stone (horizontal grain)
    fill_tile(&mut buf, 3, |x, y| {
        let streak = ((hash2((x / 3) as u32, y as u32, 17) & 31) as i32) - 16;
        let fine = ((hash2(x as u32, y as u32, 18) & 15) as i32) - 8;
        let v = clamp_u8(128 + streak / 2 + fine / 2);
        [v, v, v, 255]
    });

    // 4: Cobblestone (blocky stones with dark mortar)
    fill_tile(&mut buf, 4, |x, y| {
        let row = y / 4;
        let offset = (row * 3) % 5;
        let mortar = y % 4 == 0 || (x + offset) % 5 == 0;
        if mortar {
            noise_rgb([82, 82, 86], x, y, 19, 10)
        } else {
            let cell = hash2(((x + offset) / 5) as u32, row as u32, 20) & 31;
            let b = 114 + cell as i32;
            noise_rgb([b, b, b], x, y, 21, 14)
        }
    });

    // 5: Deepslate
    fill_tile(&mut buf, 5, |x, y| {
        let band = ((hash2((x / 4) as u32, y as u32, 22) & 31) as i32) - 16;
        let v = clamp_u8(74 + band / 2);
        [v, v, clamp_u8(v as i32 + 5), 255]
    });

    // 6: Bedrock
    fill_tile(&mut buf, 6, |x, y| {
        let v = match hash2(x as u32, y as u32, 23) % 5 {
            0 => 28,
            1 => 52,
            2 => 78,
            3 => 104,
            _ => 42,
        };
        [v, v, v, 255]
    });

    // 7: Sand
    fill_tile(&mut buf, 7, |x, y| noise_rgb([224, 214, 162], x, y, 24, 15));

    // 8: Red Sand
    fill_tile(&mut buf, 8, |x, y| noise_rgb([196, 108, 56], x, y, 25, 18));

    // 9: Gravel
    fill_tile(&mut buf, 9, |x, y| {
        let v = match hash2(x as u32, y as u32, 26) % 4 {
            0 => 106,
            1 => 132,
            2 => 152,
            _ => 120,
        };
        [v, v, clamp_u8(v as i32 + 4), 255]
    });

    // 10: Sandstone
    fill_tile(&mut buf, 10, |x, y| {
        if y < 3 {
            noise_rgb([228, 218, 168], x, y, 27, 10)
        } else if y == 3 {
            noise_rgb([188, 174, 122], x, y, 28, 8)
        } else {
            noise_rgb([216, 202, 146], x, y, 29, 14)
        }
    });

    // 11: Terracotta / Clay (greyscale tinted via vertex color)
    fill_tile(&mut buf, 11, |x, y| noise_rgb([228, 224, 220], x, y, 30, 12));

    // 12..15: Planks (Oak, Spruce, Birch, Dark Oak)
    fill_tile(&mut buf, 12, |x, y| planks_tile([168, 132, 82], x, y, 31));
    fill_tile(&mut buf, 13, |x, y| planks_tile([116, 84, 52], x, y, 32));
    fill_tile(&mut buf, 14, |x, y| planks_tile([208, 192, 136], x, y, 33));
    fill_tile(&mut buf, 15, |x, y| planks_tile([76, 52, 30], x, y, 34));

    // 16: Oak Log Side
    fill_tile(&mut buf, 16, |x, y| {
        let ridge = if x % 3 == 0 { -18 } else if x % 3 == 1 { 8 } else { 0 };
        noise_rgb([108 + ridge, 84 + ridge, 54 + ridge], x, y, 35, 14)
    });

    // 17: Log Top (concentric rings)
    fill_tile(&mut buf, 17, |x, y| {
        let dx = (x as i32 - 8).abs().max((y as i32 - 8).abs());
        if dx >= 7 {
            noise_rgb([96, 74, 46], x, y, 36, 10)
        } else if dx % 2 == 0 {
            noise_rgb([162, 130, 84], x, y, 37, 10)
        } else {
            noise_rgb([192, 160, 110], x, y, 38, 10)
        }
    });

    // 18: Birch Log Side
    fill_tile(&mut buf, 18, |x, y| {
        let knot = hash2((x / 3) as u32, y as u32, 39) % 13 == 0;
        if knot {
            noise_rgb([56, 54, 52], x, y, 40, 10)
        } else {
            noise_rgb([226, 224, 218], x, y, 41, 10)
        }
    });

    // 19: Dark / Spruce Log Side
    fill_tile(&mut buf, 19, |x, y| {
        let ridge = if x % 3 == 0 { -14 } else { 6 };
        noise_rgb([66 + ridge, 48 + ridge, 30 + ridge], x, y, 42, 12)
    });

    // 20: Leaves (cutout alpha, bright greyscale for biome foliage tint)
    fill_tile(&mut buf, 20, |x, y| {
        let h = hash2(x as u32, y as u32, 43);
        if h % 5 == 0 {
            [0, 0, 0, 0]
        } else {
            let v = clamp_u8(216 + ((h & 63) as i32) - 24);
            [v, v, v, 255]
        }
    });

    // 21: Cherry Leaves (soft pink petals)
    fill_tile(&mut buf, 21, |x, y| {
        let h = hash2(x as u32, y as u32, 44);
        if h % 5 == 0 {
            [0, 0, 0, 0]
        } else {
            noise_rgb([244, 178, 206], x, y, 45, 20)
        }
    });

    // 22: Water (translucent greyscale-blue wave ripples for biome water tint)
    fill_tile(&mut buf, 22, |x, y| {
        let wave = if (x + y * 2) % 7 == 0 { 24 } else { 0 };
        let v = clamp_u8(196 + wave + ((hash2(x as u32, y as u32, 46) & 15) as i32) - 8);
        [v, v, v, 188]
    });

    // 23: Lava (glowing molten magma cells)
    fill_tile(&mut buf, 23, |x, y| {
        let h = hash2((x / 2) as u32, (y / 2) as u32, 47) % 5;
        match h {
            0 => [252, 220, 76, 255],
            1 => [244, 148, 32, 255],
            2 => [220, 82, 20, 255],
            _ => noise_rgb([234, 114, 26], x, y, 48, 20),
        }
    });

    // 24: Snow
    fill_tile(&mut buf, 24, |x, y| noise_rgb([242, 248, 252], x, y, 49, 8));

    // 25: Ice (translucent frosty cyan)
    fill_tile(&mut buf, 25, |x, y| {
        let streak = if (x + y) % 8 == 0 { 26 } else { 0 };
        [
            clamp_u8(152 + streak),
            clamp_u8(202 + streak),
            clamp_u8(248 + streak / 2),
            210,
        ]
    });

    // 26: Obsidian
    fill_tile(&mut buf, 26, |x, y| {
        let vein = hash2(x as u32, y as u32, 50) % 9 == 0;
        if vein {
            [74, 46, 112, 255]
        } else {
            noise_rgb([26, 18, 38], x, y, 51, 14)
        }
    });

    // 27..31: Ores
    fill_tile(&mut buf, 27, |x, y| ore_tile([128, 128, 128], [32, 32, 36], x, y, 52));
    fill_tile(&mut buf, 28, |x, y| ore_tile([128, 128, 128], [216, 178, 148], x, y, 53));
    fill_tile(&mut buf, 29, |x, y| ore_tile([128, 128, 128], [248, 214, 62], x, y, 54));
    fill_tile(&mut buf, 30, |x, y| ore_tile([128, 128, 128], [72, 232, 224], x, y, 55));
    fill_tile(&mut buf, 31, |x, y| ore_tile([128, 128, 128], [235, 235, 235], x, y, 56));

    // 32: Crafting Table Top (3x3 grid)
    fill_tile(&mut buf, 32, |x, y| {
        let border = x == 0 || y == 0 || x == 15 || y == 15;
        let grid = !border && (x == 5 || x == 10 || y == 5 || y == 10);
        if border {
            noise_rgb([116, 74, 44], x, y, 57, 10)
        } else if grid {
            [72, 48, 28, 255]
        } else {
            noise_rgb([178, 122, 74], x, y, 58, 12)
        }
    });

    // 33: Crafting Table Side
    fill_tile(&mut buf, 33, |x, y| {
        if y < 3 {
            noise_rgb([138, 88, 52], x, y, 59, 10)
        } else if (x == 4 || x == 5) && (5..12).contains(&y) {
            [176, 182, 190, 255] // tool blade
        } else {
            planks_tile([162, 120, 74], x, y, 60)
        }
    });

    // 34: Furnace Front
    fill_tile(&mut buf, 34, |x, y| {
        let hearth = (4..12).contains(&x) && (9..14).contains(&y);
        let slot = (4..12).contains(&x) && (3..6).contains(&y);
        if hearth || slot {
            [36, 36, 40, 255]
        } else {
            noise_rgb([124, 124, 128], x, y, 61, 14)
        }
    });

    // 35: Chest Front
    fill_tile(&mut buf, 35, |x, y| {
        let border = x == 0 || y == 0 || x == 15 || y == 15;
        let latch = (7..=8).contains(&x) && (5..=8).contains(&y);
        let seam = y == 5;
        if latch {
            [224, 218, 198, 255]
        } else if border || seam {
            [68, 48, 24, 255]
        } else {
            noise_rgb([178, 126, 48], x, y, 62, 14)
        }
    });

    // 36: TNT Side
    fill_tile(&mut buf, 36, |x, y| {
        if (5..11).contains(&y) {
            // Crisp dark stripe + white label band
            let text = y == 7 || y == 8;
            if text && (x == 3 || x == 4 || x == 7 || x == 8 || x == 11 || x == 12) {
                [28, 28, 32, 255]
            } else {
                [238, 238, 238, 255]
            }
        } else {
            let stripe = if x % 3 == 0 { -22 } else { 0 };
            noise_rgb([214 + stripe, 52 + stripe / 2, 42 + stripe / 2], x, y, 63, 12)
        }
    });

    // 37: TNT Top
    fill_tile(&mut buf, 37, |x, y| {
        let fuse = (6..10).contains(&x) && (6..10).contains(&y);
        if fuse {
            [52, 50, 48, 255]
        } else if (x % 4 == 0) || (y % 4 == 0) {
            [156, 36, 30, 255]
        } else {
            noise_rgb([214, 54, 44], x, y, 64, 10)
        }
    });

    // 38: Cobweb (cutout diagonal web strands)
    fill_tile(&mut buf, 38, |x, y| {
        let d1 = x == y || x + y == 15;
        let ring = ((x as i32 - 8).abs() + (y as i32 - 8).abs()) % 5 == 0;
        let mid = x == 8 || y == 8;
        if d1 || ring || mid {
            [236, 240, 246, 235]
        } else {
            [0, 0, 0, 0]
        }
    });

    // 39: Glass (translucent frame + diagonal sheen)
    fill_tile(&mut buf, 39, |x, y| {
        let border = x == 0 || y == 0 || x == 15 || y == 15;
        let sheen = (x == 3 && y == 4) || (x == 4 && y == 3) || (x == 11 && y == 12);
        if border {
            [225, 240, 248, 220]
        } else if sheen {
            [248, 252, 255, 190]
        } else {
            [215, 236, 246, 62]
        }
    });

    // 40: Wool (woven texture, tinted via vertex color)
    fill_tile(&mut buf, 40, |x, y| {
        let weave = if ((x + y) & 1) == 0 { 10 } else { -10 };
        noise_rgb([234 + weave, 234 + weave, 234 + weave], x, y, 65, 12)
    });

    // 41: Bricks / Stone Bricks (tinted via vertex color)
    fill_tile(&mut buf, 41, |x, y| {
        let row = y / 4;
        let off = if row % 2 == 0 { 0 } else { 4 };
        let mortar = y % 4 == 0 || (x + off) % 8 == 0;
        if mortar {
            [176, 176, 176, 255]
        } else {
            noise_rgb([232, 232, 232], x, y, 66, 14)
        }
    });

    // 42: Netherrack
    fill_tile(&mut buf, 42, |x, y| noise_rgb([120, 52, 52], x, y, 67, 26));

    // 43: Soul Sand
    fill_tile(&mut buf, 43, |x, y| noise_rgb([84, 66, 54], x, y, 68, 20));

    // 44: Basalt / Blackstone
    fill_tile(&mut buf, 44, |x, y| {
        let ridge = if x % 4 == 0 { -16 } else { 6 };
        noise_rgb([74 + ridge, 74 + ridge, 82 + ridge], x, y, 69, 14)
    });

    // 45: End Stone
    fill_tile(&mut buf, 45, |x, y| noise_rgb([224, 226, 172], x, y, 70, 20));

    // 46: Glowstone / Emissive crystal
    fill_tile(&mut buf, 46, |x, y| {
        let bright = hash2((x / 2) as u32, (y / 2) as u32, 71) % 3 == 0;
        if bright {
            [255, 240, 172, 255]
        } else {
            noise_rgb([214, 166, 82], x, y, 72, 24)
        }
    });

    // 47: Cross Plant / Tall Grass / Flowers (cutout blades, tinted via vertex/biome)
    fill_tile(&mut buf, 47, |x, y| {
        let blade = y >= 4
            && ((x == 3 || x == 6 || x == 9 || x == 12)
                || (y >= 8 && (x == 4 || x == 7 || x == 10 || x == 13)));
        if blade {
            let v = clamp_u8(190 + (16 - y as i32) * 3);
            [v, v, v, 255]
        } else {
            [0, 0, 0, 0]
        }
    });

    // 48: Fire / Torch flame (cutout emissive)
    fill_tile(&mut buf, 48, |x, y| {
        let dist = (x as i32 - 8).abs();
        let height_ok = y >= 3 && dist <= (y as i32 / 2).min(5);
        if height_ok {
            if dist <= 1 && y >= 7 {
                [255, 244, 140, 255]
            } else if dist <= 3 {
                [255, 152, 34, 255]
            } else {
                [228, 66, 22, 235]
            }
        } else {
            [0, 0, 0, 0]
        }
    });

    // 49: Generic Solid Noise (greyscale, multiplied by exact vanilla map_color)
    fill_tile(&mut buf, 49, |x, y| {
        let edge = if x == 0 || y == 0 || x == 15 || y == 15 { -8 } else { 0 };
        noise_rgb([234 + edge, 234 + edge, 234 + edge], x, y, 73, 14)
    });

    // 50: Moss
    fill_tile(&mut buf, 50, |x, y| noise_rgb([96, 134, 52], x, y, 74, 24));

    // 51: Podzol Side
    fill_tile(&mut buf, 51, |x, y| {
        if y < 4 {
            noise_rgb([126, 78, 34], x, y, 75, 18)
        } else {
            noise_rgb([134, 96, 67], x, y, 76, 18)
        }
    });

    // 52: Mycelium Top
    fill_tile(&mut buf, 52, |x, y| noise_rgb([116, 102, 114], x, y, 77, 20));

    // 53: Snowy Grass Side
    fill_tile(&mut buf, 53, |x, y| {
        let drop = 4 + (hash2(x as u32, 0, 78) % 3) as usize;
        if y < drop {
            noise_rgb([242, 248, 252], x, y, 79, 8)
        } else {
            noise_rgb([134, 96, 67], x, y, 80, 18)
        }
    });

    // 54: Nether Bricks
    fill_tile(&mut buf, 54, |x, y| {
        let row = y / 4;
        let off = if row % 2 == 0 { 0 } else { 4 };
        if y % 4 == 0 || (x + off) % 8 == 0 {
            [36, 18, 22, 255]
        } else {
            noise_rgb([62, 32, 38], x, y, 81, 10)
        }
    });

    // 55: Prismarine
    fill_tile(&mut buf, 55, |x, y| noise_rgb([98, 166, 152], x, y, 82, 24));

    // 56: Bookshelf
    fill_tile(&mut buf, 56, |x, y| {
        if y < 2 || y >= 14 || y == 7 || y == 8 {
            planks_tile([168, 132, 82], x, y, 83)
        } else {
            match (x / 3 + y / 8) % 4 {
                0 => [186, 54, 48, 255],
                1 => [52, 116, 178, 255],
                2 => [78, 150, 72, 255],
                _ => [210, 178, 120, 255],
            }
        }
    });

    // 57: Anvil / Enchanting
    fill_tile(&mut buf, 57, |x, y| noise_rgb([74, 74, 82], x, y, 84, 14));

    // 58..66: Cave stones & deepslate variants (overridden by official 26.3 PNGs on load)
    fill_tile(&mut buf, 58, |x, y| noise_rgb([108, 110, 102], x, y, 85, 16)); // Tuff
    fill_tile(&mut buf, 59, |x, y| noise_rgb([154, 108, 92], x, y, 86, 18));  // Granite
    fill_tile(&mut buf, 60, |x, y| noise_rgb([188, 188, 192], x, y, 87, 22)); // Diorite
    fill_tile(&mut buf, 61, |x, y| noise_rgb([136, 136, 138], x, y, 88, 16)); // Andesite
    fill_tile(&mut buf, 62, |x, y| noise_rgb([224, 224, 220], x, y, 89, 10)); // Calcite
    fill_tile(&mut buf, 63, |x, y| noise_rgb([136, 112, 96], x, y, 90, 16));  // Dripstone
    fill_tile(&mut buf, 64, |x, y| noise_rgb([142, 98, 196], x, y, 91, 22));  // Amethyst
    fill_tile(&mut buf, 65, |x, y| noise_rgb([74, 74, 82], x, y, 92, 18));    // Cobbled Deepslate
    fill_tile(&mut buf, 66, |x, y| noise_rgb([82, 82, 90], x, y, 93, 16));    // Deepslate Top

    // 67..77: Stone & Deepslate ores (neutral rock + ore flecks)
    let ore_tile = |buf: &mut [u8], tile: usize, rock: [i32; 3], fleck: [u8; 3], seed: u32| {
        fill_tile(buf, tile, |x, y| {
            if hash2(x as u32, y as u32, seed) % 9 == 0 {
                [fleck[0], fleck[1], fleck[2], 255]
            } else {
                noise_rgb(rock, x, y, seed + 1, 16)
            }
        });
    };
    ore_tile(&mut buf, 67, [126, 126, 128], [216, 36, 36], 94);  // Redstone ore
    ore_tile(&mut buf, 68, [126, 126, 128], [46, 90, 210], 96);  // Lapis ore
    ore_tile(&mut buf, 69, [126, 126, 128], [212, 118, 76], 98); // Copper ore
    ore_tile(&mut buf, 70, [76, 76, 84], [30, 30, 34], 100);     // Deepslate coal
    ore_tile(&mut buf, 71, [76, 76, 84], [212, 178, 152], 102);  // Deepslate iron
    ore_tile(&mut buf, 72, [76, 76, 84], [244, 206, 62], 104);   // Deepslate gold
    ore_tile(&mut buf, 73, [76, 76, 84], [74, 232, 224], 106);   // Deepslate diamond
    ore_tile(&mut buf, 74, [76, 76, 84], [46, 214, 102], 108);   // Deepslate emerald
    ore_tile(&mut buf, 75, [76, 76, 84], [216, 36, 36], 110);    // Deepslate redstone
    ore_tile(&mut buf, 76, [76, 76, 84], [46, 90, 210], 112);    // Deepslate lapis
    ore_tile(&mut buf, 77, [76, 76, 84], [212, 118, 76], 114);   // Deepslate copper

    // 78: Glow lichen (lacy cutout tendrils)
    fill_tile(&mut buf, 78, |x, y| {
        if hash2(x as u32, y as u32, 116) % 4 == 0 {
            noise_rgb([126, 168, 150], x, y, 117, 14)
        } else {
            [0, 0, 0, 0]
        }
    });
    // 79: Sculk
    fill_tile(&mut buf, 79, |x, y| noise_rgb([14, 34, 42], x, y, 118, 16));
    // 80: Sculk vein (cutout)
    fill_tile(&mut buf, 80, |x, y| {
        if hash2(x as u32, y as u32, 119) % 3 == 0 {
            noise_rgb([16, 88, 102], x, y, 120, 14)
        } else {
            [0, 0, 0, 0]
        }
    });
    // 81: Magma block
    fill_tile(&mut buf, 81, |x, y| {
        if hash2(x as u32, y as u32, 121) % 3 == 0 {
            [236, 132, 34, 255]
        } else {
            noise_rgb([62, 28, 24], x, y, 122, 12)
        }
    });

    // 82..117: Dedicated Nether CC0 fallbacks (overridden by official 26.3 PNGs on load)
    fill_tile(&mut buf, 82, |x, y| noise_rgb([138, 36, 42], x, y, 123, 22));  // Crimson nylium top
    fill_tile(&mut buf, 83, |x, y| {
        if y < 5 { noise_rgb([138, 36, 42], x, y, 124, 18) } else { noise_rgb([104, 42, 42], x, y, 125, 18) }
    });
    fill_tile(&mut buf, 84, |x, y| noise_rgb([42, 136, 126], x, y, 126, 22)); // Warped nylium top
    fill_tile(&mut buf, 85, |x, y| {
        if y < 5 { noise_rgb([42, 136, 126], x, y, 127, 18) } else { noise_rgb([104, 42, 42], x, y, 128, 18) }
    });
    ore_tile(&mut buf, 86, [104, 42, 42], [244, 206, 62], 129);  // Nether gold ore
    ore_tile(&mut buf, 87, [104, 42, 42], [235, 228, 218], 131); // Nether quartz ore
    fill_tile(&mut buf, 88, |x, y| noise_rgb([102, 78, 70], x, y, 133, 18));  // Ancient debris side
    fill_tile(&mut buf, 89, |x, y| noise_rgb([96, 72, 66], x, y, 134, 16));   // Ancient debris top
    fill_tile(&mut buf, 90, |x, y| noise_rgb([46, 42, 50], x, y, 135, 16));   // Blackstone
    fill_tile(&mut buf, 91, |x, y| noise_rgb([52, 48, 56], x, y, 136, 14));   // Blackstone top
    ore_tile(&mut buf, 92, [46, 42, 50], [238, 192, 52], 137);                // Gilded blackstone
    fill_tile(&mut buf, 93, |x, y| noise_rgb([54, 50, 60], x, y, 139, 12));   // Polished blackstone bricks
    fill_tile(&mut buf, 94, |x, y| noise_rgb([78, 60, 48], x, y, 140, 16));   // Soul soil
    fill_tile(&mut buf, 95, |x, y| noise_rgb([84, 84, 90], x, y, 141, 18));   // Basalt top
    fill_tile(&mut buf, 96, |x, y| noise_rgb([124, 14, 18], x, y, 142, 22));  // Nether wart block
    fill_tile(&mut buf, 97, |x, y| noise_rgb([22, 128, 124], x, y, 143, 22)); // Warped wart block
    fill_tile(&mut buf, 98, |x, y| noise_rgb([114, 42, 64], x, y, 144, 18));  // Crimson stem
    fill_tile(&mut buf, 99, |x, y| noise_rgb([128, 54, 76], x, y, 145, 14));  // Crimson stem top
    fill_tile(&mut buf, 100, |x, y| noise_rgb([44, 114, 112], x, y, 146, 18)); // Warped stem
    fill_tile(&mut buf, 101, |x, y| noise_rgb([58, 132, 128], x, y, 147, 14)); // Warped stem top
    fill_tile(&mut buf, 102, |x, y| noise_rgb([244, 164, 72], x, y, 148, 22)); // Shroomlight
    fill_tile(&mut buf, 103, |x, y| {
        if hash2(x as u32, y as u32, 149) % 7 == 0 { [146, 46, 224, 255] } else { noise_rgb([28, 18, 42], x, y, 150, 12) }
    }); // Crying obsidian
    fill_tile(&mut buf, 104, |x, y| noise_rgb([224, 218, 198], x, y, 151, 12)); // Bone side
    fill_tile(&mut buf, 105, |x, y| noise_rgb([214, 208, 188], x, y, 152, 12)); // Bone top
    let cutout_plant = |buf: &mut [u8], tile: usize, col: [i32; 3], seed: u32| {
        fill_tile(buf, tile, |x, y| {
            if y > 5 && hash2(x as u32, y as u32, seed) % 3 == 0 {
                noise_rgb(col, x, y, seed + 1, 18)
            } else {
                [0, 0, 0, 0]
            }
        });
    };
    cutout_plant(&mut buf, 106, [154, 34, 48], 153);  // Crimson roots
    cutout_plant(&mut buf, 107, [36, 154, 138], 155); // Warped roots
    cutout_plant(&mut buf, 108, [172, 42, 42], 157);  // Crimson fungus
    cutout_plant(&mut buf, 109, [42, 168, 148], 159); // Warped fungus
    cutout_plant(&mut buf, 110, [138, 24, 34], 161);  // Weeping vines
    cutout_plant(&mut buf, 111, [34, 158, 142], 163); // Twisting vines
    cutout_plant(&mut buf, 112, [68, 222, 242], 165); // Soul fire
    cutout_plant(&mut buf, 113, [154, 118, 86], 167); // Brown mushroom
    cutout_plant(&mut buf, 114, [196, 46, 42], 169);  // Red mushroom
    fill_tile(&mut buf, 115, |x, y| planks_tile([116, 48, 72], x, y, 171)); // Crimson planks
    fill_tile(&mut buf, 116, |x, y| planks_tile([46, 116, 112], x, y, 172)); // Warped planks
    fill_tile(&mut buf, 117, |x, y| noise_rgb([84, 22, 28], x, y, 173, 14)); // Red nether bricks

    // 118: Monster Spawner (cutout dark steel-blue iron cage with transparent gaps)
    fill_tile(&mut buf, 118, |x, y| {
        let outer = x <= 1 || x >= 14 || y <= 1 || y >= 14;
        let bars = (x == 5 || x == 10 || y == 5 || y == 10) && (x >= 1 && x <= 14 && y >= 1 && y <= 14);
        let center_hub = (6..=9).contains(&x) && (6..=9).contains(&y) && (x == 6 || x == 9 || y == 6 || y == 9);
        if outer || bars || center_hub {
            let rivet = (x == 1 || x == 14) && (y == 1 || y == 14);
            if rivet {
                [88, 108, 128, 255]
            } else {
                noise_rgb([36, 48, 62], x, y, 174, 14)
            }
        } else {
            [0, 0, 0, 0]
        }
    });

    // 119: Trial Spawner Side (oxidized copper & dark iron cage)
    fill_tile(&mut buf, 119, |x, y| {
        let outer = x <= 1 || x >= 14 || y <= 1 || y >= 14;
        let bars = x == 5 || x == 10 || y == 5 || y == 10;
        if outer {
            noise_rgb([138, 84, 58], x, y, 175, 16)
        } else if bars {
            noise_rgb([46, 58, 70], x, y, 176, 12)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 120: Trial Spawner Top (iron & copper grate)
    fill_tile(&mut buf, 120, |x, y| {
        let outer = x <= 1 || x >= 14 || y <= 1 || y >= 14;
        let grate = (x + y) % 3 == 0 || x == 7 || x == 8 || y == 7 || y == 8;
        if outer {
            noise_rgb([138, 84, 58], x, y, 177, 14)
        } else if grate {
            noise_rgb([52, 64, 76], x, y, 178, 12)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 121: Leaf Litter (cutout scattered dry autumn leaves on transparent background)
    fill_tile(&mut buf, 121, |x, y| {
        let h = hash2((x / 2) as u32, (y / 2) as u32, 179);
        if h % 4 == 0 {
            noise_rgb([196, 176, 152], x, y, 180, 24)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 122: Wildflowers (cutout meadow flowers on transparent background)
    fill_tile(&mut buf, 122, |x, y| {
        let h = hash2((x / 2) as u32, (y / 2) as u32, 181);
        if h % 7 == 0 {
            [248, 226, 98, 255]
        } else if h % 9 == 1 {
            [245, 248, 252, 255]
        } else if h % 5 == 2 {
            noise_rgb([74, 134, 48], x, y, 182, 16)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 123: Pink Petals (cutout cherry blossom petals on transparent background)
    fill_tile(&mut buf, 123, |x, y| {
        let h = hash2((x / 2) as u32, (y / 2) as u32, 183);
        if h % 5 == 0 {
            noise_rgb([244, 176, 206], x, y, 184, 18)
        } else if h % 11 == 1 {
            noise_rgb([78, 136, 52], x, y, 185, 14)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 124: Podzol Top (warm pine-needle forest floor)
    fill_tile(&mut buf, 124, |x, y| {
        if hash2(x as u32, y as u32, 186) % 5 == 0 {
            noise_rgb([142, 92, 42], x, y, 187, 18)
        } else {
            noise_rgb([102, 68, 36], x, y, 188, 18)
        }
    });

    // 125: Dirt Path Top (compacted golden-brown path)
    fill_tile(&mut buf, 125, |x, y| noise_rgb([162, 136, 84], x, y, 189, 16));

    // 126: Coarse Dirt (pebbly darker dirt)
    fill_tile(&mut buf, 126, |x, y| {
        if hash2(x as u32, y as u32, 190) % 7 == 0 {
            [114, 108, 102, 255]
        } else {
            noise_rgb([118, 84, 58], x, y, 191, 20)
        }
    });

    // 127: Lily Pad (cutout notched disc on transparent background)
    fill_tile(&mut buf, 127, |x, y| {
        let dx = x as i32 - 7;
        let dy = y as i32 - 7;
        let in_disc = dx * dx + dy * dy <= 44;
        let notch = dx > 1 && dy.abs() <= 1;
        if in_disc && !notch {
            noise_rgb([182, 212, 152], x, y, 192, 14)
        } else {
            [0, 0, 0, 0]
        }
    });

    buf
}
