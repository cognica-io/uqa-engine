#!/usr/bin/env python3
"""Check crate boundaries against the working tree or the Git index."""

from __future__ import annotations

import difflib
import argparse
import json
import pathlib
import subprocess
import sys
import tempfile


ROOT = pathlib.Path(__file__).resolve().parents[1]
POLICY_PATH = ROOT / "scripts" / "workspace-dependency-policy.json"


def cargo_metadata(root: pathlib.Path = ROOT) -> dict[str, object]:
    result = subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked", "--offline"],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(result.stdout)


def declared_dependencies(
    metadata: dict[str, object], *, include_development: bool = False
) -> dict[str, list[str]]:
    packages = metadata["packages"]
    workspace_members = set(metadata["workspace_members"])
    workspace_packages = [package for package in packages if package["id"] in workspace_members]
    return {
        package["name"]: sorted(
            {
                dependency["name"]
                for dependency in package["dependencies"]
                if include_development or dependency["kind"] != "dev"
            }
        )
        for package in sorted(workspace_packages, key=lambda item: item["name"])
    }


def runtime_workspace_dependencies(metadata: dict[str, object]) -> dict[str, list[str]]:
    dependencies = declared_dependencies(metadata)
    return {
        owner: [dependency for dependency in declared if dependency in dependencies]
        for owner, declared in dependencies.items()
    }


def pretty(value: dict[str, list[str]]) -> list[str]:
    return json.dumps(value, indent=2, sort_keys=True).splitlines(keepends=True)


def boundary_errors(actual: dict[str, list[str]], policy: dict[str, object]) -> list[str]:
    errors = []
    for owner, allowed in sorted(policy.get("transitive_dependency_boundaries", {}).items()):
        if owner not in actual:
            errors.append(f"Dependency boundary names missing crate {owner}")
            continue
        pending = [(owner, [owner])]
        visited = set()
        while pending:
            node, path = pending.pop()
            if node in visited:
                continue
            visited.add(node)
            for dependency in actual.get(node, []):
                chain = path + [dependency]
                if dependency in path:
                    errors.append("Dependency cycle: " + " -> ".join(chain))
                elif dependency not in allowed:
                    errors.append(f"{owner} crosses its crate boundary: " + " -> ".join(chain))
                else:
                    pending.append((dependency, chain))
    return errors


def forbidden_dependency_errors(
    dependencies: dict[str, list[str]], policy: dict[str, object],
    rule_key: str = "forbidden_runtime_dependencies",
) -> list[str]:
    """Follow workspace edges and reject prohibited workspace or external packages."""
    errors = []
    for owner, forbidden in sorted(policy.get(rule_key, {}).items()):
        if owner not in dependencies:
            errors.append(f"Forbidden dependency rule names missing crate {owner}")
            continue
        pending = [(owner, [owner])]
        visited = set()
        while pending:
            node, path = pending.pop()
            if node in visited:
                continue
            visited.add(node)
            for dependency in dependencies.get(node, []):
                chain = path + [dependency]
                if dependency in forbidden:
                    errors.append(f"{owner} depends on a forbidden package: " + " -> ".join(chain))
                elif dependency in dependencies:
                    pending.append((dependency, chain))
    return errors


def source_path_errors(policy: dict[str, object], paths: list[str]) -> list[str]:
    errors = []
    for scope, rule in sorted(policy.get("crate_path_rules", {}).items()):
        root = pathlib.PurePosixPath(scope)
        forbidden_paths = [pathlib.PurePosixPath(path) for path in rule.get("forbidden_paths", [])]
        prefixes = tuple(rule.get("forbidden_component_prefixes", []))
        for path in sorted(set(paths)):
            candidate = pathlib.PurePosixPath(path)
            if not candidate.is_relative_to(root):
                continue
            relative = candidate.relative_to(root)
            if any(relative == forbidden or forbidden in relative.parents for forbidden in forbidden_paths):
                errors.append(f"Crate source ownership violation: {path}")
            elif prefixes and any(part.startswith(prefixes) for part in relative.parts):
                errors.append(f"Redundant crate prefix in file or directory: {path}")
    return errors


