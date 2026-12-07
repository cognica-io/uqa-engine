#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Start the fixed EC2 controller from automatic main CI and verify its signed result."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from performance_qualification import QualificationError, verified_document
from performance_ec2_capacity import describe_instance, start_controller, validate_instance, verify_resize_permissions


def aws(*args):
    result = subprocess.run(["aws", *args, "--output", "json"], capture_output=True, text=True, check=True)
    return json.loads(result.stdout) if result.stdout.strip() else None


def failure_detail(error):
    """Keep the provider's reason, which CalledProcessError.__str__ omits."""
    detail = {"type": type(error).__name__, "message": str(error)}
    if isinstance(error, subprocess.CalledProcessError):
        detail.update(returncode=error.returncode, stderr=(error.stderr or "")[-16384:])
    return detail


def await_online(instance):
    aws("ec2", "wait", "instance-running", "--instance-ids", instance)
    for _ in range(60):
        response = aws("ssm", "describe-instance-information", "--filters", f"Key=InstanceIds,Values={instance}")
        if any(item["PingStatus"] == "Online" for item in response["InstanceInformationList"]):
            return
        time.sleep(5)
    raise QualificationError("performance controller did not become online")


def ssm_expiry(value):
    """Read the AWS CLI's ISO 8601 or wire-format timestamp as an absolute time."""
    if isinstance(value, (int, float)):
        return datetime.fromtimestamp(value, timezone.utc).timestamp()
    expiry = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if expiry.utcoffset() is None:
        raise QualificationError("SSM command expiry requires a time zone")
    return expiry.timestamp()


def ssm_document():
    """Generate the operator-installed performance command for AWS Systems Manager."""
    from controlled_runner_host import CONTROLLER_MINUTES, REVISION_PATTERN, RUN_ID_PATTERN

    return {
        "schemaVersion": "2.2",
        "description": "Run the operator-installed fixed UQA performance controller on the dedicated retained EC2 instance.",
        "parameters": {name: {"type": "String", "allowedPattern": f"^{pattern}$", "interpolationType": "ENV_VAR"}
                       for name, pattern in (("headRevision", REVISION_PATTERN), ("runId", RUN_ID_PATTERN))},
        "mainSteps": [{"action": "aws:runShellScript", "name": "ControlledPerformance", "inputs": {
            "timeoutSeconds": str(CONTROLLER_MINUTES * 60),
            "runCommand": ["set -eu", 'exec /usr/bin/python3 /opt/uqa-performance/run-controlled-performance.py '
                           '--head "$SSM_headRevision" --run-id "$SSM_runId"']}}],
    }


