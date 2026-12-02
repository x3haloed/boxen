#!/usr/bin/env python3
"""Stop at the first peer failure, retain evidence, and notify an existing chat.

Host addresses, executable paths and chat IDs come from an untracked JSON config.
The active probe uses the real Boxen CLI/Noise transport, including when the
target is this host. An optional diagnostic subscription also observes another
daemon's actual outbound attempts to the target; this is distinct from probing
that daemon's loopback UI. No workload is submitted and no retry hides a failure.
"""
import argparse
from collections import deque
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time
import urllib.request


def utc():
    return datetime.now(timezone.utc).isoformat()


def save(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + '.pending')
    temporary.write_text(json.dumps(value, indent=2) + '\n', encoding='utf-8')
    os.replace(temporary, path)


class Notifier:
    """Shell-free local adapter; configuration owns destination and integration."""
    def __init__(self, config):
        self.config = config

    def invoke(self, payload):
        result = subprocess.run(
            self.config['notification_command'], input=json.dumps(payload),
            capture_output=True, text=True, encoding='utf-8', timeout=30,
            creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        if result.returncode:
            raise RuntimeError('Notification adapter failed: '+result.stderr[:4096])
        response = json.loads(result.stdout)
        if response.get('isError'):
            raise RuntimeError('Notification adapter rejected the message: '+str(response)[:4096])
        return response

    def preflight(self):
        result = self.invoke({'action': 'preflight',
                              'thread_id': self.config['thread_id']})
        if result.get('verified_thread_id') != self.config['thread_id']:
            raise RuntimeError('Notification destination could not be verified')

    def tool(self, name, arguments):
        return self.invoke({'action': 'notify', 'thread_id': arguments['threadId'],
                            'host_id': arguments['hostId'], 'prompt': arguments['prompt']})

    def close(self):
        pass


def peer_request(config, request):
    command = config['boxen_command'] + [
        '--data-dir', config['home'], 'request', config['address'],
        config['peer'], json.dumps(request, separators=(',', ':'))]
    # Responses are discarded after validation; conversation contents are not
    # retained in the watcher's evidence. Temporary files bound Python heap use.
    with tempfile.TemporaryFile() as output, tempfile.TemporaryFile() as errors:
        process = subprocess.Popen(
            command, stdout=output, stderr=errors,
            creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        try:
            process.wait(timeout=config.get('timeout_seconds', 8))
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            raise RuntimeError('Peer request exceeded the configured deadline')
        errors.seek(0)
        error = errors.read(8192).decode('utf-8', errors='replace')
        if process.returncode:
            raise RuntimeError(f'Boxen exit {process.returncode}: {error}')
        if output.tell() > 8 * 1024 * 1024:
            raise RuntimeError('Peer response exceeded 8 MiB')
        output.seek(0)
        result = json.load(output)
        if isinstance(result, dict) and 'error' in result:
            raise RuntimeError(str(result['error']))
        return result


def catalog(config, record, stop):
    after = None
    for page in range(10000):
        if stop.is_set():
            return
        request = {'op': 'list', 'summary_page': {'after': after}}
        result = record(request, lambda: peer_request(config, request))
        if not isinstance(result, dict) or not isinstance(result.get('summaries'), list):
            raise RuntimeError('Peer returned an invalid summary page')
        next_after = result.get('next_after')
        if next_after is None:
            return
        cursor = lambda c: (c['created_at'], c['id'])
        if after is not None and cursor(next_after) <= cursor(after):
            raise RuntimeError('Peer summary cursor did not advance')
        after = next_after
    raise RuntimeError('Catalog exceeded the bounded page count')


def observe(config, failures, stop, observer_ready):
    observer = config['observer']
    token = (Path(config['home']) / 'control-token').read_text().strip()
    body = {'peer': observer['peer'], 'address': observer['address'],
            'request': {'filter': {'level': 'warn', 'targets': ['peer'],
                'events': ['connect.failed', 'logging.dropped'],
                'payloads': False}}}
    request = urllib.request.Request(
        config['origin'] + '/api/logs', data=json.dumps(body).encode(),
        headers={'Authorization': 'Bearer ' + token,
                 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=8) as stream:
            observer_ready.set()
            while not stop.is_set():
                line = stream.readline(256 * 1024)
                if not line:
                    raise RuntimeError('Remote diagnostic subscription ended')
                if len(line) >= 256 * 1024:
                    raise RuntimeError('Remote diagnostic batch exceeded its bound')
                batch = json.loads(line)
                if batch.get('error') or batch.get('done'):
                    raise RuntimeError(str(batch.get('error', 'Remote subscription closed')))
                for event in batch.get('records', []):
                    if event['event'] == 'logging.dropped':
                        raise RuntimeError('Remote diagnostic loss: '+json.dumps(event))
                    if event.get('context', {}).get('peer_id') == config['peer']:
                        failures.put({'source': 'remote_observed_connection',
                                      'at': utc(), 'event': event})
                        return
    except Exception as error:
        if not stop.is_set():
            failures.put({'source': 'observer_transport', 'at': utc(),
                          'error': str(error)})


def run(config, notifier):
    root = Path(config['output'])
    recent = deque(maxlen=120)
    failures = queue.Queue()
    stop = threading.Event()
    ready = threading.Event()
    status = {'started_at': utc(), 'state': 'starting',
              'peer': config['peer'], 'address': config['address'],
              'thread_id': config['thread_id'], 'pid': os.getpid()}

    def record(request, action):
        start = time.monotonic()
        row = {'at': utc(), 'request': request}
        try:
            result = action()
            row['ok'] = True
            return result
        except Exception as error:
            row.update(ok=False, error=str(error))
            raise
        finally:
            row['elapsed_ms'] = round((time.monotonic()-start)*1000)
            recent.append(row)

    def active():
        try:
            while not stop.is_set():
                catalog(config, record, stop)
                if stop.is_set():
                    return
                request = {'op': 'resident_list'}
                result = record(request, lambda: peer_request(config, request))
                if not isinstance(result, list):
                    raise RuntimeError('Peer returned an invalid resident catalog')
                if stop.is_set():
                    return
                status.update(state='watching', last_success_at=utc(),
                              observer_connected=ready.is_set(), recent=list(recent))
                save(root/'status.json', status)
                stop.wait(config.get('interval_seconds', 2))
        except Exception as error:
            failures.put({'source': 'active_peer_probe', 'at': utc(),
                          'error': str(error)})

    save(root/'status.json', status)
    if config.get('observer'):
        threading.Thread(target=observe,
                         args=(config, failures, stop, ready), daemon=True).start()
    threading.Thread(target=active, daemon=True).start()
    try:
        failure = failures.get()
        stop.set()
        report = {**status, 'state': 'failed', 'failure': failure,
                  'recent': list(recent), 'notification': 'not_attempted'}
        report_path = (root/'failure.json').resolve()
        save(report_path, report)
        prompt = (
            'The authorized Boxen availability watcher detected its first failure. '
            'This is a diagnostic report, not a new workload submission. '
            f'Source: {failure["source"]}. UTC time: {failure["at"]}. '
            f'Details: {json.dumps(failure)[:5000]}. '
            f'The complete private report and recent request timings are in {report_path}. '
            'Investigation can continue in this exact chat using that evidence; '
            'the watcher has stopped and has not restarted either daemon or replayed work.')
        # Notification dispatch is deliberately attempted once: a lost response
        # does not establish that the visible message failed to arrive.
        report['notification'] = 'dispatch_started'
        save(report_path, report)
        try:
            result = notifier.tool('send_message_to_thread', {
                'threadId': config['thread_id'], 'hostId': config.get('host_id', 'local'),
                'prompt': prompt})
            report.update(notification='accepted', notification_result=result)
        except Exception as error:
            report.update(notification='unknown_or_rejected', notification_error=str(error))
        save(report_path, report)
        save(root/'status.json', report)
        print(json.dumps({'failure': failure, 'notification': report['notification'],
                          'report': str(report_path)}), flush=True)
        return 1 if report['notification'] == 'accepted' else 2
    finally:
        stop.set()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--config', type=Path, required=True)
    parser.add_argument('--preflight', action='store_true')
    args = parser.parse_args()
    config = json.loads(args.config.read_text(encoding='utf-8-sig'))
    if config.get('interval_seconds', 2) <= 0 or config.get('timeout_seconds', 8) <= 0:
        parser.error('Probe interval and deadline are positive numbers')
    notifier = Notifier(config)
    try:
        notifier.preflight()
        if args.preflight:
            print('Exact destination chat verified through the notification adapter')
            return 0
        return run(config, notifier)
    finally:
        notifier.close()


if __name__ == '__main__':
    raise SystemExit(main())
