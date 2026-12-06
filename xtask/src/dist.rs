//! `cargo xtask dist` — production `dist` build with runtime-only WASM,
//! `beichen-plugin-compile`, and detached `.debug` symbol sidecars (Stage 4 Step 4.2).
//!
//! Builds:
//! 1. `beichenmc` (`-p beichen-server --bin beichenmc --profile dist
//!    --no-default-features --features <features>`, defaulting to
//!    `wasm-plugins,tls,mimalloc` on Linux and `wasm-plugins,tls` elsewhere).
//! 2. `beichen-plugin-compile` (`--release`, unless `--skip-plugin-compile`).
//! 3. Stages the artifacts into `--out-dir` (default `<target>/dist-bundle`) and,
//!    when `objcopy` and `strip` are available on `PATH`, detaches DWARF into a
//!    sibling `<bin>.debug` sidecar via:
//!      - `objcopy --only-keep-debug <bin> <bin>.debug`
//!      - `strip --strip-debug <bin>`
//!      - `objcopy --add-gnu-debuglink=<bin>.debug <bin>`
//!    so the shipped binary stays slim while `.symtab` and `beichen-profiler` /
//!    `addr2line` / `perf` retain full symbolization.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{Ctx, Res, sys};

const DEFAULT_LINUX_FEATURES: &str = "wasm-plugins,tls,mimalloc";
const DEFAULT_NON_LINUX_FEATURES: &str = "wasm-plugins,tls";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistOpts {
    pub profile: String,
    pub features: Option<String>,
    pub out_dir: Option<PathBuf>,
    pub target: Option<String>,
    pub jobs: Option<u32>,
    pub no_strip: bool,
    pub skip_plugin_compile: bool,
}

impl Default for DistOpts {
    fn default() -> Self {
        Self {
            profile: "dist".to_string(),
            features: None,
            out_dir: None,
            target: None,
            jobs: None,
            no_strip: false,
            skip_plugin_compile: false,
        }
    }
}

fn usage_text() -> &'static str {
    concat!(
        "Usage: cargo xtask dist [OPTIONS]\n",
        "\n",
        "Options:\n",
        "  --features <csv>         Override beichen-server features (default on Linux:\n",
        "                           wasm-plugins,tls,mimalloc; non-Linux: wasm-plugins,tls)\n",
        "  --profile <name>         Cargo profile for beichenmc (default: dist)\n",
        "  --out-dir <dir>          Staging directory for built binaries & .debug sidecar\n",
        "                           (default: <target-dir>/dist-bundle)\n",
        "  --target <triple>        Pass --target <triple> to cargo\n",
        "  -j, --jobs <N>           Pass -j <N> to cargo\n",
        "  --no-strip               Skip objcopy/strip .debug detachment\n",
        "  --skip-plugin-compile    Skip building beichen-plugin-compile\n",
        "  -h, --help               Show this help\n",
    )
}

impl DistOpts {
    /// Parse CLI arguments. Returns `Ok(None)` when `--help` was requested.
    pub fn parse(args: &[String]) -> Res<Option<Self>> {
        let mut opts = Self::default();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(None),
                "--features" => {
                    let v = it.next().ok_or("--features needs a comma-separated list")?;
                    opts.features = Some(v.clone());
                }
                "--profile" => {
                    let v = it.next().ok_or("--profile needs a profile name")?;
                    if v.is_empty() || v.starts_with('-') {
                        return Err(format!("invalid --profile value '{v}'"));
                    }
                    opts.profile = v.clone();
                }
                "--out-dir" => {
                    let v = it.next().ok_or("--out-dir needs a directory path")?;
                    opts.out_dir = Some(PathBuf::from(v));
                }
                "--target" => {
                    let v = it.next().ok_or("--target needs a target triple")?;
                    if v.is_empty() || v.starts_with('-') {
                        return Err(format!("invalid --target value '{v}'"));
                    }
                    opts.target = Some(v.clone());
                }
                "-j" | "--jobs" => {
                    let v = it.next().ok_or("--jobs needs a positive integer")?;
                    let n: u32 = v
                        .parse()
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or_else(|| format!("--jobs must be a positive integer, got '{v}'"))?;
                    opts.jobs = Some(n);
                }
                "--no-strip" => opts.no_strip = true,
                "--skip-plugin-compile" => opts.skip_plugin_compile = true,
                other => return Err(format!("unknown dist argument '{other}' (try --help)")),
            }
        }
        Ok(Some(opts))
    }
}

