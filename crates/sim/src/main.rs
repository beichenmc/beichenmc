//! `beichen-sim` — Deterministic world & multi-plugin chaos simulator for BeichenMC.
//!
//! Runs an unpaced in-process `Server` with a virtual clock (+50 ms/tick), real
//! protocol-777 `FakeClient` bots, compiled `.wasm`/`.cwasm` plugin stacks, and
//! universal invariant oracles to catch vanilla and cross-plugin bugs in seconds.

mod engine;
mod oracles;
mod scenario;
mod stacks;
mod suites;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail};

use crate::engine::{SimConfig, SimReport, run_simulation, write_json_report};
use crate::stacks::{StackKind, detect_manifests_root, detect_wasm_dir};
use crate::suites::{SuiteConfig, SuiteKind, SuiteReport};

struct CliArgs {
    suite: SuiteKind,
    scenario_file: Option<PathBuf>,
    stacks: Vec<StackKind>,
    seed: u64,
    seeds: u32,
    ticks: u32,
    bots: usize,
    scale_bots: usize,
    scale_ticks: u32,
    profile: String,
    wasm_dir: Option<PathBuf>,
    manifests_root: Option<PathBuf>,
    json_report: Option<PathBuf>,
}

fn parse_u64(s: &str) -> Result<u64> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Ok(u64::from_str_radix(hex, 16)?)
    } else {
        Ok(s.parse::<u64>()?)
    }
}

fn parse_args() -> Result<CliArgs> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut suite = SuiteKind::Chaos;
    let mut scenario_file: Option<PathBuf> = None;
    let mut stack_name: Option<String> = None;
    let mut all_stacks = false;
    let mut custom_plugins: Option<String> = None;
    let mut seed: u64 = 0x5EED_0001;
    let mut seeds: u32 = 1;
    let mut ticks: u32 = 300;
    let mut bots: usize = 4;
    let mut scale_bots: usize = 50;
    let mut scale_ticks: u32 = 300;
    let mut profile = String::from("vanilla");
    let mut wasm_dir: Option<PathBuf> = None;
    let mut manifests_root: Option<PathBuf> = None;
    let mut json_report: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--suite" => {
                i += 1;
                suite = SuiteKind::parse(args.get(i).map(String::as_str).unwrap_or(""))?;
            }
            "--scenario-file" => {
                i += 1;
                scenario_file = Some(PathBuf::from(args.get(i).cloned().unwrap_or_default()));
            }
            "--stack" => {
                i += 1;
                stack_name = Some(args.get(i).cloned().unwrap_or_default());
            }
            "--all-stacks" => {
                all_stacks = true;
            }
            "--plugins" => {
                i += 1;
                custom_plugins = Some(args.get(i).cloned().unwrap_or_default());
            }
            "--seed" => {
                i += 1;
                seed = parse_u64(args.get(i).map(String::as_str).unwrap_or(""))?;
            }
            "--seeds" => {
                i += 1;
                seeds = args.get(i).map(String::as_str).unwrap_or("1").parse()?;
            }
            "--ticks" => {
                i += 1;
                ticks = args.get(i).map(String::as_str).unwrap_or("300").parse()?;
            }
            "--bots" => {
                i += 1;
                bots = args.get(i).map(String::as_str).unwrap_or("4").parse()?;
            }
            "--scale-bots" => {
                i += 1;
                scale_bots = args.get(i).map(String::as_str).unwrap_or("50").parse()?;
            }
            "--scale-ticks" => {
                i += 1;
                scale_ticks = args.get(i).map(String::as_str).unwrap_or("300").parse()?;
            }
            "--profile" => {
                i += 1;
                profile = args.get(i).cloned().unwrap_or_else(|| "vanilla".into());
            }
            "--wasm-dir" => {
                i += 1;
                wasm_dir = Some(PathBuf::from(args.get(i).cloned().unwrap_or_default()));
            }
            "--manifests-root" => {
                i += 1;
                manifests_root = Some(PathBuf::from(args.get(i).cloned().unwrap_or_default()));
            }
            "--json-report" => {
                i += 1;
                json_report = Some(PathBuf::from(args.get(i).cloned().unwrap_or_default()));
            }
            other => bail!("unknown argument '{other}' (use --help)"),
        }
        i += 1;
    }

    let stacks = if all_stacks {
        vec![
            StackKind::Vanilla,
            StackKind::Smp,
            StackKind::Hub,
            StackKind::Pvp,
            StackKind::All,
        ]
    } else {
        let name = stack_name.as_deref().unwrap_or("smp");
        vec![StackKind::parse(name, custom_plugins.as_deref())?]
    };

    Ok(CliArgs {
        suite,
        scenario_file,
        stacks,
        seed,
        seeds: seeds.max(1),
        ticks,
        bots,
        scale_bots,
        scale_ticks,
        profile,
        wasm_dir: wasm_dir.or_else(detect_wasm_dir),
        manifests_root: manifests_root.or_else(detect_manifests_root),
        json_report,
    })
}

