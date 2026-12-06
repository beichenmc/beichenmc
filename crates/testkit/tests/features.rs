//! `[features]` registry + profiles (Phase 4) — a profile that names an
//! unimplemented feature must abort startup, and a profile without `fluids`
//! must never schedule a fluid tick (`LevelAccess::schedule_fluid_tick`
//! no-ops on `BlockBehaviors::fluids()`, `BlockBehaviors::build` collapses
//! `Kind::Liquid` to `Plain`).

use std::path::{Path, PathBuf};

use beichen_testkit::{TestServer, repo_profiles_dir};
use mc_data::math::BlockPos;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/profiles")
}

/// `"redstone"` is registered but `Feature::Redstone::implemented()` is
/// permanently false → the exact rejection text the plan pins.
#[test]
fn unimplemented_feature_rejects_profile() {
    let err = TestServer::with_profile_dir("test-redstone", fixtures_dir())
        .err()
        .expect("redstone profile must be rejected");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("feature redstone is not implemented"),
        "unexpected error: {msg}"
    );
}

/// A profile without `fluids` still *writes* the water block (placement is
/// not the fluid sim), but nothing may be scheduled and nothing may drain.
#[test]
fn no_fluids_never_schedules_fluid_ticks() {
    let mut srv = TestServer::with_profile_dir("test-nofluids", fixtures_dir())
        .expect("boot no-fluids server");
    srv.setup_platform();
    assert!(
        srv.server.overworld().world_ticks.fluids.is_empty(),
        "fluid queue must start empty"
    );

    // Placing/updating a liquid runs `LiquidBlock.onPlace`/`neighborChanged`,
    // both of which schedule a fluid tick in the vanilla profile.
    srv.cmd("setblock 2 201 0 minecraft:water");
    assert_eq!(
        srv.block_name(BlockPos::new(2, 201, 0)),
        "minecraft:water",
        "the water block itself still places"
    );
    assert!(
        srv.server.overworld().world_ticks.fluids.is_empty(),
        "no fluid tick may be scheduled without the fluids feature"
    );

    srv.tick_n(40);
    assert!(
        srv.server.overworld().world_ticks.fluids.is_empty(),
        "fluid queue must stay empty across ticks"
    );
    // No spread: water sits alone at the source cell.
    let water = (0..=8)
        .filter(|x| srv.block_name(BlockPos::new(*x, 201, 0)) == "minecraft:water")
        .count();
    assert_eq!(water, 1, "fluids-off must not spread water (cells={water})");
}

/// The shipped `vanilla.toml` loads and enables every implemented feature.
#[test]
fn vanilla_profile_enables_all_implemented_features() {
    let profiles_dir = repo_profiles_dir();
    assert!(
        profiles_dir.join("vanilla.toml").is_file(),
        "missing {}",
        profiles_dir.join("vanilla.toml").display()
    );
    let srv = TestServer::with_profile("vanilla").expect("boot vanilla profile");
    let implemented = beichen_server::features::Feature::ALL
        .iter()
        .copied()
        .filter(|f| f.implemented())
        .collect::<Vec<_>>();
    assert!(!implemented.is_empty());
    for f in implemented {
        assert!(
            srv.server.core.features.contains(f),
            "vanilla profile is missing implemented feature {}",
            f.name()
        );
    }
    for f in beichen_server::features::Feature::ALL.iter().copied() {
        if !f.implemented() {
            assert!(
                !srv.server.core.features.contains(f),
                "vanilla profile must not enable unimplemented {}",
                f.name()
            );
        }
    }
    assert_eq!(
        srv.server.core.knobs.base,
        beichen_paper::KnobBase::Vanilla,
        "vanilla profile must stay KnobBase::Vanilla"
    );
    assert_eq!(srv.server.core.knobs.spigot.item_despawn_rate, 6000);
    assert_eq!(srv.server.core.knobs.spigot.item_merge_radius, 0.0);
    assert_eq!(srv.server.core.knobs.spigot.max_tnt_per_tick, i32::MAX);
}

