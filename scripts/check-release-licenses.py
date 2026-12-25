#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Validate licensing files in release sources and built archives."""

from __future__ import annotations

import argparse
import ast
import hashlib
import importlib.util
import json
import pathlib
import re
import subprocess
import sys
import tarfile
import zipfile
from typing import Callable


ROOT = pathlib.Path(__file__).resolve().parents[1]
WASM_SPEC = importlib.util.spec_from_file_location("uqa_wasm_data", ROOT / "scripts/wasm_data.py")
wasm_data = importlib.util.module_from_spec(WASM_SPEC)
WASM_SPEC.loader.exec_module(wasm_data)
LEGAL_FILES = (
    "LICENSE",
    "LICENSING.md",
)
PROJECT_NOTICE = "LICENSE-NOTICE.md"
# Imported crates keep their upstream licenses and the license files each must ship.
SEPARATELY_LICENSED_CRATES = {
    "uqa-pg-query": (
        "LICENSE",
        "LIBPG_QUERY-LICENSE",
    ),
    "uqa-pg-regex": (
        "LICENSE",
        "postgres/COPYRIGHT",
        "postgres/src/backend/regex/COPYRIGHT",
        "THIRD-PARTY/POSTGRESQL-REGEX-NOTICE.txt",
    ),
}
NPM_PACKAGES = (
    ROOT / "crates" / "uqa-node",
    ROOT / "crates" / "uqa-wasm" / "js",
)
BINDING_PACKAGES = (*NPM_PACKAGES, ROOT / "python" / "uqa")
SQL_SORT_NOTICE = "THIRD-PARTY/POSTGRESQL-SORT-NOTICE.txt"
ICU_COLLATION_NOTICE = "THIRD-PARTY/ICU-COLLATION-NOTICE.txt"
LIBXML2_NOTICE = "THIRD-PARTY/LIBXML2-NOTICE.txt"
# Bindings ship the PostgreSQL regular expression engine with a notice that reproduces its upstream license files unchanged.
POSTGRESQL_REGEX_NOTICE = "THIRD-PARTY/POSTGRESQL-REGEX-NOTICE.txt"
POSTGRESQL_REGEX_LICENSES = ("postgres/COPYRIGHT", "postgres/src/backend/regex/COPYRIGHT")


def toml_structure(source: str) -> str:
    structure = list(source)
    position = 0
    state = "normal"
    while position < len(source):
        character = source[position]
        if state == "normal":
            if character == "#":
                state = "comment"
            elif source.startswith('"""', position):
                state = "multiline_basic"
                structure[position : position + 3] = "   "
                position += 3
                continue
            elif source.startswith("'''", position):
                state = "multiline_literal"
                structure[position : position + 3] = "   "
                position += 3
                continue
            elif character == '"':
                state = "basic"
                structure[position] = " "
                position += 1
                continue
            elif character == "'":
                state = "literal"
                structure[position] = " "
                position += 1
                continue
            else:
                position += 1
                continue
        if state == "comment":
            if character == "\n":
                state = "normal"
                position += 1
                continue
            structure[position] = " "
            position += 1
            continue
        delimiter = '"""' if state == "multiline_basic" else "'''"
        if state in {"multiline_basic", "multiline_literal"} and source.startswith(
            delimiter, position
        ):
            structure[position : position + 3] = "   "
            position += 3
            state = "normal"
            continue
        if state == "basic" and character == '"':
            structure[position] = " "
            position += 1
            state = "normal"
            continue
        if state == "literal" and character == "'":
            structure[position] = " "
            position += 1
            state = "normal"
            continue
        if state in {"basic", "multiline_basic"} and character == "\\":
            structure[position] = " "
            position += 1
            if position < len(source):
                if source[position] != "\n":
                    structure[position] = " "
                position += 1
            continue
        if character != "\n":
            structure[position] = " "
        position += 1
    if state not in {"normal", "comment"}:
        raise RuntimeError("Package manifest has an unterminated TOML string")
    return "".join(structure)


