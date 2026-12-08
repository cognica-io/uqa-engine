#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Bounded, controller-owned resource evidence for each workload invocation."""

from __future__ import annotations

import errno
import json
from bisect import bisect_left
from pathlib import Path
import threading
import time

from performance_qualification import QualificationError
from performance_hardware_counters import HardwareCounters, SAMPLE_INTERVAL_SECONDS


WORKQUEUE_MASK = Path('/sys/devices/virtual/workqueue/cpumask')
ADMIN_MASK = 0xff
PROC = Path('/proc')
ADDR_NO_RANDOMIZE = 0x40000
MAX_MAP_BYTES = 256 * 1024
MAX_MARKER_BYTES = 1024
MAX_BENCHMARK_MARKERS = 64


def workqueue_mask() -> int:
    return int(WORKQUEUE_MASK.read_text().strip().replace(',', ''), 16)


def restrict_workqueues():
    WORKQUEUE_MASK.write_text(f'{ADMIN_MASK:x}')
    verify_workqueues()


def verify_workqueues():
    if workqueue_mask() != ADMIN_MASK:
        raise QualificationError('unbound kernel work can enter the measurement CPU set')


def _process_image_identity(stat) -> tuple[str, int, int] | None:
    # Linux publishes the ELF text bounds after loading the executable. A task
    # entering exec or releasing its address space can already have a proc entry.
    stat.seek(0)
    fields = stat.read().rsplit(')', 1)[1].split()
    start_code, end_code = int(fields[23]), int(fields[24])
    if not start_code or not end_code:
        return None
    return fields[19], start_code, end_code


def _read_executable_mappings(path, executable):
    with path.open() as stream:
        mappings = stream.read(MAX_MAP_BYTES + 1)
    if len(mappings) > MAX_MAP_BYTES:
        return mappings, []
    binary = [line for line in mappings.splitlines() if line.endswith(' ' + str(executable))]
    return mappings, binary if any('r-x' in line.split()[1] for line in binary) else []


def snapshot() -> dict:
    return {
        'monotonic_seconds': time.monotonic(),
        'cpu_ticks': {fields[0]: list(map(int, fields[1:]))
                      for line in (PROC / 'stat').read_text().splitlines()
                      if (fields := line.split())[0] in {f'cpu{cpu}' for cpu in range(8, 16)}},
        'pressure': {name: (PROC / 'pressure' / name).read_text()
                     for name in ('cpu', 'memory', 'io')},
        'virtual_memory': {fields[0]: int(fields[1])
                           for line in (PROC / 'vmstat').read_text().splitlines()
                           if (fields := line.split())[0] in {
                               'pgfault', 'pgmajfault', 'pgscan_kswapd', 'pgscan_direct',
                               'compact_stall', 'compact_success', 'thp_collapse_alloc',
                               'thp_fault_alloc'}},
    }


class BenchmarkMarkers:
    """Bracket completed stderr lines with monotonic observations of the writer's file size."""

    def __init__(self, path: Path | None):
        self.path = path
        self.extents: list[tuple[int, float, float]] = []
        self.previous_poll = time.monotonic()

    def poll(self):
        if self.path is None:
            return
        started = time.monotonic()
        try:
            size = self.path.stat().st_size
        except FileNotFoundError:
            size = 0  # The controller opens the output before starting the workload.
        last_size = self.extents[-1][0] if self.extents else 0
        if size < last_size:
            raise QualificationError('benchmark log shrank during observation')
        if size > last_size:
            self.extents.append((size, self.previous_poll, time.monotonic()))
        self.previous_poll = started

    def collect(self) -> list[dict]:
        self.poll()  # The writer may have finished between polls.
        if not self.extents:
            return []
        markers = []
        sizes = [size for size, _, _ in self.extents]
        with self.path.open('rb') as stream:
            while line := stream.readline(MAX_MARKER_BYTES + 2):
                marker = line.startswith(b'Benchmarking ')
                if not line.endswith(b'\n'):
                    # Skip long non-marker lines without retaining their contents.
                    while line and not line.endswith(b'\n'):
                        line = stream.readline(16 * 1024)
                    if marker and line:
                        raise QualificationError('benchmark marker exceeded its bound')
                    continue
                if not marker:
                    continue
                message = line[:-1].removesuffix(b'\r')
                if len(message) > MAX_MARKER_BYTES:
                    raise QualificationError('benchmark marker exceeded its bound')
                message = message.decode('utf-8', errors='replace')
                if markers and markers[-1]['message'] == message:
                    continue
                if len(markers) >= MAX_BENCHMARK_MARKERS:
                    raise QualificationError('benchmark marker inventory exceeded its bound')
                index = bisect_left(sizes, stream.tell())
                if index == len(self.extents):
                    raise QualificationError('benchmark log grew after the writer finished')
                _, previous, observed = self.extents[index]
                markers.append({'previous_poll_monotonic_seconds': previous,
                                'observed_monotonic_seconds': observed, 'message': message})
            if stream.tell() != self.extents[-1][0]:
                raise QualificationError('benchmark log size changed after the writer finished')
        return markers


