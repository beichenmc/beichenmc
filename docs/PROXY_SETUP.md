# Proxy Setup & Deployment Guide

BeichenMC (`xbeichen`, `v1.0.0-alpha.1`) runs behind **`beichenmc-proxy`** (Pure Blood **`0.0.23`**, repository `beichenmc/beichenmc-proxy`) on a loopback or private interface using **Velocity Modern Forwarding (v4, HMAC-SHA256)**. Do not expose `xbeichen`'s backend port or RCON port directly to the public Internet.

> **Pre-Alpha Toolchain & Cryptography Note:** Both `xbeichen` and `beichenmc-proxy` are built on **Blood `0.0.23`** (pre-alpha). All production cryptography in `beichenmc-proxy` — TLS, Mojang session authentication, Java stream encryption, RakNet/NetherNet DTLS 1.2, and HTTPS skin lookups — is delegated to system **OpenSSL 3** (`libssl` and `libcrypto`) through the thin `xb_ossl` C shim, with zero unaudited pure-Blood cryptography in production paths.

---

## 1. Architecture of `beichenmc-proxy` (`xbeichen_proxy`)

`beichenmc-proxy` builds a single native binary (`apps/xbeichen_proxy`) from 8 pure-Blood packages:

| Package | Role | FFI |
|---|---|---|
| `pkg/xb_proxy_core` | Velocity-compatible TCP poll reactor, Mojang auth, modern (v1–v4) / legacy forwarding, HAProxy v1/v2, `bungeecord:main`, chat-signing stripping, status/MOTD/favicon, Prometheus `/metrics` | `xb_ossl` |
| `pkg/xb_via` | Bidirectional Java protocol translator (**1.20–26.4.1**, protocols `763–779`) via `BVIA0002` mappings (`via/mappings.bin.zlib`) | none |
| `pkg/xb_proxy_addons` | Anti-bot firewall, limbo gate, JSON permissions, command hiding, skin lookup, proxy commands, `beichen:client_meta` telemetry | `xb_ossl` |
| `pkg/xb_geyser` | Native **Bedrock 1.26.70** crossplay bridge (protocols `2225`/`2259`, `BCBM` v1 mappings) translating to Java `778`/`779` backend | `xb_ossl` |
| `pkg/xb_bedrock_proto` | Bedrock wire primitives, packet codecs (`944`, `2225`, `2259`), UI forms, skin payloads | none |
| `pkg/xb_bedrock_raknet` | RakNet v11 UDP discovery, reliability, ordering, and fragmentation | `xb_ossl` |
| `pkg/xb_bedrock_nethernet` | NetherNet WebRTC transport: HTTP signaling (`/status`, `/v1/join`, `/signal`), SDP identity verification/signing, ICE-lite STUN, DTLS 1.2, SCTP/DataChannel | `xb_ossl` |
| `pkg/xb_ossl` | Thin Blood service over OpenSSL 3 (`libssl`, `libcrypto`) | `libssl`, `libcrypto` |

Building `beichenmc-proxy` on Linux requires OpenSSL 3 development headers (`libssl-dev`), `pkg-config`, and the pinned Blood `0.0.23` toolchain.

---

## 2. Generate a Shared Forwarding Secret

```bash
mkdir -p ./run
openssl rand -hex 32 > ./run/forwarding.secret
chmod 600 ./run/forwarding.secret
```

Never commit real secrets or RCON passwords to git; keep `__SET_ON_DEPLOY__` in templates.

---

## 3. Configure & Run `beichenmc-proxy` (`proxy.toml` / `velocity.toml`)

```toml
bind = "0.0.0.0:25565"
motd = "BeichenMC (MC 26.4)"
show-max-players = 100
online-mode = true
force-key-authentication = false
player-info-forwarding-mode = "modern"
forwarding-secret-file = "__SET_ON_DEPLOY__"

[servers]
main = "127.0.0.1:25566"
try = ["main"]

[advanced]
compression-threshold = 256
compression-level = 2
login-ratelimit = 3000
connection-timeout = 5000
read-timeout = 30000
haproxy-protocol = false
bungee-plugin-message-channel = true

[via]
enabled = true
min-protocol = 763
max-protocol = 779
default-backend-protocol = 778

[geyser]
enabled = false
```

*(Set `[via].default-backend-protocol = 779` when targeting a Java 26.4.1 backend; `[geyser]` inherits it. Enable `[geyser]` and provide `bedrock/mappings.bin.zlib` to accept Bedrock 1.26.70 clients via RakNet / NetherNet WebRTC.)*

Proxy CLI flags:

```text
xbeichen_proxy [--config <proxy.toml|velocity.toml>] [--data-dir <dir>] [--accept-eula] [--check-config]
```

Before binding sockets, `beichenmc-proxy` requires EULA agreement via `--accept-eula`, `BEICHEN_ACCEPT_EULA=1` (`true`/`yes`), or `eula=true` in `<config_dir>/eula.txt`.

Validate the config without binding sockets:

```bash
./dist/xbeichen_proxy --config ./run/proxy.toml --check-config
```

---

## 4. Accept the Minecraft EULA & Launch `xbeichen`

See [docs/EULA_COMPLIANCE.md](EULA_COMPLIANCE.md) for local `--extract --accept-eula` data extraction and `eula.txt` enforcement.