def manifest_assignment(source: str, section: str, key: str) -> object:
    structure = toml_structure(source)
    header = re.search(
        rf"^\[{re.escape(section)}\][ \t]*$(.*?)(?=^\[[^\n]+\][ \t]*$|\Z)",
        structure,
        re.MULTILINE | re.DOTALL,
    )
    if header is None:
        raise RuntimeError(f"Package must declare a [{section}] table")
    table = source[header.start(1) : header.end(1)]
    structure = header.group(1)
    match = re.search(
        rf"^[ \t]*{re.escape(key)}[ \t]*=",
        structure,
        re.MULTILINE,
    )
    if match is None:
        raise RuntimeError(f"Package must declare {section}.{key}")
    value_start = match.end()
    while value_start < len(table) and table[value_start] in " \t":
        value_start += 1
    remaining = table[value_start:]
    parse_error: SyntaxError | ValueError | None = None
    lines = remaining.splitlines()
    for line_count in range(1, len(lines) + 1):
        try:
            return ast.literal_eval("\n".join(lines[:line_count]))
        except (SyntaxError, ValueError) as error:
            parse_error = error
    raise RuntimeError(
        f"Package has an invalid {section}.{key} declaration"
    ) from parse_error


def canonical_payloads() -> dict[str, bytes]:
    payloads: dict[str, bytes] = {}
    for relative in LEGAL_FILES:
        path = ROOT / relative
        try:
            payloads[relative] = path.read_bytes()
        except OSError as error:
            raise RuntimeError(f"cannot read canonical legal file {path}: {error}") from error
    return payloads


def check_npm_sources(payloads: dict[str, bytes]) -> None:
    required_files = {"LICENSE-NOTICE.md", *LEGAL_FILES, *binding_dictionary_payloads()}
    for package_root in NPM_PACKAGES:
        manifest_path = package_root / "package.json"
        try:
            manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise RuntimeError(f"cannot read {manifest_path}: {error}") from error
        declared = set(manifest.get("files", []))
        missing = sorted(required_files - declared)
        if missing:
            raise RuntimeError(f"{manifest_path} omits release legal files: {missing}")
        for relative, expected in payloads.items():
            package_path = package_root / relative
            try:
                actual = package_path.read_bytes()
            except OSError as error:
                raise RuntimeError(f"cannot read {package_path}: {error}") from error
            if actual != expected:
                raise RuntimeError(f"npm legal copy differs from canonical file: {package_path}")


def binding_dictionary_payloads() -> dict[str, bytes]:
    """The same complete third-party attribution and resource identity in every binding."""
    payloads = {}
    for language, files in (("nori", NORI_FILES), ("kuromoji", KUROMOJI_FILES)):
        data = ROOT / f"crates/uqa-{language}-data"
        for relative in files:
            if relative.startswith("THIRD-PARTY/"):
                value = (data / relative).read_bytes()
                if relative in payloads and payloads[relative] != value:
                    raise RuntimeError(f"conflicting shared dictionary attribution: {relative}")
                payloads[relative] = value
        for kind in ("resource", "model"):
            payloads[f"THIRD-PARTY/{language.upper()}-{kind.upper()}-MANIFEST.json"] = (data / f"data/{kind}_manifest.json").read_bytes()
    payloads["THIRD-PARTY/LUCENE-SOURCE.md"] = (ROOT / "crates/uqa-analysis/THIRD-PARTY/LUCENE-SOURCE.md").read_bytes()
    payloads[SQL_SORT_NOTICE] = (ROOT / "crates/uqa-sql" / SQL_SORT_NOTICE).read_bytes()
    payloads[ICU_COLLATION_NOTICE] = (ROOT / "crates/uqa-sql" / ICU_COLLATION_NOTICE).read_bytes()
    payloads[POSTGRESQL_REGEX_NOTICE] = postgresql_regex_notice()
    notice = (ROOT / "crates/uqa-sql" / LIBXML2_NOTICE).read_bytes()
    if (ROOT / "crates/uqa-sql/vendor/libxml2/Copyright").read_bytes() not in notice:
        raise RuntimeError("libxml2 notice must reproduce its upstream Copyright unchanged")
    payloads[LIBXML2_NOTICE] = notice
    return payloads


