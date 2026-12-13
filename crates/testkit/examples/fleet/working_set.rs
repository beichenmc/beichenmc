//! Sampled only in the instrumented fleet, outside each tick's MSPT timer.
//! Allocator counters are not RSS or proof of a leak. Free arena bytes may
//! be reusable without ever returning to the OS. Unavailable fields are null.

use beichen_testkit::TestServer;
use serde_json::json;

struct Sample {
    completed: u32,
    engine_cpu_s: Option<f64>,
    rss: Option<u64>,
    anon: Option<u64>,
    file: Option<u64>,
    allocator: Option<[u64; 5]>,
    queues: [usize; 14],
    live_entities: usize,
    live_mobs: usize,
    tracked_player_chunks: usize,
    backend_s2c_bytes: u64,
    packet_classes: [(u64, u64); beichen_net::fleet_packets::COUNT],
}

pub(super) struct WorkingSet {
    samples: Vec<Sample>,
    status: String,
    backend_start: u64,
}

impl WorkingSet {
    pub(super) fn new(ticks: u32, backend_start: u64) -> Self {
        Self {
            samples: Vec::with_capacity(ticks.div_ceil(100) as usize + 1),
            status: String::with_capacity(4096),
            backend_start,
        }
    }

    pub(super) fn capture(&mut self, completed: u32, s: &TestServer) {
        use std::io::Read;
        self.status.clear();
        let ok = cfg!(target_os = "linux") && std::fs::File::open("/proc/self/status")
            .and_then(|mut file| file.read_to_string(&mut self.status)).is_ok();
        let bytes = |key| -> Option<u64> {
            if !ok { return None; }
            let value = self.status.lines().find_map(|line| line.strip_prefix(key))?;
            value.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
        };
        let mut queues = [0; 14];
        let mut live_entities = 0usize;
        let mut live_mobs = 0usize;
        for level in &s.server.worlds.levels {
            for (sum, n) in queues.iter_mut().zip(level.world.fleet_queues()) {
                *sum += n;
            }
            for e in level.entities.iter() {
                if !e.removed {
                    live_entities += 1;
                    if matches!(e.data, beichen_player::entity::store::EntData::Mob(_)) {
                        live_mobs += 1;
                    }
                }
            }
        }
        let tracked_player_chunks: usize = s
            .server
            .players
            .players
            .values()
            .map(|p| p.chunk_sender.seen.len())
            .sum();
        let backend_s2c_bytes = s
            .server
            .players
            .players
            .values()
            .map(|p| p.conn.sent_wire_bytes())
            .sum::<u64>()
            .saturating_sub(self.backend_start);
        let packet_classes = beichen_net::fleet_packets::snapshot();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let allocator = {
            // SAFETY: no arguments or caller-owned pointers, returns a value snapshot.
            let m = unsafe { libc::mallinfo2() };
            Some([m.arena, m.uordblks, m.fordblks, m.hblkhd, m.keepcost].map(|n| n as u64))
        };
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        let allocator = None;
        self.samples.push(Sample {
            completed,
            engine_cpu_s: super::cpu_seconds().ok(),
            rss: bytes("VmRSS:"),
            anon: bytes("RssAnon:"),
            file: bytes("RssFile:"),
            allocator,
            queues,
            live_entities,
            live_mobs,
            tracked_player_chunks,
            backend_s2c_bytes,
            packet_classes,
        });
    }

    pub(super) fn report(&self) -> serde_json::Value {
        // Serialize after the timed loop, not in capture().
        let samples: Vec<_> = self.samples.iter().map(|s| {
            let [resident, loading, io_backlog, gen_backlog, post_pending, promoted_pending,
                frame_pending, frame_cached, autosave, save_pending,
                ticking_chunks, non_halo_post_pending, halo_chunks, io_pass] = s.queues;
            let mut pkt_map = serde_json::Map::new();
            for (i, name) in beichen_net::fleet_packets::NAMES.iter().enumerate() {
                pkt_map.insert((*name).to_owned(), json!({
                    "packets": s.packet_classes[i].0,
                    "wire_bytes": s.packet_classes[i].1,
                }));
            }
            json!({
                "completed_ticks": s.completed, "engine_cpu_s": s.engine_cpu_s, "rss_bytes": s.rss,
                "rss_anon_bytes": s.anon, "rss_file_bytes": s.file,
                "mallinfo2_arena_bytes": s.allocator.map(|a| a[0]),
                "mallinfo2_allocated_bytes": s.allocator.map(|a| a[1]),
                "mallinfo2_free_bytes": s.allocator.map(|a| a[2]),
                "mallinfo2_mmap_bytes": s.allocator.map(|a| a[3]),
                "mallinfo2_keepcost_bytes": s.allocator.map(|a| a[4]),
                "live_entities": s.live_entities,
                "live_mobs": s.live_mobs,
                "tracked_player_chunks": s.tracked_player_chunks,
                "backend_s2c_bytes": s.backend_s2c_bytes,
                "packet_classes": pkt_map,
                "queues": {
                    "resident": resident, "loading": loading, "io_backlog": io_backlog,
                    "gen_backlog": gen_backlog, "post_pending": post_pending,
                    "promoted_pending": promoted_pending, "frame_pending": frame_pending,
                    "frame_cached": frame_cached, "autosave": autosave, "save_pending": save_pending,
                    "ticking_chunks": ticking_chunks, "non_halo_post_pending": non_halo_post_pending,
                    "halo_chunks": halo_chunks, "io_pass": io_pass,
                },
            })
        }).collect();
        json!({ "samples": samples })
    }
}
