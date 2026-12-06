//! `beichen-bans` — Rust implementation of **AdvancedBan** working natively against
//! existing production `advancedban_db` (`Punishments` & `PunishmentHistory`) MariaDB/MySQL
//! databases, bundled SQLite, or in-memory storage.

pub mod config;
pub mod libertybans;
pub mod model;
pub mod service;
pub mod store;

pub use config::BansConfig;
pub use model::{
    format_duration_ms, ip_matches_cidr_or_exact, normalize_ab_uuid, now_millis, parse_duration_ms,
    Punishment, PunishmentType,
};
pub use service::{BanCheckResult, BanService, BanSyncEvent, PunishmentOutcome};
