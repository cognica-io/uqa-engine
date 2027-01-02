#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import re
import subprocess
import tempfile
import textwrap
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "run-premerge-ci.sh"
WORKFLOW = ROOT / ".github" / "workflows" / "ci.yml"
HEAD = "a" * 40
BASE = "b" * 40


class PremergeCIWorkflowContractTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_main_push_validates_source_and_test_changes(self) -> None:
        expected_trigger = (
            "  push:\n"
            "    branches: [main]\n"
            "    paths:\n"
            "      - Cargo.toml\n"
            "      - Cargo.lock\n"
            '      - "crates/**"\n'
            '      - "examples/rust/**"\n'
            '      - "tests/**"\n'
            '      - "scripts/**"\n'
            '      - "!scripts/build-wasm.sh"\n'
            '      - "!scripts/emscripten-flags.py"\n'
            '      - "!scripts/tests/test_emscripten_flags.py"\n'
            '      - "!tests/wasm/test_uqa_wasm.mjs"\n'
            '      - "!scripts/fdw_ci.py"\n'
            '      - "!scripts/tests/test_fdw_ci.py"\n'
            '      - "!scripts/c_validation.py"\n'
            '      - "!scripts/tests/test_c_validation.py"\n'
            '      - "!scripts/installed_executables.py"\n'
            '      - "!scripts/verify-c-package.py"\n'
            '      - "!scripts/tests/test_c_bindings_package.py"\n'
            '      - "!scripts/controlled_performance_resources.py"\n'
            '      - "!scripts/performance_hardware_counters.py"\n'
            '      - "!scripts/controlled_runner_host.py"\n'
            '      - "!scripts/run-controlled-performance.py"\n'
            '      - "!scripts/run-ec2-performance.py"\n'
            '      - "!scripts/tests/test_controlled_runner.py"\n'
            '      - "!scripts/tests/test_controlled_performance_resources.py"\n'
            '      - "!scripts/tests/test_performance_hardware_counters.py"\n'
            '      - "!scripts/tests/test_premerge_ci.py"\n'
            '      - "!scripts/tests/test_registry_workflows.py"\n'
            '      - "!scripts/usql-release.py"\n'
            '      - "!scripts/usql-release/**"\n'
            '      - "!scripts/install-usql.*"\n'
            '      - "!scripts/fixtures/usql-release/**"\n'
            '      - "!scripts/tests/test_usql_release.py"\n'
            '      - "!scripts/check-release-licenses.py"\n'
            '      - "!scripts/resolve-release-recovery.py"\n'
            '      - "!scripts/tests/test_release_recovery.py"\n'
            '      - "benchmarks/**"\n'
            '      - "!benchmarks/regressions/README.md"\n'
            '      - "!benchmarks/regressions/controlled-runner.md"\n'
            '      - ".github/scripts/**"\n'
            '      - "!.github/scripts/install-manylinux-build-deps.sh"\n'
            "      - rust-toolchain.toml\n"
            '      - ".cargo/**"\n'
            "      - .github/workflows/workspace-tests.yml\n"
            "      - .github/workflows/performance-platform.yml\n"
            '      - ".github/actions/setup-nextest/**"\n'
            '      - ".github/actions/setup-sccache/**"\n'
            "      - .config/nextest.toml\n"
        )
        push_trigger = self.workflow.split("on:\n", 1)[1].split(
            "  pull_request:\n", 1
        )[0]

        self.assertEqual(push_trigger, expected_trigger)

    def test_pull_request_validation_runs_only_for_completed_batches(self) -> None:
        expected = {"ci.yml", "pr-checks.yml", "dependency-checks.yml"}
        actual = set()
        for path in (ROOT / ".github/workflows").glob("*.yml"):
            workflow = path.read_text(encoding="utf-8")
            event = re.search(r"(?m)^  pull_request:\n((?:    .*\n|\n)*)", workflow)
            if event is None:
                continue
            actual.add(path.name)
            with self.subTest(workflow=path.name):
                branches = re.search(r"(?m)^    branches: \[([^\]]+)\]$", event[1])
                self.assertIsNotNone(branches, "intermediate stacked PRs must not start CI")
                self.assertEqual({name.strip() for name in branches[1].split(",")}, {"main"})
                declared = re.search(r"(?m)^    types: \[([^\]]+)\]$", event[1])
                self.assertIsNotNone(declared, "default PR events rerun CI on every push")
                events = {name.strip() for name in declared[1].split(",")}
                self.assertEqual(events, {"ready_for_review"})
                for update in ("opened", "synchronize", "reopened", "edited", "labeled"):
                    self.assertNotIn(update, events)
        self.assertEqual(actual, expected)

    def test_rust_jobs_run_for_main_push_or_selected_dispatch(self) -> None:
        condition = (
            "if: ${{ github.event_name == 'push' || "
            "(github.event_name == 'workflow_dispatch' && inputs.run_rust) }}"
        )

        self.assertEqual(self.workflow.count(condition), 8)
        self.assertIn("(github.event_name == 'workflow_dispatch' && (inputs.run_rust || inputs.run_nori_allocations))", self.workflow)
        self.assertNotIn("if: ${{ inputs.run_rust }}", self.workflow)

    def test_pull_requests_run_repository_tests_without_product_jobs(self) -> None:
        jobs = self.workflow.split("\njobs:\n", 1)[1]
        blocks = re.split(r"(?m)^  ([a-z-]+):\n", jobs)
        for name, job in zip(blocks[1::2], blocks[2::2]):
            with self.subTest(job=name):
                if name == "gate":
                    self.assertIn("runs-on: ubuntu-24.04", job)
                    self.assertIn("if: github.event_name == 'pull_request'\n        run: python3 -m unittest discover", job)
                else:
                    predicate = re.search(r"(?m)^    if: (.*)$", job)
                    self.assertIsNotNone(predicate)
                    self.assertRegex(predicate[1], r"github.event_name == '(push|workflow_dispatch)'")
                    self.assertNotIn("pull_request", predicate[1])

    def test_native_and_browser_workflows_qualify_main_pushes(self) -> None:
        for name in ("fdw-features", "c-bindings", "c-packages", "wasm-build-checks",
                     "usql-release-checks", "http-carrier-parity", "regular-expression-checks"):
            with self.subTest(workflow=name):
                source = (WORKFLOW.parent / (name + ".yml")).read_text()
                self.assertIn("  push:\n    branches: [main]\n", source)

    def test_upstream_reference_is_required_by_the_status_gate(self) -> None:
        gate = self.workflow.split("  gate:\n", 1)[1]
        needs = gate.split("    needs: [", 1)[1].split("]", 1)[0]
        self.assertIn("upstream-regression-oracle", [name.strip() for name in needs.split(",")])
        self.assertIn("harness.py run --output target/pg18-upstream/reference", self.workflow)

    def test_paired_timing_runs_are_explicit_full_ci_jobs(self) -> None:
        full = (ROOT / ".github/workflows/full-ci.yml").read_text(encoding="utf-8")
        for job in ("nori-sql-benchmarks", "nori-cancellation-benchmarks"):
            self.assertNotIn(job, self.workflow)
            self.assertIn(f"  {job}:\n", full)
            self.assertIn(f"uses: ./.github/workflows/{job}.yml", full)
        self.assertIn("  nori-benchmark:\n", self.workflow)

    def test_nori_regeneration_and_all_reference_drivers_are_required_by_the_status_gate(self) -> None:
        gate = self.workflow.split("  gate:\n", 1)[1]
        needs = gate.split("    needs: [", 1)[1].split("]", 1)[0]
        self.assertIn("nori-reference", [name.strip() for name in needs.split(",")])
        job = self.workflow.split("  nori-reference:\n", 1)[1].split("  gate:\n", 1)[0]
        self.assertIn("regenerate_dictionary.py --platform linux/amd64", job)
        self.assertIn("export_model.py --platform linux/amd64 --offline", job)
        for driver in ["run_reference.py", "run_user_reference.py", "run_tokenizer_reference.py",
                       "run_analysis_reference.py", "run_number_reference.py", "run_generic_reference.py"]:
            self.assertIn(driver, job)
        self.assertIn("tests/parity/kuromoji/regenerate_dictionary.py --platform linux/amd64", job)
        self.assertIn("tests/parity/kuromoji/export_model.py --platform linux/amd64 --offline", job)
        self.assertIn("--output target/kuromoji-reference-model --verify-only", job)
        self.assertIn("tests/parity/kuromoji/run_tokenizer_reference.py --platform linux/amd64 --offline", job)
        self.assertNotIn("--write", job)

    def test_workspace_optimization_is_scoped_to_the_full_suites(self) -> None:
        workspace = (ROOT / ".github/workflows/workspace-tests.yml").read_text(encoding="utf-8")
        shared, jobs = workspace.split("\njobs:\n", 1)
        build = jobs.split("  build:\n", 1)[1].split("\n  linux-regression:", 1)[0]
        features = jobs.split("\n  features:\n", 1)[1].split("\n  test:", 1)[0]
        for profile in ("DEV", "TEST"):
            key = f"CARGO_PROFILE_{profile}_OPT_LEVEL"
            self.assertNotIn(key, shared)
            self.assertIn(f'{key}: "2"', build.split("\n    steps:", 1)[0])
            self.assertNotIn(key, features)
        self.assertIn("cargo test -p uqa-cli --locked --no-default-features --test integration", features)
        self.assertIn("python3 scripts/check-analyzer-feature-isolation.py", features)

    def test_workspace_shards_reuse_builds_and_preserve_other_test_surfaces(self) -> None:
        workspace = (ROOT / ".github/workflows/workspace-tests.yml").read_text(encoding="utf-8")
        self.assertIn("cargo nextest archive", workspace)
        self.assertIn("--partition slice:${{ matrix.shard }}/8", workspace)
        self.assertIn("shard: [1, 2, 3, 4, 5, 6, 7, 8]", workspace)
        shard = workspace.split("  test:\n", 1)[1]
        self.assertIn("needs: build", shard)
        self.assertIn("!cancelled() && inputs.os != 'macos-26-arm64' && needs.build.outputs.workspace-artifact-id != ''", shard)
        self.assertIn("--archive-file", shard)
        self.assertNotIn("cargo test", shard)
        self.assertIn("--workspace --locked --doc --exclude uqa-node --exclude uqa-ffi", workspace)
        archive = workspace.split("      - name: Build workspace tests once\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("CARGO_BUILD_JOBS: ${{ runner.os == 'Linux' && '1' || env.CARGO_BUILD_JOBS }}", archive)
        self.assertIn("args=(--workspace --locked)", archive)
        self.assertIn('if [[ "$RUNNER_OS" == Linux ]]; then args+=(--exclude uqa-fdw); fi', archive)
        self.assertIn('cargo nextest archive "${args[@]}"', archive)
        self.assertNotIn("--exclude uqa-node", archive)
        self.assertIn("Verify independent analyzer features", workspace)
        self.assertNotIn("--skip", workspace)
        self.assertIn("if: always()", shard)
        profile = (ROOT / ".config/nextest.toml").read_text(encoding="utf-8")
        self.assertIn("retries = 0", profile)
        self.assertIn("terminate-after = 10", profile)
        schedule = profile.split("test-group = 'native-session-schedules'", 1)[1]
        self.assertIn('threads-required = "num-test-threads"', schedule)
        self.assertNotIn('on-timeout = "pass"', profile)

    def test_linux_archive_consumers_install_the_verified_build_tool(self) -> None:
        workflows = ROOT / ".github/workflows"
        workspace = (workflows / "workspace-tests.yml").read_text(encoding="utf-8")
        build, shards = workspace.split("  test:\n", 1)
        archive, = re.findall(r"(?m)^ +export-archive: (.+)$", build)
        regression = (workflows / "performance-platform.yml").read_text(encoding="utf-8")
        for artifact, consumer in [("workspace_artifact", shards), ("regression_artifact", regression)]:
            with self.subTest(artifact=artifact):
                upload = build.split(f"        id: {artifact}\n", 1)[1].split("\n      - ", 1)[0]
                self.assertIn(archive, [line.strip() for line in upload.splitlines()])
                self.assertLess(consumer.index("uses: actions/download-artifact"), consumer.index("uses: ./.github/actions/setup-nextest"))
                self.assertEqual(re.findall(r"(?m)^ +archive-file: (.+)$", consumer), [archive])

    def test_macos_storage_limit_leaves_unrelated_test_slots_available(self) -> None:
        profile = (ROOT / ".config/nextest.toml").read_text(encoding="utf-8")
        settings, *rules = profile.split("[[profile.ci.overrides]]")
        storage, = (rule for rule in rules if "test(/^storage::/)" in rule)
        self.assertIn('platform = \'cfg(target_os = "macos")\'', storage)
        expected_filter = (
            "(binary_id(=uqa-engine::integration) & test(/^storage::/)) | "
            "(binary_id(=uqa-engine) & test(/^backup::restore::tests::explain_access::/))"
        )
        self.assertIn(f"filter = '{expected_filter}'", storage.splitlines())
        self.assertNotIn("threads-required", storage)
        group = re.search(r"(?m)^test-group = '([^']+)'$", storage)
        self.assertIsNotNone(group)
        self.assertIn(f"[test-groups.{group[1]}]\nmax-threads = 2", settings)
        exclusive, = (rule for rule in rules if "test-group = 'native-session-schedules'" in rule)
        self.assertLess(rules.index(exclusive), rules.index(storage))

        # The nextest scheduler waits for every slot at an exclusive test.
        # Put it ahead of the bounded group, leaving later slots schedulable.
        def priority(rule: str) -> int:
            # The policy suite runs on Python 3.9, before tomllib. Parse the
            # integer only after identifying the key so bad values fail.
            for line in rule.splitlines():
                key, _, value = line.partition("#")[0].partition("=")
                if key.strip() in ("priority", '"priority"', "'priority'"):
                    return int(value.strip(), 0)
            return 0

        self.assertGreater(priority(exclusive), priority(storage))
        self.assertGreater(priority(storage), 0)

        # The rewrite must obtain the whole worker before the bounded queue
        # fills up. Keep the workspace deadline and retry policy.
        rewrite_rules = [rule for rule in rules if "vacuum_full_" in rule]
        self.assertEqual(len(rewrite_rules), 1)
        rewrites = rewrite_rules[0]
        self.assertIn('platform = \'cfg(target_os = "macos")\'', rewrites)
        self.assertIn(
            "filter = 'binary_id(=uqa-engine::integration) & test(/^storage::transaction_lifecycle::.*vacuum_full_/)'",
            rewrites.splitlines(),
        )
        self.assertIn('threads-required = "num-test-threads"', rewrites.splitlines())
        self.assertGreater(priority(rewrites), priority(storage))
        self.assertLess(rules.index(rewrites), rules.index(storage))
        for setting in ("slow-timeout", "retries"):
            self.assertNotIn(setting, rewrites)

        # Large transactions share the storage group and the normal deadline.
        # Only their queue position changes relative to ordinary provider tests.
        spills, = (rule for rule in rules if "test(/^storage::large_transactions::/)" in rule)
        self.assertIn('platform = \'cfg(target_os = "macos")\'', spills)
        self.assertIn("binary_id(=uqa-engine::integration)", spills)
        self.assertLess(priority(spills), min(0, priority(storage)))
        self.assertLess(rules.index(spills), rules.index(storage))
        for setting in ("test-group", "threads-required", "slow-timeout", "retries"):
            self.assertNotIn(setting, spills)

    def test_macos_runs_complete_local_archives_before_reporting_success(self) -> None:
        workspace = (ROOT / ".github/workflows/workspace-tests.yml").read_text(encoding="utf-8")
        build = workspace.split("  build:\n", 1)[1].split("  features:\n", 1)[0]
        run = build.split("      - name: Run every macOS workspace test on its build worker\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("if: runner.os == 'macOS'", run)
        self.assertIn('NEXTEST_TEST_THREADS: "8"', run)
        self.assertIn('scripts/run-performance-checks.py --record-workspace "$RUNNER_TEMP/workspace-results"', run)
        prepare = build.split("      - name: Check macOS workspace command startup\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("if: runner.os == 'macOS'", prepare)
        self.assertIn('scripts/run-performance-checks.py --prepare-workspace "$RUNNER_TEMP/workspace-results"', prepare)
        self.assertNotIn("continue-on-error", prepare)
        self.assertLess(build.index(prepare), build.index(run))
        self.assertIn('cargo nextest run --profile ci --binaries-metadata "$RUNNER_TEMP/workspace-results/binaries-metadata.json"', run)
        self.assertNotIn("timeout-minutes:", run)
        self.assertNotIn("continue-on-error", run)
        self.assertIn("workspace-results-${{ inputs.os }}", build)
        self.assertIn("target/nextest/ci/junit.xml", build)
        artifact = build.split("      - uses: actions/upload-artifact@v4\n", 1)[1].split("      - name:", 1)[0]
        docs = build.split("      - name: Test documentation examples\n", 1)[1]
        for step in (artifact, docs):
            self.assertIn("if: ${{ !cancelled() && steps.archive.outcome == 'success' }}", step)
        self.assertNotIn("actions/download-artifact", build)
        self.assertIn('scripts/run-performance-checks.py --workspace-results "$RUNNER_TEMP/workspace-results"', build)
        self.assertIn('if [[ "$WORKSPACE_OUTCOME" == success ]]', build)
        self.assertIn("scripts/run-performance-checks.py --built-in-place", build)
        self.assertIn('if [[ "$RUNNER_OS" == macOS ]]; then\n'
                      '            python3 scripts/run-performance-checks.py --build-in-place\n'
                      '          else\n'
                      '            python3 scripts/run-performance-checks.py --build-archive', build)
        self.assertIn("!cancelled() && runner.os == 'macOS' && steps.regression_build.outcome == 'success'", build)
        self.assertIn("row_claim_contention --verify > target/performance-checks/claim-contention.json", build)
        self.assertIn("performance-checks-${{ inputs.os }}", build)
        self.assertNotIn("actions/download-artifact", build)

    def test_workspace_deadline_covers_the_same_worker_regression_steps(self) -> None:
        workspace = (ROOT / ".github/workflows/workspace-tests.yml").read_text(encoding="utf-8")
        build = workspace.split("  build:\n", 1)[1].split("  linux-regression:\n", 1)[0]
        job, steps = build.split("    steps:\n", 1)
        self.assertIn("    timeout-minutes: 300\n", job)
        self.assertLess(steps.index("name: Run every macOS workspace test"), steps.index("name: Verify macOS bounded work"))
        self.assertLess(steps.index("name: Verify macOS bounded work"), steps.index("name: Test documentation examples"))

    def test_one_macos_job_owns_workspace_and_selected_regressions(self) -> None:
        workflows = ROOT / ".github/workflows"
        workspace = (workflows / "workspace-tests.yml").read_text(encoding="utf-8")
        build = workspace.split("  build:\n", 1)[1].split("  features:\n", 1)[0]
        self.assertIn("group: workspace-tests-${{ inputs.os }}-${{ inputs.os == 'macos-26-arm64' && 'shared-host' || github.run_id }}\n      queue: max", build)
        self.assertIn("if: inputs.check-regressions", build)
        self.assertIn("uses: ./.github/actions/select-validation-inputs", build)
        self.assertIn("steps.regression.outputs.required == 'true'", build)
        self.assertIn("os: macos-26-arm64\n      check-regressions: ${{ github.event_name == 'push' }}", self.workflow)
        self.assertLess(build.index("name: Retain macOS workspace test results"), build.index("--workspace-results"))
        self.assertNotIn("self-hosted", (workflows / "performance-platform.yml").read_text())

    def test_linux_builds_the_selected_archive_on_the_workspace_worker(self) -> None:
        workflows = ROOT / ".github/workflows"
        workspace = (workflows / "workspace-tests.yml").read_text(encoding="utf-8")
        build, downstream = workspace.split("  linux-regression:\n", 1)
        archive = build.split("      - name: Build regression targets and independent-process claim fixture\n", 1)[1].split("      - name:", 1)[0]
        self.assertIn("timeout-minutes: ${{ runner.os == 'Linux' && 210 || 60 }}", build)
        self.assertIn("timeout-minutes: 60", archive)
        self.assertIn("os: ubuntu-24.04\n      check-regressions: ${{ github.event_name == 'push' }}", self.workflow)
        self.assertIn("steps.regression.outputs.required == 'true'", archive)
        self.assertIn("steps.nextest.outcome == 'success' && (runner.os == 'Linux' || steps.archive.outcome == 'success')", archive)
        self.assertIn("CARGO_BUILD_JOBS: ${{ runner.os == 'Linux' && '1' || env.CARGO_BUILD_JOBS }}", archive)
        self.assertIn('scripts/run-performance-checks.py --build-archive "$RUNNER_TEMP/uqa-performance-tests.tar.zst"', archive)
        self.assertIn("--build-claim-fixture", archive)
        self.assertIn("regression-artifact-id: ${{ steps.regression_artifact.outputs.artifact-id }}", build)
        consumer = downstream.split("  features:\n", 1)[0]
        self.assertIn("needs: build", consumer)
        self.assertIn("!cancelled() && inputs.os == 'ubuntu-24.04' && needs.build.outputs.regression-artifact-id != ''", consumer)
        call = "uses: ./.github/workflows/performance-platform.yml"
        self.assertIn(call, consumer)
        callers = [p.name for p in workflows.glob("*.yml") if call in p.read_text(encoding="utf-8")]
        self.assertEqual(callers, ["workspace-tests.yml"])
        performance = (workflows / "performance-platform.yml").read_text(encoding="utf-8")
        self.assertIn("runs-on: ubuntu-24.04", performance)
        self.assertNotIn("--build-archive", performance)
        self.assertIn('scripts/run-performance-checks.py --archive-file "$RUNNER_TEMP/uqa-performance-tests.tar.zst"', performance)
        self.assertIn('"$RUNNER_TEMP/row_claim_contention" --verify', performance)

    def test_result_uploads_follow_the_step_that_can_produce_results(self) -> None:
        workflows = ROOT / ".github/workflows"
        uploads = {
            "workspace-tests.yml": [("build", "workspace", "Retain macOS workspace test results"),
                                    ("test", "workspace", "Retain individual test results")],
            "performance-platform.yml": [("deterministic-work", "regression", "Retain regression results")],
        }
        for workflow, cases in uploads.items():
            jobs = json.loads(subprocess.check_output([
                "perl", "-MCPAN::Meta::YAML=LoadFile", "-MJSON::PP=encode_json", "-e",
                "print encode_json(LoadFile($ARGV[0])->{jobs})", str(workflows / workflow),
            ]))
            for job, owner, name in cases:
                with self.subTest(workflow=workflow, job=job, step=name):
                    steps = jobs[job]["steps"]
                    producer, = (i for i, step in enumerate(steps) if step.get("id") == owner)
                    upload, = (i for i, step in enumerate(steps) if step.get("name") == name)
                    self.assertLess(producer, upload)
                    self.assertTrue(steps[upload]["uses"].startswith("actions/upload-artifact@"))
                    self.assertEqual(steps[upload]["if"],
                                     f"always() && steps.{owner}.outcome != '' && steps.{owner}.outcome != 'skipped'")
                    self.assertEqual(steps[upload]["with"]["if-no-files-found"], "error")

    def test_self_hosted_macos_does_not_run_privileged_cache_saving(self) -> None:
        main_only = {"c-bindings.yml", "c-packages.yml", "ci.yml", "fdw-features.yml",
                     "workspace-tests.yml"}
        checked = 0
        for path in (ROOT / ".github/workflows").glob("*.yml"):
            source = path.read_text(encoding="utf-8")
            if "jobs:\n" not in source:
                continue
            for job in re.split(r"(?m)(?=^  [A-Za-z0-9_-]+:\n)", source.split("jobs:\n", 1)[1]):
                if "name: Limit shared macOS worker parallelism" not in job:
                    continue
                cache = re.search(r"(?m)^      - uses: Swatinem/rust-cache@v2\n((?:        .*\n|\n)*)", job)
                if cache is None:
                    continue
                condition = re.search(r"(?m)^          save-if: \$\{\{ (.*) \}\}$", cache[1])
                self.assertIsNotNone(condition, f"{path.name}: cache saving invokes sudo on macOS")
                checked += 1
                for operating_system in ("Linux", "Windows", "macOS"):
                    for environment in ("github-hosted", "self-hosted"):
                        for ref in ("refs/heads/main", "refs/pull/42/merge", "refs/tags/v1.2.3"):
                            expression = condition[1]
                            for key, value in (("runner.os", operating_system),
                                               ("runner.environment", environment), ("github.ref", ref)):
                                expression = expression.replace(key, repr(value))
                            expression = expression.replace("&&", "and").replace("||", "or")
                            allowed = eval(expression, {"__builtins__": {}}, {})
                            expected = not (operating_system == "macOS" and environment == "self-hosted")
                            if path.name in main_only:
                                expected = expected and ref == "refs/heads/main"
                            with self.subTest(workflow=path.name, job=job.splitlines()[0],
                                              os=operating_system, environment=environment, ref=ref):
                                self.assertIs(allowed, expected)
        self.assertEqual(checked, 12)

    def test_self_hosted_workers_use_distinct_toolchains_and_cargo_homes(self) -> None:
        scripts = []
        for path in (ROOT / ".github/workflows").glob("*.yml"):
            source = path.read_text(encoding="utf-8")
            for block in re.findall(r"(?m)^      - name: Limit shared macOS worker parallelism\n((?:        .*\n|\n)*)", source):
                self.assertIn("if: runner.os == 'macOS' && runner.environment == 'self-hosted'", block)
                script = block.split("        run: |\n", 1)[1]
                scripts.append(textwrap.dedent(script))
        self.assertEqual(len(scripts), 14)
        with tempfile.TemporaryDirectory() as temporary:
            directory = pathlib.Path(temporary)
            for index, script in enumerate(scripts):
                installations = []
                for worker in ("worker one", "worker two"):
                    output = directory / f"{index}-{worker}.env"
                    paths = directory / f"{index}-{worker}.path"
                    tools = directory / worker / "tools"
                    environment = dict(os.environ, RUNNER_TOOL_CACHE=str(tools),
                                       GITHUB_ENV=str(output), GITHUB_PATH=str(paths),
                                       RUSTUP_HOME="/host/toolchains", CARGO_HOME="/host/cargo")
                    result = subprocess.run(["bash", "-e", "-o", "pipefail", "-c", script],
                                            env=environment, capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    values = dict(line.split("=", 1) for line in output.read_text().splitlines())
                    self.assertEqual(values["RUSTUP_HOME"], str(tools / "rustup"))
                    self.assertEqual(values["CARGO_HOME"], str(tools / "cargo"))
                    self.assertEqual(paths.read_text().splitlines(), [str(tools / "cargo/bin")])
                    self.assertTrue((tools / "cargo/bin").is_dir())
                    self.assertEqual(values["CARGO_BUILD_JOBS"], "4")
                    self.assertEqual(values["RUST_TEST_THREADS"], "4")
                    self.assertEqual(values["NEXTEST_TEST_THREADS"], "4")
                    installations.append((values["RUSTUP_HOME"], values["CARGO_HOME"]))
                self.assertNotEqual(*installations)

    def test_downloaded_archive_must_match_the_original_builder_bytes(self) -> None:
        workspace = (ROOT / ".github/workflows/workspace-tests.yml").read_text(encoding="utf-8")
        self.assertIn("archive-sha256: ${{ steps.archive.outputs.sha256 }}", workspace)
        self.assertIn("UQA_TEST_ARCHIVE_SHA256: ${{ needs.build.outputs.archive-sha256 }}", workspace)
        self.assertIn("digest-mismatch: error", workspace)
        self.assertLess(workspace.index("name: Verify the downloaded test archive"),
                        workspace.index("name: Run prebuilt workspace tests"))

        def script(name: str) -> str:
            step = workspace.split(f"      - name: {name}\n", 1)[1]
            lines = step.split("        run: |\n", 1)[1].splitlines()
            commands = []
            for line in lines:
                if not line.startswith("          "):
                    break
                commands.append(line[10:])
            self.assertTrue(commands)
            return "\n".join(commands)

        fingerprint = script("Fingerprint the completed test archive")
        verify = script("Verify the downloaded test archive")
        original = b"complete test archive\x00" * 64
        with tempfile.TemporaryDirectory() as temporary:
            directory = pathlib.Path(temporary)
            archive = directory / "uqa-tests.tar.zst"
            output = directory / "builder-output"
            environment = os.environ.copy()
            environment.update(RUNNER_TEMP=temporary, GITHUB_OUTPUT=str(output))

            def run(commands: str) -> subprocess.CompletedProcess[str]:
                return subprocess.run(["bash", "-e", "-o", "pipefail", "-c", commands],
                                      env=environment, text=True, capture_output=True)

            archive.write_bytes(original)
            built = run(fingerprint)
            self.assertEqual(built.returncode, 0, built.stderr)
            expected = output.read_text().strip().removeprefix("sha256=")
            self.assertEqual(expected, hashlib.sha256(original).hexdigest())
            environment["UQA_TEST_ARCHIVE_SHA256"] = expected
            for name, content, valid in (("complete", original, True),
                                         ("truncated", original[:-1], False),
                                         ("changed", original[:-1] + b"!", False),
                                         ("missing", None, False)):
                with self.subTest(name=name):
                    if content is None:
                        archive.unlink()
                    else:
                        archive.write_bytes(content)
                    result = run(verify)
                    self.assertEqual(result.returncode == 0, valid, result.stdout + result.stderr)
            archive.write_bytes(original)
            environment["UQA_TEST_ARCHIVE_SHA256"] = ""
            self.assertNotEqual(run(verify).returncode, 0)
            archive.unlink()
            self.assertNotEqual(run(fingerprint).returncode, 0)


    def test_temporary_tag_caches_are_restore_only(self) -> None:
        cache_step = (
            "      - uses: Swatinem/rust-cache@v2\n"
            "        with:\n"
            "          cache-bin: false\n"
            "          cache-targets: true\n"
            "          save-if: ${{ github.ref == 'refs/heads/main' }}\n"
        )

        cache_count = self.workflow.count("      - uses: Swatinem/rust-cache@v2\n")
        self.assertGreater(cache_count, 0)
        hosted_cache_step = cache_step.replace(
            "github.ref == 'refs/heads/main'",
            "(runner.os != 'macOS' || runner.environment != 'self-hosted') && "
            "github.ref == 'refs/heads/main'",
        )
        self.assertEqual(self.workflow.count(cache_step) + self.workflow.count(hosted_cache_step), cache_count)


class PremergeCITest(unittest.TestCase):
    def run_script(
        self,
        *arguments: str,
        remote_head: str = HEAD,
        existing_run_state: str = "",
        branch_advanced: bool = False,
        dirty_state: str = "",
        base_available: bool = True,
        changed_files: tuple[str, ...] = (
            "crates/uqa-engine/src/lib.rs",
            "crates/uqa-node/src/lib.rs",
            "crates/uqa-python/src/lib.rs",
        ),
    ) -> tuple[subprocess.CompletedProcess[str], list[str], list[str]]:
        with tempfile.TemporaryDirectory() as temporary:
            temporary_path = pathlib.Path(temporary)
            bin_path = temporary_path / "bin"
            bin_path.mkdir()
            gh_log_path = temporary_path / "gh.log"
            git_log_path = temporary_path / "git.log"
            fetch_marker_path = temporary_path / "base-fetched"
            self.write_executable(
                bin_path / "git",
                """
                #!/usr/bin/env bash
                set -euo pipefail
                case "$1" in
                  symbolic-ref)
                    echo "fix/premerge-ci"
                    ;;
                  diff)
                    if [[ "$UQA_TEST_DIRTY_STATE" == "working" && "$*" == "diff --quiet" ]]; then
                      exit 1
                    fi
                    if [[ "$UQA_TEST_DIRTY_STATE" == "cached" && "$*" == "diff --cached --quiet" ]]; then
                      exit 1
                    fi
                    if [[ "$*" == *"--name-only"* ]]; then
                      printf '%s\n' "$UQA_TEST_CHANGED_FILES"
                    fi
                    exit 0
                    ;;
                  cat-file)
                    if [[ "$UQA_TEST_BASE_AVAILABLE" == "1" || -e "$UQA_TEST_FETCH_MARKER" ]]; then
                      exit 0
                    fi
                    exit 1
                    ;;
                  fetch)
                    echo "$*" >> "$UQA_TEST_GIT_LOG"
                    : > "$UQA_TEST_FETCH_MARKER"
                    ;;
                  rev-parse)
                    echo "$UQA_TEST_LOCAL_HEAD"
                    ;;
                  push)
                    echo "$*" >> "$UQA_TEST_GIT_LOG"
                    ;;
                  *)
                    echo "unexpected git invocation: $*" >&2
                    exit 2
                    ;;
                esac
                """,
            )
            self.write_executable(
                bin_path / "gh",
                """
                #!/usr/bin/env bash
                set -euo pipefail
                if [[ "$1 $2" == "pr view" ]]; then
                  printf 'OPEN\tfalse\t14\tmain\t%s\tfix/premerge-ci\t%s\thttps://example.test/pr/14\n' \
                    "$UQA_TEST_BASE" "$UQA_TEST_REMOTE_HEAD"
                elif [[ "$1 $2" == "run list" ]]; then
                  [[ "$*" == *"--json url,status,conclusion"* ]] || exit 4
                  case "$UQA_TEST_EXISTING_RUN_STATE" in
                    success|in_progress) echo "https://example.test/run/1" ;;
                    failure_then_success)
                      if [[ "$*" == *"--limit 100"* && "$*" == *"[.[] | select"* ]]; then
                        echo "https://example.test/run/older-success"
                      fi
                      ;;
                  esac
                elif [[ "$1 $2" == "workflow run" ]]; then
                  if [[ "$UQA_TEST_BRANCH_ADVANCED" == "1" && "$*" == *"--ref fix/premerge-ci"* ]]; then
                    echo "mutable branch ref used after branch advance" >&2
                    exit 3
                  fi
                  echo "$*" >> "$UQA_TEST_GH_LOG"
                else
                  echo "unexpected gh invocation: $*" >&2
                  exit 2
                fi
                """,
            )
            environment = os.environ.copy()
            environment.update(
                {
                    "PATH": f"{bin_path}:{environment['PATH']}",
                    "UQA_TEST_BASE": BASE,
                    "UQA_TEST_BASE_AVAILABLE": "1" if base_available else "0",
                    "UQA_TEST_BRANCH_ADVANCED": "1" if branch_advanced else "0",
                    "UQA_TEST_CHANGED_FILES": "\n".join(changed_files),
                    "UQA_TEST_DIRTY_STATE": dirty_state,
                    "UQA_TEST_EXISTING_RUN_STATE": existing_run_state,
                    "UQA_TEST_FETCH_MARKER": str(fetch_marker_path),
                    "UQA_TEST_GH_LOG": str(gh_log_path),
                    "UQA_TEST_GIT_LOG": str(git_log_path),
                    "UQA_TEST_LOCAL_HEAD": HEAD,
                    "UQA_TEST_REMOTE_HEAD": remote_head,
                }
            )
            result = subprocess.run(
                ["bash", str(SCRIPT), *arguments],
                cwd=ROOT,
                env=environment,
                capture_output=True,
                text=True,
                check=False,
            )
            gh_invocations = (
                gh_log_path.read_text(encoding="utf-8").splitlines()
                if gh_log_path.exists()
                else []
            )
            git_invocations = (
                git_log_path.read_text(encoding="utf-8").splitlines()
                if git_log_path.exists()
                else []
            )
            return result, gh_invocations, git_invocations

    @staticmethod
    def write_executable(path: pathlib.Path, body: str) -> None:
        path.write_text(textwrap.dedent(body).lstrip(), encoding="utf-8")
        path.chmod(0o755)

    def test_dispatches_all_suites_for_exact_pull_request_head(self) -> None:
        result, gh_invocations, git_invocations = self.run_script()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(git_invocations), 2)
        create_ref = git_invocations[0].split()[2]
        self.assertTrue(
            create_ref.startswith(
                f"{HEAD}:refs/tags/uqa-premerge/pr-14-{HEAD[:12]}-"
            ),
            create_ref,
        )
        tag = create_ref.split(":refs/tags/", 1)[1]
        self.assertEqual(git_invocations[1], f"push origin :refs/tags/{tag}")
        self.assertEqual(
            gh_invocations,
            [
                f"workflow run ci.yml --ref {tag} -f run_rust=true",
                f"workflow run javascript-bindings.yml --ref {tag}",
                f"workflow run python-wheels.yml --ref {tag}",
            ],
        )

    def test_rust_runtime_change_runs_binding_suites(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            changed_files=("crates/uqa-engine/src/lib.rs",)
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            tuple(invocation.split()[2] for invocation in gh_invocations),
            ("ci.yml", "javascript-bindings.yml", "python-wheels.yml"),
        )
        self.assertIn("-f run_rust=true", gh_invocations[0])
        self.assertEqual(len(git_invocations), 2)

    def test_prose_change_skips_expensive_suites(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            changed_files=("CONTRIBUTING.md",)
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(gh_invocations), 1)
        self.assertIn("workflow run ci.yml", gh_invocations[0])
        self.assertIn("-f run_rust=false", gh_invocations[0])
        self.assertEqual(len(git_invocations), 2)

    def test_each_continued_pattern_selects_its_suite(self) -> None:
        cases = (
            ("benchmarks/tpch/README.md", ("ci.yml",), "true"),
            ("examples/python/basic.py", ("ci.yml", "python-wheels.yml"), "false"),
            (
                "examples/node/basic.mjs",
                ("ci.yml", "javascript-bindings.yml"),
                "false",
            ),
            (".github/workflows/ci.yml", ("ci.yml",), "true"),
            (".github/workflows/workspace-tests.yml", ("ci.yml",), "true"),
            (".github/actions/setup-nextest/action.yml", ("ci.yml",), "true"),
            (".github/actions/setup-sccache/action.yml", ("ci.yml",), "true"),
            (".config/nextest.toml", ("ci.yml",), "true"),
            (".github/workflows/nori-sql-benchmarks.yml", ("ci.yml",), "true"),
            (".github/workflows/nori-cancellation-benchmarks.yml", ("ci.yml",), "true"),
        )

        for changed_file, expected_workflows, run_rust in cases:
            with self.subTest(changed_file=changed_file):
                result, gh_invocations, git_invocations = self.run_script(
                    changed_files=(changed_file,)
                )

                self.assertEqual(result.returncode, 0, result.stderr)
                workflows = tuple(invocation.split()[2] for invocation in gh_invocations)
                self.assertEqual(workflows, expected_workflows)
                self.assertIn(f"-f run_rust={run_rust}", gh_invocations[0])
                self.assertEqual(len(git_invocations), 2)

    def test_fetches_a_missing_base_commit_before_classification(self) -> None:
        result, _, git_invocations = self.run_script(base_available=False)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            git_invocations[0], f"fetch --quiet origin {BASE}"
        )

    def test_rejects_dirty_tracked_state(self) -> None:
        for dirty_state in ("working", "cached"):
            with self.subTest(dirty_state=dirty_state):
                result, gh_invocations, git_invocations = self.run_script(
                    dirty_state=dirty_state
                )

                self.assertEqual(result.returncode, 1)
                self.assertIn("commit tracked changes", result.stderr)
                self.assertEqual(gh_invocations, [])
                self.assertEqual(git_invocations, [])

    def test_rejects_a_local_head_that_is_not_the_pull_request_head(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(remote_head="c" * 40)

        self.assertEqual(result.returncode, 1)
        self.assertIn("does not match remote pull-request HEAD", result.stderr)
        self.assertEqual(gh_invocations, [])
        self.assertEqual(git_invocations, [])

    def test_does_not_duplicate_existing_runs_without_force(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            existing_run_state="success"
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(gh_invocations, [])
        self.assertEqual(git_invocations, [])
        self.assertEqual(
            result.stdout.count("already has a successful or in-progress run"), 3
        )

    def test_force_repeats_existing_runs(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            "--force", existing_run_state="success"
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(gh_invocations), 3)
        self.assertEqual(len(git_invocations), 2)

    def test_failed_runs_are_retried_without_force(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            existing_run_state="failure"
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(gh_invocations), 3)
        self.assertEqual(len(git_invocations), 2)

    def test_newest_failure_does_not_hide_an_older_success(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            existing_run_state="failure_then_success"
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(gh_invocations, [])
        self.assertEqual(git_invocations, [])
        self.assertEqual(
            result.stdout.count("already has a successful or in-progress run"), 3
        )

    def test_branch_advance_cannot_retarget_later_suites(self) -> None:
        result, gh_invocations, git_invocations = self.run_script(
            branch_advanced=True
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        refs = [
            invocation.split("--ref ", 1)[1].split()[0]
            for invocation in gh_invocations
        ]
        self.assertEqual(len(set(refs)), 1)
        self.assertNotEqual(refs[0], "fix/premerge-ci")
        self.assertEqual(len(git_invocations), 2)

    def test_nori_measurement_inputs_select_native_and_wasm_gates(self) -> None:
        for path in ("scripts/run-nori-benchmark.py", "scripts/run-nori-index-benchmark.py",
                     "scripts/run-nori-sql-benchmark.py", "scripts/run-nori-cancellation-benchmark.py",
                     "scripts/run-nori-persistent-benchmark.py", "benchmarks/nori/persistent.rs",
                     "benchmarks/nori/persistent-limits.json", "crates/uqa-analysis/benches/nori/corpus.json"):
            result, invocations, _ = self.run_script(changed_files=(path,))
            with self.subTest(path=path):
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(invocations), 2)
                self.assertTrue(any("ci.yml" in item and "run_rust=true" in item for item in invocations))
                self.assertTrue(any("javascript-bindings.yml" in item for item in invocations))

    def test_morphology_resource_and_binding_inputs_select_all_runtime_bindings(self) -> None:
        for path in (".gitattributes", "crates/uqa-nori-data/data/nori.uqan", "crates/uqa-nori-data/data/resource_manifest.json",
                     "crates/uqa-kuromoji-data/data/kuromoji.uqak", "crates/uqa-kuromoji-data/data/resource_manifest.json",
                     "tests/parity/nori/bindings.json", "tests/parity/kuromoji/bindings.json",
                     "tests/parity/bindings.mjs", "tests/parity/bindings.core.mjs",
                     "scripts/check-release-licenses.py", "scripts/wasm_data.py", "scripts/sync-crate-legal-files.py"):
            result, invocations, _ = self.run_script(changed_files=(path,))
            with self.subTest(path=path):
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(invocations), 3)
                self.assertTrue(any("ci.yml" in item and "run_rust=true" in item for item in invocations))

    def test_browser_driver_and_shared_examples_select_javascript(self) -> None:
        for path in ("examples/javascript/common.mjs", "scripts/serve-wasm-tests.py",
                     "scripts/verify-morphology-browser.py", ".github/workflows/javascript-packages.yml"):
            result, invocations, _ = self.run_script(changed_files=(path,))
            with self.subTest(path=path):
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(any("javascript-bindings.yml" in item for item in invocations))

    def test_browser_native_contract_selects_python(self) -> None:
        for path in ("tests/wasm/export_nori_diagnostics.py", "benchmarks/nori/browser-contract.json"):
            result, invocations, _ = self.run_script(changed_files=(path,))
            with self.subTest(path=path):
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(any("python-wheels.yml" in item for item in invocations))
                self.assertTrue(any("javascript-bindings.yml" in item for item in invocations))

    def test_dry_run_does_not_create_a_remote_tag(self) -> None:
        result, gh_invocations, git_invocations = self.run_script("--dry-run")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(gh_invocations, [])
        self.assertEqual(git_invocations, [])
        self.assertEqual(result.stdout.count("would dispatch"), 3)


if __name__ == "__main__":
    unittest.main()
