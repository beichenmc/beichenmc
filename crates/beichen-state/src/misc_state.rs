//! Pure gameplay state structs owned by `WorldSet`, `Level`, and `PlayerSet`
//! whose simulation/tick logic stays in `beichen-server::gameplay`.

use std::collections::BTreeMap;
use std::sync::Arc;

use mc_data::math::{BlockPos, Vec3};
use mc_protocol::packets::play_clientbound_ui as up;
use mc_protocol::text::Text;
use mc_random::GameRng;
use rustc_hash::FxHashSet;
use uuid::Uuid;

use crate::boss_bar::BossBar;
use crate::level::LevelId;

// ---------------------------------------------------------------------------
// ContainerOpenerState (`gameplay::containers`)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ContainerOpenerState {
    pub max_interaction_range: f64,
    pub openers: Vec<i32>,
    pub viewers: Option<Arc<[i32]>>,
    pub members: Option<FxHashSet<i32>>,
    pub silent: bool,
}

// ---------------------------------------------------------------------------
// Custom spawners (`gameplay::spawning`)
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct CatSpawner {
    pub next_tick: i32,
}

impl CatSpawner {
    pub fn new() -> Self {
        Self { next_tick: 0 }
    }
}

#[derive(Default)]
pub struct VillageSiege {
    pub has_setup_siege: bool,
    pub siege_state: u8,
    pub zombies_to_spawn: i32,
    pub next_spawn_time: i32,
    pub spawn_x: i32,
    pub spawn_y: i32,
    pub spawn_z: i32,
}

impl VillageSiege {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Default)]
pub struct PhantomSpawner {
    pub next_tick: i32,
}

impl PhantomSpawner {
    pub fn new() -> Self {
        Self { next_tick: 0 }
    }
}

#[derive(Default)]
pub struct PatrolSpawner {
    pub next_tick: i32,
}

impl PatrolSpawner {
    pub fn new() -> Self {
        Self { next_tick: 0 }
    }
}

// ---------------------------------------------------------------------------
// SleepStatus (`gameplay::sleep`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepStatus {
    pub active_players: i32,
    pub sleeping_players: i32,
}

impl SleepStatus {
    pub fn are_enough_sleeping(&self, percentage: i32) -> bool {
        self.sleeping_players >= self.sleepers_needed(percentage)
    }

    pub fn sleepers_needed(&self, percentage: i32) -> i32 {
        let exact = (self.active_players * percentage) as f32 / 100.0;
        (exact.ceil() as i32).max(1)
    }

    pub fn amount_sleeping(&self) -> i32 {
        self.sleeping_players
    }

    pub fn remove_all_sleepers(&mut self) {
        self.sleeping_players = 0;
    }

    pub fn update(&mut self, active: i32, sleeping: i32) -> bool {
        let (old_active, old_sleeping) = (self.active_players, self.sleeping_players);
        self.active_players = active;
        self.sleeping_players = sleeping;
        (old_sleeping > 0 || sleeping > 0) && (old_active != active || old_sleeping != sleeping)
    }
}

// ---------------------------------------------------------------------------
// TraderSpawner (`gameplay::wandering_trader`)
// ---------------------------------------------------------------------------

pub const DEFAULT_TRADER_SPAWN_DELAY: i32 = 24000;
pub const MIN_TRADER_SPAWN_CHANCE: i32 = 25;

#[derive(Clone, Copy, Debug)]
pub struct TraderSpawner {
    pub delay: i32,
    pub spawn_chance: i32,
    pub dirty: bool,
}

impl Default for TraderSpawner {
    fn default() -> Self {
        Self {
            delay: DEFAULT_TRADER_SPAWN_DELAY,
            spawn_chance: MIN_TRADER_SPAWN_CHANCE,
            dirty: false,
        }
    }
}

impl TraderSpawner {
    pub fn set_delay(&mut self, delay: i32) {
        if self.delay != delay {
            self.delay = delay;
            self.dirty = true;
        }
    }

    pub fn set_chance(&mut self, chance: i32) {
        if self.spawn_chance != chance {
            self.spawn_chance = chance;
            self.dirty = true;
        }
    }

    pub fn to_nbt(&self) -> mc_nbt::Compound {
        let mut c = mc_nbt::Compound::new();
        c.put_int("spawn_delay", self.delay);
        c.put_int("spawn_chance", self.spawn_chance);
        c
    }

    pub fn from_nbt(c: &mc_nbt::Compound) -> Self {
        Self {
            delay: c.get_int("spawn_delay").unwrap_or(DEFAULT_TRADER_SPAWN_DELAY),
            spawn_chance: c.get_int("spawn_chance").unwrap_or(MIN_TRADER_SPAWN_CHANCE),
            dirty: false,
        }
    }
}

// ---------------------------------------------------------------------------
// PlayerDamageEvent (`gameplay::health`)
// ---------------------------------------------------------------------------

pub const PLAYER_DAMAGE_LOG_CAP: usize = 64;