def verify_result(output: Path, key: bytes, head: str, run_id: str):
    result, _ = verified_document(output / "result.json", output / "result.json.sig", key)
    if result.get("head_revision") != head or result.get("run_id") != run_id:
        raise QualificationError("performance result names another revision or CI run")
    if result.get("acceptance_status") == "invalid":
        raise QualificationError(result.get("error", "invalid controlled run"))
    if set(result.get("reports", {})) != {"analytical", "claims"}:
        raise QualificationError("performance result is incomplete")
    for name, entry in result["reports"].items():
        report, sha = verified_document(output / (name + "-report.json"), output / (name + "-report.json.sig"), key)
        if (sha != entry["sha256"] or report.get("git_commit") != head
                or report.get("acceptance_status") != entry["acceptance_status"]):
            raise QualificationError("signed workload report differs from the session result")
        if report.get("acceptance_status") != "accepted" or report.get("timing_acceptance") is not True:
            raise QualificationError(f"{name}: {report.get('acceptance_status')}; retained intervals require review")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--output", type=Path)
    action.add_argument("--print-ssm-document", action="store_true", help="Print the reviewed SSM command document.")
    parser.add_argument("--phase", choices=("submit", "wait", "finish"),
                        help="Run one workflow step with its own AWS session. The default runs all steps.")
    parser.add_argument("--wait-window-minutes", type=int,
                        help="Checkpoint an active wait after this many minutes so a fresh AWS session can continue it.")
    args = parser.parse_args()
    if args.wait_window_minutes is not None and (args.phase != "wait" or args.wait_window_minutes <= 0):
        parser.error("--wait-window-minutes requires --phase wait and a positive interval")
    if args.print_ssm_document:
        if args.phase is not None:
            parser.error("--print-ssm-document cannot run a workflow phase")
        print(json.dumps(ssm_document(), indent=2))
        return
    finishing = args.phase in (None, "finish")
    instance, bucket = os.environ["PERFORMANCE_INSTANCE_ID"], os.environ["PERFORMANCE_ARTIFACT_BUCKET"]
    revision = os.environ["GITHUB_SHA"]
    run_id = os.environ["GITHUB_RUN_ID"] + "-" + os.environ["GITHUB_RUN_ATTEMPT"]
    args.output.mkdir(parents=True, exist_ok=True)
    invocation = None
    failure = None
    lifecycle = {"head_revision": revision, "run_id": run_id, "instance_id": instance, "timing_acceptance": False,
                 "capacity_attempts": [], "errors": []}
    stage = "verify-capacity-permissions"

    def record_failure(error, failed_stage):
        lifecycle["errors"].append({"stage": failed_stage, **failure_detail(error)})
        print(json.dumps(lifecycle["errors"][-1]), file=sys.stderr)

    def retain(name, document):
        nonlocal failure
        try:
            pending = args.output / (name + ".tmp")
            pending.write_text(json.dumps(document, indent=2) + "\n")
            pending.replace(args.output / name)
        except Exception as error:
            failure = failure or error
            record_failure(error, "retain-" + name)

    def collect_and_stop():
        nonlocal failure
        try:
            subprocess.run(["aws", "s3", "cp", f"s3://{bucket}/runs/{run_id}/", str(args.output),
                            "--recursive", "--only-show-errors", "--exclude", "ci-lifecycle.json",
                            "--exclude", "ssm-invocation.json"], capture_output=True, text=True, check=True)
        except Exception as error:
            failure = failure or error
            record_failure(error, "collect-artifacts")
        finally:
            for stop_stage, command in (("stop-instance", ("stop-instances",)),
                                        ("await-stopped", ("wait", "instance-stopped"))):
                try:
                    aws("ec2", *command, "--instance-ids", instance)
                except Exception as error:
                    failure = failure or error
                    record_failure(error, stop_stage)
            retain("ci-lifecycle.json", lifecycle)

    try:
        if args.phase in ("wait", "finish"):
            stage = "restore-lifecycle"
            previous = json.loads((args.output / "ci-lifecycle.json").read_text())
            if (previous["head_revision"], previous["run_id"], previous["instance_id"]) != (revision, run_id, instance):
                raise QualificationError("saved controller session names a different revision, CI run or instance")
            lifecycle = previous
            if lifecycle["errors"]:
                first = lifecycle["errors"][0]
                failure = QualificationError(f"controller already failed at {first['stage']}: {first['message']}")
        if args.phase in (None, "submit"):
            verify_resize_permissions(aws, instance)
            stage = "start-instance"
            selected_type = start_controller(aws, instance, lifecycle["capacity_attempts"])
            stage = "await-controller"
            await_online(instance)
            validate_instance(describe_instance(aws, instance), state="running", expected_type=selected_type)
            stage = "submit-controller"
            response = aws("ssm", "send-command", "--instance-ids", instance,
                           "--document-name", "UQAEngineControlledPerformance", "--timeout-seconds", "120",
                           "--parameters", json.dumps({"headRevision": [revision], "runId": [run_id]}))
            command = response["Command"]
            lifecycle.update(ssm_command_id=command["CommandId"], ssm_expires_after=command["ExpiresAfter"])
        if failure is None and args.phase in (None, "wait"):
            stage = "await-result"
            command_id, expiry = lifecycle["ssm_command_id"], lifecycle["ssm_expires_after"]
            started = time.monotonic()
            deadline = started + (ssm_expiry(expiry) - time.time())
            checkpoint = started + args.wait_window_minutes * 60 if args.wait_window_minutes else deadline
            while True:
                try:
                    invocation = aws("ssm", "get-command-invocation", "--command-id", command_id, "--instance-id", instance)
                except subprocess.CalledProcessError as error:
                    if "InvocationDoesNotExist" not in (error.stderr or "") or time.monotonic() - started >= 60:
                        raise
                else:
                    if invocation["Status"] not in {"Pending", "InProgress", "Delayed", "Cancelling"}:
                        break
                current = time.monotonic()
                if current >= deadline:
                    raise QualificationError(f"SSM command {command_id} did not finish by {expiry}")
                if current >= checkpoint:
                    break
                time.sleep(min(10, min(deadline, checkpoint) - current))
        if failure is None and args.phase == "finish":
            stage = "restore-invocation"
            invocation = json.loads((args.output / "ssm-invocation.json").read_text())
            if invocation["CommandId"] != lifecycle["ssm_command_id"] or invocation["InstanceId"] != instance:
                raise QualificationError("saved invocation does not match the submitted controller command")
    except Exception as error:
        failure = error
        record_failure(error, stage)
    finally:
        if invocation is not None and args.phase != "finish":
            retain("ssm-invocation.json", invocation)
        retain("ci-lifecycle.json", lifecycle)
        if finishing:
            collect_and_stop()
    if failure is not None:
        raise failure
    if not finishing:
        return
    result = verify_result(args.output, os.environ["PERFORMANCE_ISSUER_PUBLIC_KEY"].encode(), revision, run_id)
    if invocation["Status"] != "Success" or invocation.get("ResponseCode") != 0:
        raise QualificationError(f"SSM controller status {invocation['Status']}, response code {invocation.get('ResponseCode')}")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
