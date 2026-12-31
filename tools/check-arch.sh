#!/usr/bin/env bash
# Marrow-style architecture gate for XBeichen.
# Checks:
#   (a) Strict acyclic Package Tier DAG across pkg/*, plugins/*, apps/*
#       (and parses spikes/*/package.blood cleanly for manifest integrity).
#   (b) Plugin capability isolation: every plugins/*/package.blood declares caps: [].
#   (c) Monolith LOC hygiene: zero stage*_bridge.blood, server.blood,
#       hot_restart_*.blood, or new files > 3,000 LOC (small ratcheted allowlist
#       for untouched pre-existing legacy files only).
#   (d) Blood lint check on core server/net and Java-only proxy packages
#       (0 warnings/errors).
#   (e) FFI, leaf, and Java-only proxy contracts (approved FFI owners/edges,
#       xb_ossl leaf, xb_via pure caps: [], no plugins/* FFI, no xb_geyser/bedrock).
#
# Usage:
#   tools/check-arch.sh [--skip-loc] [--skip-lint] [--strict-advice] [--root DIR] [--self-test]
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DEFAULT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROOT="$DEFAULT_ROOT"
SKIP_LOC=0
SKIP_LINT=0
STRICT_ADVICE=0
SELF_TEST=0

while [ $# -gt 0 ]; do
    case "$1" in
        --skip-loc)
            SKIP_LOC=1
            shift
            ;;
        --skip-lint)
            SKIP_LINT=1
            shift
            ;;
        --strict-advice)
            STRICT_ADVICE=1
            shift
            ;;
        --root)
            if [ $# -lt 2 ]; then
                echo "error: --root requires a directory argument" >&2
                exit 2
            fi
            ROOT="$2"
            shift 2
            ;;
        --self-test)
            SELF_TEST=1
            shift
            ;;
        -h|--help)
            sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown flag '$1'" >&2
            exit 2
            ;;
    esac
done

TMP_LINT_DB=""
cleanup() {
    if [ -n "$TMP_LINT_DB" ] && [ -d "$TMP_LINT_DB" ]; then
        rm -rf "$TMP_LINT_DB"
    fi
}
trap cleanup EXIT

if [ "$SELF_TEST" -eq 1 ]; then
    ARCH_SCRIPT="$0" python3 - <<'PY'
import json, os, shlex, shutil, subprocess, sys, tempfile, textwrap

arch_script = os.environ["ARCH_SCRIPT"]

def run_lint_gate(root, payload, rc=0, strict_advice=False, stderr=""):
    fake_bin = tempfile.mkdtemp(prefix="xb_arch_fakebin_")
    fake_db = tempfile.mkdtemp(prefix="xb_arch_fakedb_")
    payload_path = os.path.join(fake_bin, "stdout.txt")
    stderr_path = os.path.join(fake_bin, "stderr.txt")
    blood_path = os.path.join(fake_bin, "blood")
    try:
        with open(payload_path, "w", encoding="utf-8") as fh:
            fh.write(payload)
        with open(stderr_path, "w", encoding="utf-8") as fh:
            fh.write(stderr)
        with open(blood_path, "w", encoding="utf-8") as fh:
            fh.write(
                "#!/bin/sh\n"
                f"cat {shlex.quote(payload_path)}\n"
                f"cat {shlex.quote(stderr_path)} >&2\n"
                f"exit {int(rc)}\n"
            )
        os.chmod(blood_path, 0o755)
        env = os.environ.copy()
        env["PATH"] = fake_bin + os.pathsep + env.get("PATH", "")
        env["BLOOD_DB"] = fake_db
        cmd = [arch_script, "--root", root, "--skip-loc"]
        if strict_advice:
            cmd.append("--strict-advice")
        return subprocess.run(cmd, capture_output=True, text=True, check=False, env=env)
    finally:
        shutil.rmtree(fake_bin, ignore_errors=True)
        shutil.rmtree(fake_db, ignore_errors=True)

def run_gate(root, skip_loc=False, skip_lint=True):
    cmd = [arch_script, "--root", root]
    if skip_loc:
        cmd.append("--skip-loc")
    if skip_lint:
        cmd.append("--skip-lint")
    return subprocess.run(cmd, capture_output=True, text=True, check=False)

def write_file(base, rel, content):
    path = os.path.join(base, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(textwrap.dedent(content).lstrip("\n"))

def make_valid_fixture(root):
    write_file(root, "pkg/xb_compat/package.blood", """
        Package {
            name: "xb_compat"
            version: "0.1.0"
        }
    """)
    write_file(root, "pkg/xb_api/package.blood", """
        Package {
            name: "xb_api"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_compat", caps: [] } // inner brackets must parse cleanly
            ]
        }
    """)
    write_file(root, "pkg/xb_world_core/package.blood", """
        Package {
            name: "xb_world_core"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_compat" }
            ]
        }
    """)
    write_file(root, "pkg/xb_server/package.blood", """
        Package {
            name: "xb_server"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_api", caps: [] }
                Dep { name: "xb_world_core" }
                Dep { name: "xb_demo_static", caps: [] }
            ]
        }
    """)
    write_file(root, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            caps: []
            deps: [
                Dep { name: "xb_api", caps: [] }
            ]
        }
    """)
    write_file(root, "apps/xbeichen/package.blood", """
        Package {
            name: "xbeichen"
            version: "0.1.0"
            entry: "xbeichen.main"
            deps: [
                Dep { name: "xb_server" }
            ]
        }
    """)
    write_file(root, "spikes/spike_demo/package.blood", """
        Package {
            name: "spike_demo"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_api", caps: [] }
            ]
        }
    """)
    write_file(root, "pkg/xb_server/server.blood", "fn ok() -> i32 { 0 }\n")

APPROVED_AWSLC_ARCHIVES_TEXT = """
    archives: [
        Archive {
            target: "linux-x64"
            url: "https://anoma.ly/release/awslc/files/eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597/awslc-5.19.0-1-linux-x64.tar.gz"
            sha256: "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
        },
        Archive {
            target: "linux-arm64"
            url: "https://anoma.ly/release/awslc/files/8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699/awslc-5.19.0-1-linux-arm64.tar.gz"
            sha256: "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
        },
        Archive {
            target: "windows-x64"
            url: "https://anoma.ly/release/awslc/files/8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3/awslc-5.19.0-1-windows-x64.zip"
            sha256: "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3"
        },
    ]
