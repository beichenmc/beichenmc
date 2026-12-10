//! Standalone AOT compiler for BeichenMC WASM plugin components.
//!
//! Compiles `wasm32-wasip2` component `.wasm` files into Wasmtime `.cwasm`
//! artifacts using the exact same [`beichen_plugin_host::build_engine_config`]
//! used by the runtime-only production `beichenmc` server, and records each
//! artifact's SHA-256 digest in `<out-dir>/manifest.txt`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use beichen_plugin_host::wasmtime::Engine;
use beichen_plugin_host::{
    CompileOptLevel, EngineConfigOptions, MANIFEST_FILE, ManifestIndex, build_engine_config,
    record_manifest_artifacts_batch, verify_manifest_artifact_with_index, write_artifact,
};
use sha2::{Digest, Sha256};

const USAGE: &str = "\
Usage: beichen-plugin-compile --out-dir <dir> [options] <input.wasm>...

Precompile BeichenMC WASM components (.wasm) to verified .cwasm artifacts
plus <out-dir>/manifest.txt for Cranelift-free production servers.

Options:
  -o, --out-dir <dir>         Output directory for <stem>.cwasm and manifest.txt (required)
      --target <triple>       Target triple for AOT compilation (e.g. x86_64-unknown-linux-gnu)
      --target-cpu <cpu>      Cranelift target CPU preset (e.g. x86-64-v3, baseline, native)
      --opt-level <level>     Cranelift opt level: speed (default) or speed-and-size
      --strip-unwind          Strip native unwind info (Linux) and guest address maps
      --anticheat             Compile for beichenmc:anticheat@0.1.0 sentinel guests
      --fuel                  Enable engine-wide fuel metering instrumentation
  -h, --help                  Print this help message
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    out_dir: PathBuf,
    target: Option<String>,
    target_cpu: Option<String>,
    opt_level: CompileOptLevel,
    strip_unwind: bool,
    anticheat: bool,
    fuel: bool,
    inputs: Vec<PathBuf>,
}

