//! Standalone edge-gate tests (`BEICHEN_EDGE_GATE=1`, docs/hot-restart.md §6):
//! the generated gate config round-trips through the real proxy binary's
//! fail-closed validation, and (unix only) the real launcher script keeps the
//! proxy child alive across a backend crash, respawns the backend, and
//! forwards termination/hot-restart signals to the right child.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};

fn unique_tmp(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("beichen_gate_{tag}_{}_{nanos}", std::process::id()))
}

#[test]
fn generate_gate_config_round_trips_and_fails_closed_on_public_backend() {
    let exe = env!("CARGO_BIN_EXE_beichenmc-proxy");
    let dir = unique_tmp("gen");
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("proxy.toml");
    let secret = dir.join("forwarding.secret");

    let out = Command::new(exe)
        .env("BEICHEN_GATE_SECRET_FILE", &secret)
        .env("BEICHEN_GATE_BACKEND_ADDR", "127.0.0.1:25566")
        .arg("--generate-gate-config")
        .arg(&cfg)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "generate failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(text.contains("standalone-gate = true"), "{text}");
    assert!(text.contains("standalone-gate-backend = \"standalone\""), "{text}");
    assert!(text.contains("forwarding.secret"), "secret referenced by file: {text}");
    // The secret value must never be embedded in the generated config: there is
    // no inline `forwarding-secret = "..."` assignment with a long value.
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("forwarding-secret =") {
            assert!(
                rest.trim_matches('"').trim().len() < 16,
                "inline secret leaked into generated config: {line}"
            );
        }
    }

    std::fs::write(&secret, "0123456789abcdef0123456789abcdef0123456789abcdef\n").unwrap();
    let check = Command::new(exe)
        .arg("--config")
        .arg(&cfg)
        .arg("--check-config")
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "check-config failed: {} {}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );

    // A public backend address must fail closed.
    let tampered = text.replace("127.0.0.1:25566", "0.0.0.0:25566");
    assert_ne!(tampered, text);
    let cfg2 = dir.join("proxy-public.toml");
    std::fs::write(&cfg2, &tampered).unwrap();
    let check2 = Command::new(exe)
        .arg("--config")
        .arg(&cfg2)
        .arg("--check-config")
        .output()
        .unwrap();
    assert!(!check2.status.success(), "public gate backend must be refused");
    let err = String::from_utf8_lossy(&check2.stderr).to_lowercase()
        + &String::from_utf8_lossy(&check2.stdout).to_lowercase();
    assert!(err.contains("loopback"), "unexpected error: {err}");

    // The generator itself refuses a non-loopback backend address.
    let bad = Command::new(exe)
        .env("BEICHEN_GATE_BACKEND_ADDR", "0.0.0.0:25566")
        .arg("--generate-gate-config")
        .arg(dir.join("should-not-exist.toml"))
        .output()
        .unwrap();
    assert!(!bad.status.success());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
mod unix_lifecycle {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_exe(path: &Path, content: &str) {
        std::fs::write(path, content).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn launcher_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/release/beichenmc-launch.sh")
            .canonicalize()
            .expect("launcher script must exist in the worktree")
    }

