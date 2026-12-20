//! Serde-serializable configuration (the `anticheat:` section of `beichenmc.yml`).
//!
//! Every struct is `#[serde(default)]`, so a partial YAML file only overrides what it names.
//! `serde_yaml` (already used by `beichen-server`) round-trips these types; this crate only needs
//! `serde` itself.

use std::collections::BTreeMap;

use mc_data::math::Vec3;
use serde::{Deserialize, Serialize};

use crate::CheckKind;

/// What the engine does with a flagged violation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Check disabled (not evaluated where the check can be skipped).
    Off,
    /// Run and record [`crate::ViolationEvent`]s (replay markers, metrics) but never alert or punish.
    /// Use this to burn a new check in on production traffic.
    Shadow,
    /// Staff alerts once the VL reaches `alert_vl`.
    #[default]
    Alert,
    /// Alert, and at `mitigate_vl` ask the server to undo the action (setback, cancel the hit,
    /// resend real blocks).
    Mitigate,
}

/// Per-check tuning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckSettings {
    pub enabled: bool,
    /// Per-check override of [`AnticheatConfig::mode`].
    pub mode: Option<Mode>,
    /// VL multiplier. Motion predictions also scale by corroboration and share a tick budget.
    pub weight: f64,
    /// VL at which staff alerts start.
    pub alert_vl: f64,
    /// VL at which mitigation starts (only in [`Mode::Mitigate`]).
    pub mitigate_vl: f64,
    /// Linear VL decay in VL per second.
    pub decay_per_sec: f64,
}

impl Default for CheckSettings {
    fn default() -> Self {
        Self { enabled: true, mode: None, weight: 1.0, alert_vl: 5.0, mitigate_vl: 10.0, decay_per_sec: 0.1 }
    }
}

/// Verified Bedrock Edition player pose dimensions (eye height & hitbox height).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BedrockPose {
    Standing,
    Sneaking,
    Swimming,
    Gliding,
    Sleeping,
}

impl BedrockPose {
    pub const STANDING_EYE_HEIGHT: f64 = 1.62;
    pub const STANDING_HEIGHT: f64 = 1.80;
    pub const SNEAKING_EYE_HEIGHT: f64 = 1.27;
    pub const SNEAKING_HEIGHT: f64 = 1.50;
    pub const SWIMMING_EYE_HEIGHT: f64 = 0.40;
    pub const SWIMMING_HEIGHT: f64 = 0.60;
    pub const SLEEPING_EYE_HEIGHT: f64 = 0.20;
    pub const SLEEPING_HEIGHT: f64 = 0.20;

    /// Eye height in blocks for this Bedrock pose.
    #[inline]
    pub const fn eye_height(self) -> f64 {
        match self {
            Self::Standing => Self::STANDING_EYE_HEIGHT,
            Self::Sneaking => Self::SNEAKING_EYE_HEIGHT,
            Self::Swimming | Self::Gliding => Self::SWIMMING_EYE_HEIGHT,
            Self::Sleeping => Self::SLEEPING_EYE_HEIGHT,
        }
    }

    /// Full hitbox height in blocks for this Bedrock pose.
    #[inline]
    pub const fn hitbox_height(self) -> f64 {
        match self {
            Self::Standing => Self::STANDING_HEIGHT,
            Self::Sneaking => Self::SNEAKING_HEIGHT,
            Self::Swimming | Self::Gliding => Self::SWIMMING_HEIGHT,
            Self::Sleeping => Self::SLEEPING_HEIGHT,
        }
    }

    /// Half extents `(half_x, half_y, half_z)` for this Bedrock pose.
    #[inline]
    pub const fn half_extents(self) -> Vec3 {
        match self {
            Self::Standing => Vec3::new(0.3, 0.9, 0.3),
            Self::Sneaking => Vec3::new(0.3, 0.75, 0.3),
            Self::Swimming | Self::Gliding => Vec3::new(0.3, 0.3, 0.3),
            Self::Sleeping => Vec3::new(0.1, 0.1, 0.1),
        }
    }
}

