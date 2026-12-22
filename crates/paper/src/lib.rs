//! Paper / Purpur / Spigot / Bukkit gameplay knobs.
//!
//! This crate is the settings catalogue: `Knobs::base` fills
//! vanilla-equivalent, Paper, or Purpur defaults; `settings` holds the
//! `beichenmc.yml` schema, loader and writer.
//!
//! Each field's doc comment carries `/// YAML: <segs>` — the `beichenmc.yml`
//! path the settings layer wires it to (`server-properties/<key>` for
//! `server.properties` keys, which are not part of the YAML tree).

#![forbid(unsafe_code)]

pub mod commands_yml;
pub mod settings;

use std::collections::BTreeMap;
use std::io::IsTerminal;

pub use settings::{
    LeafType, SECTIONS, SERVER_PROPS, SchemaEntry, Settings, WIRED, Wired, default_tree,
    load_settings, render_file, schema, tree_from_knobs,
};

use serde::{Deserialize, Serialize};

/// Which default set `Knobs::base` loaded. Profile overrides do not change this.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KnobBase {
    Vanilla,
    Paper,
    Purpur,
}

impl KnobBase {
    /// The `beichenmc.yml` `base:` spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Vanilla => "vanilla",
            Self::Paper => "paper",
            Self::Purpur => "purpur",
        }
    }
}

/// Full knob bundle for one server profile.
///
/// Not `Copy`: `Beichen` owns `String` fields. Each field's doc comment
/// carries the `beichenmc.yml` path (`/// YAML:`) the settings layer wires.
#[derive(Clone, Debug, PartialEq)]
pub struct Knobs {
    pub base: KnobBase,
    pub paper_world: PaperWorld,
    pub paper_global: PaperGlobal,
    pub spigot: Spigot,
    pub bukkit: Bukkit,
    pub purpur: Purpur,
    /// `server.properties` keys (`server-properties/<key>`) — not part of
    /// the YAML tree.
    pub server: ServerProps,
    /// `beichen:` — BeichenMC's own keys.
    pub beichen: Beichen,
}

impl Knobs {
    /// Fill vanilla-equivalent, Paper, or Purpur (Paper + Purpur) defaults.
    pub fn base(kind: KnobBase) -> Self {
        let mut knobs = Self {
            base: kind,
            paper_world: PaperWorld::vanilla(),
            paper_global: PaperGlobal::vanilla(),
            spigot: Spigot::vanilla(),
            bukkit: Bukkit::vanilla(),
            purpur: Purpur::vanilla(),
            server: ServerProps::vanilla(),
            beichen: Beichen::defaults(),
        };
        match kind {
            KnobBase::Vanilla => {}
            KnobBase::Paper => knobs.apply_paper_defaults(),
            KnobBase::Purpur => {
                knobs.apply_paper_defaults();
                knobs.apply_purpur_defaults();
            }
        }
        knobs
    }

    fn apply_paper_defaults(&mut self) {
        self.paper_world = PaperWorld::paper();
        self.paper_global = PaperGlobal::paper();
        self.spigot = Spigot::paper();
        self.bukkit = Bukkit::paper();
        self.server = ServerProps::paper();
        // Purpur-only fields stay at their vanilla-equivalent values.
    }

    fn apply_purpur_defaults(&mut self) {
        self.purpur = Purpur::purpur();
    }
}

// ---------------------------------------------------------------------------
// Spigot
// ---------------------------------------------------------------------------

/// Spigot world knobs (`org.spigotmc.SpigotWorldConfig`).
#[derive(Clone, Debug, PartialEq)]
pub struct Spigot {
    /// Vanilla: `0.0` = do not apply the Spigot inflate override; vanilla
    /// `ItemEntity.mergeWithNeighbours` uses `inflate(0.5, 0.0, 0.5)`
    /// (`ItemEntity`).
    /// Paper/Spigot default: `0.5` (`SpigotWorldConfig`), which is
    /// the same radius the Paper patch then feeds to `inflate`.
    /// YAML: spigot/world-settings/default/merge-radius/item
    pub item_merge_radius: f64,
    /// Vanilla: `0.0` = no extra Spigot scan. Vanilla merge is
    /// `ExperienceOrb.ORB_MERGE_DISTANCE = 0.5` (`ExperienceOrb`).
    /// Paper/Spigot default: `-1` (`SpigotWorldConfig`) meaning
    /// "leave vanilla orb merge alone".
    /// YAML: spigot/world-settings/default/merge-radius/exp
    pub exp_merge_radius: f64,
    /// Vanilla / Paper default: `6000` ticks (`ItemEntity`,
    /// `SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/item-despawn-rate
    pub item_despawn_rate: i32,
    /// Vanilla / Paper default: `1200` ticks (`AbstractArrow`,
    /// `SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/arrow-despawn-rate
    pub arrow_despawn_rate: i32,
    /// Vanilla / Paper default: same as arrows (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/trident-despawn-rate
    pub trident_despawn_rate: i32,
    /// Vanilla / Paper default: `8` chunks (`SpigotWorldConfig`
    /// comment `// Paper - Vanilla`).
    /// YAML: spigot/world-settings/default/mob-spawn-range
    pub mob_spawn_range: i32,
    /// YAML: spigot/world-settings/default/entity-activation-range/*
    pub entity_activation_range: EntityActivationRange,
    /// YAML: spigot/world-settings/default/entity-tracking-range/*
    pub entity_tracking_range: EntityTrackingRange,
    /// Vanilla: no cap (`i32::MAX`). Paper default: `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/max-tnt-per-tick
    pub max_tnt_per_tick: i32,
    /// Spigot `max-health` cap on the `max_health` attribute
    /// (`SpigotWorldConfig.maxHealth`; vanilla `Attributes` uses
    /// `1024.0`). Paper default: `1024.0`.
    /// YAML: spigot/settings/attribute/maxHealth/max
    pub max_health: f64,
    /// Spigot `max-absorption` cap on the `max_absorption` attribute
    /// (`SpigotWorldConfig.maxAbsorption`; vanilla `Attributes` uses
    /// `2048.0`). Paper default: `2048.0`.
    /// YAML: spigot/settings/attribute/maxAbsorption/max
    pub max_absorption: f64,
    /// Spigot `attack-damage` cap on the `attack_damage` attribute
    /// (`SpigotWorldConfig.attackDamage`; vanilla `Attributes`
    /// uses `2048.0`). Paper default: `2048.0`.
    /// YAML: spigot/settings/attribute/attackDamage/max
    pub attack_damage: f64,
    /// Spigot `movement-speed` cap on the `movement_speed` attribute
    /// (`SpigotWorldConfig.movementSpeed`; vanilla `Attributes`
    /// uses `1024.0`). Paper default: `1024.0`.
    /// YAML: spigot/settings/attribute/movementSpeed/max
    pub movement_speed: f64,
    /// Spigot `settings.save-user-cache-on-stop-only` (default `false`).
    /// When `true`, `usercache.json` is flushed only on server shutdown rather
    /// than after every profile update.
    /// YAML: spigot/settings/save-user-cache-on-stop-only
    pub save_user_cache_on_stop_only: bool,
    /// Spigot `commands.enable-spam-exclusions` (default `false`).
    /// When `true`, commands whose prefix matches `spam_exclusions` bypass
    /// the per-connection command rate-spam counter.
    /// YAML: spigot/commands/enable-spam-exclusions
    pub enable_spam_exclusions: bool,
    /// Spigot `commands.spam-exclusions` (default `["/skill"]`).
    /// Command prefixes exempt from command spam throttling when
    /// `enable_spam_exclusions` is `true`.
    /// YAML: spigot/commands/spam-exclusions
    pub spam_exclusions: Vec<String>,
}

