# Changelog

All notable changes to BeichenMC (`xbeichen`) are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases use Semantic Versioning.

---

## [v1.0.0-alpha.10] — Linux Java playtest

- Use Blood 0.0.28 for the server, proxy and native plugins. Replace the host, plugins and state receipts together and restart. Native plugins from earlier alphas are incompatible.
- Use statically linked AWS-LC for login, TLS and voice encryption. The Linux launchers no longer need the OpenSSL command-line tool. A working system CA store is still required for public HTTPS connections.
- Fix duplicate replay damage and swing events when network input arrives between ticks. Preserve repeated hits, attacker attribution and fallback events for changes without a direct callback.
- Keep the same player's inventory history across reconnects. When a large set of block changes spans multiple ticks, avoid replaying earlier changes if the same section changes again.
- Verify cached replay arenas before reuse. On Linux, sync newly created replay directories and published file entries before reporting success.
- Keep Java Edition 26.4.1 (protocol 779) and the existing Geyser connection options. Use a disposable world for testing.

## [v1.0.0-alpha.9] — Linux Java playtest

- Generate the same terrain when streaming chunks in a different order within the same region. This includes mixed-sign coordinates and chunks evicted and loaded again.
- Fix leash persistence, mount inventory closing, hopper and dropper transfers into shelves, and item commands for dropped items and armor stands.
- Respect default and removed item components in trades, locked containers, commands and advancements. Read older decorated pot saves without accepting obsolete item syntax in new commands.
- Correct villager trading and conversion, piglin equipment and food pickup, minecart collisions, campfire damage, health and absorption changes, and projectile effects.
- Respect rain cover for water-sensitive mobs. Refresh boat and minecart portal cooldowns to 10 ticks, and preserve the current cooldown in entity data.
- Fix advancement rewards, time command results, structure and feature validation, copper doors, falling dripstone and waterlogged block placement.
- Use the registered axe, hoe, shovel and waxing rules, including component overrides and removals. Unknown transformer names are rejected without replacing the held item.
- Evaluate inline loot location checks in the execution dimension and report the correct number of items or slots to `execute store`.
- Reduce replay recording work for unchanged chunks and teams. Preserve edit order when a large burst of block changes spans multiple ticks.
- Let plugins inspect generated structure pieces in loaded chunks and replace untouched blocks without overwriting player edits. Rebuild all native plugins with the matching SDK.
- Allow larger match records in the local event log, up to 256 KiB per payload and 384 KiB per encoded line.
- Keep the generic Linux x86_64 and ARM64 builds on Blood 0.0.26 with system OpenSSL 3. Use a disposable world and matching native plugins.

## [v1.0.0-alpha.8] — Linux Java playtest

- Offer separate generic Linux x86_64 and ARM64 archives. Both use the system OpenSSL 3 libraries.
- Reduce recording work on the game thread and capture block edits across larger groups of players. The server now warns when no replay receiver is configured. Local recording does not require a receiver.
- Correct soul fire damage, extinguish effects, projectile ignition of TNT and border checks on melee attacks and entity interactions.
- Prevent pickup of removed items. Let players board drifting boats and protect mounted striders from water inside boat hulls. Keep passenger positions and removal packets consistent for nested vehicles.
- Fix player head skins and packet ordering, respect item-based container locks, and merge matching enchanted items even when their enchantments are listed in a different order.
- Fix damage absorption, helmet breakage, drowning, creeper explosions after death and the dragon's takeoff and perched arrow behavior.
- Keep villagers with disabled AI from taking new jobs, repair stale workstation claims, and prefer a nearby eligible trial spawner when drinking an ominous bottle in a village.
- Respect tool component overrides and Java version differences when using a hoe with an offhand shield. Correct translated smithing displays and duplicate armor stand interactions.
- Respect boolean options in inline weather predicates and loot functions without changing numeric NBT fields. Command blocks and command minecarts now distinguish a failed command from a successful one with no output.
- Report plugin storage and telemetry failures, drain queued events on shutdown, and allow large, targeted cleanups of loaded entities without walking unloaded chunks.

## [v1.0.0-alpha.7] — Linux Java playtest

- Record matches as segmented BCRP v8 archives. The server captures calm poses at 4 Hz, switches to 20 Hz around combat and writes recordings outside the game loop.
- Vanilla matches retain their terrain seeds. Custom arenas use reusable, content-addressed BCAR v7 files.
- Use local staging or an operator-configured HTTPS receiver. No receiver is configured by default. Keep replay directories private.
- Bundled plugin verification now distinguishes upstream source from changes made in the server repository.

## [v1.0.0-alpha.6] — Linux Java playtest

- Faster chunk generation and structure template loading. Seeded terrain stays byte-identical in the three-seed comparison.
- Biome searches now return matching block positions in the Nether.
- Move world persistence work off the tick loop and use keyed maps for network input.
- Linux x86_64 playtest with 14 bundled native plugins. Use a disposable world and back up existing saves.

## [v1.0.0-alpha.5] — Linux Java playtest

- Creative flight no longer crouches when you press sneak to descend. The server checks newly intersected block shapes, including fences under low ceilings, and sends a correction for invalid movement.
- Plugin chunk pins now follow their owner across dimension changes. Repeating the same acquisition or release is safe.
- Virtual players have live owner-visible profiles and positions, cross-world teleportation, and Resistance effects.
- Scoped construction can replace loaded terrain without applying the natural-block filter. Conditional edits still check the original block. Plugins can report diagnostics to the server log without broadcasting to players.
- Rebuild every native plugin against this release's SDK. Mixing earlier plugins with this host is unsupported.

- Run `./xbeichen --version`, `./xbeichen_proxy --version` or `./xb_pregen --version` to identify the release without starting a service or generating files.
- Updated the local playtest instructions to use the current archive, an explicit loopback address and a disposable world.

## Previous Blood alphas — Unified Server + Proxy Documentation & Contract Alignment

### Changed
- Consolidated user-facing release, installation, architecture, and role documentation for **`xbeichen` and `xbeichen_proxy` in the same repository** (`beichenmc/beichenmc`), targeting a single download (`beichenmc-<version>-<arch>.tar.gz` + `SHA256SUMS`) with no external old Rust source or `beichen-vanilla-extract` dependency.
- Documented **secure defaults** (`xbeichen` IPv4 loopback `127.0.0.1`, RCON disabled/loopback, `forwarding = "none"`; `xbeichen_proxy` `modern` forwarding, noting `online-mode = false` in `Config.defaults()` / `--generate-config` vs `true` in `--generate-gate-config`), **explicit preexisting EULA agreement** across both binaries, operator runtime data vs built-in `pkg/xb_extract`, complete CLI flag tables for both binaries, IPv4/forwarding rules, and **co-located**, **independent backend**, and **independent proxy** deploy examples.
- Replaced native Bedrock/Geyser claims with the **real Java GeyserMC add-on** ([`docs/GEYSER.md`](docs/GEYSER.md)).
- Qualified pre-merge backend test/oracle/benchmark counts honestly and avoided overclaiming full MC 26.4.1 or Java `763–779` parity.

### Still Pending
- Full Vanilla 26.4.1 and cross-version Java parity, public authentication, and production migration verification.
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
