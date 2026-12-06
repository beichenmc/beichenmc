//! Microsecond packet cadence and kernel `TCP_INFO` network anomaly detectors.
//!
//! - [`TimingVerifier::record_packet`][]: Timer (`>= 1.03x` sustained drift via token-bucket balance)
//!   and Blink/FakeLag (client-side packet choking vs real TCP retransmits).
//! - [`TimingVerifier::record_pong`][]: PingSpoof (`pong_rtt_us - tcpi_rtt_us` sustained divergence).

use crate::config::TimingConfig;
use crate::{CheckKind, Finding, Findings};

/// Snapshot of Linux kernel `TCP_INFO` socket counters for one player's connection.
#[derive(Clone, Copy, Debug, Default)]
pub struct TcpTelemetry {
    /// Smoothed kernel RTT in microseconds (`tcpi_rtt`).
    pub rtt_us: u32,
    /// Kernel RTT variance in microseconds (`tcpi_rttvar`).
    pub rttvar_us: u32,
    /// Cumulative TCP retransmits (`tcpi_total_retrans`).
    pub total_retrans: u32,
    /// Microseconds since the kernel last received a TCP ACK (`None` if unknown).
    pub last_ack_age_us: Option<u64>,
}

/// Per-player network/packet timing state.
#[derive(Clone, Debug)]
pub struct TimingVerifier {
    last_packet_us: Option<u64>,
    /// Token-bucket drift balance in microseconds (positive = client running fast).
    balance_us: i64,
    /// Armed when a silence >= `blink_gap_us` was observed without TCP retransmit/link drop.
    armed_blink_gap_us: Option<u64>,
    burst_count: u32,
    last_retrans: Option<u32>,
    /// Sliding window of Pong-vs-TCP divergence flags for PingSpoof.
    spoof_ring: [bool; 16],
    spoof_head: usize,
    spoof_len: usize,
    /// Best current authoritative RTT estimate in microseconds.
    pub authoritative_rtt_us: u64,
}

impl Default for TimingVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl TimingVerifier {
    pub const fn new() -> Self {
        Self {
            last_packet_us: None,
            balance_us: 0,
            armed_blink_gap_us: None,
            burst_count: 0,
            last_retrans: None,
            spoof_ring: [false; 16],
            spoof_head: 0,
            spoof_len: 0,
            authoritative_rtt_us: 50_000,
        }
    }

    /// Feed a client movement/tick packet monotonic arrival timestamp (`ts_us` in microseconds).
    pub fn record_packet(
        &mut self,
        ts_us: u64,
        tcp: Option<TcpTelemetry>,
        cfg: &TimingConfig,
    ) -> Findings {
        let mut out = Findings::new();

        let retrans_increased = match (self.last_retrans, tcp) {
            (Some(prev), Some(cur)) => cur.total_retrans > prev,
            _ => false,
        };
        if let Some(cur) = tcp {
            self.last_retrans = Some(cur.total_retrans);
        }

        let Some(prev) = self.last_packet_us else {
            self.last_packet_us = Some(ts_us);
            return out;
        };
        self.last_packet_us = Some(ts_us);
        let dt_us = ts_us.saturating_sub(prev);

        // 1. Blink / FakeLag detection.
        if dt_us >= cfg.blink_gap_us {
            // Check whether TCP link telemetry shows real network stall/loss vs client-side choking.
            // `MH-057`: without kernel `TCP_INFO`, we cannot distinguish a 500ms network stall
            // from client-side packet choking, so require explicit healthy TCP telemetry for Blink.
            let kernel_healthy = match tcp {
                Some(t) => {
                    let ack_fresh = t
                        .last_ack_age_us
                        .is_none_or(|age| age <= cfg.blink_ack_age_us);
                    ack_fresh && !retrans_increased
                }
                None => false,
            };
            if kernel_healthy {
                self.armed_blink_gap_us = Some(dt_us);
                self.burst_count = 1;
            } else {
                self.armed_blink_gap_us = None;
                self.burst_count = 0;
            }
        } else if let Some(gap_us) = self.armed_blink_gap_us {
            if dt_us <= cfg.burst_dt_us {
                self.burst_count += 1;
                if self.burst_count >= cfg.blink_min_burst {
                    out.push(Finding {
                        check: CheckKind::Blink,
                        severity: (gap_us as f64 / cfg.blink_gap_us as f64).clamp(1.0, 10.0),
                        expected: cfg.tick_us as f64,
                        actual: gap_us as f64,
                        note: "client choked packets then flushed burst while TCP remained healthy",
                    });
                    self.armed_blink_gap_us = None;
                    self.burst_count = 0;
                }
            } else {
                self.armed_blink_gap_us = None;
                self.burst_count = 0;
            }
        }

        // 2. Timer drift detection (token-bucket balance).
        // Ignore single huge pauses (> lag_credit) when crediting negative balance, so a client
        // cannot bank minutes of AFK/lag credit to fuel a long Timer burst later.
        let delta = cfg.tick_us as i64 - dt_us as i64;
        self.balance_us = (self.balance_us + delta).clamp(-cfg.lag_credit_us, cfg.timer_threshold_us * 2);

        if self.balance_us > cfg.timer_threshold_us {
            let excess = self.balance_us - cfg.timer_threshold_us;
            out.push(Finding {
                check: CheckKind::Timer,
                severity: (1.0 + excess as f64 / cfg.tick_us as f64).clamp(1.0, 10.0),
                expected: cfg.tick_us as f64,
                actual: dt_us as f64,
                note: "sustained client tick rate exceeds 20 TPS",
            });
            // Bleed half the excess so ongoing Timer keeps flagging while transient jitter settles.
            self.balance_us = cfg.timer_threshold_us / 2;
        }

        out
    }

