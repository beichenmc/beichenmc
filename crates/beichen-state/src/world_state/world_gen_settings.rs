//! `data/minecraft/world_gen_settings.dat` — the world's generator options and
//! its dimension list.
//!
//! Vanilla keeps these in a **server-wide** `SavedData`, not in `level.dat`:
//! `MinecraftServer` roots `savedDataStorage` at
//! `storageSource.getLevelPath(LevelResource.DATA)` (the world root's `data/`),
//!  registers `WorldGenSettings.TYPE` in it. `WorldGenSettings.TYPE`
//! is `SavedDataType(Identifier("world_gen_settings"), …)` (`WorldGenSettings`),
//! so the file is `<world>/data/minecraft/world_gen_settings.dat`.
//!
//! The file is **load-bearing**: `LevelStorageSource.getLevelDataAndDimensions`
//! reads it through `readExistingSavedData(...)` before the level exists
//! (`LevelStorageSource`), and on a read failure it logs
//! "Unable to read or access the world gen settings file! Falling back to the
//! default settings with a random world seed." and falls back to a *random*
//! seed. Because that fallback's dimensions come from the datapack instead of
//! the file, a world with regions but no `world_gen_settings.dat` fails
//! `WorldDimensions.<init>` with `IllegalStateException: Overworld settings
//! missing` and vanilla **refuses to start at all** — proven by booting a world
//! our server wrote (the pregen source, which carries 12 overworld regions):
//!
//! ```text
//! [Worker-Main-9/ERROR]: Unable to read or access the world gen settings file!
//!   Falling back to the default settings with a random world seed.
//!   ./world/data/minecraft/world_gen_settings.dat
//! [ServerMain/WARN]: Failed to load datapacks, can't proceed with server load.
//! Caused by: java.lang.IllegalStateException: Overworld settings missing
//! ```
//!
//! So a world we save must carry this file at the root `data/`, or vanilla
//! cannot open it: the player's world is lost to every other server and to the
//! singleplayer client.
//!
//! The codec (`WorldGenSettings.CODEC`, `WorldGenSettings`) is
//! `WorldOptions.CODEC` + `WorldDimensions.CODEC`:
//!
//! ```nbt
//! { data: {
//!     bonus_chest: 0b, seed: 20260930L, generate_structures: 1b,
//!     dimensions: {
//!       "minecraft:overworld": { type: "minecraft:overworld",
//!                                generator: { type: "minecraft:noise", … } },
//!       … the_nether, the_end …
//!     } },
//!   DataVersion: 4903 }
//! ```
//!
//! The dimension entries are the 26.2 default generation presets, which is what
//! `WorldOptions.defaultWithRandomSeed()` + `WorldDimensions(datapackDimensions)`
//! produce when the file is absent (`LevelStorageSource`) and what a
//! fresh world writes; our generator is a 1:1 port of those same presets, so the
//! file describes our world exactly.

use std::path::Path;

/// `WorldGenSettings.TYPE`'s id — the file lives under the world's `data/`.
pub const SAVED_FILE: &str = "data/minecraft/world_gen_settings.dat";

