#!/usr/bin/env python3
"""Import via paired daemons without inference; native fixture history and same-ID resume."""
import concurrent.futures
import json
import os
import pathlib
import re
import secrets
import sys
import time
from smoke_helpers import DaemonCluster, fake_codex

ROOT = pathlib.Path(__file__).resolve().parent.parent
NATIVE = '019a0000-0000-7000-8000-000000000001'
fixture = fake_codex()

with DaemonCluster(extra_args=['--codex', str(fixture)], prefix='boxen-thread-import-', start_all=False) as cluster:
    base = cluster.root
    workspace = base / 'native workspace'
    workspace.mkdir()
    cluster.default_env = {**os.environ, 'BOXEN_IMPORT_FIXTURE': str(workspace)}
    homes, peers, keys = cluster.dirs, cluster.peers, cluster.keys
    cli, start, stop = cluster.cli, cluster.start, cluster.stop

    def operation(i, request, target=1):
        return cluster.operation(request, i=i, target=target)

    def rejected(call):
        return cluster.rejected(call, codes=(422, 502))

    def import_request(ident, native=NATIVE):
        return {'op': 'thread_import', 'spec': {'id': ident, 'backend_thread_id': native}}

    def log():
        return [json.loads(line) for path in workspace.glob('requests-*.jsonl') for line in path.read_text().splitlines()]

    start(0)
    start(1)
    if os.environ.get('BOXEN_PROMOTION_PROBE') == '1':
        ident = secrets.token_hex(32)
        imported = operation(0, import_request(ident))
        assert imported['status'] == 'completed' and imported['backend_thread'] == NATIVE
        (workspace / 'fixture-large-resume').touch()
        sys.path.insert(0, str(ROOT / 'tests'))
        from promotion_checks import check_promotion
        check_promotion(globals())
        sys.exit(0)

    diagnostics = base / 'import-diagnostics.jsonl'
    cli(0, 'log-file', f'127.0.0.1:{peers[1]}', keys[1], str(diagnostics), '--level', 'debug', '--targets', 'workload,runtime', '--events', 'thread_import')
    for fault in ['mismatch-id', 'in-progress', 'partial-items', 'repeat-cursor', 'large-item', 'changing-source']:
        marker = workspace / ('fixture-' + fault)
        marker.touch()
        rejected(lambda: operation(0, import_request(secrets.token_hex(32))))
        marker.unlink(missing_ok=True)
        (workspace / 'fixture-mismatch-id').unlink(missing_ok=True)
        assert operation(0, {'op': 'list'}) == [], 'failed capture published a partial import'
    print('PASS malformed, partial, active, oversized and changing native history is rejected without publishing a partial import')

    ident = secrets.token_hex(32)
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        accepted = list(pool.map(lambda _: operation(0, import_request(ident)), range(2)))
    imported = accepted[0]
    assert accepted[1] == imported
    assert imported['status'] == 'completed' and imported['backend_thread'] == NATIVE
    assert imported['record']['spec']['thread_id'] == ident and imported['record']['spec']['prompt'] == ''
    assert imported['record']['owner'] == keys[0]
    assert 'resident' not in imported['record'] and 'mailbox' not in imported['record']
    assert imported['record']['imported']['metadata']['name'] == 'Imported fixture'
    assert 'turns' not in imported['record']['imported']['metadata']
    assert all(r.get('method') in ('initialize', 'initialized', 'thread/read', 'thread/turns/list') for r in log())
    assert imported['record']['imported']['turn_count'] == 2
    assert len(operation(0, {'op': 'list'})) == 1
    assert operation(0, {'op': 'resident_list'}) == []
    before = len(log())
    assert operation(0, import_request(ident)) == imported
    assert json.loads(cli(0, 'import-codex', f'127.0.0.1:{peers[1]}', keys[1], NATIVE, '--id', ident).stdout) == imported
    assert len(log()) == before, 'idempotent retry reread the native source'
    rejected(lambda: operation(0, import_request(ident, '019a0000-0000-7000-8000-000000000002')))
    rejected(lambda: operation(0, import_request(secrets.token_hex(32))))
    assert operation(1, {'op': 'get', 'id': ident}) == imported
    assert operation(1, import_request(ident)) == imported
    missing = secrets.token_hex(32)
    rejected(lambda: operation(0, import_request(missing, '019a0000-0000-7000-8000-000000000099')))
    assert len(operation(0, {'op': 'list'})) == 1
    cli(0, 'log-off', f'127.0.0.1:{peers[1]}', keys[1])
    records = [json.loads(line) for line in diagnostics.read_text().splitlines()]
    assert any(r['event'] == 'thread_import.accepted' for r in records)
    assert any(r['event'] == 'thread_import.history_page' for r in records)
    assert all('payload' not in r for r in records)
    assert 'Original source question' not in diagnostics.read_text()
    print('PASS read-only snapshot import, ownership, retry/conflict and missing-source isolation')

    events = [json.loads(line) for line in cli(0, 'watch', f'127.0.0.1:{peers[1]}', keys[1], ident, '--once').stdout.splitlines()]
    assert [e['data']['turn']['id'] for e in events if e['kind'] == 'codex_import_turn'] == ['old-turn-1', 'old-turn-2']
    assert any(e['kind'] == 'backend' and e['data']['params']['item'].get('text') == 'Native historical answer 🐈' for e in events)
    assert all(e['data']['historical'] for e in events if e['kind'] == 'backend')
    assert [e['seq'] for e in events] == list(range(1, len(events) + 1))
    stop(1)
    start(1)
    (workspace / 'fixture-mismatch-id').touch()
    assert operation(0, import_request(ident)) == imported
    replay = [json.loads(line) for line in cli(0, 'watch', f'127.0.0.1:{peers[1]}', keys[1], ident, '--once').stdout.splitlines()]
    assert replay == events
    (workspace / 'fixture-mismatch-id').unlink()
    # Unpublished staging cannot become a discoverable or executed workload.
    stale = homes[1] / 'import-staging' / 'unpublished'
    stale.mkdir(parents=True)
    (stale / 'record.json').write_text('{}')
    stop(1)
    start(1)
    assert len(operation(0, {'op': 'list'})) == 1
    print('PASS complete paginated native snapshot, historical provenance, replay and daemon restart')

    # Full hydration exceeds the transport frame bound. Both ordinary imported
    # follow-ups and promoted activations need metadata-only native resume.
    (workspace / 'fixture-large-resume').touch()

    follow = operation(0, {'op': 'start', 'spec': {'id': secrets.token_hex(32), 'thread_id': ident, 'backend': 'codex', 'cwd': str(workspace), 'model': 'fixture', 'prompt': 'New request after import'}})
    follow_id = follow['record']['spec']['id']
    received = [json.loads(line) for line in cli(0, 'watch', f'127.0.0.1:{peers[1]}', keys[1], follow_id, '--once').stdout.splitlines()]
    assert any(e['kind'] == 'status' and e['data']['status'] == 'completed' for e in received)
    assert next(e['data']['id'] for e in received if e['kind'] == 'backend_thread') == NATIVE
    assert not any(e['kind'] == 'backend_session_rebuilt' for e in received)
    assert sum(e['kind'] == 'resident_bridge_result' and e['data']['tool'] == 'boxen_conversation' for e in received) == 5
    assert operation(0, {'op': 'thread_result', 'id': follow_id})['response'] == 'Fixture result'
    assert all(r['params'].get('excludeTurns') is True for r in log() if r.get('method') == 'thread/resume')
    first_prompt = next(r['params']['input'] for r in log()
                        if r.get('method') == 'turn/start' and r['params']['input'][-1]['text'] == 'New request after import')
    arrival = first_prompt[0]['text']
    assert 'This conversation was imported from Codex' in arrival and 'The public turn history came along.' in arrival
    assert 'through boxen_work: boxen_' in arrival and 'boxen_machines' in arrival
    assert re.search(r'It is \w+, \d{1,2}:\d{2} [AP]M\. The previous message .* was \d+ days ago\.', arrival)
    slow_spec = {'id': secrets.token_hex(32), 'thread_id': ident, 'backend': 'codex', 'cwd': str(workspace), 'model': 'fixture', 'prompt': 'SLOW interrupted imported request'}
    operation(0, {'op': 'start', 'spec': slow_spec})
    for _ in range(100):
        if operation(0, {'op': 'get', 'id': slow_spec['id']})['status'] == 'running':
            break
        time.sleep(.02)
    else:
        raise AssertionError('controlled imported follow-up never started')
    activity = operation(0, {'op': 'thread_activity', 'id': ident})
    assert activity['idle'] is False and activity['active_runs'] >= 1 and len(json.dumps(activity)) < 512
    stop(1)
    start(1)
    assert operation(0, {'op': 'get', 'id': slow_spec['id']})['status'] == 'interrupted'
    assert operation(0, {'op': 'thread_activity', 'id': ident})['idle'] is True
    repaired = {**slow_spec, 'id': secrets.token_hex(32), 'prompt': 'New request after interruption'}
    operation(0, {'op': 'start', 'spec': repaired})
    resumed = [json.loads(line) for line in cli(0, 'watch', f'127.0.0.1:{peers[1]}', keys[1], repaired['id'], '--once').stdout.splitlines()]
    assert any(e['kind'] == 'status' and e['data']['status'] == 'completed' for e in resumed)
    assert any(e['kind'] == 'recovery_notice' for e in resumed)
    assert sum('Welcome to Boxen.' in r['params']['input'][0]['text'] for r in log()
               if r.get('method') == 'turn/start') == 1
    assert all('developerInstructions' not in r['params'] for r in log() if r.get('method') == 'thread/resume')
    (workspace / 'fixture-forget-session').touch()
    rejected_run = operation(0, {'op': 'start', 'spec': {'id': secrets.token_hex(32), 'thread_id': ident, 'backend': 'codex', 'cwd': str(workspace), 'model': 'fixture', 'prompt': 'Cannot resume'}})
    failed = [json.loads(line) for line in cli(0, 'watch', f'127.0.0.1:{peers[1]}', keys[1], rejected_run['record']['spec']['id'], '--once').stdout.splitlines()]
    assert any(e['kind'] == 'status' and e['data']['status'] == 'failed' for e in failed)
    assert not any(r.get('method') == 'thread/start' for r in log())
    assert not any(e['kind'] == 'backend_session_rebuilt' for e in failed)
    print('PASS explicit follow-up resumes original native thread; failed resume never reconstructs or starts a replacement')
