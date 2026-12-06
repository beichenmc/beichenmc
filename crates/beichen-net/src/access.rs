//! Ban and whitelist stores in vanilla's JSON files: `banned-players.json`,
//! `banned-ips.json`, `whitelist.json` (`UserBanList`, `IpBanList`,
//! `UserWhiteList`, `StoredUserList.save`).
//!
//! The login gate is `PlayerList.canPlayerLogin` (PlayerList):
//! a player ban first, then the whitelist, then an IP ban. Ops bypass the
//! whitelist (`isWhiteListed`). Bans created here never expire (`forever`);
//! an entry whose `expires` is a date is kept and treated as active.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const BANNED_PLAYERS: &str = "banned-players.json";
pub const BANNED_IPS: &str = "banned-ips.json";
pub const WHITELIST: &str = "whitelist.json";
/// `BanListEntry.EXPIRES_NEVER` (BanListEntry).
pub const EXPIRES_NEVER: &str = "forever";
/// `BanListEntry`'s default reason (`multiplayer.disconnect.banned.reason.default`).
pub const DEFAULT_BAN_REASON: &str = "Banned by an operator.";

/// One `banned-players.json` element (`UserBanListEntry`, BanListEntry).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerBan {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub source: String,
    #[serde(default = "forever")]
    pub expires: String,
    #[serde(default)]
    pub reason: String,
}

/// One `banned-ips.json` element (`IpBanListEntry`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IpBan {
    pub ip: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub source: String,
    #[serde(default = "forever")]
    pub expires: String,
    #[serde(default)]
    pub reason: String,
}

/// One `whitelist.json` element (`UserWhiteListEntry`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WhiteEntry {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
}

fn forever() -> String {
    EXPIRES_NEVER.to_string()
}

#[derive(Default)]
struct Lists {
    players: Vec<PlayerBan>,
    ips: Vec<IpBan>,
    whitelist: Vec<WhiteEntry>,
    whitelist_enabled: bool,
}

/// The shared ban/whitelist state, written through to the vanilla JSON files.
pub struct AccessControl {
    /// Server directory the JSON files live in; `None` keeps the state in memory only.
    dir: Option<PathBuf>,
    /// The `server.properties` `white-list` is persisted into (`/whitelist
    /// on|off`); `None` keeps the flag in memory only.
    server_properties: Option<PathBuf>,
    lists: RwLock<Lists>,
    /// Serialises file writes against the in-memory update.
    write: Mutex<()>,
}

impl AccessControl {
    /// Load the three files from `dir`. A missing file is an empty list; a
    /// malformed one is logged and treated as empty (as `OpsFile::load` does).
    pub fn load(dir: &Path, whitelist_enabled: bool) -> Self {
        let lists = Lists {
            players: read_list(&dir.join(BANNED_PLAYERS)),
            ips: read_list(&dir.join(BANNED_IPS)),
            whitelist: read_list(&dir.join(WHITELIST)),
            whitelist_enabled,
        };
        AccessControl {
            dir: Some(dir.to_path_buf()),
            server_properties: None,
            lists: RwLock::new(lists),
            write: Mutex::new(()),
        }
    }

    /// Point `white-list` persistence at a `server.properties` file
    /// (`/whitelist on|off` rewrites the key there, the way vanilla's
    /// `setUsingWhitelist` persists it).
    pub fn with_server_properties(self, path: &Path) -> Self {
        AccessControl { server_properties: Some(path.to_path_buf()), ..self }
    }

    /// No files: the lists start empty and changes stay in memory (tests, and the
    /// placeholder until `main` installs the loaded store).
    pub fn in_memory() -> Self {
        AccessControl {
            dir: None,
            server_properties: None,
            lists: RwLock::new(Lists::default()),
            write: Mutex::new(()),
        }
    }

