//! `scoreboard` (+ `bossbar`) interface — the scoreboard/team/tablist
//! models moved from `modes/meetups/host.rs` (diff-before-send + join
//! replays) and the 0.2 per-player objective/bossbar packet carry-overs.

use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::text::Text;

use beichen_plugin_types::host::{
    HealthDisplaySpec, HealthTabRender, TabListSpec, TeamOp as RustTeamOp,
};

use super::super::ctx::{HealthObjectivesState, PluginState, SidebarState, TeamState};
use super::super::ctx::{ServerCtx, eid_by_any, json_text_memo_in, uuid_by_any};
use super::SidebarSpecRef;
use super::{Api, ApiR};

use beichen_player::conn::ConnExt;
use beichen_state::hooks::HostOps;

use beichen_plugin_host::bindings::beichenmc::plugin as wit;
use wit::types as wt;

type R<T> = beichen_plugin_host::wasmtime::Result<T>;

/// `HealthDisplay` objectives on the main scoreboard, in flag order (`below-name`,
/// then `tab`): name, display slot, render type. `BELOW_NAME` shows `<hp>❤` as an
/// integer; `PLAYER_LIST` shows hearts. Shared with the join replay.
pub const HEALTH_OBJECTIVES: [(&str, cbui::DisplaySlot, cbui::ScoreboardRenderType); 2] = [
    (
        "health_below",
        cbui::DisplaySlot::BELOW_NAME,
        cbui::ScoreboardRenderType::Integer,
    ),
    (
        "health_tab",
        cbui::DisplaySlot::LIST,
        cbui::ScoreboardRenderType::Hearts,
    ),
];

/// `SetObjective` add for a health objective (`HealthDisplay`: display `<red>❤`).
pub fn health_objective_add(
    objective: &str,
    render_type: cbui::ScoreboardRenderType,
) -> cbui::SetObjective {
    static HEALTH_DISPLAY_NAME: std::sync::LazyLock<mc_protocol::text::Text> =
        std::sync::LazyLock::new(|| beichen_plugin_types::minimessage::parse("<red>❤"));
    cbui::SetObjective {
        objective_name: objective.to_string(),
        method: cbui::SetObjective::METHOD_ADD,
        display_name: HEALTH_DISPLAY_NAME.clone(),
        render_type,
        number_format: None,
    }
}

/// `SetScore` for one owner on one health objective. No custom display or
/// number format: the objective's render type shows the value.
pub fn health_score_packet(objective: &str, owner: &str, score: i32) -> cbui::SetScore {
    cbui::SetScore {
        owner: owner.to_string(),
        objective_name: objective.to_string(),
        score,
        display: None,
        number_format: None,
    }
}

/// `PLAYER_LIST_HEALTH_FORMAT` (`UhcGame`): the tab number in red.
fn red_number_format() -> cbui::NumberFormat {
    cbui::NumberFormat::Styled(mc_protocol::text::Style {
        color: Some(mc_protocol::text::TextColor::Named("red", 0xFF5555)),
        ..Default::default()
    })
}

/// One resolved health objective: the name the mode asked for (or the
/// host default), its display slot, its render type and its number format
/// (`R-NEW-health` — `UhcGame.registerHealthObjectives` names them `hp` /
/// `hp_belowname`, renders the tab column `HEALTH_BAR`/`NUMBERS` and styles
/// the tab number red; a guest that names no objective keeps
/// [`HEALTH_OBJECTIVES`] verbatim).
pub fn health_objective<'a>(
    index: usize,
    health: HealthDisplaySpec,
    named: &'a HealthObjectivesState,
) -> (&'a str, cbui::DisplaySlot, HealthObjectiveStyle) {
    let (default_name, slot, default_render) = HEALTH_OBJECTIVES[index];
    let (name, render) = if index == 1 {
        (
            if named.tab_objective.is_empty() {
                default_name
            } else {
                &named.tab_objective
            },
            match health.tab_render {
                HealthTabRender::Hearts => cbui::ScoreboardRenderType::Hearts,
                HealthTabRender::Numbers => cbui::ScoreboardRenderType::Integer,
            },
        )
    } else {
        (
            if named.below_objective.is_empty() {
                default_name
            } else {
                &named.below_objective
            },
            // The host default renders the below-name column integer;
            // a mode that names its own objective (`hp_belowname`) picks its
            // render — UHC hearts, `UhcGame`.
            if named.below_objective.is_empty() {
                default_render
            } else if named.below_numbers {
                cbui::ScoreboardRenderType::Integer
            } else {
                cbui::ScoreboardRenderType::Hearts
            },
        )
    };
    let format = if index == 1 && named.red_tab_number {
        Some(red_number_format())
    } else {
        None
    };
    (name, slot, HealthObjectiveStyle { render, format })
}

/// The render type and number format one health objective is sent with.
#[derive(Clone, Debug, PartialEq)]
pub struct HealthObjectiveStyle {
    pub render: cbui::ScoreboardRenderType,
    pub format: Option<cbui::NumberFormat>,
}

impl HealthObjectiveStyle {
    /// [`health_objective_add`] with this objective's render type and number
    /// format.
    pub fn objective_add(&self, objective: &str) -> cbui::SetObjective {
        cbui::SetObjective {
            number_format: self.format.clone(),
            ..health_objective_add(objective, self.render)
        }
    }
}

/// `TeamParameters` from an `Upsert` spec — legacy `§` prefix text,
/// `TeamColor` id, the mode's name-tag rule, `always` collision, ff bits.
fn team_parameters(
    prefix: &str,
    color: &str,
    friendly_fire: bool,
    nametag: beichen_plugin_types::host::NametagVisibility,
) -> cbui::TeamParameters {
    cbui::TeamParameters {
        display_name: Text::literal(prefix),
        options: cbui::TeamOptions {
            friendly_fire,
            // `PlayerTeam.seeFriendlyInvisibles` defaults to true (`PlayerTeam`), and the Java plugin never
            // sets it (`BukkitTeamAdapter.syncTeam`), so the mirror sends the same value as a regular team (`ScoreTeam::new`).
            see_friendly_invisibles: true,
        },
        nametag_visibility: match nametag {
            beichen_plugin_types::host::NametagVisibility::Always => cbui::TeamVisibility::Always,
            beichen_plugin_types::host::NametagVisibility::Never => cbui::TeamVisibility::Never,
            beichen_plugin_types::host::NametagVisibility::ForOtherTeams => {
                cbui::TeamVisibility::HideForOtherTeams
            }
        },
        collision_rule: cbui::TeamCollisionRule::Always,
        color: Some(cbui::TeamColor(beichen_state::scoreboard::team_color_id(color))),
        player_prefix: Text::literal(prefix),
        player_suffix: Text::literal(""),
    }
}

/// `TeamParameters` rebuilt from the stored `TeamState` (join replays).
/// Shared with the UHC mode and [`send_mode_state`].
pub fn team_params(t: &TeamState) -> cbui::TeamParameters {
    team_parameters(&t.prefix, &t.color, t.friendly_fire, t.nametag)
}

/// Join-time replay of one state's client models to a newly-joined player
/// (`PlayerJoinEvent` position, after `placeNewPlayer`'s own packets):
/// scoreboard teams, the sidebar objective and the health objectives are
/// mode/plugin state the generic join path doesn't know about. Tablist
/// names need no replay (every ADD_PLAYER entry carries `tablist_name`).
/// Everything is idempotent (packets describe full state, not deltas).
/// Lives here so the WASM bridge can replay per plugin (`PluginGame::on_join`)
/// exactly like a game's own join replay (`HostShared`).
fn for_each_team_replay_packet(state: &PluginState, mut f: impl FnMut(cbui::SetPlayerTeam)) {
    for (name, t) in &state.teams {
        f(cbui::SetPlayerTeam::Add {
            name: name.clone(),
            parameters: team_params(t),
            players: t.members.iter().cloned().collect(),
        });
    }
}

pub fn send_mode_state(server: &mut dyn HostOps, state: &PluginState, eid: i32) {
    let Some(p) = server.players().players.get(&eid) else {
        return;
    };
    let conn = p.conn.clone();

    // Teams — one `Add` per team (parameters + full member list).
    for_each_team_replay_packet(state, |pkt| conn.send(cbui::SetPlayerTeam::ID, &pkt));

    // Sidebar objective + display slot + rows.
    if !state.sidebar.objective.is_empty() {
        let obj = state.sidebar.objective.clone();
        conn.send(
            cbui::SetObjective::ID,
            &cbui::SetObjective::add(obj.clone(), state.sidebar.title.clone().unwrap_or_default()),
        );
        conn.send(
            cbui::SetDisplayObjective::ID,
            &cbui::SetDisplayObjective {
                slot: cbui::DisplaySlot::SIDEBAR,
                objective_name: obj.clone(),
            },
        );
        for (owner, score, text) in &state.sidebar.lines {
            conn.send(
                cbui::SetScore::ID,
                &cbui::SetScore {
                    owner: owner.clone(),
                    objective_name: obj.clone(),
                    score: *score,
                    display: Some(text.clone()),
                    number_format: Some(sidebar_number_format(state.sidebar.values.get(owner))),
                },
            );
        }
    }

    // Health objectives (`HealthDisplay.apply` at enable): definition,
    // display slot and every known score, so the newcomer sees the same
    // board as everyone else. The names/render/format come from the mode's
    // own spec (`R-NEW-health`), so the UHC joiner gets `hp` + `hp_belowname`
    // with the red tab number.
    let health = state.health_display;
    for (i, on) in [health.below_name, health.tab].into_iter().enumerate() {
        if !on {
            continue;
        }
        let (objective, slot, style) = health_objective(i, health, &state.health_objectives);
        conn.send(cbui::SetObjective::ID, &style.objective_add(objective));
        conn.send(
            cbui::SetDisplayObjective::ID,
            &cbui::SetDisplayObjective {
                slot,
                objective_name: objective.to_string(),
            },
        );
        for (owner, score) in state.health_scores.values() {
            conn.send(
                cbui::SetScore::ID,
                &health_score_packet(objective, owner, *score),
            );
        }
    }
}

