# BeichenMC SMP ops — hourly snapshots, safe restore, daily boot canary

Fail-closed operational tooling for a BeichenMC SMP live dir. Everything
here is **install-time/config only**: no script in this directory stops,
starts, or reconfigures the live server, downloads anything, or accepts
the Minecraft EULA. Enabling timers is a deliberate operator action on
the host (`install.sh --dry-run` previews it).

## Layout

```
deploy/smp/
  bin/lib.sh                 shared config/path/integrity helpers (sourced)
  bin/snapshot.sh            hourly consistent snapshot (rsync --link-dest)
  bin/restore-snapshot.sh    restore a complete snapshot to a NEW path only
  bin/canary.sh              daily isolated Vanilla 26.4 boot canary
  bin/check-boot-log.sh      fail on any boot-log warning/error line
  bin/quiesce-hook.sh        validate scheduled quiescence settings
  config/smp.env.example     host config template (fill every pin)
  config/excludes.txt        volatile trees excluded from snapshots
  systemd/                   snapshot+canary .service/.timer units
  install.sh                 root installer (preview with --dry-run)
  tests/test-offline.sh      real local offline verification (no server,
                             no container runtime, no network)
```

Snapshot store layout (`SMP_SNAPSHOT_DIR`, default
`/srv/beichen-smp/snapshots`):

```
<YYYYMMDDTHHMMSSZ>/            snapshot tree (hardlinked CoW vs previous)
<stamp>.complete               marker, written last (atomic publish)
<stamp>.sha256                 SHA-256 manifest of every file in the tree
<stamp>/.beichen-smp-complete.txt   provenance inside the tree
```

## Hourly consistent snapshots

`snapshot.sh` refuses (nonzero, nothing published) unless the live tree is
provably quiesced, per `SMP_QUIESCE_MODE`:

- `attest` (default): manual copies require `SMP_ATTEST_QUIESCED=1`.
  Scheduled copies also require a per-run `SMP_PRE_SNAPSHOT_HOOK` check.
  Configure it to verify a stable, flushed source (for example an immutable
  filesystem snapshot). A nonzero exit aborts the copy. A fixed flag alone
  cannot prove a live server stopped writing.
- `btrfs`: takes a read-only btrfs subvolume snapshot of `SMP_SOURCE_DIR`
  (must be a btrfs subvolume) and rsyncs from that atomic image.

Copy-on-write: `rsync -aHc --link-dest=<newest complete snapshot>` hardlinks
unchanged files; only changed files cost space. `--checksum` is
deliberate: link-dest matching verifies content instead of trusting
size+mtime, so a same-size edit inside one mtime tick can never silently
hardlink stale bytes into a snapshot (hourly cadence pays the read cost). Publish is atomic:
staging dir → SHA-256 manifest → rename → `.complete` marker. Retention
(`SMP_RETENTION_KEEP`, default 72 ≈ 3 days of hourly) prunes only complete,
stamp-shaped snapshots, never the newest; a prune failure exits nonzero
(after the snapshot itself is complete) so cron/systemd alerting sees it.
`logs/`, `crash-reports/`, `cache/`, `*.pid`, `*.lock` are excluded.

## Restore (to a NEW path, never over live)

```bash
bash bin/restore-snapshot.sh --verify-only <stamp>          # integrity check only
bash bin/restore-snapshot.sh <stamp> /srv/restores/smp-YYYYMMDD   # new path only
```

Refuses: destinations that exist, are inside/contain the live dir or the
snapshot store; incomplete snapshots; manifest mismatches. The copy is a
real copy (no `--link-dest`, no shared inodes), re-verified after copying,
and drops a `.beichen-smp-restore.txt` provenance file in the tree. The
script never swaps the tree into the live path — adopting a restore
(repointing the service, then starting the server) is a separate,
deliberate operator action, done with the server stopped.

## Daily boot canary

Runs the newest complete snapshot (or a given stamp) in a throwaway copy
under `CANARY_WORK_BASE` inside a pinned container:

- image pinned by digest (`CANARY_IMAGE=...@sha256:<64-hex>`, already
  pulled locally — nothing is ever downloaded);
