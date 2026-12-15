#!/usr/bin/env bash
# test-offline.sh — REAL local offline verification for deploy/smp.
# Needs only bash + rsync + coreutils (sha256sum/find/sort/xargs/grep) and
# python3-or-python for check-boot-log.sh. No server, no container runtime,
# no network, no EULA acceptance (the fixture eula.txt is test data only).
# Exit 0 iff every check passes.
set -u

HERE="$(CDPATH= cd -- "$(dirname "$0")" && pwd)"
BIN="$HERE/../bin"
# Fixture lives under the repo tree (not /tmp) so every bash flavour that
# runs this harness and its subprocesses agrees on the same path.
TMP="$(mktemp -d "$HERE/.offline-test.XXXXXX")" || exit 1
trap 's=$?; rm -rf -- "$TMP"; exit $s' EXIT INT TERM

PASS=0; FAIL=0
ok()   { PASS=$((PASS+1)); printf 'ok   %s\n' "$1"; }
bad()  { FAIL=$((FAIL+1)); printf 'FAIL %s\n' "$1" >&2; }
expect_ok()   { local d="$1"; shift; if "$@" >"$TMP/out.log" 2>&1; then ok "$d"; else bad "$d (exit=$?; log follows)"; sed 's/^/     | /' "$TMP/out.log" >&2; fi; }
expect_fail() { local d="$1"; shift; if "$@" >"$TMP/out.log" 2>&1; then bad "$d (unexpected SUCCESS)"; sed 's/^/     | /' "$TMP/out.log" >&2; else ok "$d"; fi; }
assert_file_eq() { # desc file expected-string
  local got; got="$(cat -- "$2" 2>/dev/null)"
  if [ "$got" = "$3" ]; then ok "$1"; else bad "$1 (got: $got want: $3)"; fi
}

export SMP_ENV_FILE="$TMP/no-such-env.env"   # never read a host config
export SMP_SOURCE_DIR="$TMP/live"
export SMP_SNAPSHOT_DIR="$TMP/snapshots"
mkdir -p -- "$SMP_SOURCE_DIR/world" "$SMP_SOURCE_DIR/playerdata" "$SMP_SOURCE_DIR/logs"
printf 'level-v1\n'   > "$SMP_SOURCE_DIR/world/level.dat"
printf 'unchanged\n'  > "$SMP_SOURCE_DIR/playerdata/stable.txt"
printf 'v1\n'         > "$SMP_SOURCE_DIR/changed.txt"
printf 'boot log 1\n' > "$SMP_SOURCE_DIR/logs/latest.log"
printf 'eula=false\n' > "$SMP_SOURCE_DIR/eula.txt"   # fixture only; snapshot must not care

echo "== snapshot: fail-closed without quiesce attestation =="
expect_fail "snapshot refused without SMP_ATTEST_QUIESCED=1" \
  env -u SMP_ATTEST_QUIESCED SMP_QUIESCE_MODE=attest bash "$BIN/snapshot.sh"
if ls "$SMP_SNAPSHOT_DIR"/*.complete >/dev/null 2>&1; then bad "no snapshot completed on refusal"; else ok "no .complete marker published on refusal"; fi

expect_fail "hourly preflight rejects a static flag alone" \
  env SMP_ATTEST_QUIESCED=1 SMP_QUIESCE_MODE=attest SMP_PRE_SNAPSHOT_HOOK= bash "$BIN/quiesce-hook.sh"
expect_fail "a failed per-run check cannot publish a snapshot" \
  env SMP_ATTEST_QUIESCED=1 SMP_QUIESCE_MODE=attest SMP_PRE_SNAPSHOT_HOOK=false bash "$BIN/snapshot.sh"
echo "== snapshot 1 (attested) =="
expect_ok "snapshot 1 succeeds with attestation" \
  env SMP_ATTEST_QUIESCED=1 SMP_QUIESCE_MODE=attest bash "$BIN/snapshot.sh"
STAMP1="$(basename -- "$(ls -d "$SMP_SNAPSHOT_DIR"/*/ | head -n 1)")"
[ -f "$SMP_SNAPSHOT_DIR/$STAMP1.complete" ] && ok "snapshot 1 has .complete marker ($STAMP1)" || bad "snapshot 1 .complete marker"
assert_file_eq "snapshot 1 captured v1" "$SMP_SNAPSHOT_DIR/$STAMP1/changed.txt" "v1"
[ ! -e "$SMP_SNAPSHOT_DIR/$STAMP1/logs/latest.log" ] && ok "volatile logs/ excluded from snapshot" || bad "logs/ excluded"

