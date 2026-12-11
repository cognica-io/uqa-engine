#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import os
import pathlib
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = pathlib.Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("release_recovery", ROOT / "scripts/resolve-release-recovery.py")
RECOVERY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RECOVERY)
REPOSITORY = "cognica-io/uqa-engine"
TAG = "v0.6.4"
COMMIT = "a" * 40


def fixture():
    run = {"id": 123, "run_attempt": 1, "status": "completed", "conclusion": "failure",
           "event": "push", "path": ".github/workflows/release.yml",
           "created_at": "2026-10-08T13:00:00Z",
           "head_branch": TAG, "head_sha": COMMIT,
           "head_repository": {"full_name": REPOSITORY}}
    jobs = [{"name": name, "conclusion": "success"} for name in sorted(RECOVERY.BUILD_JOBS)]
    artifacts = [{"name": name, "expired": False, "workflow_run": {"id": 123, "head_sha": COMMIT}}
                 for name in sorted(RECOVERY.PACKAGE_ARTIFACTS | {f"release-benchmarks-{TAG}-123-1"})]
    return run, jobs, artifacts


class RecoverySourceTest(unittest.TestCase):
    def test_historical_release_still_requires_its_original_macos_intel_inventory(self):
        run, jobs, artifacts = fixture()
        tag = "v0.6.3"
        run["head_branch"] = tag
        for artifact in artifacts:
            artifact["name"] = artifact["name"].replace(TAG, tag)
        with self.assertRaisesRegex(ValueError, "must have passed"):
            RECOVERY.validate(run, tag, COMMIT, REPOSITORY, jobs, artifacts)
        jobs += [{"name": name, "conclusion": "success"} for name in
                 ("python / macos x86_64", "javascript packages / node macos x86_64")]
        for name in ("python-wheel-x86_64-apple-darwin", "node-addon-x86_64-apple-darwin"):
            with self.assertRaisesRegex(ValueError, "missing"):
                RECOVERY.validate(run, tag, COMMIT, REPOSITORY, jobs, artifacts)
            artifacts.append({"name": name, "expired": False,
                              "workflow_run": {"id": 123, "head_sha": COMMIT}})
        RECOVERY.validate(run, tag, COMMIT, REPOSITORY, jobs, artifacts)
        jobs[-2].update(conclusion="failure", steps=[
            *({"name": name, "conclusion": "success"} for name in RECOVERY.WHEEL_CHECKS),
            {"name": "Run actions/upload-artifact@v4", "conclusion": "failure"},
        ])
        with self.assertRaisesRegex(ValueError, "must have passed"):
            RECOVERY.validate(run, tag, COMMIT, REPOSITORY, jobs, artifacts, allow_python_repair=True)

    def test_c_release_requires_every_successful_target_and_original_artifact(self):
        run, jobs, artifacts = fixture()
        c_jobs = [{"name": name, "conclusion": "success"} for name in sorted(RECOVERY.C_BUILD_JOBS)]
        c_artifacts = [{"name": "c-bindings-" + target, "expired": False,
                        "workflow_run": {"id": 123, "head_sha": COMMIT}}
                       for target in RECOVERY.C_TARGETS]
        RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs + c_jobs, artifacts + c_artifacts)
        for index in range(len(c_jobs)):
            for conclusion in ("failure", "skipped", "cancelled", None):
                changed = copy.deepcopy(c_jobs)
                changed[index]["conclusion"] = conclusion
                with self.assertRaises(ValueError):
                    RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs + changed, artifacts + c_artifacts)
            with self.assertRaises(ValueError):
                RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs + c_jobs[:index] + c_jobs[index+1:], artifacts + c_artifacts)
        for index in range(len(c_artifacts)):
            with self.assertRaises(ValueError):
                RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs + c_jobs, artifacts + c_artifacts[:index] + c_artifacts[index+1:])
            for replacement in ({"expired": True}, {"workflow_run": {"id": 123, "head_sha": "b" * 40}}):
                changed = copy.deepcopy(c_artifacts)
                changed[index].update(replacement)
                with self.assertRaises(ValueError):
                    RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs + c_jobs, artifacts + changed)

    def test_cli_enabled_release_requires_all_supported_unexpired_original_archives(self):
        run, jobs, artifacts = fixture()
        jobs[0]["steps"] = [{"name": "Build and verify usql release archive", "conclusion": "success"}]
        with self.assertRaisesRegex(ValueError, "missing"):
            RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, artifacts)
        cli = [{"name": "usql-" + target, "expired": False, "workflow_run": {"id": 123, "head_sha": COMMIT}}
               for target in RECOVERY.TARGETS]
        RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, artifacts + cli)
        for index in range(len(cli)):
            changed = copy.deepcopy(cli)
            changed[index]["expired"] = True
            with self.assertRaisesRegex(ValueError, "missing"):
                RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, artifacts + changed)

    def test_only_complete_successful_original_builds_qualify(self):
        run, jobs, artifacts = fixture()
        RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, artifacts)
        for index in range(len(jobs)):
            for conclusion in ("failure", "skipped", "cancelled", None):
                with self.subTest(job=jobs[index]["name"], conclusion=conclusion):
                    changed = copy.deepcopy(jobs)
                    changed[index]["conclusion"] = conclusion
                    with self.assertRaisesRegex(ValueError, "must have passed"):
                        RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, changed, artifacts)

    def test_missing_and_new_failed_builds_are_not_omitted(self):
        run, jobs, artifacts = fixture()
        for changed in (jobs[1:], jobs + [{"name": "python / future platform", "conclusion": "failure"}]):
            with self.assertRaises(ValueError):
                RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, changed, artifacts)

    def test_origin_must_match_the_same_repository_tag_and_commit(self):
        run, jobs, artifacts = fixture()
        for key, value in (("status", "in_progress"), ("conclusion", "success"),
                           ("event", "pull_request"), ("path", ".github/workflows/other.yml"),
                           ("head_branch", "main"), ("head_sha", "b" * 40),
                           ("head_repository", {"full_name": "other/repository"})):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "does not qualify"):
                RECOVERY.validate({**run, key: value}, TAG, COMMIT, REPOSITORY, jobs, artifacts)

    def test_every_artifact_must_be_unexpired_and_from_the_original_run(self):
        run, jobs, artifacts = fixture()
        for index in range(len(artifacts)):
            for replacement in (None, {**artifacts[index], "expired": True},
                                {**artifacts[index], "workflow_run": {"id": 456, "head_sha": COMMIT}},
                                {**artifacts[index], "workflow_run": {"id": 123, "head_sha": "b" * 40}}):
                changed = artifacts[:index] + artifacts[index + 1:]
                if replacement:
                    changed.append(replacement)
                with self.subTest(artifact=artifacts[index]["name"]), self.assertRaisesRegex(ValueError, "artifacts"):
                    RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, changed)

    def test_inventory_pagination_keeps_late_failures(self):
        with mock.patch.object(RECOVERY, "api", side_effect=[
            {"total_count": 2, "jobs": [{"conclusion": "success"}]},
            {"total_count": 2, "jobs": [{"conclusion": "failure"}]},
        ]):
            self.assertEqual(RECOVERY.pages("jobs", "jobs")[-1]["conclusion"], "failure")
        with mock.patch.object(RECOVERY, "api", return_value={"total_count": 1, "jobs": []}):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                RECOVERY.pages("jobs", "jobs")

    def test_main_resolves_the_immutable_annotated_tag_and_keeps_original_artifacts(self):
        run, jobs, artifacts = fixture()
        with tempfile.TemporaryDirectory() as temporary:
            output = pathlib.Path(temporary) / "output"
            with mock.patch.dict(os.environ, {"GITHUB_REPOSITORY": REPOSITORY, "GITHUB_OUTPUT": str(output)}), \
                 mock.patch.object(RECOVERY.pathlib.Path, "read_text", return_value='version = "0.6.4"\n'), \
                 mock.patch.object(RECOVERY, "publication_complete", return_value=False), \
                 mock.patch.object(RECOVERY, "pages", side_effect=[jobs, artifacts]), \
                 mock.patch.object(RECOVERY, "api", side_effect=[
                     {"workflow_runs": [run]}, {"object": {"type": "tag", "sha": "b" * 40}},
                     {"object": {"type": "commit", "sha": COMMIT}},
                 ]) as api:
                RECOVERY.main()
            self.assertEqual(output.read_text(), f"ready=true\ntag={TAG}\ncommit={COMMIT}\nrun_id=123\npython_repair=false\nrepair_sdist=false\nrepair_matrix=[]\nretained_repair_run_id=\nrepair_directory=\n")
            self.assertIn(f"/git/tags/{'b' * 40}", api.call_args.args[0])

    def test_active_successful_absent_or_already_recovered_runs_do_not_start_publication(self):
        run, _, _ = fixture()
        for runs, completed in (([], False), ([{**run, "status": "in_progress"}], False),
                                ([{**run, "conclusion": "success"}], False), ([run], True)):
            with tempfile.TemporaryDirectory() as temporary:
                output = pathlib.Path(temporary) / "output"
                with mock.patch.dict(os.environ, {"GITHUB_REPOSITORY": REPOSITORY, "GITHUB_OUTPUT": str(output)}), \
                     mock.patch.object(RECOVERY.pathlib.Path, "read_text", return_value='version = "0.6.4"\n'), \
                     mock.patch.object(RECOVERY, "api", return_value={"workflow_runs": runs}) as api, \
                     mock.patch.object(RECOVERY, "publication_complete", return_value=completed):
                    RECOVERY.main()
                self.assertFalse(output.exists())
                api.assert_called_once()