/// Verified Bedrock Edition physical divergence envelope applied ONLY when
/// `MovementConfig::physics_tier == ClientPhysicsTier::Bedrock`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BedrockMovementConfig {
    /// Bedrock step-up height (`0.5625` = 9/16 blocks, vs Java `0.6`).
    pub step_height: f32,
    /// BDS server-authoritative movement acceptance / rewind slack threshold (blocks).
    pub bds_pos_epsilon: f64,
    /// Grace ticks granted across pose / hitbox height transitions (standing/sneak/swim/glide/sleep).
    pub pose_transition_grace_ticks: u8,
    /// Upward bubble column terminal vertical speed tolerance (blocks/tick).
    pub bubble_up_max_speed: f64,
    /// Downward bubble column terminal vertical speed tolerance (blocks/tick).
    pub bubble_down_max_speed: f64,
    /// Entry/exit grace ticks for bubble columns.
    pub bubble_grace_ticks: u8,
    /// Extra vertical jump delta tolerance when jumping on/off soul sand (blocks/tick).
    pub soul_sand_jump_tolerance: f64,
    /// Max slow-fall vertical speed allowed while side-clinging against a honey block wall.
    pub honey_cling_min_y: f64,
    /// Grace ticks granted on Bedrock Elytra jump-cancel / deploy / canceled-firework rollback.
    pub elytra_transition_grace_ticks: u8,
    /// Grace ticks granted after a Wind Charge / explosion impulse.
    pub wind_charge_grace_ticks: u8,
    /// Grace ticks granted during a Riptide trident spin-attack launch.
    pub riptide_grace_ticks: u8,
    /// Max 3D displacement per tick allowed during a Riptide spin-attack launch.
    pub riptide_max_speed: f64,
    /// Bedrock boat half-width along X/Z (`1.400 / 2 = 0.700`).
    pub boat_half_xz: f64,
    /// Bedrock boat half-height along Y (`0.455 / 2 = 0.2275`).
    pub boat_half_y: f64,
    /// Extra downward water-surface probe (blocks) for Bedrock boat buoyancy offset.
    pub boat_water_probe: f64,
    /// Automatic scoped transition abstention ticks on dimension/mount/gamemode/KB/TP transitions.
    pub transition_abstention_ticks: u8,
}

impl Default for BedrockMovementConfig {
    fn default() -> Self {
        Self {
            step_height: 0.5625,
            bds_pos_epsilon: 0.5,
            pose_transition_grace_ticks: 3,
            bubble_up_max_speed: 0.85,
            bubble_down_max_speed: 0.65,
            bubble_grace_ticks: 3,
            soul_sand_jump_tolerance: 0.15,
            honey_cling_min_y: -0.25,
            elytra_transition_grace_ticks: 6,
            wind_charge_grace_ticks: 10,
            riptide_grace_ticks: 20,
            riptide_max_speed: 3.5,
            boat_half_xz: 0.700,
            boat_half_y: 0.2275,
            boat_water_probe: 0.40,
            transition_abstention_ticks: 5,
        }
    }
}

impl BedrockMovementConfig {
    /// Bedrock boat half-extents (`1.400 x 0.455` -> `(0.700, 0.2275, 0.700)`).
    #[inline]
    pub const fn boat_half_extents(&self) -> Vec3 {
        Vec3::new(self.boat_half_xz, self.boat_half_y, self.boat_half_xz)
    }
}

/// Movement verifier tuning ([`crate::movement`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MovementConfig {
    /// Max allowed horizontal offset (blocks/tick) between the client's move and the closest
    /// input-grid prediction. Vanilla client float noise is ~1e-6, so this is already generous.
    pub tolerance_h: f64,
    /// Max allowed vertical excess (client moved *up* more than predicted), blocks/tick.
    pub tolerance_v: f64,
    /// Failed ticks needed (minus decay) before a movement finding is emitted.
    pub buffer_threshold: f64,
    /// Buffer decay per clean tick.
    pub buffer_decay: f64,
    /// Max allowed deviation of the client's move from collision-resolved movement (Phase/Clip).
    pub phase_tolerance: f64,
    /// Ticks a pending server-sent velocity (knockback/explosion) may stay unconsumed
    /// (plus the player's RTT in ticks) before AntiKB is raised.
    pub knockback_window_ticks: u32,
    /// Velocities below this length are not tracked for AntiKB (indistinguishable from noise).
    pub min_tracked_velocity: f64,
    /// Distance below the box within which a block counts as ground support for `on_ground`.
    pub ground_probe: f64,
    /// Consecutive unsupported `on_ground = true` packets before NoFall.
    pub ground_spoof_ticks: u32,
    /// Consecutive motionless-in-fluid ticks without support before Jesus.
    pub hover_ticks_flag: u32,
    /// Extra horizontal allowance (blocks/tick) while `PlayerContext::entity_push` is set.
    pub entity_push_allowance: f64,
    /// Creative/spectator flight: max blocks/tick = `fly_speed * this` (vanilla sprint-fly ~21.8x).
    pub fly_speed_factor: f64,
    /// Multiplier over the vanilla flight cap.
    pub fly_slack: f64,
    /// Vertical band (blocks) around the pre-step height within which Step is not flagged.
    pub step_slack: f64,
    /// Consecutive unsupported hovering-boat ticks before BoatFly.
    pub boat_hover_ticks: u32,
    /// Max horizontal speed (blocks/tick) for boats on land or water.
    pub boat_max_speed_land_water: f64,
    /// Max horizontal speed (blocks/tick) for boats on ice / packed ice / blue ice.
    pub boat_max_speed_ice: f64,
    /// Max horizontal speed (blocks/tick) for rideable land mounts (horses/camels/striders).
    pub mount_max_speed: f64,
    /// Consecutive overspeed vehicle ticks before BoatFly/BoatSpeed fires.
    pub boat_speed_streak: u32,
    /// Active physics tier for this config (defaults to `Native`; set to `Bedrock` by
    /// [`ClientVersionProfile::effective_movement_config`]).
    pub physics_tier: ClientPhysicsTier,
    /// Bedrock-specific physical divergence parameters (ignored unless `is_bedrock()` is true).
    pub bedrock: BedrockMovementConfig,
}

