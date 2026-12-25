# Security Policy

## Supported Versions

| Version / Branch | Status |
|---|---|
| `1.x` (`main`, Pure Blood `0.0.23`) | Actively maintained (alpha) |
| `rust-v0.5` | Archived / reference only — no active security fixes |

---

## Reporting a Vulnerability

Please **do not** open public GitHub issues for security vulnerabilities.

Report vulnerabilities privately using **GitHub Security Advisories** on the `beichenmc/beichenmc` repository:

- Navigate to **Security → Advisories → Report a vulnerability** on `https://github.com/beichenmc/beichenmc`.

Include as much of the following as you can:
1. Affected component (`xbeichen`, `xb_pregen`, plugin/mod SDK, `beichenmc-proxy`, or `beichen-paper-bridge`) and commit/tag.
2. Minimal reproduction steps or packet/config sequence.
3. Expected vs observed impact (crash, DoS, auth/forwarding bypass, sandbox escape, RCE, memory safety).

We will acknowledge reports as promptly as possible and coordinate disclosure once a fix is verified.

---

## Security Scope & Known Boundaries

### 1. Pre-Alpha Toolchain Notice (Blood `0.0.23`)
BeichenMC is built on **Blood `0.0.23`**, a pre-alpha compiler and runtime. While compiler bugs and memory-safety issues in the generated runtime are in scope for hardening and coordination with upstream Blood, operators should run BeichenMC behind a firewall and reverse proxy rather than exposing backend ports directly to the public Internet.

### 2. Proxy Cryptography Boundary (OpenSSL 3)
`beichenmc-proxy` delegates TLS, Mojang session authentication, Java stream encryption, and Bedrock DTLS 1.2 to system **OpenSSL 3** (`libssl` / `libcrypto`) via a thin C shim (`xb_ossl`). Keep the host's OpenSSL 3 libraries patched with your OS security updates.

### 3. Backend Network Trust Boundary
`xbeichen` is designed to bind to `127.0.0.1` or an isolated private network behind `beichenmc-proxy` using **Velocity Modern Forwarding (v4, HMAC-SHA256)**. Exposing `xbeichen` directly without a trusted proxy (or using `--forwarding none` with untrusted clients) allows identity spoofing. Protect `forwarding.secret` and RCON passwords (`chmod 600`), and never expose RCON publicly.

### 4. Plugin & Native Bridge Trust Boundaries
- **Tier-A static & Tier-B `.so` plugins / `.xbmod` mods:** Compiled with `caps: []` and executed under a `sigsetjmp` signal-containment boundary with 3-fault / 60s quarantine and 8-revision auto-rollback. Note that **native `.so` code shares the host process address space**; `caps: []` is a compile-time source-level guarantee enforced by Blood, **not** an OS kernel sandbox for untrusted precompiled binaries. Only load `.so` files built from trusted source or verified publishers.
- **Trusted native bridges (`beichen-paper-bridge`):** Invoked via `HotLoader.invoke_unguarded` so embedded HotSpot can handle C2 JIT implicit signals. Because unguarded native code runs without `sigsetjmp` isolation, treat native bridges and installed JVM `.jar` plugins as fully trusted code.
