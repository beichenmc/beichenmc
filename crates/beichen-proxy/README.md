# `beichenmc-proxy` + `beichen-via` + `beichen-geyser`

High-performance standalone **Rust Velocity-compatible Minecraft proxy** with native **Bedrock Edition `1.26.66` (protocol `2225`)** support (`crates/beichen-geyser` powered by shared `crates/beichen-bedrock`: pure-Rust WebRTC/NetherNet + RakNet v11, Minecraft Services OIDC `RS256` JWKS + legacy ES384 P-384 auth, ECDH P-384 AES-256-CTR + SHA-256 MAC encryption, Floodgate XUIDs, live block/item/entity translation), a built-in bidirectional **Java 1.20 – 26.3 (`protocols 763..=777`)** translator (`crates/beichen-via`), 3-in-1 **FastLogin + LimboAuth + AuthMe** (`crates/beichen-auth`), **AdvancedBan / LibertyBans** moderation (`crates/beichen-bans`), **Zero-Kick Reconnect Limbo**, **SkinsRestorer** (with instant in-game `/skin` refresh), **LuckPerms** (MySQL + join sync + Redis Pub/Sub), **Anti-Bot firewall**, **full Brigadier PlHide**, **interactive stdin console**, **BungeeCord plugin messaging**, **Prometheus `/metrics`**, and **Linux kernel `TCP_INFO` telemetry forwarding** (`beichen:tcp_info`).

Replaces the entire Java edge stack (**Velocity + ViaVersion + ViaBackwards + Geyser + Floodgate + LimboAPI + LimboAuth/VeloAuth + FastLogin + AuthMe + AdvancedBan + SkinsRestorer + LuckPerms-Velocity + Sonar + PlHide**) with a single native binary running in **~21 MiB idle RSS / ~65 MiB steady RSS at 50 mixed-version players**.

---

## Supported Protocol Matrix (`beichen-via`)

All 15 Minecraft protocol versions from **1.20 through 26.3** are supported bidirectionally (both **ViaBackwards** `client < backend` and **ViaVersion** `client > backend`), with an automatic **zero-copy fast path** whenever `client_proto == backend_proto`:

| Minecraft Version | Protocol | Direction vs 26.3 Backend | Direction vs 1.20 Backend |
|---|:---:|---|---|
| `1.20 / 1.20.1` | `763` | ViaBackwards (`777 -> 763`) | Zero-copy passthrough |
| `1.20.2` | `764` | ViaBackwards (`777 -> 764`) | ViaVersion (`763 -> 764`) |
| `1.20.3 / 1.20.4` | `765` | ViaBackwards (`777 -> 765`) | ViaVersion (`763 -> 765`) |
| `1.20.5 / 1.20.6` | `766` | ViaBackwards (`777 -> 766`) | ViaVersion (`763 -> 766`) |
| `1.21 / 1.21.1` | `767` | ViaBackwards (`777 -> 767`) | ViaVersion (`763 -> 767`) |
| `1.21.2 / 1.21.3` | `768` | ViaBackwards (`777 -> 768`) | ViaVersion (`763 -> 768`) |
| `1.21.4` | `769` | ViaBackwards (`777 -> 769`) | ViaVersion (`763 -> 769`) |
| `1.21.5` | `770` | ViaBackwards (`777 -> 770`) | ViaVersion (`763 -> 770`) |
| `1.21.6` | `771` | ViaBackwards (`777 -> 771`) | ViaVersion (`763 -> 771`) |
| `1.21.7 / 1.21.8` | `772` | ViaBackwards (`777 -> 772`) | ViaVersion (`763 -> 772`) |
| `1.21.9 / 1.21.10` | `773` | ViaBackwards (`777 -> 773`) | ViaVersion (`763 -> 773`) |
| `1.21.11` | `774` | ViaBackwards (`777 -> 774`) | ViaVersion (`763 -> 774`) |
| `26.1 / 26.1.1 / 26.1.2` | `775` | ViaBackwards (`777 -> 775`) | ViaVersion (`763 -> 775`) |
| `26.2` | `776` | ViaBackwards (`777 -> 776`) | ViaVersion (`763 -> 776`) |
| `26.3` | `777` | Zero-copy passthrough | ViaVersion (`763 -> 777`) |

