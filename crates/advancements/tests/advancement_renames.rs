//! `AdvancementsRenameFix` (4769, `DataFixers`): a progress file below the schema
//! version has its stonecutter recipe advancement ids renamed
//! (`StonecutterRecipeRenameFix.ADVANCEMENT_RENAMES`, `StonecutterRecipeRenameFix`).

use mc_advancements::{AdvancementTree, PlayerAdvancements};

fn tree() -> &'static AdvancementTree {
    AdvancementTree::vanilla().expect("vanilla advancement data parses")
}

const OLD_CHISELED: &str =
    "minecraft:recipes/building_blocks/chiseled_stone_bricks_stone_from_stonecutting";
const NEW_CHISELED: &str =
    "minecraft:recipes/building_blocks/chiseled_stone_bricks_from_stone_stonecutting";
const OLD_MOSSY_WALL: &str =
    "minecraft:recipes/building_blocks/mossy_stone_brick_wall_from_mossy_stone_brick_stonecutting";
const NEW_MOSSY_WALL: &str =
    "minecraft:recipes/decorations/mossy_stone_brick_wall_from_mossy_stone_bricks_stonecutting";

/// The fixer's own map, applied to a 4671 file: the old id is loaded under the new one.
#[test]
fn a_4671_file_gets_the_renamed_stonecutter_ids() {
    let t = tree();
    let v = serde_json::json!({
        "DataVersion": 4671,
        OLD_CHISELED: {"criteria": {"has_the_recipe": "2026-10-17 06:30:05 +0000"}, "done": false}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(
        pa.progress(NEW_CHISELED).is_some(),
        "the renamed id is loaded"
    );
    assert!(pa.progress(OLD_CHISELED).is_none(), "the old id is gone");
    // The recipe advancement's requirement is `[["has_the_recipe", "has_stone"]]` (one OR group),
    // and `AdvancementProgress.isDone` derives from the criteria, not the file's `done` flag: the
    // carried-over criterion completes it under the new id.
    assert!(pa.is_done(t, t.index_of(NEW_CHISELED).unwrap()));
}

/// One map entry moves the advancement to another tab (`StonecutterRecipeRenameFix`).
#[test]
fn the_decorations_rename_changes_the_tab() {
    let t = tree();
    let v = serde_json::json!({
        "DataVersion": 4671,
        OLD_MOSSY_WALL: {"criteria": {"has_the_recipe": "2026-10-17 06:30:05 +0000"}, "done": false}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(
        pa.progress(NEW_MOSSY_WALL).is_some(),
        "the decorations id is loaded"
    );
    assert!(pa.progress(OLD_MOSSY_WALL).is_none());
}

/// A current-version file is read exactly as stored: the old id is not renamed (and, not being in
/// the tree, is dropped as an unknown id).
#[test]
fn a_current_file_is_read_exactly_as_stored() {
    let t = tree();
    let v = serde_json::json!({
        "DataVersion": mc_data::DATA_VERSION,
        OLD_CHISELED: {"criteria": {"has_the_recipe": "2026-10-17 06:30:05 +0000"}, "done": true}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(
        pa.progress(OLD_CHISELED).is_none(),
        "no rename at the current version"
    );
}

/// An id outside the map is returned unchanged (`createRenamer`'s `getOrDefault`).
#[test]
fn an_id_outside_the_map_is_left_alone() {
    let t = tree();
    let v = serde_json::json!({
        "DataVersion": 4671,
        "minecraft:story/root": {"criteria": {"crafting_table": "2026-10-17 06:30:05 +0000"}, "done": true}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(pa.is_done(t, t.index_of("minecraft:story/root").unwrap()));
}

/// A file with no `DataVersion` is read as 1343 (`PlayerAdvancements`), so the renames run.
#[test]
fn a_file_without_a_data_version_is_treated_as_old() {
    let t = tree();
    let v = serde_json::json!({
        OLD_CHISELED: {"criteria": {"has_the_recipe": "2026-10-17 06:30:05 +0000"}, "done": false}
    });
    let pa = PlayerAdvancements::from_save(t, &v).unwrap();
    assert!(
        pa.progress(NEW_CHISELED).is_some(),
        "a versionless file takes the renames"
    );
}