def postgresql_regex_notice() -> bytes:
    """The regular expression engine's notice, which must contain the pinned PostgreSQL, Spencer and Tcl license files unchanged."""
    crate = ROOT / "crates/uqa-pg-regex"
    notice = (crate / POSTGRESQL_REGEX_NOTICE).read_bytes()
    for relative in POSTGRESQL_REGEX_LICENSES:
        if (crate / relative).read_bytes() not in notice:
            raise RuntimeError(f"{crate / POSTGRESQL_REGEX_NOTICE} must reproduce {relative} unchanged")
    return notice


def check_binding_sources() -> None:
    for directory in BINDING_PACKAGES:
        for relative, expected in binding_dictionary_payloads().items():
            path = directory / relative
            if not path.is_file() or path.read_bytes() != expected:
                raise RuntimeError(f"binding attribution or source-resource identity differs: {path}")


def workspace_packages() -> list[dict[str, object]]:
    result = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    metadata = json.loads(result.stdout)
    members = set(metadata["workspace_members"])
    return [package for package in metadata["packages"] if package["id"] in members]


def is_publishable(package: dict[str, object]) -> bool:
    publish = package.get("publish")
    if publish is None:
        return True
    if publish is False:
        return False
    if isinstance(publish, list) and len(publish) == 0:
        return False
    return True


NORI_FILES = (
    "data/nori.uqan",
    "data/model_manifest.json",
    "THIRD-PARTY/JDK-UNICODE.md",
    "THIRD-PARTY/LUCENE-LICENSE.txt",
    "THIRD-PARTY/LUCENE-NOTICE.txt",
    "THIRD-PARTY/MECAB-COPYING.txt",
)

KUROMOJI_FILES = (
    "data/kuromoji.uqak",
    "data/model_manifest.json",
    "THIRD-PARTY/JDK-UNICODE.md",
    "THIRD-PARTY/LUCENE-LICENSE.txt",
    "THIRD-PARTY/LUCENE-NOTICE.txt",
    "THIRD-PARTY/MECAB-IPADIC-COPYING.txt",
)


LUCENE_FILES = ("THIRD-PARTY/LUCENE-LICENSE.txt", "THIRD-PARTY/LUCENE-NOTICE.txt")


def check_lucene_payloads(read: Callable[[str], bytes]) -> None:
    for relative in LUCENE_FILES:
        expected = (ROOT / "crates/uqa-nori-data" / relative).read_bytes()
        if read(relative) != expected:
            raise RuntimeError(f"ported Lucene code requires the complete pinned {relative}")


def check_nori_payloads(manifest_bytes: bytes, read: Callable[[str], bytes]) -> None:
    check_dictionary_payloads("Nori", NORI_FILES, manifest_bytes, read)


def check_kuromoji_payloads(manifest_bytes: bytes, read: Callable[[str], bytes]) -> None:
    check_dictionary_payloads("Kuromoji", KUROMOJI_FILES, manifest_bytes, read)


def check_dictionary_payloads(language: str, files: tuple[str, ...], manifest_bytes: bytes, read: Callable[[str], bytes]) -> None:
    try:
        manifest = json.loads(manifest_bytes)
        if manifest["format"] != f"uqa-{language.lower()}-bundled-resource" or manifest["format_version"] != 1:
            raise ValueError("unsupported resource manifest")
        entries = manifest["files"]
        if sorted(entry["path"] for entry in entries) != sorted(files):
            raise ValueError("incomplete or duplicate resource inventory")
        for entry in entries:
            actual = read(entry["path"])
            if len(actual) != entry["bytes"] or hashlib.sha256(actual).hexdigest() != entry["sha256"]:
                raise ValueError(f"size or hash differs: {entry['path']}")
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise RuntimeError(f"invalid {language} resources: {error}") from error


