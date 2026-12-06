//! `worktree add|list|remove|prune` — parallel checkouts under the worktree root
//! (`$BEICHEN_WT_ROOT`, else `E:/wt` on Windows and `~/wt` on unix) that link the
//! big git-ignored assets (.vanilla, run/worlds, run/datapacks, run/worldgen-ref and
//! the bot stacks' node_modules) from the main checkout instead of copying, so
//! removing a worktree never deletes them.

use std::path::{Path, PathBuf};

use crate::sys::{self};
use crate::Res;

/// Git-ignored dirs shared with the main checkout via junctions.
const SHARED: &[&str] = &[
    ".vanilla",
    "run/worlds",
    "run/datapacks",
    "run/worldgen-ref",
    "tools/bots/node_modules",
    // The 26.2 and 26.3 bot stacks (`BEICHEN_BOT_PROTOCOL`): packet_diff, the suite and rehearsal bots need
    // them, and worktrees without them failed with "unsupported protocol version: 26.3" (2026-11-24).
    "tools/bots/node262/node_modules",
    "tools/bots/node263/node_modules",
];

/// Branch worker branches merge into; `prune` removes worktrees already in it.
const BASE: &str = "main";

/// Parent dir of every worktree: `$BEICHEN_WT_ROOT`, else `E:/wt` on Windows
/// and `$HOME/wt` on unix.
fn wt_root() -> PathBuf {
    if let Some(p) = std::env::var_os("BEICHEN_WT_ROOT") {
        return PathBuf::from(p);
    }
    if cfg!(windows) {
        PathBuf::from("E:/wt")
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("wt")).unwrap_or_else(|| PathBuf::from("/tmp/wt"))
    }
}

pub fn worktree(args: &[String]) -> Res<i32> {
    match args.first().map(String::as_str) {
        Some("add") => add(args.get(1).map(String::as_str)),
        Some("list") | None => sys::run_in("git", &["worktree", "list"], &cwd()?),
        Some("remove") => {
            let name = args.get(1).ok_or("worktree remove needs <name>")?;
            let force = args.iter().skip(2).any(|a| a == "--force");
            remove(name, force)
        }
        Some("prune") => prune(args.iter().skip(1).any(|a| a == "--dry-run")),
        Some(other) => Err(format!("worktree {other}? use add|list|remove|prune")),
    }
}

fn cwd() -> Res<PathBuf> {
    std::env::current_dir().map_err(|e| e.to_string())
}

/// Absolute path of the *main* checkout (the one holding the real .git dir),
/// resolved through `git rev-parse --git-common-dir` so this also works when
/// invoked from inside a linked worktree.
pub(crate) fn main_checkout() -> Res<PathBuf> {
    let out = sys::output("git", ["rev-parse", "--git-common-dir"])?;
    let line = out.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        return Err("git rev-parse --git-common-dir returned nothing".into());
    }
    let gitdir = PathBuf::from(line);
    let gitdir = if gitdir.is_absolute() { gitdir } else { cwd()?.join(gitdir) };
    let gitdir = gitdir
        .canonicalize()
        .map_err(|e| format!("canonicalize {}: {e}", gitdir.display()))?;
    gitdir
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("no parent for {}", gitdir.display()))
}

fn add(name: Option<&str>) -> Res<i32> {
    let name = name.ok_or("worktree add needs <name>")?;
    if name.contains(['/', '\\', ' ']) {
        return Err("worktree name must be a plain directory name".into());
    }
    let main = main_checkout()?;
    let root = wt_root();
    let dest = root.join(name);
    if dest.exists() {
        return Err(format!("{} already exists", dest.display()));
    }
    guard_add(&root)?;
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;

    let branch = format!("wt/{name}");
    // Start at BASE, never at the main checkout's HEAD: while a wave runs, the main checkout sits on
    // the wave's integration branch, and a worktree forked from it carries unmerged work.
    let code = sys::run_in(
        "git",
        &["worktree", "add", &dest.display().to_string(), "-b", &branch, BASE],
        &cwd()?,
    )?;
    if code != 0 {
        return Err(format!("git worktree add failed ({code})"));
    }

    // Junction the heavy git-ignored assets from the main checkout, plus every
    // staged `.vanilla-<id>/` release tree.
    let mut shared: Vec<String> = SHARED.iter().map(|s| s.to_string()).collect();
    shared.extend(staged_trees(&main)?);
    for asset in &shared {
        let src = main.join(asset);
        let dst = dest.join(asset);
        if !src.exists() {
            eprintln!("warning: main checkout has no {asset} — skipping link");
            continue;
        }
        if dst.exists() || sys::is_link(&dst) {
            eprintln!("warning: {asset} already exists in worktree — skipping link");
            continue;
        }
        let parent = dst.parent().unwrap();
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        sys::link_dir(&src, &dst)?;
        println!("linked {asset} → {}", src.display());
    }
    println!("worktree ready: {} (branch {branch})", dest.display());
    println!("shared: {}", shared.join(", "));
    Ok(0)
}