impl Spigot {
    fn vanilla() -> Self {
        Self {
            item_merge_radius: 0.0,
            exp_merge_radius: 0.0,
            item_despawn_rate: 6000,
            arrow_despawn_rate: 1200,
            trident_despawn_rate: 1200,
            mob_spawn_range: 8,
            entity_activation_range: EntityActivationRange::vanilla(),
            entity_tracking_range: EntityTrackingRange::vanilla(),
            max_tnt_per_tick: i32::MAX,
            max_health: 1024.0,
            max_absorption: 2048.0,
            attack_damage: 2048.0,
            movement_speed: 1024.0,
            save_user_cache_on_stop_only: false,
            enable_spam_exclusions: false,
            spam_exclusions: vec!["/skill".to_string()],
        }
    }

    fn paper() -> Self {
        Self {
            item_merge_radius: 0.5,
            exp_merge_radius: -1.0,
            item_despawn_rate: 6000,
            arrow_despawn_rate: 1200,
            trident_despawn_rate: 1200,
            mob_spawn_range: 8,
            entity_activation_range: EntityActivationRange::paper(),
            entity_tracking_range: EntityTrackingRange::paper(),
            max_tnt_per_tick: 100,
            max_health: 1024.0,
            max_absorption: 2048.0,
            attack_damage: 2048.0,
            movement_speed: 1024.0,
            save_user_cache_on_stop_only: false,
            enable_spam_exclusions: false,
            spam_exclusions: vec!["/skill".to_string()],
        }
    }
}

/// Spigot `entity-activation-range` — the full set Paper's
/// `ActivationRange` (`0005-Entity-Activation-Range-2.0.patch`) reads off
/// `SpigotWorldConfig` (`SpigotWorldConfig`): the per-category
/// ranges, the `wake-up-inactive` limits, the villager work/panic
/// immunities, the tick-inactive-villagers switch and the spectator switch.
/// `0` = disabled (vanilla has no EAR; all ranges `0` = every entity always
/// active, `01_vanilla_equivalent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityActivationRange {
    /// Paper default `32` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/animals
    pub animals: i32,
    /// Paper default `32` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/monsters
    pub monsters: i32,
    /// Paper default `64` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/raiders
    pub raiders: i32,
    /// Paper default `16` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/misc
    pub misc: i32,
    /// Paper default `16` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/water
    pub water: i32,
    /// Paper default `32` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/villagers
    pub villagers: i32,
    /// Paper default `32` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/flying-monsters
    pub flying_monsters: i32,
    /// `wake-up-inactive.animals-max-per-tick`; Paper default `4`
    /// (`SpigotWorldConfig`). `Level.wakeupInactiveRemainingAnimals`
    /// refills by one per tick up to this cap.
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/animals-max-per-tick
    pub wake_up_inactive_animals_max_per_tick: i32,
    /// `wake-up-inactive.animals-every`; Paper default `1200`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/animals-every
    pub wake_up_inactive_animals_every: i32,
    /// `wake-up-inactive.animals-for`; Paper default `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/animals-for
    pub wake_up_inactive_animals_for: i32,
    /// `wake-up-inactive.monsters-max-per-tick`; Paper default `8`
    /// (`SpigotWorldConfig`). Also the RAIDER budget
    /// (`checkInactiveWakeup` folds MONSTER and RAIDER into one arm).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/monsters-max-per-tick
    pub wake_up_inactive_monsters_max_per_tick: i32,
    /// `wake-up-inactive.monsters-every`; Paper default `400`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/monsters-every
    pub wake_up_inactive_monsters_every: i32,
    /// `wake-up-inactive.monsters-for`; Paper default `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/monsters-for
    pub wake_up_inactive_monsters_for: i32,
    /// `wake-up-inactive.villagers-max-per-tick`; Paper default `4`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/villagers-max-per-tick
    pub wake_up_inactive_villagers_max_per_tick: i32,
    /// `wake-up-inactive.villagers-every`; Paper default `600`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/villagers-every
    pub wake_up_inactive_villagers_every: i32,
    /// `wake-up-inactive.villagers-for`; Paper default `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/villagers-for
    pub wake_up_inactive_villagers_for: i32,
    /// `wake-up-inactive.flying-monsters-max-per-tick`; Paper default `8`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/flying-monsters-max-per-tick
    pub wake_up_inactive_flying_max_per_tick: i32,
    /// `wake-up-inactive.flying-monsters-every`; Paper default `200`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/flying-monsters-every
    pub wake_up_inactive_flying_every: i32,
    /// `wake-up-inactive.flying-monsters-for`; Paper default `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/wake-up-inactive/flying-monsters-for
    pub wake_up_inactive_flying_for: i32,
    /// `villagers-work-immunity-after`; Paper default `100`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/villagers-work-immunity-after
    pub villagers_work_immunity_after: i32,
    /// `villagers-work-immunity-for`; Paper default `20`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/villagers-work-immunity-for
    pub villagers_work_immunity_for: i32,
    /// `villagers-active-for-panic`; Paper default `true`
    /// (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-activation-range/villagers-active-for-panic
    pub villagers_active_for_panic: bool,
    /// Paper default `true` (`SpigotWorldConfig`). `false` skips
    /// the villager brain for inactive villagers (`Villager.inactiveTick`'s
    /// `customServerAiStep(level, true)`).
    /// YAML: spigot/world-settings/default/entity-activation-range/tick-inactive-villagers
    pub tick_inactive_villagers: bool,
    /// `ignore-spectators`; Paper default `false`
    /// (`SpigotWorldConfig`). `true` skips spectator players in
    /// `activateEntities` (their activation boxes still refresh).
    /// YAML: spigot/world-settings/default/entity-activation-range/ignore-spectators
    pub ignore_spectators: bool,
}

impl EntityActivationRange {
    fn vanilla() -> Self {
        Self {
            animals: 0,
            monsters: 0,
            raiders: 0,
            misc: 0,
            water: 0,
            villagers: 0,
            flying_monsters: 0,
            wake_up_inactive_animals_max_per_tick: 4,
            wake_up_inactive_animals_every: 1200,
            wake_up_inactive_animals_for: 100,
            wake_up_inactive_monsters_max_per_tick: 8,
            wake_up_inactive_monsters_every: 400,
            wake_up_inactive_monsters_for: 100,
            wake_up_inactive_villagers_max_per_tick: 4,
            wake_up_inactive_villagers_every: 600,
            wake_up_inactive_villagers_for: 100,
            wake_up_inactive_flying_max_per_tick: 8,
            wake_up_inactive_flying_every: 200,
            wake_up_inactive_flying_for: 100,
            villagers_work_immunity_after: 100,
            villagers_work_immunity_for: 20,
            villagers_active_for_panic: true,
            tick_inactive_villagers: true,
            ignore_spectators: false,
        }
    }

    fn paper() -> Self {
        Self {
            animals: 32,
            monsters: 32,
            raiders: 64,
            misc: 16,
            water: 16,
            villagers: 32,
            flying_monsters: 32,
            wake_up_inactive_animals_max_per_tick: 4,
            wake_up_inactive_animals_every: 1200,
            wake_up_inactive_animals_for: 100,
            wake_up_inactive_monsters_max_per_tick: 8,
            wake_up_inactive_monsters_every: 400,
            wake_up_inactive_monsters_for: 100,
            wake_up_inactive_villagers_max_per_tick: 4,
            wake_up_inactive_villagers_every: 600,
            wake_up_inactive_villagers_for: 100,
            wake_up_inactive_flying_max_per_tick: 8,
            wake_up_inactive_flying_every: 200,
            wake_up_inactive_flying_for: 100,
            villagers_work_immunity_after: 100,
            villagers_work_immunity_for: 20,
            villagers_active_for_panic: true,
            tick_inactive_villagers: true,
            ignore_spectators: false,
        }
    }
}

