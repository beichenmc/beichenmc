#!/usr/bin/env bash
# test-launcher.sh — Verifies beichenmc-launch.sh across every fleet CPU archetype,
# fallback chain, and BEICHEN_TIER override.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
LAUNCHER="$HERE/beichenmc-launch.sh"

TMP=$(mktemp -d /tmp/beichen_launcher_test.XXXXXX)
trap 'rm -rf "$TMP"' EXIT

BIN_ALL="$TMP/bin-all"
BIN_V3_ONLY="$TMP/bin-v3-only"
BIN_PORTABLE="$TMP/bin-portable"
mkdir -p "$BIN_ALL" "$BIN_V3_ONLY" "$BIN_PORTABLE"

for b in beichenmc-x86_64-v4 beichenmc-x86_64-v3 beichenmc-aarch64 beichenmc; do
  printf '#!/bin/sh\necho "ran:%s:$*"\n' "$b" > "$BIN_ALL/$b"
  chmod +x "$BIN_ALL/$b"
done
cp "$BIN_ALL/beichenmc-x86_64-v3" "$BIN_V3_ONLY/beichenmc-x86_64-v3"
cp "$BIN_ALL/beichenmc" "$BIN_PORTABLE/beichenmc"

PASS=0
FAIL=0

assert_detect() {
  local name="$1" arch="$2" flags="$3" bindir="$4" expect_tier="$5" expect_bin="$6" override="${7:-auto}"
  local ci="$TMP/cpuinfo_$PASS"
  if [ "$arch" = "aarch64" ]; then
    printf 'processor\t: 0\nFeatures\t: %s\n' "$flags" > "$ci"
  else
    printf 'processor\t: 0\nmodel name\t: %s\nflags\t\t: %s\n' "$name" "$flags" > "$ci"
  fi

  local out
  out=$(BEICHEN_BIN_DIR="$bindir" BEICHEN_TIER="$override" sh "$LAUNCHER" --detect-only --arch "$arch" --cpuinfo "$ci")
  local expected="tier=$expect_tier bin=$bindir/$expect_bin"
  if [ "$out" = "$expected" ]; then
    printf "  [PASS] %-44s -> %s (%s)\n" "$name" "$expect_tier" "$expect_bin"
    PASS=$((PASS + 1))
  else
    printf "  [FAIL] %-44s\n         got:      %s\n         expected: %s\n" "$name" "$out" "$expected" >&2
    FAIL=$((FAIL + 1))
  fi
}

echo "=== Testing beichenmc-launch.sh across fleet CPU archetypes ==="

# ARM64 fleet
assert_detect "OCI Ampere Altra A1 (Neoverse N1)" \
  "aarch64" "fp asimd evtstrm aes pmull sha1 sha2 crc32 atomics fphp asimdhp cpuid asimdrdm lrcpc dcpop asimddp" \
  "$BIN_ALL" "aarch64" "beichenmc-aarch64"

assert_detect "GCP Tau T2A (Ampere Altra)" \
  "aarch64" "fp asimd aes pmull sha1 sha2 crc32 atomics asimddp" \
  "$BIN_ALL" "aarch64" "beichenmc-aarch64"

assert_detect "GCP Axion C4A (Neoverse V2)" \
  "aarch64" "fp asimd aes pmull sha1 sha2 crc32 atomics asimddp sve sve2 bf16 i8mm" \
  "$BIN_ALL" "aarch64" "beichenmc-aarch64"

# x86_64-v3 fleet (AVX2, no fast AVX-512)
V3_FLAGS="fpu vme de pse tsc msr pae mce cx8 apic sep mtrr pge mca cmov pat pse36 clflush mmx fxsr sse sse2 sse3 pclmulqdq ssse3 fma cx16 sse4_1 sse4_2 movbe popcnt aes xsave avx f16c rdrand avx2 bmi1 bmi2"

assert_detect "AMD Ryzen 9 5900XT (Zen 3)" \
  "x86_64" "$V3_FLAGS vaes vpclmulqdq" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3"

