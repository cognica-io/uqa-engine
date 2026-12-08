#
# Unified Query Algebra
#
# Copyright (c) 2023-2026 Cognica, Inc.
#

import io
import os
from pathlib import Path
import signal
import subprocess
import sys
import threading
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import performance_hardware_counters as counters
from performance_qualification import QualificationError


def interval(elapsed=1, coverage=100):
    return (f'{elapsed},1000000,,cycles,900000000,{coverage},,\n'
            f'{elapsed},2000000,,instructions,900000000,{coverage},2.0,insn per cycle\n'
            f'{elapsed},,,,,,0.2,stalled cycles per insn\n'
            f'{elapsed},100000,,stalled-cycles-frontend,900000000,{coverage},10.0,frontend cycles idle\n'
            f'{elapsed},400000,,stalled-cycles-backend,900000000,{coverage},40.0,backend cycles idle\n')


class HardwareCounterTest(unittest.TestCase):
    def process(self, data=None):
        process = Mock()
        process.stderr = io.StringIO(interval() if data is None else data)
        process.poll.return_value = None
        process.wait.return_value = 0
        return process

    def test_grouped_counts_retain_coverage_without_normalizing_into_query_work(self):
        observer = counters.HardwareCounters('8')
        for line in ('# header\n' + interval(1, 75) + interval(2)).splitlines():
            observer.consume(line)
        result = observer.finish()
        self.assertIsNone(result['sampling_error'])
        self.assertEqual(len(result['intervals']), 2)
        events = result['intervals'][0]['events']
        self.assertEqual(events['cycles'], {'count': 1000000, 'running_nanoseconds': 900000000,
                                          'running_percent': 75})
        self.assertEqual(events['instructions']['count'], 2000000)
        self.assertEqual(events['stalled-cycles-frontend']['count'], 100000)
        self.assertEqual(events['stalled-cycles-backend']['count'], 400000)
        self.assertEqual(events['stalled-cycles-backend']['running_percent'], 75)

    def test_missing_duplicate_unordered_and_unavailable_events_are_not_valid_evidence(self):
        cases = [
            ('1,1,,cycles,1,100\n1,2,,cycles,1,100', 'duplicate'),
            ('1,1,,cycles,1,100\n2,2,,instructions,1,100', 'incomplete'),
            (interval(2) + interval(1), 'unordered'),
            ('1,<not supported>,,cycles,1,100', 'unavailable'),
            ('1,1,,cycles,1,0', 'invalid'),
            ('nan,1,,cycles,1,100', 'invalid'),
            ('1,-1,,cycles,1,100', 'invalid'),
            ('1,1,,cycles,1,101', 'invalid'),
            ('1,1,,cycles,0,100', 'invalid'),
            ('1,1,,cycles,1,nan', 'invalid'),
            ('1,1,,branches,1,100', 'unexpected'),
            (interval(1) + '2,,,,,,0.3,stalled cycles per insn', 'unexpected'),
            ('1,,,,,,0.3,stalled cycles per insn', 'unexpected'),
        ]
        for raw, message in cases:
            with self.subTest(raw=raw):
                observer = counters.HardwareCounters('8')
                with self.assertRaisesRegex(QualificationError, message):
                    for line in raw.splitlines():
                        observer.consume(line)
        observer = counters.HardwareCounters('8')
        observer.consume('1,1,,cycles,1,100')
        self.assertIn('incomplete', observer.finish()['sampling_error'])

    def test_interval_end_is_bounded_by_receipt_of_its_last_counter(self):
        observer = counters.HardwareCounters('8')
        with patch.object(counters.time, 'monotonic', side_effect=(10.2, 11.5)) as clock:
            lines = interval(1).splitlines()
            for line in lines[:-1]:
                observer.consume(line)
            clock.assert_not_called()
            observer.consume(lines[-1])
            for line in interval(2).splitlines():
                observer.consume(line)
        self.assertEqual([(row['elapsed_seconds'], row['observed_monotonic_seconds'])
                          for row in observer.finish()['intervals']], [(1, 10.2), (2, 11.5)])

    def test_interval_and_stream_bounds_reject_excess_output(self):
        with patch.object(counters, 'MAX_INTERVALS', 2):
            observer = counters.HardwareCounters('8')
            for elapsed in (0.25, 0.5, 0.75):
                for line in interval(elapsed).splitlines():
                    observer.consume(line)
            with self.assertRaisesRegex(QualificationError, 'inventory exceeded'):
                observer.consume('1,1,,cycles,1,100')
            for raw in ['x' * (counters.MAX_LINE + 1), '# header\n' * 100]:
                observer = counters.HardwareCounters('8')
                observer.process = self.process(raw)
                observer.observe()
                self.assertIn('exceeded its bound', observer.error)

    def test_shutdown_waits_for_all_events_of_the_interval_covering_the_final_marker(self):
        read_fd, write_fd = os.pipe()
        with os.fdopen(read_fd) as reader, os.fdopen(write_fd, 'w', buffering=1) as writer:
            process = self.process()
            process.stderr = reader
            process.send_signal.side_effect = lambda _signal: writer.close()
            with patch.object(counters.subprocess, 'Popen', return_value=process):
                observer = counters.HardwareCounters('8')
                observer.start()
                waiting = threading.Event()
                wait_for = observer.progress.wait_for

                def observe_wait(predicate, timeout):
                    waiting.set()
                    return wait_for(predicate, timeout)

                with patch.object(observer.progress, 'wait_for', side_effect=observe_wait):
                    writer.write(interval(0.25))
                    last = interval(0.5).splitlines(keepends=True)
                    writer.writelines(last[:-1])
                    result = []
                    cleanup = threading.Thread(target=lambda: result.append(observer.finish(observer.started + 0.5)))
                    cleanup.start()
                    self.assertTrue(waiting.wait(timeout=2))
                    process.send_signal.assert_not_called()
                    writer.write(last[-1])
                    cleanup.join(timeout=2)
                    self.assertFalse(cleanup.is_alive())
                self.assertIsNone(result[0]['sampling_error'])
                self.assertEqual(result[0]['intervals'][-1]['elapsed_seconds'], 0.5)

    def test_early_eof_does_not_supply_a_counter_read_after_the_marker(self):
        process = self.process(interval(0.25))
        with patch.object(counters.subprocess, 'Popen', return_value=process):
            observer = counters.HardwareCounters('8')
            observer.start()
            result = observer.finish(observer.started + 0.5)
        self.assertIn('after the final benchmark marker', result['sampling_error'])
        self.assertEqual(result['intervals'][-1]['elapsed_seconds'], 0.25)

    def test_observer_counts_only_reserved_cpus_and_stops_without_starting_a_workload(self):
        process = self.process()
        with patch.object(counters.subprocess, 'Popen', return_value=process) as launch:
            observer = counters.HardwareCounters('8-15')
            observer.start()
            result = observer.finish()
        self.assertIsNone(result['sampling_error'])
        command = launch.call_args.args[0]
        self.assertEqual(command[command.index('-C') + 1], '8-15')
        self.assertEqual([command[i + 1] for i, option in enumerate(command) if option == '-e'],
                         ['{cycles,instructions}:D', 'stalled-cycles-frontend', 'stalled-cycles-backend'])
        self.assertIn('--no-scale', command)
        self.assertIn('--interval-count', command)
        self.assertNotIn('--', command)
        self.assertEqual(launch.call_args.kwargs['env']['LC_ALL'], 'C')
        process.send_signal.assert_called_once_with(signal.SIGINT)
        self.assertTrue(process.stderr.closed)

    def test_pinned_group_and_multiplexed_stalls_keep_individual_raw_counts_and_coverage(self):
        observer = counters.HardwareCounters('8')
        lines = ['900001011,,cycles,358031312,100.00,,',
                 '3863438929,,instructions,358031312,100.00,,',
                 '6312830,,stalled-cycles-frontend,179057940,50.00,,',
                 '140475231,,stalled-cycles-backend,178954286,49.00,,']
        for line in lines:
            observer.consume('1,' + line)
        for line in [*lines[:-1], '<not counted>,,stalled-cycles-backend,0,100.00,,']:
            observer.consume('1.002,' + line)
        result = observer.finish()
        self.assertIsNone(result['sampling_error'])
        first, final = (row['events'] for row in result['intervals'])
        self.assertEqual(first['cycles']['running_percent'], 100)
        self.assertEqual(first['instructions']['running_percent'], 100)
        self.assertEqual(first['stalled-cycles-backend'],
                         {'count': 140475231, 'running_nanoseconds': 178954286, 'running_percent': 49.0})
        self.assertIsNone(final['stalled-cycles-backend']['count'])
        self.assertEqual(final['stalled-cycles-backend']['running_nanoseconds'], 0)

        unobserved = counters.HardwareCounters('8')
        for line in [*lines[:-1], '<not counted>,,stalled-cycles-backend,0,100.00,,']:
            unobserved.consume('1,' + line)
        self.assertIn('incomplete', unobserved.finish()['sampling_error'])
        for unavailable in ('<not supported>,,stalled-cycles-backend,0,100.00,,',
                            '<not counted>,,instructions,0,100.00,,',
                            '<not counted>,,stalled-cycles-frontend,1000,100.00,,'):
            with self.subTest(row=unavailable), self.assertRaises(QualificationError):
                counters.HardwareCounters('8').consume('1,' + unavailable)

    def test_early_exit_and_observer_timeout_cannot_claim_complete_evidence(self):
        for outcome in ('early', 'timeout', 'error'):
            process = self.process()
            if outcome == 'early':
                process.poll.return_value = 0
            elif outcome == 'timeout':
                process.wait.side_effect = [subprocess.TimeoutExpired('perf', 5), -9]
            else:
                process.wait.return_value = 1
            with self.subTest(outcome=outcome), patch.object(counters.subprocess, 'Popen', return_value=process):
                observer = counters.HardwareCounters('8')
                observer.start()
                self.assertIsNotNone(observer.finish()['sampling_error'])
                if outcome == 'timeout':
                    process.kill.assert_called_once()


if __name__ == '__main__':
    unittest.main()