impl MovementConfig {
    /// True when Bedrock physical divergence adjustments are active.
    #[inline]
    pub const fn is_bedrock(&self) -> bool {
        matches!(self.physics_tier, ClientPhysicsTier::Bedrock)
    }
}

impl Default for MovementConfig {
    fn default() -> Self {
        Self {
            tolerance_h: 0.01,
            tolerance_v: 0.01,
            buffer_threshold: 2.0,
            buffer_decay: 0.25,
            phase_tolerance: 0.02,
            knockback_window_ticks: 24,
            min_tracked_velocity: 0.05,
            ground_probe: 0.05,
            ground_spoof_ticks: 3,
            hover_ticks_flag: 6,
            entity_push_allowance: 0.06,
            fly_speed_factor: 21.8,
            fly_slack: 1.15,
            step_slack: 0.05,
            boat_hover_ticks: 6,
            boat_max_speed_land_water: 0.70,
            boat_max_speed_ice: 3.80,
            mount_max_speed: 1.10,
            boat_speed_streak: 3,
            physics_tier: ClientPhysicsTier::Native,
            bedrock: BedrockMovementConfig::default(),
        }
    }
}

/// Combat verifier tuning ([`crate::combat`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatConfig {
    /// Vanilla survival entity interaction range.
    pub survival_reach: f64,
    /// Vanilla creative entity interaction range.
    pub creative_reach: f64,
    /// Added to the range before Reach flags (3.0 + 0.05 = the 3.05 threshold).
    pub reach_slack: f64,
    /// Hitbox inflation applied to every rewound box for the reach/ray tests (the client's
    /// pick-radius and rotation-interpolation uncertainty).
    pub hitbox_expand: f64,
    /// Ticks of slack on both sides of the RTT-derived rewind window.
    pub ping_slack_ticks: u32,
    /// Client-side entity interpolation lag (vanilla renders 3 ticks behind).
    pub interp_ticks: u32,
    /// Blocks of occlusion tolerance for Wall-hit (the ray must be blocked this far before the hit).
    pub wall_tolerance: f64,
    /// Samples of non-trivial rotation deltas before the GCD (AimAssist) check can fire.
    pub rotation_min_samples: usize,
    /// Euclid tolerance (degrees) when estimating the mouse step; covers f32 yaw rounding.
    pub rotation_eps: f64,
    /// Smallest legal mouse step in degrees (sensitivity 0%: `0.2^3 * 8 * 0.15`).
    pub rotation_min_step: f64,
    /// Clicks per statistical window.
    pub click_window: usize,
    /// Hard CPS cap over the window.
    pub max_cps: f64,
    /// Interval standard deviation (ms) below which a clicker is robotic.
    pub min_click_std_ms: f64,
    /// Std (ms) under which a low-kurtosis (uniform-jitter) distribution is flagged.
    pub uniform_click_std_ms: f64,
    /// Kurtosis under which a tight distribution is "randomised bot" (uniform = 1.8, human > 3).
    pub click_kurtosis_max: f64,
    /// Minimum rotation snap (degrees) across a <=2-tick target switch to count as a KillAura snap.
    pub killaura_snap_deg: f64,
    /// Consecutive rapid target-switch snaps within 2 s before KillAura flags (single >=135° in <=1 tick flags immediately).
    pub killaura_snap_streak: u32,
    /// True ONLY for Bedrock Touch input players, relaxing hit-angle dot threshold to `touch_hit_angle_min_dot`.
    pub is_touch_input: bool,
    /// Minimum look-to-target dot product accepted for Bedrock Touch off-crosshair taps (`0.85`).
    pub touch_hit_angle_min_dot: f64,
}