fn print_help() {
    println!(
        "\
beichen-sim — Deterministic world & multi-plugin chaos simulator

USAGE:
  beichen-sim [OPTIONS]

OPTIONS:
  --suite <NAME>           Suite: chaos | reboot | border | fuzz | scale | all-suites (default: chaos)
  --scenario-file <FILE>   Run an external TOML scenario definition (plugins, steps, reboot, scale)
  --stack <NAME>           Stack preset for chaos mode: vanilla | smp | hub | pvp | all | custom (default: smp)
  --all-stacks             Run vanilla, smp, hub, pvp, and all stacks sequentially (chaos mode)
  --plugins <CSV>          Comma-separated plugin stems when --stack custom is used
  --seed <U64|0xHEX>       Base deterministic RNG seed (default: 0x5EED0001)
  --seeds <N>              Number of sequential seeds to run per stack (default: 1)
  --ticks <N>              Chaos ticks after directed probes (default: 300)
  --bots <N>               Simulated protocol-777 bots in chaos mode, 2..12 (default: 4)
  --scale-bots <N>         Simulated bots in scale suite (default: 50)
  --scale-ticks <N>        Measured ticks in scale suite (default: 300)
  --profile <NAME>         Server profile name (default: vanilla)
  --wasm-dir <DIR>         Directory containing compiled *.wasm / *.cwasm files
  --manifests-root <DIR>   Directory containing plugin-repos/beichen-* manifests
  --json-report <FILE>     Write full structured JSON results to FILE
  -h, --help               Show this help
"
    );
}

fn print_report(r: &SimReport) {
    let status = if r.passed { "PASS" } else { "FAIL" };
    println!(
        "\n[{status}] stack={} seed={} plugins={} (manifests={}) ticks={} wall={:.2}s ({:.0} tick/s, p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms) entities={}->{} actions={}",
        r.stack,
        r.seed_hex,
        r.plugins_loaded.len(),
        r.manifests_staged,
        r.timing.ticks_executed,
        r.timing.total_wall_ms / 1000.0,
        r.timing.ticks_per_sec,
        r.timing.p50_ms,
        r.timing.p95_ms,
        r.timing.p99_ms,
        r.timing.max_ms,
        r.entities_start,
        r.entities_end,
        r.actions_executed,
    );
    if !r.plugins_missing.is_empty() {
        println!("  missing wasm artifacts: {}", r.plugins_missing.join(", "));
    }
    if !r.plugin_health.is_empty() {
        let mut active = 0usize;
        let mut total_calls = 0u64;
        let mut total_traps = 0u64;
        for row in &r.plugin_health {
            if row.calls > 0 {
                active += 1;
            }
            total_calls += row.calls;
            total_traps += row.traps;
        }
        println!(
            "  plugins: {}/{} exercised, total_calls={}, total_traps={}",
            active,
            r.plugin_health.len(),
            total_calls,
            total_traps
        );
    }
    if !r.violations.is_empty() {
        println!("  VIOLATIONS ({}):", r.violations.len());
        for v in &r.violations {
            println!("    - [t={}] {}: {}", v.tick, v.oracle, v.detail);
        }
        println!("  Reproduce: beichen-sim --stack {} --seed {}", r.stack, r.seed_hex);
        println!("  Last actions:");
        for a in r.recent_actions.iter().rev().take(10).rev() {
            println!("    {a}");
        }
    }
}

