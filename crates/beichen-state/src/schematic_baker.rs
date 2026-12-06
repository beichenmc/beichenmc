//! Background schematic snapshot baker (`beichenmc:arena@0.1.0`).
//!
//! Pure `mc_world` + `beichen_world::snapshot` worker with zero `wasmtime`
//! dependency, so `RuntimeServices::schematic_baker` is always available even
//! when `--no-default-features` disables WASM plugins.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;

use mc_world::chunk::HeightRange;
use mc_world::schematic::Schematic;

struct BakeJob {
    job_id: u64,
    resolved: PathBuf,
    display_path: String,
    dimension_type: String,
    base_y: i32,
}

struct BakeDone {
    job_id: u64,
    result: Result<beichen_world::snapshot::ColdSnapshot, String>,
}

enum BakeState {
    Pending,
    Ready(u64),
    Failed(String),
}

/// Dedicated background worker thread for `start_bake_schematic` /
/// `poll_bake_schematic`. Lazily spawned on first bake request; drains
/// finished snapshots onto `WorldSet::arena_snapshots` in O(1) without ever
/// running disk I/O or lighting on the tick thread.
#[derive(Default)]
pub struct SchematicBaker {
    tx: Option<mpsc::Sender<BakeJob>>,
    rx: Option<mpsc::Receiver<BakeDone>>,
    cache_dir: Option<PathBuf>,
    next_job_id: u64,
    jobs: HashMap<u64, BakeState>,
    dedup: HashMap<(PathBuf, String, i32), u64>,
}

impl SchematicBaker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_cache_dir(cache_dir: PathBuf) -> Self {
        Self { cache_dir: Some(cache_dir), ..Self::default() }
    }

    fn ensure_worker(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let (job_tx, job_rx) = mpsc::channel::<BakeJob>();
        let (done_tx, done_rx) = mpsc::channel::<BakeDone>();
        let cache_dir = self.cache_dir.clone();
        let spawned = std::thread::Builder::new()
            .name("schematic-baker".into())
            .spawn(move || {
                let mut baked_since_collect = 0u32;
                loop {
                    let job = if baked_since_collect > 0 {
                        match job_rx.recv_timeout(std::time::Duration::from_millis(500)) {
                            Ok(job) => job,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                baked_since_collect = 0;
                                crate::trim_allocator();
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match job_rx.recv() {
                            Ok(job) => job,
                            Err(_) => break,
                        }
                    };
                    let cache_path = cache_dir.as_ref().and_then(|dir| {
                        beichen_world::snapshot::ColdSnapshot::cache_filename(
                            &job.resolved,
                            &job.dimension_type,
                            job.base_y,
                        )
                        .ok()
                        .map(|name| dir.join(name))
                    });
                    let mut did_bake = false;
                    let result = if let Some(cached) = cache_path
                        .as_ref()
                        .and_then(|p| beichen_world::snapshot::ColdSnapshot::from_disk_cached(p.clone()))
                    {
                        Ok(cached)
                    } else {
                        did_bake = true;
                        Schematic::from_file(&job.resolved)
                            .map_err(|e| {
                                format!("failed to decode schematic {:?}: {e}", job.display_path)
                            })
                            .and_then(|schem| {
                                let range = HeightRange::for_dimension(&job.dimension_type);
                                let has_sky_light = job.dimension_type != "minecraft:the_nether";
                                let snap =
                                    beichen_world::snapshot::ArenaSnapshotStore::build_schematic_snapshot(
                                        range,
                                        &schem,
                                        job.base_y,
                                        has_sky_light,
                                    )?;
                                if let Some(ref path) = cache_path {
                                    beichen_world::snapshot::ColdSnapshot::compress_to_disk(
                                        &snap, path,
                                    )
                                } else {
                                    beichen_world::snapshot::ColdSnapshot::compress(&snap)
                                }
                            })
                    };
                    if done_tx.send(BakeDone { job_id: job.job_id, result }).is_err() {
                        break;
                    }
                    if did_bake {
                        baked_since_collect += 1;
                        if baked_since_collect >= 4 {
                            baked_since_collect = 0;
                            crate::trim_allocator();
                        }
                    }
                }
            });
        if spawned.is_ok() {
            self.tx = Some(job_tx);
            self.rx = Some(done_rx);
        }
    }

    pub fn enqueue(
        &mut self,
        resolved: PathBuf,
        display_path: String,
        dimension_type: String,
        base_y: i32,
    ) -> Result<u64, String> {
        let key = (resolved.clone(), dimension_type.clone(), base_y);
        if let Some(&existing) = self.dedup.get(&key) {
            if !matches!(self.jobs.get(&existing), Some(BakeState::Failed(_))) {
                return Ok(existing);
            }
        }
        self.ensure_worker();
        let Some(tx) = self.tx.as_ref() else {
            return Err("schematic-baker worker thread unavailable".into());
        };
        self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
        let job_id = self.next_job_id;
        tx.send(BakeJob {
            job_id,
            resolved,
            display_path,
            dimension_type,
            base_y,
        })
        .map_err(|_| "schematic-baker worker channel closed".to_string())?;
        self.jobs.insert(job_id, BakeState::Pending);
        self.dedup.insert(key, job_id);
        Ok(job_id)
    }

    pub fn poll(
        &mut self,
        job_id: u64,
        store: &mut beichen_world::snapshot::ArenaSnapshotStore,
    ) -> Result<Option<u64>, String> {
        if let Some(rx) = self.rx.as_ref() {
            while let Ok(done) = rx.try_recv() {
                match done.result {
                    Ok(cold) => {
                        let snap_id = store.insert_cold_snapshot(cold);
                        self.jobs.insert(done.job_id, BakeState::Ready(snap_id));
                    }
                    Err(e) => {
                        self.jobs.insert(done.job_id, BakeState::Failed(e));
                    }
                }
            }
        }
        match self.jobs.get(&job_id) {
            Some(BakeState::Pending) => Ok(None),
            Some(BakeState::Ready(snap_id)) => Ok(Some(*snap_id)),
            Some(BakeState::Failed(msg)) => Err(msg.clone()),
            None => Err(format!("unknown bake job id {job_id}")),
        }
    }
}