impl ApiR<'_> {
    /// LuckPerms prefix from the player's permission snapshot
    /// (`TablistNameService.luckPermsPrefix`).
    pub fn rank_prefix(&self, player: uuid::Uuid) -> Option<String> {
        let eid = self.eid(player)?;
        self.server
            .players().players
            .get(&eid)?
            .perms
            .as_ref()?
            .prefix
            .clone()
    }

    /// LuckPerms suffix from the same snapshot
    /// (`ChatListener.formatGlobalChat` wraps the identity in prefix + suffix).
    pub fn rank_suffix(&self, player: uuid::Uuid) -> Option<String> {
        let eid = self.eid(player)?;
        self.server
            .players().players
            .get(&eid)?
            .perms
            .as_ref()?
            .suffix
            .clone()
    }
}

impl Api<'_> {
    /// Update a scoreboard team's floating name-tag visibility rule on both
    /// the server-wide scoreboard and the plugin replay model, broadcasting
    /// the updated team parameters to connected clients.
    pub fn set_team_nametag_visibility(
        &mut self,
        name: &str,
        nametag: beichen_plugin_types::host::NametagVisibility,
    ) {
        let proto_vis = match nametag {
            beichen_plugin_types::host::NametagVisibility::Always => cbui::TeamVisibility::Always,
            beichen_plugin_types::host::NametagVisibility::Never => cbui::TeamVisibility::Never,
            beichen_plugin_types::host::NametagVisibility::ForOtherTeams => {
                cbui::TeamVisibility::HideForOtherTeams
            }
        };
        if let Some(t) = self.server.players_mut().scoreboard.team_mut(name) {
            t.nametag_visibility = proto_vis;
        }
        if let Some(st) = self.shared.teams.get_mut(name) {
            st.nametag = nametag;
            let params = team_params(st);
            self.broadcast(
                cbui::SetPlayerTeam::ID,
                &cbui::SetPlayerTeam::Change {
                    name: name.to_string(),
                    parameters: params,
                },
            );
        } else if self.server.players().scoreboard.team(name).is_some() {
            beichen_state::scoreboard::team_changed(self.server.players_mut(), name);
        }
    }

    /// `MeetupsTeamManager` ops → scoreboard packets + the replay model.
    /// Ops in a batch are order-significant (Upsert before AddMember).
    pub fn apply_team_ops(&mut self, ops: &[RustTeamOp]) {
        for op in ops {
            // Check membership before mutating `scoreboard` so `RemoveMember`
            // never broadcasts a `Leave` that vanilla clients would reject
            // with `IllegalStateException`.
            let was_on_team = match op {
                RustTeamOp::RemoveMember { team, entry } => self
                    .server
                    .players()
                    .scoreboard
                    .team_of(entry)
                    .is_some_and(|(t, _)| t == team),
                _ => false,
            };
            // Server-wide team table (`Entity.getTeam`, chat, player rows).
            self.server.players_mut().scoreboard.apply(op);
            match op {
                RustTeamOp::Upsert {
                    name,
                    prefix,
                    color,
                    friendly_fire,
                    nametag,
                } => {
                    let exists = self.shared.teams.contains_key(name);
                    {
                        let st = self.shared.teams.entry(name.clone()).or_insert_with(|| {
                            super::super::ctx::TeamState {
                                prefix: String::new(),
                                color: color.to_string(),
                                friendly_fire: *friendly_fire,
                                nametag: *nametag,
                                members: std::collections::HashSet::new(),
                            }
                        });
                        st.prefix = prefix.clone();
                        st.color = color.to_string();
                        st.friendly_fire = *friendly_fire;
                        st.nametag = *nametag;
                    }
                    let params = team_parameters(prefix, color.as_ref(), *friendly_fire, *nametag);
                    let members: Vec<String> = self
                        .shared
                        .teams
                        .get(name)
                        .map(|t| t.members.iter().cloned().collect())
                        .unwrap_or_default();
                    if exists {
                        // Re-registration announces itself as a fresh
                        // create: every round's team batch must reach
                        // clients (and packet-capturing tools) as a
                        // registration, and a same-tick remove+create
                        // leaves the client with exactly the state
                        // Bukkit's delta update produces (`getOrCreate`
                        // + `applyTeamIdentity`). A plain update made
                        // reused names invisible to anything attached
                        // after the original creation.
                        self.broadcast(
                            cbui::SetPlayerTeam::ID,
                            &cbui::SetPlayerTeam::Remove { name: name.clone() },
                        );
                    }
                    self.broadcast(
                        cbui::SetPlayerTeam::ID,
                        &cbui::SetPlayerTeam::Add {
                            name: name.clone(),
                            parameters: params,
                            players: members,
                        },
                    );
                }
                RustTeamOp::AddMember { team, entry } => {
                    // Vanilla scoreboard invariant: an entry belongs to at most
                    // one team. Evict `entry` from every other team before
                    // inserting into `team` so `shared.teams` never drifts from
                    // `Scoreboard` or replays duplicate members in `send_mode_state`.
                    for (other_name, other_team) in self.shared.teams.iter_mut() {
                        if other_name != team {
                            other_team.members.remove(entry);
                        }
                    }
                    let st = self.shared.teams.entry(team.clone()).or_insert_with(|| {
                        super::super::ctx::TeamState {
                            prefix: String::new(),
                            color: "white".to_string(),
                            friendly_fire: false,
                            nametag: Default::default(),
                            members: std::collections::HashSet::new(),
                        }
                    });
                    if st.members.insert(entry.clone()) {
                        self.broadcast(
                            cbui::SetPlayerTeam::ID,
                            &cbui::SetPlayerTeam::Join {
                                name: team.clone(),
                                players: vec![entry.clone()],
                            },
                        );
                    }
                }
                RustTeamOp::RemoveMember { team, entry } => {
                    let removed = self
                        .shared
                        .teams
                        .get_mut(team)
                        .map(|t| t.members.remove(entry))
                        .unwrap_or(false);
                    if removed && was_on_team {
                        self.broadcast(
                            cbui::SetPlayerTeam::ID,
                            &cbui::SetPlayerTeam::Leave {
                                name: team.clone(),
                                players: vec![entry.clone()],
                            },
                        );
                    }
                }
                RustTeamOp::Clear { name } => {
                    if self.shared.teams.remove(name).is_some() {
                        self.broadcast(
                            cbui::SetPlayerTeam::ID,
                            &cbui::SetPlayerTeam::Remove { name: name.clone() },
                        );
                    }
                }
            }
        }
    }

    /// Sidebar objective, one `set-sidebar` page: every row is bare text in
    /// the blank number format, top = highest. Shares [`Self::apply_sidebar`]
    /// with `set-sidebar-values`.
    pub fn set_sidebar(&mut self, spec: &SidebarSpecRef<'_>) {
        let n = spec.lines.len();
        let rows: Vec<Option<SidebarEntry>> = spec
            .lines
            .iter()
            .enumerate()
            .map(|(i, t)| Some(((n - i) as i32, t.clone(), None)))
            .collect();
        self.apply_sidebar(spec.objective, spec.title, rows);
    }

    /// Sidebar objective, one fixed-slot `set-sidebar-values` page (the UHC
    /// `SidebarLayout`): `rows[slot]` is the slot's row and `None` an absent
    /// one whose entry is removed. The top row scores highest.
    pub fn set_sidebar_values(
        &mut self,
        objective: &str,
        title: &Text,
        rows: &[Option<(Text, Option<Text>)>],
    ) {
        self.apply_sidebar(objective, title, Self::sidebar_rows(rows));
    }

    /// The fixed-slot rows of a `SidebarLayout` as sidebar entries: the top row
    /// scores highest, and an absent slot stays `None`.
    fn sidebar_rows(rows: &[Option<(Text, Option<Text>)>]) -> Vec<Option<SidebarEntry>> {
        let n = rows.len();
        rows.iter()
            .enumerate()
            .map(|(slot, row)| {
                row.as_ref()
                    .map(|(text, value)| ((n - 1 - slot) as i32, text.clone(), value.clone()))
            })
            .collect()
    }

    /// Encode one packet using a caller-owned scratch buffer.
    fn frame_buf(buf: &mut Vec<u8>, id: i32, pkt: &impl mc_protocol::Encode) -> (i32, bytes::Bytes) {
        buf.clear();
        pkt.encode(buf);
        (id, bytes::Bytes::copy_from_slice(buf))
    }

    /// Fast equality check: returns `true` if `have` already displays `objective`, `title`,
    /// and the exact `rows` (`slot_owner(slot)` with score `rows.len() - 1 - slot`), with 0 allocations.
    fn sidebar_matches_rows(
        have: &SidebarState,
        objective: &str,
        title: &Text,
        rows: &[Option<(Text, Option<Text>)>],
    ) -> bool {
        if have.objective != objective || have.title.as_ref() != Some(title) {
            return false;
        }
        let n = rows.len();
        let mut line_idx = 0usize;
        let mut value_count = 0usize;
        for (slot, row) in rows.iter().enumerate() {
            let Some((text, value)) = row.as_ref() else {
                continue;
            };
            let Some((o, s, t)) = have.lines.get(line_idx) else {
                return false;
            };
            let owner = slot_owner_str(slot);
            let score = (n - 1 - slot) as i32;
            if o.as_str() != owner.as_ref() || *s != score || t != text {
                return false;
            }
            if have.values.get(owner.as_ref()) != value.as_ref() {
                return false;
            }
            if value.is_some() {
                value_count += 1;
            }
            line_idx += 1;
        }
        line_idx == have.lines.len() && value_count == have.values.len()
    }

    /// Diff `rows` (`Option<(text, value)>`, score `rows.len() - 1 - slot`) directly against `have`
    /// without an intermediate `sidebar_rows` clone pass.
    fn sidebar_frames_for_rows(
        have: &SidebarState,
        objective: &str,
        title: &Text,
        rows: &[Option<(Text, Option<Text>)>],
    ) -> (Vec<(i32, bytes::Bytes)>, SidebarState) {
        let n = rows.len();
        let mut active_count = 0usize;
        let mut value_count = 0usize;
        let mut active_mask = 0u64;
        let mut extra_active: Vec<usize> = Vec::new();
        for (slot, row) in rows.iter().enumerate() {
            if let Some((_, v)) = row {
                active_count += 1;
                if v.is_some() {
                    value_count += 1;
                }
                if slot < 64 {
                    active_mask |= 1u64 << slot;
                } else {
                    extra_active.push(slot);
                }
            }
        }
        let mut new_lines: Vec<(String, i32, Text)> = Vec::with_capacity(active_count);
        let mut new_values: rustc_hash::FxHashMap<String, Text> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(value_count, Default::default());
        let changed_obj = have.objective != objective;
        let title_changed = have.title.as_ref() != Some(title);
        let empty = SidebarState::default();
        let base = if changed_obj { &empty } else { have };
        let mut frames = Vec::new();
        let mut enc_buf = Vec::with_capacity(128);
        if changed_obj {
            if !have.objective.is_empty() {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::SetObjective::ID,
                    &cbui::SetObjective::remove(have.objective.clone()),
                ));
            }
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetObjective::ID,
                &cbui::SetObjective::add(objective.to_string(), title.clone()),
            ));
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetDisplayObjective::ID,
                &cbui::SetDisplayObjective {
                    slot: cbui::DisplaySlot::SIDEBAR,
                    objective_name: objective.to_string(),
                },
            ));
        } else if title_changed {
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetObjective::ID,
                &cbui::SetObjective {
                    objective_name: objective.to_string(),
                    method: cbui::SetObjective::METHOD_CHANGE,
                    display_name: title.clone(),
                    render_type: cbui::ScoreboardRenderType::Integer,
                    number_format: None,
                },
            ));
        }
        for (owner, _, _) in &base.lines {
            let still_active = match slot_from_owner(owner) {
                Some(slot) if slot < 64 => (active_mask & (1u64 << slot)) != 0,
                Some(slot) => extra_active.contains(&slot),
                None => false,
            };
            if !still_active {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::ResetScore::ID,
                    &cbui::ResetScore {
                        owner: owner.clone(),
                        objective_name: Some(objective.to_string()),
                    },
                ));
            }
        }
        let mut base_cursor = 0usize;
        for (slot, row) in rows.iter().enumerate() {
            let Some((text, value)) = row.as_ref() else {
                continue;
            };
            let score = (n - 1 - slot) as i32;
            let owner_cow = slot_owner_str(slot);
            let owner_str = owner_cow.as_ref();
            while base_cursor < base.lines.len()
                && slot_from_owner(&base.lines[base_cursor].0).is_some_and(|s| s < slot)
            {
                base_cursor += 1;
            }
            let same_line = if let Some((bo, bs, bt)) = base.lines.get(base_cursor)
                && bo.as_str() == owner_str
            {
                *bs == score && bt == text
            } else {
                base.lines
                    .iter()
                    .any(|(o, s, t)| o == owner_str && *s == score && t == text)
            };
            let same = same_line && base.values.get(owner_str) == value.as_ref();
            let owner_owned = owner_cow.into_owned();
            if !same {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::SetScore::ID,
                    &cbui::SetScore {
                        owner: owner_owned.clone(),
                        objective_name: objective.to_string(),
                        score,
                        display: Some(text.clone()),
                        number_format: Some(sidebar_number_format(value.as_ref())),
                    },
                ));
            }
            if let Some(v) = value {
                new_values.insert(owner_owned.clone(), v.clone());
            }
            new_lines.push((owner_owned, score, text.clone()));
        }
        let next = SidebarState {
            objective: objective.to_string(),
            title: Some(title.clone()),
            lines: new_lines,
            values: new_values,
        };
        (frames, next)
    }

    /// The sidebar diff, as packets: the frames that move a client from the page
    /// `have` to the page `rows`, and the page it shows afterwards. Owners are
    /// slot-keyed (`ml{slot}`), so a row keeps its entry while the page changes
    /// around it and an absent slot's entry is reset. Only changed rows are sent.
    /// Pure: the caller decides which clients receive the frames.
    fn sidebar_frames(
        have: &SidebarState,
        objective: &str,
        title: &Text,
        rows: &[Option<SidebarEntry>],
    ) -> (Vec<(i32, bytes::Bytes)>, SidebarState) {
        let entries: Vec<(String, i32, Text, Option<Text>)> = rows
            .iter()
            .enumerate()
            .filter_map(|(slot, row)| {
                row.as_ref().map(|(score, text, value)| {
                    (format!("ml{slot:02}"), *score, text.clone(), value.clone())
                })
            })
            .collect();
        let new_lines: Vec<(String, i32, Text)> = entries
            .iter()
            .map(|(o, s, t, _)| (o.clone(), *s, t.clone()))
            .collect();
        let new_values: rustc_hash::FxHashMap<String, Text> = entries
            .iter()
            .filter_map(|(o, _, _, v)| v.clone().map(|v| (o.clone(), v)))
            .collect();
        let changed_obj = have.objective != objective;
        let title_changed = have.title.as_ref() != Some(title);
        // A re-created objective starts with no rows on the client.
        let empty = SidebarState::default();
        let base = if changed_obj { &empty } else { have };
        let mut frames = Vec::new();
        let mut enc_buf = Vec::with_capacity(128);
        if changed_obj {
            if !have.objective.is_empty() {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::SetObjective::ID,
                    &cbui::SetObjective::remove(have.objective.clone()),
                ));
            }
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetObjective::ID,
                &cbui::SetObjective::add(objective.to_string(), title.clone()),
            ));
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetDisplayObjective::ID,
                &cbui::SetDisplayObjective {
                    slot: cbui::DisplaySlot::SIDEBAR,
                    objective_name: objective.to_string(),
                },
            ));
        } else if title_changed {
            frames.push(Self::frame_buf(
                &mut enc_buf,
                cbui::SetObjective::ID,
                &cbui::SetObjective {
                    objective_name: objective.to_string(),
                    method: cbui::SetObjective::METHOD_CHANGE,
                    display_name: title.clone(),
                    render_type: cbui::ScoreboardRenderType::Integer,
                    number_format: None,
                },
            ));
        }
        // Row diff: reset stale owners, upsert changed rows.
        let new_owners: rustc_hash::FxHashSet<&str> =
            new_lines.iter().map(|(o, _, _)| o.as_str()).collect();
        for (owner, _, _) in &base.lines {
            if !new_owners.contains(owner.as_str()) {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::ResetScore::ID,
                    &cbui::ResetScore {
                        owner: owner.clone(),
                        objective_name: Some(objective.to_string()),
                    },
                ));
            }
        }
        for (owner, score, text) in &new_lines {
            let value = new_values.get(owner);
            let same = base
                .lines
                .iter()
                .any(|(o, s, t)| o == owner && s == score && t == text)
                && base.values.get(owner) == value;
            if !same {
                frames.push(Self::frame_buf(
                    &mut enc_buf,
                    cbui::SetScore::ID,
                    &cbui::SetScore {
                        owner: owner.clone(),
                        objective_name: objective.to_string(),
                        score: *score,
                        display: Some(text.clone()),
                        number_format: Some(sidebar_number_format(value)),
                    },
                ));
            }
        }
        let next = SidebarState {
            objective: objective.to_string(),
            title: Some(title.clone()),
            lines: new_lines,
            values: new_values,
        };
        (frames, next)
    }

    /// The shared sidebar page: every client shows it afterwards. A client with
    /// a personal page is sent the shared page diffed against its own, and every
    /// personal page is dropped (`SidebarCache::diff_shared`). The common case,
    /// no personal page, is one broadcast.
    fn apply_sidebar(&mut self, objective: &str, title: &Text, rows: Vec<Option<SidebarEntry>>) {
        let (frames, next) = Self::sidebar_frames(&self.shared.sidebar, objective, title, &rows);
        if self.shared.personal_sidebars.is_empty() {
            for (id, body) in frames {
                self.server.broadcast_raw(id, body);
            }
        } else {
            for p in self.server.players().players.values() {
                let mine = match self.shared.personal_sidebars.get(&p.identity.uuid) {
                    Some(have) => Self::sidebar_frames(have, objective, title, &rows).0,
                    None => frames.clone(),
                };
                for (id, body) in mine {
                    p.conn.send_shared(id, body);
                }
            }
            self.shared.personal_sidebars.clear();
        }
        self.shared.sidebar = next;
    }

    /// `set-player-sidebar-values` (`UhcBoard.personalBoards`): one player's own
    /// page, diffed against the page that client shows: its last personal page,
    /// or the shared page while it has none. An unknown player is a no-op.
    pub fn set_player_sidebar_values(
        &mut self,
        uuid: uuid::Uuid,
        objective: &str,
        title: &Text,
        rows: &[Option<(Text, Option<Text>)>],
    ) {
        let Some(eid) = self.eid(uuid) else { return };
        let have = self
            .shared
            .personal_sidebars
            .get(&uuid)
            .unwrap_or(&self.shared.sidebar);
        if Self::sidebar_matches_rows(have, objective, title, rows) {
            return;
        }
        let (frames, next) = Self::sidebar_frames_for_rows(have, objective, title, rows);
        if let Some(p) = self.server.players().players.get(&eid) {
            for (id, body) in frames {
                p.conn.send_shared(id, body);
            }
        }
        self.shared.personal_sidebars.insert(uuid, next);
    }

    /// Incrementally update a single personal sidebar slot (`slot`, `score`) in place when
    /// `objective`, `title`, and `rows.len()` are unchanged and the player already has a
    /// `personal_sidebars` entry.
    pub(crate) fn update_player_sidebar_slot(
        &mut self,
        uuid: uuid::Uuid,
        objective: &str,
        slot: usize,
        score: i32,
        parsed: Option<(Text, Option<Text>)>,
    ) {
        let Some(eid) = self.eid(uuid) else { return };
        let Some(have) = self.shared.personal_sidebars.get_mut(&uuid) else {
            return;
        };
        let owner = slot_owner_str(slot);
        let owner_str = owner.as_ref();
        match parsed {
            None => {
                if let Some(pos) = have.lines.iter().position(|(o, _, _)| o == owner_str) {
                    have.lines.remove(pos);
                    have.values.remove(owner_str);
                    if let Some(p) = self.server.players().players.get(&eid) {
                        p.conn.send(
                            cbui::ResetScore::ID,
                            &cbui::ResetScore {
                                owner: owner.into_owned(),
                                objective_name: Some(objective.to_string()),
                            },
                        );
                    }
                }
            }
            Some((text, value)) => {
                let mut same_line = false;
                if let Some(pos) = have.lines.iter().position(|(o, _, _)| o == owner_str) {
                    let (_, s, t) = &mut have.lines[pos];
                    if *s == score && *t == text {
                        same_line = true;
                    } else {
                        *s = score;
                        *t = text.clone();
                    }
                } else {
                    let insert_at = have
                        .lines
                        .iter()
                        .position(|(o, _, _)| slot_from_owner(o).is_some_and(|os| os > slot))
                        .unwrap_or(have.lines.len());
                    have.lines.insert(insert_at, (owner_str.to_owned(), score, text.clone()));
                }
                let same_val = have.values.get(owner_str) == value.as_ref();
                if !same_val {
                    match &value {
                        Some(v) => {
                            have.values.insert(owner_str.to_owned(), v.clone());
                        }
                        None => {
                            have.values.remove(owner_str);
                        }
                    }
                }
                if !(same_line && same_val)
                    && let Some(p) = self.server.players().players.get(&eid)
                {
                    p.conn.send(
                        cbui::SetScore::ID,
                        &cbui::SetScore {
                            owner: owner.into_owned(),
                            objective_name: objective.to_string(),
                            score,
                            display: Some(text),
                            number_format: Some(sidebar_number_format(value.as_ref())),
                        },
                    );
                }
            }
        }
    }

    /// `player.setPlayerListName`: stored and broadcast by
    /// `Server::set_tablist_name`, the record every ADD_PLAYER entry reads.
    pub fn set_tablist_name(&mut self, player: uuid::Uuid, name: Option<&Text>) {
        if let Some(eid) = self.eid(player) {
            self.server.set_tablist_name(eid, name);
        }
    }

    /// Tab header/footer (`TabManager` `sendPlayerListHeader`/`Footer`): one
    /// broadcast, only when the pair differs from the last one sent.
    pub fn set_tab_list(&mut self, spec: &TabListSpec) {
        if self.shared.tab_list.as_ref() == Some(spec) {
            return;
        }
        self.shared.tab_list = Some(spec.clone());
        self.broadcast(
            cbui::TabList::ID,
            &cbui::TabList {
                header: spec.header.clone(),
                footer: spec.footer.clone(),
            },
        );
    }

    /// Header/footer to one player (`TabManager.onJoin` → `refreshForPlayer`).
    pub fn send_tab_list(&mut self, player: uuid::Uuid, spec: &TabListSpec) {
        self.send_to(
            player,
            cbui::TabList::ID,
            &cbui::TabList {
                header: spec.header.clone(),
                footer: spec.footer.clone(),
            },
        );
    }

    /// `HealthDisplay.apply` — the two `Criteria.HEALTH` objectives on the main
    /// scoreboard. An objective turning on gets its definition, its display
    /// slot and every known score; turning off removes it.
    pub fn set_health_display(&mut self, spec: HealthDisplaySpec) {
        let named = self.shared.health_objectives.clone();
        self.set_health_objectives(spec, named);
    }

    /// [`set_health_display`](Self::set_health_display) with the mode's own
    /// objective names and styles (`R-NEW-health` —
    /// `UhcGame.registerHealthObjectives` names them `hp`/`hp_belowname` and
    /// styles the tab number red). An objective whose name or style changed is
    /// unregistered and re-defined, so the client never shows two rows for one
    /// slot; an unchanged pair sends nothing.
    pub fn set_health_objectives(&mut self, spec: HealthDisplaySpec, named: HealthObjectivesState) {
        let old = self.shared.health_display;
        let old_named = std::mem::replace(&mut self.shared.health_objectives, named);
        self.shared.health_display = spec;
        let was_on = [old.below_name, old.tab];
        let now_on = [spec.below_name, spec.tab];
        // The previously sent objectives, for the change compare and the
        // unregister on the way off.
        let old_obj: Vec<(String, HealthObjectiveStyle)> = (0..2)
            .map(|i| {
                let (name, _, style) = health_objective(i, old, &old_named);
                (name.to_string(), style)
            })
            .collect();
        for i in 0..2 {
            let (objective, slot, style) = {
                let (name, slot, style) = health_objective(i, spec, &self.shared.health_objectives);
                (name.to_string(), slot, style)
            };
            if !now_on[i] {
                if was_on[i] {
                    self.broadcast(
                        cbui::SetObjective::ID,
                        &cbui::SetObjective::remove(old_obj[i].0.clone()),
                    );
                }
                continue;
            }
            if was_on[i] && old_obj[i].0 == objective && old_obj[i].1 == style {
                continue;
            }
            // A re-definition (name or style change) of an objective that is
            // already up: drop the old definition first, so the client never
            // shows two rows for one slot.
            if was_on[i] {
                self.broadcast(
                    cbui::SetObjective::ID,
                    &cbui::SetObjective::remove(old_obj[i].0.clone()),
                );
            }
            self.broadcast(cbui::SetObjective::ID, &style.objective_add(&objective));
            self.broadcast(
                cbui::SetDisplayObjective::ID,
                &cbui::SetDisplayObjective {
                    slot,
                    objective_name: objective.clone(),
                },
            );
            let known: Vec<(String, i32)> = self.shared.health_scores.values().cloned().collect();
            for (owner, score) in known {
                self.broadcast(
                    cbui::SetScore::ID,
                    &health_score_packet(&objective, &owner, score),
                );
            }
        }
    }

    /// `Criteria.HEALTH` entry (`ServerPlayer.doTick` → `updateScoreForCriteria`).
    /// Sends on the enabled objectives only when the rounded score changed.
    /// `None` removes the player's entries on every objective (quit).
    pub fn set_health_score(&mut self, player: uuid::Uuid, score: Option<i32>) {
        let Some(score) = score else {
            if let Some((owner, _)) = self.shared.health_scores.remove(&player) {
                self.broadcast(
                    cbui::ResetScore::ID,
                    &cbui::ResetScore {
                        owner,
                        objective_name: None,
                    },
                );
            }
            return;
        };
        let name = if let Some((existing_name, old)) = self.shared.health_scores.get(&player) {
            if *old == score {
                return;
            }
            existing_name.clone()
        } else {
            let Some(p) = self
                .eid(player)
                .and_then(|eid| self.server.players().players.get(&eid))
            else {
                return;
            };
            p.identity.name.clone()
        };
        self.shared
            .health_scores
            .insert(player, (name.clone(), score));
        let on = [
            self.shared.health_display.below_name,
            self.shared.health_display.tab,
        ];
        for (i, enabled) in on.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            let (objective, _, _) = health_objective(
                i,
                self.shared.health_display,
                &self.shared.health_objectives,
            );
            let objective = objective.to_string();
            self.broadcast(
                cbui::SetScore::ID,
                &health_score_packet(&objective, &name, score),
            );
        }
    }
}

