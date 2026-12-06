//! Real Linux kernel `TCP_INFO` sampling and per-player connection / hit-reg quality tracking.
//!
//! `unsafe` is strictly isolated to [`sample_tcp_info`] on Linux (`getsockopt(TCP_INFO)`).

use crate::histogram::{AtomicHdrHistogram, HistogramSnapshot};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use uuid::Uuid;

/// Kernel `TCP_INFO` snapshot for a single player socket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TcpInfoSample {
    pub state: u8,
    pub ca_state: u8,
    pub rtt_us: u32,
    pub rttvar_us: u32,
    pub min_rtt_us: u32,
    pub total_retrans: u32,
    pub snd_cwnd: u32,
    pub pacing_rate: u64,
    pub lost: u32,
    pub retrans: u32,
    pub unacked: u32,
    pub notsent_bytes: u32,
    pub delivery_rate: u64,
}

/// Sample Linux kernel `TCP_INFO` directly from a socket file descriptor.
///
/// Returns `None` if `raw_fd < 0`, the fd is not a connected TCP socket, or `getsockopt` fails.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub fn sample_tcp_info(raw_fd: i32) -> Option<TcpInfoSample> {
    if raw_fd < 0 {
        return None;
    }
    let mut info: libc::tcp_info = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            raw_fd,
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            (&raw mut info).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 || len == 0 {
        return None;
    }
    Some(TcpInfoSample {
        state: info.tcpi_state,
        ca_state: info.tcpi_ca_state,
        rtt_us: info.tcpi_rtt,
        rttvar_us: info.tcpi_rttvar,
        min_rtt_us: info.tcpi_min_rtt,
        total_retrans: info.tcpi_total_retrans,
        snd_cwnd: info.tcpi_snd_cwnd,
        pacing_rate: info.tcpi_pacing_rate,
        lost: info.tcpi_lost,
        retrans: info.tcpi_retrans,
        unacked: info.tcpi_unacked,
        notsent_bytes: info.tcpi_notsent_bytes,
        delivery_rate: info.tcpi_delivery_rate,
    })
}

/// Non-Linux stub: compiles cleanly everywhere, always returns `None`.
#[cfg(not(target_os = "linux"))]
pub fn sample_tcp_info(_raw_fd: i32) -> Option<TcpInfoSample> {
    None
}

#[derive(Clone, Debug, Serialize)]
pub struct PlayerConnectionSnapshot {
    pub uuid: String,
    pub name: String,
    pub tcp: Option<TcpInfoSample>,
    pub pong_rtt_us: Option<u32>,
    pub pong_vs_tcp_delta_us: Option<i64>,
    pub inbound_queue_depth: u32,
    pub outbound_queue_depth: u32,
    pub last_phase_offset_ns: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ConnectionQualitySnapshot {
    pub active_connections: usize,
    pub total_retransmits: u64,
    pub early_packets: u64,
    pub late_packets: u64,
    pub mean_signed_phase_offset_us: f64,
    pub tcp_rtt_us: HistogramSnapshot,
    pub tcp_rttvar_us: HistogramSnapshot,
    pub pong_vs_tcp_abs_delta_us: HistogramSnapshot,
    pub packet_phase_offset_abs_us: HistogramSnapshot,
    pub players: Vec<PlayerConnectionSnapshot>,
}

struct PlayerConnState {
    name: String,
    tcp: Option<TcpInfoSample>,
    last_total_retrans: u32,
    pong_rtt_us: Option<u32>,
    pong_vs_tcp_delta_us: Option<i64>,
    inbound_queue_depth: u32,
    outbound_queue_depth: u32,
    last_phase_offset_ns: i64,
}

/// Tracks per-player TCP_INFO, Pong-vs-TCP RTT delta, queue backlogs, and packet-to-tick phase offset.
pub struct ConnectionQualityTracker {
    players: RwLock<BTreeMap<Uuid, PlayerConnState>>,
    tcp_rtt_us: AtomicHdrHistogram,
    tcp_rttvar_us: AtomicHdrHistogram,
    pong_vs_tcp_abs_delta_us: AtomicHdrHistogram,
    packet_phase_offset_abs_us: AtomicHdrHistogram,
    early_packets: AtomicU64,
    late_packets: AtomicU64,
    signed_phase_offset_sum_ns: AtomicI64,
    phase_packet_count: AtomicU64,
    total_retransmits: AtomicU64,
}

impl Default for ConnectionQualityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionQualityTracker {
    pub fn new() -> Self {
        Self {
            players: RwLock::new(BTreeMap::new()),
            tcp_rtt_us: AtomicHdrHistogram::new(),
            tcp_rttvar_us: AtomicHdrHistogram::new(),
            pong_vs_tcp_abs_delta_us: AtomicHdrHistogram::new(),
            packet_phase_offset_abs_us: AtomicHdrHistogram::new(),
            early_packets: AtomicU64::new(0),
            late_packets: AtomicU64::new(0),
            signed_phase_offset_sum_ns: AtomicI64::new(0),
            phase_packet_count: AtomicU64::new(0),
            total_retransmits: AtomicU64::new(0),
        }
    }

