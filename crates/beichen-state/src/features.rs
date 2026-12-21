//! `[features]` registry + startup profiles (`profiles/<name>.toml`).
//!
//! A profile picks the game-mode driver and which world systems run. Every
//! decision is made once at `Server::new`: the tick loop iterates a
//! pre-built `systems` vector (no per-tick `if`), and the world sim reads
//! `BlockBehaviors`, a kinds table whose disabled `Kind`s were already
//! collapsed to `Plain` when it was built.
//!
//! Profile files are TOML (`server.example.toml` shows the `profile` /
//! `profiles_dir` keys that select one). Unknown features, unimplemented
//! features and missing feature dependencies abort startup with a clear
//! message; so does a profile that still carries the pre-B2 `knobs` tables.
//! The knobs themselves come from the profile's `beichenmc.yml` seed
//! (`profiles/<name>.yml`) plus the live settings file
//! (`Config::settings_file`).

use std::path::{Path, PathBuf};

/// One toggleable system. `#[repr(u8)]` doubles as the bit index inside
/// [`FeatureSet`]; keep ≤ 64 variants.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feature {
    Fluids,
    Fire,
    RandomTicks,
    ScheduledTicks,
    Lighting,
    Weather,
    DayCycle,
    WorldBorder,
    ItemEntities,
    ExperienceOrbs,
    Projectiles,
    Explosions,
    FallingBlocks,
    Menus,
    Enchanting,
    Brewing,
    Furnaces,
    Mobs,
    MobAi,
    NaturalSpawning,
    Spawners,
    Villagers,
    Raids,
    Vehicles,
    Worldgen,
    Nether,
    End,
    Portals,
    Plugins,
    Redstone,
}

