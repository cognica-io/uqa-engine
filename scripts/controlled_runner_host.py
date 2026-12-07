#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Operator-installed Linux host adapter for isolated performance execution."""

from __future__ import annotations

from contextlib import contextmanager, nullcontext
import hashlib
import json
import math
import os
from pathlib import Path
import pwd
import shutil
import subprocess
import time

from controlled_performance import analytical_observations, claim_observations
from performance_noise import ANALYTICAL_FILTER
from controlled_performance_resources import (
    MeasurementResources, restrict_workqueues, verify_workqueues, workqueue_mask,
)
from performance_qualification import QualificationError, digest
from performance_ec2_capacity import validate_guest, validate_instance
from benchmark_features import feature_arguments


WORK = Path("/var/lib/uqa-performance/work")
REPOSITORY = WORK / "repository"
CONTROL = Path("/var/lib/uqa-performance/controller")
BINARY_ROOT = Path("/opt/uqa-performance/binaries")
MIN_BUILD_FREE_BYTES = 32 * 1024 ** 3
BENCH_CPUS = "8-15"
MEASUREMENT_SLICE = "uqa_performance.slice"
REVISION_PATTERN = r"[0-9a-f]{40}"
RUN_ID_PATTERN = r"[A-Za-z0-9][A-Za-z0-9-]{0,63}"
BUILD_MINUTES = 150
MEASUREMENT_MINUTES = 45
EVIDENCE_MINUTES = 5
CONTROLLER_MINUTES = BUILD_MINUTES + MEASUREMENT_MINUTES + EVIDENCE_MINUTES


