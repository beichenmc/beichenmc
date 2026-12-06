//! Configuration for `beichen-bans` (AdvancedBan 1:1 Rust port).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

mod usize_key_map {
    use super::*;
    use serde::ser::SerializeMap;

    pub fn serialize<S: Serializer>(
        map: &BTreeMap<usize, String>,
        ser: S,
    ) -> Result<S::Ok, S::Error> {
        let mut s = ser.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            s.serialize_entry(&k.to_string(), v)?;
        }
        s.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        de: D,
    ) -> Result<BTreeMap<usize, String>, D::Error> {
        let raw = BTreeMap::<String, String>::deserialize(de)?;
        let mut out = BTreeMap::new();
        for (k, v) in raw {
            let n = k
                .trim()
                .parse::<usize>()
                .map_err(|e| serde::de::Error::custom(format!("invalid warn count `{k}`: {e}")))?;
            out.insert(n, v);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct BansConfig {
    pub enabled: bool,
    /// `"memory"`, `"sqlite:data/bans.db"`, or `"mysql://ab_admin:__SET_ON_DEPLOY__@192.0.2.1:3307/advancedban_db"`.
    pub database: String,
    /// Table names matching exact AdvancedBan MySQL schema (`Punishments` & `PunishmentHistory`).
    #[serde(alias = "table-punishments")]
    pub punishments_table: String,
    #[serde(alias = "table-history")]
    pub history_table: String,
    /// Create missing tables (`true` by default for SQLite, `false` for existing prod MySQL unless set).
    pub auto_create_tables: Option<bool>,
    /// Refuse new logins when the ban DB is unreachable (`AdvancedBan.LockdownOnError`).
    pub lockdown_on_error: bool,
    /// Default reason when omitted.
    pub default_reason: String,
    /// Prefix prepended to broadcast/staff messages.
    pub prefix: String,
    /// Commands blocked while muted (namespace prefixes like `/minecraft:me` are stripped automatically).
    pub mute_commands: Vec<String>,
    /// Usernames immune to all punishments (`AdvancedBan.ExemptPlayers`).
    pub exempt_players: Vec<String>,
    /// Automatic warn-count escalation (`count -> command template with %PLAYER%, %REASON%, %COUNT%`).
    #[serde(with = "usize_key_map")]
    pub warn_actions: BTreeMap<usize, String>,
    /// Escalating time layouts usable via `#LayoutName` in `/tempban` or `/tempwarn`.
    pub time_layouts: BTreeMap<String, Vec<String>>,
    /// Broadcast public punishments to all online players (suppressed with `-s`).
    pub broadcast_punishments: bool,
    /// Optional secondary LibertyBans 1.x MySQL/MariaDB URL (`mysql://user:pass@host:3306/libertybans`)
    /// checked alongside primary `database` so legacy/existing LibertyBans bans & mutes are enforced live!
    pub libertybans_database: Option<String>,
    /// LibertyBans table prefix (default `"libertybans_"`).
    pub libertybans_table_prefix: String,
    /// Auto-block logins when any alt account sharing the same IP in `beichen-auth` currently has an active ban.
    pub ban_evasion_block: bool,
    /// Optional customizable ban/tempban disconnect screen template.
    /// Placeholders: `{PREFIX}`, `{KIND}`, `{REASON}`, `{OPERATOR}`, `{DURATION}`, `{ID}`, `{TYPE}`, `{PLAYER}`.
    pub ban_screen_template: Option<String>,
    /// Optional customizable mute refusal chat message template.
    pub mute_notice_template: Option<String>,
    /// Optional customizable kick disconnect screen template.
    pub kick_screen_template: Option<String>,
    /// Optional Redis URL (`redis://[:password@]host:6379`) for multi-proxy real-time kick & broadcast sync!
    pub redis_url: Option<String>,
    /// Redis pub/sub channel for multi-proxy punishment events (default `"beichen:bans:events"`).
    pub redis_channel: String,
}

impl Default for BansConfig {
    fn default() -> Self {
        let mut warn_actions = BTreeMap::new();
        warn_actions.insert(3, "kick %PLAYER% Has recibido tu 3ra advertencia (%REASON%)".into());
        warn_actions.insert(4, "tempban %PLAYER% 30m 4ta advertencia (%REASON%)".into());
        warn_actions.insert(5, "tempban %PLAYER% 5h 5ta advertencia (%REASON%)".into());
        warn_actions.insert(6, "tempban %PLAYER% 7d 6ta advertencia (%REASON%)".into());
        warn_actions.insert(7, "tempban %PLAYER% 1mo %COUNT%a advertencia (%REASON%)".into());
        warn_actions.insert(10, "ban %PLAYER% 10ma advertencia (%REASON%)".into());

        let mut time_layouts = BTreeMap::new();
        time_layouts.insert(
            "Default".into(),
            vec![
                "30m".into(),
                "2h".into(),
                "1d".into(),
                "1w".into(),
                "1mo".into(),
                "perma".into(),
            ],
        );

        Self {
            enabled: false,
            database: "memory".to_owned(),
            punishments_table: "Punishments".to_owned(),
            history_table: "PunishmentHistory".to_owned(),
            auto_create_tables: None,
            lockdown_on_error: true,
            default_reason: "none".to_owned(),
            prefix: "[北辰]".to_owned(),
            mute_commands: vec![
                "me", "say", "action", "eaction", "describe", "edescribe", "eme", "w", "m", "pm",
                "whisper", "ewhisper", "emsg", "msg", "etell", "tell", "er", "r", "reply",
                "ereply", "ac", "eac", "amsg", "eamsg", "helpop", "ehelpop", "p msg",
            ]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect(),
            exempt_players: Vec::new(),
            warn_actions,
            time_layouts,
            broadcast_punishments: true,
            libertybans_database: None,
            libertybans_table_prefix: "libertybans_".to_owned(),
            ban_evasion_block: false,
            ban_screen_template: None,
            mute_notice_template: None,
            kick_screen_template: None,
            redis_url: None,
            redis_channel: "beichen:bans:events".to_owned(),
        }
    }
}

impl BansConfig {
    pub fn should_auto_create_tables(&self) -> bool {
        self.auto_create_tables
            .unwrap_or_else(|| self.database.starts_with("sqlite:"))
    }
}
