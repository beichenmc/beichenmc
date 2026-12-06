//! Native LibertyBans 1.x (`libertybans_*`) MySQL/MariaDB storage adapter.
//!
//! Matches the exact production LibertyBans MariaDB schema (`libertybans_simple_bans`,
//! `libertybans_simple_mutes`, `libertybans_simple_warns`, `libertybans_simple_active`,
//! `libertybans_simple_history`, `libertybans_bans`, `libertybans_mutes`, `libertybans_names`,
//! `libertybans_latest_names`) where:
//! - `type`: `0 = BAN`, `1 = MUTE`, `2 = WARN`, `3 = KICK`
//! - `victim_type`: `0 = UUID`, `1 = ADDRESS`, `2 = COMPOSITE (UUID + ADDRESS)`
//! - `start` / `end`: Unix epoch **seconds** (`end == 0` means permanent)
//! - `victim_uuid` / `operator`: `BINARY(16)` (all-zero = unset/Console)
//! - `victim_address`: `VARBINARY(16)` (4 bytes IPv4 or 16 bytes IPv6; `0.0.0.0` = unset)

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use anyhow::{Context, Result};
use mysql_async::prelude::Queryable;
use mysql_async::{Opts, Pool};
use uuid::Uuid;

use crate::model::{Punishment, PunishmentType};

type LbRow = (
    i64,             // id
    i16,             // type (0=ban, 1=mute, 2=warn, 3=kick)
    i16,             // victim_type (0=uuid, 1=addr, 2=composite)
    Vec<u8>,         // victim_uuid (16 bytes)
    Vec<u8>,         // victim_address (4 or 16 bytes)
    Vec<u8>,         // operator (16 bytes)
    String,          // reason
    i64,             // start (unix secs)
    i64,             // end (unix secs; 0 = permanent)
    Option<String>,  // victim_name (from latest_names join)
    Option<String>,  // operator_name (from latest_names join)
);

fn sanitize_prefix(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if clean.is_empty() {
        "libertybans_".to_owned()
    } else {
        clean
    }
}

fn ip_to_bytes(ip: IpAddr) -> Vec<u8> {
    match ip.to_canonical() {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => v6.octets().to_vec(),
    }
}

fn bytes_to_ip(b: &[u8]) -> Option<IpAddr> {
    match b.len() {
        4 => {
            let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
            (!ip.is_unspecified()).then_some(IpAddr::V4(ip))
        }
        16 => {
            let arr: [u8; 16] = b.try_into().ok()?;
            let ip = IpAddr::V6(Ipv6Addr::from(arr)).to_canonical();
            (!ip.is_unspecified()).then_some(ip)
        }
        _ => None,
    }
}

/// Build sanitized lookup predicates for LibertyBans active ban queries:
/// - Omits nil UUID and unspecified IP (`0.0.0.0` / `::`) so unset LibertyBans sentinels never match.
/// - Canonicalizes IPv4-mapped IPv6 (`::ffff:a.b.c.d`) to 4-byte IPv4.
pub(crate) fn active_ban_lookup_predicates(
    uuid: Uuid,
    resolved_uuids: &[Uuid],
    ip: IpAddr,
) -> (Vec<Uuid>, Option<Vec<u8>>) {
    let mut uuids = Vec::new();
    if !uuid.is_nil() {
        uuids.push(uuid);
    }
    for &u in resolved_uuids {
        if !u.is_nil() && !uuids.contains(&u) {
            uuids.push(u);
        }
    }
    let canon_ip = ip.to_canonical();
    let ip_bytes = (!canon_ip.is_unspecified()).then(|| ip_to_bytes(canon_ip));
    (uuids, ip_bytes)
}

fn bytes_to_uuid(b: &[u8]) -> Option<Uuid> {
    if b.len() != 16 || b.iter().all(|&x| x == 0) {
        return None;
    }
    let arr: [u8; 16] = b.try_into().ok()?;
    Some(Uuid::from_bytes(arr))
}

fn secs_to_end_ms(end_secs: i64) -> i64 {
    if end_secs <= 0 {
        -1
    } else {
        end_secs.saturating_mul(1000)
    }
}

