//! Thin facade over `beichen_state::scoreboard` preserving `&Server` / `&mut Server`
//! entry points for `beichen-server` callers.

pub use beichen_state::scoreboard::{
    Criteria, DISPLAY_SLOT_NAMES, MAX_STAT_ENTRY_LEN, Objective, Recorded, RenderType, Score,
    ScoreTeam, Scoreboard, TEAM_COLOR_NAMES, collision_name, read, team_color_id, visibility_name,
};

use beichen_world::stats::StatCategory;

use crate::server::Server;

pub fn set_display_slot(server: &mut Server, slot: usize, objective: Option<&str>) {
    beichen_state::scoreboard::set_display_slot(&mut server.players, slot, objective);
}

pub fn add_objective(server: &mut Server, objective: Objective) {
    beichen_state::scoreboard::add_objective(&mut server.players, objective);
}

pub fn remove_objective(server: &mut Server, name: &str) -> bool {
    beichen_state::scoreboard::remove_objective(&mut server.players, name)
}

pub fn objective_changed(server: &mut Server, name: &str) {
    beichen_state::scoreboard::objective_changed(&mut server.players, name);
}

pub fn objective_mut<'a>(server: &'a mut Server, name: &str) -> Option<&'a mut Objective> {
    beichen_state::scoreboard::objective_mut(&mut server.players, name)
}

pub fn edit_score(
    server: &mut Server,
    holder: &str,
    objective: &str,
    edit: impl FnOnce(&mut Score),
) {
    beichen_state::scoreboard::edit_score(&mut server.players, holder, objective, edit);
}

pub fn reset_holder(server: &mut Server, holder: &str) {
    beichen_state::scoreboard::reset_holder(&mut server.players, holder);
}

pub fn reset_score(server: &mut Server, holder: &str, objective: &str) {
    beichen_state::scoreboard::reset_score(&mut server.players, holder, objective);
}

pub fn for_each_criteria(
    server: &mut Server,
    criteria: Criteria,
    holder: &str,
    edit: impl FnMut(&mut Score),
) {
    beichen_state::scoreboard::for_each_criteria(&mut server.players, criteria, holder, edit);
}

pub fn has_criteria(server: &Server, criteria: Criteria) -> bool {
    beichen_state::scoreboard::has_criteria(&server.players, criteria)
}

pub fn set_stat_criteria(
    server: &mut Server,
    holder: &str,
    category: StatCategory,
    entry: &str,
    value: i32,
) {
    beichen_state::scoreboard::set_stat_criteria(&mut server.players, holder, category, entry, value);
}

pub fn team_added(server: &mut Server, name: &str) {
    beichen_state::scoreboard::team_added(&mut server.players, name);
}

pub fn team_changed(server: &mut Server, name: &str) {
    beichen_state::scoreboard::team_changed(&mut server.players, name);
}

pub fn team_removed(server: &mut Server, name: &str) {
    beichen_state::scoreboard::team_removed(&mut server.players, name);
}

pub fn team_player_joined(server: &mut Server, team: &str, entry: &str) {
    beichen_state::scoreboard::team_player_joined(&mut server.players, team, entry);
}

pub fn team_player_left(server: &mut Server, team: &str, entry: &str) {
    beichen_state::scoreboard::team_player_left(&mut server.players, team, entry);
}

pub fn join_loaded_entity(server: &mut Server, entry: &str, team: &str) {
    beichen_state::scoreboard::join_loaded_entity(&mut server.players, entry, team);
}

pub fn send_join_state(server: &mut Server, eid: i32) {
    beichen_state::scoreboard::send_join_state(&mut server.players, eid);
}

pub fn tick_player_criteria(server: &mut Server) {
    beichen_state::scoreboard::tick_player_criteria(&mut server.players);
}

pub fn player_died(server: &mut Server, name: &str) {
    beichen_state::scoreboard::player_died(&mut server.players, name);
}

pub fn award_kill(server: &mut Server, killer: i32, victim: i32) {
    beichen_state::scoreboard::award_kill(&mut server.players, killer, victim);
}

pub fn save(server: &mut Server) {
    let dir = server.overworld().world.dir.clone();
    beichen_state::scoreboard::save_to(&mut server.players.scoreboard, &dir);
}
