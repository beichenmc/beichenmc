//! Console stdin: each line the server reads from its stdin runs as the
//! console (op level 4), the same way an RCON line does. Pterodactyl's Stop
//! button writes `stop` here, and it goes through the builtin `/stop`.
//!
//! Vanilla's `DedicatedServer` reads the same stream and runs each line as the
//! console source. The reader only forwards lines. End of input (stdin on
//! `/dev/null` under systemd) or a read error ends the reader and nothing else;
//! the server keeps running until a signal or `stop` arrives.

use std::io::BufRead;
use std::sync::Arc;

use tokio::sync::oneshot;

use crate::net::NetShared;

/// Start the `console-stdin` thread. A spawn failure only loses console input.
pub fn spawn_stdin_reader(shared: Arc<NetShared>) {
    let spawned = std::thread::Builder::new()
        .name("console-stdin".into())
        .spawn(move || read_lines(&shared, std::io::stdin().lock()));
    if let Err(e) = spawned {
        tracing::warn!("console stdin unavailable: {e}");
    }
}

/// Forward every line of `input` to the tick thread until it ends.
fn read_lines(shared: &NetShared, input: impl BufRead) {
    for line in input.lines() {
        let line = match line {
            Ok(line) => line,
            Err(e) => {
                tracing::debug!("console stdin read failed: {e}");
                break;
            }
        };
        let Some(line) = command_line(&line) else {
            continue;
        };
        let (reply, answer) = oneshot::channel();
        // `DedicatedServer.createCommandSourceStack` names the console source "Server".
        let sent = shared.send_command("Server".into(), line, reply);
        if sent.is_err() {
            // The tick thread has exited: nothing can run this line.
            break;
        }
        // One console, one line at a time: wait for the answer before reading the next.
        match answer.blocking_recv() {
            Ok(out) if !out.is_empty() => tracing::info!("{out}"),
            Ok(_) => {}
            Err(_) => tracing::debug!("console command dropped: server stopped"),
        }
    }
    tracing::debug!("console stdin closed");
}

/// The command a stdin line carries: surrounding whitespace and one leading
/// `/` removed (vanilla's console accepts both `stop` and `/stop`). `None` for
/// a blank line.
fn command_line(raw: &str) -> Option<String> {
    let line = raw.trim();
    let line = line.strip_prefix('/').unwrap_or(line).trim();
    (!line.is_empty()).then(|| line.to_string())
}
