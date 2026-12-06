#!/usr/bin/env python3
"""The pinned vanilla release the parity kit runs against.

derived from horizon-rust/horizon tools/lab.py at ce5086e, MIT
(the release/jar/classpath resolution half; Horizon resolves a downloaded
Minecraft manifest, this resolves `versions/<id>.toml` and a `.vanilla-<id>` tree)

`versions/<id>.toml` pins one release (`cargo xtask version fetch|activate`); the
trees themselves are git-ignored and live in the main checkout, so every
worktree sees the same files. This module resolves, for a release id:

- the inner server jar (`<tree>/versions/<id>/server-<id>.jar`) — the jar with
  the server classes the oracles compile and run against;
- the libraries that jar needs (`<tree>/libraries/**/*.jar`, sorted);
- the classpath the oracle compile and the oracle run share, plus the vanilla
  data pack the oracles read their tags from;
- `javac`/`java` matching the pin's `java_major`.

The release a harness runs against is `BEICHEN_PARITY_PIN`, else the newest
staged release: the highest `versions/<id>.toml` whose tree exists. `pin(id)`
reads the pin file for `protocol`/`world_version`/`java_major`; while a pin file
has not merged yet (a staged tree on an unmerged prep branch), the release's own
`<tree>/version.json` answers instead and a warning names the missing pin.

`tree(id)` prefers `.vanilla-<id>/`, so a release that is staged but not active
still resolves, and falls back to `.vanilla/` when that is the same release.
Nothing here downloads or mutates a tree: a missing one is an error naming
`cargo xtask version fetch <id>`.
"""
from pathlib import Path
import json
import os
import re
import shutil
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[2]
PINS = ROOT / "versions"
ENV_PIN = "BEICHEN_PARITY_PIN"
# Releases reported once as `resolves from version.json` (a staged tree whose pin file has not merged).
_missing_pins = set()


def _pins():
    return sorted((path.stem for path in PINS.glob("*.toml")), key=parse_id)


def parse_id(id):
    """`26.2` -> `(26, 2)`, so `26.10` sorts above `26.9`."""
    return tuple(int(part) for part in re.findall(r"\d+", id))


def _staged(id):
    """True when `<tree>/versions/<id>/server-<id>.jar` exists."""
    jar = Path("versions") / id / f"server-{id}.jar"
    return any((base / jar).is_file() for base in _candidates(id))


def target():
    """The release id the kit runs against."""
    if os.environ.get(ENV_PIN):
        return os.environ[ENV_PIN]
    staged = [id for id in _all_ids() if _staged(id)]
    if not staged:
        return active_id()
    return max(staged, key=parse_id)


def _all_ids():
    """Every release id with a pin file or a staged tree."""
    ids = set(_pins())
    for base in _trees():
        for path in base.glob(".vanilla-*/version.json"):
            ids.add(path.parent.name.removeprefix(".vanilla-"))
    return sorted(ids, key=parse_id)


def pin(id=None):
    """The release metadata: `id`, `server_jar_sha1`, `protocol`, `java_major`, ….

    `id=None` means [`target`]."""
    id = id or target()
    path = PINS / f"{id}.toml"
    if path.is_file():
        with path.open("rb") as stream:
            data = tomllib.load(stream)
        if data.get("id") != id:
            raise SystemExit(f"{path}: pins {data.get('id')!r}, expected {id!r}")
        return data
    version = tree(id) / "version.json"
    if not version.is_file():
        raise SystemExit(f"no such pin: {path.name} (pins: {', '.join(_pins())})")
    # A staged tree whose pin file has not merged yet: the release's own
    # version.json is vanilla's, so the fields are facts, not guesses.
    data = json.loads(version.read_text(encoding="utf-8"))
    pack = data.get("pack_version", {})
    if id not in _missing_pins:
        _missing_pins.add(id)
        print(f"warning: {path} is not on this branch; {id} resolves from {version}", flush=True)
    return {
        "id": data["id"],
        "server_jar_url": None,
        "server_jar_sha1": None,
        "protocol": data["protocol_version"],
        "world_version": data["world_version"],
        "pack_resource": f"{pack.get('resource_major')}.{pack.get('resource_minor')}",
        "pack_data": f"{pack.get('data_major')}.{pack.get('data_minor')}",
        "java_major": data.get("java_version", 21),
    }