fn parse_opt_level(val: &str) -> Result<CompileOptLevel> {
    match val {
        "speed" => Ok(CompileOptLevel::Speed),
        "speed-and-size" | "speed_and_size" => Ok(CompileOptLevel::SpeedAndSize),
        other => bail!("invalid --opt-level `{other}` (expected `speed` or `speed-and-size`)"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParseOutcome {
    Help,
    Run(CliArgs),
}

fn parse_args<I, S>(iter: I) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut args = iter.into_iter().map(Into::into);
    let mut out_dir: Option<PathBuf> = None;
    let mut target: Option<String> = None;
    let mut target_cpu: Option<String> = None;
    let mut opt_level = CompileOptLevel::Speed;
    let mut strip_unwind = false;
    let mut anticheat = false;
    let mut fuel = false;
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut positional_only = false;

    while let Some(arg) = args.next() {
        if positional_only {
            inputs.push(PathBuf::from(arg));
            continue;
        }
        match arg.as_str() {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "--" => positional_only = true,
            "-o" | "--out-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing value for {arg}"))?;
                if val.is_empty() {
                    bail!("--out-dir must not be empty");
                }
                out_dir = Some(PathBuf::from(val));
            }
            "--target" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing value for --target"))?;
                if val.is_empty() {
                    bail!("--target must not be empty");
                }
                target = Some(val);
            }
            "--target-cpu" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing value for --target-cpu"))?;
                if val.is_empty() {
                    bail!("--target-cpu must not be empty");
                }
                target_cpu = Some(val);
            }
            "--opt-level" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing value for --opt-level"))?;
                opt_level = parse_opt_level(&val)?;
            }
            "--strip-unwind" => strip_unwind = true,
            "--anticheat" => anticheat = true,
            "--fuel" => fuel = true,
            other => {
                if let Some(val) = other.strip_prefix("--out-dir=") {
                    if val.is_empty() {
                        bail!("--out-dir must not be empty");
                    }
                    out_dir = Some(PathBuf::from(val));
                } else if let Some(val) = other.strip_prefix("--target=") {
                    if val.is_empty() {
                        bail!("--target must not be empty");
                    }
                    target = Some(val.to_owned());
                } else if let Some(val) = other.strip_prefix("--target-cpu=") {
                    if val.is_empty() {
                        bail!("--target-cpu must not be empty");
                    }
                    target_cpu = Some(val.to_owned());
                } else if let Some(val) = other.strip_prefix("--opt-level=") {
                    opt_level = parse_opt_level(val)?;
                } else if other.starts_with('-') {
                    bail!("unknown option `{other}` (pass --help for usage)");
                } else {
                    inputs.push(PathBuf::from(other));
                }
            }
        }
    }

    if anticheat && fuel {
        bail!("--anticheat and --fuel cannot be combined (anticheat guests run unmetered)");
    }
    let Some(out_dir) = out_dir else {
        bail!("--out-dir <dir> is required (pass --help for usage)");
    };
    if inputs.is_empty() {
        bail!("at least one <input.wasm> file is required (pass --help for usage)");
    }

    Ok(ParseOutcome::Run(CliArgs {
        out_dir,
        target,
        target_cpu,
        opt_level,
        strip_unwind,
        anticheat,
        fuel,
        inputs,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CompiledArtifact {
    stem: String,
    output: PathBuf,
    sha256: String,
    wasm_bytes: usize,
    cwasm_bytes: usize,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn stem_of(path: &Path) -> Result<String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("input path '{}' has no valid UTF-8 file stem", path.display()))?;
    if stem.contains('/') || stem.contains('\\') || stem == "." || stem == ".." {
        bail!("invalid plugin stem `{stem}` from '{}'", path.display());
    }
    Ok(stem.to_owned())
}

fn compile_all(args: &CliArgs) -> Result<Vec<CompiledArtifact>> {
    let mut seen_stems = HashSet::new();
    let mut stems = Vec::with_capacity(args.inputs.len());
    for input in &args.inputs {
        let stem = stem_of(input)?;
        if !seen_stems.insert(stem.clone()) {
            bail!(
                "duplicate output stem `{stem}` in input list; each input must have a unique stem"
            );
        }
        stems.push(stem);
    }

    let mut opts = if args.anticheat {
        EngineConfigOptions::anticheat()
    } else {
        EngineConfigOptions {
            fuel: args.fuel,
            target: None,
            target_cpu: None,
            allow_perf_map: false,
            opt_level: args.opt_level,
            strip_unwind: args.strip_unwind,
        }
    };
    opts.target = args.target.as_deref();
    opts.target_cpu = args.target_cpu.as_deref();
    opts.opt_level = args.opt_level;
    opts.strip_unwind = args.strip_unwind;

    let cfg = build_engine_config(&opts)
        .map_err(anyhow::Error::from)
        .context("configure wasmtime AOT engine")?;
    let engine = Engine::new(&cfg)
        .map_err(anyhow::Error::from)
        .context("initialize wasmtime AOT engine")?;

    std::fs::create_dir_all(&args.out_dir)
        .with_context(|| format!("create output directory '{}'", args.out_dir.display()))?;

    let mut results = Vec::with_capacity(args.inputs.len());
    for (input, stem) in args.inputs.iter().zip(stems) {
        let wasm = std::fs::read(input)
            .with_context(|| format!("read input WASM '{}'", input.display()))?;
        let compiled = engine
            .precompile_component(&wasm)
            .map_err(anyhow::Error::from)
            .with_context(|| format!("precompile component '{}'", input.display()))?;

        let sha256 = sha256_hex(&compiled);
        let output = args.out_dir.join(format!("{stem}.cwasm"));
        write_artifact(&output, &compiled)
            .with_context(|| format!("write artifact '{}'", output.display()))?;

        results.push(CompiledArtifact {
            stem,
            output,
            sha256,
            wasm_bytes: wasm.len(),
            cwasm_bytes: compiled.len(),
        });
    }

    // Write `manifest.txt` ONCE atomically at the end of the batch.
    let manifest_entries: Vec<(&Path, &str)> = results
        .iter()
        .map(|a| (a.output.as_path(), a.sha256.as_str()))
        .collect();
    record_manifest_artifacts_batch(&args.out_dir, &manifest_entries).with_context(|| {
        format!(
            "update manifest '{}'",
            args.out_dir.join(MANIFEST_FILE).display()
        )
    })?;

    let manifest_index = ManifestIndex::load(&args.out_dir);
    for a in &results {
        verify_manifest_artifact_with_index(&args.out_dir, &a.output, &manifest_index)
            .with_context(|| format!("verify written artifact '{}'", a.output.display()))?;
    }

    Ok(results)
}

fn main() -> ExitCode {
    match parse_args(std::env::args().skip(1)) {
        Ok(ParseOutcome::Help) => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Ok(ParseOutcome::Run(args)) => match compile_all(&args) {
            Ok(artifacts) => {
                for a in &artifacts {
                    println!(
                        "{}  {}.cwasm ({} B -> {} B)",
                        &a.sha256[..16],
                        a.stem,
                        a.wasm_bytes,
                        a.cwasm_bytes
                    );
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("beichen-plugin-compile: {err:#}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("beichen-plugin-compile: {err:#}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use beichen_plugin_host::read_manifest;

    /// Minimal valid WebAssembly Component Model binary (magic + version 13 + layer 1).
    const EMPTY_COMPONENT: &[u8] = b"\0asm\x0d\x00\x01\x00";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "beichen-plugin-compile-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_standard_cli_flags() {
        let parsed = parse_args([
            "--out-dir",
            "dist/plugins",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--target-cpu",
            "x86-64-v3",
            "uhc.wasm",
            "luckperms.wasm",
        ])
        .unwrap();
        assert_eq!(
            parsed,
            ParseOutcome::Run(CliArgs {
                out_dir: PathBuf::from("dist/plugins"),
                target: Some("x86_64-unknown-linux-gnu".into()),
                target_cpu: Some("x86-64-v3".into()),
                opt_level: CompileOptLevel::Speed,
                strip_unwind: false,
                anticheat: false,
                fuel: false,
                inputs: vec![PathBuf::from("uhc.wasm"), PathBuf::from("luckperms.wasm")],
            })
        );
    }

    #[test]
    fn parses_equals_syntax_and_anticheat_flag() {
        let parsed = parse_args([
            "--out-dir=out",
            "--target-cpu=native",
            "--opt-level=speed-and-size",
            "--strip-unwind",
            "--anticheat",
            "--",
            "-weird.wasm",
        ])
        .unwrap();
        assert_eq!(
            parsed,
            ParseOutcome::Run(CliArgs {
                out_dir: PathBuf::from("out"),
                target: None,
                target_cpu: Some("native".into()),
                opt_level: CompileOptLevel::SpeedAndSize,
                strip_unwind: true,
                anticheat: true,
                fuel: false,
                inputs: vec![PathBuf::from("-weird.wasm")],
            })
        );
    }

    #[test]
    fn parses_help_short_circuit() {
        assert_eq!(parse_args(["--help"]).unwrap(), ParseOutcome::Help);
        assert_eq!(parse_args(["-h"]).unwrap(), ParseOutcome::Help);
    }

    #[test]
    fn rejects_invalid_cli_combinations() {
        assert!(parse_args(["uhc.wasm"]).is_err(), "missing --out-dir");
        assert!(parse_args(["--out-dir", "out"]).is_err(), "missing inputs");
        assert!(
            parse_args(["--out-dir", "out", "--bogus", "uhc.wasm"]).is_err(),
            "unknown flag"
        );
        assert!(
            parse_args(["--out-dir", "out", "--anticheat", "--fuel", "sentinel.wasm"]).is_err(),
            "anticheat + fuel conflict"
        );
    }

    #[test]
    fn compiles_component_and_writes_sha256_manifest() {
        let dir = temp_dir("manifest-format");
        let in_dir = dir.join("in");
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&in_dir).unwrap();

        let alpha = in_dir.join("alpha.wasm");
        let beta = in_dir.join("beta.wasm");
        std::fs::write(&alpha, EMPTY_COMPONENT).unwrap();
        std::fs::write(&beta, EMPTY_COMPONENT).unwrap();

        let args = CliArgs {
            out_dir: out_dir.clone(),
            target: None,
            target_cpu: Some("native".into()),
            opt_level: CompileOptLevel::Speed,
            strip_unwind: false,
            anticheat: false,
            fuel: false,
            inputs: vec![alpha, beta],
        };
        let compiled = compile_all(&args).expect("compile empty components");
        assert_eq!(compiled.len(), 2);

        let manifest_path = out_dir.join(MANIFEST_FILE);
        let text = std::fs::read_to_string(&manifest_path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "manifest must have 2 lines: {text:?}");

        for line in &lines {
            let (hash, file_name) = line
                .split_once("  ")
                .expect("manifest line uses '<sha256>  <filename>' format");
            assert_eq!(hash.len(), 64);
            assert!(hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            assert!(file_name.ends_with(".cwasm"));
            let actual = sha256_hex(&std::fs::read(out_dir.join(file_name)).unwrap());
            assert_eq!(actual, hash);
        }

        let map = read_manifest(&out_dir);
        assert_eq!(map.get("alpha.cwasm"), Some(&compiled[0].sha256));
        assert_eq!(map.get("beta.cwasm"), Some(&compiled[1].sha256));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_duplicate_stems_in_single_run() {
        let dir = temp_dir("dup-stem");
        let args = CliArgs {
            out_dir: dir.join("out"),
            target: None,
            target_cpu: None,
            opt_level: CompileOptLevel::Speed,
            strip_unwind: false,
            anticheat: false,
            fuel: false,
            inputs: vec![PathBuf::from("a/uhc.wasm"), PathBuf::from("b/uhc.wasm")],
        };
        let err = compile_all(&args).expect_err("duplicate stems must fail");
        assert!(format!("{err:#}").contains("duplicate output stem"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
