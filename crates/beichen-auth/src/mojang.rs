//! FastLogin-compatible Mojang Profile Resolver with sliding-window rate limiting,
//! positive/negative TTL cache, fallback endpoint, and explicit rate-limit/network errors
//! so callers can fail-closed rather than misclassifying premium players as cracked.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use uuid::Uuid;

/// Outcome of querying Mojang for a username's premium status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MojangLookup {
    /// Username belongs to a paid Mojang account with this canonical UUID & name.
    Premium { uuid: Uuid, canonical_name: String },
    /// Mojang explicitly answered 204/404: no paid account holds this username.
    Cracked,
    /// Local rate limit exhausted (`mojang_request_limit_per_10m`) or Mojang returned 429.
    RateLimited,
    /// Network / upstream 5xx / parse failure.
    Error(String),
}

#[derive(Debug, Clone)]
struct CacheEntry {
    result: Option<(Uuid, String)>,
    fetched_at: Instant,
}

#[derive(Debug, Deserialize)]
struct MojangProfileResp {
    id: String,
    name: String,
}

pub struct MojangResolver {
    http: reqwest::Client,
    primary_url: String,
    fallback_url: Option<String>,
    pos_ttl: Duration,
    neg_ttl: Duration,
    max_per_10m: u32,
    cache: Mutex<FxHashMap<String, CacheEntry>>,
    request_timestamps: Mutex<VecDeque<Instant>>,
}

impl MojangResolver {
    pub fn new(
        http: reqwest::Client,
        primary_url: String,
        fallback_url: Option<String>,
        pos_ttl: Duration,
        neg_ttl: Duration,
        max_per_10m: u32,
    ) -> Self {
        Self {
            http,
            primary_url,
            fallback_url,
            pos_ttl,
            neg_ttl,
            max_per_10m,
            cache: Mutex::new(FxHashMap::default()),
            request_timestamps: Mutex::new(VecDeque::new()),
        }
    }

    /// Look up `username` against cache first, then Mojang API (with optional fallback URL).
    pub async fn lookup_username(&self, username: &str) -> MojangLookup {
        let lower = username.to_ascii_lowercase();
        let now = Instant::now();
        {
            let cache = self.cache.lock();
            if let Some(entry) = cache.get(&lower) {
                let ttl = if entry.result.is_some() {
                    self.pos_ttl
                } else {
                    self.neg_ttl
                };
                if now.duration_since(entry.fetched_at) <= ttl {
                    return match &entry.result {
                        Some((uuid, name)) => MojangLookup::Premium {
                            uuid: *uuid,
                            canonical_name: name.clone(),
                        },
                        None => MojangLookup::Cracked,
                    };
                }
            }
        }

        if !self.consume_rate_token(now) {
            return MojangLookup::RateLimited;
        }

        let res = self.fetch_from_url(&self.primary_url, username).await;
        let final_res = match res {
            MojangLookup::Error(_) | MojangLookup::RateLimited => {
                if let Some(ref fb) = self.fallback_url {
                    self.fetch_from_url(fb, username).await
                } else {
                    res
                }
            }
            other => other,
        };

        match &final_res {
            MojangLookup::Premium {
                uuid,
                canonical_name,
            } => {
                let mut cache = self.cache.lock();
                if cache.len() > 20_000 {
                    cache.clear();
                }
                cache.insert(
                    lower,
                    CacheEntry {
                        result: Some((*uuid, canonical_name.clone())),
                        fetched_at: Instant::now(),
                    },
                );
            }
            MojangLookup::Cracked => {
                let mut cache = self.cache.lock();
                if cache.len() > 20_000 {
                    cache.clear();
                }
                cache.insert(
                    lower,
                    CacheEntry {
                        result: None,
                        fetched_at: Instant::now(),
                    },
                );
            }
            MojangLookup::RateLimited | MojangLookup::Error(_) => {}
        }

        final_res
    }

    /// Seed the positive cache directly (e.g. after a verified Mojang `hasJoined` login).
    pub fn insert_verified(&self, username: &str, uuid: Uuid) {
        self.cache.lock().insert(
            username.to_ascii_lowercase(),
            CacheEntry {
                result: Some((uuid, username.to_owned())),
                fetched_at: Instant::now(),
            },
        );
    }

    pub fn invalidate(&self, username: &str) {
        self.cache.lock().remove(&username.to_ascii_lowercase());
    }

    fn consume_rate_token(&self, now: Instant) -> bool {
        if self.max_per_10m == 0 {
            return true;
        }
        let window = Duration::from_secs(600);
        let mut q = self.request_timestamps.lock();
        while let Some(&front) = q.front() {
            if now.duration_since(front) > window {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= self.max_per_10m as usize {
            return false;
        }
        q.push_back(now);
        true
    }

    /// Validate that a username is safe for Mojang profile API path interpolation (`[A-Za-z0-9_]{1,16}`).
    pub fn is_valid_mojang_username(username: &str) -> bool {
        !username.is_empty()
            && username.len() <= 16
            && username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }

    async fn fetch_from_url(&self, base_url: &str, username: &str) -> MojangLookup {
        if !Self::is_valid_mojang_username(username) {
            return MojangLookup::Error(format!("invalid Mojang username `{username}`"));
        }
        let url = format!("{}/{}", base_url.trim_end_matches('/'), username);
        let resp = match self.http.get(&url).send().await {
            Ok(r) => r,
            Err(e) => return MojangLookup::Error(format!("http error: {e}")),
        };
        let status = resp.status().as_u16();
        match status {
            200 => match resp.json::<MojangProfileResp>().await {
                Ok(p) => match Uuid::parse_str(&p.id) {
                    Ok(uuid) => MojangLookup::Premium {
                        uuid,
                        canonical_name: p.name,
                    },
                    Err(e) => MojangLookup::Error(format!("invalid mojang uuid `{}`: {e}", p.id)),
                },
                Err(e) => MojangLookup::Error(format!("invalid mojang json: {e}")),
            },
            204 | 404 => MojangLookup::Cracked,
            429 => MojangLookup::RateLimited,
            other => MojangLookup::Error(format!("mojang HTTP {other}")),
        }
    }
}


#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn rejects_path_and_query_injection_usernames() {
        assert!(MojangResolver::is_valid_mojang_username("Notch"));
        assert!(MojangResolver::is_valid_mojang_username("Player_123"));
        assert!(!MojangResolver::is_valid_mojang_username(""));
        assert!(!MojangResolver::is_valid_mojang_username("../admin"));
        assert!(!MojangResolver::is_valid_mojang_username("Notch?x=1"));
        assert!(!MojangResolver::is_valid_mojang_username("Notch#frag"));
        assert!(!MojangResolver::is_valid_mojang_username("a/b"));
        assert!(!MojangResolver::is_valid_mojang_username("has space"));
        assert!(!MojangResolver::is_valid_mojang_username("TooLongUsername17"));
    }
}