def check_cargo_sources(payloads: dict[str, bytes]) -> None:
    notice = (ROOT / "crates" / "uqa-node" / PROJECT_NOTICE).read_bytes()
    for package in workspace_packages():
        name = str(package["name"])
        if not is_publishable(package):
            continue
        crate_root = pathlib.Path(str(package["manifest_path"])).parent
        if name in SEPARATELY_LICENSED_CRATES:
            for relative in SEPARATELY_LICENSED_CRATES[name]:
                path = crate_root / relative
                try:
                    path.read_bytes()
                except OSError as error:
                    raise RuntimeError(f"cannot read {path}: {error}") from error
            project_license = payloads["LICENSE"]
            crate_license = (crate_root / "LICENSE").read_bytes()
            if crate_license == project_license:
                raise RuntimeError(f"{crate_root / 'LICENSE'} must remain the crate's own upstream-compatible license")
            continue
        for relative, expected in payloads.items():
            path = crate_root / relative
            try:
                actual = path.read_bytes()
            except OSError as error:
                raise RuntimeError(f"cannot read {path}: {error}") from error
            if actual != expected:
                raise RuntimeError(f"crate legal copy differs from canonical file: {path}")
        notice_path = crate_root / PROJECT_NOTICE
        try:
            actual_notice = notice_path.read_bytes()
        except OSError as error:
            raise RuntimeError(f"cannot read {notice_path}: {error}") from error
        if actual_notice != notice:
            raise RuntimeError(f"crate legal copy differs from canonical file: {notice_path}")
        if name == "uqa-analysis":
            check_lucene_payloads(lambda relative: (crate_root / relative).read_bytes())
        if name == "uqa-nori-data":
            check_nori_payloads(
                (crate_root / "data/resource_manifest.json").read_bytes(),
                lambda relative: (crate_root / relative).read_bytes(),
            )
        if name == "uqa-kuromoji-data":
            check_kuromoji_payloads(
                (crate_root / "data/resource_manifest.json").read_bytes(),
                lambda relative: (crate_root / relative).read_bytes(),
            )


def check_maturin_sources() -> None:
    pyproject_path = ROOT / "pyproject.toml"
    try:
        source = pyproject_path.read_text(encoding="utf-8")
    except OSError as error:
        raise RuntimeError(f"cannot read {pyproject_path}: {error}") from error
    if manifest_assignment(source, "project", "license") != "Apache-2.0":
        raise RuntimeError("Python package must declare the Apache-2.0 SPDX license")
    declared = manifest_assignment(source, "project", "license-files")
    required = {"LICENSE", "LICENSING.md", "python/uqa/THIRD-PARTY/*"}
    declared_paths = (
        {value for value in declared if isinstance(value, str)}
        if isinstance(declared, list)
        else set()
    )
    if not required.issubset(declared_paths):
        raise RuntimeError(f"Python package license-files must include {sorted(required)}")


def archive_members(path: pathlib.Path) -> dict[str, bytes]:
    if path.suffix in {".whl", ".zip"}:
        try:
            with zipfile.ZipFile(path) as archive:
                return {
                    member.filename: archive.read(member)
                    for member in archive.infolist()
                    if not member.is_dir()
                }
        except (OSError, zipfile.BadZipFile) as error:
            raise RuntimeError(f"cannot read wheel {path}: {error}") from error
    if path.name.endswith((".tar.gz", ".tgz", ".crate")):
        try:
            with tarfile.open(path, "r:gz") as archive:
                return {
                    member.name: extracted.read()
                    for member in archive.getmembers()
                    if member.isfile()
                    and (extracted := archive.extractfile(member)) is not None
                }
        except (OSError, tarfile.TarError) as error:
            raise RuntimeError(f"cannot read tar archive {path}: {error}") from error
    raise RuntimeError(f"unsupported release archive: {path}")