assert_detect "x86_64 Zen 3 / Haswell+ baseline" \
  "x86_64" "$V3_FLAGS" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3"

assert_detect "AMD EPYC Milan (GCP N2D/C2D, Zen 3)" \
  "x86_64" "$V3_FLAGS" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3"

# Downclocking AVX-512 Xeons MUST stay on x86_64-v3
assert_detect "Intel Xeon Skylake-X (downclocking AVX-512)" \
  "x86_64" "$V3_FLAGS avx512f avx512dq avx512cd avx512bw avx512vl" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3"

assert_detect "Intel Xeon Cascade Lake (downclocking VNNI)" \
  "x86_64" "$V3_FLAGS avx512f avx512dq avx512cd avx512bw avx512vl avx512_vnni" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3"

# x86_64-v4 fleet (full-speed AVX-512)
V4_FLAGS="$V3_FLAGS avx512f avx512dq avx512cd avx512bw avx512vl avx512_vnni avx512_vbmi avx512_vbmi2 avx512_vpopcntdq avx512_bitalg"

assert_detect "AMD Ryzen 9 7900 (Zen 4)" \
  "x86_64" "$V4_FLAGS avx512_bf16" \
  "$BIN_ALL" "x86_64-v4" "beichenmc-x86_64-v4"

assert_detect "AMD Ryzen 9 9900X (Zen 5)" \
  "x86_64" "$V4_FLAGS avx512_bf16 avx512_vp2intersect" \
  "$BIN_ALL" "x86_64-v4" "beichenmc-x86_64-v4"

assert_detect "AMD Ryzen 9 9950X3D (Zen 5)" \
  "x86_64" "$V4_FLAGS avx512_bf16" \
  "$BIN_ALL" "x86_64-v4" "beichenmc-x86_64-v4"

assert_detect "AMD EPYC Genoa / Turin (GCP C3D/C4D)" \
  "x86_64" "$V4_FLAGS avx512_bf16" \
  "$BIN_ALL" "x86_64-v4" "beichenmc-x86_64-v4"

assert_detect "Intel Xeon Ice Lake / Sapphire / Granite" \
  "x86_64" "$V4_FLAGS avx512_ifma" \
  "$BIN_ALL" "x86_64-v4" "beichenmc-x86_64-v4"

# Graceful fallback + override + legacy x86_64
assert_detect "Zen 4 host fallback when only v3 exists" \
  "x86_64" "$V4_FLAGS" \
  "$BIN_V3_ONLY" "x86_64-v4" "beichenmc-x86_64-v3"

assert_detect "BEICHEN_TIER=x86_64-v3 override on Zen 5" \
  "x86_64" "$V4_FLAGS" \
  "$BIN_ALL" "x86_64-v3" "beichenmc-x86_64-v3" "x86_64-v3"

assert_detect "Legacy SSE4.2 CPU -> portable fallback" \
  "x86_64" "fpu sse sse2 sse4_1 sse4_2 popcnt" \
  "$BIN_PORTABLE" "portable" "beichenmc"

# Verify exec argument forwarding
EXEC_OUT=$(BEICHEN_BIN_DIR="$BIN_ALL" BEICHEN_LAUNCH_QUIET=1 BEICHEN_TIER=x86_64-v3 sh "$LAUNCHER" server.toml --perf-map)
if [ "$EXEC_OUT" = "ran:beichenmc-x86_64-v3:server.toml --perf-map" ]; then
  printf "  [PASS] %-44s -> %s\n" "exec forwards CLI args intact" "$EXEC_OUT"
  PASS=$((PASS + 1))
else
  printf "  [FAIL] exec arg forwarding got: %s\n" "$EXEC_OUT" >&2
  FAIL=$((FAIL + 1))
fi

# Verify real local host detection
HOST_OUT=$(BEICHEN_BIN_DIR="$BIN_ALL" sh "$LAUNCHER" --detect-only)
printf "  [INFO] Live host detection: %s\n" "$HOST_OUT"

echo "=== Summary: $PASS passed, $FAIL failed ==="
[ "$FAIL" -eq 0 ]
