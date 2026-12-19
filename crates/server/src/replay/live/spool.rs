//! Atomic per-sequence spool, with separate encoding and HTTP workers. Retain the
//! last acknowledged frame until its successor is acknowledged. On restart its
//! filename restores the tick and sequence; replaying it is idempotent.
use super::{Arena, Block, Border, Event, Frame, Player, terrain};
use anyhow::{Context, Result, ensure};
use beichen_state::replay::ReplayUploader;
use crossbeam_channel::{Receiver, Sender, bounded};
use flate2::{Compression, write::GzEncoder};
use serde::Serialize;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
use std::thread;
use std::time::Duration;
use uuid::Uuid;

pub(super) const FRAME_CAPACITY: usize = 12;
const MAX_SPOOL: u64 = 128 << 20;
const MAX_PENDING: usize = 2400;
const MAX_POST: usize = 4 << 20;

pub(super) struct Destination {
    pub url: String,
    pub secret: String,
    pub uploader: Arc<dyn ReplayUploader>,
    pub root: PathBuf,
    pub run_id: String,
    pub game_id: String,
    pub world: String,
    pub arena: Arena,
}

pub(super) fn start(dest: Destination) -> Option<Sender<Frame>> {
    let (tx, rx) = bounded(FRAME_CAPACITY);
    let result = thread::Builder::new().name("live-replay-spool".into()).spawn(move || {
        if let Err(error) = record(dest, rx) {
            tracing::warn!(%error, "live replay spool interrupted");
        }
    });
    if let Err(error) = result {
        tracing::warn!(%error, "cannot start live replay spool");
        return None;
    }
    Some(tx)
}

#[derive(Serialize)]
struct Batch<'a> {
    run_id: &'a str,
    game_id: &'a str,
    epoch: &'a str,
    seq: u64,
    tick: u32,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    archive_tick: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arena: Option<Arena>,
    players: &'a [Player],
    blocks: &'a [Block],
    border: Border,
    tiles: &'a [terrain::Tile],
    events: &'a [Event],
}

struct Pending {
    path: PathBuf,
    size: u64,
    seq: u64,
    tick: u32,
    terminal: bool,
}

struct Spool {
    dest: Arc<Destination>,
    dir: PathBuf,
    epoch: String,
    seq: u64,
    used: Arc<AtomicU64>,
    tx: Sender<Pending>,
}

fn save(dir: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = dir.join("writing.part");
    let mut file = File::create(&temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, path)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn record(dest: Destination, rx: Receiver<Frame>) -> Result<()> {
    // Neither raw plugin input nor credentials become path components. Never
    // send a previous endpoint's private backlog to a different destination.
    // A resumed phase may report a smaller border after a shrink.
    let key = serde_json::to_vec(&(&dest.url, &dest.run_id, &dest.game_id, &dest.world, dest.arena.0))?;
    let dir = dest.root.join(Uuid::new_v3(&Uuid::NAMESPACE_URL, &key).to_string());
    fs::create_dir_all(&dir)?;
    let lease = Arc::new(File::options().create(true).truncate(false).read(true).write(true).open(dir.join("lock"))?);
    lease.try_lock().context("live publisher already owns this run")?;
    let epoch_path = dir.join("epoch");
    let epoch = if epoch_path.try_exists()? {
        let (id, original): (String, Arena) = serde_json::from_slice(&fs::read(&epoch_path)?)?;
        let Arena(_, x, z, r) = dest.arena;
        ensure!(original.contains(x - r, z - r) && original.contains(x + r, z + r),
            "restored phase exceeds the original live arena");
        Uuid::parse_str(&id)?.to_string()
    } else {
        let id = Uuid::new_v4().to_string();
        save(&dir, &epoch_path, &serde_json::to_vec(&(&id, dest.arena))?)?;
        id
    };
    let mut queue = Vec::new();
    let mut bytes = 0;
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let path = item.path();
        if path.extension().is_none_or(|ext| ext != "gz") { continue; }
        let mut fields = path.file_stem().and_then(|n| n.to_str()).context("invalid spool entry")?.split('-');
        let seq = fields.next().context("missing sequence")?.parse::<u64>()?;
        let tick = fields.next().context("missing tick")?.parse::<u32>()?;
        let terminal = match fields.next() {
            Some("start" | "batch") => false,
            Some("finish" | "cancel") => true,
            _ => anyhow::bail!("invalid spool kind"),
        };
        let size = item.metadata()?.len();
        ensure!(size > 0 && size <= MAX_POST as u64 && item.file_type()?.is_file(), "invalid live spool frame");
        bytes += size;
        ensure!(bytes <= MAX_SPOOL && queue.len() < MAX_PENDING, "live spool quota exceeded");
        queue.push(Pending { path, size, seq, tick, terminal });
    }
    queue.sort_unstable_by_key(|item| item.seq);
    ensure!(queue.windows(2).all(|pair| !pair[0].terminal && pair[0].seq.checked_add(1) == Some(pair[1].seq)
        && pair[0].tick <= pair[1].tick), "discontinuous live spool");
    let mut next = 0;
    let mut offset = 0;
    let mut closed = false;
    if let Some(last) = queue.last() {
        next = last.seq.checked_add(1).context("sequence overflow")?;
        offset = last.tick.checked_add(1).context("tick overflow")?;
        closed = last.terminal;
    }
    let (tx, upload) = bounded(MAX_PENDING);
    let dest = Arc::new(dest);
    let used = Arc::new(AtomicU64::new(bytes));
    let mut spool = Spool { dest: dest.clone(), dir, epoch, seq: next, used: used.clone(), tx };
    let upload_lease = lease.clone();
    let (stop, rejected) = bounded::<()>(1);
    thread::Builder::new().name("live-replay-upload".into()).spawn(move || {
        let _lease = upload_lease;
        if let Err(error) = deliver(&dest, upload, &used, stop) {
            tracing::warn!(%error, "live replay delivery interrupted; retaining spool");
        }
    })?;
    for item in queue { spool.tx.try_send(item).map_err(|_| anyhow::anyhow!("upload worker unavailable"))?; }
    if closed { return Ok(()); }
    loop {
        let mut frame = crossbeam_channel::select_biased! {
            recv(rejected) -> _ => return Ok(()),
            recv(rx) -> item => match item {
                Ok(frame) => frame,
                Err(_) => break,
            }
        };
        if frame.kind == "start" && next != 0 { frame.kind = "batch"; }
        frame.tick = frame.tick.checked_add(offset).context("live tick overflow")?;
        for event in &mut frame.events { event.tick = event.tick.saturating_add(offset); }
        let terminal = matches!(frame.kind, "finish" | "cancel");
        spool.publish(frame)?;
        if terminal { return Ok(()); }
    }
    Ok(())
}

