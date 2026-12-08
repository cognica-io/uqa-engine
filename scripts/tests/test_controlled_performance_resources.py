#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

import errno
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from contextlib import nullcontext
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import controlled_performance_resources as resources
import controlled_runner_host as runner
from performance_qualification import QualificationError


class ResourceEvidenceTest(unittest.TestCase):
    def setUp(self):
        self.hardware = SimpleNamespace(start=lambda: None, finish=lambda last_marker=None: {'sampling_error': None})
        patcher = patch.object(resources, 'HardwareCounters', return_value=self.hardware)
        patcher.start()
        self.addCleanup(patcher.stop)

    @staticmethod
    def host(root):
        host = runner.ControlledHost.__new__(runner.ControlledHost)
        host.output, host.run_id, host.counter, host.rust_bin = root, 'test', 0, root
        host.phase, host.deadline = 'build', runner.time.monotonic() + runner.BUILD_MINUTES * 60
        return host

    @staticmethod
    def write_layout_stat(process, start_code, end_code):
        fields = ['0'] * 50
        fields[0], fields[19] = 'S', '123'
        fields[23:25] = [str(start_code), str(end_code)]
        (process / 'stat').write_text('100 (benchmark) ' + ' '.join(fields))

    def layout_fixture(self, root):
        executable = (root / 'benchmark').resolve()
        executable.touch()
        process = root / 'proc' / '100'
        process.mkdir(parents=True)
        (process / 'exe').symlink_to(executable)
        self.write_layout_stat(process, 4096, 8192)
        (process / 'personality').write_text('00040000\n')
        (process / 'maps').write_text(f'1000-2000 r-xp 0000 00:00 1 {executable}\n'
                                      '3000-4000 rw-p 0000 00:00 0 [heap]\n')
        return executable, process

    def test_fixed_layout_is_observed_and_later_randomization_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            executable, process = self.layout_fixture(root)
            with patch.object(resources, 'PROC', process.parent):
                monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=executable)
                monitor.sample_layout('100')
                row = monitor.layouts['100/123']
                self.assertEqual(row['personality'], '00040000')
                self.assertEqual(len(row['executable_mappings']), 1)
                self.assertEqual(len(row['heap_and_stack']), 1)
                (process / 'personality').write_text('00000000\n')
                with self.assertRaisesRegex(QualificationError, 'randomization is enabled'):
                    monitor.sample_layout('100')

    def test_missing_or_oversized_executable_mappings_are_rejected(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            executable, process = self.layout_fixture(root)
            with patch.object(resources, 'PROC', process.parent):
                for mappings, message in [('', 'mapping evidence is missing'),
                                          ('1000-2000 rw-p 0000 00:00 0 [heap]\n', 'mapping evidence is missing'),
                                          ('x' * (256 * 1024 + 1), 'exceeded its bound')]:
                    (process / 'maps').write_text(mappings)
                    monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=executable)
                    with self.subTest(message=message), self.assertRaisesRegex(QualificationError, message):
                        monitor.sample_layout('100')

    def test_exec_publishes_a_layout_only_after_the_kernel_installs_the_text(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            executable, process = self.layout_fixture(root)
            with patch.object(resources, 'PROC', process.parent):
                monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=executable)
                for bounds in ((0, 0), (0, 8192)):
                    self.write_layout_stat(process, *bounds)
                    monitor.sample_layout('100')
                    self.assertFalse(monitor.layouts)
                self.write_layout_stat(process, 1, 1)
                with self.assertRaisesRegex(QualificationError, 'text bounds are unavailable'):
                    monitor.sample_layout('100')
                self.write_layout_stat(process, 4096, 8192)
                monitor.sample_layout('100')
                self.assertEqual(set(monitor.layouts), {'100/123'})

    def test_exit_or_exec_during_the_map_read_discards_only_the_transitional_sample(self):
        for end in ('exit', 'reap', 'exec', 'new text'):
            with self.subTest(end=end), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                executable, process = self.layout_fixture(root)
                with patch.object(resources, 'snapshot', return_value={}), patch.object(resources, 'PROC', process.parent):
                    monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=executable)
                    open_path = Path.open

                    def sample_transition(path, *args, **kwargs):
                        if path != process / 'maps':
                            return open_path(path, *args, **kwargs)
                        if end == 'exit':
                            self.write_layout_stat(process, 0, 0)
                        elif end == 'reap':
                            (process / 'exe').unlink()
                        elif end == 'exec':
                            launcher = root / 'launcher'
                            launcher.touch()
                            (process / 'exe').unlink()
                            (process / 'exe').symlink_to(launcher)
                        else:
                            self.write_layout_stat(process, 8192, 12288)
                        return io.StringIO('')

                    with patch.object(Path, 'open', sample_transition):
                        monitor.sample_layout('100')
                    self.assertFalse(monitor.layouts)

    def test_reexec_at_the_same_address_does_not_attribute_the_old_maps_to_the_new_image(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            executable, process = self.layout_fixture(root)
            open_path = Path.open
            for retired in ('', '3000-4000 rw-p 0000 00:00 0 [heap]\n'):
                with self.subTest(retired=retired), patch.object(resources, 'PROC', process.parent):
                    monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=executable)
                    previous = [retired]

                    def read_open_maps(path, *args, **kwargs):
                        if path == process / 'maps' and previous:
                            return io.StringIO(previous.pop())
                        return open_path(path, *args, **kwargs)

                    with patch.object(Path, 'open', read_open_maps):
                        monitor.sample_layout('100')
                        self.assertFalse(monitor.layouts)
                        monitor.sample_layout('100')
                    self.assertEqual(set(monitor.layouts), {'100/123'})

    def test_task_counters_cannot_replace_missing_layout_evidence(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            monitor = resources.MeasurementResources(root, root / 'result.json', '8', executable=root / 'benchmark')
            monitor.tasks['100/100/123'] = {}
            with patch.object(monitor, 'sample'), self.assertRaisesRegex(QualificationError, 'no fixed workload layout'):
                with monitor:
                    pass
            self.assertIn('no fixed workload layout', json.loads((root / 'result.json').read_text())['sampling_error'])

    def test_only_measurement_processes_disable_address_randomization(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            host = self.host(root)
            with patch.object(runner, 'MeasurementResources', return_value=nullcontext()) as capture, \
                    patch.object(runner.subprocess, 'run', return_value=SimpleNamespace(returncode=0)) as run:
                host.unit('measured', ['/program', '--verify'], root, measurement=True, writable=root)
                self.assertEqual(run.call_args.args[0][-4:], ['/usr/bin/setarch', '--addr-no-randomize', '/program', '--verify'])
                self.assertEqual(capture.call_args.kwargs['executable'], Path('/program'))
                self.assertEqual(capture.call_args.kwargs['benchmark_log'], root / 'measured.stderr')
                host.unit('build', ['/compiler'], root)
                self.assertNotIn('/usr/bin/setarch', run.call_args.args[0])
                self.assertEqual(capture.call_count, 1)

    def test_unit_retains_workload_status_and_stderr_when_diagnostics_fail(self):
        for returncode, cleanup_raises in ((0, False), (23, False), (0, True), (23, True)):
            with self.subTest(returncode=returncode, cleanup_raises=cleanup_raises), \
                    tempfile.TemporaryDirectory() as temporary, \
                    patch.object(resources, 'snapshot', return_value={}), \
                    patch.object(resources.MeasurementResources, 'sample'):
                root = Path(temporary)
                host = self.host(root)

                def finish(last_marker=None):
                    if cleanup_raises:
                        raise OSError('counter failure')
                    return {'sampling_error': 'counter failure'}

                def run(*args, **kwargs):
                    kwargs['stderr'].write(b'original workload diagnostic\n')
                    return SimpleNamespace(returncode=returncode)

                self.hardware.finish = finish
                diagnostic = ('hardware counter cleanup failed: ' if cleanup_raises else '') + 'counter failure'
                expected = r'workload failed \(23\); see retained stderr' if returncode else diagnostic
                with patch.object(runner.subprocess, 'run', side_effect=run), \
                        self.assertRaisesRegex(QualificationError, expected):
                    host.unit('workload', ['/program'], root, measurement=True, writable=root)
                self.assertEqual((root / 'workload.stderr').read_text(), 'original workload diagnostic\n')
                record = json.loads((root / 'workload.resources.json').read_text())
                self.assertEqual(record['sampling_error'], diagnostic)
                self.assertEqual(record['hardware_counters']['sampling_error'], diagnostic)

    def test_failed_build_retains_exit_status_without_a_resource_observer(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            host = self.host(root)
            with patch.object(runner, 'MeasurementResources') as observer, \
                    patch.object(runner.subprocess, 'run', return_value=SimpleNamespace(returncode=23)), \
                    self.assertRaisesRegex(QualificationError, r'build failed \(23\)'):
                host.unit('build', ['/compiler'], root)
            observer.assert_not_called()
            self.assertFalse((root / 'build.resources.json').exists())

    def test_child_units_share_their_phase_budget_and_measurements_keep_the_invocation_limit(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(runner.time, 'monotonic') as clock, \
                patch.object(runner, 'MeasurementResources', return_value=nullcontext()), \
                patch.object(runner.subprocess, 'run', return_value=SimpleNamespace(returncode=0)) as run:
            root = Path(temporary)
            clock.return_value = 0
            host = self.host(root)
            for elapsed in (0, 91 * 60):
                clock.return_value = elapsed
                host.unit('compile', ['/compiler'], root)
                self.assertIn(f'--property=RuntimeMaxSec={runner.BUILD_MINUTES * 60 - elapsed}', run.call_args.args[0])
                self.assertNotIn('--quiet', run.call_args.args[0])
            # Stop at the first host operation after the real transition into isolation.
            with patch.object(host, 'progress', side_effect=RuntimeError('isolating')), self.assertRaisesRegex(RuntimeError, 'isolating'):
                host.isolate()
            self.assertEqual(host.deadline, elapsed + runner.MEASUREMENT_MINUTES * 60)
            for remaining, limit in ((450, 300), (7, 7)):
                clock.return_value = host.deadline - remaining
                host.unit('measure', ['/benchmark'], root, measurement=True, writable=root)
                self.assertIn(f'--property=RuntimeMaxSec={limit}', run.call_args.args[0])
            clock.return_value = host.deadline
            with self.assertRaisesRegex(QualificationError, 'measurement exceeded'):
                host.unit('expired', ['/benchmark'], root, measurement=True, writable=root)
            self.assertEqual(run.call_count, 4)
            host = self.host(root)
            clock.return_value = host.deadline
            with self.assertRaisesRegex(QualificationError, 'build exceeded'):
                host.isolate()

    def test_kernel_work_is_excluded_and_a_restored_broad_mask_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            mask = Path(temporary) / 'mask'
            mask.write_text('00000000,0000ffff\n')
            with patch.object(resources, 'WORKQUEUE_MASK', mask):
                with self.assertRaises(QualificationError):
                    resources.verify_workqueues()
                resources.restrict_workqueues()
                self.assertEqual(resources.workqueue_mask(), 255)
                mask.write_text('ffff')
                with self.assertRaises(QualificationError):
                    resources.verify_workqueues()

    def test_sampling_tracks_only_the_unit_and_retains_process_identity(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            group = root / 'group'
            group.mkdir()
            (group / 'cgroup.procs').write_text('100\n')
            (group / 'cpuset.cpus.effective').write_text('8\n')
            proc = root / 'proc'
            for pid in ['100', '200']:
                task = proc / pid / 'task' / pid
                task.mkdir(parents=True)
                fields = ['0'] * 50
                fields[7], fields[9], fields[19], fields[36] = '45', '2', '123', '8'
                (task / 'stat').write_text(f'{pid} (a name) ' + ' '.join(fields))
                (task / 'schedstat').write_text('10000 100 2\n')
            with patch.object(resources, 'PROC', proc):
                monitor = resources.MeasurementResources(group, root / 'result.json', '8')
                monitor.sample()
                monitor.sample()
                self.assertEqual(list(monitor.tasks), ['100/100/123'])
                self.assertEqual(monitor.tasks['100/100/123']['sampled_cpus'], {'8': 2})
                self.assertEqual(monitor.tasks['100/100/123']['CPU_nanoseconds'], 10000)
                self.assertEqual(monitor.tasks['100/100/123']['minor_faults'], 45)
                self.assertEqual(monitor.tasks['100/100/123']['major_faults'], 2)
                (group / 'cpuset.cpus.effective').write_text('8-15')
                with self.assertRaises(QualificationError):
                    monitor.sample()

    def test_completed_cgroup_reads_keep_collected_evidence(self):
        for filename in ('cgroup.procs', 'cpuset.cpus.effective'):
            for code in (errno.ENOENT, errno.ENODEV):
                with self.subTest(filename=filename, errno=code), tempfile.TemporaryDirectory() as temporary, \
                        patch.object(resources, 'snapshot', return_value={}):
                    root = Path(temporary)
                    monitor = resources.MeasurementResources(root, root / 'result.json', '8')
                    monitor.tasks = {'100/100/123': {'CPU_nanoseconds': 10000}}
                    monitor.samples = 57
                    original_read = Path.read_text

                    def read(path, *args, **kwargs):
                        if path.name == filename:
                            raise OSError(code, 'removed cgroup', str(path))
                        if path.name == 'cgroup.procs':
                            return '100\n'
                        return original_read(path, *args, **kwargs)

                    with patch.object(Path, 'read_text', read):
                        monitor.sample()
                        with monitor:
                            monitor.stopped.set()
                            monitor.thread.join()
                    record = json.loads((root / 'result.json').read_text())
                    self.assertIsNone(record['sampling_error'])
                    self.assertEqual(record['samples'], 57)
                    self.assertEqual(record['last_observed_tasks'], monitor.tasks)

    def test_cgroup_read_errors_other_than_removal_remain_fatal(self):
        for filename in ('cgroup.procs', 'cpuset.cpus.effective'):
            for code in (errno.EACCES, errno.EIO):
                with self.subTest(filename=filename, errno=code), tempfile.TemporaryDirectory() as temporary, \
                        patch.object(resources, 'snapshot', return_value={}):
                    root = Path(temporary)
                    monitor = resources.MeasurementResources(root, root / 'result.json', '8')

                    def read(path, *args, **kwargs):
                        if path.name == filename:
                            raise OSError(code, 'cgroup read failed', str(path))
                        return '100\n'

                    with patch.object(Path, 'read_text', read):
                        with self.assertRaisesRegex(QualificationError, 'cgroup read failed'):
                            with monitor:
                                monitor.thread.join(timeout=2)
                                self.assertFalse(monitor.thread.is_alive())
                    record = json.loads((root / 'result.json').read_text())
                    self.assertIn('cgroup read failed', record['sampling_error'])

    def test_removed_cgroup_without_task_evidence_still_fails(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            monitor = resources.MeasurementResources(root, root / 'result.json', '8')
            with patch.object(Path, 'read_text', side_effect=OSError(errno.ENODEV, 'removed cgroup')):
                monitor.sample()
                with self.assertRaisesRegex(QualificationError, 'no workload task'):
                    with monitor:
                        monitor.stopped.set()
                        monitor.thread.join()
            record = json.loads((root / 'result.json').read_text())
            self.assertEqual(record['last_observed_tasks'], {})

    def test_missing_task_evidence_fails_and_retains_diagnostics(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            with self.assertRaises(QualificationError):
                with resources.MeasurementResources(root / 'gone', root / 'result.json', '8'):
                    pass
            record = json.loads((root / 'result.json').read_text())
            self.assertIn('no workload task', record['sampling_error'])
            self.assertEqual(record['last_observed_tasks'], {})

    def test_sampling_failure_is_retained_without_hiding_workload_failure(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            monitor = resources.MeasurementResources(root, root / 'result.json', '8')
            with patch.object(monitor, 'sample', side_effect=RuntimeError('diagnostic failure')):
                with self.assertRaisesRegex(RuntimeError, 'workload failure'):
                    with monitor:
                        monitor.thread.join()
                        raise RuntimeError('workload failure')
            self.assertEqual(json.loads((root / 'result.json').read_text())['sampling_error'], 'diagnostic failure')

    def test_hardware_failure_is_retained_without_hiding_workload_failure(self):
        for workload_fails in (False, True):
            with self.subTest(workload_fails=workload_fails), tempfile.TemporaryDirectory() as temporary, \
                    patch.object(resources, 'snapshot', return_value={}):
                root = Path(temporary)
                monitor = resources.MeasurementResources(root, root / 'result.json', '8')
                self.hardware.finish = lambda last_marker=None: {'sampling_error': 'missing hardware counter'}
                with patch.object(monitor, 'sample'):
                    expected = RuntimeError if workload_fails else QualificationError
                    with self.assertRaisesRegex(expected, 'workload failure' if workload_fails else 'missing hardware'):
                        with monitor:
                            if workload_fails:
                                raise RuntimeError('workload failure')
                record = json.loads((root / 'result.json').read_text())
                self.assertEqual(record['hardware_counters']['sampling_error'], 'missing hardware counter')
                self.assertEqual(record['sampling_error'], 'missing hardware counter')

    def test_cleanup_exception_cannot_replace_observer_start_or_workload_failure(self):
        def cleanup_failure(last_marker=None):
            raise OSError('cleanup failure')

        self.hardware.finish = cleanup_failure
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            monitor = resources.MeasurementResources(root, root / 'result.json', '8')
            with patch.object(monitor, 'sample'), self.assertRaisesRegex(RuntimeError, 'workload failure'):
                with monitor:
                    raise RuntimeError('workload failure')
            record = json.loads((root / 'result.json').read_text())
            self.assertEqual(record['sampling_error'], 'hardware counter cleanup failed: cleanup failure')
            def start_failure():
                raise RuntimeError('start failure')
            self.hardware.start = start_failure
            monitor = resources.MeasurementResources(root, root / 'startup.json', '8')
            with self.assertRaisesRegex(RuntimeError, 'start failure'):
                with monitor:
                    self.fail('failed observer must not start the workload')

    def test_phase_markers_keep_file_order_and_poll_bounds_including_the_final_write(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources.time, 'monotonic') as clock:
            log = Path(temporary) / 'workload.stderr'
            clock.return_value = 10
            observer = resources.BenchmarkMarkers(log)
            clock.return_value = 11
            observer.poll()
            log.write_bytes(b'Benchmarking q1: Warming up\nBenchmarking q1: Collec')
            clock.return_value = 12
            observer.poll()
            clock.return_value = 13
            observer.poll()  # No new bytes. The next complete line must be later.
            with log.open('ab') as stream:
                stream.write(b'ting\r\nBenchmarking q1: Analyzing\nBenchmarking q6: Warming up\n')
            clock.return_value = 16
            observer.poll()
            with log.open('ab') as stream:
                stream.write(b'Benchmarking q6: Warming up\nBenchmarking q6: Collecting\n')
                stream.write(b'Benchmarking unfinished')
            clock.return_value = 23
            result = observer.collect()
            self.assertEqual([(m['message'], m['previous_poll_monotonic_seconds'],
                               m['observed_monotonic_seconds']) for m in result], [
                ('Benchmarking q1: Warming up', 11, 12),
                ('Benchmarking q1: Collecting', 13, 16),
                ('Benchmarking q1: Analyzing', 13, 16),
                ('Benchmarking q6: Warming up', 13, 16),
                ('Benchmarking q6: Collecting', 16, 23),
            ])

    def test_markers_survive_large_unrelated_output_and_validate_complete_line_bounds(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / 'workload.stderr'
            prefix = b'Benchmarking '
            longest = prefix.ljust(resources.MAX_MARKER_BYTES, b'x')
            log.write_bytes(b'Benchmarking first\n' + b'noise' * 20000 + b'Benchmarking ignored\n'
                            + longest + b'\r\n' + b'Benchmarking incomplete' * 100)
            result = resources.BenchmarkMarkers(log).collect()
            self.assertEqual([m['message'].encode() for m in result], [b'Benchmarking first', longest])
            for too_long in (longest + b'x\n', longest + b'x' * 40000 + b'\n'):
                log.write_bytes(too_long)
                with self.assertRaisesRegex(QualificationError, 'marker exceeded'):
                    resources.BenchmarkMarkers(log).collect()
            with log.open('w') as stream:
                for index in range(resources.MAX_BENCHMARK_MARKERS + 1):
                    stream.write(f'Benchmarking q{index}: Analyzing\n')
            with self.assertRaisesRegex(QualificationError, 'inventory exceeded'):
                resources.BenchmarkMarkers(log).collect()

    def test_truncated_observed_log_is_rejected_even_if_the_workload_exits(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            log = root / 'workload.stderr'
            monitor = resources.MeasurementResources(root, root / 'result.json', '8', benchmark_log=log)
            with patch.object(monitor, 'sample'), self.assertRaisesRegex(QualificationError, 'shrank'):
                with monitor:
                    log.write_bytes(b'Benchmarking first\n')
                    monitor.benchmark_markers.poll()
                    log.write_bytes(b'')
            record = json.loads((root / 'result.json').read_text())
            self.assertIn('shrank', record['sampling_error'])

    def test_hardware_closes_after_collecting_the_last_marker_written_between_polls(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(resources, 'snapshot', return_value={}):
            root = Path(temporary)
            log = root / 'workload.stderr'
            boundaries = []

            def finish(last_marker=None):
                boundaries.append(last_marker)
                return {'sampling_error': None}

            self.hardware.finish = finish
            for payload in (b'diagnostic only\n', b'Benchmarking scan: Analyzing\n'):
                monitor = resources.MeasurementResources(root, root / 'result.json', '8', benchmark_log=log)
                monitor.tasks['test'] = {}
                with patch.object(monitor, 'sample'), monitor:
                    log.write_bytes(payload)
                markers = json.loads((root / 'result.json').read_text())['benchmark_markers']
                self.assertEqual(boundaries[-1], markers[-1]['observed_monotonic_seconds'] if markers else None)
            self.assertIsNone(boundaries[0])
            self.assertIsNotNone(boundaries[1])


if __name__ == '__main__':
    unittest.main()