impl Feature {
    /// Every variant in declaration order (the order `FeatureSet::iter`
    /// yields them in).
    pub const ALL: &'static [Feature] = &[
        Feature::Fluids,
        Feature::Fire,
        Feature::RandomTicks,
        Feature::ScheduledTicks,
        Feature::Lighting,
        Feature::Weather,
        Feature::DayCycle,
        Feature::WorldBorder,
        Feature::ItemEntities,
        Feature::ExperienceOrbs,
        Feature::Projectiles,
        Feature::Explosions,
        Feature::FallingBlocks,
        Feature::Menus,
        Feature::Enchanting,
        Feature::Brewing,
        Feature::Furnaces,
        Feature::Mobs,
        Feature::MobAi,
        Feature::NaturalSpawning,
        Feature::Spawners,
        Feature::Villagers,
        Feature::Raids,
        Feature::Vehicles,
        Feature::Worldgen,
        Feature::Nether,
        Feature::End,
        Feature::Portals,
        Feature::Plugins,
        Feature::Redstone,
    ];

    /// snake_case profile-file name — the `features = [...]` tokens and the
    /// names used in error messages (`feature <name> is not implemented`).
    pub fn name(self) -> &'static str {
        match self {
            Feature::Fluids => "fluids",
            Feature::Fire => "fire",
            Feature::RandomTicks => "random_ticks",
            Feature::ScheduledTicks => "scheduled_ticks",
            Feature::Lighting => "lighting",
            Feature::Weather => "weather",
            Feature::DayCycle => "day_cycle",
            Feature::WorldBorder => "world_border",
            Feature::ItemEntities => "item_entities",
            Feature::ExperienceOrbs => "experience_orbs",
            Feature::Projectiles => "projectiles",
            Feature::Explosions => "explosions",
            Feature::FallingBlocks => "falling_blocks",
            Feature::Menus => "menus",
            Feature::Enchanting => "enchanting",
            Feature::Brewing => "brewing",
            Feature::Furnaces => "furnaces",
            Feature::Mobs => "mobs",
            Feature::MobAi => "mob_ai",
            Feature::NaturalSpawning => "natural_spawning",
            Feature::Spawners => "spawners",
            Feature::Villagers => "villagers",

            Feature::Raids => "raids",
            Feature::Vehicles => "vehicles",
            Feature::Worldgen => "worldgen",
            Feature::Nether => "nether",
            Feature::End => "end",
            Feature::Portals => "portals",
            Feature::Plugins => "plugins",
            Feature::Redstone => "redstone",
        }
    }

    /// `features = [...]` name → variant (exact snake_case only).
    pub fn from_name(name: &str) -> Option<Feature> {
        Some(match name {
            "fluids" => Feature::Fluids,
            "fire" => Feature::Fire,
            "random_ticks" => Feature::RandomTicks,
            "scheduled_ticks" => Feature::ScheduledTicks,
            "lighting" => Feature::Lighting,
            "weather" => Feature::Weather,
            "day_cycle" => Feature::DayCycle,
            "world_border" => Feature::WorldBorder,
            "item_entities" => Feature::ItemEntities,
            "experience_orbs" => Feature::ExperienceOrbs,
            "projectiles" => Feature::Projectiles,
            "explosions" => Feature::Explosions,
            "falling_blocks" => Feature::FallingBlocks,
            "menus" => Feature::Menus,
            "enchanting" => Feature::Enchanting,
            "brewing" => Feature::Brewing,
            "furnaces" => Feature::Furnaces,
            "mobs" => Feature::Mobs,
            "mob_ai" => Feature::MobAi,
            "natural_spawning" => Feature::NaturalSpawning,
            "spawners" => Feature::Spawners,
            "villagers" => Feature::Villagers,
            "raids" => Feature::Raids,
            "vehicles" => Feature::Vehicles,
            "worldgen" => Feature::Worldgen,
            "nether" => Feature::Nether,
            "end" => Feature::End,
            "portals" => Feature::Portals,
            "plugins" => Feature::Plugins,
            "redstone" => Feature::Redstone,
            _ => return None,
        })
    }

    /// The system is ported far enough to run on a real profile.
    /// `Raids` and `Redstone` stay false by decision (redstone is out of
    /// scope entirely); the rest flip `true` as their phase lands.
    pub fn implemented(self) -> bool {
        match self {
            Feature::Fluids
            | Feature::Fire
            | Feature::RandomTicks
            | Feature::ScheduledTicks
            | Feature::Lighting
            | Feature::Weather
            | Feature::DayCycle
            | Feature::WorldBorder
            | Feature::ItemEntities
            | Feature::ExperienceOrbs
            | Feature::Projectiles
            | Feature::Explosions
            | Feature::FallingBlocks
            | Feature::Menus
            | Feature::Enchanting
            // M0: the living model, damage, drops and despawn run.
            | Feature::Mobs
            // M1: goal/selector tick (`Mob.serverAiStep`), zombie/skeleton
            // families, sun burn, activation range (`gameplay::mobs`).
            | Feature::MobAi
            // M3: `NaturalSpawner` + biome spawn lists (`gameplay::spawning`).
            | Feature::NaturalSpawning
            // W9: the live generator (`[world] source = "generate"`).
            | Feature::Worldgen
            | Feature::Brewing
            // D1/D2/D6: levels load from `profile.world.dimensions`,
            // `change_level` runs the dimension-change sequence and
            // `/execute in <dimension>` addresses every loaded level;
            // `Portals` gates the player portal tick (`dimension::portal`).
            | Feature::Nether
            | Feature::End
            | Feature::Portals
            // P4: furnace/blast furnace/smoker + campfire cooking
            // (`gameplay::furnace` / `gameplay::campfire`).
            | Feature::Furnaces
            // M5: `SpawnerBlockEntity` (`gameplay::spawner`).
            | Feature::Spawners
            // M6/M7: villager AI + trades (`gameplay::villagers`) and
            // boats/minecarts (`gameplay::vehicles`) — fully ported.
            | Feature::Villagers
            | Feature::Vehicles
            // M9: `Raids`/`Raid` + the raider goals (`gameplay::raids`).
            | Feature::Raids
            | Feature::Plugins => true,
            _ => false,
        }
    }

    /// Features this one needs enabled alongside it (checked at profile
    /// load; error text `feature <a> requires <b>`).
    pub fn requires(self) -> &'static [Feature] {
        match self {
            Feature::NaturalSpawning | Feature::MobAi | Feature::Villagers | Feature::Spawners => {
                &[Feature::Mobs]
            }
            Feature::Raids => &[Feature::Mobs, Feature::MobAi],
            Feature::Portals => &[Feature::Nether],
            _ => &[],
        }
    }
}

/// Bitset over [`Feature`] — `Feature::Fluids` is bit 0. Built once from
/// the profile's `features` list; queried at `Server::new` only (system
/// registration + `BlockBehaviors`), never on the tick path.
#[derive(Clone, Copy, Default, Debug)]
pub struct FeatureSet(u64);

