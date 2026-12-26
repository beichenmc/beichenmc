# BeichenMC 北辰

<p align="center">
  <a href="https://beichen.uhce.top">Website</a> ·
  <a href="https://beichen.uhce.top/downloads">Downloads</a> ·
  <a href="https://beichen.uhce.top/docs">Docs</a> ·
  <a href="https://beichen.uhce.top/plugins">27 Plugins</a> ·
  <a href="https://beichen.uhce.top/tech">Tech &amp; Benchmarks</a> ·
  <a href="https://beichen.uhce.top/calculator">Calculator</a> ·
  <a href="https://github.com/beichenmc/beichenmc/discussions">Discussions</a>
</p>

**A Minecraft server, rewritten in Rust, now re-rewritten in [Blood](https://github.com/anomalyco/blood).**

[Download v1.0.0-alpha.1 for Linux x86-64](https://github.com/beichenmc/beichenmc/releases/tag/v1.0.0-alpha.1) · [Rust v0.5.8 downloads](https://github.com/beichenmc/beichenmc/releases/tag/v0.5.8)

This is the first Blood alpha for **Minecraft: Java Edition 26.4.1**. Test it on a copy of your world. The Linux archive includes the server, `xb_pregen` and 27 native plugins. It does not load Rust-era WASM binaries.

BeichenMC (`xbeichen`) is an open-source, MIT-licensed, pure-Blood (**`0.0.23`**) backend engine for Minecraft: Java Edition 26.4 / 26.4.1 (`protocol 778` / `779`). It runs behind the companion pure-Blood edge proxy **`beichenmc-proxy`** using **Velocity Modern Forwarding (v4, HMAC-SHA256)**, keeping TLS, authentication, cross-version protocol translation, and Bedrock crossplay outside the simulation loop.

The previous implementation is on [rust-v0.5](https://github.com/beichenmc/beichenmc/tree/rust-v0.5). The [proxy](https://github.com/beichenmc/beichenmc-proxy) and optional [Paper bridge](https://github.com/beichenmc/beichen-paper-bridge) are separate projects.

> **Pre-Alpha Toolchain Note:** Blood `0.0.23` is a **pre-alpha** compiler and runtime. Prebuilt Linux release tarballs (containing `xbeichen`, `xb_pregen`, and the 27 built-in MIT `.so` plugins) are published on GitHub Releases so operators can run BeichenMC without building from source. To build from source, install the pinned Blood `0.0.23` toolchain (see [Quickstart](#quickstart)).

---

## Highlights

- **Pure Blood `0.0.23` workspace (78 packages, 988/988 tests):** 44 core engine packages under `pkg/`, 30 plugin/mod packages under `plugins/` (27 built-in MIT plugins + 3 reference/demo packages), and 4 applications under `apps/` (`xbeichen`, `xb_pregen`, `xb_probe`, `xb_seedmap`).
- **Full Vanilla 26.4.1 worldgen & parity:** Multi-dimension Overworld, Nether, and End noise world generation (`--worldgen vanilla` / `--generator vanilla`), flat generator support, and **42/42 differential Vanilla oracles** verified via `apps/xb_probe`.
- **Enforced architecture (`tools/check-arch.sh` 4/4 gates):** Strict acyclic Tier 0–5 package DAG (270 edges, 0 cycles, 0 upward deps), mandatory `caps: []` across all 30 plugin/mod manifests, `<= 3,000` LOC hygiene gate (with ratcheted legacy allowlist), and zero-warning `blood lint` on `pkg/xb_server` and `pkg/xb_net`.
- **Capability-isolated hot-reload plugins (27 built-in MIT `.so` plugins):** Compiled against `pkg/xb_api` with `caps: []` so the Blood compiler statically forbids filesystem, network, process, environment, and unsafe access. Live `/xreload` runs over `std.hot` boxed state with 64-bit `ABI_SCHEMA_HASH` probing (`0x93C4A7457C255BC0`), `sigsetjmp` signal containment, **3-fault / 60s quarantine**, and an **8-revision auto-rollback ring**.
- **Pure-Blood Native Modding SDK (`.xbmod`):** Register custom items, blocks (Vanilla backing states), entities, recipes, and MC 26.4.1 data-driven synced registries with automatic merged SHA-1 server resource packs and typed `beichen:mod/<mod_id>` payload channels — zero JVM, zero Mixin, zero WebAssembly. See [docs/MODDING_GUIDE.md](docs/MODDING_GUIDE.md).
- **Data-oriented hot paths & formal checks:** `@derive(std.SoA)` columnar entity tables (`pkg/xb_entity`), `std.simd.f64x4` vectorized sweeps, `@budget(max_heap_allocs: 0)` zero-alloc hot paths, `verify` model checking on chunk persistence (`pkg/xb_world_sim`) and anti-dupe item conservation (`pkg/xb_menu`), and deterministic simulation tests (`SimHost`) + pure-Blood VM fuzzing.
- **Companion proxy (`beichenmc-proxy`):** Pure-Blood Java 1.20–26.4.1 (`763–779`) + native Bedrock 1.26.70 (`2225`/`2259`, RakNet v11 & NetherNet WebRTC) edge proxy backed by system **OpenSSL 3** (`libssl`/`libcrypto`). See [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md).
- **Optional Paper/Spigot/Bukkit JVM bridge (`beichen-paper-bridge`):** Separate **GPLv3-licensed** repository (`beichenmc/beichen-paper-bridge`) providing JDK 25 `java.lang.classfile` + FFM native plugin hosting. BeichenMC dispatches trusted native bridge calls unguarded (`HotLoader.invoke_unguarded`), allowing embedded HotSpot to run at **full C2 JIT speed** while untrusted Tier-B `.so` plugins remain inside the `sigsetjmp` fault guard.

---

## Benchmarks

Measured on **Intel Xeon Platinum 8268 @ 2.90 GHz** (`4` server cores pinned via `taskset -c 0-3`, client driver on cores `4-5`, Debian 13, `3` clean trials per suite, full Vanilla `26.4.1` worldgen on `seed=424242`, `vd=6`; Blood `0.0.23` `--release --opt 3 --lto full --pgo use=... --export-rt` `x86-64-v3` vs Rust `v0.5.11` `x86_64-v4` AVX-512 vs Vanilla `26.4.1` on Temurin JDK 25 `-Xms2048M -Xmx2048M`):

| Suite / Metric (3-Trial Medians) | **BeichenMC v1.0.0-alpha.1 (Blood `0.0.23` PGO+LTO)** | BeichenMC `rust-v0.5` (`v0.5.11`, AVX-512) | Vanilla `26.4.1` (JDK 25) |
|---|---:|---:|---:|
| **Server binary size** | **`25.56 MiB`** | `79.43 MiB` | `61.21 MiB` (`.jar`) |
| **Cold boot (`4c`) / Idle RSS** | `1,518 ms` / **`146.8 MiB`** | **`1,116 ms`** / `168.8 MiB` | `13,034 ms` / `1,412.9 MiB` |
| **Cold boot (`4c`) + 38 native `.so` plugins** | **`1,502 ms`** / **`153.2 MiB`** | — | — |
| **`mobs500` (500 zombies, 10s): MSPT mean / p99** | **`5.94 ms`** / **`8.87 ms`** | `9.60 ms` / `13.80 ms` | `22.00 ms` / `54.40 ms` |
| **`mobs500`: Chat RTT p99 / 10s CPU / Peak RAM** | **`4.53 ms`** / **`1.85 s`** / **`164.2 MiB`** | `10.36 ms` / `4.48 s` / `355.0 MiB` | `41.87 ms` / `23.10 s` / `1,918.8 MiB` |
| **`idle20` (20 players, `vd=6`): MSPT mean / 5s CPU / Peak RAM** | `10.90 ms` / **`1.33 s`** / **`370.3 MiB`** | **`8.40 ms`** / `1.48 s` / `687.0 MiB` | `20.80 ms` / `5.91 s` / `2,548.1 MiB` |
| **`stream20` (20 walking, 4s): New unique chunks (`0` dupes) / Peak RAM** | **`1,411`** (`+15.8%`) / **`393.2 MiB`** | `1,218` / `714.7 MiB` | `504` / `2,546.8 MiB` |
| **`stream20`: Sustained TPS / MSPT mean / Chat RTT p99** | `19.25` / `46.10 ms` / `33.77 ms` | **`19.98`** / **`22.60 ms`** / **`2.86 ms`** | `20.10` / `26.20 ms` / `89.07 ms` |
| **Vanilla `26.4.1` pregen (`4t` / `6t`, `729` ch): ch/s & Peak RSS** | **`187.9`** / **`245.9 ch/s`** (**`153.8 MiB`**) | `163.3` / `198.6 ch/s` (`535.3 MiB`) | — |

*Candid summary:* Blood `0.0.23` PGO+LTO uses **`1.8×–3.5×` less RAM**, ships a **`3.1×` smaller binary**, leads AVX-512 Rust by **`1.62×` MSPT / `2.42×` less CPU** on `mobs500`, **`+15.1%–23.8%`** on multi-threaded Vanilla `26.4.1` pregen, and **`+15.8%`** on strict 4s live chunk throughput; Rust `v0.5.11` still leads on `stream20` tick-thread headroom (`22.6 ms` vs `46.1 ms` MSPT) and `idle20` MSPT (`8.4 ms` vs `10.9 ms`, though Blood uses `10%` less CPU).

Methodology and reproducible harness (cold `boot`, 20-player VD=6 `stream20`, settled `idle20`, and 500-zombie `mobs500` on seed `424242` with `--generator vanilla`): [`tools/perf_v2_bench.py`](tools/perf_v2_bench.py).

```bash
python3 tools/perf_v2_bench.py --self-test
```

---

## Quickstart

Download the archive and `SHA256SUMS` from the [alpha release](https://github.com/beichenmc/beichenmc/releases/tag/v1.0.0-alpha.1). Install OpenSSL 3 and a JDK 25 for one-time extraction. Review the [Minecraft EULA](https://aka.ms/MinecraftEULA) before running the acceptance commands. For a local-only trial:

```sh
sha256sum -c SHA256SUMS
tar -xzf beichenmc-v1.0.0-alpha.1-linux-x86_64.tar.gz
cd beichenmc-v1.0.0-alpha.1-linux-x86_64
./xbeichen --extract --accept-eula --out ./vanilla-data
./xbeichen --accept-eula --bind 127.0.0.1 --vanilla-data ./vanilla-data --plugin-dir ./plugins
```

Keep the backend private. For public access, configure [the proxy and authenticated forwarding](docs/PROXY_SETUP.md). Load native libraries only from trusted sources.

## Build from source

### 1. Install Blood `0.0.23`

Install the pinned Blood `0.0.23` toolchain (or download a prebuilt release tarball from GitHub Releases):

Linux prerequisites: glibc 2.27+, Clang 16+, and a Haswell/Zen or newer CPU (set `BLOOD_CPU=generic` for older/mixed CPUs).

```bash
curl -fsSL https://github.com/anomalyco/blood/raw/v0.0.23/tools/install/install.sh -o /tmp/blood-install.sh
echo "efcfc001edd1fe2ca77705a0efbed7b780ce7efc7516ed6d64ec13699e1c6fc3  /tmp/blood-install.sh" | sha256sum -c -
sh /tmp/blood-install.sh --version 0.0.23
rm -f /tmp/blood-install.sh
export PATH="$HOME/.blood/bin:$PATH"
blood --version
```

### 2. Verify the workspace

```bash
export BLOOD_DB=/tmp/blood-db-xbeichen
blood pkg fetch
blood check --all-errors
./tools/check-arch.sh
./tools/check-eula.sh
python3 tools/pre_public_audit.py --repo .
blood test --all-reaching --skip-tag vanilla
```

### 3. Build the server & tools

Pass `--export-rt` when building `xbeichen` so hot-reloadable Tier-B `.so` plugins and `.xbmod` mods share the host Blood runtime:

```bash
mkdir -p dist
blood build --release --export-rt xbeichen.main -o ./dist/xbeichen
blood build --release xb_pregen.main -o ./dist/xb_pregen
blood build --release xb_probe.main -o ./dist/xb_probe
```

### 4. Extract local Vanilla 26.4 data & accept the EULA

BeichenMC ships **zero Mojang assets**. Before running with full Vanilla data, accept the [Minecraft EULA](https://aka.ms/MinecraftEULA) and extract data locally from your own server JAR:

```bash
./dist/xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/server.jar
blood test --all-reaching
```

At runtime, `xbeichen` enforces `<work-dir>/eula.txt` before opening any socket (or pass `--accept-eula`):

```bash
mkdir -p ./run
printf 'eula=true\n' > ./run/eula.txt
```

See [docs/EULA_COMPLIANCE.md](docs/EULA_COMPLIANCE.md) for full details.

### 5. Run behind `beichenmc-proxy`

```bash
openssl rand -hex 32 > ./run/forwarding.secret
chmod 600 ./run/forwarding.secret

./dist/xbeichen --bind 127.0.0.1 --port 25566 --work-dir ./run \
  --world-dir ./run/world --vanilla-data ./vanilla-data --worldgen vanilla \
  --forwarding modern --velocity-secret-file ./run/forwarding.secret --view-distance 6
```

See [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md) for the matching `beichenmc-proxy` configuration, OpenSSL 3 notes, and the complete CLI flag reference.

---

## Documentation

| Document | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Tier 0–5 DAG, `xb_server` domain layout, architectural gates, guarded vs unguarded dispatch |
| [docs/PLUGIN_GUIDE.md](docs/PLUGIN_GUIDE.md) | Tier-A/Tier-B plugins, `ABI_SCHEMA_HASH`, quarantine/rollback, `SimHost`, all 27 MIT plugins |
| [docs/MODDING_GUIDE.md](docs/MODDING_GUIDE.md) | `.xbmod` bundles, custom items/blocks/entities, synced registries, SHA-1 resource packs |
| [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md) | Pure-Blood `beichenmc-proxy`, Java/Bedrock crossplay, OpenSSL 3 crypto, CLI & RCON |
| [docs/EULA_COMPLIANCE.md](docs/EULA_COMPLIANCE.md) | Zero-Mojang-assets policy, local `--extract` workflow, runtime `eula.txt` gate |
| [CHANGELOG.md](CHANGELOG.md) | Release notes for `v1.0.0-alpha.1` and `rust-v0.5` history pointer |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to help (issues, not pull requests), plus setup and required checks for collaborators and forks |
| [SECURITY.md](SECURITY.md) | Supported versions, private vulnerability reporting, threat model & toolchain notes |

---

## Workspace Layout

```text
xbeichen/
├─ workspace.blood         # Workspace manifest (pkg/*, plugins/*, apps/*)
├─ LICENSE                 # MIT License
├─ apps/
│  ├─ xbeichen/            # MC 26.4/26.4.1 server binary entrypoint & CLI
│  ├─ xb_pregen/           # Parallel/headless Vanilla chunk pregenerator
│  ├─ xb_probe/            # Offline differential Vanilla oracle probe (42/42)
│  └─ xb_seedmap/          # Biome/slime/worldgen seed map CLI
├─ pkg/                    # 44 core pure-Blood engine packages (see docs/ARCHITECTURE.md)
├─ plugins/                # 30 packages: 27 built-in MIT plugins + 3 reference/demo packages
├─ docs/                   # Architecture, plugin, modding, proxy, and EULA docs
└─ tools/
   ├─ check-arch.sh        # 4-gate architecture checker (DAG, caps, LOC, blood lint)
   ├─ check-eula.sh        # EULA, license, and clean-room hygiene gate
   ├─ pre_public_audit.py  # Automated open-source pre-publish auditor
   ├─ perf_v2_bench.py     # Unified benchmark harness (boot, stream20, idle20, mobs500)
   └─ *_e2e.py             # End-to-end and differential parity suites
```

---

## License, EULA & Clean-Room Notice

- **License:** `xbeichen` and `beichenmc-proxy` are released under the [MIT License](LICENSE) (`Copyright (c) 2026 XBeichen Contributors`). The optional JVM/Paper plugin bridge ([`beichen-paper-bridge`](https://github.com/beichenmc/beichen-paper-bridge)) lives in a **separate GPLv3-licensed repository** and is not linked into or distributed with this MIT workspace.
- **Minecraft EULA:** This repository contains **zero Mojang assets, JARs, class files, NBT blobs, region files, or extracted `vanilla-data/`**. Operators must agree to Mojang's [Minecraft EULA](https://aka.ms/MinecraftEULA) before running or extracting data.
- **Clean-room engineering:** BeichenMC is independently implemented from public wire/format specifications and black-box behavioral parity tests, with zero third-party proprietary assets.
- **Not affiliated with Mojang or Microsoft.** "Minecraft" is a trademark of Mojang Synergies AB.