fn row_to_punishment(row: LbRow) -> Option<Punishment> {
    let (id, ptype_num, vtype, vuuid_b, vaddr_b, op_b, reason, start_s, end_s, vname, op_name) =
        row;
    let is_temp = end_s > 0;
    let is_addr = vtype == 1 || vtype == 2;
    let ptype = match ptype_num {
        0 => match (is_addr, is_temp) {
            (true, true) => PunishmentType::TempIpBan,
            (true, false) => PunishmentType::IpBan,
            (false, true) => PunishmentType::TempBan,
            (false, false) => PunishmentType::Ban,
        },
        1 => {
            if is_temp {
                PunishmentType::TempMute
            } else {
                PunishmentType::Mute
            }
        }
        2 => {
            if is_temp {
                PunishmentType::TempWarning
            } else {
                PunishmentType::Warning
            }
        }
        3 => PunishmentType::Kick,
        _ => return None,
    };

    let uuid_str = if is_addr {
        bytes_to_ip(&vaddr_b)
            .map(|ip| ip.to_string())
            .or_else(|| bytes_to_uuid(&vuuid_b).map(|u| u.simple().to_string()))
            .unwrap_or_default()
    } else {
        bytes_to_uuid(&vuuid_b)
            .map(|u| u.simple().to_string())
            .unwrap_or_default()
    };

    let name = vname.filter(|s| !s.is_empty()).unwrap_or_else(|| uuid_str.clone());
    let operator = if op_b.iter().all(|&x| x == 0) {
        "Console".to_owned()
    } else {
        op_name
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Staff".to_owned())
    };

    Some(Punishment {
        id: id.min(i32::MAX as i64) as i32,
        name,
        uuid: uuid_str,
        reason,
        operator,
        punishment_type: ptype,
        start: start_s.saturating_mul(1000),
        end: secs_to_end_ms(end_s),
        calculation: Some("LibertyBans".to_owned()),
    })
}

pub struct LibertyBansStore {
    pool: Pool,
    prefix: String,
}

