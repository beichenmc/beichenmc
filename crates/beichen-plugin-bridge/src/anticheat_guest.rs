//! Wasmtime-backed `beichenmc:anticheat@0.1.0` behavioral guest adapter
//! implementing [`beichen_state::anticheat::AnticheatGuestSink`].

#![forbid(unsafe_code)]

use std::path::Path;

use beichen_plugin_host::anticheat_host::{AnticheatGuestHost, AnticheatHostCtx, ac_types};
use beichen_state::anticheat::{
    AcCombatSample, AcDecoySpec, AcEnforcementMode, AcGuestAction, AcHostViolation, AcNetTelemetry,
    AcOreSample, AcPlayerPolicy, AnticheatGuestSink, AnticheatRuntime,
};
use mc_data::math::Vec3;
use rustc_hash::FxHashMap;

/// Host context owned inside `AnticheatGuestHost` (plain data + deferred action queue).
pub struct ServerAcGuestCtx {
    net_telemetry: FxHashMap<uuid::Uuid, ac_types::NetTelemetry>,
    pending_actions: Vec<AcGuestAction>,
    next_decoy_id: u32,
}

impl Default for ServerAcGuestCtx {
    fn default() -> Self {
        Self {
            net_telemetry: FxHashMap::default(),
            pending_actions: Vec::new(),
            next_decoy_id: 1,
        }
    }
}

impl AnticheatHostCtx for ServerAcGuestCtx {
    fn get_net_telemetry(&mut self, player: &str) -> Option<ac_types::NetTelemetry> {
        let uuid = uuid::Uuid::parse_str(player).ok()?;
        self.net_telemetry.get(&uuid).cloned()
    }

    fn set_player_policy(&mut self, player: &str, policy: ac_types::PlayerPolicy) {
        let mode = match policy.mode {
            ac_types::EnforcementMode::Off => AcEnforcementMode::Off,
            ac_types::EnforcementMode::Shadow => AcEnforcementMode::Shadow,
            ac_types::EnforcementMode::Alert => AcEnforcementMode::Alert,
            ac_types::EnforcementMode::Mitigate => AcEnforcementMode::Mitigate,
        };
        self.pending_actions.push(AcGuestAction::SetPlayerPolicy {
            player_uuid: player.to_string(),
            policy: AcPlayerPolicy {
                mode,
                exemption_mask: policy.exemption_mask,
                exemption_until_tick: policy.exemption_until_tick,
                silent_reach_clamp: policy.silent_reach_clamp,
                silent_damage_scale: policy.silent_damage_scale,
            },
        });
    }

    fn spawn_decoy(&mut self, viewer: &str, spec: ac_types::DecoySpec) -> u32 {
        let id = self.next_decoy_id;
        self.next_decoy_id = self.next_decoy_id.wrapping_add(1).max(1);
        self.pending_actions.push(AcGuestAction::SpawnDecoy {
            viewer_uuid: viewer.to_string(),
            decoy_id: id,
            spec: AcDecoySpec {
                pos: Vec3::new(spec.pos.x, spec.pos.y, spec.pos.z),
                yaw_deg: spec.yaw_deg,
                pitch_deg: spec.pitch_deg,
                invisible: spec.invisible,
                ttl_ticks: spec.ttl_ticks,
            },
        });
        id
    }

    fn despawn_decoy(&mut self, viewer: &str, decoy_id: u32) {
        self.pending_actions.push(AcGuestAction::DespawnDecoy {
            viewer_uuid: viewer.to_string(),
            decoy_id,
        });
    }

    fn push_replay_marker(&mut self, _tick: u32, kind: &str, label: &str) {
        self.pending_actions.push(AcGuestAction::PushReplayMarker {
            kind: kind.to_string(),
            label: label.to_string(),
        });
    }

    fn emit_alert(&mut self, player: &str, score: f64, summary: &str) {
        self.pending_actions.push(AcGuestAction::EmitAlert {
            player_uuid: player.to_string(),
            score,
            summary: summary.to_string(),
        });
    }

    fn record_enforcement(&mut self, player: &str, score: f64, reason: &str) {
        self.pending_actions.push(AcGuestAction::RecordEnforcement {
            player_uuid: player.to_string(),
            score,
            reason: reason.to_string(),
        });
    }
}

/// Wasmtime-backed [`AnticheatGuestSink`] adapter for `beichenmc:anticheat@0.1.0` guests.
pub struct WasmAnticheatGuest(AnticheatGuestHost<ServerAcGuestCtx>);

impl AnticheatGuestSink for WasmAnticheatGuest {
    fn is_active(&self) -> bool {
        !self.0.is_disabled()
    }

    fn set_net_telemetry(&mut self, player_uuid: String, tel: AcNetTelemetry) {
        let Ok(uuid) = uuid::Uuid::parse_str(&player_uuid) else {
            return;
        };
        self.0.ctx_mut().net_telemetry.insert(
            uuid,
            ac_types::NetTelemetry {
                kernel_rtt_us: tel.kernel_rtt_us,
                kernel_min_rtt_us: tel.kernel_min_rtt_us,
                kernel_rttvar_us: tel.kernel_rttvar_us,
                kernel_total_retrans: tel.kernel_total_retrans,
                kernel_last_ack_age_us: tel.kernel_last_ack_age_us,
                pong_rtt_us: tel.pong_rtt_us,
                client_brand: tel.client_brand,
            },
        );
    }

