#!/usr/bin/env python3
#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Run the reviewed deterministic regression inventory, rejecting missing tests."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET


ROOT = pathlib.Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "benchmarks/regressions/manifest.json"
DISCOVERY_TIMEOUT = 120


def inventory(path: pathlib.Path = MANIFEST) -> list[dict]:
    document = json.loads(path.read_text(encoding="utf-8"))
    if document.get("schema_version") != 1 or not document.get("checks"):
        raise ValueError("unsupported or empty performance inventory")
    checks = document["checks"]
    identities = set()
    for check in checks:
        package, test = check["package"], check["test"]
        if not re.fullmatch(r"uqa-[a-z0-9-]+", package) or not re.fullmatch(
            r"[a-z][a-z0-9_]*", test
        ):
            raise ValueError("invalid package or test selector")
        if check["kind"] not in {"lib", "test"}:
            raise ValueError("only the existing library and integration harnesses are allowed")
        if type(check["cases"]) is not int or check["cases"] < 1:
            raise ValueError("each check needs a positive exact case count")
        names = check.get("case_names")
        if (
            not isinstance(names, list)
            or len(names) != check["cases"]
            or any(not isinstance(name, str) or not re.fullmatch(r"(?:[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*)?", name) for name in names)
            or len(set(names)) != len(names)
        ):
            raise ValueError("each check needs every distinct expected case name")
        identity = (package, check["kind"], test)
        if identity in identities:
            raise ValueError(f"duplicate check: {identity}")
        identities.add(identity)
        source = pathlib.PurePosixPath(check["source"])
        if source.is_absolute() or ".." in source.parts or source.parts[:2] != (
            "crates", package
        ):
            raise ValueError("test source must belong to the selected crate")
        source_kind = {"src": "lib", "tests": "test"}.get(
            source.parts[2] if len(source.parts) > 2 else ""
        )
        if source_kind != check["kind"]:
            raise ValueError(
                f"test source and harness kind differ: {source}: {check['kind']}"
            )
        text = (ROOT / source).read_text(encoding="utf-8")
        if not re.search(r"\bfn " + re.escape(test) + r"\s*\(", text):
            raise ValueError(f"missing test definition: {source}: {test}")
        for field in ("capability", "workload", "invariant"):
            if not isinstance(check.get(field), str) or not check[field].strip():
                raise ValueError(f"check has no {field}")
    return checks


def package_arguments(checks: list[dict]) -> list[str]:
    packages = sorted({check["package"] for check in checks})
    return [
        argument for package in packages for argument in ("-p", package)
    ]


def build_arguments(checks: list[dict]) -> list[str]:
    return ["--locked", "--lib", "--tests", *package_arguments(checks)]


def selection_config(checks: list[dict]) -> str:
    # nextest's tool config keeps the inventory out of both per-argument and total argv limits.
    # Compile one name matcher per owner/harness instead of evaluating every check's regex for every test.
    groups: dict[tuple[str, str], list[str]] = {}
    for check in checks:
        groups.setdefault((check["package"], check["kind"]), []).append(check["test"])
    expressions = []
    for (package, kind), names in sorted(groups.items()):
        alternatives = "|".join(sorted(names))
        expressions.append(
            f"(package(={package}) & kind({kind}) & "
            f"test(/(^|::)(?:{alternatives})(::.*)?$/))"
        )
    expression = " | ".join(expressions)
    return "[profile.ci]\ndefault-filter = " + json.dumps(expression) + "\n"


def arguments(checks: list[dict], selection_file: pathlib.Path, prepared_build: pathlib.Path | None = None,
              *, in_place: bool = False) -> list[str]:
    if prepared_build is None:
        source = build_arguments(checks)
    else:
        source = ["--binaries-metadata", str((prepared_build / "binaries-metadata.json").resolve())]
        if not in_place:
            source.extend(["--cargo-metadata", str((prepared_build / "cargo-metadata.json").resolve()),
                           "--workspace-remap", str(ROOT), "--target-dir-remap", str(ROOT / "target")])
    return ["--profile", "ci", *source, "--tool-config-file", f"uqa-performance:{selection_file.resolve()}"]