echo "== snapshot 2 via --link-dest, source mutated between runs =="
printf 'v2\n' > "$SMP_SOURCE_DIR/changed.txt"
printf 'brand-new\n' > "$SMP_SOURCE_DIR/added.txt"
printf 'boot log 2\n' > "$SMP_SOURCE_DIR/logs/latest.log"
sleep 2
expect_ok "snapshot 2 succeeds" \
  env SMP_ATTEST_QUIESCED=1 SMP_QUIESCE_MODE=attest bash "$BIN/snapshot.sh"
STAMP2="$(basename -- "$(ls -dt "$SMP_SNAPSHOT_DIR"/*/ | head -n 1)")"
[ "$STAMP1" != "$STAMP2" ] && ok "snapshots have distinct stamps" || bad "distinct stamps ($STAMP1 vs $STAMP2)"
assert_file_eq "snapshot 1 still v1 (immutable)" "$SMP_SNAPSHOT_DIR/$STAMP1/changed.txt" "v1"
assert_file_eq "snapshot 2 has v2" "$SMP_SNAPSHOT_DIR/$STAMP2/changed.txt" "v2"
[ -f "$SMP_SNAPSHOT_DIR/$STAMP2/added.txt" ] && ok "snapshot 2 has added file" || bad "snapshot 2 added file"
I1="$(stat -c '%i' "$SMP_SNAPSHOT_DIR/$STAMP1/playerdata/stable.txt")"
I2="$(stat -c '%i' "$SMP_SNAPSHOT_DIR/$STAMP2/playerdata/stable.txt")"
if [ "$I1" = "$I2" ] && [ "$I1" != "0" ]; then ok "unchanged file hardlinked across snapshots (--link-dest CoW)";
else bad "unchanged file hardlinked across snapshots (inode $I1 vs $I2)"; fi
grep -q "^link_dest=$STAMP1\$" "$SMP_SNAPSHOT_DIR/$STAMP2/.beichen-smp-complete.txt" \
  && ok "snapshot 2 records snapshot 1 as link-dest" || bad "snapshot 2 link_dest provenance"

echo "== restore: verify, corrupt-detect, new-path-only =="
expect_ok "restore --verify-only accepts good snapshot 2" \
  bash "$BIN/restore-snapshot.sh" --verify-only "$STAMP2"
expect_ok "restore --verify-only accepts snapshot dir path" \
  bash "$BIN/restore-snapshot.sh" --verify-only "$SMP_SNAPSHOT_DIR/$STAMP2"
printf 'extra\n' > "$SMP_SNAPSHOT_DIR/$STAMP1/unlisted.txt"
expect_fail "restore rejects unlisted files" \
  bash "$BIN/restore-snapshot.sh" --verify-only "$STAMP1"
rm -- "$SMP_SNAPSHOT_DIR/$STAMP1/unlisted.txt"
mv "$SMP_SNAPSHOT_DIR/$STAMP1/.beichen-smp-complete.txt" "$TMP/provenance"
expect_fail "restore rejects missing provenance" \
  bash "$BIN/restore-snapshot.sh" --verify-only "$STAMP1"
mv "$TMP/provenance" "$SMP_SNAPSHOT_DIR/$STAMP1/.beichen-smp-complete.txt"
printf 'CORRUPT\n' >> "$SMP_SNAPSHOT_DIR/$STAMP1/changed.txt"
expect_fail "restore --verify-only REJECTS corrupted snapshot 1" \
  bash "$BIN/restore-snapshot.sh" --verify-only "$STAMP1"
mkdir -p -- "$SMP_SNAPSHOT_DIR/20990101T000000Z"
printf 'x\n' > "$SMP_SNAPSHOT_DIR/20990101T000000Z/file.txt"
expect_fail "restore refuses INCOMPLETE snapshot (no marker)" \
  bash "$BIN/restore-snapshot.sh" 20990101T000000Z "$TMP/restored-incomplete"

expect_ok "restore snapshot 2 to a NEW path" \
  bash "$BIN/restore-snapshot.sh" "$STAMP2" "$TMP/restored2"
# Exercise the exact copy gate with an independent, damaged destination.
mkdir "$TMP/bad-copy"
rsync -a "$SMP_SNAPSHOT_DIR/$STAMP2/" "$TMP/bad-copy/"
printf 'damaged\n' > "$TMP/bad-copy/changed.txt"
expect_fail "a corrupted destination fails against the original manifest" \
  bash -c '. "$1/lib.sh"; verify_tree "$2" "$3"' _ "$BIN" "$TMP/bad-copy" "$SMP_SNAPSHOT_DIR/$STAMP2.sha256"
assert_file_eq "restored changed.txt == v2" "$TMP/restored2/changed.txt" "v2"
assert_file_eq "restored stable.txt" "$TMP/restored2/playerdata/stable.txt" "unchanged"
[ -f "$TMP/restored2/.beichen-smp-restore.txt" ] && ok "restore provenance file written" || bad "restore provenance"
RI="$(stat -c '%i' "$TMP/restored2/playerdata/stable.txt")"
[ "$RI" != "$I2" ] && ok "restored file does NOT share inode with snapshot (real copy)" || bad "restored inode independence"
expect_fail "restore REFUSES existing destination" \
  bash "$BIN/restore-snapshot.sh" "$STAMP2" "$TMP/restored2"
expect_fail "restore REFUSES the live dir as destination" \
  bash "$BIN/restore-snapshot.sh" "$STAMP2" "$SMP_SOURCE_DIR"
expect_fail "restore REFUSES destination inside live dir" \
  bash "$BIN/restore-snapshot.sh" "$STAMP2" "$SMP_SOURCE_DIR/sub"

echo "== boot-log warning rejection =="
printf '[12:00:00] [Server thread/INFO]: Done (1.234s)! For help, type "help"\n' > "$TMP/clean.log"
expect_ok "clean boot log passes (--require-done)" bash "$BIN/check-boot-log.sh" "$TMP/clean.log" --require-done
printf '[12:00:00] [Server thread/INFO]: Done (1.0s)!\n[12:00:01] [Server thread/WARN]: Failed to load userdata\n' > "$TMP/warn.log"
expect_fail "WARN line rejected" bash "$BIN/check-boot-log.sh" "$TMP/warn.log" --require-done
printf '[12:00:00] [Server thread/INFO]: Done (1.0s)!\n[12:00:01] [Server thread/ERROR]: Exception in chunk load\n' > "$TMP/error.log"
expect_fail "ERROR/Exception line rejected" bash "$BIN/check-boot-log.sh" "$TMP/error.log" --require-done
printf 'Failed to load userdata\n' > "$TMP/allow.txt"
expect_ok "allowlisted warn passes (explicit operator allowlist only)" \
  env CANARY_LOG_ALLOWLIST="$TMP/allow.txt" bash "$BIN/check-boot-log.sh" "$TMP/warn.log" --require-done
printf '[12:00:00] [main/INFO]: Starting\n' > "$TMP/nodone.log"
expect_fail "missing Done marker rejected with --require-done" \
  bash "$BIN/check-boot-log.sh" "$TMP/nodone.log" --require-done

echo "== canary dry-run: pins, isolation argv, EULA =="
mkdir -p -- "$TMP/canary-work"
printf 'fake-vanilla-jar-for-pin-test\n' > "$TMP/server.jar"
JAR_SHA="$(sha256sum -- "$TMP/server.jar" | cut -d' ' -f1)"
DIGEST="$(printf 'a%.0s' $(seq 1 64))"
export CANARY_WORK_BASE="$TMP/canary-work" CANARY_RUNTIME=podman
run_canary() { env VANILLA_JAR="$1" VANILLA_JAR_SHA256="$2" CANARY_IMAGE="$3" bash "$BIN/canary.sh" --dry-run "$4"; }

# Give snapshot 2 an operator-accepted eula (fixture data, as the operator
# would have created in the live dir before snapshotting). The canary must
# inherit it, never write it.
printf 'eula=true\n' > "$SMP_SOURCE_DIR/eula.txt"
sleep 2
expect_ok "snapshot 3 (with inherited operator eula=true)" \
  env SMP_ATTEST_QUIESCED=1 SMP_QUIESCE_MODE=attest bash "$BIN/snapshot.sh"
STAMP3="$(basename -- "$(ls -dt "$SMP_SNAPSHOT_DIR"/*/ | head -n 1)")"

