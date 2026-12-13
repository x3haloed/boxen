#!/usr/bin/env python3
"""Claude Code streams, lifecycle and session recovery through two paired daemons."""
import json
import os
import re
import pathlib
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid

from smoke_helpers import PipeLines, python_launcher

root = pathlib.Path(__file__).resolve().parent.parent
binary = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else root / 'target/release/boxen').resolve()
command = (['/bin/bash'] if binary.suffix == '.com' else []) + [str(binary)]
fixture = python_launcher('fake-claude.py')


def port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


with tempfile.TemporaryDirectory(prefix='boxen-claude-smoke-') as directory:
    scratch = pathlib.Path(directory)
    homes = [scratch / name for name in ('viewer', 'runtime')]
    workspace = scratch / 'workspace'
    workspace.mkdir()
    config = scratch / 'claude-config'
    project = config / 'projects' / re.sub(r'[^a-zA-Z0-9]', '-', str(workspace))
    project.mkdir(parents=True)
    addresses = [f'127.0.0.1:{port()}' for _ in homes]
    controls = [f'127.0.0.1:{port()}' for _ in homes]
    processes, tokens = [], []

    def cli(index, *args):
        return subprocess.check_output(
            command + ['--data-dir', str(homes[index]), *args], text=True, timeout=15,
        ).strip()

    keys = [cli(index, 'identity') for index in range(len(homes))]
    remote = [addresses[1], keys[1]]

    def boot(index):
        # The fixture works even on a host that has the real runtime installed.
        runtime = ['--claude', str(fixture)] if index else ['--claude', '']
        process = subprocess.Popen(
            command + ['--data-dir', str(homes[index]), 'serve', '--listen', addresses[index],
                       '--ui', controls[index], *runtime],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
            env=os.environ | {'CLAUDE_CONFIG_DIR': str(config)},
        )
        lines = PipeLines(process.stdout)
        for _ in range(3):
            line = lines.get()
        assert 'Local controls:' in line, line
        return process, line.strip().split('#')[1]

    def call(request, *, watch=False, local=False, actor=0):
        destination = 0 if local else 1
        request = urllib.request.Request(
            f'http://{controls[actor]}/api/' + ('watch' if watch else 'operation'),
            data=json.dumps({
                'peer': keys[destination], 'address': '' if destination == actor else addresses[destination],
                'request': request,
            }).encode(),
            headers={'Authorization': 'Bearer ' + tokens[actor], 'Content-Type': 'application/json'},
        )
        response = urllib.request.urlopen(request, timeout=15)
        return response if watch else json.load(response)

    def collect(ident, after=0, stop_at=None):
        events = []
        with call({'id': ident, 'after': after}, watch=True) as response:
            for line in response:
                batch = json.loads(line)
                assert 'error' not in batch, batch
                events.extend(batch['events'])
                if batch['done'] or any(event['kind'] == stop_at for event in events):
                    return events, batch['snapshot']
        raise AssertionError('The watcher closed before the expected event')

    def start(prompt, *, ident=None, thread=None, model='fixture-other'):
        args = ['start', *remote, str(workspace), model, prompt,
                '--backend', 'claude', '--id', ident or secrets.token_hex(32)]
        if thread:
            args += ['--thread', thread]
        return json.loads(cli(0, *args))['record']['spec']

    def held(source, action='get', **kwargs):
        return call({'op':'held_followup','id':source['id'],'action':action, **kwargs})['hold']

    def held_phase(source, phase):
        deadline = time.monotonic() + 12
        while True:
            current = held(source)
            if current['phase'] == phase:
                return current
            assert time.monotonic() < deadline, current
            time.sleep(.025)

    try:
        for index in range(len(homes)):
            cli(index, 'trust', keys[1-index], 'Paired fixture', '--address', addresses[1-index])
            p, token = boot(index)
            processes.append(p)
            tokens.append(token)
        for local in (True, False):
            info = call({'op': 'runtime_info'}, local=local)
            runtime = next(backend for backend in info['backends'] if backend['id'] == 'claude')
            assert runtime['configured'] == (not local)
            assert runtime['request_capabilities'] == ['native_session_resume', 'late_activity', 'queued_steering']
        expected_catalog = {'models': [{'model': 'fixture-default', 'label': 'Fixture Default'},
                                       {'model': 'fixture-other', 'label': 'Fixture Other'}]}
        assert call({'op': 'claude_models'}) == call({'op': 'claude_models'}) == expected_catalog
        assert (homes[1] / 'claude-model-catalog' / 'catalog-lookups').read_text() == 'catalog\n'
        assert call({'op': 'list'}) == []
        assert not json.loads(cli(0, 'log-status', *remote))['enabled']
        diagnostic_path = scratch / 'runtime.jsonl'
        cli(0, 'log-file', *remote, str(diagnostic_path), '--targets', 'runtime', '--level', 'trace')

        first = start('BACKGROUND')
        assert start('BACKGROUND', ident=first['id']) == first
        early, snapshot = collect(first['id'], stop_at='backend_prompt_ended')
        assert snapshot['status'] == 'running' and snapshot['native_prompt'] == 'ended', snapshot
        assert not call({'op': 'thread_result', 'id': first['id']})['done']
        late, snapshot = collect(first['id'], after=early[-1]['seq'])
        events = early + late
        assert snapshot['status'] == 'completed', events
        assert [event['seq'] for event in events] == list(range(1, snapshot['last_seq'] + 1))
        assert [event for event in events if event['kind'] == 'backend_prompt_started'][-1]['data']['source'] == 'native_activity'
        assert any(event['kind'] == 'reasoning_delta' for event in events)
        assert any(event['kind'] == 'tool_result' and event['data']['call_id'] == 'task:fixture-task' for event in events)
        assert call({'op': 'thread_result', 'id': first['id']})['response'] == 'Native prompt ended.\n\nNative wake completed.'
        initial_session = snapshot['backend_thread']

        second = dict(first, id=secrets.token_hex(32), prompt='follow-up', model='fixture-default')
        call({'op': 'start', 'spec': second, 'after': first['id']})
        resumed_context, snapshot = collect(second['id'])
        assert next(e for e in resumed_context if e['kind'] == 'managed_execution_presented')['data']['included'] is False
        assert snapshot['status'] == 'completed' and snapshot['backend_thread'] == initial_session
        assert call({'op': 'runtime_info', 'run_id': second['id']})['observed']['session']['model'] == 'fixture-default'

        (workspace / '.claude-fixture-session').unlink()
        rebuilt = start('RECONSTRUCT', thread=first['thread_id'])
        recovered, snapshot = collect(rebuilt['id'])
        assert snapshot['status'] == 'completed' and snapshot['backend_thread'] != initial_session
        assert any(event['kind'] == 'backend_session_rebuilt' for event in recovered)
        assert next(e for e in recovered if e['kind'] == 'managed_execution_presented')['data']['included'] is True

        ctx_run = start('CONTEXT_RECEIPT')
        context_rows, context_snapshot = collect(ctx_run['id'])
        assert context_snapshot['status'] == 'completed'
        receipt = [event['data'] for event in context_rows if event['kind'] == 'backend_compaction']
        assert receipt == [{'backend': 'claude', 'trigger': 'auto', 'pre_tokens': 162000}], receipt
        readings = [event['data']['input_tokens'] for event in context_rows if event['kind'] == 'backend_usage']
        assert readings == [162000, 41000], readings
        assert collect(ctx_run['id'])[0] == context_rows

        queued = start('QUEUE_STEER')
        collect(queued['id'], stop_at='backend_thread')
        update = secrets.token_hex(32)
        assert call({'op':'control', 'id':queued['id'], 'action':{
            'type':'steer', 'text':'Queued fixture', 'update_id':update}})['accepted']
        rows, snapshot = collect(queued['id'])
        assert snapshot['status'] == 'completed', rows
        first_end = next(e['seq'] for e in rows if e['kind'] == 'backend_prompt_ended')
        delivered = next(e for e in rows if e['kind'] == 'user_message' and e['data'].get('update_id') == update)
        assert delivered['seq'] > first_end and delivered['data']['text'] == 'Queued fixture'
        assert [e['data']['text'] for e in rows if e['kind'] == 'assistant_message'] == [
            'Initial turn finished.', 'Queued update: Queued fixture']

        pending = start('INTERRUPT')
        collect(pending['id'], stop_at='backend_thread')
        cli(0, 'cancel', *remote, pending['id'])
        _, snapshot = collect(pending['id'])
        assert snapshot['status'] == 'cancelled', snapshot

        background = start('STOP_TASK')
        collect(background['id'], stop_at='backend_prompt_ended')
        late_update = secrets.token_hex(32)
        assert call({'op':'control','id':background['id'],'action':{
            'type':'steer','text':'Late fixture','update_id':late_update}})['accepted']
        late_steer, _ = collect(background['id'], stop_at='control_error')
        assert any(e['kind'] == 'control_error' and e['data']['dispatch'] == 'not_sent'
                   and e['data']['update']['update_id'] == late_update for e in late_steer)
        cli(0, 'cancel', *remote, background['id'])
        stopped, snapshot = collect(background['id'])
        assert snapshot['status'] == 'cancelled', snapshot
        assert any(event['kind'] == 'tool_result' and event['data'].get('status') == 'stopped'
                   for event in stopped)

        source = start('HELD_FOLLOWUP_GATE')
        collect(source['id'], stop_at='backend_thread')
        first_input = {'id':secrets.token_hex(32),'text':'First fixture contribution'}
        try:
            group = held(source, 'append', expected_revision=0, contribution=first_input)
        except urllib.error.HTTPError as error:
            raise AssertionError(error.read().decode()) from error
        assert held(source, 'append', expected_revision=0, contribution=first_input) == group
        second_input = {'id':secrets.token_hex(32),'text':'Second fixture contribution'}
        next_group = call({'op':'held_followup','id':source['id'],'action':'append',
            'expected_revision':group['revision'],'contribution':second_input}, actor=1)['hold']
        assert next_group['run_id'] == group['run_id']
        assert [entry['machine'] for entry in next_group['contributions']] == keys
        try:
            held(source, 'edit', expected_revision=next_group['revision']-1,
                 contribution=first_input|{'text':'Stale edit'})
        except urllib.error.HTTPError as error:
            assert error.code == 422 and 'revision' in error.read().decode()
        else:
            raise AssertionError('A stale hold edit was accepted')
        (workspace / 'release-held-followup').touch()
        follow_up = held_phase(source, 'started')
        _, snapshot = collect(follow_up['run_id'])
        assert snapshot['record']['after'] == source['id'] and snapshot['status'] == 'completed'
        assert all(value in snapshot['record']['spec']['prompt'] for value in
                   (first_input['text'], second_input['text']))

        cancelled_source = start('INTERRUPT')
        collect(cancelled_source['id'], stop_at='backend_thread')
        held(cancelled_source, 'append', expected_revision=0,
             contribution={'id':secrets.token_hex(32),'text':'Returned on cancellation'})
        cli(0, 'cancel', *remote, cancelled_source['id'])
        assert held_phase(cancelled_source, 'returned')['reason'] == 'predecessor_cancelled'

        broken = start('BROKEN')
        events, snapshot = collect(broken['id'])
        assert snapshot['status'] == 'interrupted'
        assert not any(event['kind'] == 'tool_result' for event in events)
        cli(0, 'log-off', *remote)
        retained = diagnostic_path.read_text()
        diagnostics = [json.loads(line) for line in retained.splitlines()]
        first_runtime = [r for r in diagnostics if r['context'].get('run_id') == first['id']]
        assert {'claude.session_ready', 'claude.task_activity', 'claude.prompt_ended'} <= {
            record['event'] for record in first_runtime
        }
        assert 'Bearer ' not in retained and 'Native wake completed.' not in retained
        restarted_source = start('INTERRUPT')
        collect(restarted_source['id'], stop_at='backend_thread')
        held(restarted_source, 'append', expected_revision=0,
             contribution={'id':secrets.token_hex(32),'text':'Retained through restart'})
        processes[1].kill()
        processes[1].wait(timeout=5)
        processes[1], tokens[1] = boot(1)
        assert held_phase(restarted_source, 'returned')['reason'] == 'predecessor_interrupted'
        native = str(uuid.uuid4())
        ident = secrets.token_hex(32)
        source = project / (native + '.jsonl')
        def entry(record_id, parent, role, content, **fields):
            return {'uuid': record_id, 'parentUuid': parent, 'sessionId': native, 'cwd': str(workspace),
                    'type': role, 'message': {'role': role, 'content': content}, **fields}

        old_native = str(uuid.uuid4())
        old_source = project / (old_native + '.jsonl')
        previous = [
            entry('user', None, 'user', 'Original user request'),
            {**entry('rewound', 'user', 'assistant', 'Abandoned reply'),
             'cwd': str(workspace / 'subdirectory')},
            entry('earlier', 'user', 'assistant', 'Original answer'),
            entry('preserved', 'earlier', 'user', 'Compaction prompt'),
        ]
        rows = [
            {'type': 'custom-title', 'sessionId': native, 'customTitle': 'Imported fixture'},
            {'type': 'derived-from', 'sessionId': native, 'sessions': [
                {'type': 'claude_code_session', 'id': old_native, 'via': 'launch', 'started': native},
            ]},
            entry('boundary', None, 'system', '', subtype='compact_boundary',
                  logicalParentUuid='preserved'),
            entry('summary', 'boundary', 'user', 'Compaction summary', isCompactSummary=True),
            entry('preserved', 'summary', 'user', 'Compaction prompt'),
            entry('tool', 'preserved', 'assistant', [{'type': 'tool_use', 'input': {'secret': 'Tool payload'}}]),
            entry('result', 'tool', 'user', [{'type': 'tool_result', 'content': 'Tool result'}]),
            entry('answer', 'result', 'assistant', 'Answer after compaction'),
            entry('hidden', 'answer', 'assistant', 'Sidechain response', isSidechain=True),
        ]
        source.write_text(''.join(json.dumps(row) + '\n' for row in rows))
        args = ('import-claude', *remote, native, str(workspace), '--id', ident)
        try:
            call({'op': 'thread_import', 'spec': {
                'id': ident, 'backend': 'claude', 'backend_thread_id': native, 'cwd': str(workspace)}})
        except urllib.error.HTTPError as error:
            assert error.code == 422 and 'before a compaction boundary' in error.read().decode()
        else:
            raise AssertionError('A compacted session without its prefix was accepted')
        old_source.write_text(''.join(json.dumps({**row, 'sessionId': old_native}) + '\n'
                                      for row in previous))
        imported = json.loads(cli(0, *args))
        assert imported['backend_thread'] == native and imported['status'] == 'completed'
        assert imported['record']['spec']['backend'] == 'claude'
        summary = call({'op': 'list', 'summary_page': {'after': None}})
        assert [item['title'] for item in summary['summaries']
                if item['record']['spec']['id'] == ident] == ['Imported fixture']
        history, _ = collect(ident)
        assert [(event['kind'], event['data']['text']) for event in history if 'text' in event['data']] == [
            ('user_message', 'Original user request'), ('assistant_message', 'Original answer'),
            ('user_message', 'Compaction prompt'), ('assistant_message', 'Answer after compaction'),
        ]
        assert call({'op': 'thread_result', 'id': ident})['response'] is None
        assert not any(event['kind'] == 'backend_prompt_started' for event in history)
        assert json.loads(cli(0, *args)) == imported
        try:
            call({'op': 'thread_import', 'spec': {
                'id': secrets.token_hex(32), 'backend': 'claude',
                'backend_thread_id': native.upper(), 'cwd': str(workspace)}})
        except urllib.error.HTTPError as error:
            assert error.code == 422 and 'already registered' in error.read().decode()
        else:
            raise AssertionError('A duplicate Claude Code session was accepted')
        (workspace / '.claude-fixture-session').write_text(native)
        follow = start('Continue from import', thread=ident)
        replay, finished = collect(follow['id'])
        assert finished['backend_thread'] == native and finished['status'] == 'completed'
        assert not any(event['kind'] == 'backend_session_rebuilt' for event in replay)
        processes[1].kill()
        processes[1].wait(timeout=5)
        processes[1], tokens[1] = boot(1)
        source.unlink()
        old_source.unlink()
        assert json.loads(cli(0, *args)) == imported and collect(ident)[0] == history
        (workspace / '.claude-fixture-session').unlink()
        failed = start('Missing imported session', thread=ident)
        replay, finished = collect(failed['id'])
        assert finished['status'] == 'failed' and finished['backend_thread'] is None
        assert not any(event['kind'] in ('backend_session_rebuilt', 'backend_prompt_started') for event in replay)

        retry_session = str(uuid.uuid4())
        retry_thread = secrets.token_hex(32)
        (project / (retry_session + '.jsonl')).write_text(json.dumps(
            entry('retry-original', None, 'user', 'Imported arrival history') | {'sessionId':retry_session}) + '\n')
        call({'op':'thread_import','spec':{'id':retry_thread,'backend':'claude',
            'backend_thread_id':retry_session,'cwd':str(workspace)}})
        (workspace / '.claude-fixture-session').write_text(retry_session)
        no_model = start('ARRIVAL_FAIL_BEFORE_MODEL', thread=retry_thread)
        rows, failed_arrival = collect(no_model['id'])
        assert failed_arrival['status'] == 'interrupted'
        assert any(event['kind'] == 'managed_arrival_offered' for event in rows)
        assert not any(event['kind'] == 'managed_model_activity' for event in rows)
        retry_arrival = start('ARRIVAL_RETRY', thread=retry_thread)
        rows, delivered_arrival = collect(retry_arrival['id'])
        assert delivered_arrival['status'] == 'completed'
        assert any(event['kind'] == 'managed_arrival_offered' for event in rows)
        later = start('ARRIVAL_ALREADY_SEEN', thread=retry_thread)
        rows, settled = collect(later['id'])
        assert settled['status'] == 'completed'
        assert not any(event['kind'] == 'managed_arrival_offered' for event in rows)

        (workspace / '.claude-fixture-session').write_text(native)
        (homes[1] / 'person-name').write_text('Fixture Person\n')
        promotion = {'op':'resident_promote','spec':{'thread_id':ident,'name':'Promoted fixture',
            'identity':'Synthetic resident identity.','auto_activate':False}}
        resident = call(promotion)
        assert resident['id'] == ident and resident['promotion']['backend_thread_id'] == native
        assert call(promotion) == resident
        try:
            call({'op':'start','spec':dict(follow, id=secrets.token_hex(32), prompt='Direct continuation')})
        except urllib.error.HTTPError as error:
            assert error.code == 422
        else:
            raise AssertionError('Promoted Claude thread accepted an anonymous continuation')
        call({'op':'mailbox_send','client_id':secrets.token_hex(32),'message':{
            'id':secrets.token_hex(32),'to':{'type':'resident','id':ident},
            'subject':'A person wrote','body':'The previous thread message counts.'}})
        activation = call({'op':'resident_activate','id':ident,'activation_id':secrets.token_hex(32),
            'directions':'PROMOTION_FIXTURE MAIL_TIMING_FIXTURE'})
        promoted_rows, promoted = collect(activation['record']['spec']['id'])
        assert promoted['status'] == 'completed' and promoted['backend_thread'] == native, promoted_rows
        assert not any(event['kind'] == 'backend_session_rebuilt' for event in promoted_rows)
        assert any(event['kind'] == 'assistant_message' and event['data']['private']
            and event['data']['text'] == 'Private promoted reply.' for event in promoted_rows)

        correspondent_workspace = workspace / 'correspondent'
        correspondent_workspace.mkdir()
        correspondent = call({'op':'resident_create','spec':{
            'id':secrets.token_hex(32),'name':'Aster fixture','backend':'claude',
            'cwd':str(correspondent_workspace),'model':'fixture-default','auto_activate':False}})
        outbound = call({'op':'resident_activate','id':correspondent['id'],
            'activation_id':secrets.token_hex(32),'directions':'CORRESPONDENCE_SEND:' + ident})
        _, completed_outbound = collect(outbound['record']['spec']['id'])
        assert completed_outbound['status'] == 'completed'
        call({'op':'resident_update','id':correspondent['id'],'patch':{'expected_revision':correspondent['revision'],'access':'dont-ask'}})
        restricted = call({'op':'resident_activate','id':correspondent['id'],'activation_id':secrets.token_hex(32),'directions':'RESTRICTED_CLAUDE'})
        assert collect(restricted['record']['spec']['id'])[1]['status']=='completed'
        print('PASS Claude reduced access on resume without bypass flags')
        call({'op':'mailbox_send','client_id':secrets.token_hex(32),'message':{
            'id':secrets.token_hex(32),'to':{'type':'resident','id':correspondent['id']},
            'subject':'A private message','body':'Other resident only.'}})
        projection = call({'op':'resident_activate','id':ident,'activation_id':secrets.token_hex(32),
            'directions':'PROMOTION_FIXTURE PROJECTION_FIXTURE:' + correspondent['id']})
        rows, projected = collect(projection['record']['spec']['id'])
        assert projected['status'] == 'completed', rows
        assert any(event['kind'] == 'resident_bridge_result' and event['data']['tool'] == 'boxen_conversation'
                   for event in rows)

        print('PASS arrival retry, promoted resident timing and attributed, scoped correspondence history')
        print('PASS Claude Code import, active-branch text, duplicate rejection, warm resume, restart replay and missing-session refusal')
        print('PASS held Claude follow-up, independent contributors, revision checks, cancellation and restart')
        broken_replay, snapshot = collect(broken['id'])
        assert events == broken_replay and snapshot['status'] == 'interrupted'
        print('PASS Claude model discovery, exact-ID submission, late background wake, native model change and resume, explicit reconstruction, cancellation and interrupted replay')
    finally:
        for process in processes:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