    /// Re-read the lists from disk (`whitelist reload`, `WhiteList.reload`).
    pub fn reload_whitelist(&self) {
        let Some(dir) = &self.dir else { return };
        let fresh: Vec<WhiteEntry> = read_list(&dir.join(WHITELIST));
        if let Ok(mut l) = self.lists.write() {
            l.whitelist = fresh;
        }
    }

    pub fn whitelist_enabled(&self) -> bool {
        self.lists.read().map(|l| l.whitelist_enabled).unwrap_or(false)
    }

    pub fn set_whitelist_enabled(&self, on: bool) {
        if let Ok(mut l) = self.lists.write() {
            l.whitelist_enabled = on;
        }
        if let Some(path) = &self.server_properties {
            if let Err(e) = crate::config::rewrite_property(path, "white-list", &on.to_string()) {
                tracing::warn!("persisting white-list in {}: {e}", path.display());
            }
        }
    }

    /// `PlayerList.canPlayerLogin` (PlayerList). `Some(text)` is the
    /// disconnect message; `None` lets the login proceed (the full-server check
    /// is `Server::can_bypass_player_limit` at join).
    ///
    /// The ban branches build `multiplayer.disconnect.banned.reason` plus, when
    /// the entry expires, `multiplayer.disconnect.banned.expiration`
    /// (`PlayerList`); an entry missing `expires` never expires
    /// (`BanListEntry` keeps `null` for an absent key).
    pub fn check_login(&self, uuid: &str, name: &str, ip: IpAddr, is_op: bool) -> Option<String> {
        // `StoredUserList.get` → `removeExpired` (`StoredUserList`).
        self.remove_expired();
        let l = self.lists.read().ok()?;
        if let Some(ban) = l.players.iter().find(|b| same_player(b, uuid, name)) {
            return Some(ban_message(false, &ban.reason, &ban.expires));
        }
        if l.whitelist_enabled && !is_op && !l.whitelist.iter().any(|w| same_white(w, uuid, name)) {
            return Some("You are not white-listed on this server!".to_string());
        }
        let ip = ip.to_canonical();
        if let Some(ban) = l.ips.iter().find(|b| canonical_ip(&b.ip) == Some(ip)) {
            return Some(ban_message(true, &ban.reason, &ban.expires));
        }
        None
    }

