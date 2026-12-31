# Proxy Setup & Deployment Guide

BeichenMC (`xbeichen`) and its companion edge proxy **`xbeichen_proxy`** live in the **same repository** (`beichenmc/beichenmc`, pure Blood **`0.0.28`**), designed for a **single Linux release download** (`beichenmc-<version>-<arch>.tar.gz` + matching checksum file: `SHA256SUMS` for `linux-x86_64`, `SHA256SUMS-linux-arm64` for `linux-arm64`) with **zero dependency on the old Rust repository, a separate proxy repository, or `beichen-vanilla-extract`**. Run `./xbeichen --version` or `./xbeichen_proxy --version` to identify a build without starting the service.

Do not expose `xbeichen`'s backend port or RCON port directly to the public Internet. Place `xbeichen` on IPv4 loopback (`127.0.0.1`) or a firewalled private IPv4 network behind `xbeichen_proxy` using **Velocity Modern Forwarding (v1–v4, HMAC-SHA256)**.

> **Pre-alpha:** The host and proxy use Blood `0.0.28`. The proxy delegates TLS, HTTPS, Mojang session verification, Java stream encryption, login keys and forwarding authentication to the statically linked AWS-LC provider. The bindings have not been independently audited.

> **Bedrock Crossplay (Not Native):** Neither `xbeichen` nor `xbeichen_proxy` ships a native Bedrock/Geyser bridge. Use the **real Java GeyserMC add-on** — see [`docs/GEYSER.md`](GEYSER.md). Legacy `[geyser]`/`[bedrock]` TOML stanzas are tolerated only when explicitly disabled (`enabled = false`) and fail closed otherwise; `apps/xbeichen_proxy/` has no `xb_geyser` dependency.

---

## 1. Architecture of `xbeichen_proxy` (Same Repository)

In this checkout, `workspace.blood` includes the proxy entrypoint and four supporting pure-Blood packages alongside `xbeichen`:

| Package | Role | FFI / Deps |
|---|---|---|
| `apps/xbeichen_proxy` | Binary entrypoint (`xbeichen_proxy.main`); CLI dispatch (`--config`, `--check-config`, `--generate-config`, `--generate-gate-config`, `--version`) and `SIGHUP` watcher | `xb_compat`, `xb_proxy_core`, `xb_ossl` |
| `pkg/xb_proxy_core` | Velocity-compatible non-blocking TCP reactor (up to 4 `SO_REUSEPORT` workers), Mojang auth, modern (`v1–v4`) / legacy forwarding, HAProxy v1/v2, `bungeecord:main`, chat-signing stripping, restart limbo, status/MOTD/favicon, Prometheus `/metrics`, strict TOML reload | `xb_ossl` |
| `pkg/xb_via` | Bidirectional Java protocol translator (**1.20–26.4.1**, protocols `763–779`) via operator-supplied `BVIA0002` archive (`via/mappings.bin.zlib`); 16-version (`763–778`) archives are extended with identity hops for `779` | none (`caps: []`) |
| `pkg/xb_proxy_addons` | Anti-bot firewall, limbo gate, JSON permissions, local moderation store (`punishments.json`), command hiding (`plhide`), skin lookup (`skins.json` + HTTPS), proxy commands, `beichen:client_meta` telemetry | `xb_ossl` |
| `pkg/xb_ossl` | Thin Blood service (`xb_ossl.Ossl`) over AWS-LC | Pinned static TLS and crypto archives |

Building `xbeichen_proxy` on Linux requires glibc 2.27+, Clang 16+ and Blood `0.0.28`. Run `blood pkg fetch` before an offline build to populate the native dependency cache for the current host. Set `BLOOD_CPU=generic` for portable binaries. `pkg/xb_ossl` links pinned, symbol-prefixed static AWS-LC libraries (`anomaly_awslc_ssl`, `anomaly_awslc_crypto`), never system `ssl` or `crypto`. Keep a current CA bundle installed for HTTPS. Database-backed authentication (`hybrid`/`offline`) lazily loads `libmariadb.so.3`, `libcrypt.so.1`, and `libargon2.so.1` at runtime via `dlopen` (no build-time DB or password link libraries required).

