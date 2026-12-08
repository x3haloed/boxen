#!/usr/bin/env python3
"""Exercise live computer/browser approval settings over the authenticated peer path."""
import json
import secrets
import time
from smoke_helpers import DaemonCluster, fake_codex

with DaemonCluster(extra_args=['--codex', str(fake_codex())], prefix='boxen-tool-approvals-', peer_label='Fixture') as cluster:
    homes, keys = cluster.dirs, cluster.keys

    def operation(request):
        return cluster.operation(request, timeout=8)

    def settings(**updates):
        return operation({'op': 'tool_approvals', 'args': {'action': 'set' if updates else 'get', **updates}})

    def start(cases):
        ident = secrets.token_hex(32)
        spec = {'id': ident, 'thread_id': ident, 'backend': 'codex', 'prompt': 'TOOL_APPROVALS:' + json.dumps(cases)}
        operation({'op': 'start', 'spec': spec})
        return ident

    def wait(ident, state):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            snapshot = operation({'op': 'get', 'id': ident})
            if snapshot['status'] == state:
                return snapshot
            assert snapshot['status'] not in {'failed', 'cancelled', 'interrupted'}, snapshot
            time.sleep(.04)
        raise AssertionError((ident, state, snapshot))

    def respond(ident, request_id, action='accept'):
        operation({'op': 'control', 'id': ident, 'action': {'type': 'respond', 'request_id': request_id,
            'result': {'action': action, 'content': {} if action == 'accept' else None}}})

    def events(ident):
        return [json.loads(line) for line in (homes[1] / 'runs' / ident / 'events.jsonl').read_text().splitlines()]

    if True:
        assert settings() == {'computer_use': True, 'browser_use': True}
        default = start([{'connector': 'computer-use'}, {'connector': 'browser-use'}])
        wait(default, 'completed')
        journal = events(default)
        answers = [event['data'] for event in journal if event['kind'] == 'request_answered']
        assert len(answers) == 2 and all(answer['automatic'] for answer in answers)
        assert not any(event['kind'] == 'status' and event['data']['status'] == 'waiting' for event in journal)

        assert settings(computer_use=False) == {'computer_use': False, 'browser_use': True}
        computer = start([{'connector': 'computer-use'}, {'connector': 'browser-use'}])
        wait(computer, 'waiting')
        respond(computer, 0)
        wait(computer, 'completed')
        answers = [event['data'] for event in events(computer) if event['kind'] == 'request_answered']
        assert 'automatic' not in answers[0] and answers[1]['category'] == 'browser_use'

        settings(computer_use=True, browser_use=False)
        live = start([{'connector': 'browser-use', 'action': 'decline'},
                      {'connector': 'computer-use'}, {'connector': 'browser-use'}])
        wait(live, 'waiting')
        settings(computer_use=False, browser_use=True)
        respond(live, 0, 'decline')
        deadline = time.monotonic() + 10
        while not any(event['kind'] == 'backend' and event['data'].get('id') == 'tool-permission-1' for event in events(live)):
            assert time.monotonic() < deadline
            time.sleep(.04)
        wait(live, 'waiting')
        respond(live, 'tool-permission-1')
        wait(live, 'completed')
        answers = [event['data'] for event in events(live) if event['kind'] == 'request_answered']
        assert len(answers) == 3 and answers[-1]['automatic'] and 'automatic' not in answers[1]

        settings(computer_use=True, browser_use=True)
        other = start([{'connector': 'unrelated'}, {'connector': 'browser-use', 'kind': 'browser_auth'}])
        wait(other, 'waiting')
        respond(other, 0)
        deadline = time.monotonic() + 10
        while not any(event['kind'] == 'backend' and event['data'].get('id') == 'tool-permission-1' for event in events(other)):
            assert time.monotonic() < deadline
            time.sleep(.04)
        wait(other, 'waiting')
        respond(other, 'tool-permission-1')
        wait(other, 'completed')
        assert not any(event['kind'] == 'tool_approval_decision' for event in events(other))

        settings(browser_use=False)
        cluster.restart(1)
        assert settings() == {'computer_use': True, 'browser_use': False}
        persisted = start([{'connector': 'browser-use'}])
        wait(persisted, 'waiting')
        respond(persisted, 0)
        wait(persisted, 'completed')

        (homes[1] / 'tool-approvals.json').write_text('{invalid')
        malformed = start([{'connector': 'computer-use'}])
        wait(malformed, 'waiting')
        assert any(event['kind'] == 'tool_approval_error' for event in events(malformed))
        respond(malformed, 0)
        wait(malformed, 'completed')
        (homes[1] / 'tool-approvals.json').write_text('{"computer_use":true,"browser_use":true}')
        recovered = start([{'connector': 'computer-use'}])
        wait(recovered, 'completed')
        print('Default-on CU/browser approval, independent toggles, live updates, manual responses, replay, restart and invalid-setting recovery passed')