impl FeatureSet {
    /// `f` is enabled in this set.
    #[inline]
    pub fn contains(self, f: Feature) -> bool {
        self.0 & (1u64 << f as u8) != 0
    }

    /// Enable `f`.
    pub fn insert(&mut self, f: Feature) {
        self.0 |= 1u64 << f as u8;
    }

    /// Enabled features in declaration order.
    pub fn iter(self) -> impl Iterator<Item = Feature> + 'static {
        Feature::ALL.iter().copied().filter(move |f| self.contains(*f))
    }
}

/// A loaded, validated `profiles/<name>.toml`.
#[derive(Debug)]
pub struct Profile {
    /// The profile's own `name` (falls back to the file stem when absent).
    pub name: String,
    /// Loaded knob bundle (the profile's `beichenmc.yml` seed over its base,
    /// or the whole live settings file when `settings_file` was given).
    pub knobs: beichen_paper::Knobs,
    /// The profile's resolved per-world overrides (`beichenmc.yml`
    /// `worlds:` / `world-settings.<name>`), keyed by Bukkit world name.
    /// A world without an entry uses `knobs`.
    pub world_knobs: std::collections::BTreeMap<String, beichen_paper::Knobs>,
    /// The seed's `server-properties:` map with vanilla key names. Empty when
    /// a live settings file is the truth (`server.properties` carries those
    /// keys) or when the seed has none.
    pub server_props_seed: std::collections::BTreeMap<String, String>,
    /// The enabled systems.
    pub features: FeatureSet,
    pub world: WorldSpec,
}

/// The profile's `[world]` section.
#[derive(Debug)]
pub struct WorldSpec {
    /// `region` | `generate` — `generate` runs the live worldgen pipeline
    /// (W9): missing region data is generated instead of synthesized empty.
    pub source: String,
    /// Dimensions to load (only `minecraft:overworld` is loaded today).
    pub dimensions: Vec<String>,
    /// Seed for the live generator (`source = "generate"`, or a
    /// `source = "region"` world with `generate_missing`).
    pub seed: i64,
    /// Generate chunks the region store does not carry
    /// (`[world] generate_missing`, default false; `source = "region"`
    /// only). Vanilla always generates an absent chunk — the region
    /// store is a cache — so this is what a freshly generated nether/end
    /// does under the production `region` source.
    pub generate_missing: bool,
    /// Generator thread count for `source = "generate"` (`[world]
    /// gen_threads`); defaults to `max(1, cores / 2)`.
    pub gen_threads: usize,
    /// Region IO worker threads (`[world] io_threads`, default 4). One
    /// worker keeps the miss -> generation request order FIFO, which makes
    /// a `source = "generate"` world's chunk order reproducible.
    pub io_threads: usize,
    /// Packed proto-chunk budget of the live generator, in MiB (`[world] gen_cache_budget_mb`, default 256). Chunks
    /// past it spill to a file in the world directory.
    pub gen_cache_budget_mb: u64,
    /// Optional Anvil region zlib compression level (`0..=9`, `[world] region_zlib_level`).
    /// `None` keeps `mc_world`'s canonical default (6). Ephemeral match profiles can set `1`
    /// to cut `ChunkIo` deflate CPU ~70% while writing standard `.mca` files.
    /// `BEICHEN_REGION_ZLIB_LEVEL` env var always takes precedence when set.
    pub region_zlib_level: Option<u32>,
    /// Datapack directories applied to the worldgen/loot registries.
    pub datapacks: Vec<String>,
    /// Opt-in override allowing datapacks whose declared `min_format..=max_format`
    /// excludes the server's data pack format (`[world] allow_incompatible_datapacks`,
    /// default `false`). `BEICHEN_ALLOW_INCOMPATIBLE_DATAPACKS=1|true|yes` also enables it.
    pub allow_incompatible_datapacks: bool,
}

/// Serde view of the profile file — kept separate so `Profile` can hold a
/// validated `FeatureSet` instead of the raw name list.
#[derive(serde::Deserialize)]
#[serde(default)]
struct ProfileFile {
    name: String,
    features: Vec<String>,
    world: WorldFile,
}

