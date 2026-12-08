"""Host-native launch commands and shared daemon-cluster harness for smoke scripts."""
import json
import os
import pathlib
import queue
import shlex
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

_wrappers = tempfile.TemporaryDirectory(prefix='boxen-smoke-launchers-')


def boxen_command(binary=None):
    root = pathlib.Path(__file__).resolve().parent.parent
    if binary is None:
        binary = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else root / 'target/release/boxen')
    resolved = pathlib.Path(binary).resolve()
    return (['/bin/bash'] if resolved.suffix == '.com' else []) + [str(resolved)]


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def fake_codex():
    return python_launcher('fake-codex.py')


def python_launcher(name):
    fixture = pathlib.Path(__file__).resolve().parent.parent / 'tests' / name
    if os.name != 'nt':
        fixture.chmod(0o755)
        return fixture
    wrapper = pathlib.Path(_wrappers.name) / (fixture.stem + '.cmd')
    wrapper.write_text(f'@echo off\n"{sys.executable}" "{fixture}" %*\n')
    return wrapper


def python_shell(source):
    """A Python effect executed through the daemon's actual native shell."""
    arguments = [sys.executable, '-c', source]
    return subprocess.list2cmdline(arguments) if os.name == 'nt' else shlex.join(arguments)


class PipeLines:
    """Bounded waits for subprocess lines; Windows select only accepts sockets."""
    def __init__(self, pipe):
        self.lines = queue.Queue()
        def read():
            while True:
                line = pipe.readline()
                if not line:
                    break
                self.lines.put(line)
            self.lines.put(None)
        threading.Thread(target=read, daemon=True).start()

    def get(self, timeout=10):
        try:
            line = self.lines.get(timeout=timeout)
        except queue.Empty as error:
            raise AssertionError('subprocess stopped producing lines') from error
        assert line is not None, 'subprocess stream ended early'
        return line


def windows_cpu(process):
    """Kernel plus user CPU seconds for an owned live subprocess."""
    import ctypes
    from ctypes import wintypes
    times = [wintypes.FILETIME() for _ in range(4)]
    get_times = ctypes.windll.kernel32.GetProcessTimes
    get_times.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
    get_times.restype = wintypes.BOOL
    if not get_times(wintypes.HANDLE(int(process._handle)), *[ctypes.byref(t) for t in times]):
        raise ctypes.WinError()
    return sum((t.dwHighDateTime << 32) | t.dwLowDateTime for t in times[2:]) / 10000000


def process_cpu(process):
    """Cross-platform user+system CPU seconds for a live child process."""
    if os.name == 'nt':
        return windows_cpu(process)
    stat = pathlib.Path(f'/proc/{process.pid}/stat')
    if stat.exists():
        parts = stat.read_text().rsplit(')', 1)[1].split()
        return (int(parts[11]) + int(parts[12])) / os.sysconf('SC_CLK_TCK')
    value = subprocess.check_output(['ps', '-p', str(process.pid), '-o', 'time='], text=True).strip()
    total = 0.0
    for part in value.split(':'):
        total = total * 60 + float(part)
    return total


def until(predicate, seconds=12, interval=0.04, message='condition did not become true'):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(interval)
    raise AssertionError(message)


