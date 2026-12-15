//! Server-wide scoreboard. Two halves share one [`Scoreboard`]:
//!
//! * the team table `Entity.getTeam()` reads (`Scoreboard`:
//!   `playerTeams` and `getPlayersTeam`). Game modes change team state through
//!   `GameHost::apply_team_ops`; the Meetups and UHC hosts mirror every [`TeamOp`] into it next
//!   to their scoreboard packets, so chat (LuckPerms Chat placeholders and `/teammsg` receivers)
//!   and the player rows read one source of truth.
//! * the objectives, player scores and display slots of `Scoreboard`, changed by
//!   `/scoreboard` and `/trigger` (`command::scoreboard_cmds`), mirrored to the clients by the
//!   packet helpers below (`server/ServerScoreboard`), and saved to `data/scoreboard.dat`.
//!
//! Iteration order: vanilla keeps objectives and player scores in fastutil hash maps, whose order
//! the port does not reproduce. Objectives are listed in creation order; holders in name order.

use std::collections::{BTreeMap, HashMap};

use beichen_plugin_types::host::{NametagVisibility, TeamOp};
use bytes::Bytes;
use mc_nbt::{Compound, Tag};
use mc_protocol::Encode;
use mc_protocol::packets::play_clientbound_ui as cbui;
use mc_protocol::text::Text;

use beichen_world::stats::StatCategory;

use beichen_player::conn::ConnExt;
use crate::domains::PlayerSet;

/// `DisplaySlot` ids 0..18 (`DisplaySlot`), by serialized name.
pub const DISPLAY_SLOT_NAMES: [&str; 19] = [
    "list",
    "sidebar",
    "below_name",
    "sidebar.team.black",
    "sidebar.team.dark_blue",
    "sidebar.team.dark_green",
    "sidebar.team.dark_aqua",
    "sidebar.team.dark_red",
    "sidebar.team.dark_purple",
    "sidebar.team.gold",
    "sidebar.team.gray",
    "sidebar.team.dark_gray",
    "sidebar.team.blue",
    "sidebar.team.green",
    "sidebar.team.aqua",
    "sidebar.team.red",
    "sidebar.team.light_purple",
    "sidebar.team.yellow",
    "sidebar.team.white",
];

/// `TeamColor` ids 0..15 (`TeamColor`): the names `teamkill.<c>` and `killedByTeam.<c>` use.
pub const TEAM_COLOR_NAMES: [&str; 16] = [
    "black",
    "dark_blue",
    "dark_green",
    "dark_aqua",
    "dark_red",
    "dark_purple",
    "gold",
    "gray",
    "dark_gray",
    "blue",
    "green",
    "aqua",
    "red",
    "light_purple",
    "yellow",
    "white",
];

/// `ObjectiveCriteria.RenderType` (`ObjectiveCriteria`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderType {
    #[default]
    Integer,
    Hearts,
}

impl RenderType {
    /// `RenderType.getId()`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Integer => "integer",
            Self::Hearts => "hearts",
        }
    }

    pub fn by_id(id: &str) -> Option<Self> {
        match id {
            "integer" => Some(Self::Integer),
            "hearts" => Some(Self::Hearts),
            _ => None,
        }
    }

    fn wire(self) -> cbui::ScoreboardRenderType {
        match self {
            Self::Integer => cbui::ScoreboardRenderType::Integer,
            Self::Hearts => cbui::ScoreboardRenderType::Hearts,
        }
    }
}

/// The longest serialized entry id this port will hold inline. Vanilla's
/// longest `minecraft:custom_stat` id is under 40 bytes
/// (`minecraft:play_time` … `minecraft:animals_bred`); 64 leaves room for a
/// datapack-namespaced entry without allocating in a `Copy` criteria.
pub const MAX_STAT_ENTRY_LEN: usize = 64;

/// A serialized stat entry id (`minecraft:stone`, `minecraft:zombie`) held
/// inline, so [`Criteria`] stays `Copy` and `Eq` without an allocation.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StatEntryName {
    len: u8,
    bytes: [u8; MAX_STAT_ENTRY_LEN],
}

impl StatEntryName {
    /// The id, or `None` when it does not fit inline (a datapack entry name
    /// past 64 bytes never reaches a vanilla registry anyway).
    pub fn new(name: &str) -> Option<Self> {
        if name.len() > MAX_STAT_ENTRY_LEN {
            return None;
        }
        let mut bytes = [0u8; MAX_STAT_ENTRY_LEN];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        Some(Self {
            len: name.len() as u8,
            bytes,
        })
    }

    pub fn as_str(&self) -> &str {
        // Only ever filled from a `&str` in `new`.
        std::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }
}

impl std::fmt::Debug for StatEntryName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

/// The criteria the server knows (`ObjectiveCriteria`), including
/// the `minecraft.<stat_type>:<entry>` fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Criteria {
    Dummy,
    Trigger,
    DeathCount,
    PlayerKillCount,
    TotalKillCount,
    Health,
    Food,
    Air,
    Armor,
    Experience,
    Level,
    /// `teamkill.<color>` — index into [`TEAM_COLOR_NAMES`].
    TeamKill(u8),
    /// `killedByTeam.<color>` — index into [`TEAM_COLOR_NAMES`].
    KilledByTeam(u8),
    /// `minecraft.<stat_type>:<entry>` — a `Stat`-backed criterion
    /// (`ObjectiveCriteria.byName`'s fallback, `ObjectiveCriteria`).
    /// Writable like `dummy`: an award adds its delta to the score, so an
    /// objective created after some awards (or set by hand) is not seeded
    /// with the lifetime counter. Never sampled per tick.
    Stat(StatCategory, StatEntryName),
}

fn team_color_index(name: &str) -> Option<u8> {
    TEAM_COLOR_NAMES
        .iter()
        .position(|c| *c == name)
        .map(|i| i as u8)
}

impl Criteria {
    /// `ObjectiveCriteria.byName` (`ObjectiveCriteria`): the
    /// registered custom names first, then the stat-type fallback for a name
    /// with a `:` in it.
    pub fn by_name(name: &str) -> Option<Self> {
        let registered = match name {
            "dummy" => Some(Self::Dummy),
            "trigger" => Some(Self::Trigger),
            "deathCount" => Some(Self::DeathCount),
            "playerKillCount" => Some(Self::PlayerKillCount),
            "totalKillCount" => Some(Self::TotalKillCount),
            "health" => Some(Self::Health),
            "food" => Some(Self::Food),
            "air" => Some(Self::Air),
            "armor" => Some(Self::Armor),
            "xp" => Some(Self::Experience),
            "level" => Some(Self::Level),
            _ => None,
        };
        if registered.is_some() {
            return registered;
        }
        if let Some(c) = name.strip_prefix("teamkill.") {
            return Some(Self::TeamKill(team_color_index(c)?));
        }
        if let Some(c) = name.strip_prefix("killedByTeam.") {
            return Some(Self::KilledByTeam(team_color_index(c)?));
        }
        // The stat fallback:
        // `BuiltInRegistries.STAT_TYPE.getOptional(Identifier.bySeparator(
        // name.substring(0, colonPos), '.'))` then
        // `statType.getRegistry().getOptional(Identifier.bySeparator(
        // name.substring(colonPos + 1), '.'))` — i.e. `minecraft.killed:minecraft.zombie`.
        // The port resolves the stat type here and carries the entry verbatim;
        // the counters own it and only a registry entry can be awarded.
        let (stat_type, entry) = name.split_once(':')?;
        let category = StatCategory::by_name(stat_type)?;
        // `Identifier.bySeparator(entry, '.')`: `minecraft.zombie` → the
        // registry id `minecraft:zombie`. A name already written with a colon
        // is taken as-is.
        let entry = if entry.contains(':') {
            entry.to_string()
        } else {
            entry.replace('.', ":")
        };
        // `ObjectiveCriteria.getStat` (`ObjectiveCriteria-`): the id must be an entry of the stat type's registry
        // (`statType.getRegistry().getOptional(id)`), so `minecraft.killed:minecraft.nope` is no criterion.
        mc_data::registry::protocol_id(category.registry, &entry)?;
        StatEntryName::new(&entry).map(|e| Self::Stat(category, e))
    }

    /// `ObjectiveCriteria.getName()`.
    pub fn name(self) -> String {
        match self {
            Self::Dummy => "dummy".into(),
            Self::Trigger => "trigger".into(),
            Self::DeathCount => "deathCount".into(),
            Self::PlayerKillCount => "playerKillCount".into(),
            Self::TotalKillCount => "totalKillCount".into(),
            Self::Health => "health".into(),
            Self::Food => "food".into(),
            Self::Air => "air".into(),
            Self::Armor => "armor".into(),
            Self::Experience => "xp".into(),
            Self::Level => "level".into(),
            Self::TeamKill(c) => format!("teamkill.{}", TEAM_COLOR_NAMES[c as usize]),
            Self::KilledByTeam(c) => format!("killedByTeam.{}", TEAM_COLOR_NAMES[c as usize]),
            // `ObjectiveCriteria.getName()` for a stat criterion is
            // `<stat type id>:<entry id>`, and `StatType.getStat(value).getName()`
            // joins them with the registry ids spelled by dots
            // (`Identifier.bySeparator`), e.g. `minecraft.killed:minecraft.zombie`.
            Self::Stat(category, entry) => {
                let stat_type = format!("minecraft.{}", category.name);
                let entry = entry.as_str();
                match entry.split_once(':') {
                    Some((ns, path)) => format!("{stat_type}:{ns}.{path}"),
                    None => format!("{stat_type}:{entry}"),
                }
            }
        }
    }