/// Spigot `entity-tracking-range`, in blocks.
///
/// Vanilla values are `EntityType.clientTrackingRange` (chunks) × 16. The
/// builder default is `5` chunks (`EntityType`).
///
/// A Spigot base picks the field by the entity's **activation type**, not by a
/// hand-written type list: `TrackingRange.getEntityTrackingRange`
/// (`paper-server/src/main/java/org/spigotmc/TrackingRange`, the
/// 26.3 `org/spigotmc/TrackingRange.class` bytecode identical) returns
/// `players` for a `ServerPlayer`, `serverViewDistance << 4` for an
/// `EnderDragon`, `monsters` for RAIDER / MONSTER / FLYING_MONSTER, `animals`
/// for WATER / VILLAGER / ANIMAL, and for MISC splits `misc` (`ItemFrame`,
/// `Painting`, `ItemEntity`, `ExperienceOrb`), `display` (`Display`) and
/// `other` (everything else) — then `ChunkMap.TrackedEntity.getEffectiveRange`
/// scales it by `entity-broadcast-range-percentage`
/// (`MinecraftServer.getScaledTrackingDistance`,
/// `DedicatedServer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityTrackingRange {
    /// Vanilla: player `32` chunks (`EntityType`) × 16 = `512`.
    /// Spigot default: `128` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-tracking-range/players
    pub players: i32,
    /// Vanilla has no category; the base value is
    /// `EntityType.clientTrackingRange` per type.
    /// Spigot default: `96` (`SpigotWorldConfig`).
    /// WATER / VILLAGER / ANIMAL activation types.
    /// YAML: spigot/world-settings/default/entity-tracking-range/animals
    pub animals: i32,
    /// Vanilla has no category; the base value is
    /// `EntityType.clientTrackingRange` per type.
    /// Spigot default: `96` (`SpigotWorldConfig`).
    /// RAIDER / MONSTER / FLYING_MONSTER activation types.
    /// YAML: spigot/world-settings/default/entity-tracking-range/monsters
    pub monsters: i32,
    /// Vanilla: item / XP orb `6` chunks (`EntityType`) × 16 = `96`.
    /// Spigot default: `96` (`SpigotWorldConfig`).
    /// `ItemFrame`, `Painting`, `ItemEntity` and `ExperienceOrb` only — an
    /// arrow, TNT or minecart is MISC but falls through to `other`.
    /// YAML: spigot/world-settings/default/entity-tracking-range/misc
    pub misc: i32,
    /// Vanilla has no category (`TrackedEntity` pairs every type by its own
    /// `clientTrackingRange`).
    /// Spigot default: `128` (`SpigotWorldConfig`).
    /// `block_display` / `item_display` / `text_display` (`Display`).
    /// YAML: spigot/world-settings/default/entity-tracking-range/display
    pub display: i32,
    /// Vanilla: builder default `5` chunks (`EntityType`) × 16 = `80`.
    /// Spigot default: `64` (`SpigotWorldConfig`).
    /// YAML: spigot/world-settings/default/entity-tracking-range/other
    pub other: i32,
}

impl EntityTrackingRange {
    /// The vanilla base never reads a category field: `tracking_range_for_knobs`
    /// returns `EntityType.clientTrackingRange * 16` before touching them. The
    /// three are still the Spigot defaults rather than `0`, because a rendered
    /// `beichenmc.yml` is a template another base can load, and a `0` range
    /// means "never track" (`ChunkMap.addEntity`: `if (range != 0)`).
    fn vanilla() -> Self {
        Self {
            players: 32 * 16,
            animals: 96,
            monsters: 96,
            misc: 6 * 16,
            display: 128,
            other: 5 * 16,
        }
    }

    fn paper() -> Self {
        Self {
            players: 128,
            animals: 96,
            monsters: 96,
            misc: 96,
            display: 128,
            other: 64,
        }
    }
}

// ---------------------------------------------------------------------------
// Bukkit
// ---------------------------------------------------------------------------

/// Bukkit.yml knobs (`paper-server/src/main/resources/configurations/bukkit.yml`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bukkit {
    /// Vanilla / Paper default: `true` (`bukkit.yml:13`).
    /// YAML: bukkit/settings/allow-end
    pub allow_end: bool,
    /// YAML: bukkit/spawn-limits/<category>
    pub spawn_limits: SpawnLimits,
    /// Bukkit `chunk-gc.period-in-ticks` (default `600`; `<= 0` disables GC).
    /// YAML: bukkit/chunk-gc/period-in-ticks
    pub chunk_gc_period_in_ticks: i32,
    /// YAML: bukkit/ticks-per/<category>-spawns
    pub ticks_per: TicksPer,
}

impl Bukkit {
    fn vanilla() -> Self {
        Self {
            allow_end: true,
            spawn_limits: SpawnLimits::vanilla(),
            chunk_gc_period_in_ticks: 600,
            ticks_per: TicksPer::vanilla(),
        }
    }

    fn paper() -> Self {
        // Paper ships vanilla spawn caps / intervals in bukkit.yml.
        Self::vanilla()
    }
}

/// Bukkit `spawn-limits`, matching `MobCategory` maxima when at vanilla.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnLimits {
    /// Vanilla: `70` (`MobCategory`). Paper `bukkit.yml:25`.
    /// YAML: bukkit/spawn-limits/monsters
    pub monsters: i32,
    /// Vanilla: `10` (`MobCategory`). Paper `bukkit.yml:26`.
    /// YAML: bukkit/spawn-limits/animals
    pub animals: i32,
    /// Vanilla: `5` (`MobCategory` `WATER_CREATURE`). Paper `bukkit.yml:27`.
    /// YAML: bukkit/spawn-limits/water-animals
    pub water_animals: i32,
    /// Vanilla: `20` (`MobCategory`). Paper `bukkit.yml:28`.
    /// YAML: bukkit/spawn-limits/water-ambient
    pub water_ambient: i32,
    /// Vanilla: `5` (`MobCategory`). Paper `bukkit.yml:29`.
    /// YAML: bukkit/spawn-limits/water-underground-creature
    pub water_underground_creature: i32,
    /// Vanilla: `5` (`MobCategory`). Paper `bukkit.yml:30`.
    /// YAML: bukkit/spawn-limits/axolotls
    pub axolotls: i32,
    /// Vanilla: `15` (`MobCategory`). Paper `bukkit.yml:31`.
    /// YAML: bukkit/spawn-limits/ambient
    pub ambient: i32,
}

impl SpawnLimits {
    fn vanilla() -> Self {
        Self {
            monsters: 70,
            animals: 10,
            water_animals: 5,
            water_ambient: 20,
            water_underground_creature: 5,
            axolotls: 5,
            ambient: 15,
        }
    }
}

/// Bukkit `ticks-per`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TicksPer {
    /// Vanilla / Paper default: `400` (`bukkit.yml:35`).
    /// YAML: bukkit/ticks-per/animal-spawns
    pub animal_spawns: i32,
    /// Vanilla / Paper default: `1` (`bukkit.yml:36`).
    /// YAML: bukkit/ticks-per/monster-spawns
    pub monster_spawns: i32,
    /// Vanilla / Paper default: `1`.
    /// YAML: bukkit/ticks-per/water-spawns
    pub water_spawns: i32,
    /// Vanilla / Paper default: `1`.
    /// YAML: bukkit/ticks-per/water-ambient-spawns
    pub water_ambient_spawns: i32,
    /// Vanilla / Paper default: `1`.
    /// YAML: bukkit/ticks-per/water-underground-creature-spawns
    pub water_underground_creature_spawns: i32,
    /// Vanilla / Paper default: `1`.
    /// YAML: bukkit/ticks-per/axolotl-spawns
    pub axolotl_spawns: i32,
    /// Vanilla / Paper default: `1`.
    /// YAML: bukkit/ticks-per/ambient-spawns
    pub ambient_spawns: i32,
}