"""

AWSLC_TLS_LINUX_LIBS = '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]'
AWSLC_TLS_WINDOWS_LIBS = '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "ws2_32", "crypt32", "advapi32", "bcrypt", "user32"]'
AWSLC_PLUGINS_LINUX_LIBS = '["dl", "pthread", "anomaly_awslc_crypto"]'
AWSLC_PLUGINS_WINDOWS_LIBS = '["ws2_32", "kernel32", "anomaly_awslc_crypto", "advapi32", "bcrypt", "user32"]'

def make_awslc_manifest(
    name,
    linux_libs,
    windows_libs,
    linux_srcs='["c_shim/xb_ossl.c"]',
    windows_srcs='["c_shim/xb_ossl.c"]',
    archives=APPROVED_AWSLC_ARCHIVES_TEXT,
    deps="",
    symbols='["xb_*"]',
    extra_links="",
    extra_ffi="",
):
    return f"""
        Package {{
            name: "{name}"
            version: "0.1.0"
            {deps}
            ffi: Ffi {{
                symbols: {symbols}
                {archives}
                {extra_ffi}
                linux: Link {{
                    c_sources: {linux_srcs}
                    libs: {linux_libs}
                }}
                windows: Link {{
                    c_sources: {windows_srcs}
                    libs: {windows_libs}
                }}
                {extra_links}
            }}
        }}
    """

def make_proxy_fixture(root):
    make_valid_fixture(root)
    write_file(root, "pkg/xb_ossl/package.blood", make_awslc_manifest("xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS))
    write_file(root, "pkg/xb_ossl/c_shim/xb_ossl.c", "int xb_stub(void) { return 0; }\n")
    write_file(root, "pkg/xb_http_tls/package.blood", make_awslc_manifest(
        "xb_http_tls",
        AWSLC_TLS_LINUX_LIBS,
        AWSLC_TLS_WINDOWS_LIBS,
        linux_srcs='["c_shim/xb_http_tls.c"]',
        windows_srcs='["c_shim/xb_http_tls.c"]',
    ))
    write_file(root, "pkg/xb_http_tls/c_shim/xb_http_tls.c", "int xb_http_stub(void) { return 0; }\n")
    write_file(root, "pkg/xb_plugins/package.blood", make_awslc_manifest(
        "xb_plugins",
        AWSLC_PLUGINS_LINUX_LIBS,
        AWSLC_PLUGINS_WINDOWS_LIBS,
        linux_srcs='["dl_host.c", "voice_control.c"]',
        windows_srcs='["dl_host.c", "voice_control.c"]',
        symbols='["xb_hot_open"]',
    ))
    write_file(root, "pkg/xb_plugins/dl_host.c", "int xb_dl_stub(void) { return 0; }\n")
    write_file(root, "pkg/xb_plugins/voice_control.c", "int xb_voice_stub(void) { return 0; }\n")
    write_file(root, "pkg/xb_via/package.blood", """
        Package {
            name: "xb_via"
            version: "0.1.0"
            caps: []
        }
    """)
    write_file(root, "pkg/xb_proxy_addons/package.blood", """
        Package {
            name: "xb_proxy_addons"
            version: "0.1.0"
            ffi: Ffi {}
            deps: [
                Dep { name: "xb_ossl", allow_ffi: true }
            ]
        }
    """)
    write_file(root, "pkg/xb_proxy_core/package.blood", """
        Package {
            name: "xb_proxy_core"
            version: "0.1.0"
            ffi: Ffi {}
            deps: [
                Dep { name: "xb_ossl", allow_ffi: true }
                Dep { name: "xb_via" }
                Dep { name: "xb_proxy_addons", allow_ffi: true }
            ]
        }
    """)
    write_file(root, "apps/xbeichen_proxy/package.blood", """
        Package {
            name: "xbeichen_proxy"
            version: "0.1.0"
            entry: "xbeichen_proxy.main"
            ffi: Ffi {}
            deps: [
                Dep { name: "xb_proxy_core", allow_ffi: true },
                Dep { name: "xb_ossl", allow_ffi: true },
            ]
        }
    """)

def make_export_plugin_fixture(root, pkg_ffi=None, pkg_caps="[]", extra_dep="", main_src=None):
    make_valid_fixture(root)
    if pkg_ffi is None:
        pkg_ffi = """
            ffi: Ffi {
                symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"]
            }
        """
    caps_line = f"caps: {pkg_caps}" if pkg_caps is not None else ""
    write_file(root, "plugins/xb_demo_hot/package.blood", f"""
        Package {{
            name: "xb_demo_hot"
            version: "0.1.0"
            {caps_line}
            deps: [
                Dep {{ name: "xb_api", caps: [] }}
                {extra_dep}
            ]
            {pkg_ffi}
        }}
    """)
    if main_src is None:
        main_src = '''
            namespace xb_demo_hot

            // @export("commented_ignored")
            const NOTE: str = "extern fn ignored_in_str() @export(\\"ignored\\")"
            const QUOTE_CHAR: u8 = '"'
            const RAW_NOTE: str = r#"@export("ignored_raw") extern fn nope()"#
            const BLOCK_NOTE: str = """
                extern service Ignored {}
                @export("ignored_block")
                """

            @export("xb_plugin_abi_version")
            pub fn abi_version() -> u32 {
                1u32
            }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 {
                let _ = ctx_handle
                0i32
            }
        '''
    write_file(root, "plugins/xb_demo_hot/main.blood", main_src)

failures = []
total_cases = 0
def expect(name, proc, should_pass, must_contain=None, must_not_contain=None):
    global total_cases
    total_cases += 1
    combined = proc.stdout + proc.stderr
    ok = (proc.returncode == 0) == should_pass
    if ok and must_contain and must_contain not in combined:
        ok = False
    if ok and must_not_contain and must_not_contain in combined:
        ok = False
    if ok:
        print(f"  PASS  {name}")
    else:
        print(f"  FAIL  {name} (rc={proc.returncode}, expected_pass={should_pass}, must_contain={must_contain!r}, must_not_contain={must_not_contain!r})")
        print(proc.stdout)
        print(proc.stderr)
        failures.append(name)

base = tempfile.mkdtemp(prefix="xb_arch_selftest_")
try:
    # 1. Valid fixture with inner Dep { caps: [] } brackets
    d1 = os.path.join(base, "valid")
    make_valid_fixture(d1)
    expect("valid fixture + nested Dep caps: []", run_gate(d1), True, "OVERALL: PASS")

    # 2. Cycle detection (same-tier cycle between xb_api and xb_net)
    d2 = os.path.join(base, "cycle")
    make_valid_fixture(d2)
    write_file(d2, "pkg/xb_api/package.blood", """
        Package {
            name: "xb_api"
            version: "0.1.0"
            deps: [ Dep { name: "xb_net", caps: [] } ]
        }
    """)
    write_file(d2, "pkg/xb_net/package.blood", """
        Package {
            name: "xb_net"
            version: "0.1.0"
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("cycle detection", run_gate(d2), False, "cycle")

    # 3. Upward-tier dependency detection (Tier 0 -> Tier 4)
    d3 = os.path.join(base, "upward")
    make_valid_fixture(d3)
    write_file(d3, "pkg/xb_compat/package.blood", """
        Package {
            name: "xb_compat"
            version: "0.1.0"
            deps: [ Dep { name: "xb_server" } ]
        }
    """)
    expect("upward-tier dep detection", run_gate(d3), False, "upward")

    # 4. Unassigned pkg/* detection
    d4 = os.path.join(base, "unassigned")
    make_valid_fixture(d4)
    write_file(d4, "pkg/xb_mystery/package.blood", """
        Package {
            name: "xb_mystery"
            version: "0.1.0"
        }
    """)
    expect("unassigned package detection", run_gate(d4), False, "unassigned")

    # 5. Non-empty plugin caps detection
    d5 = os.path.join(base, "nonempty_caps")
    make_valid_fixture(d5)
    write_file(d5, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            caps: [Fs, Net]
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("non-empty plugin caps detection", run_gate(d5), False, "non-empty caps")

    # 6. Missing plugin caps (must NOT be fooled by Dep { caps: [] }!)
    d6 = os.path.join(base, "missing_caps")
    make_valid_fixture(d6)
    write_file(d6, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            deps: [ Dep { name: "xb_api", caps: [] } ]
        }
    """)
    expect("missing plugin caps (not fooled by Dep caps)", run_gate(d6), False, "missing caps")

    # 7. stage*_bridge.blood > 3000 LOC detection
    d7 = os.path.join(base, "stage_loc")
    make_valid_fixture(d7)
    write_file(d7, "pkg/xb_server/stage9_bridge.blood", "// line\n" * 3005)
    expect("stage*_bridge.blood > 3000 LOC", run_gate(d7), False, "stage9_bridge.blood")

    # 8. New non-allowlisted file > 3000 LOC detection
    d8 = os.path.join(base, "new_loc")
    make_valid_fixture(d8)
    write_file(d8, "pkg/xb_world_core/giant_new.blood", "// line\n" * 3001)
    expect("new file > 3000 LOC", run_gate(d8), False, "giant_new.blood")

    # 9. Grandfathered legacy file allowed at/under ratchet, rejected above ratchet
    d9 = os.path.join(base, "legacy_ok")
    make_valid_fixture(d9)
    write_file(d9, "pkg/xb_server/commands_extra.blood", "// line\n" * 3500)
    expect("grandfathered legacy within ratchet", run_gate(d9), True, "OVERALL: PASS")

    d10 = os.path.join(base, "legacy_grow")
    make_valid_fixture(d10)
    write_file(d10, "pkg/xb_server/commands_extra.blood", "// line\n" * 6000)
    expect("grandfathered legacy exceeding ratchet", run_gate(d10), False, "commands_extra.blood")

    # 10b. Java-only proxy stack & AWS-LC FFI contract cases
    dp_ok = os.path.join(base, "proxy_valid")
    make_proxy_fixture(dp_ok)
    expect("valid Java-only proxy stack + AWS-LC FFI/archives", run_gate(dp_ok), True, "OVERALL: PASS")

    dp_nonleaf = os.path.join(base, "ossl_nonleaf")
    make_proxy_fixture(dp_nonleaf)
    write_file(dp_nonleaf, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, deps='deps: [ Dep { name: "xb_compat" } ]'
    ))
    expect("xb_ossl non-leaf rejected", run_gate(dp_nonleaf), False, "leaf")

    dp_sys_ssl = os.path.join(base, "ossl_sys_ssl")
    make_proxy_fixture(dp_sys_ssl)
    write_file(dp_sys_ssl, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", '["ssl", "crypto"]', AWSLC_TLS_WINDOWS_LIBS
    ))
    expect("xb_ossl system ssl/crypto rejected", run_gate(dp_sys_ssl), False, "system OpenSSL")

    dp_badlib = os.path.join(base, "ossl_badlib")
    make_proxy_fixture(dp_badlib)
    write_file(dp_badlib, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread", "mariadb"]', AWSLC_TLS_WINDOWS_LIBS
    ))
    expect("xb_ossl unexpected link lib rejected", run_gate(dp_badlib), False, "mariadb")

    dp_dup_lib = os.path.join(base, "ossl_duplib")
    make_proxy_fixture(dp_dup_lib)
    write_file(dp_dup_lib, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]', AWSLC_TLS_WINDOWS_LIBS
    ))
    expect("xb_ossl duplicate link lib rejected", run_gate(dp_dup_lib), False, "duplicate")

    dp_rev_tls = os.path.join(base, "http_tls_rev")
    make_proxy_fixture(dp_rev_tls)
    write_file(dp_rev_tls, "pkg/xb_http_tls/package.blood", make_awslc_manifest(
        "xb_http_tls",
        '["anomaly_awslc_crypto", "anomaly_awslc_ssl", "dl", "pthread"]',
        AWSLC_TLS_WINDOWS_LIBS,
        linux_srcs='["c_shim/xb_http_tls.c"]',
        windows_srcs='["c_shim/xb_http_tls.c"]',
    ))
    expect("xb_http_tls crypto-before-ssl rejected", run_gate(dp_rev_tls), False, "before")

    dp_win_bad = os.path.join(base, "ossl_win_badlib")
    make_proxy_fixture(dp_win_bad)
    write_file(dp_win_bad, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "ws2_32", "crypt32", "advapi32", "bcrypt", "user32", "wininet"]'
    ))
    expect("xb_ossl unexpected windows link lib rejected", run_gate(dp_win_bad), False, "wininet")

    dp_plugins_bad = os.path.join(base, "plugins_badlib")
    make_proxy_fixture(dp_plugins_bad)
    write_file(dp_plugins_bad, "pkg/xb_plugins/package.blood", make_awslc_manifest(
        "xb_plugins",
        '["dl", "pthread", "crypto"]',
        AWSLC_PLUGINS_WINDOWS_LIBS,
        linux_srcs='["dl_host.c", "voice_control.c"]',
        windows_srcs='["dl_host.c", "voice_control.c"]',
        symbols='["xb_hot_open"]',
    ))
    expect("xb_plugins system crypto rejected", run_gate(dp_plugins_bad), False, "system OpenSSL")

    dp_plugins_missing_win = os.path.join(base, "plugins_missing_win")
    make_proxy_fixture(dp_plugins_missing_win)
    write_file(dp_plugins_missing_win, "pkg/xb_plugins/package.blood", f"""
        Package {{
            name: "xb_plugins"
            version: "0.1.0"
            ffi: Ffi {{
                symbols: ["xb_hot_open"]
                {APPROVED_AWSLC_ARCHIVES_TEXT}
                linux: Link {{
                    c_sources: ["dl_host.c", "voice_control.c"]
                    libs: {AWSLC_PLUGINS_LINUX_LIBS}
                }}
            }}
        }}
    """)
    expect("xb_plugins missing windows Link rejected", run_gate(dp_plugins_missing_win), False, "windows")

    dp_linux_winlib = os.path.join(base, "ossl_linux_winlib")
    make_proxy_fixture(dp_linux_winlib)
    write_file(dp_linux_winlib, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", '["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread", "ws2_32"]', AWSLC_TLS_WINDOWS_LIBS
    ))
    expect("xb_ossl windows lib on linux rejected", run_gate(dp_linux_winlib), False, "ws2_32")

    dp_macos_link = os.path.join(base, "ossl_macos_link")
    make_proxy_fixture(dp_macos_link)
    write_file(dp_macos_link, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl",
        AWSLC_TLS_LINUX_LIBS,
        AWSLC_TLS_WINDOWS_LIBS,
        extra_links='macos: Link { c_sources: ["c_shim/xb_ossl.c"] libs: ["ssl", "crypto"] }',
    ))
    expect("xb_ossl unapproved macos Link rejected", run_gate(dp_macos_link), False, "macos")

    dp_no_arch = os.path.join(base, "ossl_no_arch")
    make_proxy_fixture(dp_no_arch)
    write_file(dp_no_arch, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=""
    ))
    expect("xb_ossl missing Ffi.archives rejected", run_gate(dp_no_arch), False, "missing pinned Ffi.archives")

    dp_arch_order = os.path.join(base, "http_tls_arch_order")
    make_proxy_fixture(dp_arch_order)
    swapped_archives = """
        archives: [
            Archive {
                target: "linux-arm64"
                url: "https://anoma.ly/release/awslc/files/8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699/awslc-5.19.0-1-linux-arm64.tar.gz"
                sha256: "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
            },
            Archive {
                target: "linux-x64"
                url: "https://anoma.ly/release/awslc/files/eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597/awslc-5.19.0-1-linux-x64.tar.gz"
                sha256: "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
            },
            Archive {
                target: "windows-x64"
                url: "https://anoma.ly/release/awslc/files/8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3/awslc-5.19.0-1-windows-x64.zip"
                sha256: "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3"
            },
        ]
    """
    write_file(dp_arch_order, "pkg/xb_http_tls/package.blood", make_awslc_manifest(
        "xb_http_tls",
        AWSLC_TLS_LINUX_LIBS,
        AWSLC_TLS_WINDOWS_LIBS,
        linux_srcs='["c_shim/xb_http_tls.c"]',
        windows_srcs='["c_shim/xb_http_tls.c"]',
        archives=swapped_archives,
    ))
    expect("xb_http_tls wrong Ffi.archives order rejected", run_gate(dp_arch_order), False, "target order")

    dp_arch_extra = os.path.join(base, "plugins_arch_extra")
    make_proxy_fixture(dp_arch_extra)
    extra_archives = APPROVED_AWSLC_ARCHIVES_TEXT.rstrip()[:-1] + """
        Archive {
            target: "macos-arm64"
            url: "https://anoma.ly/release/awslc/files/b9ff7f1cbf1bcceb60e4c78c48d214957379593a1989ffe4d21de87d210dc942/awslc-5.19.0-1-macos-arm64.tar.gz"
            sha256: "b9ff7f1cbf1bcceb60e4c78c48d214957379593a1989ffe4d21de87d210dc942"
        },
    ]
    """
    write_file(dp_arch_extra, "pkg/xb_plugins/package.blood", make_awslc_manifest(
        "xb_plugins",
        AWSLC_PLUGINS_LINUX_LIBS,
        AWSLC_PLUGINS_WINDOWS_LIBS,
        linux_srcs='["dl_host.c", "voice_control.c"]',
        windows_srcs='["dl_host.c", "voice_control.c"]',
        symbols='["xb_hot_open"]',
        archives=extra_archives,
    ))
    expect("xb_plugins extra Ffi.archives target rejected", run_gate(dp_arch_extra), False, "macos-arm64")

    dp_arch_sha = os.path.join(base, "ossl_arch_sha")
    make_proxy_fixture(dp_arch_sha)
    bad_sha_archives = APPROVED_AWSLC_ARCHIVES_TEXT.replace(
        'sha256: "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"',
        'sha256: "0000000000000000000000000000000000000000000000000000000000000000"',
    )
    write_file(dp_arch_sha, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=bad_sha_archives
    ))
    expect("xb_ossl tampered Ffi.archives sha256 rejected", run_gate(dp_arch_sha), False, "sha256 mismatch")

    dp_arch_newline = os.path.join(base, "ossl_arch_newline")
    make_proxy_fixture(dp_arch_newline)
    newline_archives = """
        archives: [
            Archive {
                target: "linux-x64"
                url: "https://anoma.ly/release/awslc/files/eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597/awslc-5.19.0-1-linux-x64.tar.gz"
                sha256: "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597"
            }
            Archive {
                target: "linux-arm64"
                url: "https://anoma.ly/release/awslc/files/8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699/awslc-5.19.0-1-linux-arm64.tar.gz"
                sha256: "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699"
            }
            Archive {
                target: "windows-x64"
                url: "https://anoma.ly/release/awslc/files/8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3/awslc-5.19.0-1-windows-x64.zip"
                sha256: "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3"
            }
        ]
    """
    write_file(dp_arch_newline, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=newline_archives
    ))
    expect("xb_ossl newline-separated Ffi.archives accepted", run_gate(dp_arch_newline), True, "OVERALL: PASS")

    dp_arch_sameline = os.path.join(base, "ossl_arch_sameline")
    make_proxy_fixture(dp_arch_sameline)
    sameline_archives = (
        'archives: [ '
        'Archive { target: "linux-x64" url: "https://anoma.ly/release/awslc/files/eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597/awslc-5.19.0-1-linux-x64.tar.gz" sha256: "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597" } '
        'Archive { target: "linux-arm64" url: "https://anoma.ly/release/awslc/files/8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699/awslc-5.19.0-1-linux-arm64.tar.gz" sha256: "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699" } '
        'Archive { target: "windows-x64" url: "https://anoma.ly/release/awslc/files/8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3/awslc-5.19.0-1-windows-x64.zip" sha256: "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3" } '
        ']'
    )
    write_file(dp_arch_sameline, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=sameline_archives
    ))
    expect("xb_ossl same-line unseparated Ffi.archives rejected", run_gate(dp_arch_sameline), False, "expected ',' or newline")

    dp_arch_leadcomma = os.path.join(base, "ossl_arch_leadcomma")
    make_proxy_fixture(dp_arch_leadcomma)
    write_file(dp_arch_leadcomma, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=newline_archives.replace("archives: [", "archives: [,")
    ))
    expect("xb_ossl leading comma Ffi.archives rejected", run_gate(dp_arch_leadcomma), False, "unexpected token in archives list")

    dp_arch_dblcomma = os.path.join(base, "ossl_arch_dblcomma")
    make_proxy_fixture(dp_arch_dblcomma)
    write_file(dp_arch_dblcomma, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=APPROVED_AWSLC_ARCHIVES_TEXT.replace("},", "},,", 1)
    ))
    expect("xb_ossl consecutive comma Ffi.archives rejected", run_gate(dp_arch_dblcomma), False, "unexpected token in archives list")

    dp_arch_url = os.path.join(base, "ossl_arch_url")
    make_proxy_fixture(dp_arch_url)
    bad_url_archives = APPROVED_AWSLC_ARCHIVES_TEXT.replace("https://anoma.ly/", "https://evil.example/")
    write_file(dp_arch_url, "pkg/xb_ossl/package.blood", make_awslc_manifest(
        "xb_ossl", AWSLC_TLS_LINUX_LIBS, AWSLC_TLS_WINDOWS_LIBS, archives=bad_url_archives
    ))
    expect("xb_ossl tampered Ffi.archives url rejected", run_gate(dp_arch_url), False, "url mismatch")

    dp_other_arch = os.path.join(base, "other_arch_rejected")
    make_proxy_fixture(dp_other_arch)
    write_file(dp_other_arch, "pkg/xb_hot_restart/package.blood", f"""
        Package {{
            name: "xb_hot_restart"
            version: "0.1.0"
            ffi: Ffi {{
                symbols: ["xb_hr_close"]
                {APPROVED_AWSLC_ARCHIVES_TEXT}
            }}
        }}
    """)
    expect("unapproved package Ffi.archives rejected", run_gate(dp_other_arch), False, "unapproved Ffi.archives")

    dp_other_sys = os.path.join(base, "other_sys_ssl_rejected")
    make_proxy_fixture(dp_other_sys)
    write_file(dp_other_sys, "pkg/xb_hot_restart/package.blood", """
        Package {
            name: "xb_hot_restart"
            version: "0.1.0"
            ffi: Ffi {
                symbols: ["xb_hr_close"]
                linux: Link {
                    libs: ["ssl"]
                }
            }
        }
    """)
    expect("other package system ssl lib rejected", run_gate(dp_other_sys), False, "system OpenSSL")

    dp_via_caps = os.path.join(base, "via_caps")
    make_proxy_fixture(dp_via_caps)
    write_file(dp_via_caps, "pkg/xb_via/package.blood", """
        Package {
            name: "xb_via"
            version: "0.1.0"
        }
    """)
    expect("xb_via missing caps: [] rejected", run_gate(dp_via_caps), False, "xb_via")

    dp_via_ffi = os.path.join(base, "via_ffi")
    make_proxy_fixture(dp_via_ffi)
    write_file(dp_via_ffi, "pkg/xb_via/package.blood", """
        Package {
            name: "xb_via"
            version: "0.1.0"
            caps: []
            ffi: Ffi {}
        }
    """)
    expect("xb_via ffi block rejected", run_gate(dp_via_ffi), False, "xb_via")

    dp_geyser = os.path.join(base, "proxy_geyser")
    make_proxy_fixture(dp_geyser)
    write_file(dp_geyser, "apps/xbeichen_proxy/package.blood", """
        Package {
            name: "xbeichen_proxy"
            version: "0.1.0"
            entry: "xbeichen_proxy.main"
            ffi: Ffi {}
            deps: [
                Dep { name: "xb_proxy_core", allow_ffi: true },
                Dep { name: "xb_geyser", allow_ffi: true },
                Dep { name: "xb_ossl", allow_ffi: true },
            ]
        }
    """)
    expect("stale xb_geyser dep rejected", run_gate(dp_geyser), False, "xb_geyser")

    dp_fwd_own = os.path.join(base, "proxy_fwd_own")
    make_proxy_fixture(dp_fwd_own)
    write_file(dp_fwd_own, "pkg/xb_proxy_core/package.blood", """
        Package {
            name: "xb_proxy_core"
            version: "0.1.0"
            ffi: Ffi {
                symbols: ["xb_bad"]
            }
            deps: [
                Dep { name: "xb_ossl", allow_ffi: true }
                Dep { name: "xb_via" }
                Dep { name: "xb_proxy_addons", allow_ffi: true }
            ]
        }
    """)
    expect("proxy forwarder own ffi symbols rejected", run_gate(dp_fwd_own), False, "xb_proxy_core")

    dp_plug_ffi = os.path.join(base, "plugin_ffi")
    make_proxy_fixture(dp_plug_ffi)
    write_file(dp_plug_ffi, "plugins/xb_demo_static/package.blood", """
        Package {
            name: "xb_demo_static"
            version: "0.1.0"
            caps: []
            ffi: Ffi {}
            deps: [
                Dep { name: "xb_api", caps: [] }
            ]
        }
    """)
    expect("plugin ffi block rejected", run_gate(dp_plug_ffi), False, "xb_demo_static")

    dp_bad_edge = os.path.join(base, "bad_allow_ffi_edge")
    make_proxy_fixture(dp_bad_edge)
    write_file(dp_bad_edge, "pkg/xb_server/package.blood", """
        Package {
            name: "xb_server"
            version: "0.1.0"
            deps: [
                Dep { name: "xb_api", caps: [] }
                Dep { name: "xb_world_core" }
                Dep { name: "xb_demo_static", caps: [] }
                Dep { name: "xb_ossl", allow_ffi: true }
            ]
        }
    """)
    expect("unapproved allow_ffi edge rejected", run_gate(dp_bad_edge), False, "allow_ffi")

    # 10c. Approved export-only guest plugin ABI and mutations
    de_ok = os.path.join(base, "plugin_export_valid")
    make_export_plugin_fixture(de_ok)
    expect(
        "valid export-only guest plugin ABI",
        run_gate(de_ok),
        True,
        "plugin_exports=1",
        "owners=1",
    )

    de_extra = os.path.join(base, "plugin_export_extra_sym")
    make_export_plugin_fixture(
        de_extra,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_on_event", "xb_extra"] }',
    )
    expect("guest plugin extra ffi symbol rejected", run_gate(de_extra), False, "xb_demo_hot")

    de_wild = os.path.join(base, "plugin_export_wild_sym")
    make_export_plugin_fixture(
        de_wild,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_*"] }',
    )
    expect("guest plugin wildcard ffi symbol rejected", run_gate(de_wild), False, "xb_demo_hot")

    de_dup_sym = os.path.join(base, "plugin_export_dup_sym")
    make_export_plugin_fixture(
        de_dup_sym,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_abi_version"] }',
    )
    expect("guest plugin duplicate ffi symbol rejected", run_gate(de_dup_sym), False, "xb_demo_hot")

    de_rev_sym = os.path.join(base, "plugin_export_rev_sym")
    make_export_plugin_fixture(
        de_rev_sym,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_on_event", "xb_plugin_abi_version"] }',
    )
    expect("guest plugin reversed ffi symbol order rejected", run_gate(de_rev_sym), False, "xb_demo_hot")

    de_sub_sym = os.path.join(base, "plugin_export_sub_sym")
    make_export_plugin_fixture(
        de_sub_sym,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version"] }',
    )
    expect("guest plugin subset ffi symbol list rejected", run_gate(de_sub_sym), False, "xb_demo_hot")

    de_dup_key = os.path.join(base, "plugin_export_dup_key")
    make_export_plugin_fixture(
        de_dup_key,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"], symbols: [] }',
    )
    expect("guest plugin duplicate symbols key rejected", run_gate(de_dup_key), False, "xb_demo_hot")

    de_link = os.path.join(base, "plugin_export_link")
    make_export_plugin_fixture(
        de_link,
        pkg_ffi="""
            ffi: Ffi {
                symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"]
                linux: Link {
                    c_sources: ["shim.c"]
                    libs: ["dl"]
                }
            }
        """,
    )
    write_file(de_link, "plugins/xb_demo_hot/shim.c", "int shim(void) { return 0; }\n")
    expect("guest plugin c_sources/libs rejected", run_gate(de_link), False, "xb_demo_hot")

    de_opt = os.path.join(base, "plugin_export_opt")
    make_export_plugin_fixture(
        de_opt,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"], extra: true }',
    )
    expect("guest plugin arbitrary ffi option rejected", run_gate(de_opt), False, "xb_demo_hot")

    de_dup_ffi = os.path.join(base, "plugin_export_dup_ffi")
    make_export_plugin_fixture(
        de_dup_ffi,
        pkg_ffi="""
            ffi: Ffi { symbols: ["evil"] }
            ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"] }
        """,
    )
    expect("guest plugin duplicate ffi block rejected", run_gate(de_dup_ffi), False, "duplicate")

    de_trail = os.path.join(base, "plugin_export_trail")
    make_export_plugin_fixture(
        de_trail,
        pkg_ffi='ffi: Ffi { symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"] } trailing',
    )
    expect("guest plugin trailing token after Ffi rejected", run_gate(de_trail), False, "unexpected token after Ffi")

    de_allow_ffi = os.path.join(base, "plugin_export_allow_ffi")
    make_export_plugin_fixture(
        de_allow_ffi,
        extra_dep='Dep { name: "xb_compat", allow_ffi: true }',
    )
    expect("guest plugin dep allow_ffi rejected", run_gate(de_allow_ffi), False, "allow_ffi")

    de_caps = os.path.join(base, "plugin_export_caps")
    make_export_plugin_fixture(de_caps, pkg_caps="[Fs]")
    expect("guest plugin non-empty caps with export ABI rejected", run_gate(de_caps), False, "caps")

    de_missing_exp = os.path.join(base, "plugin_export_missing")
    make_export_plugin_fixture(
        de_missing_exp,
        main_src='''
            namespace xb_demo_hot

            @export("xb_plugin_abi_version")
            pub fn abi_version() -> u32 { 1u32 }
        ''',
    )
    expect("guest plugin missing @export rejected", run_gate(de_missing_exp), False, "xb_plugin_on_event")

    de_dup_exp = os.path.join(base, "plugin_export_dup_fn")
    make_export_plugin_fixture(de_dup_exp)
    write_file(
        de_dup_exp,
        "plugins/xb_demo_hot/extra.blood",
        '''
            namespace xb_demo_hot

            @export("xb_plugin_abi_version")
            pub fn abi_version_dup() -> u32 { 2u32 }
        ''',
    )
    expect("guest plugin duplicate @export across files rejected", run_gate(de_dup_exp), False, "duplicate @export")

    de_wild_exp = os.path.join(base, "plugin_export_wild_fn")
    make_export_plugin_fixture(
        de_wild_exp,
        main_src='''
            namespace xb_demo_hot

            @export("xb_plugin_abi_version")
            pub fn abi_version() -> u32 { 1u32 }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }

            @export("xb_plugin_*")
            pub fn wild() -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin unapproved/wildcard @export rejected", run_gate(de_wild_exp), False, "unapproved @export")

    de_interp_exp = os.path.join(base, "plugin_export_interp_fn")
    make_export_plugin_fixture(
        de_interp_exp,
        main_src='''
            namespace xb_demo_hot

            @export("xb_plugin_$x")
            pub fn abi_version() -> u32 { 1u32 }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin non-plain @export rejected", run_gate(de_interp_exp), False, "@export")

    de_const_exp = os.path.join(base, "plugin_export_const")
    make_export_plugin_fixture(
        de_const_exp,
        main_src='''
            namespace xb_demo_hot

            @export("xb_plugin_abi_version")
            pub const ABI: u32 = 1u32

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin @export on non-fn rejected", run_gate(de_const_exp), False, "must attach to a Blood fn")

    de_nested_exp = os.path.join(base, "plugin_export_nested")
    make_export_plugin_fixture(
        de_nested_exp,
        main_src='''
            namespace xb_demo_hot

            fn hidden() {
                @export("xb_plugin_abi_version")
                pub fn abi_version() -> u32 { 1u32 }
            }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin nested @export rejected", run_gate(de_nested_exp), False, "top level")

    de_extern = os.path.join(base, "plugin_export_extern")
    make_export_plugin_fixture(
        de_extern,
        main_src='''
            namespace xb_demo_hot

            extern fn system(cmd: u64) -> i32

            @export("xb_plugin_abi_version")
            pub fn abi_version() -> u32 { 1u32 }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin extern fn rejected", run_gate(de_extern), False, "extern")

    de_cfn = os.path.join(base, "plugin_export_cfn")
    make_export_plugin_fixture(
        de_cfn,
        main_src='''
            namespace xb_demo_hot

            @c_fn("evil_entry")
            pub fn evil() -> i32 { 0i32 }

            @export("xb_plugin_abi_version")
            pub fn abi_version() -> u32 { 1u32 }

            @export("xb_plugin_on_event")
            pub fn on_event(ctx_handle: u64) -> i32 { 0i32 }
        ''',
    )
    expect("guest plugin @c_fn rejected", run_gate(de_cfn), False, "@c_fn")

    de_native_file = os.path.join(base, "plugin_export_native_file")
    make_export_plugin_fixture(de_native_file)
    write_file(de_native_file, "plugins/xb_demo_hot/shim.c", "int shim(void) { return 0; }\n")
    expect("guest plugin native .c file rejected", run_gate(de_native_file), False, "shim.c")

    de_symlink = os.path.join(base, "plugin_export_symlink")
    make_export_plugin_fixture(de_symlink)
    os.symlink(
        os.path.join(de_symlink, "plugins/xb_demo_hot/main.blood"),
        os.path.join(de_symlink, "plugins/xb_demo_hot/link.blood"),
    )
    expect("guest plugin symlink rejected", run_gate(de_symlink), False, "symlink")

    de_bad_utf8 = os.path.join(base, "plugin_export_bad_utf8")
    make_export_plugin_fixture(de_bad_utf8)
    with open(os.path.join(de_bad_utf8, "plugins/xb_demo_hot/bad.blood"), "wb") as fh:
        fh.write(b"\xff\xfe\n")
    expect("guest plugin unreadable/invalid UTF-8 source rejected", run_gate(de_bad_utf8), False, "unverifiable")

    # 11. Gate (d) Blood lint JSON protocol cases
    expect(
        "lint clean structured JSON",
        run_lint_gate(d1, json.dumps({"ok": True, "errors": 0, "warnings": 0, "advice": 0, "diagnostics": [], "findings": []})),
        True,
        "OVERALL: PASS",
        "Traceback",
    )
    expect(
        "lint refusal diagnostics Vec<str>",
        run_lint_gate(
            d1,
            json.dumps({
                "ok": False,
                "diagnostics": [
                    "[check] rejected dot_call: no method at a.blood:1:2\n  --> a.blood:1:2",
                    "error: 1 definition(s) refused",
                ],
            }),
            rc=0,
        ),
        False,
        "[check] rejected dot_call",
        "Traceback",
    )
    expect(
        "lint query-v2 workspace_refused",
        run_lint_gate(
            d1,
            json.dumps({"route": "query-v2", "ok": False, "error": "workspace_refused", "message": "bad manifest"}),
            rc=1,
        ),
        False,
        "workspace_refused",
        "Traceback",
    )
    expect(
        "lint CLI refusal without diagnostics",
        run_lint_gate(
            d1,
            json.dumps({"ok": False, "error": "unknown_flag", "message": "bad flag", "verb": "lint", "flag": "--nope"}),
            rc=2,
        ),
        False,
        "unknown_flag",
        "Traceback",
    )
    expect(
        "lint ok=false empty diagnostics",
        run_lint_gate(d1, json.dumps({"ok": False, "diagnostics": []}), rc=0),
        False,
        "ok=false",
        "Traceback",
    )
    expect(
        "lint diag warning + finding error",
        run_lint_gate(
            d1,
            json.dumps({
                "warnings": 0,
                "diagnostics": [{"severity": "warning", "file": "pkg/a.blood", "line": 4, "col": 2, "code": "W1", "message": "dwarn"}],
                "findings": [{"severity": "error", "def_name": "foo", "rule": "E1", "message": "ferr"}],
            }),
            rc=0,
        ),
        False,
        "errors=1, warnings=1",
        "Traceback",
    )
    expect(
        "lint dict diagnostic missing severity",
        run_lint_gate(d1, json.dumps({"diagnostics": [{"message": "untyped diag"}]}), rc=0),
        False,
        "untyped diag",
        "Traceback",
    )
    expect(
        "lint warning string diagnostic with ok=true",
        run_lint_gate(d1, json.dumps({"ok": True, "diagnostics": ["warning: unused binding"]}), rc=0),
        False,
        "warnings=1",
        "Traceback",
    )
    expect(
        "lint top-level errors count",
        run_lint_gate(d1, json.dumps({"ok": True, "errors": 2, "warnings": 0, "diagnostics": [], "findings": []}), rc=0),
        False,
        "errors=2",
        "Traceback",
    )
    advice_payload = json.dumps({
        "ok": True,
        "warnings": 0,
        "advice": 1,
        "findings": [{"severity": "advice", "def_name": "bar", "rule": "style", "message": "tip"}],
    })
    expect("lint advice allowed by default", run_lint_gate(d1, advice_payload, rc=0, strict_advice=False), True, "OVERALL: PASS", "Traceback")
    expect("lint advice rejected with --strict-advice", run_lint_gate(d1, advice_payload, rc=0, strict_advice=True), False, "tip", "Traceback")
    expect("lint unexpected JSON array", run_lint_gate(d1, "[]", rc=0), False, "unexpected JSON array", "Traceback")
    expect("lint invalid warnings count", run_lint_gate(d1, json.dumps({"warnings": True}), rc=0), False, "invalid 'warnings' count", "Traceback")
    expect("lint non-JSON stdout", run_lint_gate(d1, "panic: boom", rc=1), False, "non-JSON", "Traceback")
    expect(
        "lint warn/fatal aliases + span + multiple warnings",
        run_lint_gate(
            d1,
            json.dumps({
                "diagnostics": [{"level": "warn", "span": {"file": "pkg/b.blood", "line": 9, "col": 3}, "code": "W2", "message": "wmsg"}],
                "findings": [
                    {"severity": "fatal", "message": "fmsg"},
                    {"severity": "warning", "message": "wmsg2"},
                    {"severity": "warning", "message": "wmsg3"},
                ],
            }),
            rc=0,
        ),
        False,
        "errors=1, warnings=2",
        "Traceback",
    )
finally:
    shutil.rmtree(base, ignore_errors=True)

if failures:
    print(f"SELF-TEST FAILED: {failures}")
    sys.exit(1)
print(f"SELF-TEST OK ({total_cases}/{total_cases} cases passed)")
PY
    exit 0
fi

# Run gates (a), (b), (c) via embedded stdlib-only Python parser, then (d) blood lint.
set +e
python3 - "$ROOT" "$SKIP_LOC" <<'PY'
import glob
import os
import re
import sys

root = os.path.abspath(sys.argv[1])
skip_loc = sys.argv[2] == "1"

# Explicit acyclic Package Tier assignments.
# Lower tiers may never depend on higher tiers; same-tier edges are allowed only if acyclic.
TIER_MAP = {
    # Tier 0: Core / math / rng / compat / ABI / FFI leaf / telemetry primitives
    "xb_compat": 0,
    "xb_math": 0,
    "xb_rng": 0,
    "xb_native_abi": 0,
    "xb_tui": 0,
    "xb_profiler": 0,
    "xb_replay": 0,
    "xb_datapack": 0,
    "xb_hot_restart": 0,
    "xb_http_tls": 0,
    "xb_ossl": 0,
    # Tier 1: Wire / NBT / data / registries / proto / net / rcon / config / extract / plugin API & loader
    "xb_nbt": 1,
    "xb_data": 1,
    "xb_synced_reg": 1,
    "xb_proto": 1,
    "xb_net": 1,
    "xb_rcon": 1,
    "xb_config": 1,
    "xb_extract": 1,
    "xb_api": 1,
    "xb_mod": 1,
    "xb_plugins": 1,
    "xb_via": 1,
    # Tier 2: World core / Anvil / light / rules / world sim / worldgen noise / entity / menu
    "xb_world_core": 2,
    "xb_anvil": 2,
    "xb_light": 2,
    "xb_rules": 2,
    "xb_world_sim": 2,
    "xb_worldgen_noise": 2,
    "xb_entity": 2,
    "xb_menu": 2,
    # Tier 3: Domain engines (all plugins/* are automatically assigned Tier 3 below)
    "xb_advancements": 3,
    "xb_ai": 3,
    "xb_block_entities": 3,
    "xb_blocks": 3,
    "xb_combat": 3,
    "xb_commands": 3,
    "xb_fluids": 3,
    "xb_loot": 3,
    "xb_mobs": 3,
    "xb_player": 3,
    "xb_redstone": 3,
    "xb_survival": 3,
    "xb_worldgen": 3,
    "xb_proxy_addons": 3,
    # Tier 4: Server & proxy orchestration / native host
    "xb_server": 4,
    "xb_native_host": 4,
    "xb_proxy_core": 4,
    # Tier 5: Applications / binaries
    "xbeichen": 5,
    "xbeichen_proxy": 5,
    "xb_plugin_smoke": 5,
    "xb_pregen": 5,
    "xb_probe": 5,
    "xb_replay_fixtures": 5,
    "xb_seedmap": 5,
    "fuzz_codecs": 5,
}

# Packages allowed to declare native FFI symbols or platform Link blocks.
ALLOWED_FFI_OWNERS = {
    "xb_http_tls",
    "xb_hot_restart",
    "xb_ossl",
    "xb_plugins",
    "xb_native_host",
    "xbeichen",
}

# Packages allowed to declare an empty `ffi: Ffi {}` forwarding block only.
ALLOWED_FFI_FORWARDERS = {
    "xb_proxy_addons",
    "xb_proxy_core",
    "xbeichen_proxy",
}

# Exact export-only guest plugin ABI allowed on plugins/* (no native imports or linking).
APPROVED_PLUGIN_EXPORT_SYMBOLS = ("xb_plugin_abi_version", "xb_plugin_on_event")
APPROVED_PLUGIN_EXPORT_SYMBOL_SET = frozenset(APPROVED_PLUGIN_EXPORT_SYMBOLS)
APPROVED_PLUGIN_FFI_INNER_RE = re.compile(
    r'\A\s*symbols\s*:\s*\[\s*"xb_plugin_abi_version"\s*,\s*"xb_plugin_on_event"\s*,?\s*\]\s*,?\s*\Z'
)
NATIVE_CODE_EXTS = {
    ".c",
    ".cc",
    ".cpp",
    ".cxx",
    ".h",
    ".hh",
    ".hpp",
    ".m",
    ".mm",
    ".s",
    ".asm",
    ".rs",
    ".o",
    ".obj",
    ".a",
    ".so",
    ".dylib",
    ".dll",
    ".lib",
}

# Approved `allow_ffi: true` dependency edges (source_pkg -> target_pkg).
ALLOWED_FFI_EDGES = {
    ("xb_extract", "xb_http_tls"),
    ("xb_server", "xb_http_tls"),
    ("xb_server", "xb_hot_restart"),
    ("xb_native_host", "xb_plugins"),
    ("xbeichen", "xb_plugins"),
    ("xbeichen", "xb_native_host"),
    ("xbeichen", "xb_hot_restart"),
    ("xbeichen", "xb_http_tls"),
    ("xb_proxy_addons", "xb_ossl"),
    ("xb_proxy_core", "xb_ossl"),
    ("xb_proxy_core", "xb_proxy_addons"),
    ("xbeichen_proxy", "xb_proxy_core"),
    ("xbeichen_proxy", "xb_ossl"),
    ("xb_plugin_smoke", "xb_plugins"),
}

# Approved pinned AWS-LC prebuilt archives (exact order and values required).
APPROVED_AWSLC_ARCHIVES = (
    (
        "linux-x64",
        "https://anoma.ly/release/awslc/files/eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597/awslc-5.19.0-1-linux-x64.tar.gz",
        "eca8d3abe9fdde789e2a13c6585b7289cbd0a63378c9756216a3efc41cf80597",
    ),
    (
        "linux-arm64",
        "https://anoma.ly/release/awslc/files/8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699/awslc-5.19.0-1-linux-arm64.tar.gz",
        "8d3902b923943a9a4cf76be7bf098371cb8715a414f749769859d94f01a56699",
    ),
    (
        "windows-x64",
        "https://anoma.ly/release/awslc/files/8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3/awslc-5.19.0-1-windows-x64.zip",
        "8abe41202f62287f19b816838cccf3aa258d0e39f399bf1a2a77abac702524b3",
    ),
)
FORBIDDEN_SYSTEM_OPENSSL_LIBS = frozenset({"ssl", "crypto", "libssl", "libcrypto"})
AWSLC_PACKAGE_SPECS = {
    "xb_ossl": {
        "manifest": "pkg/xb_ossl/package.blood",
        "leaf": True,
        "shim_prefix": "c_shim/",
        "libs": {
            "linux": ("anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"),
            "windows": ("anomaly_awslc_ssl", "anomaly_awslc_crypto", "ws2_32", "crypt32", "advapi32", "bcrypt", "user32"),
        },
        "ssl_before_crypto": True,
    },
    "xb_http_tls": {
        "manifest": "pkg/xb_http_tls/package.blood",
        "leaf": False,
        "shim_prefix": "c_shim/",
        "libs": {
            "linux": ("anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"),
            "windows": ("anomaly_awslc_ssl", "anomaly_awslc_crypto", "ws2_32", "crypt32", "advapi32", "bcrypt", "user32"),
        },
        "ssl_before_crypto": True,
    },
    "xb_plugins": {
        "manifest": "pkg/xb_plugins/package.blood",
        "leaf": False,
        "shim_prefix": None,
        "libs": {
            "linux": ("dl", "pthread", "anomaly_awslc_crypto"),
            "windows": ("ws2_32", "kernel32", "anomaly_awslc_crypto", "advapi32", "bcrypt", "user32"),
        },
        "ssl_before_crypto": False,
    },
}
AWSLC_MANIFEST_TO_PKG = {spec["manifest"]: name for name, spec in AWSLC_PACKAGE_SPECS.items()}

# Retired sibling proxy packages disallowed in the Java-only unified release.
FORBIDDEN_PROXY_SIBLINGS = ("xb_geyser",)
FORBIDDEN_PROXY_SIBLING_PREFIXES = ("xb_bedrock_",)

MAX_LOC = 3000

# Ratcheted allowlist ONLY for untouched pre-existing legacy files outside the
# stage*_bridge / server / hot_restart_* refactor slice. Files may shrink freely
# but must never grow past their recorded baseline LOC.
# NEVER add stage*_bridge.blood, server.blood, hot_restart_*.blood, or new files here.
GRANDFATHERED_XB_SERVER = {
    "pkg/xb_server/commands_extra.blood": 5739,
    "pkg/xb_server/world_interact.blood": 5688,
    "pkg/xb_server/plugin_bridge.blood": 5171,
    "pkg/xb_server/pvp_bridge.blood": 5099,
    "pkg/xb_server/mob_smp.blood": 4753,
    "pkg/xb_server/persistence_bridge.blood": 4268,
}

GRANDFATHERED_OTHER_LEGACY = {
    "pkg/xb_commands/brigadier.blood": 10761,
    "pkg/xb_blocks/block_update.blood": 8694,
    "pkg/xb_menu/menu_engine.blood": 7634,
    "pkg/xb_proto/component_wire.blood": 5277,
    "pkg/xb_blocks/tree_growth.blood": 5130,
    "pkg/xb_light/engine.blood": 4183,
    "apps/xb_probe/main.blood": 3929,
    "pkg/xb_native_abi/protocol.blood": 3722,
    "pkg/xb_blocks/placement.blood": 3349,
    "pkg/xb_net/live.blood": 3016,
}

LEGACY_LOC_RATCHET = {**GRANDFATHERED_XB_SERVER, **GRANDFATHERED_OTHER_LEGACY}

# ---------------------------------------------------------------------------
# Proper comment/string-aware nested-bracket parser for package.blood
# ---------------------------------------------------------------------------

def strip_comments(text: str) -> str:
    out = []
    i = 0
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            out.append(c)
            if c == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
        elif c == '"':
            in_str = True
            out.append(c)
            i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
        elif c == "/" and i + 1 < n and text[i + 1] == "*":
            i += 2
            closed = False
            while i + 1 < n:
                if text[i] == "*" and text[i + 1] == "/":
                    i += 2
                    closed = True
                    break
                if text[i] == "\n":
                    out.append("\n")
                i += 1
            if not closed:
                raise ValueError("unterminated block comment")
        else:
            out.append(c)
            i += 1
    return "".join(out)

def find_matching(text: str, start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    i = start
    n = len(text)
    in_str = False
    while i < n:
        c = text[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
        else:
            if c == '"':
                in_str = True
            elif c == open_ch:
                depth += 1
            elif c == close_ch:
                depth -= 1
                if depth == 0:
                    return i
        i += 1
    raise ValueError(f"unmatched '{open_ch}' at offset {start}")

def iter_top_level_fields(body: str):
    """Yield (key, value_start_idx) for depth-0 `key:` entries inside a struct body."""
    i = 0
    n = len(body)
    depth = 0
    in_str = False
    while i < n:
        c = body[i]
        if in_str:
            if c == "\\" and i + 1 < n:
                i += 2
                continue
            if c == '"':
                in_str = False
            i += 1
            continue
        if c == '"':
            in_str = True
            i += 1
            continue
        if c in "{[(":
            depth += 1
            i += 1
            continue
        if c in "}])":
            depth -= 1
            if depth < 0:
                raise ValueError(f"unexpected closing '{c}' at offset {i}")
            i += 1
            continue
        if depth == 0 and (c.isalpha() or c == "_"):
            j = i
            while j < n and (body[j].isalnum() or body[j] == "_"):
                j += 1
            key = body[i:j]
            k = j
            while k < n and body[k].isspace():
                k += 1
            if k < n and body[k] == ":":
                yield key, k + 1
                i = k + 1
                continue
            i = j
            continue
        i += 1

def parse_string_literal(text: str, pos: int):
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text) or text[pos] != '"':
        raise ValueError(f"expected string literal at offset {pos}")
    end = pos + 1
    chars = []
    while end < len(text):
        c = text[end]
        if c == "\\" and end + 1 < len(text):
            chars.append(text[end + 1])
            end += 2
            continue
        if c == '"':
            return "".join(chars), end + 1
        chars.append(c)
        end += 1
    raise ValueError(f"unterminated string literal at offset {pos}")

def parse_string_list(body: str, pos: int):
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for string list at offset {pos}")
    end = find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    items = []
    i = 0
    n = len(inner)
    while i < n:
        while i < n and (inner[i].isspace() or inner[i] == ","):
            i += 1
        if i >= n:
            break
        val, i = parse_string_literal(inner, i)
        items.append(val)
    return items

def parse_plain_string_literal(text: str, pos: int, ctx: str):
    while pos < len(text) and text[pos].isspace():
        pos += 1
    if pos >= len(text) or text[pos] != '"':
        raise ValueError(f"expected plain string literal for {ctx} at offset {pos}")
    end = pos + 1
    while end < len(text):
        c = text[end]
        if c == "\\":
            raise ValueError(f"escape sequence not allowed in {ctx} at offset {end}")
        if c == '"':
            return text[pos + 1 : end], end + 1
        end += 1
    raise ValueError(f"unterminated string literal in {ctx} at offset {pos}")

def parse_archive_list(body: str, pos: int):
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for archives list at offset {pos}")
    end = find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    archives = []
    i = 0
    n = len(inner)
    while True:
        while i < n and inner[i].isspace():
            i += 1
        if i >= n:
            break
        if not inner.startswith("Archive", i) or (i + 7 < n and (inner[i + 7].isalnum() or inner[i + 7] == "_")):
            raise ValueError(f"unexpected token in archives list near {inner[i:i+24]!r}")
        j = i + 7
        while j < n and inner[j].isspace():
            j += 1
        if j >= n or inner[j] != "{":
            raise ValueError(f"expected '{{' after Archive at offset {j}")
        arch_end = find_matching(inner, j, "{", "}")
        arch_body = inner[j + 1 : arch_end]
        entry = {}
        a = 0
        m = len(arch_body)
        while True:
            while a < m and arch_body[a].isspace():
                a += 1
            if a >= m:
                break
            if not (arch_body[a].isalpha() or arch_body[a] == "_"):
                raise ValueError(f"unexpected token in Archive block near {arch_body[a:a+24]!r}")
            ak_end = a
            while ak_end < m and (arch_body[ak_end].isalnum() or arch_body[ak_end] == "_"):
                ak_end += 1
            ak = arch_body[a:ak_end]
            if ak not in ("target", "url", "sha256"):
                raise ValueError(f"unexpected field '{ak}' in Archive block")
            if ak in entry:
                raise ValueError(f"duplicate field '{ak}' in Archive block")
            colon = ak_end
            while colon < m and arch_body[colon].isspace():
                colon += 1
            if colon >= m or arch_body[colon] != ":":
                raise ValueError(f"expected ':' after field '{ak}' in Archive block")
            val, a = parse_plain_string_literal(arch_body, colon + 1, f"Archive.{ak}")
            entry[ak] = val
            while a < m and arch_body[a].isspace():
                a += 1
            if a < m and arch_body[a] == ",":
                a += 1
        missing = [k for k in ("target", "url", "sha256") if k not in entry]
        if missing:
            raise ValueError(f"Archive block missing required field(s): {', '.join(missing)}")
        archives.append((entry["target"], entry["url"], entry["sha256"]))
        i = arch_end + 1
        sep_start = i
        while i < n and inner[i].isspace():
            i += 1
        if i < n:
            if inner[i] == ",":
                i += 1
            elif "\n" not in inner[sep_start:i] and "\r" not in inner[sep_start:i]:
                raise ValueError(f"expected ',' or newline after Archive block near {inner[i:i+24]!r}")
    return archives

def is_system_openssl_lib(lib: str) -> bool:
    norm = lib.strip().lower()
    if norm.startswith("-l"):
        norm = norm[2:]
    return norm in FORBIDDEN_SYSTEM_OPENSSL_LIBS

def validate_awslc_archives(prefix: str, has_archives: bool, archives: list):
    expected_targets = [t for t, _, _ in APPROVED_AWSLC_ARCHIVES]
    if not has_archives:
        return [f"{prefix}: missing pinned Ffi.archives for {expected_targets}"]
    errs = []
    got_targets = [t for t, _, _ in archives]
    expected_by_target = {t: (u, s) for t, u, s in APPROVED_AWSLC_ARCHIVES}
    seen = set()
    dups = []
    for t in got_targets:
        if t in seen and t not in dups:
            dups.append(t)
        seen.add(t)
    if dups:
        errs.append(f"{prefix}: Ffi.archives contains duplicate target(s): {dups}")
    extra = [t for t in got_targets if t not in expected_by_target]
    if extra:
        errs.append(f"{prefix}: Ffi.archives contains unapproved target(s): {extra} (allowed: {expected_targets})")
    missing = [t for t in expected_targets if t not in seen]
    if missing:
        errs.append(f"{prefix}: Ffi.archives missing required target(s): {missing}")
    if len(archives) != len(APPROVED_AWSLC_ARCHIVES):
        errs.append(
            f"{prefix}: Ffi.archives must have exactly {len(APPROVED_AWSLC_ARCHIVES)} entries "
            f"(got {len(archives)}: {got_targets})"
        )
    elif not dups and not extra and not missing and got_targets != expected_targets:
        errs.append(f"{prefix}: Ffi.archives target order must be {expected_targets} (got {got_targets})")
    for idx, (t, u, s) in enumerate(archives):
        exp = expected_by_target.get(t)
        if exp is None:
            continue
        exp_url, exp_sha = exp
        if u != exp_url:
            errs.append(f"{prefix}: Ffi.archives[{idx}] ({t}) url mismatch (got {u!r}, expected {exp_url!r})")
        if s != exp_sha:
            errs.append(f"{prefix}: Ffi.archives[{idx}] ({t}) sha256 mismatch (got {s!r}, expected {exp_sha!r})")
    return errs

def validate_link_libs(field: str, libs: list, expected: tuple, ssl_before_crypto: bool):
    errs = []
    sys_hits = sorted({lib for lib in libs if is_system_openssl_lib(lib)})
    if sys_hits:
        errs.append(f"{field}.libs must not link system OpenSSL libs: {sys_hits}")
    if len(libs) != len(set(libs)):
        errs.append(f"{field}.libs contains duplicate entries: {libs}")
    expected_set = set(expected)
    got_set = set(libs)
    if got_set != expected_set:
        missing = sorted(expected_set - got_set)
        extra = sorted(got_set - expected_set)
        errs.append(
            f"{field}.libs must be exactly {list(expected)} "
            f"(got {libs}; missing={missing}, extra={extra})"
        )
    elif ssl_before_crypto and libs.index("anomaly_awslc_ssl") > libs.index("anomaly_awslc_crypto"):
        errs.append(f"{field}.libs must list 'anomaly_awslc_ssl' before 'anomaly_awslc_crypto' (got {libs})")
    return errs

def parse_ffi_block(body: str, pos: int):
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if not body.startswith("Ffi", pos) or (pos + 3 < len(body) and (body[pos + 3].isalnum() or body[pos + 3] == "_")):
        raise ValueError(f"expected `Ffi {{ ... }}` at offset {pos}")
    j = pos + 3
    while j < len(body) and body[j].isspace():
        j += 1
    if j >= len(body) or body[j] != "{":
        raise ValueError(f"expected '{{' after Ffi at offset {j}")
    end = find_matching(body, j, "{", "}")
    inner = body[j + 1 : end]
    has_symbols = False
    symbols = []
    has_archives = False
    archives = []
    c_sources = []
    libs = []
    platform_libs = {}
    platform_links = {}
    unknown_fields = []
    field_keys = []
    has_own_surface = False
    for fk, fv in iter_top_level_fields(inner):
        has_own_surface = True
        field_keys.append(fk)
        if fk == "symbols":
            if has_symbols:
                raise ValueError("duplicate ffi.symbols")
            has_symbols = True
            symbols.extend(parse_string_list(inner, fv))
        elif fk == "archives":
            if has_archives:
                raise ValueError("duplicate ffi.archives")
            has_archives = True
            archives = parse_archive_list(inner, fv)
        elif fk in ("linux", "macos", "windows"):
            if fk in platform_links:
                raise ValueError(f"duplicate ffi.{fk}")
            s = fv
            while s < len(inner) and inner[s].isspace():
                s += 1
            if not inner.startswith("Link", s) or (s + 4 < len(inner) and (inner[s + 4].isalnum() or inner[s + 4] == "_")):
                raise ValueError(f"expected `Link {{ ... }}` for ffi.{fk} at offset {s}")
            lb = s + 4
            while lb < len(inner) and inner[lb].isspace():
                lb += 1
            if lb >= len(inner) or inner[lb] != "{":
                raise ValueError(f"expected '{{' after Link for ffi.{fk} at offset {lb}")
            lend = find_matching(inner, lb, "{", "}")
            link_inner = inner[lb + 1 : lend]
            plat_libs = platform_libs.setdefault(fk, [])
            link_info = platform_links[fk] = {}
            for lk, lv in iter_top_level_fields(link_inner):
                if lk == "c_sources":
                    if lk in link_info:
                        raise ValueError(f"duplicate ffi.{fk}.c_sources")
                    parsed_srcs = parse_string_list(link_inner, lv)
                    link_info["c_sources"] = parsed_srcs
                    c_sources.extend(parsed_srcs)
                elif lk == "libs":
                    if lk in link_info:
                        raise ValueError(f"duplicate ffi.{fk}.libs")
                    parsed_libs = parse_string_list(link_inner, lv)
                    link_info["libs"] = parsed_libs
                    libs.extend(parsed_libs)
                    plat_libs.extend(parsed_libs)
                else:
                    unknown_fields.append(f"{fk}.{lk}")
        else:
            unknown_fields.append(fk)
    trail = end + 1
    while trail < len(body) and body[trail].isspace():
        trail += 1
    if trail < len(body) and body[trail] == ",":
        trail += 1
        while trail < len(body) and body[trail].isspace():
            trail += 1
    if trail < len(body):
        if not (body[trail].isalpha() or body[trail] == "_"):
            raise ValueError(f"unexpected token after Ffi block at offset {trail}")
        tk = trail
        while tk < len(body) and (body[tk].isalnum() or body[tk] == "_"):
            tk += 1
        while tk < len(body) and body[tk].isspace():
            tk += 1
        if tk >= len(body) or body[tk] != ":":
            raise ValueError(f"unexpected token after Ffi block at offset {trail}")
    return {
        "has_own_surface": has_own_surface,
        "field_keys": field_keys,
        "inner_clean": inner,
        "symbols": symbols,
        "has_archives": has_archives,
        "archives": archives,
        "c_sources": c_sources,
        "libs": libs,
        "platform_libs": platform_libs,
        "platform_links": platform_links,
        "unknown_fields": unknown_fields,
    }

def parse_dep_list(body: str, pos: int):
    """Parse `[ Dep { ... } ... ]` using nested bracket matching."""
    while pos < len(body) and body[pos].isspace():
        pos += 1
    if pos >= len(body) or body[pos] != "[":
        raise ValueError(f"expected '[' for deps list at offset {pos}")
    end = find_matching(body, pos, "[", "]")
    inner = body[pos + 1 : end]
    deps = []
    i = 0
    n = len(inner)
    while i < n:
        while i < n and (inner[i].isspace() or inner[i] == ","):
            i += 1
        if i >= n:
            break
        if inner.startswith("Dep", i) and (i + 3 >= n or not (inner[i + 3].isalnum() or inner[i + 3] == "_")):
            j = i + 3
            while j < n and inner[j].isspace():
                j += 1
            if j >= n or inner[j] != "{":
                raise ValueError(f"expected '{{' after Dep at offset {j}")
            dep_end = find_matching(inner, j, "{", "}")
            dep_body = inner[j + 1 : dep_end]
            dep_name = None
            dep_source = None
            dep_caps = None
            dep_allow_ffi = False
            for dk, dv in iter_top_level_fields(dep_body):
                if dk == "name":
                    dep_name, _ = parse_string_literal(dep_body, dv)
                elif dk == "source":
                    s = dv
                    while s < len(dep_body) and dep_body[s].isspace():
                        s += 1
                    e = s
                    while e < len(dep_body) and (dep_body[e].isalnum() or dep_body[e] in "._"):
                        e += 1
                    dep_source = dep_body[s:e]
                elif dk == "caps":
                    s = dv
                    while s < len(dep_body) and dep_body[s].isspace():
                        s += 1
                    if s < len(dep_body) and dep_body[s] == "[":
                        ce = find_matching(dep_body, s, "[", "]")
                        dep_caps = dep_body[s + 1 : ce].strip()
                elif dk == "allow_ffi":
                    s = dv
                    while s < len(dep_body) and dep_body[s].isspace():
                        s += 1
                    e = s
                    while e < len(dep_body) and (dep_body[e].isalnum() or dep_body[e] == "_"):
                        e += 1
                    tok = dep_body[s:e]
                    if tok == "true":
                        dep_allow_ffi = True
                    elif tok == "false":
                        dep_allow_ffi = False
                    else:
                        raise ValueError(f"invalid allow_ffi value {tok!r} in Dep block")
            if dep_name is None:
                raise ValueError(f"Dep block missing name: {dep_body!r}")
            deps.append({"name": dep_name, "source": dep_source, "caps": dep_caps, "allow_ffi": dep_allow_ffi})
            i = dep_end + 1
        else:
            raise ValueError(f"unexpected token in deps list near: {inner[i:i+24]!r}")
    return deps

def parse_package_manifest(path: str):
    with open(path, "r", encoding="utf-8") as fh:
        raw = fh.read()
    clean = strip_comments(raw)
    m = re.search(r"\bPackage\s*\{", clean)
    if not m:
        raise ValueError("missing top-level `Package { ... }`")
    brace_start = m.end() - 1
    brace_end = find_matching(clean, brace_start, "{", "}")
    body = clean[brace_start + 1 : brace_end]

    name = None
    deps = []
    test_deps = []
    has_caps = False
    caps_raw = None
    has_ffi = False
    ffi = None

    has_deps = False
    has_test_deps = False
    for key, val_pos in iter_top_level_fields(body):
        if key == "name":
            if name is not None:
                raise ValueError("duplicate top-level `name:` declaration")
            name, _ = parse_string_literal(body, val_pos)
        elif key == "deps":
            if has_deps:
                raise ValueError("duplicate top-level `deps:` list")
            has_deps = True
            deps = parse_dep_list(body, val_pos)
        elif key == "test_deps":
            if has_test_deps:
                raise ValueError("duplicate top-level `test_deps:` list")
            has_test_deps = True
            test_deps = parse_dep_list(body, val_pos)
        elif key == "caps":
            if has_caps:
                raise ValueError("duplicate top-level `caps:` declaration")
            has_caps = True
            s = val_pos
            while s < len(body) and body[s].isspace():
                s += 1
            if s >= len(body) or body[s] != "[":
                raise ValueError("top-level `caps:` must be a bracketed list")
            ce = find_matching(body, s, "[", "]")
            caps_raw = body[s + 1 : ce].strip()
        elif key == "ffi":
            if has_ffi:
                raise ValueError("duplicate top-level `ffi:` block")
            has_ffi = True
            ffi = parse_ffi_block(body, val_pos)

    if not name:
        raise ValueError("Package block missing `name`")
    return {
        "name": name,
        "deps": deps,
        "test_deps": test_deps,
        "has_caps": has_caps,
        "caps_raw": caps_raw,
        "has_ffi": has_ffi,
        "ffi": ffi,
        "path": os.path.relpath(path, root).replace("\\", "/"),
    }

# ---------------------------------------------------------------------------
# Parse all manifests (pkg/*, plugins/*, apps/*, spikes/*)
# ---------------------------------------------------------------------------

parse_errors = []
manifests = {}   # pkg/*, plugins/*, apps/*
spikes = {}      # spikes/*

for group, pat in [
    ("pkg", "pkg/*/package.blood"),
    ("plugins", "plugins/*/package.blood"),
    ("apps", "apps/*/package.blood"),
    ("spikes", "spikes/*/package.blood"),
]:
    for path in sorted(glob.glob(os.path.join(root, pat))):
        rel = os.path.relpath(path, root).replace("\\", "/")
        try:
            info = parse_package_manifest(path)
            info["group"] = group
            if group == "spikes":
                spikes[info["name"]] = info
            else:
                if info["name"] in manifests:
                    parse_errors.append(f"duplicate package name '{info['name']}': {rel}")
                manifests[info["name"]] = info
        except Exception as exc:
            parse_errors.append(f"{rel}: {exc}")

# ---------------------------------------------------------------------------
# Gate (a): Strict acyclic Package Tier DAG across pkg/*, plugins/*, apps/*
# ---------------------------------------------------------------------------

tier_errors = []
unassigned = []
upward_deps = []
unknown_workspace_deps = []
same_tier_edges = []

tier_map = dict(TIER_MAP)
for pkg_name, info in manifests.items():
    if info["group"] == "plugins" and pkg_name not in tier_map:
        tier_map[pkg_name] = 3

for pkg_name, info in sorted(manifests.items()):
    if pkg_name not in tier_map:
        unassigned.append(f"{pkg_name} ({info['path']})")

graph = {}
edge_count = 0
for pkg_name, info in sorted(manifests.items()):
    ws_deps = []
    for dep in info["deps"]:
        src = dep["source"]
        if src is not None and src != ".Workspace":
            continue
        target = dep["name"]
        ws_deps.append(target)
        edge_count += 1
        if target not in manifests:
            unknown_workspace_deps.append(f"{pkg_name} -> {target} ({info['path']})")
            continue
        if pkg_name in tier_map and target in tier_map:
            t_from = tier_map[pkg_name]
            t_to = tier_map[target]
            if t_to > t_from:
                upward_deps.append(f"{pkg_name} (T{t_from}) -> {target} (T{t_to})")
            elif t_to == t_from:
                same_tier_edges.append(f"{pkg_name} -> {target} (T{t_from})")
    graph[pkg_name] = ws_deps

# DFS cycle detection over workspace edges
WHITE, GRAY, BLACK = 0, 1, 2
color = {k: WHITE for k in graph}
stack = []
cycles = []
seen_cycles = set()

def dfs(u: str):
    color[u] = GRAY
    stack.append(u)
    for v in graph.get(u, []):
        if v not in color:
            continue
        if color[v] == GRAY:
            idx = stack.index(v)
            cyc = stack[idx:] + [v]
            key = tuple(cyc[:-1])
            min_rot = min(key[i:] + key[:i] for i in range(len(key)))
            if min_rot not in seen_cycles:
                seen_cycles.add(min_rot)
                cycles.append(" -> ".join(cyc))
        elif color[v] == WHITE:
            dfs(v)
    stack.pop()
    color[u] = BLACK

for node in sorted(graph):
    if color[node] == WHITE:
        dfs(node)

for e in parse_errors:
    tier_errors.append(f"manifest parse error: {e}")
for u in unassigned:
    tier_errors.append(f"unassigned package (add to TIER_MAP): {u}")
for d in unknown_workspace_deps:
    tier_errors.append(f"unknown workspace dependency: {d}")
for c in cycles:
    tier_errors.append(f"dependency cycle: {c}")
for u in upward_deps:
    tier_errors.append(f"upward-tier dependency: {u}")

dag_ok = len(tier_errors) == 0

# ---------------------------------------------------------------------------
# Gate (b): Plugin capability isolation (`caps: []` mandatory on plugins/*)
# ---------------------------------------------------------------------------

plugin_errors = []
plugin_count = 0
for pkg_name, info in sorted(manifests.items()):
    if info["group"] != "plugins":
        continue
    plugin_count += 1
    if not info["has_caps"]:
        plugin_errors.append(f"{info['path']}: missing caps: [] declaration")
    elif info["caps_raw"] != "":
        plugin_errors.append(f"{info['path']}: non-empty caps: [{info['caps_raw']}] (must be [])")

caps_ok = len(plugin_errors) == 0 and len(parse_errors) == 0

# ---------------------------------------------------------------------------
# Gate (c): Monolith LOC hygiene
# ---------------------------------------------------------------------------

loc_errors = []
loc_files_checked = 0
loc_legacy_within = 0

if not skip_loc:
    for top in ("pkg", "plugins", "apps"):
        top_dir = os.path.join(root, top)
        if not os.path.isdir(top_dir):
            continue
        for dirpath, _, filenames in os.walk(top_dir):
            for fn in sorted(filenames):
                if not fn.endswith(".blood") or fn == "package.blood":
                    continue
                full = os.path.join(dirpath, fn)
                rel = os.path.relpath(full, root).replace("\\", "/")
                with open(full, "r", encoding="utf-8", errors="replace") as fh:
                    loc = sum(1 for _ in fh)
                loc_files_checked += 1
                if loc <= MAX_LOC:
                    continue
                is_stage_bridge = bool(re.match(r"^pkg/xb_server/stage\d+_bridge\.blood$", rel))
                is_core_monolith = rel == "pkg/xb_server/server.blood" or bool(
                    re.match(r"^pkg/xb_server/hot_restart_.*\.blood$", rel)
                )
                if is_stage_bridge or is_core_monolith:
                    loc_errors.append(f"{rel}: {loc} LOC (> {MAX_LOC}, must be split <= {MAX_LOC})")
                elif rel in LEGACY_LOC_RATCHET:
                    cap = LEGACY_LOC_RATCHET[rel]
                    if loc > cap:
                        loc_errors.append(f"{rel}: {loc} LOC (exceeds legacy ratchet {cap})")
                    else:
                        loc_legacy_within += 1
                else:
                    loc_errors.append(f"{rel}: {loc} LOC (> {MAX_LOC}, unallowlisted)")

loc_ok = True if skip_loc else (len(loc_errors) == 0)

# ---------------------------------------------------------------------------
# Gate (e): FFI, leaf, and Java-only proxy contracts
# ---------------------------------------------------------------------------

def is_forbidden_sibling(name: str) -> bool:
    return name in FORBIDDEN_PROXY_SIBLINGS or name.startswith(FORBIDDEN_PROXY_SIBLING_PREFIXES)

def is_approved_plugin_export_abi(ffi: dict) -> bool:
    return (
        not ffi["unknown_fields"]
        and not ffi["c_sources"]
        and not ffi["libs"]
        and ffi["field_keys"] == ["symbols"]
        and tuple(ffi["symbols"]) == APPROVED_PLUGIN_EXPORT_SYMBOLS
        and bool(APPROVED_PLUGIN_FFI_INNER_RE.match(ffi["inner_clean"]))
    )

def _is_ascii_alpha(ch: str) -> bool:
    return ("a" <= ch <= "z") or ("A" <= ch <= "Z") or ch == "_"

def _is_ascii_alnum(ch: str) -> bool:
    return _is_ascii_alpha(ch) or ("0" <= ch <= "9")

def _scan_blood_string_chunk(text: str, start: int, mode: str, delim_stack: list, resumed: bool):
    n = len(text)
    i = start
    has_special = False
    while i < n:
        c = text[i]
        if c == "\\":
            if i + 1 >= n:
                raise ValueError("unterminated escape sequence in string literal")
            has_special = True
            i += 2
            continue
        if c == "$":
            has_special = True
            if i + 1 < n and text[i + 1] == "$":
                i += 2
                continue
            if i + 1 < n and text[i + 1] == "{":
                tok = None if resumed else ("STR", "", len(delim_stack))
                delim_stack.append(("interp", mode))
                return i + 2, tok
            i += 1
            continue
        if mode == "str" and c == '"':
            if not resumed and not has_special:
                tok = ("PLAIN_STR", text[start:i], len(delim_stack))
            elif not resumed:
                tok = ("STR", "", len(delim_stack))
            else:
                tok = None
            return i + 1, tok
        if mode == "block" and text.startswith('"""', i):
            tok = None if resumed else ("STR", "", len(delim_stack))
            return i + 3, tok
        i += 1
    raise ValueError(f"unterminated {mode} string literal")

def tokenize_blood(text: str):
    tokens = []
    delim_stack = []
    i = 0
    n = len(text)
    while i < n:
        c = text[i]
        if c.isspace():
            i += 1
            continue
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                i += 1
            continue
        if c == "/" and i + 1 < n and text[i + 1] == "*":
            raise ValueError("unexpected '/*' block comment token")
        if c == "r":
            j = i + 1
            while j < n and text[j] == "#":
                j += 1
            hashes = j - (i + 1)
            if j < n and text[j] == '"':
                delim = '"' + ("#" * hashes)
                close_idx = text.find(delim, j + 1)
                if close_idx == -1:
                    raise ValueError("unterminated raw string literal")
                tokens.append(("STR", "", len(delim_stack)))
                i = close_idx + len(delim)
                continue
            if hashes == 1 and j < n and _is_ascii_alpha(text[j]):
                k = j + 1
                while k < n and _is_ascii_alnum(text[k]):
                    k += 1
                tokens.append(("RIDENT", text[i:k], len(delim_stack)))
                i = k
                continue
        if c == "b" and i + 1 < n and text[i + 1] == '"':
            j = i + 2
            while j < n:
                if text[j] == "\\":
                    if j + 1 >= n:
                        raise ValueError("unterminated escape in byte string literal")
                    j += 2
                    continue
                if text[j] == '"':
                    break
                j += 1
            if j >= n or text[j] != '"':
                raise ValueError("unterminated byte string literal")
            tokens.append(("STR", "", len(delim_stack)))
            i = j + 1
            continue
        if text.startswith('"""', i) and i + 3 < n and text[i + 3] in ("\n", "\r"):
            i, tok = _scan_blood_string_chunk(text, i + 3, "block", delim_stack, False)
            if tok is not None:
                tokens.append(tok)
            continue
        if c == '"':
            i, tok = _scan_blood_string_chunk(text, i + 1, "str", delim_stack, False)
            if tok is not None:
                tokens.append(tok)
            continue
        if c == "'":
            j = i + 1
            if j >= n or text[j] in ("\n", "\r"):
                raise ValueError("unterminated char literal")
            if text[j] == "\\":
                if j + 1 >= n or text[j + 1] in ("\n", "\r"):
                    raise ValueError("unterminated escape in char literal")
                j += 2
                while j < n and text[j] not in ("'", "\n", "\r") and (j - i) <= 16:
                    j += 1
            else:
                j += 1
            if j >= n or text[j] != "'":
                raise ValueError("unterminated char literal")
            tokens.append(("CHAR", "", len(delim_stack)))
            i = j + 1
            continue
        if _is_ascii_alpha(c):
            j = i + 1
            while j < n and _is_ascii_alnum(text[j]):
                j += 1
            tokens.append(("IDENT", text[i:j], len(delim_stack)))
            i = j
            continue
        if "0" <= c <= "9":
            j = i + 1
            while j < n and _is_ascii_alnum(text[j]):
                j += 1
            tokens.append(("NUM", "", len(delim_stack)))
            i = j
            continue
        if c in "([{":
            tokens.append((c, c, len(delim_stack)))
            delim_stack.append(c)
            i += 1
            continue
        if c in ")]":
            expected = "(" if c == ")" else "["
            if not delim_stack or delim_stack[-1] != expected:
                raise ValueError(f"mismatched '{c}'")
            delim_stack.pop()
            tokens.append((c, c, len(delim_stack)))
            i += 1
            continue
        if c == "}":
            if not delim_stack:
                raise ValueError("mismatched '}'")
            top = delim_stack[-1]
            if isinstance(top, tuple) and top[0] == "interp":
                _, mode = delim_stack.pop()
                i, _ = _scan_blood_string_chunk(text, i + 1, mode, delim_stack, True)
                continue
            if top != "{":
                raise ValueError("mismatched '}'")
            delim_stack.pop()
            tokens.append((c, c, len(delim_stack)))
            i += 1
            continue
        tokens.append((c, c, len(delim_stack)))
        i += 1
    if delim_stack:
        raise ValueError("unclosed delimiter")
    return tokens

def scan_guest_plugin_sources(pkg_dir: str, root: str, pkg_path: str, require_exports: bool):
    errors = []
    found_exports = {}
    blood_files = 0
    if os.path.islink(pkg_dir):
        return [f"{pkg_path}: unverifiable symlinked guest plugin directory"]
    manifest_abs = os.path.join(pkg_dir, "package.blood")
    if os.path.islink(manifest_abs):
        errors.append(f"{pkg_path}: unverifiable symlinked guest plugin manifest")
    if not os.path.isdir(pkg_dir):
        return [f"{pkg_path}: unverifiable guest plugin directory (missing)"]
    for dirpath, dirnames, filenames in os.walk(pkg_dir, topdown=True, followlinks=False):
        keep_dirs = []
        for dn in sorted(dirnames):
            full_dir = os.path.join(dirpath, dn)
            rel_dir = os.path.relpath(full_dir, root).replace("\\", "/")
            if os.path.islink(full_dir):
                errors.append(f"{rel_dir}: unverifiable symlink inside guest plugin")
                continue
            if dn in (".git", ".blood"):
                continue
            keep_dirs.append(dn)
        dirnames[:] = keep_dirs
        for fn in sorted(filenames):
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, root).replace("\\", "/")
            rel_in_pkg = os.path.relpath(full, pkg_dir).replace("\\", "/")
            if os.path.islink(full):
                errors.append(f"{rel}: unverifiable symlink inside guest plugin")
                continue
            lower_fn = fn.lower()
            ext = os.path.splitext(lower_fn)[1]
            if ext in NATIVE_CODE_EXTS or ".so." in lower_fn:
                errors.append(f"{rel}: native code or binary file not allowed in guest plugin")
                continue
            if not fn.endswith(".blood") or rel_in_pkg == "package.blood":
                continue
            blood_files += 1
            try:
                with open(full, "r", encoding="utf-8", errors="strict") as fh:
                    src = fh.read()
                tokens = tokenize_blood(src)
            except (OSError, UnicodeDecodeError, ValueError) as exc:
                errors.append(f"{rel}: unverifiable guest Blood source ({exc})")
                continue
            nt = len(tokens)
            idx = 0
            while idx < nt:
                kind, val, tok_depth = tokens[idx]
                if kind == "@" and idx + 1 < nt and tokens[idx + 1][0] == "IDENT" and tokens[idx + 1][1] == "c_fn":
                    errors.append(f"{rel}: guest plugin must not declare @c_fn")
                    idx += 2
                    continue
                if kind == "IDENT" and val == "extern":
                    prev_tok = tokens[idx - 1] if idx > 0 else None
                    next_tok = tokens[idx + 1] if idx + 1 < nt else None
                    is_field = prev_tok is not None and prev_tok[0] == "."
                    if not is_field and next_tok is not None:
                        nk, nv, _ = next_tok
                        if (nk == "IDENT" and nv in ("fn", "service", "type", "static", "const")) or nk in ("STR", "PLAIN_STR", "{"):
                            errors.append(f"{rel}: guest plugin must not declare native extern item")
                    idx += 1
                    continue
                if kind == "@" and idx + 1 < nt and tokens[idx + 1][0] == "IDENT" and tokens[idx + 1][1] == "export":
                    if not require_exports:
                        errors.append(f"{rel}: guest plugin without approved export-only ffi must not declare @export")
                        idx += 2
                        continue
                    if tok_depth != 0:
                        errors.append(f"{rel}: @export must be at top level")
                        idx += 2
                        continue
                    if idx + 2 >= nt or tokens[idx + 2][0] != "(":
                        errors.append(f"{rel}: invalid or unverifiable @export attribute (expected '(')")
                        idx += 2
                        continue
                    arg_idx = idx + 3
                    if arg_idx >= nt or tokens[arg_idx][0] != "PLAIN_STR":
                        errors.append(f"{rel}: invalid or unverifiable @export argument (expected plain string literal)")
                        idx += 3
                        continue
                    sym = tokens[arg_idx][1]
                    close_idx = arg_idx + 1
                    if close_idx < nt and tokens[close_idx][0] == ",":
                        close_idx += 1
                    if close_idx >= nt or tokens[close_idx][0] != ")":
                        errors.append(f"{rel}: invalid or unverifiable @export attribute (expected single string argument)")
                        idx = arg_idx + 1
                        continue
                    if sym not in APPROVED_PLUGIN_EXPORT_SYMBOL_SET:
                        errors.append(f"{rel}: unapproved @export symbol '{sym}'")
                        idx = close_idx + 1
                        continue
                    if sym in found_exports:
                        errors.append(f"{rel}: duplicate @export symbol '{sym}' (already in {found_exports[sym]})")
                        idx = close_idx + 1
                        continue
                    pos = close_idx + 1
                    attach_ok = True
                    while pos < nt and tokens[pos][0] == "@":
                        if pos + 1 >= nt or tokens[pos + 1][0] != "IDENT":
                            errors.append(f'{rel}: unverifiable attribute following @export("{sym}")')
                            attach_ok = False
                            break
                        attr_name = tokens[pos + 1][1]
                        if attr_name in ("export", "c_fn"):
                            errors.append(f'{rel}: conflicting @{attr_name} attribute after @export("{sym}")')
                            attach_ok = False
                            break
                        pos += 2
                        if pos < nt and tokens[pos][0] == "(":
                            p_depth = 1
                            pos += 1
                            while pos < nt and p_depth > 0:
                                if tokens[pos][0] == "(":
                                    p_depth += 1
                                elif tokens[pos][0] == ")":
                                    p_depth -= 1
                                pos += 1
                            if p_depth != 0:
                                errors.append(f'{rel}: unclosed attribute after @export("{sym}")')
                                attach_ok = False
                                break
                    if attach_ok:
                        if pos < nt and tokens[pos][0] == "IDENT" and tokens[pos][1] in ("pub", "priv"):
                            pos += 1
                        if (
                            pos + 2 < nt
                            and tokens[pos][0] == "IDENT"
                            and tokens[pos][1] == "fn"
                            and tokens[pos + 1][0] in ("IDENT", "RIDENT")
                            and tokens[pos + 2][0] == "("
                        ):
                            found_exports[sym] = rel
                        else:
                            errors.append(f'{rel}: @export("{sym}") must attach to a Blood fn declaration')
                    idx = close_idx + 1
                    continue
                idx += 1
    if require_exports:
        if blood_files == 0:
            errors.append(f"{pkg_path}: unverifiable export-only guest ABI (no .blood source files found)")
        for sym in APPROVED_PLUGIN_EXPORT_SYMBOLS:
            if sym not in found_exports:
                errors.append(f'{pkg_path}: declared guest export \'{sym}\' missing matching @export("{sym}") fn')
    return errors