    /// `ObjectiveCriteria.isReadOnly()`: the server writes these
    /// (`ServerPlayer`). A `Stat` criterion (`registerCustom(name, false)`)
    /// is writable, so `/scoreboard players set` accepts it.
    pub fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::Health | Self::Food | Self::Air | Self::Armor | Self::Experience | Self::Level
        )
    }

    /// Whether the value is sampled from player state each tick
    /// (`ServerPlayer.doTick`'s recorded values). A `Stat` criterion is
    /// event-driven instead: awards add their delta when they happen.
    pub fn is_sampled(self) -> bool {
        self.is_read_only()
    }

    /// `ObjectiveCriteria.getDefaultRenderType()`.
    pub fn default_render_type(self) -> RenderType {
        if self == Self::Health {
            RenderType::Hearts
        } else {
            RenderType::Integer
        }
    }
}

/// `Objective` (`Objective`): one named objective.
#[derive(Clone, Debug, PartialEq)]
pub struct Objective {
    pub name: String,
    pub criteria: Criteria,
    /// `Objective.getDisplayName()`, a text component.
    pub display_name: Text,
    pub render_type: RenderType,
    pub display_auto_update: bool,
    pub number_format: Option<cbui::NumberFormat>,
}

impl Objective {
    /// `Objective.getFormattedDisplayName()`: the display name in square brackets
    /// (`ComponentUtils.wrapInSquareBrackets`, key `chat.square_brackets`).
    pub fn formatted_display_name(&self) -> Text {
        Text::translatable_with("chat.square_brackets", vec![self.display_name.clone()])
    }
}

/// `Score` (`Score`): one holder's value on one objective.
#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    pub value: i32,
    /// `Score.locked`. A new score is locked (`Score`), so `/trigger` refuses it until
    /// `players enable` unlocks it.
    pub locked: bool,
    pub display: Option<Text>,
    pub number_format: Option<cbui::NumberFormat>,
}

impl Default for Score {
    fn default() -> Self {
        Self {
            value: 0,
            locked: true,
            display: None,
            number_format: None,
        }
    }
}

impl Score {
    /// Whether two scores send the same `SetScore` packet (`locked` is not on the wire).
    fn same_on_wire(&self, other: &Self) -> bool {
        self.value == other.value
            && self.display == other.display
            && self.number_format == other.number_format
    }
}

/// Team table plus entry membership, and the objective/score/display model.
#[derive(Debug, Default)]
pub struct Scoreboard {
    teams: HashMap<String, ScoreTeam>,
    /// Team names in creation order (`getPlayerTeams()`, the `/team list` order).
    team_order: Vec<String>,
    /// Entry (player name) → team name. An entry is on at most one team.
    entries: HashMap<String, String>,
    /// `objectivesByName`, in creation order.
    objectives: Vec<Objective>,
    /// `playerScores`: holder → (objective name → score). An emptied holder stays until
    /// `players reset` removes it, as in `Scoreboard.removeObjective`.
    scores: BTreeMap<String, Vec<(String, Score)>>,
    /// `displayObjectives`: slot id → objective name.
    display: [Option<String>; 19],
    /// Set by every objective/score/display mutation; `save` writes `data/scoreboard.dat` then.
    dirty: bool,
    /// `ServerPlayer.lastRecorded*`: the read-only values each player last reported.
    recorded: HashMap<i32, Recorded>,
}

/// One team, as chat and `/team` need it (`PlayerTeam`, `PlayerTeam`).
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreTeam {
    /// `PlayerTeam.getDisplayName()` (`new PlayerTeam` sets it to the name).
    pub display_name: Text,
    /// `PlayerTeam.getPlayerPrefix()` — legacy section-coded text
    /// (`§<code>[LABEL] ` on Meetups, `MeetupsTeamManager`).
    pub prefix: String,
    /// The component a `/team modify prefix` set. `None` while only a mode styled the team
    /// (`TeamOp::Upsert`), whose prefix is legacy text: the packets then carry
    /// `Text::literal(prefix)`.
    pub prefix_text: Option<Text>,
    /// `PlayerTeam.getPlayerSuffix()`, legacy section-coded for the chat line.
    pub suffix: String,
    /// Keep rich suffix styling for packets and persistence, just like the prefix.
    pub suffix_text: Option<Text>,
    /// `PlayerTeam.getColor()` as the legacy code `0-9a-f`; `None` after
    /// `color reset` (`PlayerTeam.color` is `Optional<TeamColor>`, `PlayerTeam`).
    pub color: Option<char>,
    /// `Team.isAllowFriendlyFire()` — the `allowFriendlyFire` flag of the
    /// `TeamOp::Upsert` that last styled this team, or `/team modify friendlyFire`.
    pub friendly_fire: bool,
    /// `PlayerTeam.canSeeFriendlyInvisibles()` (`PlayerTeam`).
    pub see_friendly_invisibles: bool,
    /// `PlayerTeam.getNameTagVisibility()` (`PlayerTeam`).
    pub nametag_visibility: cbui::TeamVisibility,
    /// `PlayerTeam.getDeathMessageVisibility()` (`PlayerTeam`).
    pub death_message_visibility: cbui::TeamVisibility,
    /// `PlayerTeam.getCollisionRule()` (`PlayerTeam`).
    pub collision_rule: cbui::TeamCollisionRule,
    /// Whether `data/scoreboard.dat` saves the team: `/team add` and loaded teams do, the
    /// per-session teams a mode mirrors through `TeamOp` do not (see the module header).
    pub persisted: bool,
}

impl ScoreTeam {
    /// `new PlayerTeam(scoreboard, name)`: display name = the name, empty prefix/suffix, no
    /// colour, friendly fire and friendly invisibility on, every visibility/rule `always`
    /// (`PlayerTeam`).
    pub fn new(name: &str) -> Self {
        Self {
            display_name: Text::literal(name),
            prefix: String::new(),
            prefix_text: None,
            suffix: String::new(),
            suffix_text: None,
            color: None,
            friendly_fire: true,
            see_friendly_invisibles: true,
            nametag_visibility: cbui::TeamVisibility::Always,
            death_message_visibility: cbui::TeamVisibility::Always,
            collision_rule: cbui::TeamCollisionRule::Always,
            persisted: false,
        }
    }

    /// `PlayerTeam.getFormattedDisplayName` (`PlayerTeam`): `[name]` in the team
    /// colour, hovering the name and suggesting it on click (`displayNameStyle`).
    pub fn formatted_display_name(&self) -> Text {
        let inner = self
            .display_name
            .clone()
            .insertion(self.display_name.to_plain())
            .hover(mc_protocol::text::HoverEvent::ShowText(Box::new(
                self.display_name.clone(),
            )));
        let mut root = Text::literal("[").then(inner).then(Text::literal("]"));
        root.style.color = self.color_text();
        root
    }

    /// The team inputs `PlayerTeam.getFormattedName` reads (`PlayerTeam`): the prefix and suffix components
    /// and the colour.
    pub fn name_style(&self) -> mc_rules::combat_tracker::TeamNameStyle {
        mc_rules::combat_tracker::TeamNameStyle {
            prefix: self.prefix_component(),
            suffix: self.suffix_component(),
            color: self.color_text(),
        }
    }

    /// `PlayerTeam.getPlayerPrefix()` as the packet field.
    pub fn prefix_component(&self) -> Text {
        self.prefix_text
            .clone()
            .unwrap_or_else(|| Text::literal(self.prefix.clone()))
    }

    /// `PlayerTeam.getPlayerSuffix()` as the packet field.
    pub fn suffix_component(&self) -> Text {
        self.suffix_text.clone().unwrap_or_else(|| Text::literal(self.suffix.clone()))
    }

    /// `TeamColor.textColor()` of the stored legacy code.
    pub fn color_text(&self) -> Option<mc_protocol::text::TextColor> {
        let code = self.color?;
        let idx = code.to_digit(16)? as usize;
        let (name, value) = mc_protocol::text::LEGACY_COLORS[idx];
        Some(mc_protocol::text::TextColor::Named(name, value))
    }

    /// `TeamColor` wire id of the stored code (`None` = the colour is cleared).
    pub fn color_id(&self) -> Option<cbui::TeamColor> {
        Some(cbui::TeamColor(self.color?.to_digit(16)? as i32))
    }
}

impl Scoreboard {
    /// Apply one mutation the way `Scoreboard` does. Removing an entry only
    /// takes effect when it is on that team (`Scoreboard.removePlayerFromTeam`).
    pub fn apply(&mut self, op: &TeamOp) {
        match op {
            TeamOp::Upsert {
                name,
                prefix,
                color,
                friendly_fire,
                nametag,
            } => {
                let team = self
                    .teams
                    .entry(name.clone())
                    .or_insert_with(|| new_team(name));
                team.prefix = prefix.clone();
                team.prefix_text = None;
                team.color = Some(colour_code(color.as_ref()));
                team.friendly_fire = *friendly_fire;
                // `PlayerTeam.setNameTagVisibility` (`PlayerTeam`).
                team.nametag_visibility = match nametag {
                    NametagVisibility::Always => cbui::TeamVisibility::Always,
                    NametagVisibility::Never => cbui::TeamVisibility::Never,
                    NametagVisibility::ForOtherTeams => cbui::TeamVisibility::HideForOtherTeams,
                };
            }
            TeamOp::AddMember { team, entry } => {
                self.teams
                    .entry(team.clone())
                    .or_insert_with(|| new_team(team));
                self.entries.insert(entry.clone(), team.clone());
            }
            TeamOp::RemoveMember { team, entry } => {
                if self.entries.get(entry).is_some_and(|t| t == team) {
                    self.entries.remove(entry);
                }
            }
            TeamOp::Clear { name } => {
                self.teams.remove(name);
                self.entries.retain(|_, t| t != name);
            }
        }
    }

