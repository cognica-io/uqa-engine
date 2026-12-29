#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

import json
import os
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


GITHUB = Path(__file__).resolve().parents[2] / ".github"
ACTION = "actions/setup-sccache"


def definition(path):
    return json.loads(subprocess.check_output([
        "perl", "-MCPAN::Meta::YAML=LoadFile", "-MJSON::PP=encode_json", "-e",
        "print encode_json(LoadFile($ARGV[0]))", str(path),
    ]))


class CompilerCacheTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / ACTION).mkdir(parents=True)
        (self.root / ACTION / "cache-rustc").symlink_to(GITHUB / ACTION / "cache-rustc")
        (self.root / "scripts").mkdir()
        # Exercise the action without a network download. The installer has its own archive tests.
        (self.root / "scripts/install-pinned-tool.sh").write_text(
            'printf "%s\\n" "$@" > "$RUNNER_TEMP/install"\n'
        )
        self.action = definition(GITHUB / ACTION / "action.yml")

    def configure(self, os_name, arch, worker, repository, size=None):
        temp = Path(tempfile.mkdtemp(dir=self.root))
        env = dict(os.environ, RUNNER_OS=os_name, RUNNER_ARCH=arch, RUNNER_TEMP=str(temp),
                   RUNNER_TOOL_CACHE=str(self.root / worker), GITHUB_REPOSITORY_ID=repository,
                   GITHUB_ENV=str(temp / "env"), GITHUB_OUTPUT=str(temp / "output"),
                   GITHUB_ACTION_PATH=str(self.root / ACTION),
                   LINUX_CACHE_SIZE=size or self.action["inputs"]["linux-cache-size"]["default"])
        (temp / "output").touch()
        step, = self.action["runs"]["steps"]
        self.assertEqual(step["env"]["LINUX_CACHE_SIZE"], "${{ inputs.linux-cache-size }}")
        subprocess.run(["bash", "-e", "-o", "pipefail", "-c", step["run"]],
                       env=env, check=True, capture_output=True)
        url, checksum, member = (temp / "install").read_text().splitlines()
        archive, tool = member.split("/")
        self.assertEqual(tool, "sccache")
        self.assertTrue(url.endswith(f"/{archive}.tar.gz"))
        self.assertRegex(checksum, r"^[0-9a-f]{64}$")
        settings = dict(line.split("=", 1) for line in (temp / "env").read_text().splitlines())
        wrapper = "RUSTC_WORKSPACE_WRAPPER" if os_name == "Linux" else "RUSTC_WRAPPER"
        self.assertEqual(Path(settings[wrapper]), self.root / ACTION / "cache-rustc")
        self.assertEqual({key for key in settings if key.endswith("_WRAPPER")}, {wrapper})
        self.assertEqual(settings["SCCACHE_IDLE_TIMEOUT"], "0")
        config, socket = Path(settings["SCCACHE_CONF"]), Path(settings["SCCACHE_SERVER_UDS"])
        self.assertEqual(config.read_bytes(), b"")
        self.assertIn(temp, socket.parents)
        self.assertIn(temp, config.parents)
        self.assertNotIn(Path(settings["SCCACHE_DIR"]), socket.parents)
        self.assertNotIn(Path(settings["SCCACHE_DIR"]), config.parents)
        return settings, (temp / "output").read_text().strip(), archive

    def test_persistent_cache_is_private_to_runner_and_repository(self):
        a, output, archive = self.configure("macOS", "ARM64", "one", "100")
        self.assertTrue(archive.endswith("-aarch64-apple-darwin"))
        self.assertEqual(output, "")
        self.assertEqual(a["SCCACHE_CACHE_SIZE"], "48G")
        b, _, _ = self.configure("macOS", "ARM64", "one", "100")
        self.assertEqual(a["SCCACHE_DIR"], b["SCCACHE_DIR"])
        self.assertNotEqual(a["SCCACHE_SERVER_UDS"], b["SCCACHE_SERVER_UDS"])
        for worker, repository in (("two", "100"), ("one", "200")):
            c, _, _ = self.configure("macOS", "ARM64", worker, repository)
            self.assertNotEqual(a["SCCACHE_DIR"], c["SCCACHE_DIR"])

    def test_hosted_cache_bounds_the_workspace_compiler_store(self):
        for requested, expected in ((None, "512M"), ("1G", "1G")):
            settings, output, archive = self.configure("Linux", "X64", "hosted", "100", requested)
            self.assertTrue(archive.endswith("-x86_64-unknown-linux-musl"))
            self.assertEqual(settings["SCCACHE_CACHE_SIZE"], expected)
            self.assertEqual(output, "archive=" + settings["SCCACHE_DIR"])
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            self.configure("macOS", "X64", "one", "100")
        self.assertIn(b"Unsupported sccache platform", failure.exception.stderr)

    def test_cargo_entry_point_preserves_compiler_and_arguments(self):
        settings, _, _ = self.configure("Linux", "X64", "hosted", "100")
        tool = self.root / "sccache"
        tool.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\n')
        tool.chmod(0o755)
        args = ["/path with spaces/rustc", "--crate-name", "example", "--out-dir", "build dir"]
        result = subprocess.check_output([settings["RUSTC_WORKSPACE_WRAPPER"], *args], text=True,
                                         env=dict(os.environ, PATH=str(self.root)))
        self.assertEqual(result.splitlines(), args)

    def test_shutdown_reports_unintended_native_compilations(self):
        tool = self.root / "sccache"
        tool.write_text('#!/bin/sh\ncase "$1" in\n'
                        '  --show-stats) printf "%s" "$REPORT" ;;\n'
                        '  --stop-server) echo stopped ;;\n'
                        '  *) exit 1 ;;\nesac\n')
        tool.chmod(0o755)
        stats = {"cache_hits": {"counts": {"Rust": 1}}, "cache_misses": {"counts": {}},
                 "cache_errors": {"counts": {}}}
        address = str(self.root / "socket")
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(address)
            for metric, language in ((None, None), ("cache_hits", "C/C++"), ("cache_misses", "Assembler"),
                                     ("cache_errors", "Assembler")):
                with self.subTest(metric=metric, language=language):
                    sample = dict(stats)
                    if metric:
                        sample[metric] = {"counts": {language: 1}}
                    env = dict(os.environ, PATH=str(self.root), REPORT=json.dumps({"stats": sample}),
                               SCCACHE_SERVER_UDS=address)
                    result = subprocess.run([sys.executable, str(GITHUB / ACTION / "finish.py")], env=env,
                                            text=True, capture_output=True)
                    self.assertEqual(result.stdout.strip(), "stopped")
                    if metric:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(language, result.stderr)
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cache_shutdown_bounds_both_commands_and_propagates_timeouts(self):
        finish = runpy.run_path(str(GITHUB / ACTION / "finish.py"))["finish"]
        address = str(self.root / "socket")
        with socket.socket(socket.AF_UNIX) as server, mock.patch.dict(os.environ, SCCACHE_SERVER_UDS=address):
            server.bind(address)
            for stalled in ("--show-stats", "--stop-server"):
                with self.subTest(stalled=stalled):
                    def command(args, *, timeout=None, **kwargs):
                        if args[1] == stalled:
                            raise subprocess.TimeoutExpired(args, timeout)
                        return subprocess.CompletedProcess(args, 0, stdout=b"{}")

                    with mock.patch.object(subprocess, "run", side_effect=command) as run:
                        with self.assertRaises(subprocess.TimeoutExpired) as failure:
                            finish()
                    self.assertEqual(failure.exception.cmd[1], stalled)
                    self.assertEqual([call.args[0][1] for call in run.call_args_list],
                                     ["--show-stats", "--stop-server"])
                    for call in run.call_args_list:
                        self.assertGreater(call.kwargs.get("timeout") or 0, 0)

    def test_main_jobs_restore_before_compilation_and_report_even_on_failure(self):
        for workflow, names in (("workspace-tests", {"build", "features"}),
                                ("c-bindings", {"consumers"}), ("fdw-features", {"features"})):
            document = definition(GITHUB / "workflows" / f"{workflow}.yml")
            self.assertEqual(document["env"]["RUSTC_WRAPPER"], "")
            self.assertEqual(document["env"]["CARGO_INCREMENTAL"], "0")
            for job, spec in document["jobs"].items():
                steps = spec.get("steps", [])
                matches = [i for i, step in enumerate(steps) if step.get("uses") == "./.github/" + ACTION]
                with self.subTest(workflow=workflow, job=job):
                    if job not in names:
                        self.assertFalse(matches)
                        continue
                    index, = matches
                    setup, restore = steps[index:index + 2]
                    self.assertEqual(setup["id"], "compiler-cache")
                    self.assertEqual(setup["if"], "github.event_name == 'push' && github.ref == 'refs/heads/main'")
                    self.assertEqual(restore["uses"], "Swatinem/rust-cache@v2")
                    self.assertEqual(restore["env"]["RUSTC_WRAPPER"], "")
                    self.assertEqual(restore["env"]["RUSTC_WORKSPACE_WRAPPER"], "")
                    self.assertEqual(restore["with"]["cache-targets"], "true")
                    self.assertEqual(restore["with"]["cache-directories"], "${{ steps.compiler-cache.outputs.archive }}")
                    self.assertEqual(steps[-1]["if"], "always() && steps.compiler-cache.outcome == 'success'")
                    self.assertEqual(steps[-1]["run"], f"python3 .github/{ACTION}/finish.py")
