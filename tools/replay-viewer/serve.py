#!/usr/bin/env python3
"""Minimal local HTTP server for the BeichenMC 3D Replay Viewer."""
import http.server
import os
import posixpath
import sys
from pathlib import Path

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8765
VIEWER_DIR = Path(__file__).resolve().parent
REPO_ROOT = VIEWER_DIR.parent.parent
os.chdir(VIEWER_DIR)


def resolve_vanilla_data_file(subpath: str) -> Path | None:
    rel = posixpath.normpath(subpath).lstrip("/")
    if rel.startswith("..") or "/../" in f"/{rel}":
        return None
    env_dir = os.environ.get("BEICHEN_DATA_DIR", "").strip()
    candidates = []
    if env_dir:
        candidates.append(Path(env_dir).resolve())
    candidates.append((REPO_ROOT / "vanilla-data").resolve())
    for base in candidates:
        cand = (base / rel).resolve()
        if cand.is_relative_to(base) and cand.is_file():
            return cand
    if rel.startswith("data/"):
        dev_base = (REPO_ROOT / "crates/data/assets").resolve()
        dev_cand = (dev_base / rel[len("data/"):]).resolve()
        if dev_cand.is_relative_to(dev_base) and dev_cand.is_file():
            return dev_cand
    return None


class Handler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {
        **http.server.SimpleHTTPRequestHandler.extensions_map,
        ".wasm": "application/wasm",
        ".js": "application/javascript; charset=utf-8",
        ".json": "application/json; charset=utf-8",
        ".bcreplay": "application/octet-stream",
        ".bcarena": "application/octet-stream",
    }

    def translate_path(self, path: str) -> str:
        clean = path.split("?", 1)[0].split("#", 1)[0]
        if clean.startswith("/vanilla-data/"):
            resolved = resolve_vanilla_data_file(clean[len("/vanilla-data/"):])
            if resolved is not None:
                return str(resolved)
            return str(VIEWER_DIR / "__nonexistent_vanilla_asset__")
        return super().translate_path(path)

    def end_headers(self):
        self.send_header("Cache-Control", "no-store")
        super().end_headers()


if __name__ == "__main__":
    print(f"Serving BeichenMC 3D Replay Viewer at http://127.0.0.1:{PORT}/")
    http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
