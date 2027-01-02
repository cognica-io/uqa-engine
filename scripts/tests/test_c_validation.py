#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("c_validation", ROOT / "scripts/c_validation.py")
SCOPE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(SCOPE)


def workflow(kind, *, selection=False):
    jobs = "consumers native-sanitizers" if kind == "bindings" else "package"
    result = "name: C validation\non:\n  pull_request:\n    types: [ready_for_review]\npermissions:\n  contents: read\nenv:\n  CARGO_INCREMENTAL: '0'\njobs:\n"
    if selection:
        result += "  scope:\n    runs-on: ubuntu-24.04\n    steps:\n      - run: python3 scripts/c_validation.py\n\n"
    for name in jobs.split():
        result += "  " + name + ":\n"
        if selection:
            result += "    needs: scope\n    if: needs.scope.outputs.required == 'true'\n"
        result += "    runs-on: ubuntu-24.04\n    strategy:\n      matrix:\n        features: [minimal, default]\n    steps:\n      - run: cargo test --locked\n\n"
    return result.encode()


class OwnershipTests(unittest.TestCase):
    def test_engine_runtime_and_rust_tests_do_not_schedule_c_matrices(self):
        for kind in SCOPE.WORKFLOWS:
            for path in ("crates/uqa-analysis/src/tokenizer/stream.rs",
                         "crates/uqa-storage/src/mvcc/overlay.rs",
                         "crates/uqa-storage-sqlite/src/inverted_index/native.rs",
                         "crates/uqa-engine/src/session.rs",
                         "crates/uqa-core/src/value/tests.rs",
                         "crates/uqa-core/src/value/tests/rows.rs",
                         "scripts/c_validation.py", "scripts/tests/test_c_validation.py",
                         "examples/extensions/ticks/ticks.py", "examples/extensions/ticks/ticks.mjs",
                         "HISTORY.md", "docs/design/c-bindings.md"):
                with self.subTest(kind=kind, path=path):
                    self.assertFalse(SCOPE.affected(kind, path))

    def test_shared_abi_and_build_inputs_schedule_both_surfaces(self):
        for kind in SCOPE.WORKFLOWS:
            for path in ("crates/uqa-ffi/src/engine.rs", "crates/uqa-ffi/include/uqa/uqa.h",
                         "crates/uqa-ffi/src/tests/allocator.rs", "examples/c/transactions.c",
                         "examples/extensions/ticks/ticks.h", "examples/extensions/ticks/package.json",
                         "Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain", "rust-toolchain.toml",
                         "crates/uqa-pg-query/build.rs", "crates/uqa-sql/build.rs",
                         "crates/uqa-storage/Cargo.toml", ".cargo/config.toml",
                         ".github/actions/setup-python/action.yml", "scripts/c_consumer_execution.py"):
                with self.subTest(kind=kind, path=path):
                    self.assertTrue(SCOPE.affected(kind, path))

    def test_c_values_arrow_and_sanitizers_are_binding_inputs(self):
        for path in ("crates/uqa-core/src/value.rs", "crates/uqa-api/src/arrow/arrays.rs",
                     "crates/uqa-storage/src/test_support/fixtures.rs",
                     "crates/uqa-storage/src/test_support/tests.rs",
                     "crates/uqa-storage/src/test_support/tests/fixtures.rs",
                     "scripts/verify-c-clients.py", "scripts/verify-c-configurations.py",
                     "scripts/tests/test_c_consumer_execution.py",
                     "scripts/tests/test_c_configurations.py", ".github/scripts/c-sanitizer-cc.sh",
                     ".github/actions/setup-sccache/action.yml", ".github/scripts/install-pinned-tool.sh",
                     ".github/scripts/prepare-linux-sanitizer-memory.sh"):
            with self.subTest(path=path):
                self.assertTrue(SCOPE.affected("bindings", path))
                self.assertFalse(SCOPE.affected("packages", path))

    def test_distribution_and_license_inputs_schedule_packages(self):
        for path in ("scripts/build-c-bindings.py", "scripts/c-bindings-metadata.py",
                     "scripts/c-bindings-release.py", "scripts/c_bindings_licenses.py", "scripts/c_bindings_native.py",
                     "scripts/c-bindings/licenses/sources.json", "scripts/verify-c-package.py",
                     "scripts/installed_executables.py", "scripts/tests/test_c_bindings_package.py", "LICENSE", "NOTICE"):
            with self.subTest(path=path):
                self.assertTrue(SCOPE.affected("packages", path))
                self.assertFalse(SCOPE.affected("bindings", path))

    def test_package_tests_share_the_distribution_build_profile(self):
        steps = (ROOT / SCOPE.WORKFLOWS["packages"]).read_text(encoding="utf-8").split("\n      - ")
        producers = [line.split(":", 1)[1].strip() for step in steps if "scripts/build-c-bindings.py" in step
                     for line in step.splitlines() if line.strip().startswith("id:")]
        self.assertEqual(len(producers), 1, "The distribution build must expose its Cargo profile")
        tests = [line for step in steps for line in step.splitlines() if "cargo test " in line]
        self.assertTrue(tests)
        for command in tests:
            with self.subTest(command=command):
                self.assertIn("--profile '${{ steps." + producers[0] + ".outputs.cargo-profile }}'", command)
                self.assertNotIn("--release", command)

    def test_selection_wiring_does_not_change_execution_contract(self):
        for kind in SCOPE.WORKFLOWS:
            self.assertEqual(SCOPE.execution_definition(kind, workflow(kind)),
                             SCOPE.execution_definition(kind, workflow(kind, selection=True)))

    def test_commands_features_and_environments_remain_execution_inputs(self):
        for kind in SCOPE.WORKFLOWS:
            original = workflow(kind)
            expected = SCOPE.execution_definition(kind, original)
            for before, after in ((b"cargo test --locked", b"cargo test --release --locked"),
                                  (b"[minimal, default]", b"[minimal, arrow]"),
                                  (b"CARGO_INCREMENTAL: '0'", b"CARGO_INCREMENTAL: '1'"),
                                  (b"ubuntu-24.04", b"macos-26-arm64")):
                with self.subTest(kind=kind, change=after):
                    self.assertNotEqual(expected, SCOPE.execution_definition(kind, original.replace(before, after)))

    def test_unknown_workflow_shape_cannot_claim_equivalent_execution(self):
        for contents in (b"", b"name: incomplete\non:\n", b"name: missing jobs\non:\n  push:\npermissions:\n  contents: read\n"):
            with self.assertRaises(ValueError):
                SCOPE.execution_definition("bindings", contents)
        with self.assertRaises(ValueError):
            SCOPE.execution_definition("bindings", workflow("bindings").replace(b"  consumers:", b"  renamed:"))


class GitSelectionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "fixture@example.invalid")
        for kind, path in SCOPE.WORKFLOWS.items():
            self.write(path, workflow(kind))
        self.write("README.md", b"original\n")
        self.base = self.commit()

    def tearDown(self):
        self.temporary.cleanup()

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, stderr=subprocess.PIPE).decode().strip()

    def write(self, name, contents):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(contents)

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-qm", "Fixture update")
        return self.git("rev-parse", "HEAD")

    def select(self, kind="bindings", event=None, event_name="push", **kwargs):
        if event is None:
            event = {"ref": "refs/heads/main", "before": self.base}
        return SCOPE.select(self.root, kind, event, event_name, self.git("rev-parse", "HEAD"), **kwargs)

    def test_runtime_only_main_change_skips_both_matrices(self):
        self.write("crates/uqa-storage/src/mvcc/overlay.rs", b"runtime\n")
        self.commit()
        for kind in SCOPE.WORKFLOWS:
            self.assertFalse(self.select(kind)["required"])

    def test_merged_binding_source_requires_validation(self):
        self.write("crates/uqa-ffi/src/value.rs", b"binding\n")
        self.commit()
        for kind in SCOPE.WORKFLOWS:
            self.assertTrue(self.select(kind)["required"])

    def test_main_runtime_change_uses_same_ownership_selection(self):
        self.write("crates/uqa-engine/src/session.rs", b"runtime\n")
        self.commit()
        for kind in SCOPE.WORKFLOWS:
            self.assertFalse(self.select(kind, {"ref": "refs/heads/main", "before": self.base}, "push")["required"])

    def test_deleted_and_renamed_binding_inputs_cannot_disappear_from_diff(self):
        self.write("crates/uqa-ffi/include/uqa/removed.h", b"header\n")
        self.base = self.commit()
        self.git("mv", "crates/uqa-ffi/include/uqa/removed.h", "moved-header.h")
        self.commit()
        for kind in SCOPE.WORKFLOWS:
            result = self.select(kind)
            self.assertTrue(result["required"])
            self.assertIn("crates/uqa-ffi/include/uqa/removed.h", result["paths"])

    def test_unknown_missing_and_zero_bases_fail_closed(self):
        for base in (None, "", "0" * 40, "a" * 40, "not-a-revision"):
            event = {"ref": "refs/heads/main", "before": base}
            for kind in SCOPE.WORKFLOWS:
                self.assertTrue(self.select(kind, event)["required"])

    def test_pull_request_updates_do_not_select_binding_matrices(self):
        self.write("crates/uqa-ffi/src/value.rs", b"binding\n")
        self.commit()
        for action in ("opened", "synchronize", "ready_for_review"):
            event = {"action": action, "pull_request": {"draft": False, "base": {"sha": self.base}}}
            for kind in SCOPE.WORKFLOWS:
                self.assertFalse(self.select(kind, event, "pull_request")["required"])

    def test_explicit_full_calls_and_releases_require_every_configuration(self):
        for kind in SCOPE.WORKFLOWS:
            self.assertTrue(self.select(kind, {}, "workflow_call", force_all=True)["required"])
            self.assertTrue(self.select(kind, {}, "workflow_dispatch")["required"])
            self.assertTrue(self.select(kind, {"ref": "refs/tags/v1.2.3", "before": self.base}, "push")["required"])

    def test_policy_only_wiring_changes_run_policy_checks_without_recompiling_c(self):
        for kind, path in SCOPE.WORKFLOWS.items():
            self.write(path, workflow(kind, selection=True))
        self.write("scripts/c_validation.py", b"selection\n")
        self.commit()
        for kind in SCOPE.WORKFLOWS:
            self.assertFalse(self.select(kind)["required"])

    def test_scheduling_changes_do_not_rebuild_unchanged_c_artifacts(self):
        for policy in ("false", "${{ github.event_name == 'pull_request' && github.event.action == 'ready_for_review' }}"):
            for kind, path in SCOPE.WORKFLOWS.items():
                changed = workflow(kind).replace(b"env:\n", ("concurrency:\n  group: fixture\n  cancel-in-progress: " + policy + "\nenv:\n").encode())
                self.write(path, changed)
            self.commit()
            for kind in SCOPE.WORKFLOWS:
                self.assertFalse(self.select(kind)["required"])

    def test_actual_workflow_execution_changes_select_the_affected_surface(self):
        for kind, path in SCOPE.WORKFLOWS.items():
            with self.subTest(kind=kind):
                self.write(path, workflow(kind).replace(b"cargo test --locked", b"cargo test --release --locked"))
                self.commit()
                self.assertTrue(self.select(kind)["required"])

    def test_missing_workflow_history_requires_validation(self):
        self.write(SCOPE.WORKFLOWS["bindings"], b"unrecognized workflow\n")
        self.commit()
        self.assertTrue(self.select()["required"])


