//! Standalone online-mode runtime & public-edge connection protection:
//! - [`OnlineAuthRuntime`]: server-wide RSA-1024 keypair, pooled Mojang HTTPS
//!   client, and bounded concurrency semaphores for RSA decryption and
//!   `hasJoined` verification (all off the tick thread and off Tokio async
//!   worker threads for CPU-bound RSA).
//! - [`ConnectionThrottle`]: bounded-memory per-IP login cooldown matching
//!   Bukkit/Paper `connection-throttle`.
//! - [`PrePlaySlots`]: RAII cap on simultaneous unauthenticated sockets in
//!   Handshake/Status/Login before `LoginAcknowledged`, preventing login floods
//!   from exhausting play connection slots.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use beichen_online_auth::{
    DEFAULT_MOJANG_SESSION_URL, HasJoinedError, HttpClient, ServerKeypair, VerifiedMojangProfile,
    build_http_client, minecraft_server_hash, verify_has_joined,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use tokio::sync::Semaphore;

use crate::config::Config;

/// Maximum entries kept in [`ConnectionThrottle`]; bounds RAM under IP-flooding.
const MAX_THROTTLE_ENTRIES: usize = 16_384;

/// Maximum RSA ciphertext length accepted before acquiring an RSA decrypt permit.
/// Standard RSA-1024 PKCS#1 v1.5 ciphertext is 128 bytes.
const MAX_RSA_CIPHERTEXT_BYTES: usize = 256;

/// Shared online-mode authentication runtime created once per listener when
/// `online-mode=true`.
pub(crate) struct OnlineAuthRuntime {
    pub keypair: ServerKeypair,
    http: HttpClient,
    rsa_sem: Arc<Semaphore>,
    auth_sem: Arc<Semaphore>,
    session_url: String,
}

impl OnlineAuthRuntime {
    /// Generate the server's RSA-1024 keypair off the async worker thread and
    /// construct the shared pooled HTTPS client.
    pub(crate) async fn init(cfg: &Config) -> anyhow::Result<Arc<Self>> {
        let keypair = tokio::task::spawn_blocking(ServerKeypair::generate)
            .await
            .map_err(|e| anyhow::anyhow!("RSA keypair generation task failed: {e}"))??;
        let http = build_http_client()?;
        let session_url = cfg
            .session_server_url
            .clone()
            .unwrap_or_else(|| DEFAULT_MOJANG_SESSION_URL.to_string());
        let rsa_permits = cfg.max_concurrent_rsa.max(1);
        let auth_permits = cfg.max_concurrent_auth.max(1);
        Ok(Arc::new(Self {
            keypair,
            http,
            rsa_sem: Arc::new(Semaphore::new(rsa_permits)),
            auth_sem: Arc::new(Semaphore::new(auth_permits)),
            session_url,
        }))
    }

    /// Decrypt the client's RSA-encrypted shared secret and verify token on the
    /// blocking thread pool, bounded by [`Self::rsa_sem`] and `deadline`.
    ///
    /// Returns a uniform opaque error for every malformed ciphertext or length
    /// mismatch so callers never leak PKCS#1 v1.5 padding distinctions.
    pub(crate) async fn decrypt_key_response(
        &self,
        keybytes: Vec<u8>,
        encrypted_challenge: Vec<u8>,
        deadline: tokio::time::Instant,
    ) -> Result<([u8; 16], Vec<u8>), &'static str> {
        if keybytes.is_empty()
            || keybytes.len() > MAX_RSA_CIPHERTEXT_BYTES
            || encrypted_challenge.is_empty()
            || encrypted_challenge.len() > MAX_RSA_CIPHERTEXT_BYTES
        {
            return Err("invalid ciphertext length");
        }
        let _permit = tokio::time::timeout_at(deadline, self.rsa_sem.clone().acquire_owned())
            .await
            .map_err(|_| "rsa decrypt timed out")?
            .map_err(|_| "rsa semaphore closed")?;

        let keypair = self.keypair.clone();
        let decrypted = tokio::time::timeout_at(
            deadline,
            tokio::task::spawn_blocking(move || -> Result<([u8; 16], Vec<u8>), &'static str> {
                let secret = keypair
                    .decrypt_pkcs1v15(&keybytes)
                    .map_err(|_| "rsa decrypt failed")?;
                let token = keypair
                    .decrypt_pkcs1v15(&encrypted_challenge)
                    .map_err(|_| "rsa decrypt failed")?;
                let secret_arr: [u8; 16] = secret
                    .try_into()
                    .map_err(|_| "invalid shared secret length")?;
                Ok((secret_arr, token))
            }),
        )
        .await
        .map_err(|_| "rsa decrypt timed out")?
        .map_err(|_| "rsa decrypt task failed")??;

        Ok(decrypted)
    }

    /// Verify a player's session against Mojang's `hasJoined` endpoint, bounded
    /// by [`Self::auth_sem`] and `deadline`.
    pub(crate) async fn verify_session(
        &self,
        username: &str,
        shared_secret: &[u8; 16],
        client_ip: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Result<VerifiedMojangProfile, HasJoinedError> {
        let _permit = tokio::time::timeout_at(deadline, self.auth_sem.clone().acquire_owned())
            .await
            .map_err(|_| HasJoinedError::AuthServersDown("auth queue timed out".into()))?
            .map_err(|_| HasJoinedError::AuthServersDown("auth semaphore closed".into()))?;

        let server_hash = minecraft_server_hash("", shared_secret, self.keypair.public_key_der());
        match tokio::time::timeout_at(
            deadline,
            verify_has_joined(&self.http, &self.session_url, username, &server_hash, client_ip),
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
