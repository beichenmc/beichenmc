# Deploying BeichenProxy (`beichenmc-proxy`)

This directory contains production configuration templates for deploying
**`beichenmc-proxy`** in front of **Minecraft 26.4 (protocol 778)**
[BeichenMC](https://github.com/beichenmc/beichenmc) (or Paper/Purpur) backends
with native **Java Edition 1.20–26.4** translation (`beichen-via`), Auth/Limbo,
Moderation, and Anti-Bot — **zero JVM, zero Velocity JARs, and zero ViaVersion
JARs required** (plus an experimental/beta `[geyser]` Bedrock bridge module).

```mermaid
flowchart LR
  J["Java Clients<br/>1.20–26.4 (763–778)"] -->|"TCP :25577"| P["beichenmc-proxy (Rust)<br/>beichen-via + Auth/Limbo<br/>Bans + AntiBot + PlHide"]
  B["Bedrock Clients<br/>RakNet v11 / WebRTC NetherNet"] -->|"UDP/TCP :19132"| G["beichen-geyser (embedded)<br/>ES384 JWT + Floodgate XUID<br/>Live World/Item/Entity Bridge"]
  G --> P
  P -->|"Velocity Modern HMAC-SHA256<br/>MC 26.4 (proto 778)"| S["BeichenMC Backend<br/>127.0.0.1:25600 / :25610"]
  P -->|"Prometheus /metrics"| M["127.0.0.1:9102"]
```

## Files in This Directory

| File | Purpose |
|---|---|
| `beichenmc-proxy.toml` | Full production template enabling `[via]`, `[geyser]` + `[geyser.signaling]`, `[auth]`, `[bans]`, `[skins]`, `[luckperms]`, `[antibot]`, `[limbo]`, `[plhide]`, and `[telemetry]`. |
| `velocity.toml` | Minimal **Velocity drop-in compatibility** template (`beichenmc-proxy --config velocity.toml`) for teams migrating straight from Velocity. |
| `forwarding.secret.template` | Placeholder template — copy to `forwarding.secret`, replace with a random ≥16-byte secret, and **never commit**. |

---

## 1. Build & One-Time Runtime Data Extraction

Compiling `beichenmc-proxy` requires **zero Java and zero Mojang assets**:

```bash
cargo build --profile dist -p beichen-proxy --bin beichenmc-proxy
```

Before starting the proxy for the first time, extract the required Minecraft
26.4 runtime tables into `./vanilla-data/` (requires **Java 25** and acceptance
of the [Minecraft EULA](https://aka.ms/MinecraftEULA)):

```bash
./target/dist/beichenmc-proxy --extract --accept-eula
# Custom output path:
./target/dist/beichenmc-proxy --extract --data-dir /srv/beichen/vanilla-data --accept-eula
```

See [`docs/EULA_COMPLIANCE.md`](../../docs/EULA_COMPLIANCE.md) for details.

---

## 2. Production Deployment Steps

1. **Stage config & forwarding secret** on the proxy host:
   ```bash
   cp deploy/proxy/beichenmc-proxy.toml /srv/beichen/proxy.toml
   openssl rand -hex 24 | tr -d '\n' > /srv/beichen/forwarding.secret
   chmod 600 /srv/beichen/forwarding.secret
   ```
   Copy the exact secret string inside `forwarding.secret` (no trailing newline)
   into every MC 26.4 BeichenMC backend's forwarding configuration, and set
   `online-mode=false` + `server-ip=127.0.0.1` in each backend's `server.properties`
   (standalone `beichenmc` defaults to `online-mode=true` on first boot and rejects
   combining `online-mode=true` with Velocity forwarding).
2. **Edit `/srv/beichen/proxy.toml`:**
   - Replace every `__SET_ON_DEPLOY__` placeholder (DB credentials, optional Redis
     URL, optional `geyser.forwarding-secret` if connecting Bedrock directly to a
     backend).
   - Point `[servers]` at your MC 26.4 (protocol 778) backends.
   - Keep `[via]` at `min-protocol = 763` (`1.20`) through `max-protocol = 778`
     (`26.4`), `default-backend-protocol = 778`. Native 26.4 clients use the
     zero-copy passthrough path automatically.
   - **Enable Bedrock (`[geyser]`):**
     - Set `enabled = true`, `bind = "0.0.0.0:19132"`, `transport = "both"` (runs
       RakNet v11 UDP and pure-Rust `str0m` WebRTC/NetherNet on the same UDP
       port, plus built-in HTTP/WS signaling on TCP `19132`).
     - Set `[geyser.signaling] advertise-addresses = ["<your-public-ip>"]` on
       public edge nodes so WebRTC/NetherNet clients receive reachable ICE host
       candidates.
     - Keep `auth-type = "floodgate"` so `beichen-geyser` enforces full ES384
       P-384 Xbox Live JWT certificate chain validation anchored to Mojang's
       Bedrock root key and derives Floodgate-compatible XUID UUIDs
       (`00000000-0000-0000-0009-<xuid>`) with prefix `B_`.
     - Leave `java-backend = ""` to bridge Bedrock players through the proxy's
       own Java listener (giving them routing, `[bans]`, `[limbo]`, etc.), or
       point `java-backend` directly at a MC 26.4 backend with
       `forwarding-mode = "modern"` and `forwarding-secret` set.
   - If running behind HAProxy, set `advanced.haproxy-protocol = true` **and**
     populate `advanced.haproxy-trusted-proxies` (fail-closed CIDR allowlist).
3. **Validate config before starting** (verifies TOML syntax, secret length, and
   HAProxy allowlist without opening sockets):
   ```bash
   ./target/dist/beichenmc-proxy --config /srv/beichen/proxy.toml --check-config
   ```
4. **Firewall rules:**
   - **Publicly exposed:** `25577/tcp` (Java 1.20–26.4), plus `19132/udp` and
     `19132/tcp` when `[geyser]` is enabled (`transport = "both"`).
   - **Private / loopback only:** every backend MC 26.4 port (`25600`, `25610`,
     …), Prometheus `[telemetry] metrics-bind` (`127.0.0.1:9102`), MySQL/MariaDB,
     and Redis.
5. **Run & operate:**
   ```bash
   # Optional: pin worker threads on small edge VPSes (e.g. 2–4 vCPU)
   TOKIO_WORKER_THREADS=4 ./target/dist/beichenmc-proxy \
     --config /srv/beichen/proxy.toml \
     --data-dir /srv/beichen/vanilla-data
   ```
   - Send `SIGHUP` (`kill -HUP <pid>`) or run `reload` in stdin console /
     `/proxy reload` in-game to hot-reload routing, MOTD, `server-icon.png`,
     PlHide, Anti-Bot, and LuckPerms permissions without disconnecting players.
   - Migrate an existing AuthMe/FastLogin/LimboAuth/nLogin database with zero
     password resets via `beichenmc-proxy --migrate-auth --from ... --to ... --dry-run`.

---

## 3. Velocity Modern Forwarding Specification (MC 26.4 / Protocol 778 Backends)

When `player-info-forwarding-mode = "modern"`, `beichenmc-proxy` authenticates
the player at the edge and connects to the MC 26.4 (protocol 778) backend in
offline mode, delivering verified player identity (UUID, client IP, and signed
skin `textures` properties) over a single Login-phase plugin message.

### 3.1 Message Flow

1. Client → `beichenmc-proxy`: Handshake + Login Start (proxy performs Mojang
   online-mode auth, `[auth]` hybrid/offline flow, or `beichen-geyser` ES384
   Xbox Live JWT verification).
2. `beichenmc-proxy` → MC 26.4 backend: Handshake (protocol 778) + Login Start.
3. Backend → `beichenmc-proxy`: **`Login Plugin Request`** (`CustomQuery`),
   channel **`velocity:player_info`**, payload = empty (`0` bytes, implying
   version `1`) or `1` byte requesting forwarding version `1`–`4` (recommended:
   `0x04`). MUST be sent before `Login Finished`.
4. `beichenmc-proxy` → backend: **`Login Plugin Response`** (`CustomQueryAnswer`,
   matching transaction ID, `successful = true`), payload =
   `HMAC-SHA256 signature (32 bytes) || forwarding data`.
5. Backend verifies the HMAC in constant time; on any mismatch, missing
   response, or `successful = false`, the backend MUST disconnect immediately so
   no direct client can spoof identity.

### 3.2 Signature Verification

- **Algorithm:** `HMAC-SHA256`, key = raw UTF-8 bytes of `forwarding.secret`
  (trailing `\r`/`\n` stripped; `beichenmc-proxy` enforces ≥16 bytes and rejects
  `__SET_ON_DEPLOY__`).
- **Input:** all response payload bytes **after** the 32-byte signature
  (`response_payload[32..]`).
- **Check:** constant-time comparison of `response_payload[0..32]` against
  `HMAC_SHA256(secret, response_payload[32..])`.

### 3.3 Payload Layout (After the 32-Byte Signature)

All integers are VarInts, strings are VarInt-length-prefixed UTF-8, UUIDs are
16 raw bytes (two big-endian `i64`s), and byte arrays are VarInt-length-prefixed:

| Field | v1 | v2 | v3 | v4 |
|---|:---:|:---:|:---:|:---:|
| `version`: VarInt (negotiated forwarding version, `1..=4`) | ✓ | ✓ | ✓ | ✓ |
| `client address`: String (player IP address) | ✓ | ✓ | ✓ | ✓ |
| `player uuid`: UUID (Mojang, Floodgate XUID, or offline v3 UUID) | ✓ | ✓ | ✓ | ✓ |
| `username`: String (≤16 chars) | ✓ | ✓ | ✓ | ✓ |
| `properties`: VarInt count, then `(name, value, has_signature, [signature])` (carries `textures` skin payload) | ✓ | ✓ | ✓ | ✓ |
| `key expiry` (`i64` millis) + `public key` (`byte[]`) + `key signature` (`byte[]`) | – | ✓ | ✓ | – |
| `has signer uuid` (`bool`) + `signer uuid` (`UUID` if true) | – | – | ✓ | – |

### 3.4 Backend Security Checklist

- Set `online-mode = false` on the MC 26.4 backend and enable Velocity modern
  forwarding with the exact same `forwarding.secret`.
- **Firewall the backend port** so only the proxy host (or loopback) can reach
  it.
- Never commit `forwarding.secret`, live `proxy.toml` files, database passwords,
  or `./vanilla-data/`.