class WorkflowContractTests(unittest.TestCase):
    def test_binding_jobs_execute_the_matrices_from_the_configuration_runner(self):
        path = ROOT / SCOPE.WORKFLOWS["bindings"]
        jobs = json.loads(subprocess.check_output([
            "perl", "-MCPAN::Meta::YAML=LoadFile", "-MJSON::PP=encode_json", "-e",
            "print encode_json(LoadFile($ARGV[0])->{jobs})", str(path),
        ]))
        self.assertEqual(jobs["consumers"]["concurrency"], {
            "group": "c-consumers-${{ matrix.os }}-${{ matrix.os == 'macos-26-arm64' && 'shared-host' || github.run_id }}",
            "queue": "max",
        })
        self.assertNotIn("concurrency", jobs["native-sanitizers"])
        scope = jobs["scope"]
        self.assertEqual(scope["outputs"]["matrices"], "${{ steps.plan.outputs.matrices }}")
        planner = next(step for step in scope["steps"] if step.get("id") == "plan")
        self.assertEqual(planner["env"], {"C_PLATFORM": "${{ inputs.platform || 'all' }}",
                                          "C_GROUP": "${{ inputs.group || 'all' }}"})
        for job, key, arguments in (
            ("consumers", "consumers", "--group '${{ matrix.group }}' "
             "--consumer-jobs '${{ runner.os == 'macOS' && 8 || env.RUST_TEST_THREADS }}'"),
            ("native-sanitizers", "sanitizers", "--group sanitizers --configuration '${{ matrix.configuration }}'"),
        ):
            include = "${{ fromJSON(needs.scope.outputs.matrices)." + key + " }}"
            self.assertEqual(jobs[job]["strategy"]["matrix"], {"include": include})
            steps = jobs[job]["steps"]
            validation = steps[-2] if job == "consumers" else steps[-1]
            self.assertEqual(validation["run"], "python3 scripts/verify-c-configurations.py " + arguments)
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "output"
            subprocess.run(["bash", "-e", "-c", planner["run"]], cwd=ROOT, check=True,
                           env={**os.environ, "C_PLATFORM": "ubuntu-24.04", "C_GROUP": "sanitizers",
                                "GITHUB_OUTPUT": str(output)})
            name, value = output.read_text().strip().split("=", 1)
            self.assertEqual(name, "matrices")
            self.assertEqual(json.loads(value), {"consumers": [], "sanitizers": [
                {"os": "ubuntu-24.04", "configuration": "minimal"},
                {"os": "ubuntu-24.04", "configuration": "arrow-export"},
            ]})
        source = path.read_bytes()
        changed = source.replace(b'--matrix "$C_PLATFORM" "$C_GROUP"', b'--matrix all all')
        expected = SCOPE.execution_definition("bindings", source)
        self.assertNotEqual(expected, SCOPE.execution_definition("bindings", changed))
        policy_change = source.replace(b"fetch-depth: 2", b"fetch-depth: 3")
        self.assertNotEqual(source, policy_change)
        self.assertEqual(expected, SCOPE.execution_definition("bindings", policy_change))

    def test_scopes_gate_all_heavy_jobs_and_full_callers_are_preserved(self):
        for kind, path in SCOPE.WORKFLOWS.items():
            source = (ROOT / path).read_text()
            self.assertIn("cancel-in-progress: false", source)
            self.assertIn("force_all:\n", source)
            self.assertIn("        default: true\n", source)
            self.assertIn("C_VALIDATION_FORCE_ALL: ${{ inputs.force_all }}", source)
            self.assertIn("run: python3 scripts/c_validation.py --kind " + kind, source)
            self.assertIn("-p test_c_validation.py", source)
            self.assertEqual(source.count("    needs: scope\n"), len(SCOPE.JOBS[kind]))
            self.assertEqual(source.count("    if: needs.scope.outputs.required == 'true'"), len(SCOPE.JOBS[kind]))
            self.assertNotIn("    paths:\n", source)
            SCOPE.execution_definition(kind, source.encode())


if __name__ == "__main__":
    unittest.main()
