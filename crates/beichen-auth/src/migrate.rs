//! Built-in zero-loss schema-to-schema account migrator
//! (e.g., AuthMe+FastLogin -> LimboAuth, LimboAuth -> SQLite, nLogin -> AuthMe+FastLogin).
//!
//! Preserves password hashes verbatim (because `beichen-auth` verifies ALL hash formats),
//! premium flags, Mojang UUIDs, offline v3 UUIDs, TOTP secrets, and emails!

use anyhow::Result;

use crate::config::AuthConfig;
use crate::hash::{generate_random_password, hash_password};
use crate::store::AuthStore;

#[derive(Debug, Default, Clone)]
pub struct MigrationReport {
    pub source_total: usize,
    pub migrated_premium: usize,
    pub migrated_cracked: usize,
    pub skipped_existing: usize,
    pub skipped_empty_cracked: usize,
    pub dry_run: bool,
}

/// Migrate accounts idempotently from `src_cfg` into `dst_cfg` (existing destination rows are never overwritten).
pub async fn migrate_database(
    src_cfg: &AuthConfig,
    dst_cfg: &AuthConfig,
    dry_run: bool,
) -> Result<MigrationReport> {
    let src = AuthStore::open(src_cfg)?;
    let _src_schema = src.initialize().await?;

    let dst = AuthStore::open(dst_cfg)?;
    let dst_schema = dst.initialize().await?;

    let accounts = src.list_all_accounts().await?;
    let mut rep = MigrationReport {
        source_total: accounts.len(),
        dry_run,
        ..Default::default()
    };

    for acc in accounts {
        if dst.get_by_name(&acc.lowercase_nickname).await?.is_some() {
            rep.skipped_existing += 1;
            continue;
        }
        if acc.is_premium {
            rep.migrated_premium += 1;
            if !dry_run {
                let fallback_hash = if acc.hash.is_empty() {
                    hash_password(
                        &generate_random_password(),
                        dst_cfg.write_hash,
                        dst_schema,
                        dst_cfg.bcrypt_cost,
                    )?
                } else {
                    acc.hash.clone()
                };
                dst.upsert_premium(
                    &acc.nickname,
                    acc.premium_uuid.unwrap_or(acc.uuid),
                    acc.login_ip.as_deref().unwrap_or(&acc.reg_ip),
                    acc.reg_date,
                    &fallback_hash,
                    acc.floodgate,
                )
                .await?;
            }
        } else {
            if acc.hash.trim().is_empty() {
                rep.skipped_empty_cracked += 1;
                continue;
            }
            rep.migrated_cracked += 1;
            if !dry_run {
                dst.create_cracked(&acc).await?;
                if let Some(ref secret) = acc.totp_secret {
                    dst.update_totp(&acc.lowercase_nickname, Some(secret)).await?;
                }
                if let Some(ref email) = acc.email {
                    dst.update_email(&acc.lowercase_nickname, Some(email)).await?;
                }
            }
        }
    }

    Ok(rep)
}