/// Per-player boss bar uuid — namespaced by plugin + id so plugins stack
/// their own bars without colliding.
fn bossbar_uuid(plugin: &str, id: &str) -> uuid::Uuid {
    uuid::Uuid::new_v3(
        &uuid::Uuid::NAMESPACE_OID,
        format!("{plugin}:{id}").as_bytes(),
    )
}

fn map_color(c: wit::bossbar::Color) -> cbui::BossBarColor {
    match c {
        wit::bossbar::Color::Pink => cbui::BossBarColor::Pink,
        wit::bossbar::Color::Blue => cbui::BossBarColor::Blue,
        wit::bossbar::Color::Red => cbui::BossBarColor::Red,
        wit::bossbar::Color::Green => cbui::BossBarColor::Green,
        wit::bossbar::Color::Yellow => cbui::BossBarColor::Yellow,
        wit::bossbar::Color::Purple => cbui::BossBarColor::Purple,
        wit::bossbar::Color::White => cbui::BossBarColor::White,
    }
}

fn map_style(s: wit::bossbar::Style) -> cbui::BossBarOverlay {
    match s {
        wit::bossbar::Style::Solid => cbui::BossBarOverlay::Progress,
        wit::bossbar::Style::Segmented6 => cbui::BossBarOverlay::Notched6,
        wit::bossbar::Style::Segmented10 => cbui::BossBarOverlay::Notched10,
        wit::bossbar::Style::Segmented12 => cbui::BossBarOverlay::Notched12,
        wit::bossbar::Style::Segmented20 => cbui::BossBarOverlay::Notched20,
    }
}

