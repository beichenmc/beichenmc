//! OS layer: port listeners, process info, kill, detached spawn, junctions
//! and a minimal Source-RCON client. Windows is the target (`netstat -ano`,
//! `tasklist`, `taskkill`, `mklink /J`); the unix paths mirror them where cheap.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Output};
#[cfg(windows)]
use std::process::Stdio;
use std::time::{Duration, SystemTime};
#[cfg(windows)]
use std::time::UNIX_EPOCH;

use crate::Res;

/// Run a command, return its (combined) output; never fails on non-zero exit.
pub fn output<I: IntoIterator<Item = S>, S: AsRef<OsStr>>(prog: &str, args: I) -> Res<String> {
    let out: Output = Command::new(prog)
        .args(args)
        .output()
        .map_err(|e| format!("spawn {prog}: {e}"))?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(s)
}

/// Run a command in `dir` with inherited stdio; returns exit code.
pub fn run_in<S: AsRef<OsStr>>(prog: &str, args: &[S], dir: &Path) -> Res<i32> {
    let st = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .status()
        .map_err(|e| format!("spawn {prog}: {e}"))?;
    Ok(st.code().unwrap_or(-1))
}

/// port → pid for every LISTENING TCP port.
#[cfg(windows)]
pub fn listeners() -> Res<HashMap<u16, u32>> {
    let text = output("netstat", ["-ano", "-p", "tcp"])?;
    let mut map = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        // "  TCP    127.0.0.1:25610    0.0.0.0:0    LISTENING    1234"
        if f.len() != 5 || f[0] != "TCP" || f[3] != "LISTENING" {
            continue;
        }
        let Some(colon) = f[1].rfind(':') else { continue };
        let Ok(port) = f[1][colon + 1..].parse::<u16>() else { continue };
        let Ok(pid) = f[4].parse::<u32>() else { continue };
        map.insert(port, pid);
    }
    Ok(map)
}

/// port → pid for every LISTENING TCP port. `ss -p` shows the pid of
/// sockets owned by this user; a socket of another user maps to pid 0.
#[cfg(unix)]
pub fn listeners() -> Res<HashMap<u16, u32>> {
    let text = output("ss", ["-H", "-lntp"])?;
    let mut map = HashMap::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 5 || f[0] != "LISTEN" {
            continue;
        }
        let Some(colon) = f[3].rfind(':') else { continue };
        let Ok(port) = f[3][colon + 1..].parse::<u16>() else { continue };
        // `users:(("beichenmc",pid=1234,fd=9))`
        let pid = line
            .split("pid=")
            .nth(1)
            .and_then(|s| s.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        map.insert(port, pid);
    }
    Ok(map)
}

/// Pids listening on `port` (empty if nothing listens).
pub fn listening_pids(port: u16) -> Res<HashSet<u32>> {
    Ok(listeners()?
        .into_iter()
        .filter(|(p, _)| *p == port)
        .map(|(_, pid)| pid)
        .collect())
}

/// Process image name, or `None` when the pid is gone.
#[cfg(windows)]
pub fn image_name(pid: u32) -> Res<Option<String>> {
    let text = output("tasklist", ["/FI", &format!("PID eq {pid}"), "/NH"])?;
    // Alive: "beichenmc.exe          1234 Services   0  12,345 K"
    // Dead:  "INFO: No tasks are running which match the specified criteria."
    for line in text.lines() {
        let name = line.split_whitespace().next().unwrap_or("");
        if name.ends_with(".exe") {
            return Ok(Some(name.to_string()));
        }
    }
    Ok(None)
}

/// Process name (basename of argv[0]; `comm` truncates to 15 bytes), or
/// `None` when the pid is gone.
#[cfg(unix)]
pub fn image_name(pid: u32) -> Res<Option<String>> {
    let text = output("ps", ["-o", "args=", "-p", &pid.to_string()])?;
    Ok(text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().next())
        .map(|a| a.rsplit('/').next().unwrap_or(a).to_string())
        .filter(|s| !s.is_empty()))
}

/// Unix: `true` while `pid` is executing. `ps -o stat=` reports the scheduler
/// state letter, and a zombie (`Z`) or dying task (`X`) has already exited: it
/// holds no sockets or files and waits only for its parent's `wait`. xtask is
/// never that parent (`serve` exits once the server listens and the server is
/// reparented to init), so such a pid counts as gone.
#[cfg(unix)]
pub fn is_running(pid: u32) -> Res<bool> {
    let text = output("ps", ["-o", "stat=", "-p", &pid.to_string()])?;
    let state = text.split_whitespace().next().and_then(|s| s.chars().next());
    Ok(!matches!(state, None | Some('Z') | Some('X')))
}