/// Dedicated build host only (marker `/etc/beichen-build-host`): refuse a new worktree below the
/// free-space floor (`$BEICHEN_MIN_FREE_GB_WORKTREE`, default 30 GB) or above the cap of
/// live worktrees under the root (`$BEICHEN_MAX_WORKTREES`, default 12). Prune merged ones first (`worktree prune`).
fn guard_add(root: &Path) -> Res<()> {
    if !Path::new("/etc/beichen-build-host").exists() {
        return Ok(());
    }
    let env_u64 = |k: &str, d: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    let mut probe = root;
    while !probe.exists() {
        probe = probe.parent().unwrap_or(Path::new("/"));
    }
    let df = sys::output("df", ["-B1", "--output=avail", &probe.display().to_string()])?;
    let avail: u64 = df.lines().nth(1).and_then(|l| l.trim().parse().ok()).ok_or("df: no avail column")?;
    floor_check(avail, env_u64("BEICHEN_MIN_FREE_GB_WORKTREE", 30))?;
    let live = registered_worktrees()?.iter().filter(|w| w.parent() == Some(normalize(root).as_path())).count();
    cap_check(live, env_u64("BEICHEN_MAX_WORKTREES", 12) as usize)
}

fn floor_check(avail_bytes: u64, floor_gb: u64) -> Res<()> {
    if avail_bytes < floor_gb << 30 {
        return Err(format!(
            "refusing a new worktree: {} GB free, floor {floor_gb} GB. Free space with `cargo xtask worktree prune`",
            avail_bytes >> 30
        ));
    }
    Ok(())
}

fn cap_check(live: usize, max: usize) -> Res<()> {
    if live >= max {
        return Err(format!(
            "refusing a new worktree: {live} live worktrees, cap {max} (BEICHEN_MAX_WORKTREES). Remove or prune merged ones first"
        ));
    }
    Ok(())
}

/// Staged release trees (`.vanilla-<id>/`) beside the main `.vanilla/`. They are
/// linked like `.vanilla`, so every worktree reaches each fetched release.
fn staged_trees(main: &Path) -> Res<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(main).map_err(|e| format!("read {}: {e}", main.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".vanilla-") && entry.path().is_dir() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Worktree paths registered with this repo (normalized for comparison).
pub(crate) fn registered_worktrees() -> Res<Vec<PathBuf>> {
    let out = sys::output("git", ["worktree", "list", "--porcelain"])?;
    let mut v = Vec::new();
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            v.push(normalize(Path::new(p.trim())));
        }
    }
    Ok(v)
}

fn normalize(p: &Path) -> PathBuf {
    match p.canonicalize() {
        Ok(c) => c,
        Err(_) => p.to_path_buf(),
    }
}

/// Depth-limited scan for links/junctions under `dir` (skips .git + target
/// so we never walk a build tree). Used before `git worktree remove` so git
/// can never delete *through* a junction into the shared assets.
fn find_links(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        if sys::is_link(&p) {
            out.push(p);
            continue;
        }
        if p.is_dir() {
            find_links(&p, depth - 1, out);
        }
    }
}

fn remove(name: &str, force: bool) -> Res<i32> {
    let dest = wt_root().join(name);
    if !dest.is_dir() {
        return Err(format!("{} does not exist", dest.display()));
    }
    if !registered_worktrees()?.contains(&normalize(&dest)) {
        return Err(format!(
            "{} is not a registered git worktree — refusing to touch it",
            dest.display()
        ));
    }

    let dirty = uncommitted(&dest)?;
    if !dirty.is_empty() && !force {
        return Err(format!(
            "worktree {} has uncommitted changes — commit/stash them or pass --force\n{}",
            dest.display(),
            dirty.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
        ));
    }

    // Drop every junction under the worktree before git removes the tree, so
    // the deletion can never cross into the shared assets.
    let mut links = Vec::new();
    find_links(&dest, 4, &mut links);
    for link in &links {
        sys::remove_link(link)?;
        println!("unlinked {}", link.display());
    }

    let mut argv = vec!["worktree".to_string(), "remove".to_string(), dest.display().to_string()];
    if force {
        argv.push("--force".into());
    }
    let code = sys::run_in("git", &argv, &cwd()?)?;
    if code != 0 {
        return Err(format!("git worktree remove failed ({code})"));
    }

    // Reap the wt/<name> branch when it exists. -d refuses unmerged work
    // unless --force was given.
    let branch = format!("wt/{name}");
    let exists = sys::run_in(
        "git",
        &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")],
        &cwd()?,
    )? == 0;
    if exists {
        let code = sys::run_in(
            "git",
            &["branch", if force { "-D" } else { "-d" }, &branch],
            &cwd()?,
        )?;
        if code != 0 {
            eprintln!("kept branch {branch} (unmerged commits); delete by hand if unwanted");
        }
    }
    println!("worktree {} removed", dest.display());
    Ok(0)
}