class DaemonCluster:
    """Disposable N-daemon test cluster with pairing, control API, watch, and cleanup."""

    def __init__(self, binary=None, count=2, prefix='boxen-smoke-', extra_args=None,
                 env=None, trust_all=True, peer_label='Test peer', start_all=True):
        self.command = boxen_command(binary)
        self.count = count
        self.default_extra_args = list(extra_args or [])
        self.default_env = env
        self._temp = tempfile.TemporaryDirectory(prefix=prefix)
        self.root = pathlib.Path(self._temp.name).resolve()
        self.dirs = [self.root / chr(ord('a') + i) for i in range(count)]
        self.peers = [free_port() for _ in range(count)]
        self.uis = [free_port() for _ in range(count)]
        self.processes = [None] * count
        self.tokens = [None] * count
        self._all_processes = []
        self.keys = [self.cli_out(i, 'identity') for i in range(count)]
        if trust_all and count > 1:
            for i in range(count):
                for j in range(count):
                    if i != j:
                        self.cli(i, 'trust', self.keys[j], peer_label)
        if start_all:
            for i in range(count):
                self.start(i)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def cli(self, i, *args, check=True, timeout=20, env=None):
        return subprocess.run(
            self.command + ['--data-dir', str(self.dirs[i]), *args],
            capture_output=True, text=True, encoding='utf-8',
            check=check, timeout=timeout, env=env if env is not None else self.default_env,
        )

    def cli_out(self, i, *args, timeout=20, env=None):
        return self.cli(i, *args, check=True, timeout=timeout, env=env).stdout.strip()

    def start(self, i, extra_args=None, env=None):
        args = self.default_extra_args if extra_args is None else list(extra_args)
        run_env = self.default_env if env is None else env
        proc = subprocess.Popen(
            self.command + [
                '--data-dir', str(self.dirs[i]), 'serve',
                '--listen', f'127.0.0.1:{self.peers[i]}',
                '--ui', f'127.0.0.1:{self.uis[i]}', *args,
            ],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding='utf-8', env=run_env,
        )
        self.processes[i] = proc
        self._all_processes.append(proc)
        lines = [proc.stdout.readline().strip() for _ in range(3)]
        assert 'Local controls:' in lines[-1], (lines, proc.stderr.read() if proc.poll() is not None else '')
        token = lines[-1].split('#', 1)[1]
        self.tokens[i] = token
        return token

    def stop(self, i, kill=False):
        proc = self.processes[i]
        if proc is None:
            return
        if proc.poll() is None:
            (proc.kill if kill else proc.terminate)()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        for pipe in (proc.stdout, proc.stderr):
            if pipe and not pipe.closed:
                pipe.close()

    def restart(self, i, kill=False, extra_args=None, env=None):
        self.stop(i, kill=kill)
        return self.start(i, extra_args=extra_args, env=env)

    def target(self, i=1, local=False):
        return {'peer': self.keys[i], 'address': '' if local else f'127.0.0.1:{self.peers[i]}'}

    def _post(self, path, payload, i=0, timeout=20):
        req = urllib.request.Request(
            f'http://127.0.0.1:{self.uis[i]}/api/{path}',
            headers={'Authorization': 'Bearer ' + self.tokens[i], 'Content-Type': 'application/json'},
            data=json.dumps(payload).encode(),
        )
        return urllib.request.urlopen(req, timeout=timeout)

    def operation(self, request, i=0, target=1, address=None, timeout=20):
        dest = self.target(target, local=(i == target and address is None))
        if address is not None:
            dest['address'] = address
        with self._post('operation', {**dest, 'request': request}, i=i, timeout=timeout) as resp:
            return json.load(resp)

    def watch(self, request, i=0, target=1, address=None, timeout=20):
        dest = self.target(target, local=(i == target and address is None))
        if address is not None:
            dest['address'] = address
        return self._post('watch', {**dest, 'request': request}, i=i, timeout=timeout)

    def collect(self, run_id, after=0, i=0, target=1, address=None, until_kind=None, timeout=20):
        events = []
        with self.watch({'id': run_id, 'after': after}, i=i, target=target, address=address, timeout=timeout) as stream:
            for line in stream:
                batch = json.loads(line)
                assert 'error' not in batch, batch
                events.extend(batch['events'])
                if until_kind and any(e['kind'] == until_kind for e in events):
                    return events, batch['snapshot']
                if batch['done']:
                    return events, batch['snapshot']
        raise AssertionError('stream ended without terminal state')

    def rejected(self, action, codes=(422,), text=None, **kwargs):
        try:
            if callable(action):
                action()
            else:
                self.operation(action, **kwargs)
        except urllib.error.HTTPError as error:
            detail = error.read().decode(errors='replace')
            assert error.code in codes, (error.code, detail)
            if text:
                assert text in detail, detail
            return detail
        raise AssertionError('operation was unexpectedly accepted')

    def close(self):
        for proc in self._all_processes:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
            for pipe in (proc.stdout, proc.stderr):
                if pipe and not pipe.closed:
                    pipe.close()
        self._temp.cleanup()
