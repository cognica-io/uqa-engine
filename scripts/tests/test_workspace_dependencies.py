#!/usr/bin/env python3
"""Exercise dependency checks against real Git indexes and commit hooks."""

from __future__ import annotations

import importlib.util
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = pathlib.Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/check-workspace-dependencies.py"


class StagedDependencyTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="uqa-dependency-test-")
        self.addCleanup(self.directory.cleanup)
        self.root = pathlib.Path(self.directory.name)
        (self.root / "scripts").mkdir()
        shutil.copyfile(CHECKER, self.root / "scripts/check-workspace-dependencies.py")
        shutil.copyfile(ROOT / "scripts/check-target-cache-size.py", self.root / "scripts/check-target-cache-size.py")
        shutil.copyfile(ROOT / "scripts/install-git-hooks.sh", self.root / "scripts/install-git-hooks.sh")
        (self.root / ".githooks").mkdir()
        shutil.copyfile(ROOT / ".githooks/pre-commit", self.root / ".githooks/pre-commit")
        (self.root / ".githooks/pre-commit").chmod(0o755)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["core", "sql", "engine"]\nresolver = "2"\n'
        )
        for name in ("core", "sql", "engine"):
            package = self.root / name
            (package / "src").mkdir(parents=True)
            (package / "src/lib.rs").write_text("")
            manifest = (
                f'[package]\nname = "uqa-{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            )
            if name != "core":
                manifest += '\n[dependencies]\nuqa-core = { path = "../core" }\n'
            (package / "Cargo.toml").write_text(manifest)
        self.sql_manifest = (self.root / "sql/Cargo.toml").read_text()
        self.policy = {
            "schema_version": 1,
            "dependency_budgets": {"uqa-sql": 2},
            "runtime_workspace_dependencies": {
                "uqa-core": [],
                "uqa-engine": ["uqa-core"],
                "uqa-sql": ["uqa-core"],
            },
            "transitive_dependency_boundaries": {"uqa-sql": ["uqa-core"]},
            "forbidden_runtime_dependencies": {"uqa-sql": ["storage-driver"]},
            "crate_path_rules": {
                "engine": {
                    "forbidden_paths": ["src/sql.rs", "src/sql"],
                    "forbidden_component_prefixes": ["engine_"],
                }
            },
        }
        self.write_policy()
        self.command("git", "init", "-q")
        self.command("git", "config", "user.name", "Dependency test")
        self.command("git", "config", "user.email", "dependency-test@example.invalid")
        self.command("git", "config", "commit.gpgsign", "false")
        self.command("git", "config", "core.hooksPath", ".githooks")
        self.stage()

    def command(self, *args: str, check: bool = True) -> subprocess.CompletedProcess:
        result = subprocess.run(args, cwd=self.root, capture_output=True, text=True)
        if check:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def write_policy(self) -> None:
        (self.root / "scripts/workspace-dependency-policy.json").write_text(
            json.dumps(self.policy)
        )

    def stage(self) -> None:
        self.command("cargo", "generate-lockfile", "--offline")
        self.command("git", "add", ".")

    def check_index(self) -> subprocess.CompletedProcess:
        return self.command(
            sys.executable, "scripts/check-workspace-dependencies.py", "--staged", check=False
        )

    def add_engine_dependency(self, section: str = "") -> None:
        (self.root / "sql/Cargo.toml").write_text(
            self.sql_manifest + section + 'uqa-engine = { path = "../engine" }\n'
        )

    def add_external_driver(self, owner: str = "sql", section: str = "") -> None:
        driver = self.root / "driver"
        (driver / "src").mkdir(parents=True)
        (driver / "src/lib.rs").write_text("")
        (driver / "Cargo.toml").write_text(
            '[package]\nname = "storage-driver"\nversion = "0.1.0"\nedition = "2021"\n'
        )
        workspace = self.root / "Cargo.toml"
        workspace.write_text(workspace.read_text() + 'exclude = ["driver"]\n')
        manifest = self.root / owner / "Cargo.toml"
        if owner == "core" and not section:
            section = "\n[dependencies]\n"
        manifest.write_text(
            manifest.read_text() + section + 'driver-alias = { package = "storage-driver", path = "../driver" }\n'
        )

    def test_standalone_feature_resolution_uses_the_staged_consumer(self) -> None:
        # SQL can enable the optional engine, but a standalone consumer must not pull it in.
        self.add_engine_dependency()
        sql = self.root / "sql/Cargo.toml"
        sql.write_text(sql.read_text().replace('path = "../engine"', 'path = "../engine", optional = true'))
        consumer = self.root / "client"
        (consumer / "src").mkdir(parents=True)
        (consumer / "src/lib.rs").touch()
        workspace = self.root / "Cargo.toml"
        workspace.write_text(workspace.read_text().replace('"core",', '"client", "core",'))
        manifest = consumer / "Cargo.toml"
        manifest.write_text(
            '[package]\nname = "client"\nversion = "0.1.0"\nedition = "2021"\n'
            '[dependencies]\napi = { package = "uqa-sql", path = "../sql" }\n'
            '[dev-dependencies]\nuqa-engine = { path = "../engine" }\n'
        )
        self.policy["runtime_workspace_dependencies"]["client"] = ["uqa-sql"]
        self.policy["runtime_workspace_dependencies"]["uqa-sql"].append("uqa-engine")
        self.policy["transitive_dependency_boundaries"]["uqa-sql"].append("uqa-engine")
        self.policy["standalone_workspace_dependencies"] = {"client": ["uqa-core", "uqa-sql"]}
        self.write_policy()
        self.stage()
        manifest.write_text(manifest.read_text().replace('path = "../sql"', 'path = "../sql", features = ["uqa-engine"]'))
        staged = self.check_index()
        self.assertEqual(staged.returncode, 0, staged.stderr)
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Standalone build of client unexpectedly includes uqa-engine", result.stderr)

    def test_valid_index_can_be_committed(self) -> None:
        result = self.command("git", "commit", "-m", "Validate crate ownership")
        self.assertIn("Workspace dependency policy OK", result.stdout + result.stderr)

    def test_target_cache_limit_blocks_the_actual_commit(self) -> None:
        result = self.commit_with_target_size(97_656_251)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("target/ exceeds 100 GB", result.stderr)
        self.assertNotEqual(self.command("git", "rev-parse", "--verify", "HEAD", check=False).returncode, 0)

    def test_exact_target_cache_limit_still_runs_dependency_checks(self) -> None:
        result = self.commit_with_target_size(97_656_250)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Workspace dependency policy OK", result.stdout + result.stderr)

    def commit_with_target_size(self, kibibytes: int) -> subprocess.CompletedProcess:
        (self.root / "target").mkdir()
        binaries = self.root / "fake tools"
        binaries.mkdir()
        du = binaries / "du"
        du.write_text(f'#!/bin/sh\nprintf \'{kibibytes}\\t%s\\n\' "$2"\n')
        du.chmod(0o755)
        with mock.patch.dict(os.environ, {"PATH": f"{binaries}{os.pathsep}{os.environ['PATH']}"}):
            return self.command("git", "commit", "-m", "Check target cache limit", check=False)

    def test_unstaged_dependency_does_not_change_the_committed_graph(self) -> None:
        self.add_engine_dependency()
        result = self.check_index()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_unstaged_repair_cannot_hide_a_forbidden_staged_dependency(self) -> None:
        self.add_engine_dependency()
        self.stage()
        (self.root / "sql/Cargo.toml").write_text(self.sql_manifest)
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-engine", result.stderr)

    def test_updating_the_edge_inventory_does_not_waive_a_boundary(self) -> None:
        self.add_engine_dependency()
        self.policy["runtime_workspace_dependencies"]["uqa-sql"].append("uqa-engine")
        self.write_policy()
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("crosses its crate boundary", result.stderr)

    def test_unstaged_policy_changes_cannot_waive_the_staged_boundary(self) -> None:
        self.add_engine_dependency()
        self.stage()
        self.policy["transitive_dependency_boundaries"]["uqa-sql"].append("uqa-engine")
        self.policy["runtime_workspace_dependencies"]["uqa-sql"].append("uqa-engine")
        self.write_policy()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("crosses its crate boundary", result.stderr)

    def test_build_dependencies_obey_the_same_boundary(self) -> None:
        self.add_engine_dependency("\n[build-dependencies]\n")
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-engine", result.stderr)

    def test_target_dependencies_are_checked_on_other_platforms(self) -> None:
        self.add_engine_dependency('\n[target.\'cfg(windows)\'.dependencies]\n')
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-engine", result.stderr)

    def test_external_provider_is_rejected_through_a_workspace_dependency(self) -> None:
        self.add_external_driver(owner="core")
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-core -> storage-driver", result.stderr)

    def test_external_build_and_platform_providers_are_rejected(self) -> None:
        self.add_external_driver()
        for section in ("\n[build-dependencies]\n", '\n[target.\'cfg(windows)\'.dependencies]\n'):
            with self.subTest(section=section):
                (self.root / "sql/Cargo.toml").write_text(
                    self.sql_manifest + section
                    + 'driver-alias = { package = "storage-driver", path = "../driver" }\n'
                )
                self.stage()
                result = self.check_index()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("uqa-sql -> storage-driver", result.stderr)

    def test_development_provider_fixture_does_not_create_a_runtime_edge(self) -> None:
        self.add_external_driver(section="\n[dev-dependencies]\n")
        self.stage()
        result = self.check_index()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_all_dependency_rule_rejects_aliased_development_providers(self) -> None:
        self.add_external_driver(section="\n[dev-dependencies]\n")
        self.policy["forbidden_dependencies"] = {"uqa-sql": ["storage-driver"]}
        self.write_policy()
        for section in ("\n[dev-dependencies]\n", '\n[target.\'cfg(windows)\'.dev-dependencies]\n'):
            with self.subTest(section=section):
                (self.root / "sql/Cargo.toml").write_text(
                    self.sql_manifest + section
                    + 'driver-alias = { package = "storage-driver", path = "../driver" }\n'
                )
                self.stage()
                result = self.command("git", "commit", "-m", "Invalid provider fixture", check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("uqa-sql -> storage-driver", result.stderr)

    def test_all_dependency_rule_follows_development_edges_through_workspace_crates(self) -> None:
        self.add_external_driver(owner="core", section="\n[dev-dependencies]\n")
        self.policy["forbidden_dependencies"] = {"uqa-sql": ["storage-driver"]}
        self.write_policy()
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-core -> storage-driver", result.stderr)

    def test_unstaged_development_policy_and_manifest_repairs_do_not_bypass_the_hook(self) -> None:
        self.add_external_driver(section="\n[dev-dependencies]\n")
        self.policy["forbidden_dependencies"] = {"uqa-sql": ["storage-driver"]}
        self.write_policy()
        self.stage()
        (self.root / "sql/Cargo.toml").write_text(self.sql_manifest)
        self.policy["forbidden_dependencies"] = {}
        self.write_policy()
        result = self.command("git", "commit", "-m", "Invalid provider fixture", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> storage-driver", result.stderr)

    def test_unstaged_external_provider_removal_cannot_bypass_the_hook(self) -> None:
        self.add_external_driver()
        self.stage()
        (self.root / "sql/Cargo.toml").write_text(self.sql_manifest)
        self.policy["forbidden_runtime_dependencies"] = {}
        self.write_policy()
        result = self.command("git", "commit", "-m", "Invalid provider dependency", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> storage-driver", result.stderr)

    def test_installer_activates_the_versioned_hook_and_is_idempotent(self) -> None:
        self.command("git", "config", "--local", "--unset", "core.hooksPath")
        self.command("sh", "scripts/install-git-hooks.sh")
        self.command("sh", "scripts/install-git-hooks.sh")
        self.assertEqual(self.command("git", "config", "--local", "--get", "core.hooksPath").stdout.strip(), ".githooks")
        self.add_engine_dependency()
        self.stage()
        result = self.command("git", "commit", "-m", "Invalid dependency", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-engine", result.stderr)

    def test_installer_preserves_custom_hook_configuration(self) -> None:
        self.command("git", "config", "--local", "core.hooksPath", "custom-hooks")
        result = self.command("sh", "scripts/install-git-hooks.sh", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.command("git", "config", "--get", "core.hooksPath").stdout.strip(), "custom-hooks")

    def test_installer_preserves_an_existing_default_hook(self) -> None:
        self.command("git", "config", "--local", "--unset", "core.hooksPath")
        hook = self.root / ".git/hooks/pre-commit"
        hook.write_text("#!/bin/sh\nexit 0\n")
        result = self.command("sh", "scripts/install-git-hooks.sh", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(hook.read_text(), "#!/bin/sh\nexit 0\n")

    def test_hook_rejects_a_commit_with_a_forbidden_edge(self) -> None:
        self.add_engine_dependency()
        self.stage()
        result = self.command("git", "commit", "-m", "Invalid dependency", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("uqa-sql -> uqa-engine", result.stderr)
        self.assertNotEqual(self.command("git", "rev-parse", "--verify", "HEAD", check=False).returncode, 0)

    def test_hook_rejects_redundant_crate_prefixes_in_nested_paths(self) -> None:
        path = self.root / "engine/src/session/engine_portals/mod.rs"
        path.parent.mkdir(parents=True)
        path.write_text("")
        self.stage()
        result = self.command("git", "commit", "-m", "Invalid module ownership", check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("engine/src/session/engine_portals/mod.rs", result.stderr)
        self.assertIn("Redundant crate prefix", result.stderr)

    def test_unstaged_rename_cannot_hide_an_invalid_staged_name(self) -> None:
        path = self.root / "engine/src/engine_catalog.rs"
        path.write_text("")
        self.stage()
        path.rename(path.with_name("catalog.rs"))
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("engine/src/engine_catalog.rs", result.stderr)

    def test_unstaged_forbidden_source_does_not_change_the_commit(self) -> None:
        (self.root / "engine/src/sql.rs").write_text("")
        result = self.check_index()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        working = self.command(sys.executable, "scripts/check-workspace-dependencies.py", check=False)
        self.assertNotEqual(working.returncode, 0)
        self.assertIn("engine/src/sql.rs", working.stderr)

    def test_sql_file_and_directory_are_both_rejected(self) -> None:
        (self.root / "engine/src/sql.rs").write_text("")
        (self.root / "engine/src/sql").mkdir()
        (self.root / "engine/src/sql/plan.rs").write_text("")
        self.stage()
        result = self.check_index()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("engine/src/sql.rs", result.stderr)
        self.assertIn("engine/src/sql/plan.rs", result.stderr)

    def test_source_rule_does_not_match_other_crates_or_similar_components(self) -> None:
        (self.root / "sql/src/engine_functions.rs").write_text("")
        (self.root / "engine/src/sql_registry.rs").write_text("")
        (self.root / "engine/src/query_engine.rs").write_text("")
        self.stage()
        result = self.check_index()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class DependencyPathTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        spec = importlib.util.spec_from_file_location("dependency_checker", CHECKER)
        cls.checker = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.checker)

    def test_forbidden_transitive_dependency_reports_the_complete_path(self) -> None:
        graph = {"sql": ["shared"], "shared": ["engine"], "engine": []}
        policy = {"transitive_dependency_boundaries": {"sql": ["shared"]}}
        errors = self.checker.boundary_errors(graph, policy)
        self.assertEqual(len(errors), 1)
        self.assertIn("sql -> shared -> engine", errors[0])

    def test_cycle_is_rejected_even_when_all_edges_are_listed(self) -> None:
        graph = {"sql": ["shared"], "shared": ["sql"]}
        policy = {"transitive_dependency_boundaries": {"sql": ["sql", "shared"]}}
        errors = self.checker.boundary_errors(graph, policy)
        self.assertEqual(errors, ["Dependency cycle: sql -> shared -> sql"])


if __name__ == "__main__":
    unittest.main()