impl Default for ProfileFile {
    fn default() -> Self {
        Self {
            name: String::new(),
            features: Vec::new(),
            world: WorldFile::default(),
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(default)]
struct WorldFile {
    source: String,
    dimensions: Vec<String>,
    seed: i64,
    gen_threads: Option<usize>,
    io_threads: Option<usize>,
    gen_cache_budget_mb: Option<u64>,
    region_zlib_level: Option<u32>,
    datapacks: Vec<String>,
    allow_incompatible_datapacks: bool,
    generate_missing: bool,
}

impl Default for WorldFile {
    fn default() -> Self {
        Self {
            source: "region".into(),
            dimensions: vec!["minecraft:overworld".into()],
            seed: 0,
            gen_threads: None,
            io_threads: None,
            gen_cache_budget_mb: None,
            region_zlib_level: None,
            datapacks: Vec::new(),
            allow_incompatible_datapacks: false,
            generate_missing: false,
        }
    }
}

/// Built-in standalone `"vanilla"` fallback used when `profiles/vanilla.toml`
/// does not exist on disk (e.g., dropping the prebuilt `beichenmc` binary into
/// an empty folder with zero config files). Unlike the repo's region-backed
/// test baseline (`profiles/vanilla.toml`), standalone mode enables live world
/// generation across the Overworld, Nether, and End with no hardcoded dev seed
/// (`level-seed` in `server.properties` overrides the default seed).
const EMBEDDED_PROFILE_VANILLA: &str = r#"name = "vanilla"

features = [
    "fluids",
    "fire",
    "random_ticks",
    "scheduled_ticks",
    "lighting",
    "weather",
    "day_cycle",
    "world_border",
    "item_entities",
    "experience_orbs",
    "projectiles",
    "explosions",
    "falling_blocks",
    "menus",
    "enchanting",
    "mobs",
    "mob_ai",
    "natural_spawning",
    "brewing",
    "nether",
    "end",
    "portals",
    "furnaces",
    "worldgen",
    "plugins",
    "spawners",
    "villagers",
    "vehicles",
    "raids",
]

[world]
source = "generate"
dimensions = ["minecraft:overworld", "minecraft:the_nether", "minecraft:the_end"]
datapacks = []
"#;
const EMBEDDED_PROFILE_VANILLA_GENERATE: &str = include_str!("../../../profiles/vanilla-generate.toml");
const EMBEDDED_PROFILE_SURVIVAL: &str = include_str!("../../../profiles/survival.toml");

impl Profile {
    /// Load + validate `profiles_dir/<name>.toml`. Every rejection aborts
    /// startup (the `profile <name>:` prefix keeps the failing file named).
    ///
    /// When `profiles_dir/<name>.toml` does not exist on disk (for example,
    /// running a standalone prebuilt `beichenmc` binary outside a source
    /// checkout), built-in `vanilla`, `vanilla-generate`, and `survival`
    /// profiles fall back to the compiled-in defaults.
    ///
    /// `settings_file` is the live `beichenmc.yml` when one exists: it is the
    /// whole truth and the seed beside the profile is ignored. `None` (tests)
    /// makes the seed the overlay on its own base defaults.
    pub fn load(
        profiles_dir: &Path,
        name: &str,
        settings_file: Option<&Path>,
    ) -> anyhow::Result<Profile> {
        let path: PathBuf = profiles_dir.join(format!("{name}.toml"));
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match name {
                "vanilla" => EMBEDDED_PROFILE_VANILLA.to_owned(),
                "vanilla-generate" => EMBEDDED_PROFILE_VANILLA_GENERATE.to_owned(),
                "survival" => EMBEDDED_PROFILE_SURVIVAL.to_owned(),
                _ => return Err(anyhow::anyhow!("profile {name}: reading {}: {e}", path.display())),
            },
            Err(e) => return Err(anyhow::anyhow!("profile {name}: reading {}: {e}", path.display())),
        };
        // `knobs` moved into `profiles/<name>.yml` (plan B2): a profile that still
        // carries it is a stale file, refused rather than silently ignored.
        let table: toml::Table = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("profile {name}: parsing {}: {e}", path.display()))?;
        anyhow::ensure!(
            !table.contains_key("knobs"),
            "profile {name}: {} still has `knobs`/`[knobs.*]`; those settings belong in \
             profiles/{name}.yml (beichenmc.yml layout), not the profile",
            path.display()
        );
        let file: ProfileFile = toml::from_str(&text)
            .map_err(|e| anyhow::anyhow!("profile {name}: parsing {}: {e}", path.display()))?;
        let seed = profiles_dir.join(format!("{name}.yml"));
        let seed = seed.is_file().then_some(seed);
        let settings = beichen_paper::load_settings(seed.as_deref(), settings_file)
            .map_err(|e| anyhow::anyhow!("profile {name}: {e}"))?;
        // Unknown keys and changed `# not wired` leaves: one line each per load.
        for warning in &settings.warnings {
            tracing::warn!("{warning}");
        }
        let knobs = settings.knobs.clone();
        // Per-world knobs: every `worlds:` entry resolves against the
        // profile knobs (validation already ran inside `load_settings`).
        let mut world_knobs = std::collections::BTreeMap::new();
        for world_name in settings.worlds.keys() {
            let resolved = settings
                .knobs_for(world_name)
                .map_err(|e| anyhow::anyhow!("profile {name}: worlds.{world_name}: {e}"))?
                .into_owned();
            world_knobs.insert(world_name.clone(), resolved);
        }
        let server_props_seed = settings.server_props_seed;

        let mut features = FeatureSet::default();
        for fname in &file.features {
            let f = Feature::from_name(fname)
                .ok_or_else(|| anyhow::anyhow!("profile {name}: unknown feature {fname}"))?;
            if !f.implemented() {
                anyhow::bail!("profile {name}: feature {} is not implemented", f.name());
            }
            features.insert(f);
        }
        for f in features.iter() {
            for &dep in f.requires() {
                if !features.contains(dep) {
                    anyhow::bail!("profile {name}: feature {} requires {}", f.name(), dep.name());
                }
            }
        }

        match file.world.source.as_str() {
            "region" => {
                // `generate_missing` runs the same live generator pool
                // `source = "generate"` does, only on region misses.
                if file.world.generate_missing && !features.contains(Feature::Worldgen) {
                    anyhow::bail!(
                        "profile {name}: [world] generate_missing requires the \
                         worldgen feature (add \"worldgen\" to features)"
                    );
                }
            }
            // W9: the live generator (dedicated threads, status pyramid).
            "generate" => {
                if !features.contains(Feature::Worldgen) {
                    anyhow::bail!(
                        "profile {name}: world source \"generate\" requires the \
                         worldgen feature (add \"worldgen\" to features)"
                    );
                }
                // Every dimension the generator has a biome preset for
                // (`server::preset_for`); other ids would silently fall
                // back to the overworld preset.
                for dim in &file.world.dimensions {
                    match dim.as_str() {
                        "minecraft:overworld" | "minecraft:the_nether" | "minecraft:the_end" => {}
                        other => anyhow::bail!(
                            "profile {name}: world source \"generate\" supports only \
                             [\"minecraft:overworld\", \"minecraft:the_nether\", \
                             \"minecraft:the_end\"] dimensions for now, not {other}"
                        ),
                    }
                }
            }
            other => anyhow::bail!(
                "profile {name}: unsupported world source {other} \
                 (expected \"region\" or \"generate\")"
            ),
        }

        if let Some(level) = file.world.region_zlib_level
            && level > 9
        {
            anyhow::bail!("profile {name}: world.region_zlib_level={level} out of range (0..=9)");
        }

        Ok(Profile {
            name: if file.name.is_empty() { name.to_string() } else { file.name },
            knobs,
            world_knobs,
            server_props_seed,
            features,
            world: WorldSpec {
                source: file.world.source,
                dimensions: file.world.dimensions,
                seed: file.world.seed,
                generate_missing: file.world.generate_missing,
                gen_threads: file
                    .world
                    .gen_threads
                    .unwrap_or_else(beichen_world::chunkgen::GenerateSpec::default_threads),
                io_threads: file.world.io_threads.unwrap_or(4).max(1),
                gen_cache_budget_mb: file
                    .world
                    .gen_cache_budget_mb
                    .unwrap_or(beichen_world::chunkgen::DEFAULT_CACHE_BUDGET_MB),
                region_zlib_level: file.world.region_zlib_level,
                datapacks: file.world.datapacks,
                allow_incompatible_datapacks: file.world.allow_incompatible_datapacks,
            },
        })
    }
}