ffi_errors = []
ffi_owner_count = 0
ffi_forwarder_count = 0
plugin_export_count = 0
ffi_edge_count = 0

for pkg_name, info in sorted(manifests.items()):
    if is_forbidden_sibling(pkg_name):
        ffi_errors.append(f"{info['path']}: retired sibling proxy package '{pkg_name}' is not allowed")

    all_deps = info["deps"] + info["test_deps"]
    for dep in all_deps:
        if is_forbidden_sibling(dep["name"]):
            ffi_errors.append(f"{info['path']}: forbidden sibling proxy dependency '{dep['name']}'")

    if info["group"] == "plugins":
        plugin_export_ok = False
        if info["has_ffi"]:
            ffi = info["ffi"]
            if is_approved_plugin_export_abi(ffi):
                if not info["has_caps"] or info["caps_raw"] != "":
                    ffi_errors.append(f"{info['path']}: export-only guest ABI requires caps: []")
                else:
                    plugin_export_ok = True
                    plugin_export_count += 1
            else:
                ffi_errors.append(
                    f'{info["path"]}: plugins/* may only declare exact export-only ffi: Ffi {{ symbols: ["xb_plugin_abi_version", "xb_plugin_on_event"] }}'
                )
        for dep in all_deps:
            if dep["allow_ffi"]:
                ffi_errors.append(f"{info['path']}: plugins/* must not declare allow_ffi: true ({dep['name']})")
        pkg_dir = os.path.dirname(os.path.join(root, info["path"]))
        ffi_errors.extend(scan_guest_plugin_sources(pkg_dir, root, info["path"], require_exports=plugin_export_ok))

    if pkg_name == "xb_ossl" and all_deps:
        dep_names = ", ".join(d["name"] for d in all_deps)
        ffi_errors.append(f"{info['path']}: xb_ossl must remain a leaf package (found deps: {dep_names})")

    if pkg_name == "xb_via":
        if not info["has_caps"] or info["caps_raw"] != "":
            ffi_errors.append(f"{info['path']}: xb_via must declare caps: []")
        if info["has_ffi"]:
            ffi_errors.append(f"{info['path']}: xb_via must not declare ffi:")
        for dep in all_deps:
            if dep["allow_ffi"]:
                ffi_errors.append(f"{info['path']}: xb_via must not declare allow_ffi: true ({dep['name']})")

    if info["group"] != "plugins":
        if info["has_ffi"]:
            ffi = info["ffi"]
            if ffi["unknown_fields"]:
                unk = ", ".join(ffi["unknown_fields"])
                ffi_errors.append(f"{info['path']}: unapproved ffi fields: {unk}")
            if ffi["has_own_surface"]:
                ffi_owner_count += 1
                if pkg_name not in ALLOWED_FFI_OWNERS:
                    ffi_errors.append(f"{info['path']}: unapproved native FFI owner '{pkg_name}'")
            else:
                ffi_forwarder_count += 1
                if pkg_name not in ALLOWED_FFI_OWNERS and pkg_name not in ALLOWED_FFI_FORWARDERS:
                    ffi_errors.append(f"{info['path']}: unapproved FFI forwarding block on '{pkg_name}'")

            pkg_dir = os.path.dirname(os.path.join(root, info["path"]))
            real_pkg = os.path.realpath(pkg_dir)
            for src in ffi["c_sources"]:
                norm_src = src.replace("\\", "/")
                if not src or os.path.isabs(src) or os.path.isabs(norm_src) or ".." in norm_src.split("/"):
                    ffi_errors.append(f"{info['path']}: unsafe ffi c_source path '{src}'")
                else:
                    full_src = os.path.join(pkg_dir, norm_src)
                    if os.path.islink(full_src):
                        ffi_errors.append(f"{info['path']}: unsafe ffi c_source symlink '{src}'")
                    elif not os.path.isfile(full_src):
                        ffi_errors.append(f"{info['path']}: missing ffi c_source '{src}'")
                    else:
                        real_src = os.path.realpath(full_src)
                        if os.path.commonpath([real_pkg, real_src]) != real_pkg:
                            ffi_errors.append(f"{info['path']}: unsafe ffi c_source path escaping package '{src}'")

            spec_name = AWSLC_MANIFEST_TO_PKG.get(info["path"])
            if spec_name is None and pkg_name in AWSLC_PACKAGE_SPECS:
                spec_name = pkg_name

            if spec_name is not None:
                spec = AWSLC_PACKAGE_SPECS[spec_name]
                if info["path"] != spec["manifest"]:
                    ffi_errors.append(f"{info['path']}: AWS-LC package '{spec_name}' must live at {spec['manifest']}")
                if pkg_name != spec_name:
                    ffi_errors.append(f"{info['path']}: must declare name '{spec_name}' (got '{pkg_name}')")
                if not ffi["symbols"] or not all(sym.startswith("xb_") for sym in ffi["symbols"]):
                    ffi_errors.append(f"{info['path']}: {spec_name} ffi.symbols must be non-empty and start with 'xb_'")
                ffi_errors.extend(
                    validate_awslc_archives(
                        f"{info['path']}: {spec_name}",
                        ffi["has_archives"],
                        ffi["archives"],
                    )
                )
                expected_targets = set(spec["libs"])
                missing_targets = sorted(expected_targets - set(ffi["platform_links"]))
                if missing_targets:
                    ffi_errors.append(
                        f"{info['path']}: {spec_name} missing required Link target(s): {missing_targets}"
                    )
                shim_prefix = spec["shim_prefix"]
                for plat, link_info in sorted(ffi["platform_links"].items()):
                    field = f"{info['path']}: {spec_name} ffi.{plat}"
                    expected = spec["libs"].get(plat)
                    if expected is None:
                        ffi_errors.append(
                            f"{field}: unsupported Link target (allowed: {sorted(expected_targets)})"
                        )
                        continue
                    plat_libs = link_info.get("libs", [])
                    ffi_errors.extend(
                        validate_link_libs(field, plat_libs, expected, spec["ssl_before_crypto"])
                    )
                    plat_srcs = link_info.get("c_sources", [])
                    if not plat_srcs:
                        ffi_errors.append(f"{field}.c_sources must be non-empty")
                    elif shim_prefix and not all(s.replace("\\", "/").startswith(shim_prefix) for s in plat_srcs):
                        ffi_errors.append(f"{field}.c_sources must be non-empty and under {shim_prefix}")
            else:
                if ffi["has_archives"]:
                    ffi_errors.append(f"{info['path']}: unapproved Ffi.archives declaration on '{pkg_name}'")
                for plat, plat_libs in sorted(ffi["platform_libs"].items()):
                    sys_hits = sorted({lib for lib in plat_libs if is_system_openssl_lib(lib)})
                    if sys_hits:
                        ffi_errors.append(
                            f"{info['path']}: ffi.{plat}.libs must not link system OpenSSL libs: {sys_hits}"
                        )
        elif pkg_name in AWSLC_PACKAGE_SPECS or info["path"] in AWSLC_MANIFEST_TO_PKG:
            spec_name = AWSLC_MANIFEST_TO_PKG.get(info["path"], pkg_name)
            ffi_errors.append(f"{info['path']}: {spec_name} must declare its AWS-LC Ffi block")
    elif pkg_name in AWSLC_PACKAGE_SPECS:
        ffi_errors.append(f"{info['path']}: {pkg_name} must not live under plugins/")

    for dep in all_deps:
        if not dep["allow_ffi"]:
            continue
        ffi_edge_count += 1
        target = dep["name"]
        if (pkg_name, target) not in ALLOWED_FFI_EDGES:
            ffi_errors.append(f"{info['path']}: unapproved allow_ffi edge {pkg_name} -> {target}")
        if target in manifests:
            tgt = manifests[target]
            if tgt["group"] == "plugins":
                ffi_errors.append(f"{info['path']}: allow_ffi target '{target}' is a guest plugin (not a native FFI owner)")
            elif target not in ALLOWED_FFI_OWNERS and not tgt["has_ffi"]:
                ffi_errors.append(f"{info['path']}: allow_ffi target '{target}' does not declare ffi:")

