# Security Policy

This policy covers the unified **BeichenMC** stack built and released from `github.com/beichenmc/beichenmc`:

- **`beichenmc`** — Minecraft: Java Edition 26.4 (protocol 778) dedicated server (`crates/server`), supporting both standalone `online-mode=true` public hosting and proxy-fronted modern-forwarding backend deployments, native folder & `.zip` datapacks, sandboxed WASM plugins, and opt-in native C-ABI addons (`[native_plugins]`)
- **`beichenmc-proxy`** — public edge proxy supporting Java Edition 1.20–26.4 (`beichen-via`), Auth/Limbo (`beichen-auth`), Moderation (`beichen-bans`), and Edge Anti-Bot (`crates/beichen-proxy`) *(plus an experimental/beta Bedrock bridge module, disabled by default)*
- **`beichen-plugin-compile`** — offline AOT `.wasm` → `.cwasm` precompiler for WebAssembly plugins (`crates/plugin-compile`)

## Supported Versions

| Version | Target Protocol | Security Support |
|---|---|---|
| `v0.3.x` | Minecraft Java 26.4 (protocol 778) · Proxy Java 1.20–26.4 (763–778) | Supported |
| `< v0.3.0` | Earlier releases (26.3 / pre-releases) | Unsupported |

## Reporting a Vulnerability

Please report security vulnerabilities **privately** using GitHub Security Advisories:

- **Private Advisory Portal:** [https://github.com/beichenmc/beichenmc/security/advisories](https://github.com/beichenmc/beichenmc/security/advisories)

**Do not** open public GitHub issues, discussions, or pull requests for undisclosed security vulnerabilities.

When submitting a report, please include:

1. The affected binary or crate (`beichenmc`, `beichenmc-proxy`, `beichen-geyser`, `beichen-plugin-compile`, or a specific crate under `crates/`) and version or commit SHA.
2. Clear reproduction steps, a minimal proof-of-concept, or a `libFuzzer` crash artifact if applicable.
3. Expected versus observed behavior and estimated security impact (for example: authentication bypass, remote crash/DoS, SSRF, sandbox escape, or forwarding spoof).

We aim to acknowledge reports within 72 hours, triage severity promptly, and coordinate patch releases and public advisory disclosure once a fix is verified.

## Security Model & Architecture Boundaries

BeichenMC separates untrusted public edge termination from game-world simulation across explicit trust boundaries:

### 1. Standalone Online-Mode (`beichenmc`) vs. Companion Edge Proxy (`beichenmc-proxy`)

- **Standalone `beichenmc` (`online-mode=true`, default on fresh boots):** Implements full Mojang online-mode authentication and wire encryption (`crates/beichen-online-auth` + `crates/beichen-net`) so Java Edition 26.4 servers can face the public internet directly:
  - **X25519 + HKDF-SHA256 / RSA & AES-128/CFB8 Wire Encryption:** Performs Minecraft 26.4 key exchange, verifies the challenge token in constant time with uniform disconnect responses, enables AES-128/CFB8 stream encryption on both halves immediately after `KeyResponse`, and encrypts outbound writes in per-connection Tokio writer tasks without mutating shared broadcast buffers or touching the tick thread.
  - **Mojang `hasJoined` Verification:** Verifies sessions against `sessionserver.mojang.com` over TLS (`rustls`), enforces a 64 KiB response ceiling and 16-property protocol cap, forwards client IPs when `prevent-proxy-connections=true`, and applies bans/whitelists/ops strictly against the verified Mojang UUID.
  - **Public-Edge DoS Controls:** Offloads handshake decryption to the blocking thread pool behind a concurrency semaphore (`max_concurrent_rsa`), bounds concurrent `hasJoined` HTTP calls (`max_concurrent_auth`), enforces pre-play socket caps (`max_pre_play_connections`, `max_pre_play_per_ip`) released once login completes, enforces per-IP login cooldowns (`connection_throttle_ms`, exempting status pings, loopback, and trusted proxies), and keeps strict wall-clock Handshake/Status/Login timeouts plus 64 KiB unauthenticated frame caps.
  - **Fail-Closed Auth Guardrails:** Startup rejects combining `online-mode=true` with Velocity `forwarding` and rejects placing `online_mode` / `prevent_proxy_connections` in `server.toml` instead of `server.properties`. Never expose `online-mode=false` with `forwarding = "none"` on a public interface.
- **Proxy-Fronted (`beichenmc-proxy` + `beichenmc` backend with `online-mode=false`):** When running multi-version Java (1.20–26.4), multi-server networks, or high-volume DDoS absorption, bind `beichenmc` to loopback (`127.0.0.1`) or an isolated private network with `online-mode=false` and `forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["127.0.0.1"] }`. **`beichenmc-proxy`** terminates all untrusted edge connections and enforces:
  - **Mojang Online-Mode & Wire Encryption:** Verifies Mojang session authentication and terminates key exchange + AES-128-CFB8 stream encryption for Java Edition clients.
  - **Forwarding & Reverse-Proxy Controls:** Signs backend handoffs using Velocity Modern Forwarding (`velocity:player_info` v1–v4 HMAC-SHA256) and validates HAProxy PROXY Protocol v1/v2 headers against a fail-closed trusted-proxy CIDR allowlist.
  - **Experimental Bedrock Edge (`beichen-geyser`, beta / off by default):** Enforces cryptographic **ES384 (P-384) Xbox Live JWT certificate-chain** and `clientData` signature verification anchored to Mojang's official Bedrock root public key (rejecting unanchored chains and `alg: none` tokens), derives Floodgate-compatible XUIDs, and enforces strict length, fragmentation, reassembly, and decompression bounds across **RakNet v11** and **pure-Rust WebRTC/NetherNet (`str0m`)**.
  - **Auth/Limbo, Moderation & Edge Anti-Bot:** Built-in `beichen-auth` (Argon2, BCrypt, PBKDF2, and SHA-256 verification, RFC 6238 TOTP 2FA, and Auth/Restart Limbo), `beichen-bans` (CIDR IP-range bans, ban-evasion detection, and fail-closed `lockdown-on-error`), and Edge Anti-Bot (per-IP/global connection limits, rate limits, CIDR blocklists, ping-before-join, and in-process Limbo verification).

### 2. WebAssembly Plugin Sandbox & AOT `.cwasm` Integrity

- **Component Model Isolation:** Deployable plugins execute as sandboxed `wasm32-wasip2` Wasmtime components (`crates/plugin-host`) interacting with the server only through capability-gated WIT host APIs.
- **TOCTOU-Safe `.cwasm` Loading (`O_NOFOLLOW`):** Precompiled native `.cwasm` artifacts produced by `beichen-plugin-compile` are verified via a **single-handle `O_NOFOLLOW` regular-file open** on Unix (blocking symlinks and file-swap TOCTOU races), hashed directly from that handle, and matched against `<plugins_dir>/manifest.txt` SHA-256 digests before Wasmtime deserialization.
- **`target_cpu` Allowlist:** Both `beichen-plugin-compile` and `beichen-plugin-host` enforce an explicit `target_cpu` allowlist and reject arbitrary Cranelift compiler flags.
- **Plugin HTTP Egress SSRF / Private-CIDR Blocking:** Outbound plugin HTTP requests (`crates/beichen-plugin-bridge`) enforce scheme checks (`http`/`https` only) and block private/internal destinations by default — including loopback (`127.0.0.0/8`, `::1`), RFC 1918 private networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), CGNAT (`100.64.0.0/10`), link-local and cloud metadata ranges (`169.254.0.0/16`, `fe80::/10`), IPv6 ULA (`fc00::/7`), NAT64/6to4/Teredo/IPv4-mapped equivalents, multicast, and reserved address blocks — unless explicitly permitted by the plugin's manifest allowlist.
- **Opt-In Native Addons / Paper JVM Bridge (`[native_plugins]`):** Native C-ABI addons (`crates/beichen-native-host`, such as `beichen-paper-bridge`) are **disabled by default** (`enabled = false`) and run trusted local code outside the WASM sandbox; operators enabling them should treat loaded native libraries and Java `.jar` plugins with full server-process trust and use the optional `addons = [...]` allowlist.
- **Archive & Datapack Safety:** Both plugin bundle unpacking (`zip_bundle`) and native `.zip` datapack loading (`datapack_zip`, `mc_data::pack::zip`) verify CRC-32 checksums, reject directory traversal (`..`), absolute paths, drive prefixes, symlinks, and encrypted entries, enforce strict archive/entry/decompressed-size caps, and compile `pack.mcmeta` `filter.block` regexes with bounded DFA/size limits.