/// Built-in tick system identifier dispatched by `beichen-server::tick`,
/// plus a `Custom` escape hatch for test/fault-injection hooks.
#[derive(Clone, Copy)]
pub enum SystemId {
    PumpEvents,
    ChunkIo,
    JournalRestore,
    PregenTick,
    NightSkip,
    Weather,
    DayTime,
    Thunder,
    WorldBorder,
    PlayersTick,
    ScoreboardPlayerCriteria,
    RefreshTicketLevels,
    EntitySync,
    PosesTick,
    Housekeeping,
    HandlingTickBegin,
    TickLevelScheduled,
    RecheckOpeners,
    TickLevelRandom,
    FlushLevelEventsBeforeBlockUpdates,
    FlushBlockUpdates,
    TickLevelBlockEvents,
    HandlingTickEnd,
    EmptyTime,
    TickLevelMovingPistons,
    HopperTick,
    CrafterTick,
    SculkSensorTick,
    ClearInvalidSignEditors,
    BrewingTick,
    FurnaceTick,
    CampfireTick,
    SpawnerTick,
    TrialSpawnerTick,
    VaultTick,
    CreakingHeartTick,
    BeehiveTick,
    JukeboxTick,
    EndGatewayTick,
    PotentSulfurTick,
    BeaconTick,
    ConduitTick,
    DaylightDetectorTick,
    RegionJobsTick,
    FlushLevelEvents,
    RegionJobsLightFlush,
    NaturalSpawn,
    HealthTick,
    EntitiesTick,
    TickRiders,
    EndFightTick,
    RaidsTick,
    GameHookTick,
    CrossLevelFlush,
    /// Test / debug-fault hook receiving `&mut dyn HostOps`.
    Custom(fn(&mut dyn crate::hooks::HostOps)),
}