#[derive(Clone, Debug)]
pub struct PlayerDamageEvent {
    pub player: i32,
    pub damage_type: String,
    pub attacker: Option<i32>,
    pub direct_type: Option<String>,
    pub dealt: f32,
    pub after_shield: f32,
    pub pos: Vec3,
    pub source_pos: Option<Vec3>,
}

// ---------------------------------------------------------------------------
// SoundSource (`gameplay::entities`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SoundSource {
    Master = 0,
    Music = 1,
    Records = 2,
    Weather = 3,
    Blocks = 4,
    Hostile = 5,
    Neutral = 6,
    Players = 7,
    Ambient = 8,
    Voice = 9,
    Ui = 10,
}

impl SoundSource {
    pub const fn ordinal(self) -> i32 {
        self as i32
    }

    pub fn from_ordinal(ordinal: i32) -> Option<Self> {
        Some(match ordinal {
            0 => Self::Master,
            1 => Self::Music,
            2 => Self::Records,
            3 => Self::Weather,
            4 => Self::Blocks,
            5 => Self::Hostile,
            6 => Self::Neutral,
            7 => Self::Players,
            8 => Self::Ambient,
            9 => Self::Voice,
            10 => Self::Ui,
            _ => return None,
        })
    }

    pub fn of_entity_type(type_name: &str) -> Self {
        if matches!(type_name, "minecraft:sulfur_cube") {
            return Self::Neutral;
        }
        if mc_data::entity::is_enemy(type_name) {
            Self::Hostile
        } else {
            Self::Neutral
        }
    }
}

// ---------------------------------------------------------------------------
// EndFightState (`gameplay::end_fight`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RespawnStage {
    Start,
    PreparingToSummonPillars,
    SummoningPillars,
    SummoningDragon,
    End,
}

impl RespawnStage {
    pub fn serialized_name(self) -> &'static str {
        match self {
            RespawnStage::Start => "start",
            RespawnStage::PreparingToSummonPillars => "preparing_to_summon_pillars",
            RespawnStage::SummoningPillars => "summoning_pillars",
            RespawnStage::SummoningDragon => "summoning_dragon",
            RespawnStage::End => "end",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "start" => RespawnStage::Start,
            "preparing_to_summon_pillars" => RespawnStage::PreparingToSummonPillars,
            "summoning_pillars" => RespawnStage::SummoningPillars,
            "summoning_dragon" => RespawnStage::SummoningDragon,
            "end" => RespawnStage::End,
            _ => return None,
        })
    }
}

pub fn dragon_bar(name: Text) -> BossBar {
    BossBar::new(
        name,
        up::BossBarColor::Pink,
        up::BossBarOverlay::Progress,
        up::BossBarProperties { darken_screen: false, play_music: true, create_world_fog: true },
    )
}

pub struct EndFightState {
    pub needs_state_scanning: bool,
    pub dragon_killed: bool,
    pub has_previously_killed_dragon: bool,
    pub respawn_stage: Option<RespawnStage>,
    pub respawn_time: i32,
    pub dragon_uuid: Option<Uuid>,
    pub exit_portal_location: Option<BlockPos>,
    pub gateways: Vec<i32>,
    pub respawn_crystals: Vec<Uuid>,
    pub level: LevelId,
    pub origin: BlockPos,
    pub boss: BossBar,
    pub ticks_since_dragon_seen: i32,
    pub alive_crystals: i32,
    pub ticks_since_crystals_scanned: i32,
    pub ticks_since_last_player_scan: i32,
    pub dirty: bool,
}

