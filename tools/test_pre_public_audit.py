"""Run with python3 tools/test_pre_public_audit.py."""
import tempfile
import unittest
from pathlib import Path

import pre_public_audit as audit


SOURCE = 'c_sources: ["c_shim/leaf.c"]'
LINUX = 'libs: ["ssl", "crypto"]'
WINDOWS = 'libs: ["libssl", "libcrypto", "ws2_32", "crypt32"]'


def link(target, libs, sources=SOURCE):
    return f'{target}: Link {{ {sources} {libs} }}\n'


class ProxyAuditTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for rel in audit.PROXY_REQUIRED_MANIFESTS:
            path = self.root / rel
            path.parent.mkdir(parents=True)
            fields = 'caps: []' if path.parent.name == 'xb_via' else 'ffi: Ffi {}'
            path.write_text(f'Package {{ name: "{path.parent.name}" {fields} }}')
        self.leaf = self.root / 'pkg/xb_ossl/package.blood'
        (self.leaf.parent / 'c_shim').mkdir()
        (self.leaf.parent / 'c_shim/leaf.c').touch()

    def check(self, links, error=None, symbols='"xb_*"', deps=''):
        self.leaf.write_text(f'Package {{ name: "xb_ossl" {deps} ffi: Ffi {{ symbols: [{symbols}] {links} }} }}')
        result = audit.check_proxy_integration(str(self.root), list(audit.PROXY_REQUIRED_MANIFESTS))
        self.assertEqual(result.passed, error is None, result.details)
        if error:
            self.assertIn(error, '\n'.join(result.details))

    def test_supported_profiles(self):
        linux = link('linux', LINUX)
        self.check(linux)
        self.check(linux + link('windows', WINDOWS))
        self.check(link('macos', LINUX) + linux)

    def test_each_target_must_supply_its_own_libraries(self):
        for target, libs, other, foreign in [('linux', LINUX, 'windows', WINDOWS),
                                              ('windows', WINDOWS, 'linux', LINUX)]:
            for bad in ('', 'libs: []', foreign, libs.rsplit(',', 1)[0] + ']',
                        libs[:-1] + ', "extra"]', libs[:-1] + ', ' + foreign.split('[', 1)[1]):
                with self.subTest(target=target, bad=bad):
                    self.check(link(other, foreign) + link(target, bad), f'ffi.{target}.libs')
        self.check('', 'target Link')
        self.check(link('linux', LINUX) + link('unknown', LINUX), 'unsupported Link target')
        self.check(link('linux', '') + link('linux', LINUX), 'duplicate ffi.linux')

    def test_sources_are_local_to_each_link(self):
        for sources, error in [('', 'ffi.windows.c_sources'), ('c_sources: []', 'ffi.windows.c_sources'),
                               ('c_sources: ["other.c"]', 'under c_shim/'),
                               ('c_sources: ["c_shim/../leaf.c"]', 'unsafe c_source'),
                               ('c_sources: ["c_shim/missing.c"]', 'missing c_source')]:
            with self.subTest(sources=sources):
                self.check(link('linux', LINUX) + link('windows', WINDOWS, sources), error)

    def test_leaf_and_forwarder_boundaries(self):
        linux = link('linux', LINUX)
        self.check(linux, 'ffi.symbols', symbols='"other"')
        self.check(linux, 'zero deps', deps='deps: [Dep { name: "extra" }]')
        forwarder = self.root / 'pkg/xb_proxy_core/package.blood'
        forwarder.write_text('Package { name: "xb_proxy_core" ffi: Ffi { windows: Link {} } }')
        self.check(linux, 'proxy forwarder')


if __name__ == '__main__':
    unittest.main()
