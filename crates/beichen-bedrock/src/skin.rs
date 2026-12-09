//! Pure-Rust Mojang Java Edition skin decoder & in-memory cache (`JavaSkinCache`).
//!
//! - Parses Java `GameProfile` `"textures"` base64 property JSON (`textures.SKIN.url`,
//!   `textures.SKIN.metadata.model == "slim"`, `textures.CAPE.url`).
//! - Decodes standard 8-bit PNG images (RGBA, RGB, Grayscale, Grayscale+Alpha, Indexed PLTE;
//!   all 5 PNG scanline filters 0..=4; 64×64 and legacy 64×32 upgraded to 64×64) using only
//!   `flate2` + `crc32fast` (ZERO C dependencies!).
//! - Provides deterministic Steve (`wide`) / Alex (`slim`) 64×64 RGBA fallbacks when a skin URL
//!   has not yet been fetched or fails to decode.

use std::io::Read;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use flate2::read::ZlibDecoder;
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use uuid::Uuid;

use crate::auth::BedrockSkin;

/// Parsed Mojang `"textures"` property JSON from a Java `GameProfile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaTextureInfo {
    pub skin_url: Option<String>,
    pub slim: bool,
    pub cape_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MojangTexturesPayload {
    #[serde(default)]
    textures: MojangTexturesMap,
}

#[derive(Debug, Default, Deserialize)]
struct MojangTexturesMap {
    #[serde(rename = "SKIN", default)]
    skin: Option<MojangSkinEntry>,
    #[serde(rename = "CAPE", default)]
    cape: Option<MojangCapeEntry>,
}

#[derive(Debug, Deserialize)]
struct MojangSkinEntry {
    #[serde(default)]
    url: String,
    #[serde(default)]
    metadata: Option<MojangSkinMetadata>,
}

#[derive(Debug, Deserialize)]
struct MojangSkinMetadata {
    #[serde(default)]
    model: String,
}

#[derive(Debug, Deserialize)]
struct MojangCapeEntry {
    #[serde(default)]
    url: String,
}

/// Parse a base64-encoded Mojang `"textures"` GameProfile property value into [`JavaTextureInfo`].
pub fn parse_mojang_textures_property(base64_value: &str) -> Result<JavaTextureInfo> {
    let trimmed = base64_value.trim();
    let decoded = STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .map_err(|e| anyhow!("invalid base64 in textures property: {e}"))?;
    let parsed: MojangTexturesPayload = serde_json::from_slice(&decoded)
        .map_err(|e| anyhow!("invalid Mojang textures JSON: {e}"))?;
    let (skin_url, slim) = match parsed.textures.skin {
        Some(s) if !s.url.is_empty() => {
            let is_slim = s
                .metadata
                .as_ref()
                .is_some_and(|m| m.model.eq_ignore_ascii_case("slim"));
            (Some(s.url), is_slim)
        }
        _ => (None, false),
    };
    let cape_url = parsed
        .textures
        .cape
        .and_then(|c| if c.url.is_empty() { None } else { Some(c.url) });
    Ok(JavaTextureInfo {
        skin_url,
        slim,
        cape_url,
    })
}

