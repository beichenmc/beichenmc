//! Edge Anti-Bot & Handshake Firewall (Sonar / LimboFilter / FlameCord equivalent in Rust).
//!
//! Enforces:
//! - Exact IP and **CIDR IPv4/IPv6 range** blocklists (`blocked-ips`, hot-reloadable on `SIGHUP`)
//! - Per-IP sliding-window connection rate limits, concurrent connection caps, and global cap
//! - Optional `ping-before-join` verification & Velocity `login-ratelimit`
//! - Optional Sonar-style **in-process Limbo bot verification challenge** (`off` | `under-attack` | `always`)
//!   with automatic global CPS attack detection and verified-IP caching!

use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beichen_auth::ip_matches_pattern;
use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;

use crate::config::{AntiBotConfig, BotVerifyMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    BlockedIp,
    GlobalCap,
    PerIpConcurrentCap,
    RateLimited,
    PingRequired,
    LoginCooldown,
}

impl RejectReason {
    pub fn user_message(self) -> &'static str {
        match self {
            Self::BlockedIp => "Connection blocked by proxy firewall.",
            Self::GlobalCap => "Proxy is at maximum connection capacity.",
            Self::PerIpConcurrentCap => "Too many simultaneous connections from your IP.",
            Self::RateLimited => "You are connecting too fast. Please wait a moment.",
            Self::PingRequired => "Please refresh your server list before joining.",
            Self::LoginCooldown => "You are logging in too fast. Please wait a few seconds.",
        }
    }
}

/// Lightweight per-player sliding 1-second rate limiter for Velocity `command-rate-limit`
/// and `tab-complete-rate-limit`.
#[derive(Debug)]
pub struct SlidingRateLimiter {
    limit_per_sec: u32,
    events: VecDeque<Instant>,
}

impl SlidingRateLimiter {
    pub fn new(limit_per_sec: u32) -> Self {
        Self {
            limit_per_sec,
            events: VecDeque::with_capacity(limit_per_sec.min(64) as usize),
        }
    }

    /// Returns `true` if allowed, `false` if the player exceeded `limit_per_sec` in the last 1s.
    #[inline]
    pub fn allow(&mut self) -> bool {
        self.allow_at(Instant::now())
    }

    /// [`allow`](Self::allow) evaluated at an explicit instant (deterministic tests).
    /// A denied attempt is NOT recorded, so recovery happens exactly one window
    /// after the last *allowed* event, never extended by continued typing.
    pub fn allow_at(&mut self, now: Instant) -> bool {
        if self.limit_per_sec == 0 {
            return true;
        }
        let cutoff = now - Duration::from_secs(1);
        while self.events.front().is_some_and(|&t| t < cutoff) {
            self.events.pop_front();
        }
        if self.events.len() >= self.limit_per_sec as usize {
            return false;
        }
        self.events.push_back(now);
        true
    }
}

pub struct AntiBotFirewall {
    cfg: RwLock<AntiBotConfig>,
    global_active: AtomicUsize,
    total_rejected: AtomicU64,
    per_ip_active: Mutex<FxHashMap<IpAddr, usize>>,
    per_ip_rates: Mutex<FxHashMap<IpAddr, VecDeque<Instant>>>,
    pinged_ips: Mutex<FxHashMap<IpAddr, Instant>>,
    last_login_per_ip: Mutex<FxHashMap<IpAddr, Instant>>,
    /// Global accepted connections over the last 1 second for `under-attack` auto-detection.
    recent_global_accepts: Mutex<VecDeque<Instant>>,
    /// IPs that have passed Sonar-style Limbo verification (`ip -> verified_at`).
    verified_ips: Mutex<FxHashMap<IpAddr, Instant>>,
}

/// RAII guard that decrements active connection counts on drop.
pub struct ConnectionPermit<'a> {
    fw: &'a AntiBotFirewall,
    ip: IpAddr,
}

impl Drop for ConnectionPermit<'_> {
    fn drop(&mut self) {
        self.fw.release(self.ip);
    }
}

impl AntiBotFirewall {
    pub fn new(cfg: AntiBotConfig) -> Self {
        Self {
            cfg: RwLock::new(cfg),
            global_active: AtomicUsize::new(0),
            total_rejected: AtomicU64::new(0),
            per_ip_active: Mutex::new(FxHashMap::default()),
            per_ip_rates: Mutex::new(FxHashMap::default()),
            pinged_ips: Mutex::new(FxHashMap::default()),
            last_login_per_ip: Mutex::new(FxHashMap::default()),
            recent_global_accepts: Mutex::new(VecDeque::with_capacity(64)),
            verified_ips: Mutex::new(FxHashMap::default()),
        }
    }

    /// Hot-reload firewall rules (`blocked-ips` CIDRs, caps, rate limits, bot challenge mode).
    pub fn reload_config(&self, new_cfg: AntiBotConfig) {
        *self.cfg.write() = new_cfg;
    }

    pub fn verify_timeout(&self) -> Duration {
        Duration::from_secs(self.cfg.read().verify_timeout_secs.max(3))
    }