impl Default for CombatConfig {
    fn default() -> Self {
        Self {
            survival_reach: 3.0,
            creative_reach: 5.0,
            reach_slack: 0.05,
            hitbox_expand: 0.1,
            ping_slack_ticks: 4,
            interp_ticks: 3,
            wall_tolerance: 0.05,
            rotation_min_samples: 24,
            rotation_eps: 5.0e-4,
            rotation_min_step: 0.003,
            click_window: 40,
            max_cps: 22.0,
            min_click_std_ms: 4.0,
            uniform_click_std_ms: 15.0,
            click_kurtosis_max: 1.9,
            killaura_snap_deg: 85.0,
            killaura_snap_streak: 2,
            is_touch_input: false,
            touch_hit_angle_min_dot: 0.85,
        }
    }
}

/// Block placement & break verifier tuning ([`crate::blocks`], `MH-063` & `MH-096`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BlockConfig {
    pub max_place_reach: f64,
    pub creative_place_reach: f64,
    pub max_break_reach: f64,
    pub min_place_look_dot: f64,
    pub max_places_per_sec: u32,
    pub max_places_per_tick: u32,
    pub max_breaks_per_tick: u32,
    pub max_non_instant_breaks_per_sec: u32,
    pub fast_break_ratio: f64,
    pub fast_break_min_ticks: f64,
    pub wall_tolerance: f64,
}

impl Default for BlockConfig {
    fn default() -> Self {
        Self {
            max_place_reach: 4.85,
            creative_place_reach: 5.85,
            // Match `handle_player_action`'s `block_interaction_range (4.5) +
            // BLOCK_INTERACTION_DISTANCE_VERIFICATION_BUFFER (1.0)` so legitimate
            // survival breaks between 4.85 and 5.5 blocks are never cancelled/reverted.
            max_break_reach: 5.5,
            min_place_look_dot: 0.20,
            max_places_per_sec: 12,
            max_places_per_tick: 2,
            max_breaks_per_tick: 2,
            max_non_instant_breaks_per_sec: 10,
            fast_break_ratio: 0.60,
            fast_break_min_ticks: 5.0,
            wall_tolerance: 0.15,
        }
    }
}

/// Bedrock `PlayerAuthInput` packet-rate & rolling surplus Timer tuning ([`crate::timing`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BedrockTimingConfig {
    /// Per-session token bucket refill rate in packets/second (`24.0` absorbs mobile jitter).
    pub token_refill_per_sec: f64,
    /// Per-session token bucket burst capacity in packets (`6.0` tolerates 6-packet stall flushes).
    pub token_burst_capacity: f64,
    /// Minimum rolling window in wall-clock ticks before surplus Timer can flag (`500`).
    pub surplus_min_ticks: u64,
    /// Maximum rolling window in wall-clock ticks (`2_000`).
    pub surplus_max_ticks: u64,
    /// Sustained packet-rate multiplier threshold (`1.05` = 5% over 20 TPS).
    pub surplus_max_ratio: f64,
    /// Fixed packet margin over the rolling window for mobile jitter boundary alignment.
    pub surplus_burst_margin_packets: f64,
}

impl Default for BedrockTimingConfig {
    fn default() -> Self {
        Self {
            token_refill_per_sec: 24.0,
            token_burst_capacity: 6.0,
            surplus_min_ticks: 500,
            surplus_max_ticks: 2_000,
            surplus_max_ratio: 1.05,
            surplus_burst_margin_packets: 5.0,
        }
    }
}

/// Network/timing tuning ([`crate::timing`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingConfig {
    /// One client tick in microseconds.
    pub tick_us: u64,
    /// Timer fires when the packet balance (client ticks sent minus real time elapsed) exceeds this.
    pub timer_threshold_us: i64,
    /// Max credit a stall can bank (so a long pause cannot fund a later speed-up).
    pub lag_credit_us: i64,
    /// Silence of at least this long arms Blink detection.
    pub blink_gap_us: u64,
    /// Packets closer together than this belong to one burst.
    pub burst_dt_us: u64,
    /// Packets in the burst after the silence needed for Blink.
    pub blink_min_burst: u32,
    /// The kernel must have seen an ACK within this age for the silence to be "client-side choking".
    pub blink_ack_age_us: u64,
    /// Pong RTT minus kernel RTT above this is suspicious.
    pub ping_spoof_diff_us: i64,
    /// Samples in the PingSpoof window.
    pub ping_spoof_window: usize,
    /// Suspicious samples needed in the window.
    pub ping_spoof_min: usize,
    /// Enable Bedrock `PlayerAuthInput` token-bucket + rolling-surplus Timer mode.
    pub is_bedrock: bool,
    /// Bedrock-specific timing parameters (used only when `is_bedrock == true`).
    pub bedrock: BedrockTimingConfig,
}