class PythonArtifactRecoveryTest(unittest.TestCase):
    def fixture(self):
        run, jobs, artifacts = fixture()
        target = "aarch64-apple-darwin"
        job = next(job for job in jobs if job["name"] == "python / macos aarch64")
        job.update(conclusion="failure", steps=[
            *({"name": name, "conclusion": "success"} for name in RECOVERY.WHEEL_CHECKS),
            {"name": "Retain native Nori diagnostic evidence", "conclusion": "failure"},
            {"name": "Run actions/upload-artifact@v4", "conclusion": "skipped"},
        ])
        next(job for job in jobs if job["name"] == "python / minimum supported python")["conclusion"] = "skipped"
        artifacts = [item for item in artifacts if item["name"] != "python-wheel-" + target]
        return run, jobs, artifacts

    def validate(self, jobs=None, artifacts=None):
        run, original_jobs, original_artifacts = self.fixture()
        return RECOVERY.validate(run, TAG, COMMIT, REPOSITORY,
                                 jobs if jobs is not None else original_jobs,
                                 artifacts if artifacts is not None else original_artifacts,
                                 allow_python_repair=True)

    def test_failed_diagnostic_transport_rebuilds_only_the_missing_verified_wheel(self):
        self.assertEqual(self.validate(), ([RECOVERY.WHEEL_MATRIX["python / macos aarch64"]], False))
        _, _, complete = fixture()
        # The already-retained original wheel is never replaced; only minimum-Python validation remains.
        self.assertEqual(self.validate(artifacts=complete), ([], False))

    def test_failed_skipped_or_missing_product_validation_never_qualifies(self):
        _, jobs, _ = self.fixture()
        original = next(job for job in jobs if job["name"] == "python / macos aarch64")
        for name in RECOVERY.WHEEL_CHECKS:
            for conclusion in ("failure", "cancelled", "skipped", None):
                changed = copy.deepcopy(jobs)
                job = next(job for job in changed if job["name"] == original["name"])
                next(step for step in job["steps"] if step["name"] == name)["conclusion"] = conclusion
                with self.subTest(name=name, conclusion=conclusion), self.assertRaises(ValueError):
                    self.validate(jobs=changed)
            changed = copy.deepcopy(jobs)
            job = next(job for job in changed if job["name"] == original["name"])
            job["steps"] = [step for step in job["steps"] if step["name"] != name]
            with self.assertRaises(ValueError):
                self.validate(jobs=changed)

    def test_unrelated_failures_and_missing_artifacts_remain_blocking(self):
        _, jobs, artifacts = self.fixture()
        for name in ("python / minimum supported python", "python / source distribution", "javascript packages / node macos aarch64"):
            changed = copy.deepcopy(jobs)
            next(job for job in changed if job["name"] == name)["conclusion"] = "failure"
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.validate(jobs=changed)
        with self.assertRaises(ValueError):
            self.validate(jobs=jobs + [{"name": "python / new platform", "conclusion": "failure"}])
        for name in ("python-wheel-x86_64-unknown-linux-gnu", "python-sdist", "node-packages"):
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "artifacts"):
                self.validate(artifacts=[item for item in artifacts if item["name"] != name])

    def test_unknown_step_failure_is_not_an_upload_failure(self):
        _, jobs, _ = self.fixture()
        next(job for job in jobs if job["name"] == "python / macos aarch64")["steps"].append(
            {"name": "Additional product check", "conclusion": "failure"})
        with self.assertRaises(ValueError):
            self.validate(jobs=jobs)

    def test_recovered_bytes_are_bound_to_original_commit_version_and_target(self):
        matrix, _ = self.validate()
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary)
            artifact = root / ("python-wheel-" + matrix[0]["target"])
            artifact.mkdir()
            wheel = artifact / "uqa-0.6.4-cp38-abi3-macosx_11_0_arm64.whl"
            wheel.write_bytes(b"independently built wheel")
            provenance = {"commit": COMMIT, "target": matrix[0]["target"], "filename": wheel.name,
                          "sha256": hashlib.sha256(wheel.read_bytes()).hexdigest()}
            record = artifact / "recovery-provenance.json"
            record.write_text(json.dumps(provenance))
            RECOVERY.verify_repaired_artifacts(root, COMMIT, TAG, matrix)
            for key, value in (("commit", "b" * 40), ("target", "x86_64-unknown-linux-gnu"),
                               ("filename", "another.whl"), ("sha256", "0" * 64)):
                record.write_text(json.dumps({**provenance, key: value}))
                with self.subTest(key=key), self.assertRaises(ValueError):
                    RECOVERY.verify_repaired_artifacts(root, COMMIT, TAG, matrix)
            record.write_text(json.dumps(provenance))
            with self.assertRaises(ValueError):
                RECOVERY.verify_repaired_artifacts(root, COMMIT, "v0.5.2", matrix)
            wheel.write_bytes(b"changed bytes")
            with self.assertRaises(ValueError):
                RECOVERY.verify_repaired_artifacts(root, COMMIT, TAG, matrix)
            with self.assertRaises(ValueError):
                RECOVERY.verify_repaired_artifacts(root, COMMIT, TAG, [])


