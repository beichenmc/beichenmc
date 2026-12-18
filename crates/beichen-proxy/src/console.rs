//! Interactive stdin console for Pterodactyl panel & terminal operators.
//!
//! Reads commands line-by-line from `stdin` without blocking the Tokio runtime:
//! - `stop` / `end` / `shutdown` -> triggers clean proxy shutdown
//! - `help` -> prints available console commands
//! - `reload`, `proxy status|reload`, `glist`, `find`, `send`, `alert`
//! - `beichenauth ...` / `authme ...` / `limboauth ...` / `fastlogin ...`
//! - All AdvancedBan commands (`ban`, `tempban`, `ipban`, `tempipban`, `mute`, `tempmute`,
//!   `warn`, `tempwarn`, `kick`, `unban`, `unipban`, `unmute`, `unwarn`, `check`, `history`,
//!   `warns`, `banlist`, `change-reason`)!

use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

use crate::commands::{execute_command, CommandOutcome, CommandSender};
use crate::state::ProxyState;

/// Spawn the non-blocking interactive stdin console reader.
///
/// If stdin hits EOF (e.g. running under systemd with `StandardInput=null`), the loop
/// exits quietly **without** shutting down the proxy! Only an explicit `stop`/`end`/`shutdown`
/// command triggers `stop_tx`.
pub fn spawn_console(
    state: Arc<ProxyState>,
    stop_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut lines = BufReader::new(stdin).lines();
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                next = lines.next_line() => {
                    match next {
                        Ok(Some(raw)) => {
                            let line = raw.trim();
                            if line.is_empty() {
                                continue;
                            }
                            let cmd_word = line
                                .trim_start_matches('/')
                                .split_whitespace()
                                .next()
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            match cmd_word.as_str() {
                                "stop" | "end" | "shutdown" => {
                                    println!("[北辰] Shutting down beichenmc-proxy (console command)...");
                                    let _ = stop_tx.send(true);
                                    break;
                                }
                                "help" | "?" => {
                                    println!(
                                        "[北辰] Console commands:\n\
                                         - stop | end | shutdown\n\
                                         - reload | proxy status | proxy reload\n\
                                         - glist | find <player> | send <player|all> <server> | alert <msg> | server\n\
                                         - ban | tempban | ipban | tempipban | mute | tempmute | warn | tempwarn | kick\n\
                                         - unban | unipban | unmute | unwarn | check | history | warns | banlist | change-reason\n\
                                         - beichenauth | authme | limboauth | fastlogin <subcommand>"
                                    );
                                }
                                _ => {
                                    match execute_command(&state, CommandSender::console(), line).await {
                                        CommandOutcome::Handled(out) => {
                                            for l in out {
                                                println!("{}", crate::status::strip_formatting(&l));
                                            }
                                        }
                                        CommandOutcome::PassToBackend => {
                                            println!(
                                                "{}",
                                                state.brand_text(&format!(
                                                    "[北辰] Unknown console command {line} (try help)."
                                                ))
                                            );
                                        }
                                        CommandOutcome::Kick { messages, .. }
                                        | CommandOutcome::LogoutToLimbo { messages }
                                        | CommandOutcome::RefreshSkin { messages, .. } => {
                                            for l in messages {
                                                println!("{}", crate::status::strip_formatting(&l));
                                            }
                                        }
                                        CommandOutcome::SwitchServer { message, .. } => {
                                            println!("{}", crate::status::strip_formatting(&message));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            // EOF (daemonized / redirected from /dev/null) -> exit console loop silently.
                            break;
                        }
                        Err(e) => {
                            tracing::debug!(err = %e, "console stdin read stopped");
                            break;
                        }
                    }
                }
            }
        }
    });
}