    /// Compare application-layer KeepAlive/Pong RTT against kernel `TCP_INFO` RTT.
    pub fn record_pong(
        &mut self,
        pong_rtt_us: u64,
        tcp: Option<TcpTelemetry>,
        cfg: &TimingConfig,
    ) -> Option<Finding> {
        let Some(t) = tcp else {
            self.authoritative_rtt_us = pong_rtt_us;
            return None;
        };
        // Authoritative RTT uses kernel TCP RTT when Pong tries to inflate it.
        let tcp_bound = u64::from(t.rtt_us).saturating_add(u64::from(t.rttvar_us) * 2);
        self.authoritative_rtt_us = pong_rtt_us.min(tcp_bound.max(u64::from(t.rtt_us)));

        let diff = pong_rtt_us as i64 - tcp_bound as i64;
        let suspicious = diff > cfg.ping_spoof_diff_us;

        let win = cfg.ping_spoof_window.min(self.spoof_ring.len()).max(2);
        self.spoof_ring[self.spoof_head] = suspicious;
        self.spoof_head = (self.spoof_head + 1) % win;
        if self.spoof_len < win {
            self.spoof_len += 1;
        }

        if self.spoof_len >= win {
            let hits = self.spoof_ring[..win].iter().filter(|&&b| b).count();
            if hits >= cfg.ping_spoof_min {
                return Some(Finding {
                    check: CheckKind::PingSpoof,
                    severity: (diff.max(1) as f64 / cfg.ping_spoof_diff_us as f64).clamp(1.0, 10.0),
                    expected: tcp_bound as f64,
                    actual: pong_rtt_us as f64,
                    note: "KeepAlive/Pong RTT diverges from kernel TCP_INFO RTT",
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legit_jittery_packets_zero_false_positives() {
        let cfg = TimingConfig::default();
        let mut tv = TimingVerifier::new();
        let tcp = Some(TcpTelemetry { rtt_us: 45_000, rttvar_us: 6_000, total_retrans: 0, last_ack_age_us: Some(20_000) });
        let mut ts = 1_000_000_u64;
        // Alternating +/- 6ms jitter around 50ms mean
        let dts = [44_000, 56_000, 47_000, 53_000, 45_000, 55_000];
        for i in 0..200 {
            ts += dts[i % dts.len()];
            let f = tv.record_packet(ts, tcp, &cfg);
            assert!(f.is_empty(), "legit jitter flagged at {i}: {f:?}");
        }

        // Legit pong tracking TCP RTT within variance
        for _ in 0..10 {
            assert!(tv.record_pong(52_000, tcp, &cfg).is_none());
        }
    }

    #[test]
    fn real_wifi_retransmit_stall_does_not_flag_blink() {
        let cfg = TimingConfig::default();
        let mut tv = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        for _ in 0..5 {
            ts += 50_000;
            assert!(tv.record_packet(ts, Some(TcpTelemetry { rtt_us: 40_000, rttvar_us: 5_000, total_retrans: 0, last_ack_age_us: Some(10_000) }), &cfg).is_empty());
        }
        // 500ms network drop where kernel saw retransmit + stale ACK
        ts += 500_000;
        let stall_tcp = Some(TcpTelemetry { rtt_us: 40_000, rttvar_us: 5_000, total_retrans: 2, last_ack_age_us: Some(450_000) });
        assert!(tv.record_packet(ts, stall_tcp, &cfg).is_empty());
        for _ in 0..6 {
            ts += 2_000;
            assert!(tv.record_packet(ts, stall_tcp, &cfg).is_empty());
        }
    }

    #[test]
    fn detects_timer_1_03x_and_1_15x_blink_and_pingspoof() {
        let cfg = TimingConfig::default();

        // 1. Timer 1.03x (dt = 48_543 us)
        let mut tv = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_103 = false;
        for _ in 0..100 {
            ts += 48_543;
            if tv.record_packet(ts, None, &cfg).contains(CheckKind::Timer) {
                caught_103 = true;
            }
        }
        assert!(caught_103, "subtle 1.03x Timer not detected");

        // 2. Timer 1.15x (dt = 43_478 us)
        let mut tv15 = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_115 = false;
        for _ in 0..30 {
            ts += 43_478;
            if tv15.record_packet(ts, None, &cfg).contains(CheckKind::Timer) {
                caught_115 = true;
            }
        }
        assert!(caught_115, "1.15x Timer not detected");

        // 3. Blink (500ms choke while kernel ACK is fresh and retrans == 0, then 5-packet burst)
        let mut tv_blink = TimingVerifier::new();
        let healthy = Some(TcpTelemetry { rtt_us: 30_000, rttvar_us: 4_000, total_retrans: 0, last_ack_age_us: Some(15_000) });
        let mut ts = 1_000_000_u64;
        tv_blink.record_packet(ts, healthy, &cfg);
        ts += 500_000;
        assert!(tv_blink.record_packet(ts, healthy, &cfg).is_empty());
        let mut caught_blink = false;
        for _ in 0..5 {
            ts += 2_000;
            if tv_blink.record_packet(ts, healthy, &cfg).contains(CheckKind::Blink) {
                caught_blink = true;
            }
        }
        assert!(caught_blink, "Blink burst-choking not detected");

        // 4. PingSpoof (+250ms fake pong over 30ms TCP RTT)
        let mut tv_ps = TimingVerifier::new();
        let mut caught_ps = false;
        for _ in 0..10 {
            if let Some(f) = tv_ps.record_pong(280_000, healthy, &cfg) {
                assert_eq!(f.check, CheckKind::PingSpoof);
                caught_ps = true;
            }
        }
        assert!(caught_ps, "PingSpoof +250ms not detected");
    }
}