impl TicksPer {
    fn vanilla() -> Self {
        Self {
            animal_spawns: 400,
            monster_spawns: 1,
            water_spawns: 1,
            water_ambient_spawns: 1,
            water_underground_creature_spawns: 1,
            axolotl_spawns: 1,
            ambient_spawns: 1,
        }
    }
}

// ---------------------------------------------------------------------------
// server.properties
// ---------------------------------------------------------------------------

/// Dedicated-server properties that affect combat / spawning / chunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerProps {
    /// Vanilla / Paper default: `true`. Paper 26.1.2 migrates this into
    /// `GlobalConfiguration.misc.enableNether` (`GlobalConfiguration`,
    /// `CURRENT_VERSION = 31` at `GlobalConfiguration`); production
    /// Meetups still has `allow-nether=false` in `server.properties`.
    /// YAML: server-properties/allow-nether
    pub allow_nether: bool,
    /// Vanilla / Paper default: `100` (`DedicatedServerProperties`).
    /// YAML: server-properties/entity-broadcast-range-percentage
    pub entity_broadcast_range_percentage: i32,
    /// Vanilla default: `easy` (`DedicatedServerProperties`).
    /// YAML: server-properties/difficulty
    pub difficulty: Difficulty,
    /// Vanilla default: `false` (`DedicatedServerProperties`).
    /// YAML: server-properties/hardcore
    pub hardcore: bool,
    /// Vanilla default: `10` (`DedicatedServerProperties`).
    /// YAML: server-properties/simulation-distance
    pub simulation_distance: i32,
    /// Vanilla default: `10` (`DedicatedServerProperties`).
    /// YAML: server-properties/view-distance
    pub view_distance: i32,
    /// Vanilla default: `16` (`DedicatedServerProperties`).
    /// YAML: server-properties/spawn-protection
    pub spawn_protection: i32,
    /// Vanilla default: `false` (`DedicatedServerProperties`).
    /// YAML: server-properties/allow-flight
    pub allow_flight: bool,
}

impl ServerProps {
    fn vanilla() -> Self {
        Self {
            allow_nether: true,
            entity_broadcast_range_percentage: 100,
            difficulty: Difficulty::Easy,
            hardcore: false,
            simulation_distance: 10,
            view_distance: 10,
            spawn_protection: 16,
            allow_flight: false,
        }
    }

    fn paper() -> Self {
        Self::vanilla()
    }
}

/// `server.properties` `difficulty`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Difficulty {
    Peaceful,
    Easy,
    Normal,
    Hard,
}

impl Difficulty {
    /// The `server.properties`/`beichenmc.yml` spelling.
    pub fn name(self) -> &'static str {
        match self {
            Self::Peaceful => "peaceful",
            Self::Easy => "easy",
            Self::Normal => "normal",
            Self::Hard => "hard",
        }
    }

    pub(crate) fn from_cfg(s: &str) -> Result<Self, String> {
        match s {
            "peaceful" => Ok(Self::Peaceful),
            "easy" => Ok(Self::Easy),
            "normal" => Ok(Self::Normal),
            "hard" => Ok(Self::Hard),
            other => Err(format!("unknown knob server.difficulty value {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Paper world / global
// ---------------------------------------------------------------------------

/// Soft/hard despawn range override for one `MobCategory`
/// (`paper-world/entities/spawning/despawn-ranges/<category>`).
/// `None` means `"default"` (use vanilla distance).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DespawnRange {
    pub soft: Option<i32>,
    pub hard: Option<i32>,
}

/// Paper per-category despawn range overrides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DespawnRanges {
    pub ambient: DespawnRange,
    pub axolotls: DespawnRange,
    pub creature: DespawnRange,
    pub misc: DespawnRange,
    pub monster: DespawnRange,
    pub underground_water_creature: DespawnRange,
    pub water_ambient: DespawnRange,
    pub water_creature: DespawnRange,
}

impl DespawnRanges {
    /// Look up the soft/hard override pair by vanilla `MobCategory` name.
    pub fn for_category(&self, name: &str) -> DespawnRange {
        match name {
            "ambient" => self.ambient,
            "axolotls" => self.axolotls,
            "creature" => self.creature,
            "misc" => self.misc,
            "monster" => self.monster,
            "underground_water_creature" => self.underground_water_creature,
            "water_ambient" => self.water_ambient,
            "water_creature" => self.water_creature,
            _ => DespawnRange::default(),
        }
    }

    /// Resolve effective soft despawn distance (blocks), falling back to `vanilla_default` (32).
    pub fn soft_distance(&self, category_name: &str, vanilla_default: f64) -> f64 {
        self.for_category(category_name)
            .soft
            .map(|v| v.max(0) as f64)
            .unwrap_or(vanilla_default)
    }

    /// Resolve effective hard despawn distance (blocks), falling back to `vanilla_default` (128/64).
    pub fn hard_distance(&self, category_name: &str, vanilla_default: f64) -> f64 {
        self.for_category(category_name)
            .hard
            .map(|v| v.max(0) as f64)
            .unwrap_or(vanilla_default)
    }
}

/// Paper per-world `entities.spawning.spawn-limits` overrides (`-1` = inherit `bukkit.spawn-limits`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaperSpawnLimits {
    pub ambient: i32,
    pub axolotls: i32,
    pub creature: i32,
    pub monster: i32,
    pub underground_water_creature: i32,
    pub water_ambient: i32,
    pub water_creature: i32,
}

impl PaperSpawnLimits {
    fn inherit() -> Self {
        Self {
            ambient: -1,
            axolotls: -1,
            creature: -1,
            monster: -1,
            underground_water_creature: -1,
            water_ambient: -1,
            water_creature: -1,
        }
    }
}

/// Paper per-world `entities.spawning.ticks-per-spawn` overrides (`-1` = inherit `bukkit.ticks-per`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaperTicksPerSpawn {
    pub ambient: i32,
    pub axolotls: i32,
    pub creature: i32,
    pub monster: i32,
    pub underground_water_creature: i32,
    pub water_ambient: i32,
    pub water_creature: i32,
}

impl PaperTicksPerSpawn {
    fn inherit() -> Self {
        Self {
            ambient: -1,
            axolotls: -1,
            creature: -1,
            monster: -1,
            underground_water_creature: -1,
            water_ambient: -1,
            water_creature: -1,
        }
    }
}

/// Paper `tick-rates` throttles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaperTickRates {
    /// YAML: paper-world/tick-rates/grass-spread
    pub grass_spread: i32,
    /// YAML: paper-world/tick-rates/dry-farmland
    pub dry_farmland: i32,
    /// YAML: paper-world/tick-rates/wet-farmland
    pub wet_farmland: i32,
    /// YAML: paper-world/tick-rates/mob-spawner
    pub mob_spawner: i32,
    /// YAML: paper-world/tick-rates/container-update
    pub container_update: i32,
    /// YAML: paper-world/tick-rates/behavior
    pub behavior: BTreeMap<String, BTreeMap<String, i32>>,
    /// YAML: paper-world/tick-rates/sensor
    pub sensor: BTreeMap<String, BTreeMap<String, i32>>,
}

impl PaperTickRates {
    fn default_rates() -> Self {
        let mut behavior = BTreeMap::new();
        let mut v_beh = BTreeMap::new();
        v_beh.insert("validatenearbypoi".to_string(), -1);
        behavior.insert("villager".to_string(), v_beh);

        let mut sensor = BTreeMap::new();
        let mut v_sen = BTreeMap::new();
        v_sen.insert("secondarypoisensor".to_string(), 40);
        sensor.insert("villager".to_string(), v_sen);

        Self {
            grass_spread: 1,
            dry_farmland: 1,
            wet_farmland: 1,
            mob_spawner: 1,
            container_update: 1,
            behavior,
            sensor,
        }
    }

