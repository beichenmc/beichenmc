# Security Policy

This policy covers the unified **BeichenMC** stack built and released from `github.com/beichenmc/beichenmc`:

- **`beichenmc`** — Minecraft: Java Edition 26.3 (protocol 777) dedicated backend server (`crates/server`)
- **`beichenmc-proxy`** (and standalone **`beichen-geyser`**) — public edge proxy supporting Java Edition 1.20–26.3 (`beichen-via`), Bedrock Edition (`beichen-geyser`), Auth/Limbo (`beichen-auth`), Moderation (`beichen-bans`), and Edge Anti-Bot (`crates/beichen-proxy`)
- **`beichen-plugin-compile`** — offline AOT `.wasm` → `.cwasm` precompiler for WebAssembly plugins (`crates/plugin-compile`)

## Supported Versions

| Version | Target Protocol | Security Support |
|---|---|---|
| `v0.2.x` | Minecraft Java 26.3 (protocol 777) · Proxy Java 1.20–26.3 (763–777) + Bedrock | Supported |
| `< v0.2.0` | Earlier pre-releases | Unsupported |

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

### 1. Backend Server (`beichenmc`) vs. Edge Proxy (`beichenmc-proxy`)

- **`beichenmc` is a backend server only (`online_mode = false`).** It intentionally does **not** implement Mojang session authentication or Minecraft wire encryption. **Never expose `beichenmc` port `25565` directly to the public internet.** Always bind `beichenmc` to loopback (`127.0.0.1`, the default) or a private isolated network and front it with `beichenmc-proxy` or Velocity using **modern forwarding** (`forwarding = { velocity_secret_file = "forwarding.secret", trusted_proxies = ["127.0.0.1"] }`).
- **`beichenmc-proxy` terminates all untrusted edge connections** and enforces:
  - **Mojang Online-Mode & Wire Encryption:** Verifies Mojang session authentication and terminates RSA + AES-128-CFB8 stream encryption for Java Edition clients.
  - **Forwarding & Reverse-Proxy Controls:** Signs backend handoffs using Velocity Modern Forwarding (`velocity:player_info` v1–v4 HMAC-SHA256) and validates HAProxy PROXY Protocol v1/v2 headers against a fail-closed trusted-proxy CIDR allowlist.
  - **Bedrock Edition Edge (`beichen-geyser`):** Enforces cryptographic **ES384 (P-384) Xbox Live JWT certificate-chain** and `clientData` signature verification anchored to Mojang's official Bedrock root public key (rejecting unanchored chains and `alg: none` tokens), derives Floodgate-compatible XUIDs, and enforces strict length, fragmentation, reassembly, and decompression bounds across **RakNet v11** and **pure-Rust WebRTC/NetherNet (`str0m`)**.
  - **Auth/Limbo, Moderation & Edge Anti-Bot:** Built-in `beichen-auth` (Argon2, BCrypt, PBKDF2, and SHA-256 verification, RFC 6238 TOTP 2FA, and Auth/Restart Limbo), `beichen-bans` (CIDR IP-range bans, ban-evasion detection, and fail-closed `lockdown-on-error`), and Edge Anti-Bot (per-IP/global connection limits, rate limits, CIDR blocklists, ping-before-join, and in-process Limbo verification).

### 2. WebAssembly Plugin Sandbox & AOT `.cwasm` Integrity

- **Component Model Isolation:** Deployable plugins execute as sandboxed `wasm32-wasip2` Wasmtime components (`crates/plugin-host`) interacting with the server only through capability-gated WIT host APIs.
- **TOCTOU-Safe `.cwasm` Loading (`O_NOFOLLOW`):** Precompiled native `.cwasm` artifacts produced by `beichen-plugin-compile` are verified via a **single-handle `O_NOFOLLOW` regular-file open** on Unix (blocking symlinks and file-swap TOCTOU races), hashed directly from that handle, and matched against `<plugins_dir>/manifest.txt` SHA-256 digests before Wasmtime deserialization.
- **`target_cpu` Allowlist:** Both `beichen-plugin-compile` and `beichen-plugin-host` enforce an explicit `target_cpu` allowlist and reject arbitrary Cranelift compiler flags.
- **Plugin HTTP Egress SSRF / Private-CIDR Blocking:** Outbound plugin HTTP requests (`crates/beichen-plugin-bridge`) enforce scheme checks (`http`/`https` only) and block private/internal destinations by default — including loopback (`127.0.0.0/8`, `::1`), RFC 1918 private networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), CGNAT (`100.64.0.0/10`), link-local and cloud metadata ranges (`169.254.0.0/16`, `fe80::/10`), IPv6 ULA (`fc00::/7`), NAT64/6to4/Teredo/IPv4-mapped equivalents, multicast, and reserved address blocks — unless explicitly permitted by the plugin's manifest allowlist.
- **Archive Safety:** Plugin bundle unpacking (`zip_bundle`) validates archive paths against directory traversal, absolute paths, and symlinks, and enforces strict entry and decompressed-size caps.

### 3. Edge Fuzzing (`fuzz/`)

The standalone `fuzz/` workspace maintains **19 ASan `libFuzzer` edge targets** (**9 server** + **10 proxy**):

- **Server (9 targets):** `frame_decode`, `pre_play_decode`, `velocity_forwarding`, `rcon_frame`, `play_serverbound`, `item_component`, `snbt_parse`, `nbt_network`, `zip_bundle`.
- **Proxy (10 targets):** `haproxy_header`, `java_frame_preplay`, `via_clientbound`, `via_serverbound`, `via_chunks_items_meta`, `auth_parsers`, `geyser_raknet`, `geyser_nethernet`, `geyser_bedrock_batch`, `geyser_bedrock_packets`.

See [`fuzz/README.md`](fuzz/README.md) for reproduction commands and corpus details.

## Operator Hardening Checklist

- Bind `beichenmc` to `127.0.0.1` (or a private non-routable VLAN) and restrict `forwarding.trusted_proxies` to your proxy's exact IP(s).
- Generate a unique high-entropy `forwarding.secret` (`>= 32` random characters, permissions `0600`) and never commit secrets or database credentials.
- Validate proxy configurations before deployment using `beichenmc-proxy --config <path> --check-config` (which enforces fail-closed checks on forwarding secrets and HAProxy allowlists).
- Keep Source RCON disabled unless needed, and bind it strictly to `127.0.0.1`.
- Treat any report of exposed backend sockets (`online_mode = false` without proxy isolation) as an operator misconfiguration rather than a `beichenmc` vulnerability.
