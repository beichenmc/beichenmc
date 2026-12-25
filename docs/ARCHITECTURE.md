# BeichenMC Architecture

BeichenMC (`xbeichen` / 血染北辰, `v1.0.0-alpha.1`) is a pure-Blood (**`0.0.23`**) Minecraft: Java Edition 26.4 / 26.4.1 (`protocol 778` / `779`) backend server engine. It is decoupled from edge networking so each side stays small, predictable, and easy to verify.

---

## 1. Edge Proxy Split

```mermaid
flowchart LR
    JC["Java Clients (1.20–26.4.1 / 763–779)"] --> P["beichenmc-proxy (Pure Blood 0.0.23 + OpenSSL 3)"]
    BC["Bedrock Clients (1.26.70 / 2225, 2259)"] --> P
    P -- "Velocity Modern Forwarding v4\n(HMAC-SHA256 on 127.0.0.1 / private net)" --> XB["xbeichen (MC 26.4/26.4.1 Backend)"]
    OP["Admin / RCON"] --> XB
    XB --> ANV["Anvil World Storage\n(.mca, GZip/Zlib/Raw/LZ4)"]
    XB --> VD["Local vanilla-data/\n(extracted via --extract --accept-eula)"]
    XB --> HOT["Tier-B Plugins & .xbmod\n(.so via xb_hot_call_guarded)"]
    XB --> NAT["Optional Trusted Native Bridge\n(beichen-paper-bridge, GPLv3)"]
```

| Responsibility | Owner |
|---|---|
| Public TCP/TLS listener, rate limits, anti-bot, limbo | `beichenmc-proxy` (`OpenSSL 3` via `xb_ossl`) |
| Mojang online-mode authentication & Java stream encryption | `beichenmc-proxy` |
| Java `763–779` translation & Bedrock `1.26.70` crossplay | `beichenmc-proxy` (`xb_via`, `xb_geyser`) |
| Signed identity handoff (`velocity:player_info` v4) | `beichenmc-proxy` -> `xb_proto` |
| Deterministic 20 TPS MC 26.4/26.4.1 world simulation | `xbeichen` |
| Anvil `.mca` persistence, light, combat, menus, AI, worldgen | `xbeichen` |
| Capability-isolated plugins (`caps: []`) & `.xbmod` SDK | `xbeichen` (`xb_api`, `xb_mod`, `xb_plugins`) |
| Optional unguarded native JVM bridge host | `xbeichen` (`xb_native_host` + `native_bridge.blood`) |
| Source RCON administration, profiler `/metrics`, optional TUI | `xbeichen` (`xb_rcon`, `xb_profiler`, `xb_tui`) |

---

## 2. Package Tier DAG & 4 Architectural Gates (`tools/check-arch.sh`)

The workspace (`workspace.blood`) contains **78 packages** across **6 strict acyclic tiers** (`44` in `pkg/`, `30` in `plugins/`, `4` in `apps/`):

| Tier | Role | Packages |
|---|---|---|
| **Tier 0** | Core math, RNG, compat, ABI, telemetry, TLS/hot-restart primitives | `xb_compat`, `xb_math`, `xb_rng`, `xb_native_abi`, `xb_tui`, `xb_profiler`, `xb_replay`, `xb_datapack`, `xb_hot_restart`, `xb_http_tls` |
| **Tier 1** | Wire codecs, NBT, registries, proto, net, RCON, config, extract, plugin/mod API & loader | `xb_nbt`, `xb_data`, `xb_synced_reg`, `xb_proto`, `xb_net`, `xb_rcon`, `xb_config`, `xb_extract`, `xb_api`, `xb_mod`, `xb_plugins` |
| **Tier 2** | World core, Anvil storage, lighting, rules, world sim, noise, entity, menu | `xb_world_core`, `xb_anvil`, `xb_light`, `xb_rules`, `xb_world_sim`, `xb_worldgen_noise`, `xb_entity`, `xb_menu` |
| **Tier 3** | Domain simulation engines + all `plugins/*` | `xb_advancements`, `xb_ai`, `xb_block_entities`, `xb_blocks`, `xb_combat`, `xb_commands`, `xb_fluids`, `xb_loot`, `xb_mobs`, `xb_player`, `xb_redstone`, `xb_survival`, `xb_worldgen`, plus all **30** packages under `plugins/*` |
| **Tier 4** | Server orchestration & native addon host | `xb_server`, `xb_native_host` |
| **Tier 5** | Executables / applications | `xbeichen`, `xb_pregen`, `xb_probe`, `xb_seedmap` |

