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
                                            let safe_line = redact_console_command(line);
                                            println!(
                                                "{}",
                                                state.brand_text(&format!(
                                                    "[北辰] Unknown console command {safe_line} (try help)."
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

/// Redact password and 2FA code arguments from sensitive auth commands before echoing
/// them to the console log (e.g. when auth is disabled and a command falls through to
/// `CommandOutcome::PassToBackend`).
///
/// Preserves the command word, subcommand, and target username when unambiguous while
/// replacing credential/TOTP arguments with `<redacted>`.
pub(crate) fn redact_console_command(line: &str) -> String {
    let trimmed = line.trim();
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let Some(&first_tok) = tokens.first() else {
        return String::new();
    };
    let bare = first_tok.trim_start_matches('/');
    let root = bare.rsplit_once(':').map(|(_, r)| r).unwrap_or(bare);
    let root_lc = root.to_ascii_lowercase();

    match root_lc.as_str() {
        "authme" | "beichenauth" | "limboauth" | "fastlogin" | "nlogin" => {
            if tokens.len() <= 1 {
                return first_tok.to_owned();
            }
            let sub_lc = tokens[1].to_ascii_lowercase();
            match sub_lc.as_str() {
                // Known non-secret administrative subcommands.
                "help" | "?" | "reload" | "status" | "info" | "lookup" | "whois" | "accounts"
                | "list" | "premium" | "forcelogin" | "force_login" | "logout" | "forcelogout"
                | "removetotp" | "reset2fa" | "unblock" | "clearbruteforce" | "sessions"
                | "purgesessions" | "version" | "stats" | "migrate" | "import" | "export" => {
                    tokens.join(" ")
                }
                // Subcommands shaped `<cmd> <sub> <username> [password...]`: keep through username.
                "register" | "reg" | "password" | "changepassword" | "changepass" | "cpw"
                | "cp" | "cracked" | "unregister" | "unreg" | "setpass" | "setpassword"
                | "resetpass" | "resetpassword" => {
                    if tokens.len() > 3 {
                        format!("{} {} {} <redacted>", tokens[0], tokens[1], tokens[2])
                    } else {
                        tokens.join(" ")
                    }
                }
                // `login`/`l`/`log`, `2fa`/`totp`, and any unrecognized subcommand fail closed
                // after the subcommand word so credentials or TOTP codes are never echoed.
                _ => {
                    if tokens.len() > 2 {
                        format!("{} {} <redacted>", tokens[0], tokens[1])
                    } else {
                        tokens.join(" ")
                    }
                }
            }
        }
        "2fa" | "totp" => {
            if tokens.len() <= 1 {
                return first_tok.to_owned();
            }
            let sub_lc = tokens[1].to_ascii_lowercase();
            if matches!(
                sub_lc.as_str(),
                "confirm" | "verify" | "enable" | "disable" | "setup" | "status" | "help" | "recovery"
            ) {
                if tokens.len() > 2 {
                    format!("{} {} <redacted>", tokens[0], tokens[1])
                } else {
                    tokens.join(" ")
                }
            } else {
                format!("{first_tok} <redacted>")
            }
        }
        "register" | "reg" | "login" | "l" | "log" | "changepassword" | "changepass" | "cpw"
        | "cp" | "unregister" | "unreg" | "cracked" => {
            if tokens.len() > 1 {
                format!("{first_tok} <redacted>")
            } else {
                first_tok.to_owned()
            }
        }
        _ => line.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::redact_console_command;

    #[test]
    fn redacts_umbrella_auth_commands_preserving_subcommand_and_username() {
        assert_eq!(
            redact_console_command("authme register Alice SuperSecret123"),
            "authme register Alice <redacted>"
        );
        assert_eq!(
            redact_console_command("beichenauth changepassword Alice OldPw NewPw"),
            "beichenauth changepassword Alice <redacted>"
        );
        assert_eq!(
            redact_console_command("limboauth reg Bob pw1 pw1"),
            "limboauth reg Bob <redacted>"
        );
        assert_eq!(
            redact_console_command("fastlogin cracked Carol NewPass"),
            "fastlogin cracked Carol <redacted>"
        );
        assert_eq!(
            redact_console_command("nlogin changepass Dave old new"),
            "nlogin changepass Dave <redacted>"
        );
        assert_eq!(
            redact_console_command("authme unregister Eve SecretPw"),
            "authme unregister Eve <redacted>"
        );
        assert_eq!(
            redact_console_command("authme unregister Eve"),
            "authme unregister Eve"
        );
        assert_eq!(
            redact_console_command("beichenauth 2fa 123456"),
            "beichenauth 2fa <redacted>"
        );
        assert_eq!(
            redact_console_command("nlogin setpass Frank HiddenPw"),
            "nlogin setpass Frank <redacted>"
        );
        assert_eq!(
            redact_console_command("nlogin customsub SecretToken"),
            "nlogin customsub <redacted>"
        );
        assert_eq!(
            redact_console_command("authme reload"),
            "authme reload"
        );
        assert_eq!(
            redact_console_command("beichenauth forcelogin Alice"),
            "beichenauth forcelogin Alice"
        );
        assert_eq!(
            redact_console_command("authme:authme register Alice Secret"),
            "authme:authme register Alice <redacted>"
        );
    }

    #[test]
    fn redacts_direct_and_namespaced_auth_commands() {
        assert_eq!(redact_console_command("login MyPass"), "login <redacted>");
        assert_eq!(redact_console_command("l MyPass"), "l <redacted>");
        assert_eq!(redact_console_command("log MyPass"), "log <redacted>");
        assert_eq!(redact_console_command("/register pw1 pw1"), "/register <redacted>");
        assert_eq!(redact_console_command("reg pw1 pw1"), "reg <redacted>");
        assert_eq!(redact_console_command("changepassword old new"), "changepassword <redacted>");
        assert_eq!(redact_console_command("changepass old new"), "changepass <redacted>");
        assert_eq!(redact_console_command("cpw old new"), "cpw <redacted>");
        assert_eq!(redact_console_command("cp old new"), "cp <redacted>");
        assert_eq!(redact_console_command("unregister MyPass"), "unregister <redacted>");
        assert_eq!(redact_console_command("unreg MyPass"), "unreg <redacted>");
        assert_eq!(redact_console_command("cracked NewPass"), "cracked <redacted>");
        assert_eq!(redact_console_command("2fa confirm 123456"), "2fa confirm <redacted>");
        assert_eq!(redact_console_command("totp verify 654321"), "totp verify <redacted>");
        assert_eq!(redact_console_command("2fa 123456"), "2fa <redacted>");
        assert_eq!(redact_console_command("authme:login secret"), "authme:login <redacted>");
        assert_eq!(redact_console_command("nlogin:register pw pw"), "nlogin:register <redacted>");
        assert_eq!(redact_console_command("login"), "login");
    }

    #[test]
    fn leaves_non_sensitive_console_commands_unchanged() {
        assert_eq!(redact_console_command(""), "");
        assert_eq!(redact_console_command("   "), "");
        assert_eq!(redact_console_command("say hello world"), "say hello world");
        assert_eq!(redact_console_command("whitelist add Alice"), "whitelist add Alice");
    }
}