    /// `Scoreboard.getPlayersTeam(entry)`: the team name and team of an
    /// entry, `None` when the entry is on no team.
    pub fn team_of(&self, entry: &str) -> Option<(&str, &ScoreTeam)> {
        let name = self.entries.get(entry)?;
        let team = self.teams.get(name)?;
        Some((name.as_str(), team))
    }

    /// Scoreboard names that may have a team, including non-player UUIDs.
    pub fn member_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// `Player.canHarmPlayer` (`Player`) for two entries: an entry
    /// on the same team as the target harms it only while that team allows
    /// friendly fire. Entries on no team can always harm.
    pub fn can_harm(&self, attacker: &str, victim: &str) -> bool {
        match (self.team_of(attacker), self.team_of(victim)) {
            (Some((a, team)), Some((v, _))) if a == v => team.friendly_fire,
            _ => true,
        }
    }

    /// `Entity.isAlliedTo(Entity)` (`Entity`) for two entries: `considersEntityAsAlly` is the same team
    /// (`Entity`), and `Team.isAlliedTo` is identity (`Team`). Members of one team are allied
    /// whatever its friendly-fire flag; an entry on no team is allied with nothing.
    pub fn is_allied(&self, a: &str, b: &str) -> bool {
        match (self.team_of(a), self.team_of(b)) {
            (Some((x, _)), Some((y, _))) => x == y,
            _ => false,
        }
    }

    /// `Scoreboard.getPlayerTeams()` (`Scoreboard`) in creation (insertion) order:
    /// the `/team list` order, which vanilla reads off a fastutil map the port does not
    /// reproduce (insertion order is the one observable here).
    pub fn team_names(&self) -> Vec<String> {
        self.team_order.iter().cloned().collect()
    }

    /// `Scoreboard.getPlayerTeam(name)` (`Scoreboard`).
    pub fn team(&self, name: &str) -> Option<&ScoreTeam> {
        self.teams.get(name)
    }

    /// Mutable team access for a `/team modify` field write; the caller reports the change with
    /// [`team_changed`] (`PlayerTeam.set*` → `onTeamChanged`).
    pub fn team_mut(&mut self, name: &str) -> Option<&mut ScoreTeam> {
        self.teams.get_mut(name)
    }

    /// `Scoreboard.addPlayerTeam` (`Scoreboard`): a fresh `PlayerTeam`, or the
    /// existing team untouched.
    pub fn add_team(&mut self, name: &str, persisted: bool) -> bool {
        if self.teams.contains_key(name) {
            return false;
        }
        let mut team = ScoreTeam::new(name);
        team.persisted = persisted;
        self.teams.insert(name.to_string(), team);
        self.team_order.push(name.to_string());
        self.dirty = true;
        true
    }

    /// `Scoreboard.removePlayerTeam` (`Scoreboard`): the team and every member's
    /// entry go; returns the removed team.
    pub fn remove_team(&mut self, name: &str) -> Option<ScoreTeam> {
        let team = self.teams.remove(name)?;
        self.entries.retain(|_, t| t != name);
        self.team_order.retain(|t| t != name);
        self.dirty = true;
        Some(team)
    }

    /// `Scoreboard.addPlayerToTeam` (`Scoreboard`): an entry on another team first
    /// leaves it. `true` when the membership changed.
    pub fn add_member(&mut self, entry: &str, team: &str) -> bool {
        self.teams
            .entry(team.to_string())
            .or_insert_with(|| new_team(team));
        if !self.team_order.iter().any(|t| t == team) {
            self.team_order.push(team.to_string());
        }
        if self.entries.get(entry).is_some_and(|t| t == team) {
            return false;
        }
        self.entries.insert(entry.to_string(), team.to_string());
        self.dirty = true;
        true
    }

    /// `Scoreboard.removePlayerFromTeam(entry)` (`Scoreboard`): the entry's team
    /// name, or `None` when it was on no team.
    pub fn remove_member(&mut self, entry: &str) -> Option<String> {
        let team = self.entries.remove(entry)?;
        self.dirty = true;
        Some(team)
    }

    /// `PlayerTeam.getPlayers()` (`PlayerTeam`) in name order: the members of a team.
    pub fn team_members(&self, team: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, t)| t.as_str() == team)
            .map(|(e, _)| e.clone())
            .collect();
        names.sort();
        names
    }

    /// Whether the model changed since the last `data/scoreboard.dat` write.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// `Scoreboard.getObjective(name)`.
    pub fn objective(&self, name: &str) -> Option<&Objective> {
        self.objectives.iter().find(|o| o.name == name)
    }

    /// `Scoreboard.getObjectives()`, in creation order.
    pub fn objectives(&self) -> &[Objective] {
        &self.objectives
    }

    /// `Scoreboard.getDisplayObjective(slot)` as the objective name.
    pub fn display_slot(&self, slot: usize) -> Option<&str> {
        self.display.get(slot)?.as_deref()
    }

    /// `ServerScoreboard.getObjectiveDisplaySlotCount`: how many slots show `name`.
    pub fn display_count(&self, name: &str) -> usize {
        self.display
            .iter()
            .filter(|s| s.as_deref() == Some(name))
            .count()
    }

    /// `Scoreboard.getPlayerScoreInfo`: the score of `holder` on `objective`.
    pub fn score(&self, holder: &str, objective: &str) -> Option<&Score> {
        self.scores
            .get(holder)?
            .iter()
            .find(|(o, _)| o == objective)
            .map(|(_, s)| s)
    }

    /// `Scoreboard.getTrackedPlayers()`: every holder with an entry, in name order.
    pub fn tracked_holders(&self) -> Vec<String> {
        self.scores.keys().cloned().collect()
    }

    /// `Scoreboard.listPlayerScores(player)`: the holder's scores in creation order.
    pub fn holder_scores(&self, holder: &str) -> Vec<(&str, &Score)> {
        self.scores
            .get(holder)
            .map(|v| v.iter().map(|(o, s)| (o.as_str(), s)).collect())
            .unwrap_or_default()
    }

    /// `Scoreboard.listPlayerScores(objective)`: every holder's score on `objective`.
    pub fn objective_scores(&self, objective: &str) -> Vec<(&str, &Score)> {
        self.scores
            .iter()
            .filter_map(|(h, v)| {
                v.iter()
                    .find(|(o, _)| o == objective)
                    .map(|(_, s)| (h.as_str(), s))
            })
            .collect()
    }

    /// `Scoreboard.getOrCreatePlayerScore` without the packets: the score, and whether it was created.
    fn score_or_create(&mut self, holder: &str, objective: &str) -> (&mut Score, bool) {
        if self.scores.contains_key(holder) {
            let entries = self.scores.get_mut(holder).expect("holder checked above");
            if let Some(idx) = entries.iter().position(|(o, _)| o == objective) {
                return (&mut entries[idx].1, false);
            }
            self.dirty = true;
            entries.push((objective.to_string(), Score::default()));
            let last = entries.len() - 1;
            return (&mut entries[last].1, true);
        }
        self.dirty = true;
        let entries = self.scores.entry(holder.to_string()).or_default();
        entries.push((objective.to_string(), Score::default()));
        (&mut entries[0].1, true)
    }

    /// `Scoreboard.Objective` model insert (the caller checks the name is free).
    fn insert_objective(&mut self, objective: Objective) {
        self.objectives.push(objective);
        self.dirty = true;
    }

    /// Model half of `Scoreboard.removeObjective`: drop the objective and its scores (holders stay).
    fn drop_objective(&mut self, name: &str) -> Option<Objective> {
        let idx = self.objectives.iter().position(|o| o.name == name)?;
        let removed = self.objectives.remove(idx);
        for scores in self.scores.values_mut() {
            scores.retain(|(o, _)| o != name);
        }
        self.dirty = true;
        Some(removed)
    }

    /// Model half of `Scoreboard.resetAllPlayerScores`; `true` when the holder had scores.
    fn drop_holder(&mut self, holder: &str) -> bool {
        let removed = self.scores.remove(holder).is_some();
        self.dirty |= removed;
        removed
    }

    /// Model half of `Scoreboard.resetSinglePlayerScore`: `(holder_removed, score_removed)`.
    fn drop_score(&mut self, holder: &str, objective: &str) -> (bool, bool) {
        let Some(scores) = self.scores.get_mut(holder) else {
            return (false, false);
        };
        let before = scores.len();
        scores.retain(|(o, _)| o != objective);
        let score_removed = scores.len() != before;
        let holder_removed = scores.is_empty();
        if holder_removed {
            self.scores.remove(holder);
        }
        self.dirty |= score_removed || holder_removed;
        (holder_removed, score_removed)
    }

    /// Model half of a display-slot assignment; returns the previous name.
    fn set_slot(&mut self, slot: usize, name: Option<String>) -> Option<String> {
        self.dirty = true;
        std::mem::replace(&mut self.display[slot], name)
    }

    /// Whether any slot shows `name` (the `trackedObjectives` membership, `ServerScoreboard`).
    fn is_tracked(&self, name: &str) -> bool {
        self.display_count(name) > 0
    }

    /// `ServerScoreboard.trackedObjectives` non-empty: some slot shows an objective. A holder that is removed
    /// is announced to the clients only then (`ServerScoreboard.onPlayerRemoved`, ServerScoreboard).
    fn any_tracked(&self) -> bool {
        self.display.iter().any(Option::is_some)
    }
}

