#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage: install_blood.sh --version <ver> --arch <arch> --sha256 <64-hex> [options]

Options:
  --version <ver>       Blood version without leading 'v' (e.g. 0.0.28)
  --arch <arch>         Target archive arch: linux-x86_64, linux-arm64, or macos-arm64
  --sha256 <64-hex>     Required lowercase 64-char SHA-256 of the official release tarball
  --install-dir <dir>   Destination toolchain dir (default: $HOME/.blood/toolchains/v<ver>)
  --bin-dir <dir>       Destination symlink dir (default: $HOME/.blood/bin)
  --archive <path>      Use a local tarball instead of downloading (still SHA-256 verified)
  --no-default          Do not update $HOME/.blood/default
EOF
  exit 2
}

VERSION=""
ARCH=""
EXPECTED_SHA256=""
INSTALL_DIR=""
BIN_DIR=""
LOCAL_ARCHIVE=""
SET_DEFAULT="1"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --version)
      [ "$#" -ge 2 ] || usage
      VERSION="$2"
      shift 2
      ;;
    --arch)
      [ "$#" -ge 2 ] || usage
      ARCH="$2"
      shift 2
      ;;
    --sha256)
      [ "$#" -ge 2 ] || usage
      EXPECTED_SHA256="$2"
      shift 2
      ;;
    --install-dir)
      [ "$#" -ge 2 ] || usage
      INSTALL_DIR="$2"
      shift 2
      ;;
    --bin-dir)
      [ "$#" -ge 2 ] || usage
      BIN_DIR="$2"
      shift 2
      ;;
    --archive)
      [ "$#" -ge 2 ] || usage
      LOCAL_ARCHIVE="$2"
      shift 2
      ;;
    --no-default)
      SET_DEFAULT="0"
      shift
      ;;
    -h|--help)
      usage
      ;;
    *)
      echo "FAIL: unknown argument: $1" >&2
      usage
      ;;
  esac
done

if [ -z "$VERSION" ] || ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z]+)*$ ]]; then
  echo "FAIL: invalid or missing --version: '$VERSION'" >&2
  exit 2
fi

case "$ARCH" in
  linux-x86_64|linux-arm64|macos-arm64) ;;
  *)
    echo "FAIL: unsupported --arch '$ARCH' (expected linux-x86_64, linux-arm64, or macos-arm64)" >&2
    exit 2
    ;;
esac

if ! [[ "$EXPECTED_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
  echo "FAIL: --sha256 must be a 64-character lowercase hexadecimal digest" >&2
  exit 2
fi

if [ -z "$INSTALL_DIR" ]; then
  if [ -z "${HOME:-}" ]; then
    echo "FAIL: HOME is unset and --install-dir was not provided" >&2
    exit 1
  fi
  INSTALL_DIR="$HOME/.blood/toolchains/v${VERSION}"
fi

if [ -z "$BIN_DIR" ]; then
  if [ -z "${HOME:-}" ]; then
    echo "FAIL: HOME is unset and --bin-dir was not provided" >&2
    exit 1
  fi
  BIN_DIR="$HOME/.blood/bin"
fi

case "$INSTALL_DIR" in
  /|.|..)
    echo "FAIL: refusing unsafe --install-dir: '$INSTALL_DIR'" >&2
    exit 2
    ;;
esac

if [ -L "$INSTALL_DIR" ]; then
  echo "FAIL: refusing symlink --install-dir: '$INSTALL_DIR'" >&2
  exit 1
fi

if [ "$SET_DEFAULT" = "1" ] && [ -n "${HOME:-}" ]; then
  default_link="$HOME/.blood/default"
  if [ -e "$default_link" ] && [ ! -L "$default_link" ]; then
    echo "FAIL: refusing to overwrite non-symlink '$default_link'" >&2
    exit 1
  fi
fi

sha256_file() {
  local path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$path" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -- "$path" | awk '{print $1}'
  else
    echo "FAIL: neither sha256sum nor shasum is available" >&2
    exit 1
  fi
}

install_parent="$(dirname -- "$INSTALL_DIR")"
mkdir -p -- "$install_parent" "$BIN_DIR"

work_dir="$(mktemp -d "${install_parent}/.blood-install.XXXXXX")"
backup_dir=""
cleanup() {
  rc=$?
  if [ -n "$backup_dir" ] && [ -e "$backup_dir" ]; then
    if [ ! -e "$INSTALL_DIR" ]; then
      mv -- "$backup_dir" "$INSTALL_DIR" || true
    else
      rm -rf -- "$backup_dir" || true
    fi
  fi
  if [ -n "$work_dir" ] && [ ! -L "$work_dir" ] && [ -d "$work_dir" ]; then
    rm -rf -- "$work_dir" || true
  fi
  return "$rc"
}
trap cleanup EXIT

archive_path="$work_dir/blood-${VERSION}-${ARCH}.tar.gz"
if [ -n "$LOCAL_ARCHIVE" ]; then
  if [ -L "$LOCAL_ARCHIVE" ] || [ ! -f "$LOCAL_ARCHIVE" ]; then
    echo "FAIL: --archive must be a regular non-symlink file: '$LOCAL_ARCHIVE'" >&2
    exit 1
  fi
  cp -- "$LOCAL_ARCHIVE" "$archive_path"
else
  url="https://github.com/anomalyco/blood/releases/download/v${VERSION}/blood-${VERSION}-${ARCH}.tar.gz"
  curl -fsSL \
    --proto '=https' \
    --tlsv1.2 \
    --connect-timeout 30 \
    --max-time 600 \
    --max-filesize 536870912 \
    --retry 3 \
    --retry-delay 2 \
    -o "$archive_path" \
    -- "$url"
fi

if [ -L "$archive_path" ] || [ ! -f "$archive_path" ]; then
  echo "FAIL: downloaded archive is not a regular file" >&2
  exit 1
fi

actual_sha256="$(sha256_file "$archive_path")"
if [ "$actual_sha256" != "$EXPECTED_SHA256" ]; then
  echo "FAIL: SHA-256 mismatch for blood-${VERSION}-${ARCH}.tar.gz: expected $EXPECTED_SHA256, got $actual_sha256" >&2
  exit 1
fi

stage_dir="$work_dir/extract"
mkdir -p -- "$stage_dir"

# Validate archive members before extracting: reject traversal, absolute paths,
# backslashes, devices, FIFOs, sockets, and escaping links.
python3 - "$archive_path" <<'PY'
import posixpath
import sys
import tarfile

archive = sys.argv[1]
max_bytes = 2 * 1024 * 1024 * 1024
total = 0

def safe_rel(raw: str) -> str:
    if not raw or "\x00" in raw or "\\" in raw:
        raise SystemExit(f"FAIL: unsafe archive member path: {raw!r}")
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw):
        raise SystemExit(f"FAIL: control character in archive member path: {raw!r}")
    if raw.startswith("/"):
        raise SystemExit(f"FAIL: absolute archive member path: {raw!r}")
    parts = raw.split("/")
    if any(p == ".." for p in parts):
        raise SystemExit(f"FAIL: parent traversal in archive member path: {raw!r}")
    norm = posixpath.normpath(raw)
    if norm.startswith("/") or norm == ".." or norm.startswith("../"):
        raise SystemExit(f"FAIL: escaping archive member path: {raw!r}")
    return norm