impl Default for EndFightState {
    fn default() -> Self {
        Self {
            needs_state_scanning: true,
            dragon_killed: false,
            has_previously_killed_dragon: false,
            respawn_stage: None,
            respawn_time: 0,
            dragon_uuid: None,
            exit_portal_location: None,
            gateways: Vec::new(),
            respawn_crystals: Vec::new(),
            level: LevelId::OVERWORLD,
            origin: BlockPos::ZERO,
            boss: dragon_bar(Text::translatable("entity.minecraft.ender_dragon")),
            ticks_since_dragon_seen: 0,
            alive_crystals: 0,
            ticks_since_crystals_scanned: 0,
            ticks_since_last_player_scan: 21,
            dirty: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Raid / RaidsState (`gameplay::raids`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaidStatus {
    Ongoing,
    Victory,
    Loss,
    Stopped,
}

impl RaidStatus {
    pub fn name(self) -> &'static str {
        match self {
            RaidStatus::Ongoing => "ongoing",
            RaidStatus::Victory => "victory",
            RaidStatus::Loss => "loss",
            RaidStatus::Stopped => "stopped",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "ongoing" => RaidStatus::Ongoing,
            "victory" => RaidStatus::Victory,
            "loss" => RaidStatus::Loss,
            "stopped" => RaidStatus::Stopped,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RaiderType {
    Vindicator,
    Evoker,
    Pillager,
    Witch,
    Ravager,
}

impl RaiderType {
    pub const VALUES: [RaiderType; 5] = [
        RaiderType::Vindicator,
        RaiderType::Evoker,
        RaiderType::Pillager,
        RaiderType::Witch,
        RaiderType::Ravager,
    ];

    pub fn entity_name(self) -> &'static str {
        match self {
            RaiderType::Vindicator => "minecraft:vindicator",
            RaiderType::Evoker => "minecraft:evoker",
            RaiderType::Pillager => "minecraft:pillager",
            RaiderType::Witch => "minecraft:witch",
            RaiderType::Ravager => "minecraft:ravager",
        }
    }

    pub fn spawns_per_wave(self) -> [i32; 8] {
        match self {
            RaiderType::Vindicator => [0, 0, 2, 0, 1, 4, 2, 5],
            RaiderType::Evoker => [0, 0, 0, 0, 0, 1, 1, 2],
            RaiderType::Pillager => [0, 4, 3, 3, 4, 4, 4, 2],
            RaiderType::Witch => [0, 0, 0, 0, 3, 0, 0, 1],
            RaiderType::Ravager => [0, 0, 0, 1, 0, 1, 0, 2],
        }
    }

    pub fn can_be_leader(self) -> bool {
        matches!(
            self,
            RaiderType::Vindicator | RaiderType::Evoker | RaiderType::Pillager
        )
    }
}

pub struct Raid {
    pub id: i32,
    pub started: bool,
    pub active: bool,
    pub ticks_active: i64,
    pub raid_omen_level: i32,
    pub groups_spawned: i32,
    pub raid_cooldown_ticks: i32,
    pub post_raid_ticks: i32,
    pub total_health: f32,
    pub num_groups: i32,
    pub status: RaidStatus,
    pub center: BlockPos,
    pub heroes_of_the_village: Vec<Uuid>,
    pub group_leaders: BTreeMap<i32, i32>,
    pub group_raiders: BTreeMap<i32, Vec<i32>>,
    pub celebration_ticks: i32,
    pub wave_spawn_pos: Option<BlockPos>,
    pub bar: BossBar,
    pub random: GameRng,
    pub dirty: bool,
}

impl Raid {
    pub fn is_over(&self) -> bool {
        self.is_victory() || self.is_loss()
    }

    pub fn is_between_waves(&self) -> bool {
        self.has_first_wave_spawned()
            && self.total_raiders_alive() == 0
            && self.raid_cooldown_ticks > 0
    }

    pub fn has_first_wave_spawned(&self) -> bool {
        self.groups_spawned > 0
    }

    pub fn is_stopped(&self) -> bool {
        self.status == RaidStatus::Stopped
    }

    pub fn is_victory(&self) -> bool {
        self.status == RaidStatus::Victory
    }

    pub fn is_loss(&self) -> bool {
        self.status == RaidStatus::Loss
    }

    pub fn is_started(&self) -> bool {
        self.started
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn center(&self) -> BlockPos {
        self.center
    }

    pub fn status(&self) -> RaidStatus {
        self.status
    }

    pub fn raid_omen_level(&self) -> i32 {
        self.raid_omen_level
    }

    pub fn groups_spawned(&self) -> i32 {
        self.groups_spawned
    }

    pub fn total_health(&self) -> f32 {
        self.total_health
    }

    pub fn num_groups(&self) -> i32 {
        self.num_groups
    }

    pub fn group_raiders(&self) -> &BTreeMap<i32, Vec<i32>> {
        &self.group_raiders
    }

    pub fn leader_of(&self, wave: i32) -> Option<i32> {
        self.group_leaders.get(&wave).copied()
    }

    pub fn boss_bar(&self) -> &BossBar {
        &self.bar
    }

    pub fn total_raiders_alive(&self) -> i32 {
        self.group_raiders.values().map(|v| v.len() as i32).sum()
    }

    pub fn enchant_odds(&self) -> f32 {
        match self.raid_omen_level {
            2 => 0.1,
            3 => 0.25,
            4 => 0.5,
            5 => 0.75,
            _ => 0.0,
        }
    }

    /// `Raid.stop` (`Raid`).
    pub fn stop<P: crate::boss_bar::PlayerLookup>(&mut self, players: &P) {
        self.active = false;
        self.bar.remove_all(players);
        self.status = RaidStatus::Stopped;
        self.dirty = true;
    }
}

pub struct RaidsState {
    pub raids: BTreeMap<i32, Raid>,
    pub next_id: i32,
    pub tick: i32,
    pub dirty: bool,
    pub needs_member_rebuild: bool,
}

impl Default for RaidsState {
    fn default() -> Self {
        Self::new()
    }
}

impl RaidsState {
    pub fn new() -> Self {
        Self {
            raids: BTreeMap::new(),
            next_id: 1,
            tick: 0,
            dirty: true,
            needs_member_rebuild: false,
        }
    }

    pub fn mark_needs_member_rebuild(&mut self) {
        self.needs_member_rebuild = true;
    }
}