ffi_ok = len(ffi_errors) == 0 and len(parse_errors) == 0

# ---------------------------------------------------------------------------
# Summary output for Gates (a), (b), (c), (e)
# ---------------------------------------------------------------------------

def badge(ok: bool, skipped: bool = False) -> str:
    if skipped:
        return "SKIP"
    return "PASS" if ok else "FAIL"

print("=== XBeichen Architecture Gate (tools/check-arch.sh) ===")
print(f"  [a] Tier DAG        : {badge(dag_ok)}  (packages={len(manifests)}, spikes_parsed={len(spikes)}, edges={edge_count}, same_tier={len(same_tier_edges)}, cycles={len(cycles)}, upward={len(upward_deps)}, unassigned={len(unassigned)})")
print(f"  [b] Plugin caps: [] : {badge(caps_ok)}  (plugins={plugin_count}, violations={len(plugin_errors)})")
if skip_loc:
    print("  [c] Monolith LOC    : SKIP  (--skip-loc)")
else:
    print(f"  [c] Monolith LOC    : {badge(loc_ok)}  (files={loc_files_checked}, max={MAX_LOC}, violations={len(loc_errors)}, grandfathered_ok={loc_legacy_within})")
print(f"  [e] FFI contracts   : {badge(ffi_ok)}  (owners={ffi_owner_count}, forwarders={ffi_forwarder_count}, plugin_exports={plugin_export_count}, allow_ffi_edges={ffi_edge_count}, violations={len(ffi_errors)})")