    /// Look up a configured behavior rate (`mob` + `behavior_name`, lowercase).
    /// Returns `Some(ticks)` when explicitly configured to `>= 1`.
    pub fn behavior_rate(&self, mob: &str, name: &str) -> Option<i32> {
        self.behavior
            .get(mob)
            .and_then(|m| m.get(name))
            .copied()
            .filter(|&v| v > 0)
    }

    /// Look up a configured sensor rate (`mob` + `sensor_name`, lowercase).
    /// Returns `Some(ticks)` when explicitly configured to `>= 1`.
    pub fn sensor_rate(&self, mob: &str, name: &str) -> Option<i32> {
        self.sensor
            .get(mob)
            .and_then(|m| m.get(name))
            .copied()
            .filter(|&v| v > 0)
    }
}

fn default_entity_per_chunk_save_limit() -> BTreeMap<String, i32> {
    let mut m = BTreeMap::new();
    for k in [
        "arrow",
        "ender_pearl",
        "experience_orb",
        "fireball",
        "small_fireball",
        "snowball",
    ] {
        m.insert(k.to_string(), -1);
    }
    m
}

/// Paper world knobs (`io.papermc.paper.configuration.WorldConfiguration`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaperWorld {
    /// Vanilla-equivalent: `false` (global caps only). Paper default: `true`
    /// (`WorldConfiguration`).
    /// YAML: paper-world/entities/spawning/per-player-mob-spawns
    pub per_player_mob_spawns: bool,
    /// YAML: paper-world/entities/spawning/despawn-ranges
    pub despawn_ranges: DespawnRanges,
    /// YAML: paper-world/entities/spawning/spawn-limits
    pub spawn_limits: PaperSpawnLimits,
    /// YAML: paper-world/entities/spawning/ticks-per-spawn
    pub ticks_per_spawn: PaperTicksPerSpawn,
    /// YAML: paper-world/entities/behavior/pillager-patrols/disable
    pub disable_pillager_patrols: bool,
    /// YAML: paper-world/entities/behavior/zombies-target-turtle-eggs
    pub zombies_target_turtle_eggs: bool,
    /// YAML: paper-world/entities/armor-stands/tick
    pub armor_stands_tick: bool,
    /// YAML: paper-world/entities/armor-stands/do-collision-entity-lookups
    pub armor_stands_do_collision_entity_lookups: bool,
    /// YAML: paper-world/collisions/max-entity-collisions
    pub max_entity_collisions: i32,
    /// YAML: paper-world/collisions/allow-player-cramming-damage
    pub allow_player_cramming_damage: bool,
    /// YAML: paper-world/collisions/fix-climbing-bypassing-cramming-rule
    pub fix_climbing_bypassing_cramming_rule: bool,
    /// YAML: paper-world/environment/treasure-maps/find-already-discovered/loot-tables
    pub treasure_maps_find_already_discovered_loot_tables: Option<bool>,
    /// YAML: paper-world/environment/treasure-maps/find-already-discovered/villager-trade
    pub treasure_maps_find_already_discovered_villager_trade: bool,
    /// YAML: paper-world/chunks/delay-chunk-unloads-by
    /// Paper `chunks.delay-chunk-unloads-by` (vanilla: `0s` = `0` ticks,
    /// Paper default: `10s` = `200` ticks): keeps a departing player's
    /// simulation radius entity-ticking for this many ticks after disconnect
    /// so hostile mobs can despawn cleanly and chunks do not drop immediately.
    pub delay_chunk_unloads_by_ticks: i32,
    /// YAML: paper-world/chunks/max-auto-save-chunks-per-tick
    pub max_auto_save_chunks_per_tick: i32,
    /// YAML: paper-world/chunks/prevent-moving-into-unloaded-chunks
    pub prevent_moving_into_unloaded_chunks: bool,
    /// YAML: paper-world/chunks/entity-per-chunk-save-limit
    pub entity_per_chunk_save_limit: BTreeMap<String, i32>,
    /// YAML: paper-world/tick-rates/*
    pub tick_rates: PaperTickRates,
    /// Vanilla / Paper default: `16` (`WorldConfiguration`).
    /// YAML: paper-world/environment/portal-create-radius
    pub portal_create_radius: i32,
    /// Vanilla / Paper default: `128` (`WorldConfiguration`).
    /// YAML: paper-world/environment/portal-search-radius
    pub portal_search_radius: i32,
    /// Vanilla 26.1.2 uses `BlocksAttacks.blockDelayTicks()`
    /// (`LivingEntity`), historically `5`. Paper removed the
    /// world knob (`RemovedConfigurations`) but production
    /// `paper-world-defaults.yml:300` still has `misc.shield-blocking-delay: 5`.
    /// YAML: paper-world/misc/shield-blocking-delay
    pub shield_blocking_delay: i32,
    /// Paper `misc.disable-relative-projectile-velocity`
    /// (`WorldConfiguration`, default `false` = vanilla behavior:
    /// `Projectile.shootFromRotation` adds the shooter's known movement).
    /// YAML: paper-world/misc/disable-relative-projectile-velocity
    pub disable_relative_projectile_velocity: bool,
    /// Paper `misc.disable-end-credits` (default `false`).
    /// YAML: paper-world/misc/disable-end-credits
    pub disable_end_credits: bool,
    /// Paper `misc.update-pathfinding-on-block-update` (default `true`).
    /// YAML: paper-world/misc/update-pathfinding-on-block-update
    pub update_pathfinding_on_block_update: bool,
    /// Paper `entities.spawning.max-arrow-despawn-invulnerability`
    /// (`WorldConfiguration`, default `200`; `-1` = disabled).
    /// While an arrow is in flight, `AbstractArrow.tick` calls
    /// `tickDespawn()` once `tickCount` exceeds this
    /// (`AbstractArrow` #3).
    /// YAML: paper-world/entities/spawning/max-arrow-despawn-invulnerability
    pub max_arrow_despawn_invulnerability: i32,
    /// Paper `environment.optimize-explosions` (`WorldConfiguration`,
    /// default `false`): memoize `getSeenPercent` per (center, entity AABB)
    /// for the duration of one explosion (`ServerExplosion` #8).
    /// YAML: paper-world/environment/optimize-explosions
    pub optimize_explosions: bool,
}

impl PaperWorld {
    fn vanilla() -> Self {
        Self {
            per_player_mob_spawns: false,
            despawn_ranges: DespawnRanges::default(),
            spawn_limits: PaperSpawnLimits::inherit(),
            ticks_per_spawn: PaperTicksPerSpawn::inherit(),
            disable_pillager_patrols: false,
            zombies_target_turtle_eggs: true,
            armor_stands_tick: true,
            armor_stands_do_collision_entity_lookups: true,
            max_entity_collisions: -1,
            allow_player_cramming_damage: true,
            fix_climbing_bypassing_cramming_rule: false,
            treasure_maps_find_already_discovered_loot_tables: None,
            treasure_maps_find_already_discovered_villager_trade: false,
            delay_chunk_unloads_by_ticks: 0,
            max_auto_save_chunks_per_tick: 24,
            prevent_moving_into_unloaded_chunks: false,
            entity_per_chunk_save_limit: default_entity_per_chunk_save_limit(),
            tick_rates: PaperTickRates::default_rates(),
            portal_create_radius: 16,
            portal_search_radius: 128,
            shield_blocking_delay: 5,
            disable_relative_projectile_velocity: false,
            disable_end_credits: false,
            update_pathfinding_on_block_update: true,
            max_arrow_despawn_invulnerability: -1,
            optimize_explosions: false,
        }
    }