impl Spool {
    fn publish(&mut self, mut frame: Frame) -> Result<()> {
        let mut tiles = Vec::new();
        let mut size = 0;
        let mut first = true;
        for chunk in std::mem::take(&mut frame.tiles) {
            let tile = terrain::encode(chunk, self.dest.arena)?;
            if !tiles.is_empty() && (tiles.len() >= 256 || size + tile.data.len() > 2 << 20) {
                self.seal(&frame, &tiles, first, false)?;
                first = false;
                tiles.clear();
                size = 0;
            }
            size += tile.data.len();
            tiles.push(tile);
        }
        self.seal(&frame, &tiles, first, true)
    }

    fn seal(&mut self, frame: &Frame, tiles: &[terrain::Tile], first: bool, last: bool) -> Result<()> {
        let kind = if self.seq == 0 { "start" }
            else if last && matches!(frame.kind, "finish" | "cancel") { frame.kind }
            else { "batch" };
        let batch = Batch {
            run_id: &self.dest.run_id, game_id: &self.dest.game_id, epoch: &self.epoch,
            seq: self.seq, tick: frame.tick, kind,
            archive_tick: (self.seq == 0).then_some(frame.archive_tick),
            arena: (self.seq == 0).then_some(self.dest.arena),
            players: &frame.players, blocks: if first { &frame.blocks } else { &[] },
            border: frame.border, tiles, events: if first { &frame.events } else { &[] },
        };
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        serde_json::to_writer(&mut encoder, &batch)?;
        let body = encoder.finish()?;
        ensure!(body.len() <= MAX_POST, "live frame exceeds transport limit");
        let size = body.len() as u64;
        ensure!(self.used.fetch_add(size, Ordering::Relaxed) + size <= MAX_SPOOL, "live spool disk quota exceeded");
        let path = self.dir.join(format!("{}-{}-{kind}.gz", self.seq, frame.tick));
        save(&self.dir, &path, &body)?;
        self.tx.try_send(Pending {
            path, size, seq: self.seq, tick: frame.tick, terminal: matches!(kind, "finish" | "cancel"),
        }).map_err(|_| anyhow::anyhow!("live upload queue exhausted or closed"))?;
        self.seq += 1;
        Ok(())
    }
}

fn deliver(dest: &Destination, rx: Receiver<Pending>, used: &AtomicU64, stop: Sender<()>) -> Result<()> {
    let mut previous: Option<Pending> = None;
    while let Ok(frame) = rx.recv() {
        let mut attempt = 0;
        loop {
            let body = fs::read(&frame.path)?;
            ensure!(body.len() as u64 == frame.size, "live spool frame changed");
            match dest.uploader.post_bytes(&dest.url, &dest.secret, 5, body) {
                Ok(200) => break,
                Ok(403 | 404) => {
                    // Not provisioned: stop capture immediately, and never retry
                    // or retain private bytes for this rejected destination.
                    let _ = stop.try_send(());
                    for item in previous.into_iter().chain([frame]).chain(rx) {
                        fs::remove_file(item.path)?;
                    }
                    tracing::info!("live replay destination declined this run");
                    return Ok(());
                }
                Ok(status @ 400..=499) if !matches!(status, 408 | 429) => {
                    anyhow::bail!("live relay rejected sequence {}: HTTP {status}", frame.seq);
                }
                _ => {
                    ensure!(attempt < 60, "live delivery retry limit reached");
                    thread::sleep(Duration::from_millis(250 << attempt.min(4)));
                    attempt += 1;
                }
            }
        }
        if let Some(old) = previous.take() {
            fs::remove_file(old.path)?;
            used.fetch_sub(old.size, Ordering::Relaxed);
        }
        if frame.terminal {
            fs::remove_file(frame.path)?;
            return Ok(());
        }
        previous = Some(frame);
    }
    Ok(())
}