/// A team the mode has not styled yet: `new PlayerTeam` defaults (`PlayerTeam`).
fn new_team(name: &str) -> ScoreTeam {
    ScoreTeam::new(name)
}

/// `NamedTextColor` name → `TeamColor` id (0..15): the `ChatFormatting`
/// ordinal the 26.2 `SetPlayerTeam` colour field carries. Unknown names
/// (UHC's `#rrggbb` palette) map to white (15).
pub fn team_color_id(name: &str) -> i32 {
    match name.to_ascii_lowercase().as_str() {
        "black" => 0,
        "dark_blue" => 1,
        "dark_green" => 2,
        "dark_aqua" => 3,
        "dark_red" => 4,
        "dark_purple" => 5,
        "gold" => 6,
        "gray" => 7,
        "dark_gray" => 8,
        "blue" => 9,
        "green" => 10,
        "aqua" => 11,
        "red" => 12,
        "light_purple" => 13,
        "yellow" => 14,
        "white" => 15,
        _ => 15,
    }
}

/// Legacy colour code (`ChatFormatting.getChar`) of a team colour name.
fn colour_code(name: &str) -> char {
    char::from_digit(team_color_id(name) as u32, 16).unwrap_or('f')
}

// ---------------------------------------------------------------------------
// Packets and mutations on the server (`ServerScoreboard`)
// ---------------------------------------------------------------------------

fn broadcast<P: Encode>(players: &PlayerSet, id: i32, packet: &P) {
    let mut body = Vec::with_capacity(32);
    packet.encode(&mut body);
    players.broadcast_raw(id, Bytes::from(body));
}

fn objective_packet(objective: &Objective, method: i8) -> cbui::SetObjective {
    cbui::SetObjective {
        objective_name: objective.name.clone(),
        method,
        display_name: objective.display_name.clone(),
        render_type: objective.render_type.wire(),
        number_format: objective.number_format.clone(),
    }
}

fn display_packet(slot: usize, objective: Option<&str>) -> cbui::SetDisplayObjective {
    cbui::SetDisplayObjective {
        slot: cbui::DisplaySlot(slot as i32),
        objective_name: objective.unwrap_or("").to_string(),
    }
}

fn score_packet(holder: &str, objective: &str, score: &Score) -> cbui::SetScore {
    cbui::SetScore {
        owner: holder.to_string(),
        objective_name: objective.to_string(),
        score: score.value,
        display: score.display.clone(),
        number_format: score.number_format.clone(),
    }
}

/// `ServerScoreboard.getStartTrackingPackets` sent to every player (`startTrackingObjective`).
fn start_tracking(players: &mut PlayerSet, name: &str) {
    let Some(objective) = players.scoreboard.objective(name).cloned() else {
        return;
    };
    broadcast(
        players,
        cbui::SetObjective::ID,
        &objective_packet(&objective, cbui::SetObjective::METHOD_ADD),
    );
    for slot in 0..players.scoreboard.display.len() {
        if players.scoreboard.display_slot(slot) == Some(name) {
            broadcast(
                players,
                cbui::SetDisplayObjective::ID,
                &display_packet(slot, Some(name)),
            );
        }
    }
    let rows: Vec<cbui::SetScore> = players
        .scoreboard
        .objective_scores(name)
        .into_iter()
        .map(|(holder, score)| score_packet(holder, name, score))
        .collect();
    for row in &rows {
        broadcast(players, cbui::SetScore::ID, row);
    }
}

/// `ServerScoreboard.stopTrackingObjective`: the objective leaves every client.
fn stop_tracking(players: &PlayerSet, objective: &Objective) {
    broadcast(
        players,
        cbui::SetObjective::ID,
        &objective_packet(objective, cbui::SetObjective::METHOD_REMOVE),
    );
}

/// `ServerScoreboard.setDisplayObjective` (`ServerScoreboard`): the packets follow
/// the vanilla branches. `objective: None` clears the slot.
pub fn set_display_slot(players: &mut PlayerSet, slot: usize, objective: Option<&str>) {
    let new = objective.map(str::to_string);
    let new_was_tracked = objective.is_some_and(|n| players.scoreboard.is_tracked(n));
    let old = players.scoreboard.set_slot(slot, new.clone());
    if old != new {
        if let Some(old_name) = old {
            if players.scoreboard.display_count(&old_name) > 0 {
                broadcast(
                    players,
                    cbui::SetDisplayObjective::ID,
                    &display_packet(slot, new.as_deref()),
                );
            } else if let Some(obj) = players.scoreboard.objective(&old_name).cloned() {
                stop_tracking(players, &obj);
            }
        }
    }
    if let Some(name) = new {
        if new_was_tracked {
            broadcast(
                players,
                cbui::SetDisplayObjective::ID,
                &display_packet(slot, Some(&name)),
            );
        } else {
            start_tracking(players, &name);
        }
    }
}

/// `Scoreboard.addObjective` + `ServerScoreboard.onObjectiveAdded` (no packet: not tracked yet).
pub fn add_objective(players: &mut PlayerSet, objective: Objective) {
    players.scoreboard.insert_objective(objective);
}

/// `Scoreboard.removeObjective` + `ServerScoreboard.onObjectiveRemoved`: clears the slots that
/// show it (each one sends its display packet), then the objective leaves the clients.
pub fn remove_objective(players: &mut PlayerSet, name: &str) -> bool {
    if players.scoreboard.objective(name).is_none() {
        return false;
    }
    for slot in 0..players.scoreboard.display.len() {
        if players.scoreboard.display_slot(slot) == Some(name) {
            set_display_slot(players, slot, None);
        }
    }
    let Some(removed) = players.scoreboard.drop_objective(name) else {
        return false;
    };
    if players.scoreboard.is_tracked(name) {
        stop_tracking(players, &removed);
    }
    true
}

/// Applies a display-name, render-type, auto-update or number-format change to an objective
/// (`Objective.set*` → `onObjectiveChanged`): `SetObjective(change)` while tracked.
pub fn objective_changed(players: &mut PlayerSet, name: &str) {
    players.scoreboard.dirty = true;
    let Some(objective) = players.scoreboard.objective(name).cloned() else {
        return;
    };
    if players.scoreboard.is_tracked(name) {
        broadcast(
            players,
            cbui::SetObjective::ID,
            &objective_packet(&objective, cbui::SetObjective::METHOD_CHANGE),
        );
    }
}

/// Mutable access to one objective, marking the model dirty. The caller reports the change with
/// [`objective_changed`] (`Objective.set*` → `onObjectiveChanged`).
pub fn objective_mut<'a>(players: &'a mut PlayerSet, name: &str) -> Option<&'a mut Objective> {
    players.scoreboard.dirty = true;
    players
        .scoreboard
        .objectives
        .iter_mut()
        .find(|o| o.name == name)
}

/// `ScoreAccess` edit: `edit` runs on the score (created, locked, when missing). A `SetScore`
/// goes to every client when the objective is tracked and the wire fields changed or the score
/// was created (`Scoreboard.getOrCreatePlayerScore`, `sendScoreToPlayers`).
pub fn edit_score(
    players: &mut PlayerSet,
    holder: &str,
    objective: &str,
    edit: impl FnOnce(&mut Score),
) {
    let tracked = players.scoreboard.is_tracked(objective);
    let packet = {
        let (score, created) = players.scoreboard.score_or_create(holder, objective);
        // Fast path for the 99.9% numeric-only scores (no custom display / number_format):
        // avoids cloning `Score` twice when the score is unchanged or untracked.
        let (changed, wire_changed) = if score.display.is_none() && score.number_format.is_none() {
            let old_val = score.value;
            let old_locked = score.locked;
            edit(score);
            let wire_changed = score.value != old_val
                || score.display.is_some()
                || score.number_format.is_some();
            (wire_changed || score.locked != old_locked, wire_changed)
        } else {
            let before = score.clone();
            edit(score);
            let wire_changed = !score.same_on_wire(&before);
            (wire_changed || score.locked != before.locked, wire_changed)
        };
        let pkt = if (created || wire_changed) && tracked {
            Some(score_packet(holder, objective, score))
        } else {
            None
        };
        (changed, pkt)
    };
    if packet.0 {
        players.scoreboard.dirty = true;
    }
    if let Some(pkt) = packet.1 {
        broadcast(players, cbui::SetScore::ID, &pkt);
    }
}

/// `Scoreboard.resetAllPlayerScores` + `onPlayerRemoved`: `ResetScore(holder, all)` to every client, when some
/// objective is shown (`ServerScoreboard.onPlayerRemoved`, ServerScoreboard).
pub fn reset_holder(players: &mut PlayerSet, holder: &str) {
    if players.scoreboard.drop_holder(holder) && players.scoreboard.any_tracked() {
        broadcast(
            players,
            cbui::ResetScore::ID,
            &cbui::ResetScore {
                owner: holder.to_string(),
                objective_name: None,
            },
        );
    }
}

/// `Scoreboard.resetSinglePlayerScore` + `onPlayerRemoved` / `onPlayerScoreRemoved`.
pub fn reset_score(players: &mut PlayerSet, holder: &str, objective: &str) {
    let (holder_removed, score_removed) = players.scoreboard.drop_score(holder, objective);
    if holder_removed && players.scoreboard.any_tracked() {
        broadcast(
            players,
            cbui::ResetScore::ID,
            &cbui::ResetScore {
                owner: holder.to_string(),
                objective_name: None,
            },
        );
    } else if score_removed && players.scoreboard.is_tracked(objective) {
        broadcast(
            players,
            cbui::ResetScore::ID,
            &cbui::ResetScore {
                owner: holder.to_string(),
                objective_name: Some(objective.to_string()),
            },
        );
    }
}

