# Minecraft EULA Compliance

BeichenMC (`xbeichen` and `xbeichen_proxy`, living in the same repository and targeting a single release archive) strictly excludes copyrighted Mojang assets and enforces **explicit preexisting agreement** to the [Minecraft EULA](https://aka.ms/MinecraftEULA) before downloading/extracting data or binding network listeners.

---

## 1. Zero Mojang Assets & Runtime Data Policy

This repository and its release artifacts never contain or distribute:

- `vanilla-data/` or any extracted registry/block/item/loot tables
- Operator-supplied proxy runtime data (`via/mappings.bin.zlib`, `auth-registries.bin`, `permissions.json`, `punishments.json`, `skins.json`, `server-icon.png`) or forwarding secrets (`forwarding.secret`)
- `.jar`, `.class`, `.nbt`, `.mca`, `.mcr`, `.mcc`, or `en_us.json` files
- `.vanilla/` or `.vanilla-cache/` working directories
- Accepted `eula.txt` files (`eula=true`)

Only source code, build scripts, documentation, and clean-room tests are committed. Bedrock crossplay is handled separately via the real Java GeyserMC add-on ([`docs/GEYSER.md`](GEYSER.md)); no Mojang or Geyser JARs are bundled here.

---

## 2. Built-In Local Extraction Workflow (`--extract`)

Runtime extraction is built into `xbeichen` (`pkg/xb_extract`) with **no dependency on `beichen-vanilla-extract` or the old Rust repository**. Only **after** you have already read and agreed to the [Minecraft EULA](https://aka.ms/MinecraftEULA), extract MC **26.4.1** (`protocol 779`, `world_version 5141`, server JAR SHA-1 `20079a472e74225dc17f924ae69eb7710b372f58`) data locally using JDK 25+:

```bash
# Using your own local MC 26.4.1 server JAR:
./xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/server.jar

# Or omit --jar to download the pinned MC 26.4.1 JAR over verified HTTPS from Mojang:
./xbeichen --extract --accept-eula --out ./vanilla-data
```

Without `--accept-eula`, `--extract` / `--extract-eula` refuses to run (exit code `2`) before any network, filesystem, or process activity. It refuses symlinks and non-empty target directories, validates output via `VanillaData.load` and `SyncedRegistries.load`, and writes `.vanilla-assets-stamp.json` and `vanilla-assets-stamp.json`. Extracted files stay strictly local (gitignored) and must never be committed or redistributed.

*Note:* `xbeichen --extract` does **not** emit `via/mappings.bin.zlib` (for cross-version Java translation) or `auth-registries.bin` (for hybrid/offline auth); operators supply those separately and keep them outside version control.

---

## 3. Runtime `eula.txt` Gate (Both Binaries)

Agreement must be explicit and preexisting — scripts, containers, and installers must **never** auto-accept or pre-write `eula=true` on a user's behalf. In co-located deployments, **both** binaries enforce agreement independently:

- **`xbeichen`** (`pkg/xb_server/eula.blood`, `check_or_create_eula`): checks `<work-dir>/eula.txt` (Java-Properties style: ignores blank lines and `#` comments, trims key/value, matches `eula=true` case-insensitively).
  - If `eula.txt` is missing, writes a template with `eula=false` and exits with code `2`.
  - If `eula=true` is not set or the file is malformed, refuses to start with code `2`.
  - `--accept-eula` explicitly signals preexisting agreement without writing `eula.txt` (`--accept-eula` is rejected with `--generate-config`).
- **`xbeichen_proxy`** (`pkg/xb_proxy_core/config.blood`, `load_config`): checks `--accept-eula`, `BEICHEN_ACCEPT_EULA` (`1`, `true`, or `yes`, case-insensitive), or `eula=true` in `<config_dir>/eula.txt` (lines starting with `eula=`).
  - If none is set, writes `eula=false` beside the config file (if missing) and exits with code `1`.
  - `eula` / `accept-eula` are rejected inside `proxy.toml`.
  - Direct `xbeichen_proxy` `--check-config`, `--help`, `--generate-config`, and `--generate-gate-config` do not prompt or write `eula.txt` (the `./beichenmc --proxy` launcher still checks preexisting acceptance read-only for `--check-config` and exits `2` if missing or false).

---

## 4. Automated Verification

Run both repository gates before committing or publishing:

```bash
./tools/check-eula.sh
python3 tools/pre_public_audit.py --repo .
```

Together, these checks verify:

1. Root MIT `LICENSE` is present.
2. Zero forbidden asset extensions or directories are tracked in git.
3. The runtime `check_or_create_eula` gate exists in `apps/xbeichen` or `pkg/xb_server`, and `xbeichen_proxy`'s runtime EULA gate tokens (`eula.txt`, `eula_accepted_file`, `BEICHEN_ACCEPT_EULA`, and `--accept-eula`) exist in `apps/xbeichen_proxy` or `pkg/xb_proxy_core`.
4. Commit history uses only PII-free noreply author/committer identities.
5. Zero forbidden internal strings, hostnames, or secrets appear in tracked files.

Automated checks do not substitute for operator review and acceptance of the Minecraft EULA.

---

## 5. Clean-Room & Trademark Notice

- BeichenMC (`xbeichen` and `xbeichen_proxy`) is independently written in Blood from public protocol and storage specifications and validated with black-box behavioral parity tests.
- BeichenMC is **not affiliated with, endorsed by, or sponsored by Mojang Studios or Microsoft**. "Minecraft" is a trademark of Mojang Synergies AB.
