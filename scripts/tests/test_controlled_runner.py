#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

import copy
import datetime
import importlib.util
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from performance_qualification import QualificationError


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().parents[1] / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


controller = load("run-controlled-performance")
ci = load("run-ec2-performance")


class ControlledRunnerTest(unittest.TestCase):
    def test_runtime_sources_are_restored_after_canonical_builds(self):
        repository = Path(__file__).resolve().parents[2]
        analytical = json.loads((repository / "benchmarks/analytical/manifest.json").read_text())
        claims = json.loads((repository / "benchmarks/regressions/claim-timing.json").read_text())
        analytical_identity = controller.analytical_identity(analytical)
        for cached in (False, True):
            with self.subTest(cached_claim_reference=cached), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                installed, reference, candidate = (root / name for name in ("controller", "reference", "candidate"))
                installed.mkdir()
                (installed / "analytical-manifest.json").write_text(json.dumps(analytical))
                (installed / "claim-timing.json").write_text(json.dumps(claims))
                (installed / "adapter.py").write_text("# installed controller\n")
                (candidate / "scripts").mkdir(parents=True)
                (candidate / "scripts/adapter.py").write_text((installed / "adapter.py").read_text())
                for path in (reference, candidate):
                    (path / "benchmarks/analytical").mkdir(parents=True)
                    (path / "benchmarks/analytical/manifest.json").write_text(json.dumps(analytical))
                (candidate / "benchmarks/regressions").mkdir()
                (candidate / "benchmarks/regressions/claim-timing.json").write_text(json.dumps(claims))
                head = "a" * 40
                shared_revision = None
                source_revisions = {}

                def source(revision, role):
                    nonlocal shared_revision
                    if role == "reference":
                        source_revisions[reference] = revision
                        return reference
                    shared_revision = revision
                    source_revisions[candidate] = revision
                    return candidate

                def build(revision, role, include_claims):
                    if role != "claims-reference" or not cached:
                        source(revision, "reference")
                    return {name: {"revision": revision} for name in ("analytical_comparison", "row_claim_contention")}

                def compare(host, kind, current, baseline, *args):
                    self.assertEqual(shared_revision, head)
                    self.assertEqual(source_revisions[reference], controller.REFERENCE)
                    self.assertEqual(source_revisions[candidate], head)
                    self.assertEqual(current[0], candidate if kind == "analytical" else None)
                    self.assertEqual(baseline[0], reference if kind == "analytical" else None)
                    self.assertEqual(current[1]["revision"], head)
                    self.assertEqual(baseline[1]["revision"], controller.REFERENCE if kind == "analytical"
                                     else claims["reference_revision"])
                    (root / (kind + "-report.json")).write_text("{}")
                    return {"acceptance_status": "accepted"}

                host = Mock(source=Mock(side_effect=source), build=Mock(side_effect=build),
                            isolate=Mock(return_value={}), output=root, run_id="test", config={"instance_id": "test"})
                with patch.object(controller, "HERE", installed), patch.object(controller, "calibrate", return_value={}), \
                        patch.object(controller, "analytical_identity", return_value=analytical_identity), \
                        patch.object(controller, "compare", side_effect=compare):
                    result = controller.execute(host, head)
                self.assertEqual(result["head_revision"], head)
                self.assertEqual(set(result["reports"]), {"analytical", "claims"})

    def test_controller_preserves_the_emergency_shutdown_until_ssm_reports_exit(self):
        for status, exit_code in (("accepted", 0), ("regression", 1), ("invalid", 2), ("inconclusive", 3), ("upload error", None)):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                config = root / "config.json"
                config.write_text("{}")
                host = Mock(output=root)
                result = {"reports": {"analytical": {"acceptance_status": status}}}
                execute = Mock(side_effect=ValueError("invalid measurement")) if status == "invalid" else Mock(return_value=result)
                if exit_code is None:
                    host.upload.side_effect = OSError("upload failed")
                argv = ["controller", "--run-id", "123-1", "--head", "a" * 40]
                with patch.object(sys, "argv", argv), patch.object(controller.os, "geteuid", return_value=0), \
                        patch.object(controller, "CONTROL", root), patch.object(controller, "Path", return_value=config), \
                        patch.object(controller, "ControlledHost", return_value=host), patch.object(controller, "execute", execute), \
                        patch.object(controller, "command") as command, patch.object(sys, "stdout"):
                    if exit_code is None:
                        with self.assertRaisesRegex(OSError, "upload failed"):
                            controller.main()
                    else:
                        self.assertEqual(controller.main(), exit_code)
                host.sign.assert_called_once_with(root / "result.json")
                host.upload.assert_called_once_with()
                command.assert_called_once()
                executable, halt, delay = command.call_args.args
                self.assertEqual((executable, halt), ("shutdown", "-h"))
                self.assertGreater(int(delay), controller.CONTROLLER_MINUTES)

    def test_ci_observes_the_ssm_deadline_and_stops_after_the_last_status(self):
        environment = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
                       "PERFORMANCE_ISSUER_PUBLIC_KEY": "test key",
                       "GITHUB_SHA": "a" * 40, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
        start = datetime.datetime(2026, 11, 29, tzinfo=datetime.timezone.utc)
        budget = 112 * 60 + 3
        expiry = (start + datetime.timedelta(seconds=budget)).astimezone(datetime.timezone(datetime.timedelta(hours=9)))
        outcomes = (("Success", 0, 96 * 60), ("Success", 0, budget), ("Success", -1, 10),
                    ("Failed", 2, 10), ("Cancelled", -1, 30), (None, -1, budget))
        for terminal, response_code, elapsed in outcomes:
            waited = 0
            observed = []

            def advance(seconds):
                nonlocal waited
                waited += seconds

            clock = Mock(time=start.timestamp, monotonic=lambda: waited, sleep=advance)

            def aws(*args):
                if args[:2] == ("ssm", "send-command"):
                    return {"Command": {"CommandId": "command", "ExpiresAfter": expiry.isoformat()}}
                if args[:2] == ("ssm", "get-command-invocation"):
                    if waited == 0:
                        raise ci.subprocess.CalledProcessError(254, ["aws"], stderr="InvocationDoesNotExist")
                    status = "Cancelling" if terminal == "Cancelled" else "InProgress"
                    if terminal is not None and waited >= elapsed:
                        status = terminal
                    observed.append(status)
                    return {"Status": status, "ResponseCode": response_code if status == terminal else -1}
                if args[:2] == ("ec2", "stop-instances"):
                    observed.append("stop")

            with self.subTest(terminal=terminal, code=response_code, elapsed=elapsed), tempfile.TemporaryDirectory() as temporary, \
                    patch.dict(os.environ, environment), patch.object(sys, "argv", ["runner", "--output", temporary]), \
                    patch.object(ci, "aws", side_effect=aws), patch.object(ci, "await_online"), patch.object(ci, "start_controller"), \
                    patch.object(ci, "validate_instance"), patch.object(ci, "describe_instance"), patch.object(ci, "verify_resize_permissions"), \
                    patch.object(ci, "time", clock), patch.object(ci.subprocess, "run"), patch.object(ci, "verify_result", return_value={}), \
                    patch.object(sys, "stdout"), patch.object(sys, "stderr"):
                if terminal == "Success" and response_code == 0:
                    ci.main()
                else:
                    with self.assertRaises(QualificationError):
                        ci.main()
                self.assertEqual(waited, elapsed)
                self.assertEqual(observed[-2:], [terminal or "InProgress", "stop"])
                retained = json.loads((Path(temporary) / "ssm-invocation.json").read_text())
                self.assertEqual(retained["Status"], observed[-2])

    def test_ci_uses_fresh_sessions_for_delivery_wait_and_cleanup(self):
        workflow = (Path(__file__).resolve().parents[2] / ".github/workflows/controlled-performance.yml").read_text()
        role_seconds = int(re.search(r"role-duration-seconds: (\d+)", workflow)[1])
        waits = []
        for step in workflow.split("\n      - "):
            if "--phase wait " in step:
                limit = int(re.search(r"timeout-minutes: (\d+)", step)[1]) * 60
                window = re.search(r"--wait-window-minutes (\d+)", step)
                waits.append((["--wait-window-minutes", window[1]] if window else [], limit))
                self.assertLess(limit, role_seconds)
        environment = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
                       "PERFORMANCE_ISSUER_PUBLIC_KEY": "test key", "GITHUB_SHA": "a" * 40,
                       "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
        elapsed = 0
        expires = 0
        terminal_at = 0
        calls = []

        def advance(seconds):
            nonlocal elapsed
            elapsed += seconds

        def aws(*args):
            nonlocal terminal_at
            self.assertLess(elapsed, expires, "AWS role session expired")
            calls.append(args[:2])
            if args[:2] == ("ssm", "send-command"):
                delivery_seconds = int(args[args.index("--timeout-seconds") + 1])
                terminal_at = elapsed + controller.CONTROLLER_MINUTES * 60 + delivery_seconds
                return {"Command": {"CommandId": "command", "ExpiresAfter": terminal_at}}
            if args[:2] == ("ssm", "get-command-invocation"):
                done = elapsed >= terminal_at
                return {"CommandId": "command", "InstanceId": "instance",
                        "Status": "Success" if done else "InProgress", "ResponseCode": 0 if done else -1}

        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, environment), \
                patch.object(ci, "aws", side_effect=aws), patch.object(ci, "await_online", side_effect=lambda _: advance(15 * 60)), \
                patch.object(ci, "start_controller"), patch.object(ci, "describe_instance"), patch.object(ci, "validate_instance"), \
                patch.object(ci, "verify_resize_permissions"), patch.object(sys, "stdout"), \
                patch.object(ci, "time", Mock(time=lambda: elapsed, monotonic=lambda: elapsed, sleep=advance)), \
                patch.object(ci.subprocess, "run", side_effect=lambda *args, **kwargs: advance(9 * 60)), \
                patch.object(ci, "verify_result", return_value={}) as verify:
            argv = ["runner", "--output", temporary, "--phase"]
            self.assertTrue(waits)
            for phase, options, limit in ([("submit", [], role_seconds)] +
                                          [("wait", opts, budget) for opts, budget in waits] +
                                          [("finish", [], role_seconds)]):
                phase_start = elapsed
                expires = elapsed + role_seconds
                with patch.object(sys, "argv", [*argv, phase, *options]):
                    ci.main()
                self.assertLess(elapsed - phase_start, limit)
                if options:
                    inv = json.loads((Path(temporary) / "ssm-invocation.json").read_text())
                    self.assertEqual((inv["CommandId"], inv["Status"]), ("command", "InProgress"))
                if phase != "finish":
                    self.assertNotIn(("ec2", "stop-instances"), calls)
                    verify.assert_not_called()
            self.assertEqual(calls.count(("ssm", "send-command")), 1)
            self.assertEqual(calls[-2:], [("ec2", "stop-instances"), ("ec2", "wait")])
            self.assertEqual(elapsed, terminal_at + 9 * 60)
            verify.assert_called_once()

    def test_ssm_execution_timeout_covers_both_phases_and_result_publication(self):
        import controlled_runner_host as runner

        document = ci.ssm_document()
        step, = document["mainSteps"]
        self.assertEqual(set(document["parameters"]), {"headRevision", "runId"})
        self.assertEqual(step["action"], "aws:runShellScript")
        self.assertEqual(int(step["inputs"]["timeoutSeconds"]),
                         (runner.BUILD_MINUTES + runner.MEASUREMENT_MINUTES + runner.EVIDENCE_MINUTES) * 60)
        self.assertTrue(all(param["interpolationType"] == "ENV_VAR" for param in document["parameters"].values()))
        self.assertEqual(step["inputs"]["runCommand"][-1],
                         'exec /usr/bin/python3 /opt/uqa-performance/run-controlled-performance.py '
                         '--head "$SSM_headRevision" --run-id "$SSM_runId"')

    def test_finish_preserves_an_earlier_failure_and_rejects_another_invocation(self):
        head = "a" * 40
        env = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
               "GITHUB_SHA": head, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
        for submit_failed in (True, False):
            errors = [{"stage": "submit-controller", "message": "SSM unavailable"}] if submit_failed else []
            lifecycle = {"head_revision": head, "run_id": "123-1", "instance_id": "instance",
                         "ssm_command_id": "command", "errors": errors}
            with self.subTest(submit_failed=submit_failed), tempfile.TemporaryDirectory() as temporary, \
                    patch.dict(os.environ, env), patch.object(sys, "stderr"), \
                    patch.object(sys, "argv", ["runner", "--output", temporary, "--phase", "finish"]), \
                    patch.object(ci, "aws") as aws, patch.object(ci.subprocess, "run") as collect, \
                    patch.object(ci, "verify_result") as verify:
                output = Path(temporary)
                (output / "ci-lifecycle.json").write_text(json.dumps(lifecycle))
                (output / "ssm-invocation.json").write_text(json.dumps(
                    {"CommandId": "another-command", "InstanceId": "instance", "Status": "Success", "ResponseCode": 0}))
                with self.assertRaises(QualificationError):
                    ci.main()
                saved = json.loads((output / "ci-lifecycle.json").read_text())
                self.assertEqual([error["stage"] for error in saved["errors"]],
                                 ["submit-controller" if submit_failed else "restore-invocation"])
                collect.assert_called_once()
                self.assertEqual([call.args[:2] for call in aws.call_args_list], [("ec2", "stop-instances"), ("ec2", "wait")])
                verify.assert_not_called()

    def test_instance_is_stopped_when_execution_or_artifact_collection_fails(self):
        for upload_failed in [False, True]:
            calls = []

            def aws(*args):
                calls.append(args)
                if args[:2] == ("ssm", "send-command"):
                    raise RuntimeError("SSM unavailable")

            environment = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
                           "GITHUB_SHA": "a" * 40, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
            with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, environment), \
                    patch.object(sys, "argv", ["run-ec2-performance.py", "--output", temporary]), \
                    patch.object(ci, "aws", side_effect=aws), patch.object(ci, "await_online"), \
                    patch.object(ci, "start_controller", return_value="c7g.4xlarge"), patch.object(ci, "validate_instance"), \
                    patch.object(ci, "describe_instance"), \
                    patch.object(ci, "verify_resize_permissions"), \
                    patch.object(ci.subprocess, "run", side_effect=RuntimeError("S3 unavailable") if upload_failed else None), \
                    self.assertRaises(RuntimeError):
                ci.main()
            self.assertIn(("ec2", "stop-instances", "--instance-ids", "instance"), calls)
            self.assertIn(("ec2", "wait", "instance-stopped", "--instance-ids", "instance"), calls)

    def test_capacity_failure_survives_artifact_and_shutdown_failures(self):
        capacity = ci.subprocess.CalledProcessError(
            254, ["aws", "ec2", "start-instances"], stderr="InsufficientInstanceCapacity: unavailable")
        calls = []

        def aws(*args):
            calls.append(args)
            if args[:2] == ("ec2", "start-instances"):
                raise capacity
            if args[:2] == ("ec2", "stop-instances"):
                raise RuntimeError("stop unavailable")

        environment = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
                       "GITHUB_SHA": "a" * 40, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
        with tempfile.TemporaryDirectory() as temporary, patch.dict(os.environ, environment), \
                patch.object(sys, "argv", ["run-ec2-performance.py", "--output", temporary]), \
                patch.object(ci, "aws", side_effect=aws), patch.object(ci, "verify_result") as verify, \
                patch.object(ci, "start_controller", side_effect=capacity), \
                patch.object(ci, "verify_resize_permissions"), \
                patch.object(ci.subprocess, "run", side_effect=RuntimeError("S3 unavailable")), \
                patch.object(sys, "stderr") as stderr:
            with self.assertRaises(ci.subprocess.CalledProcessError) as raised:
                ci.main()
            self.assertIs(raised.exception, capacity)
            result = json.loads((Path(temporary) / "ci-lifecycle.json").read_text())
            self.assertEqual([entry["stage"] for entry in result["errors"]],
                             ["start-instance", "collect-artifacts", "stop-instance"])
            self.assertEqual(result["errors"][0]["stderr"], capacity.stderr)
            self.assertEqual(result["errors"][0]["returncode"], 254)
            self.assertFalse(result["timing_acceptance"])
            self.assertIn("InsufficientInstanceCapacity", "".join(call.args[0] for call in stderr.write.call_args_list))
            verify.assert_not_called()
        self.assertIn(("ec2", "wait", "instance-stopped", "--instance-ids", "instance"), calls)
        self.assertFalse(any(call[0] == "ssm" for call in calls))

    def test_cleanup_failure_retains_invocation_and_cannot_pass_qualification(self):
        environment = {"PERFORMANCE_INSTANCE_ID": "instance", "PERFORMANCE_ARTIFACT_BUCKET": "bucket",
                       "PERFORMANCE_ISSUER_PUBLIC_KEY": "operator test key",
                       "GITHUB_SHA": "a" * 40, "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1"}
        for stage in ("collect-artifacts", "stop-instance", "await-stopped", None):
            error = RuntimeError("cleanup unavailable")
            calls = []

            def aws(*args):
                calls.append(args)
                if args[:2] == ("ssm", "send-command"):
                    return {"Command": {"CommandId": "command", "ExpiresAfter": datetime.datetime.now(datetime.timezone.utc).timestamp() + 300}}
                if args[:2] == ("ssm", "get-command-invocation"):
                    return {"Status": "Success", "ResponseCode": 0}
                if ((stage == "stop-instance" and args[:2] == ("ec2", "stop-instances"))
                        or (stage == "await-stopped" and args[:3] == ("ec2", "wait", "instance-stopped"))):
                    raise error

            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as temporary, \
                    patch.dict(os.environ, environment), \
                    patch.object(sys, "argv", ["run-ec2-performance.py", "--output", temporary]), \
                    patch.object(ci, "aws", side_effect=aws), patch.object(ci, "await_online"), \
                    patch.object(ci, "start_controller", return_value="c7g.4xlarge"), patch.object(ci, "validate_instance"), \
                    patch.object(ci, "describe_instance"), \
                    patch.object(ci, "verify_resize_permissions"), \
                    patch.object(ci.time, "sleep"), patch.object(sys, "stdout"), patch.object(sys, "stderr"), \
                    patch.object(ci, "verify_result", return_value={"accepted": True}) as verify, \
                    patch.object(ci.subprocess, "run", side_effect=error if stage == "collect-artifacts" else None):
                if stage is None:
                    ci.main()
                    verify.assert_called_once()
                else:
                    with self.assertRaises(RuntimeError) as raised:
                        ci.main()
                    self.assertIs(raised.exception, error)
                    verify.assert_not_called()
                result = json.loads((Path(temporary) / "ci-lifecycle.json").read_text())
                self.assertEqual([entry["stage"] for entry in result["errors"]], [] if stage is None else [stage])
                self.assertEqual(json.loads((Path(temporary) / "ssm-invocation.json").read_text()),
                                 {"Status": "Success", "ResponseCode": 0})
            self.assertIn(("ec2", "stop-instances", "--instance-ids", "instance"), calls)
            self.assertIn(("ec2", "wait", "instance-stopped", "--instance-ids", "instance"), calls)

    def test_all_pairs_are_retained_in_counterbalanced_role_order(self):
        class Host:
            def __init__(self, output):
                self.output, self.calls = output, []

            def progress(self, *args, **kwargs):
                pass

            def measure(self, kind, artifact, source, label, manifest):
                self.calls.append((artifact, label))
                return {"query": len(self.calls)}

        with tempfile.TemporaryDirectory() as temporary:
            host = Host(Path(temporary))
            pairs = controller.paired_samples(host, "analytical", (None, "head"), (None, "base"), {}, 4, "comparison")
            self.assertEqual([call[0] for call in host.calls], ["head", "base", "base", "head"] * 2)
            self.assertEqual([pair["first"]["query"] for pair in pairs], [1, 4, 5, 8])
            self.assertEqual([pair["second"]["query"] for pair in pairs], [2, 3, 6, 7])
            self.assertTrue((host.output / "analytical-comparison-observations.json").is_file())

    def test_ci_rejects_incomplete_uncertain_or_mismatched_signed_results(self):
        valid = {
            "result.json": ({"head_revision": "a" * 40, "run_id": "123-1", "reports": {
                name: {"sha256": name, "acceptance_status": "accepted"} for name in ["analytical", "claims"]}}, "result"),
            **{name + "-report.json": ({"git_commit": "a" * 40, "acceptance_status": "accepted", "timing_acceptance": True}, name)
               for name in ["analytical", "claims"]}}
        variants = []
        for status in ["inconclusive", "regression", "invalid"]:
            changed = copy.deepcopy(valid)
            changed["claims-report.json"][0]["acceptance_status"] = status
            changed["result.json"][0]["reports"]["claims"]["acceptance_status"] = status
            variants.append(changed)
        changed = copy.deepcopy(valid)
        del changed["result.json"][0]["reports"]["claims"]
        variants.append(changed)
        changed = copy.deepcopy(valid)
        changed["analytical-report.json"][0]["git_commit"] = "b" * 40
        variants.append(changed)
        changed = copy.deepcopy(valid)
        changed["result.json"][0]["reports"]["analytical"]["sha256"] = "replaced"
        variants.append(changed)
        with patch.object(ci, "verified_document", side_effect=lambda path, *args: valid[path.name]):
            ci.verify_result(Path("evidence"), b"operator key", "a" * 40, "123-1")
        for variant in variants:
            with patch.object(ci, "verified_document", side_effect=lambda path, *args: variant[path.name]), self.assertRaises(QualificationError):
                ci.verify_result(Path("evidence"), b"operator key", "a" * 40, "123-1")


if __name__ == "__main__":
    unittest.main()
