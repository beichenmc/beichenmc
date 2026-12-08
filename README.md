<p align="center">
  <img src="docs/assets/logo.svg" width="84" height="84" alt="BeichenMC logo">
</p>

<h1 align="center">BeichenMC <span lang="zh-Hans">北辰</span></h1>

<p align="center">
  A fast, MIT-licensed Minecraft: Java Edition 26.3 server built from scratch in Rust.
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
    <img src="docs/assets/world-preview.jpg" alt="Minecraft 26.3 gameplay running on BeichenMC" width="100%">
  </a>
</p>

BeichenMC starts an existing survival world in under half a second, runs 50 players in ~400 MB of RAM with zero JVM garbage-collector pauses, and spreads mob AI across all your CPU cores. Drop it in an empty folder for a standalone server — or pair it with the built-in proxy and 27 free WebAssembly plugins when you need more.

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
.\beichenmc-v0.2.4-windows-x86_64.exe --extract --accept-eula
.\beichenmc-v0.2.4-windows-x86_64.exe nogui
```

BeichenMC bundles zero Mojang files. The one-time `--extract --accept-eula` step downloads Mojang's official 26.3 server JAR and unpacks game tables locally into `./vanilla-data/` under the [Minecraft EULA](https://aka.ms/MinecraftEULA) (Java 25 is used only for this step; once `./vanilla-data/` exists, you can copy it anywhere and run BeichenMC with zero Java installed).

The [docs](https://beichen.uhce.top/docs) cover moving an existing Vanilla/Paper/Purpur world, `systemd`, hosting panels, plugins, and updating.

## What's included

- **`beichenmc` (Standalone Server)** — Minecraft: Java Edition 26.3 server with built-in Mojang `online-mode=true` auth, multi-core mob ticking, fast `/pregen` world generation, and Paper/Spigot/Purpur gameplay knobs in `beichenmc.yml`.
- **`beichenmc-proxy` (Optional Edge Proxy)** — Native Rust proxy in this same repository adding **Java 1.20–26.3** support, **Bedrock Edition** cross-play, Auth/Limbo, moderation, and anti-bot protection. See [`deploy/proxy/README.md`](deploy/proxy/README.md).
- **27 Free MIT Plugins** — Java `.jar` plugins don't run without a JVM; instead, plugins compile to sandboxed WebAssembly (`.wasm`) files that drop into `plugins/`. Browse all 27 ready-to-use plugins (world editing, block rollback, regions, claims, permissions, essentials, menus, vanish, proximity voice, Discord) at [beichen.uhce.top/plugins](https://beichen.uhce.top/plugins).

## Benchmarks at a glance

Measured side by side against tuned Purpur 26.3 (Aikar G1GC, Ryzen 9 5900XT, 8 pinned threads — full methodology and raw traces in [`docs/perf/v0.2.0-benchmarks.md`](docs/perf/v0.2.0-benchmarks.md)):

| Workload | Purpur 26.3 | BeichenMC | Result |
|---|---:|---:|---|
| Warm startup | 37.55 s | **0.38–0.45 s** | **~83× faster boot**, 153 MB idle RAM |
| 50 walking players | 5.55 ms / 80.2% CPU | **3.63 ms / 21.9% CPU** | **1.5× faster ticks**, **3.7× less CPU**, 399 MB RAM |
| 30 melee PvP players | 6.92 ms / 52.2% CPU | **2.71 ms / 17.1% CPU** | **2.6× faster ticks**, **3.1× less CPU**, 329 MB RAM |
| 50 players + ~8,000 mobs | 190.3 ms (5.3 TPS) / 4,910 MB | **53.95 ms (18.6 TPS) / 2,712 MB** | **3.5× faster ticks**, **45% less RAM** |

## Building from source

Compiling from source requires only a recent stable Rust toolchain — zero Java and zero Mojang assets needed to build:

```sh
cargo build -p beichen-server --release
./target/release/beichenmc --extract --accept-eula
./target/release/beichenmc nogui
```

To build the companion edge proxy or optional offline `.wasm` → `.cwasm` plugin precompiler:

```sh
cargo build --release -p beichen-proxy --bin beichenmc-proxy
cargo build --release -p beichen-plugin-compile
```

## Documentation

- [Admin Docs (Website)](https://beichen.uhce.top/docs) — setup, moving worlds, `systemd`, Pterodactyl/Pelican egg
- [`docs/configuration.md`](docs/configuration.md) — `server.properties`, `beichenmc.yml`, `/pregen`, console options, and full crate layout
- [`deploy/proxy/README.md`](deploy/proxy/README.md) — Java 1.20–26.3 & Bedrock proxy templates
- [`docs/plugin-api.md`](docs/plugin-api.md) — WebAssembly Plugin SDK reference
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — tick loop, parallel entity engine, and runtime data model
- [`SECURITY.md`](SECURITY.md) — security model, fuzzing suite, and vulnerability reporting
- [`docs/EULA_COMPLIANCE.md`](docs/EULA_COMPLIANCE.md) — zero-asset Minecraft EULA compliance and `check-eula`

## Contributing & bug reports

If a mob, farm, redstone circuit, or command behaves differently from vanilla 26.3, please [open an issue](https://github.com/beichenmc/beichenmc/issues/new/choose) with steps to reproduce it — real-world parity reports are hugely helpful. For setup questions or ideas, join [GitHub Discussions](https://github.com/beichenmc/beichenmc/discussions).

## License

BeichenMC (`crates/*`, `xtask`, WIT definitions, guest SDK crates, and the built-in proxy/Bedrock crates) is licensed under the [MIT License](LICENSE). Third-party attributions are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

BeichenMC is an unofficial open-source project and is not approved by or associated with Mojang or Microsoft.
