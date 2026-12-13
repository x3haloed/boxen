#!/usr/bin/env python3
"""Antigravity ACP contract through two authenticated daemons and the ordinary CLI."""
import json
import os
import pathlib
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

from smoke_helpers import PipeLines, python_launcher

root = pathlib.Path(__file__).resolve().parent.parent
binary = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else root / 'target/release/boxen').resolve()
command = (['/bin/bash'] if binary.suffix == '.com' else []) + [str(binary)]
fixture = python_launcher('fake-antigravity.py')


def port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def uid():
    return secrets.token_hex(32)


with tempfile.TemporaryDirectory(prefix='boxen-acp-smoke-') as temp:
    path = pathlib.Path(temp)
    paths = [path / 'a', path / 'b']
    workspaces = [path / name for name in ('anon', 'resident')]
    for workspace in workspaces:
        workspace.mkdir()
    peer_ports = [port(), port()]
    interface_ports = [port(), port()]
    processes, tokens = [], []
    logs = [(path / f'daemon-{index}.stderr').open('w+') for index in range(2)]

    def cli(index, *args):
        return subprocess.check_output(command + ['--data-dir', str(paths[index]), *args], text=True, timeout=15).strip()

    keys = [cli(i, 'identity') for i in range(2)]
    home = path / 'runtime-home'
    install_dir = home / '.local' / 'bin'
    install_dir.mkdir(parents=True)
    search_dir = path / 'path-bin'
    search_dir.mkdir()
    loader_dir = path / 'loader-bin'
    loader_dir.mkdir()
    if binary.suffix == '.com':
        # A cold APE interpreter needs shell utilities even with an isolated PATH.
        for tool in ('uname', 'mkdir', 'dd', 'gzip', 'chmod', 'mv', 'cc'):
            if executable := shutil.which(tool):
                (loader_dir / tool).symlink_to(executable)
    env = os.environ.copy()
    env.pop('BOXEN_ANTIGRAVITY', None)
    env.update(HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / 'AppData' / 'Local'))
    env['PATH'] = os.pathsep.join(map(str, (search_dir, loader_dir)))
    client_env = dict(env, PATH=str(loader_dir), HOME=str(path), USERPROFILE=str(path), LOCALAPPDATA=str(path))
    if os.name != 'nt':
        (search_dir / 'python3').symlink_to(sys.executable)
        # A non-executable PATH entry must not hide the standard installation.
        (search_dir / 'agy').write_text('unusable fixture')
    for data in paths:
        (data / 'execution.json').write_text('{"mode":"inherit"}')
    dest = [f'127.0.0.1:{p}' for p in peer_ports]
    remote = [dest[1], keys[1]]

    def api(request, watch=False, local=False):
        target = {'peer': keys[0], 'address': ''} if local else {'peer': keys[1], 'address': dest[1]}
        req = urllib.request.Request(
            f'http://127.0.0.1:{interface_ports[0]}/api/' + ('watch' if watch else 'operation'),
            data=json.dumps({**target, 'request': request}).encode(),
            headers={'Authorization': 'Bearer ' + tokens[0], 'Content-Type': 'application/json'})
        response = urllib.request.urlopen(req, timeout=10)
        if watch:
            return response
        with response:
            return json.load(response)

    def collect(run_id, after=0, kind=None):
        events = []
        deadline = time.monotonic() + 12
        with api({'id': run_id, 'after': after}, watch=True) as stream:
            for line in stream:
                batch = json.loads(line)
                assert 'error' not in batch, batch
                events.extend(batch['events'])
                if batch['done'] or any(event['kind'] == kind for event in events):
                    return events, batch['snapshot']
                assert time.monotonic() < deadline, (kind, events)
        raise AssertionError('The watch closed before the requested observation')

    def start(prompt, thread=None, ident=None, model='fixture-model', effort=None, require=None):
        args = ['start', *remote, str(workspaces[0]), model, prompt, '--backend', 'antigravity', '--id', ident or uid()]
        if thread:
            args += ['--thread', thread]
        if effort:
            args += ['--reasoning-effort', effort]
        if require:
            args += ['--require', require]
        return json.loads(cli(0, *args))['record']['spec']

    def rejected(request, expected):
        try:
            api(request)
        except urllib.error.HTTPError as error:
            assert error.code == 422 and expected in error.read().decode()
        else:
            raise AssertionError('The daemon accepted an unsupported request')

    try:
        for i in range(2):
            cli(i, 'trust', keys[1-i], 'Paired fixture', '--address', dest[1-i])
            args = ['--antigravity', str(fixture)] if i and os.name == 'nt' else []
            process = subprocess.Popen(
                command + ['--data-dir', str(paths[i]), 'serve', '--listen', dest[i],
                           '--ui', f'127.0.0.1:{interface_ports[i]}', *args],
                env=env if i else client_env, stdout=subprocess.PIPE, stderr=logs[i], text=True)
            processes.append(process)
            lines = PipeLines(process.stdout)
            try:
                for _ in range(3):
                    line = lines.get()
            except AssertionError as error:
                logs[i].seek(0)
                raise AssertionError(f'Fixture daemon {i} failed to start: {logs[i].read()}') from error
            assert 'Local controls:' in line
            tokens.append(line.strip().split('#')[1])

        runtime = lambda **kw: next(b for b in api({'op': 'runtime_info'}, **kw)['backends'] if b['id'] == 'antigravity')
        assert not runtime(local=True)['configured']
        if os.name != 'nt':
            assert not runtime()['configured']
            rejected({'op': 'antigravity_models'}, 'Antigravity is unavailable')
            missing_id = uid()
            rejected({'op': 'start', 'spec': {'id': missing_id, 'thread_id': missing_id,
                      'backend': 'antigravity', 'cwd': str(workspaces[0]), 'prompt': 'Fixture'}},
                     'Antigravity is unavailable')
            rejected({'op': 'get', 'id': missing_id}, 'not found')
            (install_dir / 'agy').symlink_to(fixture)
        assert runtime()['configured']
        assert not runtime(local=True)['configured']
        expected_models = {'models': [{'model': name, 'label': name}
                                      for name in ('fixture-default', 'fixture-model')]}
        expected_models['models'][0].update(is_default=True, reasoning_modes=[
            {'id': level, 'label': level} for level in ('low', 'high')])
        assert api({'op': 'antigravity_models'}) == expected_models
        assert api({'op': 'antigravity_models'}) == expected_models
        assert (paths[1] / 'antigravity-model-catalog' / 'catalog-opened').read_text() == 'open\n'
        assert (paths[1] / 'antigravity-model-catalog' / 'catalog-closed').read_text() == 'close\n'
        if os.name != 'nt':
            (search_dir / 'agy').unlink()
            (search_dir / 'agy').symlink_to(fixture)
            assert api({'op': 'antigravity_models'}) == expected_models
            assert (paths[1] / 'antigravity-model-catalog' / 'catalog-opened').read_text() == 'open\nopen\n'
            (install_dir / 'agy').unlink()
            assert runtime()['configured']
            print('PASS running daemon discovers the standard installation and prefers a usable PATH entry')
        selected = api({'op': 'antigravity_models', 'model': 'fixture-model'})['models']
        assert 'reasoning_modes' not in selected[0]
        assert [mode['id'] for mode in selected[1]['reasoning_modes']] == ['medium', 'high']
        assert api({'op': 'antigravity_models'}) == expected_models
        assert api({'op': 'list'}) == []
        print('PASS authenticated Antigravity catalog, grouped models, native close, cache and no accepted run')
        request_id = uid()
        assert 'late_activity' in runtime()['request_capabilities']
        assert 'live_steering' not in runtime()['activation_capabilities']
        probe = {'id': request_id, 'thread_id': request_id, 'backend': 'openrouter',
                 'cwd': str(workspaces[0]), 'prompt': 'No execution', 'required_capabilities': ['live_steering']}
        rejected({'op': 'start_checked', 'spec': probe}, 'live_steering')
        rejected({'op': 'start', 'spec': probe}, 'start_checked')
        rejected({'op': 'get', 'id': request_id}, 'not found')
        first = start('LATE_WAKE', ident=request_id, effort='high', require='late_activity,input_responses')
        assert set(first['required_capabilities']) == {'late_activity', 'input_responses'}
        assert start('LATE_WAKE', ident=request_id, effort='high', require='input_responses,late_activity') == first
        rejected({'op': 'start_checked', 'spec': {**first, 'required_capabilities': ['late_activity']}}, 'different input')
        early, running = collect(first['id'], kind='input_requested')
        assert running['status'] in ('running', 'waiting'), [(event['kind'], event['data'].get('detail')) for event in early]
        assert any(e['kind'] == 'reasoning_delta' for e in early)
        assert any(e['kind'] == 'backend_prompt_ended' and e['data']['pending_tools'] == 1 for e in early)
        info = api({'op': 'runtime_info', 'run_id': request_id})
        assert info['declared']['id'] == 'antigravity' and info['requested']['reasoning_effort'] == 'high'
        assert info['observed']['session']['settings'] == {'model': 'fixture-model', 'thought_level': 'high'}
        assert any(e['seq'] == info['observed']['seq'] and e['data'] == info['observed']['session']
                   for e in early)

        assert not api({'op': 'thread_result', 'id': first['id']})['done']
        choose = ['respond', *remote, first['id'], '"wake-question"']
        cli(0, *choose, '{"option_id":"invalid"}')
        errors, observed = collect(first['id'], early[-1]['seq'], kind='control_error')
        assert observed['status'] == 'waiting'
        cli(0, *choose, '{"option_id":"second"}')
        late, done = collect(first['id'], errors[-1]['seq'])
        all_events = early + errors + late
        assert done['status'] == 'completed'
        assert [e['seq'] for e in all_events] == list(range(1, done['last_seq'] + 1))
        assert api({'op': 'thread_result', 'id': first['id']})['response'] == 'Late answer after the scheduled wake.'

        follow = start('follow-up', first['thread_id'])
        events, resumed = collect(follow['id'])
        assert resumed['status'] == 'completed' and resumed['backend_thread'] == done['backend_thread']
        assert any(e['kind'] == 'tool_result' and e['data']['output_kind'] == 'aggregate' for e in events)
        assert not any(e['kind'] == 'tool_output' for e in events)
        (workspaces[0] / '.native-acp-session').unlink()
        rebuilt = start('RECONSTRUCT', first['thread_id'])
        events, restored = collect(rebuilt['id'])
        assert restored['status'] == 'completed' and restored['backend_thread'] != resumed['backend_thread']
        assert any(e['kind'] == 'backend_session_rebuilt' for e in events)

        for action in ('accept', 'decline', 'cancel'):
            form = start('FORM', require='input_responses')
            waiting, _ = collect(form['id'], kind='input_requested')
            event = next(e['data'] for e in waiting if e['kind'] == 'input_requested')
            assert event['kind'] == 'form' and event['request_id'] == 41 and event['call_id'] == 'form-tool'
            assert event['requested_schema']['properties']['shape']['oneOf'][1]['const'] == '2'
            if action == 'cancel':
                cli(0, 'cancel', *remote, form['id'])
                events, settled = collect(form['id'], waiting[-1]['seq'])
                assert settled['status'] == 'cancelled'
                assert any(e['kind'] == 'request_cancelled' and e['data']['request_id'] == 41 for e in events)
                continue
            respond = ['respond', *remote, form['id']]
            cursor = waiting[-1]['seq']
            if action == 'accept':
                for request, content in (('"41"', {'shape': '2'}), ('41', {}),
                                         ('41', {'shape': 'Square'}), ('41', {'shape': '2', 'extras': ['x', 'x']})):
                    cli(0, *respond, request, json.dumps({'action': 'accept', 'content': content}))
                    errors, snapshot = collect(form['id'], cursor, kind='control_error')
                    assert snapshot['status'] == 'waiting'
                    cursor = errors[-1]['seq']
            reply = {'action': action}
            if action == 'accept':
                reply['content'] = {'shape': '2', 'extras': ['x']}
            cli(0, *respond, '41', json.dumps(reply))
            events, settled = collect(form['id'], cursor)
            assert settled['status'] == 'completed'
            assert any(e['kind'] == 'request_answered' and e['data']['action'] == action for e in events)
            assert api({'op': 'thread_result', 'id': form['id']})['response'] == 'Form outcome: ' + action
        events, settled = collect(start('UNSUPPORTED_FORM')['id'])
        assert settled['status'] == 'completed'
        assert any(e['kind'] == 'request_declined' and e['data']['request_id'] == 42 for e in events)
        assert not any(e['kind'] == 'input_requested' for e in events)
        print('PASS Antigravity ACP forms, exact IDs, invalid answers, decline and native cancellation')

        chosen = start('initial model', model=expected_models['models'][0]['model'])
        _, initial = collect(chosen['id'])
        model_change = dict(chosen, id=uid(), prompt='changed model for this follow-up',
                            model=expected_models['models'][1]['model'])
        api({'op': 'start', 'spec': model_change, 'after': chosen['id']})
        _, changed = collect(model_change['id'])
        assert changed['status'] == 'completed' and changed['backend_thread'] == initial['backend_thread']
        assert api({'op': 'runtime_info', 'run_id': chosen['id']})['observed']['session']['model'] == 'fixture-default'
        assert api({'op': 'runtime_info', 'run_id': model_change['id']})['observed']['session']['model'] == 'fixture-model'
        print('PASS an offered Antigravity model change on a resumed idle thread')

        async_wake = start('ASYNC_COMMAND_WAKE', require='late_activity')
        wake_events, wake_done = collect(async_wake['id'])
        assert wake_done['status'] == 'completed', wake_done
        assert not any(e['kind'] == 'antigravity_prompt_state' and e['data'].get('state') == 'ready' for e in wake_events)
        assert any(e['kind'] == 'tool_approval_decision' and e['data'].get('request_id') == 'wake-perm' and e['data'].get('action') == 'accept' for e in wake_events)
        assert 'Fixed after async wake.' in api({'op': 'thread_result', 'id': async_wake['id']})['response']
        print('PASS non-daemon async run_command stays active for reactive wake and auto-approves follow-up tools')

        origin = start('BACKGROUND_COMMAND')
        opened, ready = collect(origin['id'], kind='antigravity_prompt_state')
        if ready.get('native_prompt') != 'ready':
            later, ready = collect(origin['id'], opened[-1]['seq'], kind='antigravity_prompt_state')
            opened += later
        assert ready['native_prompt'] == 'ready' and ready['status'] == 'running'
        assert not api({'op': 'thread_result', 'id': origin['id']})['done']
        rejected({'op': 'start', 'spec': dict(origin, id=uid(), model='fixture-default'),
                  'after': origin['id']}, 'thread already has an active run')
        interim = dict(origin, id=uid(), prompt='FOLLOW_BACKGROUND_KEEP')
        api({'op': 'start', 'spec': interim, 'after': origin['id']})
        interim_events, interim_result = collect(interim['id'])
        assert interim_result['status'] == 'completed'
        assert interim_result['backend_thread'] == ready['backend_thread']
        assert any(e['kind'] == 'resident_bridge_call' for e in interim_events)
        assert not api({'op': 'thread_result', 'id': origin['id']})['done']
        continuation = dict(origin, id=uid(), prompt='FOLLOW_BACKGROUND')
        request = {'op': 'start', 'spec': continuation, 'after': interim['id']}
        api(request)
        assert api(request)['record']['spec']['id'] == continuation['id']
        events, continued = collect(continuation['id'])
        original_events, settled = collect(origin['id'])
        assert continued['status'] == settled['status'] == 'completed'
        assert continued['backend_thread'] == ready['backend_thread'] == settled['backend_thread']
        assert any(e['kind'] == 'tool_result' and e['data'].get('result') == 'late original command output'
                   for e in original_events)
        assert not any(e['data'].get('call_id') == 'background-command' for e in events)
        assert any(e['kind'] == 'resident_bridge_call' for e in events)
        assert not any(e['kind'] == 'resident_bridge_call' for e in original_events)
        assert api({'op': 'thread_result', 'id': continuation['id']})['response'] == 'A new prompt used the same session.'
        print('PASS native follow-up admitted during background work, exact retry, late attribution and MCP scope')

        abandoned = start('BACKGROUND_COMMAND')
        abandoned_events, awaiting = collect(abandoned['id'], kind='antigravity_prompt_state')
        if awaiting.get('native_prompt') != 'ready':
            _, awaiting = collect(abandoned['id'], abandoned_events[-1]['seq'], kind='antigravity_prompt_state')
        assert awaiting['native_prompt'] == 'ready'
        dropped = dict(abandoned, id=uid(), prompt='DROP_TRANSPORT')
        api({'op': 'start', 'spec': dropped, 'after': abandoned['id']})
        assert collect(dropped['id'])[1]['status'] == 'interrupted'
        assert collect(abandoned['id'])[1]['status'] == 'interrupted'
        print('PASS shared native transport loss preserves both runs as uncertain')

        for action in ('steer', 'cancel'):
            active = start('WAIT')
            collect(active['id'], kind='reasoning_delta')
            if action == 'steer':
                cli(0, action, *remote, active['id'], 'new direction')
                events, result = collect(active['id'])
                assert result['status'] == 'completed'
                assert any(e['kind'] == 'user_message' and e['data'].get('steering') for e in events)
            else:
                cli(0, action, *remote, active['id'])
                assert collect(active['id'])[1]['status'] == 'cancelled'

        failure = start('DROP_TRANSPORT')
        assert collect(failure['id'])[1]['status'] == 'interrupted'
        next_run = start('new request', failure['thread_id'])
        events, result = collect(next_run['id'])
        assert result['status'] == 'completed'
        assert any(e['kind'] == 'recovery_notice' for e in events)
        print('PASS Antigravity exact retries, readiness, late scheduled work, answers, reconnect, native resume, reconstruction, steering, cancellation and transport recovery')

        reduced=api({'op':'resident_create','spec':{'id':uid(),'name':'Restricted','cwd':str(workspaces[1]),'backend':'antigravity','access':'deny-requests','model':'fixture-model','auto_activate':False}})
        rid=uid()
        api({'op':'resident_activate','id':reduced['id'],'activation_id':rid,'directions':'DENY_FIXTURE'})
        ev,done=collect(rid)
        assert done['status']=='completed' and any(e['kind']=='tool_approval_decision' and e['data']['action']=='cancel' for e in ev)
        print('PASS Antigravity reduced mode cancels native permission requests')
        resident = api({'op': 'resident_create', 'spec': {'id': uid(), 'name': 'Fixture resident',
                       'cwd': str(workspaces[1]), 'backend': 'antigravity', 'model': 'fixture-model', 'auto_activate': False}})
        client = uid()
        for body in ('SILENT', 'REPLY'):
            received = api({'op': 'mailbox_send', 'client_id': client, 'message': {
                'id': uid(), 'to': {'type': 'resident', 'id': resident['id']}, 'subject': 'Fixture mail', 'body': body}})
        inbox = lambda: api({'op': 'client_inbox', 'client_id': client}, local=True)['messages']
        for turn in range(2):
            activation_id = uid()
            activation = {'op': 'resident_activate_checked', 'id': resident['id'],
                          'activation_id': activation_id, 'directions': 'Fixture activation'}
            rejected({**activation, 'required_capabilities': ['live_steering']}, 'live_steering')
            rejected({'op': 'get', 'id': activation_id}, 'not found')
            activation = {**activation, 'required_capabilities': ['native_session_resume']}
            accepted = api(activation)
            assert api(activation)['record'] == accepted['record']
            rejected({**activation, 'required_capabilities': ['late_activity']}, 'different input')
            events, result = collect(accepted['record']['spec']['id'])
            assert result['status'] == 'completed'
            assert any(e['kind'] == 'assistant_message' and e['data']['private'] for e in events)
            deadline = time.monotonic() + 8
            while not (messages := inbox()) and time.monotonic() < deadline:
                time.sleep(.05)
            assert len(messages) == 1, [event['kind'] for event in events]
            delivered, = messages
            assert delivered['body'] == 'Delivered by tool' and delivered['in_reply_to'] == received['id']
            if turn == 0:
                resident_session = result['backend_thread']
                assert any(e['kind'] == 'resident_bridge_call' for e in events)
            else:
                assert result['backend_thread'] == resident_session
                assert not any(e['kind'] == 'resident_bridge_call' and e['data']['params']['name'] == 'boxen_send_message' for e in events)
        print('PASS resident MCP tools, selective explicit reply, attribution, private narration and no-send completion')

        source = api({'op': 'resident_activate_checked', 'id': resident['id'], 'activation_id': uid(),
                      'directions': 'SCHEDULE_FIXTURE', 'required_capabilities': ['scheduled_handoff']})
        source_id = source['record']['spec']['id']
        events, result = collect(source_id)
        assert result['status'] == 'completed'
        receipt, = [e['data'] for e in events if e['kind'] == 'schedule_handoff']
        assert receipt['source']['run_id'] == source_id
        deadline = time.monotonic() + 8
        while True:
            job = api({'op': 'schedule', 'args': {'action': 'get', 'id': receipt['schedule_id']}})
            if job['last']:
                break
            assert time.monotonic() < deadline, job
            time.sleep(.05)
        _, dispatched = collect(job['last']['run_id'])
        assert dispatched['status'] == 'completed'
        assert dispatched['record']['scheduled']['handoff'] == receipt['source']
        print('PASS resident timing handoff and original provenance through Antigravity ACP')

        source_id, child_id = uid(), uid()
        completion = {'machine_id': keys[1], 'request_id': child_id}
        result = json.loads(cli(0, 'start', *remote, str(workspaces[0]), 'fixture-model',
                          'HANDOFF_REQUEST '+child_id, '--backend', 'antigravity',
                          '--id', source_id, '--complete-on-handoff', json.dumps(completion)))
        assert result['record']['spec']['completion_handoff'] == completion
        assert collect(source_id)[1]['status'] == 'completed'
        child_events, child = collect(child_id)
        assert child['status'] == 'completed' and child['record']['delegated_from']['run_id'] == source_id
        assert any(e['kind'] == 'handoff_origin' and e['data'] == child['record']['delegated_from'] for e in child_events)
        print('PASS Antigravity CLI completion tied to the requested durable child acceptance')

    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)
        for log in logs:
            log.close()
