# AGENTS.md — BeichenMC

> Read this first. Every AI agent, subagent, and human contributor working in `beichenmc` is bound by these rules.

---

## 1. Minecraft EULA & Public-Release Compliance (HARD RULE — NO EXCEPTIONS)

BeichenMC is an unofficial, MIT-licensed Rust implementation of the Minecraft: Java Edition server protocol, game mechanics, and multi-version/Bedrock edge proxy. See [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md) for the full policy.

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
     - `crates/beichen-via/data/`
   - Never `git add -f` any Mojang `.json`, `.nbt`, `.jar`, `.class`, `.ogg`, `.mcmeta`, `en_us.json`, `mappings.bin.zlib`, `.vanilla*`, `.vanilla-cache/`, or `tools/replay-viewer/*.wasm` file.
   - Only BeichenMC-authored original assets (e.g., `crates/paper/assets/schema.json`, `crates/profiler/assets/viewer.html`, `docs/assets/hero-banner.png`) may be tracked in git.
2. **Extract local runtime data only via the official EULA-gated extractor.**
   - Compiling from source (`cargo check` / `cargo build`) MUST succeed with **zero** Java and **zero** Mojang assets (`worldgen-vanilla-aot` is opt-in via `--features vanilla-aot`, off by default).
   - Before running the server, proxy, or data-dependent parity tests locally, extract user-supplied 26.4 runtime data once into `./vanilla-data/`:
     ```bash
     cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data
     # or: ./target/release/beichenmc --extract --accept-eula
     ```
     (Or point `BEICHEN_DATA_DIR` / `--data-dir <path>` to an existing `./vanilla-data/` tree.)
   - Never introduce build or test dependencies on `.vanilla/src` or any Java decompiler. All parity/report tests must read from `mc-data` (`./vanilla-data/`) or official Mojang data-generator outputs.
3. **Preserve the runtime `eula.txt` gate.**
   - `crates/server/src/main.rs` enforces `eula=true` in `eula.txt` (or `--accept-eula` / `BEICHEN_ACCEPT_EULA=1`) before opening network sockets. Never disable or bypass this gate.
4. **Never paste Mojang code, assets, `.java` citations, or decompilation claims into repo code, comments, or docs.**
   - Write original Rust implementations verified by unit tests, `beichen-testkit`, and differential testing against running reference servers.
   - Never include `.java` file/line citations or *"ported from decompiled ..."* / *"copied verbatim from vanilla"* phrasing in code comments, `README.md`, `ARCHITECTURE.md`, `build.rs`, or docs.
5. **Run the automated EULA gate before every commit / PR:**
   ```bash
   cargo run --locked -p beichen-vanilla-extract -- check-eula
   # (also run in CI and via `cargo xtask check-eula`)
   ```
   A commit or PR is **blocked** if `check-eula` fails.

---

## 2. Licensing, Plugin Separation & Clean-Room Policy

- **MIT License:** Everything in `beichenmc` (`crates/*`, `xtask`, `fuzz`, `crates/plugin-bindings`, `crates/plugin-fmt`, `crates/plugin-fixtures`, root `LICENSE`) is MIT-licensed.
- **Zero deployable plugins or GPLv3 bridges in core:** Deployable WASM plugins and optional GPLv3 addons (such as the standalone `beichen-paper-bridge` JVM bridge) live in their own repositories outside `beichenmc`. Only the shared MIT guest SDK crates (`crates/plugin-bindings`, `crates/plugin-fmt`), WIT definitions (`crates/plugin-host/wit*`), MIT native ABI/host glue (`crates/beichen-native-abi`, `crates/beichen-native-host`), and non-production test fixtures (`crates/plugin-fixtures`) belong in core.
- **Clean-room plugin interoperability:** Any public MIT plugin targeting `beichenmc:plugin` MUST be written independently from public behavior specs, command/permission schemas, config/SQL layouts, or open wire protocols. Never decompile, copy, or line-by-line translate GPLv3, AGPL, or proprietary Java plugins or their language catalogs/help pages. Avoid `"port of"` / `"derived from"` framing, use generic functional naming (`beichen-<function>`), and include an `## Interoperability Notice` in the plugin's `README.md`.
- **No secrets or private infra:** Keep `beichenmc` free of private hostnames/domains, personal PII, secrets, `.env` files, or private keys (`*.key`, `*_ed25519`).

---

## 3. Repository Map & Key Docs

Read the relevant reference doc before changing a subsystem:

- [`README.md`](README.md) — quick start, deployment modes (`online-mode=true` standalone vs. proxy-fronted), config files, and full 50-crate inventory.
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — tick loop, threading, parallel entity ticking, chunk I/O, and runtime data model.
- [`docs/plugin-api.md`](docs/plugin-api.md) — complete WebAssembly Plugin SDK reference (our equivalent of the Bukkit/Paper API).
- [`SECURITY.md`](SECURITY.md) — trust boundaries, `.cwasm` verification, SSRF/egress hardening, and 19-target `fuzz/` suite.
- [`deploy/proxy/README.md`](deploy/proxy/README.md) — `beichenmc-proxy` (Java 1.20–26.4 + native Bedrock/WebRTC) and Velocity modern forwarding templates.

