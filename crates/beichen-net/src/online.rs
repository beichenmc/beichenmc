//! Standalone online-mode runtime & public-edge connection protection:
//! - [`OnlineAuthRuntime`]: pooled Mojang HTTPS client and bounded concurrency
//!   semaphore for `hasJoined` verification (26.4 uses per-connection ephemeral
//!   X25519 + HKDF-SHA256 key exchange via [`beichen_online_auth::SessionKeys264`]).
//! - [`ConnectionThrottle`]: bounded-memory per-IP login cooldown matching
//!   Bukkit/Paper `connection-throttle`.
//! - [`PrePlaySlots`]: RAII cap on simultaneous unauthenticated sockets in
//!   Handshake/Status/Login before `LoginAcknowledged`, preventing login floods
//!   from exhausting play connection slots.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beichen_online_auth::{
    DEFAULT_MOJANG_SESSION_URL, HasJoinedError, HttpClient, VerifiedMojangProfile,
    build_http_client, verify_has_joined,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use tokio::sync::Semaphore;

use crate::config::Config;

/// Maximum entries kept in [`ConnectionThrottle`]; bounds RAM under IP-flooding.
const MAX_THROTTLE_ENTRIES: usize = 16_384;

/// Shared online-mode authentication runtime created once per listener when
/// `online-mode=true`.
pub(crate) struct OnlineAuthRuntime {
    http: HttpClient,
    auth_sem: Arc<Semaphore>,
    session_url: String,
}

impl OnlineAuthRuntime {
    /// Construct the shared pooled HTTPS client for Mojang `hasJoined` verification.
    pub(crate) async fn init(cfg: &Config) -> anyhow::Result<Arc<Self>> {
        let http = build_http_client()?;
        let session_url = cfg
            .session_server_url
            .clone()
            .unwrap_or_else(|| DEFAULT_MOJANG_SESSION_URL.to_string());
        let auth_permits = cfg.max_concurrent_auth.max(1);
        Ok(Arc::new(Self {
            http,
            auth_sem: Arc::new(Semaphore::new(auth_permits)),
            session_url,
        }))
    }

    /// Verify a player's 26.4 Base32-hex auth digest against Mojang's `hasJoined`
    /// endpoint, bounded by [`Self::auth_sem`] and `deadline`.
    pub(crate) async fn verify_session(
        &self,
        username: &str,
        server_hash: &str,
        client_ip: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<VerifiedMojangProfile, HasJoinedError> {
        let _permit = tokio::time::timeout_at(deadline, self.auth_sem.clone().acquire_owned())
            .await
            .map_err(|_| HasJoinedError::AuthServersDown("auth queue timed out".into()))?
            .map_err(|_| HasJoinedError::AuthServersDown("auth semaphore closed".into()))?;

        match tokio::time::timeout_at(
            deadline,
            verify_has_joined(&self.http, &self.session_url, username, server_hash, client_ip),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(HasJoinedError::AuthServersDown(
                "Mojang hasJoined timed out".into(),
            )),
        }
    }
}

/// Per-IP login cooldown (matching Paper/Bukkit `connection-throttle`).
///
/// Tracks only login attempts (not status pings, so a server-list refresh
/// followed immediately by Join is never throttled). Memory is strictly capped
/// at [`MAX_THROTTLE_ENTRIES`].
pub(crate) struct ConnectionThrottle {
    cooldown: Duration,
    last_seen: Mutex<FxHashMap<IpAddr, Instant>>,
}

impl ConnectionThrottle {
    pub(crate) fn new(cooldown_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            cooldown: Duration::from_millis(cooldown_ms),
            last_seen: Mutex::new(FxHashMap::default()),
        })
    }

    /// Check and record one login attempt from `addr` at `now`.
    /// Returns `true` if allowed, `false` if throttled.
    pub(crate) fn admit(&self, addr: IpAddr, now: Instant) -> bool {
        if self.cooldown.is_zero() {
            return true;
        }
        let ip = addr.to_canonical();
        let mut map = self.last_seen.lock();
        if let Some(&prev) = map.get(&ip)
            && now.saturating_duration_since(prev) < self.cooldown
        {
            return false;
        }
        if map.len() >= MAX_THROTTLE_ENTRIES && !map.contains_key(&ip) {
            let cooldown = self.cooldown;
            map.retain(|_, &mut t| now.saturating_duration_since(t) < cooldown);
            if map.len() >= MAX_THROTTLE_ENTRIES {
                // Still saturated under an active flood: drop the oldest entry
                // so tracking stays bounded without panicking or allocating unboundedly.
                if let Some((&oldest_ip, _)) = map.iter().min_by_key(|(_, t)| **t) {
                    map.remove(&oldest_ip);
                }
            }
        }
        map.insert(ip, now);
        true
    }
}

