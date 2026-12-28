# Changelog

All notable changes to BeichenMC (`xbeichen`) are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases use Semantic Versioning.

---

## [Unreleased] — Unified Server + Proxy Documentation & Contract Alignment

### Changed
- Consolidated user-facing release, installation, architecture, and role documentation for **`xbeichen` and `xbeichen_proxy` in the same repository** (`beichenmc/beichenmc`), targeting a single download (`beichenmc-<version>-<arch>.tar.gz` + `SHA256SUMS`) with no external old Rust source or `beichen-vanilla-extract` dependency.
- Documented **secure defaults** (`xbeichen` IPv4 loopback `127.0.0.1`, RCON disabled/loopback, `forwarding = "none"`; `xbeichen_proxy` `modern` forwarding, noting `online-mode = false` in `Config.defaults()` / `--generate-config` vs `true` in `--generate-gate-config`), **explicit preexisting EULA agreement** across both binaries, operator runtime data vs built-in `pkg/xb_extract`, complete CLI flag tables for both binaries, IPv4/forwarding rules, and **co-located**, **independent backend**, and **independent proxy** deploy examples.
- Replaced native Bedrock/Geyser claims with the **real Java GeyserMC add-on** ([`docs/GEYSER.md`](docs/GEYSER.md)).
- Qualified pre-merge backend test/oracle/benchmark counts honestly and avoided overclaiming full MC 26.4.1 or Java `763–779` parity.

### Still Pending
- Bundling `xbeichen_proxy` inside `tools/stage_release.sh` and `.github/workflows/release.yml`.
- Removing the stale `xb_geyser` reference in `apps/xbeichen_proxy/package.blood` and `main.blood`.
- Adding proxy workspace members (`xb_ossl`, `xb_via`, `xb_proxy_addons`, `xb_proxy_core`, `xbeichen_proxy`) to `tools/check-arch.sh` `TIER_MAP`.
- Linking DB/password libraries in `pkg/xb_ossl/package.blood` for `[auth].mode = "hybrid"` / `"offline"`.
- Running combined-workspace build, test, E2E, and parity verification (full Vanilla 26.4.1 and `763–779` parity not claimed).
- Operator generation/supply documentation for `via/mappings.bin.zlib` and `auth-registries.bin` (not produced by `xbeichen --extract`).

---

## [v1.0.0-alpha.1] — BeichenMC v1 (Pure Blood `0.0.23`)

First public alpha release of the complete **Pure Blood `0.0.23`** rewrite of BeichenMC, replacing the Rust `v0.5.x` engine on `main`.

> **Previous generation:** The Rust `v0.5.x` server engine remains preserved on the **`rust-v0.5`** branch (tag `v0.5.8-rust`) for reference.

### Added
- **Pure Blood `0.0.23` engine *(pre-merge backend baseline: `78` workspace packages, `988/988` tests)*:**
  - 44 core engine packages (`pkg/`) covering Anvil `.mca` storage (GZip/Zlib/Raw/LZ4), dual sky/block nibble lighting, ticket-driven chunk lifecycle, combat/PvP, transactional menus, blocks, block entities, fluids, redstone & pistons, loot tables, Brigadier commands, advancements, A* AI, SoA mobs & villager trading, survival mechanics (portals, explosions, fishing, maps, raids, trial chambers), and live zero-drop hot restart.
  - 4 backend applications (`apps/xbeichen`, `apps/xb_pregen`, `apps/xb_probe`, `apps/xb_seedmap`).
- **Vanilla 26.4.1 worldgen & differential checks:** Multi-dimension Overworld, Nether, and End noise terrain generation (`--worldgen vanilla` / `--generator vanilla`), flat generator, and `apps/xb_probe` differential checks (`42/42` recorded on the pre-merge backend; full Vanilla 26.4.1 parity is not claimed).
- **27 built-in MIT capability-isolated hot-reloadable `.so` plugins** (plus 3 reference/demo packages: `xb_demo_static`, `xb_demo_hot`, `xb_mod_example`), all declaring `caps: []`.
- **Pure-Blood Native Modding SDK (`.xbmod`):** `pkg/xb_api/mod_sdk.blood` + `pkg/xb_mod` supporting `mod.toml`, Kahn dependency ordering, custom items/blocks (Vanilla backing states)/entities/recipes, MC 26.4.1 data-driven synced registries, merged SHA-1 server resource packs with loopback HTTP serving, and `beichen:mod/<mod_id>` custom payloads.
- **Hardened plugin runtime safety:** 64-bit `ABI_SCHEMA_HASH` (`0x93C4A7457C255BC0`) sentinel probing, `sigsetjmp`/`siglongjmp` signal containment (`SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGABRT`, `SIGTRAP`), **3-fault / 1200-tick (60s) quarantine**, **8-revision auto-rollback reload ring** with 100-tick verify window, `dlopen` churn budget warnings, and headless pure-Blood `SimHost`.
- **Unguarded trusted native bridge dispatch (`HotLoader.invoke_unguarded`):** Separates trusted native bridge invocation (e.g., optional separate GPLv3 `beichen-paper-bridge` embedding JDK 25 HotSpot at full C2 JIT speed) from guarded Tier-B `.so` plugin dispatch.
- **Architecture & hygiene gates:** `tools/check-arch.sh` (Tier 0–5 DAG, `caps: []`, `<= 3,000` LOC cap, `blood lint`), `tools/check-eula.sh`, `tools/pre_public_audit.py`, and unified `tools/perf_v2_bench.py`.
- **Documentation refresh:** Rewrote `README.md`, `docs/ARCHITECTURE.md`, `docs/PLUGIN_GUIDE.md`, and `docs/PROXY_SETUP.md`; added `docs/MODDING_GUIDE.md`, `docs/EULA_COMPLIANCE.md`, `CONTRIBUTING.md`, and `SECURITY.md`.

### Changed
- De-staged `pkg/xb_server` into focused `<= 3,000` LOC domain modules.
- Integrated the pure-Blood edge proxy (`apps/xbeichen_proxy`, `pkg/xb_proxy_core`, `pkg/xb_proxy_addons`, `pkg/xb_via`, `pkg/xb_ossl`, OpenSSL 3, Velocity Modern Forwarding `v1–v4`, `BVIA0002` Java `763–779` translation with identity extension for `779` on 16-version archives) into the same repository, replacing the earlier separate Rust proxy docs. Bedrock crossplay uses the real Java GeyserMC add-on ([`docs/GEYSER.md`](docs/GEYSER.md)), not a native bridge.

### Removed
- Purged legacy/experimental worldgen profiles and Stage 0 scratch packages.
- Removed obsolete `artifacts/stage10_benchmark_report.md` in favor of the unified `tools/perf_v2_bench.py` suite.

---

## Earlier Releases (`rust-v0.5`)

See the `rust-v0.5` branch and its tags for the archived Rust `v0.5.x` release history.