/// Every objective of `criteria` gets `edit` for `holder` (`Scoreboard.forAllObjectives`, which
/// writes read-only criteria too). Event-driven: callers run it only on the event that changes the value.
pub fn for_each_criteria(
    players: &mut PlayerSet,
    criteria: Criteria,
    holder: &str,
    mut edit: impl FnMut(&mut Score),
) {
    if !players.scoreboard.objectives().iter().any(|o| o.criteria == criteria) {
        return;
    }
    let names: Vec<String> = players
        .scoreboard
        .objectives()
        .iter()
        .filter(|o| o.criteria == criteria)
        .map(|o| o.name.clone())
        .collect();
    for name in names {
        edit_score(players, holder, &name, &mut edit);
    }
}

/// Whether any objective uses `criteria` (lets hot paths skip the work).
pub fn has_criteria(players: &PlayerSet, criteria: Criteria) -> bool {
    players
        .scoreboard
        .objectives()
        .iter()
        .any(|o| o.criteria == criteria)
}

/// `TeamParameters` of a stored team.
fn team_parameters(team: &ScoreTeam) -> cbui::TeamParameters {
    cbui::TeamParameters {
        display_name: team.display_name.clone(),
        player_prefix: team.prefix_component(),
        player_suffix: team.suffix_component(),
        nametag_visibility: team.nametag_visibility,
        collision_rule: team.collision_rule,
        color: team.color_id(),
        options: cbui::TeamOptions {
            friendly_fire: team.friendly_fire,
            see_friendly_invisibles: team.see_friendly_invisibles,
        },
    }
}

/// `ServerScoreboard.onTeamAdded`.
pub fn team_added(players: &mut PlayerSet, name: &str) {
    let Some(team) = players.scoreboard.team(name) else {
        return;
    };
    let packet = cbui::SetPlayerTeam::Add {
        name: name.to_string(),
        parameters: team_parameters(team),
        players: players.scoreboard.team_members(name),
    };
    broadcast(players, cbui::SetPlayerTeam::ID, &packet);
}

/// `ServerScoreboard.onTeamChanged`.
pub fn team_changed(players: &mut PlayerSet, name: &str) {
    let Some(team) = players.scoreboard.team(name) else {
        return;
    };
    let packet = cbui::SetPlayerTeam::Change {
        name: name.to_string(),
        parameters: team_parameters(team),
    };
    broadcast(players, cbui::SetPlayerTeam::ID, &packet);
}

/// `ServerScoreboard.onTeamRemoved`.
pub fn team_removed(players: &mut PlayerSet, name: &str) {
    broadcast(
        players,
        cbui::SetPlayerTeam::ID,
        &cbui::SetPlayerTeam::Remove {
            name: name.to_string(),
        },
    );
}

/// `ServerScoreboard.addPlayerToTeam`.
pub fn team_player_joined(players: &mut PlayerSet, team: &str, entry: &str) {
    let packet = cbui::SetPlayerTeam::Join {
        name: team.to_string(),
        players: vec![entry.to_string()],
    };
    broadcast(players, cbui::SetPlayerTeam::ID, &packet);
    queue_waypoint_remake(players, entry);
}

/// `ServerScoreboard.removePlayerFromTeam`.
pub fn team_player_left(players: &mut PlayerSet, team: &str, entry: &str) {
    let packet = cbui::SetPlayerTeam::Leave {
        name: team.to_string(),
        players: vec![entry.to_string()],
    };
    broadcast(players, cbui::SetPlayerTeam::ID, &packet);
    queue_waypoint_remake(players, entry);
}

/// `ServerScoreboard.updatePlayerWaypoint` for an online player.
fn queue_waypoint_remake(players: &mut PlayerSet, entry: &str) {
    if let Some(p) = players.players.values_mut().find(|p| p.identity.name == entry) {
        p.waypoint_remake = true;
    }
}

/// `Entity.load`'s `Team` read.
pub fn join_loaded_entity(players: &mut PlayerSet, entry: &str, team: &str) {
    if players.scoreboard.team(team).is_none() {
        tracing::warn!(
            "Unable to add entity to team \"{team}\" (that team probably doesn't exist)"
        );
        return;
    }
    if let Some(old) = players.scoreboard.remove_member(entry) {
        team_player_left(players, &old, entry);
    }
    players.scoreboard.add_member(entry, team);
    team_player_joined(players, team, entry);
}

/// Join replay (`PlayerList.placeNewPlayer`).
pub fn send_join_state(players: &mut PlayerSet, eid: i32) {
    players.scoreboard.recorded.remove(&eid);
    let teams: Vec<cbui::SetPlayerTeam> = players
        .scoreboard
        .team_names()
        .into_iter()
        .filter_map(|name| {
            let team = players.scoreboard.team(&name)?;
            Some(cbui::SetPlayerTeam::Add {
                name: name.clone(),
                parameters: team_parameters(team),
                players: players.scoreboard.team_members(&name),
            })
        })
        .collect();
    let Some(p) = players.players.get(&eid) else {
        return;
    };
    let conn = p.conn.clone();
    for packet in &teams {
        conn.send(cbui::SetPlayerTeam::ID, packet);
    }
    let mut sent: Vec<&str> = Vec::new();
    for slot in 0..19 {
        let Some(name) = players.scoreboard.display_slot(slot) else {
            continue;
        };
        if sent.contains(&name) {
            continue;
        }
        sent.push(name);
        let Some(objective) = players.scoreboard.objective(name) else {
            continue;
        };
        conn.send(
            cbui::SetObjective::ID,
            &objective_packet(objective, cbui::SetObjective::METHOD_ADD),
        );
        for s in 0..19 {
            if players.scoreboard.display_slot(s) == Some(name) {
                conn.send(
                    cbui::SetDisplayObjective::ID,
                    &display_packet(s, Some(name)),
                );
            }
        }
        for (holder, score) in players.scoreboard.objective_scores(name) {
            conn.send(cbui::SetScore::ID, &score_packet(holder, name, score));
        }
    }
}

/// What `ServerPlayer` last recorded for the read-only criteria.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recorded {
    health: f32,
    food: i32,
    air: i32,
    xp: i32,
    level: i32,
    armor: i32,
}

/// `ServerPlayer.doTick`: update read-only objectives for online players.
pub fn tick_player_criteria(players: &mut PlayerSet) {
    if !players
        .scoreboard
        .objectives
        .iter()
        .any(|o| o.criteria.is_sampled())
    {
        return;
    }
    let mut eids = std::mem::take(&mut players.player_ids_scratch);
    eids.clear();
    eids.extend(players.players.keys().copied());
    for &eid in &eids {
        let Some(p) = players.players.get_mut(&eid) else {
            continue;
        };
        let armor = p
            .attributes
            .value_of_now(&mc_rules::attributes::ARMOR)
            .floor() as i32;
        let now = Recorded {
            health: p.health + p.absorption,
            food: p.food,
            air: p.air_supply,
            xp: p.xp_total,
            level: p.xp_level,
            armor,
        };
        let prev = players.scoreboard.recorded.insert(eid, now);
        let mut writes = [(Criteria::Health, 0i32); 6];
        let mut write_len = 0usize;
        if prev.map_or(true, |r| r.health != now.health) {
            writes[write_len] = (Criteria::Health, now.health.ceil() as i32);
            write_len += 1;
        }
        if prev.map_or(true, |r| r.food != now.food) {
            writes[write_len] = (Criteria::Food, now.food);
            write_len += 1;
        }
        if prev.map_or(true, |r| r.air != now.air) {
            writes[write_len] = (Criteria::Air, now.air);
            write_len += 1;
        }
        if prev.map_or(true, |r| r.xp != now.xp) {
            writes[write_len] = (Criteria::Experience, now.xp);
            write_len += 1;
        }
        if prev.map_or(true, |r| r.armor != now.armor) {
            writes[write_len] = (Criteria::Armor, now.armor);
            write_len += 1;
        }
        if prev.map_or(true, |r| r.level != now.level) {
            writes[write_len] = (Criteria::Level, now.level);
            write_len += 1;
        }
        if write_len == 0 {
            continue;
        }
        let name = players
            .players
            .get(&eid)
            .map(|p| p.identity.name.clone())
            .unwrap_or_default();
        for &(criteria, value) in &writes[..write_len] {
            for_each_criteria(players, criteria, &name, |s| s.value = value);
        }
    }
    players.player_ids_scratch = eids;
}

/// `ServerPlayer.die` → `forAllObjectives(DEATH_COUNT, this, increment)`.
pub fn player_died(players: &mut PlayerSet, name: &str) {
    for_each_criteria(players, Criteria::DeathCount, name, |s| {
        s.value = s.value.wrapping_add(1)
    });
}

/// `ServerPlayer.awardKillScore` for a player killer.
pub fn award_kill(players: &mut PlayerSet, killer: i32, victim: i32) {
    if killer == victim {
        return;
    }
    let Some(killer_name) = players.players.get(&killer).map(|p| p.identity.name.clone()) else {
        return;
    };
    let victim_name = players.players.get(&victim).map(|p| p.identity.name.clone());
    for_each_criteria(players, Criteria::TotalKillCount, &killer_name, |s| {
        s.value = s.value.wrapping_add(1)
    });
    if victim_name.is_some() {
        for_each_criteria(players, Criteria::PlayerKillCount, &killer_name, |s| {
            s.value = s.value.wrapping_add(1)
        });
    }
    if let Some(color) = victim_name.as_deref().and_then(|v| team_color(players, v)) {
        for_each_criteria(players, Criteria::TeamKill(color), &killer_name, |s| {
            s.value = s.value.wrapping_add(1)
        });
    }
    if let (Some(victim_name), Some(color)) =
        (victim_name.as_deref(), team_color(players, &killer_name))
    {
        for_each_criteria(players, Criteria::KilledByTeam(color), victim_name, |s| {
            s.value = s.value.wrapping_add(1)
        });
    }
}