impl Default for TimingConfig {
    fn default() -> Self {
        Self {
            tick_us: 50_000,
            timer_threshold_us: 100_000,
            // `MH-057`: bank up to 1.2s of stall credit so a 1s network hiccup flushing
            // 20 queued packets does not false-flag Timer.
            lag_credit_us: 1_200_000,
            blink_gap_us: 400_000,
            burst_dt_us: 8_000,
            blink_min_burst: 4,
            blink_ack_age_us: 150_000,
            ping_spoof_diff_us: 150_000,
            ping_spoof_window: 8,
            ping_spoof_min: 6,
            is_bedrock: false,
            bedrock: BedrockTimingConfig::default(),
        }
    }
}

/// Anti-Xray and ore-tunnel scorer tuning ([`crate::xray`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct XrayConfig {
    /// Obfuscate unexposed ore in outgoing chunk sections.
    pub obfuscate: bool,
    /// Registry names of the ores to hide.
    pub hidden_ores: Vec<String>,
    /// Mined blocks remembered per player by the tunnel scorer.
    pub tunnel_window: usize,
    /// Hidden valuable ores before the tunnel scorer can fire.
    pub tunnel_min_hits: u32,
    /// A hit is "direct" when the last heading change points at the ore within this angle (degrees).
    pub tunnel_direct_angle_deg: f64,
    /// Heading must change at least this many blocks before the ore to count as foresight.
    pub tunnel_min_turn_dist: f64,
    /// Share of direct hits among hidden hits needed to flag.
    pub tunnel_direct_ratio: f64,
    /// Hidden-ore hits per mined block above which mining is suspiciously lucky.
    pub tunnel_hits_per_block: f64,
}

impl Default for XrayConfig {
    fn default() -> Self {
        Self {
            obfuscate: true,
            hidden_ores: [
                "diamond_ore",
                "deepslate_diamond_ore",
                "ancient_debris",
                "gold_ore",
                "deepslate_gold_ore",
                "iron_ore",
                "deepslate_iron_ore",
                "emerald_ore",
                "deepslate_emerald_ore",
                "lapis_ore",
                "deepslate_lapis_ore",
                "redstone_ore",
                "deepslate_redstone_ore",
                "coal_ore",
                "deepslate_coal_ore",
                "nether_gold_ore",
                "nether_quartz_ore",
            ]
            .iter()
            .map(|s| format!("minecraft:{s}"))
            .collect(),
            tunnel_window: 48,
            tunnel_min_hits: 3,
            tunnel_direct_angle_deg: 20.0,
            tunnel_min_turn_dist: 4.0,
            tunnel_direct_ratio: 0.75,
            tunnel_hits_per_block: 1.0 / 30.0,
        }
    }
}

/// Native Line-of-Sight & Acoustic Anti-ESP tuning ([`crate::antiesp`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AntiEspConfig {
    /// Master switch for Anti-ESP visibility filtering.
    pub enabled: bool,
    /// Players within this distance (blocks) are always visible regardless of walls.
    pub always_visible_radius: f64,
    /// Players beyond this distance (blocks) are hidden unless exempt.
    pub max_visibility_range: f64,
    /// Shoulder horizontal offset factor (fraction of target half-width) for corner-peek rays.
    pub shoulder_offset_factor: f64,
    /// Grace ticks a previously visible target stays revealed after losing LOS (anti-flicker).
    pub reveal_grace_ticks: u64,
    /// Acoustic/combat impulse lifetime in ticks.
    pub impulse_ttl_ticks: u64,
    /// Hearing radius (blocks) for footsteps/sprinting.
    pub sound_radius_sprint: f64,
    /// Hearing radius (blocks) for block break/place.
    pub sound_radius_block: f64,
    /// Hearing radius (blocks) for bow draw/release.
    pub sound_radius_bow: f64,
    /// Hearing radius (blocks) for melee swing.
    pub sound_radius_melee: f64,
    /// Hearing radius (blocks) for explosions.
    pub sound_radius_explosion: f64,
    /// Strip enemy armor enchant glint, durability, trims, and offhand item when visible.
    pub redact_enemy_equipment: bool,
    /// Strip enemy health & absorption metadata (anti-healthbar-mod) when visible.
    pub redact_enemy_health: bool,
}

impl Default for AntiEspConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            always_visible_radius: 5.0,
            max_visibility_range: 96.0,
            shoulder_offset_factor: 0.92,
            reveal_grace_ticks: 20,
            impulse_ttl_ticks: 30,
            sound_radius_sprint: 16.0,
            sound_radius_block: 24.0,
            sound_radius_bow: 24.0,
            sound_radius_melee: 18.0,
            sound_radius_explosion: 48.0,
            redact_enemy_equipment: true,
            redact_enemy_health: true,
        }
    }
}

