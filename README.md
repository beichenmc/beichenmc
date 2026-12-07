<p align="center">
  <a href="https://beichen.uhce.top">
    <img src="docs/assets/hero-banner.png" alt="BeichenMC (北辰) — Pure Rust Minecraft 26.3 Server Engine, Multi-Version Proxy & WebAssembly Plugin Runtime" width="100%">
  </a>
</p>

<p align="center">
  <a href="https://github.com/beichenmc/beichenmc/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/beichenmc/beichenmc/ci.yml?branch=main&style=flat-square&label=CI&color=22c55e" alt="CI"></a>
  <a href="https://github.com/beichenmc/beichenmc/releases/latest"><img src="https://img.shields.io/github/v/release/beichenmc/beichenmc?style=flat-square&label=Release&color=e11d3f" alt="Latest Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-e11d3f?style=flat-square" alt="MIT License"></a>
  <a href="https://beichen.uhce.top"><img src="https://img.shields.io/badge/Minecraft-26.3%20%7C%20Java%201.20–26.3%20%2B%20Bedrock-18181b?style=flat-square" alt="Minecraft 26.3 + Java 1.20-26.3 + Bedrock"></a>
  <a href="rust-toolchain.toml"><img src="https://img.shields.io/badge/Rust-1.98%2B-dea584?style=flat-square&logo=rust&logoColor=white" alt="Rust 1.98+"></a>
  <a href="https://github.com/beichenmc"><img src="https://img.shields.io/badge/WASM%20Plugins-27%20MIT%20Repos-654ff0?style=flat-square&logo=webassembly&logoColor=white" alt="27 MIT WASM Plugins"></a>
</p>

<p align="center">
  <a href="https://beichen.uhce.top/"><strong>Website</strong></a> ·
  <a href="https://beichen.uhce.top/tech"><strong>Tech Report</strong></a> ·
  <a href="https://github.com/beichenmc/beichenmc/releases/latest"><strong>Releases</strong></a> ·
  <a href="docs/perf/v0.2.0-benchmarks.md"><strong>Benchmarks</strong></a> ·
  <a href="ARCHITECTURE.md"><strong>Architecture</strong></a> ·
  <a href="docs/plugin-api.md"><strong>Plugin API</strong></a> ·
  <a href="SECURITY.md"><strong>Security</strong></a> ·
  <a href="https://github.com/beichenmc"><strong>27 MIT Plugins</strong></a>
</p>

---

**BeichenMC (北辰)** is a unified, high-performance Rust Minecraft stack built and released from a single monorepo (**46 workspace crates** under `crates/` + `xtask`):

- **`beichenmc`** — **Minecraft: Java Edition 26.3 (protocol 777)** dedicated server with built-in Mojang `online-mode=true` authentication & AES-128/CFB8 encryption (runs standalone just like Paper/Purpur, or as a Velocity modern-forwarding backend), a sandboxed **WebAssembly (`wasm32-wasip2`)** plugin ecosystem, runtime-loaded SIMD world generation (with opt-in AOT), Stage 3 parallel entity ticking, native anticheat, and built-in tick profiling.
- **`beichenmc-proxy`** *(plus standalone **`beichen-geyser`**)* — native Rust public edge proxy with bidirectional **Java Edition 1.20–26.3 (protocols 763–777)** translation (`beichen-via`), native **Bedrock Edition** cross-play (`beichen-geyser`: RakNet v11 + pure-Rust WebRTC/NetherNet via `str0m`), Velocity-compatible `velocity.toml` + modern forwarding, integrated Auth/Limbo (`beichen-auth`), unified Punishments (`beichen-bans`), and Edge Anti-Bot.
- **`beichen-plugin-compile`** — offline AOT `.wasm` → `.cwasm` precompiler with SHA-256 `manifest.txt` verification and `target_cpu` allowlist enforcement.

```mermaid
flowchart LR
    J["Java 1.20–26.3 Clients"] --> P["beichenmc-proxy\n(beichen-via · auth · bans · anti-bot)"]
    B["Bedrock Clients\n(RakNet + WebRTC)"] --> G["beichen-geyser"] --> P
    J26["Java 26.3 Direct\n(online-mode=true)"] --> S["beichenmc Server\n(MC 26.3 · Parallel Tick · SIMD Worldgen)"]
    P -->|"Modern Forwarding"| S
    S <-->|"WIT 0.14.0 + Extensions"| W["Sandboxed WASM Plugins\n(Wasmtime · .wasm / .cwasm)"]
    VD["./vanilla-data/\n(User-Extracted EULA Tables)"] -.-> S
    VD -.-> P
```

