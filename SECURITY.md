# Security Policy

## Supported Versions

| Version / Branch | Status |
|---|---|
| `1.x` (`main`, Pure Blood `0.0.28`) | Actively maintained (alpha) |
| `rust-v0.5` | Archived / reference only — no active security fixes |

---

## Reporting a Vulnerability

Please **do not** open public GitHub issues for security vulnerabilities.

Report vulnerabilities privately using **GitHub Security Advisories** on the `beichenmc/beichenmc` repository:

- Navigate to **Security → Advisories → Report a vulnerability** on `https://github.com/beichenmc/beichenmc`.

Include as much of the following as you can:
1. Affected component (`xbeichen`, `xb_pregen`, plugin/mod SDK, `xbeichen_proxy`, or `beichen-paper-bridge`) and commit/tag.
2. Minimal reproduction steps or packet/config sequence.
3. Expected vs observed impact (crash, DoS, auth/forwarding bypass, sandbox escape, RCE, memory safety).

We will acknowledge reports as promptly as possible and coordinate disclosure once a fix is verified.

---

## Security Scope & Known Boundaries

### 1. Pre-Alpha Toolchain Notice (Blood `0.0.28`)
BeichenMC is built on **Blood `0.0.28`**, a pre-alpha compiler and runtime. While compiler bugs and memory-safety issues in the generated runtime are in scope for hardening and coordination with upstream Blood, operators should run BeichenMC behind a firewall and reverse proxy rather than exposing backend ports directly to the public Internet.

### 2. TLS and cryptography
The proxy, HTTPS client and voice service use the pinned AWS-LC 5.19.0-1 static libraries through C bindings. A system library update does not replace code embedded in these binaries. Install rebuilt releases for AWS-LC security fixes and keep the system CA store current. Treat this pre-alpha integration as unaudited. Never disable peer or hostname verification to work around certificate errors.

### 3. Backend Network Trust Boundary
`xbeichen` is designed to bind to `127.0.0.1` or an isolated private network behind `xbeichen_proxy` using **Velocity Modern Forwarding (v1–v4, HMAC-SHA256)**. Exposing `xbeichen` directly without a trusted proxy (or using `--forwarding none` with untrusted clients) allows identity spoofing. Protect `forwarding.secret` and RCON passwords (`chmod 600`), and never expose RCON publicly.

### 4. Plugin & Native Bridge Trust Boundaries
- **Tier-A static & Tier-B `.so` plugins / `.xbmod` mods:** Compiled with `caps: []` and executed under a `sigsetjmp` signal-containment boundary with 3-fault / 60s quarantine and 8-revision auto-rollback. Note that **native `.so` code shares the host process address space**; `caps: []` is a compile-time source-level guarantee enforced by Blood, **not** an OS kernel sandbox for untrusted precompiled binaries. Only load `.so` files built from trusted source or verified publishers.
- **Trusted native bridges (`beichen-paper-bridge`):** Invoked via `HotLoader.invoke_unguarded` so embedded HotSpot can handle C2 JIT implicit signals. Because unguarded native code runs without `sigsetjmp` isolation, treat native bridges and installed JVM `.jar` plugins as fully trusted code.
