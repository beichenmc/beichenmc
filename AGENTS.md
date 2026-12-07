# AGENTS.md — BeichenMC

> Read this first. Every agent, subagent, and contributor working in BeichenMC (across all checkouts and worktrees) is bound by these rules.

## 1. Minecraft EULA & Public-Release Compliance (HARD RULE — NO EXCEPTIONS)

BeichenMC is an unofficial Rust implementation of the Minecraft: Java Edition server protocol and game mechanics targeting public open-source release. See [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md) for the full policy.

1. **NEVER commit Mojang assets or Minecraft server data to git.**
   - All extracted vanilla data directories are gitignored and MUST stay untracked:
     - `vanilla-data/`
     - `crates/data/assets/`
     - `crates/loot/assets/`
     - `crates/advancements/assets/`
     - `crates/worldgen/assets/`
     - `crates/beichen-world/assets/`
     - `crates/beichen-menu/assets/`
     - `crates/beichen-player/assets/`
   - Never `git add -f` any Mojang `.json`, `.nbt`, `.jar`, `.class`, `.ogg`, `.mcmeta`, `en_us.json`, `.vanilla*`, `.vanilla-cache/`, or `tools/replay-viewer/*.wasm` file.
   - Only BeichenMC-authored original assets (currently `crates/paper/assets/schema.json` and `crates/profiler/assets/viewer.html`) may be tracked in git.
2. **Extract local assets only via the official EULA-gated extractor (runtime data dir).**
   - Compiling from source (`cargo check` / `cargo build`) requires **zero** Java and **zero** Mojang assets (`worldgen-vanilla-aot` is opt-in via `--features vanilla-aot`, off by default).
   - Before running the server or data-dependent parity tests, extract local data once into `./vanilla-data/`:
     ```bash
     cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data
     # or: beichenmc --extract --accept-eula
     ```
     (Or point `BEICHEN_DATA_DIR` / `--data-dir <path>` to an existing `./vanilla-data/` tree, or reuse an already-staged local cache via `--vanilla-dir <path>` / `--jar <path>`.)
   - Never introduce build or test dependencies on `.vanilla/src` or any Java decompiler (e.g., Vineflower). All parity/report tests must read from `.vanilla/generated/` or `.vanilla-cache/26.3/generated/` (official Mojang data generator output) or `mc-data`.
3. **Preserve the runtime `eula.txt` gate.**
   - `crates/server/src/main.rs` enforces `eula=true` in `eula.txt` (or `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`) before opening sockets. Never disable or bypass this gate in production binaries.
4. **Never paste Mojang code, assets, `.java` citations, or decompilation claims into repo code, comments, or public docs.**
   - Write original Rust implementations verified by unit tests, `beichen-testkit`, and differential testing against running reference servers.
   - Never include `.java` file/line citations, *"ported from decompiled ..."*, *"copied byte-for-byte / verbatim from vanilla"*, or Vineflower instructions in source comments, `README.md`, `ARCHITECTURE.md`, `build.rs`, or public docs.
5. **Run the automated EULA gate before every commit / PR:**
   ```bash
   cargo run -p beichen-vanilla-extract -- check-eula
   # (also run automatically inside `cargo xtask precheck` and `cargo xtask check-eula`)
   ```
   A commit or merge is **blocked** if `check-eula` fails.

## 2. Licensing & Plugin Separation (Open-Source Readiness)

- **MIT License:** Everything in `beichenmc` (`crates/*`, `xtask`, `crates/plugin-bindings`, `crates/plugin-fmt`, `crates/plugin-fixtures`, root `LICENSE`) is MIT-licensed.
- **Zero deployable plugins in core:** All deployable WASM plugins (both MIT utility plugins and closed-source `UNLICENSED` game-mode plugins) live in their own standalone repositories outside `beichenmc`. Only the shared MIT guest SDK crates (`crates/plugin-bindings`, `crates/plugin-fmt`), WIT definitions (`crates/plugin-host/wit*`), and non-production test fixtures (`crates/plugin-fixtures`) remain in core.
- Core crates under `crates/*` MUST remain 100% decoupled from proprietary game-mode plugins and private infrastructure (private domains, internal hostnames/IPs, or closed-source infrastructure).
- **Clean-room MIT WASM plugins:** Any public MIT plugin built against `beichenmc:plugin` MUST be written clean-room (never translated from GPLv3/proprietary Java plugins, never copying long lang files, binary dictionaries, or doc examples), use generic `beichen-<function>` naming without third-party trademarks, avoid `"port of"` / `"derived from"` framing, include a `README.md` `## Interoperability Notice` disclaiming affiliation, and pass `plugin-repos/check-cleanroom.ps1` (if developed in the Beichen workspace). Proprietary/ToS-sensitive plugins stay `UNLICENSED` and private.
- Never print, paste, or commit secrets, `.env` files, or private keys (`*.key`, `*_ed25519`).

## 3. Build & Verification Quick Reference

```bash
# 1. Build & run EULA compliance audit (requires zero Java / zero Mojang assets)
cargo run -p beichen-vanilla-extract -- check-eula
cargo build -p beichen-server --release

# 2. Extract local vanilla 26.3 data into ./vanilla-data/ (one-time per host/checkout)
cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data

# 3. Test
cargo test -p beichen-vanilla-extract
cargo test -p beichen-testkit
```