for label, errs in [
    ("DAG", tier_errors),
    ("CAPS", plugin_errors),
    ("LOC", loc_errors),
    ("FFI", ffi_errors),
]:
    if errs:
        print(f"--- {label} violations ({len(errs)}) ---")
        for e in errs:
            print(f"  - {e}")

sys.exit(0 if (dag_ok and caps_ok and loc_ok and ffi_ok) else 1)
PY
PY_RC=$?
set -e

# ---------------------------------------------------------------------------
# Gate (d): Blood lint check on core server/net and Java-only proxy packages
# ---------------------------------------------------------------------------
LINT_RC=0
if [ "$SKIP_LINT" -eq 1 ]; then
    echo "  [d] Blood lint      : SKIP  (--skip-lint)"
else
    if ! command -v blood >/dev/null 2>&1; then
        echo "  [d] Blood lint      : FAIL  (blood CLI not found on PATH)"
        LINT_RC=1
    else
        if [ -z "${BLOOD_DB:-}" ]; then
            TMP_LINT_DB="$(mktemp -d /tmp/xb_arch_lint_db_XXXXXX)"
            export BLOOD_DB="$TMP_LINT_DB"
        fi
        LINT_TARGETS=()
        for t in pkg/xb_server pkg/xb_net pkg/xb_ossl pkg/xb_proxy_addons pkg/xb_via pkg/xb_proxy_core apps/xbeichen_proxy; do
            if [ -d "$ROOT/$t" ]; then
                LINT_TARGETS+=("$t")
            fi
        done
        if [ "${#LINT_TARGETS[@]}" -eq 0 ]; then
            echo "  [d] Blood lint      : SKIP  (no target dirs under $ROOT)"
        else
            LINT_OUT="$(mktemp /tmp/xb_arch_lint_out_XXXXXX.json)"
            LINT_ERR="$(mktemp /tmp/xb_arch_lint_err_XXXXXX.log)"
            set +e
            (cd "$ROOT" && blood lint --format json "${LINT_TARGETS[@]}" >"$LINT_OUT" 2>"$LINT_ERR")
            CMD_RC=$?
            set -e
            set +e
            python3 - "$LINT_OUT" "$LINT_ERR" "$CMD_RC" "$STRICT_ADVICE" <<'PY'