/// Root of the `anticheat:` section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnticheatConfig {
    /// Master switch.
    pub enabled: bool,
    /// Default mode for every check without its own `mode`.
    pub mode: Mode,
    pub movement: MovementConfig,
    pub combat: CombatConfig,
    pub blocks: BlockConfig,
    pub timing: TimingConfig,
    pub xray: XrayConfig,
    pub antiesp: AntiEspConfig,
    /// Per-check overrides keyed by [`CheckKind::name`] (`fly`, `reach`, ...).
    pub checks: BTreeMap<CheckKind, CheckSettings>,
}

impl Default for AnticheatConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: Mode::Alert,
            movement: MovementConfig::default(),
            combat: CombatConfig::default(),
            blocks: BlockConfig::default(),
            timing: TimingConfig::default(),
            xray: XrayConfig::default(),
            antiesp: AntiEspConfig::default(),
            checks: BTreeMap::new(),
        }
    }
}

impl AnticheatConfig {
    /// Settings for `check` (the override if present, else the defaults).
    pub fn settings(&self, check: CheckKind) -> CheckSettings {
        self.checks.get(&check).cloned().unwrap_or_else(|| {
            let mut settings = CheckSettings::default();
            if matches!(check, CheckKind::Fly | CheckKind::Speed | CheckKind::Spider) {
                settings.decay_per_sec = 1.0;
            }
            settings
        })
    }

    /// The effective mode of `check`: `Off` when disabled globally or per check.
    pub fn effective_mode(&self, check: CheckKind) -> Mode {
        if !self.enabled || self.mode == Mode::Off {
            return Mode::Off;
        }
        let s = self.checks.get(&check);
        if s.is_some_and(|s| !s.enabled) {
            return Mode::Off;
        }
        s.and_then(|s| s.mode).unwrap_or(self.mode)
    }

    /// A config with every check in [`Mode::Shadow`].
    pub fn shadow() -> Self {
        Self { mode: Mode::Shadow, ..Self::default() }
    }
}

/// Multi-version physics strictness tier for a connected player.
///
/// Avoids maintaining 9 separate physics engines while eliminating false setbacks
/// caused by protocol translation (`1.21.4–26.2` via ViaBackwards / `beichen-via`)
/// or Bedrock bridging (Geyser/Floodgate).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientPhysicsTier {
    /// Native target protocol (26.3 / 777): full exact `mc_physics` prediction.
    #[default]
    Native,
    /// Translated Java client (`< 26.3`): widens cross-version movement edge slack
    /// while keeping version-invariant checks (`Fly`, `Phase`, `Reach`, `WallHit`,
    /// `Timer`, `Blink`, `PingSpoof`, `BoatFly`, `AntiXray`, `AntiESP`) strict.
    TranslatedJava,
    /// Bedrock client bridged via Geyser/Floodgate: exempts Java-only movement
    /// simulation & mouse-GCD checks while keeping hard geometric/network checks.
    Bedrock,
}

/// Resolved per-player protocol/platform profile used to adjust check tolerances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientVersionProfile {
    /// Real client protocol version before proxy translation (`0` = unknown/native).
    pub protocol_version: i32,
    pub is_bedrock: bool,
    pub tier: ClientPhysicsTier,
    /// True when the player is using Bedrock Touch input (enables `0.85` hit-angle dot relaxation).
    #[serde(default)]
    pub is_touch_input: bool,
}

impl Default for ClientVersionProfile {
    fn default() -> Self {
        Self {
            protocol_version: 0,
            is_bedrock: false,
            tier: ClientPhysicsTier::Native,
            is_touch_input: false,
        }
    }
}

impl ClientVersionProfile {
    /// Protocol 768 (MC 1.21.2) introduced `ServerboundPlayerInput`. Older clients
    /// must fall back to the discrete input-grid search instead of single-input checks.
    pub const FIRST_PLAYER_INPUT_PROTOCOL: i32 = 768;

    pub fn from_client(protocol_version: i32, native_protocol: i32, is_bedrock: bool) -> Self {
        Self::from_client_with_input(protocol_version, native_protocol, is_bedrock, false)
    }

    /// Construct a client profile with an explicit Bedrock Touch input flag.
    /// Non-Bedrock clients always force `is_touch_input = false`.
    pub fn from_client_with_input(
        protocol_version: i32,
        native_protocol: i32,
        is_bedrock: bool,
        is_touch_input: bool,
    ) -> Self {
        let tier = if is_bedrock {
            ClientPhysicsTier::Bedrock
        } else if protocol_version <= 0 || protocol_version == native_protocol {
            ClientPhysicsTier::Native
        } else {
            ClientPhysicsTier::TranslatedJava
        };
        Self {
            protocol_version,
            is_bedrock,
            tier,
            is_touch_input: is_bedrock && is_touch_input,
        }
    }

