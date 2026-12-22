//! Plugin stack definitions and manifest-aware staging for `beichen-sim`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Canonical server plugin combinations designed to stress cross-plugin interactions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackKind {
    /// Zero plugins — pure vanilla world chaos baseline.
    Vanilla,
    /// Full Survival/SMP stack stressing protection, chat, GUI, PvP, graves, economy, and logging.
    Smp,
    /// Hub/Lobby stack stressing regions, worlds, display holograms, NPCs, TAB, menus, sit, cmdhide.
    Hub,
    /// PvP/Staff stack stressing combattag, teams, graves, regions, basics, vanish, inventorywatch/rollback.
    Pvp,
    /// Stress-test all discovered standalone MIT plugins loaded together at once.
    All,
    /// Explicit caller-provided list of plugin stems.
    Custom(Vec<String>),
}

impl StackKind {
    pub fn parse(name: &str, custom_csv: Option<&str>) -> Result<Self> {
        match name.to_ascii_lowercase().as_str() {
            "vanilla" => Ok(Self::Vanilla),
            "smp" => Ok(Self::Smp),
            "hub" => Ok(Self::Hub),
            "pvp" => Ok(Self::Pvp),
            "all" => Ok(Self::All),
            "custom" => {
                let csv = custom_csv.unwrap_or("").trim();
                if csv.is_empty() {
                    bail!("--stack custom requires --plugins <comma-separated-stems>");
                }
                let list = csv
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>();
                Ok(Self::Custom(list))
            }
            other => bail!("unknown stack '{other}' (expected: vanilla, smp, hub, pvp, all, custom)"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Vanilla => "vanilla".into(),
            Self::Smp => "smp".into(),
            Self::Hub => "hub".into(),
            Self::Pvp => "pvp".into(),
            Self::All => "all".into(),
            Self::Custom(list) => format!("custom({})", list.join(",")),
        }
    }

    /// Plugin stems (matching `<stem>.wasm`) belonging to this stack.
    pub fn plugins(&self) -> Vec<String> {
        let slice: &[&str] = match self {
            Self::Vanilla => &[],
            Self::Smp => &[
                "basics",
                "regions",
                "claims",
                "graves",
                "combattag",
                "teams",
                "tab",
                "menus",
                "chat",
                "chatcolor",
                "blocklog",
                "vanish",
            ],
            Self::Hub => &[
                "regions",
                "worlds",
                "holograms",
                "npcs",
                "tab",
                "menus",
                "sit",
                "cmdhide",
                "customcmd",
            ],
            Self::Pvp => &[
                "basics",
                "regions",
                "combattag",
                "teams",
                "graves",
                "inventorywatch",
                "inventoryrollback",
                "vanish",
            ],
            Self::All => &[
                "anvilcolors",
                "basics",
                "blocklog",
                "builder",
                "chat",
                "chatcolor",
                "claims",
                "cmdhide",
                "combattag",
                "customcmd",
                "discordbridge",
                "feather_bridge",
                "graves",
                "holograms",
                "inventoryrollback",
                "inventorywatch",
                "menus",
                "npcs",
                "perms",
                "regions",
                "sit",
                "startcommands",
                "tab",
                "teams",
                "vanish",
                "voice",
                "worlds",
            ],
            Self::Custom(list) => return list.clone(),
        };
        slice.iter().map(|s| (*s).to_string()).collect()
    }
}

/// Maps a compiled `.wasm` stem to its repository directory name under `plugin-repos/`.
fn repo_dir_for_stem(stem: &str) -> String {
    match stem {
        "feather_bridge" => "beichen-feather-bridge".into(),
        other => format!("beichen-{other}"),
    }
}

/// Locate a plugin's `plugin.toml` manifest inside `manifests_root` (if present).
fn find_manifest(manifests_root: &Path, stem: &str) -> Option<PathBuf> {
    let repo = manifests_root.join(repo_dir_for_stem(stem));
    let sub_stem = stem.replace('_', "-");
    let candidates = [
        repo.join("plugin.toml"),
        repo.join(stem).join("plugin.toml"),
        repo.join(&sub_stem).join("plugin.toml"),
        manifests_root.join(format!("{stem}.toml")),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

/// A staged temporary `plugins/` directory holding `.wasm`/`.cwasm` + `*.toml` manifests.
pub struct StagedPlugins {
    dir: PathBuf,
    pub loaded: Vec<String>,
    pub missing: Vec<String>,
    pub manifest_count: usize,
}

impl StagedPlugins {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn has(&self, stem: &str) -> bool {
        self.loaded.iter().any(|s| s == stem)
    }
}

impl Drop for StagedPlugins {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Stage the requested plugin stems from `wasm_dir` (preferring `.cwasm` if present)
/// plus matching `<stem>.toml` manifests from `manifests_root` into a fresh temp directory.
pub fn stage_stack(
    stems: &[String],
    wasm_dir: &Path,
    manifests_root: Option<&Path>,
    run_tag: &str,
) -> Result<StagedPlugins> {
    stage_stack_with_overrides(stems, wasm_dir, manifests_root, &BTreeMap::new(), run_tag)
}

/// Like [`stage_stack`], with explicit per-stem manifest file overrides (for external
/// scenario definitions referencing plugins stored outside the standard layout).
pub fn stage_stack_with_overrides(
    stems: &[String],
    wasm_dir: &Path,
    manifests_root: Option<&Path>,
    manifest_overrides: &BTreeMap<String, PathBuf>,
    run_tag: &str,
) -> Result<StagedPlugins> {
    let dir = std::env::temp_dir().join(format!(
        "beichen-sim-plugins-{}-{run_tag}",
        std::process::id()
    ));
    if dir.exists() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create temp plugins dir {}", dir.display()))?;

    let mut loaded = Vec::new();
    let mut missing = Vec::new();
    let mut manifest_count = 0usize;

    // Deduplicate while preserving deterministic order.
    let mut seen = BTreeMap::new();
    for stem in stems {
        if seen.insert(stem.clone(), ()).is_some() {
            continue;
        }
        let cwasm = wasm_dir.join(format!("{stem}.cwasm"));
        let wasm = wasm_dir.join(format!("{stem}.wasm"));
        let artifact = if cwasm.is_file() {
            Some((cwasm, "cwasm"))
        } else if wasm.is_file() {
            Some((wasm, "wasm"))
        } else {
            None
        };

        let Some((src, ext)) = artifact else {
            missing.push(stem.clone());
            continue;
        };

        let dst = dir.join(format!("{stem}.{ext}"));
        std::fs::copy(&src, &dst)
            .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;

        // Stage matching `<stem>.toml` manifest: explicit override first, then wasm_dir, then manifests_root.
        let manifest_src = manifest_overrides
            .get(stem)
            .filter(|p| p.is_file())
            .cloned()
            .or_else(|| {
                let p = wasm_dir.join(format!("{stem}.toml"));
                p.is_file().then_some(p)
            })
            .or_else(|| manifests_root.and_then(|root| find_manifest(root, stem)));

        if let Some(m) = manifest_src {
            let dst_toml = dir.join(format!("{stem}.toml"));
            std::fs::copy(&m, &dst_toml)
                .with_context(|| format!("copy manifest {} -> {}", m.display(), dst_toml.display()))?;
            manifest_count += 1;
        }

        loaded.push(stem.clone());
    }

    // If any precompiled `.cwasm` was staged, copy `manifest.txt` alongside it so
    // `beichen-plugin-host` can verify artifact digests without manual `[copy_files]`.
    let src_manifest_txt = wasm_dir.join("manifest.txt");
    if src_manifest_txt.is_file() {
        let dst_manifest_txt = dir.join("manifest.txt");
        std::fs::copy(&src_manifest_txt, &dst_manifest_txt).with_context(|| {
            format!(
                "copy manifest.txt {} -> {}",
                src_manifest_txt.display(),
                dst_manifest_txt.display()
            )
        })?;
    }

    Ok(StagedPlugins {
        dir,
        loaded,
        missing,
        manifest_count,
    })
}

/// Auto-detect compiled plugin wasm directory if not explicitly passed via `--wasm-dir`.
pub fn detect_wasm_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("BEICHEN_PLUGIN_WASM_DIR") {
        let p = PathBuf::from(d);
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Ok(t) = std::env::var("CARGO_TARGET_DIR") {
        let p = PathBuf::from(t).join("wasm32-wasip2").join("release");
        if p.is_dir() {
            return Some(p);
        }
    }
    let candidates = [
        PathBuf::from("target/wasm32-wasip2/release"),
        PathBuf::from("../target/wasm32-wasip2/release"),
        PathBuf::from("plugins"),
    ];
    candidates.into_iter().find(|p| p.is_dir())
}

/// Auto-detect `plugin-repos/` directory for `.toml` manifests if not passed via `--manifests-root`.
pub fn detect_manifests_root() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("BEICHEN_MANIFESTS_ROOT") {
        let p = PathBuf::from(d);
        if p.is_dir() {
            return Some(p);
        }
    }
    let candidates = [
        PathBuf::from("../plugin-repos"),
        PathBuf::from("plugin-repos"),
    ];
    candidates.into_iter().find(|p| p.is_dir())
}
