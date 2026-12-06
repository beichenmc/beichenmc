//! Serde-serializable configuration (the `anticheat:` section of `beichenmc.yml`).
//!
//! Every struct is `#[serde(default)]`, so a partial YAML file only overrides what it names.
//! `serde_yaml` (already used by `beichen-server`) round-trips these types; this crate only needs
//! `serde` itself.

use std::collections::BTreeMap;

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
    /// VL added per finding = `weight * severity` (severity is capped at 10).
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
            max_break_reach: 4.85,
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
        self.checks.get(&check).cloned().unwrap_or_default()
    }

    /// The effective mode of `check`: `Off` when disabled globally or per check.
    pub fn effective_mode(&self, check: CheckKind) -> Mode {
        if !self.enabled {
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
}

impl Default for ClientVersionProfile {
    fn default() -> Self {
        Self {
            protocol_version: 0,
            is_bedrock: false,
            tier: ClientPhysicsTier::Native,
        }
    }
}

impl ClientVersionProfile {
    /// Protocol 768 (MC 1.21.2) introduced `ServerboundPlayerInput`. Older clients
    /// must fall back to the discrete input-grid search instead of single-input checks.
    pub const FIRST_PLAYER_INPUT_PROTOCOL: i32 = 768;

    pub fn from_client(protocol_version: i32, native_protocol: i32, is_bedrock: bool) -> Self {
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
        }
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
                cfg.step_slack = cfg.step_slack.max(0.15);
                cfg.buffer_threshold = cfg.buffer_threshold.max(5.0);
            }
        }
        cfg
    }

    /// Effective combat thresholds for this player's tier.
    pub fn effective_combat_config(self, base: &CombatConfig) -> CombatConfig {
        let mut cfg = base.clone();
        match self.tier {
            ClientPhysicsTier::Native => {}
            ClientPhysicsTier::TranslatedJava => {
                // Keep survival reach strict; allow +1 tick for proxy translation jitter.
                cfg.ping_slack_ticks = cfg.ping_slack_ticks.saturating_add(1);
            }
            ClientPhysicsTier::Bedrock => {
                cfg.reach_slack = cfg.reach_slack.max(0.35);
                cfg.hitbox_expand = cfg.hitbox_expand.max(0.20);
                cfg.ping_slack_ticks = cfg.ping_slack_ticks.saturating_add(2);
            }
        }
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

        let bedrock = ClientVersionProfile::from_client(777, 777, true);
        assert_eq!(bedrock.tier, ClientPhysicsTier::Bedrock);
        assert!(!bedrock.has_native_player_input());
        assert!(bedrock.is_check_exempt(CheckKind::AimAssist));
        assert!(bedrock.is_check_exempt(CheckKind::Speed));
        assert!(!bedrock.is_check_exempt(CheckKind::Fly));
        assert!(!bedrock.is_check_exempt(CheckKind::Reach));
        assert!(!bedrock.is_check_exempt(CheckKind::Phase));
    }
}