with tarfile.open(archive, "r:gz") as tf:
    for info in tf.getmembers():
        norm = safe_rel(info.name)
        if info.isreg():
            if info.size < 0:
                raise SystemExit(f"FAIL: negative size in archive member: {info.name!r}")
            total += info.size
            if total > max_bytes:
                raise SystemExit("FAIL: archive expanded size exceeds safety limit")
        elif info.isdir():
            continue
        elif info.issym() or info.islnk():
            target = info.linkname
            if not target or "\x00" in target or "\\" in target or target.startswith("/"):
                raise SystemExit(f"FAIL: unsafe link target {target!r} for {info.name!r}")
            if info.issym():
                base = posixpath.dirname(norm) if norm != "." else ""
                resolved = posixpath.normpath(posixpath.join(base, target))
            else:
                resolved = safe_rel(target)
            if resolved.startswith("/") or resolved == ".." or resolved.startswith("../"):
                raise SystemExit(f"FAIL: escaping link target {target!r} for {info.name!r}")
        else:
            raise SystemExit(f"FAIL: unsupported archive entry type for {info.name!r}")
PY

# Preserve file permissions and mtimes (including pax timestamps for std-store).
tar -xzpf "$archive_path" -C "$stage_dir"

payload=""
if [ -f "$stage_dir/blood" ] && [ -f "$stage_dir/blood-dev" ]; then
  payload="$stage_dir"
else
  mapfile -t top_entries < <(find "$stage_dir" -mindepth 1 -maxdepth 1 -print)
  if [ "${#top_entries[@]}" -eq 1 ] && [ ! -L "${top_entries[0]}" ] && [ -d "${top_entries[0]}" ]; then
    cand="${top_entries[0]}"
    if [ -f "$cand/blood" ] && [ -f "$cand/blood-dev" ]; then
      payload="$cand"
    fi
  fi
fi

if [ -z "$payload" ]; then
  echo "FAIL: archive did not contain 'blood' and 'blood-dev' at root or under a single top-level directory" >&2
  exit 1
fi

for bin_name in blood blood-dev; do
  if [ -L "$payload/$bin_name" ] || [ ! -f "$payload/$bin_name" ] || [ ! -x "$payload/$bin_name" ]; then
    echo "FAIL: expected executable regular file '$bin_name' in archive payload" >&2
    exit 1
  fi
done

ver="$("$payload/blood" --version)"
if ! grep -Fq "blood ${VERSION} (" <<< "$ver"; then
  echo "FAIL: expected 'blood ${VERSION} (' from installed binary, got: $ver" >&2
  exit 1
fi

if [ -e "$INSTALL_DIR" ]; then
  backup_dir="${install_parent}/.blood-old.$$.$(date +%s)"
  mv -- "$INSTALL_DIR" "$backup_dir"
fi

mv -- "$payload" "$INSTALL_DIR"
if [ -n "$backup_dir" ] && [ -e "$backup_dir" ]; then
  rm -rf -- "$backup_dir"
  backup_dir=""
fi

ln -sfn "$INSTALL_DIR/blood" "$BIN_DIR/blood"
ln -sfn "$INSTALL_DIR/blood-dev" "$BIN_DIR/blood-dev"

if [ "$SET_DEFAULT" = "1" ] && [ -n "${HOME:-}" ]; then
  mkdir -p -- "$HOME/.blood"
  default_link="$HOME/.blood/default"
  if [ "$INSTALL_DIR" = "$HOME/.blood/toolchains/v${VERSION}" ]; then
    ln -sfn "toolchains/v${VERSION}" "$default_link"
  else
    ln -sfn "$INSTALL_DIR" "$default_link"
  fi
fi

echo "ok: installed $ver at $INSTALL_DIR (sha256=$actual_sha256)"
