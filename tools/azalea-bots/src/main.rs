//! Azalea-based bot client for the beichenmc diffs.
//!
//! Subcommands mirror the `tools/bots/*.js` scripts whose behaviour depends on
//! *client* physics or on exact wire bytes, and emit the same result JSON
//! (`tools/bots/lib/harness.js` `H.finish()`), so `diff-results.js` compares
//! them unchanged.
//!
//! Not a cargo workspace member (see the root `Cargo.toml` `exclude`): it needs
//! nightly Rust, which the server workspace does not.

mod decode_gate;
mod rcon;
mod result;
mod session;

mod scenarios;

use clap::{Parser, Subcommand};

/// Matches `H.VERSION` when the 26.3 bot stack is selected; Azalea pins the
/// protocol constant itself (`azalea-protocol/src/packets/mod.rs`, 777).
pub const MC_VERSION: &str = "26.3";

#[derive(Parser)]
#[command(
    name = "azalea-bots",
    about = "Azalea client for the physics/wire-sensitive beichenmc diffs",
    version
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,

    /// Game host.
    #[arg(long, global = true, default_value = "127.0.0.1")]
    host: String,
    /// Game port.
    #[arg(long, global = true, default_value_t = 25590)]
    port: u16,
    /// RCON port.
    #[arg(long, global = true, default_value_t = 25591)]
    rcon_port: u16,
    /// RCON password.
    #[arg(long, global = true, default_value = "oracle")]
    rcon_pass: String,
    /// Where the result JSON goes.
    #[arg(long, global = true, default_value = "tools/bots/results/azalea")]
    out_dir: std::path::PathBuf,
}

#[derive(Subcommand)]
enum Cmd {
    /// Server-side move validation (port of tools/bots/movement.js).
    Movement {
        /// Bot name (unique per scenario; movement.js uses BotMoveA).
        #[arg(long, default_value = "BotMoveA")]
        name: String,
    },
    /// Fall damage from a 10-block drop (port of tools/bots/fall.js).
    Fall {
        #[arg(long, default_value = "BotFallA")]
        name: String,
        /// Run the water-bucket clutch phase (fall.js: default on).
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        clutch: bool,
    },
    /// Knockback motion-packet diff (port of tools/bots/kb_diff.js).
    KbDiff {
        #[arg(long, default_value = "KbDiffA")]
        attacker: String,
        #[arg(long, default_value = "KbDiffV")]
        victim: String,
    },
    /// Ladder / vine / scaffolding climbing (the climb rows fluids.js only
    /// covers for scaffolding).
    Climb {
        #[arg(long, default_value = "BotClimbA")]
        name: String,
    },
    /// Water placement / pickup / drain cascade / side-face placement
    /// (port of tools/bots/fluids.js).
    Fluids {
        #[arg(long, default_value = "BotFluidA")]
        name: String,
    },
    /// Arrow flight geometry + hit (port of the geometry half of
    /// tools/bots/arrow_diff.js).
    Proj {
        #[arg(long, default_value = "PrjA")]
        attacker: String,
        #[arg(long, default_value = "PrjV")]
        victim: String,
    },
    /// N bots, join/idle/walk phases, RSS+CPU sampled — the bot side of
    /// `tools/bench/run_v1.sh` `smoke:walk:50`.
    Walk {
        #[arg(long, default_value_t = 50)]
        bots: usize,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Username prefix (each bot is `<prefix><i>`).
        #[arg(long, default_value = "AzBench")]
        prefix: String,
    },
    /// Park N bots on a real server for a human playtest: AuthMe
    /// register/login, chat echo, auto-respawn and auto-reconnect. Runs until
    /// stopped; writes no result JSON.
    Playtest {
        #[arg(long, default_value_t = 2)]
        bots: usize,
        /// Username prefix (each bot is `<prefix><i>`, 1-based).
        #[arg(long, default_value = "AzBingo")]
        prefix: String,
        /// AuthMe password for every bot (AUTHME_PASSWORD env var).
        #[arg(long, env = "AUTHME_PASSWORD")]
        password: String,
        /// Gap between logins; must exceed bukkit.yml `connection-throttle`.
        #[arg(long, default_value_t = 5000)]
        join_delay_ms: u64,
    },
}

fn main() -> eyre::Result<()> {
    let cli = Cli::parse();
    let target = scenarios::Target {
        host: cli.host.clone(),
        port: cli.port,
        rcon_port: cli.rcon_port,
        rcon_pass: cli.rcon_pass.clone(),
        out_dir: cli.out_dir.clone(),
    };

    // Azalea's client future is `!Send`, so the whole run is one LocalSet on a
    // current-thread runtime; the blocking work (RCON, file IO) is negligible.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let local = tokio::task::LocalSet::new();

    let pass = local.block_on(&rt, async {
        match cli.cmd {
            Cmd::Movement { name } => scenarios::movement::run(&target, &name).await,
            Cmd::Fall { name, clutch } => scenarios::fall::run(&target, &name, clutch).await,
            Cmd::KbDiff { attacker, victim } => {
                scenarios::kb_diff::run(&target, &attacker, &victim).await
            }
            Cmd::Climb { name } => scenarios::climb::run(&target, &name).await,
            Cmd::Fluids { name } => scenarios::fluids::run(&target, &name).await,
            Cmd::Proj { attacker, victim } => {
                scenarios::proj::run(&target, &attacker, &victim).await
            }
            Cmd::Walk {
                bots,
                seconds,
                prefix,
            } => scenarios::walk::run(&target, bots, seconds, &prefix).await,
            Cmd::Playtest {
                bots,
                prefix,
                password,
                join_delay_ms,
            } => scenarios::playtest::run(&target, bots, &prefix, password, join_delay_ms).await,
        }
    })?;

    std::process::exit(if pass { 0 } else { 1 });
}