**Windows native (unverified):** Native Windows builds require PowerShell 7, Clang 16+, `lld-link`, MSVC C++ Build Tools and the Windows SDK. Do not assume DLL support until [Blood #2788](https://github.com/anomalyco/blood/issues/2788) is resolved and tested. Native commands (Bash launchers are Linux-only):

```powershell
blood build --release xbeichen_proxy.main -o .\dist\xbeichen_proxy.exe
blood build --release --export-rt xbeichen.main -o .\dist\xbeichen.exe
blood build --release xb_pregen.main -o .\dist\xb_pregen.exe
```

---

## 2. Explicit Preexisting Agreement & Shared Secret

### Explicit Preexisting Minecraft EULA Agreement
Before extracting Mojang data or binding sockets, the operator must **already** have read and agreed to the [Minecraft EULA](https://aka.ms/MinecraftEULA). Neither binary ever auto-accepts it, and no template or tarball contains `eula=true`.

- **`xbeichen`** (`pkg/xb_server/eula.blood`): checks `<work-dir>/eula.txt` (Java Properties rules: ignores blank lines and `#` comments, case-insensitive `eula=true`). If missing, writes `eula=false` and exits `2`. `--accept-eula` explicitly signals preexisting agreement without modifying disk. `--extract` / `--extract-eula` refuses to run without `--accept-eula` (exit `2`). `--accept-eula` is invalid with `--generate-config`.
- **`xbeichen_proxy`** (`pkg/xb_proxy_core/config.blood`): checks `--accept-eula`, `BEICHEN_ACCEPT_EULA` (`1`, `true`, `yes`, case-insensitive), or `eula=true` in `<config_dir>/eula.txt` (lines starting with `eula=`). If none is set, writes `eula=false` beside the config file (if missing) and exits `1`. `eula` / `accept-eula` are rejected inside `proxy.toml`. `--check-config`, `--help`, `--generate-config`, and `--generate-gate-config` never prompt or write `eula.txt`.

In a co-located deployment, **both** binaries enforce agreement independently. Without explicit acceptance, `./beichenmc` refuses a missing, false, unreadable or symlinked `eula.txt` in all three roles, including `--proxy --check-config` (exit `2`). Existing files are left untouched. On the first live standalone launch, if `--work-dir` has no `eula.txt`, the launcher creates a refusal template containing `eula=false` and stops. It never accepts the EULA for you.

With an external `--proxy-config`, standalone checks both the work directory and the proxy configuration directory before starting either child or writing `forwarding.secret`. Explicit `--accept-eula` (and `BEICHEN_ACCEPT_EULA` for `--proxy`), `--help`, generation and extraction modes remain available.

### Generate a Shared Forwarding Secret

```bash
mkdir -p ./proxy ./backend
od -An -N32 -tx1 -v /dev/urandom | tr -d ' \n' > ./backend/forwarding.secret
cp ./backend/forwarding.secret ./proxy/forwarding.secret
chmod 600 ./backend/forwarding.secret ./proxy/forwarding.secret
```

Modern forwarding requires at least **16 bytes** and rejects `__SET_ON_DEPLOY__`. Only trailing `\r`/`\n` bytes are stripped — spaces are significant key bytes. Maximum secret file size is `65,536` bytes on `xbeichen` and `4,096` bytes on `xbeichen_proxy`. Never commit real secrets or RCON passwords to git.

---

## 3. Secure Defaults, IPv4 & Forwarding Contract

| Setting | `xbeichen` (`ServerConfig.default()` / `server.toml`) | `xbeichen_proxy` (`Config.defaults()` / `--generate-config`) | `xbeichen_proxy --generate-gate-config` |
|---|---|---|---|
| **Listener bind** | `127.0.0.1:25565` (**IPv4 only**) | `0.0.0.0:25577` (IPv4 or `[IPv6]:port`) | `0.0.0.0:25565` (`BEICHEN_GATE_BIND`) |
| **Backend target** | — | `[servers]` required | `127.0.0.1:25566` (loopback-only, no self-loop overlap) |
| **`online-mode`** | `false` *(if `true`, requires `--forwarding modern`)* | **`false`** *(set `true` for public servers!)* | **`true`** (`BEICHEN_GATE_ONLINE_MODE`) |
| **Forwarding** | `none` *(supports `none` or `modern`)* | `modern` (`v1–v4`, `forwarding.secret`) | `modern` (`BEICHEN_GATE_SECRET_FILE`) |
| **RCON** | Disabled (`rcon_port = .None`), bind `127.0.0.1` | — | — |
| **Native addons** | `[native_plugins].enabled = false` | — | — |
| **HAProxy** | — | `false` *(requires non-empty allowlist if `true`)* | `false` |
| **`[auth].mode`** | — | `"disabled"` | `"disabled"` (if online) / `"hybrid"` (if offline) |
| **`[bans].enabled`** | — | `false` | `false` |
| **`[luckperms].enabled`** | — | **`true`** (`default-group = "default"`) | `true` |
| **`[telemetry]`** | Profiler HTTP port `0` (disabled) | `tcp-info-enabled = true`, `metrics-bind = ""` | `tcp-info-enabled = true`, `metrics-bind = ""` |
| **`[geyser].enabled`** | — | `false` *(legacy key; use [`docs/GEYSER.md`](GEYSER.md))* | `false` |

Key **IPv4 and forwarding** rules:

- **`xbeichen` listens on IPv4 only:** `--bind <ipv4>`, `server.toml` `bind`, `[rcon].bind`, and `server.properties` `server-ip` accept IPv4 only (empty `server-ip` maps to `0.0.0.0`; `"localhost"` maps to `127.0.0.1`). `rcon_bind_ip` stays on `127.0.0.1` even when the game listener binds `0.0.0.0`, unless `[rcon].bind` overrides it.
- **Point proxy `[servers]` at IPv4 for `xbeichen`:** Although `xbeichen_proxy` accepts bracketed IPv6 (`[::1]:25566`), always configure an IPv4 address (e.g., `"127.0.0.1:25566"` or `"10.0.0.20:25566"`) when targeting `xbeichen`.
- **Forwarding modes:** Use `"modern"` on both sides (HMAC-SHA256; proxy negotiates `v4` when requested, else `v1`). `"legacy"` (BungeeCord) is supported by the proxy only — **not** by `xbeichen`. `"none"` is for isolated loopback testing only.
- **`forwarding.trusted_proxies` (`server.toml`):** Accepts bare IPv4 or RFC 4291 IPv6 literals and rejects an empty array; omitting it trusts local loopback only (`127.0.0.0/8`, `::1`, and IPv4-mapped `::ffff:127.0.0.0/104`). There is no `--trusted-proxies` CLI flag; set it in `server.toml` when the proxy connects from a non-loopback address and also enforce firewall rules on the backend port.
- **Never trust `online-mode = false` publicly:** On `xbeichen`, `online_mode = true` requires `--forwarding modern` + secret because the backend does not perform Mojang authentication. On `xbeichen_proxy`, `Config.defaults()` / `--generate-config` leave `online-mode = false` — explicitly set `online-mode = true` (or use `--generate-gate-config`) for public Mojang-authenticated access.

---

## 4. Deployment Examples

All three topologies use binaries from the **same repository / single archive**. Replace `eula=true` only after you have read and agreed to the [Minecraft EULA](https://aka.ms/MinecraftEULA).

### 4a. Co-Located Single-Host Deploy (`xbeichen_proxy` + `xbeichen`)

Both processes run on one host in separate directories sharing one `0600` secret (`xbeichen_proxy` public on `0.0.0.0:25565`, `xbeichen` loopback-only on `127.0.0.1:25566`):

```bash
mkdir -p ./proxy ./backend
od -An -N32 -tx1 -v /dev/urandom | tr -d ' \n' > ./backend/forwarding.secret
cp ./backend/forwarding.secret ./proxy/forwarding.secret
chmod 600 ./backend/forwarding.secret ./proxy/forwarding.secret

# Record preexisting EULA agreement independently for each binary:
printf 'eula=true\n' > ./backend/eula.txt
printf 'eula=true\n' > ./proxy/eula.txt
```

`./backend/server.toml`:

```toml
bind = "127.0.0.1"
port = 25566
motd = "BeichenMC (MC 26.4.1)"
max_players = 100
view_distance = 6
compression_threshold = 256
online_mode = false
forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["127.0.0.1"] }

[rcon]
enabled = false
bind = "127.0.0.1"
port = 25575
password = ""
```

`./proxy/proxy.toml` (or generate via `BEICHEN_GATE_BIND=0.0.0.0:25565 BEICHEN_GATE_BACKEND_NAME=main BEICHEN_GATE_BACKEND_ADDR=127.0.0.1:25566 BEICHEN_GATE_ONLINE_MODE=true ./xbeichen_proxy --generate-gate-config ./proxy/proxy.toml`):

```toml
bind = "0.0.0.0:25565"
motd = "BeichenMC Proxy"
show-max-players = 100
online-mode = true
force-key-authentication = false
player-info-forwarding-mode = "modern"
forwarding-secret-file = "forwarding.secret"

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

*(Set `[via].default-backend-protocol = 779` when targeting a Java 26.4.1 backend; see Section 5 regarding `via/mappings.bin.zlib`.)*

Validate and start both processes:

```bash
./xbeichen_proxy --config ./proxy/proxy.toml --data-dir ./runtime-data --check-config

# Terminal 1 (backend):
./xbeichen --work-dir ./backend --config ./backend/server.toml \
  --world-dir ./backend/world --vanilla-data ./vanilla-data --worldgen vanilla \
  --plugin-dir ./plugins

# Terminal 2 (proxy):
./xbeichen_proxy --config ./proxy/proxy.toml --data-dir ./runtime-data
```

### 4b. Independent Backend Deploy (`xbeichen` Only)

Run `xbeichen` on a private host (`10.0.0.20`) behind an existing proxy on `10.0.0.10`. Firewall TCP `25566` so **only** `10.0.0.10` can reach it; keep RCON disabled or on `127.0.0.1`:

```toml
# /srv/beichen-backend/server.toml
bind = "10.0.0.20"
port = 25566
online_mode = false
view_distance = 6
compression_threshold = 256
forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["10.0.0.10"] }

[rcon]
enabled = true
bind = "127.0.0.1"
port = 25575
password = "__SET_ON_DEPLOY__"
```

```bash
# After reading and agreeing to https://aka.ms/MinecraftEULA:
printf 'eula=true\n' > /srv/beichen-backend/eula.txt
# Copy the proxy's secret (chmod 600 /srv/beichen-backend/forwarding.secret), then:
./xbeichen --work-dir /srv/beichen-backend --config /srv/beichen-backend/server.toml \
  --world-dir /srv/beichen-backend/world --vanilla-data /srv/beichen-backend/vanilla-data \
  --worldgen vanilla --plugin-dir ./plugins
```

*(For a strictly isolated single-machine dev test without a proxy, pass `--bind 127.0.0.1 --port 25566 --forwarding none` and never expose that port outside loopback.)*

### 4c. Independent Proxy Deploy (`xbeichen_proxy` Only)

Run `xbeichen_proxy` on a public edge host (`0.0.0.0:25565`) pointing at the private IPv4 backend `10.0.0.20:25566`. *(`--generate-gate-config` only allows loopback backends `127.0.0.1`/`localhost`/`::1`; start from `--generate-config` or write `proxy.toml` directly for a separate backend host.)*

```toml
# /srv/beichen-proxy/proxy.toml
bind = "0.0.0.0:25565"
motd = "BeichenMC Edge Proxy"
show-max-players = 100
online-mode = true
player-info-forwarding-mode = "modern"
forwarding-secret-file = "forwarding.secret"

[servers]
main = "10.0.0.20:25566"
try = ["main"]

[via]
enabled = true
min-protocol = 763
max-protocol = 779
default-backend-protocol = 778

[geyser]
enabled = false
```

```bash
# After reading and agreeing to https://aka.ms/MinecraftEULA:
printf 'eula=true\n' > /srv/beichen-proxy/eula.txt
# Install matching secret with chmod 600 /srv/beichen-proxy/forwarding.secret, then:
./xbeichen_proxy --config /srv/beichen-proxy/proxy.toml --data-dir /srv/beichen-proxy/data --check-config
./xbeichen_proxy --config /srv/beichen-proxy/proxy.toml --data-dir /srv/beichen-proxy/data
```

---

## 5. Operator Runtime Data & Mappings (No External Old Source Dependency)

No Mojang assets or runtime tables are committed to git or bundled in releases.

- **`vanilla-data/` (backend):** Extracted locally with the built-in extractor (`pkg/xb_extract`) — **no `beichen-vanilla-extract` or old Rust checkout required**. Requires JDK 25+ and explicit `--accept-eula` (only after agreeing to the Minecraft EULA). Pins Minecraft `26.4.1` (`protocol 779`, `world_version 5141`, server JAR SHA-1 `20079a472e74225dc17f924ae69eb7710b372f58`). Refuses symlinks and non-empty target dirs; validates output via `VanillaData.load` and `SyncedRegistries.load` and writes `.vanilla-assets-stamp.json` and `vanilla-assets-stamp.json`.
  ```bash
  ./xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/server.jar
  ```
  *(Omit `--jar` to download the pinned 26.4.1 server JAR over verified HTTPS from Mojang.)*
- **Proxy `--data-dir` (default: `$BEICHEN_DATA_DIR`, else `<config_dir>/vanilla-data`):** Note that `xbeichen --extract` does **not** generate `via/mappings.bin.zlib` or `auth-registries.bin`. Supply operator runtime files separately and keep them out of git:
  - `via/mappings.bin.zlib` — `BVIA0002` archive required only when client protocol differs from backend protocol (`763–779`; 16-version `763–778` archives are extended with identity hops for `779`).
  - `auth-registries.bin` — registry snapshot required only when `[auth].mode` is `"hybrid"` or `"offline"`.
  - `permissions.json` *(optional)* — static group/user nodes when `[luckperms].enabled = true` (default `true`).
  - `punishments.json` *(optional, auto-created on mutation)* — local JSON moderation store when `[bans].enabled = true`.
  - `skins.json` *(optional)* — local skin cache when `[skins].enabled = true`.
  - `server-icon.png` *(optional)* — looked up in config directory first, then `--data-dir`.
- **Bedrock / Geyser assets:** Not used natively by `xbeichen_proxy`. Manage GeyserMC files separately per [`docs/GEYSER.md`](GEYSER.md).

---

## 6. CLI Flag & Configuration Reference

### `xbeichen_proxy` CLI Flags (`pkg/xb_proxy_core/config_emit.blood`)

```text
xbeichen_proxy [--config <proxy.toml|velocity.toml>] [--data-dir <dir>] [--accept-eula] [--check-config] [nogui]
xbeichen_proxy --generate-config <out.toml>
xbeichen_proxy --generate-gate-config <proxy.toml>
```

| Flag / Env | Description |
|---|---|
| `--config`, `-c <path>`, `--config=<path>` | Config file (default: `proxy.toml`, then `velocity.toml` in cwd) |
| `--data-dir <dir>`, `--data-dir=<dir>` | Operator runtime data dir (default: `$BEICHEN_DATA_DIR`, else `<config_dir>/vanilla-data`) |
| `--accept-eula` | Explicitly signal preexisting Minecraft EULA agreement for this run |
| `--check-config` | Strictly validate config and secret without EULA prompt, `eula.txt` writes, or binding sockets |
| `--generate-config <path>` | Write stock `proxy.toml` (refuses overwrite; parent dir must exist; `online-mode = false` in stock template) |
| `--generate-gate-config <path>` | Write standalone edge-gate config (refuses overwrite; creates parent dirs; loopback backend only, no overlap with `bind`) |
| `nogui`, `--nogui`, `-nogui` | Accepted and ignored for launcher compatibility |
| `-h`, `--help` | Show usage and exit |
| `BEICHEN_ACCEPT_EULA` | `1` / `true` / `yes` signals preexisting EULA agreement |
| `BEICHEN_DATA_DIR` | Fallback runtime data directory when `--data-dir` is omitted |
| `BEICHEN_GATE_BIND` / `BACKEND_NAME` / `BACKEND_ADDR` / `ONLINE_MODE` / `SECRET_FILE` | Controls `--generate-gate-config` (defaults: `0.0.0.0:25565`, `standalone`, `127.0.0.1:25566`, `true`, `forwarding.secret`) |

`SIGHUP` reloads `proxy.toml` strictly via `parse_reload_config` and rejects changes to restart-only fields (`bind`, `geyser.*`, `online-mode`, `force-key-authentication`, `player-info-forwarding-mode`, `forwarding-secret*`, `advanced.haproxy-*`, `auth.mode`, auth policy, `bans.file`, `telemetry.metrics-bind`).

### `xbeichen_proxy` Configuration Sections (`proxy.toml` / `velocity.toml`)

- **Core:** `bind`, `motd`, `brand-prefix`, `show-max-players`, `sample-players-in-ping`, `online-mode` (default `false` in `Config.defaults()`), `force-key-authentication`, `player-info-forwarding-mode` (`"modern"` / `"legacy"` / `"none"`), `forwarding-secret`, `forwarding-secret-file`, `[servers].<name>`, `[servers].try`, `[forced-hosts].<host>`, `[forced-host-motds].<host>`.
- **`[advanced]`:** `compression-threshold` (`256`), `compression-level` (`2`, `0..=9`), `login-ratelimit` (`3000`), `connection-timeout` (`5000`), `read-timeout` (`30000`), `haproxy-protocol` (`false`), `haproxy-trusted-proxies` (non-empty required when enabled), `accepts-transfers` (`false`), `strip-chat-signing` (`false`), `bungee-plugin-message-channel` (`true`), `failover-on-unexpected-server-disconnect` (`true`).
- **`[via]` & `[via.backend-protocols]`:** `enabled` (`true`), `min-protocol` (`763`), `max-protocol` (`779`), `default-backend-protocol` (`778`; set `779` for 26.4.1 backend), per-backend overrides.
- **`[auth]`:** `mode` (`"disabled"` default, `"online"`, `"offline"`, `"hybrid"`), `database` (`mysql://` or `mariadb://` DSN, never echoed), `schema` (`"authme_fastlogin"`), `authme-table` (`"authme"`), `fastlogin-table` (`"premium"`), `write-hash` (`"auto"`), `rehash-on-login` (`false` required), `registry-path` (`"auth-registries.bin"`), `auto-detect-mojang-premium`, `auto-register-unknown`, `auto-login-premium`, `premium-uuid`, `name-change-check`, `fail-closed-on-mojang-error`, `mojang-request-limit-per-10m`, `sessions-enabled`, `session-ttl-secs`, `auth-timeout-secs`, `reminder-interval-secs`, `max-login-attempts`, `kick-on-wrong-password`, `force-single-session`, `prevent-other-case`, `max-reg-per-ip`, `min-password-len`, `max-password-len`, `register-require-confirm`, `registration-enabled`, `kick-non-registered`, `switch-mode`, `bruteforce-max-attempts`, `bruteforce-window-secs`, `bruteforce-tempban-secs`, `require-totp-for-premium`, `isolate-premium-collisions`. Unsupported options (`fastlogin-database`, `auto-create-tables = true`, `second-attempt-cracked = true`, `floodgate-policy != "require-auth"`, `max-login-per-ip > 0`, `unrestricted-names`, `allow-restricted-users = true`, `restricted-users`, `require-totp-for-permission`, custom Mojang URLs) fail closed. *(Note: `pkg/xb_ossl/package.blood` links pinned, symbol-prefixed static AWS-LC libraries `anomaly_awslc_ssl` and `anomaly_awslc_crypto` rather than system `ssl`/`crypto`. `pkg/xb_ossl/c_shim/xb_ossl.c` includes `xb_login_db.inc` and `xb_login_password.inc`, which lazily load `libmariadb.so.3`, `libcrypt.so.1`, and `libargon2.so.1` at runtime via `dlopen` on Linux — `libmariadb.dll` and `libargon2.dll` via `LoadLibraryExW` on Windows; PBKDF2-SHA256, AuthMe SHA-256, and TOTP use AWS-LC directly — so no build-time DB or password link libraries are required.)*
- **`[bans]`:** `enabled` (`false`), `file` (`"punishments.json"`). Staff-only moderation notifications (`ab.notify.<action>` / `ab.notify.*` / `beichen.mod.notify` / `beichen.proxy.admin`).
- **`[antibot]` (alias `[anti-bot]`):** `enabled` (`false`), `max-connections-per-ip` (`16`), `max-global-connections` (`2000`), `connections-per-ip-per-minute` (`30`), `ping-before-join` (`false`), `ping-ttl-secs` (`120`), `blocked-ips` (`[]`).
- **`[limbo]` & `[limbo.restart-titles]`:** `enabled` (`false`), `reconnect-on-backend-drop` (`true`), `verify-timeout-secs` (`60`), `verify-cache-ttl-secs` (`3600`), `reconnect-max-wait-secs` (`180`), `brand` (`"XBeichen Proxy"`), plus restart policy keys (`restart-servers`, `restart-world`, `reconnect-on-initial-offline`, `reconnect-poll-ms`, `reconnect-min-wait-ms`, `reconnect-ready-delay-ms`, `reconnect-batch-size`, `reconnect-batch-interval-ms`).
- **`[skins]`:** `enabled` (`false`). **`[luckperms]`:** `enabled` (`true`), `default-group` (`"default"`), `[luckperms.groups]`, `[luckperms.users]`.
- **`[plhide]` & `[plhide.groups.<name>]`:** `enabled` (`false`), `mode` (`"blacklist"` / `"whitelist"`), `commands` (`[]`), `bypass-permission` (`"beichen.plhide.bypass"`).
- **`[telemetry]`:** `tcp-info-enabled` (`true`), `tcp-info-channel` (`"beichen:tcp_info"`), `tcp-info-interval-ms` (`250`, min `50`), `metrics-bind` (`""`, Prometheus `GET /metrics`).
- **`[geyser]`:** Legacy keys retained (`enabled = false`); **do not enable** expecting native Bedrock support — see [`docs/GEYSER.md`](GEYSER.md).

### `xbeichen` CLI Flag Reference (`apps/xbeichen/main.blood`)

Config precedence: `CLI > server.toml > server.properties > config/paper-*.yml > defaults`. Value flags also accept `--flag=<value>`; boolean flags reject `=<value>`.

| Flag | Description |
|---|---|
| `-h`, `--help` | Show usage and exit |
| `--config <path>` | Explicit `server.toml` path (error if missing) |
| `--work-dir <dir>` | Working directory containing `eula.txt` and runtime state (default: `.`) |
| `--generate-config` | Write default `server.toml` (and `server.properties` if absent) and exit; cannot combine with `--extract`, `--supervised`, `--hot-standby`, `--out`, `--jar`, `--accept-eula`, or runtime flags |
| `--extract`, `--extract-eula` | Extract `vanilla-data/` via built-in `pkg/xb_extract` (requires `--accept-eula`; cannot combine with `--supervised`, `--hot-standby`, or runtime flags) |
| `--out <dir>` | Output directory for `--extract` (default: `<work-dir>/vanilla-data` if `--work-dir` is explicit and not `.`, else `./vanilla-data`) |
| `--jar <path>` | Optional local MC 26.4.1 server JAR for `--extract` (omit to download verified JAR over HTTPS) |
| `--accept-eula` | Explicitly signal preexisting Minecraft EULA agreement without modifying `eula.txt` |
| `--supervised` | Run supervisor mode (`xb_server.run_supervisor`) |
| `--hot-standby <fd>` | Internal hot-restart standby inherited listener FD (`>= 0`) |
| `--bind <ipv4>` | Game listener **IPv4** address (default: `127.0.0.1`) |
| `--port <port>` | Game listener TCP port (`0..=65535`, default: `25565`) |
| `--rcon-port <port>` | Optional Source RCON TCP port (`0..=65535`; disabled by default; binds `127.0.0.1` unless `[rcon].bind` is set) |
| `--rcon-password <pw>` | Source RCON password (required non-empty when RCON is enabled) |
| `--forwarding <none\|modern>` | Proxy forwarding mode (use `modern` behind `xbeichen_proxy`; `legacy` is not supported) |
| `--velocity-secret <secret>` | Inline modern forwarding secret *(mutually exclusive with `--velocity-secret-file`)* |
| `--velocity-secret-file <path>` | File containing shared modern forwarding secret *(preferred)* |
| `--vanilla-data <dir>` | Path to locally extracted `vanilla-data/` (auto-detected at `<work-dir>/vanilla-data` if valid) |
| `--world-dir <dir>` | Persistent Anvil `.mca` world directory |
| `--generator <flat\|vanilla>` | Terrain generator mode (`ServerConfig.default()` starts as `flat`; generated `server.properties` sets `minecraft:normal` -> `vanilla`) |
| `--worldgen <vanilla\|flat>` | Select worldgen profile and matching generator mode (CLI sets both; `ServerConfig.default()` has `"legacy"`) |
| `--seed <i64>` | 64-bit world generation seed |
| `--dimension <overworld\|nether\|the_end>` | Initial world dimension |
| `--view-distance <1..=16>` | View distance in chunks (default: `4`) |
| `--simulation-distance <1..=32>` | Simulation distance in chunks |
| `--difficulty <0..=3\|name>` | Difficulty (`peaceful`/`easy`/`normal`/`hard` or `0..=3`, default: `normal`) |
| `--gamemode <0..=3\|name>` | Default gamemode (`survival`/`creative`/`adventure`/`spectator` or `0..=3`, default: `survival`) |
| `--pvp <true\|false>` | Enable or disable PvP (default: `true`) |
| `--online-mode <true\|false>` | Default `false`; `true` requires `--forwarding modern` + secret (no Mojang auth on backend) |
| `--white-list <true\|false>` | Override whitelist setting |
| `--spawn-protection <blocks>` | Spawn protection radius (`0..=u32::MAX` on CLI; `0..=30,000,000` in config files) |
| `--paper-per-player-mob-spawns <true\|false>` | Override Paper per-player mob spawns |
| `--paper-shield-blocking-delay <ticks>` | Override Paper shield blocking delay (`0..=u32::MAX` on CLI; `0..=72,000` in config files) |
| `--paper-allow-player-cramming-damage <true\|false>` | Override Paper player cramming damage |
| `--motd <text>` | Server MOTD |
| `--compression <threshold>` | Packet zlib compression threshold (`-1..=2,097,151`; `-1` disables; default: `256`) |
| `--max-players <n>` | Maximum concurrent players (`1..=2,147,483,647`, default: `100`) |
| `--threads <1..=256>` | Worker thread count (re-execs with `BLOOD_THREADS=<n>`) |
| `--max-ticks <n>` | Stop cleanly after `n` ticks |
| `--tui` | Enable the 1 Hz ANSI terminal metrics dashboard (`pkg/xb_tui`) |
| `--enable-demo-static` | Enable static demo plugin |
| `--plugin <name=path.so>` | Load a Tier-B hot-reload Blood plugin `.so` at startup (repeatable) |
| `--plugin-dir <dir>` | Directory of Tier-B hot-reload Blood plugins |
| `--native-plugins` | Enable native addon loader |
| `--native-plugin-dir <dir>` | Directory of native addons |
| `--native-plugin <path>` | Load a native addon at startup |
| `--profiler` | Enable zero-alloc tick profiler at startup |
| `--profiler-port <port>` | Bind loopback HTTP `/metrics` server (`0` disables) |
| `--replay-dir <dir>` | Enable replay recorder using `<dir>` |
| `--http-test-loopback <port>` | Loopback HTTP test port (`1..=65535`; CLI/runtime only) |
| `nogui`, `--nogui`, `-nogui` | Accepted and ignored for launcher compatibility |

Environment variable: `BEICHEN_BUG_REPORTS` (`1`, `true`, `TRUE`, `yes`, `YES`) enables bug reports (disabled by default).

---

## 7. RCON Administration

| Command | Purpose |
|---|---|
| `help` | List available RCON commands |
| `list` / `status` / `tps` | Inspect online players, uptime, and rolling tick latency |
| `save-all` | Flush dirty Anvil chunks to disk |
| `xchunks` | Show loaded, dirty, ticketed, and flushing chunk counts |
| `xsetblock` / `xgetblock` / `xlight` | Inspect or mutate block states and sky/block light levels |
| `xplugins` / `xload` / `xreload` / `xunload` | Manage Tier-A/Tier-B Blood plugins live |
| `xmods` / `xmod_safety` / `xrollback` / `xunquarantine` | Inspect and manage `.xbmod` mods and safety quarantine/rollback |
| `hotrestart` | Request a live zero-drop hot restart |
| `stop` | Gracefully save world chunks, unload plugins, and shut down |

---

## 8. Security Checklist

- Bind `xbeichen` to `127.0.0.1` (or a private IPv4 VLAN/VPN) and firewall backend port `25566` and RCON port `25575`.
- Explicitly set `online-mode = true` on `xbeichen_proxy` (since `Config.defaults()` / `--generate-config` default to `false`) unless intentionally running hybrid/offline auth behind proper controls.
- Keep `player-info-forwarding-mode = "modern"` on `xbeichen_proxy`, `--forwarding modern` on `xbeichen`, `0600` secret files, and explicit `forwarding.trusted_proxies` in `server.toml`.
- If running behind a reverse proxy or DDoS shield, set `haproxy-protocol = true` **and** a non-empty `haproxy-trusted-proxies` allowlist (the proxy fails closed otherwise).
- Never commit `eula=true`, forwarding secrets, RCON passwords, DSNs, or operator runtime data (`vanilla-data/`, `via/mappings.bin.zlib`, `auth-registries.bin`).
- Keep the system CA trust store current. Apply AWS-LC fixes by upgrading the server and proxy binaries.
- For server-side HTTPS integrations, use certificates with a matching subject alternative name. An explicit `SSL_CERT_FILE` takes priority over `SSL_CERT_DIR`. If you set only `SSL_CERT_DIR`, every listed directory must exist and contain the expected hashed CA files. The server does not silently fall back to system trust for a broken override.
- For Bedrock crossplay via the real Java GeyserMC add-on, follow the security guidance in [`docs/GEYSER.md`](GEYSER.md).

---

## 9. Tested vs Still Pending

| Item | Status |
|---|---|
| `xbeichen` backend EULA gate, config precedence, IPv4 bind, RCON loopback default, `xb_extract` source contract | Inspected in this checkout; unit tests previously passed on pre-merge backend (`988/988`) |
| `xbeichen_proxy` CLI (`--generate-config`, `--generate-gate-config`, `--check-config`), strict TOML reload, AWS-LC boundary, `v1–v4` forwarding | Use `--check-config` before switching a proxy. |
| Single-archive staging of `xbeichen_proxy` (`tools/stage_release.sh`, `.github/workflows/release.yml`) | Implemented for `linux-x86_64` and `linux-arm64` (`--plugin-set full` default in `stage_release.sh` = 27 plugins; `--plugin-set priority` = 14 shipped, 13 deferred); manual assets on this tag are Linux-only (`SHA256SUMS` + `linux-x86_64` tarball, `SHA256SUMS-linux-arm64` + `linux-arm64` tarball) |
| Windows native build, DLL loading & runtime | **Unverified** — no native Windows build or test run claimed |
| Removal of stale `xb_geyser` dep/reference in `apps/xbeichen_proxy/` | **Done** (`apps/xbeichen_proxy/package.blood` and `main.blood` contain no `xb_geyser` reference) |
| DB/password support in `pkg/xb_ossl` for `[auth]` `hybrid`/`offline` | **Implemented via runtime `dlopen`** (`libmariadb.so.3`, `libcrypt.so.1`, `libargon2.so.1`; AWS-LC linked statically as `anomaly_awslc_ssl` / `anomaly_awslc_crypto`); live DB/auth runtime tests **Pending** |
| `tools/check-arch.sh` `TIER_MAP` for proxy packages | **Registered** (all 5 proxy packages in `TIER_MAP`, Gate `[d]` lint targets, and Gate `[e]` FFI contracts; `86` total packages) |
| Combined-workspace build, E2E multi-version (`763–779`) & 26.4.1 parity verification | **Pending** (do not overclaim parity) |