    const MAX_TRACKED_PLAYERS: usize = 4096;

    pub fn upsert_player(&self, uuid: Uuid, name: impl Into<String>) {
        let name = name.into();
        let mut map = self.players.write().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&uuid) && map.len() >= Self::MAX_TRACKED_PLAYERS {
            return;
        }
        map.entry(uuid)
            .and_modify(|s| s.name = name.clone())
            .or_insert_with(|| PlayerConnState {
                name,
                tcp: None,
                last_total_retrans: 0,
                pong_rtt_us: None,
                pong_vs_tcp_delta_us: None,
                inbound_queue_depth: 0,
                outbound_queue_depth: 0,
                last_phase_offset_ns: 0,
            });
    }

    pub fn remove_player(&self, uuid: &Uuid) {
        self.players.write().unwrap_or_else(|e| e.into_inner()).remove(uuid);
    }

    /// Sample `TCP_INFO` from `raw_fd` and record RTT / rttvar / retransmit delta for `uuid`.
    pub fn sample_fd(&self, uuid: Uuid, name: &str, raw_fd: i32) -> Option<TcpInfoSample> {
        let sample = sample_tcp_info(raw_fd)?;
        self.record_tcp_sample(uuid, name, sample);
        Some(sample)
    }

    pub fn record_tcp_sample(&self, uuid: Uuid, name: &str, sample: TcpInfoSample) {
        self.tcp_rtt_us.record(sample.rtt_us as u64);
        self.tcp_rttvar_us.record(sample.rttvar_us as u64);

        let mut map = self.players.write().unwrap_or_else(|e| e.into_inner());
        if !map.contains_key(&uuid) && map.len() >= Self::MAX_TRACKED_PLAYERS {
            return;
        }
        let st = map.entry(uuid).or_insert_with(|| PlayerConnState {
            name: name.to_string(),
            tcp: None,
            last_total_retrans: 0,
            pong_rtt_us: None,
            pong_vs_tcp_delta_us: None,
            inbound_queue_depth: 0,
            outbound_queue_depth: 0,
            last_phase_offset_ns: 0,
        });
        if sample.total_retrans > st.last_total_retrans {
            self.total_retransmits
                .fetch_add((sample.total_retrans - st.last_total_retrans) as u64, Ordering::Relaxed);
        }
        st.last_total_retrans = sample.total_retrans;
        if let Some(pong) = st.pong_rtt_us {
            let delta = pong as i64 - sample.rtt_us as i64;
            st.pong_vs_tcp_delta_us = Some(delta);
            self.pong_vs_tcp_abs_delta_us.record(delta.unsigned_abs());
        }
        st.tcp = Some(sample);
    }

