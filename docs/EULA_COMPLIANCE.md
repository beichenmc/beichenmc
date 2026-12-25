# Minecraft EULA Compliance

BeichenMC (`xbeichen`) strictly excludes copyrighted Mojang assets and enforces explicit EULA acceptance before loading data or binding network listeners.

---

## 1. Zero Mojang Assets Policy

This repository and its release artifacts never contain or distribute:

- `vanilla-data/` or any extracted registry/block/item/loot tables
- `.jar`, `.class`, `.nbt`, `.mca`, `.mcr`, `.mcc`, or `en_us.json` files
- `.vanilla/` or `.vanilla-cache/` working directories
- Accepted `eula.txt` files

Only source code, build scripts, documentation, and clean-room tests are committed.

---

## 2. Local Extraction Workflow (`--extract`)

Operators supply their own legitimately obtained Minecraft server JAR and extract runtime data locally:

```bash
./dist/xbeichen --extract --accept-eula --out ./vanilla-data --jar /path/to/server.jar
```

Without `--accept-eula`, `--extract` refuses to run. Extracted files stay strictly local (gitignored) and must never be committed or redistributed.

---

## 3. Runtime `eula.txt` Gate

Before initializing world data or opening TCP sockets, `pkg/xb_server/eula.blood` (`check_or_create_eula`) checks `<work-dir>/eula.txt`:

- If `eula.txt` is missing, XBeichen writes a template with `eula=false` and exits with code `2`.
- If `eula=true` is not set (case-insensitive, Java Properties style, ignoring blank lines and `#` comments), XBeichen refuses to start.
- Passing `--accept-eula` on the CLI explicitly signals agreement to the [Minecraft EULA](https://aka.ms/MinecraftEULA) without writing `eula.txt`.

The companion `beichenmc-proxy` applies the same rule via `eula.txt`, `--accept-eula`, or `BEICHEN_ACCEPT_EULA=1`.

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
3. The runtime `check_or_create_eula` gate exists in `apps/xbeichen` or `pkg/xb_server`.
4. Commit history uses only PII-free noreply author/committer identities.
5. Zero forbidden internal strings, hostnames, or secrets appear in tracked files.

---

## 5. Clean-Room & Trademark Notice

- BeichenMC is independently written in Blood from public protocol and storage specifications and validated with black-box behavioral parity tests.
- BeichenMC is **not affiliated with, endorsed by, or sponsored by Mojang Studios or Microsoft**. "Minecraft" is a trademark of Mojang Synergies AB.