/// Write `<world>/data/minecraft/world_gen_settings.dat` for a world with the
/// given seed (`SavedDataStorage`'s `{data: <codec>, DataVersion: <current>}`
/// wrapper).
///
/// Called from the autosave and shutdown paths only, next to
/// `game_rules.dat` — never per tick (`SavedDataStorage.scheduleSave` rides
/// `MinecraftServer.saveEverything`).
pub fn save_file(world_dir: &Path, seed: i64) {
    let path = world_dir.join(SAVED_FILE);
    let mut root = mc_nbt::Compound::new();
    root.insert("data", mc_nbt::Tag::Compound(to_nbt(seed)));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("world_gen_settings: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "world_gen_settings");
}

/// The `WorldGenSettings` codec output: `WorldOptions` + `WorldDimensions`.
///
/// `WorldOptions.CODEC` (`WorldOptions`) is
/// `{bonus_chest: bool, seed: long, generate_structures: bool}` with
/// `FieldName`-free keys, so NBT gets `bonus_chest` / `seed` /
/// `generate_structures`. `WorldDimensions.CODEC` is
/// `Codec.unboundedMap(ResourceKey.codec(Registries.LEVEL_STEM), LevelStem.CODEC)`
/// keyed by the stem id — hence the `minecraft:` prefixes.
pub fn to_nbt(seed: i64) -> mc_nbt::Compound {
    let mut data = mc_nbt::Compound::new();
    // `Codec.BOOL` is a byte 0/1 on the wire.
    data.put_byte("bonus_chest", 0);
    data.put_long("seed", seed);
    data.put_byte("generate_structures", 1);
    data.insert("dimensions", mc_nbt::Tag::Compound(dimensions_nbt()));
    data
}

/// The three vanilla dimension stems, in the order a fresh world writes them.
fn dimensions_nbt() -> mc_nbt::Compound {
    let mut dims = mc_nbt::Compound::new();
    dims.insert("minecraft:overworld", mc_nbt::Tag::Compound(noise_stem(
        "minecraft:overworld",
        "minecraft:overworld",
        preset_biome("minecraft:overworld"),
    )));
    dims.insert("minecraft:the_nether", mc_nbt::Tag::Compound(noise_stem(
        "minecraft:the_nether",
        "minecraft:nether",
        preset_biome("minecraft:nether"),
    )));
    dims.insert("minecraft:the_end", mc_nbt::Tag::Compound(noise_stem(
        "minecraft:the_end",
        "minecraft:end",
        end_biome(),
    )));
    dims
}

/// `LevelStem` (`LevelStem.CODEC`): `{type, generator}`.
fn noise_stem(stem_type: &str, settings: &str, biome_source: mc_nbt::Compound) -> mc_nbt::Compound {
    let mut generator_nbt = mc_nbt::Compound::new();
    // `NoiseGeneratorSettings.CODEC`'s `settings` is the `ResourceKey` of the
    // preset; the 26.2 `NoiseBasedChunkGenerator.CODEC` carries it whole.
    generator_nbt.put_str("settings", settings);
    generator_nbt.insert("biome_source", mc_nbt::Tag::Compound(biome_source));
    generator_nbt.put_str("type", "minecraft:noise");
    let mut stem = mc_nbt::Compound::new();
    stem.insert("generator", mc_nbt::Tag::Compound(generator_nbt));
    stem.put_str("type", stem_type);
    stem
}

/// A `MultiNoiseBiomeSource` built from a preset
/// (`MultiNoiseBiomeSource.Preset`): the overworld and the nether both name one.
fn preset_biome(preset: &str) -> mc_nbt::Compound {
    let mut src = mc_nbt::Compound::new();
    src.put_str("preset", preset);
    src.put_str("type", "minecraft:multi_noise");
    src
}

/// `TheEndBiomeSource` carries no preset — just its type.
fn end_biome() -> mc_nbt::Compound {
    let mut src = mc_nbt::Compound::new();
    src.put_str("type", "minecraft:the_end");
    src
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file is what vanilla reads to decide whether a world has an
    /// overworld: `LevelStorageSource.getLevelDataAndDimensions`
    ///  aborts the boot when `WorldGenSettings.TYPE` cannot be
    /// parsed. Assert the three pieces it looks for — the options, the three
    /// dimension stems, and the `{data: …}` / `DataVersion` wrapper.
    #[test]
    fn writes_the_options_and_all_three_dimension_stems() {
        let dir = std::env::temp_dir().join(format!(
            "wgs-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        save_file(&dir, 20260930);
        beichen_world::fswriter::drain();

        let raw = std::fs::read(dir.join(SAVED_FILE)).expect("file written");
        let (_, root) = mc_nbt::read_gzip_named(&raw).expect("gzip nbt");
        let data = root.get_compound("data").expect("data wrapper");
        assert_eq!(data.get_long("seed"), Some(20260930), "WorldOptions.seed");
        assert_eq!(data.get_byte("generate_structures"), Some(1));
        assert_eq!(data.get_byte("bonus_chest"), Some(0));
        let dims = data.get_compound("dimensions").expect("dimensions");
        for stem in ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"] {
            let s = dims.get_compound(stem).unwrap_or_else(|| panic!("{stem} present"));
            assert_eq!(s.get_str("type"), Some(stem), "{stem} type");
            let generator_nbt = s.get_compound("generator").expect("generator");
            assert_eq!(generator_nbt.get_str("type"), Some("minecraft:noise"));
        }
        assert!(root.get_int("DataVersion").is_some(), "SavedData wrapper");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The overworld stem names the `minecraft:overworld` noise preset: that is
    /// the key `NoiseGeneratorSettings` resolves, and a wrong one makes vanilla
    /// fail to parse the generator instead of starting.
    #[test]
    fn the_overworld_names_the_overworld_noise_preset() {
        let data = to_nbt(1);
        let dims = data.get_compound("dimensions").unwrap();
        let ov = dims.get_compound("minecraft:overworld").unwrap();
        let generator_nbt = ov.get_compound("generator").unwrap();
        assert_eq!(generator_nbt.get_str("settings"), Some("minecraft:overworld"));
        let bs = generator_nbt.get_compound("biome_source").unwrap();
        assert_eq!(bs.get_str("preset"), Some("minecraft:overworld"));
        assert_eq!(bs.get_str("type"), Some("minecraft:multi_noise"));
        // The end has no preset — `TheEndBiomeSource` is type-only.
        let end = dims.get_compound("minecraft:the_end").unwrap();
        let ebs = end.get_compound("generator").unwrap().get_compound("biome_source").unwrap();
        assert_eq!(ebs.get_str("type"), Some("minecraft:the_end"));
        assert!(ebs.get_str("preset").is_none());
    }

    /// Byte-for-byte proof against the file the vanilla oracle wrote for the
    /// same world (seed 20260930, `run/worlds/oracle-copy`): the decompressed
    /// NBT of its `data/minecraft/world_gen_settings.dat`, embedded verbatim.
    ///
    /// This is the only assertion that catches a renamed key, a wrong tag type
    /// or a reordered/omitted field. Vanilla parses the file before the level
    /// opens (`LevelStorageSource`); a malformed one is a world it
    /// cannot boot, so "looks right" is not good enough.
    #[test]
    fn matches_the_vanilla_bytes_for_the_same_world() {
        const REFERENCE_HEX: &str = "0a00000a00046461746101000b626f6e75735f63686573740004000473656564000000000135284201001367656e65726174655f73747275637475726573010a000a64696d656e73696f6e730a00136d696e6563726166743a6f766572776f726c640a000967656e657261746f7208000873657474696e677300136d696e6563726166743a6f766572776f726c640a000c62696f6d655f736f7572636508000670726573657400136d696e6563726166743a6f766572776f726c640800047479706500156d696e6563726166743a6d756c74695f6e6f6973650008000474797065000f6d696e6563726166743a6e6f697365000800047479706500136d696e6563726166743a6f766572776f726c64000a00146d696e6563726166743a7468655f6e65746865720a000967656e657261746f7208000873657474696e677300106d696e6563726166743a6e65746865720a000c62696f6d655f736f7572636508000670726573657400106d696e6563726166743a6e65746865720800047479706500156d696e6563726166743a6d756c74695f6e6f6973650008000474797065000f6d696e6563726166743a6e6f697365000800047479706500146d696e6563726166743a7468655f6e6574686572000a00116d696e6563726166743a7468655f656e640a000967656e657261746f7208000873657474696e6773000d6d696e6563726166743a656e640a000c62696f6d655f736f757263650800047479706500116d696e6563726166743a7468655f656e640008000474797065000f6d696e6563726166743a6e6f697365000800047479706500116d696e6563726166743a7468655f656e6400000003000b4461746156657273696f6e0000132700";
        let want: Vec<u8> = (0..REFERENCE_HEX.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&REFERENCE_HEX[i..i + 2], 16).unwrap())
            .collect();
        let (_, want_root) = mc_nbt::read_named(&want).expect("reference nbt");

        let mut got_root = mc_nbt::Compound::new();
        got_root.insert("data", mc_nbt::Tag::Compound(to_nbt(20260930)));
        got_root.put_int("DataVersion", 4903);

        assert_eq!(canon(&got_root), canon(&want_root), "same keys, same types, same order");
    }

    /// Flatten a compound to `key:type=value` lines so an `assert_eq!` shows
    /// the first differing field instead of two opaque structs.
    fn canon(c: &mc_nbt::Compound) -> Vec<String> {
        let mut out = Vec::new();
        walk(&mc_nbt::Tag::Compound(c.clone()), "", &mut out);
        out
    }

    fn walk(t: &mc_nbt::Tag, at: &str, out: &mut Vec<String>) {
        match t {
            mc_nbt::Tag::Compound(c) => {
                for (k, v) in c.iter() {
                    walk(v, &format!("{at}/{k}"), out);
                }
            }
            mc_nbt::Tag::List(l) => {
                for (i, v) in l.iter().enumerate() {
                    walk(v, &format!("{at}[{i}]"), out);
                }
            }
            other => out.push(format!("{at} = {other:?}")),
        }
    }
}
