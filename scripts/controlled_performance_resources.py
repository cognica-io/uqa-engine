#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Bounded, controller-owned resource evidence for each workload invocation."""

from __future__ import annotations

import errno
import json
from pathlib import Path
import threading
import time

from performance_qualification import QualificationError
from performance_hardware_counters import HardwareCounters


WORKQUEUE_MASK = Path('/sys/devices/virtual/workqueue/cpumask')
ADMIN_MASK = 0xff
PROC = Path('/proc')
ADDR_NO_RANDOMIZE = 0x40000
MAX_MAP_BYTES = 256 * 1024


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
        self.benchmark_log = benchmark_log
        self.benchmark_markers = []

    def sample_benchmark_marker(self):
        if self.benchmark_log is None:
            return
        try:
            with self.benchmark_log.open('rb') as stream:
                end = stream.seek(0, 2)
                offset = max(0, end - 16 * 1024)
                stream.seek(offset)
                raw = stream.read(16 * 1024)
        except FileNotFoundError:
            return  # The resource observer starts before the workload log opens.
        lines = raw.splitlines()
        if offset:
            lines = lines[1:]  # Never interpret a truncated first line as a marker.
        if raw and not raw.endswith(b'\n'):
            lines = lines[:-1]  # Wait until the writer finishes its current line.
        marker = next((line for line in reversed(lines) if line.startswith(b'Benchmarking ')), None)
        if marker is None:
            return
        if len(marker) > 1024:
            raise QualificationError('benchmark marker exceeded its bound')
        marker = marker.decode('utf-8', errors='replace')
        if self.benchmark_markers and self.benchmark_markers[-1]['message'] == marker:
            return
        if len(self.benchmark_markers) >= 64:
            raise QualificationError('benchmark marker inventory exceeded its bound')
        self.benchmark_markers.append({'observed_monotonic_seconds': time.monotonic(),
                                       'message': marker})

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
        self.sample_benchmark_marker()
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
                self.stopped.wait(0.25)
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
        try:
            hardware = self.hardware.finish()
        except Exception as error:
            hardware = {'sampling_error': f'hardware counter cleanup failed: {error}'}
        self.error = self.error or hardware['sampling_error']
        record = {'schema_version': 1, 'allowed_cpus': self.cpus, 'before': self.before,
                  'after': snapshot(), 'sample_interval_seconds': 0.25,
                  'samples': self.samples, 'last_observed_tasks': self.tasks,
                  'fixed_layout_executable': str(self.executable) if self.executable else None,
                  'fixed_layout_processes': self.layouts,
                  'hardware_counters': hardware,
                  'benchmark_markers': self.benchmark_markers,
                  'sampling_error': self.error,
                  'scope': 'whole invocation including fixture, warmup and analysis; task counters end at their last observed sample, not necessarily exit'}
        if not self.tasks and not self.error:
            self.error = record['sampling_error'] = 'no workload task resource evidence was collected'
        if self.executable is not None and not self.layouts and not self.error:
            self.error = record['sampling_error'] = 'no fixed workload layout evidence was collected'
        self.output.write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
        if self.error and exception[0] is None:
            raise QualificationError(self.error)