/// `worktree prune [--dry-run]`: remove every worktree under the root whose HEAD
/// is already in `main` and that has no uncommitted changes. Each one's
/// `target/` (5-15 GB) goes with it; on 2026-10-11 leftover merged worktrees
/// filled the disk. Merged worktrees with uncommitted files are listed, never
/// removed; unmerged ones are left alone.
/// A merged worktree is pruned only after this long without builds or edits: a worker keeps
/// committing on a branch the orchestrator merged mid-assignment (2026-10-17, wt/g2feat).
const PRUNE_IDLE: std::time::Duration = std::time::Duration::from_secs(6 * 3600);

/// How long ago the worktree was last used, when that is less than `idle`: the newest mtime of the
/// worktree root, its `target/` and `target/debug/` (builds), and its git index (commits, staging).
fn recently_used(wt: &Path, idle: std::time::Duration) -> Option<std::time::Duration> {
    let index = sys::output("git", ["-C", wt.display().to_string().as_str(), "rev-parse", "--git-path", "index"])
        .ok()
        .map(|p| {
            let p = PathBuf::from(p.trim());
            if p.is_absolute() { p } else { wt.join(p) }
        });
    let newest = [Some(wt.to_path_buf()), Some(wt.join("target")), Some(wt.join("target/debug")), index]
        .into_iter()
        .flatten()
        .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()?;
    let age = newest.elapsed().ok()?;
    (age < idle).then_some(age)
}

fn prune(dry_run: bool) -> Res<i32> {
    let root = normalize(&wt_root());
    let here = cwd()?;
    let (mut removed, mut kept) = (0, 0);
    for wt in registered_worktrees()? {
        if wt.parent() != Some(root.as_path()) {
            continue;
        }
        let Some(name) = wt.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let path = wt.display().to_string();
        let merged = sys::run_in("git", &["-C", &path, "merge-base", "--is-ancestor", "HEAD", BASE], &here)? == 0;
        if !merged {
            continue;
        }
        if let Some(age) = recently_used(&wt, PRUNE_IDLE) {
            println!("kept {name}: merged into {BASE} but used {} min ago (a worker may still be on it)", age.as_secs() / 60);
            kept += 1;
            continue;
        }
        let dirty = uncommitted(&wt)?.len();
        if dirty > 0 {
            println!("kept {name}: merged into {BASE} but has {dirty} uncommitted file(s); `worktree remove {name} --force` once checked");
            kept += 1;
        } else if dry_run {
            println!("would remove {name}");
            removed += 1;
        } else {
            remove(&name, false)?;
            removed += 1;
        }
    }
    let verb = if dry_run { "would remove" } else { "removed" };
    println!("prune: {verb} {removed} merged worktree(s), kept {kept} with uncommitted changes");
    Ok(0)
}

/// `git status --porcelain` lines for the worktree, minus the shared-asset links
/// `add` created: git lists a symlink as untracked, because `.vanilla/`-style
/// ignore rules only match directories.
fn uncommitted(dest: &Path) -> Res<Vec<String>> {
    let out = sys::output(
        "git",
        ["-C", dest.display().to_string().as_str(), "status", "--porcelain", "--untracked-files=normal"],
    )?;
    Ok(out
        .lines()
        .filter(|l| !l.strip_prefix("?? ").is_some_and(|p| sys::is_link(&dest.join(p.trim_end_matches('/')))))
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_refuses_below_and_allows_at_the_floor() {
        assert!(floor_check(29 << 30, 30).is_err());
        assert!(floor_check(30 << 30, 30).is_ok());
    }

    #[test]
    fn cap_refuses_at_the_cap() {
        assert!(cap_check(12, 12).is_err());
        assert!(cap_check(11, 12).is_ok());
    }
}