/// One entry of `ServerCore::systems` — a `Server::tick` section.
/// `phase` is the watchdog/`/tps phases` id (`crate::tick_phase::phase::*`);
/// `id` selects the tick system dispatched by `beichen-server`.
#[derive(Clone, Copy)]
pub struct SystemEntry {
    pub phase: u8,
    pub id: SystemId,
}

/// Mirror the resolved `Config` (the `server.properties` values) onto
/// `knobs.server`, so every knob reader sees what this server runs with —
/// whatever of the seed, the live settings file or `server.toml` provided it.
pub fn fill_knobs_server_from_config(
    knobs: &mut beichen_paper::Knobs,
    config: &beichen_net::config::Config,
) {
    knobs.server.difficulty = match config.difficulty.as_str() {
        "peaceful" => beichen_paper::Difficulty::Peaceful,
        "normal" => beichen_paper::Difficulty::Normal,
        "hard" => beichen_paper::Difficulty::Hard,
        _ => beichen_paper::Difficulty::Easy,
    };
    knobs.server.hardcore = config.hardcore;
    knobs.server.view_distance = config.view_distance;
    knobs.server.simulation_distance = config.simulation_distance;
    knobs.server.allow_flight = config.allow_flight;
    knobs.server.allow_nether = config.allow_nether;
    knobs.server.spawn_protection = config.spawn_protection;
    knobs.server.entity_broadcast_range_percentage = config.entity_broadcast_range_percentage;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_profiles_load_without_profiles_dir() {
        let missing = Path::new("__nonexistent_cold_dir__/profiles");
        for name in ["vanilla", "vanilla-generate", "survival"] {
            let p = Profile::load(missing, name, None)
                .unwrap_or_else(|e| panic!("embedded fallback for {name} failed: {e}"));
            assert_eq!(p.name, name);
            assert_eq!(
                p.world.source, "generate",
                "embedded standalone profile {name} must auto-generate terrain"
            );
        }
        let vanilla = Profile::load(missing, "vanilla", None).unwrap();
        assert_eq!(
            vanilla.world.dimensions,
            vec![
                "minecraft:overworld".to_string(),
                "minecraft:the_nether".to_string(),
                "minecraft:the_end".to_string(),
            ]
        );
        assert_eq!(vanilla.world.seed, 0, "standalone default must not hardcode a dev seed");
        for f in Feature::ALL.iter().copied().filter(|f| f.implemented()) {
            assert!(
                vanilla.features.contains(f),
                "embedded vanilla profile is missing implemented feature {}",
                f.name()
            );
        }
        let survival = Profile::load(missing, "survival", None).unwrap();
        assert_eq!(
            survival.world.dimensions,
            vec![
                "minecraft:overworld".to_string(),
                "minecraft:the_nether".to_string(),
                "minecraft:the_end".to_string(),
            ]
        );
        assert_eq!(survival.world.seed, 0, "survival profile must not hardcode a dev seed");
        assert!(Profile::load(missing, "does-not-exist", None).is_err());
    }
}
