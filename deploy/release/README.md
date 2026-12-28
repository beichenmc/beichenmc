# Release Launchers & Staging Policy

This directory holds the platform launcher scripts staged into BeichenMC release archives. This file itself is maintainer documentation and is not copied into release tarballs/ZIPs.

## Plugin-Set Defaults (D5-PACK-DOCS-01)

| Platform / Script | Default Set | Shipped | Deferred (not shipped) | Alternate Set |
|---|---:|---:|---:|---|
| Linux (`tools/stage_release.sh`) | `full` | **27** (`.so`) | **0** | `--plugin-set priority` (**14** shipped, **13** deferred) |
| Windows (`tools/stage_release.ps1`) | `priority` | **14** (`.dll`) | **13** | `-PluginSet full` (**27** shipped, **0** deferred) |

- **Priority set (14):** `xb_perms`, `xb_cmdhide`, `xb_vanish`, `xb_invwatch`, `xb_invrollback`, `xb_blocklog`, `xb_builder`, `xb_voice`, `xb_chat`, `xb_chatcolor`, `xb_anvilcolors`, `xb_startcommands`, `xb_feather`, `xb_sit`.
- **Deferred in priority set (13):** `xb_basics`, `xb_teams`, `xb_tab`, `xb_worlds`, `xb_npcs`, `xb_menus`, `xb_customcmd`, `xb_combattag`, `xb_regions`, `xb_claims`, `xb_holograms`, `xb_graves`, `xb_discordbridge`.
- Both staging scripts prepend a bundle-accurate manifest header to the **staged copy** of `README.md` (and verify its `Plugin set:` line) without altering source `README.md` or relaxing any archive verification gate.
- No plugins are auto-enabled at startup.

## Launch Policy (`beichenmc` / `beichenmc.cmd` + `beichenmc.ps1`)

- **Runtime:** Bash 5.1+ on Linux (`beichenmc`), PowerShell 7+ on Windows (`beichenmc.cmd` / `beichenmc.ps1`).
- **Roles:** `--standalone` (default unless `BEICHEN_EDGE_GATE=0`) supervises `xbeichen_proxy` and a loopback-only `xbeichen`; `--backend` and `--proxy` invoke the adjacent binary directly with its native CLI.
- **Adjacent-only resolution:** Launchers resolve binaries beside themselves (no sibling proxy checkout or `PATH` fallback).
- **EULA gate:** Preflights the effective `eula.txt` read-only (refuses missing, `eula=false`, unreadable, or symlink/reparse files with exit `2`) without auto-accepting the Minecraft EULA.
- **Supervision:** No auto-restart on unexpected child exit. Linux handles `SIGTERM`/`SIGINT` (stop both), `SIGHUP` (reload proxy), and `SIGUSR2` (restart backend); Windows uses a Kill-On-Close Job Object plus named events `Local\BeichenMC.Reload.<PID>` and `Local\BeichenMC.RestartBackend.<PID>`.

## Optional Geyser Launcher (`beichenmc-geyser` / `beichenmc-geyser.cmd` + `beichenmc-geyser.ps1`)

- **Java:** Java 21+ (default `java` on `PATH`, or `--java PATH`).
- **Python 3 + PyYAML prerequisite (isolated `-I` mode; `PATH` is not searched for Python):**
  - Linux: `/usr/bin/python3` or `/usr/local/bin/python3`.
  - Windows: `%SystemRoot%\py.exe` (`-3 -I`), `%ProgramFiles%\Python3*\python.exe`, `%ProgramFiles(x86)%\Python3*\python.exe`, or `%LocalAppData%\Programs\Python\Python3*\python.exe`.
- **Input validation:** `Geyser-Standalone.jar` (readable, nonempty regular non-symlink/reparse file with `PK0304` magic) and `config.yml` (readable, nonempty regular non-symlink/reparse valid UTF-8 YAML mapping). Nothing is downloaded or modified.