- Vanilla 26.4 `server.jar` pinned by file SHA-256 (`VANILLA_JAR_SHA256`);
- `--network none`, no published ports, `--read-only` rootfs,
  `--cap-drop ALL`, `no-new-privileges`, memory/CPU/PID limits, jar
  bind-mounted read-only, only the throwaway copy writable;
- polls for `Done (...)!`, stops the container cleanly, then runs
  `check-boot-log.sh --require-done`: **any** `WARN`/`ERROR`/`FATAL`/
  exception line fails the canary (explicit operator allowlist file
  `CANARY_LOG_ALLOWLIST`, default empty).

**EULA:** the canary never creates or edits `eula.txt`. The snapshot must
already contain `eula=true` from the operator accepting the Minecraft
EULA interactively in the live dir before snapshotting; otherwise the
canary fails closed.

`canary.sh --dry-run [stamp]` runs every local validation and prints the
exact container argv without starting anything.

## Install (operator, on the host)

```bash
cd deploy/smp
sudo bash install.sh --dry-run      # preview: user, files, units, config
sudo bash install.sh                # installs; starts NOTHING
sudoedit /etc/beichen-smp/smp.env   # fill every __SET_ON_DEPLOY__ pin
# configure the per-run quiescence check, or select btrfs mode
sudo systemctl enable --now beichen-smp-snapshot.timer beichen-smp-canary.timer
systemctl list-timers 'beichen-smp-*'
```

`install.sh` never overwrites an existing `/etc/beichen-smp/smp.env` or an
operator-edited `quiesce-hook.sh`, and never starts the live server.
It creates the default snapshot and canary work directories. Grant `beichen-smp`
read access to the source and pinned jar. For custom paths, provision the
directories and adjust the units' `ReadWritePaths` before enabling timers.
Timers: snapshot `OnCalendar=hourly`, canary `OnCalendar=daily`, both
`Persistent=false` with randomized delay.

## Offline verification (run anywhere with bash+rsync, no network)

```bash
cd deploy/smp
bash tests/test-offline.sh        # exit 0 = all checks pass
```

It really executes, against a temp fixture tree: refusal without quiesce
attestation; two snapshots proving `--link-dest` hardlink immutability
(snapshot 1 keeps `v1` after the source changes to `v2`); manifest
corruption rejection; incomplete-snapshot rejection; restore to a new
path (real copy, inode-independent, post-copy verified) and refusal of
existing/live destinations; boot-log clean pass vs `WARN`/`ERROR`
rejection vs allowlist-only pass; canary `--dry-run` pin/isolation checks
(`--network none`, `--read-only`, `--cap-drop ALL`, no published ports),
jar-pin mismatch and unpinned-image rejection, and byte-identical
`eula.txt` after a refused canary (no EULA auto-accept).

Equivalent manual spot-checks:

```bash
SMP_ATTEST_QUIESCED=1 SMP_SOURCE_DIR=$PWD/live SMP_SNAPSHOT_DIR=$PWD/snaps \
  SMP_ENV_FILE=/dev/null bash bin/snapshot.sh        # refuses without =1
bash bin/restore-snapshot.sh --verify-only <stamp>   # manifest check
bash bin/check-boot-log.sh boot.log --require-done   # WARN/ERROR => exit 1
```

## Outstanding operator inputs (nothing here invents them)

1. **Pins in `/etc/beichen-smp/smp.env`:** real `VANILLA_JAR` path +
   `VANILLA_JAR_SHA256`, and `CANARY_IMAGE` digest of a locally-pulled
   Java runtime image. Scripts fail closed on `__SET_ON_DEPLOY__`.
2. **Per-run quiescence check** configured on the host (or btrfs mode), and the
   matching `ReadWritePaths`/path overrides adjusted if the env-file paths
   differ from the unit defaults.
3. **Container runtime execution as the `beichen-smp` service user**
   (rootless podman for that user, or a drop-in pointing
   `CANARY_RUNTIME` at a rootful runtime) — verified only via
   `--dry-run` offline; the container boot itself is exercised by the
   first real daily run on the host.
4. **Btrfs mode** additionally needs `SMP_SOURCE_DIR` to be a btrfs
   subvolume and btrfs privileges for the service user.