    /// Record a vanilla KeepAlive / Pong RTT measurement in microseconds and update delta vs TCP RTT.
    pub fn record_pong_rtt(&self, uuid: Uuid, pong_rtt_us: u32) {
        let mut map = self.players.write().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = map.get_mut(&uuid) {
            st.pong_rtt_us = Some(pong_rtt_us);
            if let Some(tcp) = st.tcp {
                let delta = pong_rtt_us as i64 - tcp.rtt_us as i64;
                st.pong_vs_tcp_delta_us = Some(delta);
                self.pong_vs_tcp_abs_delta_us.record(delta.unsigned_abs());
            }
        }
    }

    /// Record inbound/outbound packet queue backlog depth for `uuid`.
    pub fn record_queue_depths(&self, uuid: Uuid, inbound: u32, outbound: u32) {
        let mut map = self.players.write().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = map.get_mut(&uuid) {
            st.inbound_queue_depth = inbound;
            st.outbound_queue_depth = outbound;
        }
    }

    /// Record how many nanoseconds before (`< 0`) or after (`> 0`) the tick boundary a packet arrived.
    #[inline]
    pub fn record_packet_phase_offset(&self, uuid: Option<Uuid>, offset_ns: i64) {
        let abs_us = offset_ns.unsigned_abs() / 1_000;
        self.packet_phase_offset_abs_us.record(abs_us);
        if offset_ns < 0 {
            self.early_packets.fetch_add(1, Ordering::Relaxed);
        } else {
            self.late_packets.fetch_add(1, Ordering::Relaxed);
        }
        self.signed_phase_offset_sum_ns.fetch_add(offset_ns, Ordering::Relaxed);
        self.phase_packet_count.fetch_add(1, Ordering::Relaxed);
        if let Some(id) = uuid
            && let Ok(mut map) = self.players.try_write()
            && let Some(st) = map.get_mut(&id)
        {
            st.last_phase_offset_ns = offset_ns;
        }
    }

    pub fn snapshot(&self, include_players: bool) -> ConnectionQualitySnapshot {
        let map = self.players.read().unwrap_or_else(|e| e.into_inner());
        let players = if include_players {
            map.iter()
                .map(|(uuid, st)| PlayerConnectionSnapshot {
                    uuid: uuid.hyphenated().to_string(),
                    name: st.name.clone(),
                    tcp: st.tcp,
                    pong_rtt_us: st.pong_rtt_us,
                    pong_vs_tcp_delta_us: st.pong_vs_tcp_delta_us,
                    inbound_queue_depth: st.inbound_queue_depth,
                    outbound_queue_depth: st.outbound_queue_depth,
                    last_phase_offset_ns: st.last_phase_offset_ns,
                })
                .collect()
        } else {
            Vec::new()
        };
        let count = self.phase_packet_count.load(Ordering::Relaxed);
        let sum_ns = self.signed_phase_offset_sum_ns.load(Ordering::Relaxed);
        let mean_us = if count == 0 {
            0.0
        } else {
            (sum_ns as f64 / count as f64) / 1_000.0
        };
        ConnectionQualitySnapshot {
            active_connections: map.len(),
            total_retransmits: self.total_retransmits.load(Ordering::Relaxed),
            early_packets: self.early_packets.load(Ordering::Relaxed),
            late_packets: self.late_packets.load(Ordering::Relaxed),
            mean_signed_phase_offset_us: mean_us,
            tcp_rtt_us: self.tcp_rtt_us.snapshot(),
            tcp_rttvar_us: self.tcp_rttvar_us.snapshot(),
            pong_vs_tcp_abs_delta_us: self.pong_vs_tcp_abs_delta_us.snapshot(),
            packet_phase_offset_abs_us: self.packet_phase_offset_abs_us.snapshot(),
            players,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_player_preserves_and_updates_name() {
        let tracker = ConnectionQualityTracker::new();
        let id = Uuid::from_u128(0x1234);
        tracker.upsert_player(id, "Steve");
        let snap1 = tracker.snapshot(true);
        assert_eq!(snap1.players.len(), 1);
        assert_eq!(snap1.players[0].name, "Steve");

        tracker.upsert_player(id, "Alex");
        let snap2 = tracker.snapshot(true);
        assert_eq!(snap2.players.len(), 1);
        assert_eq!(snap2.players[0].name, "Alex");
    }
}
