#!/usr/bin/env python3
"""Deterministic Claude CLI stream fixture. No provider credentials or inference."""
import json
from itertools import count
import os
import re
from pathlib import Path
import sys
import time
import uuid
import urllib.request


def emit(kind, **fields):
    print(json.dumps({'type': kind, **fields}), flush=True)


def reply(request, **fields):
    emit('control_response', response={
        'subtype': 'success', 'request_id': request['request_id'], 'response': fields,
    })


def argument(flag, default=None):
    return sys.argv[sys.argv.index(flag) + 1] if flag in sys.argv else default


def system(subtype, **fields):
    emit('system', subtype=subtype, session_id=session, **fields)


def part(kind, **fields):
    emit('stream_event', event={'type': kind, **fields})


def result(text, terminal='completed'):
    emit('result', subtype='success', session_id=session, terminal_reason=terminal, result=text)


def answer(text):
    part('message_start')
    part('content_block_start', index=0, content_block={'type': 'text', 'text': ''})
    part('content_block_delta', index=0, delta={'type': 'text_delta', 'text': text})
    part('content_block_stop', index=0)
    part('message_stop')


assert argument('--input-format') == 'stream-json'
assert argument('--output-format') == 'stream-json'
assert '--include-partial-messages' in sys.argv and '--replay-user-messages' in sys.argv
stored = Path('.claude-fixture-session')
resume = argument('--resume')
session = resume or str(uuid.uuid4())
model = argument('--model', 'fixture-default')
catalog = '--no-session-persistence' in sys.argv
waiting_on_task = False
native_move_fixture = os.environ.get('BOXEN_CLAUDE_MOVE_FIXTURE') == '1'
if native_move_fixture and resume:
    key = re.sub(r'[^a-zA-Z0-9]', '-', str(Path.cwd()))
    project = Path(os.environ['CLAUDE_CONFIG_DIR']) / 'projects' / key
    main = project / (resume + '.jsonl')
    if main.exists() and json.loads(main.read_text().splitlines()[0])['cwd'] != str(Path.cwd()):
        entries = [json.loads(line) for line in main.read_text().splitlines()]
        assert entries[0]['cwd'] != str(Path.cwd()), 'destination must have a different cwd'
        lineage = entries[0]['sessions'][0]['id']
        assert (project / (lineage + '.jsonl')).is_file()
        assert (project / resume / 'subagents' / 'agent-fixture.jsonl').read_text() == 'Synthetic sidecar.\n'
    elif not main.exists():
        emit('result', subtype='error_during_execution',
             errors=['No conversation found with session ID: ' + resume])
        sys.exit(0)
if resume and not native_move_fixture and (not stored.exists() or stored.read_text() != resume):
    emit('result', subtype='error_during_execution',
         errors=['No conversation found with session ID: ' + resume])
    sys.exit(0)