class SourceDistributionRecoveryTest(unittest.TestCase):
    def test_source_repair_is_independent_of_wheel_repair(self):
        run, jobs, artifacts = fixture()
        source = next(job for job in jobs if job["name"] == RECOVERY.SOURCE_JOB)
        source.update(conclusion="failure", steps=[
            {"name": "Build sdist", "conclusion": "success"},
            {"name": "Check sdist license contents", "conclusion": "failure"},
            {"name": "Validate the sdist Cargo workspace", "conclusion": "skipped"},
        ])
        missing_source = [item for item in artifacts if item["name"] != "python-sdist"]

        def plan(inventory):
            return RECOVERY.validate(run, TAG, COMMIT, REPOSITORY, jobs, inventory, allow_python_repair=True)

        self.assertEqual(plan(missing_source), (None, True))
        with self.assertRaisesRegex(ValueError, "retained original"):
            plan(artifacts)
        with self.assertRaisesRegex(ValueError, "artifacts"):
            plan([item for item in missing_source if item["name"] != "wasm-package"])
        source["steps"].append({"name": "Additional check", "conclusion": "failure"})
        with self.assertRaisesRegex(ValueError, "build must have passed"):
            plan(missing_source)
        source["steps"].pop()
        wheel = next(job for job in jobs if job["name"] == "python / macos aarch64")
        wheel.update(conclusion="failure", steps=[
            *({"name": name, "conclusion": "success"} for name in RECOVERY.WHEEL_CHECKS),
            {"name": "Retain verified wheel", "conclusion": "failure"},
        ])
        missing_both = [item for item in missing_source if item["name"] != "python-wheel-aarch64-apple-darwin"]
        self.assertEqual(plan(missing_both), ([RECOVERY.WHEEL_MATRIX[wheel["name"]]], True))

    @unittest.skipUnless(sys.version_info >= (3, 11), "the Maturin packaging job uses tomllib")
    def test_recovery_only_adds_referenced_sources_to_the_original_manifest(self):
        check_inputs = runpy.run_path(str(ROOT / "scripts/check-release-licenses.py"))["check_sdist_inputs"]
        with tempfile.TemporaryDirectory() as temporary:
            directory = pathlib.Path(temporary)
            source = directory / "source"
            source.mkdir()
            for name in ("bench.rs", "helper.rs", "other.rs"):
                (source / name).touch()
            manifest = source / "pyproject.toml"
            recipe = directory / "pyproject.toml"
            original = '[project]\nname = "example"\n[tool.maturin]\ninclude = ["bench.rs", {path="helper.rs", format="wheel"}]\n'
            corrected = original.replace('format="wheel"', 'format=["sdist", "wheel"]')
            required = {"bench.rs", "helper.rs"}
            manifest.write_text(original)
            with self.assertRaisesRegex(RuntimeError, "helper.rs"):
                check_inputs(source, required)
            for invalid in (corrected.replace("example", "changed"), original,
                            corrected.replace('["sdist", "wheel"]', '"sdist"'),
                            corrected.replace('"bench.rs"', '"other.rs"'),
                            corrected.replace('"bench.rs"', '"*.rs"')):
                recipe.write_text(invalid)
                with self.subTest(recipe=invalid), self.assertRaises(RuntimeError):
                    check_inputs(source, required, recipe)
                self.assertEqual(manifest.read_text(), original)
            recipe.write_text(corrected)
            check_inputs(source, required, recipe)
            self.assertEqual(manifest.read_text(), corrected)
            check_inputs(source, required)


