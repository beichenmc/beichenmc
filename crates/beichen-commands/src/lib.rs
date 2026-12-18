//! `beichen-commands` — Brigadier-compatible command AST, parser, wire-graph
//! builder, `/execute` runtime, and all vanilla + server command registrars.
//!
//! Operates exclusively against [`CommandHost`] (extending
//! [`beichen_state::hooks::HostOps`]) and `beichen-state` domains, carrying
//! **zero** dependency on `beichen-server`, `wasmtime`, `beichen-plugin-host`,
//! `mysql_async`, `minreq`, or `mc-ai`.

pub mod ast;
pub mod components;
pub mod coords;
pub mod execute;
pub mod executor;
pub mod host;
pub mod parser;
pub mod registrars;
pub mod teleport;

#[cfg(test)]
mod tests;

pub use beichen_state::block_state_parse::{VERBATIM_KEY, lang_msg};
pub use beichen_state::command_storage;
pub use beichen_state::item_modifier_library;
pub use beichen_state::predicate_library;

pub use host::{
    AdvancementAction, ChunkLoadFailed, CommandHost, MAX_RAID_OMEN_LEVEL, RaidReport,
    StructureLocateResult, SummonError, name_index_eid,
};

pub use ast::{
    ArgumentKind, CONTEXT_AMOUNT, CONTEXT_SEP, CommandRun, ERROR_PREFIX, ExecSource,
    NO_CONTEXT_ERR, Node, NodeKind, ParseRegistries, ParseSource, Parsed, PluginCommandPermission,
    UNKNOWN_COMMAND, begin_feedback_tap, end_feedback_tap, plain_reply, player_lines,
    record_feedback, unknown_command,
};
pub(crate) use ast::{RETURN_REACHED, parse_error};

pub use components::{parse_gamemode, tag_to_component_public};
pub(crate) use components::{
    apply_prototype_defaults, entity_display_name, gamemode_text, normalize_component_name,
    parse_component_patch, player_arg, resolve_component, snbt_component, snbt_stack_template,
    tag_to_component,
};

pub use coords::{
    Coord, LocalCoord, apply_local_rotation, local_position, parse_local, parse_world_coord,
};

pub use executor::{CommandCtx, Dispatcher};

pub(crate) use parser::{
    double_at, fixed, float_at, float_in, gamemode_at, identifier_len, int_at, int_min_at,
    java_double, java_float, players_targets, resource_at, sci_double, swing_animation_at,
    time_at, time_at_min, vec2_at,
};

pub(crate) use teleport::{
    entities_arg, is_in_spawnable_bounds, parse_uuid, resolve_entities, resolve_entity,
    resolve_entity_list, resolve_vec3, teleport_mob, vec3_at, wrap_deg_f, wrap_degrees,
};

// Flat re-exports of every registrar module so `beichen_server::command::*`
// stays 100% source-compatible with the pre-extraction layout.
pub use registrars::admin::{
    access_cmds, admin_cmds, anticheat_cmds, help_cmd, plugin_cmds, profiler_cmds, response,
    suggest, tick_cmds, viewer_hide,
};
pub use registrars::datapack::{datapack_cmds, enchantment_packs, functions, random_cmds};
pub use registrars::entity::{
    attribute_cmds, bossbar_cmds, entity_cmds, entity_motion_cmds, raid_cmds, selectors, tag_cmds,
    waypoint_cmds,
};
pub use registrars::item::{
    advancement_cmds, clear_cmds, enchant_cmds, item_cmds, item_predicate, loot_cmds, recipe_cmds,
};
pub(crate) use registrars::item::{item_slots, nbt_path_arg};
pub use registrars::player::{
    bug_cmds, dialog_cmds, experience_cmds, fetchprofile_cmds, message_cmds, misc_cmds, particle_cmds,
    player_cmds, posteffect_cmds, sound_cmds, spawn_cmds, spread_cmds, tellraw_cmds, title_cmds,
    transfer_cmds,
};
pub use registrars::pregen::pregen_cmds;
pub use registrars::scoreboard::{
    compute_cmds, data_cmds, exec_store, scoreboard_cmds, stopwatch_cmds, team_cmds,
};
pub use registrars::world::{
    clone_cmds, fillbiome_cmds, locate_cmds, place_cmds, seed_cmds, world_cmds, worldborder_cmds,
};
