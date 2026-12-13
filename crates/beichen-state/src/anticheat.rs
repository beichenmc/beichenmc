//! Anticheat runtime state ([`AnticheatRuntime`]) and WASM-agnostic guest
//! seam ([`AnticheatGuestSink`]).
//!
//! Lives in `beichen-state` with ZERO `wasmtime` / `beichen-plugin-host`
//! dependency; `beichen-server` wires `WasmAnticheatGuest` into `guest` when
//! `wasm-plugins` is enabled.

use std::collections::VecDeque;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use beichen_anticheat::config::{AnticheatConfig, Mode};
use beichen_anticheat::engine::{AnticheatEngine, ViolationEvent};
use beichen_anticheat::{CheckKind, PlayerId};
use beichen_net::config::{AnticheatServerConfig, Config as ServerConfig, Forwarding};
use mc_data::math::Vec3;
use rustc_hash::{FxHashMap, FxHashSet};

pub const RECENT_LOG_CAP: usize = 32;
pub const ALERT_COOLDOWN_US: u64 = 2_000_000;
pub const COMBAT_BATCH_FLUSH_TICKS: u64 = 10;
pub const COMBAT_BATCH_MAX: usize = 16;
pub const DECOY_EID_BASE: i32 = 0x6000_0000;

/// Plain enforcement mode mirroring `beichenmc:anticheat@0.1.0/types.enforcement-mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcEnforcementMode {
    Off,
    Shadow,
    Alert,
    Mitigate,
}

/// Plain `NetTelemetry` payload decoupled from Wasmtime bindgen types.
#[derive(Clone, Debug)]
pub struct AcNetTelemetry {
    pub kernel_rtt_us: Option<u32>,
    pub kernel_min_rtt_us: Option<u32>,
    pub kernel_rttvar_us: Option<u32>,
    pub kernel_total_retrans: u32,
    pub kernel_last_ack_age_us: Option<u32>,
    pub pong_rtt_us: u32,
    pub client_brand: Option<String>,
}

/// Plain `HostViolation` payload.
#[derive(Clone, Debug)]
pub struct AcHostViolation {
    pub player: String,
    pub check: String,
    pub vl: f64,
    pub severity: f64,
    pub expected: f64,
    pub actual: f64,
    pub pos: Vec3,
    pub tick: u64,
    pub timestamp_us: u64,
    pub kernel_rtt_us: Option<u32>,
    pub pong_rtt_us: u32,
    pub note: String,
}

/// Plain `CombatSample` payload.
#[derive(Clone, Debug)]
pub struct AcCombatSample {
    pub attacker: String,
    pub target: i32,
    pub tick: u64,
    pub timestamp_us: u64,
    pub hit_distance: f64,
    pub aim_offset_deg: f32,
    pub yaw_delta_deg: f32,
    pub pitch_delta_deg: f32,
    pub target_strafe_delta_deg: f32,
    pub ms_since_reversal: u32,
    pub input_flags: u8,
    pub kb_ratio: f32,
    pub kernel_rtt_us: Option<u32>,
}

/// Plain `OreSample` payload.
#[derive(Clone, Debug)]
pub struct AcOreSample {
    pub player: String,
    pub ore_block: String,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub face_exposed: bool,
    pub light_level: u8,
    pub ticks_since_last_ore: u32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub tick: u64,
}

/// Plain `PlayerPolicy` payload.
#[derive(Clone, Copy, Debug)]
pub struct AcPlayerPolicy {
    pub mode: AcEnforcementMode,
    pub exemption_mask: u32,
    pub exemption_until_tick: u64,
    pub silent_reach_clamp: f32,
    pub silent_damage_scale: f32,
}

/// Plain `DecoySpec` payload.
#[derive(Clone, Copy, Debug)]
pub struct AcDecoySpec {
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub invisible: bool,
    pub ttl_ticks: u16,
}

/// Deferred host actions emitted by an [`AnticheatGuestSink`] implementation.
#[derive(Clone, Debug)]
pub enum AcGuestAction {
    SetPlayerPolicy {
        player_uuid: String,
        policy: AcPlayerPolicy,
    },
    SpawnDecoy {
        viewer_uuid: String,
        decoy_id: u32,
        spec: AcDecoySpec,
    },
    DespawnDecoy {
        viewer_uuid: String,
        decoy_id: u32,
    },
    PushReplayMarker {
        kind: String,
        label: String,
    },
    EmitAlert {
        player_uuid: String,
        score: f64,
        summary: String,
    },
    RecordEnforcement {
        player_uuid: String,
        score: f64,
        reason: String,
    },
}

/// Optional external behavioral anticheat guest seam (implemented by
/// `WasmAnticheatGuest` in `beichen-server` / `beichen-plugin-bridge`).
pub trait AnticheatGuestSink: Send {
    fn is_active(&self) -> bool;
    fn set_net_telemetry(&mut self, player_uuid: String, tel: AcNetTelemetry);
    fn on_player_quit(&mut self, player_uuid: &str);
    fn on_decoy_hit(&mut self, player_uuid: &str, decoy_id: u32, tick: u64);
    fn on_combat_batch(&mut self, batch: &[AcCombatSample]);
    fn on_ore_mined(&mut self, sample: &AcOreSample);
    fn on_host_violation(&mut self, ev: &AcHostViolation);
    fn drain_actions(&mut self) -> Vec<AcGuestAction>;
}

