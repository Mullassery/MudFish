#!/usr/bin/env python3
"""Keep the repo-root pyproject.toml in step with the Python package's own.

The root file exists so `pip install git+https://...` and `uv add git+...` work
without `#subdirectory=`. It must describe the same distribution as SOURCE;
only paths (readme, package locations) differ.

    python scripts/sync_root_pyproject.py          # check, exit 1 on drift
    python scripts/sync_root_pyproject.py --write  # copy the version across
"""
import re
import sys
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # Python < 3.11
    import tomli as tomllib

ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "crates/python/pyproject.toml"
TARGET = ROOT / "pyproject.toml"
IGNORED = {"readme"}  # path differs by design


def project(path):
    data = tomllib.loads(path.read_text())["project"]
    return {k: v for k, v in data.items() if k not in IGNORED}


def main():
    src, dst = project(SOURCE), project(TARGET)
    if "--write" in sys.argv and src.get("version") != dst.get("version"):
        text = TARGET.read_text()
        text = re.sub(r'(?m)^version = "[^"]*"', f'version = "{src["version"]}"', text, count=1)
        TARGET.write_text(text)
        dst = project(TARGET)
    drift = sorted(k for k in src.keys() | dst.keys() if src.get(k) != dst.get(k))
    if drift:
        print(f"pyproject.toml [project] differs from {SOURCE.relative_to(ROOT)} in: {', '.join(drift)}")
        print("Run with --write to sync the version; edit other fields by hand.")
        return 1
    print(f"pyproject.toml matches {SOURCE.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