## Benchmarks at a Glance

Reproducible interleaved ABBA benchmarks vs. tuned Purpur `26.3-2655` (Aikar G1GC, AMD Ryzen 9 5900XT, 8 pinned vCPUs — full methodology & raw traces in [`docs/perf/v0.2.0-benchmarks.md`](docs/perf/v0.2.0-benchmarks.md)):

| Scenario | Purpur 26.3 | BeichenMC | Delta |
|---|---:|---:|---:|
| **`idle`** (warm boot / MSPT) | 37.55 s / 0.28 ms | **0.45 s / 0.10 ms** | **83× faster boot**, **153 MiB** RSS |
| **`walk50`** (50 bots) | 5.55 ms mean / 80.2% CPU | **3.63 ms mean / 21.9% CPU** | **1.53× MSPT**, **3.66× lower CPU** |
| **`pvp30`** (30 bots melee) | 6.92 ms mean / 52.2% CPU | **2.71 ms mean / 17.1% CPU** | **2.55× MSPT**, **3.05× lower CPU** |
| **`night50`** (50 bots, 20k chunks, ~8k mobs) | 190.28 ms (5.26 TPS) / 4,910 MiB | **53.95 ms (18.55 TPS) / 2,712 MiB** | **3.53× MSPT**, **−45% RSS** |
| **WASM `on-tick-batch`** (80 bots) | 182,307 crossings / 299.5 ms | **1,201 crossings / 27.65 ms** | **151.8× fewer crossings**, **10.8× less CPU** |

> [!NOTE]
> **Deployment Modes — Standalone `online-mode=true` or Proxy-Fronted**
>
> - **Standalone Server (`online-mode=true`, default on first boot):** `beichenmc` ships built-in Mojang `hasJoined` session verification, RSA-1024 key exchange, AES-128/CFB8 wire encryption, signed Mojang skin textures, `prevent-proxy-connections`, per-IP login throttling, pre-play connection caps, and bounded off-tick-thread RSA/HTTPS concurrency. Drop the binary in an empty folder to host a public Java 26.3 server directly, just like standalone Paper or Purpur.
> - **Proxy-Fronted (`online-mode=false` + modern forwarding):** Pair `beichenmc` (bound to `127.0.0.1` or a private network with `online-mode=false`) with **`beichenmc-proxy`** *(included in this repository, recommended)* or **Velocity** when you want **Java Edition 1.20–26.3** (`beichen-via`), **Bedrock Edition** (`beichen-geyser`), multi-server networks, Auth/Limbo, or Edge Anti-Bot. Combining `online-mode=true` with proxy `forwarding` fails closed at startup; never expose an unauthenticated `online-mode=false` server with `forwarding = "none"` to the public internet.
>
> See [`deploy/proxy/README.md`](deploy/proxy/README.md) for proxy setup templates and [`SECURITY.md`](SECURITY.md) for the security model and vulnerability disclosure policy.

> [!IMPORTANT]
> **Disclaimer & Minecraft EULA:** BeichenMC is an unofficial open-source server and proxy implementation written in Rust with zero Mojang assets distributed in the repository or default/release binaries. **NOT AN OFFICIAL MINECRAFT PRODUCT. NOT APPROVED BY OR ASSOCIATED WITH MOJANG OR MICROSOFT.** Required game data tables are user-supplied, extracted locally from Mojang's official server JAR after accepting the [Minecraft EULA](https://aka.ms/MinecraftEULA), and loaded at runtime from `./vanilla-data/` (`--data-dir` / `BEICHEN_DATA_DIR`). See [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md).

Gameplay mechanics are implemented in Rust and verified via protocol conformance tests and differential testing against reference servers. See [`ARCHITECTURE.md`](ARCHITECTURE.md) for the runtime model, [`SECURITY.md`](SECURITY.md) for trust boundaries and edge fuzzing, [`docs/plugin-api.md`](docs/plugin-api.md) for the WASM plugin SDK, [`docs/perf/v0.2.0-benchmarks.md`](docs/perf/v0.2.0-benchmarks.md) for reproducible v0.2.0 benchmarks, and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for third-party attributions.

