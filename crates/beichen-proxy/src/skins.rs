//! Native SkinsRestorer-equivalent signed texture fetcher, cache, MineSkin URL generator,
//! cooldown guard, default skins, and SQLite / SkinsRestorer v15 MySQL persistence.
//!
//! - Preserves Mojang signed `textures` properties for online/premium accounts unless overridden.
//! - Caches BOTH positive textures AND negative (404 / non-Mojang) hits so cracked usernames
//!   never hammer Mojang's API on repeated joins.
//! - Supports `/skin <name>`, `/skin clear`, `/skin update`, `/skin url <https://...> [slim|classic]`
//!   (via MineSkin with SSRF protection), `/skin set <player> ...`, and `defer-refresh-servers`
//!   so players mid-match don't get rejoined.

use std::net::IpAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use mc_protocol::item::ProfileProperty;
use mysql_async::prelude::Queryable;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;
use serde::Deserialize;

use crate::config::SkinsConfig;

#[derive(Debug, Clone)]
struct CachedSkin {
    prop: ProfileProperty,
    fetched_at: Instant,
}

#[derive(Debug, Clone)]
enum SkinOverride {
    PlayerName(String),
    CustomProp(ProfileProperty),
}

pub struct SkinService {
    cfg: RwLock<SkinsConfig>,
    http: reqwest::Client,
    /// `lowercase_skin_name_or_url -> CachedSkin`
    skin_cache: Mutex<FxHashMap<String, CachedSkin>>,
    /// `lowercase_skin_name -> missed_at` (prevents repeated Mojang API calls for cracked names!)
    negative_cache: Mutex<FxHashMap<String, Instant>>,
    /// `lowercase_player_name -> SkinOverride`
    player_overrides: Mutex<FxHashMap<String, SkinOverride>>,
    /// `lowercase_player_name -> last_skin_cmd_at`
    cooldowns: Mutex<FxHashMap<String, Instant>>,
    sqlite: Option<Mutex<rusqlite::Connection>>,
    mysql: Option<mysql_async::Pool>,
    table_prefix: String,
}

#[derive(Deserialize)]
struct ProfileResp {
    #[serde(default)]
    properties: Vec<RawProp>,
}

#[derive(Deserialize)]
struct RawProp {
    name: String,
    value: String,
    signature: Option<String>,
}

#[derive(Deserialize)]
struct MineSkinResp {
    data: Option<MineSkinData>,
    skin: Option<MineSkinV2Skin>,
}

#[derive(Deserialize)]
struct MineSkinData {
    texture: Option<MineSkinTexture>,
}

#[derive(Deserialize)]
struct MineSkinV2Skin {
    texture: Option<MineSkinV2Texture>,
}

#[derive(Deserialize)]
struct MineSkinV2Texture {
    data: Option<MineSkinTexture>,
}

#[derive(Deserialize)]
struct MineSkinTexture {
    value: String,
    signature: Option<String>,
}