class RetainedRepairTest(unittest.TestCase):
    def fixture(self):
        source, _, _ = fixture()
        run = {**source, "id": 456, "path": ".github/workflows/release-recovery.yml",
               "head_branch": "main", "head_sha": "b" * 40, "created_at": "2026-10-08T14:00:00Z"}
        matrix = [RECOVERY.WHEEL_MATRIX["python / macos aarch64"]]
        jobs = [
            {"name": "resolve", "conclusion": "success"},
            {"name": "repair Python artifacts / minimum supported python", "conclusion": "success"},
            {"name": "repair Python artifacts / macos aarch64", "conclusion": "success", "steps": [
                {"name": name, "conclusion": "success"}
                for name in RECOVERY.WHEEL_CHECKS | {"Record recovered wheel provenance", "Retain verified wheel"}
            ]},
            {"name": "verify recovered artifacts", "conclusion": "failure"},
        ]
        artifacts = [{"name": "python-wheel-aarch64-apple-darwin", "expired": False,
                      "workflow_run": {"id": 456, "head_sha": run["head_sha"]}}]
        return run, source, matrix, jobs, artifacts

    def test_later_publication_failure_does_not_require_rebuilding_verified_wheels(self):
        run, source, matrix, jobs, artifacts = self.fixture()
        self.assertTrue(RECOVERY.reusable_repair(run, source, REPOSITORY, matrix, jobs, artifacts))
        with mock.patch.object(RECOVERY, "pages", side_effect=[[run], jobs, artifacts]):
            self.assertEqual(RECOVERY.previous_repair(REPOSITORY, source, matrix), 456)
        with mock.patch.object(RECOVERY, "pages") as pages:
            self.assertIsNone(RECOVERY.previous_repair(REPOSITORY, source, []))
            self.assertIsNone(RECOVERY.previous_repair(REPOSITORY, source, None))
            pages.assert_not_called()

    def test_only_completed_main_recovery_runs_after_the_original_release_qualify(self):
        run, source, matrix, jobs, artifacts = self.fixture()
        for key, value in (("status", "in_progress"), ("conclusion", "cancelled"),
                           ("event", "pull_request"), ("path", ".github/workflows/other.yml"),
                           ("head_branch", "feature/release"), ("created_at", "2026-10-07T14:00:00Z"),
                           ("head_repository", {"full_name": "other/repository"})):
            with self.subTest(key=key):
                self.assertFalse(RECOVERY.reusable_repair({**run, key: value}, source, REPOSITORY, matrix, jobs, artifacts))

    def test_all_build_checks_minimum_python_and_provenance_recording_must_pass(self):
        run, source, matrix, jobs, artifacts = self.fixture()
        for index in range(3):
            for conclusion in ("failure", "skipped", "cancelled", None):
                changed = copy.deepcopy(jobs)
                changed[index]["conclusion"] = conclusion
                with self.subTest(job=index, conclusion=conclusion):
                    self.assertFalse(RECOVERY.reusable_repair(run, source, REPOSITORY, matrix, changed, artifacts))
        for index in range(len(jobs[2]["steps"])):
            changed = copy.deepcopy(jobs)
            changed[2]["steps"].pop(index)
            self.assertFalse(RECOVERY.reusable_repair(run, source, REPOSITORY, matrix, changed, artifacts))
        self.assertFalse(RECOVERY.reusable_repair(run, source, REPOSITORY, matrix, jobs + [jobs[0]], artifacts))

    def test_missing_expired_wrong_source_and_extra_wheels_cannot_replace_original_artifacts(self):
        run, source, matrix, jobs, artifacts = self.fixture()
        for changed in ([], artifacts * 2, [{**artifacts[0], "expired": True}],
                        [{**artifacts[0], "workflow_run": {"id": 789, "head_sha": run["head_sha"]}}],
                        [{**artifacts[0], "workflow_run": {"id": 456, "head_sha": COMMIT}}],
                        artifacts + [{**artifacts[0], "name": "python-wheel-x86_64-unknown-linux-gnu"}]):
            with self.subTest(artifacts=changed):
                self.assertFalse(RECOVERY.reusable_repair(run, source, REPOSITORY, matrix, jobs, changed))

    def test_resolver_reuses_previous_run_without_requesting_a_new_python_build(self):
        source, jobs, artifacts = PythonArtifactRecoveryTest().fixture()
        with tempfile.TemporaryDirectory() as temporary:
            output = pathlib.Path(temporary) / "output"
            with mock.patch.dict(os.environ, {"GITHUB_REPOSITORY": REPOSITORY, "GITHUB_OUTPUT": str(output)}), \
                 mock.patch.object(RECOVERY.pathlib.Path, "read_text", return_value='version = "0.6.4"\n'), \
                 mock.patch.object(RECOVERY, "publication_complete", return_value=False), \
                 mock.patch.object(RECOVERY, "previous_repair", return_value=456), \
                 mock.patch.object(RECOVERY, "pages", side_effect=[jobs, artifacts]), \
                 mock.patch.object(RECOVERY, "api", side_effect=[
                     {"workflow_runs": [source]}, {"object": {"type": "commit", "sha": COMMIT}},
                 ]):
                RECOVERY.main()
            values = dict(line.split("=", 1) for line in output.read_text().splitlines())
            self.assertEqual(values["python_repair"], "false")
            self.assertEqual(values["retained_repair_run_id"], "456")
            self.assertEqual(values["repair_directory"], "python-wheel-aarch64-apple-darwin")
            self.assertEqual(json.loads(values["repair_matrix"]), [RECOVERY.WHEEL_MATRIX["python / macos aarch64"]])

    def test_single_and_multiple_download_layouts_preserve_artifact_inventory(self):
        matrices = list(RECOVERY.WHEEL_MATRIX.values())
        for count in (0, 1, 2, 5):
            matrix = matrices[:count]
            with self.subTest(count=count), tempfile.TemporaryDirectory() as temporary:
                root = pathlib.Path(temporary)
                download_path = root / RECOVERY.repair_directory(matrix)
                for item in matrix:
                    # v8 creates artifact-named subdirectories only for multiple matches.
                    artifact = download_path if count == 1 else download_path / ("python-wheel-" + item["target"])
                    artifact.mkdir(parents=True, exist_ok=True)
                    wheel = artifact / f"uqa-0.6.4-cp38-abi3-{item['target']}.whl"
                    wheel.write_bytes(item["target"].encode())
                    (artifact / "recovery-provenance.json").write_text(json.dumps({
                        "commit": COMMIT, "target": item["target"], "filename": wheel.name,
                        "sha256": hashlib.sha256(wheel.read_bytes()).hexdigest(),
                    }))
                RECOVERY.verify_repaired_artifacts(root, COMMIT, TAG, matrix)