fn display_slot(d: wit::scoreboard::DisplaySlot) -> cbui::DisplaySlot {
    match d {
        wit::scoreboard::DisplaySlot::List => cbui::DisplaySlot::LIST,
        wit::scoreboard::DisplaySlot::Sidebar => cbui::DisplaySlot::SIDEBAR,
        wit::scoreboard::DisplaySlot::BelowName => cbui::DisplaySlot::BELOW_NAME,
    }
}

fn wit_team_op(op: wt::TeamOp) -> RustTeamOp {
    match op {
        wt::TeamOp::Upsert(u) => RustTeamOp::Upsert {
            name: u.name,
            prefix: u.prefix,
            color: std::borrow::Cow::Owned(u.color),
            friendly_fire: u.friendly_fire,
            // The 0.2 guest API has no name-tag option (`team-upsert` in
            // types.wit): a guest team shows its tags.
            nametag: Default::default(),
        },
        wt::TeamOp::AddMember(m) => RustTeamOp::AddMember {
            team: m.team,
            entry: m.entry,
        },
        wt::TeamOp::RemoveMember(m) => RustTeamOp::RemoveMember {
            team: m.team,
            entry: m.entry,
        },
        wt::TeamOp::Clear(name) => RustTeamOp::Clear { name },
    }
}

