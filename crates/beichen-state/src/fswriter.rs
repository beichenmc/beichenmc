//! The server's log output: a dedicated thread with a bounded queue, separate from the file writer.
//!
//! Logging used to be one fs-writer job per event. A stalled stdout (a full pipe, a slow console) then blocked every file write and
//! every POI prefetch behind it, and the queue grew without bound (review M6). Now the subscriber queues lines on a thread of its own,
//! with a bounded queue: a line the queue cannot take is dropped and counted, and the count is written when the queue empties. The
//! tick thread never waits on a log write.
//!
//! Lines also go to `logs/latest.log`, relative to the working directory, as vanilla writes them. The log thread appends that copy
//! without ANSI escape sequences. On start, a previous `latest.log` is gzipped to `logs/<date>-<n>.log.gz` first.
//!
//! File writes stay on `beichen_world::fswriter`; [`drain`] and [`submit`] are re-exported for the callers that use them.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{bounded, Sender, TrySendError};

pub use beichen_world::fswriter::{drain, submit};

/// Output chunks the log queue holds before it starts dropping.
const LOG_QUEUE: usize = 8192;

/// The server's log directory and its file, relative to the working directory, as vanilla keeps them.
const LOG_DIR: &str = "logs";
const LOG_FILE: &str = "logs/latest.log";

enum Line {
    /// One console chunk: stdout only (the short `console_fmt` layout).
    Console(Vec<u8>),
    /// One file chunk: `logs/latest.log` only (full timestamps, module paths).
    File(Vec<u8>),
    /// Acknowledged once every line queued before it has been written.
    Drain(Sender<()>),
}

/// Lines dropped since the log thread last reported them.
static DROPPED: AtomicU64 = AtomicU64::new(0);

static TX: LazyLock<Sender<Line>> = LazyLock::new(|| {
    let (tx, rx) = bounded::<Line>(LOG_QUEUE);
    std::thread::Builder::new()
        .name("log-writer".into())
        .spawn(move || {
            beichen_profiler::register_current_thread("log-writer");
            let mut log = LogFile::open();
            while let Ok(line) = rx.recv() {
                match line {
                    Line::Console(buf) => {
                        write_out(&buf);
                        note_dropped(&mut log);
                        if rx.is_empty() {
                            log.flush();
                        }
                    }
                    Line::File(buf) => {
                        log.emit(&buf);
                        note_dropped(&mut log);
                        if rx.is_empty() {
                            log.flush();
                        }
                    }
                    Line::Drain(ack) => {
                        log.flush();
                        let _ = ack.send(());
                    }
                }
            }
        })
        .expect("spawn the log-writer thread");
    tx
});

fn write_out(buf: &[u8]) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(buf);
    let _ = out.flush();
}

/// Report the lines a full queue dropped, both sinks: a drop is the console's news.
fn note_dropped(log: &mut LogFile) {
    let dropped = DROPPED.swap(0, Ordering::Relaxed);
    if dropped > 0 {
        let msg = format!("[log] {dropped} line(s) dropped: the log queue was full\n");
        write_out(msg.as_bytes());
        log.emit(msg.as_bytes());
    }
}

/// The `logs/latest.log` copy of the output, owned by the log thread. It becomes `None` once opening or writing fails: the failure is
/// reported once on stdout, and stdout logging carries on alone.
struct LogFile {
    file: Option<BufWriter<File>>,
}

impl LogFile {
    fn open() -> Self {
        match open_latest() {
            Ok(file) => LogFile { file: Some(BufWriter::new(file)) },
            Err(e) => {
                report(&e);
                LogFile { file: None }
            }
        }
    }

    /// The file copy only: stdout is the console layer's, and a line must not
    /// appear twice in the panel.
    fn emit(&mut self, buf: &[u8]) {
        let result = match self.file.as_mut() {
            Some(file) => file.write_all(&strip_ansi(buf)),
            None => return,
        };
        if let Err(e) = result {
            self.fail(e);
        }
    }

    fn flush(&mut self) {
        let result = match self.file.as_mut() {
            Some(file) => file.flush(),
            None => return,
        };
        if let Err(e) = result {
            self.fail(e);
        }
    }

    fn fail(&mut self, e: io::Error) {
        self.file = None;
        report(&e);
    }
}

/// Say once on stdout that the file copy is off.
fn report(e: &io::Error) {
    write_out(format!("[log] cannot write {LOG_FILE}: {e}; logging to stdout only\n").as_bytes());
}

