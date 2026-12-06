//! A datapack feature overlay must load every valid entry without skipping:
//! a skipped entry falls back to the vanilla registry, which would leave
//! overridden features active (e.g. a spring feature using 26.3 `{id, properties}`
//! state syntax).

use mc_worldgen::worldgen_data::WorldgenData;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn synthetic_feature_overlay_loads_every_entry() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pack = std::env::temp_dir().join(format!(
        "beichen-feature-overlay-static-{}-{uniq}",
        std::process::id()
    ));
    let feat_dir = pack.join("data/minecraft/worldgen/configured_feature");
    fs::create_dir_all(&feat_dir).expect("create temp overlay dir");
    fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"pack_format":61,"description":"synthetic feature overlay test"}}"#,
    )
    .expect("write pack.mcmeta");
    fs::write(
        feat_dir.join("spring_lava_overworld.json"),
        r#"{"type":"minecraft:no_op","config":{}}"#,
    )
    .expect("write no_op override");
    fs::write(
        feat_dir.join("beichen_test_spring.json"),
        r#"{
            "type": "minecraft:spring_feature",
            "config": {
                "state": {"id": "minecraft:lava", "properties": {"falling": "false"}},
                "requires_block_below": true,
                "rock_count": 4,
                "hole_count": 1,
                "valid_blocks": ["minecraft:stone"]
            }
        }"#,
    )
    .expect("write spring override");

    let result = WorldgenData::load(&[pack.clone()]);
    let _ = fs::remove_dir_all(&pack);

    let data = result.expect("overlay loads");
    let skipped = data.feature_registry().skipped();
    assert!(skipped.is_empty(), "skipped overlay entries: {skipped:#?}");
}