/// `PlayerTeam.getColor()` of a holder's team as a `TeamColor` index.
fn team_color(players: &PlayerSet, holder: &str) -> Option<u8> {
    let (_, team) = players.scoreboard.team_of(holder)?;
    team.color?.to_digit(16).map(|d| d as u8)
}

// ---------------------------------------------------------------------------
// data/scoreboard.dat (`ScoreboardSaveData.Packed`, `SavedDataStorage`)
// ---------------------------------------------------------------------------

const SCOREBOARD_FILE: &str = "data/minecraft/scoreboard.dat";

/// `ScoreboardSaveData.TYPE`: writes the model when it changed since the last save.
pub fn save_to(board: &mut Scoreboard, world_dir: &std::path::Path) {
    if !board.dirty {
        return;
    }
    let path = world_dir.join(SCOREBOARD_FILE);
    let mut root = Compound::new();
    root.insert("data", Tag::Compound(to_nbt(board)));
    root.put_int("DataVersion", mc_world::DATA_VERSION);
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!("scoreboard: encode failed: {e}");
            return;
        }
    };
    beichen_world::fswriter::write_atomic(path, bytes, "scoreboard");
    board.dirty = false;
}

/// Reads `<world>/data/scoreboard.dat` into a fresh board. A missing or unreadable file is an
/// empty board, as `SavedDataStorage.computeIfAbsent` gives the default.
pub fn read(world_dir: &std::path::Path) -> Scoreboard {
    let mut board = Scoreboard::default();
    // The namespaced path first (vanilla's). The plain `data/scoreboard.dat`
    // fallback reads a file this port wrote before the namespace was fixed, so
    // an existing world does not lose its board on the upgrade.
    let bytes = std::fs::read(world_dir.join(SCOREBOARD_FILE))
        .ok()
        .or_else(|| std::fs::read(world_dir.join("data/scoreboard.dat")).ok());
    if let Some((_, root)) = bytes.and_then(|b| mc_nbt::read_gzip_named(&b).ok()) {
        if let Some(data) = root.get_compound("data") {
            from_nbt(data, &mut board);
        }
    }
    // `SavedDataStorage.computeIfAbsent` -> `set(type, data)` marks the
    // instance dirty (`SavedDataStorage`), so vanilla writes
    // `scoreboard.dat` on the first save even for an untouched board. Without
    // this the file was absent from every world that never used `/scoreboard`.
    board.dirty = true;
    board
}

fn to_nbt(board: &Scoreboard) -> Compound {
    let mut root = Compound::new();
    let objectives: Vec<Tag> = board
        .objectives
        .iter()
        .map(|o| {
            let mut c = Compound::new();
            c.put_str("Name", o.name.clone());
            if o.criteria != Criteria::Dummy {
                c.put_str("CriteriaName", o.criteria.name());
            }
            c.insert("DisplayName", o.display_name.to_nbt());
            if o.render_type != RenderType::Integer {
                c.put_str("RenderType", o.render_type.id());
            }
            if o.display_auto_update {
                c.put_bool("display_auto_update", true);
            }
            if let Some(f) = &o.number_format {
                c.insert("format", number_format_to_nbt(f));
            }
            Tag::Compound(c)
        })
        .collect();
    // `Packed.CODEC` (`ScoreboardSaveData`) makes all four
    // `optionalFieldOf(.., List.of())` / `Map.of()`: an EMPTY collection is the
    // default and vanilla omits the key, so an untouched board writes `{}` and
    // not three empty lists.
    if !objectives.is_empty() {
        root.put_list("Objectives", mc_nbt::List::from_vec(objectives));
    }
    let mut scores = Vec::new();
    for (holder, entries) in &board.scores {
        for (objective, score) in entries {
            let mut c = Compound::new();
            c.put_str("Name", holder.clone());
            c.put_str("Objective", objective.clone());
            c.put_int("Score", score.value);
            c.put_bool("Locked", score.locked);
            if let Some(d) = &score.display {
                c.insert("display", d.to_nbt());
            }
            if let Some(f) = &score.number_format {
                c.insert("format", number_format_to_nbt(f));
            }
            scores.push(Tag::Compound(c));
        }
    }
    if !scores.is_empty() {
        root.put_list("PlayerScores", mc_nbt::List::from_vec(scores));
    }
    let mut slots = Compound::new();
    for (slot, name) in board.display.iter().enumerate() {
        if let Some(name) = name {
            slots.put_str(DISPLAY_SLOT_NAMES[slot], name.clone());
        }
    }
    if !slots.is_empty() {
        root.insert("DisplaySlots", Tag::Compound(slots));
    }
    // `ScoreboardSaveData.Packed.teams` (`ScoreboardSaveData`): `PlayerTeam.Packed`
    // per team. The per-session teams a mode mirrors through `TeamOp` keep their old behaviour
    // (`persisted == false`): they are rebuilt by the mode on the next boot.
    let teams: Vec<Tag> = board
        .team_names()
        .into_iter()
        .filter_map(|name| {
            board
                .teams
                .get(&name)
                .filter(|t| t.persisted)
                .map(|t| (name, t))
        })
        .map(|(name, t)| Tag::Compound(team_to_nbt(board, &name, t)))
        .collect();
    if !teams.is_empty() {
        root.put_list("Teams", mc_nbt::List::from_vec(teams));
    }
    root
}

/// `PlayerTeam.Packed.CODEC` (`PlayerTeam`): the fields and their optional-field
/// defaults. `Players` is the membership (`PlayerTeam`), the one place vanilla stores it.
fn team_to_nbt(board: &Scoreboard, name: &str, t: &ScoreTeam) -> Compound {
    let mut c = Compound::new();
    c.put_str("Name", name.to_string());
    c.insert("DisplayName", t.display_name.to_nbt());
    if let Some(color) = t.color {
        if let Some(idx) = color.to_digit(16) {
            c.put_str("TeamColor", TEAM_COLOR_NAMES[idx as usize].to_string());
        }
    }
    if !t.friendly_fire {
        c.put_bool("AllowFriendlyFire", false);
    }
    if !t.see_friendly_invisibles {
        c.put_bool("SeeFriendlyInvisibles", false);
    }
    if t.prefix_text.is_some() || !t.prefix.is_empty() {
        c.insert("MemberNamePrefix", t.prefix_component().to_nbt());
    }
    if t.suffix_text.is_some() || !t.suffix.is_empty() {
        c.insert("MemberNameSuffix", t.suffix_component().to_nbt());
    }
    if t.nametag_visibility != cbui::TeamVisibility::Always {
        c.put_str("NameTagVisibility", visibility_name(t.nametag_visibility));
    }
    if t.death_message_visibility != cbui::TeamVisibility::Always {
        c.put_str("DeathMessageVisibility", visibility_name(t.death_message_visibility));
    }
    if t.collision_rule != cbui::TeamCollisionRule::Always {
        c.put_str("CollisionRule", collision_name(t.collision_rule));
    }
    let players: Vec<Tag> = board
        .team_members(name)
        .into_iter()
        .map(Tag::String)
        .collect();
    c.put_list("Players", mc_nbt::List::from_vec(players));
    c
}

/// `Team.Visibility.getSerializedName` (`Team`).
pub fn visibility_name(v: cbui::TeamVisibility) -> &'static str {
    match v {
        cbui::TeamVisibility::Always => "always",
        cbui::TeamVisibility::Never => "never",
        cbui::TeamVisibility::HideForOtherTeams => "hideForOtherTeams",
        cbui::TeamVisibility::HideForOwnTeam => "hideForOwnTeam",
    }
}

/// `Team.CollisionRule.getSerializedName` (`Team`).
pub fn collision_name(r: cbui::TeamCollisionRule) -> &'static str {
    match r {
        cbui::TeamCollisionRule::Always => "always",
        cbui::TeamCollisionRule::Never => "never",
        cbui::TeamCollisionRule::PushOtherTeams => "pushOtherTeams",
        cbui::TeamCollisionRule::PushOwnTeam => "pushOwnTeam",
    }
}