/// Windows: `true` while `tasklist` still lists `pid`.
#[cfg(windows)]
pub fn is_running(pid: u32) -> Res<bool> {
    Ok(image_name(pid)?.is_some())
}

/// One-line `ps` view of `pid` (state, wchan, args) for error messages. A `D`
/// state means an uninterruptible kernel wait: a queued SIGKILL takes effect
/// only when that syscall returns.
#[cfg(unix)]
pub fn describe(pid: u32) -> String {
    output("ps", ["-o", "stat=,wchan:32=,args=", "-p", &pid.to_string()])
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Windows: the image name, if still listed.
#[cfg(windows)]
pub fn describe(pid: u32) -> String {
    image_name(pid).ok().flatten().unwrap_or_default()
}

/// `Some(true)` if the pid looks like our server: it owns `port`, or the image
/// is beichenmc and it is not holding another slot port.
/// `None` if the pid is dead, `Some(false)` on a reused/foreign pid.
pub fn pid_matches_server(pid: u32, game_port: u16) -> Res<Option<bool>> {
    if !is_running(pid)? {
        return Ok(None);
    }
    let Some(name) = image_name(pid)? else {
        return Ok(None);
    };
    let ports = listeners()?;
    if ports.get(&game_port) == Some(&pid) {
        return Ok(Some(true));
    }
    let is_server = name.to_ascii_lowercase().contains("beichenmc");
    let holds_other_slot = ports
        .iter()
        .any(|(port, owner)| *owner == pid && *port != game_port && crate::Slot::is_slot_port(*port));
    Ok(Some(is_server && !holds_other_slot))
}

/// Force-terminate `pid` (children too). Never image-wide.
#[cfg(windows)]
pub fn kill_process(pid: u32) -> Res<()> {
    let st = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .status()
        .map_err(|e| format!("taskkill: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("taskkill /PID {pid} failed ({st})"))
    }
}

/// Force-terminate `pid` (unix fallback).
#[cfg(unix)]
pub fn kill_process(pid: u32) -> Res<()> {
    let st = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .map_err(|e| format!("kill: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("kill -KILL {pid} failed ({st})"))
    }
}

/// Process start times for uptime display (single powershell call;
/// StartTime throws for protected processes → per-process try/catch).
#[cfg(windows)]
pub fn start_times() -> Res<HashMap<u32, SystemTime>> {
    let text = output(
        "powershell",
        [
            "-NoProfile",
            "-Command",
            "Get-Process | ForEach-Object { try { $_.Id.ToString() + ',' + \
             [int64]([DateTimeOffset]$_.StartTime).ToUnixTimeSeconds() } catch {} }",
        ],
    )?;
    Ok(parse_start_times(&text))
}

#[cfg(unix)]
pub fn start_times() -> Res<HashMap<u32, SystemTime>> {
    Ok(HashMap::new())
}

#[cfg(windows)]
fn parse_start_times(text: &str) -> HashMap<u32, SystemTime> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let Some((a, b)) = line.split_once(',') else { continue };
        let (Ok(pid), Ok(secs)) = (a.trim().parse::<u32>(), b.trim().parse::<u64>()) else {
            continue;
        };
        // Plausible unix seconds (1990..2100); skips localized/garbage lines.
        if !(630_720_000..=4_102_444_800).contains(&secs) {
            continue;
        }
        map.insert(pid, UNIX_EPOCH + Duration::from_secs(secs));
    }
    map
}

/// Detach a child so it outlives the xtask process and owns no console.
///
/// Windows: the child must not hold the caller's stdout/stderr pipes open.
/// `std::process::Command` passes `bInheritHandles = TRUE` to `CreateProcessW`
/// unconditionally (`inherit_handles` defaults to `true` and is not publicly
/// exposed; see rust-src `sys/process/windows.rs`: `Command::new` sets
/// `inherit_handles: true` and `spawn` forwards it as the `bInheritHandles`
/// argument). Every stdio handle placed in `STARTUPINFO`
/// (`STARTF_USESTDHANDLES`) is duplicated as inheritable
/// (`Stdio::to_handle` → `DuplicateHandle(..., TRUE, ...)`), so _any_ other
/// inheritable handle in this process — including the pipes behind our own
/// stdout/stderr when run as `cargo xtask serve … | cat` — is also duplicated
/// into the child. The reader then never sees EOF even after xtask prints
/// `listening …` and exits, so the pipeline hangs until killed. Fix: clear
/// `HANDLE_FLAG_INHERIT` on our own std handles just before `spawn` (writing
/// still works; the flag is only consulted at `CreateProcess` time), and
/// create the child detached in its own process group with no window. The
/// console-detach half mirrors std's own internal `detach` plumbing
/// (`DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`; same file). Flag values
/// from Microsoft Learn (`CreateProcessW`, `GetStdHandle`,
/// `SetHandleInformation`); `CommandExt::creation_flags` additionally ORs
/// `CREATE_UNICODE_ENVIRONMENT` (Rust std docs for
/// `std::os::windows::process::CommandExt`).
#[cfg(windows)]
pub fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    // Win32 process creation flags (`CreateProcessW` dwCreationFlags).
    // CREATE_NO_WINDOW is ignored alongside DETACHED_PROCESS (MS docs) but
    // kept so the no-console intent survives if the flags are ever split.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    clear_std_inherit();
}