fn print_suite_report(r: &SuiteReport) {
    let status = if r.passed { "PASS" } else { "FAIL" };
    println!(
        "\n[{status}] suite={} plugins={} ticks={} wall={:.2}s ({:.0} tick/s, p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms) checks_ok={} violations={}",
        r.suite,
        r.plugins_loaded.len(),
        r.timing.ticks_executed,
        r.timing.total_wall_ms / 1000.0,
        r.timing.ticks_per_sec,
        r.timing.p50_ms,
        r.timing.p95_ms,
        r.timing.p99_ms,
        r.timing.max_ms,
        r.checks_passed.len(),
        r.violations.len(),
    );
    if !r.plugins_missing.is_empty() {
        println!("  missing wasm artifacts: {}", r.plugins_missing.join(", "));
    }
    if !r.plugin_health.is_empty() {
        let active = r.plugin_health.iter().filter(|p| p.calls > 0).count();
        let total_calls: u64 = r.plugin_health.iter().map(|p| p.calls).sum();
        let total_traps: u64 = r.plugin_health.iter().map(|p| p.traps).sum();
        println!(
            "  plugins: {}/{} exercised, total_calls={}, total_traps={}",
            active,
            r.plugin_health.len(),
            total_calls,
            total_traps
        );
    }
    for n in &r.notes {
        println!("  note: {n}");
    }
    if !r.checks_passed.is_empty() {
        println!("  passed checks: {}", r.checks_passed.join(", "));
    }
    if !r.cpu_profile.is_empty() {
        println!("  top plugin CPU hotspots:");
        println!(
            "    {:<18} {:>7} {:>8} {:>9} {:>9} {:>9}  {:<28} {}",
            "plugin", "calls", "us/tick", "total_ms", "guest_ms", "host_ms", "top_entry", "top_import"
        );
        for row in r.cpu_profile.iter().take(12) {
            if row.calls == 0 && row.total_ms == 0.0 {
                continue;
            }
            println!(
                "    {:<18} {:>7} {:>8.1} {:>9.2} {:>9.2} {:>9.2}  {:<28} {}",
                row.name,
                row.calls,
                row.us_per_tick,
                row.total_ms,
                row.guest_cpu_ms,
                row.host_ms,
                row.top_entry,
                row.top_import,
            );
        }
    }
    if !r.violations.is_empty() {
        println!("  VIOLATIONS ({}):", r.violations.len());
        for v in &r.violations {
            println!("    - [t={}] {}: {}", v.tick, v.oracle, v.detail);
        }
    }
}

fn write_suite_json(path: &std::path::Path, reports: &[SuiteReport]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(reports)?;
    std::fs::write(path, json)?;
    Ok(())
}