fn wit_sidebar_view<'a>(
    objective: &'a str,
    title: &'a Text,
    lines: &'a [Text],
) -> SidebarSpecRef<'a> {
    SidebarSpecRef {
        objective,
        title,
        lines,
    }
}

const SLOT_OWNERS: [&str; 32] = [
    "ml00", "ml01", "ml02", "ml03", "ml04", "ml05", "ml06", "ml07",
    "ml08", "ml09", "ml10", "ml11", "ml12", "ml13", "ml14", "ml15",
    "ml16", "ml17", "ml18", "ml19", "ml20", "ml21", "ml22", "ml23",
    "ml24", "ml25", "ml26", "ml27", "ml28", "ml29", "ml30", "ml31",
];

#[inline]
fn slot_owner_str(slot: usize) -> std::borrow::Cow<'static, str> {
    if let Some(&s) = SLOT_OWNERS.get(slot) {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(format!("ml{slot:02}"))
    }
}

#[inline]
fn slot_from_owner(owner: &str) -> Option<usize> {
    let rest = owner.strip_prefix("ml")?;
    if rest.len() >= 2 && rest.bytes().all(|b| b.is_ascii_digit()) {
        rest.parse().ok()
    } else {
        None
    }
}

#[inline]
fn raw_row_eq(
    prev: Option<&(String, Option<String>)>,
    next: Option<&wit::scoreboard::SidebarValueLine>,
) -> bool {
    match (prev, next) {
        (None, None) => true,
        (Some((pt, pv)), Some(nl)) => pt == &nl.text && pv.as_deref() == nl.value.as_deref(),
        _ => false,
    }
}

/// One sidebar row as the host sends it: `(score, text, value column)`.
type SidebarEntry = (i32, Text, Option<Text>);

/// `NumberFormat.fixed(value)` for a sidebar value column (right-aligned by
/// the client), the objective's blank format for a row without one.
fn sidebar_number_format(value: Option<&Text>) -> cbui::NumberFormat {
    match value {
        Some(value) => cbui::NumberFormat::Fixed(value.clone()),
        None => cbui::NumberFormat::Blank,
    }
}

impl beichen_plugin_host::team_nametag::beichenmc::team_nametag::team_nametag::Host for ServerCtx {
    fn set_nametag_visibility(
        &mut self,
        team: String,
        visibility: beichen_plugin_host::team_nametag::beichenmc::team_nametag::team_nametag::NametagVisibility,
    ) -> R<()> {
        use beichen_plugin_host::team_nametag::beichenmc::team_nametag::team_nametag::NametagVisibility as WitVis;
        use beichen_plugin_types::host::NametagVisibility as HostVis;
        let mapped = match visibility {
            WitVis::Always => HostVis::Always,
            WitVis::Never => HostVis::Never,
            WitVis::ForOtherTeams => HostVis::ForOtherTeams,
        };
        let mut api = self.api()?;
        api.set_team_nametag_visibility(&team, mapped);
        Ok(())
    }
}

impl wit::scoreboard::Host for ServerCtx {
    fn apply_team_ops(&mut self, ops: Vec<wt::TeamOp>) -> R<()> {
        let ops: Vec<RustTeamOp> = ops.into_iter().map(wit_team_op).collect();
        let mut api = self.api()?;
        api.apply_team_ops(&ops);
        Ok(())
    }

    fn set_sidebar(&mut self, spec: wt::SidebarSpec) -> R<()> {
        self.raw_personal_sidebars.clear();
        self.raw_shared_sidebar = None;
        let title = self.json_text_memo(&spec.title);
        let lines: Vec<Text> = spec.lines.iter().map(|l| self.json_text_memo(l)).collect();
        let mut api = self.api()?;
        api.set_sidebar(&wit_sidebar_view(&spec.objective, &title, &lines));
        Ok(())
    }

    fn set_sidebar_values(&mut self, spec: wit::scoreboard::SidebarValueSpec) -> R<()> {
        self.raw_personal_sidebars.clear();
        // FE1: raw-string no-op skip for shared sidebars when no personal pages need clearing.
        if self.state.personal_sidebars.is_empty()
            && let Some(raw) = self.raw_shared_sidebar.as_ref()
            && raw.objective == spec.objective
            && raw.title == spec.title
            && raw.rows.len() == spec.rows.len()
            && raw
                .rows
                .iter()
                .zip(spec.rows.iter())
                .all(|(a, b)| raw_row_eq(a.as_ref(), b.as_ref()))
        {
            return Ok(());
        }
        let title = self.json_text_memo(&spec.title);
        let mut rows = std::mem::take(&mut self.sidebar_rows_scratch);
        rows.clear();
        rows.reserve(spec.rows.len());
        let mut raw_rows: Vec<Option<(String, Option<String>)>> =
            Vec::with_capacity(spec.rows.len());
        for row in spec.rows {
            match row {
                Some(line) => {
                    let text = self.json_text_memo(&line.text);
                    let value = line.value.as_deref().map(|v| self.json_text_memo(v));
                    rows.push(Some((text, value)));
                    raw_rows.push(Some((line.text, line.value)));
                }
                None => {
                    rows.push(None);
                    raw_rows.push(None);
                }
            }
        }
        let res = self
            .api()
            .map(|mut api| api.set_sidebar_values(&spec.objective, &title, &rows));
        rows.clear();
        self.sidebar_rows_scratch = rows;
        self.raw_shared_sidebar = Some(super::super::ctx::RawSidebar {
            objective: spec.objective,
            title: spec.title,
            rows: raw_rows,
        });
        res
    }