/// Clear `HANDLE_FLAG_INHERIT` on this process's stdin/stdout/stderr so the
/// unconditional `bInheritHandles = TRUE` `CreateProcessW` (what Rust std
/// uses) cannot leak them — notably the stdout/stderr pipes a caller may be
/// reading (`| cat`). Best-effort: missing handles are skipped. Raw
/// `extern "system"` decls keep this dependency-free.
#[cfg(windows)]
fn clear_std_inherit() {
    use std::ffi::c_void;
    // `GetStdHandle` ids are `(DWORD)-10/-11/-12`.
    const STD_INPUT_HANDLE: u32 = 0xffff_fff6;
    const STD_OUTPUT_HANDLE: u32 = 0xffff_fff5;
    const STD_ERROR_HANDLE: u32 = 0xffff_fff4;
    const HANDLE_FLAG_INHERIT: u32 = 0x0000_0001;
    unsafe extern "system" {
        fn GetStdHandle(nStdHandle: u32) -> *mut c_void;
        fn SetHandleInformation(hObject: *mut c_void, dwMask: u32, dwFlags: u32) -> i32;
    }
    // SAFETY: process-handle queries only; clearing the inherit bit needs no
    // ownership, and failures (NULL / INVALID_HANDLE_VALUE / console handles
    // that reject the call) are harmless no-ops for our purpose.
    unsafe {
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = GetStdHandle(id);
            if h.is_null() || h as usize == usize::MAX {
                continue;
            }
            SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
        }
    }
}

#[cfg(unix)]
pub fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

/// Unit name of the transient systemd scope that owns one slot process, `beichen-<tag>-t<k>[-<role>]`, when
/// `BEICHEN_SCOPE_TAG` is set (`wt_<worktree>` or `gate<lane>`; unset on WSL and in
/// tests) and always on a build host (`BUILD_HOST_MARKER`), where the tag defaults to `wt_<checkout>`. An
/// unscoped slot inherits the caller's cgroup, which can push an agent slice past its
/// MemoryHigh and throttle the parent process. `-` is not allowed inside the tag, so a glob on
/// `beichen-<tag>-*` never matches another tag.
pub fn scope_unit(slot_k: u8, role: &str) -> Option<String> {
    let tag = std::env::var("BEICHEN_SCOPE_TAG").ok().filter(|t| !t.is_empty()).or_else(build_host_default_tag)?;
    Some(scope_unit_for(&tag, slot_k, role))
}

/// Marker file placed on dedicated CI/build hosts to opt into automatic systemd scoping.
const BUILD_HOST_MARKER: &str = "/etc/beichen-build-host";

/// On a dedicated build host: `wt_<checkout dir name>`, so stop commands find the scope.
fn build_host_default_tag() -> Option<String> {
    if !std::path::Path::new(BUILD_HOST_MARKER).exists() {
        return None;
    }
    // `output` returns git's message on failure too: only an absolute path is a top-level.
    let top = output("git", ["rev-parse", "--show-toplevel"]).ok()?;
    let top = top.lines().next().map(str::trim).filter(|t| t.starts_with('/'))?;
    let name = std::path::Path::new(top).file_name()?.to_str()?.to_string();
    Some(checkout_scope_tag(&name))
}