def extract_archive(archive: pathlib.Path) -> pathlib.Path:
    # Binary-only listing extracts and validates the archive without starting test executables.
    # Discovery and execution then reuse exactly those files without a second extraction.
    capture(
        "cargo", "nextest", "list", "--list-type", "binaries-only", "--message-format", "json",
        "--archive-file", str(archive.resolve()), "--extract-to", str(ROOT),
        "--extract-overwrite", "--workspace-remap", str(ROOT), timeout=600,
    )
    return ROOT / "target/nextest"


def file_sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def runtime_paths(build: dict) -> dict:
    return {key: build[key] for key in ("target-directory", "platforms", "base-output-directories", "linked-paths")}


def binary_identity(suite: dict, build: dict) -> dict:
    path = pathlib.Path(suite["binary-path"]).resolve(strict=True)
    package = suite["package-id"]
    target = pathlib.Path(build["target-directory"])
    # Integration tests can launch package binaries such as usql through CARGO_BIN_EXE_*.
    helpers = {binary["path"]: file_sha256(target / binary["path"])
               for binary in build["non-test-binaries"].get(package, [])}
    return {"path": str(path), "sha256": file_sha256(path), "helpers": helpers,
            "platform": suite["build-platform"], "out_dir": build["build-script-out-dirs"].get(package),
            "build_script": build.get("build-script-info", {}).get(package)}


def check_workspace_commands(build: dict) -> None:
    """Let macOS complete first-launch checks before nextest starts per-test clocks."""
    target = pathlib.Path(build["target-directory"]).resolve(strict=True)
    commands = set()
    for helpers in build["non-test-binaries"].values():
        for helper in helpers:
            if helper["kind"] == "bin-exe":
                executable = (target / helper["path"]).resolve(strict=True)
                executable.relative_to(target)
                commands.add(executable)
    for executable in sorted(commands):
        print(f"Checking workspace command {executable.name} --help", flush=True)
        if not capture(str(executable), "--help"):
            raise ValueError(f"{executable} returned empty help output")


def build_in_place(directory: pathlib.Path, source: list[str], *, check_commands: bool = False) -> tuple[pathlib.Path, dict]:
    """Freeze the worker's actual executables before starting any bounded test listing."""
    directory.mkdir(parents=True, exist_ok=True)
    metadata = directory / "binaries-metadata.json"
    metadata.unlink(missing_ok=True)
    listing_json = capture("cargo", "nextest", "list", "--list-type", "binaries-only",
                           "--message-format", "json", *source)
    listing = json.loads(listing_json)
    if check_commands:
        check_workspace_commands(listing["rust-build-meta"])
    metadata.write_text(listing_json, encoding="utf-8")
    return metadata, listing


def record_workspace(directory: pathlib.Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    record = directory / "workspace.json"
    record.unlink(missing_ok=True)
    workspace_junit = directory / "junit.xml"
    workspace_junit.unlink(missing_ok=True)
    junit = ROOT / "target/nextest/ci/junit.xml"
    junit.unlink(missing_ok=True)
    metadata = directory / "binaries-metadata.json"
    listing = json.loads(metadata.read_text(encoding="utf-8"))
    build = listing["rust-build-meta"]
    binaries = {key: binary_identity(suite, build) for key, suite in listing["rust-binaries"].items()}
    try:
        subprocess.run(["cargo", "nextest", "run", "--profile", "ci",
                        "--binaries-metadata", str(metadata.resolve())], cwd=ROOT, check=True)
    finally:
        if junit.is_file():
            shutil.move(junit, workspace_junit)
    record.write_text(json.dumps({
        "revision": capture("git", "rev-parse", "HEAD"), "run_id": os.environ.get("GITHUB_RUN_ID"),
        "run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"), "junit_sha256": file_sha256(workspace_junit),
        "binaries": binaries, "runtime_paths": runtime_paths(build),
    }), encoding="utf-8")