import json, re, sys

out_path, err_path, cmd_rc_s, strict_s = sys.argv[1:5]
cmd_rc = int(cmd_rc_s)
strict_advice = strict_s == "1"

raw_out = open(out_path, "r", encoding="utf-8", errors="replace").read().strip()
raw_err = open(err_path, "r", encoding="utf-8", errors="replace").read().strip()

MAX_DETAILS = 30
ERROR_SEVS = {"error", "err", "fatal", "deny", "bug", "failure"}
WARNING_SEVS = {"warning", "warn"}
ADVICE_SEVS = {"advice", "hint", "info", "note"}
WARN_PREFIX_RE = re.compile(r"^(?:\[warn(?:ing)?\]|(?:\[[^\]]+\]\s*)?warn(?:ing)?(?:\s*[:\[]|\s*$))")

warnings = 0
errors = 0
advice = 0
ok_flag = None
details = []
seen_details = set()
total_detail_count = 0

def clip(text: str, limit: int = 300) -> str:
    return text if len(text) <= limit else text[: limit - 3] + "..."

def add_detail(line: str):
    global total_detail_count
    if line in seen_details:
        return
    seen_details.add(line)
    total_detail_count += 1
    if len(details) < MAX_DETAILS:
        details.append(line)

def parse_count(data: dict, key: str):
    if key not in data or data[key] is None:
        return 0, None
    val = data[key]
    if isinstance(val, int) and not isinstance(val, bool) and val >= 0:
        return val, None
    if isinstance(val, str):
        s = val.strip()
        if re.fullmatch(r"[0-9]+", s):
            return int(s), None
    return 0, f"[error] invalid {key!r} count in blood lint JSON: {clip(repr(val), 120)}"