## Quick start (Zero-Config Standalone Server)

A standalone `beichenmc` binary works **out of the box in an empty directory with zero configuration files required**. On first boot, it generates `eula.txt`, `server.properties`, and `beichenmc.yml`, and automatically generates the **Overworld, Nether, and End**.

```bash
# 1. Build the server binary (requires only Rust — zero Java or Mojang assets needed to compile;
#    pass `--features vanilla-aot` on `mc-worldgen` only for opt-in AOT worldgen):
cargo build -p beichen-server --release
#    Optional offline WASM -> .cwasm precompiler:
cargo build -p beichen-plugin-compile --release

# 2. One-time runtime data extraction (requires Java 25 & Minecraft EULA agreement: https://aka.ms/MinecraftEULA):
#    Downloads Mojang's official 26.3 server JAR locally (SHA-1 verified) and extracts
#    runtime data tables into ./vanilla-data/
./target/release/beichenmc --extract --accept-eula
#    (Or: cargo run -p beichen-vanilla-extract -- extract --accept-eula --out ./vanilla-data)

# 3. Start the server (drop the binary + ./vanilla-data/ in any empty folder — no server.toml needed):
./target/release/beichenmc --accept-eula
```

### Companion Edge Proxy (`beichenmc-proxy`)

Build and run `beichenmc-proxy` from this same repository to accept **Java Edition 1.20–26.3 (protocols 763–777)** and **Bedrock Edition** (RakNet v11 + pure-Rust WebRTC/NetherNet) clients in front of your loopback `beichenmc` backend:

```bash
# 1. Build the proxy binary (and optional standalone Bedrock bridge binary):
cargo build --profile dist -p beichen-proxy --bin beichenmc-proxy
# Optional standalone Bedrock bridge:
cargo build --profile dist -p beichen-geyser --bin beichen-geyser

# 2. One-time runtime data extraction into ./vanilla-data/ (shared with beichenmc):
./target/dist/beichenmc-proxy --extract --accept-eula

# 2b. Optional: generate multi-version Java 1.20–26.2 translation tables locally under the Minecraft EULA
#     (zero Mojang JSON in git or binaries; native 26.3 passthrough + Bedrock/auth/bans work without this step):
python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib

# 3. Configure modern forwarding secret, validate fail-closed checks, and start:
cp deploy/proxy/beichenmc-proxy.toml proxy.toml
openssl rand -hex 24 | tr -d '\n' > forwarding.secret
chmod 600 forwarding.secret
./target/dist/beichenmc-proxy --config proxy.toml --check-config
./target/dist/beichenmc-proxy --config proxy.toml
```

### Minimal 2-file server configuration

Most deployments only touch two files (and `server.toml` is completely optional):

1. **`server.properties`** *(auto-created on first boot)* — standard vanilla keys: `server-ip` (empty = `0.0.0.0` for standalone `online-mode=true`, or `127.0.0.1` behind a proxy), `server-port`, `online-mode` (`true` by default on fresh standalone boots; set `false` when behind a proxy), `prevent-proxy-connections`, `motd`, `max-players`, `view-distance`, `simulation-distance`, `difficulty`, `gamemode`, `level-name`, `level-seed`, `white-list`, `enable-rcon`.
2. **`server.toml`** *(optional — copy [`server.example.toml`](server.example.toml))* — BeichenMC-only settings: proxy modern forwarding (`forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["127.0.0.1"] }`), startup `profile` (`survival` for Purpur defaults or `vanilla` for Vanilla defaults), pre-play edge limits (`connection_throttle_ms`, `max_pre_play_connections`), `plugins_dir`, `[db.<name>]`, and `[region_jobs]`.

