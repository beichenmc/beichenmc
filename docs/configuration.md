# Configuration, Operations & Workspace Reference

This guide covers BeichenMC's configuration files, gameplay knobs, built-in `/pregen`, verification suites, and the monorepo layout. For everyday setup, world migration, `systemd`, and hosting panels, see the [Server Docs](https://beichen.uhce.top/docs).

## Deployment modes

- **Standalone Server (`online-mode=true`, default on first boot):** `beichenmc` ships built-in Mojang `hasJoined` session verification, Minecraft 26.4 X25519 + HKDF-SHA256 key exchange, AES-128/CFB8 wire encryption, signed Mojang skin textures, `prevent-proxy-connections`, per-IP login throttling, pre-play connection caps, and bounded off-tick-thread crypto/HTTPS concurrency.
- **Proxy-Fronted (`online-mode=false` + modern forwarding):** Pair `beichenmc` (bound to `127.0.0.1` or a private network with `online-mode=false`) with **`beichenmc-proxy`** or **Velocity** for Java 1.20–26.4 (`beichen-via`), multi-server networks, Auth/Limbo, or Edge Anti-Bot. Combining `online-mode=true` with proxy `forwarding` fails closed at startup; never expose an unauthenticated `online-mode=false` server with `forwarding = "none"` to the public internet. See [`deploy/proxy/README.md`](../deploy/proxy/README.md) and [`SECURITY.md`](../SECURITY.md).

## Configuration files

Each setting has one authoritative file. Placing a key in the wrong file aborts startup with an error naming the right file.

| File | Holds | First boot | Subsequent boots |
|---|---|---|---|
| `server.properties` | Vanilla keys (`server-ip`, `server-port`, `online-mode`, `prevent-proxy-connections`, `motd`, `max-players`, `view-distance`, `difficulty`, `level-seed`, `allow-nether`, `spawn-protection`, `white-list`, `enable-rcon`, …). | auto-generated from defaults + profile seed (`online-mode=true` standalone, `false` behind Velocity) | source of truth; `/whitelist` writes back to it |
| `server.toml` *(optional)* | BeichenMC-only settings: `forwarding`, `profile`, `profiles_dir`, `plugins_dir`, `[native_plugins]`, `[rcon] bind`, `[db.<name>]`, `[region_jobs]`. Copy [`server.example.toml`](../server.example.toml). | optional (defaults used if absent) | read at every boot if present |
| `beichenmc.yml` | Gameplay knobs: `base`, `paper-world`, `paper-global`, `spigot`, `bukkit`, `purpur`, `beichen`, and `worlds:` per-world overrides. | auto-generated from profile seed | source of truth; profile `.yml` seed ignored |
| `profiles/<name>.toml` *(optional)* | Custom feature toggles and `[world]` source/dimensions/datapacks (built-in embedded defaults exist for `vanilla`, `vanilla-generate`, and `survival`). | optional | read at every boot when present |
| `ops.toml` | Server operators. | created on first `/op` | managed by `/op` and `/deop` |
| `beichenmc-proxy.toml` / `velocity.toml` | Companion proxy routing, Java 1.20–26.4 (`beichen-via`), Auth/Limbo, Moderation, Anti-Bot, and modern forwarding settings. | copied from [`deploy/proxy/`](../deploy/proxy/README.md) | read on boot (`SIGHUP` hot-reloads supported fields) |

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

## Operations & gameplay knobs

### Crash recovery and damaged regions

`BEICHEN_CHECKPOINT_TICKS=20` requests an incremental save every 20 simulation ticks. The default (`0` or unset) keeps the ordinary autosave cadence without a redo file. Each pass covers a bounded portion of the world; the interval is not a guarantee that every player and chunk has been saved. A busy writer defers the next periodic pass rather than accumulating snapshots. Use a standard world directory with `region/` or `dimensions/<namespace>/<path>/region/`, not a directory of loose `.mca` files.

A tick panic discards unpublished player, terrain and entity snapshots. An explicit synchronous flush is a separate publication boundary. With checkpointing enabled, a quarantine veto rejects an unpublished periodic batch without taking the server down. At clean shutdown, the server journals player data, entities and dirty terrain across dimensions together, skipping and reporting only quarantined targets. Startup replays a complete `.beichen-checkpoint` even if checkpointing has since been disabled. A damaged journal, disk failure or oversized batch (512 MiB maximum) stops progress rather than discarding recovery data. Preserve the world and journal together before investigating. The recovery point is the last durable batch, not the last simulated tick. This is not a transaction across plugin files, statistics, advancements or world metadata, and does not replace backups.