def as_item_list(data: dict, key: str):
    if key not in data or data[key] is None:
        return [], None
    val = data[key]
    if isinstance(val, list):
        return val, None
    if isinstance(val, (str, dict)):
        return [val], None
    return [], f"[error] invalid {key!r} payload in blood lint JSON: {type(val).__name__}"

def normalize_sev_token(val):
    if isinstance(val, dict) and len(val) == 1:
        val = next(iter(val.keys()))
    if not isinstance(val, str):
        return None
    return val.strip().lower()

def classify_text_severity(text: str) -> str:
    first = ""
    for line in text.splitlines():
        s = line.strip()
        if s:
            first = s.lower()
            break
    if WARN_PREFIX_RE.match(first):
        return "warning"
    return "error"

def format_text_diag(text: str) -> str:
    lines = [ln.strip() for ln in text.splitlines() if ln.strip()]
    if not lines:
        return "<empty diagnostic>"
    summary = lines[0]
    if len(lines) > 1 and (len(summary) <= 12 or summary.endswith(":")):
        summary = f"{summary} {lines[1]}"
    return clip(summary)

def classify_dict_severity(item: dict, default_sev: str) -> str:
    raw = item.get("severity")
    if raw is None:
        raw = item.get("level")
    if raw is None:
        kind_tok = normalize_sev_token(item.get("kind"))
        if kind_tok in ERROR_SEVS or kind_tok in WARNING_SEVS or kind_tok in ADVICE_SEVS:
            raw = kind_tok
    if raw is None:
        return default_sev
    tok = normalize_sev_token(raw)
    if tok in ERROR_SEVS:
        return "error"
    if tok in WARNING_SEVS:
        return "warning"
    if tok in ADVICE_SEVS:
        return "advice"
    return "error"