    fn paper() -> Self {
        Self {
            per_player_mob_spawns: true,
            despawn_ranges: DespawnRanges::default(),
            spawn_limits: PaperSpawnLimits::inherit(),
            ticks_per_spawn: PaperTicksPerSpawn::inherit(),
            disable_pillager_patrols: false,
            zombies_target_turtle_eggs: true,
            armor_stands_tick: true,
            armor_stands_do_collision_entity_lookups: true,
            max_entity_collisions: 8,
            allow_player_cramming_damage: false,
            fix_climbing_bypassing_cramming_rule: false,
            treasure_maps_find_already_discovered_loot_tables: None,
            treasure_maps_find_already_discovered_villager_trade: false,
            delay_chunk_unloads_by_ticks: 200,
            max_auto_save_chunks_per_tick: 24,
            prevent_moving_into_unloaded_chunks: false,
            entity_per_chunk_save_limit: default_entity_per_chunk_save_limit(),
            tick_rates: PaperTickRates::default_rates(),
            portal_create_radius: 16,
            portal_search_radius: 128,
            shield_blocking_delay: 5,
            disable_relative_projectile_velocity: false,
            disable_end_credits: false,
            update_pathfinding_on_block_update: true,
            max_arrow_despawn_invulnerability: 200,
            optimize_explosions: false,
        }
    }
}

/// Paper global knobs (`io.papermc.paper.configuration.GlobalConfiguration`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaperGlobal {
    /// Paper `unsupported-settings.update-equipment-on-player-actions`
    /// (`GlobalConfiguration`, default `true`): re-run
    /// `LivingEntity.detectEquipmentUpdates` after a successful use-on-block
    /// or container click (`ServerGamePacketListenerImpl` #45/#71/#75).
    /// YAML: paper-global/unsupported-settings/update-equipment-on-player-actions
    pub update_equipment_on_player_actions: bool,
    /// Paper `unsupported-settings.allow-permanent-block-break-exploits`
    /// (`GlobalConfiguration`, default `false`): when off,
    /// bedrock/barrier/end-portal/command-block/… are indestructible
    /// (`Block` #0 `isDestroyable`).
    /// YAML: paper-global/unsupported-settings/allow-permanent-block-break-exploits
    pub allow_permanent_block_break_exploits: bool,
    /// Paper `chunk-loading-basic.player-max-chunk-load-rate` (chunks/sec; `<= 0` = unlimited).
    /// YAML: paper-global/chunk-loading-basic/player-max-chunk-load-rate
    pub player_max_chunk_load_rate: f64,
    /// Paper `chunk-loading-basic.player-max-chunk-send-rate` (chunks/sec; `<= 0` = unlimited).
    /// YAML: paper-global/chunk-loading-basic/player-max-chunk-send-rate
    pub player_max_chunk_send_rate: f64,
    /// Paper `misc.region-file-cache-size` (default `256`).
    /// YAML: paper-global/misc/region-file-cache-size
    pub region_file_cache_size: i32,
}

impl PaperGlobal {
    fn vanilla() -> Self {
        Self {
            update_equipment_on_player_actions: false,
            allow_permanent_block_break_exploits: false,
            player_max_chunk_load_rate: -1.0,
            player_max_chunk_send_rate: -1.0,
            region_file_cache_size: 256,
        }
    }

    fn paper() -> Self {
        Self {
            update_equipment_on_player_actions: true,
            allow_permanent_block_break_exploits: false,
            player_max_chunk_load_rate: 300.0,
            player_max_chunk_send_rate: 250.0,
            region_file_cache_size: 256,
        }
    }
}

// ---------------------------------------------------------------------------
// Purpur
// ---------------------------------------------------------------------------

/// Purpur settings (`org.purpurmc.purpur.PurpurConfig`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Purpur {
    /// Vanilla / Paper: `false` (vanilla attributes are not extra-clamped).
    /// Purpur default: `true` (`PurpurConfig`).
    /// YAML: purpur/settings/clamp-attributes
    pub clamp_attributes: bool,
    /// Vanilla / Paper: `false`. Purpur default: `true`
    /// (`PurpurConfig`).
    /// YAML: purpur/settings/limit-armor
    pub limit_armor: bool,
    /// Purpur `settings.enchantment.clamp-levels` (default `true`).
    /// When `false`, enchantment commands / anvils do not clamp levels to the vanilla max.
    /// YAML: purpur/settings/enchantment/clamp-levels
    pub enchantment_clamp_levels: bool,
    /// Purpur `mobs.squid.immune-to-EAR` (`PurpurWorldConfig` at
    /// the 26.2 build-2618 commit `5a85de0e`: `squidImmuneToEAR =
    /// getBoolean("mobs.squid.immune-to-EAR", squidImmuneToEAR)`):
    /// `ActivationRange.checkIfActive` returns true for every `Squid`.
    /// Production Meetups sets `true` at `purpur.yml:1020`. Purpur default:
    /// `true`.
    /// YAML: purpur/world-settings/default/mobs/squid/immune-to-EAR
    pub squid_immune_to_ear: bool,
    /// Purpur `mobs.dolphin.disable-treasure-searching` (default `false`).
    /// YAML: purpur/world-settings/default/mobs/dolphin/disable-treasure-searching
    pub dolphin_disable_treasure_searching: bool,
    /// Purpur `mobs.zombie.aggressive-towards-villager-when-lagging` (default `true`).
    /// YAML: purpur/world-settings/default/mobs/zombie/aggressive-towards-villager-when-lagging
    pub zombie_aggressive_towards_villager_when_lagging: bool,
    /// Purpur `mobs.zombified_piglin.count-as-player-kill-when-angry` (default `false`).
    /// YAML: purpur/world-settings/default/mobs/zombified_piglin/count-as-player-kill-when-angry
    pub zombified_piglin_count_as_player_kill_when_angry: bool,
    /// Purpur `gameplay-mechanics.player.burp-delay` (default `0` ticks).
    /// YAML: purpur/world-settings/default/gameplay-mechanics/player/burp-delay
    pub player_burp_delay: i32,
    /// Purpur `gameplay-mechanics.item.ender-pearl.cooldown`
    /// (`PurpurWorldConfig` at `5a85de0e`): the item cooldown in
    /// ticks armed after a pearl throw (`EnderpearlItem`: 
    /// `player.getCooldowns().addCooldown(itemStack, cooldown)`). Vanilla has
    /// no pearl cooldown at all (there is no such call in
    /// `EnderpearlItem.use`). Purpur default: `20`. Production Meetups keeps
    /// `20` (`purpur.yml` `gameplay-mechanics.item.ender-pearl.cooldown`).
    /// YAML: purpur/world-settings/default/gameplay-mechanics/item/ender-pearl/cooldown
    pub ender_pearl_cooldown: u32,
    /// Purpur `gameplay-mechanics.item.ender-pearl.creative-cooldown`
    /// (`PurpurWorldConfig`): the same cooldown for a creative-mode
    /// thrower. Purpur default: `20`.
    /// YAML: purpur/world-settings/default/gameplay-mechanics/item/ender-pearl/creative-cooldown
    pub ender_pearl_creative_cooldown: u32,
}

impl Purpur {
    fn vanilla() -> Self {
        Self {
            clamp_attributes: false,
            limit_armor: false,
            enchantment_clamp_levels: true,
            squid_immune_to_ear: true,
            dolphin_disable_treasure_searching: false,
            zombie_aggressive_towards_villager_when_lagging: true,
            zombified_piglin_count_as_player_kill_when_angry: false,
            player_burp_delay: 0,
            // Vanilla has no pearl cooldown (`EnderpearlItem.use` arms none);
            // `0` is the vanilla-equivalent value.
            ender_pearl_cooldown: 0,
            ender_pearl_creative_cooldown: 0,
        }
    }

