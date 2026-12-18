//! AdvancedBan punishment model, human-readable duration parsing & formatting.

use std::fmt;
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};

/// Exact `punishmentType` enum values stored in `advancedban_db.Punishments` & `PunishmentHistory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PunishmentType {
    Ban,
    TempBan,
    IpBan,
    TempIpBan,
    Mute,
    TempMute,
    Warning,
    TempWarning,
    Kick,
    /// Staff moderation note (`/note <player> <text>`, never kicks/bans/mutes).
    Note,
}

impl PunishmentType {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Ban => "BAN",
            Self::TempBan => "TEMP_BAN",
            Self::IpBan => "IP_BAN",
            Self::TempIpBan => "TEMP_IP_BAN",
            Self::Mute => "MUTE",
            Self::TempMute => "TEMP_MUTE",
            Self::Warning => "WARNING",
            Self::TempWarning => "TEMP_WARNING",
            Self::Kick => "KICK",
            Self::Note => "NOTE",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "BAN" => Some(Self::Ban),
            "TEMP_BAN" => Some(Self::TempBan),
            "IP_BAN" => Some(Self::IpBan),
            "TEMP_IP_BAN" => Some(Self::TempIpBan),
            "MUTE" => Some(Self::Mute),
            "TEMP_MUTE" => Some(Self::TempMute),
            "WARNING" => Some(Self::Warning),
            "TEMP_WARNING" => Some(Self::TempWarning),
            "KICK" => Some(Self::Kick),
            "NOTE" => Some(Self::Note),
            _ => None,
        }
    }

    pub fn is_ban(self) -> bool {
        matches!(self, Self::Ban | Self::TempBan | Self::IpBan | Self::TempIpBan)
    }

    pub fn is_ip_ban(self) -> bool {
        matches!(self, Self::IpBan | Self::TempIpBan)
    }

    pub fn is_mute(self) -> bool {
        matches!(self, Self::Mute | Self::TempMute)
    }

    pub fn is_warning(self) -> bool {
        matches!(self, Self::Warning | Self::TempWarning)
    }

    pub fn is_note(self) -> bool {
        matches!(self, Self::Note)
    }

    pub fn is_temp(self) -> bool {
        matches!(
            self,
            Self::TempBan | Self::TempIpBan | Self::TempMute | Self::TempWarning
        )
    }

    /// Whether this punishment type lives in the active `Punishments` table (KICK is history-only).
    pub fn persists_in_active_table(self) -> bool {
        !matches!(self, Self::Kick)
    }
}

impl fmt::Display for PunishmentType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

/// One row from `Punishments` or `PunishmentHistory`.
#[derive(Debug, Clone)]
pub struct Punishment {
    pub id: i32,
    pub name: String,
    /// AdvancedBan `varchar(35)`: 32-char undashed hex UUID for players, or IP address for IP bans.
    pub uuid: String,
    pub reason: String,
    pub operator: String,
    pub punishment_type: PunishmentType,
    /// Epoch milliseconds when issued.
    pub start: i64,
    /// `-1` for permanent punishments, or epoch milliseconds when punishment expires.
    pub end: i64,
    /// Optional time-layout name (`#Layout`).
    pub calculation: Option<String>,
}

impl Punishment {
    pub fn is_permanent(&self) -> bool {
        self.end < 0 || !self.punishment_type.is_temp()
    }

    /// True if expired at `now_ms`. Gracefully handles AdvancedBan's historical rows where `end <= start`!
    pub fn is_expired(&self, now_ms: i64) -> bool {
        if self.end == -1 {
            return false;
        }
        if self.end <= 0 {
            return !self.is_permanent();
        }
        now_ms >= self.end
    }

    pub fn remaining_ms(&self, now_ms: i64) -> Option<i64> {
        if self.end == -1 {
            None
        } else {
            Some((self.end - now_ms).max(0))
        }
    }

    /// Format a bilingual Spanish + English ban/kick disconnect screen (supporting custom templates!).
    pub fn format_ban_screen_with(
        &self,
        now_ms: i64,
        prefix: &str,
        template: Option<&str>,
    ) -> String {
        let duration = match self.remaining_ms(now_ms) {
            None => "Permanente / Permanent".to_owned(),
            Some(ms) => format_duration_ms(ms),
        };
        let kind = if self.punishment_type.is_ip_ban() {
            "IP Baneada / IP Banned"
        } else {
            "Cuenta Baneada / Account Banned"
        };
        if let Some(tpl) = template {
            return tpl
                .replace("{PREFIX}", prefix)
                .replace("{KIND}", kind)
                .replace("{REASON}", &self.reason)
                .replace("{OPERATOR}", &self.operator)
                .replace("{DURATION}", &duration)
                .replace("{ID}", &self.id.to_string())
                .replace("{TYPE}", self.punishment_type.as_db_str())
                .replace("{PLAYER}", &self.name);
        }
        format!(
            "&c&l北辰 &8» &c{kind}\n\n\
             &cRazón / Reason &8» &7{}\n\
             &cPor / By &8» &e{}\n\
             &cDuración restante / Remaining &8» &e{}\n\
             &cID &8» &8#&f{}",
            self.reason, self.operator, duration, self.id
        )
    }