def matching_members(members: dict[str, bytes], relative: str) -> list[tuple[str, bytes]]:
    suffix = f"/{relative}"
    return [
        (name, payload)
        for name, payload in members.items()
        if name == relative or name.endswith(suffix)
    ]


def archive_crate(path: pathlib.Path, members: dict[str, bytes]) -> str | None:
    """Use Cargo's package identity even when two crates share a name prefix."""
    if path.suffix != ".crate":
        return None
    manifest = members.get(f"{path.stem}/Cargo.toml")
    if manifest is None:
        raise RuntimeError(f"{path} omits its packaged Cargo.toml")
    source = manifest.decode("utf-8")
    name = manifest_assignment(source, "package", "name")
    version = manifest_assignment(source, "package", "version")
    if not isinstance(name, str) or not isinstance(version, str) or path.stem != f"{name}-{version}":
        raise RuntimeError(f"{path} disagrees with the packaged Cargo.toml")
    return name


def check_archive(path: pathlib.Path, payloads: dict[str, bytes], require_nori: bool = False, require_kuromoji: bool = False) -> None:
    members = archive_members(path)
    crate = archive_crate(path, members)
    if crate in SEPARATELY_LICENSED_CRATES:
        for relative in SEPARATELY_LICENSED_CRATES[crate]:
            if not matching_members(members, relative):
                raise RuntimeError(f"{path} omits {relative}")
        if matching_members(members, "LICENSING.md"):
            raise RuntimeError(f"{path} must not ship the project licensing policy as its own license")
        return
    for relative, expected in payloads.items():
        matches = matching_members(members, relative)
        if not matches:
            raise RuntimeError(f"{path} omits {relative}")
        if not any(payload == expected for _, payload in matches):
            names = [name for name, _ in matches]
            raise RuntimeError(f"{path} contains a noncanonical {relative}: {names}")
    if path.name.endswith((".tgz", ".crate")) and not matching_members(
        members, PROJECT_NOTICE
    ):
        raise RuntimeError(f"{path} omits {PROJECT_NOTICE}")
    if path.name.endswith((".whl", ".tgz", ".tar.gz", ".zip")):
        for relative, expected in binding_dictionary_payloads().items():
            matches = matching_members(members, relative)
            if not matches or any(payload != expected for _, payload in matches):
                raise RuntimeError(f"{path} omits or changes attribution or source-resource identity: {relative}")
    if crate == "uqa-sql":
        for relative in (SQL_SORT_NOTICE, ICU_COLLATION_NOTICE, LIBXML2_NOTICE, "vendor/libxml2/Copyright"):
            matches = matching_members(members, relative)
            expected = (ROOT / "crates/uqa-sql" / relative).read_bytes()
            if len(matches) != 1 or matches[0][1] != expected:
                raise RuntimeError(f"{path} omits or changes {relative}")
    for language, required in (("nori", require_nori), ("kuromoji", require_kuromoji)):
        if required:
            check_embedded_dictionary(path, members, language)
    if crate in {"uqa-analysis", "uqa-nori-data", "uqa-kuromoji-data"}:
        def read_resource(relative: str) -> bytes:
            matches = matching_members(members, relative)
            if len(matches) != 1:
                raise RuntimeError(f"{path} requires exactly one {relative}")
            return matches[0][1]

        if crate == "uqa-analysis":
            check_lucene_payloads(read_resource)
            source = "THIRD-PARTY/LUCENE-SOURCE.md"
            if read_resource(source) != (ROOT / "crates/uqa-analysis" / source).read_bytes():
                raise RuntimeError(f"{path} contains different Lucene source attribution")
            return
        manifest = read_resource("data/resource_manifest.json")
        language = "kuromoji" if crate == "uqa-kuromoji-data" else "nori"
        expected = (ROOT / f"crates/uqa-{language}-data/data/resource_manifest.json").read_bytes()
        if manifest != expected:
            raise RuntimeError(f"{path} contains a different {language} resource manifest")
        check = check_kuromoji_payloads if language == "kuromoji" else check_nori_payloads
        check(manifest, read_resource)
        if path.stat().st_size > 10_000_000:
            raise RuntimeError(f"{path} exceeds the {language} crate's 10 MB archive budget")