    fn set_player_sidebar_values(
        &mut self,
        player: wt::PlayerId,
        spec: wit::scoreboard::SidebarValueSpec,
    ) -> R<()> {
        let (uuid, has_personal) = {
            let api = self.api()?;
            let Some((_eid, uuid)) = eid_by_any(api.server, &player) else {
                return Ok(());
            };
            (uuid, api.shared.personal_sidebars.contains_key(&uuid))
        };
        if has_personal
            && let Some(raw) = self.raw_personal_sidebars.get_mut(&uuid)
            && raw.objective == spec.objective
            && raw.title == spec.title
            && raw.rows.len() == spec.rows.len()
        {
            let diff_count = raw
                .rows
                .iter()
                .zip(spec.rows.iter())
                .filter(|(a, b)| !raw_row_eq(a.as_ref(), b.as_ref()))
                .count();
            if diff_count == 0 {
                return Ok(());
            }
            if diff_count <= 4 {
                // FE1: update `RawSidebar` in place via `get_mut` (zero map remove/reinsert!).
                let n = spec.rows.len();
                let mut updates: [(usize, Option<(Text, Option<Text>)>); 4] = Default::default();
                let mut ulen = 0usize;
                let memo = &mut self.json_memo;
                for (slot, (prev, new_row)) in
                    raw.rows.iter_mut().zip(spec.rows.into_iter()).enumerate()
                {
                    if !raw_row_eq(prev.as_ref(), new_row.as_ref()) {
                        let parsed = new_row.as_ref().map(|line| {
                            let text = json_text_memo_in(memo, &line.text);
                            let value = line
                                .value
                                .as_deref()
                                .map(|v| json_text_memo_in(memo, v));
                            (text, value)
                        });
                        *prev = new_row.map(|line| (line.text, line.value));
                        updates[ulen] = (slot, parsed);
                        ulen += 1;
                    }
                }
                let mut api = self.api()?;
                for (slot, parsed) in updates.into_iter().take(ulen) {
                    api.update_player_sidebar_slot(
                        uuid,
                        &spec.objective,
                        slot,
                        (n - 1 - slot) as i32,
                        parsed,
                    );
                }
                return Ok(());
            }
        }
        let title = self.json_text_memo(&spec.title);
        let mut rows = std::mem::take(&mut self.sidebar_rows_scratch);
        rows.clear();
        rows.reserve(spec.rows.len());
        let mut raw_rows: Vec<Option<(String, Option<String>)>> =
            Vec::with_capacity(spec.rows.len());
        for row in spec.rows {
            match row {
                Some(line) => {
                    let text = self.json_text_memo(&line.text);
                    let value = line.value.as_deref().map(|v| self.json_text_memo(v));
                    rows.push(Some((text, value)));
                    raw_rows.push(Some((line.text, line.value)));
                }
                None => {
                    rows.push(None);
                    raw_rows.push(None);
                }
            }
        }
        let res = self
            .api()
            .map(|mut api| api.set_player_sidebar_values(uuid, &spec.objective, &title, &rows));
        rows.clear();
        self.sidebar_rows_scratch = rows;
        self.raw_personal_sidebars.insert(
            uuid,
            super::super::ctx::RawSidebar {
                objective: spec.objective,
                title: spec.title,
                rows: raw_rows,
            },
        );
        res
    }

    fn set_tablist_name(&mut self, player: wt::PlayerId, name: Option<wt::Text>) -> R<()> {
        let name = name.as_deref().map(|s| self.json_text_memo(s));
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.set_tablist_name(uuid, name.as_ref());
        Ok(())
    }

    fn set_tab_list(&mut self, spec: wt::TabListSpec) -> R<()> {
        let _pc = beichen_plugin_host::stats::clock();
        if self
            .raw_tab_list
            .as_ref()
            .is_some_and(|(h, f)| h == &spec.header && f == &spec.footer)
        {
            beichen_plugin_host::stats::import(&self.plugin, "set_tab_list", _pc);
            return Ok(());
        }
        let parsed = TabListSpec {
            header: self.json_text_memo(&spec.header),
            footer: self.json_text_memo(&spec.footer),
        };
        self.raw_tab_list = Some((spec.header, spec.footer));
        {
            let mut api = self.api()?;
            api.set_tab_list(&parsed);
        }
        beichen_plugin_host::stats::import(&self.plugin, "set_tab_list", _pc);
        Ok(())
    }

    fn send_tab_list(&mut self, player: wt::PlayerId, spec: wt::TabListSpec) -> R<()> {
        let spec = TabListSpec {
            header: self.json_text_memo(&spec.header),
            footer: self.json_text_memo(&spec.footer),
        };
        let mut api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_tab_list(uuid, &spec);
        Ok(())
    }

    fn set_health_display(&mut self, spec: wt::HealthDisplaySpec) -> R<()> {
        let mut api = self.api()?;
        // `R-NEW-health`: a guest may name its own objectives (`hp`,
        // `hp_belowname`) and ask for the tab render type / red number.
        // A guest that sends empty names and `false` gets the host's `health_*`
        // defaults with no number format.
        let named = HealthObjectivesState {
            below_objective: spec.below_objective,
            tab_objective: spec.tab_objective,
            below_numbers: spec.below_numbers,
            red_tab_number: spec.red_tab_number,
        };
        api.set_health_objectives(
            HealthDisplaySpec {
                below_name: spec.below_name,
                tab: spec.tab,
                tab_render: if spec.numbers {
                    beichen_plugin_types::host::HealthTabRender::Numbers
                } else {
                    beichen_plugin_types::host::HealthTabRender::Hearts
                },
            },
            named,
        );
        Ok(())
    }

    fn set_health_score(&mut self, player: wt::PlayerId, score: Option<i32>) -> R<()> {
        let _pc = beichen_plugin_host::stats::clock();
        {
            let mut api = self.api()?;
            if let Some(uuid) = uuid_by_any(api.server, &player) {
                api.set_health_score(uuid, score);
            }
        }
        beichen_plugin_host::stats::import(&self.plugin, "set_health_score", _pc);
        Ok(())
    }

    fn rank_prefix(&mut self, player: wt::PlayerId) -> R<Option<String>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().rank_prefix(uuid))
    }

    /// The suffix half of the same LuckPerms snapshot.
    fn rank_suffix(&mut self, player: wt::PlayerId) -> R<Option<String>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().rank_suffix(uuid))
    }

    /// The scoreboard team `player` is on (`Entity.getTeam`).
    fn player_team(&mut self, player: wt::PlayerId) -> R<Option<wit::scoreboard::TeamInfo>> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(None);
        };
        Ok(api.r().player_team(uuid).map(|(name, team)| wit::scoreboard::TeamInfo {
            name: name.to_string(),
            prefix: team.prefix.clone(),
            suffix: team.suffix.clone(),
            color: team.color,
        }))
    }

    fn set_objective(
        &mut self,
        player: wt::PlayerId,
        objective: String,
        title: wt::Text,
        display: wit::scoreboard::DisplaySlot,
    ) -> R<()> {
        let title = self.json_text_memo(&title);
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_to(
            uuid,
            cbui::SetObjective::ID,
            &cbui::SetObjective {
                objective_name: objective.clone(),
                method: cbui::SetObjective::METHOD_ADD,
                display_name: title,
                render_type: cbui::ScoreboardRenderType::Integer,
                number_format: None,
            },
        );
        api.send_to(
            uuid,
            cbui::SetDisplayObjective::ID,
            &cbui::SetDisplayObjective {
                slot: display_slot(display),
                objective_name: objective,
            },
        );
        Ok(())
    }

    fn set_score(
        &mut self,
        player: wt::PlayerId,
        objective: String,
        entry: String,
        score: i32,
    ) -> R<()> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_to(
            uuid,
            cbui::SetScore::ID,
            &cbui::SetScore {
                owner: entry,
                objective_name: objective,
                score,
                display: None,
                number_format: None,
            },
        );
        Ok(())
    }

    fn clear(&mut self, player: wt::PlayerId, objective: String) -> R<()> {
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        for slot in [
            cbui::DisplaySlot::LIST,
            cbui::DisplaySlot::SIDEBAR,
            cbui::DisplaySlot::BELOW_NAME,
        ] {
            api.send_to(
                uuid,
                cbui::SetDisplayObjective::ID,
                &cbui::SetDisplayObjective {
                    slot,
                    objective_name: String::new(),
                },
            );
        }
        api.send_to(
            uuid,
            cbui::SetObjective::ID,
            &cbui::SetObjective::remove(objective),
        );
        Ok(())
    }
}

impl ServerCtx {
    #[inline]
    fn bossbar_uuid_cached(&mut self, id: &str) -> uuid::Uuid {
        if let Some(&u) = self.bossbar_uuids.get(id) {
            return u;
        }
        let u = bossbar_uuid(&self.plugin, id);
        if self.bossbar_uuids.len() >= 256 {
            let mut keep = false;
            self.bossbar_uuids.retain(|_, _| {
                keep = !keep;
                keep
            });
        }
        self.bossbar_uuids.insert(id.to_owned(), u);
        u
    }
}

impl wit::bossbar::Host for ServerCtx {
    fn show(
        &mut self,
        player: wt::PlayerId,
        id: String,
        title: wt::Text,
        color: wit::bossbar::Color,
        style: wit::bossbar::Style,
        progress: f32,
    ) -> R<()> {
        let bar = self.bossbar_uuid_cached(&id);
        let title = self.json_text_memo(&title);
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_to(
            uuid,
            cbui::BossEvent::ID,
            &cbui::BossEvent::add(
                bar,
                title,
                mc_rules::mth::clamp_finite(progress, 0.0, 1.0),
                map_color(color),
                map_style(style),
                cbui::BossBarProperties::default(),
            ),
        );
        Ok(())
    }

    fn update(
        &mut self,
        player: wt::PlayerId,
        id: String,
        title: Option<wt::Text>,
        progress: Option<f32>,
    ) -> R<()> {
        let bar = self.bossbar_uuid_cached(&id);
        let parsed_title = title.as_deref().map(|t| self.json_text_memo(t));
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        if let Some(t) = parsed_title {
            api.send_to(
                uuid,
                cbui::BossEvent::ID,
                &cbui::BossEvent::update_name(bar, t),
            );
        }
        if let Some(p) = progress {
            api.send_to(
                uuid,
                cbui::BossEvent::ID,
                &cbui::BossEvent::update_progress(bar, mc_rules::mth::clamp_finite(p, 0.0, 1.0)),
            );
        }
        Ok(())
    }

