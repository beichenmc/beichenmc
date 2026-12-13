//! Control-plane IPC messages exchanged between:
//! 1. Resident Supervisor (PID 1) <-> Worker (`SupervisorToWorker` / `WorkerToSupervisor`), and
//! 2. Worker A (Old) <-> Worker B (New) over a direct anonymous Unix socketpair
//!    (`WorkerHandoffMsg`).

use serde::{Deserialize, Serialize};

/// Magic header pinning the BeichenMC hot-restart binary envelope.
pub const HANDOFF_MAGIC: [u8; 8] = *b"BCHOTR01";

/// Snapshot schema version for v1 (Tier 1 disk-flush + forward-compatible Tier 2 slot).
pub const HANDOFF_SCHEMA_V1: u32 = 1;

/// Maximum TCP FDs sent in one `SCM_RIGHTS` control message (Linux `SCM_MAX_FD = 253`).
pub const MAX_FDS_PER_BATCH: usize = 200;

/// Maximum serialized control frame length (16 MiB defensive cap).
pub const MAX_CONTROL_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Messages sent from the resident PID 1 Supervisor to a worker over `--control-fd`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum SupervisorToWorker {
    /// Forwarded operator console line read from PID 1 stdin.
    ConsoleLine(String),
    /// Normal graceful shutdown (`SIGTERM` / `SIGINT`).
    GracefulStop,
    /// Standby worker B is ready; attached `SCM_RIGHTS` carries 1 FD (the direct
    /// Worker A <-> Worker B Unix socketpair end).
    BeginTakeover {
        generation: u64,
        /// Monotonic wall-clock UNIX timestamp (ms) when takeover was triggered.
        trigger_unix_ms: u64,
    },
    /// Standby worker failed or timed out before Commit Point; active worker keeps ticking.
    HotRestartAborted {
        reason: String,
    },
}

/// Messages sent from a worker to the resident PID 1 Supervisor over `--control-fd`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkerToSupervisor {
    /// Worker finished world-independent Standby boot (or fresh cold boot) and is ready.
    StandbyReady {
        protocol_version: i32,
        schema_version: u32,
        pid: u32,
    },
    /// Worker is live and accepting players (emitted on cold start and post-takeover).
    LiveReady {
        generation: u64,
        pid: u32,
    },
    /// Active worker requests a zero-drop hot restart (from `/hotrestart`).
    ///
    /// Deliberately carries **no executable path**: the worker-to-supervisor
    /// channel is reachable by in-game/console callers, so letting it select
    /// the standby binary would turn any hot-restart caller into code
    /// execution at PID 1 privilege. The supervisor alone chooses the
    /// standby binary from its trusted configuration (its own `--supervise`
    /// launch arguments or the operator-only `supervisor upgrade <path>`
    /// PID 1 stdin command). Legacy frames that still carry a
    /// `binary_override` field decode with that field ignored (serde's
    /// default unknown-field handling) and the supplied path is never used.
    RequestHotRestart {
        caller: String,
    },
    /// Worker B finished adopting all FDs + state and resumed ticking.
    TakeoverComplete {
        generation: u64,
        elapsed_ms: u64,
        adopted_players: usize,
    },
    /// Worker failed during standby or pre-commit handoff.
    HandoffFailed {
        reason: String,
    },
    /// Independent liveness + tick-progress report from a dedicated worker
    /// thread (never the tick thread itself), sent about once per second over
    /// the same serialized control socket. `tick_count` is the tick-loop
    /// progress counter (`beichen_server::tick::tick_progress_counter`):
    /// it advances on every pace-loop iteration even when the game tickrate
    /// is frozen. The supervisor arms its hung-worker watchdog only after
    /// the first heartbeat with a nonzero `tick_count`, and from then on
    /// treats a stalled counter (tick thread wedged) or missing heartbeats
    /// (emitter thread wedged) past `SupervisorConfig::heartbeat_timeout`
    /// as a hung worker to be killed and respawned.
    Heartbeat {
        generation: u64,
        pid: u32,
        tick_count: u64,
        /// Sender wall-clock UNIX timestamp (ms); informational only — the
        /// supervisor judges staleness by its own arrival clock.
        monotonic_ms: u64,
    },
}

/// Direct Worker A (Old) <-> Worker B (New) transfer protocol over the anonymous socketpair.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum WorkerHandoffMsg {
    /// First message from Worker A pinning protocol & schema compatibility.
    Hello {
        magic: [u8; 8],
        schema_version: u32,
        protocol_version: i32,
        generation: u64,
        freeze_start_unix_ms: u64,
    },
    /// Listener sockets transferred via `SCM_RIGHTS` (`[game_listener, rcon_listener?]`).
    ListenerFds {
        has_game: bool,
        has_rcon: bool,
    },
    /// `memfd` (or unlinked temp file) FD carrying `lz4_flex`-compressed [`crate::HandoffSnapshotV1`].
    SnapshotBlob {
        uncompressed_len: u64,
        compressed_len: u64,
        crc32: u32,
    },
    /// Up to [`MAX_FDS_PER_BATCH`] live client TCP FDs transferred via `SCM_RIGHTS`.
    /// Order matches `conn_ids` 1:1.
    ClientFdBatch {
        conn_ids: Vec<u64>,
    },
    /// Marks completion of all listener, snapshot, and client FD transfers.
    EndOfTransfer {
        total_clients: usize,
    },
    /// Worker B acknowledgment after adopting all FDs and starting its tick loop.
    TakeoverAck {
        elapsed_ms: u64,
        adopted_players: usize,
    },
    /// Worker B rejected the handoff (e.g. schema/protocol mismatch) before commit.
    Reject {
        reason: String,
    },
}

/// Encode a control message into a length-prefixed JSON frame (`[u32 LE len][json]`).
pub fn encode_control_msg<T: Serialize>(msg: &T) -> anyhow::Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_CONTROL_FRAME_BYTES {
        anyhow::bail!(
            "control frame too large ({} > {} bytes)",
            body.len(),
            MAX_CONTROL_FRAME_BYTES
        );
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decode a JSON control message body (without the 4-byte length prefix).
pub fn decode_control_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> anyhow::Result<T> {
    if body.len() > MAX_CONTROL_FRAME_BYTES {
        anyhow::bail!(
            "control frame too large ({} > {} bytes)",
            body.len(),
            MAX_CONTROL_FRAME_BYTES
        );
    }
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_binary_override_field_is_decoded_and_never_retained() {
        // A pre-fix worker may still send `binary_override`. It must decode
        // (so the frame is not mistaken for a disconnect) but the path must
        // be dropped, never propagated to the supervisor's spawn decision.
        let legacy = br#"{"RequestHotRestart":{"binary_override":"/evil/beichenmc","caller":"op"}}"#;
        let decoded: WorkerToSupervisor = decode_control_body(legacy).unwrap();
        assert_eq!(
            decoded,
            WorkerToSupervisor::RequestHotRestart {
                caller: "op".into()
            }
        );
        let encoded = encode_control_msg(&decoded).unwrap();
        let body = String::from_utf8_lossy(&encoded[4..]);
        assert!(!body.contains("binary_override"), "re-encoded body: {body}");
        assert!(!body.contains("/evil/beichenmc"), "re-encoded body: {body}");
    }
}