### 3. Edge Fuzzing (`fuzz/`)

The standalone `fuzz/` workspace maintains **20 ASan `libFuzzer` edge targets** (**10 server** + **10 proxy**):

- **Server (10 targets):** `frame_decode`, `pre_play_decode`, `velocity_forwarding`, `rcon_frame`, `play_serverbound`, `item_component`, `snbt_parse`, `nbt_network`, `zip_bundle`, `datapack_zip`.
- **Proxy (10 targets):** `haproxy_header`, `java_frame_preplay`, `via_clientbound`, `via_serverbound`, `via_chunks_items_meta`, `auth_parsers`, `geyser_raknet`, `geyser_nethernet`, `geyser_bedrock_batch`, `geyser_bedrock_packets`.

See [`fuzz/README.md`](fuzz/README.md) for reproduction commands and corpus details.

## Operator Hardening Checklist

- **Standalone public servers:** Keep `online-mode=true` in `server.properties` (never combine `online-mode=false` with `forwarding = "none"` on a public interface), keep `connection_throttle_ms > 0` and `max_pre_play_connections` enabled, and consider tightening `max_connections_per_ip` (e.g., `8`–`16`) for direct internet exposure.
- **Proxy-fronted backends:** Set `online-mode=false` in `server.properties`, bind `beichenmc` to `127.0.0.1` (or a private non-routable VLAN), and restrict `forwarding.trusted_proxies` to your proxy's exact IP(s).
- Generate a unique high-entropy `forwarding.secret` (`>= 32` random characters, permissions `0600`) and never commit secrets or database credentials.
- Validate proxy configurations before deployment using `beichenmc-proxy --config <path> --check-config` (which enforces fail-closed checks on forwarding secrets and HAProxy allowlists).
- Keep Source RCON disabled unless needed, and bind it strictly to `127.0.0.1`.
- Treat any report of exposed unauthenticated sockets (`online-mode=false` with `forwarding = "none"` on a non-loopback bind) as an operator misconfiguration rather than a `beichenmc` vulnerability.