#[derive(Clone, Copy, Debug)]
pub struct ActiveDecoy {
    pub synthetic_eid: i32,
    pub expires_tick: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct TargetMotionTrack {
    pub last_pos: Vec3,
    pub last_heading_deg: Option<f32>,
    pub last_reversal_tick: Option<u64>,
    pub last_strafe_delta_deg: f32,
}

/// Server-owned anticheat engine + optional behavioral guest sink + telemetry.
pub struct AnticheatRuntime {
    pub engine: AnticheatEngine,
    pub boot: Instant,
    pub seed_salt: i64,
    pub obfuscate_biome_seed: bool,
    pub tcp_info_secret: Vec<u8>,
    pub total_flags: u64,
    pub flags_by_check: [u64; CheckKind::COUNT],
    pub recent_alerts: VecDeque<String>,
    pub alert_throttle: FxHashMap<(PlayerId, CheckKind), (u64, u32)>,
    pub combat_batch: Vec<AcCombatSample>,
    pub last_combat_flush_tick: u64,
    pub last_rot: FxHashMap<PlayerId, (f32, f32)>,
    pub last_ore_tick: FxHashMap<PlayerId, u64>,
    pub seen_player_input: FxHashSet<PlayerId>,
    pub target_motion: FxHashMap<i32, TargetMotionTrack>,
    pub decoys: FxHashMap<(i32, u32), ActiveDecoy>,
    pub decoy_by_eid: FxHashMap<(i32, i32), u32>,
    pub guest: Option<Box<dyn AnticheatGuestSink>>,
    pub pending_enforcements: Vec<(String, f64, String)>,
}

pub fn parse_mode(s: &str) -> Option<Mode> {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" | "disabled" => Some(Mode::Off),
        "shadow" | "silent" => Some(Mode::Shadow),
        "alert" | "alerts" => Some(Mode::Alert),
        "mitigate" | "enforce" | "strict" | "on" => Some(Mode::Mitigate),
        _ => None,
    }
}

impl AnticheatRuntime {
    pub fn from_server_config(cfg: &AnticheatServerConfig) -> Self {
        Self::from_full_config(cfg, &Forwarding::None)
    }

    pub fn from_config(full: &ServerConfig) -> Self {
        Self::from_full_config(&full.anticheat, &full.forwarding)
    }

    pub fn from_full_config(cfg: &AnticheatServerConfig, forwarding: &Forwarding) -> Self {
        let mut ac = AnticheatConfig::default();
        ac.enabled = cfg.enabled;
        ac.mode = parse_mode(&cfg.mode).unwrap_or(Mode::Shadow);
        if ac.mode == Mode::Off {
            ac.enabled = false;
        }
        ac.antiesp.enabled = cfg.antiesp_enabled;
        ac.xray.obfuscate = cfg.antixray_enabled;

        let tcp_info_secret = if let Some(s) = &cfg.tcp_info_secret {
            s.as_bytes().to_vec()
        } else if let Forwarding::Velocity { secret, .. } = forwarding {
            secret.clone()
        } else {
            Vec::new()
        };

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x517c_c1b7_2722_0a95);
        let salt = (nanos.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xbf58_476d_1ce4_e5b9) as i64;
        let seed_salt = if salt == 0 { 0x517c_c1b7_2722_0a95 } else { salt };

        Self {
            engine: AnticheatEngine::new(ac),
            boot: Instant::now(),
            seed_salt,
            obfuscate_biome_seed: cfg.obfuscate_biome_seed,
            tcp_info_secret,
            total_flags: 0,
            flags_by_check: [0; CheckKind::COUNT],
            recent_alerts: VecDeque::with_capacity(RECENT_LOG_CAP),
            alert_throttle: FxHashMap::default(),
            combat_batch: Vec::with_capacity(COMBAT_BATCH_MAX),
            last_combat_flush_tick: 0,
            last_rot: FxHashMap::default(),
            last_ore_tick: FxHashMap::default(),
            seen_player_input: FxHashSet::default(),
            target_motion: FxHashMap::default(),
            decoys: FxHashMap::default(),
            decoy_by_eid: FxHashMap::default(),
            guest: None,
            pending_enforcements: Vec::new(),
        }
    }

    pub fn set_guest(&mut self, sink: Box<dyn AnticheatGuestSink>) {
        self.guest = Some(sink);
    }

    pub fn has_guest(&self) -> bool {
        self.guest.as_ref().is_some_and(|g| g.is_active())
    }

    #[inline]
    pub fn now_us(&self) -> u64 {
        self.boot.elapsed().as_micros() as u64
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.engine.config.mode = mode;
        self.engine.config.enabled = mode != Mode::Off;
    }

    pub fn mode_name(&self) -> &'static str {
        if !self.engine.config.enabled {
            return "off";
        }
        match self.engine.config.mode {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Alert => "alert",
            Mode::Mitigate => "mitigate",
        }
    }

    pub fn record_event(&mut self, player_name: &str, ev: &ViolationEvent) -> String {
        self.total_flags += 1;
        let idx = ev.check.index();
        if idx < self.flags_by_check.len() {
            self.flags_by_check[idx] += 1;
        }
        let line = format!(
            "[AC] {} failed {} ({:?}) vl={:.1} sev={:.1} [{}]",
            player_name,
            ev.check.name(),
            ev.action,
            ev.vl,
            ev.severity,
            ev.evidence.note
        );
        if self.recent_alerts.len() >= RECENT_LOG_CAP {
            self.recent_alerts.pop_front();
        }
        self.recent_alerts.push_back(line.clone());
        line
    }

    pub fn take_alert_budget(&mut self, pid: PlayerId, check: CheckKind, now_us: u64) -> Option<u32> {
        let entry = self.alert_throttle.entry((pid, check)).or_insert((0, 0));
        if entry.0 != 0 && now_us.saturating_sub(entry.0) < ALERT_COOLDOWN_US {
            entry.1 = entry.1.saturating_add(1);
            return None;
        }
        let suppressed = entry.1;
        entry.0 = now_us;
        entry.1 = 0;
        Some(suppressed)
    }
}
