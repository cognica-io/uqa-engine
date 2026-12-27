#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import ast
import importlib.util
import hashlib
import io
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import tarfile
import unittest
from unittest import mock

from scripts.tests.test_wasm_data import module as wasm_module


ROOT = pathlib.Path(__file__).resolve().parents[2]


def load_script(module_name: str, filename: str) -> object:
    spec = importlib.util.spec_from_file_location(module_name, ROOT / "scripts" / filename)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


INTEGRATION = load_script(
    "uqa_check_integration_test_harnesses", "check-integration-test-harnesses.py"
)
LICENSES = load_script("uqa_check_release_licenses", "check-release-licenses.py")


def crate_manifest(name: str) -> bytes:
    return f'[package]\nname = "{name}"\nversion = "0.0.0"\n'.encode()


class RepositoryPolicyCheckerTest(unittest.TestCase):
    def test_shared_types_and_compiler_archives_use_their_own_notices(self) -> None:
        for crate in ("uqa-sql-types", "uqa-sql"):
            path = pathlib.Path(f"{crate}-0.0.0.crate")
            members = {
                f"{path.stem}/Cargo.toml": crate_manifest(crate),
                f"{path.stem}/LICENSE-NOTICE.md": b"notice",
                f"{path.stem}/LICENSE": b"license",
            }
            with self.subTest(crate=crate), mock.patch.object(LICENSES, "archive_members", return_value=members):
                if crate == "uqa-sql-types":
                    LICENSES.check_archive(path, {"LICENSE": b"license"})
                    members[f"{path.stem}/Cargo.toml"] = crate_manifest("uqa-sql")
                    with self.assertRaisesRegex(RuntimeError, "disagrees"):
                        LICENSES.check_archive(path, {"LICENSE": b"license"})
                else:
                    with self.assertRaisesRegex(RuntimeError, LICENSES.SQL_SORT_NOTICE):
                        LICENSES.check_archive(path, {"LICENSE": b"license"})

    def test_integration_commands_do_not_borrow_another_commands_target(self) -> None:
        library = "cargo test -p " + "uqa-execution --lib copy::tests"
        integration = "cargo test -p " + 'uqa-engine --features "arrow duckdb" --test integration copy'
        targets = {"uqa-execution": set(), "uqa-engine": {"integration"}}
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            path = root / "commands.md"
            with mock.patch.object(INTEGRATION, "ROOT", root), \
                 mock.patch.object(INTEGRATION, "command_files", return_value=[path]):
                for separator in ("` passed. `", " && ", "; ", " || ", " | ", '\", "'):
                    with self.subTest(separator=separator):
                        path.write_text(library + separator + integration, encoding="utf-8")
                        INTEGRATION.verify_command_targets(targets)
                        path.write_text(library + separator + integration.replace("integration", "missing"), encoding="utf-8")
                        with self.assertRaisesRegex(RuntimeError, "uqa-engine has no integration test target 'missing'"):
                            INTEGRATION.verify_command_targets(targets)

    def test_nori_byte_identities_survive_windows_checkout_conversion(self) -> None:
        paths = {"crates/uqa-analysis/THIRD-PARTY/LUCENE-SOURCE.md",
                 "crates/uqa-analysis/benches/nori/corpus.json"}
        for directory in (ROOT / "tests/parity/nori", ROOT / "benchmarks/nori"):
            paths.update(path.relative_to(ROOT).as_posix() for path in directory.rglob("*")
                         if path.suffix in (".json", ".jsonl"))
        for directory in LICENSES.BINDING_PACKAGES:
            paths.update((directory / relative).relative_to(ROOT).as_posix()
                         for relative in LICENSES.binding_dictionary_payloads())
        # Apply Git's actual checkout filter to current bytes without writing repository objects.
        with tempfile.TemporaryDirectory() as objects:
            environment = {**os.environ, "GIT_OBJECT_DIRECTORY": objects}
            for relative in sorted(paths):
                expected = (ROOT / relative).read_bytes()
                blob = subprocess.run(["git", "hash-object", "-w", "--stdin"], input=expected,
                                      cwd=ROOT, env=environment, capture_output=True, check=True).stdout.decode().strip()
                result = subprocess.run(["git", "-c", "core.autocrlf=true", "cat-file", "--filters", f"--path={relative}", blob],
                                        cwd=ROOT, env=environment, capture_output=True, check=True)
                with self.subTest(path=relative): self.assertEqual(result.stdout, expected)

    def test_sdist_benchmarks_require_their_data_and_external_source_modules(self) -> None:
        required = {"crates/uqa-analysis/benches/nori/corpus.json", "benchmarks/nori/persistent.rs",
                    "crates/uqa-engine/tests/support/tpch_fixture.rs",
                    "benchmarks/vector-search/manifest.json",
                    "benchmarks/vector-search/fixtures/scifact-minilm-prefix512-v1/manifest.json",
                    "benchmarks/vector-search/fixtures/scifact-minilm-prefix512-v1/corpus.f32",
                    "benchmarks/vector-search/fixtures/scifact-minilm-prefix512-v1/queries.f32"}
        inputs = LICENSES.benchmark_inputs()
        self.assertTrue(required <= inputs)
        members = {f"uqa-0.0.0/{relative}": (ROOT / relative).read_bytes() for relative in inputs}
        path = pathlib.Path("uqa-0.0.0.tar.gz")
        LICENSES.check_benchmark_sources(path, members)
        for relative in required:
            for mode in ("missing", "changed", "duplicate"):
                changed = dict(members)
                if mode == "missing": del changed[f"uqa-0.0.0/{relative}"]
                elif mode == "changed": changed[f"uqa-0.0.0/{relative}"] = b"changed"
                else: changed[f"extra/{relative}"] = changed[f"uqa-0.0.0/{relative}"]
                with self.subTest(relative=relative, mode=mode), self.assertRaisesRegex(RuntimeError, "benchmark source input"):
                    LICENSES.check_benchmark_sources(path, changed)

    def test_binding_archives_require_every_third_party_notice_and_provenance_file(self) -> None:
        canonical = LICENSES.binding_dictionary_payloads()
        files = {**canonical, "LICENSE": b"license", "LICENSE-NOTICE.md": b"notice"}
        for suffix in (".whl", ".tgz"):
            path = pathlib.Path(f"uqa-0.0.0{suffix}")
            members = {f"package/{name}": data for name, data in files.items()}
            with mock.patch.object(LICENSES, "archive_members", return_value=members):
                LICENSES.check_archive(path, {"LICENSE": b"license"})
            for relative in canonical:
                for mode in ("missing", "changed", "conflicting_duplicate"):
                    changed = dict(members)
                    if mode == "missing": del changed[f"package/{relative}"]
                    elif mode == "changed": changed[f"package/{relative}"] = b"changed"
                    else: changed[f"licenses/{relative}"] = b"changed"
                    with self.subTest(suffix=suffix, relative=relative, mode=mode), \
                         mock.patch.object(LICENSES, "archive_members", return_value=changed), \
                         self.assertRaisesRegex(RuntimeError, "attribution or source-resource identity"):
                        LICENSES.check_archive(path, {"LICENSE": b"license"})

    def test_bindings_ship_the_regular_expression_engine_notice_with_its_license_files(self) -> None:
        notice = LICENSES.postgresql_regex_notice()
        self.assertEqual(LICENSES.binding_dictionary_payloads()[LICENSES.POSTGRESQL_REGEX_NOTICE], notice)
        crate = ROOT / "crates/uqa-pg-regex"
        for relative in LICENSES.POSTGRESQL_REGEX_LICENSES:
            self.assertIn((crate / relative).read_bytes(), notice)
        for directory in LICENSES.BINDING_PACKAGES:
            self.assertEqual((directory / LICENSES.POSTGRESQL_REGEX_NOTICE).read_bytes(), notice)
        self.assertIn(LICENSES.POSTGRESQL_REGEX_NOTICE, LICENSES.SEPARATELY_LICENSED_CRATES["uqa-pg-regex"])
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            for relative in (LICENSES.POSTGRESQL_REGEX_NOTICE, *LICENSES.POSTGRESQL_REGEX_LICENSES):
                copy = root / "crates/uqa-pg-regex" / relative
                copy.parent.mkdir(parents=True, exist_ok=True)
                copy.write_bytes((crate / relative).read_bytes())
            with mock.patch.object(LICENSES, "ROOT", root):
                self.assertEqual(LICENSES.postgresql_regex_notice(), notice)
                for relative in LICENSES.POSTGRESQL_REGEX_LICENSES:
                    source = root / "crates/uqa-pg-regex" / relative
                    original = source.read_bytes()
                    source.write_bytes(original + b"amended terms\n")
                    with self.subTest(relative=relative), self.assertRaisesRegex(RuntimeError, "unchanged"):
                        LICENSES.postgresql_regex_notice()
                    source.write_bytes(original)

    def test_separately_licensed_crate_archives_ship_their_own_license_files(self) -> None:
        canonical = {"LICENSE": b"project"}
        for crate, license_files in LICENSES.SEPARATELY_LICENSED_CRATES.items():
            path = pathlib.Path(f"{crate}-0.0.0.crate")
            members = {f"{crate}-0.0.0/{relative}": b"upstream" for relative in license_files}
            members[f"{path.stem}/Cargo.toml"] = crate_manifest(crate)
            with mock.patch.object(LICENSES, "archive_members", return_value=members):
                LICENSES.check_archive(path, canonical)
            for relative in license_files:
                changed = dict(members)
                del changed[f"{crate}-0.0.0/{relative}"]
                with self.subTest(crate=crate, missing=relative), \
                     mock.patch.object(LICENSES, "archive_members", return_value=changed), \
                     self.assertRaisesRegex(RuntimeError, "omits"):
                    LICENSES.check_archive(path, canonical)
            with_policy = {**members, f"{crate}-0.0.0/LICENSING.md": b"policy"}
            with self.subTest(crate=crate, policy=True), \
                 mock.patch.object(LICENSES, "archive_members", return_value=with_policy), \
                 self.assertRaisesRegex(RuntimeError, "project licensing policy"):
                LICENSES.check_archive(path, canonical)

    def test_release_bundle_check_rejects_partial_missing_and_duplicate_runtimes(self) -> None:
        for language, extension in (("nori", "uqan"), ("kuromoji", "uqak")):
            bundle = (ROOT / f"crates/uqa-{language}-data/data/{language}.{extension}").read_bytes()
            for extension in ("node", "so", "pyd", "wasm"):
                name = f"package/uqa.{extension}"
                binary = wasm_module([(0, bundle)], pages=(len(bundle) + 65535) // 65536) if extension == "wasm" else b"header" + bundle + b"footer"
                valid = {name: binary}
                LICENSES.check_embedded_dictionary(pathlib.Path("release.tgz"), valid, language)
                changed_payloads = [bundle[:-1], b"without feature"]
                if extension == "wasm":
                    changed_payloads = [wasm_module([(0, payload)], pages=(len(bundle) + 65535) // 65536) for payload in changed_payloads]
                for changed in ({name: changed_payloads[0]}, {name: changed_payloads[1]}, {**valid, f"copy/{name}": binary}):
                    with self.subTest(language=language, extension=extension), self.assertRaisesRegex(RuntimeError, "exactly one runtime"):
                        LICENSES.check_embedded_dictionary(pathlib.Path("release.tgz"), changed, language)

    def test_npm_platform_packages_include_the_complete_morphology_attribution(self) -> None:
        release = load_script("uqa_npm_nori_licenses", "npm-release.py")
        root = json.loads((ROOT / "crates/uqa-node/package.json").read_text())
        for platform in release.PLATFORMS:
            manifest = release.platform_manifest(root, platform)
            self.assertTrue(set(LICENSES.binding_dictionary_payloads()) <= set(manifest["files"]))
        self.assertTrue(set(LICENSES.binding_dictionary_payloads()) <= set(release.canonical_legal_payloads()))

    def test_analysis_archive_retains_ported_lucene_notices_and_modification_attribution(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            payloads = {name: name.encode() for name in LICENSES.LUCENE_FILES}
            for name, data in payloads.items():
                source = root / "crates/uqa-nori-data" / name
                source.parent.mkdir(parents=True, exist_ok=True)
                source.write_bytes(data)
            attribution = "THIRD-PARTY/LUCENE-SOURCE.md"
            source = root / "crates/uqa-analysis" / attribution
            source.parent.mkdir(parents=True)
            source.write_bytes(b"ported source and modifications")
            payloads[attribution] = source.read_bytes()
            archive_path = root / "uqa-analysis-0.0.0.crate"
            for mode in ("valid", "missing", "changed", "attribution"):
                files = {**payloads, "LICENSE": b"license", "LICENSE-NOTICE.md": b"notice",
                         "Cargo.toml": crate_manifest("uqa-analysis")}
                if mode == "missing":
                    del files[LICENSES.LUCENE_FILES[0]]
                elif mode == "changed":
                    files[LICENSES.LUCENE_FILES[1]] = b"changed"
                elif mode == "attribution":
                    files[attribution] = b"changed"
                with tarfile.open(archive_path, "w:gz") as archive:
                    for name, data in files.items():
                        info = tarfile.TarInfo(f"uqa-analysis-0.0.0/{name}")
                        info.size = len(data)
                        archive.addfile(info, io.BytesIO(data))
                with mock.patch.object(LICENSES, "ROOT", root):
                    if mode == "valid":
                        LICENSES.check_archive(archive_path, {"LICENSE": b"license"})
                    else:
                        with self.subTest(mode=mode), self.assertRaises(RuntimeError):
                            LICENSES.check_archive(archive_path, {"LICENSE": b"license"})

    def test_dictionary_resources_require_every_notice_and_exact_artifact_hashes(self) -> None:
        for language, files, check in (
            ("nori", LICENSES.NORI_FILES, LICENSES.check_nori_payloads),
            ("kuromoji", LICENSES.KUROMOJI_FILES, LICENSES.check_kuromoji_payloads),
        ):
            payloads = {name: name.encode() for name in files}
            manifest = {
                "format": f"uqa-{language}-bundled-resource", "format_version": 1,
                "files": [{"path": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
                          for name, data in payloads.items()],
            }
            check(json.dumps(manifest).encode(), payloads.__getitem__)
            for name in files:
                damaged = dict(payloads)
                damaged[name] = b"changed"
                with self.subTest(name=name), self.assertRaisesRegex(RuntimeError, "size or hash differs"):
                    check(json.dumps(manifest).encode(), damaged.__getitem__)
            manifest["files"].pop()
            with self.assertRaisesRegex(RuntimeError, "incomplete or duplicate"):
                check(json.dumps(manifest).encode(), payloads.__getitem__)

    def test_dictionary_archives_reject_missing_and_changed_attribution_files(self) -> None:
        for language, resource_files in (("nori", LICENSES.NORI_FILES), ("kuromoji", LICENSES.KUROMOJI_FILES)):
            payloads = {name: name.encode() for name in resource_files}
            manifest = json.dumps({
                "format": f"uqa-{language}-bundled-resource", "format_version": 1,
                "files": [{"path": name, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
                          for name, data in payloads.items()],
            }).encode()
            with tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                path = root / f"crates/uqa-{language}-data/data/resource_manifest.json"
                path.parent.mkdir(parents=True)
                path.write_bytes(manifest)
                archive_path = root / f"uqa-{language}-data-0.0.0.crate"
                for mode in ("valid", "missing", "changed"):
                    files = {**payloads, "data/resource_manifest.json": manifest,
                             "Cargo.toml": crate_manifest(f"uqa-{language}-data"),
                             "LICENSE": b"license", "LICENSE-NOTICE.md": b"notice"}
                    if mode == "missing":
                        del files["THIRD-PARTY/LUCENE-NOTICE.txt"]
                    elif mode == "changed":
                        files["THIRD-PARTY/LUCENE-NOTICE.txt"] = b"changed"
                    with tarfile.open(archive_path, "w:gz") as archive:
                        for name, data in files.items():
                            info = tarfile.TarInfo(f"uqa-{language}-data-0.0.0/{name}")
                            info.size = len(data)
                            archive.addfile(info, io.BytesIO(data))
                    with mock.patch.object(LICENSES, "ROOT", root):
                        if mode == "valid":
                            LICENSES.check_archive(archive_path, {"LICENSE": b"license"})
                        else:
                            with self.subTest(mode=mode), self.assertRaises(RuntimeError):
                                LICENSES.check_archive(archive_path, {"LICENSE": b"license"})

    def test_checkers_import_without_tomllib(self) -> None:
        with mock.patch.dict(sys.modules, {"tomllib": None}):
            load_script(
                "uqa_check_integration_without_tomllib",
                "check-integration-test-harnesses.py",
            )
            load_script(
                "uqa_check_licenses_without_tomllib",
                "check-release-licenses.py",
            )

    def test_checkers_accept_python_3_8_grammar(self) -> None:
        for filename in (
            "check-integration-test-harnesses.py",
            "check-release-licenses.py",
        ):
            with self.subTest(filename=filename):
                source = (ROOT / "scripts" / filename).read_text(encoding="utf-8")
                ast.parse(source, filename=filename, feature_version=8)

    def test_integration_targets_come_from_cargo_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            crate = pathlib.Path(temporary) / "example"
            tests = crate / "tests"
            tests.mkdir(parents=True)
            root = tests / "integration.rs"
            child = tests / "queries.rs"
            root.write_text('#[path = "queries.rs"]\nmod queries;\n', encoding="utf-8")
            child.write_text("#[test]\nfn query() {}\n", encoding="utf-8")
            package = {
                "name": "example",
                "manifest_path": str(crate / "Cargo.toml"),
                "targets": [
                    {
                        "kind": ["test"],
                        "name": "integration",
                        "src_path": str(root),
                    }
                ],
            }

            self.assertEqual(
                INTEGRATION.verify_crate(package),
                ("example", {"integration"}, 1, 2),
            )

    def test_integration_checker_rejects_multiple_metadata_targets(self) -> None:
        package = {
            "name": "example",
            "manifest_path": "/tmp/example/Cargo.toml",
            "targets": [
                {"kind": ["test"], "name": "first", "src_path": "/tmp/first.rs"},
                {"kind": ["test"], "name": "second", "src_path": "/tmp/second.rs"},
            ],
        }

        with self.assertRaisesRegex(RuntimeError, "exactly one integration test target"):
            INTEGRATION.verify_crate(package)

    def test_release_checker_reads_required_project_license_fields(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            (root / "pyproject.toml").write_text(
                """
[project]
name = "uqa"
license = "Apache-2.0"
license-files = [
    "LICENSE",
    "LICENSING.md",
    "python/uqa/THIRD-PARTY/*",
]

[project.urls]
Repository = "https://example.test/uqa"
""".lstrip(),
                encoding="utf-8",
            )
            with mock.patch.object(LICENSES, "ROOT", root):
                LICENSES.check_maturin_sources()

    def test_release_checker_rejects_missing_license_file_pattern(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            (root / "pyproject.toml").write_text(
                """
[project]
license = "Apache-2.0"
license-files = ["LICENSE", "LICENSING.md"]
""".lstrip(),
                encoding="utf-8",
            )
            with (
                mock.patch.object(LICENSES, "ROOT", root),
                self.assertRaisesRegex(RuntimeError, "license-files must include"),
            ):
                LICENSES.check_maturin_sources()

    def test_release_checker_ignores_declarations_inside_multiline_values(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            (root / "pyproject.toml").write_text(
                '''
[project]
description = """
license = "Apache-2.0"
license-files = ["LICENSE", "LICENSING.md"]
"""
name = "uqa"
'''.lstrip(),
                encoding="utf-8",
            )
            with (
                mock.patch.object(LICENSES, "ROOT", root),
                self.assertRaisesRegex(RuntimeError, "must declare project.license"),
            ):
                LICENSES.check_maturin_sources()


if __name__ == "__main__":
    unittest.main()