/// `profiles/paper.toml` loads Paper defaults without changing the feature set.
#[test]
fn paper_profile_loads_paper_knobs() {
    let srv = TestServer::with_profile("paper").expect("boot paper profile");
    assert_eq!(srv.server.core.knobs.base, beichen_paper::KnobBase::Paper);
    assert_eq!(srv.server.core.knobs.spigot.item_merge_radius, 0.5);
    assert_eq!(srv.server.core.knobs.spigot.exp_merge_radius, -1.0);
    assert_eq!(srv.server.core.knobs.spigot.max_tnt_per_tick, 100);
    assert!(!srv.server.core.knobs.purpur.clamp_attributes);
    assert!(srv.server.core.features.contains(beichen_server::features::Feature::Fluids));
}

/// Folded Purpur knobs (`base: purpur` + overrides).
#[test]
fn purpur_override_profile_loads_knobs() {
    let srv = TestServer::with_profile_dir("test-purpur-overrides", fixtures_dir())
        .expect("boot fixture profile");
    assert_eq!(srv.server.core.knobs.base, beichen_paper::KnobBase::Purpur);
    assert_eq!(srv.server.core.knobs.spigot.item_merge_radius, 3.5);
    assert_eq!(srv.server.core.knobs.spigot.exp_merge_radius, 4.0);
    assert_eq!(srv.server.core.knobs.spigot.item_despawn_rate, 9000);
    assert!(!srv.server.core.knobs.bukkit.allow_end);
    assert!(!srv.server.core.knobs.server.allow_nether);
    assert_eq!(srv.server.core.knobs.server.entity_broadcast_range_percentage, 500);
    // Production is `difficulty=hard` (server.properties:12); PEACEFUL would
    // zero every `player_attack` through `scale_player_damage`
    // (damage.rs:900-911), i.e. no PvP damage at all.
    assert_eq!(srv.server.core.config.difficulty, "hard");
    assert!(srv.server.core.config.hardcore);
    assert_eq!(srv.server.core.config.view_distance, 7);
    assert!(srv.server.core.config.allow_flight);
    assert!(srv.server.core.knobs.purpur.clamp_attributes);
    assert!(srv.server.core.knobs.purpur.limit_armor);
}

/// B7: `profiles/survival.toml` is the default "Purpur base" — the
/// vanilla-generate feature set plus `nether`, `end` and `portals`, Purpur
/// knobs, and all three dimensions.
#[test]
fn survival_profile_is_the_purpur_base() {
    use beichen_server::features::{Feature, Profile};
    let dir = repo_profiles_dir();
    let profile = Profile::load(&dir, "survival", None).expect("survival profile loads");
    assert_eq!(profile.name, "survival");
    assert_eq!(profile.knobs.base, beichen_paper::KnobBase::Purpur);
    assert_eq!(profile.world.source, "generate");
    assert_eq!(
        profile.world.dimensions,
        vec![
            "minecraft:overworld".to_string(),
            "minecraft:the_nether".to_string(),
            "minecraft:the_end".to_string()
        ]
    );
    for f in [
        Feature::Nether,
        Feature::End,
        Feature::Portals,
        Feature::Worldgen,
        Feature::Fluids,
        Feature::Brewing,
        Feature::Menus,
        Feature::Enchanting,
        Feature::Projectiles,
        Feature::Furnaces,
    ] {
        assert!(profile.features.contains(f), "survival profile is missing {}", f.name());
    }
    // The vanilla-generate set is a strict subset: everything it enables is on here.
    let generate = Profile::load(&dir, "vanilla-generate", None).expect("vanilla-generate loads");
    for f in generate.features.iter() {
        assert!(
            profile.features.contains(f),
            "survival profile drops {} from vanilla-generate",
            f.name()
        );
    }
    let srv = TestServer::with_profile("survival").expect("boot survival profile");
    assert!(srv.server.core.features.contains(Feature::Portals));
}

/// Every shipped profile must pass `Profile::load` validation (feature
/// dependency checks, the `beichenmc.yml` seed beside it). A profile that
/// enables a feature without its prerequisites (e.g. `spawners` without
/// `mobs`) otherwise only fails at server start.
#[test]
fn every_repo_profile_loads() {
    let dir = repo_profiles_dir();
    let mut loaded = 0;
    for entry in std::fs::read_dir(&dir).expect("profiles dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let name = path.file_stem().and_then(|s| s.to_str()).expect("profile name").to_string();
        if let Err(e) = beichen_server::features::Profile::load(&dir, &name, None) {
            panic!("profile {name} does not load: {e:#}");
        }
        loaded += 1;
    }
    assert!(loaded >= 5, "expected the shipped profiles, found {loaded}");
}
