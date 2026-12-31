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

[Alpha release downloads](https://github.com/beichenmc/beichenmc/releases/tag/v1.0.0-alpha.10) · [Archived Rust v0.5.8](https://github.com/beichenmc/beichenmc/releases/tag/v0.5.8)

This Blood alpha targets **Minecraft: Java Edition 26.4.1** (protocol `779`). Use a disposable local world. It is not a production or migration build, and full Vanilla parity is not established. The standalone launcher generates a protocol `779` proxy configuration; a separately configured proxy may have a different backend default.

The Linux x86_64 and ARM64 playtest archives each contain `xbeichen`, `xbeichen_proxy`, `xb_pregen`, the `beichenmc` and `beichenmc-geyser` launchers and 14 optional MIT plugins. Linux and Windows staging scripts support both the priority (14) and full (27) plugin sets. The archive header lists the actual contents. Do not mix native plugins from different releases or CPU architectures, or load Rust-era WASM binaries.

> **One archive, three launch modes:** `./beichenmc --standalone` (default unless `BEICHEN_EDGE_GATE=0`) supervises `xbeichen_proxy` and a loopback-only `xbeichen`. Use `./beichenmc --proxy` and `./beichenmc --backend` to `exec` either binary directly with its native CLI.

BeichenMC (`xbeichen`) and its companion edge proxy (`xbeichen_proxy`) live in the **same pure-Blood (`0.0.28`) MIT workspace** — there is **no dependency on the old Rust repository, a separate proxy repository, or `beichen-vanilla-extract`**. `xbeichen` runs behind `xbeichen_proxy` using **Velocity Modern Forwarding (v1–v4, HMAC-SHA256)** over IPv4 loopback or a private network, keeping TLS, Mojang authentication, and optional cross-version Java translation outside the simulation loop. **Bedrock crossplay is not native**: use the real Java GeyserMC add-on documented in [`docs/GEYSER.md`](docs/GEYSER.md).

Archived Rust history remains on [rust-v0.5](https://github.com/beichenmc/beichenmc/tree/rust-v0.5) for reference only. The optional [Paper bridge](https://github.com/beichenmc/beichen-paper-bridge) is a separate GPLv3 project.

> **Pre-Alpha Toolchain Note:** Blood `0.0.28` is a **pre-alpha** compiler and runtime. Prebuilt Linux release tarballs are published on GitHub Releases so operators can run BeichenMC without building from source. To build from source, install the pinned Blood `0.0.28` toolchain (see [Build from source](#build-from-source)).

---

## Highlights

- **Pure Blood `0.0.28` unified workspace:** 86 packages total — 48 engine/proxy packages under `pkg/`, 30 plugin/mod packages under `plugins/` (27 built-in MIT plugins + 3 reference/demo packages), and 8 apps under `apps/` (`xbeichen`, `xbeichen_proxy`, `xb_pregen`, `xb_probe`, `xb_seedmap`, `fuzz_codecs`, `xb_plugin_smoke`, `xb_replay_fixtures`). *(Pre-merge backend baseline recorded `78` packages and `988/988` tests; the combined backend+proxy workspace has **not** been re-run here.)*
- **Vanilla 26.4.1 worldgen & differential checks:** Multi-dimension Overworld, Nether, and End noise world generation (`--worldgen vanilla` / `--generator vanilla`), flat generator support, and `apps/xb_probe` differential checks (`42/42` recorded on the pre-merge backend). Full Vanilla 26.4.1 gameplay/protocol parity is **not** claimed.
- **Architecture gate (`tools/check-arch.sh`):** Strict acyclic Tier 0–5 package DAG across all workspace packages (including `xb_ossl`, `xb_via`, `xb_proxy_addons`, `xb_proxy_core`, and `xbeichen_proxy` in `TIER_MAP`; `270` edges, `0` cycles, `0` upward deps recorded on the pre-merge backend baseline), mandatory `caps: []` across all 30 plugin/mod manifests, `<= 3,000` LOC hygiene gate (with ratcheted legacy allowlist), zero-warning `blood lint` on `pkg/xb_server`, `pkg/xb_net`, `pkg/xb_ossl`, `pkg/xb_proxy_addons`, `pkg/xb_via`, `pkg/xb_proxy_core`, and `apps/xbeichen_proxy`, and FFI, leaf, and Java-only proxy contract checks.
- **Capability-isolated hot-reload plugins (full 27 vs priority 14 / 13 deferred):** Compiled against `pkg/xb_api` with `caps: []` so the Blood compiler statically forbids filesystem, network, process, environment, and unsafe access. Source checkouts contain all **27** built-in MIT plugins; Linux `tools/stage_release.sh` defaults to `--plugin-set full` (**27** `.so` plugins), while Windows `tools/stage_release.ps1` defaults to `-PluginSet priority` (**14** Tier-1 `.dll` plugins, **13** deferred and not shipped). Priority bundles on either platform ship **14** and omit the **13** deferred plugins; packaged archives carry a generated header in `README.md` matching the staged plugin set. **None are enabled by default** — opt in with `--plugin-dir`, `server.toml` `plugins_dir`, or repeatable `--plugin <name=path.so>`. Live `/xreload` runs over `std.hot` boxed state with 64-bit `ABI_SCHEMA_HASH` probing (`0xEC1469A00FE4AB28`), `sigsetjmp` signal containment, **3-fault / 60s quarantine**, and an **8-revision auto-rollback ring**.
- **Pure-Blood Native Modding SDK (`.xbmod`):** Register custom items, blocks (Vanilla backing states), entities, recipes, and MC 26.4.1 data-driven synced registries with automatic merged SHA-1 server resource packs and typed `beichen:mod/<mod_id>` payload channels — zero JVM, zero Mixin, zero WebAssembly. See [docs/MODDING_GUIDE.md](docs/MODDING_GUIDE.md).
- **Data-oriented hot paths & formal checks:** `@derive(std.SoA)` columnar entity tables (`pkg/xb_entity`), `std.simd.f64x4` vectorized sweeps, `@budget(max_heap_allocs: 0)` zero-alloc hot paths, `verify` model checking on chunk persistence (`pkg/xb_world_sim`) and anti-dupe item conservation (`pkg/xb_menu`), and deterministic simulation tests (`SimHost`) + pure-Blood VM fuzzing.
- **Same-repo edge proxy (`apps/xbeichen_proxy`):** Pure-Blood Velocity-compatible edge proxy (`pkg/xb_proxy_core`, `pkg/xb_proxy_addons`, `pkg/xb_via`, `pkg/xb_ossl`) backed by statically linked **AWS-LC**, Velocity Modern Forwarding (`v1–v4`, HMAC-SHA256), and optional `BVIA0002` Java `763–779` translation (16-version archives are identity-extended for `779`). **No native Bedrock/Geyser bridge** — use the real Java GeyserMC add-on ([`docs/GEYSER.md`](docs/GEYSER.md)). See [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md).
- **Optional Paper/Spigot/Bukkit JVM bridge (`beichen-paper-bridge`):** Separate **GPLv3-licensed** repository (`beichenmc/beichen-paper-bridge`) providing JDK 25 `java.lang.classfile` + FFM native plugin hosting. BeichenMC dispatches trusted native bridge calls unguarded (`HotLoader.invoke_unguarded`), allowing embedded HotSpot to run at **full C2 JIT speed** while untrusted Tier-B `.so` plugins remain inside the `sigsetjmp` fault guard.

---

## Benchmarks

*Scope note:* These historical numbers were measured on the **pre-merge `xbeichen` backend** only (not re-run on the combined backend+proxy workspace, and excluding `xbeichen_proxy`).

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

Methodology and reproducible harness (cold `boot`, 20-player VD=6 `stream20`, settled `idle20`, and 500-zombie `mobs500` on seed `424242` with `--generator vanilla`): `tools/perf_v2_bench.py` (source repository only; not included in the release archive).

```bash
python3 tools/perf_v2_bench.py --self-test
```

---

## Quickstart

Download the matching archive and checksum from the [alpha release](https://github.com/beichenmc/beichenmc/releases/tag/v1.0.0-alpha.10) into a new private directory. Use an unprivileged account. The prebuilt binaries require **glibc 2.38+**, **Bash 5.1+**, a current system CA trust store and **JDK 25+** for one-time local extraction.

> **Explicit Preexisting Agreement Required:** Before extracting Mojang data or starting BeichenMC, you must **already** have read and agreed to the [Minecraft EULA](https://aka.ms/MinecraftEULA). Nothing in this repository, the launchers, or the release archive auto-accepts it. On first run without `eula=true` in `<work-dir>/eula.txt` (or explicit `--accept-eula`), `./beichenmc --standalone` writes `eula=false` and exits `2` without generating `forwarding.secret`/`proxy.toml` or starting either process. `xbeichen` and `xbeichen_proxy` enforce their own `eula.txt` gates independently when run directly (or via `--backend` / `--proxy`).

### Unified Local Launch (`./beichenmc --standalone`, default)

Verify the archive before unpacking it. Use `--work-dir DIR` to relocate `eula.txt`, `forwarding.secret`, `proxy.toml`, and the default `vanilla-data/` together; otherwise they live in the current directory.

```sh
case "$(uname -m)" in
  x86_64)  arch=linux-x86_64; sums=SHA256SUMS ;;
  aarch64) arch=linux-arm64;  sums=SHA256SUMS-linux-arm64 ;;
  *) echo "Unsupported CPU" >&2; exit 1 ;;
esac
bundle="beichenmc-v1.0.0-alpha.10-$arch"
sha256sum --strict --check "$sums" &&
tar -xzf "$bundle.tar.gz" &&
cd "$bundle" || exit 1
./xbeichen --version

# 1. Record your preexisting agreement (do this ONLY if you agree to https://aka.ms/MinecraftEULA):
printf 'eula=true\n' > ./eula.txt

# 2. Extract MC 26.4.1 runtime data locally (requires JDK 25+ and explicit --accept-eula):
./xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/your/server.jar

# 3. Run a fresh local playtest. Keep the explicit loopback bind.
./beichenmc --standalone --bind 127.0.0.1 --online-mode false
```

Connect from Java Edition 26.4.1 on the same machine at `127.0.0.1:25565`. Offline mode does not authenticate players. Do not expose it to other machines. Stop with Ctrl+C.

- **Standalone defaults:** `--work-dir .`, `--vanilla-data <work-dir>/vanilla-data`, `--bind 0.0.0.0`, `--port 25565`, `--backend-port 25566`, `--online-mode true` (`false` is allowed only with `--bind 127.0.0.1`). Without `--world-dir` / `--worldgen`, `xbeichen` defaults to in-memory `flat` terrain.
- **Generated files on first accepted run:** `0600` `<work-dir>/forwarding.secret` and `0600` `<work-dir>/proxy.toml` (with `player-info-forwarding-mode = "modern"`, `default-backend-protocol = 779`, `[via.backend-protocols] standalone = 779`, `[auth].mode = "disabled"`, and `[bans]`, `[skins]`, `[luckperms]`, `[antibot]`, `[limbo]`, `[telemetry].tcp-info-enabled` disabled). Pass `--proxy-config FILE` to use an existing operator-owned proxy config (never overwritten; if outside `--work-dir`, it needs its own `eula.txt` beside `FILE` or explicit `--accept-eula`). Pass `--config FILE` for an optional `server.toml`.
- **Loopback-only local test without Mojang auth:** `./beichenmc --standalone --bind 127.0.0.1 --online-mode false -- --world-dir ./world --worldgen vanilla`.
- **Preflight & signals:** `./beichenmc --standalone --check-config` validates existing `eula.txt`, `forwarding.secret`, `proxy.toml`, and `BEICHEN_STANDALONE_*` settings read-only without mutating disk (including an external `--proxy-config`'s adjacent `eula.txt`, refusing missing, `eula=false`, or symlinked `eula.txt`). In standalone supervision, `SIGTERM`/`SIGINT` stop both processes and exit `0`, `SIGHUP` reloads the proxy, and `SIGUSR2` forwards restart to the backend. On any unexpected child loss (proxy or backend, including exiting `0` after ready, early exit, or readiness timeout), the supervisor stops the other process, reaps both, and exits nonzero with **no auto-restart** (`BEICHEN_GATE_BACKEND_RESPAWN=1` is rejected).
- **Passthrough safety:** Flags after `--` go to `xbeichen` and reject bind/port/forwarding/secret/online/work-dir/config/proxy-config/vanilla-data/accept-eula/role/extract flags and `--rcon-password`.

### Shipped Plugins (Full 27 vs Priority 14, opt-in only)

Source checkouts include all **27** built-in MIT plugins. Check the manifest header prepended to a downloaded archive's `README.md` to confirm which set it carries: Linux `tools/stage_release.sh` defaults to `--plugin-set full` (**27** `.so` files, **0** deferred), while Windows `tools/stage_release.ps1` defaults to `-PluginSet priority` (**14** Tier-1 `.dll` files, **13** deferred). Either script can build `full` (**27**) or `priority` (**14**):

- **Priority release shipped (`14`, `--plugin-set priority`):** `xb_perms`, `xb_cmdhide`, `xb_vanish`, `xb_invwatch`, `xb_invrollback`, `xb_blocklog`, `xb_builder`, `xb_voice`, `xb_chat`, `xb_chatcolor`, `xb_anvilcolors`, `xb_startcommands`, `xb_feather`, `xb_sit`.
- **Deferred in priority release (`13`, not shipped with `--plugin-set priority`):** `xb_basics`, `xb_teams`, `xb_tab`, `xb_worlds`, `xb_npcs`, `xb_menus`, `xb_customcmd`, `xb_combattag`, `xb_regions`, `xb_claims`, `xb_holograms`, `xb_graves`, `xb_discordbridge`.

**None are auto-enabled or auto-loaded** (`ServerConfig.default().plugin_dir` is unset and `--standalone` does not pass `--plugin-dir`). Load only trusted libraries:

- **Enable all plugins in `./plugins`:** append `-- --plugin-dir ./plugins` to `./beichenmc --standalone`, pass `--plugin-dir ./plugins` to `--backend` / `./xbeichen`, or set `plugins_dir = "plugins"` in `server.toml` (plural key, resolved relative to `work_dir` unless absolute).
- **Enable specific plugins:** repeat `--plugin <name>=./plugins/<name>.so`, e.g. `./beichenmc --standalone -- --plugin xb_sit=./plugins/xb_sit.so` (or `--plugin xb_sit=./plugins/xb_sit.so` on direct/`--backend`).
- **Runtime RCON load:** `xload <name> <path.so>` loads a single `.so` (confined to `plugin_dir` when set, or `<work_dir>/plugins` by default).

### Split Role & Direct Core Paths

Use split roles when running `xbeichen_proxy` and `xbeichen` independently (separate hosts, custom proxy config, or external Velocity). Unlike `--standalone`, `--backend` and `--proxy` simply `exec` the adjacent binary with its native CLI, no supervision, and no generated `forwarding.secret`/`proxy.toml`. Before `exec`, `./beichenmc --backend` and `./beichenmc --proxy` (including `--proxy --check-config`) preflight the effective `eula.txt` read-only and refuse missing, `eula=false`, unreadable, or symlinked `eula.txt` (exit `2`) with no operator writes, while preserving `--help`, explicit `--accept-eula` (plus `BEICHEN_ACCEPT_EULA` for `--proxy`), and config/extract modes:

- **Split backend + proxy** (consistent `./backend`, `./proxy`, and shared `./vanilla-data`; note `xbeichen_proxy`'s stock defaults are `online-mode = false` and `via.default-backend-protocol = 778`, so set `online-mode = true` and `779` for a 26.4.1 backend or generate with `--generate-gate-config`):

  ```sh
  mkdir -p ./backend ./proxy
  # Only after agreeing to https://aka.ms/MinecraftEULA:
  printf 'eula=true\n' > ./backend/eula.txt
  printf 'eula=true\n' > ./proxy/eula.txt
  od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > ./backend/forwarding.secret
  cp ./backend/forwarding.secret ./proxy/forwarding.secret
  chmod 600 ./backend/forwarding.secret ./proxy/forwarding.secret

  ./beichenmc --backend --work-dir ./backend --bind 127.0.0.1 --port 25566 \
    --forwarding modern --velocity-secret-file ./backend/forwarding.secret \
    --online-mode false --vanilla-data ./vanilla-data --world-dir ./backend/world --worldgen vanilla

  # In another terminal, once ./proxy/proxy.toml is configured (see docs/PROXY_SETUP.md):
  ./beichenmc --proxy --config ./proxy/proxy.toml --data-dir ./vanilla-data --check-config
  ./beichenmc --proxy --config ./proxy/proxy.toml --data-dir ./vanilla-data
  ```

- **Direct core (loopback-only dev test, no proxy):** default `--work-dir .`, `--bind 127.0.0.1`, `--port 25565`, `--forwarding none`, `world_dir` unset (in-memory), RCON disabled on `127.0.0.1`, `plugin_dir` unset. Never expose directly without a proxy:

  ```sh
  mkdir -p ./backend
  # Only after agreeing to https://aka.ms/MinecraftEULA:
  printf 'eula=true\n' > ./backend/eula.txt
  ./xbeichen --work-dir ./backend --bind 127.0.0.1 --port 25566 \
    --vanilla-data ./vanilla-data --world-dir ./backend/world --worldgen vanilla --forwarding none
  ```

### Optional Separate Java Geyser (Bedrock)

No native Bedrock bridge or Geyser JAR is bundled or downloaded. If you want Bedrock players with Java accounts, place your own regular, non-symlink/reparse `Geyser-Standalone.jar` (`PK0304` magic) and `config.yml` (valid UTF-8, nonempty YAML mapping) in a dedicated directory (for example `./geyser`), point Geyser at the proxy listener (`127.0.0.1:25565`, never backend `25566`), and launch it separately.

**Launcher prerequisites:**
- **Java 21+** (default `java` on `PATH`, or pass `--java /path/to/java`).
- **Python 3 with PyYAML** in isolated mode (`-I`; **`PATH` is not searched for Python**):
  - **Linux (`./beichenmc-geyser`):** `/usr/bin/python3` or `/usr/local/bin/python3`.
  - **Windows (`beichenmc-geyser.cmd` / `beichenmc-geyser.ps1`):** PowerShell 7+, plus `%SystemRoot%\py.exe` (`-3 -I`), `%ProgramFiles%\Python3*\python.exe`, `%ProgramFiles(x86)%\Python3*\python.exe`, or `%LocalAppData%\Programs\Python\Python3*\python.exe`.
- Missing or invalid inputs exit `2` without downloading or modifying any file.

```sh
./beichenmc-geyser --work-dir ./geyser
```

Pass `--java /path/to/java` to choose a specific Java executable. For Bedrock accounts without Java accounts (Velocity + Geyser + Floodgate replacing the bundled gateway), see [`docs/GEYSER.md`](docs/GEYSER.md).

**Operator runtime data** is never committed or bundled: `vanilla-data/` is extracted locally by `./xbeichen --extract`, while `via/mappings.bin.zlib` (needed only when client and backend Java protocols differ), `auth-registries.bin` (needed only for `[auth].mode = "hybrid"` or `"offline"`), and optional `permissions.json`, `punishments.json`, `skins.json`, and `server-icon.png` are supplied separately by the operator. See [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md) for full topology, configuration, and security details.

## Build from source

### 1. Install Blood `0.0.28`

Install the pinned Blood `0.0.28` toolchain (or download a prebuilt release tarball from GitHub Releases):

Linux prerequisites (`linux-x86_64` and `linux-arm64`; `linux-aarch64` is canonicalized to `linux-arm64`): glibc 2.27+, Clang 16+, `curl`, `tar`, `gzip`, a current CA bundle, and a Haswell/Zen or newer CPU on x86-64 or Armv8.2+dot-product on arm64 (set `BLOOD_CPU=generic` for portable binaries).

```bash
curl -fsSL https://github.com/anomalyco/blood/raw/v0.0.28/tools/install/install.sh -o /tmp/blood-install.sh
echo "29e42b571c5a519500dd65a94a285d20ade25f9a953f78c935f139309b526251  /tmp/blood-install.sh" | sha256sum -c -
sh /tmp/blood-install.sh --version 0.0.28
rm -f /tmp/blood-install.sh
export PATH="$HOME/.blood/bin:$PATH"
blood --version
```

### 2. Verify the workspace

`blood pkg fetch` verifies and caches the pinned AWS-LC 5.19.0-1 archive for the build machine. For offline cross-builds, first populate the package cache on the target architecture and copy the matching verified `native/<sha256>` directory into the build machine's `BLOOD_PKG_CACHE`. Keep both target directories. The runtime does not need system OpenSSL libraries.

```bash
export BLOOD_DB=/tmp/blood-db-xbeichen
blood pkg fetch
blood check --all-errors
./tools/check-arch.sh
./tools/check-eula.sh
python3 tools/pre_public_audit.py --repo .
blood test --all-reaching --skip-tag vanilla
```

### 3. Build the server, proxy & tools

Pass `--export-rt` when building `xbeichen` so hot-reloadable Tier-B `.so` plugins and `.xbmod` mods share the host Blood runtime:

```bash
mkdir -p dist
blood build --release --export-rt xbeichen.main -o ./dist/xbeichen
blood build --release xbeichen_proxy.main -o ./dist/xbeichen_proxy
blood build --release xb_pregen.main -o ./dist/xb_pregen
blood build --release xb_probe.main -o ./dist/xb_probe
```

For a portable Linux archive, use the release lab instead of packaging an ordinary developer build. It needs CMake, Ninja, Clang, Python 3 and the Blood developer tools. It rebuilds AWS-LC 5.19.0 from pinned source with the verified 5.19.0-1 symbol headers, generic CPU flags and no assembly. This avoids dispatched instructions and build paths in the upstream binaries without modifying the package cache. The packaged `LICENSE` includes AWS-LC's license and notice.

```bash
export BLOOD_PKG_CACHE="$HOME/.cache/beichenmc/pkgs"
./tools/portable_lab/run_portable_lab.sh --mode build --version v1.0.0-alpha.10 \
  --plugin-set priority --profile awslc --out "$PWD/dist/portable"
```

For offline staging, populate this cache first and set `AWSLC_SOURCE_ARCHIVE` to the original source tarball. The lab verifies its SHA-256. `priority` packages 14 plugins; `full` packages all 27. The `awslc` profile retains the raw strict results and accepts only the proxy's verified Mojang profile API path as a false positive. `--profile strict` also requires the upstream checker to exit successfully. On Windows, `tools/stage_release.ps1` defaults to `-PluginSet priority` and accepts `-PluginSet full`.

### Windows Native Build & Launchers (Unverified)

Windows native builds are **unverified** in this repository — no native Windows build, plugin `.dll` load, or runtime run has been verified here. Blood `0.x` on Windows 10/11 x86-64-v3 is experimental and requires **PowerShell 7**, **Clang 16+**, **`lld-link`**, **MSVC C++ Build Tools**, and the **Windows SDK**. The Bash launchers (`beichenmc`, `beichenmc-geyser`) are Linux-only; `deploy/release/` includes PowerShell 7+ / `.cmd` Windows launcher pairs (`beichenmc.cmd`/`beichenmc.ps1` and `beichenmc-geyser.cmd`/`beichenmc-geyser.ps1`) supporting the same roles (`--standalone` default unless `BEICHEN_EDGE_GATE=0`, `--backend`, `--proxy`), adjacent `.exe` resolution, and Job Object shutdown (`Ctrl+C`/`SIGTERM` stop both; named events `Local\BeichenMC.Reload.<PID>` and `Local\BeichenMC.RestartBackend.<PID>`). You can also invoke the binaries directly:

```powershell
New-Item -ItemType Directory -Force -Path .\dist | Out-Null
blood build --release --export-rt xbeichen.main -o .\dist\xbeichen.exe
blood build --release xbeichen_proxy.main -o .\dist\xbeichen_proxy.exe
blood build --release xb_pregen.main -o .\dist\xb_pregen.exe
blood build --release xb_probe.main -o .\dist\xb_probe.exe
# Example single plugin DLL (unverified on Windows):
blood build --release --emit dylib --state-type xb_api.HotPluginContext xb_sit.on_event -o .\dist\plugins\xb_sit.dll
```

### 4. Extract local Vanilla 26.4.1 data & record EULA agreement

BeichenMC ships **zero Mojang assets** and has **no dependency on `beichen-vanilla-extract`**. Extraction is built into `xbeichen` (`pkg/xb_extract`). Only after you have read and agreed to the [Minecraft EULA](https://aka.ms/MinecraftEULA), extract data locally (pass `--jar /path/to/server.jar` to use an existing JAR, or omit `--jar` to download the pinned MC 26.4.1 JAR over HTTPS from Mojang):

```bash
./dist/xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/server.jar
blood test --all-reaching
```

At runtime, `xbeichen` enforces `<work-dir>/eula.txt` before opening any socket (exits `2` and writes `eula=false` if missing; `--accept-eula` explicitly signals preexisting agreement without touching disk):

```bash
mkdir -p ./backend
printf 'eula=true\n' > ./backend/eula.txt
```

See [docs/EULA_COMPLIANCE.md](docs/EULA_COMPLIANCE.md) for full details, including `xbeichen_proxy`'s independent EULA gate.

### 5. Run behind `xbeichen_proxy`

`xbeichen` listens on **IPv4 only** and defaults to `127.0.0.1` with RCON disabled. Use Velocity Modern Forwarding with a shared `0600` secret (`>= 16` bytes, no trailing newline):

```bash
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > ./backend/forwarding.secret
chmod 600 ./backend/forwarding.secret

./dist/xbeichen --bind 127.0.0.1 --port 25566 --work-dir ./backend \
  --world-dir ./backend/world --vanilla-data ./vanilla-data --worldgen vanilla \
  --forwarding modern --velocity-secret-file ./backend/forwarding.secret --view-distance 6
```

See [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md) for the matching `xbeichen_proxy` configuration, co-located / independent backend / independent proxy deployment examples, IPv4 & forwarding rules, TLS trust-store notes, and the complete CLI flag reference for both binaries.

---

## Status: Verified vs Pending

| Area | Status |
|---|---|
| Pre-merge `xbeichen` backend (`78` pkgs, `988/988` tests, `42/42` `xb_probe` checks, `check-arch.sh` 4/4, Xeon benchmarks) | Previously recorded on pre-merge backend; **not** re-run on combined workspace |
| Release bundlers (`tools/stage_release.sh`, `tools/stage_release.ps1`) | Linux stages `xbeichen`, `xbeichen_proxy`, `xb_pregen`, Bash launchers, and docs (default `--plugin-set full`: **27** `.so`; `--plugin-set priority`: **14** shipped, **13** deferred). Windows stages `.exe` binaries, PowerShell 7+/`.cmd` launchers, and docs (default `-PluginSet priority`: **14** `.dll` shipped, **13** deferred; `-PluginSet full`: **27**). Both prepend an accurate manifest header to the archive's `README.md` |
| Windows native build (`x86_64-pc-windows`) | **Unverified** — the host export and DLL workflow is still blocked on [Blood #2788](https://github.com/anomalyco/blood/issues/2788). |
| Bedrock crossplay | Optional external Java GeyserMC add-on ([`docs/GEYSER.md`](docs/GEYSER.md)); not bundled |
| `tools/check-arch.sh` `TIER_MAP` for proxy packages | **Registered** — includes `xb_ossl`, `xb_via`, `xb_proxy_addons`, `xb_proxy_core`, and `xbeichen_proxy`, covers them in gate (d) `blood lint`, and checks gate (e) FFI, leaf, and Java-only proxy contracts |
| `xb_ossl/package.blood` DB/password libs for `[auth].mode = "hybrid"` / `"offline"` | Links pinned AWS-LC `anomaly_awslc_ssl` and `anomaly_awslc_crypto` (not system `ssl`/`crypto`); `xb_login_db.inc` / `xb_login_password.inc` load `libmariadb.so.3`, `libcrypt.so.1`, and `libargon2.so.1` lazily via `dlopen` on Linux (runtime auth modes not yet verified) |
| Combined workspace build, tests, E2E & MC 26.4.1 / `763–779` parity | **Pending** — alpha; full Vanilla parity is not claimed |

---

## Documentation

| Document | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Same-repo split, Tier 0–5 DAG, `xb_server` domain layout, gates, guarded vs unguarded dispatch |
| [docs/PLUGIN_GUIDE.md](docs/PLUGIN_GUIDE.md) | Tier-A/Tier-B plugins, `ABI_SCHEMA_HASH`, quarantine/rollback, `SimHost`, all 27 MIT plugins |
| [docs/MODDING_GUIDE.md](docs/MODDING_GUIDE.md) | `.xbmod` bundles, custom items/blocks/entities, synced registries, SHA-1 resource packs |
| [docs/PROXY_SETUP.md](docs/PROXY_SETUP.md) | Same-repo `xbeichen_proxy`, secure defaults, deploy topologies, IPv4/forwarding, runtime data, CLI & RCON |
| [docs/GEYSER.md](docs/GEYSER.md) | Bedrock crossplay via the real Java GeyserMC add-on (not native) |
| [docs/EULA_COMPLIANCE.md](docs/EULA_COMPLIANCE.md) | Zero-Mojang-assets policy, built-in `--extract`, explicit preexisting agreement gates for both binaries |
| [CHANGELOG.md](CHANGELOG.md) | Release notes, pending items, and `rust-v0.5` history pointer |
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to help (issues, not pull requests), plus setup and required checks for collaborators and forks |
| [SECURITY.md](SECURITY.md) | Supported versions, private vulnerability reporting, threat model & toolchain notes |

---

## Workspace Layout

```text
beichenmc/
├─ workspace.blood         # Workspace manifest (pkg/*, plugins/*, apps/*)
├─ LICENSE                 # MIT License
├─ apps/
│  ├─ xbeichen/            # MC 26.4/26.4.1 server binary entrypoint & CLI
│  ├─ xbeichen_proxy/      # Java gateway entrypoint
│  ├─ xb_pregen/           # Parallel/headless Vanilla chunk pregenerator
│  ├─ xb_probe/            # Offline differential Vanilla oracle probe (42/42 pre-merge)
│  └─ xb_seedmap/          # Biome/slime/worldgen seed map CLI
├─ pkg/                    # Pure-Blood engine & proxy packages (xb_proxy_core, xb_proxy_addons, xb_via, xb_ossl, etc.)
├─ plugins/                # 30 packages: 27 built-in MIT plugins + 3 reference/demo packages
├─ docs/                   # Architecture, plugin, modding, proxy, Geyser, and EULA docs
└─ tools/
   ├─ check-arch.sh        # 5-gate architecture checker (DAG, caps, LOC, blood lint, FFI/proxy contracts)
   ├─ check-eula.sh        # EULA, license, and clean-room hygiene gate
   ├─ pre_public_audit.py  # Automated open-source pre-publish auditor
   ├─ perf_v2_bench.py     # Unified benchmark harness (boot, stream20, idle20, mobs500)
   ├─ stage_release.sh     # Combined core and gateway release bundler
   └─ *_e2e.py             # End-to-end and differential parity suites
```

---

## License, EULA & Clean-Room Notice

- **License:** `xbeichen` and `xbeichen_proxy` in this repository are released under the [MIT License](LICENSE) (`Copyright (c) 2026 XBeichen Contributors`). The optional JVM/Paper plugin bridge ([`beichen-paper-bridge`](https://github.com/beichenmc/beichen-paper-bridge)) lives in a **separate GPLv3-licensed repository** and is not linked into or distributed with this MIT workspace.
- **Minecraft EULA:** This repository contains **zero Mojang assets, JARs, class files, NBT blobs, region files, or extracted `vanilla-data/`**. Operators must already have agreed to Mojang's [Minecraft EULA](https://aka.ms/MinecraftEULA) before extracting data or running either binary.
- **Clean-room engineering:** BeichenMC is independently implemented from public wire/format specifications and black-box behavioral parity tests, with zero third-party proprietary assets.
- **Not affiliated with Mojang or Microsoft.** "Minecraft" is a trademark of Mojang Synergies AB.