Runtime Minecraft 26.3 tables are extracted locally into `./vanilla-data/` via `./beichenmc-proxy --extract --accept-eula` (`--data-dir` / `BEICHEN_DATA_DIR`), and `beichen-via` loads `via/mappings.bin.zlib` at runtime. No GPL ViaVersion/ViaBackwards source code is used.

---

## Native Bedrock Crossplay (`beichen-bedrock` + `beichen-geyser`)

Bedrock Edition clients connect natively to `beichenmc-proxy` (via `[geyser]`) or directly to standalone `beichenmc` (via `[bedrock]`), sharing the same **`crates/beichen-bedrock`** protocol, transport, cryptography, and mapping core:

- **Target Version & Protocol**: Bedrock Edition **`1.26.66`** (**protocol `2225`**, with legacy `944` fallback).
- **Transports**: Pure-Rust **NetherNet WebRTC** (ICE/DTLS/SCTP + built-in HTTP/WS signaling on `[geyser.signaling]`) and **RakNet v11 UDP** multiplexed on a single port (`transport = "both"`).
- **Authentication & Encryption**: Minecraft Services **OIDC (`RS256` JWKS)** + legacy Mojang ES384 P-384 Xbox Live JWT verification, Floodgate XUID UUID derivation, and **ECDH P-384 + AES-256-CTR + truncated SHA-256 MAC** session encryption (`ServerToClientHandshake` / `ClientToServerHandshake`).
- **EULA-Gated Runtime Mappings**: Generate `./vanilla-data/bedrock/mappings.bin.zlib` locally via `beichenmc --extract-bedrock --accept-eula` (or `cargo xtask extract-bedrock --accept-eula`) for full Java 26.3 -> Bedrock `1.26.66` FNV-1a block states, items, entities, biomes, sounds, particles, and effects.

---

## Quick Start

Drop-in compatible with existing `velocity.toml` files OR extended `beichenmc-proxy.toml`:

```bash
# Validate config without binding ports
beichenmc-proxy --config deploy/proxy/velocity.toml --check-config
beichenmc-proxy --config deploy/proxy/beichenmc-proxy.toml --check-config

# Run proxy (pin worker threads on small edge nodes, e.g. 2-4 vCPU)
TOKIO_WORKER_THREADS=4 beichenmc-proxy --config deploy/proxy/beichenmc-proxy.toml
```

### Live Server Switching, Auth, Moderation & Console Commands
- **Proxy**: `/server [name]`, `/hub` (`/lobby`), `/glist`, `/find <player>`, `/send <player|all|current> <server>`, `/alert <message>`, `/proxy status|reload`
- **Skins**: `/skin <name|clear>` — fetches signed Mojang textures and performs an instant zero-disconnect live skin refresh via Configuration re-entry
- **Auth (`beichen-auth`)**: `/register`, `/login`, `/changepassword`, `/logout`, `/unregister`, `/premium`, `/cracked`, `/2fa` (`/totp`), `/email`, plus admin `/beichenauth` (`/authme`, `/limboauth`, `/fastlogin`)
- **Moderation (`beichen-bans`, AdvancedBan 1:1)**: `/ban`, `/tempban`, `/ipban`, `/tempipban`, `/mute`, `/tempmute`, `/warn`, `/tempwarn`, `/kick`, `/unban`, `/unipban`, `/unmute`, `/unwarn`, `/check`, `/history`, `/warns`, `/banlist`, `/change-reason`
- **Interactive Stdin Console (Pterodactyl)**: Supports `stop`/`end`/`shutdown`, `help`, `reload`, `proxy status`, `glist`, `find`, `send`, `alert`, all `beichen-auth` admin commands, and all `beichen-bans` commands directly on `stdin`.

---

## Velocity Parity Details