    /// Return a copy with `is_touch_input` updated (only effective for Bedrock clients).
    #[inline]
    pub const fn with_touch_input(mut self, is_touch_input: bool) -> Self {
        self.is_touch_input = self.is_bedrock && is_touch_input;
        self
    }

    /// Whether this client natively emits `ServerboundPlayerInput` packets.
    #[inline]
    pub const fn has_native_player_input(self) -> bool {
        !self.is_bedrock
            && (self.protocol_version <= 0 || self.protocol_version >= Self::FIRST_PLAYER_INPUT_PROTOCOL)
    }

    /// Effective movement thresholds for this player's tier.
    pub fn effective_movement_config(self, base: &MovementConfig) -> MovementConfig {
        let mut cfg = base.clone();
        cfg.physics_tier = self.tier;
        match self.tier {
            ClientPhysicsTier::Native => {}
            ClientPhysicsTier::TranslatedJava => {
                // Absorb minor 1.21.4–26.2 fluid/collision/step float drift without
                // loosening Fly, Phase, BoatFly, or NoFall invariants.
                cfg.tolerance_h = cfg.tolerance_h.max(0.035);
                cfg.tolerance_v = cfg.tolerance_v.max(0.035);
                cfg.step_slack = cfg.step_slack.max(0.10);
                cfg.buffer_threshold = cfg.buffer_threshold.max(3.5);
            }
            ClientPhysicsTier::Bedrock => {
                cfg.tolerance_h = cfg.tolerance_h.max(0.08);
                cfg.tolerance_v = cfg.tolerance_v.max(0.08);
                cfg.phase_tolerance = cfg.phase_tolerance.max(0.08);
                cfg.ground_probe = cfg.ground_probe.max(0.10);
                cfg.step_slack = cfg.step_slack.max(0.15);
                cfg.buffer_threshold = cfg.buffer_threshold.max(5.0);
                cfg.boat_hover_ticks = cfg.boat_hover_ticks.max(8);
                cfg.boat_max_speed_land_water = cfg.boat_max_speed_land_water.max(0.95);
                cfg.boat_max_speed_ice = cfg.boat_max_speed_ice.max(4.50);
                cfg.boat_speed_streak = cfg.boat_speed_streak.max(5);
            }
        }
        cfg
    }

    /// Effective combat thresholds for this player's tier.
    pub fn effective_combat_config(self, base: &CombatConfig) -> CombatConfig {
        let mut cfg = base.clone();
        match self.tier {
            ClientPhysicsTier::Native => {
                cfg.is_touch_input = false;
            }
            ClientPhysicsTier::TranslatedJava => {
                // Keep survival reach strict; allow +1 tick for proxy translation jitter.
                cfg.ping_slack_ticks = cfg.ping_slack_ticks.saturating_add(1);
                cfg.is_touch_input = false;
            }
            ClientPhysicsTier::Bedrock => {
                cfg.reach_slack = cfg.reach_slack.max(0.35);
                cfg.hitbox_expand = cfg.hitbox_expand.max(0.20);
                cfg.ping_slack_ticks = cfg.ping_slack_ticks.saturating_add(2);
                cfg.is_touch_input = self.is_touch_input;
            }
        }
        cfg
    }

    /// Effective network/packet-timing thresholds for this player's tier.
    pub fn effective_timing_config(self, base: &TimingConfig) -> TimingConfig {
        let mut cfg = base.clone();
        cfg.is_bedrock = matches!(self.tier, ClientPhysicsTier::Bedrock);
        cfg
    }

