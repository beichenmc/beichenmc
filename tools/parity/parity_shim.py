#!/usr/bin/env python3
"""Reuse a vanilla oracle's last results when nothing it reads has changed.

derived from horizon-rust/horizon tools/parity_shim.py at ce5086e, MIT

A run is identified by its command line, the real program, and the content of
every file under the paths its arguments name (classpath and sourcepath entries
included); every file it created or changed under those paths is an output, kept
with its stdout and stderr. The next run of the same command replays the recorded
output instead of starting the oracle when every input still has the same
content, no file was added beside them, and the outputs are exactly as it left
them. On a Rust-only change a harness then pays only for its Rust side.

Differences from Horizon's copy: the cache defaults under `.local/parity/oracle-cache`
(this repo's parity cache) and the docstring names this repository's runner; the
algorithm and the `PARITY_JAVA_CACHE=0` / `PARITY_SHIM_REAL_PATH` contract are the
original ones. Files an oracle writes outside its named paths are not tracked: a
harness that depends on them fails on reuse, and the runner then reruns it fresh
and stops reusing its results.

A run that reads stdin from a pipe, or fails, is never cached.
PARITY_JAVA_CACHE=0 disables reuse (`--fresh`).
"""

import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import threading

CACHE = Path(os.environ.get("PARITY_SHIM_CACHE", ".local/parity/oracle-cache"))
PATH_OPTIONS = {"-cp", "-classpath", "--class-path", "-sourcepath", "--source-path", "-p", "--module-path"}


def real(name):
    found = shutil.which(name, path=os.environ.get("PARITY_SHIM_REAL_PATH", ""))
    if not found:
        sys.exit(f"parity shim: no real {name} on PARITY_SHIM_REAL_PATH")
    return found


class Hashes:
    """Content hashes keyed by path, size and mtime, shared by parallel harnesses."""

    def __init__(self):
        CACHE.mkdir(parents=True, exist_ok=True)
        self.db = sqlite3.connect(CACHE / "hashes.sqlite", timeout=60)
        self.db.execute("pragma journal_mode=wal")
        self.db.execute("create table if not exists hashes (path text primary key, size int, mtime int, sha text)")

    def file(self, path):
        stat = os.stat(path)
        row = self.db.execute("select size, mtime, sha from hashes where path = ?", (path,)).fetchone()
        if row and row[0] == stat.st_size and row[1] == stat.st_mtime_ns:
            return row[2]
        with open(path, "rb") as stream:
            sha = hashlib.file_digest(stream, "sha256").hexdigest()
        self.db.execute("insert or replace into hashes values (?, ?, ?, ?)", (path, stat.st_size, stat.st_mtime_ns, sha))
        self.db.commit()
        return sha


def tree(root):
    for directory, _, files in os.walk(root):
        for name in files:
            yield os.path.join(directory, name)


def named_paths(arguments):
    """Every filesystem path the arguments name, with classpath lists split."""
    paths = []
    for index, argument in enumerate(arguments):
        if index and arguments[index - 1] in PATH_OPTIONS:
            paths += [entry for entry in argument.split(os.pathsep) if entry]
        elif argument.startswith("-D") and "=" in argument:
            paths.append(argument.split("=", 1)[1])
        elif not argument.startswith("-"):
            paths.append(argument)
    return [os.path.abspath(path) for path in paths if path]


def snapshot(paths):
    state = {}
    for path in paths:
        files = tree(path) if os.path.isdir(path) else [path]
        for file in files:
            try:
                stat = os.stat(file)
            except OSError:
                continue
            state[file] = (stat.st_size, stat.st_mtime_ns)
    return state


def main(name):
    real_program = real(name)
    arguments = sys.argv[1:]
    cache = CACHE / name
    cache.mkdir(parents=True, exist_ok=True)
    hashes = Hashes()
    paths = named_paths(arguments)
    before = {path: hashes.file(path) for path in (p for p in paths if os.path.isfile(p))}
    key = hashlib.sha256(json.dumps([real_program, arguments], sort_keys=True).encode()).hexdigest()
    record_path = cache / (key + ".json")
    if os.environ.get("PARITY_JAVA_CACHE") != "0" and record_path.is_file():
        record = json.loads(record_path.read_text())
        if (record["inputs"] == before
                and all(os.path.isfile(p) and hashes.file(p) == sha for p, sha in record["inputs"].items())
                and all(os.path.isfile(p) and list(snapshot([p])[p]) == state
                        for p, state in record["outputs"].items())):
            sys.stdout.write(record["stdout"])
            sys.stderr.write(record["stderr"])
            return record["returncode"]
    prior = snapshot(paths)
    interactive = sys.stdin.isatty()
    done = subprocess.run([real_program, *arguments], capture_output=True, text=True)
    if done.returncode == 0 and interactive:
        after = snapshot(paths)
        outputs = {path: list(state) for path, state in after.items() if prior.get(path) != state}
        record_path.write_text(json.dumps(dict(
            inputs=before, outputs=outputs, stdout=done.stdout, stderr=done.stderr,
            returncode=done.returncode, program=real_program, arguments=arguments)))
    sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    return done.returncode


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[0]).name))
