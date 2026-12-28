#!/usr/bin/env python3
"""Run with --self-test [--launcher PATH]. Set GEYSER_STANDALONE_JAR to
an operator-supplied Standalone archive for the config-only rejection case.
"""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import zipfile


LAUNCHER = Path(__file__).resolve().parents[1] / "deploy/release/beichenmc-geyser"
USAGE = "Usage: ./beichenmc-geyser --work-dir DIR [--java /path/to/java]"
NO_JAVA = "Java not found; supply --java /path/to/java"
BAD_DIR = "cannot enter --work-dir"
JAR = "Geyser-Standalone.jar"


def snapshot(root):
    """Include new entries, replacements and rewrites, without following links."""
    result = {}
    for path in root.rglob("*"):
        info = path.lstat()
        if path.is_symlink():
            content = os.readlink(path)
        elif path.is_file():
            content = path.read_bytes()
        else:
            content = None
        result[path.relative_to(root)] = (info.st_ino, info.st_mode, info.st_mtime_ns, content)
    return result


class GeyserLauncher(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.work = self.root / "user folder"
        self.work.mkdir()
        (self.work / "notes.txt").write_text("keep this file\n", encoding="utf-8")
        self.config = self.work / "config.yml"
        self.config.write_text("# operator settings\n", encoding="utf-8")
        self.args = ["--work-dir", self.work.name]

        # Run the actual executable through its shebang, with no ambient Java.
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        bash = shutil.which("bash")
        self.assertIsNotNone(bash, "Bash is required to run the launcher")
        (bin_dir / "bash").symlink_to(Path(bash).resolve())
        self.env = {"PATH": str(bin_dir), "HOME": str(self.root), "LC_ALL": "C"}

    def invoke(self, *args):
        before = snapshot(self.root)
        result = subprocess.run(
            [LAUNCHER, *args], cwd=self.root, env=self.env, stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(snapshot(self.root), before, "launcher changed user files")
        return result

    def reject(self, reason, *args):
        result = self.invoke(*args)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(result.stdout, "")
        # Bash may also report the underlying cd failure before the launcher.
        diagnostic = f"beichenmc-geyser: {reason}\n"
        if reason == BAD_DIR:
            self.assertTrue(result.stderr.endswith(diagnostic), result.stderr)
        else:
            self.assertEqual(result.stderr, diagnostic)

    def java_args(self):
        java = shutil.which("java")
        if not java:
            self.skipTest("requires a real Java executable for post-lookup checks")
        return ["--java", Path(java).absolute()]

    def make_marker_java(self):
        marker_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(marker_tmp.cleanup)
        marker_dir = Path(marker_tmp.name).resolve()
        sentinel = marker_dir / "java-invoked"
        marker = marker_dir / "marker-java"
        marker.write_text(
            f"#!/bin/sh\necho invoked > '{sentinel}'\necho marker-java-invoked\nexit 99\n",
            encoding="utf-8",
        )
        marker.chmod(0o755)
        return marker, sentinel

    def write_valid_inputs(self, jar_bytes=b"PK\x03\x04dummy-jar-header", cfg_text="bedrock:\n  port: 19132\n"):
        (self.work / JAR).write_bytes(jar_bytes)
        self.config.write_text(cfg_text, encoding="utf-8")

    def require_system_pyyaml(self):
        for candidate in ("/usr/bin/python3", "/usr/local/bin/python3"):
            if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
                probe = subprocess.run(
                    [candidate, "-I", "-c", "import yaml"],
                    stdin=subprocess.DEVNULL, capture_output=True, timeout=5,
                )
                if probe.returncode == 0:
                    return
        self.skipTest("requires system Python 3 with PyYAML at /usr/bin/python3 or /usr/local/bin/python3")

    def test_help_without_java(self):
        for flag in ("-h", "--help"):
            with self.subTest(flag=flag):
                result = self.invoke(flag)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stderr, "")
                for required in (USAGE, JAR, "config.yml", "Nothing is downloaded", "Python 3", "PyYAML", "PK0304"):
                    self.assertIn(required, result.stdout)

    def test_no_java(self):
        self.reject(NO_JAVA, *self.args)
        self.reject(NO_JAVA, *self.args, "--java", self.root / "missing-java")

    def test_missing_or_unsafe_work_dir(self):
        java = self.java_args()
        (self.root / "dangling").symlink_to(self.root / "absent")
        (self.work / "decoy").mkdir()
        self.env["CDPATH"] = str(self.work)
        for directory in ("absent", "dangling", self.config, "decoy"):
            with self.subTest(directory=directory):
                self.reject(BAD_DIR, "--work-dir", directory, *java)

    def test_missing_jar(self):
        self.reject(f"supply a readable, nonempty {JAR} in --work-dir",
                    *self.args, *self.java_args())

    def test_missing_config(self):
        # The launcher checks the archive first. Never fabricate one or download it.
        source = os.environ.get("GEYSER_STANDALONE_JAR")
        if not source:
            self.skipTest("set GEYSER_STANDALONE_JAR to a real Standalone jar")
        archive = Path(source).resolve(strict=True)
        with zipfile.ZipFile(archive) as jar:
            self.assertIn(b"Main-Class: org.geysermc.", jar.read("META-INF/MANIFEST.MF"))
        shutil.copy2(archive, self.work / JAR)
        self.config.unlink()
        # If preflight regresses, prevent the JVM from starting the application.
        self.env["JAVA_TOOL_OPTIONS"] = "-XX:InvalidLauncherTestOption"
        self.reject("supply a readable, nonempty config.yml in --work-dir",
                    *self.args, *self.java_args())

    def test_rejects_symlink_work_dir(self):
        marker, sentinel = self.make_marker_java()
        self.write_valid_inputs()
        linked_dir = self.root / "linked-work"
        linked_dir.symlink_to(self.work)
        self.reject(BAD_DIR, "--work-dir", linked_dir.name, "--java", marker)
        self.assertFalse(sentinel.exists(), "Java marker must not run for symlink --work-dir")

    def test_rejects_symlink_jar(self):
        marker, sentinel = self.make_marker_java()
        real_jar = self.root / "real.jar"
        real_jar.write_bytes(b"PK\x03\x04dummy-jar-header")
        (self.work / JAR).symlink_to(real_jar)
        self.config.write_text("bedrock:\n  port: 19132\n", encoding="utf-8")
        self.reject(f"{JAR} must not be a symlink", *self.args, "--java", marker)
        self.assertFalse(sentinel.exists(), "Java marker must not run for symlink JAR")

    def test_rejects_symlink_config(self):
        marker, sentinel = self.make_marker_java()
        (self.work / JAR).write_bytes(b"PK\x03\x04dummy-jar-header")
        real_cfg = self.root / "real-config.yml"
        real_cfg.write_text("bedrock:\n  port: 19132\n", encoding="utf-8")
        self.config.unlink()
        self.config.symlink_to(real_cfg)
        self.reject("config.yml must not be a symlink", *self.args, "--java", marker)
        self.assertFalse(sentinel.exists(), "Java marker must not run for symlink config.yml")

    def test_rejects_arbitrary_nonempty_jar(self):
        self.require_system_pyyaml()
        marker, sentinel = self.make_marker_java()
        for label, payload in (
            ("text", b"not a jar file\n"),
            ("eocd-magic", b"PK\x05\x06\x00\x00"),
            ("nul-prefix", b"\x00PK\x03\x04dummy"),
            ("pe-magic", b"MZ\x90\x00"),
        ):
            with self.subTest(label=label):
                self.write_valid_inputs(jar_bytes=payload)
                self.reject(
                    f"{JAR} is not a valid JAR (missing PK0304 magic)",
                    *self.args, "--java", marker,
                )
                self.assertFalse(sentinel.exists(), f"Java marker ran for {label}")

    def test_rejects_invalid_yaml_config(self):
        self.require_system_pyyaml()
        marker, sentinel = self.make_marker_java()
        cases = (
            ("tab-whitespace", b"   \n\t\n", "config.yml is not valid YAML"),
            ("malformed-yaml", b"a: [unclosed\n", "config.yml is not valid YAML"),
            ("unsafe-tag", b"!!python/object/apply:os.system ['echo hi']\n", "config.yml is not valid YAML"),
            ("invalid-utf8", b"\xff\xfe\x00\x01", "config.yml must be valid UTF-8 YAML"),
        )
        for label, payload, expected in cases:
            with self.subTest(label=label):
                (self.work / JAR).write_bytes(b"PK\x03\x04dummy-jar-header")
                self.config.write_bytes(payload)
                self.reject(expected, *self.args, "--java", marker)
                self.assertFalse(sentinel.exists(), f"Java marker ran for {label}")

    def test_rejects_non_mapping_yaml_config(self):
        self.require_system_pyyaml()
        marker, sentinel = self.make_marker_java()
        cases = (
            ("comment-only", b"# operator settings\n"),
            ("spaces-only", b"   \n  \n"),
            ("null", b"null\n"),
            ("scalar-string", b"hello\n"),
            ("scalar-int", b"42\n"),
            ("list", b"- a\n- b\n"),
            ("empty-mapping", b"{}\n"),
        )
        for label, payload in cases:
            with self.subTest(label=label):
                (self.work / JAR).write_bytes(b"PK\x03\x04dummy-jar-header")
                self.config.write_bytes(payload)
                self.reject(
                    "config.yml must parse to a nonempty YAML mapping",
                    *self.args, "--java", marker,
                )
                self.assertFalse(sentinel.exists(), f"Java marker ran for {label}")

    def test_rejects_path_hijack_python(self):
        marker, java_sentinel = self.make_marker_java()
        py_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(py_tmp.cleanup)
        py_sentinel = Path(py_tmp.name).resolve() / "fake-python-invoked"
        fake_py = self.root / "bin" / "python3"
        fake_py.write_text(
            f"#!/bin/sh\necho hijack > '{py_sentinel}'\nexit 0\n",
            encoding="utf-8",
        )
        fake_py.chmod(0o755)
        self.write_valid_inputs(jar_bytes=b"not a jar\n")
        result = self.invoke(*self.args, "--java", marker)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertFalse(py_sentinel.exists(), "launcher must not execute python3 from PATH")
        self.assertFalse(java_sentinel.exists(), "Java marker must not run")

    def test_valid_jar_and_yaml_reaches_java_marker(self):
        self.require_system_pyyaml()
        marker, sentinel = self.make_marker_java()
        self.write_valid_inputs()
        result = self.invoke(*self.args, "--java", marker)
        self.assertEqual(result.returncode, 99, result.stderr)
        self.assertEqual(result.stdout, "marker-java-invoked\n")
        self.assertTrue(sentinel.exists(), "Java marker should run for valid non-symlink inputs")

    def test_malformed_and_stray_arguments(self):
        for args in (
            [], ["--work-dir"], ["--work-dir", ""], ["--work-dir", "-"],
            ["--java", "java"], [*self.args, "--java"], [*self.args, "--java", "-jar"],
            [*self.args, "extra"], [*self.args, "--download"], [*self.args, "--", "extra"],
        ):
            with self.subTest(args=args):
                self.reject(USAGE, *args)
        self.reject("duplicate --work-dir", *self.args, *self.args)
        self.reject("duplicate --java", *self.args, "--java", "java", "--java", "java")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--self-test", action="store_true", required=True)
    parser.add_argument("--launcher", type=Path, default=LAUNCHER)
    options = parser.parse_args()
    LAUNCHER = options.launcher.absolute()
    unittest.main(argv=[str(__file__)])
