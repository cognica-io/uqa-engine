#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Check Maturin's source selection against the tagged benchmark inputs."""

import argparse
import runpy
import tomllib
from pathlib import Path


def selected_files(root: Path, entries: list, distribution: str) -> set[str]:
    files = set()
    for entry in entries:
        if isinstance(entry, str):
            pattern = entry
        else:
            formats = entry.get("format", ["sdist", "wheel"])
            if isinstance(formats, str):
                formats = [formats]
            if distribution not in formats:
                continue
            pattern = entry["path"]
        for match in root.glob(pattern):
            paths = match.rglob("*") if match.is_dir() else (match,)
            files.update(path.relative_to(root).as_posix() for path in paths if path.is_file())
    return files


def check_inputs(root: Path, required: set[str], reviewed_manifest: Path | None = None) -> None:
    path = root / "pyproject.toml"
    project = tomllib.loads(path.read_text(encoding="utf-8"))
    maturin = project["tool"]["maturin"]
    original_entries = maturin["include"]
    selected = selected_files(root, original_entries, "sdist")
    missing = required - selected
    if reviewed_manifest is None:
        if missing:
            raise ValueError(f"Python source distribution omits benchmark inputs: {sorted(missing)}")
        return

    # Apply only file selection to the original checkout. The package metadata,
    # existing files and every newly included source must match the tagged input.
    reviewed_bytes = reviewed_manifest.read_bytes()
    reviewed = tomllib.loads(reviewed_bytes.decode("utf-8"))
    reviewed_entries = reviewed["tool"]["maturin"]["include"]
    maturin["include"] = reviewed_entries
    if project != reviewed:
        raise ValueError("the recovery manifest changes more than tool.maturin.include")
    if selected_files(root, original_entries, "wheel") != selected_files(root, reviewed_entries, "wheel"):
        raise ValueError("the recovery manifest changes wheel file selection")
    if not missing or selected_files(root, reviewed_entries, "sdist") != selected | required:
        raise ValueError("the recovery manifest must add exactly the missing benchmark inputs")
    path.write_bytes(reviewed_bytes)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reviewed-manifest", type=Path)
    args = parser.parse_args()
    source = Path.cwd()
    checker = runpy.run_path(str(source / "scripts/check-release-licenses.py"))
    try:
        check_inputs(source, checker["benchmark_inputs"](), args.reviewed_manifest)
    except ValueError as error:
        parser.exit(1, f"{error}\n")