fn checkout_scope_tag(checkout_dir: &str) -> String {
    format!("wt_{checkout_dir}")
}

fn scope_unit_for(tag: &str, slot_k: u8, role: &str) -> String {
    let tag: String = tag.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if role.is_empty() { format!("beichen-{tag}-t{slot_k}") } else { format!("beichen-{tag}-t{slot_k}-{role}") }
}

/// `systemd-run` arguments that exec the command that follows in a named transient scope (`--scope`: the
/// process keeps its pid, environment, cwd and stdio). The scope joins the caller's CPU set
/// (`BEICHEN_CPUSET_ACTIVE`/`BEICHEN_CPUSET_CPUS`, tools/cpuset.sh) so a bench server stays on the bench cpus.
#[cfg_attr(windows, allow(dead_code))]
fn scope_args(unit: &str, cpuset: Option<(&str, &str)>) -> Vec<String> {
    let mut args: Vec<String> = ["--scope", "--quiet", "--collect"].iter().map(|s| s.to_string()).collect();
    args.push(format!("--unit={unit}"));
    args.push(format!("--description=beichen slot process {unit}"));
    if let Some((set, cpus)) = cpuset {
        // Game-server slots (server, front, tap) join `beichen-run.slice` on
        // the build partition — NOT `beichen-build.slice`: that slice's
        // MemoryHigh throttles and reclaims every task in it while a build
        // pushes it over, and with `MemorySwapMax=0` the kernel can only drop
        // file-backed pages (including the beichenmc text), so the tick thread
        // major-faulted its own code and ticks crawled through phases for
        // tens of seconds (wave9 gate hang, 2026-10-14). Bench-slot servers
        // keep the bench slice's own guarantees. The CPU set is unchanged.
        let slice = match set {
            "build" => "beichen-run.slice".to_string(),
            other => format!("beichen-{other}.slice"),
        };
        args.push(format!("--slice={slice}"));
        args.push("-p".to_string());
        args.push(format!("AllowedCPUs={cpus}"));
    }
    args.push("--".to_string());
    args
}

