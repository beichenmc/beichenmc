//! `world_border.dat` persistence, including an in-progress lerp.
//!
//! Vanilla stores the border as `SavedData` under the LEVEL's own `data/`
//! folder: `WorldBorder.TYPE` has the id `minecraft:world_border`
//! (`WorldBorder`) and `ServerChunkCache` builds the level's
//! `SavedDataStorage` over `levelStorage.getDimensionPath(level.dimension())
//! .resolve("data")` (`ServerChunkCache`), so the file is
//! `<dimension path>/data/minecraft/world_border.dat` — NOT the overworld
//! root's `data/`.
//!
//! The codec is `WorldBorder.Settings.CODEC` (`WorldBorder`):
//! `center_x`, `center_z`, `damage_per_block`, `safe_zone`, `warning_blocks`,
//! `warning_time`, `size`, `lerp_time`, `lerp_target`. `lerp_time` is
//! `MovingBorderExtent.lerpProgress` — the ticks REMAINING — and
//! `applyInitialSettings` resumes with `lerpSizeBetween(size, lerp_target,
//! lerp_time, gameTime)` when it is positive.

use beichen_testkit::TestServer;

fn temp_world(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "beichen-border-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `<dimension path>/data/minecraft/world_border.dat`
/// (`ServerChunkCache`).
fn border_file(world: &std::path::Path, dimension: &str) -> std::path::PathBuf {
    world
        .join("dimensions/minecraft")
        .join(dimension)
        .join("data/minecraft/world_border.dat")
}



/// A shrink started with `/worldborder set 100 60`, saved mid-lerp, resumes
/// from the saved size / target / remaining time on the next boot.
///
/// Fails before the fix: `/save-all` did not write the border at all, so the
/// reboot came back with the default 59,999,968-block border.
#[test]
fn a_running_shrink_resumes_after_a_reboot() {
    let dir = temp_world("lerp");

    let mut srv = TestServer::over_world(&dir).expect("boot 1");
    // Default border first (`WorldBorder.Settings.DEFAULT`): size
    // 5.9999968E7, damage 0.2, safe zone 5, warning 300 ticks / 5 blocks.
    assert_eq!(
        srv.server.overworld().border.size,
        59_999_968.0,
        "fresh world starts at WorldBorder.Settings.DEFAULT.size"
    );
    // `TimeArgument` counts TICKS (`TimeArgument`), so `60` is a 60-tick
    // lerp, not 60 seconds (`WorldBorderCommand.setSize`, `WorldBorderCommand`
    // passes the argument straight into `lerpSizeBetween`).
    srv.cmd("worldborder set 100 60");
    assert_eq!(srv.server.overworld().border.lerp_ticks_left, 60);
    assert_eq!(srv.server.overworld().border.lerp_target, 100.0);
    // Advance a few ticks so the saved `size` is a LERPED value, not the
    // starting one — that is what proves the file carries the live extent.
    srv.tick_n(20);
    let size_at_save = srv.server.overworld().border.size;
    let left_at_save = srv.server.overworld().border.lerp_ticks_left;
    assert!(size_at_save < 59_999_968.0, "the lerp must have moved");
    assert!(left_at_save < 60 && left_at_save > 0, "mid-lerp: {left_at_save}");

    srv.cmd("save-all flush");
    drop(srv);

    let file = border_file(&dir, "overworld");
    assert!(
        file.is_file(),
        "save-all must write the level's {} (WorldBorder.TYPE)",
        file.display()
    );
    let (_n, root) = mc_nbt::read_gzip_named(&std::fs::read(&file).unwrap()).expect("gzip NBT");
    let data = root.get_compound("data").expect("a `data` compound");
    // Every field of `WorldBorder.Settings.CODEC` (WorldBorder).
    for key in [
        "center_x",
        "center_z",
        "damage_per_block",
        "safe_zone",
        "warning_blocks",
        "warning_time",
        "size",
        "lerp_time",
        "lerp_target",
    ] {
        assert!(data.get(key).is_some(), "world_border.dat must carry `{key}`");
    }
    assert_eq!(
        data.get_double("lerp_target"),
        Some(100.0),
        "the lerp target is saved"
    );
    assert_eq!(
        data.get_long("lerp_time"),
        Some(left_at_save as i64),
        "`lerp_time` is the ticks REMAINING (MovingBorderExtent.lerpProgress)"
    );
    assert_eq!(data.get_double("size"), Some(size_at_save));

    // Reboot over the same world: `applyInitialSettings` restores the live
    // extent, so the shrink continues from where it stopped.
    let mut srv2 = TestServer::over_world(&dir).expect("boot 2");
    let b = &srv2.server.overworld().border;
    assert_eq!(b.lerp_target, 100.0, "the target survives the reboot");
    assert_eq!(
        b.lerp_ticks_left, left_at_save,
        "the remaining lerp time survives the reboot"
    );
    assert_eq!(b.size, size_at_save, "the current size survives the reboot");
    // And it keeps ticking down toward the target.
    srv2.tick_n(5);
    let after = &srv2.server.overworld().border;
    assert!(
        after.lerp_ticks_left < left_at_save,
        "the restored lerp must keep advancing"
    );
    assert!(after.size < size_at_save, "the restored lerp must keep shrinking");
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The non-lerp settings (center, damage, safe zone, warnings) round-trip too,
/// and a static border comes back static (`lerp_time` 0 ->
/// `setSize(size)`, `WorldBorder`).
#[test]
fn the_border_settings_round_trip_without_a_lerp() {
    let dir = temp_world("static");
    let mut srv = TestServer::over_world(&dir).expect("boot 1");
    srv.cmd("worldborder set 500");
    srv.cmd("worldborder center 12.5 -34.5");
    srv.cmd("worldborder damage amount 1.5");
    srv.cmd("worldborder damage buffer 7");
    srv.cmd("worldborder warning distance 9");
    srv.cmd("worldborder warning time 42");
    srv.cmd("save-all flush");
    drop(srv);

    let srv2 = TestServer::over_world(&dir).expect("boot 2");
    let b = &srv2.server.overworld().border;
    assert_eq!(b.size, 500.0);
    assert_eq!(b.center_x, 12.5);
    assert_eq!(b.center_z, -34.5);
    assert_eq!(b.damage_per_block, 1.5);
    assert_eq!(b.safe_zone, 7.0);
    assert_eq!(b.warn_blocks, 9);
    assert_eq!(b.warn_ticks, 42);
    assert_eq!(b.lerp_ticks_left, 0, "a static border stays static");
    assert_eq!(b.lerp_target, 500.0);
    drop(srv2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each level writes its OWN `data/` folder: the overworld's border file is
/// under `dimensions/minecraft/overworld/` — the layout
/// `ServerChunkCache` produces (the oracle's own world has exactly
/// three, one per loaded dimension).
///
/// This is the assertion that caught the layout bug: before the fix the
/// overworld wrote `<world>/data/minecraft/world_border.dat`, where vanilla
/// looks only for SERVER-WIDE saved data (`MinecraftServer`), so a
/// vanilla boot of our world could not find the border at all.
#[test]
fn every_level_writes_its_own_border_file() {
    let dir = temp_world("per-level");
    let mut srv = TestServer::over_world(&dir).expect("boot");
    // One file per LOADED level, at that level's `data_dir`.
    let expected: Vec<std::path::PathBuf> = srv
        .server
        .worlds.levels
        .iter()
        .map(|l| l.data_dir.join("minecraft/world_border.dat"))
        .collect();
    srv.cmd("save-all flush");
    drop(srv);

    for (i, f) in expected.iter().enumerate() {
        assert!(
            f.is_file(),
            "level {i} must write its border saved data at {}",
            f.display()
        );
        // And that path is the dimension's own folder, never the world root.
        assert!(
            f.to_string_lossy().contains("/dimensions/minecraft/"),
            "per-level saved data belongs under dimensions/<ns>/<path>/data (ServerChunkCache): {}",
            f.display()
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The codec round-trips (types included): a saved `lerp_time` of 0 reads
/// back as a static border at `size`, a positive one resumes the lerp with
/// `size` as its start (`WorldBorder`).
#[test]
fn the_border_codec_round_trips_both_extent_kinds() {
    use beichen_world::border::WorldBorderState;

    let mut b = WorldBorderState::default();
    b.size = 1234.5;
    b.center_x = -7.0;
    b.center_z = 8.0;
    b.damage_per_block = 0.75;
    b.safe_zone = 3.0;
    b.warn_ticks = 200;
    b.warn_blocks = 4;
    let nbt = beichen_server::world::border::border_to_nbt(&b);
    let back = beichen_server::world::border::border_from_nbt(&nbt);
    assert_eq!(back.size, 1234.5);
    assert_eq!(back.center_x, -7.0);
    assert_eq!(back.center_z, 8.0);
    assert_eq!(back.damage_per_block, 0.75);
    assert_eq!(back.safe_zone, 3.0);
    assert_eq!(back.warn_ticks, 200);
    assert_eq!(back.warn_blocks, 4);
    assert_eq!(back.lerp_ticks_left, 0);
    assert_eq!(back.lerp_target, 1234.5, "no lerp -> target is the size");

    // A live lerp: the saved `size` is the size NOW and `lerp_time` the ticks
    // left, so the resumed lerp starts from the saved size.
    let mut l = WorldBorderState::default();
    l.size = 5000.0;
    l.lerp_target = 100.0;
    l.lerp_ticks_left = 300;
    l.lerp_ticks_total = 1200;
    let nbt = beichen_server::world::border::border_to_nbt(&l);
    let back = beichen_server::world::border::border_from_nbt(&nbt);
    assert_eq!(back.lerp_target, 100.0);
    assert_eq!(back.lerp_ticks_left, 300);
    assert_eq!(back.size, 5000.0);
    assert!(back.moving, "a live lerp restores as a moving extent");
    assert_eq!(back.lerp_from, 5000.0, "the lerp restarts from `size`");
}
