# Changelog

All notable changes to BeichenMC (`xbeichen`) are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases use Semantic Versioning.

---

## [v1.0.0-alpha.1] — BeichenMC v1 (Pure Blood `0.0.23`)

First public alpha release of the complete **Pure Blood `0.0.23`** rewrite of BeichenMC, replacing the Rust `v0.5.x` engine on `main`.

> **Previous generation:** The Rust `v0.5.x` server engine remains preserved on the **`rust-v0.5`** branch (tag `v0.5.8-rust`) for reference.

### Added
- **Pure Blood `0.0.23` engine (`78` workspace packages, `988/988` tests):**
  - 44 core engine packages (`pkg/`) covering Anvil `.mca` storage (GZip/Zlib/Raw/LZ4), dual sky/block nibble lighting, ticket-driven chunk lifecycle, combat/PvP, transactional menus, blocks, block entities, fluids, redstone & pistons, loot tables, Brigadier commands, advancements, A* AI, SoA mobs & villager trading, survival mechanics (portals, explosions, fishing, maps, raids, trial chambers), and live zero-drop hot restart.
  - 4 applications (`apps/xbeichen`, `apps/xb_pregen`, `apps/xb_probe`, `apps/xb_seedmap`).
- **Full Vanilla 26.4.1 worldgen & parity:** Multi-dimension Overworld, Nether, and End noise terrain generation (`--worldgen vanilla` / `--generator vanilla`), flat generator, and **42/42 differential Vanilla oracles** unified into live `pkg/xb_*` packages.
- **27 built-in MIT capability-isolated hot-reloadable `.so` plugins** (plus 3 reference/demo packages: `xb_demo_static`, `xb_demo_hot`, `xb_mod_example`), all declaring `caps: []`.
- **Pure-Blood Native Modding SDK (`.xbmod`):** `pkg/xb_api/mod_sdk.blood` + `pkg/xb_mod` supporting `mod.toml`, Kahn dependency ordering, custom items/blocks (Vanilla backing states)/entities/recipes, MC 26.4.1 data-driven synced registries, merged SHA-1 server resource packs with loopback HTTP serving, and `beichen:mod/<mod_id>` custom payloads.
- **Hardened plugin runtime safety:** 64-bit `ABI_SCHEMA_HASH` (`0x93C4A7457C255BC0`) sentinel probing, `sigsetjmp`/`siglongjmp` signal containment (`SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGABRT`, `SIGTRAP`), **3-fault / 1200-tick (60s) quarantine**, **8-revision auto-rollback reload ring** with 100-tick verify window, `dlopen` churn budget warnings, and headless pure-Blood `SimHost`.
- **Unguarded trusted native bridge dispatch (`HotLoader.invoke_unguarded`):** Separates trusted native bridge invocation (e.g., optional GPLv3 `beichen-paper-bridge` embedding JDK 25 HotSpot at full C2 JIT speed) from guarded Tier-B `.so` plugin dispatch.
- **Architecture & hygiene gates:** `tools/check-arch.sh` (Tier 0–5 DAG, `caps: []`, `<= 3,000` LOC cap, `blood lint`), `tools/check-eula.sh`, `tools/pre_public_audit.py`, and unified `tools/perf_v2_bench.py`.
- **Documentation refresh:** Rewrote `README.md`, `docs/ARCHITECTURE.md`, `docs/PLUGIN_GUIDE.md`, and `docs/PROXY_SETUP.md`; added `docs/MODDING_GUIDE.md`, `docs/EULA_COMPLIANCE.md`, `CONTRIBUTING.md`, and `SECURITY.md`.

### Changed
- De-staged `pkg/xb_server` into focused `<= 3,000` LOC domain modules.
- Replaced the earlier Rust proxy setup documentation with the pure-Blood `beichenmc-proxy` (`0.0.23`, OpenSSL 3, Java 1.20–26.4.1 + Bedrock 1.26.70).

### Removed
- Purged legacy/experimental worldgen profiles and Stage 0 scratch packages.
- Removed obsolete `artifacts/stage10_benchmark_report.md` in favor of the unified `tools/perf_v2_bench.py` suite.

---

## Earlier Releases (`rust-v0.5`)

See the `rust-v0.5` branch and its tags for the archived Rust `v0.5.x` release history.