    fn purpur() -> Self {
        Self {
            clamp_attributes: true,
            limit_armor: true,
            enchantment_clamp_levels: true,
            squid_immune_to_ear: true,
            dolphin_disable_treasure_searching: false,
            zombie_aggressive_towards_villager_when_lagging: true,
            zombified_piglin_count_as_player_kill_when_angry: false,
            player_burp_delay: 0,
            ender_pearl_cooldown: 20,
            ender_pearl_creative_cooldown: 20,
        }
    }
}

// ---------------------------------------------------------------------------
// BeichenMC
// ---------------------------------------------------------------------------

/// BeichenMC's own keys (`beichen:` in `beichenmc.yml`).
#[derive(Clone, Debug, PartialEq)]
pub struct Beichen {
    /// Villager job-site timing and rescue. Vanilla behaviour is the default.
    pub villagers: BeichenVillagers,
    /// Combat additions on top of the Paper shield keys.
    pub combat: BeichenCombat,
    /// Built-in pregeneration settings.
    pub pregen: BeichenPregen,
    /// Built-in sampling profiler knobs.
    pub profiler: BeichenProfiler,
    /// Console layout (`beichen.console`).
    pub console: BeichenConsole,
    /// Spectator chunk loading (`beichen.spectators.chunk-loading`).
    pub spectators: BeichenSpectators,
    /// Intra-tick Tier 2 parallel compute engine (`beichen.threading`).
    pub threading: BeichenThreading,
    /// Runtime `/viewdistance` command bounds (`beichen.view-distance`).
    pub view_distance: BeichenViewDistance,
    /// Runtime `/mobcap` command bounds (`beichen.mob-cap`).
    pub mob_cap: BeichenMobCap,
}

/// `beichen.view-distance` — runtime view distance command settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenViewDistance {
    /// Maximum view distance (chunks) allowed by `/viewdistance <chunks>`.
    /// Valid range: `2..=32`. Default: `12`.
    /// YAML: beichen/view-distance/max
    pub max: i32,
}

/// `beichen.mob-cap` — runtime mob cap command settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenMobCap {
    /// Maximum per-category spawn limit allowed by `/mobcap <category> <limit>`.
    /// Valid range: `0..=512`. Default: `128`.
    /// YAML: beichen/mob-cap/max
    pub max: i32,
}

/// `beichen.threading` — Tier 2 intra-tick fork-join worker pool settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenThreading {
    /// Enable Tier 2 intra-tick parallel passes (mob AI, physics travel,
    /// natural spawning scan, random ticks scan, entity-sync framing).
    /// Overridable via `BEICHEN_TIER2_ENABLED=0|1`.
    /// YAML: beichen/threading/tier2-enabled
    pub tier2_enabled: bool,
    /// Worker thread count for Tier 2 (`0` = auto `clamp(cores / 2, 2..=16)`).
    /// Overridable via `BEICHEN_TIER2_THREADS=N`.
    /// YAML: beichen/threading/tier2-threads
    pub tier2_threads: i32,
}

/// `beichen.console` — how the log sinks are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenConsole {
    /// Colour the console output (`auto` | `always` | `never`). `Pterodactyl`
    /// never gives the container a tty, so a panel deployment wants
    /// `always`; `auto` colours only on a terminal and never under `NO_COLOR`.
    /// YAML: beichen/console/color
    pub color: ConsoleColor,
}

/// `beichen.console.color`'s value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConsoleColor {
    /// Colour when stdout is a terminal (the default).
    #[default]
    Auto,
    /// Always colour, even through a pipe.
    Always,
    /// Never colour.
    Never,
}

impl ConsoleColor {
    /// The YAML spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    /// Whether ANSI colours reach stdout under this preference.
    pub fn enabled(self) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => {
                if std::env::var_os("NO_COLOR").is_some() {
                    return false;
                }
                match std::env::var("BEICHEN_CONSOLE_COLOR") {
                    Ok(v) => matches!(
                        v.trim().to_ascii_lowercase().as_str(),
                        "1" | "always" | "true" | "yes"
                    ),
                    Err(_) => std::io::stdout().is_terminal(),
                }
            }
        }
    }

    /// Parse the YAML spelling; anything else is an error naming the choices.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(format!(
                "beichen.console.color: unsupported {other:?} (expected \"auto\", \"always\" or \"never\")"
            )),
        }
    }
}

/// `beichen.villagers` — vanilla behaviour is every default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BeichenVillagers {
    /// Interval between a villager's job-site scans. Vanilla: `20` ticks
    /// (the sensor's own cadence).
    /// YAML: beichen/villagers/job-site-scan-interval-ticks
    pub job_site_scan_interval_ticks: i32,
    /// Extra random ticks added to every scan. Vanilla: `20`.
    /// YAML: beichen/villagers/job-site-scan-jitter-ticks
    pub job_site_scan_jitter_ticks: i32,
    /// When a workstation is placed, rescan every unemployed villager in
    /// range on the next tick instead of waiting for the schedule.
    /// Vanilla: `false`.
    /// YAML: beichen/villagers/rescan-when-workstation-placed
    pub rescan_when_workstation_placed: bool,
    /// Radius (blocks) a placed workstation assigns a profession over.
    /// Vanilla: `2.0`.
    /// YAML: beichen/villagers/profession-claim-distance
    pub profession_claim_distance: f64,
}

/// `beichen.combat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenCombat {
    /// Maximum milliseconds of the attacker's round-trip latency credited
    /// to a shield's block window (`0` = off, the vanilla behaviour). The
    /// shield delay itself stays Paper's
    /// `paper-world.misc.shield-blocking-delay`.
    /// YAML: beichen/combat/shield-lag-compensation-max-ms
    pub shield_lag_compensation_max_ms: i32,
}

/// `beichen.spectators` — which chunks a spectator loads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeichenSpectators {
    /// Whether a spectator loads and simulates chunks. `paper` (default): always, whatever `spectators_generate_chunks`
    /// says, as before vanilla's rule was ported. Paper and Moonrise also keep spectators loading already-generated
    /// chunks on purpose (https://github.com/Tuinity/Moonrise/issues/182; vanilla bug MC-157812). `vanilla`: only while
    /// `spectators_generate_chunks` is on, as `ChunkMap.skipPlayer` (`ChunkMap`) makes a spectator an
    /// ignored player.
    /// YAML: beichen/spectators/chunk-loading
    pub chunk_loading: SpectatorChunkLoading,
}

/// `beichen.spectators.chunk-loading`'s value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SpectatorChunkLoading {
    /// Always load and simulate (the default).
    #[default]
    Paper,
    /// Only while `spectators_generate_chunks` is on (vanilla `ChunkMap.skipPlayer`).
    Vanilla,
}

impl SpectatorChunkLoading {
    /// The YAML spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Paper => "paper",
            Self::Vanilla => "vanilla",
        }
    }

    /// Parse the YAML spelling; anything else is an error naming the choices.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "paper" => Ok(Self::Paper),
            "vanilla" => Ok(Self::Vanilla),
            other => Err(format!(
                "beichen.spectators.chunk-loading: unsupported {other:?} (expected \"paper\" or \"vanilla\")"
            )),
        }
    }
}