    /// `StoredUserList.removeExpired` (`StoredUserList`): drop the
    /// entries whose `expires` is a date in the past (`BanListEntry.hasExpired`,
    /// `BanListEntry`) and rewrite the files. `forever`, an absent
    /// key and an unparsable stamp never expire.
    pub fn remove_expired(&self) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        let expired = |expires: &str| parse_stamp(expires).is_some_and(|t| t < now);
        // Nothing expired (every login, in practice): leave the write locks and the files alone.
        let any_expired = self
            .lists
            .read()
            .map(|l| l.players.iter().any(|b| expired(&b.expires)) || l.ips.iter().any(|b| expired(&b.expires)))
            .unwrap_or(false);
        if !any_expired {
            return;
        }
        let (players_hit, ips_hit) = {
            let _w = self.write.lock();
            let Ok(mut l) = self.lists.write() else { return };
            let before_players = l.players.len();
            let before_ips = l.ips.len();
            l.players.retain(|b| !expired(&b.expires));
            l.ips.retain(|b| !expired(&b.expires));
            (before_players != l.players.len(), before_ips != l.ips.len())
        };
        if players_hit {
            self.save(BANNED_PLAYERS, &self.players_snapshot());
        }
        if ips_hit {
            self.save(BANNED_IPS, &self.ips_snapshot());
        }
    }

    /// `StoredUserList.contains` (`StoredUserList`): `whitelist.json` has
    /// this identity.
    pub fn is_whitelisted(&self, uuid: &str, name: &str) -> bool {
        self.lists
            .read()
            .map(|l| l.whitelist.iter().any(|w| same_white(w, uuid, name)))
            .unwrap_or(false)
    }

    /// `BanList.isBanned` for this identity, the `commands.pardon.failed` gate.
    pub fn is_banned(&self, uuid: &str, name: &str) -> bool {
        self.remove_expired();
        self.lists
            .read()
            .map(|l| l.players.iter().any(|b| same_player(b, uuid, name)))
            .unwrap_or(false)
    }

    /// `BanList.isBanned(address)` for an IP.
    pub fn is_ip_banned(&self, ip: &str) -> bool {
        self.remove_expired();
        self.lists.read().map(|l| l.ips.iter().any(|b| same_ip_text(&b.ip, ip))).unwrap_or(false)
    }

    /// `UserBanList.add` for a player. `false` when already banned.
    pub fn ban_player(&self, uuid: &str, name: &str, source: &str, reason: &str) -> bool {
        let _w = self.write.lock();
        let added = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            if l.players.iter().any(|b| same_player(b, uuid, name)) {
                return false;
            }
            l.players.push(PlayerBan {
                uuid: uuid.to_string(),
                name: name.to_string(),
                created: now_stamp(),
                source: source.to_string(),
                expires: forever(),
                reason: reason.to_string(),
            });
            true
        };
        self.save(BANNED_PLAYERS, &self.players_snapshot());
        added
    }

    /// `UserBanList.remove` by name (`pardon`). `false` when not banned.
    pub fn pardon_player(&self, name: &str) -> bool {
        let _w = self.write.lock();
        let removed = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            let before = l.players.len();
            l.players.retain(|b| !b.name.eq_ignore_ascii_case(name));
            before != l.players.len()
        };
        if removed {
            self.save(BANNED_PLAYERS, &self.players_snapshot());
        }
        removed
    }

    /// `IpBanList.add`. `false` when the address is already banned.
    pub fn ban_ip(&self, ip: &str, source: &str, reason: &str) -> bool {
        let _w = self.write.lock();
        let added = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            if l.ips.iter().any(|b| same_ip_text(&b.ip, ip)) {
                return false;
            }
            l.ips.push(IpBan {
                ip: ip.to_string(),
                created: now_stamp(),
                source: source.to_string(),
                expires: forever(),
                reason: reason.to_string(),
            });
            true
        };
        self.save(BANNED_IPS, &self.ips_snapshot());
        added
    }

    pub fn pardon_ip(&self, ip: &str) -> bool {
        let _w = self.write.lock();
        let removed = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            let before = l.ips.len();
            l.ips.retain(|b| !same_ip_text(&b.ip, ip));
            before != l.ips.len()
        };
        if removed {
            self.save(BANNED_IPS, &self.ips_snapshot());
        }
        removed
    }

    pub fn banned_players(&self) -> Vec<PlayerBan> {
        self.players_snapshot()
    }

    pub fn banned_ips(&self) -> Vec<IpBan> {
        self.ips_snapshot()
    }

    /// `UserWhiteList.add`. `false` when already listed.
    pub fn whitelist_add(&self, uuid: &str, name: &str) -> bool {
        let _w = self.write.lock();
        let added = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            if l.whitelist.iter().any(|w| same_white(w, uuid, name)) {
                return false;
            }
            l.whitelist.push(WhiteEntry { uuid: uuid.to_string(), name: name.to_string() });
            true
        };
        self.save(WHITELIST, &self.white_snapshot());
        added
    }

    /// `UserWhiteList.remove(NameAndId)`: the entry is found by the profile's UUID (`StoredUserList`, keyed by
    /// `NameAndId.id()`), so a renamed player is removed under its new name and a different UUID that now holds the old
    /// name is left alone. A UUID-less entry (hand-edited) is removed by name, as `same_white` matches it at login.
    pub fn whitelist_remove(&self, uuid: &str, name: &str) -> bool {
        let _w = self.write.lock();
        let removed = {
            let mut l = match self.lists.write() {
                Ok(l) => l,
                Err(_) => return false,
            };
            let before = l.whitelist.len();
            l.whitelist.retain(|w| !same_white(w, uuid, name));
            before != l.whitelist.len()
        };
        if removed {
            self.save(WHITELIST, &self.white_snapshot());
        }
        removed
    }

    pub fn whitelist(&self) -> Vec<WhiteEntry> {
        self.white_snapshot()
    }

    fn players_snapshot(&self) -> Vec<PlayerBan> {
        self.lists.read().map(|l| l.players.clone()).unwrap_or_default()
    }

    fn ips_snapshot(&self) -> Vec<IpBan> {
        self.lists.read().map(|l| l.ips.clone()).unwrap_or_default()
    }

    fn white_snapshot(&self) -> Vec<WhiteEntry> {
        self.lists.read().map(|l| l.whitelist.clone()).unwrap_or_default()
    }

    /// `StoredUserList.save`: a JSON array, indented, in the server directory.
    fn save<T: Serialize>(&self, file: &str, items: &[T]) {
        let Some(dir) = &self.dir else { return };
        let path = dir.join(file);
        match serde_json::to_string_pretty(items) {
            Ok(text) => beichen_world::fswriter::write_file(path, text.into_bytes(), "access list"),
            Err(e) => tracing::warn!("serialising {}: {e}", path.display()),
        }
    }
}