if run_canary "$TMP/server.jar" "$JAR_SHA" "example.invalid/java@sha256:$DIGEST" "$STAMP3" >"$TMP/canary-dry.out" 2>&1; then
  ok "canary --dry-run passes with pinned jar+image and inherited eula"
else bad "canary --dry-run passes"; sed 's/^/     | /' "$TMP/canary-dry.out" >&2; fi
for needle in "--network none" "--pull=never" "--read-only" "--cap-drop ALL" "no-new-privileges" "server.jar:ro"; do
  grep -Fq -- "$needle" "$TMP/canary-dry.out" && ok "canary argv contains: $needle" || bad "canary argv contains: $needle"
done
if grep -Fq -- "--publish" "$TMP/canary-dry.out" || grep -Eq '(^| )-p ' "$TMP/canary-dry.out"; then
  bad "canary argv publishes no ports"
else ok "canary argv publishes no ports"; fi

expect_fail "canary rejects jar SHA mismatch" \
  run_canary "$TMP/server.jar" "$(printf 'b%.0s' $(seq 1 64))" "example.invalid/java@sha256:$DIGEST" "$STAMP3"
expect_fail "canary rejects placeholder jar pin" \
  run_canary "$TMP/server.jar" "__SET_ON_DEPLOY__" "example.invalid/java@sha256:$DIGEST" "$STAMP3"