fn from_nbt(data: &Compound, board: &mut Scoreboard) {
    if let Some(list) = data.get_list("Objectives") {
        for tag in list.iter() {
            let Some(c) = tag.as_compound() else { continue };
            let (Some(name), Some(criteria)) = (
                c.get_str("Name"),
                Criteria::by_name(c.get_str("CriteriaName").unwrap_or("dummy")),
            ) else {
                continue;
            };
            let display_name = c
                .get("DisplayName")
                .and_then(|t| Text::from_nbt(t).ok())
                .unwrap_or_else(|| Text::literal(name));
            board.objectives.push(Objective {
                name: name.to_string(),
                criteria,
                display_name,
                render_type: c
                    .get_str("RenderType")
                    .and_then(RenderType::by_id)
                    .unwrap_or_default(),
                display_auto_update: c.get_bool("display_auto_update").unwrap_or(false),
                number_format: c.get("format").and_then(number_format_from_nbt),
            });
        }
    }
    if let Some(list) = data.get_list("PlayerScores") {
        for tag in list.iter() {
            let Some(c) = tag.as_compound() else { continue };
            let (Some(holder), Some(objective)) = (c.get_str("Name"), c.get_str("Objective"))
            else {
                continue;
            };
            let score = Score {
                value: c.get_int("Score").unwrap_or(0),
                locked: c.get_bool("Locked").unwrap_or(false),
                display: c.get("display").and_then(|t| Text::from_nbt(t).ok()),
                number_format: c.get("format").and_then(number_format_from_nbt),
            };
            let entries = board.scores.entry(holder.to_string()).or_default();
            entries.push((objective.to_string(), score));
        }
    }
    if let Some(slots) = data.get_compound("DisplaySlots") {
        for (slot, name) in DISPLAY_SLOT_NAMES.iter().enumerate() {
            if let Some(objective) = slots.get_str(name) {
                if board.objective(objective).is_some() {
                    board.display[slot] = Some(objective.to_string());
                }
            }
        }
    }
    // `Scoreboard.loadPlayerTeam` (`Scoreboard`) per saved team; the `Players`
    // list is the membership and is applied last, as vanilla does.
    if let Some(list) = data.get_list("Teams") {
        let mut memberships: Vec<(String, String)> = Vec::new();
        for tag in list.iter() {
            let Some(c) = tag.as_compound() else { continue };
            let Some(name) = c.get_str("Name") else {
                continue;
            };
            let mut team = ScoreTeam::new(name);
            team.persisted = true;
            if let Some(t) = c.get("DisplayName").and_then(|t| Text::from_nbt(t).ok()) {
                team.display_name = t;
            }
            if let Some(color) = c.get_str("TeamColor") {
                if let Some(i) = TEAM_COLOR_NAMES.iter().position(|c| *c == color) {
                    team.color = char::from_digit(i as u32, 16);
                }
            }
            team.friendly_fire = c.get_bool("AllowFriendlyFire").unwrap_or(true);
            team.see_friendly_invisibles = c.get_bool("SeeFriendlyInvisibles").unwrap_or(true);
            if let Some(prefix) = c
                .get("MemberNamePrefix")
                .and_then(|t| Text::from_nbt(t).ok())
            {
                team.prefix = prefix.to_plain();
                team.prefix_text = Some(prefix);
            }
            if let Some(suffix) = c.get("MemberNameSuffix") {
                if let Ok(suffix) = Text::from_nbt(suffix) {
                    team.suffix = suffix.to_plain();
                    team.suffix_text = Some(suffix);
                }
            }
            team.nametag_visibility = c
                .get_str("NameTagVisibility")
                .and_then(visibility_from_name)
                .unwrap_or(cbui::TeamVisibility::Always);
            team.death_message_visibility = c
                .get_str("DeathMessageVisibility")
                .and_then(visibility_from_name)
                .unwrap_or(cbui::TeamVisibility::Always);
            team.collision_rule = c
                .get_str("CollisionRule")
                .and_then(collision_from_name)
                .unwrap_or(cbui::TeamCollisionRule::Always);
            for player in c
                .get_list("Players")
                .map(|l| l.iter().collect::<Vec<_>>())
                .unwrap_or_default()
            {
                if let Tag::String(player) = player {
                    memberships.push((player.clone(), name.to_string()));
                }
            }
            board.teams.insert(name.to_string(), team);
            board.team_order.push(name.to_string());
        }
        for (player, team) in memberships {
            board.entries.insert(player, team);
        }
    }
}

/// `Team.Visibility.CODEC` (`Team`).
fn visibility_from_name(name: &str) -> Option<cbui::TeamVisibility> {
    Some(match name {
        "always" => cbui::TeamVisibility::Always,
        "never" => cbui::TeamVisibility::Never,
        "hideForOtherTeams" => cbui::TeamVisibility::HideForOtherTeams,
        "hideForOwnTeam" => cbui::TeamVisibility::HideForOwnTeam,
        _ => return None,
    })
}

/// `Team.CollisionRule.CODEC` (`Team`).
fn collision_from_name(name: &str) -> Option<cbui::TeamCollisionRule> {
    Some(match name {
        "always" => cbui::TeamCollisionRule::Always,
        "never" => cbui::TeamCollisionRule::Never,
        "pushOtherTeams" => cbui::TeamCollisionRule::PushOtherTeams,
        "pushOwnTeam" => cbui::TeamCollisionRule::PushOwnTeam,
        _ => return None,
    })
}

/// `NumberFormatTypes.CODEC`: `{type: "minecraft:blank"|"minecraft:styled"|"minecraft:fixed", …}`.
fn number_format_to_nbt(format: &cbui::NumberFormat) -> Tag {
    let mut c = Compound::new();
    match format {
        cbui::NumberFormat::Blank => c.put_str("type", "minecraft:blank"),
        cbui::NumberFormat::Fixed(text) => {
            c.put_str("type", "minecraft:fixed");
            c.insert("content", text.to_nbt());
        }
        cbui::NumberFormat::Styled(style) => {
            c.put_str("type", "minecraft:styled");
            // `StyledFormat` flattens its `Style` into the compound.
            let styled = Text {
                style: style.clone(),
                ..Text::default()
            }
            .to_nbt();
            if let Tag::Compound(fields) = styled {
                for (k, v) in fields.iter() {
                    c.insert(k, v.clone());
                }
            }
        }
    }
    Tag::Compound(c)
}