    fn hide(&mut self, player: wt::PlayerId, id: String) -> R<()> {
        let bar = self.bossbar_uuid_cached(&id);
        let api = self.api()?;
        let Some(uuid) = uuid_by_any(api.server, &player) else {
            return Ok(());
        };
        api.send_to(uuid, cbui::BossEvent::ID, &cbui::BossEvent::remove(bar));
        Ok(())
    }
}

#[cfg(test)]
mod sidebar_opt_tests {
    use super::*;

    #[test]
    fn sidebar_frames_for_rows_matches_sidebar_frames_and_detects_noop() {
        let title1 = Text::literal("UHC");
        let title2 = Text::literal("UHC Live");
        let r = |s: &str, v: Option<&str>| Some((Text::literal(s), v.map(Text::literal)));
        let page1 = vec![r("Top", Some("1")), None, r("Mid", None), r("Bot", Some("0"))];
        let page2 = vec![r("Top", Some("2")), r("New", Some("x")), None, r("Bot", Some("0"))];

        let have0 = SidebarState::default();
        assert!(!Api::sidebar_matches_rows(&have0, "uhc", &title1, &page1));

        let (frames_new, state_new) = Api::sidebar_frames_for_rows(&have0, "uhc", &title1, &page1);
        let (frames_ref, state_ref) =
            Api::sidebar_frames(&have0, "uhc", &title1, &Api::sidebar_rows(&page1));
        assert_eq!(frames_new, frames_ref);
        assert_eq!(state_new.objective, state_ref.objective);
        assert_eq!(state_new.title, state_ref.title);
        assert_eq!(state_new.lines, state_ref.lines);
        assert_eq!(state_new.values, state_ref.values);

        // Identical page must short-circuit with zero frames.
        assert!(Api::sidebar_matches_rows(&state_new, "uhc", &title1, &page1));

        // Partial edit + slot shift must emit identical frames and next state.
        assert!(!Api::sidebar_matches_rows(&state_new, "uhc", &title2, &page2));
        let (frames2_new, state2_new) =
            Api::sidebar_frames_for_rows(&state_new, "uhc", &title2, &page2);
        let (frames2_ref, state2_ref) =
            Api::sidebar_frames(&state_new, "uhc", &title2, &Api::sidebar_rows(&page2));
        assert_eq!(frames2_new, frames2_ref);
        assert_eq!(state2_new.lines, state2_ref.lines);
        assert_eq!(state2_new.values, state2_ref.values);
        assert!(Api::sidebar_matches_rows(&state2_new, "uhc", &title2, &page2));
    }
}

#[cfg(test)]
mod team_sync_tests {
    use super::*;
    use beichen_plugin_types::host::NametagVisibility;
    use beichen_state::domains::{DbSlot, EffectQueue, PlayerSet, ServerCore, WorldSet};
    use beichen_state::gui::GuiState;
    use beichen_state::hooks::{
        GameHooks, GameSlot, HostOps, MenuSyncOp, ParticleReq, PassengerOp, PluginCommandPermRule,
        PluginCommandSpec, ReplayOp,
    };
    use beichen_state::level::LevelId;
    use beichen_state::permissions::PermissionCache;
    use beichen_state::profile::Profile;
    use beichen_state::region_jobs::RegionJobs;
    use beichen_state::schematic_baker::SchematicBaker;
    use beichen_world::stats::StatCategory;
    use bytes::Bytes;
    use mc_data::block::BlockState;
    use mc_data::math::{BlockPos, ChunkPos, Vec3};
    use mc_nbt::Compound;
    use mc_protocol::Decode;
    use mc_protocol::item::ItemStack;
    use mc_rules::effects::MobEffectInstance;
    use std::any::Any;
    use std::borrow::Cow;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    struct FakeTeamHost {
        players: PlayerSet,
        broadcasts: Arc<Mutex<Vec<(i32, Bytes)>>>,
    }