class MeasurementResources:
    """Sample resource diagnostics; these are not query timings or acceptance limits."""

    def __init__(self, group: Path, output: Path, cpus: str, *, executable: Path | None = None,
                 benchmark_log: Path | None = None):
        self.group, self.output, self.cpus = group, output, cpus
        self.executable = executable.resolve() if executable is not None else None
        self.layouts = {}
        self.stopped = threading.Event()
        self.thread = threading.Thread(target=self.observe, daemon=True)
        self.tasks = {}
        self.samples = 0
        self.error = None
        self.before = snapshot()
        self.hardware = HardwareCounters(cpus)
        self.benchmark_markers = BenchmarkMarkers(benchmark_log)

    def sample_layout(self, process: str):
        if self.executable is None:
            return
        path = PROC / process
        try:
            executable = path / 'exe'
            # An open proc stat file belongs to this task even if its numeric PID is reused.
            with (path / 'stat').open() as stat:
                if executable.resolve(strict=True) != self.executable:
                    return  # systemd/setarch can precede exec in the same cgroup.
                image = _process_image_identity(stat)
                if image is None:
                    return
                start_time, start_code, end_code = image
                identity = f'{process}/{start_time}'
                personality = int((path / 'personality').read_text().strip(), 16)
                mappings = None
                if identity not in self.layouts:
                    maps_path = path / 'maps'
                    mappings, binary = _read_executable_mappings(maps_path, self.executable)
                    if len(mappings) <= MAX_MAP_BYTES and not binary:
                        # An open maps file follows the old address space across exec,
                        # even when the replacement loads the same ELF at the same address.
                        mappings, current_binary = _read_executable_mappings(maps_path, self.executable)
                        if current_binary:
                            return
                if _process_image_identity(stat) != image or executable.resolve(strict=True) != self.executable:
                    return
            if end_code <= start_code:
                raise QualificationError('workload executable text bounds are unavailable')
            if not personality & ADDR_NO_RANDOMIZE:
                raise QualificationError('workload address randomization is enabled')
            if mappings is None:
                return
            if len(self.layouts) >= 4096:
                raise QualificationError('workload layout inventory exceeded its bound')
            if len(mappings) > MAX_MAP_BYTES:
                raise QualificationError('workload memory-map evidence exceeded its bound')
            if not binary:
                raise QualificationError('workload executable mapping evidence is missing')
            self.layouts[identity] = {
                'personality': f'{personality:08x}', 'executable_mappings': binary,
                'heap_and_stack': [line for line in mappings.splitlines()
                                   if line.endswith((' [heap]', ' [stack]'))],
            }
        except (FileNotFoundError, ProcessLookupError):
            return

    def sample(self):
        self.benchmark_markers.poll()
        try:
            processes = (self.group / 'cgroup.procs').read_text().split()
            effective = (self.group / 'cpuset.cpus.effective').read_text().strip()
        except OSError as error:
            # systemd collects the completed unit while we sample it. An open
            # kernfs file reports ENODEV after deactivation, before unlink.
            if error.errno not in (errno.ENOENT, errno.ENODEV):
                raise
            return
        if effective != self.cpus:
            raise QualificationError('workload effective CPU allocation changed')
        for process in processes:
            self.sample_layout(process)
            for task in (PROC / process / 'task').glob('[0-9]*'):
                try:
                    fields = (task / 'stat').read_text().rsplit(')', 1)[1].split()
                    running, waiting, switches = map(int, (task / 'schedstat').read_text().split())
                except (FileNotFoundError, ProcessLookupError):
                    continue
                identity = f'{process}/{task.name}/{fields[19]}'
                if identity not in self.tasks:
                    if len(self.tasks) >= 4096:
                        raise QualificationError('workload diagnostic task inventory exceeded its bound')
                    self.tasks[identity] = {'sampled_cpus': {}, 'CPU_nanoseconds': 0,
                                            'run_queue_nanoseconds': 0, 'timeslices': 0}
                row = self.tasks[identity]
                cpu = fields[36]
                row['sampled_cpus'][cpu] = row['sampled_cpus'].get(cpu, 0) + 1
                row.update(CPU_nanoseconds=running, run_queue_nanoseconds=waiting, timeslices=switches)
                row.update(minor_faults=int(fields[7]), major_faults=int(fields[9]))
        self.samples += 1

    def observe(self):
        try:
            while not self.stopped.is_set():
                self.sample()
                self.stopped.wait(SAMPLE_INTERVAL_SECONDS)
        except Exception as error:
            self.error = str(error)

    def __enter__(self):
        try:
            self.hardware.start()
            self.thread.start()
        except BaseException:
            try:
                self.hardware.finish()
            except Exception:
                pass  # Preserve the observer-start failure.
            raise
        return self

    def __exit__(self, *exception):
        self.stopped.set()
        self.thread.join()
        markers = []
        try:
            markers = self.benchmark_markers.collect()
        except Exception as error:
            self.error = self.error or str(error)
        try:
            hardware = self.hardware.finish(markers[-1]['observed_monotonic_seconds'] if markers else None)
        except Exception as error:
            hardware = {'sampling_error': f'hardware counter cleanup failed: {error}'}
        self.error = self.error or hardware['sampling_error']
        after = snapshot()
        record = {'schema_version': 1, 'allowed_cpus': self.cpus, 'before': self.before,
                  'after': after, 'sample_interval_seconds': SAMPLE_INTERVAL_SECONDS,
                  'samples': self.samples, 'last_observed_tasks': self.tasks,
                  'fixed_layout_executable': str(self.executable) if self.executable else None,
                  'fixed_layout_processes': self.layouts,
                  'hardware_counters': hardware,
                  'benchmark_markers': markers,
                  'sampling_error': self.error,
                  'scope': 'whole invocation including fixture, warmup and analysis; task counters end at their last observed sample, not necessarily exit'}
        if not self.tasks and not self.error:
            self.error = record['sampling_error'] = 'no workload task resource evidence was collected'
        if self.executable is not None and not self.layouts and not self.error:
            self.error = record['sampling_error'] = 'no fixed workload layout evidence was collected'
        self.output.write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
        if self.error and exception[0] is None:
            raise QualificationError(self.error)