    fn log_lines(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .map(|s| s.lines().map(str::to_owned).filter(|l| !l.is_empty()).collect())
            .unwrap_or_default()
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        for _ in 0..200 {
            if f() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("timed out waiting for {what}");
    }

    fn signal(pid: &str, sig: &str) {
        let st = Command::new("kill")
            .arg(format!("-{sig}"))
            .arg(pid)
            .status()
            .unwrap();
        assert!(st.success(), "kill -{sig} {pid} failed");
    }

    fn pid_alive(pid: &str) -> bool {
        Command::new("kill")
            .arg("-0")
            .arg(pid)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    struct Rig {
        child: Option<Child>,
        root: PathBuf,
        backend_spawns: PathBuf,
        backend_events: PathBuf,
        proxy_spawns: PathBuf,
        proxy_events: PathBuf,
    }

    impl Rig {
        fn cleanup(&mut self) {
            for log in [&self.backend_spawns, &self.proxy_spawns] {
                for line in log_lines(log) {
                    if let Some(pid) = line.split_whitespace().next() {
                        let _ = Command::new("kill").arg("-9").arg(pid).status();
                    }
                }
            }
            if let Some(mut child) = self.child.take() {
                let _ = Command::new("kill").arg("-9").arg(child.id().to_string()).status();
                let _ = child.wait();
            }
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    fn wait_launcher_exit(rig: &mut Rig) -> std::process::ExitStatus {
        for _ in 0..200 {
            match rig.child.as_mut().unwrap().try_wait().unwrap() {
                Some(s) => {
                    rig.child = None;
                    return s;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        panic!("launcher must exit within the wait budget");
    }

    /// Build stub backend/proxy executables + a gate-ready backend server.toml,
    /// without starting anything.
    fn make_rig(tag: &str, backend_bind: &str) -> Rig {
        make_rig_with(
            tag,
            backend_bind,
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     trap 'printf \"INT %s\\n\" \"$$\" >> {events}; exit 0' INT\n\
                     trap 'printf \"USR2 %s\\n\" \"$$\" >> {events}' USR2\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     if [ \"$1\" = \"--generate-gate-config\" ]; then printf '# stub gate config\\n[limbo]\\nstandalone-gate = true\\n' > \"$2\"; exit 0; fi\n\
                     case \"$*\" in *\"--check-config\"*) exit 0;; esac\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     trap 'printf \"HUP %s\\n\" \"$$\" >> {events}' HUP\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
        )
    }

    /// Like [`make_rig`], but the caller supplies the stub scripts (each takes
    /// its spawns/events log paths) for exits/signals the defaults don't model.
    fn make_rig_with(
        tag: &str,
        backend_bind: &str,
        backend_script: impl FnOnce(&Path, &Path) -> String,
        proxy_script: impl FnOnce(&Path, &Path) -> String,
    ) -> Rig {
        let root = unique_tmp(tag);
        let bin = root.join("bin");
        let gate = root.join("gate");
        std::fs::create_dir_all(&bin).unwrap();
        let backend_spawns = root.join("backend-spawns.log");
        let backend_events = root.join("backend-events.log");
        let proxy_spawns = root.join("proxy-spawns.log");
        let proxy_events = root.join("proxy-events.log");

        let backend_stub = backend_script(&backend_spawns, &backend_events);
        write_exe(&bin.join("beichenmc"), &backend_stub);

        let proxy_stub = proxy_script(&proxy_spawns, &proxy_events);
        let proxy_path = bin.join("beichenmc-proxy");
        write_exe(&proxy_path, &proxy_stub);

        let secret = gate.join("forwarding.secret");
        std::fs::write(
            root.join("server.properties"),
            format!("server-ip={backend_bind}\nserver-port=25566\nonline-mode=false\n"),
        ).unwrap();
        std::fs::write(
            root.join("server.toml"),
            format!(
                "forwarding = {{ velocity_secret_file = \"{secret}\", trusted_proxies = [\"127.0.0.1\"] }}\n",
                secret = secret.display(),
            ),
        )
        .unwrap();

        let mut cmd = Command::new("sh");
        cmd.arg(launcher_path())
            .current_dir(&root)
            .env("BEICHEN_BIN_DIR", &bin)
            .env("BEICHEN_PROXY_BIN", &proxy_path)
            .env("BEICHEN_EDGE_GATE", "1")
            .env("BEICHEN_GATE_DIR", &gate)
            .env_remove("BEICHEN_SUPERVISE")
            .env_remove("BEICHEN_PROXY_CONFIG")
            .env_remove("BEICHEN_GATE_BACKEND_CONFIG");
        let child = cmd.spawn().unwrap();
        Rig {
            child: Some(child),
            root,
            backend_spawns,
            backend_events,
            proxy_spawns,
            proxy_events,
        }
    }

    fn rig_env_paths(rig: &Rig) -> (PathBuf, PathBuf) {
        (rig.root.join("bin"), rig.root.join("gate"))
    }

    #[test]
    fn gate_lifecycle_buffers_backend_crash_and_forwards_signals() {
        let mut rig = make_rig("lifecycle", "127.0.0.1");
        let launcher_pid = rig.child.as_ref().unwrap().id().to_string();

        wait_until("backend spawn", || !log_lines(&rig.backend_spawns).is_empty());
        wait_until("proxy spawn", || !log_lines(&rig.proxy_spawns).is_empty());
        let first_backend = log_lines(&rig.backend_spawns)[0].clone();
        assert!(first_backend.contains("--supervise"), "backend args: {first_backend}");
        let backend_pid = first_backend.split_whitespace().next().unwrap().to_owned();
        let proxy_pid = log_lines(&rig.proxy_spawns)[0]
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        // Secret was generated exactly once, owner-only, and exists for both children.
        let (_, gate) = rig_env_paths(&rig);
        let secret = gate.join("forwarding.secret");
        assert!(secret.exists(), "launcher must generate the forwarding secret");
        assert_eq!(std::fs::read_to_string(&secret).unwrap().trim().len(), 48);

        // SIGUSR2 to the launcher reaches the backend supervisor only.
        signal(&launcher_pid, "USR2");
        wait_until("USR2 forwarded to backend", || {
            log_lines(&rig.backend_events).iter().any(|l| l.starts_with("USR2"))
        });

        // SIGHUP to the launcher reaches the proxy only (config reload).
        signal(&launcher_pid, "HUP");
        wait_until("HUP forwarded to proxy", || {
            log_lines(&rig.proxy_events).iter().any(|l| l.starts_with("HUP"))
        });

        // Backend supervisor dies hard: the launcher respawns it while the very
        // same proxy child (edge listener) stays up.
        signal(&backend_pid, "9");
        wait_until("backend respawn", || log_lines(&rig.backend_spawns).len() >= 2);
        assert_eq!(log_lines(&rig.proxy_spawns).len(), 1, "proxy must not restart");
        assert!(pid_alive(&proxy_pid), "proxy child must survive backend crash");

        // SIGTERM to the launcher stops both children and exits 0.
        signal(&launcher_pid, "TERM");
        let mut status = None;
        for _ in 0..200 {
            match rig.child.as_mut().unwrap().try_wait().unwrap() {
                Some(s) => {
                    status = Some(s);
                    break;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        let status = status.expect("launcher must exit after SIGTERM");
        assert!(status.success(), "launcher exit status: {status}");
        rig.child = None;
        assert!(
            log_lines(&rig.backend_events).iter().any(|l| l.starts_with("TERM")),
            "backend must receive forwarded TERM"
        );
        assert!(
            log_lines(&rig.proxy_events).iter().any(|l| l.starts_with("TERM")),
            "proxy must receive forwarded TERM"
        );
        let _ = std::fs::remove_dir_all(&rig.root);
    }

    #[test]
    fn gate_dry_run_prints_both_commands_without_generating_files() {
        let root = unique_tmp("dryrun");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        write_exe(&bin.join("beichenmc"), "#!/bin/sh\nexit 0\n");
        write_exe(&bin.join("beichenmc-proxy"), "#!/bin/sh\nexit 0\n");
        let gate = root.join("gate");
        let out = Command::new("sh")
            .arg(launcher_path())
            .arg("--dry-run")
            .current_dir(&root)
            .env("BEICHEN_BIN_DIR", &bin)
            .env("BEICHEN_EDGE_GATE", "1")
            .env("BEICHEN_GATE_DIR", &gate)
            .env_remove("BEICHEN_SUPERVISE")
            .output()
            .unwrap();
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("--supervise"), "backend cmd with supervise: {stdout}");
        assert!(stdout.contains("beichenmc-proxy"), "proxy cmd printed: {stdout}");
        assert!(stdout.contains("--config"), "proxy --config printed: {stdout}");
        assert!(!gate.exists(), "dry-run must not generate gate files");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gate_refuses_public_backend_bind_before_spawning() {
        let mut rig = make_rig("publicbind", "0.0.0.0");
        let mut status = None;
        for _ in 0..200 {
            match rig.child.as_mut().unwrap().try_wait().unwrap() {
                Some(s) => {
                    status = Some(s);
                    break;
                }
                None => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        let status = status.expect("launcher must refuse a public backend bind promptly");
        assert_eq!(status.code(), Some(2), "preflight refusal exit code: {status}");
        assert!(
            log_lines(&rig.backend_spawns).is_empty(),
            "backend must never spawn behind a gate with a public bind"
        );
        rig.child = None;
        let _ = std::fs::remove_dir_all(&rig.root);
    }

    /// Backend stops cleanly on its own: the launcher must TERM and reap the
    /// proxy sibling and exit 0 (no respawn, no orphaned proxy holding the
    /// public port).
    #[test]
    fn gate_backend_clean_exit_stops_proxy_and_exits_zero() {
        let mut rig = make_rig_with(
            "cleanexit",
            "127.0.0.1",
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     sleep 1; exit 0\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     if [ \"$1\" = \"--generate-gate-config\" ]; then printf '# stub gate config\\n[limbo]\\nstandalone-gate = true\\n' > \"$2\"; exit 0; fi\n\
                     case \"$*\" in *\"--check-config\"*) exit 0;; esac\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
        );
        wait_until("proxy spawn", || !log_lines(&rig.proxy_spawns).is_empty());
        let proxy_pid = log_lines(&rig.proxy_spawns)[0]
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();

        let status = wait_launcher_exit(&mut rig);
        assert!(status.success(), "clean backend exit must exit 0: {status}");
        assert_eq!(log_lines(&rig.backend_spawns).len(), 1, "clean exit must not respawn");
        assert!(
            log_lines(&rig.proxy_events).iter().any(|l| l.starts_with("TERM")),
            "proxy must be stopped when the backend stops cleanly"
        );
        assert!(!pid_alive(&proxy_pid), "proxy sibling must be reaped, not left running");
        let _ = std::fs::remove_dir_all(&rig.root);
    }

    /// Proxy exits on its own with a failure status: the launcher must TERM
    /// and reap the backend sibling and propagate the proxy's exit status.
    #[test]
    fn gate_proxy_exit_stops_backend_and_propagates_status() {
        let mut rig = make_rig_with(
            "proxyexit",
            "127.0.0.1",
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     if [ \"$1\" = \"--generate-gate-config\" ]; then printf '# stub gate config\\n[limbo]\\nstandalone-gate = true\\n' > \"$2\"; exit 0; fi\n\
                     case \"$*\" in *\"--check-config\"*) exit 0;; esac\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     exit 7\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
        );
        wait_until("backend spawn", || !log_lines(&rig.backend_spawns).is_empty());
        let backend_pid = log_lines(&rig.backend_spawns)[0]
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();

        let status = wait_launcher_exit(&mut rig);
        assert_eq!(status.code(), Some(7), "proxy exit status must propagate: {status}");
        assert!(
            log_lines(&rig.backend_events).iter().any(|l| l.starts_with("TERM")),
            "backend must be stopped when the proxy exits"
        );
        assert!(!pid_alive(&backend_pid), "backend sibling must be reaped, not left running");
        let _ = std::fs::remove_dir_all(&rig.root);
    }

    /// A backend that ignores SIGTERM must not pin the launcher forever: the
    /// second termination signal force-kills it, the interrupted waits still
    /// reap both siblings, and the launcher exits instead of hanging.
    #[test]
    fn gate_second_term_force_kills_term_ignoring_backend() {
        let mut rig = make_rig_with(
            "forcekill",
            "127.0.0.1",
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap '' TERM\n\
                     trap 'printf \"INT %s\\n\" \"$$\" >> {events}; exit 0' INT\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
            |spawns, events| {
                format!(
                    "#!/bin/sh\n\
                     if [ \"$1\" = \"--generate-gate-config\" ]; then printf '# stub gate config\\n[limbo]\\nstandalone-gate = true\\n' > \"$2\"; exit 0; fi\n\
                     case \"$*\" in *\"--check-config\"*) exit 0;; esac\n\
                     printf '%s %s\\n' \"$$\" \"$*\" >> {spawns}\n\
                     trap 'printf \"TERM %s\\n\" \"$$\" >> {events}; exit 0' TERM\n\
                     while :; do sleep 1; done\n",
                    spawns = spawns.display(),
                    events = events.display(),
                )
            },
        );
        let launcher_pid = rig.child.as_ref().unwrap().id().to_string();
        wait_until("backend spawn", || !log_lines(&rig.backend_spawns).is_empty());
        wait_until("proxy spawn", || !log_lines(&rig.proxy_spawns).is_empty());
        let backend_pid = log_lines(&rig.backend_spawns)[0]
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        let proxy_pid = log_lines(&rig.proxy_spawns)[0]
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();

        signal(&launcher_pid, "TERM");
        wait_until("proxy TERM from first signal", || {
            log_lines(&rig.proxy_events).iter().any(|l| l.starts_with("TERM"))
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(pid_alive(&backend_pid), "TERM-ignoring backend is still pinned in teardown");

        signal(&launcher_pid, "TERM");
        let status = wait_launcher_exit(&mut rig);
        assert!(status.success(), "forced teardown must exit 0: {status}");
        assert!(!pid_alive(&backend_pid), "force-killed backend must be reaped");
        assert!(!pid_alive(&proxy_pid), "proxy sibling must be reaped");
        let _ = std::fs::remove_dir_all(&rig.root);
    }
}