    impl FakeTeamHost {
        fn new() -> Self {
            Self {
                players: PlayerSet {
                    players: Default::default(),
                    player_uuid_index: Default::default(),
                    player_name_index: Default::default(),
                    conn_eid: Default::default(),
                    player_push_scratch: Vec::new(),
                    player_ids_scratch: Vec::new(),
                    hidden_by_default: Default::default(),
                    movement_bypass_players: Default::default(),
                    last_whisper_partner: Default::default(),
                    advancements: Default::default(),
                    scoreboard: Default::default(),
                    team_chat: Default::default(),
                    chat_team_prefix: None,
                    tracker: Default::default(),
                    entity_sync: Default::default(),
                    custom_bossbars: Default::default(),
                    wither_bars: Default::default(),
                    last_attacker: Default::default(),
                    player_damage_log: Vec::new(),
                    player_autosave: Default::default(),
                    pending_permission: Vec::new(),
                    pending_death_events: Vec::new(),
                    inventory_baseline: Default::default(),
                    ender_baseline: Default::default(),
                    portal_trusted: Default::default(),
                    bot_count: 0,
                },
                broadcasts: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl HostOps for FakeTeamHost {
        fn core(&self) -> &ServerCore { unimplemented!() }
        fn core_mut(&mut self) -> &mut ServerCore { unimplemented!() }
        fn worlds(&self) -> &WorldSet { unimplemented!() }
        fn worlds_mut(&mut self) -> &mut WorldSet { unimplemented!() }
        fn players(&self) -> &PlayerSet { &self.players }
        fn players_mut(&mut self) -> &mut PlayerSet { &mut self.players }
        fn effects(&self) -> &EffectQueue { unimplemented!() }
        fn effects_mut(&mut self) -> &mut EffectQueue { unimplemented!() }
        fn state_split_mut(&mut self) -> (&mut ServerCore, &mut WorldSet, &mut PlayerSet, &mut EffectQueue) { unimplemented!() }
        fn db_slot(&self) -> &DbSlot { unimplemented!() }
        fn plugin_guis(&self) -> &GuiState { unimplemented!() }
        fn plugin_guis_mut(&mut self) -> &mut GuiState { unimplemented!() }
        fn region_jobs(&self) -> &RegionJobs { unimplemented!() }
        fn region_jobs_mut(&mut self) -> &mut RegionJobs { unimplemented!() }
        fn submit_region_job(&mut self, _: beichen_state::region_jobs::Job, _: &[ChunkPos]) -> u64 { unimplemented!() }
        fn cancel_region_job(&mut self, _: u64) -> bool { unimplemented!() }
        fn schematic_baker_mut(&mut self) -> &mut SchematicBaker { unimplemented!() }
        fn tick_profile_mut(&mut self) -> &mut Profile { unimplemented!() }
        fn tier2(&self) -> &beichen_state::tier2::Tier2Pool { unimplemented!() }
        fn take_game_slot(&mut self) -> GameSlot { unimplemented!() }
        fn swap_game_slot(&mut self, _: GameSlot) -> GameSlot { unimplemented!() }
        fn take_plugin_prewarm(&mut self) -> Option<beichen_state::hooks::PluginPrewarmHandle> { unimplemented!() }
        fn set_plugin_commands(&mut self, _: Vec<String>) { unimplemented!() }
        fn set_listen_mask(&mut self, _: beichen_state::hooks::EventMask) {}
        fn set_game_hooks(&mut self, _: Box<dyn GameHooks>) { unimplemented!() }
        fn run_command(&mut self, _: Option<i32>, _: &str) -> String { unimplemented!() }
        fn run_command_as(&mut self, _: Option<i32>, _: &str, _: &str, _: u8) -> String { unimplemented!() }
        fn request_stop(&mut self) { unimplemented!() }
        fn has_command_root(&self, _: &str) -> bool { unimplemented!() }
        fn command_root_names(&self) -> Vec<String> { unimplemented!() }
        fn register_plugin_command(&mut self, _: &PluginCommandSpec) { unimplemented!() }
        fn reset_plugin_commands(&mut self) { unimplemented!() }
        fn broadcast_command_trees(&self) { unimplemented!() }
        fn set_plugin_command_permission(&mut self, _: &[String], _: PluginCommandPermRule, _: PermissionCache) -> bool { unimplemented!() }
        fn set_command_hidden(&mut self, _: i32, _: &[String], _: bool) { unimplemented!() }
        fn set_player_perms(&mut self, _: Uuid, _: Option<beichen_player::PermSnapshot>) -> bool { unimplemented!() }
        fn send_permission_level(&mut self, _: i32) { unimplemented!() }
        fn give_item(&mut self, _: i32, _: &str, _: i32) -> anyhow::Result<()> { unimplemented!() }
        fn set_gamemode(&mut self, _: i32, _: i32) { unimplemented!() }
        fn teleport_player(&mut self, _: i32, _: LevelId, _: Vec3, _: f32, _: f32) { unimplemented!() }
        fn hurt_player_generic(&mut self, _: i32, _: f32) { unimplemented!() }
        fn kill_player_generic(&mut self, _: i32) { unimplemented!() }
        fn respawn_killed_player(&mut self, _: i32) -> bool { unimplemented!() }
        fn clear_player_effects(&mut self, _: i32) { unimplemented!() }
        fn apply_player_effect(&mut self, _: i32, _: MobEffectInstance) { unimplemented!() }
        fn remove_player_effect(&mut self, _: i32, _: u16) -> bool { unimplemented!() }
        fn drop_player_item(&mut self, _: i32, _: ItemStack) { unimplemented!() }
        fn add_item_cooldown(&mut self, _: i32, _: String, _: i32) { unimplemented!() }
        fn award_stat(&mut self, _: i32, _: StatCategory, _: &str, _: i32) { unimplemented!() }
        fn swing_main_hand(&mut self, _: i32) { unimplemented!() }
        fn detect_chat_rate_spam(&mut self, _: i32) { unimplemented!() }
        fn menu_sync(&mut self, _: i32, _: MenuSyncOp) { unimplemented!() }
        fn set_hidden_by_default(&mut self, _: Uuid, _: bool) { unimplemented!() }
        fn set_tab_hidden(&mut self, _: i32, _: i32, _: bool) -> bool { unimplemented!() }
        fn set_tablist_name(&mut self, _: i32, _: Option<&Text>) { unimplemented!() }
        fn refresh_status(&self) { unimplemented!() }
        fn play_threshold(&self) -> Option<usize> { unimplemented!() }
        fn reeval_entity_viewers(&mut self, _: i32, _: Option<usize>) { unimplemented!() }
        fn waypoint_hide_changed(&mut self, _: i32) { unimplemented!() }
        fn send_entity_packet_to_trackers(&self, _: i32, _: i32, _: Bytes, _: bool) { unimplemented!() }
        fn broadcast_raw(&self, id: i32, body: Bytes) {
            self.broadcasts.lock().unwrap().push((id, body));
        }
        fn spawn_entity(&mut self, _: LevelId, _: beichen_player::entity::store::EntData, _: Vec3, _: Vec3, _: f32, _: f32, _: Option<i32>) -> i32 { unimplemented!() }
        fn spawn_entity_reserved(&mut self, _: LevelId, _: i32, _: beichen_player::entity::store::EntData, _: Vec3, _: Vec3, _: f32, _: f32, _: Option<i32>) -> i32 { unimplemented!() }
        fn spawn_item_ctor(&mut self, _: LevelId, _: Vec3, _: i32, _: ItemStack) -> Option<i32> { unimplemented!() }
        fn spawn_item_entity_at(&mut self, _: LevelId, _: BlockPos, _: ItemStack) { unimplemented!() }
        fn spawn_experience_orb(&mut self, _: LevelId, _: Vec3, _: i32) -> i32 { unimplemented!() }
        fn explode_at(&mut self, _: LevelId, _: Vec3, _: f32, _: &str, _: mc_rules::explosion::BlockInteraction) { unimplemented!() }
        fn summon_mob_with_reason(&mut self, _: LevelId, _: &str, _: Vec3, _: &str) -> Option<i32> { unimplemented!() }
        fn spawn_dragon_at(&mut self, _: LevelId, _: Vec3, _: bool, _: f32) -> Option<i32> { unimplemented!() }
        fn summon_entity_from_nbt(&mut self, _: LevelId, _: &str, _: Vec3, _: &Compound) -> Result<i32, String> { unimplemented!() }
        fn load_nbt_into_entity(&mut self, _: i32, _: &Compound) -> bool { unimplemented!() }
        fn remove_entity(&mut self, _: i32) { unimplemented!() }
        fn remove_entity_with_cause(&mut self, _: i32, _: beichen_player::entity::store::RemovalCause) { unimplemented!() }
        fn mark_entity_removed(&mut self, _: i32, _: beichen_player::entity::store::RemovalCause) { unimplemented!() }
        fn move_entity_across(&mut self, _: i32, _: LevelId, _: LevelId, _: Vec3, _: Vec3, _: Option<(f32, f32)>, _: bool, _: Option<BlockPos>, _: bool) -> bool { unimplemented!() }
        fn passenger_op(&mut self, _: PassengerOp) -> bool { unimplemented!() }
        fn vehicle_of(&self, _: i32) -> Option<i32> { unimplemented!() }
        fn set_mob_target_player(&mut self, _: i32, _: Option<i32>) -> bool { unimplemented!() }
        fn mob_nav_move_to(&mut self, _: i32, _: i32, _: f64) -> bool { unimplemented!() }
        fn sync_mob_attributes(&mut self, _: i32) { unimplemented!() }
        fn instantiate_entity_chunk(&mut self, _: LevelId, _: ChunkPos, _: Vec<Compound>) -> usize { unimplemented!() }
        fn roll_loot_table_for(&mut self, _: &str, _: [f64; 3], _: Uuid) -> Option<Vec<ItemStack>> { unimplemented!() }
        fn eval_loot_table(&mut self, _: &str, _: Option<i32>, _: Option<&ItemStack>, _: bool, _: Option<[f64; 3]>) -> Vec<ItemStack> { unimplemented!() }
        fn set_block(&mut self, _: LevelId, _: BlockPos, _: BlockState, _: u32) -> Option<BlockState> { unimplemented!() }
        fn add_level_typed(&mut self, _: &str, _: &str, _: Option<beichen_world::chunkgen::GenerateSpec>) -> Option<LevelId> { unimplemented!() }
        fn remove_level(&mut self, _: LevelId) -> bool { unimplemented!() }
        fn cross_level_flush(&mut self) { unimplemented!() }
        fn queue_block_update(&mut self, _: LevelId, _: BlockPos) { unimplemented!() }
        fn update_neighbours_on_block_set(&mut self, _: LevelId, _: BlockPos, _: BlockState) { unimplemented!() }
        fn ack_block_changes_up_to(&mut self, _: i32, _: i32) { unimplemented!() }
        fn forget_replaced_container_counters(&mut self, _: LevelId) { unimplemented!() }
        fn sync_border_collision(&mut self, _: LevelId) { unimplemented!() }
        fn broadcast_level_event(&mut self, _: LevelId, _: i32, _: BlockPos, _: i32) { unimplemented!() }
        fn break_block_collect_drops(&mut self, _: LevelId, _: BlockPos, _: Option<&ItemStack>) -> Option<Vec<ItemStack>> { unimplemented!() }
        fn break_block_naturally(&mut self, _: LevelId, _: BlockPos, _: Option<&ItemStack>) -> bool { unimplemented!() }
        fn try_light_portal(&mut self, _: LevelId, _: BlockPos) -> bool { unimplemented!() }
        fn chiseled_shelf_set(&mut self, _: LevelId, _: BlockPos, _: usize, _: ItemStack) -> bool { unimplemented!() }
        fn send_particles(&self, _: ParticleReq<'_>) { unimplemented!() }
        fn replay_op(&mut self, _: ReplayOp<'_>) -> bool { unimplemented!() }
        fn add_level(&mut self, _: &str, _: Option<beichen_world::chunkgen::GenerateSpec>) -> Option<LevelId> { unimplemented!() }
        fn resend_chunks_to_viewers(&mut self, _: LevelId, _: &[ChunkPos]) { unimplemented!() }
        fn poll_bake_schematic(&mut self, _: u64) -> Result<Option<u64>, String> { unimplemented!() }
        fn team_inventory_sync(&mut self, _: i32, _: bool) { unimplemented!() }
        fn as_any(&self) -> &dyn Any { self }
        fn as_any_mut(&mut self) -> &mut dyn Any { self }
    }

    #[test]
    fn switching_teams_evicts_old_member_and_suppresses_stale_leave() {
        let dir = std::env::temp_dir().join(format!("beichen-team-sync-{}", std::process::id()));
        let mut ctx = ServerCtx::new("team-sync-test".into(), &dir, None);
        let mut host = FakeTeamHost::new();
        let broadcasts = host.broadcasts.clone();

        let ops = vec![
            RustTeamOp::Upsert {
                name: "equipo2".to_string(),
                prefix: String::new(),
                color: Cow::Borrowed("red"),
                friendly_fire: false,
                nametag: NametagVisibility::Always,
            },
            RustTeamOp::AddMember {
                team: "equipo2".to_string(),
                entry: "p".to_string(),
            },
            RustTeamOp::Upsert {
                name: "espectador".to_string(),
                prefix: String::new(),
                color: Cow::Borrowed("gray"),
                friendly_fire: false,
                nametag: NametagVisibility::Always,
            },
            RustTeamOp::AddMember {
                team: "espectador".to_string(),
                entry: "p".to_string(),
            },
            RustTeamOp::RemoveMember {
                team: "equipo2".to_string(),
                entry: "p".to_string(),
            },
        ];

        Api::new(&mut host, &mut ctx.state, "team-sync-test").apply_team_ops(&ops);

        let sent: Vec<cbui::SetPlayerTeam> = broadcasts
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| *id == cbui::SetPlayerTeam::ID)
            .map(|(_, body)| {
                let mut slice = body.as_ref();
                cbui::SetPlayerTeam::decode(&mut slice).expect("decode SetPlayerTeam")
            })
            .collect();

        assert!(
            !sent.iter().any(|pkt| matches!(
                pkt,
                cbui::SetPlayerTeam::Leave { name, .. } if name == "equipo2"
            )),
            "stale Leave for equipo2 must not be broadcast, got {sent:?}"
        );

        let mut replayed = Vec::new();
        for_each_team_replay_packet(&ctx.state, |pkt| replayed.push(pkt));
        let teams_with_p: Vec<String> = replayed
            .into_iter()
            .filter_map(|pkt| match pkt {
                cbui::SetPlayerTeam::Add { name, players, .. } if players.iter().any(|x| x == "p") => {
                    Some(name)
                }
                _ => None,
            })
            .collect();
        assert_eq!(teams_with_p, vec!["espectador".to_string()]);
    }
}
