#!/usr/bin/env python3
"""Print the unique component names staged by this checkout's profiles."""
from pathlib import Path
import tomllib

plugins = set()
for profile in sorted(Path("profiles").glob("*.toml")):
    with profile.open("rb") as source:
        plugins.update(tomllib.load(source).get("plugins", []))
for name in sorted(plugins):
    print(name)
