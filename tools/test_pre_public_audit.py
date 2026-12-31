"""Run with python3 tools/test_pre_public_audit.py."""
import tempfile
import unittest
from pathlib import Path

import pre_public_audit as audit


OSSL_SOURCE = 'c_sources: ["c_shim/leaf.c"]'
HTTP_TLS_SOURCE = 'c_sources: ["c_shim/http_tls.c"]'
PLUGINS_SOURCE = 'c_sources: ["dl_host.c", "voice_control.c"]'

TLS_LINUX = 'libs: ["anomaly_awslc_ssl", "anomaly_awslc_crypto", "dl", "pthread"]'
TLS_WINDOWS = 'libs: ["anomaly_awslc_ssl", "anomaly_awslc_crypto", "ws2_32", "crypt32", "advapi32", "bcrypt", "user32"]'
PLUGINS_LINUX = 'libs: ["dl", "pthread", "anomaly_awslc_crypto"]'
PLUGINS_WINDOWS = 'libs: ["ws2_32", "kernel32", "anomaly_awslc_crypto", "advapi32", "bcrypt", "user32"]'

SYSTEM_LINUX = 'libs: ["ssl", "crypto"]'
SYSTEM_WINDOWS = 'libs: ["libssl", "libcrypto", "ws2_32", "crypt32"]'

ARCHIVES = (
    'archives: [\n'
    + ',\n'.join(
        f'  Archive {{\n    target: "{target}"\n    url: "{url}"\n    sha256: "{sha}"\n  }}'
        for target, url, sha in audit.APPROVED_AWSLC_ARCHIVES
    )
    + ',\n]\n'
)


def link(target, libs, sources=OSSL_SOURCE):
    return f'{target}: Link {{ {sources} {libs} }}\n'


def all_required_manifests():
    return list(dict.fromkeys(audit.PROXY_REQUIRED_MANIFESTS + audit.AWSLC_REQUIRED_MANIFESTS))


def awslc_manifest(name, linux_libs, windows_libs, sources, symbols='"xb_*"', archives=ARCHIVES, deps='', extra=''):
    return (
        f'Package {{ name: "{name}" {deps} ffi: Ffi {{ '
        f'symbols: [{symbols}] {archives} {extra} '
        f'{link("linux", linux_libs, sources)} {link("windows", windows_libs, sources)} '
        f'}} }}'
    )


class ProxyAuditTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for rel in all_required_manifests():
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            fields = 'caps: []' if path.parent.name == 'xb_via' else 'ffi: Ffi {}'
            path.write_text(f'Package {{ name: "{path.parent.name}" {fields} }}')
        self.leaf = self.root / 'pkg/xb_ossl/package.blood'
        (self.leaf.parent / 'c_shim').mkdir()
        (self.leaf.parent / 'c_shim/leaf.c').touch()
        self.http_tls = self.root / 'pkg/xb_http_tls/package.blood'
        (self.http_tls.parent / 'c_shim').mkdir()
        (self.http_tls.parent / 'c_shim/http_tls.c').touch()
        self.plugins = self.root / 'pkg/xb_plugins/package.blood'
        (self.plugins.parent / 'dl_host.c').touch()
        (self.plugins.parent / 'voice_control.c').touch()
        self.write_valid_awslc()

    def write_valid_awslc(self):
        self.leaf.write_text(awslc_manifest('xb_ossl', TLS_LINUX, TLS_WINDOWS, OSSL_SOURCE))
        self.http_tls.write_text(awslc_manifest('xb_http_tls', TLS_LINUX, TLS_WINDOWS, HTTP_TLS_SOURCE))
        self.plugins.write_text(awslc_manifest('xb_plugins', PLUGINS_LINUX, PLUGINS_WINDOWS, PLUGINS_SOURCE, symbols='"xb_hot_open"'))

    def run_audit(self, files=None):
        target_files = all_required_manifests() if files is None else files
        return audit.check_proxy_integration(str(self.root), target_files)

    def assert_fails(self, error):
        result = self.run_audit()
        self.assertFalse(result.passed, result.details)
        self.assertIn(error, '\n'.join(result.details))

    def check_leaf(self, links, error=None, symbols='"xb_*"', deps='', archives=ARCHIVES, extra=''):
        self.write_valid_awslc()
        self.leaf.write_text(
            f'Package {{ name: "xb_ossl" {deps} ffi: Ffi {{ symbols: [{symbols}] {archives} {extra} {links} }} }}'
        )
        result = self.run_audit()
        self.assertEqual(result.passed, error is None, result.details)
        if error:
            self.assertIn(error, '\n'.join(result.details))

    def test_supported_profiles(self):
        result = self.run_audit()
        self.assertTrue(result.passed, result.details)

    def test_missing_required_awslc_manifest_fails(self):
        for missing in ('pkg/xb_http_tls/package.blood', 'pkg/xb_plugins/package.blood'):
            with self.subTest(missing=missing):
                files = [f for f in all_required_manifests() if f != missing]
                result = self.run_audit(files)
                self.assertFalse(result.passed, result.details)
                self.assertIn(missing, '\n'.join(result.details))

    def test_each_target_must_supply_its_own_exact_awslc_libraries(self):
        for target, libs, other, foreign, sys_libs in [
            ('linux', TLS_LINUX, 'windows', TLS_WINDOWS, SYSTEM_LINUX),
            ('windows', TLS_WINDOWS, 'linux', TLS_LINUX, SYSTEM_WINDOWS),
        ]:
            for bad, expected_err in [
                ('', f'ffi.{target}.libs'),
                ('libs: []', f'ffi.{target}.libs'),
                (foreign, f'ffi.{target}.libs'),
                (sys_libs, 'system OpenSSL'),
                (libs.rsplit(',', 1)[0] + ']', f'ffi.{target}.libs'),
                (libs[:-1] + ', "extra"]', f'ffi.{target}.libs'),
                (libs[:-1] + ', "anomaly_awslc_crypto"]', 'duplicate'),
                (libs[:-1] + ', ' + foreign.split('[', 1)[1], f'ffi.{target}.libs'),
            ]:
                with self.subTest(target=target, bad=bad):
                    self.check_leaf(link(other, foreign) + link(target, bad), expected_err)
        self.check_leaf('', 'missing required Link target')
        self.check_leaf(link('linux', TLS_LINUX), 'windows')
        self.check_leaf(link('windows', TLS_WINDOWS), 'linux')
        self.check_leaf(link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS) + link('macos', SYSTEM_LINUX), 'unsupported Link target')
        self.check_leaf(link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS) + link('unknown', TLS_LINUX), 'unapproved ffi fields')
        self.check_leaf(link('linux', '') + link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS), 'duplicate ffi.linux')
        self.check_leaf(link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS), 'unapproved ffi fields', extra='common: Link {}')
        self.check_leaf(link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS), 'unapproved ffi fields', extra='ld_flags: ["-lssl"]')

    def test_ssl_must_precede_crypto_for_tls_packages(self):
        rev_linux = 'libs: ["anomaly_awslc_crypto", "anomaly_awslc_ssl", "dl", "pthread"]'
        self.check_leaf(link('linux', rev_linux) + link('windows', TLS_WINDOWS), 'before')
        self.write_valid_awslc()
        self.http_tls.write_text(awslc_manifest('xb_http_tls', rev_linux, TLS_WINDOWS, HTTP_TLS_SOURCE))
        self.assert_fails('before')

    def test_xb_http_tls_and_xb_plugins_exact_libs(self):
        self.write_valid_awslc()
        self.http_tls.write_text(awslc_manifest('xb_http_tls', SYSTEM_LINUX, TLS_WINDOWS, HTTP_TLS_SOURCE))
        self.assert_fails('system OpenSSL')

        self.write_valid_awslc()
        self.http_tls.write_text(awslc_manifest('xb_http_tls', 'libs: ["anomaly_awslc_ssl", "anomaly_awslc_crypto", "pthread"]', TLS_WINDOWS, HTTP_TLS_SOURCE))
        self.assert_fails('missing=[\'dl\']')

        self.write_valid_awslc()
        self.plugins.write_text(awslc_manifest('xb_plugins', 'libs: ["dl", "pthread", "crypto"]', PLUGINS_WINDOWS, PLUGINS_SOURCE, symbols='"xb_hot_open"'))
        self.assert_fails('system OpenSSL')

        self.write_valid_awslc()
        self.plugins.write_text(awslc_manifest('xb_plugins', PLUGINS_LINUX, 'libs: ["ws2_32", "kernel32", "libcrypto"]', PLUGINS_SOURCE, symbols='"xb_hot_open"'))
        self.assert_fails('system OpenSSL')

        self.write_valid_awslc()
        self.plugins.write_text(awslc_manifest('xb_plugins', PLUGINS_LINUX, 'libs: ["ws2_32", "kernel32", "anomaly_awslc_crypto", "advapi32", "bcrypt"]', PLUGINS_SOURCE, symbols='"xb_hot_open"'))
        self.assert_fails("missing=['user32']")

        self.write_valid_awslc()
        self.plugins.write_text(awslc_manifest('xb_plugins', 'libs: ["dl", "pthread", "anomaly_awslc_crypto", "anomaly_awslc_ssl"]', PLUGINS_WINDOWS, PLUGINS_SOURCE, symbols='"xb_hot_open"'))
        self.assert_fails("extra=['anomaly_awslc_ssl']")

    def test_archives_must_match_exact_targets_order_urls_and_hashes(self):
        t0, u0, s0 = audit.APPROVED_AWSLC_ARCHIVES[0]
        t1, u1, s1 = audit.APPROVED_AWSLC_ARCHIVES[1]
        t2, u2, s2 = audit.APPROVED_AWSLC_ARCHIVES[2]
        reordered = (
            'archives: [\n'
            f'  Archive {{ target: "{t1}" url: "{u1}" sha256: "{s1}" }},\n'
            f'  Archive {{ target: "{t0}" url: "{u0}" sha256: "{s0}" }},\n'
            f'  Archive {{ target: "{t2}" url: "{u2}" sha256: "{s2}" }},\n'
            ']\n'
        )
        missing_one = (
            'archives: [\n'
            f'  Archive {{ target: "{t0}" url: "{u0}" sha256: "{s0}" }},\n'
            f'  Archive {{ target: "{t1}" url: "{u1}" sha256: "{s1}" }},\n'
            ']\n'
        )
        dup_one = (
            'archives: [\n'
            f'  Archive {{ target: "{t0}" url: "{u0}" sha256: "{s0}" }},\n'
            f'  Archive {{ target: "{t0}" url: "{u0}" sha256: "{s0}" }},\n'
            f'  Archive {{ target: "{t1}" url: "{u1}" sha256: "{s1}" }},\n'
            f'  Archive {{ target: "{t2}" url: "{u2}" sha256: "{s2}" }},\n'
            ']\n'
        )
        extra_macos = (
            ARCHIVES.rstrip()[:-1]
            + '  Archive { target: "macos-arm64" url: "https://anoma.ly/release/awslc/files/b9ff7f1cbf1bcceb60e4c78c48d214957379593a1989ffe4d21de87d210dc942/awslc-5.19.0-1-macos-arm64.tar.gz" sha256: "b9ff7f1cbf1bcceb60e4c78c48d214957379593a1989ffe4d21de87d210dc942" },\n]\n'
        )
        bad_url = ARCHIVES.replace('https://anoma.ly/', 'https://evil.example/')
        http_url = ARCHIVES.replace('https://', 'http://')
        bad_sha = ARCHIVES.replace(s0, '0' * 64)
        upper_sha = ARCHIVES.replace(s0, s0.upper())
        extra_field = ARCHIVES.replace(f'sha256: "{s0}"', f'sha256: "{s0}" mirror: "x"')
        dup_field = ARCHIVES.replace(f'sha256: "{s0}"', f'sha256: "{s0}" sha256: "{s0}"')
        missing_field = ARCHIVES.replace(f'    sha256: "{s0}"\n', '')
        escaped_val = ARCHIVES.replace(f'target: "{t0}"', r'target: "linux\x2dx64"')
        newline_arch = (
            'archives: [\n'
            + '\n'.join(
                f'  Archive {{\n    target: "{target}"\n    url: "{url}"\n    sha256: "{sha}"\n  }}'
                for target, url, sha in audit.APPROVED_AWSLC_ARCHIVES
            )
            + '\n]\n'
        )
        same_line_unsep = (
            'archives: [ '
            + ' '.join(
                f'Archive {{ target: "{target}" url: "{url}" sha256: "{sha}" }}'
                for target, url, sha in audit.APPROVED_AWSLC_ARCHIVES
            )
            + ' ]\n'
        )
        leading_comma = newline_arch.replace('archives: [', 'archives: [,')
        double_comma = ARCHIVES.replace('},', '},,', 1)
        trailing_junk = ARCHIVES.replace('  },', '  } junk,', 1)
        valid_links = link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS)

        self.check_leaf(valid_links, None, archives=newline_arch)

        for label, bad_arch, err in [
            ('missing', '', 'missing pinned Ffi.archives'),
            ('empty', 'archives: []', 'missing required target'),
            ('reordered', reordered, 'target order'),
            ('missing_windows', missing_one, 'windows-x64'),
            ('duplicate_target', dup_one, 'duplicate target'),
            ('extra_macos', extra_macos, 'macos-arm64'),
            ('bad_url', bad_url, 'url mismatch'),
            ('http_url', http_url, 'url mismatch'),
            ('bad_sha', bad_sha, 'sha256 mismatch'),
            ('upper_sha', upper_sha, 'sha256 mismatch'),
            ('extra_field', extra_field, "unexpected field 'mirror'"),
            ('dup_field', dup_field, "duplicate field 'sha256'"),
            ('missing_field', missing_field, 'missing required field'),
            ('escaped_val', escaped_val, 'escape sequence'),
            ('same_line_unseparated', same_line_unsep, "expected ',' or newline"),
            ('leading_comma', leading_comma, 'unexpected token in archives list'),
            ('double_comma', double_comma, 'unexpected token in archives list'),
            ('trailing_junk', trailing_junk, "expected ',' or newline"),
            ('dup_archives_block', ARCHIVES + ARCHIVES, 'duplicate ffi.archives'),
        ]:
            with self.subTest(case=label):
                self.check_leaf(valid_links, err, archives=bad_arch)

        self.write_valid_awslc()
        self.http_tls.write_text(awslc_manifest('xb_http_tls', TLS_LINUX, TLS_WINDOWS, HTTP_TLS_SOURCE, archives=reordered))
        self.assert_fails('target order')
        self.write_valid_awslc()
        self.plugins.write_text(awslc_manifest('xb_plugins', PLUGINS_LINUX, PLUGINS_WINDOWS, PLUGINS_SOURCE, symbols='"xb_hot_open"', archives=bad_sha))
        self.assert_fails('sha256 mismatch')

    def test_sources_are_local_to_each_link(self):
        for sources, error in [
            ('', 'ffi.windows.c_sources'),
            ('c_sources: []', 'ffi.windows.c_sources'),
            ('c_sources: ["other.c"]', 'under c_shim/'),
            ('c_sources: ["c_shim/../leaf.c"]', 'unsafe c_source'),
            ('c_sources: ["c_shim/missing.c"]', 'missing c_source'),
        ]:
            with self.subTest(sources=sources):
                self.check_leaf(link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS, sources), error)

    def test_leaf_forwarder_and_non_awslc_boundaries(self):
        valid_links = link('linux', TLS_LINUX) + link('windows', TLS_WINDOWS)
        self.check_leaf(valid_links, 'ffi.symbols', symbols='"other"')
        self.check_leaf(valid_links, 'zero deps', deps='deps: [Dep { name: "extra" }]')

        forwarder = self.root / 'pkg/xb_proxy_core/package.blood'
        forwarder.write_text('Package { name: "xb_proxy_core" ffi: Ffi { windows: Link {} } }')
        self.assert_fails('proxy forwarder')
        forwarder.write_text(f'Package {{ name: "xb_proxy_core" ffi: Ffi {{ {ARCHIVES} }} }}')
        self.assert_fails('proxy forwarder')
        forwarder.write_text('Package { name: "xb_proxy_core" ffi: Ffi {} }')

        other = self.root / 'pkg/xb_hot_restart/package.blood'
        other.parent.mkdir(parents=True)
        files = all_required_manifests() + ['pkg/xb_hot_restart/package.blood']
        other.write_text(f'Package {{ name: "xb_hot_restart" ffi: Ffi {{ symbols: ["xb_hr_close"] {ARCHIVES} }} }}')
        res = self.run_audit(files)
        self.assertFalse(res.passed, res.details)
        self.assertIn('unapproved Ffi.archives', '\n'.join(res.details))
        other.write_text('Package { name: "xb_hot_restart" ffi: Ffi { symbols: ["xb_hr_close"] linux: Link { libs: ["-lssl"] } } }')
        res = self.run_audit(files)
        self.assertFalse(res.passed, res.details)
        self.assertIn('system OpenSSL', '\n'.join(res.details))

        self.leaf.write_text(awslc_manifest('xb_wrong_name', TLS_LINUX, TLS_WINDOWS, OSSL_SOURCE))
        self.assert_fails("must declare name 'xb_ossl'")


if __name__ == '__main__':
    unittest.main()