- **Full Brigadier PlHide & Proxy Command Tab-Completion**: Rewrites `ClientboundCommands` trees including all Mojang argument parser nodes across every version `1.20..26.3` on **both** zero-copy passthrough and `beichen-via` translated paths.
- **Local `server-icon.png` Favicon**: Loads `server-icon.png` next to the config file (or cwd), validates PNG header & size (`<= 256 KiB`), caches as `data:image/png;base64,...`, and refreshes automatically on `SIGHUP` or `reload`.
- **Rate Limiting, Compression & Kernel Socket Flags**: Enforces `advanced.login-ratelimit`, `command-rate-limit`, `tab-complete-rate-limit`, `compression-level`, `enable-reuse-port` (`SO_REUSEPORT`), and `tcp-fast-open` (`TCP_FASTOPEN` on Linux). HAProxy `v2 LOCAL` (`check-send-proxy`) health checks bypass anti-bot per-IP limits automatically.
- **Native FreedomChat + SignedVelocity (`advanced.strip-chat-signing`)**: Strips client/server chat signatures (`ChatSessionUpdate` dropped, `ChatCommandSigned` → `ChatCommand`, `Chat` unsigned, `Login.enforces_secure_chat = false`, `PlayerChat` → `DisguisedChat` + immediate backend `ChatAck(1)`) so muting and proxy commands never desync signed-chat Paper/Purpur backends.
- **Full MiniMessage + Legacy MOTD**: Supports `<gradient:#c1:#c2>`, `<#rrggbb>`, named colors, bold/italic/underlined/strikethrough/obfuscated, `<newline>`, and `&`/`§` legacy codes.
- **1.20.5+ Transfer, Login/Config/Play Cookies & Resource Pack Isolation**: Handles `Transfer` handshake intent (`next_state == 3` gated on `accepts-transfers`), `ClientboundTransfer`, Cookie passthrough across Login (relayed via Configuration), Configuration, and Play, and automatically sends `ClientboundResourcePackPop(None)` before `StartConfiguration` on live switches so backend packs never leak.
- **Full BungeeCord Messaging**: Supports `Connect`, `ConnectOther`, `IP`, `IPOther`, `PlayerCount`, `PlayerList`, `GetServers`, `GetServer`, `ServerIP`, `UUID`, `UUIDOther`, `Message`, `MessageRaw`, `Forward`, `ForwardToPlayer`, and `KickPlayer`.
- **LuckPerms Live Sync**: Upserts `luckperms_players` on join (`sync-player-on-join = true`), polls `luckperms_messenger`, and optionally subscribes over native Tokio RESP2 Redis Pub/Sub (`redis-url` + `redis-channel`) for instant reload.

---

## Kernel `TCP_INFO` Anti-Cheat Telemetry Bridge (`beichen:tcp_info`)

On Linux, `beichenmc-proxy` samples the real client socket's kernel `TCP_INFO` (`getsockopt(fd, IPPROTO_TCP, TCP_INFO)`) every `tcp-info-interval-ms` (default `500ms`) and forwards HMAC-SHA256 authenticated frames to `beichenmc` over serverbound `CustomPayload` channel `beichen:tcp_info`:

| Offset | Field | Type | Notes |
|---:|---|---|---|
| `0` | `magic` | `[u8; 4]` | `b"BTCP"` |
| `4` | `version` | `u8` | `1` |
| `5` | `seq` | `u64` BE | Monotonic sequence number |
| `13` | `rtt_us` | `u32` BE | `tcpi_rtt` (microseconds) |
| `17` | `rttvar_us` | `u32` BE | `tcpi_rttvar` (microseconds) |
| `21` | `retrans` | `u32` BE | `tcpi_total_retrans` |
| `25` | `lost` | `u32` BE | `tcpi_lost` |
| `29` | `snd_cwnd` | `u32` BE | `tcpi_snd_cwnd` |
| `33` | `hmac` | `[u8; 32]` | `HMAC-SHA256(forwarding_secret, bytes[0..33])` |

Any client-originated packet targeting `beichen:tcp_info` is dropped unconditionally at the proxy edge so players cannot spoof telemetry.

---

## Operations & Observability

- **Prometheus `/metrics`**: Set `[telemetry] metrics-bind = "127.0.0.1:9102"` to expose active players/connections, anti-bot rejections, passthrough vs translated packet counters, server switches, reconnect Limbo catches, auth counters, ban/mute blocks, and `TCP_INFO` frames.
- **Hot Config Reload (`SIGHUP` / `reload`)**: Send `SIGHUP` on Linux/Unix (or run `reload` in console / `/proxy reload` in-game) to reload routing, forced-hosts, MOTD, `server-icon.png`, PlHide, Anti-Bot, and LuckPerms permissions without disconnecting players.
- **Zero-Kick Reconnect Limbo**: With `[limbo] enabled = true` and `reconnect-on-backend-drop = true`, a backend crash or restart automatically parks players in an in-process 1-chunk void Limbo across any client version (`1.20..26.3`) and reconnects them seamlessly when the backend comes back up.