def binary_filter(suites) -> str:
    if not suites or any(not re.fullmatch(r"[A-Za-z0-9_.:-]+", suite) for suite in suites):
        raise ValueError("unexpected nextest binary ID")
    return " | ".join(f"binary_id(={suite})" for suite in sorted(suites))


def discover_in_place(metadata: pathlib.Path, selection: list[str]) -> dict:
    """Give each executable its own first launch before validating the complete inventory."""
    prepared = json.loads(metadata.read_text(encoding="utf-8"))
    binaries = prepared["rust-binaries"]
    if not binaries:
        raise ValueError("empty nextest binary inventory")
    build = prepared["rust-build-meta"]
    suites = {}
    count = 0
    # On macOS system policy can hold several new executables before their entry points.
    # Start one harness at a time. Keep nextest responsible for its normal and ignored listings.
    for key, binary in binaries.items():
        print(f"Discovering {key}", file=sys.stderr, flush=True)
        listing = json.loads(capture(
            "cargo", "nextest", "list", "--message-format", "json", *selection,
            "-E", binary_filter([key]), timeout=DISCOVERY_TIMEOUT,
        ))
        found = listing["rust-suites"]
        if listing["rust-build-meta"] != build or found.keys() != binaries.keys():
            raise ValueError(f"build identity changed during discovery of {key}")
        suite = found[key]
        if any(suite.get(field) != value for field, value in binary.items()):
            raise ValueError(f"binary identity changed during discovery of {key}")
        if (any(candidate.get("testcases") for name, candidate in found.items() if key != name)
                or listing["test-count"] != len(suite.get("testcases", {}))):
            raise ValueError(f"unexpected test selection during discovery of {key}")
        suites[key] = suite
        count += listing["test-count"]
    return {"rust-build-meta": build, "test-count": count, "rust-suites": suites}


def selected_cases(listing: dict) -> set[tuple[str, str]]:
    return {
        (suite_id, name)
        for suite_id, suite in listing["rust-suites"].items()
        for name, case in suite.get("testcases", {}).items()
        if case["filter-match"]["status"] == "matches"
    }


def passed_cases(path: pathlib.Path, expected: set, *, exact: bool) -> dict:
    root = ET.parse(path).getroot()
    if root.tag != "testsuites" or root.get("failures") != "0" or root.get("errors") != "0":
        raise ValueError(f"unsuccessful nextest report: {path}")
    found = {}
    for suite in root.findall("testsuite"):
        for case in suite.findall("testcase"):
            identity = (suite.attrib["name"], case.attrib["name"])
            if identity not in expected and not exact:
                continue
            if (identity not in expected or identity in found or case.get("classname") != identity[0]
                    or any(child.tag not in {"system-out", "system-err", "properties"} for child in case)):
                raise ValueError(f"unexpected, repeated or unsuccessful nextest case: {identity}")
            found[identity] = case
    missing = expected - found.keys()
    if missing:
        raise ValueError(f"missing nextest results for {len(missing)} cases, including {min(missing)}")
    return found