fn sanitize_prefix(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if clean.is_empty() {
        "sr_".to_owned()
    } else {
        clean
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

impl SkinService {
    pub fn new(cfg: SkinsConfig, http: reqwest::Client) -> Result<Self> {
        let table_prefix = sanitize_prefix(&cfg.table_prefix);
        let sqlite = if let Some(path) = cfg.database.strip_prefix("sqlite:") {
            let conn = rusqlite::Connection::open(path)
                .with_context(|| format!("failed to open skins sqlite db {path}"))?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS skin_overrides (
                    player TEXT PRIMARY KEY,
                    skin_name TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS skin_cache (
                    skin_name TEXT PRIMARY KEY,
                    value TEXT NOT NULL,
                    signature TEXT
                );
                CREATE TABLE IF NOT EXISTS skin_url_overrides (
                    player TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    value TEXT NOT NULL,
                    signature TEXT
                );",
            )?;
            Some(Mutex::new(conn))
        } else {
            None
        };

        let mysql = if cfg.database.starts_with("mysql://") || cfg.database.starts_with("mariadb://")
        {
            let url = cfg
                .database
                .strip_prefix("mariadb://")
                .map(|rest| format!("mysql://{rest}"))
                .unwrap_or_else(|| cfg.database.clone());
            let opts = mysql_async::Opts::from_url(&url).context("invalid skins MySQL URL")?;
            Some(mysql_async::Pool::new(opts))
        } else {
            None
        };

        Ok(Self {
            cfg: RwLock::new(cfg),
            http,
            skin_cache: Mutex::new(FxHashMap::default()),
            negative_cache: Mutex::new(FxHashMap::default()),
            player_overrides: Mutex::new(FxHashMap::default()),
            cooldowns: Mutex::new(FxHashMap::default()),
            sqlite,
            mysql,
            table_prefix,
        })
    }

    /// Hot-reload runtime skin settings (`enabled`, TTLs, cooldowns, default skins, defer list, MineSkin URL/key).
    pub fn reload_config(&self, new_cfg: SkinsConfig) {
        *self.cfg.write() = new_cfg;
    }

    /// Whether `/skin` on `current_server` should defer visual refresh until next server switch/reconnect.
    pub fn should_defer_refresh(&self, current_server: &str) -> bool {
        self.cfg
            .read()
            .defer_refresh_servers
            .iter()
            .any(|s| s.eq_ignore_ascii_case(current_server))
    }

    /// Check if `player` is currently on `/skin` cooldown without consuming it.
    pub fn check_cooldown(&self, player: &str, bypass: bool) -> Option<u64> {
        if bypass {
            return None;
        }
        let cd = self.cfg.read().cooldown_secs;
        if cd == 0 {
            return None;
        }
        let lower = player.to_ascii_lowercase();
        let now = Instant::now();
        let dur = Duration::from_secs(cd);
        let map = self.cooldowns.lock();
        if let Some(&last) = map.get(&lower) {
            let elapsed = now.duration_since(last);
            if elapsed < dur {
                return Some((dur - elapsed).as_secs().max(1));
            }
        }
        None
    }

    /// Record a completed `/skin` change for `player` (call only after a successful change).
    pub fn record_cooldown(&self, player: &str) {
        let cd = self.cfg.read().cooldown_secs;
        if cd == 0 {
            return;
        }
        let lower = player.to_ascii_lowercase();
        let now = Instant::now();
        let dur = Duration::from_secs(cd);
        let mut map = self.cooldowns.lock();
        if map.len() > 20_000 {
            map.retain(|_, t| now.duration_since(*t) < dur);
        }
        map.insert(lower, now);
    }

    /// Enforce per-player `/skin` cooldown; returns `Some(remaining_secs)` if still on cooldown.
    pub fn check_and_record_cooldown(&self, player: &str, bypass: bool) -> Option<u64> {
        if let Some(rem) = self.check_cooldown(player, bypass) {
            return Some(rem);
        }
        if !bypass {
            self.record_cooldown(player);
        }
        None
    }

    /// Set or clear a player's skin name override (syncs to memory, SQLite, and SkinsRestorer v15 MySQL).
    pub async fn set_player_skin(&self, player: &str, player_uuid: Option<uuid::Uuid>, skin_name: Option<&str>) {
        let lower = player.to_ascii_lowercase();
        match skin_name {
            Some(sn) => {
                let sl = sn.to_ascii_lowercase();
                {
                    const MAX_PLAYER_OVERRIDES: usize = 50_000;
                    let mut ov = self.player_overrides.lock();
                    if !ov.contains_key(&lower) && ov.len() >= MAX_PLAYER_OVERRIDES {
                        ov.clear();
                    }
                    ov.insert(lower.clone(), SkinOverride::PlayerName(sl.clone()));
                }
                if let Some(ref db) = self.sqlite {
                    let g = db.lock();
                    let _ = g.execute("DELETE FROM skin_url_overrides WHERE player = ?1", [&lower]);
                    let _ = g.execute(
                        "INSERT INTO skin_overrides (player, skin_name) VALUES (?1, ?2)
                         ON CONFLICT(player) DO UPDATE SET skin_name=excluded.skin_name",
                        rusqlite::params![lower, sl],
                    );
                }
                if let (Some(pool), Some(u)) = (&self.mysql, player_uuid)
                    && let Ok(mut conn) = pool.get_conn().await
                {
                    let sql = format!(
                        "INSERT INTO `{p}players` (uuid, skin_identifier, skin_type) VALUES (?, ?, 'PLAYER') \
                         ON DUPLICATE KEY UPDATE skin_identifier = VALUES(skin_identifier), skin_type = 'PLAYER'",
                        p = self.table_prefix
                    );
                    let _ = conn.exec_drop(sql, (u.hyphenated().to_string(), &sl)).await;
                }
            }
            None => {
                self.player_overrides.lock().remove(&lower);
                if let Some(ref db) = self.sqlite {
                    let g = db.lock();
                    let _ = g.execute("DELETE FROM skin_overrides WHERE player = ?1", [&lower]);
                    let _ = g.execute("DELETE FROM skin_url_overrides WHERE player = ?1", [&lower]);
                }
                if let (Some(pool), Some(u)) = (&self.mysql, player_uuid)
                    && let Ok(mut conn) = pool.get_conn().await
                {
                    let sql = format!(
                        "DELETE FROM `{p}players` WHERE uuid = ?",
                        p = self.table_prefix
                    );
                    let _ = conn.exec_drop(sql, (u.hyphenated().to_string(),)).await;
                }
            }
        }
    }

    /// Set a player's custom MineSkin URL skin override (persisted to memory, SQLite, and MySQL `sr_url_skins`).
    pub async fn set_player_url_skin(
        &self,
        player: &str,
        player_uuid: Option<uuid::Uuid>,
        url: &str,
        variant: &str,
        prop: ProfileProperty,
    ) {
        let lower = player.to_ascii_lowercase();
        {
            const MAX_PLAYER_OVERRIDES: usize = 50_000;
            let mut ov = self.player_overrides.lock();
            if !ov.contains_key(&lower) && ov.len() >= MAX_PLAYER_OVERRIDES {
                ov.clear();
            }
            ov.insert(lower.clone(), SkinOverride::CustomProp(prop.clone()));
        }
        if let Some(ref db) = self.sqlite {
            let g = db.lock();
            let _ = g.execute("DELETE FROM skin_overrides WHERE player = ?1", [&lower]);
            let _ = g.execute(
                "INSERT INTO skin_url_overrides (player, url, value, signature) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(player) DO UPDATE SET url=excluded.url, value=excluded.value, signature=excluded.signature",
                rusqlite::params![lower, url, prop.value, prop.signature],
            );
        }
        if let Some(ref pool) = self.mysql
            && let Ok(mut conn) = pool.get_conn().await
        {
            let sql_url = format!(
                "INSERT INTO `{p}url_skins` (url, mine_skin_id, value, signature, skin_variant) VALUES (?, '', ?, ?, ?) \
                 ON DUPLICATE KEY UPDATE value = VALUES(value), signature = VALUES(signature), skin_variant = VALUES(skin_variant)",
                p = self.table_prefix
            );
            let _ = conn
                .exec_drop(
                    sql_url,
                    (url, &prop.value, prop.signature.as_deref().unwrap_or(""), variant),
                )
                .await;
            if let Some(u) = player_uuid {
                let sql_p = format!(
                    "INSERT INTO `{p}players` (uuid, skin_identifier, skin_variant, skin_type) VALUES (?, ?, ?, 'URL') \
                     ON DUPLICATE KEY UPDATE skin_identifier = VALUES(skin_identifier), skin_variant = VALUES(skin_variant), skin_type = 'URL'",
                    p = self.table_prefix
                );
                let _ = conn
                    .exec_drop(sql_p, (u.hyphenated().to_string(), url, variant))
                    .await;
            }
        }
    }

    /// Validate that a `/skin url` target is a public HTTP(S) URL (blocks SSRF to localhost/LAN/metadata).
    /// Validate that a Minecraft skin/username argument is strictly `[A-Za-z0-9_]{1,16}`
    /// (blocks URL path traversal, query injection, and fragment injection).
    pub fn is_valid_skin_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 16
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }

    /// Return `true` if `ip` (after IPv4-mapped IPv6 canonicalization) is private, local,
    /// link-local, CGNAT, metadata, multicast, unspecified, or reserved.
    pub fn is_forbidden_skin_ip(ip: IpAddr) -> bool {
        match ip.to_canonical() {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                    || o[0] == 0 // 0.0.0.0/8
                    || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64.0.0/10
                    || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // Benchmarking 198.18.0.0/15
                    || o[0] >= 240 // Reserved 240.0.0.0/4
            }
            IpAddr::V6(v6) => {
                let s = v6.segments();
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (s[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                    || (s[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
                    || (s[0] & 0xffc0) == 0xfec0 // deprecated site-local fec0::/10
                    || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) // discard 100::/64
            }
        }
    }

    pub fn validate_public_skin_url(raw_url: &str) -> Result<reqwest::Url> {
        let parsed = reqwest::Url::parse(raw_url.trim())
            .map_err(|_| anyhow!("URL de skin inválida (debe empezar por https:// o http://)."))?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(anyhow!("Solo se permiten URLs http:// o https://."));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(anyhow!("URL no permitida (credenciales incrustadas)."));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| anyhow!("La URL no contiene un dominio válido."))?;
        let lower_host = host.to_ascii_lowercase();
        if lower_host == "localhost"
            || lower_host.ends_with(".local")
            || lower_host.ends_with(".internal")
            || lower_host.ends_with(".localhost")
        {
            return Err(anyhow!("URL no permitida (host interno/privado)."));
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
            && Self::is_forbidden_skin_ip(ip)
        {
            return Err(anyhow!("URL no permitida (IP privada o local)."));
        }
        Ok(parsed)
    }

    /// Validate a public skin URL including async DNS resolution to reject hostnames resolving
    /// to loopback, RFC 1918, link-local/metadata, CGNAT, or IPv4-mapped private IPv6 addresses.
    pub async fn validate_public_skin_url_resolved(raw_url: &str) -> Result<reqwest::Url> {
        let parsed = Self::validate_public_skin_url(raw_url)?;
        let host = parsed
            .host_str()
            .ok_or_else(|| anyhow!("La URL no contiene un dominio válido."))?;
        if host.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
            let port = parsed.port_or_known_default().unwrap_or(443);
            let addrs = tokio::time::timeout(
                Duration::from_secs(3),
                tokio::net::lookup_host((host, port)),
            )
            .await
            .map_err(|_| anyhow!("Tiempo de espera agotado al resolver el dominio de la URL."))?
            .map_err(|_| anyhow!("No se pudo resolver el dominio de la URL."))?;
            let mut count = 0usize;
            for sa in addrs {
                count += 1;
                if Self::is_forbidden_skin_ip(sa.ip()) {
                    return Err(anyhow!("URL no permitida (el dominio resuelve a una IP privada o local)."));
                }
            }
            if count == 0 {
                return Err(anyhow!("El dominio de la URL no devolvió direcciones IP públicas."));
            }
        }
        Ok(parsed)
    }

    /// Generate a signed Minecraft texture property from a public PNG URL via MineSkin!
    pub async fn fetch_url_skin(&self, raw_url: &str, slim: bool) -> Result<ProfileProperty> {
        let parsed = Self::validate_public_skin_url_resolved(raw_url).await?;
        let url_str = parsed.as_str();
        let variant = if slim { "slim" } else { "classic" };
        let cache_key = format!("url:{variant}:{url_str}");

        let (ttl, mineskin_url, api_key) = {
            let cfg = self.cfg.read();
            (
                Duration::from_secs(cfg.cache_ttl_secs),
                cfg.mineskin_url.clone(),
                cfg.mineskin_api_key.clone(),
            )
        };

        if let Some(c) = self.skin_cache.lock().get(&cache_key)
            && Instant::now().duration_since(c.fetched_at) <= ttl
        {
            return Ok(c.prop.clone());
        }

        // Check MySQL `sr_url_skins` cache if connected
        if let Some(ref pool) = self.mysql
            && let Ok(mut conn) = pool.get_conn().await
        {
            let sql = format!(
                "SELECT value, signature FROM `{p}url_skins` WHERE url = ? LIMIT 1",
                p = self.table_prefix
            );
            if let Ok(Some((val, sig))) = conn.exec_first::<(String, String), _, _>(sql, (url_str,)).await
                && !val.is_empty()
            {
                let prop = ProfileProperty {
                    name: "textures".to_owned(),
                    value: val,
                    signature: (!sig.is_empty()).then_some(sig),
                };
                self.skin_cache.lock().insert(
                    cache_key,
                    CachedSkin {
                        prop: prop.clone(),
                        fetched_at: Instant::now(),
                    },
                );
                return Ok(prop);
            }
        }

        let mut req = self
            .http
            .post(&mineskin_url)
            .timeout(Duration::from_secs(12))
            .json(&serde_json::json!({
                "url": url_str,
                "variant": variant,
                "visibility": 1,
            }));
        if let Some(ref key) = api_key
            && !key.trim().is_empty()
        {
            req = req.header("Authorization", format!("Bearer {}", key.trim()));
        }

        let resp = req
            .send()
            .await
            .map_err(|e| anyhow!("Error contactando MineSkin: {e}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "MineSkin rechazó la URL (HTTP {}). Asegúrate de que sea un PNG de skin válido.",
                resp.status().as_u16()
            ));
        }
        let body: MineSkinResp = resp
            .json()
            .await
            .map_err(|e| anyhow!("Respuesta inválida de MineSkin: {e}"))?;
        let tex = body
            .data
            .and_then(|d| d.texture)
            .or_else(|| body.skin.and_then(|s| s.texture).and_then(|t| t.data))
            .ok_or_else(|| anyhow!("MineSkin no devolvió textura firmada para esa URL."))?;

        let prop = ProfileProperty {
            name: "textures".to_owned(),
            value: tex.value,
            signature: tex.signature,
        };
        {
            const MAX_SKIN_CACHE: usize = 50_000;
            let mut cache = self.skin_cache.lock();
            if !cache.contains_key(&cache_key) && cache.len() >= MAX_SKIN_CACHE {
                cache.clear();
            }
            cache.insert(
                cache_key,
                CachedSkin {
                    prop: prop.clone(),
                    fetched_at: Instant::now(),
                },
            );
        }
        Ok(prop)
    }

    async fn load_override(&self, username: &str, player_uuid: Option<uuid::Uuid>) -> Option<SkinOverride> {
        let lower = username.to_ascii_lowercase();
        if let Some(ov) = self.player_overrides.lock().get(&lower).cloned() {
            return Some(ov);
        }
        if let Some(ref db) = self.sqlite {
            let g = db.lock();
            if let Ok((val, sig)) = g.query_row(
                "SELECT value, signature FROM skin_url_overrides WHERE player = ?1",
                [&lower],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            ) {
                let ov = SkinOverride::CustomProp(ProfileProperty {
                    name: "textures".to_owned(),
                    value: val,
                    signature: sig,
                });
                self.player_overrides.lock().insert(lower, ov.clone());
                return Some(ov);
            }
            if let Ok(sn) = g.query_row(
                "SELECT skin_name FROM skin_overrides WHERE player = ?1",
                [&lower],
                |r| r.get::<_, String>(0),
            ) {
                let ov = SkinOverride::PlayerName(sn);
                self.player_overrides.lock().insert(lower, ov.clone());
                return Some(ov);
            }
        }
        if let (Some(pool), Some(u)) = (&self.mysql, player_uuid)
            && let Ok(mut conn) = pool.get_conn().await
        {
            let sql = format!(
                "SELECT skin_identifier, skin_type FROM `{p}players` WHERE uuid = ? LIMIT 1",
                p = self.table_prefix
            );
            if let Ok(Some((ident, stype))) = conn
                .exec_first::<(Option<String>, Option<String>), _, _>(sql, (u.hyphenated().to_string(),))
                .await
                && let Some(id_str) = ident.filter(|s| !s.is_empty())
            {
                let kind = stype.unwrap_or_default().to_ascii_uppercase();
                if kind == "URL" {
                    let sql_u = format!(
                        "SELECT value, signature FROM `{p}url_skins` WHERE url = ? LIMIT 1",
                        p = self.table_prefix
                    );
                    if let Ok(Some((val, sig))) = conn
                        .exec_first::<(String, String), _, _>(sql_u, (&id_str,))
                        .await
                    {
                        let ov = SkinOverride::CustomProp(ProfileProperty {
                            name: "textures".to_owned(),
                            value: val,
                            signature: (!sig.is_empty()).then_some(sig),
                        });
                        self.player_overrides.lock().insert(lower, ov.clone());
                        return Some(ov);
                    }
                } else {
                    // Could be UUID (SkinsRestorer v15 PLAYER type stores target UUID) or player name!
                    if let Ok(target_u) = uuid::Uuid::parse_str(&id_str) {
                        let sql_ps = format!(
                            "SELECT value, signature FROM `{p}player_skins` WHERE uuid = ? LIMIT 1",
                            p = self.table_prefix
                        );
                        if let Ok(Some((val, sig))) = conn
                            .exec_first::<(String, String), _, _>(sql_ps, (target_u.hyphenated().to_string(),))
                            .await
                            && !val.is_empty()
                        {
                            let ov = SkinOverride::CustomProp(ProfileProperty {
                                name: "textures".to_owned(),
                                value: val,
                                signature: (!sig.is_empty()).then_some(sig),
                            });
                            self.player_overrides.lock().insert(lower, ov.clone());
                            return Some(ov);
                        }
                    }
                    let ov = SkinOverride::PlayerName(id_str.to_ascii_lowercase());
                    self.player_overrides.lock().insert(lower, ov.clone());
                    return Some(ov);
                }
            }
        }
        None
    }

    /// Resolve the signed `textures` property to inject into a player's `GameProfile`.
    /// Existing signed properties on premium logins are preserved unless overridden by `/skin`.
    pub async fn resolve_properties(
        &self,
        username: &str,
        player_uuid: Option<uuid::Uuid>,
        mut existing: Vec<ProfileProperty>,
    ) -> Vec<ProfileProperty> {
        let (enabled, default_skins) = {
            let cfg = self.cfg.read();
            (cfg.enabled, cfg.default_skins.clone())
        };
        if !enabled {
            return existing;
        }

        if let Some(ov) = self.load_override(username, player_uuid).await {
            match ov {
                SkinOverride::CustomProp(prop) => {
                    existing.retain(|p| p.name != "textures");
                    existing.push(prop);
                    return existing;
                }
                SkinOverride::PlayerName(target_skin) => {
                    if let Some(prop) = self.fetch_signed_skin(&target_skin).await {
                        existing.retain(|p| p.name != "textures");
                        existing.push(prop);
                    }
                    return existing;
                }
            }
        }

        // Keep premium player's already-signed skin
        if existing.iter().any(|p| p.name == "textures") {
            return existing;
        }

        // Try fetching Mojang skin matching the player's own username (negative-cached on 404!)
        if let Some(prop) = self.fetch_signed_skin(username).await {
            existing.push(prop);
            return existing;
        }

        // Fallback to configured `default-skins` deterministically by username hash!
        if !default_skins.is_empty() {
            let hash = username
                .bytes()
                .fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
            let pick = &default_skins[hash % default_skins.len()];
            if let Some(prop) = self.fetch_signed_skin(pick).await {
                existing.push(prop);
            }
        }
        existing
    }

    /// Clear cached positive & negative entries for `skin_name` and re-fetch fresh from Mojang (`/skin update`).
    pub async fn fetch_signed_skin_fresh(&self, skin_name: &str) -> Option<ProfileProperty> {
        let lower = skin_name.to_ascii_lowercase();
        self.skin_cache.lock().remove(&lower);
        self.negative_cache.lock().remove(&lower);
        self.fetch_signed_skin_inner(skin_name, true).await
    }

    pub async fn fetch_signed_skin(&self, skin_name: &str) -> Option<ProfileProperty> {
        self.fetch_signed_skin_inner(skin_name, false).await
    }

    /// True if `skin_name` is currently in the negative (non-Mojang 404) cache.
    pub fn is_negatively_cached(&self, skin_name: &str) -> bool {
        let neg_ttl = Duration::from_secs(self.cfg.read().negative_cache_ttl_secs);
        if neg_ttl.is_zero() {
            return false;
        }
        let lower = skin_name.to_ascii_lowercase();
        self.negative_cache
            .lock()
            .get(&lower)
            .is_some_and(|t| Instant::now().duration_since(*t) <= neg_ttl)
    }

    fn note_negative_cache(&self, lower: &str) {
        let neg_ttl = Duration::from_secs(self.cfg.read().negative_cache_ttl_secs);
        if neg_ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut neg = self.negative_cache.lock();
        if neg.len() > 20_000 {
            neg.retain(|_, t| now.duration_since(*t) <= neg_ttl);
            if neg.len() > 20_000 {
                neg.clear();
            }
        }
        neg.insert(lower.to_owned(), now);
    }

    async fn fetch_signed_skin_inner(
        &self,
        skin_name: &str,
        bypass_local_cache: bool,
    ) -> Option<ProfileProperty> {
        let lower = skin_name.to_ascii_lowercase();
        let (ttl, neg_ttl, profile_url, session_url) = {
            let cfg = self.cfg.read();
            (
                Duration::from_secs(cfg.cache_ttl_secs),
                Duration::from_secs(cfg.negative_cache_ttl_secs),
                cfg.mojang_profile_url.clone(),
                cfg.mojang_session_profile_url.clone(),
            )
        };

        if !bypass_local_cache {
            if let Some(c) = self.skin_cache.lock().get(&lower)
                && Instant::now().duration_since(c.fetched_at) <= ttl
            {
                return Some(c.prop.clone());
            }
            if !neg_ttl.is_zero()
                && let Some(&missed_at) = self.negative_cache.lock().get(&lower)
                && Instant::now().duration_since(missed_at) <= neg_ttl
            {
                return None;
            }

            // Check SQLite cache
            if let Some(ref db) = self.sqlite
                && let Ok((val, sig)) = db.lock().query_row(
                    "SELECT value, signature FROM skin_cache WHERE skin_name = ?1",
                    [&lower],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
                )
            {
                let prop = ProfileProperty {
                    name: "textures".to_owned(),
                    value: val,
                    signature: sig,
                };
                self.skin_cache.lock().insert(
                    lower.clone(),
                    CachedSkin {
                        prop: prop.clone(),
                        fetched_at: Instant::now(),
                    },
                );
                return Some(prop);
            }

            // Check SkinsRestorer v15 MySQL `sr_player_skins` cache
            if let Some(ref pool) = self.mysql
                && let Ok(mut conn) = pool.get_conn().await
            {
                let sql = format!(
                    "SELECT value, signature FROM `{p}player_skins` WHERE LOWER(last_known_name) = ? LIMIT 1",
                    p = self.table_prefix
                );
                if let Ok(Some((val, sig))) = conn
                    .exec_first::<(String, String), _, _>(sql, (&lower,))
                    .await
                    && !val.is_empty()
                {
                    let prop = ProfileProperty {
                        name: "textures".to_owned(),
                        value: val,
                        signature: (!sig.is_empty()).then_some(sig),
                    };
                    self.skin_cache.lock().insert(
                        lower.clone(),
                        CachedSkin {
                            prop: prop.clone(),
                            fetched_at: Instant::now(),
                        },
                    );
                    return Some(prop);
                }
            }
        }

        if !Self::is_valid_skin_name(skin_name) {
            return None;
        }
        // 1. Resolve username -> UUID
        let u_url = format!("{}/{}", profile_url.trim_end_matches('/'), skin_name);
        let resp = self
            .http
            .get(&u_url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .ok()?;

        if resp.status().as_u16() == 404 || resp.status().as_u16() == 204 {
            // Definitive non-Mojang username -> populate negative cache!
            self.note_negative_cache(&lower);
            return None;
        }
        if !resp.status().is_success() {
            // Transient rate-limit / 5xx: do NOT negatively cache
            return None;
        }

        let val = resp.json::<serde_json::Value>().await.ok()?;
        let Some(uuid_str) = val.get("id").and_then(|v| v.as_str()).map(ToOwned::to_owned) else {
            self.note_negative_cache(&lower);
            return None;
        };
        if uuid::Uuid::parse_str(&uuid_str).is_err() {
            return None;
        }

        // 2. Fetch signed textures from sessionserver
        let s_url = format!(
            "{}/{}?unsigned=false",
            session_url.trim_end_matches('/'),
            uuid_str
        );
        let prof_resp = self
            .http
            .get(&s_url)
            .timeout(Duration::from_secs(4))
            .send()
            .await
            .ok()?;
        if prof_resp.status().as_u16() == 404 || prof_resp.status().as_u16() == 204 {
            self.note_negative_cache(&lower);
            return None;
        }
        let prof = prof_resp.json::<ProfileResp>().await.ok()?;

        let raw = prof.properties.into_iter().find(|p| p.name == "textures")?;
        let prop = ProfileProperty {
            name: raw.name,
            value: raw.value,
            signature: raw.signature,
        };

        self.negative_cache.lock().remove(&lower);
        self.skin_cache.lock().insert(
            lower.clone(),
            CachedSkin {
                prop: prop.clone(),
                fetched_at: Instant::now(),
            },
        );
        if let Some(ref db) = self.sqlite {
            let _ = db.lock().execute(
                "INSERT INTO skin_cache (skin_name, value, signature) VALUES (?1, ?2, ?3)
                 ON CONFLICT(skin_name) DO UPDATE SET value=excluded.value, signature=excluded.signature",
                rusqlite::params![lower, prop.value, prop.signature],
            );
        }
        if let Some(ref pool) = self.mysql
            && let Ok(parsed_u) = uuid::Uuid::parse_str(&uuid_str)
            && let Ok(mut conn) = pool.get_conn().await
        {
            let sql = format!(
                "INSERT INTO `{p}player_skins` (uuid, last_known_name, value, signature, timestamp) VALUES (?, ?, ?, ?, ?) \
                 ON DUPLICATE KEY UPDATE last_known_name=VALUES(last_known_name), value=VALUES(value), signature=VALUES(signature), timestamp=VALUES(timestamp)",
                p = self.table_prefix
            );
            let _ = conn
                .exec_drop(
                    sql,
                    (
                        parsed_u.hyphenated().to_string(),
                        skin_name,
                        &prop.value,
                        prop.signature.as_deref().unwrap_or(""),
                        now_secs(),
                    ),
                )
                .await;
        }
        Some(prop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_ssrf_skin_urls_and_allows_public_https() {
        assert!(SkinService::validate_public_skin_url("https://textures.minecraft.net/skin.png").is_ok());
        assert!(SkinService::validate_public_skin_url("http://127.0.0.1/skin.png").is_err());
        assert!(SkinService::validate_public_skin_url("http://localhost:8080/a.png").is_err());
        assert!(SkinService::validate_public_skin_url("http://169.254.169.254/latest/meta-data").is_err());
        assert!(SkinService::validate_public_skin_url("http://10.0.0.1/skin.png").is_err());
        assert!(SkinService::validate_public_skin_url("http://192.168.1.5/skin.png").is_err());
        assert!(SkinService::validate_public_skin_url("file:///etc/passwd").is_err());
        // [BP-H6] IPv4-mapped IPv6 private/loopback/metadata MUST be blocked!
        assert!(SkinService::validate_public_skin_url("http://[::ffff:127.0.0.1]/skin.png").is_err());
        assert!(SkinService::validate_public_skin_url("http://[::ffff:169.254.169.254]/meta").is_err());
        assert!(SkinService::validate_public_skin_url("http://[::ffff:10.0.0.1]/skin.png").is_err());
        assert!(SkinService::validate_public_skin_url("http://[::ffff:100.64.0.1]/skin.png").is_err());
        // [BP-M4] Skin name validation blocks path/query injection
        assert!(SkinService::is_valid_skin_name("Notch"));
        assert!(!SkinService::is_valid_skin_name("../admin"));
        assert!(!SkinService::is_valid_skin_name("Notch?x=1"));
        assert!(!SkinService::is_valid_skin_name("Notch#frag"));
        assert!(!SkinService::is_valid_skin_name("TooLongSkinName17"));
    }

    #[tokio::test]
    async fn negative_cache_cooldown_and_defer_servers_work() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_c = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                hits_c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await;
            }
        });

        let cfg = SkinsConfig {
            enabled: true,
            negative_cache_ttl_secs: 60,
            cooldown_secs: 30,
            defer_refresh_servers: vec!["uhc".into()],
            mojang_profile_url: format!("http://{addr}/profiles"),
            ..Default::default()
        };
        let svc = SkinService::new(cfg, reqwest::Client::new()).unwrap();

        // Invalid/overlong/path-injection names are rejected locally with 0 HTTP hits
        assert!(svc.fetch_signed_skin("CrackedNoMojang99").await.is_none()); // 17 chars (>16)
        assert!(svc.fetch_signed_skin("../admin").await.is_none());
        assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0);

        // First miss for a valid 16-char username calls HTTP once; second call hits negative cache (0 extra HTTP hits!)
        assert!(svc.fetch_signed_skin("CrackedNoMojang9").await.is_none());
        assert!(svc.is_negatively_cached("CrackedNoMojang9"));
        assert!(svc.fetch_signed_skin("CrackedNoMojang9").await.is_none());
        assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);

        // Cooldown blocks second call immediately, bypass skips cooldown
        assert!(svc.check_and_record_cooldown("PlayerA", false).is_none());
        assert!(svc.check_and_record_cooldown("PlayerA", false).is_some());
        assert!(svc.check_and_record_cooldown("PlayerA", true).is_none());

        // Defer refresh servers check
        assert!(svc.should_defer_refresh("UHC"));
        assert!(!svc.should_defer_refresh("lobby"));
    }
}