```bash
./dist/xbeichen \
  --bind 127.0.0.1 \
  --port 25566 \
  --work-dir ./run \
  --world-dir ./run/world \
  --vanilla-data ./vanilla-data \
  --worldgen vanilla \
  --forwarding modern \
  --velocity-secret-file ./run/forwarding.secret \
  --rcon-port 25575 \
  --rcon-password __SET_ON_DEPLOY__ \
  --view-distance 6 \
  --compression 256 \
  --max-players 100 \
  --plugin-dir ./dist/plugins
```

---

## 5. `xbeichen` CLI Flag Reference (`apps/xbeichen/main.blood`)

| Flag | Description |
|---|---|
| `-h`, `--help` | Show usage and exit |
| `--config <path>` | Explicit `server.toml` path |
| `--work-dir <dir>` | Working directory containing `eula.txt` and runtime state (default: `.`) |
| `--generate-config` | Generate default `server.toml` and exit |
| `--extract`, `--extract-eula` | Extract `vanilla-data/` from a local server JAR (requires `--accept-eula`) |
| `--out <dir>` | Output directory for `--extract` |
| `--jar <path>` | Local Minecraft server JAR path for `--extract` |
| `--accept-eula` | Accept the Minecraft EULA without modifying `eula.txt` |
| `--bind <ipv4>` | Game listener IPv4 address |
| `--port <port>` | Game listener TCP port |
| `--rcon-port <port>` | Optional Source RCON TCP port |
| `--rcon-password <pw>` | Source RCON password |
| `--forwarding <none\|modern>` | Proxy forwarding mode (use `modern` behind `beichenmc-proxy`) |
| `--velocity-secret <secret>` | Inline modern forwarding secret *(prefer `--velocity-secret-file`)* |
| `--velocity-secret-file <path>` | File containing the shared modern forwarding secret |
| `--vanilla-data <dir>` | Path to locally extracted `vanilla-data/` |
| `--world-dir <dir>` | Persistent Anvil `.mca` world directory |
| `--generator <flat\|vanilla>` | World terrain generator mode |
| `--worldgen <vanilla\|flat>` | Select worldgen profile (default: `vanilla`) |
| `--seed <i64>` | 64-bit world generation seed |
| `--dimension <overworld\|nether\|the_end>` | Initial world dimension |
| `--view-distance <1..=16>` | View distance in chunks |
| `--simulation-distance <1..=32>` | Simulation distance in chunks |
| `--difficulty <0..=3\|name>` | Difficulty level |
| `--gamemode <0..=3\|name>` | Default gamemode |
| `--pvp <true\|false>` | Enable or disable PvP |
| `--online-mode <true\|false>` | Require modern forwarding when `true` |
| `--white-list <true\|false>` | Override whitelist setting |
| `--spawn-protection <blocks>` | Spawn protection radius |
| `--motd <text>` | Server MOTD |
| `--compression <threshold>` | Packet zlib compression threshold (`-1` disables) |
| `--max-players <n>` | Maximum concurrent players |
| `--threads <1..=256>` | Worker thread count |
| `--max-ticks <n>` | Stop cleanly after `n` ticks |
| `--tui` | Enable the 1 Hz ANSI terminal metrics dashboard (`pkg/xb_tui`) |
| `--plugin <name=path.so>` | Load a Tier-B hot-reload Blood plugin `.so` at startup (repeatable) |
| `--plugin-dir <dir>` | Directory of Tier-B hot-reload Blood plugins |
| `--native-plugins` | Enable native addon loader |
| `--native-plugin-dir <dir>` | Directory of native addons |
| `--native-plugin <path>` | Load a native addon at startup |
| `--profiler` | Enable zero-alloc tick profiler at startup |
| `--profiler-port <port>` | Bind loopback HTTP `/metrics` server (`0` disables) |
| `--replay-dir <dir>` | Enable replay recorder using `<dir>` |

---

## 6. RCON Administration

| Command | Purpose |
|---|---|
| `help` | List available RCON commands |
| `list` / `status` / `tps` | Inspect online players, uptime, and rolling tick latency |
| `save-all` | Flush dirty Anvil chunks to disk |
| `xchunks` | Show loaded, dirty, ticketed, and flushing chunk counts |
| `xsetblock` / `xgetblock` / `xlight` | Inspect or mutate block states and sky/block light levels |
| `xplugins` / `xload` / `xreload` / `xunload` | Manage Tier-A/Tier-B Blood plugins live |
| `xmods` / `xmod_safety` / `xrollback` / `xunquarantine` | Inspect and manage `.xbmod` mods and safety quarantine/rollback |
| `stop` | Gracefully save world chunks, unload plugins, and shut down |

---

## 7. Security Checklist

- Bind `xbeichen` to `127.0.0.1` (or a private VLAN/VPN) and firewall backend port `25566` and RCON port `25575`.
- Keep `player-info-forwarding-mode = "modern"` on `beichenmc-proxy` and `--forwarding modern` on `xbeichen`.
- If running behind a reverse proxy or DDoS shield, set `haproxy-protocol = true` **and** a non-empty `haproxy-trusted-proxies` allowlist (the proxy fails closed otherwise).
- Keep system OpenSSL 3 libraries (`libssl3`) up to date.