/// Default `beichen-server` features for `dist` builds on `target_os`.
/// Linux includes `mimalloc`; non-Linux omits it to preserve the Windows GNU `no cc` invariant.
pub fn default_features_for(target_os: &str) -> &'static str {
    if target_os == "linux" {
        DEFAULT_LINUX_FEATURES
    } else {
        DEFAULT_NON_LINUX_FEATURES
    }
}

/// Effective target OS for feature selection (respects `--target` cross triples).
fn effective_target_os<'a>(target_triple: Option<&'a str>, host_os: &'a str) -> &'a str {
    match target_triple {
        Some(t) if t.contains("linux") => "linux",
        Some(t) if t.contains("windows") => "windows",
        Some(t) if t.contains("darwin") || t.contains("apple") => "macos",
        _ => host_os,
    }
}

/// Cargo's output subdirectory under `<target-dir>` for `profile`.
pub fn profile_output_dir(profile: &str) -> &str {
    match profile {
        "dev" => "debug",
        other => other,
    }
}

/// Executable filename suffix for the build target.
pub fn exe_suffix_for(target_triple: Option<&str>, host_os: &str) -> &'static str {
    match target_triple {
        Some(t) if t.contains("windows") => ".exe",
        Some(_) => "",
        None if host_os == "windows" => ".exe",
        None => "",
    }
}

/// Expected built binary path inside Cargo's target directory.
pub fn target_binary_path(
    target_dir: &Path,
    target_triple: Option<&str>,
    profile: &str,
    bin_name: &str,
    exe_suffix: &str,
) -> PathBuf {
    let mut p = target_dir.to_path_buf();
    if let Some(triple) = target_triple {
        p.push(triple);
    }
    p.push(profile_output_dir(profile));
    p.push(format!("{bin_name}{exe_suffix}"));
    p
}

/// Detached `.debug` sidecar path for `bin_path` (`<bin>.debug`).
pub fn debug_sidecar_path(bin_path: &Path) -> PathBuf {
    let mut os: OsString = bin_path.as_os_str().to_os_string();
    os.push(".debug");
    PathBuf::from(os)
}

/// Build the `cargo` argv for compiling `beichenmc`.
pub fn server_build_args(opts: &DistOpts, host_os: &str) -> Vec<String> {
    let target_os = effective_target_os(opts.target.as_deref(), host_os);
    let features = opts
        .features
        .as_deref()
        .unwrap_or_else(|| default_features_for(target_os));
    let mut args = vec![
        "build".to_string(),
        "-p".to_string(),
        "beichen-server".to_string(),
        "--bin".to_string(),
        "beichenmc".to_string(),
        "--profile".to_string(),
        opts.profile.clone(),
        "--no-default-features".to_string(),
    ];
    if !features.trim().is_empty() {
        args.push("--features".to_string());
        args.push(features.to_string());
    }
    if let Some(triple) = &opts.target {
        args.push("--target".to_string());
        args.push(triple.clone());
    }
    if let Some(jobs) = opts.jobs {
        args.push("-j".to_string());
        args.push(jobs.to_string());
    }
    args
}