def run_with_workspace(directory: pathlib.Path, listing: dict, selection: list[str], result: dict,
                       standalone_junit: pathlib.Path) -> None:
    record = json.loads((directory / "workspace.json").read_text(encoding="utf-8"))
    workspace_junit = directory / "junit.xml"
    if (any(record[key] != result[key] for key in ("revision", "run_id", "run_attempt"))
            or file_sha256(workspace_junit) != record["junit_sha256"]):
        raise ValueError("workspace test results do not belong to the current build")
    required = selected_cases(listing)
    build = listing["rust-build-meta"]
    same_runtime = record["runtime_paths"] == runtime_paths(build)
    standalone = set()
    for suite_id in {suite_id for suite_id, _ in required}:
        if not same_runtime or binary_identity(listing["rust-suites"][suite_id], build) != record["binaries"].get(suite_id):
            standalone.add(suite_id)
    separate = {key for key in required if key[0] in standalone}
    shared = required - separate
    completed = passed_cases(workspace_junit, shared, exact=False)
    result["workspace_junit_sha256"] = record["junit_sha256"]
    junit = ROOT / "target/nextest/ci/junit.xml"
    if separate:
        # Nextest intersects the binary filter with the reviewed profile default filter.
        harnesses = binary_filter(standalone)
        subprocess.run(["cargo", "nextest", "run", *selection, "-E", harnesses], cwd=ROOT, check=True)
        completed.update(passed_cases(junit, separate, exact=True))
        shutil.copyfile(junit, standalone_junit)
    # Preserve the original nextest testcase elements, including their timestamps and durations.
    nodes = {}
    root = ET.Element("testsuites", name="Deterministic performance checks", tests=str(len(required)),
                      failures="0", errors="0", skipped="0")
    for (suite, _), case in sorted(completed.items()):
        if suite not in nodes:
            nodes[suite] = ET.SubElement(root, "testsuite", name=suite, failures="0", errors="0", skipped="0")
        nodes[suite].append(case)
    for suite in nodes.values():
        suite.set("tests", str(len(suite)))
    ET.ElementTree(root).write(junit, encoding="utf-8", xml_declaration=True)
    result["workspace_cases"] = len(shared)
    result["standalone_cases"] = len(separate)
    result["standalone_binaries"] = sorted(standalone)
    print(f"Verified {len(shared)} cases from identical workspace executables and {len(separate)} "
          "from separately built executables", file=sys.stderr, flush=True)


def verify_selection(checks: list[dict], listing: dict) -> list[dict]:
    selected = set()
    results = []
    for check in checks:
        pattern = re.compile(r"(^|::)" + re.escape(check["test"]) + r"(::.*)?$")
        matches = []
        for suite_id, suite in listing["rust-suites"].items():
            if suite["package-name"] != check["package"] or suite["kind"] != check["kind"]:
                continue
            for name, case in suite.get("testcases", {}).items():
                if not pattern.search(name):
                    continue
                if case["ignored"] or case["filter-match"]["status"] != "matches":
                    raise ValueError(f"required test is ignored or filtered out: {name}")
                identity = (suite_id, name)
                if identity in selected:
                    raise ValueError(f"test belongs to overlapping checks: {name}")
                selected.add(identity)
                matches.append(name)
        if len(matches) != check["cases"]:
            raise ValueError(
                f"{check['package']}::{check['test']}: expected {check['cases']} "
                f"cases, found {len(matches)}"
            )
        expected_names = {check["test"] + ("::" + name if name else "") for name in check["case_names"]}
        actual_names = {pattern.search(name).group().lstrip(":") for name in matches}
        if actual_names != expected_names:
            raise ValueError(
                f"{check['package']}::{check['test']}: case identities differ; "
                f"missing {sorted(expected_names - actual_names)}, "
                f"unexpected {sorted(actual_names - expected_names)}"
            )
        results.append({
            **check,
            "selected_cases": len(matches),
            "source_sha256": hashlib.sha256((ROOT / check["source"]).read_bytes()).hexdigest(),
        })
    if selected_cases(listing) != selected:
        raise ValueError("nextest selected tests outside the reviewed inventory")
    return results


