//! `playtest` — park N bots on a real server so a human can playtest with them.
//!
//! Unlike the diff scenarios this never finishes on its own and writes no
//! result JSON. The bots join one every `join_delay_ms` (Bukkit's
//! `connection-throttle` bounces a second login from the same IP inside its
//! window), echo every chat line they receive to stdout, and rely on Azalea's
//! default bot plugins to respawn after death and reconnect after a kick.
//!
//! AuthMe: on every spawn the bot sends `/register` then `/login` (a fresh
//! account registers; a known one fails the register and logs in), and it
//! answers AuthMe's periodic login prompt with `/login`. There is deliberately
//! no "already authenticated" flag: Azalea does not deliver `Event::Disconnect`
//! for every drop (a connection-throttle bounce during login skipped it), so a
//! flag went stale and left the bot unauthenticated until AuthMe's timeout
//! kicked it, forever. A redundant `/login` only earns "already logged in".
//! If AuthMe refuses `/register` (`maxRegPerIp`), register the names once from
//! the server console: `authme register <name> <password>`.
//!
//! Stall watchdog: a bot kicked during login (seen: the throttle bounce when
//! every bot reconnects at once after a server restart) can come back with
//! Azalea delivering it no events at all — no spawn, no chat — so it never
//! sends `/login` and AuthMe kicks it on every timeout, forever. Every event
//! (a bot in a world gets 20 ticks per second) stamps the bot; when one bot has
//! been silent for [`STALL_LIMIT`] the process exits with an error so systemd
//! (`Restart=on-failure`) starts the swarm again with staggered joins.
//! Stop it with Ctrl-C or `systemctl stop <unit>`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use azalea::prelude::*;
use azalea::swarm::prelude::*;

use crate::scenarios::Target;

/// Silence after which a bot counts as stuck. Longer than a server restart
/// (~1.5 min on Bingo Test) would be nicer, but a restart costs nothing here:
/// the bots rejoin as soon as the server answers.
const STALL_LIMIT: Duration = Duration::from_secs(120);
const WATCHDOG_PERIOD: Duration = Duration::from_secs(15);

/// Last event per bot name (see the module docs).
static LAST_EVENT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

#[derive(Clone, Component, Default)]
pub struct BotState {
    password: Arc<String>,
}

/// AuthMe's login prompt (`messages_es.yml` `login.command_usage` and the
/// English default), repeated every `messageInterval` seconds until login.
fn is_login_prompt(text: &str) -> bool {
    text.contains("Inicia sesión con") || text.contains("Please, login with")
}

fn stamp(name: &str) {
    if let Some(map) = LAST_EVENT.get() {
        if let Ok(mut map) = map.lock() {
            if let Some(last) = map.get_mut(name) {
                *last = Instant::now();
            }
        }
    }
}

/// Bots silent for longer than `limit` at `now`, sorted for a stable message.
fn stalled(last: &HashMap<String, Instant>, now: Instant, limit: Duration) -> Vec<String> {
    let mut names: Vec<String> = last
        .iter()
        .filter(|(_, at)| now.saturating_duration_since(**at) > limit)
        .map(|(name, _)| name.clone())
        .collect();
    names.sort();
    names
}

fn start_watchdog(names: &[String], join_delay_ms: u64) {
    let start = Instant::now();
    let initial = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            // A bot that has not joined yet is not silent: its clock starts at its turn.
            (name.clone(), start + Duration::from_millis(join_delay_ms * i as u64))
        })
        .collect();
    if LAST_EVENT.set(Mutex::new(initial)).is_err() {
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(WATCHDOG_PERIOD);
        let Some(map) = LAST_EVENT.get() else { return };
        let silent = match map.lock() {
            Ok(map) => stalled(&map, Instant::now(), STALL_LIMIT),
            Err(_) => return,
        };
        if !silent.is_empty() {
            eprintln!(
                "watchdog: no events from {} for {}s; exiting so systemd restarts the swarm",
                silent.join(", "),
                STALL_LIMIT.as_secs()
            );
            std::process::exit(1);
        }
    });
}

async fn handle(bot: Client, event: Event, state: BotState) -> eyre::Result<()> {
    stamp(&bot.username());
    match event {
        Event::Spawn => {
            println!("[{}] spawned, sending /register + /login", bot.username());
            bot.chat(format!("/register {0} {0}", state.password));
            tokio::time::sleep(Duration::from_secs(2)).await;
            bot.chat(format!("/login {}", state.password));
        }
        Event::Chat(m) => {
            let text = m.message().to_string();
            println!("[{}] chat: {text}", bot.username());
            if is_login_prompt(&text) {
                bot.chat(format!("/login {}", state.password));
            }
        }
        Event::Death(_) => println!("[{}] died (auto-respawn)", bot.username()),
        Event::Disconnect(reason) => {
            let why = reason.map(|r| r.to_string()).unwrap_or_default();
            println!("[{}] disconnected: {why} (auto-reconnect)", bot.username());
        }
        _ => {}
    }
    Ok(())
}

pub async fn run(
    t: &Target,
    n: usize,
    prefix: &str,
    password: String,
    join_delay_ms: u64,
) -> eyre::Result<bool> {
    let password = Arc::new(password);
    let names: Vec<String> = (1..=n).map(|i| format!("{prefix}{i}")).collect();
    let mut builder = SwarmBuilder::new().set_handler(handle);
    for name in &names {
        builder = builder.add_account_with_state(
            Account::offline(name),
            BotState {
                password: password.clone(),
            },
        );
    }
    start_watchdog(&names, join_delay_ms);
    let address = format!("{}:{}", t.host, t.port);
    println!("joining {n} bots ({prefix}1..{prefix}{n}) to {address}, {join_delay_ms} ms apart");
    let exit = builder
        .join_delay(Duration::from_millis(join_delay_ms))
        .start(address)
        .await;
    eyre::bail!("swarm stopped: {exit:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bots_silent_past_the_limit_are_stalled() {
        let now = Instant::now();
        let limit = Duration::from_secs(120);
        let mut last = HashMap::new();
        last.insert("Fresh".to_string(), now - Duration::from_secs(5));
        last.insert("Edge".to_string(), now - limit);
        last.insert("Stuck".to_string(), now - Duration::from_secs(121));
        // A bot whose join turn is still ahead is never stalled.
        last.insert("Waiting".to_string(), now + Duration::from_secs(10));
        assert_eq!(stalled(&last, now, limit), vec!["Stuck".to_string()]);
    }
}