fn same_player(b: &PlayerBan, uuid: &str, name: &str) -> bool {
    (!b.uuid.is_empty() && b.uuid.eq_ignore_ascii_case(uuid)) || b.name.eq_ignore_ascii_case(name)
}

/// Whether a `whitelist.json` entry is this identity. Identity is the UUID:
/// `UserWhiteList` keys its map by `NameAndId.id()` (`UserWhiteList`,
/// `StoredUserList`), so a name is metadata and never a second key.
/// An entry with no UUID (hand-edited, vanilla would drop it) is the only one
/// that still matches by name; one with a UUID never does, so a reclaimed or
/// case-variant name does not inherit the entry.
fn same_white(w: &WhiteEntry, uuid: &str, name: &str) -> bool {
    if w.uuid.is_empty() {
        w.name.eq_ignore_ascii_case(name)
    } else {
        w.uuid.eq_ignore_ascii_case(uuid)
    }
}

/// The canonical address a stored ban names: `::ffff:1.2.3.4` is `1.2.3.4`, and every spelling of one IPv6
/// address (`2001:db8::1`, `2001:0db8:0:0::1`) is the same. `None` for text that is not an address.
fn canonical_ip(text: &str) -> Option<IpAddr> {
    text.parse::<IpAddr>().ok().map(|ip| ip.to_canonical())
}

/// Whether a stored ban entry `stored` names the address `ip`. Entries that are not an address match only their
/// own spelling, as before.
fn same_ip_text(stored: &str, ip: &str) -> bool {
    match (canonical_ip(stored), canonical_ip(ip)) {
        (Some(a), Some(b)) => a == b,
        _ => stored == ip,
    }
}

/// `PlayerList.canPlayerLogin`'s ban message: the `…reason` key with the ban
/// reason, then the `…expiration` suffix when `expires` is a date rather than
/// `forever`/absent (`PlayerList`).
fn ban_message(ip: bool, reason: &str, expires: &str) -> String {
    let reason = reason_or_default(reason);
    // `multiplayer.disconnect.banned.reason` /
    // `multiplayer.disconnect.banned_ip.reason` in `en_us.json`.
    let mut out = if ip {
        format!("Your IP address is banned from this server.\nReason: {reason}")
    } else {
        format!("You are banned from this server.\nReason: {reason}")
    };
    // `multiplayer.disconnect.banned.expiration` /
    // `multiplayer.disconnect.banned_ip.expiration` (the same text).
    if !expires.is_empty() && expires != EXPIRES_NEVER {
        out.push_str(&format!("\nYour ban will be removed on {expires}"));
    }
    out
}

fn reason_or_default(reason: &str) -> &str {
    if reason.is_empty() {
        DEFAULT_BAN_REASON
    } else {
        reason
    }
}

fn read_list<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("parsing {}: {e}; treated as empty", path.display());
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