    fn on_player_quit(&mut self, player_uuid: &str) {
        if let Ok(uuid) = uuid::Uuid::parse_str(player_uuid) {
            self.0.ctx_mut().net_telemetry.remove(&uuid);
        }
        if let Err(err) = self.0.on_player_quit(player_uuid) {
            tracing::warn!("anticheat WASM guest disabled on_player_quit: {err:#}");
        }
    }

    fn on_decoy_hit(&mut self, player_uuid: &str, decoy_id: u32, tick: u64) {
        if let Err(err) = self.0.on_decoy_hit(player_uuid, decoy_id, tick) {
            tracing::warn!("anticheat WASM guest disabled on_decoy_hit: {err:#}");
        }
    }

    fn on_combat_batch(&mut self, batch: &[AcCombatSample]) {
        let wit: Vec<ac_types::CombatSample> = batch
            .iter()
            .map(|s| ac_types::CombatSample {
                attacker: s.attacker.clone(),
                target: s.target,
                tick: s.tick,
                timestamp_us: s.timestamp_us,
                hit_distance: s.hit_distance,
                aim_offset_deg: s.aim_offset_deg,
                yaw_delta_deg: s.yaw_delta_deg,
                pitch_delta_deg: s.pitch_delta_deg,
                target_strafe_delta_deg: s.target_strafe_delta_deg,
                ms_since_reversal: s.ms_since_reversal,
                input_flags: s.input_flags,
                kb_ratio: s.kb_ratio,
                kernel_rtt_us: s.kernel_rtt_us,
            })
            .collect();
        if let Err(err) = self.0.on_combat_batch(&wit) {
            tracing::warn!("anticheat WASM guest disabled on_combat_batch: {err:#}");
        }
    }

    fn on_ore_mined(&mut self, s: &AcOreSample) {
        let wit = ac_types::OreSample {
            player: s.player.clone(),
            ore_block: s.ore_block.clone(),
            x: s.x,
            y: s.y,
            z: s.z,
            face_exposed: s.face_exposed,
            light_level: s.light_level,
            ticks_since_last_ore: s.ticks_since_last_ore,
            yaw_deg: s.yaw_deg,
            pitch_deg: s.pitch_deg,
            tick: s.tick,
        };
        if let Err(err) = self.0.on_ore_mined(&wit) {
            tracing::warn!("anticheat WASM guest disabled on_ore_mined: {err:#}");
        }
    }

    fn on_host_violation(&mut self, ev: &AcHostViolation) {
        let wit = ac_types::HostViolation {
            player: ev.player.clone(),
            check: ev.check.clone(),
            vl: ev.vl,
            severity: ev.severity,
            expected: ev.expected,
            actual: ev.actual,
            pos: ac_types::Vec3 {
                x: ev.pos.x,
                y: ev.pos.y,
                z: ev.pos.z,
            },
            tick: ev.tick,
            timestamp_us: ev.timestamp_us,
            kernel_rtt_us: ev.kernel_rtt_us,
            pong_rtt_us: ev.pong_rtt_us,
            note: ev.note.clone(),
        };
        if let Err(err) = self.0.on_host_violation(&wit) {
            tracing::warn!("anticheat WASM guest disabled on_host_violation: {err:#}");
        }
    }

    fn drain_actions(&mut self) -> Vec<AcGuestAction> {
        std::mem::take(&mut self.0.ctx_mut().pending_actions)
    }
}

/// Load an optional `beichenmc:anticheat@0.1.0` WASM/CWASM guest component from `path`.
pub fn load_guest_wasm(rt: &mut AnticheatRuntime, path: &Path) -> anyhow::Result<()> {
    let host = AnticheatGuestHost::load_file(path, ServerAcGuestCtx::default())?;
    tracing::info!(
        "loaded beichenmc:anticheat@0.1.0 WASM guest from {}",
        path.display()
    );
    rt.set_guest(Box::new(WasmAnticheatGuest(host)));
    Ok(())
}

/// Load an optional `beichenmc:anticheat@0.1.0` WASM guest component from raw bytes
/// (requires the `compiler` feature; returns an actionable error in runtime-only builds).
pub fn load_guest_wasm_bytes(rt: &mut AnticheatRuntime, wasm: &[u8]) -> anyhow::Result<()> {
    #[cfg(feature = "compiler")]
    {
        let host = AnticheatGuestHost::load_bytes(wasm, ServerAcGuestCtx::default())?;
        rt.set_guest(Box::new(WasmAnticheatGuest(host)));
        Ok(())
    }
    #[cfg(not(feature = "compiler"))]
    {
        let _ = (rt, wasm);
        anyhow::bail!(
            "cannot compile raw anticheat WASM bytes without the `wasm-jit`/`compiler` feature; \
             precompile with `beichen-plugin-compile --anticheat` and load the `.cwasm` file instead"
        )
    }
}

/// Load `BEICHEN_SENTINEL_WASM` from the environment if set.
pub fn load_env_guest(rt: &mut AnticheatRuntime) {
    if let Ok(path_str) = std::env::var("BEICHEN_SENTINEL_WASM") {
        let trimmed = path_str.trim();
        if !trimmed.is_empty()
            && let Err(err) = load_guest_wasm(rt, Path::new(trimmed))
        {
            tracing::warn!("failed to load BEICHEN_SENTINEL_WASM '{trimmed}': {err:#}");
        }
    }
}
