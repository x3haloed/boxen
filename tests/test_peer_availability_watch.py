"""Watcher failure receipts and real native peer transport, without inference."""
import importlib.util
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch
import io

spec = importlib.util.spec_from_file_location(
    'peer_watch', Path(__file__).resolve().parents[1]/'scripts'/'peer-availability-watch.py')
watch = importlib.util.module_from_spec(spec)
spec.loader.exec_module(watch)


class Notifier:
    def __init__(self, fails=False):
        self.calls = []
        self.fails = fails

    def tool(self, name, arguments):
        self.calls.append((name, arguments))
        if self.fails:
            raise OSError('Reply was lost after notification dispatch')
        return {'content': [], 'isError': False}


class WatcherTests(unittest.TestCase):
    def test_first_failure_is_retained_and_targets_exact_chat_once(self):
        for lost_reply in (False, True):
            with self.subTest(lost_reply=lost_reply), tempfile.TemporaryDirectory() as root:
                original = watch.peer_request
                attempts = []
                def fail(config, request):
                    attempts.append(request)
                    raise OSError('Controlled peer outage')
                watch.peer_request = fail
                try:
                    notifier = Notifier(fails=lost_reply)
                    config = {'output': root, 'peer': 'a'*64, 'address': 'example.invalid:42424',
                              'thread_id': 'fixture-exact-chat', 'interval_seconds': .01}
                    code = watch.run(config, notifier)
                    report = json.loads((Path(root)/'failure.json').read_text())
                    self.assertEqual(code, 2 if lost_reply else 1)
                    self.assertEqual(len(attempts), 1)
                    self.assertEqual(len(notifier.calls), 1)
                    self.assertEqual(notifier.calls[0][0], 'send_message_to_thread')
                    self.assertEqual(notifier.calls[0][1]['threadId'], 'fixture-exact-chat')
                    self.assertIn('Controlled peer outage', notifier.calls[0][1]['prompt'])
                    self.assertEqual(report['recent'][0]['request']['op'], 'list')
                    self.assertFalse(report['recent'][0]['ok'])
                    self.assertEqual(report['notification'],
                                     'unknown_or_rejected' if lost_reply else 'accepted')
                finally:
                    watch.peer_request = original

    def test_catalog_cannot_loop_on_a_repeated_cursor(self):
        cursor = {'created_at': 1, 'id': 'a'*64}
        original = watch.peer_request
        watch.peer_request = lambda *_: {'summaries': [], 'next_after': cursor}
        try:
            with self.assertRaisesRegex(RuntimeError, 'did not advance'):
                watch.catalog({}, lambda request, action: action(), threading.Event())
        finally:
            watch.peer_request = original

    def test_observer_distinguishes_remote_peer_failure_from_observer_loss(self):
        for loss in (False, True):
            with self.subTest(loss=loss), tempfile.TemporaryDirectory() as root:
                (Path(root)/'control-token').write_text('fixture-capability')
                event = {'event': 'connect.failed', 'context': {'peer_id': 'a'*64},
                         'fields': {'error': 'Controlled cross-host connection failure'}}
                wire = (json.dumps({'error': 'Observer disconnected'}) if loss else
                        json.dumps({'records': [event]})).encode()+b'\n'
                failures = watch.queue.Queue()
                ready = threading.Event()
                config = {'home': root, 'origin': 'http://127.0.0.1:42425', 'peer': 'a'*64,
                          'observer': {'peer': 'b'*64, 'address': 'observer.invalid:42424'}}
                with patch.object(watch.urllib.request, 'urlopen', return_value=io.BytesIO(wire)):
                    watch.observe(config, failures, threading.Event(), ready)
                failure = failures.get_nowait()
                self.assertEqual(failure['source'], 'observer_transport' if loss else
                                 'remote_observed_connection')
                self.assertTrue(ready.is_set())

    @unittest.skipUnless(os.environ.get('BOXEN_WATCH_TEST_BINARY'), 'Native binary is opt-in')
    def test_actual_authenticated_native_transport_and_stopped_daemon(self):
        binary = os.environ['BOXEN_WATCH_TEST_BINARY']
        def port():
            with socket.socket() as s:
                s.bind(('127.0.0.1', 0))
                return s.getsockname()[1]
        with tempfile.TemporaryDirectory() as root:
            home = str(Path(root)/'home')
            peer_port, ui_port = port(), port()
            process = subprocess.Popen([binary, '--data-dir', home, 'serve',
                '--listen', f'127.0.0.1:{peer_port}', '--ui', f'127.0.0.1:{ui_port}'],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                for _ in range(3):
                    self.assertTrue(process.stdout.readline())
                identity = json.loads((Path(home)/'identity.json').read_text())['public']
                config = {'boxen_command': [binary], 'home': home,
                          'address': f'127.0.0.1:{peer_port}', 'peer': identity,
                          'timeout_seconds': 2}
                result = watch.peer_request(config, {'op': 'list', 'summary_page': {'after': None}})
                self.assertEqual(result['summaries'], [])
                self.assertEqual(watch.peer_request(config, {'op': 'resident_list'}), [])
                process.terminate()
                process.wait(timeout=5)
                with self.assertRaisesRegex(RuntimeError, 'Boxen exit|exceeded.*deadline'):
                    watch.peer_request(config, {'op': 'list', 'summary_page': {'after': None}})
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=5)
                process.stdout.close()
                process.stderr.close()


if __name__ == '__main__':
    unittest.main()