def main_checkout():
    """The checkout holding the `.vanilla*` trees (a worktree links them).

    `git rev-parse --path-format=absolute --git-common-dir` names the common dir
    from either, so the trees resolve from a worktree too; a checkout without
    Git falls back to itself."""
    try:
        common = subprocess.run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
                                capture_output=True, text=True)
    except OSError:
        return ROOT
    candidate = Path(common.stdout.strip()).parent if common.returncode == 0 and common.stdout.strip() else ROOT
    if candidate != ROOT and (candidate / ".vanilla").exists():
        return candidate
    return ROOT


def _trees():
    """The checkouts that may hold a tree, in preference order (no duplicates)."""
    seen = []
    for base in (ROOT, main_checkout()):
        if base not in seen:
            seen.append(base)
    return seen


def _candidates(id):
    """Trees that may hold release `id`, in preference order."""
    for base in _trees():
        yield base / f".vanilla-{id}"
        yield base / ".vanilla"


def tree(id=None):
    """The `.vanilla*` directory holding release `id`."""
    id = id or target()
    jar = Path("versions") / id / f"server-{id}.jar"
    for base in _candidates(id):
        if (base / jar).is_file():
            return base
    raise SystemExit(f"release {id} is not staged: run `cargo xtask version fetch {id}` (or `activate {id}`)")


def inner_jar(id=None):
    """`<tree>/versions/<id>/server-<id>.jar` — the jar with the game classes."""
    id = id or target()
    return tree(id) / "versions" / id / f"server-{id}.jar"


def server_jar(id=None):
    """`<tree>/server-<id>.jar` — the launcher jar, whose `data/` is the data pack."""
    id = id or target()
    return tree(id) / f"server-{id}.jar"


def server_classpath(id=None):
    """The bundled server jar the oracles load the data pack from."""
    id = id or target()
    path = server_jar(id)
    if not path.is_file():
        raise SystemExit(f"no bundled server jar: {path} (fetch the release again)")
    return path


def libraries(id=None):
    """Every jar under the tree's `libraries/`, sorted (a stable classpath)."""
    base = tree(id) / "libraries"
    return sorted(base.rglob("*.jar")) if base.is_dir() else []


def classpath(id=None):
    """Inner server jar first, then the libraries — what the oracles run with.

    The inner jar also carries the vanilla data pack (`data/minecraft/...`),
    which is where the oracles' `ServerPacksSource` reads tags and loot tables
    from; the launcher jar only holds `version.json`."""
    return os.pathsep.join(map(str, [inner_jar(id), *libraries(id)]))


def active_id():
    """The release `.vanilla/version.json` names (the tree `activate` swapped in)."""
    for base in _trees():
        version = base / ".vanilla" / "version.json"
        if version.is_file():
            return json.loads(version.read_text(encoding="utf-8"))["id"]
    raise SystemExit("no active .vanilla tree: run `cargo xtask version fetch <id>`, then `cargo xtask version activate <id>`")


_warned = set()


def _tool(name, id=None):
    """`name` from `$JAVA_HOME/bin`, else PATH, else the staged JDK, checked against the pin's major."""
    wanted = str(pin(id)["java_major"])
    home = os.environ.get("JAVA_HOME")
    found = shutil.which(name, path=str(Path(home) / "bin")) if home else None
    found = found or shutil.which(name)
    if not found:
        # Optional fallback when JAVA_HOME is not set on PATH.
        staged = Path.home() / "jdk" / f"jdk-{wanted}" / "bin" / name
        found = str(staged) if staged.is_file() else None
    if not found:
        raise SystemExit(f"no {name} on PATH (or under $JAVA_HOME={home})")
    out = subprocess.run([found, "-version"], capture_output=True, text=True)
    text = next(iter((out.stdout + out.stderr).splitlines()), "")
    # `java version "25.0.4" …` (quoted) and `javac 25.0.4.1` (bare) both
    # name the major first.
    numbers = re.findall(r'\d+(?:\.\d+)*', text)
    major = numbers[0].split(".")[0] if numbers else "?"
    if major != wanted and (name, major) not in _warned:
        _warned.add((name, major))
        print(f"warning: {found} reports {text!r}; the pin names Java {wanted}", flush=True)
    return found


def javac(id=None):
    return _tool("javac", id)


def java(id=None):
    return _tool("java", id)


def describe(id=None):
    """One line naming the release, its jar and its classpath size (for logs)."""
    id = id or target()
    jars = libraries(id)
    return f"{id}: {inner_jar(id)} ({len(jars)} libraries, protocol {pin(id)['protocol']})"


if __name__ == "__main__":
    print(describe())
