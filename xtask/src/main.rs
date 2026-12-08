//! `cargo xtask` — agent harness for running beichenmc test instances.
//!
//! Slot contract: slot k (0..=9) owns game port 256<k>0 and RCON 257<k>0
//! (password `smoke`), config `run/t<k>/server.toml` + `server.properties`,
//! world `run/worlds/t<k>`, pidfile `run/t<k>/server.pid`, log `run/t<k>/server.log`.
//! Slots 10-11 (gate lane 2) continue in a second block: game 258<k-10>0,
//! RCON 259<k-10>0 (front ports are game+5/+6/+7 as for every slot).
//! The vanilla oracle (25590/25591) is never a slot.

use std::path::{Path, PathBuf};
use std::process::exit;

mod audit;
mod config_schema;
mod dist;
mod coverage;
mod gate;
mod guests;
mod front;
mod serve;
mod precheck;
mod sys;
mod version;
mod worktree;
mod worldgen_assets;
mod density_dump;
mod old_blend;
#[cfg(test)]
mod live_ring;
mod worldgen_diff;
mod worldgen_replay;
mod worldgen_starts;
mod testkit_layout;

pub use serve::Ctx;

pub type Res<T> = Result<T, String>;

pub const MAX_SLOT: u8 = 11;
/// First slot of the second port block (game 25800.., RCON 25900..): the first ten slots fill
/// 25600-25799, and staging (0-3), the gate (7-8) and the workers (4, 5, 6, 9) use all of them.
const BLOCK2_FIRST: u8 = 10;
/// Reserved for the vanilla oracle (`run` outside slot management).
pub const ORACLE_GAME_PORT: u16 = 25590;
pub const ORACLE_RCON_PORT: u16 = 25591;
/// Reserved for the Paper oracle (`.vanilla/paper-oracle`).
pub const PAPER_ORACLE_GAME_PORT: u16 = 25594;
pub const PAPER_ORACLE_RCON_PORT: u16 = 25595;
pub const RCON_PASS: &str = "smoke";

/// One agent slot: ports, run dir, world dir.
#[derive(Debug, Clone, Copy)]
pub struct Slot {
    pub k: u8,
}

impl Slot {
    pub fn parse(s: &str) -> Res<Slot> {
        let k: u8 = s.parse().map_err(|_| format!("slot must be 0..={MAX_SLOT}, got '{s}'"))?;
        if k > MAX_SLOT {
            return Err(format!("slot must be 0..={MAX_SLOT}, got '{s}'"));
        }
        let slot = Slot { k };
        if slot.collides_oracle() {
            return Err(format!("slot {k} collides with the vanilla/Paper oracle ports"));
        }
        Ok(slot)
    }

    /// True when either slot port is one of the vanilla/Paper oracle ports.
    pub fn collides_oracle(self) -> bool {
        let reserved = [ORACLE_GAME_PORT, ORACLE_RCON_PORT, PAPER_ORACLE_GAME_PORT, PAPER_ORACLE_RCON_PORT];
        reserved.contains(&self.game_port()) || reserved.contains(&self.rcon_port())
    }

    /// 256<k>0 (slots 10-11: 258<k-10>0).
    pub fn game_port(self) -> u16 {
        self.port_base(25600, 25800)
    }
    /// 257<k>0 (slots 10-11: 259<k-10>0).
    pub fn rcon_port(self) -> u16 {
        self.port_base(25700, 25900)
    }

    fn port_base(self, block1: u16, block2: u16) -> u16 {
        if self.k < BLOCK2_FIRST {
            block1 + u16::from(self.k) * 10
        } else {
            block2 + u16::from(self.k - BLOCK2_FIRST) * 10
        }
    }

    /// True for any port in the slot ranges (25600..=25999).
    pub fn is_slot_port(port: u16) -> bool {
        (25600..26000).contains(&port)
    }