def standalone_errors(
    root: pathlib.Path, metadata: dict[str, object], policy: dict[str, object], *, offline: bool
) -> list[str]:
    """Resolve each consumer separately so workspace feature unification cannot hide a new edge."""
    workspace = set(metadata["workspace_members"])
    members = {pkg["name"] for pkg in metadata["packages"] if pkg["id"] in workspace}
    errors = []
    for owner, expected in policy.get("standalone_workspace_dependencies", {}).items():
        if owner not in members:
            errors.append(f"Standalone dependency rule names missing crate {owner}")
            continue
        command = [
            "cargo", "tree", "--locked", "--package", owner, "--edges", "normal,build",
            "--prefix", "none", "--format", "{p}", "--color", "never",
        ]
        if offline:
            command.append("--offline")
        result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=True)
        packages = {line.split()[0] for line in result.stdout.splitlines() if line.strip()}
        if owner not in packages:
            errors.append(f"Cargo did not resolve standalone crate {owner}")
            continue
        resolved = (packages & members) - {owner}
        for name in sorted(resolved - set(expected)):
            errors.append(f"Standalone build of {owner} unexpectedly includes {name}")
        for name in sorted(set(expected) - resolved):
            errors.append(f"Standalone build of {owner} no longer includes {name}")
    return errors


def check(
    policy: dict[str, object], metadata: dict[str, object], paths: list[str],
    *, root: pathlib.Path = ROOT, offline: bool = False,
) -> int:
    if policy.get("schema_version") != 1:
        print(f"Unsupported dependency policy schema: {policy.get('schema_version')}", file=sys.stderr)
        return 2

    expected = policy["runtime_workspace_dependencies"]
    actual = runtime_workspace_dependencies(metadata)
    failed = False
    if actual != expected:
        failed = True
        print("Workspace dependency policy changed:", file=sys.stderr)
        print(
            "".join(
                difflib.unified_diff(
                    pretty(expected),
                    pretty(actual),
                    fromfile=str(POLICY_PATH),
                    tofile="cargo metadata",
                )
            ),
            file=sys.stderr,
        )

    for crate, budget in sorted(policy["dependency_budgets"].items()):
        count = len(actual.get(crate, []))
        if count > budget:
            failed = True
            print(
                f"{crate} has {count} runtime workspace dependencies; budget is {budget}",
                file=sys.stderr,
            )

    for error in (
        boundary_errors(actual, policy)
        + forbidden_dependency_errors(declared_dependencies(metadata), policy)
        + forbidden_dependency_errors(
            declared_dependencies(metadata, include_development=True),
            policy,
            "forbidden_dependencies",
        )
        + source_path_errors(policy, paths)
        + standalone_errors(root, metadata, policy, offline=offline)
    ):
        failed = True
        print(error, file=sys.stderr)

    if failed:
        print(
            "Update architecture first, then change the policy in the same review if the new edge is intentional.",
            file=sys.stderr,
        )
        return 1

    print(
        "Workspace dependency policy OK "
        f"({sum(map(len, actual.values()))} runtime edges across {len(actual)} crates)"
    )
    return 0


def index_bytes(root: pathlib.Path, path: str) -> bytes:
    return subprocess.check_output(["git", "show", f":{path}"], cwd=root)


def check_staged(root: pathlib.Path) -> int:
    unmerged = subprocess.check_output(["git", "ls-files", "--unmerged", "-z"], cwd=root)
    if unmerged:
        print("Resolve index conflicts before checking crate dependencies.", file=sys.stderr)
        return 1
    paths = subprocess.check_output(["git", "ls-files", "-z"], cwd=root).decode().split("\0")
    policy = json.loads(index_bytes(root, "scripts/workspace-dependency-policy.json"))
    # Cargo discovers targets by path; source contents do not affect dependency metadata.
    # Materialize index manifests and target placeholders so unstaged edits cannot change the result.
    with tempfile.TemporaryDirectory(prefix="uqa-dependency-index-") as directory:
        snapshot = pathlib.Path(directory)
        for path in filter(None, paths):
            name = pathlib.PurePosixPath(path).name
            if name not in {"Cargo.toml", "Cargo.lock"} and not path.endswith(".rs"):
                continue
            destination = snapshot / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            if name in {"Cargo.toml", "Cargo.lock"}:
                destination.write_bytes(index_bytes(root, path))
            else:
                destination.touch()
        return check(policy, cargo_metadata(snapshot), paths, root=snapshot, offline=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staged", action="store_true", help="validate the exact Git index")
    args = parser.parse_args()
    try:
        if args.staged:
            return check_staged(ROOT)
        policy = json.loads(POLICY_PATH.read_text(encoding="utf-8"))
        paths = subprocess.check_output(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"], cwd=ROOT
        ).decode().split("\0")
        paths = [path for path in paths if path and (ROOT / path).is_file()]
        return check(policy, cargo_metadata(), paths)
    except subprocess.CalledProcessError as error:
        detail = error.stderr
        if isinstance(detail, bytes):
            detail = detail.decode(errors="replace")
        print(detail or str(error), file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError) as error:
        print(f"Cannot validate crate dependencies: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
