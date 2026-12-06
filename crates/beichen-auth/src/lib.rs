//! `beichen-auth` — 3-in-1 Rust port of **FastLogin + LimboAuth + AuthMe** designed for
//! `beichenmc-proxy` with native drop-in compatibility for existing production databases:
//!
//! - **AuthMeReloaded + FastLogin** (`authme` + `premium` tables, e.g. prod `authme_db`)
//! - **LimboAuth / VeloAuth** (`AUTH` table, e.g. `limboauth.AUTH`, `veloauth.AUTH`)
//! - **nLogin** (`nlogin` table)
//! - Standalone **AuthMe**, standalone **FastLogin**, bundled **SQLite**, and **Memory**
//!
//! All password hash formats (AuthMe `$SHA$`, BCrypt `$2a$/$2b$/$2y$`, Argon2id/i/d,
//! PBKDF2-HMAC-SHA256, `$MD5$`, `$SHA512$`, `$SHA256$`, plain hex) are verified automatically,
//! and RFC 6238 TOTP (2FA) works identically against `authme.totp` and `AUTH.TOTPTOKEN`.

pub mod config;
pub mod engine;
pub mod hash;
pub mod migrate;
pub mod mojang;
pub mod store;
pub mod totp;

pub use config::{
    ip_matches_pattern, load_welcome_templates, render_welcome_lines, AuthConfig, AuthMode,
    AuthSchema, FloodgatePolicy, LimboBossBarColor, LimboBossBarOverlay, WelcomeContext,
    WriteHashKind,
};
pub use engine::{AuthCmdResult, BeichenAuth, LoginDecision, PasswordLoginOutcome};
pub use migrate::{migrate_database, MigrationReport};
pub use mojang::MojangLookup;
pub use store::{offline_uuid, parse_mc_uuid, AuthAccount};