class CompletedPublicationTest(unittest.TestCase):
    def test_marker_requires_a_successful_publication_workflow_in_the_same_repository(self):
        release = {"body": f"notes\n<!-- uqa-release-publication:456:{TAG}:123 -->"}
        publication = {"status": "completed", "conclusion": "success",
                       "path": ".github/workflows/release-recovery.yml",
                       "head_repository": {"full_name": REPOSITORY}}
        response = subprocess.CompletedProcess([], 0, json.dumps(release), "")
        with mock.patch.object(RECOVERY.subprocess, "run", return_value=response), \
             mock.patch.object(RECOVERY, "api", return_value=publication):
            self.assertTrue(RECOVERY.publication_complete(REPOSITORY, TAG, 123))
            self.assertFalse(RECOVERY.publication_complete(REPOSITORY, TAG, 999))
            self.assertFalse(RECOVERY.publication_complete(REPOSITORY, "v0.5.2", 123))
        for key, value in (("status", "in_progress"), ("conclusion", "failure"),
                           ("path", ".github/workflows/other.yml"),
                           ("head_repository", {"full_name": "other/repository"})):
            with self.subTest(key=key), mock.patch.object(RECOVERY.subprocess, "run", return_value=response), \
                 mock.patch.object(RECOVERY, "api", return_value={**publication, key: value}):
                self.assertFalse(RECOVERY.publication_complete(REPOSITORY, TAG, 123))

    def test_only_not_found_is_an_absent_release(self):
        for status in (404, 403, 429, 500):
            response = subprocess.CompletedProcess([], 1, json.dumps({"status": str(status)}), "registry error")
            with self.subTest(status=status), mock.patch.object(RECOVERY.subprocess, "run", return_value=response):
                if status == 404:
                    self.assertFalse(RECOVERY.publication_complete(REPOSITORY, TAG, 123))
                else:
                    with self.assertRaises(RuntimeError):
                        RECOVERY.publication_complete(REPOSITORY, TAG, 123)


if __name__ == "__main__":
    unittest.main()