/// Build the `cargo` argv for compiling the standalone `beichen-plugin-compile` CLI.
pub fn plugin_compile_build_args(opts: &DistOpts) -> Vec<String> {
    let mut args = vec![
        "build".to_string(),
        "-p".to_string(),
        "beichen-plugin-compile".to_string(),
        "--bin".to_string(),
        "beichen-plugin-compile".to_string(),
        "--release".to_string(),
    ];
    if let Some(triple) = &opts.target {
        args.push("--target".to_string());
        args.push(triple.clone());
    }
    if let Some(jobs) = opts.jobs {
        args.push("-j".to_string());
        args.push(jobs.to_string());
    }
    args
}

/// The three binutils commands that detach DWARF into a sibling `.debug` file,
/// keep `.symtab` in the shipped binary, and link them via `.gnu_debuglink`.
/// Intended to run with `cwd == out_dir` so `--add-gnu-debuglink` embeds only
/// the bare basename.
pub fn detach_commands(bin_name: &str, debug_name: &str) -> Vec<(&'static str, Vec<String>)> {
    vec![
        (
            "objcopy",
            vec![
                "--only-keep-debug".to_string(),
                bin_name.to_string(),
                debug_name.to_string(),
            ],
        ),
        (
            "strip",
            vec!["--strip-debug".to_string(), bin_name.to_string()],
        ),
        (
            "objcopy",
            vec![
                format!("--add-gnu-debuglink={debug_name}"),
                bin_name.to_string(),
            ],
        ),
    ]
}

/// Human-readable byte size (`42.50 MiB (44,564,480 B)`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB ({bytes} B)", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB ({bytes} B)", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KiB ({bytes} B)", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn tool_available(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn resolve_target_dir(root: &Path) -> PathBuf {
    match std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p.is_absolute() { p } else { root.join(p) }
        }
        None => root.join("target"),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SizeSummary {
    pub bin_path: PathBuf,
    pub unstripped_bytes: u64,
    pub final_bytes: u64,
    pub debug_path: Option<PathBuf>,
    pub debug_bytes: Option<u64>,
    pub plugin_compile_path: Option<PathBuf>,
    pub plugin_compile_bytes: Option<u64>,
}

pub fn format_size_summary(s: &SizeSummary) -> String {
    let mut out = String::new();
    out.push_str("dist: artifact summary\n");
    if let (Some(debug_path), Some(debug_bytes)) = (&s.debug_path, s.debug_bytes) {
        let saved = s.unstripped_bytes.saturating_sub(s.final_bytes);
        let pct = if s.unstripped_bytes > 0 {
            (saved as f64 / s.unstripped_bytes as f64) * 100.0
        } else {
            0.0
        };
        out.push_str(&format!(
            "  beichenmc (unstripped) : {}\n",
            format_bytes(s.unstripped_bytes)
        ));
        out.push_str(&format!(
            "  beichenmc (stripped)   : {} (-{:.1}%) -> {}\n",
            format_bytes(s.final_bytes),
            pct,
            s.bin_path.display()
        ));
        out.push_str(&format!(
            "  debug sidecar          : {} -> {}\n",
            format_bytes(debug_bytes),
            debug_path.display()
        ));
    } else {
        out.push_str(&format!(
            "  beichenmc              : {} -> {}\n",
            format_bytes(s.final_bytes),
            s.bin_path.display()
        ));
    }
    if let (Some(pc_path), Some(pc_bytes)) = (&s.plugin_compile_path, s.plugin_compile_bytes) {
        out.push_str(&format!(
            "  beichen-plugin-compile : {} -> {}\n",
            format_bytes(pc_bytes),
            pc_path.display()
        ));
    }
    out
}