def check_embedded_dictionary(path: pathlib.Path, members: dict[str, bytes], language: str) -> None:
    files = {"nori": NORI_FILES, "kuromoji": KUROMOJI_FILES}[language]
    data_root = ROOT / f"crates/uqa-{language}-data"
    bundle = (data_root / files[0]).read_bytes()
    if path.name.startswith("uqa-c-"):
        # C distributions contain independently usable shared and static code;
        # the DLL import library and SONAME symlinks are not runtime payloads.
        shared = {name: data for name, data in members.items()
                  if pathlib.PurePosixPath(name).name == "uqa.dll"
                  or re.fullmatch(r"libuqa(?:\.[0-9.]+)?\.dylib|libuqa\.so(?:\.[0-9.]+)?",
                                  pathlib.PurePosixPath(name).name)}
        static = {name: data for name, data in members.items()
                  if pathlib.PurePosixPath(name).name in {"libuqa.a", "uqa_static.lib"}}
        if len(shared) != 1 or len(static) != 1 or any(bundle not in data for data in (*shared.values(), *static.values())):
            raise RuntimeError(f"{path} must embed the complete pinned {language} bundle in both C libraries")
        return
    binaries = {name: data for name, data in members.items()
                if name.endswith((".node", ".wasm", ".so", ".pyd"))
                or pathlib.PurePosixPath(name).name in {"usql", "usql.exe"}}
    if binaries:
        matching = [name for name, data in binaries.items()
                    if bundle in (wasm_data.initialized_data(data) if name.endswith(".wasm") else data)]
        if len(matching) != 1:
            raise RuntimeError(f"{path} must embed the complete pinned {language} bundle in exactly one runtime artifact")
        return
    manifests = matching_members(members, "package.json")
    if len(manifests) == 1 and json.loads(manifests[0][1]).get("name") == "@cognica-io/uqa":
        # The root package dispatches to the separately checked native platform packages.
        return
    if path.name.endswith(".tar.gz"):
        def read_resource(relative: str) -> bytes:
            matches = matching_members(members, f"crates/uqa-{language}-data/{relative}")
            if len(matches) != 1:
                raise RuntimeError(f"{path} omits the {language} source resource {relative}")
            return matches[0][1]
        manifest = read_resource("data/resource_manifest.json")
        if manifest != (data_root / "data/resource_manifest.json").read_bytes():
            raise RuntimeError(f"{path} contains a different {language} source-resource identity")
        check_dictionary_payloads(language.capitalize(), files, manifest, read_resource)
        if read_resource(files[0]) != bundle:
            raise RuntimeError(f"{path} contains a different {language} source bundle")
        check_benchmark_sources(path, members)
        return
    raise RuntimeError(f"{path} has no {language} runtime or source bundle")


def benchmark_inputs(root: pathlib.Path | None = None) -> set[str]:
    """Follow literal Rust source/data references from every included benchmark."""
    root = (root if root is not None else ROOT).resolve()
    pending = list(root.glob("crates/*/benches/**/*.rs"))
    visited = set()
    references = re.compile(r'(?:include(?:_str|_bytes)?!\s*\(\s*|#\[path\s*=\s*)"([^"\n]+)"')
    while pending:
        path = pending.pop().resolve()
        try:
            relative = path.relative_to(root).as_posix()
        except ValueError as error:
            raise RuntimeError("benchmark source inputs must stay inside the repository") from error
        if relative in visited:
            continue
        if not path.is_file():
            raise RuntimeError(f"missing benchmark source input: {relative}")
        visited.add(relative)
        if path.suffix == ".rs":
            pending.extend(path.parent / item for item in references.findall(path.read_text()))
    return visited


