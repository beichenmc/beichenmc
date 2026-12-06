//! Vanilla's boot-completion line, printed once the game listener is up.
//!
//! `DedicatedServer` prints `Done ({N.NNNs})! For help, type "help"` after
//! `loadLevel()`, before the status/RCON listeners start
//! (`DedicatedServer`, 26.3). N is
//! the seconds the level load took, formatted `%.3f`.
//!
//! Pterodactyl's vanilla egg matches the substring `)! For help, type ` on the
//! console and only then marks the container running (the panel's `done`
//! string), so a server that never prints the line stays yellow forever (plan
//! item 4, `docs/plan/next-iterations.md`).
//!
//! We print it when the game listener has bound, which is our equivalent of
//! "the server is ready": the world is loaded and a client can connect. The
//! seconds are measured from process start (`main` touches [`start`] first),
//! so the number matches vanilla's "time to ready" reading.

use std::time::Instant;

/// Process start, taken by `main` as its first act.
static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// Touch the process-start instant. Called by `main` before anything else
/// runs, so [`line`] counts from process start like vanilla.
pub fn start() {
    let _ = *START;
}

/// Vanilla's exact line: `Done ({seconds:.3}s)! For help, type "help"`.
///
/// The quoted `help` is literal; `seconds` is the elapsed time since process
/// start with three decimals, the precision `DedicatedServer`'s `%.3f` uses.
pub fn line() -> String {
    format!("Done ({:.3}s)! For help, type \"help\"", START.elapsed().as_secs_f64())
}

/// Print the line through the normal logger (stdout and `logs/latest.log`).
pub fn print() {
    tracing::info!("{}", line());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The line keeps vanilla's exact shape: the egg's `done` substring
    /// (`)! For help, type `) matches, and the seconds carry three decimals.
    #[test]
    fn the_line_matches_vanillas_boot_banner() {
        start();
        let line = line();
        let secs = line
            .strip_prefix("Done (")
            .and_then(|s| s.strip_suffix("s)! For help, type \"help\""))
            .unwrap_or_else(|| panic!("not vanilla's shape: {line}"));
        assert_eq!(secs.split('.').nth(1).map(str::len), Some(3), "{line}");
        assert!(secs.parse::<f64>().is_ok_and(|s| (0.0..3600.0).contains(&s)), "{line}");
        // The panel greps this exact substring, not the whole line.
        assert!(line.contains(")! For help, type "), "{line}");
    }
}