def report_process_group(group: int) -> None:
    """Report only names and states of this invocation's children, never arguments or environment."""
    if os.name != "posix":
        return
    try:
        snapshot = subprocess.check_output(
            ["ps", "-axo", "pid=,ppid=,pgid=,stat=,comm="],
            text=True, stderr=subprocess.DEVNULL, timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return
    for line in snapshot.splitlines():
        fields = line.split(None, 4)
        if len(fields) == 5 and fields[2] == str(group):
            print(f"discovery process {fields[0]} parent {fields[1]} state {fields[3]} executable {pathlib.Path(fields[4]).name}", file=sys.stderr, flush=True)


class _DiscoveryInterrupted(BaseException):
    """Carry discovery signals past subprocess I/O recovery."""


def capture(*command: str, timeout: float | None = None) -> str:
    if timeout is None:
        return subprocess.check_output(command, cwd=ROOT, text=True).strip()
    process = None
    interruption = None
    cleaning_up = False
    previous_handlers = {}

    def interrupt(signum, _frame):
        nonlocal interruption
        if interruption is None:
            interruption = _DiscoveryInterrupted(f"discovery interrupted by {signal.Signals(signum).name}")
        # Finish acquiring the child handle before raising, and let cleanup finish on repeated signals.
        if process is not None and not cleaning_up:
            raise interruption

    try:
        if os.name == "posix":
            for signum in (signal.SIGINT, signal.SIGTERM):
                previous_handlers[signum] = signal.signal(signum, interrupt)
        # A file prevents a descendant retaining stdout from extending the deadline.
        with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as output:
            try:
                if interruption is not None:
                    raise interruption
                process = subprocess.Popen(command, cwd=ROOT, stdout=output, start_new_session=os.name == "posix")
                if interruption is not None:
                    raise interruption
                process.wait(timeout=timeout)
                output.seek(0)
                text = output.read().strip()
                if process.returncode:
                    raise subprocess.CalledProcessError(process.returncode, command, output=text)
            except BaseException as error:
                cleaning_up = True
                if process is not None:
                    if isinstance(error, subprocess.TimeoutExpired):
                        report_process_group(process.pid)
                    try:
                        if os.name == "posix":
                            os.killpg(process.pid, signal.SIGKILL)
                        else:
                            process.kill()
                    except ProcessLookupError:
                        pass
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        pass
                if isinstance(error, _DiscoveryInterrupted):
                    raise InterruptedError(str(error)) from error
                if isinstance(error, subprocess.TimeoutExpired):
                    raise subprocess.TimeoutExpired(command[:3], timeout) from error
                raise
    finally:
        cleaning_up = True
        for signum, handler in reversed(previous_handlers.items()):
            signal.signal(signum, handler)
    if interruption is not None:
        raise InterruptedError(str(interruption))
    return text


def report(output: pathlib.Path, result: dict) -> None:
    output.mkdir(parents=True, exist_ok=True)
    (output / "summary.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    rows = [
        "## Deterministic performance checks", "",
        f"Result: **{result['status']}**. Revision: `{result['revision']}`.", "",
        "Work and resource bounds are assertions in the referenced tests. Wall time is not an acceptance measurement.",
        "", "| Capability | Check | Selected / required cases |", "| --- | --- | --- |",
    ]
    rows.extend(
        f"| {check['capability']} | `{check['test']}` | {check['selected_cases']} / {check['cases']} |"
        for check in result["checks"]
    )
    if result.get("error"):
        rows.extend(["", "```text", result["error"], "```"])
    markdown = "\n".join(rows) + "\n"
    (output / "summary.md").write_text(markdown, encoding="utf-8")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as stream:
            stream.write(markdown)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=pathlib.Path, default=ROOT / "target/performance-checks")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="validate inventory without building or running")
    mode.add_argument("--build-in-place", action="store_true", help="compile the inventory and retain its nextest binaries on this worker")
    mode.add_argument("--build-archive", type=pathlib.Path, help="compile the inventory's test targets without executing them")
    mode.add_argument("--build-claim-fixture", action="store_true", help="compile the claim example with the archive's package features and test profile")
    mode.add_argument("--archive-file", type=pathlib.Path, help="verify and run an already compiled nextest archive")
    mode.add_argument("--built-in-place", action="store_true", help="verify tests already built in this checkout with a bounded discovery step")
    mode.add_argument("--prepare-workspace", type=pathlib.Path, help="check command startup and retain the exact workspace binaries for nextest")
    mode.add_argument("--record-workspace", type=pathlib.Path, help="run the prepared workspace and record its executable identities and results")
    mode.add_argument("--workspace-results", type=pathlib.Path, help="verify the inventory on the same worker after a successful workspace run")
    args = parser.parse_args()
    if args.prepare_workspace is not None:
        build_in_place(args.prepare_workspace, ["--workspace", "--locked"], check_commands=True)
        return 0
    if args.record_workspace is not None:
        record_workspace(args.record_workspace)
        return 0
    checks = inventory()
    if args.check:
        print(f"{len(checks)} deterministic checks, {sum(check['cases'] for check in checks)} required cases")
        return 0
    if args.build_in_place:
        build_in_place(args.output, ["--profile", "ci", *build_arguments(checks)])
        return 0
    if args.build_archive is not None:
        subprocess.run([
            "cargo", "nextest", "archive", "--profile", "ci", *build_arguments(checks),
            "--archive-file", str(args.build_archive),
        ], cwd=ROOT, check=True)
        return 0
    if args.build_claim_fixture:
        # Keep feature unification and dependency profile overrides identical to the archive.
        subprocess.run([
            "cargo", "build", "--locked", "--profile", "test",
            "--example", "row_claim_contention", *package_arguments(checks),
        ], cwd=ROOT, check=True)
        return 0
    result = {
        "schema_version": 1,
        "revision": capture("git", "rev-parse", "HEAD"),
        "manifest_sha256": hashlib.sha256(MANIFEST.read_bytes()).hexdigest(),
        "runner": {"system": platform.system(), "machine": platform.machine()},
        "rustc": capture("rustc", "--version"),
        "nextest": capture("cargo", "nextest", "--version"),
        "run_id": os.environ.get("GITHUB_RUN_ID"),
        "run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"),
        "timing_acceptance": False,
        "status": "failed", "stage": "discovery", "checks": [],
    }
    try:
        # A build/selection failure must never publish JUnit from an earlier run.
        (ROOT / "target/nextest/ci/junit.xml").unlink(missing_ok=True)
        discovered = args.output / "test-inventory.json"
        discovered.unlink(missing_ok=True)
        standalone_junit = args.output / "standalone-junit.xml"
        standalone_junit.unlink(missing_ok=True)
        args.output.mkdir(parents=True, exist_ok=True)
        selection_file = args.output / "selection.toml"
        selection_file.write_text(selection_config(checks), encoding="utf-8")
        in_place = args.built_in_place or args.workspace_results is not None
        prepared_build = None
        if args.archive_file is not None:
            result["stage"] = "extraction"
            print("Extracting the compiled regression archive", file=sys.stderr, flush=True)
            prepared_build = extract_archive(args.archive_file)
        elif in_place:
            result["stage"] = "build identity"
            prepared_build = args.output
            result["binaries_metadata_sha256"] = file_sha256(prepared_build / "binaries-metadata.json")
        result["stage"] = "discovery"
        selection = arguments(checks, selection_file, prepared_build, in_place=in_place)
        print("Discovering the exact regression inventory", file=sys.stderr, flush=True)
        if in_place:
            listing = discover_in_place(args.output / "binaries-metadata.json", selection)
            listing_text = json.dumps(listing)
        else:
            listing_text = capture(
                "cargo", "nextest", "list", "--message-format", "json", *selection,
                timeout=DISCOVERY_TIMEOUT if prepared_build is not None else None,
            )
            listing = json.loads(listing_text)
        discovered.write_text(listing_text + "\n", encoding="utf-8")
        result["stage"] = "selection"
        result["checks"] = verify_selection(checks, listing)
        result["stage"] = "execution"
        if args.workspace_results is not None:
            run_with_workspace(args.workspace_results, listing, selection, result, standalone_junit)
        else:
            print(f"Executing {sum(check['selected_cases'] for check in result['checks'])} verified regression cases", file=sys.stderr, flush=True)
            subprocess.run(["cargo", "nextest", "run", *selection], cwd=ROOT, check=True)
        result["status"] = "passed"
        result["stage"] = "completed"
    except (ValueError, KeyError, OSError, ET.ParseError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        result["error"] = f"{result['stage']} interrupted by SIGINT" if isinstance(error, KeyboardInterrupt) else str(error)
        print(result["error"], file=sys.stderr)
    finally:
        report(args.output, result)
    return 0 if result["status"] == "passed" else 1


if __name__ == "__main__":
    raise SystemExit(main())