    pub fn try_accept(&self, ip: IpAddr) -> Result<ConnectionPermit<'_>, RejectReason> {
        let ip = ip.to_canonical();
        let cfg = self.cfg.read().clone();
        if !cfg.enabled {
            self.global_active.fetch_add(1, Ordering::Relaxed);
            *self.per_ip_active.lock().entry(ip).or_insert(0) += 1;
            return Ok(ConnectionPermit { fw: self, ip });
        }

        // Exact IP AND CIDR range blocklist check!
        if cfg.blocked_ips.iter().any(|pat| ip_matches_pattern(ip, pat)) {
            self.total_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectReason::BlockedIp);
        }

        // Track global CPS for `under-attack` auto-triggering
        {
            let now = Instant::now();
            let cutoff = now - Duration::from_secs(1);
            let mut g = self.recent_global_accepts.lock();
            while g.front().is_some_and(|&t| t < cutoff) {
                g.pop_front();
            }
            if g.len() < 4096 {
                g.push_back(now);
            }
        }

        // Sliding 60s rate limit per IP
        if cfg.connections_per_ip_per_minute > 0 {
            let now = Instant::now();
            const MAX_IP_RATES: usize = 50_000;
            let cutoff = now - Duration::from_secs(60);
            let mut rates = self.per_ip_rates.lock();
            if rates.len() > 10_000 {
                rates.retain(|_, q| q.back().is_some_and(|&t| t >= cutoff));
            }
            if !rates.contains_key(&ip) && rates.len() >= MAX_IP_RATES {
                rates.clear();
            }
            let q = rates.entry(ip).or_default();
            while q.front().is_some_and(|&t| t < cutoff) {
                q.pop_front();
            }
            if q.len() >= cfg.connections_per_ip_per_minute as usize {
                self.total_rejected.fetch_add(1, Ordering::Relaxed);
                return Err(RejectReason::RateLimited);
            }
            q.push_back(now);
        }

        let prev_global = self.global_active.fetch_add(1, Ordering::Relaxed);
        if prev_global >= cfg.max_global_connections {
            self.global_active.fetch_sub(1, Ordering::Relaxed);
            self.total_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectReason::GlobalCap);
        }

        {
            let mut active = self.per_ip_active.lock();
            let entry = active.entry(ip).or_insert(0);
            if *entry >= cfg.max_connections_per_ip {
                self.global_active.fetch_sub(1, Ordering::Relaxed);
                self.total_rejected.fetch_add(1, Ordering::Relaxed);
                return Err(RejectReason::PerIpConcurrentCap);
            }
            *entry += 1;
        }

        Ok(ConnectionPermit { fw: self, ip })
    }

    fn release(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        self.global_active.fetch_sub(1, Ordering::Relaxed);
        let mut active = self.per_ip_active.lock();
        if let Some(cnt) = active.get_mut(&ip) {
            *cnt = cnt.saturating_sub(1);
            if *cnt == 0 {
                active.remove(&ip);
            }
        }
    }

    pub fn record_status_ping(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        let ttl = Duration::from_secs(self.cfg.read().ping_ttl_secs);
        let mut pings = self.pinged_ips.lock();
        const MAX_PINGED_IPS: usize = 50_000;
        let now = Instant::now();
        if pings.len() > 10_000 {
            pings.retain(|_, &mut t| now.duration_since(t) <= ttl);
        }
        if !pings.contains_key(&ip) && pings.len() >= MAX_PINGED_IPS {
            pings.clear();
        }
        pings.insert(ip, now);
    }

    pub fn check_login_allowed(&self, ip: IpAddr) -> Result<(), RejectReason> {
        let ip = ip.to_canonical();
        let (enabled, ping_before, ttl_secs) = {
            let cfg = self.cfg.read();
            (cfg.enabled, cfg.ping_before_join, cfg.ping_ttl_secs)
        };
        if !enabled || !ping_before {
            return Ok(());
        }
        let pings = self.pinged_ips.lock();
        let ttl = Duration::from_secs(ttl_secs);
        if let Some(&t) = pings.get(&ip)
            && Instant::now().duration_since(t) <= ttl
        {
            return Ok(());
        }
        self.total_rejected.fetch_add(1, Ordering::Relaxed);
        Err(RejectReason::PingRequired)
    }

    /// Enforce Velocity's `advanced.login-ratelimit` (milliseconds between login attempts per IP; `0` = disabled).
    pub fn check_login_ratelimit(&self, ip: IpAddr, cooldown_ms: u64) -> Result<(), RejectReason> {
        let ip = ip.to_canonical();
        if cooldown_ms == 0 {
            return Ok(());
        }
        let now = Instant::now();
        let min_gap = Duration::from_millis(cooldown_ms);
        const MAX_LOGIN_RL_IPS: usize = 50_000;
        let mut map = self.last_login_per_ip.lock();
        if map.len() > 20_000 {
            map.retain(|_, &mut t| now.duration_since(t) <= min_gap * 4);
        }
        if !map.contains_key(&ip) && map.len() >= MAX_LOGIN_RL_IPS {
            map.clear();
        }
        if let Some(&last) = map.get(&ip)
            && now.duration_since(last) < min_gap
        {
            self.total_rejected.fetch_add(1, Ordering::Relaxed);
            return Err(RejectReason::LoginCooldown);
        }
        map.insert(ip, now);
        Ok(())
    }

    /// Whether `ip` must complete the Sonar-style Limbo protocol/teleport verification challenge.
    pub fn needs_bot_verification(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        let (enabled, mode, cps_thresh, cache_ttl) = {
            let cfg = self.cfg.read();
            (
                cfg.enabled,
                cfg.verify_bot_challenge,
                cfg.under_attack_cps,
                Duration::from_secs(cfg.verify_cache_ttl_secs),
            )
        };
        if !enabled || mode == BotVerifyMode::Off {
            return false;
        }
        let now = Instant::now();
        if let Some(&verified_at) = self.verified_ips.lock().get(&ip)
            && now.duration_since(verified_at) <= cache_ttl
        {
            return false;
        }
        match mode {
            BotVerifyMode::Off => false,
            BotVerifyMode::Always => true,
            BotVerifyMode::UnderAttack => {
                let cutoff = now - Duration::from_secs(1);
                let mut g = self.recent_global_accepts.lock();
                while g.front().is_some_and(|&t| t < cutoff) {
                    g.pop_front();
                }
                g.len() as u32 >= cps_thresh.max(1)
            }
        }
    }

    /// Record that `ip` passed Limbo bot verification so subsequent joins skip the challenge.
    pub fn mark_verified(&self, ip: IpAddr) {
        let ip = ip.to_canonical();
        let cache_ttl = Duration::from_secs(self.cfg.read().verify_cache_ttl_secs);
        let now = Instant::now();
        let mut map = self.verified_ips.lock();
        if map.len() > 50_000 {
            map.retain(|_, &mut t| now.duration_since(t) <= cache_ttl);
            if map.len() > 50_000 {
                map.clear();
            }
        }
        map.insert(ip, now);
    }

    pub fn active_connections(&self) -> usize {
        self.global_active.load(Ordering::Relaxed)
    }

    pub fn rejected_total(&self) -> u64 {
        self.total_rejected.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn firewall_enforces_cidr_concurrent_rate_ping_and_verification() {
        let cfg = AntiBotConfig {
            enabled: true,
            max_connections_per_ip: 2,
            max_global_connections: 10,
            connections_per_ip_per_minute: 3,
            ping_before_join: true,
            ping_ttl_secs: 60,
            blocked_ips: vec!["198.51.100.0/24".into()],
            verify_bot_challenge: BotVerifyMode::Always,
            ..Default::default()
        };
        let fw = AntiBotFirewall::new(cfg);
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let blocked_in_cidr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99));

        assert_eq!(fw.try_accept(blocked_in_cidr).err(), Some(RejectReason::BlockedIp));
        let mapped_blocked: IpAddr = "::ffff:198.51.100.99".parse().unwrap();
        assert_eq!(fw.try_accept(mapped_blocked).err(), Some(RejectReason::BlockedIp));
        assert_eq!(fw.check_login_allowed(ip), Err(RejectReason::PingRequired));
        fw.record_status_ping(ip);
        assert_eq!(fw.check_login_allowed(ip), Ok(()));

        assert!(fw.needs_bot_verification(ip));
        fw.mark_verified(ip);
        assert!(!fw.needs_bot_verification(ip));

        let p1 = fw.try_accept(ip).unwrap();
        let p2 = fw.try_accept(ip).unwrap();
        assert_eq!(fw.try_accept(ip).err(), Some(RejectReason::PerIpConcurrentCap));
        drop(p1);
        drop(p2);
        assert_eq!(fw.try_accept(ip).err(), Some(RejectReason::RateLimited));
    }

    #[test]
    fn sliding_limiter_denies_at_limit_and_recovers_after_window() {
        let t0 = Instant::now();
        let mut lim = SlidingRateLimiter::new(2);
        assert!(lim.allow_at(t0));
        assert!(lim.allow_at(t0 + Duration::from_millis(100)));
        // At the limit inside the window: denied.
        assert!(!lim.allow_at(t0 + Duration::from_millis(200)));
        assert!(!lim.allow_at(t0 + Duration::from_millis(999)));
        // The oldest event expires just after the 1s mark: allowed again.
        assert!(lim.allow_at(t0 + Duration::from_millis(1001)));
    }

    #[test]
    fn sliding_limiter_denied_attempts_do_not_extend_the_window() {
        let t0 = Instant::now();
        let mut lim = SlidingRateLimiter::new(1);
        assert!(lim.allow_at(t0));
        // Repeatedly hitting the limit must not push recovery out.
        assert!(!lim.allow_at(t0 + Duration::from_millis(500)));
        assert!(!lim.allow_at(t0 + Duration::from_millis(900)));
        assert!(lim.allow_at(t0 + Duration::from_millis(1001)));
    }

    #[test]
    fn sliding_limiter_zero_limit_is_unlimited() {
        let t0 = Instant::now();
        let mut lim = SlidingRateLimiter::new(0);
        for i in 0..100u64 {
            assert!(lim.allow_at(t0 + Duration::from_millis(i)));
        }
    }
}
