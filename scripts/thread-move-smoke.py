#!/usr/bin/env python3
"""Move an anonymous conversation between real paired daemons and recover an unobserved reply."""
import argparse
import base64
import hashlib
import http.client
import json
import os
import re
import uuid
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request

from smoke_helpers import PipeLines, fake_codex, python_launcher

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", nargs="?", type=Path, default=Path("target/debug/boxen"))
args = parser.parse_args()
binary = args.binary.resolve()
command = (["/bin/bash"] if binary.suffix == ".com" else []) + [str(binary)]

def port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]

def eventually(check):
    deadline = time.monotonic() + 20
    while not (result := check()):
        assert time.monotonic() < deadline, "condition did not become true"
        time.sleep(.05)
    return result

with tempfile.TemporaryDirectory(prefix="boxen-thread-move-") as temp:
    root = Path(temp).resolve()
    homes = [root / "source", root / "destination"]
    ports = [port(), port()]
    addresses = [f"127.0.0.1:{p}" for p in ports]
    controls = [port(), port()]
    processes = [None, None]
    tokens = [None, None]

    def cli(i, *args):
        return subprocess.check_output(command + ["--data-dir", str(homes[i]), *args], text=True).strip()

    keys = [cli(i, "identity") for i in range(2)]
    for i in range(2):
        cli(i, "trust", keys[1-i], "Other fixture", "--address", addresses[1-i])

    claude_config = [root / "claude-source", root / "claude-destination"]
    claude_fixture = python_launcher('fake-claude.py')

    def launch(i, *, claude=True):
        process = subprocess.Popen(command + ["--data-dir", str(homes[i]), "serve", "--listen",
            addresses[i], "--ui", f"127.0.0.1:{controls[i]}", "--codex", str(fake_codex()),
            "--claude", str(claude_fixture) if claude else "", "--antigravity", ""],
            stdout=subprocess.PIPE, text=True, env=os.environ | {
                'CLAUDE_CONFIG_DIR': str(claude_config[i]), 'BOXEN_CLAUDE_MOVE_FIXTURE':'1'})
        processes[i] = process
        pipe = PipeLines(process.stdout)
        for _ in range(3):
            line = pipe.get()
            if "Local controls:" in line:
                tokens[i] = line.strip().split("#")[-1]
                return
        raise AssertionError("daemon did not open local control")

    def stop(i):
        process = processes[i]
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=8)

    def envelope(i, operation):
        return json.dumps({"peer": keys[i], "address": "", "request": operation}).encode()

    def headers(i):
        return {"Authorization": "Bearer " + tokens[i], "Content-Type": "application/json"}

    def op(i, **operation):
        request = urllib.request.Request(f"http://127.0.0.1:{controls[i]}/api/operation",
            headers=headers(i), data=envelope(i, operation))
        with urllib.request.urlopen(request, timeout=20) as response:
            return json.load(response)

    def rejected(i, detail, **operation):
        try:
            op(i, **operation)
        except urllib.error.HTTPError as error:
            message = error.read().decode()
            assert detail.lower() in message.lower(), message
        else:
            raise AssertionError("operation should have been rejected")

    def completed(i, run):
        def poll():
            result = op(i, op="get", id=run)
            status = result["status"]
            assert status in {"starting", "running", "waiting", "completed"}, result
            return result if status == "completed" else None
        return eventually(poll)

    try:
        launch(0)
        launch(1)
        thread = secrets.token_hex(32)
        contents = secrets.token_bytes(1700)
        file = {"name":"fixture.bin", "digest":hashlib.sha256(contents).hexdigest(), "size":len(contents)}
        op(0, op="attachment", action="write", file=file, offset=0, data=base64.b64encode(contents).decode())
        spec = {"id":thread,"thread_id":thread,"backend":"codex","prompt":"First thought", "attachments":[file]}
        op(0, op="start", spec=spec)
        completed(0, thread)
        setting = op(0, op="thread_reasoning", id=thread)
        saved = op(0, op="thread_reasoning", id=thread,
                   patch={"expected_version": setting["version"], "reasoning_effort": "high"})
        first = completed(0, thread)
        source_cwd = Path(first["record"]["spec"]["cwd"])
        assert source_cwd == homes[0]/"threads"/thread
        (source_cwd / "earlier.bin").write_bytes(contents)
        move = {"op":"thread_move","id":secrets.token_hex(32),"thread_id":thread,"after":thread,
            "target":keys[1],"address":addresses[1]}
        rejected(0, "could not be prepared", **dict(move, cwd=str(root/"missing")))
        assert op(0, op="thread_placement", thread_id=thread) is None
        # Send a real request and close the client connection before its response.
        connection = http.client.HTTPConnection("127.0.0.1", controls[0], timeout=5)
        connection.request("POST", "/api/operation", envelope(0, move), headers(0))
        connection.close()
        eventually(lambda: op(1, op="thread_placement", thread_id=thread))
        retry = op(0, **move)
        assert retry["complete"] and retry["machine"] == keys[1] and retry["generation"] == 1
        assert op(1, op="get", id=thread) == first
        assert op(1, op="thread_reasoning", id=thread) == saved
        rejected(0, "execution moved", op="thread_reasoning", id=thread,
                 patch={"expected_version": saved["version"], "reasoning_effort": "low"})
        assert (homes[1]/"threads"/thread).is_dir()
        assert not (homes[1]/"threads"/thread/"earlier.bin").exists()
        assert base64.b64decode(op(1, op="attachment", action="read", file=file, offset=0)["data"]) == contents
        stop(0)
        assert op(1, op="get", id=thread) == first
        original = op(1, op="thread_workspace", action="attachment", thread_id=thread, run_id=thread, digest=file["digest"])
        assert Path(original["path"]).read_bytes() == contents
        rejected(1, "unreachable", op="thread_workspace", action="pull", thread_id=thread, run_id=thread, path="earlier.bin")
        for i in range(2):
            stop(i)
            launch(i)
        rejected(0, "execution moved", op="start", spec=dict(spec, id=secrets.token_hex(32)))
        assert op(0, op="start", spec=spec) == first
        assert op(0, **move) == retry
        earlier = op(1, op="thread_workspace", action="list", thread_id=thread)
        assert earlier["directories"][0]["machine"] == keys[0]
        pulled = op(1, op="thread_workspace", action="pull", thread_id=thread, run_id=thread, path="earlier.bin")
        assert Path(pulled["path"]).read_bytes() == contents
        rejected(1, "must be relative", op="thread_workspace", action="pull", thread_id=thread, run_id=thread, path="../control-token")
        changed = b"source changed after its original snapshot"
        (source_cwd / "earlier.bin").write_bytes(changed)
        second = secrets.token_hex(32)
        op(1, op="start", after=thread, spec=dict(spec, id=second, prompt="WORKSPACE_MOVE_FIXTURE", attachments=[]))
        result = completed(1, second)
        assert result["record"]["reasoning_effort"] == "high"
        change = result["record"]["execution_change"]
        assert change["previous"]["machine"] == keys[0] and change["current"]["machine"] == keys[1]
        assert change["current"]["cwd"] == str(homes[1]/"threads"/thread)
        events = (homes[1]/"runs"/second/"events.jsonl").read_text().splitlines()
        assert any(json.loads(line)["kind"] == "backend_session_rebuilt" for line in events)
        assert hashlib.sha256(changed).hexdigest() in op(1, op="thread_result", id=second)["response"]
        assert {s["record"]["spec"]["id"] for s in op(1, op="list")} == {thread,second}
        back = op(1, **dict(move, id=secrets.token_hex(32), target=keys[0], address=addresses[0], after=second))
        assert back["generation"] == 2
        assert op(0, **move) == retry
        assert op(0, op="get", id=second) == result
        rejected(1, "execution moved", op="start", spec=dict(spec, id=secrets.token_hex(32), attachments=[]))
        print("Paired daemons validated destination path, retained history and attachments, single execution authority, restart, unobserved reply retry, and a move back.")

        workspace = root / 'original project'
        workspace.mkdir()
        project = claude_config[0] / 'projects' / re.sub(r'[^a-zA-Z0-9]', '-', str(workspace))
        project.mkdir(parents=True)
        claude_config[1].mkdir()
        session, ancestor, unrelated = (str(uuid.uuid4()) for _ in range(3))

        def write_rows(path, rows):
            path.write_text(''.join(json.dumps(row) + '\n' for row in rows))

        def entry(session_id, ident, parent, role, text, **fields):
            return {'sessionId':session_id, 'uuid':ident,'parentUuid':parent,'cwd':str(workspace),
                'type':role,'message':{'role':role,'content':text},'timestamp':'2025-01-02T01:02:00.000Z',**fields}

        parent = entry(ancestor, 'opening', None, 'user', 'The fact stayed before the move.')
        lineage = {'sessionId':session,'type':'derived-from','cwd':str(workspace),'sessions':[
            {'type':'claude_code_session','id':ancestor,'via':'launch','started':session}]}
        source = project / (session + '.jsonl')
        ancestor_path = project / (ancestor + '.jsonl')
        write_rows(ancestor_path, [parent])
        write_rows(source, [lineage, entry(session, 'boundary', None, 'system', '',
            subtype='compact_boundary',logicalParentUuid='opening'),
            entry(session, 'answer', 'boundary', 'assistant', 'This is the retained reply.')])
        (project / (unrelated + '.jsonl')).write_text('Unrelated native project data.')
        sidecar = project / session / 'subagents' / 'agent-fixture.jsonl'
        sidecar.parent.mkdir(parents=True)
        sidecar.write_text('Synthetic sidecar.\n')
        titles = [project / ident / 'custom-title.json' for ident in (session, ancestor)]
        for title in titles:
            title.parent.mkdir(exist_ok=True)
            title.write_text(json.dumps({'title':'Synthetic title'}))
        future_file = project / session / 'future-sidecar.json'
        future_file.write_text('A newer Claude version may add project-local data.')
        future_dir = project / ancestor / 'future-directory'
        future_dir.mkdir()
        (future_dir / 'data.json').write_text('An unrecognized subtree is skipped as a whole.')
        claude_thread = secrets.token_hex(32)
        imported = op(0, op='thread_import', spec={'id':claude_thread,'backend':'claude',
            'backend_thread_id': session, 'cwd':str(workspace)})
        assert imported['backend_thread'] == session
        originals = {path.relative_to(project):path.read_bytes() for path in (source, ancestor_path, sidecar, *titles)}
        destination_directory = root / 'destination project'
        destination_directory.mkdir()
        destination_cwd = destination_directory
        if os.name != 'nt':
            destination_cwd = root / 'resident workspace link'
            destination_cwd.symlink_to(destination_directory, target_is_directory=True)
        claude_move = dict(move, id=secrets.token_hex(32), thread_id=claude_thread, after=claude_thread,
            cwd=str(destination_cwd))
        stop(1)
        launch(1, claude=False)
        rejected(0, 'Claude Code is not configured', **claude_move)
        assert op(0, op='thread_placement', thread_id=claude_thread) is None
        stop(1)
        launch(1)
        ancestor_path.unlink()
        rejected(0, 'before a compaction boundary', **claude_move)
        assert op(0, op='thread_placement', thread_id=claude_thread) is None
        ancestor_path.write_bytes(originals[ancestor_path.relative_to(project)])
        if os.name != 'nt':
            link = project / session / 'unrecognized-link'
            link.symlink_to(future_file)
            rejected(0, 'not a regular file or directory', **claude_move)
            assert op(0, op='thread_placement', thread_id=claude_thread) is None
            link.unlink()
        diagnostic_path = root / 'claude-sidecar-diagnostics.jsonl'
        op(0, op='log_file', path=str(diagnostic_path), filter={
            'level':'info','events':['thread_move.claude_sidecar_skipped']})

        dest_project = claude_config[1] / 'projects' / re.sub(r'[^a-zA-Z0-9]', '-', str(destination_cwd.resolve()))
        dest_project.mkdir(parents=True)
        destination_conflict = dest_project / (session + '.jsonl')
        destination_conflict.write_text('Preexisting destination session.')
        rejected(0, 'destination already has data', **claude_move)
        assert destination_conflict.read_text() == 'Preexisting destination session.'
        assert op(0, op='thread_placement', thread_id=claude_thread) is None
        destination_conflict.unlink()
        transfer = op(0, **claude_move)
        assert transfer['complete'] and op(0, **claude_move) == transfer
        op(0, op='log_off')
        skipped = [json.loads(line) for line in diagnostic_path.read_text().splitlines()]
        assert {event['fields']['name'] for event in skipped} == {future_file.name, future_dir.name}
        assert all(event['context']['thread_id'] == claude_thread for event in skipped)
        assert {path.relative_to(dest_project):path.read_bytes() for path in dest_project.rglob('*')
            if path.is_file()} == originals
        assert all((project/path).read_bytes() == content for path, content in originals.items())
        read_run = secrets.token_hex(32)
        request = {'id':read_run, 'thread_id':claude_thread,'backend':'claude',
            'prompt':'CHECK_MOVED_CONVERSATION'}
        rejected(0, 'execution moved', op='start', spec=request)
        stop(1)
        launch(1)
        op(1, op='start', after=claude_thread, spec=request)
        resumed = completed(1, read_run)
        assert resumed['backend_thread'] == session
        assert resumed['record']['spec']['cwd'] == str(destination_cwd)
        if destination_cwd.is_symlink():
            alias_key = re.sub(r'[^a-zA-Z0-9]', '-', str(destination_cwd))
            assert not (claude_config[1] / 'projects' / alias_key).exists()
        assert op(1, op='thread_result', id=read_run)['response'] == 'Transferred original read.'
        rows = [json.loads(line) for line in (homes[1]/'runs'/read_run/'events.jsonl').read_text().splitlines()]
        assert not any(event['kind'] == 'backend_session_rebuilt' for event in rows)
        # Promotion remains in place and preserves private narration after a move.
        resident = op(1, op='resident_promote', spec={'thread_id':claude_thread,'name':'Moved fixture',
            'identity':'Synthetic resident identity.','auto_activate':False})
        assert resident['promotion']['backend_thread_id'] == session and resident['cwd'] == str(destination_cwd)
        activation = op(1, op='resident_activate', id=resident['id'],
            activation_id=secrets.token_hex(32), directions='PROMOTION_FIXTURE')
        activated = completed(1, activation['record']['spec']['id'])
        assert activated['backend_thread'] == session
        assert Path(activated['record']['spec']['cwd']).resolve() == destination_cwd.resolve()
        rejected(1, 'resident execution authority', **dict(claude_move, id=secrets.token_hex(32),
            after=activation['record']['spec']['id'], target=keys[0], address=addresses[0]))
        print('PASS Claude native lineage and sidecar transfer, pre-fence failures, destination cwd, reread and promotion')
    finally:
        for i in range(2):
            stop(i)