    /// run/t<k>/ under `root`.
    pub fn dir(self, root: &Path) -> PathBuf {
        root.join("run").join(format!("t{}", self.k))
    }
    pub fn config(self, root: &Path) -> PathBuf {
        self.dir(root).join("server.toml")
    }
    pub fn pidfile(self, root: &Path) -> PathBuf {
        self.dir(root).join("server.pid")
    }
    pub fn log(self, root: &Path) -> PathBuf {
        self.dir(root).join("server.log")
    }
    /// run/worlds/t<k>/ — the slot's private staged world.
    pub fn world(self, root: &Path) -> PathBuf {
        root.join("run").join("worlds").join(format!("t{}", self.k))
    }
}

fn usage() -> ! {
    eprintln!(
        "cargo xtask <command>\n\
         \n\
         slot <k>                          print the slot contract\n\
         serve <k> --profile <name>        build + stage + write config + start\n\
             [--world <src>] [--fresh] [--release] [--max-players N] [--bin <exe>]\n\
             [--server-set key=value]      override a server.toml key (table.key for a table), repeatable\n\
             [--front]                     also start the Velocity front (+ decode tap)\n\
             [--front-modern]              as --front, but Velocity uses modern forwarding on 256<k>7 (secret in run/t<k>/front/)\n\
         stop <k> [--kill]                 stop the slot's front, then its server (RCON, kill fallback)\n\
         status                            table of slots 0-11 (FRONT = live front processes)\n\
         suite <k> [--front]               tools/bots/suite.sh against the slot (or its front)\n\
         bots <k> <script.js> [args] [--front]  tools/bots script on the slot (or its front)\n\
         oracle-front start|stop           Velocity on 25596 fronting the vanilla oracle (25590)\n\
         gate [--slots A,B] [--lane 1|2] [--no-front] [--no-perf] [--remote <ssh-host> <sha>]  merge gate (check, test, suite, meetups e2e, tap, perf)\n\
         precheck [--select]               cross-cutting checks before a worker reports done (check, invariant tests, the tests the branch's diff selects; --select prints only the selection)\n\
         dist [--features CSV] [--out-dir DIR] [--no-strip] [--skip-plugin-compile]  build dist beichenmc + beichen-plugin-compile, detach .debug sidecar, print sizes\n\
         audit-server-borrows [--root DIR] [--all] [--max-mut N] [--json]  count gameplay functions borrowing &mut Server / &Server per module\n\
         worktree add|list|remove [name]   parallel checkouts at $BEICHEN_WT_ROOT|E:/wt|~/wt/<name> (--force)\n\
         fuzz <target> [secs]              run a libFuzzer target from fuzz/ against its seed corpus (nightly; see fuzz/README.md)\n\
         version fetch|activate <id>  pinned vanilla trees; .vanilla/ = active\n\
         coverage sync|seed|report registry coverage matrix (blocks/items/entities)\n\
             [--required uhc]              with report: list required UHC entity types still inert\n\
         worldgen-assets [--check] [--tree DIR]  refresh crates/worldgen/assets from the jar (structure, worldgen, tags, dimension)\n\
         worldgen-diff --ref DIR --seed S --stage noise|surface|carvers|features|full\n\
             [--settings minecraft:overworld] [--settings-json FILE] --rect CX0 CZ0 CX1 CZ1\n\
         worldgen-starts <seed> <cx0> <cz0> <cx1> <cz1>   overworld structure starts of a chunk rect (port StructureCheck)\n\
         config-schema [--reference DIR]     rebuild crates/paper/assets/schema.json from the reference configs\n\
         extract-vanilla [--accept-eula ...] extract local vanilla assets from Mojang's official server JAR (EULA-compliant)\n\
         extract-bedrock [--accept-eula ...] extract local Bedrock mappings from Mojang's official BDS archive (EULA-compliant)\n\
         check-eula                          verify zero Mojang assets or forbidden claims are tracked in git\n"
    );
    exit(2);
}

fn print_slot(slot: Slot) {
    println!("slot {}:", slot.k);
    println!("  game port : {}", slot.game_port());
    println!("  rcon      : 127.0.0.1:{} (pass '{RCON_PASS}')", slot.rcon_port());
    println!("  front     : 127.0.0.1:{} (offline), tap 127.0.0.1:{}", front::Forwarding::Offline.client_port(slot), front::tap_port(slot));
    println!("  config    : run/t{0}/server.toml + server.properties", slot.k);
    println!("  world     : run/worlds/t{0}  (staged copy)", slot.k);
    println!("  binary    : target/{{debug,release}}/beichenmc.exe (or --bin)");
    println!("  pidfile   : run/t{0}/server.pid", slot.k);
    println!("  log       : run/t{0}/server.log", slot.k);
}