/// Decoded RGBA image buffer (`width * height * 4` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Minimal pure-Rust PNG -> RGBA8 decoder supporting non-interlaced 8-bit PNGs
/// (color types 0=Gray, 2=RGB, 3=Indexed PLTE+tRNS, 4=GrayAlpha, 6=RGBA; filters 0..=4).
pub fn decode_png_to_rgba(png: &[u8]) -> Result<DecodedRgba> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if png.len() < 8 || png[..8] != PNG_SIG {
        bail!("invalid PNG signature");
    }
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat = Vec::new();

    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let ctype = &png[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(len);
        if data_end + 4 > png.len() {
            bail!("truncated PNG chunk");
        }
        let data = &png[data_start..data_end];
        pos = data_end + 4; // skip 4-byte CRC

        match ctype {
            b"IHDR" => {
                if data.len() < 13 {
                    bail!("truncated PNG IHDR");
                }
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                let bit_depth = data[8];
                color_type = data[9];
                let interlace = data[12];
                if width == 0 || height == 0 || width > 512 || height > 512 {
                    bail!("PNG skin dimensions out of bounds: {width}x{height}");
                }
                if bit_depth != 8 {
                    bail!("unsupported PNG bit depth {bit_depth} (expected 8)");
                }
                if interlace != 0 {
                    bail!("interlaced PNGs are not supported");
                }
            }
            b"PLTE" => {
                for chunk in data.chunks_exact(3) {
                    palette.push([chunk[0], chunk[1], chunk[2]]);
                }
            }
            b"tRNS" => {
                trns.extend_from_slice(data);
            }
            b"IDAT" => {
                if idat.len().saturating_add(data.len()) > 2 * 1024 * 1024 {
                    bail!("PNG IDAT exceeds 2 MiB limit");
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if width == 0 || height == 0 || idat.is_empty() {
        bail!("PNG missing IHDR or IDAT");
    }

    let bpp: usize = match color_type {
        0 => 1, // Grayscale
        2 => 3, // RGB
        3 => 1, // Indexed
        4 => 2, // Grayscale + Alpha
        6 => 4, // RGBA
        other => bail!("unsupported PNG color type {other}"),
    };
    let stride = (width as usize) * bpp;
    let expected_raw = (height as usize) * (stride + 1);

    let mut dec = ZlibDecoder::new(idat.as_slice());
    let mut raw = Vec::with_capacity(expected_raw.min(2 * 1024 * 1024));
    dec.by_ref()
        .take((expected_raw + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| anyhow!("PNG zlib inflate failed: {e}"))?;
    if raw.len() < expected_raw {
        bail!(
            "PNG decompressed data too short ({} < {expected_raw})",
            raw.len()
        );
    }

    let mut prev = vec![0u8; stride];
    let mut curr = vec![0u8; stride];
    let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);

    for row in 0..(height as usize) {
        let row_start = row * (stride + 1);
        let filter = raw[row_start];
        let src = &raw[row_start + 1..row_start + 1 + stride];

        for i in 0..stride {
            let x = src[i];
            let a = if i >= bpp { curr[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            curr[i] = match filter {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => x.wrapping_add(((u16::from(a) + u16::from(b)) >> 1) as u8),
                4 => x.wrapping_add(paeth_predictor(a, b, c)),
                other => bail!("invalid PNG scanline filter {other}"),
            };
        }

        match color_type {
            6 => rgba.extend_from_slice(&curr),
            2 => {
                for px in curr.chunks_exact(3) {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 0xFF]);
                }
            }
            0 => {
                for &g in &curr {
                    rgba.extend_from_slice(&[g, g, g, 0xFF]);
                }
            }
            4 => {
                for px in curr.chunks_exact(2) {
                    rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
                }
            }
            3 => {
                for &idx in &curr {
                    let rgb = palette.get(idx as usize).copied().unwrap_or([0, 0, 0]);
                    let alpha = trns.get(idx as usize).copied().unwrap_or(0xFF);
                    rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], alpha]);
                }
            }
            _ => unreachable!(),
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    Ok(DecodedRgba {
        width,
        height,
        rgba,
    })
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let ai = i32::from(a);
    let bi = i32::from(b);
    let ci = i32::from(c);
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Sanitize an arbitrary [`BedrockSkin`] (including inbound Bedrock Persona skins or
/// third-party skins) so retail Bedrock `1.26.50+` clients with "Only Allow Trusted Skins"
/// enabled always render it cleanly instead of falling back to blank Steve/Alex.
pub fn sanitize_bedrock_skin(skin: &mut BedrockSkin, fallback_uuid: Uuid) {
    let valid_dims = matches!(
        (skin.skin_image_width, skin.skin_image_height),
        (64, 64) | (128, 128) | (64, 32)
    );
    let expected_len = (skin.skin_image_width as usize)
        .saturating_mul(skin.skin_image_height as usize)
        .saturating_mul(4);
    if !valid_dims || expected_len == 0 || skin.skin_data.len() != expected_len {
        *skin = deterministic_fallback_skin(fallback_uuid, Some(skin.arm_size.eq_ignore_ascii_case("slim")));
        return;
    }
    if skin.skin_image_width == 64 && skin.skin_image_height == 32 {
        skin.skin_image_height = 64;
        skin.skin_data.resize(64 * 64 * 4, 0);
    }
    // We serialize 0 persona pieces on the wire, so `persona_skin` MUST be false
    // (retail 1.26.5x renders blank Steve/Alex if `persona_skin == true` with 0 pieces).
    skin.persona_skin = false;
    // Validate cape dimensions; clear `cape_on_classic_skin` if cape pixels are absent/invalid.
    let cape_expected = (skin.cape_image_width as usize)
        .saturating_mul(skin.cape_image_height as usize)
        .saturating_mul(4);
    if cape_expected == 0 || skin.cape_data.len() != cape_expected {
        skin.cape_image_width = 0;
        skin.cape_image_height = 0;
        skin.cape_data.clear();
        skin.cape_id.clear();
        skin.cape_on_classic_skin = false;
    }
    let slim = skin.arm_size.eq_ignore_ascii_case("slim");
    skin.arm_size = if slim {
        "slim".to_string()
    } else {
        "wide".to_string()
    };
    if !skin.skin_resource_patch.trim_start().starts_with('{')
        || serde_json::from_str::<serde_json::Value>(&skin.skin_resource_patch).is_err()
    {
        let geom = if slim {
            "geometry.humanoid.customSlim"
        } else {
            "geometry.humanoid.custom"
        };
        skin.skin_resource_patch = format!(r#"{{"geometry":{{"default":"{geom}"}}}}"#);
    }
    if skin.skin_geometry_data.len() > crate::auth::MAX_SKIN_GEOMETRY_BYTES {
        skin.skin_geometry_data = "{}".to_string();
    }
    if skin.skin_animation_data.len() > crate::auth::MAX_SKIN_ANIMATION_BYTES {
        skin.skin_animation_data.clear();
    }
    if skin.skin_id.is_empty() {
        skin.skin_id = format!("Player_{}", fallback_uuid.simple());
    }
}

/// Build a [`BedrockSkin`] from decoded PNG RGBA pixels (upgrading legacy 64×32 skins to 64×64,
/// preserving 64×64 and HD 128×128 skins) with `geometry.humanoid.custom` or `customSlim`.
pub fn bedrock_skin_from_rgba(skin_id: String, img: &DecodedRgba, slim: bool) -> BedrockSkin {
    let (w, h, data) = if img.width == 64 && img.height == 32 {
        // Legacy 64x32 skin -> pad bottom 32 rows transparently to 64x64
        let mut padded = Vec::with_capacity(64 * 64 * 4);
        padded.extend_from_slice(&img.rgba);
        padded.resize(64 * 64 * 4, 0);
        (64, 64, padded)
    } else {
        (img.width, img.height, img.rgba.clone())
    };
    let geometry = if slim {
        "geometry.humanoid.customSlim"
    } else {
        "geometry.humanoid.custom"
    };
    BedrockSkin {
        skin_id,
        skin_resource_patch: format!(r#"{{"geometry":{{"default":"{geometry}"}}}}"#),
        skin_image_width: w,
        skin_image_height: h,
        skin_data: data,
        arm_size: if slim {
            "slim".to_string()
        } else {
            "wide".to_string()
        },
        ..BedrockSkin::default()
    }
}

/// Deterministic Steve (`wide`) or Alex (`slim`) 64×64 RGBA fallback skin keyed by Java UUID.
/// Matches Mojang's parity rule (`uuid.lsb.count_ones() % 2 == 1` -> slim Alex when `slim` is `None`).
pub fn deterministic_fallback_skin(uuid: Uuid, slim_override: Option<bool>) -> BedrockSkin {
    let slim = slim_override.unwrap_or_else(|| (uuid.as_u128().count_ones() & 1) == 1);
    let b = uuid.as_bytes();
    let r = b[0] | 0x40;
    let g = b[1] | 0x40;
    let bl = b[2] | 0x40;
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for _ in 0..(64 * 64) {
        rgba.extend_from_slice(&[r, g, bl, 0xFF]);
    }
    let img = DecodedRgba {
        width: 64,
        height: 64,
        rgba,
    };
    bedrock_skin_from_rgba(format!("Java_{}", uuid.simple()), &img, slim)
}

/// Thread-safe in-memory cache mapping Mojang texture URLs to decoded [`BedrockSkin`]s.
#[derive(Debug, Default, Clone)]
pub struct JavaSkinCache {
    by_url: Arc<RwLock<FxHashMap<String, BedrockSkin>>>,
}

static GLOBAL_SKIN_CACHE: OnceLock<JavaSkinCache> = OnceLock::new();

impl JavaSkinCache {
    pub fn global() -> &'static Self {
        GLOBAL_SKIN_CACHE.get_or_init(Self::default)
    }

    pub fn get(&self, url: &str) -> Option<BedrockSkin> {
        self.by_url.read().get(url).cloned()
    }

    pub fn insert(&self, url: String, skin: BedrockSkin) {
        let mut guard = self.by_url.write();
        if guard.len() > 2048 {
            guard.clear();
        }
        guard.insert(url, skin);
    }

    /// Decode raw PNG bytes and store them in the cache under `url`.
    pub fn insert_png(&self, url: String, png_bytes: &[u8], slim: bool) -> Result<BedrockSkin> {
        let decoded = decode_png_to_rgba(png_bytes)?;
        let skin = bedrock_skin_from_rgba(format!("Mojang_{}", crc32fast::hash(url.as_bytes())), &decoded, slim);
        self.insert(url, skin.clone());
        Ok(skin)
    }

    /// Async helper: fetch a Mojang skin PNG over HTTPS (only from trusted `textures.minecraft.net`),
    /// decode to 64×64 RGBA, and cache it.
    pub async fn fetch_and_cache(&self, url: &str, slim: bool) -> Result<BedrockSkin> {
        if let Some(cached) = self.get(url) {
            return Ok(cached);
        }
        if !url.starts_with("http://textures.minecraft.net/")
            && !url.starts_with("https://textures.minecraft.net/")
        {
            bail!("refusing to fetch skin from untrusted host: {url}");
        }
        let resp = reqwest::get(url)
            .await
            .map_err(|e| anyhow!("skin HTTP fetch failed: {e}"))?;
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| anyhow!("skin HTTP body read failed: {e}"))?;
        self.insert_png(url.to_string(), &bytes, slim)
    }

    /// Async helper: fetch a Mojang skin PNG (and optional 64×32 cape PNG) over HTTPS from
    /// trusted `textures.minecraft.net`, decode to RGBA, attach the cape if valid, and cache it.
    pub async fn fetch_and_cache_with_cape(
        &self,
        url: &str,
        slim: bool,
        cape_url: Option<&str>,
    ) -> Result<BedrockSkin> {
        let mut skin = self.fetch_and_cache(url, slim).await?;
        if let Some(cu) = cape_url
            && (cu.starts_with("http://textures.minecraft.net/")
                || cu.starts_with("https://textures.minecraft.net/"))
            && let Ok(resp) = reqwest::get(cu).await
            && let Ok(bytes) = resp.bytes().await
            && let Ok(cape) = decode_png_to_rgba(&bytes)
            && cape.width == 64
            && cape.height == 32
            && cape.rgba.len() == 64 * 32 * 4
        {
            skin.cape_id = format!("Cape_{}", crc32fast::hash(cu.as_bytes()));
            skin.cape_image_width = cape.width;
            skin.cape_image_height = cape.height;
            skin.cape_data = cape.rgba;
            skin.cape_on_classic_skin = false;
            self.insert(url.to_string(), skin.clone());
        }
        Ok(skin)
    }

    /// Synchronous resolution for `PlayerInfoUpdate`: returns `(skin, pending_fetch)` where
    /// `pending_fetch` is `Some((skin_url, slim, cape_url))` when the URL is not yet cached.
    pub fn resolve_from_textures_property_full(
        &self,
        uuid: Uuid,
        textures_b64: Option<&str>,
    ) -> (BedrockSkin, Option<(String, bool, Option<String>)>) {
        if let Some(raw) = textures_b64
            && let Ok(info) = parse_mojang_textures_property(raw)
        {
            if let Some(url) = info.skin_url {
                if let Some(cached) = self.get(&url) {
                    return (cached, None);
                }
                return (
                    deterministic_fallback_skin(uuid, Some(info.slim)),
                    Some((url, info.slim, info.cape_url)),
                );
            }
            return (deterministic_fallback_skin(uuid, Some(info.slim)), None);
        }
        (deterministic_fallback_skin(uuid, None), None)
    }

    /// Synchronous resolution for `PlayerInfoUpdate`: checks the `"textures"` property,
    /// returns the cached decoded PNG skin if present, or returns a deterministic Steve/Alex
    /// fallback with the exact `wide`/`slim` model from the profile!
    pub fn resolve_from_textures_property(
        &self,
        uuid: Uuid,
        textures_b64: Option<&str>,
    ) -> (BedrockSkin, Option<(String, bool)>) {
        let (skin, pending) = self.resolve_from_textures_property_full(uuid, textures_b64);
        (skin, pending.map(|(url, slim, _)| (url, slim)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    /// Build a valid minimal uncompressed-filter RGBA PNG in memory for testing.
    fn build_test_png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let write_chunk = |out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(ctype);
            out.extend_from_slice(data);
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(ctype);
            hasher.update(data);
            out.extend_from_slice(&hasher.finalize().to_be_bytes());
        };

        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        write_chunk(&mut out, b"IHDR", &ihdr);

        let mut raw = Vec::new();
        for _ in 0..height {
            raw.push(0); // filter 0 = None
            for _ in 0..width {
                raw.extend_from_slice(&pixel);
            }
        }
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&raw).unwrap();
        let compressed = enc.finish().unwrap();
        write_chunk(&mut out, b"IDAT", &compressed);
        write_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn parses_mojang_textures_json_and_decodes_png_to_bedrock_skin() {
        let json = serde_json::json!({
            "textures": {
                "SKIN": {
                    "url": "https://textures.minecraft.net/texture/deadbeef",
                    "metadata": { "model": "slim" }
                },
                "CAPE": {
                    "url": "https://textures.minecraft.net/texture/cafebabe"
                }
            }
        })
        .to_string();
        let b64 = STANDARD.encode(json.as_bytes());
        let info = parse_mojang_textures_property(&b64).unwrap();
        assert_eq!(
            info.skin_url.as_deref(),
            Some("https://textures.minecraft.net/texture/deadbeef")
        );
        assert!(info.slim);
        assert_eq!(
            info.cape_url.as_deref(),
            Some("https://textures.minecraft.net/texture/cafebabe")
        );

        // Decode real 64x64 RGBA PNG & cache hit
        let png = build_test_png(64, 64, [0x12, 0x34, 0x56, 0xFF]);
        let cache = JavaSkinCache::default();
        let url = info.skin_url.clone().unwrap();
        let cached = cache.insert_png(url.clone(), &png, true).unwrap();
        assert_eq!(cached.skin_image_width, 64);
        assert_eq!(cached.skin_image_height, 64);
        assert_eq!(cached.skin_data.len(), 64 * 64 * 4);
        assert_eq!(&cached.skin_data[0..4], &[0x12, 0x34, 0x56, 0xFF]);
        assert_eq!(cached.arm_size, "slim");
        assert!(cached.skin_resource_patch.contains("customSlim"));

        let (resolved, pending) =
            cache.resolve_from_textures_property(Uuid::new_v4(), Some(&b64));
        assert!(pending.is_none());
        assert_eq!(resolved.skin_data, cached.skin_data);

        // Legacy 64x32 PNG upgrades cleanly to 64x64
        let png32 = build_test_png(64, 32, [0xAA, 0xBB, 0xCC, 0xFF]);
        let img32 = decode_png_to_rgba(&png32).unwrap();
        let upgraded = bedrock_skin_from_rgba("legacy".into(), &img32, false);
        assert_eq!(upgraded.skin_image_height, 64);
        assert_eq!(upgraded.skin_data.len(), 64 * 64 * 4);
        assert_eq!(upgraded.arm_size, "wide");
    }
}
