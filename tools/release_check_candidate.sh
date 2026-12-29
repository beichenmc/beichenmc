#!/usr/bin/env bash
# Stricter than the Linux system-library alpha. A nonzero result is a hold for
# portable distribution, not an instruction to remove the OpenSSL dependency.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo 'usage: release_check_candidate.sh EXTRACTED_BUNDLE REPORT_DIR' >&2
    exit 2
fi
bundle=$1
reports=$2
case "${bundle##*/}" in
    *-linux-x86_64) target=linux-x86_64-baseline ;;
    *-linux-arm64) target=linux-arm64 ;;
    *) echo "Unknown Linux bundle: $bundle" >&2; exit 2 ;;
esac
mkdir -p -- "$reports"
rc=0
for app in xbeichen xbeichen_proxy xb_pregen; do
    blood-dev release-check --strict --target "$target" --max-glibc "${MAX_GLIBC:-2.38}" "$bundle/$app" 2>&1 | tee "$reports/$app.log" || rc=1
done
exit "$rc"
