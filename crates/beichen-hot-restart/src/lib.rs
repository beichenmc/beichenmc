//! Zero-drop live-connection hot restart for BeichenMC.
//!
//! Architecture overview (`docs/hot-restart.md`):
//! - **Supervisor (`supervisor`)**: thin resident PID 1 process (`beichenmc --supervise`)
//!   that spawns worker children, forwards console stdin and termination signals, and
//!   orchestrates overlapped standby boots (`SIGUSR2` or `/hotrestart`) with fail-closed
//!   rollback if the standby worker fails before `StandbyReady`.
//! - **Transport (`transport`)**: Linux/Unix `SCM_RIGHTS` batched FD passing (strictly
//!   `<= 200` FDs per `sendmsg`, under Linux `SCM_MAX_FD = 253`) plus `memfd_create`
//!   zero-copy snapshot transfer. Compiles cleanly as a no-op stub on non-Unix platforms.
//! - **Snapshot (`snapshot`)**: versioned, `lz4_flex`-compressed, CRC32-verified
//!   [`HandoffSnapshotV1`] carrying live crypto/framing state, `ServerCore` clocks/IDs,
//!   per-player Play state, `ChunkSender` tracking sets, `CustomBossEvents` UUIDs, and
//!   client UI/entity reconciliation shadows.

pub mod protocol;
pub mod snapshot;
pub mod supervisor;
pub mod transport;

pub use protocol::{
    HANDOFF_MAGIC, HANDOFF_SCHEMA_V1, SupervisorToWorker, WorkerHandoffMsg, WorkerToSupervisor,
};
pub use supervisor::{
    CrashBudget, SupervisorCommand, WorkerExitAction, backoff_delay, parse_supervisor_command,
};
pub use snapshot::{
    BossBarUuidEntry, Cfb8HalfSnapshot, ChunkSenderSnapshot, ClientInfoSnapshot, ConnHandoffMeta,
    MAX_PLUGIN_STATES, MAX_PLUGIN_STATES_TOTAL_BYTES, MAX_PLUGIN_STATE_BYTES, MAX_SNAPSHOT_VEC_COUNT,
    HandshakeSnapshot, HandoffSnapshotV1, KeepAliveSnapshot, MetaShadowSnapshot,
    PlayerHandoffSnapshot, PluginHotState, ProfilePropertySnapshot, ProfileSnapshot,
    ServerCoreSnapshot, TickRateSnapshot, Tier2ChunkSnapshot, Tier2EntityTreeSnapshot,
    Tier2LevelOverlay, Tier2RawEntityChunk, Tier2WorldOverlay, Tier2WorldTicksState,
    TrackingViewSnapshot, UiShadowSnapshot, UuidBytes, decode_snapshot, encode_snapshot,
};

/// Returns `true` on platforms where live FD handoff (`SCM_RIGHTS`) is supported.
#[inline]
pub const fn is_supported() -> bool {
    cfg!(unix)
}