    /// Format a bilingual Spanish + English ban/kick disconnect screen.
    pub fn format_ban_screen(&self, now_ms: i64) -> String {
        self.format_ban_screen_with(now_ms, "[北辰]", None)
    }

    /// Format a bilingual mute refusal message (supporting custom templates!).
    pub fn format_mute_notice_with(
        &self,
        now_ms: i64,
        prefix: &str,
        template: Option<&str>,
    ) -> String {
        let duration = match self.remaining_ms(now_ms) {
            None => "Permanente".to_owned(),
            Some(ms) => format_duration_ms(ms),
        };
        if let Some(tpl) = template {
            return tpl
                .replace("{PREFIX}", prefix)
                .replace("{REASON}", &self.reason)
                .replace("{OPERATOR}", &self.operator)
                .replace("{DURATION}", &duration)
                .replace("{ID}", &self.id.to_string())
                .replace("{TYPE}", self.punishment_type.as_db_str())
                .replace("{PLAYER}", &self.name);
        }
        format!(
            "&c{prefix} &7Estás silenciado &8(&e{duration}&8) &8— &cRazón &8» &7{} &8(&7Por &e{}&8, &7ID &f#{}&8)",
            self.reason, self.operator, self.id
        )
    }

    /// Format a bilingual mute refusal message for chat or blocked commands.
    pub fn format_mute_notice(&self, now_ms: i64) -> String {
        self.format_mute_notice_with(now_ms, "[北辰]", None)
    }
}

/// Canonicalize IPv4-mapped IPv6 (`::ffff:a.b.c.d`) to `IpAddr::V4(a.b.c.d)`.
#[inline]
pub fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    ip.to_canonical()
}

/// Canonicalize a CIDR `(net, prefix)` pair, collapsing `::ffff:a.b.c.d/96..=128` to IPv4 CIDR.
fn canonicalize_cidr(net: IpAddr, prefix: u32) -> Option<(IpAddr, u32)> {
    match net {
        IpAddr::V4(v4) if prefix <= 32 => Some((IpAddr::V4(v4), prefix)),
        IpAddr::V6(v6) if prefix <= 128 => {
            if let Some(v4) = v6.to_ipv4_mapped()
                && prefix >= 96
            {
                return Some((IpAddr::V4(v4), prefix - 96));
            }
            Some((IpAddr::V6(v6), prefix))
        }
        _ => None,
    }
}

/// Match an `IpAddr` against an exact IP string or an IPv4/IPv6 CIDR range (`"198.51.100.0/24"`),
/// canonicalizing IPv4-mapped IPv6 (`::ffff:a.b.c.d`) on both sides.
pub fn ip_matches_cidr_or_exact(ip: IpAddr, raw: &str) -> bool {
    let ip = canonicalize_ip(ip);
    let s = raw.trim();
    if let Ok(exact) = s.parse::<IpAddr>() {
        return canonicalize_ip(exact) == ip;
    }
    let Some((net_s, pref_s)) = s.split_once('/') else {
        return false;
    };
    let (Ok(net_raw), Ok(prefix_raw)) =
        (net_s.trim().parse::<IpAddr>(), pref_s.trim().parse::<u32>())
    else {
        return false;
    };
    let Some((net, prefix)) = canonicalize_cidr(net_raw, prefix_raw) else {
        return false;
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) if prefix <= 32 => {
            if prefix == 0 {
                true
            } else {
                let mask = u32::MAX << (32 - prefix);
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
        }
        (IpAddr::V6(a), IpAddr::V6(b)) if prefix <= 128 => {
            if prefix == 0 {
                true
            } else {
                let mask = u128::MAX << (128 - prefix);
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
        }
        _ => false,
    }
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// Normalize a player UUID, IP address, or CIDR range for storage/lookup:
/// - Valid UUID (dashed or undashed) -> 32-char lowercase undashed hex (`uuid.simple()`).
/// - Valid IP address -> canonical RFC 5952 string (IPv4-mapped IPv6 collapsed to IPv4, never truncated).
/// - Valid CIDR range -> canonical `<ip>/<prefix>` (never silently truncated into colliding prefixes).
/// - Other identifier -> trimmed lowercase string (capped at 45 chars).
pub fn normalize_ab_uuid(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(u) = uuid::Uuid::parse_str(trimmed) {
        return u.simple().to_string();
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return canonicalize_ip(ip).to_string();
    }
    if let Some((net_s, pref_s)) = trimmed.split_once('/')
        && let (Ok(net_raw), Ok(pref_raw)) =
            (net_s.trim().parse::<IpAddr>(), pref_s.trim().parse::<u32>())
        && let Some((net, pref)) = canonicalize_cidr(net_raw, pref_raw)
    {
        return format!("{net}/{pref}");
    }
    trimmed.to_ascii_lowercase().chars().take(45).collect()
}

/// Parse AdvancedBan durations (`30s`, `10m`, `2h`, `7d`, `2w`, `1mo`, `1y`, combined `1d12h30m`, or `perma`).
/// Returns `Ok(None)` for `"perma"` / `"permanent"`, `Ok(Some(ms))` for finite durations.
pub fn parse_duration_ms(input: &str) -> Result<Option<i64>> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err(anyhow!("duración vacía"));
    }
    if matches!(s.as_str(), "perma" | "permanent" | "perm" | "inf") {
        return Ok(None);
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_ms: i64 = 0;
    let mut parsed_any = false;

    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return Err(anyhow!("duración inválida {input} (ejemplos: 10m, 2h, 7d, 1mo)"));
        }
        let val: i64 = s[num_start..i]
            .parse()
            .map_err(|_| anyhow!("número inválido en {input}"))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = &s[unit_start..i];
        let mult_secs: i64 = match unit {
            "s" | "sec" | "secs" => 1,
            "m" | "min" | "mins" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600,
            "d" | "day" | "days" => 86_400,
            "w" | "wk" | "week" | "weeks" => 604_800,
            "mo" | "mon" | "month" | "months" => 2_592_000, // 30d (AdvancedBan standard)
            "y" | "yr" | "year" | "years" => 31_536_000,    // 365d
            _ => return Err(anyhow!("unidad de tiempo desconocida {unit} en {input}")),
        };
        total_ms = total_ms.saturating_add(val.saturating_mul(mult_secs).saturating_mul(1000));
        parsed_any = true;
    }

    if !parsed_any || total_ms <= 0 {
        return Err(anyhow!("la duración debe ser mayor a 0 ({input})"));
    }
    Ok(Some(total_ms))
}