/// Rotate the previous `latest.log` out of the way, then create a fresh one. A failed rotation fails the open, so the old log is
/// never truncated.
fn open_latest() -> io::Result<File> {
    let dir = Path::new(LOG_DIR);
    let latest = Path::new(LOG_FILE);
    fs::create_dir_all(dir)?;
    match fs::metadata(latest) {
        Ok(meta) => rotate(latest, dir, meta.modified()?)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    File::create(latest)
}

/// Gzip `latest` into `dir/<date>-<n>.log.gz`, the date being the file's modification date in UTC, then remove `latest`.
fn rotate(latest: &Path, dir: &Path, modified: SystemTime) -> io::Result<()> {
    let target = rotated_name(dir, &utc_date(modified));
    let out = File::options().write(true).create_new(true).open(&target)?;
    if let Err(e) = gzip(latest, out) {
        let _ = fs::remove_file(&target);
        return Err(e);
    }
    fs::remove_file(latest)
}

fn gzip(src: &Path, out: File) -> io::Result<()> {
    let mut src = File::open(src)?;
    let mut enc = flate2::write::GzEncoder::new(out, flate2::Compression::default());
    io::copy(&mut src, &mut enc)?;
    enc.finish()?;
    Ok(())
}

/// The first `<date>-<n>.log.gz` in `dir` that does not exist yet, counting `n` from 1.
fn rotated_name(dir: &Path, date: &str) -> PathBuf {
    let mut n = 1u32;
    loop {
        let candidate = dir.join(format!("{date}-{n}.log.gz"));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// `YYYY-MM-DD` of `t` in UTC.
fn utc_date(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 to (year, month, day) in the proleptic Gregorian calendar (H. Hinnant's `civil_from_days`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

/// `buf` without CSI escape sequences: `ESC [`, then parameters and intermediates, then a final byte in `0x40..=0x7E`. Borrows when
/// there is nothing to strip, which is the common case.
fn strip_ansi(buf: &[u8]) -> Cow<'_, [u8]> {
    if !buf.contains(&0x1b) {
        return Cow::Borrowed(buf);
    }
    let mut out = Vec::with_capacity(buf.len());
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == 0x1b && buf.get(i + 1) == Some(&b'[') {
            i = match buf[i + 2..].iter().position(|b| (0x40..=0x7e).contains(b)) {
                Some(p) => i + 2 + p + 1,
                None => buf.len(),
            };
        } else {
            out.push(buf[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// Wait at most `timeout` for the log lines queued so far to be written. For the exit paths, which would otherwise lose them.
/// Returns `false` when the log thread did not answer in time (its stdout is stuck, say).
pub fn drain_logs(timeout: Duration) -> bool {
    let (ack_tx, ack_rx) = bounded::<()>(1);
    if TX.send_timeout(Line::Drain(ack_tx), timeout).is_err() {
        return false;
    }
    ack_rx.recv_timeout(timeout).is_ok()
}

/// Which sink a [`LogWriter`] feeds.
#[derive(Clone, Copy)]
enum Sink {
    Console,
    File,
}

/// The `tracing` subscriber's output: one writer per sink, both drained by the
/// log thread so a stalled stdout never blocks the tick thread.
pub struct LogWriter {
    sink: Sink,
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let line = match self.sink {
            Sink::Console => Line::Console(buf.to_vec()),
            Sink::File => Line::File(buf.to_vec()),
        };
        queue_line(&TX, line);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Queue one pre-tagged chunk without waiting (a full queue drops and counts it).
fn queue_line(tx: &Sender<Line>, line: Line) {
    match tx.try_send(line) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// `MakeWriter` for the console layer of `tracing_subscriber::fmt`.
pub fn console_writer() -> LogWriter {
    LogWriter { sink: Sink::Console }
}

/// `MakeWriter` for the `logs/latest.log` layer of `tracing_subscriber::fmt`.
pub fn file_writer() -> LogWriter {
    LogWriter { sink: Sink::File }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// M6: a queue that is full drops the line at once; the caller is never held. A full bounded queue with no reader stands in for a
    /// stalled stdout.
    #[test]
    fn a_full_log_queue_drops_without_blocking() {
        let (tx, rx) = bounded::<Line>(2);
        queue_line(&tx, Line::Console(b"a".to_vec()));
        queue_line(&tx, Line::Console(b"b".to_vec()));
        let before = DROPPED.load(Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        queue_line(&tx, Line::Console(b"c".to_vec()));
        assert!(t0.elapsed() < Duration::from_millis(100), "a full queue must not block the caller");
        assert_eq!(DROPPED.load(Ordering::Relaxed) - before, 1, "the dropped line is counted");
        drop(rx);
    }

    /// The file copy drops CSI escape sequences (colours, cursor moves) and keeps everything else byte for byte.
    #[test]
    fn ansi_codes_are_stripped_from_the_file_copy() {
        assert_eq!(&*strip_ansi(b"\x1b[32m[Server thread/INFO]:\x1b[0m <Steve> hi\n"), b"[Server thread/INFO]: <Steve> hi\n");
        assert_eq!(&*strip_ansi(b"\x1b[1;31mred\x1b[m and \x1b[2K"), b"red and ");
        assert_eq!(&*strip_ansi(b"plain text\n"), b"plain text\n");
        assert!(matches!(strip_ansi(b"plain text\n"), Cow::Borrowed(_)));
    }

    /// Rotation names the first free `<date>-<n>.log.gz`: a gap is filled before the next index, and a new date starts at 1.
    #[test]
    fn rotation_takes_the_first_free_index() {
        let dir = std::env::temp_dir().join(format!("beichen-fswriter-rotation-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(rotated_name(&dir, "2026-11-08"), dir.join("2026-11-08-1.log.gz"));
        fs::write(dir.join("2026-11-08-1.log.gz"), b"").unwrap();
        fs::write(dir.join("2026-11-08-2.log.gz"), b"").unwrap();
        fs::write(dir.join("2026-11-08-4.log.gz"), b"").unwrap();
        assert_eq!(rotated_name(&dir, "2026-11-08"), dir.join("2026-11-08-3.log.gz"));
        assert_eq!(rotated_name(&dir, "2026-11-09"), dir.join("2026-11-09-1.log.gz"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_date_follows_the_civil_calendar() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
    }
}
