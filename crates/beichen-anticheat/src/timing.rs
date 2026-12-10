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

const BEDROCK_CHECKPOINT_CAP: usize = 44;
/// Spacing between rolling-surplus checkpoints (50 ticks = 2.5 s -> 44 slots cover ~2,200 ticks).
const BEDROCK_CHECKPOINT_INTERVAL_US: u64 = 2_500_000;
/// Single silence longer than 5 s resets the rolling surplus baseline (prevents app-background lag banking).
const BEDROCK_PAUSE_RESET_US: u64 = 5_000_000;

/// Bedrock-only `PlayerAuthInput` token bucket & rolling surplus state (~744 B),
/// boxed behind `Option` so Java players pay zero bytes for it.
#[derive(Clone, Debug)]
struct BedrockTimingState {
    initialized: bool,
    tokens: f64,
    cum_packets: u64,
    checkpoints: [(u64, u64); BEDROCK_CHECKPOINT_CAP],
    cp_head: usize,
    cp_len: usize,
    last_surplus_flag_us: u64,
}

impl BedrockTimingState {
    fn new() -> Self {
        Self {
            initialized: false,
            tokens: 6.0,
            cum_packets: 0,
            checkpoints: [(0, 0); BEDROCK_CHECKPOINT_CAP],
            cp_head: 0,
            cp_len: 0,
            last_surplus_flag_us: 0,
        }
    }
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
    /// Lazily allocated Bedrock `PlayerAuthInput` timing state (`None` for Java players).
    bedrock: Option<Box<BedrockTimingState>>,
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
            bedrock: None,
        }
    }

    /// Reset Bedrock token-bucket and rolling-surplus window state.
    pub fn reset_bedrock_timing(&mut self) {
        if let Some(state) = self.bedrock.as_deref_mut() {
            state.initialized = false;
            state.tokens = 6.0;
            state.cum_packets = 0;
            state.cp_head = 0;
            state.cp_len = 0;
            state.last_surplus_flag_us = 0;
        }
    }

    /// Feed a client movement/tick packet monotonic arrival timestamp (`ts_us` in microseconds).
    pub fn record_packet(
        &mut self,
        ts_us: u64,
        tcp: Option<TcpTelemetry>,
        cfg: &TimingConfig,
    ) -> Findings {
        if cfg.is_bedrock {
            return self.record_bedrock_packet(ts_us, cfg);
        }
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

    /// Bedrock `PlayerAuthInput` cadence detector:
    /// 1. Per-session token bucket (`24.0` pkt/s refill, `6.0` burst capacity) absorbing mobile
    ///    off-tick jitter and <=6-packet post-stall bursts while catching floods.
    /// 2. Rolling 500-to-2,000-tick cumulative surplus detector comparing packet count against
    ///    wall-clock ticks (`elapsed_ms / 50.0`), catching sustained Timer (>1.05x) with zero
    ///    false positives under 100 ms mobile Wi-Fi/5G jitter.
    fn record_bedrock_packet(&mut self, ts_us: u64, cfg: &TimingConfig) -> Findings {
        let mut out = Findings::new();
        let bcfg = &cfg.bedrock;
        let state = self
            .bedrock
            .get_or_insert_with(|| Box::new(BedrockTimingState::new()));

        if !state.initialized {
            state.initialized = true;
            self.last_packet_us = Some(ts_us);
            state.tokens = bcfg.token_burst_capacity;
            state.cum_packets = 0;
            state.checkpoints[0] = (ts_us, 0);
            state.cp_head = 1;
            state.cp_len = 1;
            state.last_surplus_flag_us = 0;
            return out;
        }

        let prev = self.last_packet_us.unwrap_or(ts_us);
        self.last_packet_us = Some(ts_us);
        let dt_us = ts_us.saturating_sub(prev);

        // Long mobile pause / app backgrounding: rebase rolling window cleanly so AFK silence
        // cannot bank lag credit for a later Timer burst.
        if dt_us > BEDROCK_PAUSE_RESET_US {
            state.tokens = bcfg.token_burst_capacity;
            state.cum_packets = 0;
            state.checkpoints[0] = (ts_us, 0);
            state.cp_head = 1;
            state.cp_len = 1;
            state.last_surplus_flag_us = 0;
            return out;
        }

        // 1. Per-session token bucket (24.0 pkt/s refill, 6.0 burst capacity).
        let dt_sec = dt_us as f64 / 1_000_000.0;
        state.tokens = (state.tokens + dt_sec * bcfg.token_refill_per_sec).min(bcfg.token_burst_capacity);
        state.tokens -= 1.0;

        let mut bucket_flagged = false;
        // Allow up to 1.0 packet of transient debt past an exhausted 6-packet stall burst so
        // a single early-jittered packet right after a 6-packet mobile flush never false-flags,
        // while sustained >24 pkt/s rates and 8+ packet single-tick floods flag immediately.
        if state.tokens < -1.0 {
            let deficit = -state.tokens;
            let inst_rate = if dt_sec > 1.0e-6 {
                1.0 / dt_sec
            } else {
                bcfg.token_refill_per_sec * 4.0
            };
            out.push(Finding {
                check: CheckKind::Timer,
                severity: (1.5 + deficit).clamp(1.5, 10.0),
                expected: bcfg.token_refill_per_sec,
                actual: inst_rate,
                note: "Bedrock PlayerAuthInput packet burst exceeded token bucket",
            });
            state.tokens = 0.0;
            bucket_flagged = true;
        }

        // 2. Rolling 500-to-2,000-tick cumulative surplus detector.
        state.cum_packets = state.cum_packets.saturating_add(1);
        let last_idx = (state.cp_head + BEDROCK_CHECKPOINT_CAP - 1) % BEDROCK_CHECKPOINT_CAP;
        let last_cp_ts = state.checkpoints[last_idx].0;
        if ts_us.saturating_sub(last_cp_ts) >= BEDROCK_CHECKPOINT_INTERVAL_US {
            state.checkpoints[state.cp_head] = (ts_us, state.cum_packets);
            state.cp_head = (state.cp_head + 1) % BEDROCK_CHECKPOINT_CAP;
            if state.cp_len < BEDROCK_CHECKPOINT_CAP {
                state.cp_len += 1;
            }
        }

        if !bucket_flagged {
            let tick_us = cfg.tick_us.max(1) as f64;
            let min_ticks = bcfg.surplus_min_ticks as f64;
            let max_ticks = bcfg.surplus_max_ticks as f64 + 100.0;
            let mut worst_ratio = 0.0_f64;

            for i in 0..state.cp_len {
                let (cp_ts, cp_pkts) = state.checkpoints[i];
                let elapsed_us = ts_us.saturating_sub(cp_ts);
                let elapsed_ticks = elapsed_us as f64 / tick_us;
                if elapsed_ticks < min_ticks || elapsed_ticks > max_ticks {
                    continue;
                }
                let pkts = state.cum_packets.saturating_sub(cp_pkts) as f64;
                let allowed =
                    elapsed_ticks * bcfg.surplus_max_ratio + bcfg.surplus_burst_margin_packets;
                if pkts > allowed {
                    let ratio = pkts / elapsed_ticks;
                    if ratio > worst_ratio {
                        worst_ratio = ratio;
                    }
                }
            }

            if worst_ratio > 0.0
                && (state.last_surplus_flag_us == 0
                    || ts_us.saturating_sub(state.last_surplus_flag_us) >= 1_000_000)
            {
                state.last_surplus_flag_us = ts_us;
                out.push(Finding {
                    check: CheckKind::Timer,
                    severity: (1.5 + (worst_ratio - bcfg.surplus_max_ratio) * 30.0)
                        .clamp(1.5, 10.0),
                    expected: bcfg.surplus_max_ratio,
                    actual: worst_ratio,
                    note: "Bedrock PlayerAuthInput sustained tick-rate surplus (timer)",
                });
            }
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

    #[test]
    fn bedrock_mobile_jitter_and_six_packet_stall_burst_zero_false_positives() {
        let mut cfg = TimingConfig::default();
        cfg.is_bedrock = true;
        let mut tv = TimingVerifier::new();

        // Simulate 2,000 ticks (100 s) of realistic mobile Wi-Fi/5G +/- 100 ms jitter plus
        // periodic 260 ms stalls followed by a 6-packet single-tick burst.
        let base_ts = 10_000_000_u64;
        let mut t_wall = base_ts;
        // First packet initializes the session at t = 0.
        assert!(tv.record_packet(t_wall, None, &cfg).is_empty());

        let mut tick = 1u64;
        while tick <= 2_000 {
            if tick % 120 == 0 && tick + 5 <= 2_000 {
                // 260 ms mobile stall, then 6 packets flush in the same 3 ms window (1 tick).
                let burst_ts = (base_ts + (tick + 5) * 50_000).max(t_wall + 260_000);
                for k in 0..6u64 {
                    let arrival = burst_ts + k * 500; // 0.5 ms apart
                    t_wall = arrival;
                    let f = tv.record_packet(arrival, None, &cfg);
                    assert!(
                        f.is_empty(),
                        "Bedrock 6-packet post-stall burst false-flagged at tick {}: {f:?}",
                        tick + k
                    );
                }
                tick += 6;
                continue;
            }
            // Realistic mobile Wi-Fi/5G 100 ms queueing jitter (0..100 ms one-sided delay around
            // the 50 ms tick clock, monotonically clamped on the wire).
            let ideal_ts = base_ts + tick * 50_000;
            let jitter_ms = (tick.wrapping_mul(2654435761) >> 16) % 101;
            let arrival = (ideal_ts + jitter_ms * 1_000).max(t_wall + 1_000);
            t_wall = arrival;
            let f = tv.record_packet(arrival, None, &cfg);
            assert!(
                f.is_empty(),
                "Bedrock 100ms mobile jitter false-flagged at tick {tick}: {f:?}"
            );
            tick += 1;
        }
    }

    #[test]
    fn bedrock_timing_catches_sustained_1_15x_timer_1_08x_timer_and_packet_flood() {
        let mut cfg = TimingConfig::default();
        cfg.is_bedrock = true;

        // 1. Sustained 1.15x Timer over 600 ticks (dt = 43_478 us; stays under 24 pkt/s bucket
        // so it specifically exercises the rolling 500-to-2,000-tick surplus detector!).
        let mut tv115 = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_115 = false;
        for _ in 0..600 {
            ts += 43_478;
            if tv115.record_packet(ts, None, &cfg).contains(CheckKind::Timer) {
                caught_115 = true;
            }
        }
        assert!(caught_115, "Bedrock sustained 1.15x Timer over 600 ticks not detected");

        // 2. Subtle sustained 1.08x Timer over 700 ticks (dt = 46_296 us).
        let mut tv108 = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        let mut caught_108 = false;
        for _ in 0..700 {
            ts += 46_296;
            if tv108.record_packet(ts, None, &cfg).contains(CheckKind::Timer) {
                caught_108 = true;
            }
        }
        assert!(caught_108, "Bedrock subtle 1.08x Timer over 700 ticks not detected");

        // 3. Extreme single-tick burst flood (10 packets in 5 ms) trips token bucket.
        let mut tv_flood = TimingVerifier::new();
        let mut ts = 1_000_000_u64;
        tv_flood.record_packet(ts, None, &cfg);
        let mut caught_flood = false;
        for _ in 0..10 {
            ts += 500;
            if tv_flood.record_packet(ts, None, &cfg).contains(CheckKind::Timer) {
                caught_flood = true;
            }
        }
        assert!(caught_flood, "Bedrock 10-packet single-tick flood not detected");
    }

    #[test]
    fn bedrock_timing_state_is_boxed_and_unallocated_for_java_players() {
        let mut tv = TimingVerifier::new();
        assert!(tv.bedrock.is_none());
        let java_cfg = TimingConfig::default();
        tv.record_packet(1_000_000, None, &java_cfg);
        tv.record_packet(1_050_000, None, &java_cfg);
        assert!(tv.bedrock.is_none(), "Java packets must never allocate BedrockTimingState");
        assert!(
            std::mem::size_of::<TimingVerifier>() <= 128,
            "TimingVerifier must stay compact (got {} B)",
            std::mem::size_of::<TimingVerifier>()
        );
        let mut br_cfg = TimingConfig::default();
        br_cfg.is_bedrock = true;
        tv.record_packet(1_100_000, None, &br_cfg);
        assert!(tv.bedrock.is_some(), "Bedrock packet must lazily allocate BedrockTimingState");
    }
}