Paper/Spigot/Purpur/BeichenMC gameplay knobs live in **`beichenmc.yml`** (auto-generated on first boot; see [Configuration files](#configuration-files) below).

## Layout

The unified monorepo contains **46 workspace crates** under `crates/` (47 directories total including excluded `crates/plugin-fixtures`), plus `xtask` and the standalone 19-target `fuzz/` workspace.

<details>
<summary><strong>Expand full workspace &amp; directory breakdown (46 crates + fuzz + tools)</strong></summary>

| Path | What |
|---|---|
| `crates/nbt` (`mc-nbt`) | Binary NBT, modified UTF-8, SNBT, JSON→NBT |
| `crates/vanilla-extract` | EULA-gated local extractor (`beichenmc --extract` / `beichenmc-proxy --extract`) for user-supplied Mojang server JAR data + `check-eula` git auditor |
| `crates/data` (`mc-data`) | Runtime data store loaded from `./vanilla-data/` (`--data-dir` / `BEICHEN_DATA_DIR`) plus checked-in wire protocol constants |
| `crates/protocol` (`mc-protocol`) | VarInt, frame codec + compression, text components, item stacks/components, entity metadata, every packet of protocol 777 |
| `crates/world` (`mc-world`) | Paletted containers, sections, chunks, Anvil region I/O, chunk packet encoding, vanilla light engine |
| `crates/physics` (`mc-physics`) | Collision, ray clipping, per-entity kinematics, fluid queries |
| `crates/rules` (`mc-rules`) | Attributes, data-driven enchantments, damage/attack pipeline, effects, food, consumables, projectiles, explosions, fall damage |
| `crates/loot` (`mc-loot`) | Data-driven vanilla block/entity/chest loot tables |
| `crates/beichen-online-auth` | Shared online-mode cryptography & Mojang session verification: RSA-1024 keypair, AES-128/CFB8 stream cipher, two's-complement SHA-1 server hash, bounded `hasJoined` client |
| `crates/beichen-net` | Sockets + `server.toml` / `server.properties`: tokio accept loop, per-connection state machine, standalone Mojang `online-mode=true` & AES-128/CFB8 wire encryption, login throttling & pre-play caps, Velocity modern forwarding, RCON |
| `crates/beichen-world` | Loaded worlds + world sim (`World`, scheduled/random ticks, fluids, fire, block behavior, border, gamerules) generic over `LevelAccess` |
| `crates/beichen-menu` | Container menus, click engine, recipes, enchanting, `Inventory` |
| `crates/beichen-player` | `Player` state + non-player `EntityStore`/`EntityTracker` |
| `crates/server` (`beichen-server`, bin `beichenmc`) | Server binary: `Server`, tick loop, `impl LevelAccess`, gameplay, play routing, commands, WASM plugin dispatch |
| `crates/plugin-host` | `wasmtime` Component Model runtime with the `beichenmc:plugin@0.14.0` WIT API (`wit*/`), `O_NOFOLLOW` `.cwasm` manifest loader, shared MIT guest SDK (`crates/plugin-bindings`, `crates/plugin-fmt`), and test fixtures (`crates/plugin-fixtures`) |
| `crates/plugin-compile` (`beichen-plugin-compile`, bin) | Offline AOT `.wasm` → `.cwasm` precompiler with SHA-256 `manifest.txt` generation and `target_cpu` allowlist |
| `crates/beichen-proxy` (`beichenmc-proxy`, bin) | Public edge proxy: Mojang online-mode auth & AES/CFB8 encryption, Velocity-compatible `velocity.toml` + modern forwarding, HAProxy PROXY v1/v2, Auth/Bot-Verify/Restart Limbo, Skins, LuckPerms, Brigadier PlHide, Edge Anti-Bot, Prometheus `/metrics`, `SIGHUP` hot-reload, embedded `[geyser]` |
| `crates/beichen-via` | Bidirectional Java Edition **1.20–26.3 (protocols 763–777)** wire protocol translator (chunks, slots/components, entity metadata, Brigadier commands, particles, text components, registries) with zero-copy native 26.3 passthrough |
| `crates/beichen-geyser` (`beichen-geyser`, bin) | Native Rust Bedrock Edition → Java 26.3 bridge (RakNet v11 + pure-Rust `str0m` WebRTC/NetherNet + built-in signaling, ES384 JWT / Floodgate XUID auth, live chunk/block/item/entity translation) |
| `crates/beichen-auth` | 3-in-1 FastLogin + LimboAuth/VeloAuth + AuthMe authentication engine, multi-hash verifier, RFC 6238 TOTP 2FA, and `--migrate-auth` |
| `crates/beichen-bans` | Unified moderation engine with native AdvancedBan & optional LibertyBans schema compatibility, CIDR IP-range bans, `WarnActions`, and multi-proxy Redis sync |
| `crates/beichen-telemetry` | Linux kernel `TCP_INFO` connection telemetry, HDR latency histograms, noisy-neighbor diagnostics, and Prometheus exporter |
| `crates/sim` (`beichen-sim`) | Deterministic multi-bot world and plugin-combination simulator |
| `crates/tile-gen` (`beichen-tile-gen`) | Native seed-on-demand 8×8-chunk `.bcarena` terrain tile generator for 3D replays |
| `crates/testkit` (`beichen-testkit`) | In-process `Server` + protocol-777 fake client with manual tick driver (`cargo test -p beichen-testkit`) |
| `xtask` | Workspace helper tasks (`cargo xtask precheck`, `check-eula`, `serve`, `suite`) |
| `fuzz/` | Standalone **19-target** ASan `libFuzzer` edge fuzzing workspace (**9 server** + **10 proxy** targets); see [`fuzz/README.md`](fuzz/README.md) |
| `deploy/proxy` | Proxy configuration templates (`beichenmc-proxy.toml`, `velocity.toml`) for built-in `beichenmc-proxy` (Java 1.20–26.3 + Bedrock) and Velocity modern forwarding |
| `deploy/release` | 3-tier ISA release matrix (`x86_64-v4`, `x86_64-v3`, `aarch64`) and PGO training pipeline |
| `tools/bench` | Reproducible v0.2.0 benchmarks (`purpur_v020_shootout.js`, `uhc_night50_bench.js`, `tick_batch_live80.js`) |
| `tools/bots` | Mineflayer protocol 777 (`node263`) behavior and parity test suite |
| `tools/arena_bank` | Arena bank pregenerator helpers (`beichen-pregen` and reference generator) |
| `tools/via-gen` | Local EULA-gated mapping generator (`gen_mappings.py`) that builds gitignored `./vanilla-data/via/mappings.bin.zlib` for `beichen-via` Java 1.20–26.2 translation from user-supplied server reports |
| `docs/` | Public documentation: [`EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md), [`plugin-api.md`](docs/plugin-api.md), and [`perf/v0.2.0-benchmarks.md`](docs/perf/v0.2.0-benchmarks.md) |
| `SECURITY.md` | Security policy, trust boundaries, `.cwasm` / SSRF hardening, 19-target fuzz suite, and private disclosure via GitHub Security Advisories |

</details>

## Operations & Gameplay Knobs

### Console output

Stdout prints short local time, a coloured level, and a short source tag (`[net]`, `[world]`, `[server]`, or a plugin's `[<plugin>]`), e.g. `[14:23:05] INFO  [server] tick thread started`. Chat and command output are tagged `[chat]` and `[cmd]`. `logs/latest.log` records full UTC microsecond timestamps, level, and module paths without ANSI escapes.

ANSI is off unless stdout is a terminal. For non-TTY panel consoles (e.g., Pterodactyl), enable colour with `beichen.console.color: always` in `beichenmc.yml` (`auto` | `always` | `never`) or `BEICHEN_CONSOLE_COLOR=always` (`NO_COLOR` or `never` forces plain output). Override verbosity with `RUST_LOG` (default `info`).

### Villager job-site controls

`beichenmc.yml` exposes `beichen.villagers.job-site-scan-interval-ticks` (default `20`), `job-site-scan-jitter-ticks` (`20`), `rescan-when-workstation-placed` (`false`), and `profession-claim-distance` (`2.0`). Acquisition searches 48 blocks with a reachable navigation path; `profession-claim-distance` controls final profession assignment. Minimal custom profiles must enable `scheduled_ticks` to advance the clock driving scan deadlines.

### Spectator chunks

`beichen.spectators.chunk-loading` (`paper` | `vanilla`, default `paper`) controls whether spectators load and simulate chunks: `paper` keeps spectators loading chunks regardless of `spectators_generate_chunks`, while `vanilla` stops chunk loading for spectators when that gamerule is false.

### Built-in pregeneration

Use `/pregen` (alias `/pregenerate`, op level 2 or permission `beichen.pregen`). Subcommands: `world`, `center`, `radius`, `shape`, `start`, `pause [world]`, `continue [world]`, `cancel [world]`, and `progress` (per-subcommand permissions `beichen.pregen.<subcommand>`).

`beichenmc.yml` exposes:

```yaml
beichen:
  pregen:
    shape: square                    # square | circle
    center-x: 0.0                    # blocks, finite and within the world limit
    center-z: 0.0
    radius: 0                        # blocks, 0 = choose before start; maximum 30000
    worker-threads: 1                # concurrency budget, 1..256
    chunks-per-tick: 4               # global new-request cap, 1..65536
    progress-interval-seconds: 10    # 0 = no automatic console reports
    resume-on-boot: false
    pause-at-players: 0              # pause at N or more online; 0 = never
```

`worker-threads` budgets four outstanding chunk probes per worker, capped by `world.gen_threads`, reusing the shared worldgen pool. Task state persists atomically under `<world>/pregen/tasks/`.

## Configuration files

Each setting has one authoritative file. Placing a key in the wrong file aborts startup with an error naming the right file.

| File | Holds | First boot | Subsequent boots |
|---|---|---|---|
| `server.properties` | Vanilla keys (`server-ip`, `server-port`, `online-mode`, `prevent-proxy-connections`, `motd`, `max-players`, `view-distance`, `difficulty`, `level-seed`, `allow-nether`, `spawn-protection`, `white-list`, `enable-rcon`, …). | auto-generated from defaults + profile seed (`online-mode=true` standalone, `false` behind Velocity) | source of truth; `/whitelist` writes back to it |
| `server.toml` *(optional)* | BeichenMC-only settings: `forwarding`, `profile`, `profiles_dir`, `plugins_dir`, `[rcon] bind`, `[db.<name>]`, `[region_jobs]`. | optional (defaults used if absent) | read at every boot if present |
| `beichenmc.yml` | Gameplay knobs: `base`, `paper-world`, `paper-global`, `spigot`, `bukkit`, `purpur`, `beichen`, and `worlds:` per-world overrides. | auto-generated from profile seed | source of truth; profile `.yml` seed ignored |
| `profiles/<name>.toml` *(optional)* | Custom feature toggles and `[world]` source/dimensions/datapacks (built-in embedded defaults exist for `vanilla`, `vanilla-generate`, and `survival`). | optional | read at every boot when present |
| `ops.toml` | Server operators. | created on first `/op` | managed by `/op` and `/deop` |
| `beichenmc-proxy.toml` / `velocity.toml` | Companion proxy routing, Java 1.20–26.3 (`beichen-via`), Bedrock (`[geyser]`), Auth/Limbo, Moderation, Anti-Bot, and modern forwarding settings. | copied from [`deploy/proxy/`](deploy/proxy/README.md) | read on boot (`SIGHUP` hot-reloads supported fields) |

Per-world overrides in `beichenmc.yml` use Bukkit world names (or `<namespace>_<path>` for custom dimensions) under `worlds:`:

```yaml
worlds:
  world_nether:
    spigot:
      item-despawn-rate: 300
    paper-world:
      environment:
        optimize-explosions: true
```

## Verification & Fuzzing

```bash
# EULA & hygiene audit (requires zero Java / zero Mojang assets)
cargo run -p beichen-vanilla-extract -- check-eula

# Fast in-process server integration suite, proxy suites, and full workspace tests (requires ./vanilla-data/)
cargo test -p beichen-testkit
cargo test -p beichen-proxy -p beichen-via -p beichen-geyser -p beichen-auth -p beichen-bans
cargo test --workspace

# Edge fuzzing (19 ASan libFuzzer targets: 9 server + 10 proxy, requires nightly + cargo-fuzz)
cargo xtask fuzz frame_decode 60
```

## License

BeichenMC (`crates/*`, `xtask`, WIT definitions, `crates/plugin-bindings`, `crates/plugin-fmt`, `crates/plugin-fixtures`, and the built-in proxy/Bedrock crates) is licensed under the **[MIT License](LICENSE)**.
Deployable WASM plugins live in separate standalone repositories outside `beichenmc`.
