//! `beichen-pregen` — pregenerate a Meetups arena bank with the live worldgen
//! driver (plan W10: the Rust replacement for `tools/arena_bank/arena_bank.py`).
//!
//! The export is `beichen_world::pregen::export_bank`, the one bank writer; its
//! module docs carry the cell geometry, the output layout, the manifests and the
//! reproducible `PhaseOrdered` decoration. This bin is its command line, and the
//! flags and output are unchanged.
//!
//! It never runs natural spawns. A pregenerated **survival** world uses the
//! server's own `/pregen` (`crates/server/src/command/pregen_cmds.rs`), which
//! walks chunks through the live `World`.

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use beichen_world::pregen::{export_bank, Args, DEFAULT_PREGEN_RADIUS_BLOCKS};

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn usage() -> &'static str {
    concat!(
        "beichen-pregen — pregenerate a Meetups arena bank with the Rust worldgen driver\n",
        "(W10 replacement for tools/arena_bank/arena_bank.py)\n",
        "\n",
        "usage: beichen-pregen --seed <s> --cells <n> --out <dir> [--datapack <dir>]\n",
        "                   [--threads N] [--pregen-radius <blocks>]\n",
        "\n",
        "  --seed <s>        world seed (WorldGenSettings.seed written to level.dat)\n",
        "  --cells <n>       number of bank cells; cell i is column i % 24, row i / 24,\n",
        "                    centers on the 200-block grid (arena_bank.py geometry)\n",
        "  --out <dir>       output world dir (removed first when it already exists);\n",
        "                    region files land at <dir>/dimensions/minecraft/overworld/region\n",
        "  --datapack <path> datapack terrain pack(s): a pack directory (has pack.mcmeta),\n",
        "                    a `.zip` datapack archive, or a directory of packs (e.g. run/datapacks).\n",
        "                    Repeatable; later packs win per id (datapack priority order)\n",
        "  --threads N       generator threads (default: every core)\n",
        "  --pregen-radius <blocks>  play-area half-extent per cell (default 96);\n",
        "                    the generation rect adds the 7-chunk view margin",
    )
}

fn parse_args(argv: &[String]) -> Result<Args> {
    let mut seed: Option<i64> = None;
    let mut cells: Option<usize> = None;
    let mut out: Option<PathBuf> = None;
    let mut datapack: Vec<PathBuf> = Vec::new();
    let mut threads: Option<usize> = None;
    let mut pregen_radius: Option<i32> = None;
    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--seed" => {
                i += 1;
                seed = Some(
                    argv.get(i)
                        .ok_or_else(|| anyhow!("--seed needs an i64"))?
                        .parse()
                        .map_err(|e| anyhow!("--seed: {e}"))?,
                );
            }
            "--cells" => {
                i += 1;
                let n: usize = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--cells needs a count"))?
                    .parse()
                    .map_err(|e| anyhow!("--cells: {e}"))?;
                if n == 0 {
                    bail!("--cells must be >= 1");
                }
                cells = Some(n);
            }
            "--out" => {
                i += 1;
                out = Some(PathBuf::from(
                    argv.get(i).ok_or_else(|| anyhow!("--out needs a directory"))?,
                ));
            }
            "--datapack" => {
                i += 1;
                datapack.push(PathBuf::from(
                    argv.get(i).ok_or_else(|| anyhow!("--datapack needs a directory"))?,
                ));
            }
            "--threads" => {
                i += 1;
                let n: usize = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--threads needs a count"))?
                    .parse()
                    .map_err(|e| anyhow!("--threads: {e}"))?;
                if n == 0 {
                    bail!("--threads must be >= 1");
                }
                threads = Some(n);
            }
            "--pregen-radius" => {
                i += 1;
                let n: i32 = argv
                    .get(i)
                    .ok_or_else(|| anyhow!("--pregen-radius needs a block count"))?
                    .parse()
                    .map_err(|e| anyhow!("--pregen-radius: {e}"))?;
                if n <= 0 {
                    bail!("--pregen-radius must be >= 1");
                }
                pregen_radius = Some(n);
            }
            "--help" | "-h" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}\n\n{}", usage()),
        }
        i += 1;
    }
    let (Some(seed), Some(cells), Some(out)) = (seed, cells, out) else {
        bail!("--seed, --cells and --out are required\n\n{}", usage());
    };
    if let Some(dp) = datapack.iter().find(|d| !d.exists()) {
        bail!("--datapack {}: no such directory", dp.display());
    }
    Ok(Args {
        seed,
        cells,
        out,
        datapack,
        // A batch pregenerator has no tick thread to leave headroom for:
        // default to every core (the server's own `gen_threads` default of
        // `cores / 2` exists to keep the tick loop responsive).
        threads: threads.unwrap_or_else(|| {
            std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
        }),
        pregen_radius: pregen_radius.unwrap_or(DEFAULT_PREGEN_RADIUS_BLOCKS),
    })
}

#[cfg(all(target_os = "linux", feature = "mimalloc"))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&argv).and_then(export_bank) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("beichen-pregen: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