/// `beichen.pregen` — opt-in pregeneration; no terrain is requested until a task starts.
#[derive(Clone, Debug, PartialEq)]
pub struct BeichenPregen {
    /// YAML: beichen/pregen/shape
    pub shape: String,
    /// YAML: beichen/pregen/center-x
    pub center_x: f64,
    /// YAML: beichen/pregen/center-z
    pub center_z: f64,
    /// Default radius in blocks; 0 requires an operator to choose a radius.
    /// YAML: beichen/pregen/radius
    pub radius: u32,
    /// Worker concurrency budget within the world's shared terrain generator.
    /// YAML: beichen/pregen/worker-threads
    pub worker_threads: u32,
    /// Maximum new chunk requests per server tick, across all tasks.
    /// YAML: beichen/pregen/chunks-per-tick
    pub chunks_per_tick: u32,
    /// Seconds between progress reports; 0 disables automatic reports. The
    /// line goes to the console and to the player who started the task
    /// (Chunky's `GenerationTask` owner update). Chunky default: 1
    /// (`plugins/Chunky/config.yml` `update-interval: 1`,
    /// github.com/pop4959/Chunky/wiki/Configuration).
    /// YAML: beichen/pregen/progress-interval-seconds
    pub progress_interval_seconds: u32,
    /// YAML: beichen/pregen/resume-on-boot
    pub resume_on_boot: bool,
    /// Pause new requests at this online-player count; 0 disables the rule.
    /// YAML: beichen/pregen/pause-at-players
    pub pause_at_players: u32,
    /// Lift request/install/replay limits while at most `fast_max_players` are online
    /// and no login/spawn preparation is in flight.
    /// YAML: beichen/pregen/fast-when-empty
    pub fast_when_empty: bool,
    /// Maximum online players allowed while `fast_when_empty` stays active (0 = empty only,
    /// 1 = full speed with a lone player online).
    /// YAML: beichen/pregen/fast-max-players
    pub fast_max_players: u32,
}

/// `beichen.profiler`.
#[derive(Clone, Debug, PartialEq)]
pub struct BeichenProfiler {
    /// Wall-clock millisecond a tick must exceed to count as slow.
    /// YAML: beichen/profiler/slow-tick-ms
    pub slow_tick_ms: u32,
    /// Sampling interval used when none is given. Vanilla has no profiler;
    /// `4` ms is the built-in default.
    /// YAML: beichen/profiler/default-interval-ms
    pub default_interval_ms: u32,
    /// Serve the profiler viewer over HTTP.
    /// YAML: beichen/profiler/http/enabled
    pub http_enabled: bool,
    /// Address the profiler HTTP server binds.
    /// YAML: beichen/profiler/http/bind
    pub http_bind: String,
    /// URL shown to players for the viewer (empty = derive from `bind`).
    /// YAML: beichen/profiler/http/public-url
    pub http_public_url: String,
}

impl Beichen {
    fn defaults() -> Self {
        Self {
            villagers: BeichenVillagers {
                job_site_scan_interval_ticks: 20,
                job_site_scan_jitter_ticks: 20,
                rescan_when_workstation_placed: false,
                profession_claim_distance: 2.0,
            },
            combat: BeichenCombat {
                shield_lag_compensation_max_ms: 0,
            },
            spectators: BeichenSpectators {
                chunk_loading: SpectatorChunkLoading::Paper,
            },
            threading: BeichenThreading {
                tier2_enabled: true,
                tier2_threads: 0,
            },
            view_distance: BeichenViewDistance { max: 12 },
            mob_cap: BeichenMobCap { max: 128 },
            pregen: BeichenPregen {
                shape: "square".to_string(),
                center_x: 0.0,
                center_z: 0.0,
                radius: 0,
                worker_threads: 1,
                chunks_per_tick: 4,
                progress_interval_seconds: 1,
                resume_on_boot: false,
                pause_at_players: 0,
                fast_when_empty: true,
                fast_max_players: 1,
            },
            console: BeichenConsole { color: ConsoleColor::Auto },
            profiler: BeichenProfiler {
                slow_tick_ms: 50,
                default_interval_ms: 4,
                http_enabled: false,
                http_bind: "127.0.0.1:25580".to_string(),
                http_public_url: String::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_base_is_vanilla_equivalent() {
        let k = Knobs::base(KnobBase::Vanilla);
        assert_eq!(k.base, KnobBase::Vanilla);

        assert_eq!(k.spigot.item_merge_radius, 0.0);
        assert_eq!(k.spigot.exp_merge_radius, 0.0);
        assert_eq!(k.spigot.item_despawn_rate, 6000);
        assert_eq!(k.spigot.arrow_despawn_rate, 1200);
        assert_eq!(k.spigot.trident_despawn_rate, 1200);
        assert_eq!(k.spigot.mob_spawn_range, 8);
        assert_eq!(k.spigot.entity_activation_range.animals, 0);
        assert_eq!(k.spigot.entity_activation_range.monsters, 0);
        assert_eq!(k.spigot.entity_activation_range.raiders, 0);
        assert_eq!(k.spigot.entity_activation_range.misc, 0);
        assert_eq!(k.spigot.entity_tracking_range.players, 512);
        assert_eq!(k.spigot.entity_tracking_range.misc, 96);
        assert_eq!(k.spigot.entity_tracking_range.other, 80);
        assert_eq!(k.spigot.max_tnt_per_tick, i32::MAX);

        assert!(k.bukkit.allow_end);
        assert_eq!(k.bukkit.spawn_limits.monsters, 70);
        assert_eq!(k.bukkit.spawn_limits.animals, 10);
        assert_eq!(k.bukkit.spawn_limits.water_animals, 5);
        assert_eq!(k.bukkit.spawn_limits.water_ambient, 20);
        assert_eq!(k.bukkit.spawn_limits.water_underground_creature, 5);
        assert_eq!(k.bukkit.spawn_limits.axolotls, 5);
        assert_eq!(k.bukkit.spawn_limits.ambient, 15);
        assert_eq!(k.bukkit.ticks_per.animal_spawns, 400);
        assert_eq!(k.bukkit.ticks_per.monster_spawns, 1);

        assert!(k.server.allow_nether);
        assert_eq!(k.server.entity_broadcast_range_percentage, 100);
        assert_eq!(k.server.difficulty, Difficulty::Easy);
        assert!(!k.server.hardcore);
        assert_eq!(k.server.simulation_distance, 10);
        assert_eq!(k.server.view_distance, 10);
        assert_eq!(k.server.spawn_protection, 16);
        assert!(!k.server.allow_flight);

        assert!(!k.paper_world.per_player_mob_spawns);
        assert_eq!(k.paper_world.portal_create_radius, 16);
        assert_eq!(k.paper_world.portal_search_radius, 128);
        assert_eq!(k.paper_world.shield_blocking_delay, 5);

        assert!(!k.purpur.clamp_attributes);
        assert!(!k.purpur.limit_armor);
        // Vanilla arms no ender-pearl cooldown (`EnderpearlItem.use`).
        assert_eq!(k.purpur.ender_pearl_cooldown, 0);
        assert_eq!(k.purpur.ender_pearl_creative_cooldown, 0);
    }

    #[test]
    fn paper_base_uses_paper_spigot_defaults() {
        let k = Knobs::base(KnobBase::Paper);
        assert_eq!(k.spigot.item_merge_radius, 0.5);
        assert_eq!(k.spigot.exp_merge_radius, -1.0);
        assert_eq!(k.spigot.entity_activation_range.animals, 32);
        // `SpigotWorldConfig` (the 26.3 bytecode agrees).
        assert_eq!(k.spigot.entity_tracking_range.players, 128);
        assert_eq!(k.spigot.entity_tracking_range.animals, 96);
        assert_eq!(k.spigot.entity_tracking_range.monsters, 96);
        assert_eq!(k.spigot.entity_tracking_range.misc, 96);
        assert_eq!(k.spigot.entity_tracking_range.display, 128);
        assert_eq!(k.spigot.entity_tracking_range.other, 64);
        assert_eq!(k.spigot.max_tnt_per_tick, 100);
        assert!(k.paper_world.per_player_mob_spawns);
        assert!(!k.purpur.clamp_attributes);
        assert!(!k.purpur.limit_armor);
        assert_eq!(k.purpur.ender_pearl_cooldown, 0);
        assert_eq!(k.paper_global.player_max_chunk_send_rate, 250.0);
        assert_eq!(k.paper_global.player_max_chunk_load_rate, 300.0);
    }
}