```mermaid
flowchart TD
    T5["Tier 5: Apps (xbeichen, xb_pregen, xb_probe, xb_seedmap)"] --> T4["Tier 4: Orchestration (xb_server, xb_native_host)"]
    T4 --> T3["Tier 3: Domain Engines + 30 plugins/* (caps: [])"]
    T3 --> T2["Tier 2: World Core, Anvil, Light, Entity, Menu, Noise"]
    T2 --> T1["Tier 1: NBT, Proto, Net, SyncedReg, API, Mod SDK, Plugins"]
    T1 --> T0["Tier 0: Compat, Math, RNG, ABI, TUI, Profiler, Replay, TLS"]
```

`./tools/check-arch.sh` enforces **4 mandatory gates**:

1. **`[a] Tier DAG`:** Parses every `package.blood` across `pkg/*`, `plugins/*`, and `apps/*`. Rejects cycles, upward tier dependencies, and unassigned packages (`78` packages, `270` edges, `31` acyclic same-tier edges, `0` violations).
2. **`[b] Plugin caps: []`:** Verifies all `30` `plugins/*/package.blood` manifests declare `caps: []`.
3. **`[c] Monolith LOC`:** Enforces a `3,000` LOC ceiling across source files (`542` checked files). A small ratcheted allowlist (`16` untouched legacy files) permits shrinking only — never growth or new monoliths.
4. **`[d] Blood lint`:** Runs `blood lint --format json pkg/xb_server pkg/xb_net` requiring zero errors and zero warnings.

---

## 3. De-Staged `pkg/xb_server` Domain Layout

`pkg/xb_server` is organized into **103 focused `.blood` modules** (`<= 3,000` LOC for all refactored/new modules) rather than monolithic stage bridges:

| Domain | Representative Modules |
|---|---|
| **Core loop & session** | `server.blood`, `tick_loop.blood`, `session_play.blood`, `wire_sync.blood`, `play_extra.blood`, `config.blood`, `eula.blood`, `dim_context.blood`, `access_control.blood` |
| **Persistence & hot restart** | `persistence_bridge.blood`, `save_workers.blood`, `hot_restart_handoff.blood`, `hot_restart_codec.blood`, `hot_restart_codec_stages.blood`, `hot_restart_codec_world.blood` |
| **Blocks, fluids & redstone** | `blocks_state_sync.blood`, `blocks_redstone.blood`, `blocks_rcon_live.blood`, `block_entities_rt.blood`, `fluids_fire.blood`, `placement_rules.blood`, `world_interact.blood`, `structure_place.blood`, `tree_features.blood`, `sculk_catalyst.blood` |
| **Entities, mobs & combat** | `entity_orbs_items.blood`, `entity_pushing.blood`, `entity_sensors.blood`, `entity_tracking.blood`, `mobs_ai_tick.blood`, `mobs_lifecycle.blood`, `mobs_wire_sync.blood`, `mob_damage.blood`, `mob_despawn.blood`, `mob_smp.blood`, `melee_mobs.blood`, `natural_spawn.blood`, `enderman.blood`, `wither.blood`, `trading.blood`, `pvp_bridge.blood`, `player_physics_bridge.blood`, `projectiles_extra.blood`, `spear.blood`, `vehicles_waypoints.blood` |
| **Menus & items** | `menu_common.blood`, `menu_open.blood`, `menu_containers.blood`, `menu_beacon.blood`, `menu_bundle.blood`, `menu_cartography.blood`, `menu_crafter.blood`, `menu_lectern.blood`, `menu_loom.blood`, `menu_smithing.blood`, `menu_vehicle.blood`, `menu_recipe_book.blood`, `menu_block_entity_data.blood`, `item_use.blood`, `item_drops.blood`, `use_on.blood`, `book_bridge.blood`, `enchant_effects.blood` |
| **Commands, rules & survival** | `command_bridge.blood`, `commands_exec_bridge.blood`, `commands_world_ops.blood`, `commands_data_entity.blood`, `commands_state_selectors.blood`, `commands_extra.blood`, `advancements_bridge.blood`, `advancement_sync.blood`, `advancement_triggers.blood`, `scoreboard_teams.blood`, `player_stats.blood`, `survival_portals.blood`, `survival_dims_trials.blood`, `survival_raids.blood`, `survival_rcon_fishing.blood`, `blast.blood`, `game_events.blood` |
| **Plugins, mods & native bridge** | `plugin_bridge.blood`, `mod_bridge.blood`, `native_bridge.blood`, `ops_bridge.blood` |
| **DST & parity test suites** | `dst_server_tests.blood`, `plugin_bridge_tests.blood`, `plugin_dst_tests.blood`, `spectator_dst_tests.blood`, `stage4_dst_tests.blood` .. `stage10_dst_tests.blood` |

---

## 4. World Generation & Differential Oracles

BeichenMC supports two terrain generators via `--generator <vanilla|flat>` (or `--worldgen <vanilla|flat>`):