pub fn dist(args: &[String]) -> Res<i32> {
    let Some(opts) = DistOpts::parse(args)? else {
        print!("{}", usage_text());
        return Ok(0);
    };
    let root = Ctx::new()?.root;
    let target_dir = resolve_target_dir(&root);
    let out_dir = opts
        .out_dir
        .clone()
        .unwrap_or_else(|| target_dir.join("dist-bundle"));
    let host_os = std::env::consts::OS;
    let exe_suffix = exe_suffix_for(opts.target.as_deref(), host_os);

    // 1. Build `beichenmc` with `--profile dist --no-default-features --features ...`.
    let srv_args = server_build_args(&opts, host_os);
    println!("dist: cargo {}", srv_args.join(" "));
    let code = sys::run_in("cargo", &srv_args, &root)?;
    if code != 0 {
        return Err(format!("beichenmc dist build failed (exit {code})"));
    }

    let built_bin = target_binary_path(
        &target_dir,
        opts.target.as_deref(),
        &opts.profile,
        "beichenmc",
        exe_suffix,
    );
    if !built_bin.is_file() {
        return Err(format!("expected built binary at {}", built_bin.display()));
    }

    // 2. Build `beichen-plugin-compile` unless explicitly skipped.
    let built_plugin_compile = if opts.skip_plugin_compile {
        None
    } else {
        let manifest = root.join("crates/plugin-compile/Cargo.toml");
        if !manifest.is_file() {
            return Err(format!(
                "{} not found (pass --skip-plugin-compile to build only beichenmc)",
                manifest.display()
            ));
        }
        let pc_args = plugin_compile_build_args(&opts);
        println!("dist: cargo {}", pc_args.join(" "));
        let code = sys::run_in("cargo", &pc_args, &root)?;
        if code != 0 {
            return Err(format!("beichen-plugin-compile build failed (exit {code})"));
        }
        let pc_bin = target_binary_path(
            &target_dir,
            opts.target.as_deref(),
            "release",
            "beichen-plugin-compile",
            exe_suffix,
        );
        if !pc_bin.is_file() {
            return Err(format!(
                "expected built plugin compiler at {}",
                pc_bin.display()
            ));
        }
        Some(pc_bin)
    };

    // 3. Stage binaries into `out_dir` so `target/` stays pristine across re-runs.
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("mkdir {}: {e}", out_dir.display()))?;
    let bin_filename = format!("beichenmc{exe_suffix}");
    let staged_bin = out_dir.join(&bin_filename);
    fs::copy(&built_bin, &staged_bin).map_err(|e| {
        format!(
            "copy {} -> {}: {e}",
            built_bin.display(),
            staged_bin.display()
        )
    })?;
    let unstripped_bytes = fs::metadata(&staged_bin)
        .map_err(|e| format!("stat {}: {e}", staged_bin.display()))?
        .len();

    let (staged_pc, pc_bytes) = if let Some(pc_src) = built_plugin_compile {
        let pc_dst = out_dir.join(format!("beichen-plugin-compile{exe_suffix}"));
        fs::copy(&pc_src, &pc_dst).map_err(|e| {
            format!("copy {} -> {}: {e}", pc_src.display(), pc_dst.display())
        })?;
        let bytes = fs::metadata(&pc_dst)
            .map_err(|e| format!("stat {}: {e}", pc_dst.display()))?
            .len();
        (Some(pc_dst), Some(bytes))
    } else {
        (None, None)
    };

    // 4. Detach debug symbols into `<bin>.debug` when `objcopy` and `strip` are available.
    let (debug_path, debug_bytes) = if opts.no_strip {
        println!("dist: skipping debug symbol detachment (--no-strip)");
        (None, None)
    } else if tool_available("objcopy") && tool_available("strip") {
        let sidecar = debug_sidecar_path(&staged_bin);
        let debug_filename = sidecar
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("non-UTF-8 debug sidecar filename")?
            .to_string();
        if sidecar.exists() {
            let _ = fs::remove_file(&sidecar);
        }
        for (prog, cmd_args) in detach_commands(&bin_filename, &debug_filename) {
            println!("dist: {prog} {}", cmd_args.join(" "));
            let code = sys::run_in(prog, &cmd_args, &out_dir)?;
            if code != 0 {
                return Err(format!("{prog} {} failed (exit {code})", cmd_args.join(" ")));
            }
        }
        let d_bytes = fs::metadata(&sidecar)
            .map_err(|e| format!("stat {}: {e}", sidecar.display()))?
            .len();
        (Some(sidecar), Some(d_bytes))
    } else {
        println!(
            "dist: objcopy/strip not found on PATH; leaving debug info embedded in {}",
            staged_bin.display()
        );
        (None, None)
    };

    let final_bytes = fs::metadata(&staged_bin)
        .map_err(|e| format!("stat {}: {e}", staged_bin.display()))?
        .len();

    let summary = SizeSummary {
        bin_path: staged_bin,
        unstripped_bytes,
        final_bytes,
        debug_path,
        debug_bytes,
        plugin_compile_path: staged_pc,
        plugin_compile_bytes: pc_bytes,
    };
    print!("{}", format_size_summary(&summary));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn parse_defaults_and_flags() {
        let def = DistOpts::parse(&[]).unwrap().expect("some opts");
        assert_eq!(def, DistOpts::default());

        assert_eq!(DistOpts::parse(&s(&["--help"])).unwrap(), None);
        assert_eq!(DistOpts::parse(&s(&["-h"])).unwrap(), None);

        let parsed = DistOpts::parse(&s(&[
            "--features",
            "wasm-plugins,tls",
            "--profile",
            "release",
            "--out-dir",
            "/tmp/out",
            "--target",
            "x86_64-unknown-linux-gnu",
            "-j",
            "4",
            "--no-strip",
            "--skip-plugin-compile",
        ]))
        .unwrap()
        .expect("some opts");
        assert_eq!(parsed.features.as_deref(), Some("wasm-plugins,tls"));
        assert_eq!(parsed.profile, "release");
        assert_eq!(parsed.out_dir, Some(PathBuf::from("/tmp/out")));
        assert_eq!(parsed.target.as_deref(), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(parsed.jobs, Some(4));
        assert!(parsed.no_strip);
        assert!(parsed.skip_plugin_compile);
    }

    #[test]
    fn parse_rejects_bad_arguments() {
        assert!(DistOpts::parse(&s(&["--unknown"])).is_err());
        assert!(DistOpts::parse(&s(&["--features"])).is_err());
        assert!(DistOpts::parse(&s(&["--jobs", "0"])).is_err());
        assert!(DistOpts::parse(&s(&["--jobs", "abc"])).is_err());
        assert!(DistOpts::parse(&s(&["--profile", "--no-strip"])).is_err());
    }

    #[test]
    fn server_build_args_select_platform_features_and_overrides() {
        let def = DistOpts::default();
        let linux_args = server_build_args(&def, "linux");
        assert_eq!(
            linux_args,
            s(&[
                "build",
                "-p",
                "beichen-server",
                "--bin",
                "beichenmc",
                "--profile",
                "dist",
                "--no-default-features",
                "--features",
                "wasm-plugins,tls,mimalloc",
            ])
        );

        let win_args = server_build_args(&def, "windows");
        assert_eq!(
            win_args,
            s(&[
                "build",
                "-p",
                "beichen-server",
                "--bin",
                "beichenmc",
                "--profile",
                "dist",
                "--no-default-features",
                "--features",
                "wasm-plugins,tls",
            ])
        );

        // Explicit --features override and cross target triple.
        let custom = DistOpts {
            features: Some("wasm-plugins".into()),
            target: Some("x86_64-unknown-linux-gnu".into()),
            jobs: Some(2),
            ..DistOpts::default()
        };
        let custom_args = server_build_args(&custom, "windows");
        assert!(custom_args.contains(&"wasm-plugins".to_string()));
        assert!(custom_args.windows(2).any(|w| w == ["--target", "x86_64-unknown-linux-gnu"]));
        assert!(custom_args.windows(2).any(|w| w == ["-j", "2"]));

        // Cross-targeting Linux from Windows without --features picks Linux default features.
        let cross_linux = DistOpts {
            target: Some("x86_64-unknown-linux-gnu".into()),
            ..DistOpts::default()
        };
        let cross_args = server_build_args(&cross_linux, "windows");
        assert!(
            cross_args
                .windows(2)
                .any(|w| w == ["--features", "wasm-plugins,tls,mimalloc"])
        );
    }

    #[test]
    fn plugin_compile_args_and_artifact_paths() {
        let opts = DistOpts {
            jobs: Some(2),
            target: Some("x86_64-unknown-linux-gnu".into()),
            ..DistOpts::default()
        };
        assert_eq!(
            plugin_compile_build_args(&opts),
            s(&[
                "build",
                "-p",
                "beichen-plugin-compile",
                "--bin",
                "beichen-plugin-compile",
                "--release",
                "--target",
                "x86_64-unknown-linux-gnu",
                "-j",
                "2",
            ])
        );

        let root_target = Path::new("target");
        assert_eq!(
            target_binary_path(root_target, None, "dist", "beichenmc", ""),
            PathBuf::from("target").join("dist").join("beichenmc")
        );
        assert_eq!(
            target_binary_path(root_target, None, "dev", "beichenmc", ".exe"),
            PathBuf::from("target").join("debug").join("beichenmc.exe")
        );
        assert_eq!(
            target_binary_path(
                root_target,
                Some("x86_64-unknown-linux-gnu"),
                "dist",
                "beichenmc",
                ""
            ),
            PathBuf::from("target")
                .join("x86_64-unknown-linux-gnu")
                .join("dist")
                .join("beichenmc")
        );

        assert_eq!(
            debug_sidecar_path(Path::new("/opt/dist/beichenmc")),
            PathBuf::from("/opt/dist/beichenmc.debug")
        );
        assert_eq!(
            debug_sidecar_path(Path::new("/opt/dist/beichenmc.exe")),
            PathBuf::from("/opt/dist/beichenmc.exe.debug")
        );
        assert_eq!(exe_suffix_for(Some("x86_64-unknown-linux-gnu"), "windows"), "");
        assert_eq!(exe_suffix_for(Some("x86_64-pc-windows-gnu"), "linux"), ".exe");
        assert_eq!(exe_suffix_for(None, "windows"), ".exe");
        assert_eq!(exe_suffix_for(None, "linux"), "");
    }

    #[test]
    fn detach_commands_and_size_summary_formatting() {
        let cmds = detach_commands("beichenmc", "beichenmc.debug");
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0], ("objcopy", s(&["--only-keep-debug", "beichenmc", "beichenmc.debug"])));
        assert_eq!(cmds[1], ("strip", s(&["--strip-debug", "beichenmc"])));
        assert_eq!(
            cmds[2],
            ("objcopy", s(&["--add-gnu-debuglink=beichenmc.debug", "beichenmc"]))
        );

        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.00 KiB (2048 B)");
        assert_eq!(format_bytes(50 * 1024 * 1024), "50.00 MiB (52428800 B)");

        let summary = SizeSummary {
            bin_path: PathBuf::from("dist/beichenmc"),
            unstripped_bytes: 100 * 1024 * 1024,
            final_bytes: 45 * 1024 * 1024,
            debug_path: Some(PathBuf::from("dist/beichenmc.debug")),
            debug_bytes: Some(55 * 1024 * 1024),
            plugin_compile_path: Some(PathBuf::from("dist/beichen-plugin-compile")),
            plugin_compile_bytes: Some(18 * 1024 * 1024),
        };
        let rendered = format_size_summary(&summary);
        assert!(rendered.contains("100.00 MiB"), "rendered:\n{rendered}");
        assert!(rendered.contains("45.00 MiB"), "rendered:\n{rendered}");
        assert!(rendered.contains("-55.0%"), "rendered:\n{rendered}");
        assert!(rendered.contains("55.00 MiB"), "rendered:\n{rendered}");
        assert!(rendered.contains("beichen-plugin-compile"), "rendered:\n{rendered}");
    }
}