impl LibertyBansStore {
    pub fn open(url: &str, table_prefix: &str) -> Result<Self> {
        let norm = url
            .strip_prefix("mariadb://")
            .map(|rest| format!("mysql://{rest}"))
            .unwrap_or_else(|| url.to_owned());
        let opts = Opts::from_url(&norm).context("invalid LibertyBans MySQL URL")?;
        Ok(Self {
            pool: Pool::new(opts),
            prefix: sanitize_prefix(table_prefix),
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        let mut conn = self.pool.get_conn().await?;
        let bans: Option<i64> = conn
            .query_first(format!("SELECT COUNT(*) FROM `{p}bans`", p = self.prefix))
            .await
            .unwrap_or(None);
        let mutes: Option<i64> = conn
            .query_first(format!("SELECT COUNT(*) FROM `{p}mutes`", p = self.prefix))
            .await
            .unwrap_or(None);
        tracing::info!(
            prefix = %self.prefix,
            active_bans = bans.unwrap_or(0),
            active_mutes = mutes.unwrap_or(0),
            "LibertyBans secondary MySQL storage connected"
        );
        Ok(())
    }

    async fn resolve_uuids_by_name(&self, conn: &mut mysql_async::Conn, name: &str) -> Vec<Uuid> {
        if name.is_empty() {
            return Vec::new();
        }
        let sql = format!(
            "SELECT DISTINCT uuid FROM `{p}names` WHERE lower_name = ?",
            p = self.prefix
        );
        let rows: Vec<Vec<u8>> = conn
            .exec(sql, (name.to_ascii_lowercase(),))
            .await
            .unwrap_or_default();
        rows.into_iter().filter_map(|b| bytes_to_uuid(&b)).collect()
    }

    /// Check `libertybans_simple_bans` for any active ban matching non-nil `uuid`, non-unspecified `ip`, or `username`!
    pub async fn find_active_ban(
        &self,
        username: &str,
        uuid: Uuid,
        ip: IpAddr,
        now_secs: i64,
    ) -> Result<Option<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let resolved = self.resolve_uuids_by_name(&mut conn, username).await;
        let (uuids, ip_bytes) = active_ban_lookup_predicates(uuid, &resolved, ip);
        if uuids.is_empty() && ip_bytes.is_none() {
            return Ok(None);
        }
        let p = &self.prefix;

        for u in uuids {
            let sql = format!(
                "SELECT b.id, b.type, b.victim_type, b.victim_uuid, b.victim_address, b.operator, \
                        b.reason, b.start, b.end, vn.name, oname.name \
                 FROM `{p}simple_bans` b \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = b.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = b.operator \
                 WHERE b.victim_uuid = ? \
                   AND (b.end = 0 OR b.end > ?) \
                 ORDER BY b.id DESC LIMIT 1"
            );
            if let Some(row) = conn
                .exec_first::<LbRow, _, _>(sql, (u.as_bytes().to_vec(), now_secs))
                .await?
                && let Some(pun) = row_to_punishment(row)
            {
                return Ok(Some(pun));
            }
        }

        if let Some(addr_bytes) = ip_bytes {
            let sql = format!(
                "SELECT b.id, b.type, b.victim_type, b.victim_uuid, b.victim_address, b.operator, \
                        b.reason, b.start, b.end, vn.name, oname.name \
                 FROM `{p}simple_bans` b \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = b.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = b.operator \
                 WHERE b.victim_address = ? \
                   AND (b.end = 0 OR b.end > ?) \
                 ORDER BY b.id DESC LIMIT 1"
            );
            if let Some(row) = conn
                .exec_first::<LbRow, _, _>(sql, (addr_bytes, now_secs))
                .await?
                && let Some(pun) = row_to_punishment(row)
            {
                return Ok(Some(pun));
            }
        }
        Ok(None)
    }

    /// Check `libertybans_simple_mutes` for any active mute matching non-nil `uuid` or `username`!
    pub async fn find_active_mute(
        &self,
        username: &str,
        uuid: Uuid,
        now_secs: i64,
    ) -> Result<Option<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let resolved = self.resolve_uuids_by_name(&mut conn, username).await;
        let (uuids, _) =
            active_ban_lookup_predicates(uuid, &resolved, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let p = &self.prefix;
        for u in uuids {
            let sql = format!(
                "SELECT m.id, m.type, m.victim_type, m.victim_uuid, m.victim_address, m.operator, \
                        m.reason, m.start, m.end, vn.name, oname.name \
                 FROM `{p}simple_mutes` m \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = m.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = m.operator \
                 WHERE m.victim_uuid = ? AND (m.end = 0 OR m.end > ?) \
                 ORDER BY m.id DESC LIMIT 1"
            );
            if let Some(row) = conn
                .exec_first::<LbRow, _, _>(sql, (u.as_bytes().to_vec(), now_secs))
                .await?
                && let Some(pun) = row_to_punishment(row)
            {
                return Ok(Some(pun));
            }
        }
        Ok(None)
    }

    /// Remove active LibertyBans bans matching `target` (UUID, IP, or username) when `/unban` runs!
    pub async fn unban(&self, target: &str, uuid: Option<Uuid>) -> Result<usize> {
        self.delete_active_category(target, uuid, "bans").await
    }

    /// Remove active LibertyBans mutes matching `target` when `/unmute` runs!
    pub async fn unmute(&self, target: &str, uuid: Option<Uuid>) -> Result<usize> {
        self.delete_active_category(target, uuid, "mutes").await
    }

    async fn delete_active_category(
        &self,
        target: &str,
        uuid: Option<Uuid>,
        table_suffix: &str,
    ) -> Result<usize> {
        let mut conn = self.pool.get_conn().await?;
        let p = &self.prefix;
        let mut total = 0usize;

        if let Ok(ip) = target.trim().parse::<IpAddr>()
            && !ip.to_canonical().is_unspecified()
        {
            let sql = format!(
                "DELETE t FROM `{p}{table_suffix}` t \
                 INNER JOIN `{p}victims` v ON v.id = t.victim \
                 WHERE v.address = ?"
            );
            conn.exec_drop(sql, (ip_to_bytes(ip),)).await?;
            total += conn.affected_rows() as usize;
        }

        let mut uuids: Vec<Uuid> = uuid.into_iter().filter(|u| !u.is_nil()).collect();
        if let Ok(u) = Uuid::parse_str(target.trim())
            && !uuids.contains(&u)
        {
            uuids.push(u);
        }
        for u in self.resolve_uuids_by_name(&mut conn, target).await {
            if !uuids.contains(&u) {
                uuids.push(u);
            }
        }
        for u in uuids {
            let sql = format!(
                "DELETE t FROM `{p}{table_suffix}` t \
                 INNER JOIN `{p}victims` v ON v.id = t.victim \
                 WHERE v.uuid = ?"
            );
            conn.exec_drop(sql, (u.as_bytes().to_vec(),)).await?;
            total += conn.affected_rows() as usize;
        }
        Ok(total)
    }

    /// Fetch active punishments from `libertybans_simple_active` for `/check`.
    pub async fn find_active_for(
        &self,
        target: &str,
        uuid: Option<Uuid>,
        ip: Option<IpAddr>,
        now_secs: i64,
    ) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let mut uuids: Vec<Uuid> = uuid.into_iter().filter(|u| !u.is_nil()).collect();
        for u in self.resolve_uuids_by_name(&mut conn, target).await {
            if !u.is_nil() && !uuids.contains(&u) {
                uuids.push(u);
            }
        }
        let p = &self.prefix;
        let mut out = Vec::new();
        for u in uuids {
            let sql = format!(
                "SELECT a.id, a.type, a.victim_type, a.victim_uuid, a.victim_address, a.operator, \
                        a.reason, a.start, a.end, vn.name, oname.name \
                 FROM `{p}simple_active` a \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = a.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = a.operator \
                 WHERE a.victim_uuid = ? AND (a.end = 0 OR a.end > ?) \
                 ORDER BY a.id DESC LIMIT 20"
            );
            let rows: Vec<LbRow> = conn.exec(sql, (u.as_bytes().to_vec(), now_secs)).await?;
            out.extend(rows.into_iter().filter_map(row_to_punishment));
        }
        if let Some(addr) = ip.map(|a| a.to_canonical()).filter(|a| !a.is_unspecified()) {
            let sql = format!(
                "SELECT a.id, a.type, a.victim_type, a.victim_uuid, a.victim_address, a.operator, \
                        a.reason, a.start, a.end, vn.name, oname.name \
                 FROM `{p}simple_active` a \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = a.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = a.operator \
                 WHERE a.victim_address = ? AND (a.end = 0 OR a.end > ?) \
                 ORDER BY a.id DESC LIMIT 20"
            );
            let rows: Vec<LbRow> = conn.exec(sql, (ip_to_bytes(addr), now_secs)).await?;
            for pun in rows.into_iter().filter_map(row_to_punishment) {
                if !out.iter().any(|x| x.id == pun.id) {
                    out.push(pun);
                }
            }
        }
        Ok(out)
    }