    /// Checks that assume exact Java client kinematics or mouse-step quantization
    /// and therefore must be exempted for Bedrock (Geyser) players.
    #[inline]
    pub const fn is_check_exempt(self, check: CheckKind) -> bool {
        match self.tier {
            ClientPhysicsTier::Native | ClientPhysicsTier::TranslatedJava => false,
            ClientPhysicsTier::Bedrock => matches!(
                check,
                CheckKind::Speed
                    | CheckKind::NoSlow
                    | CheckKind::AntiKb
                    | CheckKind::Step
                    | CheckKind::NoFall
                    | CheckKind::AimAssist
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_and_partial_override() {
        let mut cfg = AnticheatConfig::default();
        cfg.checks.insert(CheckKind::Reach, CheckSettings { mode: Some(Mode::Mitigate), weight: 2.0, ..Default::default() });
        let s = serde_json::to_string(&cfg).unwrap();
        let back: AnticheatConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(cfg, back);
        assert!(s.contains("\"reach\""));

        let partial: AnticheatConfig = serde_json::from_str(r#"{"mode":"shadow","movement":{"tolerance_h":0.02}}"#).unwrap();
        assert_eq!(partial.mode, Mode::Shadow);
        assert_eq!(partial.movement.tolerance_h, 0.02);
        assert_eq!(partial.movement.tolerance_v, MovementConfig::default().tolerance_v);
        assert_eq!(partial.effective_mode(CheckKind::Fly), Mode::Shadow);
    }

    #[test]
    fn effective_mode_respects_disable() {
        let mut cfg = AnticheatConfig::default();
        cfg.checks.insert(CheckKind::Fly, CheckSettings { enabled: false, ..Default::default() });
        assert_eq!(cfg.effective_mode(CheckKind::Fly), Mode::Off);
        assert_eq!(cfg.effective_mode(CheckKind::Speed), Mode::Alert);
        cfg.enabled = false;
        assert_eq!(cfg.effective_mode(CheckKind::Speed), Mode::Off);
    }

    #[test]
    fn client_version_profiles_classify_native_translated_and_bedrock() {
        let native = ClientVersionProfile::from_client(777, 777, false);
        assert_eq!(native.tier, ClientPhysicsTier::Native);
        assert!(native.has_native_player_input());
        assert!(!native.is_check_exempt(CheckKind::AimAssist));

        let v1_21_4 = ClientVersionProfile::from_client(769, 777, false);
        assert_eq!(v1_21_4.tier, ClientPhysicsTier::TranslatedJava);
        assert!(v1_21_4.has_native_player_input());
        let mc = v1_21_4.effective_movement_config(&MovementConfig::default());
        assert!(mc.tolerance_h >= 0.035);
        assert_eq!(mc.phase_tolerance, MovementConfig::default().phase_tolerance);

        let v1_21_1 = ClientVersionProfile::from_client(767, 777, false);
        assert_eq!(v1_21_1.tier, ClientPhysicsTier::TranslatedJava);
        assert!(!v1_21_1.has_native_player_input());

        let bedrock = ClientVersionProfile::from_client(778, 778, true);
        assert_eq!(bedrock.tier, ClientPhysicsTier::Bedrock);
        assert!(!bedrock.has_native_player_input());
        assert!(bedrock.is_check_exempt(CheckKind::AimAssist));
        assert!(bedrock.is_check_exempt(CheckKind::Speed));
        assert!(!bedrock.is_check_exempt(CheckKind::Fly));
        assert!(!bedrock.is_check_exempt(CheckKind::Reach));
        assert!(!bedrock.is_check_exempt(CheckKind::Phase));

        let b_move = bedrock.effective_movement_config(&MovementConfig::default());
        assert!(b_move.is_bedrock());
        assert!((b_move.bedrock.step_height - 0.5625).abs() < 1e-6);
        assert!((b_move.bedrock.bds_pos_epsilon - 0.5).abs() < 1e-6);
        assert_eq!(b_move.bedrock.boat_half_extents(), Vec3::new(0.700, 0.2275, 0.700));
        assert_eq!(BedrockPose::Standing.eye_height(), 1.62);
        assert_eq!(BedrockPose::Standing.hitbox_height(), 1.80);
        assert_eq!(BedrockPose::Sneaking.eye_height(), 1.27);
        assert_eq!(BedrockPose::Sneaking.hitbox_height(), 1.50);
        assert_eq!(BedrockPose::Swimming.eye_height(), 0.40);
        assert_eq!(BedrockPose::Swimming.hitbox_height(), 0.60);
        assert_eq!(BedrockPose::Sleeping.eye_height(), 0.20);

        // Touch relaxation only enables on Bedrock, never on Java Native/Translated.
        let java_touch = ClientVersionProfile::from_client_with_input(777, 777, false, true);
        assert!(!java_touch.is_touch_input);
        assert!(!java_touch.effective_combat_config(&CombatConfig::default()).is_touch_input);

        let bedrock_touch = bedrock.with_touch_input(true);
        assert!(bedrock_touch.is_touch_input);
        let b_combat = bedrock_touch.effective_combat_config(&CombatConfig::default());
        assert!(b_combat.is_touch_input);
        assert!((b_combat.touch_hit_angle_min_dot - 0.85).abs() < 1e-6);
        let b_timing = bedrock_touch.effective_timing_config(&TimingConfig::default());
        assert!(b_timing.is_bedrock);
        assert!((b_timing.bedrock.token_refill_per_sec - 24.0).abs() < 1e-6);
        assert!((b_timing.bedrock.token_burst_capacity - 6.0).abs() < 1e-6);
    }
}