/// A `Command` for `prog` that runs in its own named scope (see `scope_unit`) when scoping is on, so a slot's
/// server, tap and Velocity can be torn down with `systemctl stop <unit>` instead of by pid or image name. Plain
/// `Command::new(prog)` otherwise. Callers add the program's arguments, env, cwd and stdio as usual.
#[cfg(unix)]
pub fn scoped_command(slot_k: u8, role: &str, prog: impl AsRef<OsStr>) -> Command {
    let Some(unit) = scope_unit(slot_k, role) else { return Command::new(prog) };
    let set = std::env::var("BEICHEN_CPUSET_ACTIVE").ok().filter(|s| !s.is_empty());
    let cpus = std::env::var("BEICHEN_CPUSET_CPUS").ok().filter(|s| !s.is_empty());
    let build_cpus;
    let cpuset = match (&set, &cpus) {
        (Some(s), Some(c)) => Some((s.as_str(), c.as_str())),
        // Outside tools/cpuset.sh on a build host: its build set (`BEICHEN_BUILD_CPUS`, default 0-9), so the slot lands in
        // beichen-run.slice instead of systemd's default slice.
        _ if std::path::Path::new(BUILD_HOST_MARKER).exists() => {
            build_cpus = std::env::var("BEICHEN_BUILD_CPUS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "0-9".to_string());
            Some(("build", build_cpus.as_str()))
        }
        _ => None,
    };
    let mut cmd = Command::new("systemd-run");
    cmd.args(scope_args(&unit, cpuset)).arg(prog);
    cmd
}

#[cfg(windows)]
pub fn scoped_command(_slot_k: u8, _role: &str, prog: impl AsRef<OsStr>) -> Command {
    Command::new(prog)
}

/// Stops every scope of slot `k` (server, front, tap): `systemctl stop` signals the whole control group, so
/// helper processes (JVM children, forked bots) die with it. A no-op without `BEICHEN_SCOPE_TAG`; scopes that are
/// already gone are not an error. Failures are reported, never fatal: the pid-based stop already ran.
pub fn stop_scopes(slot_k: u8) {
    let units: Vec<String> = ["", "front", "tap"]
        .iter()
        .filter_map(|role| scope_unit(slot_k, role))
        .map(|u| format!("{u}.scope"))
        .collect();
    if units.is_empty() {
        return;
    }
    let live: Vec<&String> = units
        .iter()
        .filter(|u| Command::new("systemctl").args(["is-active", "--quiet", u]).status().is_ok_and(|s| s.success()))
        .collect();
    if live.is_empty() {
        return;
    }
    match Command::new("systemctl").arg("stop").args(&live).status() {
        Ok(st) if st.success() => println!("stopped scope(s) {}", live.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
        // 5 = unit not loaded: the scope ended on its own between the check and the stop.
        Ok(st) if st.code() == Some(5) => {}
        Ok(st) => eprintln!("systemctl stop {live:?} exited {st}"),
        Err(e) => eprintln!("systemctl stop: {e}"),
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn scope_units_are_per_slot_and_per_role() {
        assert_eq!(scope_unit_for("wt_infralead", 5, ""), "beichen-wt_infralead-t5");
        assert_eq!(scope_unit_for("gate1", 10, "front"), "beichen-gate1-t10-front");
        // slot 1 never matches slot 10 by prefix: the glob is `-t<k>` plus an exact role suffix.
        assert_ne!(scope_unit_for("x", 1, ""), scope_unit_for("x", 10, ""));
        // `-` cannot appear in a tag, so `beichen-wt_a-*` does not match tag `wt_a-b`.
        assert_eq!(scope_unit_for("wt-a-b", 4, ""), "beichen-wt_a_b-t4");
    }

    #[test]
    fn the_build_host_default_tag_matches_scope_unit() {
        // Scoped slots without BEICHEN_SCOPE_TAG normalize the checkout dir into `beichen-wt_<name>-*`.
        assert_eq!(scope_unit_for(&checkout_scope_tag("pack-diff"), 4, ""), "beichen-wt_pack_diff-t4");
        assert_eq!(scope_unit_for(&checkout_scope_tag("w79int"), 4, "front"), "beichen-wt_w79int-t4-front");
    }

    #[test]
    fn scope_args_join_the_callers_cpuset_when_there_is_one() {
        let plain = scope_args("beichen-g-t7", None);
        assert_eq!(plain.first().map(String::as_str), Some("--scope"));
        assert!(plain.contains(&"--unit=beichen-g-t7".to_string()));
        assert!(plain.contains(&"--collect".to_string()));
        assert_eq!(plain.last().map(String::as_str), Some("--"));
        assert!(!plain.iter().any(|a| a.starts_with("AllowedCPUs")));
        let pinned = scope_args("beichen-g-t7", Some(("bench", "10-15")));
        assert!(pinned.contains(&"--slice=beichen-bench.slice".to_string()));
        assert!(pinned.contains(&"AllowedCPUs=10-15".to_string()));
        assert_eq!(pinned.last().map(String::as_str), Some("--"));
        // Build-partition slot processes run in beichen-run.slice (memory
        // protection from build-slice reclaims), CPU set unchanged.
        let build = scope_args("beichen-g-t8", Some(("build", "0-9")));
        assert!(build.contains(&"--slice=beichen-run.slice".to_string()));
        assert!(build.contains(&"AllowedCPUs=0-9".to_string()));
    }
}

/// Windows-friendly display/argument path (backslashes, no `\\?\` verbatim).
#[cfg(windows)]
pub fn win_path(p: &Path) -> String {
    let s = p.display().to_string();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.replace('/', "\\")
}

/// Link `dst` → `src` without copying. Windows: junction (`mklink /J`),
/// needs no admin and works on FAT/NTFS targets; unix: symlink.
pub fn link_dir(src: &Path, dst: &Path) -> Res<()> {
    #[cfg(windows)]
    {
        let src = win_path(&src.canonicalize().map_err(|e| format!("canonicalize {}: {e}", src.display()))?);
        let dst = win_path(dst);
        let st = Command::new("cmd")
            .args(["/C", "mklink", "/J", &dst, &src])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()
            .map_err(|e| format!("mklink: {e}"))?;
        if st.success() {
            Ok(())
        } else {
            Err(format!("mklink /J {dst} {src} failed ({st})"))
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst).map_err(|e| format!("symlink {} -> {}: {e}", dst.display(), src.display()))
    }
}

/// True if `p` is a link/junction (target readable).
pub fn is_link(p: &Path) -> bool {
    std::fs::read_link(p).is_ok()
}

/// Remove a link/junction without touching the target behind it.
pub fn remove_link(p: &Path) -> Res<()> {
    #[cfg(windows)]
    {
        std::fs::remove_dir(p).map_err(|e| format!("rmdir junction {}: {e}", p.display()))
    }
    #[cfg(unix)]
    {
        std::fs::remove_file(p).map_err(|e| format!("unlink {}: {e}", p.display()))
    }
}

/// Recursively copy a directory tree (world staging).
pub fn copy_dir(src: &Path, dst: &Path) -> Res<()> {
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("readdir {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)
                .map_err(|e| format!("copy {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Last `n` lines of a file (for log tails on failure).
pub fn tail(path: &Path, n: usize) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(n);
            lines[start..].join("\n")
        }
        Err(e) => format!("<cannot read {}: {e}>", path.display()),
    }
}

// --- minimal Source RCON client -------------------------------------------

const RCON_AUTH: i32 = 3;
const RCON_COMMAND: i32 = 2;

/// Authenticated RCON connection. `send()` fires a command without waiting
/// for its reply (the server may exit mid-response, e.g. `/stop`).
pub struct Rcon {
    sock: TcpStream,
    next: i32,
}

impl Rcon {
    /// Connect + authenticate. Errors when the port refuses or the password is
    /// rejected (auth response id −1).
    pub fn connect(port: u16, password: &str) -> Res<Rcon> {
        let sock = TcpStream::connect(("127.0.0.1", port))
            .map_err(|e| format!("rcon connect 127.0.0.1:{port}: {e}"))?;
        sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
        sock.set_write_timeout(Some(Duration::from_secs(5))).ok();
        let mut rcon = Rcon { sock, next: 1 };
        rcon.send_frame(0, RCON_AUTH, password.as_bytes())?;
        let (id, _ty, _body) = rcon.recv_frame()?;
        if id == -1 {
            return Err("rcon auth rejected".into());
        }
        Ok(rcon)
    }

    /// Send a command without waiting for its reply (used for `stop`, where
    /// the server may exit mid-response).
    pub fn send(&mut self, line: &str) -> Res<()> {
        let id = self.next;
        self.next += 1;
        self.send_frame(id, RCON_COMMAND, line.as_bytes())
    }

    fn send_frame(&mut self, id: i32, ty: i32, body: &[u8]) -> Res<()> {
        let mut buf = Vec::with_capacity(body.len() + 14);
        buf.extend_from_slice(&((body.len() + 10) as i32).to_le_bytes());
        buf.extend_from_slice(&id.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(body);
        buf.extend_from_slice(&[0, 0]);
        self.sock.write_all(&buf).map_err(|e| format!("rcon write: {e}"))
    }

    fn recv_frame(&mut self) -> Res<(i32, i32, Vec<u8>)> {
        let mut len = [0u8; 4];
        self.sock.read_exact(&mut len).map_err(|e| format!("rcon read: {e}"))?;
        let len = i32::from_le_bytes(len);
        if !(10..=4096).contains(&len) {
            return Err(format!("rcon frame len {len}"));
        }
        let mut body = vec![0u8; len as usize];
        self.sock.read_exact(&mut body).map_err(|e| format!("rcon read: {e}"))?;
        if body.len() < 10 {
            return Err("short rcon frame".into());
        }
        let id = i32::from_le_bytes(body[0..4].try_into().unwrap());
        let ty = i32::from_le_bytes(body[4..8].try_into().unwrap());
        Ok((id, ty, body[8..body.len() - 2].to_vec()))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// An exited child that nobody has reaped is a zombie (`Z`): it holds no
    /// sockets or files, so it is gone. `ps -o args=` still lists it, which is
    /// why `stop` used to wait out its whole drain budget on an exited server.
    #[test]
    fn exited_unreaped_child_is_not_running() {
        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let state = output("ps", ["-o", "stat=", "-p", &pid.to_string()]).expect("ps");
            if state.trim().starts_with('Z') {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "pid {pid} never became a zombie: {state:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_running(pid).expect("is_running"), "zombie pid {pid} must count as gone");
        child.wait().expect("reap");
        assert!(!is_running(pid).expect("is_running"), "reaped pid {pid} must count as gone");
    }

    #[test]
    fn live_child_is_running_until_it_exits() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().expect("spawn sleep");
        let pid = child.id();
        assert!(is_running(pid).expect("is_running"), "live pid {pid} must count as running");
        child.kill().expect("kill");
        child.wait().expect("reap");
        assert!(!is_running(pid).expect("is_running"));
    }
}