A permanently unreadable or newer terrain entry is quarantined instead of regenerated. Check the server log for dimension, region, position and cause. Stop the server, back up the region, repair it from a known-good copy, and restart to revalidate. `/pregen` skips quarantined positions.

### Console output

Stdout prints short local time, a colored level, and a short source tag (`[net]`, `[world]`, `[server]`, or a plugin's `[<plugin>]`), e.g. `[14:23:05] INFO  [server] tick thread started`. Chat and command output are tagged `[chat]` and `[cmd]`. `logs/latest.log` records full UTC microsecond timestamps, level, and module paths without ANSI escapes.

ANSI is off unless stdout is a terminal. For non-TTY panel consoles (e.g., Pterodactyl), enable color with `beichen.console.color: always` in `beichenmc.yml` (`auto` | `always` | `never`) or `BEICHEN_CONSOLE_COLOR=always` (`NO_COLOR` or `never` forces plain output). Override verbosity with `RUST_LOG` (default `info`).

### Villager job-site controls

`beichenmc.yml` exposes `beichen.villagers.job-site-scan-interval-ticks` (default `20`), `job-site-scan-jitter-ticks` (`20`), `rescan-when-workstation-placed` (`false`), and `profession-claim-distance` (`2.0`). Acquisition searches 48 blocks with a reachable navigation path; `profession-claim-distance` controls final profession assignment. Minimal custom profiles must enable `scheduled_ticks` to advance the clock driving scan deadlines.

### Spectator chunks

`beichen.spectators.chunk-loading` (`paper` | `vanilla`, default `paper`) controls whether spectators load and simulate chunks: `paper` keeps spectators loading chunks regardless of `spectators_generate_chunks`, while `vanilla` stops chunk loading for spectators when that gamerule is false.

### Datapacks

Drop standard unpacked folders or `.zip` archives into `<world>/datapacks/` (or list paths under `[world] datapacks = [...]` in a profile). BeichenMC natively loads Minecraft 26.4 datapacks across:

- **Worldgen & registries:** `worldgen/*` (biomes, noise, density functions, features, structures, structure `.nbt` templates), `dimension`, `dimension_type`, and custom enchantments.
- **Loot, predicates & gameplay data:** `loot_table` (blocks, entities, chests, fishing, nested references, pack context number providers, and inline JSON/SNBT `/loot`), `predicate` (including `weather_check`, `time_check`, and `entity_scores`), `item_modifier`, `function` (including macros and `#minecraft:load` / `#minecraft:tick`), `recipe`, `advancement`, `dialog`, and `tags/*`.
- **Pack metadata & management:** `pack.mcmeta` `overlays` and `filter.block`, plus live `/datapack list|enable|disable|create` (accepting both `<id>` and `file/<id>`) and `/reload`.

### Paper plugin compatibility (optional JVM bridge)

By default, BeichenMC runs with zero JVM and hosts sandboxed WebAssembly (`.wasm` / `.cwasm`) plugins from `plugins/`. Operators who need existing **Paper / Spigot / Bukkit `.jar` plugins** can enable the opt-in native C-ABI plugin host (`--features native-plugins`, included in prebuilt release binaries) with **`beichen-paper-bridge`**:

```text
server/
├─ beichenmc
├─ server.toml
├─ paper-bridge.toml      ← optional bridge tuning (heap size, paths, etc.)
├─ plugins/               ← WebAssembly plugins (.wasm / .cwasm + .toml)
│  └─ native/
│     ├─ libbeichen_paper_bridge.so   (or beichen_paper_bridge.dll on Windows)
│     ├─ paper-bridge.jar
│     └─ paper-bridge-agent.jar
├─ paper-plugins/         ← drop Paper / Spigot / Bukkit .jar plugins here
└─ paper-bridge-cache/    ← auto-created on first JVM boot (patched Paper JARs)
```

**Setup steps:**

1. Ensure **Java 25+** is installed in your host/container and `eula=true` is set in `eula.txt`.
2. Copy `libbeichen_paper_bridge.so` (or `.dll`), `paper-bridge.jar`, and `paper-bridge-agent.jar` into `plugins/native/`.
3. Enable `[native_plugins]` in `server.toml`:
   ```toml
   [native_plugins]
   enabled = true
   # dir = "plugins/native"             # default: <plugins_dir>/native
   # addons = ["beichen_paper_bridge"]  # optional filename allowlist (empty = load all in dir)
   ```
4. Drop your `.jar` plugins into `paper-plugins/` and restart `beichenmc`.
5. **Cross-protocol translation (MC 26.4 hosting Paper 26.3 `.jar`s):** When BeichenMC's protocol differs from the embedded headless Paper version, the bridge automatically enables `beichen-via` translation at the FFI boundary using `./vanilla-data/via/mappings.bin.zlib` (generate with `python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib` if not already present).

**Zero-overhead idle standby:** When `paper-plugins/` contains no `.jar` files, `beichen-paper-bridge` skips `beichen-via`, Paperclip, and JVM startup altogether (0 MB JVM RAM, 0 ms startup cost, 0 event hooks). You can safely leave `[native_plugins] enabled = true` with the bridge installed and only pay JVM memory once you add `.jar` plugins and restart.

**Optional `paper-bridge.toml`** (placed in the server root or `plugins/native/`):

```toml
plugins_dir = "paper-plugins"
cache_dir = "paper-bridge-cache"
start_when_empty = false            # set true to boot headless Paper even with 0 .jar files
# via_mappings_path = "vanilla-data/via/mappings.bin.zlib"
jvm_args = [
  "-Xms512M",
  "-Xmx1400M",                      # lower this on smaller containers (e.g. 2–3 GB RAM)
  "-XX:+UseG1GC",
  "-XX:MaxGCPauseMillis=50",
  "-XX:+ParallelRefProcEnabled",
  "-Dpaper.disableChannelLimit=true",
]
```

### Runtime view distance (`/viewdistance`) and mob caps (`/mobcap`)

Use `/viewdistance [chunks]` (op level 2 or permission `beichen.viewdistance`, console/RCON) to inspect or change the server's view distance live without restarting. Changes are **runtime-only** (`server.properties` is not modified, so restarts return to the configured boot value). Expanding sends `SetChunkCacheRadius` before streaming entering chunks; shrinking drops leaving chunks (`ForgetLevelChunk`) before updating the client cache radius. Each player's own client render-distance slider is always respected as an upper bound.

Use `/mobcap [category [limit]]` (op level 2 or permission `beichen.mobcap`, console/RCON) to inspect or adjust live spawn limits per mob category (`monsters`, `animals`, `water_animals`, `water_ambient`, `underground_water`, `axolotls`, `ambient`) on the next tick without restarting.

```yaml
beichen:
  view-distance:
    max: 12                          # upper bound for /viewdistance (2..=32); requests above it return an error
  mob-cap:
    max: 128                         # upper bound for /mobcap (0..=512)
```

### Built-in pregeneration

Use `/pregen` (alias `/pregenerate`, op level 2 or permission `beichen.pregen`). Subcommands: `world`, `center`, `radius`, `shape`, `start`, `pause [world]`, `continue [world]`, `cancel [world]`, and `progress` (per-subcommand permissions `beichen.pregen.<subcommand>`).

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

### Built-in anticheat (`[anticheat]` in `server.toml`)

The engine-native anticheat (`beichen-anticheat`) verifies movement, combat, packet timing, blocks and Anti-Xray against the authoritative simulation. It has four modes, from passive to enforcing:

| Mode | Behaviour |
|---|---|
| `off` | Check disabled (not run / not evaluated). |
| `shadow` | Run and record violations (logs, replay markers, metrics) but never alert or punish. Burn a new check in here first. |
| `alert` | Staff alerts once a player's violation level (VL) for the check reaches `alert_vl`. |
| `mitigate` | Alert, and at `mitigate_vl` undo the action (setback for movement, cancel the hit/block for combat/world checks). |

The global `[anticheat]` section is the default every check inherits (`enabled = true`, `mode = "shadow"` when absent, so an upgraded server never false-kicks on first boot). `enabled = false` or `mode = "off"` disables the whole anticheat; per-check pins cannot re-enable it. Aliases from older files (`disabled`, `silent`, `alerts`, `enforce`/`strict`/`on`, any case) are still accepted. `/anticheat mode <off|shadow|alert|mitigate>` switches the global mode live, but per-check pins below still win for their check.

**Per-check rollout.** Pin one check at a time under `[anticheat.checks]` while the rest stay at the global mode — that is the staged rollout: a check starts `shadow`, earns `alert` after burn-in on real traffic, and only then `mitigate`:

```toml
[anticheat]
enabled = true
mode = "shadow"               # everything not pinned below: log-only

[anticheat.checks]
fly   = "shadow"              # movement prediction: corroborate before enforcing (below)
speed = "alert"               # already burned in
reach = "mitigate"            # long-stable check: cancel hits at mitigate_vl
```

Each entry is either that bare mode string or a settings table with any of `mode`, `enabled`, `weight`, `alert_vl`, `mitigate_vl`, `decay_per_sec`. Omitted fields keep the engine's per-check defaults — when you only set `mode`, the check's own defaults survive (e.g. Fly/Speed decay `1.0` VL/s, vs the generic defaults `weight = 1.0`, `alert_vl = 5.0`, `mitigate_vl = 10.0`, `decay_per_sec = 0.1`). `enabled = false` disables just that check. Example staging for a fresh movement check: day 1 everything `shadow`; once shadow logs are reviewed, pin it `alert`; pin `mitigate` only after alerts match real cheaters and not ordinary Java clients.

Check names: `fly`, `speed`, `step`, `jesus`, `no_slow`, `anti_kb`, `no_fall`, `phase`, `elytra`, `spider`, `boat_fly`, `reach`, `hitbox`, `wall_hit`, `backtrack`, `aim_assist`, `auto_clicker`, `kill_aura`, `timer`, `blink`, `ping_spoof`, `xray_tunnel`, `scaffold`, `nuker`, `fast_break` (case-insensitive; `-` may be used for `_`).

**Strict config.** An unknown global or per-check mode, an unknown check name, an unknown per-check key, the same check pinned twice under different spellings, or a non-finite/out-of-range VL number (`weight` must be `> 0`, `alert_vl`/`mitigate_vl`/`decay_per_sec` finite and `>= 0`, `mitigate_vl` not below the effective `alert_vl`) aborts startup naming the offending key — there is no silent fallback to another mode.

**Fly/Speed confidence gating.** Fly and Speed are prediction checks, and an ordinary Java jump/sprint can miss a single prediction without cheating. Their confidence therefore requires corroboration: the same check firing on **3 distinct server ticks within a short window** before mitigation applies — there is no mitigation before corroboration, so a lone low-confidence finding only logs (in `shadow`) or alerts (in `alert`/`mitigate`). Hard-invalid or extreme displacement still acts immediately, as before. Alert lines carry the evidence for judging a flag:

```text
[AC] Steve failed fly (Alert) vl=12.5 sev=2.0 exp=0.4200 act=0.9100 conf=0.87 [vertical velocity above prediction]
```

`exp` is the predicted/allowed value, `act` the observed value, `conf` the detector confidence (`0..=1`). `/anticheat status`, `/anticheat log` and `/anticheat player <target>` inspect this live; `player` prints the recent trace when available (input mask, observed/predicted values, collisions, motion, ticks).

## Companion edge proxy (`beichenmc-proxy`)

```bash
# 1. Build the proxy binary:
cargo build --profile dist -p beichen-proxy --bin beichenmc-proxy

# 2. One-time runtime data extraction into ./vanilla-data/ (shared with beichenmc):
./target/dist/beichenmc-proxy --extract --accept-eula

# 2b. Optional: generate multi-version Java 1.20–26.4 translation tables locally under the Minecraft EULA:
python3 tools/via-gen/gen_mappings.py --accept-eula --out ./vanilla-data/via/mappings.bin.zlib

# 3. Configure modern forwarding secret, validate fail-closed checks, and start:
cp deploy/proxy/beichenmc-proxy.toml proxy.toml
openssl rand -hex 24 | tr -d '\n' > forwarding.secret
chmod 600 forwarding.secret
./target/dist/beichenmc-proxy --config proxy.toml --check-config
./target/dist/beichenmc-proxy --config proxy.toml
```

## Verification & fuzzing

```bash
# EULA & hygiene audit (requires zero Java / zero Mojang assets)
cargo run --locked -p beichen-vanilla-extract -- check-eula

# Fast in-process server integration suite, proxy suites, and full workspace tests (requires ./vanilla-data/)
cargo test -p beichen-testkit
cargo test -p beichen-proxy -p beichen-via -p beichen-geyser -p beichen-auth -p beichen-bans
cargo test --workspace

# Edge fuzzing (20 ASan libFuzzer targets: 10 server + 10 proxy, requires nightly + cargo-fuzz)
cargo xtask fuzz frame_decode 60
```

## Monorepo architecture & crate layout

```mermaid
flowchart LR
    J["Java 1.20–26.4 Clients"] --> P["beichenmc-proxy\n(beichen-via · auth · bans · anti-bot)"]
    J26["Java 26.4 Direct\n(online-mode=true)"] --> S["beichenmc Server\n(MC 26.4 · Parallel Tick · SIMD Worldgen · Datapacks)"]
    P -->|"Modern Forwarding"| S
    S <-->|"WIT 0.14.0 + Extensions"| W["Sandboxed WASM Plugins\n(Wasmtime · .wasm / .cwasm)"]
    S <-->|"Opt-in C-ABI (native-plugins)"| N["Optional Paper JVM Bridge\n(Paper / Spigot / Bukkit .jar)"]
    VD["./vanilla-data/\n(User-Extracted EULA Tables)"] -.-> S
    VD -.-> P
```

| Path | Role |
|---|---|
| `crates/nbt` (`mc-nbt`) | Binary NBT, modified UTF-8, SNBT, JSON→NBT |
| `crates/vanilla-extract` | EULA-gated local extractor (`--extract`) + `check-eula` git auditor |
| `crates/data` (`mc-data`) | Runtime data store loaded from `./vanilla-data/`, protocol constants, and unified `PackStack` datapack reader (folders + `.zip`, `overlays`, `filter`) |
| `crates/protocol` (`mc-protocol`) | VarInt, frame codec + compression, text components, items, entity metadata, protocol 778 packets |
| `crates/world` (`mc-world`) | Paletted containers, sections, chunks, Anvil region I/O, chunk encoding, vanilla light engine |
| `crates/physics` (`mc-physics`) | Collision, ray clipping, per-entity kinematics, fluid queries |
| `crates/rules` (`mc-rules`) | Attributes, enchantments, damage/attack pipeline, effects, food, projectiles, explosions |
| `crates/loot` (`mc-loot`) | Data-driven vanilla + datapack block/entity/chest/fishing loot tables, predicates, and context number providers |
| `crates/beichen-online-auth` | Online-mode cryptography (X25519/HKDF-SHA256 + RSA) & Mojang `hasJoined` session verification |
| `crates/beichen-net` | Tokio accept loop, connection state machine, encryption, login throttling, Velocity modern forwarding, RCON |
| `crates/beichen-world` | Loaded worlds + world simulation generic over `LevelAccess` |
| `crates/beichen-menu` | Container menus, click engine, recipes, enchanting, `Inventory` |
| `crates/beichen-player` | `Player` state + non-player `EntityStore` / `EntityTracker` |
| `crates/server` (`beichen-server`) | Server binary (`beichenmc`): tick loop, gameplay, commands, datapack reload pipeline, WASM + optional native plugin dispatch |
| `crates/plugin-host` | `wasmtime` Component Model runtime (`beichenmc:plugin@0.14.0`), `.cwasm` loader, MIT guest SDK (`plugin-bindings`, `plugin-fmt`) |
| `crates/plugin-compile` | Offline AOT `.wasm` → `.cwasm` precompiler with SHA-256 `manifest.txt` |
| `crates/beichen-native-abi`, `crates/beichen-native-host` | Opt-in stable C-ABI native plugin interface & host loader (`--features native-plugins`, powers the optional Paper JVM bridge) |
| `crates/beichen-proxy` | Edge proxy (`beichenmc-proxy`): auth, Velocity forwarding, Auth/Limbo, moderation, anti-bot, Prometheus `/metrics` |
| `crates/beichen-via` | Bidirectional Java 1.20–26.4 wire protocol translator with zero-copy 26.4 passthrough |
| `crates/beichen-bedrock`, `crates/beichen-geyser` | Experimental / beta Bedrock bridge crates (disabled by default) |
| `crates/beichen-auth` | Multi-hash authentication engine, Limbo login, RFC 6238 TOTP 2FA |
| `crates/beichen-bans` | Unified moderation engine, CIDR IP bans, multi-proxy Redis sync |
| `crates/beichen-telemetry` | Connection telemetry, HDR latency histograms, Prometheus exporter |
| `crates/sim`, `crates/testkit`, `fuzz/` | Deterministic multi-bot simulator, in-process protocol-778 testkit, 20-target ASan `libFuzzer` suite |
| `deploy/pterodactyl` | Ready-to-import Pterodactyl & Pelican egg (`egg-beichenmc.json`) |
| `deploy/proxy`, `deploy/release` | Proxy config templates, 3-tier ISA release matrix (`x86_64-v4`, `x86_64-v3`, `aarch64`), PGO scripts |
| `tools/bench`, `tools/bots`, `tools/via-gen` | Reproducible benchmarks, Mineflayer 26.4 parity suite, EULA-gated mapping generator |