/// Format milliseconds into compact human-readable Spanish/universal duration (`2d 4h 15m 10s`).
pub fn format_duration_ms(ms: i64) -> String {
    let mut secs = (ms.max(0) + 999) / 1000;
    if secs == 0 {
        return "0s".to_owned();
    }
    let days = secs / 86_400;
    secs %= 86_400;
    let hours = secs / 3_600;
    secs %= 3_600;
    let mins = secs / 60;
    secs %= 60;

    let mut parts = Vec::with_capacity(4);
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if secs > 0 || parts.is_empty() {
        parts.push(format!("{secs}s"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_advancedban_durations() {
        assert_eq!(parse_duration_ms("30s").unwrap(), Some(30_000));
        assert_eq!(parse_duration_ms("10m").unwrap(), Some(600_000));
        assert_eq!(parse_duration_ms("2h").unwrap(), Some(7_200_000));
        assert_eq!(parse_duration_ms("7d").unwrap(), Some(604_800_000));
        assert_eq!(parse_duration_ms("2w").unwrap(), Some(1_209_600_000));
        assert_eq!(parse_duration_ms("1mo").unwrap(), Some(2_592_000_000));
        assert_eq!(parse_duration_ms("1d12h30m").unwrap(), Some((86_400 + 43_200 + 1_800) * 1000));
        assert_eq!(parse_duration_ms("perma").unwrap(), None);
        assert!(parse_duration_ms("0s").is_err());
        assert!(parse_duration_ms("abc").is_err());

        assert_eq!(format_duration_ms((86_400 + 7_200 + 180 + 5) * 1000), "1d 2h 3m 5s");
    }

    #[test]
    fn normalizes_uuid_to_32_char_undashed_fitting_varchar35() {
        let norm = normalize_ab_uuid("069a79f4-44e9-4726-a5be-fca90e38aaf5");
        assert_eq!(norm, "069a79f444e94726a5befca90e38aaf5");
        assert!(norm.len() <= 35);
        assert_eq!(normalize_ab_uuid("198.51.100.42"), "198.51.100.42");
        assert_eq!(normalize_ab_uuid("::ffff:198.51.100.42"), "198.51.100.42");
        let full_v6 = "2001:db8:1111:2222:3333:4444:5555:6666";
        assert_eq!(normalize_ab_uuid(full_v6), full_v6);
        let full_cidr = "2001:db8:1111:2222:3333:4444:5555:6666/128";
        assert_eq!(normalize_ab_uuid(full_cidr), full_cidr);
    }

    #[test]
    fn ipv4_mapped_ipv6_matches_ipv4_exact_and_cidr() {
        let mapped: IpAddr = "::ffff:198.51.100.42".parse().unwrap();
        let v4: IpAddr = "198.51.100.42".parse().unwrap();
        assert!(ip_matches_cidr_or_exact(mapped, "198.51.100.42"));
        assert!(ip_matches_cidr_or_exact(mapped, "198.51.100.0/24"));
        assert!(ip_matches_cidr_or_exact(v4, "::ffff:198.51.100.42"));
        assert!(ip_matches_cidr_or_exact(v4, "::ffff:198.51.100.0/120"));
        assert!(!ip_matches_cidr_or_exact(mapped, "198.51.101.0/24"));
    }
}