def format_location(item: dict) -> str:
    sym = item.get("def_name") or item.get("symbol")
    file_loc = item.get("file") or item.get("path")
    line = item.get("line")
    col = item.get("col")
    if not file_loc:
        for span_key in ("span", "location"):
            sp = item.get(span_key)
            if isinstance(sp, dict):
                file_loc = sp.get("file") or sp.get("path")
                if line is None:
                    line = sp.get("line")
                if col is None:
                    col = sp.get("col")
                if file_loc:
                    break
            elif isinstance(sp, str) and sp.strip():
                file_loc = sp.strip()
                break
    if file_loc is not None and file_loc != "":
        fl = str(file_loc)
        if isinstance(line, int) and not isinstance(line, bool) and line > 0:
            if not re.search(r":\d+(?::\d+)?$", fl):
                fl = f"{fl}:{line}"
                if isinstance(col, int) and not isinstance(col, bool) and col > 0:
                    fl = f"{fl}:{col}"
        if sym is not None and sym != "":
            return f"{sym} ({fl})"
        return fl
    if sym is not None and sym != "":
        return str(sym)
    return "?"

def format_dict_diag(item: dict, sev: str) -> str:
    who = format_location(item)
    raw_rule = item.get("rule") or item.get("code") or item.get("id") or ""
    if isinstance(raw_rule, str):
        rule = raw_rule.strip()
    elif raw_rule:
        rule = str(raw_rule)
    else:
        rule = ""
    tag = f" ({rule})" if rule else ""
    msg = ""
    for mk in ("message", "msg", "text", "summary"):
        mv = item.get(mk)
        if mv is not None and mv != "":
            raw_msg = mv if isinstance(mv, str) else json.dumps(mv, sort_keys=True)
            collapsed = " ".join(ln.strip() for ln in raw_msg.splitlines() if ln.strip())
            if collapsed:
                msg = collapsed
                break
    if not msg and who == "?" and not tag:
        msg = json.dumps(item, sort_keys=True)
    msg = clip(msg)
    if msg:
        return f"[{sev}] {who}{tag}: {msg}"
    return f"[{sev}] {who}{tag}"

def format_meta(data: dict) -> str:
    meta = []
    for k in ("route", "verb", "flag"):
        v = data.get(k)
        if v is not None and v != "":
            meta.append(f"{k}={v}")
    return f" ({', '.join(meta)})" if meta else ""

def process_items(items, default_sev: str):
    e_cnt = 0
    w_cnt = 0
    a_cnt = 0
    for item in items:
        if isinstance(item, str):
            sev = classify_text_severity(item)
            line = f"[{sev}] {format_text_diag(item)}"
        elif isinstance(item, dict):
            sev = classify_dict_severity(item, default_sev)
            line = format_dict_diag(item, sev)
        else:
            sev = "error"
            line = f"[error] unexpected diagnostic entry ({type(item).__name__}): {clip(repr(item), 200)}"
        if sev == "error":
            e_cnt += 1
            add_detail(line)
        elif sev == "warning":
            w_cnt += 1
            add_detail(line)
        else:
            a_cnt += 1
            if strict_advice:
                add_detail(line)
    return e_cnt, w_cnt, a_cnt

if raw_out:
    try:
        data = json.loads(raw_out)
    except json.JSONDecodeError:
        errors += 1
        add_detail(f"non-JSON blood lint stdout: {clip(raw_out)}")
    else:
        if isinstance(data, dict):
            meta_errors = 0
            if "ok" in data:
                raw_ok = data["ok"]
                if isinstance(raw_ok, bool):
                    ok_flag = raw_ok
                else:
                    ok_flag = False
                    meta_errors += 1
                    add_detail(f"[error] invalid 'ok' field in blood lint JSON: {clip(repr(raw_ok), 120)}")

            rep_errors, err_msg = parse_count(data, "errors")
            if err_msg:
                meta_errors += 1
                add_detail(err_msg)
            rep_warnings, err_msg = parse_count(data, "warnings")
            if err_msg:
                meta_errors += 1
                add_detail(err_msg)
            rep_advice, err_msg = parse_count(data, "advice")
            if err_msg:
                meta_errors += 1
                add_detail(err_msg)

            diags, err_msg = as_item_list(data, "diagnostics")
            if err_msg:
                meta_errors += 1
                add_detail(err_msg)
            findings, err_msg = as_item_list(data, "findings")
            if err_msg:
                meta_errors += 1
                add_detail(err_msg)

            raw_err_code = data.get("error")
            has_err_field = raw_err_code is not None and raw_err_code not in (False, "", 0)
            if has_err_field:
                msg_val = data.get("message")
                if msg_val is None:
                    msg_text = ""
                elif isinstance(msg_val, str):
                    msg_text = " ".join(ln.strip() for ln in msg_val.splitlines() if ln.strip())
                else:
                    msg_text = json.dumps(msg_val, sort_keys=True)
                code_str = raw_err_code if isinstance(raw_err_code, str) else json.dumps(raw_err_code, sort_keys=True)
                meta_str = format_meta(data)
                if msg_text:
                    add_detail(f"[error] {code_str}{meta_str}: {clip(msg_text)}")
                else:
                    add_detail(f"[error] {code_str}{meta_str}")
                meta_errors += 1
            elif ok_flag is False:
                msg_val = data.get("message")
                if isinstance(msg_val, str) and msg_val.strip():
                    msg_text = " ".join(ln.strip() for ln in msg_val.splitlines() if ln.strip())
                    add_detail(f"[error] blood lint failed{format_meta(data)}: {clip(msg_text)}")

            diag_e, diag_w, diag_a = process_items(diags, "error")
            find_e, find_w, find_a = process_items(findings, "warning")

            errors = meta_errors + max(rep_errors, diag_e, find_e)
            warnings = max(rep_warnings, diag_w, find_w)
            advice = max(rep_advice, diag_a, find_a)

            if ok_flag is False and errors == 0 and warnings == 0 and not (strict_advice and advice > 0):
                errors = 1
                if not details:
                    add_detail("[error] blood lint reported ok=false")
        elif isinstance(data, list):
            diag_e, diag_w, diag_a = process_items(data, "error")
            errors = diag_e
            warnings = diag_w
            advice = diag_a
            if errors == 0 and warnings == 0 and not (strict_advice and advice > 0):
                errors = 1
                add_detail("[error] unexpected JSON array from blood lint")
        else:
            errors = 1
            add_detail(f"[error] unexpected JSON blood lint stdout ({type(data).__name__}): {clip(raw_out)}")
elif cmd_rc != 0:
    errors += 1

ok = (cmd_rc == 0) and (ok_flag is not False) and (warnings == 0) and (errors == 0) and (not strict_advice or advice == 0)
if not ok and not details and raw_out:
    add_detail(f"[error] blood lint exited with rc={cmd_rc}: {clip(raw_out)}")
status = "PASS" if ok else "FAIL"
print(f"  [d] Blood lint      : {status}  (rc={cmd_rc}, errors={errors}, warnings={warnings}, advice={advice})")
if not ok:
    if raw_err:
        print(f"--- LINT stderr ---\n{raw_err[:1200]}")
    if details:
        if total_detail_count > len(details):
            print(f"--- LINT findings (showing {len(details)} of {total_detail_count}) ---")
        else:
            print(f"--- LINT findings (showing {len(details)}) ---")
        for line in details:
            print(f"  - {line}")
sys.exit(0 if ok else 1)
PY
            LINT_RC=$?
            set -e
            rm -f "$LINT_OUT" "$LINT_ERR"
        fi
    fi
fi

if [ "$PY_RC" -eq 0 ] && [ "$LINT_RC" -eq 0 ]; then
    echo "OVERALL: PASS"
    exit 0
else
    echo "OVERALL: FAIL"
    exit 1
fi