for line in sys.stdin:
    item = json.loads(line)
    if item['type'] == 'control_request':
        verb = item['request']['subtype']
        if verb == 'initialize':
            if catalog:
                assert '--strict-mcp-config' in sys.argv and argument('--tools') == ''
                with Path('catalog-lookups').open('a') as ledger:
                    ledger.write('catalog\n')
            reply(item, models=[
                {'value': 'default', 'displayName': 'Default (recommended)'},
                {'value': 'fixture-default', 'displayName': 'Fixture Default'},
                {'value': 'fixture-other', 'displayName': 'Fixture Other'},
            ])
        elif verb == 'mcp_set_servers':
            assert not catalog
            info = item['request']['servers']['boxen']
            assert info['type'] == 'http' and info['headers']['Authorization'].startswith('Bearer ')
            reply(item, added=['boxen'], removed=[], errors={})
        elif verb == 'interrupt':
            reply(item, still_queued=[])
            if not waiting_on_task:
                result('', 'aborted_streaming')
                break
        elif verb == 'stop_task':
            assert waiting_on_task and item['request']['task_id'] == 'fixture-task'
            system('task_notification', task_id='fixture-task', status='stopped')
            reply(item)
            break
        continue

    assert item['type'] == 'user' and not catalog
    if 'uuid' in item:
        answer('Initial turn finished.')
        result('Initial turn finished.')
        system('init', model=model)
        emit('user', uuid=item['uuid'], parent_tool_use_id=None, message=item['message'])
        answer('Queued update: ' + item['message']['content'][-1]['text'])
        result('Queued turn finished.')
        continue
    context, prompt = (block['text'] for block in item['message']['content'])
    assert context.endswith('\n\n--- Activation from Boxen ---\n' if prompt.startswith('Message activation') else '\n\n--- Message from the request author ---\n')
    stored.write_text(session)
    system('init', model=model)
    if prompt == 'HELD_FOLLOWUP_GATE':
        deadline = time.monotonic() + 15
        while not Path('release-held-followup').exists():
            assert time.monotonic() < deadline, 'fixture gate was not released'
            time.sleep(.025)
    if prompt == 'CONTEXT_RECEIPT':
        part('message_start', message={'usage': {'input_tokens': 162000}})
        system('compact_boundary', compact_metadata={'trigger': 'auto', 'pre_tokens': 162000})
        emit('stream_event', parent_tool_use_id='ignored', event={'type':'message_start', 'message':{'usage': {'input_tokens': 300000}}})
        part('message_start', message={'usage': {
            'input_tokens': 31000, 'cache_creation_input_tokens': 3000, 'cache_read_input_tokens': 7000,
        }})
    if prompt in ('ARRIVAL_FAIL_BEFORE_MODEL', 'ARRIVAL_RETRY', 'ARRIVAL_ALREADY_SEEN'):
        assert ('Welcome to Boxen.' in context) == (prompt != 'ARRIVAL_ALREADY_SEEN')
        if prompt == 'ARRIVAL_FAIL_BEFORE_MODEL':
            sys.exit(3)
    if prompt in ('INTERRUPT', 'QUEUE_STEER'):
        continue
    if prompt == 'BROKEN':
        part('message_start')
        part('content_block_start', index=0, content_block={'type': 'tool_use', 'id': 'unknown-effect', 'name': 'Bash'})
        emit('assistant', message={'content': [{
            'type': 'tool_use', 'id': 'unknown-effect', 'name': 'Bash', 'input': {},
        }]})
        sys.exit(3)
    if prompt in ('BACKGROUND', 'STOP_TASK'):
        part('message_start')
        part('content_block_start', index=0, content_block={'type': 'thinking', 'thinking': 'Fixture reasoning'})
        part('content_block_stop', index=0)
        part('content_block_start', index=1, content_block={'type': 'tool_use', 'id': 'fixture-call', 'name': 'Bash'})
        part('content_block_delta', index=1, delta={'type': 'input_json_delta', 'partial_json': '{"run_in_background":true}'})
        emit('assistant', message={'content': [{
            'type': 'tool_use', 'id': 'fixture-call', 'name': 'Bash',
            'input': {'run_in_background': True},
        }]})
        part('content_block_stop', index=1)
        part('message_stop')
        system('task_started', task_id='fixture-task', task_type='local_bash', tool_use_id='fixture-call')
        emit('user', message={'content': [{
            'type': 'tool_result', 'tool_use_id': 'fixture-call', 'content': 'Background dispatch',
        }]})
        answer('Native prompt ended.')
        result('Native prompt ended.')
        if prompt == 'STOP_TASK':
            waiting_on_task = True
            continue
        time.sleep(.3)
        system('task_notification', task_id='fixture-task', status='completed', summary='Command completed.')
        assert sys.stdin.readline() == '', 'Boxen keeps the input open until background work settles'
        system('init', model=model)
        answer('Native wake completed.')
        result('Native wake completed.')
        break
    if prompt == 'CHECK_MOVED_CONVERSATION':
        request = urllib.request.Request(info['url'], headers=info['headers'], data=json.dumps({
            'jsonrpc':'2.0', 'id':'after-move', 'method':'tools/call', 'params':{
                'name':'boxen_conversation','arguments':{'query':'before the move'}}}).encode())
        with urllib.request.urlopen(request, timeout=5) as response:
            result_body = json.load(response)['result']
        page = json.loads(result_body['content'][0]['text'])
        assert page['messages'][0]['text'] == 'before the move.'
        answer('Transferred original read.')
        result('Transferred original read.')
        continue
    if 'RESTRICTED_CLAUDE' in prompt or prompt == 'KNOWLEDGE_FIXTURE' or 'PROMOTION_FIXTURE' in prompt or 'CORRESPONDENCE_SEND:' in prompt:
        def call(method, params=None):
            request = urllib.request.Request(info['url'], headers=info['headers'], data=json.dumps({
                'jsonrpc': '2.0', 'id': method, 'method': method, 'params': params or {},
            }).encode())
            with urllib.request.urlopen(request, timeout=5) as response:
                return json.load(response)['result']
        calls = count(1)

        def resident_tool(name, args):
            # The bridge derives a durable call ID from the JSON-RPC ID.
            request = urllib.request.Request(info['url'], headers=info['headers'], data=json.dumps({
                'jsonrpc':'2.0', 'id':f'mail-{next(calls)}', 'method':'tools/call',
                'params':{'name':name,'arguments':args},
            }).encode())
            with urllib.request.urlopen(request, timeout=5) as response:
                ret = json.load(response)['result']
            return not ret['isError'], json.loads(ret['content'][0]['text'])

        if 'RESTRICTED_CLAUDE' in prompt:
            assert argument('--permission-mode','') == 'dontAsk'
            assert '--allow-dangerously-skip-permissions' not in sys.argv
            assert {t['name'] for t in call('tools/list')['tools']} == {'boxen_continuity','boxen_mailbox'}
            assert not resident_tool('boxen_work',{'action':'list'})[0]
            answer('Reduced access.')
            result('Reduced access.')
            continue
        if 'CORRESPONDENCE_SEND:' in prompt:
            directions = json.loads(prompt.rsplit('\n', 1)[1])['directions']
            to = directions.split(':', 1)[1]
            success, _ = resident_tool('boxen_send_message', {
                'to':{'type':'resident','id':to},'subject':'A resident writes',
                'body':'Aster wrote these words.'})
            assert success
            answer('Aster private narration.')
            result('Aster private narration.')
            continue
        names = {tool['name'] for tool in call('tools/list')['tools']}
        if 'PROMOTION_FIXTURE' in prompt:
            assert 'Synthetic resident identity.' in context
            assert re.search(r'It is \w+, \d{1,2}:\d{2} [AP]M\.', context)
            if 'MAIL_TIMING_FIXTURE' in prompt:
                assert 'The previous message from Fixture Person ' in context
            assert {'boxen_mailbox','boxen_send_message','boxen_conversation'} <= names
            assert not call('tools/call', {'name':'boxen_mailbox','arguments':{}})['isError']
            if 'PROJECTION_FIXTURE:' in prompt:
                directions = json.loads(prompt.rsplit('\n', 1)[1])['directions']
                to = directions.rsplit(':', 1)[1]
                success, _ = resident_tool('boxen_send_message', {
                    'to':{'type':'resident','id':to},'subject':'A resident replies',
                    'body':'Explicit words from the promoted resident.'})
                assert success
                assertions = [
                    ('The previous thread message counts.', 'mail_received', 'Fixture Person'),
                    ('Aster wrote these words.', 'mail_received', 'Aster fixture'),
                    ('Explicit words from the promoted resident.', 'mail_sent', 'Promoted fixture'),
                    ('Private promoted reply.', 'private_narration', 'Promoted fixture'),
                ]
                for text, kind, name in assertions:
                    success, found = resident_tool('boxen_conversation', {'query':text,'limit':1})
                    assert success and found['messages'][0]['kind'] == kind, found
                    assert found['messages'][0]['author']['name'] == name, found
                    assert found['messages'][0]['text'] == text, found
                    if kind == 'mail_received' and found['next_cursor']:
                        success, following = resident_tool('boxen_conversation', {'cursor':found['next_cursor']})
                        assert success and all(row.get('message_id') != found['messages'][0]['message_id']
                                               for row in following['messages'])
                success, missing = resident_tool('boxen_conversation', {'query':'Other resident only.'})
                assert success and not missing['messages']
                success, _ = resident_tool('boxen_conversation', {'resident_id':to})
                assert not success
            answer('Private promoted reply.')
            result('Private promoted reply.')
            continue
        assert 'boxen_knowledge' in names
        response = call('tools/call', {'name': 'boxen_knowledge', 'arguments': {
            'action': 'read', 'kb': 'project', 'claim_id': 'limit',
        }})
        answer_text = json.loads(response['content'][0]['text'])['body']
        answer(answer_text)
        result(answer_text)
        continue
    if prompt == 'RECONSTRUCT':
        assert 'Hidden state and omitted payloads remain unavailable' in context
        assert 'Native wake completed.' in context
    answer('Fixture response.')
    result('Fixture response.')