/// `yyyy-MM-dd HH:mm:ss +0000` for `created` (BanListEntry.DATE_FORMAT, in UTC).
pub fn now_stamp() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    format_stamp(secs)
}

/// Parse a `yyyy-MM-dd HH:mm:ss +0000` stamp back to Unix seconds — the inverse
/// of [`format_stamp`], for `BanListEntry.hasExpired` (`BanListEntry`).
/// `None` for `forever` and for anything else that does not parse (vanilla
/// treats an unparsable `expires` as `null`, i.e. never expiring,
/// `BanListEntry`).
pub fn parse_stamp(text: &str) -> Option<i64> {
    let text = text.trim();
    let (date, rest) = text.split_once(' ')?;
    let (time, zone) = rest.split_once(' ').unwrap_or((rest, "+0000"));
    if zone != "+0000" && zone != "+00:00" {
        return None;
    }
    let mut d = date.split('-');
    let y: i64 = d.next()?.parse().ok()?;
    let m: i64 = d.next()?.parse().ok()?;
    let day: i64 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    let mut t = time.split(':');
    let hh: i64 = t.next()?.parse().ok()?;
    let mm: i64 = t.next()?.parse().ok()?;
    let ss: i64 = t.next().unwrap_or("0").parse().ok()?;
    // `days_from_civil` (Howard Hinnant): days since 1970-01-01.
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// Civil date from Unix seconds (Howard Hinnant's `civil_from_days`).
pub fn format_stamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} +0000",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `whitelist remove` follows the UUID like the login gate: a renamed player is removed under the new name, and a
    /// different UUID holding the old name does not delete the entry.
    #[test]
    fn whitelist_remove_is_by_uuid() {
        let a = AccessControl::in_memory();
        let (uuid1, uuid2) = ("00000000-0000-0000-0000-000000000001", "00000000-0000-0000-0000-000000000002");
        assert!(a.whitelist_add(uuid1, "Alice"));
        assert!(!a.whitelist_remove(uuid2, "Alice"), "another UUID with the same name removes nothing");
        assert_eq!(a.whitelist().len(), 1);
        assert!(a.whitelist_remove(uuid1, "Bob"), "renamed: removed by UUID under the new name");
        assert!(a.whitelist().is_empty());
        a.lists.write().unwrap().whitelist.push(WhiteEntry { uuid: String::new(), name: "Eve".into() });
        assert!(a.whitelist_remove(uuid2, "eve"), "a UUID-less entry goes by name");
    }

    /// `UserWhiteList` is keyed by UUID (`StoredUserList.getKeyForUser`): an entry that has a UUID is not matched by name,
    /// not in the login gate, `is_whitelisted` (the unlisted sweep) nor the `whitelist add` dedupe.
    #[test]
    fn whitelist_entry_with_a_uuid_is_not_matched_by_name() {
        let a = AccessControl::in_memory();
        a.set_whitelist_enabled(true);
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        let owner = "00000000-0000-0000-0000-000000000001";
        let squatter = "00000000-0000-0000-0000-000000000002";
        assert!(a.whitelist_add(owner, "Alice"));
        assert!(a.check_login(owner, "Alice", ip, false).is_none());
        assert!(a.check_login(squatter, "Alice", ip, false).is_some(), "same name, other UUID: refused");
        assert!(a.check_login(squatter, "alice", ip, false).is_some(), "case variant, other UUID: refused");
        assert!(!a.is_whitelisted(squatter, "Alice"));
        assert!(a.is_whitelisted(owner, "Renamed"), "UUID alone identifies the entry");
        assert!(!a.whitelist_add(owner, "Renamed"), "same UUID: already listed");
        assert!(a.whitelist_add(squatter, "Alice"), "other UUID is its own entry");
    }

    /// A UUID-less entry (hand-edited file) still matches by name; it has no other key.
    #[test]
    fn whitelist_entry_without_a_uuid_matches_by_name() {
        let a = AccessControl::in_memory();
        a.set_whitelist_enabled(true);
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        a.lists.write().unwrap().whitelist.push(WhiteEntry { uuid: String::new(), name: "Bob".into() });
        assert!(a.check_login("u-7", "bob", ip, false).is_none());
    }

    #[test]
    fn parse_stamp_round_trips_format_stamp() {
        // `BanListEntry.DATE_FORMAT` round trip: what `save` writes, `load` reads.
        for secs in [0i64, 1_700_000_000, 1_774_000_000, 2_000_000_000] {
            let text = format_stamp(secs);
            assert_eq!(parse_stamp(&text), Some(secs), "{text}");
        }
        // `forever` and junk never expire (`BanListEntry`).
        assert_eq!(parse_stamp(EXPIRES_NEVER), None);
        assert_eq!(parse_stamp(""), None);
        assert_eq!(parse_stamp("not a date"), None);
    }

    #[test]
    fn an_expired_ban_is_dropped_on_lookup() {
        // `StoredUserList.get` → `removeExpired` → `BanListEntry.hasExpired`
        // (`StoredUserList`, `BanListEntry`): a
        // `expires` in the past lifts the ban, `forever` never does.
        let a = AccessControl::in_memory();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        a.ban_player("u-1", "Expired", "ops", "old");
        a.ban_player("u-2", "Forever", "ops", "perm");
        {
            let mut l = a.lists.write().unwrap();
            l.players[0].expires = format_stamp(1_000_000);
        }
        assert!(a.check_login("u-1", "Expired", ip, false).is_none(), "the expired ban is gone");
        assert!(a.is_banned("u-2", "Forever"), "a forever ban stays");
        assert_eq!(a.banned_players().len(), 1, "only the forever entry survives");
    }

    #[test]
    fn an_expiring_ban_names_the_removal_date() {
        // `PlayerList.canPlayerLogin` appends
        // `multiplayer.disconnect.banned.expiration` (`PlayerList`).
        let a = AccessControl::in_memory();
        let ip: IpAddr = "203.0.113.8".parse().unwrap();
        a.ban_player("u-3", "Later", "ops", "temp");
        {
            let mut l = a.lists.write().unwrap();
            l.players[0].expires = "2099-01-01 00:00:00 +0000".to_string();
        }
        let msg = a.check_login("u-3", "Later", ip, false).expect("banned");
        assert!(msg.contains("Reason: temp"), "{msg}");
        assert!(msg.contains("Your ban will be removed on 2099-01-01 00:00:00 +0000"), "{msg}");
    }

    #[test]
    fn stamp_matches_the_vanilla_date_format() {
        assert_eq!(format_stamp(0), "1970-01-01 00:00:00 +0000");
        assert_eq!(format_stamp(951_782_400), "2000-02-29 00:00:00 +0000");
        assert_eq!(format_stamp(1_700_000_000), "2023-11-14 22:13:20 +0000");
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("beichen-access-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ban_writes_vanilla_json_and_login_refuses_the_banned_name() {
        let d = dir("ban");
        let a = AccessControl::load(&d, false);
        assert!(a.ban_player("u-1", "Griefer", "Alex", "griefing"));
        assert!(!a.ban_player("u-1", "Griefer", "Alex", "again"), "already banned");
        // The list write is queued on the fs-writer; drain it before reading the file.
        beichen_world::fswriter::drain();
        let text = std::fs::read_to_string(d.join(BANNED_PLAYERS)).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v[0]["name"], "Griefer");
        assert_eq!(v[0]["expires"], "forever");
        assert_eq!(v[0]["reason"], "griefing");

        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        let msg = a.check_login("u-1", "Griefer", ip, false).expect("refused");
        assert_eq!(msg, "You are banned from this server.\nReason: griefing");
        assert!(a.check_login("u-2", "Other", ip, false).is_none());
    }

    #[test]
    fn pardon_lifts_the_ban_and_the_file_follows() {
        let d = dir("pardon");
        let a = AccessControl::load(&d, false);
        a.ban_player("u-1", "Griefer", "Alex", "");
        assert!(a.pardon_player("griefer"), "name match is case-insensitive");
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        assert!(a.check_login("u-1", "Griefer", ip, false).is_none());
        // Both list writes (ban, then pardon) are queued on the fs-writer; drain before reloading.
        beichen_world::fswriter::drain();
        let reloaded = AccessControl::load(&d, false);
        assert!(reloaded.banned_players().is_empty());
    }

    #[test]
    fn empty_reason_gets_the_vanilla_default() {
        let d = dir("reason");
        let a = AccessControl::load(&d, false);
        a.ban_player("u-9", "Rude", "Alex", "");
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        let msg = a.check_login("u-9", "Rude", ip, false).unwrap();
        assert!(msg.ends_with(DEFAULT_BAN_REASON), "{msg}");
    }

    #[test]
    fn whitelist_gates_logins_unless_the_player_is_op() {
        let d = dir("white");
        let a = AccessControl::load(&d, true);
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        assert_eq!(
            a.check_login("u-3", "Stranger", ip, false).as_deref(),
            Some("You are not white-listed on this server!")
        );
        assert!(a.check_login("u-3", "Stranger", ip, true).is_none(), "ops bypass");
        assert!(a.whitelist_add("u-3", "Stranger"));
        assert!(a.check_login("u-3", "Stranger", ip, false).is_none());
        a.set_whitelist_enabled(false);
        assert!(a.check_login("u-4", "Anyone", ip, false).is_none(), "off: everyone joins");
    }

    #[test]
    fn ip_ban_refuses_by_address_after_the_whitelist() {
        let d = dir("ip");
        let a = AccessControl::load(&d, false);
        assert!(a.ban_ip("10.0.0.9", "Alex", "spam"));
        let ip: IpAddr = "10.0.0.9".parse().unwrap();
        let msg = a.check_login("u-5", "New", ip, false).unwrap();
        assert_eq!(msg, "Your IP address is banned from this server.\nReason: spam");
        assert!(a.pardon_ip("10.0.0.9"));
        assert!(a.check_login("u-5", "New", ip, false).is_none());
    }

    #[test]
    fn ipv4_mapped_and_ipv6_spellings_name_one_ban() {
        let d = dir("ip-canon");
        let a = AccessControl::load(&d, false);
        assert!(a.ban_ip("1.2.3.4", "Alex", "spam"));
        let mapped: IpAddr = "::ffff:1.2.3.4".parse().unwrap();
        assert!(a.check_login("u-6", "Mapped", mapped, false).is_some(), "::ffff:1.2.3.4 is banned by 1.2.3.4");
        assert!(a.is_ip_banned("::ffff:1.2.3.4"));
        assert!(!a.ban_ip("::ffff:1.2.3.4", "Alex", "again"), "the same address is already banned");
        assert!(a.pardon_ip("::ffff:1.2.3.4"));
        assert!(a.check_login("u-6", "Mapped", mapped, false).is_none());

        assert!(a.ban_ip("2001:0db8:0:0::1", "Alex", "spam"));
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert!(a.check_login("u-7", "V6", v6, false).is_some(), "IPv6 spellings compare as addresses");
    }

    #[test]
    fn a_login_with_nothing_expired_leaves_the_files_alone() {
        let d = dir("no-expiry");
        let a = AccessControl::load(&d, false);
        assert!(a.ban_ip("10.0.0.9", "Alex", "spam"));
        // `ban_ip` saves through the fs-writer thread: wait for that save to land before the sentinel, or it overwrites it.
        assert!(beichen_world::fswriter::drain(), "fs-writer drained");
        std::fs::write(d.join(BANNED_IPS), "sentinel").unwrap();
        let ip: IpAddr = "10.0.0.9".parse().unwrap();
        assert!(a.check_login("u-8", "Again", ip, false).is_some());
        assert_eq!(std::fs::read_to_string(d.join(BANNED_IPS)).unwrap(), "sentinel", "no write without an expiry");
    }
}