    /// Fetch historical punishments from `libertybans_simple_history` for `/history`.
    pub async fn history(
        &self,
        target: &str,
        uuid: Option<Uuid>,
        limit: usize,
    ) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let mut uuids: Vec<Uuid> = uuid.into_iter().collect();
        for u in self.resolve_uuids_by_name(&mut conn, target).await {
            if !uuids.contains(&u) {
                uuids.push(u);
            }
        }
        let p = &self.prefix;
        let mut out = Vec::new();
        for u in uuids {
            let sql = format!(
                "SELECT h.id, h.type, h.victim_type, h.victim_uuid, h.victim_address, h.operator, \
                        h.reason, h.start, h.end, vn.name, oname.name \
                 FROM `{p}simple_history` h \
                 LEFT JOIN `{p}latest_names` vn ON vn.uuid = h.victim_uuid \
                 LEFT JOIN `{p}latest_names` oname ON oname.uuid = h.operator \
                 WHERE h.victim_uuid = ? \
                 ORDER BY h.id DESC LIMIT {limit}"
            );
            let rows: Vec<LbRow> = conn.exec(sql, (u.as_bytes().to_vec(),)).await?;
            out.extend(rows.into_iter().filter_map(row_to_punishment));
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.start));
        out.truncate(limit);
        Ok(out)
    }

    /// List active bans from `libertybans_simple_bans` for `/banlist`.
    pub async fn list_active_bans(&self, limit: usize, now_secs: i64) -> Result<Vec<Punishment>> {
        let mut conn = self.pool.get_conn().await?;
        let p = &self.prefix;
        let sql = format!(
            "SELECT b.id, b.type, b.victim_type, b.victim_uuid, b.victim_address, b.operator, \
                    b.reason, b.start, b.end, vn.name, oname.name \
             FROM `{p}simple_bans` b \
             LEFT JOIN `{p}latest_names` vn ON vn.uuid = b.victim_uuid \
             LEFT JOIN `{p}latest_names` oname ON oname.uuid = b.operator \
             WHERE b.end = 0 OR b.end > ? \
             ORDER BY b.id DESC LIMIT {limit}"
        );
        let rows: Vec<LbRow> = conn.exec(sql, (now_secs,)).await?;
        Ok(rows.into_iter().filter_map(row_to_punishment).collect())
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_ban_lookup_omits_nil_uuid_and_unspecified_ip() {
        let (uuids, ip_b) = active_ban_lookup_predicates(
            Uuid::nil(),
            &[],
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        );
        assert!(uuids.is_empty());
        assert!(ip_b.is_none());

        let (uuids2, ip_b2) = active_ban_lookup_predicates(
            Uuid::nil(),
            &[],
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        );
        assert!(uuids2.is_empty());
        assert!(ip_b2.is_none());

        let (_, mapped_unspec) = active_ban_lookup_predicates(
            Uuid::nil(),
            &[],
            "::ffff:0.0.0.0".parse().unwrap(),
        );
        assert!(mapped_unspec.is_none());

        let real_u = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let (uuids3, mapped_real) = active_ban_lookup_predicates(
            real_u,
            &[Uuid::nil(), real_u],
            "::ffff:198.51.100.7".parse().unwrap(),
        );
        assert_eq!(uuids3, vec![real_u]);
        assert_eq!(mapped_real, Some(vec![198, 51, 100, 7]));
    }
}