def command(*args: str, cwd: Path | None = None) -> str:
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def file_hash(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


class ControlledHost:
    def __init__(self, run_id: str, config: dict):
        self.run_id, self.config = run_id, config
        self.phase = "build"
        self.deadline = time.monotonic() + BUILD_MINUTES * 60
        self.output = CONTROL / "runs" / run_id
        self.output.mkdir(parents=True, exist_ok=False)
        self.workspace = WORK / "measurement" / run_id
        self.account = pwd.getpwnam("uqa-bench")
        rustup = Path(self.account.pw_dir) / ".cargo" / "bin" / "rustup"
        # Resolve the operator's tools once; checked-out toolchain files cannot change them.
        self.rust_bin = Path(command("runuser", "-u", "uqa-bench", "--", str(rustup),
                                     "which", "cargo", cwd=Path(self.account.pw_dir))).parent
        self.counter = 0
        self.boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
        self.toolchain = {name: command("runuser", "-u", "uqa-bench", "--", path, flag)
                          for name, path, flag in (
                              ("rustc", str(self.rust_bin / "rustc"), "-vV"),
                              ("cargo", str(self.rust_bin / "cargo"), "--version"),
                              ("cc", "/usr/bin/gcc", "--version"),
                              ("ld", "/usr/bin/ld", "--version"))}
        self.build_environment = digest({"toolchain": self.toolchain, "profile": "bench",
                                         "incremental": False, "features": "default + target-required",
                                         "source_policy": "one canonical build checkout", "schema": 3})
        self.make_writable(self.workspace)

    def make_writable(self, path: Path):
        path.mkdir(parents=True, exist_ok=True)
        os.chown(path, self.account.pw_uid, self.account.pw_gid, follow_symlinks=False)

    def progress(self, stage: str, **details):
        record = {"stage": stage, **details}
        (self.output / "progress.json").write_text(json.dumps(record) + "\n")
        print(json.dumps(record), flush=True)

    def git(self, *args: str, cwd: Path = REPOSITORY) -> str:
        return command("runuser", "-u", "uqa-bench", "--", "git", *args, cwd=cwd)

    def source(self, revision: str, role: str) -> Path:
        # Claims read only their private temporary files. Reuse their checkout for the
        # candidate; the analytical release keeps its own runtime manifest checkout.
        path = REPOSITORY if role == "reference" else WORK / "claims-reference-source"
        if path.exists():
            if self.git("status", "--porcelain", cwd=path):
                raise QualificationError(f"unexpected modified source tree: {role}")
            self.git("checkout", "--detach", revision, cwd=path)
        else:
            self.git("worktree", "add", "--detach", str(path), revision)
        if self.git("rev-parse", "HEAD", cwd=path) != revision:
            raise QualificationError("source revision differs from the requested commit")
        return path

    def remaining_seconds(self) -> int:
        seconds = math.ceil(self.deadline - time.monotonic())
        if seconds <= 0:
            raise QualificationError(f"controlled {self.phase} exceeded its time budget")
        return seconds

    def unit(self, label: str, argv: list[str], cwd: Path, *, measurement: bool = False,
             writable: Path | None = None, environment: dict | None = None,
             measurement_cpus: str = BENCH_CPUS) -> Path:
        self.counter += 1
        stdout = self.output / (label + ".stdout")
        stderr = self.output / (label + ".stderr")
        runtime = self.remaining_seconds()
        args = ["systemd-run", "--wait", "--pipe", "--collect",
                f"--unit=uqa-perf-{self.run_id}-{self.counter}", "--uid=uqa-bench",
                f"--working-directory={cwd}", "--property=NoNewPrivileges=yes",
                "--property=KillMode=control-group", "--property=MemorySwapMax=0",
                "--property=IPAddressDeny=169.254.169.254/32",
                f"--setenv=PATH={self.rust_bin}:/usr/local/bin:/usr/bin:/bin"]
        if measurement:
            if writable is None:
                raise QualificationError("measurement output directory is required")
            runtime = min(300, runtime)
            args += ["--quiet", f"--slice={MEASUREMENT_SLICE}", f"--property=AllowedCPUs={measurement_cpus}",
                     f"--property=CPUAffinity={measurement_cpus}", "--property=PrivateNetwork=yes",
                     "--property=PrivateTmp=yes", "--property=ProtectSystem=strict",
                     "--property=ProtectHome=yes", f"--property=ReadWritePaths={writable}",
                     "--property=TasksMax=256"]
        args.append(f"--property=RuntimeMaxSec={runtime}")
        args += [f"--setenv={name}={value}" for name, value in (environment or {}).items()]
        group = Path("/sys/fs/cgroup") / MEASUREMENT_SLICE / f"uqa-perf-{self.run_id}-{self.counter}.service"
        resources = (MeasurementResources(group, self.output / (label + ".resources.json"), measurement_cpus,
                                         executable=Path(argv[0]), benchmark_log=stderr)
                     if measurement else nullcontext())
        workload = ["/usr/bin/setarch", "--addr-no-randomize", *argv] if measurement else argv
        with resources, stdout.open("wb") as out, stderr.open("wb") as err:
            result = subprocess.run([*args, *workload], stdout=out, stderr=err, check=False)
            if result.returncode:
                raise QualificationError(f"{label} failed ({result.returncode}); see retained stderr")
        return stdout

    def build(self, revision: str, role: str, claims: bool) -> dict:
        self.progress("build", role=role, revision=revision)
        source_tree = self.git("rev-parse", revision + "^{tree}")
        expected = {"analytical_comparison", "row_claim_contention"} if claims else {"analytical_comparison"}
        for record in BINARY_ROOT.glob("*/artifacts.json"):
            cached = json.loads(record.read_text())
            if set(cached) == expected and all(item["revision"] == revision
                    and item.get("build_environment") == self.build_environment
                    and item.get("source_path") == str(REPOSITORY.resolve())
                    and item.get("source_tree") == source_tree
                    and file_hash(Path(item["path"])) == item["sha256"] for item in cached.values()):
                (self.output / (role + "-build.json")).write_text(json.dumps(cached, indent=2) + "\n")
                return cached
        # Cargo fingerprints are shared by workspace targets. A second checkout's old timestamps can make another revision's executable appear fresh.
        source = self.source(revision, "reference")
        with self.build_cache(source, role) as target:
            metadata_output = self.unit("metadata-" + role,
                [str(self.rust_bin / "cargo"), "metadata", "--no-deps", "--format-version", "1", "--locked", "--offline"],
                source)
            metadata = json.loads(metadata_output.read_text())
            args = [str(self.rust_bin / "cargo"), "build", "--profile", "bench", "--locked", "-p", "uqa-engine",
                    "--bench", "analytical_comparison", "--message-format=json-render-diagnostics",
                    *feature_arguments(metadata, "uqa-engine", "analytical_comparison")]
            if claims:
                args += ["-p", "uqa-execution", "--example", "row_claim_contention"]
            output = self.unit("build-" + role, args, source, environment={
                "CARGO_INCREMENTAL": "0", "CARGO_TARGET_DIR": str(target),
                "CC": "ccache gcc", "CXX": "ccache g++"})
            artifacts = {}
            for line in output.read_text().splitlines():
                row = json.loads(line)
                name = row.get("target", {}).get("name")
                if row.get("reason") != "compiler-artifact" or not row.get("executable"):
                    continue
                if name not in {"analytical_comparison", "row_claim_contention"}:
                    continue
                manifest_path = Path(row["manifest_path"]).resolve()
                source_path = Path(row["target"]["src_path"]).resolve()
                if not manifest_path.is_relative_to(source.resolve()) or not source_path.is_relative_to(source.resolve()):
                    raise QualificationError("Cargo artifact does not belong to the canonical source checkout")
                profile = row["profile"]
                if profile["opt_level"] != "3" or profile["debug_assertions"]:
                    raise QualificationError("timing requires the optimized benchmark profile")
                binary = Path(row["executable"]).resolve()
                if not binary.is_relative_to(target.resolve()):
                    raise QualificationError("Cargo executable escapes its isolated target directory")
                destination = BINARY_ROOT / role / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(binary, destination)
                destination.chmod(0o555)
                artifacts[name] = {"path": str(destination), "sha256": file_hash(destination),
                                   "revision": revision, "profile": profile, "features": row["features"],
                                   "build_environment": self.build_environment,
                                   "source_path": str(source.resolve()), "source_tree": source_tree,
                                   "artifact_manifest_path": str(manifest_path), "artifact_src_path": str(source_path)}
            if set(artifacts) != expected:
                raise QualificationError("Cargo omitted a required controlled workload")
            if self.git("rev-parse", "HEAD", cwd=source) != revision or self.git("status", "--porcelain", cwd=source):
                raise QualificationError("canonical source changed during the build")
        (BINARY_ROOT / role / "artifacts.json").write_text(json.dumps(artifacts, indent=2) + "\n")
        (self.output / (role + "-build.json")).write_text(json.dumps(artifacts, indent=2) + "\n")
        return artifacts

    @contextmanager
    def build_cache(self, source: Path, role: str):
        """Let Cargo own its target and publish the checkout identity after a verified build."""
        if source.resolve() != REPOSITORY.resolve():
            raise QualificationError("build cache requires the canonical source checkout")
        target = source / "target" / "reference"
        marker = target / "source-checkout.json"
        identity = {"schema": 1, "source_path": str(source.resolve())}
        try:
            cached = json.loads(marker.read_text())
        except (OSError, ValueError):
            cached = None
        filesystem = next(path for path in (target, target.parent, source) if path.exists())
        before = shutil.disk_usage(filesystem).free
        reason = None
        if target.exists():
            if cached != identity:
                reason = "source-checkout"
            elif before < MIN_BUILD_FREE_BYTES:
                reason = "capacity"
        if reason:
            label = "clean-legacy-build-output" if reason == "source-checkout" else "clean-build-capacity-" + role
            self.unit(label, [str(self.rust_bin / "cargo"), "clean", "--profile", "bench",
                      "--target-dir", str(target)], source)
        after = shutil.disk_usage(filesystem).free
        storage = {"source_path": str(source.resolve()), "target_path": str(target),
                   "minimum_free_bytes": MIN_BUILD_FREE_BYTES, "free_before": before,
                   "free_after": after, "cleanup_reason": reason}
        (self.output / (role + "-build-storage.json")).write_text(json.dumps(storage, indent=2) + "\n")
        if after < MIN_BUILD_FREE_BYTES:
            stage = " after cache reclamation" if reason else ""
            raise QualificationError(
                f"insufficient build storage{stage}: {after} bytes free; "
                f"{MIN_BUILD_FREE_BYTES} required")
        if not target.exists():
            # Older controllers could leave a root-owned parent when the cache was retired.
            self.make_writable(target.parent)
        yield target
        if cached != identity:
            # The build account stages the record on Cargo's filesystem. Moving its basename
            # into the target replaces the directory entry with a single rename.
            subprocess.run(
                ["/bin/sh", "-eu", "-c", """
                    stage=$(mktemp -d .source-checkout.XXXXXXXX)
                    record="$stage/$1"
                    trap 'rm -f "$record"; rmdir "$stage"' EXIT
                    cat > "$record"
                    chmod 0644 "$record"
                    mv -f "$record" .
                """, "publish-checkout-identity", marker.name],
                cwd=target, input=json.dumps(identity) + "\n", text=True, check=True,
                env={"PATH": os.defpath}, user=self.account.pw_uid, group=self.account.pw_gid,
                extra_groups=[] if os.geteuid() == 0 else None,
            )

    def isolate(self) -> dict:
        self.remaining_seconds()
        self.phase = "measurement"
        self.deadline = time.monotonic() + MEASUREMENT_MINUTES * 60
        self.progress("establish-host-control")
        response = json.loads(command("aws", "ec2", "describe-instances", "--region", self.config["region"],
                                      "--instance-ids", self.config["instance_id"], "--output", "json"))
        instance = response["Reservations"][0]["Instances"][0]
        if instance["InstanceId"] != self.config["instance_id"]:
            raise QualificationError("EC2 returned another controlled instance")
        validate_instance(instance, state="running")
        memory_kib = int(next(line.split()[1] for line in Path("/proc/meminfo").read_text().splitlines()
                              if line.startswith("MemTotal:")))
        validate_guest(instance["InstanceType"], os.cpu_count(), memory_kib)
        if subprocess.run(["pgrep", "-u", str(self.account.pw_uid)], stdout=subprocess.DEVNULL).returncode != 1:
            raise QualificationError("workload account still has running processes before calibration")
        timers = command("systemctl", "list-units", "--type=timer", "--state=active", "--no-legend", "--plain")
        for line in timers.splitlines():
            command("systemctl", "stop", line.split()[0])
        for service in ("apt-daily.service", "apt-daily-upgrade.service", "unattended-upgrades.service",
                        "snapd.service", "snapd.socket", "cron.service"):
            subprocess.run(["systemctl", "stop", service], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        for group in ("system.slice", "user.slice", "init.scope"):
            command("systemctl", "set-property", "--runtime", group, "AllowedCPUs=0-7")
        command("systemctl", "start", MEASUREMENT_SLICE)
        command("systemctl", "set-property", "--runtime", MEASUREMENT_SLICE, f"AllowedCPUs={BENCH_CPUS}")
        restrict_workqueues()
        group = Path("/sys/fs/cgroup") / MEASUREMENT_SLICE
        (group / "cpuset.cpus.exclusive").write_text(BENCH_CPUS)
        (group / "cpuset.cpus.partition").write_text("root")
        if (group / "cpuset.cpus.partition").read_text().strip() != "root":
            raise QualificationError("exclusive measurement CPU partition is invalid")
        if (group / "cpuset.cpus.effective").read_text().strip() != BENCH_CPUS:
            raise QualificationError("measurement CPU set differs")
        if len(Path("/proc/swaps").read_text().splitlines()) != 1:
            raise QualificationError("controlled host must not use swap")
        evidence = {"instance_id": instance["InstanceId"], "placement": instance["Placement"],
                    "instance_type": instance["InstanceType"], "memory_kib": memory_kib, "boot_id": self.boot,
                    "kernel": command("uname", "-a"), "cpu": command("lscpu", "--json"), "toolchain": self.toolchain,
                    "measurement_cpus": BENCH_CPUS, "administration_cpus": "0-7",
                    "partition": "root", "unbound_workqueue_mask": f"{workqueue_mask():x}",
                    "workload_cpu_affinity": {"analytical": "8", "claims": BENCH_CPUS}, "processes": command("ps", "-eo", "pid,uid,comm,cgroup"),
                    "workload_address_randomization": "disabled per process with setarch; verified through procfs",
                    "controller_sha256": {path.name: file_hash(path) for path in Path(__file__).parent.glob("*.py")},
                    "stopped_timers": timers, "swap": Path("/proc/swaps").read_text()}
        (self.output / "host-control.json").write_text(json.dumps(evidence, indent=2) + "\n")
        self.initial_steal = self.steal()
        return evidence

    def steal(self) -> dict:
        return {fields[0]: int(fields[8]) for line in Path("/proc/stat").read_text().splitlines()
                if (fields := line.split())[0] in {f"cpu{cpu}" for cpu in range(8, 16)}}

    def verify_control(self):
        self.remaining_seconds()
        verify_workqueues()
        if Path("/proc/sys/kernel/random/boot_id").read_text().strip() != self.boot:
            raise QualificationError("controlled boot changed during measurement")
        if self.steal() != self.initial_steal:
            raise QualificationError("CPU steal was observed; measurements cannot establish acceptance")
        group = Path("/sys/fs/cgroup") / MEASUREMENT_SLICE
        if (group / "cpuset.cpus.partition").read_text().strip() != "root":
            raise QualificationError("measurement partition changed")
        if (group / "cpuset.cpus.effective").read_text().strip() != BENCH_CPUS:
            raise QualificationError("measurement CPU allocation changed")
        if (group / "cgroup.procs").read_text().strip() or list(group.glob("*.service")):
            raise QualificationError("unexpected process or unit in the measurement partition")

    def measure(self, kind: str, artifact: dict, source: Path | None, label: str, manifest: dict) -> dict:
        if kind == "analytical" and source is None:
            raise QualificationError("analytical workload requires its exact runtime source")
        self.verify_control()
        if file_hash(Path(artifact["path"])) != artifact["sha256"]:
            raise QualificationError("workload executable changed after calibration selection")
        writable = self.workspace / label
        self.make_writable(writable)
        args = [artifact["path"]]
        environment = {}
        if kind == "analytical":
            args += ["--bench", "--noplot", ANALYTICAL_FILTER]
            environment["CRITERION_HOME"] = str(writable / "criterion")
        else:
            args += ["--measure"]
        working_directory = source if kind == "analytical" else writable
        stdout = self.unit(label, args, working_directory, measurement=True, writable=writable,
                           environment=environment, measurement_cpus="8" if kind == "analytical" else BENCH_CPUS)
        self.verify_control()
        if kind == "claims":
            if stdout.stat().st_size > 4 * 1024 * 1024:
                raise QualificationError("oversized claim workload output")
            return claim_observations(json.loads(stdout.read_text()), manifest)
        names = [gate["benchmark"] for gate in manifest["regression_gates"]]
        raw = self.output / "criterion" / label
        for name in names:
            for filename in ("estimates.json", "sample.json"):
                path = writable.joinpath("criterion", *name.split("/"), "new", filename).resolve()
                if not path.is_relative_to(writable.resolve()) or path.stat().st_size > 1024 * 1024:
                    raise QualificationError("invalid controlled Criterion artifact path or size")
                destination = raw.joinpath(*name.split("/"), "new", filename)
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.write_bytes(path.read_bytes())
        return analytical_observations(raw, names, manifest["criterion"]["sample_size"])

    def upload(self):
        command("aws", "s3", "cp", str(self.output),
                f"s3://{self.config['artifact_bucket']}/runs/{self.run_id}/", "--recursive",
                "--only-show-errors", "--region", self.config["region"])

    def sign(self, path: Path):
        command("openssl", "dgst", "-sha256", "-sign", str(CONTROL / "issuer.pem"),
                "-out", str(path.with_suffix(path.suffix + ".sig")), str(path))
