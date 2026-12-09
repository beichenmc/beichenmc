//! Lightweight read-only views (`PlayerView`, `TickContext`) for narrow
//! gameplay simulation signatures and Stage 3 parallel workers.

use std::collections::BTreeSet;

use beichen_player::Player;
use beichen_player::entity::store::PlayerGrid;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::domains::{PlayerSet, ServerCore};
use crate::item_modifier_library::ItemModifierLibrary;
use crate::level::{Level, LevelId, knobs_of_level};
use crate::predicate_library::PredicateLibrary;
use crate::scoreboard::Scoreboard;

/// Immutable per-level player view (`Copy + Sync`) for simulation kernels.
#[derive(Clone, Copy)]
pub struct PlayerView<'a> {
    pub level: LevelId,
    pub players: &'a FxHashMap<i32, Player>,
    pub player_uuid_index: &'a FxHashMap<uuid::Uuid, i32>,
    pub scoreboard: &'a Scoreboard,
    pub hidden_by_default: &'a BTreeSet<uuid::Uuid>,
    pub movement_bypass_players: &'a FxHashSet<uuid::Uuid>,
    pub player_grid: &'a PlayerGrid,
}

impl<'a> PlayerView<'a> {
    #[inline]
    pub fn from_domains(players: &'a PlayerSet, level: &'a Level) -> Self {
        Self {
            level: level.id,
            players: &players.players,
            player_uuid_index: &players.player_uuid_index,
            scoreboard: &players.scoreboard,
            hidden_by_default: &players.hidden_by_default,
            movement_bypass_players: &players.movement_bypass_players,
            player_grid: level.entities.player_grid(),
        }
    }

    #[inline]
    pub fn get(&self, eid: i32) -> Option<&'a Player> {
        self.players.get(&eid)
    }

    #[inline]
    pub fn nearest_non_spectator_dist_sqr(&self, x: f64, y: f64, z: f64) -> Option<f64> {
        self.player_grid.nearest_dist_sqr(x, y, z)
    }
}

/// Immutable per-tick simulation constants (`Copy + Sync`).
#[derive(Clone, Copy)]
pub struct TickContext<'a> {
    pub tick_count: u64,
    pub game_time: i64,
    pub difficulty: &'a str,
    pub simulation_distance: i32,
    pub knobs: &'a beichen_paper::Knobs,
    pub gamerules: &'a FxHashMap<String, i64>,
    pub weather_rain: bool,
    pub weather_thunder: bool,
    pub dimension_spec: beichen_world::dimension::DimensionSpec,
    pub behaviors: &'a beichen_world::blocks::BlockBehaviors,
    pub enchantments: &'a mc_rules::enchant::Enchantments,
    pub item_modifiers: &'a ItemModifierLibrary,
    pub predicates: &'a PredicateLibrary,
    pub loot_tables: &'a mc_loot::LootTables,
    pub world_seed: i64,
}

impl<'a> TickContext<'a> {
    #[inline]
    pub fn from_core(
        core: &'a ServerCore,
        level_id: LevelId,
        game_time: i64,
        dimension_spec: beichen_world::dimension::DimensionSpec,
    ) -> Self {
        Self {
            tick_count: core.tick_count,
            game_time,
            difficulty: core.config.difficulty.as_str(),
            simulation_distance: core.config.simulation_distance,
            knobs: knobs_of_level(&core.level_knobs, &core.knobs, level_id),
            gamerules: &core.gamerules,
            weather_rain: core.weather_rain,
            weather_thunder: core.weather_thunder,
            dimension_spec,
            behaviors: &core.behaviors,
            enchantments: &core.enchantments,
            item_modifiers: &core.item_modifiers,
            predicates: &core.predicates,
            loot_tables: &core.loot_tables,
            world_seed: core.profile.world.seed,
        }
    }

    #[inline]
    pub fn gamerule_bool(&self, rule: &str) -> bool {
        beichen_world::gamerules::get_bool(self.gamerules, rule)
    }

    #[inline]
    pub fn gamerule_int(&self, rule: &str) -> i64 {
        beichen_world::gamerules::get_int(self.gamerules, rule)
    }

    #[inline]
    pub fn difficulty_damage(&self) -> mc_rules::damage::Difficulty {
        match self.difficulty {
            "peaceful" => mc_rules::damage::Difficulty::Peaceful,
            "easy" => mc_rules::damage::Difficulty::Easy,
            "hard" => mc_rules::damage::Difficulty::Hard,
            _ => mc_rules::damage::Difficulty::Normal,
        }
    }
}

// Compile-time guarantees: both views are `Copy` and `Sync` for Stage 3 workers.
const _: fn() = || {
    fn assert_copy_sync<T: Copy + Sync>() {}
    assert_copy_sync::<PlayerView<'_>>();
    assert_copy_sync::<TickContext<'_>>();
};