**Core subsystem layout:**
- **Protocol, Data & World:** `crates/nbt`, `crates/data`, `crates/protocol`, `crates/random`, `crates/world`, `crates/worldgen`, `crates/worldgen-vanilla-aot`, `crates/physics`, `crates/rules`, `crates/loot`, `crates/advancements`, `crates/ai`, `crates/beichen-world`.
- **Server & Gameplay:** `crates/beichen-online-auth`, `crates/beichen-net`, `crates/beichen-state`, `crates/beichen-player`, `crates/beichen-menu`, `crates/beichen-combat`, `crates/beichen-commands`, `crates/beichen-gameplay-world`, `crates/beichen-mobs`, `crates/beichen-anticheat`, `crates/paper`, `crates/server` (`beichenmc`).
- **Edge Proxy & Bedrock:** `crates/beichen-proxy` (`beichenmc-proxy`), `crates/beichen-via`, `crates/beichen-bedrock`, `crates/beichen-geyser`, `crates/beichen-auth`, `crates/beichen-bans`, `crates/beichen-telemetry`.
- **WASM Plugin Runtime, Native ABI & Guest SDK:** `crates/plugin-host`, `crates/plugin-bindings`, `crates/plugin-fmt`, `crates/plugin-types`, `crates/plugin-compile`, `crates/beichen-plugin-bridge`, `crates/beichen-native-abi`, `crates/beichen-native-host`.
- **Testing, Replay, Profiling & Tooling:** `crates/testkit`, `crates/sim`, `crates/parity-probe`, `crates/fault`, `crates/profiler`, `crates/tile-gen`, `crates/replay-rec`, `crates/replay-wasm`, `crates/vanilla-extract`, `xtask`, `fuzz/`.

---

## 4. WebAssembly Plugin API & WIT Freeze Rules

BeichenMC’s plugin API is the **WebAssembly Component Model (`wasm32-wasip2`)** contract in `crates/plugin-host/wit*/` paired with the MIT guest SDK crates `beichen-plugin-bindings` and `beichen-plugin-fmt` plus a `plugin.toml` manifest.

- **Building an external plugin:** Create a standalone `cdylib` crate depending on `beichen-plugin-bindings` and `beichen-plugin-fmt` pinned to a `beichenmc` release tag (e.g. `tag = "v0.3.2-mc26.4"`), implement `beichen_plugin_bindings::Guest`, export via `bindings::export!(MyPlugin with_types_in bindings);`, declare commands/permissions in `plugin.toml`, test on host (`cargo test --target <host-triple>`), and build with `cargo build --release --target wasm32-wasip2`.
- **Core WIT package is frozen (`beichenmc:plugin@0.14.0`):** `crates/plugin-host/tests/wit_surface.rs` pins the normalized SHA-256 of `crates/plugin-host/wit/` and verifies bidirectional sync with `docs/plugin-api.md`. **Never edit a frozen `0.14.0` `.wit` file in place.**
- **Adding new plugin hooks:** Add a standalone, optional, additive WIT package under `crates/plugin-host/wit-<extension>/` (following `wit-block-physics`, `wit-item-meta`, `wit-tick-batch`, `wit-bedrock`, `wit-anticheat`, etc.), expose bindings in `crates/plugin-bindings/src/lib.rs`, wire host support in `crates/plugin-host` and `crates/beichen-plugin-bridge`, document every function and type in `docs/plugin-api.md`, and add an independent SHA-256 freeze test in `crates/plugin-host/tests/wit_surface.rs`.

---

## 5. Performance & Security Invariants

- **Tick-thread performance:** Avoid O(players²) per-tick loops, unconditional per-player packet broadcasts, and hot-loop heap allocations. Cache, diff, or amortize periodic work, and keep blocking I/O (HTTP, SQL, Mojang auth, disk saves) off the tick thread.
- **Security fail-closed gates:** Preserve mutual exclusion between `online-mode=true` and proxy `forwarding`, `.cwasm` `O_NOFOLLOW` + SHA-256 `manifest.txt` + `target_cpu` allowlist verification, SSRF-blocked plugin HTTP egress, and pre-play connection/rate limits.
- **Keep `Cargo.lock` in sync:** CI runs with `--locked`. Update `Cargo.lock` whenever `Cargo.toml` dependencies or versions change.

---

## 6. Build & Verification Quick Reference

```bash
# 1. Zero-asset CI checks (requires only Rust — zero Java / zero Mojang assets)
cargo run --locked -p beichen-vanilla-extract -- check-eula
cargo test --locked -p beichen-vanilla-extract
cargo test --locked -p beichen-plugin-host --test wit_surface
cargo check --locked --workspace --exclude worldgen-vanilla-aot
cargo check --locked -p beichen-server --no-default-features
python3 tools/parity/notices_check.py

# 2. Extract local vanilla 26.4 data into ./vanilla-data/ (one-time per host/checkout)
cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data

# 3. Run data-dependent integration & proxy/Bedrock test suites
cargo test -p beichen-testkit
cargo test -p beichen-proxy -p beichen-via -p beichen-bedrock -p beichen-geyser -p beichen-auth -p beichen-bans
```
