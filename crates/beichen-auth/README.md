# `beichen-auth` — 3-in-1 FastLogin + LimboAuth + AuthMe in Rust

Native Rust authentication crate built for `beichenmc-proxy` that replaces **FastLogin + LimboAuth/VeloAuth + AuthMeReloaded (+ LimboAPI)** in a single native module and connects **directly** to existing production databases with zero forced re-registrations.

---

## Native Production Database Compatibility

Set `schema = "auto"` (default) and point `[auth] database` directly at your existing MySQL/MariaDB (Galera/HAProxy) or SQLite database — `beichen-auth` inspects existing tables at startup and chooses the right adapter automatically:

| `schema` | Tables | Production Match | Write Hash (`write-hash = "auto"`) |
|---|---|---|---|
| `authme_fastlogin` | `authme` + `premium` | Combined `authme_db` (AuthMeReloaded + FastLogin; supports split `fastlogin-database` URL too!) | AuthMe `$SHA$<salt>$<hex>` (live-compatible with Java AuthMe!) |
| `limboauth` | `AUTH` | `limboauth.AUTH`, `veloauth.AUTH` (NULL-safe across all nullable columns; `HASH = ''` premium marker) | BCrypt `$2a$10$` (live-compatible with Java LimboAuth/VeloAuth!) |
| `authme` | `authme` | Standalone AuthMeReloaded | AuthMe `$SHA$<salt>$<hex>` |
| `fastlogin` | `premium` | Standalone FastLogin (`UUID` 32-char undashed hex + 36-char dashed tolerated) | — |
| `nlogin` | `nlogin` | Existing nLogin databases (`last_name`, `unique_id`, `mojang_id`, `bedrock_id`, `password`) | BCrypt `$2a$10$` |

### Supported Password Hash Verification (All Auto-Detected)
- AuthMeReloaded `SHA256` (`$SHA$<salt>$<hex>`)
- BCrypt (`$2a$`, `$2b$`, `$2y$`, `$2x$`) — LimboAuth, VeloAuth, AuthMe, nLogin
- Argon2id / Argon2i / Argon2d (`$argon2...$`)
- PBKDF2-HMAC-SHA256 (`pbkdf2_sha256$...` & `$pbkdf2-sha256$...`)
- AuthMe `SALTED2MD5` (`$MD5$<salt>$<hex>`)
- AuthMe / nLogin `SALTEDSHA512` (`$SHA512$<salt>$<hex>` & `$SHA512$<hex>@<salt>`)
- LimboAuth `$SHA256$<hash>@<salt>` & `$SHA256$<salt>$<hash>`
- Legacy plain hex SHA-512, SHA-256, SHA-1, MD5

---

## Security & Feature Parity

- **FastLogin:** `auto-detect-mojang-premium` (`autoRegister`), `auto-register-unknown`, `auto-login-premium` (`autoLogin`), `premium-uuid`, `name-change-check` (atomic DB rename on Mojang username change), `second-attempt-cracked`, `switch-mode`, rate-limited Mojang resolver (`600/10m`) with fallback endpoint, and **fail-closed** guards (rejects logins during DB startup, DB errors, or Mojang `429` rather than ever leaking a premium player into cracked mode).
- **AuthMe:** `prevent-other-case`, `force-single-session` (Spanish duplicate-session refusal), `max-reg-per-ip`, `max-login-per-ip`, `min/max-password-len`, `unsafe-passwords`, `kick-on-wrong-password`, `quick-commands-delay-ms`, IP-bound sessions (`isLogged`/`hasSession`), email (`/email`), and **RFC 6238 TOTP 2FA** (`authme.totp` / `AUTH.TOTPTOKEN`).
- **LimboAuth:** In-process multi-version Rust Auth Limbo (works for every client `1.20..26.3`), periodic reminders, TOTP 2FA challenge step inside Limbo, zero-kick `/logout` back to Auth Limbo, Floodgate/Bedrock policies (`auto-login`, `no-conflict`, `require-auth`), and live admin `/beichenauth forcelogin`.

---

## Commands

- **Auth Limbo:** `/register <pw> [pw]` (`/reg`), `/login <pw>` (`/l`, `/log`), `/2fa <code>` (`/totp`)
- **In-Game:** `/changepassword <old> <new>` (`/cpw`), `/logout`, `/unregister <pw>`, `/premium`, `/cracked [new_pw]`, `/2fa <setup|confirm|remove>`, `/email <show|add>`
- **Admin** (`beichen.auth.admin` / `authme.admin` / `limboauth.admin`):
  `/beichenauth` (aliases `/authme`, `/limboauth`, `/fastlogin`) `<register|password|unregister|premium|cracked|removetotp|forcelogin|accounts|info>`

---

## Built-In Zero-Loss Migration CLI

```bash
# Dry-run migration from prod authme_db (AuthMe + FastLogin) to LimboAuth AUTH
beichenmc-proxy --migrate-auth \
  --from "mysql://user:__SET_ON_DEPLOY__@127.0.0.1:3307/authme_db" \
  --to   "mysql://user:__SET_ON_DEPLOY__@127.0.0.1:3306/limboauth" \
  --to-schema limboauth --dry-run
```