/// Admission gate for unauthenticated / pre-play sockets (Handshake, Status,
/// Login). Each [`PrePlaySlot`] is released as soon as login completes so
/// active players never compete with unauthenticated connection floods.
pub(crate) struct PrePlaySlots {
    max_total: usize,
    max_per_ip: usize,
    open: Arc<Mutex<PrePlayCounts>>,
}

#[derive(Default)]
struct PrePlayCounts {
    total: usize,
    per_ip: FxHashMap<IpAddr, usize>,
}

pub(crate) struct PrePlaySlot {
    open: Arc<Mutex<PrePlayCounts>>,
    ip: Option<IpAddr>,
}

impl PrePlaySlots {
    /// A zero cap disables that bound.
    pub(crate) fn new(max_total: usize, max_per_ip: usize) -> Self {
        let cap = |n: usize| if n == 0 { usize::MAX } else { n };
        Self {
            max_total: cap(max_total),
            max_per_ip: cap(max_per_ip),
            open: Arc::new(Mutex::new(PrePlayCounts::default())),
        }
    }

    /// Acquire one pre-play slot. When `exempt_per_ip` is true (loopback or
    /// Velocity proxy traffic), only the total bound is checked.
    pub(crate) fn admit(&self, addr: IpAddr, exempt_per_ip: bool) -> Option<PrePlaySlot> {
        let mut open = self.open.lock();
        if open.total >= self.max_total {
            return None;
        }
        let tracked_ip = if exempt_per_ip {
            None
        } else {
            let ip = addr.to_canonical();
            if open.per_ip.get(&ip).copied().unwrap_or(0) >= self.max_per_ip {
                return None;
            }
            *open.per_ip.entry(ip).or_insert(0) += 1;
            Some(ip)
        };
        open.total += 1;
        Some(PrePlaySlot {
            open: self.open.clone(),
            ip: tracked_ip,
        })
    }
}

impl Drop for PrePlaySlot {
    fn drop(&mut self) {
        let mut open = self.open.lock();
        open.total -= 1;
        if let Some(ip) = self.ip
            && let Some(n) = open.per_ip.get_mut(&ip)
        {
            *n -= 1;
            if *n == 0 {
                open.per_ip.remove(&ip);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn connection_throttle_enforces_cooldown_and_canonicalizes_v4_mapped_v6() {
        let throttle = ConnectionThrottle::new(4_000);
        let t0 = Instant::now();
        let v4 = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10));
        let v4_mapped = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc633, 0x640a));
        let other = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 11));

        assert!(throttle.admit(v4, t0), "first attempt is admitted");
        assert!(!throttle.admit(v4, t0 + Duration::from_millis(500)), "immediate retry is throttled");
        assert!(!throttle.admit(v4_mapped, t0 + Duration::from_millis(1000)), "IPv4-mapped IPv6 shares cooldown");
        assert!(throttle.admit(other, t0 + Duration::from_millis(100)), "other IP is unaffected");
        assert!(throttle.admit(v4, t0 + Duration::from_millis(4_000)), "retry after cooldown succeeds");
    }

    #[test]
    fn connection_throttle_zero_disables_rate_limit() {
        let throttle = ConnectionThrottle::new(0);
        let t0 = Instant::now();
        let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
        for _ in 0..10 {
            assert!(throttle.admit(ip, t0));
        }
    }

    #[test]
    fn pre_play_slots_enforce_total_and_per_ip_caps_and_release_on_drop() {
        let slots = PrePlaySlots::new(3, 2);
        let ip1 = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 2));

        let s1 = slots.admit(ip1, false).expect("slot 1");
        let s2 = slots.admit(ip1, false).expect("slot 2");
        assert!(slots.admit(ip1, false).is_none(), "per-IP cap of 2 reached");
        let s3 = slots.admit(ip2, false).expect("slot 3 on different IP");
        assert!(slots.admit(ip2, false).is_none(), "total cap of 3 reached");

        drop(s1);
        let s4 = slots.admit(ip1, false).expect("freed slot admitted again");
        drop((s2, s3, s4));
        assert_eq!(slots.open.lock().total, 0);
        assert!(slots.open.lock().per_ip.is_empty());
    }
}