def maturin_selected_files(root: pathlib.Path, entries: list, distribution: str) -> set[str]:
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


def check_sdist_inputs(root: pathlib.Path, required: set[str], reviewed_manifest: pathlib.Path | None = None) -> None:
    import tomllib
    path = root / "pyproject.toml"
    project = tomllib.loads(path.read_text(encoding="utf-8"))
    maturin = project["tool"]["maturin"]
    original_entries = maturin["include"]
    selected = maturin_selected_files(root, original_entries, "sdist")
    missing = required - selected
    if reviewed_manifest is None:
        if missing:
            raise RuntimeError(f"Python source distribution omits benchmark inputs: {sorted(missing)}")
        return

    # Apply only file selection to the original checkout. The package metadata,
    # existing files and every newly included source must match the tagged input.
    reviewed_bytes = reviewed_manifest.read_bytes()
    reviewed = tomllib.loads(reviewed_bytes.decode("utf-8"))
    reviewed_entries = reviewed["tool"]["maturin"]["include"]
    maturin["include"] = reviewed_entries
    if project != reviewed:
        raise RuntimeError("the recovery manifest changes more than tool.maturin.include")
    if maturin_selected_files(root, original_entries, "wheel") != maturin_selected_files(root, reviewed_entries, "wheel"):
        raise RuntimeError("the recovery manifest changes wheel file selection")
    if not missing or maturin_selected_files(root, reviewed_entries, "sdist") != selected | required:
        raise RuntimeError("the recovery manifest must add exactly the missing benchmark inputs")
    path.write_bytes(reviewed_bytes)


def check_benchmark_sources(path: pathlib.Path, members: dict[str, bytes]) -> None:
    for relative in benchmark_inputs():
        matches = matching_members(members, relative)
        if len(matches) != 1 or matches[0][1] != (ROOT / relative).read_bytes():
            raise RuntimeError(f"{path} omits or changes a benchmark source input: {relative}")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser()
    parser.add_argument("archives", nargs="*", type=pathlib.Path)
    parser.add_argument("--require-nori", action="store_true", help="require the exact embedded Nori bundle in binding release artifacts")
    parser.add_argument("--require-kuromoji", action="store_true", help="require the exact embedded Kuromoji bundle in binding release artifacts")
    parser.add_argument("--check-sdist-inputs", type=pathlib.Path, metavar="SOURCE", help="check Maturin file selection in a source checkout (Python 3.11 or newer)")
    parser.add_argument("--reviewed-manifest", type=pathlib.Path, help="apply a verified source-only packaging correction in the specified checkout")
    args = parser.parse_args()
    if args.reviewed_manifest is not None and args.check_sdist_inputs is None:
        parser.error("--reviewed-manifest requires --check-sdist-inputs")
    if args.check_sdist_inputs is not None and (args.archives or args.require_nori or args.require_kuromoji):
        parser.error("file selection and built archive checks require separate invocations")
    return args


def main() -> int:
    args = parse_args()
    if args.check_sdist_inputs is not None:
        root = args.check_sdist_inputs.resolve()
        required = benchmark_inputs(root)
        check_sdist_inputs(root, required, args.reviewed_manifest)
        print(f"Python source distribution covers {len(required)} benchmark inputs")
        return 0
    payloads = canonical_payloads()
    check_npm_sources(payloads)
    check_maturin_sources()
    check_cargo_sources(payloads)
    check_binding_sources()
    for archive in args.archives:
        check_archive(archive.resolve(), payloads, args.require_nori, args.require_kuromoji)
    archive_suffix = f" and {len(args.archives)} archive(s)" if args.archives else ""
    print(f"Release license contract OK: canonical sources{archive_suffix}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except RuntimeError as error:
        print(error, file=sys.stderr)
        raise SystemExit(1) from error
