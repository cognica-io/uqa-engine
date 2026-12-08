#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

"""Bounded hardware observations, separate from SQL timing qualification."""

from __future__ import annotations

import csv
import math
import os
import signal
import subprocess
import threading
import time

from performance_qualification import QualificationError


IPC_EVENTS = ('cycles', 'instructions')
STALL_EVENTS = ('stalled-cycles-frontend', 'stalled-cycles-backend')
EVENTS = IPC_EVENTS + STALL_EVENTS
SAMPLE_INTERVAL_SECONDS = 0.25
STOP_TIMEOUT_SECONDS = 5
MAX_OBSERVATION_SECONDS = 305  # Covers the measurement unit's 300-second limit and teardown.
MAX_INTERVALS = math.ceil(MAX_OBSERVATION_SECONDS / SAMPLE_INTERVAL_SECONDS)
MAX_LINE = 2048


class HardwareCounters:
    """Observe the reserved CPUs without executing or retrying a workload."""

    def __init__(self, cpus: str):
        self.cpus = cpus
        self.intervals = []
        self.error = None
        self.process = None
        self.thread = None
        self.started = None
        self.last_interval_text = None
        self.progress = threading.Condition()
        self.last_complete_elapsed = 0.0
        self.reader_finished = False

    def consume(self, line: str):
        if not line.strip() or line.lstrip().startswith('#'):
            return
        fields = [field.strip() for field in next(csv.reader([line]))]
        # perf can follow a raw event with a derived metric on its own line.
        if (len(fields) >= 8 and not any(fields[1:6]) and fields[6] and fields[7]
                and self.intervals and (not fields[0] or fields[0] == self.last_interval_text)):
            return
        if len(fields) < 6 or fields[2] or fields[3] not in EVENTS:
            raise QualificationError(f'unexpected hardware counter output: {line[:200].strip()}')
        elapsed_text, raw_count, _, event, runtime, coverage = fields[:6]
        try:
            elapsed = float(elapsed_text)
            count = None if event in STALL_EVENTS and raw_count == '<not counted>' else int(raw_count)
            runtime, coverage = int(runtime), float(coverage)
        except ValueError as error:
            raise QualificationError(f'unavailable or malformed hardware counter {event}: {line[:200].strip()}') from error
        # A multiplexed stall event can receive no time in the final, short interval.
        valid_count = runtime == 0 if count is None else count >= 0 and runtime > 0 and coverage > 0
        if (not math.isfinite(elapsed) or not 0 < elapsed <= MAX_OBSERVATION_SECONDS + 1
                or not valid_count or not math.isfinite(coverage) or not 0 <= coverage <= 100):
            raise QualificationError('invalid hardware counter interval')
        if not self.intervals or self.intervals[-1]['elapsed_seconds'] != elapsed:
            if self.intervals and (self.intervals[-1]['elapsed_seconds'] >= elapsed
                                   or set(self.intervals[-1]['events']) != set(EVENTS)):
                raise QualificationError('unordered or incomplete hardware counter interval')
            if len(self.intervals) >= MAX_INTERVALS + 1:
                raise QualificationError('hardware counter inventory exceeded its bound')
            self.intervals.append({'elapsed_seconds': elapsed, 'events': {}})
            self.last_interval_text = elapsed_text
        events = self.intervals[-1]['events']
        if event in events:
            raise QualificationError('duplicate hardware counter in one interval')
        events[event] = {'count': count, 'running_nanoseconds': runtime,
                         'running_percent': coverage}
        if len(events) == len(EVENTS):
            # The stall events and the IPC group can be read separately by perf.
            self.intervals[-1]['observed_monotonic_seconds'] = time.monotonic()
            with self.progress:
                self.last_complete_elapsed = elapsed
                self.progress.notify_all()

    def observe(self):
        try:
            # A broken tool cannot create an unbounded trace or an unbounded line.
            # Each event can have an additional derived metric line.
            for _ in range(2 * len(EVENTS) * (MAX_INTERVALS + 1) + 16):
                line = self.process.stderr.readline(MAX_LINE + 1)
                if not line:
                    return
                if len(line) > MAX_LINE:
                    raise QualificationError('hardware counter line exceeded its bound')
                self.consume(line)
            raise QualificationError('hardware counter output exceeded its bound')
        except Exception as error:
            self.error = str(error)
        finally:
            with self.progress:
                self.reader_finished = True
                self.progress.notify_all()

    def start(self):
        self.started = time.monotonic()
        # Pin the original IPC group. The kernel schedules the stall counters
        # in the remaining registers and reports the coverage of each one.
        command = ['/usr/bin/perf', 'stat', '-a', '-C', self.cpus,
                   '--no-big-num', '--no-scale', '-x', ',', '-I', str(round(1000 * SAMPLE_INTERVAL_SECONDS)),
                   '--interval-count', str(MAX_INTERVALS), '-e', '{' + ','.join(IPC_EVENTS) + '}:D']
        for event in STALL_EVENTS:
            command.extend(['-e', event])
        self.process = subprocess.Popen(command, stdout=subprocess.DEVNULL,
                                        stderr=subprocess.PIPE, text=True,
                                        env={**os.environ, 'LC_ALL': 'C'})
        self.thread = threading.Thread(target=self.observe, daemon=True)
        self.thread.start()

    def finish(self, last_marker: float | None = None) -> dict:
        if self.process is not None:
            if last_marker is not None:
                # started precedes perf's time origin. This lower bound on the
                # counter read must reach the marker's upper observation bound.
                with self.progress:
                    self.progress.wait_for(
                        lambda: self.started + self.last_complete_elapsed >= last_marker or self.reader_finished,
                        timeout=STOP_TIMEOUT_SECONDS,
                    )
                    if self.started + self.last_complete_elapsed < last_marker:
                        self.error = self.error or 'no complete hardware interval after the final benchmark marker'
            early_exit = self.process.poll() is not None
            if not early_exit:
                try:
                    self.process.send_signal(signal.SIGINT)
                except ProcessLookupError:
                    early_exit = True
            try:
                status = self.process.wait(timeout=STOP_TIMEOUT_SECONDS)
            except subprocess.TimeoutExpired:
                self.process.kill()
                status = self.process.wait(timeout=STOP_TIMEOUT_SECONDS)
                self.error = self.error or 'hardware counter observer did not stop'
            if self.thread is not None and self.thread.ident is not None:
                self.thread.join(timeout=STOP_TIMEOUT_SECONDS)
                if self.thread.is_alive():
                    self.error = self.error or 'hardware counter reader did not stop'
            self.process.stderr.close()
            if early_exit or status not in (0, -signal.SIGINT, 128 + signal.SIGINT):
                self.error = self.error or f'hardware counter observer exited unexpectedly ({status})'
        measured = {name for row in self.intervals for name, sample in row['events'].items()
                    if sample['count'] is not None}
        if not self.intervals or set(self.intervals[-1]['events']) != set(EVENTS) or measured != set(EVENTS):
            self.error = self.error or 'missing or incomplete hardware counter evidence'
        return {'events': list(EVENTS), 'allowed_cpus': self.cpus,
                'started_monotonic_seconds': self.started, 'interval_seconds': SAMPLE_INTERVAL_SECONDS,
                'intervals': self.intervals, 'sampling_error': self.error,
                'scope': 'raw CPU-wide counts on reserved CPUs, including fixture, warmup and analysis; cycles and instructions are pinned together, stall counts cover only their recorded running time'}