fn main() -> ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();

    let cli = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };

    if let Some(ref scen_path) = cli.scenario_file {
        let scfg = SuiteConfig {
            seed: cli.seed,
            profile: cli.profile.clone(),
            wasm_dir: cli.wasm_dir.clone(),
            manifests_root: cli.manifests_root.clone(),
            scale_bots: cli.scale_bots,
            scale_ticks: cli.scale_ticks,
        };
        let mut any_failed = false;
        let reports = match scenario::run_scenario_file(scen_path, &scfg) {
            Ok(reps) => reps,
            Err(e) => {
                eprintln!("\n[ERROR] scenario={}: {e:#}", scen_path.display());
                return ExitCode::from(1);
            }
        };
        for rep in &reports {
            if !rep.passed {
                any_failed = true;
            }
            print_suite_report(rep);
        }
        if let Some(ref path) = cli.json_report {
            if let Err(e) = write_suite_json(path, &reports) {
                eprintln!("error writing json report: {e:#}");
                return ExitCode::from(2);
            }
        }
        let passed = reports.iter().filter(|r| r.passed).count();
        println!("\nSummary: {passed}/{} scenario runs passed.", reports.len());
        return if any_failed {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
    }

    if cli.suite != SuiteKind::Chaos {
        let scfg = SuiteConfig {
            seed: cli.seed,
            profile: cli.profile.clone(),
            wasm_dir: cli.wasm_dir.clone(),
            manifests_root: cli.manifests_root.clone(),
            scale_bots: cli.scale_bots,
            scale_ticks: cli.scale_ticks,
        };
        let mut results: Vec<SuiteReport> = Vec::new();
        let mut any_failed = false;

        let mut push_result = |name: &str, res: Result<SuiteReport>| match res {
            Ok(rep) => {
                if !rep.passed {
                    any_failed = true;
                }
                print_suite_report(&rep);
                results.push(rep);
            }
            Err(e) => {
                any_failed = true;
                eprintln!("\n[ERROR] suite={name}: {e:#}");
            }
        };

        match cli.suite {
            SuiteKind::Reboot => push_result("reboot", suites::reboot::run_reboot_suite(&scfg)),
            SuiteKind::Border => push_result("border", suites::border::run_border_suite(&scfg)),
            SuiteKind::Fuzz => push_result("fuzz", suites::fuzz::run_fuzz_suite(&scfg)),
            SuiteKind::Scale => {
                push_result("scale:smp", suites::scale::run_scale_suite(&scfg, StackKind::Smp));
                push_result("scale:all", suites::scale::run_scale_suite(&scfg, StackKind::All));
            }
            SuiteKind::AllSuites => {
                push_result("reboot", suites::reboot::run_reboot_suite(&scfg));
                push_result("border", suites::border::run_border_suite(&scfg));
                push_result("fuzz", suites::fuzz::run_fuzz_suite(&scfg));
                push_result("scale:smp", suites::scale::run_scale_suite(&scfg, StackKind::Smp));
                push_result("scale:all", suites::scale::run_scale_suite(&scfg, StackKind::All));
            }
            SuiteKind::Chaos => unreachable!(),
        }

        if let Some(ref path) = cli.json_report {
            if let Err(e) = write_suite_json(path, &results) {
                eprintln!("error writing json report: {e:#}");
                return ExitCode::from(2);
            }
        }

        let passed = results.iter().filter(|r| r.passed).count();
        println!("\nSummary: {passed}/{} bug-hunting suites passed.", results.len());
        return if any_failed {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
    }

    let mut reports: Vec<SimReport> = Vec::new();
    let mut any_failed = false;

    for stack in &cli.stacks {
        for offset in 0..cli.seeds {
            let seed = cli.seed.wrapping_add(offset as u64);
            let cfg = SimConfig {
                stack: stack.clone(),
                seed,
                ticks: cli.ticks,
                bots: cli.bots,
                profile: cli.profile.clone(),
                wasm_dir: cli.wasm_dir.clone(),
                manifests_root: cli.manifests_root.clone(),
            };
            match run_simulation(&cfg) {
                Ok(report) => {
                    if !report.passed {
                        any_failed = true;
                    }
                    print_report(&report);
                    reports.push(report);
                }
                Err(e) => {
                    any_failed = true;
                    eprintln!("\n[ERROR] stack={} seed=0x{:016X}: {e:#}", stack.label(), seed);
                }
            }
        }
    }

    if let Some(ref path) = cli.json_report {
        if let Err(e) = write_json_report(path, &reports) {
            eprintln!("error writing json report: {e:#}");
            return ExitCode::from(2);
        }
    }

    let passed = reports.iter().filter(|r| r.passed).count();
    println!("\nSummary: {passed}/{} simulation runs passed.", reports.len());
    if any_failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
