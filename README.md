<p align="center">
  <img src="docs/assets/logo.svg" width="84" height="84" alt="BeichenMC logo">
</p>

<h1 align="center">BeichenMC <span lang="zh-Hans">北辰</span></h1>

<p align="center">
  A fast, MIT-licensed Minecraft: Java Edition 26.4 server built from scratch in Rust.
</p>

<p align="center">
  <a href="https://beichen.uhce.top">Website</a> ·
  <a href="https://beichen.uhce.top/downloads">Downloads</a> ·
  <a href="https://beichen.uhce.top/docs">Docs</a> ·
  <a href="https://beichen.uhce.top/plugins">27 Plugins</a> ·
  <a href="https://beichen.uhce.top/calculator">Calculator</a> ·
  <a href="https://github.com/beichenmc/beichenmc/discussions">Discussions</a>
</p>

<p align="center">
  <a href="https://beichen.uhce.top">
    <img src="docs/assets/world-preview.jpg" alt="Minecraft 26.4 gameplay running on BeichenMC" width="100%">
  </a>
</p>

BeichenMC runs without a JVM by default. On an [Intel Xeon Platinum 8268](#benchmarks-at-a-glance), it generated **98,596 Overworld chunks in 8 min 08 s** with **589.3 MiB peak memory**. It supports **native datapacks**, **27 free WebAssembly plugins**, an optional JVM bridge for **Paper plugins**, and a companion proxy for older Java clients.

## Running

Download the prebuilt binary for **Linux**, **Windows**, or **Linux ARM64** from the [downloads page](https://beichen.uhce.top/downloads) (or import the [Pterodactyl / Pelican egg](deploy/pterodactyl/egg-beichenmc.json)).

On Linux:

```sh
chmod +x beichenmc
./beichenmc --extract --accept-eula
./beichenmc nogui
```

On Windows (PowerShell):

```powershell
.\beichenmc-v0.4.2-windows-x86_64.exe --extract --accept-eula
.\beichenmc-v0.4.2-windows-x86_64.exe nogui
```

BeichenMC bundles zero Mojang files. The one-time `--extract --accept-eula` step downloads Mojang's official 26.4 server JAR and unpacks game tables locally into `./vanilla-data/` under the [Minecraft EULA](https://aka.ms/MinecraftEULA) (Java 25 is used only for this step; once `./vanilla-data/` exists, you can copy it anywhere and run BeichenMC with zero Java installed).

The [docs](https://beichen.uhce.top/docs) cover moving an existing Vanilla/Paper/Purpur world, `systemd`, hosting panels, plugins, and updating.

## What's included

- **`beichenmc` (Standalone Server)** — Minecraft: Java Edition 26.4 server with built-in Mojang `online-mode=true` auth (X25519 + HKDF-SHA256), multi-core mob ticking, fast `/pregen` world generation, live `/viewdistance` and `/mobcap` tuning, and Paper/Spigot/Purpur gameplay knobs in `beichenmc.yml`.
- **Full Native Datapack Support** — Drop standard folder or `.zip` datapacks into `<world>/datapacks/` for custom worldgen (biomes, dimensions, noise, structure templates), loot tables, predicates, item modifiers, functions/macros, recipes, tags, advancements, and enchantments — with `pack.mcmeta` `overlays`, `filter.block`, and live `/datapack` + `/reload`.
- **Paper Plugin Compatible (Optional JVM Bridge) + 27 Free WebAssembly Plugins** — Want to run existing **Paper / Spigot / Bukkit `.jar` plugins**? Enable the optional JVM bridge (`[native_plugins]` with `beichen-paper-bridge`, requires Java 25+) to run standard Paper `.jar` plugins directly on BeichenMC, even side-by-side with native plugins. Prefer zero-JVM performance? Drop any of our **27 free MIT-licensed WebAssembly (`.wasm`) plugins** (world editing, block rollback, regions, claims, permissions, essentials, menus, vanish, proximity voice, Discord) into `plugins/` — browse all 27 at [beichen.uhce.top/plugins](https://beichen.uhce.top/plugins).
- **`beichenmc-proxy` (Optional Edge Proxy)** — Native Rust proxy in this same repository adding **Java 1.20–26.4** multi-version support, Auth/Limbo, moderation, and anti-bot protection. See [`deploy/proxy/README.md`](deploy/proxy/README.md).

## Plugins: WebAssembly & Paper (`.jar`)

BeichenMC supports **two plugin paths side-by-side** in the same server:

```text
server/
├─ beichenmc
├─ server.toml
├─ plugins/           ← WebAssembly plugins (.wasm / .cwasm + optional .toml) — zero JVM
│  └─ native/         ← Optional Paper JVM bridge files (libbeichen_paper_bridge.so/.dll + 2 bridge JARs)
└─ paper-plugins/     ← Standard Paper / Spigot / Bukkit .jar plugins
```

- **Zero-JVM WebAssembly plugins (`plugins/`):** Drop any `.wasm` (or precompiled `.cwasm`) plugin + its `.toml` manifest into `plugins/` and start the server — no Java required.
- **Paper / Spigot / Bukkit `.jar` plugins (`paper-plugins/`):**
  1. Place the 3 **`beichen-paper-bridge`** files (`libbeichen_paper_bridge.so` on Linux or `beichen_paper_bridge.dll` on Windows, `paper-bridge.jar`, and `paper-bridge-agent.jar`) in `plugins/native/`. *(Prebuilt release binaries already include the native plugin host; if compiling from source, build with `--features native-plugins`.)*
  2. Enable the native plugin host in `server.toml`:
     ```toml
     [native_plugins]
     enabled = true
     ```
  3. Drop your `.jar` plugins into `paper-plugins/` (requires **Java 25+** on the host/container and `eula=true` in `eula.txt`).
  4. Restart `beichenmc`. On first boot with `.jar` files present, the bridge automatically downloads & patches Paper locally into `paper-bridge-cache/` and loads your `.jar` plugins alongside any `plugins/*.wasm` plugins.

> **Zero overhead when idle:** If `paper-plugins/` has no `.jar` files, `beichen-paper-bridge` automatically skips Paperclip and JVM startup completely (0 MB JVM RAM, 0 ms startup cost) until you drop a `.jar` in and restart. See [`docs/configuration.md`](docs/configuration.md#paper-plugin-compatibility-optional-jvm-bridge) for memory tuning (`paper-bridge.toml`) and 26.3↔26.4 cross-protocol mapping details.

## Benchmarks at a glance

On the same **Intel Xeon Platinum 8268** VM, BeichenMC generated a 98,596-chunk Overworld in **23.3% less wall time** than Paper. We timed one fresh process per engine through save and exit: BeichenMC’s offline generator versus a Paper server with an asynchronous generation plugin.

| Four generation workers | BeichenMC v0.4.2 | Paper 26.4 #67 (alpha) |
|---|---:|---:|
| Elapsed time | 488.34 s | 636.53 s |
| Chunks per second | 201.9 | 154.9 |
| Peak process memory | 589.3 MiB | 4,301.8 MiB |

For gameplay, four vCPUs ran the server and proxy. Two more ran 100 bots: 50 native Java 26.4 clients and 50 translated Java 1.21.11 clients. These are medians of three trials per engine.

| 100-client test | BeichenMC v0.4.2 | Paper 26.4 #67 (alpha) |
|---|---:|---:|
| Elapsed time for 2,600 ticks | 175.06 s | 775.68 s |
| Player-chunk views sent by tick 800 | 14,295 / 40,100 | 40,100 / 40,100 |
| Peak server memory | 3,389.1 MiB | 12,256.8 MiB |
| Client round trip, P50 / P99 | 104.97 / 204.62 ms | 0.76 / 913.04 ms |
| Arena tick, P50 / P99 | 26.94 / 47.64 ms | 17.36 / 790.39 ms |

**The same script produced different amounts of work.** Paper sent more terrain, tracked more entities and had lower median latency. BeichenMC finished sooner and had lower tail latency. Each engine generated its own terrain from the same seed and measured ticks at different boundaries. Neither held the 50 ms tick budget throughout.

[Method, all four phases and limitations](docs/perf/v0.4.2-xeon-benchmarks.md) · [Per-trial data](docs/perf/data/v0.4.2-xeon/results.json)

## Building from source

Compiling from source requires only a recent stable Rust toolchain — zero Java and zero Mojang assets needed to build:

```sh
cargo build -p beichen-server --release
./target/release/beichenmc --extract --accept-eula
./target/release/beichenmc nogui
```

To include the opt-in native plugin host (used by the optional Paper plugin JVM bridge), build with `--features native-plugins` (prebuilt release binaries include it; disabled until `[native_plugins] enabled = true` in `server.toml`).

To build the companion edge proxy or optional offline `.wasm` → `.cwasm` plugin precompiler:

```sh
cargo build --release -p beichen-proxy --bin beichenmc-proxy
cargo build --release -p beichen-plugin-compile
```

## Documentation

- [Admin Docs (Website)](https://beichen.uhce.top/docs) — setup, moving worlds, `systemd`, Pterodactyl/Pelican egg
- [`docs/configuration.md`](docs/configuration.md) — `server.properties`, `beichenmc.yml`, datapacks, Paper plugin JVM bridge, `/pregen`, `/viewdistance`, `/mobcap`, and full crate layout
- [`deploy/proxy/README.md`](deploy/proxy/README.md) — Java 1.20–26.4 companion edge proxy templates
- [`docs/plugin-api.md`](docs/plugin-api.md) — WebAssembly Plugin SDK reference
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — tick loop, parallel entity engine, and runtime data model
- [`SECURITY.md`](SECURITY.md) — security model, fuzzing suite, and vulnerability reporting
- [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md) — zero-asset Minecraft EULA compliance and `check-eula`

## Contributing & bug reports

If a mob, farm, redstone circuit, or command behaves differently from vanilla 26.4, please [open an issue](https://github.com/beichenmc/beichenmc/issues/new/choose) with steps to reproduce it — real-world parity reports are hugely helpful. For setup questions or ideas, join [GitHub Discussions](https://github.com/beichenmc/beichenmc/discussions).

## License

BeichenMC (`crates/*`, `xtask`, WIT definitions, guest SDK crates, and the built-in proxy crates) is licensed under the [MIT License](LICENSE). Third-party attributions are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

BeichenMC is an unofficial open-source project and is not approved by or associated with Mojang or Microsoft.
