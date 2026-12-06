# `beichen-bans`

Native Rust **AdvancedBan-compatible** moderation engine for `beichenmc-proxy`.

## Drop-in Production Schema Compatibility

Reads and writes the exact production `advancedban_db` tables (`Punishments` and `PunishmentHistory`) with zero schema migration required:

- Exact 9 columns: `id`, `name VARCHAR(16)`, `uuid VARCHAR(35)`, `reason VARCHAR(255)`, `operator VARCHAR(16)`, `punishmentType VARCHAR(16)`, `start BIGINT`, `end BIGINT`, `calculation VARCHAR(50)`.
- Normalizes player UUIDs to **32-char undashed lowercase hex** (fitting `VARCHAR(35)`) while preserving IP strings for `IP_BAN` / `TEMP_IP_BAN`.
- Safely handles divergent `AUTO_INCREMENT` counters between `Punishments` and `PunishmentHistory` (including `/change-reason`).
- Gracefully auto-prunes expired rows (including historical rows where `end <= start`) from `Punishments` while preserving `PunishmentHistory`.
- Fail-closed `lockdown-on-error = true` login protection if the database is unreachable.

## Supported Features & Commands

- **Punishments**: `/ban`, `/tempban`, `/ipban` (`/banip`), `/tempipban`, `/mute`, `/tempmute`, `/warn`, `/tempwarn`, `/kick` (all support `-s` silent flag and `#TimeLayout` escalating durations).
- **Revocations & Inspection**: `/unban` (`/unipban`), `/unmute`, `/unwarn <id|player>`, `/check` (`/baninfo`), `/history`, `/warns`, `/banlist`, `/change-reason`.
- **Mute Enforcement**: Blocks Play chat and configured `mute-commands` while stripping namespace prefixes (`/minecraft:msg`, `/essentials:me`, etc.) so muted players cannot bypass.
- **Automatic Escalation**: Full `WarnActions` support (e.g. 3rd warning → Kick, 4th → 30m TempBan, ..., 10th → permanent Ban).
- **Permissions**: Accepts `ab.*` (exact AdvancedBan nodes), `beichen.bans.*`, and `beichen.proxy.admin`.
- **Console**: Every moderation command works directly from the proxy stdin / Pterodactyl console as operator `Console`.