- **Vanilla 26.4.1 (`vanilla`):** Full multi-dimension Overworld, Nether, and End noise, spline, density-graph, biome, and feature generation (`pkg/xb_worldgen_noise`, `pkg/xb_worldgen`). `--worldgen` defaults to `vanilla`.
- **Flat (`flat`):** Lightweight superflat generator for fast testing and flat creative worlds. *(In `pkg/xb_server/config.blood`, `generator_mode` initializes to `.Flat` when neither CLI flag nor `server.toml` specifies a generator.)*

`apps/xb_probe` houses **42/42 differential Vanilla oracles** unified directly against the live `pkg/xb_*` packages so parity regressions are caught independently of end-to-end networking.

---

## 5. Capability-Isolated Plugins & Guarded vs Unguarded Native Dispatch

Every plugin and mod under `plugins/` declares `caps: []` in `package.blood` (and in `mod.toml` for `.xbmod` bundles). The Blood compiler rejects any reference to `std.sys.Fs`, `std.sys.Net`, `std.sys.Process`, `std.sys.Env`, or `std.Unsafe`.

At runtime, `pkg/xb_plugins/dl_host.c` exposes two deliberately separated native invocation paths:

| Path | C / Blood Entrypoint | Fault Boundary | Intended Caller |
|---|---|---|---|
| **Guarded dispatch** | `xb_hot_invoke_on_event` -> `xb_hot_call_guarded` (`HotLoader.invoke_on_event`) | Thread-local `sigsetjmp`/`siglongjmp` trapping `SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`, `SIGABRT`, `SIGTRAP` (returns `HOT_RET_TRAP_BASE - sig = -100 - sig`) | Tier-B hot-reload `.so` plugins & `.xbmod` mods (`3` faults / `1200` ticks quarantine, `8`-revision auto-rollback ring) |
| **Unguarded dispatch** | `xb_hot_invoke_unguarded` (`HotLoader.invoke_unguarded`) | Direct call with **zero** `sigsetjmp` interception | Trusted native bridge (`pkg/xb_server/native_bridge.blood:native_invoke_envelope`), such as optional GPLv3 `beichen-paper-bridge` |

**Why unguarded dispatch exists:** Embedded HotSpot JVM (JDK 25) uses implicit `SIGSEGV` traps for safepoint polls and C2 JIT null-check elimination. If `xb_hot_call_guarded` intercepts those signals with `siglongjmp`, HotSpot cannot run C2-compiled code normally. Routing only the trusted native bridge envelope through `HotLoader.invoke_unguarded` preserves **full HotSpot C2 JIT speed** while keeping Tier-B `.so` plugins and `.xbmod` mods strictly isolated by `sigsetjmp`, quarantine, and auto-rollback.

For plugin and modding details, see [PLUGIN_GUIDE.md](PLUGIN_GUIDE.md) and [MODDING_GUIDE.md](MODDING_GUIDE.md).

---

## 6. Blood-Native Engineering Properties

- **Data-oriented SoA & SIMD:** `pkg/xb_entity` stores entity state in `@derive(std.SoA)` columnar tables with `std.simd.f64x4` vectorized physics integration and 4-wide AABB overlap sweeps.
- **Zero-allocation `@budget` guarantees:** Critical hot paths (idle plugin dispatch, tick scheduling, noise sampling, entity sweeps, block break progress, empty block-entity ticks) are annotated and tested with `@budget(max_heap_allocs: 0)`.
- **Formal model checking (`verify`):** Exhaustively verifies chunk persistence lifecycle invariants (`pkg/xb_world_sim`) and anti-dupe item conservation across disconnects and chunk unloads (`pkg/xb_menu`), including negative tests for planted bugs.
- **Deterministic Simulation Testing & VM Fuzzing:** Host side effects flow through Blood `service` interfaces (`NetTransport`, `HotLoader`, `std.sys.Fs`, `Clock`), enabling deterministic replay and pure-Blood VM fuzzing (`blood test <pkg> --engine vm --fuzz 3s`) plus headless mod tests via `SimHost`.

---

## 7. Single-Thread Deterministic Tick Loop

`apps/xbeichen/main.blood` drives a 20 TPS (`50 ms` tick budget) loop with bounded sub-tick I/O polling (`5 ms` slices):

1. Drain incoming reactor events (Velocity forwarding login, Configuration, Play packets).
2. Stream pending chunks bounded per player by `xb_world_sim`.
3. Advance chunk unload/flush lifecycle (batch-flushing dirty `.mca` regions via `save_workers.blood`).
4. Step entities, mobs, blocks, redstone, fluids, keepalives, PvP, and plugin/mod hooks (deferred `PluginAction` write phase — no mutex held across callbacks).
5. Poll RCON commands, profiler `/metrics` (if enabled), and optional 1 Hz TUI refresh (`--tui`).
6. Poll slack-time I/O until the 50 ms tick deadline expires.