fn number_format_from_nbt(tag: &Tag) -> Option<cbui::NumberFormat> {
    let c = tag.as_compound()?;
    Some(match c.get_str("type")? {
        "minecraft:blank" => cbui::NumberFormat::Blank,
        "minecraft:fixed" => cbui::NumberFormat::Fixed(Text::from_nbt(c.get("content")?).ok()?),
        "minecraft:styled" => {
            let mut fields = c.clone();
            fields.remove("type");
            let text = Text::from_nbt(&Tag::Compound(fields)).ok()?;
            cbui::NumberFormat::Styled(text.style)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn upsert(name: &str, prefix: &str, color: &'static str) -> TeamOp {
        TeamOp::Upsert {
            name: name.into(),
            prefix: prefix.into(),
            color: Cow::Borrowed(color),
            friendly_fire: false,
            nametag: Default::default(),
        }
    }

    #[test]
    fn member_resolves_to_team_prefix_and_colour_code() {
        let mut sb = Scoreboard::default();
        sb.apply(&upsert("red", "§c[R] ", "red"));
        sb.apply(&TeamOp::AddMember {
            team: "red".into(),
            entry: "Alice".into(),
        });
        let (name, team) = sb.team_of("Alice").expect("on a team");
        assert_eq!(name, "red");
        assert_eq!(team.prefix, "§c[R] ");
        assert_eq!(team.color, Some('c'));
        assert!(sb.team_of("Bob").is_none());
    }

    #[test]
    fn an_entry_is_on_one_team_and_leave_only_applies_on_its_team() {
        let mut sb = Scoreboard::default();
        sb.apply(&upsert("red", "", "red"));
        sb.apply(&upsert("blue", "", "blue"));
        sb.apply(&TeamOp::AddMember {
            team: "red".into(),
            entry: "Alice".into(),
        });
        sb.apply(&TeamOp::AddMember {
            team: "blue".into(),
            entry: "Alice".into(),
        });
        assert_eq!(sb.team_of("Alice").map(|(n, _)| n), Some("blue"));
        sb.apply(&TeamOp::RemoveMember {
            team: "red".into(),
            entry: "Alice".into(),
        });
        assert_eq!(
            sb.team_of("Alice").map(|(n, _)| n),
            Some("blue"),
            "stale leave ignored"
        );
        sb.apply(&TeamOp::RemoveMember {
            team: "blue".into(),
            entry: "Alice".into(),
        });
        assert!(sb.team_of("Alice").is_none());
    }

    #[test]
    fn clear_drops_the_team_and_its_members() {
        let mut sb = Scoreboard::default();
        sb.apply(&upsert("gold", "§6[G] ", "gold"));
        sb.apply(&TeamOp::AddMember {
            team: "gold".into(),
            entry: "Carol".into(),
        });
        sb.apply(&TeamOp::Clear {
            name: "gold".into(),
        });
        assert!(sb.team_of("Carol").is_none());
    }

    #[test]
    fn unknown_colour_names_fall_back_to_white() {
        assert_eq!(colour_code("#37cfec"), 'f');
        assert_eq!(colour_code("dark_gray"), '8');
        assert_eq!(team_color_id("Aqua"), 11);
    }

    #[test]
    fn criteria_names_round_trip_and_read_only_set_matches_vanilla() {
        for name in [
            "dummy",
            "trigger",
            "deathCount",
            "playerKillCount",
            "totalKillCount",
            "health",
            "food",
            "air",
            "armor",
            "xp",
            "level",
            "teamkill.dark_red",
            "killedByTeam.white",
        ] {
            let c = Criteria::by_name(name).unwrap_or_else(|| panic!("{name}"));
            assert_eq!(c.name(), name);
        }
        assert!(Criteria::by_name("teamkill.nope").is_none());
        assert!(Criteria::by_name("minecraft:dummy").is_none());
        let read_only: Vec<&str> = [
            "dummy", "trigger", "health", "food", "air", "armor", "xp", "level",
        ]
        .into_iter()
        .filter(|n| Criteria::by_name(n).is_some_and(Criteria::is_read_only))
        .collect();
        assert_eq!(read_only, ["health", "food", "air", "armor", "xp", "level"]);
        assert_eq!(Criteria::Health.default_render_type(), RenderType::Hearts);
        assert_eq!(Criteria::Food.default_render_type(), RenderType::Integer);
    }

    /// `ObjectiveCriteria.byName`'s stat fallback (`ObjectiveCriteria`):
    /// `minecraft.killed:minecraft.zombie` is a valid criterion, names round
    /// trip exactly, an unknown stat type or an over-long entry is refused, and
    /// a stat criterion is writable but never sampled.
    #[test]
    fn stat_criteria_names_parse_like_vanilla_and_are_never_sampled() {
        for name in [
            "minecraft.killed:minecraft.zombie",
            "minecraft.killed_by:minecraft.creeper",
            "minecraft.mined:minecraft.stone",
            "minecraft.crafted:minecraft.crafting_table",
            "minecraft.used:minecraft.bow",
            "minecraft.broken:minecraft.diamond_pickaxe",
            "minecraft.picked_up:minecraft.rotten_flesh",
            "minecraft.dropped:minecraft.dirt",
            "minecraft.custom:minecraft.play_time",
        ] {
            let c = Criteria::by_name(name).unwrap_or_else(|| panic!("{name} must parse"));
            assert_eq!(c.name(), name, "the criterion name round-trips");
            assert!(!c.is_read_only(), "a stat criterion is writable like dummy");
            assert!(
                !c.is_sampled(),
                "awards add deltas; it is not sampled from player state"
            );
        }
        let kills = Criteria::by_name("minecraft.killed:minecraft.zombie").expect("kills");
        assert_eq!(
            kills,
            Criteria::Stat(
                StatCategory::KILLED,
                StatEntryName::new("minecraft:zombie").unwrap()
            )
        );
        // A stat type the registry does not have is refused, like vanilla's
        // `getOptional` miss.
        assert!(Criteria::by_name("minecraft.nope:minecraft.zombie").is_none());
        // So is a name with no colon at all once it is not a registered one.
        assert!(Criteria::by_name("nope").is_none());
        // `minecraft:dummy` is not a stat type either.
        assert!(Criteria::by_name("minecraft:dummy").is_none());
        // The criterion is `Copy`, so it can live in the objective list.
        let copied = kills;
        assert_eq!(copied, kills);
    }

    #[test]
    fn new_score_is_locked_and_removing_a_score_keeps_the_holder_until_reset() {
        let mut sb = Scoreboard::default();
        sb.insert_objective(Objective {
            name: "kills".into(),
            criteria: Criteria::Dummy,
            display_name: Text::literal("kills"),
            render_type: RenderType::Integer,
            display_auto_update: false,
            number_format: None,
        });
        let (score, created) = sb.score_or_create("Alice", "kills");
        assert!(created && score.locked && score.value == 0);
        score.value = 3;
        assert_eq!(sb.score("Alice", "kills").map(|s| s.value), Some(3));
        assert_eq!(
            sb.drop_score("Alice", "kills"),
            (true, true),
            "last score removes the holder"
        );
        assert!(sb.tracked_holders().is_empty());
    }

    #[test]
    fn vanilla_omitted_dummy_criterion_retains_its_sidebar() {
        let mut data = Compound::default();
        let mut objective = Compound::default();
        objective.put_str("Name", "points");
        objective.put_str("DisplayName", "Points");
        data.put_list("Objectives", mc_nbt::List::from_vec(vec![Tag::Compound(objective)]));
        let mut slots = Compound::default();
        slots.put_str("sidebar", "points");
        data.insert("DisplaySlots", Tag::Compound(slots));
        let mut board = Scoreboard::default();
        from_nbt(&data, &mut board);
        assert_eq!(board.display_slot(1), Some("points"));
        assert!(matches!(board.objective("points").unwrap().criteria, Criteria::Dummy));
    }

    #[test]
    fn save_round_trips_objectives_scores_and_slots() {
        let mut sb = Scoreboard::default();
        sb.insert_objective(Objective {
            name: "hp".into(),
            criteria: Criteria::Health,
            display_name: Text::literal("Hearts"),
            render_type: RenderType::Hearts,
            display_auto_update: true,
            number_format: Some(cbui::NumberFormat::Blank),
        });
        {
            let (s, _) = sb.score_or_create("Bob", "hp");
            s.value = 7;
            s.locked = false;
        }
        sb.set_slot(1, Some("hp".into()));
        let nbt = to_nbt(&sb);
        let mut back = Scoreboard::default();
        from_nbt(&nbt, &mut back);
        assert_eq!(
            back.objective("hp").map(|o| o.render_type),
            Some(RenderType::Hearts)
        );
        assert_eq!(
            back.score("Bob", "hp").map(|s| (s.value, s.locked)),
            Some((7, false))
        );
        assert_eq!(back.display_slot(1), Some("hp"));
        assert_eq!(
            back.objective("hp").and_then(|o| o.number_format.clone()),
            Some(cbui::NumberFormat::Blank)
        );
    }

    /// `Scoreboard.loadPlayerTeam` (`Scoreboard`): every `PlayerTeam.Packed` field
    /// round-trips, and the `Players` list restores the membership.
    #[test]
    fn save_round_trips_teams_and_their_members() {
        let mut sb = Scoreboard::default();
        assert!(sb.add_team("red", true));
        assert!(!sb.add_team("red", true), "a second add is refused");
        {
            let t = sb.team_mut("red").unwrap();
            t.display_name = Text::literal("Red Team");
            t.prefix = "[R] ".into();
            t.prefix_text = Some(Text::literal("[R] "));
            t.suffix = " +".into();
            t.suffix_text = Some(Text::literal(" +").italic());
            t.color = Some('c');
            t.friendly_fire = false;
            t.see_friendly_invisibles = false;
            t.nametag_visibility = cbui::TeamVisibility::HideForOtherTeams;
            t.death_message_visibility = cbui::TeamVisibility::Never;
            t.collision_rule = cbui::TeamCollisionRule::PushOtherTeams;
        }
        assert!(sb.add_member("Alice", "red"));
        // A per-session team (a mode's `TeamOp`) is not saved.
        sb.apply(&upsert("gold", "§6[G] ", "gold"));
        assert!(!sb.team("gold").unwrap().persisted);

        let nbt = to_nbt(&sb);
        let mut back = Scoreboard::default();
        from_nbt(&nbt, &mut back);
        let t = back.team("red").expect("team back");
        assert_eq!(t.display_name.to_plain(), "Red Team");
        assert_eq!(t.prefix, "[R] ");
        assert_eq!(t.suffix, " +");
        assert_eq!(t.suffix_component(), Text::literal(" +").italic());
        assert_eq!(t.color, Some('c'));
        assert!(!t.friendly_fire);
        assert!(!t.see_friendly_invisibles);
        assert_eq!(
            t.nametag_visibility,
            cbui::TeamVisibility::HideForOtherTeams
        );
        assert_eq!(t.death_message_visibility, cbui::TeamVisibility::Never);
        assert_eq!(t.collision_rule, cbui::TeamCollisionRule::PushOtherTeams);
        assert_eq!(back.team_of("Alice").map(|(n, _)| n), Some("red"));
        assert!(
            back.team("gold").is_none(),
            "per-session teams stay out of the file"
        );
    }

    /// `new PlayerTeam` defaults (`PlayerTeam`): friendly fire and friendly
    /// invisibility on, no colour, every visibility/rule `always`.
    #[test]
    fn new_team_matches_player_team_defaults() {
        let t = ScoreTeam::new("blue");
        assert_eq!(t.display_name.to_plain(), "blue");
        assert_eq!(t.color, None);
        assert!(t.friendly_fire);
        assert!(t.see_friendly_invisibles);
        assert_eq!(t.nametag_visibility, cbui::TeamVisibility::Always);
        assert_eq!(t.death_message_visibility, cbui::TeamVisibility::Always);
        assert_eq!(t.collision_rule, cbui::TeamCollisionRule::Always);
        assert_eq!(t.formatted_display_name().to_plain(), "[blue]");
        assert_eq!(t.color_id(), None);
    }
}

#[cfg(test)]
mod nametag_tests {
    use super::*;
    use beichen_plugin_types::host::NametagVisibility;
    use std::borrow::Cow;

    /// `PlayerTeam.setNameTagVisibility` — `TeamMananger.nameTagVisibility`
    /// (2.3.96-B) decides the rule per sync; the scoreboard
    /// carries it into the team, and an `AddMember` must not reset it.
    #[test]
    fn upsert_carries_the_nametag_visibility() {
        let mut sb = Scoreboard::default();
        for (name, rule) in [
            ("hidden", NametagVisibility::Never),
            ("anon", NametagVisibility::ForOtherTeams),
            ("plain", NametagVisibility::Always),
        ] {
            sb.apply(&TeamOp::Upsert {
                name: name.into(),
                prefix: String::new(),
                color: Cow::Borrowed("white"),
                friendly_fire: false,
                nametag: rule,
            });
        }
        sb.apply(&TeamOp::AddMember {
            team: "hidden".into(),
            entry: "Alice".into(),
        });
        let (_, team) = sb.team_of("Alice").expect("on a team");
        assert_eq!(team.nametag_visibility, cbui::TeamVisibility::Never);
        assert_eq!(
            sb.teams["anon"].nametag_visibility,
            cbui::TeamVisibility::HideForOtherTeams
        );
        assert_eq!(
            sb.teams["plain"].nametag_visibility,
            cbui::TeamVisibility::Always
        );
        // A re-sync to ALWAYS flips it back (Teams Reveal's reveal pass).
        sb.apply(&TeamOp::Upsert {
            name: "hidden".into(),
            prefix: String::new(),
            color: Cow::Borrowed("white"),
            friendly_fire: false,
            nametag: NametagVisibility::Always,
        });
        assert_eq!(
            sb.teams["hidden"].nametag_visibility,
            cbui::TeamVisibility::Always
        );
    }
}