expect_fail "canary rejects unpinned (tag-only) image" \
  run_canary "$TMP/server.jar" "$JAR_SHA" "example.invalid/java:latest" "$STAMP3"
expect_fail "canary rejects INCOMPLETE snapshot" \
  run_canary "$TMP/server.jar" "$JAR_SHA" "example.invalid/java@sha256:$DIGEST" "20990101T000000Z"

# Hand-built complete snapshot with eula=false: canary must refuse AND
# leave eula.txt byte-identical (no auto-accept).
FAKE="$SMP_SNAPSHOT_DIR/20990202T000000Z"
mkdir -p -- "$FAKE/world"
printf 'level\n' > "$FAKE/world/level.dat"
printf '# eula=true\neula=false\n' > "$FAKE/eula.txt"
(cd -- "$FAKE" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > "$SMP_SNAPSHOT_DIR/20990202T000000Z.sha256")
printf 'stamp=20990202T000000Z\n' > "$SMP_SNAPSHOT_DIR/20990202T000000Z.complete"
EULA_BEFORE="$(sha256sum -- "$FAKE/eula.txt" | cut -d' ' -f1)"
expect_fail "canary rejects snapshot without operator eula=true" \
  run_canary "$TMP/server.jar" "$JAR_SHA" "example.invalid/java@sha256:$DIGEST" "20990202T000000Z"
EULA_AFTER="$(sha256sum -- "$FAKE/eula.txt" | cut -d' ' -f1)"
[ "$EULA_BEFORE" = "$EULA_AFTER" ] && ok "eula.txt untouched by canary (NO auto-accept)" || bad "eula.txt untouched"

echo "== syntax + units =="
for s in "$BIN"/*.sh "$HERE/../install.sh"; do
  bash -n "$s" && ok "bash -n $(basename -- "$s")" || bad "bash -n $(basename -- "$s")"
done
if command -v shellcheck >/dev/null 2>&1; then
  expect_ok "shellcheck clean" shellcheck -x "$BIN"/*.sh "$HERE/../install.sh"
else printf 'skip shellcheck (not installed)\n'; fi
for u in snapshot.service snapshot.timer canary.service canary.timer; do
  [ -f "$HERE/../systemd/beichen-smp-$u" ] && ok "unit present: beichen-smp-$u" || bad "unit present: beichen-smp-$u"
done
grep -q '^OnCalendar=hourly' "$HERE/../systemd/beichen-smp-snapshot.timer" && ok "snapshot timer is hourly" || bad "snapshot timer hourly"
grep -q '^OnCalendar=daily' "$HERE/../systemd/beichen-smp-canary.timer" && ok "canary timer is daily" || bad "canary timer daily"
if command -v systemd-analyze >/dev/null 2>&1 && [ -x /usr/local/lib/beichen-smp/bin/snapshot.sh ]; then
  expect_ok "systemd-analyze verify (units)" systemd-analyze verify \
    "$HERE/../systemd/beichen-smp-snapshot.service" "$HERE/../systemd/beichen-smp-snapshot.timer" \
    "$HERE/../systemd/beichen-smp-canary.service" "$HERE/../systemd/beichen-smp-canary.timer"
else printf 'skip systemd-analyze verify (not installed, or units not installed at /usr/local/lib/beichen-smp)\n'; fi

printf '\nRESULT: %d passed, %d failed\n' "$PASS" "$FAIL"
if [ "$FAIL" -eq 0 ]; then exit 0; else exit 1; fi