fn main() {
    let code = match real_main(std::env::args().skip(1).collect()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("xtask: {e}");
            1
        }
    };
    exit(code);
}

fn real_main(args: Vec<String>) -> Res<i32> {
    let cmd = args.first().map(String::as_str).unwrap_or("");
    match cmd {
        "slot" => {
            let k = args.get(1).ok_or("slot needs <k>")?;
            print_slot(Slot::parse(k)?);
            Ok(0)
        }
        "serve" => serve::serve(&args[1..]),
        "gate" => gate::gate(&args[1..]),
        "stop" => serve::stop(&args[1..]),
        "status" => serve::status(),
        "suite" => serve::suite(&args[1..]),
        "bots" => serve::bots(&args[1..]),
        "worktree" => worktree::worktree(&args[1..]),
        "coverage" => coverage::coverage(&args[1..]),
        "testkit" => testkit_layout::testkit(&args[1..]),
        "precheck" => precheck::precheck(&args[1..]),
        "dist" => dist::dist(&args[1..]),
        "audit-server-borrows" => audit::audit_server_borrows(&args[1..]),
        "worldgen-assets" => worldgen_assets::worldgen_assets(&args[1..]),
        "worldgen-diff" => worldgen_diff::worldgen_diff(&args[1..]),
        "worldgen-starts" => worldgen_starts::worldgen_starts(&args[1..]),
        "density-dump" => density_dump::density_dump(&args[1..]),
        "version" => version::version(&args[1..]),
        "oracle-front" => front::oracle_front(&args[1..]),
        "config-schema" => config_schema::config_schema(&args[1..]),
        "extract-vanilla" => run_vanilla_extract("extract", &args[1..]),
        "extract-bedrock" => run_vanilla_extract("extract-bedrock", &args[1..]),
        "check-eula" => run_vanilla_extract("check-eula", &args[1..]),

        "fuzz" => fuzz_run(&args[1..]),
        "help" | "-h" | "--help" => usage(),
        other => {
            eprintln!("unknown command '{other}'");
            usage();
        }
    }
}

/// `xtask fuzz <target> [secs]` — one libFuzzer run of the `fuzz/` cargo-fuzz
/// workspace against its committed seed corpus (see `fuzz/README.md`).
/// Nightly only; the fuzz crate is outside the workspace's members so normal
/// builds never compile it.
fn fuzz_run(args: &[String]) -> Res<i32> {
    let target = args.first().ok_or("fuzz needs <target> [secs] (see fuzz/README.md)")?;
    let secs = args.get(1).map(String::as_str).unwrap_or("60");
    let dir = std::env::current_dir().map_err(|e| e.to_string())?.join("fuzz");
    if !dir.join("Cargo.toml").exists() {
        return Err("run `cargo xtask fuzz` from the repo root".into());
    }
    sys::run_in(
        "cargo",
        &[
            "+nightly".to_string(),
            "fuzz".to_string(),
            "run".to_string(),
            target.clone(),
            format!("seeds/{target}"),
            "--".to_string(),
            format!("-max_total_time={secs}"),
        ],
        &dir,
    )
}

/// Delegate `extract-vanilla` / `check-eula` to the zero-game-dependency
/// `beichen-vanilla-extract` crate so the exact same tool works both before
/// and after vanilla assets are extracted.
fn run_vanilla_extract(subcmd: &str, args: &[String]) -> Res<i32> {
    let root = Ctx::new()?.root;
    let mut cmd_args = vec![
        "run".to_string(),
        "-q".to_string(),
        "-p".to_string(),
        "beichen-vanilla-extract".to_string(),
        "--".to_string(),
        subcmd.to_string(),
    ];
    cmd_args.extend(args.iter().cloned());
    sys::run_in("cargo", &cmd_args, &root)
}
