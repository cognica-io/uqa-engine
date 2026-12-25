#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import copy
import importlib.util
import json
import os
import pathlib
import re
import signal
import subprocess
import sys
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET
from unittest import mock


ROOT = pathlib.Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("performance_checks", ROOT / "scripts/run-performance-checks.py")
assert spec is not None and spec.loader is not None
runner = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner)


# A PID file's existence is the readiness boundary observed before signalling the process group.
LISTING_WITH_DESCENDANT = (
    "import os,pathlib,time\n"
    "def publish_pid(name):\n"
    " pending=pathlib.Path(name+'.pending')\n"
    " pending.write_text(str(os.getpid()))\n"
    " pending.replace(name)\n"
    "publish_pid('parent.pid')\n"
    "if os.fork() == 0:\n"
    " publish_pid('child.pid')\n"
    "time.sleep(30)\n"
)


class PerformanceChecksTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = pathlib.Path(self.temporary.name)
        patch = mock.patch.object(runner, "ROOT", self.root)
        patch.start()
        self.addCleanup(patch.stop)
        self.check = {
            "package": "uqa-example", "kind": "lib", "test": "bounded_work", "cases": 2,
            "case_names": ["memory", "sqlite"],
            "source": "crates/uqa-example/src/tests.rs", "capability": "lookup",
            "workload": "two provider cases", "invariant": "no unrelated row reads",
        }
        source = self.root / self.check["source"]
        source.parent.mkdir(parents=True)
        source.write_text("fn bounded_work() {}\n", encoding="utf-8")
        self.manifest = self.root / "manifest.json"
        self.selection_file = self.root / "selection.toml"
        self.suite = {
            "package-name": "uqa-example", "kind": "lib", "status": "listed",
            "testcases": {
                "tests::bounded_work::memory": {"ignored": False, "filter-match": {"status": "matches"}},
                "tests::bounded_work::sqlite": {"ignored": False, "filter-match": {"status": "matches"}},
                "tests::unrelated": {"ignored": False, "filter-match": {"status": "mismatch"}},
            },
        }
        self.listing = {"rust-suites": {"uqa-example": self.suite}}

    def write_inventory(self, checks=None, schema=1):
        self.manifest.write_text(json.dumps({"schema_version": schema, "checks": checks if checks is not None else [self.check]}))
        return runner.inventory(self.manifest)

    def test_current_repository_inventory_is_valid(self):
        with mock.patch.object(runner, "ROOT", ROOT):
            checks = runner.inventory()
        self.assertGreater(len(checks), 0)

    def test_source_inventory_rejects_missing_and_changed_test_names(self):
        self.check["test"] = "missing"
        with self.assertRaisesRegex(ValueError, "missing test definition"):
            self.write_inventory()

    def test_source_cannot_escape_or_claim_another_owner(self):
        for source in ("/etc/passwd", "../outside.rs", "crates/uqa-other/src/tests.rs"):
            with self.subTest(source=source):
                self.check["source"] = source
                with self.assertRaisesRegex(ValueError, "source must belong"):
                    self.write_inventory()

    def test_source_inventory_rejects_wrong_harness_before_building(self):
        for directory, correct, wrong in (("src", "lib", "test"), ("tests", "test", "lib")):
            with self.subTest(directory=directory):
                self.check["source"] = f"crates/uqa-example/{directory}/checks.rs"
                source = self.root / self.check["source"]
                source.parent.mkdir(parents=True, exist_ok=True)
                source.write_text("fn bounded_work() {}\n", encoding="utf-8")
                self.check["kind"] = correct
                self.write_inventory()
                self.check["kind"] = wrong
                with self.assertRaisesRegex(ValueError, "source and harness kind differ"):
                    self.write_inventory()

    def test_source_inventory_rejects_sources_outside_existing_harnesses(self):
        for source in ("crates/uqa-example", "crates/uqa-example/benches/checks.rs"):
            with self.subTest(source=source):
                self.check["source"] = source
                with self.assertRaisesRegex(ValueError, "source and harness kind differ"):
                    self.write_inventory()

    def test_duplicate_empty_and_unknown_inventories_fail(self):
        for checks, schema in (([self.check, self.check], 1), ([], 1), ([self.check], 2)):
            with self.subTest(checks=checks, schema=schema), self.assertRaises(ValueError):
                self.write_inventory(checks, schema)

    def test_counts_must_be_positive_integers(self):
        for count in (0, -1, True, 1.5):
            self.check["cases"] = count
            with self.subTest(count=count), self.assertRaisesRegex(ValueError, "case count"):
                self.write_inventory()

    def test_case_names_must_be_complete_distinct_and_valid(self):
        for names in (None, [], ["memory"], ["memory", "memory"], ["memory", "sqlite/extra"]):
            self.check["case_names"] = names
            with self.subTest(names=names), self.assertRaisesRegex(ValueError, "expected case name"):
                self.write_inventory()

    def test_rust_case_names_keep_uppercase_identifiers(self):
        self.check["case_names"] = ["backend_1::COMMIT", "backend_1::ROLLBACK"]
        checks = self.write_inventory()
        self.assertEqual(checks[0]["case_names"], self.check["case_names"])

    def test_filter_syntax_cannot_be_injected(self):
        for field, value in (("package", "uqa-example) | all("), ("test", "work) | all("), ("kind", "bench")):
            changed = {**self.check, field: value}
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.write_inventory([changed])

    def test_selection_counts_all_provider_cases_and_records_source(self):
        result = runner.verify_selection([self.check], self.listing)
        self.assertEqual(result[0]["selected_cases"], 2)
        self.assertEqual(len(result[0]["source_sha256"]), 64)

    def test_zero_or_missing_provider_cases_fail(self):
        for removed in (("tests::bounded_work::sqlite",), ("tests::bounded_work::sqlite", "tests::bounded_work::memory")):
            listing = copy.deepcopy(self.listing)
            for name in removed:
                del listing["rust-suites"]["uqa-example"]["testcases"][name]
            with self.subTest(removed=removed), self.assertRaisesRegex(ValueError, "expected 2 cases"):
                runner.verify_selection([self.check], listing)

    def test_ignored_and_filtered_required_cases_fail(self):
        for change in ({"ignored": True}, {"filter-match": {"status": "mismatch"}}):
            listing = copy.deepcopy(self.listing)
            listing["rust-suites"]["uqa-example"]["testcases"]["tests::bounded_work::memory"].update(change)
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "ignored or filtered"):
                runner.verify_selection([self.check], listing)

    def test_wrong_package_or_target_cannot_satisfy_coverage(self):
        for change in ({"package-name": "uqa-other"}, {"kind": "test"}):
            listing = copy.deepcopy(self.listing)
            listing["rust-suites"]["uqa-example"].update(change)
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "found 0"):
                runner.verify_selection([self.check], listing)

    def test_unreviewed_and_overlapping_selections_fail(self):
        with self.assertRaisesRegex(ValueError, "overlapping"):
            runner.verify_selection([self.check, self.check], self.listing)
        self.suite["testcases"]["tests::unrelated"]["filter-match"]["status"] = "matches"
        with self.assertRaisesRegex(ValueError, "outside the reviewed inventory"):
            runner.verify_selection([self.check], self.listing)

    def test_similar_name_does_not_replace_a_required_test(self):
        self.suite["testcases"]["tests::bounded_work_extra"] = self.suite["testcases"].pop("tests::bounded_work::sqlite")
        with self.assertRaisesRegex(ValueError, "found 1"):
            runner.verify_selection([self.check], self.listing)

    def test_replaced_parameter_case_fails_even_with_the_same_count(self):
        self.suite["testcases"]["tests::bounded_work::different_provider"] = self.suite["testcases"].pop("tests::bounded_work::sqlite")
        with self.assertRaisesRegex(ValueError, "case identities differ"):
            runner.verify_selection([self.check], self.listing)

    def test_arguments_select_only_existing_test_targets(self):
        args = runner.arguments([self.check, {**self.check, "test": "other"}], self.selection_file)
        self.assertEqual(args.count("-p"), 1)
        self.assertEqual(args[:2], ["--profile", "ci"])
        self.assertIn("--locked", args)
        self.assertIn("--lib", args)
        self.assertIn("--tests", args)
        self.assertNotIn("--all-targets", args)
        self.assertEqual(args[-2:], ["--tool-config-file", f"uqa-performance:{self.selection_file.resolve()}"])

    def test_large_inventory_is_transported_in_configuration_not_process_arguments(self):
        checks = [{**self.check, "test": f"bounded_work_{index}"} for index in range(16384)]
        config = runner.selection_config(checks)
        self.assertGreater(len(config.encode()), 256 * 1024)
        expression = json.loads(config.split("default-filter = ", 1)[1])
        self.assertEqual(expression.count("package("), 1)
        self.assertEqual(expression.count("test(/"), 1)
        self.selection_file.write_text(config)
        for prepared_build in (None, self.root / "target/nextest"):
            with self.subTest(prepared_build=prepared_build):
                args = runner.arguments(checks, self.selection_file, prepared_build)
                self.assertLess(sum(len(arg.encode()) + 1 for arg in args), 4096)
                self.assertEqual(args.count("--tool-config-file"), 1)
                self.assertNotIn("-E", args)

    def test_grouped_filters_preserve_owner_harness_and_exact_name_boundaries(self):
        checks = [
            self.check, {**self.check, "test": "other_work"},
            {**self.check, "kind": "test", "test": "integration_work"},
            {**self.check, "package": "uqa-other", "test": "foreign_work"},
        ]
        expression = json.loads(runner.selection_config(checks).split("default-filter = ", 1)[1])
        clauses = expression.split(" | ")
        self.assertEqual(len(clauses), 3)
        for clause in clauses:
            match = re.fullmatch(r"\(package\(=([^)]*)\) & kind\(([^)]*)\) & test\(/(.*)/\)\)", clause)
            self.assertIsNotNone(match)
            package, kind, pattern = match.groups()
            for check in checks:
                expected = (check["package"], check["kind"]) == (package, kind)
                for name in (check["test"], "tests::" + check["test"], "tests::" + check["test"] + "::backend_1::COMMIT"):
                    self.assertEqual(re.search(pattern, name) is not None, expected)
                for name in ("prefix_" + check["test"], check["test"] + "_suffix"):
                    self.assertIsNone(re.search(pattern, name))

    def test_archive_selection_preserves_inventory_without_cargo_build_flags(self):
        prepared_build = self.root / "target/nextest"
        args = runner.arguments([self.check], self.selection_file, prepared_build)
        self.assertEqual(args[:2], ["--profile", "ci"])
        self.assertEqual(args[args.index("--binaries-metadata") + 1], str((prepared_build / "binaries-metadata.json").resolve()))
        self.assertEqual(args[args.index("--cargo-metadata") + 1], str((prepared_build / "cargo-metadata.json").resolve()))
        self.assertEqual(args[args.index("--workspace-remap") + 1], str(self.root))
        self.assertEqual(args[args.index("--target-dir-remap") + 1], str(self.root / "target"))
        self.assertEqual(args[-2:], runner.arguments([self.check], self.selection_file)[-2:])
        for flag in ("--locked", "--lib", "--tests", "-p", "--archive-file", "--extract-overwrite"):
            self.assertNotIn(flag, args)

    def test_archive_build_compiles_every_inventory_owner_without_executing_tests(self):
        archive = self.root / "tests.tar.zst"
        with (
            mock.patch.object(runner, "inventory", return_value=[self.check]),
            mock.patch.object(runner, "capture") as capture,
            mock.patch.object(runner.subprocess, "run") as run,
            mock.patch("sys.argv", ["run-performance-checks", "--build-archive", str(archive)]),
        ):
            self.assertEqual(runner.main(), 0)
        capture.assert_not_called()
        run.assert_called_once_with([
            "cargo", "nextest", "archive", "--profile", "ci", "--locked", "--lib",
            "--tests", "-p", "uqa-example", "--archive-file", str(archive),
        ], cwd=self.root, check=True)

    def test_claim_fixture_reuses_archive_feature_selection_and_dependency_profile(self):
        checks = [
            {**self.check, "package": "uqa-sql"},
            {**self.check, "package": "uqa-execution"},
            {**self.check, "package": "uqa-sql"},
        ]
        with (
            mock.patch.object(runner, "inventory", return_value=checks),
            mock.patch.object(runner, "capture") as capture,
            mock.patch.object(runner.subprocess, "run") as run,
            mock.patch("sys.argv", ["run-performance-checks", "--build-claim-fixture"]),
        ):
            self.assertEqual(runner.main(), 0)
        capture.assert_not_called()
        run.assert_called_once_with([
            "cargo", "build", "--locked", "--profile", "test", "--example",
            "row_claim_contention", "-p", "uqa-execution", "-p", "uqa-sql",
        ], cwd=self.root, check=True)
        self.assertEqual(run.call_args.args[0][7:], runner.build_arguments(checks)[3:])

    def test_failure_report_retains_diagnostic_and_does_not_claim_timing_acceptance(self):
        output = self.root / "output"
        result = {"status": "failed", "revision": "a" * 40, "checks": [], "timing_acceptance": False, "error": "missing provider case"}
        with mock.patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": str(self.root / "step.md")}):
            runner.report(output, result)
        self.assertEqual(json.loads((output / "summary.json").read_text()), result)
        self.assertIn("**failed**", (output / "summary.md").read_text())
        self.assertIn("missing provider case", (self.root / "step.md").read_text())

    def run_main(self, *, listing=None, listing_failure=None, failure=None, archive=None,
                 extraction_failure=None, built_in_place=False):
        self.write_inventory()
        output = self.root / "run-output"
        argv = ["run-performance-checks", "--output", str(output)]
        if archive is not None:
            argv.extend(["--archive-file", str(archive)])
        if built_in_place:
            argv.append("--built-in-place")
        output.mkdir(parents=True, exist_ok=True)
        (output / "test-inventory.json").write_text("stale inventory")
        junit = self.root / "target/nextest/ci/junit.xml"
        junit.parent.mkdir(parents=True, exist_ok=True)
        junit.write_text("stale result")
        with (
            mock.patch.object(runner, "MANIFEST", self.manifest),
            mock.patch.object(runner, "inventory", return_value=[self.check]),
            mock.patch.object(runner, "capture", side_effect=["a" * 40, "rustc", "nextest"] + (
                [extraction_failure or "binary metadata"] if archive is not None else []
            ) + [listing_failure or json.dumps(self.listing if listing is None else listing)]) as capture,
            mock.patch.object(runner.subprocess, "run", side_effect=failure) as run,
            mock.patch("sys.argv", argv),
            mock.patch.dict("os.environ", {}, clear=True),
            mock.patch("sys.stderr"),
        ):
            status = runner.main()
        self.assertFalse(junit.exists())
        return status, json.loads((output / "summary.json").read_text()), capture, run

    def write_junit(self, path, suites):
        root = ET.Element("testsuites", failures="0", errors="0")
        for name, cases in suites.items():
            suite = ET.SubElement(root, "testsuite", name=name)
            for case_name in cases:
                ET.SubElement(suite, "testcase", name=case_name, classname=name, time="0.123")
        path.parent.mkdir(parents=True, exist_ok=True)
        ET.ElementTree(root).write(path)

    def test_workspace_startup_checks_each_command_once_before_publishing_metadata(self):
        directory = self.root / "results"
        command = self.root / "helper command"
        command.write_text("#!/bin/sh\ntest \"$1\" = --help || exit 1\necho help >> launches\necho usage\n")
        command.chmod(0o755)
        entry = {"kind": "bin-exe", "path": command.name}
        build = {"target-directory": str(self.root), "non-test-binaries": {
            "package": [entry, {"kind": "dylib", "path": "library"}], "alias": [entry]}}
        listing = json.dumps({"rust-build-meta": build})
        capture = runner.capture

        def launch(*args):
            return listing if args[0] == "cargo" else capture(*args)

        with mock.patch.object(runner, "capture", side_effect=launch):
            metadata, _ = runner.build_in_place(directory, ["--workspace", "--locked"], check_commands=True)
            self.assertEqual(metadata.read_text(), listing)
            self.assertEqual((self.root / "launches").read_text(), "help\n")
            for body, error in [("exit 1", subprocess.CalledProcessError), ("exit 0", ValueError)]:
                command.write_text(f"#!/bin/sh\n{body}\n")
                metadata.write_text("stale")
                with self.assertRaises(error):
                    runner.build_in_place(directory, ["--workspace", "--locked"], check_commands=True)
                self.assertFalse(metadata.exists())

    def test_workspace_execution_uses_the_same_binary_and_preserves_separate_feature_builds(self):
        directory = self.root / "results"
        junit = self.root / "target/nextest/ci/junit.xml"
        suites = {}
        for key in ("uqa-shared", "uqa-features", "uqa-helper", "uqa-rebuilt"):
            binary = self.root / key
            binary.write_bytes(key.encode())
            suites[key] = {"binary-path": str(binary), "package-id": key, "build-platform": "target", "testcases": {
                "bounded": {"filter-match": {"status": "matches"}},
                "other": {"filter-match": {"status": "mismatch"}},
            }}
        helper = self.root / "cli"
        helper.write_bytes(b"workspace CLI")
        build = {"target-directory": str(self.root), "platforms": {}, "base-output-directories": ["debug"],
                 "linked-paths": [], "non-test-binaries": {"uqa-helper": [{"path": "cli", "kind": "bin-exe"}]}, "build-script-out-dirs": {}}
        metadata = json.dumps({"rust-binaries": suites, "rust-build-meta": build})
        def workspace_run(args, **kwargs):
            self.assertEqual(args, ["cargo", "nextest", "run", "--profile", "ci", "--binaries-metadata",
                                    str((directory / "binaries-metadata.json").resolve())])
            self.write_junit(junit, {key: ["bounded", "other"] for key in suites})

        revision = "a" * 40
        with mock.patch.object(runner, "capture", side_effect=[metadata, "usage", revision]) as capture, \
                mock.patch.object(runner.subprocess, "run", side_effect=workspace_run):
            runner.build_in_place(directory, ["--workspace", "--locked"], check_commands=True)
            runner.record_workspace(directory)
        self.assertEqual(capture.call_args_list[1], mock.call(str(helper.resolve()), "--help"))
        self.assertFalse(junit.exists())
        different = self.root / "another-feature-build"
        different.write_bytes(b"another feature build")
        suites["uqa-features"]["binary-path"] = str(different)
        (self.root / "uqa-rebuilt").write_bytes(b"changed at the original path")
        helper.write_bytes(b"separately compiled CLI")

        def standalone_run(args, **kwargs):
            self.assertEqual(args, ["cargo", "nextest", "run", "selection", "-E",
                                    "binary_id(=uqa-features) | binary_id(=uqa-helper) | binary_id(=uqa-rebuilt)"])
            self.write_junit(junit, {key: ["bounded"] for key in ("uqa-features", "uqa-helper", "uqa-rebuilt")})

        info = {"revision": revision, "run_id": os.environ.get("GITHUB_RUN_ID"),
                "run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT")}
        listing = {"rust-suites": suites, "rust-build-meta": build}
        raw = self.root / "standalone.xml"
        with mock.patch.object(runner.subprocess, "run", side_effect=standalone_run) as run:
            runner.run_with_workspace(directory, listing, ["selection"], info, raw)
            run.assert_called_once()
        self.assertEqual((info["workspace_cases"], info["standalone_cases"]), (1, 3))
        self.assertEqual(runner.passed_cases(junit, runner.selected_cases(listing), exact=True).keys(),
                         {(key, "bounded") for key in suites})
        self.assertEqual(ET.parse(junit).getroot().get("tests"), "4")
        self.assertEqual(len(ET.parse(raw).findall(".//testcase")), 3)
        info["revision"] = "b" * 40
        with self.assertRaisesRegex(ValueError, "current build"):
            runner.run_with_workspace(directory, listing, [], info, raw)
        info["revision"] = revision
        (directory / "junit.xml").write_text("<stale/>")
        with self.assertRaisesRegex(ValueError, "current build"):
            runner.run_with_workspace(directory, listing, [], info, raw)

    def test_missing_repeated_failed_or_skipped_workspace_cases_cannot_satisfy_the_inventory(self):
        junit = self.root / "workspace.xml"
        required = {("uqa-example", "required")}
        for case_names, status in [([], None), (["required", "required"], None),
                                   (["required"], "failure"), (["required"], "error"),
                                   (["required"], "skipped"), (["required"], "flakyFailure")]:
            with self.subTest(names=case_names, status=status):
                self.write_junit(junit, {"uqa-example": case_names})
                if status:
                    document = ET.parse(junit)
                    ET.SubElement(document.find(".//testcase"), status)
                    document.write(junit)
                with self.assertRaises(ValueError):
                    runner.passed_cases(junit, required, exact=False)
        self.write_junit(junit, {"uqa-example": ["required", "outside"]})
        self.assertEqual(runner.passed_cases(junit, required, exact=False).keys(), required)
        with self.assertRaisesRegex(ValueError, "unexpected"):
            runner.passed_cases(junit, required, exact=True)

    def test_failed_workspace_run_cannot_publish_a_previous_success(self):
        directory = self.root / "results"
        directory.mkdir()
        (directory / "workspace.json").write_text("previous success")
        (directory / "junit.xml").write_text("previous cases")
        junit = self.root / "target/nextest/ci/junit.xml"
        self.write_junit(junit, {"old": ["success"]})
        (directory / "binaries-metadata.json").write_text('{"rust-binaries":{},"rust-build-meta":{}}')
        with mock.patch.object(runner.subprocess, "run", side_effect=subprocess.CalledProcessError(1, "nextest")):
            with self.assertRaises(subprocess.CalledProcessError):
                runner.record_workspace(directory)
        self.assertFalse((directory / "workspace.json").exists())
        self.assertFalse((directory / "junit.xml").exists())
        self.assertFalse(junit.exists())

    def test_success_runs_exactly_the_validated_selection(self):
        status, result, capture, run = self.run_main()
        self.assertEqual(status, 0)
        self.assertEqual(result["status"], "passed")
        self.assertEqual(result["checks"][0]["selected_cases"], 2)
        selection_file = self.root / "run-output/selection.toml"
        self.assertEqual(selection_file.read_text(), runner.selection_config([self.check]))
        self.assertEqual(list(capture.call_args.args[5:]), runner.arguments([self.check], selection_file))
        self.assertEqual(run.call_args.args[0][3:], runner.arguments([self.check], selection_file))
        self.assertTrue(run.call_args.kwargs["check"])
        self.assertIsNone(capture.call_args.kwargs["timeout"])
        self.assertEqual(json.loads((self.root / "run-output/test-inventory.json").read_text()), self.listing)

    def test_in_place_build_preserves_executable_identity_for_discovery_and_execution(self):
        directory = self.root / "run-output"
        metadata = directory / "binaries-metadata.json"
        binary = {"binary-path": str(self.root / "test")}
        binaries = json.dumps({"rust-binaries": {"uqa-example": binary}, "rust-build-meta": {}})
        self.suite.update(binary)
        self.listing.update({"rust-build-meta": {}, "test-count": len(self.suite["testcases"])})
        with (
            mock.patch.object(runner, "inventory", return_value=[self.check]),
            mock.patch.object(runner, "capture", return_value=binaries) as build,
            mock.patch("sys.argv", ["run-performance-checks", "--build-in-place", "--output", str(directory)]),
        ):
            self.assertEqual(runner.main(), 0)
        build.assert_called_once_with("cargo", "nextest", "list", "--list-type", "binaries-only",
                                      "--message-format", "json", "--profile", "ci", "--locked", "--lib",
                                      "--tests", "-p", "uqa-example")
        self.assertEqual(metadata.read_text(), binaries)
        status, result, capture, run = self.run_main(built_in_place=True)
        self.assertEqual(status, 0)
        self.assertEqual(result["checks"][0]["selected_cases"], 2)
        self.assertEqual(result["binaries_metadata_sha256"], runner.file_sha256(metadata))
        selection = ["--profile", "ci", "--binaries-metadata", str(metadata.resolve()),
                     "--tool-config-file", f"uqa-performance:{(directory / 'selection.toml').resolve()}"]
        self.assertEqual(capture.call_args_list[3:], [
            mock.call("cargo", "nextest", "list", "--message-format", "json", *selection,
                      "-E", "binary_id(=uqa-example)", timeout=120)
        ])
        run.assert_called_once_with(["cargo", "nextest", "run", *selection], cwd=self.root, check=True)

    def test_discovery_owns_one_deadline_per_executable_and_preserves_every_case(self):
        meta = self.root / "binaries-metadata.json"
        binaries = {key: {"binary-id": key} for key in ("uqa-example", "uqa-example::integration", "uqa-other")}
        build = {"target-directory": str(self.root)}
        meta.write_text(json.dumps({"rust-build-meta": build, "rust-binaries": binaries}))
        suites = {
            "uqa-example": {**self.suite, **binaries["uqa-example"]},
            "uqa-example::integration": {**binaries["uqa-example::integration"], "package-name": "uqa-example",
                                         "kind": "test", "status": "skipped-default-filter", "testcases": {}},
            "uqa-other": {**self.suite, **binaries["uqa-other"], "package-name": "uqa-other"},
        }

        def listing(key):
            found = {k: {"status": "skipped"} for k in binaries}
            found[key] = suites[key]
            return {"rust-build-meta": build, "rust-suites": found, "test-count": len(suites[key]["testcases"])}

        responses = [listing(key) for key in binaries]
        checks = [self.check, {**self.check, "package": "uqa-other"}]
        args = ["--binaries-metadata", str(meta)]
        with mock.patch.object(runner, "capture", side_effect=list(map(json.dumps, responses))) as capture:
            inventory = runner.discover_in_place(meta, args)
        self.assertEqual(capture.call_args_list, [
            mock.call("cargo", "nextest", "list", "--message-format", "json", *args,
                      "-E", f"binary_id(={key})", timeout=120) for key in binaries
        ])
        self.assertEqual(inventory["rust-suites"], suites)
        self.assertEqual(inventory["test-count"], sum(response["test-count"] for response in responses))
        self.assertEqual(len(runner.verify_selection(checks, inventory)), len(checks))

        with mock.patch.object(runner, "capture", side_effect=[
                json.dumps(responses[0]), subprocess.TimeoutExpired(["cargo"], 120)]) as capture:
            with self.assertRaises(subprocess.TimeoutExpired):
                runner.discover_in_place(meta, args)
            self.assertEqual(capture.call_count, 2)

        for change in ("build", "binary", "foreign", "missing"):
            first = copy.deepcopy(responses[0])
            if change == "build":
                first["rust-build-meta"] = {}
            elif change == "binary":
                first["rust-suites"]["uqa-example"]["binary-id"] = "other"
            elif change == "foreign":
                first["rust-suites"]["uqa-other"] = suites["uqa-other"]
            else:
                del first["rust-suites"]["uqa-other"]
            with self.subTest(change=change), mock.patch.object(runner, "capture", return_value=json.dumps(first)):
                with self.assertRaises(ValueError):
                    runner.discover_in_place(meta, args)

    def test_in_place_failure_cannot_reuse_stale_binaries_or_compile_during_discovery(self):
        directory = self.root / "run-output"
        directory.mkdir()
        metadata = directory / "binaries-metadata.json"
        metadata.write_text("stale metadata")
        with mock.patch.object(runner, "capture", side_effect=subprocess.CalledProcessError(1, ["cargo"])):
            with self.assertRaises(subprocess.CalledProcessError):
                runner.build_in_place(directory, runner.build_arguments([self.check]))
        self.assertFalse(metadata.exists())
        status, result, capture, run = self.run_main(built_in_place=True)
        self.assertEqual(status, 1)
        self.assertEqual(result["stage"], "build identity")
        self.assertEqual(len(capture.call_args_list), 3)
        run.assert_not_called()

    def test_test_process_failure_stays_failed_and_retains_summary(self):
        status, result, _, _ = self.run_main(failure=subprocess.CalledProcessError(100, ["cargo", "nextest", "run"]))
        self.assertEqual(status, 1)
        self.assertEqual(result["status"], "failed")
        self.assertIn("100", result["error"])

    def test_archived_run_verifies_exact_cases_and_retains_test_failure(self):
        archive = self.root / "tests.tar.zst"
        status, result, capture, run = self.run_main(
            archive=archive, failure=subprocess.CalledProcessError(100, ["cargo", "nextest", "run"]),
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["checks"][0]["selected_cases"], 2)
        selection_file = self.root / "run-output/selection.toml"
        self.assertEqual(selection_file.read_text(), runner.selection_config([self.check]))
        prepared_build = self.root / "target/nextest"
        self.assertEqual(list(capture.call_args.args[5:]), runner.arguments([self.check], selection_file, prepared_build))
        self.assertEqual(run.call_args.args[0][3:], runner.arguments([self.check], selection_file, prepared_build))
        self.assertIn("100", result["error"])
        self.assertEqual(capture.call_args.kwargs["timeout"], 120)

    def test_archive_extraction_has_its_own_deadline_and_does_not_discover_cases(self):
        archive = self.root / "tests.tar.zst"
        status, result, capture, run = self.run_main(archive=archive)
        self.assertEqual(status, 0)
        extraction = capture.call_args_list[3]
        self.assertEqual(extraction.args, (
            "cargo", "nextest", "list", "--list-type", "binaries-only", "--message-format", "json",
            "--archive-file", str(archive.resolve()), "--extract-to", str(self.root),
            "--extract-overwrite", "--workspace-remap", str(self.root),
        ))
        self.assertEqual(extraction.kwargs["timeout"], 600)
        self.assertEqual(capture.call_args_list[4].kwargs["timeout"], 120)
        self.assertNotIn("--archive-file", capture.call_args_list[4].args)
        self.assertNotIn("--archive-file", run.call_args.args[0])
        self.assertEqual(result["stage"], "completed")

    def test_archive_extraction_failure_cannot_discover_or_execute_stale_binaries(self):
        for failure in [subprocess.TimeoutExpired(["cargo", "nextest", "list"], 600), subprocess.CalledProcessError(2, ["cargo", "nextest", "list"])]:
            with self.subTest(failure=type(failure).__name__):
                status, result, capture, run = self.run_main(
                    archive=self.root / "tests.tar.zst", extraction_failure=failure,
                )
                self.assertEqual(status, 1)
                self.assertEqual(result["stage"], "extraction")
                self.assertEqual(capture.call_count, 4)
                self.assertFalse((self.root / "run-output/test-inventory.json").exists())
                run.assert_not_called()

    def test_archived_run_rejects_missing_provider_cases_before_execution(self):
        status, result, _, run = self.run_main(
            archive=self.root / "tests.tar.zst", listing={"rust-suites": {}},
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["status"], "failed")
        run.assert_not_called()

    def test_selection_failure_never_runs_a_partial_suite(self):
        status, result, _, run = self.run_main(listing={"rust-suites": {}})
        self.assertEqual(status, 1)
        self.assertEqual(result["status"], "failed")
        run.assert_not_called()

    def test_selection_configuration_failure_cannot_retain_stale_test_results(self):
        with mock.patch.object(runner, "selection_config", side_effect=OSError("selection unavailable")):
            status, result, capture, run = self.run_main()
        self.assertEqual(status, 1)
        self.assertEqual(result["stage"], "discovery")
        self.assertIn("selection unavailable", result["error"])
        self.assertEqual(capture.call_count, 3)
        self.assertFalse((self.root / "run-output/test-inventory.json").exists())
        run.assert_not_called()

    def test_discovery_timeout_retains_failed_report_and_does_not_run_tests(self):
        status, result, _, run = self.run_main(
            archive=self.root / "tests.tar.zst",
            listing_failure=subprocess.TimeoutExpired(["cargo", "nextest", "list"], 120),
        )
        self.assertEqual(status, 1)
        self.assertEqual(result["status"], "failed")
        self.assertEqual(result["stage"], "discovery")
        self.assertIn("timed out", result["error"])
        self.assertFalse((self.root / "run-output/test-inventory.json").exists())
        run.assert_not_called()

    def test_discovery_interruption_retains_failed_report_and_does_not_run_tests(self):
        for failure, name in [(KeyboardInterrupt(), "SIGINT"), (InterruptedError("discovery interrupted by SIGTERM"), "SIGTERM")]:
            with self.subTest(signal=name):
                status, result, _, run = self.run_main(
                    archive=self.root / "tests.tar.zst", listing_failure=failure,
                )
                self.assertEqual(status, 1)
                self.assertEqual(result["status"], "failed")
                self.assertEqual(result["stage"], "discovery")
                self.assertIn(name, result["error"])
                self.assertFalse((self.root / "run-output/test-inventory.json").exists())
                run.assert_not_called()

    def test_bounded_capture_preserves_output_and_nonzero_exit(self):
        self.assertEqual(runner.capture(sys.executable, "-c", "print('exact inventory')", timeout=5), "exact inventory")
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            runner.capture(sys.executable, "-c", "print('failed inventory'); raise SystemExit(7)", timeout=5)
        self.assertEqual(failure.exception.returncode, 7)
        self.assertEqual(failure.exception.output, "failed inventory")

    @unittest.skipUnless(os.name == "posix", "process groups require POSIX")
    def test_interrupted_listing_cleans_up_its_process_group(self):
        process = mock.Mock(pid=42)
        process.wait.side_effect = [KeyboardInterrupt(), None]
        with mock.patch.object(runner.subprocess, "Popen", return_value=process), mock.patch.object(runner.os, "killpg") as kill:
            with self.assertRaises(KeyboardInterrupt):
                runner.capture("cargo", "nextest", "list", timeout=120)
        kill.assert_called_once_with(42, signal.SIGKILL)

    @unittest.skipUnless(os.name == "posix", "process groups require POSIX")
    def test_discovery_signals_escape_wait_io_recovery(self):
        for signum in (signal.SIGINT, signal.SIGTERM):
            with self.subTest(signal=signum.name):
                previous = {s: signal.getsignal(s) for s in (signal.SIGINT, signal.SIGTERM)}
                process = mock.Mock(pid=42)

                def wait(timeout):
                    if process.wait.call_count == 1:
                        try:
                            signal.raise_signal(signum)
                        except OSError:
                            raise subprocess.TimeoutExpired(["listing"], timeout) from None

                process.wait.side_effect = wait
                with (
                    mock.patch.object(runner.subprocess, "Popen", return_value=process),
                    mock.patch.object(runner.os, "killpg") as kill,
                    mock.patch.object(runner, "report_process_group"),
                ):
                    with self.assertRaisesRegex(InterruptedError, signum.name):
                        runner.capture("listing", timeout=120)
                kill.assert_called_once_with(42, signal.SIGKILL)
                self.assertEqual(process.wait.call_count, 2)
                self.assertEqual({s: signal.getsignal(s) for s in previous}, previous)

    @unittest.skipUnless(os.name == "posix", "process groups require POSIX")
    def test_signals_stop_listing_descendants_and_restore_prior_handlers(self):
        child_script = LISTING_WITH_DESCENDANT
        for signum in (signal.SIGINT, signal.SIGTERM):
            with self.subTest(signal=signum.name), tempfile.TemporaryFile(mode="w+") as output:
                directory = self.root / signum.name
                directory.mkdir()
                script = (
                    "import importlib.util,pathlib,signal,sys\n"
                    f"spec=importlib.util.spec_from_file_location('runner', {str(ROOT / 'scripts/run-performance-checks.py')!r})\n"
                    "runner=importlib.util.module_from_spec(spec);spec.loader.exec_module(runner)\n"
                    f"runner.ROOT=pathlib.Path({str(directory)!r})\n"
                    "previous={s:signal.getsignal(s) for s in (signal.SIGINT,signal.SIGTERM)}\n"
                    "try:\n"
                    f" runner.capture(sys.executable,'-c',{child_script!r},timeout=20)\n"
                    "except InterruptedError as error:\n"
                    " assert all(signal.getsignal(s)==handler for s,handler in previous.items())\n"
                    " pathlib.Path('interruption.txt').write_text(str(error))\n"
                    " raise SystemExit(23)\n"
                )
                process = subprocess.Popen([sys.executable, "-c", script], cwd=directory, stdout=output, stderr=subprocess.STDOUT)
                try:
                    deadline = time.monotonic() + 10
                    while not (directory / "child.pid").exists() and time.monotonic() < deadline:
                        self.assertIsNone(process.poll())
                        time.sleep(0.01)
                    self.assertTrue((directory / "child.pid").exists())
                    process.send_signal(signum)
                    process.wait(timeout=10)
                    output.seek(0)
                    self.assert_processes_stopped([int((directory / name).read_text()) for name in ("parent.pid", "child.pid")])
                    self.assertEqual(process.returncode, 23, output.read())
                    self.assertIn(signum.name, (directory / "interruption.txt").read_text())
                finally:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=5)
                    parent = directory / "parent.pid"
                    if parent.exists():
                        try:
                            os.killpg(int(parent.read_text()), signal.SIGKILL)
                        except ProcessLookupError:
                            pass

    def assert_processes_stopped(self, pids):
        for pid in pids:
            deadline = time.monotonic() + 5
            while True:
                state = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], text=True, capture_output=True, timeout=1).stdout.strip()
                if not state or state.startswith("Z") or time.monotonic() >= deadline:
                    break
                time.sleep(0.01)
            self.assertTrue(not state or state.startswith("Z"), (pid, state))

    @unittest.skipUnless(os.name == "posix", "process groups require POSIX")
    def test_bounded_capture_terminates_the_listing_and_its_descendant(self):
        script = LISTING_WITH_DESCENDANT
        try:
            with self.assertRaises(subprocess.TimeoutExpired):
                runner.capture(sys.executable, "-c", script, timeout=3)
            parent = int((self.root / "parent.pid").read_text())
            child = int((self.root / "child.pid").read_text())
            self.assert_processes_stopped([parent, child])
        finally:
            parent_path = self.root / "parent.pid"
            if parent_path.exists():
                try:
                    os.killpg(int(parent_path.read_text()), signal.SIGKILL)
                except ProcessLookupError:
                    pass


if __name__ == "__main__":
    unittest.main()
